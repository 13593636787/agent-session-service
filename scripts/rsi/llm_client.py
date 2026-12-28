#!/usr/bin/env python3
"""Cloud-only LLM client for the Offline Cloud-Assisted L2 Quality Flywheel.

Uses strong cloud inference (default: deepseek-flash, 64k+ context, zero local NAS
NPU contention) strictly for offline E2E spot-check auditing and pure-cloud L2
overlay phrase induction. NEVER touches production databases or local NPU slots.
"""

from __future__ import annotations

import json
import os
import re
import time
import urllib.request
from typing import Any, Dict, List, Optional, Tuple

FENCE_RE = re.compile(r"```(?:json)?\s*([\s\S]*?)```", re.IGNORECASE)
THINK_RE = re.compile(r"<think>[\s\S]*?</think>", re.IGNORECASE)


def extract_json_object(raw_text: str) -> Optional[Dict[str, Any]]:
    text = THINK_RE.sub("", raw_text or "").strip()
    if not text:
        return None
    candidates = [text]
    for m in FENCE_RE.finditer(text):
        candidates.insert(0, m.group(1).strip())
    for cand in candidates:
        try:
            obj = json.loads(cand)
            if isinstance(obj, dict):
                return obj
        except Exception:
            pass
    start = text.find("{")
    end = text.rfind("}")
    if start != -1 and end > start:
        try:
            obj = json.loads(text[start : end + 1])
            if isinstance(obj, dict):
                return obj
        except Exception:
            pass
    return None


def estimate_tokens(text: str) -> int:
    cjk = sum(1 for ch in text if "\u3400" <= ch <= "\u9fff")
    other = len(text) - cjk
    return int(cjk * 0.72 + other / 3.6) + 1


class RsiLlmClient:
    """Offline cloud LLM client (0% local NAS NPU contention)."""

    def __init__(
        self,
        backend: str = "cloud",
        timeout_sec: float = 90.0,
        max_context_tokens: int = 65536,
        base_url: Optional[str] = None,
        api_key: Optional[str] = None,
        model_override: Optional[str] = None,
    ) -> None:
        if backend != "cloud":
            raise ValueError(f"unsupported_backend:{backend}:flywheel_is_cloud_only")
        self.backend = "cloud"
        self.timeout_sec = timeout_sec
        self.max_context_tokens = max_context_tokens
        self._base_url_override = base_url
        self._api_key_override = api_key
        self._model_override = model_override
        self.call_count = 0
        self.error_count = 0
        self.total_latency_ms = 0.0
        self.total_prompt_tokens = 0
        self.total_completion_tokens = 0

    @property
    def model_name(self) -> str:
        if self._model_override:
            return self._model_override
        return os.environ.get("RSI_CLOUD_MODEL", "deepseek-flash").strip()

    def start(self) -> "RsiLlmClient":
        return self

    def close(self) -> None:
        return None

    def __enter__(self) -> "RsiLlmClient":
        return self.start()

    def __exit__(self, *_exc: Any) -> None:
        self.close()

    def chat_text(
        self,
        messages: List[Dict[str, str]],
        *,
        max_tokens: int = 512,
        temperature: float = 0.0,
    ) -> Tuple[Optional[str], Dict[str, Any]]:
        t0 = time.monotonic()
        est_in = sum(estimate_tokens(m.get("content", "")) + 6 for m in messages)
        self.call_count += 1
        try:
            api_key = (self._api_key_override or os.environ.get("RSI_CLOUD_API_KEY", "")).strip()
            base_url = (
                self._base_url_override or os.environ.get("RSI_CLOUD_BASE_URL", "")
            ).strip().rstrip("/")
            if not api_key or not base_url:
                self.error_count += 1
                return None, {"error": "cloud_credentials_or_url_missing"}
            cloud_max_out = max(max_tokens, 4096)
            payload: Dict[str, Any] = {
                "model": self.model_name,
                "temperature": temperature,
                "max_tokens": cloud_max_out,
                "messages": messages,
            }
            reasoning_effort = os.environ.get("RSI_CLOUD_REASONING_EFFORT", "low").strip()
            if reasoning_effort:
                payload["reasoning_effort"] = reasoning_effort
            req = urllib.request.Request(
                f"{base_url}/chat/completions",
                data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
                headers={
                    "Authorization": f"Bearer {api_key}",
                    "Content-Type": "application/json",
                    "User-Agent": "agent-session-service-flywheel/1.0",
                },
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=self.timeout_sec) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
            latency_ms = (time.monotonic() - t0) * 1000.0
            self.total_latency_ms += latency_ms
            usage = data.get("usage") or {}
            pt = int(usage.get("prompt_tokens") or est_in)
            ct = int(usage.get("completion_tokens") or 0)
            self.total_prompt_tokens += pt
            self.total_completion_tokens += ct
            content = (data.get("choices") or [{}])[0].get("message", {}).get("content")
            if not content:
                self.error_count += 1
                return None, {"error": "empty_model_content", "latency_ms": round(latency_ms, 1)}
            return str(content), {
                "latency_ms": round(latency_ms, 1),
                "prompt_tokens": pt,
                "completion_tokens": ct,
                "est_input_tokens": est_in,
                "within_context_limit": (pt + ct) <= self.max_context_tokens,
            }
        except Exception as exc:
            self.error_count += 1
            return None, {"error": str(exc)[:300]}

    def chat_json(
        self,
        messages: List[Dict[str, str]],
        *,
        max_tokens: int = 512,
        temperature: float = 0.0,
        retries: int = 1,
    ) -> Tuple[Optional[Dict[str, Any]], Dict[str, Any]]:
        conv = list(messages)
        last_meta: Dict[str, Any] = {}
        for attempt in range(retries + 1):
            text, meta = self.chat_text(conv, max_tokens=max_tokens, temperature=temperature)
            last_meta = meta
            if text is None:
                continue
            parsed = extract_json_object(text)
            if parsed is not None:
                meta["attempts"] = attempt + 1
                return parsed, meta
            if attempt < retries:
                conv.append({"role": "assistant", "content": text[:800]})
                conv.append(
                    {
                        "role": "user",
                        "content": "Return ONE valid JSON object only. No markdown fences or prose.",
                    }
                )
        return None, last_meta

    def stats(self) -> Dict[str, Any]:
        return {
            "backend": self.backend,
            "model": self.model_name,
            "max_context_tokens": self.max_context_tokens,
            "offloaded_from_local_npu": True,
            "calls": self.call_count,
            "errors": self.error_count,
            "avg_latency_ms": round(self.total_latency_ms / self.call_count, 1)
            if self.call_count
            else 0.0,
            "total_prompt_tokens": self.total_prompt_tokens,
            "total_completion_tokens": self.total_completion_tokens,
        }
