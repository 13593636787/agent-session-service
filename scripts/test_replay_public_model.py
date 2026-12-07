import json
import unittest
from pathlib import Path
from replay_public_model import content_for, load_replay

ROOT = Path(__file__).resolve().parents[1]


class ReplayPublicModelTest(unittest.TestCase):
    def test_every_fixture_message_has_captured_response(self):
        replay = load_replay(ROOT / "reports/public-memory-120-final.json")
        self.assertEqual(len(replay), 120)

    def test_first_attempt_is_selected_from_conversation_length(self):
        replay = load_replay(ROOT / "reports/public-memory-120-final.json")
        row = next(iter(replay.values()))
        original = {
            "messages": row["_case"]["input"]["messages"],
            "lang": "zh-Hans",
            "existing_shared": row["_case"]["input"].get("existing_shared", []),
        }
        body = {"messages": [
            {"role": "system", "content": "system"},
            {"role": "user", "content": json.dumps(original, ensure_ascii=False)},
        ]}
        content, attempt = content_for(replay, body)
        self.assertEqual(attempt, 0)
        self.assertIsInstance(content, str)


if __name__ == "__main__":
    unittest.main()
