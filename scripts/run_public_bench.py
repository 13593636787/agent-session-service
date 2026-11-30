#!/usr/bin/env python3
"""Run public histories through the unchanged service and NAS inference proxy.

No Gold facts are inserted into memory. Checkpoints support interruption/resume;
each question starts from an identical maintained SQLite snapshot.
"""
import argparse
from collections import Counter, defaultdict
from dataclasses import asdict
from datetime import datetime, timezone
import fcntl
import hashlib
import json
import os
import sqlite3
import shutil
from pathlib import Path
import sys
import time
import traceback

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "data/benchmarks/python"))
from public_bench.adapters import (date_value, digest_events, history, load_samples,
                                   pilot_ids, questions, sample_id)
from public_bench.runtime import Service, answer, append, save, snapshot, READER_PROMPT
from public_bench.scoring import BM25, lexical_proxy, load_locomo, locomo_score, paired_cluster_interval
from evaluate_live import stats


def sha(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def rows(path):
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def import_completed(source, destination, manifest):
    """Reuse only finished histories with an identical frozen evaluation setup."""
    prior = json.loads((source / "manifest.json").read_text())
    for key in ("protocol", "binary_sha256", "code_sha256", "model", "tracks",
                "faketime_sha256", "timezone", "maintenance_workers", "reader_prompt_sha256"):
        if prior.get(key) != manifest.get(key):
            raise RuntimeError("reuse_manifest_mismatch:" + key)
    for dataset, digest in prior["dataset_sha256"].items():
        if dataset in manifest["dataset_sha256"] and manifest["dataset_sha256"][dataset] != digest:
            raise RuntimeError("reuse_dataset_mismatch")
    selected = {tuple(v) for v in manifest["selected"]}
    imported = []
    for path in sorted(source.glob("samples/*/progress.json")):
        progress = json.loads(path.read_text())
        key = (progress["dataset"], progress["sample_id"])
        target = destination / "samples" / path.parent.name
        if progress["status"] != "complete" or key not in selected or target.exists():
            continue
        if sha(path.parent / "maintained.sqlite") != progress["maintained_sha256"]:
            raise RuntimeError("reuse_snapshot_hash_mismatch")
        matching = [r for r in rows(source / "answers.jsonl") if (r["dataset"], r["sample_id"]) == key]
        if len(matching) != progress["questions_total"] * len(manifest["tracks"]):
            raise RuntimeError("reuse_answers_incomplete")
        staging = target.with_name(target.name + ".importing")
        if staging.exists():
            shutil.rmtree(staging)
        shutil.copytree(path.parent, staging)
        combined = {(r["dataset"], r["question_id"], r["track"]): r
                    for r in rows(destination / "answers.jsonl")}
        for row in matching:
            row_key = (row["dataset"], row["question_id"], row["track"])
            if row_key in combined and combined[row_key] != row:
                raise RuntimeError("reuse_answer_conflict")
            combined[row_key] = row
        pending = destination / "answers.importing.jsonl"
        pending.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in combined.values()))
        pending.replace(destination / "answers.jsonl")
        staging.rename(target)
        imported.append(list(key))
    append(destination / "reuse.jsonl", {"source_manifest_sha256": sha(source / "manifest.json"),
                                        "imported": imported})


def summarize(directory):
    answers = rows(directory / "answers.jsonl")
    samples = [json.loads(path.read_text()) for path in sorted(directory.glob("samples/*/progress.json"))]
    reviews = {(s["dataset"], s["sample_id"]): s.get("state", {}).get("dead", {}).get("review", 0) for s in samples}
    summary = {"questions_by_track": {}, "independent_lme_judge": "not_configured",
               "official_leaderboard_submission": False}
    manifest_path = directory / "manifest.json"
    if manifest_path.exists():
        summary["selected_samples"] = len(json.loads(manifest_path.read_text())["selected"])
    groups = defaultdict(list)
    for row in answers:
        groups[(row["dataset"], row["track"])].append(row)
    for (dataset, track), values in groups.items():
        key = dataset + ":" + track
        score_key = "upstream_locomo_score" if dataset == "locomo" else "token_f1_proxy"
        categories = defaultdict(list)
        for row in values:
            categories[str(row["category"])].append(row.get(score_key, 0))
        summary["questions_by_track"][key] = {
            "answered": len(values), "failures": sum(r["status"] in ("system_failure", "unsupported") for r in values),
            "maintenance_affected_questions": sum(reviews.get((r["dataset"], r["sample_id"]), 0) > 0
                                                  for r in values) if track == "service" else 0,
            "metric": score_key, "mean": sum(r.get(score_key, 0) for r in values) / len(values),
            "category": {k: {"n": len(v), "mean": sum(v)/len(v)} for k, v in categories.items()},
            "retrieval_latency": stats([r["recall_ms"] for r in values if "recall_ms" in r]),
            "reader_latency": stats([r["reader_ms"] for r in values if "reader_ms" in r]),
            "degraded": sum(r.get("recall", {}).get("degraded", False) for r in values),
            "recall_skipped_by_policy": sum(r.get("recall", {}).get("retrieval_required") is False for r in values),
            "empty_evidence": sum(not r.get("evidence", "") for r in values)}
        if dataset == "locomo":
            answerable = [r for r in values if r["category"] != 5]
            summary["questions_by_track"][key]["answerable_categories_1_to_4"] = {
                "n": len(answerable), "mean": sum(r.get(score_key, 0) for r in answerable) / max(len(answerable), 1)}
    summary["samples"] = samples
    summary["paired_service_minus_bm25"] = {
        dataset: paired_cluster_interval([r for r in answers if r["dataset"] == dataset])
        for dataset in {r["dataset"] for r in answers}}
    save(directory / "summary.json", summary)
    # Exact LongMemEval upstream input format; no self-judge substitution.
    for track in {r["track"] for r in answers if r["dataset"] == "longmemeval"}:
        path = directory / ("longmemeval-" + track + "-hypotheses.jsonl")
        with path.open("w") as out:
            for row in answers:
                if row["dataset"] == "longmemeval" and row["track"] == track:
                    out.write(json.dumps({"question_id": row["question_id"],
                                          "hypothesis": row.get("prediction", "")}) + "\n")
    return summary


def run_sample(args, dataset, sample, model, metric):
    ident = sample_id(sample, dataset)
    directory = args.output / "samples" / (dataset + "-" + ident)
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    progress_path, saved = directory / "progress.json", directory / "maintained.sqlite"
    progress = json.loads(progress_path.read_text()) if progress_path.exists() else {
        "dataset": dataset, "sample_id": ident, "next_event": 0, "status": "pending",
        "ingestion_seconds": 0}
    if progress["status"] == "complete":
        return
    try:
        events = history(sample, dataset)
    except ValueError as error:
        progress.update({"status": "unsupported", "error": str(error),
                         "questions_total": len(questions(sample, dataset))})
        save(progress_path, progress)
        existing = {(r["question_id"], r["track"]) for r in rows(args.output / "answers.jsonl")
                    if r["dataset"] == dataset}
        for question in questions(sample, dataset):
            for track in args.tracks:
                if (question["id"], track) not in existing:
                    append(args.output / "answers.jsonl", {"dataset": dataset, "sample_id": ident,
                        "question_id": question["id"], "category": question["category"], "track": track,
                        "status": "unsupported", "error": str(error), "prediction": ""})
        summarize(args.output)
        return
    signature = digest_events(events)
    if progress.get("history_sha256", signature) != signature:
        raise RuntimeError("history_adapter_changed_during_run")
    progress.update({"history_sha256": signature, "events_total": len(events),
                     "adaptations": dict(Counter(e.adaptation for e in events if e.adaptation)),
                     "source_ids": len({v for e in events for v in e.source_ids}),
                     "questions_total": len(questions(sample, dataset))})
    save(directory / "history.json", [asdict(e) for e in events])
    instant = date_value(events[0].date, dataset)
    if (directory / "session.sqlite").exists() and not saved.exists():
        with sqlite3.connect(directory / "session.sqlite") as db:
            last = db.execute("SELECT MAX(MAX(updated_at_ms,next_at_ms)) FROM jobs").fetchone()[0]
        if last:
            instant = datetime.fromtimestamp(last / 1000, timezone.utc)
    service = Service(directory, model, args.binary, args.faketime, instant)
    try:
        if not saved.exists():
            service.start()
            old_date = events[progress["next_event"]-1].date if progress["next_event"] else None
            # Drain an interrupted write before advancing the event clock.
            if progress["next_event"]:
                service.drain(args.drain_timeout)
            progress["status"] = "ingesting"
            for index in range(progress["next_event"], len(events)):
                event = events[index]
                if event.date != old_date:
                    service.drain(args.drain_timeout)
                    service.set_time(date_value(event.date, dataset))
                    old_date = event.date
                started = time.monotonic()
                result, elapsed = service.call("/v1/messages", event.body())
                state = service.drain(args.drain_timeout)
                # This validates interception of Rust's SystemTime, not just Python.
                source_ms = date_value(event.date, dataset).timestamp() * 1000
                if not source_ms - 2000 <= state["last_created_at_ms"] < source_ms + 86400000:
                    raise RuntimeError("daemon_event_clock_not_intercepted")
                append(directory / "ingestion.jsonl", {"event": index, "write_ms": elapsed,
                    "wall_ms": round((time.monotonic()-started)*1000, 2), "state": state})
                progress["ingestion_seconds"] += time.monotonic() - started
                progress.update({"next_event": index + 1, "state": state})
                save(progress_path, progress)
                if index % 10 == 0 or index == len(events)-1:
                    print(json.dumps({"dataset": dataset, "sample": ident, "ingested": index+1,
                                      "total": len(events), "tiers": state["tiers"], "dead": state["dead"]}), flush=True)
            service.drain(args.drain_timeout)
            service.stop()
            snapshot(service.database, saved)
            progress["status"] = "answering"
            progress["maintained_sha256"] = sha(saved)
            save(progress_path, progress)
        completed = {(r["question_id"], r["track"]) for r in rows(args.output / "answers.jsonl")
                     if r["dataset"] == dataset}
        documents = [f"[{e.date}] {e.role}: {e.content}" for e in events if e.source_ids]
        bm25 = BM25(documents)
        recent, size = [], 0
        for document in reversed(documents):
            if size + len(document.encode()) + 1 > 4096:
                break
            recent.insert(0, document)
            size += len(document.encode()) + 1
        for question in questions(sample, dataset):
            for track in args.tracks:
                if (question["id"], track) in completed:
                    continue
                row = {"dataset": dataset, "sample_id": ident, "question_id": question["id"],
                       "category": question["category"], "question": question["question"],
                       "track": track, "status": "ok"}
                row["maintenance_review_jobs"] = progress.get("state", {}).get("dead", {}).get("review", 0)
                try:
                    started = time.monotonic()
                    if track == "service":
                        service.restore(saved, date_value(question["date"], dataset))
                        # Fresh query thread: history spans sessions; no oracle thread selection.
                        recall, elapsed = service.call("/v1/memory/private/recall", {
                            "thread_id": "benchmark-query", "query": question["question"]})
                        row.update({"recall_ms": elapsed, "recall": recall})
                        facts = recall.get("profile", []) + recall.get("memories", [])
                        records = []
                        for memory in facts:
                            record = {"text": memory["text"]}
                            for field in ("created_at_ms", "updated_at_ms"):
                                if field in memory:
                                    record[field.removesuffix("_ms")] = datetime.fromtimestamp(
                                        memory[field] / 1000, timezone.utc).isoformat()
                            records.append(record)
                        evidence = "\n".join(json.dumps(record, ensure_ascii=False) for record in records)
                        service.stop()
                    elif track == "bm25":
                        evidence = bm25.retrieve(question["question"])
                        row["recall_ms"] = round((time.monotonic()-started)*1000, 2)
                    elif track == "recent":
                        evidence = "\n".join(recent)
                    else:
                        evidence = ""
                    row["evidence"] = evidence
                    row["evidence_bytes"] = len(evidence.encode())
                    row["prediction"], row["reader_ms"] = answer(model, question["question"], evidence, question["date"])
                    if dataset == "locomo":
                        row["upstream_locomo_score"] = locomo_score(metric, question, row["prediction"])
                    else:
                        row.update(lexical_proxy(row["prediction"], question["answer"]))
                        row["official_score"] = None
                    if track == "service" and row["maintenance_review_jobs"]:
                        row["status"] = "maintenance_degraded"
                except Exception as error:
                    row.update({"status": "system_failure", "error": type(error).__name__ + ":" + str(error),
                                "prediction": ""})
                    service.stop()
                append(args.output / "answers.jsonl", row)
            summarize(args.output)
            print(json.dumps({"dataset": dataset, "sample": ident, "question_done": question["id"]}), flush=True)
        progress["status"] = "complete"
        save(progress_path, progress)
    except Exception as error:
        progress.update({"status": "blocked", "error": type(error).__name__ + ":" + str(error)})
        save(progress_path, progress)
        raise
    finally:
        service.close()
        summarize(args.output)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--dataset", choices=["locomo", "longmemeval", "both"], default="both")
    p.add_argument("--suite", choices=["pilot", "full"], default="pilot")
    p.add_argument("--sample-id", action="append", default=[])
    p.add_argument("--data", type=Path, default=ROOT / "data/benchmarks")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--model-ready", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    p.add_argument("--faketime", type=Path, default=ROOT / "data/benchmarks/libfaketime/src/libfaketimeMT.so.1")
    p.add_argument("--tracks", nargs="+", choices=["service", "bm25", "recent", "none"], default=["service", "bm25", "recent", "none"])
    p.add_argument("--drain-timeout", type=int, default=360)
    p.add_argument("--reuse-run", type=Path, action="append", default=[])
    args = p.parse_args()
    os.umask(0o077)
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    # Prevent simultaneous benchmark runners from multiplying model concurrency.
    lock = (ROOT / "data/benchmarks/runner.lock").open("a+")
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    model = json.loads(args.model_ready.read_text())
    if model.get("openid_env"):
        raise SystemExit("Use a local proxy ready file without identity credentials")
    datasets = ["locomo", "longmemeval"] if args.dataset == "both" else [args.dataset]
    selected, data_hashes = [], {}
    for dataset in datasets:
        samples, path = load_samples(args.data, dataset)
        data_hashes[dataset] = sha(path)
        ids = args.sample_id or (pilot_ids(samples, dataset) if args.suite == "pilot" else None)
        selected.extend((dataset, s) for s in samples if ids is None or sample_id(s, dataset) in ids)
    if not selected:
        raise SystemExit("No selected samples")
    code_paths = [*ROOT.glob("src/**/*.rs"), *ROOT.glob("src/**/*.sql"), *ROOT.glob("prompts/*.md"),
                  *ROOT.glob("config/*.toml"), *ROOT.glob("scripts/public_bench/*.*"), Path(__file__),
                  ROOT / "Cargo.toml", ROOT / "Cargo.lock", ROOT / "scripts/evaluate_live.py"]
    manifest = {"protocol": 1, "dataset_sha256": data_hashes, "binary_sha256": sha(args.binary),
                "code_sha256": {str(v.relative_to(ROOT)): sha(v) for v in sorted(code_paths)},
                "model": model["model"], "tracks": args.tracks,
                "faketime_sha256": sha(args.faketime), "timezone": "UTC",
                "maintenance_workers": 1, "reader_prompt_sha256": hashlib.sha256(READER_PROMPT.encode()).hexdigest(),
                "selected": [[d, sample_id(s, d)] for d, s in selected]}
    manifest_path = args.output / "manifest.json"
    if manifest_path.exists() and json.loads(manifest_path.read_text()) != manifest:
        raise SystemExit("Frozen manifest differs; use a new output directory")
    save(manifest_path, manifest)
    for path in code_paths:
        dest = args.output / "frozen-source" / path.relative_to(ROOT)
        dest.parent.mkdir(parents=True, exist_ok=True)
        if not dest.exists():
            shutil.copyfile(path, dest)
    for source in args.reuse_run:
        import_completed(source.resolve(), args.output, manifest)
    metric = load_locomo(args.data / "locomo/task_eval/evaluation.py") if "locomo" in datasets else None
    save(args.output / "run-state.json", {"status": "running", "pid": os.getpid(), "selected": len(selected)})
    try:
        for dataset, sample in selected:
            run_sample(args, dataset, sample, model, metric)
        save(args.output / "run-state.json", {"status": "complete", "selected": len(selected)})
    except (Exception, KeyboardInterrupt) as error:
        save(args.output / "run-state.json", {"status": "interrupted" if isinstance(error, KeyboardInterrupt) else "blocked",
             "error": type(error).__name__ + ":" + str(error)})
        traceback.print_exc()
        return 1
    finally:
        summarize(args.output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
