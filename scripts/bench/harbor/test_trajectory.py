import json
import sqlite3
import tempfile
from pathlib import Path
import unittest

import trajectory

SESSION = {"turns": [
    {"role": "user", "content": "do it", "timestamp": "2026-11-29T00:00:00Z"},
    {"role": "assistant", "content": "done sk-or-abc123def", "timestamp": "2026-11-29T00:00:01Z",
     "tool_calls": [{"name": "shell", "args_preview": "ls", "success": True}]}]}


class TrajectoryTests(unittest.TestCase):
    def test_mask_tokens_and_env_values(self):
        env = {"MY_API_KEY": "supersecretvalue", "OTHER": "unrelatedvalue", "SHORT_TOKEN": "abc"}
        text = "a zc_AbC-1 b sk-xyz c ibk_9 d supersecretvalue e unrelatedvalue f abc"
        out = trajectory.mask(text, env)
        self.assertEqual(out, "a [masked] b [masked] c [masked] d [masked] e unrelatedvalue f abc")

    def test_build_from_session(self):
        doc = trajectory.build(SESSION, agent_name="prx", version="v", model="m", instruction="do it",
                               stdout="", costs_rows=[{"usage": {"input_tokens": 3, "output_tokens": 2, "cost_usd": 0.5}}],
                               session_id="s")
        self.assertEqual([s["source"] for s in doc["steps"]], ["user", "agent"])
        agent = doc["steps"][1]
        self.assertEqual(agent["tool_calls"][0]["function_name"], "shell")
        self.assertEqual(agent["observation"]["results"][0]["source_call_id"], agent["tool_calls"][0]["tool_call_id"])
        self.assertEqual(doc["final_metrics"]["total_prompt_tokens"], 3)
        self.assertEqual(doc["extra"]["fidelity"], "session_snapshot")

    def test_fallback_without_session_and_masked_write(self):
        doc = trajectory.build(None, agent_name="prx", version="v", model="m", instruction="i",
                               stdout="out sk-leak999", costs_rows=None, session_id="s")
        self.assertEqual(doc["extra"]["fidelity"], "stdout_only")
        with tempfile.TemporaryDirectory() as d:
            path = trajectory.write(Path(d) / "t" / "trajectory.json", doc, {})
            text = path.read_text()
            self.assertNotIn("sk-leak999", text)
            self.assertEqual(json.loads(text)["schema_version"], trajectory.ATIF_VERSION)

    def test_read_session(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "brain.db"
            self.assertIsNone(trajectory.read_session(db))
            con = sqlite3.connect(db)
            con.execute("CREATE TABLE memories (key TEXT, content TEXT, updated_at TEXT)")
            con.execute("INSERT INTO memories VALUES ('chat_session:1', ?, '1')", (json.dumps(SESSION),))
            con.commit()
            con.close()
            self.assertEqual(len(trajectory.read_session(db)["turns"]), 2)


if __name__ == "__main__":
    unittest.main()
