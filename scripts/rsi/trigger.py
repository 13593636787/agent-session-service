#!/usr/bin/env python3
"""Online anomaly detector and autonomous 8-dimension RSI trigger analyzer.

Consumes telemetry without requiring full ground-truth labels:
  1. pass->noop empty-extract rate (detects private prefilter FP bypasses)
  2. recall/context skip empty-search rate (detects skip FP bypasses)
  3. gray-zone prefilter audit FN rate (detects prefilter false intercepts)
  4. recall_boundary / A-B routing flip & distractor-hijack rate (L1 + L2 fillers)
  5. manual 24h memory edit/delete rate (L3 prompt signal)
  6. model retry/salvage rate (L3 prompt signal)
  7. recall_triggers extraction quality & zero-lex BM25F probe drift (L3 + L1)
  8. online E2E model spot-check confirmed Bad-Case rate across 4 tracks
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any, Dict, List


DEFAULT_THRESHOLDS = {
    "pass_noop_rate": 0.35,
    "recall_skip_fp_rate": 0.25,
    "grayzone_prefilter_fn_rate": 0.12,
    "ab_boundary_instability_rate": 0.15,
    "manual_correction_rate": 0.10,
    "model_retry_rate": 0.08,
    "trigger_literal_copy_rate": 0.45,
    "trigger_low_cardinality_rate": 0.25,
    "trigger_dream_backfill_rate": 0.30,
    "trigger_zero_lex_probe_hit_floor": 0.75,
    "e2e_spotcheck_badcase_rate": 0.20,
}


def load_jsonl(path: Path) -> List[Dict[str, Any]]:
    if not path.exists():
        return []
    rows: List[Dict[str, Any]] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line:
            rows.append(json.loads(line))
    return rows


def analyze_online_signals(
    state_dir: Path,
    traces_path: Path | None = None,
    audit_report_path: Path | None = None,
    trigger_quality_report_path: Path | None = None,
    e2e_audit_report_path: Path | None = None,
    thresholds: Dict[str, float] | None = None,
) -> Dict[str, Any]:
    th = dict(DEFAULT_THRESHOLDS)
    if thresholds:
        th.update(thresholds)

    signals = load_jsonl(state_dir / "signals.jsonl")
    shadow_diffs = load_jsonl(state_dir / "shadow_diff.jsonl")
    traces = load_jsonl(traces_path or (state_dir / "online_traces.jsonl"))
    audit = (
        json.loads(audit_report_path.read_text(encoding="utf-8"))
        if audit_report_path and audit_report_path.exists()
        else {}
    )
    tq_report = (
        json.loads(trigger_quality_report_path.read_text(encoding="utf-8"))
        if trigger_quality_report_path and trigger_quality_report_path.exists()
        else {}
    )
    e2e_report = (
        json.loads(e2e_audit_report_path.read_text(encoding="utf-8"))
        if e2e_audit_report_path and e2e_audit_report_path.exists()
        else {}
    )

    extract_traces = [t for t in traces if t.get("stage") == "private_extract"]
    pass_noop = sum(
        1 for t in extract_traces if t.get("prefilter_passed") and t.get("ops_count", 0) == 0
    )
    pass_total = sum(1 for t in extract_traces if t.get("prefilter_passed"))
    pass_noop_rate = (pass_noop / pass_total) if pass_total > 0 else 0.0

    retry_traces = [t for t in extract_traces if t.get("retry_count", 0) > 0 or t.get("salvaged")]
    model_retry_rate = (len(retry_traces) / pass_total) if pass_total > 0 else 0.0

    manual_muts = [s for s in signals if s.get("kind") == "manual_memory_mutation" and not s.get("is_kv")]
    auto_writes = max(
        1,
        sum(1 for t in extract_traces if t.get("ops_count", 0) > 0),
    )
    manual_correction_rate = len(manual_muts) / auto_writes if extract_traces else 0.0

    recall_traces = [t for t in traces if t.get("stage") in ("memory_recall", "context_recall")]
    boundary_signals = [s for s in signals if s.get("kind") == "recall_boundary"]
    unhappy_recall = sum(
        1
        for t in recall_traces
        if t.get("next_turn_user_restate")
        or t.get("near_boundary")
        or t.get("llm_bm25_disagreed")
    )
    ab_instability_rate = (
        max(len(boundary_signals), unhappy_recall) / len(recall_traces)
        if recall_traces
        else 0.0
    )

    skip_traces = [t for t in traces if t.get("stage") in ("recall_skip", "context_skip")]
    skip_wasted = sum(
        1 for t in skip_traces if t.get("prefilter_passed") and t.get("returned_empty_after_search")
    )
    skip_pass_total = sum(1 for t in skip_traces if t.get("prefilter_passed"))
    recall_skip_fp_rate = (skip_wasted / skip_pass_total) if skip_pass_total > 0 else 0.0

    grayzone_fn_rate = float(audit.get("estimated_prefilter_fn_rate", 0.0))

    # Dimension #7: recall_triggers quality telemetry + zero-lex BM25F probe
    tq_total = int(tq_report.get("total_records", 0))
    tq_lit = float(tq_report.get("literal_copy_rate", 0.0))
    tq_low_card = float(tq_report.get("low_cardinality_rate", 0.0))
    tq_dream_bf = float(tq_report.get("dream_backfill_rate", 0.0))
    tq_probe_hit = float(tq_report.get("zero_lex_bm25_probe_hit_rate", 1.0))
    tq_probe_cnt = int(tq_report.get("zero_lex_bm25_probe_count", 0))

    # Dimension #8: online E2E model spot-check auditor (Qwen3.5-4B default)
    e2e_sampled = int(e2e_report.get("total_sampled", 0))
    e2e_confirmed = int(e2e_report.get("total_confirmed_badcases", 0))
    e2e_bad_rate = float(e2e_report.get("overall_confirmed_badcase_rate", 0.0))

    triggered: List[Dict[str, Any]] = []
    recommended_layers = set()

    if pass_noop_rate >= th["pass_noop_rate"] and pass_total >= 5:
        triggered.append(
            {
                "dimension": "private_prefilter_fp_bypass",
                "metric": "pass_noop_rate",
                "observed": round(pass_noop_rate, 4),
                "threshold": th["pass_noop_rate"],
                "detail": f"{pass_noop}/{pass_total} passed turns produced 0 memory ops",
            }
        )
        recommended_layers.add("L2_PREFILTER_OVERLAY")

    if recall_skip_fp_rate >= th["recall_skip_fp_rate"] and skip_pass_total >= 5:
        triggered.append(
            {
                "dimension": "recall_skip_fp_bypass",
                "metric": "recall_skip_fp_rate",
                "observed": round(recall_skip_fp_rate, 4),
                "threshold": th["recall_skip_fp_rate"],
                "detail": f"{skip_wasted}/{skip_pass_total} passed queries returned empty recall",
            }
        )
        recommended_layers.add("L2_PREFILTER_OVERLAY")

    if grayzone_fn_rate >= th["grayzone_prefilter_fn_rate"]:
        triggered.append(
            {
                "dimension": "prefilter_fn_false_intercept",
                "metric": "grayzone_prefilter_fn_rate",
                "observed": round(grayzone_fn_rate, 4),
                "threshold": th["grayzone_prefilter_fn_rate"],
                "detail": "Stratified gray-zone audit detected missed preference/fact memories",
            }
        )
        recommended_layers.add("L2_PREFILTER_OVERLAY")

    if ab_instability_rate >= th["ab_boundary_instability_rate"] and recall_traces:
        triggered.append(
            {
                "dimension": "ab_routing_and_bm25f_drift",
                "metric": "ab_boundary_instability_rate",
                "observed": round(ab_instability_rate, 4),
                "threshold": th["ab_boundary_instability_rate"],
                "detail": f"boundary={len(boundary_signals)}, unhappy={unhappy_recall}/{len(recall_traces)}",
            }
        )
        recommended_layers.add("L2_OVERLAY_EVOLVE")
        recommended_layers.add("L2_FILLER_OVERLAY")

    if manual_correction_rate >= th["manual_correction_rate"] and len(manual_muts) >= 2:
        triggered.append(
            {
                "dimension": "extraction_quality_manual_corrections",
                "metric": "manual_correction_rate",
                "observed": round(manual_correction_rate, 4),
                "threshold": th["manual_correction_rate"],
                "detail": f"{len(manual_muts)} manual edits/deletes vs {auto_writes} auto writes",
            }
        )
        recommended_layers.add("L2_OVERLAY_EVOLVE")

    if model_retry_rate >= th["model_retry_rate"] and len(retry_traces) >= 2:
        triggered.append(
            {
                "dimension": "model_schema_retry_spike",
                "metric": "model_retry_rate",
                "observed": round(model_retry_rate, 4),
                "threshold": th["model_retry_rate"],
                "detail": f"{len(retry_traces)}/{pass_total} extractions needed retry/salvage",
            }
        )
        recommended_layers.add("L2_OVERLAY_EVOLVE")

    if tq_total > 0 and (
        tq_lit >= th["trigger_literal_copy_rate"]
        or tq_low_card >= th["trigger_low_cardinality_rate"]
        or tq_dream_bf >= th["trigger_dream_backfill_rate"]
        or (tq_probe_cnt > 0 and tq_probe_hit < th["trigger_zero_lex_probe_hit_floor"])
    ):
        triggered.append(
            {
                "dimension": "recall_triggers_quality_drift",
                "metric": "zero_lex_bm25_probe_hit_rate",
                "observed": round(tq_probe_hit, 4),
                "threshold": th["trigger_zero_lex_probe_hit_floor"],
                "detail": (
                    f"literal_copy={tq_lit:.2f}, low_card={tq_low_card:.2f}, "
                    f"dream_backfill={tq_dream_bf:.2f}, zero_lex_bm25_hit={tq_probe_hit:.2f} "
                    f"({tq_report.get('confirmed_badcase_count', 0)}/{tq_probe_cnt} failed)"
                ),
            }
        )
        recommended_layers.add("L2_OVERLAY_EVOLVE")
        recommended_layers.add("L2_OVERLAY_EVOLVE")

    if e2e_sampled > 0 and e2e_confirmed >= 2 and e2e_bad_rate >= th["e2e_spotcheck_badcase_rate"]:
        tracks = e2e_report.get("tracks", {})
        if (tracks.get("prefilter_grayzone") or {}).get("confirmed_badcases", 0) > 0:
            recommended_layers.add("L2_PREFILTER_OVERLAY")
        if (tracks.get("memory_maintenance_e2e") or {}).get("confirmed_badcases", 0) > 0:
            recommended_layers.add("L2_OVERLAY_EVOLVE")
        if (tracks.get("memory_recall_e2e") or {}).get("confirmed_badcases", 0) > 0:
            recommended_layers.add("L2_OVERLAY_EVOLVE")
            recommended_layers.add("L2_FILLER_OVERLAY")
        if (tracks.get("context_recall_e2e") or {}).get("confirmed_badcases", 0) > 0:
            recommended_layers.add("L2_OVERLAY_EVOLVE")
        triggered.append(
            {
                "dimension": "e2e_model_spotcheck_badcases",
                "metric": "overall_confirmed_badcase_rate",
                "observed": round(e2e_bad_rate, 4),
                "threshold": th["e2e_spotcheck_badcase_rate"],
                "detail": (
                    f"judge={e2e_report.get('judge_model')} confirmed {e2e_confirmed}/{e2e_sampled} "
                    f"online bad-cases across 4 tracks"
                ),
            }
        )

    decision = {
        "should_trigger": len(triggered) > 0,
        "trigger_count": len(triggered),
        "severity": "high" if len(triggered) >= 3 else ("medium" if triggered else "normal"),
        "recommended_layers": sorted(recommended_layers),
        "triggered_dimensions": triggered,
        "telemetry_summary": {
            "total_traces": len(traces),
            "signals_count": len(signals),
            "shadow_diff_count": len(shadow_diffs),
            "pass_noop_rate": round(pass_noop_rate, 4),
            "recall_skip_fp_rate": round(recall_skip_fp_rate, 4),
            "grayzone_prefilter_fn_rate": round(grayzone_fn_rate, 4),
            "ab_boundary_instability_rate": round(ab_instability_rate, 4),
            "manual_correction_rate": round(manual_correction_rate, 4),
            "model_retry_rate": round(model_retry_rate, 4),
            "trigger_literal_copy_rate": round(tq_lit, 4),
            "trigger_low_cardinality_rate": round(tq_low_card, 4),
            "trigger_zero_lex_bm25_hit_rate": round(tq_probe_hit, 4),
            "e2e_spotcheck_confirmed_badcase_rate": round(e2e_bad_rate, 4),
        },
    }
    return decision


def main() -> None:
    parser = argparse.ArgumentParser(description="Analyze online signals and trigger RSI")
    parser.add_argument("--state-dir", type=Path, required=True)
    parser.add_argument("--traces", type=Path, default=None)
    parser.add_argument("--audit", type=Path, default=None)
    parser.add_argument("--trigger-quality", type=Path, default=None)
    parser.add_argument("--e2e-audit", type=Path, default=None)
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args()
    decision = analyze_online_signals(
        args.state_dir,
        args.traces,
        args.audit,
        args.trigger_quality,
        args.e2e_audit,
    )
    text = json.dumps(decision, ensure_ascii=False, indent=2)
    if args.out:
        args.out.write_text(text + "\n", encoding="utf-8")
    print(text)


if __name__ == "__main__":
    main()
