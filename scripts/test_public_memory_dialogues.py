#!/usr/bin/env python3
"""Run serial public-memory dialogue cases against a disposable local service.

The service uses the real configured model transport, but all messages and the
SQLite database are synthetic and isolated. The report records only structural
model outcomes and timings; it never copies credentials or trusted identities.
"""
import argparse
import hashlib
import json
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from evaluate_live import Live, ROOT, http, service_config, stats


def categories(value):
    return {item["category"]: item["value"] for item in value.get("categories", [])}


def exact_expected(actual, expected):
    return all(actual.get(key) == value for key, value in expected.items()) and all(
        key in expected or not value for key, value in actual.items()
    )


def public_state(live, owner, thread):
    value, elapsed = live.call("master-agent", "/v1/memory/public/state", {"thread_id": thread}, owner=owner)
    return categories(value), elapsed, value


def parse_model_json(content):
    text = content.strip()
    if text.startswith("```json") and text.endswith("```"):
        text = text[7:-3].strip()
    elif text.startswith("```") and text.endswith("```"):
        text = text[3:-3].strip()
    return json.loads(text), text


def model_json_stability(model):
    """Repeat representative public turns and score parse/schema/semantics.

    This deliberately calls the same prompt and wire contract as QwenModel;
    it is separate from the service test so a malformed first response is
    observable instead of being hidden by the service's repair path.
    """
    fixtures = [
        ("alias", "宝宝房就是次卧。", {}, ["device_aliases"]),
        ("clarification", "以后我说打开卧室灯，默认就是一楼的卧室灯。", {}, ["clarification_defaults"]),
        ("media", "我不喜欢周杰伦的歌，以后默认给我推荐武打片。", {}, ["media_preferences"]),
        ("volume", "以后音响默认音量调到40。", {}, ["volume_preference"]),
        ("locale", "以后都使用中文回复我。", {}, ["locale_preference"]),
        ("general", "以后给我的回复要求简洁明了。", {}, ["reply_preferences"]),
        ("skip", "打开宝宝房的灯，把音量调到40。", {}, []),
        ("alias_update", "以后宝宝房更改代表为次卧。", {"device_aliases": [{"alias": "宝宝房", "map": "儿童房"}]}, ["device_aliases"]),
        ("locale_delete", "忘记我的默认回复语言。", {"locale_preference": [{"locale": "zh-Hans"}]}, ["locale_preference"]),
    ]
    rows = []
    for repeat in range(2):
        for ident, message, existing, expected_categories in fixtures:
            request = {
                "model": model["model"], "stream": False, "temperature": 0,
                "reasoning_effort": "none", "max_tokens": 3072,
                "n_predict": 3072, "chat_template_kwargs": {"enable_thinking": False},
                "messages": [
                    {"role": "system", "content": (ROOT / "prompts/extract_public_memory.md").read_text()},
                    {"role": "user", "content": json.dumps({
                        "lang": "zh-Hans",
                        "messages": [{"role": "user", "content": message, "lang": "zh-Hans", "memory_extracted": False, "created_at_ms": 1}],
                        "existing_shared": [{"category": key, "value": value, "revision": 0, "updated_at_ms": 1} for key, value in existing.items()],
                        "eligible_shared_upserts": expected_categories,
                    }, ensure_ascii=False, separators=(",", ":"))},
                ],
            }
            row = {"id": ident, "repeat": repeat + 1}
            try:
                status, response, elapsed = http(model["socket_path"], model["endpoint"], request, timeout=120)
                row["elapsed_ms"] = elapsed
                if status != 200:
                    raise RuntimeError("model_http_failure")
                content = response["choices"][0]["message"]["content"]
                parsed, normalized = parse_model_json(content)
                row["raw_sha256"] = hashlib.sha256(content.encode()).hexdigest()
                row["parsed"] = parsed
                row["parse_ok"] = True
                row["schema_ok"] = (
                    set(parsed) == {"shared"}
                    and isinstance(parsed["shared"], list)
                    and all(set(item) == {"category", "value", "evidence"} for item in parsed["shared"])
                    and all(isinstance(item["value"], list) for item in parsed["shared"])
                )
                actual_categories = [item["category"] for item in parsed["shared"]]
                row["semantic_ok"] = sorted(actual_categories) == sorted(expected_categories)
                row["normalized_sha256"] = hashlib.sha256(json.dumps(parsed, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
            except Exception as error:
                row.update(parse_ok=False, schema_ok=False, semantic_ok=False, error=type(error).__name__)
            rows.append(row)
    stable = 0
    by_id = {}
    for row in rows:
        by_id.setdefault(row["id"], []).append(row)
    for ident, repeated in by_id.items():
        if len(repeated) == 2 and repeated[0].get("normalized_sha256") == repeated[1].get("normalized_sha256"):
            stable += 1
    return {
        "fixture_count": len(fixtures),
        "repetitions": 2,
        "samples": len(rows),
        "parse_success": sum(row.get("parse_ok", False) for row in rows),
        "schema_success": sum(row.get("schema_ok", False) for row in rows),
        "semantic_success": sum(row.get("semantic_ok", False) for row in rows),
        "stable_fixture_outputs": stable,
        "rows": rows,
    }


def run_dialogues(args, model):
    cases = [json.loads(line) for line in (ROOT / "evaluation/public_memory_dialogues.jsonl").read_text().splitlines() if line.strip()]
    rows = []
    maintenance_ms = []
    recall_ms = []
    with tempfile.TemporaryDirectory(prefix="asm-public-dialogues-") as tmp:
        directory = Path(tmp)
        config = directory / "service.toml"
        config.write_text(service_config(directory, model).replace("workers = 2", "workers = 1"))
        log_path = args.output.with_suffix(".service.log")
        with log_path.open("wb") as log:
            process = subprocess.Popen([str(args.binary.resolve()), "--config", str(config)], stdout=log, stderr=log)
            try:
                deadline = time.monotonic() + 20
                while not (directory / "master-agent.sock").exists():
                    if process.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("service_start_failed")
                    time.sleep(0.1)
                live = Live(directory, args.output)
                serial = 0
                last_state = {}
                for case in cases:
                    scenario = case["scenario"]
                    owner = "public-dialogue-" + scenario
                    thread = "thread-" + scenario
                    before, _, _ = public_state(live, owner, thread)
                    serial += 1
                    started = time.monotonic()
                    live.write("master-agent", thread, case["message"], owner=owner)
                    jobs = live.settle("master-agent", thread, owner=owner, timeout=240)
                    maintenance = round((time.monotonic() - started) * 1000, 2)
                    after, state_elapsed, state_payload = public_state(live, owner, thread)
                    maintenance_ms.append(maintenance)
                    query = case.get("query", case["message"])
                    _, recall_elapsed = live.call(
                        "master-agent", "/v1/memory/public/recall", {"thread_id": thread, "query": query}, owner=owner
                    )
                    recall_ms.append(recall_elapsed)
                    if case.get("expect_skip"):
                        passed = after == before
                        reason = "skip_state_unchanged" if passed else "skip_state_changed"
                    else:
                        expected = case["expected"]
                        passed = exact_expected(after, expected)
                        reason = "snapshot_match" if passed else "snapshot_mismatch"
                    if jobs.get("counts", {}).get("dead", 0):
                        passed = False
                        reason = "dead_job"
                    row = {
                        "id": case["id"],
                        "scenario": scenario,
                        "message": case["message"],
                        "before": before,
                        "after": after,
                        "expected": case.get("expected", {}),
                        "expect_skip": case.get("expect_skip", False),
                        "jobs": jobs.get("counts", {}),
                        "maintenance_ms": maintenance,
                        "state_ms": state_elapsed,
                        "passed": passed,
                        "reason": reason,
                    }
                    if not passed:
                        row["state_response"] = state_payload
                    rows.append(row)
                    args.output.write_text(json.dumps({"completed": False, "cases": rows}, ensure_ascii=False, indent=2) + "\n")
                    print(json.dumps({"id": case["id"], "passed": passed, "reason": reason}, ensure_ascii=False), flush=True)
                # A query-independent state check proves that recall filtering is
                # not being used as a substitute for persistence verification.
                last_state = rows[-1]["after"] if rows else {}
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
    report = {
        "track": "public_memory_dialogues",
        "synthetic_messages": True,
        "client_concurrency": 1,
        "model": model.get("model", "unknown"),
        "total": len(rows),
        "passed": sum(row["passed"] for row in rows),
        "failed": sum(not row["passed"] for row in rows),
        "by_scenario": {},
        "maintenance_latency": stats(maintenance_ms),
        "recall_latency": stats(recall_ms),
        "cases": rows,
        "last_state": last_state,
    }
    scenario_counts = {}
    for row in rows:
        item = scenario_counts.setdefault(row["scenario"], {"total": 0, "passed": 0})
        item["total"] += 1
        item["passed"] += int(row["passed"])
    report["by_scenario"] = scenario_counts
    return report


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-ready", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/ug-agent-sessiond")
    parser.add_argument("--output", type=Path, default=ROOT / "reports/public_memory_dialogues.json")
    parser.add_argument("--markdown-output", type=Path)
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    model = json.loads(args.model_ready.read_text())
    if model.get("openid_env"):
        raise SystemExit("model-ready must not contain a stored identity")
    report = run_dialogues(args, model)
    report["model_json_stability"] = model_json_stability(model)
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    markdown = [
        "# 公共记忆对话测试报告",
        "",
        f"- 测试轨道：真实端侧模型 + 临时本地 agent-session-service + 临时 SQLite",
        f"- 并发：{report['client_concurrency']}（串行）",
        f"- 对话用例：{report['passed']}/{report['total']} 通过",
        f"- 维护延迟：{report['maintenance_latency']}",
        f"- 公共记忆召回接口延迟：{report['recall_latency']}",
        "",
        "## 按场景统计",
        "",
        "| 场景 | 通过 | 总数 |",
        "| --- | ---: | ---: |",
    ]
    for name, item in report["by_scenario"].items():
        markdown.append(f"| `{name}` | {item['passed']} | {item['total']} |")
    stability = report["model_json_stability"]
    markdown += [
        "",
        "## 模型 JSON 稳定性",
        "",
        f"重复次数：{stability['repetitions']}；fixture：{stability['fixture_count']}；解析成功：{stability['parse_success']}/{stability['samples']}；schema 成功：{stability['schema_success']}/{stability['samples']}；语义类别成功：{stability['semantic_success']}/{stability['samples']}；两次规范化 JSON 完全一致：{stability['stable_fixture_outputs']}/{stability['fixture_count']}。",
        "",
        "## 失败用例",
        "",
    ]
    failures = [row for row in report["cases"] if not row["passed"]]
    if failures:
        markdown += ["| 用例 | 原因 | 实际状态 | 期望状态 |", "| --- | --- | --- | --- |"]
        for row in failures:
            markdown.append(f"| `{row['id']}` | {row['reason']} | `{json.dumps(row['after'], ensure_ascii=False)}` | `{json.dumps(row.get('expected', {}), ensure_ascii=False)}` |")
    else:
        markdown.append("无失败用例。")
    markdown += [
        "",
        "## 判定说明",
        "",
        "新增、更新、删除均按类别完整快照比较；跳过用例要求写入前后公共记忆状态完全不变。对话服务测试使用独立 owner/home/thread，避免跨场景污染。模型原始输出只在 JSON 稳定性统计中保存哈希，报告不保存凭据、OpenID 或完整身份信息。",
    ]
    md_path = args.markdown_output or args.output.with_suffix(".md")
    md_path.write_text("\n".join(markdown) + "\n")
    print(json.dumps({"report": str(args.output), "passed": report["passed"], "total": report["total"]}, ensure_ascii=False))
    raise SystemExit(0 if report["passed"] == report["total"] else 1)


if __name__ == "__main__":
    main()
