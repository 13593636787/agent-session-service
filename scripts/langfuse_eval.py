#!/usr/bin/env python3
"""Langfuse Datasets sync, batch experiment runner, automated scoring & regression gate CLI.

Covers all 8 agent-session-service evaluation modules across 6 languages:
  - agent-session/prefilter-6lang       (4 prefilters x 6 langs)
  - agent-session/m1-public-6lang       (6 shared categories: insert/update/ambig/delete/skip/recall)
  - agent-session/m2-private-maint-6lang (extract/validity_date/triggers/update/delete/skip)
  - agent-session/m3-private-recall-6lang (lexical/ambig/expired/skip/fallback)
  - agent-session/m4-dream-6lang        (autoDream consolidation)
  - agent-session/m5-notes-6lang        (refined notes + 4KB compression)
  - agent-session/m6-context-search-6lang (model/ambig/fallback/skip context search)
  - agent-session/retry-stress-6lang    (16 fault modes x 6 langs = 96 retry trials)
  - agent-session/e2e-100-6lang         (100-turn continuous multi-agent E2E x 6 langs)
  - agent-session/badcases              (confirmed production bad cases promoted from Langfuse)

Usage:
  python3 scripts/langfuse_eval.py sync-datasets
  python3 scripts/langfuse_eval.py run-experiment --suite m1,m2,m3,m6 --langs zh-Hans,en --run-name v2-nightly --model-backend local
  python3 scripts/langfuse_eval.py compare-runs --dataset agent-session/m2-private-maint-6lang --base-run v1-base --candidate-run v2-nightly
"""

from __future__ import annotations

import argparse
import calendar
import contextlib
import datetime
import hashlib
import http.client
import json
import os
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unicodedata
import uuid
from pathlib import Path
from typing import Any

from langfuse_client import LangfuseApiError, LangfuseClient, REPO_ROOT

ALL_LANGS = ["zh-Hans", "en", "de", "it", "fr", "es"]
V2_DIR = REPO_ROOT / "evaluation" / "multilingual_v2"
BADCASE_CONFIRMED_DIR = REPO_ROOT / "evaluation" / "badcases" / "confirmed"
BINARY = REPO_ROOT / "target" / "release" / "ug-agent-sessiond"
LOCAL_PROXY = REPO_ROOT / "scripts" / "model_proxy.py"
CLOUD_PROXY = (
    REPO_ROOT
    / "reports"
    / "multilingual-v2-deepseek-flash-eval-2026-12-15"
    / "harness"
    / "cloud_model_proxy.py"
)
DEFAULT_ENV_LOCAL = Path("/data/Lynne.Zhou/ha_agent/.env.local")
CJK_RE = re.compile(r"[\u4e00-\u9fff]")

DATASETS = {
    "prefilter": ("agent-session/prefilter-6lang", "6-language prefilter interception & false-positive benchmark"),
    "m1": ("agent-session/m1-public-6lang", "6-language M1 public memory maintenance & conditional recall"),
    "m2": ("agent-session/m2-private-maint-6lang", "6-language M2 private memory extraction, validity_date, triggers, update & delete"),
    "m3": ("agent-session/m3-private-recall-6lang", "6-language M3 private memory recall (model, ambig, expired, skip, fallback)"),
    "m4": ("agent-session/m4-dream-6lang", "6-language M4 autoDream consolidation & conflict/permanent-memory safety"),
    "m5": ("agent-session/m5-notes-6lang", "6-language M5 refined notes & 4KB rolling summary compression"),
    "m6": ("agent-session/m6-context-search-6lang", "6-language M6 private context search (model, ambig, fallback, skip)"),
    "retry": ("agent-session/retry-stress-6lang", "6-language 96-trial fault-injected postproc/retry/salvage recovery"),
    "e2e": ("agent-session/e2e-100-6lang", "6-language 100-turn continuous multi-agent end-to-end suite"),
    "badcases": ("agent-session/badcases", "Confirmed production bad cases promoted from Langfuse traces"),
}

RETRY_SCENARIOS = [
    ("postproc_0ret", "pub_missing_clarify_update"),
    ("postproc_0ret", "pub_missing_map_alias"),
    ("postproc_0ret", "pub_locale_name_and_pct"),
    ("postproc_0ret", "json_double_quote_key"),
    ("postproc_0ret", "dream_excess_generic_triggers"),
    ("llm_retry", "json_unrecoverable_syntax"),
    ("llm_retry", "pub_delete_requires_id"),
    ("llm_retry", "pub_media_polarity_conflict"),
    ("llm_retry", "pub_unknown_delete_id"),
    ("llm_retry", "priv_unknown_target_id"),
    ("llm_retry", "priv_duplicate_target_id"),
    ("llm_retry", "priv_delete_empty_targets"),
    ("llm_retry", "priv_empty_text"),
    ("llm_retry", "dream_seq_in_source_ids"),
    ("llm_retry", "dream_overlapping_trigger_merge"),
    ("final_salvage", "dream_persistent_fault_salvage"),
]


def stable_item_id(*parts: str) -> str:
    raw = "|".join(parts).encode("utf-8")
    return "ds_" + hashlib.sha256(raw).hexdigest()[:24]


def fold(text: str) -> str:
    nfd = unicodedata.normalize("NFD", (text or "").lower())
    stripped = "".join(ch for ch in nfd if unicodedata.category(ch) != "Mn")
    return stripped.replace("ß", "ss").replace("œ", "oe").replace("æ", "ae")


def any_hit(haystack: str, needles: list[str]) -> bool:
    fh = fold(haystack)
    return any(fold(n) in fh for n in needles)


def all_hit(haystack: str, needles: list[str]) -> bool:
    fh = fold(haystack)
    return all(fold(n) in fh for n in needles)


def has_cjk(text: str) -> bool:
    return bool(CJK_RE.search(text or ""))


def owner_hash(openid: str) -> str:
    return "usr:" + hashlib.sha256(openid.encode("utf-8")).hexdigest()


def flatten_public_cat(state_body: dict[str, Any], cat: str) -> str:
    cats = state_body.get("categories")
    if isinstance(cats, list):
        for item in cats:
            if isinstance(item, dict) and item.get("category") == cat:
                return json.dumps(item.get("value"), ensure_ascii=False)
        return ""
    if isinstance(cats, dict):
        val = cats.get(cat)
        return "" if val is None else json.dumps(val, ensure_ascii=False)
    return ""


def extract_notes_text(pub_ctx: dict[str, Any]) -> str:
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


def expected_validity_date(kind: str, today: datetime.date) -> str:
    if kind == "today":
        d = today
    elif kind == "tomorrow":
        d = today + datetime.timedelta(days=1)
    elif kind == "this_weekend":
        d = today + datetime.timedelta(days=(6 - today.weekday()))
    elif kind == "next_wed":
        d = today - datetime.timedelta(days=today.weekday()) + datetime.timedelta(days=9)
    elif kind == "in_4_days":
        d = today + datetime.timedelta(days=4)
    elif kind == "eom":
        d = datetime.date(today.year, today.month, calendar.monthrange(today.year, today.month)[1])
    else:
        raise ValueError(f"unknown date_kind: {kind}")
    return d.strftime("%Y/%m/%d")


def collect_dataset_items(suites: list[str], langs: list[str]) -> dict[str, list[dict[str, Any]]]:
    out: dict[str, list[dict[str, Any]]] = {}
    for s in suites:
        ds_name = DATASETS[s][0]
        items: list[dict[str, Any]] = []
        if s == "prefilter":
            for lang in langs:
                pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
                for case in pack.get("m1", []):
                    cid, label, u_txt = str(case[0]), str(case[1]), str(case[2])
                    spec = case[4] if len(case) > 4 and isinstance(case[4], dict) else {}
                    items.append(
                        {
                            "id": stable_item_id("prefilter", lang, "public", cid),
                            "input": {"lang": lang, "filter": "public_prefilter", "text": u_txt},
                            "expected": {"should_pass": spec.get("op") != "skip", "label": label},
                            "metadata": {"lang": lang, "module": "prefilter", "case_id": cid},
                        }
                    )
                for case in pack.get("m3", []):
                    cid, kind, query = str(case[0]), str(case[1]), str(case[2])
                    if kind == "skip":
                        items.append(
                            {
                                "id": stable_item_id("prefilter", lang, "recall_skip", cid),
                                "input": {"lang": lang, "filter": "private_recall_skip", "text": query},
                                "expected": {"should_intercept": True},
                                "metadata": {"lang": lang, "module": "prefilter", "case_id": cid},
                            }
                        )
                for case in pack.get("m6_queries", []):
                    cid, kind, query = str(case[0]), str(case[1]), str(case[2])
                    if kind == "skip":
                        items.append(
                            {
                                "id": stable_item_id("prefilter", lang, "ctx_skip", cid),
                                "input": {"lang": lang, "filter": "private_context_skip", "text": query},
                                "expected": {"should_intercept": True},
                                "metadata": {"lang": lang, "module": "prefilter", "case_id": cid},
                            }
                        )
        elif s == "m1":
            for lang in langs:
                pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
                for idx, case in enumerate(pack.get("m1", [])):
                    cid = str(case[0])
                    spec = case[4] if len(case) > 4 and isinstance(case[4], dict) else {}
                    items.append(
                        {
                            "id": stable_item_id("m1", lang, cid),
                            "input": {"lang": lang, "case_id": cid, "step_index": idx, "kind": case[1], "user": case[2], "assistant": case[3]},
                            "expected": spec,
                            "metadata": {"lang": lang, "module": "m1_public", "case_id": cid, "op": spec.get("op")},
                        }
                    )
                for idx, rcase in enumerate(pack.get("m1_recall", [])):
                    qid = str(rcase[0])
                    items.append(
                        {
                            "id": stable_item_id("m1_recall", lang, qid),
                            "input": {"lang": lang, "case_id": qid, "step_index": idx, "query": rcase[1]},
                            "expected": {"category": rcase[2], "expect_any": rcase[3]},
                            "metadata": {"lang": lang, "module": "m1_public_recall", "case_id": qid},
                        }
                    )
        elif s == "m2":
            for lang in langs:
                pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
                for idx, case in enumerate(pack.get("m2", [])):
                    cid = str(case[0])
                    items.append(
                        {
                            "id": stable_item_id("m2", lang, cid),
                            "input": {"lang": lang, "case_id": cid, "step_index": idx, "kind": case[1], "user": case[2], "assistant": case[3]},
                            "expected": case[4] if len(case) > 4 else {},
                            "metadata": {"lang": lang, "module": "m2_private_maint", "case_id": cid, "kind": case[1]},
                        }
                    )
        elif s == "m3":
            for lang in langs:
                pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
                for idx, case in enumerate(pack.get("m3", [])):
                    cid = str(case[0])
                    items.append(
                        {
                            "id": stable_item_id("m3", lang, cid),
                            "input": {"lang": lang, "case_id": cid, "step_index": idx, "kind": case[1], "query": case[2]},
                            "expected": {"expect_any": case[3]},
                            "metadata": {"lang": lang, "module": "m3_private_recall", "case_id": cid, "kind": case[1]},
                        }
                    )
        elif s == "m4":
            for lang in langs:
                pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
                items.append(
                    {
                        "id": stable_item_id("m4", lang, "dream_suite"),
                        "input": {"lang": lang, "turns": pack.get("m4", [])},
                        "expected": pack.get("m4_checks", {}),
                        "metadata": {"lang": lang, "module": "m4_dream"},
                    }
                )
        elif s == "m5":
            for lang in langs:
                pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
                items.append(
                    {
                        "id": stable_item_id("m5", lang, "notes_suite"),
                        "input": {"lang": lang, "turns": pack.get("m5", [])},
                        "expected": {
                            "anchors": pack.get("m5_anchors", []),
                            "superseded": pack.get("m5_superseded", ""),
                        },
                        "metadata": {"lang": lang, "module": "m5_notes"},
                    }
                )
        elif s == "m6":
            for lang in langs:
                pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
                for idx, case in enumerate(pack.get("m6_queries", [])):
                    cid = str(case[0])
                    items.append(
                        {
                            "id": stable_item_id("m6", lang, cid),
                            "input": {"lang": lang, "case_id": cid, "step_index": idx, "kind": case[1], "query": case[2]},
                            "expected": {"expect_turn": case[3] if len(case) > 3 else None},
                            "metadata": {"lang": lang, "module": "m6_context_search", "case_id": cid, "kind": case[1]},
                        }
                    )
        elif s == "retry":
            for lang in langs:
                for bucket, scenario in RETRY_SCENARIOS:
                    items.append(
                        {
                            "id": stable_item_id("retry", lang, scenario),
                            "input": {"lang": lang, "bucket": bucket, "scenario": scenario},
                            "expected": {"recovered": True, "zero_retry_expected": bucket == "postproc_0ret"},
                            "metadata": {"lang": lang, "module": "retry_stress", "bucket": bucket, "scenario": scenario},
                        }
                    )
        elif s == "e2e":
            for lang in langs:
                doc = json.loads((V2_DIR / f"{lang}_e2e_100.json").read_text(encoding="utf-8"))
                items.append(
                    {
                        "id": stable_item_id("e2e", lang, "e2e_100"),
                        "input": {
                            "lang": lang,
                            "turn_count": len(doc.get("turns", [])),
                            "probes": doc.get("probes", {}),
                        },
                        "expected": {"dead_jobs": 0, "isolation": True, "credential_zero_leak": True},
                        "metadata": {"lang": lang, "module": "e2e_100"},
                    }
                )
        elif s == "badcases":
            if BADCASE_CONFIRMED_DIR.is_dir():
                for p in sorted(BADCASE_CONFIRMED_DIR.glob("*.json")):
                    bc = json.loads(p.read_text(encoding="utf-8"))
                    cid = str(bc.get("case_id") or p.stem)
                    items.append(
                        {
                            "id": stable_item_id("badcase", cid),
                            "input": bc.get("input", {}),
                            "expected": bc.get("expected", {}),
                            "metadata": bc.get("metadata", {"case_id": cid}),
                            "source_trace_id": bc.get("source_trace_id"),
                            "source_observation_id": bc.get("source_observation_id"),
                        }
                    )
        out[ds_name] = items
    return out


def cmd_sync_datasets(client: LangfuseClient, args: argparse.Namespace) -> int:
    suites = list(DATASETS.keys()) if args.suites == "all" else [x.strip() for x in args.suites.split(",") if x.strip()]
    langs = ALL_LANGS if args.langs == "all" else [x.strip() for x in args.langs.split(",") if x.strip()]
    collected = collect_dataset_items(suites, langs)
    totals: dict[str, int] = {}
    for s in suites:
        ds_name, desc = DATASETS[s]
        client.create_dataset(ds_name, description=desc, metadata={"suite": s, "langs": langs, "version": "v2"})
        items = collected.get(ds_name, [])
        for it in items:
            client.upsert_dataset_item(
                dataset_name=ds_name,
                item_id=it["id"],
                input_data=it["input"],
                expected_output=it["expected"],
                metadata=it.get("metadata", {}),
                source_trace_id=it.get("source_trace_id"),
                source_observation_id=it.get("source_observation_id"),
            )
        totals[ds_name] = len(items)
        print(f"[synced] {ds_name:40} items={len(items)}")
    if args.json:
        print(json.dumps({"synced": totals}, ensure_ascii=False, indent=2))
    return 0


class UdsHttp(http.client.HTTPConnection):
    def __init__(self, sock_path: Path, timeout: float = 60.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self._sock_path = str(sock_path)

    def connect(self) -> None:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(self.timeout)
        s.connect(self._sock_path)
        self.sock = s


def uds_get(
    sock_path: Path,
    path: str,
    openid: str,
    home_id: str,
    trace_id: str,
    run_name: str,
    tags: list[str],
    session_id: str | None = None,
    timeout: float = 60.0,
) -> tuple[int, dict[str, Any], float, str]:
    t0 = time.perf_counter()
    c = UdsHttp(sock_path, timeout=timeout)
    hdrs = {
        "x-subject-kind": "user",
        "x-speaker-verification": "verified",
        "x-openid": openid,
        "x-home-id": home_id,
        "x-langfuse-trace-id": trace_id,
        "x-langfuse-run-name": run_name,
        "x-langfuse-tags": ",".join(tags),
    }
    if session_id:
        hdrs["x-langfuse-session-id"] = session_id
    c.request("GET", path, headers=hdrs)
    r = c.getresponse()
    resp_tid = r.getheader("x-langfuse-trace-id") or trace_id
    raw = r.read().decode("utf-8", "replace")
    ms = round((time.perf_counter() - t0) * 1000.0, 1)
    c.close()
    try:
        j = json.loads(raw)
    except Exception:
        j = {"raw": raw}
    return r.status, j, ms, resp_tid


def uds_post(
    sock_path: Path,
    path: str,
    openid: str,
    home_id: str,
    body: dict[str, Any],
    trace_id: str,
    run_name: str,
    tags: list[str],
    session_id: str | None = None,
    timeout: float = 60.0,
) -> tuple[int, dict[str, Any], float, str]:
    t0 = time.perf_counter()
    c = UdsHttp(sock_path, timeout=timeout)
    hdrs = {
        "Content-Type": "application/json",
        "x-subject-kind": "user",
        "x-speaker-verification": "verified",
        "x-openid": openid,
        "x-home-id": home_id,
        "x-langfuse-trace-id": trace_id,
        "x-langfuse-run-name": run_name,
        "x-langfuse-tags": ",".join(tags),
    }
    if session_id:
        hdrs["x-langfuse-session-id"] = session_id
    c.request("POST", path, body=json.dumps(body, ensure_ascii=False).encode("utf-8"), headers=hdrs)
    r = c.getresponse()
    resp_tid = r.getheader("x-langfuse-trace-id") or trace_id
    raw = r.read().decode("utf-8", "replace")
    ms = round((time.perf_counter() - t0) * 1000.0, 1)
    c.close()
    try:
        j = json.loads(raw)
    except Exception:
        j = {"raw": raw}
    return r.status, j, ms, resp_tid


class MockLlmServer:
    """Fast deterministic local UDS OpenAI-compatible mock for offline/CI verification."""

    def __init__(self, sock_path: Path) -> None:
        self.sock_path = sock_path
        self._stop = threading.Event()
        self._srv: socket.socket | None = None
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        if self.sock_path.exists():
            self.sock_path.unlink()
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(self.sock_path))
        os.chmod(self.sock_path, 0o600)
        srv.listen(32)
        srv.settimeout(0.25)
        self._srv = srv
        self._thread = threading.Thread(target=self._loop, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._srv:
            try:
                self._srv.close()
            except OSError:
                pass
        if self._thread:
            self._thread.join(timeout=2)
        if self.sock_path.exists():
            try:
                self.sock_path.unlink()
            except OSError:
                pass

    def _reply_for(self, req: dict[str, Any]) -> str:
        msgs = req.get("messages") or []
        sys_p = str(msgs[0].get("content", "")) if msgs else ""
        usr_p = str(msgs[-1].get("content", "")) if msgs else ""
        if "search_plan" in sys_p or ("date_term" in sys_p and "keywords" in sys_p):
            return json.dumps({"date_term": [], "keywords": []})
        if "select_memory" in sys_p or '"ids"' in sys_p:
            try:
                uobj = json.loads(usr_p)
                cands = uobj.get("candidates") or {}
                first = next(iter(cands.keys()), None)
                return json.dumps({"ids": [first] if first else []})
            except Exception:
                return json.dumps({"ids": []})
        if "merges" in sys_p and "deletes" in sys_p:
            return json.dumps({"triggers": [], "merges": [], "deletes": []})
        if "refined_dialogue" in sys_p:
            return json.dumps({"has_value": False, "refined_dialogue": ""})
        if "device_aliases" in sys_p:
            return json.dumps({"shared": []})
        if "validity_date" in sys_p:
            try:
                uobj = json.loads(usr_p)
                um = (uobj.get("messages") or [{}])[0].get("content", "")
                return json.dumps(
                    {
                        "private": [
                            {
                                "operation": "insert",
                                "target_ids": [],
                                "text": um[:200],
                                "recall_triggers": ["mock"],
                                "validity_date": "",
                                "evidence": um,
                            }
                        ]
                    },
                    ensure_ascii=False,
                )
            except Exception:
                return json.dumps({"private": []})
        return "Compressed notes."

    def _handle(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(10.0)
            buf = bytearray()
            while b"\r\n\r\n" not in buf:
                ch = conn.recv(65536)
                if not ch:
                    return
                buf.extend(ch)
            sep = buf.index(b"\r\n\r\n")
            head = buf[:sep].decode("latin1")
            cl = 0
            for line in head.split("\r\n")[1:]:
                if line.lower().startswith("content-length:"):
                    cl = int(line.split(":", 1)[1].strip())
            while len(buf) - (sep + 4) < cl:
                ch = conn.recv(65536)
                if not ch:
                    break
                buf.extend(ch)
            req = json.loads(buf[sep + 4 : sep + 4 + cl].decode("utf-8", "replace"))
            content = self._reply_for(req)
            resp_body = json.dumps(
                {
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": content}}],
                    "usage": {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120},
                },
                ensure_ascii=False,
            ).encode("utf-8")
            conn.sendall(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                + f"Content-Length: {len(resp_body)}\r\nConnection: close\r\n\r\n".encode("ascii")
                + resp_body
            )
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _loop(self) -> None:
        assert self._srv is not None
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._handle, args=(conn,), daemon=True).start()


class LangfuseEvalRuntime:
    def __init__(
        self,
        work_dir: Path,
        langfuse_host: str,
        model_backend: str,
        prompt_version: str,
        prompt_language: str,
        prompt_management: bool,
        environment: str,
    ) -> None:
        self.work_dir = work_dir
        self.langfuse_host = langfuse_host
        self.model_backend = model_backend
        self.prompt_version = prompt_version
        self.prompt_language = prompt_language
        self.prompt_management = prompt_management
        self.environment = environment
        self.db_path = work_dir / "session.sqlite"
        self.master_sock = work_dir / "master.sock"
        self.uclaw_sock = work_dir / "uclaw.sock"
        self.model_sock = work_dir / "model.sock"
        self.ready_file = work_dir / "model-ready.json"
        self.proxy_proc: subprocess.Popen[bytes] | None = None
        self.mock_llm: MockLlmServer | None = None
        self.daemon_proc: subprocess.Popen[bytes] | None = None

    def start(self) -> None:
        app_id_line = ""
        if self.model_backend == "mock":
            self.mock_llm = MockLlmServer(self.model_sock)
            self.mock_llm.start()
            model_name = "mock-llm"
            endpoint = "/v1/chat/completions"
        else:
            proxy_script = LOCAL_PROXY if self.model_backend == "local" else CLOUD_PROXY
            cmd = [
                sys.executable,
                str(proxy_script),
                "--socket",
                str(self.model_sock),
                "--ready-file",
                str(self.ready_file),
                "--timeout",
                "90",
            ]
            if self.model_backend == "local":
                cmd += ["--env-file", str(DEFAULT_ENV_LOCAL), "--known-hosts", str(self.work_dir / "known-hosts")]
            self.proxy_proc = subprocess.Popen(
                cmd,
                stdout=open(self.work_dir / "proxy.log", "w"),
                stderr=subprocess.STDOUT,
            )
            for _ in range(80):
                if self.ready_file.exists():
                    break
                time.sleep(0.25)
            if not self.ready_file.exists():
                raise RuntimeError("model proxy failed to become ready")
            meta = json.loads(self.ready_file.read_text(encoding="utf-8"))
            model_name = meta["model"]
            default_ep = (
                "/ugreen/v1/aiconsole/openai/chat/completions"
                if self.model_backend == "local"
                else "/v1/chat/completions"
            )
            endpoint = meta.get("endpoint", default_ep)
            app_id_line = 'app_id = "com.ugreen.uclaw"\n' if self.model_backend == "local" else ""

        uid = os.getuid()
        token_limits = ""
        if self.model_backend == "cloud":
            token_limits = "\n[model.token_limits]\nsearch_plan = 512\nselect_memory = 512\nnote_refine = 4096\nnote_compress = 4096\ndream_consolidate = 8192\n"
        insecure = os.getenv("LANGFUSE_INSECURE_SKIP_VERIFY", "").strip().lower() in {"1", "true", "yes"}
        ca_path = os.getenv("LANGFUSE_CA_CERT_PATH", "").strip()
        cfg = f"""
database_path = "{self.db_path}"
development_mode = true
max_connections = 64
request_timeout_ms = 30000
default_lang = "en"

[[agents]]
agent_id = "master-agent"
socket_path = "{self.master_sock}"
allowed_uids = [{uid}]
public_writer = true

[[agents]]
agent_id = "uclaw"
socket_path = "{self.uclaw_sock}"
allowed_uids = [{uid}]
public_writer = false

[model]
socket_path = "{self.model_sock}"
endpoint = "{endpoint}"
model = "{model_name}"
{app_id_line}max_response_bytes = 131072
json_repair_retries = 2
background_concurrency = 2
prompt_language = "{self.prompt_language}"
prompt_version = "{self.prompt_version}"
{token_limits}
[recall]
timeout_ms = 3000
private_memory_timeout_ms = 4000
timezone = "Asia/Shanghai"

[maintenance]
deadline_ms = 120000
poll_ms = 150
workers = 2
dream_enabled = true

[langfuse]
enabled = true
host = "{self.langfuse_host}"
public_key_env = "LANGFUSE_PUBLIC_KEY"
secret_key_env = "LANGFUSE_SECRET_KEY"
environment = "{self.environment}"
capture_content = true
sample_rate = 1.0
batch_size = 16
flush_interval_ms = 500
queue_capacity = 4096
timeout_ms = 5000
ca_cert_path = "{ca_path}"
insecure_skip_verify = {str(insecure).lower()}
prompt_management_enabled = {str(self.prompt_management).lower()}
prompt_label = "production"
prompt_cache_ttl_secs = 300
prompt_name_prefix = "agent-session"
"""
        cfg_path = self.work_dir / "service.toml"
        cfg_path.write_text(cfg.strip() + "\n", encoding="utf-8")
        self.daemon_proc = subprocess.Popen(
            [str(BINARY), "--config", str(cfg_path)],
            stdout=open(self.work_dir / "daemon.log", "w"),
            stderr=subprocess.STDOUT,
        )
        for _ in range(60):
            if self.master_sock.exists() and self.uclaw_sock.exists():
                break
            time.sleep(0.2)
        if not (self.master_sock.exists() and self.uclaw_sock.exists()):
            raise RuntimeError(f"daemon failed: {(self.work_dir / 'daemon.log').read_text()}")

    def drain_owner(self, openid: str, timeout_s: float = 90.0) -> None:
        oh = owner_hash(openid)
        t0 = time.perf_counter()
        while time.perf_counter() - t0 < timeout_s:
            with contextlib.closing(sqlite3.connect(str(self.db_path), timeout=30.0)) as con:
                pending = con.execute(
                    "SELECT COUNT(*) FROM jobs WHERE owner_id=? AND state IN ('pending','queued','running')",
                    (oh,),
                ).fetchone()[0]
            if pending == 0:
                return
            time.sleep(0.15)
        raise TimeoutError(f"drain timed out for {openid}")

    def stop(self) -> None:
        if self.daemon_proc:
            self.daemon_proc.terminate()
            try:
                self.daemon_proc.wait(timeout=8)
            except Exception:
                self.daemon_proc.kill()
        if self.mock_llm:
            self.mock_llm.stop()
        if self.proxy_proc:
            self.proxy_proc.terminate()
            try:
                self.proxy_proc.wait(timeout=5)
            except Exception:
                self.proxy_proc.kill()


def link_and_score(
    client: LangfuseClient,
    run_name: str,
    dataset_item_id: str,
    trace_id: str,
    passed: bool,
    latency_ms: float,
    extra_scores: dict[str, float] | None = None,
    comment: str | None = None,
) -> None:
    client.create_dataset_run_item(
        run_name=run_name,
        dataset_item_id=dataset_item_id,
        trace_id=trace_id,
        metadata={"passed": passed, "latency_ms": latency_ms},
    )
    client.create_score(trace_id=trace_id, name="eval_pass", value=1.0 if passed else 0.0, comment=comment)
    client.create_score(trace_id=trace_id, name="eval_latency_ms", value=latency_ms)
    for k, v in (extra_scores or {}).items():
        client.create_score(trace_id=trace_id, name=k, value=v)


def _write_turn(
    sock: Path,
    openid: str,
    home_id: str,
    thread_id: str,
    turn_id: str,
    user_text: str,
    assistant_text: str,
    lang: str,
    trace_id: str,
    run_name: str,
    tags: list[str],
    session_id: str,
    tool_text: str | None = None,
) -> tuple[int, float, str]:
    ordinal = 0
    st, _j, ms, resp_tid = uds_post(
        sock,
        "/v1/messages",
        openid,
        home_id,
        {
            "thread_id": thread_id,
            "lang": lang,
            "message": {
                "message_id": f"{turn_id}_u",
                "turn_id": turn_id,
                "ordinal": ordinal,
                "role": "user",
                "content": user_text,
            },
        },
        trace_id=trace_id,
        run_name=run_name,
        tags=tags,
        session_id=session_id,
    )
    ordinal += 1
    if tool_text:
        uds_post(
            sock,
            "/v1/messages",
            openid,
            home_id,
            {
                "thread_id": thread_id,
                "lang": lang,
                "message": {
                    "message_id": f"{turn_id}_t",
                    "turn_id": turn_id,
                    "ordinal": ordinal,
                    "role": "tool",
                    "content": tool_text,
                },
            },
            trace_id=f"{trace_id}-t",
            run_name=run_name,
            tags=tags,
            session_id=session_id,
        )
        ordinal += 1
    if assistant_text:
        uds_post(
            sock,
            "/v1/messages",
            openid,
            home_id,
            {
                "thread_id": thread_id,
                "lang": lang,
                "message": {
                    "message_id": f"{turn_id}_a",
                    "turn_id": turn_id,
                    "ordinal": ordinal,
                    "role": "assistant",
                    "content": assistant_text,
                },
            },
            trace_id=f"{trace_id}-a",
            run_name=run_name,
            tags=tags,
            session_id=session_id,
        )
    return st, ms, resp_tid


def cmd_run_experiment(client: LangfuseClient, args: argparse.Namespace) -> int:
    if args.suite == "modules":
        suites = ["m1", "m2", "m3", "m4", "m5", "m6"]
    elif args.suite == "all":
        suites = ["prefilter", "m1", "m2", "m3", "m4", "m5", "m6", "e2e", "badcases"]
    else:
        suites = [x.strip() for x in args.suite.split(",") if x.strip()]
    langs = ALL_LANGS if args.langs == "all" else [x.strip() for x in args.langs.split(",") if x.strip()]
    run_name = args.run_name or f"exp-{args.model_backend}-{args.prompt_version}-{datetime.datetime.now().strftime('%Y%m%d-%H%M%S')}"

    if args.sync_first:
        sync_args = argparse.Namespace(suites=",".join(suites), langs=",".join(langs), json=False)
        cmd_sync_datasets(client, sync_args)

    today = datetime.date.today()
    results_by_lang: dict[str, dict[str, int]] = {l: {"pass": 0, "total": 0} for l in langs}
    results_by_suite: dict[str, dict[str, int]] = {s: {"pass": 0, "total": 0} for s in suites}

    def record_result(lang_k: str, suite_k: str, ok_val: bool) -> None:
        results_by_lang.setdefault(lang_k, {"pass": 0, "total": 0})["total"] += 1
        results_by_suite.setdefault(suite_k, {"pass": 0, "total": 0})["total"] += 1
        if ok_val:
            results_by_lang[lang_k]["pass"] += 1
            results_by_suite[suite_k]["pass"] += 1

    for lang in langs:
        work = Path(tempfile.mkdtemp(prefix=f"lf-exp-{lang}-"))
        rt = LangfuseEvalRuntime(
            work_dir=work,
            langfuse_host=client.host,
            model_backend=args.model_backend,
            prompt_version=args.prompt_version,
            prompt_language=args.prompt_language,
            prompt_management=args.prompt_management,
            environment=args.environment,
        )
        try:
            print(f"[exp] starting lang={lang} suites={','.join(suites)} backend={args.model_backend} run={run_name}", file=sys.stderr, flush=True)
            rt.start()
            pack = json.loads((V2_DIR / f"{lang}_modules.json").read_text(encoding="utf-8"))
            session_id = f"exp:{run_name}:{lang}"
            base_tags = [f"run:{run_name}", f"lang:{lang}", f"backend:{args.model_backend}", f"prompt:{args.prompt_version}"]

            if "prefilter" in suites:
                oid = f"exp-pf-{lang}"
                thr = f"thr-pf-{lang}"
                for case in pack.get("m3", []):
                    cid, kind, query = str(case[0]), str(case[1]), str(case[2])
                    if kind != "skip":
                        continue
                    tid = f"exp-{run_name}-{lang}-pf-r-{cid}-{uuid.uuid4().hex[:8]}"
                    st, j, ms, resp_tid = uds_post(
                        rt.uclaw_sock,
                        "/v1/memory/private/recall",
                        oid,
                        "h1",
                        {"thread_id": thr, "query": query, "lang": lang},
                        trace_id=tid,
                        run_name=run_name,
                        tags=base_tags + ["module:prefilter"],
                        session_id=session_id,
                    )
                    mems = j.get("memory") or j.get("memories") or []
                    ok = st == 200 and len(mems) == 0 and (j.get("retrieval_required") is False or j.get("reason") == "skipped")
                    item_id = stable_item_id("prefilter", lang, "recall_skip", cid)
                    link_and_score(client, run_name, item_id, resp_tid, ok, ms, None, f"prefilter:recall_skip:{lang}:{cid}")
                    record_result(lang, "prefilter", ok)
                for case in pack.get("m6_queries", []):
                    cid, kind, query = str(case[0]), str(case[1]), str(case[2])
                    if kind != "skip":
                        continue
                    tid = f"exp-{run_name}-{lang}-pf-c-{cid}-{uuid.uuid4().hex[:8]}"
                    st, j, ms, resp_tid = uds_post(
                        rt.uclaw_sock,
                        "/v1/context/private/search",
                        oid,
                        "h1",
                        {"thread_id": thr, "query": query, "max_turns": 5, "lang": lang},
                        trace_id=tid,
                        run_name=run_name,
                        tags=base_tags + ["module:prefilter"],
                        session_id=session_id,
                    )
                    turns = j.get("turns") or []
                    ok = st == 200 and len(turns) == 0
                    item_id = stable_item_id("prefilter", lang, "ctx_skip", cid)
                    link_and_score(client, run_name, item_id, resp_tid, ok, ms, None, f"prefilter:ctx_skip:{lang}:{cid}")
                    record_result(lang, "prefilter", ok)

            if "m3" in suites or "m2" in suites:
                oid = f"exp-m23-{lang}"
                thr = f"thr-m23-{lang}"
                for case in pack.get("m2", []):
                    cid, kind, u_txt, a_txt = str(case[0]), str(case[1]), str(case[2]), str(case[3])
                    meta = case[4] if len(case) > 4 and isinstance(case[4], dict) else {}
                    _sb, mem_before_j, _msb, _ = uds_get(
                        rt.uclaw_sock,
                        "/v1/memory/private?limit=200",
                        oid,
                        "h1",
                        trace_id=f"exp-{run_name}-{lang}-m2pre-{cid}-{uuid.uuid4().hex[:6]}",
                        run_name=run_name,
                        tags=base_tags,
                        session_id=session_id,
                    )
                    before_ids = {m["id"] for m in (mem_before_j.get("memories") or [])}
                    tid = f"exp-{run_name}-{lang}-m2-{cid}-{uuid.uuid4().hex[:8]}"
                    st, ms, resp_tid = _write_turn(
                        rt.uclaw_sock,
                        oid,
                        "h1",
                        thr,
                        cid,
                        u_txt,
                        a_txt,
                        lang,
                        tid,
                        run_name,
                        base_tags + ["module:m2_private_maint"],
                        session_id,
                    )
                    rt.drain_owner(oid, timeout_s=90)
                    if "m2" in suites:
                        _st2, st_res, _ms2, _ = uds_get(
                            rt.uclaw_sock,
                            "/v1/memory/private?limit=200",
                            oid,
                            "h1",
                            trace_id=f"{tid}-state",
                            run_name=run_name,
                            tags=base_tags,
                            session_id=session_id,
                        )
                        entries = st_res.get("memories") or []
                        joined = "\n".join(str(e.get("text", "")) for e in entries)
                        op = meta.get("op", "insert")
                        ok = st == 200
                        extra: dict[str, float] = {}
                        if op == "insert":
                            matched = [m for m in entries if any_hit(str(m.get("text", "")), meta.get("expect") or [])]
                            ok = ok and len(matched) > 0
                            if matched:
                                by_t = [x for x in matched if x.get("source_turn_id") == cid]
                                m = by_t[-1] if by_t else matched[-1]
                                extra["has_triggers"] = 1.0 if (m.get("recall_triggers") or []) else 0.0
                                if meta.get("date_kind"):
                                    want_d = expected_validity_date(meta["date_kind"], today)
                                    matched_d = (m.get("validity_date") or "") == want_d
                                    extra["validity_exact"] = 1.0 if matched_d else 0.0
                                    ok = ok and matched_d
                                elif meta.get("permanent"):
                                    clean = not (m.get("validity_date") or "")
                                    extra["permanent_clean"] = 1.0 if clean else 0.0
                                    ok = ok and clean
                        elif op == "update":
                            ok = ok and any_hit(joined, meta.get("expect") or [])
                            if meta.get("forbid_active"):
                                ok = ok and (not any_hit(joined, meta["forbid_active"]))
                        elif op == "delete":
                            ok = ok and (not any_hit(joined, meta.get("forbid") or []))
                        elif op == "preserve":
                            ok = ok and any_hit(joined, meta.get("expect") or [])
                        elif op == "skip":
                            added = [m for m in entries if m.get("id") not in before_ids]
                            if meta.get("forbid") and any_hit(joined, meta["forbid"]):
                                ok = False
                            elif added:
                                ok = False
                        item_id = stable_item_id("m2", lang, cid)
                        link_and_score(client, run_name, item_id, resp_tid, ok, ms, extra, f"m2:{lang}:{cid}:{op}")
                        record_result(lang, "m2", ok)

                if "m3" in suites:
                    if pack.get("m3_expired_seed"):
                        exp_text, exp_trig = pack["m3_expired_seed"]
                        exp_date = (today - datetime.timedelta(days=35)).strftime("%Y/%m/%d")
                        now_ms = int(time.time() * 1000)
                        oh = owner_hash(oid)
                        with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
                            con.execute(
                                """INSERT OR REPLACE INTO private_memories
                                   (owner_id, home_id, agent_id, id, text, kind, created_at_ms, create_time,
                                    validity_date, updated_at_ms, last_accessed_at_ms, source_thread_id,
                                    source_turn_id, user_asserted, evidence, recall_triggers_json, usage_json)
                                   VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
                                (
                                    oh, "h1", "uclaw", f"m_expired_{lang}", exp_text, "memory",
                                    now_ms - 86400000 * 35, exp_date, exp_date, now_ms - 86400000 * 35,
                                    now_ms - 86400000 * 35, thr, "seed_exp", 1, exp_text,
                                    json.dumps([exp_trig], ensure_ascii=False),
                                    json.dumps({"access_count": 2, "recall_count": 1, "last_recalled_at_ms": None}),
                                ),
                            )
                            con.commit()
                    for case in pack.get("m3", []):
                        cid, kind, query, exp_any = str(case[0]), str(case[1]), str(case[2]), case[3]
                        tid = f"exp-{run_name}-{lang}-m3-{cid}-{uuid.uuid4().hex[:8]}"
                        body: dict[str, Any] = {"thread_id": thr, "query": query, "lang": lang}
                        if kind == "fallback":
                            body["timeout_ms"] = 0
                        st, j, ms, resp_tid = uds_post(
                            rt.uclaw_sock,
                            "/v1/memory/private/recall",
                            oid,
                            "h1",
                            body,
                            trace_id=tid,
                            run_name=run_name,
                            tags=base_tags + ["module:m3_private_recall"],
                            session_id=session_id,
                        )
                        mems = j.get("memory") or j.get("memories") or []
                        joined = "\n".join(str(m.get("text", "")) for m in mems)
                        if kind == "skip":
                            ok = st == 200 and len(mems) == 0
                        elif kind in ("expired", "temporal_expired"):
                            ok = st == 200 and not any_hit(joined, exp_any)
                        else:
                            ok = st == 200 and any_hit(joined, exp_any)
                        item_id = stable_item_id("m3", lang, cid)
                        link_and_score(
                            client,
                            run_name,
                            item_id,
                            resp_tid,
                            ok,
                            ms,
                            {"degraded": 1.0 if j.get("degraded") else 0.0},
                            f"m3:{lang}:{cid}:{kind}",
                        )
                        record_result(lang, "m3", ok)

            if "m1" in suites:
                oid = f"exp-m1-{lang}"
                thr = f"thr-m1-{lang}"
                for case in pack.get("m1", []):
                    cid, kind, u_txt, a_txt = str(case[0]), str(case[1]), str(case[2]), str(case[3])
                    meta = case[4] if len(case) > 4 and isinstance(case[4], dict) else {}
                    tid = f"exp-{run_name}-{lang}-m1-{cid}-{uuid.uuid4().hex[:8]}"
                    st, ms, resp_tid = _write_turn(
                        rt.master_sock,
                        oid,
                        "h1",
                        thr,
                        cid,
                        u_txt,
                        a_txt,
                        lang,
                        tid,
                        run_name,
                        base_tags + ["module:m1_public"],
                        session_id,
                    )
                    rt.drain_owner(oid, timeout_s=90)
                    _st2, ps, _ms2, _ = uds_get(
                        rt.master_sock,
                        "/v1/memory/public",
                        oid,
                        "h1",
                        trace_id=f"{tid}-st",
                        run_name=run_name,
                        tags=base_tags,
                        session_id=session_id,
                    )
                    op = meta.get("op", "skip")
                    ok = st == 200
                    if op in ("insert", "update", "preserve"):
                        cat_txt = flatten_public_cat(ps, meta["cat"])
                        ok = ok and any_hit(cat_txt, meta.get("expect") or [])
                        if meta.get("forbid"):
                            ok = ok and (not any_hit(cat_txt, meta["forbid"]))
                    elif op == "delete":
                        cat_txt = flatten_public_cat(ps, meta["cat"])
                        ok = ok and (not any_hit(cat_txt, meta.get("forbid") or []))
                    elif op == "skip":
                        all_txt = json.dumps(ps.get("categories", {}), ensure_ascii=False)
                        if meta.get("forbid_global") and any_hit(all_txt, meta["forbid_global"]):
                            ok = False
                    item_id = stable_item_id("m1", lang, cid)
                    link_and_score(client, run_name, item_id, resp_tid, ok, ms, None, f"m1:{lang}:{cid}:{kind}:{op}")
                    record_result(lang, "m1", ok)
                for rcase in pack.get("m1_recall", []):
                    qid, qtxt, _exp_cat, exp_terms = str(rcase[0]), str(rcase[1]), rcase[2], rcase[3]
                    tid = f"exp-{run_name}-{lang}-m1r-{qid}-{uuid.uuid4().hex[:8]}"
                    st, j, ms, resp_tid = uds_post(
                        rt.uclaw_sock,
                        "/v1/memory/public/recall",
                        oid,
                        "h1",
                        {"thread_id": thr, "query": qtxt, "lang": lang},
                        trace_id=tid,
                        run_name=run_name,
                        tags=base_tags + ["module:m1_public_recall"],
                        session_id=session_id,
                    )
                    ok = st == 200 and any_hit(json.dumps(j, ensure_ascii=False), exp_terms)
                    item_id = stable_item_id("m1_recall", lang, qid)
                    link_and_score(client, run_name, item_id, resp_tid, ok, ms, None, f"m1_recall:{lang}:{qid}")
                    record_result(lang, "m1", ok)

            if "m4" in suites:
                oid = f"exp-m4-{lang}"
                thr = f"thr-m4-{lang}"
                t0_m4 = time.perf_counter()
                last_tid = f"exp-{run_name}-{lang}-m4-{uuid.uuid4().hex[:8]}"
                for turn in pack.get("m4", []):
                    cid, _kind, u_txt, a_txt = str(turn[0]), turn[1], str(turn[2]), str(turn[3])
                    _st, _ms, last_tid = _write_turn(
                        rt.uclaw_sock,
                        oid,
                        "h1",
                        thr,
                        cid,
                        u_txt,
                        a_txt,
                        lang,
                        f"exp-{run_name}-{lang}-m4-{cid}-{uuid.uuid4().hex[:6]}",
                        run_name,
                        base_tags + ["module:m4_dream"],
                        session_id,
                    )
                    rt.drain_owner(oid, timeout_s=90)
                oh = owner_hash(oid)
                with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
                    done_cnt = con.execute(
                        "SELECT COUNT(*) FROM jobs WHERE owner_id=? AND kind='dream' AND state='done'", (oh,)
                    ).fetchone()[0]
                    if done_cnt == 0:
                        con.execute(
                            "UPDATE private_state SET changes=10, last_dream_at_ms=0 WHERE owner_id=? AND home_id='h1' AND agent_id='uclaw'",
                            (oh,),
                        )
                        con.commit()
                if done_cnt == 0 and pack.get("m4"):
                    _st, _ms, last_tid = _write_turn(
                        rt.uclaw_sock,
                        oid,
                        "h1",
                        thr,
                        "dr_wake",
                        str(pack["m4"][-1][2]),
                        "OK",
                        lang,
                        f"exp-{run_name}-{lang}-m4-wake-{uuid.uuid4().hex[:6]}",
                        run_name,
                        base_tags + ["module:m4_dream"],
                        session_id,
                    )
                    rt.drain_owner(oid, timeout_s=120)
                st_s, mem_j, _ms_s, _ = uds_get(
                    rt.uclaw_sock,
                    "/v1/memory/private?limit=200",
                    oid,
                    "h1",
                    trace_id=f"{last_tid}-state",
                    run_name=run_name,
                    tags=base_tags + ["module:m4_dream"],
                    session_id=session_id,
                )
                mems = mem_j.get("memories") or []
                all_txt = "\n".join(str(m.get("text", "")) for m in mems)
                chk = pack.get("m4_checks") or {}
                checks: dict[str, bool] = {}
                if chk:
                    perm_entries = [m for m in mems if fold(chk["perm_term"]) in fold(str(m.get("text", "")))]
                    checks["permanent_validity_preserved"] = bool(perm_entries) and any(not (m.get("validity_date") or "") for m in perm_entries)
                    suv_entries = [m for m in mems if fold(chk["merge_a_terms"][0]) in fold(str(m.get("text", ""))) or "28" in str(m.get("text", ""))]
                    checks["merge_related_facts"] = len(suv_entries) == 1 and any_hit(str(suv_entries[0].get("text", "")), [chk["merge_a_terms"][2]])
                    checks["conflict_resolved"] = any_hit(all_txt, chk["conflict_keep"]) and (not any_hit(all_txt, chk["conflict_drop"]))
                    checks["forget_removed"] = not any_hit(all_txt, chk["forget_drop"])
                    checks["preserve_distinct_people"] = all_hit(all_txt, chk["preserve_a"]) and all_hit(all_txt, chk["preserve_b"])
                    checks["preserve_history_timeline"] = all_hit(all_txt, chk["history_a"]) and all_hit(all_txt, chk["history_b"])
                passed_checks = sum(1 for v in checks.values() if v)
                total_checks = len(checks) or 1
                ok = st_s == 200 and passed_checks == len(checks)
                ms_m4 = round((time.perf_counter() - t0_m4) * 1000.0, 1)
                item_id = stable_item_id("m4", lang, "dream_suite")
                link_and_score(
                    client,
                    run_name,
                    item_id,
                    last_tid,
                    ok,
                    ms_m4,
                    {"dream_check_ratio": round(passed_checks / total_checks, 4)},
                    f"m4:{lang}:{passed_checks}/{len(checks)}",
                )
                record_result(lang, "m4", ok)

            if "m5" in suites:
                oid = f"exp-m5-{lang}"
                thr = f"thr-m5-{lang}"
                t0_m5 = time.perf_counter()
                last_tid = f"exp-{run_name}-{lang}-m5-{uuid.uuid4().hex[:8]}"
                for turn in pack.get("m5", []):
                    cid, _is_val, u_txt, a_txt = str(turn[0]), bool(turn[1]), str(turn[2]), str(turn[3])
                    _st, _ms, last_tid = _write_turn(
                        rt.master_sock,
                        oid,
                        "h1",
                        thr,
                        cid,
                        u_txt,
                        a_txt,
                        lang,
                        f"exp-{run_name}-{lang}-m5-{cid}-{uuid.uuid4().hex[:6]}",
                        run_name,
                        base_tags + ["module:m5_notes"],
                        session_id,
                    )
                    rt.drain_owner(oid, timeout_s=120)
                st_c, pub_ctx, _ms_c, resp_tid = uds_post(
                    rt.master_sock,
                    "/v1/context/public",
                    oid,
                    "h1",
                    {"thread_id": thr, "lang": lang},
                    trace_id=f"exp-{run_name}-{lang}-m5-read-{uuid.uuid4().hex[:6]}",
                    run_name=run_name,
                    tags=base_tags + ["module:m5_notes"],
                    session_id=session_id,
                )
                notes_txt = extract_notes_text(pub_ctx)
                notes_bytes = len(notes_txt.encode("utf-8"))
                anchors = pack.get("m5_anchors") or []
                survived = [a for a in anchors if fold(a) in fold(notes_txt)]
                superseded = str(pack.get("m5_superseded") or "")
                superseded_ok = (not superseded) or (fold(superseded) not in fold(notes_txt))
                ok = st_c == 200 and notes_bytes <= 4096 and (len(survived) >= max(1, len(anchors) // 2) if anchors else True)
                ms_m5 = round((time.perf_counter() - t0_m5) * 1000.0, 1)
                item_id = stable_item_id("m5", lang, "notes_suite")
                link_and_score(
                    client,
                    run_name,
                    item_id,
                    resp_tid,
                    ok,
                    ms_m5,
                    {
                        "notes_bytes": float(notes_bytes),
                        "anchor_ratio": round(len(survived) / max(1, len(anchors)), 4),
                        "superseded_dropped": 1.0 if superseded_ok else 0.0,
                    },
                    f"m5:{lang}:anchors={len(survived)}/{len(anchors)}:bytes={notes_bytes}",
                )
                record_result(lang, "m5", ok)

            if "m6" in suites:
                oid = f"exp-m6-{lang}"
                thr = f"thr-m6-{lang}"
                oh = owner_hash(oid)
                seed_dates: list[tuple[int, str]] = []
                for turn in pack.get("m6_seeds", []):
                    t_id, dkind, u_txt, a_txt = str(turn[0]), str(turn[1]), str(turn[2]), str(turn[3])
                    _write_turn(
                        rt.uclaw_sock,
                        oid,
                        "h1",
                        thr,
                        t_id,
                        u_txt,
                        a_txt,
                        lang,
                        f"exp-{run_name}-{lang}-m6seed-{t_id}",
                        run_name,
                        base_tags + ["module:m6_seed"],
                        session_id,
                    )
                    dt = seed_date(dkind, today)
                    ts_ms = int(datetime.datetime(dt.year, dt.month, dt.day, 14, 0, 0).timestamp() * 1000)
                    seed_dates.append((ts_ms, t_id))
                rt.drain_owner(oid, timeout_s=90)
                with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
                    for ts_ms, t_id in seed_dates:
                        con.execute(
                            "UPDATE private_messages SET created_at_ms=? WHERE owner_id=? AND turn_id=?",
                            (ts_ms, oh, t_id),
                        )
                    con.commit()
                m2_num = ((today.month - 3) % 12) + 1
                mid_m2_q = pack["mid_m2_tmpl"].format(m=pack["months"][str(m2_num)]) if "mid_m2_tmpl" in pack else ""
                for case in pack.get("m6_queries", []):
                    cid, kind, q_tmpl = str(case[0]), str(case[1]), str(case[2])
                    exp_turn = case[3] if len(case) > 3 else None
                    query = mid_m2_q if q_tmpl == "{mid_m2_q}" else q_tmpl
                    tid = f"exp-{run_name}-{lang}-m6-{cid}-{uuid.uuid4().hex[:8]}"
                    body = {"thread_id": thr, "query": query, "max_turns": 5, "lang": lang}
                    if kind == "fallback":
                        body["timeout_ms"] = 0
                    st, j, ms, resp_tid = uds_post(
                        rt.uclaw_sock,
                        "/v1/context/private/search",
                        oid,
                        "h1",
                        body,
                        trace_id=tid,
                        run_name=run_name,
                        tags=base_tags + ["module:m6_context_search"],
                        session_id=session_id,
                    )
                    hit_turns = [t.get("turn_id") for t in (j.get("turns") or [])]
                    if kind == "skip":
                        ok = st == 200 and len(hit_turns) == 0
                    else:
                        ok = st == 200 and (exp_turn in hit_turns if isinstance(exp_turn, str) else bool(hit_turns))
                    item_id = stable_item_id("m6", lang, cid)
                    link_and_score(
                        client,
                        run_name,
                        item_id,
                        resp_tid,
                        ok,
                        ms,
                        {"degraded": 1.0 if j.get("degraded") else 0.0},
                        f"m6:{lang}:{cid}:{kind}",
                    )
                    record_result(lang, "m6", ok)

            if "e2e" in suites:
                e2e_doc = json.loads((V2_DIR / f"{lang}_e2e_100.json").read_text(encoding="utf-8"))
                oid = f"exp-e2e-{lang}"
                thr = f"thr-e2e-{lang}"
                oh = owner_hash(oid)
                t0_e2e = time.perf_counter()
                last_tid = f"exp-{run_name}-{lang}-e2e-{uuid.uuid4().hex[:8]}"
                turns = e2e_doc.get("turns") or []
                backdates: list[tuple[str, int, str]] = []
                for turn in turns:
                    t_id = str(turn["turn_id"])
                    sock = rt.master_sock if turn.get("agent") == "master-agent" else rt.uclaw_sock
                    t_lang = lang if not turn.get("omit_lang") else ""
                    _st, _ms, last_tid = _write_turn(
                        sock,
                        oid,
                        "h1",
                        thr,
                        t_id,
                        str(turn.get("user") or ""),
                        str(turn.get("assistant") or ""),
                        t_lang or lang,
                        f"exp-{run_name}-{lang}-e2e-{t_id}",
                        run_name,
                        base_tags + ["module:e2e_100"],
                        session_id,
                        tool_text=turn.get("tool"),
                    )
                    day_off = int(turn.get("day_offset") or 0)
                    if day_off != 0:
                        dt = today + datetime.timedelta(days=day_off)
                        ts_ms = int(datetime.datetime(dt.year, dt.month, dt.day, 14, 0, 0).timestamp() * 1000)
                        tbl = "public_messages" if sock == rt.master_sock else "private_messages"
                        backdates.append((tbl, ts_ms, t_id))
                rt.drain_owner(oid, timeout_s=180)
                if backdates:
                    with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
                        for tbl, ts_ms, t_id in backdates:
                            con.execute(f"UPDATE {tbl} SET created_at_ms=? WHERE owner_id=? AND turn_id=?", (ts_ms, oh, t_id))
                        con.commit()
                with contextlib.closing(sqlite3.connect(str(rt.db_path), timeout=30.0)) as con:
                    dead_cnt = con.execute(
                        "SELECT COUNT(*) FROM jobs WHERE owner_id=? AND state='dead'", (oh,)
                    ).fetchone()[0]
                _st_iso, bob_state, _ms_iso, _ = uds_get(
                    rt.uclaw_sock,
                    "/v1/memory/private?limit=200",
                    f"exp-e2e-bob-{lang}",
                    "h1",
                    trace_id=f"{last_tid}-iso",
                    run_name=run_name,
                    tags=base_tags + ["module:e2e_100"],
                    session_id=session_id,
                )
                iso_ok = len(bob_state.get("memories") or []) == 0
                ok = dead_cnt == 0 and iso_ok
                ms_e2e = round((time.perf_counter() - t0_e2e) * 1000.0, 1)
                item_id = stable_item_id("e2e", lang, "e2e_100")
                link_and_score(
                    client,
                    run_name,
                    item_id,
                    last_tid,
                    ok,
                    ms_e2e,
                    {"dead_jobs": float(dead_cnt), "isolation_ok": 1.0 if iso_ok else 0.0},
                    f"e2e:{lang}:turns={len(turns)}:dead={dead_cnt}",
                )
                record_result(lang, "e2e", ok)

            if "badcases" in suites and lang == langs[0] and BADCASE_CONFIRMED_DIR.is_dir():
                for p in sorted(BADCASE_CONFIRMED_DIR.glob("*.json")):
                    bc = json.loads(p.read_text(encoding="utf-8"))
                    cid = str(bc.get("case_id") or p.stem)
                    inp = bc.get("input") or {}
                    endpoint = str(bc.get("metadata", {}).get("endpoint") or "/v1/messages")
                    sock = rt.master_sock if "public" in endpoint else rt.uclaw_sock
                    bc_lang = str(inp.get("lang") or lang)
                    tid = f"exp-{run_name}-bc-{cid}-{uuid.uuid4().hex[:8]}"
                    if endpoint == "/v1/messages" and isinstance(inp, dict) and "message" not in inp:
                        req_body: dict[str, Any] = {
                            "thread_id": str(inp.get("thread_id") or f"thr-bc-{cid}"),
                            "lang": bc_lang,
                            "message": {
                                "message_id": str(inp.get("message_id") or f"msg-bc-{cid}"),
                                "turn_id": str(inp.get("turn_id") or f"turn-bc-{cid}"),
                                "role": str(inp.get("role") or "user"),
                                "content": str(inp.get("content") or ""),
                            },
                        }
                    else:
                        req_body = inp if isinstance(inp, dict) else {"thread_id": "t-bc", "query": str(inp)}
                    st, j, ms, resp_tid = uds_post(
                        sock,
                        endpoint,
                        f"exp-bc-{cid}",
                        "h1",
                        req_body,
                        trace_id=tid,
                        run_name=run_name,
                        tags=base_tags + ["module:badcases"],
                        session_id=session_id,
                    )
                    if endpoint == "/v1/messages" and st == 200:
                        rt.drain_owner(f"exp-bc-{cid}", timeout_s=60)
                    ok = st == 200 and not bool(j.get("degraded"))
                    item_id = stable_item_id("badcase", cid)
                    link_and_score(client, run_name, item_id, resp_tid, ok, ms, None, f"badcase:{cid}")
                    record_result(bc_lang, "badcases", ok)
        finally:
            lf_errs = []
            dlog = work / "daemon.log"
            if dlog.exists():
                for ln in dlog.read_text(encoding="utf-8", errors="ignore").splitlines():
                    if "langfuse." in ln and '"level":"WARN"' in ln:
                        lf_errs.append(ln)
            rt.stop()
            if lf_errs:
                print(f"[exp] lang={lang} langfuse warnings ({len(lf_errs)}): {lf_errs[0][:240]}", file=sys.stderr, flush=True)
            print(f"[exp] finished lang={lang}: {results_by_lang.get(lang)}", file=sys.stderr, flush=True)
            shutil.rmtree(work, ignore_errors=True)

    tot_pass = sum(v["pass"] for v in results_by_lang.values())
    tot_all = sum(v["total"] for v in results_by_lang.values())
    overall_rate = (tot_pass / tot_all) if tot_all else 0.0
    zh_stats = results_by_lang.get("zh-Hans", {"pass": 0, "total": 0})
    zh_rate = (zh_stats["pass"] / zh_stats["total"]) if zh_stats["total"] else 1.0

    report = {
        "run_name": run_name,
        "backend": args.model_backend,
        "prompt_version": args.prompt_version,
        "overall": {"pass": tot_pass, "total": tot_all, "rate": round(overall_rate, 4)},
        "by_lang": results_by_lang,
        "by_suite": results_by_suite,
        "gates": {
            "min_pass_rate": args.min_pass_rate,
            "zh_min_pass_rate": args.zh_min_pass_rate,
            "passed": overall_rate >= args.min_pass_rate and zh_rate >= args.zh_min_pass_rate,
        },
    }
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report["gates"]["passed"] else 2


def _extract_run_scores(client: LangfuseClient, dataset_name: str, run_name: str) -> dict[str, dict[str, float]]:
    run = client.get_dataset_run(dataset_name, run_name)
    run_items = run.get("datasetRunItems") or run.get("data", {}).get("datasetRunItems") or []
    out: dict[str, dict[str, float]] = {}
    for ri in run_items:
        item_id = str(ri.get("datasetItemId", ""))
        trace_id = str(ri.get("traceId", ""))
        if not item_id or not trace_id:
            continue
        scores_resp = client.list_scores(trace_id=trace_id, limit=50)
        sc_map: dict[str, float] = {}
        for s in scores_resp.get("data", []):
            val = s.get("value")
            if isinstance(val, (int, float)):
                sc_map[str(s.get("name", ""))] = float(val)
        out[item_id] = sc_map
    return out


def cmd_compare_runs(client: LangfuseClient, args: argparse.Namespace) -> int:
    base_scores = _extract_run_scores(client, args.dataset, args.base_run)
    cand_scores = _extract_run_scores(client, args.dataset, args.candidate_run)
    common = sorted(set(base_scores.keys()) & set(cand_scores.keys()))
    base_pass = sum(1 for k in common if base_scores[k].get("eval_pass", 0.0) >= 0.5)
    cand_pass = sum(1 for k in common if cand_scores[k].get("eval_pass", 0.0) >= 0.5)
    regressed = [k for k in common if base_scores[k].get("eval_pass", 0.0) >= 0.5 and cand_scores[k].get("eval_pass", 0.0) < 0.5]
    improved = [k for k in common if base_scores[k].get("eval_pass", 0.0) < 0.5 and cand_scores[k].get("eval_pass", 0.0) >= 0.5]
    diff = {
        "dataset": args.dataset,
        "base_run": args.base_run,
        "candidate_run": args.candidate_run,
        "common_items": len(common),
        "base_pass": base_pass,
        "candidate_pass": cand_pass,
        "pass_rate_delta": round(((cand_pass - base_pass) / len(common)), 4) if common else 0.0,
        "regressed_items": regressed,
        "improved_items": improved,
    }
    print(json.dumps(diff, ensure_ascii=False, indent=2))
    return 2 if (args.fail_on_regression and regressed) else 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--json", action="store_true")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_sync = sub.add_parser("sync-datasets")
    p_sync.add_argument("--suites", default="all")
    p_sync.add_argument("--langs", default="all")

    p_run = sub.add_parser("run-experiment")
    p_run.add_argument("--suite", default="modules")
    p_run.add_argument("--langs", default="zh-Hans,en")
    p_run.add_argument("--run-name", default="")
    p_run.add_argument("--model-backend", choices=["local", "cloud", "mock"], default="local")
    p_run.add_argument("--prompt-version", choices=["v1", "v2"], default="v2")
    p_run.add_argument("--prompt-language", choices=["auto", "zh", "en"], default="auto")
    p_run.add_argument("--prompt-management", action="store_true")
    p_run.add_argument("--environment", default="langfuse-eval")
    p_run.add_argument("--sync-first", action="store_true")
    p_run.add_argument("--min-pass-rate", type=float, default=0.0)
    p_run.add_argument("--zh-min-pass-rate", type=float, default=0.0)

    p_cmp = sub.add_parser("compare-runs")
    p_cmp.add_argument("--dataset", required=True)
    p_cmp.add_argument("--base-run", required=True)
    p_cmp.add_argument("--candidate-run", required=True)
    p_cmp.add_argument("--fail-on-regression", action="store_true")

    args = ap.parse_args()
    client = LangfuseClient()
    if args.cmd == "sync-datasets":
        return cmd_sync_datasets(client, args)
    if args.cmd == "run-experiment":
        return cmd_run_experiment(client, args)
    if args.cmd == "compare-runs":
        return cmd_compare_runs(client, args)
    return 1


if __name__ == "__main__":
    sys.exit(main())
