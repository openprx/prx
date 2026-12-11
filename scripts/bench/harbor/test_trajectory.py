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

TRANSCRIPT = {"schema_version": 1, "session_key": "chat:terminal:local-user:s", "runs": [{
    "run_id": "r1", "started_at": "t0", "status": "completed", "model": "m", "steps": [
        {"index": 0, "timestamp": "t0", "role": "user", "text": "do it"},
        {"index": 1, "timestamp": "t1", "role": "assistant",
         "usage": {"input_tokens": 10, "output_tokens": 3, "cached_tokens": 4, "source": "reported"},
         "tool_calls": [{"call_id": "shell#0", "tool": "shell", "arguments": {"command": "ls"}},
                        {"call_id": "shell#1", "tool": "shell", "arguments": "raw"}]},
        {"index": 2, "timestamp": "t2", "role": "tool", "call_id": "shell#0", "tool": "shell", "status": "ok",
         "executed": True, "output": "x" * 12000, "output_bytes": 12000, "output_source": "document_chunks"},
        {"index": 3, "timestamp": "t2", "role": "tool", "call_id": "shell#1", "tool": "shell", "status": "ok",
         "executed": True, "output": "key [REDACTED]", "output_bytes": 30, "output_source": "inline"},
        {"index": 4, "timestamp": "t3", "role": "assistant", "usage": {"input_tokens": 20, "output_tokens": 1},
         "tool_calls": [{"call_id": "shell#0", "tool": "shell", "arguments": {"command": "pwd"}}]},
        {"index": 5, "timestamp": "t3", "role": "tool", "call_id": "shell#0", "tool": "shell", "status": "ok",
         "output": "/app", "output_bytes": 9, "output_truncated": True, "output_source": "inline"},
        {"index": 6, "timestamp": "t4", "role": "tool", "call_id": "lost", "output": "orphan"},
        {"index": 7, "timestamp": "t5", "role": "assistant", "text": "done"}]}],
    "totals": {"steps": 8, "requests": 2, "input_tokens": 30, "output_tokens": 4, "cached_tokens": 4}}


class TrajectoryTests(unittest.TestCase):
    def test_mask_tokens_and_env_values(self):
        env = {"MY_API_KEY": "supersecretvalue", "OTHER": "unrelatedvalue", "SHORT_TOKEN": "abc"}
        text = "a prx_AbC-1 b sk-xyz c ibk_9 d supersecretvalue e unrelatedvalue f abc"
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

    def test_build_from_transcript_carries_outputs_and_metrics(self):
        doc = trajectory.build(SESSION, agent_name="prx", version="v", model="m", instruction="do it",
                               stdout="", costs_rows=[], session_id="s", transcript=TRANSCRIPT)
        self.assertEqual(doc["extra"]["fidelity"], "transcript_export")
        self.assertEqual(doc["extra"]["runs"], [{"run_id": "r1", "status": "completed"}])
        self.assertEqual([s["source"] for s in doc["steps"]], ["user", "agent", "agent", "system", "agent"])
        first, second = doc["steps"][1], doc["steps"][2]
        results = first["observation"]["results"]
        self.assertEqual([r["content"] for r in results], ["x" * 12000, "key [REDACTED]"])
        self.assertEqual([r["source_call_id"] for r in results], [c["tool_call_id"] for c in first["tool_calls"]])
        self.assertEqual(first["tool_calls"][1]["arguments"], {"value": "raw"})
        self.assertEqual(first["metrics"], {"prompt_tokens": 10, "completion_tokens": 3, "cached_tokens": 4,
                                            "extra": {"source": "reported"}})
        ids = [c["tool_call_id"] for step in doc["steps"] for c in step.get("tool_calls", [])]
        self.assertEqual(len(ids), len(set(ids)), "ATIF call ids must be unique across rounds")
        self.assertEqual(second["observation"]["results"][0]["source_call_id"], second["tool_calls"][0]["tool_call_id"])
        self.assertTrue(second["extra"]["tool_results"][0]["output_truncated"])
        self.assertEqual(doc["steps"][3]["extra"]["unpaired_tool_result"], {})
        self.assertEqual(doc["steps"][4]["message"], "done")
        self.assertEqual(doc["final_metrics"]["total_prompt_tokens"], 30)
        self.assertEqual(doc["final_metrics"]["total_cached_tokens"], 4)
        self.assertNotIn("total_cost_usd", doc["final_metrics"])

    def test_settled_ledger_wins_over_transcript_totals(self):
        doc = trajectory.build(None, agent_name="prx", version="v", model="m", instruction="i", stdout="",
                               costs_rows=[{"usage": {"input_tokens": 7, "output_tokens": 1, "cost_usd": 0.2}}],
                               session_id="s", transcript=TRANSCRIPT)
        self.assertEqual(doc["final_metrics"]["total_prompt_tokens"], 7)
        self.assertEqual(doc["final_metrics"]["total_cost_usd"], 0.2)

    def test_snapshot_fallback_is_noted(self):
        doc = trajectory.build(SESSION, agent_name="prx", version="v", model="m", instruction="do it",
                               stdout="", costs_rows=None, session_id="s")
        self.assertEqual(doc["extra"]["note"], trajectory.SNAPSHOT_NOTE)

    def test_read_transcript(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "transcript.json"
            self.assertIsNone(trajectory.read_transcript(path))
            for bad in ("not json", json.dumps({"schema_version": 2, "runs": []}),
                        json.dumps({"schema_version": 1, "runs": [{"steps": "x"}]}), json.dumps([1])):
                path.write_text(bad)
                self.assertIsNone(trajectory.read_transcript(path), bad)
            path.write_text(json.dumps(TRANSCRIPT))
            self.assertEqual(trajectory.read_transcript(path)["session_key"], TRANSCRIPT["session_key"])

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
