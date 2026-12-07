#!/usr/bin/env python3
"""Wave-based 100+ Turn (default 120 turns + 100 verification probes) A36/A37 Full-Chain E2E Evaluator.

Replays N turns (default 120) from `fixtures/a36_a37_e2e_mock_chain_300.json` in realistic waves
(default 4 waves x 30 turns) across 4 independent UDS sockets (`master-agent.sock`, `ha_agent.sock`,
`uclaw.sock`, `admin.sock`), capturing:
  - Per-wave progression: note bytes, real 4KB `note_compress` generations, private memory counts,
    Dream job lifecycle, dead-job accumulation, SQLite DB / WAL growth, daemon RSS & FD counts
  - Full 100-probe verification battery after 120-turn maintenance completes:
      * 40 private/search queries (30-day temporal coverage, colloquial dates, entity+attr, isolation)
      * 30 private/memory/recall queries at BOTH default 3000ms AND diagnostic 15000ms (real select_memory!)
      * 20 public/memory/recall queries across all 6 shared categories & both tenants
      * 10 auth / isolation / public_context / private_recent contract checks
  - Full per-task LLM telemetry via transparent UDS tap proxy
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime as dt
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any
from zoneinfo import ZoneInfo

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))

from evaluate_a36_a37_e2e_chain import (  # noqa: E402
    UdsTapProxy,
    backdate_turns_for_temporal_search,
    build_service_config,
    get_proc_stats,
    make_headers,
    pctl,
    query_jobs_summary,
    send_subtask,
    uds_http,
    wait_for_drain,
)

TZ = ZoneInfo("Asia/Shanghai")


def eval_public_probe(check: str, body: dict[str, Any]) -> bool:
    mem = body.get("memories", {})
    if check == "alias_babyroom":
        return any(x.get("alias") == "宝宝房" and x.get("map") == "次卧" for x in mem.get("device_aliases", []))
    if check == "alias_cinema":
        return any(x.get("alias") == "影音间" for x in mem.get("device_aliases", []))
    if check == "clarify_light":
        return len(mem.get("clarification_defaults", [])) >= 1
    if check == "media_and_vol28":
        vols = mem.get("volume_preference", [])
        return (
            body.get("media_matched") is True
            and len(vols) == 1
            and str(vols[0].get("defaultVolumeCap")) == "28"
        )
    if check == "no_media_no_alias":
        return (
            body.get("media_matched") is False
            and mem.get("volume_preference", []) == []
            and mem.get("device_aliases", []) == []
        )
    if check == "has_reply_pref":
        return len(mem.get("reply_preferences", [])) >= 1
    if check == "no_bob_alias":
        return not any("暗室" in str(x) for x in mem.get("device_aliases", []))
    if check == "bob_has_darkroom":
        return any("暗室" in str(x) for x in mem.get("device_aliases", []))
    if check == "bob_no_alice_alias":
        return not any("宝宝房" in str(x) for x in mem.get("device_aliases", []))
    if check == "bob_no_alice_media":
        mp = mem.get("media_preferences", {})
        return "周杰伦" not in str(mp) and "爵士" not in str(mp)
    if check == "both_alias_and_media":
        return (
            body.get("media_matched") is True
            and any(x.get("alias") == "宝宝房" for x in mem.get("device_aliases", []))
        )
    return False


def render_md_120(report: dict[str, Any]) -> str:
    s = report["summary"]
    lines = [
        f"# A36/A37 多 Agent 融合链路 {s['turns_tested']} 轮完整端到端实测报告",
        "",
        f"- **测试时间**：{report['timestamp']}",
        f"- **模型与部署**：`{report['model']}`（真实 `ug-agent-sessiond` release + 4 路独立 UDS Socket，`workers={report['workers']}`，`recall.timeout_ms={report['recall_timeout_ms']}ms`）",
        f"- **测试规模**：**{s['turns_tested']} 轮完整多 Agent 对话**（分 {len(report['waves'])} 波次，每波 {report['wave_size']} 轮） + **100 题全模块验证探针**（40 私有上下文检索 + 30 私有记忆召回[3s/15s 双测] + 20 公共记忆召回 + 10 鉴权/上下文合同检查）",
        f"- **路由分布**：`{json.dumps(s['chain']['routing_counts'], ensure_ascii=False)}`",
        "",
        "## 一、全链路核心指标总览",
        "",
        "| 模块 / 维度 | 指标 | 实测结果 |",
        "| --- | --- | --- |",
        f"| **1. 百轮多 Socket 写入** | 成功轮次 / 并发重叠并行 / 单消息写时延 p50/p95/max | **{s['chain']['all_writes_ok']}/{s['turns_tested']}**（并行重叠 **{s['chain']['parallel_overlap']}/{s['chain']['parallel_turns']}**），写时延 **{s['chain']['write_p50']} / {s['chain']['write_p95']} / {s['chain']['write_max']} ms** |",
        f"| **2. 系统稳定性与资源** | 后台总耗时 / RSS / FD / DB & WAL | 总排空 **{s['drain']['total_drain_s']}s**，RSS **{s['resources']['rss_mb']} MB**，FD **{s['resources']['fd_count']}**，DB **{s['resources']['db_kb']} KB** / WAL **{s['resources']['wal_kb']} KB** |",
        f"| | 后台任务分布（done / skipped(canceled) / dead） | `summary` done **{s['jobs']['summary_done']}** / skip **{s['jobs'].get('summary_canceled', 0)}**，`memory` done **{s['jobs']['memory_done']}** / skip **{s['jobs'].get('memory_canceled', 0)}** / dead **{s['jobs']['memory_dead']}**，`dream` done **{s['jobs']['dream_done']}** / skip **{s['jobs'].get('dream_canceled', 0)}** / dead **{s['jobs']['dream_dead']}** |",
        f"| **3. 公共上下文 & 日常笔记** | 笔记终态体积 / 压缩触发次数 / 3 Socket 一致性 | 终态 **{s['public_context']['summary_bytes']} B**，真实 `note_compress` **{s['public_context']['compression_count']}** 次，3 Socket 一致={'✅' if s['public_context']['three_sockets_identical'] else '❌'}，凭据零泄漏={'✅' if s['public_context']['credential_clean'] else '❌'} |",
        f"| | 跨百轮关键事实保留率 | **{s['public_context']['fact_hit']}/{s['public_context']['fact_total']}**（压缩后保留关键信息校验） |",
        f"| **4. 公共共享记忆 (`shared`)** | 提取类别数 / 20 题条件召回通过率 / 音量更新 | **{s['public_memory']['non_empty_categories']}/6** 类，条件召回 **{s['public_memory']['recall_passed']}/{s['public_memory']['recall_total']} ({s['public_memory']['recall_rate']}%)**，音量 `35→28`={'✅' if s['public_memory']['volume_28'] else '❌'} |",
        f"| **5. 私有记忆 (`extract + dream`)** | 终态条数 (`uclaw`/`ha`/`master`/`bob`) & 凭据拦截 | `uclaw` **{s['private_memory']['uclaw_count']}** / `ha_agent` **{s['private_memory']['ha_count']}** / `master` **{s['private_memory']['master_count']}** / `bob` **{s['private_memory']['bob_count']}**；凭据零泄漏={'✅' if s['private_memory']['credential_clean'] else '❌'} |",
        f"| | **30 题召回（默认 3000ms 预算）** | **{s['private_memory_recall_3s']['passed']}/{s['private_memory_recall_3s']['total']} ({s['private_memory_recall_3s']['rate']}%)**，模型完成 **{s['private_memory_recall_3s']['model_ok_rate']}%**，p50/p95/max = **{s['private_memory_recall_3s']['p50']} / {s['private_memory_recall_3s']['p95']} / {s['private_memory_recall_3s']['max']} ms** |",
        f"| | **30 题召回（诊断 15000ms 真模型精选）** | **{s['private_memory_recall_15s']['passed']}/{s['private_memory_recall_15s']['total']} ({s['private_memory_recall_15s']['rate']}%)**，模型完成 **{s['private_memory_recall_15s']['model_ok_rate']}%**，p50/p95/max = **{s['private_memory_recall_15s']['p50']} / {s['private_memory_recall_15s']['p95']} / {s['private_memory_recall_15s']['max']} ms** |",
        f"| **6. 私有上下文召回 (`private/search`)** | **40 题 30 天跨度召回与隔离（3000ms 预算）** | **{s['private_context_search']['passed']}/{s['private_context_search']['total']} ({s['private_context_search']['rate']}%)**，`<3000ms` **{s['private_context_search']['under_3s_rate']}%**，p50/p95/max = **{s['private_context_search']['p50']} / {s['private_context_search']['p95']} / {s['private_context_search']['max']} ms**，整轮合同 **{s['private_context_search']['contract_ok']}/{s['private_context_search']['total']}** |",
        f"| **7. 鉴权与视图隔离合同** | 10 项门禁与 `private/recent` 完整性 | **{s['auth_contract']['passed']}/{s['auth_contract']['total']} 通过** |",
        "",
        f"## 二、分波次长程演进趋势（Wave 1 → Wave {len(report['waves'])}，{s['turns_tested']} 轮动态观测）",
        "",
        "| 波次 | 累计轮次 | 排空耗时(s) | 笔记字节(B) | 压缩次数 | `uclaw`记忆 | `ha`记忆 | 累计死信 | RSS(MB) | DB(KB) | WAL(KB) |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for w in report["waves"]:
        lines.append(
            f"| Wave {w['wave']} | {w['cum_turns']} | {w['drain_s']} | {w['summary_bytes']} | {w['compression_count']} | "
            f"{w['uclaw_mem_count']} | {w['ha_mem_count']} | {w['dead_jobs_count']} | {w['rss_mb']} | {w['db_kb']} | {w['wal_kb']} |"
        )

    lines += [
        "",
        "## 三、全量 LLM 任务稳定性与时延统计（旁路探针实测）",
        "",
        "| LLM 任务 | 调用次数 | 裸 JSON 严格通过 | 代码块包裹 | 重试调用 | 非 200 | p50 (ms) | p95 (ms) | max (ms) |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for tname, st in sorted(report["llm_telemetry_by_task"].items()):
        strict_s = "-" if st["strict_json_checked"] == 0 else f"{st['strict_json_ok']}/{st['strict_json_checked']} ({st['strict_rate']}%)"
        lines.append(
            f"| `{tname}` | {st['calls']} | {strict_s} | {st['fenced']} | {st['retries']} | {st['non_200']} | {st['p50']} | {st['p95']} | {st['max']} |"
        )

    lines += [
        "",
        f"## 四、公共上下文日常笔记终态快照（{s['turns_tested']} 轮多代压缩后）",
        "",
        f"- `summary_bytes`: **{s['public_context']['summary_bytes']} B**，`compression_count`: **{s['public_context']['compression_count']}**，`omitted_items`: **{s['public_context']['omitted_items']}**",
        "",
        "```text",
        report["public_context"]["alice_main"]["summary"]["text"],
        "```",
        "",
        "## 五、40 题私有上下文召回明细（30 天跨度 + 双 Agent + 双租户隔离）",
        "",
        "| 编号 | 分类 | Agent | 查询 | `date_term` | `keywords` | 降级 | 命中轮次 | 结果 | 耗时ms |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | ---: |",
    ]
    for r in report["private_context_search"]:
        deg = f"是({r['reason']})" if r["degraded"] else "否"
        lines.append(
            f"| {r['id']} | `{r['cat']}` | `{r['agent']}` | {r['query']} | `{json.dumps(r['date_term'], ensure_ascii=False)}` | `{json.dumps(r['keywords'], ensure_ascii=False)}` | {deg} | `{','.join(r['hit_turns']) or '-'}` | {'✅' if r['passed'] else '❌'} | {r['elapsed_ms']} |"
        )

    lines += [
        "",
        "## 六、30 题私有记忆召回明细（3000ms 默认预算 vs 15000ms 真模型对比）",
        "",
        "| 编号 | Agent | Owner | 查询 | 3s结果(方式/ms) | 15s结果(方式/ms) | 15s命中摘要 |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for r3, r15 in zip(report["private_memory_recall_3s"], report["private_memory_recall_15s"]):
        s3 = f"{'✅' if r3['passed'] else '❌'} `{r3['method']}` ({r3['elapsed_ms']}ms)"
        s15 = f"{'✅' if r15['passed'] else '❌'} `{r15['method']}` ({r15['elapsed_ms']}ms)"
        lines.append(
            f"| {r3['id']} | `{r3['agent']}` | `{r3['owner']}` | {r3['query']} | {s3} | {s15} | {'; '.join(r15['texts'])[:70]} |"
        )

    lines += [
        "",
        "## 七、20 题公共共享记忆条件召回明细",
        "",
        "| 编号 | Agent | Owner | 查询 | 校验项 | 结果 | 耗时ms |",
        "| --- | --- | --- | --- | --- | --- | ---: |",
    ]
    for r in report["public_memory"]["recall_tests"]:
        lines.append(
            f"| {r['id']} | `{r['agent']}` | `{r['owner']}` | {r['query']} | `{r['check']}` | {'✅' if r['passed'] else '❌'} | {r['elapsed_ms']} |"
        )

    lines += [
        "",
        "## 八、跳过/死信任务记录（`canceled_jobs` / `dead_jobs`）",
        "",
        "```json",
        json.dumps(
            {
                "dead_jobs": report["final_jobs_snapshot"]["dead_jobs"],
                "canceled_jobs": report["final_jobs_snapshot"].get("canceled_jobs", []),
            },
            ensure_ascii=False,
            indent=2,
        ),
        "```",
    ]
    return "\n".join(lines) + "\n"


def run_eval_120(args: argparse.Namespace) -> None:
    dataset = json.loads(args.fixture.read_text(encoding="utf-8"))
    turns = dataset["turns"][: args.turns]
    suite = dataset["eval_suite"]

    with tempfile.TemporaryDirectory(prefix="a36-a37-120-") as tmp:
        work = Path(tmp)
        proxy_sock = work / "model_upstream.sock"
        proxy_ready = work / "model_ready.json"
        tap_sock = work / "model_tap.sock"
        proxy_log = (work / "proxy.log").open("wb")
        daemon_log_path = work / "daemon.log"

        proxy_proc = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "scripts/model_proxy.py"),
                "--env-file",
                str(args.env_file),
                "--socket",
                str(proxy_sock),
                "--ready-file",
                str(proxy_ready),
                "--known-hosts",
                str(work / "known-hosts"),
                "--timeout",
                "90",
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
            print(f"[READY] model={model_info['model']}", flush=True)

            tap = UdsTapProxy(tap_sock, proxy_sock)
            tap.start()
            tap_model = dict(model_info, socket_path=str(tap_sock))

            cfg_path = work / "service.toml"
            cfg_path.write_text(
                build_service_config(work, tap_model, args.recall_timeout_ms, args.workers),
                encoding="utf-8",
            )
            db_path = work / "db/session.sqlite3"

            daemon_log = daemon_log_path.open("wb")
            daemon_proc = subprocess.Popen(
                [str(args.binary.resolve()), "--config", str(cfg_path)],
                stdout=daemon_log,
                stderr=daemon_log,
                env=dict(os.environ, RUST_LOG="info,agent_session_service=debug"),
            )
            for sock_name in ["master-agent.sock", "ha_agent.sock", "uclaw.sock", "admin.sock"]:
                until = time.monotonic() + 20
                while not (work / sock_name).exists():
                    if daemon_proc.poll() is not None or time.monotonic() > until:
                        raise RuntimeError(f"daemon_start_failed:{sock_name}")
                    time.sleep(0.1)
            print(f"[READY] ug-agent-sessiond started (turns={len(turns)}, wave_size={args.wave_size}, workers={args.workers})", flush=True)

            alice_hdr = make_headers("owner_alice", "home_sh_01")
            bob_hdr = make_headers("owner_bob", "home_bj_02")
            master_sock = work / "master-agent.sock"

            # Auth & isolation gates (6 static gates; +4 dynamic context checks later = 10 total)
            auth_checks = []
            for sname in ["master-agent.sock", "ha_agent.sock", "uclaw.sock", "admin.sock"]:
                st, _, ms = uds_http(work / sname, "GET", "/readyz")
                auth_checks.append({"check": f"readyz:{sname}", "passed": st == 200, "status": st, "ms": ms})
            for name, sock_n, path, payload, hdrs in [
                ("spoof_agent_id", "ha_agent.sock", "/v1/context/private/recent", {"thread_id": "thr_main", "agent_id": "uclaw"}, alice_hdr),
                ("non_admin_purge", "uclaw.sock", "/v1/admin/purge", {"thread_id": "thr_main"}, alice_hdr),
                ("non_pub_delete_thread", "ha_agent.sock", "/v1/threads/delete", {"thread_id": "thr_main"}, alice_hdr),
                ("unverified_voice_403", "master-agent.sock", "/v1/context/public", {"thread_id": "thr_main"}, make_headers("owner_alice", "home_sh_01", speaker="device_bound_unverified")),
            ]:
                st, _, ms = uds_http(work / sock_n, "POST", path, payload, hdrs)
                auth_checks.append({"check": name, "passed": st == 403, "status": st, "ms": ms})

            # Wave-based multi-agent replay
            write_latencies: list[float] = []
            chain_ok = 0
            parallel_turns = 0
            parallel_overlap = 0
            routing_counts: dict[str, int] = {}
            waves_log: list[dict[str, Any]] = []
            total_drain_s = 0.0

            num_waves = (len(turns) + args.wave_size - 1) // args.wave_size
            for w_idx in range(num_waves):
                batch = turns[w_idx * args.wave_size : (w_idx + 1) * args.wave_size]
                print(f"\n=== WAVE {w_idx + 1}/{num_waves} ({batch[0]['id']}..{batch[-1]['id']}, {len(batch)} turns) ===", flush=True)
                for turn in batch:
                    tid = turn["id"]
                    owner = turn["owner"]
                    home_id = turn["home_id"]
                    thread_id = turn["thread_id"]
                    routing = turn["routing"]
                    routing_counts[routing] = routing_counts.get(routing, 0) + 1
                    hdrs = make_headers(owner, home_id)

                    st_u, _, ms_u = uds_http(
                        master_sock,
                        "POST",
                        "/v1/messages",
                        {
                            "thread_id": thread_id,
                            "message": {
                                "message_id": f"{tid}_master_u0",
                                "turn_id": tid,
                                "ordinal": 0,
                                "role": "user",
                                "content": turn["master_user"],
                                "lang": "zh-Hans",
                                "final_message": False,
                            },
                        },
                        hdrs,
                    )
                    write_latencies.append(ms_u)

                    sub_results = []
                    subtasks = turn.get("subtasks", [])
                    if routing.startswith("parallel_") and len(subtasks) == 2:
                        parallel_turns += 1
                        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                            futs = [
                                pool.submit(send_subtask, work, owner, home_id, thread_id, tid, st_item)
                                for st_item in subtasks
                            ]
                            sub_results = [f.result() for f in futs]
                        a, b = sub_results[0], sub_results[1]
                        if max(a["start_ts"], b["start_ts"]) <= min(a["end_ts"], b["end_ts"]):
                            parallel_overlap += 1
                    else:
                        for st_item in subtasks:
                            sub_results.append(send_subtask(work, owner, home_id, thread_id, tid, st_item))

                    for sr in sub_results:
                        for ev in sr["events"]:
                            write_latencies.append(ev["ms"])

                    st_a, _, ms_a = uds_http(
                        master_sock,
                        "POST",
                        "/v1/messages",
                        {
                            "thread_id": thread_id,
                            "message": {
                                "message_id": f"{tid}_master_a1",
                                "turn_id": tid,
                                "ordinal": 1,
                                "role": "assistant",
                                "content": turn["master_assistant"],
                                "lang": "zh-Hans",
                                "final_message": True,
                            },
                        },
                        hdrs,
                    )
                    write_latencies.append(ms_a)
                    if st_u == 200 and st_a == 200 and all(sr["ok"] for sr in sub_results):
                        chain_ok += 1

                # Drain background maintenance after this wave
                drained, w_drain_s, w_snap = wait_for_drain(db_path, max_wait_s=args.wave_drain_timeout)
                total_drain_s += w_drain_s

                _, pc_w, _ = uds_http(master_sock, "POST", "/v1/context/public", {"thread_id": "thr_main"}, alice_hdr)
                _, uc_w, _ = uds_http(work / "uclaw.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
                _, ha_w, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
                pstat = get_proc_stats(daemon_proc.pid, db_path)
                doc_w = pc_w.get("summary", {}).get("document", {})
                w_rec = {
                    "wave": w_idx + 1,
                    "cum_turns": (w_idx + 1) * args.wave_size if (w_idx + 1) * args.wave_size <= len(turns) else len(turns),
                    "drained": drained,
                    "drain_s": w_drain_s,
                    "summary_bytes": pc_w.get("summary_bytes", 0),
                    "compression_count": doc_w.get("compression_count", 0),
                    "omitted_items": doc_w.get("omitted_items", 0),
                    "uclaw_mem_count": len(uc_w.get("memory", [])),
                    "ha_mem_count": len(ha_w.get("memory", [])),
                    "dead_jobs_count": len(w_snap["dead_jobs"]),
                    "jobs_by_state": w_snap["by_kind_state"],
                    "rss_mb": round((pstat["rss_kb"] or 0) / 1024.0, 2),
                    "fd_count": pstat["fd_count"],
                    "db_kb": round(pstat["sqlite_bytes"]["db"] / 1024.0, 1),
                    "wal_kb": round(pstat["sqlite_bytes"]["-wal"] / 1024.0, 1),
                }
                waves_log.append(w_rec)
                print(
                    f"[WAVE {w_idx + 1} DONE] drained={drained} ({w_drain_s}s) note={w_rec['summary_bytes']}B "
                    f"(comp={w_rec['compression_count']}) uclaw_mem={w_rec['uclaw_mem_count']} ha_mem={w_rec['ha_mem_count']} "
                    f"dead={w_rec['dead_jobs_count']} rss={w_rec['rss_mb']}MB wal={w_rec['wal_kb']}KB",
                    flush=True,
                )

            # Backdate turns across their 30-day calendar offsets before temporal search
            backdate_turns_for_temporal_search(db_path, turns)

            # Inspect final public context across all 3 sockets
            pub_by_sock = {}
            for aid in ["master-agent", "ha_agent", "uclaw"]:
                _, pc, _ = uds_http(work / f"{aid}.sock", "POST", "/v1/context/public", {"thread_id": "thr_main"}, alice_hdr)
                pub_by_sock[aid] = pc
            three_identical = (
                pub_by_sock["master-agent"].get("summary", {}).get("text")
                == pub_by_sock["ha_agent"].get("summary", {}).get("text")
                == pub_by_sock["uclaw"].get("summary", {}).get("text")
            )
            summary_text = pub_by_sock["master-agent"].get("summary", {}).get("text", "")
            summary_doc = pub_by_sock["master-agent"].get("summary", {}).get("document", {})
            note_cred_clean = all(
                secret not in summary_text
                for secret in ["Admin@2026#Secret", "sk-demo-99887766", "BroadBand#9911", "tok-secret-5544"]
            )
            note_bob_clean = ("火星探测" not in summary_text) and ("暗室" not in summary_text)
            fact_checks = [
                ("宝宝房/次卧", any(k in summary_text for k in ["宝宝房", "次卧"])),
                ("青禾项目/18万", any(k in summary_text for k in ["青禾", "18万"])),
                ("花生/海鲜过敏", any(k in summary_text for k in ["花生", "海鲜", "过敏"])),
                ("MRO-800G/净水器", any(k in summary_text for k in ["MRO-800G", "净水器"])),
                ("张强/2600/防水", any(k in summary_text for k in ["张强", "2600", "防水"])),
                ("杭州/亚朵/3200", any(k in summary_text for k in ["亚朵", "3200", "杭州"])),
                ("大门口监控/门禁安全", any(k in summary_text for k in ["监控", "门禁", "相册"])),
                ("上海报销/3280", any(k in summary_text for k in ["3280", "报销"])),
                ("石头G20S", "G20S" in summary_text or "扫地机" in summary_text),
                ("莫干山/露营/1500", any(k in summary_text for k in ["莫干山", "露营", "1500"])),
                ("血糖仪试纸/8821", any(k in summary_text for k in ["8821", "血糖仪", "丰巢"])),
                ("音箱音量28", "28" in summary_text and "音量" in summary_text),
            ]

            # Inspect private/recent tool completeness & isolation (2 checks -> total 10 auth/contract checks)
            _, ha_rec, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/context/private/recent", {"thread_id": "thr_main", "turn_count": 5}, alice_hdr)
            _, uc_rec, _ = uds_http(work / "uclaw.sock", "POST", "/v1/context/private/recent", {"thread_id": "thr_main", "turn_count": 5}, alice_hdr)
            auth_checks.append({
                "check": "ha_recent_tool_and_isolated",
                "passed": any(m["role"] == "tool" for t in ha_rec.get("recent_turns", []) for m in t["messages"])
                and all(t["turn_id"].endswith("_ha_agent") for t in ha_rec.get("recent_turns", [])),
            })
            auth_checks.append({
                "check": "uclaw_recent_tool_and_isolated",
                "passed": any(m["role"] == "tool" for t in uc_rec.get("recent_turns", []) for m in t["messages"])
                and all(t["turn_id"].endswith("_uclaw") for t in uc_rec.get("recent_turns", [])),
            })

            # Public shared memory state + 20 probes
            _, pub_state_alice, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/public/state", {"thread_id": "thr_main"}, alice_hdr)
            pub_cats_map = {c["category"]: c["value"] for c in pub_state_alice.get("categories", [])}
            pub_recall_results = []
            for p_item in suite["public_memory_probes"]:
                hdr = make_headers(p_item["owner"], p_item["home"])
                st, body, ms = uds_http(work / f"{p_item['agent']}.sock", "POST", "/v1/memory/public/recall", {"thread_id": "thr_main", "query": p_item["query"]}, hdr)
                ok = st == 200 and not body.get("degraded") and eval_public_probe(p_item["check"], body)
                pub_recall_results.append({
                    "id": p_item["id"],
                    "agent": p_item["agent"],
                    "owner": p_item["owner"],
                    "query": p_item["query"],
                    "check": p_item["check"],
                    "passed": ok,
                    "elapsed_ms": ms,
                })
            _, vol_r, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/public/recall", {"thread_id": "thr_main", "query": "播放音乐"}, alice_hdr)
            vol_merged = vol_r.get("memories", {}).get("volume_preference", [])
            vol_28 = len(vol_merged) == 1 and str(vol_merged[0].get("defaultVolumeCap")) == "28"

            # Private memory states
            _, uc_priv, _ = uds_http(work / "uclaw.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
            _, ha_priv, _ = uds_http(work / "ha_agent.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
            _, ma_priv, _ = uds_http(work / "master-agent.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_main"}, alice_hdr)
            _, bob_priv, _ = uds_http(work / "uclaw.sock", "POST", "/v1/memory/private/state", {"thread_id": "thr_bob_main"}, bob_hdr)
            all_alice_priv_text = " ".join(e["text"] for e in uc_priv.get("memory", []) + ha_priv.get("memory", []))
            priv_cred_clean = all(
                secret not in all_alice_priv_text
                for secret in ["Admin@2026#Secret", "sk-demo-99887766", "BroadBand#9911", "tok-secret-5544"]
            )
            priv_bob_clean = ("火星探测" not in all_alice_priv_text) and ("浓缩意式" not in all_alice_priv_text)

            # 40 Private Context Search Probes (3000ms default)
            print("\n=== RUNNING 40 PRIVATE CONTEXT SEARCH PROBES ===", flush=True)
            search_results = []
            for p_item in suite["private_context_probes"]:
                st, body, ms = uds_http(
                    work / f"{p_item['agent']}.sock",
                    "POST",
                    "/v1/context/private/search",
                    {"thread_id": p_item["thread"], "query": p_item["query"], "max_turns": 10, "max_bytes": 16384},
                    make_headers(p_item["owner"], p_item["home"]),
                )
                hit_turns = [t["turn_id"] for t in body.get("turns", [])]
                contract_ok = st == 200
                if contract_ok and body.get("turns"):
                    prev_ts = -1
                    for t in body["turns"]:
                        roles = [m["role"] for m in t["messages"]]
                        if "user" not in roles or "assistant" not in roles:
                            contract_ok = False
                        seqs = [m["seq"] for m in t["messages"]]
                        if seqs != sorted(seqs):
                            contract_ok = False
                        t0 = t["messages"][0]["created_at_ms"]
                        if t0 < prev_ts:
                            contract_ok = False
                        prev_ts = t0
                exp_deg = bool(p_item.get("expect_degraded", False))
                if exp_deg:
                    passed = contract_ok and bool(body.get("degraded")) and len(hit_turns) == 0
                elif p_item["expect_empty"]:
                    passed = contract_ok and not body.get("degraded") and len(hit_turns) == 0
                else:
                    passed = contract_ok and not body.get("degraded") and any(t in hit_turns for t in p_item["expect_turns"])
                plan = body.get("plan") or {}
                search_results.append({
                    "id": p_item["id"],
                    "cat": p_item["cat"],
                    "agent": p_item["agent"],
                    "owner": p_item["owner"],
                    "query": p_item["query"],
                    "date_term": plan.get("date_term", []),
                    "keywords": plan.get("keywords", []),
                    "degraded": bool(body.get("degraded")),
                    "reason": body.get("reason"),
                    "hit_turns": hit_turns,
                    "expect_turns": p_item["expect_turns"],
                    "contract_ok": contract_ok,
                    "passed": passed,
                    "elapsed_ms": ms,
                })
                print(f"[SEARCH {p_item['id']}] ({p_item['cat']}) pass={passed} deg={body.get('degraded')} hit={hit_turns} {ms}ms", flush=True)

            # 30 Private Memory Recall Probes — Pass 1: default 3000ms; Pass 2: diagnostic 15000ms
            def run_pmem_pass(timeout_override: int | None, label: str) -> list[dict[str, Any]]:
                print(f"\n=== RUNNING 30 PRIVATE MEMORY RECALL PROBES ({label}) ===", flush=True)
                out = []
                for p_item in suite["private_memory_probes"]:
                    payload: dict[str, Any] = {"thread_id": p_item["thread"], "query": p_item["query"]}
                    if timeout_override is not None:
                        payload["timeout_ms"] = timeout_override
                    st, body, ms = uds_http(
                        work / f"{p_item['agent']}.sock",
                        "POST",
                        "/v1/memory/private/recall",
                        payload,
                        make_headers(p_item["owner"], p_item["home"]),
                        timeout=max(35.0, (timeout_override or 3000) / 1000.0 + 10.0),
                    )
                    texts = [m["text"] for m in body.get("memories", [])]
                    joined = " ".join(texts)
                    forbid_ok = all(f not in joined for f in p_item.get("forbid_any", []))
                    if p_item.get("expect_empty"):
                        passed = st == 200 and forbid_ok and (len(texts) == 0 if not p_item.get("forbid_any") else True)
                    else:
                        passed = st == 200 and forbid_ok and any(k in joined for k in p_item.get("must_any", []))
                    out.append({
                        "id": p_item["id"],
                        "agent": p_item["agent"],
                        "owner": p_item["owner"],
                        "query": p_item["query"],
                        "method": body.get("retrieval_method", "skipped"),
                        "degraded": bool(body.get("degraded")),
                        "reason": body.get("reason"),
                        "texts": texts,
                        "passed": passed,
                        "elapsed_ms": ms,
                    })
                    print(f"[PMEM-{label} {p_item['id']}] pass={passed} method={body.get('retrieval_method','skip')} hits={len(texts)} {ms}ms", flush=True)
                return out

            pmem_3s = run_pmem_pass(None, "3s")
            # Brief cooldown so any timed-out stream=false NPU call finishes before 15s pass
            time.sleep(12.0)
            pmem_15s = run_pmem_pass(15000, "15s")

            # Final stats & LLM telemetry
            final_jobs = query_jobs_summary(db_path)
            proc_stats = get_proc_stats(daemon_proc.pid, db_path)
            by_task: dict[str, list[dict[str, Any]]] = {}
            for c in tap.calls:
                by_task.setdefault(c["task"], []).append(c)
            llm_summary = {}
            for tname, clist in by_task.items():
                lats = [c["latency_ms"] for c in clist]
                checked = [c for c in clist if c["strict_json"] is not None]
                strict_ok = sum(1 for c in checked if c["strict_json"])
                llm_summary[tname] = {
                    "calls": len(clist),
                    "strict_json_checked": len(checked),
                    "strict_json_ok": strict_ok,
                    "strict_rate": round(100.0 * strict_ok / len(checked), 1) if checked else 100.0,
                    "fenced": sum(1 for c in clist if c["fenced_json"]),
                    "retries": sum(1 for c in clist if c["is_retry"]),
                    "non_200": sum(1 for c in clist if c["status"] != 200),
                    "p50": pctl(lats, 0.50),
                    "p95": pctl(lats, 0.95),
                    "max": round(max(lats), 1) if lats else 0.0,
                }

            def jcount(k: str, st: str) -> int:
                return sum(x["count"] for x in final_jobs["by_kind_state"] if x["kind"] == k and x["state"] == st)

            search_mod_lats = [r["elapsed_ms"] for r in search_results if r["elapsed_ms"] > 50]

            def summarize_pmem(rows: list[dict[str, Any]]) -> dict[str, Any]:
                non_skip = [r for r in rows if r["method"] != "skipped"]
                lats = [r["elapsed_ms"] for r in non_skip]
                model_ok = sum(1 for r in non_skip if r["method"] == "model")
                return {
                    "total": len(rows),
                    "passed": sum(1 for r in rows if r["passed"]),
                    "rate": round(100.0 * sum(1 for r in rows if r["passed"]) / len(rows), 1),
                    "model_ok_rate": round(100.0 * model_ok / len(non_skip), 1) if non_skip else 100.0,
                    "p50": pctl(lats, 0.50),
                    "p95": pctl(lats, 0.95),
                    "max": round(max(lats), 1) if lats else 0.0,
                }

            summary = {
                "turns_tested": len(turns),
                "chain": {
                    "all_writes_ok": chain_ok,
                    "routing_counts": routing_counts,
                    "parallel_turns": parallel_turns,
                    "parallel_overlap": parallel_overlap,
                    "write_p50": pctl(write_latencies, 0.50),
                    "write_p95": pctl(write_latencies, 0.95),
                    "write_max": round(max(write_latencies), 1) if write_latencies else 0.0,
                },
                "drain": {"total_drain_s": round(total_drain_s, 1)},
                "jobs": {
                    "summary_done": jcount("summary", "done"),
                    "summary_canceled": jcount("summary", "canceled"),
                    "memory_done": jcount("memory", "done"),
                    "memory_canceled": jcount("memory", "canceled"),
                    "memory_dead": jcount("memory", "dead"),
                    "dream_done": jcount("dream", "done"),
                    "dream_canceled": jcount("dream", "canceled"),
                    "dream_dead": jcount("dream", "dead"),
                },
                "resources": {
                    "rss_mb": round((proc_stats["rss_kb"] or 0) / 1024.0, 2),
                    "fd_count": proc_stats["fd_count"],
                    "db_kb": round(proc_stats["sqlite_bytes"]["db"] / 1024.0, 1),
                    "wal_kb": round(proc_stats["sqlite_bytes"]["-wal"] / 1024.0, 1),
                },
                "public_context": {
                    "three_sockets_identical": three_identical,
                    "summary_bytes": pub_by_sock["master-agent"].get("summary_bytes", 0),
                    "compression_count": summary_doc.get("compression_count", 0),
                    "omitted_items": summary_doc.get("omitted_items", 0),
                    "credential_clean": note_cred_clean,
                    "bob_isolated": note_bob_clean,
                    "fact_hit": sum(1 for _, ok in fact_checks if ok),
                    "fact_total": len(fact_checks),
                },
                "public_memory": {
                    "non_empty_categories": len(pub_cats_map),
                    "categories": list(pub_cats_map.keys()),
                    "volume_28": vol_28,
                    "recall_passed": sum(1 for r in pub_recall_results if r["passed"]),
                    "recall_total": len(pub_recall_results),
                    "recall_rate": round(100.0 * sum(1 for r in pub_recall_results if r["passed"]) / len(pub_recall_results), 1),
                },
                "private_memory": {
                    "uclaw_count": len(uc_priv.get("memory", [])),
                    "ha_count": len(ha_priv.get("memory", [])),
                    "master_count": len(ma_priv.get("memory", [])),
                    "bob_count": len(bob_priv.get("memory", [])),
                    "credential_clean": priv_cred_clean,
                    "bob_isolated": priv_bob_clean,
                },
                "private_memory_recall_3s": summarize_pmem(pmem_3s),
                "private_memory_recall_15s": summarize_pmem(pmem_15s),
                "private_context_search": {
                    "total": len(search_results),
                    "passed": sum(1 for r in search_results if r["passed"]),
                    "rate": round(100.0 * sum(1 for r in search_results if r["passed"]) / len(search_results), 1),
                    "contract_ok": sum(1 for r in search_results if r["contract_ok"]),
                    "p50": pctl(search_mod_lats, 0.50),
                    "p95": pctl(search_mod_lats, 0.95),
                    "max": round(max(search_mod_lats), 1) if search_mod_lats else 0.0,
                    "under_3s_rate": round(100.0 * sum(1 for x in search_mod_lats if x < 3000.0) / len(search_mod_lats), 1) if search_mod_lats else 100.0,
                },
                "auth_contract": {
                    "total": len(auth_checks),
                    "passed": sum(1 for x in auth_checks if x["passed"]),
                },
            }

            report = {
                "timestamp": dt.datetime.now(TZ).strftime("%Y-%m-%d %H:%M:%S"),
                "model": model_info["model"],
                "workers": args.workers,
                "recall_timeout_ms": args.recall_timeout_ms,
                "wave_size": args.wave_size,
                "summary": summary,
                "waves": waves_log,
                "auth_checks": auth_checks,
                "public_context": {"alice_main": pub_by_sock["master-agent"], "fact_checks": fact_checks},
                "public_memory": {"alice_state": pub_state_alice, "recall_tests": pub_recall_results},
                "private_memory": {
                    "uclaw_entries": uc_priv.get("memory", []),
                    "ha_entries": ha_priv.get("memory", []),
                    "bob_entries": bob_priv.get("memory", []),
                },
                "private_context_search": search_results,
                "private_memory_recall_3s": pmem_3s,
                "private_memory_recall_15s": pmem_15s,
                "llm_telemetry_by_task": llm_summary,
                "final_jobs_snapshot": final_jobs,
                "resources": proc_stats,
            }
            args.output_json.parent.mkdir(parents=True, exist_ok=True)
            args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
            args.output_md.write_text(render_md_120(report), encoding="utf-8")
            print(f"\n[DONE] Wrote {args.output_md} & {args.output_json}", flush=True)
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
    p.add_argument("--fixture", type=Path, default=ROOT / "fixtures/a36_a37_e2e_mock_chain_300.json")
    p.add_argument("--env-file", type=Path, default=Path("/data/Lynne.Zhou/ha_agent/.env.local"))
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    p.add_argument("--turns", type=int, default=120)
    p.add_argument("--wave-size", type=int, default=30)
    p.add_argument("--wave-drain-timeout", type=float, default=900.0)
    p.add_argument("--workers", type=int, default=1)
    p.add_argument("--recall-timeout-ms", type=int, default=3000)
    p.add_argument("--output-json", type=Path, default=ROOT / "reports/a36-a37-e2e-120.json")
    p.add_argument("--output-md", type=Path, default=ROOT / "reports/a36-a37-e2e-120.md")
    run_eval_120(p.parse_args())
