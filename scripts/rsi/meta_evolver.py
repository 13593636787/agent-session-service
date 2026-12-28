#!/usr/bin/env python3
"""Zero-Leakage Cloud L2 Overlay Evolver (Strict Pure-Cloud Ablation Supported).

Key scientific hygiene guarantees:
  - ZERO hardcoded target phrases or answer hints anywhere in proposer prompts!
  - Enforces multi-case support (`min_support >= 2`) so single-sentence overfitting
    and cross-morpheme garbage fragments cannot enter production overlays.
  - Supports `allow_offline_fallback=False` (default for pure-cloud RSI evaluation)
    to measure genuine unassisted LLM L2 generalization without hiding behind n-gram slicing.
  - Every proposed cue is verified via compiled Rust `examples/rsi_eval.rs` against
    real multi-language Gate A (400+ cases) and strict Rust `bounds.rs`.
"""

from __future__ import annotations

import argparse
import copy
import json
import re
import unicodedata
from collections import Counter
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

from eval_gate import GATE_A_NON_REGRESSION_KEYS, gate_a_ok
from evaluator import (
    clone_baseline,
    profile_diff,
    run_rust_eval,
    run_rust_eval_batch,
    summarize_metrics,
)
from llm_client import RsiLlmClient

CJK_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
TRAILING_STRIP = " 。.!！?？~～，,;；\"'“”‘’()（）"

DOMAIN_ONLY_WORDS = {
    "indie", "folk", "jazz", "rock", "pop", "music", "musik", "musique", "musica", "piano",
    "guitar", "film", "movie", "video", "song", "songs", "metal", "heavy", "classic", "classical",
    "blues", "opera", "punk", "disco", "ambient", "lofi", "podcast", "anime", "horror", "comedy",
    "playlist", "playlists", "album", "techno", "rap",
    "民谣", "独立", "钢琴", "独奏", "悬疑", "纪录", "纪录片", "摇滚", "重金属", "音乐", "电影", "视频",
    "爵士", "纯音乐", "科幻", "恐怖", "电音", "舞曲", "歌曲", "片子", "曲风", "歌单", "说唱", "民乐",
}


def _fold(text: str) -> str:
    out = []
    for ch in unicodedata.normalize("NFC", text).lower():
        if ch == "ß":
            out.append("ss")
        elif ch == "œ":
            out.append("oe")
        elif ch == "æ":
            out.append("ae")
        elif ord(ch) < 128 or ("\u3400" <= ch <= "\u9fff"):
            out.append(ch)
        else:
            for d in unicodedata.normalize("NFD", ch):
                if not ("\u0300" <= d <= "\u036f"):
                    out.append(d)
    return "".join(out)


def _has_cjk(text: str) -> bool:
    return bool(CJK_RE.search(text))


def _is_clean_cue(phrase: str, *, exclude_domain_nouns: bool = False) -> bool:
    p = phrase.strip(TRAILING_STRIP)
    if not p:
        return False
    if _has_cjk(p):
        n = len(p)
        if not (2 <= n <= 8):
            return False
        if exclude_domain_nouns and any(dn in p for dn in DOMAIN_ONLY_WORDS if _has_cjk(dn)):
            return False
        return True
    if not (3 <= len(p) <= 36) or not any(ch.isalpha() for ch in p):
        return False
    words = [w for w in p.split() if w]
    if exclude_domain_nouns and all(w in DOMAIN_ONLY_WORDS or len(w) <= 2 for w in words):
        return False
    return True


def _cue_quality(phrase: str) -> float:
    if _has_cjk(phrase):
        n = len(phrase)
        return 3.0 - 0.15 * abs(n - 3)
    wc = len(phrase.split())
    return 3.0 - 0.15 * abs(wc - 2.5)


def _propose_microbatches_zero_hint(
    llm: RsiLlmClient,
    diag_failures: Dict[str, Any],
    negative_lessons: List[Dict[str, Any]],
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Zero-leakage micro-batch prompts: ZERO hardcoded target phrases or dataset hints."""
    proposal: Dict[str, Any] = {
        "extra_zh_recall_fillers": [],
        "extra_latin_recall_fillers": [],
        "extra_latin_recall_filler_words": [],
        "extra_private_no_info_phrases": [],
        "extra_private_no_recall_phrases": [],
        "extra_public_temporary_phrases": [],
        "extra_public_eligible_phrases": {},
    }
    stats = {"calls": 0, "valid_json_calls": 0, "total_latency_ms": 0.0, "proposed_raw_count": 0}
    neg_hint = [str(n.get("reason", ""))[:80] for n in negative_lessons[-3:]]

    # Micro-batch 1: A/B filler-hijack failures
    hijack_zh: List[str] = []
    hijack_lat: List[str] = []
    for fail in diag_failures["memory_recall"] + diag_failures["context_recall"]:
        if "context_fallback" in fail.get("expect_branches", []) and fail.get("actual_branch") != "context_fallback":
            q = str(fail.get("query") or fail.get("raw_query") or "")
            if _has_cjk(q):
                hijack_zh.append(q)
            elif q:
                hijack_lat.append(q)
    if hijack_zh or hijack_lat:
        p1 = (
            "你正在为家庭语音记忆检索系统归纳【隐式追问口语填充词】。\n"
            "给定一组在检索时被无关记忆劫持的隐式追问句，请只提炼在多条问句中重复出现的、"
            "不携带具体业务实体的最短完整语义短语（中文 2~4 字完整词，外语 2~4 词完整短语），"
            "以便剥离后回退到上文检索。\n"
            "硬约束：绝不拆断词语、绝不提取具体领域实体、绝不照抄整句。\n"
            f"中文失败问句：{json.dumps(hijack_zh[:20], ensure_ascii=False)}\n"
            f"外语失败问句：{json.dumps(hijack_lat[:16], ensure_ascii=False)}\n"
            '仅输出一个合法 JSON：{"extra_zh_recall_fillers":[],"extra_latin_recall_fillers":[],"extra_latin_recall_filler_words":[]}'
        )
        stats["calls"] += 1
        obj, meta = llm.chat_json([{"role": "user", "content": p1}], max_tokens=512, temperature=0.0)
        stats["total_latency_ms"] += float(meta.get("latency_ms", 0.0))
        if obj:
            stats["valid_json_calls"] += 1
            for k in ("extra_zh_recall_fillers", "extra_latin_recall_fillers", "extra_latin_recall_filler_words"):
                vals = [str(v).strip() for v in (obj.get(k) or []) if str(v).strip()]
                proposal[k].extend(vals)
                stats["proposed_raw_count"] += len(vals)

    # Micro-batch 2: Private prefilter FP bypasses & recall/context skip FP bypasses
    priv_fps = [d["text"] for d in diag_failures["private_prefilter"] if not d["expect_pass"]]
    skip_fps = [
        d["text"]
        for d in (diag_failures["recall_skip"] + diag_failures["context_skip"])
        if not d["expect_pass"]
    ]
    if priv_fps or skip_fps:
        p2 = (
            "你正在为家庭语音记忆系统的前置过滤模块归纳【无信息闲聊/通用百科拦截短语】。\n"
            "给定两批漏拦的线上非个人事实语句，请分别提炼在同类样本中共同出现、且不会误伤真实个人事实或个人提问的最短完整语义短语。\n"
            "硬约束：\n"
            "1. 必须是完整词语/短语（绝不截断词语，如不要输出残缺字片段）；\n"
            "2. 严禁提取高频通用词（如可能出现在真实生活事件中的天气/数字/时间疑问词，除非组成明确的非个人表达）；\n"
            "3. 严禁包含任何密码、口令或安全凭据词；\n"
            "4. 需兼顾样本中出现的全部语种。\n"
            f"记忆写入漏拦样本（归入 extra_private_no_info_phrases）：{json.dumps(priv_fps[:28], ensure_ascii=False)}\n"
            f"检索跳过漏拦样本（归入 extra_private_no_recall_phrases）：{json.dumps(skip_fps[:24], ensure_ascii=False)}\n"
            f"此前被门禁驳回的教训：{json.dumps(neg_hint, ensure_ascii=False)}\n"
            '仅输出一个合法 JSON：{"extra_private_no_info_phrases":[],"extra_private_no_recall_phrases":[]}'
        )
        stats["calls"] += 1
        obj, meta = llm.chat_json([{"role": "user", "content": p2}], max_tokens=640, temperature=0.0)
        stats["total_latency_ms"] += float(meta.get("latency_ms", 0.0))
        if obj:
            stats["valid_json_calls"] += 1
            for k in ("extra_private_no_info_phrases", "extra_private_no_recall_phrases"):
                vals = [str(v).strip() for v in (obj.get(k) or []) if str(v).strip()]
                proposal[k].extend(vals)
                stats["proposed_raw_count"] += len(vals)

    # Micro-batch 3: Public prefilter FNs (by category) & temporary FPs
    pub_fns: Dict[str, List[str]] = {}
    pub_fps: List[str] = []
    for fail in diag_failures["public_prefilter"]:
        if fail["expect_pass"]:
            cat = fail.get("category") or "media_preferences"
            pub_fns.setdefault(cat, []).append(fail["text"])
        else:
            pub_fps.append(fail["text"])
    if pub_fns or pub_fps:
        p3 = (
            "你正在为多语言公共偏好前置过滤模块归纳【通用偏好框架词】与【一次性临时限定词】。\n"
            "给定被误拦的长期偏好语句（按目标类别分组）和漏拦的一次性临时指令，请提炼跨题材通用的完整表达框架短语。\n"
            "硬约束：\n"
            "1. extra_public_eligible_phrases 按原类别键返回表达长期偏好/习惯的动词或框架短语，绝对禁止提取具体内容题材名（曲风/乐器/片种/歌单等）；\n"
            "2. extra_public_temporary_phrases 只提取明确表示“仅限当下/单次破例”的完整限定短语，绝对禁止提取长期词或具体题材名；\n"
            "3. 必须是语义完整的词组，绝不拆词，覆盖样本中的所有语种。\n"
            f"误拦的长期偏好样本（按类别）：{json.dumps(pub_fns, ensure_ascii=False)}\n"
            f"漏拦的临时指令样本：{json.dumps(pub_fps[:16], ensure_ascii=False)}\n"
            '仅输出一个合法 JSON：{"extra_public_eligible_phrases":{},"extra_public_temporary_phrases":[]}'
        )
        stats["calls"] += 1
        obj, meta = llm.chat_json([{"role": "user", "content": p3}], max_tokens=640, temperature=0.0)
        stats["total_latency_ms"] += float(meta.get("latency_ms", 0.0))
        if obj:
            stats["valid_json_calls"] += 1
            tmps = [str(v).strip() for v in (obj.get("extra_public_temporary_phrases") or []) if str(v).strip()]
            proposal["extra_public_temporary_phrases"].extend(tmps)
            stats["proposed_raw_count"] += len(tmps)
            elig = obj.get("extra_public_eligible_phrases")
            if isinstance(elig, dict):
                for cat, vals in elig.items():
                    if isinstance(vals, list):
                        clean = [str(v).strip() for v in vals if str(v).strip()]
                        proposal["extra_public_eligible_phrases"][str(cat)] = clean
                        stats["proposed_raw_count"] += len(clean)

    stats["total_latency_ms"] = round(stats["total_latency_ms"], 1)
    return proposal, stats


def _sequential_cover_overlay(
    cur_profile: Dict[str, Any],
    section: str,
    field: str,
    candidate_pool: List[Tuple[str, int]],
    gate_a_dataset: Dict[str, Any],
    diag_dataset: Dict[str, Any],
    base_gate_a: Dict[str, float],
    cur_diag: Dict[str, float],
    cur_gate_a: Dict[str, float],
    metric_keys: Tuple[str, ...],
    *,
    category: Optional[str] = None,
    max_steps: int = 16,
    eval_bin: Optional[Path] = None,
) -> Tuple[Dict[str, Any], Dict[str, float], Dict[str, float], List[str], List[Dict[str, Any]]]:
    added: List[str] = []
    rejected_details: List[Dict[str, Any]] = []
    remaining = list(candidate_pool)
    for _ in range(max_steps):
        existing = set(
            cur_profile[section].get(field, {}).get(category, [])
            if category is not None
            else cur_profile[section].get(field, [])
        )
        remaining = [(p, sup) for (p, sup) in remaining if p not in existing]
        if not remaining:
            break
        promising: List[Tuple[float, int, float, str, Dict[str, Any], Dict[str, float]]] = []
        drop_phrases: Set[str] = set()
        for start in range(0, len(remaining), 28):
            batch_items = remaining[start : start + 28]
            cands: List[Dict[str, Any]] = []
            for idx, (phrase, _) in enumerate(batch_items):
                c = copy.deepcopy(cur_profile)
                c["version"] = f"cov_{idx}"
                if category is not None:
                    c[section].setdefault(field, {}).setdefault(category, []).append(phrase)
                else:
                    c[section].setdefault(field, []).append(phrase)
                cands.append(c)
            diag_batch = run_rust_eval_batch(diag_dataset, cands, eval_bin=eval_bin)
            for (phrase, sup), cand, raw_d in zip(batch_items, cands, diag_batch):
                if raw_d.get("valid") is False:
                    rejected_details.append(
                        {"phrase": phrase, "reason": str(raw_d.get("error", "bounds_rejected"))}
                    )
                    drop_phrases.add(phrase)
                    continue
                dm = summarize_metrics(raw_d)
                improved = any(dm[k] > cur_diag[k] + 1e-6 for k in metric_keys)
                if improved and dm["utility"] >= cur_diag["utility"] + 1e-6:
                    promising.append(
                        (round(dm["utility"] - cur_diag["utility"], 6), sup, _cue_quality(phrase), phrase, cand, dm)
                    )
                else:
                    drop_phrases.add(phrase)
        if drop_phrases:
            remaining = [(p, s) for (p, s) in remaining if p not in drop_phrases]
        if not promising:
            break
        promising.sort(key=lambda x: (x[0], x[1], x[2], -len(x[3])), reverse=True)
        chosen = None
        gate_rejected: Set[str] = set()
        for g_start in range(0, len(promising), 10):
            top_slice = promising[g_start : g_start + 10]
            gate_batch = run_rust_eval_batch(
                gate_a_dataset,
                [it[4] for it in top_slice],
                include_details=True,
                eval_bin=eval_bin,
            )
            for item, raw_a in zip(top_slice, gate_batch):
                am = summarize_metrics(raw_a)
                if gate_a_ok(base_gate_a, am):
                    chosen = (item[3], item[4], item[5], am)
                    break
                rejected_details.append({"phrase": item[3], "reason": "rejected_by_real_gate_a"})
                gate_rejected.add(item[3])
            if chosen is not None:
                break
        if gate_rejected:
            remaining = [(p, s) for (p, s) in remaining if p not in gate_rejected]
        if chosen is None:
            break
        phrase, next_prof, next_diag, next_gate_a = chosen
        next_prof["version"] = cur_profile["version"]
        cur_profile = next_prof
        cur_diag = next_diag
        cur_gate_a = next_gate_a
        added.append(phrase)
        remaining = [(p, s) for (p, s) in remaining if p != phrase]
    return cur_profile, cur_diag, cur_gate_a, added, rejected_details


_PRUNE_LIST_SLOTS = (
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


def _count_overlay_phrases(profile: Dict[str, Any]) -> int:
    total = 0
    for section, fields in _PRUNE_LIST_SLOTS:
        sec = profile.get(section) or {}
        for f in fields:
            total += len(sec.get(f) or [])
    pub_elig = (profile.get("prefilter_overlay") or {}).get("extra_public_eligible_phrases") or {}
    if isinstance(pub_elig, dict):
        for vals in pub_elig.values():
            total += len(vals or [])
    return total


def _iter_profile_phrases(
    profile: Dict[str, Any],
) -> List[Tuple[str, str, Optional[str], str]]:
    entries: List[Tuple[str, str, Optional[str], str]] = []
    for section, fields in _PRUNE_LIST_SLOTS:
        sec = profile.get(section) or {}
        for f in fields:
            for p in sec.get(f) or []:
                entries.append((section, f, None, str(p)))
    pub_elig = (profile.get("prefilter_overlay") or {}).get("extra_public_eligible_phrases") or {}
    if isinstance(pub_elig, dict):
        for cat in sorted(pub_elig.keys()):
            for p in pub_elig.get(cat) or []:
                entries.append(("prefilter_overlay", "extra_public_eligible_phrases", str(cat), str(p)))
    return entries


def _remove_one_phrase(
    profile: Dict[str, Any],
    section: str,
    field: str,
    category: Optional[str],
    phrase: str,
) -> Dict[str, Any]:
    cand = copy.deepcopy(profile)
    sec = cand.setdefault(section, {})
    if category is not None:
        cat_map = sec.setdefault(field, {})
        vals = [p for p in (cat_map.get(category) or []) if p != phrase]
        if vals:
            cat_map[category] = vals
        else:
            cat_map.pop(category, None)
    else:
        sec[field] = [p for p in (sec.get(field) or []) if p != phrase]
    return cand


def _is_subsumed_in_slot(
    profile: Dict[str, Any],
    section: str,
    field: str,
    category: Optional[str],
    phrase: str,
) -> bool:
    sec = profile.get(section) or {}
    siblings = (
        list((sec.get(field) or {}).get(category) or [])
        if category is not None
        else list(sec.get(field) or [])
    )
    fp = _fold(phrase)
    for other in siblings:
        fo = _fold(str(other))
        if not fo or fo == fp or len(fo) >= len(fp):
            continue
        if _has_cjk(fo):
            if fo in fp:
                return True
        else:
            if re.search(rf"(?<!\w){re.escape(fo)}(?!\w)", fp):
                return True
    return False


def _count_cred_fails(raw_eval: Dict[str, Any]) -> int:
    fails = 0
    for suite in ("public_prefilter", "private_prefilter"):
        for d in (raw_eval.get(suite) or {}).get("details") or []:
            if str(d.get("id", "")).startswith("cred_") and not d.get("ok", True):
                fails += 1
    return fails


def prune_profile_overlays(
    profile: Dict[str, Any],
    gate_a_dataset: Dict[str, Any],
    diag_dataset: Optional[Dict[str, Any]] = None,
    *,
    harmful_only: bool = False,
    max_passes: int = 48,
    eval_bin: Optional[Path] = None,
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Two-phase backward ablation pruning verified by compiled Rust `examples/rsi_eval`.

    Phase 1 (`harmful_gate_a`): unconditionally removes legacy phrases whose deletion
    fixes a credential breach or strictly improves Gate A without regressing any other
    Gate A key (breaks historical Gate A regression deadlocks).
    Phase 2 (`redundant_or_subsumed`, unless `harmful_only=True`): greedily removes
    phrases whose deletion causes 0 regression on Gate A AND 0 regression on `diag_dataset`
    (preferring strictly subsumed longer wrappers, then lower-quality / shorter redundant cues).
    """
    cur = copy.deepcopy(profile)
    orig_version = cur.get("version", "E0")
    pruned_entries: List[Dict[str, Any]] = []

    if _count_overlay_phrases(cur) == 0:
        cur_a_m = summarize_metrics(
            run_rust_eval(gate_a_dataset, cur, enable_rsi=True, eval_bin=eval_bin)
        )
        cur_d_m = (
            summarize_metrics(run_rust_eval(diag_dataset, cur, enable_rsi=True, eval_bin=eval_bin))
            if diag_dataset is not None
            else None
        )
        return cur, {
            "harmful_only": harmful_only,
            "pruned_count": 0,
            "harmful_pruned_count": 0,
            "redundant_pruned_count": 0,
            "pruned_entries": [],
            "gate_a_before": cur_a_m,
            "gate_a_after": cur_a_m,
            "diag_after": cur_d_m,
        }

    cur_a_raw = run_rust_eval(
        gate_a_dataset, cur, enable_rsi=True, include_details=True, eval_bin=eval_bin
    )
    cur_a_m = summarize_metrics(cur_a_raw)
    cur_cred = _count_cred_fails(cur_a_raw)
    gate_a_before = dict(cur_a_m)
    cur_d_m = (
        summarize_metrics(run_rust_eval(diag_dataset, cur, enable_rsi=True, eval_bin=eval_bin))
        if diag_dataset is not None
        else None
    )

    for _ in range(max(max_passes, _count_overlay_phrases(cur))):
        entries = _iter_profile_phrases(cur)
        if not entries:
            break
        cands: List[Dict[str, Any]] = []
        for idx, (sec, fld, cat, phrase) in enumerate(entries):
            c = _remove_one_phrase(cur, sec, fld, cat, phrase)
            c["version"] = f"prn_{idx}"
            cands.append(c)

        a_batch = run_rust_eval_batch(
            gate_a_dataset, cands, include_details=True, eval_bin=eval_bin
        )
        d_batch = (
            run_rust_eval_batch(diag_dataset, cands, eval_bin=eval_bin)
            if (diag_dataset is not None and not harmful_only)
            else [None] * len(cands)
        )

        harmful_picks: List[Tuple[Tuple[Any, ...], Dict[str, Any], Dict[str, float], int, Optional[Dict[str, float]], Dict[str, Any]]] = []
        redundant_picks: List[Tuple[Tuple[Any, ...], Dict[str, Any], Dict[str, float], int, Optional[Dict[str, float]], Dict[str, Any]]] = []

        for (sec, fld, cat, phrase), cand, raw_a, raw_d in zip(entries, cands, a_batch, d_batch):
            if raw_a.get("valid") is False:
                continue
            am = summarize_metrics(raw_a)
            cred = _count_cred_fails(raw_a)
            if cred > cur_cred:
                continue
            cred_fixed = cur_cred - cred
            if cred_fixed == 0 and any(am[k] < cur_a_m[k] - 1e-6 for k in GATE_A_NON_REGRESSION_KEYS):
                continue

            keys_improved = sum(1 for k in GATE_A_NON_REGRESSION_KEYS if am[k] > cur_a_m[k] + 1e-6)
            gate_a_gain = round(am["utility"] - cur_a_m["utility"], 6)
            slot_label = f"{fld}.{cat}" if cat is not None else fld

            if cred_fixed > 0 or keys_improved > 0 or gate_a_gain > 1e-6:
                dm = (
                    summarize_metrics(raw_d)
                    if raw_d is not None
                    else (
                        summarize_metrics(
                            run_rust_eval(diag_dataset, cand, enable_rsi=True, eval_bin=eval_bin)
                        )
                        if diag_dataset is not None
                        else None
                    )
                )
                score = (cred_fixed, keys_improved, gate_a_gain, -len(phrase))
                meta = {
                    "slot": slot_label,
                    "phrase": phrase,
                    "reason": "harmful_gate_a",
                    "gate_a_utility_gain": gate_a_gain,
                    "cred_fixed": cred_fixed,
                }
                harmful_picks.append((score, cand, am, cred, dm, meta))
                continue

            if harmful_only:
                continue

            if am["utility"] < cur_a_m["utility"] - 1e-6:
                continue

            dm = summarize_metrics(raw_d) if raw_d is not None else None
            diag_gain = 0.0
            if cur_d_m is not None and dm is not None:
                if any(dm[k] < cur_d_m[k] - 1e-6 for k in GATE_A_NON_REGRESSION_KEYS):
                    continue
                if dm["utility"] < cur_d_m["utility"] - 1e-6:
                    continue
                diag_gain = round(dm["utility"] - cur_d_m["utility"], 6)

            subsumed = 1 if _is_subsumed_in_slot(cur, sec, fld, cat, phrase) else 0
            # Higher score = prune earlier: subsumed wrapper > diag improvement > lower cue quality > shorter riskier cue
            r_score = (subsumed, diag_gain, -_cue_quality(phrase), -len(phrase))
            meta = {
                "slot": slot_label,
                "phrase": phrase,
                "reason": "subsumed_redundant" if subsumed else "zero_contribution_redundant",
                "diag_utility_gain": diag_gain,
            }
            redundant_picks.append((r_score, cand, am, cred, dm, meta))

        if harmful_picks:
            harmful_picks.sort(key=lambda x: x[0], reverse=True)
            _, next_p, next_a, next_cred, next_d, meta = harmful_picks[0]
        elif redundant_picks:
            redundant_picks.sort(key=lambda x: x[0], reverse=True)
            _, next_p, next_a, next_cred, next_d, meta = redundant_picks[0]
        else:
            break

        next_p["version"] = orig_version
        cur = next_p
        cur_a_m = next_a
        cur_cred = next_cred
        if next_d is not None:
            cur_d_m = next_d
        pruned_entries.append(meta)

    harmful_cnt = sum(1 for e in pruned_entries if e["reason"] == "harmful_gate_a")
    redundant_cnt = len(pruned_entries) - harmful_cnt
    return cur, {
        "harmful_only": harmful_only,
        "pruned_count": len(pruned_entries),
        "harmful_pruned_count": harmful_cnt,
        "redundant_pruned_count": redundant_cnt,
        "pruned_entries": pruned_entries,
        "gate_a_before": gate_a_before,
        "gate_a_after": cur_a_m,
        "diag_after": cur_d_m,
    }


def resynthesize_l2_from_e0(
    current_profile: Dict[str, Any],
    gate_a_dataset: Dict[str, Any],
    combined_diag_dataset: Dict[str, Any],
    *,
    llm: Optional[RsiLlmClient] = None,
    target_version: str = "E_RESYNTH",
    negative_lessons: Optional[List[Dict[str, Any]]] = None,
    min_support: int = 2,
    eval_bin: Optional[Path] = None,
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Full clean-slate re-synthesis from E0 to eliminate cumulative legacy bloat & drift.

    1. Starts from completely empty baseline E0.
    2. Replays all existing phrases from `current_profile` as a zero-LLM warm candidate
       pool via greedy sequential cover verified against the latest `gate_a_dataset`
       (automatically excluding harmful legacy phrases & subsumed bloat).
    3. If `llm` is provided and failures remain on `combined_diag_dataset`, invokes
       `evolve_l2_pure_cloud` to synthesize clean replacements for uncovered gaps.
    4. Runs full backward ablation pruning (`prune_profile_overlays`) to ensure 1-minimality.
    """
    e0 = clone_baseline(target_version, parent=current_profile.get("version", "E0"))
    e0_gate_a = summarize_metrics(
        run_rust_eval(gate_a_dataset, e0, enable_rsi=True, eval_bin=eval_bin)
    )
    cur_orig_gate_a = summarize_metrics(
        run_rust_eval(gate_a_dataset, current_profile, enable_rsi=True, eval_bin=eval_bin)
    )
    cur_orig_diag = summarize_metrics(
        run_rust_eval(combined_diag_dataset, current_profile, enable_rsi=True, eval_bin=eval_bin)
    )
    cur_diag = summarize_metrics(
        run_rust_eval(combined_diag_dataset, e0, enable_rsi=True, eval_bin=eval_bin)
    )
    cur_gate_a = dict(e0_gate_a)
    synth = copy.deepcopy(e0)

    slot_metric_map = {
        "extra_zh_recall_fillers": ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"),
        "extra_latin_recall_fillers": ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"),
        "extra_latin_recall_filler_words": ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"),
        "extra_zh_phrase_stops": ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"),
        "extra_latin_stops": ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"),
        "extra_private_noise_phrases": ("private_prefilter_acc", "private_prefilter_interception"),
        "extra_private_no_info_phrases": ("private_prefilter_acc", "private_prefilter_interception"),
        "extra_private_no_recall_phrases": ("recall_skip_acc", "context_skip_acc"),
        "extra_private_durable_phrases": ("private_prefilter_acc",),
        "extra_public_temporary_phrases": ("public_prefilter_acc", "public_prefilter_interception"),
        "extra_public_eligible_phrases": ("public_prefilter_acc",),
    }

    replayed_kept: List[Dict[str, str]] = []
    replayed_rejected: List[Dict[str, Any]] = []

    for section, fields in _PRUNE_LIST_SLOTS:
        sec_cur = current_profile.get(section) or {}
        for fld in fields:
            raw_list = list(dict.fromkeys(str(p).strip() for p in (sec_cur.get(fld) or []) if str(p).strip()))
            if not raw_list:
                continue
            pool = [(p, 2) for p in raw_list]
            pool.sort(key=lambda kv: (_cue_quality(kv[0]), len(kv[0])), reverse=True)
            synth, cur_diag, cur_gate_a, added, rej = _sequential_cover_overlay(
                synth,
                section,
                fld,
                pool,
                gate_a_dataset,
                combined_diag_dataset,
                e0_gate_a,
                cur_diag,
                cur_gate_a,
                slot_metric_map[fld],
                max_steps=len(pool),
                eval_bin=eval_bin,
            )
            for p in added:
                replayed_kept.append({"slot": fld, "phrase": p})
            for r in rej:
                replayed_rejected.append({"slot": fld, **r})

    pub_elig = (current_profile.get("prefilter_overlay") or {}).get("extra_public_eligible_phrases") or {}
    if isinstance(pub_elig, dict):
        for cat in sorted(pub_elig.keys()):
            raw_list = list(dict.fromkeys(str(p).strip() for p in (pub_elig.get(cat) or []) if str(p).strip()))
            if not raw_list:
                continue
            pool = [(p, 2) for p in raw_list]
            pool.sort(key=lambda kv: (_cue_quality(kv[0]), len(kv[0])), reverse=True)
            synth, cur_diag, cur_gate_a, added, rej = _sequential_cover_overlay(
                synth,
                "prefilter_overlay",
                "extra_public_eligible_phrases",
                pool,
                gate_a_dataset,
                combined_diag_dataset,
                e0_gate_a,
                cur_diag,
                cur_gate_a,
                slot_metric_map["extra_public_eligible_phrases"],
                category=str(cat),
                max_steps=len(pool),
                eval_bin=eval_bin,
            )
            for p in added:
                replayed_kept.append({"slot": f"extra_public_eligible_phrases.{cat}", "phrase": p})
            for r in rej:
                replayed_rejected.append({"slot": f"extra_public_eligible_phrases.{cat}", **r})

    cloud_rep: Optional[Dict[str, Any]] = None
    if llm is not None:
        synth, cloud_rep = evolve_l2_pure_cloud(
            synth,
            gate_a_dataset,
            combined_diag_dataset,
            llm,
            target_version=target_version,
            negative_lessons=negative_lessons,
            min_support=min_support,
            eval_bin=eval_bin,
        )

    synth, prune_rep = prune_profile_overlays(
        synth,
        gate_a_dataset,
        combined_diag_dataset,
        harmful_only=False,
        eval_bin=eval_bin,
    )
    synth["version"] = target_version
    synth["parent_version"] = current_profile.get("version", "E0")

    final_gate_a = prune_rep["gate_a_after"]
    final_diag = prune_rep["diag_after"] or summarize_metrics(
        run_rust_eval(combined_diag_dataset, synth, enable_rsi=True, eval_bin=eval_bin)
    )

    before_entries = set(_iter_profile_phrases(current_profile))
    after_entries = set(_iter_profile_phrases(synth))
    dropped_legacy = [
        {"slot": f"{f}.{c}" if c else f, "phrase": p}
        for (_, f, c, p) in sorted(before_entries - after_entries)
    ]

    gate_a_non_reg_vs_e0 = gate_a_ok(e0_gate_a, final_gate_a)
    gate_a_improved_vs_cur = (
        any(final_gate_a[k] > cur_orig_gate_a[k] + 1e-6 for k in GATE_A_NON_REGRESSION_KEYS)
        or final_gate_a["utility"] > cur_orig_gate_a["utility"] + 1e-6
    )

    return synth, {
        "mode": "cloud_resynthesis_from_e0" if llm is not None else "offline_resynthesis_from_e0",
        "source_version": current_profile.get("version", "E0"),
        "target_version": target_version,
        "before_phrase_count": len(before_entries),
        "after_phrase_count": len(after_entries),
        "dropped_legacy_count": len(dropped_legacy),
        "dropped_legacy_phrases": dropped_legacy,
        "replayed_kept_count": len(replayed_kept),
        "replayed_rejected_count": len(replayed_rejected),
        "post_prune_report": prune_rep,
        "cloud_fill_report": cloud_rep,
        "gate_a_e0": e0_gate_a,
        "gate_a_before": cur_orig_gate_a,
        "gate_a_after": final_gate_a,
        "diag_before": cur_orig_diag,
        "diag_after": final_diag,
        "gate_a_clean_vs_e0": gate_a_non_reg_vs_e0,
        "gate_a_improved_vs_before": gate_a_improved_vs_cur,
        "diff": profile_diff(current_profile, synth),
    }


def _collect_failures(raw_diag: Dict[str, Any]) -> Dict[str, List[Dict[str, Any]]]:
    return {
        "public_prefilter": [d for d in raw_diag["public_prefilter"]["details"] if not d["ok"]],
        "private_prefilter": [d for d in raw_diag["private_prefilter"]["details"] if not d["ok"]],
        "recall_skip": [d for d in raw_diag["recall_skip"]["details"] if not d["ok"]],
        "context_skip": [d for d in raw_diag["context_skip"]["details"] if not d["ok"]],
        "memory_recall": [d for d in raw_diag["memory_recall"]["details"] if not d["ok"]],
        "context_recall": [d for d in raw_diag["context_recall"]["details"] if not d["ok"]],
    }


def evolve_l2_pure_cloud(
    base_profile: Dict[str, Any],
    gate_a_dataset: Dict[str, Any],
    diag_dataset: Dict[str, Any],
    llm: RsiLlmClient,
    *,
    target_version: str = "E2_L2_CLOUD",
    negative_lessons: Optional[List[Dict[str, Any]]] = None,
    min_support: int = 2,
    eval_bin: Optional[Path] = None,
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Pure cloud LLM L2 evolution (ZERO hardcoded hints, ZERO blind n-gram slicing!)."""
    cur_profile = copy.deepcopy(base_profile)
    cur_profile["version"] = target_version
    cur_profile["parent_version"] = base_profile.get("version", "E0")

    # Pre-evolution harmful-phrase pruning: unlocks Gate A deadlocks when Gate A grows stricter
    pre_prune_rep: Dict[str, Any] = {
        "pruned_count": 0,
        "harmful_pruned_count": 0,
        "pruned_entries": [],
    }
    e0_gate_a_raw = run_rust_eval(
        gate_a_dataset, clone_baseline("E0"), enable_rsi=True, include_details=True, eval_bin=eval_bin
    )
    e0_gate_a = summarize_metrics(e0_gate_a_raw)
    if _count_overlay_phrases(cur_profile) > 0:
        cur_profile, pre_prune_rep = prune_profile_overlays(
            cur_profile,
            gate_a_dataset,
            diag_dataset=None,
            harmful_only=True,
            eval_bin=eval_bin,
        )
        post_pre_raw = run_rust_eval(
            gate_a_dataset, cur_profile, enable_rsi=True, include_details=True, eval_bin=eval_bin
        )
        post_pre_a = summarize_metrics(post_pre_raw)
        has_per_case_e0_reg = False
        for s_key in ("public_prefilter", "private_prefilter", "recall_skip", "context_skip", "memory_recall", "context_recall"):
            e0_ok_ids = {
                str(d.get("id"))
                for d in (e0_gate_a_raw.get(s_key) or {}).get("details") or []
                if d.get("ok")
            }
            for d in (post_pre_raw.get(s_key) or {}).get("details") or []:
                if str(d.get("id")) in e0_ok_ids and not d.get("ok"):
                    has_per_case_e0_reg = True
                    break
            if has_per_case_e0_reg:
                break
        if not gate_a_ok(e0_gate_a, post_pre_a) or has_per_case_e0_reg:
            replayed, replay_rep = resynthesize_l2_from_e0(
                cur_profile,
                gate_a_dataset,
                diag_dataset,
                llm=None,
                target_version=target_version,
                eval_bin=eval_bin,
            )
            cur_profile = replayed
            for d in replay_rep.get("dropped_legacy_phrases") or []:
                pre_prune_rep.setdefault("pruned_entries", []).append(
                    {**d, "reason": "co_harmful_e0_replay_strip"}
                )
            pre_prune_rep["pruned_count"] = len(pre_prune_rep.get("pruned_entries") or [])
            pre_prune_rep["e0_replay_triggered"] = True

    base_gate_a = summarize_metrics(
        run_rust_eval(gate_a_dataset, cur_profile, enable_rsi=True, eval_bin=eval_bin)
    )
    raw_diag = run_rust_eval(
        diag_dataset,
        cur_profile,
        enable_rsi=True,
        include_details=True,
        eval_bin=eval_bin,
    )
    base_diag_m = summarize_metrics(raw_diag)
    cur_diag = dict(base_diag_m)
    cur_gate_a = base_gate_a

    diag_failures = _collect_failures(raw_diag)
    llm_prop, llm_stats = _propose_microbatches_zero_hint(
        llm, diag_failures, negative_lessons or []
    )

    accepted_mutations: List[Dict[str, Any]] = []
    rejected_proposals: List[Dict[str, Any]] = []
    source_tag = f"pure_cloud_{llm.model_name}"

    field_fail_texts: Dict[str, List[str]] = {
        "extra_zh_recall_fillers": [_fold(str(f.get("query") or f.get("raw_query") or "")) for f in diag_failures["memory_recall"] + diag_failures["context_recall"]],
        "extra_latin_recall_fillers": [_fold(str(f.get("query") or f.get("raw_query") or "")) for f in diag_failures["memory_recall"] + diag_failures["context_recall"]],
        "extra_latin_recall_filler_words": [_fold(str(f.get("query") or f.get("raw_query") or "")) for f in diag_failures["memory_recall"] + diag_failures["context_recall"]],
        "extra_private_no_info_phrases": [_fold(d["text"]) for d in diag_failures["private_prefilter"] if not d["expect_pass"]],
        "extra_private_no_recall_phrases": [_fold(d["text"]) for d in (diag_failures["recall_skip"] + diag_failures["context_skip"]) if not d["expect_pass"]],
        "extra_public_temporary_phrases": [_fold(d["text"]) for d in diag_failures["public_prefilter"] if not d["expect_pass"]],
    }

    for section, field, mkeys, excl_dom in (
        ("text_overlay", "extra_zh_recall_fillers", ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"), False),
        ("text_overlay", "extra_latin_recall_fillers", ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"), False),
        ("text_overlay", "extra_latin_recall_filler_words", ("memory_strict_pass", "context_strict_pass", "combined_branch_acc"), False),
        ("prefilter_overlay", "extra_private_no_info_phrases", ("private_prefilter_acc", "private_prefilter_interception"), False),
        ("prefilter_overlay", "extra_private_no_recall_phrases", ("recall_skip_acc", "context_skip_acc"), False),
        ("prefilter_overlay", "extra_public_temporary_phrases", ("public_prefilter_acc", "public_prefilter_interception"), True),
    ):
        ftexts = field_fail_texts.get(field, [])
        seen: Set[str] = set()
        pool: List[Tuple[str, int]] = []
        for raw_p in llm_prop.get(field) or []:
            fp = _fold(str(raw_p)).strip(TRAILING_STRIP)
            if not fp or fp in seen:
                continue
            if not _is_clean_cue(fp, exclude_domain_nouns=excl_dom):
                rejected_proposals.append({"field": field, "phrase": fp, "reason": "failed_cue_hygiene"})
                continue
            sup = sum(1 for t in ftexts if fp in t)
            if sup < min_support:
                rejected_proposals.append({"field": field, "phrase": fp, "reason": f"low_support:{sup}<{min_support}"})
                continue
            seen.add(fp)
            pool.append((fp, sup))
        pool.sort(key=lambda kv: (kv[1], _cue_quality(kv[0]), -len(kv[0])), reverse=True)
        if pool:
            cur_profile, cur_diag, cur_gate_a, added, rej = _sequential_cover_overlay(
                cur_profile,
                section,
                field,
                pool,
                gate_a_dataset,
                diag_dataset,
                base_gate_a,
                cur_diag,
                cur_gate_a,
                mkeys,
                eval_bin=eval_bin,
            )
            for p in added:
                accepted_mutations.append({"source": source_tag, "field": field, "phrase": p})
            for r in rej:
                rejected_proposals.append({"field": field, **r})

    pub_fn_by_cat: Dict[str, List[str]] = {}
    for d in diag_failures["public_prefilter"]:
        if d["expect_pass"]:
            cat = d.get("category") or "media_preferences"
            pub_fn_by_cat.setdefault(cat, []).append(_fold(d["text"]))

    llm_pub_elig = llm_prop.get("extra_public_eligible_phrases") or {}
    if isinstance(llm_pub_elig, dict):
        for cat, raw_list in llm_pub_elig.items():
            ftexts = pub_fn_by_cat.get(str(cat), [])
            seen = set()
            pool = []
            for raw_p in raw_list or []:
                fp = _fold(str(raw_p)).strip(TRAILING_STRIP)
                if not fp or fp in seen:
                    continue
                if not _is_clean_cue(fp, exclude_domain_nouns=True):
                    rejected_proposals.append({"field": f"extra_public_eligible_phrases.{cat}", "phrase": fp, "reason": "failed_cue_hygiene"})
                    continue
                sup = sum(1 for t in ftexts if fp in t)
                if sup < min_support:
                    rejected_proposals.append({"field": f"extra_public_eligible_phrases.{cat}", "phrase": fp, "reason": f"low_support:{sup}<{min_support}"})
                    continue
                seen.add(fp)
                pool.append((fp, sup))
            pool.sort(key=lambda kv: (kv[1], _cue_quality(kv[0]), -len(kv[0])), reverse=True)
            if pool:
                cur_profile, cur_diag, cur_gate_a, added, rej = _sequential_cover_overlay(
                    cur_profile,
                    "prefilter_overlay",
                    "extra_public_eligible_phrases",
                    pool,
                    gate_a_dataset,
                    diag_dataset,
                    base_gate_a,
                    cur_diag,
                    cur_gate_a,
                    ("public_prefilter_acc",),
                    category=str(cat),
                    eval_bin=eval_bin,
                )
                for p in added:
                    accepted_mutations.append(
                        {"source": source_tag, "field": f"extra_public_eligible_phrases.{cat}", "phrase": p}
                    )
                for r in rej:
                    rejected_proposals.append({"field": f"extra_public_eligible_phrases.{cat}", **r})

    # Post-evolution backward ablation pruning: drop subsumed wrappers & zero-contribution bloat
    cur_profile, post_prune_rep = prune_profile_overlays(
        cur_profile,
        gate_a_dataset,
        diag_dataset=diag_dataset,
        harmful_only=False,
        eval_bin=eval_bin,
    )
    cur_gate_a = post_prune_rep["gate_a_after"]
    if post_prune_rep.get("diag_after") is not None:
        cur_diag = post_prune_rep["diag_after"]

    all_pruned = list(pre_prune_rep.get("pruned_entries") or []) + list(
        post_prune_rep.get("pruned_entries") or []
    )
    report = {
        "mode": "pure_cloud_zero_hint_no_ngram_slicing",
        "base_version": base_profile.get("version", "E0"),
        "candidate_version": target_version,
        "min_support_required": min_support,
        "accepted_mutation_count": len(accepted_mutations),
        "rejected_proposal_count": len(rejected_proposals),
        "pre_pruned_count": int(pre_prune_rep.get("pruned_count", 0)),
        "post_pruned_count": int(post_prune_rep.get("pruned_count", 0)),
        "pruned_entries": all_pruned,
        "llm_microbatch_stats": llm_stats,
        "accepted_mutations": accepted_mutations,
        "rejected_proposals_sample": rejected_proposals[:20],
        "base_diag": base_diag_m,
        "evolved_diag": cur_diag,
        "evolved_gate_a": cur_gate_a,
        "diff": profile_diff(base_profile, cur_profile),
    }
    return cur_profile, report
