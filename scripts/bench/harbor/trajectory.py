"""Step-by-step trajectory (ATIF) for one trial, built from what PRX persists.

Standard library only. The source is the transcript PRX exports after the
trial (`prx chat --transcript last`, see docs/chat-transcript-export.md): every
model step with its tool calls, each tool's full stored output as the
observation, and the per-request usage as step metrics. When the export is
missing (an older binary, or the export failed) the trajectory falls back to
the chat session PRX saves (`chat --save`): tool names, argument previews and
success flags only, with a note saying so. Secrets are masked before anything
is written.
"""
from contextlib import closing
import json
import os
from pathlib import Path
import re
import sqlite3

ATIF_VERSION = "ATIF-v1.4"
TOKEN_PATTERN = re.compile(r"(?:prx_|sk-or-|sk-|ibk_)[A-Za-z0-9_-]+")
MIN_SECRET = 8   # shorter environment values would mask ordinary text
MAX_SESSION = 16 * 1024 * 1024
TRANSCRIPT_SCHEMA = 1
SNAPSHOT_NOTE = ("PRX transcript export unavailable (older binary or export failed); "
                 "built from the saved chat session, tool outputs not exported")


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


def read_transcript(path):
    """Return the PRX transcript export at `path`, or None when absent or not one."""
    path = Path(path)
    if not path.is_file() or path.stat().st_size > MAX_SESSION:
        return None
    try:
        document = json.loads(path.read_text())
    except (ValueError, OSError):
        return None
    if not isinstance(document, dict) or document.get("schema_version") != TRANSCRIPT_SCHEMA:
        return None
    runs = document.get("runs")
    if not isinstance(runs, list) or not all(isinstance(run, dict) and isinstance(run.get("steps"), list)
                                             for run in runs):
        return None
    return document


def step_metrics(usage):
    """ATIF metrics of one model step from the export's per-request usage."""
    if not isinstance(usage, dict):
        return None
    names = {"input_tokens": "prompt_tokens", "output_tokens": "completion_tokens", "cached_tokens": "cached_tokens"}
    metrics = {to: usage[key] for key, to in names.items() if isinstance(usage.get(key), int)}
    if not metrics:
        return None
    extra = {key: usage[key] for key in ("cache_write_tokens", "source") if key in usage}
    if extra:
        metrics["extra"] = extra
    return metrics


def transcript_steps(transcript, model, add):
    """Append the ATIF steps of every exported run; tool results become observations."""
    pending, used = {}, set()   # export call id -> (agent step, ATIF call id); ATIF ids issued
    for run in transcript["runs"]:
        for step in run["steps"]:
            role = step.get("role")
            fields = {"timestamp": step["timestamp"]} if step.get("timestamp") else {}
            if role == "user":
                add("user", step.get("text", ""), **fields)
            elif role == "assistant":
                fields["model_name"] = run.get("model") or model
                calls, ids = [], []
                for index, call in enumerate(step.get("tool_calls") or []):
                    arguments = call.get("arguments")
                    call_id = str(call.get("call_id") or f"call_{index}")
                    # A call without a provider id is `<tool>#<index>` in every round.
                    unique = call_id if call_id not in used else f"{call_id}@{len(used)}"
                    used.add(unique)
                    ids.append(call_id)
                    calls.append({"tool_call_id": unique, "function_name": call.get("tool") or "unknown",
                                  "arguments": arguments if isinstance(arguments, dict) else {"value": arguments}})
                if calls:
                    fields["tool_calls"] = calls
                metrics = step_metrics(step.get("usage"))
                if metrics:
                    fields["metrics"] = metrics
                entry = add("agent", step.get("text", ""), **fields)
                for call_id, call in zip(ids, calls):
                    pending[call_id] = (entry, call["tool_call_id"])
            elif role == "tool":
                call_id = str(step.get("call_id"))
                facts = {key: step[key] for key in ("tool", "status", "executed", "output_bytes",
                                                    "output_truncated", "output_source") if key in step}
                if call_id not in pending:
                    add("system", step.get("output", ""), **fields, extra={"unpaired_tool_result": facts})
                    continue
                owner, atif_id = pending.pop(call_id)
                owner.setdefault("observation", {"results": []})["results"].append(
                    {"source_call_id": atif_id, "content": step.get("output", "")})
                owner.setdefault("extra", {}).setdefault("tool_results", []).append({"call_id": atif_id, **facts})


def build(session, *, agent_name, version, model, instruction, stdout, costs_rows, session_id, transcript=None):
    """Assemble the ATIF document from `transcript` (the PRX export), else from
    `session` (the saved chat session), else from stdout alone."""
    steps = []

    def add(source, message, **extra):
        steps.append({"step_id": len(steps) + 1, "source": source, "message": message, **extra})
        return steps[-1]

    if transcript is not None:
        transcript_steps(transcript, model, add)
    elif session is None:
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
    elif transcript is not None:
        # No settled ledger (a killed turn): the per-request usage PRX recorded.
        totals = transcript.get("totals") or {}
        names = {"input_tokens": "total_prompt_tokens", "output_tokens": "total_completion_tokens",
                 "cached_tokens": "total_cached_tokens", "cost_usd": "total_cost_usd"}
        final.update({to: totals[key] for key, to in names.items() if isinstance(totals.get(key), (int, float))})
    if transcript is not None:
        extra = {"fidelity": "transcript_export",
                 "runs": [{"run_id": run.get("run_id"), "status": run.get("status")} for run in transcript["runs"]]}
    elif session is None:
        extra = {"fidelity": "stdout_only", "note": SNAPSHOT_NOTE}
    else:
        extra = {"fidelity": "session_snapshot", "note": SNAPSHOT_NOTE}
    return {"schema_version": ATIF_VERSION, "session_id": session_id,
            "agent": {"name": agent_name, "version": version, "model_name": model},
            "steps": steps, "final_metrics": final, "extra": extra}


def write(path, document, environ=None):
    """Write the document with secrets masked; return the path."""
    text = mask(json.dumps(document, indent=2, allow_nan=False), environ)
    json.loads(text)   # masking must keep the document valid JSON
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text + "\n")
    return path
