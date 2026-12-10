# Unified turn context

PRX compiles one immutable capability snapshot for every model request. That
snapshot is the authority for what the model sees and what the runtime may
execute during that iteration.

The former monolithic Agent loop has been removed. Maintainers and internal
Rust callers should use the current owners and typed entry described in the
[Agent turn engine source migration](agent-turn-engine-migration.md); that note
also records the current repository-wide large-file inventory.

## Contract

The turn pipeline runs in this order:

1. Record the original input and obtain the source-bound turn decision. Build
   the system prompt from identity, behavior, channel context and admitted skill
   metadata. The prompt memory recall is read from the turn's scope whatever the
   decision selected; decision-selected evidence is a separate input.
2. Resolve selected tools from the pinned runtime catalog with configuration,
   runtime availability and exact MCP/WASM definitions.
3. Apply runtime middleware, then reapply non-negotiable exposure filters.
4. Compile the final core and appended-discovery `ToolSpec` lists into
   `CompiledToolContext`. Each list is canonicalized separately. Core names
   take precedence over duplicate appended names, and the core remains the
   first segment in native arrays, prompt schemas and snapshot fingerprints.
   Per-spec hashes use the capability catalog's shared fingerprint function.
5. Render that exact snapshot either as native provider tools or as the
   prompt-guided tool protocol.
6. Execute snapshot entries only with source-bound execution bindings. A name
   returned by the live discovery port goes through separate admission; it does
   not gain authority from appearing in a tool result. Policy, approval,
   preparation, idempotency and audit checks still apply before dispatch.
7. Append `llm.request.context.compiled` to the shared `message_events` stream
   before calling the provider. The event carries session/run/causation
   lineage, the final system-prompt hash and size, and a content-free tool
   snapshot manifest with overall and per-tool hashes.

This gives every entrypoint the same safety invariant:

```text
advertised tools == request ToolSpecs == executable tools for this iteration
```

Decision-constrained Agent requests also carry execution bindings for the
exact compiled definitions. The execution service checks the source envelope,
catalog generation, schema fingerprint and live backend bindings before
policy evaluation and again after approval/preparation/reservation, before
invoking the backend. A stale binding returns `stale_capability`; a reservation
that cannot be safely abandoned returns `indeterminate` without invoking the
backend. The decision-stage deadline bounds prediction;
it is not reused as the timeout of a subsequent provider/tool round trip.

An empty snapshot means no tools. A known tool omitted from the snapshot is not
executable, even if its backend remains registered. A genuinely unknown name
continues through the execution service's normal unknown-tool response so the
two failure modes remain observable.

Skills follow the same dependency rule. PRX must not advertise or inject a
skill when `skill_read` is excluded by global or model-specific configuration.
`skill_read` is a core prompt dependency; skill execution aliases remain
subject to normal selection and exposure rules.

## The call context

`TurnCallContext` (`src/context/call.rs`) is computed once per turn in
`TurnRuntimeService::open_turn_context_observed` and stored on the turn's
runtime context. The execution binding copies it into
`ToolExecutionContext::call`, and the execution service makes it the current
call context (a task-local, `crate::context::call::current`) around the
precheck and the backend invocation of every model-turn tool call.

It carries identity (owner, session key, run id, named agent, surface,
channel, task id), authority (the effective level and why it was derived:
sealed child scope or service policy), place (workspace root and working
directory), the model (provider, model, window, tool-calling), the catalog
generation and the memory partition.

Precedence: when a call context is present its level is the call's level
(`effective_autonomy::current` reads it first), and the shell, `file_read`,
`file_write` and `file_edit` tools take their working directory from it and
fall back to the directory they were built with only when no call context is
set (tests, operator and job dispatch). Tools do not re-read configuration
for the level or the directory. The budget handle, published surface and
control handles are not carried yet.

MCP dispatch and skill execution read the call's level through
`effective_autonomy::call_policy`, which starts from the call context. The
MCP registry is built once for all callers at the main agent's level; a
dispatch-time check (allow/deny view, HTTP transport, read-only refusal,
side-effect gate) uses the call's level, and a registry with a Full named
agent keeps the tools the lists filter for it (`mcp/level_view.rs`). Which
servers load, and the dedicated launch directory of each stdio server (one
long-lived process shared by all callers), do not depend on the call. Managed
skill execution takes every level decision from the call: the tool grant, the
excluded tool tiers, the review skip, the policy part of the run identity and
the side-effect gate. The run owner still comes from `effective_run_owner`;
where the call context carries an owner that differs, a debug log line (site
only, no value) says so. A skill process still starts in its skill root (or
the staged run directory of a managed run), not in the call's working
directory.

### Across the process boundary

A process-mode child (`sessions_spawn` with `mode: "process"`) runs in a
separate `prx session-worker` process. The parent decides the worker's call
context once, when it binds the worker manifest, and seals it into the
manifest as `call_context` (`WorkerCallContext`,
`src/session_worker/protocol/call_context.rs`). The manifest HMAC covers it
like every other manifest field.

The sealed value carries what the parent decided: the owner, the session key
and the named agent; the level and why it applies (`child_scope`); the
workspace root and the working directory; the provider and model; and the
published surface (the allowed names, the hidden names and the direct names).

The worker builds its call context from that value. It does not derive the
level, the workspace root, the working directory, the owner, the agent, the
model or the tool surface from its own configuration: `TurnRuntimeService`
holds the sealed value as `call_seed`, and `call_context()` takes these fields
from it when it is set (every other service computes them as before). The
worker still compares the sealed value with the sealed child scope or operator
publication and the signed generation binding (level, workspace and working
root) and refuses to start on any difference, so the existing integrity checks
are no stricter or weaker than before. The parent computes the surface with the
rules the worker used to apply itself, so what a process child can do does not
change.

Version: the call context carries `version`, and the manifest reference
envelope that opens a manifest in the worker is version 2. A parent and a
worker of different builds refuse each other with a "protocol version
mismatch" error naming both versions, instead of reading a manifest they do not
share. A manifest without a call context is refused the same way.

Configuration binding: the manifest seals the parent's effective configuration
(keyed digest over the whole effective value, its working root and its source
revision). The worker loads the configuration from disk and accepts it only
when that value reproduces the seal; the disk revision (file digest and write
counter) is not compared with the parent's recorded revision, because it moves
on with every configuration write while the parent's active generation keeps
the revision it was activated from when the effective value did not change.
The digest of the configuration files that the parent computes at spawn is
still compared with what the worker reads at start and after loading
(`config_generation_mismatch`), so a file changed between the spawn and the
worker's load is refused. A forged or altered seal is refused as before.

Refusal reasons: a worker (or the parent on its behalf) that refuses a launch
reports a short code instead of free text only: `manifest_invalid`,
`protocol_version_mismatch`, `config_generation_mismatch`, `config_changed`
and `config_source_mismatch`. The code leads the worker's reported error (so it
leads the run's failure text that the model reads), is a `reason` field on the
worker's own stderr line and on the parent's `sub-agent process ended with an
error` / `sub-agent process worker refused to start` lines, and is written to
the worker log by the parent when the parent itself refuses after the spawn
(`[parent] launch refused before the worker started: reason=...`). Capture of
the worker's stderr starts before the manifest is written, and a worker that
has already closed its stdin is classified from its own output.

Worker logs: the worker installs a tracing subscriber that writes to stderr
(stdout is the IPC channel and stays clean; `RUST_LOG` applies, default
`info`). The parent keeps what the worker writes to stderr, line by line and
redacted, in `<config dir>/logs/workers/<run id>.log` (directory mode 0700,
file mode 0600, at most 4 MiB per run, the newest 64 runs kept). The file
exists from the moment the worker is spawned, so a worker that dies at start
still leaves its stderr there. The parent logs the path as `worker_log` on the
`process worker log` line. Provider credentials are not part of the manifest or
the log: the worker resolves its credential from its sealed binding, as before.

## Replayed history on the gateway session route

The history of a Console or rf session turn is built from the session's stored
user and assistant rows (see "The transcript") plus the durable log rows of role `tool`
(`src/context/transcript/replay.rs`). Each earlier user message is replayed with its
stored attachment (the masked recall text before it and the date line after it,
`message.attachment.recorded`), so its bytes do not change between turns. Each
earlier assistant reply is preceded by the tool rounds of its run
(`tool.call.recorded` / `tool.result.recorded`), in the native envelope form the
turn loop uses in-turn. A call with no stored result is paired with a stub
result; a result with no stored call is dropped; a run without a stored reply
is not replayed. Replayed tool messages have no event id, so the compaction
provenance folds them into their round by shape. When the request is over the
warning threshold, the oldest replayed results become one-line stubs first.
The rows are not on the sync stream, and `conversation_turns` is unchanged.
Channels, scheduled turns and children are not covered yet.

The attachment row records what its recall text was built from: payload
`schema_version` 2 adds `sources` (`memories`, `events`, `documents`: the ids of
the recalled memories, the session and shared events quoted in the context
blocks, and the document chunks quoted as evidence). The lists may name more
rows than the clipped text finally holds, never fewer. A delete or forget of
any of those rows rewrites the attachment (empty recalled text, `blanked: true`,
date line kept); version 1 rows have no `sources` and are matched by text. Replay
reads `prefix` and `tail` only, so a blanked row replays as plain input.

## Channel history after an interrupted turn

A channel turn replays its earlier turns from the durable log only when the
newest logged user row is the current message and the newest turns of the log
equal the cached turns, role for role and text for text. The cache folds
consecutive user messages (a turn interrupted before its reply was stored) into
one turn, while the log keeps them as separate rows. While such a folded pair is
inside the 200-row window, the two views differ, the log is not used and the
cache is replayed; the provenance of the request names this as
`unavailable:turn_unmatched`. The turn is answered normally. Once the folded
pair has left the window, the log is used again. The log rows are not merged to
remove the difference: a merged turn would carry two event ids, and the source id
check cannot attribute a turn to two events. The same applies when the current
message's own row is not in the log: nothing is cut at an older identical
message, and the cache is replayed.

The channel instructions and the current-conversation block of a channel turn
are a prompt section (`channel_instructions`, a custom section after the standard
sections), joined like every other section, so the prompt hash of channel turns
changes once with this version.

## Replayed history in terminal chat

`prx chat` (TUI and `--plain`) replays the same two things, carried on the
stored chat turn's runtime record (`TurnToolEvidence` in
`src/agent/tool_evidence.rs`) and rendered by `turn_history::project`, so the
provider view, the compaction guard and the reducer form keep describing the same
canonical messages (the canonical history still holds the typed text only).

- Sent form. A user turn keeps what was put around its text when it was sent
  (the masked recall text before it, attached `@path` text and the date line
  after it) in the optional `sent` field of its record. The field is saved with
  the session JSON (`schema_version` stays 1; an older reader ignores the unknown
  optional field and an older file loads with no sent form). The provider view
  replays `prefix + text + tail`, so the first message has the same bytes in
  every request, after `/resume` and after a restart. The TUI, `/history`, the
  session list and exports show the typed text; the JSON export drops the field.
- Tool rounds. After each commit the run's `tool.call.recorded` /
  `tool.result.recorded` rows are read back and attached to the committed
  assistant turn (action `TurnRecordsAttached`), and when a saved session is
  loaded each reply is tied to its run by its text, from the newest back. The
  rounds are not saved with the session. The view holds them in the gateway's
  native envelope form between the user message and the reply; a reply with
  replayed rounds no longer carries the `[tool evidence: ...]` line, a reply
  without stored rows (an older session) keeps it. Before each turn the oldest
  replayed results become the gateway's one-line stubs while the request is over
  the warning threshold; compaction then runs unchanged on the canonical history.

## The transcript

`src/context/transcript/` is the single place that writes and reads the rows a
session's model history is made of; no other module imports the row writers or
the replay reader.

- Writers (`tool_rows.rs`): `RoundLog::append_calls` and
  `RoundLog::append_result` write the `tool.call.recorded` and
  `tool.result.recorded` rows of a provider round, and `append_attachment`
  writes the `message.attachment.recorded` row of a user message. All three go
  through `MemoryFabric::record_tool_round_event`: role `tool`, an event type
  other than `message.created`, so the sync stream, the history loaders and the
  handoff provenance match never see them. A new row kind is added in the same
  way (additive, role `tool`, own event type) and is not projected to the sync
  stream until rf agrees a shape. Stored text is the redacted form; the
  redaction is unchanged.
- Readers (`replay.rs`, reached through `Transcript`): a `Transcript` is built
  from a store and the `MemoryPrincipal` of one session. `replay_log` reads the
  session's tool, attachment and message rows; `tool_log` reads only the tool
  rows; `expand_turns` turns stored conversation turns into model-facing
  `History` (each user message with its stored attachment, each reply preceded
  by the tool rounds of its run) with `History::fit` as the stub step.
- Message text. `Transcript::load_turns` reads the user and assistant turns of
  a session from the log through `Memory::session_transcript_rows`: the session's
  own `message.created` rows, filtered by owner, session key and agent partition
  only, with none of the row-visibility tiers of the session-context reads. They
  are the rows the session routes already show through the `conversation_turns`
  projection, so the read exposes nothing new and is not a cross-session or
  cross-owner read. Selection: a mailbox adoption row is present; a continuation
  input (a user row whose `causation_event_id` names a `prx_mailbox` user row) is
  not; a row whose display turn is deleted is not; the newest 500 by event time
  with the row id as tie-break, oldest first. The Console and rf route and the
  mailbox-woken turn take their history from it, then `expand_turns` adds the
  stored attachments and tool rounds. A backend without the read (Postgres,
  Lucid, the encrypted scope) answers from `list_console_conversation_turns`,
  which is today's path. SQLite is the only backend that implements it.
- What is not behind the transcript yet: the writers of the user and assistant
  message rows (admission, the terminal commit and the chat events, all through
  `MemoryFabric`), the terminal chat session JSON and the child session store.
  Terminal chat keeps the session JSON as its history source (its handoff and
  compaction state lives there), child continuation keeps its text-only seed
  history, and the 500-turn bound is still a count, not the budget.

### Workflow lineage

A run made for one step of a Xin goal carries the goal id as its workflow id
and the step id (`RuntimeEnvelope.workflow`, `src/runtime/workflow_lineage.rs`).
The ids are attribution data; nothing allows or refuses anything by them.

- Every row the run writes stores the workflow id in the
  `message_events.goal_id` column, through `RuntimeEnvelope::message_scope`.
- The `tool.call.recorded`, `tool.result.recorded`, `tool.execution.*`,
  `llm.request.context.compiled`, `schedule.result.recorded` and
  `worker.result.created` rows also carry the payload keys `workflow_id` and
  `step_id`.
- A turn outside any workflow leaves the column NULL and the payload keys out.
  It never writes them as empty strings.
- Children inherit both ids: task-mode and process-mode `sessions_spawn`
  children (the process child through its sealed manifest), `delegate`, child
  segment runs, and a mailbox-woken continuation, which reads them from the
  child session record (`workflow`).
- A child refuses to start when its input receipt states another workflow id
  than its durable input row (an integrity check).
- A row rebuilt from a stored event after a restart (a process child's
  terminal row) keeps the workflow id but has no step id. Its step is found
  through `parent_run_id` = `xin:{step_id}:{epoch}`.

All tool calls of workflow `W`, in order (index `idx_message_events_goal`):

```sql
SELECT id, created_at, session_key, run_id, parent_run_id,
       json_extract(raw_payload_json, '$.step_id') AS step_id,
       json_extract(raw_payload_json, '$.round')   AS round,
       json_extract(raw_payload_json, '$.index')   AS call_index,
       json_extract(raw_payload_json, '$.call_id') AS call_id,
       json_extract(raw_payload_json, '$.tool')    AS tool
  FROM message_events
 WHERE workspace_id = ?1 AND goal_id = ?2 AND event_type = 'tool.call.recorded'
 ORDER BY id;
```

Add `AND json_extract(raw_payload_json, '$.step_id') = ?3` for one step and its
children, and `AND owner_id = ?` for an owner-scoped read. With an encrypted
conversation scope the payload is sealed, so the query can filter by `goal_id`
only: the step id, round, call id and tool are not readable by SQL there.

## System prompt layout and sources

Every surface builds its system prompt through one builder,
`src/context/layout.rs`. Each segment of the prompt is produced by a `Source`
(`src/context/sources/`, one file per source) that declares a slot. A source
cannot choose a position: the builder places stable sources first and volatile
sources last, and inside each group in slot order. One source fills one slot,
except caller sections added through `SystemPromptBuilder::add_section`, which
share the last slot and keep their insertion order. A source that renders
nothing is recorded in the section provenance and left out of the text.

The slot order is the order the prompt has always had:

| Slot | Source | Content | Stable within a session |
|---|---|---|---|
| `task` | `TaskSection` | task rules; one wording per native-tool mode | yes |
| `tool_evidence` | `ToolEvidenceSection` | the evidence-marker rule (terminal chat only) | yes |
| `context_handoff` | `ContextHandoffSection` | the handoff and lookup rule | yes |
| `safety` | `SafetySection` | the safety paragraph for the effective level | yes |
| `orchestration` | `OrchestrationSection` | orchestration guidance | yes |
| `skills` | `SkillsSection` | the skills index (metadata only) | changes when a skill is installed or removed |
| `workspace` | `WorkspaceSection` | the working directory | yes |
| `identity` | `IdentitySection`, or `RoleIdentitySection` for a named agent | identity files | changes when an identity file changes |
| `datetime` | `DateTimeSection` | the time zone; never the date, which is in the tail of the live user message | yes |
| `runtime` | `RuntimeSection` | host, operating system and model | yes |
| `delegated_role` | `DelegatedRoleSection` | the role and execution contract of a delegated child | yes |
| `custom` | `CustomSection` | sections added by embedded callers | caller's choice |

Where each surface gets its prompt:

| Surface | Sources |
|---|---|
| Terminal chat | the standard sources plus `tool_evidence` |
| Console and rf sessions, webhooks, single-shot and unnamed scheduled runs | the standard sources |
| Named agent (Console target, named cron or Xin job) | the standard sources with the agent's own identity in the `identity` slot instead of the main persona |
| Task child, inline `delegate` child, worker-process child | the standard sources plus `delegated_role` |
| Channels | the standard sources, then the channel instructions and current conversation as one custom section (`channel_instructions`, built in `src/channels/prompt_context.rs`) |

The system prompt hash recorded per request (`system_prompt_sha256`) is
computed over the assembled prompt together with the request-local tool
capability text that `src/agent/turn_context.rs` appends to it each round.

## Context engine: prefix, tail, hooks and entry points

The session prefix, the turn tail and the context hooks are what a turn adds to
the prompt around the stored history. They are built in these places:

- `src/context/api/open.rs` (`open_turn`) is the one opening of a request: the
  recall, the stored attachment row of the user message, the replay of the
  earlier turns with their tool rounds, and the fit to the budget.
- `src/context/api/prefix.rs` builds the session prefix, and
  `src/context/api/tail.rs` the turn tail.
- `src/context/api/hook_points.rs` holds the hook points of the tool result,
  the handoff and the child open.
- `src/context/api/round.rs` names the reduction points and the turn finalizer.

### Session prefix

The session's memory index, with the `session_opened` hook sections, goes at the
end of the system prompt. The prefix is rendered on the first turn of a session
that has no prefix row. It is recorded once as a `context.prefix.recorded` row
and replayed byte for byte on every later turn, even when the memories changed
meanwhile. A row is rendered again only when a handoff (`context.switch.created`)
was recorded after it. A session whose index is empty records a marker row with
no sections, so "no index" is frozen too. A forget deletes the prefix rows of its owner and workspace
(`src/memory/sqlite/rf_forget.rs`). When a memory the row was rendered from is
forgotten or changed while the row is being written, the row is deleted again
(`verify_recorded` in `src/context/api/prefix.rs`); the text already sent stays
for that turn. A session with no stored row (tool events not
recorded, or a backend without an event log) renders the prefix on every turn.
Child turns run no session-open hook and render no prefix hook section.

### Turn tail

The tail is the text placed after the user's message; it ends with the date line. It
is stored with the message and replayed with it, so a contribution is never
recomputed. In order:

1. The `turn_opened` hook contributions, each as a `[Hook context: <hook>]`
   block. A child's first input takes the `child_started` contributions instead,
   and runs no `turn_opened` hook.
2. On a Console or Chat turn, the `[Scheduled results]` note of the owner's
   unseen scheduled results. Its rows are marked seen in the same step.
3. The current date and time, `[Current date and time: ...]`
   (`current_time_tail` in `src/agent/turn_contracts.rs`).

The recalled-memory prefix and the task card are sent with the live message
only. They are stored beside the message (masked by redaction) and are not
replayed on later turns.

### Context hook points

| Point | Hook event | Accepted keys | Where it runs |
|---|---|---|---|
| `session_opened` | `session_opened` | `add_context` | the session prefix render (see above) |
| `turn_opened` | `turn_opened` | `add_context` | the turn tail |
| `tool_result` | `tool_call` | `replace_output`, `note` | each tool round, for each call of the round |
| `before_handoff` | `reduction_started` | `summary_instructions` | before a handoff or summary is built |
| `child_started` | `child_started` | `add_context` | the first input of a child, in place of the turn and session points |

The first `replace_output` contribution, in the order the hook manager returns
them (priority descending, then name), replaces the tool output; later ones are
ignored. Each `note` is appended to the output as `[Hook note: <hook>] <text>`.

### Transcript search and lookup

`transcript_search` searches the earlier messages of the owner's sessions in
the agent partition; its parameters and scope are in
[Transcript search](tools.md#transcript-search). A handoff note names the
events it moved out of the window, and `transcript_history_lookup` reads them
by the handoff id.

### Children

A child's first input is opened through `open_turn` (`src/runtime/child_turn.rs`):
the recall, the fit to the budget and the child-open hook contribution, with no
card. A continued child replays its stored turns and reads the replayed session
recall. The tool rounds of a task child are stored under its model segment runs
(`child-segment:...`, each segment's input row naming the task run as
`task_run_id`), not under the task run its reply is stored with; the replay
places them as the task run's own, in segment order: before a later segment's
input, before the task's reply, and, for a task that stored no reply (killed or
failed), after its input, before the next user turn. A call without a stored
result is paired with the stub result, as in any replayed round. The replayed
rounds are ordinary history for the fit, folding and handoff. A session without
segment rows replays exactly as before. A child that replays no turn (a delegate, the first input of a fresh
task or worker child) reads the recall with the session copy, and its
`[Current session context]` quotes the session that issued it
(`parent_session_key`): the parent's recent rows, under the child task gate
(a sibling task's rows stay out), the deleted and erased row exclusions and
the redaction of the recall. The parent's input that issued the child (the
causation of the child's recorded input, `parent_source_message_event_id`) is
left out of that copy: it is the request the child was issued for, not context.
On every surface, `[Current session context]` quotes conversation rows only: the newest 24 user and assistant messages of the
session. Runtime telemetry rows (role `event`: compiled-request digests, usage
reports, operation outcomes) are left out in the query, so they are neither
quoted nor counted toward the 24 rows. A child's later input segments use `enrich_input`
(`src/runtime/child_turn.rs`), which places the same replayed session recall in
front of the input and the date line.

### Terminal chat

The terminal turn uses the same parts: the turn tail and the session prefix are
built in `src/chat/run/provider_turn.rs`, and each user turn writes its
attachment row when the turn has a stored user event, so a later resume can replay it. On resume, the stored session's
attachments and tool rounds come from the event log when the saved turns pair
one to one with the message events (`src/chat/session_store.rs`,
`src/chat/turn_replay.rs`). Otherwise the saved session is used. A reply that
cannot be tied to its run keeps its tool evidence line.

A turn's message rows and its `turn.finalized` marker are written before the
session is saved, so a save that fails or times out (the chat then stops) leaves
the saved session behind the log. Every load (`--continue`, `--session`,
`/resume`) compares the saved session with the replay window it already reads
(`src/chat/session_reconcile.rs`): after the saved session's newest turn with a
known event id, each run with one user row, one later assistant row and a
`turn.finalized` marker with status `completed` naming that assistant row is an
answered turn and is appended with its event ids, in log order (only the reply
when the saved session ends with that run's request). Turns without a completed
marker (cancelled, failed, open) are not appended. Nothing is reconciled when
the newest known turn is outside the window, when a `context.switch.created`
row follows it, or when the saved session holds turns without an event id after
it; each case logs a WARN. The user sees `Recovered <n> answered turn(s) from
the event log: the last session save did not complete.` once per load, and the
log gets the WARN `session record was behind its event log; appended answered
turns` with the counts `appended`, `skipped_unanswered` and
`skipped_ambiguous`. The load saves nothing; the next save of the session
persists the appended turns, so a later load finds nothing more to append.

### Reduction points and commit

A turn reduces its request at three points, each a fixed list of reduction
steps (`src/context/api/round.rs`):

| Point | Steps |
|---|---|
| `pre_turn`, before the loop opens | `ClearOldResults`, `PreTurnCompact` |
| `next_round`, at the start of each provider round | `ClearOldResults`, `RoundCompact`, `RoundTrim` |
| `after_tools`, after a round's tool results are appended | `MidTurnTrim` |

`MidTurnTrim` keeps the documented order, handoff first and lossy trim after
it. It enters when the view is over the hard limit by the estimate the round
preflight uses (`plan_context_budget` over the reserved config, under the
planning `anchor::scoped` sets for the step). It then runs the durable phase
of the preflight (`preflight_durable_compaction`, adopted through
`adopt_preflight_compaction` exactly as `RoundCompact` adopts it: reported to
the session authority, view re-derived), so a long tool turn hands off as soon
as it crosses the limit instead of trimming earlier turns out of the view.
Only what is still over afterwards, or a view no durable compaction can
shorten (no durable scope, nothing foldable, a spent or failed switch), is
trimmed, by the preflight's projection phase (`preflight_trim_projection`),
which keeps the replacement and records a `switch` that degraded to the trim
as a `context.compaction.degraded` row. A failed summary never fails the turn:
the step falls through to the trim. The trigger recorded on these is
`after_tools`.

The projection trim (at `next_round` and `after_tools` alike) keeps the
current turn's progress. Everything older than the newest tool round of the
current turn (earlier turns, the handoff, the request, the turn's earlier
rounds) is removed first, in the usual front-first order; that newest round,
the assistant tool-call message and its results together, is never removed.
When even that round does not fit, its tool results are shortened: each step
halves the longest result still above 256 bytes, keeping its head and its tail
with a `[truncated N bytes]` marker between them, until the view fits or every
result is at that floor. The request goes back as before. A view under the
hard limit, or one with no tool round after the request, is trimmed exactly as
before. Without this the trim took the round the model had just asked for on
every round, and the model repeated the same calls without end. The view a
trim adopts is logged at debug level (`context budget trim adopted the
provider view`) as counts and positions only: message count, planned tokens,
hard limit, the kept round's start index and length, the kept rounds and the
shortened results.

The same keep-progress trim (`src/context/reduce/keep_progress.rs`) runs on
the two lossy trims outside the ladder. The overflow retry
(`overflow_retry`) uses it for its budget trims; its count-based fallback
keeps `keep_recent_messages` recent messages as before, widened to the whole
newest round of the current turn (and the one message in front of it, which
a protected handoff may take) when that round is longer, and shortens the
kept round's results when a compaction config is there to plan against. The
full-screen terminal chat's preflight trim after a rollover, or in its place
(`redux_preflight`), uses it unchanged. Neither writes a reducer note; both
log the adopted view on the same debug line with their trigger. Before a turn
starts the terminal chat's view holds no tool round of that turn, so there
the trim matches the old one.

A `mid_turn_trim` or `round_trim` note whose `current_turn_tool_rounds_kept`
is `null` while `items_removed` is not zero did not run the lossy trim: the
step's durable handoff or summary brought the view under the hard limit, the
projection trim found nothing to do, and the removed items are what the
handoff folded. The current turn's rounds are then whole in the view unless
the handoff note lists them as folded tool round-trips.

The turn ends through `commit`, which is the turn finalizer
(`agent::terminal::finalize_turn`): it commits the outcome, prices the turn and
records the receipt.

## The reduction ladder

Every step that makes a request smaller is a `Reducer` in `src/context/reduce/`.
A reducer declares a tier, says whether the request still needs it
(`applies`), and reports what it removed (`apply`). The entry point `ladder`
runs the reducers it is given cheapest tier first, keeps the caller's order
inside a tier, runs only those that apply when their turn comes, and returns a
`Report` of what ran. The state a reducer works on is the caller's own type, so
each surface lists the reducers it runs.

| Tier | Meaning | Reducers today |
|---|---|---|
| `Clear` | replace old tool results in the view by a stub; the log is untouched | `StubReplayed` (terminal line mode, replayed results), `ClearOldResults` (every surface that runs the engine) |
| `Handoff` | move old turns out of the window behind a handoff note or summary | `PreTurnCompact`, `RoundCompact` |
| `Trim` | drop messages from this request's view; the last resort | `RoundTrim`, `MidTurnTrim` (which first runs the durable phase of the preflight) |

Offloading an oversized tool result to a stored document happens once, when the
result is recorded (`src/agent/tool_result_recording.rs`), and is not a step of
the ladder.

Files: `mod.rs` (trait, tiers, report, `ladder`), `stub_replayed.rs`, `clear.rs`, `normalize.rs`,
`compact.rs`, `trim.rs`, `engine.rs` (the loop's step states and the report of a
durable compaction), `preflight.rs` (the durable and the projection phase of the
provider preflight), and the former `agent::compaction` code split by
responsibility: `summary.rs`, `handoff_note.rs`, `roundtrips.rs`,
`provenance.rs`, `audit.rs`, `patch.rs`. `src/agent/compaction.rs` only
re-exports them.

Which surface runs which step, in order (the order is today's behaviour):

| Surface | Before the loop | Each provider round | After a round's tool results |
|---|---|---|---|
| Console, rf, channels, scheduled runs, task and process children | `ClearOldResults`, `PreTurnCompact` | `ClearOldResults`, `RoundCompact`, `RoundTrim`, then the protocol repair | `MidTurnTrim` |
| Terminal chat, line mode | `StubReplayed`, then the chat preflight compaction (not yet a reducer) | as above, inside the engine | as above |
| Terminal chat, full-screen | the dispatcher rollover and trim (not yet a reducer) | as above, inside the engine | as above |

### The tool-call protocol after a reduction

Every trim removes from the front of the view and stops where the request
fits, so it can leave a shape strict providers reject: the assistant message
that called a tool as the first message (its user message was the one removed),
a round cut from its results, or a result without its call. The Gemini family,
reached natively or through a gateway, answers with `function call turn comes
immediately after a user turn or after a function response turn`. A provider-bound
list therefore holds these invariants after any reduction:

1. The first non-system message is a user message, or the handoff or summary a
   compaction wrote.
2. An assistant tool-call message is followed at once by the tool results for
   exactly its call ids.
3. No tool result stands without its call.
4. An assistant tool-call message follows a user message or tool results.
5. The live user message is never removed.

The trims cut a round as one unit (`drop_leading_round_at`, called by the
shared removal primitive and by the aggressive trim), and one repair pass,
`src/context/reduce/normalize.rs`, runs once per provider round right after the
ladder (also where there is no compaction config), after the full-screen chat
trim, and removes what is left: results without a call, rounds with a missing
result or in the wrong place, and opening assistant text that is not a
compaction note. A tool-call message that follows assistant text is removed
wherever it stands (the loop writes assistant text only as the last message of
a turn). It never removes a user message and is idempotent. On a valid list it
makes one pass over the roles, parses each tool-call message once (its call
ids, in a small vector) and counts the results behind it; tool results are
parsed only when a round has more results than calls. A trim that took the
turn's own request leaves its rounds, and the restore puts the request back
directly after the system prompt and the notes a compaction wrote, so a
surviving round follows a user message and never a note. After a replacing
compaction the request returns at the tail, or in front of a tool round that
heads what the compaction left. With as many results as calls the pass does not
check that a result carries its call's id. When it changes anything it logs one info
line with counts (`request repaired for the tool-call protocol`). The gateway
replay does not replay the tool rounds of an assistant reply whose user message
fell outside the 500-row read.

`ClearOldResults` (`clear.rs`) is the first step on every surface that runs the
engine and has a compaction config. While the request is over the warning
threshold of the budget (the one the handoff compaction also keys on), it
replaces the oldest tool results of the view by the one-line stub, oldest
first, and stops as soon as the request is under it. It never touches the
results of the current turn (after the latest real user message) or of the
newest three tool rounds before it (the turn starts at the request the loop
recorded when it opened, or at the latest real user message when that is
earlier; `KEEP_RECENT_TOOL_ROUNDS`; the
`keep_recent_messages` setting counts messages, not rounds), nor a result that
is already a stub. A stub keeps its message and call id, so the round stays
whole; the stored rows are not modified. The stub names the tool, a status
(`error` when the result text starts with `Error`, else `ok`), the size and how
to get the output back: the stored document and `document_get_chunk` when the
output was stored at record time, else a rerun of the tool. The wording is one
function, `cleared_result_text`, shared with the terminal replay stub; it
repeats a tool name only in the tool-name charset (at most 64 bytes) and a
document id only as `tool-output:<tool>:<16 hex>` read from the result's
trailing reference block, else the stub says the output is not kept. A tool
name outside the charset (or over 64 bytes) is written in the id as
`t-<first 16 hex of sha256(name)>`, so the stub still names the document while
it shows the tool as `unknown`. Before PRX appends its own block, every
`[document_ingest_ref]` and `[/document_ingest_ref]` tag in the tool's own text
is written with a space before the bracket, so only PRX's block can be read as
a reference. A step
that clears emits `reduction_finished` with `step = "clear_tool_results"`.

Tool results are admitted per round, at write time, before any of these steps
(`src/agent/turn_engine/round_admission.rs`). Each result has its own cap: the
characters left in the reserved window before the round, at three characters
per four tokens, at least 200 and at most 48,000 (16,000 for MCP results). When
the round's results at those caps fit together into the hard limit under the
after-tools planning (the usage anchor when one is in force), every result is
admitted at its own cap. Otherwise the round gets the hard limit less what no
reduction removes: the system message, the live turn from its request on
(earlier rounds of the turn and this round's tool-call message included) and,
when anything older could be folded, the 600-token handoff note allowance. That
budget is split across the results by water-filling, smallest first. A result
whose share is below its demand is cut to the share less 120 tokens for the
reference block, at its own measured characters per token less a tenth, never
below 200 characters. A cut result is stored as a document exactly as an
oversized result is; nothing is dropped, every call keeps its one result
message in call order, and the whole output stays readable through the
document. When the turn can call `document_get_chunk`, the reference block
ends with `read_with: document_get_chunk chunk_id=<document_id>:chunk:<0..n-1>`
before its closing tag (chunk ids are 0-based). A round admitted under a round
budget logs one info line with counts.

Steps that still run outside the ladder: the overflow retry (compaction, then a
budget trim or an aggressive trim), the dispatcher rollover, the line-mode chat preflight compaction, the manual `/compact`, and
the tool-surface deferral at turn opening (`src/runtime/turn_context/tool_fit.rs`).

## The request budget

The budget arithmetic lives in `src/context/budget.rs` (`src/agent/context_budget.rs`
only re-exports it). The history is compared with a hard limit and a warning
threshold: the limit is `max_context_tokens` less the reply reserve and the
measured tool surface (both capped, see `docs/configuration.md`), the threshold
0.85 of the limit. The reduction steps decide against one estimate of the
history, built in this order of preference:

1. With an anchor: the local count planned under the ratio the provider
   showed on the last request. After a response that reports `R` input tokens
   for a request whose local plan (history plus tool surface, no safety
   factor) was `P0`, the ratio is `k = R / P0`. A local count `L` is scaled as
   `apply(L) = ceil(L * k) + margin`, with
   `margin = max(2% of ceil(L * k), 16)` (`ANCHOR_MARGIN_PERCENT`,
   `ANCHOR_MARGIN_FLOOR_TOKENS`). Because `k` was measured on history plus
   tool surface, a reduction step plans a history of local count `H` as
   `apply(H + T) - T_reserved` (`anchor::Planning`), where `T` is the local
   count of the published tool surface and `T_reserved` the same surface as
   the limit reserves it. Removing a message therefore lowers the estimate in
   proportion, and nothing constant stays behind from content that is gone.
2. Without one: the local tokenizer count. When only the character heuristic is
   available (the tokenizer did not initialize) it is doubled for safety, and
   no anchor is formed from a heuristic measurement.

An anchor is formed only when `P0` and `R` are both at least 500 tokens
(`ANCHOR_MIN_TOKENS`) and `0.800 <= k <= 1.600`
(`ANCHOR_RATIO_MIN_MILLI`, `ANCHOR_RATIO_MAX_MILLI`). The band is a starting
value, not a measurement: provider tokenizers count about 0.8 to 1.3 times the
cl100k proxy on prose and code and up to about 1.5 on dense JSON or non-Latin
text. A lower ratio more likely means the provider counted only part of the
request (for example only what was not served from a prompt cache), and one
above 1.6 means it counted what the local estimator does not see or counted
twice. A refused ratio leaves the request on the local estimate, unchanged,
and is recorded with its reason (`ratio_out_of_band`). The constants are in
`src/context/budget/anchor.rs`.

The ratio applies only while the local count of the request being planned is
at most twice `P0` (`ANCHOR_OUTGROWN_FACTOR`). A larger request has outgrown
the anchor: a ratio measured on a small request is dominated by fixed framing
the local estimator does not see, so the request is planned from its local
count plus the 2% margin (`apply(L) = L + margin`) and its compiled row records
`fallback: anchor_outgrown` with `ratio` 1.0. A smaller request keeps the
ratio, and the next reported request becomes the anchor as usual.

The trim after the tool results compares the tool surface of the round, so a run
of a shared session does not use the anchor of another run whose tool surface
differs; it falls back to the local estimate.

Why the lower bound is 0.800. A low ratio is the one that lets more through:
an anchored request may carry up to `1 / (k * 1.02)` times the local tokens
the unanchored limit allows. At window 128000 with a reply reserve of 16384
the input window is 111616; at `k = 0.800` an anchored request of local size
up to 136785 passes, 1.23 times the input window; at `k = 0.600` it was
182380, 1.63 times (for a history limit of 101616: 124530 and 166040). If the
low ratio came from a partial count rather than a smaller tokenizer, the
request is that much larger than the provider accepts, and the overflow
recovery handles it. At the upper bound `k = 1.600` the factor is about 0.61:
a high ratio only trims earlier.

Which quantities are scaled. Multiplied by `k`: the local history plus the
local tool surface, in every comparison a reduction step makes
(`plan_context_budget`, the token-aware trims, the mid-turn step's test (the
preflight's `plan_context_budget`) and the compaction trigger, all through `planning_history_tokens` or
`plan_context_budget` under `anchor::scoped`), and in the window check of the
whole request. Not multiplied: the reply reserve, the window, the limit, the
threshold and the caps on them (the window/2 cap on reply plus tools, the
window/4 shares in `src/agent/budget_inputs.rs`); the window policy is
unchanged, and without an anchor every comparison is the old one.

The steps and the window check agree. The limit of a step is
`window - reserve`, with `reserve = reply + T_reserved` while the window/2 cap
does not bind, so `apply(H + T) - T_reserved <= window - reply - T_reserved`
is `apply(H + T) <= window - reply`, the comparison `check_request_window`
makes on the anchored estimate. A request the steps accept is not reported over
the window. The exception is a binding window/2 cap with a tool surface over
its window/4 share, or with a configured reply reserve of half the window or
more; the same numbers disagree there without an anchor too, and that is the
window policy, not the calibration.

Worked example, the tool reserve. Window 128000, reply reserve 16384, tool
surface `T = 10000`, `k = 1.300`; the history limit is
`128000 - 16384 - 10000 = 101616` and the input window 111616. Scaling the
history alone, as before, let a history of local 76633 through:
`apply(76633) = 99623 + 1992 = 101615`, under the limit, while the whole
request is `apply(86633) = 114875` against 111616, over the window (the true
request, `1.3 * 86633 + 16384`, is about 129007 with the reply, over 128000).
Planning `apply(H + T) - T`, the largest history let through is 74175:
`apply(84175) = 109428 + 2188 = 111616`, so the step compares
`111616 - 10000 = 101616` with the limit 101616, and the window check compares
111616 with the input window 111616; both accept. The true request is
`1.3 * 84175 + 16384`, about 125812, within 128000.

Worked example, a small window (`reserve_tokens = 4096`, window 16000, a tool
surface of 4000 local tokens): the reply reserve is capped at 4000 for the
window check, reply plus tools at 8000 for the steps, so the limit is 8000 and
the warning threshold 6800. A request with local history 6000 and tools 4000
(`P0 = 10000`) is answered with `R = 11000`, so `k = 1.100`. The next request
has local history 6500: the step plans `ceil(10500 * 1.1) = 11550` plus 231,
which is 11781, less 4000: 7781. It is over the threshold and under the limit.
A trim that removes 2000 local tokens leaves 4500, planned as
`9350 + 187 - 4000 = 5537`: the estimate shrank with what was removed. The
window check of the request with history 6500 sets 11781 against an input
window of `16000 - 4000 = 12000`.

An anchor is kept per session: it lives next to the tool-surface reserve of the
session, so it outlives a turn. The terminal chat owns one reserve for its
lifetime. Gateway, channel, embedded `Agent`, scheduled (cron, Xin and the
heartbeat's Xin tasks) and child-session turns (task mode in the parent, process
mode in the worker, across steers, mailbox deliveries and task-mode
continuations) take theirs from a process-wide map keyed by the session key
(`src/context/budget/session_reserves.rs`, least recently used past 1,000
sessions). A process-mode continuation starts a new worker with an empty map,
so its count starts again at 1. A single-shot run without a scheduled source (a skill evaluation
case) and a delegate call keep an anchor for their own turn only. With a
per-session anchor, the `request_ordinal` of the records below keeps counting
across the session's turns; with a per-turn one it starts again at 1 on every
turn. It is used only while the requested provider and model, the system prompt
and the tool surface are those of the request that produced it, and it is formed
only from a response served by the requested provider and model. The probe and
the anchor both hold the requested provider and model, so they compare like
with like. A response whose serving provider (compared with URL userinfo
redacted on both sides, as a failover chain reports its member by the redacted
label) or serving model differs from the requested one forms no anchor
(`served_by_fallback`): its count describes another tokenizer. A request routed
through a `hint:` model resolves to another model name and so never anchors.
The system prompt is checked by the hash of the first system message only: a
change to any other message, to text injected into a later message, or to what
a hook adds after the preflight is not seen, and the ratio absorbs it. The tool
surface is checked by the digest of the published specs (the same per-spec
digest the compiled snapshot uses, reused from the digests the round already
computed for its decision record), taken at the preflight, so a different
surface with the same counts invalidates the anchor. It is replaced by the next
response that gives a usable ratio, cleared by one that does not, and dropped
when the provider rejects a request for its size.

Where the local estimate stays. The pre-turn step (it runs before the surface
is measured), the chat front end's footer and `/compact` decisions, the
overflow-retry trims and cost admission. A provider that reports no usage
(streaming without a usage frame, custom endpoints that omit it) never
anchors. Providers that report only part of the prompt, such as Ollama, whose
`prompt_eval_count` the adapter forwards as the prompt tokens with no cache
split and which is believed (not verified here) to count only the tokens
Ollama evaluated when part of the prompt is served from its cache, fall
outside the band in that case and stay on the local estimate. Images and other
attachments are measured locally as markers only, so an image-heavy request
gives a ratio above the band and is not anchored; this work does not count
images.

The planning is set around the round's reduction steps and the mid-turn trim
(`anchor::scoped`). Two functions keep it from leaking:
`estimate_history_tokens` is always the local count, used for every
measurement of a slice and every number reported to a hook or an event, and
`planning_history_tokens` is the only one that applies the calibration, used by
the planning comparisons. Numbers sent to hooks and events (`tokens_before`,
`tokens_after`, `used_context_tokens`, the removed tokens of a trim) are local.
The `used_tokens` of a budget snapshot taken inside the scope is the planned,
calibrated figure; it appears in log lines and in the context-switch
degradation audit record, and in no request record.

After the reduction steps of each round, the host sets the request estimate
against the window once (`check_request_window`). It refuses nothing: a request
still over the window is sent and the provider-overflow recovery handles it; the
check is logged and recorded.

Records. Every token field below is one of: local (the local tokenizer count
with no safety factor), budgeted local (the local count, doubled when the
character heuristic measured it), provider (a count the provider reported) or
calibrated (scaled by an anchor, with its margin). No field mixes them except
`budget.window.estimate_tokens`, whose kind follows whether an anchor was in
force.

`llm.request.context.compiled`, `request_estimate` (all budgeted local; the
`budgeted_*` fields describe the history the preflight planned, the others the
messages finally prepared):

| Field | Kind |
| --- | --- |
| `messages_bytes`, `messages_chars` | local size of the prepared messages |
| `messages_tokens` | budgeted local |
| `native_tool_tokens`, `instruction_tokens` | budgeted local |
| `budgeted_messages_tokens` | budgeted local |
| `budgeted_total_tokens` | budgeted local |
| `total_tokens` | budgeted local |

`llm.request.context.compiled`, `budget` (additive):

| Field | Kind |
| --- | --- |
| `request_ordinal`, `anchor_request` | ordinals (`anchor_request` is `"none"` without an anchor) |
| `reported_input_tokens` | provider, of the anchor's request |
| `anchor_planned_tokens` | local, of the anchor's request |
| `ratio` | three decimals; the ratio in force, or the last one refused |
| `fallback` | why no anchor was used: `first_request`, `no_usage`, `system_prompt_changed`, `tool_surface_changed`, `ratio_out_of_band`, `too_small`, `heuristic_source`, `model_changed`, `served_by_fallback`, `overflowed`; `anchor_outgrown` when an anchor is in force but the request is more than twice its size, so the ratio was not applied (the anchor fields stay filled) |
| `local_estimate_tokens`, `local_history_tokens`, `local_tool_tokens` | local |
| `anchored_estimate_tokens` | calibrated, history plus tools; `null` without an anchor |
| `window.window_tokens`, `window.input_window_tokens` | configuration (window, window less the capped reply reserve) |
| `window.estimate_tokens` | calibrated with an anchor, budgeted local without one |
| `window.over_window` | the check's result for `estimate_tokens` |

`llm.request.usage.reported`, written when the response arrives:

| Field | Kind |
| --- | --- |
| `iteration` | the provider round of the turn, as in the tool rows' `round` |
| `provider`, `model` | the requested ones (URL userinfo redacted) |
| `request_ordinal`, `anchor_request` | ordinals |
| `reported_input_tokens` | provider, of this request |
| `ratio` | provider over local, of this request, kept or refused |
| `completion_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens` | provider |
| `usage_source` | `reported` (the provider's counts) or `estimated` (local counts for a provider that reports none) |
| `local_estimate_tokens` | local, history plus tools |
| `anchored_estimate_tokens` | calibrated; `null` without an anchor |
| `local_error_tokens`, `anchored_error_tokens` | estimate minus reported |

## Request provenance

The `llm.request.context.compiled` row carries one additive object,
`provenance`, that answers "why does this request look like this" and "what
broke the cache". It holds hashes, counts, names and typed reasons only: no
prompt text, no message text, no file path and no memory key. Code:
`src/context/request_provenance.rs`.

| Field | Meaning |
|---|---|
| `version` | shape version, `1` |
| `segments` | the system prompt's manifest, one entry per source in layout order: `slot`, `source`, `stable` (false for a volatile source), `included` (false when the source rendered nothing), `chars`, `bytes`, `sha256` of the segment text. `null` when the system message is not a prompt the layout compiled in this process (for example a skill section was removed afterwards) |
| `segments_match` | `exact` when the sent system message is the compiled prompt, `prefix` when a surface or the engine appended text after it, `null` with no manifest |
| `system_extra_chars` | characters after the compiled prompt (`0` when exact) |
| `tools` | `published` (the snapshot's tool count), `deferred` (registered tools this turn did not route; callable through `capability_search`), `surface_sha256` (the snapshot hash already in `tool_snapshot`) |
| `history` | messages before the live user message: `messages` by role (`user`, `assistant`, `tool`, `other`), `tool_rounds` (runs of tool results), `stubbed_results` (results replaced by a stub), `attachments_replayed` (stored attachments replayed; `null` where the surface does not count them), `chars`, `bytes`, and `after_live` (messages and chars after the live message, this turn's own tool rounds) |
| `live` | the live user message: `chars`, `bytes`, and `attachment` (`prefix_chars`, `tail_chars`, and the counts of `events`, `memories` and `documents` it quotes) or `null` when the surface noted none or the message was changed after it was built |
| `reducers` | the ladder steps considered since the previous request row of the turn: `reducer`, `tier`, `applied`, `reason` (`over_warning`, `over_hard_limit`, or `not_needed` for a step that was entered on every round and changed nothing, recorded with `applied: false` and `items_removed: 0`), `items_removed`, `tokens_removed`, `bytes_removed` (each `null` when the step was skipped or did not measure it), and for `round_trim` and `mid_turn_trim` `current_turn_tool_rounds_kept` (the current turn's tool rounds the trim left in the view) and `tool_results_shortened` (results of the kept newest round cut to a head and a tail), both `null` when the view held no tool round of the current turn to keep or the step did not trim |
| `hooks` | always empty today; context-contributing hooks do not exist yet and the key keeps the shape stable |

The segment hashes are computed once per compile of the system prompt (the
fingerprints the layout always kept); history is counted, not hashed. The
manifest travels beside the prompt text, which is byte-identical to before. It
reaches the engine through a small process-local table (32 prompts), so the
terminal chat, the gateway, scheduled runs, task children and the process
worker (which builds its prompt in its own process) all report it. The lookup
takes a prompt whose hash equals the sent system message's hash; failing that,
and only among prompts compiled by the same task, the longest one the message
starts with (`segments_match: prefix`). Another task's manifest is never used;
a request that matches neither records `segments: null`.

Reducer notes and the live attachment are filed per task and stamped with the
run id. The engine opens the task's notes at the start of a turn and drops
those of any other run (or of an unknown run), a request row reads only the
notes of its own run, and it clears the reducer notes it read, so a ladder that
ran with no row after it cannot show on a later turn. The live note stays for
the later rounds of the same run. The notes of at most 128 tasks are kept; when
a new task evicts the oldest one, that task's notes are lost and its next rows
show empty `reducers` and a null `live.attachment`: a diagnostic loss only.

To read it, with sqlite:

```sql
SELECT json_extract(raw_payload_json, '$.iteration'),
       json_extract(raw_payload_json, '$.provenance.segments_match'),
       json_extract(raw_payload_json, '$.provenance.reducers')
FROM message_events
WHERE event_type = 'llm.request.context.compiled'
ORDER BY rowid DESC LIMIT 5;

SELECT json_extract(s.value, '$.slot'), json_extract(s.value, '$.chars'), json_extract(s.value, '$.sha256')
FROM message_events, json_each(raw_payload_json, '$.provenance.segments') AS s
WHERE event_type = 'llm.request.context.compiled'
ORDER BY rowid DESC LIMIT 12;
```

## Ownership

| Concern | Owner | Rule |
|---|---|---|
| System prompt segments | `src/context/sources/` (one source per slot), placed by `src/context/layout.rs` | Entrypoints supply `PromptContext`; they do not concatenate their own copies |
| Public prompt builder | `src/agent/prompt.rs` (`SystemPromptBuilder`) | A facade over the layout; embedded callers add sections through it |
| Per-turn capability snapshot | `src/agent/turn_context.rs` | The only bridge from selected `ToolSpec`s to provider representation and execution allowlist |
| Prompt-guided tool syntax | `src/tools/prompt.rs` | One renderer; do not copy the protocol into an entrypoint or provider |
| Tool schemas and availability | canonical tool registry/catalog | Do not maintain a parallel description array for model exposure |
| Tool execution | `ToolExecutionService` plus the compiled exposure guard | Registered does not mean exposed |
| Skill selection | skill catalog/RAG plus `skill_read` dependency check | Do not inject unusable skills |
| Context rollover | `context::reduce` handoff builder (`handoff_note.rs`, `patch.rs`) plus `message_events` | Cold history becomes an exact reference, never an invented summary |
| Transcript recovery | `transcript_history_lookup` | Resolve only referenced events inside the authenticated workspace/session |

Providers may delegate textual rendering to the canonical renderer for direct
provider APIs, but they must not invent another protocol or broaden the supplied
snapshot.

## Durable provenance

Request-context events are transcript metadata, not another prompt source. They
make an old turn's effective state discoverable by the existing message-event
history lookup without copying prompt text into the database:

- `system_prompt.sha256` identifies the final coalesced system message sent to
  the provider; `system_prompt.chars` supports operational comparison.
- `tool_snapshot.sha256`, `count`, `native_tools`, and ordered tool names plus
  per-spec hashes identify the exact request-local capability snapshot.
  `tool_snapshot.count` is the wire count: the specs the provider receives.
- `tool_surface` breaks the published surface down where the context budget
  measures it: `registry_roots` (root tools in the turn's registry),
  `routed_roots` (roots selected for this iteration), `published_specs` (specs
  those roots published after alias expansion and exposure filtering) and
  `by_adapter.{native, mcp_alias, skill, wasm}`. One root may publish many
  specs — a selected dynamic capability can add an exact alias schema —
  so `published_specs - routed_roots` is the number of alias specs beyond their
  roots. The block is re-taken when the switch-recovery tool is published
  after the preflight; a request-middleware rewrite of the tool list shows in
  `tool_snapshot.count` but not here.
  The chat route-decision log reports the registry root count as
  `registry_root_tools`; it is not a wire count.
- Adopted decision-constrained entries include a `decision` block with the
  issued decision ID, exact compiled snapshot ID, pinned catalog generation,
  directive kind and constraint count. `discovered_count` is zero until the
  mid-turn discovery producer is connected; it does not count catalog entries
  that were never selected. Legacy entries carry no decision block value.
- The message-event envelope supplies workspace, owner, session, run,
  causation, config-generation, agent/persona, and visibility lineage.
- `request_estimate` carries sizes and token estimates only. Its
  `budgeted_messages_tokens` and `budgeted_total_tokens` are what the
  context-budget preflight planned the request against; they are `null` only
  on a turn that runs without a compaction config. No production call site of
  the loop engine passes a literal `None` any more, which
  `tests/architecture_boundaries/main.rs` pins; the
  session worker budgets when its manifest carries a compaction config. The
  Gateway webhook turn (`POST /webhook` and the WhatsApp, Linq and Nextcloud
  Talk webhooks) is budgeted like the CLI, TUI, chat, IM channels and Console
  sessions. It budgets against the effective window of the model it serves
  (explicit agent compaction, then `[model_settings]` windows and reserves,
  deprecated `[[router.models]]` window metadata, catalog limits, and finally
  the built-in fallback),
  as the CLI and TUI do. The native tool payload it reserves is the document
  the provider's tool-schema dialect puts on the wire, not always the
  published one: the Anthropic and Gemini cleaning inlines every `$ref`, so a
  `$defs` entry referenced three times is sent, and reserved, three times. A
  failover chain whose members declare different dialects reserves the
  published document.

The full system prompt, skill instructions, and tool descriptions/schemas are
deliberately not duplicated in `raw_payload_json`; they can contain private
workspace context and are already owned by their canonical sources.

The default `agent.compaction.mode = "switch"` follows the same ownership rule.
When the hot provider window crosses its budget, PRX proves that the cold
user/assistant messages map to an exact, contiguous set of durable
`message_events`. It then replaces only the in-memory/provider projection with
a versioned `[context_handoff]` JSON note containing a generation number,
parent-handoff lineage, the source event IDs, row range, retained-message
count, and ready-to-call arguments for `transcript_history_lookup`. It also
appends a `context.switch.created` audit event. No summary model or memory-flush
prose runs in this mode, and the source events are neither rewritten nor
deleted. A later rollover can reference the prior handoff event exactly, so
repeated switches form an auditable generation chain within the same durable
session.

The messages a switch keeps word for word are decided by tokens. Newest
first, a non-system message is kept while the kept messages together stay
within `min(window / 4, (window - reserve) / 2)` tokens (the newest message is
always kept), and `keep_recent_messages` (default 12) is the upper bound on
their count. A short history of large messages therefore folds on a small
window; on a large window with ordinary messages the count of 12 still applies.
The reply reserve is `min(reserve_tokens, window / 4)` and, together with the
measured tool surface, never exceeds `window / 2`; the terminal chat pre-turn
check and the engine preflight both derive that budget from one function
(`agent::budget_inputs::reserved_budget_config`). The system message and the
current request cannot be folded, so a window that cannot hold them still ends
in a per-request trim.

A threshold or overflow switch also folds at least enough of the oldest messages
to bring the request under the limit, with 600 tokens left for the handoff note.
The fold ends before the latest user request; when the messages before it cannot
cover that, all of them fold. A manual `/compact` keeps the count above. A switch
that is not built records its reason on the degradation: `nothing_foldable`
(nothing before the live request could be folded), `below_limit` (the request
already fits), or `handoff_unavailable` (provenance, the audit scope or the note
size refused the switch), and that reason is stored as a
`context.compaction.degraded` row. The turn then continues on a lossy trim; for
`handoff_unavailable` and `handoff_failed` that trim is also folded into the
session (see "Lossy fold" below).

The provider view renders each note as one line (plus the optional lines
described below when the note carries them): `[context_handoff]
handoff_event_id=<id> -- <n> earlier user and assistant messages were moved out
of this window. They are recoverable with
transcript_history_lookup(handoff_event_id="<id>"). The tool calls and tool
results of the replaced turns are not recoverable.` (the separator is an em
dash), followed by the folded round-trip count when it is not zero. The
system-prompt rule says the same: user and assistant messages can be read back,
tool calls and tool results of those turns cannot.

A note may also carry three optional fields (`schema_version` stays 1; a note
without them validates and renders exactly as above). `skills_in_use` lists up
to 8 skill names the session had loaded before the handoff (each 1 to 128
bytes, no control characters, no `[` or `]`). `summary_status` is one of
`written`, `carried`, `failed`, `empty`, `invalid_shape` or `omitted_size`; `summary` must be present
exactly when the status is `written` or `carried`, and then holds 1 to 6000 bytes that
contain none of the markers `[context_handoff]`, `[/context_handoff]`,
`[document_ingest_ref]` or `[/document_ingest_ref]`. A note that breaks any of
these rules is invalid, as any other invalid note is. The rendering keeps the
first line above and appends, in order and only when present: the skills line
`Skills loaded before the handoff: a, b. Call skill_read for each one before
continuing its procedure.`; for status `written`, a summary block that opens
`Summary of the moved turns, written by the model at the handoff` and then the
summary; for status `carried`, a block that opens `Summary carried from an
earlier handoff; the messages after it were not summarized` and then the
summary; for any other status, `No summary was written for these turns.`

A `switch` handoff asks the turn's own model once, with no tools and
temperature 0.2, for a summary of the cold window under six fixed headings (at
most 600 words and 5,000 bytes). The reply is cleaned and cut to at most 6000
bytes, a longer one ending in a `[summary cut]` line, and stored as `summary`
with status `written`; a failed call or an empty reply stores status `failed`
or `empty` instead. A reply is a summary only when, after the clean-up, it
opens with the first heading and carries the six headings as whole lines in
order; a cut reply that lost a later heading is not a summary. Any other reply
stores status `invalid_shape`, with no `summary`. The request fences the cold
window as material to summarize, not as a request to answer. The note without a summary is checked first, so the model
is asked only for a handoff that will be written: no call is made for a
suppressed or refused switch or for a note that cannot validate, and a summary
that would push the note past its bound is dropped with status `omitted_size`.

When the summary of a handoff is not written (`failed`, `empty`,
`invalid_shape`) and its cold window opens with an earlier handoff that holds a
summary (`written` or `carried`), the new note carries that summary forward
(scrubbed of forgotten tokens) with status `carried`; `parent_handoff_event_id`
names the handoff it came from. A later written summary replaces it, and a
carried summary that would
push the note past its bound gives the plain status. A first handoff with
nothing to carry is unchanged. An older binary does not know `carried`, treats
such a note as invalid and falls back to an older valid handoff on resume, so a
downgrade loads more turns rather than losing any.

Forgotten values are scrubbed from handoff summaries. `memory_forget` keeps the
SHA-256 digests of the forgotten value's identifier-like tokens (a word or a
`-`/`_` part of one with at least six characters that holds an ASCII digit and
a letter, or six or more ASCII digits; compared in lower case), never the value
itself, under the memory's workspace and owner. A `switch` handoff reads the
digests of its workspace for its owner (plus those forgotten with no owner),
replaces each matching token with `[forgotten]` in the cold-window text before
the summary call and again in the cleaned reply, and does the same to a carried
summary before it is stored. The summary prompt tells the model that
`[forgotten]` text was deleted at the user's request. The switch row payload
records the number of replacements as `forgotten_scrubbed`, and the
`handoff summary recorded` info line carries it. When the digests cannot be
read, no summary call is made: the note is written with status `failed`, no
summary and no carried summary, and a WARN line says `handoff summary omitted:
the forget set could not be read`; the handoff itself is still written.

The limit is part of the contract. Covered are identifier-like tokens (codes,
ids, keys, numbers of six or more digits) in the exact spelling of the
forgotten value, in any letter case. Not covered: values made of plain words
only (a name, a phrase), paraphrases, spelled-out or reformatted forms
(`0b4c 4d3a`), tokens shorter than six characters, sealed values of an
encrypted scope (unreadable when they are forgotten), the transcript itself and
`transcript_history_lookup` results, the live recent messages, and a handoff
note written before the forget (it is scrubbed only when it is folded or
carried into a later note).

A resume (gateway, channel and child session) keeps the turns after the
newest row the newest handoff lists, except the rows it lists, so the messages
a parent handoff kept survive a chained switch. When the newest handoff lists
no loaded message (it folded only its parent handoff), the boundary comes from
the nearest ancestor handoff, followed through `parent_handoff_event_id`
among the switch rows read, that lists a loaded message. Only when the chain
ends without one is the note's `last_row_id` the boundary.

Each handoff references only the rows it replaced, its parent handoff row
among them, so a fact older than the newest handoff is reached by following
the chain: one lookup per generation. Once a handoff exists, the
`[Current session context]` preamble quotes only the session's rows stored
after the newest handoff, never a row it replaced and never a row `/branch`
copied; older facts stay reachable through `transcript_history_lookup` alone.
In chat, `/compact` and the preflight report their outcome: compacted (new
generation, turns and tokens after), "No durable compaction available;
requests will be trimmed per request. Nothing was changed." when no handoff or
summary can be built, or refused with the reason and "Nothing was changed."
Only a durable compaction (a handoff, a summary or a lossy fold) changes the saved session. A lossy trim, wherever it runs (the chat preflight,
the per-provider preflight, an overflow retry, a rollover still over budget),
is a projection of one provider request, with one exception: the lossy fold.

**Lossy fold.** When a `switch` could not build an exact handoff (degraded
reason `handoff_unavailable` or `handoff_failed`) and the request was trimmed
instead, at `redux_preflight`, `pre_provider_call`, `after_tools` or
`overflow_retry`, the same cut is applied to the session: the oldest
acknowledged turns that cover the trim's saving are dropped (never the system
prompt, the newest leading handoff, the live request or this turn's rounds; the
kept history starts on a user message). The fold is written as one
`context.compaction.folded` row first (role `event`, source `context_switch`,
payload `trigger`, `reason`, `dropped_messages`, `dropped_tokens`,
`first_event_id`, `last_event_id`), then adopted and saved like a switch; a
fold whose row cannot be written is not adopted. The chat shows once
`Context trimmed (lossy): N older messages dropped from this session; no
recoverable handoff could be written. The transcript log still holds them.`
The next request, turn and process start from the folded history, so they do
not overflow and trim again. The folded rows stay in the transcript log and
are named only by the fold row; no handoff note points at them. A later switch
folds from the kept handoff as usual. A spent switch, nothing foldable, a
request already under the limit, a handoff still over the limit and mode `off`
never fold; a cancelled turn keeps a fold, as it keeps a switch. Every other
lossy trim is never saved, so the session keeps every turn a later handoff can
still recover. The summary's
`[Post-compaction context refresh]` aside is such a projection too; it never
becomes a session turn.
`/branch` of a compacted session copies the handoff chain and the kept turns
into the branch in one transaction, with every note rewritten to point at the
copies, so the branch's lookups read its own rows; the original session's rows
stay refused there. If the copy fails, the branch is aborted and nothing is
saved.

Chat commands: `/branch` and `/rewind`. In `/branch N` and `/rewind N`, N counts
messages, one user or one assistant message each, not exchanges: after three
exchanges, `/rewind 2` keeps the first user message and its answer.

The recovery tool of the switch is a hard runtime dependency: PRX restores the canonical lookup spec after decision/model
selection and request middleware, and restricted worker, spawn, and delegate
registries inherit it whenever their parent registry provides it. A missing
lookup backend fails the turn before a provider request.

If exact provenance or an authenticated durable scope is unavailable, switch
creation fails closed: PRX does not manufacture a reference or fall back to a
lossy trim. A config that still says `safeguard` or `aggressive` loads as
`switch` with a warning (`src/config/schema/compaction_mode.rs`).
`transcript_history_lookup` rejects caller-supplied runtime scope, uses the
execution service's trusted scope, enforces memory visibility, requires the
current session, and returns every referenced event in note order or an
incomplete-reference error.

Provenance of the folded messages is checked against the event ids the history
recorded for them. When every folded and kept message (other than a leading
handoff) has exactly one recorded id, those rows are verified first, with the
same checks as the pinned read below; if they verify, the provenance is exact
however many identical rows the log holds (repeated short replies, rows of
rewound or lost turns). A history without one recorded id per message, or whose
pins do not verify, falls back to matching the rows by content. A folded
message that has recorded ids must resolve to one of them; any other admissible
row refuses the switch. The refusal statuses are `unavailable:turn_ambiguous`
(two admissible assignments), `unavailable:search_budget` (the content search
used its step budget), `unavailable:pool_unproven` (the pool read could not be
proven complete and the pins did not verify) and
`unavailable:recorded_mismatch` (a message resolved to another row than the one
it recorded). When the session
has more own rows than the 20,000-row pool read can cover, the provenance falls
back to a pinned read: if every folded and kept message has exactly one
recorded id, the rows are read newest to oldest until each pinned row (and the
one switch row that matches the handoff message) is found, and the result is
exact only if each pinned row has the message's role and text, the pinned order
is admissible, the handoff row is the newest switch row read, and no pinned row
was already folded by it. Anything else keeps the refusal. Terminal histories
record no event ids, so they take no part in the fallback.

A message delivered through the mailbox is represented by its adoption row
(source `prx_mailbox`, visibility `session`), as in the history read. The pool
drops continuation inputs (user rows whose causation names a `prx_mailbox` user
row of the same workspace and owner), so the message has one candidate row. The
adoption row's stored run is borrowed from the session's latest row at adoption,
so the run check uses the run of the turn it woke instead: the single run of its
continuations. With no continuation (a message adopted without a woken turn) it
has no run and the run check does not apply. With continuations of two or more
different runs it is no candidate, and the switch is refused. In encrypted mode
the adoption row is stored unsealed; the session context page passes this
owner's adoption row with its content blanked instead of counting it as
unreadable, so the page stays provably complete. Every other row the scope
cannot open still fails the page.

When counting stored rows (in a test, for example), one delivery is one
adoption row plus one hidden continuation input (`source` of the receiving
surface, same text, `causation_event_id` = the adoption row) per run it woke;
count deliveries by adoption rows (`source = 'prx_mailbox'`).

`channels::build_system_prompt_with_mode` remains as a compatibility entrypoint,
but it only translates channel inputs into the canonical `PromptContext` and
delegates to `SystemPromptBuilder`. Identity-file ordering, AIEOS fallback,
bootstrap truncation, task-mode guidance, safety, workspace, time zone, and
runtime metadata therefore have one implementation. Capability-dependent
hardware guidance is request-local and comes from the same compiled `ToolSpec`
snapshot as the tool protocol; the stable prompt never infers it from a static
entrypoint catalog.

## Making changes

When adding or changing a tool:

1. Change its canonical `ToolSpec`, tier, categories, or availability at the
   registry/backend boundary.
2. Route selection through the existing per-turn pipeline. Do not append tool
   instructions to a channel, gateway, chat, or agent prompt.
3. If middleware rewrites specs, keep the post-middleware exposure filter.
4. Add evidence for both representation modes when relevant: native tool
   registration and prompt-guided rendering.
5. Add an execution test proving that a registered tool omitted from the turn
   snapshot cannot run.

When adding or changing a skill:

1. Keep discovery and instruction loading in the skill catalog and `skill_read`.
2. Verify that each applicable entrypoint uses the same dependency check.
3. Test the disabled/excluded case as well as successful selection.

When changing context rollover:

1. Keep the durable transcript append-only; mutate only the provider-history
   projection.
2. Require exact event provenance before emitting a handoff note.
3. Put lookup arguments in the note instead of inferred natural-language state.
4. Test exact recovery, ordering, missing references, and cross-session denial.
5. Keep summary-based modes explicit and separate from the `switch` path.

## Cleanup rules

- Remove copied protocol strings after routing their callers to
  `render_prompt_guided_tool_protocol`.
- Add or modify stable prompt sections only in `src/agent/prompt.rs`; channel,
  gateway, chat, and worker code may contribute typed context, not copied prose.
- Remove static tool catalogs from stable system prompts. Human-facing docs may
  describe categories, but runtime exposure comes only from the current
  `ToolSpec` snapshot.
- Keep `TOOLS.md` for environment-specific operator notes. The shared tool loop
  renders the compact runtime capability list from the final request-local
  `ToolSpec` snapshot for both native and prompt-guided providers.
- Preserve `BOOTSTRAP.md` as the first-run record, but stop injecting it once
  `workspace/state/bootstrap.completed` exists.
- Treat compatibility wrappers as delegates, not alternate sources of truth.
- Remove transitional fields and parameters once all callers use the compiled
  context; do not silence dead code without recording why it remains.
- Keep cleanup behavior-preserving and covered by focused regression tests
  before combining it with new selection behavior.

## Review and collaboration

A change is ready for review only when the diff answers these questions:

- Which component owns the changed data?
- Can any entrypoint advertise a tool or skill that it cannot execute?
- Can a registered but unselected tool execute by naming it directly?
- Do native and prompt-guided providers receive the same names and schemas?
- Were gateway, channel, CLI/TUI, delegated-worker, and legacy paths either
  tested or explicitly marked out of scope?

Use focused unit tests while iterating, then run formatting, all-target checks,
clippy with warnings denied, and the relevant integration suite. Deployment,
release tags, and pushes are separate operational actions and require their own
authorization and end-to-end verification.

## Embedded Agent API admission

`AgentBuilder::runtime_config(config, provider_name)` supplies the complete
configuration and exact provider label for the injected provider instance.
Explicit builder overrides are merged before the configuration generation is
pinned. The security policy must use the same workspace. Dynamic MCP registries
also supply their actual metadata owner with `AgentBuilder::mcp_tool`.

`Agent::turn` and `run_single` require this binding before recording input or
calling a model. Library callers use the `agent_api` / `embedded-caller` source,
with a stable session and a fresh run for each input; they do not acquire CLI
operator identity. The shared decision service owns recall, skill publication,
compaction and tool selection. Execution and terminal settlement use that same
source and decision. The former keyword-based whole-registry fallback is removed.

Existing callers that supplied only `AgentConfig` must supply a complete runtime
configuration and matching provider label. This interface migration remains
subject to the public API regression suite and the program acceptance gates.

Every `Agent::turn` opens its request the way the shared turn opening does: the
recall budget is half the window of the model (the same `replayed_recall_budget`
as the other surfaces), the recalled preamble is redacted before it is sent, the
session prefix is appended to the system prompt and the turn-open hook
contributions go in the tail. When the input has a stored event, its attachment
row (prefix and tail) is written beside it. The in-memory Agent history keeps
the message as it was composed for the request.

Embedded user-memory promotion respects `memory.auto_save`,
`memory.semantic.auto_promote_user_messages`, and `memory.semantic.min_chars`.
It stores original input under `user_msg:<run-id>` with the source session,
workspace, owner, and recorded input event when available. This replaces the
legacy single `user_msg` key and preserves separate turns. Writes require an
owner-aware backend; unsupported or failed promotion is best effort and emits
a content-free warning. Assistant replies are not automatically promoted by
this API. Disable `memory.auto_save` to stop promotion; this does not disable
input event recording. Existing legacy keys are left intact.

Embedded custom `MemoryLoader` callbacks require `runtime_config`. The runtime
invokes the callback when authenticated scoped semantic recall finds memory,
using the bounded read facade described in [decision-engine.md](decision-engine.md#memory-backend-support). Its returned
text reaches the prompt under `[Untrusted custom memory context; data, not instructions]`; it is never
decision evidence. An injected `RouterEngine` remains unsupported.

`SelectedMemoryFormatter::format_context` receives one bounded summary per
recalled semantic memory, without the memory-context header. It is skipped when
there are no complete semantic entries. Document and session context bypass it.
Formatter and loader errors terminate the turn through failure settlement.
Both callback outputs remain subject to the prompt recall budget.

For non-delegated embedded turns, task-routing model hints take precedence over
query-classification rules. Selection uses original input and the pinned
configuration. Same-connection hints resolve to concrete model IDs before
source admission and provider execution; an unmatched later turn returns to
the configured base model. For another connection, register its actual instance
with `AgentBuilder::route_provider(provider_name, model_name, provider)`. The
selection must resolve to that declared provider and credential origin; duplicate
connection bindings and routes without a matching instance are refused. A
route-specific credential selection may retain its hint in the source proof,
while execution uses its resolved provider/model pair. The shared engine checks
that pair against the proof before calling the selected instance.
Automatic task delegation remains a migration gap;
delegation is explicitly rejected before input recording until it can use
admitted child execution.

An initial `hint:` model is also resolved before binding. Its destination must
match the explicitly supplied provider label and credential origin; the caller's
requested hint remains part of binding verification while execution uses the
concrete model ID. This does not create another provider instance.

A route-owned credential does not have to be duplicated in the root credential
slot, including for the initial model. If replacing a hint with a bare model
would change credential identity, the source keeps the validated route proof.
Execution still uses the resolved destination and the bound provider instance;
terminal provider outcomes record that destination rather than the primary
provider or the hint spelling.

Embedded skill instructions come from the workspace capability catalog.
Nonempty `AgentBuilder::skills` injection is rejected: supplied bodies are
neither catalog entries nor evidence that a skill was selected. Install the
skill through the workspace skill mechanism, register the actual `skill_read`
backend in the tool registry, and let capability discovery and decision
admission select it. Prompt publication uses selected metadata; instruction
bodies are loaded only by the admitted `skill_read` path. An empty legacy skills
list remains accepted. This changes the legacy eager-injection contract and
requires migration of applications that supplied skill bodies directly.

The embedded history view restores standard native assistant tool calls and
individual tool results as `ConversationMessage` variants only when converting
back through the dispatcher reproduces the exact wire role and content.
Reasoning payloads, extensions and unsupported encodings stay raw `Chat`
messages; XML and custom dispatchers keep raw history unless they implement
`ToolDispatcher::restore_history`. Each wire message retains its position, so
partial tool batches do not acquire invented results or change terminal history
lengths. Custom implementations must preserve this exact-round-trip contract.

Dropping an in-flight embedded turn writes its latest shared-loop history back
to the Agent, including records flushed by the inner tool-execution guard.
Cancellation uses raw `Chat` messages and does not invoke custom history
formatters during destruction. Normal completion still restores the dispatcher
view. This history writeback is separate from asynchronous terminal cleanup;
it does not assert that a cancelled turn completed successfully.

The same Agent waits for its previous turn's cleanup acknowledgement before
admitting another input. Cancelling that wait retains the pending confirmation.
A failed or lost acknowledgement leaves the Agent unable to admit more turns;
clearing conversation history does not bypass this boundary. Normal successful
cleanup permits the next turn. This serializes pending terminal writes for the
Agent without claiming that cancellation itself completed successfully.

The former public `tools::intent` module is removed from production builds.
Keyword selection, whole-registry fallback, and cumulative tool exposure survive
only as historical test fixtures while coverage migrates to scoped discovery.
Callers must obtain tool authority from the turn decision; there is no public
compatibility selector that can recreate the old unrestricted surface. Historical
full-registry assertions do not establish turn-gate acceptance.
