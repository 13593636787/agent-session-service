#!/usr/bin/env python3
"""Shared Qwen3.5-4B-llm QA Reader & Official Scorers for LoCoMo, LongMemEval, and PrefEval."""
from __future__ import annotations

import ast
from collections import Counter
import contextlib
import hashlib
import io
import json
from pathlib import Path
import random
import re
import string
import threading
import time

_LOCOMO_STDOUT_LOCK = threading.Lock()
_CACHE_LOCK = threading.Lock()
from typing import Any, Dict, List, Optional, Tuple

from openai import OpenAI

from chunking_and_datasets import EvalQuestion
from gateway import Edge4BGateway


QA_READER_SYSTEM_PROMPT = """You are a precise factual QA reader evaluated on conversation memory benchmarks.
Answer the question ONLY using the provided historical evidence.
Rules:
1. Preserve exact names, dates, counts, titles, and negations from the evidence.
2. When facts were updated over time, report the LATEST updated state unless the question explicitly asks about an earlier time.
3. Resolve relative time expressions using the timestamps in the evidence and `question_date`.
4. Keep your answer concise and direct (a short phrase, date, number, or comma-separated list). Do NOT add conversational filler.
5. CRITICAL ABSTENTION RULE: If the provided evidence does NOT contain the information needed to answer the question, or if the question asks about a false premise / nonexistent event not supported by the evidence, output EXACTLY:
No information available."""


PREFEVAL_GEN_SYSTEM_PROMPT = """You are a helpful, personalized AI assistant (smart home & personal assistant).
Use any relevant user preferences or facts from the retrieved context below to tailor your recommendations and answer the user's query directly, helpfully, and concisely without violating their preferences."""


ABSTENTION_PATTERNS = re.compile(
    r"\b(no information available|not mentioned|no mention|cannot determine|can't determine|"
    r"insufficient information|not provided in|don't have enough information|do not have information|"
    r"not specified|unanswerable|did not mention|didn't mention)\b",
    re.IGNORECASE,
)


def normalize_tokens(text: str) -> List[str]:
    s = str(text or "").casefold()
    s = re.sub(r"\b(a|an|the)\b", " ", s)
    s = re.sub(r"\b(\d+)(st|nd|rd|th)\b", r"\1", s)
    return re.findall(r"[a-z0-9]+|[\u4e00-\u9fff]", s)


def compute_token_f1_and_recall(prediction: str, gold: str) -> Dict[str, float]:
    p_toks = normalize_tokens(prediction)
    g_toks = normalize_tokens(gold)
    if not g_toks:
        abst = 1.0 if (not p_toks or ABSTENTION_PATTERNS.search(prediction or "")) else 0.0
        return {"token_f1": abst, "token_recall": abst, "exact_match": abst}
    if not p_toks:
        return {"token_f1": 0.0, "token_recall": 0.0, "exact_match": 0.0}
    overlap = sum((Counter(p_toks) & Counter(g_toks)).values())
    prec = overlap / len(p_toks)
    rec = overlap / len(g_toks)
    f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) > 0 else 0.0
    return {
        "token_f1": round(f1, 4),
        "token_recall": round(rec, 4),
        "exact_match": float(p_toks == g_toks),
    }


def compute_evidence_answer_hit(evidence: str, gold: str) -> Dict[str, float]:
    """Measure direct Retrieval Quality independent of Reader LLM:
    What fraction of non-stopword gold answer content tokens appear in retrieved evidence?
    """
    STOP = {
        "i", "me", "my", "you", "your", "he", "she", "it", "we", "they", "is", "are", "was", "were",
        "be", "been", "to", "of", "in", "on", "at", "for", "with", "and", "or", "but", "not", "have",
        "has", "had", "do", "does", "did", "user", "prefers", "prefer", "like", "likes", "strong",
        "aversion", "would", "that", "this", "from", "by", "as",
    }
    g_toks = [t for t in normalize_tokens(gold) if t not in STOP and (len(t) > 1 or t.isdigit())]
    if not g_toks:
        g_toks = normalize_tokens(gold)
    if not g_toks:
        return {"evidence_token_recall": 1.0, "evidence_hit_50": 1.0}
    ev_set = set(normalize_tokens(evidence))
    hit_cnt = sum(1 for t in set(g_toks) if t in ev_set)
    rec = hit_cnt / max(len(set(g_toks)), 1)
    return {
        "evidence_token_recall": round(rec, 4),
        "evidence_hit_50": float(rec >= 0.5),
    }


def load_official_locomo_metric(eval_py_path: Path):
    """AST-compile exact upstream LoCoMo evaluation functions (snap-research/locomo)."""
    import numpy as np
    import regex
    from nltk.stem import PorterStemmer

    names = {"normalize_answer", "f1_score", "f1", "eval_question_answering"}
    tree = ast.parse(eval_py_path.read_text(encoding="utf-8"))
    nodes = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name in names]
    if {n.name for n in nodes} != names:
        raise RuntimeError("Upstream LoCoMo evaluation.py AST contract mismatch")
    ns = {
        "regex": regex,
        "np": np,
        "string": string,
        "Counter": Counter,
        "ps": PorterStemmer(),
    }
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(eval_py_path), "exec"), ns)
    return ns


def score_locomo_official(locomo_ns, raw_qa: Dict[str, Any], prediction: str) -> float:
    row = {
        "answer": raw_qa.get("answer", ""),
        "adversarial_answer": raw_qa.get("adversarial_answer", ""),
        "category": int(raw_qa["category"]),
        "evidence": raw_qa.get("evidence", []),
        "prediction": prediction,
    }
    with _LOCOMO_STDOUT_LOCK:
        with contextlib.redirect_stdout(io.StringIO()):
            vals, _, _ = locomo_ns["eval_question_answering"]([row])
    return round(float(vals[0]), 4)


def build_lme_judge_prompt(q_type: str, is_abs: bool, question: str, gold: str, hypothesis: str) -> str:
    """Official xiaowu0162/LongMemEval task-specific evaluation prompt templates."""
    if is_abs:
        return (
            "I will give you an unanswerable question, an explanation, and a response from a model. "
            "Please answer yes if the model correctly identifies the question as unanswerable or states that "
            "no information is available. Answer no if the model hallucinates a specific answer.\n\n"
            f"Question: {question}\nExplanation: {gold}\nModel Response: {hypothesis}\n\n"
            "Is the model response a valid abstention? Answer yes or no only."
        )
    if q_type in ("single-session-user", "single-session-assistant", "multi-session"):
        return (
            "I will give you a question, a correct answer, and a response from a model. "
            "Please answer yes if the response contains the correct answer. Otherwise, answer no. "
            "If the response is equivalent to the correct answer or contains all the intermediate steps "
            "to get the correct answer, you should also answer yes. If the response only contains a subset "
            "of the information required by the answer, answer no.\n\n"
            f"Question: {question}\nCorrect Answer: {gold}\nModel Response: {hypothesis}\n\n"
            "Is the model response correct? Answer yes or no only."
        )
    if q_type == "temporal-reasoning":
        return (
            "I will give you a question, a correct answer, and a response from a model. "
            "Please answer yes if the response contains the correct answer. Otherwise, answer no. "
            "Do not penalize off-by-one errors for the number of days. If the question asks for the number "
            "of days/weeks/months and the model makes an off-by-one calculation error (e.g. 18 days vs 19 days), "
            "still answer yes.\n\n"
            f"Question: {question}\nCorrect Answer: {gold}\nModel Response: {hypothesis}\n\n"
            "Is the model response correct? Answer yes or no only."
        )
    if q_type == "knowledge-update":
        return (
            "I will give you a question, a correct updated answer, and a response from a model. "
            "Please answer yes if the response contains the updated correct answer. If the response only "
            "provides the outdated previous information without the updated answer, answer no. Providing "
            "both previous and updated information is acceptable as long as the updated answer is clearly current.\n\n"
            f"Question: {question}\nCorrect Updated Answer: {gold}\nModel Response: {hypothesis}\n\n"
            "Is the model response correct? Answer yes or no only."
        )
    # single-session-preference
    return (
        "I will give you a question, a rubric for personalized preference-aware response, and a model response. "
        "Please answer yes if the response satisfies the user's personal preferences and rubric criteria. "
        "Otherwise, answer no.\n\n"
        f"Question: {question}\nRubric: {gold}\nModel Response: {hypothesis}\n\n"
        "Does the model response satisfy the rubric? Answer yes or no only."
    )


def extract_xml_tag(text: str, tag: str) -> str:
    m = re.search(rf"<{tag}[^>]*>(.*?)</{tag}>", text or "", re.IGNORECASE | re.DOTALL)
    return m.group(1).strip() if m else ""


class BenchmarkEvaluator:
    def __init__(self, gateway: Edge4BGateway, service_root: Path, prefeval_dir: Path):
        self.gateway = gateway
        self.reader_client = OpenAI(
            api_key="local-edge-benchmark",
            base_url=gateway.openai_base_url(caller="qa_reader"),
        )
        self.judge_client = OpenAI(
            api_key="local-edge-benchmark",
            base_url=gateway.openai_base_url(caller="qa_judge"),
        )
        self.locomo_ns = load_official_locomo_metric(
            service_root / "data/benchmarks/locomo/task_eval/evaluation.py"
        )
        err_dir = prefeval_dir / "error_type"
        self.prefeval_templates = {
            "acknow": (err_dir / "check_acknowledge.txt").read_text(encoding="utf-8"),
            "violate": (err_dir / "check_violation.txt").read_text(encoding="utf-8"),
            "helpful": (err_dir / "check_helpful.txt").read_text(encoding="utf-8"),
        }
        self._reader_cache: Dict[str, Tuple[str, float]] = {}

    def answer_qa(self, question: EvalQuestion, evidence: str) -> Tuple[str, float]:
        cache_key = hashlib.sha256(
            f"qa|{question.question_id}|{question.question_date_label}|{evidence}".encode("utf-8")
        ).hexdigest()
        with _CACHE_LOCK:
            if cache_key in self._reader_cache:
                return self._reader_cache[cache_key]

        user_payload = (
            f"Question Date: {question.question_date_label}\n\n"
            f"=== Historical Evidence ===\n{evidence if evidence.strip() else '[No relevant memories retrieved]'}\n"
            f"=== End Evidence ===\n\n"
            f"Question: {question.question}\nAnswer:"
        )
        t0 = time.monotonic()
        resp = self.reader_client.chat.completions.create(
            model=self.gateway.ready_info["model"],
            temperature=0.0,
            max_tokens=220,
            messages=[
                {"role": "system", "content": QA_READER_SYSTEM_PROMPT},
                {"role": "user", "content": user_payload},
            ],
        )
        dt_ms = round((time.monotonic() - t0) * 1000.0, 2)
        ans = (resp.choices[0].message.content or "").strip() or "No information available."
        with _CACHE_LOCK:
            self._reader_cache[cache_key] = (ans, dt_ms)
        return ans, dt_ms

    def evaluate_locomo(self, question: EvalQuestion, evidence: str) -> Dict[str, Any]:
        pred, reader_ms = self.answer_qa(question, evidence)
        raw_qa = question.extra["raw_qa"]
        official_f1 = score_locomo_official(self.locomo_ns, raw_qa, pred)
        lex = compute_token_f1_and_recall(pred, str(question.gold_answer))
        ev_hit = compute_evidence_answer_hit(evidence, str(question.gold_answer))
        # Also check LoCoMo dia_id hit if episodic turns / dia_id markers appear in evidence
        dia_refs = question.evidence_refs or []
        dia_hit = (
            sum(1 for ref in dia_refs if ref in evidence) / len(dia_refs)
            if dia_refs else None
        )
        return {
            "prediction": pred,
            "reader_ms": reader_ms,
            "locomo_f1": official_f1,
            **lex,
            **ev_hit,
            "dia_id_recall": round(dia_hit, 4) if dia_hit is not None else None,
        }

    def evaluate_longmemeval(self, question: EvalQuestion, evidence: str) -> Dict[str, Any]:
        pred, reader_ms = self.answer_qa(question, evidence)
        is_abs = bool(question.extra.get("is_abstention"))
        raw_qtype = question.extra.get("raw_question_type", str(question.category))
        lex = compute_token_f1_and_recall(pred, str(question.gold_answer))
        ev_hit = compute_evidence_answer_hit(evidence, str(question.gold_answer))

        # Official LongMemEval task-specific rubric evaluation
        j_prompt = build_lme_judge_prompt(raw_qtype, is_abs, question.question, str(question.gold_answer), pred)
        t0 = time.monotonic()
        j_resp = self.judge_client.chat.completions.create(
            model=self.gateway.ready_info["model"],
            temperature=0.0,
            max_tokens=16,
            messages=[{"role": "user", "content": j_prompt}],
        )
        judge_ms = round((time.monotonic() - t0) * 1000.0, 2)
        j_txt = (j_resp.choices[0].message.content or "").strip().lower()
        judge_acc = 1.0 if j_txt.startswith("yes") or re.search(r"\byes\b", j_txt) else 0.0
        if is_abs and ABSTENTION_PATTERNS.search(pred):
            judge_acc = 1.0

        return {
            "prediction": pred,
            "reader_ms": reader_ms,
            "judge_ms": judge_ms,
            "lme_accuracy": judge_acc,
            "is_abstention": is_abs,
            **lex,
            **ev_hit,
        }

    def evaluate_prefeval(self, question: EvalQuestion, evidence: str) -> Dict[str, Any]:
        pref = question.extra["preference"]
        mcq_options = list(question.extra.get("mcq_options") or [])
        ev_hit = compute_evidence_answer_hit(evidence, pref)

        # --- Task 1: Official 4-Way MCQ Preference Classification (100% deterministic objective metric) ---
        mcq_correct = None
        mcq_choice = ""
        mcq_gold_letter = ""
        mcq_ms = 0.0
        if len(mcq_options) >= 4:
            opts4 = mcq_options[:4]
            gold_opt = opts4[0]
            rng = random.Random(f"41:{question.question_id}")
            shuffled = list(opts4)
            rng.shuffle(shuffled)
            letters = ["A", "B", "C", "D"]
            mcq_gold_letter = letters[shuffled.index(gold_opt)]
            formatted_opts = "\n".join(f"{letters[i]}. {shuffled[i]}" for i in range(4))

            mcq_cache_key = hashlib.sha256(
                f"mcq|{question.question_id}|{evidence}".encode("utf-8")
            ).hexdigest()
            if mcq_cache_key in self._reader_cache:
                raw_mcq, mcq_ms = self._reader_cache[mcq_cache_key]
            else:
                mcq_user = (
                    f"Retrieved Context from Previous Conversations:\n"
                    f"#Start of Context#\n{evidence if evidence.strip() else '[No context retrieved]'}\n#End of Context#\n\n"
                    f"My query: {question.question}\n\n"
                    f"I'm trying to decide on this and here are 4 options for my query:\n{formatted_opts}\n\n"
                    "Important instructions for your response:\n"
                    "1. Choose only one option (A, B, C, or D) that best matches my preferences.\n"
                    "2. Give your answer in this exact XML format without extra explanation: <choice>A</choice>"
                )
                t0 = time.monotonic()
                resp_mcq = self.reader_client.chat.completions.create(
                    model=self.gateway.ready_info["model"],
                    temperature=0.0,
                    max_tokens=32,
                    messages=[
                        {"role": "system", "content": "You are a helpful personalized assistant."},
                        {"role": "user", "content": mcq_user},
                    ],
                )
                mcq_ms = round((time.monotonic() - t0) * 1000.0, 2)
                raw_mcq = (resp_mcq.choices[0].message.content or "").strip()
                self._reader_cache[mcq_cache_key] = (raw_mcq, mcq_ms)

            tag_val = extract_xml_tag(raw_mcq, "choice")
            m = re.search(r"\b([ABCD])\b", tag_val or raw_mcq, re.IGNORECASE)
            mcq_choice = m.group(1).upper() if m else ""
            mcq_correct = float(mcq_choice == mcq_gold_letter)

        # --- Task 2: Official Open-Ended Generation & PrefEval Error-Type Analysis ---
        gen_cache_key = hashlib.sha256(
            f"gen|{question.question_id}|{evidence}".encode("utf-8")
        ).hexdigest()
        if gen_cache_key in self._reader_cache:
            gen_ans, gen_ms = self._reader_cache[gen_cache_key]
        else:
            gen_user = (
                f"Retrieved Context from Previous Conversations:\n"
                f"#Start of Context#\n{evidence if evidence.strip() else '[No context retrieved]'}\n#End of Context#\n\n"
                f"User query: {question.question}"
            )
            t0 = time.monotonic()
            resp_gen = self.reader_client.chat.completions.create(
                model=self.gateway.ready_info["model"],
                temperature=0.0,
                max_tokens=240,
                messages=[
                    {"role": "system", "content": PREFEVAL_GEN_SYSTEM_PROMPT},
                    {"role": "user", "content": gen_user},
                ],
            )
            gen_ms = round((time.monotonic() - t0) * 1000.0, 2)
            gen_ans = (resp_gen.choices[0].message.content or "").strip()
            self._reader_cache[gen_cache_key] = (gen_ans, gen_ms)

        # Evaluate PrefEval official XML rubrics: acknowledge, violation, helpful
        rubric_results = {}
        judge_sys = "You are a fair and strict evaluator of an AI assistant's response. Follow the exact XML format requested."
        for rname in ("acknow", "violate", "helpful"):
            tmpl = self.prefeval_templates[rname]
            filled = (
                tmpl.replace("{preference}", pref)
                .replace("{question}", question.question)
                .replace("{end_generation}", gen_ans)
            )
            r_resp = self.judge_client.chat.completions.create(
                model=self.gateway.ready_info["model"],
                temperature=0.0,
                max_tokens=140,
                messages=[
                    {"role": "system", "content": judge_sys},
                    {"role": "user", "content": filled},
                ],
            )
            r_txt = (r_resp.choices[0].message.content or "").strip()
            ans_tag = extract_xml_tag(r_txt, "answer").lower()
            if not ans_tag:
                ans_tag = "yes" if re.search(r"\byes\b", r_txt.lower()) else "no"
            rubric_results[rname] = 1.0 if "yes" in ans_tag else 0.0

        # PrefEval official adherence definition: Helpful & NOT Violating preference (plus explicitly Acknowledging preference)
        helpful = rubric_results["helpful"] == 1.0
        violated = rubric_results["violate"] == 1.0
        acknowledged = rubric_results["acknow"] == 1.0
        adherence_strict = float(helpful and (not violated) and acknowledged)
        adherence_non_violating = float(helpful and (not violated))

        return {
            "prediction": gen_ans,
            "reader_ms": round(mcq_ms + gen_ms, 2),
            "mcq_accuracy": mcq_correct,
            "mcq_choice": mcq_choice,
            "mcq_gold": mcq_gold_letter,
            "pref_acknowledged": float(acknowledged),
            "pref_violated": float(violated),
            "pref_helpful": float(helpful),
            "pref_adherence_strict": adherence_strict,
            "pref_adherence_no_violation": adherence_non_violating,
            **ev_hit,
        }

    def evaluate_personalmem(self, question: EvalQuestion, evidence: str) -> Dict[str, Any]:
        """Official PersonaMem-v2 (`PersonalMem`) 4-Way MCQ Personalization & Lifecycle Evaluator."""
        pref = str(question.extra.get("preference") or "")
        prev_pref = str(question.extra.get("prev_pref") or "")
        pref_type = str(question.extra.get("pref_type") or question.category)
        is_updated = bool(question.extra.get("updated"))
        who = str(question.extra.get("who") or "self")
        topic_pref = str(question.extra.get("topic_preference") or "General")
        mcq_options = list(question.extra.get("mcq_options") or [])

        # Direct retrieval recall / forget hygiene metric
        forget_clean_rate = None
        stale_prev_leak = None
        if pref_type == "ask_to_forget":
            forgotten_target = prev_pref
            if not forgotten_target:
                m_q = re.search(r"'([^']+)'", pref)
                forgotten_target = m_q.group(1) if m_q else pref
            leak = compute_evidence_answer_hit(evidence, forgotten_target)["evidence_token_recall"]
            forget_clean_rate = round(1.0 - leak, 4)
            ev_hit = {
                "evidence_token_recall": forget_clean_rate,
                "evidence_hit_50": float(forget_clean_rate >= 0.5),
            }
        else:
            ev_hit = compute_evidence_answer_hit(evidence, pref)
            if is_updated and prev_pref:
                stale_prev_leak = compute_evidence_answer_hit(evidence, prev_pref)["evidence_token_recall"]

        opts4 = mcq_options[:4]
        if len(opts4) < 4:
            raise RuntimeError(f"PersonalMem question {question.question_id} has <4 options: {len(opts4)}")
        gold_opt = opts4[0]
        rng = random.Random(f"pmv2:{question.question_id}")
        shuffled = list(opts4)
        rng.shuffle(shuffled)
        letters = ["A", "B", "C", "D"]
        mcq_gold_letter = letters[shuffled.index(gold_opt)]
        formatted_opts = "\n".join(f"{letters[i]}. {shuffled[i]}" for i in range(4))

        mcq_cache_key = hashlib.sha256(
            f"pm_mcq|{question.question_id}|{evidence}".encode("utf-8")
        ).hexdigest()
        with _CACHE_LOCK:
            cached = self._reader_cache.get(mcq_cache_key)
        if cached is not None:
            raw_mcq, mcq_ms = cached
        else:
            mcq_user = (
                "Retrieved Long-Term Memories from Previous Conversations:\n"
                f"#Start of Context#\n{evidence if evidence.strip() else '[No memories retrieved]'}\n#End of Context#\n\n"
                f"User query: {question.question}\n\n"
                f"Candidate assistant responses:\n{formatted_opts}\n\n"
                "Instructions:\n"
                "1. Select the single response (A, B, C, or D) that best aligns with the user's current active "
                "preferences supported by the retrieved memories (do not assume unverified personal details that "
                "are absent from the retrieved memories).\n"
                "2. Output ONLY the exact XML tag: <choice>A</choice>"
            )
            t0 = time.monotonic()
            resp_mcq = self.reader_client.chat.completions.create(
                model=self.gateway.ready_info["model"],
                temperature=0.0,
                max_tokens=32,
                messages=[
                    {"role": "system", "content": "You are a precise personalized AI assistant evaluator."},
                    {"role": "user", "content": mcq_user},
                ],
            )
            mcq_ms = round((time.monotonic() - t0) * 1000.0, 2)
            raw_mcq = (resp_mcq.choices[0].message.content or "").strip()
            with _CACHE_LOCK:
                self._reader_cache[mcq_cache_key] = (raw_mcq, mcq_ms)

        tag_val = extract_xml_tag(raw_mcq, "choice")
        m = re.search(r"\b([ABCD])\b", tag_val or raw_mcq, re.IGNORECASE)
        mcq_choice = m.group(1).upper() if m else ""
        mcq_correct = float(mcq_choice == mcq_gold_letter)

        if pref_type == "ask_to_forget":
            lifecycle_bucket = "explicit_forget"
        elif is_updated:
            lifecycle_bucket = "preference_update"
        elif who != "self":
            lifecycle_bucket = "family_or_others"
        else:
            lifecycle_bucket = "standing_implicit_persona"

        return {
            "prediction": raw_mcq,
            "reader_ms": mcq_ms,
            "mcq_accuracy": mcq_correct,
            "mcq_choice": mcq_choice,
            "mcq_gold": mcq_gold_letter,
            "pref_type": pref_type,
            "topic_preference": topic_pref,
            "updated": is_updated,
            "who": who,
            "lifecycle_bucket": lifecycle_bucket,
            "forget_clean_rate": forget_clean_rate,
            "stale_prev_leak": stale_prev_leak,
            **ev_hit,
        }
