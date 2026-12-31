#!/usr/bin/env python3
"""Unconstrained Cloud DeepSeek-Flash Gateway & Telemetry Meter.

Provides the exact same interface as Edge4BGateway (UDS socket for ug-agent-sessiond +
local TCP OpenAI-compatible HTTP endpoint for Mem0 and BenchmarkEvaluator), backed by
`deepseek-flash` (64k+ context, zero 4096 truncation, reasoning-token-safe max_tokens).
Never logs or persists API keys.
"""
from __future__ import annotations

from copy import deepcopy
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import ssl
import tempfile
import threading
import time
import urllib.parse
from typing import Any, Dict, Optional, Tuple

from gateway import TelemetryStore, ThreadingUnixHTTPServer


STRIP_CLOUD_KEYS = ("n_predict", "id_slot", "chat_template_kwargs")


def _load_cloud_api_key(auth_json: Path = Path.home() / ".codex/auth.json") -> str:
    data = json.loads(auth_json.read_text(encoding="utf-8"))
    key = data.get("OPENAI_API_KEY") or next(
        (v for v in data.values() if isinstance(v, str) and len(v) > 12), ""
    )
    if not key:
        raise RuntimeError(f"Missing API key in {auth_json}")
    return key.strip()


class CloudDeepSeekGateway:
    """Drop-in unconstrained cloud replacement for Edge4BGateway."""

    def __init__(
        self,
        service_root: Path,
        base_url: str = "https://ugaiproxy.cc.cd/v1",
        model: str = "deepseek-flash",
        max_concurrency: int = 10,
    ):
        self.service_root = service_root
        self.base_url = base_url.rstrip("/")
        self.model = model
        self._api_key = _load_cloud_api_key()
        parsed = urllib.parse.urlparse(self.base_url)
        self.scheme = parsed.scheme
        self.host = parsed.hostname or ""
        self.port = parsed.port or (443 if self.scheme == "https" else 80)
        self.upstream_path = f"{parsed.path.rstrip('/')}/chat/completions"
        self.ssl_ctx = ssl.create_default_context() if self.scheme == "https" else None

        self.tmpdir_obj = tempfile.TemporaryDirectory(prefix="dsgw-", dir="/tmp")
        self.tmpdir = Path(self.tmpdir_obj.name)
        self.tmpdir.chmod(0o700)
        self.ass_uds_sock = self.tmpdir / "ass_cloud_gateway.sock"
        self.telemetry = TelemetryStore()
        self._tcp_server: Optional[ThreadingHTTPServer] = None
        self._uds_server: Optional[ThreadingUnixHTTPServer] = None
        self._sem = threading.Semaphore(max_concurrency)
        self.tcp_port: int = 0
        self.ready_info: Dict[str, Any] = {
            "model": self.model,
            "endpoint": "/v1/chat/completions",
            "app_id": "com.ugreen.uclaw",
            "max_response_bytes": 524288,
            "unconstrained_cloud": True,
        }

    def start(self):
        gw = self

        class CloudGatewayHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt: str, *args: Any):
                return

            def do_POST(self):
                is_uds = getattr(self.server, "_is_ass_uds", False)
                cl = int(self.headers.get("Content-Length") or "0")
                raw_body = self.rfile.read(cl) if cl > 0 else b"{}"
                try:
                    body = json.loads(raw_body.decode("utf-8"))
                except Exception:
                    self.send_response(400)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(b'{"error":{"message":"invalid_json"}}')
                    return

                path = self.path or ""
                if is_uds:
                    caller = "ass_ingest"
                else:
                    parts = [p for p in path.split("/") if p]
                    caller = parts[1] if len(parts) >= 3 and parts[0] in ("edge4096", "cloud") else "openai_client"

                clean = deepcopy(body)
                for k in STRIP_CLOUD_KEYS:
                    clean.pop(k, None)
                clean["model"] = gw.model
                clean.setdefault("temperature", 0.0)
                clean.setdefault("reasoning_effort", "low")

                # Ensure deepseek-flash reasoning_tokens never starve short max_tokens requests (16/32/512)
                req_max = int(clean.get("max_tokens") or 2048)
                min_floor = 4096 if caller in ("ass_ingest", "mem0_ingest", "mem0_raw_oob") else 2048
                clean["max_tokens"] = max(req_max, min_floor)

                status, ct, resp_bytes, dt_ms, usage, retries = gw.forward_to_cloud(clean)
                gw.telemetry.record(
                    caller=caller,
                    status=status,
                    latency_ms=dt_ms,
                    usage=usage,
                    trimmed=False,
                    retries=retries,
                )
                self.send_response(status)
                self.send_header("Content-Type", ct)
                self.send_header("Content-Length", str(len(resp_bytes)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(resp_bytes)

        self._tcp_server = ThreadingHTTPServer(("127.0.0.1", 0), CloudGatewayHandler)
        self._tcp_server.daemon_threads = True
        self.tcp_port = self._tcp_server.server_address[1]
        threading.Thread(target=self._tcp_server.serve_forever, daemon=True).start()

        if self.ass_uds_sock.exists():
            self.ass_uds_sock.unlink()
        self._uds_server = ThreadingUnixHTTPServer(str(self.ass_uds_sock), CloudGatewayHandler)
        self._uds_server._is_ass_uds = True  # type: ignore[attr-defined]
        threading.Thread(target=self._uds_server.serve_forever, daemon=True).start()

    def forward_to_cloud(
        self, body: Dict[str, Any], max_retries: int = 5
    ) -> Tuple[int, str, bytes, float, Optional[Dict[str, Any]], int]:
        want_sse = bool(body.get("stream"))
        payload = json.dumps(body, ensure_ascii=False).encode("utf-8")
        t0 = time.monotonic()
        retries = 0
        last_status = 502
        last_ct = "application/json"
        last_bytes = b'{"error":{"message":"cloud_upstream_unavailable"}}'

        for attempt in range(max_retries + 1):
            if attempt > 0:
                retries += 1
                time.sleep(min(8.0, 1.0 * (2 ** (attempt - 1))))
            with self._sem:
                conn: Optional[http.client.HTTPConnection] = None
                try:
                    if self.scheme == "https":
                        conn = http.client.HTTPSConnection(
                            self.host, self.port, timeout=150.0, context=self.ssl_ctx
                        )
                    else:
                        conn = http.client.HTTPConnection(self.host, self.port, timeout=150.0)
                    hdrs = {
                        "Content-Type": "application/json",
                        "Authorization": f"Bearer {self._api_key}",
                        "User-Agent": "agent-session-service-flywheel/1.0",
                        "Connection": "close",
                    }
                    if want_sse:
                        hdrs["Accept"] = "text/event-stream"
                    conn.request("POST", self.upstream_path, body=payload, headers=hdrs)
                    resp = conn.getresponse()
                    raw = resp.read()
                    last_status = resp.status
                    last_ct = resp.getheader("Content-Type") or (
                        "text/event-stream" if want_sse else "application/json"
                    )
                    last_bytes = raw
                except Exception as exc:
                    last_status = 502
                    last_ct = "application/json"
                    last_bytes = json.dumps(
                        {"error": {"message": f"cloud_http_error:{type(exc).__name__}"}}
                    ).encode("utf-8")
                finally:
                    if conn is not None:
                        try:
                            conn.close()
                        except Exception:
                            pass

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

            if last_status not in (401, 403, 408, 429, 500, 502, 503, 504):
                break

        dt_ms = (time.monotonic() - t0) * 1000.0
        return last_status, last_ct, last_bytes, dt_ms, None, retries

    def ass_model_config(self) -> Dict[str, Any]:
        return {
            "socket_path": str(self.ass_uds_sock),
            "endpoint": "/v1/chat/completions",
            "model": self.model,
            "app_id": "com.ugreen.uclaw",
            "max_response_bytes": 524288,
        }

    def openai_base_url(self, caller: str = "mem0_ingest", raw_oob: bool = False) -> str:
        return f"http://127.0.0.1:{self.tcp_port}/cloud/{caller}/v1"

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
        self.tmpdir_obj.cleanup()
