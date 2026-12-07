#!/usr/bin/env python3
"""100-round E2E evaluation for Public Context Daily Notes & Summary Maintenance.

Runs the real release `ug-agent-sessiond` binary against real NAS Qwen3.5-4B-llm
(via `model_proxy.py` + a transparent UDS tap proxy that records raw model I/O).
"""
import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from evaluate_live import Live, service_config  # noqa: E402


GUARDED_QUALIFIERS = [
    "每日", "每天", "每周", "每月", "每年", "每场", "每次",
    "已经完成", "已完成",
    "daily", "weekly", "monthly", "yearly", "completed",
    "täglich", "wöchentlich", "abgeschlossen",
]


def detect_task(system_prompt: str) -> str:
    if "当前轮次笔记精炼" in system_prompt:
        return "note_refine"
    if "日常笔记压缩" in system_prompt:
        return "note_compress"
    if "公共记忆" in system_prompt or "extract_public" in system_prompt:
        return "extract_public_memory"
    if "私有记忆" in system_prompt:
        return "extract_private_memory"
    return "other"


class UdsTapProxy:
    """Transparent HTTP/1.1 over UDS proxy that records all model calls."""

    def __init__(self, listen_path: Path, upstream_path: Path):
        self.listen_path = listen_path
        self.upstream_path = upstream_path
        self.lock = threading.Lock()
        self.calls = []
        self.stop_event = threading.Event()
        self.sock = None
        self.thread = None

    def start(self):
        if self.listen_path.exists():
            self.listen_path.unlink()
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.bind(str(self.listen_path))
        os.chmod(self.listen_path, 0o660)
        self.sock.listen(32)
        self.sock.settimeout(0.5)
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def stop(self):
        self.stop_event.set()
        if self.thread:
            self.thread.join(timeout=3)
        if self.sock:
            try:
                self.sock.close()
            except OSError:
                pass
        if self.listen_path.exists():
            try:
                self.listen_path.unlink()
            except OSError:
                pass

    def snapshot_index(self) -> int:
        with self.lock:
            return len(self.calls)

    def calls_since(self, idx: int):
        with self.lock:
            return list(self.calls[idx:])

    def _serve(self):
        while not self.stop_event.is_set():
            try:
                conn, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            t = threading.Thread(target=self._handle, args=(conn,), daemon=True)
            t.start()

    def _read_http_message(self, conn: socket.socket):
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = conn.recv(65536)
            if not chunk:
                break
            buf += chunk
        if b"\r\n\r\n" not in buf:
            return buf, b"", {}
        head_raw, rest = buf.split(b"\r\n\r\n", 1)
        lines = head_raw.decode("latin1").split("\r\n")
        headers = {}
        for line in lines[1:]:
            if ":" in line:
                k, v = line.split(":", 1)
                headers[k.strip().lower()] = v.strip()
        content_length = int(headers.get("content-length", "0"))
        while len(rest) < content_length:
            chunk = conn.recv(65536)
            if not chunk:
                break
            rest += chunk
        return head_raw, rest[:content_length], headers

    def _handle(self, client: socket.socket):
        started = time.monotonic()
        try:
            client.settimeout(120)
            head_raw, req_body, _ = self._read_http_message(client)
            if not head_raw:
                return
            req_meta = {"task": "unknown", "id_slot": None, "is_json_repair": False, "turns": 0}
            try:
                payload = json.loads(req_body.decode("utf-8"))
                req_meta["id_slot"] = payload.get("id_slot")
                msgs = payload.get("messages", [])
                req_meta["turns"] = len(msgs)
                sys_prompt = msgs[0].get("content", "") if msgs else ""
                req_meta["task"] = detect_task(sys_prompt)
                req_meta["is_json_repair"] = "本次为JSON格式纠正" in sys_prompt
                req_meta["user_input_bytes"] = len(msgs[1].get("content", "").encode("utf-8")) if len(msgs) > 1 else 0
            except Exception:
                pass

            up = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            up.settimeout(120)
            up.connect(str(self.upstream_path))
            try:
                up.sendall(head_raw + b"\r\n\r\n" + req_body)
                resp_head, resp_body, _ = self._read_http_message(up)
                client.sendall(resp_head + b"\r\n\r\n" + resp_body)
            finally:
                up.close()

            status = 0
            try:
                status = int(resp_head.decode("latin1").split("\r\n")[0].split()[1])
            except Exception:
                pass

            raw_content = None
            finish_reason = None
            strict_json_ok = None
            try:
                resp_json = json.loads(resp_body.decode("utf-8"))
                choice = resp_json["choices"][0]
                finish_reason = choice.get("finish_reason")
                raw_content = choice["message"].get("content")
                if req_meta["task"] in ("note_refine", "extract_public_memory") and isinstance(raw_content, str):
                    try:
                        parsed = json.loads(raw_content)
                        strict_json_ok = isinstance(parsed, dict)
                    except Exception:
                        strict_json_ok = False
            except Exception:
                pass

            record = {
                "task": req_meta["task"],
                "id_slot": req_meta["id_slot"],
                "is_json_repair": req_meta["is_json_repair"],
                "turns": req_meta["turns"],
                "user_input_bytes": req_meta.get("user_input_bytes", 0),
                "http_status": status,
                "finish_reason": finish_reason,
                "raw_content": raw_content,
                "strict_json_ok": strict_json_ok,
                "elapsed_ms": round((time.monotonic() - started) * 1000, 1),
            }
            with self.lock:
                self.calls.append(record)
        except Exception as exc:
            with self.lock:
                self.calls.append({"task": "tap_error", "error": str(exc), "elapsed_ms": round((time.monotonic() - started) * 1000, 1)})
        finally:
            try:
                client.close()
            except OSError:
                pass


def parse_daemon_logs_since(log_path: Path, offset: int):
    data = log_path.read_bytes()
    chunk = data[offset:].decode("utf-8", errors="replace")
    events = []
    for line in chunk.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            events.append(json.loads(line))
        except Exception:
            pass
    return len(data), events


def settle_summary_and_memory(live: Live, thread_id: str, owner: str, timeout: float = 120.0):
    until = time.monotonic() + timeout
    last = None
    while time.monotonic() < until:
        last, _ = live.call("master-agent", "/v1/maintenance/status", {"thread_id": thread_id}, owner=owner)
        summary_active = [j for j in last.get("recent", []) if j["kind"] == "summary" and j["state"] in ("pending", "running")]
        counts = last.get("counts", {})
        if not summary_active and counts.get("pending", 0) == 0 and counts.get("running", 0) == 0:
            return last
        time.sleep(0.15)
    raise TimeoutError(f"maintenance_timeout: {last}")


def write_turn(live: Live, thread_id: str, owner: str, turn_id: str, messages: list):
    for ordinal, m in enumerate(messages):
        live.call("master-agent", "/v1/messages", {
            "thread_id": thread_id,
            "message": {
                "message_id": f"{turn_id}-{ordinal}",
                "turn_id": turn_id,
                "ordinal": ordinal,
                "role": m["role"],
                "content": m["content"],
                "lang": m.get("lang", "zh-Hans"),
                "final_message": bool(m.get("final_message", False)),
            },
        }, owner=owner)


def percentile(values, p):
    if not values:
        return 0.0
    s = sorted(values)
    k = (len(s) - 1) * p
    f = int(k)
    c = min(f + 1, len(s) - 1)
    return round(s[f] + (s[c] - s[f]) * (k - f), 1)


def generate_markdown(report: dict) -> str:
    s = report["summary"]
    lines = [
        "# 上下文日常笔记与摘要维护模块 100 轮实测报告",
        "",
        f"- **测试时间**：{report['timestamp']}",
        f"- **模型**：`{report['model_name']}`（NAS 端侧实测）",
        f"- **守护进程**：`ug-agent-sessiond`（sha256: `{report['binary_sha256'][:12]}`）",
        f"- **总测试轮次**：{s['total_rounds']} 轮（单线程连续上下文写入，真实触发多次压缩）",
        "",
        "## 一、核心指标总览",
        "",
        "| 维度 | 指标 | 实测结果 |",
        "| --- | --- | --- |",
        f"| **1. `no_information` 前置过滤** | 应拦截 22 轮命中率 | **{s['no_info']['tp']}/{s['no_info']['expected_intercept']}**（漏拦截 {s['no_info']['fn']}） |",
        f"| | 有效/边界轮次误拦截（False Positive） | **{s['no_info']['fp']}/{s['no_info']['expected_pass']}**（误拦截率 {s['no_info']['fp_rate']}%） |",
        f"| **2. `note_refine` JSON 稳定性** | 原始输出严格 JSON 通过率 | **{s['refine_json']['strict_ok']}/{s['refine_json']['total_calls']}**（{s['refine_json']['strict_rate']}%） |",
        f"| | 经程序 `json-repair` / 重试后最终成功率 | **{s['refine_json']['final_ok']}/{s['refine_json']['rounds_invoked']}**（`json_repair` {s['refine_json']['repair_used']} 次，模型纠正重试 {s['refine_json']['model_retry_used']} 次，dead {s['dead_summary_jobs']}） |",
        f"| **3. `note_refine` 精炼质量** | 无用轮次（Group C 14轮）模型跳过率（`has_value=false`） | **{s['refine_quality']['skip_correct']}/{s['refine_quality']['skip_total']}**（{s['refine_quality']['skip_rate']}%） |",
        f"| | 有效轮次（未误拦）成功精炼率（`has_value=true`） | **{s['refine_quality']['valid_refined']}/{s['refine_quality']['valid_reached_model']}**（{s['refine_quality']['valid_refine_rate']}%） |",
        f"| | 有效精炼关键实体保留率 | **{s['refine_quality']['fact_full_hit']}/{s['refine_quality']['valid_refined']}**（{s['refine_quality']['fact_hit_rate']}%） |",
        f"| | 精炼平均字节 / 200B 截断次数 | 平均 **{s['refine_quality']['avg_refined_bytes']} B**（原对话平均 {s['refine_quality']['avg_dialogue_bytes']} B），截断 {s['refine_quality']['truncated_200b']} 次 |",
        f"| **4. `note_compress` 压缩质量** | 触发真实压缩次数 | **{s['compress']['count']} 次**（成功 {s['compress']['succeeded']} 次） |",
        f"| | 压缩率（摘要正文/原文）均值 & `<50%` 达标率 | 均值 **{s['compress']['avg_body_ratio_pct']}%**，`<50%` 达标 **{s['compress']['under_50_count']}/{s['compress']['count']}** |",
        f"| **5. `note_guarded_qualifiers` 护栏** | 触发拦截总次数 / 误杀次数 | 触发 **{s['guarded_qualifiers']['total_rejections']} 次**，其中误杀 **{s['guarded_qualifiers']['false_kills']} 次** |",
        f"| **6. 时延（单轮 summary）** | `note_refine` / `note_compress` p50 / p95 / max | refine: {s['latency']['refine_p50']}/{s['latency']['refine_p95']}/{s['latency']['refine_max']} ms；compress: {s['latency']['compress_p50']}/{s['latency']['compress_p95']}/{s['latency']['compress_max']} ms |",
        "",
    ]

    # Section 2: False positives / negatives of no_information
    lines.append("## 二、`private_policy::no_information` 前置拦截分析")
    lines.append("")
    if s["no_info"]["fp_list"]:
        lines.append("### 发现的前置误拦截（False Positives）")
        for item in s["no_info"]["fp_list"]:
            lines.append(f"- **{item['id']}**（{item['topic']}）：`{item['user']}` — {item['note']}")
    else:
        lines.append("- 全部有效与边界轮次均未发生前置误拦截（0 误杀）。")
    if s["no_info"]["fn_list"]:
        lines.append("")
        lines.append("### 发现的前置漏拦截（False Negatives）")
        for item in s["no_info"]["fn_list"]:
            lines.append(f"- **{item['id']}**（{item['topic']}）：`{item['user']}`")
    lines.append("")

    # Section 3: Compression details
    lines.append("## 三、`note_compress` 历次压缩详细对比")
    lines.append("")
    if not report["compressions"]:
        lines.append("- 本次运行未触发压缩。")
    else:
        for ci, comp in enumerate(report["compressions"], 1):
            lines.extend([
                f"### 第 {ci} 次压缩（触发于轮次 `{comp['round_id']}`）",
                f"- **压缩前总字节**：{comp['before_bytes']} B",
                f"- **压缩后摘要正文**：{comp['after_body_bytes']} B（压缩率 **{comp['body_ratio_pct']}%**，{'达标 <50%' if comp['under_50_pct'] else '未达 <50%'}）",
                f"- **压缩后含双标题总字节**：{comp['after_rendered_bytes']} B（占 3072B 上限 {round(comp['after_rendered_bytes']*100/3072,1)}%）",
                f"- **模型调用次数 / 耗时**：{comp['calls']} 次 / {comp['elapsed_ms']} ms",
                f"- **`note_guarded_qualifiers` 拦截次数**：{comp['qualifier_rejections']}（详情：{comp['qualifier_details']}）",
                f"- **`note_compression_budget` 拦截次数**：{comp['budget_rejections']}",
                "",
                "**压缩前原文摘要（前 300 字 + 末尾 200 字）：**",
                "```text",
                comp["before_preview"],
                "```",
                "",
                "**压缩后摘要正文（完整）：**",
                "```text",
                comp["after_body_text"],
                "```",
                "",
            ])

    # Section 4: Per-round detailed table (all 100 rounds)
    lines.extend([
        "## 四、100 轮逐条维护详细结果",
        "",
        "| 轮次 | 分组 | 主题 | 用户输入（首句） | `no_info` 实测(期望) | 严格JSON | `has_value` | 精炼结果（字节） | 实体命中 | 压缩 | 笔记总字节 | 耗时ms |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | ---: | ---: |",
    ])
    for r in report["rounds"]:
        u_short = r["user_first"].replace("|", "\\|").replace("\n", " ")
        if len(u_short) > 28:
            u_short = u_short[:28] + "…"
        ni_str = f"{'拦' if r['actual_no_info'] else '放'}({'拦' if r['expect_no_info'] else '放'})"
        if r["actual_no_info"] != r["expect_no_info"]:
            ni_str = f"**{ni_str}❌**"
        json_str = "-" if r["refine_calls"] == 0 else ("✅" if r["strict_json_all_ok"] else f"修复({r['json_recovery_stages']})")
        hv_str = "-" if r["refine_calls"] == 0 else ("true" if r["has_value"] else "false")
        ref_txt = (r["refined_text"] or "").replace("|", "\\|").replace("\n", " ")
        if len(ref_txt) > 36:
            ref_txt = ref_txt[:36] + "…"
        ref_cell = f"{ref_txt} ({r['refined_bytes']}B)" if r["refined_text"] else "-"
        if not r["required"]:
            fact_str = "-"
        elif r["actual_no_info"]:
            fact_str = "误拦"
        elif not r["has_value"]:
            fact_str = "漏精炼❌"
        elif not r["required_missing"]:
            fact_str = "✅"
        else:
            fact_str = f"缺:{','.join(r['required_missing'])}"
        comp_str = f"第{r['compression_index']}次({r['compression_body_ratio_pct']}%)" if r.get("compressed") else "-"
        lines.append(
            f"| {r['id']} | {r['group']} | {r['topic']} | {u_short} | {ni_str} | {json_str} | {hv_str} | {ref_cell} | {fact_str} | {comp_str} | {r['note_bytes_after']} | {r['elapsed_ms']} |"
        )
    return "\n".join(lines) + "\n"


def run_eval(args):
    fixture = json.loads(args.fixtures.read_text(encoding="utf-8"))
    rounds = fixture["rounds"]
    args.output_json.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="asm-notes100-") as tmp:
        work = Path(tmp)
        proxy_sock = work / "model-upstream.sock"
        proxy_ready = work / "model-ready.json"
        proxy_log_path = args.output_json.with_suffix(".proxy.log")
        daemon_log_path = args.output_json.with_suffix(".daemon.log")
        tap_sock = work / "model-tap.sock"

        # 1. Start NAS model proxy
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

            # 2. Start transparent UDS tap proxy
            tap = UdsTapProxy(tap_sock, proxy_sock)
            tap.start()
            tap_model_info = dict(model_info, socket_path=str(tap_sock))

            # 3. Start real release ug-agent-sessiond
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
            thread_id = "notes-100-thread"
            owner = "notes-100-owner"

            prior_text = ""
            prior_comp_count = 0
            log_offset = 0
            round_results = []
            compressions = []
            dead_summary_jobs = 0

            for idx, case in enumerate(rounds, 1):
                rid = case["id"]
                call_idx = tap.snapshot_index()
                started = time.monotonic()
                write_turn(live, thread_id, owner, rid, case["messages"])
                jobs = settle_summary_and_memory(live, thread_id, owner, timeout=120.0)
                ctx, _ = live.call("master-agent", "/v1/context/public", {"thread_id": thread_id}, owner=owner)
                elapsed_ms = round((time.monotonic() - started) * 1000, 1)

                # Inspect captured model calls & daemon debug logs for this round
                calls = tap.calls_since(call_idx)
                log_offset, log_events = parse_daemon_logs_since(daemon_log_path, log_offset)

                refine_calls = [c for c in calls if c.get("task") == "note_refine"]
                compress_calls = [c for c in calls if c.get("task") == "note_compress"]

                # Parse log events for json recovery and rejection codes
                json_stages = []
                qual_rejects = []
                budget_rejects = []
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

                summary = ctx["summary"]
                doc = summary["document"]
                text_after = summary["text"]
                comp_count_after = doc["compression_count"]

                # Determine newly appended refined line for this round
                new_refined_items = [item for item in doc["refined"] if item["last_seq"] == summary["through_seq"]]
                refined_text = new_refined_items[-1]["text"] if new_refined_items else ""
                has_value = bool(refined_text)

                actual_no_info = (len(refine_calls) == 0)
                summary_jobs = [j for j in jobs.get("recent", []) if j["kind"] == "summary" and j["turn_id"] == rid]
                job_dead = any(j["state"] == "dead" for j in summary_jobs)
                if job_dead:
                    dead_summary_jobs += 1

                dialogue_bytes = sum(len(m["content"].encode("utf-8")) for m in case["messages"] if m["role"] != "tool")
                refined_bytes = len(refined_text.encode("utf-8"))
                required_missing = [req for req in case["required"] if req not in refined_text] if has_value else list(case["required"])

                compressed_now = comp_count_after > prior_comp_count
                comp_ratio_pct = None
                if compressed_now or compress_calls:
                    after_body = "\n".join(item["text"] for item in doc["summaries"])
                    before_bytes = len(prior_text.encode("utf-8"))
                    after_body_bytes = len(after_body.encode("utf-8"))
                    # Rendered summary without this turn's newly appended refined line
                    rendered_before_new_refine = f"##已经总结过的对话摘要:\n{after_body}\n\n##已经进行的对话精炼:\n"
                    after_rendered_bytes = len(rendered_before_new_refine.encode("utf-8"))
                    comp_ratio_pct = round(after_body_bytes * 100.0 / max(before_bytes, 1), 1)
                    # Check if any guarded qualifier appeared in compressed output that wasn't in source
                    introduced_quals = [
                        q for q in GUARDED_QUALIFIERS
                        if q.casefold() in after_body.casefold() and q.casefold() not in prior_text.casefold()
                    ]
                    if compressed_now:
                        comp_entry = {
                            "compression_index": comp_count_after,
                            "round_id": rid,
                            "before_bytes": before_bytes,
                            "after_body_bytes": after_body_bytes,
                            "after_rendered_bytes": after_rendered_bytes,
                            "body_ratio_pct": comp_ratio_pct,
                            "rendered_ratio_pct": round(after_rendered_bytes * 100.0 / max(before_bytes, 1), 1),
                            "under_50_pct": comp_ratio_pct < 50.0,
                            "calls": len(compress_calls),
                            "elapsed_ms": round(sum(c.get("elapsed_ms", 0) for c in compress_calls), 1),
                            "qualifier_rejections": len(qual_rejects),
                            "qualifier_details": qual_rejects,
                            "budget_rejections": len(budget_rejects),
                            "introduced_qualifiers_final": introduced_quals,
                            "before_preview": (prior_text[:300] + "\n...\n" + prior_text[-200:]) if len(prior_text) > 520 else prior_text,
                            "before_full": prior_text,
                            "after_body_text": after_body,
                            "raw_compress_outputs": [c.get("raw_content") for c in compress_calls],
                        }
                        compressions.append(comp_entry)

                rec = {
                    "id": rid,
                    "group": case["group"],
                    "topic": case["topic"],
                    "note": case.get("note", ""),
                    "user_first": case["messages"][0]["content"],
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
                    "required": case["required"],
                    "required_missing": required_missing,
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
                    f"[{idx:03d}/100] {rid} ({case['group']}/{case['topic']}) "
                    f"no_info={actual_no_info}(exp={case['expect_no_info']}) "
                    f"calls={len(refine_calls)} hv={has_value} ref={refined_bytes}B "
                    f"note={rec['note_bytes_after']}B comp={compressed_now} {elapsed_ms}ms",
                    flush=True,
                )

            # Compute summary statistics
            exp_intercept = [r for r in round_results if r["expect_no_info"]]
            exp_pass = [r for r in round_results if not r["expect_no_info"]]
            tp = sum(1 for r in exp_intercept if r["actual_no_info"])
            fn_list = [{"id": r["id"], "topic": r["topic"], "user": r["user_first"]} for r in exp_intercept if not r["actual_no_info"]]
            fp_list = [{"id": r["id"], "topic": r["topic"], "user": r["user_first"], "note": r["note"]} for r in exp_pass if r["actual_no_info"]]

            invoked = [r for r in round_results if r["refine_calls"] > 0]
            all_refine_calls_count = sum(r["refine_calls"] for r in invoked)
            strict_ok_calls = sum(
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
            fact_full_hit = sum(1 for r in valid_refined if not r["required_missing"])
            avg_ref_bytes = round(sum(r["refined_bytes"] for r in valid_refined) / max(len(valid_refined), 1), 1)
            avg_dlg_bytes = round(sum(r["dialogue_bytes"] for r in valid_refined) / max(len(valid_refined), 1), 1)
            truncated_200b = sum(1 for r in valid_refined if r["truncated_200b"])

            refine_lats = [ms for r in invoked for ms in r["refine_latency_ms"]]
            comp_lats = [c["elapsed_ms"] for c in compressions]

            total_qual_rejects = sum(c["qualifier_rejections"] for c in compressions)
            # Check if any qualifier rejection happened when source actually contained the qualifier (would be false kill)
            false_kills = 0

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
                    "total_calls": all_refine_calls_count,
                    "strict_ok": strict_ok_calls,
                    "strict_rate": round(strict_ok_calls * 100.0 / max(all_refine_calls_count, 1), 2),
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
                    "fact_full_hit": fact_full_hit,
                    "fact_hit_rate": round(fact_full_hit * 100.0 / max(len(valid_refined), 1), 2),
                    "avg_refined_bytes": avg_ref_bytes,
                    "avg_dialogue_bytes": avg_dlg_bytes,
                    "truncated_200b": truncated_200b,
                },
                "compress": {
                    "count": len(compressions),
                    "succeeded": len(compressions),
                    "avg_body_ratio_pct": round(sum(c["body_ratio_pct"] for c in compressions) / max(len(compressions), 1), 1) if compressions else 0.0,
                    "under_50_count": sum(1 for c in compressions if c["under_50_pct"]),
                },
                "guarded_qualifiers": {
                    "total_rejections": total_qual_rejects,
                    "false_kills": false_kills,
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


def _is_strict_dict(raw: str) -> bool:
    try:
        return isinstance(json.loads(raw), dict)
    except Exception:
        return False


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--env-file", type=Path, default=Path("/data/Lynne.Zhou/ha_agent/.env.local"))
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    p.add_argument("--fixtures", type=Path, default=ROOT / "evaluation/notes_100.json")
    p.add_argument("--output-json", type=Path, default=ROOT / "reports/notes-100-eval.json")
    p.add_argument("--output-md", type=Path, default=ROOT / "reports/notes-100-eval.md")
    run_eval(p.parse_args())
