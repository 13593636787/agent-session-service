"""Examples are executable protocol documentation, independent of quality fixtures."""
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
ROOT_KEYS = {
    'extract_private_memory': {'private'}, 'extract_public_memory': {'shared'},
    'dream_consolidate': {'triggers','merges','deletes'}, 'select_memory': {'ids'},
    'note_refine': {'has_value','refined_dialogue'}, 'search_plan': {'date_term','keywords'},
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
                # Prompt prose and examples use the split runtime enum.
                self.assertNotIn('operation="upsert"', text)
                examples=re.findall(r'```json\s*\n(.*?)\n```',text.split('## Examples',1)[1],re.S)
                self.assertGreaterEqual(len(examples),2)
                for raw in examples:
                    result=json.loads(raw)
                    self.assertEqual(set(result),ROOT_KEYS[path.stem])
                    if path.stem=='extract_public_memory':
                        for change in result['shared']:
                            self.assertEqual(set(change), {'operation','category','value','id','evidence'})
                            self.assertIn(change['category'], {'device_aliases','clarification_defaults','media_preferences','volume_preference','locale_preference','reply_preferences'})
                            if change['operation'] in {'insert','update'}:
                                self.assertIsInstance(change['value'], dict)
                            else:
                                self.assertIn(change['value'], ({}, None, ''))
                                self.assertTrue(change['id'])
                            self.assertTrue(change['evidence'])
                            self.assertNotIn('replaces', change)
                    if path.stem=='extract_private_memory':
                        for change in result['private']:
                            base={'operation','target_ids','text','evidence','recall_triggers'}
                            self.assertIn(change['operation'], {'insert','update','delete'})
                            self.assertTrue(set(change) in (base, base|{'validity_date'}, base|{'validity_days'}))
                            self.assertLessEqual(len(change['text'].encode()),512)
                            self.assertLessEqual(len(change['evidence'].encode()),2048)
                            self.assertLessEqual(len(change['recall_triggers']),8)
                            self.assertTrue(all(len(t.encode()) <= 64 for t in change['recall_triggers']))
                            normalized_text = change['text'].lower()
                            self.assertTrue(all(t.lower() not in normalized_text for t in change['recall_triggers']))
                            self.assertTrue(change['evidence'])
                            if 'validity_date' in change or 'validity_days' in change:
                                self.assertIsInstance(change.get('validity_date', change.get('validity_days')), str)
                            if change['operation']=='delete':
                                self.assertEqual(change['text'],'')
                                self.assertTrue(change['target_ids'])
                    if path.stem=='dream_consolidate':
                        self.assertLessEqual(len(result['triggers']),32)
                        for change in result['triggers']:
                            self.assertEqual(set(change),{'id','recall_triggers'})
                            self.assertLessEqual(len(change['recall_triggers']),8)
                            self.assertTrue(all(len(t.encode()) <= 64 for t in change['recall_triggers']))
                        for merge in result['merges']:
                            self.assertEqual(set(merge),{'source_ids','text','recall_triggers'})
                            self.assertLessEqual(len(merge['recall_triggers']),8)
                            normalized_text = merge['text'].lower()
                            self.assertTrue(all(t.lower() not in normalized_text for t in merge['recall_triggers']))

class SelectMemoryTemporalContract(unittest.TestCase):
    def test_selection_prompt_uses_current_time_and_creation_time(self):
        text=(ROOT/'prompts/select_memory.md').read_text()
        for required in ['current_time','create_time','疑似过期','历史查询','较新']:
            self.assertIn(required,text)

if __name__=='__main__': unittest.main()
