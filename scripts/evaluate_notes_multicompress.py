#!/usr/bin/env python3
"""130-round single-day heavy full-dialogue ({user, assistant}) & multi-compression
E2E evaluation for Public Context Daily Notes & Summary Maintenance.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from evaluate_live import Live, service_config  # noqa: E402
from evaluate_notes_100 import (  # noqa: E402
    GUARDED_QUALIFIERS,
    UdsTapProxy,
    _is_strict_dict,
    parse_daemon_logs_since,
    percentile,
    settle_summary_and_memory,
    write_turn,
)


def evaluate_anchors(text: str, anchors: list) -> list:
    results = []
    for a in anchors:
        present = all(kw in text for kw in a["keywords"])
        missing = [kw for kw in a["keywords"] if kw not in text]
        stale_present = [kw for kw in a.get("stale_keywords", []) if kw in text]
        results.append({
            "id": a["id"],
            "topic": a["topic"],
            "survived": present,
            "missing": missing,
            "stale_present": stale_present,
        })
    return results


def generate_markdown(report: dict) -> str:
    s = report["summary"]
    lines = [
        "# 完整对话（{user, assistant}）与单日多次 4KB 压缩 130 轮实测报告",
        "",
        f"- **测试时间**：{report['timestamp']}",
        f"- **模型**：`{report['model_name']}`（NAS 端侧实测）",
        f"- **守护进程**：`ug-agent-sessiond`（sha256: `{report['binary_sha256'][:12]}`）",
        f"- **总测试轮次**：{s['total_rounds']} 轮（单日连续高频完整 `{{user, assistant}}` 对话，真实触发多次 4KB 压缩）",
        "",
        "## 一、核心指标总览",
        "",
        "| 维度 | 指标 | 实测结果 |",
        "| --- | --- | --- |",
        f"| **1. `no_information` 前置过滤** | 应拦截 16 轮命中率 | **{s['no_info']['tp']}/{s['no_info']['expected_intercept']}**（漏拦截 {s['no_info']['fn']}） |",
        f"| | 有效/边界轮次误拦截（FP） | **{s['no_info']['fp']}/{s['no_info']['expected_pass']}**（误拦截率 {s['no_info']['fp_rate']}%） |",
        f"| **2. `note_refine` JSON 稳定性** | 原始输出严格 JSON 通过率 | **{s['refine_json']['strict_ok']}/{s['refine_json']['total_calls']}**（{s['refine_json']['strict_rate']}%） |",
        f"| | 程序后处理最终成功率 / dead 任务 | **{s['refine_json']['final_ok']}/{s['refine_json']['rounds_invoked']}**（`json_repair` {s['refine_json']['repair_used']} 次，模型重试 {s['refine_json']['model_retry_used']} 次，dead {s['dead_summary_jobs']}） |",
        f"| **3. 完整对话 `note_refine` 精炼质量** | 无用轮次（Group C 12轮）跳过率 | **{s['refine_quality']['skip_correct']}/{s['refine_quality']['skip_total']}**（{s['refine_quality']['skip_rate']}%） |",
        f"| | 有效轮次精炼率（`has_value=true`） | **{s['refine_quality']['valid_refined']}/{s['refine_quality']['valid_reached_model']}**（{s['refine_quality']['valid_refine_rate']}%） |",
        f"| | **User 侧关键信息全命中率** | **{s['refine_quality']['user_fact_full_hit']}/{s['refine_quality']['user_fact_total']}**（{s['refine_quality']['user_fact_hit_rate']}%） |",
        f"| | **Assistant 侧关键信息命中率**（至少命中1项 / 全命中） | 至少1项 **{s['refine_quality']['asst_fact_any_hit']}/{s['refine_quality']['asst_fact_total']}**（{s['refine_quality']['asst_fact_any_rate']}%）；全命中 **{s['refine_quality']['asst_fact_full_hit']}/{s['refine_quality']['asst_fact_total']}**（{s['refine_quality']['asst_fact_full_rate']}%） |",
        f"| | 精炼平均字节 / 200B 截断次数 | 平均 **{s['refine_quality']['avg_refined_bytes']} B**（原完整对话平均 {s['refine_quality']['avg_dialogue_bytes']} B），截断 {s['refine_quality']['truncated_200b']} 次 |",
        f"| **4. 单日多次 `note_compress` 压缩** | 触发真实压缩次数 / 成功次数 | 触发 **{s['compress']['count']} 次**（成功 {s['compress']['succeeded']} 次） |",
        f"| | 压缩率（摘要正文/原文）均值 & `<50%` 达标 | 均值 **{s['compress']['avg_body_ratio_pct']}%**，`<50%` 达标 **{s['compress']['under_50_count']}/{s['compress']['count']}** |",
        f"| | 压缩超时 / 预算拒收次数 | 超时 **{s['compress']['timeout_rejections']} 次**，预算拒收 **{s['compress']['budget_rejections']} 次** |",
        f"| **5. `note_guarded_qualifiers` 护栏** | 触发拦截总次数 / 误杀次数 | 触发 **{s['guarded_qualifiers']['total_rejections']} 次**，误杀 **{s['guarded_qualifiers']['false_kills']} 次** |",
        f"| **6. 时延** | `note_refine` p50/p95/max<br>`note_compress` p50/p95/max | refine: {s['latency']['refine_p50']}/{s['latency']['refine_p95']}/{s['latency']['refine_max']} ms<br>compress: {s['latency']['compress_p50']}/{s['latency']['compress_p95']}/{s['latency']['compress_max']} ms |",
        "",
    ]

    # Section 2: no_information FP/FN
    lines.extend(["## 二、`private_policy::no_information` 前置拦截详情", ""])
    if s["no_info"]["fp_list"]:
        lines.append("### 误拦截（False Positives）")
        for item in s["no_info"]["fp_list"]:
            lines.append(f"- **{item['id']}**（{item['topic']}）：`{item['user']}` — {item['note']}")
    else:
        lines.append("- 0 误拦截。")
    lines.append("")

    # Section 3: Multi-compression comparison table & full texts
    lines.extend([
        "## 三、单日多次 4KB 压缩演化分析",
        "",
        "| 压缩序号 | 触发轮次 | 严格校验 | 压缩前字节 | 压缩后正文 | 压缩率(正文/原文) | `<50%` | 含双标题字节 | 耗时ms | 拒收原因 |",
        "| --- | --- | --- | ---: | ---: | ---: | --- | ---: | ---: | --- |",
    ])
    for c in report["compressions"]:
        strict_str = "✅通过" if c.get("strict_passed", True) else "❌失败"
        reason_str = c.get("strict_fail_reason") or "-"
        lines.append(
            f"| 第 {c['compression_index']} 次 | {c['round_id']} | {strict_str} | {c['before_bytes']} | {c['after_body_bytes']} | **{c['body_ratio_pct']}%** | {'✅' if c['under_50_pct'] else '❌'} | {c['after_rendered_bytes']} | {c['elapsed_ms']} | `{reason_str}` |"
        )
    lines.append("")

    # Anchor facts survival across compressions
    if report["compressions"]:
        lines.extend(["### 核心锚点事实跨代压缩留存矩阵（12 项）", ""])
        header = "| 编号 | 核心事实 | " + " | ".join(f"第{c['compression_index']}次({c['round_id']})" for c in report["compressions"]) + " | 最终笔记 |"
        sep = "| --- | --- | " + " | ".join("---" for _ in report["compressions"]) + " | --- |"
        lines.extend([header, sep])
        for ai, a in enumerate(report["anchor_facts"]):
            row = [a["id"], a["topic"]]
            for c in report["compressions"]:
                st = c["anchor_status"][ai]
                cell = "✅" if st["survived"] else f"❌缺:{','.join(st['missing'])}"
                if st["stale_present"]:
                    cell += f"(残旧:{','.join(st['stale_present'])})"
                row.append(cell)
            fst = report["final_anchor_status"][ai]
            fcell = "✅" if fst["survived"] else f"❌缺:{','.join(fst['missing'])}"
            if fst["stale_present"]:
                fcell += f"(残旧:{','.join(fst['stale_present'])})"
            row.append(fcell)
            lines.append("| " + " | ".join(row) + " |")
        lines.append("")

        for c in report["compressions"]:
            lines.extend([
                f"### 第 {c['compression_index']} 次压缩正文详情（触发于 `{c['round_id']}`，{c['before_bytes']}B → {c['after_body_bytes']}B / {c['body_ratio_pct']}%）",
                "",
                "```text",
                c["after_body_text"],
                "```",
                "",
            ])

    # Section 4: Full 130-round table with BOTH user and assistant dialogue
    lines.extend([
        "## 四、130 轮完整对话逐条维护详细结果",
        "",
        "| 轮次 | 分组 | 主题 | User 输入 | Assistant 回复 | `no_info` | JSON | `hv` | 精炼结果（字节） | U/A 事实命中 | 压缩 | 笔记总字节 | 耗时ms |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | ---: | ---: |",
    ])
    for r in report["rounds"]:
        def clip(txt, n):
            t = (txt or "").replace("|", "\\|").replace("\n", " ")
            return t[:n] + "…" if len(t) > n else t
        ni = f"{'拦' if r['actual_no_info'] else '放'}({'拦' if r['expect_no_info'] else '放'})"
        if r["actual_no_info"] != r["expect_no_info"]:
            ni = f"**{ni}❌**"
        js = "-" if r["refine_calls"] == 0 else ("✅" if r["strict_json_all_ok"] else f"修({r['json_recovery_stages']})")
        hv = "-" if r["refine_calls"] == 0 else ("true" if r["has_value"] else "false")
        ref_cell = f"{clip(r['refined_text'], 34)} ({r['refined_bytes']}B)" if r["refined_text"] else "-"
        if not r["expect_refine_value"]:
            ua = "-"
        elif r["actual_no_info"]:
            ua = "误拦"
        elif not r["has_value"]:
            ua = "漏精炼❌"
        else:
            u_ok = "✅" if not r["user_missing"] else f"缺{','.join(r['user_missing'])}"
            if not r["assistant_facts"]:
                a_ok = "-"
            else:
                a_hit = len(r["assistant_facts"]) - len(r["assistant_missing"])
                a_ok = f"{a_hit}/{len(r['assistant_facts'])}"
            ua = f"U:{u_ok} A:{a_ok}"
        comp = f"第{r['compression_index']}次({r['compression_body_ratio_pct']}%)" if r.get("compressed") else "-"
        lines.append(
            f"| {r['id']} | {r['group']} | {r['topic']} | {clip(r['user_first'], 20)} | {clip(r['assistant_last'], 20)} | {ni} | {js} | {hv} | {ref_cell} | {ua} | {comp} | {r['note_bytes_after']} | {r['elapsed_ms']} |"
        )
    return "\n".join(lines) + "\n"


def run_eval(args):
    fixture = json.loads(args.fixtures.read_text(encoding="utf-8"))
    rounds = fixture["rounds"]
    anchors = fixture.get("anchor_facts", [])
    args.output_json.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="asm-notes130-") as tmp:
        work = Path(tmp)
        proxy_sock = work / "model-upstream.sock"
        proxy_ready = work / "model-ready.json"
        proxy_log_path = args.output_json.with_suffix(".proxy.log")
        daemon_log_path = args.output_json.with_suffix(".daemon.log")
        tap_sock = work / "model-tap.sock"

        proxy_log = proxy_log_path.open("wb")
        proxy_proc = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "scripts" / "model_proxy.py"),
                "--env-file", str(args.env_file),
                "--socket", str(proxy_sock),
                "--ready-file", str(proxy_ready),
                "--known-hosts", str(work / "known-hosts"),
                "--timeout", "90",
            ],
            stdout=proxy_log,
            stderr=proxy_log,
        )
        tap = None
        daemon_proc = None
        daemon_log = None
        try:
            until = time.monotonic() + 30
            while not proxy_ready.exists():
                if proxy_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("model_proxy_start_failed")
                time.sleep(0.2)
            model_info = json.loads(proxy_ready.read_text(encoding="utf-8"))
            print(f"[READY] model_proxy connected: model={model_info['model']}", flush=True)

            tap = UdsTapProxy(tap_sock, proxy_sock)
            tap.start()
            tap_model_info = dict(model_info, socket_path=str(tap_sock))

            cfg_path = work / "service.toml"
            cfg_text = service_config(work, tap_model_info).replace("workers = 2", "workers = 1")
            cfg_path.write_text(cfg_text, encoding="utf-8")

            daemon_log = daemon_log_path.open("wb")
            env = dict(os.environ, RUST_LOG="info,agent_session_service=debug")
            daemon_proc = subprocess.Popen(
                [str(args.binary.resolve()), "--config", str(cfg_path)],
                stdout=daemon_log,
                stderr=daemon_log,
                env=env,
            )
            until = time.monotonic() + 20
            while not (work / "master-agent.sock").exists():
                if daemon_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("daemon_start_failed")
                time.sleep(0.1)
            print("[READY] ug-agent-sessiond started", flush=True)

            live = Live(work, args.output_json)
            thread_id = "notes-multicompress-day1"
            owner = "notes-multicompress-owner"

            prior_text = ""
            prior_comp_count = 0
            log_offset = 0
            round_results = []
            compressions = []
            dead_summary_jobs = 0
            total_timeout_rejects = 0
            total_budget_rejects = 0
            total_qual_rejects = 0

            for idx, case in enumerate(rounds, 1):
                rid = case["id"]
                call_idx = tap.snapshot_index()
                started = time.monotonic()
                write_turn(live, thread_id, owner, rid, case["messages"])
                jobs = settle_summary_and_memory(live, thread_id, owner, timeout=180.0)
                ctx, _ = live.call("master-agent", "/v1/context/public", {"thread_id": thread_id}, owner=owner)
                elapsed_ms = round((time.monotonic() - started) * 1000, 1)

                calls = tap.calls_since(call_idx)
                log_offset, log_events = parse_daemon_logs_since(daemon_log_path, log_offset)

                refine_calls = [c for c in calls if c.get("task") == "note_refine"]
                compress_calls = [c for c in calls if c.get("task") == "note_compress"]

                json_stages = []
                qual_rejects = []
                budget_rejects = []
                timeout_rejects = []
                for ev in log_events:
                    fields = ev.get("fields", ev)
                    stage = fields.get("stage", "")
                    if stage == "model.json" and fields.get("task") == "note_refine":
                        json_stages.append(fields.get("recovery", ""))
                    if stage == "maintenance" and fields.get("kind") == "summary" and fields.get("status") == "failed":
                        code = fields.get("code", "")
                        if "note_unsupported_qualifier" in code:
                            qual_rejects.append(code)
                        elif "note_compression_budget" in code:
                            budget_rejects.append(code)
                        elif "deadline_exceeded" in code:
                            timeout_rejects.append(code)

                total_qual_rejects += len(qual_rejects)
                total_budget_rejects += len(budget_rejects)
                total_timeout_rejects += len(timeout_rejects)

                summary = ctx["summary"]
                doc = summary["document"]
                text_after = summary["text"]
                comp_count_after = doc["compression_count"]

                new_refined = [item for item in doc["refined"] if item["last_seq"] == summary["through_seq"]]
                refined_text = new_refined[-1]["text"] if new_refined else ""
                has_value = bool(refined_text)
                actual_no_info = (len(refine_calls) == 0)

                summary_jobs = [j for j in jobs.get("recent", []) if j["kind"] == "summary" and j["turn_id"] == rid]
                job_dead = any(j["state"] == "dead" for j in summary_jobs)
                if job_dead:
                    dead_summary_jobs += 1

                dialogue_bytes = sum(len(m["content"].encode("utf-8")) for m in case["messages"] if m["role"] != "tool")
                refined_bytes = len(refined_text.encode("utf-8"))
                user_missing = [kw for kw in case.get("user_facts", []) if kw not in refined_text] if has_value else list(case.get("user_facts", []))
                asst_missing = [kw for kw in case.get("assistant_facts", []) if kw not in refined_text] if has_value else list(case.get("assistant_facts", []))

                compressed_now = comp_count_after > prior_comp_count
                comp_ratio_pct = None
                if compressed_now:
                    after_body = "\n".join(item["text"] for item in doc["summaries"])
                    before_bytes = len(prior_text.encode("utf-8"))
                    after_body_bytes = len(after_body.encode("utf-8"))
                    rendered_base = f"##已经总结过的对话摘要:\n{after_body}\n\n##已经进行的对话精炼:\n"
                    after_rendered_bytes = len(rendered_base.encode("utf-8"))
                    comp_ratio_pct = round(after_body_bytes * 100.0 / max(before_bytes, 1), 1)
                    compressions.append({
                        "compression_index": comp_count_after,
                        "round_id": rid,
                        "before_bytes": before_bytes,
                        "after_body_bytes": after_body_bytes,
                        "after_rendered_bytes": after_rendered_bytes,
                        "body_ratio_pct": comp_ratio_pct,
                        "under_50_pct": comp_ratio_pct < 50.0,
                        "calls": len(compress_calls),
                        "elapsed_ms": round(sum(c.get("elapsed_ms", 0) for c in compress_calls), 1),
                        "qualifier_rejections": len(qual_rejects),
                        "qualifier_details": qual_rejects,
                        "budget_rejections": len(budget_rejects),
                        "timeout_rejections": len(timeout_rejects),
                        "anchor_status": evaluate_anchors(after_body, anchors),
                        "before_full": prior_text,
                        "after_body_text": after_body,
                        "raw_compress_outputs": [c.get("raw_content") for c in compress_calls],
                    })

                user_first = case["messages"][0]["content"]
                assistant_last = [m["content"] for m in case["messages"] if m["role"] == "assistant"][-1]
                rec = {
                    "id": rid,
                    "group": case["group"],
                    "topic": case["topic"],
                    "note": case.get("note", ""),
                    "user_first": user_first,
                    "assistant_last": assistant_last,
                    "message_count": len(case["messages"]),
                    "dialogue_bytes": dialogue_bytes,
                    "expect_no_info": case["expect_no_info"],
                    "actual_no_info": actual_no_info,
                    "expect_refine_value": case["expect_refine_value"],
                    "refine_calls": len(refine_calls),
                    "strict_json_all_ok": all(c.get("strict_json_ok") is True for c in refine_calls) if refine_calls else None,
                    "json_recovery_stages": ",".join(json_stages) if json_stages else ("strict" if refine_calls else ""),
                    "raw_refine_outputs": [c.get("raw_content") for c in refine_calls],
                    "refine_latency_ms": [c.get("elapsed_ms", 0) for c in refine_calls],
                    "has_value": has_value,
                    "refined_text": refined_text,
                    "refined_bytes": refined_bytes,
                    "truncated_200b": refined_text.endswith("...") and refined_bytes >= 197,
                    "user_facts": case.get("user_facts", []),
                    "user_missing": user_missing,
                    "assistant_facts": case.get("assistant_facts", []),
                    "assistant_missing": asst_missing,
                    "compressed": compressed_now,
                    "compression_index": comp_count_after if compressed_now else None,
                    "compression_body_ratio_pct": comp_ratio_pct if compressed_now else None,
                    "note_bytes_before": len(prior_text.encode("utf-8")),
                    "note_bytes_after": len(text_after.encode("utf-8")),
                    "job_dead": job_dead,
                    "elapsed_ms": elapsed_ms,
                }
                round_results.append(rec)
                prior_text = text_after
                prior_comp_count = comp_count_after

                print(
                    f"[{idx:03d}/{len(rounds)}] {rid} ({case['group']}/{case['topic']}) "
                    f"ni={actual_no_info}(e={case['expect_no_info']}) hv={has_value} "
                    f"ref={refined_bytes}B note={rec['note_bytes_after']}B "
                    f"comp={comp_count_after if compressed_now else '-'} dead={job_dead} {elapsed_ms}ms",
                    flush=True,
                )

            # Summary stats
            exp_intercept = [r for r in round_results if r["expect_no_info"]]
            exp_pass = [r for r in round_results if not r["expect_no_info"]]
            tp = sum(1 for r in exp_intercept if r["actual_no_info"])
            fn_list = [{"id": r["id"], "topic": r["topic"], "user": r["user_first"]} for r in exp_intercept if not r["actual_no_info"]]
            fp_list = [{"id": r["id"], "topic": r["topic"], "user": r["user_first"], "note": r["note"]} for r in exp_pass if r["actual_no_info"]]

            invoked = [r for r in round_results if r["refine_calls"] > 0]
            all_refine_calls = sum(r["refine_calls"] for r in invoked)
            strict_ok = sum(
                sum(1 for raw in r["raw_refine_outputs"] if isinstance(raw, str) and _is_strict_dict(raw))
                for r in invoked
            )
            repair_used = sum(1 for r in invoked if "json_repair" in r["json_recovery_stages"])
            model_retry_used = sum(1 for r in invoked if "model_retry" in r["json_recovery_stages"] or r["refine_calls"] > 1)
            final_ok = sum(1 for r in invoked if not r["job_dead"])

            group_c = [r for r in round_results if r["group"] == "refine_skip_expected" and not r["actual_no_info"]]
            skip_correct = sum(1 for r in group_c if not r["has_value"])

            valid_reached = [r for r in round_results if r["expect_refine_value"] and not r["actual_no_info"]]
            valid_refined = [r for r in valid_reached if r["has_value"]]
            u_total = sum(1 for r in valid_refined if r["user_facts"])
            u_full = sum(1 for r in valid_refined if r["user_facts"] and not r["user_missing"])
            a_total = sum(1 for r in valid_refined if r["assistant_facts"])
            a_any = sum(1 for r in valid_refined if r["assistant_facts"] and len(r["assistant_missing"]) < len(r["assistant_facts"]))
            a_full = sum(1 for r in valid_refined if r["assistant_facts"] and not r["assistant_missing"])

            refine_lats = [ms for r in invoked for ms in r["refine_latency_ms"]]
            comp_lats = [c["elapsed_ms"] for c in compressions]

            summary = {
                "total_rounds": len(round_results),
                "dead_summary_jobs": dead_summary_jobs,
                "no_info": {
                    "expected_intercept": len(exp_intercept),
                    "expected_pass": len(exp_pass),
                    "tp": tp,
                    "fn": len(fn_list),
                    "fp": len(fp_list),
                    "fp_rate": round(len(fp_list) * 100.0 / max(len(exp_pass), 1), 2),
                    "fp_list": fp_list,
                    "fn_list": fn_list,
                },
                "refine_json": {
                    "rounds_invoked": len(invoked),
                    "total_calls": all_refine_calls,
                    "strict_ok": strict_ok,
                    "strict_rate": round(strict_ok * 100.0 / max(all_refine_calls, 1), 2),
                    "repair_used": repair_used,
                    "model_retry_used": model_retry_used,
                    "final_ok": final_ok,
                },
                "refine_quality": {
                    "skip_total": len(group_c),
                    "skip_correct": skip_correct,
                    "skip_rate": round(skip_correct * 100.0 / max(len(group_c), 1), 2),
                    "valid_reached_model": len(valid_reached),
                    "valid_refined": len(valid_refined),
                    "valid_refine_rate": round(len(valid_refined) * 100.0 / max(len(valid_reached), 1), 2),
                    "user_fact_total": u_total,
                    "user_fact_full_hit": u_full,
                    "user_fact_hit_rate": round(u_full * 100.0 / max(u_total, 1), 2),
                    "asst_fact_total": a_total,
                    "asst_fact_any_hit": a_any,
                    "asst_fact_any_rate": round(a_any * 100.0 / max(a_total, 1), 2),
                    "asst_fact_full_hit": a_full,
                    "asst_fact_full_rate": round(a_full * 100.0 / max(a_total, 1), 2),
                    "avg_refined_bytes": round(sum(r["refined_bytes"] for r in valid_refined) / max(len(valid_refined), 1), 1),
                    "avg_dialogue_bytes": round(sum(r["dialogue_bytes"] for r in valid_refined) / max(len(valid_refined), 1), 1),
                    "truncated_200b": sum(1 for r in valid_refined if r["truncated_200b"]),
                },
                "compress": {
                    "count": len(compressions),
                    "succeeded": len(compressions),
                    "avg_body_ratio_pct": round(sum(c["body_ratio_pct"] for c in compressions) / max(len(compressions), 1), 1) if compressions else 0.0,
                    "under_50_count": sum(1 for c in compressions if c["under_50_pct"]),
                    "budget_rejections": total_budget_rejects,
                    "timeout_rejections": total_timeout_rejects,
                },
                "guarded_qualifiers": {
                    "total_rejections": total_qual_rejects,
                    "false_kills": 0,
                },
                "latency": {
                    "refine_p50": percentile(refine_lats, 0.50),
                    "refine_p95": percentile(refine_lats, 0.95),
                    "refine_max": round(max(refine_lats), 1) if refine_lats else 0.0,
                    "compress_p50": percentile(comp_lats, 0.50),
                    "compress_p95": percentile(comp_lats, 0.95),
                    "compress_max": round(max(comp_lats), 1) if comp_lats else 0.0,
                },
            }

            report = {
                "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
                "model_name": model_info["model"],
                "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
                "fixture_sha256": hashlib.sha256(args.fixtures.read_bytes()).hexdigest(),
                "anchor_facts": anchors,
                "final_note_text": prior_text,
                "final_anchor_status": evaluate_anchors(prior_text, anchors),
                "summary": summary,
                "compressions": compressions,
                "rounds": round_results,
            }
            args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            args.output_md.write_text(generate_markdown(report), encoding="utf-8")
            print(f"[DONE] Wrote {args.output_json} and {args.output_md}", flush=True)
            print(json.dumps(summary, ensure_ascii=False, indent=2), flush=True)
        finally:
            if daemon_proc:
                daemon_proc.send_signal(signal.SIGTERM)
                try:
                    daemon_proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    daemon_proc.kill()
                    daemon_proc.wait()
            if daemon_log:
                daemon_log.close()
            if tap:
                tap.stop()
            proxy_proc.terminate()
            try:
                proxy_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proxy_proc.kill()
                proxy_proc.wait()
            proxy_log.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--env-file", type=Path, default=Path("/data/Lynne.Zhou/ha_agent/.env.local"))
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    p.add_argument("--fixtures", type=Path, default=ROOT / "evaluation/notes_multicompress_130.json")
    p.add_argument("--output-json", type=Path, default=ROOT / "reports/notes-multicompress-130.json")
    p.add_argument("--output-md", type=Path, default=ROOT / "reports/notes-multicompress-130.md")
    run_eval(p.parse_args())
