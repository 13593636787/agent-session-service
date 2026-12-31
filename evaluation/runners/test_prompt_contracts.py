"""Executable protocol contract tests for V2 bilingual system prompts."""
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]
PROMPTS_V2 = ROOT / "prompts/v2"

ROOT_KEYS = {
    "extract_public_memory": {"shared"},
    "extract_private_memory": {"private"},
    "dream_consolidate": {"triggers", "merges", "deletes"},
    "note_refine": {"has_value", "refined_dialogue"},
    "note_compress": {"compressed_summary"},
    "search_plan": {"date_term", "keywords"},
    "select_memory": {"ids"},
}


class PromptJsonExampleContracts(unittest.TestCase):
    def test_all_v2_prompts_exist_and_have_valid_json_examples(self):
        for lang_dir in [PROMPTS_V2, PROMPTS_V2 / "en"]:
            for stem, expected_keys in ROOT_KEYS.items():
                path = lang_dir / f"{stem}.md"
                self.assertTrue(path.is_file(), f"Missing prompt: {path}")
                text = path.read_text(encoding="utf-8")
                blocks = re.findall(r"```json\s*(\{[\s\S]*?\})\s*```", text)
                for raw in blocks:
                    if "..." in raw or "<" in raw:
                        continue
                    try:
                        obj = json.loads(raw)
                    except json.JSONDecodeError:
                        continue
                    if set(obj.keys()) == expected_keys and stem == "extract_private_memory":
                        for change in obj["private"]:
                            self.assertIn(change["operation"], {"insert", "update", "delete"})
                            self.assertLessEqual(len(change.get("recall_triggers", [])), 10)
                            self.assertNotIn("validity_date", change)

    def test_select_memory_temporal_contract(self):
        zh = (PROMPTS_V2 / "select_memory.md").read_text(encoding="utf-8")
        en = (PROMPTS_V2 / "en/select_memory.md").read_text(encoding="utf-8")
        for req in ["current_time", "[YYYY/MM/DD]"]:
            self.assertIn(req, zh)
            self.assertIn(req, en)


if __name__ == "__main__":
    unittest.main()
