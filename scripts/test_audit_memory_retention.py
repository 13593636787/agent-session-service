import unittest
from audit_memory_retention import audit


def state(text, evidence=''):
    return {'profile': [], 'active': [{'id': 'current', 'text': text, 'tier': 'active', 'evidence': evidence}], 'outdated': []}


class RetentionAudit(unittest.TestCase):
    def test_provenance_alone_does_not_prove_fact_retention(self):
        fixtures=[{'id':'one','stream':'s','kind':'durable','required':[['预约','周五']]},
                  {'id':'two','stream':'s','kind':'durable','required':[['取件','周日']]}]
        report={'cases':[{'id':'one','state':state('预约在周五')},
                         {'id':'two','state':state('取件在周日','预约在周五')} ]}
        result=audit(report,fixtures)
        self.assertEqual(result['unexplained_losses'],1)
        self.assertEqual(result['events'][0]['fact'],'one')

    def test_complete_summary_retains_both_original_fact_groups(self):
        fixtures=[{'id':'one','stream':'s','kind':'durable','required':[['预约','周五']]},
                  {'id':'two','stream':'s','kind':'durable','required':[['取件','周日']]}]
        report={'cases':[{'id':'one','state':state('预约在周五')},
                         {'id':'two','state':state('周五预约；周日取件')} ]}
        result=audit(report,fixtures)
        self.assertEqual(result['unexplained_losses'],0)
        self.assertEqual(result['final_retained_facts'],2)

    def test_a_fact_group_cannot_be_satisfied_by_unrelated_fragment_rows(self):
        fixtures=[{'id':'one','stream':'s','kind':'durable','required':[['预约','周五']]}]
        fragmented=state('预约时间未定')
        fragmented['active'].append({'id':'other','text':'周五取件','tier':'active'})
        result=audit({'cases':[{'id':'one','state':fragmented}]},fixtures)
        self.assertEqual(result['missing_at_extraction'],1)


    def test_pressure_is_reported_separately_not_claimed_as_verified_eviction(self):
        def cold(ident, text):
            text += 'x' * (10239 - len(text.encode()))
            return {'profile': [], 'active': [], 'outdated': [{'id': ident, 'text': text, 'tier': 'outdated'}]}
        fixtures=[{'id':'one','stream':'s','kind':'durable','required':[['预约','周五']]},
                  {'id':'two','stream':'s','kind':'durable','required':[['取件','周日']]}]
        report={'cases':[{'id':'one','state':cold('old','预约在周五')},
                         {'id':'two','state':cold('new','取件在周日')}]}
        result=audit(report,fixtures)
        self.assertEqual(result['unexplained_losses'],0)
        self.assertEqual(result['pressure_removals_unverified'],1)


if __name__=='__main__':unittest.main()
