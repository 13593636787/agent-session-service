import json
import unittest
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class PrivateRecallFixtureTest(unittest.TestCase):
    def test_policy_matrix_has_balanced_expected_decisions(self):
        rows = [json.loads(line) for line in (ROOT / "evaluation/private_recall_policy_120.jsonl").read_text().splitlines()]
        self.assertEqual(len(rows), 120)
        self.assertEqual(len({row["id"] for row in rows}), 120)
        decisions = Counter(row["expected_skip"] for row in rows)
        self.assertEqual(decisions, {True: 60, False: 60})

    def test_quality_fixture_covers_quality_time_and_negative_paths(self):
        rows = [json.loads(line) for line in (ROOT / "evaluation/private_recall_quality_60.jsonl").read_text().splitlines()]
        self.assertEqual(len(rows), 60)
        self.assertEqual(len({row["id"] for row in rows}), 60)
        self.assertEqual(
            Counter(row["slice"] for row in rows),
            {"temporal": 16, "lexical": 12, "trigger": 12, "context": 8, "negative": 12},
        )
        self.assertTrue(all("expired_ids" in row for row in rows))
        self.assertTrue(any(row["expired_ids"] for row in rows if row["slice"] == "temporal"))
        self.assertTrue(all(row["expected"] == [] for row in rows if row["slice"] == "negative"))

    def test_passthrough_negative_fixture_covers_no_recall_classes(self):
        rows = [json.loads(line) for line in (ROOT / "evaluation/private_recall_passthrough_negative_60.jsonl").read_text().splitlines()]
        self.assertEqual(len(rows), 60)
        self.assertEqual(len({row["id"] for row in rows}), 60)
        self.assertEqual(
            Counter(row["slice"] for row in rows),
            {"social": 12, "conversation_control": 12, "immediate_action": 12, "transient_hypothetical": 12, "general_knowledge": 12},
        )
        self.assertTrue(all(row["expected"] == [] for row in rows))


if __name__ == "__main__":
    unittest.main()
