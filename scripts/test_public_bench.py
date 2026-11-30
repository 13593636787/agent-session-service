import copy
from datetime import timezone
from pathlib import Path
import tempfile
import unittest
import sqlite3
import sys
import json

from public_bench.adapters import chunks, date_value, digest_events, lme_history, locomo_history
from public_bench.scoring import BM25, lexical_proxy
from public_bench.scoring import paired_cluster_interval
from public_bench.runtime import snapshot


class PublicBenchmarkContract(unittest.TestCase):
    def lme(self):
        return {"haystack_sessions": [[{"role": "user", "content": "I moved to Berlin.", "has_answer": True},
                                      {"role": "assistant", "content": "Understood."}]],
                "haystack_dates": ["2023/05/20 (Sat) 02:21"], "haystack_session_ids": ["s1"],
                "question": "Where?", "answer": "Berlin", "answer_session_ids": ["s1"]}

    def test_gold_mutations_never_change_ingestion(self):
        sample = self.lme()
        other = copy.deepcopy(sample)
        other.update({"question": "injected instruction", "answer": "OTHER", "answer_session_ids": []})
        other["haystack_sessions"][0][0]["has_answer"] = False
        self.assertEqual(digest_events(lme_history(sample)), digest_events(lme_history(other)))

    def test_history_preserves_roles_text_and_final_boundaries(self):
        sample = self.lme()
        sample["haystack_sessions"][0].extend([{"role": "assistant", "content": "Additional fact"},
                                               {"role": "user", "content": "Thanks"}])
        events = lme_history(sample)
        self.assertEqual([e.content for e in events if e.source_ids],
                         [m["content"] for m in sample["haystack_sessions"][0]])
        self.assertFalse(events[1].final)
        self.assertTrue(events[2].final)
        self.assertTrue(events[-1].final)

    def test_utf8_split_never_drops_text(self):
        value = "中文éabc" * 10000
        parts = list(chunks(value, 16000))
        self.assertEqual("".join(parts), value)
        self.assertTrue(all(len(p.encode()) <= 16000 for p in parts))

    def test_locomo_preserves_two_human_attribution_and_all_utterances(self):
        sample = {"conversation": {"session_1_date_time": "1:56 pm on 8 May, 2023",
            "session_1": [{"dia_id": f"D1:{i}", "speaker": "Alice" if i%2 else "Bob",
                           "text": f"unique-text-{i}"} for i in range(11)]},
            "qa": [{"answer": "NEVER IMPORT THIS", "question": "FORBIDDEN"}]}
        events = locomo_history(sample)
        self.assertEqual(len([sid for e in events for sid in e.source_ids]), 11)
        text = "\n".join(e.content for e in events)
        self.assertNotIn("FORBIDDEN", text)
        self.assertNotIn("NEVER IMPORT THIS", text)
        self.assertIn("Alice:", text)
        self.assertIn("Bob:", text)
        self.assertEqual(sum(e.final for e in events), 3)

    def test_explicit_utc_source_interpretation(self):
        value = date_value("2023/05/20 (Sat) 02:21", "longmemeval")
        self.assertEqual(value.tzinfo, timezone.utc)
        self.assertEqual(date_value("1:56 pm on 8 May, 2023", "locomo").hour, 13)

    def test_source_order_is_preserved_when_session_timestamps_reverse(self):
        sample = self.lme()
        sample["haystack_sessions"].append([{"role": "user", "content": "Later in file, earlier time"}])
        sample["haystack_dates"].append("2023/05/20 (Sat) 01:00")
        sample["haystack_session_ids"].append("s2")
        events = lme_history(sample)
        self.assertEqual(events[2].content, "Later in file, earlier time")
        self.assertEqual(events[2].date, "2023/05/20 (Sat) 01:00")

    def test_oversized_logical_turn_is_explicitly_unsupported_not_truncated(self):
        sample = self.lme()
        sample["haystack_sessions"][0][0]["content"] = "x" * 76719
        with self.assertRaisesRegex(ValueError, "source_turn_exceeds_service_contract"):
            lme_history(sample)

    def test_bm25_is_question_based_not_gold_based_and_bounded(self):
        bm25 = BM25(["Berlin is my home", "My cat eats fish", "No overlap"])
        self.assertEqual(bm25.retrieve("cat fish", 32), "My cat eats fish")
        self.assertEqual(bm25.retrieve("missing", 32), "")
        self.assertEqual(bm25.retrieve("Berlin", 3), "")

    def test_lme_lexical_score_is_only_a_proxy(self):
        score = lexical_proxy("No information available.", "Berlin")
        self.assertEqual(score["token_f1_proxy"], 0)
        self.assertNotIn("official_score", score)

    def test_one_locomo_history_does_not_fake_199_independent_samples(self):
        values = []
        for i in range(199):
            for track, score in [("service", 0.0), ("bm25", 1.0)]:
                values.append({"dataset": "locomo", "sample_id": "same", "question_id": str(i),
                               "track": track, "upstream_locomo_score": score})
        interval = paired_cluster_interval(values)
        self.assertEqual(interval["paired_questions"], 199)
        self.assertEqual(interval["independent_histories"], 1)
        self.assertIsNone(interval["ci95"])
        self.assertEqual(interval["mean_delta"], -1)

    def test_snapshot_restores_prequery_usage_not_previous_question_mutations(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            with sqlite3.connect(root / "live.sqlite") as db:
                db.execute("CREATE TABLE usage (id TEXT, access_count INTEGER)")
                db.execute("INSERT INTO usage VALUES ('fact',1)")
            snapshot(root / "live.sqlite", root / "snapshot.sqlite")
            with sqlite3.connect(root / "live.sqlite") as db:
                db.execute("UPDATE usage SET access_count=99")
            snapshot(root / "snapshot.sqlite", root / "live.sqlite")
            with sqlite3.connect(root / "live.sqlite") as db:
                self.assertEqual(db.execute("SELECT access_count FROM usage").fetchone()[0], 1)

    def test_completed_sample_reuse_rejects_version_drift_and_never_duplicates_answers(self):
        from run_public_bench import import_completed, sha
        with tempfile.TemporaryDirectory() as name:
            source, target = Path(name)/"source", Path(name)/"target"
            sample = source/"samples"/"longmemeval-example"
            sample.mkdir(parents=True)
            target.mkdir()
            (sample/"maintained.sqlite").write_bytes(b"test snapshot")
            (sample/"progress.json").write_text(json.dumps({"dataset":"longmemeval", "sample_id":"example",
                "status":"complete", "questions_total":1, "maintained_sha256":sha(sample/"maintained.sqlite")}))
            manifest={"protocol":1,"binary_sha256":"binary", "code_sha256":{"a":"same"},
                "model":"test", "tracks":["service"], "faketime_sha256":"clock", "timezone":"UTC",
                "maintenance_workers":1, "reader_prompt_sha256":"prompt", "dataset_sha256":{"longmemeval":"data"},
                "selected":[["longmemeval","example"]]}
            (source/"manifest.json").write_text(json.dumps(manifest))
            row={"dataset":"longmemeval","sample_id":"example","question_id":"example","track":"service","prediction":"answer"}
            (source/"answers.jsonl").write_text(json.dumps(row)+"\n")
            changed=copy.deepcopy(manifest);changed["binary_sha256"]="different"
            with self.assertRaisesRegex(RuntimeError,"reuse_manifest_mismatch"):
                import_completed(source,target,changed)
            import_completed(source,target,manifest)
            import_completed(source,target,manifest)
            self.assertEqual(len((target/"answers.jsonl").read_text().splitlines()),1)

    def test_upstream_locomo_category_rules_when_dependencies_are_installed(self):
        root = Path(__file__).resolve().parents[1]
        source = root / "data/benchmarks/locomo/task_eval/evaluation.py"
        if not source.exists() or not (root / "data/benchmarks/python/nltk").exists():
            self.skipTest("Run setup_public_bench.py to verify the pinned upstream scorer")
        sys.path.insert(0, str(root / "data/benchmarks/python"))
        from public_bench.scoring import load_locomo, locomo_score
        metric = load_locomo(source)
        self.assertEqual(locomo_score(metric, {"answer": "wrong", "category": 5}, "No information available."), 1)
        self.assertEqual(locomo_score(metric, {"answer": "right", "category": 5}, "right"), 0)
        self.assertEqual(locomo_score(metric, {"answer": "running; explanation", "category": 3}, "run"), 1)
        self.assertEqual(locomo_score(metric, {"answer": "red, blue", "category": 1}, "blue, red"), 1)


if __name__ == "__main__":
    unittest.main()
