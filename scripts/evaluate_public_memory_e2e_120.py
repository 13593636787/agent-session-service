#!/usr/bin/env python3
"""Run 120 public-memory cases through the production daemon and real model.

Each case has its own owner/home and an isolated seeded pre-state. The test sends
a complete user/assistant turn over the real master-agent UDS, drains maintenance,
then reads the persisted public state. It never writes to a production service.
"""
import argparse
import collections
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import tempfile
import time

from evaluate_live import UDS, http, service_config

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "evaluation/public_memory_120.jsonl"
CATEGORIES = (
    "device_aliases", "clarification_defaults", "media_preferences",
    "volume_preference", "locale_preference", "reply_preferences",
)
META = {"id", "create_time"}


def owner_id(openid):
    return "usr:" + hashlib.sha256(openid.encode()).hexdigest()


def load_cases():
    cases = [json.loads(line) for line in FIXTURE.read_text().splitlines() if line.strip()]
    if len(cases) != 120:
        raise RuntimeError(f"expected 120 cases, got {len(cases)}")
    if len({case['id'] for case in cases}) != len(cases):
        raise RuntimeError("duplicate case id")
    return cases


def canonical_value(value):
    if isinstance(value, dict):
        return {k: canonical_value(v) for k, v in sorted(value.items()) if k not in META}
    if isinstance(value, list):
        return [canonical_value(v) for v in value]
    return value


def category_items(existing):
    state = {category: [] for category in CATEGORIES}
    for index, entry in enumerate(existing):
        category = entry["category"]
        ident = str(entry.get("id") or f"c{index}")
        state.setdefault(category, []).append((ident, canonical_value(entry.get("value"))))
    return state


def response_items(categories):
    state = {category: [] for category in CATEGORIES}
    for entry in categories:
        category = entry["category"]
        values = entry.get("value")
        if not isinstance(values, list):
            values = [values]
        for value in values:
            ident = str(value.get("id"))
            state.setdefault(category, []).append((ident, canonical_value(value)))
    return state


def strip_id(value):
    value = dict(value)
    value.pop("id", None)
    value.pop("create_time", None)
    return value


def seed_database(path, cases):
    path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(path) as db:
        db.executescript((ROOT / "src/schema.sql").read_text())
        now = int(time.time() * 1000)
        for case in cases:
            owner = owner_id("public-e2e-" + case["id"])
            home = "home-" + case["id"]
            grouped = collections.defaultdict(list)
            for entry in case["input"].get("existing_shared", []):
                grouped[entry["category"]].append(entry)
            for category, entries in grouped.items():
                db.execute(
                    "INSERT OR REPLACE INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES(?,?,?,?,?)",
                    (owner, home, category, 1, now),
                )
                for entry in entries:
                    db.execute(
                        "INSERT OR REPLACE INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms) VALUES(?,?,?,?,?,?,?,?)",
                        (owner, home, str(entry.get("id") or "c0"), category,
                         json.dumps(strip_id(entry.get("value")), ensure_ascii=False, separators=(",", ":")),
                         "2026/12/02", 1, now),
                    )


def wait_ready(directory, process, timeout=30):
    deadline = time.monotonic() + timeout
    sock = directory / "master-agent.sock"
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError("service_exited")
        if sock.exists():
            status, _, _ = http(sock, "/healthz", None, timeout=1)
            if status == 200:
                return
        time.sleep(0.1)
    raise RuntimeError("service_start_timeout")


def call(live, route, body, case):
    value, elapsed = live.call(
        "master-agent", route, body,
        owner="public-e2e-" + case["id"], home="home-" + case["id"],
    )
    return value, elapsed


def submit_turn(live, case, ordinal):
    owner = "public-e2e-" + case["id"]
    home = "home-" + case["id"]
    thread = "thread-" + case["id"]
    turn = "turn-" + case["id"]
    text = case["input"]["messages"][0]["content"]
    started = time.monotonic()
    live.send(case, 0, "user", text, False)
    job_status = live.settle_memory(case, timeout=240)
    state, _ = live.call("master-agent", "/v1/memory/public/state", {"thread_id": thread}, owner=owner, home=home)
    return {
        "message": text,
        "jobs": job_status,
        "categories": state["categories"],
        "maintenance_ms": round((time.monotonic() - started) * 1000, 2),
        "ordinal": ordinal,
    }


def terms_match(actual, expected):
    if isinstance(expected, dict):
        return isinstance(actual, dict) and all(
            key in actual and terms_match(actual[key], value)
            for key, value in expected.items()
            if key != "value_contains"
        )
    if isinstance(expected, list):
        if not isinstance(actual, list):
            return False
        return len(actual) == len(expected) and all(
            any(terms_match(candidate, wanted) for candidate in actual)
            for wanted in expected
        )
    return actual == expected


def value_matches(category, actual, wanted):
    if not isinstance(actual, dict) or not isinstance(wanted.get("value"), dict):
        return False
    expected = wanted["value"]
    terms = wanted.get("value_contains", [])
    if category == "media_preferences":
        for key in ("music_like", "music_dislike", "video_like", "video_dislike"):
            actual_values = actual.get(key)
            expected_values = expected.get(key)
            if not isinstance(actual_values, list) or not isinstance(expected_values, list):
                return False
            for term in expected_values:
                if not any(actual_term == term or term in str(actual_term) for actual_term in actual_values):
                    return False
    elif terms:
        encoded = json.dumps(actual, ensure_ascii=False)
        if not all(term in encoded for term in terms):
            return False
    else:
        if strip_id(actual) != strip_id(expected):
            return False
    return True


def check_effect(case, after):
    before = category_items(case["input"].get("existing_shared", []))
    operations = case["expected"]["operations"]
    failures = []
    if not operations:
        return [] if after == before else ["unexpected_state_change"]
    used_new = set()
    for wanted in operations:
        category = wanted["category"]
        operation = wanted["operation"]
        ident = wanted.get("id", "")
        before_items = before.get(category, [])
        after_items = after.get(category, [])
        if operation == "delete":
            if any(item_id == ident for item_id, _ in after_items):
                failures.append(f"delete_not_applied:{category}:{ident}")
            continue
        if operation in {"update", "upsert"} and ident:
            matches = [value for item_id, value in after_items if item_id == ident]
            if not matches:
                failures.append(f"update_target_missing:{category}:{ident}")
            elif not value_matches(category, matches[0], wanted):
                failures.append(f"update_value_mismatch:{category}:{ident}")
            continue
        before_ids = {item_id for item_id, _ in before_items}
        candidates = [
            (item_id, value) for item_id, value in after_items
            if item_id not in before_ids and (category, item_id) not in used_new
        ]
        matched = None
        for item_id, value in candidates:
            if value_matches(category, value, wanted):
                matched = item_id
                break
        if matched is None:
            failures.append(f"insert_missing_or_wrong:{category}")
        else:
            used_new.add((category, matched))
    expected_counts = {}
    for category in CATEGORIES:
        count = len(before.get(category, []))
        count += sum(1 for op in operations if op["category"] == category and op["operation"] == "insert")
        count -= sum(1 for op in operations if op["category"] == category and op["operation"] == "delete")
        expected_counts[category] = count
        if len(after.get(category, [])) != count:
            failures.append(f"category_count:{category}")
    for category in CATEGORIES:
        changed_ids = {ident for ident, _ in before.get(category, [])}
        touched = {
            op.get("id") for op in operations
            if op["category"] == category and op.get("id")
        }
        inserted = any(op["category"] == category and op["operation"] == "insert" for op in operations)
        if inserted:
            continue
        for ident, old_value in before.get(category, []):
            if ident in touched:
                continue
            matches = [value for item_id, value in after.get(category, []) if item_id == ident]
            if not matches or matches[0] != old_value:
                failures.append(f"unrelated_changed:{category}:{ident}")
        if not touched and changed_ids != {item_id for item_id, _ in after.get(category, [])}:
            failures.append(f"unexpected_ids:{category}")
    return failures


def stats(values):
    if not values:
        return {"samples": 0}
    ordered = sorted(values)
    return {
        "samples": len(values),
        "p50_ms": ordered[math.ceil(len(values) * 0.5) - 1],
        "p95_ms": ordered[math.ceil(len(values) * 0.95) - 1],
        "max_ms": max(values),
    }


def canonical_existing(existing):
    return json.dumps(
        sorted(
            existing or [],
            key=lambda item: (str(item.get("category", "")), str(item.get("id", ""))),
        ),
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )


def logical_messages(messages):
    return [
        {"role": message.get("role"), "content": message.get("content")}
        for message in messages or []
        if message.get("role") in {"user", "assistant", "tool"}
    ]


def case_capture_key(case):
    input_value = case["input"]
    return (
        json.dumps(logical_messages(input_value.get("messages", [])), ensure_ascii=False, sort_keys=True, separators=(",", ":")),
        canonical_existing(input_value.get("existing_shared", [])),
    )


def capture_payload(record):
    """Return the structured public-extraction input carried by one model call."""
    for message in record.get("request", {}).get("messages", []):
        if message.get("role") != "user" or not isinstance(message.get("content"), str):
            continue
        try:
            payload = json.loads(message["content"])
        except json.JSONDecodeError:
            continue
        if isinstance(payload, dict) and "messages" in payload and "existing_shared" in payload:
            return payload
    return None


def response_content(record):
    raw = record.get("raw_response")
    try:
        response = json.loads(raw) if isinstance(raw, str) else raw
    except json.JSONDecodeError as error:
        return None, f"transport_json_error:{error}"
    if not isinstance(response, dict):
        return None, "transport_response_not_object"
    if isinstance(response.get("error"), dict):
        error = response["error"]
        return None, "transport_error:" + str(error.get("message") or error.get("type") or "unknown")
    choices = response.get("choices")
    if not isinstance(choices, list) or not choices:
        return None, "transport_missing_choices"
    content = choices[0].get("message", {}).get("content") if isinstance(choices[0], dict) else None
    if not isinstance(content, str):
        return None, "transport_missing_content"
    return content, ""


def analyze_model_capture(path, cases):
    """Join actual public-extraction calls to cases and classify JSON recovery."""
    from evaluate_task_modules import load_model_json, normalize_task_output

    by_case = {case_capture_key(case): case for case in cases}
    records = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    grouped = collections.defaultdict(list)
    ignored = []
    for call_index, record in enumerate(records):
        payload = capture_payload(record)
        if payload is None:
            ignored.append(call_index)
            continue
        key = (
            json.dumps(logical_messages(payload.get("messages", [])), ensure_ascii=False, sort_keys=True, separators=(",", ":")),
            canonical_existing(payload.get("existing_shared", [])),
        )
        case = by_case.get(key)
        if case is None:
            ignored.append(call_index)
            continue
        grouped[case["id"]].append((call_index, record))

    diagnostics = {}
    total_strict = total_repaired = total_json_failed = total_normalized = 0
    total_http_errors = total_semantic_retries = total_transport_retries = 0
    for case in cases:
        attempts = []
        request_signatures = set()
        for call_index, record in grouped.get(case["id"], []):
            payload = capture_payload(record)
            content, transport_error = response_content(record)
            strict = repaired = structure_normalized = False
            raw = normalized = None
            parse_error = transport_error
            json_parse_failed = False
            if content is not None:
                try:
                    raw = json.loads(content)
                    strict = True
                except json.JSONDecodeError:
                    try:
                        raw, repaired = load_model_json(content)
                    except Exception as error:  # Keep the exact model content in the report.
                        parse_error = "json_parse_failed:" + str(error)
                        json_parse_failed = True
                if raw is not None:
                    normalized = normalize_task_output("extract_public_memory", raw)
                    structure_normalized = normalized != raw
            request_body = record.get("request", {}).get("messages", [])
            semantic_attempt = sum(message.get("role") == "assistant" for message in request_body)
            signature = json.dumps(record.get("request"), ensure_ascii=False, sort_keys=True, separators=(",", ":"))
            transport_retry = signature in request_signatures
            request_signatures.add(signature)
            total_strict += strict
            total_repaired += repaired
            total_json_failed += json_parse_failed
            total_normalized += structure_normalized
            total_http_errors += bool(transport_error)
            total_semantic_retries += semantic_attempt > 0
            total_transport_retries += transport_retry
            attempts.append({
                "call_index": call_index,
                "http_status": record.get("status"),
                "elapsed_ms": record.get("elapsed_ms"),
                "semantic_attempt": semantic_attempt,
                "transport_retry": transport_retry,
                "strict_json": strict,
                "syntax_repaired": repaired,
                "structure_normalized": structure_normalized,
                "parse_error": parse_error,
                "json_parse_failed": json_parse_failed,
                "raw_content": content,
                "parsed": raw,
                "normalized": normalized,
                "request_input": payload,
            })
        diagnostics[case["id"]] = {
            "calls": len(attempts),
            "attempts": attempts,
        }

    return {
        "path": str(path.resolve()),
        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "records": len(records),
        "ignored_non_public_calls": len(ignored),
        "public_calls": sum(item["calls"] for item in diagnostics.values()),
        "cases_skipped_before_model": sum(item["calls"] == 0 for item in diagnostics.values()),
        "strict_json_responses": total_strict,
        "syntax_repaired_responses": total_repaired,
        "failed_json_responses": total_json_failed,
        "structure_normalized_responses": total_normalized,
        "transport_error_calls": total_http_errors,
        "semantic_retry_calls": total_semantic_retries,
        "duplicate_transport_retry_calls": total_transport_retries,
        "cases": diagnostics,
    }


def prefilter_summary(rows, model_capture):
    cases = []
    false_negatives = []
    invalid_leaks = []
    extra_hints = []
    expected_count = invalid_count = 0
    for row in rows:
        expected = sorted({operation["category"] for operation in row["expected_operations"]})
        actual = []
        if model_capture:
            attempts = model_capture["cases"].get(row["id"], {}).get("attempts", [])
            if attempts:
                payload = attempts[0].get("request_input")
                actual = sorted(payload.get("eligible_shared_upserts", [])) if payload else []
        expected_count += bool(expected)
        if not expected:
            invalid_count += 1
            if actual:
                invalid_leaks.append({"id": row["id"], "actual": actual})
        else:
            missing = sorted(set(expected) - set(actual))
            extra = sorted(set(actual) - set(expected))
            if missing:
                false_negatives.append({"id": row["id"], "expected": expected, "actual": actual, "missing": missing})
            if extra:
                extra_hints.append({"id": row["id"], "expected": expected, "extra": extra})
        cases.append({
            "id": row["id"],
            "case_type": row["case_type"],
            "expected": expected,
            "actual": actual,
            "false_negative": bool(set(expected) - set(actual)),
            "invalid_leak": not expected and bool(actual),
            "extra_hints": sorted(set(actual) - set(expected)),
        })
    return {
        "cases": len(rows),
        "valid_cases": expected_count,
        "invalid_cases": invalid_count,
        "false_negatives": false_negatives,
        "invalid_leaks": invalid_leaks,
        "extra_hint_cases": extra_hints,
        "matrix": cases,
    }


class Live:
    def __init__(self, directory):
        self.directory = directory

    def call(self, agent, route, body, owner, home):
        headers = {
            "x-openid": owner, "x-subject-kind": "user",
            "x-speaker-verification": "verified", "x-home-id": home,
        }
        status, value, elapsed = http(self.directory / (agent + ".sock"), route, body, headers, 30)
        if status != 200:
            raise RuntimeError("api_failed:" + route + ":" + str(status) + ":" + str(value.get("error", {}).get("code")))
        return value, elapsed

    def message(self, agent, thread, turn, ordinal, role, text, final, owner):
        owner_digest = owner_id(owner)
        home = next(
            case_home for case_home in getattr(self, "homes", {}).get(owner_digest, [])
        ) if False else None
        # home is passed by the caller through the case-bound wrapper below.
        raise RuntimeError("message_requires_home")

    def send(self, case, ordinal, role, text, final):
        thread = "thread-" + case["id"]
        turn = "turn-" + case["id"]
        owner = "public-e2e-" + case["id"]
        home = "home-" + case["id"]
        body = {"thread_id": thread, "message": {
            "message_id": f"{turn}-{ordinal}", "turn_id": turn,
            "ordinal": ordinal, "role": role, "content": text,
            "final_message": final,
        }}
        return self.call("master-agent", "/v1/messages", body, owner, home)

    def status(self, case):
        return self.call(
            "master-agent", "/v1/maintenance/status",
            {"thread_id": "thread-" + case["id"]},
            "public-e2e-" + case["id"], "home-" + case["id"],
        )[0]

    def state(self, case):
        return self.call(
            "master-agent", "/v1/memory/public/state",
            {"thread_id": "thread-" + case["id"]},
            "public-e2e-" + case["id"], "home-" + case["id"],
        )[0]

    def settle_memory(self, case, timeout=240):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = self.status(case)
            memory = [item for item in value.get("recent", []) if item.get("kind") == "memory"]
            if any(item.get("state") == "dead" for item in memory):
                return value
            if memory and not any(item.get("state") in {"pending", "running"} for item in memory):
                return value
            time.sleep(0.2)
        raise RuntimeError("memory_drain_timeout:" + case["id"])


def run_batch(live, cases):
    rows = []
    for ordinal, case in enumerate(cases):
        started = time.monotonic()
        text = case["input"]["messages"][0]["content"]
        live.send(case, 0, "user", text, False)
        user_jobs = live.settle_memory(case)
        user_drain_ms = round((time.monotonic() - started) * 1000, 2)
        live.send(case, 1, "assistant", "好的。", True)
        jobs = live.settle_memory(case)
        result = live.state(case)
        after = response_items(result["categories"])
        failures = check_effect(case, after)
        memory_jobs = [item for item in jobs.get("recent", []) if item.get("kind") == "memory"]
        if any(item.get("state") == "dead" for item in memory_jobs):
            failures.append("dead_memory_job")
        rows.append({
            "id": case["id"],
            "group": case["group"],
            "case_type": case.get("case_type", "valid"),
            "message": text,
            "before": [
                {"id": ident, "category": category, "value": value}
                for category, items in category_items(case["input"].get("existing_shared", [])).items()
                for ident, value in items
            ],
            "expected_operations": case["expected"]["operations"],
            "after": [
                {"id": ident, "category": category, "value": value}
                for category, items in after.items()
                for ident, value in items
            ],
            "jobs": jobs,
            "user_jobs": user_jobs,
            "user_drain_ms": user_drain_ms,
            "maintenance_ms": round((time.monotonic() - started) * 1000, 2),
            "failures": sorted(set(failures)),
            "passed": not failures,
        })
    return rows


def md_json(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).replace("|", "\\|")


def md_cell(value):
    return str(value).replace("|", "\\|").replace("\n", "<br>")


def render_markdown(report):
    summary = report["summary"]
    capture = report.get("model_capture")
    prefilter = report.get("prefilter")
    lines = [
        "# 正式服务公共记忆端到端 120 轮评测", "",
        f"- Binary: `{report['binary']}`",
        f"- Binary SHA-256: `{report['binary_sha256']}`",
        f"- Fixture: `{report['fixture']}`",
        f"- Fixture SHA-256: `{report['fixture_sha256']}`",
        f"- Model: `{report['model']}`",
        f"- Model transport: `{report.get('model_transport_source', 'live')}`",
        f"- Workers: {report['workers']}",
        f"- 通过：**{summary['passed']}/{summary['total']}**",
        f"- 维护延迟 p50 / p95 / max：{summary['latency']['p50_ms']} / {summary['latency']['p95_ms']} / {summary['latency']['max_ms']} ms",
        f"- Dead jobs：{summary['dead_jobs']}", "",
        "## 测试边界", "",
        "- 每轮使用独立 owner/home 和预置 SQLite 前态，通过正式 daemon 的 `/v1/messages` 写入 user 和 final assistant。",
        "- user 消息实际经过 maintenance queue、`Policy::eligible_upserts`、`extract_public_memory`、JSON 恢复与结构规范化、确定性准入和 SQLite revision 提交；final assistant 用于验证同一轮次的去重闭环。",
        "- 模型语义错误不回写 fixture，不以修改测试集换取通过；JSON 修复、模型重试和最终维护结果分别记录。",
        "- 维护耗时是 user + final assistant 写入到该 thread 的 memory job drain 完成的总耗时，包含真实模型等待。", "",
        "## 结果总览", "",
        "| Case type | Passed | Total |", "|---|---:|---:|",
    ]
    for case_type, value in summary.get("case_types", {}).items():
        lines.append(f"| {case_type} | {value['passed']} | {value['total']} |")
    lines += ["", "| Group | Passed | Total |", "|---|---:|---:|"]
    for group, value in summary["groups"].items():
        lines.append(f"| {group} | {value['passed']} | {value['total']} |")

    if prefilter:
        lines += [
            "", "## eligible_upserts 前置过滤", "",
            "| 指标 | 结果 |", "|---|---:|",
            f"| 有效用例 | {prefilter['valid_cases']} |",
            f"| 无效用例 | {prefilter['invalid_cases']} |",
            f"| 六类类别误杀（有效期望类别缺失） | {len(prefilter['false_negatives'])} |",
            f"| 无效用例进入模型（前置过滤泄漏） | {len(prefilter['invalid_leaks'])} |",
            f"| 合法用例带额外类别提示 | {len(prefilter['extra_hint_cases'])} |", "",
        ]
        if prefilter["false_negatives"]:
            lines.append("- 误杀：" + "; ".join(md_json(item) for item in prefilter["false_negatives"]))
        else:
            lines.append("- 未发现六类有效期望类别被前置过滤误杀。")
        if prefilter["invalid_leaks"]:
            lines.append("- 泄漏：" + "; ".join(md_json(item) for item in prefilter["invalid_leaks"]))
        else:
            lines.append("- 24 条无效用例均未进入公共记忆模型。")
        if prefilter["extra_hint_cases"]:
            lines.append("- 额外类别提示只扩大候选范围，最终仍由模型语义和确定性准入裁决：" + "; ".join(md_json(item) for item in prefilter["extra_hint_cases"]))

    if capture:
        lines += [
            "", "## JSON 解析与恢复稳定性", "",
            "| 指标 | 结果 |", "|---|---:|",
            f"| 公共 extract 模型调用 | {capture['public_calls']} |",
            f"| 非公共 extract 模型调用（如同轮笔记） | {capture['ignored_non_public_calls']} |",
            f"| 未调用模型的用例 | {capture['cases_skipped_before_model']} |",
            f"| 原始严格 JSON | {capture['strict_json_responses']} |",
            f"| 经标准 json-repair 恢复 | {capture['syntax_repaired_responses']} |",
            f"| 最终 JSON 解析失败 | {capture['failed_json_responses']} |",
            f"| 结构规范化发生作用 | {capture['structure_normalized_responses']} |",
            f"| HTTP/transport 错误调用 | {capture['transport_error_calls']} |",
            f"| 语义纠正调用 | {capture['semantic_retry_calls']} |",
            f"| 相同 transport 重放调用 | {capture['duplicate_transport_retry_calls']} |", "",
            f"实际请求与响应留存：`{capture['path']}`，SHA-256 `{capture['sha256']}`。",
        ]

    lines += [
        "", "## 逐条维护", "",
        "| ID | Type | 输入 | 预筛期望 → 实际 | 模型调用 | JSON 恢复 | 维护前 | 期望操作 | 维护后 | Memory jobs | 耗时 ms | 结果 | 失败项 |",
        "|---|---|---|---|---:|---|---|---|---|---|---:|---|---|",
    ]
    prefilter_cases = {item["id"]: item for item in prefilter["matrix"]} if prefilter else {}
    for row in report["cases"]:
        model = row.get("model") or {"calls": 0, "attempts": []}
        attempts = model.get("attempts", [])
        recovery = "skipped"
        if attempts:
            strict = sum(item.get("strict_json", False) for item in attempts)
            repaired = sum(item.get("syntax_repaired", False) for item in attempts)
            normalized = sum(item.get("structure_normalized", False) for item in attempts)
            errors = sum(bool(item.get("parse_error")) for item in attempts)
            recovery = f"S{strict}/R{repaired}/N{normalized}"
            if errors:
                recovery += f"/E{errors}"
        pre = prefilter_cases.get(row["id"], {})
        hints = f"{md_json(pre.get('expected', []))} → {md_json(pre.get('actual', []))}"
        memory_jobs = md_json(row.get("jobs", {}).get("counts", {}))
        failures = ", ".join(row["failures"]) or "-"
        lines.append(
            f"| {row['id']} | {row['case_type']} | {md_cell(row['message'])} | {hints} | {model.get('calls', 0)} | {recovery} | "
            f"{md_json(row['before'])} | {md_json(row['expected_operations'])} | {md_json(row['after'])} | {memory_jobs} | "
            f"{row['maintenance_ms']} | {'PASS' if row['passed'] else 'FAIL'} | {failures} |"
        )

    if capture:
        lines += [
            "", "## 模型调用明细", "",
            "S=原始严格 JSON，R=经 json-repair，N=发生任务级结构规范化。HTTP 重放会保留为独立调用，便于区分网络故障和模型语义失败。", "",
            "| Case | Call | Attempt | HTTP | 耗时 ms | 恢复路径 | 结构变化 | 错误 |", "|---|---:|---:|---:|---:|---|---|---|",
        ]
        for row in report["cases"]:
            for call_number, attempt in enumerate((row.get("model") or {}).get("attempts", []), start=1):
                path = "strict" if attempt.get("strict_json") else "json-repair" if attempt.get("syntax_repaired") else "failed"
                lines.append(
                    f"| {row['id']} | {call_number} | {attempt.get('semantic_attempt', 0)} | {attempt.get('http_status')} | "
                    f"{attempt.get('elapsed_ms')} | {path} | {'yes' if attempt.get('structure_normalized') else 'no'} | "
                    f"{md_cell(attempt.get('parse_error') or '-')} |"
                )

        retries = [
            (row, call_number, attempt)
            for row in report["cases"]
            for call_number, attempt in enumerate((row.get("model") or {}).get("attempts", []), start=1)
            if attempt.get("semantic_attempt", 0) or attempt.get("transport_retry")
        ]
        lines += ["", "## 重试诊断", ""]
        if not retries:
            lines.append("没有发生模型语义重试或 transport 重放。")
        else:
            lines += ["| Case | Call | 类型 | 恢复路径 | 原始模型内容 |", "|---|---:|---|---|---|"]
            for row, call_number, attempt in retries:
                retry_type = "semantic" if attempt.get("semantic_attempt", 0) else "transport"
                path = "strict" if attempt.get("strict_json") else "json-repair" if attempt.get("syntax_repaired") else "failed"
                lines.append(
                    f"| {row['id']} | {call_number} | {retry_type} | {path} | "
                    f"{md_cell(attempt.get('raw_content') or attempt.get('parse_error') or '-')} |"
                )

    failures = [row for row in report["cases"] if not row["passed"]]
    lines += ["", "## 失败诊断", ""]
    if not failures:
        lines.append("没有失败用例。")
    else:
        for row in failures:
            model = row.get("model") or {"calls": 0, "attempts": []}
            recoveries = [
                {
                    "http_status": attempt.get("http_status"),
                    "elapsed_ms": attempt.get("elapsed_ms"),
                    "strict_json": attempt.get("strict_json"),
                    "syntax_repaired": attempt.get("syntax_repaired"),
                    "structure_normalized": attempt.get("structure_normalized"),
                    "parse_error": attempt.get("parse_error"),
                    "raw_content": attempt.get("raw_content"),
                }
                for attempt in model.get("attempts", [])
            ]
            lines += [
                f"### {row['id']}", "",
                f"- 输入：`{row['message']}`",
                f"- 维护前：`{md_json(row['before'])}`",
                f"- 期望：`{md_json(row['expected_operations'])}`",
                f"- 实际：`{md_json(row['after'])}`",
                f"- 失败项：`{', '.join(row['failures'])}`",
                f"- 模型调用：`{md_json(recoveries)}`", "",
            ]

    lines += [
        "## 链路结论", "",
        "- `/v1/messages`、maintenance 分区队列、公共记忆前置过滤、模型、JSON 恢复、重试、确定性准入、SQLite revision 和最终 state 读取均为正式 daemon 代码路径。",
        "- `S/R/N/E` 分别表示该用例各次模型调用的严格 JSON、json-repair、结构规范化和解析失败次数；修复成功不改变模型首次输出不严格的统计。",
        "- 无效用例是否调用模型由实际 capture 的 `eligible_shared_upserts` 和调用记录判定；有效用例期望类别缺失则计为前置过滤误杀。",
        "- dead 队列按用例 job 状态统计。模型语义漏提取、错分类和错字段属于模型质量问题；程序拒写、回滚、超时和 JSON 解析崩溃属于程序稳定性问题。",
    ]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-ready", type=Path, required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output-json", type=Path, required=True)
    parser.add_argument("--output-md", type=Path, required=True)
    parser.add_argument("--model-capture", type=Path)
    parser.add_argument("--workers", type=int, default=2, choices=range(1, 5))
    parser.add_argument("--limit", type=int, default=120)
    parser.add_argument("--ids", default="")
    args = parser.parse_args()
    args.output_json.parent.mkdir(parents=True, exist_ok=True)
    args.output_md.parent.mkdir(parents=True, exist_ok=True)
    cases = load_cases()
    if args.ids:
        selected = set(args.ids.split(","))
        cases = [case for case in cases if case["id"] in selected]
    cases = cases[:args.limit]
    if not cases:
        raise SystemExit("no cases selected")
    model = json.loads(args.model_ready.read_text())
    if model.get("openid_env"):
        raise SystemExit("use temporary model proxy ready file")
    with tempfile.TemporaryDirectory(prefix="asm-public-e2e-") as temporary:
        directory = Path(temporary)
        database = directory / "session.sqlite"
        seed_database(database, cases)
        config = directory / "service.toml"
        config.write_text(
            service_config(directory, model)
            .replace("workers = 2", f"workers = {args.workers}")
        )
        log_path = args.output_json.with_suffix(".service.log")
        with log_path.open("wb") as log:
            service_env = dict(os.environ)
            service_env.setdefault("RUST_LOG", "agent_session_service=debug")
            process = subprocess.Popen(
                [str(args.binary.resolve()), "--config", str(config)],
                stdout=log, stderr=log, start_new_session=True, env=service_env,
            )
            rows = []
            started = time.monotonic()
            try:
                wait_ready(directory, process)
                live = Live(directory)
                for case in cases:
                    batch = [case]
                    rows.extend(run_batch(live, batch))
                    print(json.dumps({"progress": len(rows), "passed": sum(row["passed"] for row in rows)}), flush=True)
                    partial = {
                        "status": "running", "cases": rows,
                        "summary": summarize_rows(rows),
                    }
                    args.output_json.write_text(json.dumps(partial, ensure_ascii=False, indent=2) + "\n")
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=20)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
                if database.exists():
                    with sqlite3.connect(database) as src, sqlite3.connect(args.output_json.with_suffix(".sqlite")) as dst:
                        src.backup(dst)
        model_capture = None
        prefilter = None
        if args.model_capture:
            if not args.model_capture.exists():
                raise RuntimeError("model_capture_missing:" + str(args.model_capture))
            model_capture = analyze_model_capture(args.model_capture, cases)
            prefilter = prefilter_summary(rows, model_capture)
            for row in rows:
                row["model"] = model_capture["cases"].get(row["id"], {"calls": 0, "attempts": []})
        report = {
            "status": "complete" if len(rows) == len(cases) else "partial",
            "finished_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "elapsed_seconds": round(time.monotonic() - started, 2),
            "binary": str(args.binary.resolve()),
            "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
            "fixture": str(FIXTURE.resolve()),
            "fixture_sha256": hashlib.sha256(FIXTURE.read_bytes()).hexdigest(),
            "model": model["model"], "workers": args.workers,
            "model_transport_source": model.get("source", "live"),
            "model_capture": model_capture,
            "prefilter": prefilter,
            "summary": summarize_rows(rows), "cases": rows,
        }
        args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
        args.output_md.write_text(render_markdown(report) + "\n")
        print(json.dumps(report["summary"], ensure_ascii=False, indent=2))
        return 0 if report["summary"]["passed"] == report["summary"]["total"] else 1


def summarize_rows(rows):
    groups = {}
    for group in sorted({row["group"] for row in rows}):
        selected = [row for row in rows if row["group"] == group]
        groups[group] = {"passed": sum(row["passed"] for row in selected), "total": len(selected)}
    case_types = {}
    for case_type in sorted({row["case_type"] for row in rows}):
        selected = [row for row in rows if row["case_type"] == case_type]
        case_types[case_type] = {"passed": sum(row["passed"] for row in selected), "total": len(selected)}
    return {
        "passed": sum(row["passed"] for row in rows), "total": len(rows),
        "failed": sum(not row["passed"] for row in rows),
        "dead_jobs": sum(row.get("jobs", {}).get("counts", {}).get("dead", 0) for row in rows),
        "groups": groups,
        "case_types": case_types,
        "latency": stats([row["maintenance_ms"] for row in rows]),
    }


if __name__ == "__main__":
    raise SystemExit(main())
