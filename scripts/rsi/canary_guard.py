#!/usr/bin/env python3
"""Canary Guard for experimental RSI rollouts with automatic rollback over UDS/HTTP."""

from __future__ import annotations

import argparse
import http.client
import json
import socket
from pathlib import Path
from typing import Any, Dict, Optional

from ledger import EvolutionLedger


class _UnixHTTPConnection(http.client.HTTPConnection):
    def __init__(self, socket_path: str, timeout: float = 5.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self._socket_path = socket_path

    def connect(self) -> None:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        sock.connect(self._socket_path)
        self.sock = sock


def admin_request(
    method: str,
    path: str,
    *,
    admin_socket: Optional[Path] = None,
    admin_url: Optional[str] = None,
    payload: Optional[Dict[str, Any]] = None,
) -> tuple[int, Dict[str, Any]]:
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8") if payload is not None else b""
    headers = {"Content-Type": "application/json"} if payload is not None else {}
    if admin_socket is not None:
        conn: http.client.HTTPConnection = _UnixHTTPConnection(str(admin_socket))
    elif admin_url is not None:
        clean = admin_url.replace("http://", "").rstrip("/")
        host, _, port_s = clean.partition(":")
        conn = http.client.HTTPConnection(host, int(port_s or 80), timeout=5.0)
    else:
        raise ValueError("Either admin_socket or admin_url is required")
    try:
        conn.request(method, path, body=body, headers=headers)
        resp = conn.getresponse()
        raw = resp.read().decode("utf-8", errors="replace").strip()
        return resp.status, json.loads(raw) if raw else {}
    finally:
        conn.close()


def check_canary_and_guard(
    *,
    canary_metrics: Dict[str, float],
    baseline_metrics: Dict[str, float],
    state_dir: Path,
    active_version: str,
    admin_socket: Optional[Path] = None,
    admin_url: Optional[str] = None,
    max_retry_increase: float = 0.05,
    max_manual_delete_increase: float = 0.05,
    max_p95_latency_ratio: float = 1.25,
) -> Dict[str, Any]:
    breaches = []
    if canary_metrics.get("retry_rate", 0.0) - baseline_metrics.get("retry_rate", 0.0) > max_retry_increase:
        breaches.append("retry_rate_spike")
    if (
        canary_metrics.get("manual_delete_rate", 0.0)
        - baseline_metrics.get("manual_delete_rate", 0.0)
        > max_manual_delete_increase
    ):
        breaches.append("manual_delete_spike")
    base_lat = max(1.0, baseline_metrics.get("p95_latency_ms", 100.0))
    if canary_metrics.get("p95_latency_ms", base_lat) / base_lat > max_p95_latency_ratio:
        breaches.append("p95_latency_regression")

    if not breaches:
        return {"healthy": True, "rolled_back": False, "breaches": []}

    rb_resp: Dict[str, Any] = {"simulated": True}
    rollback_ok = True
    if admin_socket is not None or admin_url is not None:
        status, rb_resp = admin_request(
            "POST",
            "/v1/admin/rsi/rollback",
            admin_socket=admin_socket,
            admin_url=admin_url,
            payload={"to_baseline": False},
        )
        rb_resp["http_status"] = status
        rollback_ok = status == 200 and bool(rb_resp.get("rolled_back"))

    ledger = EvolutionLedger(state_dir)
    ledger.append(
        version=active_version,
        parent_version=None,
        status="ROLLED_BACK" if rollback_ok else "ROLLBACK_FAILED",
        stage="canary_guard",
        reason="canary_breach:" + ",".join(breaches),
        diff={},
    )
    return {
        "healthy": False,
        "rolled_back": rollback_ok,
        "breaches": breaches,
        "rollback_response": rb_resp,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Canary guard health check & rollback")
    parser.add_argument("--state-dir", type=Path, required=True)
    parser.add_argument("--active-version", type=str, required=True)
    parser.add_argument("--canary-metrics", type=Path, required=True)
    parser.add_argument("--baseline-metrics", type=Path, required=True)
    parser.add_argument("--admin-socket", type=Path, default=None)
    parser.add_argument("--admin-url", type=str, default=None)
    args = parser.parse_args()
    res = check_canary_and_guard(
        canary_metrics=json.loads(args.canary_metrics.read_text(encoding="utf-8")),
        baseline_metrics=json.loads(args.baseline_metrics.read_text(encoding="utf-8")),
        state_dir=args.state_dir,
        active_version=args.active_version,
        admin_socket=args.admin_socket,
        admin_url=args.admin_url,
    )
    print(json.dumps(res, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
