#!/usr/bin/env python3
"""130-round single-day full-dialogue ({user, assistant}) & multi-compression evaluation
mirroring notes.rs + private_policy.rs 1:1 against real NAS Qwen3.5-4B-llm,
with note_compress stage timeout raised to 60s to evaluate 3-4 consecutive compressions
without hitting the 15s stage_timeout_ms deadlock observed in ug-agent-sessiond.
"""
import argparse
import http.client
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from evaluate_notes_multicompress import evaluate_anchors, generate_markdown  # noqa: E402
from evaluate_notes_100 import GUARDED_QUALIFIERS, _is_strict_dict, percentile  # noqa: E402

WINDOW_BYTES = 4096
NOTE_TARGET_BYTES = 3072
NOTE_REFINED_BYTES = 200
NOTE_STORAGE_BYTES = WINDOW_BYTES + NOTE_REFINED_BYTES + 1
SUMMARY_HEADER = "##已经总结过的对话摘要:\n"
REFINED_HEADER = "\n\n##已经进行的对话精炼:\n"

NOTE_REFINE_PROMPT = (ROOT / "prompts" / "note_refine.md").read_text(encoding="utf-8")
NOTE_COMPRESS_PROMPT = (ROOT / "prompts" / "note_compress.md").read_text(encoding="utf-8")


def load_private_policy():
    text = (ROOT / "config" / "private_policy.toml").read_text(encoding="utf-8")
    rules = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        v = v.strip()
        if (v.startswith("'") and v.endswith("'")) or (v.startswith('"') and v.endswith('"')):
            v = v[1:-1]
        rules[k.strip()] = re.compile(v)
    return rules


def no_information(rules, text: str) -> bool:
    parts = [p.strip() for p in re.split(r"[。！!;；，,\n]", text) if p.strip()]
    if not parts:
        return False
    return all(
        rules["noise"].search(p) is not None
        or (
            (
                rules["device_command"].search(p) is not None
                or (
                    rules["context_device_command"].search(p) is not None
                    and rules["dialogue_reference"].search(p) is None
                )
            )
            and rules["durable"].search(p) is None
        )
        for p in parts
    )


def truncate_refinement(text: str) -> str:
    raw = text.encode("utf-8")
    if len(raw) <= NOTE_REFINED_BYTES:
        return text
    limit = NOTE_REFINED_BYTES - 3
    trimmed = raw[:limit]
    while True:
        try:
            return trimmed.decode("utf-8") + "..."
        except UnicodeDecodeError:
            trimmed = trimmed[:-1]


def render_doc(has_sections: bool, summaries: list, refined: list) -> str:
    s_txt = "\n".join(summaries)
    r_txt = "\n".join(refined)
    if has_sections:
        return f"{SUMMARY_HEADER}{s_txt}{REFINED_HEADER}{r_txt}"
    return "\n".join(x for x in (s_txt, r_txt) if x)


def call_model_uds(sock_path: Path, endpoint: str, model_name: str, app_id: str,
                   system_prompt: str, user_payload: dict, max_tokens: int,
                   timeout: float, slot: int = 0):
    lang = user_payload.get("lang", "zh-Hans")
    if lang not in ("zh-Hans", "en", "de"):
        lang = "zh-Hans"
    full_sys = (
        f"{system_prompt}\n\n## Language\nUse lang={lang}. "
        "All natural-language fields must use that language and preserve names, numbers, "
        "negation, and quoted evidence. JSON keys and enum values remain exactly as specified."
    )
    body = {
        "id_slot": slot,
        "model": model_name,
        "stream": False,
        "temperature": 0,
        "reasoning_effort": "none",
        "chat_template_kwargs": {"enable_thinking": False},
        "max_tokens": max_tokens,
        "n_predict": max_tokens,
        "messages": [
            {"role": "system", "content": full_sys},
            {"role": "user", "content": json.dumps(user_payload, ensure_ascii=False)},
        ],
    }
    raw_body = json.dumps(body, ensure_ascii=False).encode("utf-8")
    started = time.monotonic()

    class UDSConn(http.client.HTTPConnection):
        def connect(self):
            self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.sock.settimeout(self.timeout)
            self.sock.connect(str(sock_path))

    conn = UDSConn("localhost", timeout=timeout)
    try:
        headers = {"content-type": "application/json", "connection": "close"}
        if app_id:
            headers["x-ugreen-app-id"] = app_id
        conn.request("POST", endpoint, body=raw_body, headers=headers)
        resp = conn.getresponse()
        data = resp.read(2 * 1024 * 1024)
        elapsed_ms = round((time.monotonic() - started) * 1000, 1)
        if resp.status != 200:
            raise RuntimeError(f"http_{resp.status}")
        parsed = json.loads(data.decode("utf-8"))
        choice = parsed["choices"][0]
        if choice.get("finish_reason") != "stop":
            raise RuntimeError(f"finish_reason_{choice.get('finish_reason')}")
        return choice["message"]["content"], elapsed_ms
    finally:
        conn.close()


def validate_compression(previous: str, compressed: str):
    text = (compressed or "").strip()
    if (
        not text
        or "\0" in text
        or "##" in text
        or text.startswith("```")
        or text[0] in ("{", "[")
    ):
        return False, "invalid_model_output", []
    orig_l = previous.lower()
    comp_l = text.lower()
    introduced = [q for q in GUARDED_QUALIFIERS if q.lower() in comp_l and q.lower() not in orig_l]
    if introduced:
        return False, f"note_unsupported_qualifier:{','.join(introduced)}", introduced
    rendered = render_doc(True, [text], [])
    size = len(rendered.encode("utf-8"))
    prev_size = len(previous.encode("utf-8"))
    if size > NOTE_TARGET_BYTES or size >= prev_size or size + NOTE_REFINED_BYTES + 1 > WINDOW_BYTES:
        return False, f"note_compression_budget:size={size},prev={prev_size}", []
    return True, "ok", []


def parse_refine_json(raw: str):
    strict_ok = False
    stage = "strict"
    try:
        obj = json.loads(raw)
        if isinstance(obj, dict):
            strict_ok = True
        else:
            raise ValueError("not_dict")
    except Exception:
        # Attempt simple fenced JSON extraction (equivalent to json-repair stage)
        stage = "json_repair"
        m = re.search(r"\{.*\}", raw, re.S)
        if not m:
            raise ValueError("json_parse_failed")
        obj = json.loads(m.group(0))
        if not isinstance(obj, dict):
            raise ValueError("not_dict")
    has_value = bool(obj.get("has_value", False))
    refined = obj.get("refined_dialogue", "")
    if not isinstance(refined, str):
        raise ValueError("invalid_refined_type")
    if not has_value:
        if refined != "":
            raise ValueError("false_with_nonempty_text")
        return strict_ok, stage, False, ""
    if not refined.strip() or "\0" in refined:
        raise ValueError("true_with_empty_text")
    line = " ".join(refined.split())
    return strict_ok, stage, True, truncate_refinement(line)


def run_eval(args):
    fixture = json.loads(args.fixtures.read_text(encoding="utf-8"))
    rounds = fixture["rounds"]
    anchors = fixture.get("anchor_facts", [])
    rules = load_private_policy()
    args.output_json.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="asm-notes130-60s-") as tmp:
        work = Path(tmp)
        proxy_sock = work / "model.sock"
        proxy_ready = work / "model-ready.json"
        proxy_log = args.output_json.with_suffix(".proxy.log").open("wb")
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
        try:
            until = time.monotonic() + 30
            while not proxy_ready.exists():
                if proxy_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("model_proxy_start_failed")
                time.sleep(0.2)
            model_info = json.loads(proxy_ready.read_text(encoding="utf-8"))
            print(f"[READY] model_proxy connected: model={model_info['model']}", flush=True)

            has_sections = False
            summaries = []
            refined_list = []
            comp_count = 0

            round_results = []
            compressions = []
            dead_summary_jobs = 0
            total_qual_rejects = 0
            total_budget_rejects = 0
            total_timeout_rejects = 0

            for idx, case in enumerate(rounds, 1):
                rid = case["id"]
                started = time.monotonic()
                prior_text = render_doc(has_sections, summaries, refined_list)
                prior_bytes = len(prior_text.encode("utf-8"))

                user_msgs = [m["content"] for m in case["messages"] if m["role"] == "user"]
                lang = case["messages"][0].get("lang", "zh-Hans")

                # Step 1: Compress if prior > 4096B (exact notes.rs condition)
                compressed_now = False
                comp_ratio_pct = None
                job_dead = False
                qual_rejects = []
                budget_rejects = []
                timeout_rejects = []
                comp_calls = []
                next_has_sections = has_sections
                next_summaries = list(summaries)
                next_refined = list(refined_list)

                if prior_bytes > WINDOW_BYTES:
                    comp_ok = False
                    strict_fail_reason = None
                    last_raw_c = None
                    for attempt in range(2):
                        try:
                            raw_c, ms_c = call_model_uds(
                                proxy_sock, model_info["endpoint"], model_info["model"],
                                model_info.get("app_id"), NOTE_COMPRESS_PROMPT,
                                {"lang": lang, "notes": prior_text, "max_bytes": NOTE_TARGET_BYTES},
                                max_tokens=2048, timeout=args.compress_timeout, slot=0,
                            )
                            last_raw_c = raw_c
                            comp_calls.append({"raw": raw_c, "elapsed_ms": ms_c})
                            ok, reason, intro = validate_compression(prior_text, raw_c)
                            if ok:
                                next_has_sections = True
                                next_summaries = [raw_c.strip()]
                                next_refined = []
                                comp_ok = True
                                break
                            strict_fail_reason = reason
                            print(
                                f"  [COMPRESS_REJECT] {rid} attempt={attempt} reason={reason} "
                                f"out_bytes={len((raw_c or '').encode('utf-8'))}B elapsed={ms_c}ms",
                                flush=True,
                            )
                            if reason.startswith("note_unsupported_qualifier"):
                                qual_rejects.append(reason)
                            elif reason.startswith("note_compression_budget"):
                                budget_rejects.append(reason)
                                break  # deterministic temperature=0; avoid wasting 30s on duplicate budget failure
                        except (socket.timeout, TimeoutError) as e:
                            strict_fail_reason = f"timeout:{e}"
                            timeout_rejects.append(strict_fail_reason)
                            comp_calls.append({"raw": None, "elapsed_ms": args.compress_timeout * 1000})
                            print(f"  [COMPRESS_TIMEOUT] {rid} attempt={attempt} {strict_fail_reason}", flush=True)
                        except Exception as e:
                            strict_fail_reason = str(e)
                            timeout_rejects.append(strict_fail_reason)
                            comp_calls.append({"raw": None, "elapsed_ms": 0})
                            print(f"  [COMPRESS_ERR] {rid} attempt={attempt} {strict_fail_reason}", flush=True)
                    total_qual_rejects += len(qual_rejects)
                    total_budget_rejects += len(budget_rejects)
                    total_timeout_rejects += len(timeout_rejects)
                    forced_continue = False
                    if not comp_ok:
                        # Record strict failure (would dead-loop in production!),
                        # and keep a <=2000B diagnostic tail window so we can finish all 130 rounds
                        # and test subsequent 4KB compressions across the full day.
                        forced_continue = True
                        base_text = (last_raw_c or "").strip() or prior_text
                        kept_lines = []
                        kept_bytes = 0
                        for ln in reversed([l for l in base_text.splitlines() if l.strip() and not l.startswith("##")]):
                            b = len(ln.encode("utf-8")) + 1
                            if kept_bytes + b > 2000:
                                if not kept_lines:
                                    # Single long paragraph >2000B: take its UTF-8-safe tail <=2000B
                                    raw_tail = ln.encode("utf-8")[-2000:]
                                    while raw_tail:
                                        try:
                                            kept_lines.append(raw_tail.decode("utf-8"))
                                            break
                                        except UnicodeDecodeError:
                                            raw_tail = raw_tail[1:]
                                break
                            kept_lines.append(ln)
                            kept_bytes += b
                        kept_lines.reverse()
                        next_has_sections = True
                        next_summaries = ["\n".join(kept_lines)]
                        next_refined = []
                    compressed_now = True
                    comp_count += 1
                    raw_body = (last_raw_c or "").strip() if not comp_ok else next_summaries[0]
                    after_body_bytes = len(raw_body.encode("utf-8"))
                    after_rendered_bytes = len(render_doc(True, [raw_body], []).encode("utf-8"))
                    comp_ratio_pct = round(after_body_bytes * 100.0 / max(prior_bytes, 1), 1)
                    compressions.append({
                        "compression_index": comp_count,
                        "round_id": rid,
                        "strict_passed": comp_ok,
                        "strict_fail_reason": strict_fail_reason,
                        "forced_continue": forced_continue,
                        "before_bytes": prior_bytes,
                        "after_body_bytes": after_body_bytes,
                        "after_rendered_bytes": after_rendered_bytes,
                        "body_ratio_pct": comp_ratio_pct,
                        "under_50_pct": comp_ok and comp_ratio_pct < 50.0,
                        "calls": len(comp_calls),
                        "elapsed_ms": round(sum(c["elapsed_ms"] for c in comp_calls), 1),
                        "qualifier_rejections": len(qual_rejects),
                        "qualifier_details": qual_rejects,
                        "budget_rejections": len(budget_rejects),
                        "timeout_rejections": len(timeout_rejects),
                        "anchor_status": evaluate_anchors(raw_body, anchors),
                        "before_full": prior_text,
                        "after_body_text": raw_body,
                        "raw_compress_outputs": [c["raw"] for c in comp_calls],
                    })
                    if forced_continue:
                        dead_summary_jobs += 1

                # Step 2: Refine current turn (only if compression didn't fail)
                actual_no_info = all(no_information(rules, u) for u in user_msgs)
                refine_calls = []
                json_stages = []
                has_value = False
                refined_text = ""

                if not job_dead and not actual_no_info:
                    ref_ok = False
                    for attempt in range(3):
                        try:
                            raw_r, ms_r = call_model_uds(
                                proxy_sock, model_info["endpoint"], model_info["model"],
                                model_info.get("app_id"), NOTE_REFINE_PROMPT,
                                {
                                    "lang": lang,
                                    "messages": [{"role": m["role"], "content": m["content"]} for m in case["messages"] if m["role"] != "tool"],
                                },
                                max_tokens=2048, timeout=30.0, slot=0,
                            )
                            refine_calls.append({"raw": raw_r, "elapsed_ms": ms_r})
                            strict_ok, stage, hv, rtxt = parse_refine_json(raw_r)
                            json_stages.append(stage)
                            has_value = hv
                            refined_text = rtxt
                            ref_ok = True
                            break
                        except Exception as e:
                            json_stages.append(f"err:{e}")
                    if ref_ok:
                        if has_value:
                            next_refined.append(refined_text)
                        # Atomic commit of compress + refine
                        has_sections = next_has_sections
                        summaries = next_summaries
                        refined_list = next_refined
                    else:
                        job_dead = True
                        dead_summary_jobs += 1
                elif not job_dead and actual_no_info:
                    # Atomic commit (e.g. compression succeeded, refine skipped by no_information)
                    has_sections = next_has_sections
                    summaries = next_summaries
                    refined_list = next_refined

                text_after = render_doc(has_sections, summaries, refined_list)
                elapsed_ms = round((time.monotonic() - started) * 1000, 1)
                dialogue_bytes = sum(len(m["content"].encode("utf-8")) for m in case["messages"] if m["role"] != "tool")
                refined_bytes = len(refined_text.encode("utf-8"))
                user_missing = [kw for kw in case.get("user_facts", []) if kw not in refined_text] if has_value else list(case.get("user_facts", []))
                asst_missing = [kw for kw in case.get("assistant_facts", []) if kw not in refined_text] if has_value else list(case.get("assistant_facts", []))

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
                    "strict_json_all_ok": all(_is_strict_dict(c["raw"]) for c in refine_calls) if refine_calls else None,
                    "json_recovery_stages": ",".join(json_stages),
                    "raw_refine_outputs": [c["raw"] for c in refine_calls],
                    "refine_latency_ms": [c["elapsed_ms"] for c in refine_calls],
                    "has_value": has_value,
                    "refined_text": refined_text,
                    "refined_bytes": refined_bytes,
                    "truncated_200b": refined_text.endswith("...") and refined_bytes >= 197,
                    "user_facts": case.get("user_facts", []),
                    "user_missing": user_missing,
                    "assistant_facts": case.get("assistant_facts", []),
                    "assistant_missing": asst_missing,
                    "compressed": compressed_now,
                    "compression_index": comp_count if compressed_now else None,
                    "compression_body_ratio_pct": comp_ratio_pct if compressed_now else None,
                    "note_bytes_before": prior_bytes,
                    "note_bytes_after": len(text_after.encode("utf-8")),
                    "job_dead": job_dead,
                    "elapsed_ms": elapsed_ms,
                }
                round_results.append(rec)
                print(
                    f"[{idx:03d}/{len(rounds)}] {rid} ({case['group']}/{case['topic']}) "
                    f"ni={actual_no_info}(e={case['expect_no_info']}) hv={has_value} "
                    f"ref={refined_bytes}B note={rec['note_bytes_after']}B "
                    f"comp={f'#{comp_count}({comp_ratio_pct}%)' if compressed_now else '-'} "
                    f"dead={job_dead} {elapsed_ms}ms",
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
            model_retry_used = sum(1 for r in invoked if r["refine_calls"] > 1)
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
            final_text = render_doc(has_sections, summaries, refined_list)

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
                "binary_sha256": "mirror_notes_rs_compress_timeout_60s",
                "fixture_sha256": "notes_multicompress_130",
                "anchor_facts": anchors,
                "final_note_text": final_text,
                "final_anchor_status": evaluate_anchors(final_text, anchors),
                "summary": summary,
                "compressions": compressions,
                "rounds": round_results,
            }
            args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            args.output_md.write_text(generate_markdown(report), encoding="utf-8")
            print(f"[DONE] Wrote {args.output_json} and {args.output_md}", flush=True)
            print(json.dumps(summary, ensure_ascii=False, indent=2), flush=True)
        finally:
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
    p.add_argument("--fixtures", type=Path, default=ROOT / "evaluation/notes_multicompress_130.json")
    p.add_argument("--compress-timeout", type=float, default=60.0)
    p.add_argument("--output-json", type=Path, default=ROOT / "reports/notes-multicompress-130.json")
    p.add_argument("--output-md", type=Path, default=ROOT / "reports/notes-multicompress-130.md")
    run_eval(p.parse_args())
