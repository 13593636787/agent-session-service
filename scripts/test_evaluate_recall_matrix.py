import sqlite3
import tempfile
import unittest
from pathlib import Path
from evaluate_capacity import capacity_accounting, fixture, seed
from evaluate_recall_matrix import seed_context, summarize


class RecallMatrixTests(unittest.TestCase):
    def test_capacity_report_separates_content_separators_and_entries(self):
        facts, total = fixture()
        info = capacity_accounting(facts)
        self.assertEqual(info['active_limit_bytes'], 2048)
        self.assertEqual(info['active_bytes'], total)
        self.assertEqual(info['active_content_bytes'], 2008)
        self.assertEqual(info['active_separator_bytes'], 40)
        self.assertEqual(capacity_accounting(['中', 'ab'])['active_bytes'], 7)
        self.assertEqual(capacity_accounting(['中', 'ab'])['seeded_active_entries'], 2)

    def test_seeded_context_is_complete_isolated_and_does_not_change_memory_window(self):
        with tempfile.TemporaryDirectory() as directory:
            path=Path(directory)/'test.sqlite'
            facts,bytes_used=fixture()
            seed(path,facts)
            seed_context(path,[{'id':'photo','context':['只讨论摄影。']},{'id':'trip','context':['只讨论旅行。']}])
            with sqlite3.connect(path) as db:
                self.assertEqual(db.execute('SELECT sum(length(CAST(text AS BLOB))+1) FROM private_memories').fetchone()[0],bytes_used)
                self.assertEqual(db.execute('SELECT count(*) FROM jobs').fetchone()[0],0)
                self.assertEqual(db.execute('SELECT count(*) FROM turns WHERE completed_at_ms IS NOT NULL AND memory_done=1').fetchone()[0],2)
                self.assertEqual(db.execute("SELECT content FROM private_messages WHERE thread_id='photo' AND role='user'").fetchone()[0],'只讨论摄影。')
                self.assertEqual(db.execute('PRAGMA foreign_key_check').fetchall(),[])

    def test_partial_multi_recall_scores_precision_and_recall_separately(self):
        row={'slice':'multi','actual':['a','wrong'],'expected':['a','b'],'correct':False,'degraded':False,'elapsed_ms':900,'status':200}
        metric=summarize([row])['multi']
        self.assertEqual(metric['precision'],.5)
        self.assertEqual(metric['recall'],.5)
        self.assertEqual(metric['exact'],0)
        self.assertEqual(metric['latency_correct_non_degraded']['samples'],0)

    def test_timeout_negative_is_not_semantic_success_and_http_error_is_visible(self):
        rows=[{'slice':'negative','actual':[],'expected':[],'correct':True,'degraded':True,'elapsed_ms':1751,'status':200},
              {'slice':'positive','actual':[],'expected':['a'],'correct':False,'degraded':True,'elapsed_ms':1801,'status':504}]
        metric=summarize(rows)['all']
        self.assertEqual(metric['http_errors'],1)
        self.assertEqual(metric['degraded'],2)
        self.assertEqual(metric['correct_non_degraded'],0)
        self.assertEqual(metric['latency_all']['max_ms'],1801)

if __name__=='__main__':
    unittest.main()
