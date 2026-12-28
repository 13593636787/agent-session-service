#!/usr/bin/env python3
"""Exact statistical tests & anti-leakage audits for RSI evaluations.

Provides:
  - wilson_ci(k, n): Exact 95% Wilson score confidence interval.
  - mcnemar_exact_p(e0_only, cand_only): Exact two-sided McNemar binomial p-value.
  - check_disjoint_ids(sets_by_name): Fails if any case ID overlaps across splits.
  - audit_text_leakage(prompt_text, holdout_texts): Checks for leaked n-grams.
"""

from __future__ import annotations

import math
import re
from typing import Dict, Iterable, List, Set, Tuple

CJK_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")


def wilson_ci(k: int, n: int, z: float = 1.959963984540054) -> Tuple[float, float]:
    if n <= 0:
        return (0.0, 1.0)
    p = k / n
    z2 = z * z
    denom = 1.0 + z2 / n
    center = (p + z2 / (2.0 * n)) / denom
    margin = (z * math.sqrt((p * (1.0 - p) + z2 / (4.0 * n)) / n)) / denom
    return (round(max(0.0, center - margin), 4), round(min(1.0, center + margin), 4))


def mcnemar_exact_p(e0_only_pass: int, cand_only_pass: int) -> float:
    """Exact two-sided binomial McNemar p-value on discordant pairs (b, c)."""
    b = max(0, int(e0_only_pass))
    c = max(0, int(cand_only_pass))
    n = b + c
    if n == 0:
        return 1.0
    m = min(b, c)
    tail = sum(math.comb(n, i) for i in range(0, m + 1)) * (0.5**n)
    return round(min(1.0, 2.0 * tail), 6)


def paired_outcome_stats(e0_flags: List[bool], cand_flags: List[bool]) -> Dict[str, object]:
    assert len(e0_flags) == len(cand_flags)
    n = len(e0_flags)
    both_pass = sum(1 for a, b in zip(e0_flags, cand_flags) if a and b)
    e0_only = sum(1 for a, b in zip(e0_flags, cand_flags) if a and not b)
    cand_only = sum(1 for a, b in zip(e0_flags, cand_flags) if (not a) and b)
    both_fail = sum(1 for a, b in zip(e0_flags, cand_flags) if (not a) and (not b))
    e0_pass = both_pass + e0_only
    cand_pass = both_pass + cand_only
    p_val = mcnemar_exact_p(e0_only, cand_only)
    return {
        "n": n,
        "e0_pass": e0_pass,
        "cand_pass": cand_pass,
        "e0_rate": round(e0_pass / n, 4) if n else 1.0,
        "cand_rate": round(cand_pass / n, 4) if n else 1.0,
        "e0_wilson_95ci": list(wilson_ci(e0_pass, n)),
        "cand_wilson_95ci": list(wilson_ci(cand_pass, n)),
        "both_pass": both_pass,
        "e0_only_pass": e0_only,
        "cand_only_pass": cand_only,
        "both_fail": both_fail,
        "mcnemar_exact_two_sided_p": p_val,
        "statistically_significant_p05": bool(p_val < 0.05 and cand_only > e0_only),
    }


def check_disjoint_ids(splits: Dict[str, Iterable[str]]) -> Dict[str, List[str]]:
    seen: Dict[str, Set[str]] = {k: set(v) for k, v in splits.items()}
    overlaps: Dict[str, List[str]] = {}
    names = list(seen.keys())
    for i in range(len(names)):
        for j in range(i + 1, len(names)):
            inter = sorted(seen[names[i]] & seen[names[j]])
            if inter:
                overlaps[f"{names[i]}_vs_{names[j]}"] = inter
    return overlaps


def cjk_ngrams(text: str, k: int = 6) -> Set[str]:
    out: Set[str] = set()
    for span in CJK_RE.findall(text or ""):
        if len(span) >= k:
            for i in range(len(span) - k + 1):
                out.add(span[i : i + k])
    return out


def audit_split_text_overlap(diag_texts: List[str], holdout_texts: List[str], k: int = 8) -> List[str]:
    """Return any shared >=k-char CJK substrings across diag and holdout (checks cloning)."""
    diag_ng: Set[str] = set()
    for t in diag_texts:
        diag_ng.update(cjk_ngrams(t, k))
    shared: Set[str] = set()
    for t in holdout_texts:
        shared.update(diag_ng & cjk_ngrams(t, k))
    return sorted(shared)
