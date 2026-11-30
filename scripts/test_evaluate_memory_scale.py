import unittest
from evaluate_memory_scale import checks, metrics, size, capacity_pressure_before_removal


def entry(ident, text, tier='active', superseded=None):
    return {'id':ident, 'text':text, 'tier':tier, 'superseded_by':superseded,'evidence':text}


def state(*items):
    return {tier:[item for item in items if item['tier']==tier] for tier in ['profile','active','outdated']}


class ScaleScoring(unittest.TestCase):
    def test_unpressured_dream_deletion_cannot_hide_behind_new_fact_success(self):
        before=state(entry("old","北辰课程每周三"))
        after=state(entry("new","南溪课程每周三"))
        self.assertFalse(checks({"kind":"durable"},before,after,"北辰课程每周三\n南溪课程每周三")["unpressured_old_facts_preserved"])

    def test_whole_row_fragmentation_can_exceed_cold_limit_below_combined_limit(self):
        before=state(entry('hot','h'*150),entry('rest','s'*1869),entry('kept','k'*9975,'outdated'),entry('removed','r'*144,'outdated'))
        after=state(entry('hot','h'*150,'outdated'),entry('rest','s'*1869),entry('kept','k'*9975,'outdated'),entry('new','n'*129))
        self.assertLess(size([m for tier in before.values() for m in tier])+130,12288)
        self.assertTrue(capacity_pressure_before_removal(before,after))

    def test_promotion_audit_time_does_not_change_pressure_ranking(self):
        old=entry('old','o'*1999)
        old.update(created_at_ms=1,last_accessed_at_ms=1,
                   usage={'access_count':2,'last_promoted_at_ms':40*86400000})
        recent=entry('recent','r'*99)
        recent.update(created_at_ms=39*86400000,last_accessed_at_ms=39*86400000,
                      usage={'access_count':1})
        cold=entry('cold','c'*8999,'outdated')
        # Demoting the old large row exceeds the cold budget; treating its
        # promotion as an access would wrongly demote only the recent small row.
        self.assertTrue(capacity_pressure_before_removal(state(old,recent,cold),state()))

    def test_utf8_and_separator_count(self):
        self.assertEqual(size([entry('a','中文'),entry('b','a')]),9)

    def test_active_boundary_is_two_kib_while_profile_remains_four_kib(self):
        exact = state(entry('a', 'x' * 2047), entry('p', 'p' * 3000, 'profile'))
        result = checks({}, state(), exact, 'x' * 2047 + '\n' + 'p' * 3000)
        self.assertTrue(result['active_limit'])
        self.assertTrue(result['profile_limit'])
        exact['active'][0]['text'] += 'x'
        self.assertFalse(checks({}, state(), exact, '')['active_limit'])

    def test_corrected_old_fact_is_allowed_only_cold(self):
        case={'absent_current':['300元'], 'required':[['500元']]}
        after=state(entry('old','预算300元','outdated','new'),entry('new','预算500元'))
        result=checks(case,state(),after,'预算300元\n预算500元')
        self.assertTrue(all(result.values()))
        after['active'].append(after['outdated'].pop())
        self.assertFalse(checks(case,state(),after,'预算300元\n预算500元')['conflict_current'])

    def test_forget_checks_cold_and_source_fidelity_rejects_invention(self):
        after=state(entry('x','我住在苏州','outdated'))
        result=checks({'absent_all':['苏州']},state(),after,'我住在杭州')
        self.assertFalse(result['forget_all_layers'])
        self.assertFalse(result['evidence_provenance'])

    def test_noise_must_not_add_or_reclassify(self):
        before=state(entry('x','计划'))
        after=state(entry('x','计划','outdated'))
        self.assertFalse(checks({'no_new':True},before,after,'计划')['noise_rejected'])

    def test_correct_degraded_is_not_model_success(self):
        rows=[{'true_positive':0,'returned':0,'relevant':0,'degraded':True,'correct':True,'elapsed_ms':1750}]
        result=metrics([],rows)['recall']
        self.assertEqual(result['exact_sets'],1)
        self.assertEqual(result['latency_correct_non_degraded']['samples'],0)
        self.assertEqual(result['degraded'],1)

    def test_missing_stored_positive_is_not_a_negative_query(self):
        missing = {'true_positive':0,'returned':1,'relevant':0,'degraded':False,
                   'correct':False,'elapsed_ms':1,'fact_present':False,
                   'end_to_end_correct':False}
        negative = {'true_positive':0,'returned':0,'relevant':0,'degraded':False,
                    'correct':True,'elapsed_ms':1}
        result = metrics([], [missing, negative])['recall']
        self.assertEqual(result['negative_false_positive_rate'], 0)
        self.assertEqual(result['missing_stored_positive'], 1)
        self.assertEqual(result['end_to_end_correct'], 1)

    def test_missing_fact_and_unrelated_profile_are_visible(self):
        case={'required':[['古镇','500']], 'absent_profile':['游泳']}
        after=state(entry('x','我喜欢游泳','profile'))
        result=checks(case,state(),after,'我喜欢游泳')
        self.assertFalse(result['required_facts'])
        self.assertFalse(result['profile_domain'])

class ScaleFixtures(unittest.TestCase):
    def test_fixed_bulk_workload_exceeds_both_tier_capacities(self):
        import json
        from evaluate_live import ROOT
        cases=[json.loads(line) for line in (ROOT/'evaluation/memory_scale.jsonl').read_text().splitlines()]
        self.assertEqual(len(cases),175)
        self.assertEqual(len({c['id'] for c in cases}),175)
        durable=[c for c in cases if c['kind']=='durable']
        self.assertEqual(len(durable),128)
        self.assertGreater(sum(len(c['text'].encode()) for c in durable),4096+10240)
        for case in durable:
            self.assertTrue(all(term in case['text'] for group in case['required'] for term in group))

    def test_missing_storage_is_not_end_to_end_correct_recall(self):
        row={'true_positive':0,'returned':0,'relevant':0,'degraded':False,'correct':True,
             'elapsed_ms':1,'fact_present':False,'end_to_end_correct':False}
        result=metrics([],[row])['recall']
        self.assertEqual(result['missing_stored_positive'],1)
        self.assertEqual(result['end_to_end_correct'],0)


if __name__=='__main__':
    unittest.main()
