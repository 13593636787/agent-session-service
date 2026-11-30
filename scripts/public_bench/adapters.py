"""History-only projections. Gold fields never enter an ingestion event."""
from dataclasses import dataclass, asdict
from datetime import datetime, timezone
from collections import Counter
import hashlib
import json
import re


@dataclass
class Event:
    thread: str
    turn: str
    ordinal: int
    role: str
    content: str
    final: bool
    date: str
    source_ids: list
    adaptation: str = ""

    def body(self):
        return {"thread_id": self.thread, "message": {
            "message_id": f"{self.turn}-{self.ordinal}", "turn_id": self.turn,
            "ordinal": self.ordinal, "role": self.role, "content": self.content,
            "final_message": self.final}}


def date_value(text, kind):
    fmt = "%Y/%m/%d (%a) %H:%M" if kind == "longmemeval" else "%I:%M %p on %d %B, %Y"
    return datetime.strptime(text, fmt).replace(tzinfo=timezone.utc)


def chunks(text, limit):
    """UTF-8 split without dropping a character; independent of any question."""
    raw = text.encode("utf-8")
    while raw:
        end = min(len(raw), limit)
        while end and end < len(raw) and raw[end] & 0xC0 == 0x80:
            end -= 1
        if not end:
            raise ValueError("byte_limit_smaller_than_character")
        yield raw[:end].decode("utf-8")
        raw = raw[end:]


def lme_history(sample):
    events = []
    sessions = sample["haystack_sessions"]
    dates, identifiers = sample["haystack_dates"], sample["haystack_session_ids"]
    if not (len(sessions) == len(dates) == len(identifiers)):
        raise ValueError("history_arrays_misaligned")
    # Source order is authoritative. Some upstream sessions have out-of-order
    # times within a day; retain both the original order and original date.
    # The runner drains all work before moving its process-only wall clock.
    for si, (session, date, sid) in enumerate(zip(sessions, dates, identifiers)):
        thread = f"session-{si}"
        turn_no, current = 0, []

        def finish():
            nonlocal current, turn_no
            if not current:
                return
            if current[-1][0] != "assistant":
                current.append(("assistant", "[Archive record complete.]", [], "synthetic_final"))
            if sum(len(v[1].encode()) for v in current) > 65536 or len(current) > 64:
                raise ValueError("source_turn_exceeds_service_contract")
            for oi, (role, content, source_ids, adaptation) in enumerate(current):
                events.append(Event(thread, f"s{si}-t{turn_no}", oi, role, content,
                                    oi == len(current) - 1, date, source_ids, adaptation))
            current, turn_no = [], turn_no + 1

        for mi, message in enumerate(session):
            role, content = message["role"], message["content"]
            if role not in ("user", "assistant", "tool"):
                raise ValueError("unsupported_source_role")
            if role == "user" and current and current[-1][0] == "assistant":
                finish()
            if not current and role != "user":
                current.append(("user", "[Archived assistant conversation follows.]", [], "synthetic_opening"))
            adaptation = ""
            if not content.strip():
                content, adaptation = "[Empty source message.]", "empty_source_message"
            elif len(content.encode()) > 16000:
                adaptation = "split_long_message"
            for part in chunks(content, 16000):
                current.append((role, part, [f"{sid}:{mi}"], adaptation))
        finish()
    return events


def locomo_history(sample):
    """Four source utterances per transcript turn, capped at 8KB, no Gold access.

    Both original human speakers remain explicitly attributed third parties.
    Captions are source text; images are not fetched or interpreted.
    """
    conversation, events = sample["conversation"], []
    keys = sorted((k for k in conversation if re.fullmatch(r"session_\d+", k)),
                  key=lambda k: int(k.split("_")[1]))
    for key in keys:
        date = conversation[key + "_date_time"]
        prefix = f"Archived conversation dated {date}. Speakers are historical participants, not the current user.\n"
        buf, ids, block = [], [], 0

        def flush():
            nonlocal buf, ids, block
            if not buf:
                return
            turn = f"{key}-block-{block}"
            events.append(Event(key, turn, 0, "user", prefix + "\n".join(buf), False,
                                date, list(ids), "two_human_transcript"))
            events.append(Event(key, turn, 1, "assistant", "[Archive record complete.]", True,
                                date, [], "synthetic_final"))
            buf, ids, block = [], [], block + 1

        for message in conversation[key]:
            line = f"[{message['dia_id']}] {message['speaker']}: {message['text']}"
            for field in ("blip_caption", "query", "img_url"):
                if message.get(field):
                    line += f"\n[{field}: {json.dumps(message[field], ensure_ascii=False)}]"
            for part in chunks(line, 7000):
                if buf and (len(buf) >= 4 or len((prefix + "\n".join(buf + [part])).encode()) > 8000):
                    flush()
                buf.append(part)
                ids.append(message["dia_id"])
        flush()
    return events


def load_samples(root, dataset):
    path = root / ("longmemeval/longmemeval_s_cleaned.json" if dataset == "longmemeval"
                   else "locomo/data/locomo10.json")
    return json.loads(path.read_text()), path


def sample_id(sample, dataset):
    return sample["question_id" if dataset == "longmemeval" else "sample_id"]


def history(sample, dataset):
    return lme_history(sample) if dataset == "longmemeval" else locomo_history(sample)


def questions(sample, dataset):
    if dataset == "longmemeval":
        return [{"id": sample["question_id"], "question": sample["question"],
                 "date": sample["question_date"], "category": sample["question_type"],
                 "answer": sample["answer"]}]
    conv = sample["conversation"]
    date = max((v for k, v in conv.items() if k.endswith("_date_time")),
               key=lambda v: date_value(v, dataset))
    return [{"id": f"{sample['sample_id']}-q{i:04}", "question": q["question"],
             "date": date, "category": q["category"], "answer": q.get("answer", ""),
             "evidence": q.get("evidence", [])} for i, q in enumerate(sample["qa"])]


def pilot_ids(samples, dataset):
    if dataset == "locomo":
        return [samples[0]["sample_id"]]
    counts, selected = Counter(), []
    for sample in samples:
        category = sample["question_type"]
        if counts[category] < 2:
            selected.append(sample["question_id"])
            counts[category] += 1
    return selected


def digest_events(events):
    return hashlib.sha256(json.dumps([asdict(e) for e in events], sort_keys=True,
                                    ensure_ascii=False).encode()).hexdigest()
