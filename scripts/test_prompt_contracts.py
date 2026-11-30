"""Examples are executable protocol documentation, independent of quality fixtures."""
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
ROOT_KEYS = {
    'profile_stability': {'classifications'},
    'profile_maintain': {'promote_ids', 'remove_ids', 'demote_ids'}, 'profile_verify': {'accepted_ids'},
    'extract_private_memory': {'private'}, 'extract_public_memory': {'shared'},
    'private_change_verify': {'accepted_ids'}, 'dream_consolidate': {'merges', 'conflicts'},
    'cold_conflicts': {'conflicts'}, 'cold_conflict_verify': {'accepted_ids'},
    'context_relevance': {'ids'}, 'select_memory': {'ids'},
    'note_refine': {'has_value', 'refined_dialogue'}, 'note_verify': {'accepted_ids'},
    'search_plan': {'date_term', 'keywords'},
}

class PromptContracts(unittest.TestCase):
    def test_every_live_prompt_has_defined_role_contract_and_examples(self):
        prompts=list((ROOT/'prompts').glob('*.md'))
        self.assertEqual({p.stem for p in prompts}, set(ROOT_KEYS)|{'note_compress'})
        for path in prompts:
            with self.subTest(prompt=path.stem):
                text=path.read_text()
                self.assertTrue(text.startswith('# '))
                for section in ['Role','Input','Responsibilities','Output','Examples']:
                    self.assertIn('\n## '+section+'\n',text)
                if path.stem=='note_compress':
                    self.assertIn('不输出 JSON',text)
                    continue
                examples=re.findall(r'```json\s*\n(.*?)\n```',text.split('## Examples',1)[1],re.S)
                self.assertGreaterEqual(len(examples),2)
                for raw in examples:
                    result=json.loads(raw)
                    if path.stem=='private_change_verify':
                        self.assertIn('accepted_ids',result)
                        self.assertLessEqual(set(result),{'accepted_ids','rejections'})
                        for rejection in result.get('rejections',[]):
                            self.assertEqual(set(rejection),{'id','reason'})
                            self.assertIn(rejection['reason'],{'changed_subject','unsupported_fact','lost_constraint','wrong_target','unclear_forget_scope'})
                    else:self.assertEqual(set(result),ROOT_KEYS[path.stem])
                    if path.stem=='extract_private_memory':
                        for change in result['private']:
                            self.assertEqual(set(change),{'operation','target_ids','text','evidence'})
                            self.assertLessEqual(len(change['text'].encode()),512)
                            self.assertLessEqual(len(change['evidence'].encode()),2048)
                            self.assertTrue(change['evidence'])
                            if change['operation']=='delete':
                                self.assertEqual(change['text'],'')
                                self.assertTrue(change['target_ids'])

if __name__=='__main__': unittest.main()
