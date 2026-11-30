import unittest
from evaluate_dream import check
class DreamEvaluationTest(unittest.TestCase):
    def test_dream_checks_do_not_confuse_context_warming_with_real_recall(self):
        c={'remove':['old'],'preserve':['useful'],'promote':['useful'],'no_promote':['unrelated']}
        state={'profile':[],'active':[{'id':'useful','tier':'active','usage':{'access_count':2,'recall_count':0}}],
               'outdated':[{'id':'unrelated','tier':'outdated'}],'active_bytes':30,'outdated_bytes':30}
        self.assertTrue(all(check(c,state).values()))
        state['active'][0]['usage']['recall_count']=1
        self.assertFalse(check(c,state)['promotion_is_not_api_recall'])
        state['outdated'].append({'id':'old','tier':'outdated'})
        self.assertFalse(check(c,state)['conflicting_cold_removed'])
    def test_merge_requires_both_provenance_and_retained_facts(self):
        case={'remove':[],'preserve':['c0'],'promote':[], 'outdated':['去年实际花费三千元'], 'preserve_facts':{'c0':[['去年','实际','三千元']]}}
        merged={'id':'merged','tier':'active','text':'今年预算四千元，去年实际花费三千元','evidence':'去年实际花费三千元'}
        state={'profile':[],'active':[merged],'outdated':[],'active_bytes':80}
        self.assertTrue(check(case,state)['nonconflicting_facts_preserved'])
        merged['text']='今年预算四千元'
        self.assertFalse(check(case,state)['nonconflicting_facts_preserved'])
if __name__=='__main__': unittest.main()
