#!/usr/bin/env python3
"""Run the 120-case public-memory model contract with detailed reporting."""
import argparse
import collections
import hashlib
import json
import math
import re
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

from evaluate_live import UDS
from evaluate_task_modules import load_model_json, normalize_task_output

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_FIXTURES = ROOT / "evaluation/public_memory_120.jsonl"
RANK = {"up": -1, "insert": 0, "update": 1, "upsert": 1, "delete": 2}


def load_cases(path):
    cases = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    errors = validate_cases(cases)
    if errors:
        raise SystemExit("\n".join(errors))
    return cases


def validate_cases(cases):
    errors = []
    groups = collections.Counter(case.get("group") for case in cases)
    ids = [case.get("id") for case in cases]
    if len(cases) < 100:
        errors.append(f"expected at least 100 cases, got {len(cases)}")
    if len(ids) != len(set(ids)):
        errors.append("duplicate case id")
    expected_groups = {
        "device_aliases", "clarification_defaults", "media_preferences",
        "volume_preference", "locale_preference", "reply_preferences", "mixed",
    }
    if set(groups) != expected_groups:
        errors.append(f"unexpected groups: {sorted(set(groups) ^ expected_groups)}")
    for case in cases:
        if case.get("task") != "extract_public_memory":
            errors.append(f"{case.get('id')}: wrong task")
        if not isinstance(case.get("input", {}).get("messages"), list):
            errors.append(f"{case.get('id')}: missing messages")
        if not isinstance(case.get("expected", {}).get("operations"), list):
            errors.append(f"{case.get('id')}: missing expected operations")
    for group in expected_groups - {"mixed"}:
        selected = [case for case in cases if case["group"] == group]
        kinds = collections.Counter(
            "invalid" if not case["expected"]["operations"]
            else case["expected"]["operations"][0]["operation"]
            for case in selected
        )
        for required in ("invalid", "insert", "update", "delete"):
            if not kinds[required]:
                errors.append(f"{group}: missing {required} cases")
    return errors


def _parse_task_response(raw_text):
    response = json.loads(raw_text)
    content = response["choices"][0]["message"]["content"].strip()
    content = re.sub(r"^```(?:json)?\s*|\s*```$", "", content).strip()
    parsed, repaired = load_model_json(content)
    return content, parsed, repaired


def _call_model(config, prompt, conversation):
    body = {
        "model": config["model"],
        "stream": False,
        "temperature": 0,
        "reasoning_effort": "none",
        "max_tokens": 3072,
        "n_predict": 3072,
        "chat_template_kwargs": {"enable_thinking": False},
        "messages": [{"role": "system", "content": prompt}] + conversation,
    }
    conn = UDS(config["socket_path"], 180)
    started = time.monotonic()
    try:
        conn.request(
            "POST",
            config["endpoint"],
            json.dumps(body, ensure_ascii=False).encode(),
            {"content-type": "application/json"},
        )
        response = conn.getresponse()
        raw = response.read(4 * 1024 * 1024 + 1)
        status = response.status
    finally:
        conn.close()
    return {
        "status": status,
        "raw_output": raw.decode("utf-8", errors="replace"),
        "elapsed_ms": round((time.monotonic() - started) * 1000, 2),
    }


def request_case(config, case, prompt):
    original_input = {
        "lang": case["input"]["lang"],
        "messages": case["input"]["messages"],
        "existing_shared": case["input"].get("existing_shared", []),
    }
    conversation = [{
        "role": "user",
        "content": json.dumps(original_input, ensure_ascii=False, separators=(",", ":")),
    }]
    attempts = []
    final_row = None
    for attempt in range(3):
        raw = _call_model(config, prompt, conversation)
        attempt_row = dict(raw)
        attempt_row["attempt"] = attempt
        if raw["status"] != 200:
            attempt_row["json_parse"] = "failed"
            attempt_row["failures"] = ["model_http_failure"]
        else:
            try:
                content, parsed, repaired = _parse_task_response(raw["raw_output"])
                attempt_row.update({
                    "content": content,
                    "parsed_output": parsed,
                    "json_parse": "repaired" if repaired else "strict",
                })
                normalized, events = normalize_service_output(
                    parsed,
                    case["input"].get("existing_shared", []),
                    case["input"].get("messages", []),
                )
                attempt_row["output"] = normalized
                attempt_row["id_inference"] = events
                attempt_row["normalized_structure"] = normalized != parsed
                check_row = dict(attempt_row)
                check_row["_case"] = case
                attempt_row["failures"] = check_public(check_row)
                attempt_row["passed"] = not attempt_row["failures"]
            except Exception as exc:
                attempt_row["json_parse"] = "failed"
                attempt_row["failures"] = ["json_parse_failure", type(exc).__name__]
                attempt_row["passed"] = False
        attempts.append(attempt_row)
        final_row = attempt_row
        if attempt_row["passed"]:
            break
        if attempt < 2:
            if "content" in attempt_row:
                conversation.append({"role": "assistant", "content": attempt_row["content"]})
            diagnostic = {
                "type": "model_output_correction",
                "diagnostic": {
                    "original_error": "model_output_rejected",
                    "failed_checks": attempt_row.get("failures", []),
                    "original_output": attempt_row.get("parsed_output"),
                    "attempt": attempt,
                },
                "requirements": (
                    "Re-read the original user message and existing_shared. Return one complete JSON object only. "
                    "Use insert/update/delete, only the six fixed categories, and quote evidence verbatim. "
                    "For media_preferences provide all four arrays. For clarification_defaults provide command and clarify. "
                    "For volume use only the 0..100 decimal string. Do not invent facts or delete unsupported entries."
                ),
            }
            conversation.append({
                "role": "user",
                "content": json.dumps(diagnostic, ensure_ascii=False, separators=(",", ":")),
            })
    result = dict(final_row)
    result["attempts"] = attempts
    result["attempt_count"] = len(attempts)
    result["first_parse"] = attempts[0]["json_parse"]
    result["elapsed_ms"] = round(sum(attempt["elapsed_ms"] for attempt in attempts), 2)
    return result


def _existing_items(existing, category):
    output = []
    for index, entry in enumerate(existing):
        if entry.get("category") != category:
            continue
        item_id = str(entry.get("id") or f"c{index}")
        value = entry.get("value")
        if isinstance(value, list):
            for offset, child in enumerate(value):
                output.append((f"{item_id}-{offset}" if child.get("id") is None else str(child["id"]), child))
        elif isinstance(value, dict):
            output.append((item_id, value))
    return output


def _infer_id(item, existing):
    category = item.get("category")
    value = item.get("value") if isinstance(item.get("value"), dict) else {}
    items = _existing_items(existing, category)
    matches = []
    if category == "device_aliases" and isinstance(value.get("alias"), str):
        matches = [ident for ident, old in items if old.get("alias") == value["alias"]]
    elif category == "clarification_defaults" and isinstance(value.get("command"), str):
        matches = [ident for ident, old in items if old.get("command") == value["command"]]
    elif category in {"volume_preference", "locale_preference", "media_preferences"} and len(items) == 1:
        matches = [items[0][0]]
    return matches[0] if len(matches) == 1 else None


def normalize_service_output(output, existing, messages=None):
    """Apply the deterministic public-memory boundary used by the Rust service."""
    normalized = normalize_task_output("extract_public_memory", output)
    messages = messages or []
    events = []
    for item in normalized.get("shared", []):
        if not str(item.get("evidence") or "").strip() and len(messages) == 1:
            item["evidence"] = str(messages[0].get("content") or "")
            events.append({"category": item.get("category"), "reason": "evidence_from_single_user_message"})
        evidence = str(item.get("evidence") or "")
        single = bool(re.search(r"[；;。.!！?？\n]", evidence.strip().rstrip("。.!！?？；;"))) is False
        forget = bool(re.search(r"(忘记|删除.{0,12}(?:偏好|设置|记忆)|取消.{0,8}(?:默认|偏好|设置)|不再记住|forget|remove.{0,12}(?:preference|setting|memory))", evidence, re.I))
        negated = bool(re.search(r"(不要|别|如果|是否).{0,8}(忘记|删除|取消)|do not.{0,8}(forget|remove|delete)", evidence, re.I))
        if item.get("operation") != "delete" and single and forget and not negated:
            item["operation"] = "delete"
            item["value"] = {}
            events.append({"category": item.get("category"), "reason": "explicit_forget"})
        category = item.get("category")
        value = item.get("value")
        if item.get("operation") == "delete":
            item["value"] = {}
            continue
        if not isinstance(value, dict):
            continue
        if category == "media_preferences":
            for key in ("music_like", "music_dislike", "video_like", "video_dislike"):
                field = value.get(key)
                if field is None or field == "":
                    value[key] = []
                elif isinstance(field, str):
                    value[key] = [field]
        elif category == "volume_preference":
            cap = value.get("defaultVolumeCap")
            if isinstance(cap, (int, float)) and not isinstance(cap, bool) and float(cap).is_integer():
                value["defaultVolumeCap"] = str(int(cap))
        if item.get("id"):
            if item.get("operation") == "insert":
                item["operation"] = "update"
                events.append({"category": category, "id": item["id"], "reason": "insert_with_existing_id"})
        elif item.get("operation") in {"insert", "update", "upsert"}:
            inferred = _infer_id(item, existing)
            if inferred:
                item["id"] = inferred
                item["operation"] = "update"
                if category == "media_preferences":
                    existing_value = next(
                        (entry.get("value") for entry in existing if entry.get("id") == inferred),
                        {},
                    )
                    for key in ("music_like", "music_dislike", "video_like", "video_dislike"):
                        old = existing_value.get(key, []) if isinstance(existing_value, dict) else []
                        current = value.get(key, [])
                        merged = []
                        for term in list(old) + list(current):
                            if term not in merged:
                                merged.append(term)
                        value[key] = merged
                events.append({"category": category, "id": inferred, "reason": "business_key_inference"})
            elif item.get("operation") == "update":
                item["operation"] = "insert"
                events.append({"category": category, "reason": "update_target_missing"})
    return normalized, events


def check_public(row):
    output = row.get("output")
    if not isinstance(output, dict) or set(output) != {"shared"} or not isinstance(output.get("shared"), list):
        return ["root_schema"]
    failures = []
    allowed = {
        "device_aliases", "clarification_defaults", "media_preferences",
        "volume_preference", "locale_preference", "reply_preferences",
    }
    actual = output["shared"]
    existing = row.get("_case", {}).get("input", {}).get("existing_shared", [])
    seen = set()
    for item in actual:
        if set(item) != {"operation", "category", "value", "id", "evidence"}:
            failures.append("proposal_schema")
            continue
        category = item.get("category")
        operation = item.get("operation")
        if category not in allowed:
            failures.append("unknown_category")
        if operation not in {"insert", "update", "upsert", "delete"}:
            failures.append("unknown_operation")
        if not isinstance(item.get("id"), str) or not isinstance(item.get("evidence"), str) or not item["evidence"].strip():
            failures.append("proposal_evidence_or_id")
        if operation != "delete" and not isinstance(item.get("value"), dict):
            failures.append("write_value_not_object")
        if operation == "delete" and item.get("value") not in ({}, None, ""):
            failures.append("delete_value_not_empty")
        if (
            category in {"device_aliases", "clarification_defaults"}
            and operation in {"update", "delete"}
            and not item.get("id")
        ):
            failures.append("identity_value_without_target")
        if item.get("id") and item["id"] not in {entry.get("id") for entry in existing}:
            failures.append("foreign_or_unknown_id:" + item["id"])
        key = (category, operation, item.get("id"))
        if key in seen:
            failures.append("duplicate_operation")
        seen.add(key)
    wanted_ops = row.get("_case", {}).get("expected", {}).get("operations", [])
    remaining = list(actual)
    for wanted in wanted_ops:
        wanted_operation = wanted["operation"]
        if wanted_operation == "upsert":
            wanted_operation = "insert" if not wanted.get("id") else "update"
        matches = [
            candidate for candidate in remaining
            if candidate.get("category") == wanted.get("category")
            and candidate.get("id") == wanted.get("id")
            and candidate.get("operation") in {wanted_operation, "upsert"}
        ]
        if not matches:
            failures.append("missing_operation:" + wanted.get("category", "unknown"))
            continue
        actual_item = matches[0]
        remaining.remove(actual_item)
        actual_value = actual_item.get("value")
        expected_value = wanted.get("value")
        category = wanted.get("category")
        if wanted.get("value_contains"):
            serialized = json.dumps(actual_value, ensure_ascii=False)
            if not all(term in serialized for term in wanted["value_contains"]):
                failures.append("wrong_value:" + category)
        elif category == "media_preferences" and isinstance(expected_value, dict) and isinstance(actual_value, dict):
            for key, expected_terms in expected_value.items():
                actual_terms = actual_value.get(key)
                if not isinstance(actual_terms, list):
                    failures.append("wrong_value:" + category)
                    break
                if expected_terms:
                    if not all(any(term == actual or term in actual for actual in actual_terms if isinstance(actual, str)) for term in expected_terms):
                        failures.append("wrong_value:" + category)
                        break
                elif actual_terms:
                    failures.append("wrong_value:" + category)
                    break
        elif actual_value != expected_value:
            failures.append("wrong_value:" + category)
    if remaining:
        failures.append("unexpected_operations")
    return sorted(set(failures))


def percentile(values, p):
    if not values:
        return None
    values = sorted(values)
    return values[max(0, math.ceil(len(values) * p) - 1)]


def summarize(rows):
    result = {
        "case_count": len(rows),
        "passed": sum(bool(row.get("passed")) for row in rows),
        "failed": sum(not bool(row.get("passed")) for row in rows),
        "json": {
            "http_success": sum(row.get("status") == 200 for row in rows),
            "strict_parse": sum(row.get("json_parse") == "strict" for row in rows),
            "repaired": sum(row.get("json_parse") == "repaired" for row in rows),
            "parse_failure": sum(row.get("json_parse") == "failed" for row in rows),
            "structure_normalized": sum(bool(row.get("id_inference") or row.get("normalized_structure")) for row in rows),
            "first_attempt_strict": sum(row.get("first_parse") == "strict" for row in rows),
            "first_attempt_repaired": sum(row.get("first_parse") == "repaired" for row in rows),
            "semantic_retried": sum(int(row.get("attempt_count", 1)) > 1 for row in rows),
            "retry_recovered": sum(int(row.get("attempt_count", 1)) > 1 and bool(row.get("passed")) for row in rows),
        },
        "latency_ms": {
            "p50": percentile([row["elapsed_ms"] for row in rows], 0.50),
            "p95": percentile([row["elapsed_ms"] for row in rows], 0.95),
            "max": max((row["elapsed_ms"] for row in rows), default=None),
        },
        "groups": {},
        "operations_expected": collections.Counter(),
        "operations_actual": collections.Counter(),
    }
    for group in sorted({row["group"] for row in rows}):
        selected = [row for row in rows if row["group"] == group]
        result["groups"][group] = {
            "passed": sum(bool(row.get("passed")) for row in selected),
            "total": len(selected),
            "json_repaired": sum(row.get("json_parse") == "repaired" for row in selected),
        }
    for row in rows:
        for op in row.get("_case", {}).get("expected", {}).get("operations", []):
            result["operations_expected"][op["operation"]] += 1
        for op in row.get("output", {}).get("shared", []) if isinstance(row.get("output"), dict) else []:
            result["operations_actual"][op.get("operation", "unknown")] += 1
    result["operations_expected"] = dict(result["operations_expected"])
    result["operations_actual"] = dict(result["operations_actual"])
    return result


def render_markdown(report):
    lines = [
        "# 公共记忆 120 轮详细评测报告", "",
        f"执行时间：{report['finished_at']}  ",
        f"测试集：`{report['fixtures']}`  ",
        f"测试集 SHA-256：`{report['fixture_sha256']}`  ",
        f"客户端并发：{report['concurrency']}", "",
        "## 总览", "",
        f"- 通过：**{report['summary']['passed']}/{report['summary']['case_count']}**",
        f"- JSON 严格解析：{report['summary']['json']['strict_parse']}",
        f"- JSON repair 后成功：{report['summary']['json']['repaired']}",
        f"- JSON 最终失败：{report['summary']['json']['parse_failure']}",
        f"- 首轮严格 JSON：{report['summary']['json']['first_attempt_strict']}；首轮 repair：{report['summary']['json']['first_attempt_repaired']}",
        f"- 发生业务重试：{report['summary']['json']['semantic_retried']}；重试后恢复：{report['summary']['json']['retry_recovered']}",
        f"- 发生结构规范化或 ID 推断：{report['summary']['json']['structure_normalized']}",
        f"- 延迟 p50 / p95 / max：{report['summary']['latency_ms']['p50']} / {report['summary']['latency_ms']['p95']} / {report['summary']['latency_ms']['max']} ms",
        "", "## 分类结果", "",
        "| 分组 | 通过 | 总数 | JSON repair |",
        "|---|---:|---:|---:|",
    ]
    for group, value in report["summary"]["groups"].items():
        lines.append(f"| {group} | {value['passed']} | {value['total']} | {value['json_repaired']} |")
    lines += [
        "", "## 操作统计", "",
        f"- 期望操作：`{json.dumps(report['summary']['operations_expected'], ensure_ascii=False, sort_keys=True)}`",
        f"- 实际操作：`{json.dumps(report['summary']['operations_actual'], ensure_ascii=False, sort_keys=True)}`",
        "", "## 逐条结果", "",
    ]
    for group in sorted(report["summary"]["groups"]):
        lines += [f"### {group}", "", "| ID | 输入 | 期望 | 实际 | 尝试 | JSON | 结构/ID | 耗时 | 结果 | 失败项 |", "|---|---|---|---|---:|---|---|---:|---|---|"]
        for row in report["cases"]:
            if row["group"] != group:
                continue
            case = row["_case"]
            text = case["input"]["messages"][0]["content"]
            expected = case["expected"]["operations"]
            actual = row.get("output", {}).get("shared", []) if isinstance(row.get("output"), dict) else []
            json_state = row.get("json_parse")
            if row.get("id_inference"):
                inferred = ",".join(
                    event.get("id") or event.get("reason", "inferred")
                    for event in row["id_inference"]
                )
                structure = "id:" + inferred
            else:
                structure = "normalized" if row.get("normalized_structure") else "-"
            status = "PASS" if row.get("passed") else "FAIL"
            failures = ", ".join(row.get("failures", [])) or "-"
            # Keep the table readable while the JSON report retains full values.
            text_md = text.replace("|", "\\|")
            failures_md = failures.replace("|", "\\|")
            lines.append(f"| {row['id']} | {text_md} | {len(expected)} ops | {len(actual)} ops | {row.get('attempt_count', 1)} | {json_state} | {structure} | {row.get('elapsed_ms')} | {status} | {failures_md} |")
        lines.append("")
    lines += ["## JSON 稳定性说明", "", "严格解析成功表示模型第一次输出就是合法 JSON；repair 成功表示标准 `json-repair` 修复后通过再次严格加载；最终失败表示两轮纠正后仍无合法 JSON 对象。结构规范化、业务键 ID 推断与模型语义通过率分开统计。", ""]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-ready", type=Path)
    parser.add_argument("--rescore-json", type=Path)
    parser.add_argument("--fixtures", type=Path, default=DEFAULT_FIXTURES)
    parser.add_argument("--output-json", type=Path, required=True)
    parser.add_argument("--output-md", type=Path, required=True)
    parser.add_argument("--concurrency", type=int, default=1)
    args = parser.parse_args()
    if not 1 <= args.concurrency <= 4:
        parser.error("concurrency must be 1..4")
    cases = load_cases(args.fixtures)
    if not args.rescore_json and not args.model_ready:
        parser.error("--model-ready is required unless --rescore-json is set")
    args.output_json.parent.mkdir(parents=True, exist_ok=True)
    args.output_md.parent.mkdir(parents=True, exist_ok=True)
    if args.rescore_json:
        previous = json.loads(args.rescore_json.read_text(encoding="utf-8"))
        by_id = {row.get("id") or row.get("_case", {}).get("id"): row for row in previous["cases"]}
        rows = []
        for case in cases:
            row = by_id.get(case["id"])
            if row is None:
                continue
            parsed = row.get("parsed_output")
            if parsed is None and row.get("attempts"):
                parsed = row["attempts"][-1].get("parsed_output")
            if parsed is not None:
                normalized, events = normalize_service_output(
                    parsed,
                    case["input"].get("existing_shared", []),
                    case["input"].get("messages", []),
                )
                row["output"] = normalized
                row["id_inference"] = events
                row["normalized_structure"] = normalized != parsed
                check_row = dict(row)
                check_row["_case"] = case
                row["failures"] = check_public(check_row)
                row["passed"] = not row["failures"]
            else:
                row["passed"] = False
                row.setdefault("failures", ["missing_parse"])
            row["id"] = case["id"]
            row["task"] = case["task"]
            row["group"] = case["group"]
            row["case_type"] = case.get("case_type", "valid")
            row["_case"] = case
            row["rescored"] = True
            rows.append(row)
    config = json.loads(args.model_ready.read_text(encoding="utf-8")) if args.model_ready else {}
    prompt = (ROOT / "prompts/extract_public_memory.md").read_text(encoding="utf-8")
    prompt += "\n\n## Language\nUse lang=zh-Hans. All natural-language fields must use that language and preserve names, numbers, negation, and quoted evidence. JSON keys and enum values remain exactly as specified."
    started = time.time()
    if not args.rescore_json:
      with ThreadPoolExecutor(max_workers=args.concurrency) as pool:
        futures = {pool.submit(request_case, config, case, prompt): case for case in cases}
        for index, future in enumerate(as_completed(futures), 1):
            case = futures[future]
            row = future.result()
            row["id"] = case["id"]
            row["task"] = case["task"]
            row["group"] = case["group"]
            row["case_type"] = case.get("case_type", "valid")
            row["_case"] = case
            rows.append(row)
            if index % 10 == 0 or index == len(cases):
                print(f"progress {index}/{len(cases)} passed={sum(bool(r.get('passed')) for r in rows)}", flush=True)
                partial = {
                    "status": "running", "fixtures": str(args.fixtures.resolve()),
                    "summary": summarize(rows), "cases": rows,
                }
                args.output_json.write_text(json.dumps(partial, ensure_ascii=False, indent=2) + "\n")
    rows.sort(key=lambda row: cases.index(row["_case"]))
    report = {
        "status": "complete" if len(rows) == len(cases) else "partial",
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(started)),
        "finished_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "elapsed_seconds": round(time.time() - started, 2),
        "fixtures": str(args.fixtures.resolve()),
        "fixture_sha256": hashlib.sha256(args.fixtures.read_bytes()).hexdigest(),
        "concurrency": args.concurrency,
        "summary": summarize(rows),
        "cases": rows,
    }
    args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    args.output_md.write_text(render_markdown(report) + "\n")
    print(json.dumps(report["summary"], ensure_ascii=False, indent=2))
    return 0 if report["summary"]["failed"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
