import unittest

from evaluate_task_modules import load_model_json

try:
    import json_repair  # noqa: F401
except ImportError as exc:
    JSON_REPAIR_AVAILABLE = False
    JSON_REPAIR_ERROR = exc
else:
    JSON_REPAIR_AVAILABLE = True
    JSON_REPAIR_ERROR = None


@unittest.skipUnless(
    JSON_REPAIR_AVAILABLE,
    f"json-repair evaluation dependency unavailable: {JSON_REPAIR_ERROR}",
)
class ModelJsonRecoveryTest(unittest.TestCase):
    def test_extra_array_closer_is_repaired_then_strictly_loaded(self):
        content = (
            '{"private":[{"operation":"upsert","target_ids":[],'
            '"text":"本周准备去泰山","recall_triggers":["泰山"],'
            '"validity_date":"","evidence":"本周准备去泰山"}]}]'
        )
        value, repaired = load_model_json(content)
        self.assertTrue(repaired)
        self.assertEqual(value["private"][0]["text"], "本周准备去泰山")

    def test_missing_array_closer_is_repaired(self):
        content = (
            '{"triggers":[],"merges":[{"source_ids":["c0","c1"],'
            '"text":"用户每周一练习钢琴","recall_triggers":["钢琴"]},'
            '"deletes":[]}'
        )
        value, repaired = load_model_json(content)
        self.assertTrue(repaired)
        self.assertEqual(value["merges"][0]["source_ids"], ["c0", "c1"])


if __name__ == "__main__":
    unittest.main()


class SplitOperationEvaluationTest(unittest.TestCase):
    def test_insert_and_update_match_legacy_expected_upserts(self):
        from evaluate_task_modules import check

        expected = {
            "operations": [
                {"operation": "upsert", "category": "device_aliases", "value": {"alias": "宝宝房", "map": "次卧"}, "id": ""},
                {"operation": "upsert", "category": "clarification_defaults", "value": {"command": "开灯", "clarify": "一楼"}, "id": "c0"},
            ]
        }
        output = {
            "shared": [
                {"operation": "insert", "category": "device_aliases", "value": {"alias": "宝宝房", "map": "次卧"}, "id": "", "evidence": "宝宝房就是次卧"},
                {"operation": "update", "category": "clarification_defaults", "value": {"command": "开灯", "clarify": "一楼"}, "id": "c0", "evidence": "以后开灯默认一楼"},
            ]
        }
        self.assertEqual(check("extract_public_memory", output, expected), [])


class TolerantStructureNormalizationTest(unittest.TestCase):
    def test_dream_hoists_misplaced_root_arrays(self):
        from evaluate_task_modules import normalize_task_output

        value = {
            "triggers": [{"id": "c0", "recall_triggers": ["糖尿病"]}, {"merges": [], "deletes": []}],
            "merges": [{"source_ids": ["c0", "c1"], "text": "合并", "recall_triggers": []}, {"deletes": []}],
        }
        output = normalize_task_output("dream_consolidate", value)
        self.assertEqual(len(output["triggers"]), 1)
        self.assertEqual(len(output["merges"]), 1)
        self.assertEqual(output["deletes"], [])

    def test_dream_hoists_nested_delete_and_normalizes_remaining_items(self):
        from evaluate_task_modules import normalize_task_output

        value = {
            "triggers": [],
            "merges": [
                {"source_ids": "c0", "text": "用户是中学教师"},
                {"deletes": [{"id": "c0", "evidence_seqs": "3"}]},
            ],
        }
        output = normalize_task_output("dream_consolidate", value)
        self.assertEqual(
            output["merges"],
            [{"source_ids": ["c0"], "text": "用户是中学教师", "recall_triggers": []}],
        )
        self.assertEqual(
            output["deletes"],
            [{"id": "c0", "evidence_seqs": [3]}],
        )

    def test_private_and_public_missing_fields_get_defaults(self):
        from evaluate_task_modules import normalize_task_output

        private = normalize_task_output("extract_private_memory", {"private": [{"operation": "update", "target_ids": ["c0"]}]})
        self.assertEqual(private["private"][0]["text"], "")
        self.assertEqual(private["private"][0]["evidence"], "")
        public = normalize_task_output("extract_public_memory", {"shared": [{"operation": "insert", "value": {"alias": "宝宝房", "map": "次卧"}}]})
        self.assertEqual(public["shared"][0]["category"], "device_aliases")
        self.assertEqual(public["shared"][0]["id"], "")
