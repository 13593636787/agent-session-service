import unittest
from note_fidelity import compression_fidelity, refinement_contains


class NoteFidelity(unittest.TestCase):
    def test_old_note_cannot_mask_a_missing_new_refinement_fact(self):
        summary = {'through_seq': 4, 'document': {'refined': [
            {'last_seq': 2, 'text': '采购预算720元，尚未下单'},
            {'last_seq': 4, 'text': '采购预算720元'},
        ]}}
        self.assertFalse(refinement_contains(summary, ['720', '尚未下单']))
        summary['document']['refined'][-1]['text'] += '，尚未下单'
        self.assertTrue(refinement_contains(summary, ['720', '尚未下单']))
        summary['through_seq'] = 6
        self.assertFalse(refinement_contains(summary, ['720']))

    def test_current_append_cannot_mask_missing_old_subject(self):
        source = "项目梧桐会议在北馆，时间14:20，预算700元，尚未完成。"
        compressed = "会议安排每日14:20，每场预算700元。"
        result = compression_fidelity(source, compressed, [["梧桐", "北馆", "14:20", "700", "未完成"]], ["每日", "每场"])
        self.assertFalse(result["passed"])
        self.assertEqual(result["introduced_qualifiers"], ["每日", "每场"])

    def test_same_paragraph_preserves_binding_and_negation(self):
        source = "药箱在储物间，不在厨房。复诊时间09:10，地点松林诊所。"
        good = "药箱放储物间，不在厨房。\n复诊在松林诊所，时间09:10。"
        groups = [["药箱", "储物间", "不在厨房"], ["复诊", "松林诊所", "09:10"]]
        self.assertTrue(compression_fidelity(source, good, groups)["passed"])
        bad = "药箱在松林诊所，时间09:10。\n复诊在储物间，不在厨房。"
        self.assertFalse(compression_fidelity(source, bad, groups)["passed"])

    def test_number_drift_detected_and_supported_frequency_allowed(self):
        source = "每日检查设备0号、1号、2号，预算300元。"
        self.assertTrue(compression_fidelity(source, "每日检查设备0至2号，预算300元。", forbidden=["每日"])["passed"])
        self.assertFalse(compression_fidelity(source, "每日检查设备0至3号，预算300元。")["passed"])


if __name__ == "__main__":
    unittest.main()
