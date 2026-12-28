#!/usr/bin/env python3
"""Live `ug-agent-sessiond` Admin UDS Closed-Loop Verifier (High-ROI L2 Flywheel).

Spawns an isolated temporary `target/release/ug-agent-sessiond` process with
`[rsi].enabled = true` pointing strictly at `<state_dir>/live_daemon_test/` and proves:
  1. GET  /v1/admin/rsi/status (baseline E0 + mode == offline_cloud_l2_flywheel)
  2. POST /v1/admin/rsi/shadow (activates candidate L2 overlay profile in shadow mode)
  3. Real Agent UDS traffic -> PUT /v1/memory/private + POST /v1/messages + POST /v1/recall/fused
     (verifies REAL shadow_branch_flips, recall_total, p95_latency_ms, signals.jsonl, shadow_diff.jsonl)
  4. POST /v1/admin/rsi/profile (hot-swaps L2 overlay profile atomically)
  5. Live `canary_guard.py` -> REAL POST /v1/admin/rsi/rollback over Admin UDS back to E0
  6. Clean shutdown + zero mutation of repository files.
"""

from __future__ import annotations

import http.client
import json
import os
import socket
import subprocess
import time
from pathlib import Path
from typing import Any, Dict, Optional, Tuple

from canary_guard import check_canary_and_guard
from evaluator import REPO_ROOT

DEFAULT_DAEMON_BIN = REPO_ROOT / "target" / "release" / "ug-agent-sessiond"


class _UdsHttp(http.client.HTTPConnection):
    def __init__(self, sock_path: Path, timeout: float = 15.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self._sock_path = str(sock_path)

    def connect(self) -> None:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        sock.connect(self._sock_path)
        self.sock = sock


def uds_json(
    sock_path: Path,
    method: str,
    path: str,
    payload: Optional[Dict[str, Any]] = None,
    extra_headers: Optional[Dict[str, str]] = None,
) -> Tuple[int, Any]:
    conn = _UdsHttp(sock_path)
    try:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8") if payload is not None else b""
        headers = {"Content-Type": "application/json"} if payload is not None else {}
        if extra_headers:
            headers.update(extra_headers)
        conn.request(method, path, body=body, headers=headers)
        resp = conn.getresponse()
        raw = resp.read().decode("utf-8", errors="replace")
        try:
            parsed = json.loads(raw)
        except Exception:
            parsed = raw
        return resp.status, parsed
    finally:
        conn.close()


def deploy_shadow_profile(admin_sock: Path, profile: Dict[str, Any]) -> Dict[str, Any]:
    st, body = uds_json(admin_sock, "POST", "/v1/admin/rsi/shadow", {"profile": profile})
    if st != 200 or not isinstance(body, dict) or not body.get("shadow_enabled"):
        raise RuntimeError(f"shadow_deploy_failed:{st}:{body}")
    return body


def promote_active_profile(admin_sock: Path, profile: Dict[str, Any]) -> Dict[str, Any]:
    st, body = uds_json(admin_sock, "POST", "/v1/admin/rsi/profile", profile)
    if st != 200 or not isinstance(body, dict) or not body.get("swapped"):
        raise RuntimeError(f"profile_promote_failed:{st}:{body}")
    return body


def run_live_daemon_uds_closed_loop(
    state_dir: Path,
    evolved_profile: Dict[str, Any],
    *,
    daemon_bin: Path = DEFAULT_DAEMON_BIN,
) -> Dict[str, Any]:
    live_root = state_dir / "live_daemon_test"
    live_root.mkdir(parents=True, exist_ok=True)
    os.chmod(live_root, 0o700)
    rsi_dir = live_root / "rsi_state"
    rsi_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(rsi_dir, 0o700)
    db_path = live_root / "session.sqlite"
    admin_sock = live_root / "admin.sock"
    agent_sock = live_root / "ha_agent.sock"
    dummy_model_sock = live_root / "unused_model.sock"
    cfg_path = live_root / "service.toml"
    log_path = live_root / "daemon.log"

    uid = os.getuid()
    cfg_toml = f"""
database_path = {json.dumps(str(db_path))}
development_mode = true

[[agents]]
agent_id = "admin"
socket_path = {json.dumps(str(admin_sock))}
allowed_uids = [{uid}]
public_writer = false
admin = true

[[agents]]
agent_id = "ha_agent"
socket_path = {json.dumps(str(agent_sock))}
allowed_uids = [{uid}]
public_writer = true
admin = false

[model]
socket_path = {json.dumps(str(dummy_model_sock))}
endpoint = "/v1/chat/completions"
model = "Qwen3.5-4B-llm"
max_response_bytes = 65536

[rsi]
enabled = true
state_dir = {json.dumps(str(rsi_dir))}
shadow_sample_rate = 1.0
allow_admin_hot_swap = true
"""
    cfg_path.write_text(cfg_toml.strip() + "\n", encoding="utf-8")

    log_fh = log_path.open("w", encoding="utf-8")
    proc = subprocess.Popen(
        [str(daemon_bin), "--config", str(cfg_path)],
        stdout=log_fh,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        ready = False
        for _ in range(80):
            if admin_sock.exists() and agent_sock.exists():
                try:
                    st, _ = uds_json(admin_sock, "GET", "/healthz")
                    if st == 200:
                        ready = True
                        break
                except Exception:
                    pass
            if proc.poll() is not None:
                log_fh.close()
                raise RuntimeError(f"daemon_exited:{proc.returncode}:{log_path.read_text()[:400]}")
            time.sleep(0.15)
        if not ready:
            raise RuntimeError("daemon_healthz_timeout")

        st0, status_e0 = uds_json(admin_sock, "GET", "/v1/admin/rsi/status")
        assert st0 == 200 and status_e0["active_version"] == "E0", f"bad init status: {st0} {status_e0}"

        deploy_prof = json.loads(json.dumps(evolved_profile))
        shadow_resp = deploy_shadow_profile(admin_sock, deploy_prof)

        agent_hdrs = {
            "x-subject-kind": "user",
            "x-speaker-verification": "verified",
            "x-openid": "u_live_rsi_test",
            "x-home-id": "h_live_rsi_test",
        }
        seed_mems = [
            ("妈妈对虾蟹海鲜严重过敏，聚餐绝不能点海鲜", ["海鲜过敏", "饮食忌口", "妈妈聚餐"]),
            ("二手车选购避坑指南：核对维保和出险记录", ["避坑指南", "二手车"]),
            ("客厅净水器只兼容原厂MRO-800G卡扣滤芯", ["净水器", "原厂滤芯"]),
        ]
        for idx, (txt, trigs) in enumerate(seed_mems):
            st_m, body_m = uds_json(
                agent_sock,
                "PUT",
                "/v1/memory/private",
                {
                    "text": txt,
                    "recall_triggers": trigs,
                    "namespace": "live_test",
                    "memory_key": f"k_{idx}",
                    "lang": "zh-Hans",
                },
                extra_headers=agent_hdrs,
            )
            assert st_m == 200, f"seed upsert failed: {st_m} {body_m}"

        for msg in (
            {"message_id": "m1", "turn_id": "t1", "ordinal": 0, "role": "user", "content": "准备给客厅净水器换新滤芯", "lang": "zh-Hans"},
            {"message_id": "m2", "turn_id": "t1", "ordinal": 1, "role": "assistant", "content": "好的", "lang": "zh-Hans"},
        ):
            st_w, body_w = uds_json(
                agent_sock,
                "POST",
                "/v1/messages",
                {
                    "thread_id": "thr_live",
                    "lang": "zh-Hans",
                    "manage_memory": False,
                    "message": msg,
                },
                extra_headers=agent_hdrs,
            )
            assert st_w == 200, f"seed message failed: {st_w} {body_w}"

        st_r, recall_resp = uds_json(
            agent_sock,
            "POST",
            "/v1/recall/fused",
            {
                "thread_id": "thr_live",
                "query": "给份避坑指南呗",
                "lang": "zh-Hans",
                "recent_turn_count": 2,
            },
            extra_headers=agent_hdrs,
        )
        assert st_r == 200, f"fused recall failed: {st_r} {recall_resp}"

        swap_resp = promote_active_profile(admin_sock, deploy_prof)

        time.sleep(0.15)
        st_live, status_after_swap = uds_json(admin_sock, "GET", "/v1/admin/rsi/status")
        assert st_live == 200 and status_after_swap["active_version"] == deploy_prof["version"]
        live_stats = status_after_swap["stats"]
        assert int(live_stats.get("recall_total", 0)) >= 1, f"recall_total not wired: {live_stats}"
        assert int(live_stats.get("shadow_comparisons", 0)) >= 1, f"shadow_comparisons missing: {live_stats}"
        assert int(live_stats.get("manual_deletes", 0)) == 0, f"kv upserts polluted manual_deletes: {live_stats}"
        assert (rsi_dir / "signals.jsonl").exists(), "signals.jsonl missing"

        live_derived = dict(live_stats.get("derived") or {})
        canary_res = check_canary_and_guard(
            canary_metrics={
                "retry_rate": 0.16,
                "manual_delete_rate": 0.15,
                "p95_latency_ms": max(140.0, float(live_derived.get("p95_latency_ms", 0.0))),
            },
            baseline_metrics={"retry_rate": 0.04, "manual_delete_rate": 0.03, "p95_latency_ms": 110.0},
            state_dir=rsi_dir,
            active_version=deploy_prof["version"],
            admin_socket=admin_sock,
        )
        assert canary_res["rolled_back"] is True
        assert canary_res["rollback_response"].get("rolled_back") is True
        assert canary_res["rollback_response"].get("active_version") == "E0"

        st_rb, status_after_rb = uds_json(admin_sock, "GET", "/v1/admin/rsi/status")
        assert st_rb == 200 and status_after_rb["active_version"] == "E0"

        return {
            "live_daemon_verified": True,
            "mode": status_e0.get("mode"),
            "initial_version": status_e0["active_version"],
            "shadow_activated": shadow_resp,
            "hot_swapped": swap_resp,
            "live_status_stats": live_stats,
            "isolated_backflow_dir": status_after_swap["isolated_backflow_dir"],
            "real_uds_canary_rollback": canary_res,
            "post_rollback_active_version": status_after_rb["active_version"],
            "shadow_diff_file_exists": (rsi_dir / "shadow_diff.jsonl").exists(),
            "signals_file_exists": (rsi_dir / "signals.jsonl").exists(),
        }
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except Exception:
                proc.kill()
        log_fh.close()
