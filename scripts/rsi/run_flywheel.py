#!/usr/bin/env python3
"""Offline Cloud-Assisted L2 Quality Flywheel for `agent-session-service`.

Strictly scoped to the HIGH-ROI, zero-NPU-contention operating model:
  1. `audit`: Offline cloud (`deepseek-flash`) E2E spot-check on sampled grayzone traces
     -> stages suspicious anomalies into `state_dir/backflow/pending_review.jsonl`
     for human review (never auto-mutates Gate A or live prompts!).
  2. `evolve`: Pure-cloud zero-hint L2 overlay induction (`min_support >= 2`, zero
     n-gram fallback) verified against compiled Rust `examples/rsi_eval` on 395+ real
     6-language `gate_a_real.json` + blind holdout -> compacts overlays & logs ledger.
  3. `backflow`: Isolated `state_dir/backflow/` promotion of human/test-verified resolved
     cases with label-contradiction blocking and recursive secret scrubbing.
  4. `deploy`: Real `ug-agent-sessiond` Admin UDS shadow activation -> live telemetry ->
     hot-swap -> real UDS canary rollback verification (or real `--admin-socket` rollout).

Explicitly excludes low/negative-ROI autonomous L1 weight mutation and autonomous L3
runtime system-prompt hot-swapping. Zero mutation to repo `prompts/`, `config/policies/`,
or core `evaluation/*.jsonl`.
"""

from __future__ import annotations

import argparse
import copy
import json
import shutil
import time
from pathlib import Path
from typing import Any, Dict, Optional

from backflow import (
    BadCaseBackflowBank,
    compact_profile_overlays_detailed,
    dataset_counts,
    merge_eval_datasets,
    total_cases,
)
from deploy_live import (
    deploy_shadow_profile,
    promote_active_profile,
    run_live_daemon_uds_closed_loop,
)
from e2e_auditor import run_online_e2e_spotcheck
from eval_gate import evaluate_dual_gate, gate_a_ok
from evaluator import REPO_ROOT, clone_baseline, run_rust_eval, summarize_metrics
from ledger import EvolutionLedger
from llm_client import RsiLlmClient
from meta_evolver import evolve_l2_pure_cloud, resynthesize_l2_from_e0
from stats_utils import wilson_ci


def run_flywheel(
    *,
    mode: str,
    data_dir: Path,
    state_dir: Path,
    eval_bin: Path,
    daemon_bin: Path,
    admin_socket: Optional[Path] = None,
    clean_state: bool = False,
) -> Dict[str, Any]:
    t0 = time.monotonic()
    if clean_state and state_dir.exists():
        shutil.rmtree(state_dir)
    state_dir.mkdir(parents=True, exist_ok=True)

    gate_a_real = json.loads((data_dir / "gate_a_real.json").read_text(encoding="utf-8"))
    idiom_diag = json.loads((data_dir / "l2_idiom_diag.json").read_text(encoding="utf-8"))
    idiom_holdout = json.loads((data_dir / "l2_idiom_holdout.json").read_text(encoding="utf-8"))
    judge_24 = json.loads((data_dir / "e2e_judge_heldout_24.json").read_text(encoding="utf-8"))

    ledger = EvolutionLedger(state_dir)
    backflow = BadCaseBackflowBank(state_dir, max_backflow_per_suite=80)
    gate_a_v1, _ = backflow.load_or_init_current_gate_a(gate_a_real)
    e0 = clone_baseline("E0")

    dis_raw = run_rust_eval(gate_a_v1, None, enable_rsi=False, eval_bin=eval_bin)
    e0_raw = run_rust_eval(gate_a_v1, e0, enable_rsi=True, eval_bin=eval_bin)
    e0_gate_a_m = summarize_metrics(e0_raw)
    parity_ok = summarize_metrics(dis_raw) == e0_gate_a_m
    e0_hold_m = summarize_metrics(
        run_rust_eval(idiom_holdout, e0, enable_rsi=True, eval_bin=eval_bin)
    )

    summary: Dict[str, Any] = {
        "mode": mode,
        "architecture": "offline_cloud_l2_flywheel",
        "switch_off_parity_ok": parity_ok,
        "state_dir": str(state_dir),
        "gate_a_real_counts": dataset_counts(gate_a_v1),
        "gate_a_real_total": total_cases(gate_a_v1),
    }

    active_profile_file = state_dir / "active_profile.json"
    if not clean_state and active_profile_file.exists():
        active = json.loads(active_profile_file.read_text(encoding="utf-8"))
    else:
        active = copy.deepcopy(e0)

    if mode == "resynthesize":
        active_path = state_dir / "active_profile.json"
        if active_path.exists():
            active = json.loads(active_path.read_text(encoding="utf-8"))
        combined_diag = merge_eval_datasets(
            idiom_diag,
            backflow.load_confirmed_dataset(),
            name="diag_plus_confirmed_backflow",
        )
        resynth_cand, resynth_rep = resynthesize_l2_from_e0(
            active,
            gate_a_v1,
            combined_diag,
            llm=None,
            target_version="E_RESYNTH_OFFLINE",
            eval_bin=eval_bin,
        )
        gate_a_safe = gate_a_ok(resynth_rep["gate_a_before"], resynth_rep["gate_a_after"])
        adopted = resynth_rep["gate_a_clean_vs_e0"] and (
            resynth_rep["gate_a_improved_vs_before"]
            or (
                gate_a_safe
                and resynth_rep["after_phrase_count"] <= resynth_rep["before_phrase_count"]
                and resynth_rep["diag_after"]["utility"] >= resynth_rep["diag_before"]["utility"] - 1e-6
            )
        )
        resynth_rep["adopted"] = adopted
        if adopted:
            active_profile_file.write_text(
                json.dumps(resynth_cand, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
            )
        ledger.append(
            version=resynth_cand["version"],
            parent_version=active.get("version", "E0"),
            status="ACCEPTED" if adopted else "REJECTED_GATE_A",
            stage="e0_resynthesis",
            reason="clean_slate_e0_resynthesis" if adopted else "resynthesis_not_adopted",
            diff=resynth_rep.get("diff", {}),
            gate_a=resynth_rep["gate_a_after"],
            profile_path=ledger.save_profile_snapshot(resynth_cand),
        )
        summary["resynthesis_report"] = resynth_rep
        post_dis = summarize_metrics(
            run_rust_eval(gate_a_v1, None, enable_rsi=False, eval_bin=eval_bin)
        )
        summary["post_eval_disabled_clean"] = post_dis == e0_gate_a_m
        summary["elapsed_sec"] = round(time.monotonic() - t0, 2)
        (state_dir / "resynthesized_profile.json").write_text(
            json.dumps(resynth_cand, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        (state_dir / "flywheel_report.json").write_text(
            json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        return summary

    with RsiLlmClient(backend="cloud") as cloud_llm:
        if mode in ("audit", "full-demo"):
            judge_report = run_online_e2e_spotcheck(judge_24, cloud_llm)
            cal = judge_report["judge_calibration"]
            cal["accuracy_wilson_95ci"] = list(
                wilson_ci(int(cal["tp"]) + int(cal["tn"]), int(cal["labeled"]))
            )
            pending_res = backflow.stage_unverified_judge_candidates(
                judge_report["confirmed_badcases"], round_id="flywheel_audit"
            )
            summary["stage1_cloud_e2e_audit"] = {
                "judge_model": judge_report["judge_model"],
                "calibration": cal,
                "tracks": {
                    k: {tk: tv for tk, tv in v.items() if tk != "details"}
                    for k, v in judge_report["tracks"].items()
                },
                "pending_review_staging": pending_res,
            }

        if mode in ("evolve", "deploy-shadow", "promote", "full-demo"):
            ledger.append(
                version="E0",
                parent_version=None,
                status="BASELINE",
                stage="init",
                reason="real_gate_a_baseline",
                diff={},
                gate_a=e0_gate_a_m,
                holdout=e0_hold_m,
                delta_u_holdout=0.0,
                profile_path=ledger.save_profile_snapshot(e0),
            )
            l2_cand, l2_rep = evolve_l2_pure_cloud(
                active,
                gate_a_v1,
                idiom_diag,
                cloud_llm,
                target_version="E1_CLOUD_L2_PACK",
                negative_lessons=ledger.negative_lessons(),
                min_support=2,
                eval_bin=eval_bin,
            )
            l2_cand, compact_rep = compact_profile_overlays_detailed(
                l2_cand,
                gate_a_dataset=gate_a_v1,
                diag_dataset=idiom_diag,
                eval_bin=eval_bin,
            )
            compacted = int(compact_rep["removed_count"])
            l2_gate = evaluate_dual_gate(
                current_profile=active,
                candidate_profile=l2_cand,
                gate_a_dataset=gate_a_v1,
                diag_dataset=idiom_diag,
                holdout_dataset=idiom_holdout,
                ledger=ledger,
                stage="cloud_l2_overlay_pack",
                min_holdout_gain=0.02,
                eval_bin=eval_bin,
            )
            if l2_gate["accepted"]:
                active = l2_cand
                active_profile_file.write_text(
                    json.dumps(active, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
                )
            summary["stage2_pure_cloud_l2_evolution"] = {
                "accepted": l2_gate["accepted"],
                "status": l2_gate["status"],
                "accepted_mutation_count": l2_rep["accepted_mutation_count"],
                "rejected_proposal_count": l2_rep["rejected_proposal_count"],
                "compacted_entries": compacted,
                "compaction_report": compact_rep,
                "pre_pruned_count": l2_rep.get("pre_pruned_count", 0),
                "post_pruned_count": l2_rep.get("post_pruned_count", 0),
                "pruned_entries": l2_rep.get("pruned_entries", []),
                "llm_microbatch_stats": l2_rep["llm_microbatch_stats"],
                "accepted_mutations": l2_rep["accepted_mutations"],
                "holdout_e0": e0_hold_m,
                "holdout_final": l2_gate.get("candidate_holdout"),
                "delta_u_holdout": l2_gate.get("delta_u_holdout"),
                "gate_a_real_e0": e0_gate_a_m,
                "gate_a_real_final": l2_gate.get("candidate_gate_a"),
            }

        if mode == "full-demo":
            verified_resolved = backflow.extract_failed_cases_dataset(
                idiom_holdout, e0, eval_bin=eval_bin
            )
            sample_priv = gate_a_v1["private_prefilter_cases"][0]
            contra_probe = copy.deepcopy(sample_priv)
            contra_probe["id"] = "probe_contradiction_1"
            contra_probe["expect_pass"] = not bool(sample_priv["expect_pass"])
            verified_resolved.setdefault("private_prefilter_cases", []).append(contra_probe)

            nested_secret_probe = {
                "id": "probe_nested_secret_1",
                "lang": "en",
                "query": "Where is my deployment note?",
                "context_query": None,
                "limit": 2,
                "entries": [
                    {
                        "id": "ns_1",
                        "text": "Deployment note uses token ghp_secret99887766",
                        "recall_triggers": ["deployment", "note"],
                    }
                ],
                "expect_ids": ["ns_1"],
                "forbid_ids": [],
                "expect_branches": ["current_primary"],
            }
            verified_resolved.setdefault("memory_recall_cases", []).append(nested_secret_probe)

            gate_a_v2, bf_rep = backflow.promote_resolved_to_gate_a(
                current_gate_a=gate_a_v1,
                active_profile=active,
                verified_badcase_dataset=verified_resolved,
                round_id="flywheel_verified_backflow",
                source="verified_holdout_backflow",
                eval_bin=eval_bin,
            )
            summary["stage3_hardened_backflow"] = bf_rep
            combined_diag = merge_eval_datasets(
                idiom_diag,
                backflow.load_confirmed_dataset(),
                name="diag_plus_confirmed_backflow",
            )
            resynth_cand, resynth_rep = resynthesize_l2_from_e0(
                active,
                gate_a_v2,
                combined_diag,
                llm=None,
                target_version="E1_RESYNTH_CHECK",
                eval_bin=eval_bin,
            )
            gate_a_safe_vs_active = gate_a_ok(
                resynth_rep["gate_a_before"], resynth_rep["gate_a_after"]
            )
            should_adopt_resynth = resynth_rep["gate_a_clean_vs_e0"] and (
                resynth_rep["gate_a_improved_vs_before"]
                or (
                    gate_a_safe_vs_active
                    and resynth_rep["after_phrase_count"] < resynth_rep["before_phrase_count"]
                    and resynth_rep["diag_after"]["utility"] >= resynth_rep["diag_before"]["utility"] - 1e-6
                )
            )
            if should_adopt_resynth:
                active = resynth_cand
                resynth_rep["adopted"] = True
                active_profile_file.write_text(
                    json.dumps(active, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
                )
            else:
                resynth_rep["adopted"] = False
            summary["stage3b_e0_resynthesis_hygiene"] = {
                "adopted": resynth_rep["adopted"],
                "before_phrase_count": resynth_rep["before_phrase_count"],
                "after_phrase_count": resynth_rep["after_phrase_count"],
                "dropped_legacy_count": resynth_rep["dropped_legacy_count"],
                "dropped_legacy_phrases": resynth_rep["dropped_legacy_phrases"],
                "gate_a_clean_vs_e0": resynth_rep["gate_a_clean_vs_e0"],
                "gate_a_improved_vs_before": resynth_rep["gate_a_improved_vs_before"],
            }
            summary["stage4_live_daemon_uds_closed_loop"] = run_live_daemon_uds_closed_loop(
                state_dir, active, daemon_bin=daemon_bin
            )

        elif mode == "deploy-shadow":
            if admin_socket is None:
                raise RuntimeError("deploy-shadow requires --admin-socket")
            summary["stage4_shadow_deploy"] = deploy_shadow_profile(admin_socket, active)
        elif mode == "promote":
            if admin_socket is None:
                raise RuntimeError("promote requires --admin-socket")
            summary["stage4_promote"] = promote_active_profile(admin_socket, active)

        summary["cloud_llm_stats"] = cloud_llm.stats()

    post_dis = summarize_metrics(
        run_rust_eval(gate_a_v1, None, enable_rsi=False, eval_bin=eval_bin)
    )
    summary["post_eval_disabled_clean"] = post_dis == e0_gate_a_m
    summary["elapsed_sec"] = round(time.monotonic() - t0, 2)
    summary["accepted_lineage"] = [e["version"] for e in ledger.accepted_lineage()]

    (state_dir / "flywheel_report.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return summary


def main() -> None:
    ap = argparse.ArgumentParser(
        description="Run high-ROI Offline Cloud-Assisted L2 Quality Flywheel"
    )
    ap.add_argument(
        "--mode",
        choices=("audit", "evolve", "resynthesize", "deploy-shadow", "promote", "full-demo"),
        default="full-demo",
    )
    ap.add_argument("--data-dir", type=Path, default=REPO_ROOT / "evaluation" / "rsi_flywheel")
    ap.add_argument("--state-dir", type=Path, default=Path("/tmp/agent_session_rsi_flywheel"))
    ap.add_argument(
        "--eval-bin",
        type=Path,
        default=REPO_ROOT / "target" / "release" / "examples" / "rsi_eval",
    )
    ap.add_argument(
        "--daemon-bin",
        type=Path,
        default=REPO_ROOT / "target" / "release" / "ug-agent-sessiond",
    )
    ap.add_argument("--admin-socket", type=Path, default=None)
    ap.add_argument("--clean-state", action="store_true")
    args = ap.parse_args()
    summary = run_flywheel(
        mode=args.mode,
        data_dir=args.data_dir,
        state_dir=args.state_dir,
        eval_bin=args.eval_bin,
        daemon_bin=args.daemon_bin,
        admin_socket=args.admin_socket,
        clean_state=args.clean_state,
    )
    print(json.dumps(summary, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
