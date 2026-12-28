#!/usr/bin/env python3
"""Zero-dependency Langfuse v3 Public API client for agent-session-service.

Reads credentials strictly from environment variables or an optional local env file
(default: target/tmp/langfuse.local.env). Never hardcodes or prints secrets.
"""

from __future__ import annotations

import base64
import json
import os
import ssl
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_ENV_FILE = REPO_ROOT / "target" / "tmp" / "langfuse.local.env"
DEFAULT_LANGFUSE_HOST = "https://langfuse.ugreencloud.com"


def load_env_file(path: Path | None = None) -> None:
    target = path or Path(os.getenv("LANGFUSE_ENV_FILE", str(DEFAULT_ENV_FILE)))
    if not target.is_file():
        return
    for raw_line in target.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[len("export ") :].strip()
        if "=" not in line:
            continue
        key, value = line.split("=", 1)
        key = key.strip()
        value = value.strip()
        if not key:
            continue
        if len(value) >= 2 and (
            (value.startswith('"') and value.endswith('"'))
            or (value.startswith("'") and value.endswith("'"))
        ):
            value = value[1:-1]
        os.environ.setdefault(key, value)


def build_ssl_context() -> ssl.SSLContext:
    insecure = os.getenv("LANGFUSE_INSECURE_SKIP_VERIFY", "").strip().lower()
    if insecure in {"1", "true", "yes"}:
        return ssl._create_unverified_context()
    cafile = os.getenv("LANGFUSE_CA_CERT_PATH", "").strip()
    if cafile:
        return ssl.create_default_context(cafile=cafile)
    return ssl.create_default_context()


class LangfuseApiError(RuntimeError):
    def __init__(self, status: int, body: str, url: str) -> None:
        super().__init__(f"Langfuse HTTP {status} on {url}: {body[:400]}")
        self.status = status
        self.body = body
        self.url = url


class LangfuseClient:
    def __init__(
        self,
        host: str | None = None,
        public_key: str | None = None,
        secret_key: str | None = None,
        timeout: float = 30.0,
    ) -> None:
        load_env_file()
        resolved_host = (
            host
            or os.getenv("LANGFUSE_HOST")
            or os.getenv("LANGFUSE_BASE_URL")
            or DEFAULT_LANGFUSE_HOST
        ).strip().rstrip("/")
        pk = (public_key or os.getenv("LANGFUSE_PUBLIC_KEY") or "").strip()
        sk = (secret_key or os.getenv("LANGFUSE_SECRET_KEY") or "").strip()
        if not pk or not sk:
            raise SystemExit(
                "LANGFUSE_PUBLIC_KEY and LANGFUSE_SECRET_KEY are required "
                "(set via env vars or target/tmp/langfuse.local.env)."
            )
        self.host = resolved_host
        self.timeout = timeout
        token = base64.b64encode(f"{pk}:{sk}".encode("utf-8")).decode("ascii")
        self._auth = f"Basic {token}"
        self._ssl = build_ssl_context()

    def _request(
        self,
        method: str,
        path: str,
        payload: dict[str, Any] | None = None,
        params: dict[str, Any] | None = None,
        auth: bool = True,
    ) -> Any:
        url = f"{self.host}{path}"
        if params:
            pairs: list[tuple[str, str]] = []
            for k, v in params.items():
                if v is None:
                    continue
                if isinstance(v, (list, tuple)):
                    for item in v:
                        pairs.append((k, str(item)))
                else:
                    pairs.append((k, str(v)))
            if pairs:
                url = f"{url}?{urllib.parse.urlencode(pairs)}"
        headers = {"Accept": "application/json", "User-Agent": "agent-session-service-langfuse/0.2"}
        if auth:
            headers["Authorization"] = self._auth
        data = None
        if payload is not None:
            data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=self.timeout, context=self._ssl) as resp:
                raw = resp.read().decode("utf-8", "replace")
                return json.loads(raw) if raw.strip() else {}
        except urllib.error.HTTPError as err:
            body = err.read().decode("utf-8", "replace")
            raise LangfuseApiError(err.code, body, url) from err

    @staticmethod
    def encode_segment(value: str) -> str:
        return urllib.parse.quote(value, safe="")

    def health(self) -> dict[str, Any]:
        return self._request("GET", "/api/public/health", auth=False)

    def projects(self) -> list[dict[str, Any]]:
        res = self._request("GET", "/api/public/projects")
        data = res.get("data", res) if isinstance(res, dict) else res
        return data if isinstance(data, list) else []

    def ingest(self, batch: list[dict[str, Any]]) -> dict[str, Any]:
        return self._request(
            "POST",
            "/api/public/ingestion",
            payload={
                "batch": batch,
                "metadata": {"sdk_name": "agent-session-service-python", "sdk_version": "0.2.0"},
            },
        )

    def list_prompts(self, name: str | None = None, page: int = 1, limit: int = 100) -> dict[str, Any]:
        return self._request(
            "GET",
            "/api/public/v2/prompts",
            params={"name": name, "page": page, "limit": limit},
        )

    def get_prompt(
        self,
        name: str,
        label: str | None = None,
        version: int | None = None,
    ) -> dict[str, Any]:
        seg = self.encode_segment(name)
        return self._request(
            "GET",
            f"/api/public/v2/prompts/{seg}",
            params={"label": label, "version": version},
        )

    def create_prompt(
        self,
        name: str,
        prompt: str,
        labels: list[str] | None = None,
        config: dict[str, Any] | None = None,
        tags: list[str] | None = None,
        commit_message: str | None = None,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "type": "text",
            "name": name,
            "prompt": prompt,
            "labels": labels or [],
            "config": config or {},
            "tags": tags or [],
        }
        if commit_message:
            payload["commitMessage"] = commit_message
        return self._request("POST", "/api/public/v2/prompts", payload=payload)

    def update_prompt_labels(self, name: str, version: int, new_labels: list[str]) -> dict[str, Any]:
        seg = self.encode_segment(name)
        return self._request(
            "PATCH",
            f"/api/public/v2/prompts/{seg}/versions/{version}",
            payload={"newLabels": new_labels},
        )

    def create_dataset(
        self,
        name: str,
        description: str = "",
        metadata: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        return self._request(
            "POST",
            "/api/public/datasets",
            payload={"name": name, "description": description, "metadata": metadata or {}},
        )

    def upsert_dataset_item(
        self,
        dataset_name: str,
        item_id: str,
        input_data: Any,
        expected_output: Any = None,
        metadata: dict[str, Any] | None = None,
        source_trace_id: str | None = None,
        source_observation_id: str | None = None,
        status: str = "ACTIVE",
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "datasetName": dataset_name,
            "id": item_id,
            "input": input_data,
            "expectedOutput": expected_output,
            "metadata": metadata or {},
            "status": status,
        }
        if source_trace_id:
            payload["sourceTraceId"] = source_trace_id
        if source_observation_id:
            payload["sourceObservationId"] = source_observation_id
        return self._request("POST", "/api/public/dataset-items", payload=payload)

    def list_dataset_items(
        self,
        dataset_name: str,
        page: int = 1,
        limit: int = 100,
    ) -> dict[str, Any]:
        return self._request(
            "GET",
            "/api/public/dataset-items",
            params={"datasetName": dataset_name, "page": page, "limit": limit},
        )

    def create_dataset_run_item(
        self,
        run_name: str,
        dataset_item_id: str,
        trace_id: str,
        observation_id: str | None = None,
        run_description: str | None = None,
        metadata: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "runName": run_name,
            "datasetItemId": dataset_item_id,
            "traceId": trace_id,
            "metadata": metadata or {},
        }
        if observation_id:
            payload["observationId"] = observation_id
        if run_description:
            payload["runDescription"] = run_description
        return self._request("POST", "/api/public/dataset-run-items", payload=payload)

    def get_dataset_run(self, dataset_name: str, run_name: str) -> dict[str, Any]:
        ds = self.encode_segment(dataset_name)
        rn = self.encode_segment(run_name)
        return self._request("GET", f"/api/public/datasets/{ds}/runs/{rn}")

    def create_score(
        self,
        trace_id: str,
        name: str,
        value: float | str,
        observation_id: str | None = None,
        comment: str | None = None,
        data_type: str = "NUMERIC",
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "traceId": trace_id,
            "name": name,
            "value": value,
            "dataType": data_type,
        }
        if observation_id:
            payload["observationId"] = observation_id
        if comment:
            payload["comment"] = comment[:512]
        return self._request("POST", "/api/public/scores", payload=payload)

    def list_traces(
        self,
        tags: list[str] | None = None,
        name: str | None = None,
        user_id: str | None = None,
        session_id: str | None = None,
        from_timestamp: str | None = None,
        page: int = 1,
        limit: int = 50,
    ) -> dict[str, Any]:
        return self._request(
            "GET",
            "/api/public/traces",
            params={
                "tags": tags,
                "name": name,
                "userId": user_id,
                "sessionId": session_id,
                "fromTimestamp": from_timestamp,
                "page": page,
                "limit": limit,
            },
        )

    def get_trace(self, trace_id: str) -> dict[str, Any]:
        return self._request("GET", f"/api/public/traces/{self.encode_segment(trace_id)}")

    def list_scores(
        self,
        trace_id: str | None = None,
        name: str | None = None,
        page: int = 1,
        limit: int = 100,
    ) -> dict[str, Any]:
        params = {"traceId": trace_id, "name": name, "page": page, "limit": limit}
        try:
            res = self._request("GET", "/api/public/v2/scores", params=params)
        except LangfuseApiError as e:
            if e.status != 404:
                raise
            res = self._request("GET", "/api/public/scores", params=params)
        if trace_id and isinstance(res, dict) and isinstance(res.get("data"), list):
            res["data"] = [s for s in res["data"] if s.get("traceId") == trace_id]
        return res
