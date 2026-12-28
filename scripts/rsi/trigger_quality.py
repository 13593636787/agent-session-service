#!/usr/bin/env python3
"""Online recall_triggers quality monitor & zero-lexical BM25F reverse-lookup probe.

Combines:
  1. Zero-LLM structural/telemetry rules:
     - low_cardinality_rate (len(recall_triggers) < 3)
     - literal_copy_rate (triggers mostly copied verbatim from memory text)
     - generic_filler_pollution_rate (generic/filler trigger words)
     - dream_backfill_rate (Dream had to patch triggers on newly extracted memories)
     - llm_hit_bm25_zero_lex_miss_rate (LLM recalled memory but BM25F missed on zero-lex query)
  2. Real model-based zero-lexical reverse-lookup spot-check:
     - Uses edge Qwen3.5-4B (or cloud override) to synthesize realistic zero-lexical
       user queries for sampled memories, then runs REAL compiled Rust BM25F
       (`examples/rsi_eval.rs`) to verify actual A-branch recall hit rate.
"""

from __future__ import annotations

import json
import re
import unicodedata
from pathlib import Path
from typing import Any, Dict, List, Optional, Set

from evaluator import clone_baseline, run_rust_eval
from llm_client import RsiLlmClient

CJK_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
LATIN_RE = re.compile(r"[a-z0-9]+")

GENERIC_TRIGGER_POLLUTANTS = {
    "注意", "事项", "注意事项", "提醒", "日常", "习惯", "记录", "信息", "备注",
    "用户", "事情", "东西", "问题", "安排", "计划", "内容", "情况", "相关",
    "note", "notes", "info", "thing", "stuff", "user", "reminder", "general", "daily",
}

DEFAULT_DISTRACTOR_BANK = [
    {"id": "tq_bg_1", "text": "客厅空气净化器滤网型号AP-400，每半年更换一次", "recall_triggers": ["净化器", "耗材"]},
    {"id": "tq_bg_2", "text": "宽带千兆套餐每月19号自动扣费129元", "recall_triggers": ["宽带", "网费"]},
    {"id": "tq_bg_3", "text": "汽车标准胎压前轮2.4bar后轮2.5bar", "recall_triggers": ["轮胎", "保养"]},
    {"id": "tq_bg_4", "text": "阳台龟背竹每周三浇一次水避免暴晒", "recall_triggers": ["绿植", "浇水"]},
    {"id": "tq_bg_5", "text": "书房路由器管理网口直连家庭NAS设备", "recall_triggers": ["网络", "路由器"]},
    {"id": "tq_bg_6", "text": "物业费每年一月和七月分两次缴纳", "recall_triggers": ["小区", "缴费"]},
    {"id": "tq_bg_7", "text": "备用车钥匙存放在玄关抽屉最里侧蓝盒", "recall_triggers": ["钥匙", "玄关"]},
    {"id": "tq_bg_8", "text": "客厅投影仪吊装距离幕布3.2米支持4K", "recall_triggers": ["影音", "投影"]},
    {"id": "tq_bg_9", "text": "洗碗机软水盐每两个月补充一次", "recall_triggers": ["厨电", "耗材"]},
    {"id": "tq_bg_10", "text": "咖啡豆平时买中深烘焙埃塞俄比亚耶加雪菲", "recall_triggers": ["饮品", "手冲"]},
]


def _fold(text: str) -> str:
    out = []
    for ch in unicodedata.normalize("NFC", text).lower():
        if ord(ch) < 128 or ("\u3400" <= ch <= "\u9fff"):
            out.append(ch)
        else:
            for d in unicodedata.normalize("NFD", ch):
                if not ("\u0300" <= d <= "\u036f"):
                    out.append(d)
    return "".join(out)


def _content_tokens(text: str) -> Set[str]:
    f = _fold(text)
    toks: Set[str] = set()
    for span in CJK_RE.findall(f):
        if len(span) == 1:
            toks.add(span)
        else:
            for i in range(len(span) - 1):
                toks.add(span[i : i + 2])
    for w in LATIN_RE.findall(f):
        if len(w) >= 2:
            toks.add(w)
    return toks


def analyze_single_memory_triggers(text: str, triggers: List[str]) -> Dict[str, Any]:
    clean_trigs = [str(t).strip() for t in (triggers or []) if str(t).strip()]
    folded_text = _fold(text)
    text_toks = _content_tokens(text)

    literal_count = 0
    generic_count = 0
    non_literal_triggers: List[str] = []
    for trig in clean_trigs:
        ft = _fold(trig)
        is_literal = ft in folded_text
        if not is_literal:
            tt = _content_tokens(trig)
            if tt and len(tt & text_toks) / len(tt) >= 0.8:
                is_literal = True
        if is_literal:
            literal_count += 1
        else:
            non_literal_triggers.append(trig)
        if ft in GENERIC_TRIGGER_POLLUTANTS:
            generic_count += 1

    n = len(clean_trigs)
    literal_ratio = (literal_count / n) if n > 0 else 1.0
    generic_ratio = (generic_count / n) if n > 0 else 0.0
    low_card = n < 3
    suspicious = low_card or literal_ratio >= 0.65 or generic_ratio >= 0.34 or len(non_literal_triggers) < 2
    return {
        "trigger_count": n,
        "non_literal_count": len(non_literal_triggers),
        "literal_ratio": round(literal_ratio, 4),
        "generic_ratio": round(generic_ratio, 4),
        "low_cardinality": low_card,
        "suspicious": suspicious,
    }


def generate_zero_lex_query_with_llm(
    llm: RsiLlmClient,
    memory_text: str,
    lang: str = "zh-Hans",
) -> Optional[str]:
    mem_toks = _content_tokens(memory_text)
    prompt = (
        "你是记忆召回测试专家。给定一条用户记忆，请生成 1 句真实口语提问，用来检索这条记忆。\n"
        "硬要求：\n"
        "1. 提问绝对不能出现记忆正文里的任何原词（包括人名/品种/品牌/型号/食物名/设备名/数字），必须全部改用上位大类、生活场景或同义口语词（例如把‘登山鞋防泼水喷雾每季涂一次’问成‘户外徒步装备定期保养’）；\n"
        "2. 长度 6~16 字，只返回 JSON：{\"query\": \"...\"}\n"
        f"语言：{lang}\n记忆正文：{memory_text}"
    )
    conv = [{"role": "user", "content": prompt}]
    best_q: Optional[str] = None
    best_overlap = 999
    for attempt in range(2):
        parsed, _ = llm.chat_json(conv, max_tokens=96, temperature=0.0, retries=1)
        if not parsed:
            break
        q = str(parsed.get("query", "")).strip()
        if len(q) < 4:
            break
        leaked = sorted(_content_tokens(q) & mem_toks)
        if len(leaked) < best_overlap:
            best_overlap = len(leaked)
            best_q = q
        if not leaked:
            return q
        if attempt == 0:
            conv.append({"role": "assistant", "content": json.dumps({"query": q}, ensure_ascii=False)})
            conv.append(
                {
                    "role": "user",
                    "content": (
                        f"不合格！你刚才的提问抄袭了记忆原词：{leaked[:6]}。"
                        "请彻底避开这些原词，完全改用上位生活大类词重写，只返回 JSON：{\"query\": \"...\"}"
                    ),
                }
            )
    return best_q


def evaluate_recall_triggers_online(
    extracted_records: List[Dict[str, Any]],
    *,
    llm: Optional[RsiLlmClient] = None,
    active_profile: Optional[Dict[str, Any]] = None,
    eval_bin: Optional[Path] = None,
    max_llm_probes: int = 8,
) -> Dict[str, Any]:
    """Analyze online extracted memories for recall_triggers degradation."""
    total = len(extracted_records)
    if total == 0:
        return {
            "total_records": 0,
            "low_cardinality_rate": 0.0,
            "literal_copy_rate": 0.0,
            "generic_pollution_rate": 0.0,
            "dream_backfill_rate": 0.0,
            "llm_hit_bm25_zero_lex_miss_rate": 0.0,
            "zero_lex_bm25_probe_rate": 1.0,
            "suspicious_records": [],
            "confirmed_badcases": [],
        }

    low_card_cnt = 0
    lit_sum = 0.0
    gen_sum = 0.0
    dream_backfill_cnt = 0
    div_total = 0
    div_miss = 0
    suspicious_items: List[Dict[str, Any]] = []

    for rec in extracted_records:
        text = str(rec.get("text", ""))
        triggers = list(rec.get("recall_triggers") or [])
        m = analyze_single_memory_triggers(text, triggers)
        if m["low_cardinality"]:
            low_card_cnt += 1
        lit_sum += m["literal_ratio"]
        gen_sum += m["generic_ratio"]
        if rec.get("dream_backfilled_triggers"):
            dream_backfill_cnt += 1
        if rec.get("online_llm_recalled_zero_lex"):
            div_total += 1
            if not rec.get("bm25_recalled_hit"):
                div_miss += 1
        if m["suspicious"] or (rec.get("online_llm_recalled_zero_lex") and not rec.get("bm25_recalled_hit")):
            suspicious_items.append({**rec, "trigger_stats": m})

    # Real Rust BM25F reverse-lookup probe on suspicious memories (using pre-provided or 4B-synthesized zero-lex queries)
    profile = active_profile or clone_baseline("E0")
    probe_cases: List[Dict[str, Any]] = []
    probe_meta: List[Dict[str, Any]] = []
    for rec in suspicious_items[:max_llm_probes]:
        q = str(rec.get("zero_lex_probe_query") or "").strip()
        synthesized_by_llm = False
        if not q and llm is not None and llm.backend != "none":
            q = generate_zero_lex_query_with_llm(llm, rec["text"], rec.get("lang", "zh-Hans")) or ""
            synthesized_by_llm = bool(q)
        if not q:
            continue
        target_id = f"tq_target_{rec.get('id', len(probe_cases))}"
        entries = list(DEFAULT_DISTRACTOR_BANK) + [
            {
                "id": target_id,
                "text": rec["text"],
                "recall_triggers": list(rec.get("recall_triggers") or []),
            }
        ]
        probe_cases.append(
            {
                "id": f"probe_{rec.get('id', len(probe_cases))}",
                "lang": rec.get("lang", "zh-Hans"),
                "query": q,
                "context_query": None,
                "limit": 3,
                "entries": entries,
                "expect_ids": [target_id],
                "forbid_ids": [],
                "expect_branches": ["current_primary"],
            }
        )
        probe_meta.append(
            {
                "record": rec,
                "probe_query": q,
                "synthesized_by_llm": synthesized_by_llm,
                "target_id": target_id,
            }
        )

    probe_hit_rate = 1.0
    confirmed_badcases: List[Dict[str, Any]] = []
    probe_details: List[Dict[str, Any]] = []
    if probe_cases:
        raw_eval = run_rust_eval(
            {"memory_recall_cases": probe_cases},
            profile,
            enable_rsi=True,
            include_details=True,
            eval_bin=eval_bin,
        )
        probe_hit_rate = float(raw_eval["memory_recall"]["strict_pass_rate"])
        for meta, det in zip(probe_meta, raw_eval["memory_recall"]["details"]):
            rec = meta["record"]
            item = {
                "id": rec.get("id"),
                "text": rec.get("text"),
                "recall_triggers": rec.get("recall_triggers"),
                "probe_query": meta["probe_query"],
                "synthesized_by_llm": meta["synthesized_by_llm"],
                "bm25_hit": det["ok"],
                "actual_branch": det["actual_branch"],
                "max_cur_norm": det["max_cur_norm"],
                "trigger_stats": rec["trigger_stats"],
            }
            probe_details.append(item)
            if not det["ok"]:
                confirmed_badcases.append(item)

    return {
        "total_records": total,
        "suspicious_count": len(suspicious_items),
        "low_cardinality_rate": round(low_card_cnt / total, 4),
        "literal_copy_rate": round(lit_sum / total, 4),
        "generic_pollution_rate": round(gen_sum / total, 4),
        "dream_backfill_rate": round(dream_backfill_cnt / total, 4),
        "llm_hit_bm25_zero_lex_miss_rate": round(div_miss / div_total, 4) if div_total > 0 else 0.0,
        "zero_lex_bm25_probe_count": len(probe_cases),
        "zero_lex_bm25_probe_hit_rate": round(probe_hit_rate, 4),
        "confirmed_badcase_count": len(confirmed_badcases),
        "probe_details": probe_details,
        "confirmed_badcases": confirmed_badcases,
    }
