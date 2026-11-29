"""Step-by-step trajectory (ATIF) for one trial, built from what PRX persists.

Standard library only. The trajectory comes from the chat session PRX saves
(`chat --save`) in the trial's memory database; the tool results themselves
are not part of that snapshot, so each tool call carries its recorded name,
argument preview and success flag and an observation that says the output was
not exported (a PRX-side export is needed for full observations; see README).
Secrets are masked before anything is written.
"""
from contextlib import closing
import json
import os
from pathlib import Path
import re
import sqlite3

ATIF_VERSION = "ATIF-v1.4"
TOKEN_PATTERN = re.compile(r"(?:zc_|sk-or-|sk-|ibk_)[A-Za-z0-9_-]+")
MIN_SECRET = 8   # shorter environment values would mask ordinary text
MAX_SESSION = 16 * 1024 * 1024


def secret_values(environ=None):
    environ = os.environ if environ is None else environ
    return sorted({v for k, v in environ.items()
                   if k.endswith(("_KEY", "_TOKEN")) and len(v) >= MIN_SECRET}, key=len, reverse=True)


def mask(text, environ=None):
    for value in secret_values(environ):
        text = text.replace(value, "[masked]")
    return TOKEN_PATTERN.sub("[masked]", text)


def read_session(database):
    """Return the saved chat session dict from a trial's brain.db copy, or None."""
    database = Path(database)
    if not database.is_file() or database.stat().st_size > 64 * 1024 * 1024:
        return None
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=1)) as connection:
        row = connection.execute(
            "SELECT content FROM memories WHERE key LIKE 'chat_session:%' ORDER BY updated_at DESC LIMIT 1"
        ).fetchone()
    if row is None or len(row[0]) > MAX_SESSION:
        return None
    session = json.loads(row[0])
    return session if isinstance(session.get("turns"), list) else None


def build(session, *, agent_name, version, model, instruction, stdout, costs_rows, session_id):
    """Assemble the ATIF document. `session` may be None (stdout-only fallback)."""
    steps = []

    def add(source, message, **extra):
        steps.append({"step_id": len(steps) + 1, "source": source, "message": message, **extra})

    if session is None:
        add("user", instruction)
        add("agent", stdout, model_name=model,
            extra={"fidelity": "stdout_only", "reason": "no saved session in the trial database"})
    else:
        for turn in session["turns"]:
            role = turn.get("role")
            source = {"user": "user", "assistant": "agent"}.get(role, "system")
            fields = {"timestamp": turn["timestamp"]} if turn.get("timestamp") else {}
            if source == "agent":
                fields["model_name"] = model
                calls, results = [], []
                for index, call in enumerate(turn.get("tool_calls") or []):
                    call_id = f"call_{len(steps) + 1}_{index}"
                    calls.append({"tool_call_id": call_id, "function_name": call.get("name", "unknown"),
                                  "arguments": {"preview": call.get("args_preview", "")}})
                    outcome = "succeeded" if call.get("success") else "failed"
                    results.append({"source_call_id": call_id,
                                    "content": f"tool call {outcome}; output not exported by PRX"})
                if calls:
                    fields["tool_calls"] = calls
                    fields["observation"] = {"results": results}
            add(source, turn.get("content", ""), **fields)
    final = {"total_steps": len(steps)}
    if isinstance(costs_rows, list) and costs_rows:
        usage = [row.get("usage", {}) for row in costs_rows]
        final.update(total_prompt_tokens=sum(u.get("input_tokens", 0) for u in usage),
                     total_completion_tokens=sum(u.get("output_tokens", 0) for u in usage),
                     total_cost_usd=sum(u.get("cost_usd", 0.0) for u in usage))
    return {"schema_version": ATIF_VERSION, "session_id": session_id,
            "agent": {"name": agent_name, "version": version, "model_name": model},
            "steps": steps, "final_metrics": final,
            "extra": {"fidelity": "stdout_only" if session is None else "session_snapshot"}}


def write(path, document, environ=None):
    """Write the document with secrets masked; return the path."""
    text = mask(json.dumps(document, indent=2, allow_nan=False), environ)
    json.loads(text)   # masking must keep the document valid JSON
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text + "\n")
    return path
