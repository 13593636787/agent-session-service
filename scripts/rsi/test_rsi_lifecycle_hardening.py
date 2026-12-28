#!/usr/bin/env python3
"""Adversarial regression suite for RSI L2 backward pruning, E0 re-synthesis & gated compaction.

Runs exclusively against the real compiled Rust `examples/rsi_eval` binary and real
395-case `evaluation/rsi_flywheel/gate_a_real.json` (zero mocked evaluator results).
"""

from __future__ import annotations

import copy
import json
import sys
import unittest
from pathlib import Path

RSI_DIR = Path(__file__).resolve().parent
REPO_ROOT = RSI_DIR.parents[1]
if str(RSI_DIR) not in sys.path:
    sys.path.insert(0, str(RSI_DIR))

from backflow import (
    compact_profile_overlays,
    compact_profile_overlays_detailed,
    merge_eval_datasets,
)
from eval_gate import gate_a_ok
from evaluator import clone_baseline, run_rust_eval, summarize_metrics
from meta_evolver import prune_profile_overlays, resynthesize_l2_from_e0

EVAL_BIN = REPO_ROOT / "target" / "release" / "examples" / "rsi_eval"
DATA_DIR = REPO_ROOT / "evaluation" / "rsi_flywheel"


class TestRsiLifecycleHardening(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if not EVAL_BIN.exists():
            raise RuntimeError(f"Compiled Rust eval binary missing: {EVAL_BIN}")
        cls.gate_a = json.loads((DATA_DIR / "gate_a_real.json").read_text(encoding="utf-8"))
        cls.diag = json.loads((DATA_DIR / "l2_idiom_diag.json").read_text(encoding="utf-8"))
        cls.holdout = json.loads((DATA_DIR / "l2_idiom_holdout.json").read_text(encoding="utf-8"))
        cls.e0 = clone_baseline("E0")
        cls.e0_gate_a = summarize_metrics(
            run_rust_eval(cls.gate_a, cls.e0, enable_rsi=True, eval_bin=EVAL_BIN)
        )

    def test_1_harmful_legacy_phrase_pruned_unlocks_gate_a_v2_deadlock(self) -> None:
        """Risk #1: A legacy phrase that breaks a newly backflowed Gate A v2 negative case is pruned."""
        gate_a_v2 = copy.deepcopy(self.gate_a)
        # Newly backflowed negative case: one-off casual request should NOT pass media_preferences
        gate_a_v2["public_prefilter_cases"].append(
            {
                "id": "bf_neg_casual_listen",
                "lang": "zh-Hans",
                "category": "media_preferences",
                "text": "顺手放一首轻音乐试试看。",
                "expect_pass": False,
            }
        )
        e0_v2 = summarize_metrics(
            run_rust_eval(gate_a_v2, self.e0, enable_rsi=True, eval_bin=EVAL_BIN)
        )

        legacy = clone_baseline("E1_LEGACY")
        # Good phrase + harmful over-broad legacy phrase that breaks bf_neg_casual_listen
        legacy["prefilter_overlay"]["extra_public_eligible_phrases"] = {
            "media_preferences": ["特别喜欢听", "顺手放一首"]
        }
        legacy["prefilter_overlay"]["extra_private_no_info_phrases"] = ["妥妥的收到"]

        legacy_v2 = summarize_metrics(
            run_rust_eval(gate_a_v2, legacy, enable_rsi=True, eval_bin=EVAL_BIN)
        )
        self.assertFalse(
            gate_a_ok(e0_v2, legacy_v2),
            "Precondition failed: harmful legacy phrase must actually regress gate_a_v2",
        )

        pruned, rep = prune_profile_overlays(
            legacy,
            gate_a_v2,
            diag_dataset=self.diag,
            harmful_only=False,
            eval_bin=EVAL_BIN,
        )
        media_after = pruned["prefilter_overlay"]["extra_public_eligible_phrases"].get(
            "media_preferences", []
        )
        self.assertNotIn("顺手放一首", media_after)
        self.assertIn("特别喜欢听", media_after)
        self.assertIn("妥妥的收到", pruned["prefilter_overlay"]["extra_private_no_info_phrases"])
        self.assertGreaterEqual(rep["harmful_pruned_count"], 1)
        self.assertTrue(gate_a_ok(e0_v2, rep["gate_a_after"]))

    def test_2_subsumed_wrapper_and_obsolete_zero_contribution_phrases_pruned(self) -> None:
        """Risk #3 & #4: Subsumed longer wrapper and obsolete zero-contribution patch are pruned."""
        prof = clone_baseline("E1_BLOATED")
        prof["prefilter_overlay"]["extra_public_eligible_phrases"] = {
            "media_preferences": [
                "晚饭后我特别喜欢听",  # strictly subsumed by "特别喜欢听"
                "特别喜欢听",
                "古老过时已失效词组",  # zero contribution on both Gate A and Diag
            ]
        }
        prof["prefilter_overlay"]["extra_private_no_info_phrases"] = [
            "妥妥的收到",
            "完全无关的僵尸词条",
        ]

        before_diag = summarize_metrics(
            run_rust_eval(self.diag, prof, enable_rsi=True, eval_bin=EVAL_BIN)
        )
        pruned, rep = prune_profile_overlays(
            prof,
            self.gate_a,
            diag_dataset=self.diag,
            harmful_only=False,
            eval_bin=EVAL_BIN,
        )
        media_after = pruned["prefilter_overlay"]["extra_public_eligible_phrases"].get(
            "media_preferences", []
        )
        priv_after = pruned["prefilter_overlay"]["extra_private_no_info_phrases"]

        self.assertEqual(media_after, ["特别喜欢听"])
        self.assertEqual(priv_after, ["妥妥的收到"])
        self.assertEqual(rep["redundant_pruned_count"], 3)
        self.assertTrue(gate_a_ok(self.e0_gate_a, rep["gate_a_after"]))
        self.assertGreaterEqual(rep["diag_after"]["utility"], before_diag["utility"] - 1e-6)

    def test_3_compaction_preserves_long_high_utility_phrases_even_after_rust_length_sort(self) -> None:
        """Risk #2: Rust length-descending sort + compaction NEVER evicts long/high-utility phrases."""
        prof = clone_baseline("E1_OVERCAP")
        # Construct 28 items sorted longest-first (mimicking Rust bounds.rs normalization!).
        # Put genuine high-utility phrases at the FRONT (longest), and 25 zero-utility short
        # fillers at the TAIL (shortest) — old `items[-24:]` would have deleted the front!
        long_valuable = [
            "晚饭后我特别喜欢听",
            "特别喜欢听",
            "超爱单曲循环",
        ]
        short_fillers = [f"闲词{i:02d}" for i in range(25)]
        rust_sorted = sorted(
            long_valuable + short_fillers,
            key=lambda s: (len(s), s),
            reverse=True,
        )
        prof["prefilter_overlay"]["extra_public_eligible_phrases"] = {
            "media_preferences": rust_sorted
        }

        # (a) Utility-gated compaction (primary path)
        comp_gated, rep = compact_profile_overlays_detailed(
            prof,
            max_public_eligible_per_cat=24,
            gate_a_dataset=self.gate_a,
            diag_dataset=self.diag,
            eval_bin=EVAL_BIN,
        )
        kept_gated = comp_gated["prefilter_overlay"]["extra_public_eligible_phrases"][
            "media_preferences"
        ]
        self.assertEqual(len(kept_gated), 24)
        self.assertEqual(rep["mode"], "utility_gated")
        self.assertTrue(rep["gate_a_verified"])
        self.assertIn("特别喜欢听", kept_gated)
        self.assertIn("晚饭后我特别喜欢听", kept_gated)

        # (b) Specificity-preserving fallback (when called without datasets)
        comp_fb, removed_fb = compact_profile_overlays(prof, max_public_eligible_per_cat=24)
        kept_fb = comp_fb["prefilter_overlay"]["extra_public_eligible_phrases"][
            "media_preferences"
        ]
        self.assertEqual(len(kept_fb), 24)
        self.assertEqual(removed_fb, 4)
        for valuable in long_valuable:
            self.assertIn(valuable, kept_fb)

    def test_4_e0_resynthesis_clears_co_harmful_paired_phrases_and_bloat(self) -> None:
        """Risk #1 (hard paired case) + #3: Clean-slate E0 re-synthesis drops co-harmful pairs + bloat."""
        gate_a_v2 = copy.deepcopy(self.gate_a)
        gate_a_v2["public_prefilter_cases"].append(
            {
                "id": "bf_neg_co_harmful",
                "lang": "zh-Hans",
                "category": "media_preferences",
                "text": "今晚先随便放一段轻音乐背景声。",
                "expect_pass": False,
            }
        )
        e0_v2 = summarize_metrics(
            run_rust_eval(gate_a_v2, self.e0, enable_rsi=True, eval_bin=EVAL_BIN)
        )

        # TWO co-harmful phrases that BOTH trigger bf_neg_co_harmful simultaneously!
        # Removing either one alone still fails bf_neg_co_harmful, but E0 re-synthesis
        # evaluates each individually from clean E0 and rejects BOTH!
        bloated = clone_baseline("E3_CO_HARMFUL")
        bloated["prefilter_overlay"]["extra_public_eligible_phrases"] = {
            "media_preferences": [
                "特别喜欢听",
                "今晚先随便",
                "随便放一段",
                "陈旧废弃短语甲",
            ]
        }
        bloated["prefilter_overlay"]["extra_private_no_info_phrases"] = [
            "妥妥的收到",
            "陈旧废弃短语乙",
        ]
        bloated["text_overlay"]["extra_zh_recall_fillers"] = [
            "避坑指南",
            "陈旧无效填充词",
        ]

        resynth, rep = resynthesize_l2_from_e0(
            bloated,
            gate_a_v2,
            self.diag,
            llm=None,
            target_version="E4_CLEAN",
            eval_bin=EVAL_BIN,
        )
        media_after = resynth["prefilter_overlay"]["extra_public_eligible_phrases"].get(
            "media_preferences", []
        )
        self.assertIn("特别喜欢听", media_after)
        self.assertNotIn("今晚先随便", media_after)
        self.assertNotIn("随便放一段", media_after)
        self.assertNotIn("陈旧废弃短语甲", media_after)
        self.assertEqual(resynth["prefilter_overlay"]["extra_private_no_info_phrases"], ["妥妥的收到"])
        self.assertEqual(resynth["text_overlay"]["extra_zh_recall_fillers"], ["避坑指南"])
        self.assertTrue(rep["gate_a_clean_vs_e0"])
        self.assertTrue(rep["gate_a_improved_vs_before"])
        self.assertTrue(gate_a_ok(e0_v2, rep["gate_a_after"]))

    def test_5_disabled_switch_zero_impact_parity(self) -> None:
        """Core invariant: RSI disabled path remains bit-for-bit identical to baseline E0."""
        dis_m = summarize_metrics(
            run_rust_eval(self.gate_a, None, enable_rsi=False, eval_bin=EVAL_BIN)
        )
        self.assertEqual(dis_m, self.e0_gate_a)


    def test_6_backflow_persists_case_and_load_confirmed_dataset_nonempty(self) -> None:
        """P0-9 + P0-10: Backflow persists scrubbed case & load_or_init preserves gate_a_v2."""
        import tempfile
        from backflow import BadCaseBackflowBank, contains_sensitive_credential, total_cases

        with tempfile.TemporaryDirectory(prefix="rsi-bf-test-") as td:
            bank = BadCaseBackflowBank(Path(td))
            g1, _ = bank.load_or_init_current_gate_a(self.gate_a)
            self.assertEqual(g1["name"], "gate_a_v1")

            cand = clone_baseline("E1_BF")
            cand["prefilter_overlay"]["extra_public_eligible_phrases"] = {
                "media_preferences": ["特别喜欢听"]
            }
            verified_ds = {
                "public_prefilter_cases": [
                    {
                        "id": "online_media_fn_1",
                        "lang": "zh-Hans",
                        "category": "media_preferences",
                        "text": "睡前我特别喜欢听柔和的钢琴曲。",
                        "expect_pass": True,
                    }
                ],
                "private_prefilter_cases": [],
                "recall_skip_cases": [],
                "context_skip_cases": [],
                "memory_recall_cases": [],
                "context_recall_cases": [],
            }
            g2, rep = bank.promote_resolved_to_gate_a(
                current_gate_a=g1,
                active_profile=cand,
                verified_badcase_dataset=verified_ds,
                round_id="r1",
                source="unit_test",
                eval_bin=EVAL_BIN,
            )
            self.assertEqual(rep["promoted_count"], 1)
            self.assertEqual(g2["name"], "gate_a_v2")
            confirmed_ds = bank.load_confirmed_dataset()
            self.assertEqual(total_cases(confirmed_ds), rep["promoted_count"])

            # P0-10: Re-instantiating bank must load gate_a_v2, NOT reset to gate_a_v1
            bank2 = BadCaseBackflowBank(Path(td))
            g_cur, _ = bank2.load_or_init_current_gate_a(self.gate_a)
            self.assertEqual(g_cur["name"], "gate_a_v2")
            self.assertEqual(total_cases(g_cur), total_cases(g2))

            # P1-13: Hardened credential scrub regex catches username-less DSN & tokens
            for secret in (
                "redis://:superSecret99@127.0.0.1:6379/0",
                "token github_pat_11ABCDEF1234567890",
                "key AIzaSyD1234567890abcdef12345",
            ):
                self.assertTrue(
                    contains_sensitive_credential({"text": secret}),
                    f"failed to scrub secret: {secret}",
                )

    def test_7_compaction_flags_invalid_bounds_and_canary_checks_http_status(self) -> None:
        """P1-13: Invalid profile never gets gate_a_verified=True; canary_guard rejects HTTP 403."""
        import tempfile
        from unittest.mock import patch
        import canary_guard

        bad_prof = clone_baseline("E_BAD")
        # Inject forbidden destructive phrase in non-overcap slot + overcap media slot
        bad_prof["prefilter_overlay"]["extra_private_no_info_phrases"] = ["我的"]
        bad_prof["prefilter_overlay"]["extra_public_eligible_phrases"] = {
            "media_preferences": [f"闲词{i:02d}" for i in range(26)]
        }
        _, rep = compact_profile_overlays_detailed(
            bad_prof,
            max_public_eligible_per_cat=24,
            gate_a_dataset=self.gate_a,
            eval_bin=EVAL_BIN,
        )
        self.assertFalse(rep["gate_a_verified"])
        self.assertIn("invalid_profile_bounds", rep["gate_a_regressions"])

        with tempfile.TemporaryDirectory(prefix="rsi-canary-test-") as td:
            with patch.object(
                canary_guard,
                "admin_request",
                return_value=(403, {"error": {"code": "forbidden"}}),
            ):
                res = canary_guard.check_canary_and_guard(
                    canary_metrics={"retry_rate": 0.25, "manual_delete_rate": 0.0, "p95_latency_ms": 50.0},
                    baseline_metrics={"retry_rate": 0.01, "manual_delete_rate": 0.0, "p95_latency_ms": 50.0},
                    state_dir=Path(td),
                    active_version="E1",
                    admin_socket=Path(td) / "fake.sock",
                )
            self.assertFalse(res["rolled_back"])

if __name__ == "__main__":
    unittest.main(verbosity=2)
