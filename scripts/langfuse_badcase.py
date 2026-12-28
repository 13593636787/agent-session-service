#!/usr/bin/env python3
"""Online Bad-Case Flywheel CLI for agent-session-service + Langfuse.

Closed-loop workflow:
  1. pull      -> Fetch bad-case traces from Langfuse (tagged `badcase` or low score) into
                  evaluation/badcases/inbox/<trace_id>.json with full observation details.
  2. reproduce -> Replay pulled bad case against an ephemeral ug-agent-sessiond instance
                  (using either `replay-mock` with the exact captured LLM response for instant
                  deterministic verification, or live `local`/`cloud` model), and report
                  REPRODUCED vs FIXED back to Langfuse as a score.
  3. promote   -> Once confirmed, sanitize & archive the bad case into
                  evaluation/badcases/confirmed/<case_id>.json and upsert it directly into
                  Langfuse Dataset `agent-session/badcases` (with sourceTraceId backlink).

Usage:
  python3 scripts/langfuse_badcase.py pull --tag badcase --limit 20
  python3 scripts/langfuse_badcase.py reproduce --file evaluation/badcases/inbox/<id>.json --mode replay-mock
  python3 scripts/langfuse_badcase.py promote --file evaluation/badcases/inbox/<id>.json --case-id bc-001 --root-cause "4B escaped quote"
"""

from __future__ import annotations

import argparse
import contextlib
import datetime
import hashlib
import json
import os
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path
from typing import Any

from langfuse_client import LangfuseClient, REPO_ROOT
from langfuse_eval import LangfuseEvalRuntime, owner_hash, stable_item_id, uds_post

INBOX_DIR = REPO_ROOT / "evaluation" / "badcases" / "inbox"
CONFIRMED_DIR = REPO_ROOT / "evaluation" / "badcases" / "confirmed"
BADCASE_DATASET = "agent-session/badcases"

CREDENTIAL_PATTERNS = [
    re.compile(r"(?i)(password|passwd|pin|token|api[_-]?key|secret|密码|验证码)\s*[:=：是]?\s*\S+"),
    re.compile(r"sk-[A-Za-z0-9_-]{12,}"),
]


def scrub_text(text: str) -> str:
    out = text
    for pat in CREDENTIAL_PATTERNS:
        out = pat.sub("[REDACTED]", out)
    return out


def scrub_obj(obj: Any) -> Any:
    if isinstance(obj, str):
        return scrub_text(obj)
    if isinstance(obj, list):
        return [scrub_obj(x) for x in obj]
    if isinstance(obj, dict):
        return {k: scrub_obj(v) for k, v in obj.items()}
    return obj


def cmd_pull(client: LangfuseClient, args: argparse.Namespace) -> int:
    INBOX_DIR.mkdir(parents=True, exist_ok=True)
    tags = [args.tag] if args.tag else None
    if args.module:
        tags = (tags or []) + [f"module:{args.module}"]
    from_ts = None
    if args.from_hours > 0:
        dt = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(hours=args.from_hours)
        from_ts = dt.strftime("%Y-%m-%dT%H:%M:%S.000Z")
    listing = client.list_traces(tags=tags, from_timestamp=from_ts, page=1, limit=args.limit)
    traces = listing.get("data") or []
    saved: list[dict[str, Any]] = []
    for item in traces:
        tid = str(item.get("id", "")).strip()
        if not tid:
            continue
        detail = client.get_trace(tid)
        data = detail.get("data", detail) if isinstance(detail, dict) else {}
        observations = data.get("observations") or []
        llm_obs = [o for o in observations if o.get("type") == "GENERATION"]
        first_err_obs = next((o for o in observations if o.get("level") in ("ERROR", "WARNING")), None)
        card = {
            "source_trace_id": tid,
            "source_observation_id": (first_err_obs or {}).get("id"),
            "pulled_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "trace_name": data.get("name"),
            "session_id": data.get("sessionId"),
            "tags": data.get("tags") or [],
            "metadata": scrub_obj(data.get("metadata") or {}),
            "input": scrub_obj(data.get("input")),
            "actual_output": scrub_obj(data.get("output")),
            "captured_generations": [
                {
                    "id": o.get("id"),
                    "name": o.get("name"),
                    "model": o.get("model"),
                    "prompt_name": o.get("promptName"),
                    "prompt_version": o.get("promptVersion"),
                    "level": o.get("level"),
                    "status_message": o.get("statusMessage"),
                    "input": scrub_obj(o.get("input")),
                    "output": scrub_obj(o.get("output")),
                }
                for o in llm_obs
            ],
            "observations_summary": [
                {
                    "id": o.get("id"),
                    "name": o.get("name"),
                    "type": o.get("type"),
                    "level": o.get("level"),
                    "status_message": o.get("statusMessage"),
                    "metadata": scrub_obj(o.get("metadata") or {}),
                }
                for o in observations
            ],
        }
        out_path = INBOX_DIR / f"{tid}.json"
        out_path.write_text(json.dumps(card, ensure_ascii=False, indent=2), encoding="utf-8")
        saved.append({"trace_id": tid, "name": card["trace_name"], "file": str(out_path.relative_to(REPO_ROOT))})
    print(json.dumps({"pulled_count": len(saved), "items": saved}, ensure_ascii=False, indent=2))
    return 0


class ReplayMockLlm:
    """Replays exact captured LLM outputs from a pulled Langfuse bad-case trace."""

    def __init__(self, sock_path: Path, replies: list[str]) -> None:
        self.sock_path = sock_path
        self.replies = list(replies)
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._srv: socket.socket | None = None
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        if self.sock_path.exists():
            self.sock_path.unlink()
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(self.sock_path))
        os.chmod(self.sock_path, 0o600)
        srv.listen(16)
        srv.settimeout(0.25)
        self._srv = srv
        self._thread = threading.Thread(target=self._loop, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._srv:
            try:
                self._srv.close()
            except OSError:
                pass
        if self._thread:
            self._thread.join(timeout=2)
        if self.sock_path.exists():
            try:
                self.sock_path.unlink()
            except OSError:
                pass

    def _next_reply(self) -> str:
        with self._lock:
            if self.replies:
                return self.replies.pop(0)
            return json.dumps({"private": [], "shared": [], "ids": [], "date_term": [], "keywords": []})

    def _handle(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(10.0)
            buf = bytearray()
            while b"\r\n\r\n" not in buf:
                ch = conn.recv(65536)
                if not ch:
                    return
                buf.extend(ch)
            content = self._next_reply()
            body = json.dumps(
                {
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": content}}],
                    "usage": {"prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70},
                },
                ensure_ascii=False,
            ).encode("utf-8")
            conn.sendall(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                + f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n".encode("ascii")
                + body
            )
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _loop(self) -> None:
        assert self._srv is not None
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._handle, args=(conn,), daemon=True).start()


def route_for_trace_name(trace_name: str) -> str:
    mapping = {
        "api.messages.write": "/v1/messages",
        "api.memory.public.recall": "/v1/memory/public/recall",
        "api.memory.private.recall": "/v1/memory/private/recall",
        "api.context.public": "/v1/context/public",
        "api.context.private.recent": "/v1/context/private/recent",
        "api.context.private.search": "/v1/context/private/search",
    }
    return mapping.get(trace_name, "/v1/messages")


def cmd_reproduce(client: LangfuseClient | None, args: argparse.Namespace) -> int:
    card_path = Path(args.file)
    card = json.loads(card_path.read_text(encoding="utf-8"))
    trace_name = str(card.get("trace_name") or "api.messages.write")
    route = route_for_trace_name(trace_name)
    meta = card.get("metadata") or {}
    agent_id = str(meta.get("agent_id") or "uclaw")
    lang = str(meta.get("lang") or "zh-Hans")
    inp = card.get("input") or {}
    captured_replies = [
        str(g.get("output"))
        for g in (card.get("captured_generations") or [])
        if isinstance(g.get("output"), str) and g.get("output")
    ]

    work = Path(tempfile.mkdtemp(prefix="lf-repro-"))
    replay_llm: ReplayMockLlm | None = None
    rt: LangfuseEvalRuntime | None = None
    try:
        lf_host = client.host if client else "http://127.0.0.1:1"
        backend = "mock" if args.mode == "replay-mock" else args.mode
        rt = LangfuseEvalRuntime(
            work_dir=work,
            langfuse_host=lf_host,
            model_backend=backend,
            prompt_version="v2",
            prompt_language="auto",
            prompt_management=False,
            environment="badcase-repro",
        )
        rt.start()
        if args.mode == "replay-mock" and captured_replies and rt.mock_llm is not None:
            rt.mock_llm.stop()
            replay_llm = ReplayMockLlm(rt.model_sock, captured_replies)
            replay_llm.start()

        sock = rt.master_sock if agent_id == "master-agent" else rt.uclaw_sock
        oid = f"repro-{uuid.uuid4().hex[:8]}"
        thr = str(inp.get("thread_id") or "thr-repro")
        if route == "/v1/messages":
            body: dict[str, Any] = {
                "thread_id": thr,
                "lang": lang,
                "message": {
                    "message_id": str(inp.get("message_id") or f"msg-{uuid.uuid4().hex[:6]}"),
                    "turn_id": str(inp.get("turn_id") or "turn-repro-1"),
                    "role": str(inp.get("role") or "user"),
                    "content": str(inp.get("content") or ""),
                },
            }
        else:
            body = dict(inp)
            body.setdefault("thread_id", thr)
            body.setdefault("lang", lang)

        repro_tid = f"repro-{card.get('source_trace_id', 'local')}-{uuid.uuid4().hex[:6]}"
        st, resp, ms, _ = uds_post(
            sock,
            route,
            oid,
            "h1",
            body,
            trace_id=repro_tid,
            run_name="badcase-repro",
            tags=["badcase_repro", f"mode:{args.mode}"],
        )
        job_errors: list[str] = []
        if route == "/v1/messages" and st == 200:
            rt.drain_owner(oid, timeout_s=60)
            oh = owner_hash(oid)
            with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
                rows = con.execute(
                    "SELECT kind, state, last_error FROM jobs WHERE owner_id=? AND (state IN ('dead','skipped') OR COALESCE(last_error,'') != '')",
                    (oh,),
                ).fetchall()
                job_errors = [f"{r[0]}:{r[1]}:{r[2]}" for r in rows]
        degraded = bool(resp.get("degraded")) and resp.get("reason") != "model_bypassed"
        reproduced = (st != 200) or degraded or bool(job_errors)
        verdict = "REPRODUCED" if reproduced else "FIXED"
        if client and card.get("source_trace_id") and not args.offline:
            client.create_score(
                trace_id=str(card["source_trace_id"]),
                name="badcase_fixed",
                value=0.0 if reproduced else 1.0,
                comment=f"{verdict} under mode={args.mode} (status={st}, ms={ms}, jobs={len(job_errors)})",
            )
        print(
            json.dumps(
                {
                    "file": str(card_path),
                    "source_trace_id": card.get("source_trace_id"),
                    "route": route,
                    "mode": args.mode,
                    "http_status": st,
                    "elapsed_ms": ms,
                    "verdict": verdict,
                    "job_errors": job_errors,
                    "response": resp,
                },
                ensure_ascii=False,
                indent=2,
            )
        )
        return 0
    finally:
        if replay_llm:
            replay_llm.stop()
        if rt:
            rt.stop()
        shutil.rmtree(work, ignore_errors=True)


def cmd_promote(client: LangfuseClient, args: argparse.Namespace) -> int:
    CONFIRMED_DIR.mkdir(parents=True, exist_ok=True)
    src = Path(args.file)
    card = json.loads(src.read_text(encoding="utf-8"))
    case_id = args.case_id or f"bc-{hashlib.sha256(str(card.get('source_trace_id', src.stem)).encode()).hexdigest()[:10]}"
    expected = json.loads(args.expected_json) if args.expected_json else {"health_ok": True, "degraded": False}
    promoted = {
        "case_id": case_id,
        "promoted_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "root_cause": args.root_cause,
        "source_trace_id": card.get("source_trace_id"),
        "source_observation_id": card.get("source_observation_id"),
        "trace_name": card.get("trace_name"),
        "input": scrub_obj(card.get("input") or {}),
        "expected": expected,
        "metadata": {
            **(card.get("metadata") or {}),
            "case_id": case_id,
            "endpoint": route_for_trace_name(str(card.get("trace_name") or "api.messages.write")),
            "root_cause": args.root_cause,
            "promoted_from_langfuse": True,
        },
    }
    dst = CONFIRMED_DIR / f"{case_id}.json"
    dst.write_text(json.dumps(promoted, ensure_ascii=False, indent=2), encoding="utf-8")

    dataset_name = args.dataset or BADCASE_DATASET
    client.create_dataset(dataset_name, description="Confirmed production bad cases promoted from Langfuse traces")
    item_id = stable_item_id("badcase", case_id)
    client.upsert_dataset_item(
        dataset_name=dataset_name,
        item_id=item_id,
        input_data=promoted["input"],
        expected_output=promoted["expected"],
        metadata=promoted["metadata"],
        source_trace_id=promoted.get("source_trace_id"),
        source_observation_id=promoted.get("source_observation_id"),
    )
    if promoted.get("source_trace_id"):
        client.create_score(
            trace_id=str(promoted["source_trace_id"]),
            name="badcase_promoted",
            value=1.0,
            comment=f"Promoted to {dataset_name} as {case_id}: {args.root_cause}",
        )
    print(
        json.dumps(
            {
                "case_id": case_id,
                "dataset": dataset_name,
                "dataset_item_id": item_id,
                "confirmed_file": str(dst.relative_to(REPO_ROOT)),
                "source_trace_id": promoted.get("source_trace_id"),
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_pull = sub.add_parser("pull")
    p_pull.add_argument("--tag", default="badcase")
    p_pull.add_argument("--module", default="")
    p_pull.add_argument("--from-hours", type=int, default=72)
    p_pull.add_argument("--limit", type=int, default=30)

    p_rep = sub.add_parser("reproduce")
    p_rep.add_argument("--file", required=True)
    p_rep.add_argument("--mode", choices=["replay-mock", "local", "cloud"], default="replay-mock")
    p_rep.add_argument("--offline", action="store_true")

    p_pro = sub.add_parser("promote")
    p_pro.add_argument("--file", required=True)
    p_pro.add_argument("--case-id", default="")
    p_pro.add_argument("--root-cause", required=True)
    p_pro.add_argument("--expected-json", default="")
    p_pro.add_argument("--dataset", default=BADCASE_DATASET)

    args = ap.parse_args()
    if args.cmd == "reproduce" and args.offline:
        return cmd_reproduce(None, args)
    client = LangfuseClient()
    if args.cmd == "pull":
        return cmd_pull(client, args)
    if args.cmd == "reproduce":
        return cmd_reproduce(client, args)
    if args.cmd == "promote":
        return cmd_promote(client, args)
    return 1


if __name__ == "__main__":
    sys.exit(main())
