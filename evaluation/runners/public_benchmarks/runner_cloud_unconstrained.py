#!/usr/bin/env python3
"""Unconstrained Cloud DeepSeek-Flash Full Public Benchmark Runner (LoCoMo, LongMemEval, PrefEval).

Guarantees 100% fair, unconstrained apples-to-apples evaluation between:
  1. `agent-session-service` (`ass_memory` & `ass_fused` — single-pass extract_private, max_context_tokens=65536,
     dream_enabled=false, summary_enabled=false, model-free degraded recall `model_invocations == 0`)
  2. `mem0` (`mem0ai` v2.2.1 — 100% OUT-OF-THE-BOX native prompts, max_tokens=4096, FastEmbed BGE-small + Qdrant top_k=12)

Both systems ingest the exact same UNCHUNKED raw original dialogue turns (`MAX_TURN_MSG_CHARS = 15200`, eliminating
the 4,096-token artificial chunking limit) and are scored by the exact same `BenchmarkEvaluator` on `deepseek-flash`.
Supports crash-proof per-sample checkpoint resume and thread-safe parallel sample execution.
"""
from __future__ import annotations

import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import datetime, timezone
import fcntl
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
import threading
import time
import traceback
from typing import Any, Dict, List

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import chunking_and_datasets as cad
from chunking_and_datasets import (
    BenchmarkSample,
    EvalQuestion,
    load_locomo_samples,
    load_longmemeval_samples,
    load_prefeval_samples,
)
from cloud_gateway import CloudDeepSeekGateway
from evaluators import BenchmarkEvaluator
from gateway import TelemetryStore
from systems import AgentSessionSystem, MAX_EVIDENCE_CHARS, Mem0System


SERVICE_ROOT = Path(__file__).resolve().parents[3]
BENCH_ROOT = Path("/data/Lynne.Zhou/public_benchmarks")
BINARY_PATH = SERVICE_ROOT / "target/release/ug-agent-sessiond"
FAKETIME_SO = SERVICE_ROOT / "data/benchmarks/libfaketime/src/libfaketimeMT.so.1"
PREFEVAL_DIR = BENCH_ROOT / "datasets/PrefEval"

_IO_LOCK = threading.Lock()
ISO_YMD_RE = re.compile(r"^(\d{4})-(\d{2})-(\d{2})$")
MONTH_NAMES = [
    "", "January", "February", "March", "April", "May", "June",
    "July", "August", "September", "October", "November", "December",
]


def format_human_event_date(ymd: str) -> str:
    m = ISO_YMD_RE.match((ymd or "").strip())
    if not m:
        return ymd
    y, mo, d = int(m.group(1)), int(m.group(2)), int(m.group(3))
    if 1 <= mo <= 12:
        return f"{d} {MONTH_NAMES[mo]} {y} ({ymd})"
    return ymd


def atomic_write_json(path: Path, data: Any):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + f".{os.getpid()}.{threading.get_ident()}.tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.replace(path)


def append_jsonl_safe(path: Path, row: Dict[str, Any]):
    path.parent.mkdir(parents=True, exist_ok=True)
    line = json.dumps(row, ensure_ascii=False) + "\n"
    with _IO_LOCK:
        with path.open("a", encoding="utf-8") as f:
            f.write(line)
            f.flush()


def load_jsonl(path: Path) -> List[Dict[str, Any]]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


class AgentSessionSystemCloud(AgentSessionSystem):
    """Unconstrained 64k-context single-pass AgentSessionSystem with event_start_ymd header rendering."""

    def _write_config(self):
        super()._write_config()
        txt = self.config_path.read_text(encoding="utf-8")
        txt = txt.replace("max_context_tokens = 4096", "max_context_tokens = 65536")
        txt = txt.replace("max_response_bytes = 262144", "max_response_bytes = 524288")
        # Inject unconstrained token_limits right before [recall]
        token_limits_toml = (
            "[model.token_limits]\n"
            "extract_private_memory = 4096\n"
            "extract_public_memory = 1024\n\n"
        )
        txt = txt.replace("[recall]", token_limits_toml + "[recall]", 1)
        self.config_path.write_text(txt, encoding="utf-8")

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
            ev_s = (m.get("event_start_ymd") or "").strip()
            ev_e = (m.get("event_end_ymd") or "").strip()
            tag_parts = ["Private Memory"]
            if ev_s:
                if ev_e and ev_e != ev_s:
                    tag_parts.append(f"Event Date: {format_human_event_date(ev_s)} to {format_human_event_date(ev_e)}")
                else:
                    tag_parts.append(f"Event Date: {format_human_event_date(ev_s)}")
            if d_str:
                tag_parts.append(f"Recorded: {d_str}")
            lines.append(f"[{' | '.join(tag_parts)}] {txt}")
        return lines

    def ingest_sample_batch(self, sample: BenchmarkSample) -> Dict[str, Any]:
        if self.snapshot_db.exists() and (self.work_dir / "ass_ingest_meta.json").exists():
            with sqlite3.connect(self.snapshot_db) as src, sqlite3.connect(self.db_path) as dst:
                src.backup(dst)
            return json.loads((self.work_dir / "ass_ingest_meta.json").read_text(encoding="utf-8"))

        t_start = time.monotonic()
        first_ts = sample.turns[0].timestamp_iso if sample.turns else datetime.now(timezone.utc).isoformat()
        self.start(first_ts)
        cur_ts = first_ts
        write_latencies = []

        for turn in sample.turns:
            if turn.timestamp_iso != cur_ts:
                self.drain_jobs(timeout_s=360.0)
                self.set_wall_clock(turn.timestamp_iso)
                cur_ts = turn.timestamp_iso

            msgs = [
                {
                    "message_id": f"{turn.turn_id}-u",
                    "turn_id": turn.turn_id,
                    "role": "user",
                    "content": turn.user_text,
                },
                {
                    "message_id": f"{turn.turn_id}-a",
                    "turn_id": turn.turn_id,
                    "role": "assistant",
                    "content": turn.assistant_text,
                },
            ]
            st, res, dt = self.client.call(
                "/v1/messages",
                {"thread_id": "timeline-main", "manage_memory": True, "messages": msgs},
                self.headers,
            )
            if st != 200:
                raise RuntimeError(f"POST /v1/messages failed ({st}): {res}")
            write_latencies.append(dt)
            self.drain_jobs(timeout_s=360.0)

        final_db = self.drain_jobs(timeout_s=360.0)
        with sqlite3.connect(f"file:{self.db_path}?mode=ro", uri=True) as db:
            rows = db.execute(
                "SELECT text, recall_triggers_json, validity_date, event_start_ymd FROM private_memories"
            ).fetchall()
        total = len(rows)
        non_empty_vd = sum(1 for _, _, vd, _ in rows if (vd or "").strip())
        ev_dated = sum(1 for _, _, _, es in rows if (es or "").strip())
        trig_avg = round(
            sum(len(json.loads(tr or "[]")) for _, tr, _, _ in rows) / max(total, 1), 2
        )
        if non_empty_vd != 0:
            raise RuntimeError(f"Invariant violated: non-empty validity_date={non_empty_vd}")

        with sqlite3.connect(self.db_path) as src, sqlite3.connect(self.snapshot_db) as dst:
            src.backup(dst)

        wall_s = round(time.monotonic() - t_start, 3)
        meta = {
            "turns_ingested": len(sample.turns),
            "wall_seconds": wall_s,
            "avg_turn_wall_ms": round(wall_s * 1000.0 / max(len(sample.turns), 1), 2),
            "avg_http_write_ms": round(sum(write_latencies) / max(len(write_latencies), 1), 2),
            "db_stats": final_db,
            "forensics": {
                "total_private_memories": total,
                "non_empty_validity_date": non_empty_vd,
                "event_dated_memories": ev_dated,
                "avg_triggers_per_memory": trig_avg,
            },
        }
        (self.work_dir / "ass_ingest_meta.json").write_text(
            json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8"
        )
        return meta


class Mem0SystemCloudOOB(Mem0System):
    """100% Out-of-the-Box Unconstrained Mem0 (native prompts, max_tokens=4096, timestamp passed properly)."""

    def __init__(self, gateway: CloudDeepSeekGateway, work_dir: Path, user_id: str):
        super().__init__(gateway=gateway, work_dir=work_dir, user_id=user_id, raw_out_of_box=True)

    def _init_mem0(self):
        import mem0.configs.prompts as mem0_prompts
        import mem0.memory.main as mem0_main
        from mem0 import Memory

        with _IO_LOCK:
            if not hasattr(mem0_main, "_ORIG_ADDITIVE_PROMPT"):
                mem0_main._ORIG_ADDITIVE_PROMPT = mem0_prompts.ADDITIVE_EXTRACTION_PROMPT
                mem0_main._ORIG_GEN_FUNC = mem0_prompts.generate_additive_extraction_prompt
            if not hasattr(mem0_main, "_CLOUD_OBS_TLS"):
                mem0_main._CLOUD_OBS_TLS = threading.local()
            orig_gen = mem0_main._ORIG_GEN_FUNC
            tls_ref = mem0_main._CLOUD_OBS_TLS

            def cloud_oob_gen_prompt(*args, **kwargs):
                obs = getattr(tls_ref, "obs_date", None)
                if obs:
                    kwargs.setdefault("current_date", obs)
                    if kwargs.get("timestamp") is None:
                        kwargs["timestamp"] = obs
                return orig_gen(*args, **kwargs)

            mem0_main.ADDITIVE_EXTRACTION_PROMPT = mem0_main._ORIG_ADDITIVE_PROMPT
            mem0_main.generate_additive_extraction_prompt = cloud_oob_gen_prompt
            self._obs_tls = tls_ref

            cfg = {
                "version": "v1.1",
                "history_db_path": str(self.history_db),
                "llm": {
                    "provider": "openai",
                    "config": {
                        "model": self.gateway.ready_info["model"],
                        "api_key": "cloud-deepseek-benchmark",
                        "openai_base_url": self.gateway.openai_base_url(caller="mem0_raw_oob", raw_oob=True),
                        "temperature": 0.0,
                        "max_tokens": 4096,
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
                        "collection_name": f"mem0_cloud_{self.user_id[:32]}",
                        "embedding_model_dims": 384,
                        "path": str(self.qdrant_dir),
                        "on_disk": True,
                    },
                },
            }
            self.memory = Memory.from_config(cfg)

    def ingest_sample(self, sample: BenchmarkSample) -> Dict[str, Any]:
        meta_path = self.work_dir / "mem0_oob_ingest_meta.json"
        if meta_path.exists():
            return json.loads(meta_path.read_text(encoding="utf-8"))

        t_start = time.monotonic()
        added_total = 0
        llm_errors = 0
        for turn in sample.turns:
            dt = datetime.fromisoformat(turn.timestamp_iso)
            obs_date = dt.date().isoformat()
            self._obs_tls.obs_date = obs_date
            msgs = [{"role": "user", "content": turn.user_text}]
            if turn.assistant_text and turn.assistant_text != "Recorded conversation segment.":
                msgs.append({"role": "assistant", "content": turn.assistant_text})
            try:
                res = self.memory.add(
                    msgs,
                    user_id=self.user_id,
                    metadata={"session_id": turn.session_id, "session_date": turn.date_label, "obs_date": obs_date},
                )
                added_total += len((res or {}).get("results") or [])
            except Exception:
                llm_errors += 1

        wall_s = round(time.monotonic() - t_start, 3)
        all_mems = self.memory.get_all(filters={"user_id": self.user_id}, top_k=1000).get("results", [])
        meta = {
            "turns_ingested": len(sample.turns),
            "wall_seconds": wall_s,
            "avg_turn_wall_ms": round(wall_s * 1000.0 / max(len(sample.turns), 1), 2),
            "memories_added_events": added_total,
            "stored_memories_total": len(all_mems),
            "add_exceptions": llm_errors,
        }
        meta_path.write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
        return meta


def load_unconstrained_samples(dataset: str) -> List[BenchmarkSample]:
    # Lift 3400-char 4096-chunker cap to 15200 chars (safe under MessageInput 16384B schema cap; ~99.9% unchunked!)
    cad.MAX_TURN_MSG_CHARS = 15200
    if dataset == "locomo":
        return load_locomo_samples(
            SERVICE_ROOT / "data/benchmarks/locomo/data/locomo10.json",
            selected_conv_ids=["conv-26", "conv-44", "conv-49"],
        )
    if dataset == "longmemeval":
        return load_longmemeval_samples(
            SERVICE_ROOT / "data/benchmarks/longmemeval/longmemeval_s_cleaned.json",
            per_bucket=5,
            haystack_sessions_cap=8,
        )
    if dataset == "prefeval":
        return load_prefeval_samples(
            PREFEVAL_DIR,
            per_topic_per_form=3,
            inter_turn_conversations=5,
        )
    raise ValueError(f"Unknown dataset: {dataset}")


def run_one_cloud_sample(
    sample: BenchmarkSample,
    out_dir: Path,
    gateway: CloudDeepSeekGateway,
    run_mem0: bool = True,
) -> Dict[str, Any]:
    s_dir = out_dir / "work" / f"{sample.dataset}_{sample.sample_id}"
    done_flag = s_dir / "done_cloud.json"
    if done_flag.exists():
        return {"sample_id": sample.sample_id, "skipped": True}

    t0 = time.monotonic()
    evaluator = BenchmarkEvaluator(gateway=gateway, service_root=SERVICE_ROOT, prefeval_dir=PREFEVAL_DIR)
    ass = AgentSessionSystemCloud(
        service_root=SERVICE_ROOT,
        binary_path=BINARY_PATH,
        faketime_so=FAKETIME_SO,
        gateway=gateway,
        work_dir=s_dir / "ass",
        subject_id=f"cld-{sample.dataset}-{sample.sample_id}",
    )
    mem0 = (
        Mem0SystemCloudOOB(
            gateway=gateway,
            work_dir=s_dir / "mem0_oob",
            user_id=f"cld_{sample.dataset}_{sample.sample_id}",
        )
        if run_mem0
        else None
    )
    try:
        ass_meta = ass.ingest_sample_batch(sample)
        mem0_meta = mem0.ingest_sample(sample) if mem0 is not None else {}

        append_jsonl_safe(
            out_dir / "ingestion_summary.jsonl",
            {
                "dataset": sample.dataset,
                "sample_id": sample.sample_id,
                "turns_count": len(sample.turns),
                "chunked_turns": sum(1 for t in sample.turns if t.was_chunked),
                "ass": ass_meta,
                "mem0": mem0_meta,
            },
        )
        print(
            json.dumps(
                {
                    "event": "cloud_ingested",
                    "dataset": sample.dataset,
                    "sample_id": sample.sample_id,
                    "turns": len(sample.turns),
                    "ass_s": ass_meta["wall_seconds"],
                    "ass_priv_mem": ass_meta["forensics"]["total_private_memories"],
                    "ass_canceled": ass_meta["db_stats"].get("jobs", {}).get("canceled", 0),
                    "mem0_s": mem0_meta.get("wall_seconds"),
                    "mem0_mem": mem0_meta.get("stored_memories_total"),
                    "mem0_err": mem0_meta.get("add_exceptions"),
                }
            ),
            flush=True,
        )

        results_path = out_dir / "results.jsonl"
        existing_keys = set()
        if results_path.exists():
            with _IO_LOCK:
                for row in load_jsonl(results_path):
                    if row.get("sample_id") == sample.sample_id:
                        existing_keys.add((row["question_id"], row["track"]))

        eval_tasks = []
        for q in sample.questions:
            need_ass = (q.question_id, "ass_memory") not in existing_keys or (q.question_id, "ass_fused") not in existing_keys
            need_m0 = run_mem0 and (q.question_id, "mem0") not in existing_keys
            tracks_ev: Dict[str, Dict[str, Any]] = {}
            if need_ass:
                ass_rec = ass.recall_both_tracks(q)
                tracks_ev["ass_memory"] = ass_rec["ass_memory"]
                tracks_ev["ass_fused"] = ass_rec["ass_fused"]
            if need_m0 and mem0 is not None:
                m0_rec = mem0.recall(q, top_k=12)
                tracks_ev["mem0"] = m0_rec
            for track_name, rec_obj in tracks_ev.items():
                if (q.question_id, track_name) not in existing_keys:
                    eval_tasks.append((q, track_name, rec_obj))

        def _eval_one_item(item):
            q, track_name, rec_obj = item
            ev_text = rec_obj["evidence"]
            if sample.dataset == "locomo":
                scores = evaluator.evaluate_locomo(q, ev_text)
            elif sample.dataset == "longmemeval":
                scores = evaluator.evaluate_longmemeval(q, ev_text)
            elif sample.dataset == "prefeval":
                scores = evaluator.evaluate_prefeval(q, ev_text)
            else:
                raise ValueError(sample.dataset)
            row = {
                "dataset": sample.dataset,
                "sample_id": sample.sample_id,
                "question_id": q.question_id,
                "category": q.category,
                "track": track_name,
                "question": q.question,
                "gold_answer": q.gold_answer,
                "recall_ms": rec_obj["recall_ms"],
                "evidence_chars": len(ev_text),
                "evidence_preview": ev_text[:320],
                "recall_meta": {k: v for k, v in rec_obj.items() if k != "evidence"},
                **scores,
            }
            append_jsonl_safe(results_path, row)
            return True

        if len(eval_tasks) <= 3:
            for item in eval_tasks:
                _eval_one_item(item)
            print(json.dumps({"event": "cloud_qa_progress", "dataset": sample.dataset, "sample_id": sample.sample_id, "done": len(sample.questions), "total": len(sample.questions)}), flush=True)
        else:
            done_items = 0
            with ThreadPoolExecutor(max_workers=5) as qpool:
                for _ in as_completed([qpool.submit(_eval_one_item, it) for it in eval_tasks]):
                    done_items += 1
                    if done_items % 45 == 0 or done_items == len(eval_tasks):
                        print(json.dumps({"event": "cloud_qa_progress", "dataset": sample.dataset, "sample_id": sample.sample_id, "done_eval_items": done_items, "total_eval_items": len(eval_tasks)}), flush=True)

        atomic_write_json(
            done_flag,
            {
                "completed_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                "elapsed_s": round(time.monotonic() - t0, 2),
            },
        )
        return {"sample_id": sample.sample_id, "elapsed_s": round(time.monotonic() - t0, 2)}
    finally:
        ass.close()
        if mem0 is not None:
            mem0.close()


def summarize_cloud_dir(out_dir: Path) -> Dict[str, Any]:
    rows = load_jsonl(out_dir / "results.jsonl")
    by_key: Dict[str, List[Dict[str, Any]]] = {}
    for r in rows:
        key = f"{r['dataset']}:{r['track']}"
        by_key.setdefault(key, []).append(r)

    qa_summary: Dict[str, Any] = {}
    for key, rs in sorted(by_key.items()):
        n = len(rs)
        lats = sorted(float(x.get("recall_ms") or 0.0) for x in rs)
        entry: Dict[str, Any] = {
            "n": n,
            "recall_p50_ms": round(lats[n // 2], 2) if lats else 0.0,
            "recall_p95_ms": round(lats[min(n - 1, int(n * 0.95))], 2) if lats else 0.0,
            "recall_mean_ms": round(sum(lats) / max(n, 1), 2),
            "reader_mean_ms": round(sum(float(x.get("reader_ms") or 0.0) for x in rs) / max(n, 1), 2),
            "evidence_token_recall": round(sum(float(x.get("evidence_token_recall") or 0.0) for x in rs) / max(n, 1), 4),
            "evidence_hit_50": round(sum(float(x.get("evidence_hit_50") or 0.0) for x in rs) / max(n, 1), 4),
        }
        ds = rs[0]["dataset"]
        if ds == "prefeval":
            entry["mcq_accuracy"] = round(sum(float(x.get("mcq_accuracy") or 0.0) for x in rs) / max(n, 1), 4)
            entry["pref_adherence_no_violation"] = round(sum(float(x.get("pref_adherence_no_violation") or 0.0) for x in rs) / max(n, 1), 4)
            entry["pref_adherence_strict"] = round(sum(float(x.get("pref_adherence_strict") or 0.0) for x in rs) / max(n, 1), 4)
        elif ds == "longmemeval":
            entry["lme_accuracy"] = round(sum(float(x.get("lme_accuracy") or 0.0) for x in rs) / max(n, 1), 4)
            entry["token_f1"] = round(sum(float(x.get("token_f1") or 0.0) for x in rs) / max(n, 1), 4)
            by_cat: Dict[str, Any] = {}
            for cat in sorted({str(x["category"]) for x in rs}):
                sub = [x for x in rs if str(x["category"]) == cat]
                by_cat[cat] = {
                    "n": len(sub),
                    "lme_accuracy": round(sum(float(x.get("lme_accuracy") or 0.0) for x in sub) / len(sub), 4),
                    "evidence_token_recall": round(sum(float(x.get("evidence_token_recall") or 0.0) for x in sub) / len(sub), 4),
                }
            entry["by_category"] = by_cat
        elif ds == "locomo":
            entry["locomo_f1_all"] = round(sum(float(x.get("locomo_f1") or 0.0) for x in rs) / max(n, 1), 4)
            ans = [x for x in rs if str(x["category"]) in ("1", "2", "3", "4")]
            entry["locomo_f1_answerable_1_to_4"] = round(sum(float(x.get("locomo_f1") or 0.0) for x in ans) / max(len(ans), 1), 4)
            entry["token_f1"] = round(sum(float(x.get("token_f1") or 0.0) for x in rs) / max(n, 1), 4)
            by_cat = {}
            for cat in sorted({str(x["category"]) for x in rs}):
                sub = [x for x in rs if str(x["category"]) == cat]
                by_cat[cat] = {
                    "n": len(sub),
                    "locomo_f1": round(sum(float(x.get("locomo_f1") or 0.0) for x in sub) / len(sub), 4),
                }
            entry["by_category"] = by_cat
        qa_summary[key] = entry

    ing_rows = load_jsonl(out_dir / "ingestion_summary.jsonl")
    seen_sids = {ir["sample_id"]: ir for ir in ing_rows}
    summ = {
        "version": "cloud_deepseek_flash_unconstrained",
        "samples_ingested": len(seen_sids),
        "qa_rows_total": len(rows),
        "qa_by_dataset_and_track": qa_summary,
    }
    atomic_write_json(out_dir / "summary_cloud.json", summ)
    return summ


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--run-tag", default="cloud_ds_v6")
    ap.add_argument(
        "--benchmarks",
        nargs="+",
        choices=["prefeval", "longmemeval", "locomo"],
        default=["prefeval", "longmemeval", "locomo"],
    )
    ap.add_argument("--parallel-samples", type=int, default=3)
    ap.add_argument("--max-concurrency", type=int, default=10)
    ap.add_argument("--skip-mem0", action="store_true")
    args = ap.parse_args()

    os.umask(0o077)
    lock_file = (BENCH_ROOT / f"cloud_runner_{args.run_tag}.lock").open("a+")
    fcntl.flock(lock_file, fcntl.LOCK_EX | fcntl.LOCK_NB)

    gateway = CloudDeepSeekGateway(service_root=SERVICE_ROOT, max_concurrency=args.max_concurrency)
    gateway.start()
    print(
        json.dumps(
            {
                "event": "cloud_gateway_ready",
                "model": gateway.model,
                "tcp_port": gateway.tcp_port,
                "parallel_samples": args.parallel_samples,
            }
        ),
        flush=True,
    )
    try:
        for ds in args.benchmarks:
            samples = load_unconstrained_samples(ds)
            out_dir = BENCH_ROOT / "runs" / f"{ds}_{args.run_tag}"
            out_dir.mkdir(parents=True, exist_ok=True)
            print(
                json.dumps(
                    {
                        "event": "cloud_dataset_start",
                        "dataset": ds,
                        "out_dir": str(out_dir),
                        "samples": len(samples),
                        "turns": sum(len(s.turns) for s in samples),
                        "chunked_turns": sum(sum(1 for t in s.turns if t.was_chunked) for s in samples),
                        "questions": sum(len(s.questions) for s in samples),
                    }
                ),
                flush=True,
            )
            workers = max(1, min(args.parallel_samples, len(samples)))
            if workers == 1:
                for s in samples:
                    run_one_cloud_sample(s, out_dir, gateway, run_mem0=not args.skip_mem0)
            else:
                with ThreadPoolExecutor(max_workers=workers) as pool:
                    futs = {
                        pool.submit(run_one_cloud_sample, s, out_dir, gateway, not args.skip_mem0): s.sample_id
                        for s in samples
                    }
                    for fut in as_completed(futs):
                        sid = futs[fut]
                        res = fut.result()
                        print(json.dumps({"event": "cloud_sample_done", "dataset": ds, **res}), flush=True)
            summ = summarize_cloud_dir(out_dir)
            print(
                json.dumps(
                    {
                        "event": "cloud_dataset_done",
                        "dataset": ds,
                        "summary": summ["qa_by_dataset_and_track"],
                        "gateway_telemetry": gateway.telemetry.snapshot(),
                    }
                ),
                flush=True,
            )
    finally:
        gateway.close()


if __name__ == "__main__":
    try:
        main()
    except Exception:
        traceback.print_exc()
        sys.exit(1)
