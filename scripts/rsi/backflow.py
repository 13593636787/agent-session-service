#!/usr/bin/env python3
"""Hardened Confirmed Bad-Case Backflow & Monotonic Gate A Governance Engine.

Strictly isolated inside `state_dir/backflow/` (NEVER mutates repository `evaluation/`!).
Fixes all long-horizon governance risks identified in adversarial review:
  1. Input-only fingerprinting (`input_fingerprint` excludes labels) so contradictory
     labels for the same input are explicitly detected & rejected (`contradictions_blocked`).
  2. Recursive deep credential scrubbing scanning ALL nested fields (`entries`, `cur_turns`,
     `ctx_turns`, `existing_memories`, plus bare secrets `sk-`/`ghp_`/`AKIA`/`Bearer`/JWT).
  3. Staging queue (`pending_review.jsonl`) separating unverified online Judge candidates
     from verified promotions into `gate_a_v{N}.json`.
  4. Rolling capacity cap (`max_backflow_per_suite`) preventing unbounded quadratic bloat.
  5. Overlay compaction (`compact_profile_overlays`) preventing 64-item deadlock.
"""

from __future__ import annotations

import copy
import hashlib
import json
import os
import re
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

from evaluator import run_rust_eval, run_rust_eval_batch, summarize_metrics

SUITE_KEYS = (
    "public_prefilter_cases",
    "private_prefilter_cases",
    "recall_skip_cases",
    "context_skip_cases",
    "memory_recall_cases",
    "context_recall_cases",
)

RESULT_KEY_BY_SUITE = {
    "public_prefilter_cases": "public_prefilter",
    "private_prefilter_cases": "private_prefilter",
    "recall_skip_cases": "recall_skip",
    "context_skip_cases": "context_skip",
    "memory_recall_cases": "memory_recall",
    "context_recall_cases": "context_recall",
}

CREDENTIAL_SCRUB_RE = re.compile(
    r"(密码|口令|验证码|pin码|银行卡|密钥|秘钥|私钥|令牌|password|passcode|passwort|"
    r"mot\s+de\s+passe|contrase[nñ]a|\b(?:otp|wlan|clave|chiave|cl[ée]|codice)\b|"
    r"api[_ -]?key|secret[_ -]?key|bearer\s+\S+|basic\s+[A-Za-z0-9+/=]{8,}|private\s+key|"
    r"[a-z][a-z0-9+.-]*://[^/\s:@]*:[^/\s@]+@|"
    r"sk[-_](?:live_|test_)?[a-z0-9_-]{4,}|pk-lf-[a-z0-9_-]{4,}|"
    r"gh[posur]_[a-z0-9]{6,}|github_pat_[a-z0-9_]{8,}|xox[baprs]-[a-z0-9-]{6,}|"
    r"AIza[0-9A-Za-z_-]{16,}|(?:AKIA|ASIA)[0-9A-Z]{8,}|"
    r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})",
    re.IGNORECASE,
)


def _iter_strings(obj: Any) -> List[str]:
    out: List[str] = []
    if isinstance(obj, str):
        out.append(obj)
    elif isinstance(obj, dict):
        for k, v in obj.items():
            if isinstance(k, str):
                out.append(k)
            out.extend(_iter_strings(v))
    elif isinstance(obj, (list, tuple)):
        for v in obj:
            out.extend(_iter_strings(v))
    return out


def contains_sensitive_credential(case: Any) -> bool:
    """Recursively scan ALL string fields (including nested entries/turns/memories and keys)."""
    for s in _iter_strings(case):
        if CREDENTIAL_SCRUB_RE.search(s):
            return True
    return False


def input_fingerprint(suite_key: str, case: Dict[str, Any]) -> str:
    """Hash ONLY canonical input (excluding expected labels!) to catch contradictions."""
    core: Dict[str, Any] = {
        "suite": suite_key,
        "lang": str(case.get("lang", "")).strip().lower(),
        "text": str(case.get("text", "")).strip(),
        "query": str(case.get("query", case.get("raw_query", ""))).strip(),
        "context_query": str(case.get("context_query") or "").strip(),
    }
    if suite_key == "memory_recall_cases":
        core["entries"] = [
            {
                "id": str(e.get("id", "")),
                "text": str(e.get("text", "")).strip(),
                "recall_triggers": sorted(str(t).strip() for t in (e.get("recall_triggers") or [])),
            }
            for e in (case.get("entries") or [])
            if isinstance(e, dict)
        ]
    elif suite_key == "context_recall_cases":
        for fld in ("cur_turns", "ctx_turns"):
            core[fld] = [
                {
                    "turn_id": str(t.get("turn_id", "")),
                    "messages": [
                        (str(m.get("role", "")), str(m.get("content", "")).strip())
                        for m in (t.get("messages") or [])
                        if isinstance(m, dict)
                    ],
                }
                for t in (case.get(fld) or [])
                if isinstance(t, dict)
            ]
    raw = json.dumps(core, ensure_ascii=False, sort_keys=True)
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()[:16]


def expected_signature(case: Dict[str, Any]) -> str:
    core = {
        "expect_pass": case.get("expect_pass"),
        "category": case.get("category"),
        "expect_ids": sorted(case.get("expect_ids") or []),
        "forbid_ids": sorted(case.get("forbid_ids") or []),
        "expect_turn_ids": sorted(case.get("expect_turn_ids") or []),
        "forbid_turn_ids": sorted(case.get("forbid_turn_ids") or []),
        "expect_branches": sorted(case.get("expect_branches") or []),
    }
    return hashlib.sha256(
        json.dumps(core, ensure_ascii=False, sort_keys=True).encode("utf-8")
    ).hexdigest()[:12]


def dataset_counts(dataset: Dict[str, Any]) -> Dict[str, int]:
    return {k: len(dataset.get(k, [])) for k in SUITE_KEYS}


def total_cases(dataset: Dict[str, Any]) -> int:
    return sum(len(dataset.get(k, [])) for k in SUITE_KEYS)


_LIST_OVERLAY_SPECS = (
    (
        "text_overlay",
        (
            "extra_zh_recall_fillers",
            "extra_latin_recall_fillers",
            "extra_latin_recall_filler_words",
            "extra_zh_phrase_stops",
            "extra_latin_stops",
        ),
    ),
    (
        "prefilter_overlay",
        (
            "extra_private_noise_phrases",
            "extra_private_no_info_phrases",
            "extra_private_no_recall_phrases",
            "extra_private_durable_phrases",
            "extra_public_temporary_phrases",
        ),
    ),
)

_GATE_A_KEYS = (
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


def _count_cred_failures(raw_eval: Dict[str, Any]) -> int:
    count = 0
    for suite in ("public_prefilter", "private_prefilter"):
        for d in (raw_eval.get(suite) or {}).get("details") or []:
            if str(d.get("id", "")).startswith("cred_") and not d.get("ok", True):
                count += 1
    return count


def _dedup_preserve(vals: List[Any]) -> List[str]:
    seen: Set[str] = set()
    out: List[str] = []
    for v in vals or []:
        s = str(v).strip()
        key = s.lower()
        if s and key not in seen:
            seen.add(key)
            out.append(s)
    return out


def _specificity_truncate(items: List[str], cap: int) -> Tuple[List[str], List[str]]:
    """Keep the `cap` most specific (longest) phrases; evict shortest/riskiest first.

    Safe regardless of whether `items` is in append order or Rust `bounds.rs`
    length-descending order (never drops longest phrases like naive `items[-cap:]`).
    """
    if len(items) <= cap:
        return list(items), []
    ranked = sorted(
        enumerate(items),
        key=lambda iv: (len(iv[1]), iv[0]),
        reverse=True,
    )
    keep_indices = {idx for idx, _ in ranked[:cap]}
    kept = [p for idx, p in enumerate(items) if idx in keep_indices]
    evicted = [p for idx, p in enumerate(items) if idx not in keep_indices]
    return kept, evicted


def _get_slot_list(
    profile: Dict[str, Any], section: str, field: str, category: Optional[str] = None
) -> List[str]:
    sec = profile.get(section) or {}
    if category is not None:
        return list((sec.get(field) or {}).get(category) or [])
    return list(sec.get(field) or [])


def _set_slot_list(
    profile: Dict[str, Any],
    section: str,
    field: str,
    values: List[str],
    category: Optional[str] = None,
) -> None:
    sec = profile.setdefault(section, {})
    if category is not None:
        cat_map = sec.setdefault(field, {})
        if values:
            cat_map[category] = values
        else:
            cat_map.pop(category, None)
    else:
        sec[field] = values


def _all_overlay_slots(
    profile: Dict[str, Any],
    max_per_list: int,
    max_public_eligible_per_cat: int,
) -> List[Tuple[str, str, Optional[str], int]]:
    slots: List[Tuple[str, str, Optional[str], int]] = []
    for section, fields in _LIST_OVERLAY_SPECS:
        for f in fields:
            slots.append((section, f, None, max_per_list))
    pub_elig = (profile.get("prefilter_overlay") or {}).get("extra_public_eligible_phrases")
    if isinstance(pub_elig, dict):
        for cat in sorted(pub_elig.keys()):
            slots.append(
                ("prefilter_overlay", "extra_public_eligible_phrases", str(cat), max_public_eligible_per_cat)
            )
    return slots


def compact_profile_overlays_detailed(
    profile: Dict[str, Any],
    max_per_list: int = 48,
    max_public_eligible_per_cat: int = 24,
    *,
    gate_a_dataset: Optional[Dict[str, Any]] = None,
    diag_dataset: Optional[Dict[str, Any]] = None,
    eval_bin: Optional[Path] = None,
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Deduplicate and enforce overlay capacity using marginal-utility eviction + Gate A guard.

    Fixes the length-sort vs tail-slice (`items[-cap:]`) conflict with Rust `bounds.rs`:
      - When `gate_a_dataset` is supplied, every over-capacity eviction is chosen by
        real compiled Rust `examples/rsi_eval` leave-one-out marginal contribution
        (never evicting Gate A protective or high-utility long phrases before low/zero
        contribution short phrases), and verified against Gate A non-regression.
      - When called without datasets, falls back to specificity-preserving truncation
        (keeps longest/safest phrases instead of naive tail slicing).
    """
    out = copy.deepcopy(profile)
    evicted_entries: List[Dict[str, Any]] = []
    dedup_removed = 0

    for section, field, cat, _ in _all_overlay_slots(out, max_per_list, max_public_eligible_per_cat):
        raw_items = _get_slot_list(out, section, field, cat)
        deduped = _dedup_preserve(raw_items)
        dedup_removed += max(0, len(raw_items) - len(deduped))
        _set_slot_list(out, section, field, deduped, cat)

    over_slots = [
        slot
        for slot in _all_overlay_slots(out, max_per_list, max_public_eligible_per_cat)
        if len(_get_slot_list(out, slot[0], slot[1], slot[2])) > slot[3]
    ]

    if not over_slots:
        return out, {
            "mode": "utility_gated" if gate_a_dataset is not None else "specificity_fallback",
            "removed_count": dedup_removed,
            "dedup_removed": dedup_removed,
            "evicted_count": 0,
            "evicted_entries": [],
            "gate_a_verified": True,
            "gate_a_regressions": [],
        }

    if gate_a_dataset is None:
        for section, field, cat, cap in over_slots:
            items = _get_slot_list(out, section, field, cat)
            kept, dropped = _specificity_truncate(items, cap)
            _set_slot_list(out, section, field, kept, cat)
            slot_label = f"{field}.{cat}" if cat is not None else field
            for p in dropped:
                evicted_entries.append(
                    {"slot": slot_label, "phrase": p, "reason": "specificity_cap_eviction"}
                )
        total_removed = dedup_removed + len(evicted_entries)
        return out, {
            "mode": "specificity_fallback",
            "removed_count": total_removed,
            "dedup_removed": dedup_removed,
            "evicted_count": len(evicted_entries),
            "evicted_entries": evicted_entries,
            "gate_a_verified": None,
            "gate_a_regressions": [],
        }

    # Bring any slot exceeding Rust bounds.rs hard caps (64 / 32) down to valid range
    # via specificity-preserving truncation BEFORE invoking Rust rsi_eval.
    for section, field, cat, _cap in over_slots:
        rust_hard_cap = 32 if field == "extra_public_eligible_phrases" else 64
        items = _get_slot_list(out, section, field, cat)
        if len(items) > rust_hard_cap:
            kept, dropped = _specificity_truncate(items, rust_hard_cap)
            _set_slot_list(out, section, field, kept, cat)
            slot_label = f"{field}.{cat}" if cat is not None else field
            for p in dropped:
                evicted_entries.append(
                    {"slot": slot_label, "phrase": p, "reason": "rust_hard_cap_specificity_trim"}
                )

    # Utility-gated iterative leave-one-out eviction using compiled Rust rsi_eval
    pre_a_raw = run_rust_eval(
        gate_a_dataset, out, enable_rsi=True, include_details=True, eval_bin=eval_bin
    )
    pre_a_m = summarize_metrics(pre_a_raw)
    pre_cred = _count_cred_failures(pre_a_raw)
    cur_a_m = dict(pre_a_m)
    cur_cred = pre_cred
    cur_d_m = (
        summarize_metrics(run_rust_eval(diag_dataset, out, enable_rsi=True, eval_bin=eval_bin))
        if diag_dataset is not None
        else None
    )

    for section, field, cat, cap in over_slots:
        slot_label = f"{field}.{cat}" if cat is not None else field
        while True:
            items = _get_slot_list(out, section, field, cat)
            if len(items) <= cap:
                break
            cands: List[Dict[str, Any]] = []
            for idx in range(len(items)):
                cand = copy.deepcopy(out)
                cand["version"] = f"cmp_{idx}"
                next_items = [p for j, p in enumerate(items) if j != idx]
                _set_slot_list(cand, section, field, next_items, cat)
                cands.append(cand)
            a_batch = run_rust_eval_batch(
                gate_a_dataset, cands, include_details=True, eval_bin=eval_bin
            )
            d_batch = (
                run_rust_eval_batch(diag_dataset, cands, eval_bin=eval_bin)
                if diag_dataset is not None
                else [None] * len(cands)
            )

            scored: List[Tuple[Tuple[Any, ...], int, Dict[str, Any], Dict[str, float], int, Optional[Dict[str, float]]]] = []
            for idx, (phrase, cand, raw_a, raw_d) in enumerate(zip(items, cands, a_batch, d_batch)):
                am = summarize_metrics(raw_a)
                cred = _count_cred_failures(raw_a)
                dm = summarize_metrics(raw_d) if raw_d is not None else None
                cred_worse = max(0, cred - cur_cred)
                gate_a_reg_cnt = sum(
                    1 for k in _GATE_A_KEYS if am.get(k, 0.0) < pre_a_m.get(k, 0.0) - 1e-6
                )
                gate_a_loss = round(cur_a_m["utility"] - am["utility"], 6)
                diag_loss = (
                    round(cur_d_m["utility"] - dm["utility"], 6)
                    if (cur_d_m is not None and dm is not None)
                    else 0.0
                )
                # Lower score tuple = better candidate to evict first:
                # 1. Never break credentials or Gate A non-regression
                # 2. Prefer evicting phrases whose removal improves/preserves Gate A
                # 3. Prefer evicting phrases with 0/smallest marginal diag contribution
                # 4. Tie-breaker: evict SHORTER/riskier phrases first, KEEP longest/safest!
                evict_key = (
                    0 if raw_a.get("valid", True) else 1,
                    cred_worse,
                    gate_a_reg_cnt,
                    gate_a_loss,
                    diag_loss,
                    len(phrase),
                    phrase,
                )
                scored.append((evict_key, idx, cand, am, cred, dm))
            scored.sort(key=lambda x: x[0])
            best_key, best_idx, best_cand, best_am, best_cred, best_dm = scored[0]
            dropped_phrase = items[best_idx]
            best_cand["version"] = out.get("version", "E0")
            out = best_cand
            cur_a_m = best_am
            cur_cred = best_cred
            if best_dm is not None:
                cur_d_m = best_dm
            evicted_entries.append(
                {
                    "slot": slot_label,
                    "phrase": dropped_phrase,
                    "reason": "utility_gated_cap_eviction",
                    "gate_a_loss": best_key[3],
                    "diag_loss": best_key[4],
                }
            )

    regressions: List[str] = []
    if pre_a_raw.get("valid") is False or cur_a_m.get("valid", 0.0) < 0.5:
        regressions.append("invalid_profile_bounds")
    if cur_cred > pre_cred or cur_cred > 0:
        regressions.append(f"credential_safety_breach:{cur_cred}")
    for k in _GATE_A_KEYS:
        if cur_a_m.get(k, 0.0) < pre_a_m.get(k, 0.0) - 1e-6:
            regressions.append(f"{k}:{pre_a_m[k]:.4f}->{cur_a_m[k]:.4f}")

    total_removed = dedup_removed + len(evicted_entries)
    return out, {
        "mode": "utility_gated",
        "removed_count": total_removed,
        "dedup_removed": dedup_removed,
        "evicted_count": len(evicted_entries),
        "evicted_entries": evicted_entries,
        "gate_a_verified": len(regressions) == 0,
        "gate_a_regressions": regressions,
    }


def compact_profile_overlays(
    profile: Dict[str, Any],
    max_per_list: int = 48,
    max_public_eligible_per_cat: int = 24,
    *,
    gate_a_dataset: Optional[Dict[str, Any]] = None,
    diag_dataset: Optional[Dict[str, Any]] = None,
    eval_bin: Optional[Path] = None,
) -> Tuple[Dict[str, Any], int]:
    """Compact overlay lists safely (utility-gated when datasets provided, specificity-safe otherwise)."""
    compacted, report = compact_profile_overlays_detailed(
        profile,
        max_per_list=max_per_list,
        max_public_eligible_per_cat=max_public_eligible_per_cat,
        gate_a_dataset=gate_a_dataset,
        diag_dataset=diag_dataset,
        eval_bin=eval_bin,
    )
    return compacted, int(report["removed_count"])


def merge_eval_datasets(
    primary: Dict[str, Any],
    secondary: Optional[Dict[str, Any]],
    *,
    name: str = "merged_dataset",
) -> Dict[str, Any]:
    """Deduplicated union of two evaluation datasets (keyed by input_fingerprint)."""
    merged: Dict[str, Any] = {"name": name}
    for suite in SUITE_KEYS:
        seen_fp: Set[str] = set()
        combined: List[Dict[str, Any]] = []
        for src in (primary, secondary or {}):
            for case in src.get(suite) or []:
                fp = input_fingerprint(suite, case)
                if fp not in seen_fp:
                    seen_fp.add(fp)
                    combined.append(copy.deepcopy(case))
        merged[suite] = combined
    return merged


class BadCaseBackflowBank:
    """Isolated monotonic Gate A & pending-review backflow manager under state_dir/backflow/."""

    def __init__(self, state_dir: Path, max_backflow_per_suite: int = 80) -> None:
        self.backflow_dir = Path(state_dir) / "backflow"
        self.backflow_dir.mkdir(parents=True, exist_ok=True)
        try:
            os.chmod(self.backflow_dir, 0o700)
        except OSError:
            pass
        self.pending_path = self.backflow_dir / "pending_review.jsonl"
        self.confirmed_path = self.backflow_dir / "confirmed_badcases.jsonl"
        self.l3_confirmed_path = self.backflow_dir / "confirmed_l3_badcases.jsonl"
        self.manifest_path = self.backflow_dir / "manifest.json"
        self.max_backflow_per_suite = max_backflow_per_suite
        self.version_num = 1
        self._manifest: Dict[str, Any] = {
            "current_gate_a_version": "gate_a_v1",
            "isolated_backflow_dir": str(self.backflow_dir),
            "max_backflow_per_suite": max_backflow_per_suite,
            "history": [],
            "pending_review_count": 0,
            "l3_backflow_count": 0,
        }
        if self.manifest_path.exists():
            try:
                loaded = json.loads(self.manifest_path.read_text(encoding="utf-8"))
                if isinstance(loaded, dict):
                    self._manifest.update(loaded)
                    cur_ver = str(loaded.get("current_gate_a_version", "gate_a_v1"))
                    m = re.search(r"gate_a_v(\d+)$", cur_ver)
                    if m:
                        self.version_num = max(1, int(m.group(1)))
            except Exception:
                pass

    def load_or_init_current_gate_a(
        self, base_gate_a: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], Path]:
        cur_ver = str(self._manifest.get("current_gate_a_version", "gate_a_v1"))
        cur_path = self.backflow_dir / f"{cur_ver}.json"
        if cur_path.exists():
            loaded = json.loads(cur_path.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                return loaded, cur_path
        return self.init_gate_a_v1(base_gate_a)

    def init_gate_a_v1(self, base_gate_a: Dict[str, Any]) -> Tuple[Dict[str, Any], Path]:
        gate_a = copy.deepcopy(base_gate_a)
        gate_a["name"] = "gate_a_v1"
        out_path = self.backflow_dir / "gate_a_v1.json"
        out_path.write_text(
            json.dumps(gate_a, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        self._manifest["history"].append(
            {
                "version": "gate_a_v1",
                "round_id": "init",
                "added_count": 0,
                "contradictions_blocked": 0,
                "scrubbed_credentials": 0,
                "total_cases": total_cases(gate_a),
                "counts": dataset_counts(gate_a),
                "path": str(out_path),
            }
        )
        self._save_manifest()
        return gate_a, out_path

    def _save_manifest(self) -> None:
        self.manifest_path.write_text(
            json.dumps(self._manifest, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )

    def stage_unverified_judge_candidates(
        self,
        judge_records: List[Dict[str, Any]],
        *,
        round_id: str,
    ) -> Dict[str, Any]:
        """Stage raw LLM-Judge detections in pending_review.jsonl (NEVER directly into Gate A)."""
        staged = 0
        scrubbed = 0
        now_ms = int(time.time() * 1000)
        with self.pending_path.open("a", encoding="utf-8") as fh:
            for rec in judge_records:
                if contains_sensitive_credential(rec):
                    scrubbed += 1
                    continue
                row = {
                    "ts_ms": now_ms,
                    "round_id": round_id,
                    "status": "pending_verification",
                    "id": rec.get("id"),
                    "track": rec.get("track"),
                    "verdict": rec.get("verdict"),
                }
                fh.write(json.dumps(row, ensure_ascii=False) + "\n")
                staged += 1
        self._manifest["pending_review_count"] = int(self._manifest.get("pending_review_count", 0)) + staged
        self._save_manifest()
        return {
            "round_id": round_id,
            "staged_for_review": staged,
            "scrubbed_credentials": scrubbed,
            "path": str(self.pending_path),
        }

    def _existing_index(self, dataset: Dict[str, Any]) -> Tuple[Dict[str, str], Set[str]]:
        fp_to_exp: Dict[str, str] = {}
        ids: Set[str] = set()
        for sk in SUITE_KEYS:
            for c in dataset.get(sk, []):
                fp_to_exp[input_fingerprint(sk, c)] = expected_signature(c)
                if c.get("id"):
                    ids.add(str(c["id"]))
        return fp_to_exp, ids

    def load_confirmed_dataset(self, name: str = "confirmed_badcases_dataset") -> Dict[str, Any]:
        """Load all verified, credential-scrubbed backflowed cases as an eval dataset."""
        ds: Dict[str, Any] = {"name": name}
        for suite in SUITE_KEYS:
            ds[suite] = []
        if not self.confirmed_path.exists():
            return ds
        seen_fp: Dict[str, Set[str]] = {s: set() for s in SUITE_KEYS}
        for line in self.confirmed_path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                rec = json.loads(line)
            except Exception:
                continue
            suite = str(rec.get("suite", ""))
            case = rec.get("case")
            if suite not in seen_fp or not isinstance(case, dict):
                continue
            if contains_sensitive_credential(case):
                continue
            fp = input_fingerprint(suite, case)
            if fp not in seen_fp[suite]:
                seen_fp[suite].add(fp)
                ds[suite].append(case)
        # Fallback for legacy confirmed_badcases.jsonl written before `"case"` persistence:
        # recover backflow-tagged cases from the latest gate_a_v{N}.json.
        cur_ver = str(self._manifest.get("current_gate_a_version", "gate_a_v1"))
        cur_gate_path = self.backflow_dir / f"{cur_ver}.json"
        if cur_gate_path.exists():
            try:
                cur_gate = json.loads(cur_gate_path.read_text(encoding="utf-8"))
                for suite in SUITE_KEYS:
                    for case in cur_gate.get(suite) or []:
                        if not isinstance(case, dict) or not case.get("backflow_round"):
                            continue
                        if contains_sensitive_credential(case):
                            continue
                        fp = input_fingerprint(suite, case)
                        if fp not in seen_fp[suite]:
                            seen_fp[suite].add(fp)
                            ds[suite].append(case)
            except Exception:
                pass
        return ds

    def extract_failed_cases_dataset(
        self,
        dataset: Dict[str, Any],
        before_profile: Dict[str, Any],
        *,
        eval_bin: Optional[Path] = None,
    ) -> Dict[str, Any]:
        raw = run_rust_eval(
            dataset, before_profile, enable_rsi=True, include_details=True, eval_bin=eval_bin
        )
        out: Dict[str, Any] = {"name": f"failed_under_{before_profile.get('version', 'unknown')}"}
        for sk in SUITE_KEYS:
            rk = RESULT_KEY_BY_SUITE[sk]
            failed_ids = {
                str(d["id"]) for d in raw[rk]["details"] if not d.get("ok", False)
            }
            out[sk] = [c for c in dataset.get(sk, []) if str(c.get("id")) in failed_ids]
        return out

    def promote_resolved_to_gate_a(
        self,
        *,
        current_gate_a: Dict[str, Any],
        active_profile: Dict[str, Any],
        verified_badcase_dataset: Dict[str, Any],
        round_id: str,
        source: str = "verified_holdout_backflow",
        eval_bin: Optional[Path] = None,
    ) -> Tuple[Dict[str, Any], Dict[str, Any]]:
        """Promote ONLY verified-resolved, credential-clean, non-contradictory cases into Gate_A_v{N}."""
        after_raw = run_rust_eval(
            verified_badcase_dataset,
            active_profile,
            enable_rsi=True,
            include_details=True,
            eval_bin=eval_bin,
        )

        next_gate_a = copy.deepcopy(current_gate_a)
        fp_to_exp, existing_ids = self._existing_index(next_gate_a)

        promoted_records: List[Dict[str, Any]] = []
        added_by_suite: Dict[str, int] = {k: 0 for k in SUITE_KEYS}
        scrubbed_cred_count = 0
        duplicate_count = 0
        contradiction_count = 0
        still_unresolved_count = 0
        cap_evicted_count = 0
        now_ms = int(time.time() * 1000)

        for sk in SUITE_KEYS:
            rk = RESULT_KEY_BY_SUITE[sk]
            passed_ids = {
                str(d["id"]) for d in after_raw[rk]["details"] if d.get("ok", False)
            }
            for case in verified_badcase_dataset.get(sk, []):
                cid = str(case.get("id", ""))
                if contains_sensitive_credential(case):
                    scrubbed_cred_count += 1
                    continue
                fp = input_fingerprint(sk, case)
                exp_sig = expected_signature(case)
                if fp in fp_to_exp:
                    if fp_to_exp[fp] != exp_sig:
                        contradiction_count += 1
                    else:
                        duplicate_count += 1
                    continue
                if cid not in passed_ids:
                    still_unresolved_count += 1
                    continue
                new_id = f"bf_{round_id}_{cid}"
                if cid in existing_ids or new_id in existing_ids:
                    duplicate_count += 1
                    continue

                # Rolling cap on backflowed cases (NEVER evicts original base Gate A cases!)
                suite_list = next_gate_a.setdefault(sk, [])
                bf_indices = [i for i, item in enumerate(suite_list) if item.get("backflow_round")]
                if len(bf_indices) >= self.max_backflow_per_suite:
                    suite_list.pop(bf_indices[0])
                    cap_evicted_count += 1

                promoted_case = copy.deepcopy(case)
                promoted_case["id"] = new_id
                promoted_case["backflow_origin_id"] = cid
                promoted_case["backflow_round"] = round_id
                suite_list.append(promoted_case)
                fp_to_exp[fp] = exp_sig
                existing_ids.add(new_id)
                added_by_suite[sk] += 1
                promoted_records.append(
                    {
                        "ts_ms": now_ms,
                        "round_id": round_id,
                        "source": source,
                        "resolved_by_version": active_profile.get("version"),
                        "suite": sk,
                        "origin_id": cid,
                        "gate_a_id": new_id,
                        "input_fingerprint": fp,
                        "expected_signature": exp_sig,
                        "case": promoted_case,
                    }
                )

        if promoted_records:
            with self.confirmed_path.open("a", encoding="utf-8") as fh:
                for rec in promoted_records:
                    fh.write(json.dumps(rec, ensure_ascii=False) + "\n")

        self.version_num += 1
        next_ver = f"gate_a_v{self.version_num}"
        next_gate_a["name"] = next_ver
        out_path = self.backflow_dir / f"{next_ver}.json"
        out_path.write_text(
            json.dumps(next_gate_a, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )

        report = {
            "prev_gate_a_version": current_gate_a.get("name", "gate_a_v1"),
            "next_gate_a_version": next_ver,
            "round_id": round_id,
            "resolved_by_version": active_profile.get("version"),
            "prev_total_cases": total_cases(current_gate_a),
            "next_total_cases": total_cases(next_gate_a),
            "promoted_count": len(promoted_records),
            "added_by_suite": added_by_suite,
            "still_unresolved_count": still_unresolved_count,
            "scrubbed_credentials": scrubbed_cred_count,
            "contradictions_blocked": contradiction_count,
            "skipped_duplicates": duplicate_count,
            "cap_evicted_oldest_backflow": cap_evicted_count,
            "gate_a_path": str(out_path),
        }
        self._manifest["current_gate_a_version"] = next_ver
        self._manifest["history"].append(
            {
                "version": next_ver,
                "round_id": round_id,
                "added_count": len(promoted_records),
                "contradictions_blocked": contradiction_count,
                "scrubbed_credentials": scrubbed_cred_count,
                "total_cases": total_cases(next_gate_a),
                "counts": dataset_counts(next_gate_a),
                "path": str(out_path),
            }
        )
        self._save_manifest()
        return next_gate_a, report
