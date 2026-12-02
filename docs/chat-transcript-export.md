# Chat transcript export

`prx chat --transcript <SESSION>` prints the stored record of one terminal chat
session as a single JSON document on stdout and exits. It reads the state
directory only: no provider is contacted and no daemon is needed, so it works
after `prx chat` has exited or was killed. It is the source a benchmark
harness uses for a full trajectory (see `scripts/bench/harbor/README.md`).

```bash
prx chat --transcript last                # the session of the newest stored row
prx chat --transcript <session-id>        # an id as `prx chat --list-sessions` prints it
prx chat --transcript last --last-run     # only the newest run of that session
prx chat --transcript spawn:<run-id>      # a spawned child's own session
```

`SESSION` is a chat session id, its `chat:<id>` or `chat:terminal:local-user:<id>`
key, a spawned child's `spawn:<run_id>` key (see below), or `last`. `last` is the terminal chat session that wrote the newest of the
workspace's 500 most recent stored rows; unlike `--session last` it does not
need a saved session snapshot, so a `--message` turn killed before it was saved
is found. `--transcript` cannot be combined with `--message`, `--session`,
`--continue`, `--list-sessions`, `--plain` or the controlled-chat flags.

Exit status: 0 with the document on stdout; 1 with a message on stderr and
nothing on stdout when the session has no stored rows, the store cannot be
read, or the session holds more than 200,000 rows (it is never exported in
part).

## What is read

The export is built from the session's rows of the event log
(`message_events`), read through the same session query the history replay
uses: rows of an erased scope and rows of a deleted rf message or reply are not
in it. The chat session snapshot (`chat --save`) is not read. Stored text is
exported as stored; nothing is re-read from a raw payload and nothing is
redacted a second time. What each field went through when it was written:

| Field | Stored form |
| --- | --- |
| user `text` | the user message as persisted: secrets redacted, then cut at 1 MiB, the chat input cap (a message delivered through the session mailbox is stored the same way) |
| assistant `text` | the reply as finalized: secrets redacted |
| `tool_calls[].arguments` | the call arguments with every string redacted and credential-named keys replaced |
| tool `output` (inline) | the compacted result the history keeps, secrets redacted |
| tool `output` (document) | the stored tool-output document, secrets redacted before it was chunked |

The tool rows are written only while `[memory.events] record_tool_events` is
`true` (the default). A one-shot run that was not saved (`--message` without
`--save`) still writes its rows.

## Document

```json
{
  "schema_version": 1,
  "session_key": "chat:terminal:local-user:9b1e...",
  "runs": [
    {
      "run_id": "<run id>",
      "started_at": "2026-11-29T10:00:00.123+00:00",
      "finished_at": "2026-11-29T10:00:41.900+00:00",
      "status": "completed",
      "provider": "openrouter",
      "model": "moonshotai/kimi-k2",
      "cost_usd": 0.0123,
      "steps": [
        { "index": 0, "timestamp": "...", "role": "user", "text": "List the files" },
        { "index": 1, "timestamp": "...", "role": "assistant",
          "usage": { "input_tokens": 5120, "output_tokens": 40, "cached_tokens": 4096,
                     "source": "reported" },
          "tool_calls": [ { "call_id": "call_1", "tool": "shell",
                            "arguments": { "command": "ls" } } ] },
        { "index": 2, "timestamp": "...", "role": "tool", "call_id": "call_1",
          "tool": "shell", "status": "succeeded", "executed": true,
          "output_bytes": 12, "output": "a.txt\nb.txt\n", "output_source": "inline" },
        { "index": 3, "timestamp": "...", "role": "assistant", "text": "Two files.",
          "usage": { "input_tokens": 5200, "output_tokens": 6, "source": "reported" } }
      ]
    }
  ],
  "totals": { "steps": 4, "requests": 2, "input_tokens": 10320, "output_tokens": 46,
              "cached_tokens": 4096, "usage_sources": ["reported"], "cost_usd": 0.0123 }
}
```

A field the store does not hold is left out; nothing is estimated for the
export.

Runs, in order of their first row:

- `run_id`, `started_at` (the first row's time).
- `status`: the stored terminal status (`completed`, `silent`, `failed`,
  `cancelled`) when the run has a `turn.finalized` row, and `interrupted` when
  it has none (the process was killed or crashed mid-turn). `finished_at` is
  the time of that row and is absent for an interrupted run.
- `provider`, `model`: the requested ones of the run's first response with a
  usage row (URL userinfo redacted), else those of its settlement.
- `cost_usd`: the settled cost (`usage.settled`); absent for an unsettled run.

Steps, in row order, with `index` counting from 0 within the run:

- `user`: `text`.
- `assistant`: one step per provider response. `text` is the stored reply and
  is present only on the response that ended the turn; the text a model wrote
  next to tool calls is not stored. `tool_calls[]` holds `call_id`, `tool` and
  `arguments` (a JSON value). `usage` comes from the response's
  `llm.request.usage.reported` row, written when the response arrived:
  `input_tokens` (provider-reported only), `output_tokens`, `cached_tokens`
  (cache read), `cache_write_tokens` (cache creation) and `source` (`reported`
  or `estimated`, the latter for a provider that reports no usage). Reasoning
  tokens and a per-response cost are not recorded. A response that arrived
  before an interruption keeps its usage step even when its calls or reply were
  never stored.
- `tool`: `call_id` (pairs it with the call), `tool`, `status`, `executed`,
  `output_bytes` (the size of the full result as returned), `output`,
  `output_source` and, only when the store does not hold the whole text,
  `output_truncated: true`. `output_source` is `inline` when the row's own text
  is the output, and `document_chunks` when the row held a preview of a stored
  document: the output is then the document's chunks in order, joined directly
  after a fixed-width cut and by a blank line otherwise. The chunker splits on
  markdown blocks, so whitespace between blocks can differ from the original;
  the text itself is complete. `output_truncated` is set when a result above
  its inline share has no readable document, or when a document has more than
  4,096 chunks.

`totals` sums the exported runs: `steps`, `requests` (responses with usage),
the four token counts, `usage_sources`, and `cost_usd` (settled runs only).

## Mailbox messages

A message delivered to the session's mailbox (from another session, a
scheduled result, a child notice) is exported once, as the history shows it:
its adoption row is the `user` step of the first run it woke, and the woken
run's own input row (the continuation input, which carries the same text) is
not exported. A message that has not woken a run yet is exported as a run of
its own, under the run id its adoption row stored. The `started_at` of a woken
run is the time of the adoption row, its first row.

## Child tasks

A spawned child (`sessions_spawn`) records every row under its own session,
`spawn:<run_id>`, so its steps are not inlined in the parent's export. The
parent's spawn call is an ordinary assistant `tool_calls[]` entry, and its tool
step's `output` is what the tool returned, which names the child
(`Sub-agent spawned (run_id: <run_id>)`). `prx chat --transcript
spawn:<run_id>` exports the child's own session, read as the terminal owner;
the child's model segments are folded into its task run there, as the history
replay folds them.

## Encrypted conversation scopes

Rows of an rf conversation stored under the encrypted scope are not terminal
chat sessions; the CLI holds no key for them and cannot address them. A chat
session id that names no stored rows fails with `session ... has no stored
rows`.
