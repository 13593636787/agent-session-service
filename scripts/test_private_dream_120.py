import unittest
from collections import Counter

from evaluate_private_dream_e2e_120 import (
    DREAM_FIXTURE,
    PRIVATE_FIXTURE,
    check_private,
    load_fixture,
    trigger_errors,
)


class PrivateDreamFixtureContractTest(unittest.TestCase):
    def test_fixture_counts_groups_and_namespaces(self):
        private = load_fixture(PRIVATE_FIXTURE)
        dream = load_fixture(DREAM_FIXTURE)
        self.assertEqual(len(private), 120)
        self.assertEqual(len(dream), 120)
        self.assertFalse({row["id"] for row in private} & {row["id"] for row in dream})
        self.assertEqual(
            Counter(row["group"] for row in private),
            {
                "noise": 14, "insert": 20, "update": 15, "delete": 15,
                "noop": 10, "triggers": 15, "validity": 18,
                "postfilter": 3, "mixed": 10,
            },
        )
        self.assertEqual(
            Counter(row["group"] for row in dream),
            {"conflict": 20, "merge": 40, "trigger": 25, "preserve": 20, "mixed": 15},
        )

    def test_filter_contract_distribution_covers_positive_and_negative_paths(self):
        private = load_fixture(PRIVATE_FIXTURE)
        self.assertEqual(sum(row["expected"]["no_information"] for row in private), 4)
        self.assertEqual(sum(not row["expected"]["no_information"] for row in private), 116)
        self.assertEqual(sum(row["expected"]["admits"] for row in private), 112)
        self.assertEqual(sum(not row["expected"]["admits"] for row in private), 8)

    def test_trigger_quality_catches_text_overlap_relevance_and_forbidden_terms(self):
        entries = [{"text": "用户有糖尿病", "recall_triggers": ["糖尿病", "火星旅游"]}]
        failures = trigger_errors(entries, [{
            "entry_contains": "糖尿病",
            "required_any": ["健康"],
            "forbid": ["火星旅游"],
        }])
        self.assertIn("trigger_relevance_missing", failures)
        self.assertIn("trigger_forbidden", failures)
        self.assertIn("trigger_present_in_text", failures)

    def test_private_no_model_failure_is_observable(self):
        case = {
            "input": {"memory": []},
            "expected": {"no_information": True, "admits": False, "no_model": True, "no_change": True},
        }
        self.assertIn("unexpected_model_call", check_private(case, {"memory": []}, [{"raw": "call"}]))


if __name__ == "__main__":
    unittest.main()
