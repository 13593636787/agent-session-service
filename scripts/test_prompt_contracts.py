"""Examples are executable protocol documentation, independent of quality fixtures."""
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
ROOT_KEYS = {
    'extract_private_memory': {'private'}, 'extract_public_memory': {'shared'},
    'dream_consolidate': {'merges','deletes'}, 'select_memory': {'ids'},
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
                examples=re.findall(r'```json\s*\n(.*?)\n```',text.split('## Examples',1)[1],re.S)
                self.assertGreaterEqual(len(examples),2)
                for raw in examples:
                    result=json.loads(raw)
                    self.assertEqual(set(result),ROOT_KEYS[path.stem])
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
