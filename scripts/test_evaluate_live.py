import unittest
from evaluate_live import check_model, contains, stats


class EvaluationContract(unittest.TestCase):
    def test_empty_expected_is_not_a_wildcard(self):
        self.assertTrue(contains([], []))
        self.assertFalse(contains(["unexpected"], []))
        self.assertFalse(contains({"unexpected": 1}, {}))
        self.assertFalse(contains({"music_like": ["x"]}, {"music_like": []}))

    def test_partial_nonempty_expectation_keeps_required_facts(self):
        self.assertTrue(contains({"music_like": ["民谣"], "music_dislike": []}, {"music_like": ["民谣"]}))
        self.assertFalse(contains({"music_like": []}, {"music_like": ["民谣"]}))
        self.assertFalse(contains([{"alias": "宝宝房", "map": "书房"}], [{"alias": "宝宝房", "map": "次卧"}]))

    def test_recall_bounds_disallow_empty_six_unknown_and_duplicate_ids(self):
        expected={"ids_max":5,"ids_allowed":["c0","c1","c2","c3","c4","c5"]}
        for ids in [[],["c0"]*2,["foreign"],["c0","c1","c2","c3","c4","c5"]]:
            self.assertTrue(check_model("select_memory",{"ids":ids},expected))
        self.assertEqual(check_model("select_memory",{"ids":["c0","c1"]},expected),[])

    def test_separate_extract_schemas_cannot_cross_routes(self):
        output={"shared":[{"category":"device_aliases","value":[{"alias":"a","map":"b"}]}]}
        self.assertIn("shared_categories",check_model("extract_public_memory",output,{"shared":{}}))
        self.assertIn("extraction_schema",check_model("extract_private_memory",output,{}))
        self.assertEqual(check_model("extract_private_memory",{"private":[]},{"private_empty":True}),[])
        self.assertIn("extraction_schema",check_model("extract_public_memory",{"shared":[],"private":[]},{}))

    def test_capacity_fixture_is_exactly_2048_bytes_and_keeps_reference_ids(self):
        from evaluate_capacity import fixture
        facts,size=fixture()
        self.assertEqual(size,2048)
        self.assertEqual(len(facts),40)
        self.assertIn("安昌古镇",facts[17])
        self.assertIn("摄影",facts[10])
        self.assertIn("木工",facts[26])

    def test_note_refinement_checks_current_turn_protocol(self):
        expected={"has_value":True,"contains":["苏州北","不是苏州站"]}
        good={"has_value":True,"refined_dialogue":"用户：小姨到苏州北，不是苏州站。"}
        self.assertEqual(check_model("note_refine",good,expected),[])
        for result in [{"facts":[]},{"has_value":"true","refined_dialogue":"x"},{"has_value":False,"refined_dialogue":"x"},{"has_value":True,"refined_dialogue":"中"*100}]:
            self.assertTrue(check_model("note_refine",result,expected))

    def test_latency_nearest_rank_includes_all_samples(self):
        result=stats(list(range(100,2100,100)))
        self.assertEqual(result["samples"],20)
        self.assertEqual(result["p50_ms"],1000)
        self.assertEqual(result["p95_ms"],1900)
        self.assertEqual(result["under_2s"],19)
        self.assertEqual(stats([]),{"samples":0})


if __name__=="__main__":
    unittest.main()
