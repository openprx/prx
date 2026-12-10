# Scheduled work

The daemon runs two schedulers. Cron owns calendar, timezone, and delayed jobs.
Xin owns interval tasks and goals whose steps form a dependency graph. `HEARTBEAT.md` is a human-editable
checklist; the Xin runner materializes its bullets as recurring Xin tasks and
is the only claim, execution, and reschedule owner for that work.

Cron jobs run only while `prx daemon` is running: `prx gateway` run alone starts no scheduler, logs one line saying so at start, and a cron add result says so when no scheduler runs in that process.

## What runs

Cron jobs are `shell` or `agent`. A job schedule is a cron expression (optional
IANA timezone), a one-shot RFC3339 instant, or a fixed millisecond interval.
The scheduler polls at `reliability.scheduler_poll_secs`, with a five-second
floor. Due jobs are spawned and the poll loop continues; a long job does not
block the next due scan. `[cron] max_run_history` (default `50`) bounds retained
run rows.

Xin starts with the daemon, and with `prx chat` while no daemon runs, as an
event-driven dispatcher. It runs a dispatch
pass after every committed write to the Xin store made in the same process,
and otherwise once a second, so writes from another process (the CLI) are
seen within a second. A pass expires lapsed leases, claims every ready goal
step and every due task, and starts the result delivery of every finished
goal. Each claimed unit is spawned as its own run; the pass never waits for a
run, so a long agent run never delays a short recurring task, and a recurring
task runs at its `next_run_at` give or take one second. There is no
concurrency cap, batch limit or queue: everything ready in a pass starts in
that pass. When the dispatcher stops (daemon shutdown or a config generation
change), its running work is aborted; the leases lapse and the work is
claimed again (a stopping dispatcher releases its work at once; see
"Scheduling inside `prx chat`"). A separate maintenance timer, at the shorter of the Xin
interval (minimum one minute) and the Heartbeat interval (minimum five
minutes), reconciles `HEARTBEAT.md`, removes completed one-shot tasks and logs
goal progress; it starts no work. Task execution modes are `internal`
(built-in Rust handlers), `agent_session`, and `shell`.

Startup registers three built-in system tasks: `xin:health_check` (five
minutes), `xin:stale_cleanup` (thirty minutes), and `xin:memory_hygiene` (twelve
hours). Memory evolution and the fitness report are run by the self-system
workers, not by Xin. Recurring task
failures increment a failure counter and reschedule; they do not disable the
task. An agent run that ends waiting on an approval, or in which every tool call
that finished was refused for a permission reason (an approval that was denied,
or a call the execution policy or autonomy level refused), is a failed run: its
stored status and its result row say so. A tool that is not exposed, a stale
capability, a call budget or an MCP allow or deny list does not count. A goal
step that ends this way is a failed attempt and follows the step's retry
policy. A run in which at least one call succeeded is judged by its reply as
before.

Heartbeat has no separate enable flag and no separate execution loop. Defaults
are `interval_minutes = 30`, `active_hours = []` (always active; a configured
`[start, end]` window keeps HEARTBEAT.md tasks from starting outside it), and
`prompt = "Check HEARTBEAT.md and follow instructions."`. The daemon creates
`HEARTBEAT.md` in the workspace if it is missing. Heartbeat health is an
optional component owned by Xin.

## Scheduling inside `prx chat`

`prx chat` (fullscreen, `--plain` and `--message`) runs the same Xin dispatcher
while no live daemon serves the workspace, so a goal or task created from a
chat starts at once without a daemon. `[xin] in_process_scheduler = false`
turns this off. `--list-sessions`, `--transcript` and controlled experiment
sessions never host it.

Every scheduler process keeps one row in the store's `xin_workers` table
(`worker_id`, `kind` = `daemon` or `chat`, `started_at`, `heartbeat_at`) and
renews its heartbeat every 5 seconds. A row whose heartbeat is more than 20
seconds old belongs to a dead process. Both values are liveness detection, not
limits. Times are taken from the store's clock.

- A daemon always dispatches. A chat dispatches only while no live `daemon`
  row exists, checked on every pass; when a daemon appears the chat stops
  claiming within one pass, and its running steps finish and commit under its
  own leases. When the daemon's row lapses, the chat dispatches again.
- Two chats with no daemon both dispatch. Each claim is one immediate
  transaction with the full readiness predicate and a new lease epoch, so a
  step or task is claimed by exactly one process.
- Each dispatching pass releases the work of dead workers: their claimed and
  running steps become `stale` with the lease cleared and the run row `lost`,
  their running tasks become `stale`, and the row is deleted. The work is
  claimed again in the same or the next pass. Leases held by a process without
  a row (`prx xin run`) lapse by their expiry as before.
- On exit (`/quit`, end of input, a double Ctrl-C, SIGTERM, the end of a one-shot run)
  a scheduler process stops dispatching, aborts its runs, releases its own
  claimed and running work the same way and deletes its row, so the next
  process continues at once. A daemon does the same when its dispatcher stops.
  After a crash the next live process releases the work within 20 seconds.
  A process that was frozen longer than that finds its leases gone: its
  heartbeat drops the execution and its commits fail the epoch fence.

The fullscreen chat and `--plain` print `Xin: scheduling in this session (no
daemon)` when the chat starts dispatching, `Xin: the daemon has taken over
scheduling` when a daemon takes over, and on exit, when work was released,
`Xin: N running steps released for the next process` on stderr.

A goal created in a terminal chat with `deliver = message` sends its one result
into that chat session, which wakes a turn there; a terminal step failure
(`max_attempts` reached) while other steps of the goal still run sends one
`[Scheduled result] goal {name}: step {key} failed after {n} attempts; other
steps continue` message. With `deliver = note` nobody is woken; the result is
shown at the next turn. While a chat hosts the dispatcher it reads its inbox on
every one-second tick, so results delivered by another process arrive too.

`prx chat --message` waits after printing its reply when its turn created Xin
goals or one-off tasks and this process dispatches or a daemon is live. It
exits once every goal is completed or failed with its result recorded,
cancelled or removed, and every task is completed, failed, cancelled or
removed. Recurring tasks are never waited on. There is no deadline: Ctrl-C or
SIGTERM ends the wait and leaves the work to the next process. Each finished
member writes one line to stderr (`xin goal {name} {status} ({completed}/{total}
steps)`); stdout keeps the reply alone and the exit code is unchanged.
`--detach` exits right after the reply.

## What a scheduled agent run is told

An `agent_session` task, a goal step, a heartbeat item and an agent cron job
each run as a single-shot turn: the system message, the earlier runs of the
run's session (keyed `xin:{task id}` or `cron:{job id}`), then the run's own
user message. An earlier run's prompt is replayed with its stored card and
date when its attachment row is found, followed by its reply; its tool
results are shown as cleared stubs.

A goal step runs in its own session, keyed `xin:goal:{goal id}:{step id}`,
shared by every attempt of that step, so a retry opens with the step's earlier
attempts and their tool results are kept within the replay budget rather than
cleared. Steps that run in parallel therefore never write into one session.
What a step learns of the other steps comes from its task card.

The scheduler opens the user message with
a task card, read from its own store and marked in its header as data and not
as an instruction. The task instruction follows the line `[Task instruction]`.
The card carries:

- the kind of run (Xin task, goal step, heartbeat item or cron job), the id and
  the name, and the schedule (interval, cron expression or one-shot instant);
- the run number: for a Xin task its stored run count plus one; for a cron job
  the length of the retained run history plus one, shown as "N or later" once
  the history has reached `[cron] max_run_history`;
- the previous run's start time, status and the last 3,000 bytes of its stored
  output, each line prefixed with `| `;
- for a goal step: the goal's name and description, the step's key, name, id
  and attempt number, every step of the goal with its key, status (`blocked`
  when it waits on a terminally failed step) and the keys it depends on, the
  further transitive dependencies by key and status, and the outputs of the
  step's direct dependencies in position order (last 2,000 bytes each, 8,000
  bytes in total; a skipped dependency reads `skipped`), and on a retry the
  previous attempt's output. Nothing of other steps' outputs is included.

The card is redacted with the persistence redaction before it enters the
request. It is stored as the attachment prefix of the run's input, beside the
message and not in it, so later runs replay it with the same bytes; it is not
part of recall. The
stored Xin run output is cut at 16 KiB and the cut ends with a `...[truncated]`
line. A named agent's job still gets that agent's identity text as its system
prompt, not the full interactive prompt.

Cron `session_target` accepts `isolated` (default) and `main`. Today both take
the same path: the job runs as a single-shot turn under the session key
`cron:{job_id}` and its result stays in the run history; `main` does not
deliver anything to a main session.

Scheduled jobs and Xin tasks store a `context`: `task` (default) or `fresh`.
It is set by the cron and xin tools on `add` (cron also on `schedule`, and
inside the `update` patch; xin on `update`) and by `POST` and `PATCH`
`/api/cron/jobs`. `fresh` drops only the replay of earlier runs of the job's
or task's session; recall from memory and the task card are unchanged. Goal
steps always replay their own session, whatever the task's `context`.
The Postgres cron store refuses `fresh`, so a create with `fresh` fails and
leaves no job behind.

Scheduled jobs and Xin tasks also store a `deliver`: `note` (default), `message`
or `none`. It says how the owner hears about a finished run. `note` is a one-line
notice at the owner's next interactive turn. `message` sends the reply of each
successful run as a mailbox message into the session that created the job, which
wakes a turn there. The message is from the job's scheduled session
(`xin:{task id}` or `cron:{job id}`) and starts with `[Scheduled result]`, the
job name or id, the finish time in RFC 3339 UTC, the reply after redaction (cut
at 16,000 characters with ` [truncated]`) and the transcript session. Its id is
derived from the job and the run, so a run recorded twice sends one message. An
error run sends nothing and stays a note. A `message` job with no creating
session falls back to a note: an owner-less job (operator CLI), a job whose
creating message is no longer stored, a job created through a route, a
non-SQLite backend, or a send refused by the inbound setting. A task created by a
scheduled run (its creating event is the run's own `xin:` or `cron:` session), by
a heartbeat run, or inside a child session (a `spawn:` session, a session worker,
or a delegate run that records its own input) also falls back to a note for the
task owner, so such a run stays visible at the owner's next turn. A job created
inside a delegate that carries its caller's creating message is delivered to the
caller's session. The message continues the mailbox chain of the creating turn,
so a turn woken by a delivered result counts toward the existing wake-depth
limit. A job created in a Ramflux bridge conversation is delivered there instead,
as an unsolicited agent turn with the same text, when the bridge host lists
`bridge_unsolicited_turn_v1` (see
[the bridge contract](rf-contract/bridge.md#unsolicited-turns)); without it
the mailbox message goes to the creating session as described here. A bridge
conversation is reached only from the process that runs the bridge, the
daemon: when the cron tool's `run` action runs such a job in another process
(a `prx chat` or `prx agent` turn without a daemon in it), the result goes to
the creating session's mailbox, and the tool's result adds a `delivery_note`
that says so and names the daemon's paths (the job's schedule, or
`POST /api/cron/jobs/{id}/run`). Each
delivery attempt logs one info line, `scheduled result delivery`, with the job
id, `deliver`, `route` (`bridge`, `mailbox` or `none`), a short hash of the
target, `bridge` (why the bridge was not used, or `none`), `outcome`
(`delivered`, `skipped` or `failed`) and a `reason`; never the result text. A
finished cron run that posts its result nowhere logs the same line with
`route=none` and `outcome=skipped`: a shell job with `reason=shell_job`, and an
agent job whose `deliver` is `note` or `none` with `reason=delivery_none`. A
job with an `announce` delivery is not logged there. When a cron run's
`message` delivery started a turn in the creating bridge conversation and the
job also announces to that same conversation, the announce is not sent: the
message is the one delivery, and the log says `cron announce not sent`. The
decision follows what the run delivered, not the job's settings: a job with
`deliver = none`, a run whose message went to the creating session's mailbox
instead of the bridge, and a run whose message was not delivered still send the
announce, and an announce to any other conversation is unchanged. A message to a
Console session with no live receiver is stored and is taken at the session's
next submission or at the gateway's restart. A note that was delivered as a
message is not repeated at the next turn, unless an older successful run of the
same job was not delivered: then the job's group stays in the note, headed by its
newest run. `none` writes no notice and no result row. A
one-off agent task created from a session (the xin tool with an agent task that is
not recurring and has a `message_event_id` in the trusted scope; the cron tool
with an agent job on an `at` schedule and a `message_event_id`) defaults to `message`.
The cron tool also defaults to `message` for every agent job, recurring or not,
created from a conversation turn: a channel (a Ramflux bridge conversation
included), Console or gateway turn with a `message_event_id`, outside a
`cron:`, `xin:` or `spawn:` session. A cron agent job given an explicit
`delivery` (`announce` or `none`) keeps the `note` default. Everything else
defaults to `note`, except that a built-in system task (the three Xin tasks
above and the tasks materialized from `HEARTBEAT.md`) is created with `none`, so
its runs leave no result row. A one-time migration at store open rewrote the
`note` of existing system tasks to `none`; a value set afterwards is kept.
The cron tool's `once` action creates an agent one-shot when the call names
one (`job_type` `agent`, a non-empty `prompt`, or `payload.kind` `agentTurn` or
`systemEvent`): it is the job `add` creates with an `at` schedule at the run
time from `delay` or `run_at`, with the same `deliver` default and result line,
and it is removed after its run. A `command` given with it is not used, and the
result says so. Without such a field `once` creates a shell one-shot from
`command`, which is removed after its successful run as well (a failed one
stays, with its run history); a call with neither is refused with "once needs 'command' (shell
job) or 'prompt' / payload (agent job)". To tell the user something later in
the conversation, the model creates an agent one-shot.
An explicit `deliver` always wins. It is set by the xin tool
on `add` and `update`, by the cron tool on `add`, `once` and in the `update` patch, and
by `POST` and `PATCH` `/api/cron/jobs`. When the cron tool creates or updates a
job from a conversation turn and the job will never post to that conversation (a
shell job, or an agent job with neither `deliver = message` nor an `announce`
delivery), the job is still created as asked and the tool's result ends with:
"Note: this job will not send any message to this conversation. To tell the user
later, create an agent job instead." For an agent job the second sentence reads
"To tell the user later, set deliver to 'message'." An agent job stored with
`deliver = none` and no `announce` gets that note from every entry, a terminal
`prx chat` turn included, not only from a conversation turn. When the process
runs no scheduler, the note comes first and the notice
"[no scheduler is running in this process: ...]" follows it. The xin job routes return it; the cron
job routes return it with the rest of the job. A route write has no creating
session, so a route job without `deliver` is a `note`. The Postgres cron store
refuses `message` and `none` at create and patch, as it refuses `fresh`; there the
cron tool's default falls back to `note`, while an explicit `message` or `none` is
refused.

The note at the owner's next interactive turn lists at most ten groups; any
further unseen groups are counted on one `+n more` line and covered by the seen
mark. A note's rows count as seen only once their turn reaches `turn.finalized`
with a status that kept the note. `completed` and `silent` count on every
surface. `failed` and `cancelled` count only for a Console turn, whose history
replays the aborted user message with its stored note; for `prx chat` and
channel turns the note is lost with the aborted turn and is shown again at the
next turn. A turn that never finalizes (a crash with no recovery) does not count
either. Each new mark carries the seen point it was computed from, so a run of
unfinalized marks never makes older results show again. In an encrypted
conversation the seen state is kept sealed in that conversation; another
encrypted conversation of the same owner, or a plaintext surface, shows the same
results once more, while a plaintext mark counts in an encrypted conversation.
A turn with no source message event id gets no note: the note is stored with the
user message only when that message has an id, so a note that could not be
replayed is not sent and stays unseen.
A scheduled run's result row names its admission input event as
`causation_event_id`. A run whose input is refused at admission (already
accepted, including an erased input, or no stable-key fence to decide it)
executes nothing and writes no result row.

Encryption at rest: scheduled runs and their result rows are stored like other
plaintext rows (secret redaction applies to the reply excerpt). Conversation-level
sealing covers only turns run inside an encrypted conversation.

## HEARTBEAT.md materialization

Each trimmed line that starts with `-` followed by a space becomes a recurring
`system` / `agent_session` Xin task. The task name is `heartbeat:` plus the
SHA-256 digest of that bullet, so reordering the file keeps the same task.
The payload is the configured prompt, a blank line, `[Heartbeat Task]`, a
space, and the bullet. The recurring interval is
`heartbeat.interval_minutes` minutes with a five-minute floor.

A new materialized task is due immediately. Prompt, interval, description, and
enablement changes update the existing row. Removed bullets are disabled, not
deleted. Re-adding the same bullet re-enables that task. A no-change
reconciliation writes no lifecycle events. `prx xin pause` is not durable for
these tasks: while the bullet remains, the next reconciliation sets the task
enabled again. Remove the bullet to keep it disabled. `prx xin cancel` still
prevents scheduling: reconciliation may restore enabled, but status stays
cancelled until `prx xin resume` resets it to pending.

Materialized tasks run only inside the configured active-hour window. When
`start` is greater than `end`, the window wraps midnight. Due tasks outside
the window wait until it opens.

## Leases and fencing

A cron claim is one immediate transaction. The authority tuple is
`claim_owner`, `attempt_id`, `claimed_at`, and `claim_expires_at`. A due claim
requires the job to be enabled, still at the snapshot `next_run` and schedule,
not terminal, and either unclaimed or past `claim_expires_at`. The scheduler
process identity is `cron-scheduler-` plus a UUID, reused across poll cycles.

Xin goal steps use `(lease_owner, lease_epoch)` as the authority token and
`lease_expires_at` as the liveness deadline. A successful claim increments
`lease_epoch`, assigns the owner, and sets the expiry. Epoch zero means the
step has never been claimed. Renewal requires the same owner and epoch and a
lease that has not expired; it extends only the expiry. Completion and failure
clear owner and expiry and keep the epoch. A later claim, including by the same
worker, increments the epoch. Checkpoint, running, complete, and fail writes
require the current owner, epoch, and a live lease. The runner heartbeat
renews that generation; a lost renewal or an elapsed deadline cancels the
in-flight execution so it cannot overwrite a newer owner. The Xin worker
identity is `prx:{pid}:{host_hash}:{instance}`, where `instance` is eight
random hex digits chosen at process start, so a reused pid never aliases the
worker of a dead process.

A step is claimable when it is `pending` or `stale` and past its retry
backoff, or when it is `claimed` or `running` with an expired lease. The same
claim also requires that its goal is enabled and pending or running and that
every step it depends on is `completed` or `skipped`.

Legacy Xin tasks use the same owner/epoch/expiry fencing on `xin_tasks`.

## Ordering

A step is ready when it is `pending` or `stale`, its retry backoff has
passed, its goal is enabled and pending or running, and every step it depends
on is `completed` or `skipped`. Every ready step of every goal starts in the
same pass; goal priority, goal age and step position only order the claims
inside a pass. A step that waits on a step still running or retrying stays
`pending`; steps on other branches run meanwhile. The claim write repeats the
whole readiness check, so a retry, skip or pause that lands between the read
and the claim makes the claim fail. A step's completion commits in one
transaction and wakes the dispatcher, so its dependents are claimed within
milliseconds; after a crash the first pass finds them ready from the store.

A failed attempt puts the step back to `pending` with a backoff (10 seconds,
doubling, at most 15 minutes; `[xin] step_retry_backoff_secs` and
`step_retry_backoff_max_secs`) and no attempt limit, unless the step sets
`max_attempts`. Each step runs with the goal's owner, topic, parent,
source-message, kind and priority in its runtime envelope, and on its own
requested provider and model; else, for a goal a named agent created, on that
agent's provider and model; else on the goal's defaults (the model of the turn
that created the goal); else on the configured default model. A Xin agent task
follows the same order: a task a named agent created runs on that agent's
model; any other task created by a model turn records that turn's provider and
model on the task row (a child session's own model, when a child created it)
and runs on them; a task created by the CLI, a route or a built-in runs on the
configured default model. A cron agent job's own `model` likewise wins over the
model of the named agent that created it. The Xin store's schema version is 4;
an older development store is refused at open and must be deleted.

A goal records its result once, when it is `completed` or `failed`: step runs
write no result row of their own (`deliver = none`). The dispatcher finds the
finished goals whose result is not recorded yet and writes one
`schedule.result.recorded` row with `kind = "xin_goal"`, the goal's status,
the redacted `final_output` excerpt and its step counters, under the owner
rule of a task result. With the goal's `deliver = message` it also sends one
`[Scheduled result]` mailbox message into the creating session, for a failed
goal as well as for a completed one. The goal is marked recorded after the row
is written; the message id is derived from the goal and its completion time,
so a repeat after a crash sends it once.

## Transactions

Task execution results commit in one immediate transaction: the completed or
failed result and bounded output, run and failure counters, the run-history
row, recurring reschedule state, lifecycle events, and one outbox row per
event. The task must still be `running` under the same lease; otherwise the
commit returns without changing state.

Lease-fenced step completion and failure use the same immediate boundary for
the step result, terminal event, goal-progress recompute, and outbox rows.

Xin local truth and the shared memory event spine are separate SQLite files.
There is no atomic commit across them. Each local event enqueue and its outbox
row are a savepoint pair. Delivery reuses the outbox event id with
`INSERT OR IGNORE`, so a crash after the external insert is safe to replay. A
delivery failure does not undo committed local truth. Each repository access
drains at most 100 pending outbox rows.

## Operator view

Calendar, timezone, and delayed schedules stay on `prx cron`. Xin owns
autonomous interval work and durable ordered workflows. `prx cron add`,
`add-at`, `add-every`, and `once` create shell jobs; a `once` job, like a
`once` job of the cron tool or a `delay` job of `POST /api/cron/jobs`, is
removed after its successful run. `prx cron add --agent`
creates an agent job whose prompt is the positional text, with the same
defaults the cron tool uses (isolated session, default model, no delivery).
Other agent jobs are created through the cron tool with `job_type` `agent`, or
`payload.kind` `agentTurn` or `systemEvent`, on `add`/`schedule` or, for a
one-shot, on `once`. `POST /api/cron/jobs/{id}/run` ("run now") runs a job
the way the scheduler runs it when it is due: on a task of its own, listed by
`prx tasks`, with the same creator, level and delivery. A shell job's command
passes the command policy first; an agent job has no command and is not
checked. A request that is dropped does not cancel the run. A Xin `run`
(the xin tool's action or `prx xin run`) of a task that is already running, for
example because the dispatcher claimed a task due at once right after `add`,
succeeds with `{"task_id", "status": "running", "reason": "already claimed by
the scheduler; its result is recorded in its runs"}`; any other failure carries
its reason in the result.
Retiring a named agent (`DELETE /api/agents/{name}`) pauses every cron job,
Xin task and Xin goal that agent created, and its purge removes them: the
jobs are chosen by their recorded creator agent, so jobs the agent created in
an rf conversation (owned by that conversation's owner) are included, while
jobs another agent or the install owner created are not touched.

```bash
prx cron add '0 9 * * *' 'echo good-morning'
prx cron add '*/5 * * * *' 'say hi' --agent
prx cron add-at 2026-11-11T09:00:00Z 'echo once'
prx cron add-every 60000 'echo interval'
prx cron once 30m 'echo later'
prx cron update <job-id> --expression '0 8 * * *'
prx cron pause <job-id>
prx cron resume <job-id>
prx cron remove <job-id>
prx cron mark-operator <job-id>

prx xin status
prx xin list
prx xin add health-watch "Inspect service health" --recurring --interval-secs 3600
prx xin update <task-id> --priority high
prx xin run <task-id>
prx xin runs <task-id> --limit 20
prx xin pause <task-id>
prx xin resume <task-id>
prx xin cancel <task-id>

prx xin goals add release-checklist
prx xin steps add <goal-id> verify "Verify release artifacts"
prx xin goals get <goal-id>
prx xin goals cancel <goal-id>
```

Pause prevents future claims on cron jobs and ordinary Xin tasks and leaves an
active execution to finish. Cancel revokes the active task or step lease so
the runner stops that execution. For HEARTBEAT.md tasks, pause is undone by
the next reconciliation while the bullet remains; cancel keeps status
cancelled, so scheduling still skips it, until `prx xin resume`.
`prx cron mark-operator` and `prx xin mark-operator` record that a pre-existing
shell command is the operator's own, so it runs at the operator level.

A cron `shell` job and a Xin shell task run with the same child environment
as the `shell` tool at the level of the run (the configured `[autonomy] level`
for operator work, default Full): at Full every variable except the secret set
(provider keys and other credentials are absent), below Full the safe baseline
plus `[runtime] shell_env_allowlist`. A command that read a provider key from
its environment no longer finds it; ordinary variables such as `PATH` and
custom ones stay at Full. See [child process environment](security.md#child-process-environment).

Field defaults live in the [configuration reference](configuration.md):

```toml
[heartbeat]
interval_minutes = 30
active_hours = []
prompt = "Check HEARTBEAT.md and follow instructions."

[xin]
interval_minutes = 5
stale_timeout_minutes = 60
step_retry_backoff_secs = 10
step_retry_backoff_max_secs = 900

[cron]
max_run_history = 50
```
