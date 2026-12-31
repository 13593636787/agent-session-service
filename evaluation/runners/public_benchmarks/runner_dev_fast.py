#!/usr/bin/env python3
"""Fast Stratified Public Benchmark Runner (dev_fast_v1 & held-out spot checks) for v5 iteration.

Reads `/data/Lynne.Zhou/public_benchmarks/manifests/dev_fast_v1.json` and evaluates `ass_memory` + `ass_fused`
apples-to-apples against frozen `v3` (`runs/*_v1`), `v4` (`runs/locomo_v4`), and `mem0` (`runs/*_v1`).
"""
from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone
import fcntl
import json
import os
from pathlib import Path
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
import runner_v4
from runner_v4 import (
    AgentSessionSystemV4,
    BENCH_ROOT,
    PREFEVAL_DIR,
    SERVICE_ROOT,
    ISO_DATE_RE,
    run_single_sample_v4,
    summarize_v4_results,
)


MANIFEST_PATH = SERVICE_ROOT / "evaluation/e2e_fast/public_dev_fast_manifest.json"


class AgentSessionSystemV5(AgentSessionSystemV4):
    @staticmethod
    def _format_private_memories(priv_obj: Dict[str, Any]) -> List[str]:
        from runner_cloud_unconstrained import AgentSessionSystemCloud
        return AgentSessionSystemCloud._format_private_memories(priv_obj)

    def v4_memory_forensics(self) -> Dict[str, Any]:
        base = super().v4_memory_forensics()
        if not self.db_path.exists():
            return base
        with sqlite3.connect(f"file:{self.db_path}?mode=ro", uri=True) as db:
            rows = db.execute("SELECT event_start_ymd FROM private_memories").fetchall()
        base["event_dated_memories"] = sum(1 for (es,) in rows if (es or "").strip())
        return base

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
            raise RuntimeError(f"v5 invariant violated: non-empty validity_date found: {forensics}")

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


# Monkey-patch runner_v4.AgentSessionSystemV4 so run_single_sample_v4 uses AgentSessionSystemV5 transparently
runner_v4.AgentSessionSystemV4 = AgentSessionSystemV5


def load_dev_fast_samples(manifest: Dict[str, Any], benchmarks: List[str], mode: str = "dev_fast") -> Dict[str, List[BenchmarkSample]]:
    out: Dict[str, List[BenchmarkSample]] = {}
    if "locomo" in benchmarks:
        loc_cfg = manifest["locomo"]
        if mode == "dev_fast":
            full = load_locomo_samples(
                SERVICE_ROOT / "data/benchmarks/locomo/data/locomo10.json",
                selected_conv_ids=[loc_cfg["sample_id"]],
            )[0]
            max_s = int(loc_cfg["max_session"])
            allowed_sess = {f"session_{i}" for i in range(1, max_s + 1)}
            qid_set = set(loc_cfg["question_ids"])
            sliced = BenchmarkSample(
                dataset="locomo",
                sample_id=f"{full.sample_id}",
                turns=[t for t in full.turns if t.session_id in allowed_sess],
                questions=[q for q in full.questions if q.question_id in qid_set],
                metadata={**full.metadata, "slice": f"S1..S{max_s}"},
            )
            out["locomo"] = [sliced]
        elif mode == "speaker_smoke":
            full49 = load_locomo_samples(
                SERVICE_ROOT / "data/benchmarks/locomo/data/locomo10.json",
                selected_conv_ids=["conv-49"],
            )[0]
            allowed = {"session_1", "session_2", "session_3"}
            sliced = BenchmarkSample(
                dataset="locomo",
                sample_id="conv-49-s1-s3",
                turns=[t for t in full49.turns if t.session_id in allowed],
                questions=[],
                metadata={**full49.metadata, "slice": "S1..S3"},
            )
            out["locomo"] = [sliced]
        else:
            out["locomo"] = load_locomo_samples(
                SERVICE_ROOT / "data/benchmarks/locomo/data/locomo10.json",
                selected_conv_ids=["conv-49"],
            )
    if "longmemeval" in benchmarks:
        lme_cfg = manifest["longmemeval"]
        all_lme = load_longmemeval_samples(
            SERVICE_ROOT / "data/benchmarks/longmemeval/longmemeval_s_cleaned.json",
            per_bucket=5,
            haystack_sessions_cap=int(lme_cfg["haystack_sessions_cap"]),
        )
        if mode == "dev_fast":
            keep = set(lme_cfg["sample_ids"])
            out["longmemeval"] = [s for s in all_lme if s.sample_id in keep]
        else:
            keep_dev = set(lme_cfg["sample_ids"])
            seen_cats = set()
            picked = []
            for s in all_lme:
                if s.sample_id in keep_dev:
                    continue
                cat = s.questions[0].category if s.questions else ""
                if cat not in seen_cats:
                    seen_cats.add(cat)
                    picked.append(s)
            out["longmemeval"] = picked
    if "prefeval" in benchmarks:
        pe_cfg = manifest["prefeval"]
        all_pe = load_prefeval_samples(
            PREFEVAL_DIR,
            per_topic_per_form=3,
            inter_turn_conversations=int(pe_cfg["inter_turn_conversations"]),
        )
        if mode == "dev_fast":
            keep = set(pe_cfg["sample_ids"])
            out["prefeval"] = [s for s in all_pe if s.sample_id in keep]
        else:
            unseen_topics = pe_cfg["held_out_unseen_topics"]
            keep = {f"pref-{fm}-{tp}-00" for tp in unseen_topics for fm in ("explicit", "implicit_choice", "implicit_persona")}
            out["prefeval"] = [s for s in all_pe if s.sample_id in keep]
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-tag", required=True, help="Output suffix e.g. v5_iter1")
    parser.add_argument("--mode", choices=["dev_fast", "held_out_spot", "speaker_smoke"], default="dev_fast")
    parser.add_argument(
        "--benchmarks",
        nargs="+",
        choices=["locomo", "longmemeval", "prefeval"],
        default=["prefeval", "locomo", "longmemeval"],
    )
    parser.add_argument(
        "--prompt-language",
        choices=["auto", "zh", "en"],
        default="auto",
    )
    parser.add_argument(
        "--parallel-samples",
        type=int,
        default=2,
    )
    args = parser.parse_args()
    os.environ["ASS_PROMPT_LANGUAGE"] = args.prompt_language
    os.umask(0o077)
    lock_file = (BENCH_ROOT / "benchmark_runner.lock").open("a+")
    fcntl.flock(lock_file, fcntl.LOCK_EX | fcntl.LOCK_NB)

    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    by_ds = load_dev_fast_samples(manifest, args.benchmarks, mode=args.mode)

    gateway = Edge4BGateway(service_root=SERVICE_ROOT)
    gateway.start()
    print(json.dumps({"event": "gateway_ready_v5_dev", "run_tag": args.run_tag, "mode": args.mode}), flush=True)
    evaluator = BenchmarkEvaluator(gateway=gateway, service_root=SERVICE_ROOT, prefeval_dir=PREFEVAL_DIR)
    from concurrent.futures import ThreadPoolExecutor, as_completed
    import threading
    _jsonl_lock = threading.RLock()
    _orig_append = runner_v4.append_jsonl
    def _locked_append(path, obj):
        with _jsonl_lock:
            return _orig_append(path, obj)
    runner_v4.append_jsonl = _locked_append
    try:
        for ds in args.benchmarks:
            samples = by_ds.get(ds, [])
            out_dir = BENCH_ROOT / "runs" / f"{ds}_{args.mode}_{args.run_tag}"
            out_dir.mkdir(parents=True, exist_ok=True)
            print(
                json.dumps(
                    {
                        "event": "dataset_start",
                        "dataset": ds,
                        "mode": args.mode,
                        "out_dir": str(out_dir),
                        "samples": len(samples),
                        "turns": sum(len(s.turns) for s in samples),
                        "questions": sum(len(s.questions) for s in samples),
                    }
                ),
                flush=True,
            )
            from concurrent.futures import ThreadPoolExecutor, as_completed

            def _exec_sample(idx_sample):
                idx, sample = idx_sample
                local_eval = BenchmarkEvaluator(gateway=gateway, service_root=SERVICE_ROOT, prefeval_dir=PREFEVAL_DIR)
                print(
                    json.dumps(
                        {
                            "event": "sample_start",
                            "dataset": ds,
                            "prompt_language": args.prompt_language,
                            "idx": idx,
                            "total": len(samples),
                            "sample_id": sample.sample_id,
                            "turns": len(sample.turns),
                            "questions": len(sample.questions),
                        }
                    ),
                    flush=True,
                )
                run_single_sample_v4(sample, out_dir, gateway, local_eval)

            workers = max(1, min(args.parallel_samples, len(samples)))
            with ThreadPoolExecutor(max_workers=workers) as pool:
                futs = [pool.submit(_exec_sample, (idx, s)) for idx, s in enumerate(samples, 1)]
                for fut in as_completed(futs):
                    fut.result()
            summ = summarize_v4_results(out_dir)
            print(
                json.dumps({"event": "dataset_done", "dataset": ds, "summary": summ["qa_by_dataset_and_track"]}),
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
