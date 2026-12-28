#!/usr/bin/env python3
"""Langfuse Prompt Management CLI for agent-session-service.

Manages all 14 prompt families (7 tasks x 2 prompt languages: zh/en) with
content-hash idempotency, version history, label promotion, and atomic rollback.

Usage:
  python3 scripts/langfuse_prompts.py check
  python3 scripts/langfuse_prompts.py push --version both
  python3 scripts/langfuse_prompts.py list
  python3 scripts/langfuse_prompts.py diff --version v2 --label production
  python3 scripts/langfuse_prompts.py promote --task extract_private_memory --lang zh --version 2 --label production
  python3 scripts/langfuse_prompts.py rollback --task all --lang all --to-version 1
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import sys
from pathlib import Path
from typing import Any

from langfuse_client import LangfuseApiError, LangfuseClient, REPO_ROOT

TASKS = [
    "extract_public_memory",
    "extract_private_memory",
    "select_memory",
    "dream_consolidate",
    "search_plan",
    "note_refine",
    "note_compress",
]
PROMPT_LANGS = ["zh", "en"]


def local_prompt_path(version: str, task: str, lang: str) -> Path:
    base = REPO_ROOT / "prompts"
    if version == "v1":
        return (base / f"{task}.md") if lang == "zh" else (base / "en" / f"{task}.md")
    if version == "v2":
        return (base / "v2" / f"{task}.md") if lang == "zh" else (base / "v2" / "en" / f"{task}.md")
    raise ValueError(f"unsupported version: {version}")


def prompt_name(prefix: str, task: str, lang: str) -> str:
    return f"{prefix}/{task}/{lang}"


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()[:16]


def resolve_targets(task_arg: str, lang_arg: str) -> list[tuple[str, str]]:
    tasks = TASKS if task_arg == "all" else [task_arg]
    langs = PROMPT_LANGS if lang_arg == "all" else [lang_arg]
    for t in tasks:
        if t not in TASKS:
            raise SystemExit(f"unknown task: {t} (valid: {', '.join(TASKS)})")
    for l in langs:
        if l not in PROMPT_LANGS:
            raise SystemExit(f"unknown lang: {l} (valid: zh, en, all)")
    return [(t, l) for t in tasks for l in langs]


def cmd_check(client: LangfuseClient, _args: argparse.Namespace) -> int:
    health = client.health()
    projects = client.projects()
    print(
        json.dumps(
            {
                "host": client.host,
                "health": health,
                "projects": [{"id": p.get("id"), "name": p.get("name")} for p in projects],
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def cmd_push(client: LangfuseClient, args: argparse.Namespace) -> int:
    versions = ["v1", "v2"] if args.version == "both" else [args.version]
    targets = resolve_targets(args.task, args.lang)
    summary: list[dict[str, Any]] = []
    for ver in versions:
        for task, lang in targets:
            path = local_prompt_path(ver, task, lang)
            text = path.read_text(encoding="utf-8")
            name = prompt_name(args.prefix, task, lang)
            digest = sha256_text(text)
            primary_label = "v1-archived" if ver == "v1" else "v2"
            labels = ["v1-archived"] if ver == "v1" else ["v2", args.label]
            existing_match: dict[str, Any] | None = None
            for probe_label in (primary_label, args.label, "latest"):
                try:
                    cand = client.get_prompt(name, label=probe_label)
                    if cand and cand.get("prompt") == text:
                        existing_match = cand
                        break
                except LangfuseApiError as e:
                    if e.status != 404:
                        raise
            if existing_match is not None:
                cur_ver = int(existing_match.get("version", 0))
                cur_labels = set(existing_match.get("labels") or [])
                if not set(labels).issubset(cur_labels):
                    merged = sorted(cur_labels.union(labels))
                    client.update_prompt_labels(name, cur_ver, merged)
                    action = "relabeled"
                else:
                    action = "unchanged"
                summary.append(
                    {
                        "name": name,
                        "local_version": ver,
                        "langfuse_version": cur_ver,
                        "action": action,
                        "labels": labels,
                        "sha256": digest,
                    }
                )
                if not args.json:
                    print(f"[{action:9}] {name} ({ver}) -> v{cur_ver} labels={labels}")
                continue
            created = client.create_prompt(
                name=name,
                prompt=text,
                labels=labels,
                config={
                    "task": task,
                    "prompt_lang": lang,
                    "local_suite": ver,
                    "sha256": digest,
                    "source_file": str(path.relative_to(REPO_ROOT)),
                },
                tags=["agent-session-service", f"task:{task}", f"lang:{lang}", f"suite:{ver}"],
                commit_message=f"Sync {ver} prompt for {task}/{lang} (sha256:{digest})",
            )
            new_ver = created.get("version")
            summary.append(
                {
                    "name": name,
                    "local_version": ver,
                    "langfuse_version": new_ver,
                    "action": "created",
                    "labels": labels,
                    "sha256": digest,
                }
            )
            if not args.json:
                print(f"[created  ] {name} ({ver}) -> v{new_ver} labels={labels}")
    if args.json:
        print(json.dumps(summary, ensure_ascii=False, indent=2))
    return 0


def cmd_list(client: LangfuseClient, args: argparse.Namespace) -> int:
    rows: list[dict[str, Any]] = []
    for task, lang in resolve_targets(args.task, args.lang):
        name = prompt_name(args.prefix, task, lang)
        prod_ver = None
        latest_ver = None
        labels: list[str] = []
        try:
            p = client.get_prompt(name, label=args.label)
            prod_ver = p.get("version")
            labels = list(p.get("labels") or [])
        except LangfuseApiError as e:
            if e.status != 404:
                raise
        try:
            lt = client.get_prompt(name, label="latest")
            latest_ver = lt.get("version")
        except LangfuseApiError as e:
            if e.status != 404:
                raise
        rows.append(
            {
                "name": name,
                f"{args.label}_version": prod_ver,
                "latest_version": latest_ver,
                "labels": labels,
            }
        )
    if args.json:
        print(json.dumps(rows, ensure_ascii=False, indent=2))
    else:
        print(f"{'PROMPT NAME':45} {args.label.upper():10} {'LATEST':8} LABELS")
        for r in rows:
            pv = str(r[f"{args.label}_version"] or "-")
            lv = str(r["latest_version"] or "-")
            print(f"{r['name']:45} {pv:10} {lv:8} {','.join(r['labels'])}")
    return 0


def cmd_diff(client: LangfuseClient, args: argparse.Namespace) -> int:
    diffs = 0
    for task, lang in resolve_targets(args.task, args.lang):
        name = prompt_name(args.prefix, task, lang)
        local_text = local_prompt_path(args.version, task, lang).read_text(encoding="utf-8")
        try:
            remote = client.get_prompt(name, label=args.label)
            remote_text = str(remote.get("prompt", ""))
            remote_ver = remote.get("version")
        except LangfuseApiError as e:
            if e.status == 404:
                print(f"[MISSING IN LANGFUSE] {name} (label={args.label})")
                diffs += 1
                continue
            raise
        if local_text == remote_text:
            print(f"[MATCH] {name} (local {args.version} == langfuse v{remote_ver} [{args.label}])")
            continue
        diffs += 1
        print(f"[DIFF ] {name} (langfuse v{remote_ver} [{args.label}] vs local {args.version})")
        for line in difflib.unified_diff(
            remote_text.splitlines(),
            local_text.splitlines(),
            fromfile=f"langfuse:{name}@v{remote_ver}",
            tofile=f"local:{args.version}:{task}/{lang}",
            lineterm="",
        ):
            print("  " + line)
    return 1 if diffs and args.fail_on_diff else 0


def cmd_promote(client: LangfuseClient, args: argparse.Namespace) -> int:
    rows: list[dict[str, Any]] = []
    for task, lang in resolve_targets(args.task, args.lang):
        name = prompt_name(args.prefix, task, lang)
        existing = client.get_prompt(name, version=args.version)
        cur_labels = set(existing.get("labels") or [])
        cur_labels.add(args.label)
        client.update_prompt_labels(name, args.version, sorted(cur_labels))
        rows.append({"name": name, "promoted_version": args.version, "labels": sorted(cur_labels)})
        if not args.json:
            print(f"[promoted ] {name} v{args.version} -> labels={sorted(cur_labels)}")
    if args.json:
        print(json.dumps(rows, ensure_ascii=False, indent=2))
    return 0


def cmd_rollback(client: LangfuseClient, args: argparse.Namespace) -> int:
    rows: list[dict[str, Any]] = []
    for task, lang in resolve_targets(args.task, args.lang):
        name = prompt_name(args.prefix, task, lang)
        if args.to_version is not None:
            target = client.get_prompt(name, version=args.to_version)
        else:
            target = client.get_prompt(name, label=args.to_label)
        ver = int(target["version"])
        cur_labels = set(target.get("labels") or [])
        cur_labels.add(args.label)
        client.update_prompt_labels(name, ver, sorted(cur_labels))
        rows.append({"name": name, "label": args.label, "rolled_back_to_version": ver, "labels": sorted(cur_labels)})
        if not args.json:
            print(f"[rolledbk ] {name} -> label '{args.label}' pinned to v{ver}")
    if args.json:
        print(json.dumps(rows, ensure_ascii=False, indent=2))
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--prefix", default="agent-session")
    ap.add_argument("--json", action="store_true")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_check = sub.add_parser("check")
    p_check.add_argument("--json", action="store_true", default=argparse.SUPPRESS)

    p_push = sub.add_parser("push")
    p_push.add_argument("--version", choices=["v1", "v2", "both"], default="both")
    p_push.add_argument("--task", default="all")
    p_push.add_argument("--lang", default="all")
    p_push.add_argument("--label", default="production")
    p_push.add_argument("--json", action="store_true", default=argparse.SUPPRESS)

    p_list = sub.add_parser("list")
    p_list.add_argument("--task", default="all")
    p_list.add_argument("--lang", default="all")
    p_list.add_argument("--label", default="production")
    p_list.add_argument("--json", action="store_true", default=argparse.SUPPRESS)

    p_diff = sub.add_parser("diff")
    p_diff.add_argument("--version", choices=["v1", "v2"], default="v2")
    p_diff.add_argument("--task", default="all")
    p_diff.add_argument("--lang", default="all")
    p_diff.add_argument("--label", default="production")
    p_diff.add_argument("--fail-on-diff", action="store_true")
    p_diff.add_argument("--json", action="store_true", default=argparse.SUPPRESS)

    p_prom = sub.add_parser("promote")
    p_prom.add_argument("--task", default="all")
    p_prom.add_argument("--lang", default="all")
    p_prom.add_argument("--version", type=int, required=True)
    p_prom.add_argument("--label", default="production")
    p_prom.add_argument("--json", action="store_true", default=argparse.SUPPRESS)

    p_rb = sub.add_parser("rollback")
    p_rb.add_argument("--task", default="all")
    p_rb.add_argument("--lang", default="all")
    p_rb.add_argument("--to-version", type=int, default=None)
    p_rb.add_argument("--to-label", default="v1-archived")
    p_rb.add_argument("--label", default="production")
    p_rb.add_argument("--json", action="store_true", default=argparse.SUPPRESS)

    args = ap.parse_args()
    client = LangfuseClient()
    handlers = {
        "check": cmd_check,
        "push": cmd_push,
        "list": cmd_list,
        "diff": cmd_diff,
        "promote": cmd_promote,
        "rollback": cmd_rollback,
    }
    return handlers[args.cmd](client, args)


if __name__ == "__main__":
    sys.exit(main())
