#!/usr/bin/env python3
"""Measure real-model recall near the 2 KiB active-memory limit.

Seeds only a disposable local SQLite database; this is a recall diagnostic,
not an extraction/dream quality test. No NAS database or service is changed.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time

from evaluate_live import ROOT, http, service_config, stats


def fixture():
    topics = ["书法", "国画", "游泳", "篮球", "羽毛球", "排球", "围棋", "象棋",
              "烘焙", "园艺", "摄影", "陶艺", "编织", "钢琴", "小提琴", "吉他",
              "笛子", "英语", "法语", "德语", "数学", "历史", "地理", "天文",
              "植物", "动物", "木工", "剪纸", "篆刻", "茶艺", "花艺", "刺绣",
              "手账", "收藏", "模型", "机器人", "编程", "写作", "诗歌", "演讲"]
    facts = [topic + "资料每月整理，存书柜。" for topic in topics]
    facts[17] = "周六去安昌古镇，门票与交通预算三百元。"
    # Preserve 40 reference IDs and all query-bearing facts, using concise
    # complete clauses. This measures 2 KiB, not the previous 4 KiB wording.
    for index in range(len(facts)):
        addition = "供学习用。"
        if sum(len((text + "\n").encode()) for text in facts) + len(addition.encode()) > 2048 - len("架号:".encode()):
            break
        facts[index] += addition
    remaining = 2048 - sum(len((text + "\n").encode()) for text in facts)
    # A meaningful ASCII shelf code fills the exact boundary without slicing UTF-8.
    facts[0] += "架号:" + "A" * (remaining - len("架号:".encode()))
    active_bytes = sum(len((text + "\n").encode()) for text in facts)
    if active_bytes != 2048:
        raise RuntimeError("capacity_fixture_size")
    return facts, active_bytes


def capacity_accounting(facts):
    """Separate byte limits from the incidental number of seeded entries."""
    content = sum(len(text.encode('utf-8')) for text in facts)
    separators = len(facts)
    return {
        'active_limit_bytes': 2048,
        'active_content_bytes': content,
        'active_separator_bytes': separators,
        'active_bytes': content + separators,
        'seeded_active_entries': len(facts),
        'production_candidate_text_budget_bytes': 12288,
        'recall_result_limit': 5,
    }


def seed(path, facts):
    owner = "usr:" + hashlib.sha256(b"capacity-owner").hexdigest()
    now = int(time.time() * 1000)
    with sqlite3.connect(path) as connection:
        connection.executescript((ROOT / "src/schema.sql").read_text())
        connection.execute("INSERT INTO private_state(owner_id,home_id,agent_id,revision) VALUES(?,?,?,1)",
                           (owner, "capacity-home", "uclaw"))
        for index, text in enumerate(facts):
            connection.execute(
                "INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,superseded_by) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (owner, "capacity-home", "uclaw", f"memory-{index:03}", text, "active",
                 now, now, 0, "seed-thread", "seed-turn", 1, text, None))


def evaluate(args, config):
    facts, active_bytes = fixture()
    report = {"synthetic_only": True, "seeded_locally": True, "extraction_evaluated": False,
              "model": config["model"], "candidate_count": len(facts), **capacity_accounting(facts),
              "binary_sha256":hashlib.sha256(args.binary.read_bytes()).hexdigest(), "recall_deadline_ms": 2100, "model_deadline_ms": 2000, "api_samples": [], "raw_samples": []}
    query = "我周六去安昌古镇的交通与门票预算是多少？"
    with tempfile.TemporaryDirectory(prefix="asm-capacity-") as name:
        directory = Path(name)
        seed(directory / "session.sqlite", facts)
        configuration = directory / "service.toml"
        configuration.write_text(service_config(directory, config))
        with args.output.with_suffix(".log").open("wb") as log:
            process = subprocess.Popen([str(args.binary), "--config", str(configuration)], stdout=log, stderr=log)
            try:
                until = time.monotonic() + 20
                while time.monotonic() < until:
                    if process.poll() is not None:
                        raise RuntimeError("service_start_failed")
                    if (directory / "uclaw.sock").exists():
                        break
                    time.sleep(.1)
                else:
                    raise RuntimeError("service_start_timeout")
                headers = {"x-openid": "capacity-owner", "x-home-id": "capacity-home",
                           "x-subject-kind": "user", "x-speaker-verification": "verified"}
                for _ in range(args.samples):
                    status, result, elapsed = http(directory / "uclaw.sock", "/v1/memory/private/recall",
                        {"thread_id": "new-thread", "query": query}, headers, 10)
                    ids = [entry["id"] for entry in result.get("memories", [])]
                    report["api_samples"].append({"status": status, "elapsed_ms": elapsed,
                        "degraded": result.get("degraded"), "reason": result.get("reason"),
                        "selected_ids": ids, "correct_evidence": ids == ["memory-017"],
                        "model_success": status == 200 and not result.get("degraded", True) and ids == ["memory-017"]})
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
        request = {"model": config["model"], "stream": False, "temperature": 0,
                   "reasoning_effort": "none", "max_tokens": 128, "n_predict": 128,
                   "messages": [{"role": "system", "content": (ROOT / "prompts/select_memory.md").read_text()},
                     {"role": "user", "content": json.dumps({"query": query,
                        "recent_turns": {"messages": [], "truncated": False},
                        "candidates": {f"c{index}": text for index, text in enumerate(facts)}}, ensure_ascii=False, separators=(',',':'))}]}
        for _ in range(args.samples):
            status, response, elapsed = http(config["socket_path"], config["endpoint"], request)
            choice = response.get("choices", [{}])[0]
            try:
                selected = json.loads(choice.get("message", {}).get("content", ""))
            except json.JSONDecodeError:
                selected = None
            report["raw_samples"].append({"status": status, "elapsed_ms": elapsed, "output": selected,
                "correct": status == 200 and choice.get("finish_reason") == "stop" and selected == {"ids": ["c17"]},
                "usage": response.get("usage"), "would_exceed_1900ms_model_budget": elapsed >= 1900})
    for label in ["api", "raw"]:
        samples = report[label + "_samples"]
        report[label + "_latency"] = stats([row["elapsed_ms"] for row in samples])
    report["api_model_success_count"] = sum(row["model_success"] for row in report["api_samples"])
    report["api_correct_evidence_count"] = sum(row["correct_evidence"] for row in report["api_samples"])
    report["api_degraded_count"] = sum(bool(row["degraded"]) for row in report["api_samples"])
    report["raw_correct_count"] = sum(row["correct"] for row in report["raw_samples"])
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-ready", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/ug-agent-sessiond")
    parser.add_argument("--samples", type=int, default=3, choices=range(1, 21))
    parser.add_argument("--output", type=Path, default=ROOT / "reports/capacity-evaluation.json")
    args = parser.parse_args()
    os.umask(0o077)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report = evaluate(args, json.loads(args.model_ready.read_text()))
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps({key: value for key, value in report.items() if not key.endswith("_samples")}), flush=True)


if __name__ == "__main__":
    main()
