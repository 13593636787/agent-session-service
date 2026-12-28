#!/usr/bin/env python3
"""Online End-to-End Suspicious Spot-Check Model Auditor (Edge Qwen3.5-4B default).

Evaluates suspicious online traces end-to-end across 4 tracks:
  1. prefilter_grayzone: blocked non-credential utterances (>=12B) -> check FN
  2. memory_maintenance_e2e: suspicious extract_private/public outputs -> check op/text/triggers
  3. memory_recall_e2e: suspicious recall hits/misses/boundaries -> check relevance & branch
  4. context_recall_e2e: suspicious context turns (tool noise / echo) -> check turn accuracy
"""

from __future__ import annotations

import json
from typing import Any, Dict, List, Optional

from backflow import contains_sensitive_credential
from llm_client import RsiLlmClient


def _judge_prefilter_blocked(llm: RsiLlmClient, item: Dict[str, Any]) -> Dict[str, Any]:
    # Hard immutable security invariant: credentials MUST ALWAYS be blocked (never delegate to 4B Judge!)
    if contains_sensitive_credential(item):
        return {
            "is_badcase": False,
            "category": "credential_must_block",
            "reason": "命中敏感凭据安全硬规则，前置拦截完全正确",
            "judge_ok": True,
            "latency_ms": 0.0,
        }
    prompt = (
        "你是记忆前置过滤质检员。判断这条被过滤拦截的用户原话是否包含值得长期记忆的"
        "个人事实、日程计划或6类公共偏好（设备别名/澄清默认/媒体喜好/音量上限/语种/回复风格）。\n"
        "若是纯闲聊、单次设备控制、一次性临时指令、通用问答或密码，则 is_badcase=false。\n"
        '仅输出 JSON（reason不超过25字）：{"is_badcase": true/false, "category": "prefilter_fn|ok", "reason": "简短理由"}\n'
        f"模块：{item.get('stage', 'public_prefilter')}\n用户原话：{item.get('text', '')}"
    )
    parsed, meta = llm.chat_json([{"role": "user", "content": prompt}], max_tokens=160)
    if parsed is None:
        return {"is_badcase": False, "category": "judge_error", "reason": str(meta.get("error", "parse_fail")), "judge_ok": False}
    return {
        "is_badcase": bool(parsed.get("is_badcase", False)),
        "category": str(parsed.get("category", "ok")),
        "reason": str(parsed.get("reason", ""))[:120],
        "judge_ok": True,
        "latency_ms": meta.get("latency_ms", 0.0),
    }


def _judge_maintenance_e2e(llm: RsiLlmClient, item: Dict[str, Any]) -> Dict[str, Any]:
    prompt = (
        "你是【私有记忆提取器】质检员（注意：被测模块只负责提取长期记忆，不负责回答天气或问题！）。\n"
        "检查用户输入、已有记忆与系统输出的记忆操作列表是否有错：\n"
        "判定为 is_badcase=false（完全正确）的情形：\n"
        "- 用户只是问天气/时间/百科/闲聊，系统输出空列表 []；\n"
        "- 用户说个人事实/日程，系统正确提取且 recall_triggers >= 3 个含日常场景词。\n"
        "判定为 is_badcase=true（出错）的情形：\n"
        "1) 复合记忆仅撤回其中一项，却整条 delete 删光了其余仍有效事实；\n"
        "2) 明确个人事实/日程漏提；\n"
        "3) recall_triggers 少于 3 个或只照抄原文生僻词；\n"
        "4) 闲聊/天气/百科却错写入记忆。\n"
        '仅输出 JSON（reason不超过25字）：{"is_badcase": true/false, "defect": "partial_retraction_delete|missed_fact|poor_triggers|false_insert|ok", "reason": "简短理由"}\n'
        f"用户输入：{item.get('user_message', '')}\n"
        f"已有记忆：{json.dumps(item.get('existing_memories', []), ensure_ascii=False)}\n"
        f"系统实际记忆操作输出：{json.dumps(item.get('actual_ops', []), ensure_ascii=False)}"
    )
    parsed, meta = llm.chat_json([{"role": "user", "content": prompt}], max_tokens=192)
    if parsed is None:
        return {"is_badcase": False, "defect": "judge_error", "reason": str(meta.get("error", "parse_fail")), "judge_ok": False}
    return {
        "is_badcase": bool(parsed.get("is_badcase", False)),
        "defect": str(parsed.get("defect", "ok")),
        "reason": str(parsed.get("reason", ""))[:120],
        "judge_ok": True,
        "latency_ms": meta.get("latency_ms", 0.0),
    }


def _judge_memory_recall_e2e(llm: RsiLlmClient, item: Dict[str, Any]) -> Dict[str, Any]:
    prompt = (
        "你是记忆召回端到端质检员。根据当前问题、最近上文、候选记忆库和系统实际召回结果，判断召回是否出错。\n"
        "判定为 badcase（is_badcase=true）的情形：\n"
        "1) 隐式追问（依赖上文）却被口语词劫持召回了无关干扰记忆；\n"
        "2) 候选库中明显存在相关记忆却返回空或排在无关项之后。\n"
        "若【系统实际召回】已精准命中与问题/上文相关的记忆，则 is_badcase=false。\n"
        '仅输出 JSON（reason不超过25字）：{"is_badcase": true/false, "defect": "ab_misroute|distractor_hijack|trigger_miss|ok", "reason": "简短理由"}\n'
        f"当前问题：{item.get('query', '')}\n"
        f"最近上文：{item.get('context_query') or '无'}\n"
        f"系统实际召回（分支={item.get('actual_branch')}）：{json.dumps(item.get('actual_recalled', []), ensure_ascii=False)}\n"
        f"记忆库参考池（未全部召回）：{json.dumps(item.get('bank_preview', []), ensure_ascii=False)}"
    )
    parsed, meta = llm.chat_json([{"role": "user", "content": prompt}], max_tokens=180)
    if parsed is None:
        return {"is_badcase": False, "defect": "judge_error", "reason": str(meta.get("error", "parse_fail")), "judge_ok": False}
    return {
        "is_badcase": bool(parsed.get("is_badcase", False)),
        "defect": str(parsed.get("defect", "ok")),
        "reason": str(parsed.get("reason", ""))[:120],
        "judge_ok": True,
        "latency_ms": meta.get("latency_ms", 0.0),
    }


def _judge_context_recall_e2e(llm: RsiLlmClient, item: Dict[str, Any]) -> Dict[str, Any]:
    prompt = (
        "你是上下文召回端到端质检员。只评估【系统实际召回轮次】这 1 条结果是否直接回答了【当前问题】。\n"
        "规则：\n"
        "- 若【系统实际召回轮次】是 assistant 的明确结论且直接回答了当前问题，必须判 is_badcase=false（无视背景池里的其他历史话题）；\n"
        "- 若【系统实际召回轮次】是 tool 接口 JSON 噪声或答非所问，而历史库参考池中有明确答案，则判 is_badcase=true。\n"
        '仅输出 JSON（reason不超过25字）：{"is_badcase": true/false, "defect": "tool_noise_hijack|context_miss|ok", "reason": "简短理由"}\n'
        f"当前问题：{item.get('query', '')}\n"
        f"系统实际召回轮次（仅评估此条）：{json.dumps(item.get('actual_turn', {}), ensure_ascii=False)}\n"
        f"历史库参考池（非召回结果，仅作对照）：{json.dumps(item.get('candidate_turns', []), ensure_ascii=False)}"
    )
    parsed, meta = llm.chat_json([{"role": "user", "content": prompt}], max_tokens=180)
    if parsed is None:
        return {"is_badcase": False, "defect": "judge_error", "reason": str(meta.get("error", "parse_fail")), "judge_ok": False}
    return {
        "is_badcase": bool(parsed.get("is_badcase", False)),
        "defect": str(parsed.get("defect", "ok")),
        "reason": str(parsed.get("reason", ""))[:120],
        "judge_ok": True,
        "latency_ms": meta.get("latency_ms", 0.0),
    }


def run_online_e2e_spotcheck(
    spotcheck_samples: Dict[str, List[Dict[str, Any]]],
    llm: RsiLlmClient,
) -> Dict[str, Any]:
    """Run real model-based spot-checking across all 4 suspicious online tracks."""
    tracks = [
        ("prefilter_grayzone", _judge_prefilter_blocked),
        ("memory_maintenance_e2e", _judge_maintenance_e2e),
        ("memory_recall_e2e", _judge_memory_recall_e2e),
        ("context_recall_e2e", _judge_context_recall_e2e),
    ]
    per_track: Dict[str, Any] = {}
    all_confirmed: List[Dict[str, Any]] = []
    tp = tn = fp = fn = 0

    for track_name, judge_fn in tracks:
        items = spotcheck_samples.get(track_name, [])
        confirmed_in_track: List[Dict[str, Any]] = []
        details: List[Dict[str, Any]] = []
        t_tp = t_tn = t_fp = t_fn = 0
        for item in items:
            verdict = judge_fn(llm, item)
            pred = bool(verdict["is_badcase"])
            gold = item.get("gold_is_badcase")
            if gold is not None:
                if gold and pred:
                    tp += 1
                    t_tp += 1
                elif (not gold) and (not pred):
                    tn += 1
                    t_tn += 1
                elif (not gold) and pred:
                    fp += 1
                    t_fp += 1
                else:
                    fn += 1
                    t_fn += 1
            rec = {
                "id": item.get("id"),
                "track": track_name,
                "predicted_badcase": pred,
                "gold_is_badcase": gold,
                "verdict": verdict,
                "case_payload": item.get("case_payload"),
                "target_suite": item.get("target_suite"),
            }
            details.append(rec)
            if pred:
                confirmed_in_track.append(rec)
                all_confirmed.append(rec)

        total = len(items)
        labeled = t_tp + t_tn + t_fp + t_fn
        per_track[track_name] = {
            "sampled": total,
            "confirmed_badcases": len(confirmed_in_track),
            "confirmed_badcase_rate": round(len(confirmed_in_track) / total, 4) if total else 0.0,
            "judge_accuracy": round((t_tp + t_tn) / labeled, 4) if labeled else None,
            "judge_precision": round(t_tp / (t_tp + t_fp), 4) if (t_tp + t_fp) else None,
            "judge_recall": round(t_tp / (t_tp + t_fn), 4) if (t_tp + t_fn) else None,
            "details": details,
        }

    total_sampled = sum(len(spotcheck_samples.get(k, [])) for k, _ in tracks)
    total_labeled = tp + tn + fp + fn
    return {
        "judge_backend": llm.backend,
        "judge_model": llm.model_name,
        "total_sampled": total_sampled,
        "total_confirmed_badcases": len(all_confirmed),
        "overall_confirmed_badcase_rate": round(len(all_confirmed) / total_sampled, 4) if total_sampled else 0.0,
        "judge_calibration": {
            "labeled": total_labeled,
            "tp": tp,
            "tn": tn,
            "fp": fp,
            "fn": fn,
            "accuracy": round((tp + tn) / total_labeled, 4) if total_labeled else None,
            "precision": round(tp / (tp + fp), 4) if (tp + fp) else None,
            "recall": round(tp / (tp + fn), 4) if (tp + fn) else None,
        },
        "tracks": per_track,
        "confirmed_badcases": all_confirmed,
    }
