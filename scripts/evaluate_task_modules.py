#!/usr/bin/env python3
"""Evaluate extract_public, extract_private and dream contracts with bounded model calls.

The runner is intentionally serial by default (maximum four workers when explicitly
requested). It records raw model output and semantic failures; it never changes a
fixture to make a result pass.
"""
import argparse
import hashlib
import json
import math
import re
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from evaluate_live import UDS

try:
    import json_repair
except ImportError:  # Reported only when the model-evaluation path is used.
    json_repair = None

ROOT = Path(__file__).resolve().parents[1]
TASKS = {
    "public": ("extract_public_memory", ROOT / "evaluation/task2_public_memory.jsonl"),
    "private": ("extract_private_memory", ROOT / "evaluation/task3_private_memory.jsonl"),
    "dream": ("dream_consolidate", ROOT / "evaluation/task4_dream.jsonl"),
}
ALLOWED_CATEGORIES = {"device_aliases", "clarification_defaults", "media_preferences", "volume_preference", "locale_preference", "reply_preferences"}
BASE_PRIVATE = {"operation", "target_ids", "text", "evidence", "recall_triggers"}


def _unique_object(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate_key")
        value[key] = item
    return value


def load_model_json(content):
    """Strict load, then the standard jsonrepair parser, then strict load again.

    The second strict pass applies the unique-key loader to the repaired text;
    ``check`` then applies the task's owning schema.  The production Rust path
    performs the same strict reparse with a duplicate-preserving repairer.
    """
    try:
        return json.loads(content, object_pairs_hook=_unique_object), False
    except (json.JSONDecodeError, ValueError):
        if json_repair is None:
            raise RuntimeError(
                "json-repair is required for model evaluation; install "
                "scripts/task_eval_requirements.txt"
            )
    repaired = json_repair.repair_json(
        content, return_objects=False, skip_json_loads=True, strict=False
    )
    return json.loads(repaired, object_pairs_hook=_unique_object), True


def _as_list(value):
    if value is None:
        return []
    return value if isinstance(value, list) else [value]


def _string_list(value):
    values = _as_list(value)
    return [v if isinstance(v, str) else str(v) for v in values if isinstance(v, (str, int, float, bool))]


def _loose_string(value):
    if isinstance(value, str):
        return value
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return str(value)
    return None


def normalize_task_output(task, value):
    """Mirror the service's task-level tolerant normalization.

    Syntax repair and schema checks remain distinguishable in the report: the
    parsed raw output is retained, while unknown presentation fields and
    deterministic root-wrapper repairs are applied before semantic checks.
    """
    if not isinstance(value, dict):
        return value
    if task == "dream_consolidate":
        root = {key: _as_list(value.get(key)) for key in ("triggers", "merges", "deletes")}
        for _ in range(4):
            additions = {key: [] for key in root}
            changed = False
            for source in ("triggers", "merges", "deletes"):
                kept = []
                for item in root[source]:
                    if not isinstance(item, dict):
                        kept.append(item)
                        continue
                    residual = dict(item)
                    extracted = False
                    for target in ("triggers", "merges", "deletes"):
                        if target in residual:
                            additions[target].extend(_as_list(residual.pop(target)))
                            extracted = True
                    if extracted:
                        changed = True
                        if residual:
                            kept.append(residual)
                    else:
                        kept.append(item)
                root[source] = kept
            if not changed:
                break
            for key in root:
                root[key].extend(additions[key])
        # Mirror the production task-level item normalization performed after
        # root-schema recovery. Keep malformed root arrays visible for semantic
        # checks, but default presentation fields exactly as the service does.
        for kind in ("triggers", "merges", "deletes"):
            normalized_items = []
            for item in root[kind]:
                if not isinstance(item, dict):
                    normalized_items.append(item)
                    continue
                if kind == "triggers":
                    normalized_items.append({
                        "id": _loose_string(item.get("id")) or "",
                        "recall_triggers": _string_list(item.get("recall_triggers")),
                    })
                elif kind == "merges":
                    normalized_items.append({
                        "source_ids": _string_list(item.get("source_ids")),
                        "text": _loose_string(item.get("text")) or "",
                        "recall_triggers": _string_list(item.get("recall_triggers")),
                    })
                else:
                    normalized = {
                        "id": _loose_string(item.get("id")) or "",
                        "evidence_seqs": [
                            value if isinstance(value, int) else int(value)
                            for value in _as_list(item.get("evidence_seqs"))
                            if isinstance(value, int) or (isinstance(value, str) and value.isdigit())
                        ],
                    }
                    replacement = _loose_string(item.get("replacement_id"))
                    if replacement:
                        normalized["replacement_id"] = replacement
                    normalized_items.append(normalized)
            root[kind] = normalized_items
        return root
    if task == "extract_public_memory":
        items = _as_list(value.get("shared"))
        normalized = []
        metadata = {"operation", "category", "value", "id", "evidence"}
        for item in items:
            if not isinstance(item, dict):
                continue
            payload = item.get("value")
            if payload is None:
                payload = {}
            if isinstance(payload, dict):
                for key, child in item.items():
                    if key not in metadata:
                        payload.setdefault(key, child)
            category = item.get("category")
            if not isinstance(category, str) or not category:
                keys = set(payload) if isinstance(payload, dict) else set()
                if keys & {"alias", "map"}:
                    category = "device_aliases"
                elif keys & {"command", "clarify"}:
                    category = "clarification_defaults"
                elif keys & {"music_like", "music_dislike", "video_like", "video_dislike"}:
                    category = "media_preferences"
                elif "defaultVolumeCap" in keys:
                    category = "volume_preference"
                elif "locale" in keys:
                    category = "locale_preference"
                elif "text" in keys:
                    category = "reply_preferences"
                else:
                    category = ""
            operation = str(item.get("operation") or "insert").lower()
            if operation not in {"insert", "update", "upsert", "delete"}:
                operation = "insert"
            normalized.append({
                "operation": operation,
                "category": category,
                "value": payload,
                "id": str(item.get("id") or ""),
                "evidence": str(item.get("evidence") or ""),
            })
        return {"shared": normalized}
    if task == "extract_private_memory":
        items = _as_list(value.get("private"))
        normalized = []
        for item in items:
            if not isinstance(item, dict):
                continue
            operation = str(item.get("operation") or "insert").lower()
            if operation not in {"insert", "update", "upsert", "delete"}:
                operation = "insert"
            normalized.append({
                "operation": operation,
                "target_ids": _string_list(item.get("target_ids") or item.get("ids")),
                "text": str(item.get("text") or ""),
                "recall_triggers": _string_list(item.get("recall_triggers")),
                "validity_date": str(item.get("validity_date") or item.get("validity_days") or ""),
                "evidence": str(item.get("evidence") or ""),
            })
        return {"private": normalized}
    return value


def request(config, task, case):
    prompt = (ROOT / "prompts" / f"{task}.md").read_text(encoding="utf-8")
    body = {
        "model": config["model"], "stream": False, "temperature": 0,
        "reasoning_effort": "none", "max_tokens": 3072 if task.startswith("extract_") else 2048,
        "n_predict": 3072 if task.startswith("extract_") else 2048,
        "chat_template_kwargs": {"enable_thinking": False},
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": json.dumps(case["input"], ensure_ascii=False, separators=(",", ":"))},
        ],
    }
    conn = UDS(config["socket_path"], 180)
    started = time.monotonic()
    try:
        conn.request("POST", config["endpoint"], json.dumps(body, ensure_ascii=False).encode(), {"content-type": "application/json"})
        response = conn.getresponse()
        raw = response.read(4 * 1024 * 1024 + 1)
        status = response.status
    finally:
        conn.close()
    elapsed = round((time.monotonic() - started) * 1000, 2)
    raw_text = raw.decode("utf-8", errors="replace")
    row = {"id": case["id"], "task": task, "status": status, "elapsed_ms": elapsed, "raw_output": raw_text}
    if status != 200:
        row["failures"] = ["model_http_failure"]
        return row
    try:
        response_json = json.loads(raw_text)
        content = response_json["choices"][0]["message"]["content"].strip()
        content = re.sub(r"^```(?:json)?\s*|\s*```$", "", content).strip()
        parsed, row["json_repaired"] = load_model_json(content)
        row["parsed_output"] = parsed
        row["output"] = normalize_task_output(task, parsed)
        row["normalized_structure"] = row["output"] != parsed
    except Exception as exc:
        row["failures"] = ["json_parse_failure", type(exc).__name__]
        return row
    row["failures"] = check(task, row["output"], case["expected"])
    row["passed"] = not row["failures"]
    return row


def check(task, output, expected):
    failures = []
    if task == "extract_public_memory":
        if not isinstance(output, dict) or set(output) != {"shared"} or not isinstance(output["shared"], list):
            return ["root_schema"]
        actual = output["shared"]
        for item in actual:
            if set(item) != {"operation", "category", "value", "id", "evidence"}:
                failures.append("proposal_schema")
                continue
            if item["category"] not in ALLOWED_CATEGORIES:
                failures.append("unknown_category")
            if item["operation"] not in {"insert", "update", "upsert", "delete"}:
                failures.append("unknown_operation")
            if not isinstance(item["id"], str) or not isinstance(item["evidence"], str) or not item["evidence"].strip():
                failures.append("proposal_evidence_or_id")
            if item["operation"] in {"insert", "update", "upsert"} and not isinstance(item["value"], dict):
                failures.append("write_value_not_object")
            if item["operation"] == "delete" and item["value"] not in ({}, None, ""):
                failures.append("delete_value_not_empty")
        expected_ops = expected["operations"]
        for wanted in expected_ops:
            wanted_operation = wanted["operation"]
            if wanted_operation == "upsert":
                wanted_operation = "insert" if not wanted.get("id") else "update"
            matched = [item for item in actual if item.get("operation") in {wanted_operation, "upsert"} and item.get("category") == wanted["category"] and item.get("id") == wanted["id"]]
            if not matched:
                failures.append("missing_operation:" + wanted["category"])
                continue
            if wanted["operation"] == "upsert":
                actual_value = matched[0].get("value")
                semantic_terms = wanted.get("value_contains", [])
                if semantic_terms:
                    serialized_value = json.dumps(actual_value, ensure_ascii=False)
                    if not all(term in serialized_value for term in semantic_terms):
                        failures.append("wrong_value:" + wanted["category"])
                elif actual_value != wanted["value"]:
                    failures.append("wrong_value:" + wanted["category"])
        if expected_ops == [] and actual:
            failures.append("unexpected_operation")
        if len(actual) != len(expected_ops):
            failures.append("operation_count")
    elif task == "extract_private_memory":
        if not isinstance(output, dict) or set(output) != {"private"} or not isinstance(output["private"], list):
            return ["root_schema"]
        for item in output["private"]:
            keys = set(item)
            if keys not in (BASE_PRIVATE, BASE_PRIVATE | {"validity_date"}, BASE_PRIVATE | {"validity_days"}):
                failures.append("change_schema")
            if item.get("operation") in {"insert", "update", "upsert"} and not item.get("text", "").strip():
                failures.append("empty_write")
            if item.get("operation") == "delete" and (item.get("text") != "" or not item.get("target_ids")):
                failures.append("invalid_delete")
        serialized = json.dumps(output, ensure_ascii=False)
        memory_text = "\n".join(
            item.get("text", "") for item in output["private"]
            if isinstance(item, dict) and isinstance(item.get("text"), str)
        )
        for term in expected.get("contains", []):
            if term not in serialized:
                failures.append("missing_fact:" + term)
        # Evidence must quote the user's correction, so it can legitimately
        # contain the superseded value.  Staleness applies to stored memory
        # text, which is what retrieval and future model context consume.
        for term in expected.get("not_contains", []):
            if term in memory_text:
                failures.append("stale_fact:" + term)
        if expected.get("empty") and output["private"]:
            failures.append("noise_not_skipped")
        if expected.get("target_ids") and not any(set(expected["target_ids"]).issubset(set(i.get("target_ids", []))) for i in output["private"]):
            failures.append("update_target_missing")
        if expected.get("delete_ids") and not any(i.get("operation") == "delete" and set(expected["delete_ids"]).issubset(set(i.get("target_ids", []))) for i in output["private"]):
            failures.append("delete_target_missing")
        validity_values = [i.get("validity_date", i.get("validity_days", "")) for i in output["private"]]
        if expected.get("must_have_validity") and not any(validity_values):
            failures.append("validity_missing")
        if expected.get("must_have_validity") is False and any(validity_values):
            failures.append("validity_inferred_without_evidence")
        if expected.get("validity_one_of") and not any(
            value in expected["validity_one_of"] for value in validity_values
        ):
            failures.append("validity_value_mismatch")
        for item in output["private"]:
            triggers = item.get("recall_triggers", [])
            required_any = expected.get("trigger_quality", {}).get("required_any", [])
            if required_any and not any(term in triggers for term in required_any):
                failures.append("trigger_missing")
            if any(term in triggers for term in expected.get("trigger_quality", {}).get("forbid", [])):
                failures.append("trigger_generic_or_unsupported")
    else:
        if not isinstance(output, dict) or set(output) != {"triggers", "merges", "deletes"}:
            return ["root_schema"]
        if any(
            not isinstance(item, dict)
            or set(item) != {"id", "recall_triggers"}
            or not isinstance(item["id"], str)
            or not isinstance(item["recall_triggers"], list)
            for item in output["triggers"]
        ):
            failures.append("trigger_schema")
        if any(
            not isinstance(item, dict)
            or not {"source_ids", "text"}.issubset(item)
            or not isinstance(item["source_ids"], list)
            or not isinstance(item["text"], str)
            for item in output["merges"]
        ):
            failures.append("merge_schema")
        if any(
            not isinstance(item, dict)
            or not {"id", "evidence_seqs", "replacement_id"}.issubset(item)
            or not isinstance(item["evidence_seqs"], list)
            for item in output["deletes"]
        ):
            failures.append("delete_schema")
        ids = {item.get("id") for item in output["triggers"]}
        if expected.get("trigger_update_id") and expected["trigger_update_id"] not in ids:
            failures.append("trigger_update_missing")
        trigger_lists = [item.get("recall_triggers", []) for item in output["triggers"]]
        flat = [word for values in trigger_lists for word in values]
        if expected.get("trigger_required_any") and not any(word in flat for word in expected["trigger_required_any"]):
            failures.append("trigger_rewrite_missing")
        if any(word in flat for word in expected.get("trigger_forbid", [])):
            failures.append("trigger_rewrite_bad")
        merge_groups = [set(item.get("source_ids", [])) for item in output["merges"]]
        for group in expected.get("merge_sources", []):
            if not any(set(group).issubset(actual) for actual in merge_groups):
                failures.append("merge_missing")
        delete_ids = {item.get("id") for item in output["deletes"]}
        for ident in expected.get("delete_ids", []):
            if ident not in delete_ids:
                failures.append("conflict_delete_missing")
        for ident in expected.get("preserve_ids", []):
            if ident in delete_ids:
                failures.append("unrelated_delete")
    return sorted(set(failures))


def fixture_check():
    errors = []
    for name, (_, path) in TASKS.items():
        for line_no, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            try:
                case = json.loads(line)
                if not case.get("id") or not case.get("task") or not isinstance(case.get("input"), dict):
                    raise ValueError("missing_case_fields")
            except Exception as exc:
                errors.append(f"{name}:{line_no}:{exc}")
    return errors


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-ready", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--concurrency", type=int, default=1)
    parser.add_argument("--fixtures-only", action="store_true")
    args = parser.parse_args()
    if not 1 <= args.concurrency <= 4:
        parser.error("concurrency must be 1..4")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report = {"fixture_errors": fixture_check(), "client_concurrency": args.concurrency, "tasks": {}}
    if report["fixture_errors"]:
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
        return 1
    if args.fixtures_only:
        report["mode"] = "fixtures_only"
        report["passed"] = True
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
        return 0
    if not args.model_ready:
        parser.error("--model-ready is required unless --fixtures-only is set")
    config = json.loads(args.model_ready.read_text(encoding="utf-8"))
    report["mode"] = "model"
    for name, (_, path) in TASKS.items():
        cases = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
        with ThreadPoolExecutor(max_workers=args.concurrency) as pool:
            rows = list(pool.map(lambda case: request(config, case["task"], case), cases))
        report["tasks"][name] = {
            "fixture_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "cases": rows,
            "passed": sum(bool(row.get("passed")) for row in rows),
            "total": len(rows),
            "latency_ms": {
                "p50": sorted(row["elapsed_ms"] for row in rows)[max(0, math.ceil(len(rows) * .5) - 1)],
                "p95": sorted(row["elapsed_ms"] for row in rows)[max(0, math.ceil(len(rows) * .95) - 1)],
            },
        }
    report["passed"] = all(t["passed"] == t["total"] for t in report["tasks"].values())
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
