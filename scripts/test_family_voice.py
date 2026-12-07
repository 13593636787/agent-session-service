import copy
import unittest

from family_voice.corpus import load, probe_input, replay, validate
from family_voice.scoring import score_probe, screen, summarize, tokens
from family_voice.live import flatten, gather, memory_body


class FamilyVoiceContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.manifest, cls.histories, cls.probes, cls.checks = load()

    def validate(self, histories=None, probes=None, checks=None):
        return validate(list(histories or self.histories.values()), self.probes if probes is None else probes,
                        self.checks if checks is None else checks)

    def test_complete_corpus_and_separate_household_splits(self):
        self.validate()
        self.assertEqual(self.manifest['counts']['turns'], 272)
        self.assertEqual(set(self.manifest['splits']['dev']) & set(self.manifest['splits']['holdout']), set())

    def test_gold_edits_do_not_change_replay_or_reader_request(self):
        p = copy.deepcopy(self.probes[0])
        initial = probe_input(p)
        events = list(replay(self.histories[p['history_id']], p['after_turn']))
        p['expected'] = {'reference_answer': 'DO NOT INGEST THIS', 'evidence': []}
        p['category'] = 'changed_gold'
        self.assertEqual(initial, probe_input(p))
        self.assertEqual(events, list(replay(self.histories[p['history_id']], p['after_turn'])))

    def test_future_evidence_is_rejected(self):
        p = copy.deepcopy(self.probes[0])
        p['expected']['evidence'][0]['turn_id'] = 'family-a-t120'
        with self.assertRaisesRegex(ValueError, 'evidence_after_cutoff'):
            self.validate(probes=[p], checks=[])

    def test_invented_evidence_quote_is_rejected(self):
        p = copy.deepcopy(self.probes[0])
        p['expected']['evidence'][0]['quote'] = '不是原始对话'
        with self.assertRaisesRegex(ValueError, 'evidence_quote_mismatch'):
            self.validate(probes=[p], checks=[])

    def test_long_gap_is_measured_from_latest_required_evidence(self):
        p = copy.deepcopy(next(p for p in self.probes if p['category'] == 'long_gap'))
        p['after_turn'] = 20
        p['query_at'] = '2026-09-07T18:10:00+08:00'
        with self.assertRaisesRegex(ValueError, 'not_a_100_turn_gap'):
            self.validate(probes=[p], checks=[])

    def test_private_tools_are_not_published_as_user_dialogue(self):
        events = list(replay(self.histories['family-a'], 5))
        self.assertTrue(any(e['body']['message']['role'] == 'tool' for e in events))
        self.assertFalse(any(e['agent_id'] == 'master-agent' and e['body']['message']['role'] == 'tool' for e in events))
        self.assertEqual(events[-1]['body']['message']['content'], '已开始播放音乐。')
        self.assertTrue(events[-1]['body']['message']['final_message'])

    def test_replay_cutoff_and_distinct_speakers(self):
        events = list(replay(self.histories['family-a'], 8))
        self.assertNotIn('family-a-t009', {e['body']['message']['turn_id'] for e in events})
        all_events = list(replay(self.histories['family-a'], 120))
        self.assertEqual(len({e['speaker_id'] for e in all_events}), 2)

    def test_empty_answer_is_not_a_successful_abstention(self):
        p = next(p for p in self.probes if p['expected']['disposition'] == 'unknown')
        self.assertFalse(score_probe(p, {'disposition': 'unknown', 'answer': '', 'status': 'ok'})['usable_screen_pass'])

    def test_keywords_do_not_hide_failure_or_hallucinated_citations(self):
        p = self.probes[0]
        row = {'answer': '安昌古镇', 'disposition': 'answer', 'status': 'ok', 'evidence_turn_ids': ['unknown']}
        self.assertFalse(score_probe(p, row)['literal_screen_pass'])
        row.update(evidence_turn_ids=[], degraded=True)
        self.assertTrue(score_probe(p, row)['literal_screen_pass'])
        self.assertFalse(score_probe(p, row)['usable_screen_pass'])

    def test_missing_results_are_kept_in_denominator(self):
        report = summarize(self.probes[:2], [])
        self.assertEqual((report['expected_probes'], report['missing'], report['usable_screen_pass']), (2, 2, 0))

    def test_repeated_results_are_not_silently_averaged(self):
        row = {'probe_id': self.probes[0]['probe_id']}
        with self.assertRaisesRegex(ValueError, 'duplicate_or_unknown'):
            summarize(self.probes[:1], [row, row])

    def test_chinese_token_metric_and_literal_limitations_are_explicit(self):
        self.assertEqual(tokens('安昌古镇'), list('安昌古镇'))
        self.assertTrue(screen('不是用户喜欢摇滚', [], ['用户喜欢摇滚'])['forbidden_claim_hits'])
        self.assertIsNone(summarize([], [])['human_semantic_accuracy'])

    def test_gold_requires_a_human_reviewer(self):
        p = copy.deepcopy(self.probes[0])
        p['review']['status'] = 'approved'
        with self.assertRaisesRegex(ValueError, 'missing_human_reviewer'):
            self.validate(probes=[p], checks=[])

    def test_reader_uses_memory_text_not_hidden_evidence_field(self):
        result = {'memories': [{'source_turn_id': 't1', 'text': '短摘要', 'evidence': '偷偷泄漏的原始答案'}]}
        self.assertEqual(flatten('private_memory', result), [{'source': 'private_memory', 'turn_id': 't1', 'content': '短摘要'}])
        self.assertEqual(memory_body({'profile': [{'text': '甲', 'evidence': '秘密'}], 'memory': [{'text': '乙'}]}), '甲\n乙')

    def test_isolation_query_cannot_retrieve_other_channels(self):
        class Fake:
            def __init__(self):
                self.calls = []

            def scoped_call(self, *args):
                self.calls.append(args)
                return {'memories': []}, 1

        p = next(p for p in self.probes if p['scope'] == 'other_user')
        service = Fake()
        result = gather(service, self.histories[p['history_id']], p, 4096)
        self.assertEqual(len(service.calls), 1)
        self.assertEqual(service.calls[0][3], '/v1/memory/private/recall')
        self.assertTrue(service.calls[0][1].endswith('-never-seen'))
        self.assertEqual(result['evidence'], [])

    def test_evidence_budget_omissions_are_visible(self):
        class Fake:
            def scoped_call(self, *args):
                return {'memories': [{'source_turn_id': 't1', 'text': '超出预算的摘要'}]}, 1

        p = next(p for p in self.probes if p['channels'] == ['private_memory'])
        result = gather(Fake(), self.histories[p['history_id']], p, 1)
        self.assertEqual(result['evidence'], [])
        self.assertEqual(result['omitted_evidence_items'], 1)


if __name__ == '__main__':
    unittest.main()
