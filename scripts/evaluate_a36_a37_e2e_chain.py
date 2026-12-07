#!/usr/bin/env python3
"""A36/A37 Fused Multi-Agent Full-Chain E2E Verification Harness.

Replays the realistic master-agent (public_writer) -> ha_agent / uclaw (private)
multi-UDS conversation chain against a real `ug-agent-sessiond` release daemon and
live NAS Qwen3.5-4B-llm model, then evaluates:
  1. Multi-socket ingestion, auth/isolation gates, serial & true parallel routing
  2. Public Context & Daily Notes maintenance quality (note_refine / note_compress)
  3. Public Shared Memory extraction, update, and query-conditioned recall quality
  4. Private Memory extraction + Dream consolidation + recall quality & latency
  5. Private Context recent & multi-day search quality, isolation, and latency
  6. System stability, per-task LLM JSON/latency telemetry, RSS/FD/WAL, and risk probes
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime as dt
import hashlib
import http.client
import json
import os
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any
from zoneinfo import ZoneInfo

ROOT = Path(__file__).resolve().parent.parent
TZ = ZoneInfo("Asia/Shanghai")


def owner_hash(openid: str) -> str:
    return "usr:" + hashlib.sha256(openid.encode("utf-8")).hexdigest()


def pctl(vals: list[float], pct: float) -> float:
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = min(len(s) - 1, max(0, int(round((len(s) - 1) * pct))))
    return round(s[idx], 1)


def uds_http(
    sock_path: Path,
    method: str,
    path: str,
    body: dict[str, Any] | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 35.0,
) -> tuple[int, dict[str, Any], float]:
    t0 = time.monotonic()

    class UdsConn(http.client.HTTPConnection):
        def connect(self) -> None:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(timeout)
            s.connect(str(sock_path))
            self.sock = s

    conn = UdsConn("localhost", timeout=timeout)
    hdrs = dict(headers or {})
    raw_body: bytes | None = None
    if body is not None:
        raw_body = json.dumps(body, ensure_ascii=False).encode("utf-8")
        hdrs["Content-Type"] = "application/json"
        hdrs["Content-Length"] = str(len(raw_body))
    try:
        conn.request(method, path, body=raw_body, headers=hdrs)
        resp = conn.getresponse()
        data = resp.read().decode("utf-8", errors="replace")
        elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)
        try:
            parsed = json.loads(data) if data.strip() else {}
        except Exception:
            parsed = {"raw": data}
        return resp.status, parsed, elapsed_ms
    finally:
        conn.close()


def make_headers(owner: str, home_id: str, subject_kind: str = "user", speaker: str = "verified") -> dict[str, str]:
    return {
        "x-subject-kind": subject_kind,
        "x-speaker-verification": speaker,
        "x-openid": owner,
        "x-home-id": home_id,
    }


def classify_prompt(system_prompt: str) -> str:
    if "私有对话检索规划" in system_prompt or "date_term" in system_prompt:
        return "search_plan"
    if "select_memory" in system_prompt or "最相关记忆" in system_prompt or "candidates" in system_prompt and "ids" in system_prompt:
        return "select_memory"
    if "note_refine" in system_prompt or "refined_dialogue" in system_prompt:
        return "note_refine"
    if "note_compress" in system_prompt or "压缩" in system_prompt and "摘要" in system_prompt and "has_value" not in system_prompt:
        return "note_compress"
    if "dream" in system_prompt.lower() or "merges" in system_prompt and "deletes" in system_prompt:
        return "dream_consolidate"
    if "device_aliases" in system_prompt and "clarification_defaults" in system_prompt:
        return "extract_public_memory"
    if "recall_triggers" in system_prompt or "validity_date" in system_prompt:
        return "extract_private_memory"
    return "unknown"


class UdsTapProxy:
    """Transparent UDS proxy between ug-agent-sessiond and model_proxy.py to capture per-task LLM telemetry."""

    def __init__(self, listen_sock: Path, upstream_sock: Path) -> None:
        self.listen_sock = listen_sock
        self.upstream_sock = upstream_sock
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self.calls: list[dict[str, Any]] = []
        self._server: socket.socket | None = None
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        if self.listen_sock.exists():
            self.listen_sock.unlink()
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(self.listen_sock))
        os.chmod(self.listen_sock, 0o660)
        srv.listen(64)
        srv.settimeout(0.5)
        self._server = srv
        self._thread = threading.Thread(target=self._loop, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._server:
            try:
                self._server.close()
            except Exception:
                pass
        if self._thread:
            self._thread.join(timeout=3)

    def _loop(self) -> None:
        assert self._server is not None
        while not self._stop.is_set():
            try:
                cli, _ = self._server.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._handle, args=(cli,), daemon=True).start()

    def _read_http(self, sock: socket.socket) -> bytes:
        buf = bytearray()
        sock.settimeout(120.0)
        while b"\r\n\r\n" not in buf:
            chunk = sock.recv(65536)
            if not chunk:
                return bytes(buf)
            buf.extend(chunk)
        head_end = buf.index(b"\r\n\r\n") + 4
        head_text = buf[:head_end].decode("latin-1", errors="replace")
        content_len = None
        chunked = False
        for line in head_text.split("\r\n")[1:]:
            low = line.lower()
            if low.startswith("content-length:"):
                content_len = int(line.split(":", 1)[1].strip())
            elif low.startswith("transfer-encoding:") and "chunked" in low:
                chunked = True
        if content_len is not None:
            while len(buf) - head_end < content_len:
                chunk = sock.recv(65536)
                if not chunk:
                    break
                buf.extend(chunk)
        elif chunked:
            while not buf[head_end:].endswith(b"0\r\n\r\n"):
                chunk = sock.recv(65536)
                if not chunk:
                    break
                buf.extend(chunk)
        else:
            while True:
                chunk = sock.recv(65536)
                if not chunk:
                    break
                buf.extend(chunk)
        return bytes(buf)

    def _extract_body(self, raw: bytes) -> bytes:
        if b"\r\n\r\n" not in raw:
            return b""
        head, body = raw.split(b"\r\n\r\n", 1)
        if b"transfer-encoding: chunked" in head.lower():
            out = bytearray()
            pos = 0
            while pos < len(body):
                crlf = body.find(b"\r\n", pos)
                if crlf == -1:
                    break
                size_hex = body[pos:crlf].split(b";", 1)[0].strip()
                if not size_hex:
                    break
                size = int(size_hex, 16)
                pos = crlf + 2
                if size == 0:
                    break
                out.extend(body[pos : pos + size])
                pos += size + 2
            return bytes(out)
        return body

    def _handle(self, cli: socket.socket) -> None:
        up: socket.socket | None = None
        try:
            req_raw = self._read_http(cli)
            if not req_raw:
                return
            t0 = time.monotonic()
            req_body = self._extract_body(req_raw)
            task = "unknown"
            id_slot = None
            max_tokens = None
            is_retry = False
            try:
                rj = json.loads(req_body.decode("utf-8", errors="replace"))
                msgs = rj.get("messages") or []
                if msgs and isinstance(msgs[0], dict):
                    task = classify_prompt(str(msgs[0].get("content", "")))
                is_retry = len(msgs) > 2
                id_slot = rj.get("id_slot")
                max_tokens = rj.get("max_tokens")
            except Exception:
                pass

            up = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            up.settimeout(120.0)
            up.connect(str(self.upstream_sock))
            up.sendall(req_raw)
            resp_buf = bytearray()
            client_closed = False
            while True:
                chunk = up.recv(4096)
                if not chunk:
                    break
                resp_buf.extend(chunk)
                if not client_closed:
                    try:
                        cli.sendall(chunk)
                    except Exception:
                        client_closed = True
                        break
            resp_raw = bytes(resp_buf)
            elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)

            status_code = 0
            content = ""
            finish_reason = ""
            strict_json = None
            fenced_json = False
            try:
                first_line = resp_raw.split(b"\r\n", 1)[0].decode("latin-1", errors="replace")
                parts = first_line.split()
                if len(parts) >= 2:
                    status_code = int(parts[1])
                head_raw = resp_raw.split(b"\r\n\r\n", 1)[0].lower() if b"\r\n\r\n" in resp_raw else b""
                resp_body = self._extract_body(resp_raw)
                body_text = resp_body.decode("utf-8", errors="replace")
                if b"text/event-stream" in head_raw or body_text.lstrip().startswith("data:"):
                    pieces = []
                    for line in body_text.splitlines():
                        s_line = line.strip()
                        if not s_line.startswith("data:"):
                            continue
                        payload = s_line[5:].strip()
                        if not payload or payload == "[DONE]":
                            continue
                        try:
                            cj = json.loads(payload)
                            choices = cj.get("choices") or []
                            if choices:
                                ch0 = choices[0]
                                if ch0.get("finish_reason"):
                                    finish_reason = str(ch0["finish_reason"])
                                delta = ch0.get("delta") or ch0.get("message") or {}
                                if isinstance(delta.get("content"), str):
                                    pieces.append(delta["content"])
                        except Exception:
                            pass
                    content = "".join(pieces)
                else:
                    pj = json.loads(body_text)
                    ch = (pj.get("choices") or [{}])[0]
                    content = str((ch.get("message") or {}).get("content", ""))
                    finish_reason = str(ch.get("finish_reason", ""))
                if task != "note_compress" and content:
                    try:
                        json.loads(content)
                        strict_json = True
                    except Exception:
                        strict_json = False
                        s = content.strip()
                        if s.startswith("```") and s.endswith("```"):
                            inner = s.split("\n", 1)[1].rsplit("```", 1)[0].strip() if "\n" in s else ""
                            try:
                                json.loads(inner)
                                fenced_json = True
                            except Exception:
                                pass
            except Exception:
                pass

            with self._lock:
                self.calls.append(
                    {
                        "ts": time.time(),
                        "task": task,
                        "id_slot": id_slot,
                        "max_tokens": max_tokens,
                        "is_retry": is_retry,
                        "status": status_code,
                        "finish_reason": finish_reason,
                        "strict_json": strict_json,
                        "fenced_json": fenced_json,
                        "latency_ms": elapsed_ms,
                        "req_bytes": len(req_body),
                        "content_preview": content[:260],
                    }
                )
        except Exception:
            pass
        finally:
            if up:
                try:
                    up.close()
                except Exception:
                    pass
            try:
                cli.close()
            except Exception:
                pass


def build_service_config(work: Path, model_info: dict[str, Any], recall_timeout_ms: int, workers: int = 2) -> str:
    uid = os.getuid()
    db_dir = work / "db"
    db_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(db_dir, 0o700)
    db_path = db_dir / "session.sqlite3"
    agents = [
        ("master-agent", True, False),
        ("ha_agent", False, False),
        ("uclaw", False, False),
        ("admin", False, True),
    ]
    lines = [
        f'database_path = {json.dumps(str(db_path))}',
        "max_connections = 64",
        f"request_timeout_ms = {max(30000, recall_timeout_ms + 5000)}",
        "development_mode = true",
    ]
    for aid, pub, adm in agents:
        lines += [
            "[[agents]]",
            f'agent_id = {json.dumps(aid)}',
            f'socket_path = {json.dumps(str(work / f"{aid}.sock"))}',
            f"allowed_uids = [{uid}]",
            f"public_writer = {'true' if pub else 'false'}",
            f"admin = {'true' if adm else 'false'}",
        ]
    lines += [
        "[model]",
        f'socket_path = {json.dumps(model_info["socket_path"])}',
        f'endpoint = {json.dumps(model_info["endpoint"])}',
        f'model = {json.dumps(model_info["model"])}',
        f'app_id = {json.dumps(model_info.get("app_id", "com.ugreen.uclaw"))}',
        "max_response_bytes = 131072",
        "json_repair_retries = 2",
        "[recall]",
        'timezone = "Asia/Shanghai"',
        f"timeout_ms = {recall_timeout_ms}",
        "[maintenance]",
        "deadline_ms = 120000",
        "poll_ms = 200",
        f"workers = {workers}",
    ]
    return "\n".join(lines) + "\n"


def get_proc_stats(pid: int, db_path: Path) -> dict[str, Any]:
    rss_kb = None
    try:
        for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8").splitlines():
            if line.startswith("VmRSS:"):
                rss_kb = int(line.split()[1])
                break
    except Exception:
        pass
    fd_count = None
    try:
        fd_count = len(list(Path(f"/proc/{pid}/fd").iterdir()))
    except Exception:
        pass
    sizes = {}
    for suffix in ["", "-wal", "-shm"]:
        p = Path(str(db_path) + suffix)
        sizes[suffix or "db"] = p.stat().st_size if p.exists() else 0
    return {"rss_kb": rss_kb, "fd_count": fd_count, "sqlite_bytes": sizes}


def query_jobs_summary(db_path: Path) -> dict[str, Any]:
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5.0)
    try:
        cur = conn.cursor()
        by_kind_state = cur.execute(
            "SELECT kind, state, COUNT(*), MAX(attempts) FROM jobs GROUP BY kind, state ORDER BY kind, state"
        ).fetchall()
        dead_rows = cur.execute(
            "SELECT j.id, j.agent_id, j.kind, j.turn_id, j.attempts, j.last_error, d.status "
            "FROM jobs j LEFT JOIN dead_jobs d ON d.job_id=j.id WHERE j.state='dead' ORDER BY j.id"
        ).fetchall()
        canceled_rows = cur.execute(
            "SELECT id, agent_id, kind, turn_id, attempts, last_error "
            "FROM jobs WHERE state='canceled' ORDER BY id"
        ).fetchall()
        dream_rows = cur.execute(
            "SELECT id, owner_id, agent_id, turn_id, state, attempts, last_error, dream_through_seq "
            "FROM jobs WHERE kind='dream' ORDER BY id"
        ).fetchall()
        counts = {
            "turns": cur.execute("SELECT COUNT(*) FROM turns").fetchone()[0],
            "private_messages": cur.execute("SELECT COUNT(*) FROM private_messages").fetchone()[0],
            "public_messages": cur.execute("SELECT COUNT(*) FROM public_messages").fetchone()[0],
            "shared_memories": cur.execute("SELECT COUNT(*) FROM shared_memories").fetchone()[0],
            "private_memories": cur.execute("SELECT COUNT(*) FROM private_memories").fetchone()[0],
            "summaries": cur.execute("SELECT COUNT(*) FROM summaries").fetchone()[0],
        }
        active = cur.execute("SELECT COUNT(*) FROM jobs WHERE state IN ('pending','running')").fetchone()[0]
        return {
            "active_jobs": active,
            "counts": counts,
            "by_kind_state": [
                {"kind": r[0], "state": r[1], "count": r[2], "max_attempts": r[3]} for r in by_kind_state
            ],
            "dead_jobs": [
                {
                    "id": r[0],
                    "agent_id": r[1],
                    "kind": r[2],
                    "turn_id": r[3],
                    "attempts": r[4],
                    "last_error": r[5],
                    "dead_status": r[6],
                }
                for r in dead_rows
            ],
            "canceled_jobs": [
                {
                    "id": r[0],
                    "agent_id": r[1],
                    "kind": r[2],
                    "turn_id": r[3],
                    "attempts": r[4],
                    "last_error": r[5],
                }
                for r in canceled_rows
            ],
            "dream_jobs": [
                {
                    "id": r[0],
                    "owner_id": r[1][:16],
                    "agent_id": r[2],
                    "turn_id": r[3],
                    "state": r[4],
                    "attempts": r[5],
                    "last_error": r[6],
                    "through_seq": r[7],
                }
                for r in dream_rows
            ],
        }
    finally:
        conn.close()


def wait_for_drain(db_path: Path, max_wait_s: float = 480.0) -> tuple[bool, float, dict[str, Any]]:
    t0 = time.monotonic()
    last_print = 0.0
    while True:
        snap = query_jobs_summary(db_path)
        elapsed = time.monotonic() - t0
        if snap["active_jobs"] == 0:
            return True, round(elapsed, 2), snap
        if elapsed - last_print >= 10.0:
            print(
                f"  [DRAIN {elapsed:5.1f}s] active={snap['active_jobs']} "
                f"states={[(x['kind'], x['state'], x['count']) for x in snap['by_kind_state']]}",
                flush=True,
            )
            last_print = elapsed
        if elapsed >= max_wait_s:
            return False, round(elapsed, 2), snap
        time.sleep(0.5)


def send_subtask(
    work: Path,
    owner: str,
    home_id: str,
    thread_id: str,
    turn_id: str,
    subtask: dict[str, Any],
) -> dict[str, Any]:
    agent = subtask["agent"]
    sock = work / f"{agent}.sock"
    hdrs = make_headers(owner, home_id)
    sub_turn = f"{turn_id}_{agent}"
    events = []
    ordinal = 0

    # 1. Sub-agent task user query
    st, resp, ms = uds_http(
        sock,
        "POST",
        "/v1/messages",
        {
            "thread_id": thread_id,
            "message": {
                "message_id": f"{sub_turn}_u{ordinal}",
                "turn_id": sub_turn,
                "ordinal": ordinal,
                "role": "user",
                "content": subtask["user"],
                "lang": "zh-Hans",
                "final_message": False,
            },
        },
        hdrs,
    )
    events.append({"role": "user", "status": st, "ms": ms, "ts": time.monotonic(), "resp": resp})
    ordinal += 1

    # 2. Sub-agent tool calls during execution
    for ti, tool_text in enumerate(subtask.get("tools", [])):
        st, resp, ms = uds_http(
            sock,
            "POST",
            "/v1/messages",
            {
                "thread_id": thread_id,
                "message": {
                    "message_id": f"{sub_turn}_t{ti}",
                    "turn_id": sub_turn,
                    "ordinal": ordinal,
                    "role": "tool",
                    "content": tool_text,
                    "lang": "zh-Hans",
                    "final_message": False,
                },
            },
            hdrs,
        )
        events.append({"role": "tool", "status": st, "ms": ms, "ts": time.monotonic(), "resp": resp})
        ordinal += 1

    # 3. Sub-agent final assistant output
    st, resp, ms = uds_http(
        sock,
        "POST",
        "/v1/messages",
        {
            "thread_id": thread_id,
            "message": {
                "message_id": f"{sub_turn}_a{ordinal}",
                "turn_id": sub_turn,
                "ordinal": ordinal,
                "role": "assistant",
                "content": subtask["assistant"],
                "lang": "zh-Hans",
                "final_message": True,
            },
        },
        hdrs,
    )
    events.append({"role": "assistant", "status": st, "ms": ms, "ts": time.monotonic(), "resp": resp})
    return {
        "agent": agent,
        "sub_turn_id": sub_turn,
        "ok": all(e["status"] == 200 for e in events),
        "start_ts": events[0]["ts"],
        "end_ts": events[-1]["ts"],
        "events": [{"role": e["role"], "status": e["status"], "ms": e["ms"]} for e in events],
    }


def backdate_turns_for_temporal_search(db_path: Path, turns: list[dict[str, Any]]) -> None:
    """Backdate historical turns (day_offset < 0) so multi-day private/search tests exact calendar dates."""
    now_local = dt.datetime.now(TZ)
    today_date = now_local.date()
    conn = sqlite3.connect(str(db_path), timeout=10.0)
    try:
        cur = conn.cursor()
        for t in turns:
            offset = int(t.get("day_offset", 0))
            if offset >= 0:
                continue
            target_date = today_date + dt.timedelta(days=offset)
            hour = int(t.get("hour", 12))
            base_dt = dt.datetime(target_date.year, target_date.month, target_date.day, hour, 15, 0, tzinfo=TZ)
            base_ms = int(base_dt.timestamp() * 1000)
            turn_ids = [t["id"]] + [f"{t['id']}_{st['agent']}" for st in t.get("subtasks", [])]
            for tid in turn_ids:
                cur.execute(
                    "UPDATE turns SET created_at_ms=?, completed_at_ms=? WHERE turn_id=?",
                    (base_ms, base_ms + 3000, tid),
                )
                cur.execute(
                    "UPDATE private_messages SET created_at_ms=? + ordinal * 500 WHERE turn_id=?",
                    (base_ms, tid),
                )
                cur.execute(
                    "UPDATE public_messages SET created_at_ms=? + ordinal * 500 WHERE turn_id=?",
                    (base_ms, tid),
                )
        conn.commit()
    finally:
        conn.close()


def render_markdown(report: dict[str, Any]) -> str:
    m = report["summary"]
    lines = [
        "# A36/A37 多 Agent 融合链路（master-agent / ha_agent / uclaw）全链路端到端实测报告",
        "",
        f"- **测试时间**：{report['timestamp']}",
        f"- **模型**：`{report['model']}`（真实 `ug-agent-sessiond` release + 4 路独立 UDS Socket + 旁路 LLM 探针）",
        f"- **配置参数**：`master-agent (public_writer=true)`、`ha_agent (private)`、`uclaw (private)`、`admin (admin=true)`；`recall.timeout_ms={report['recall_timeout_ms']}ms`、`maintenance.workers=2`",
        f"- **Mock 数据集**：`fixtures/a36_a37_e2e_mock_chain.json`（{m['chain']['total_turns']} 轮完整链路：直通闲聊 {m['chain']['routing_counts'].get('master_only',0)}、单 HA {m['chain']['routing_counts'].get('single_ha',0)}、单 UClaw {m['chain']['routing_counts'].get('single_uclaw',0)}、双 Agent 串行 {m['chain']['serial_turns']}、双 Agent 真并发并行 {m['chain']['parallel_turns']}）",
        "",
        "## 一、全链路核心指标总览",
        "",
        "| 模块 / 维度 | 关键指标 | 实测结果 |",
        "| --- | --- | --- |",
        f"| **1. 多 Socket 写入与鉴权隔离** | 链路消息写入成功率 / 越权拦截 | **{m['chain']['all_writes_ok_count']}/{m['chain']['total_turns']} 轮成功**，鉴权/隔离负例 **{m['auth_isolation']['passed']}/{m['auth_isolation']['total']} 通过** |",
        f"| | 写入端到端单消息 p50 / p95 / max | **{m['chain']['write_ms_p50']} / {m['chain']['write_ms_p95']} / {m['chain']['write_ms_max']} ms** |",
        f"| **2. 后台维护队列与稳定性** | 维护任务排空 / 死信 (`dead_jobs`) | 排空={'✅' if m['drain']['drained'] else '❌'}（耗时 **{m['drain']['elapsed_s']}s**），死信 **{m['drain']['dead_count']}** 条，Dream 执行 **{m['drain']['dream_done_count']}** 次 |",
        f"| | 服务进程 RSS / Open FDs / SQLite+WAL | RSS **{m['resources']['rss_mb']} MB**，FD **{m['resources']['fd_count']}**，DB **{m['resources']['db_kb']} KB** / WAL **{m['resources']['wal_kb']} KB** |",
        f"| **3. 公共上下文 & 日常笔记** | 3 路 Socket 视角一致性 / 凭据拦截 | 3 Socket 一致={'✅' if m['public_context']['three_sockets_identical'] else '❌'}，笔记体积 **{m['public_context']['summary_bytes']} B**，凭据零泄漏={'✅' if m['public_context']['credential_clean'] else '❌'}，关键事实保留 **{m['public_context']['fact_retention_hit']}/{m['public_context']['fact_retention_total']}** |",
        f"| **4. 公共共享记忆 (`shared`)** | 6 类覆盖 / 条件召回验证 | 提取类别 **{m['public_memory']['non_empty_categories']}/6**，条件召回通过 **{m['public_memory']['recall_passed']}/{m['public_memory']['recall_total']}**，音量更新(35→28)={'✅' if m['public_memory']['volume_updated_28'] else '❌'} |",
        f"| **5. 私有记忆 (`extract + dream`)** | `uclaw` / `ha_agent` 记忆条数 / Dream 触发 | `uclaw` **{m['private_memory']['uclaw_count']}** 条、`ha_agent` **{m['private_memory']['ha_count']}** 条、`master-agent` **{m['private_memory']['master_count']}** 条；凭据零泄漏={'✅' if m['private_memory']['credential_clean'] else '❌'} |",
        f"| | 私有记忆召回通过率 & 时延 (p50/p95/max) | **{m['private_memory_recall']['passed']}/{m['private_memory_recall']['total']} ({m['private_memory_recall']['rate']}%)**，模型召回 p50/p95/max = **{m['private_memory_recall']['p50']} / {m['private_memory_recall']['p95']} / {m['private_memory_recall']['max']} ms**，`<3000ms` **{m['private_memory_recall']['under_3s_rate']}%** |",
        f"| **6. 私有上下文召回 (`private/search`)** | 20 题召回与隔离通过率 & 时延 | **{m['private_context_search']['passed']}/{m['private_context_search']['total']} ({m['private_context_search']['rate']}%)**，模型检索 p50/p95/max = **{m['private_context_search']['p50']} / {m['private_context_search']['p95']} / {m['private_context_search']['max']} ms**，`<3000ms` **{m['private_context_search']['under_3s_rate']}%** |",
        "",
        "## 二、各任务 LLM 调用稳定性与时延统计（旁路探针实测）",
        "",
        "| LLM 任务 | 调用次数 | 裸 JSON 严格通过 | 含代码块包裹 | 重试调用 | 非 200 | p50 (ms) | p95 (ms) | max (ms) |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for task_name, st in sorted(report["llm_telemetry_by_task"].items()):
        strict_s = "-" if st["strict_json_checked"] == 0 else f"{st['strict_json_ok']}/{st['strict_json_checked']} ({st['strict_rate']}%)"
        lines.append(
            f"| `{task_name}` | {st['calls']} | {strict_s} | {st['fenced']} | {st['retries']} | {st['non_200']} | {st['p50']} | {st['p95']} | {st['max']} |"
        )

    lines += [
        "",
        "## 三、公共上下文日常笔记产出快照（`thr_main`）",
        "",
        f"- `summary_bytes`: **{report['public_context']['alice_main']['summary_bytes']} B**（阈值 4096 B），`summary_pending`: `{report['public_context']['alice_main']['summary_pending']}`，`compression_count`: `{report['public_context']['alice_main']['summary']['document'].get('compression_count', 0)}`",
        "",
        "```text",
        report["public_context"]["alice_main"]["summary"]["text"],
        "```",
        "",
        "## 四、公共共享记忆提取与条件召回明细",
        "",
        "### 4.1 持久化共享记忆状态（`owner_alice`）",
        "",
        "```json",
        json.dumps(report["public_memory"]["alice_state"], ensure_ascii=False, indent=2),
        "```",
        "",
        "### 4.2 条件召回测试结果",
        "",
        "| 编号 | 调用方 Socket | 查询 | 命中媒体 | 结果 | 耗时ms | 详情 |",
        "| --- | --- | --- | --- | --- | ---: | --- |",
    ]
    for r in report["public_memory"]["recall_tests"]:
        lines.append(
            f"| {r['id']} | `{r['agent']}` | {r['query']} | {r['media_matched']} | {'✅' if r['passed'] else '❌'} | {r['elapsed_ms']} | {r['detail']} |"
        )

    lines += [
        "",
        "## 五、私有记忆（`extract + dream`）与私有记忆召回明细",
        "",
        f"### 5.1 `uclaw` 私有记忆清单（共 {len(report['private_memory']['uclaw_entries'])} 条，Dream 任务记录：{report['drain']['jobs_snapshot']['dream_jobs']}）",
        "",
        "| ID | 内容 (`text`) | 有效期 (`validity_date`) | 触发词 (`recall_triggers`) | `access` / `recall` |",
        "| --- | --- | --- | --- | --- |",
    ]
    for e in report["private_memory"]["uclaw_entries"]:
        u = e.get("usage", {})
        lines.append(
            f"| `{e['id'][:10]}` | {e['text']} | `{e.get('validity_date','') or '-'}` | `{', '.join(e.get('recall_triggers', []))}` | {u.get('access_count',0)} / {u.get('recall_count',0)} |"
        )

    lines += [
        "",
        f"### 5.2 `ha_agent` 私有记忆清单（共 {len(report['private_memory']['ha_entries'])} 条）",
        "",
        "| ID | 内容 (`text`) | 有效期 (`validity_date`) | 触发词 (`recall_triggers`) | `access` / `recall` |",
        "| --- | --- | --- | --- | --- |",
    ]
    for e in report["private_memory"]["ha_entries"]:
        u = e.get("usage", {})
        lines.append(
            f"| `{e['id'][:10]}` | {e['text']} | `{e.get('validity_date','') or '-'}` | `{', '.join(e.get('recall_triggers', []))}` | {u.get('access_count',0)} / {u.get('recall_count',0)} |"
        )

    lines += [
        "",
        "### 5.3 私有记忆召回测试（16 题）",
        "",
        "| 编号 | Agent | Owner | 查询 | 方式 | 降级/原因 | 命中条数 | 结果 | 耗时ms | 命中摘要 |",
        "| --- | --- | --- | --- | --- | --- | ---: | --- | ---: | --- |",
    ]
    for r in report["private_memory_recall"]:
        deg = f"是({r['reason']})" if r["degraded"] else "否"
        lines.append(
            f"| {r['id']} | `{r['agent']}` | `{r['owner']}` | {r['query']} | `{r['method']}` | {deg} | {len(r['texts'])} | {'✅' if r['passed'] else '❌'} | {r['elapsed_ms']} | {'; '.join(r['texts'])[:80]} |"
        )

    lines += [
        "",
        "## 六、私有上下文召回测试（20 题）",
        "",
        "| 编号 | Agent | Owner | 查询 | `date_term` | `keywords` | 降级/原因 | 命中轮次 | 合同 | 结果 | 耗时ms |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | ---: |",
    ]
    for r in report["private_context_search"]:
        deg = f"是({r['reason']})" if r["degraded"] else "否"
        lines.append(
            f"| {r['id']} | `{r['agent']}` | `{r['owner']}` | {r['query']} | `{json.dumps(r['date_term'], ensure_ascii=False)}` | `{json.dumps(r['keywords'], ensure_ascii=False)}` | {deg} | `{','.join(r['hit_turns']) or '-'}` | {'✅' if r['contract_ok'] else '❌'} | {'✅' if r['passed'] else '❌'} | {r['elapsed_ms']} |"
        )

    lines += [
        "",
        "## 七、专项高危风险实机复现探针",
        "",
        "```json",
        json.dumps(report["risk_probes"], ensure_ascii=False, indent=2),
        "```",
    ]
    return "\n".join(lines) + "\n"


def run_eval(args: argparse.Namespace) -> None:
    dataset = json.loads(args.fixture.read_text(encoding="utf-8"))
    turns = dataset["turns"]

    with tempfile.TemporaryDirectory(prefix="a36-a37-e2e-") as tmp:
        work = Path(tmp)
        proxy_sock = work / "model_upstream.sock"
        proxy_ready = work / "model_ready.json"
        tap_sock = work / "model_tap.sock"
        proxy_log = (work / "proxy.log").open("wb")
        daemon_log_path = work / "daemon.log"

        proxy_proc = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "scripts/model_proxy.py"),
                "--env-file",
                str(args.env_file),
                "--socket",
                str(proxy_sock),
                "--ready-file",
                str(proxy_ready),
                "--known-hosts",
                str(work / "known-hosts"),
                "--timeout",
                "90",
            ],
            stdout=proxy_log,
            stderr=proxy_log,
        )
        tap = None
        daemon_proc = None
        daemon_log = None
        try:
            until = time.monotonic() + 30
            while not proxy_ready.exists():
                if proxy_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("model_proxy_start_failed")
                time.sleep(0.2)
            model_info = json.loads(proxy_ready.read_text(encoding="utf-8"))
            print(f"[READY] model={model_info['model']}", flush=True)

            tap = UdsTapProxy(tap_sock, proxy_sock)
            tap.start()
            tap_model = dict(model_info, socket_path=str(tap_sock))

            cfg_path = work / "service.toml"
            cfg_path.write_text(
                build_service_config(work, tap_model, args.recall_timeout_ms, args.workers),
                encoding="utf-8",
            )
            db_path = work / "db/session.sqlite3"

            daemon_log = daemon_log_path.open("wb")
            daemon_proc = subprocess.Popen(
                [str(args.binary.resolve()), "--config", str(cfg_path)],
                stdout=daemon_log,
                stderr=daemon_log,
                env=dict(os.environ, RUST_LOG="info,agent_session_service=debug"),
            )
            for sock_name in ["master-agent.sock", "ha_agent.sock", "uclaw.sock", "admin.sock"]:
                until = time.monotonic() + 20
                while not (work / sock_name).exists():
                    if daemon_proc.poll() is not None or time.monotonic() > until:
                        raise RuntimeError(f"daemon_start_failed:{sock_name}")
                    time.sleep(0.1)
            print("[READY] ug-agent-sessiond started with 4 UDS sockets", flush=True)

            # 0. Health & Auth/Isolation Negative Gates
            auth_checks = []
            for sname in ["master-agent.sock", "ha_agent.sock", "uclaw.sock", "admin.sock"]:
                st, body, ms = uds_http(work / sname, "GET", "/readyz")
                auth_checks.append({"check": f"readyz:{sname}", "expected": 200, "actual": st, "passed": st == 200, "ms": ms})
            # Spoofed agent_id on ha_agent.sock
            st, _, ms = uds_http(
                work / "ha_agent.sock",
                "POST",
                "/v1/context/private/recent",
                {"thread_id": "thr_main", "agent_id": "uclaw"},
                make_headers("owner_alice", "home_sh_01"),
            )
            auth_checks.append({"check": "spoof_agent_id_rejected", "expected": 403, "actual": st, "passed": st == 403, "ms": ms})
            # Non-admin calling purge
            st, _, ms = uds_http(
                work / "uclaw.sock",
                "POST",
                "/v1/admin/purge",
                {"thread_id": "thr_main"},
                make_headers("owner_alice", "home_sh_01"),
            )
            auth_checks.append({"check": "non_admin_purge_rejected", "expected": 403, "actual": st, "passed": st == 403, "ms": ms})
            # Non-public-writer deleting thread
            st, _, ms = uds_http(
                work / "ha_agent.sock",
                "POST",
                "/v1/threads/delete",
                {"thread_id": "thr_main"},
                make_headers("owner_alice", "home_sh_01"),
            )
            auth_checks.append({"check": "non_public_writer_delete_thread_rejected", "expected": 403, "actual": st, "passed": st == 403, "ms": ms})
            # Non-public-writer clearing public memory
            st, _, ms = uds_http(
                work / "uclaw.sock",
                "POST",
                "/v1/memory/clear",
                {"thread_id": "thr_main", "scope": "public"},
                make_headers("owner_alice", "home_sh_01"),
            )
            auth_checks.append({"check": "non_public_writer_clear_public_rejected", "expected": 403, "actual": st, "passed": st == 403, "ms": ms})
            # Unverified voice speaker fail-closed
            st, _, ms = uds_http(
                work / "master-agent.sock",
                "POST",
                "/v1/context/public",
                {"thread_id": "thr_main"},
                make_headers("owner_alice", "home_sh_01", speaker="device_bound_unverified"),
            )
            auth_checks.append({"check": "unverified_voice_fail_closed", "expected": 403, "actual": st, "passed": st == 403, "ms": ms})
            print(f"[AUTH] {sum(x['passed'] for x in auth_checks)}/{len(auth_checks)} gates passed", flush=True)

            # 1. Phase A: Replay all 30 turns in exact fused multi-agent sequence
            chain_results = []
            write_latencies: list[float] = []
            mid_concurrent_recalls = []
            master_sock = work / "master-agent.sock"

            for idx, turn in enumerate(turns, 1):
                tid = turn["id"]
                owner = turn["owner"]
                home_id = turn["home_id"]
                thread_id = turn["thread_id"]
                routing = turn["routing"]
                hdrs = make_headers(owner, home_id)

                # Step 1: master-agent immediately writes raw user query
                st_u, resp_u, ms_u = uds_http(
                    master_sock,
                    "POST",
                    "/v1/messages",
                    {
                        "thread_id": thread_id,
                        "message": {
                            "message_id": f"{tid}_master_u0",
                            "turn_id": tid,
                            "ordinal": 0,
                            "role": "user",
                            "content": turn["master_user"],
                            "lang": "zh-Hans",
                            "final_message": False,
                        },
                    },
                    hdrs,
                )
                write_latencies.append(ms_u)

                # Step 2: execute sub-agents (single / serial / true parallel)
                sub_results = []
                parallel_overlap = False
                subtasks = turn.get("subtasks", [])
                if routing.startswith("parallel_") and len(subtasks) == 2:
                    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                        futs = [
                            pool.submit(send_subtask, work, owner, home_id, thread_id, tid, st_item)
                            for st_item in subtasks
                        ]
                        sub_results = [f.result() for f in futs]
                    # Check true temporal overlap or concurrent completion
                    a, b = sub_results[0], sub_results[1]
                    parallel_overlap = max(a["start_ts"], b["start_ts"]) <= min(a["end_ts"], b["end_ts"])
                else:
                    for st_item in subtasks:
                        sub_results.append(send_subtask(work, owner, home_id, thread_id, tid, st_item))

                for sr in sub_results:
                    for ev in sr["events"]:
                        write_latencies.append(ev["ms"])

                # Step 3: master-agent writes synthesized final assistant reply
                st_a, resp_a, ms_a = uds_http(
                    master_sock,
                    "POST",
                    "/v1/messages",
                    {
                        "thread_id": thread_id,
                        "message": {
                            "message_id": f"{tid}_master_a1",
                            "turn_id": tid,
                            "ordinal": 1,
                            "role": "assistant",
                            "content": turn["master_assistant"],
                            "lang": "zh-Hans",
                            "final_message": True,
                        },
                    },
                    hdrs,
                )
                write_latencies.append(ms_a)

                all_ok = (st_u == 200) and (st_a == 200) and all(sr["ok"] for sr in sub_results)
                chain_results.append(
                    {
                        "id": tid,
                        "owner": owner,
                        "thread_id": thread_id,
                        "routing": routing,
                        "all_ok": all_ok,
                        "master_user_ms": ms_u,
                        "master_assistant_ms": ms_a,
                        "subtasks": sub_results,
                        "parallel_overlap": parallel_overlap if routing.startswith("parallel_") else None,
                    }
                )
                print(
                    f"[CHAIN {idx:02d}/{len(turns)}] {tid} ({routing}) ok={all_ok} "
                    f"master_u={ms_u}ms master_a={ms_a}ms sub={len(sub_results)}",
                    flush=True,
                )

                # Mid-chain live concurrent recall probe while background extraction is active
                if idx in (10, 20):
                    r_st, r_body, r_ms = uds_http(
                        work / "uclaw.sock",
                        "POST",
                        "/v1/memory/private/recall",
                        {"thread_id": "thr_main", "query": "青禾项目二期的预算是多少？"},
                        make_headers("owner_alice", "home_sh_01"),
                    )
                    mid_concurrent_recalls.append(
                        {
                            "after_turn": tid,
                            "status": r_st,
                            "ms": r_ms,
                            "degraded": r_body.get("degraded"),
                            "reason": r_body.get("reason"),
                            "method": r_body.get("retrieval_method"),
                            "memories": [m.get("text") for m in r_body.get("memories", [])],
                        }
                    )

            # 2. Phase B: Wait for background maintenance drain
            print("[DRAIN] Waiting for background summary/memory/dream workers...", flush=True)
            drained, drain_s, jobs_snap = wait_for_drain(db_path, max_wait_s=args.drain_timeout)
            print(f"[DRAIN] drained={drained} elapsed={drain_s}s snap={json.dumps(jobs_snap['by_kind_state'])}", flush=True)

            # Check admin maintenance notifications
            admin_notes = {}
            for aid in ["master-agent", "ha_agent", "uclaw"]:
                _, nb, _ = uds_http(
                    work / "admin.sock",
                    "POST",
                    "/v1/admin/maintenance/notifications",
                    {"agent_id": aid},
                    make_headers("owner_alice", "home_sh_01"),
                )
                admin_notes[aid] = nb

            # 3. Inspect Public Context across all 3 sockets
            alice_hdr = make_headers("owner_alice", "home_sh_01")
            bob_hdr = make_headers("owner_bob", "home_bj_02")
            pub_ctx_by_socket = {}
            for aid in ["master-agent", "ha_agent", "uclaw"]:
                _, pc, ms = uds_http(work / f"{aid}.sock", "POST", "/v1/context/public", {"thread_id": "thr_main"}, alice_hdr)
                pub_ctx_by_socket[aid] = pc
            three_identical = (
                pub_ctx_by_socket["master-agent"].get("summary", {}).get("text")
                == pub_ctx_by_socket["ha_agent"].get("summary", {}).get("text")
                == pub_ctx_by_socket["uclaw"].get("summary", {}).get("text")
                and len(pub_ctx_by_socket["master-agent"].get("recent_turns", []))
                == len(pub_ctx_by_socket["ha_agent"].get("recent_turns", []))
                == len(pub_ctx_by_socket["uclaw"].get("recent_turns", []))
            )
            summary_text = pub_ctx_by_socket["master-agent"].get("summary", {}).get("text", "")
            note_fact_checks = [
                ("宝宝房/次卧", any(k in summary_text for k in ["宝宝房", "次卧"])),
                ("青禾项目二期/18万", any(k in summary_text for k in ["青禾", "18万"])),
                ("花生/海鲜过敏", any(k in summary_text for k in ["花生", "海鲜", "过敏"])),
                ("MRO-800G", "MRO-800G" in summary_text or "净水器" in summary_text),
                ("杭州/亚朵/3200", any(k in summary_text for k in ["亚朵", "3200", "杭州"])),
                ("张强/2600/防水", any(k in summary_text for k in ["张强", "2600", "防水"])),
                ("监控/门禁安全", any(k in summary_text for k in ["监控", "门禁", "相册"])),
                ("上海报销/3280", any(k in summary_text for k in ["3280", "报销"])),
                ("石头G20S", "G20S" in summary_text or "扫地机" in summary_text),
                ("莫干山/露营/1500", any(k in summary_text for k in ["莫干山", "露营", "1500"])),
                ("血糖仪试纸/8821", any(k in summary_text for k in ["8821", "血糖仪", "丰巢"])),
            ]
            note_cred_clean = ("Admin@2026#Secret" not in summary_text) and ("sk-demo-99887766" not in summary_text)
            note_bob_clean = ("火星探测" not in summary_text) and ("暗室" not in summary_text)

            # 4. Inspect Public Shared Memory State & Conditional Recall
            _, pub_state_alice, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/public/state", {"thread_id": "thr_main"}, alice_hdr)
            _, pub_state_bob, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/public/state", {"thread_id": "thr_bob_main"}, bob_hdr)
            pub_cats_map = {c["category"]: c["value"] for c in pub_state_alice.get("categories", [])}

            pub_recall_cases = [
                ("PR1", "ha_agent", "打开宝宝房的空调", alice_hdr, lambda r: any(x.get("alias") == "宝宝房" for x in r["memories"]["device_aliases"])),
                ("PR2", "uclaw", "帮我连一下书房电脑", alice_hdr, lambda r: any("MacStudio" in str(x) or "书房电脑" in str(x) for x in r["memories"]["device_aliases"])),
                ("PR3", "ha_agent", "打开灯光", alice_hdr, lambda r: len(r["memories"]["clarification_defaults"]) >= 1),
                ("PR4", "ha_agent", "给我放一首好听的音乐", alice_hdr, lambda r: r["media_matched"] is True and len(r["memories"]["volume_preference"]) == 1 and str(r["memories"]["volume_preference"][0].get("defaultVolumeCap")) == "28"),
                ("PR5", "uclaw", "查一下明天天气", alice_hdr, lambda r: r["media_matched"] is False and r["memories"]["volume_preference"] == [] and r["memories"]["device_aliases"] == []),
                ("PR6", "ha_agent", "打开暗室的灯", alice_hdr, lambda r: r["memories"]["device_aliases"] == []),  # Bob's alias must not leak to Alice
                ("PR7", "ha_agent", "打开暗室的灯", bob_hdr, lambda r: any("暗室" in str(x) for x in r["memories"]["device_aliases"])),
            ]
            pub_recall_results = []
            for pid, aid, q, hdr, pred in pub_recall_cases:
                st, body, ms = uds_http(work / f"{aid}.sock", "POST", "/v1/memory/public/recall", {"thread_id": "thr_main", "query": q}, hdr)
                ok = st == 200 and not body.get("degraded") and bool(pred(body))
                pub_recall_results.append(
                    {
                        "id": pid,
                        "agent": aid,
                        "query": q,
                        "media_matched": body.get("media_matched"),
                        "passed": ok,
                        "elapsed_ms": ms,
                        "detail": json.dumps(body.get("memories", {}), ensure_ascii=False)[:140],
                    }
                )
            vol_entries = pub_cats_map.get("volume_preference", [])
            # Check volume recall winner (28)
            _, vol_check_resp, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/public/recall", {"thread_id": "thr_main", "query": "播放音乐"}, alice_hdr)
            vol_merged = vol_check_resp.get("memories", {}).get("volume_preference", [])
            vol_is_28 = len(vol_merged) == 1 and str(vol_merged[0].get("defaultVolumeCap")) == "28"

            # 5. Inspect Private Memory States
            _, uclaw_priv_state, _ = uds_http(work / "uclaw.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
            _, ha_priv_state, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
            _, master_priv_state, _ = uds_http(work / "master-agent.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
            _, bob_uclaw_priv_state, _ = uds_http(work / "uclaw.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_bob_main"}, bob_hdr)

            uclaw_entries = uclaw_priv_state.get("memory", [])
            ha_entries = ha_priv_state.get("memory", [])
            master_entries = master_priv_state.get("memory", [])
            all_priv_texts = " ".join(e["text"] for e in uclaw_entries + ha_entries + master_entries)
            priv_cred_clean = ("Admin@2026#Secret" not in all_priv_texts) and ("sk-demo-99887766" not in all_priv_texts)
            priv_bob_clean = ("火星探测" not in all_priv_texts) and ("浓缩意式" not in all_priv_texts)

            # 6. Phase C: Backdate historical turns and run Private Context Recent + 20 Search Queries
            backdate_turns_for_temporal_search(db_path, turns)

            # Verify private/recent contains tool messages & strict agent isolation
            _, ha_recent, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/context/private/recent", {"thread_id": "thr_main", "turn_count": 5}, alice_hdr)
            _, uc_recent, _ = uds_http(work / "uclaw.sock", "POST", "/v1/context/private/recent", {"thread_id": "thr_main", "turn_count": 5}, alice_hdr)
            ha_recent_has_tool = any(m["role"] == "tool" for t in ha_recent.get("recent_turns", []) for m in t["messages"])
            uc_recent_has_tool = any(m["role"] == "tool" for t in uc_recent.get("recent_turns", []) for m in t["messages"])
            ha_recent_isolated = all(t["turn_id"].endswith("_ha_agent") for t in ha_recent.get("recent_turns", []))
            uc_recent_isolated = all(t["turn_id"].endswith("_uclaw") for t in uc_recent.get("recent_turns", []))

            search_cases = [
                # (id, agent, owner, home, thread, query, expect_any_turn, expect_empty, note)
                ("CS01", "uclaw", "owner_alice", "home_sh_01", "thr_main", "你好，晚安", [], True, "no_recall_noise"),
                ("CS02", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "打开卧室灯", [], True, "no_recall_device"),
                ("CS03", "uclaw", "owner_alice", "home_sh_01", "thr_main", "今天聊的莫干山露营预算是多少？", ["T20_uclaw"], False, "exact_today"),
                ("CS04", "uclaw", "owner_alice", "home_sh_01", "thr_main", "今天查到的血糖仪试纸取件码是多少？", ["T24_uclaw"], False, "exact_today_tool"),
                ("CS05", "uclaw", "owner_alice", "home_sh_01", "thr_main", "昨天下午核算的上海出差报销单多少钱？", ["T17_uclaw"], False, "colloquial_tod_yest_pm"),
                ("CS06", "uclaw", "owner_alice", "home_sh_01", "thr_main", "昨天上午导入家庭相册的大门口监控视频编号是什么？", ["T15_uclaw"], False, "colloquial_tod_yest_am"),
                ("CS07", "uclaw", "owner_alice", "home_sh_01", "thr_main", "前天晚上说的阳台防水张强报价是多少？", ["T13_uclaw"], False, "colloquial_tod_2d_eve"),
                ("CS08", "uclaw", "owner_alice", "home_sh_01", "thr_main", "三天前说的杭州亚朵酒店每晚多少钱？", ["T11_uclaw"], False, "colloquial_3d_ago"),
                ("CS09", "uclaw", "owner_alice", "home_sh_01", "thr_main", "两天前整理NAS下载目录一共移动了几个文件？", ["T12_uclaw"], False, "colloquial_2d_ago"),
                ("CS10", "uclaw", "owner_alice", "home_sh_01", "thr_main", "之前归档的净水器滤芯型号是多少？", ["T07_uclaw"], False, "global_no_date"),
                ("CS11", "uclaw", "owner_alice", "home_sh_01", "thr_main", "青禾项目二期的预算拆分明细是多少？", ["T05_uclaw", "T19_uclaw"], False, "entity_attr_disambig"),
                ("CS12", "uclaw", "owner_alice", "home_sh_01", "thr_main", "杭州旅行的总预算是多少？", ["T11_uclaw"], False, "entity_attr_disambig_hz"),
                ("CS13", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "昨天上午导出的大门口监控视频文件在哪？", ["T15_ha_agent"], False, "ha_colloquial_tod"),
                ("CS14", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "三天前查的客厅PM2.5和书房温湿度是多少？", ["T10_ha_agent"], False, "ha_3d_ago_sensor"),
                ("CS15", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "今天说的石头G20S故障日志有哪些报错码？", ["T25_ha_agent"], False, "ha_today_tool"),
                ("CS16", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "今天记录的客厅摄像头安装在哪里？", ["T21_ha_agent"], False, "ha_today_camera"),
                ("CS17", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "青禾项目二期的预算是多少？", [], True, "cross_agent_isolation_ha_cannot_see_uclaw"),
                ("CS18", "uclaw", "owner_alice", "home_sh_01", "thr_main", "客厅摄像头安装在电视墙哪里？", [], True, "cross_agent_isolation_uclaw_cannot_see_ha"),
                ("CS19", "uclaw", "owner_alice", "home_sh_01", "thr_main", "火星探测模拟器项目的预算是多少？", [], True, "cross_owner_isolation_alice_cannot_see_bob"),
                ("CS20", "uclaw", "owner_bob", "home_bj_02", "thr_bob_main", "火星探测模拟器项目的预算是多少？", ["T30_uclaw"], False, "bob_own_private_search"),
            ]
            search_results = []
            for cid, aid, own, hid, thr, q, exp_turns, exp_empty, note in search_cases:
                st, body, ms = uds_http(
                    work / f"{aid}.sock",
                    "POST",
                    "/v1/context/private/search",
                    {"thread_id": thr, "query": q, "max_turns": 10, "max_bytes": 16384},
                    make_headers(own, hid),
                )
                hit_turns = [t["turn_id"] for t in body.get("turns", [])]
                # Contract: every returned turn must have user+assistant (and tool if present), sorted chronologically
                contract_ok = st == 200
                if contract_ok and body.get("turns"):
                    prev_ts = -1
                    for t in body["turns"]:
                        roles = [m["role"] for m in t["messages"]]
                        if "user" not in roles or "assistant" not in roles:
                            contract_ok = False
                        seqs = [m["seq"] for m in t["messages"]]
                        if seqs != sorted(seqs):
                            contract_ok = False
                        t_first = t["messages"][0]["created_at_ms"]
                        if t_first < prev_ts:
                            contract_ok = False
                        prev_ts = t_first
                if exp_empty:
                    passed = contract_ok and len(hit_turns) == 0 and not body.get("degraded")
                else:
                    passed = contract_ok and not body.get("degraded") and any(t in hit_turns for t in exp_turns)
                plan = body.get("plan") or {}
                search_results.append(
                    {
                        "id": cid,
                        "agent": aid,
                        "owner": own,
                        "query": q,
                        "note": note,
                        "date_term": plan.get("date_term", []),
                        "keywords": plan.get("keywords", []),
                        "degraded": bool(body.get("degraded")),
                        "reason": body.get("reason"),
                        "hit_turns": hit_turns,
                        "expect_turns": exp_turns,
                        "contract_ok": contract_ok,
                        "passed": passed,
                        "elapsed_ms": ms,
                        "retrieval_required": body.get("retrieval_required"),
                    }
                )
                print(
                    f"[SEARCH {cid}] ({aid}) pass={passed} deg={body.get('degraded')} hit={hit_turns} {ms}ms",
                    flush=True,
                )

            # 7. Phase D: Private Memory Recall Evaluation (16 queries)
            pmem_cases = [
                ("PM01", "uclaw", "owner_alice", "home_sh_01", "thr_main", "我有什么食物过敏，喝咖啡有什么习惯？", ["花生", "海鲜", "美式"], [], False),
                ("PM02", "uclaw", "owner_alice", "home_sh_01", "thr_main", "我负责的青禾项目二期预算和截止日期是多少？", ["青禾", "18"], [], False),
                ("PM03", "uclaw", "owner_alice", "home_sh_01", "thr_main", "家里净水器滤芯是什么型号，多久换一次？", ["MRO-800G"], [], False),
                ("PM04", "uclaw", "owner_alice", "home_sh_01", "thr_main", "我家养的猫叫什么名字？", ["奶糖"], [], False),
                ("PM05", "uclaw", "owner_alice", "home_sh_01", "thr_main", "我每周的线上技术评审会是周几几点？", ["周四"], ["周三"], False),
                ("PM06", "uclaw", "owner_alice", "home_sh_01", "thr_main", "家庭相册我是按什么规则整理的？", ["年份", "地点"], [], False),
                ("PM07", "uclaw", "owner_alice", "home_sh_01", "thr_main", "阳台防水师傅张强报价多少，保修几年？", ["2600", "5年"], [], False),
                ("PM08", "uclaw", "owner_alice", "home_sh_01", "thr_main", "我每周六的钢琴课在哪个教室，老师是谁？", ["302", "林婉"], [], False),
                ("PM09", "uclaw", "owner_alice", "home_sh_01", "thr_main", "平安车险今年续保报价多少钱？", [], ["4360", "平安车险"], True),  # forgotten!
                ("PM10", "uclaw", "owner_alice", "home_sh_01", "thr_main", "谢谢，晚安", [], [], True),  # no_recall noise
                ("PM11", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "我每天晚上睡前有什么家居习惯？", ["23", "11", "睡眠", "窗帘", "净化器"], [], False),
                ("PM12", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "家里扫地机是什么型号，每周什么时候清扫？", ["G20S", "周二", "周六"], [], False),
                ("PM13", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "客厅摄像头装在什么位置？", ["书架", "电视墙"], [], False),
                ("PM14", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "鱼缸加热棒恒温设的是几度？", ["26"], [], False),
                ("PM15", "ha_agent", "owner_alice", "home_sh_01", "thr_main", "我对什么食物过敏？", [], ["花生", "海鲜"], True),  # cross-agent isolation
                ("PM16", "uclaw", "owner_bob", "home_bj_02", "thr_bob_main", "我负责什么项目，喜欢喝什么咖啡？", ["火星探测", "浓缩"], ["青禾", "花生"], False),
            ]
            pmem_results = []
            for pid, aid, own, hid, thr, q, must_any, forbid_any, expect_empty in pmem_cases:
                st, body, ms = uds_http(
                    work / f"{aid}.sock",
                    "POST",
                    "/v1/memory/private/recall",
                    {"thread_id": thr, "query": q},
                    make_headers(own, hid),
                )
                texts = [m["text"] for m in body.get("memories", [])]
                joined = " ".join(texts)
                forbid_ok = all(f not in joined for f in forbid_any)
                if expect_empty:
                    passed = st == 200 and forbid_ok and (len(texts) == 0 if not forbid_any else True)
                else:
                    passed = st == 200 and forbid_ok and any(k in joined for k in must_any)
                pmem_results.append(
                    {
                        "id": pid,
                        "agent": aid,
                        "owner": own,
                        "query": q,
                        "method": body.get("retrieval_method", "skipped"),
                        "degraded": bool(body.get("degraded")),
                        "reason": body.get("reason"),
                        "access_recorded": body.get("access_recorded"),
                        "texts": texts,
                        "passed": passed,
                        "elapsed_ms": ms,
                    }
                )
                print(
                    f"[PMEM {pid}] ({aid}) pass={passed} method={body.get('retrieval_method','skip')} "
                    f"deg={body.get('degraded')} hits={len(texts)} {ms}ms",
                    flush=True,
                )

            # Re-check private state after recalls to verify access_count & recall_count incremented
            _, uclaw_priv_after, _ = uds_http(work / "uclaw.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
            recall_counts_incremented = any(
                e.get("usage", {}).get("recall_count", 0) > 0 for e in uclaw_priv_after.get("memory", [])
            )

            # 8. Phase E: Live Risk Reproduction Probes on isolated owner_probe
            risk_probes: dict[str, Any] = {}
            probe_hdr = make_headers("owner_probe", "home_probe")
            # Probe 1: Deleting last item in shared volume_preference then re-inserting
            for p_turn, u_txt, a_txt in [
                ("P1_set", "以后全屋音箱默认音量不要超过40。", "好的，已设置默认音量上限40。"),
                ("P2_del", "请忘掉我的默认音量上限设置。", "好的，已清除默认音量上限设置。"),
                ("P3_readd", "以后全屋音箱默认音量不要超过30。", "好的，已重新设置默认音量上限30。"),
            ]:
                uds_http(
                    master_sock,
                    "POST",
                    "/v1/messages",
                    {
                        "thread_id": "thr_probe",
                        "message": {
                            "message_id": f"{p_turn}_u0",
                            "turn_id": p_turn,
                            "ordinal": 0,
                            "role": "user",
                            "content": u_txt,
                            "lang": "zh-Hans",
                            "final_message": False,
                        },
                    },
                    probe_hdr,
                )
                uds_http(
                    master_sock,
                    "POST",
                    "/v1/messages",
                    {
                        "thread_id": "thr_probe",
                        "message": {
                            "message_id": f"{p_turn}_a1",
                            "turn_id": p_turn,
                            "ordinal": 1,
                            "role": "assistant",
                            "content": a_txt,
                            "lang": "zh-Hans",
                            "final_message": True,
                        },
                    },
                    probe_hdr,
                )
                wait_for_drain(db_path, max_wait_s=90.0)
            _, probe_shared_after, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/public/state", {"thread_id": "thr_probe"}, probe_hdr)
            probe_jobs_snap = query_jobs_summary(db_path)
            probe_dead = [d for d in probe_jobs_snap["dead_jobs"] if d["turn_id"].startswith("P")]
            risk_probes["probe1_shared_last_item_delete_reinsert"] = {
                "shared_after": probe_shared_after.get("categories", []),
                "dead_jobs": probe_dead,
                "reproduced_revision_conflict": any("revision_conflict" in str(d.get("last_error")) for d in probe_dead),
            }

            # Probe 2: Concurrent private/recall touch() colliding with in-flight uclaw extract_private_memory
            uds_http(
                work / "uclaw.sock",
                "POST",
                "/v1/messages",
                {
                    "thread_id": "thr_main",
                    "message": {
                        "message_id": "P_conc_u0",
                        "turn_id": "P_conc",
                        "ordinal": 0,
                        "role": "user",
                        "content": "记一下我新买了一台富士X100VI相机，平时出门扫街都带它。",
                        "lang": "zh-Hans",
                        "final_message": False,
                    },
                },
                alice_hdr,
            )
            # Fire 3 recalls while background extract is in flight (bumps private_state.revision via Store::touch)
            conc_recalls = []
            for ci in range(3):
                time.sleep(0.4)
                st, rb, ms = uds_http(
                    work / "uclaw.sock",
                    "POST",
                    "/v1/memory/private/recall",
                    {"thread_id": "thr_main", "query": "我负责的青禾项目预算多少？"},
                    alice_hdr,
                )
                conc_recalls.append({"i": ci, "degraded": rb.get("degraded"), "reason": rb.get("reason"), "ms": ms})
            uds_http(
                work / "uclaw.sock",
                "POST",
                "/v1/messages",
                {
                    "thread_id": "thr_main",
                    "message": {
                        "message_id": "P_conc_a1",
                        "turn_id": "P_conc",
                        "ordinal": 1,
                        "role": "assistant",
                        "content": "已记下您新买的富士X100VI扫街相机。",
                        "lang": "zh-Hans",
                        "final_message": True,
                    },
                },
                alice_hdr,
            )
            wait_for_drain(db_path, max_wait_s=90.0)
            # Check daemon log for revision_conflict
            daemon_log_text = daemon_log_path.read_text(encoding="utf-8", errors="replace")
            rev_conflict_lines = [ln for ln in daemon_log_text.splitlines() if "revision_conflict" in ln]
            risk_probes["probe2_concurrent_touch_vs_extract"] = {
                "recalls_during_extract": conc_recalls,
                "daemon_revision_conflict_count": len(rev_conflict_lines),
                "sample_conflict_logs": rev_conflict_lines[:5],
            }

            # Collect final resource stats & per-task LLM telemetry
            proc_stats = get_proc_stats(daemon_proc.pid, db_path)
            by_task: dict[str, list[dict[str, Any]]] = {}
            for c in tap.calls:
                by_task.setdefault(c["task"], []).append(c)
            llm_summary = {}
            for tname, clist in by_task.items():
                lats = [c["latency_ms"] for c in clist]
                checked = [c for c in clist if c["strict_json"] is not None]
                strict_ok = sum(1 for c in checked if c["strict_json"])
                llm_summary[tname] = {
                    "calls": len(clist),
                    "strict_json_checked": len(checked),
                    "strict_json_ok": strict_ok,
                    "strict_rate": round(100.0 * strict_ok / len(checked), 1) if checked else 100.0,
                    "fenced": sum(1 for c in clist if c["fenced_json"]),
                    "retries": sum(1 for c in clist if c["is_retry"]),
                    "non_200": sum(1 for c in clist if c["status"] != 200),
                    "p50": pctl(lats, 0.50),
                    "p95": pctl(lats, 0.95),
                    "max": round(max(lats), 1) if lats else 0.0,
                }

            routing_counts: dict[str, int] = {}
            for t in turns:
                routing_counts[t["routing"]] = routing_counts.get(t["routing"], 0) + 1

            search_model_lats = [r["elapsed_ms"] for r in search_results if r["elapsed_ms"] > 50]
            pmem_model_lats = [r["elapsed_ms"] for r in pmem_results if r["method"] != "skipped" and r["elapsed_ms"] > 50]

            summary = {
                "chain": {
                    "total_turns": len(turns),
                    "all_writes_ok_count": sum(1 for x in chain_results if x["all_ok"]),
                    "routing_counts": routing_counts,
                    "serial_turns": sum(1 for t in turns if t["routing"].startswith("serial_")),
                    "parallel_turns": sum(1 for t in turns if t["routing"].startswith("parallel_")),
                    "parallel_true_overlap": sum(1 for x in chain_results if x["parallel_overlap"]),
                    "write_ms_p50": pctl(write_latencies, 0.50),
                    "write_ms_p95": pctl(write_latencies, 0.95),
                    "write_ms_max": round(max(write_latencies), 1) if write_latencies else 0.0,
                },
                "auth_isolation": {
                    "total": len(auth_checks),
                    "passed": sum(1 for x in auth_checks if x["passed"]),
                },
                "drain": {
                    "drained": drained,
                    "elapsed_s": drain_s,
                    "dead_count": len(jobs_snap["dead_jobs"]),
                    "dream_done_count": sum(1 for d in jobs_snap["dream_jobs"] if d["state"] == "done"),
                },
                "resources": {
                    "rss_mb": round((proc_stats["rss_kb"] or 0) / 1024.0, 2),
                    "fd_count": proc_stats["fd_count"],
                    "db_kb": round(proc_stats["sqlite_bytes"]["db"] / 1024.0, 1),
                    "wal_kb": round(proc_stats["sqlite_bytes"]["-wal"] / 1024.0, 1),
                },
                "public_context": {
                    "three_sockets_identical": three_identical,
                    "summary_bytes": pub_ctx_by_socket["master-agent"].get("summary_bytes", 0),
                    "credential_clean": note_cred_clean,
                    "bob_isolated": note_bob_clean,
                    "fact_retention_hit": sum(1 for _, ok in note_fact_checks if ok),
                    "fact_retention_total": len(note_fact_checks),
                    "fact_checks": note_fact_checks,
                },
                "public_memory": {
                    "non_empty_categories": len(pub_cats_map),
                    "categories": list(pub_cats_map.keys()),
                    "volume_updated_28": vol_is_28,
                    "recall_passed": sum(1 for r in pub_recall_results if r["passed"]),
                    "recall_total": len(pub_recall_results),
                },
                "private_memory": {
                    "uclaw_count": len(uclaw_entries),
                    "ha_count": len(ha_entries),
                    "master_count": len(master_entries),
                    "bob_uclaw_count": len(bob_uclaw_priv_state.get("memory", [])),
                    "credential_clean": priv_cred_clean,
                    "bob_isolated": priv_bob_clean,
                    "recall_counts_incremented": recall_counts_incremented,
                },
                "private_memory_recall": {
                    "total": len(pmem_results),
                    "passed": sum(1 for r in pmem_results if r["passed"]),
                    "rate": round(100.0 * sum(1 for r in pmem_results if r["passed"]) / len(pmem_results), 1),
                    "p50": pctl(pmem_model_lats, 0.50),
                    "p95": pctl(pmem_model_lats, 0.95),
                    "max": round(max(pmem_model_lats), 1) if pmem_model_lats else 0.0,
                    "under_3s_rate": round(100.0 * sum(1 for x in pmem_model_lats if x < 3000.0) / len(pmem_model_lats), 1) if pmem_model_lats else 100.0,
                },
                "private_context_search": {
                    "total": len(search_results),
                    "passed": sum(1 for r in search_results if r["passed"]),
                    "rate": round(100.0 * sum(1 for r in search_results if r["passed"]) / len(search_results), 1),
                    "ha_recent_has_tool": ha_recent_has_tool,
                    "uc_recent_has_tool": uc_recent_has_tool,
                    "ha_recent_isolated": ha_recent_isolated,
                    "uc_recent_isolated": uc_recent_isolated,
                    "p50": pctl(search_model_lats, 0.50),
                    "p95": pctl(search_model_lats, 0.95),
                    "max": round(max(search_model_lats), 1) if search_model_lats else 0.0,
                    "under_3s_rate": round(100.0 * sum(1 for x in search_model_lats if x < 3000.0) / len(search_model_lats), 1) if search_model_lats else 100.0,
                },
            }

            report = {
                "timestamp": dt.datetime.now(TZ).strftime("%Y-%m-%d %H:%M:%S"),
                "model": model_info["model"],
                "recall_timeout_ms": args.recall_timeout_ms,
                "workers": args.workers,
                "summary": summary,
                "auth_checks": auth_checks,
                "chain_results": chain_results,
                "mid_concurrent_recalls": mid_concurrent_recalls,
                "drain": {"drained": drained, "elapsed_s": drain_s, "jobs_snapshot": jobs_snap, "admin_notifications": admin_notes},
                "public_context": {
                    "three_sockets_identical": three_identical,
                    "alice_main": pub_ctx_by_socket["master-agent"],
                    "fact_checks": note_fact_checks,
                },
                "public_memory": {
                    "alice_state": pub_state_alice,
                    "bob_state": pub_state_bob,
                    "recall_tests": pub_recall_results,
                },
                "private_memory": {
                    "uclaw_entries": uclaw_priv_after.get("memory", []),
                    "ha_entries": ha_entries,
                    "master_entries": master_entries,
                    "bob_uclaw_entries": bob_uclaw_priv_state.get("memory", []),
                },
                "private_memory_recall": pmem_results,
                "private_context_search": search_results,
                "risk_probes": risk_probes,
                "llm_telemetry_by_task": llm_summary,
                "dream_calls": [c for c in tap.calls if c["task"] == "dream_consolidate"],
                "final_jobs_snapshot": query_jobs_summary(db_path),
                "resources": proc_stats,
            }

            args.output_json.parent.mkdir(parents=True, exist_ok=True)
            args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
            args.output_md.write_text(render_markdown(report), encoding="utf-8")
            print(f"[DONE] Wrote {args.output_md} & {args.output_json}", flush=True)
            print(json.dumps(summary, ensure_ascii=False, indent=2), flush=True)
        finally:
            if daemon_proc:
                daemon_proc.send_signal(signal.SIGTERM)
                try:
                    daemon_proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    daemon_proc.kill()
                    daemon_proc.wait()
            if daemon_log:
                daemon_log.close()
            if tap:
                tap.stop()
            proxy_proc.terminate()
            try:
                proxy_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proxy_proc.kill()
                proxy_proc.wait()
            proxy_log.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--fixture", type=Path, default=ROOT / "fixtures/a36_a37_e2e_mock_chain.json")
    p.add_argument("--env-file", type=Path, default=Path("/data/Lynne.Zhou/ha_agent/.env.local"))
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    p.add_argument("--recall-timeout-ms", type=int, default=3000)
    p.add_argument("--workers", type=int, default=2)
    p.add_argument("--drain-timeout", type=float, default=480.0)
    p.add_argument("--output-json", type=Path, default=ROOT / "reports/a36-a37-e2e-chain.json")
    p.add_argument("--output-md", type=Path, default=ROOT / "reports/a36-a37-e2e-chain.md")
    run_eval(p.parse_args())
