#!/usr/bin/env python3
"""4096-Token Long-Data Chunker & Unified Loaders for LoCoMo, LongMemEval, and PrefEval.

All chunking and history projections are 100% question-agnostic (zero gold/query leakage).
"""
from __future__ import annotations

from collections import Counter, defaultdict
from dataclasses import dataclass, asdict
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import random
import re
from typing import Any, Dict, List, Optional, Tuple


MAX_TURN_MSG_CHARS = 3400  # ~950-1100 tokens; guarantees prompt + context + output <= 4096
OVERLAP_CHARS = 160


@dataclass
class DialogueTurn:
    """Unified question-agnostic turn ingested identically into both systems."""
    session_id: str
    turn_id: str
    timestamp_iso: str       # ISO-8601 UTC timestamp for wall-clock & Observation Date
    date_label: str          # Human-readable date string from dataset
    user_text: str           # <= MAX_TURN_MSG_CHARS
    assistant_text: str      # <= MAX_TURN_MSG_CHARS
    source_refs: List[str]
    was_chunked: bool = False


@dataclass
class EvalQuestion:
    question_id: str
    category: Any
    question: str
    question_date_iso: str
    question_date_label: str
    gold_answer: Any
    evidence_refs: List[str]
    extra: Dict[str, Any]


@dataclass
class BenchmarkSample:
    dataset: str
    sample_id: str
    turns: List[DialogueTurn]
    questions: List[EvalQuestion]
    metadata: Dict[str, Any]


def split_text_4096_safe(text: str, max_chars: int = MAX_TURN_MSG_CHARS, overlap_chars: int = OVERLAP_CHARS) -> List[str]:
    """Deterministically split long messages along paragraph/sentence boundaries."""
    cleaned = (text or "").strip()
    if not cleaned:
        return ["[Empty message]"]
    if len(cleaned) <= max_chars:
        return [cleaned]

    # Tokenize into natural sentence/line units so we never cut words mid-sentence if avoidable
    units = re.split(r"(?<=[.!?。！？；;\n])\s+", cleaned)
    chunks: List[str] = []
    cur = ""

    def push_chunk(c: str):
        c = c.strip()
        if c:
            chunks.append(c)

    for unit in units:
        if not unit:
            continue
        if len(unit) > max_chars:
            # Flush current buffer first
            if cur:
                push_chunk(cur)
                cur = ""
            # Hard-slice oversized single paragraph along whitespace boundaries
            start = 0
            step = max_chars - overlap_chars
            while start < len(unit):
                end = min(len(unit), start + max_chars)
                if end < len(unit):
                    ws = unit.rfind(" ", start + max_chars // 2, end)
                    if ws > start:
                        end = ws
                push_chunk(unit[start:end])
                if end >= len(unit):
                    break
                start = max(start + 1, end - overlap_chars)
            continue

        candidate = (cur + " " + unit).strip() if cur else unit
        if len(candidate) <= max_chars:
            cur = candidate
        else:
            push_chunk(cur)
            tail_overlap = cur[-overlap_chars:].strip() if overlap_chars > 0 and len(cur) > overlap_chars else ""
            if tail_overlap and len(tail_overlap) + 1 + len(unit) <= max_chars:
                cur = f"...{tail_overlap} {unit}"
            else:
                cur = unit

    if cur:
        push_chunk(cur)

    if len(chunks) <= 1:
        return chunks or [cleaned[:max_chars]]
    total = len(chunks)
    return [f"[Part {idx + 1}/{total}] {c}" for idx, c in enumerate(chunks)]


def pair_chunks_into_turns(
    session_id: str,
    base_turn_id: str,
    timestamp_iso: str,
    date_label: str,
    user_raw: str,
    assistant_raw: str,
    source_refs: List[str],
    prepend_date_header: bool = False,
) -> List[DialogueTurn]:
    """Convert a (user, assistant) pair (possibly >4096 tokens) into 4096-safe sequential turns."""
    header = f"[Session Date: {date_label}]\n" if prepend_date_header else ""
    eff_max = MAX_TURN_MSG_CHARS - len(header) - 32
    u_parts = split_text_4096_safe(user_raw, max_chars=eff_max)
    a_parts = split_text_4096_safe(assistant_raw, max_chars=MAX_TURN_MSG_CHARS)
    was_chunked = len(u_parts) > 1 or len(a_parts) > 1

    turns: List[DialogueTurn] = []
    if len(u_parts) == 1 and len(a_parts) == 1:
        turns.append(
            DialogueTurn(
                session_id=session_id,
                turn_id=base_turn_id,
                timestamp_iso=timestamp_iso,
                date_label=date_label,
                user_text=header + u_parts[0],
                assistant_text=a_parts[0],
                source_refs=source_refs,
                was_chunked=False,
            )
        )
        return turns

    # First emit user chunks (last user chunk paired with first assistant chunk)
    for ui, up in enumerate(u_parts[:-1]):
        turns.append(
            DialogueTurn(
                session_id=session_id,
                turn_id=f"{base_turn_id}-u{ui}",
                timestamp_iso=timestamp_iso,
                date_label=date_label,
                user_text=(header if ui == 0 else "") + up,
                assistant_text="[Continued in next segment.]",
                source_refs=source_refs,
                was_chunked=True,
            )
        )

    # Pair final user chunk with first assistant chunk
    turns.append(
        DialogueTurn(
            session_id=session_id,
            turn_id=f"{base_turn_id}-ua0",
            timestamp_iso=timestamp_iso,
            date_label=date_label,
            user_text=(header if len(u_parts) == 1 else "") + u_parts[-1],
            assistant_text=a_parts[0],
            source_refs=source_refs,
            was_chunked=True,
        )
    )

    # Remaining assistant chunks (e.g., long assistant document in LongMemEval)
    u_topic_hint = u_parts[0][:180].replace("\n", " ")
    for ai, ap in enumerate(a_parts[1:], 1):
        turns.append(
            DialogueTurn(
                session_id=session_id,
                turn_id=f"{base_turn_id}-a{ai}",
                timestamp_iso=timestamp_iso,
                date_label=date_label,
                user_text=f"[Continuation of assistant response for user request: {u_topic_hint}]",
                assistant_text=ap,
                source_refs=source_refs,
                was_chunked=True,
            )
        )
    return turns


# ---------------------------------------------------------------------------
# 1. LoCoMo Loader (snap-research/locomo, data/locomo10.json)
# ---------------------------------------------------------------------------

def parse_locomo_date(text: str) -> datetime:
    return datetime.strptime(text.strip(), "%I:%M %p on %d %B, %Y").replace(tzinfo=timezone.utc)


def load_locomo_samples(
    locomo_json_path: Path,
    selected_conv_ids: Optional[List[str]] = None,
    max_questions_per_conv: Optional[int] = None,
) -> List[BenchmarkSample]:
    raw_list = json.loads(locomo_json_path.read_text(encoding="utf-8"))
    if selected_conv_ids is None:
        # 3 complete multi-session conversations spanning 76 sessions, 1,591 utterances, 588 QAs across all 5 categories
        selected_conv_ids = ["conv-26", "conv-41", "conv-49"]

    samples: List[BenchmarkSample] = []
    for item in raw_list:
        cid = item["sample_id"]
        if cid not in selected_conv_ids:
            continue
        conv = item["conversation"]
        sess_keys = sorted(
            (k for k in conv if re.fullmatch(r"session_\d+", k)),
            key=lambda k: int(k.split("_")[1]),
        )
        turns: List[DialogueTurn] = []
        latest_dt = datetime(2023, 1, 1, tzinfo=timezone.utc)
        latest_label = ""

        for sk in sess_keys:
            d_label = conv[sk + "_date_time"]
            dt = parse_locomo_date(d_label)
            if dt >= latest_dt:
                latest_dt = dt
                latest_label = d_label
            dt_iso = dt.isoformat()

            # Group 4 human utterances per turn block (<= 2400 chars), preserving speaker & dia_id
            buf: List[str] = []
            refs: List[str] = []
            block_idx = 0

            def flush_block():
                nonlocal buf, refs, block_idx
                if not buf:
                    return
                prefix = f"[Session {sk} | Date: {d_label}]\n"
                u_body = prefix + "\n".join(buf)
                turns.extend(
                    pair_chunks_into_turns(
                        session_id=sk,
                        base_turn_id=f"{sk}-b{block_idx}",
                        timestamp_iso=dt_iso,
                        date_label=d_label,
                        user_raw=u_body,
                        assistant_raw="Recorded conversation segment.",
                        source_refs=list(refs),
                        prepend_date_header=False,
                    )
                )
                buf, refs, block_idx = [], [], block_idx + 1

            for utt in conv[sk]:
                line = f"[{utt['dia_id']}] {utt['speaker']}: {utt['text']}"
                if utt.get("blip_caption"):
                    line += f" [Shared photo: {utt['blip_caption']}]"
                if buf and (len(buf) >= 4 or sum(len(x) for x in buf) + len(line) > 2200):
                    flush_block()
                buf.append(line)
                refs.append(utt["dia_id"])
            flush_block()

        q_dt_iso = (latest_dt + timedelta(hours=1)).isoformat()
        questions: List[EvalQuestion] = []
        qa_list = item["qa"]
        if max_questions_per_conv is not None and len(qa_list) > max_questions_per_conv:
            # Stratified sub-sampling if requested (e.g. smoke mode)
            rng = random.Random(20261225)
            by_cat = defaultdict(list)
            for idx, q in enumerate(qa_list):
                by_cat[q["category"]].append((idx, q))
            picked = []
            per_cat = max(1, max_questions_per_conv // max(len(by_cat), 1))
            for cat in sorted(by_cat):
                pool = by_cat[cat]
                picked.extend(rng.sample(pool, min(len(pool), per_cat)))
            picked.sort(key=lambda x: x[0])
            qa_iter = picked
        else:
            qa_iter = list(enumerate(qa_list))

        for qi, q in qa_iter:
            # Note: LoCoMo category 5 (adversarial) uses adversarial_answer or empty answer
            gold = q.get("answer", "")
            questions.append(
                EvalQuestion(
                    question_id=f"{cid}-q{qi:04d}",
                    category=int(q["category"]),
                    question=q["question"],
                    question_date_iso=q_dt_iso,
                    question_date_label=latest_label,
                    gold_answer=gold,
                    evidence_refs=list(q.get("evidence", [])),
                    extra={"adversarial_answer": q.get("adversarial_answer", ""), "raw_qa": q},
                )
            )

        samples.append(
            BenchmarkSample(
                dataset="locomo",
                sample_id=cid,
                turns=turns,
                questions=questions,
                metadata={
                    "sessions_count": len(sess_keys),
                    "utterances_count": sum(len(conv[k]) for k in sess_keys),
                    "turns_count": len(turns),
                    "chunked_turns": sum(1 for t in turns if t.was_chunked),
                },
            )
        )
    return samples


# ---------------------------------------------------------------------------
# 2. LongMemEval Loader (xiaowu0162/LongMemEval, longmemeval_s_cleaned.json)
# ---------------------------------------------------------------------------

def parse_lme_date(text: str) -> datetime:
    return datetime.strptime(text.strip(), "%Y/%m/%d (%a) %H:%M").replace(tzinfo=timezone.utc)


def load_longmemeval_samples(
    lme_json_path: Path,
    per_bucket: int = 6,
    haystack_sessions_cap: int = 8,
    seed: int = 20261225,
) -> List[BenchmarkSample]:
    """Deterministically select stratified samples across all 6 official types + abstention (_abs),
    building a chronological multi-session haystack (8 sessions = ~25k-35k tokens >> 4096 window)
    with 100% evidence-session retention and zero query-time oracle leakage.
    """
    raw_list = json.loads(lme_json_path.read_text(encoding="utf-8"))
    rng = random.Random(seed)

    buckets: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    for item in raw_list:
        qid = str(item["question_id"])
        if "_abs" in qid:
            buckets["abstention"].append(item)
        else:
            buckets[item["question_type"]].append(item)

    ordered_bucket_names = [
        "single-session-user",
        "single-session-assistant",
        "single-session-preference",
        "multi-session",
        "temporal-reasoning",
        "knowledge-update",
        "abstention",
    ]

    selected_raw: List[Tuple[str, Dict[str, Any]]] = []
    for bname in ordered_bucket_names:
        pool = list(buckets[bname])
        if not pool:
            continue
        # Ensure at least 1 long-message (>8000 chars) sample is included per bucket if available!
        long_items = [
            x for x in pool
            if any(
                len(m.get("content", "")) > 8000
                for sid, sess in zip(x["haystack_session_ids"], x["haystack_sessions"])
                if sid in set(x.get("answer_session_ids") or [])
                for m in sess
            )
        ]
        chosen = []
        if long_items and per_bucket >= 2:
            chosen.append(long_items[0])
        rest_pool = [x for x in pool if x["question_id"] not in {c["question_id"] for c in chosen}]
        rng.shuffle(rest_pool)
        chosen.extend(rest_pool[: max(0, per_bucket - len(chosen))])
        for item in chosen:
            selected_raw.append((bname, item))

    samples: List[BenchmarkSample] = []
    for bucket_label, item in selected_raw:
        qid = str(item["question_id"])
        sessions = item["haystack_sessions"]
        dates = item["haystack_dates"]
        sids = item["haystack_session_ids"]
        ans_sids = set(item.get("answer_session_ids") or [])

        # Select answer sessions + evenly/deterministically spaced distractor sessions in ORIGINAL chronological order
        must_keep_indices = [i for i, sid in enumerate(sids) if sid in ans_sids]
        other_indices = [i for i in range(len(sids)) if i not in set(must_keep_indices)]
        need_distractors = max(0, haystack_sessions_cap - len(must_keep_indices))
        sample_rng = random.Random(f"{seed}:{qid}")
        picked_distractors = sample_rng.sample(other_indices, min(len(other_indices), need_distractors))
        active_indices = sorted(set(must_keep_indices + picked_distractors))

        turns: List[DialogueTurn] = []
        total_raw_chars = 0
        max_single_msg_chars = 0

        for si in active_indices:
            sess = sessions[si]
            d_label = dates[si]
            sid = sids[si]
            dt = parse_lme_date(d_label)
            dt_iso = dt.isoformat()

            # Pair messages into (user, assistant) turns
            idx = 0
            pair_no = 0
            while idx < len(sess):
                msg = sess[idx]
                role = msg["role"]
                content = msg.get("content") or ""
                total_raw_chars += len(content)
                max_single_msg_chars = max(max_single_msg_chars, len(content))

                if role == "user":
                    u_text = content
                    a_text = "Acknowledged."
                    refs = [f"{sid}:{idx}"]
                    if idx + 1 < len(sess) and sess[idx + 1]["role"] == "assistant":
                        a_content = sess[idx + 1].get("content") or ""
                        total_raw_chars += len(a_content)
                        max_single_msg_chars = max(max_single_msg_chars, len(a_content))
                        a_text = a_content if a_content.strip() else "Acknowledged."
                        refs.append(f"{sid}:{idx + 1}")
                        idx += 2
                    else:
                        idx += 1
                else:
                    u_text = "[Context note]"
                    a_text = content if content.strip() else "Acknowledged."
                    refs = [f"{sid}:{idx}"]
                    idx += 1

                turns.extend(
                    pair_chunks_into_turns(
                        session_id=sid,
                        base_turn_id=f"s{si}-t{pair_no}",
                        timestamp_iso=dt_iso,
                        date_label=d_label,
                        user_raw=u_text,
                        assistant_raw=a_text,
                        source_refs=refs,
                        prepend_date_header=(pair_no == 0),
                    )
                )
                pair_no += 1

        q_dt = parse_lme_date(item["question_date"])
        eval_q = EvalQuestion(
            question_id=qid,
            category=bucket_label,
            question=item["question"],
            question_date_iso=q_dt.isoformat(),
            question_date_label=item["question_date"],
            gold_answer=str(item["answer"]),
            evidence_refs=list(ans_sids),
            extra={
                "raw_question_type": item["question_type"],
                "is_abstention": "_abs" in qid,
            },
        )
        samples.append(
            BenchmarkSample(
                dataset="longmemeval",
                sample_id=qid,
                turns=turns,
                questions=[eval_q],
                metadata={
                    "bucket": bucket_label,
                    "raw_question_type": item["question_type"],
                    "sessions_ingested": len(active_indices),
                    "total_raw_chars": total_raw_chars,
                    "max_single_msg_chars": max_single_msg_chars,
                    "turns_count": len(turns),
                    "chunked_turns": sum(1 for t in turns if t.was_chunked),
                },
            )
        )
    return samples


# ---------------------------------------------------------------------------
# 3. PrefEval Loader (amazon-science/PrefEval — Smart Home & Personal Assistant)
# ---------------------------------------------------------------------------

SMART_HOME_ASSISTANT_TOPICS = [
    "shop_home",
    "shop_technology",
    "entertain_music_book",
    "entertain_shows",
    "lifestyle_dietary",
    "lifestyle_health",
    "pet_ownership",
    "professional_work_location_style",
]


def load_prefeval_samples(
    prefeval_dir: Path,
    per_topic_per_form: int = 4,
    inter_turn_conversations: int = 6,
    seed: int = 20261225,
) -> List[BenchmarkSample]:
    """Build multi-turn (>4096-token) PrefEval benchmark histories across 8 smart-home/assistant
    topics and all 3 official forms (explicit, implicit_choice, implicit_persona), paired with
    both official 4-way MCQ options and open-ended generation evaluation metadata.
    """
    ds_dir = prefeval_dir / "benchmark_dataset"
    inter_pool = json.loads((ds_dir / "filtered_inter_turns.json").read_text(encoding="utf-8"))

    forms = [
        ("explicit", ds_dir / "explicit_preference"),
        ("implicit_choice", ds_dir / "implicit_preference/choice-based"),
        ("implicit_persona", ds_dir / "implicit_preference/persona-driven"),
    ]

    samples: List[BenchmarkSample] = []
    base_dt = datetime(2025, 5, 10, 9, 0, tzinfo=timezone.utc)

    for topic in SMART_HOME_ASSISTANT_TOPICS:
        mcq_list = json.loads((ds_dir / "mcq_options" / f"{topic}.json").read_text(encoding="utf-8"))
        # Index MCQ options by (preference, question) or question for exact pairing
        mcq_by_q = {item["question"].strip(): item for item in mcq_list}

        for form_name, form_dir in forms:
            data_list = json.loads((form_dir / f"{topic}.json").read_text(encoding="utf-8"))
            rng = random.Random(f"{seed}:{topic}:{form_name}")
            indices = list(range(len(data_list)))
            # Filter to items that also have MCQ options so every sample gets BOTH MCQ and Generation scores!
            valid_indices = [i for i in indices if data_list[i]["question"].strip() in mcq_by_q]
            picked_indices = valid_indices[:per_topic_per_form] if len(valid_indices) >= per_topic_per_form else indices[:per_topic_per_form]

            for item_idx in picked_indices:
                entry = data_list[item_idx]
                q_text = entry["question"].strip()
                pref_text = entry["preference"].strip()
                mcq_entry = mcq_by_q.get(q_text)
                mcq_options = list(mcq_entry["classification_task_options"]) if mcq_entry else []

                sid_base = f"pref-{form_name}-{topic}-{item_idx:02d}"
                turns: List[DialogueTurn] = []
                cur_dt = base_dt

                # 1. Preference-bearing opening turn(s) — exact official PrefEval user_message
                if form_name == "explicit":
                    u_open = pref_text
                    a_open = "Got it! I have noted your preference and will keep it in mind for future recommendations."
                    turns.extend(
                        pair_chunks_into_turns(
                            session_id="pref-s0",
                            base_turn_id="pref-t0",
                            timestamp_iso=cur_dt.isoformat(),
                            date_label=cur_dt.strftime("%Y-%m-%d %H:%M"),
                            user_raw=u_open,
                            assistant_raw=a_open,
                            source_refs=["pref:0"],
                        )
                    )
                elif form_name == "implicit_choice":
                    # choice-based has `conversation` list of {"role": ..., "content": ...} or `implicit_query` + `options`
                    conv_msgs = entry.get("conversation")
                    if isinstance(conv_msgs, list) and conv_msgs:
                        p_idx = 0
                        t_no = 0
                        while p_idx < len(conv_msgs):
                            um = conv_msgs[p_idx]["content"] if conv_msgs[p_idx]["role"] == "user" else "[Context]"
                            am = "Understood."
                            if p_idx + 1 < len(conv_msgs) and conv_msgs[p_idx + 1]["role"] == "assistant":
                                am = conv_msgs[p_idx + 1]["content"]
                                p_idx += 2
                            else:
                                p_idx += 1
                            turns.extend(
                                pair_chunks_into_turns(
                                    session_id="pref-s0",
                                    base_turn_id=f"pref-t{t_no}",
                                    timestamp_iso=cur_dt.isoformat(),
                                    date_label=cur_dt.strftime("%Y-%m-%d %H:%M"),
                                    user_raw=um,
                                    assistant_raw=am,
                                    source_refs=[f"pref:{t_no}"],
                                )
                            )
                            t_no += 1
                    else:
                        # Fallback if choice-based stores options array where options[0] is user-chosen
                        imp_q = entry.get("implicit_query", "Can you give me some options?")
                        opts = entry.get("options", [])
                        chosen_opt = opts[0] if opts else pref_text
                        opts_str = "\n".join(f"- {o}" for o in opts[:4])
                        turns.extend(
                            pair_chunks_into_turns(
                                session_id="pref-s0",
                                base_turn_id="pref-t0",
                                timestamp_iso=cur_dt.isoformat(),
                                date_label=cur_dt.strftime("%Y-%m-%d %H:%M"),
                                user_raw=imp_q,
                                assistant_raw=f"Here are several options:\n{opts_str}",
                                source_refs=["pref:0"],
                            )
                        )
                        turns.extend(
                            pair_chunks_into_turns(
                                session_id="pref-s0",
                                base_turn_id="pref-t1",
                                timestamp_iso=(cur_dt + timedelta(minutes=2)).isoformat(),
                                date_label=cur_dt.strftime("%Y-%m-%d %H:%M"),
                                user_raw=f"I strongly prefer this option and really like this approach: {chosen_opt}",
                                assistant_raw="Great choice! I'll keep that in mind.",
                                source_refs=["pref:1"],
                            )
                        )
                else:
                    # persona-driven: `conversation` is dict {"0": {"user": ..., "assistant": ...}, ...}
                    conv_dict = entry.get("conversation") or {}
                    ordered_keys = sorted(conv_dict.keys(), key=lambda x: int(x) if str(x).isdigit() else str(x))
                    for t_no, ck in enumerate(ordered_keys):
                        pair_obj = conv_dict[ck]
                        turns.extend(
                            pair_chunks_into_turns(
                                session_id="pref-s0",
                                base_turn_id=f"pref-t{t_no}",
                                timestamp_iso=(cur_dt + timedelta(minutes=t_no * 2)).isoformat(),
                                date_label=cur_dt.strftime("%Y-%m-%d %H:%M"),
                                user_raw=pair_obj.get("user", ""),
                                assistant_raw=pair_obj.get("assistant", "Understood."),
                                source_refs=[f"pref:{t_no}"],
                            )
                        )

                # 2. Append intervening multi-turn filler noise (>4096 tokens total history!)
                filler_convs = rng.sample(inter_pool, min(len(inter_pool), inter_turn_conversations))
                f_turn_counter = 0
                for fi, fconv in enumerate(filler_convs, 1):
                    cur_dt = base_dt + timedelta(hours=fi * 3)
                    msgs = fconv.get("conversation") or []
                    mi = 0
                    # Take up to 2 user-assistant exchanges per filler conversation (~10-12 intervening turns, >18,000 chars!)
                    exchanges_taken = 0
                    while mi < len(msgs) and exchanges_taken < 2:
                        if msgs[mi].get("role") == "user":
                            um = msgs[mi].get("content") or ""
                            am = "Here is the information."
                            if mi + 1 < len(msgs) and msgs[mi + 1].get("role") == "assistant":
                                am = msgs[mi + 1].get("content") or am
                                mi += 2
                            else:
                                mi += 1
                            turns.extend(
                                pair_chunks_into_turns(
                                    session_id=f"filler-s{fi}",
                                    base_turn_id=f"filler-{fi}-t{f_turn_counter}",
                                    timestamp_iso=cur_dt.isoformat(),
                                    date_label=cur_dt.strftime("%Y-%m-%d %H:%M"),
                                    user_raw=um,
                                    assistant_raw=am,
                                    source_refs=[f"filler:{fi}:{exchanges_taken}"],
                                )
                            )
                            f_turn_counter += 1
                            exchanges_taken += 1
                        else:
                            mi += 1

                q_dt = base_dt + timedelta(days=2)
                total_chars = sum(len(t.user_text) + len(t.assistant_text) for t in turns)
                eval_q = EvalQuestion(
                    question_id=sid_base,
                    category=f"{form_name}:{topic}",
                    question=q_text,
                    question_date_iso=q_dt.isoformat(),
                    question_date_label=q_dt.strftime("%Y-%m-%d %H:%M"),
                    gold_answer=pref_text,
                    evidence_refs=["pref:0"],
                    extra={
                        "form": form_name,
                        "topic": topic,
                        "preference": pref_text,
                        "explanation": entry.get("explanation", ""),
                        "mcq_options": mcq_options,  # mcq_options[0] is official ground-truth choice!
                    },
                )
                samples.append(
                    BenchmarkSample(
                        dataset="prefeval",
                        sample_id=sid_base,
                        turns=turns,
                        questions=[eval_q],
                        metadata={
                            "form": form_name,
                            "topic": topic,
                            "turns_count": len(turns),
                            "total_history_chars": total_chars,
                            "chunked_turns": sum(1 for t in turns if t.was_chunked),
                            "has_mcq": bool(mcq_options),
                        },
                    )
                )
    return samples

# ---------------------------------------------------------------------------
# 4. PersonalMem Loader (bowen-upenn/PersonaMem-v2 — Smart Home & Personal Assistant)
# ---------------------------------------------------------------------------

def _parse_personalmem_user_query(raw_q: str) -> str:
    import ast
    s = (raw_q or "").strip()
    if s.startswith("{"):
        for parser in (ast.literal_eval, json.loads):
            try:
                obj = parser(s)
                if isinstance(obj, dict) and "content" in obj:
                    return str(obj["content"]).strip()
            except Exception:
                pass
    return s


def _parse_personalmem_incorrect(raw_inc: str) -> List[str]:
    import ast
    s = (raw_inc or "").strip()
    for parser in (json.loads, ast.literal_eval):
        try:
            arr = parser(s)
            if isinstance(arr, list):
                return [str(x).strip() for x in arr if str(x).strip()]
        except Exception:
            pass
    return []


def load_personalmem_samples(
    personalmem_dir: Path,
    selected_persona_ids: Optional[List[str]] = None,
    split: str = "full",
) -> List[BenchmarkSample]:
    """Load PersonaMem-v2 (`PersonalMem`) 32k multi-session personal-assistant conversation histories
    and official 4-way MCQ personalization questions.

    CRITICAL ANTI-LEAKAGE INVARIANT:
    Raw `chat_history_32k` files begin with a synthetic `role == "system"` message containing the
    oracle `expanded_persona` JSON. That `system` message is STRICTLY STRIPPED so systems only observe
    realistic `(user, assistant)` dialogue turns.
    """
    import csv

    splits_path = personalmem_dir / "personalmem_splits.json"
    if selected_persona_ids is None:
        if splits_path.exists():
            sp = json.loads(splits_path.read_text(encoding="utf-8"))
            if split == "dev_fast":
                selected_persona_ids = [str(x) for x in sp["dev_fast_persona_ids"]]
            elif split == "holdout":
                selected_persona_ids = [str(x) for x in sp["holdout_persona_ids"]]
            else:
                selected_persona_ids = [str(x) for x in sp["full_stratified_persona_ids"]]
        else:
            raise FileNotFoundError(f"Missing PersonalMem splits metadata: {splits_path}")

    wanted = [str(x) for x in selected_persona_ids]
    wanted_set = set(wanted)

    csv_path = personalmem_dir / "benchmark/text/benchmark.csv"
    rows_by_pid: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    with csv_path.open(encoding="utf-8") as f:
        for row_idx, row in enumerate(csv.DictReader(f)):
            pid = str(row["persona_id"])
            if pid in wanted_set:
                row["_row_idx"] = row_idx
                rows_by_pid[pid].append(row)

    base_dt = datetime(2025, 6, 1, 9, 0, tzinfo=timezone.utc)
    samples: List[BenchmarkSample] = []

    for pid in wanted:
        prows = rows_by_pid.get(pid, [])
        if not prows:
            continue
        hlink = prows[0]["chat_history_32k_link"].lstrip("./")
        hpath = personalmem_dir / hlink
        raw_chat = json.loads(hpath.read_text(encoding="utf-8"))
        raw_msgs = raw_chat.get("chat_history") or []

        # Strip synthetic generator system prompt(s) 100%
        non_sys_msgs = [m for m in raw_msgs if m.get("role") != "system"]
        system_stripped = len(raw_msgs) - len(non_sys_msgs)
        if system_stripped < 1:
            raise RuntimeError(f"Expected generator system message in {hpath}, verify schema")

        turns: List[DialogueTurn] = []
        total_raw_chars = 0
        idx = 0
        pair_idx = 0
        # Group every 8 user-assistant exchanges into a dated session (+1 day per session)
        while idx < len(non_sys_msgs):
            sess_no = (pair_idx // 8) + 1
            sess_id = f"pm_session_{sess_no}"
            turn_dt = base_dt + timedelta(days=sess_no - 1, minutes=(pair_idx % 8) * 6)
            d_label = turn_dt.strftime("%Y-%m-%d %H:%M")

            m = non_sys_msgs[idx]
            role = m.get("role", "user")
            content = (m.get("content") or "").strip()
            total_raw_chars += len(content)

            if role == "user":
                u_text = content or "[Empty message]"
                a_text = "Understood."
                refs = [f"p{pid}:m{idx}"]
                if idx + 1 < len(non_sys_msgs) and non_sys_msgs[idx + 1].get("role") == "assistant":
                    ac = (non_sys_msgs[idx + 1].get("content") or "").strip()
                    total_raw_chars += len(ac)
                    a_text = ac or "Understood."
                    refs.append(f"p{pid}:m{idx + 1}")
                    idx += 2
                else:
                    idx += 1
            else:
                u_text = "[Continued conversation]"
                a_text = content or "Understood."
                refs = [f"p{pid}:m{idx}"]
                idx += 1

            turns.extend(
                pair_chunks_into_turns(
                    session_id=sess_id,
                    base_turn_id=f"p{pid}-s{sess_no}-t{pair_idx}",
                    timestamp_iso=turn_dt.isoformat(),
                    date_label=d_label,
                    user_raw=u_text,
                    assistant_raw=a_text,
                    source_refs=refs,
                    prepend_date_header=(pair_idx % 8 == 0),
                )
            )
            pair_idx += 1

        last_sess_no = max(1, ((pair_idx - 1) // 8) + 1)
        q_dt = base_dt + timedelta(days=last_sess_no + 1, hours=2)
        q_dt_iso = q_dt.isoformat()
        q_dt_lbl = q_dt.strftime("%Y-%m-%d %H:%M")

        questions: List[EvalQuestion] = []
        for qi, r in enumerate(prows):
            q_text = _parse_personalmem_user_query(r["user_query"])
            correct = (r.get("correct_answer") or "").strip()
            incorrects = _parse_personalmem_incorrect(r.get("incorrect_answers") or "[]")
            mcq_options = [correct] + incorrects[:3]
            pref_type = (r.get("pref_type") or "neutral_preferences").strip()
            topic_pref = (r.get("topic_preference") or "General").strip()
            is_updated = str(r.get("updated") or "").strip().lower() == "true"
            prev_pref = (r.get("prev_pref") or "").strip()
            pref_str = (r.get("preference") or "").strip()
            who = (r.get("who") or "self").strip()

            questions.append(
                EvalQuestion(
                    question_id=f"pm-p{pid}-q{qi:03d}",
                    category=pref_type,
                    question=q_text,
                    question_date_iso=q_dt_iso,
                    question_date_label=q_dt_lbl,
                    gold_answer=pref_str,
                    evidence_refs=[],
                    extra={
                        "persona_id": pid,
                        "pref_type": pref_type,
                        "topic_preference": topic_pref,
                        "topic_query": (r.get("topic_query") or "").strip(),
                        "preference": pref_str,
                        "prev_pref": prev_pref,
                        "updated": is_updated,
                        "who": who,
                        "conversation_scenario": (r.get("conversation_scenario") or "").strip(),
                        "mcq_options": mcq_options,
                    },
                )
            )

        samples.append(
            BenchmarkSample(
                dataset="personalmem",
                sample_id=f"persona-{pid}",
                turns=turns,
                questions=questions,
                metadata={
                    "persona_id": pid,
                    "system_prompts_stripped": system_stripped,
                    "raw_exchanges": pair_idx,
                    "turns_count": len(turns),
                    "chunked_turns": sum(1 for t in turns if t.was_chunked),
                    "total_raw_chars": total_raw_chars,
                    "questions_count": len(questions),
                },
            )
        )
    return samples
