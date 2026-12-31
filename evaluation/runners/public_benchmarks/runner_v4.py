#!/usr/bin/env python3
"""v4 Public Benchmark Runner (LoCoMo, LongMemEval, PrefEval) — ass_memory & ass_fused.

Apples-to-apples comparison against frozen v3 (`runs/*_v1`) and Mem0 (`runs/*_v1`):
  - Exact same sample IDs verified against `runs/*_v1/ingestion_summary.jsonl`
  - Exact same 4096-safe chunking, Edge4BGateway, evaluators, MAX_EVIDENCE_CHARS=4800
  - Same config: summary_enabled=false, dream_enabled=false, degraded POST /v1/recall/fused
  - Uses v4 atomic batch POST /v1/messages (`messages: [user, assistant]`) per turn
  - Runs ass_memory + ass_fused only (mem0 results are frozen in `runs/*_v1`)
"""
from __future__ import annotations

import argparse
from collections import defaultdict
from datetime import datetime, timezone
import fcntl
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
import time
import traceback
from typing import Any, Dict, List

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

from chunking_and_datasets import (
    BenchmarkSample,
    load_locomo_samples,
    load_longmemeval_samples,
    load_prefeval_samples,
)
from evaluators import BenchmarkEvaluator
from gateway import Edge4BGateway, TelemetryStore
from systems import AgentSessionSystem


SERVICE_ROOT = Path(__file__).resolve().parents[3]
BENCH_ROOT = Path("/data/Lynne.Zhou/public_benchmarks")
BINARY_PATH = SERVICE_ROOT / "target/release/ug-agent-sessiond"
FAKETIME_SO = SERVICE_ROOT / "data/benchmarks/libfaketime/src/libfaketimeMT.so.1"
PREFEVAL_DIR = BENCH_ROOT / "datasets/PrefEval"


def atomic_write_json(path: Path, data: Any):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + f".{os.getpid()}.tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.replace(path)


def append_jsonl(path: Path, row: Dict[str, Any]):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as f:
        f.write(json.dumps(row, ensure_ascii=False) + "\n")
        f.flush()


def load_jsonl(path: Path) -> List[Dict[str, Any]]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def percentile(vals: List[float], p: float) -> float:
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = min(len(s) - 1, max(0, int(len(s) * p)))
    return round(s[idx], 2)


ISO_DATE_RE = re.compile(r"\b20\d{2}-\d{2}(?:-\d{2})?\b")


class AgentSessionSystemV4(AgentSessionSystem):
    def v4_memory_forensics(self) -> Dict[str, Any]:
        if not self.db_path.exists():
            return {}
        with sqlite3.connect(f"file:{self.db_path}?mode=ro", uri=True) as db:
            rows = db.execute(
                "SELECT text, recall_triggers_json, validity_date, evidence FROM private_memories"
            ).fetchall()
        total = len(rows)
        non_empty_vd = sum(1 for _, _, vd, _ in rows if (vd or "").strip())
        iso_dated = sum(1 for txt, _, _, _ in rows if ISO_DATE_RE.search(txt or ""))
        trig_counts = []
        ev_lens = []
        for _, tr_j, _, ev in rows:
            try:
                trig_counts.append(len(json.loads(tr_j or "[]")))
            except Exception:
                trig_counts.append(0)
            ev_lens.append(len((ev or "").strip()))
        return {
            "total_private_memories": total,
            "non_empty_validity_date": non_empty_vd,
            "iso_dated_memories": iso_dated,
            "avg_triggers_per_memory": round(sum(trig_counts) / max(total, 1), 2),
            "avg_evidence_chars": round(sum(ev_lens) / max(total, 1), 1),
        }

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
            req = {
                "thread_id": "timeline-main",
                "manage_memory": True,
                "messages": msgs,
            }
            st, res, dt = self.client.call("/v1/messages", req, self.headers)
            if st != 200:
                raise RuntimeError(f"POST /v1/messages (batch) failed ({st}): {res}")
            write_latencies.append(dt)
            self.drain_jobs()

        final_db = self.drain_jobs()
        forensics = self.v4_memory_forensics()
        wall_s = round(time.monotonic() - t_start, 3)
        after_tel = self.gateway.telemetry.snapshot()
        llm_delta = TelemetryStore.diff(before_tel, after_tel, "ass_ingest")

        if final_db.get("dream_jobs", 0) != 0 or final_db.get("summary_jobs", 0) != 0:
            raise RuntimeError(f"Expected 0 dream/summary jobs, got {final_db}")
        if forensics.get("non_empty_validity_date", 0) != 0:
            raise RuntimeError(f"v4 invariant violated: non-empty validity_date found: {forensics}")

        with sqlite3.connect(self.db_path) as src, sqlite3.connect(self.snapshot_db) as dst:
            src.backup(dst)

        meta = {
            "turns_ingested": len(sample.turns),
            "wall_seconds": wall_s,
            "avg_turn_wall_ms": round(wall_s * 1000.0 / max(len(sample.turns), 1), 2),
            "avg_http_write_ms": round(sum(write_latencies) / max(len(write_latencies), 1), 2),
            "db_stats": final_db,
            "v4_forensics": forensics,
            "llm_telemetry": llm_delta,
            "prefilter_bypass_rate": round(
                max(0, len(sample.turns) - int(llm_delta["calls"])) / max(len(sample.turns), 1), 4
            ),
        }
        (self.work_dir / "ass_ingest_meta.json").write_text(
            json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8"
        )
        return meta


def summarize_v4_results(out_dir: Path) -> Dict[str, Any]:
    rows = load_jsonl(out_dir / "results.jsonl")
    ingest_rows = load_jsonl(out_dir / "ingestion_summary.jsonl")

    summary: Dict[str, Any] = {
        "updated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "version": "v4",
        "total_qa_rows": len(rows),
        "total_samples_ingested": len(ingest_rows),
        "ingestion_by_dataset": {},
        "qa_by_dataset_and_track": {},
    }

    ing_groups = defaultdict(list)
    for ir in ingest_rows:
        ing_groups[ir["dataset"]].append(ir)
    for ds, items in ing_groups.items():
        n = len(items)
        ass_wall = sum(x["ass"]["wall_seconds"] for x in items)
        turns_tot = sum(x["turns_count"] for x in items)
        ass_calls = sum(int(x["ass"]["llm_telemetry"]["calls"]) for x in items)
        ass_toks = sum(int(x["ass"]["llm_telemetry"]["total_tokens"]) for x in items)
        ass_max_toks = max((int(x["ass"]["llm_telemetry"].get("max_total_tokens", 0)) for x in items), default=0)
        ass_priv = sum(int(x["ass"]["db_stats"].get("private_memories", 0)) for x in items)
        ass_pub = sum(int(x["ass"]["db_stats"].get("public_memories", 0)) for x in items)
        ass_canceled = sum(int(x["ass"]["db_stats"].get("jobs", {}).get("canceled", 0)) for x in items)
        ass_invalid = sum(int(x["ass"]["db_stats"].get("errors", {}).get("invalid_model_output", 0)) for x in items)
        iso_dated = sum(int(x["ass"].get("v4_forensics", {}).get("iso_dated_memories", 0)) for x in items)
        non_empty_vd = sum(int(x["ass"].get("v4_forensics", {}).get("non_empty_validity_date", 0)) for x in items)
        trig_weighted = sum(
            float(x["ass"].get("v4_forensics", {}).get("avg_triggers_per_memory", 0.0))
            * int(x["ass"].get("v4_forensics", {}).get("total_private_memories", 0))
            for x in items
        )
        summary["ingestion_by_dataset"][ds] = {
            "samples": n,
            "total_turns": turns_tot,
            "ass": {
                "wall_seconds": round(ass_wall, 2),
                "avg_ms_per_turn": round(ass_wall * 1000.0 / max(turns_tot, 1), 2),
                "llm_calls": ass_calls,
                "prefilter_skip_rate": round(max(0, turns_tot - ass_calls) / max(turns_tot, 1), 4),
                "total_tokens": ass_toks,
                "max_total_tokens": ass_max_toks,
                "public_memories_stored": ass_pub,
                "private_memories_stored": ass_priv,
                "canceled_jobs": ass_canceled,
                "invalid_model_output_jobs": ass_invalid,
                "iso_dated_memories": iso_dated,
                "non_empty_validity_date": non_empty_vd,
                "avg_triggers_per_memory": round(trig_weighted / max(ass_priv, 1), 2),
                "llm_error_calls": sum(int(x["ass"]["llm_telemetry"]["error_calls"]) for x in items),
                "budget_trimmed_calls": sum(int(x["ass"]["llm_telemetry"].get("budget_trimmed_calls", 0)) for x in items),
            },
        }

    qa_groups = defaultdict(list)
    for r in rows:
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
            "by_category": {},
        }

        if ds == "locomo":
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
            entry["lme_accuracy"] = round(sum(float(x["lme_accuracy"]) for x in items) / n, 4)
            entry["token_f1"] = round(sum(float(x["token_f1"]) for x in items) / n, 4)
            entry["token_recall"] = round(sum(float(x["token_recall"]) for x in items) / n, 4)
            by_cat = defaultdict(list)
            for x in items:
                by_cat[str(x["category"])].append(x)
            entry["by_category"] = {
                c: {
                    "n": len(v),
                    "lme_accuracy": round(sum(float(i["lme_accuracy"]) for i in v) / len(v), 4),
                    "token_f1": round(sum(float(i["token_f1"]) for i in v) / len(v), 4),
                    "evidence_token_recall": round(sum(float(i["evidence_token_recall"]) for i in v) / len(v), 4),
                }
                for c, v in sorted(by_cat.items())
            }
        elif ds == "prefeval":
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
            entry["pref_acknowledged_rate"] = round(sum(float(x["pref_acknowledged"]) for x in items) / n, 4)
            entry["pref_helpful_rate"] = round(sum(float(x["pref_helpful"]) for x in items) / n, 4)

            by_form = defaultdict(list)
            by_topic = defaultdict(list)
            for x in items:
                cat_str = str(x["category"])
                form, topic = cat_str.split(":", 1) if ":" in cat_str else (cat_str, "all")
                by_form[form].append(x)
                by_topic[topic].append(x)

            entry["by_form"] = {
                fm: {
                    "n": len(v),
                    "mcq_accuracy": round(
                        sum(float(i["mcq_accuracy"]) for i in v if i.get("mcq_accuracy") is not None)
                        / max(sum(1 for i in v if i.get("mcq_accuracy") is not None), 1),
                        4,
                    ),
                    "pref_adherence_no_violation": round(
                        sum(float(i["pref_adherence_no_violation"]) for i in v) / len(v), 4
                    ),
                    "pref_adherence_strict": round(
                        sum(float(i["pref_adherence_strict"]) for i in v) / len(v), 4
                    ),
                    "pref_violated_rate": round(sum(float(i["pref_violated"]) for i in v) / len(v), 4),
                    "evidence_token_recall": round(sum(float(i["evidence_token_recall"]) for i in v) / len(v), 4),
                }
                for fm, v in sorted(by_form.items())
            }
            entry["by_topic"] = {
                tp: {
                    "n": len(v),
                    "mcq_accuracy": round(
                        sum(float(i["mcq_accuracy"]) for i in v if i.get("mcq_accuracy") is not None)
                        / max(sum(1 for i in v if i.get("mcq_accuracy") is not None), 1),
                        4,
                    ),
                    "pref_adherence_no_violation": round(
                        sum(float(i["pref_adherence_no_violation"]) for i in v) / len(v), 4
                    ),
                    "evidence_token_recall": round(sum(float(i["evidence_token_recall"]) for i in v) / len(v), 4),
                }
                for tp, v in sorted(by_topic.items())
            }

        summary["qa_by_dataset_and_track"][key] = entry

    atomic_write_json(out_dir / "summary.json", summary)
    return summary


def run_single_sample_v4(
    sample: BenchmarkSample,
    out_dir: Path,
    gateway: Edge4BGateway,
    evaluator: BenchmarkEvaluator,
):
    sample_key = f"{sample.dataset}_{sample.sample_id}"
    sample_dir = out_dir / "samples" / sample_key
    sample_dir.mkdir(parents=True, exist_ok=True)
    done_flag = sample_dir / "COMPLETE.json"
    if done_flag.exists():
        return

    existing_rows = {
        (r["dataset"], r["sample_id"], r["question_id"], r["track"])
        for r in load_jsonl(out_dir / "results.jsonl")
    }
    existing_ing = {
        (r["dataset"], r["sample_id"])
        for r in load_jsonl(out_dir / "ingestion_summary.jsonl")
    }

    ass = AgentSessionSystemV4(
        service_root=SERVICE_ROOT,
        binary_path=BINARY_PATH,
        faketime_so=FAKETIME_SO,
        gateway=gateway,
        work_dir=sample_dir / "ass",
        subject_id=sample_key,
    )
    try:
        t0 = time.monotonic()
        ass_meta = ass.ingest_sample(sample)
        if (sample.dataset, sample.sample_id) not in existing_ing:
            append_jsonl(
                out_dir / "ingestion_summary.jsonl",
                {
                    "dataset": sample.dataset,
                    "sample_id": sample.sample_id,
                    "turns_count": len(sample.turns),
                    "metadata": sample.metadata,
                    "ass": ass_meta,
                },
            )

        print(
            json.dumps(
                {
                    "event": "ingested_v4",
                    "dataset": sample.dataset,
                    "sample_id": sample.sample_id,
                    "turns": len(sample.turns),
                    "ass_s": ass_meta["wall_seconds"],
                    "ass_calls": ass_meta["llm_telemetry"]["calls"],
                    "ass_priv_mem": ass_meta["db_stats"].get("private_memories", 0),
                    "ass_pub_mem": ass_meta["db_stats"].get("public_memories", 0),
                    "canceled": ass_meta["db_stats"].get("jobs", {}).get("canceled", 0),
                    "avg_trig": ass_meta.get("v4_forensics", {}).get("avg_triggers_per_memory", 0),
                    "iso_dated": ass_meta.get("v4_forensics", {}).get("iso_dated_memories", 0),
                }
            ),
            flush=True,
        )

        for qi, q in enumerate(sample.questions):
            need_tracks = [
                tr
                for tr in ("ass_memory", "ass_fused")
                if (sample.dataset, sample.sample_id, q.question_id, tr) not in existing_rows
            ]
            if not need_tracks:
                continue

            ass_recalls = ass.recall_both_tracks(q)
            for tr_name in need_tracks:
                rec_obj = ass_recalls[tr_name]
                ev_str = rec_obj["evidence"]
                if sample.dataset == "locomo":
                    scores = evaluator.evaluate_locomo(q, ev_str)
                elif sample.dataset == "longmemeval":
                    scores = evaluator.evaluate_longmemeval(q, ev_str)
                else:
                    scores = evaluator.evaluate_prefeval(q, ev_str)

                row = {
                    "dataset": sample.dataset,
                    "sample_id": sample.sample_id,
                    "question_id": q.question_id,
                    "category": q.category,
                    "track": tr_name,
                    "question": q.question,
                    "gold_answer": q.gold_answer,
                    "recall_ms": rec_obj["recall_ms"],
                    "evidence_chars": len(ev_str),
                    "evidence_preview": ev_str[:600],
                    "recall_meta": {k: v for k, v in rec_obj.items() if k != "evidence"},
                    **scores,
                }
                append_jsonl(out_dir / "results.jsonl", row)

            if (qi + 1) % 25 == 0 or (qi + 1) == len(sample.questions):
                print(
                    json.dumps(
                        {
                            "event": "qa_progress",
                            "dataset": sample.dataset,
                            "sample_id": sample.sample_id,
                            "done": qi + 1,
                            "total": len(sample.questions),
                        }
                    ),
                    flush=True,
                )

        atomic_write_json(
            done_flag,
            {
                "completed_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                "elapsed_s": round(time.monotonic() - t0, 2),
            },
        )
        summarize_v4_results(out_dir)
    finally:
        ass.close()


def verify_sample_ids_match_v1(dataset: str, samples: List[BenchmarkSample]):
    v1_ing_path = BENCH_ROOT / "runs" / f"{dataset}_v1" / "ingestion_summary.jsonl"
    if not v1_ing_path.exists():
        raise RuntimeError(f"Missing v1 baseline manifest: {v1_ing_path}")
    v1_ids = [r["sample_id"] for r in load_jsonl(v1_ing_path)]
    cur_ids = [s.sample_id for s in samples]
    if cur_ids != v1_ids:
        raise RuntimeError(
            f"Sample ID mismatch vs {dataset}_v1!\n  v1 ({len(v1_ids)}): {v1_ids[:5]}..{v1_ids[-2:]}\n  v4 ({len(cur_ids)}): {cur_ids[:5]}..{cur_ids[-2:]}"
        )


def run_dataset(dataset: str, gateway: Edge4BGateway, evaluator: BenchmarkEvaluator):
    out_dir = BENCH_ROOT / "runs" / f"{dataset}_v4"
    out_dir.mkdir(parents=True, exist_ok=True)
    if dataset == "locomo":
        samples = load_locomo_samples(
            SERVICE_ROOT / "data/benchmarks/locomo/data/locomo10.json",
            selected_conv_ids=["conv-26", "conv-44", "conv-49"],
        )
    elif dataset == "longmemeval":
        samples = load_longmemeval_samples(
            SERVICE_ROOT / "data/benchmarks/longmemeval/longmemeval_s_cleaned.json",
            per_bucket=5,
            haystack_sessions_cap=6,
        )
    elif dataset == "prefeval":
        samples = load_prefeval_samples(
            PREFEVAL_DIR,
            per_topic_per_form=3,
            inter_turn_conversations=5,
        )
    else:
        raise ValueError(f"Unknown dataset: {dataset}")

    verify_sample_ids_match_v1(dataset, samples)
    print(
        json.dumps(
            {
                "event": "dataset_start_v4",
                "dataset": dataset,
                "out_dir": str(out_dir),
                "samples": len(samples),
                "turns": sum(len(s.turns) for s in samples),
                "questions": sum(len(s.questions) for s in samples),
            }
        ),
        flush=True,
    )
    for idx, sample in enumerate(samples, 1):
        print(
            json.dumps(
                {
                    "event": "sample_start",
                    "dataset": dataset,
                    "idx": idx,
                    "total": len(samples),
                    "sample_id": sample.sample_id,
                    "turns": len(sample.turns),
                    "questions": len(sample.questions),
                }
            ),
            flush=True,
        )
        run_single_sample_v4(sample, out_dir, gateway, evaluator)
    summ = summarize_v4_results(out_dir)
    print(
        json.dumps({"event": "dataset_done_v4", "dataset": dataset, "summary": summ["qa_by_dataset_and_track"]}),
        flush=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--benchmarks",
        nargs="+",
        choices=["locomo", "longmemeval", "prefeval"],
        default=["locomo", "longmemeval", "prefeval"],
    )
    args = parser.parse_args()
    os.umask(0o077)
    lock_file = (BENCH_ROOT / "benchmark_runner.lock").open("a+")
    fcntl.flock(lock_file, fcntl.LOCK_EX | fcntl.LOCK_NB)

    gateway = Edge4BGateway(service_root=SERVICE_ROOT)
    gateway.start()
    print(
        json.dumps(
            {
                "event": "gateway_ready_v4",
                "model": gateway.ready_info.get("model"),
                "tcp_port": gateway.tcp_port,
            }
        ),
        flush=True,
    )
    evaluator = BenchmarkEvaluator(gateway=gateway, service_root=SERVICE_ROOT, prefeval_dir=PREFEVAL_DIR)
    try:
        for ds in args.benchmarks:
            run_dataset(ds, gateway, evaluator)
    finally:
        gateway.close()


if __name__ == "__main__":
    try:
        main()
    except Exception:
        traceback.print_exc()
        sys.exit(1)
