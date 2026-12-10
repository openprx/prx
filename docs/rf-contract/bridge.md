# Ramflux bridge contract

The `ramflux` channel connects prx to a local `ramflux-agent-host` over one
Unix socket. ramflux is the transport and trust layer. prx is the execution
layer: model, tool loop, and memory. The socket is the only shared surface.
What goes over the bridge and what stays on the gateway HTTP API is in
[architecture.md](architecture.md); the hello capability tokens are in
[capability-tokens.md](capability-tokens.md#bridge-hello-capabilities).

## Trust boundary

prx does not hold ramflux account keys, does not sign, and does not know
nodes, gateways, or custody. The agent-host owns those. The socket file is
mode `0600`, owned by the same Unix user as prx. prx refuses to listen when
the path is a symlink, the owner uid differs, or the mode is not `0600`.

Bridge accounts come from the named agents (`/api/agents`). Every enabled
agent whose record carries an `rf_account_id` gets its own channel instance
and its own socket, `<workspace>/ramflux/run/<first 16 hex of
sha256(account)>.sock`: the first 16 lower-case hex characters of the SHA-256
of the account id's UTF-8 bytes (account `a1` gives
`f55ff16f66f43360.sock`). The file name is short because a Unix socket path
is limited (103 usable bytes on macOS, 107 on Linux); the instance name and
everything stored keep the full 64-hex hash `id_hash`. A path over the limit
(a deep workspace) is a configuration error: that agent's bridge is not
started and the log names the path length and the limit. Two accounts whose
16-hex prefixes collide get no shared socket: the second agent (by name) is
not started and the log names both agents. No
such agent: the daemon opens no socket. One account id belongs to one
configured agent (also a disabled or retired one, until its purge); a second
claim is refused as `field_invalid`. Every agent write (`PUT` or
`DELETE /api/agents/{name}`) makes the daemon start the channels component
again on the new configuration, and the bridge instances are reconciled with
it, so a socket appears or goes without a daemon restart. **Only the instances
whose own inputs changed are restarted**: the agent's account, name, prompt,
model and provider, whether its effective autonomy level is below `full`
(also through the main `autonomy.level` when the record sets none), the
`[channels_config.ramflux]` table (a change there restarts every instance),
the workspace and the secret-store directory. Any other write (another
agent, this agent's `tools`, a channel of another type) keeps the instance:
the same socket file, the same connection and its running turns, which
finish as they started; the next turn uses the new configuration. A
restarted instance (or one whose agent was disabled, retired or moved to
another account) first cancels its running turns and stores their terminal
`turn.status` `failed` with
`error: {code: "agent_updated", message: "the agent was updated; this turn was stopped"}`
(written live when the host is connected, replayed after the next hello
otherwise; prx does not wait for the host's answer). Then its connection
closes and its socket is unlinked before the new instance binds the same
path; the host connects and sends `bridge.hello` again, the stored frames
are replayed and the waiting input resumes. The message of a stopped turn is
not run again; input that was accepted but had not started is run after the
next hello. `turn.cancel` still ends a turn `cancelled`, and a prx exit is
reported `prx_restarted` (below), never `agent_updated`. When the last
bridge instance goes and no other channel is configured, the channels
component stays up idle. A disabled or retired agent has no socket; its data
stays until the agent is purged, and the purge erases the account's bridge
data (rows, outbox, waiting input, files and the data key), whether or not a
host is connected. Changing an agent's `rf_account_id` moves the agent to the
new account's socket; the old account's data stays and is erased only when
the agent is purged while it names that account (a later purge does not reach
an account the agent no longer names). The instance takes its persona
(prompt, provider and model) from the agent record.

### Agent runtime

A turn on an agent's bridge instance runs as that agent, read from the
configuration pinned when the turn was admitted (`bridge_agent_runtime_v1`):

- Provider, model and credential. Only when the record sets both a provider
  and a model does the turn use the agent's own route and credential: its
  `credential_ref`, else its inline `api_key`, else the main configuration's
  credential for that provider. When either is blank, the turn takes the main
  route and the main credential (the persona's non-blank override still
  applies), as before.
- Level and presets. The agent's own autonomy level (unset: the main agent's)
  and its `tool_approvals` preset in place of the main agent's (no merge).
- Tools. At Full every tool is offered and `allowed_tools` does not narrow
  the surface. Below Full, `allowed_tools` is the surface (empty or `["*"]`
  means every tool). When the agent has `agentic = false` the turn is
  answer-only at every level: no general tools, no `tool.event`.
- An instance without a bound enabled agent (the unbound `ramflux` instance,
  or an agent disabled or removed in the pinned generation) runs as the main
  agent, as before.

The channel's ingress checks, the account's memory scope, the bridge approval
gate, temperature, skills and the identity directory stay as before. At start prx removes this
user's own `0600` `*.sock` files in that directory that no agent's account
owns; it leaves anything else alone. The instance is registered as
`ramflux:<id_hash(account)>`: turns, queue, replay, waiting rows, erase and
health are per account, and a frame of one account is only ever written to
that account's socket. A host that is not connected only delays its own
account's frames. The channel creates `ramflux` and `run` at mode `0700` (set
by the mkdir itself, never widened in between) and leaves the workspace mode
alone; an existing directory keeps its mode. The socket's parent must be mode `0700` and
owned by this user. prx refuses an existing parent that is looser. Accept uses
`UnixStream::peer_cred` and refuses a different user. (`socket_path` names the
socket of an instance built without an account, for library and test use; the
daemon does not use it.)

The account data key is a 32-byte DEK wrapped by the prx secret store's file
key (`.secret_key`). It is not stored in the OS keychain or Secret Service.
That file key is the current custody boundary. Overwriting a file with zeros
cannot promise erasure on a copy-on-write filesystem such as APFS or btrfs;
destroying the DEK is what makes a leftover ciphertext unreadable.

An account instance accepts `bridge.hello` only for its own account; a hello
for any other account is refused with `-32003` (not authorized). When the
first hello of a connection is refused with `-32003` (another account, a
removed account, a protocol version mismatch), prx writes the error answer
and closes the connection, so the account's one connection is free and the
host's next connection can handshake. To clear a removal marker the host
sends `inbound.control` `agent_added` on that next connection before its
hello. A refused hello on a connection that already completed one closes
nothing; its session stays as it was.
One connection is active. A second connection is rejected. After a disconnect
the host handshakes again. A turn that had already handed its final
`reply.text` (or its terminal `turn.status`) to the bridge is not cancelled:
it finishes, and its frames, including its terminal `turn.status`, reach the
host by replay. Every other running turn is cancelled and reported once as
`failed` with code `bridge_lost`; its own terminal status is not sent, so no
turn gets two terminal statuses. After the hello prx first sends the replayed
frames in their original order, then the `bridge_lost` statuses. A replayed
turn carries no `started` frame: only `reply.*` frames (typing excepted) and a
terminal `turn.status` are replayed; other statuses and `tool.event` frames
describe a moment and are not sent again.

Replay survives a prx restart. Each replayable frame is sealed with the
account key and stored in the channel store before it is written to the
socket, indexed for erase under the source message of its turn (a frame
without a turn under its conversation). The row is deleted when the host
answers the frame, also when the answer comes after a restart. After the next
`bridge.hello` the stored frames are sent first, with their original JSON-RPC
id and `idempotency_key`, in their original order, then the frames produced
since, then the `bridge_lost` statuses. prx ids keep growing across restarts:
an id is never reused. A turn whose final `reply.text` is stored without a
terminal status (prx stopped between the two) gets `turn.status done` after
its replayed frames. A turn that was still running when prx stopped is not run
again; after the next `bridge.hello`, following the replayed frames, it gets
`turn.status` `failed` with
`error: {code: "prx_restarted", message: "PRX restarted before this turn finished"}`
(or `done`, when its final `reply.text` had been stored). For
this prx keeps one sealed open-turn row per turn from `started` until its
terminal status is stored, under the erase index of the turn's source message,
tagged with an id of the process that is held only in memory; only rows of an
earlier process are reported. That status is stored and replayed like any
terminal status, and each turn gets one terminal status. Nothing is reported
for a turn whose message, conversation or account was erased. A frame of an erased message, conversation or
account is deleted with it and never sent again. A frame produced while the
account key is locked (`agent_offline`) stays in memory and is stored when the
key is available again. If storing fails, the frame is still sent and kept in
memory only. There is no limit on the number, size or age of stored frames;
with `encrypt_at_rest = false` they are stored unsealed, like all other
channel data.

## Handshake and authorization

The host sends `bridge.hello`:

| Field | Meaning |
| --- | --- |
| `protocol_version` | Must be `"1"`. |
| `agent_account_id` | AI account this connection serves. |
| `capabilities` | Optional. Host capability names. prx reads three: `turn_status_provider_waiting_v1` (see [Provider waits](#provider-waits)), `bridge_attachment_refused_v1` (see [Refused attachments](#refused-attachments)) and `bridge_unsolicited_turn_v1` (see [Unsolicited turns](#unsolicited-turns)). |
| `authorization` | Optional and deprecated: the agent record's `autonomy` is the source. `full` or `supervised`; absent means `full`. Still accepted; it can only lower the mode. |
| `object_dir` | Optional. Absolute path of a directory the host created for this connection; attachments then travel as files in it (see [Attachments as files](#attachments-as-files)). |

prx replies `{ok, prx_version, effective_autonomy, capabilities}`.
`capabilities` is always present; this revision sends
`["bridge_v1", "bridge_multi_account_v1", "bridge_reply_attachment_v1",
"bridge_attachment_verify_v1", "bridge_named_agent_v1",
"bridge_object_ref_v1", "bridge_approval_outcome_v1",
"bridge_agent_runtime_v1", "turn_status_provider_waiting_v1",
"bridge_terminal_replay_v1", "bridge_admission_dedupe_v1",
"bridge_client_ai_marker_v1", "bridge_durable_approvals_v1",
"bridge_reply_replay_durable_v1", "bridge_attachment_refused_v1",
"bridge_unsolicited_turn_v1"]`. Every token is explained in
[capability-tokens.md](capability-tokens.md#bridge-hello-capabilities);
prx sends all of them on every connection, with no negotiation.
`bridge_named_agent_v1` means every socket belongs to a named agent whose
record (`rf_account_id`) defines the account, persona and autonomy. `bridge_multi_account_v1` means one socket
and one instance per configured account (see Trust boundary).
`bridge_reply_attachment_v1` means prx sends files the agent attaches as
`reply.attachment` frames before the turn's `done` (see Sending files).
`bridge_attachment_verify_v1` means prx uses fetched attachment bytes only when
they match the declared `size` and `sha256`, and stores nothing that does not.
`bridge_object_ref_v1` means prx takes the hello's `object_dir` and moves
attachment bytes through files in it, in both directions.

The effective mode is the lowest of the configured `authorization_mode`, the
bound agent record's `autonomy` (unset: the main agent's level; `readonly`
counts as `supervised` on the bridge) and the hello's `authorization`:

| Config `authorization_mode` | Agent `autonomy` | Host says | Effective |
| --- | --- | --- | --- |
| `full` (default) | `full` | `full` or field absent | `full` |
| `full` | `full` | `supervised` | `supervised` |
| `full` | `supervised` or `readonly` | either | `supervised` |
| `supervised` | any | either | `supervised` |

`prx channel doctor` names the side that lowered it: `supervised (config)`,
`supervised (agent)` or `supervised (host)`.

Before the first hello, and after a disconnect until the next one, only the
configured mode applies. `follow_rf` is not a value: a config that sets it
fails to load. Chat text is never an approval. Every approval ask of a
bridge turn goes to the bridge, whether the host's `supervised` hello or prx's
own supervised autonomy raised it: prx sends `turn.status` `awaiting_approval`
and `approval.request` with the same `approval_id`, and the turn waits in
place for `approval.decision`. A decision waits without expiry unless the
operator sets `approval_wait_secs`; then `approval.request` carries that
`expires_at_ms` and a decision that does not arrive by then is refused.
Without it `expires_at_ms` is `null`. A pending decision also ends when its
turn is cancelled or the bridge disconnects (the turn is reported
`bridge_lost`). The ask lives only as long as its turn: it is not stored, is
not offered again after a reconnect or a restart, and the gateway's HTTP
approval route does not decide it.

At level `full` (the effective default) nothing is asked, so no
`awaiting_approval`, `approval.request` or `approval.resolved` frame is sent.

When the ask ends while its turn goes on, prx sends `approval.resolved`
(`bridge_approval_outcome_v1`) with `conversation_id`, `turn_id`,
`approval_id`, `outcome` and `reason`; all five are always present and the
frame carries no arguments, hash, sender data or free text. `outcome` and
`reason` are closed sets:

| `outcome` | `reason` | When | Tool |
| --- | --- | --- | --- |
| `approved` | `host_decision` | an accepted `approval.decision` `approved` | runs |
| `denied` | `host_decision` | an accepted `approval.decision` `denied` | does not run |
| `expired` | `host_decision` | an accepted `approval.decision` `expired` (the host's own expiry) | does not run |
| `expired` | `deadline` | prx reached `expires_at_ms` (only when `approval_wait_secs` is set) | does not run |
| `cancelled` | `request_refused` | the host answered `approval.request` with a JSON-RPC error | does not run |

A call that does not run is a tool result the model reads, and the turn goes
on and ends with the model's reply (`done`), however many calls are denied.
The model reads one short text per outcome, so it can tell the user which one
happened: `denied` "the user declined this call when asked to approve it",
`expired` "the approval request expired before the user answered", and
`cancelled` (`request_refused`) "the host refused the approval request, so the
user was not asked", each as `Denied: <text>. The <tool> call did not run and
produced no output.`
The frame is written in order after `approval.request` and before the tool
runs or is refused, so it precedes that call's final `tool.event` (`finished`
or `failed`; the `started` event can come earlier) and the turn's terminal
`turn.status`. prx does not wait for its answer (an error answer is
logged at debug level and ignored), and it is not stored or replayed. A host
`expired` decision is reported as `expired`, not `cancelled`.

When the turn ends while the ask is pending (`turn.cancel`,
`inbound.control`, a newer interrupting message, the wall clock, an agent
update, a lost bridge, a prx restart), no `approval.resolved` is sent: the
terminal `turn.status` `failed` closes the ask as cancelled, and its
`error.code` (`cancelled`, `turn_timeout`, `agent_updated`, `bridge_lost`,
`prx_restarted`, `turn_aborted`) is the cause. An `approval_id` is therefore
closed by exactly one frame: its `approval.resolved`, or failing that the
terminal `turn.status` of its turn. A decision for an ask that is already
closed (or unknown) is answered `{ok:false}` and produces no frame.

Approval matrix:

| prx-local decision | ramflux effective | What happens |
| --- | --- | --- |
| Allow | full | The tool runs. Nothing is put on the wire. |
| Allow | supervised | The channel asks. prx sends `approval.request` and waits. |
| Ask from prx autonomy, `requires_explicit_grant`, or a decision binding | full or supervised | The channel asks. prx sends `approval.request` and waits; nothing is stored. |
| Deny | either | The tool does not run. |

A delegated tool uses the same gate as its parent run. In supervised mode it
sends `approval.request` and blocks until the host answers.

`idempotency_key` on `reply.*` is `{internal_run_id}:{seq}`. Replay sends the same
body, so the key survives a reconnect. A new turn after restart uses a fresh
internal run UUID, even if the host reuses its correlation ID.

Bridge errors:

| Code | Meaning |
| --- | --- |
| -32001 | The account is paused by `agent_offline`, or the frame's conversation is being erased by `agent_revoked` (every conversation during an account-wide erase: `agent_removed`, or a persona with `cross_conversation_retrieval = true`). Other conversations keep running. |
| -32002 | `bridge.hello` is required. |
| -32003 | Protocol version mismatch, or the account is not authorized after removal. |
| -32004 | A second bridge connection was rejected. |
| -32006 | The peer uid was refused. |
| -32601 | Unknown method or a backend capability that cannot enforce transactional erasure. |
| -32602 | Missing or invalid method parameters. |
| -32603 | Internal storage, eraser, or transport failure; no successful erase is acknowledged. |

`prx channel doctor` prints one line per configured account: the hashed
account id, its socket path, the permission check, and the
effective mode: `full`, or `supervised` with what lowered it,
`supervised (config)` or `supervised (host)`.

Liveness: `health_check` is true when the socket writer is up and `bridge.ping`
was seen in the last 30 seconds.

## Bridge protocol v1

Newline-delimited JSON-RPC 2.0. prx reads frames of any size; a frame cut off
before its newline is still refused as truncated.
Requests should carry `idempotency_key` inside `params`. prx deduplicates
inbound request keys for ten minutes. Durable input receipts use
`channel:ramflux:{hash(account)}:{hash(conversation)}:{message_id}`, so a
message id reused by another account or conversation cannot collide. Every outbound frame carries `turn_id`.

An optional host `turn_id` on `inbound.message` or `inbound.surface_action`
is a correlation ID: 1–128 ASCII bytes from `[A-Za-z0-9._:-]`. Invalid IDs
return JSON-RPC error `-32602` before admission or acknowledgment. PRX still
mints a fresh internal UUID for each run, used by approval, registry, terminal,
history, usage, and deletion. Without a host ID, the wire carries that UUID.
Every outbound turn frame carries the host ID when supplied, including
approval, attachment fetch, streaming text/surfaces, tool/task frames and the
final surface's `final-<turn_id>` ID.

Host turn IDs should be unique. A duplicate in the same conversation is
rejected while reserved, queued, running, or retained by unacknowledged
outbound frames. Reuse is accepted only after the previous turn and its replay
are retired; it creates a new internal run. Another conversation can use the
same host ID independently. Replaying a message with the same message ID and
turn ID remains a no-op; changing its turn ID is rejected within the in-memory
message replay window (ten minutes, at most 256 messages). Revocation clears
that conversation's replay checks. Reconnect replay
keeps the original host ID. Replay and reservations are volatile and empty
after a process restart; durable UUID records remain readable. Every message
that received `ok:true` is stored sealed with the account key until its turn
binds, so a message that waits, or was accepted but not yet started, survives
a reconnect and a process restart: they start after the next `bridge.hello`
(or `agent_online`), oldest first, and a turn that had already started is not
run again. Do not resend messages that received `ok:true`.

A resent `inbound.message` (same account, conversation and `message_id`) is
recognised at admission, under any `idempotency_key` and also after a process
restart. A resend with the original key within ten minutes gets the cached
answer. Otherwise, when the message is still waiting (its sealed row exists),
is held by this process, or has a durable input receipt (its turn started),
prx answers `{"ok": true, "duplicate": true}` and reserves, stores and starts
nothing; no frame follows. A deleted message keeps the answer
`{"ok": true, "deleted": true}` and never runs again. A different `message_id`
is a new message even with the same text. A failed receipt or row lookup is
not taken as a duplicate: the message is admitted and the turn's own receipt
check stops a second run without sending the user any text; that turn ends
with `turn.status done` and no other terminal status.

`turn.cancel` takes `conversation_id` and optional `turn_id` and `reason`.
With `turn_id` it always targets the current live, bound holder of the host ID
in that conversation. A delayed cancel after accepted reuse cancels the new
holder. Unknown, retired, and queued but unbound IDs return `ok:false`.
Without `turn_id` it cancels every running (bound) turn of the conversation and
returns `ok:true`, or `ok:false` when none is running. Waiting messages are not
cancelled and start afterwards. A cancelled turn ends with `turn.status failed`
code `cancelled`.
Surface actions reserve their host ID before `ok:true`, then pass it to the
derived turn; asynchronous admission failure releases it. Task events do not
start a turn and ignore their optional `turn_id`: they target the latest bound
turn in the conversation, as before.

### Host to prx

| Method | Role |
| --- | --- |
| `bridge.hello` | Handshake. |
| `bridge.ping` | Liveness. |
| `inbound.message` | User message. `sender` is a principal; replies go to the top-level `conversation_id` (`chat.conversation_id` must equal it; prx reads the top-level one). |
| `inbound.surface_action` | A person activated a card. Not a tool approval. |
| `inbound.task_event` | Host task intent: `start`, `accept`, `decline`, `cancel`, or `resolve`; see lifecycle mapping below. |
| `inbound.control` | Membership and presence. `agent_revoked` erases that conversation and keeps the account key. `agent_removed` erases the account, destroys the data key, and leaves a removal marker until `agent_added`. `agent_offline` pauses the account. `agent_online` resumes it. |
| `inbound.message_deleted` | Hard-delete that message's stored bytes. Reply `{erased: true}`. |
| `approval.decision` | `approved`, `denied`, or `expired`. A decision for a closed ask is answered `ok:false`. |
| `turn.cancel` | Cancel one turn by `turn_id`, or the running turns of the conversation when `turn_id` is absent. |

### Payload fields and unknown-field refusal

Every host-to-prx payload struct (and nested `sender`, `chat`, `attachments`,
surface blocks and actions) is parsed with `deny_unknown_fields`: a request
with an unknown field inside `params` is refused with JSON-RPC error `-32602`
(`"invalid bridge params"`) before admission. An unknown top-level JSON-RPC
envelope key (outside `jsonrpc`, `id`, `method`, `params`, `result`, `error`)
is refused with `-32600`.

`inbound.message` `sender` fields:

| Field | Meaning |
| --- | --- |
| `principal_id` | Stable principal identifier. Must not be empty or contain `:`, `#`, or ASCII control characters (prx reserves `:` as the session-key delimiter and `#group` as the group history component; invalid ids are refused with `-32602`). |
| `device_id` | Sending device identifier. |
| `kind` | `human` or `headless_ai`. |
| `display_name` | Optional display name. Media markers are made inert at admission. |
| `trust` | `verified`, `unverified`, or `stale`. Shown in every group post header; does not gate recording or turns. Approval decisions still require `verified` from a `human` initiating principal. |
| `is_self` | Informational boolean. prx does not filter on it; the host does not deliver the agent account's own posts as `inbound.message`. |

`inbound.message` `chat` fields:

| Field | Meaning |
| --- | --- |
| `conversation_id` | Must equal the top-level `conversation_id`; replies always target the top-level `conversation_id`. Must not be empty or contain `:`, `#`, or ASCII control characters (refused with `-32602`). |
| `kind` | `dm` or `group`. |
| `title` | Optional conversation title. Media markers are made inert at admission. |
| `member_count` | Member count integer. Used in the group system prompt addendum only. |
| `mentioned` | Boolean. Ignored in DMs; in groups, governs whether the post starts a turn (`true`) or is recorded as context only (`false`). |

### Groups

Direct chats (`chat.kind = "dm"`) are unchanged: `chat.mentioned` is ignored
and each DM keeps its per-sender history session.

For group conversations (`chat.kind = "group"`):

- **Addressed posts (`chat.mentioned = true`)**: admitted as a normal turn
  (queue, interrupt policy, approvals, attachments), answered `{"ok": true}`
  (never `context: true`), and run on the group's shared session.
- **Unaddressed posts (`chat.mentioned = false`)**: recorded into the group's
  shared history/context only. They take no turn-id reservation, take no queue
  slot, never interrupt a running turn (including under
  `on_new_message = "interrupt"`), and emit no `turn.status` or other bridge
  frame. Admission answers `{"ok": true, "context": true}`. A resend (outside
  the 10-minute idempotency cache) answers `{"ok": true, "duplicate": true}`; a
  deleted message answers `{"ok": true, "deleted": true}`. Waiting rows of
  context-only posts are stored sealed until recorded so a crash before commit
  replays after the next `bridge.hello`.
- **One shared history per group**: all group posts (context-only and
  mentioned) and agent replies share one session key:
  `channel:ramflux:#group:<conversation_id>` (or
  `channel:ramflux:<id_hash(account)>:#group:<conversation_id>` on a bound
  named-agent instance) and owner
  `owner:<workspace_id>:<channel>:#group:<conversation_id>`. Each user row
  retains the real sending `principal_id` in `message_events.sender`. prx
  rejects `:`, `#`, and ASCII control characters in `conversation_id` and
  `sender.principal_id` with `-32602`, and percent-encodes `%`, `:`, and `#` in
  group keys so group and DM scopes cannot collide.
- **Prompt representation**: every group post is stored and sent to the model
  as a user message whose first line is a PRX-authored header, followed by a
  newline and the sender's text:

  ```text
  [group post | from "<display_name>" | principal <principal_id> | trust <verified|unverified|stale> | <addressed to you|context only>]
  <sender text>
  ```

  `display_name` is JSON-escaped and truncated to at most 64 characters (`…`
  when cut), or `"(no name)"` when absent. `principal_id` is truncated to at
  most 128 characters. Any line of untrusted sender text starting with
  `[group post` gets a zero-width space after its `[` so a member cannot forge
  a PRX header. Group turns append a system prompt addendum naming the group
  title and `member_count` and explaining the header format.
- **Attachments in groups**:
  - Mentioned group posts fetch attachments eagerly with `attachment.fetch` in
    their turn, identical to direct chats.
  - Unmentioned (`chat.mentioned = false`) posts never call `attachment.fetch`;
    each attachment is appended after the sender text as one reference line:
    `[attachment "<name or object id>" <mime> <size> bytes | not fetched: posted without addressing you]`.
  - Agent replies with files (`reply_attach`) emit `reply.attachment` to the
    group's top-level `conversation_id`, visible to all group members.
  - Lazy fetch of an earlier context post's attachment from a later reply is
    not in 0.9.
- **Group `/new` command**:
  - Triggered only when `chat.mentioned = true` in a group (edited posts are
    delivered with `mentioned = false` and never trigger `/new`).
  - Recognition rule: split `text` on Unicode/ASCII whitespace
    (`split_whitespace()`), drop any token starting with `'@'`, and match if
    and only if **exactly one token remains** and it equals `"/new"` ASCII
    case-insensitively (`eq_ignore_ascii_case("/new")`). For example, `"/new"`
    (with `mentioned = true`) and `"@prx /new"` match, whereas
    `"@OpenPRX Assistant /new"` has two remaining tokens (`Assistant`, `/new`)
    and is handled as a normal message.
  - prx performs zero role, admin, or permission checks on `/new` (prx is
    unrestricted by default; `ramflux-agent-host` enforces admin/owner policy
    before forwarding).
  - Executing `/new` clears the group's shared in-memory history cache and
    advances the group's durable history epoch (persisted under the
    conversation owner in SQLite), starting a fresh shared session
    (`:e<epoch>`) for all members so cleared messages are not re-hydrated on
    the next turn or after a prx restart. The turn completes cleanly with a
    confirmation `reply.text` and `turn.status` `done`.
- **Erasure and revocation**: `inbound.message_deleted` erases a context-only
  post's stored row via the same per-message erase index so later turns do not
  see it. `inbound.control` `agent_revoked` clears the group's context, shared
  history, conversation metadata, and durable `/new` epoch cursor.
- **Host (`rf-core`) caveats**:
  - Reply-target lookup on `rf-core` is paginated up to 10 × 200 messages.
  - Single-post deletion in groups may not be notified to prx by `rf-core`;
    when `inbound.message_deleted` is delivered, prx erases the row.
  - Edited posts arrive from `rf-core` with new edit revision message ids and
    `chat.mentioned = false`, so they record context only and never start a
    turn or trigger `/new`.

### prx to host

| Method | Role |
| --- | --- |
| `reply.text` | Text. `final` marks the last segment. |
| `reply.surface` | `create`, `patch`, `stream_append`, or `close`. Blocks are declarative. `fallback_text` is required when blocks are present. |
| `reply.task_update` | Runtime task and tool state. Each tool call is a task (`task_id` = the `tool_call_id` of its `tool.event` frames; see [Task ids](#task-ids)): `running`, then `done`, `failed` or `cancelled`. The tool loop's rounds are one task per turn, `<turn_id>.progress-<uuid>`, never reused by another turn: `running` at each new round (`tool.event` `progress` with the same id, `tool_name` `tool_loop` and the round in `iteration`), and `done`, `cancelled` (a cancel, the wall clock, an agent update, an abort) or `failed` right before the turn's terminal `turn.status`. |
| `reply.task_propose` | Deferred runtime producer; see FOLLOWUPS. |
| `reply.attachment` | One file the agent attached with `reply_attach`: `{conversation_id, turn_id, attachment_id, name, mime, size, sha256, idempotency_key}` plus either `object_name` (the connection has an `object_dir`) or `bytes_b64` (inline). `size` and `sha256` (lowercase hex) describe the plain bytes. `stream_id` is reserved and never sent. See [Sending files](#sending-files). |
| `reply.typing` | Typing indicator. |
| `tool.event` | `started`, `progress`, `finished`, or `failed`. `tool_call_id` is the task id of the call ([Task ids](#task-ids)), the same in every frame of the call. Every `started` is closed by exactly one final event of the same `tool_call_id`: `finished` or `failed` when the call returns (a denied call is `failed`), or, when the turn ends while the call is open (a cancel, also one while its approval is pending), `failed` with `summary` `cancelled` (its `reply.task_update` is `cancelled`), written before the terminal `turn.status`. |
| `approval.request` | Redacted arguments plus `args_hash` (SHA-256 of canonical JSON of the full arguments), `risk`, and `expires_at_ms` (`null` unless `approval_wait_secs` is set). |
| `approval.resolved` | The end of one ask while its turn goes on: `outcome` `approved`, `denied`, `expired` or `cancelled`, and `reason` `host_decision`, `deadline` or `request_refused`. Not awaited, not replayed. |
| `attachment.fetch` | Host returns `{bytes_b64, mime}` or, on a connection with an `object_dir`, `{object_name, mime}` (see [Attachments as files](#attachments-as-files)) for one object referenced by the current turn. `max_bytes` is the attachment's declared `size`, unless the operator set `attachment_fetch.max_bytes`. Every attachment of a message is fetched, one at a time, in list order. prx waits for the answer without a deadline; the wait ends on the answer, on disconnect, when the message is deleted, or when the turn is cancelled (`turn.cancel` or its budget), and a fetch that did not finish yields `[attachment <id> was not fetched]`. The bytes must have the declared `size` and, when the message declares a non-empty `sha256`, that digest; otherwise they are neither cached nor used and the model sees `[attachment <name> was not used: attachment_size_mismatch]` or `…: attachment_digest_mismatch]`. |
| `attachment.refused` | One inbound attachment was not used because it failed verification: `{conversation_id, turn_id, object_id, code}`, `code` one of `attachment_size_mismatch`, `attachment_digest_mismatch`, `attachment_name_invalid`, `attachment_file_refused`. Only to a host that listed `bridge_attachment_refused_v1` (see [Refused attachments](#refused-attachments)). Not awaited, not replayed. |
| `turn.status` | `started`, `thinking`, `tool_running`, `awaiting_approval`, `done`, or `failed`; `provider_waiting` (with `wait_ms` and `retry_at`) only to a host that listed `turn_status_provider_waiting_v1` (see [Provider waits](#provider-waits)). |

Surface blocks must use an allow-listed kind, must not contain script or HTML,
and may only use `http` and `https` URLs. When the operator sets
`surface_limits`, a surface over a limit is not sent either. A rejected
surface is not sent; prx emits `turn.status` `failed` with code
`surface_rejected`. That is the turn's one terminal status: the turn's own
later `done` or `failed`, and every other frame of it, is not sent.

prx writes progress frames (`reply.typing`, a non-terminal `turn.status` such
as `started`, `thinking`, `tool_running`, `awaiting_approval` or
`provider_waiting`, and
`tool.event`) in order and does not wait for their answers: the turn goes on at
once, an answer is consumed when it comes (an error answer is logged at debug
level, without content), and an answer to an id prx no longer waits for is
ignored. Without a connection they are dropped. prx waits for the host's answer
to every other request it sends (`reply.*` other than `reply.typing`, a
terminal `turn.status`, `approval.request`, `attachment.fetch`) without a
deadline. The wait ends on the answer, on a disconnect, or when the frame's
turn is cancelled (`turn.cancel`, `inbound.control`, a newer interrupting
message, or the operator's wall clock): a cancelled turn's frames are still
written, and it does not wait for their answers. Every unacknowledged
replayable frame, with no count limit, is sent again in order after the next
`bridge.hello`: every `reply.*` except `reply.typing`, and a terminal
`turn.status` (`done` or `failed`). A replayable frame produced while no host
is connected is queued for that replay. `reply.typing`, other `turn.status`
states and `tool.event` are not replayed. Any answer acknowledges a frame. A
`reply.task_update` that projects a host `inbound.task_event` is sent from its
own task, so a host that does not answer it does not hold up later inbound
frames.

Text the host sends is data. Media markers such as `[IMAGE:/path]` or
`[IMAGE:https://...]` in the `text`, `sender.display_name` or `chat.title` of
an `inbound.message` (and in the values of a surface action) are made inert
when the message is admitted, before it is stored: a zero-width space follows
their `[`, so prx never reads a file or fetches a URL for them, and the model
sees the text as written. Images the host delivers as attachments reach the
model as before. The same applies to fetched attachments: the text of a text
attachment, the attachment name, its media type in a stub, and the object id
of a `[attachment <id> was not fetched]` line are made inert; an image
attachment becomes a live `[IMAGE:data:…]` part only when its media type is a
plain type (letters, digits, `/`, `.`, `+`, `-`), otherwise it is described as
a stub.

### Task ids

The task id of a tool call or of a turn's progress task (`tool.event`
`tool_call_id`, `reply.task_update` `task_id`) is unique per turn. It is the
frame's `turn_id`, a `.`, and the runtime id of the task:
`<turn_id>.<runtime id>`. A provider numbers its tool calls per response, so
the runtime id alone (`shell#0`) repeats across turns; a call without a
provider id has the runtime id `<tool>#<n>`, and the progress task
`progress:<uuid>`.

- Alphabet: every byte outside `[A-Za-z0-9_.-]`, in the turn id and in the
  runtime id, is sent as `-`. `shell#0` of turn `t-1` is `t-1.shell-0`; the
  progress task is `t-1.progress-<uuid>`; a provider id such as
  `call_abc123` is kept: `t-1.call_abc123`.
- Length: never empty, at most 512 bytes. A longer id keeps its
  `.<runtime id>` tail whole and shortens the turn id part; a runtime id of
  512 bytes or more is sent alone, as its last 512 bytes.
- Stability: every frame of one task (`started`, `progress`, `finished` or
  `failed`, a closing `failed` with summary `cancelled`, and every
  `reply.task_update` of it) carries the identical id. Versions count per id,
  from 1.
- `turn_id`: the id the frame carries, the host's `turn_id` when the host
  supplied one, else PRX's turn UUID.
- `tool_name` is the tool's own name as PRX registers it (`shell`,
  `file_read`, an MCP tool's name, `tool_loop` for progress); it is not
  rewritten to this alphabet.

The host's dedupe key is (`conversation_id`, `turn_id`, `task_id`) plus
`version`. PRX's own store keeps the runtime id.

## Sending files

The `reply_attach` tool hands a workspace file to the reply of the turn it
runs in (see [Tools](../tools.md)). The turn comes from the runtime's turn scope,
never from the model's arguments, so a call can attach only to its own turn
in its own conversation and account. The file is copied when the tool is
called, streamed into a sealed chunked file (see [At rest](#at-rest)) indexed
for erase under the turn's source message; the tool answers with its
`attachment_id`, `name`, `mime`, `size` and `sha256`. prx sets no size, count
or type limit. On a connection without `object_dir` a file goes inline, and
the host's frames carry at most 72 MiB per line, so an inline file is at most
52,428,800 bytes (50 MiB): a larger file is refused when the tool is called,
with the tool error `attachment_too_large: <size> bytes; this connection
carries at most 52428800 bytes inline`, and the turn goes on. That is the
host's wire limit, not a prx policy. The tool decides from the connection as
it is when it is called; if the connection has lost its `object_dir` by the
time the turn ends, an oversized file is skipped with a warning and the turn
still ends `done`.

When the turn ends with `done`, prx sends one
`reply.attachment` per file, in the order the tool registered them, after the
final reply (`reply.text`, the final surface) and before the terminal
`turn.status`. Each frame waits for its answer and is in the replay set: it
is sealed to the outbox before it is written and replayed after a reconnect or
a prx restart with the same `idempotency_key`. An inline file's stored copy is
removed once its frame is answered or queued for replay. A file sent by
`object_name` keeps its stored copy until the host answers ok, so replay can
write the file again (see [Attachments as files](#attachments-as-files)). A
host error for one frame is logged and the next file is sent.

`awaiting_approval` and the other mid-turn states neither send nor erase: a
turn that waits at the approval gate keeps its files for as long as it waits
and sends them at its `done`. A turn that fails (any code) or is cancelled
sends no `reply.attachment`, and its stored files are erased; so are the files of a turn reported `bridge_lost`. A turn
cancelled while its files are being sent keeps the frames already written
(they belong to the host now) and erases the rest. Deleting the source
message, the conversation or the account erases stored files and the outbox
rows of their frames; a file of a deleted message is never sent. Files left
by a prx process that stopped mid-turn are removed when the next process
starts its first turn for the account.

`name` defaults to the file's base name. Path separators and control
characters in it become `_`, and it is cut to 255 bytes with its extension
kept. `mime` defaults to the type detected from the content and the name, else
`application/octet-stream`.

An inline frame carries the whole file as one JSON line: the base64 text is
4/3 of the file, and the sealed outbox row is about the same size. Until the
host answers, two copies of the base64 text stay in memory (the request and
the replay body), and while the frame is encoded and sealed a few more copies
exist briefly. Files are sent one at a time, so this is per file, not per
turn. A frame by `object_name` carries no bytes, and the file is streamed
from the tool's copy to the object file without being held in memory.

### Attachments as files

When the hello names an `object_dir`, attachments move through files in it
instead of base64 inside frames, in both directions, with no size limit and
no deadline. prx accepts the directory only when it is an absolute path, a
directory and not a symlink, owned by prx's own user, and closed to group and
others (mode `0700`); otherwise the hello is refused with `-32602` and a
message naming the reason (`object_dir is not an absolute path`, `object_dir
is a symlink`, `object_dir is not a directory`, `object_dir is not owned by
the prx user`, `object_dir is open to group or others (mode must be 0700)`,
`object_dir cannot be read: …`). These are integrity checks. The directory
belongs to the connection; a later hello replaces it, and a hello without
`object_dir` turns files off.

Outbound, every `reply.attachment` on such a connection names its file:
`object_name` is exactly the `attachment_id` (a UUID minted by prx, nothing
from the model), and the host joins it to its current `object_dir`. prx
creates the file new, owner-only (`0600`), never through a symlink, streams
it from the stored copy, and flushes and syncs it before the frame is
written. Once the host answers ok, the file is the host's and prx never
touches it again. On a host error answer prx unlinks the file, logs, and goes
on with the next file. On every hello, before anything is replayed, prx
writes each file whose frame has not been answered into the new connection's
`object_dir` from its stored copy (a file already there with the right size
is kept), so the replayed frame, unchanged, names a file that exists. A file
written into an earlier connection's directory stays there.

Inbound, the host may answer `attachment.fetch` with `{object_name, mime}`.
The name must be one plain file name (no separator, not `.` or `..`). prx
opens `<object_dir>/<object_name>` without following a symlink; the opened
file must be a regular file owned by prx's user. prx streams it through
SHA-256 and a byte count into the media cache (sealed, chunked), checks it
against the declared `size` and `sha256` as for inline bytes, and unlinks the
object file after reading it, matched or not. A refused file, or a file
answer on a connection without `object_dir`, is a failed fetch
(`[attachment <id> was not fetched]`). A file within 50 MiB is rendered for
the model as an inline one is; a larger one is stored and verified, and the
model sees only `[attachment <name> type=<mime> size=<size> sha256=<digest>]`.

### Attachments in the workspace

Every inbound attachment that was fetched and verified, inline or by
`object_name`, of any size, is also written as a plain file in the agent's
workspace, so the file tools can read it:

```text
<workspace>/ramflux-inbox/<account>/<conversation>/<message>/<name>
```

`<account>`, `<conversation>` and `<message>` are the first 16 hex characters
of the SHA-256 of the account id, the conversation id and the turn's source
message id; no id is written as given. `<name>` is the attachment name (else
its object id) through the same function as an outbound name (path
separators and control characters become `_`, at most 255 bytes, extension
kept), with any media marker in it made inert, and `attachment` for a name
that is still not one plain file name (`.`, `..`). When an earlier attachment
of the same message already has that name, compared ignoring case, the file
gets ` (2)`, ` (3)`, … before its extension, the lowest number not taken.

Directories are created `0700` and never through a symlink; the file is
created new, `0600`, without following a symlink, and synced. An inline
attachment is written from the bytes already in memory; a file by
`object_name` is copied in the same pass that hashes and seals it, so it is
read once and never held in memory. The copy is kept only when size and
digest match: a mismatch, a failed fetch or a cancelled turn leaves no file
(a copy left by an earlier run of the same message is removed then, and a
later run replaces it). A message whose erase has begun gets no file. prx
sets no size, count or type limit; `attachment_fetch.max_bytes` keeps its
meaning.

The model sees one more line directly after the attachment's usual rendering
(the image part, the text, or the stub of a file over 50 MiB):

```text
[attachment <name> saved at ramflux-inbox/<account>/<conversation>/<message>/<name>]
```

The path is relative to the workspace and is the path the file tools take as
given; it is made inert like the name.

The copy is NOT sealed: it is plaintext at rest by design, because the
agent's tools must read it. It is recorded in the erase index of its message
before it exists. Deleting the message, erasing the conversation
(`agent_revoked`), erasing the account (`agent_removed`) and purging the
agent's account data remove it, overwritten with zeros and unlinked, as other
files; the walk never follows a symlink. The sealed media-cache copy is kept
as well (rendering and replays read it).

### Refused attachments

A host that listed `bridge_attachment_refused_v1` in the `capabilities` of
its `bridge.hello` is told about every inbound attachment prx did not use
because it failed verification, one `attachment.refused` frame per refused
attachment:

```json
{"jsonrpc": "2.0", "id": "prx-42", "method": "attachment.refused",
 "params": {"conversation_id": "c1", "turn_id": "t1",
            "object_id": "obj-7", "code": "attachment_digest_mismatch"}}
```

All four params are always present. `turn_id` is the turn's wire id (the
host's `turn_id` when it sent one). `object_id` is the `object_id` of that
entry of the message's `attachments` list, exactly as the host sent it, for
inline bytes and object files alike; an empty `object_id` is sent as an empty
string. `code` is a closed set:

| `code` | When | The model sees |
| --- | --- | --- |
| `attachment_size_mismatch` | The fetched bytes (inline or an object file) do not have the declared `size`. | `[attachment <name> was not used: attachment_size_mismatch]` |
| `attachment_digest_mismatch` | The message declared a non-empty `sha256` and the bytes have another digest. | `[attachment <name> was not used: attachment_digest_mismatch]` |
| `attachment_name_invalid` | The host answered an `object_name` that is not one plain file name (a separator, `.`, `..`, NUL, empty). | `[attachment <id> was not fetched]` |
| `attachment_file_refused` | The object file is a symlink, not a regular file, or not owned by prx's user. | `[attachment <id> was not fetched]` |

What the model sees is unchanged, and so are the checks; the frame only
reports their result. A refused attachment never ends the turn: the other
attachments of the message are fetched and used, and the turn ends with its
own terminal status. Other failed fetches (a host error answer, a fetch a
cancelled turn did not finish, bytes that are not base64, a missing file, a
file that cannot be opened for another reason, an `object_dir` that no
longer passes its checks) send no frame.

Each frame is written right after the fetch of its attachment, in the
message's list order, on the turn's stream: after the turn's `turn.status`
`started` and before any reply frame of the turn. Like `approval.resolved` it
carries an `id`, and prx does not wait for its answer (an error answer is
logged at debug level and ignored); it is not stored or replayed, and without
a connection it is dropped. The flag belongs to the connection: it is read
from each hello and forgotten on disconnect. A host that did not list it gets
no new frame.

## Unsolicited turns

A host that listed `bridge_unsolicited_turn_v1` in the `capabilities` of its
`bridge.hello` takes unsolicited agent turns: an agent message with no
inbound message before it. prx starts one for:

- the result of a scheduled agent run or a Xin goal with `deliver =
  "message"` whose creating message came in over the bridge (the job's
  creating conversation);
- a cron `announce` delivery whose `delivery.channel` is a bridge instance
  (`ramflux:<id_hash(account)>`) and whose `delivery.to` is a conversation id;
- the completion notice (or kill notice) of a `sessions_spawn` child launched
  from a bridge turn, when that turn has ended;
- any other message the channel is asked to send to a bridge conversation
  that no bound turn of that conversation owns (for example a
  `message_send` to the bridge instance from outside such a turn).

A message of a turn of the same conversation that is still bound stays that
turn's reply, as before.

On the wire it is an ordinary agent turn with a fresh prx turn id (a v4
UUID; no host `turn_id`, no inbound message id): `turn.status` `started`,
one final `reply.text`, then `turn.status` `done`. Example, for a cron
result in conversation `c1`:

```json
{"jsonrpc": "2.0", "id": "prx-80", "method": "turn.status",
 "params": {"conversation_id": "c1", "turn_id": "6f1c…", "state": "started"}}
{"jsonrpc": "2.0", "id": "prx-81", "method": "reply.text",
 "params": {"conversation_id": "c1", "turn_id": "6f1c…",
            "text": "[Scheduled result] daily-report finished at …", "final": true,
            "idempotency_key": "6f1c…:81"}}
{"jsonrpc": "2.0", "id": "prx-82", "method": "turn.status",
 "params": {"conversation_id": "c1", "turn_id": "6f1c…", "state": "done"}}
```

The usual rules apply: `started` is a progress frame (not awaited, dropped
without a connection); the `reply.text` and the terminal status are sealed to
the outbox before they are written and replayed after the next hello, also
after a prx restart, until the host answers them, but only when that hello
lists the token (see [Replay of a queued turn](#replay-of-a-queued-turn)).
Their outbox rows are indexed under the conversation, so erasing the
conversation or the account removes them. A turn cancelled before its reply (`turn.cancel` without or with
its `turn_id`, an agent update, a lost bridge) ends as any turn does and sends
no reply. Muting and notification settings are the host's concern.

prx starts the turn only when all of these hold; otherwise it sends nothing
for it and the delivery keeps its local record (below):

- the latest hello of this prx process listed the token. A disconnect keeps
  that answer until the next hello replaces it, so a turn started while no
  host is connected is queued in the outbox; the next hello alone decides
  whether it goes out (below). After a prx restart no hello has been seen yet
  and nothing is started until one lists the token;
- the conversation is one prx has seen inbound traffic for on this account:
  prx holds erase-indexed data of it (a message, its waiting row, the chat
  profile). prx never creates a conversation. A conversation never seen, or
  erased by `agent_revoked`, is not sent to and prx logs a warning with the
  conversation id (an opaque id, never text);
- the account is not paused (`agent_offline`), removed, or being erased, and
  the instance is not stopping.

A host that answers the `reply.text` with an error (the conversation is
unknown, the agent is no longer a member) gets the turn's `done` all the
same, since a final reply means the turn is done; prx logs a warning and does
not retry. An unsolicited turn does not take the conversation's queue slot: a
message that arrives while it runs is admitted and started as usual, and the
frames of the two turns may interleave on the wire, each turn's frames in
their own order.

Each frame of an unsolicited turn leaves one info line, `ramflux unsolicited
frame`, with `method` (`turn.status` or `reply.text`), `conversation_id`,
`turn_id`, `outcome` (`sent`, `queued` or `dropped`) and a `reason`; a turn
refused before any frame (no token in the hello, unknown conversation,
unavailable instance) logs the same line with `outcome=dropped`, the reason
and no `turn_id`. Message text, tokens and attachment content are never logged.

Without the token nothing goes on the bridge for such a message. Its local
record is the one it had before: the scheduled run's result row (and its
mailbox message into the creating session), the cron run's output with a
warning that names the reason, the child run's history with an error log
line. Before this token a child's notice after its turn ended was written as
a bare `reply.text` with a stray or fresh turn id; that frame is no longer
sent.

Once its `reply.text` is handed to the bridge (written, queued for replay,
or answered with an error), the reply is appended to the session of the turn
that triggered it as that session's assistant message, the same log row a
bridge reply writes (`turn:<turn id>:assistant`), so the agent's next turn in
that session sees it. That session is the creating message's session for a
scheduled run or Xin goal, and the spawning turn's session for a child's
completion notice. A cron `announce`, a kill notice and any other send with no
known session put the turn on the bridge and record nothing. The row is
written through the conversation's sealed scope and owned by the
conversation: `agent_revoked`, `agent_removed` and the agent purge remove it;
`inbound.message_deleted` does not, as the turn has no source message. A turn
that was not started records nothing new.

### Replay of a queued turn

Whether the token is in effect depends only on the current hello. At each
hello, every stored or queued frame that belongs to an unsolicited turn
(`reply.text` and the terminal `turn.status`, also those an earlier prx
process stored) is replayed only if that hello listed
`bridge_unsolicited_turn_v1`. If it did not, prx sends nothing for the turn:
its frames are removed from the outbox for good, so a later hello that lists
the token gets nothing of it either, no terminal status is sent for it after
a restart, and prx logs one warning per turn with the hashed account and
conversation, the turn id and the number of frames dropped. The reply already
appended to the triggering session stays. Frames of an ordinary turn (one
with an inbound message) replay after every hello, as before.

| Queued unsolicited turn | Next hello | Result |
|---|---|---|
| queued while disconnected | lists the token | its frames are replayed in order |
| queued while disconnected | does not list it | nothing of the turn is sent; its outbox rows are removed; one warning; the session row stays |
| dropped at a hello without the token | a later hello lists it | nothing is sent |
| an ordinary turn's reply | does not list it | replayed as before |

## History

The earlier turns of a bridge conversation come from the session log, as the
gateway reads them: cut at the current message's own row (by its event id, or,
when that row is not in the window, before its row id), with consecutive user
rows kept apart and the newest context handoff of the session applied. A turn
that ended without a reply, or a cache in another order, does not send the turn
back to the cache. When the log read fails, prx logs one warning without
content and replays the channel cache as before. Other channels keep the cache
view (see [Channels](../channels.md)).

An inbound message is stored with its secrets masked (the same redaction as
every stored event): its `message.created` row and transcript turn. The current
turn's model request carries the text as delivered; later turns read the
masked row. Text without a secret is stored unchanged; attachments and their
digests are not changed. A sync or history reader sees the masked text.

Bridge conversations (session keys `channel:ramflux:...`) live on the bridge:
direct chats use per-sender session keys, while group conversations share one
session key per group (`channel:ramflux:#group:<conversation_id>` or
`channel:ramflux:<id_hash(account)>:#group:<conversation_id>`, advancing to
`:e<epoch>` after a group `/new`). The gateway sync journal and snapshot take
no header for an event of such a session, and the children and message-woken
runs of a bridge turn stay off the journal too. A Ramflux client reads a bridge
conversation from the bridge, not from the sync stream.

## Ordering

One turn runs per `conversation_id` (`max_in_flight_per_conversation`, default
1). A new message while a turn is running is queued, or interrupts the running
turn when `on_new_message = "interrupt"`. A message, surface action or delete
is never refused for queue depth: there is no depth limit, and accepted
messages are kept sealed on disk rather than in memory until their turn binds.
A turn has no wall clock by default. When the operator sets
`turn_wall_clock_secs` (minimum 1) and that duration elapses, PRX marks the
turn budget-expired and cancels it. If the turn then returns without a
terminal status, `turn.status` is `failed` with code `turn_timeout`.
Paths that write a terminal status after the model loop, including an
interrupting newer message, report `cancelled`. The host may also send
`turn.cancel`; that explicit cancel reports `cancelled` unless the
budget-expired marker is already set.

## AI interaction notice

This channel never sends the once-per-conversation AI interaction notice, because the Ramflux client marks the agent account as an AI itself; the global `[compliance.interaction_notice]` setting still applies to every other channel.

## Config

```toml
[channels_config.ramflux]
authorization_mode = "full"          # default; or "supervised"
max_in_flight_per_conversation = 1
max_bot_hops = 4
on_new_message = "queue"
# turn_wall_clock_secs = 600         # unset (default): no wall clock
# approval_wait_secs = 900           # unset (default): decisions wait without expiry
encrypt_at_rest = true

[channels_config.ramflux.surface_limits]
# Each limit is unset by default (no limit); the schema checks always apply.
# max_blocks = 32
# max_actions = 16
# max_bytes = 65536

[channels_config.ramflux.attachment_fetch]
# Optional operator cap; unset sends each attachment's declared size.
# max_bytes = 5242880

```

Unknown keys are rejected. The table is optional: the bridge runs whenever at
least one enabled named agent carries an `rf_account_id`, and the table only
overrides the defaults shown above (an empty table is the same as none). No
init flag or config edit is needed to enable the bridge; binding an agent
through `/api/agents` is the whole setup. The table has no accounts: an account is the
`rf_account_id` of a named agent, set through `PUT /api/agents/{name}`
(`"rf_account_id": "<account id>"`; absent keeps it, `null` clears it).
Memory for an account is namespaced as `agent_account_id/conversation_id`.
Cross-conversation retrieval is off.

## At rest

When `encrypt_at_rest` is true (the default), this channel's memory content,
media files, and tool-event records are sealed with ChaCha20-Poly1305. Each
account has a data key wrapped by the prx `SecretStore` master key. The data
key lives only in process memory. `agent_offline` and shutdown zeroize it;
the next `bridge.hello` unwraps it again. The wrapped key stays on disk until account removal. Associated data is the account id
and the conversation id, so ciphertext cannot be moved between conversations.

Files of any size (the stored copy of a `reply_attach` file and an inbound
attachment received by `object_name`) are sealed in chunks instead: the file
starts with `RF2` and a random 7-byte nonce prefix, followed by the chunks of
the STREAM construction of the `aead` crate (`EncryptorBE32` over
ChaCha20-Poly1305 with the account data key, 1 MiB of plaintext per chunk,
the record's associated data on every chunk, the last chunk sealed as the
last). A missing, reordered, cut or extra chunk does not open, and a one-shot
blob (`RF1`) is never taken for a chunked file. They live under
`media/<account>/<conversation>/` and are written new, owner-only, never
through a symlink. Deleting the source message, the conversation or the
account removes them; a reply file's copy is also removed when its turn fails
or is cancelled, when the host acknowledges its frame, and by the leftover
sweep. With `encrypt_at_rest` false they are plain owner-only files.

Every sealed record is bound to a record id: a message row's idempotency key,
or `event:{event_id}` for a row without one (`:payload` appended for its
payload), a memory's key, `memory-event:{id}` and `draft-meta:{id}`. The sealed
plaintext also names the record's kind (format 2: keyless or keyed message
content or payload, memory, memory event, draft metadata, draft reject reason),
so a ciphertext opens only as the same kind of record, under the same id, in the
same conversation.

Message rows written before format 2 (format 1, including keyless rows sealed
under the constant id `event`) are rewritten once by a background pass, about a
minute after the conversation is first used by this version. The pass works in
short write transactions, keeps progress in `sealed_reseal_cursor` (keyed by a
MAC under the account key, so a pass under another key keeps its own), and re-signs
every recovery receipt that binds a rewritten row in the same transaction.
Messages stay readable throughout. When the pass of a conversation has finished,
its message rows are read in format 2 only. It stops and is retried later when
the account key is locked, a receipt's recovery key cannot be loaded, or the
transcript index has not yet been rebuilt; until then the old forms stay
readable for that conversation. A recovery commit that reuses stored ciphertext
can fail once if a reseal transaction commits in between; it is retried in the
next process. A read that starts before the pass's last write transaction
commits and is still running 5 seconds later can miss, once, a row it read in
the old form.

Residuals, all needing write access to the database file: bytes copied from a
database backup taken before the pass and restored into a row while the pass
runs again after a restart are rewritten as that row's own; memories, memory
events and drafts written before format 2 are not rewritten and keep opening in
format 1; a conversation with a receipt whose recovery key cannot be loaded keeps
reading the old forms until that key is available. A `main` build, or any build
before the keyless record id changed, silently skips the keyless rows this
version wrote or rewrote, so it is not a rollback target for encrypted
conversations.

The memory access audit log (`access_audit_log`) holds no clear memory key or
query text of this channel: a view read writes no audit row, and a base-store
access of an `rf:` scoped key is logged under the SHA-256 hex of the key, with
the same decision a missing key gets. The first open after upgrade rewrites
existing `rf:` ids in the log to that form once; rows that hold a clear model
key without the `rf:` prefix cannot be identified and are left as they are. The
log is not part of a conversation erase.

The vector index is not given plaintext. If a backend cannot store an
encrypted vector, this namespace is not indexed.

The first time the channel opens a directory that still holds pre-existing
plaintext for this channel, that plaintext is deleted and a notice is logged.

`inbound.message_deleted` removes the message and all indexed derived data,
including autosaves, message events, ingress receipts, drafts, and tool/media
objects. The SQLite writer records ownership in the same transaction as each
data row. A content-free, durable tombstone prevents deleted input from being
executed again. Queued input is removed; active work is cancelled and its
writer fence is closed before erasure is acknowledged. The index remains
retryable through checkpoint failure. The transcript-index entries of the
deleted rows are removed in short follow-up transactions before the operation
answers. Erasure also rebuilds the remaining FTS index to discard obsolete segments.
`secure_delete` overwrites freed pages;
a TRUNCATE checkpoint empties the WAL, so VACUUM is unnecessary.

A row is owned by the message whose turn wrote it last. A cached attachment
is the exception: it is owned by the first message whose turn cached it. A
later message that carries the same object neither rewrites nor takes the
cached bytes, so deleting that later message leaves them and deleting the
first message removes them. The conversation's
chat profile (`chat_kind`, the platform chat title, `purpose`, `notes`, `tags`)
is rewritten by every turn, so it is owned by the conversation instead: no
message delete removes it, and a conversation erase (`agent_revoked`) or an
account erase (`agent_removed`) does. A tool-event record is keyed by its
producing message, the tool call id and the iteration, so a later message that
reuses a provider's call id writes its own record; a message delete removes
exactly the records of that message.

On the encrypted conversation scope, the platform chat title and the
`purpose`, `notes` and `tags` that the `chat_profile_update` tool writes are
sealed with the account key (each under its own record id); `chat_kind` and
the update time are stored in plain text. A sealed field that does not open is left out
of the profile with a warning.

A delete also follows what the deleted turn's child runs sent to other
sessions through the mailbox. The mailbox records the sending run of every
local message (the run of the `sessions_send` call, of the process worker, or
the run being announced), never a value from the model or the wire, and a
remote peer's message has none. For adopted messages the runs followed are the
runs the deleted turn spawned (not the deleted turn's own run, whose adopted
messages and the turns they woke in other sessions stay). The delete erases an
adopted message whose recorded sender run is one of them even when the
receiving session stamped it with another, kept run, together with the turns
that message woke.

A message that is not yet adopted (accepted or delivered, not consumed) and
was sent by the deleted turn's own run or a run it spawned is reached as well. Its receiver body is deleted, its receipt is marked erased,
and the body kept by the sender (the outbox row of the same message on the same
stream, or an outbox row that has no receipt yet) is deleted. The slot is closed
as a hole in the receiver's sequence, so a kept message that was sent earlier on
the same stream is still delivered and adopted first, a late copy of the erased
sequence number is refused, and later messages are not held back. If a stream
already holds the maximum number of holes above its consume cursor, that one
slot is kept and a payload-free warning is logged. Adopting a closed slot is
reported as "skip" to the session inbox and to the process worker, which keep
running.

Residuals. A body that already reached a live process worker over its IPC
channel can sit in that worker's model context, and what that worker writes
later is not followed; the delete does not cancel the recipient's run. A remote
peer that already accepted a message keeps its copy, and so does a peer that
receives a body the dispatcher had already read when the delete committed. Messages written before
the sender run was recorded keep the earlier rule (the order window after the
run's first row, and the completion notice of the run) for adopted rows, and a
pending message of that kind is not reached; an interim message of such a row
that was adopted after a later kept run of the same child session began is
erased but its woken turn is not followed.

Sealed tool rows of the memory tools (a `memory_recall`, `memory_search` or
`memory_get` result and its execution record, and a `memory_store` call) carry
up to two plaintext fields beside the sealed payload. A printed split that is
not a stored key is never hashed, so no memory text is.

- `memory_key_hashes`: the SHA-256 of each printed key that exists as a sealed
  memory of the conversation scope, and of the key a `memory_store` call
  names.
- `memory_scope`: the SHA-256 of the memory scope (the account and
  conversation, or the account alone under cross-conversation retrieval). It
  is the middle segment of every stored memory key of that scope.

A stored sealed key already holds both values, with one exception: a
`memory_store` call row is written before the tool runs, so a write that
failed or was refused leaves the hash of a key that was never stored. No
content is kept with it, and it stays until the conversation is erased (or a
forget of that key in the same scope replaces the row).

The row also holds a replacement of itself sealed in advance by the same
scope. When a memory is forgotten, by any delete path, the replacement is
swapped in within the deleting transaction, so the conversation no longer
replays the forgotten text to the model. A sealed memory matches the rows of
its own scope that name its key. `memory_search` and `memory_get` read the
conversation's own scope through the turn's memory view, as `memory_recall`
does, so a plaintext memory of the base store is never printed into the
conversation and has no sealed copies. A key of another scope is answered like a
missing key. In a conversation scope, `memory_recall` and `memory_search` keep a
memory when the whole query is a substring of its key or its text, or when every
whitespace-separated word of the query is, case-insensitively; whole-query
matches are listed first. When a memory read and a later `memory_forget` of a
key it printed share one tool batch, the read's stored result row and execution
record hold the removed-text marker instead (the text the running turn already
read is not changed).
A rewrite of the execution record after a hook does not write over a swapped
row. Known limits:

- rows written before this change carry no hashes and are not replaced;
- a key longer than 512 bytes, or a key that secret redaction changes in the
  printed text, is not matched;
- only the first 256 candidate splits of a result are looked up (the first
  split of every entry before any second split, at most 8 per entry), so a
  result printing more entries than that is matched only for the looked-up
  ones;
- a failed store lookup while the row is written leaves that key out of the
  row, which is then not replaced for it;
- a `memory_store` call is replaced without checking that the write succeeded
  (within the scope).

`agent_revoked` removes one conversation's data and keeps the wrapped account
key. Explicit cross-conversation retrieval configuration widens that revocation
to the account's retrieval scope. `agent_removed` erases all account data,
destroys the wrapped key, and records an account removal marker. The same-user
host can deliver `agent_added` before a successful hello to clear that marker.
After a restart, a rejected hello identifies the removed account; with exactly
one configured account, an add can identify it directly. A new hello then
unlocks a fresh key. Account removal markers cannot collide with a conversation
named `account`.

Process workers cannot carry the in-process memory capability; scoped turns
refuse that execution mode before creating worker storage. In-process
delegation retains the approval context and indexed memory capability.

The live channel requires SQLite transactional erasure. Other backends return
an unsupported capability error rather than claiming erasure. Channel content
objects reside in the same database as their ownership index. Native memory, session and document tools select the same per-message
capability. Conversation metadata and notices use this view as well. Queued
decision telemetry retains its run's memory capability and configuration
generation across a shared decision writer. Unsupported scoped operations fail
with a typed capability error.
Memory event payloads and drafts use the same encryption view; `session_id` is keyed, and
new version-2 ingress capsules use a keyed input MAC. Legacy version-1
capsules are accepted only outside protected scopes. Sender, session key,
conversation id, timestamps and chat-profile metadata remain visible; content
length also remains observable. Restart hydration reads that scope and
keeps the newest timestamped turns. Erasure rebuilds cached history from the
remaining persisted message identities, without positional matching.

## Lifecycle and actions

prx emits `started` on turn entry, `thinking` before model work,
`tool_running` while tools run, `awaiting_approval` at a real approval wait,
and `done` after the final surface. Terminal errors emit `failed`.

While a turn waits on a provider that has sent nothing yet (before its first
content frame, and again at each later provider call of the turn), and prx has
sent no frame of that turn for 60 s, prx sends `turn.status` `thinking` again
with the same `turn_id`, every 60 s, until the turn's next frame: its first
content frame (`reply.text`, `reply.surface`, ...), its terminal status, or a
cancel. A repeated `thinking` is idempotent and adds no field or state; it is
a progress frame like any other (not awaited, not replayed, dropped without a
connection). While a `provider_waiting` the host was shown lasts, prx
re-sends that same `provider_waiting` (same `turn_id`, `wait_ms` and
`retry_at`) every 60 s with no other frame of the turn instead, so the
countdown stays; `thinking` follows when the wait is over. Nothing ends the
wait: the user can cancel the turn.

No frame of a turn follows its terminal `turn.status`: no `reply.*`, no
`tool.event`, no other state. A failed turn sends no final `reply.text` (a
final reply means the turn is done); a streamed surface is closed before the
terminal status, and the user notice of a failure (a fixed sentence and an
error id) is the terminal status' `error.message`.

### Provider waits

When the provider makes a turn wait (a rate limit, an overload, an open
circuit, or a cool-down another request learned), prx waits it out; nothing
times out by default. A host that listed `turn_status_provider_waiting_v1` in
the `capabilities` of its `bridge.hello` gets, for each wait of a turn on that
connection:

```json
{"conversation_id": "c1", "turn_id": "t1", "state": "provider_waiting",
 "wait_ms": 30000, "retry_at": "2026-11-30T04:10:00Z"}
```

`wait_ms` is the wait in milliseconds (an integer); `retry_at` is when it
ends, UTC in RFC 3339. Once the wait is over prx sends `thinking` again and the
turn goes on with its normal states. Waits of a task-mode child the turn
spawned are shown on the turn the same way. The flag belongs to the
connection: it is read from each hello and forgotten on disconnect, so of two
accounts only the one whose host listed it gets the state. A host that did not
list it gets no new frame: its turn stays `thinking` during the wait.
`turn.cancel` during a wait ends the turn `failed` with `cancelled` as before,
and no `provider_waiting` or `thinking` follows a turn's terminal status.
`provider_waiting` is a progress frame: not awaited, not replayed.

| Host task kind | Task update state / action |
| --- | --- |
| `start` | `running` |
| `accept` | `running` |
| `decline` | `rejected`; cancel active work |
| `cancel` | `cancelled`; cancel active work |
| `resolve` | Task `done`; the parent turn retains its own lifecycle |

`tool_running` and `awaiting_approval` come from prx execution and approval
state, not invented host event kinds. Final surfaces precede `done`.
Surface actions retain their structured `values` and original conversation
kind, including after a turn has closed, and enter the normal input queue.
They never grant tool authority. The host validates ramflux grants and sends
the dedicated `approval.decision`; its pending conversation and initiating
principal must match, and the decider must be a verified human. The device
may differ: a decision from another device of the same principal is
accepted. A second decision for the same `approval_id` answers `{ok:false}`. A forged `approval_id` in surface values cannot
approve anything. Delegated tasks carry the explicit active-turn context.

Deletion requires a completed hello and an unpaused, unlocked account. Invalid
parameters, an unavailable eraser, a failed checkpoint, or an unsupported
backend produce a JSON-RPC error instead of `{erased:true}`.

## FOLLOWUPS

| Item | Status | Boundary |
| --- | --- | --- |
| Runtime `reply.task_propose` producer | Deferred | Wire encoding exists; the turn loop does not autonomously propose tasks. |
| Remaining low-priority review findings | Deferred | Cursor/action deduplication, metadata hardening, and bounded-resource refinements remain separate followups. |
| Large inbound file content | Known gap | An inbound file over 50 MiB is stored and verified but the agent cannot read its content yet. |

### Admission recovery and snapshots

Surface actions enter the same conversation admission policy as messages. An
immediately admitted action is delivered at its position in the bridge event
stream; queued actions retain conversation queue order. The forwarder never
sends an action back into its own bounded input channel.

An erase refusal does not suspend or cancel input. Once an erase is accepted,
queued work stays suspended until that job succeeds or reports an error. Every
error releases the admission barrier and deletion marker before the host receives
the error, so later inputs can run. A begun deletion retains its durable tombstone
and retry metadata on failure; the host must retry to complete the erasure. Only
a completed erase returns `erased:true`. A stopped worker follows the same error
and admission recovery path.

Scoped core memories carry a Ramflux channel, keyed account owner and keyed
conversation session identity. Metadata attribution keeps the sealed payload out
of plaintext topic classification and its unindexed copies. They are excluded from the operator snapshot. Export and cold hydration
also exclude legacy `rf:` keys; hydration rejects Ramflux origin markers. An
existing snapshot is rewritten even when no operator rows remain, so an older
scoped-only export cannot survive the next export. Deleting
a scoped row therefore needs no snapshot mutation. Operator snapshots keep their
existing operator-only attribution rules.

Message-log retention (`memory.message_retention_days`, opt-in, default 0) deletes
rf-visible messages by age with a 15-day effective minimum. Each deleted message
is announced to the sync stream as a `turn.deleted` entry with `reason:"retention"`
(`retained:<side>:<message_event_id>`), and the snapshot carries `retained_since`
so a client that was offline longer than the journal window can drop the turns
PRX removed. Rows kept by the retention rules are not announced. A trimmed message
is gone for good: a delete of it answers as for an unknown message, and a resend
of its `client_message_id` is admitted as new, so rf must not resend an acknowledged
message older than 15 days. Operators enable the key only after rf core
implements the client rules in `docs/rf-contract/capability-tokens.md`. The
key does not change the behaviour of a turn.
