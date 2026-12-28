#!/usr/bin/env python3
"""Append-only MemRSI Evolution Ledger (E_0 -> E_k + rejected negative lessons)."""

from __future__ import annotations

import json
import time
from pathlib import Path
from typing import Any, Dict, List, Optional


class EvolutionLedger:
    def __init__(self, state_dir: Path) -> None:
        self.state_dir = Path(state_dir)
        self.state_dir.mkdir(parents=True, exist_ok=True)
        self.ledger_path = self.state_dir / "ledger.jsonl"
        self.profiles_dir = self.state_dir / "profiles"
        self.profiles_dir.mkdir(parents=True, exist_ok=True)

    def save_profile_snapshot(self, profile: Dict[str, Any]) -> Path:
        ver = profile.get("version", "unknown")
        path = self.profiles_dir / f"{ver}.json"
        path.write_text(
            json.dumps(profile, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        return path

    def append(
        self,
        *,
        version: str,
        parent_version: Optional[str],
        status: str,
        stage: str,
        reason: str,
        diff: Dict[str, Any],
        gate_a: Optional[Dict[str, Any]] = None,
        diag: Optional[Dict[str, Any]] = None,
        holdout: Optional[Dict[str, Any]] = None,
        delta_u_holdout: Optional[float] = None,
        profile_path: Optional[Path] = None,
    ) -> Dict[str, Any]:
        entry = {
            "ts_ms": int(time.time() * 1000),
            "version": version,
            "parent_version": parent_version,
            "status": status,
            "stage": stage,
            "reason": reason,
            "diff": diff,
            "gate_a": gate_a,
            "diag": diag,
            "holdout": holdout,
            "delta_u_holdout": delta_u_holdout,
            "profile_path": str(profile_path) if profile_path else None,
        }
        with self.ledger_path.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(entry, ensure_ascii=False) + "\n")
        return entry

    def read_all(self) -> List[Dict[str, Any]]:
        if not self.ledger_path.exists():
            return []
        out: List[Dict[str, Any]] = []
        for line in self.ledger_path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line:
                out.append(json.loads(line))
        return out

    def negative_lessons(self) -> List[Dict[str, Any]]:
        """Return rejected/rolled-back lessons with blind D_holdout metrics redacted."""
        sanitized: List[Dict[str, Any]] = []
        for e in self.read_all():
            status = str(e.get("status", ""))
            if not (status.startswith("REJECTED") or status == "ROLLED_BACK"):
                continue
            reason = str(e.get("reason", ""))
            if status == "REJECTED_GATE_B":
                reason = "rejected_blind_holdout_insufficient_gain"
            sanitized.append(
                {
                    "version": e.get("version"),
                    "parent_version": e.get("parent_version"),
                    "status": status,
                    "stage": e.get("stage"),
                    "reason": reason,
                    "diff": e.get("diff"),
                    "gate_a": e.get("gate_a"),
                    "diag": e.get("diag"),
                }
            )
        return sanitized

    def accepted_lineage(self) -> List[Dict[str, Any]]:
        return [
            e
            for e in self.read_all()
            if e.get("status") in ("BASELINE", "ACCEPTED")
        ]
