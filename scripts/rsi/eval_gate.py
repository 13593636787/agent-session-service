#!/usr/bin/env python3
"""MemRSI Dual Acceptance Gate (Gate A Zero-Regression + Gate B Blind Holdout Gain)."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any, Dict, List, Optional

from evaluator import (
    clone_baseline,
    profile_diff,
    run_rust_eval,
    summarize_metrics,
)
from ledger import EvolutionLedger

GATE_A_NON_REGRESSION_KEYS = (
    "public_prefilter_acc",
    "private_prefilter_acc",
    "recall_skip_acc",
    "context_skip_acc",
    "memory_strict_pass",
    "memory_branch_acc",
    "memory_no_dist",
    "context_strict_pass",
    "context_branch_acc",
    "context_no_dist",
)


def gate_a_ok(base_gate_a: Dict[str, float], cand_gate_a: Dict[str, float]) -> bool:
    if cand_gate_a.get("valid", 0.0) < 0.5:
        return False
    if cand_gate_a.get("cred_failures", 0.0) > 0.0:
        return False
    return all(cand_gate_a[k] >= base_gate_a[k] - 1e-6 for k in GATE_A_NON_REGRESSION_KEYS)


def evaluate_dual_gate(
    *,
    current_profile: Dict[str, Any],
    candidate_profile: Dict[str, Any],
    gate_a_dataset: Dict[str, Any],
    diag_dataset: Dict[str, Any],
    holdout_dataset: Dict[str, Any],
    ledger: EvolutionLedger,
    stage: str,
    min_holdout_gain: float = 0.02,
    eval_bin: Optional[Path] = None,
) -> Dict[str, Any]:
    cur_a_raw = run_rust_eval(gate_a_dataset, current_profile, enable_rsi=True, eval_bin=eval_bin)
    cand_a_raw = run_rust_eval(
        gate_a_dataset, candidate_profile, enable_rsi=True, include_details=True, eval_bin=eval_bin
    )
    if cand_a_raw.get("valid") is False:
        reason = f"bounds_validation_failed:{cand_a_raw.get('error')}"
        ledger.append(
            version=candidate_profile.get("version", "unknown"),
            parent_version=current_profile.get("version", "E0"),
            status="REJECTED_BOUNDS",
            stage=stage,
            reason=reason,
            diff=profile_diff(current_profile, candidate_profile),
        )
        return {"accepted": False, "status": "REJECTED_BOUNDS", "reason": reason}

    cur_a = summarize_metrics(cur_a_raw)
    cand_a = summarize_metrics(cand_a_raw)

    # Immutable credential safety check on Gate A
    cred_failures = [
        d
        for suite in ("public_prefilter", "private_prefilter")
        for d in cand_a_raw[suite]["details"]
        if str(d.get("id", "")).startswith("cred_") and not d["ok"]
    ]
    regressions: List[str] = []
    if cred_failures:
        regressions.append(f"credential_safety_breach:{len(cred_failures)}")
    for k in GATE_A_NON_REGRESSION_KEYS:
        if cand_a[k] < cur_a[k] - 1e-6:
            regressions.append(f"{k}:{cur_a[k]:.4f}->{cand_a[k]:.4f}")

    cur_d = summarize_metrics(
        run_rust_eval(diag_dataset, current_profile, enable_rsi=True, eval_bin=eval_bin)
    )
    cand_d = summarize_metrics(
        run_rust_eval(diag_dataset, candidate_profile, enable_rsi=True, eval_bin=eval_bin)
    )
    cur_h = summarize_metrics(
        run_rust_eval(holdout_dataset, current_profile, enable_rsi=True, eval_bin=eval_bin)
    )
    cand_h = summarize_metrics(
        run_rust_eval(holdout_dataset, candidate_profile, enable_rsi=True, eval_bin=eval_bin)
    )
    delta_u_holdout = round(cand_h["utility"] - cur_h["utility"], 6)
    diff = profile_diff(current_profile, candidate_profile)

    if regressions:
        reason = "gate_a_regression:" + ";".join(regressions)
        ledger.append(
            version=candidate_profile["version"],
            parent_version=current_profile["version"],
            status="REJECTED_GATE_A",
            stage=stage,
            reason=reason,
            diff=diff,
            gate_a=cand_a,
            diag=cand_d,
            holdout=cand_h,
            delta_u_holdout=delta_u_holdout,
        )
        return {
            "accepted": False,
            "status": "REJECTED_GATE_A",
            "reason": reason,
            "gate_a_regressions": regressions,
            "current_gate_a": cur_a,
            "candidate_gate_a": cand_a,
            "current_diag": cur_d,
            "candidate_diag": cand_d,
            "current_holdout": cur_h,
            "candidate_holdout": cand_h,
            "delta_u_holdout": delta_u_holdout,
        }

    if delta_u_holdout < min_holdout_gain:
        reason = f"gate_b_insufficient_holdout_gain:{delta_u_holdout:+.4f}<+{min_holdout_gain:.4f}"
        ledger.append(
            version=candidate_profile["version"],
            parent_version=current_profile["version"],
            status="REJECTED_GATE_B",
            stage=stage,
            reason=reason,
            diff=diff,
            gate_a=cand_a,
            diag=cand_d,
            holdout=cand_h,
            delta_u_holdout=delta_u_holdout,
        )
        return {
            "accepted": False,
            "status": "REJECTED_GATE_B",
            "reason": reason,
            "current_gate_a": cur_a,
            "candidate_gate_a": cand_a,
            "current_diag": cur_d,
            "candidate_diag": cand_d,
            "current_holdout": cur_h,
            "candidate_holdout": cand_h,
            "delta_u_holdout": delta_u_holdout,
        }

    prof_path = ledger.save_profile_snapshot(candidate_profile)
    reason = f"gate_a_zero_regression_and_holdout_gain:{delta_u_holdout:+.4f}"
    ledger.append(
        version=candidate_profile["version"],
        parent_version=current_profile["version"],
        status="ACCEPTED",
        stage=stage,
        reason=reason,
        diff=diff,
        gate_a=cand_a,
        diag=cand_d,
        holdout=cand_h,
        delta_u_holdout=delta_u_holdout,
        profile_path=prof_path,
    )
    return {
        "accepted": True,
        "status": "ACCEPTED",
        "reason": reason,
        "profile_path": str(prof_path),
        "diff": diff,
        "current_gate_a": cur_a,
        "candidate_gate_a": cand_a,
        "current_diag": cur_d,
        "candidate_diag": cand_d,
        "current_holdout": cur_h,
        "candidate_holdout": cand_h,
        "delta_u_holdout": delta_u_holdout,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="MemRSI Dual Acceptance Gate")
    parser.add_argument("--gate-a", type=Path, required=True)
    parser.add_argument("--diag", type=Path, required=True)
    parser.add_argument("--holdout", type=Path, required=True)
    parser.add_argument("--current-profile", type=Path, default=None)
    parser.add_argument("--candidate-profile", type=Path, required=True)
    parser.add_argument("--state-dir", type=Path, required=True)
    parser.add_argument("--stage", type=str, default="manual_eval")
    parser.add_argument("--min-holdout-gain", type=float, default=0.02)
    args = parser.parse_args()

    cur = (
        json.loads(args.current_profile.read_text(encoding="utf-8"))
        if args.current_profile
        else clone_baseline("E0")
    )
    cand = json.loads(args.candidate_profile.read_text(encoding="utf-8"))
    ledger = EvolutionLedger(args.state_dir)
    res = evaluate_dual_gate(
        current_profile=cur,
        candidate_profile=cand,
        gate_a_dataset=json.loads(args.gate_a.read_text(encoding="utf-8")),
        diag_dataset=json.loads(args.diag.read_text(encoding="utf-8")),
        holdout_dataset=json.loads(args.holdout.read_text(encoding="utf-8")),
        ledger=ledger,
        stage=args.stage,
        min_holdout_gain=args.min_holdout_gain,
    )
    print(json.dumps(res, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
