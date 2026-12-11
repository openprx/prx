# Web Console

See [provider management](provider-management.md) for inspection, configuration
transactions, credential references and recovery.

Browser-based management interface for OpenPRX. Located at `console/` in the repository.

## Features

- Configuration editor
- Overview health from `GET /api/status` (generation, revisions, reload, restart, provider degradation)
- Process log stream (`/api/logs/stream`), labeled separately from the job state machine
- Schedules for the authenticated API owner (`/api/cron/*`)
- Workspace usage and cost (`GET /api/cost`)
- Skill lifecycle and the controlled experiment catalogue, inside Skills
- Intent analysis, hooks, providers, channels, and configuration changes
- Session list

Memory search, recall, store, and forget are not offered. Evolution, fitness, doctor, and the other non-browser rows stay on the CLI. Engineering green on the lifecycle and experiment screens is not live or benefit acceptance.

## Where conversations come from

Create an empty persisted conversation with authenticated `POST /api/sessions`
and JSON `{}`. The server creates its UUID, binds the authenticated token's
owner, and returns HTTP 201 with `session_id`, `status: "empty"` and
`message_count: 0`. No model call or synthetic message is created. Owner, channel
and ID overrides are rejected. Read-only autonomy refuses creation. SQLite and
PostgreSQL support the operation; other backends must implement the explicit
creation contract or return an error.

Use the returned ID with `POST /api/sessions/{id}/message`. Accepted messaging
channel turns also create records in this list. Webhook requests, cron and xin
agent runs and terminal `prx chat` have separate histories and do not implicitly create
Console sessions. The existing Console list continues to show these persisted
records; the API is available to clients without manually inserting database rows.

### Compacting a session

A message whose whole text, trimmed, is exactly `/compact` is the compaction
command, as in the terminal. It forces a context switch over the older turns of
the session now, runs no model turn, and answers
`{"status": "ok", "reply": "<notice>"}` with the same notice the terminal shows
(for example `Compacted context: 12 -> 3 turns, ...`, or `Nothing to compact: ...`
when the session is short). The switch writes its own `context.switch.created`
row and the next message opens on it. The command and the notice are not stored,
so the console history does not show them. The switch asks the model for one
handoff summary, which is not a turn. Any other text, such as `/compact now`,
`please /compact`, a message with uploads, or an rf message, is a normal
message. Token counts in the notice are measured on the stored turns, so they can
differ slightly from the terminal's.

## Tech Stack

- Svelte SPA (Vite)
- Served by the OpenPRX gateway (embedded static files)

## Build

```bash
cd console
bun install
bun run build
```

## Long-running requests

### Intent analysis

Open **Intent analysis** to read the advisory decision engine's status (enabled
state, mode, telemetry cap, queue depth, dropped count and store errors), the
effective backend (kind, locality, model and whether a credential is
configured) and the last 20 analyses with their redacted briefs. The page reads
`GET /api/decision-engine/status`, `…/backends` and `…/analyses` and never shows
user input text, backend free text or a secret. Engine settings are changed with
`prx decision-engine config set` or the configuration editor, not on this page.
See [Management interfaces](decision-engine.md#management-interfaces).

The credential replacement panel accepts a new secret in a password field.
Submission sends it only in the write-only `PUT /api/decision-engine/credential`
request body with `If-Match` (required below `Full`, optional at `Full`); it
never loads the existing secret. The input is
cleared on submission, cancellation and page teardown. Failures use a generic
message and are not retried automatically. A changed revision requires
preparing the change again.

Leaving a provider, model or routing page disposes its pending change flow. A
late response cannot trigger another confirmation send after teardown. An
already-sent transaction may still finish; leaving the page is not rollback.
Provider selection and model/routing refreshes discard superseded responses;
old provider details and route rows are cleared when their selection changes.

The routing and provider pages' history and readmission evidence is historical:
it cannot authorize a new provider attempt, and a recorded refusal does not
prove a premium or vision call was sent. Provider/model/routing configuration
success likewise does not establish that KNN ran or that a billed auxiliary
request was admitted. The
[routing and cost lifecycle](provider-routing-cost-lifecycle.md#embedded-local-routing)
describes the local candidate's supported path and pending acceptance.

### Approvals

Approvals are run-keyed. Call approvals require the authenticated owner and
session, expire, and can be claimed only once. The `{decision_id}` path slot
carries the approval's opaque ID.

In a conversation, expand **Review a pending operation**, enter the identifier
from the waiting reply, and load its details. Inspect the tool, effect and
redacted arguments before approving. The panel offers approve, reject and
revoke; it has no resume action, and an approved call is not re-executed from a
saved snapshot (see
[Retired interfaces](decision-engine.md#retired-interfaces)). The panel sends no
display arguments back to the server. Review and revocation acknowledgements
are checked against the inspected record; the panel shows single-use status and
the returned approval expiration.

When user-message recording is on and the memory backend has a recovery
repository, an authenticated owner can list pending calls with
`GET /api/sessions/approvals?limit=&cursor=`; otherwise the inbox answers 409
(see [Approvals](decision-engine.md#approvals)). The list contains only rows
whose owner is the authenticated token. An owner with no pending calls receives
an empty `approvals` array. Rows owned by anyone else are omitted. Each item
has `session_id` plus the same redacted projection as the per-session inspect
route: `decision_id`, `tool`, `arguments`, `arguments_redacted`,
`original_call_available`, `effect`, `call_digest`, `pending_expires_at` and
`single_use`. `limit` defaults to 50 and is capped at 100. `cursor` is opaque;
pass the previous response's `next_cursor` to continue. A denied review
(`approved` false) is omitted. A row whose operations are all resolved is
omitted. A storage or service failure returns 503, not 409. Review and
revocation stay on the per-session routes.

An authenticated owner can inspect one pending call with
`GET /api/sessions/{id}/approvals/{decision_id}`. The response
contains the tool, redacted arguments, call digest and pending expiration;
`arguments_redacted` identifies a changed display and `original_call_available`
indicates whether an authenticated encrypted snapshot exists. This projection
contains no reusable grant and does not assert that execution is currently
approved. Missing, expired or inaccessible records return a conflict response.

An authenticated operator can review a
pending call with `POST /api/sessions/{id}/approvals/{decision_id}` and JSON
`{"approved":true}` (or `false` to reject). Review records an approval; it does
not execute the operation.

Console review, rejection and revocation are authenticated owner control
operations. Read-only policy still refuses them with HTTP 403 and the existing API rate limits
still apply. They do not require a prior autonomous runtime grant merely to
review an operation: the signed owner review is the grant issuance step.
Each request verifies the durable pending owner, workspace, session, source and
current publication. Control authorization never grants general filesystem
permission. Control requests are audited separately from signed review
evidence.

To revoke an issued, unexpired approval, use
`DELETE /api/sessions/{id}/approvals/{decision_id}`. This records revocation
without deleting the audit history. Repeating a matching revocation is safe
while the approval remains current. Revocation and execution consumption
compete for the same durable resolution; an already consumed approval cannot
be reported as revoked. Missing, expired, conflicting or consumed approvals
return a conflict response, and revocation never stops an operation that has
already claimed its grant.

### Private files

In the candidate runtime, Console `file_read`, `file_write` and `file_edit`
address the authenticated owner's private file space. For example,
`notes/result.txt` belongs to that owner within the current workspace identity.
Another owner using the same path addresses a different file. Console does not
import or write files from the shared workspace. Ordinary Chat file paths keep
their existing workspace meaning.

Use relative paths. Absolute paths, parent traversal, symbolic links, hard links
and special files are rejected. Reads and edits are limited to 10 MiB files.
Writes still require the current execution policy and, when requested, exact
owner approval. Approval review resolves the same private target;
changed owner, root identity or call data requires a new approval. Private
write/edit results report the affected logical path and byte or replacement
count, without a shared-workspace diff preview.

Storage uses `owner-files/v1` beneath the existing configuration directory,
outside the shared workspace, with private directories and files. Configuration
layouts that overlap these spaces or lack safe ownership/permissions leave
private file capabilities unavailable; there is no fallback to shared files.
Directories are created only during an authorized write. Unsupported platforms
also leave these capabilities unavailable. This is isolation between Console
owners, not protection against an administrator controlling the host account.
No new configuration option or MCP file permission is introduced.

Private file namespaces also depend on the configuration directory's filesystem
identity. Moving, recreating or restoring that directory onto another filesystem
can select a new namespace. Existing private files are not automatically imported
or remapped. Preserve the old data and arrange an explicit migration that verifies
its owner; this candidate provides no automatic migration command. Previously
issued approvals cannot be reused across a root identity change. Obtain fresh
approvals when required by the current execution policy.

Signed child-worker source snapshots now retain the isolation flag explicitly.
Older snapshots without that provenance are refused and need a newly issued
child task; they are not restored with weaker permissions.

### Job lifecycle

The gateway has no request timeout. Routes that can start an agent turn —
`POST /webhook`, `POST /api/sessions/{id}/message`, `POST /mcp/v1/tools/call` —
run the turn as a detached job rather than inside the HTTP request future, so a
closed tab, a proxy hang-up, or a client abort no longer destroys work that has
already started committing side effects.

Two ways to collect the result:

- **Wait** (default): the request answers with the job's result, exactly as
  before. The only change is that the job outlives the connection.
- **Async**: send `?mode=async` or the header `Prefer: respond-async`. The
  request returns `202 Accepted` immediately with `job_id`, `work_id`, and poll
  and cancel URLs.

| Endpoint | Purpose |
|----------|---------|
| `GET /api/jobs` | Every retained job, newest first |
| `GET /api/jobs/{job_id}` | One job: status, elapsed, HTTP status, result or error |
| `POST /api/jobs/{job_id}/cancel` | End the job and its descendants |
| `GET /api/runtime/tasks` | Every registered work item, jobs included |
| `POST /api/runtime/tasks/{id}/kill` | End that item and, by default, its lineage |
| `POST /api/runtime/tasks/{id}/message` | Hand a running sub-agent an operator instruction |
| `POST /api/channels/{name}/send` | Send one message on a configured channel, on behalf of an entry point that owns none |

`POST /api/channels/{name}/send` accepts `{recipient, message, as_voice?}`. The
response is `{channel, delivered, detail}`. The Console shows those fields and
does not treat a missing field as delivered. A client timeout or a dropped
connection is uncertain delivery: the Console does not send the message again.
`403` means `send_allow` refused the operator plane, or autonomy is
`read_only`. At `supervised` the send, like `POST /api/jobs/{job_id}/cancel`,
comes from the operator the route authenticated and carries the grant an
approval would mint, so neither is refused for a missing runtime grant.
Channel `status` on
`GET /api/channels/status` is the literal `configured`; it is not a health check.

`POST /api/config/reload` returns `{success, message}`. `message` is the reload
tool's output string. HTTP 200 does not mean every participant reloaded. The
Console then reads `GET /api/status` and shows `config_reload_status`,
`config_reload_in_progress`, `restart_required`, the active and desired source
revisions, the active generation, participants, and `last_config_reload_failure`
when those fields are present.

Job status is one of `running`, `succeeded`, `failed`, `cancelled`. Finished
jobs are retained for one hour; running jobs are never evicted.

When the provider makes a run wait (a rate limit, an overload, an open
circuit, or a cool-down another request learned), the run waits it out and
stays `running`; nothing times out by default. Each wait appears on the run's
live stream as one frame
`{"kind":"provider_wait","class":"rate_limit","retry":3,"wait_ms":600000,"retry_at":"2026-11-30T04:10:00Z"}`:
`class` is `rate_limit`, `overload`, `circuit_open` or `shared_cooldown`,
`retry` the retry the wait precedes (`0` for a first request deferred behind a
cool-down), `wait_ms` the wait in milliseconds and `retry_at` its end (UTC,
RFC 3339). A task-mode child's waits appear on the child run.
`POST /api/jobs/{job_id}/cancel` ends a waiting job at once. The `work_id` in
a job's payload is its runtime-registry id, so `prx tasks list` and
`prx tasks kill <work_id>` operate on the same item from the CLI.

`{id}` on both mutating endpoints accepts **either** address space: the run id
(`prx tasks list` prints it next to the name) or the registry `w42`. Only the
run id means anything outside this process — `w42` is a process-local counter —
so a caller that is not an operator sitting at this machine should always use
the run id.

Both mutating endpoints come from the operator the route authenticated and
carry the grant an approval would mint, so at `supervised` a kill (High) or a
message (Medium) is not refused for a missing runtime grant; `read_only`
refuses both with `403`.

`/message` is the control-plane half of the `sessions_send` tool: the message
travels the sub-agent's own bounded steering queue, so the run cancels what it
is doing, takes the instruction on board as an operator turn, and carries on.
The CLI form is `prx tasks send <id> "<message>"`. Items that expose no
steering channel — an agent turn, a tool call, a job — answer `409` rather than
accepting a message nobody will read, and a busy target parks the caller
instead of timing out.

A `200` reports `outcome: "queued"`, and the word is exact: **queued is not
read**. The endpoint can see that the message was accepted onto the target's
steering queue; it cannot see whether the run ever takes it off again, and
nothing in this runtime expires to make that visible later. The `409` above
only rules out targets with no channel at all — a run that registers a
steering channel and then never drains it (a task-mode sub-agent running
without tools does exactly this) accepts the message and consumes it never.
Treat a `200` as "handed over", not as "acted on", and confirm the effect by
watching the target rather than by reading the response.

## Batches in the task listing

A `spawn_batch` fan-out shows up in `prx tasks list` as one unit. Its members
carry a `batch_id` (also present in `--json` and in `GET /api/runtime/tasks`),
and the table gathers them under a header at the position of the first member:

```
Running work items (4):
ID       KIND          ELAPSED  STATE          NAME
w1       sub_agent         41s  running        gateway:webhook:anonymous  (run 8c28…)
  batch batch-0fab239c-65b3-4314-a1e7-f46ca22de68e — 3 member(s):
  w3     sub_agent         38s  running        sub-agent  (parent w2)  (run 5332…)
  w4     sub_agent         38s  running        sub-agent  (parent w2)  (run 9e38…)
  w5     sub_agent         37s  running        sub-agent  (parent w2)  (run 1887…)
```

The `(parent w2)` on every member points at a row that is no longer there — `w2`
was the `spawn_batch` tool call, and it was deregistered as soon as it returned.

A listing with no batches renders exactly as it always did.

The grouping is not cosmetic. Batch members are **siblings**, not a lineage:
their common parent is the tool call that launched them, and that row is
deregistered the moment the launching call returns — long before the members
finish. Without the recorded batch id, a fan-out is unrecoverable from the
registry, and its members are indistinguishable from unrelated concurrent runs.

For the same reason, the batch id is a **third kill address**, alongside a run
id and a `w42`:

```bash
prx tasks kill <batch-id>              # end every member, and what each started
prx tasks kill <batch-id> --no-cascade # end the members only
```

This is not a second termination mechanism: the batch resolves to its member
rows and each one gets the ordinary lineage cascade. Every target is signalled
before any is verified, so ending a fan-out of any width costs one verification
window rather than one per member.

`--no-cascade` stops at the member rows themselves, and both execution modes
answer it. A task-mode member is aborted through the handle on its row. A
process-mode member is not — aborting its monitor would strand the OS worker
that monitor alone may signal and reap — so its row carries a cancellation
token instead, and cancelling it asks that same owner to terminate the worker
and reap it, exactly as the `kill` action of `sessions_spawn` does. What
`--no-cascade` leaves running is whatever a member started *below* itself: a
shell, an `ffmpeg`, a sub-agent of its own. Use it only when you mean that;
otherwise kill without it.

## A delivery in flight is itself a task

`POST /api/runtime/tasks/{id}/message` registers the delivery in the work
registry for exactly as long as it takes, so a parked send appears in
`prx tasks list` as `steer → w42 <target name>` and disappears the moment it
lands:

```
w3       sub_agent       1m00s  running        sub-agent (process)  (run ce2d…)
w1037    tool_call           9s  running        steer → w3 sub-agent (process)  (run ce2d…)
```

This matters because the steering queue is bounded and nothing here expires on a
clock. A send to a run that has stopped draining its queue parks indefinitely,
and until it had a row of its own that parked delivery was invisible everywhere
at once: the target looks idle, the caller is a different process, and no
timeout will ever end it. In a runtime with no wall clock, the only backstop is
*being seen and being killable by hand* — so the row is registered with its own
cancellation token, and killing it releases the caller with a `409` naming the
delivery as ended, without the message ever reaching the target.

## Cross-entry visibility is operator-level, and it is one-way

`prx tasks list`, `prx tasks kill`, `prx tasks send`, and their chat equivalents
(`/sessions --daemon`, `/kill --daemon`, `/steer --daemon`) all read the work
registry of the **daemon** process through this control API. That gives an
operator one view across entry points: a run started by a Signal message, by a
webhook or by MCP all appear in the same listing, and so does work another
`prx` process creates *inside* the daemon through this API — the steer delivery
row above is exactly that. Work that another `prx` process runs itself does not
appear: that process has its own registry, which nothing here reads.

Two limits are deliberate, and neither is fixed by this API.

**It is an operator plane, not a session plane.** The gateway authenticates a
local operator by bearer token; it does not scope work to the calling user's
memory principal. A chat user running `/sessions --daemon` therefore sees *every*
run the daemon holds, including runs other people's messages started. That is a
property of the token, not of an identity model — the two identity spaces have
not been unified.

**Chat's own work is not in it.** `prx chat` runs no gateway, so it has no
control API of its own and no registry anyone else can read. Concretely:

| Work | In `prx tasks list`? |
|---|---|
| Daemon turns, sub-agents, tool calls, child processes | yes |
| Sub-agents a daemon-side `sessions_spawn` started | yes |
| Cron jobs, detached HTTP jobs | yes |
| A turn running inside `prx chat` | **no** |
| A `/bg` sub-agent started inside `prx chat` | **no** |
| A shell child process started inside `prx chat` | **no** |
| A run in another `prx` process that is not this daemon | **no** |

The column answers only the daemon's listing; the paragraph below says where
chat's own work *is* visible.

So the arrow points one way: chat can see and steer the daemon, the daemon
cannot see chat. Chat sessions are still visible and killable from **inside that
chat** (`/sessions`, `/kill`, `/steer` without `--daemon`), which is where the
process that owns them is.

Closing the reverse direction is not a matter of adding an endpoint. It would
mean either running a gateway inside every chat process — a second listener, a
second auth surface, a port per terminal — or routing visibility through shared
memory, which first requires unifying the operator identity and the chat user's
memory principal that the section above says are separate today. Both are
independent pieces of engineering, and neither is pretended to be done here.

## Model levels and parameter settings

Open **Model settings** on the Models page to load that model's release-catalog
levels and parameter declarations. Numeric controls use the declared bounds
and steps; enumerated controls list only declared values. Empty controls keep
the level's value. Review the settings change before applying it through the
existing transaction flow; revision checks and history rollback still apply.
The backend refuses invalid durable values before any write. See
[model settings and API examples](model-catalog.md#saving-a-model-level).

### Exact-call review coverage

Supervised exact-call collection includes named Shell and HTTP operations in
addition to file, fixed-operation MCP and lifecycle mutations. Approval binds
all normalized arguments; an approved call executes once and
retains tool-specific policy. A Console owner's existing isolation restrictions
still apply, so this does not grant Console access to host Shell. Unattended cron
and xin agent runs have no review adapter. Ordinary Chat uses its interactive execution
approval prompt and does not use this Console review panel.

An operator can call the authenticated plugin reload route through
`prx plugin reload NAME --gateway-url URL --token-from-stdin`. The command
uses an existing paired token supplied on stdin and reports the returned plugin
generation. It does not start or restart the gateway.

`prx plugin enable NAME --gateway-url URL --dry-run` previews a disabled-enable and does
not contact the gateway. `--token-from-stdin` posts
`POST /api/plugins/NAME/enable` with body `{}` and reports the gateway's plugin
generation. It does not build a local plugin runtime, does not write trust, and
does not change `[plugins] enabled`. Read-only autonomy refuses before the
request. A name absent from the loaded generation is not first-discoverable by
enable or reload.

The Console plugin routes use that same owner:

| Route | Body | Risk |
| --- | --- | --- |
| `POST /api/plugins/{name}/enable` | `{}` | Low |
| `POST /api/plugins/{name}/disable` | `{}` | Low |
| `POST /api/plugins/refresh` | `{}` | Low. Rebuilds every eligible plugin. Not first discovery of one name. |
| `POST /api/plugins/install` | `{source, sha256, manifest_sha256, permissions}` | High. Requires `?confirm_high_risk=true` below Full. |
| `POST /api/plugins/update` | same as install | High. Requires `?confirm_high_risk=true` below Full. |
| `DELETE /api/plugins/{name}` and `POST /api/plugins/{name}/remove` | POST body `{}` | High. Requires `?confirm_high_risk=true` below Full. Revokes trust and returns `recoverable_backup`. |

Install and update use one operator action (TRANSPORT-GAPS option A). The
handler checks `sha256` and `manifest_sha256` against the workspace source
directory, then calls `PluginManageTool` install or update with those hashes
as `expected_sha256` and `expected_manifest_sha256`. The manage tool checks
them again against the bytes it reads in the call that records trust. A
mismatch is HTTP 400, with no trust record and no `plugins/<name>`. That tool
records trust after a successful compile. A prior `prx plugin trust` record is
not required, and the handler does not record trust itself. Unknown JSON fields
are rejected. A missing runtime answers `503`. Read-only autonomy answers `403`
before that check. At `supervised` every plugin route carries the operator's
grant: the route gate and the manage tool's gate do not refuse it for a missing
runtime grant. The tool's grant is bound to the operation it resolved, for an
install or update the trust operation of the exact build; a High route still
answers `428` until `?confirm_high_risk=true` is sent. A partial enable that rolls back is an error, not success.
A directory that appears under `plugins/` after the runtime started, and is not
in the loaded generation, answers 404 from enable: it is not first-discoverable
by enable or reload. HTTP 409 is reserved for a name the loaded generation
already contains.

`GET /api/plugins` lists the loaded generation only. It does not report separate
trusted, enabled, healthy, or listening facts, and it does not include artifact
hashes.

## Operations surfaces

These routes sit behind the same paired-token middleware as the rest of `/api`. The browser does not send `owner_id`, a trusted scope, or an approval grant. A missing or foreign cron id both return `404` with `Job '{id}' not found`. Event rows omit `payload_json`.

### Overview

Overview reads the existing status payload. Generation, the active and desired config revisions, reload status, restart-required participants, and provider degradation render from that payload. A missing value renders as unknown. An empty restart list is "not required". This screen does not add a health route.

### Process logs

`/logs` is the process log socket, not the job state machine. The page keeps a connected marker and a disconnected-stale marker, bounds the on-screen buffer, and exports only the redacted lines currently on screen. The socket stays outside the bearer middleware and uses the paired cookie, as before.

### Schedules

`GET /api/cron/jobs`, `GET /api/cron/jobs/{id}` (with events), `GET /api/cron/jobs/{id}/runs`, and `GET /api/cron/status` list the jobs whose stored owner is the API token owner. The server scope is `_prx_scope { owner_id, owner_isolated: true }` with `_prx_scope_vouched`. It does not send a channel or a sender. HTTP cron is the restricted subset: `cron` stays off `OWNER_ISOLATION_AWARE_TOOLS`, so an owner-isolated origin cannot run the cron tool. The HTTP routes do not use that list. They call the store and the scheduler directly and keep `visible_job`, the resource gate, and the command policy. `POST /api/cron/jobs` accepts exactly one of `expression`, `at`, `every_ms`, or `delay`, plus `command`. `tz` is only valid with `expression`. `PATCH`, pause, resume, and `DELETE` use the same owner filter. A foreign id on those mutations is the same `404` as a missing id. `POST /api/cron/jobs/{id}/run` claims the existing job and runs it through the scheduler's preauthorized manual path, on a task of its own as a due job runs; only a shell job's command passes the command policy first, and an agent job, which has no command, is not checked. The response is `{job_id, status, duration_ms, output}` and does not include a run id. The page then reloads the run list once. There is no cron-disabled flag: status reports `enabled: true` and `disabled_state: "not_configured"`. A store that cannot be opened is `503`, not an empty list. Every mutation calls `SideEffectGate::authorize_resource_operation` through `authorize_operator_mutation`: the browser sends no grant, and the server attaches the grant an approval would mint for the authenticated operator's own request. Create, an update that stores a `command`, and run-now are `ResourceRiskLevel::High` (`gateway_api:cron:create`, `gateway_api:cron:update`, `gateway_api:cron:run`). Pause, resume, remove, and an update that does not change the command are `ResourceRiskLevel::Medium`. Reads are not gated. Under `autonomy = supervised` those Medium and High operations are not refused for a missing runtime grant; `read_only` refuses them with `403`. A command that is stored or run is also passed to `SideEffectGate::authorize_command_execution("cron", command, grant)` with the server-authored grant for exactly that command, which is `SecurityPolicy::validate_command_execution`. A forbidden path or a command outside the allowlist is `403`. The scheduler's `run_job_command` does not apply that command policy later. `prx cron mark-operator` stays on the CLI.

### Xin tasks and workflows

The Xin routes create, read and steer Xin tasks and goals. A goal is a
dependency graph of steps (see `docs/scheduled-work.md`). There is no console
screen for them yet; the routes are the contract for the console and other
clients. They sit behind the same capability guard as the rf contract routes:
a missing or wrong bearer is `401 auth_failed`, and the only query parameter
accepted is `agent` on a `GET` (and `confirm_high_risk`, which is ignored, on
a `DELETE`). Any other query parameter is `400 field_invalid`.

Ownership follows the cron rule. A row stored under the principal's owner id
belongs to that principal. A row with no owner whose origin is the local
operator (made with `prx xin`) belongs to the install owner. A paired bearer
therefore sees and controls CLI-made work, and a request with pairing off
(`api:local`) does not. A step is visible through its goal. A foreign id is
the same `404` as a missing one: `xin_task_unknown`, `xin_goal_unknown` or
`xin_step_unknown`.

Creation records the owner from a server-built trusted scope
(`_prx_scope { owner_id, owner_isolated: true }`). A paired bearer writes as the
operator (`created_via = operator_cli`, so runs use Main's live level). With
pairing off a write is recorded as `agent_tool`. Every mutation calls
`authorize_operator_mutation` with the operation names below. Under
`supervised` nothing is refused for a missing grant, and an operator-configured
`read_only` answers `403` with an `error` string. A `shell` payload is also
checked by the command policy, with the operator's grant for exactly that
command, as cron's routes do. There is no count limit, budget, confirmation or
`428` on any of these routes. Bodies refuse unknown fields with
`400 field_invalid`; the removed fields `sequence`, `target_completion_at` and
`max_failures` are refused the same way. A body on a route that takes none
must be absent or `{}`.

| Method | Path | Body | Response | Operation (risk) |
|---|---|---|---|---|
| GET | `/api/xin/tasks[?agent=]` | | `{"tasks":[task]}` | |
| POST | `/api/xin/tasks` | task write | `200` task | `gateway_api:xin:create` (High) |
| GET | `/api/xin/tasks/{id}` | | task | |
| POST | `/api/xin/tasks/{id}/pause`, `/resume` | empty | task | `gateway_api:xin:pause` / `:resume` (Medium) |
| POST | `/api/xin/tasks/{id}/run` | empty | `202` `{"id","run_id","status":"running"}` | `gateway_api:xin:run` (High) |
| POST | `/api/xin/tasks/{id}/cancel` | empty | task | `gateway_api:xin:cancel` (Medium) |
| DELETE | `/api/xin/tasks/{id}` | empty | `{"id","removed":true}` | `gateway_api:xin:remove` (Medium) |
| GET | `/api/xin/tasks/{id}/runs` | | `{"runs":[task run]}` | |
| GET | `/api/xin/tasks/{id}/events` | | `{"events":[event]}` | |
| GET | `/api/xin/goals[?agent=]` | | `{"goals":[goal]}` | |
| POST | `/api/xin/goals` | goal write | `200` goal object | `gateway_api:xin:goal_create` (High) |
| GET | `/api/xin/goals/{id}` | | goal | |
| POST | `/api/xin/goals/{id}/pause`, `/resume` | empty | goal | `gateway_api:xin:pause` / `:resume` (Medium) |
| POST | `/api/xin/goals/{id}/run` | empty | goal object | `gateway_api:xin:goal_run` (Medium) |
| POST | `/api/xin/goals/{id}/cancel` | empty | goal object | `gateway_api:xin:cancel` (Medium) |
| DELETE | `/api/xin/goals/{id}` | empty | `{"id","removed":true}` | `gateway_api:xin:remove` (Medium) |
| GET | `/api/xin/goals/{id}/steps` | | `{"steps":[step]}` | |
| POST | `/api/xin/goals/{id}/steps` | step item | `200` step | `gateway_api:xin:step_add` (High) |
| GET | `/api/xin/goals/{id}/runs` | | `{"runs":[step run]}` | |
| GET | `/api/xin/goals/{id}/events` | | `{"events":[event]}` | |
| GET | `/api/xin/steps/{id}` | | step | |
| POST | `/api/xin/steps/{id}/retry` | empty | step with `reset` | `gateway_api:xin:step_retry` (Medium) |
| POST | `/api/xin/steps/{id}/skip` | empty | step | `gateway_api:xin:step_skip` (Medium) |
| DELETE | `/api/xin/steps/{id}` | empty | `{"id","removed":true}` | `gateway_api:xin:step_remove` (Medium) |

Bodies:

- Task write: `{name, payload, description?, execution_mode?, priority?,
  recurring?, interval_secs?, context?, deliver?}`. `execution_mode` is
  `agent_session` (default), `shell` or `internal`. `priority` is `low`,
  `normal` (default), `high` or `critical`. `context` is `task` (default) or
  `fresh`. `deliver` is `note` (default), `message` or `none`. A recurring
  task needs `interval_secs >= 1`; there is no other floor.
- Goal write: `{name, description?, priority?, deliver?, steps: [step item]}`.
  `steps` is required and may be empty. The goal, every step and every edge
  are written in one transaction; an invalid graph writes nothing.
- Step item: `{key?, name, description?, payload, execution_mode?,
  lease_ttl_secs?, depends_on?, max_attempts?, retry_backoff_secs?,
  provider?, model?}`. `key` matches `^[a-z0-9][a-z0-9_-]{0,63}$` and is unique
  in the goal; without it the store assigns `s{position}`. Without
  `depends_on` the step depends on the step created just before it;
  `depends_on: []` means it depends on nothing. `depends_on` names keys of the
  same call or of steps already in the goal. `max_attempts` is at least 1, and
  without it a failing step retries without a ceiling, with backoff.
  `provider` and `model` must not be blank when given; without them the
  step runs on the configured default.

Responses:

- Task: `{id, kind: "xin_task", creator_agent, schedule, next_run_at, enabled,
  version, context, deliver, name, status, execution_mode, priority,
  origin_session_key, origin_run_id}`.
- Goal: `{id, kind: "xin_goal", creator_agent, schedule: null,
  next_run_at: null, enabled, version, name, status, priority, deliver,
  steps_total, steps_completed, steps_failed, origin_session_key,
  origin_run_id, created_at, completed_at}`. `steps_completed` counts
  completed and skipped steps. The origin fields name the session and run
  whose turn created the goal; they are `null` for CLI and gateway work.
- Goal object: `{"goal": goal, "steps": [step]}`.
- Step: `{id, goal_id, key, position, name, status, blocked, depends_on,
  execution_mode, attempts, max_attempts, retry_backoff_secs, not_before,
  provider, model, started_at, completed_at, last_output}`. `depends_on`
  lists keys. `blocked` is derived: a pending step that waits on a
  terminally failed step. `last_output` is redacted and cut to 400
  characters. A retry adds `reset`, the ids of every step it reset.
- Run now: the task is claimed as a manual run before the answer, so
  `run_id` (`xin:{id}:{epoch}`) names a claimed run; the run itself continues
  in the background, and its row appears under `/runs` when it ends. A paused
  task may be run this way. A task that is running or cancelled, or that
  another claim won, is `409 xin_task_busy`.
- Task run: `{id, started_at, finished_at, status, duration_ms,
  output_excerpt}`, newest first, every row the store keeps.
- Step run: `{id, step_id, goal_id, lease_epoch, run_id, session_key,
  provider, model, started_at, finished_at, status, duration_ms,
  output_excerpt}`, one row per claimed attempt, in start order.
- Event: `{id, event_type, status, payload, created_at}`. Step events are in
  their goal's stream. Every string of `payload` is redacted.

Errors, beyond those above: `400` with code and message exactly as the store
names them for a rejected graph: `xin_step_dependency_unknown: {key}`,
`xin_step_dependency_self: {key}`,
`xin_step_dependency_cycle: {k1} -> ... -> {k1}`, `xin_step_key_duplicate:
{key}` and `xin_step_key_invalid: {key}` (also a blank key). `400
field_invalid` for a blank `name`, `payload`, `provider` or `model`,
`max_attempts: 0` and a recurring task without an interval. A store that
cannot be opened is `503 storage_unavailable`.

### Memory

`POST /api/memory/search`, `/recall`, `/store`, and `/forget` call `memory_search`, `memory_recall`, `memory_store`, and `memory_forget`. The service writes the trusted scope from the authenticated context, including `owner_id: <ApiPrincipal.owner_id>` and `owner_isolated: true`; a body `owner_id` is `400`. Those four tools are on `OWNER_ISOLATION_AWARE_TOOLS`. The non-public read predicate requires the authenticated owner in addition to the console channel anchors. Public rows stay shared. All four memory routes execute through `ToolExecutionService`: the authenticated API owner is carried in a gateway context with channel `console`, chat type `private`, and owner isolation enabled. The service enforces owner-aware capability admission, schema, scope policy, approval, preparation, and audit before the tool runs. Policy denial and approval-required mutations return `403` with the existing `error` JSON field; HTTP cannot supply an approval grant. Terminal service outcomes also append a `tool_gate` event to the configured workspace audit log, containing the authenticated actor, capability and status, without memory arguments or output. A successful body includes `scope: "owner"` and `source` (the backend name). An empty search or recall is `200` with `empty: true`, not an unavailable state. A missing key and another owner's key both return `404` `{"error":"memory not found"}`. A store of a key another owner already holds returns that same `404`, while a new key returns `200`. The key space is global in `memory_store`, so this is a key-existence oracle shared with MCP. Keys are not namespaced per owner. That is a contract gap, not a new HTTP rule. A backend whose name is `none` is `503`. `prx memory reindex` and `prx migrate` stay on the CLI.

### Cost

`GET /api/cost?window=today|month|all` reads `workspace_cost_report` for the gateway workspace. The scope is `workspace`; the report is not isolated per token. `reservation_estimates: true` applies only to reservation amounts, which are not settled charges. The field is not a top-level `estimates` flag beside `cost_usd`. `unpriced_usage` is the text `omitted`. A settled `cost_usd` of 0 is a real zero. A missing price is not filled in as zero. `as_of_utc` is the ledger snapshot time, not a config revision. A bad window is `400`. A report error is `503`, not an empty zero report. The page chooses the scope sentence from `report.scope`.

### Skill lifecycle

`GET /api/skills/lifecycle/status`, `GET /api/skills/lifecycle/proposals`, and `GET /api/skills/lifecycle/proposals/{id}` execute the read-only `lifecycle_status`, `lifecycle_list`, and `lifecycle_inspect` capabilities of `skills_manage` through `ToolExecutionService`. Mutations use its `skills_manage` capability through the same service. Each call uses a gateway context whose owner is only the API principal, with channel `console`, chat type `private`, and owner isolation enabled. Owner-aware admission, schema, scope policy, approval, preparation, and audit apply to every call. HTTP has no approval resolver: supervised mutations return `403` `explicit approval grant required`. Terminal outcomes append the same bounded `tool_gate` audit event as memory calls. `skills_manage` limits an isolated caller to status, list, inspect, and cancel. Publish and rollback therefore return `403` `publish and rollback need the operator's full session`. They need the operator CLI session. The page says that and does not send a grant. Cancel can reach the service. An owner mismatch is `403` and the body does not echo the configured owner scope. Unknown proposals and revisions are `404` `{"error":"not found"}`. A stale generation is `409`. Tool failures carry a `lifecycle_code`. `CommittedRepairRequired` is `409` `{"error":"committed with repair required","committed_repair_required":true,"transaction_id":...}` and is not described as rolled back. `replayed: true` is a replay, not a new generation. A disabled lifecycle is `503`. Import and the operator lifecycle commands stay on the CLI. The screen states that engineering green is not live or benefit acceptance.

### Lifecycle experiments

`POST /api/skills/lifecycle/h2` accepts `{action, request}`. `action` must be one of the thirteen `lifecycle_experiment_*` catalogue actions. Study actions and any other action are `409`. Request keys that would set an owner, workspace, MAC, pins, grant, or proof are `400`. The handler does not mint an H2 invocation and does not submit `lifecycle_experiment_run` as a console job: the job cleanup owner does not fit an existing job kind. With no controlled profile the route is `403`. With a profile attached it is `503` describing that mint gap. `ControlledH2Profile` route allowlist is unchanged, so a controlled gateway still refuses this path in middleware before the handler. The page says that. It does not offer study actions and does not poll a job. Engineering green on this screen is not live or benefit acceptance.

### Still on the CLI

Identity, health, metrics, pairing, CLI evaluate, skill import, operator lifecycle, the skill-file tool, H2 study, xin, evolution, fitness, approval grants, EU audit, doctor, and OS service install are not console CRUD screens. A deployment that lacks a route shows an explicit unavailable state rather than a control that pretends to succeed.

### Skill discovery and installation

GitHub discovery reports upstream failures explicitly, including rate limits.
Installing a result requires confirmation showing its URL, star count, license
presence, and untrusted-code warning. These metadata do not establish trust.
Gateway installs arrive inactive. Review the files, then use the existing
Installed-tab toggle to enable them. CLI installation behavior is unchanged.
