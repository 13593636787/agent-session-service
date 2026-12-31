#!/usr/bin/env python3
"""Standalone Unified Benchmark Evaluation Engine for `agent-session-service` (`ass_bench.py`).

Unifies all 4 evaluation tiers and all 4 authoritative public benchmarks (`LoCoMo`, `LongMemEval`,
`PrefEval`, and `PersonalMem` / `PersonaMem-v2`) plus `shared_memory_suite_v1` and `module_gate_395`
behind a single crash-resilient, zero-intrusion, multi-track CLI:

  - Profiles:
      * `edge_4096`           : Local Edge `Qwen3.5-4B-llm` (4096-token budget, 3400-char turn chunking)
      * `cloud_unconstrained` : Cloud 64k+ model (`deepseek-flash`, raw 15200-char unchunked turns)
  - Suites:
      * `public_full`    : Full stratified LoCoMo (553) + LongMemEval (35) + PrefEval (72) + PersonalMem (271)
      * `public_fast`    : Daily fast dev subset across all 4 public benchmarks
      * `public_holdout` : Zero-overlap blind anti-overfitting holdout suite across unseen topics/personas
      * `shared`         : 44-question 8-domain cross-platform `shared_memory_suite_v1`
      * `module_gate`    : 395-case deterministic millisecond Rust module & BM25F routing gate
  - Tracks:
      * `ass_memory`     : Cross-thread pure long-term memory recall (`POST /v1/recall/fused`, model_invocations=0)
      * `ass_fused`      : Same-thread 4-source fused recall (`public + private + context`, model_invocations=0)
      * `mem0`           : External `mem0ai` v2.2.1 baseline (same LLM + FastEmbed BGE-small + Qdrant)

Features:
  - Per-sample SQLite snapshot persistence (`maintained.sqlite`) & cross-track reuse (zero re-ingestion)
  - Per-question incremental checkpointing (`results.jsonl`) & crash-safe resume
  - Real-time `status.json` heartbeat + automatic `summary.json` & Markdown `REPORT.md` generation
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
import sqlite3
import subprocess
import sys
import threading
import time
import traceback
from typing import Any, Dict, List, Optional

EVAL_DIR = Path(__file__).resolve().parent
SERVICE_ROOT = EVAL_DIR.parent
RUNNERS_DIR = EVAL_DIR / "runners"
PUB_HARNESS_DIR = RUNNERS_DIR / "public_benchmarks"

for p in (str(RUNNERS_DIR), str(PUB_HARNESS_DIR)):
    if p not in sys.path:
        sys.path.insert(0, p)

import chunking_and_datasets as cad
from chunking_and_datasets import (
    BenchmarkSample,
    load_locomo_samples,
    load_longmemeval_samples,
    load_personalmem_samples,
    load_prefeval_samples,
)
from cloud_gateway import CloudDeepSeekGateway
from evaluators import BenchmarkEvaluator
from gateway import Edge4BGateway, TelemetryStore
from runner_cloud_unconstrained import AgentSessionSystemCloud, Mem0SystemCloudOOB
from systems import AgentSessionSystem, Mem0System

_IO_LOCK = threading.Lock()
ISO_DATE_RE = cad.re.compile(r"\b20\d{2}-\d{2}(?:-\d{2})?\b")


def resolve_bench_paths(data_root: Optional[str] = None) -> Dict[str, Path]:
    ext_root = Path(data_root or os.environ.get("ASS_BENCH_DATA_ROOT", "/data/Lynne.Zhou/public_benchmarks"))
    prefeval_dir = SERVICE_ROOT / "data/benchmarks/prefeval"
    if not prefeval_dir.exists():
        prefeval_dir = ext_root / "datasets/PrefEval"
    personalmem_dir = SERVICE_ROOT / "data/benchmarks/personalmem"
    if not personalmem_dir.exists():
        personalmem_dir = ext_root / "datasets/PersonalMem"
    return {
        "binary": SERVICE_ROOT / "target/release/ug-agent-sessiond",
        "faketime": SERVICE_ROOT / "data/benchmarks/libfaketime/src/libfaketimeMT.so.1",
        "locomo": SERVICE_ROOT / "data/benchmarks/locomo/data/locomo10.json",
        "longmemeval": SERVICE_ROOT / "data/benchmarks/longmemeval/longmemeval_s_cleaned.json",
        "prefeval": prefeval_dir,
        "personalmem": personalmem_dir,
        "full_manifest": EVAL_DIR / "e2e_full/public_benchmarks_manifest.json",
        "fast_manifest": EVAL_DIR / "e2e_fast/public_dev_fast_manifest.json",
        "holdout_manifest": EVAL_DIR / "anti_overfit/public_holdout_manifest.json",
    }


def atomic_write_json(path: Path, data: Any):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + f".{os.getpid()}.{threading.get_ident()}.tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.replace(path)


def atomic_write_text(path: Path, text: str):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + f".{os.getpid()}.{threading.get_ident()}.tmp")
    tmp.write_text(text, encoding="utf-8")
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
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            out.append(json.loads(line))
    return out


def percentile(vals: List[float], p: float) -> float:
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = min(len(s) - 1, max(0, int(len(s) * p)))
    return round(s[idx], 2)


class UnifiedAssEdgeAdapter(AgentSessionSystem):
    """Production `v8.2+` Edge 4096 adapter using atomic batch `/v1/messages` + `event_start_ymd` formatting."""

    @staticmethod
    def _format_private_memories(priv_obj: Dict[str, Any]) -> List[str]:
        return AgentSessionSystemCloud._format_private_memories(priv_obj)

    def memory_forensics(self) -> Dict[str, Any]:
        if not self.db_path.exists():
            return {}
        with sqlite3.connect(f"file:{self.db_path}?mode=ro", uri=True) as db:
            rows = db.execute(
                "SELECT text, recall_triggers_json, validity_date, evidence, event_start_ymd FROM private_memories"
            ).fetchall()
        total = len(rows)
        non_empty_vd = sum(1 for _, _, vd, _, _ in rows if (vd or "").strip())
        iso_dated = sum(1 for txt, _, _, _, _ in rows if ISO_DATE_RE.search(txt or ""))
        ev_dated = sum(1 for _, _, _, _, es in rows if (es or "").strip())
        trig_counts = []
        for _, tr_j, _, _, _ in rows:
            try:
                trig_counts.append(len(json.loads(tr_j or "[]")))
            except Exception:
                trig_counts.append(0)
        return {
            "total_private_memories": total,
            "non_empty_validity_date": non_empty_vd,
            "iso_dated_memories": iso_dated,
            "event_dated_memories": ev_dated,
            "avg_triggers_per_memory": round(sum(trig_counts) / max(total, 1), 2),
        }

    def ingest_sample(self, sample: BenchmarkSample) -> Dict[str, Any]:
        meta_file = self.work_dir / "ass_ingest_meta.json"
        if self.snapshot_db.exists() and meta_file.exists():
            with sqlite3.connect(self.snapshot_db) as src, sqlite3.connect(self.db_path) as dst:
                src.backup(dst)
            return json.loads(meta_file.read_text(encoding="utf-8"))

        t_start = time.monotonic()
        first_ts = sample.turns[0].timestamp_iso if sample.turns else datetime.now(timezone.utc).isoformat()
        self.start(first_ts)
        cur_ts = first_ts
        write_latencies = []

        for turn in sample.turns:
            if turn.timestamp_iso != cur_ts:
                self.drain_jobs()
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
            self.drain_jobs()

        final_db = self.drain_jobs()
        forensics = self.memory_forensics()
        wall_s = round(time.monotonic() - t_start, 3)

        if final_db.get("dream_jobs", 0) != 0 or final_db.get("summary_jobs", 0) != 0:
            raise RuntimeError(f"Expected 0 dream/summary jobs, got {final_db}")
        if forensics.get("non_empty_validity_date", 0) != 0:
            raise RuntimeError(f"Invariant violated: non-empty validity_date={forensics}")

        with sqlite3.connect(self.db_path) as src, sqlite3.connect(self.snapshot_db) as dst:
            src.backup(dst)

        meta = {
            "turns_ingested": len(sample.turns),
            "wall_seconds": wall_s,
            "avg_turn_wall_ms": round(wall_s * 1000.0 / max(len(sample.turns), 1), 2),
            "avg_http_write_ms": round(sum(write_latencies) / max(len(write_latencies), 1), 2),
            "db_stats": final_db,
            "forensics": forensics,
        }
        atomic_write_json(meta_file, meta)
        return meta


def load_suite_samples(
    suite: str,
    benchmarks: List[str],
    profile: str,
    paths: Dict[str, Path],
) -> Dict[str, List[BenchmarkSample]]:
    cad.MAX_TURN_MSG_CHARS = 3400 if profile == "edge_4096" else 15200
    full_mf = json.loads(paths["full_manifest"].read_text(encoding="utf-8"))
    fast_mf = json.loads(paths["fast_manifest"].read_text(encoding="utf-8"))
    hold_mf = json.loads(paths["holdout_manifest"].read_text(encoding="utf-8"))

    out: Dict[str, List[BenchmarkSample]] = {}
    for ds in benchmarks:
        if ds == "locomo":
            if suite == "public_fast":
                cfg = fast_mf["locomo"]
                full_conv = load_locomo_samples(paths["locomo"], selected_conv_ids=[cfg["sample_id"]])[0]
                allowed = {f"session_{i}" for i in range(1, int(cfg["max_session"]) + 1)}
                qids = set(cfg["question_ids"])
                out["locomo"] = [
                    BenchmarkSample(
                        dataset="locomo",
                        sample_id=full_conv.sample_id,
                        turns=[t for t in full_conv.turns if t.session_id in allowed],
                        questions=[q for q in full_conv.questions if q.question_id in qids],
                        metadata={**full_conv.metadata, "slice": f"S1..S{cfg['max_session']}"},
                    )
                ]
            elif suite == "public_holdout":
                out["locomo"] = load_locomo_samples(paths["locomo"], selected_conv_ids=["conv-49"])
            else:
                cids = full_mf["datasets"]["locomo"]["stratified_conv_ids"]
                out["locomo"] = load_locomo_samples(paths["locomo"], selected_conv_ids=cids)

        elif ds == "longmemeval":
            all_lme = load_longmemeval_samples(paths["longmemeval"], per_bucket=5, haystack_sessions_cap=6)
            if suite == "public_fast":
                keep = set(fast_mf["longmemeval"]["sample_ids"])
                out["longmemeval"] = [s for s in all_lme if s.sample_id in keep]
            elif suite == "public_holdout":
                keep = set(hold_mf["longmemeval_held_out_sample_ids"][:12])
                out["longmemeval"] = [s for s in all_lme if s.sample_id in keep]
            else:
                out["longmemeval"] = all_lme

        elif ds == "prefeval":
            all_pe = load_prefeval_samples(paths["prefeval"], per_topic_per_form=3, inter_turn_conversations=5)
            if suite == "public_fast":
                keep = set(fast_mf["prefeval"]["sample_ids"])
                out["prefeval"] = [s for s in all_pe if s.sample_id in keep]
            elif suite == "public_holdout":
                unseen = fast_mf["prefeval"]["held_out_unseen_topics"]
                keep = {f"pref-{fm}-{tp}-00" for tp in unseen for fm in ("explicit", "implicit_choice", "implicit_persona")}
                out["prefeval"] = [s for s in all_pe if s.sample_id in keep]
            else:
                out["prefeval"] = all_pe

        elif ds == "personalmem":
            sp_mode = "dev_fast" if suite == "public_fast" else ("holdout" if suite == "public_holdout" else "full")
            out["personalmem"] = load_personalmem_samples(paths["personalmem"], split=sp_mode)

        else:
            raise ValueError(f"Unsupported dataset: {ds}")
    return out


def summarize_benchmark_run(out_dir: Path, meta_header: Dict[str, Any]) -> Dict[str, Any]:
    rows = load_jsonl(out_dir / "results.jsonl")
    ingest_rows = load_jsonl(out_dir / "ingestion_summary.jsonl")

    # Deduplicate rows by (dataset, sample_id, question_id, track) keeping latest
    dedup_map: Dict[tuple, Dict[str, Any]] = {}
    for r in rows:
        dedup_map[(r["dataset"], r["sample_id"], r["question_id"], r["track"])] = r
    clean_rows = list(dedup_map.values())

    dedup_ing: Dict[tuple, Dict[str, Any]] = {}
    for ir in ingest_rows:
        dedup_ing[(ir["dataset"], ir["sample_id"], ir.get("system", "ass"))] = ir

    summary: Dict[str, Any] = {
        **meta_header,
        "updated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "total_qa_rows": len(clean_rows),
        "total_sample_ingests": len(dedup_ing),
        "ingestion_by_dataset": {},
        "qa_by_dataset_and_track": {},
    }

    ing_groups = defaultdict(list)
    for ir in dedup_ing.values():
        ing_groups[(ir["dataset"], ir.get("system", "ass"))].append(ir)

    for (ds, sys_name), items in sorted(ing_groups.items()):
        ds_bucket = summary["ingestion_by_dataset"].setdefault(ds, {})
        turns_tot = sum(int(x.get("turns_count", 0)) for x in items)
        m = [x["metrics"] for x in items]
        wall_tot = sum(float(v.get("wall_seconds", 0.0)) for v in m)
        if sys_name == "ass":
            priv_tot = sum(int(v.get("db_stats", {}).get("private_memories", 0)) for v in m)
            pub_tot = sum(int(v.get("db_stats", {}).get("public_memories", 0)) for v in m)
            canceled = sum(int(v.get("db_stats", {}).get("jobs", {}).get("canceled", 0)) for v in m)
            ev_dated = sum(int(v.get("forensics", {}).get("event_dated_memories", 0)) for v in m)
            trig_w = sum(
                float(v.get("forensics", {}).get("avg_triggers_per_memory", 0.0))
                * int(v.get("forensics", {}).get("total_private_memories", 0))
                for v in m
            )
            ds_bucket["ass"] = {
                "samples": len(items),
                "total_turns": turns_tot,
                "wall_seconds": round(wall_tot, 2),
                "avg_ms_per_turn": round(wall_tot * 1000.0 / max(turns_tot, 1), 2),
                "private_memories_stored": priv_tot,
                "public_memories_stored": pub_tot,
                "event_dated_memories": ev_dated,
                "avg_triggers_per_memory": round(trig_w / max(priv_tot, 1), 2),
                "canceled_jobs": canceled,
            }
        else:
            stored = sum(int(v.get("stored_memories_total", 0)) for v in m)
            errs = sum(int(v.get("add_exceptions", 0)) for v in m)
            ds_bucket["mem0"] = {
                "samples": len(items),
                "total_turns": turns_tot,
                "wall_seconds": round(wall_tot, 2),
                "avg_ms_per_turn": round(wall_tot * 1000.0 / max(turns_tot, 1), 2),
                "memories_stored": stored,
                "add_exceptions": errs,
            }

    qa_groups = defaultdict(list)
    for r in clean_rows:
        qa_groups[(r["dataset"], r["track"])].append(r)

    for (ds, track), items in sorted(qa_groups.items()):
        key = f"{ds}:{track}"
        n = len(items)
        rec_lats = [float(x.get("recall_ms", 0.0)) for x in items]
        rdr_lats = [float(x.get("reader_ms", 0.0)) for x in items]
        ev_rec = sum(float(x.get("evidence_token_recall", 0.0)) for x in items) / n
        ev_hit50 = sum(float(x.get("evidence_hit_50", 0.0)) for x in items) / n

        entry: Dict[str, Any] = {
            "n": n,
            "recall_p50_ms": percentile(rec_lats, 0.50),
            "recall_p95_ms": percentile(rec_lats, 0.95),
            "recall_mean_ms": round(sum(rec_lats) / n, 2),
            "reader_mean_ms": round(sum(rdr_lats) / n, 2),
            "evidence_token_recall": round(ev_rec, 4),
            "evidence_hit_50": round(ev_hit50, 4),
        }

        if ds == "locomo":
            entry["primary_metric"] = "locomo_f1_all"
            entry["locomo_f1_all"] = round(sum(float(x["locomo_f1"]) for x in items) / n, 4)
            ans_items = [x for x in items if int(x["category"]) != 5]
            if ans_items:
                entry["locomo_f1_answerable_1_to_4"] = round(
                    sum(float(x["locomo_f1"]) for x in ans_items) / len(ans_items), 4
                )
            entry["token_f1"] = round(sum(float(x["token_f1"]) for x in items) / n, 4)
            by_cat = defaultdict(list)
            for x in items:
                by_cat[str(x["category"])].append(float(x["locomo_f1"]))
            entry["by_category"] = {
                c: {"n": len(v), "locomo_f1": round(sum(v) / len(v), 4)} for c, v in sorted(by_cat.items())
            }

        elif ds == "longmemeval":
            entry["primary_metric"] = "lme_accuracy"
            entry["lme_accuracy"] = round(sum(float(x["lme_accuracy"]) for x in items) / n, 4)
            entry["token_f1"] = round(sum(float(x["token_f1"]) for x in items) / n, 4)
            by_cat = defaultdict(list)
            for x in items:
                by_cat[str(x["category"])].append(x)
            entry["by_category"] = {
                c: {
                    "n": len(v),
                    "lme_accuracy": round(sum(float(i["lme_accuracy"]) for i in v) / len(v), 4),
                    "evidence_token_recall": round(sum(float(i["evidence_token_recall"]) for i in v) / len(v), 4),
                }
                for c, v in sorted(by_cat.items())
            }

        elif ds == "prefeval":
            entry["primary_metric"] = "mcq_accuracy"
            mcq_items = [x for x in items if x.get("mcq_accuracy") is not None]
            entry["mcq_accuracy"] = (
                round(sum(float(x["mcq_accuracy"]) for x in mcq_items) / len(mcq_items), 4) if mcq_items else None
            )
            entry["pref_adherence_no_violation"] = round(
                sum(float(x["pref_adherence_no_violation"]) for x in items) / n, 4
            )
            entry["pref_adherence_strict"] = round(
                sum(float(x["pref_adherence_strict"]) for x in items) / n, 4
            )
            entry["pref_violated_rate"] = round(sum(float(x["pref_violated"]) for x in items) / n, 4)
            by_form = defaultdict(list)
            for x in items:
                fm = str(x["category"]).split(":", 1)[0]
                by_form[fm].append(x)
            entry["by_form"] = {
                fm: {
                    "n": len(v),
                    "mcq_accuracy": round(sum(float(i["mcq_accuracy"]) for i in v) / len(v), 4),
                    "pref_adherence_no_violation": round(
                        sum(float(i["pref_adherence_no_violation"]) for i in v) / len(v), 4
                    ),
                }
                for fm, v in sorted(by_form.items())
            }

        elif ds == "personalmem":
            entry["primary_metric"] = "mcq_accuracy"
            entry["mcq_accuracy"] = round(sum(float(x["mcq_accuracy"]) for x in items) / n, 4)
            forget_items = [x for x in items if x.get("forget_clean_rate") is not None]
            if forget_items:
                entry["forget_clean_rate"] = round(
                    sum(float(x["forget_clean_rate"]) for x in forget_items) / len(forget_items), 4
                )
            by_pt = defaultdict(list)
            by_lc = defaultdict(list)
            by_tp = defaultdict(list)
            for x in items:
                by_pt[str(x.get("pref_type") or x["category"])].append(x)
                by_lc[str(x.get("lifecycle_bucket") or "other")].append(x)
                by_tp[str(x.get("topic_preference") or "General")].append(x)
            entry["by_pref_type"] = {
                k: {
                    "n": len(v),
                    "mcq_accuracy": round(sum(float(i["mcq_accuracy"]) for i in v) / len(v), 4),
                    "evidence_token_recall": round(sum(float(i["evidence_token_recall"]) for i in v) / len(v), 4),
                }
                for k, v in sorted(by_pt.items())
            }
            entry["by_lifecycle"] = {
                k: {
                    "n": len(v),
                    "mcq_accuracy": round(sum(float(i["mcq_accuracy"]) for i in v) / len(v), 4),
                    "evidence_token_recall": round(sum(float(i["evidence_token_recall"]) for i in v) / len(v), 4),
                }
                for k, v in sorted(by_lc.items())
            }
            entry["by_topic_top12"] = {
                k: {
                    "n": len(v),
                    "mcq_accuracy": round(sum(float(i["mcq_accuracy"]) for i in v) / len(v), 4),
                }
                for k, v in sorted(by_tp.items(), key=lambda kv: (-len(kv[1]), kv[0]))[:12]
            }

        summary["qa_by_dataset_and_track"][key] = entry

    atomic_write_json(out_dir / "summary.json", summary)
    atomic_write_text(out_dir / "REPORT.md", render_markdown_report(summary))
    return summary


def render_markdown_report(summary: Dict[str, Any]) -> str:
    lines = [
        f"# `agent-session-service` Unified Benchmark Report (`{summary.get('run_tag', '')}`)",
        "",
        f"- **Updated At**: `{summary.get('updated_at')}`",
        f"- **Suite / Profile / Model**: `{summary.get('suite')}` / `{summary.get('profile')}` / `{summary.get('model')}`",
        f"- **Prompt Language**: `{summary.get('prompt_language')}`",
        f"- **Total Scored QA Rows**: `{summary.get('total_qa_rows')}`",
        "",
        "## 1. Headline Accuracy & Retrieval Latency Leaderboard",
        "",
        "| Dataset | Track | Questions (`n`) | Primary Metric | Primary Score | Evidence Token Recall | Recall P50 (ms) | Recall P95 (ms) |",
        "| :--- | :--- | ---: | :--- | ---: | ---: | ---: | ---: |",
    ]
    for key, e in sorted(summary.get("qa_by_dataset_and_track", {}).items()):
        ds, trk = key.split(":", 1)
        pm = e.get("primary_metric", "")
        ps = e.get(pm, 0.0)
        ps_str = f"{ps * 100:.2f}%" if isinstance(ps, (int, float)) else "N/A"
        ev_str = f"{e.get('evidence_token_recall', 0.0) * 100:.2f}%"
        lines.append(
            f"| `{ds}` | **`{trk}`** | {e['n']} | `{pm}` | **{ps_str}** | {ev_str} | {e['recall_p50_ms']} | {e['recall_p95_ms']} |"
        )

    lines.extend(["", "## 2. Ingestion & Memory Maintenance Telemetry", ""])
    lines.append("| Dataset | System | Samples | Turns | Wall (s) | Avg Turn (ms) | Memories Stored | Event-Dated | Avg Triggers | Canceled / Errors |")
    lines.append("| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for ds, sys_map in sorted(summary.get("ingestion_by_dataset", {}).items()):
        if "ass" in sys_map:
            a = sys_map["ass"]
            lines.append(
                f"| `{ds}` | `ass` | {a['samples']} | {a['total_turns']} | {a['wall_seconds']} | {a['avg_ms_per_turn']} | "
                f"{a['private_memories_stored']} priv / {a['public_memories_stored']} pub | {a['event_dated_memories']} | "
                f"{a['avg_triggers_per_memory']} | {a['canceled_jobs']} |"
            )
        if "mem0" in sys_map:
            m = sys_map["mem0"]
            lines.append(
                f"| `{ds}` | `mem0` | {m['samples']} | {m['total_turns']} | {m['wall_seconds']} | {m['avg_ms_per_turn']} | "
                f"{m['memories_stored']} | - | - | {m['add_exceptions']} |"
            )
    return "\n".join(lines) + "\n"


def evaluate_one_sample(
    sample: BenchmarkSample,
    tracks: List[str],
    profile: str,
    paths: Dict[str, Path],
    out_dir: Path,
    gateway: Any,
    existing_qa_keys: set,
):
    sample_key = f"{sample.dataset}_{sample.sample_id}"
    sample_dir = out_dir / "work" / sample_key
    sample_dir.mkdir(parents=True, exist_ok=True)

    need_ass = any(t in ("ass_memory", "ass_fused") for t in tracks)
    need_mem0 = "mem0" in tracks

    with _IO_LOCK:
        existing_qa_keys_snap = set(existing_qa_keys)
    # Skip immediately if every (question, track) for this sample is already scored
    missing_pairs = [
        (q, trk)
        for q in sample.questions
        for trk in tracks
        if (sample.dataset, sample.sample_id, q.question_id, trk) not in existing_qa_keys_snap
    ]
    if not missing_pairs:
        return

    local_eval = BenchmarkEvaluator(gateway=gateway, service_root=SERVICE_ROOT, prefeval_dir=paths["prefeval"])
    ass = None
    mem0 = None
    try:
        if need_ass and any(trk in ("ass_memory", "ass_fused") for _, trk in missing_pairs):
            if profile == "edge_4096":
                ass = UnifiedAssEdgeAdapter(
                    service_root=SERVICE_ROOT,
                    binary_path=paths["binary"],
                    faketime_so=paths["faketime"],
                    gateway=gateway,
                    work_dir=sample_dir / "ass",
                    subject_id=sample_key,
                )
                ass_meta = ass.ingest_sample(sample)
            else:
                ass = AgentSessionSystemCloud(
                    service_root=SERVICE_ROOT,
                    binary_path=paths["binary"],
                    faketime_so=paths["faketime"],
                    gateway=gateway,
                    work_dir=sample_dir / "ass",
                    subject_id=sample_key,
                )
                ass_meta = ass.ingest_sample_batch(sample)
            append_jsonl_safe(
                out_dir / "ingestion_summary.jsonl",
                {
                    "dataset": sample.dataset,
                    "sample_id": sample.sample_id,
                    "system": "ass",
                    "turns_count": len(sample.turns),
                    "metrics": ass_meta,
                },
            )

        if need_mem0 and any(trk == "mem0" for _, trk in missing_pairs):
            if profile == "edge_4096":
                mem0 = Mem0System(
                    gateway=gateway,
                    work_dir=sample_dir / "mem0",
                    user_id=sample_key,
                    raw_out_of_box=False,
                )
                m0_meta = mem0.ingest_sample(sample)
            else:
                mem0 = Mem0SystemCloudOOB(
                    gateway=gateway,
                    work_dir=sample_dir / "mem0",
                    user_id=sample_key,
                )
                m0_meta = mem0.ingest_sample(sample)
            append_jsonl_safe(
                out_dir / "ingestion_summary.jsonl",
                {
                    "dataset": sample.dataset,
                    "sample_id": sample.sample_id,
                    "system": "mem0",
                    "turns_count": len(sample.turns),
                    "metrics": m0_meta,
                },
            )

        for q in sample.questions:
            q_tracks = [
                trk
                for trk in tracks
                if (sample.dataset, sample.sample_id, q.question_id, trk) not in existing_qa_keys_snap
            ]
            if not q_tracks:
                continue

            rec_by_trk: Dict[str, Dict[str, Any]] = {}
            if ass is not None and any(t in ("ass_memory", "ass_fused") for t in q_tracks):
                rec_by_trk.update(ass.recall_both_tracks(q))
            if mem0 is not None and "mem0" in q_tracks:
                rec_by_trk["mem0"] = mem0.recall(q, top_k=12)

            for trk in q_tracks:
                robj = rec_by_trk[trk]
                ev_str = robj["evidence"]
                if sample.dataset == "locomo":
                    scores = local_eval.evaluate_locomo(q, ev_str)
                elif sample.dataset == "longmemeval":
                    scores = local_eval.evaluate_longmemeval(q, ev_str)
                elif sample.dataset == "prefeval":
                    scores = local_eval.evaluate_prefeval(q, ev_str)
                elif sample.dataset == "personalmem":
                    scores = local_eval.evaluate_personalmem(q, ev_str)
                else:
                    raise ValueError(f"Unknown dataset: {sample.dataset}")

                row = {
                    "dataset": sample.dataset,
                    "sample_id": sample.sample_id,
                    "question_id": q.question_id,
                    "category": q.category,
                    "track": trk,
                    "question": q.question,
                    "gold_answer": q.gold_answer,
                    "recall_ms": robj["recall_ms"],
                    "evidence_chars": len(ev_str),
                    "evidence_preview": ev_str[:600],
                    "recall_meta": {k: v for k, v in robj.items() if k != "evidence"},
                    **scores,
                }
                append_jsonl_safe(out_dir / "results.jsonl", row)
                with _IO_LOCK:
                    existing_qa_keys.add((sample.dataset, sample.sample_id, q.question_id, trk))
    finally:
        if ass is not None:
            ass.close()
        if mem0 is not None:
            mem0.close()


def print_catalog(paths: Dict[str, Path]):
    catalog = {
        "engine": "evaluation/ass_bench.py",
        "profiles": ["edge_4096", "cloud_unconstrained"],
        "tracks": ["ass_memory", "ass_fused", "mem0"],
        "suites": {
            "module_gate": "395-case deterministic millisecond Rust prefilter & BM25F routing gate",
            "shared": "44-question 8-domain cross-platform shared_memory_suite_v1",
            "public_fast": "Fast stratified dev suite across LoCoMo + LongMemEval + PrefEval + PersonalMem",
            "public_full": "Full stratified public suite across LoCoMo (553) + LongMemEval (35) + PrefEval (72) + PersonalMem (271)",
            "public_holdout": "Zero-overlap blind anti-overfitting holdout suite across unseen topics & personas",
        },
        "paths_status": {k: {"path": str(v), "exists": v.exists()} for k, v in paths.items()},
    }
    print(json.dumps(catalog, ensure_ascii=False, indent=2))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--list-suites", action="store_true", help="Print unified benchmark catalog and dataset availability")
    ap.add_argument(
        "--suite",
        choices=["public_full", "public_fast", "public_holdout", "shared", "module_gate"],
        default="public_full",
    )
    ap.add_argument(
        "--benchmarks",
        nargs="+",
        choices=["prefeval", "personalmem", "locomo", "longmemeval"],
        default=["prefeval", "personalmem", "locomo", "longmemeval"],
    )
    ap.add_argument("--profile", choices=["edge_4096", "cloud_unconstrained"], default="edge_4096")
    ap.add_argument(
        "--tracks",
        nargs="+",
        choices=["ass_memory", "ass_fused", "mem0"],
        default=["ass_memory", "ass_fused"],
    )
    ap.add_argument("--run-tag", default="v82_edge_full")
    ap.add_argument("--prompt-language", choices=["auto", "zh", "en"], default="auto")
    ap.add_argument("--parallel-samples", type=int, default=2)
    ap.add_argument("--max-samples-per-dataset", type=int, default=0)
    ap.add_argument("--data-root", default=None)
    args = ap.parse_args()

    paths = resolve_bench_paths(args.data_root)
    if args.list_suites:
        print_catalog(paths)
        return

    if args.suite == "module_gate":
        gate_bin = SERVICE_ROOT / "target/release/examples/module_gate_eval"
        gate_json = EVAL_DIR / "modules/prefilter_and_routing_395.json"
        if not gate_bin.exists():
            raise FileNotFoundError(f"Build module_gate_eval first (`cargo build --release --example module_gate_eval`): {gate_bin}")
        with gate_json.open("rb") as fin:
            r = subprocess.run([str(gate_bin)], stdin=fin, check=True)
        sys.exit(r.returncode)

    if args.suite == "shared":
        mode = "constrained_4096" if args.profile == "edge_4096" else "unconstrained"
        cmd = [
            sys.executable,
            str(RUNNERS_DIR / "run_shared_benchmark.py"),
            "--mode",
            mode,
            "--tag",
            args.run_tag,
            "--prompt-language",
            args.prompt_language,
        ]
        if "mem0" not in args.tracks:
            cmd.append("--skip-mem0")
        sys.exit(subprocess.run(cmd).returncode)

    os.environ["ASS_PROMPT_LANGUAGE"] = args.prompt_language
    os.umask(0o077)
    out_dir = EVAL_DIR / "results" / args.run_tag
    out_dir.mkdir(parents=True, exist_ok=True)
    lock_handle = (out_dir / ".bench.lock").open("a+")
    fcntl.flock(lock_handle, fcntl.LOCK_EX | fcntl.LOCK_NB)

    by_ds = load_suite_samples(args.suite, args.benchmarks, args.profile, paths)
    if args.max_samples_per_dataset > 0:
        by_ds = {k: v[: args.max_samples_per_dataset] for k, v in by_ds.items()}

    total_samples = sum(len(v) for v in by_ds.values())
    total_qas = sum(len(s.questions) * len(args.tracks) for v in by_ds.values() for s in v)
    t0_run = time.monotonic()

    gateway = (
        Edge4BGateway(service_root=SERVICE_ROOT)
        if args.profile == "edge_4096"
        else CloudDeepSeekGateway(service_root=SERVICE_ROOT, max_concurrency=max(4, args.parallel_samples * 2))
    )
    gateway.start()
    model_name = gateway.ready_info.get("model", args.profile)

    meta_header = {
        "engine": "ass_bench_v1",
        "run_tag": args.run_tag,
        "suite": args.suite,
        "profile": args.profile,
        "model": model_name,
        "prompt_language": args.prompt_language,
        "tracks": args.tracks,
        "benchmarks": args.benchmarks,
    }

    existing_qa_keys = {
        (r["dataset"], r["sample_id"], r["question_id"], r["track"])
        for r in load_jsonl(out_dir / "results.jsonl")
    }
    completed_samples = 0

    def write_heartbeat(cur_ds: str, state: str):
        atomic_write_json(
            out_dir / "status.json",
            {
                **meta_header,
                "state": state,
                "current_dataset": cur_ds,
                "completed_samples": completed_samples,
                "total_samples": total_samples,
                "scored_qa_rows": len(existing_qa_keys),
                "target_qa_rows": total_qas,
                "elapsed_seconds": round(time.monotonic() - t0_run, 1),
                "updated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            },
        )

    write_heartbeat(args.benchmarks[0], "running")
    print(
        json.dumps(
            {
                "event": "ass_bench_start",
                **meta_header,
                "total_samples": total_samples,
                "target_qa_rows": total_qas,
                "already_scored_qa_rows": len(existing_qa_keys),
            },
            ensure_ascii=False,
        ),
        flush=True,
    )

    try:
        for ds in args.benchmarks:
            samples = by_ds.get(ds, [])
            write_heartbeat(ds, "running")
            print(
                json.dumps(
                    {
                        "event": "dataset_start",
                        "dataset": ds,
                        "samples": len(samples),
                        "turns": sum(len(s.turns) for s in samples),
                        "questions": sum(len(s.questions) for s in samples),
                    }
                ),
                flush=True,
            )
            workers = max(1, min(args.parallel_samples, len(samples)))
            with ThreadPoolExecutor(max_workers=workers) as pool:
                futs = {
                    pool.submit(
                        evaluate_one_sample,
                        s,
                        args.tracks,
                        args.profile,
                        paths,
                        out_dir,
                        gateway,
                        existing_qa_keys,
                    ): s
                    for s in samples
                }
                for fut in as_completed(futs):
                    s = futs[fut]
                    fut.result()
                    completed_samples += 1
                    summ = summarize_benchmark_run(out_dir, meta_header)
                    write_heartbeat(ds, "running")
                    print(
                        json.dumps(
                            {
                                "event": "sample_done",
                                "dataset": ds,
                                "sample_id": s.sample_id,
                                "completed_samples": completed_samples,
                                "total_samples": total_samples,
                                "scored_qa_rows": len(existing_qa_keys),
                                "elapsed_s": round(time.monotonic() - t0_run, 1),
                            }
                        ),
                        flush=True,
                    )
        final_summary = summarize_benchmark_run(out_dir, meta_header)
        write_heartbeat("all", "completed")
        print(json.dumps({"event": "ass_bench_completed", "summary": final_summary["qa_by_dataset_and_track"]}, ensure_ascii=False), flush=True)
    except Exception as exc:
        write_heartbeat("error", f"failed: {type(exc).__name__}: {exc}")
        raise
    finally:
        gateway.close()


if __name__ == "__main__":
    try:
        main()
    except Exception:
        traceback.print_exc()
        sys.exit(1)
