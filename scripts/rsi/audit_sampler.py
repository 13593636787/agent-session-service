#!/usr/bin/env python3
"""Stratified gray-zone auditor for online bad-case discovery without full labels.

Samples only high-leverage uncertain traffic (blocked preference-like turns,
pass->noop turns, and A/B boundary recall queries). Supports optional cloud LLM
judge via RSI_CLOUD_API_KEY/RSI_CLOUD_BASE_URL or deterministic replay audit.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import urllib.request
from pathlib import Path
from typing import Any, Dict, List


def _stable_bucket(key: str) -> float:
    digest = hashlib.sha256(key.encode("utf-8")).digest()
    return int.from_bytes(digest[:4], "big") / 0xFFFFFFFF


def _is_grayzone_blocked(trace: Dict[str, Any]) -> bool:
    if trace.get("prefilter_passed", True):
        return False
    text = str(trace.get("text", ""))
    if len(text.encode("utf-8")) < 12:
        return False
    return not trace.get("has_credentials", False)


def _cloud_judge_case(case: Dict[str, Any]) -> Dict[str, Any] | None:
    api_key = os.environ.get("RSI_CLOUD_API_KEY", "").strip()
    base_url = os.environ.get("RSI_CLOUD_BASE_URL", "").strip().rstrip("/")
    model = os.environ.get("RSI_CLOUD_MODEL", "gpt-4o-mini").strip()
    if not api_key or not base_url:
        return None
    prompt = (
        "You are a strict memory-system auditor. Return JSON only: "
        '{"is_badcase": true/false, "category": "prefilter_fn|prefilter_fp|ab_misroute|ok", '
        '"reason": "short"}. Trace: '
        + json.dumps(case, ensure_ascii=False)
    )
    req = urllib.request.Request(
        f"{base_url}/chat/completions",
        data=json.dumps(
            {
                "model": model,
                "temperature": 0.0,
                "messages": [{"role": "user", "content": prompt}],
                "response_format": {"type": "json_object"},
            }
        ).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            body = json.loads(resp.read().decode("utf-8"))
            content = body["choices"][0]["message"]["content"]
            return json.loads(content)
    except Exception:
        return None


def audit_online_traces(
    traces_path: Path,
    sample_rate: float = 0.20,
    use_cloud_judge: bool = False,
) -> Dict[str, Any]:
    traces: List[Dict[str, Any]] = []
    if traces_path.exists():
        for line in traces_path.read_text(encoding="utf-8").splitlines():
            if line.strip():
                traces.append(json.loads(line))

    blocked_gray = [t for t in traces if _is_grayzone_blocked(t)]
    sampled_blocked = [
        t
        for t in blocked_gray
        if sample_rate >= 1.0 or _stable_bucket(str(t.get("id", t.get("text", "")))) <= sample_rate
    ]

    fn_confirmed: List[Dict[str, Any]] = []
    for item in sampled_blocked:
        verdict = _cloud_judge_case(item) if use_cloud_judge else None
        if verdict is not None:
            is_fn = bool(verdict.get("is_badcase")) and verdict.get("category") == "prefilter_fn"
        else:
            is_fn = bool(item.get("audit_oracle_should_pass", False))
        if is_fn:
            fn_confirmed.append(
                {
                    "id": item.get("id"),
                    "stage": item.get("stage"),
                    "text": item.get("text"),
                    "category": item.get("category"),
                }
            )

    fp_candidates = [
        t
        for t in traces
        if t.get("stage") in ("private_extract", "public_prefilter", "recall_skip", "context_skip")
        and t.get("prefilter_passed")
        and (t.get("ops_count", 1) == 0 or t.get("returned_empty_after_search"))
    ]

    ab_candidates = [
        t
        for t in traces
        if t.get("stage") in ("memory_recall", "context_recall")
        and (
            t.get("next_turn_user_restate")
            or t.get("near_boundary")
            or t.get("llm_bm25_disagreed")
        )
    ]

    est_fn_rate = (len(fn_confirmed) / len(sampled_blocked)) if sampled_blocked else 0.0
    return {
        "total_traces": len(traces),
        "blocked_grayzone_pool": len(blocked_gray),
        "blocked_grayzone_sampled": len(sampled_blocked),
        "confirmed_prefilter_fn_count": len(fn_confirmed),
        "estimated_prefilter_fn_rate": round(est_fn_rate, 4),
        "fp_bypass_candidate_count": len(fp_candidates),
        "ab_drift_candidate_count": len(ab_candidates),
        "confirmed_prefilter_fn_samples": fn_confirmed[:20],
        "judge_mode": "cloud_llm"
        if (use_cloud_judge and os.environ.get("RSI_CLOUD_API_KEY"))
        else "offline_replay_audit",
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Stratified gray-zone online trace auditor")
    parser.add_argument("--traces", type=Path, required=True)
    parser.add_argument("--sample-rate", type=float, default=1.0)
    parser.add_argument("--use-cloud-judge", action="store_true")
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args()
    report = audit_online_traces(args.traces, args.sample_rate, args.use_cloud_judge)
    text = json.dumps(report, ensure_ascii=False, indent=2)
    if args.out:
        args.out.write_text(text + "\n", encoding="utf-8")
    print(text)


if __name__ == "__main__":
    main()
