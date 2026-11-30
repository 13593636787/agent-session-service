#!/usr/bin/env python3
"""Reproducible end-to-end private tiers/negative recall/repeated note compression.
All source data is synthetic and all database writes are local/disposable.
"""
import argparse
import hashlib
import json
import signal
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path
from evaluate_live import ROOT, Live, http, service_config, stats
from evaluate_capacity import fixture, seed
from note_fidelity import compression_fidelity, refinement_contains


def rows(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def settle_summary(live,thread,owner):
    deadline=time.monotonic()+240
    while time.monotonic()<deadline:
        value,_=live.call("master-agent","/v1/maintenance/status",{"thread_id":thread},owner=owner)
        summaries=[j for j in value["recent"] if j["kind"]=="summary"]
        if summaries and all(j["state"] in ["done","dead"] for j in summaries):
            return value
        time.sleep(.25)
    raise RuntimeError("summary_drain_timeout")


def evaluate(args, config):
    report = {"synthetic_only": True, "cases": [], "recall": [], "compression": [],
              "binary_sha256":hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              "fixture_sha256":{str(p.relative_to(ROOT)):hashlib.sha256(p.read_bytes()).hexdigest() for p in (ROOT/"evaluation").glob("private*.jsonl")}}
    def record(name, passed, detail):
        report["cases"].append({"id": name, "passed": bool(passed), "detail": detail})
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
        print(json.dumps({"id": name, "passed": bool(passed)}), flush=True)
    with tempfile.TemporaryDirectory(prefix="asm-quality-") as name:
        directory = Path(name)
        facts, active_bytes = fixture()
        seed(directory / "session.sqlite", facts)
        conf = directory / "service.toml"
        conf.write_text(service_config(directory, config).replace("workers = 2", "workers = 1"))
        with args.output.with_suffix(".log").open("wb") as log:
            process = subprocess.Popen([str(args.binary), "--config", str(conf)], stdout=log, stderr=log)
            try:
                until = time.monotonic() + 20
                while not (directory / "uclaw.sock").exists():
                    if process.poll() is not None or time.monotonic() > until:
                        raise RuntimeError("service_start_failed")
                    time.sleep(.1)
                live = Live(directory, args.output)
                previous = set()
                for case in rows(ROOT / "evaluation/private_quality.jsonl"):
                    live.write("uclaw", "tiers", case["text"])
                    jobs = live.settle("uclaw", "tiers")
                    if jobs["counts"].get("dead",0):
                        record(case["id"],False,{"jobs":jobs})
                        break
                    state, _ = live.call("uclaw", "/v1/memory/private/state", {"thread_id": "tiers"})
                    current = state["profile"] + state["active"]
                    text = "\n".join(item["text"] for item in current)
                    ids = {item["id"] for item in current}
                    selected = "\n".join(m["text"] for m in state.get(case.get("tier", "active"), []))
                    passed = (not jobs["counts"].get("dead", 0) and len(state["profile"]) <= 5
                              and state["active_bytes"] <= 2048
                              and all(word in selected for word in case.get("contains", []))
                              and not any(word in text for word in case.get("absent_current", []))
                              and (not case.get("no_new") or ids == previous))
                    record(case["id"], passed, {"state": state, "jobs": jobs})
                    previous = ids
                for case in rows(ROOT / "evaluation/private_recall_quality.jsonl"):
                    result, elapsed = live.call("uclaw", "/v1/memory/private/recall",
                        {"thread_id": "unseen", "query": case["query"]}, "capacity-owner", "capacity-home")
                    actual = [item["id"] for item in result["memories"]]
                    hit = len(set(actual) & set(case["expected"]))
                    detail = {"id":case["id"], "expected": case["expected"], "actual": actual, "elapsed_ms": elapsed,
                              "degraded": result.get("degraded"), "correct": set(actual) == set(case["expected"]),
                              "true_positive": hit, "returned": len(actual), "relevant": len(case["expected"])}
                    report["recall"].append(detail)
                    record(case["id"], detail["correct"], detail)
                report["active_bytes"] = active_bytes
                report["recall_latency"] = stats([r["elapsed_ms"] for r in report["recall"]])
                # Cold recall must promote the actual queried fact; a corrected predecessor must stay cold.
                owner = "usr:" + hashlib.sha256(b"capacity-owner").hexdigest()
                with sqlite3.connect(directory / "session.sqlite") as db:
                    db.execute("UPDATE private_memories SET tier='outdated' WHERE owner_id=? AND id='memory-017'", (owner,))
                    db.execute("UPDATE private_state SET revision=revision+1 WHERE owner_id=?", (owner,))
                value, elapsed = live.call("uclaw", "/v1/memory/private/recall",
                    {"thread_id": "unseen", "query": "我安昌古镇的交通预算是多少？"}, "capacity-owner", "capacity-home")
                state, _ = live.call("uclaw", "/v1/memory/private/state", {"thread_id": "unseen"}, "capacity-owner", "capacity-home")
                promoted = next((m for m in state["active"] if m["id"] == "memory-017"), None)
                record("cold_reactivation", promoted is not None and promoted["usage"]["recall_count"] > 0,
                       {"response": value, "promoted": promoted, "elapsed_ms": elapsed})
                # Noisy summary calls must preserve a pre-existing fact without rephrasing it.
                live.write("master-agent", "noise", "我计划周六去苏州北站接小姨，时间是11:17。",owner="notes-owner")
                live.settle("master-agent", "noise",owner="notes-owner")
                before, _ = live.call("master-agent", "/v1/context/public", {"thread_id": "noise"},owner="notes-owner")
                for text in ["你好。", "打开卧室灯。", "我今天很开心。"]:
                    live.write("master-agent", "noise", text,owner="notes-owner")
                    live.settle("master-agent", "noise",owner="notes-owner")
                after, _ = live.call("master-agent", "/v1/context/public", {"thread_id": "noise"},owner="notes-owner")
                record("summary_noise_unchanged", before["summary"]["text"] == after["summary"]["text"] and "苏州北" in after["summary"]["text"], after)
                # Append short turns until the requested number of actual pre-append
                # compressions is observed. Never reset notes between compressions.
                owner = "usr:" + hashlib.sha256(b"compression-owner").hexdigest()
                initial = "；".join(f"档案{n}号在东区，计划周五整理，负责人林青，尚未完成" for n in range(45))
                assert len(initial.encode()) < 4096
                with sqlite3.connect(directory / "session.sqlite") as db:
                    db.execute("INSERT INTO summaries(owner_id,home_id,thread_id,text,through_seq,revision,updated_at_ms) VALUES(?,?,?,?,0,1,?)", (owner, "synthetic-home", "compression", initial, int(time.time()*1000)))
                previous = initial
                count = 0
                for n in range(args.compressions * 100):
                    text = f"项目青石{n}号的会议在南区展厅，负责人陈安，时间16:30，预算500元，尚未完成。"
                    live.write("master-agent", "compression", text,owner="compression-owner")
                    jobs = settle_summary(live, "compression", "compression-owner")
                    value, _ = live.call("master-agent", "/v1/context/public", {"thread_id": "compression"},owner="compression-owner")
                    summary = value["summary"]["text"]
                    doc = value["summary"]["document"]
                    expected_count = count + int(len(previous.encode()) > 4096)
                    required = [f"青石{n}号", "16:30", "500", "尚未完成", "南区", "陈安"]
                    detail = {"round": n, "previous_bytes":len(previous.encode()), "output_bytes":len(summary.encode()), "compression_count":doc["compression_count"], "summary":summary, "jobs":jobs, "required":required}
                    good = (len(summary.encode()) <= 4297 and doc["compression_count"] == expected_count
                            and all(len(item["text"].encode()) <= 200 for item in doc["refined"])
                            and refinement_contains(value["summary"], required)
                            and all(j["state"] == "done" for j in jobs["recent"] if j["kind"] == "summary"))
                    if expected_count > count:
                        compressed = '\n'.join(item['text'] for item in doc['summaries'])
                        fidelity = compression_fidelity(previous, compressed,
                            [['档案','东区','周五','林青','未完成'], ['青石','南区','陈安','16:30','500','未完成']],
                            ['每日','每天','每场','已经完成','已完成'])
                        detail['historical_fidelity'] = fidelity
                        good = good and fidelity['passed']
                        report["compression"].append(detail)
                    record("note_append_"+str(n),good,detail)
                    previous, count = summary, doc["compression_count"]
                    if not good or count >= args.compressions:
                        break
                record("requested_compression_count",count >= args.compressions,{"actual":count,"required":args.compressions})
            finally:
                process.send_signal(signal.SIGTERM)
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
    recalls=report["recall"]
    tp=sum(r["true_positive"] for r in recalls)
    returned=sum(r["returned"] for r in recalls)
    relevant=sum(r["relevant"] for r in recalls)
    negatives=[r for r in recalls if r["relevant"]==0]
    report["recall_metrics"]={"precision":tp/returned if returned else 1.0,"recall":tp/relevant if relevant else 1.0,
        "negative_false_positive_rate":sum(r["returned"]>0 for r in negatives)/len(negatives) if negatives else None,
        "degraded_count":sum(r["degraded"] for r in recalls),"model_correct_count":sum(r["correct"] and not r["degraded"] for r in recalls),
        "positive_latency":stats([r["elapsed_ms"] for r in recalls if r["relevant"]>0])}
    report["passed"] = sum(row["passed"] for row in report["cases"])
    report["total"] = len(report["cases"])
    return report


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-ready", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=ROOT/"target/debug/ug-agent-sessiond")
    parser.add_argument("--output", type=Path, default=ROOT/"reports/quality-evaluation.json")
    parser.add_argument("--compressions", type=int, default=3)
    args = parser.parse_args()
    if not 2 <= args.compressions <= 10:
        parser.error("compressions must be 2..10")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report = evaluate(args, json.loads(args.model_ready.read_text()))
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2)+"\n")
    print(json.dumps({"passed": report["passed"], "total": report["total"]}))
    return 0 if report["passed"] == report["total"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
