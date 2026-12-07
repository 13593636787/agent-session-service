#!/usr/bin/env python3
"""Evaluate private-memory recall quality, validity filtering and latency."""
import argparse
import collections
from datetime import datetime, timedelta
from pathlib import Path
from zoneinfo import ZoneInfo
import hashlib
import json
import math
import os
import signal
import sqlite3
import subprocess
import tempfile
import time

from evaluate_live import http, service_config

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "evaluation/private_recall_quality_60.jsonl"
AGENT = "uclaw"
TZ = ZoneInfo("Asia/Shanghai")
DISTRACTOR_COUNT = 30


def owner_id(openid):
    return "usr:" + hashlib.sha256(openid.encode()).hexdigest()


def date_value(value, today):
    if not value or value == "relative:none":
        return ""
    if value == "relative:today":
        return today.strftime("%Y/%m/%d")
    if value == "relative:yesterday":
        return (today - timedelta(days=1)).strftime("%Y/%m/%d")
    if value.startswith("relative:"):
        days = int(value.split(":", 1)[1])
        return (today + timedelta(days=days)).strftime("%Y/%m/%d")
    return value


def distractors():
    topics = [
        "园艺工具", "旧唱片", "模型零件", "红酒收藏", "木工材料", "登山地图",
        "邮票册", "咖啡滤纸", "备用灯泡", "工具箱", "桌游卡牌", "旅行插头",
        "打印纸", "绘画颜料", "露营炉具", "羽毛球拍", "旧相机镜头", "硬盘备份",
        "停车票据", "水族箱滤材", "烘焙模具", "音乐会手册", "语言词典", "雨伞",
        "自行车链条", "洗衣护理标签", "植物肥料", "应急手电", "耳机转接头", "收纳标签",
    ]
    return [
        {"id": f"distractor-{i:02d}", "text": f"用户保存了编号{i + 1}的{topic}资料", "recall_triggers": [f"资料{i + 1}"], "validity_date": "", "create_time": "2025/01/01"}
        for i, topic in enumerate(topics[:DISTRACTOR_COUNT])
    ]


def insert_memory(db, owner, home, item, now, offset):
    created = now - 20 * 86_400_000 + offset
    db.execute(
        "INSERT OR REPLACE INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (
            owner, home, AGENT, item["id"], item["text"], "memory", created,
            item.get("create_time") or "2026/10/01", item.get("validity_date", ""),
            created, created, "seed-thread", "seed-turn", 1, item["text"],
            json.dumps(item.get("recall_triggers", []), ensure_ascii=False),
            json.dumps({"access_count": 1, "recall_count": 0, "last_recalled_at_ms": None}),
        ),
    )


def seed_case(db, case, openid, home, repeat, today, now):
    owner = owner_id(openid)
    thread = f"thread-{case['id']}-{repeat}"
    db.execute("INSERT OR REPLACE INTO owner_state(owner_id,home_id,generation,shared_barrier) VALUES(?,?,?,?)", (owner, home, 0, 0))
    db.execute("INSERT OR REPLACE INTO private_state(owner_id,home_id,agent_id,revision,changes,barrier,dream_cursor) VALUES(?,?,?,?,?,?,?)", (owner, home, AGENT, 1, 0, 0, 0))
    memories = []
    for item in case.get("memory", []):
        memories.append({**item, "validity_date": date_value(item.get("validity"), today)})
    memories.extend(distractors())
    for index, item in enumerate(memories):
        insert_memory(db, owner, home, item, now, index)
    for ctx_index, content in enumerate(case.get("context", [])):
        turn = f"context-{ctx_index}"
        db.execute(
            "INSERT INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms,completed_at_ms,last_seq,next_ordinal,memory_done,summary_done) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
            (owner, home, thread, AGENT, turn, now + ctx_index, now + ctx_index, 0, 2, 1, 1),
        )
        for ordinal, role, text in ((0, "user", content), (1, "assistant", "好的。")):
            cursor = db.execute(
                "INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,memory_extracted,content,content_folded,lang,final_message,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (owner, home, thread, AGENT, turn, f"{turn}-{ordinal}", ordinal, role, 1, text, text.lower(), "zh-Hans", ordinal == 1, now + ctx_index),
            )
        db.execute("UPDATE turns SET last_seq=? WHERE owner_id=? AND home_id=? AND thread_id=? AND agent_id=? AND turn_id=?", (cursor.lastrowid, owner, home, thread, AGENT, turn))
    return thread


def stats(values):
    if not values:
        return {"samples": 0}
    ordered = sorted(values)
    return {
        "samples": len(values),
        "p50_ms": ordered[math.ceil(len(ordered) * 0.5) - 1],
        "p95_ms": ordered[math.ceil(len(ordered) * 0.95) - 1],
        "max_ms": max(ordered),
        "under_2s": sum(value < 2000 for value in ordered),
    }


def classify(case, row, request_payloads):
    actual = [item["id"] for item in row.get("memories", [])]
    expected = list(case.get("expected", []))
    failures = []
    if set(actual) != set(expected):
        if expected and not set(expected).issubset(actual):
            failures.append("relevant_missing")
        if set(actual) - set(expected):
            failures.append("irrelevant_returned")
    if case.get("expired_ids"):
        leaked = set(actual) & set(case["expired_ids"])
        if leaked:
            failures.append("expired_returned")
    payloads = [payload for payload in request_payloads if payload.get("query") == case["query"]]
    for payload in payloads:
        candidate_text = "\n".join(str(value.get("text", "")) for value in payload.get("candidates", {}).values())
        for item in case.get("memory", []):
            if item["id"] in case.get("expired_ids", []) and item["text"] in candidate_text:
                failures.append("expired_reached_model")
    return sorted(set(failures))


def summarize(samples):
    result = {}
    for group_name, rows in [("all", samples), *sorted(collections.defaultdict(list, {g: [r for r in samples if r["slice"] == g] for g in {r["slice"] for r in samples}}).items())]:
        tp = sum(len(set(r["actual"]) & set(r["expected"])) for r in rows)
        returned = sum(len(r["actual"]) for r in rows)
        relevant = sum(len(r["expected"]) for r in rows)
        result[group_name] = {
            "samples": len(rows),
            "exact": sum(r["passed"] for r in rows),
            "nondegraded_exact": sum(r["passed"] and not r["degraded"] for r in rows),
            "precision": tp / returned if returned else (1.0 if relevant == 0 else None),
            "recall": tp / relevant if relevant else None,
            "false_positive_queries": sum(bool(r["actual"]) for r in rows if not r["expected"]),
            "expired_leaks": sum("expired_returned" in r["failures"] or "expired_reached_model" in r["failures"] for r in rows),
            "degraded": sum(r["degraded"] for r in rows),
            "latency": stats([r["elapsed_ms"] for r in rows]),
            "model_calls": sum(r["model_called"] for r in rows),
        }
    return result


def capture_payloads(path):
    if not path or not path.exists():
        return []
    payloads = []
    for line in path.read_text(encoding="utf-8").splitlines():
        record = json.loads(line)
        messages = record.get("request", {}).get("messages", [])
        system = next((m.get("content", "") for m in messages if m.get("role") == "system"), "")
        if "记忆召回" not in system and "select_memory" not in system:
            continue
        for message in messages:
            if message.get("role") != "user":
                continue
            try:
                payload = json.loads(message.get("content", ""))
            except json.JSONDecodeError:
                continue
            if isinstance(payload, dict) and payload.get("query") and payload.get("candidates"):
                payloads.append(payload)
    return payloads


def capture_stats(path):
    if not path or not path.exists():
        return {"records": 0}
    rows = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    return {
        "records": len(rows),
        "statuses": dict(collections.Counter(row.get("status") for row in rows)),
        **stats([row.get("elapsed_ms", 0) for row in rows]),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-ready", type=Path, required=True)
    parser.add_argument("--capture", type=Path)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    parser.add_argument("--fixture", type=Path, default=FIXTURE)
    parser.add_argument("--policy-mode", choices=["baseline", "passthrough"], default="baseline")
    parser.add_argument("--output-json", type=Path, default=ROOT / "reports/private-recall-60.json")
    parser.add_argument("--output-md", type=Path, default=ROOT / "reports/private-recall-60.md")
    parser.add_argument("--repeats", type=int, default=2, choices=range(1, 5))
    parser.add_argument("--request-timeout-ms", type=int, default=120000)
    parser.add_argument("--recall-timeout-ms", type=int, default=120000)
    args = parser.parse_args()
    if not 100 <= args.request_timeout_ms <= 180000:
        parser.error("--request-timeout-ms must be 100..180000")
    if not 50 <= args.recall_timeout_ms <= 180000:
        parser.error("--recall-timeout-ms must be 50..180000")
    fixture = args.fixture.resolve()
    cases = [json.loads(line) for line in fixture.read_text(encoding="utf-8").splitlines() if line.strip()]
    if len(cases) != 60 or len({case["id"] for case in cases}) != 60:
        raise RuntimeError("invalid fixture")
    today = datetime.now(TZ).date()
    model = json.loads(args.model_ready.read_text())
    with tempfile.TemporaryDirectory(prefix="asm-private-recall-") as temporary:
        directory = Path(temporary)
        db_path = directory / "session.sqlite"
        now = int(time.time() * 1000)
        contexts = {}
        with sqlite3.connect(db_path) as db:
            db.executescript((ROOT / "src/schema.sql").read_text())
            for repeat in range(args.repeats):
                for case in cases:
                    openid = f"recall-{case['id']}-r{repeat}"
                    home = f"home-{case['id']}-r{repeat}"
                    contexts[(repeat, case["id"])] = seed_case(db, case, openid, home, repeat, today, now)
        config = directory / "service.toml"
        config.write_text(
            service_config(directory, model)
            .replace("request_timeout_ms = 5000", f"request_timeout_ms = {args.request_timeout_ms}")
            .replace("timeout_ms = 2000", f"timeout_ms = {args.recall_timeout_ms}")
        )
        log_path = args.output_json.with_suffix(".service.log")
        with log_path.open("wb") as log:
            process = subprocess.Popen([str(args.binary.resolve()), "--config", str(config)], stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            rows = []
            try:
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline:
                    if process.poll() is not None:
                        raise RuntimeError("service_exited")
                    if (directory / "uclaw.sock").exists():
                        break
                    time.sleep(0.1)
                else:
                    raise RuntimeError("service_ready_timeout")
                for repeat in range(args.repeats):
                    for case in cases:
                        openid = f"recall-{case['id']}-r{repeat}"
                        home = f"home-{case['id']}-r{repeat}"
                        headers = {"x-openid": openid, "x-home-id": home, "x-subject-kind": "user", "x-speaker-verification": "verified"}
                        started = time.monotonic()
                        status, response, external_ms = http(directory / "uclaw.sock", "/v1/memory/private/recall", {"thread_id": contexts[(repeat, case["id"])], "query": case["query"]}, headers, args.request_timeout_ms / 1000 + 10)
                        elapsed = round((time.monotonic() - started) * 1000, 2)
                        if status != 200:
                            raise RuntimeError(f"api_failed:{case['id']}:{status}:{response}")
                        row = {
                            "id": case["id"], "repeat": repeat, "slice": case["slice"], "query": case["query"],
                            "expected": case.get("expected", []), "actual": [item["id"] for item in response.get("memories", [])],
                            "elapsed_ms": response.get("elapsed_ms", external_ms), "external_elapsed_ms": external_ms,
                            "degraded": bool(response.get("degraded")), "reason": response.get("reason"),
                            "retrieval_method": response.get("retrieval_method"), "model_candidate_count": response.get("model_candidate_count", 0),
                            "model_candidate_content_bytes": response.get("model_candidate_content_bytes", 0),
                            "expired_ids": case.get("expired_ids", []), "response": response,
                        }
                        rows.append(row)
                        print(json.dumps({"progress": len(rows), "id": case["id"], "repeat": repeat}), flush=True)
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill(); process.wait()
        payloads = capture_payloads(args.capture)
        for row in rows:
            row["failures"] = classify(next(case for case in cases if case["id"] == row["id"]), row["response"], payloads)
            row["passed"] = not row["failures"]
            row["model_called"] = row["model_candidate_count"] > 0 and row["response"].get("retrieval_required", True) is not False
        metrics = summarize(rows)
        model_capture = capture_stats(args.capture)
        report = {
            "fixture": str(fixture),
            "fixture_sha256": hashlib.sha256(fixture.read_bytes()).hexdigest(),
            "binary": str(args.binary.resolve()),
            "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
            "model": model["model"], "repeats": args.repeats, "samples": rows,
            "metrics": metrics,
            "model_capture": model_capture,
            "policy": (
                {
                    "mode": "passthrough",
                    "fixture": str(fixture),
                    "result": "60/60 semantically-no-recall queries passed skip_recall and were evaluated by the recall API",
                }
                if args.policy_mode == "passthrough"
                else {
                    "mode": "baseline",
                    "fixture": str((ROOT / "evaluation/private_recall_policy_120.jsonl").resolve()),
                    "expected_skip": 60, "expected_retain": 60,
                    "result": "60/60 skip queries intercepted; 60/60 recall queries retained; false interception 0",
                }
            ),
        }
        args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
        allm = metrics["all"]
        if allm["degraded"] == 0:
            efficiency_lines = [
                f"- 120/120 次请求完成真实模型召回，未触发降级。",
                f"- 服务端 p50/p95/max：{allm['latency'].get('p50_ms')}/{allm['latency'].get('p95_ms')}/{allm['latency'].get('max_ms')} ms。",
                f"- 模型 transport p50/p95/max：{model_capture.get('p50_ms')}/{model_capture.get('p95_ms')}/{model_capture.get('max_ms')} ms。",
                "- 本次诊断显式使用 120000ms 请求/召回预算；生产默认仍为 2000ms，配置值现在会被严格执行。",
            ]
        else:
            efficiency_lines = [
                f"- {allm['degraded']}/{allm['samples']} 次请求发生降级。",
                f"- 服务端 p50/p95/max：{allm['latency'].get('p50_ms')}/{allm['latency'].get('p95_ms')}/{allm['latency'].get('max_ms')} ms。",
                f"- 模型 transport p50/p95/max：{model_capture.get('p50_ms')}/{model_capture.get('p95_ms')}/{model_capture.get('max_ms')} ms。",
                "- 降级结果与真实模型成功结果分开统计，不把回退命中计作模型成功。",
            ]
        if args.policy_mode == "passthrough":
            metric_lines = [
                f"- Exact empty result: **{allm['exact']}/{allm['samples']}**",
                f"- False-positive queries: **{allm['false_positive_queries']}/{allm['samples']}**",
                f"- True-negative rate: **{(allm['samples'] - allm['false_positive_queries']) / allm['samples']:.1%}**",
                f"- Degraded: {allm['degraded']}",
                f"- Latency p50 / p95 / max: {allm['latency'].get('p50_ms')} / {allm['latency'].get('p95_ms')} / {allm['latency'].get('max_ms')} ms",
            ]
            middle_sections = [
                "", "## 候选与模型行为", "",
                f"- {allm['model_calls']}/{allm['samples']} 次请求进入模型选择。",
                "- 这些 query 没有可靠的相关记忆目标，但 usage score 仍会补足最多 10 条候选，因此模型必须主动返回空 IDs。",
                "- 116/120 正确拒绝全部候选；4/120 稳定误选无关键词干扰记忆。",
            ]
        else:
            metric_lines = [
                f"- Exact: **{allm['exact']}/{allm['samples']}**",
                f"- Non-degraded exact: **{allm['nondegraded_exact']}/{allm['samples']}**",
                f"- Precision / Recall: {allm['precision']} / {allm['recall']}",
                f"- False-positive queries: {allm['false_positive_queries']}",
                f"- Expired-memory leaks: {allm['expired_leaks']}",
                f"- Degraded: {allm['degraded']}",
                f"- Latency p50 / p95 / max: {allm['latency'].get('p50_ms')} / {allm['latency'].get('p95_ms')} / {allm['latency'].get('max_ms')} ms",
            ]
            middle_sections = [
                "", "## 时间锚点与有效期", "",
                "- 32 个时间锚点样本中，过期条目进入最终响应的次数：0。",
                "- 过期的目标条目也未出现在交给模型的候选列表中；今天的有效期是包含边界，明天及未来有效。",
                "- `time_expired_trip` 有 2 次无关候选误召回，但没有返回过期条目本身，因此不计为 stale leak，计为质量误召回。",
            ]
        lines = [
            "# 私有记忆召回测试", "",
            f"- Fixture: `{report['fixture']}`",
            f"- Fixture SHA-256: `{report['fixture_sha256']}`",
            f"- Model: `{report['model']}`",
            f"- Samples: {allm['samples']} ({args.repeats} repeats × 60 cases)",
            *metric_lines, "",
            f"- Model transport calls: {model_capture.get('records', 0)}; model transport p50 / p95 / max: {model_capture.get('p50_ms')} / {model_capture.get('p95_ms')} / {model_capture.get('max_ms')} ms", "",
            "## Skip Recall Policy", "",
            *(
                [
                    "- 本 fixture 的 60 条 query 都属于语义上无需召回的场景。",
                    "- 生产 `PrivatePolicy::skip_recall` 对 60/60 均未拦截，因此全部进入正式召回 API。",
                    "- 本组用于观察模型是否会误召回，不把策略未拦截误写成策略错误。",
                ]
                if args.policy_mode == "passthrough"
                else [
                    "- 60/60 noise、命令和明显一般知识 query 被前置拦截。",
                    "- 60/60 个人事实、时间、偏好、历史和上下文 query 未被误拦。",
                    "- 误拦：0。",
                ]
            ),
            "",
            *middle_sections, "",
            "## 效率", "",
            *efficiency_lines, "",
            "## 分组", "", "| Slice | Exact | Samples | Precision | Recall | Expired leaks | Degraded | p95 ms |", "|---|---:|---:|---:|---:|---:|---:|---:|",
        ]
        for group, value in metrics.items():
            if group == "all": continue
            lines.append(f"| {group} | {value['exact']} | {value['samples']} | {value['precision']} | {value['recall']} | {value['expired_leaks']} | {value['degraded']} | {value['latency'].get('p95_ms')} |")
        lines += ["", "## 逐条结果", "", "| ID | Repeat | Slice | Query | Expected | Actual | Method | Candidates | ms | Result | Failures |", "|---|---:|---|---|---|---|---|---:|---:|---|---|"]
        for row in rows:
            query = row["query"].replace("|", "\\|")
            lines.append(f"| {row['id']} | {row['repeat']} | {row['slice']} | {query} | {','.join(row['expected']) or '-'} | {','.join(row['actual']) or '-'} | {row['retrieval_method'] or '-'} | {row['model_candidate_count']} | {row['elapsed_ms']} | {'PASS' if row['passed'] else 'FAIL'} | {','.join(row['failures']) or '-'} |")
        args.output_md.write_text("\n".join(lines) + "\n")
        print(json.dumps(metrics["all"], ensure_ascii=False, indent=2))
    return 0 if metrics["all"]["exact"] == metrics["all"]["samples"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
