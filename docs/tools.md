# Tools

Built-in and dynamically discovered tools are organized by category. The
provider-visible surface is built by the **surface owner**: registry ∩ ACL ∩
`always_exclude` / channel exclusions ∩ catalog eligibility.
That assembly does not read the advisory decision engine, so a turn still has a
surface when `[decision_engine] enabled = false`. Runtime health, MCP metadata,
and the active WASM generation feed the registry. The resulting immutable
`ToolSpec` snapshot controls provider representation and execution for that
iteration; see [Unified turn context](unified-turn-context.md) and
[Runtime security — tool surface owner](security.md#tool-surface-owner).

The complete static public inventory contains 54 tool names. Runtime discovery
can add Skill, MCP, and WASM aliases. MCP aliases remain in the discovery
catalog and are resolved by exact name; the default MCP tool surface contains
only `mcp_call`. Its schema does not enumerate configured servers or tools.

Before publishing a root runtime's decision catalog, PRX completes initial MCP
discovery for its configured servers. Startup can therefore wait for their
initialization and tool-list timeouts; no remote tool is invoked by discovery.
This pins discovered aliases and their bindings before the first selected-tool
refresh. Unchanged servers reuse that discovery state. A later configuration or
forced-discovery change still invalidates the old catalog; parity, policy, and
approval checks remain enforced.

A server's `allow_tools`/`deny_tools` (and the lists of a workspace `mcp.json`
entry that narrows it) apply to callers below Full and are not applied at Full.
When the main agent is below Full but an enabled named agent runs at Full, the
tools those lists remove stay in the catalog for Full callers only: a turn
below Full neither sees nor can call them, a Full turn does both. A workspace
`mcp.json` server may also set loader, interpreter, search-path,
configuration-lookup and certificate or proxy variables in its `env` when the
main agent or a named agent runs at Full; below Full they are dropped as
before. Servers that the opt-in, launcher allowlist or private-address checks
block for the main agent still start only by the main agent's level.

Native tool turns publish every available tool directly, in a stable name
order, so a provider can cache the tool definitions as a prefix. This holds on
every surface: terminal chat, gateway, channels, scheduled runs and children
(a child still sees only the tools its parent granted). Dynamic MCP, WASM and
node tools are published too. `[tool_tiering] defer_unlisted = true` is the
operator option that turns this off: only the file/shell core (`file_read`,
`file_write`, `file_edit`, `shell`), the chat session tools and the names in
`always_include` stay direct. The request then also declares
`capability_search`. Search returns bounded, source-scoped offers; a hit
becomes a declared tool on the next request after fresh admission. A tool that
was deferred can also be called by its exact public name or capability ID
without a search: the runtime admits it under the same rules as a search hit,
declares it on the following request, and runs the call. Channel exclusions,
model policy and issued child scope still apply. Search does not expand that
scope.

The published definitions must fit the model's window. When they would take
more than a quarter of the context window, that turn defers the tools it would
otherwise publish, exactly as `defer_unlisted = true` does: the file/shell
core, the chat session tools, `always_include` names and the skill tools stay
direct, and the others stay reachable through `capability_search` and by exact
name. A compact index of the deferred tool names (about 2.4 KB at most) is
appended to the `capability_search` description, so a tool can be called by
name without a search round. The decision depends only on the window and the
tool set, so the tool definitions are the same on every turn of a session; it
is logged once per session (`window_tokens`, `tool_tokens`, `share_percent`,
`decision`). `defer_unlisted = false` turns the fit off (every tool is always
published); `defer_unlisted = true` always defers.

Eligible installed skills are advertised as metadata. A request that advertises skills
includes an admitted `skill_read` definition; instruction bodies stay lazy.
If the live reader cannot be admitted, the metadata is suppressed with a
diagnostic. The skill catalog follows the files on disk: a skill installed,
edited or removed while a gateway, a channel listener or a chat session runs is
seen by its next turn without a restart.

| Category | Tools |
|----------|-------|
| **Capability discovery** | `capability_search` (tool-capable turns with eligible deferred features) |
| **Shell & Files** | `shell`, `file_read`, `file_write`, `file_edit`, `code_search`, `code_outline`, `find_files`, `git_inspect`, `build_diagnostics` |
| **Autonomous Planning** | `task_plan` |
| **Web** | `web_search_tool`, `web_fetch`, `http_request` |
| **Memory & Documents** | `memory_store`, `memory_recall`, `memory_search`, `memory_get`, `project_coord`, `transcript_history_lookup`, `transcript_search`, `memory_forget`, `memory_reindex`, `chat_profile_update`, `document_search`, `document_get_chunk`, `document_ingest`, `document_sync` |
| **Skills** | `skills_list`, `skill_read`, `skills_manage`, `skill_execute`, plus up to 32 declared skill-tool aliases |
| **Messaging** | `message_send`, `reply_attach` (Ramflux bridge turns), `stay_silent` (smart group-reply turns only) |
| **Sessions** | `sessions_spawn`, `sessions_send`, `sessions_list`, `sessions_history`, `session_status`, `subagents`, `delegate`, `managed_session` (`prx chat` only) |
| **Scheduling** | `cron` (calendar/time scheduling), `xin` (autonomous task and durable Goal/Step workflows), `chat_schedule` (`prx chat` only) |
| **Images** | `image`, `image_info` |
| **MCP** | `mcp_call`, `mcp_status`; discovered aliases require exact turn selection |
| **WASM Plugins** | `wasm_plugin_call`, `wasm_plugins_status`, `wasm_plugins_manage`, `wasm_plugin_reload`, plus up to 32 aliases when compiled with `wasm-plugins` |
| **Hooks** | `hooks_status`, `hooks_manage` |
| **Remote Nodes** | `nodes` (control paired devices — camera, screen, location, run commands) |
| **Infrastructure** | `gateway`, `config_reload`, `proxy_config`, `agents_list`, `os_permissions_status`, `instance_awareness` |
| **Web Console UI** | `render_ui` (declarative A2UI surfaces), `ui_action` (allowlisted client-side Console actions) |
| **Browser Live View** | `browser_session_status` (read-only session status), `browser_request_takeover` (pause for human browser takeover) |
| **Integrations** | `composio` (1000+ OAuth apps), `pushover` (notifications) |

## Code exploration, surgical editing, and autonomous planning

- **`code_search`** (read-only, parallel-safe): Pure-Rust workspace search with optional regex (`regex: true`) or literal matching, `case_sensitive`, `glob` path filter, `context_lines`, and `max_matches`, automatically skipping `.git`, `target`, and `node_modules`.
- **`code_outline`** (read-only, parallel-safe): Pure-Rust structural symbol extractor (functions, structs, enums, traits, impls, classes, interfaces, modules) with exact 1-based line numbers across Rust, TypeScript/JavaScript, Python, Go, and C-style files, automatically skipping `.git`, `target`, and `node_modules`.
- **`find_files`** (read-only, parallel-safe): Pure-Rust recursive path discovery with `pattern` (glob or substring), `max_depth`, `include_dirs`, and `max_results`, automatically skipping `.git`, `target`, and `node_modules`.
- **`git_inspect`** (read-only, parallel-safe): Hardened read-only Git inspection (`status`, `diff`, `log`, `show`, `branch`) built on `git_launch` (stripped environment, neutralized repository hooks, bounded 32 KiB output, timeout + kill-on-drop, safe `--` path filtering).
- **`build_diagnostics`** (read-only, parallel-safe): Pure-Rust compiler and test diagnostic parser (`cargo_json`, `rustc`, `tsc`, `pytest`, `go`, or `auto`) that extracts deduplicated structured `file`/`line`/`col`/`severity`/`code`/`message` entries from raw `text` or a bounded workspace log `path` (up to 2 MiB), with `max_items` (`1..=200`, default `50`) and `include_warnings` (default `false`).
- **`file_read`** (read-only, parallel-safe): Supports optional 1-based inclusive line slicing (`start_line`, `end_line`) and `with_line_numbers: true` so large source files can be inspected surgically without truncating or exhausting context.
- **`file_edit`**: Supports either a single replacement (`old_string` + `new_string`) or an atomic all-or-nothing batch (`edits: [{old_string, new_string, replace_all?}]`) validated and written through atomic compare-and-swap.
- **`task_plan`**: Persists explicit structured multi-step DAG engineering plans under `<workspace>/self/plans/` (`action: "set" | "update" | "get" | "clear" | "list" | "next" | "promote_to_xin" | "sync_from_xin" | "parallel_batch"`, optional `plan_id` for isolated concurrent worker/session plans, optional `depends_on` DAG edges up to 16 per step, optional verbatim `verify_cmd` per step). `promote_to_xin` and `sync_from_xin` bridge in-session plans into durable `xin` goals/steps for multi-hour unattended execution across restarts, while `parallel_batch` generates ready-to-call `sessions_spawn(action="spawn_batch", ...)` payloads for independent ready DAG steps. The default `active` plan (`active_plan.json`) is re-injected into the runtime prompt and across durable context compaction checkpoints, and both unfinished non-blocked steps and missing `verify_cmd` execution evidence are checked before ending a turn prematurely.

## OS permissions status

`os_permissions_status` takes no arguments and returns the host's read-only
`OsPermissionsReport` JSON (`os`, `arch`, `session_kind`, `gui_ready`,
`autonomous_ready`, and `checks`). All checks are passive diagnostics: calling
the tool never blocks execution and never triggers OS consent prompts. When a
capability requires interactive OS approval, the corresponding check entry
provides an actionable `remediation` hint and official static `settings_uri`
(matching `prx permissions status --json` and `GET /api/system/permissions`).

## Instance operational awareness

`instance_awareness` is a passive, read-only operational introspection tool that
returns bounded, scope-filtered operational state for the local PRX instance
(`provenance: "prx_instance_awareness_v1"`, `data_only_not_instructions: true`).
Optional parameters: `section` (`"summary"`, `"channels"`, `"flows"`,
`"workers"`, `"schedules"`, `"providers"`, `"system"`, or `"pipeline"`, default
`"summary"`), `include_recent_history` (boolean, default `false`), and `limit`
(`1..=32`, default `16`). It never exposes message bodies, prompts, credentials,
or cross-owner items.

## Declarative Console UI (`render_ui` & `ui_action`)

`render_ui` validates and emits a declarative A2UI v1.0 surface JSON descriptor
(`form`, `choices`, `confirm`, `table`, `chart`, `metrics`, `progress`, or `card`)
rendered inline in the Web Console. `ui_action` validates and emits an allowlisted
client-side UI action (`open_drawer`, `open_artifact`, `navigate`, `toast`,
`set_draft`, `copy_text`, or `set_detail_mode`). Both tools are strictly read-only
with zero server filesystem or network side effects.

## Browser Live View & Human Takeover (`browser_session_status` & `browser_request_takeover`)

`browser_session_status` is a read-only tool that returns the list and count of
active persistent Chromium live-view sessions managed by the gateway (including
control state, current URL, page title, viewport dimensions, and viewer count).

`browser_request_takeover` pauses automated browsing and hands a persistent live
browser session to the human operator in the Web Console for manual login, 2FA,
checkout, or human verification. It accepts `reason` (required), optional
`session_id`, optional `url` (`http://`, `https://`, or `about:blank`),
`wait_for_release` (default `true`), and `timeout_secs` (default `300`, clamped
to `5..=1800`). When `wait_for_release` is `true`, the call waits until the
operator releases control via `POST /api/browser/sessions/{id}/release` or the
timeout expires.

## Reply attachments

`reply_attach` attaches a file to the reply of the current turn. Arguments:
`path` (required; resolved exactly as `file_read` resolves it at the call's
autonomy level), `name` (optional; default the file's base name) and `mime`
(optional; default the type detected from the content and the name, else
`application/octet-stream`). The file is copied (streamed, not read into
memory) when the tool is called; later changes to it are not sent. On success the result is the JSON
`{"attachment_id","name","mime","size","sha256"}` (`sha256` is lowercase hex
of the bytes). A path that does not resolve or a file that cannot be read
returns a tool error, and the turn continues.

The tool works on Ramflux bridge turns, which send the file as
`reply.attachment` after the final reply when the turn ends `done` (an
approval wait keeps it) and erase it
when the turn fails or is cancelled (see
[Sending files](rf-contract/bridge.md#sending-files)). On every other surface, and
in a child session, it answers that attachments are not available on this
surface and attaches nothing. The tool sets no size, count or type limit.
A bridge connection without `object_dir` carries files inline, and the host's
wire takes at most 52,428,800 bytes (50 MiB) per inline file: a larger file
returns the tool error `attachment_too_large: <size> bytes; this connection
carries at most 52428800 bytes inline`, and the turn continues. With
`object_dir` there is no limit.

## Shell environment

At effective Full autonomy, the native `shell` tool inherits its parent environment
except known provider credentials, worker secrets, `MINIMAX_OAUTH_*` and `OPENPRX_*`.
This is environment hygiene: Full shells can still read local configuration.
The effective level is the lower of service policy and child-manifest authority;
without runtime dispatch context, tools retain the Supervised behavior.

At Supervised or ReadOnly autonomy, the generic `shell` tool clears the child
environment before launch. It keeps
only `PATH`, `HOME`, `TERM`, `LANG`, `LC_ALL`, `LC_CTYPE`, `LC_COLLATE`,
`LC_MESSAGES`, `LC_MONETARY`, `LC_NUMERIC`, `LC_TIME`, `TZ`, `USER`, `SHELL`
and `TMPDIR` when present. Without a parent `PATH`, it uses
`/usr/local/bin:/usr/bin:/bin`. Other host variables, including provider keys,
tokens and interpreter startup variables, are absent by default. Locale names
are matched exactly; an arbitrary name beginning with `LC_` is not admitted.

Operators can set `[runtime] shell_env_allowlist = ["PRX_BUILD_CACHE"]` to
inherit additional variables by exact uppercase ASCII name. There is no
wildcard option, and tool-call arguments cannot alter this list. Native Full
ignores the list for admission, while still rejecting invalid entries and stripping
the credential denylist.
Missing variables remain absent. Adding names is classified as a high-risk
configuration change. Restart PRX after editing the list; remove a name and
restart to revoke its inheritance in restricted shells or Docker. Explicitly list
variables needed there by local build tools or clients.
Allowing a credential or loader/startup variable gives shell commands access
to it, so review each addition.

At every autonomy level in Docker, the client gets the cleared host environment, while only explicitly
listed additions are forwarded into the container. Image defaults such as
`PATH` and `HOME` remain intact unless explicitly overridden. This policy
applies to the generic shell tool; managed skill execution keeps its separate,
stricter environment, and operator cron/Xin jobs keep their existing policy.
Environment filtering does not restrict which host files native shell commands
can read, and does not change command authorization or process lifetime.

## Shell git and file working root

Git is an ordinary shell command at every autonomy level: PRX applies no git-specific
rule, so repository hooks and configuration run as they would in a terminal. What a
level does with shell commands (approval at Supervised, refusal at ReadOnly) applies
to git unchanged.

`runtime.workdir` or `prx chat --workdir /absolute/task` selects the working root
for shell and native file tools; otherwise they use the workspace.
Restricted native file and shell path checks resolve relative requests against
that root before evaluating forbidden paths and workspace confinement. ReadOnly
still refuses mutations. Configured roots follow symlinks to their canonical directory.
With workspace-only confinement enabled, an outside root refuses relative native
file requests and shell path arguments containing `/`. Disabling confinement does
not exempt an outside root under default-forbidden `/home`, `/tmp` or `/var` prefixes.
Full native file tools bypass workspace and forbidden-path
confinement, while still refusing `..`. Owner-private routing and memory ACLs remain enforced.
See [working-directory configuration](configuration.md#native-tool-working-directory-and-full-autonomy)
for validation, restart and Docker mount rules.

## Shell execution results

The execution service retains shell process facts separately from model text:
whether a process started, its exit code or terminating signal, termination
reason, output-drain completion, and per-stream truncation. Its model result
labels stdout and stderr and renders the observed exit status. A nonzero exit
still preserves both streams; stderr from a successful command is not discarded.
The service keeps its existing succeeded/failed status contract, while downstream
agent hooks read that typed status instead of interpreting output prefixes.
For example, a successful file read beginning with `Error` is still successful.

Cancellation retains the bytes already captured from both streams in the
execution receipt and interrupted tool history. Output is explicitly marked
incomplete if bounded draining cannot reach EOF. The cancellation remains a
cancelled outcome, not a successful completion. Idempotent replay returns the
same recorded process facts and output without rerunning the command.

A command that puts a job in the background (`sleep 300 &`,
`nohup server &`) returns when its shell exits, even though the job still holds
the shell's stdout and stderr. While the shell runs, output is collected as
before with no deadline. Once the shell has exited, collection stops when both
streams reach end of file or stay quiet for 500 ms, whichever comes first. The
exit status is the shell's; the background job keeps running, and PRX keeps
reading and discarding what it writes so the job is not ended by a broken pipe.
The `shell` result then ends with one line saying that collection stopped
because a background job still holds the output, and the output is marked
incomplete. A job that keeps writing to the inherited streams keeps the call
open; redirect its output (`> file 2>&1`) to return at once.

A sub-agent run's normal exit leaves such background jobs running. A `kill` of
the run by its id (`sessions_spawn` or `subagents`) after it finished ends the
process groups its worker reported that still have a live member in the
worker's session, and says how many it ended; when none is left, it says the
run had already finished and nothing was running. The groups are kept for as
long as the run is listed.

The process adapter shares output capture and cleanup with its existing
execution paths. Legacy direct callers retain their error contract. No command
deadline, interactive shell session, or permission setting is added by this
result contract. These facts establish what executed; they do not establish
that the user's whole task succeeded or validate arbitrary assistant prose.

## Chat tool discovery and delivery

At Full autonomy, plain and TUI `prx chat` publish the `gateway` management tool.
Its `config.patch` and `restart` actions accept the local operator and its
children or local jobs. In a chat process and in a session worker `restart` sends
no signal (neither is a daemon to restart, and the signal would end the
process): it answers that
nothing was restarted, that a `config.patch` made in the chat is already active
there, and that a running daemon activates written changes through its
configuration watcher, otherwise at its next start. In a daemon it sends
SIGHUP to its own process, which ends it for the service manager to start
again. Full `config.patch` skips high-risk confirmation while
retaining revision binding, and edits `[[providers.models]]`,
`[[providers.tool_dialects]]` and `[decision_engine]` like any other key;
below Full those three sections are refused. A `config.patch` or `proxy_config set` that loses a
race with another configuration writer reloads the configuration files and
applies its own change again on top of that write, also in a process without a
configuration file watcher; when the reload fails, its error is returned and
nothing is retried. Remote principals remain refused; paired gateway
and Console turns do not publish this tool. Below Full, the terminal tool
registry is unchanged.

When named agents exist at chat startup, Full chat also publishes `delegate`
and includes it in capability discovery. Restart chat after adding an agent.
Process children inherit reconstructible tools; `managed_session` and
`chat_schedule` remain owned by the interactive parent.

A uniquely named read-only operation can acquire its own evidence before generic
context retrieval, even if the request also mentions a tool with side effects.
This only orders recovery: discovery, freshness checks, explicit restrictions
and execution admission still apply, and distinct named reads remain distinct.
Capability search can also offer an explicitly named configured direct tool
omitted from a narrowed execution slice; unmentioned direct peers remain outside
that offer. A selected Skill can discover configured direct tools for its workflow
after the loader narrows the slice. Neither path grants execution: the same
publication, exclusion, read-only, child-scope and execution checks apply.
The request snapshot identifies discovery as the way to obtain a missing schema.

Tool-enabled `prx chat` buffers the final reply until response guards and
outbound middleware accept it, so the rendered text equals the persisted reply;
tool progress remains visible. The model decides whether to use tools; approval,
policy and the executor are the only enforcement.

## Chat execution colors

Fullscreen chat uses the same execution colors across tool cards, live activity,
child sessions and provider-worker status: cyan for active work, green for
success, red for failure, and yellow for waiting, cancellation or required input.
A pending tool interrupted by a cancellation event is labeled `Cancelled`, not
`Failed`. Input labels remain blue; timings, byte counts, historical reasoning
and other passive context remain gray. Text and glyphs remain present in ASCII
mode; color is never the only status signal. A green `Ran` means that tool call
succeeded, not that the user's entire task has passed acceptance.

## MCP protocol versions

PRX connects to MCP servers (stdio and streamable HTTP) as client `openprx`. It asks for
protocol 2026-07-28 first and falls back to 2025-11-25 for servers that only speak the
legacy `initialize` handshake. The version a server answered with is kept in memory for
that server until the next MCP refresh, so later connections skip the probe; a connection
that fails with the kept version is retried once with a fresh probe. The version is not a
configuration key. A server whose reply to `server/discover` is not a modern result
(for example a plain `{}`), or whose late reply conflicts with the handshake, is retried
once with the legacy handshake. A connection that fails drops the kept version.

An HTTP MCP server keeps one connection for its listing and its calls, so the
`x-mcp-header` parameters of a tool are mirrored into `Mcp-Param-*` headers. Its
static headers (`mcp.servers.<name>.headers`) are sent with every request; see
[configuration](configuration.md#mcp-server-http-headers). A 401 or 403 challenge is
reported as `MCP server '<name>' requires authorization: set mcp.servers.<name>.headers`
when no headers are configured, and as `MCP server '<name>' rejected the configured
credential (mcp.servers.<name>.headers); check or replace it` when they are. Neither
text shows a header value or the challenge.

## MCP list freshness

Each connection to a 2026-07-28 server opens one `subscriptions/listen` stream for list
changes. It asks for `toolsListChanged` when the server declares `tools.listChanged` and
for `resourcesListChanged` when it declares `resources.listChanged`; a server that declares
neither gets no stream. A notification (logged as `mcp.notify` with its method) marks that
list of the server stale, and the next MCP refresh (the next `mcp_call` or turn that uses
MCP) lists it again: `tools/list` republishes the server's tools when they changed, and
`resources/list` over the live connection records the server's resource count, shown as
`resource_count` in `mcp_call {"action":"status"}`. Resource reads stay live and are never
served from that listing. A stream that ends is reopened on the same connection with the
backoff of resource subscriptions (1 s doubling to 60 s, +/-20% jitter) until the
connection is closed or reset; after a reopen both lists are marked stale, because a change
may have been missed. A new connection, for example after a reset or a changed credential,
opens its own stream. A tool list that came with a `ttlMs` hint is listed again once that
time has passed (at least 60 s), with or without a stream.

## MCP usage records

PRX writes one log line per MCP request (target `mcp_usage`, message `mcp.request`,
level INFO) with the server name, method, JSON-RPC request id, direction (`out` for
PRX to server, `in` for a request the server sent), listen id, tool name for
`tools/call`, a 12-character SHA-256 prefix of the HTTP session id, protocol version,
start time, duration and result class (`ok`, `tool_error`, `protocol_error`,
`transport_error`, `cancelled`, `input_required`, `task`; a `transport_error` also
names its reason, `closed` or `send`). A request is closed by its response, by a
`notifications/cancelled` for its id, or by the end of its connection. Lines carry no
arguments, results, `requestState`, resource contents or session ids in clear. Names
longer than 96 bytes are cut to 96 bytes plus `~` and 8 hex characters of their
SHA-256. A listen stream also logs `mcp.listen.open` when it is sent and `mcp.listen.closed`
(server) when its stream ends; every notification a server sends logs `mcp.notify`
with the server, the `method` (for example `notifications/tools/list_changed`, or
`other` for an unknown one) and `received_at` (RFC 3339 UTC, milliseconds), with no
payload. A started
connection logs `mcp.connect` (transport, client, protocol, era, session hash and
connect time), and each model tool call logs `mcp.call` with the server, the tool,
its `operation_id` and `run_id` (`-` outside a turn), duration and class. `mcp.call`
and `mcp.request` are matched by server, tool and time; PRX puts no operation id on
the wire.

A session hash is computed as `printf %s "$id" | shasum -a 256 | cut -c1-12`. A
connection on protocol 2026-07-28 has no HTTP session, so its lines show `session=-`;
only legacy (2025-11-25) HTTP connections carry one. stdio connections never do.

`mcp_call {"action":"status"}` has a top-level `usage` object, and each server of
`GET /api/mcp/servers` has a `usage` field with the same per-server object, from the
first connection to that server on. Per server it shows `connects`, `last_protocol`,
`last_session` (the hash), `in_flight` and `oldest_in_flight_ms` (listens excluded),
`open_listens` (listen ids) and `listen_opens`, `notifications_in` by method,
`late_responses` (answers whose request was no longer open), `background_polls`
(`tasks/get` polls of the background task watcher, which run without a turn),
`tasks` (`live` and `watched` task counts), and per method and per tool `calls`, one
count per result class, `total_ms` and `last_used_at`. Method keys are the methods
the MCP client knows plus `other`; tool keys are the names the server has listed, and
a call to any other name is counted under `unlisted`. Counts are kept in memory since
the process started (`usage.since`) and start again at zero after a restart; the
tool ledger in `message_events` keeps the durable per-call record. Counting never
limits, delays or refuses a request.

When `RUST_LOG` is not set, PRX logs the rmcp crate at `warn`, so notification
contents do not reach the log.

## MCP tool result rendering

The model receives every block of an MCP `tools/call` result, rendered as text in server order and joined by newlines:

- Text blocks are passed through unchanged.
- Structured content is appended as `[structured content]` plus compact JSON, unless a text block already holds the same JSON value.
- Resource links render as `[resource link] <name> <uri>`, with the MIME type when present.
- Embedded text resources render as `[resource <uri>]` followed by the text; embedded blobs, images and audio render as placeholders giving their type and size, never their base64 data.
- A result with no content and no structured content renders as `(empty result)`. `isError: true` marks the call as failed and keeps its text.
- A server reply that asks for client input (MRTR) becomes an input handle (see [MCP input requests](#mcp-input-requests)). A reply that returns a task is waited for (see [MCP tasks](#mcp-tasks)); the session (stdio or HTTP) stays up. Output schemas are not validated, and tool annotations are display-only metadata.

## MCP input requests

PRX declares elicitation (form and URL modes) in its client capabilities. When a server answers
`tools/call` or `resources/read` with `input_required` (protocol 2026-07-28), the model receives a
result that starts with `input required: handle <uuid>; server asks: ...`, followed by one block per
request key (the form fields and schema, or the URL to give the user) and the exact reply shape.
The model answers with `mcp_call` `{"action":"respond","handle":"<uuid>","responses":{"<key>":{"action":"accept","content":{...}}}}`;
`"decline"` or `"cancel"` (no content) refuses a key, and a URL request is answered with
`{"action":"accept"}` once the user finished there. PRX then retries the original request (same server, tool and
arguments, or same URI) with the responses and the server's latest `requestState` exactly as received, and
returns the server's answer. A retry that is answered with `input_required` again (for example an approval
that is not done yet) keeps the same handle, and the result starts with `input still required: handle
<uuid>`; the handle now holds the server's newest `requestState` and requests, so the next `respond`, also one
after an approval page or a URL step, sends the latest state. There is no round limit. Every such result
ends with one line saying to answer the handle again to retry the pending request, because a new call of the
tool is a new request without any `requestState`. No PRX prompt or confirmation is added.

- A handle lives in memory until it is answered or the process ends; there is no expiry and no cap. It is
  not bound to the session that made the call. A second answer, or an unknown handle, is the tool error
  `unknown or already answered input handle`, and nothing is sent.
- The handle is consumed once the server answers the retry with a result or an error. A reply with a missing key, a key the server did
  not ask or a value that is not an elicitation result is refused before anything is sent, and the handle
  stays valid; so does a retry that gets no answer (connect or transport failure, operator-set timeout).
- Sampling (`sampling/createMessage`) and roots (`roots/list`) requests, both deprecated, are answered by PRX
  with a JSON-RPC method-not-found error for their key; the model answers only the elicitation keys.
- The retry of a call has no deadline unless `request_timeout_ms` is set; the retry of a read uses the
  bounded request timeout of `read`. A read-only autonomy level refuses the retry of a call, as it refuses
  the call itself.
- `requestState` never reaches the model or a transcript. Debug log lines name it only by the first 12 hex
  characters of its SHA-256 (`request_state=`, `-` when the server sent none), the digest servers commonly log.
- Servers that speak the legacy revision (2025-11-25) never answer with `input_required`. They also see the
  elicitation capability; an `elicitation/create` request they send during a call is declined by the MCP
  client library.

## MCP tasks

PRX opts in to the tasks extension (`io.modelcontextprotocol/tasks`, revision 2026-07-28) in its client
capabilities. A server that supports it may answer `tools/call` with a task instead of a result; a server
that does not, or a server that chooses not to, answers as before and PRX sends no `tasks/get`.

- Inline (the default): PRX polls `tasks/get` until the task ends and returns its result rendered like any
  call result. A task that ends `failed` is a tool error with the server's status or error message; one that
  ends `cancelled` is the tool error `task cancelled by the server`. The wait has no deadline of its own.
  When the operator set `request_timeout_ms`, the wait ends after that time with
  `task still working; task_id <id>; ...`, and the task is not cancelled.
- Polls follow the server's `pollIntervalMs` and are never closer than 500 ms apart. Each `tasks/get` uses the
  bounded request timeout. Between polls PRX holds no lock and no session; other calls to the same server run.
- A turn that is stopped while it waits (or a process shutdown) ends the wait at once, and PRX sends one
  `tasks/cancel` for the task in the background.
- Background: `mcp_call` `{"action":"call","server":"<name>","tool":"<tool>","arguments":{...},"background":true}`
  returns `{"server":...,"task_id":"<id>","status":"working",...}` at once when the server starts a task (a
  server that answers with a result returns the result as usual). The model checks the task with
  `{"action":"task","server":"<name>","task_id":"<id>","op":"get"}`, which returns the state while it runs and
  the final result once it ended, and cancels it with `"op":"cancel"`. `background` is PRX-side only: the
  tasks extension lets the server alone decide whether a call becomes a task, so the request sent is the
  same with and without it. Neither `cancel` nor `respond` on a
  task's input handle takes the read-only check: both continue or stop a call that was already authorized.
- A task that asks for input (`input_required`) gives the model an input handle as described in
  [MCP input requests](#mcp-input-requests); `respond` sends the answers with `tasks/update`. An inline task
  is then waited for again; a background task keeps running and is checked with `op=get`.
- Waking the session: a background task, and a task still working when `request_timeout_ms` ended the
  inline wait, is watched by PRX. When it ends, PRX sends one mailbox message to the session that started it,
  which starts a turn like any mailbox input (after the turn that is running, if any). The message is
  `[MCP task ended] server "<name>", task_id "<id>": completed|completed with a tool error|failed. The result
  follows.` followed by the full result or the server's error text, not truncated. A new input request of a
  watched task is sent once as `[MCP task needs input] ...` with its input handle. The call result says
  whether the end will be sent (`"on_end"` in the background result, a closing sentence after
  `task still working`).
- The end is delivered exactly once: whichever poll first sees the task end delivers it. When the model
  already got the final result with `op=get`, or an inline wait (after `respond`) got it, no message is sent.
  A server removed from the configuration ends the watch with a `failed` message; a failed poll is retried,
  with the wait doubled up to 60 s. There is no cap on watched tasks, no poll limit and no expiry.
- No watcher, and the result tells the model to poll with `op=get`, when the memory backend is not
  `sqlite` (mailbox delivery needs it), when the call has no session context, or when the call came through
  an alias tool instead of `mcp_call`. A session that is gone ends its watcher without a message (checked
  every 60 s while the task runs, and at delivery); the task keeps running on the server. Watchers live in
  memory only: a process stop ends them, nothing is persisted, and a restart neither resumes nor repeats a
  delivery. Each watcher is listed in the process work registry as `mcp task watch <server>` and can be
  killed by its id like any other work; the task itself is not cancelled by that.
- Known tasks are kept in memory only, with the server's `ttlMs`; there is no cap. A task a server no longer
  knows is reported with the `tasks/get` error, plus a note when its `ttlMs` has passed. Logs name the server
  and the task status only, never task inputs or results.

## Tool behavior

`web_search_tool` uses DuckDuckGo by default. A non-200 response, bot challenge,
or unrecognized result page returns an error instead of a successful empty
search. A recognized no-results page still reports no results. Retry later or
configure `[web_search] provider = "brave"` with a Brave credential. Public web
search is available to owner-isolated callers; provider credentials and quota
remain shared across owners.

Recorded Console, gateway, verified h2 ingress and explicit operator `/bg` calls
(in both task and process mode) carrying a persisted approval context use durable
approval. Ordinary child calls do not opt in.
A side-effecting call under Supervised autonomy waits for review before
execution. Foreground TUI, line-mode chat, and `prx chat --message` retain their
interactive prompts, resolver and session allowlist. Each surface builder
chooses its approval routing.
Approval binds the source, capability and complete arguments; changing arguments
requires a new review. A claimed approval can execute at most once, including across restart.
Channel approval runs first, and tool policy and execution gates still apply.

Fresh file-write approval in the candidate runtime uses a dedicated argument
collection path in recorded Chat and Console sessions. Under supervised
policy, explicitly name `file_write` or `file_edit` in the request. When that
operation is otherwise admissible, one main-model response supplies the exact
proposal for durable owner review. The waiting reply contains its decision
identifier. Review it through the run's approval surface; file contents change
only after the approved call passes its execution checks.
Plan mode and unsupported review adapters reject collection. Filesystem
mutations remain outside capability discovery. See [Runtime security](security.md#approval-is-exact-durable-and-single-use)
and [Console approvals](web-console.md#approvals).

Console file paths refer to the authenticated owner's private space in the
candidate runtime. Read, write and edit share that namespace; ordinary Chat
continues to use the shared workspace. Private storage availability does not
waive approval, ReadOnly or Plan restrictions. See [Console private files](web-console.md#private-files)
for storage, path and platform restrictions.

`capability_search` accepts a nonempty `query` of at most 1024 UTF-8 bytes
and an optional `limit` from 1 to 5 (default 5). Each hit carries its canonical
tool schema, capability ID, schema fingerprint, catalog generation, categories,
effect, static risk, approval requirement and channel eligibility. Exact call
risk and approval scope are still resolved from the arguments during admission. The
shared turn engine exposes this control tool for AnswerDirectly and Execute
decisions with a legal discoverable family, subject to source exclusions and
policy. A brief AnswerDirectly turn with no URL, path or code shape, including a
greeting, retains the bounded Direct surface without publishing search.
Discovery eligibility is retained independently of the prediction candidate
limit and the original input's length. An oversized original input cannot be
used directly for an initial search hop; a later model-supplied search query
must independently meet the 1024-byte limit. Registration by itself does not
expose search: the current source/model must permit tool calls and at least one
eligible family must survive the surface gates. Search uses the indexed,
source-filtered catalog and does not refresh external backends. If the runtime
has no current `capability_search` backend, it omits the control and continues
the admitted Answer. A terminal Answer after a successful selected Memory,
Document or Session read publishes no executable tool surface, because that hop
consumes the already selected evidence rather than opening another capability
action. Returned
references are retained only in that live turn and cleared when it closes. A
search result alone grants no execution authority; fresh admission must append
the exact offered schema before it can bind for execution. The tool requires an
execution-service-issued invocation port and rejects direct calls without it.
When the model subsequently calls an offered public name or exact capability
ID, the engine rechecks that specific reference before dispatch. Passed
definitions are appended after the stable core for later iterations of the
same turn; the current provider request is not rewritten. A model that calls
tools natively can only call tools its request declares, so the engine also
offers the hits of a completed `capability_search` on the next provider
request: before that request is built, each returned hit that passes the same
discovery gate as a call by name (`check_capability_publication`: policy,
capability, owner and exclusion; it does not apply G6) is appended to the
declared tool specs, in search-rank order, at most five newly admitted per pass
(the search hit limit) and ten per turn across repeated searches. Excluded,
denied, ungranted, restricted and approval-pending hits are never declared this
way; the call-by-name path above still applies to them. A pending-approval
result is kept separate and forces the actual call through durable approval
without running the backend. Unknown, blocked and expired references do not
expand the executable surface. Closing the turn removes discovery offers;
retained admitted references serve only as authenticated terminal evidence.

The model-managed capability surface is built from the same core registry in
every model-running entrypoint:

| Entrypoint | Skills | MCP | Hooks | WASM |
|---|---:|---:|---:|---:|
| `prx chat` (TUI or plain) | yes | yes | yes | yes |
| standalone IM channel supervisor | use only¹ | call only¹ | run only¹ | call only¹ |
| gateway/webhook turns | yes | yes | yes | yes |
| delegated/session-worker turns | yes | yes | yes | yes |

¹ The registry a channel supervisor builds is the same one, and every capability
still *runs*: skills are usable, MCP and WASM plugin tools are callable, and
hooks fire on the turn exactly as they do in terminal chat. What
`channel_exclude` removes is the operations surface — the tools that manage or
inspect those subsystems. The default excluded set is empty. The list an
operator may copy into `channel_exclude` to hide them is
`RECOMMENDED_CHANNEL_EXCLUDED_TOOLS` (`src/config/schema/security.rs`):

`wasm_plugins_manage`, `wasm_plugin_reload`, `wasm_plugins_status`,
`hooks_manage`, `hooks_status`, `proxy_config`, `config_reload`, `gateway`,
`mcp_status`, `nodes`, `skills_manage`, `memory_reindex`,
`document_sync`, `document_ingest`.

Nothing is hidden by the channel surface unless `channel_exclude` lists it. See
[Per-turn capability routing](#per-turn-capability-routing) for how to override
it.

## Per-turn capability routing

The surface owner publishes the admitted tool names for the turn. Execution then
binds a selected capability, schema fingerprint, catalog generation and source
scope; that binding is independent of the advisory engine. The original recorded
input belongs to the source proof; recalled memory and later provider history
do not replace it. Execution rechecks source, policy and the current definition.
With the advisory engine on or off, the same surface owner publishes the tools.
See [Turn gates and evidence](decision-engine.md#turn-gates-and-evidence) and
[Runtime security — tool surface owner](security.md#tool-surface-owner).

`always_exclude` removes names from the eligible surface. `always_include`
prefers direct publication and can restore a default channel exclusion, but it
does not bypass explicit exclusions, readiness, child scope, cost admission or approval.
At Full, ordinary turns ignore `always_exclude` and channel exclusions; evaluation
sandboxes retain their tool exclusions.

A request in another language does not expose the full registry. The decision
may select discovery, and admitted AnswerDirectly or Execute turns may expose
`capability_search` when the source/model may call tools and an eligible family
exists. Search returns bounded offers from eligible families. An offered
capability must pass its own admission before it can execute or join the
appended surface. The old keyword selector and cumulative session union are
absent from the production path. Tools offered on an earlier turn do not become
authority for a later turn. The native skill lifecycle root remains discoverable
by its metadata when `always_include` gives it direct publication. An unnamed
lifecycle request can then collect one exact proposed call for operator review;
this discovery neither approves nor executes it. A directory reference and one
complete canonical `r1-<sha256>` bundle revision can also identify that native
proposal surface before unrelated retrieval. This offers only argument
collection: the collector must decline absent, prohibited or ambiguous import
intent, and the owner still reviews the exact source and complete revision.

Within one turn, the selected core is stable and newly admitted discoveries
are appended after it. Both segments use canonical ordering and exact schema
fingerprints. A later turn obtains its own decision and may have a different
core; this contract does not promise a byte-identical tool prefix across every
turn in a conversation. Clearing history is not a substitute for revoking an
approval or closing a live execution scope.

If a tool is missing, check its runtime registration and readiness, explicit
and channel exclusions, inherited child boundary, then the
current decision and any pending approval. Naming a tool in text is not an
approval, and `always_include` does not guarantee that a decision selects it.
For example, the following makes these tools candidates for direct publication
without granting permission to execute them:

```toml
[tool_tiering]
always_include = ["memory_recall", "document_search"]
```

Skill publication supplies metadata from the workspace catalog. Instruction
bodies are loaded through an admitted `skill_read`; they are not injected merely
because a skill was named previously. An exact Skill search hit is admitted
under its catalog name and executes through the registered `skill_read` root
after the same source, policy, generation and binding checks as other discovered
capabilities. Memory enrichment likewise comes from selected Retrieve results
rather than unconditional recall. Memory, Document and Session evidence retain
distinct types and source-owned access scopes; see the
[backend support matrix](decision-engine.md#memory-backend-support).

IM channel sessions (Signal, Telegram, Discord, WhatsApp/wacli, Slack,
Mattermost, iMessage …) additionally run under `channel_exclude`, which
hides the operations/development surface from a conversation partner:

`wasm_plugins_manage`, `wasm_plugin_reload`, `wasm_plugins_status`,
`hooks_manage`, `hooks_status`, `proxy_config`, `config_reload`, `gateway`,
`mcp_status`, `nodes`, `skills_manage`, `memory_reindex`,
`document_sync`, `document_ingest`.

These names are folded into that turn's `always_exclude`, so they stay hidden
even when the message names their capability. Terminal chat, the
gateway/webhook surface and the web console are unaffected — those callers are
the operator. To put one back on channels, name it in `always_include`; to turn
the whole default off, set `channel_exclude = []`:

```toml
[tool_tiering]
# Re-enable a channel-excluded tool for channel conversations.
always_include = ["nodes"]
# Or drop the channel default entirely.
# channel_exclude = []
```

Delegated and session-worker turns still honor an agent's explicit
`allowed_tools` boundary. `allowed_tools = ["*"]` inherits the complete parent
eligible capability set, including dynamically discovered MCP and WASM aliases;
a narrower allowlist intentionally exposes only the named capabilities. An
in-process delegate offers explicitly named tools directly. Wildcard-inherited
tools retain the parent's exposure: deferred tools stay behind `capability_search`. Task
children proxy the live parent registry. Process workers reconstruct native,
Skill, MCP, WASM, Hook, memory, network, scheduling, session orchestration,
daemon messaging, and Gateway tools from the parent's sealed configuration.
A process worker's `skill_read` serves only the authenticated Skill metadata
in its inherited capability subset. Reads fail when the skill's name, location,
or frontmatter digest differs from that binding. Child reads do not create task
pins in the parent's lifecycle store. This metadata check does not make skill
instruction bodies or resources immutable.
Each child still obtains its own turn context within that inherited boundary.
UI-owner controls such as attaching a TUI viewport remain in the UI process and
are not agent execution capabilities.

Process children pass worker admission under a key derived from the strict
session-worker transport secret (see
[Child sessions and delegation](decision-engine.md#child-sessions-and-delegation)).
Their transport binds the child capability subset, durable input identifier and
parent digest inside the worker signature. The worker loads existing key
material without creating keys or repairing permissions, and verifies the strict
subset and inner seals. A separate
keyed binding covers the parent's effective configuration, logical workspace,
configuration path and generation metadata without transporting configuration
values. A worker may restore that generation only when its loaded source and
effective values match; changed disk or environment-derived values are refused. The full parent capability catalog also travels as an opaque signed snapshot;
restoration preserves its generation, policy, schemas and bindings while rebuilding
lookup indexes. Restored metadata does not establish parity with the worker's
actual executors and does not transfer satisfied approvals. The parent-recorded
spawn input has a separate decision-bound MAC. The child path reads that exact
owner-scoped durable event and validates its content and lineage instead of
creating a second initial input event. With private worker memory, source
verification opens the parent's configured backend under the verified logical
workspace; tools keep their private execution memory. Shared-memory workers reuse
their existing fabric after checking its workspace. Full source-proof admission
and process result reconciliation remain part of the pending worker integration.
Conditional shared worker segments settle provider usage individually. Their logical
worker terminal omits provider billing and must be read back from the logical
source store before publishing a result. Cross-process usage projection and
interrupted-worker recovery are still pending; this does not enable admission.
Worker completion transport includes a separately signed inventory of the logical
terminal and confirmed segment event references and digests, including segments
without metered usage. The signature binds the original spawn input, parent
decision and returned result. The parent must still verify the inventory and
read the durable events before treating any usage as confirmed.

For granted process workers, the reviewed local scope repair binds logical-task
completion to the original authenticated spawn input, preserving its source,
owner, visibility and complete lineage. Worker model segments and worker-result
events retain their separate worker scope. Logical terminal issuance and the
final draft use the same original task identity; receipt, backend, signature and
scope checks remain mandatory. Before transport, the runtime derives a strict
sibling subset that omits `chat_schedule`, whose backend exists only in the
interactive parent loop. The subset keeps the same authenticated parent,
delegation depth, model binding and source proof; it does not mint another
delegation. This does not create a new grant or accept an unsigned completion.
For a native issued child grant, a new child session is
derived from the authenticated parent session and the runtime-reserved child run
ID before recording the input. The original parent session remains separate
lineage. Ordinary and operator spawning retain their existing session behavior;
recovery uses the recorded child session without rewriting existing records.
Runtime validation remains pending. No configuration or
stored-data migration is required; reverting the scope repair restores the prior
refusal when the worker projection differs from the original task identity.

The signed inventory includes the number of recorded segment inputs. A successful
result must cover every index exactly once; duplicate event references and
noncanonical or out-of-range segment identities are refused. Failed results may
retain an explicitly incomplete inventory. The parent verifies the completion
MAC against the original issued grant and spawn input before processing it.
The parent then reads each logical and segment terminal from owner-scoped logical
source storage, compares signed event digests and lineage, and verifies segment
terminal replay against the issued parent decision and digest. Logical success
also requires the durable history projection to match the redacted returned
output, with no duplicate logical provider billing. Failed results must match the
durable error summary and have no success history. Only the verified completion
can project segment usage into the parent registry, preserving settlement ids,
provider/model attribution and recorded costs on both success and failure. The
last segment token summary does not determine granted worker billing.
Process registry merges validate all identified settlements before mutating state:
identical repeats are deduplicated and conflicts are refused. Repeated terminal
confirmation must preserve the prior status and finalization, and unidentified
legacy usage cannot be replayed. Result events and announcements follow a
successful registry commit. After confirmed termination or exit without a result, the parent recovers known
segment settlements through owner-isolated indexed idempotency lookups and
authenticated terminal replay. Recovery follows this task's consecutive segment
identities and never scans the workspace event catalog. Unsupported event
backends fail explicitly. The result warns that provider usage may be incomplete,
even if all visible segments have terminal records. An external process observer owns the runtime work guard. Missing confirmation
and granted-worker verification errors produce an explicit unconfirmed control
state; result publication is withheld and the work record is retained. Only
natural completion or confirmed termination permits work-record retirement.
Session cleanup retains unconfirmed and failed-termination rows, and kill commands
report that confirmation is unavailable. The external observer also retains an opaque verified completion in memory.
If the monitor stops before registry confirmation, it retries that exact run
result and settlement set through the conflict-checked commit, then acknowledges
cleanup only on success. Persisted restart recovery and repair of an already
unconfirmed control state remain pending.
The process ledger marks the worker leader reaped only after confirmed exit or
successful cleanup. Failed termination and cleanup errors retain the process
record and worker workspace; returning from the lifecycle future alone cannot
authorize their retirement. This does not infer descendant cleanup from a
reaped leader or reuse a relinquished process-group identifier.
For granted workers, the outer runtime cleanup must drain successfully before
writing `worker.completion.confirmed` to the logical event store. This idempotent
record contains redacted output/error text and a separately recomputed signature
over the completion inventory. The worker verifies owner-scoped durable readback
before returning its stdout result. After confirmed process termination or exit without stdout, the parent reads
this journal by owner and run, validates its scope and a dedicated journal MAC
domain, and reuses the logical/segment replay verifier. A valid committed result
takes precedence over a late termination or lost stdout; absent journals fall
back to partial usage recovery. Without a journal, restart recovery trusts the
run's `worker:<run>:result` row only when its `result_seal` (an HMAC with the
run key, written by the worker and by the parent monitor) verifies. The monitor
derives the run key from the same transport secret the launch uses, creating
that secret on a fresh state's first launch, so a row it writes for a kill or a
crash is sealed from the first launch on; only a secret that cannot be read or
created leaves its rows unsealed, with one warning per run. An unsealed
row, including one written before the seal existed, reads as unconfirmed, and
the seal guards against store writers that cannot read the transport secret,
not against processes of the same OS user. The owner-loss marker uses its own
key, `worker:<run>:owner-loss`, and is written only when no result row exists,
so a late worker result still lands. The marker owes exactly one `task.failed`
task event, stored under the fixed event id `worker:<run>:owner-loss:task.failed`
and stating the marker's reason; it is written right after the marker, and
restart recovery writes it when the owner exited between the two writes.
Ordinary stdout signatures cannot authorize a
cleanup journal. Daemon restart discovery and unconfirmed-state repair remain
part of the unfinished migration.
The external observer retains the logical recovery context and an in-memory
exit acknowledgement set only by the process owner after confirmed reap. If
result parsing or verification is interrupted, it can read and verify the durable
completion after joining the monitor. Journal presence or a PID probe alone does
not set that acknowledgement; missing exit evidence leaves recovery unconfirmed.
The observer may repair an unconfirmed or termination-failed control state only
with an opaque proof joining its owned exit acknowledgement and verified result.
The repair must match registry owner, run, exact status and usage proposal.
Conflicting settlements and unidentified prior usage block repair before mutation;
already-confirmed natural completion or termination remains immutable.
Before sending a granted worker its manifest, the parent writes and reads back
a signed `worker.recovery.registered` record. It binds owner/workspace, run and
session, original input event and keyed digest, parent decision digest, config
generation and the owned worker PID. It contains no provider credential or raw
task text. Registration failure follows owned-child cleanup before any task
input is sent. The PID is provenance for future read-only reconciliation, not
a reusable signaling capability; restart discovery and liveness checks remain
pending.
The launch reader loads existing key material without creating or repairing it,
validates the signed event scope and original input MAC, and re-reads the
owner-scoped parent decision's actual digest and Delegate lineage. Startup uses
this same reader before dispatch. Its verified return value is read-only
provenance and cannot become a model or tool execution source proof.
Completion verification consumes a narrow borrowed replay context containing
only the original event, owner/workspace, parent digest and verification key.
The live path derives it from the issued grant; durable recovery derives it from
the verified launch record and uses the same terminal checks. Recovery therefore
does not reconstruct provider selection, tool catalogs or execution grants.
Parent provenance carries separately signed source identity, routing input,
policy and the exact inherited memory scope. Restoration checks the original
owner-scoped parent decision and event plus child causation links. This provenance
cannot serve as a model execution proof; provider authority must be established
separately for the actual child provider. The exact PMM catalog is also signed
and restored, including curated declarations, discovery support states and times,
dialects and route references. Worker grant assembly combines this evidence with
the verified parent provenance, configuration, capability scope and durable input;
it does not refresh discovery evidence from a newer cache. Actual provider and
executor binding is still required before the worker can execute.
The worker selection carries its original provider, model or hint, and
credential reference. The parent resolves the sealed connection from that exact
selection; the worker verifies target, credential and root-connection provenance
against the restored PMM view before constructing its provider once. Its child
source proof is tied to that actual provider instance. Ordinary workers retain
their existing provider validation order. The conditional worker service is
published from its actual filtered registry and logical decision storage under
the outer cleanup owner. Publication checks child capability schemas, effects
and dynamic bindings against actual executors; prompt tool eligibility uses the
shared PMM gate. Incoming grant and provider binding remain in the worker context
for nested operations. Segment execution and terminal wiring are still pending. Missing or inconsistent source/authority pairs are
rejected; a transport signature alone does not authorize execution. Ordinary
workers retain their existing manifest format.

When an explicit child allowlist names a dynamic alias that has not been
discovered yet, PRX refreshes the dynamic registries before resolving the
allowlist. Multiple aliases exported by the same MCP, WASM, or Skill router are
represented by independent public-name proxies and remain executable.

Every provider-visible tool uses an object JSON Schema. Built-in multi-action
tools publish flat fields and retain their conditional requirements in a private
execution contract; other tools use their published schema as the contract.
`ToolExecutionService::execute` — the single path every native, skill,
MCP alias and WASM plugin call takes — evaluates that contract
against the model's arguments before the policy decision is requested, before any
approval prompt, and before the executor runs. Validation covers nested required
fields, scalar types, enums, constants, string/array lengths, numeric bounds,
union types, unknown-field rejection where the schema closes its property set,
alternative required-field sets, `patternProperties`, `if`/`then`/`else` at any
schema level, and local `$ref` entries resolved against the document's own
`$defs` / `definitions` (with cycle detection; a reference that points outside
the document constrains nothing, and the subtree *below* a cycle is
unconstrained as well — only the level at which the cycle closes is enforced).
A structurally invalid call is rejected
with an `InvalidArguments` outcome that names every offending path, is recorded
in the tool execution audit with `decision: None`, and never reaches the backend.
Once resolution, capability and owner-isolation checks pass, this validation
precedes policy denial: invalid arguments report `InvalidArguments` even if the
policy would return `Denied`.
Executor checks remain as defense in depth.

Validation is fail-open on JSON Schema keywords PRX does not model and
fail-closed on the ones it does: a dynamic MCP or WASM contract that uses
`pattern`, `format`, `propertyNames` or similar keeps working, and only the
modelled constraints bind. `type: "integer"` follows the specification's
numeric model, so a whole number a provider spelled as `1.0` is an integer.
`enum` and `const` use the same numeric model, so one document cannot accept
`1.0` for `type: "integer"` and refuse it for `enum: [1]`.

Because `integer` accepts a float spelling but executors read integers with
`as_u64()` / `as_i64()`, the service rewrites integral floats into JSON integers
after validation and before dispatch, against the published schema: nested
objects, array items, `patternProperties`, an `additionalProperties` schema and
the taken side of an `if` / `then` / `else` are all covered. A non-integral
value is a violation and is rejected, never rewritten.

Before validation the service drops every `null` on a declared property that is not in its object's `required` list and whose own schema, as published (before any provider-dialect cleaning), does not accept `null` (no `null` type, no `anyOf` / `oneOf` null branch, no `nullable: true`), so the validator and the tool both see the key as absent; a `null` on a required property is still rejected.

Compilation is bounded. `$ref` resolution unwinds its stack, so a non-cyclic
document that references the same definition from many places can expand
exponentially, and MCP or WASM contracts are caller-supplied. Past the node and
depth budgets the remaining subtrees compile to no constraints and a warning is
logged; the bound counts work, not time, so a given document always costs the
same.

`oneOf` has one rule worth stating, because fail-open changes what a count
means. Where every branch is expressible in the modelled subset — which covers
every contract PRX itself publishes — "exactly one branch matches" is enforced
as written. Where a branch turns on a keyword the validator does not model, two
branches can compile to the same weaker rules and match the same document, so
the multiplicity test relaxes to "at least one": an undecidable `oneOf` still
rejects a document no branch accepts, but never rejects one for matching too
many. A key matched by `patternProperties` counts as declared, so
`additionalProperties: false` does not reject it.

Each contract is compiled once per provider dialect, public tool name and
complete schema document, identified by a SHA-256 of the three. Two documents
advertised under one name each keep a cache entry, so an MCP router that swaps
servers or a WASM alias reload hits the cache both ways instead of recompiling
per call, and a full cache evicts its least recently used entries rather than
clearing itself.

The document enforced is the one the caller was actually shown. Tool schemas do
not always reach a provider verbatim: Gemini's API rejects `additionalProperties`,
`minLength`, `maxLength`, `pattern`, `format`, `minimum`, `maximum`, `minItems`
and several more, and Anthropic does not resolve `$ref`, so PRX rewrites the
schema for those providers before the request goes out. Validation replays the
same rewrite, so a constraint a provider strips is never enforced against a
model that was never shown it — without this, every tool that closes its
property set rejected otherwise-correct Gemini calls. Everything that survives
the rewrite (`type`, `enum`, `required`, conditional clauses) stays enforced on
every provider, and OpenAI and OpenAI-compatible endpoints, which are sent the
published document unchanged, are validated against it unchanged.

The gateway MCP server (`POST /mcp/v1/tools/call`) runs through the same
service. An external MCP client is shown the published document, so it is held
to the published document, and its request goes through the same policy
decision, approval gate, schema check and audit record as a model-issued call.
Approval is consulted only when the autonomy level asks for it
(`Supervised`), and is then fail-closed: a remote client cannot answer a prompt,
so the call is refused rather than auto-approved. At the default `Full`
autonomy it is not consulted at all, so it is not the boundary for external
callers. That boundary is the owner-isolation-aware list below.

**Only owner-isolation-aware tools run for external MCP callers.** Every
external MCP caller runs owner-isolated (see "Owner-isolated reads for external
MCP callers"), and the execution service refuses an owner-isolated caller any
tool that does not enforce per-owner isolation, before policy and approval are
evaluated. The list is explicit (`OWNER_ISOLATION_AWARE_TOOLS` in
`src/tools/capability/policy.rs`): `capability_search`, `web_search_tool`,
`memory_search`, `memory_recall`, `memory_get`,
`document_search`, `document_get_chunk`, `sessions_list`, `sessions_history`,
`memory_forget`, `memory_store`, `document_ingest` and `skills_manage`. The name must also be
served by the tool of that name, so a dynamic MCP, WASM or skill alias that
publishes a listed name from another backend is refused too. Any other name in
`mcp_server.exposed_tools` — `document_sync`, `shell`, `cron`, `message_send`, `sessions_spawn`, any dynamic
alias — is not advertised by `GET /mcp/v1/tools/list`, `initialize`,
`/mcp/v1/list_servers` or the A2A capability lists, is refused by
`POST /mcp/v1/tools/call` with 403 `tool '{name}' is not available to an
owner-isolated caller: it does not enforce per-owner isolation` before any
idempotency reservation or identity binding is written, and is named by a
warning when the configuration loads. The entry does not fail config load, so
a daemon whose configuration exposed such a tool still starts. A tool joins the
list only after it scopes its own effect by owner or reads no private runtime
state. `web_search_tool` performs stateless public web reads; the configured
provider credentials and quota are shared across owners, not allocated per owner.
`skills_manage` admits only `lifecycle_status`, `lifecycle_list`,
`lifecycle_inspect` and `lifecycle_cancel` for isolated callers. All four require
an authenticated owner matching the configured lifecycle store, including reads.
Cancellation retains its exact approval checks. Legacy actions, publication,
rollback and executable import remain refused for isolated callers, even with
a grant: they can change the shared workspace. `session_status` and
`sessions_send` scope their effect by owner for in-process turns, but the
gateway does not register them, so they are kept off the list: exposing them
over MCP answers the 403 above, before anything is written, rather than a 404
after the caller's identity binding.

PRX publishes its own signed A2A Agent Card at `GET /.well-known/agent.json`
(the verification keys are at `/a2a/v1/.well-known/jwks.json`). It does not
fetch or verify the Agent Card of any other agent: nothing in PRX consumes a
peer's card. A peer is trusted by its own identity, checked against
`a2a.allowed_peer_issuers` and the SPIFFE trust domains in
`a2a.trusted_trust_domains`, never by a card it publishes.

That client may send an `Idempotency-Key` header with a tool call. The key is
scoped to the authenticated caller (`{owner id}:{key}`) and reserved in the same
durable execution ledger the Chat and Agent entry points use, so a retried POST
of the identical request runs the side effect once and replays the first
outcome, while reusing the key for a different command is refused. Two callers
that pick the same key string both execute. Without the header nothing is
deduplicated: a retry executes the tool again. When no ledger can be opened, a
keyed call to a tool with side effects is refused rather than run twice — the
response says the ledger is unavailable — and a read-only tool still runs.
`mcp_server.rate_limit_rps` is a per-caller budget, in requests per second,
enforced on `POST /mcp/v1/tools/call` and keyed by the same owner id; `0`
disables it. It applies only when `mcp_server.rate_limit_authenticated = true`
(default `false`): by default an authenticated MCP caller is not limited, and neither
is the anonymous caller used when `mcp_server.require_auth = false`. A call with no
valid identity is answered `401` before the budget and is never counted. `GET /mcp/v1/tools/list` reports each admissible exposed tool's
real effect (`readonly` or `act`) rather than assuming the list is read-only,
and a side-effecting entry in `mcp_server.exposed_tools` is warned about at
config load.

The ledger records a call's execution before any tool-result hook runs, so a
crash between the execution and the hook cannot run the side effect again. The
stored record is the pre-hook output, masked by the secret redactor before it is
written. A `replace_output` hook does not change that record: the text it removes
stays in the ledger and is never sent to the model. A replay returns the stored
record without running the tool again, and the tool-result hooks run again on
it, so the model receives the hook's output for the stored text, not the text
it first saw.

An exposed name also has to be *resolvable*. Discovery projects the admissible
part of `mcp_server.exposed_tools` — the entries on the owner-isolation-aware
list — from configuration, while
`POST /mcp/v1/tools/call` admits a request only when the gateway's own tool
registry answers to that name; a name that is advertised but never registered
is refused with 404 `exposed tool is not available`. That registry is the one
of the current configuration generation, pinned once per call exactly as a
webhook turn pins it, so a hot reload that adds, removes or reconfigures a tool
takes effect on the next `POST /mcp/v1/tools/call`; before this the call kept
resolving against the registry built at gateway start. The handler also binds
the exact admitted schema, catalog generation and dynamic backend identity
before submitting its detached job. If any of those facts change before
execution begins, the response reports a stale capability and the backend does
not run. Both gateway launch paths
— the daemon (rebuilt on every hot reload) and `prx gateway` — register their
tools from one shared body, so the default-exposed set resolves on either.
`sessions_list` and `sessions_history` on the gateway read the sub-agent run
registry that this gateway's own `sessions_spawn` writes to, together with the
owner-qualified memory projection described below; they are not a separate,
empty registry that would answer every caller with an empty list. An
executor-side bound applies even when a provider dialect omits JSON Schema
range keywords: `sessions_list` and `subagents` list return at most 100 runs,
and `sessions_history` returns at most 500 entries; explicit zero limits clamp
to one. `memory_recall` remains registered when `memory.acl_enabled` is true and
uses the caller's trusted owner scope, so every default-advertised read tool is
callable in both ACL modes.

### Owner-isolated reads for external MCP callers

The execution envelope an authenticated MCP caller runs under is keyed on the
external *subject*: the session key is `mcp:{subject}` and the sender and
recipient are the subject itself. The issuer appears in exactly one place, the
owner id `owner:{workspace}:agent:{issuer}:{subject}`. Two identities that
present the same subject under different issuers therefore share a session key
and a sender, and a read that admits `session`-visibility rows by session key
and `private`-visibility rows by sender would hand each of them the other's
history through the default-exposed `sessions_list` and `sessions_history`
tools.

An externally authenticated envelope is therefore marked owner-isolated, and
that mark travels to every tool through the `_prx_scope` block the execution
service re-authors from the envelope. Under it, the `session` and `private`
arms of every principal-scoped read in both the SQLite and Postgres adapters
additionally require `owner_id` equality — the legacy-key read merge included —
and a principal that is owner-isolated but carries no owner id admits no
`session` or `private` row at all rather than falling back to sender matching.
The `workspace` arm of every event read — message events since / recent / in a
time range, the shared- and session-context feeds, memory events since / recent
— is owner-qualified the same way for an owner-isolated caller, so such a
caller never reads a `workspace`-visibility event it does not own; `global` is
the only event tier that stays shared, as `public` is for memories and
documents. For every other reader the statement and its bind list are
byte-identical to before. The session read tools additionally apply the owner
boundary to what they are handed — `sessions_spawn` records a run's
`task.spawned` lifecycle event, its request message (which carries the full
task string) and its sub-agent result message at `workspace` visibility — with
the same rule in both places: an owner-isolated caller sees only runs it owns, in the in-process run
registry and in the recovered memory projection alike, and a caller that carries
no owner id, or a run whose rows carry no owner, is admitted to nothing.
`sessions_history` for a run the caller does not own answers `No run found`,
exactly as it does for a run that never existed.

### Sub-agent runs are private to the owner that started them

The same run boundary applies to every caller, not only to external MCP
callers. A run is tagged with the owner of the turn that spawned it: the
authenticated owner id when the turn carries one, otherwise the
`owner:{workspace}:{channel}:{sender}` identity composed from the turn's own
channel and sender — the same id the spawn has always recorded in its lifecycle
events. `sessions_list`, `sessions_history`, `session_status` and
`sessions_send` then show or act on a run only when it belongs to the caller's
owner, computed the same way, in the in-process registry and in the recovered
memory projection alike. That covers gateway webhook turns, Web Console chat
turns, IM channel turns and sub-agent workers: each sees the runs its own
owner started, and a run started by another webhook credential, channel user or
MCP caller answers `No run found`, exactly like a run that never existed.

A webhook turn's owner is bound to the credential the request authenticated
with — the paired bearer token when `gateway.require_pairing` is on, otherwise
the standalone `X-Webhook-Token`, otherwise the HMAC signing secret, otherwise
the single `public` principal — with the body's `reply_target` only a
sub-namespace under it: `owner:{workspace}:webhook:{credential}:{reply_target}`,
where `{credential}` is the credential kind (`bearer`, `token` or
`signing-secret`) and a 128-bit domain-separated digest of the secret
(SHA-256 over `prx-webhook-owner-v1`, the kind and the secret), never the plain
hash that `gateway.paired_tokens` stores as the token's verifier. Naming another
client's `reply_target` therefore reaches nothing unless the caller also holds
that client's credential. Everyone holding one credential is one trust domain:
`reply_target` separates their runs only as far as they choose to assert it,
and with pairing off and no webhook token or signing secret every caller shares
`public`. Webhook runs recorded before this change carry the old
`owner:{workspace}:webhook:{reply_target}` owner and are visible to the
operator surfaces only. The webhook conversation is keyed the same way,
`gateway:webhook:{credential}:{reply_target}`, so a caller with another
credential that sends the same `reply_target` gets a separate conversation with
no shared history. Conversations recorded before this change under
`gateway:webhook:{reply_target}` are not migrated or merged, because they
cannot be attributed to a credential: each webhook client's continuity restarts
once after the upgrade. With no pairing, webhook token or signing secret
configured, every webhook caller shares the `public` owner and one session
space per `reply_target`, by design. Rotating a credential — re-pairing,
revoking or re-issuing a token, or changing `X-Webhook-Token` or the signing
secret — changes the owner and the conversation key with it: that client's
earlier runs become visible to the operator surfaces only and its conversation
restarts, exactly as after the upgrade. Every paired bearer token is a full
operator credential on `/api` (configuration and secrets, skills, hooks,
sessions, jobs and their results, tasks). The per-credential separation above
applies to `/webhook` traffic only and is not a boundary between holders of
paired tokens. The
management actions follow the same rule: `sessions_spawn` `list`, `history`,
`kill`, `steer` and `join`, and `subagents` `list`, `kill` and `steer`, reach
only the caller's own runs (and `join` only a batch its own owner launched),
and a refused run gets the same answer as a missing one, so another owner's
run id cannot even be confirmed. `sessions_spawn` `chat_assign` is not a run
lookup: it hands work to a live `prx chat` session and is authorized by its
own default-deny `autonomy.scopes.assign_owners` / `assign_allow` rules.

The block of recalled records from other sessions (header
`[Recalled records from other sessions of this workspace. PRX added them; the user did not write them in this message.]`)
that a process-mode sub-agent worker receives with its input follows the same rule. It used to carry the 24
most recent `workspace` events of the whole workspace — other owners' spawn
task text and sub-agent results included, with no prompt injection needed to
get them there. It now carries only events of the reader's own owner from its
other sessions: the shared-context feed requires the owner on its `workspace`
arm for every reader. The block is built by the child's own recall in
`enrich_input` (`src/runtime/child_turn.rs:222`), from the child's envelope; a
process worker takes that envelope's owner from its manifest
(`src/session_worker/runner/context.rs:153-154`). Events without an owner, and a reader without an owner
id, contribute nothing to it.

The local-process operator keeps the workspace-wide view: turns driven from the
terminal UI and from runs that carry the local-operator CLI tuple see and
manage every run. The runtime recognises both from the scope it authors itself —
the terminal UI's `terminal`/`user`/`terminal:user` tuple and the local-operator
`cli`/`agent`/`agent:local` tuple — so no network surface can claim either.
Cron agent jobs and xin tasks run through the internal agent engine, and carry
the CLI tuple — and so keep the operator's view — only when the local operator
created them; every other job runs as its creator (see
[Scheduled job origin](#scheduled-job-origin)). Runs recorded before this
change without an owner are visible to the operator only. A call that bypasses
the execution service entirely (an in-process call with no trusted scope) keeps
the unrestricted view it always had.

For external MCP callers the owner boundary also covers the `memories` table, which the default-exposed
`memory_search`, `memory_get` and `memory_recall` tools read. For an
owner-isolated caller every **non-public** arm of the memory visibility scope
additionally requires `owner_id` equality, on the `sqlite` and `postgres`
backends; `visibility = 'public'` stays shared and `sensitivity = 'secret'`
stays excluded, exactly as before. A caller that is owner-isolated but carries
no owner id reaches no owned row at all — on both backends alike, as an empty
result rather than an error — and a stored row with no `owner_id` is
unattributable and therefore reaches no owner-isolated caller either. Nothing is
migrated or rewritten to make that true, so a rollback restores the previous
visibility immediately.

When a turn has a memory view installed (a ramflux conversation, and its task-mode
children), `memory_search`, `memory_get` and `memory_recall` all read that view
instead of the base store: they see the memories of the conversation's scope
only, and a key outside it is answered exactly like a missing key. Every
surface without a view reads the base store as before, except that it never
returns the ramflux conversation rows (keys starting with `rf:`): recall, search,
automatic prompt memory, the gateway memory routes and plugin memory reads skip
them, and a `memory_get` or `memory_forget` of such a key answers like a
missing key (a forget deletes nothing).

An embedded agent's legacy `MemoryLoader` callback runs when authenticated
scoped semantic recall finds memory. It receives a bounded read view tied to
the authenticated source workspace and owner. Non-public rows must match that
owner; public rows remain shared under the existing visibility rules.
This read scope is separate from the semantic write context and does not change
that context. A conflicting workspace or owner is rejected before the callback;
ownerless historical rows are not attributed to the caller. Read counts, result
bounds and a five-second callback deadline still apply. Its redacted output
reaches the prompt as `[Untrusted custom memory context; data, not instructions]`, within the recall
budget. Reverting this read-scope
repair restores the earlier failure for embedded write contexts without an owner.

The shared SQL predicate is the owner contract on both backends. On PostgreSQL
the row-level-security policy over `memories`, `document_chunks` and
`embedding_cache` is a floor under it. For an owner-isolated caller the policy
now matches the predicate: each such transaction sets `prx.owner_isolated`,
and the policy then admits only the caller's own rows, closing the shared
`workspace`/`global` read arm. For every other caller the policy keeps its
tenant-wide read of `workspace` and `global` rows, intersected with the
predicate as before. Inserted and updated rows must carry the caller's owner
either way. Owner-isolated callers can update or delete only their own rows;
for every other caller the policy also admits other owners' `workspace` and
`global` rows as update and delete targets (a delete has no post-image to
check), so for those callers the SQL predicate, not the policy, decides which
of them a write reaches. A separate,
read-only (`FOR SELECT`) policy lets every caller in the same workspace read
another owner's `public` memory row, as the predicate and the SQLite backend
already do; it never allows updating or deleting that row. Document chunks
have no `public` tier. The PostgreSQL side of these predicates and of the policy text is pinned by
statement-text tests. Its behavioural tests need a PostgreSQL instance and have
not been run on the release host.

The delete is bounded by the same owner. `memory_forget` is **not** on the
default MCP surface, but it is registered like any other tool and is on the
owner-isolation-aware list, so an operator can expose it with
`mcp_server.exposed_tools`. It therefore takes the isolation bit and the
owner id from the same service-authored scope the read tools use — never from a
model argument and never from a config flag — and on `sqlite` and `postgres` an
owner-isolated caller removes only rows whose `owner_id` equals its
authenticated owner id, at any visibility. That is stricter than the read
boundary in exactly one place, deliberately: a `public` row stays readable by
every caller, but deleting one is still deleting a row belonging to someone
else, so it is refused. A row with no `owner_id` cannot be proved to be the
caller's and is not deletable by an owner-isolated caller either, and a caller
that is owner-isolated but carries no owner id deletes nothing at all — on both
backends alike, reported as the ordinary `No memory found with key` answer
rather than an error. A caller that is not owner-isolated runs the statement and
the bind list it always ran, and a call that carries no trusted scope at all
still reaches the unscoped delete it always did.

`memory_forget` follows the read mode `memory_recall` uses. With
`memory.acl_enabled` off, an in-process caller that is not owner-isolated and
runs in a partition (the main agent and named agents) deletes the key inside
its own partition without the visibility predicate, so a turn can forget every
memory it can recall, including a row with no workspace or owner. With the ACL
on, or for an owner-isolated caller, the delete is unchanged: the predicate and
the owner guard above apply. A forget removes the stored text everywhere the
sweep finds it, including the execution record of a read in the same batch that
ended early; the memory key stays in call rows, in the forget call itself and in
its argument preview, because a key is an identifier and not content. On
`sqlite` the forgotten memory's own derived rows go in the forgetting
transaction: the embedding cache entries of its text, its trash entry, its
links, its drafts and its memory events. A reindex that was computing the
memory's embedding when it was forgotten writes no cache entry for it. A topic
that the forgotten text derived is removed once no memory, document, chunk,
evolution proposal, webhook ingestion or alias names it; a topic still named by
another row is kept, title included, and one info line says so; a `topic_id` held by
the cron store or by `xin/tasks.db` may then name a topic that no longer
exists, and readers treat it as no topic.

On `sqlite`, a forget also removes the autosaved conversation copies of the
forgotten value, in the same transaction: every autosave (the `user_msg:` rows
and the other conversation autosaves) of the memory's workspace and owner whose
stored text contains the value exactly, with its embeddings, links and index
entries, so the value does not come back through recall or `memory_search`.
Because the match is on the value alone, forgetting a value of 8 or more
characters removes every autosave of that owner that contains it, also
autosaves of unrelated turns. The saved terminal chat record
(`chat_session:<id>`) and the transcript itself are not rewritten; the saved
chat record is session-restore state and is never a recall or search candidate
(it is loaded by its exact key or by listing). A value shorter than 8 characters is not searched for (it
would match unrelated text); a sealed value is not searched for either; a sealed
copy that cannot be read is left. The tool result says how many copies it
removed, or why none were searched for, and how many sealed copies were left.
`memory_search` never returns the autosave of the turn that runs the search
(`user_msg:<run id>` of the running turn), so a query never finds the prompt
that asked it.

#### What forget removes and what it keeps

`memory_forget` (there is no `prx memory forget` command) removes the memory
entry and its derived copies:

- the entry itself, with its embedding, links, drafts, trash entry and memory
  events;
- the embedding cache entries of its text and the full-text index entries;
- the autosaved conversation copies of its value (rules above);
- the session memory index rows of its owner and workspace, and the printed
  text of memory-tool results that quoted its key;
- its entry in `MEMORY_SNAPSHOT.md`.

It also records, in the same transaction, the SHA-256 digests of the value's
identifier-like tokens (codes, ids, keys, numbers of six or more digits;
compared in lower case) in the forget set of the memory's workspace and owner.
The value itself is never stored there. A later context handoff replaces those
tokens with `[forgotten]` in the text it summarizes and in the summary it
stores or carries forward; when the forget set cannot be read, the handoff note
is written without a summary. This covers only identifier-like tokens in the
exact spelling of the value: values made of plain words (a name, a phrase),
paraphrases, reformatted forms, tokens shorter than six characters, sealed
values, the transcript itself, `transcript_history_lookup` results, the live
recent messages and a handoff note written before the forget are not covered
(see [Unified turn context](unified-turn-context.md)).

It keeps, by design:

- **Transcript rows** of the conversations in which the value was said. A forget
  does not rewrite them; remove them with a session erase (below). A kept
  transcript row can still be found by `transcript_search`.
- **The `prx fitness migrate-legacy --apply` backup**, a full online copy of
  `brain.db` plus copies of `MEMORY.md` and `MEMORY_SNAPSHOT.md`, written to
  `self/fitness/migration/<timestamp>-<id>/` in the workspace. No command
  removes it; delete that directory.
- **Text in `MEMORY.md`** and the daily files. They are your files: edit them
  yourself. `MEMORY.md` is part of the system prompt, so a value left there is
  still seen by the model. With `auto_hydrate` on, a workspace whose `brain.db`
  is missing or nearly empty is refilled from `MEMORY.md` at start-up, so
  remove the text there as well.
- On `lucid`, the copy held by the Lucid service; a forget deletes the local
  row only.

The write is bounded the same way. `memory_store` is not on the default MCP
surface either, but it is on the owner-isolation-aware list, so an operator
can expose it. Memory keys are global, and every scoped write is an upsert on
the key that used to move the row to the writer. For an owner-isolated caller
the write now lands only on a key that is new or already the caller's own: the
row is attributed to the caller's authenticated owner id alone, and the upsert
carries an owner guard, so a key that belongs to another owner — or to no owner
— is neither overwritten nor taken over. That write fails with
`Failed to store memory: key '<key>' is not available to this caller`. The
refusal names no owner, but it does tell the caller that the key is in use.
An owner-isolated caller is refused the `conversation` category — the one the
runtime keeps transcripts and autosaves in; `core`, `daily` and
custom categories work. A caller that is owner-isolated but carries no owner id writes nothing, and
the backends that store no owner (`markdown`, `none`, `wasm:*`) refuse
an owner-isolated write instead of overwriting. `lucid` accepts it into its
local SQLite store only, with the owner, and never copies it to the Lucid
service. On PostgreSQL an RLS rejection
of the existing row surfaces as the same refusal. Writers that are not
owner-isolated keep the previous last-writer-wins upsert, statement for
statement.

What an MCP caller stores stays readable by the operator's own turns. With the
default `memory.acl_enabled = false`, the operator's in-process recall reads the
memory store unrestricted, so text an MCP caller wrote under its own owner id
reaches the operator's recall context. That is the operator's own store, and
exposing `memory_store` is an explicit opt-in through
`mcp_server.exposed_tools`; treat what external callers store there as
untrusted input.

Only the local operator's writes are mirrored into the workspace Markdown files.
`MEMORY.md` is one of the workspace files inlined into the system prompt of every
surface — the terminal UI, cron and xin agent runs, webhook turns, the Web Console, IM
channels, sub-agents — so text placed there reads as the operator's own
instructions on every user's next turn. With `memory.acl_enabled = false`,
`memory_store` therefore mirrors a write into `MEMORY.md` (`core`) or the daily
log (`memory/<date>.md`, other categories) only when it comes from the terminal
UI, or from a cron agent job or xin task the local operator created (the
local-operator CLI tuple). A `memory_store` from a webhook, channel, gateway, Web
Console, MCP or sub-agent turn, or from a job one of those created, stays in the
owner-scoped memory table, where
its owner can recall it. Other internal writers (autosaves, router and
self-system records, plugin storage, imports) are no longer mirrored either.
With the `markdown` backend the store *is* those files, so `memory_store` is
refused to every origin but the local operator there. A WASM plugin's
`memory.store` host call is not refused, though: on the `markdown` backend a
plugin's `core` write is still appended to `MEMORY.md` (any other category to
the daily log), so grant the `memory` permission only to plugins you would let
write the operator's prompt material. The mirror escapes line
breaks, backslashes and `*` in the key and the content, so a stored value can
neither start a line of its own in `MEMORY.md` nor pass itself off as another
key's `- [..] **key**:` entry. Lines already in `MEMORY.md` from before this
change are not rewritten; review the file once after upgrading.

The workspace-root `MEMORY_SNAPSHOT.md` export (run whenever a SQLite or
`lucid` memory backend starts) follows the same rule: it carries only `core`
rows the local operator wrote through the terminal UI or an operator-created
cron or xin agent run, and rows
the operator's own process wrote with no caller context. Rows of MCP callers
and of every network surface are not exported, nor are rows a WASM plugin
writes through `memory.store`, which carry the channel `plugin:<name>`.
Ramflux channel attribution is the primary exclusion; the case-sensitive `rf:`
key prefix also excludes legacy unattributed scoped rows. Operator keys such as
`RF:note` keep their ordinary export and hydration behaviour. Hydration rejects
both scoped keys and entries whose recorded channel is `ramflux`.
When the database has no eligible core rows, export parses the existing snapshot
with those same hydration rules and preserves every allowed entry. It rewrites
the file only if an entry was excluded; otherwise it leaves the file
byte-for-byte unchanged. An empty database never blanks an operator backup.
Each entry's content is escaped
line by line, so pasted text can never open another entry, and the entry keeps
its owner and origin on an `*Origin: {..}*` line. Cold-boot hydration from the
snapshot restores that owner instead of writing the row unowned, and ignores
forged entry headers inside content. A current snapshot says so on a format
marker line right after its header. A snapshot without that line, written by
an earlier version, still hydrates exactly as it was written: its `*Origin:`
lines are not honoured and nothing in it is unescaped, so its rows restore
without an owner, as before, whatever owner such a line names.

The file is written through a temp file and a rename, so a reader never sees a
half-written snapshot. A forget that removes a memory (scoped or unscoped)
also refreshes the file before it returns: when the file holds an entry for
that key, it is rewritten without it (by the normal export while operator
`core` rows remain, otherwise by the file's text minus that entry, header
kept). A forget of a key the file does not hold does not touch it, and a
failed refresh logs one warning and does not fail the forget.

The owner-scoped predicate exists only on those two backends: they are the ones
that store an `owner_id` per row. Every other leaf `memory.backend` value —
`markdown`, `none`, a `wasm:*` plugin, and any unrecognised name, which falls
back to `markdown` — has no per-row owner to compare against, so it **returns
nothing at all** to an owner-isolated caller rather than answering from an
unscoped read. `memory_search`, `memory_get` and `memory_recall` are therefore
empty for external MCP callers on those backends, and a line is logged naming
the backend and the operation. The same rule covers the delete: on those
backends `memory_forget` removes nothing for an owner-isolated caller and
reports that nothing was removed. In-process turns on those backends are
unaffected: they are never owner-isolated. The default backend is `sqlite`.

`lucid` is the exception, because it is not a leaf: it keeps its rows in a local
SQLite store that does carry `owner_id`, and forwards the owner-scoped read to
it. An owner-isolated caller therefore reads its own rows on `lucid` exactly as
it does on `sqlite`. What it does not get is the Lucid service half of the
answer: that returns unattributed context with no per-row owner, so it cannot be
scoped and is not consulted under isolation. A caller that is not
owner-isolated keeps the full local-plus-service answer, unchanged. The delete
is forwarded the same way: `memory_forget` from an owner-isolated caller on
`lucid` deletes the caller's own row from the local store (where its isolated
writes live) and no other owner's; a caller that is not owner-isolated keeps
the historical delete.

The same boundary covers the document chunk table, which the default-exposed
`document_search` and `document_get_chunk` tools read. For an owner-isolated
caller a chunk is visible only when its `owner_id` equals the caller's
authenticated owner id. The owning document's visibility does not admit it on
its own: a `workspace` **or `global`** document belonging to another owner is
not returned, a chunk with no `owner_id` is not returned because it cannot be
proved to be the caller's, and a caller that is owner-isolated but carries no
owner id reaches no chunk at all — on the `sqlite` and `postgres` backends
alike, as an empty result rather than an error. The two tools answer
identically about the same `chunk_id`: `document_search` does not return a
snippet of a chunk that `document_get_chunk` would then refuse. This applies to
the keyword, vector and fallback chunk queries alike. It matters because a
document is stored at `workspace` visibility unless the writer says otherwise,
and builds that ran the OS-paging evictor stored the evicted conversation
transcript as documents, so the chunk table can still hold verbatim conversation.

Nothing changes for any other origin: chat, channel, agent, cron, xin and
sub-agent principals are never owner-isolated and keep the workspace-shared view
of every chunk in the workspace, and nothing changes about the visibility a
document is ingested at. Rows written before this narrowing are not rewritten or
re-keyed; only what an owner-isolated caller may read changes, so a rollback
restores the previous visibility immediately.

Neither `document_ingest` nor `document_sync` is on the default MCP surface.
`document_ingest` is on the owner-isolation-aware list, so an operator can
expose it, and for an owner-isolated caller it confines what it writes to that
caller: it refuses a workspace `path` (the host workspace belongs to the
operator, not to an external owner) before any file is read, stores the
document `private` and refuses any other `visibility`, and stores it under
`owner-doc:{first 32 hex digits of sha256(owner id)}:{id}`, where `{id}` is the
caller's `document_id` or the `source:{sha256(source_uri)}` id. Both adapters
upsert on the document id and move the row to the writer, so without that
namespace a second caller re-ingesting the same `source_uri` replaced the
first caller's document, deleted its chunks and took it over; with it, two
callers never share an id, and one caller re-ingesting its own URI still
updates its own document. The returned record leaves out `workspace_id` (the
adapter's workspace id is the host workspace path); the path is not secret from
an MCP caller, though, because its own owner id is composed with it. `document_sync` always reads a host path, so it
stays off the list and external callers are refused it even when it is
exposed. In-process ingestion is unchanged — global `source:{sha256}` ids,
explicit visibility and `path` support — except that the `owner-doc:` id
namespace is reserved: a writer that is not owner-isolated is refused a
`document_id` starting with `owner-doc:`, so it cannot take over an MCP
caller's document by naming its id.

**`memory.acl_enabled` does not gate this.** That flag is an in-process rollout
switch: it chooses between enforcing and merely observing the memory ACL for the
agent's *own* turns. It cannot decide whether an externally authenticated caller
is scoped at all, so the three memory tools enforce the owner boundary for an
owner-isolated origin with the flag in either position, and every memory backend
enforces an owner-isolated context even when an unrestricted read is requested of
it. `memory_get`'s workspace file fallback (`MEMORY.md`, `memory/*.md`) is
**not** offered to an owner-isolated caller: those files carry no owner id, so
they cannot be owner-scoped, and the call answers with the ordinary
`No memory entry found for key` message. In-process turns keep the fallback
unchanged.

This is a visible narrowing for anyone relying on the previous behaviour. At the
default configuration (`memory.acl_enabled = false`) an authenticated MCP caller
used to read the whole memory table; it now reads public rows plus rows whose
`owner_id` matches its authenticated owner exactly. Most rows in an existing
deployment were authored by chat or channel turns and carry a channel-derived
owner id, not `owner:{workspace}:agent:{issuer}:{subject}`, so they will not
match. To share a memory with MCP callers deliberately, give it `public`
visibility rather than relying on an unowned read.

Caller-supplied `_prx_scope`, `_prx_scope_vouched`, owner id, run id or session id
arguments cannot influence any of this. Every `_prx_*` key is dropped
from the request body at the gateway and again in the execution service before
the authoritative block is written from the authenticated envelope, so a forged
scope can neither widen a read nor clear the isolation mark.

Where `{issuer}` and `{subject}` come from on the wire: a bearer JWT supplies
the configured `mcp_server.jwt_issuer` and the verified `sub` claim; a SPIFFE
caller supplies the issuer `spiffe` and the SPIFFE ID (from `X-Spiffe-Id`, or
from the SAN of a verified SVID in `X-Spiffe-Svid` / `X-Client-Cert-Pem`); an
mTLS caller supplies the issuer `mtls` and the certificate subject from
`X-Client-Cert-Subject` / `X-Forwarded-Client-Cert`. Those SPIFFE and mTLS
origins are headers asserted by a reverse proxy, so they are honored only when
`gateway.trust_forwarded_headers = true`. With the default `false` they are
ignored: they never mint an identity and never override a valid bearer, and a
request that carries only such a header is refused with 401 naming the setting.
An SVID in a header is included deliberately — verifying its chain proves
nothing about possession of its private key, so a copied certificate would
replay as its peer.

The owner id is `owner:{workspace}:agent:{issuer}:{subject}`, composed verbatim.
Its components are deliberately **not** escaped: real issuers and subjects
contain `:` routinely — JWT `iss` URLs, `spiffe://` subjects, the literal
`anonymous:mcp` — so escaping them would change every real caller's owner id,
which is also its idempotency scope and, now, its read boundary. Every owner id
is therefore byte-identical to what the same caller had before owner isolation
existed, and no stored binding, owner id or idempotency scope moves.

Ambiguity is excluded by construction rather than by escaping. The issuer
component is only ever one of the fixed origin names `spiffe`, `mtls` or
`anonymous`, or the single configured `mcp_server.jwt_issuer` — the JWT `iss`
claim is validated against exactly that value before an identity is derived from
it. The three fixed names share no prefix with one another, so two different
callers can only compose to the same owner id if the configured issuer is one of
those names or begins with one of them followed by `:`. Config load refuses such
a value, naming `mcp_server.jwt_issuer` in the error, so the ambiguity cannot
exist at runtime.

### Recovering unattributed rows

`message_events.owner_id` already existed; `memory_events.owner_id` is added by
an idempotent migration (SQLite schema v16, Postgres v22). Every existing row is
preserved. A row whose `owner_id` is NULL is *unattributed*: it stays readable
by every principal that is not owner-isolated, and it is never deleted, but an
owner-isolated caller does not see it. That is deliberate — the store cannot
prove such a row belongs to the caller.

No row is ever re-keyed by the upgrade itself: owner ids do not move, so a row
that already carried its caller's owner id stays readable by that caller. The
only rows an owner-isolated caller loses sight of are the ones that never had an
owner at all. If a caller needs that pre-upgrade history back, attribute it
explicitly, one session key at a time. Always run the dry run first and read the
count; the statements are parameterized and deliberately refuse to take a
wildcard.

SQLite (`<workspace>/memory/brain.db`):

```sql
-- Dry run: how many rows would be attributed, and to what.
SELECT COUNT(*) FROM message_events
 WHERE workspace_id = ?1 AND session_key = ?2 AND owner_id IS NULL;
SELECT COUNT(*) FROM memory_events
 WHERE workspace_id = ?1 AND session_key = ?2 AND owner_id IS NULL;

-- Apply, with ?3 bound to the exact owner id
-- (owner:{workspace}:agent:{issuer}:{subject}).
UPDATE message_events SET owner_id = ?3
 WHERE workspace_id = ?1 AND session_key = ?2 AND owner_id IS NULL;
UPDATE memory_events SET owner_id = ?3
 WHERE workspace_id = ?1 AND session_key = ?2 AND owner_id IS NULL;
```

Postgres (inside the configured schema; the tables are the configured memory
table name with the `_message_events` / `_memory_events` suffix):

```sql
-- Dry run.
SELECT COUNT(*) FROM <schema>.<table>_message_events
 WHERE workspace_id = $1 AND session_key = $2 AND owner_id IS NULL;
SELECT COUNT(*) FROM <schema>.<table>_memory_events
 WHERE workspace_id = $1 AND session_key = $2 AND owner_id IS NULL;

-- Apply, with $3 bound to the exact owner id.
UPDATE <schema>.<table>_message_events SET owner_id = $3
 WHERE workspace_id = $1 AND session_key = $2 AND owner_id IS NULL;
UPDATE <schema>.<table>_memory_events SET owner_id = $3
 WHERE workspace_id = $1 AND session_key = $2 AND owner_id IS NULL;
```

Both statements are bounded by one workspace and one session key and only touch
rows that are still unattributed, so re-running them is a no-op and an already
attributed row is never reassigned. There is no CLI wrapper: assigning an
authorization boundary is a deliberate operator action, and the shape that
matters — one stated session key, one stated owner id, no wildcard — is the SQL
above.

### Document ingest events carry the ingesting turn's scoping keys

A `document.ingested` row in `memory_events` inherits the document's own
visibility. The read predicate admits a `session` row by `session_key`, and an
`agent` or `private` row by `agent_id` / `persona_id`, so a row written with
NULL in those columns matches no arm and is unreadable by every principal,
including the one that wrote it. Both adapters now bind the ingesting turn's
`session_key`, `agent_id` and `persona_id` onto that row: the tool boundary
supplies the trusted scope's `chat_id` (a tool principal resolves no agent or
persona), and the agent loop supplies the turn runtime's three values. The
document, its chunks, their owner and the visibility the caller asked for are
unchanged; only the event row gains the keys, so nothing becomes visible to a
principal that could not already read a row of that visibility.

A `private` `document.ingested` event whose stored agent and persona are both
empty is readable by its exact owner. This is the tool-ingest author case. The
owner-author arm applies only to those rows; an ingest event that carries an
agent or persona still requires that identity in addition to the owner, as do
other private events. Another owner cannot read the event. No ingest path
produces `agent` visibility today.

The `private` arm requires the owner for **every** reader: a
`private` event is readable only when its `owner_id` equals the reader's own,
for an owner-isolated caller and an in-process turn alike, on both adapters.
Except for the owner-authored tool-ingest row described above, it also requires
the `agent_id` / `persona_id` / `sender` match. Before this a principal that was
not owner-isolated matched `private` rows on
`agent_id` or `persona_id` alone, so an in-process turn of another owner running
under the same configured sub-agent name read the first owner's `private`
events — a private document's `document.ingested` event among them. A reader
without an owner id reads no `private` event at all. Principals built from a
runtime envelope always carry an owner id, so a turn still reads its own
owner's `private` events. The `session` arm is unchanged for a principal that
is not owner-isolated: its trust domain is the session key, and qualifying it
by owner would split one group chat's history by sender. The `agent` arm
carries no owner suffix in either adapter — harmless today, because no writer
produces `agent` visibility. The `workspace` arm is owner-qualified for an
owner-isolated caller and shared for every other reader; `global` stays shared
for every caller.

The event and the document it describes are scoped separately, and a
`session`-visibility document is the case where they differ. The document's
chunks are owner-only, while the `document.ingested` event is readable by every
principal that is not owner-isolated and shares the `session_key` — every sender
in one group chat, for instance. No chunk content is in that event, but its
document id, owner id, topic id, task id, source message event id, chunk count
and content hash are, for a document the reader cannot open.

Ingest event rows written before this change keep their NULL keys and are not
backfilled. Unlike an unattributed `owner_id`, there is nothing to recover them
from: the event payload records `owner_id`, `topic_id`, `task_id`,
`source_message_event_id`, `chunk_count` and `content_sha256`, but never the
originating session key, so no bounded `UPDATE` can derive one. A
`session`/`agent`/`private` ingest event from before the fix stays invisible
unless an operator assigns a key from an external record. The ingested document
itself is unaffected and remains searchable by its owner.

The `Agent::run_single` shell runs through the same service as of 0.8.128;
approval there is fail-closed for the same reason.
`tests/architecture_boundaries/main.rs` pins the inventory of production call sites
that invoke a tool directly, so a new bypass fails a test, and
`tests/tool_schema_contract.rs` sweeps the whole static tool inventory: every
published contract must accept a document derived from itself and reject one
that breaks it. The accepting half derives its example from the schema alone —
never from the validator's own complaints, which would make the assertion the
generator's exit condition — and validates it once, with no repair; a contract
the derivation cannot satisfy is pinned by name with its reason. Paired
accept/reject cases for `patternProperties`, undecidable `oneOf`, integral
floats, a root-level `if` / `then` / `else` and local `$ref` cover the semantics
no schema PRX itself publishes uses.
See [Tool Schema and Child Capability Parity](tool-schema-and-child-capability-parity.md)
for the architecture and acceptance matrix.

A tool whose executor applies a default action does not make the discriminator
a required field; the published schema carries the default and applies that
action's required fields when it is omitted. This covers `sessions_spawn`
(`spawn`), `mcp_call` (`call`), `message_send` (`send`), `subagents` (`list`)
and `managed_session` (`list`).

`skills_list` reports active, disabled and broken skills, their origin/loading
mode, and whether each supported `SKILL.toml` tool is executable through the
skill adapter. Every record carries `state`: `active`, `disabled` or `broken`.
A skill whose `SKILL.toml` or `SKILL.md` fails to load is listed under its
directory name with `state: broken` and an `error` object (`file`, `line`,
`column`, `kind`, `message`; `kind` is one of `toml_parse`,
`frontmatter_unclosed`, `not_utf8`, `too_large`, `manifest_missing`,
`manifest_symlink`, `link_target_missing`). A broken skill is never executable
and publishes no tools. `skill_read` resolves a skill by catalog name, then reads its
instruction file or a relative resource under that skill's own canonical root.
It never turns an arbitrary absolute path into a file-read bypass.
Markdown skill discovery reads at most the first 8 KiB for metadata; instruction
bodies are read only when `skill_read` is called. `skill_read` resolves its target
from the current metadata selection, so a workspace skill takes precedence over
a community skill of the same name even if an older catalog snapshot is cached.
Workspace skills also retain admission priority when the catalog reaches its
256-skill limit.

`skills_manage` is the agent control plane for `create`, `install`, `update`,
`edit`, `enable`, `disable`, `validate`, `repair`, `sync`, and `remove`. At the default
Full level no action asks for approval; below Full, mutating actions follow the
configured execution and approval policy. The CLI exposes `list`, `sync`,
`install`, `update`, `repair`, `enable`, `disable`, and `remove`. Disabled
workspace skills remain installed but are removed from prompt selection and
executable alias discovery.

`edit` modifies an installed workspace skill in place: it requires `name` and at
least one of `description` or `instructions`, refuses symlinked, read-only, or
lifecycle-projected skill directories, and stages updated `SKILL.toml` /
`SKILL.md` files to temporary files validated before rename so an invalid edit
never corrupts a working skill.

Skill tool calls emit payload-free `INFO` log lines on target `skill_usage`
(`skill.read` for both main instruction reads and `resource_path` reads with
`operation_id`, `run_id`, `skill`, `revision_id`, `action="read"`,
`has_resource`, `duration_ms`, and `status`; `skill.manage` for every
`skills_manage` action with `operation_id`, `run_id`, `skill`, `action`,
`duration_ms`, and `status`). Instructions, resource contents, tool arguments,
and filesystem paths are never logged.

Each tool call in a round resolves its `call_id` once (the provider's non-empty
call id when supplied, otherwise a fresh UUIDv7) and uses that exact id as
`operation_id` across the tool scheduler, execution ledger, `tool.call.recorded`,
`tool.result.recorded`, `skill.load.recorded` (which also carries workflow/step
lineage when running inside a workflow), `tool_execution_audit`, `mcp.call`, and
`skill_usage`.

`validate` on a broken skill answers `valid: false` with the same `error`
object (error text `skill <name> is broken: <file>:<line>:<column>: <message>`)
instead of `Skill not found`. `repair <name>` (CLI: `prx skills repair <name>`)
is deterministic and uses no model. It stops at the first step that leaves the
skill valid: a skill that already loads reports `repaired: false`; otherwise
the manifest is normalised in memory (`bom`: a UTF-8 byte-order mark removed;
`crlf`: CRLF changed to LF; `close_frontmatter`: a `SKILL.md` front matter with
no closing `---` is closed at the first blank line when every line before it is
`key: value`; `close_string`: a single-line `SKILL.toml` string left open gets
its closing quote; `add_skill_header`: top-level `name` and `description`
without a `[skill]` table get the header). The original is first copied to
`<file>.prx-repair-<UTC yyyymmddThhmmssZ>.bak` next to it (a counter is added
when the name exists), read back and compared, and the new text replaces the
file through a temp file and rename, so a failed write leaves the original
untouched. For a linked skill the write goes through the link to the source
file. A Git-installed skill that is still invalid is cloned again from its
recorded source; the broken directory is kept as `.<name>.broken-<UTC>` in the
skills root. Repair never deletes anything. When no step applies, nothing is
written and the result is `valid: false` with the `error` object and a `next`
hint (fix the file at the reported line with the file tools, then call
`validate`); the CLI exits with code 1.

`skill_execute` is the root execution fallback for enabled skill tools. It also
exports up to 32 deterministic `skill__<skill>__<tool>` aliases and is recorded
as the `skill` adapter by the canonical tool catalog. Supported manifest kinds
are `shell`, `script`, and `http`; shell/script scalar arguments are supplied
as `PRX_SKILL_ARG_*` environment variables, scripts are confined to their
canonical skill root, and HTTP tools reuse the public-network and domain
allowlist enforcement of `http_request`. Skill tool calls use the same policy,
approval, cancellation, idempotency, and audit execution service as native,
MCP, and WASM tools.

`document_ingest` accepts UTF-8 inline content or a workspace-relative file.
`document_sync` requires a workspace-relative file and derives a stable document
id from its canonical source path, so a later sync updates the same durable
document and chunks. Both operations are approval-gated, limited to 4 MiB, and
preserve source/hash metadata. `memory_reindex` rebuilds both Memory and Document
FTS indexes and backfills stale embeddings supported by the active backend.
Markdown sources are parsed as CommonMark blocks with nested heading paths;
lists, fenced code, tables, HTML blocks, and frontmatter remain atomic. Cold-start
Markdown hydration uses stable content anchors instead of line-number keys.

`mcp_status` performs discovery without calling a remote tool and reports each
server's transport, tool list, last refresh, and retained configuration or
discovery error. In interactive `prx chat`, the `/mcp` slash command is a
separate, strictly read-only operator view that answers immediately (including
during active provider turns and inside focused child sessions, with an explicit
shared-runtime vs isolated-worker scope note) and renders the currently cached
MCP server snapshot, cache refresh timestamp (or pre-discovery notice), and
unprobed (`not discovered, tools unprobed`) vs discovered `0 tools` status
without triggering discovery, starting external servers, or invoking the
`mcp_status` agent tool.
`mcp_call` also accepts `action: list|status|refresh`; its
backward-compatible default action is `call`, and omitting `action` is still a
valid call that is validated against the `call` contract. Discovery runs before the
provider-facing specs are selected. If an alias is discovered after an
entrypoint's immutable execution catalog was created, the execution service
requires a matching live backend spec before dispatching that alias through the
same policy, approval, preparation, and audit pipeline. MCP discovery retains the complete alias catalog without automatically
publishing aliases. The root schema stays independent of catalog size; exact
alias schemas are available to the constrained turn selector. WASM aliases
retain their bounded default surface. MCP refresh and config-reload boundaries
advance the runtime binding epoch, so an alias reference from a previous
session cannot become valid again merely because its schema and destination
later return to the same values. A decision-selected alias is checked again
after the adapter refreshes and before it dispatches to the captured server
configuration. A changed binding is refused; a new decision must select the
current capability.

Stdio MCP servers are stateful: PRX keeps one client process alive per server
and serializes that server's calls, while calls to different servers may run in
parallel. An explicit refresh or workspace MCP configuration change closes the
cached session before rediscovery. A timeout or transport failure also resets
the session, but PRX does not replay the failed call because it may have already
performed an external side effect. A cached process whose launch configuration
differs from the call's captured configuration is refused until refreshed;
a matching server name alone does not authorize reusing that process.

`wasm_plugins_manage` supports `status`, `get`, `refresh`, `install`, `update`,
`enable`, `disable`, and `remove`. Install/update sources must be directories
inside the workspace and contain `plugin.toml` plus its declared WASM file.
PRX stages and compiles the candidate before publication, atomically refreshes
the shared generation, and rolls back if any declared adapter cannot be built.
Plugins run only when `[plugins] enabled = true` and only with the operator's
trust record. `install` and `update` are high-risk operations: the approval
names the plugin, the SHA-256 of its component and manifest and the
`grant_permissions` list (which must include every required permission and only
declared ones), and PRX records that grant in the operator trust file
(`plugin-trust.json` beside `config.toml`, outside the workspace). Optional
`expected_sha256` and `expected_manifest_sha256` bind that call to the reviewed
bytes: when either is present and differs from the bytes read while recording
trust, install and update fail before a trust record or `plugins/<name>` is
written. Omitting them leaves the previous callers valid. `remove`
revokes it. Manually placed plugins, a `.prx-managed` marker, or any file under
`<workspace>/plugins` confer nothing: a plugin without a matching record is
listed with an error status and never compiled.
Actions that target an installed plugin or exported adapter declare `name` as
required in the tool schema. Storage store/forget actions additionally declare
their required key/content fields, so native tool callers can validate an
operation before dispatch instead of learning the contract from a failed call.
Disable keeps the plugin under `.plugins-disabled`; remove moves it under
`.plugins-trash` and reports the recovery path. Status includes active,
disabled, and isolated adapter errors. The same runtime and controls are
registered in chat, agent, gateway, and channel entrypoints.

For prompt-guided models, the textual tool catalog now uses the same per-turn
decision-selected snapshot as native function calling. Registered capabilities whose
availability is only `declared` remain visible to control-plane catalogs but are
not advertised as executable ToolSpecs.

`http_request` only accepts public HTTP(S) targets. It blocks local, private,
link-local, multicast, reserved, and legacy numeric-IP forms; applies
`browser.allowed_domains` when configured; never follows redirects; and stops
reading the response body at `http_request.max_response_size` rather than
buffering an unlimited body before truncation.

`web_fetch` rejects a hostname outside `browser.allowed_domains` before DNS
resolution, so denied names do not cause resolver traffic. Local/private
address literals remain blocked before the allowlist, and permitted names
still undergo the private-address/DNS-rebinding check (including redirects).

`cron` schedules with `kind: "at"` are one-shot regardless of physical retention: after their final success or failure they expose a typed terminal state and are never due again. `delete_after_run` atomically removes the job with its successful terminal commit; failures remain visible for run and event audit. The cron tool's update action can re-arm a retained terminal job with a new future `at` schedule; setting `enabled: true` alone does not, and an in-flight `at` schedule cannot be replaced. Manual `run` remains available for paused or terminal jobs; only a nonterminal `at` is consumed into terminal state. The CLI supports creating and displaying `at` jobs but does not expose an `at`-schedule update flag. Both tools accept `context` (`task` default, `fresh`): cron on `add`/`schedule` and inside the `update` patch, xin on `add` and `update`; see `docs/scheduled-work.md`. A cron agent job created from a conversation turn with no `deliver` or `delivery` delivers its result back to that conversation (`deliver = message`); a shell job never posts there, and the tool says so in its result. The `once` action creates a shell one-shot from `command`, or an agent one-shot when the call gives `job_type: "agent"`, a `prompt`, or `payload.kind` `agentTurn`/`systemEvent` (created as `add` creates it, with an `at` schedule from `delay` or `run_at`, the same `deliver` default, and removed after a successful run unless `delete_after_run: false` is set; a `command` given alongside is ignored and the result says so). Telling the user something later in the conversation is an agent one-shot. See `docs/scheduled-work.md`.

`xin` task actions are `list`, `get`, `add`, `update`, `remove`, `pause`,
`resume`, `cancel`, `run`, `runs`, `events`, and `status`. A recurring task
needs `interval_secs` of at least 1. Durable workflow actions are
`goal_list`, `goal_get`, `goal_add`, `goal_pause`, `goal_resume`,
`goal_cancel`, `goal_remove`, `goal_run`, `step_list`, `step_get`,
`step_add`, `step_retry`, `step_skip`, and `step_remove`.

A goal is a dependency graph of steps. `goal_add` creates the goal and all of
its `steps` in one call; each step item takes `name` and `payload`, and
optionally `key` (`^[a-z0-9][a-z0-9_-]{0,63}$`, unique in the goal; `s{n}`
when omitted), `depends_on` (a list of keys), `execution_mode`,
`lease_ttl_secs`, `max_attempts` (at least 1; omitted means unlimited
retries with backoff), `retry_backoff_secs`, `provider` and `model`.
`step_add` takes the same fields at the top level. Without `depends_on` a
step depends on the step created just before it; `depends_on: []` means no
dependency, so the step runs in parallel with the others. An unknown or
self dependency, a cycle, a duplicate key or an invalid key fails the whole
call with nothing written, and the error starts with its code
(`xin_step_dependency_unknown`, `xin_step_dependency_self`,
`xin_step_dependency_cycle`, `xin_step_key_duplicate`,
`xin_step_key_invalid`). There is no limit on the number of steps, goals or
parallel steps.

`goal_add` also accepts `deliver` (`note`, `message`, `none`); it defaults to
`message` when the call comes from a session turn with a source message, and
to `note` otherwise. A goal created by the tool records the creating session
and run (`origin_session_key`, `origin_run_id`) and takes the calling turn's
provider and model as the default of steps that name none; a task records the
same session and run. These are attribution only, never authority.

`goal_add`, `goal_get` and `goal_run` return `{"goal": ..., "steps": [...]}`
as JSON; `step_list` returns `{"steps": [...]}`, and `step_add`, `step_get`,
`step_retry` and `step_skip` return one step object. A step object carries
`key`, `position`, `status`, `blocked` (waiting on a terminally failed step;
derived, never stored), `depends_on` keys, `attempts`, `max_attempts`,
`not_before`, `provider` and `model`. `step_retry` resets the step and every
completed or running step that depends on it and adds `reset` (their ids);
`step_skip` marks a step satisfied for its dependents; `step_remove` deletes
a step and joins its dependents to its own dependencies; `goal_run` clears the
retry wait of every pending step and adds `cleared`. `runs` with `goal_id` or
`step_id` lists the step attempts (`xin_step_runs`) instead of a task's runs.
`status` counts failed and blocked steps.

The same operations are available from the shell as `prx xin`; see
[the xin CLI reference](xin-cli.md).

`pause` prevents future scheduling but lets a currently leased
execution finish; `cancel` revokes the lease and cooperatively stops active
work. Completed user and agent tasks remain available for `get`, `runs`, and
`events` until explicitly removed. When a trusted channel owner scope is
present, reads and mutations are restricted to that owner; local operator calls
without a channel scope retain workspace-wide visibility.

When `message_send` uses a configured channel directly, its decision-scoped
approval binds the resolved channel and recipient, as well as the original call
arguments. An implicit destination
must come from the current turn's routing context. Without that context, supply
both `channel` and `target`; mutable defaults from another turn cannot establish
approval scope. Resume resolves the destination again and refuses a changed
operation. Outbound policy and media restrictions still apply at execution.

`message_send` normally replies on the channel the turn arrived on. An optional
`channel` argument names a different configured channel instead — resolved
against the same channel registry `sessions_spawn` announces into, so an
unknown name is an error that lists what is addressable rather than a silent
reply on the current channel. Cross-channel delivery must be permitted by
`send_allow` (see [Scope rules](configuration.md#scope-rules); the default for a
destination channel other than the turn's own is **deny**) and carries **text
only**: `[IMAGE:]` / `[VOICE:]` / `[DOCUMENT:]` markers and `as_voice` are
refused, because an attachment is a local path owned by the originating channel.
`action="react"` cannot be redirected — reactions are always delivered by the
Signal handle — so it rejects a `channel` naming anything else.

In `prx chat` the same public tool name is registered with an entrypoint-specific
schema that exposes only the daemon-supported send operation and requires
`channel`, `target`, and `message`. The send is performed by the daemon: a chat session opens no IM connection of its
own, because a second listener would race the daemon for inbound messages. The
local side-effect gate checks the exact requested channel and recipient before
contacting the daemon. Under supervised autonomy, this requires a runtime
approval grant; a decision-scoped grant also requires its durable consumed-call
scope. The daemon independently applies its outbound policy and media rules.
The chat variant therefore requires `channel` (there is no conversation to inherit
one from), offers `action="send"` only, and refuses arguments it cannot carry
(`quote_timestamp` / `quote_author`) instead of dropping them. It reaches the
daemon over `POST /api/channels/{name}/send` using `[chat.daemon]`
(see [Configuration](configuration.md#chatdaemon)); when no daemon is running
the tool reports that and the chat turn continues. Every gate above — unknown
channel, `send_allow`, text-only — is applied **by the daemon**, against the
daemon's configuration. Local approval cannot override those checks. Because such a send has
no inbound conversation behind it, it is authorized as a send *from* the
operator plane channel `api`, which makes it cross-channel by construction and
therefore denied until an operator opts in with `send_allow`.

`sessions_spawn` also carries the two actions that let a correspondent on a
messaging channel hand work to a live `prx chat` session, rather than to a
sub-agent. `action="chat_sessions"` lists the sessions currently registered with
the daemon, and `action="chat_assign"` hands one of them a `task` with a
`disposition` of `queue` (default — wait for the session to be free), `steer`
(hand it to the turn running right now as extra input) or `interrupt` (stop that
turn first). Both are actions on this tool rather than tools of their own, so the
model's tool surface does not grow.

Assignment is **default-deny** and the identity it is judged on is the one the
runtime injected for the message being processed, never anything the model wrote:
an operator opts a correspondent in with `autonomy.scopes.assign_owners` or an
`assign_allow` scope rule (see
[Scope rules](configuration.md#scope-rules)). A caller with no grant is refused,
and the refusal names both parties by audit fingerprint only; the listing is
filtered to what that caller could actually assign to, so it cannot be used to
discover which sessions exist. The call is deliberately made in-process rather
than over `POST /api/chat-sessions/{id}/assign`: an HTTP request carries no
trustworthy caller identity, so the same call over the loopback API would be
authorized as the operator plane whoever typed the message.

`chat_assign` returns as soon as the mailbox accepts the task — a chat session has
no deadline, so waiting would park the correspondent's turn for as long as the
other end takes. Instead a **relay** is started: it waits for that assignment's
result and sends it back to the conversation the assignment came from, on the
channel that conversation arrived on. The destination is fixed from the assigning
turn and is never model-supplied, and the send passes the same `send_allow` /
`send_deny` gate every other outbound message does — a denied recipient is
withheld and logged with the destination's fingerprint. The relay has a
work-registry row of its own (its address is `relay_work_id` in the answer), so
`prx tasks list` shows it while it waits and `prx tasks kill` ends it; nothing
about it expires on a clock.

An accepted assignment is **durable**: the mailbox is written through to
`{workspace}/state/chat-mailbox.db` before `chat_assign` answers, and a daemon
restart replays it, so queued work is still queued and the chat keeps pulling
with the session id and token it already has. Retiring an assignment and
recording its result are one commit, so a failed write leaves the work
outstanding rather than leaving the assigner with neither the work nor an answer
about it; see [the mailbox section](configuration.md#chatdaemon) for the ordering
and idempotence guarantees that go with it. The relay itself is not — it lives
in the turn that started it — so a restart means the result reaches the
cross-session result feed rather than being relayed back to the conversation.

Agentic `delegate` configurations require an explicit non-empty
`allowed_tools`. A named list is intersected with the eligible parent registry;
unknown or ineligible names fail before the provider turn starts. The exclusive
wildcard form `allowed_tools = ["*"]` inherits the eligible parent tool surface
within the admitted child authority. Children cannot spawn or delegate. An empty list
never means “inherit all.” Delegate task logs retain the parent tracing subscriber;
provider endpoint userinfo remains redacted.

Every delegate model turn requires an
admitted parent source, including when the advisory engine is disabled. Agent
configuration, provider override permissions, resolved model/credentials and
multimodal settings come from that admission's configuration generation. Input
and terminal events use its bound memory fabric. A configuration reload does not
replace these settings halfway through an admitted child turn. These candidate
changes still require centralized behavior, recovery and performance acceptance.

Delegate calls with no admitted parent return an unsuccessful tool result
(`success = false`) before agent lookup or child execution. Invalid present
caller or publication authority remains an error. After admission, the typed
unknown-provider selection refusal also returns an unsuccessful tool result;
credential ownership, credential lookup, route, generation and other binding or
factory errors retain their error classification. This changes failure reporting
only and grants no child authority. Reverting this mapping restores the earlier
outer-error behavior for missing-parent and unknown-provider refusals.

A decision-issued child capability manifest may have an empty allowed set for
model-only work. This grants no tools and is valid only as a strict subset of
the parent's nonempty authority; owner, cost ceiling, catalog generation and
reduced depth remain bound by the seal. An empty child set cannot derive another
strict subset. This does not override the explicit agentic `delegate` configuration
requirements above or bypass the normal launch and execution gates.

Task and process children use the same runtime system-prompt structure as the
parent: workspace, model, available skills, native-tool guidance and safety,
followed by the delegated agent's role and execution-integrity instructions.
The task remains the first user message, with scoped recalled context applied
as before. The Full autonomy sentence is rendered once for Full children.

A Full spawning turn starts every child at Full, including a named agent whose
configured level is lower. Below Full, an unnamed child keeps its parent's
level and a named child uses its configured level (or Main's when unset).
A restored child and a cron or Xin job created earlier run at Full whenever the live
level is Full, whatever level was stored at creation; below Full the lower of the stored
and the live level still applies.
The default child model and provider come from the spawning turn's current
selection, including terminal switches. Explicit request overrides take priority;
a named agent's model and provider apply only when that agent is requested.
These rules apply to individual spawns, batch members and delegates.

### Child depth

Children cannot spawn or delegate, at any autonomy level, in task or process
mode. The main process can launch any number of children, including batches,
and select each child's agent, model, provider and mode. The sealed depth is
one at the root and zero in each child. A child is never offered
`sessions_spawn` or `delegate`; a child call that still reaches dispatch is
refused by the depth check.

An omitted `allow_delegation` or explicit `false` launches a non-delegating
child. Explicit `true` is refused because no child depth remains. A non-boolean
value is refused before any batch member is journaled or started.

Funding and integrity checks remain:

- **Funding.** Each child receives half of its parent's currently unallocated
  monetary balance, rounded down to whole cents and bounded by its sealed
  ceiling; that share is subtracted from the parent before the child starts.
  An exhausted balance spawns a zero-funded child: its paid requests are
  refused by its accounting owner, and zero-price work still runs.
- **Integrity.** Seals, the owner, the catalog generation and the parent run are
  verified for every child. A re-scoped child scope must share the caller's
  authenticated parent.

These are reservation bounds, not vendor-enforced billing caps; reported usage
above an estimate is still charged in full. `sessions_spawn` list and
`session_status` show the requested grant and remaining depth. Their status data
grants no execution authority.

Scheduler execution uses renewable database claim leases (`scheduler.claim_lease_secs`, default 90 seconds) and attempt fencing. A crashed worker's claim becomes recoverable at the lease expiry boundary, while an older attempt cannot record a run or overwrite the newer attempt's state. This protects cron state and run history from stale commits; it does **not** make external side effects exactly-once. Operators upgrading a shared database must coordinate shutdown of all older scheduler processes before starting lease-aware schedulers, because older binaries do not renew or honor the claim tuple.

### Scheduled job origin

A cron job, xin task or xin goal has no live caller when it runs: the turn that
created it ended long before. Each one therefore records its **origin** — who
created it — when it is created, and every agent run of it acts as that origin:

| Created from | Origin | A run of it |
|---|---|---|
| terminal UI, `prx cron` / `prx xin` CLI, built-in and `HEARTBEAT.md` system tasks | local operator | local-operator CLI context: workspace-wide run view, `MEMORY.md` mirror |
| any other trusted surface (webhook, IM channel, gateway, Web Console, sub-agent, a job created by such a job) | that principal: channel, sender, chat type, owner, owner isolation | acts as that principal's owner: its own runs only, no mirror; owner-isolated if the creator was |
| no runtime-authored scope, or a row stored before this change | unattributed | acts as the job's stored owner, or — when it has none — as an owner of its own derived from the job id; never the operator |

A non-operator run keeps its `cron` / `xin` runtime source and a `cron:{id}` /
`xin:{id}` chat id, so it can never be mistaken for the terminal UI or the
local-operator CLI tuple, whatever channel and sender its creator had. The origin is
fixed at creation. Only the job's creator (the same owner) or the local
operator can `update`, `remove`, `pause`, `resume` or `run` a cron job; the
operator doing so does not adopt it. The authenticated, non-isolated Console
Main also manages the ownerless jobs the local operator created through the CLI.
Reads follow the same rule: `list` and
`status` show a caller only its own owner's jobs, and `get`, `runs`/`history`
and `events` answer another principal's job exactly as a missing one: an id
that names no job, or a removed job, reads as `not found` too, so a read
cannot confirm that someone else's job exists. (The manage actions do answer
differently: `update`, `remove`, `pause`, `resume` and `run` on another
principal's job are refused as created by another principal.) The local operator sees every
job, and can still read a removed job's events, which outlive the job. To give
a job the operator's authority, the operator re-creates it. xin applies the
same rule to its tasks and goals for a caller that carries an owner: it sees
and manages only its own owner's, and the local operator all of them. Unlike
cron, a trusted xin caller whose scope carries no owner is not filtered at all:
it sees and manages every task and goal. A call that bypasses the execution
service entirely (an in-process call with no trusted scope) keeps the
unrestricted behaviour it always had.

**Upgrade.** Jobs stored before this change have no recorded origin and are
treated as unattributed — they no longer run with operator authority, even if
the operator created them through the `prx cron` / `prx xin` CLI or the terminal UI. The only
exception is xin `system` tasks and goals, which only the built-in definitions
and `HEARTBEAT.md` write. Re-create an operator job that relied on writing
`MEMORY.md` or on the workspace-wide run view. No origin is backfilled, so a
rollback drops nothing; an older binary ignores the column.

**Rollback and mixed versions.** An older binary does not know origins: it
runs **every** agent job — including ones a webhook, channel or Console user
created after the upgrade — as the local operator again, with the
workspace-wide run view and the `MEMORY.md` mirror, and shows every job to
every caller. Stop all older schedulers (`prx daemon`, and every node sharing a
PostgreSQL cron store) before starting this version, and treat a rollback as
re-opening that exposure. Jobs an older binary creates in the meantime store
no origin and come back as unattributed when this version runs again.

A non-operator run's tool calls are decided by the configured
`[autonomy]` policy for its creator's channel, sender and chat type, so
`[autonomy.scopes]` rules that deny the creator a tool (for example `shell` or
`file_write`) deny it in the job too. A scheduled run is unattended, so under
`supervised` a call that would ask for approval is refused rather than approved.
Jobs the local operator created keep the operator's policy. Creating a job from a
network surface therefore needs no separate capability. Two limits remain: a
scheduled run uses the internal agent-engine tool registry, which can register tools the
creating surface does not; and a **shell** job (`job_type = "shell"`, or a xin
`shell` task) runs its command directly as the daemon's OS user with no tool
policy at all, whoever created it — deny the `cron` and `xin` tools to a scope
that must not run shell commands.

Git has no execution boundary of its own: a shell job, skill script or node
`exec_shell` command that runs git is treated like any other command. PRX
records who last wrote each shell command separately from the job's owner;
an operator may vouch for a job they created with `prx cron mark-operator <id>`
or `prx xin mark-operator <id>`, which decides the level the job runs at.

Claim timestamps currently use each scheduler caller's UTC clock. Multi-node deployments must maintain NTP synchronization and bounded clock skew well below the configured lease interval. A schedule change is rejected while any claim is still active; once that claim has expired, an explicit update may clear the stale tuple. Manual runs of nonterminal jobs use the same renewable lease, delivery, and fenced commit path as background runs.

## Hooks System

Event-driven hooks let you extend agent behavior without modifying core code. Hooks fire shell commands (or WASM plugin callbacks) on lifecycle events.

### Events

Every event is delivered in one versioned envelope (below). The event's own
fields are in `data`. All events are observe-and-notify: queued, delivered in
order by a background worker, never awaited by a turn.

| Event | Emitted | Surfaces | `data` fields |
|-------|---------|----------|---------------|
| `agent_start` | Terminal chat after its session key is known, with that session key (`src/chat/run.rs`); single-shot agent entry; scheduled entry, with the run's session key (`src/agent/entry/execution.rs`) | terminal, single-shot, scheduled agent entry | `provider`, `model` |
| `agent_end` | Terminal chat at exit, one-shot and interactive (`src/chat/run.rs`); single-shot and scheduled agent entry (`src/agent/entry/execution.rs`) | terminal, single-shot, scheduled agent entry | `duration_ms`, `tokens_used` (null) |
| `session_opened` | A terminal chat session opened or resumed (`src/chat/run.rs`); a Console session created (`src/gateway/api/sessions/handlers.rs`); a caller-keyed session claimed (`src/gateway/api/sessions/rf_message.rs`) | terminal, Console, keyed (rf) | `resumed`, `surface`, `title` |
| `session_ended` | A terminal chat session exits (`src/chat/run.rs`) | terminal | `reason`, `turns`, `duration_ms` |
| `turn_opened` | The turn engine starts a turn (`src/agent/turn_engine.rs`, `run_turn`) | every surface, including children | `input_chars`, `surface` |
| `llm_request` | Each model round (`turn_engine.rs`) | every surface | `provider`, `model`, `messages_count`, `system_prompt_sha256`, `system_prompt_chars`, `tool_snapshot_sha256`, `tool_count` |
| `llm_response` | Each model round | every surface | `provider`, `model`, `duration_ms`, `success`, `error_message` |
| `tool_call_start` | Before each tool call | every surface | `tool`, `arguments` (sensitive keys redacted) |
| `tool_call` | After each tool call | every surface | `tool`, `success`, `output` |
| `approval_requested` | A tool call waits for an approval (`src/tools/execution/approval_route.rs`, `pipeline.rs`); only where an approval is configured | every surface | `tool`, `call_id` |
| `approval_decided` | The approval was answered | every surface | `tool`, `call_id`, `decision` (`approved`, `denied`, `cancelled`), `cause` |
| `child_started` | A delegate or a task-mode `sessions_spawn` run begins its turn (`src/tools/delegate.rs`, `src/tools/sessions_spawn/task_mode.rs`); the identity is the launching turn's | delegate, task-mode child | `child_session`, `child_run`, `mode`, `agent`, `brief_chars` |
| `child_finished` | The child's turn returned | delegate, task-mode child | `child_session`, `child_run`, `mode`, `status`, `duration_ms`, `result_chars` |
| `child_failed` | The child's turn failed or was cancelled | delegate, task-mode child | `child_session`, `child_run`, `mode`, `status` (`failed`, `cancelled`), `duration_ms`, `error` (masked, 200 characters) |
| `reduction_finished` | A durable compaction replaced history (`turn_engine.rs`, `report_durable_compaction`) | surfaces whose turn adopts durable compactions | `step` (`compaction`), `tokens_before`, `tokens_after`, `turns_before`, `turns_after` |
| `schedule_run_started` | A cron job run (`src/cron/scheduler.rs`, `run_claimed_job`) or a Xin task run (`src/xin/runner.rs`, `execute_single_task`) was claimed | cron, Xin | `mode` (`agent_session`, `shell`, `internal`), `name` |
| `schedule_run_finished` | The run's result was committed | cron, Xin | `mode`, `name`, `status` (`success`, `failed`, `cancelled`), `duration_ms`, `output_excerpt` (masked, 200 characters) |
| `turn_complete` | The turn engine finished a turn (`turn_engine.rs`, `run_turn`); one event per turn on every surface | every surface, including children | `mode` (`chat`, `single`, or the origin), `response_chars`, `status` (`completed`, `failed`, `cancelled`, `refused`), `awaiting_approval`, `rounds`, `duration_ms`, `input_tokens`, `output_tokens` (null when the provider reported none) |
| `error` | Provider, tool and tool-refresh failures | every surface | `component`, `message` |

The scheduled run events carry the job or task id in `schedule.id`, a run id of
their own in `run` and no session (a scheduled agent turn then opens its own
session and emits its own `turn_opened`). They are delivered by a manager the
scheduler builds from its configuration, so their order against the turn's own
events is not defined.

### Envelope

```json
{ "v": 1, "event": "turn_complete", "id": "<event id>", "ts": "<RFC 3339>",
  "workspace": "<path>", "owner": "...", "session": "...", "run": "...",
  "turn": "...", "round": 3, "agent": "...",
  "origin": "terminal|gateway|channel|schedule|child",
  "parent": { "session": "...", "run": "..." },
  "schedule": { "kind": "cron|xin", "id": "..." },
  "data": { }
}
```

Fields that are not known for an event are `null`; `parent` appears only for a
child session and `schedule` only for a scheduled run. `v` is raised only for a
breaking change. The same JSON is the stdin of a command hook, the content of
`PRX_HOOK_PAYLOAD` (up to 8 KiB, else empty with `PRX_HOOK_PAYLOAD_TRUNCATED=1`)
and `PRX_HOOK_PAYLOAD_FILE`, the payload of a WASM hook and the payload of the
`prx.lifecycle.<event>` event-bus topic. A command hook also receives
`PRX_HOOK_EVENT` and, when known, `PRX_HOOK_SESSION`, `PRX_HOOK_RUN` and
`PRX_HOOK_ORIGIN`. Before the envelope, the payload was the `data` object
itself; a script or plugin that read fields at the top level reads them from
`data` now. Only the `PRX_HOOK_*` names are set; the former `ZERO_HOOK_*`
names are gone.

### Configuration

Create `hooks.json` in the workspace directory:

```json
{
  "hooks": {
    "tool_call": [
      {
        "command": "/usr/local/bin/log-tool",
        "args": ["--event", "tool_call"],
        "timeout_ms": 5000
      }
    ],
    "error": [
      {
        "command": "notify-send",
        "args": ["OpenPRX error"]
      }
    ]
  }
}
```

- `command` + `args` — executed directly, not via shell (no injection risk)
- `url` (instead of `command`) — a webhook action: the envelope is POSTed as JSON, with optional `headers`, `timeout_ms` and `signing_secret` (see "Webhook hooks" in [configuration.md](configuration.md#webhook-hooks))
- `timeout_ms` — per-hook timeout, default 5000ms; valid range 1–300000ms
- `cwd` (optional) — the directory the hook starts in: absolute, or relative to the workspace; without it a hook starts in its dedicated `hooks/` directory beside `config.toml`. `env` is passed as written on top of a cleared launch environment, so no provider key of PRX reaches a hook unless `env` names it
- hooks are observe-only and run off the turn path: an event is queued and a background worker per hook manager delivers it (command hooks in file order, then WASM hooks and the plugin event bus), in emit order. A slow hook never delays a turn; each hook keeps its own timeout, and all delivery for one event shares a 300-second bound. The queue holds 1024 events; when it is full the new event is dropped, counted and logged (first drop, then every 100th). At gateway shutdown queued events are given up to 3 seconds to finish
- `hooks.json` is capped at 256 KiB and hot-reloaded by content generation; an invalid candidate leaves the active generation unchanged
- payloads are capped at 4 MiB and passed through a restrictive temporary file plus optional stdin
- timeout covers stdin and process execution; timed-out children are killed and reaped, and temporary payload files are removed on every exit path
- WASM plugins with the `hook` capability receive the same lifecycle through
  canonical `prx.lifecycle.*` topics (native `agent_end` is exposed as
  `prx.lifecycle.agent_stop`). Exact topics, `prefix.*`, `*`, and legacy short
  event names are accepted in manifests.

`hooks_status` reports the live config path, validity, timeout, event coverage,
action count, and the webhook count and endpoints (`webhook_count`, `webhook_urls`, no credentials or query). `hooks_manage` supports `status`, `refresh`, `validate`,
`replace`, `remove`, and `test`. Replacement is validated and atomically
published; removal moves the previous file to `.hooks-trash` and reports the
recovery path. Unknown or duplicate normalized event names are rejected. The
manager behind these tools is the same instance that emits the current turn's
events.

`wasm_plugins_status` and `wasm_plugins_manage {"action":"status"}` include
`hook_adapters` diagnostics with each adapter's patterns, invocation count,
last delivered event, and last error (the most recent failure, kept after later
successful deliveries). This distinguishes a parsed/loaded component from one
that has actually executed successfully. `hook_adapters`, `tool_adapters`,
`middleware_adapters`, `cron_adapters` and the new `provider_adapter_status`
and `storage_adapter_status` (beside the unchanged `provider_adapters` and
`storage_adapters` name lists) carry each adapter's recovery health — `state`
(`live`, `restarting`, `quarantined`), restart, failure, cancellation and skip
counters, and the last error — and `wasm_plugins_status` reports `Ready`
instead of `Healthy` while any adapter is quarantined.

## Webhook Receiver

Built-in HTTP webhook endpoint for receiving external events:

- HMAC-SHA256 signature verification
- Memory-backed event storage
- Route external events (GitHub, CI/CD, monitoring) into agent context

The local webhook lifecycle candidate keeps decision prediction and subsequent
turn execution under the same cleanup owner. If decision admission fails, it
drains owned accounting work before acknowledging the input's failed terminal
state. Cancellation retains the cleanup acknowledgement; an unconfirmed drain
remains an error rather than a completed turn. Runtime verification of this
candidate remains pending.

This change adds no configuration and does not relax authorization, approval or
budget checks. Rollback is a source change; no SQLite migration or stored-data
rewrite is required.

Argument collection can also finish without proposing an approval-bound operation.
PRX records a source-bound decline receipt and returns a normal clarification in
assistant history. The receipt binds the exact reply and an empty execution
trace; it cannot be reviewed or resumed as an approval. Outcome telemetry records
clarification rather than a successful tool action. Existing pending receipts
keep their verification format. New readers verify old terminal records; older
readers may refuse verification of the new declined-collection terminal binding.

Catalog parity checks still apply at publication, at every turn boundary and
across the worker-process boundary. When the live registry of a root
publication moves on during a turn, for example after a skill import, the turn
is not failed: it keeps its pinned surface, calls run against the live tools,
a tool the live registry no longer has returns the ordinary unknown-tool
result, and the owner publishes the new registry before the next turn (chat,
gateway sessions and channels check this at the turn boundary; each scheduled
run publishes its own service). After an operation changes the skill catalog,
chat waits for existing model turns to finish, then publishes the current catalog
before admitting the next model turn. A fresh chat is not required. Existing
turns retain their sealed catalog; consumed or stale approvals are not refreshed
or reused by this publication.

An exactly named read-only capability can obtain its own missing evidence without
a preliminary generic retrieval. Naming a Skill together with its registered
read-only loader counts as one operation; naming distinct skills or tools does
not. When that same capability backs a selected scoped retrieval, the runtime
keeps the retrieval path so its evidence and ownership checks still run.
Fresh-state requirements and all execution gates still apply.

Chat prompt Skill metadata and tool selection no longer accumulate across turns. Each turn uses its current selection in canonical prompt order; decision-owned turns continue through the pinned constrained execution reader. Legacy routing uses its stateless fallback with the existing operator exclusions. Cache stability and performance remain subject to the unchanged centralized budgets.

Chat approval, rejection and revocation commands require local terminal operator input, including child-session `/approve` and `/deny`. The same requirement applies to `/bg`, session kill/steer (including daemon targets), shell/PTY session commands, `/workers cancel` and `/workers stop`, and plain text steering an attached session. Daemon-assigned task text cannot exercise this operator authority. These checks also apply while a provider turn is active; read-only session navigation and worker status remain available.

### Chat Plan mode and decision admission

The local candidate binds a model turn to the Chat mode captured when its real
source is admitted. Plan's existing tool-name classifier also narrows G9 and
subsequent capability admission; it does not copy the catalog into a per-turn
exclusion list. Resolved executable tool names (or skill/node execution roots)
are checked, while ordinary core memory reads and answers retain their existing
rules. Configured autonomy, approval, source and schema checks still apply.

The plain Chat runner retains the admitted mode. A queued turn whose consumer
mode differs fails before a fixed reply, provider request or tool execution; it
must be submitted again under the intended mode. An approved call retains
both its exact-call restriction and the current admitted Plan restriction;
approval does not remove Plan interception.
Explicit `/bg` remains an operator command under its existing authorization
contract and cannot be reused as a model-turn admission.

These changes are candidate behavior awaiting centralized validation. They do not establish release or
performance acceptance. Rollback must preserve source and terminal evidence;
reverting the decision projection leaves the existing late Plan interceptor in
place but restores the known predecision policy mismatch.

### Worker manifest transport

Unix process workers receive a versioned local snapshot reference on stdin line
one. The parent writes the complete sealed manifest, including all capability
schemas and grants, into a fresh private directory under the worker workspace.
The reference binds its path, one-use nonce, run, configuration generation,
expiry and exact content digest with the existing worker-channel key. The worker
verifies that reference before opening the snapshot and retains the existing
full-manifest, configuration and catalog verification after reading it.

The reference line remains below 3072 bytes; the complete snapshot is bounded
at 16 MiB and larger manifests fail explicitly. Snapshot directories require
owner-only access, and snapshot files require a single-link regular file owned
by the worker user with read-only owner permissions. Symlinks are rejected. An
exclusive claim prevents a second consumer of the same reference. Parent cleanup
removes the snapshot after confirmed child termination; unconfirmed termination
retains it with the existing worker workspace for owned recovery. Snapshot data
may contain credentials and must not be copied into diagnostics or reports.

Readers continue to accept the previous inline JSON manifest. Non-Unix parents
retain that existing transport. Parent and child use the same executable; rolling
back this transport means reverting both writer and reader together. Existing
control frames and capability-expiry rules are unchanged.

## Transcript search

`transcript_search` finds earlier messages in the owner's conversations with the
current agent. It reads the user and assistant messages of every session in the
agent partition of the calling turn (the main agent's partition for a main-agent
turn). Other owners, workspaces and agent partitions are never searched, and
in an encrypted ramflux channel conversation the search covers the current
conversation only, scans at most 2,000 rows, and matches the query against the
redacted message text.

Parameters:

- `query` (required, string): the words to find. Every word must occur in a message.
- `session_key` (optional, string): search only this session.
- `limit` (optional, integer, 1 to 50, default 10): the number of hits.

Matching: words of 3 or more characters are matched through the full-text index,
and the best match comes first. Shorter words are matched as substrings of the
message, on the hits of the longer words. When every word is shorter than 3
characters, the newest matches come first. Messages whose rf message or reply
was deleted are not searched, also before the deletion is settled.

The index is built by a background warm-up at process start, in short write
batches so other writers are never held up for long. A failed attempt is retried
in the same process with a doubling wait (30 seconds up to 10 minutes), and an
interrupted build resumes at the next start. Until it is complete, every word is
matched as a substring of the message and the newest matches come first; while
the build is unfinished that substring match folds ASCII letters only, so a
non-ASCII capital and its lowercase form (for example Cyrillic) match only once
the index is complete, and only for words of 3 or more characters (shorter words
are always matched as ASCII-folded substrings). Each hit prints its time,
session, role and an excerpt. Excerpts are cut from redacted text: secrets are
redacted on the whole message first, and only then is the excerpt cut, so the
cut cannot hide the prefix or label that identifies a secret. An excerpt is 200
characters starting 80 characters before the first word of the query, or the
start of the message when the first word only occurred inside a redacted
secret. It has no match highlight. For a message longer than 65,536 characters,
redaction runs on the 4,096 characters on each side of the first match only, so
a secret that spans that region's edge can appear cut rather than redacted. No
match returns `No earlier conversation matched.`

## Flat built-in tool schemas

Built-in tools publish object schemas without root `allOf`, `anyOf`, or `oneOf`.
Action enums, field types, descriptions, aliases and unconditional requirements
remain published. Action-dependent requirements and alternative field sets are
validated against the complete original contract before policy, approval or an
idempotency reservation. Invalid arguments return `InvalidArguments` without
prompting for approval. Service dispatch applies the selected schema dialect to
this contract: Gemini retains its existing keyword stripping and executor clamps.
Direct calls without a service dialect enforce the full original contract and
return typed argument errors. A nested direct call sharing the active service's
exact cached contract inherits its dialect, including when two tool instances
share one static contract. A different contract or a call outside that scope
uses Raw. Nested calls needing their own dialect, policy, approval or audit must
go through service dispatch. Missing profile fields report an actionable
`provide at least one of` hint naming `purpose`, `notes` and `tags`.
Flattening does not grant permissions or relax
approval checks. Callers that construct forms from schemas must also handle
conditional argument errors.

Native Anthropic and OpenRouter `anthropic/*` models use the built-in
`no_root_combinators` restriction. The catalog selects the hosted dialect from
the provider and model identity. MCP and other external schemas that cannot be
lowered losslessly are rejected locally before transport, with the tool name,
keyword and `[tool_tiering]` remediation. Republish such a tool without the root
combinator while retaining its strict execution validation, or exclude it from
the affected model's tool set. See [upgrade actions](migration-unreleased.md).

### Child ownership and budgets

Entrypoints explicitly inject their live HookManager into delegates and spawned
tasks. A child's tool allowlist may omit hook controls without losing event
routing or the parent's shutdown drain.

Ordinary `delegate` and `sessions_spawn` launches now reserve a strict whole-cent
share from the parent's remaining monetary allowance, just as recursive launches
do. Each ordinary sibling atomically takes half of the smaller current balance
and manifest ceiling, rounded down to cents. A failed launch keeps its reservation;
no speculative refund can finance another child. Recursive ancestry still has its
single-child rule. Cloned/reissued grants use the same parent balance. Publications
without a recursive grant also share the parent accounting owner. In-process
ordinary and operator children retain run-rooted parent constraints; operator
tasks reserve from their command's remaining allowance before launch. Process
workers carry the narrowed ceiling in their authenticated manifest. A parent
unable to fund one cent refuses the launch. This is monetary admission; it does
not merge the distinct per-turn token/context windows or claim a vendor billing cap.

### Execution approval

Supervised chat displays the actual proposed tool and arguments in its
interactive approval prompt. Denial never starts the backend. Approval runs the
reviewed call once through the execution service, which rechecks the tool schema,
source, policy and budget before dispatch. Repeated approval responses cannot execute a completed ordinary chat call again.

Full autonomy executes calls, including lifecycle imports and discovered tools,
without forcing an approval prompt. Workspace boundaries, owner isolation,
artifact-hash validation and lifecycle mode still apply. The verified controlled
experiment ingress retains its existing durable exact-call ledger protocol.
Authenticated Console and channel sources keep their execution-owned approval
routing. Their durable review records are bound to the source and exact call;
changing a command, URL, method, body, artifact hash or target changes that call.
HTTP private-host and allowlist checks still apply after approval.

`prx chat --plain` and `prx chat --message` ask on the terminal: stderr shows
`Approve <tool> <summary>? [y/N/a]`; `y` approves this call, `a` approves it and
later calls of the same tool for the session (calls that need an explicit grant
are still asked), anything else or end of input denies. Ctrl-C at the prompt
cancels the turn (`--message` then exits 1). Without a readable terminal the
call is denied unless `OPENPRX_APPROVAL_OVERRIDE=allow` is set. Unattended cron and xin
agent runs have no review adapter: a Supervised call that needs an unavailable
resolver fails closed. Ordinary chat
approval does not require a separate durable approval step.

Lifecycle reads have separate capabilities: `lifecycle_status`, `lifecycle_list`
and `lifecycle_inspect`. Each requires its matching `action`; inspection also
requires `proposal_id`. They retain owner checks and cannot accept a write
action. `skills_manage` mutations follow the configured execution policy.
Discovery publishes metadata and schemas; it never grants execution authority.

### Reload a trusted plugin in a running gateway

`prx plugin reload NAME --gateway-url https://gateway.example.com --dry-run` previews a
reload without reading a token or contacting the gateway. Without `--dry-run`, pass
`--token-from-stdin` and pipe an already-paired token to apply it. Tokens
are never accepted as command arguments or printed. HTTP is accepted only for
numeric loopback addresses; redirects and ambient proxies are disabled. Both
local ReadOnly mode and the gateway's authorization policy can refuse the
request. Success reports the gateway's new plugin generation. Trust/revoke
alone does not reload a running owner; this command calls its existing reload
endpoint and does not restart it or change configuration.

`prx plugin enable NAME --gateway-url https://gateway.example.com --dry-run` previews a
disabled-enable without reading a token or contacting the gateway. Without `--dry-run`, pass
`--token-from-stdin` and pipe an already-paired token to post
`POST /api/plugins/NAME/enable` with body `{}`. The command reports the
gateway's plugin generation. It does not build a local plugin runtime, does
not write trust, and does not change `[plugins] enabled`. Read-only autonomy
refuses before the request. A name absent from the loaded generation is not
first-discoverable by enable or reload. HTTP is accepted only for numeric
loopback addresses; redirects and ambient proxies are disabled.

### Bounded instruction experiments

**Availability.** The current experiment product is the local CLI
(`prx skills lifecycle experiment` and `experiment product`). Ordinary
`prx chat`, `prx gateway`, and `prx daemon` do not activate controlled H2
authority. Chat/Gateway H2 starts only from an explicit foreground OS launch
with both ceilings JSON and authority lifetime (see flags below). The Console
route `POST /api/skills/lifecycle/h2` does not mint an H2 invocation: without a
controlled profile it is `403`; with a profile attached it is `503`. No Study
action is exposed to Chat or Gateway models. Child-session capability parity is
planned; it is not current behaviour.

The current experiment product surface is the explicit local CLI/service. Bounded recursion and adopted-result service mechanics do not provide conversational experiment actions or Gateway experiment control. Native Chat file-tool regression evidence is separate from a complete Chat experiment workflow; shared infrastructure does not establish entrypoint parity or measured learning benefit.

Adopted-result annotation is a separate service operation over authentic already-Committed publication, exact gate/history and original physical costs. An experiment becoming qualified does not publish or annotate it automatically. Rollback uses its existing generation check, while lesson retirement/invalidation remains a separate monotonic operation. Unknown dispatch, incomplete cleanup and repair-required publication remain explicitly nonqualifying or unresolved as applicable.

`prx skills lifecycle experiment` exposes the bounded lifecycle bridge and an explicit instruction-cycle scheduler. It requires an enabled lifecycle in `shadow` or `auto`, an active managed instruction revision, verified proposal patterns, and an operator-registered frozen suite. Experiment execution never publishes a revision.

- `plan <source>` accepts a draft with `id`, `skill_id`, `verification_split`, `resources`, `elapsed_ms`, `max_concurrent` and topologically ordered `stages`. Each draft stage supplies `id`, `dependencies`, `allocation` and the exact `operation` JSON. The service derives operation hashes and resolves the actual owner, baseline generation, binary, configuration, policy, catalog, model and suite pins without sending a model request or executing a tool.
- `admit <source>` persists the complete frozen specification. Keep its SHA-256 separately from the mutable workspace.
- `run <id> <digest> <stage> <source>` executes one declared operation. Its canonical operation digest must match the frozen stage input.
- `inspect <id> <digest>` reports the journal, conservative committed allocation, physical ledger observations and independently recomputed qualification.
- `cancel <id> <digest>` prevents new work and requests cancellation of owned work. It does not erase usage or uncertain liabilities.
- `recover <id> <digest>` performs no model or tool execution. Never-dispatched reservations can be closed; dispatched work becomes uncertain and cannot be automatically repeated. Missing cost rows do not prove that a request was unsent.
- `plan-cycle <source>` compiles a bounded instruction cycle without model or tool execution. The optional `schedule` is `single` (default), `sequential_2` or `parallel_2`. The JSON draft supplies `id`, `skill_id`, verified `patterns`, `verification_split`, aggregate `resources`, separate `proposal_allocation`, `probe_allocation` and `evaluation_allocation`, `elapsed_ms`, `max_input_bytes`, `max_output_bytes` and `proposal_timeout_ms`. All allocations use the existing integer resource units. Their sum must fit the aggregate envelope. The output contains the resolved `spec` and exact `operations`; pass its `spec` object to `admit` and preserve the complete output for execution.
- `run-plan <source>` executes that already-admitted complete plan through the existing service. It validates the entire operation map before the first effect, skips previously successful stages, stops at a nonqualifying result, and refuses to repeat active or uncertain stages. Cancellation, cleanup and physical accounting use the same owners as individual operations.

The M4 local product adapter adds `experiment product` commands over these same owners. This integrated source candidate is pending concentrated compilation/regression and entrypoint validation; it does not establish Chat/Gateway support or measured improvement.

- `product plan <source>` takes the existing instruction-cycle draft; `product admit <source>` and `product run <source>` take the complete resulting plan, including exact operation hashes.
- `product inspect|cancel|recover <id> <digest>` returns separate typed execution, qualification, publication, adoption, stage accounting, termination and cleanup observations. Durable `dispatched` never proves that a worker is still live. Cancellation persists intent and observes the existing watcher; terminal cancellation is a no-op. Recovery does not repeat Unknown effects or refund unresolved allocation.
- `product review <source>` takes the exact `final_selection` expectation returned by inspection. `product publish <source>` takes `{ "expected": <final_selection> }`. Caller JSON is intent only: the original authorizer/publisher re-resolves the unique durable final and compares its sealed subject under its existing proposal lock. Existing source review, gate, policy, capability and generation checks still apply.
- `product annotate <source>` takes that expectation, the actual Committed `publication_tx`, `task_family` and `expires_at`. It calls the existing historical-proof owner and cannot publish. An annotation failure is reported separately from publication; retry never creates another publication.
- `product query-lessons <source>` takes `handle`, `task_family` and bounded `lifetime_ms`. It returns existing eligible references using actual current compatibility pins; a query does not prove guidance delivery or utility.
- `product rollback <source>` takes `handle`, `prior_revision` and `observed_generation`; `product set-adoption-status <source>` takes `handle`, an exact `reference`, and monotonic `retired`/`invalidated` flags. Publication, annotation and status updates release their locks before entering the next owner; rollback and lesson retirement are separate effects.

The controlled Chat/Gateway source candidate is enabled only by an explicit foreground OS launch: `chat --h2-controlled-limits <JSON> --h2-authority-seconds <seconds>`, or `gateway --h2-principal <exact-authenticated-principal> --h2-controlled-limits <JSON> --h2-authority-seconds <seconds>`. Ceilings JSON declares `max_roots`, `resources`, `elapsed_ms` and `max_concurrent`; no authorization allowance or lifetime is silently defaulted. Resources cap the aggregate declared root allowances, while elapsed time and concurrency apply per root. This is not a ledger or cap for all conversational spending; actual requests remain with the existing accounting owners. Controlled Chat requires the fullscreen UI and configured provider/model/temperature; plain/list/temporary overrides conflict. Normal Chat/Gateway/daemon startup does not activate this authority. A session resume does not restore a previous process's controlled authority. Actual source, private profile, local review and exact-call checks remain mandatory; concentrated compilation/regression and successful entrypoint validation are pending.

`experiment study plan|admit <source>` and `study run|inspect|report|export <id> <digest> <study_digest>` provide the explicit local V01 transport. Plan/admit use the original controlled-study owner, run uses its admitted stage path, inspect exposes only nonoracle progress/accounting, and detailed report/export opens only after protocol closure. No Study action is exposed to Chat/Gateway models. Calibration and Confirmatory owner proof, input exclusions, immutable limits and all denominator rules remain required; a Study never qualifies or publishes. The external driver submits intent and analyzes the sealed UTF-8 report; it cannot become an executor or import authority.

The generic lifecycle `publish <proposal_id>` remains for non-experiment proposals. An existing immutable `experiment-` or new controlled `h2c-experiment-` request namespace, H2 author marker, or experiment-bound gate requires the typed exact-final path; removing one marker cannot downgrade the proposal. Reserving that namespace only tightens admission and grants no authority. Original H2 publication fixtures must migrate to the typed path while retaining their assertions. A valid exact Committed retry returns the original actual transaction even after later rollback or gate expiry; it never reactivates the candidate. Prepared, repair-required and uncertain transactions retain the original publisher's reconciliation semantics.

Controlled proposal review and first publication require the original live root: the original owner checks the immutable controlled request identity, authenticated admission and actual stage or exact current command. Fresh publication repeats exact final/root/liveness checks under the actual skill lock before PREPARED and immediately before the active swap. A failed late check retains the real Prepared evidence for factual reconciliation; it never grants startup a new swap. Existing-only reconciliation cannot create a transaction. Already-Committed observation, authentic historical annotation and monotonic retirement remain separate from executing an old root. The controlled backend refuses legacy mutating operator actions; existing explicit OS-local manual import/rollback privileges retain their own original boundaries.

Typed status separates stage cleanup from this invocation's owned-root drain. A later inspect cannot infer a runner exited from clean stage rows; incomplete remaining stages are not reported as an unstarted root. Termination is confirmed only when no further admitted stage can dispatch, the observed work/physical cleanup is known, and the returning run call has actually drained its original cleanup owner.

The k1 schedule runs four single-arm development probes (baseline, general, domain and composition), three managed editing stages, deterministic conservative selection, and one independent paired evaluation followed by verification. Each probe runs all admitted development cases/trials exactly once; it never consumes validation/holdout attempts or installs a candidate. A probe currently admits at most 16 case/trial runs and a 256 KiB evidence record. Source review and safe-tool restrictions still apply. Composition receives bounded observed development verdicts, trace identities and candidate diffs as untrusted data. Selection retains the baseline on no gain, rejects critical failures and respects the registered regression allowance. If baseline is selected, independent evaluation does not run and the experiment remains nonqualifying for publication. Successful experiments still require the existing separate gate and publication authorization. `sequential_2` reuses the original baseline and can run a second three-editor/three-probe round using the exact first selected private revision. It stops before round two when the first round retains the baseline, and retains the parent on an equal result. `parallel_2` runs two independent three-editor/three-probe branches with at most two active stages, then compares their selected candidates without another development probe. Both k2 schedules have at most seven logical solver slots and six editing slots, including the disclosed shared baseline. The original baseline remains active and is the reference for the single final independent paired evaluation. Second-round editors receive `selected_parent.baseline_patch`, a complete ordered patch in the existing strict editor schema, including any description change. Parent file context exposes only UTF-8 `SKILL.md`; the pinned revision still binds the complete bundle and unchanged assets are preserved. Execution starts from the original immutable baseline; a later replacement may target intermediate content produced by an earlier edit. An editor with no supported improvement can return that complete program unchanged. Source review applies the original total edit budget and file scope to the full result; an invalid patch that assumes the parent is already installed is still refused. Branch errors cancel and drain active sibling owners. Adopted-lesson reuse remains separate.

An optional `holdout_allocation` adds one final paired holdout and its exact verifier after successful validation. An optional `gate_allocation` requires that dual-independent path and adds a separate private `gate-review` stage after both verifiers. Its judge requests, retries, failures and cancellations consume the original stage and root allocations; the compiler counts all resource components before admission. Omitted allocations preserve the existing stages and hashes. Gate review never publishes or renews publication permission. Completed gate history uses its sealed original subject, policy, evaluation pins and actual verification window; current publication still requires the existing current gate and authorization checks. Unknown outcomes cannot automatically repeat a judge call.

Every admitted physical request, including solver calls, retries, fallback and auxiliary calls, uses the existing cost reservation owner. Immutable parent group ceilings apply across stage scope IDs under the same ledger lock. Unknown requests retain their estimates; actual overruns are recorded in full and block further admission. Token and monetary estimates are prospective local limits, not a vendor charge guarantee.

M1 native trials admit `skill_read`, `file_read`, `file_write` and `file_edit` within registered isolated case workspaces. Existing source, security and exact-operation approval checks still apply. Resulting write/edit bytes are charged conservatively before replacement allocation and are not refunded by failure or cancellation. Retained HTTP chunks and decoded outputs consume the declared output allowance. Runtime metadata and total scratch size are checked separately; these checks do not provide an OS filesystem quota. Shell, recursive processes, private-owner filesystem routing and streaming have no admitted M1 adapter.

A completed run or a model's success claim cannot qualify an experiment. The independent verifier rereads the stored case and artifact receipts, checks the pinned candidate, baseline, owner, suite split, experiment, stage and input identities, and preserves incorrect, incomplete and Unknown outcomes. Shadow never publishes. Journal evidence and unresolved cost reservations must be retained during rollback; older binaries must not be used to resume these new experiment records.

Instruction-read aliases preserve existing names that satisfy `[A-Za-z0-9_-]{1,128}`. A display name containing spaces, punctuation, Unicode or excess bytes receives a stable `skill_read_<sha256>` public name. The original skill name remains in the closed `name` argument, target identity and display metadata; the backend binding and process snapshot use the same public-name mapping. Colliding public names are refused. Stale catalog references require fresh discovery and admission.

Evaluation runs retain the managed caller configuration path for provider and
decision credential reference lookup. Runtime state and artifacts remain in the
isolated trial workspace. Auth-profile files and encryption keys are never copied
into that workspace; its native file tools cannot read the caller credential
store, and suites cannot offer configuration-management tools.

### Turn publication safety

Model turns retain a snapshot of admitted tool names and schema fingerprints.
Publication intersects the registered tools with the source ACL, operator and
channel exclusions and channel eligibility. Canonical
dispatch denies names outside the published surface before policy or backend
execution, independently of decision selection. Owner isolation and private
filesystem owner/workspace matching remain mandatory. A changed live registry,
backend binding or schema, or availability below Configured, returns
`StaleCapability` before policy or backend execution. Ingress model bindings
reject a different execution provider/model. Models without verified native tool
support receive the same tools as prompt text (prompt-guided tool calling): the
tool definitions are rendered into the prompt and tool calls are parsed from the
reply. Sources with tool calls disabled receive an empty tool surface.
This check prevents a model from invoking a withheld tool by guessing its name.

### Built-in pattern failures

If a built-in HTML or search-result pattern cannot compile, web tools return an
error instead of returning unprocessed page content. The memory safety filter
rejects writes when a PII detector is unavailable and reports
`pii pattern unavailable`.

### Gateway session tools

Gateway turns register `sessions_send` and `session_status` beside
`sessions_spawn`, `sessions_list` and `sessions_history`, sharing the same
run registry and owner/agent scope used in terminal chat. Both session tools
are directly published for gateway Main and named turns, subject to explicit
operator exclusions and the existing execution gates. Named targeted
agents at Full have the Full tool surface, including shell and file writes;
Supervised and ReadOnly retain their existing restrictions.

### Sub-agents of Main and of named agents

A named agent with `agents.<name>.parent` set is a sub-agent: of Main for
`parent = "main"`, otherwise of that top-level named agent. The parent's system
prompt lists its enabled sub-agents in a `## Sub-agents` section, one line per
agent (`- <name>: <profile.description>`, sorted by name). Main's prompt carries
the section on every surface (chat, CLI and scheduled Main turns, webhook,
Console sessions and channels); a named agent's prompt carries it in targeted
turns and scheduled jobs. A child at depth one cannot spawn, so a child's prompt
has no such section. The section is a pure function of the configuration, so it
is the same on every turn; it is absent when the parent has no enabled
sub-agent, and the prompt is then unchanged.

The parent starts a sub-agent with the existing call
`sessions_spawn {"action":"spawn","agent":"<name>","task":"..."}` (or
`spawn_batch`). The section grants and narrows nothing: any agent may start any
named agent by name (below Full, `spawn_enabled = false` still refuses, and
children cannot spawn), a disabled sub-agent is only left out of the list, and
the child depth limit is unchanged.

`agents.<name>.skills` selects which installed skills that agent's prompt
advertises: absent means every skill the surface advertises, `[]` none, a list
those names. It applies to the agent's targeted turns, its scheduled jobs and
every child started for it (task mode, process mode, `delegate`); a process
worker receives the list in its sealed manifest (`skills_selection`, present
only when the agent has a list). The selection changes advertising only:
`skill_read`, `skill_execute` and the other skill tools still reach every
installed skill at every level.

### Continuing a child session

`sessions_spawn` accepts `action="continue"`, `session_key` (or an earlier
`run_id`), and `task`. The child retains its session key and public history,
uses a fresh admitted run, and can continue after the parent chat is resumed
following a restart. When spawned or continued from a model tool call, the
persisted `ChildSessionRecord` also records `parent_operation_id` alongside
`parent_run` and `parent_session` so child sessions link directly back to the
parent tool call that launched them. A child remains depth one and cannot spawn or delegate.
In `prx chat`, Enter in a focused child starts a turn or queues behind its
current turn. `/now` puts input first; `/steer` explicitly interrupts the
current turn. Session commands operate on the focused child's context,
model, history, usage, and task-mode approvals. `/level` displays the inherited
level. A process child's approval calls are relayed to the root approval surface.

### Brief and references for a child

`sessions_spawn` `spawn` and `continue` accept two optional arguments. Both are
absent by default, and then the child's first message is the `task` text alone,
exactly as before. A `brief` or `references` given as null, as a blank string
or as an empty array counts as absent.

- `brief`: an object with `objective`, `expected_output` and `boundaries`
  (strings, at most 4,000 characters each). Blank fields are omitted; unknown
  keys are rejected.
- `references`: a list of at most 32 entries. Each entry has `kind` (`document`,
  `file` or `transcript`, required), `id` (for `document`), `path` (for `file`),
  `session_key` (for `transcript`) and an optional `note` (at most 200
  characters). A `document` without `id`, a `file` without `path` or a
  `transcript` without `session_key` is rejected. A `transcript` reference
  names an earlier session to search with `transcript_search`.

PRX renders both after the task text, so the child is told the objective,
the expected output and the boundaries, and is pointed at the documents and
files to read:

```text
<task>

[Brief]
Objective: <objective>
Expected output: <expected_output>
Boundaries: <boundaries>

[References]
- document <id>: read it with document_get_chunk (<note>)
- file <path>: read it with file_read
- transcript <session_key>: search it with transcript_search session_key=<session_key>
```

Only the lines whose fields are present are written. The `[References]` lines
follow the entry order. The rendered text is the child's recorded input, so a
`continue` replays it. A rejected argument (a size bound or a missing field)
returns a tool error and starts no child. PRX does not check that a referenced
document or file exists or is readable; the child's own tools report that. A
top-level `brief` or `references` on `spawn_batch` applies to every member, as
other batch-level defaults do.

`history` with `transcript: true` reads a child's stored turns instead of the
live run history. It finds the child session by its session key or a run id,
among the sessions the caller's owner started, and returns the last `last_n`
turns. Stored turns are available after a restart and for finished runs. The
turns come with the tool calls and tool results of their runs, in the redacted
form a model replay shows. A task child's tool work is stored under its model
segment runs (each segment's input row names the task run as `task_run_id`), so
a reply is preceded by the calls and results of its run's segments, and a later
input by those of the segments before it; the segments of a task that stored no
reply (killed or failed) follow its input. The model replay of a continued
child places the same rounds the same way. Each tool line is cut to
`max_chars_per_entry` like a turn. An unknown run answers
`no stored child session for run <run_id>`. The read boundary is the owner:
the parent-session match that `continue` applies is not required.

A `child_started` hook's context is part of the child's first input, so a transcript read can show it as `[Hook context: <hook>]`; the hook is the workspace's own configuration and this read is limited to the owner.

A completed child's notice to a Console, rf or webhook parent ends with a
`[References]` line naming the child transcript:

```text
- transcript <session_key>: read it with sessions_spawn action=history run_id=<run_id> transcript=true, or search it with transcript_search session_key=<session_key>
```

Each document the run stored is listed as a `- document <id>` line after it (at
most 20, then `+N more`), read from the run's tool results, those stored under
the run's model segments included.

## Messages between sessions

`sessions_send {"to":"parent","message":"public update"}` delivers ordinary
user input, while `{"run_id":"<running-run>","message":"new direction"}` keeps
the existing explicit steering behavior. Targets include `main`, `parent`,
`#N`, a child run ID, a stable `spawn:` session key, or another session key of
the same owner. Structured `to` accepts `instance`, `owner`, `session`, `agent`;
absent instance/owner default to the admitted caller. For a paired remote
instance, specify its full pinned SPIFFE ID and session; omit owner, which
the receiver supplies through its authenticated pins response.

Sends are not capped, rate-limited or size-limited: there is no per-target
queue length, per-owner row, byte or receipt quota, per-second rate and no
body size limit, and a process child's send waits for the parent's receipt
without a deadline (it fails with `mailbox_storage_error` only when the
parent's pipe closes). Every accepted message is stored, and the target runs
one turn per message in acceptance order once it is idle; messages that wait
stay in the store, not in memory. A message whose reply chain is 8 or more
messages deep (wake depth 8) is accepted and adopted but does not start a
turn by itself; the session's next turn sees it. A remote peer is still bound
by the a2a listener: 10 requests per second per peer (`429 inbox_full`), a
256 KiB body (`413 message_too_large`), and `quota_seq` (`429`) for a stream
with more than 1,024 open sequence gaps.

In interactive chat, `/msg <target> <text>` uses the focused child's identity
when attached. Incoming data appears as `[message from <session>/<agent>]`.
The receiving session stores that text the way it stores a typed chat input:
secrets redacted, then cut to the persistence bound. The turn the message
wakes gets the full text; later turns, history replay, exports, recall and the
sync stream read the stored form. Messages never approve tools, execute slash commands, or publish into an rf
chat. Local adoption is journaled with session provenance; peer adoption carries
its TLS SPIFFE identity. Erasing the local copy cannot erase a remote copy.

A child launched from a gateway session (Console, rf or webhook) announces its
completion the same way: the gateway has no outbound channel, so the parent
session receives one message from the child's own session
(`[message from spawn:<run id>/<agent>] Sub-agent \`<run id>\` has finished (completed|FAILED). This is an automatic completion notice for a run you already started, not a new request; ...` followed by `Result:` and the result,
the result bounded to 16,000 characters). The notice opens by telling the parent
to report the result to the user if useful and not to start the finished request
again, and ends with a `[References]` line naming the child transcript: read it
with `sessions_spawn` `action=history run_id=<run id> transcript=true`, or search
it with `transcript_search`. The woken turn leaves the sending session's rows out of its shared recall,
so the child's original request is not quoted back. The message is adopted like any other mailbox
message. It wakes the parent session as a turn of its own; when a turn of that
session is still running, the message waits and wakes the session once that
turn ends. The row is an adopted mailbox row (source `prx_mailbox`, channel
`mailbox`, provenance `session`), not text the user typed, and it is on the sync
stream like every adopted mailbox message. A run whose `recipient` names
something other than the parent session, a parent that is not a gateway
session, and a mailbox that refuses the send keep the previous behavior (the
channel announcement, or the log line when there is none); `join`,
`sessions_list` and `sessions_history` always return the result.

An idle child can receive a message after its parent's turn ends. Its next
turn uses the persisted child session and model, with its level capped by the
current agent and owner configuration. It gets no inherited approval grant or
local operator authority. Task approvals use the root session's live surface;
without one, calls that need approval are denied with `no_approval_surface`.
A process turn woken by a message ends with `no_approval_surface`, as a task child's does.
A turn woken by a message in an in-process session is its own approval root, owned by the
receiving session: a call that needs approval waits for the owner of that session, bounded
by the receiving agent's `approval_wait_secs`, and an approval resumes the same call in the
same run. The sender never decides it, and a decision posted under another session id is
refused. A denial or the timeout refuses the call. The woken run holds its agent's slot while
it waits, so later messages queue behind it. A restart cancels the approval and does not run
the message again. Message turns count
toward the receiving agent's limits and daily cost, and run one at a time per
child session.
Process children continue in a new worker with public history seeded. Their
tool approvals are relayed to the root session's approval surface, like task
and delegate approvals; `no_resolver` remains only where the relay is not armed
(a backend without the authenticated mailbox pipe, or an operator-rooted child).

`session_status` includes the caller session's outbox on the SQLite memory
backend, for every calling session: the main chat session, named agents, task
and process children, and gateway sessions. It lists the 64 newest sends from
that session key by that owner, newest first, as one line
`Message outbox: [...]` with `message_id`, `to`, `status` (`queued`,
`accepted`, `failed` or `expired`) and `error` (the last delivery error, for
example `peer_connection_refused os_code=61`; `null` for an `accepted` send,
even one delivered after failed attempts), without message bodies or
recipient tokens. Older sends are not listed and not counted. Sends from other
sessions of the same owner are not listed. The line is omitted when the
session has sent nothing, and on other memory backends.

Terminal chats use the durable mailbox session key `chat:terminal:local-user:<chat-id>`.
The startup banner prints the complete session key and owner. Child focus accepts
follow-up text after completion and starts another turn in the same child session.
`/msg #1 <text>` (or `/msg 1 <text>`) addresses that child's logical session, including after completion.
The `/msg` target also takes a child run id or `spawn:` session key, including a child of
another chat of the same owner, any other session key of that owner, `main` and `parent`.
A process child runs on the effective configuration its parent turn sealed. A
configuration write after the parent started (even one that restores the same
bytes) does not stop a child: the worker takes the configuration it loads from
disk only if it reproduces the parent's sealed effective configuration. If a
process child reports `config_changed`, the disk holds a change the parent turn
has not activated (for example one that needs a restart); restart the parent
chat or gateway before retrying.

A local `sessions_send` target may name `agent`. Omitted or `main` addresses the
session's main agent as before. Any other name is the receiver the sender asked
for and is never replaced by the session's recorded agent: a name that is not a
configured, enabled agent that accepts inbound messages, or that does not match
the session's agent, is refused with `mailbox_unauthorized` before any outbox,
message or receipt row is written.

Remote `sessions_send` targets supply `instance`, `session`, and optionally `agent`.
Omit `owner`: the authenticated receiver's `/a2a/v1/pins` response supplies it.
A queued result always contains a durable message UUID; an assistant's text alone
is not a delivery receipt. It also carries
`"delivery":"asynchronous; check session_status for the outcome"`: the message is
stored and delivered in the background, and `session_status` lists the outcome of
each outbox row (its `error` names the last failure, for example
`peer_host_unreachable os_code=65` after an attempt that could not connect).
Unknown peers, absent owner grants, foreign owners, and
disabled remote messaging return typed refusals before a write.

A first send to a remote session resolves the receiver through the peer's pins
route. When that request fails and no earlier pin for the target is stored, the
send fails before a write: a refused connection, a timeout or an unreachable
network returns `peer_unavailable`; any other transport failure (for example an
unreachable host or a denied local network permission) returns
`peer_unreachable`. Both results carry a `reason` field with the transport
reason, the I/O error kind and `os_code=<n>` when the system reported one, for
example `{"status":"failed","error":"peer_unreachable","reason":"peer_host_unreachable os_code=65",...}`.
The reason never contains the peer address. `peer_not_allowed` is kept for a
refusal by the peer or by local configuration.

A paired local operator erases a terminal chat or child through
`DELETE /api/terminal/sessions/{url-encoded-session-key}/agents/{agent}/history`.
First GET the same URL for its incarnation, then send that UUID in `If-Match`
and a fresh `Idempotency-Key`. The receiver derives the terminal owner from its
workspace; callers cannot supply a different owner. The Console erase route
remains `DELETE /api/sessions/{id}/agents/{agent}/history`.

By default, erase keeps owner memories and documents and lists their IDs in
`retained`. Send `{"forget_writes":true}` to remove those writes and their
derived copies too. Saved transcript snapshots and context pages are always
cleared. An open terminal chat discards the erased conversation and starts a
fresh chat; its previous cached history cannot be saved again. Rows written
before session scoping was introduced are outside this erase contract.

## MCP resource subscriptions

`mcp_call` with `"action":"subscribe"` or `"action":"unsubscribe"` takes `server` and `uri`.
A subscribe asks the server for `notifications/resources/updated` on that URI and records the
calling session (owner, session and agent of the tool call) as a subscriber. The server must
speak protocol 2026-07-28 and declare `resources.subscribe`; a legacy server or one without
that capability is refused with an error and no stream is opened. A server that does not
acknowledge the URI on its `subscriptions/listen` answer (for example at its stream limit)
is reported as declined, and PRX does not retry until a new subscribe.

- One `subscriptions/listen` stream serves every session of the process that subscribed to the
  same (server, URI). A subscribe gets `"shared": true` when another session of the same owner
  already subscribed to it; subscribers of other owners are never revealed. A subscribe, also one
  that joins a live stream, is refused when the calling registry no longer serves the server
  (removed from the configuration or retired by a reload). The last unsubscribe ends the
  stream and cancels its request on the wire.
- `list` and `status` add a `subscriptions` array for the calling session: one entry per
  subscription with `server`, `uri`, `state` (`active`, `reconnecting` or `declined`), `since`,
  `updates`, `last_update_at`, `last_error` while reconnecting, and `last_outage_secs` once the
  stream has come back after an outage (the length of that outage, in whole seconds). `updates`,
  `last_update_at` and `last_outage_secs` count only the time since this session subscribed. The
  `uri` in `status` has its credentials redacted (userinfo, query values and fragment); notices keep
  the URI as subscribed so their suggested read call works. Without a session context
  (a direct tool call with no receipt) subscribe and unsubscribe fail with "subscribe needs a
  session context", and the field is omitted.
- A stream that ends (graceful or abrupt end, or an error) is reopened with backoff: 1 s,
  doubling up to 60 s, and reset to 1 s after a stream that lived at least 60 s. A stream that lived
  less than 60 s doubles the next wait even when its reopen succeeded. Each wait has +/-20% random
  jitter. A failed attempt
  waits at least its `Retry-After` (seconds or an HTTP date) when the server sent one with a 429 or
  5xx answer. A reconnect whose acknowledgment lacks the URI marks the stream `declined` and keeps
  its subscribers, with no further attempt. A server that is removed from the configuration, retired
  by a reload, or no longer declares the capability loses its streams with one warning. When no live
  registry serves the workspace any more (for example after `workspace_dir` changed on reload), its
  streams end at the next reconnect or within 30 s, and their subscribers get an "ended" notice.
- Subscriptions live in memory for the life of the PRX process. A restart forgets them, and nothing
  is persisted. The update counts are kept per subscriber. A session served by a process worker
  subscribes inside that worker process, so its subscriptions live in that worker and end with it.
- Notices reach the subscribing session's mailbox, so an idle session wakes and starts a turn, and a
  busy one reads the notice after its turn. Each notice is a short text naming the server, the URI
  and a count or a reason; it never carries resource contents. The server and URI appear as JSON
  strings and the suggested `mcp_call` arguments are serialized JSON, so a quote or line break in a
  URI cannot change the text around it. The sender is a notifier session
  `mcp:notify:<agent>` of the same owner, and the message continues the chain of the subscribe call,
  so a turn woken by a notice keeps the wake depth of that subscribe call plus one.
  - Update notices are coalesced per subscriber and (server, URI): at most one per 2 s, and the
    updates of a window are counted into the next notice. No update is dropped.
    A session that changes a resource it watches wakes itself with the next notice at most every
    2 s, and that self-wake has no depth limit of its own (accepted design: each notice continues the
    chain of the subscribe call, not of the turn it wakes).
  - A subscription made in a mailbox chain at depth 7 or more is stored, but its notices do not start
    a turn (the existing depth below 8 rule); the subscriber reads them with its next turn.
  - After an outage the stream is back, each subscriber gets one "resumed" notice with the outage
    length, and it should re-read the resource to catch up. When a subscription is ended by PRX
    (declined on reconnect, server removed, legacy server, capability dropped) each subscriber gets
    one "ended" notice; subscribe again to retry.
  - A subscriber whose session is not found is removed from its subscription only when the second
    attempt in a row also finds no session; the first records `receiver not found`. Notices that were
    in flight together count as one attempt, and a re-subscribe clears the count. Delivery needs the
    SQLite memory backend and `inbound` enabled for the subscriber's agent; otherwise the notice is
    not sent, `status` shows it under `undelivered` with the reason, and one warning is logged per
    server and reason.
- Unlike `call`, subscribe and unsubscribe skip the read-only autonomy check and the side-effect
  gate, as `read` does. No allowlist, confirmation or count limit applies. Logs carry server names,
  states and counts only, never a URI or notification content.

## MCP alias naming

Discovered MCP tools are exposed as `<prefix>__<server>__<tool>` aliases (`tool_name_prefix`, default `mcp`). Every character of the prefix, server and tool parts outside `[A-Za-z0-9_-]` becomes `_`, and an alias longer than 64 characters is cut and ends in `_` plus eight hex characters of SHA-256, so every provider accepts the name; a tool whose alias would be shared with another tool on any server gets the same suffix. Skill manifests must use the sanitized alias in `required-tools`; a stale alias resolves as an unknown tool, and calls still send the original tool name to the server.
