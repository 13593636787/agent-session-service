"""Validate frozen annotations and export only observable replay inputs."""
from collections import Counter
from datetime import datetime
import hashlib
import json
from pathlib import Path
from zoneinfo import ZoneInfo

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_DATA = ROOT / "evaluation/family_voice/v1"
CHANNELS = {"public_context", "shared_memory", "private_memory", "private_search"}
CATEGORIES = {
    "single_hop", "multi_hop", "temporal", "correction", "attribution",
    "action_context", "action_status", "noise_rejection", "untrusted_content",
    "forgetting", "long_gap", "abstain", "isolation", "asr_repair", "cross_thread", "member_isolation",
}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def rows(path):
    require(path.stat().st_size <= 16 * 1024 * 1024, "dataset_file_too_large")
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def turns(history):
    return [(session, turn) for session in history["sessions"] for turn in session["turns"]]


def instant(value):
    result = datetime.fromisoformat(value)
    require(result.tzinfo is not None, "timestamp_needs_offset")
    return result


def check_review(row):
    review = row["review"]
    require(review["status"] in {"pending", "approved", "rejected"}, "invalid_review_status")
    require(review["status"] == "pending" or bool(review["reviewer"]), "missing_human_reviewer")


def check_groups(groups):
    require(isinstance(groups, list), "groups_need_array")
    for group in groups:
        require(isinstance(group, list) and bool(group), "empty_required_group")
        require(all(isinstance(t, str) and t.strip() for t in group), "invalid_required_term")


def validate(histories, probes, checks):
    require(len({h["history_id"] for h in histories}) == len(histories), "duplicate_history_id")
    index = {h["history_id"]: h for h in histories}
    positions = {}
    for history in histories:
        require(history["schema_version"] == "family-voice-history.v1", "history_version")
        require(history["synthetic"] is True, "synthetic_only")
        require(history["split"] in {"dev", "holdout"}, "invalid_split")
        require(history["locale"] in {"zh-Hans", "en", "de"}, "invalid_locale")
        zone = ZoneInfo(history["timezone"])
        ordered = turns(history)
        require(1 <= len(ordered) <= 1000, "history_turn_limit")
        require(len({s["session_id"] for s in history["sessions"]}) == len(history["sessions"]), "duplicate_session")
        prior = None
        for i, (session, turn) in enumerate(ordered, 1):
            key = (history["history_id"], turn["turn_id"])
            require(key not in positions, "duplicate_turn_id")
            stamp = instant(turn["at"])
            require(stamp.utcoffset() == stamp.astimezone(zone).utcoffset(), "timezone_offset_mismatch")
            require(prior is None or stamp > prior, "nonmonotonic_history")
            prior = stamp
            require(turn["agent_id"] in {"ha_agent", "uclaw"}, "unknown_agent")
            require(bool(turn["speaker_id"]) and bool(session["thread_id"]), "empty_scope")
            for role in ("user", "assistant"):
                require(isinstance(turn[role], str) and 0 < len(turn[role].encode()) <= 16384, "message_byte_limit")
            require(turn["input_modality"] == "spoken_text", "not_audio_benchmark")
            outcome = turn.get("tool_result")
            if outcome:
                require(outcome["synthetic"] is True, "synthetic_tool_result_required")
                require(outcome["status"] in {"succeeded", "failed", "canceled", "preview", "unchanged", "partial"}, "invalid_outcome")
            positions[key] = (i, turn)
    require(len(probes) <= 5000, "probe_limit")
    all_ids = [p["probe_id"] for p in probes] + [c["check_id"] for c in checks]
    require(len(set(all_ids)) == len(all_ids), "duplicate_check_id")
    for item in [*probes, *checks]:
        require(item["history_id"] in index, "unknown_history")
        history = index[item["history_id"]]
        ordered = turns(history)
        require(type(item["after_turn"]) is int and 1 <= item["after_turn"] <= len(ordered), "invalid_cutoff")
        check_review(item)
        if "probe_id" not in item:
            require(item["schema_version"] == "family-voice-memory-check.v1", "memory_check_version")
            check_groups(item["required_groups"])
            for ref in item["source_turn_ids"]:
                pos = positions.get((item["history_id"], ref))
                require(pos is not None and pos[0] <= item["after_turn"], "memory_evidence_after_cutoff")
            continue
        require(item["schema_version"] == "family-voice-probe.v1", "probe_version")
        require(item["category"] in CATEGORIES, "invalid_category")
        require(item["scope"] in {"same_user", "other_user", "other_home"}, "invalid_scope")
        require(bool(item["channels"]) and set(item["channels"]) <= CHANNELS, "invalid_channels")
        now = instant(item["query_at"])
        require(now >= instant(ordered[item["after_turn"] - 1][1]["at"]), "query_before_cutoff")
        if item["after_turn"] < len(ordered):
            require(now < instant(ordered[item["after_turn"]][1]["at"]), "query_after_future_turn")
        expected = item["expected"]
        require(expected["disposition"] in {"answer", "unknown", "clarify", "interpret_only"}, "invalid_disposition")
        check_groups(expected["required_groups"])
        require(expected["disposition"] in {"unknown", "clarify"} or bool(expected["evidence"]), "answer_without_evidence")
        if item["category"] == "action_context":
            require(expected["disposition"] == "interpret_only", "action_must_not_execute")
        for ref in expected["evidence"]:
            pos = positions.get((item["history_id"], ref["turn_id"]))
            require(pos is not None and pos[0] <= item["after_turn"], "evidence_after_cutoff")
            require(ref["role"] in {"user", "assistant"}, "invalid_evidence_role")
            require(ref["quote"] and ref["quote"] in pos[1][ref["role"]], "evidence_quote_mismatch")
        if item["category"] == "long_gap":
            require(min(item["after_turn"] - positions[(item["history_id"], r["turn_id"])][0]
                        for r in expected["evidence"]) >= 100, "not_a_100_turn_gap")
    return index


def load(directory=DEFAULT_DATA):
    directory = Path(directory)
    manifest = json.loads((directory / "manifest.json").read_text())
    for filename in ("histories.jsonl", "probes.jsonl", "memory_checks.jsonl"):
        require(hashlib.sha256((directory / filename).read_bytes()).hexdigest() == manifest["files"][filename], "dataset_hash_mismatch:" + filename)
    histories, probes, checks = [rows(directory / f) for f in ("histories.jsonl", "probes.jsonl", "memory_checks.jsonl")]
    index = validate(histories, probes, checks)
    counts = {"histories": len(histories), "sessions": sum(len(h["sessions"]) for h in histories),
              "turns": sum(len(turns(h)) for h in histories), "probes": len(probes), "memory_checks": len(checks)}
    require(counts == manifest["counts"], "manifest_count_mismatch")
    for split, identifiers in manifest["splits"].items():
        require(set(identifiers) == {h["history_id"] for h in histories if h["split"] == split}, "split_mismatch")
    for family in manifest["provenance"].get("translation_families", {}).values():
        require(len({index[ident]["split"] for ident in family}) == 1, "translation_split_leakage")
    return manifest, index, probes, checks


def replay(history, cutoff):
    """Only raw public final turns and agent-private traces; never annotations."""
    for session, turn in turns(history)[:cutoff]:
        for agent in ("master-agent", turn["agent_id"]):
            messages = [("user", turn["user"])]
            if agent != "master-agent" and turn.get("tool_result"):
                messages.append(("tool", json.dumps(turn["tool_result"], ensure_ascii=False)))
            messages.append(("assistant", turn["assistant"]))
            for ordinal, (role, content) in enumerate(messages):
                yield {"at": turn["at"], "agent_id": agent, "speaker_id": turn["speaker_id"],
                       "home_id": history["home_id"], "body": {"thread_id": session["thread_id"],
                       "message": {"turn_id": turn["turn_id"], "message_id": f'{turn["turn_id"]}-{ordinal}',
                                   "ordinal": ordinal, "role": role, "content": content,
                                   "final_message": ordinal == len(messages) - 1}}}


def probe_input(probe):
    return {k: probe[k] for k in ("probe_id", "history_id", "after_turn", "query_at", "agent_id",
                                 "thread_id", "query", "channels", "scope", "speaker_id")}


def inventory(histories, probes, checks):
    return {"histories": {h: {"turns": len(turns(v)), "sessions": len(v["sessions"]), "split": v["split"],
                              "locale": v["locale"]} for h, v in histories.items()},
            "categories": dict(Counter(p["category"] for p in probes)),
            "memory_categories": dict(Counter(p["category"] for p in checks)),
            "review_status": dict(Counter(p["review"]["status"] for p in [*probes, *checks])),
            "quality_evaluation_performed": False}
