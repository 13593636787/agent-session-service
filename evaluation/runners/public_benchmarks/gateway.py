#!/usr/bin/env python3
"""Unified 4096-token Edge Qwen3.5-4B-llm Gateway & Telemetry Meter.

Wraps agent-session-service's scripts/model_proxy.py UDS socket without modifying
any service files or logging any credentials. Exposes:
1. A local UDS socket for ug-agent-sessiond (exact production protocol, caller='ass').
2. Two local TCP OpenAI-compatible HTTP endpoints:
   - /edge4096/v1/chat/completions : 4096-budget-guarded, thinking-disabled endpoint
     used by Mem0 (4096-adapted) and the shared QA Reader / Judge.
   - /raw_oob/v1/chat/completions  : Unguarded passthrough (only thinking disabled)
     used in smoke test to empirically verify Mem0 out-of-the-box >4096 overflow.
"""
from __future__ import annotations

from collections import defaultdict
from copy import deepcopy
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import re
import socket
import socketserver
import subprocess
import tempfile
import threading
import time
from typing import Any, Dict, List, Optional, Tuple


def estimate_tokens(text: str) -> int:
    if not text:
        return 0
    utf8_len = len(text.encode("utf-8"))
    words = len(re.findall(r"\S+", text))
    cjk = len(re.findall(r"[\u3400-\u9fff\u3040-\u30ff\uac00-\ud7af]", text))
    by_bytes = math.ceil(utf8_len / 3.1)
    by_words = math.ceil((words - cjk) * 1.35 + cjk * 1.15)
    return max(by_bytes, by_words, 1)


def estimate_messages_tokens(messages: List[Dict[str, Any]]) -> int:
    total = 8
    for msg in messages:
        content = msg.get("content") or ""
        if isinstance(content, list):
            content = json.dumps(content, ensure_ascii=False)
        total += 6 + estimate_tokens(str(content))
    return total


def fit_openai_body_to_4096(body: Dict[str, Any], hard_limit: int = 4096) -> Tuple[Dict[str, Any], bool]:
    """Deterministically ensure prompt_tokens + max_tokens fits inside 4096 tokens."""
    out = deepcopy(body)
    out["stream"] = False
    out.setdefault("temperature", 0)
    out["chat_template_kwargs"] = {"enable_thinking": False}

    messages = out.get("messages") or []
    req_max = int(out.get("max_tokens") or out.get("n_predict") or 512)
    req_max = max(32, min(req_max, 768))

    # Leave a 240-token safety margin for Qwen3.5 chat template special tokens & tokenizer variance
    safe_total = hard_limit - 240
    est_prompt = estimate_messages_tokens(messages)
    trimmed = False

    if est_prompt + req_max > safe_total:
        # First try shrinking completion budget down to 320 if needed
        if req_max > 320 and est_prompt + 320 <= safe_total:
            req_max = max(320, safe_total - est_prompt)
            trimmed = True
        else:
            req_max = min(req_max, 512)
            target_prompt = max(512, safe_total - req_max)
            # Trim user/context messages from middle while keeping system prompt and tail intact
            if len(messages) >= 2:
                sys_tokens = estimate_messages_tokens(messages[:1])
                avail_for_rest = max(256, target_prompt - sys_tokens)
                # Keep last message, trim its middle/older sections if single huge user prompt
                if len(messages) == 2:
                    u_content = str(messages[1].get("content") or "")
                    max_chars = int(avail_for_rest * 2.7)
                    if len(u_content) > max_chars:
                        # Preserve tail (New Messages + Observation Date + Output instruction) and head
                        head_keep = max_chars // 4
                        tail_keep = max_chars - head_keep - 40
                        messages[1]["content"] = (
                            u_content[:head_keep]
                            + "\n...[context trimmed for 4096-token budget]...\n"
                            + u_content[-tail_keep:]
                        )
                        trimmed = True
                else:
                    kept_tail = [messages[-1]]
                    used = estimate_messages_tokens(kept_tail)
                    for m in reversed(messages[1:-1]):
                        mt = estimate_messages_tokens([m])
                        if used + mt <= avail_for_rest:
                            kept_tail.insert(0, m)
                            used += mt
                        else:
                            trimmed = True
                    messages = [messages[0]] + kept_tail
                    # Check if last message itself is still too large
                    if estimate_messages_tokens(messages) > target_prompt:
                        u_content = str(messages[-1].get("content") or "")
                        rem_tok = max(180, target_prompt - estimate_messages_tokens(messages[:-1]))
                        max_chars = int(rem_tok * 2.7)
                        if len(u_content) > max_chars:
                            messages[-1]["content"] = u_content[: max_chars // 3] + "\n...\n" + u_content[-(max_chars * 2 // 3):]
                            trimmed = True
            out["messages"] = messages

    out["max_tokens"] = req_max
    out["n_predict"] = req_max
    return out, trimmed


class UDSHTTPConnection(http.client.HTTPConnection):
    def __init__(self, uds_path: str, timeout: float = 120.0):
        super().__init__("localhost", timeout=timeout)
        self.uds_path = uds_path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.uds_path)


class TelemetryStore:
    def __init__(self):
        self._lock = threading.Lock()
        self.reset()

    def reset(self):
        with self._lock:
            self.by_caller: Dict[str, Dict[str, Any]] = defaultdict(
                lambda: {
                    "calls": 0,
                    "ok_calls": 0,
                    "error_calls": 0,
                    "retries": 0,
                    "budget_trimmed_calls": 0,
                    "prompt_tokens": 0,
                    "completion_tokens": 0,
                    "total_tokens": 0,
                    "max_prompt_tokens": 0,
                    "max_total_tokens": 0,
                    "total_latency_ms": 0.0,
                    "latencies_ms": [],
                }
            )

    def record(
        self,
        caller: str,
        status: int,
        latency_ms: float,
        usage: Optional[Dict[str, Any]],
        retries: int = 0,
        trimmed: bool = False,
    ):
        with self._lock:
            b = self.by_caller[caller]
            b["calls"] += 1
            if 200 <= status < 300:
                b["ok_calls"] += 1
            else:
                b["error_calls"] += 1
            b["retries"] += retries
            if trimmed:
                b["budget_trimmed_calls"] += 1
            b["total_latency_ms"] += latency_ms
            b["latencies_ms"].append(round(latency_ms, 2))
            if isinstance(usage, dict):
                pt = int(usage.get("prompt_tokens") or 0)
                ct = int(usage.get("completion_tokens") or 0)
                tt = int(usage.get("total_tokens") or (pt + ct))
                b["prompt_tokens"] += pt
                b["completion_tokens"] += ct
                b["total_tokens"] += tt
                if pt > b["max_prompt_tokens"]:
                    b["max_prompt_tokens"] = pt
                if tt > b["max_total_tokens"]:
                    b["max_total_tokens"] = tt

    def snapshot(self) -> Dict[str, Dict[str, Any]]:
        with self._lock:
            out = {}
            for caller, b in self.by_caller.items():
                lats = sorted(b["latencies_ms"])
                n = len(lats)
                out[caller] = {
                    k: v for k, v in b.items() if k != "latencies_ms"
                }
                out[caller]["total_latency_ms"] = round(b["total_latency_ms"], 2)
                out[caller]["p50_ms"] = lats[n // 2] if n else 0.0
                out[caller]["p95_ms"] = lats[min(n - 1, int(n * 0.95))] if n else 0.0
            return out

    @staticmethod
    def diff(before: Dict[str, Dict[str, Any]], after: Dict[str, Dict[str, Any]], caller: str) -> Dict[str, Any]:
        a = after.get(caller, {})
        b = before.get(caller, {})
        keys = [
            "calls",
            "ok_calls",
            "error_calls",
            "retries",
            "budget_trimmed_calls",
            "prompt_tokens",
            "completion_tokens",
            "total_tokens",
            "total_latency_ms",
        ]
        res = {k: round(a.get(k, 0) - b.get(k, 0), 2) for k in keys}
        res["max_prompt_tokens"] = a.get("max_prompt_tokens", 0)
        res["max_total_tokens"] = a.get("max_total_tokens", 0)
        return res


class ThreadingUnixHTTPServer(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


class Edge4BGateway:
    """Manages model_proxy.py + UDS telemetry proxy + TCP OpenAI HTTP gateway."""

    def __init__(
        self,
        service_root: Path,
        env_file: Path = Path("/data/Lynne.Zhou/ha_agent/.env.local"),
        known_hosts: Path = Path("/data/Lynne.Zhou/.ssh/known_hosts"),
    ):
        self.service_root = service_root
        self.env_file = env_file
        self.known_hosts = known_hosts
        self.tmpdir_obj = tempfile.TemporaryDirectory(prefix="e4gw-", dir="/tmp")
        self.tmpdir = Path(self.tmpdir_obj.name)
        self.upstream_sock = self.tmpdir / "upstream.sock"
        self.ready_file = self.tmpdir / "ready.json"
        self.ass_uds_sock = self.tmpdir / "ass_gateway.sock"
        self.telemetry = TelemetryStore()
        self._proxy_proc: Optional[subprocess.Popen] = None
        self._tcp_server: Optional[ThreadingHTTPServer] = None
        self._uds_server: Optional[ThreadingUnixHTTPServer] = None
        self.ready_info: Dict[str, Any] = {}
        self.tcp_port: int = 0
        self._call_lock = threading.Semaphore(1)

    def start(self):
        self._proxy_proc = subprocess.Popen(
            [
                "python3",
                str(self.service_root / "scripts/model_proxy.py"),
                "--env-file",
                str(self.env_file),
                "--known-hosts",
                str(self.known_hosts),
                "--socket",
                str(self.upstream_sock),
                "--ready-file",
                str(self.ready_file),
                "--timeout",
                "120",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        deadline = time.time() + 30
        while time.time() < deadline and not self.ready_file.exists():
            if self._proxy_proc.poll() is not None:
                err = self._proxy_proc.stderr.read()[:400] if self._proxy_proc.stderr else ""
                raise RuntimeError(f"model_proxy exited early ({self._proxy_proc.returncode}): {err}")
            time.sleep(0.15)
        if not self.ready_file.exists():
            raise RuntimeError("model_proxy did not become ready within 30s")

        self.ready_info = json.loads(self.ready_file.read_text(encoding="utf-8"))
        gw = self

        class GatewayHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                return

            def do_GET(self):
                if self.path.endswith("/models"):
                    payload = json.dumps(
                        {"object": "list", "data": [{"id": gw.ready_info["model"], "object": "model"}]}
                    ).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                    return
                if self.path == "/stats":
                    payload = json.dumps(gw.telemetry.snapshot()).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)
                    return
                self.send_response(404)
                self.end_headers()

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw_req = self.rfile.read(length) if length > 0 else b"{}"
                try:
                    req_json = json.loads(raw_req.decode("utf-8"))
                except Exception:
                    self.send_response(400)
                    self.end_headers()
                    return

                caller_hdr = self.headers.get("X-Bench-Caller")
                trimmed = False
                if self.path.startswith("/ass_uds") or getattr(self.server, "_is_ass_uds", False):
                    caller = caller_hdr or "ass_ingest"
                    forward_body = req_json
                elif self.path.startswith("/raw_oob/"):
                    caller = caller_hdr or "mem0_raw_oob"
                    forward_body = deepcopy(req_json)
                    forward_body["stream"] = False
                    forward_body["chat_template_kwargs"] = {"enable_thinking": False}
                else:
                    # Default /edge4096/<caller>/v1/chat/completions or /edge4096/v1/chat/completions
                    parts = [p for p in self.path.split("/") if p]
                    if len(parts) >= 4 and parts[0] == "edge4096" and parts[1] != "v1":
                        caller = caller_hdr or parts[1]
                    else:
                        caller = caller_hdr or "mem0_ingest"
                    forward_body, trimmed = fit_openai_body_to_4096(req_json, hard_limit=4096)

                forward_body["model"] = gw.ready_info["model"]
                status, resp_ct, resp_bytes, dt_ms, usage, retries = gw.forward_to_upstream(forward_body)
                gw.telemetry.record(caller, status, dt_ms, usage, retries=retries, trimmed=trimmed)

                self.send_response(status)
                self.send_header("Content-Type", resp_ct)
                self.send_header("Content-Length", str(len(resp_bytes)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(resp_bytes)

        self._tcp_server = ThreadingHTTPServer(("127.0.0.1", 0), GatewayHandler)
        self._tcp_server.daemon_threads = True
        self.tcp_port = self._tcp_server.server_address[1]
        threading.Thread(target=self._tcp_server.serve_forever, daemon=True).start()

        if self.ass_uds_sock.exists():
            self.ass_uds_sock.unlink()
        self._uds_server = ThreadingUnixHTTPServer(str(self.ass_uds_sock), GatewayHandler)
        self._uds_server._is_ass_uds = True  # type: ignore[attr-defined]
        threading.Thread(target=self._uds_server.serve_forever, daemon=True).start()

    def forward_to_upstream(
        self, body: Dict[str, Any], max_retries: int = 2
    ) -> Tuple[int, str, bytes, float, Optional[Dict[str, Any]], int]:
        payload = json.dumps(body, ensure_ascii=False).encode("utf-8")
        want_sse = bool(body.get("stream"))
        t0 = time.monotonic()
        retries = 0
        last_status = 502
        last_ct = "application/json"
        last_bytes = b'{"error":{"message":"upstream_unavailable"}}'
        for attempt in range(max_retries + 1):
            if attempt > 0:
                retries += 1
                time.sleep(0.8 * attempt)
            with self._call_lock:
                conn = UDSHTTPConnection(str(self.upstream_sock), timeout=120.0)
                try:
                    req_hdrs = {"Content-Type": "application/json", "Connection": "close"}
                    if want_sse:
                        req_hdrs["Accept"] = "text/event-stream"
                    conn.request(
                        "POST",
                        self.ready_info["endpoint"],
                        body=payload,
                        headers=req_hdrs,
                    )
                    resp = conn.getresponse()
                    raw = resp.read()
                    last_status = resp.status
                    last_ct = resp.getheader("Content-Type") or ("text/event-stream" if want_sse else "application/json")
                    last_bytes = raw
                except Exception as exc:
                    last_status = 502
                    last_ct = "application/json"
                    last_bytes = json.dumps({"error": {"message": f"uds_error:{type(exc).__name__}"}}).encode("utf-8")
                finally:
                    conn.close()

            if last_status == 200:
                dt_ms = (time.monotonic() - t0) * 1000.0
                usage = None
                text_body = last_bytes.decode("utf-8", errors="replace")
                if "text/event-stream" in last_ct.lower() or text_body.lstrip().startswith("data:"):
                    for line in reversed(text_body.splitlines()):
                        s = line.strip()
                        if s.startswith("data:") and s[5:].strip() != "[DONE]":
                            try:
                                obj = json.loads(s[5:].strip())
                                if isinstance(obj, dict) and obj.get("usage"):
                                    usage = obj["usage"]
                                    break
                            except Exception:
                                continue
                else:
                    try:
                        parsed = json.loads(text_body)
                        usage = parsed.get("usage")
                    except Exception:
                        pass
                return last_status, last_ct, last_bytes, dt_ms, usage, retries

            # Only retry transient 502/503/504, NOT 400 or deterministic 500 context-overflow
            if last_status not in (502, 503, 504):
                break

        dt_ms = (time.monotonic() - t0) * 1000.0
        return last_status, last_ct, last_bytes, dt_ms, None, retries

    def ass_model_config(self) -> Dict[str, Any]:
        return {
            "socket_path": str(self.ass_uds_sock),
            "endpoint": self.ready_info["endpoint"],
            "model": self.ready_info["model"],
            "app_id": self.ready_info.get("app_id", "com.ugreen.uclaw"),
            "max_response_bytes": self.ready_info.get("max_response_bytes", 262144),
        }

    def openai_base_url(self, caller: str = "mem0_ingest", raw_oob: bool = False) -> str:
        if raw_oob:
            return f"http://127.0.0.1:{self.tcp_port}/raw_oob/v1"
        return f"http://127.0.0.1:{self.tcp_port}/edge4096/{caller}/v1"

    def close(self):
        if self._tcp_server:
            try:
                self._tcp_server.shutdown()
                self._tcp_server.server_close()
            except Exception:
                pass
        if self._uds_server:
            try:
                self._uds_server.shutdown()
                self._uds_server.server_close()
            except Exception:
                pass
        if self._proxy_proc and self._proxy_proc.poll() is None:
            self._proxy_proc.terminate()
            try:
                self._proxy_proc.wait(timeout=5)
            except Exception:
                self._proxy_proc.kill()
        self.tmpdir_obj.cleanup()
