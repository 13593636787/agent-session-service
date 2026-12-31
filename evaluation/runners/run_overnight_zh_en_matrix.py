#!/usr/bin/env python3
"""Detached SSH-Immune Master Orchestrator for Edge Qwen3.5-4B zh-vs-en & 6-Lang 100-Turn Benchmarks.

Runs completely detached on Linux (`codex-build`), writing atomic JSON checkpoints after every step to:
  `evaluation/results/overnight_zh_en_status.json`
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
from typing import Any, Dict, List

SERVICE_ROOT = Path("/data/Lynne.Zhou/a36-a37/agent-session-service")
BENCH_ROOT = Path("/data/Lynne.Zhou/public_benchmarks")
PY = "/data/Lynne.Zhou/public_benchmarks/venv/bin/python3"
RESULTS_DIR = SERVICE_ROOT / "evaluation/results"
STATUS_FILE = RESULTS_DIR / "overnight_zh_en_status.json"
LOG_DIR = Path("/tmp/ass_overnight_v7_logs")


def atomic_write_json(path: Path, data: Any):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.replace(path)


def build_consolidated_comparison() -> Dict[str, Any]:
    comp: Dict[str, Any] = {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "model": "Qwen3.5-4B-llm (Edge 4096-constrained)",
        "max_private_memories_cap": 200,
        "multilingual_6lang_e2e100": {},
        "shared_memory_suite_v1_4096": {},
        "public_dev_fast_4096": {},
    }

    for pl in ("zh", "en"):
        p6 = RESULTS_DIR / f"multilingual_6lang_e2e100_prompt_{pl}.json"
        if p6.exists():
            d = json.loads(p6.read_text(encoding="utf-8"))
            comp["multilingual_6lang_e2e100"][pl] = {
                "overall": d.get("overall"),
                "notes_anchor_retention": d.get("notes_anchor_retention"),
                "by_category": d.get("by_category"),
                "by_lang_overall": {
                    lg: {
                        "overall": lv["overall"],
                        "private_memories_stored": lv["private_memories_stored"],
                        "notes_anchors": f"{lv['notes_anchors_survived']}/{lv['notes_anchors_total']}",
                    }
                    for lg, lv in (d.get("by_lang") or {}).items()
                },
                "wall_seconds": d.get("wall_seconds"),
            }

        psh = RESULTS_DIR / f"constrained_4096_v7_cap200_prompt_{pl}" / "summary.json"
        if psh.exists():
            comp["shared_memory_suite_v1_4096"][pl] = json.loads(psh.read_text(encoding="utf-8"))

    mem0_sh = RESULTS_DIR / "shared_constrained_4096_summary.json"
    if mem0_sh.exists():
        m0d = json.loads(mem0_sh.read_text(encoding="utf-8"))
        comp["shared_memory_suite_v1_4096"]["mem0_reference"] = {
            "overall": (m0d.get("overall_by_track") or {}).get("mem0"),
            "by_capability_bucket": {
                bk: bv.get("mem0") for bk, bv in (m0d.get("by_capability_bucket") or {}).items()
            },
        }

    for ds in ("prefeval", "locomo", "longmemeval"):
        comp["public_dev_fast_4096"][ds] = {}
        for pl in ("zh", "en"):
            src = BENCH_ROOT / "runs" / f"{ds}_dev_fast_v7_cap200_prompt_{pl}" / "summary.json"
            if src.exists():
                dst = RESULTS_DIR / f"{ds}_edge_4b_dev_fast_prompt_{pl}_summary.json"
                shutil.copyfile(src, dst)
                comp["public_dev_fast_4096"][ds][pl] = json.loads(src.read_text(encoding="utf-8"))

    out_path = RESULTS_DIR / "zh_vs_en_prompt_comparison_v7.json"
    atomic_write_json(out_path, comp)
    return comp


def main():
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)

    steps: List[Dict[str, Any]] = [
        {
            "id": "1_multilingual_6lang_e2e100_zh",
            "title": "6-Lang 100-Turn E2E + Prefilter (prompt_language=zh)",
            "timeout_s": 10800,
            "done_path": RESULTS_DIR / "multilingual_6lang_e2e100_prompt_zh.json",
            "cmd": [
                PY, "-u", str(SERVICE_ROOT / "evaluation/runners/run_multilingual_6lang.py"),
                "--prompt-language", "zh",
                "--parallel-langs", "1",
                "--out", str(RESULTS_DIR / "multilingual_6lang_e2e100_prompt_zh.json"),
            ],
        },
        {
            "id": "2_multilingual_6lang_e2e100_en",
            "title": "6-Lang 100-Turn E2E + Prefilter (prompt_language=en)",
            "timeout_s": 10800,
            "done_path": RESULTS_DIR / "multilingual_6lang_e2e100_prompt_en.json",
            "cmd": [
                PY, "-u", str(SERVICE_ROOT / "evaluation/runners/run_multilingual_6lang.py"),
                "--prompt-language", "en",
                "--parallel-langs", "1",
                "--out", str(RESULTS_DIR / "multilingual_6lang_e2e100_prompt_en.json"),
            ],
        },
        {
            "id": "3_shared_4096_zh",
            "title": "Shared Memory Suite v1 constrained_4096 (prompt_language=zh)",
            "timeout_s": 10800,
            "done_path": RESULTS_DIR / "constrained_4096_v7_cap200_prompt_zh/summary.json",
            "cmd": [
                PY, "-u", str(SERVICE_ROOT / "evaluation/runners/run_shared_benchmark.py"),
                "--mode", "constrained_4096",
                "--prompt-language", "zh",
                "--skip-mem0",
                "--parallel-samples", "1",
                "--tag", "v7_cap200_prompt_zh",
            ],
        },
        {
            "id": "4_shared_4096_en",
            "title": "Shared Memory Suite v1 constrained_4096 (prompt_language=en)",
            "timeout_s": 10800,
            "done_path": RESULTS_DIR / "constrained_4096_v7_cap200_prompt_en/summary.json",
            "cmd": [
                PY, "-u", str(SERVICE_ROOT / "evaluation/runners/run_shared_benchmark.py"),
                "--mode", "constrained_4096",
                "--prompt-language", "en",
                "--skip-mem0",
                "--parallel-samples", "1",
                "--tag", "v7_cap200_prompt_en",
            ],
        },
        {
            "id": "5_public_dev_fast_zh",
            "title": "Public Benchmarks dev_fast PrefEval+LoCoMo+LongMemEval (prompt_language=zh)",
            "timeout_s": 14400,
            "done_path": BENCH_ROOT / "runs/longmemeval_dev_fast_v7_cap200_prompt_zh/summary.json",
            "cmd": [
                PY, "-u", str(SERVICE_ROOT / "evaluation/runners/public_benchmarks/runner_dev_fast.py"),
                "--mode", "dev_fast",
                "--benchmarks", "prefeval", "locomo", "longmemeval",
                "--prompt-language", "zh",
                "--parallel-samples", "1",
                "--run-tag", "v7_cap200_prompt_zh",
            ],
        },
        {
            "id": "6_public_dev_fast_en",
            "title": "Public Benchmarks dev_fast PrefEval+LoCoMo+LongMemEval (prompt_language=en)",
            "timeout_s": 14400,
            "done_path": BENCH_ROOT / "runs/longmemeval_dev_fast_v7_cap200_prompt_en/summary.json",
            "cmd": [
                PY, "-u", str(SERVICE_ROOT / "evaluation/runners/public_benchmarks/runner_dev_fast.py"),
                "--mode", "dev_fast",
                "--benchmarks", "prefeval", "locomo", "longmemeval",
                "--prompt-language", "en",
                "--parallel-samples", "1",
                "--run-tag", "v7_cap200_prompt_en",
            ],
        },
    ]

    status: Dict[str, Any] = {
        "pid": os.getpid(),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "state": "running",
        "current_step": None,
        "steps": [
            {"id": s["id"], "title": s["title"], "state": "pending", "elapsed_s": 0.0, "log": str(LOG_DIR / f"{s['id']}.log")}
            for s in steps
        ],
    }
    atomic_write_json(STATUS_FILE, status)

    t_all = time.monotonic()
    for idx, step in enumerate(steps):
        s_rec = status["steps"][idx]
        status["current_step"] = step["id"]
        if step["done_path"].exists() and step["done_path"].stat().st_size > 10:
            s_rec["state"] = "done_cached"
            atomic_write_json(STATUS_FILE, status)
            continue

        s_rec["state"] = "running"
        s_rec["started_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        atomic_write_json(STATUS_FILE, status)

        log_path = LOG_DIR / f"{step['id']}.log"
        t0 = time.monotonic()
        attempt = 0
        while attempt < 2:
            attempt += 1
            with log_path.open("ab") as lf:
                lf.write(f"\n=== ATTEMPT {attempt} START {time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())} ===\n".encode())
                lf.flush()
                proc = subprocess.Popen(
                    step["cmd"],
                    cwd=str(SERVICE_ROOT),
                    stdout=lf,
                    stderr=subprocess.STDOUT,
                    stdin=subprocess.DEVNULL,
                    start_new_session=True,
                )
                try:
                    rc = proc.wait(timeout=step["timeout_s"])
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, 9)
                    proc.wait(timeout=5)
                    rc = -9
            if rc == 0 and step["done_path"].exists():
                break
            time.sleep(3.0)

        s_rec["elapsed_s"] = round(time.monotonic() - t0, 2)
        s_rec["attempts"] = attempt
        s_rec["returncode"] = rc
        if rc == 0 and step["done_path"].exists():
            s_rec["state"] = "done"
        else:
            s_rec["state"] = "failed"
            status["state"] = "partial_failure"
        build_consolidated_comparison()
        atomic_write_json(STATUS_FILE, status)

    if all(s["state"] in ("done", "done_cached") for s in status["steps"]):
        status["state"] = "completed"
    status["current_step"] = None
    status["total_elapsed_s"] = round(time.monotonic() - t_all, 2)
    status["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    build_consolidated_comparison()
    atomic_write_json(STATUS_FILE, status)


if __name__ == "__main__":
    main()
