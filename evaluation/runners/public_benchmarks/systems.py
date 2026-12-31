#!/usr/bin/env python3
"""Adapters for agent-session-service (Frozen Production Binary) and Mem0 v2.2.1.

Zero files in agent-session-service are modified.
"""
from __future__ import annotations

from datetime import datetime, timezone
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import tempfile
import time
from typing import Any, Dict, List, Optional, Tuple

from chunking_and_datasets import BenchmarkSample, DialogueTurn, EvalQuestion
from gateway import Edge4BGateway, TelemetryStore


MAX_EVIDENCE_CHARS = 4800  # ~1,300 tokens, identical across all tracks for downstream 4B Reader


class LocalUDSClient:
    def __init__(self, sock_path: Path, timeout: float = 30.0):
        self.sock_path = str(sock_path)
        self.timeout = timeout

    def call(
        self,
        route: str,
        body: Optional[Dict[str, Any]] = None,
        headers: Optional[Dict[str, str]] = None,
    ) -> Tuple[int, Dict[str, Any], float]:
        t0 = time.monotonic()
        conn = http.client.HTTPConnection("localhost", timeout=self.timeout)
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        sock.connect(self.sock_path)
        conn.sock = sock
        try:
            method = "POST" if body is not None else "GET"
            payload = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else None
            hdrs = {"Content-Type": "application/json", **(headers or {})}
            conn.request(method, route, body=payload, headers=hdrs)
            resp = conn.getresponse()
            raw = resp.read()
            dt_ms = round((time.monotonic() - t0) * 1000.0, 2)
            parsed = json.loads(raw.decode("utf-8")) if raw else {}
            return resp.status, parsed, dt_ms
        finally:
            conn.close()


# ---------------------------------------------------------------------------
# 1. AgentSessionSystem (summary_enabled=false, dream_enabled=false, degraded recall)
# ---------------------------------------------------------------------------

class AgentSessionSystem:
    def __init__(
        self,
        service_root: Path,
        binary_path: Path,
        faketime_so: Path,
        gateway: Edge4BGateway,
        work_dir: Path,
        subject_id: str,
    ):
        self.service_root = service_root
        self.binary_path = binary_path
        self.faketime_so = faketime_so
        self.gateway = gateway
        self.work_dir = work_dir
        self.work_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        self.work_dir.chmod(0o700)
        self.sock_dir = Path(tempfile.mkdtemp(prefix="asb-", dir="/tmp"))
        self.sock_dir.chmod(0o700)
        self.db_path = self.work_dir / "session.sqlite"
        self.snapshot_db = self.work_dir / "maintained.sqlite"
        self.clock_file = self.work_dir / "clock.txt"
        self.config_path = self.work_dir / "service.toml"
        self.log_path = self.work_dir / "service.log"
        self.subject_id = re.sub(r"[^a-zA-Z0-9_.-]", "-", subject_id)[:64] if "re" in globals() else subject_id.replace(":", "-")
        self.headers = {
            "x-openid": f"bench-user-{self.subject_id}",
            "x-home-id": f"bench-home-{self.subject_id}",
            "x-subject-kind": "user",
            "x-speaker-verification": "verified",
        }
        self.proc: Optional[subprocess.Popen] = None
        self._log_handle = None
        self.master_sock = self.sock_dir / "master-agent.sock"
        self.client = LocalUDSClient(self.master_sock, timeout=90.0)

    def _write_config(self):
        mcfg = self.gateway.ass_model_config()
        uid = os.getuid()
        toml_lines = [
            f"database_path = {json.dumps(str(self.db_path))}",
            "request_timeout_ms = 90000",
            "development_mode = true",
            'default_lang = "en"',
            "",
            "[[agents]]",
            'agent_id = "master-agent"',
            f"socket_path = {json.dumps(str(self.master_sock))}",
            f"allowed_uids = [{uid}]",
            "public_writer = true",
            "",
            "[[agents]]",
            'agent_id = "uclaw"',
            f"socket_path = {json.dumps(str(self.sock_dir / 'uclaw.sock'))}",
            f"allowed_uids = [{uid}]",
            "public_writer = false",
            "",
            "[model]",
            f"socket_path = {json.dumps(mcfg['socket_path'])}",
            f"endpoint = {json.dumps(mcfg['endpoint'])}",
            f"model = {json.dumps(mcfg['model'])}",
            f"app_id = {json.dumps(mcfg['app_id'])}",
            f"max_response_bytes = {int(mcfg['max_response_bytes'])}",
            "background_concurrency = 1",
            "max_context_tokens = 4096",
            f"prompt_language = {json.dumps(getattr(self, 'prompt_language', None) or os.environ.get('ASS_PROMPT_LANGUAGE', 'auto'))}",
            'prompt_version = "v2"',
            "",
            "[recall]",
            'timezone = "UTC"',
            "timeout_ms = 30000",
            "",
            "[maintenance]",
            "deadline_ms = 120000",
            "poll_ms = 100",
            "workers = 1",
            "dream_enabled = false",
            "summary_enabled = false",
            "summary_max_bytes = 4096",
            "max_private_memories = 200",
        ]
        self.config_path.write_text("\n".join(toml_lines) + "\n", encoding="utf-8")

    def set_wall_clock(self, iso_ts: str):
        dt = datetime.fromisoformat(iso_ts)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        offset = dt.timestamp() - time.time()
        tmp = self.clock_file.with_suffix(".tmp")
        tmp.write_text(f"{offset:+.6f}\n", encoding="utf-8")
        tmp.replace(self.clock_file)

    def start(self, initial_iso_ts: str):
        self.set_wall_clock(initial_iso_ts)
        self._write_config()
        self._log_handle = self.log_path.open("ab")
        env = {
            **os.environ,
            "LD_PRELOAD": str(self.faketime_so),
            "FAKETIME_TIMESTAMP_FILE": str(self.clock_file),
            "FAKETIME_NO_CACHE": "1",
            "FAKETIME_DONT_FAKE_MONOTONIC": "1",
            "TZ": "UTC",
        }
        self.proc = subprocess.Popen(
            [str(self.binary_path), "--config", str(self.config_path)],
            cwd=str(self.service_root),
            env=env,
            stdout=self._log_handle,
            stderr=self._log_handle,
            start_new_session=True,
        )
        deadline = time.monotonic() + 20.0
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                tail = self.log_path.read_text(encoding="utf-8", errors="replace")[-800:]
                raise RuntimeError(f"ug-agent-sessiond failed to start: {tail}")
            if self.master_sock.exists():
                try:
                    st, _, _ = self.client.call("/healthz")
                    if st == 200:
                        return
                except Exception:
                    pass
            time.sleep(0.08)
        raise RuntimeError("ug-agent-sessiond start timeout")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self.proc = None
        if self._log_handle:
            try:
                self._log_handle.close()
            except Exception:
                pass
            self._log_handle = None

    def close(self):
        self.stop()
        shutil.rmtree(self.sock_dir, ignore_errors=True)

    def db_stats(self) -> Dict[str, Any]:
        if not self.db_path.exists():
            return {}
        with sqlite3.connect(f"file:{self.db_path}?mode=ro", uri=True) as db:
            jobs = dict(db.execute("SELECT state, COUNT(*) FROM jobs GROUP BY state").fetchall())
            errors = dict(
                db.execute(
                    "SELECT last_error, COUNT(*) FROM jobs WHERE last_error IS NOT NULL GROUP BY last_error"
                ).fetchall()
            )
            priv_cnt = db.execute("SELECT COUNT(*) FROM private_memories").fetchone()[0]
            pub_cnt = db.execute("SELECT COUNT(*) FROM shared_memories").fetchone()[0]
            msg_cnt = db.execute("SELECT COUNT(*) FROM private_messages").fetchone()[0]
            dream_jobs = db.execute("SELECT COUNT(*) FROM jobs WHERE kind='dream'").fetchone()[0]
            summary_jobs = db.execute("SELECT COUNT(*) FROM jobs WHERE kind='summary'").fetchone()[0]
            return {
                "jobs": jobs,
                "errors": errors,
                "private_memories": priv_cnt,
                "public_memories": pub_cnt,
                "messages": msg_cnt,
                "dream_jobs": dream_jobs,
                "summary_jobs": summary_jobs,
            }

    def drain_jobs(self, timeout_s: float = 600.0) -> Dict[str, Any]:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            if self.proc is None or self.proc.poll() is not None:
                raise RuntimeError("ug-agent-sessiond exited during job drain")
            st = self.db_stats()
            jobs = st.get("jobs", {})
            if jobs.get("pending", 0) == 0 and jobs.get("running", 0) == 0:
                return st
            time.sleep(0.08)
        raise RuntimeError(f"drain_jobs timeout after {timeout_s}s: {self.db_stats()}")

    def ingest_sample(self, sample: BenchmarkSample) -> Dict[str, Any]:
        if self.snapshot_db.exists() and (self.work_dir / "ass_ingest_meta.json").exists():
            with sqlite3.connect(self.snapshot_db) as src, sqlite3.connect(self.db_path) as dst:
                src.backup(dst)
            return json.loads((self.work_dir / "ass_ingest_meta.json").read_text(encoding="utf-8"))

        before_tel = self.gateway.telemetry.snapshot()
        t_start = time.monotonic()
        first_ts = sample.turns[0].timestamp_iso if sample.turns else datetime.now(timezone.utc).isoformat()
        self.start(first_ts)
        cur_ts = first_ts
        write_latencies = []

        for idx, turn in enumerate(sample.turns):
            if turn.timestamp_iso != cur_ts:
                self.drain_jobs()
                self.set_wall_clock(turn.timestamp_iso)
                cur_ts = turn.timestamp_iso

            u_req = {
                "thread_id": "timeline-main",
                "manage_memory": True,
                "messages": [{
                    "message_id": f"{turn.turn_id}-u",
                    "turn_id": turn.turn_id,
                    "role": "user",
                    "content": turn.user_text,
                }],
            }
            st1, res1, dt1 = self.client.call("/v1/messages", u_req, self.headers)
            if st1 != 200:
                raise RuntimeError(f"POST /v1/messages (user) failed ({st1}): {res1}")

            a_req = {
                "thread_id": "timeline-main",
                "manage_memory": True,
                "messages": [{
                    "message_id": f"{turn.turn_id}-a",
                    "turn_id": turn.turn_id,
                    "role": "assistant",
                    "content": turn.assistant_text,
                }],
            }
            st2, res2, dt2 = self.client.call("/v1/messages", a_req, self.headers)
            if st2 != 200:
                raise RuntimeError(f"POST /v1/messages (assistant) failed ({st2}): {res2}")

            write_latencies.append(dt1 + dt2)
            self.drain_jobs()

        final_db = self.drain_jobs()
        wall_s = round(time.monotonic() - t_start, 3)
        after_tel = self.gateway.telemetry.snapshot()
        llm_delta = TelemetryStore.diff(before_tel, after_tel, "ass_ingest")

        # Verify summary_enabled=false and dream_enabled=false honored strictly
        if final_db.get("dream_jobs", 0) != 0 or final_db.get("summary_jobs", 0) != 0:
            raise RuntimeError(f"Expected 0 dream/summary jobs, got {final_db}")

        with sqlite3.connect(self.db_path) as src, sqlite3.connect(self.snapshot_db) as dst:
            src.backup(dst)

        meta = {
            "turns_ingested": len(sample.turns),
            "wall_seconds": wall_s,
            "avg_turn_wall_ms": round(wall_s * 1000.0 / max(len(sample.turns), 1), 2),
            "avg_http_write_ms": round(sum(write_latencies) / max(len(write_latencies), 1), 2),
            "db_stats": final_db,
            "llm_telemetry": llm_delta,
            "prefilter_bypass_rate": round(
                max(0, len(sample.turns) - int(llm_delta["calls"])) / max(len(sample.turns), 1), 4
            ),
        }
        (self.work_dir / "ass_ingest_meta.json").write_text(
            json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8"
        )
        return meta

    def ensure_running_for_recall(self, iso_ts: str):
        if self.proc is None or self.proc.poll() is not None:
            if not self.db_path.exists() and self.snapshot_db.exists():
                with sqlite3.connect(self.snapshot_db) as src, sqlite3.connect(self.db_path) as dst:
                    src.backup(dst)
            self.start(iso_ts)
        else:
            self.set_wall_clock(iso_ts)

    @staticmethod
    def _format_public_memories(pub_obj: Dict[str, Any]) -> List[str]:
        mems = (pub_obj or {}).get("memories") or {}
        lines = []
        for cat, val in mems.items():
            if isinstance(val, list) and val:
                lines.append(f"[Public Memory | {cat}] {json.dumps(val, ensure_ascii=False)}")
            elif isinstance(val, dict) and any(bool(v) for v in val.values()):
                non_empty = {k: v for k, v in val.items() if v}
                lines.append(f"[Public Memory | {cat}] {json.dumps(non_empty, ensure_ascii=False)}")
        return lines

    @staticmethod
    def _format_private_memories(priv_obj: Dict[str, Any]) -> List[str]:
        items = (priv_obj or {}).get("memories") or []
        lines = []
        for m in items:
            txt = (m.get("text") or "").strip()
            if not txt:
                continue
            ts = m.get("updated_at_ms") or m.get("created_at_ms")
            d_str = ""
            if isinstance(ts, (int, float)) and ts > 0:
                d_str = datetime.fromtimestamp(ts / 1000.0, timezone.utc).strftime("%Y-%m-%d")
            v_date = m.get("validity_date") or ""
            tag_parts = ["Private Memory"]
            if d_str:
                tag_parts.append(f"Recorded: {d_str}")
            if v_date:
                tag_parts.append(f"Valid: {v_date}")
            lines.append(f"[{' | '.join(tag_parts)}] {txt}")
        return lines

    @staticmethod
    def _format_context_turns(ctx_obj: Dict[str, Any]) -> List[str]:
        turns = (ctx_obj or {}).get("turns") or []
        blocks = []
        for t in turns:
            tid = t.get("turn_id", "")
            ts = t.get("created_at_ms")
            d_str = ""
            if isinstance(ts, (int, float)) and ts > 0:
                d_str = datetime.fromtimestamp(ts / 1000.0, timezone.utc).strftime("%Y-%m-%d %H:%M")
            msgs = t.get("messages") or []
            msg_lines = []
            for m in msgs:
                role = m.get("role", "user")
                content = (m.get("content") or "").strip()
                if content and content != "Recorded conversation segment.":
                    msg_lines.append(f"{role}: {content}")
            if msg_lines:
                hdr = f"[Episodic Turn {tid}" + (f" | Date: {d_str}]" if d_str else "]")
                blocks.append(hdr + "\n" + "\n".join(msg_lines))
        return blocks

    @staticmethod
    def _pack_evidence(lines: List[str], max_chars: int = MAX_EVIDENCE_CHARS) -> str:
        out = []
        used = 0
        for line in lines:
            if not line:
                continue
            if used + len(line) + 2 > max_chars:
                rem = max_chars - used - 20
                if rem > 120:
                    out.append(line[:rem] + "...")
                break
            out.append(line)
            used += len(line) + 2
        return "\n\n".join(out)

    def recall_both_tracks(self, question: EvalQuestion) -> Dict[str, Dict[str, Any]]:
        """Run degraded POST /v1/recall/fused in both Cross-Thread (Memory-Only) and Same-Thread (Fused) modes."""
        self.ensure_running_for_recall(question.question_date_iso)

        # Track A: Cross-Thread Memory-Only Degraded Recall (fresh thread_id -> zero private_context/recent_turns)
        st_m, res_m, dt_m = self.client.call(
            "/v1/recall/fused",
            {
                "thread_id": "fresh-cross-thread-query",
                "query": question.question,
                "recent_turn_count": 1,
                "max_turns": 8,
                "max_bytes": 6000,
            },
            self.headers,
        )
        if st_m != 200:
            raise RuntimeError(f"POST /v1/recall/fused (cross-thread) failed ({st_m}): {res_m}")
        if not res_m.get("model_free") or res_m.get("model_invocations", 0) != 0:
            raise RuntimeError(f"Expected model_free degraded recall, got: {res_m}")

        pub_m = self._format_public_memories(res_m.get("public_memory") or {})
        priv_m = self._format_private_memories(res_m.get("private_memory") or {})
        ev_mem = self._pack_evidence(pub_m + priv_m, MAX_EVIDENCE_CHARS)

        # Track B: Same-Thread Full Fused Degraded Recall (public_memory + private_memory + private_context FTS5+BM25F)
        st_f, res_f, dt_f = self.client.call(
            "/v1/recall/fused",
            {
                "thread_id": "timeline-main",
                "query": question.question,
                "recent_turn_count": 1,
                "max_turns": 8,
                "max_bytes": 6000,
            },
            self.headers,
        )
        if st_f != 200:
            raise RuntimeError(f"POST /v1/recall/fused (same-thread) failed ({st_f}): {res_f}")
        if not res_f.get("model_free") or res_f.get("model_invocations", 0) != 0:
            raise RuntimeError(f"Expected model_free degraded recall, got: {res_f}")

        pub_f = self._format_public_memories(res_f.get("public_memory") or {})
        priv_f = self._format_private_memories(res_f.get("private_memory") or {})
        ctx_f = self._format_context_turns(res_f.get("private_context") or {})
        ev_fused = self._pack_evidence(pub_f + priv_f + ctx_f, MAX_EVIDENCE_CHARS)

        return {
            "ass_memory": {
                "evidence": ev_mem,
                "recall_ms": dt_m,
                "public_count": len(pub_m),
                "private_count": len(priv_m),
                "context_turns": 0,
                "model_invocations": 0,
            },
            "ass_fused": {
                "evidence": ev_fused,
                "recall_ms": dt_f,
                "public_count": len(pub_f),
                "private_count": len(priv_f),
                "context_turns": len(ctx_f),
                "model_invocations": 0,
            },
        }


# ---------------------------------------------------------------------------
# 2. Mem0System (mem0ai v2.2.1 + Qwen3.5-4B-llm + Qdrant + FastEmbed + spaCy)
# ---------------------------------------------------------------------------

EDGE_4096_MEM0_ADDITIVE_PROMPT = """# ROLE
You are a precise Memory Extractor for conversations. Extract every memorable fact, preference, event, plan, relationship, attribute, or recommendation into self-contained factual statements.

# RULES
1. Extract from BOTH user and assistant messages:
   - User messages: personal details, likes/dislikes, explicit & implicit preferences, experiences, schedules, counts, proper nouns, titles, updates/transitions, and shared reference facts.
   - Assistant messages: ONLY genuinely new recommendations, plans, researched facts, or named-speaker personal statements (skip pure echoes/greetings).
   - Multi-speaker transcripts: preserve exact speaker names (e.g. "Caroline adopted a dog...", "Melanie painted a sunset...").
2. Temporal Grounding: Resolve relative dates ("yesterday", "last week", "next month") strictly against `Observation Date` (NOT Current Date) into explicit dates whenever possible.
3. Specificity & Transitions: Keep exact names, titles, numbers, dates, and qualifiers. When a preference or fact changes, record what changed and what it replaced.
4. Deduplication & Linking: Do NOT re-extract facts already present in `Existing Memories` with no new detail. If a new fact relates to or updates an Existing Memory, put its UUID in `linked_memory_ids`.
5. Skip pure phatic greetings/acknowledgments ("Hi", "Thanks", "Acknowledged") -> return `{"memory": []}`.

# OUTPUT FORMAT
Return ONLY valid JSON:
{
  "memory": [
    {"id": "0", "text": "Self-contained factual statement with specific names/dates", "attributed_to": "user", "linked_memory_ids": []}
  ]
}
If nothing memorable is present, return `{"memory": []}`.
"""


class Mem0System:
    def __init__(
        self,
        gateway: Edge4BGateway,
        work_dir: Path,
        user_id: str,
        raw_out_of_box: bool = False,
    ):
        os.environ["MEM0_TELEMETRY"] = "False"
        os.environ["HF_ENDPOINT"] = "https://hf-mirror.com"
        self.gateway = gateway
        self.work_dir = work_dir
        self.work_dir.mkdir(parents=True, exist_ok=True)
        self.user_id = re.sub(r"[^a-zA-Z0-9_.-]", "_", user_id)[:64] if "re" in globals() else user_id.replace(":", "_")
        self.raw_out_of_box = raw_out_of_box
        self.qdrant_dir = self.work_dir / ("qdrant_oob" if raw_out_of_box else "qdrant")
        self.history_db = self.work_dir / ("history_oob.db" if raw_out_of_box else "history.db")
        self.current_obs_date: str = datetime.now(timezone.utc).date().isoformat()
        self._init_mem0()

    def _init_mem0(self):
        import mem0.configs.prompts as mem0_prompts
        import mem0.memory.main as mem0_main
        from mem0 import Memory

        if not hasattr(mem0_main, "_ORIG_ADDITIVE_PROMPT"):
            mem0_main._ORIG_ADDITIVE_PROMPT = mem0_prompts.ADDITIVE_EXTRACTION_PROMPT
            mem0_main._ORIG_GEN_FUNC = mem0_prompts.generate_additive_extraction_prompt

        if self.raw_out_of_box:
            mem0_main.ADDITIVE_EXTRACTION_PROMPT = mem0_main._ORIG_ADDITIVE_PROMPT
            mem0_main.generate_additive_extraction_prompt = mem0_main._ORIG_GEN_FUNC
            caller = "mem0_raw_oob"
        else:
            mem0_main.ADDITIVE_EXTRACTION_PROMPT = EDGE_4096_MEM0_ADDITIVE_PROMPT
            orig_gen = mem0_main._ORIG_GEN_FUNC
            sys_ref = self

            def edge_gen_prompt(
                summary=None,
                recently_extracted_memories=None,
                existing_memories=None,
                new_messages=None,
                *,
                last_k_messages=None,
                current_date=None,
                timestamp=None,
                custom_instructions=None,
                use_input_language=False,
            ):
                # Cap context arrays so user_prompt + 1250-token system_prompt + 512 output <= 4096 tokens
                capped_existing = (existing_memories or [])[:6]
                capped_last_k = (last_k_messages or [])[-4:]
                obs = timestamp or sys_ref.current_obs_date
                return orig_gen(
                    summary=summary,
                    recently_extracted_memories=recently_extracted_memories,
                    existing_memories=capped_existing,
                    new_messages=new_messages,
                    last_k_messages=capped_last_k,
                    current_date=obs,
                    timestamp=obs,
                    custom_instructions=custom_instructions,
                    use_input_language=use_input_language,
                )

            mem0_main.generate_additive_extraction_prompt = edge_gen_prompt
            caller = "mem0_ingest"

        cfg = {
            "version": "v1.1",
            "history_db_path": str(self.history_db),
            "llm": {
                "provider": "openai",
                "config": {
                    "model": self.gateway.ready_info["model"],
                    "api_key": "local-edge-benchmark",
                    "openai_base_url": self.gateway.openai_base_url(caller=caller, raw_oob=self.raw_out_of_box),
                    "temperature": 0.0,
                    "max_tokens": 512,
                },
            },
            "embedder": {
                "provider": "fastembed",
                "config": {
                    "model": "BAAI/bge-small-en-v1.5",
                    "embedding_dims": 384,
                },
            },
            "vector_store": {
                "provider": "qdrant",
                "config": {
                    "collection_name": f"mem0_{self.user_id[:32]}",
                    "embedding_model_dims": 384,
                    "path": str(self.qdrant_dir),
                    "on_disk": True,
                },
            },
        }
        self.memory = Memory.from_config(cfg)

    def ingest_sample(self, sample: BenchmarkSample) -> Dict[str, Any]:
        meta_path = self.work_dir / "mem0_ingest_meta.json"
        if meta_path.exists():
            return json.loads(meta_path.read_text(encoding="utf-8"))

        before_tel = self.gateway.telemetry.snapshot()
        t_start = time.monotonic()
        added_total = 0
        llm_errors = 0

        for turn in sample.turns:
            dt = datetime.fromisoformat(turn.timestamp_iso)
            self.current_obs_date = dt.date().isoformat()
            msgs = [{"role": "user", "content": turn.user_text}]
            if turn.assistant_text and turn.assistant_text != "Recorded conversation segment.":
                msgs.append({"role": "assistant", "content": turn.assistant_text})
            try:
                res = self.memory.add(
                    msgs,
                    user_id=self.user_id,
                    metadata={"session_id": turn.session_id, "session_date": turn.date_label},
                )
                added_total += len((res or {}).get("results") or [])
            except Exception as exc:
                llm_errors += 1

        wall_s = round(time.monotonic() - t_start, 3)
        after_tel = self.gateway.telemetry.snapshot()
        caller_name = "mem0_raw_oob" if self.raw_out_of_box else "mem0_ingest"
        llm_delta = TelemetryStore.diff(before_tel, after_tel, caller_name)

        all_mems = self.memory.get_all(filters={"user_id": self.user_id}, top_k=500).get("results", [])
        meta = {
            "turns_ingested": len(sample.turns),
            "wall_seconds": wall_s,
            "avg_turn_wall_ms": round(wall_s * 1000.0 / max(len(sample.turns), 1), 2),
            "memories_added_events": added_total,
            "stored_memories_total": len(all_mems),
            "add_exceptions": llm_errors,
            "llm_telemetry": llm_delta,
        }
        if not self.raw_out_of_box:
            meta_path.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
        return meta

    def recall(self, question: EvalQuestion, top_k: int = 12) -> Dict[str, Any]:
        t0 = time.monotonic()
        res = self.memory.search(
            question.question,
            filters={"user_id": self.user_id},
            top_k=top_k,
            threshold=0.1,
        )
        dt_ms = round((time.monotonic() - t0) * 1000.0, 2)
        items = (res or {}).get("results") or []
        lines = []
        for it in items:
            txt = (it.get("memory") or "").strip()
            if not txt:
                continue
            meta = it.get("metadata") or {}
            s_date = meta.get("session_date") or (it.get("created_at") or "")[:10]
            sc = it.get("score")
            tag = f"[Mem0 Memory | Date: {s_date}" + (f" | Score: {sc:.3f}]" if isinstance(sc, (int, float)) else "]")
            lines.append(f"{tag} {txt}")

        evidence = AgentSessionSystem._pack_evidence(lines, MAX_EVIDENCE_CHARS)
        return {
            "evidence": evidence,
            "recall_ms": dt_ms,
            "memories_returned": len(lines),
        }

    def close(self):
        try:
            if hasattr(self, "memory") and hasattr(self.memory, "vector_store"):
                client = getattr(self.memory.vector_store, "client", None)
                if client and hasattr(client, "close"):
                    client.close()
        except Exception:
            pass
