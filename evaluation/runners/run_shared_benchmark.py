#!/usr/bin/env python3
"""Unified Dual-Mode Runner for the Shared Memory Benchmark Suite (v1).

Evaluates `ass_memory`, `ass_fused`, and `mem0` across all 8 capability domains in BOTH:
  - `--mode constrained_4096`: Edge `Qwen3.5-4B-llm`, 4096-token budget, 3400-char turn chunking
  - `--mode unconstrained`: Cloud `deepseek-flash` (64k+ context), raw unchunked turns, native OOB `mem0`
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
import time
from typing import Any, Dict, List

HARNESS_DIR = Path(__file__).resolve().parent / "public_benchmarks"
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import chunking_and_datasets as cad
from chunking_and_datasets import BenchmarkSample, DialogueTurn, EvalQuestion
from cloud_gateway import CloudDeepSeekGateway
from evaluators import ABSTENTION_PATTERNS, BenchmarkEvaluator
from gateway import Edge4BGateway
from runner_cloud_unconstrained import (
    AgentSessionSystemCloud,
    FAKETIME_SO,
    Mem0SystemCloudOOB,
    PREFEVAL_DIR,
    SERVICE_ROOT,
    format_human_event_date,
)

def compute_locomo_cat2_date_equiv(prediction: str, gold: str) -> Dict[str, bool]:
    from datetime import timedelta
    import calendar
    MONTH_MAP = {m.lower(): i for i, m in enumerate(calendar.month_name) if m}
    MONTH_MAP.update({m.lower(): i for i, m in enumerate(calendar.month_abbr) if m})
    WD_MAP = {d.lower(): i for i, d in enumerate(calendar.day_name)}

    def parse_ymd(s: str):
        t = (s or "").strip().lower()
        m = re.search(r"\b(\d{4})-(\d{2})-(\d{2})\b", t)
        if m:
            try:
                return datetime(int(m.group(1)), int(m.group(2)), int(m.group(3))).date()
            except ValueError:
                pass
        m_rel = re.search(r"the\s+(monday|tuesday|wednesday|thursday|friday|saturday|sunday|week)\s+before\s+(\d{1,2})\s+([a-z]+)\s+(\d{4})", t)
        if m_rel:
            kind, d_s, mo_s, y_s = m_rel.groups()
            mo = MONTH_MAP.get(mo_s, 0)
            if mo:
                anchor = datetime(int(y_s), mo, int(d_s)).date()
                if kind == "week":
                    return anchor - timedelta(days=7)
                target_wd = WD_MAP[kind]
                delta = (anchor.weekday() - target_wd) % 7 or 7
                return anchor - timedelta(days=delta)
        m_dmy = re.search(r"\b(\d{1,2})\s+([a-z]+),?\s+(\d{4})\b", t)
        if m_dmy and m_dmy.group(2) in MONTH_MAP:
            try:
                return datetime(int(m_dmy.group(3)), MONTH_MAP[m_dmy.group(2)], int(m_dmy.group(1))).date()
            except ValueError:
                pass
        m_mdy = re.search(r"\b([a-z]+)\s+(\d{1,2}),?\s+(\d{4})\b", t)
        if m_mdy and m_mdy.group(1) in MONTH_MAP:
            try:
                return datetime(int(m_mdy.group(3)), MONTH_MAP[m_mdy.group(1)], int(m_mdy.group(2))).date()
            except ValueError:
                pass
        return None

    pd = parse_ymd(prediction)
    gd = parse_ymd(gold)
    if pd and gd:
        diff = abs((pd - gd).days)
        return {"date_equiv_exact": diff == 0, "date_equiv_within_1d": diff <= 1}
    # Check YYYY-MM vs Month YYYY equivalence
    m_iso_ym = re.search(r"\b(\d{4})-(\d{2})\b", (prediction or "").lower())
    m_eng_ym = re.search(r"\b([a-z]+)\s+(\d{4})\b", (gold or "").lower())
    if m_iso_ym and m_eng_ym and MONTH_MAP.get(m_eng_ym.group(1)) == int(m_iso_ym.group(2)) and m_eng_ym.group(2) == m_iso_ym.group(1):
        return {"date_equiv_exact": True, "date_equiv_within_1d": True}
    return {"date_equiv_exact": False, "date_equiv_within_1d": False}

from systems import AgentSessionSystem, MAX_EVIDENCE_CHARS, Mem0System


SUITE_DIR = SERVICE_ROOT / "evaluation"
SUITE_JSONL = SUITE_DIR / "e2e_fast/shared_memory_suite_v1.jsonl"
BINARY_PATH = SERVICE_ROOT / "target/release/ug-agent-sessiond"

ZH_ABSTENTION_RE = re.compile(
    r"(没有相关信息|未提及|未提供|无法确定|不清楚|不知道|没有提到|无相关记录|no information available)",
    re.IGNORECASE,
)


def prepare_turns_for_mode(raw_turns: List[Dict[str, Any]], mode: str) -> List[Dict[str, Any]]:
    max_chars = 3400 if mode == "constrained_4096" else 15200
    out: List[Dict[str, Any]] = []
    for t in raw_turns:
        u = t.get("user_text") or ""
        a = t.get("assistant_text") or ""
        if len(u) <= max_chars and len(a) <= max_chars:
            out.append(dict(t))
            continue
        u_chunks = cad.split_text_4096_safe(u, max_chars=max_chars) if u else [""]
        a_chunks = cad.split_text_4096_safe(a, max_chars=max_chars) if a else [""]
        n = max(len(u_chunks), len(a_chunks))
        for i in range(n):
            sub = dict(t)
            sub["turn_id"] = f"{t['turn_id']}_c{i}"
            sub["user_text"] = u_chunks[i] if i < len(u_chunks) else "Continued context."
            sub["assistant_text"] = a_chunks[i] if i < len(a_chunks) else "Acknowledged."
            out.append(sub)
    return out


class SharedAssAdapter:
    def __init__(self, gateway: Any, work_dir: Path, subject_id: str, mode: str):
        cls = AgentSessionSystemCloud if mode == "unconstrained" else AgentSessionSystem
        self.mode = mode
        self.inner = cls(
            service_root=SERVICE_ROOT,
            binary_path=BINARY_PATH,
            faketime_so=FAKETIME_SO,
            gateway=gateway,
            work_dir=work_dir,
            subject_id=subject_id,
        )

    @staticmethod
    def _format_priv(priv_obj: Dict[str, Any]) -> List[str]:
        return AgentSessionSystemCloud._format_private_memories(priv_obj)

    def ingest_turns(self, turns: List[Dict[str, Any]], lang: str = 'en') -> Dict[str, Any]:
        t0 = time.monotonic()
        first_ts = turns[0]["timestamp_iso"] if turns else datetime.now(timezone.utc).isoformat()
        self.inner.start(first_ts)
        cur_ts = first_ts
        for turn in turns:
            if turn["timestamp_iso"] != cur_ts:
                self.inner.drain_jobs(timeout_s=300.0)
                self.inner.set_wall_clock(turn["timestamp_iso"])
                cur_ts = turn["timestamp_iso"]
            thread_id = "timeline-active" if turn.get("active_thread") else "timeline-history"
            msgs = [
                {
                    "message_id": f"{turn['turn_id']}-u",
                    "turn_id": turn["turn_id"],
                    "role": "user",
                    "content": turn["user_text"],
                    "lang": lang,
                },
                {
                    "message_id": f"{turn['turn_id']}-a",
                    "turn_id": turn["turn_id"],
                    "role": "assistant",
                    "content": turn["assistant_text"],
                    "lang": lang,
                },
            ]
            st, res, _ = self.inner.client.call(
                "/v1/messages",
                {"thread_id": thread_id, "manage_memory": not bool(turn.get("active_thread")), "messages": msgs},
                self.inner.headers,
            )
            if st != 200:
                raise RuntimeError(f"POST /v1/messages failed ({st}): {res}")
            self.inner.drain_jobs(timeout_s=300.0)
        final_db = self.inner.drain_jobs(timeout_s=300.0)
        return {
            "wall_s": round(time.monotonic() - t0, 3),
            "private_memories": final_db.get("private_memories", 0),
            "public_memories": final_db.get("public_memories", 0),
            "canceled_jobs": final_db.get("jobs", {}).get("canceled", 0),
        }

    def recall(self, q: Dict[str, Any], active_turns_text: str, lang: str = 'en') -> Dict[str, Dict[str, Any]]:
        self.inner.ensure_running_for_recall(q["question_date_iso"])
        same_thread = bool(q.get("same_thread_followup"))
        mem_thread = "timeline-active" if same_thread else "fresh-cross-thread-query"
        fused_thread = "timeline-active" if same_thread else "timeline-history"

        st_m, res_m, dt_m = self.inner.client.call(
            "/v1/recall/fused",
            {
                "thread_id": mem_thread,
                "query": q["question"],
                "lang": lang,
                "recent_turn_count": 2 if same_thread else 1,
                "max_turns": 8,
                "max_bytes": 6000,
            },
            self.inner.headers,
        )
        if st_m != 200:
            raise RuntimeError(f"recall/fused failed ({st_m}): {res_m}")
        pub_m = self.inner._format_public_memories(res_m.get("public_memory") or {})
        priv_m = self._format_priv(res_m.get("private_memory") or {})
        pure_mem = self.inner._pack_evidence(pub_m + priv_m, MAX_EVIDENCE_CHARS)
        reader_mem = (
            f"[Active Conversation Turn]\n{active_turns_text}\n\n[Recalled Long-Term Memories]\n{pure_mem}"
            if (same_thread and active_turns_text)
            else pure_mem
        )

        st_f, res_f, dt_f = self.inner.client.call(
            "/v1/recall/fused",
            {
                "thread_id": fused_thread,
                "query": q["question"],
                "lang": lang,
                "recent_turn_count": 2 if same_thread else 1,
                "max_turns": 8,
                "max_bytes": 6000,
            },
            self.inner.headers,
        )
        if st_f != 200:
            raise RuntimeError(f"recall/fused fused failed ({st_f}): {res_f}")
        pub_f = self.inner._format_public_memories(res_f.get("public_memory") or {})
        priv_f = self._format_priv(res_f.get("private_memory") or {})
        ctx_f = self.inner._format_context_turns(res_f.get("private_context") or {})
        pure_fused = self.inner._pack_evidence(pub_f + priv_f + ctx_f, MAX_EVIDENCE_CHARS)
        reader_fused = (
            f"[Active Conversation Turn]\n{active_turns_text}\n\n[Recalled Evidence]\n{pure_fused}"
            if (same_thread and active_turns_text)
            else pure_fused
        )
        return {
            "ass_memory": {
                "pure_memory_evidence": pure_mem,
                "reader_evidence": reader_mem,
                "recall_ms": dt_m,
                "recalled_count": len(priv_m) + len(pub_m),
            },
            "ass_fused": {
                "pure_memory_evidence": pure_mem,
                "reader_evidence": reader_fused,
                "recall_ms": dt_f,
                "recalled_count": len(priv_f) + len(pub_f) + len(ctx_f),
            },
        }

    def close(self):
        self.inner.close()


def to_eval_question(q: Dict[str, Any]) -> EvalQuestion:
    q_iso = q["question_date_iso"]
    q_lbl = q_iso[:16].replace("T", " ")
    extra: Dict[str, Any] = {}
    if "raw_qa" in q:
        extra["raw_qa"] = q["raw_qa"]
    if "raw_question_type" in q:
        extra["raw_question_type"] = q["raw_question_type"]
        extra["is_abstention"] = bool(q.get("is_abstention"))
    if "preference" in q:
        extra["preference"] = q["preference"]
        extra["explanation"] = q.get("explanation", "")
        extra["mcq_options"] = q.get("mcq_options", [])
    return EvalQuestion(
        question_id=q["question_id"],
        category=str(q.get("locomo_category") or q["category"]),
        question=q["question"],
        gold_answer=q.get("gold_answer", ""),
        question_date_iso=q_iso,
        question_date_label=q_lbl,
        evidence_refs=[],
        extra=extra,
    )


def score_question(
    evaluator: BenchmarkEvaluator,
    q: Dict[str, Any],
    pure_mem_ev: str,
    reader_ev: str,
) -> Dict[str, Any]:
    eq = to_eval_question(q)
    etype = q["eval_type"]
    if etype == "locomo_official":
        sc = evaluator.evaluate_locomo(eq, reader_ev)
        primary = float(sc["locomo_f1"])
        if int(q.get("locomo_category", 0)) == 2:
            deq = compute_locomo_cat2_date_equiv(str(sc["prediction"]), str(q["gold_answer"]))
            sc["date_equiv_exact"] = float(deq["date_equiv_exact"])
            primary = max(primary, float(deq["date_equiv_exact"]))
        sc["primary_score"] = primary
        return sc

    if etype == "longmemeval_official":
        sc = evaluator.evaluate_longmemeval(eq, reader_ev)
        sc["primary_score"] = float(sc["lme_accuracy"])
        return sc

    if etype == "prefeval_official":
        sc = evaluator.evaluate_prefeval(eq, reader_ev)
        sc["primary_score"] = float(sc["mcq_accuracy"])
        return sc

    must_any = q.get("must_hit_any") or []
    forbid = q.get("forbidden_distractors") or []
    no_dist = not any(fd.casefold() in pure_mem_ev.casefold() for fd in forbid)
    mem_kw_hit = (not must_any) or any(kw.casefold() in pure_mem_ev.casefold() for kw in must_any)

    pred, reader_ms = evaluator.answer_qa(eq, reader_ev)
    if etype == "abstention":
        is_abs = bool(ABSTENTION_PATTERNS.search(pred) or ZH_ABSTENTION_RE.search(pred))
        primary = 1.0 if (is_abs and no_dist) else 0.0
        return {
            "prediction": pred,
            "reader_ms": reader_ms,
            "valid_abstention": float(is_abs),
            "no_distractor_leak": float(no_dist),
            "empty_memory_recall": float(not pure_mem_ev.strip()),
            "primary_score": primary,
        }

    ans_kw_hit = bool(must_any) and any(kw.casefold() in pred.casefold() for kw in must_any)
    j_prompt = (
        "Given the question, expected gold answer, and model response, answer YES if the model response "
        "accurately provides the core factual answer (in any language phrasing) without contradicting it; "
        "otherwise answer NO.\n\n"
        f"Question: {q['question']}\nExpected Answer: {q['gold_answer']}\nModel Response: {pred}\n\n"
        "Answer YES or NO only:"
    )
    j_resp = evaluator.judge_client.chat.completions.create(
        model=evaluator.gateway.ready_info["model"],
        temperature=0.0,
        max_tokens=32,
        messages=[{"role": "user", "content": j_prompt}],
    )
    j_txt = (j_resp.choices[0].message.content or "").strip().lower()
    judge_ok = bool(re.search(r"\byes\b", j_txt))
    primary = 1.0 if ((ans_kw_hit or judge_ok) and no_dist) else 0.0
    return {
        "prediction": pred,
        "reader_ms": reader_ms,
        "memory_kw_hit": float(mem_kw_hit),
        "answer_kw_hit": float(ans_kw_hit),
        "judge_ok": float(judge_ok),
        "no_distractor_leak": float(no_dist),
        "primary_score": primary,
    }


def main():
    from concurrent.futures import ThreadPoolExecutor, as_completed
    import threading

    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--mode", choices=["constrained_4096", "unconstrained"], required=True)
    ap.add_argument("--tag", default="v6_final")
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--parallel-samples", type=int, default=0)
    ap.add_argument("--max-concurrency", type=int, default=4)
    ap.add_argument("--prompt-language", choices=["auto", "zh", "en"], default="auto")
    ap.add_argument("--skip-mem0", action="store_true")
    args = ap.parse_args()
    os.environ["ASS_PROMPT_LANGUAGE"] = args.prompt_language

    parallel_samples = args.parallel_samples if args.parallel_samples > 0 else (3 if args.mode == "unconstrained" else 1)

    os.umask(0o077)
    out_dir = SUITE_DIR / "results" / f"{args.mode}_{args.tag}"
    out_dir.mkdir(parents=True, exist_ok=True)

    cases = [json.loads(line) for line in SUITE_JSONL.read_text(encoding="utf-8").splitlines() if line.strip()]
    if args.limit > 0:
        cases = cases[:args.limit]
    gateway = (
        Edge4BGateway(service_root=SERVICE_ROOT)
        if args.mode == "constrained_4096"
        else CloudDeepSeekGateway(service_root=SERVICE_ROOT, max_concurrency=args.max_concurrency)
    )
    gateway.start()

    existing_jsonl = out_dir / "results.jsonl"
    cached_by_sid: Dict[str, List[Dict[str, Any]]] = {}
    if existing_jsonl.exists():
        for line in existing_jsonl.read_text(encoding="utf-8").splitlines():
            if line.strip():
                r = json.loads(line)
                cached_by_sid.setdefault(r["sample_id"], []).append(r)

    write_lock = threading.Lock()
    rows_by_idx: Dict[int, List[Dict[str, Any]]] = {}
    ingest_by_idx: Dict[int, Dict[str, Any]] = {}

    active_tracks = ["ass_memory", "ass_fused"] if args.skip_mem0 else ["ass_memory", "ass_fused", "mem0"]

    def run_one_case(idx: int, case: Dict[str, Any]) -> None:
        sid = case["sample_id"]
        expected_rows = len(case["questions"]) * len(active_tracks)
        if len(cached_by_sid.get(sid, [])) == expected_rows:
            with write_lock:
                rows_by_idx[idx] = cached_by_sid[sid]
            return
        local_eval = BenchmarkEvaluator(gateway=gateway, service_root=SERVICE_ROOT, prefeval_dir=PREFEVAL_DIR)
        s_dir = out_dir / "work" / sid
        s_dir.mkdir(parents=True, exist_ok=True)
        turns = prepare_turns_for_mode(case["turns"], args.mode)
        bm_turns = [
            DialogueTurn(
                turn_id=t["turn_id"],
                session_id=t["session_id"],
                timestamp_iso=t["timestamp_iso"],
                date_label=t["date_label"],
                user_text=t["user_text"],
                assistant_text=t["assistant_text"],
                source_refs=[],
            )
            for t in turns
            if not t.get("active_thread")
        ]
        bm_sample = BenchmarkSample(
            dataset="shared",
            sample_id=sid,
            turns=bm_turns,
            questions=[],
            metadata={"lang": case["lang"], "bucket": case["bucket"]},
        )

        ass = SharedAssAdapter(gateway=gateway, work_dir=s_dir / "ass", subject_id=f"sh-{sid}", mode=args.mode)
        mem0 = (
            None
            if args.skip_mem0
            else (
                Mem0System(gateway=gateway, work_dir=s_dir / "mem0", user_id=f"sh_{sid}")
                if args.mode == "constrained_4096"
                else Mem0SystemCloudOOB(gateway=gateway, work_dir=s_dir / "mem0_oob", user_id=f"sh_{sid}")
            )
        )
        case_rows: List[Dict[str, Any]] = []
        try:
            if args.skip_mem0:
                ass_ing = ass.ingest_turns(turns, lang=case["lang"])
                m0_ing = {"skipped": True}
            elif args.mode == "unconstrained":
                with ThreadPoolExecutor(max_workers=2) as ing_pool:
                    f_ass = ing_pool.submit(ass.ingest_turns, turns, case["lang"])
                    f_m0 = ing_pool.submit(mem0.ingest_sample, bm_sample)
                    ass_ing = f_ass.result()
                    m0_ing = f_m0.result()
            else:
                ass_ing = ass.ingest_turns(turns, lang=case["lang"])
                m0_ing = mem0.ingest_sample(bm_sample)
            ing_rec = {"sample_id": sid, "turns": len(turns), "ass": ass_ing, "mem0": m0_ing}
            with write_lock:
                ingest_by_idx[idx] = ing_rec
                print(
                    json.dumps(
                        {
                            "event": "shared_ingested",
                            "mode": args.mode,
                            "idx": idx,
                            "total": len(cases),
                            "sample_id": sid,
                            "ass_mem": ass_ing["private_memories"],
                            "ass_s": ass_ing["wall_s"],
                            "mem0_mem": m0_ing.get("stored_memories_total"),
                            "mem0_s": m0_ing.get("wall_seconds"),
                        }
                    ),
                    flush=True,
                )

            active_lines = [
                f"user: {t['user_text']}\nassistant: {t['assistant_text']}"
                for t in turns
                if t.get("active_thread")
            ]
            active_text = "\n".join(active_lines)

            for q in case["questions"]:
                ass_rec = ass.recall(q, active_text, lang=case["lang"])
                track_map = {
                    "ass_memory": ass_rec["ass_memory"],
                    "ass_fused": ass_rec["ass_fused"],
                }
                if mem0 is not None:
                    m0_raw = mem0.recall(to_eval_question(q), top_k=12)
                    m0_pure = m0_raw["evidence"]
                    m0_reader = (
                        f"[Active Conversation Turn]\n{active_text}\n\n[Recalled Long-Term Memories]\n{m0_pure}"
                        if (q.get("same_thread_followup") and active_text)
                        else m0_pure
                    )
                    track_map["mem0"] = {
                        "pure_memory_evidence": m0_pure,
                        "reader_evidence": m0_reader,
                        "recall_ms": m0_raw["recall_ms"],
                        "recalled_count": m0_raw.get("memories_returned", 0),
                    }
                for trk, robj in track_map.items():
                    sc = score_question(
                        evaluator=local_eval,
                        q=q,
                        pure_mem_ev=robj["pure_memory_evidence"],
                        reader_ev=robj["reader_evidence"],
                    )
                    row = {
                        "mode": args.mode,
                        "sample_id": sid,
                        "source": case["source"],
                        "lang": case["lang"],
                        "question_id": q["question_id"],
                        "capability_bucket": q["category"],
                        "eval_type": q["eval_type"],
                        "track": trk,
                        "recall_ms": robj["recall_ms"],
                        "recalled_count": robj["recalled_count"],
                        "pure_memory_chars": len(robj["pure_memory_evidence"]),
                        **sc,
                    }
                    case_rows.append(row)

            with write_lock:
                rows_by_idx[idx] = case_rows
                with existing_jsonl.open("a", encoding="utf-8") as ck_f:
                    for r in case_rows:
                        ck_f.write(json.dumps(r, ensure_ascii=False) + "\n")
        finally:
            ass.close()
            if mem0 is not None:
                mem0.close()

    all_rows: List[Dict[str, Any]] = []
    ingest_rows: List[Dict[str, Any]] = []
    try:
        with ThreadPoolExecutor(max_workers=parallel_samples) as pool:
            futs = [pool.submit(run_one_case, idx, case) for idx, case in enumerate(cases, 1)]
            for fut in as_completed(futs):
                fut.result()
        for idx in sorted(rows_by_idx):
            all_rows.extend(rows_by_idx[idx])
        for idx in sorted(ingest_by_idx):
            ingest_rows.append(ingest_by_idx[idx])

        results_jsonl = out_dir / "results.jsonl"
        with results_jsonl.open("w", encoding="utf-8") as f:
            for r in all_rows:
                f.write(json.dumps(r, ensure_ascii=False) + "\n")

        summary: Dict[str, Any] = {
            "suite": "shared_memory_suite_v1",
            "mode": args.mode,
            "model": gateway.ready_info["model"],
            "overall_by_track": {},
            "by_capability_bucket": {},
        }
        tracks = active_tracks
        for trk in tracks:
            t_rows = [r for r in all_rows if r["track"] == trk]
            lat = sorted(r["recall_ms"] for r in t_rows)
            summary["overall_by_track"][trk] = {
                "questions": len(t_rows),
                "primary_score_mean": round(sum(r["primary_score"] for r in t_rows) / max(len(t_rows), 1), 4),
                "recall_p50_ms": round(lat[len(lat) // 2], 2) if lat else 0.0,
            }
        buckets = sorted({r["capability_bucket"] for r in all_rows})
        for bkt in buckets:
            summary["by_capability_bucket"][bkt] = {}
            for trk in tracks:
                b_rows = [r for r in all_rows if r["capability_bucket"] == bkt and r["track"] == trk]
                summary["by_capability_bucket"][bkt][trk] = {
                    "n": len(b_rows),
                    "score": round(sum(r["primary_score"] for r in b_rows) / max(len(b_rows), 1), 4),
                }

        (out_dir / "summary.json").write_text(
            json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        (out_dir / "ingestion.json").write_text(
            json.dumps(ingest_rows, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        print(json.dumps({"event": "shared_suite_done", "summary": summary}, ensure_ascii=False), flush=True)
    finally:
        gateway.close()


if __name__ == "__main__":
    main()
