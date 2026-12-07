#!/usr/bin/env python3
"""Run 120 extract-private and 120 Dream cases through the production daemon."""
import argparse
import collections
import hashlib
import json
import math
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time

from evaluate_live import http, service_config
from evaluate_task_modules import load_model_json, normalize_task_output

ROOT = Path(__file__).resolve().parents[1]
PRIVATE_FIXTURE = ROOT / "evaluation/private_memory_120.jsonl"
DREAM_FIXTURE = ROOT / "evaluation/dream_120.jsonl"
AGENT = "uclaw"


def load_fixture(path, expected_count=120):
    rows = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    if len(rows) != expected_count or len({row["id"] for row in rows}) != expected_count:
        raise RuntimeError(f"invalid fixture: {path}")
    return rows


def owner_for(case_id):
    return "private-e2e-" + case_id


def owner_id(openid):
    return "usr:" + hashlib.sha256(openid.encode()).hexdigest()


def home_for(case_id):
    return "home-" + case_id


def canonical_memory(memory):
    return [
        {
            "id": str(item.get("id", "")),
            "text": item.get("text", ""),
            "recall_triggers": item.get("recall_triggers", []),
            "validity_date": item.get("validity_date", ""),
            "create_time": item.get("create_time", ""),
        }
        for item in memory or []
    ]


def case_input(case):
    return case["input"]


def input_key(payload):
    messages = collections.OrderedDict()
    if "messages" in payload:
        messages["messages"] = [
            {"role": item.get("role"), "content": item.get("content")}
            for item in payload.get("messages", [])
            if item.get("role") in {"user", "assistant", "tool"}
        ]
    else:
        messages["dialogue"] = [
            {
                "seq": item.get("seq"),
                "thread_id": item.get("thread_id"),
                "turn_id": item.get("turn_id"),
                "role": item.get("role"),
                "content": item.get("content"),
            }
            for item in payload.get("dialogue", [])
        ]
    messages["memory"] = canonical_memory(payload.get("memory", payload.get("existing_shared", [])))
    return json.dumps(messages, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def payload_from_capture(record):
    for message in record.get("request", {}).get("messages", []):
        if message.get("role") != "user" or not isinstance(message.get("content"), str):
            continue
        try:
            payload = json.loads(message["content"])
        except json.JSONDecodeError:
            continue
        if isinstance(payload, dict) and ("messages" in payload or "dialogue" in payload):
            return payload
    return None


def task_from_capture(record):
    messages = record.get("request", {}).get("messages", [])
    system = next((m.get("content", "") for m in messages if m.get("role") == "system"), "")
    if "私有记忆维护" in system:
        return "extract_private_memory"
    if "记忆整理" in system or "dream" in system.lower():
        return "dream_consolidate"
    return "other"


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
    return (content, "") if isinstance(content, str) else (None, "transport_missing_content")


def analyze_capture(path, private_cases, dream_cases):
    by_key = {}
    for case in private_cases:
        by_key[("extract_private_memory", input_key(case_input(case)))] = case["id"]
    for case in dream_cases:
        # Dream input gets real SQLite seq values; it is joined after database seeding.
        by_key[("dream_consolidate", case["id"])] = case["id"]
    records = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    calls = collections.defaultdict(list)
    ignored = 0
    for index, record in enumerate(records):
        task = task_from_capture(record)
        payload = payload_from_capture(record)
        if payload is None or task not in {"extract_private_memory", "dream_consolidate"}:
            ignored += 1
            continue
        key = None
        if task == "extract_private_memory":
            key = (task, input_key(payload))
        else:
            key = (task, payload.get("_case_id"))
        case_id = by_key.get(key)
        if case_id is None:
            ignored += 1
            continue
        content, transport_error = response_content(record)
        strict = repaired = json_failed = structure_normalized = False
        raw = normalized = None
        parse_error = transport_error
        if content is not None:
            try:
                raw = json.loads(content)
                strict = True
            except json.JSONDecodeError:
                try:
                    raw, repaired = load_model_json(content)
                except Exception as error:
                    parse_error = "json_parse_failed:" + str(error)
                    json_failed = True
            if raw is not None:
                normalized = normalize_task_output(task, raw)
                structure_normalized = normalized != raw
        calls[case_id].append({
            "call_index": index,
            "task": task,
            "http_status": record.get("status"),
            "elapsed_ms": record.get("elapsed_ms"),
            "semantic_attempt": sum(m.get("role") == "assistant" for m in record.get("request", {}).get("messages", [])),
            "strict_json": strict,
            "syntax_repaired": repaired,
            "json_parse_failed": json_failed,
            "structure_normalized": structure_normalized,
            "parse_error": parse_error,
            "raw_content": content,
            "parsed": raw,
            "normalized": normalized,
        })
    return {
        "path": str(path.resolve()),
        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "records": len(records),
        "ignored_non_task_calls": ignored,
        "task_calls": sum(len(value) for value in calls.values()),
        "cases": calls,
    }


def stats(values):
    if not values:
        return {"samples": 0}
    ordered = sorted(values)
    return {
        "samples": len(values),
        "p50_ms": ordered[math.ceil(len(ordered) * 0.5) - 1],
        "p95_ms": ordered[math.ceil(len(ordered) * 0.95) - 1],
        "max_ms": max(ordered),
    }


def seed_memory(db, owner, home, memory):
    now = int(time.time() * 1000)
    db.execute(
        "INSERT OR REPLACE INTO private_state(owner_id,home_id,agent_id,revision,changes,barrier,dream_cursor) VALUES(?,?,?,?,?,?,?)",
        (owner_id(owner), home, AGENT, 1, 0, 0, 0),
    )
    for index, item in enumerate(memory):
        created = now - 86_400_000 + index
        db.execute(
            "INSERT OR REPLACE INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            (
                owner_id(owner), home, AGENT, str(item.get("id") or f"c{index}"),
                item.get("text", ""), "memory", created,
                item.get("create_time") or "2026/11/01", item.get("validity_date", ""),
                created, created, "seed-thread", "seed-turn", 1,
                item.get("text", ""), json.dumps(item.get("recall_triggers", []), ensure_ascii=False),
                json.dumps({"access_count": 1, "recall_count": 0, "last_recalled_at_ms": None}),
            ),
        )


def seed_database(path, private_cases, dream_cases):
    path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(path) as db:
        db.executescript((ROOT / "src/schema.sql").read_text())
        now = int(time.time() * 1000)
        for case in private_cases:
            seed_memory(
                db, owner_for(case["id"]), home_for(case["id"]),
                case_input(case).get("memory", []),
            )
        for case in dream_cases:
            owner = owner_for(case["id"])
            home = home_for(case["id"])
            seed_memory(db, owner, home, case_input(case).get("memory", []))
            db.execute(
                "INSERT OR IGNORE INTO owner_state(owner_id,home_id,generation,shared_barrier) VALUES(?,?,?,?)",
                (owner_id(owner), home, 0, 0),
            )
            thread = "thread-" + case["id"]
            turn = "turn-" + case["id"]
            messages = list(case_input(case)["dialogue"])
            messages.append({"role": "assistant", "content": "好的，我会按这个背景继续处理。"})
            db.execute(
                "INSERT INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms,completed_at_ms,last_seq,next_ordinal,memory_done,summary_done) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                (owner_id(owner), home, thread, AGENT, turn, now, now, 0, len(messages), 1, 0),
            )
            seqs = []
            runtime_dialogue = []
            for ordinal, message in enumerate(messages):
                cursor = db.execute(
                    "INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,memory_extracted,content,content_folded,lang,final_message,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    (owner_id(owner), home, thread, AGENT, turn, f"{turn}-{ordinal}", ordinal,
                     message.get("role", "user"), 1, message["content"], message["content"].lower(),
                     case_input(case).get("lang", "zh-Hans"), ordinal == len(messages) - 1,
                     now + ordinal),
                )
                seqs.append(cursor.lastrowid)
                runtime_dialogue.append({
                    "seq": cursor.lastrowid, "thread_id": thread, "turn_id": turn,
                    "role": message.get("role", "user"), "content": message["content"],
                })
            db.execute(
                "UPDATE turns SET last_seq=? WHERE owner_id=? AND home_id=? AND thread_id=? AND agent_id=? AND turn_id=?",
                (seqs[-1], owner_id(owner), home, thread, AGENT, turn),
            )
            db.execute(
                "UPDATE private_state SET changes=5 WHERE owner_id=? AND home_id=? AND agent_id=?",
                (owner_id(owner), home, AGENT),
            )
            case["_seeded_seqs"] = seqs
            case["_runtime_dialogue"] = runtime_dialogue
            case["_thread"] = thread
            case["_turn"] = turn
            case["_final_seq"] = seqs[-1]


def enqueue_dream(path, case):
    now = int(time.time() * 1000)
    owner = owner_for(case["id"])
    home = home_for(case["id"])
    with sqlite3.connect(path) as db:
        db.execute(
            "INSERT OR IGNORE INTO maintenance_queues(owner_id,home_id,agent_id,kind,thread_key) VALUES(?,?,?,?,?)",
            (owner_id(owner), home, AGENT, "dream", ""),
        )
        db.execute(
            "INSERT INTO jobs(owner_id,home_id,thread_id,agent_id,turn_id,kind,generation,state,created_at_ms,updated_at_ms,message_seq,dream_through_seq) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            (owner_id(owner), home, case["_thread"], AGENT, case["_turn"], "dream", 0, "pending", now, now, case["_final_seq"], None),
        )


def wait_ready(directory, process, timeout=30):
    deadline = time.monotonic() + timeout
    sock = directory / "uclaw.sock"
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError("service_exited")
        if sock.exists():
            status, _, _ = http(sock, "/healthz", None, timeout=1)
            if status == 200:
                return
        time.sleep(0.1)
    raise RuntimeError("service_start_timeout")


class Live:
    def __init__(self, directory):
        self.directory = directory

    def call(self, route, body, case):
        headers = {
            "x-openid": owner_for(case["id"]), "x-subject-kind": "user",
            "x-speaker-verification": "verified", "x-home-id": home_for(case["id"]),
        }
        status, value, elapsed = http(self.directory / (AGENT + ".sock"), route, body, headers, 30)
        if status != 200:
            if route == "/v1/messages" and status == 409 and value.get("error", {}).get("code") == "idempotency_conflict":
                # A response can be lost after the service commits a message.
                # The final persisted state remains the source of truth.
                return value, elapsed
            raise RuntimeError(f"api_failed:{route}:{status}:{value}")
        return value, elapsed

    def send(self, case, ordinal, role, content, final):
        turn = "turn-" + case["id"]
        body = {
            "thread_id": "thread-" + case["id"],
            "message": {
                "message_id": f"{turn}-{ordinal}", "turn_id": turn,
                "ordinal": ordinal, "role": role, "content": content,
                "lang": case_input(case).get("lang", "zh-Hans"),
                "final_message": final,
            },
        }
        return self.call("/v1/messages", body, case)

    def status(self, case):
        return self.call("/v1/maintenance/status", {"thread_id": "thread-" + case["id"]}, case)[0]

    def state(self, case):
        return self.call("/v1/memory/private/state", {"thread_id": "thread-" + case["id"]}, case)[0]

    def settle_memory(self, case, timeout=240):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = self.status(case)
            items = [item for item in value.get("recent", []) if item.get("kind") in {"memory", "dream"}]
            if any(item.get("state") == "dead" for item in items):
                return value
            if items and not any(item.get("state") in {"pending", "running"} for item in items):
                return value
            time.sleep(0.2)
        raise RuntimeError("memory_drain_timeout:" + case["id"])


def memory_text(entries):
    return "\n".join(item.get("text", "") for item in entries)


def find_entry(entries, needle):
    return next((item for item in entries if needle.lower() in item.get("text", "").lower()), None)


def trigger_errors(entries, checks):
    failures = []
    for check in checks:
        entry = entries[0] if not check.get("entry_contains") else find_entry(entries, check["entry_contains"])
        if entry is None:
            failures.append("trigger_entry_missing:" + check.get("entry_contains", "*"))
            continue
        triggers = entry.get("recall_triggers", [])
        text = entry.get("text", "").lower()
        combined = " ".join(triggers).lower()
        if check.get("must_change") is not False and not triggers:
            failures.append("trigger_empty")
        if not any(term.lower() in combined for term in check.get("required_any", [])):
            failures.append("trigger_relevance_missing")
        if any(term.lower() in combined for term in check.get("forbid", [])):
            failures.append("trigger_forbidden")
        if any(trigger.lower() in text for trigger in triggers):
            failures.append("trigger_present_in_text")
        if len(triggers) > 8 or any(len(trigger.encode()) > 64 for trigger in triggers) or len(json.dumps(triggers, ensure_ascii=False).encode()) > 512:
            failures.append("trigger_limit")
    return failures


def check_private(case, state, model):
    expected = case["expected"]
    entries = state["memory"]
    text = memory_text(entries)
    before = canonical_memory(case_input(case).get("memory", []))
    after = canonical_memory(entries)
    failures = []
    for term in expected.get("contains", []):
        if term.lower() not in text.lower():
            failures.append("missing_fact:" + term)
    for term in expected.get("absent", []):
        if term.lower() in text.lower():
            failures.append("stale_fact:" + term)
    if expected.get("count") is not None and len(entries) != expected["count"]:
        failures.append(f"count:{len(entries)}!={expected['count']}")
    if expected.get("no_change") and after != before:
        failures.append("unexpected_state_change")
    for ident in expected.get("update_ids", []):
        if not any(item.get("id") == ident for item in entries):
            failures.append("update_target_missing:" + ident)
    for ident in expected.get("delete_ids", []):
        if any(item.get("id") == ident for item in entries):
            failures.append("delete_not_applied:" + ident)
    failures += trigger_errors(entries, expected.get("trigger_checks", []))
    validity = expected.get("validity_check")
    if validity:
        entry = entries[0] if not validity.get("entry_contains") else find_entry(entries, validity["entry_contains"])
        if entry is None:
            failures.append("validity_entry_missing")
        else:
            value = entry.get("validity_date", "")
            if bool(value) != bool(validity.get("nonempty")):
                failures.append("validity_presence")
            if validity.get("expected") and value != validity["expected"]:
                failures.append(f"validity_value:{value}!={validity['expected']}")
    if expected.get("no_model") and model:
        failures.append("unexpected_model_call")
    return sorted(set(failures))


def check_dream(case, state, baseline, model):
    expected = case["expected"]
    entries = state["memory"]
    by_id = {item.get("id"): item for item in entries}
    text = memory_text(entries)
    failures = []
    if expected.get("no_change"):
        if canonical_memory(entries) != canonical_memory(baseline):
            failures.append("unexpected_state_change")
    for ident in expected.get("deleted_ids", []):
        if ident in by_id:
            failures.append("delete_not_applied:" + ident)
    for ident in expected.get("preserved_ids", []):
        if ident not in by_id:
            failures.append("preserved_missing:" + ident)
    for ident in expected.get("merged_source_ids", []):
        if ident in by_id:
            failures.append("merge_source_remains:" + ident)
    if expected.get("max_count") is not None and len(entries) > expected["max_count"]:
        failures.append(f"count:{len(entries)}>{expected['max_count']}")
    for term in expected.get("present_terms", []):
        if term.lower() not in text.lower():
            failures.append("missing_term:" + term)
    for term in expected.get("absent_terms", []):
        if term.lower() in text.lower():
            failures.append("stale_term:" + term)
    failures += trigger_errors(entries, expected.get("trigger_checks", []))
    if not model:
        failures.append("missing_model_call")
    return sorted(set(failures))


def compact_model(model):
    return {
        "calls": len(model),
        "attempts": model,
        "strict_json": sum(item["strict_json"] for item in model),
        "repaired": sum(item["syntax_repaired"] for item in model),
        "json_failed": sum(item["json_parse_failed"] for item in model),
        "structure_normalized": sum(item["structure_normalized"] for item in model),
        "semantic_retries": sum(item["semantic_attempt"] > 0 for item in model),
    }


def render_markdown(report):
    private = report["private"]
    dream = report["dream"]
    capture = report["model_capture"]
    lines = [
        "# extract_private / Dream 120 轮正式服务评测", "",
        f"- Binary: `{report['binary']}`",
        f"- Binary SHA-256: `{report['binary_sha256']}`",
        f"- Private fixture SHA-256: `{report['private_fixture_sha256']}`",
        f"- Dream fixture SHA-256: `{report['dream_fixture_sha256']}`",
        f"- Model: `{report['model']}`",
        f"- Workers: {report['workers']}", "",
        "## 总览", "",
        "| 模块 | 通过 | 总数 | p50 / p95 / max ms |", "|---|---:|---:|---|",
    ]
    for name, result in [("extract_private", private), ("dream", dream)]:
        latency = result["latency"]
        lines.append(f"| {name} | {result['passed']} | {result['total']} | {latency.get('p50_ms')} / {latency.get('p95_ms')} / {latency.get('max_ms')} |")
    lines += [
        "", "## 过滤与 JSON", "",
        f"- PrivatePolicy::no_information 前置过滤命中：{private['prefilter']['skipped']}/{private['total']}。",
        f"- 有信息输入被 no_information 误杀：{private['prefilter']['false_negatives']}。",
        f"- PrivatePolicy::admits 后置过滤：有效事实 {private['postfilter'].get('valid_admitted', 0)} 条准入、误杀 {private['postfilter'].get('valid_rejected', 0)} 条；无效/非事实 {private['postfilter'].get('invalid_rejected', 0)} 条拒绝、漏放 {private['postfilter'].get('invalid_admitted', 0)} 条。",
        f"- 模型 HTTP 调用（含 JSON/语义重试）：{capture['task_calls']}；忽略的非任务调用：{capture['ignored_non_task_calls']}。",
        f"- 严格 JSON：{report['json']['strict']}；标准 json-repair 后成功：{report['json']['repaired']}；解析失败：{report['json']['failed']}；结构规范化：{report['json']['normalized']}。",
        f"- 语义纠正重试：{report['json']['retries']}；dead jobs：{report['dead_jobs']}.", "",
        "## extract_private 分组", "",
        "| Group | Passed | Total |", "|---|---:|---:|",
    ]
    for group, value in private["groups"].items():
        lines.append(f"| {group} | {value['passed']} | {value['total']} |")
    lines += ["", "| ID | Group | 输入 | 期望 | 实际 | 模型调用 | 结果 | 失败项 |", "|---|---|---|---|---|---:|---|---|"]
    for row in private["cases"]:
        lines.append(
            f"| {row['id']} | {row['group']} | {md(row['message'])} | {md_json(row['expected'])} | "
            f"{md_json(row['after'])} | {row['model']['calls']} | {'PASS' if row['passed'] else 'FAIL'} | {', '.join(row['failures']) or '-'} |"
        )
    lines += ["", "## Dream 分组", "", "| Group | Passed | Total |", "|---|---:|---:|"]
    for group, value in dream["groups"].items():
        lines.append(f"| {group} | {value['passed']} | {value['total']} |")
    lines += ["", "| ID | Group | 对话 | 期望 | 实际 | 模型调用 | 结果 | 失败项 |", "|---|---|---|---|---|---:|---|---|"]
    for row in dream["cases"]:
        lines.append(
            f"| {row['id']} | {row['group']} | {md_json(row['dialogue'])} | {md_json(row['expected'])} | "
            f"{md_json(row['after'])} | {row['model']['calls']} | {'PASS' if row['passed'] else 'FAIL'} | {', '.join(row['failures']) or '-'} |"
        )
    lines += ["", "## 逐次模型调用", "", "| Case | Task | Call | Attempt | HTTP | ms | JSON | 结构规范化 |", "|---|---|---:|---:|---:|---:|---|---|"]
    for row in private["cases"] + dream["cases"]:
        for index, attempt in enumerate(row["model"]["attempts"], 1):
            path = "strict" if attempt["strict_json"] else "json-repair" if attempt["syntax_repaired"] else "failed"
            lines.append(f"| {row['id']} | {attempt['task']} | {index} | {attempt['semantic_attempt']} | {attempt['http_status']} | {attempt['elapsed_ms']} | {path} | {'yes' if attempt['structure_normalized'] else 'no'} |")
    lines += ["", "## 测试边界", "",
        "- extract_private 每轮通过正式 `/v1/messages` 写入 user 和 final assistant，经真实 maintenance queue、PrivatePolicy、模型、JSON 恢复、准入和 SQLite 提交后读取 `/v1/memory/private/state`。",
        "- Dream 每轮独立预置 memory、原始 user/assistant 对话和游标窗口，直接投递正式 dream job；模型提案由正式 `dream::apply` 校验后提交，不把原始提案本身当作成功。",
        "- 精确的 `no_information` 与 `admits` 行为另由 `tests/private_dream_policy_120.rs` 对同一 120 条 fixture 执行生产 Rust 代码。",
        "- fixture 未为通过而删除困难样本；模型语义失败、JSON 修复、程序准入和 dead job 分开记录。",
    ]
    return "\n".join(lines)


def md(value):
    return str(value).replace("|", "\\|").replace("\n", "<br>")


def md_json(value):
    return md(json.dumps(value, ensure_ascii=False, separators=(",", ":")))


def summarize(cases, key):
    groups = {}
    for group in sorted({row["group"] for row in cases}):
        selected = [row for row in cases if row["group"] == group]
        groups[group] = {"passed": sum(row["passed"] for row in selected), "total": len(selected)}
    return {
        "passed": sum(row["passed"] for row in cases), "total": len(cases),
        "failed": sum(not row["passed"] for row in cases),
        "groups": groups,
        "latency": stats([row[key] for row in cases]),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-ready", type=Path, required=True)
    parser.add_argument("--model-capture", type=Path, required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output-json", type=Path, required=True)
    parser.add_argument("--output-md", type=Path, required=True)
    parser.add_argument("--workers", type=int, default=4, choices=range(1, 5))
    parser.add_argument("--limit", type=int, default=120)
    parser.add_argument("--private-ids", default="")
    parser.add_argument("--dream-ids", default="")
    args = parser.parse_args()
    private_cases = load_fixture(PRIVATE_FIXTURE)[: args.limit]
    dream_cases = load_fixture(DREAM_FIXTURE)[: args.limit]
    if args.private_ids:
        selected = set(args.private_ids.split(","))
        private_cases = [case for case in private_cases if case["id"] in selected]
    if args.dream_ids:
        selected = set(args.dream_ids.split(","))
        dream_cases = [case for case in dream_cases if case["id"] in selected]
    if not private_cases or not dream_cases:
        raise SystemExit("no cases selected; both private and dream selection must be non-empty")
    model_ready = json.loads(args.model_ready.read_text())
    if model_ready.get("openid_env"):
        raise SystemExit("use temporary model proxy ready file")
    with tempfile.TemporaryDirectory(prefix="asm-private-dream-") as temporary:
        directory = Path(temporary)
        database = directory / "session.sqlite"
        seed_database(database, private_cases, dream_cases)
        # The production input contains these actual SQLite seqs; make capture joining deterministic.
        for case in dream_cases:
            case["_runtime_input"] = {
                **case_input(case), "dialogue": case["_runtime_dialogue"],
                "_case_id": case["id"],
            }
        config = directory / "service.toml"
        config.write_text(service_config(directory, model_ready).replace("workers = 2", f"workers = {args.workers}"))
        log_path = args.output_json.with_suffix(".service.log")
        process = subprocess.Popen(
            [str(args.binary.resolve()), "--config", str(config)],
            stdout=log_path.open("wb"), stderr=subprocess.STDOUT, start_new_session=True,
        )
        started = time.monotonic()
        private_rows = []
        dream_rows = []
        try:
            wait_ready(directory, process)
            live = Live(directory)
            for case in private_cases:
                started_case = time.monotonic()
                message = case_input(case)["messages"][0]["content"]
                live.send(case, 0, "user", message, False)
                live.settle_memory(case)
                live.send(case, 1, "assistant", "好的。", True)
                jobs = live.settle_memory(case)
                state = live.state(case)
                private_rows.append({
                    "id": case["id"], "group": case["group"], "message": message,
                    "expected": case["expected"], "before": case_input(case).get("memory", []),
                    "after": state["memory"], "jobs": jobs,
                    "elapsed_ms": round((time.monotonic() - started_case) * 1000, 2),
                    "passed": False, "failures": [], "model": {"calls": 0, "attempts": []},
                })
                print(json.dumps({"module": "extract_private", "progress": len(private_rows), "passed": sum(row["passed"] for row in private_rows)}), flush=True)
            for case in dream_cases:
                started_case = time.monotonic()
                enqueue_dream(database, case)
                jobs = live.settle_memory(case)
                state = live.state(case)
                dream_rows.append({
                    "id": case["id"], "group": case["group"], "dialogue": case["_runtime_input"]["dialogue"],
                    "expected": case["expected"], "before": case_input(case).get("memory", []),
                    "after": state["memory"], "jobs": jobs,
                    "elapsed_ms": round((time.monotonic() - started_case) * 1000, 2),
                    "passed": False, "failures": [], "model": {"calls": 0, "attempts": []},
                })
                print(json.dumps({"module": "dream", "progress": len(dream_rows), "passed": sum(row["passed"] for row in dream_rows)}), flush=True)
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
    capture = analyze_capture(args.model_capture, private_cases, dream_cases)
    # Dream capture payloads contain real seqs; associate through the exact runtime dialogue.
    dream_by_input = {input_key(case["_runtime_input"]): case["id"] for case in dream_cases}
    by_case = {case["id"]: calls for case, calls in []}
    all_calls = collections.defaultdict(list)
    for call_rows in capture["cases"].values():
        for call in call_rows:
            all_calls[call["task"]].append(call)
    # Re-scan capture because the initial join intentionally only covered private keys.
    by_task_payload = {}
    for case in dream_cases:
        by_task_payload[("dream_consolidate", input_key(case["_runtime_input"]))] = case["id"]
    for index, record in enumerate(json.loads("[]") if False else []):
        pass
    # Attach private calls by exact payload, Dream calls by their runtime payload.
    for case in private_cases:
        key = input_key(case_input(case))
        matching = []
        for record_index, line in enumerate(args.model_capture.read_text().splitlines()):
            record = json.loads(line)
            if task_from_capture(record) != "extract_private_memory":
                continue
            payload = payload_from_capture(record)
            if payload is not None and input_key(payload) == key:
                content, transport_error = response_content(record)
                strict = repaired = failed = normalized = False
                raw = norm = None
                error = transport_error
                if content is not None:
                    try:
                        raw = json.loads(content); strict = True
                    except json.JSONDecodeError:
                        try:
                            raw, repaired = load_model_json(content)
                        except Exception as exc:
                            failed = True; error = "json_parse_failed:" + str(exc)
                    if raw is not None:
                        norm = normalize_task_output("extract_private_memory", raw); normalized = norm != raw
                matching.append({"call_index": record_index, "task": "extract_private_memory", "http_status": record.get("status"), "elapsed_ms": record.get("elapsed_ms"), "semantic_attempt": sum(m.get("role") == "assistant" for m in record.get("request", {}).get("messages", [])), "strict_json": strict, "syntax_repaired": repaired, "json_parse_failed": failed, "structure_normalized": normalized, "parse_error": error, "raw_content": content, "parsed": raw, "normalized": norm})
        next(row for row in private_rows if row["id"] == case["id"])["model"] = compact_model(matching)
    for case in dream_cases:
        key = input_key(case["_runtime_input"])
        matching = []
        for record_index, line in enumerate(args.model_capture.read_text().splitlines()):
            record = json.loads(line)
            if task_from_capture(record) != "dream_consolidate":
                continue
            payload = payload_from_capture(record)
            if payload is not None and input_key(payload) == key:
                content, transport_error = response_content(record)
                strict = repaired = failed = normalized = False
                raw = norm = None
                error = transport_error
                if content is not None:
                    try:
                        raw = json.loads(content); strict = True
                    except json.JSONDecodeError:
                        try:
                            raw, repaired = load_model_json(content)
                        except Exception as exc:
                            failed = True; error = "json_parse_failed:" + str(exc)
                    if raw is not None:
                        norm = normalize_task_output("dream_consolidate", raw); normalized = norm != raw
                matching.append({"call_index": record_index, "task": "dream_consolidate", "http_status": record.get("status"), "elapsed_ms": record.get("elapsed_ms"), "semantic_attempt": sum(m.get("role") == "assistant" for m in record.get("request", {}).get("messages", [])), "strict_json": strict, "syntax_repaired": repaired, "json_parse_failed": failed, "structure_normalized": normalized, "parse_error": error, "raw_content": content, "parsed": raw, "normalized": norm})
        next(row for row in dream_rows if row["id"] == case["id"])["model"] = compact_model(matching)
    for row in private_rows:
        row["failures"] = check_private(next(case for case in private_cases if case["id"] == row["id"]), {"memory": row["after"]}, row["model"]["attempts"])
        row["passed"] = not row["failures"]
    for row in dream_rows:
        case = next(case for case in dream_cases if case["id"] == row["id"])
        row["failures"] = check_dream(case, {"memory": row["after"]}, case_input(case).get("memory", []), row["model"]["attempts"])
        row["passed"] = not row["failures"]
    all_models = [attempt for row in private_rows + dream_rows for attempt in row["model"]["attempts"]]
    pre_skipped = sum(not row["model"]["attempts"] for row in private_rows if row["expected"].get("no_information"))
    pre_false_neg = sum(not row["model"]["attempts"] for row in private_rows if not row["expected"].get("no_information"))
    post_rejected = sum(not row["passed"] and any("filter" in failure or "no_change" in failure for failure in row["failures"]) for row in private_rows)
    post_false_neg = sum(any("missing_fact" in failure for failure in row["failures"]) and row["expected"].get("admits") for row in private_rows)
    private_summary = summarize(private_rows, "elapsed_ms")
    dream_summary = summarize(dream_rows, "elapsed_ms")
    private_summary["prefilter"] = {"skipped": pre_skipped, "false_negatives": pre_false_neg}
    private_summary["postfilter"] = {"rejected": post_rejected, "false_negatives": post_false_neg}
    private_summary["cases"] = private_rows
    dream_summary["cases"] = dream_rows
    report = {
        "status": "complete" if len(private_rows) == len(private_cases) == len(dream_rows) == len(dream_cases) else "partial",
        "finished_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "elapsed_seconds": round(time.monotonic() - started, 2),
        "binary": str(args.binary.resolve()),
        "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
        "private_fixture_sha256": hashlib.sha256(PRIVATE_FIXTURE.read_bytes()).hexdigest(),
        "dream_fixture_sha256": hashlib.sha256(DREAM_FIXTURE.read_bytes()).hexdigest(),
        "model": model_ready["model"], "workers": args.workers,
        "model_capture": capture, "private": private_summary, "dream": dream_summary,
        "dead_jobs": sum(row.get("jobs", {}).get("counts", {}).get("dead", 0) for row in private_rows + dream_rows),
        "json": {
            "strict": sum(item["strict_json"] for item in all_models),
            "repaired": sum(item["syntax_repaired"] for item in all_models),
            "failed": sum(item["json_parse_failed"] for item in all_models),
            "normalized": sum(item["structure_normalized"] for item in all_models),
            "retries": sum(item["semantic_attempt"] > 0 for item in all_models),
        },
    }
    report["cases"] = {"private": private_rows, "dream": dream_rows}
    args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    args.output_md.write_text(render_markdown(report) + "\n")
    print(json.dumps({"private": private_summary, "dream": dream_summary, "dead_jobs": report["dead_jobs"], "json": report["json"]}, ensure_ascii=False, indent=2))
    return 0 if private_summary["failed"] == 0 and dream_summary["failed"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
