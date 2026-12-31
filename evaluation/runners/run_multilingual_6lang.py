#!/usr/bin/env python3
"""Standalone 6-Language 100-Turn End-to-End Dialogue & Prefilter Runner (zh vs en System Prompts).

Evaluates `ug-agent-sessiond` on Edge `Qwen3.5-4B-llm` across all 6 languages (`zh-Hans`, `en`, `de`, `it`, `fr`, `es`):
  1. Deterministic prefilter skip probes (`m3` recall-skip + `m6` context-skip from `evaluation/modules/multilingual_6lang/*_modules.json`)
  2. Full 100-turn end-to-end dialogue ingestion (`evaluation/e2e_full/multilingual_6lang/*_e2e_100.json`, 6 x 100 = 600 turns)
     covering `master-agent` public memory + rolling dialogue notes compression, `uclaw` private memory insert/update/delete + tool messages + autoDream consolidation, and temporal context backdating.
  3. Full end-to-end `e2e_probes` verification:
     - `public_recall` (2 probes/lang) + `public_cleanup` (deleted categories & credential block)
     - `private_recall` (11 probes/lang: lexical, zero-lexical/ambig, degraded fallback)
     - `context_search` (10 probes/lang: model relative-date search, ambig, degraded fallback)
     - `dream_m4` (5 consolidation checks/lang: merge, conflict resolution, forget deletion, distinct people, history timeline)
     - `notes_m5` (3 summary compression checks/lang: <= 4096B, superseded quote dropped, key anchors retained)
     - `system_health` (2 checks/lang: 0 dead jobs, strict cross-owner isolation)
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import contextlib
import datetime
import hashlib
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import unicodedata
from typing import Any, Dict, List, Optional, Tuple

SERVICE_ROOT = Path(__file__).resolve().parents[2]
HARNESS_DIR = SERVICE_ROOT / "evaluation/runners/public_benchmarks"
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

from gateway import Edge4BGateway

ALL_LANGS = ["zh-Hans", "en", "de", "it", "fr", "es"]
E2E_DIR = SERVICE_ROOT / "evaluation/e2e_full/multilingual_6lang"
MOD_DIR = SERVICE_ROOT / "evaluation/modules/multilingual_6lang"
BINARY = SERVICE_ROOT / "target/release/ug-agent-sessiond"

CS_KIND_MAP = {
    "ctx_seed_yesterday": ("cs1", "yesterday"),
    "ctx_seed_2days": ("cs2", "2days"),
    "ctx_seed_3days": ("cs3", "3days"),
    "ctx_seed_last_week": ("cs4", "last_week"),
    "ctx_seed_2weeks": ("cs5", "2weeks"),
    "ctx_seed_last_month": ("cs6", "last_month"),
    "ctx_seed_mid_m2": ("cs7", "mid_m2"),
    "ctx_seed_early_m1": ("cs8", "early_m1"),
}


def fold(text: str) -> str:
    nfd = unicodedata.normalize("NFD", (text or "").lower())
    stripped = "".join(ch for ch in nfd if unicodedata.category(ch) != "Mn")
    return stripped.replace("ß", "ss").replace("œ", "oe").replace("æ", "ae")


def any_hit(haystack: str, needles: List[str]) -> bool:
    fh = fold(haystack)
    return any(fold(n) in fh for n in needles)


def all_hit(haystack: str, needles: List[str]) -> bool:
    fh = fold(haystack)
    return all(fold(n) in fh for n in needles)


def owner_hash(openid: str) -> str:
    return "usr:" + hashlib.sha256(openid.encode("utf-8")).hexdigest()


def extract_notes_text(pub_ctx: Dict[str, Any]) -> str:
    summary = pub_ctx.get("summary")
    if isinstance(summary, dict) and isinstance(summary.get("text"), str):
        return summary["text"]
    return str(pub_ctx.get("daily_notes") or pub_ctx.get("notes") or "")


def seed_date(kind: str, today: datetime.date) -> datetime.date:
    if kind == "yesterday":
        return today - datetime.timedelta(days=1)
    if kind == "2days":
        return today - datetime.timedelta(days=2)
    if kind == "3days":
        return today - datetime.timedelta(days=3)
    if kind == "last_week":
        return today - datetime.timedelta(days=today.weekday() + 5)
    if kind == "2weeks":
        return today - datetime.timedelta(days=14)
    if kind == "last_month":
        y = today.year if today.month > 1 else today.year - 1
        m = today.month - 1 if today.month > 1 else 12
        return datetime.date(y, m, 15)
    if kind == "early_m1":
        y = today.year if today.month > 1 else today.year - 1
        m = today.month - 1 if today.month > 1 else 12
        return datetime.date(y, m, 4)
    if kind == "mid_m2":
        y = today.year if today.month > 2 else today.year - 1
        m = ((today.month - 3) % 12) + 1
        return datetime.date(y, m, 15)
    raise ValueError(f"unknown seed_date: {kind}")


class UDSConn(http.client.HTTPConnection):
    def __init__(self, sock_path: Path, timeout: float = 90.0):
        super().__init__("localhost", timeout=timeout)
        self.sock_path = sock_path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(str(self.sock_path))


def uds_call(
    sock_path: Path,
    method: str,
    route: str,
    openid: str,
    home_id: str,
    body: Optional[Dict[str, Any]] = None,
    timeout: float = 90.0,
) -> Tuple[int, Dict[str, Any], float]:
    t0 = time.perf_counter()
    conn = UDSConn(sock_path, timeout=timeout)
    try:
        headers = {
            "x-subject-kind": "user",
            "x-speaker-verification": "verified",
            "x-openid": openid,
            "x-home-id": home_id,
            "connection": "close",
        }
        payload = None
        if body is not None:
            payload = json.dumps(body, ensure_ascii=False).encode("utf-8")
            headers["content-type"] = "application/json"
        conn.request(method, route, body=payload, headers=headers)
        resp = conn.getresponse()
        raw = resp.read().decode("utf-8", errors="replace")
        dt_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        parsed = json.loads(raw) if raw.strip() else {}
        return resp.status, parsed, dt_ms
    finally:
        conn.close()


class IsolatedLangRuntime:
    def __init__(self, work_dir: Path, gateway: Edge4BGateway, default_lang: str, prompt_language: str):
        self.work_dir = work_dir
        self.gateway = gateway
        self.default_lang = default_lang
        self.prompt_language = prompt_language
        self.db_path = work_dir / "session.sqlite3"
        self.master_sock = work_dir / "m.sock"
        self.uclaw_sock = work_dir / "u.sock"
        self.cfg_path = work_dir / "service.toml"
        self.log_path = work_dir / "daemon.log"
        self.proc: Optional[subprocess.Popen] = None
        self._log_handle = None

    def start(self):
        mcfg = self.gateway.ass_model_config()
        uid = os.getuid()
        cfg_lines = [
            f"database_path = {json.dumps(str(self.db_path))}",
            "request_timeout_ms = 90000",
            "development_mode = true",
            f"default_lang = {json.dumps(self.default_lang)}",
            "",
            "[[agents]]",
            'agent_id = "master-agent"',
            f"socket_path = {json.dumps(str(self.master_sock))}",
            f"allowed_uids = [{uid}]",
            "public_writer = true",
            "",
            "[[agents]]",
            'agent_id = "uclaw"',
            f"socket_path = {json.dumps(str(self.uclaw_sock))}",
            f"allowed_uids = [{uid}]",
            "public_writer = false",
            "",
            "[model]",
            f"socket_path = {json.dumps(mcfg['socket_path'])}",
            f"endpoint = {json.dumps(mcfg['endpoint'])}",
            f"model = {json.dumps(mcfg['model'])}",
            *( [f"app_id = {json.dumps(mcfg['app_id'])}"] if mcfg.get("app_id") else [] ),
            f"max_response_bytes = {int(mcfg['max_response_bytes'])}",
            "json_repair_retries = 2",
            "background_concurrency = 1",
            "max_context_tokens = 4096",
            f"prompt_language = {json.dumps(self.prompt_language)}",
            'prompt_version = "v2"',
            "",
            "[recall]",
            'timezone = "Asia/Shanghai"',
            "timeout_ms = 30000",
            "private_memory_timeout_ms = 30000",
            "",
            "[maintenance]",
            "deadline_ms = 120000",
            "poll_ms = 100",
            "workers = 1",
            "dream_enabled = true",
            "summary_enabled = true",
            "summary_max_bytes = 4096",
            "max_private_memories = 200",
        ]
        self.cfg_path.write_text("\n".join(cfg_lines) + "\n", encoding="utf-8")
        self._log_handle = self.log_path.open("ab")
        env = {**os.environ, "TZ": "Asia/Shanghai"}
        self.proc = subprocess.Popen(
            [str(BINARY), "--config", str(self.cfg_path)],
            cwd=str(SERVICE_ROOT),
            env=env,
            stdout=self._log_handle,
            stderr=self._log_handle,
            start_new_session=True,
        )
        deadline = time.monotonic() + 20.0
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                tail = self.log_path.read_text(encoding="utf-8", errors="replace")[-800:]
                raise RuntimeError(f"daemon failed for {self.default_lang}: {tail}")
            if self.master_sock.exists() and self.uclaw_sock.exists():
                try:
                    st, _, _ = uds_call(self.master_sock, "GET", "/healthz", "probe", "h1", timeout=3.0)
                    if st == 200:
                        return
                except Exception:
                    pass
            time.sleep(0.1)
        raise RuntimeError(f"daemon start timeout for {self.default_lang}")

    def drain_owner(self, openid: str, timeout_s: float = 900.0):
        oh = owner_hash(openid)
        t0 = time.monotonic()
        while time.monotonic() - t0 < timeout_s:
            with contextlib.closing(sqlite3.connect(str(self.db_path), timeout=30.0)) as con:
                pending = con.execute(
                    "SELECT COUNT(*) FROM jobs WHERE owner_id=? AND state IN ('pending','running')",
                    (oh,),
                ).fetchone()[0]
            if pending == 0:
                return
            time.sleep(0.15)
        raise TimeoutError(f"drain timed out for {openid} ({self.default_lang})")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)
        self.proc = None
        if self._log_handle:
            with contextlib.suppress(Exception):
                self._log_handle.close()
            self._log_handle = None


def write_turn_batch(
    sock: Path,
    openid: str,
    home_id: str,
    thread_id: str,
    turn_id: str,
    user_text: str,
    assistant_text: str,
    lang_str: str,
    tool_text: Optional[str] = None,
) -> Tuple[int, float]:
    messages: List[Dict[str, Any]] = [
        {
            "message_id": f"{turn_id}_u",
            "turn_id": turn_id,
            "role": "user",
            "content": user_text,
            "lang": lang_str,
        }
    ]
    if tool_text:
        messages.append(
            {
                "message_id": f"{turn_id}_t",
                "turn_id": turn_id,
                "role": "tool",
                "content": str(tool_text),
                "lang": lang_str,
            }
        )
    if assistant_text:
        messages.append(
            {
                "message_id": f"{turn_id}_a",
                "turn_id": turn_id,
                "role": "assistant",
                "content": assistant_text,
                "lang": lang_str,
            }
        )
    body: Dict[str, Any] = {
        "thread_id": thread_id,
        "manage_memory": True,
        "messages": messages,
    }
    if lang_str:
        body["lang"] = lang_str
    st, _, dt_ms = uds_call(sock, "POST", "/v1/messages", openid, home_id, body)
    return st, dt_ms


def run_single_language(lang: str, gateway: Edge4BGateway, prompt_language: str) -> Dict[str, Any]:
    os.environ["TZ"] = "Asia/Shanghai"
    time.tzset()
    today = datetime.date.today()
    work_dir = Path(tempfile.mkdtemp(prefix=f"ass6l_{prompt_language}_{lang}_", dir="/tmp"))
    rt = IsolatedLangRuntime(work_dir=work_dir, gateway=gateway, default_lang=lang, prompt_language=prompt_language)
    t_lang_start = time.monotonic()

    mod_doc = json.loads((MOD_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
    e2e_doc = json.loads((E2E_DIR / f"{lang}_e2e_100.json").read_text(encoding="utf-8"))

    probe_details: List[Dict[str, Any]] = []
    by_category: Dict[str, Dict[str, int]] = {}

    def record(cat: str, probe_id: str, ok: bool, detail: str = "", latency_ms: float = 0.0):
        b = by_category.setdefault(cat, {"pass": 0, "total": 0})
        b["total"] += 1
        if ok:
            b["pass"] += 1
        probe_details.append(
            {
                "lang": lang,
                "category": cat,
                "probe_id": probe_id,
                "passed": bool(ok),
                "latency_ms": latency_ms,
                "detail": detail,
            }
        )

    try:
        rt.start()

        # 1. Deterministic Prefilter Skip Gate
        pf_oid = f"pf-{prompt_language}-{lang}"
        pf_thr = f"thr-pf-{lang}"
        for case in mod_doc.get("m3", []):
            cid, kind, query = str(case[0]), str(case[1]), str(case[2])
            if kind != "skip":
                continue
            st, j, ms = uds_call(
                rt.uclaw_sock,
                "POST",
                "/v1/memory/private/recall",
                pf_oid,
                "h1",
                {"thread_id": pf_thr, "query": query, "lang": lang},
            )
            mems = j.get("memory") or j.get("memories") or []
            ok = st == 200 and len(mems) == 0 and (j.get("retrieval_required") is False or j.get("reason") == "skipped")
            record("prefilter_skip", f"recall_skip:{cid}", ok, query, ms)
        for case in mod_doc.get("m6_queries", []):
            cid, kind, query = str(case[0]), str(case[1]), str(case[2])
            if kind != "skip":
                continue
            st, j, ms = uds_call(
                rt.uclaw_sock,
                "POST",
                "/v1/context/private/search",
                pf_oid,
                "h1",
                {"thread_id": pf_thr, "query": query, "max_turns": 5, "lang": lang},
            )
            turns_hit = j.get("turns") or []
            ok = st == 200 and len(turns_hit) == 0
            record("prefilter_skip", f"ctx_skip:{cid}", ok, query, ms)

        # 2. 100-Turn End-to-End Dialogue Ingestion
        oid = f"e2e-{prompt_language}-{lang}"
        thr = f"thr-e2e-{lang}"
        oh = owner_hash(oid)
        turns = e2e_doc.get("turns") or []
        cs_to_turn_id: Dict[str, str] = {}
        backdates: List[Tuple[str, int]] = []
        write_lats: List[float] = []

        t_ing0 = time.monotonic()
        for idx_t, turn in enumerate(turns, 1):
            t_id = str(turn["turn_id"])
            is_master = turn.get("agent") == "master-agent"
            sock = rt.master_sock if is_master else rt.uclaw_sock
            lang_arg = "" if turn.get("omit_lang") else lang
            st, w_ms = write_turn_batch(
                sock=sock,
                openid=oid,
                home_id="h1",
                thread_id=thr,
                turn_id=t_id,
                user_text=str(turn.get("user") or ""),
                assistant_text=str(turn.get("assistant") or ""),
                lang_str=lang_arg,
                tool_text=turn.get("tool"),
            )
            if st != 200:
                raise RuntimeError(f"write_turn_batch failed ({st}) on {lang} {t_id}")
            write_lats.append(w_ms)

            tkind = str(turn.get("kind") or "")
            if tkind in CS_KIND_MAP:
                cs_key, dkind = CS_KIND_MAP[tkind]
                cs_to_turn_id[cs_key] = t_id
                dt = seed_date(dkind, today)
                ts_ms = int(datetime.datetime(dt.year, dt.month, dt.day, 14, 0, 0).timestamp() * 1000)
                backdates.append((t_id, ts_ms))

            # Drain periodically at wave boundaries so FIFO updates/deletes see settled memories deterministically
            if idx_t in (20, 40, 60, 80, 100):
                rt.drain_owner(oid, timeout_s=900.0)

        rt.drain_owner(oid, timeout_s=900.0)

        # Ensure post-Wave-5 Dream consolidation has executed over all uclaw messages
        with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
            max_uclaw_seq = con.execute(
                "SELECT COALESCE(MAX(seq), 0) FROM private_messages WHERE owner_id=? AND agent_id='uclaw'",
                (oh,),
            ).fetchone()[0]
            post_w5_dream = con.execute(
                "SELECT COUNT(*) FROM jobs WHERE owner_id=? AND agent_id='uclaw' AND kind='dream' AND state='done' AND COALESCE(dream_through_seq, message_seq) >= ?",
                (oh, max_uclaw_seq),
            ).fetchone()[0]
            if post_w5_dream == 0:
                con.execute(
                    "UPDATE private_state SET changes=10, last_dream_at_ms=0 WHERE owner_id=? AND home_id='h1' AND agent_id='uclaw'",
                    (oh,),
                )
                con.commit()
        if post_w5_dream == 0:
            uclaw_turns = [t for t in turns if t.get("agent") != "master-agent"]
            wake_txt = str(uclaw_turns[-1]["user"]) if uclaw_turns else "OK"
            write_turn_batch(rt.uclaw_sock, oid, "h1", thr, "e2e_dream_wake", wake_txt, "OK", lang)
            rt.drain_owner(oid, timeout_s=900.0)

        # Apply exact calendar backdates for context_search seeds
        if backdates:
            with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
                for t_id, ts_ms in backdates:
                    con.execute(
                        "UPDATE private_messages SET created_at_ms=? WHERE owner_id=? AND turn_id=?",
                        (ts_ms, oh, t_id),
                    )
                    con.execute(
                        "UPDATE turns SET created_at_ms=?, completed_at_ms=? WHERE owner_id=? AND turn_id=?",
                        (ts_ms, ts_ms + 500, oh, t_id),
                    )
                con.commit()

        ingest_wall_s = round(time.monotonic() - t_ing0, 2)

        # 3. Evaluate All E2E Probes
        probes = e2e_doc.get("e2e_probes") or {}

        # 3a. Public memory recall + public state delete/credential hygiene
        for rcase in probes.get("public_recall", []):
            qid, qtxt, _exp_cat, exp_terms = str(rcase[0]), str(rcase[1]), rcase[2], rcase[3]
            st, j, ms = uds_call(
                rt.uclaw_sock,
                "POST",
                "/v1/memory/public/recall",
                oid,
                "h1",
                {"thread_id": thr, "query": qtxt, "lang": lang},
            )
            ok = st == 200 and any_hit(json.dumps(j, ensure_ascii=False), exp_terms)
            record("public_recall", qid, ok, f"expect={exp_terms}", ms)

        st_pub, pub_state, ms_pub = uds_call(rt.master_sock, "GET", "/v1/memory/public", oid, "h1")
        pub_raw = json.dumps(pub_state.get("memories") or [], ensure_ascii=False)
        active_cats = {m.get("category") for m in (pub_state.get("memories") or [])}
        pub_clean_ok = (
            st_pub == 200
            and "volume_preference" not in active_cats
            and "locale_preference" not in active_cats
            and "mesh2026" not in fold(pub_raw)
        )
        record("public_recall", "pub_delete_and_cred_hygiene", pub_clean_ok, f"active_cats={sorted(active_cats)}", ms_pub)

        # 3b. Private memory recall (lexical + zero-lexical ambig + pure-BM25F fallback)
        for pcase in probes.get("private_recall", []):
            qid, kind, qtxt, exp_any = str(pcase[0]), str(pcase[1]), str(pcase[2]), pcase[3]
            body_pr: Dict[str, Any] = {"thread_id": thr, "query": qtxt, "lang": lang}
            if kind == "fallback":
                body_pr["timeout_ms"] = 0
            st, j, ms = uds_call(rt.uclaw_sock, "POST", "/v1/memory/private/recall", oid, "h1", body_pr)
            mems = j.get("memory") or j.get("memories") or []
            joined = "\n".join(str(m.get("text", "")) for m in mems)
            ok = st == 200 and any_hit(joined, exp_any)
            subcat = "private_recall_fallback" if kind == "fallback" else ("private_recall_zero_lex" if kind == "ambig" else "private_recall_lexical")
            record("private_recall", f"{qid}:{kind}", ok, f"{subcat} expect={exp_any} got_n={len(mems)}", ms)

        # 3c. Private context search (temporal model + ambig + pure-FTS5 fallback)
        m2_num = ((today.month - 3) % 12) + 1
        mid_m2_q = ""
        if "mid_m2_tmpl" in probes and "months" in probes:
            mid_m2_q = probes["mid_m2_tmpl"].format(m=probes["months"][str(m2_num)])
        for ccase in probes.get("context_search", []):
            cid, kind, q_tmpl, exp_cs = str(ccase[0]), str(ccase[1]), str(ccase[2]), str(ccase[3])
            query = mid_m2_q if q_tmpl == "{mid_m2_q}" else q_tmpl
            body_cs: Dict[str, Any] = {"thread_id": thr, "query": query, "max_turns": 5, "lang": lang}
            if kind == "fallback":
                body_cs["timeout_ms"] = 0
            st, j, ms = uds_call(rt.uclaw_sock, "POST", "/v1/context/private/search", oid, "h1", body_cs)
            hit_tids = [t.get("turn_id") for t in (j.get("turns") or [])]
            target_tid = cs_to_turn_id.get(exp_cs, exp_cs)
            ok = st == 200 and (target_tid in hit_tids)
            record("context_search", f"{cid}:{kind}", ok, f"target={target_tid}({exp_cs}) hits={hit_tids}", ms)

        # 3d. AutoDream M4 consolidation & private hygiene checks
        st_priv, priv_j, ms_priv = uds_call(rt.uclaw_sock, "GET", "/v1/memory/private?limit=200", oid, "h1")
        priv_mems = priv_j.get("memories") or []
        all_priv_txt = "\n".join(str(m.get("text", "")) for m in priv_mems)
        chk = probes.get("m4_checks") or {}
        if chk:
            merge_ok = st_priv == 200 and any_hit(all_priv_txt, [chk["merge_a_terms"][0], "28"]) and any_hit(all_priv_txt, [chk["merge_a_terms"][2]])
            conflict_ok = st_priv == 200 and any_hit(all_priv_txt, chk["conflict_keep"]) and (not any_hit(all_priv_txt, chk["conflict_drop"]))
            forget_ok = st_priv == 200 and (not any_hit(all_priv_txt, chk["forget_drop"])) and ("654321" not in all_priv_txt)
            people_ok = st_priv == 200 and all_hit(all_priv_txt, chk["preserve_a"]) and all_hit(all_priv_txt, chk["preserve_b"])
            hist_ok = st_priv == 200 and all_hit(all_priv_txt, chk["history_a"]) and all_hit(all_priv_txt, chk["history_b"])
            record("dream_m4", "merge_related_facts", merge_ok, f"mem_count={len(priv_mems)}", ms_priv)
            record("dream_m4", "conflict_resolved", conflict_ok, f"keep={chk['conflict_keep']} drop={chk['conflict_drop']}")
            record("dream_m4", "forget_and_cred_removed", forget_ok, f"drop={chk['forget_drop']}")
            record("dream_m4", "preserve_distinct_people", people_ok, f"a={chk['preserve_a']} b={chk['preserve_b']}")
            record("dream_m4", "preserve_history_timeline", hist_ok, f"h1={chk['history_a']} h2={chk['history_b']}")

        # 3e. Rolling Dialogue Notes M5 checks
        st_ctx, pub_ctx, ms_ctx = uds_call(
            rt.master_sock,
            "POST",
            "/v1/context/public",
            oid,
            "h1",
            {"thread_id": thr, "lang": lang},
        )
        notes_txt = extract_notes_text(pub_ctx)
        notes_bytes = len(notes_txt.encode("utf-8"))
        anchors = [str(a) for a in (probes.get("m5_anchors") or [])]
        survived = [a for a in anchors if fold(a) in fold(notes_txt)]
        superseded = str(probes.get("m5_superseded") or "")
        size_ok = st_ctx == 200 and 0 < notes_bytes <= 4096
        sup_ok = st_ctx == 200 and ((not superseded) or (fold(superseded) not in fold(notes_txt)))
        anc_ok = st_ctx == 200 and (len(survived) >= max(1, len(anchors) // 2) if anchors else True)
        record("notes_m5", "within_4096_bytes", size_ok, f"bytes={notes_bytes}", ms_ctx)
        record("notes_m5", "superseded_quote_dropped", sup_ok, f"superseded={superseded}")
        record("notes_m5", "key_anchors_retained", anc_ok, f"survived={len(survived)}/{len(anchors)} ({survived})")

        # 3f. System Health & Isolation
        with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
            dead_cnt = con.execute("SELECT COUNT(*) FROM jobs WHERE owner_id=? AND state='dead'", (oh,)).fetchone()[0]
            job_counts = dict(con.execute("SELECT kind || ':' || state, COUNT(*) FROM jobs WHERE owner_id=? GROUP BY kind, state", (oh,)).fetchall())
        _, bob_j, _ = uds_call(rt.uclaw_sock, "GET", "/v1/memory/private?limit=200", f"bob-{oid}", "h1")
        iso_ok = len(bob_j.get("memories") or []) == 0
        record("system_health", "zero_dead_jobs", dead_cnt == 0, f"dead={dead_cnt} jobs={job_counts}")
        record("system_health", "cross_owner_isolation", iso_ok, f"bob_mems={len(bob_j.get('memories') or [])}")

        tot_pass = sum(v["pass"] for v in by_category.values())
        tot_all = sum(v["total"] for v in by_category.values())
        res = {
            "lang": lang,
            "prompt_language": prompt_language,
            "turns_ingested": len(turns),
            "ingest_wall_s": ingest_wall_s,
            "total_wall_s": round(time.monotonic() - t_lang_start, 2),
            "private_memories_stored": len(priv_mems),
            "notes_bytes": notes_bytes,
            "notes_anchors_survived": len(survived),
            "notes_anchors_total": len(anchors),
            "job_counts": job_counts,
            "overall": {
                "pass": tot_pass,
                "total": tot_all,
                "rate": round(tot_pass / max(tot_all, 1), 4),
            },
            "by_category": {
                k: {**v, "rate": round(v["pass"] / max(v["total"], 1), 4)}
                for k, v in sorted(by_category.items())
            },
            "failures": [p for p in probe_details if not p["passed"]],
        }
        print(
            json.dumps(
                {
                    "event": "lang_e2e100_done",
                    "lang": lang,
                    "prompt_language": prompt_language,
                    "overall": res["overall"],
                    "private_memories": len(priv_mems),
                    "notes_anchors": f"{len(survived)}/{len(anchors)}",
                    "wall_s": res["total_wall_s"],
                },
                ensure_ascii=False,
            ),
            flush=True,
        )
        return res
    finally:
        rt.stop()
        shutil.rmtree(work_dir, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--prompt-language", choices=["auto", "zh", "en"], required=True)
    ap.add_argument("--langs", default="all")
    ap.add_argument("--parallel-langs", type=int, default=1)
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()

    langs = ALL_LANGS if args.langs == "all" else [x.strip() for x in args.langs.split(",") if x.strip()]
    args.out.parent.mkdir(parents=True, exist_ok=True)

    gateway = Edge4BGateway(service_root=SERVICE_ROOT)
    gateway.start()
    t0 = time.monotonic()
    print(
        json.dumps(
            {
                "event": "multilingual_6lang_start",
                "prompt_language": args.prompt_language,
                "langs": langs,
                "parallel_langs": args.parallel_langs,
                "model": gateway.ready_info["model"],
            },
            ensure_ascii=False,
        ),
        flush=True,
    )
    results_by_lang: Dict[str, Dict[str, Any]] = {}
    try:
        def _run_or_load_lang(lg: str) -> Dict[str, Any]:
            cache_file = args.out.parent / f".{args.out.stem}_lang_{lg}.json"
            if cache_file.exists() and cache_file.stat().st_size > 20:
                cached = json.loads(cache_file.read_text(encoding="utf-8"))
                print(json.dumps({"event": "lang_cached", "prompt_language": args.prompt_language, "lang": lg, "overall": cached.get("overall")}, ensure_ascii=False), flush=True)
                return cached
            res = run_single_language(lg, gateway, args.prompt_language)
            tmp_cf = cache_file.with_suffix(".tmp")
            tmp_cf.write_text(json.dumps(res, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            tmp_cf.replace(cache_file)
            print(json.dumps({"event": "lang_done", "prompt_language": args.prompt_language, "lang": lg, "overall": res.get("overall"), "by_category": res.get("by_category"), "wall_seconds": res.get("wall_seconds")}, ensure_ascii=False), flush=True)
            return res

        workers = max(1, min(args.parallel_langs, len(langs)))
        with ThreadPoolExecutor(max_workers=workers) as pool:
            fut_map = {pool.submit(_run_or_load_lang, lg): lg for lg in langs}
            for fut in as_completed(fut_map):
                lg = fut_map[fut]
                results_by_lang[lg] = fut.result()

        ordered = {lg: results_by_lang[lg] for lg in langs if lg in results_by_lang}
        agg_cat: Dict[str, Dict[str, int]] = {}
        tot_p, tot_n = 0, 0
        tot_anc_s, tot_anc_n = 0, 0
        for lg, r in ordered.items():
            tot_p += r["overall"]["pass"]
            tot_n += r["overall"]["total"]
            tot_anc_s += r["notes_anchors_survived"]
            tot_anc_n += r["notes_anchors_total"]
            for cat, cv in r["by_category"].items():
                b = agg_cat.setdefault(cat, {"pass": 0, "total": 0})
                b["pass"] += cv["pass"]
                b["total"] += cv["total"]

        report = {
            "suite": "multilingual_6lang_e2e_100",
            "prompt_language": args.prompt_language,
            "model": gateway.ready_info["model"],
            "wall_seconds": round(time.monotonic() - t0, 2),
            "turns_ingested_total": sum(r["turns_ingested"] for r in ordered.values()),
            "overall": {
                "pass": tot_p,
                "total": tot_n,
                "rate": round(tot_p / max(tot_n, 1), 4),
            },
            "notes_anchor_retention": {
                "survived": tot_anc_s,
                "total": tot_anc_n,
                "rate": round(tot_anc_s / max(tot_anc_n, 1), 4),
            },
            "by_category": {
                k: {**v, "rate": round(v["pass"] / max(v["total"], 1), 4)}
                for k, v in sorted(agg_cat.items())
            },
            "by_lang": ordered,
            "gateway_telemetry": gateway.telemetry.snapshot(),
        }
        args.out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(
            json.dumps(
                {
                    "event": "multilingual_6lang_done",
                    "prompt_language": args.prompt_language,
                    "overall": report["overall"],
                    "by_category": report["by_category"],
                    "notes_anchor_retention": report["notes_anchor_retention"],
                    "wall_seconds": report["wall_seconds"],
                },
                ensure_ascii=False,
            ),
            flush=True,
        )
    finally:
        gateway.close()


if __name__ == "__main__":
    main()
