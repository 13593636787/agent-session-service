#!/usr/bin/env python3
"""Native Rust harness evaluator bridge for experimental RSI evolution."""

from __future__ import annotations

import copy
import json
import os
import subprocess
from pathlib import Path
from typing import Any, Dict, List, Optional

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_EVAL_BIN = REPO_ROOT / "target" / "debug" / "examples" / "rsi_eval"

BASELINE_E0: Dict[str, Any] = {
    "schema_version": 2,
    "version": "E0",
    "parent_version": None,
    "text_overlay": {
        "extra_zh_recall_fillers": [],
        "extra_latin_recall_fillers": [],
        "extra_latin_recall_filler_words": [],
        "extra_zh_phrase_stops": [],
        "extra_latin_stops": [],
    },
    "prefilter_overlay": {
        "extra_private_noise_phrases": [],
        "extra_private_no_info_phrases": [],
        "extra_private_no_recall_phrases": [],
        "extra_private_durable_phrases": [],
        "extra_public_eligible_phrases": {},
        "extra_public_temporary_phrases": [],
    },
}


def clone_baseline(version: str = "E0", parent: Optional[str] = None) -> Dict[str, Any]:
    prof = copy.deepcopy(BASELINE_E0)
    prof["version"] = version
    prof["parent_version"] = parent
    return prof


def resolve_eval_bin(eval_bin: Optional[Path] = None) -> Path:
    if eval_bin is not None:
        return Path(eval_bin)
    env_bin = os.environ.get("RSI_EVAL_BIN")
    if env_bin:
        return Path(env_bin)
    return DEFAULT_EVAL_BIN


def run_rust_eval(
    dataset: Dict[str, Any],
    profile: Optional[Dict[str, Any]] = None,
    enable_rsi: bool = True,
    include_details: bool = False,
    eval_bin: Optional[Path] = None,
) -> Dict[str, Any]:
    binary = resolve_eval_bin(eval_bin)
    payload = {
        "profile": profile,
        "enable_rsi": enable_rsi,
        "include_details": include_details,
        "public_prefilter_cases": dataset.get("public_prefilter_cases", []),
        "private_prefilter_cases": dataset.get("private_prefilter_cases", []),
        "recall_skip_cases": dataset.get("recall_skip_cases", []),
        "context_skip_cases": dataset.get("context_skip_cases", []),
        "memory_recall_cases": dataset.get("memory_recall_cases", []),
        "context_recall_cases": dataset.get("context_recall_cases", []),
    }
    proc = subprocess.run(
        [str(binary)],
        input=json.dumps(payload, ensure_ascii=False),
        text=True,
        capture_output=True,
        check=True,
    )
    return json.loads(proc.stdout)


def run_rust_eval_batch(
    dataset: Dict[str, Any],
    profiles: List[Dict[str, Any]],
    include_details: bool = False,
    eval_bin: Optional[Path] = None,
) -> List[Dict[str, Any]]:
    binary = resolve_eval_bin(eval_bin)
    payload = {
        "batch_profiles": profiles,
        "enable_rsi": True,
        "include_details": include_details,
        "public_prefilter_cases": dataset.get("public_prefilter_cases", []),
        "private_prefilter_cases": dataset.get("private_prefilter_cases", []),
        "recall_skip_cases": dataset.get("recall_skip_cases", []),
        "context_skip_cases": dataset.get("context_skip_cases", []),
        "memory_recall_cases": dataset.get("memory_recall_cases", []),
        "context_recall_cases": dataset.get("context_recall_cases", []),
    }
    proc = subprocess.run(
        [str(binary)],
        input=json.dumps(payload, ensure_ascii=False),
        text=True,
        capture_output=True,
        check=True,
    )
    return json.loads(proc.stdout)["results"]


def summarize_metrics(raw: Dict[str, Any]) -> Dict[str, float]:
    if raw.get("valid") is False:
        return {"valid": 0.0, "utility": -1.0}
    pub = raw["public_prefilter"]
    priv = raw["private_prefilter"]
    rec_skip = raw["recall_skip"]
    ctx_skip = raw["context_skip"]
    mem = raw["memory_recall"]
    ctx = raw["context_recall"]

    prefilter_parts = [
        (pub["total"], pub["accuracy"]),
        (priv["total"], priv["accuracy"]),
        (rec_skip["total"], rec_skip["accuracy"]),
        (ctx_skip["total"], ctx_skip["accuracy"]),
    ]
    pf_total = sum(n for n, _ in prefilter_parts)
    pf_acc = (
        sum(n * a for n, a in prefilter_parts) / pf_total
        if pf_total > 0
        else 1.0
    )

    mem_total = mem["total"]
    ctx_total = ctx["total"]
    mem_strict = mem["strict_pass_rate"] if mem_total > 0 else 1.0
    ctx_strict = ctx["strict_pass_rate"] if ctx_total > 0 else 1.0

    route_total = mem_total + ctx_total
    branch_acc = (
        (mem_total * mem["branch_accuracy"] + ctx_total * ctx["branch_accuracy"]) / route_total
        if route_total > 0
        else 1.0
    )
    no_dist = (
        (mem_total * mem["no_distractor_rate"] + ctx_total * ctx["no_distractor_rate"])
        / route_total
        if route_total > 0
        else 1.0
    )

    utility = (
        0.30 * mem_strict
        + 0.20 * ctx_strict
        + 0.25 * pf_acc
        + 0.15 * branch_acc
        + 0.10 * no_dist
    )

    cred_failures = 0
    for suite_obj in (pub, priv):
        for d in suite_obj.get("details") or []:
            if str(d.get("id", "")).startswith("cred_") and not d.get("ok", True):
                cred_failures += 1

    return {
        "valid": 1.0,
        "cred_failures": float(cred_failures),
        "utility": round(utility, 6),
        "prefilter_accuracy": round(pf_acc, 4),
        "public_prefilter_acc": round(pub["accuracy"], 4),
        "public_prefilter_fn_rate": round(pub["false_interception_rate"], 4),
        "public_prefilter_interception": round(pub["interception_rate"], 4),
        "private_prefilter_acc": round(priv["accuracy"], 4),
        "private_prefilter_interception": round(priv["interception_rate"], 4),
        "private_prefilter_fn_rate": round(priv["false_interception_rate"], 4),
        "recall_skip_acc": round(rec_skip["accuracy"], 4),
        "recall_skip_interception": round(rec_skip["interception_rate"], 4),
        "context_skip_acc": round(ctx_skip["accuracy"], 4),
        "context_skip_interception": round(ctx_skip["interception_rate"], 4),
        "memory_strict_pass": round(mem_strict, 4),
        "memory_branch_acc": round(mem["branch_accuracy"], 4),
        "memory_no_dist": round(mem["no_distractor_rate"], 4),
        "memory_mrr": round(mem["mrr"], 4),
        "context_strict_pass": round(ctx_strict, 4),
        "context_branch_acc": round(ctx["branch_accuracy"], 4),
        "context_no_dist": round(ctx["no_distractor_rate"], 4),
        "combined_branch_acc": round(branch_acc, 4),
        "combined_no_dist": round(no_dist, 4),
    }


def profile_diff(base: Dict[str, Any], cand: Dict[str, Any]) -> Dict[str, Any]:
    diff: Dict[str, Any] = {}
    for section in ("text_overlay", "prefilter_overlay"):
        b_sec = base.get(section, {})
        c_sec = cand.get(section, {})
        sec_diff: Dict[str, Any] = {}
        for k in sorted(set(b_sec.keys()) | set(c_sec.keys())):
            if b_sec.get(k) != c_sec.get(k):
                sec_diff[k] = {"from": b_sec.get(k), "to": c_sec.get(k)}
        if sec_diff:
            diff[section] = sec_diff
    return diff
