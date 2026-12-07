import unittest
from collections import Counter

from evaluate_public_memory_120 import (
    DEFAULT_FIXTURES,
    load_cases,
    normalize_service_output,
)


class PublicMemory120ContractTest(unittest.TestCase):
    def test_fixture_mix_and_operation_coverage(self):
        cases = load_cases(DEFAULT_FIXTURES)
        self.assertEqual(len(cases), 120)
        groups = Counter(case["group"] for case in cases)
        self.assertEqual(groups["mixed"], 12)
        for group in (
            "device_aliases", "clarification_defaults", "media_preferences",
            "volume_preference", "locale_preference", "reply_preferences",
        ):
            selected = [case for case in cases if case["group"] == group]
            kinds = Counter(
                "invalid" if not case["expected"]["operations"]
                else case["expected"]["operations"][0]["operation"]
                for case in selected
            )
            self.assertEqual(len(selected), 18)
            for kind in ("invalid", "insert", "update", "delete"):
                self.assertTrue(kinds[kind], (group, kind))

    def test_business_key_id_inference_and_media_volume_normalization(self):
        existing = [
            {"id": "c0", "category": "device_aliases", "value": {"alias": "宝宝房", "map": "次卧"}},
            {"id": "c1", "category": "media_preferences", "value": {"music_like": ["摇滚"], "music_dislike": [], "video_like": [], "video_dislike": []}},
            {"id": "c2", "category": "volume_preference", "value": {"defaultVolumeCap": "20"}},
        ]
        output = {
            "shared": [
                {"operation": "update", "category": "device_aliases", "value": {"alias": "宝宝房", "map": "主卧"}, "id": "", "evidence": "宝宝房改为主卧"},
                {"operation": "update", "category": "media_preferences", "value": {"music_like": ["民谣"]}, "id": "c1", "evidence": "喜欢民谣"},
                {"operation": "update", "category": "volume_preference", "value": {"defaultVolumeCap": 40}, "id": "c2", "evidence": "音量默认40"},
            ]
        }
        normalized, events = normalize_service_output(
            output,
            existing,
            [{"role":"user","content":"宝宝房改为主卧；喜欢民谣；音量默认40"}],
        )
        self.assertEqual(normalized["shared"][0]["id"], "c0")
        self.assertEqual(normalized["shared"][1]["value"]["music_dislike"], [])
        self.assertEqual(normalized["shared"][2]["value"]["defaultVolumeCap"], "40")
        self.assertEqual(events[0]["id"], "c0")


if __name__ == "__main__":
    unittest.main()


class FormalEffectCheckTest(unittest.TestCase):
    def test_cross_category_inserts_can_reuse_local_id_c0(self):
        from evaluate_public_memory_e2e_120 import check_effect

        case = {
            "input": {"existing_shared": []},
            "expected": {"operations": [
                {"operation": "insert", "category": "device_aliases", "value": {"alias": "宝宝房", "map": "次卧"}, "id": ""},
                {"operation": "insert", "category": "volume_preference", "value": {"defaultVolumeCap": "45"}, "id": ""},
            ]},
        }
        after = {
            "device_aliases": [("c0", {"alias": "宝宝房", "map": "次卧"})],
            "clarification_defaults": [],
            "media_preferences": [],
            "volume_preference": [("c0", {"defaultVolumeCap": "45"})],
            "locale_preference": [],
            "reply_preferences": [],
        }
        self.assertEqual(check_effect(case, after), [])
