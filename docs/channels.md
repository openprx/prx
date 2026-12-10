# Channels

PRX supports multiple messaging channels. Each channel can be independently
configured with DM/group policies.

## Supported Channels

Signal · WhatsApp (whatsmeow) · WhatsApp CLI (wacli) · Telegram · Discord · Slack · iMessage · IRC · Email · DingTalk · Lark/Feishu · QQ · Mattermost · Nextcloud Talk · LinQ · Ramflux · CLI

The Matrix channel has been removed. External messaging goes through ramflux.
An existing `[channels_config.matrix]` section is ignored with a warning at
load, and the section can be deleted. Values in the stale section are not kept
after the next config save. A `channel.matrix` entry in `proxy.services` is
ignored the same way.

## Ramflux

The ramflux channel is a same-user Unix socket bridge to a local
`ramflux-agent-host`. prx does not hold ramflux keys, does not sign, and does
not open nodes or gateways. Socket mode is `0600`. `authorization_mode` is
`full` (default) or `supervised`. The effective mode is the lower of that
value and the optional `authorization` in `bridge.hello` (absent means
`full`), so a default config runs full unless the host declares `supervised`.
The bridge needs no config table: it runs whenever an enabled named agent
carries an `rf_account_id`, and `[channels_config.ramflux]` only overrides
defaults. Each enabled named agent with an `rf_account_id` gets its own instance (`ramflux:<sha256-hex(account
id)>`) and socket. `prx channel doctor` prints, per account, the socket path,
the permission check, and the effective mode (`full`, `supervised (config)`, `supervised (agent)` or `supervised (host)`). The
bridge has no default turn wall clock, approval expiry, answer deadline,
replay cap or surface limit; each optional limit applies only when the
operator sets it. Per-message inbound, outbound, attachment, tool-event,
approval, and cancel bridge logs carry structured correlation IDs (`turn_id`,
`message_id`, `attachment_id`, `tool_call_id`) and a 12-hex SHA-256 `account`
hash without logging message text, file names, or raw account IDs.

Protocol, config keys, encryption, and erase behavior are in
[rf-contract/bridge.md](rf-contract/bridge.md).

```toml
[channels_config.ramflux]
authorization_mode = "full"  # default

# One socket per enabled named agent carrying `rf_account_id`
# (set through PUT /api/agents/{name}):
# <workspace>/ramflux/run/<first 16 hex of sha256(account id)>.sock
```

## Policies

- **DM policy**: `allowlist` / `open` / `disabled` per channel
- **Group policy**: `allowlist` / `open` with group-level filtering
- **Allowed senders**: `allowed_from` is an exact-match list (`*` for all).
  Signal entries are E.164 phone numbers. When the envelope has no phone
  number, the UUID source is the sender and can be listed as that UUID.

## Configuration Example

```toml
[channels_config.signal]
account = "+1234567890"
dm_policy = "allowlist"
allowed_from = ["+1234567890"]

[channels_config.wacli]
webhook_listen = "127.0.0.1:16868"
webhook_path = "/wacli"
webhook_secret = "replace-with-secret"
store_dir = "/path/to/wacli-store"
```

`dm_policy` accepts `allowlist` (default), `open`, `disabled` and `pairing`;
`pairing` has no pairing flow yet and is evaluated exactly as `allowlist`, with
a warning in the log.

To treat messages you type in WhatsApp's **Message Yourself** chat as owner
commands, configure `bot_jid` (or `bot_number`) and set
`self_chat_mode = true`. This mode requires a wacli build with the experimental
`send text --allow-self-send` flag. PRX correlates every reply with wacli's
returned message ID and drops only that outbound webhook echo, preventing the
reply from starting another agent turn. wacli still cannot guarantee that
WhatsApp will deliver a self-send merely because the server acknowledged it,
so verify delivery with the linked account before relying on this mode.

Newer wacli webhook payloads can carry the resolved `ChatName`. OpenPRX also
uses `store_dir/wacli.db` as a read-only fallback for group titles when a
webhook payload does not include that field.

For inbound image understanding, run wacli sync with `--download-media` and
configure `store_dir`. The webhook arrives before wacli's asynchronous media
download completes, so OpenPRX briefly waits for the matching `local_path`,
copies the image into its workspace-owned media store (bounded by
`[multimodal].max_image_size_mb` only when the operator set it), and then sends it through the normal
multimodal provider path. Source paths outside `store_dir` are rejected.

### Outbound media (wacli)

An agent reply may embed `[IMAGE:…]`, `[VIDEO:…]`, `[AUDIO:…]`, `[VOICE:…]` or
`[DOCUMENT:…]` markers. On the wacli channel each marker becomes a real
WhatsApp attachment (`wacli send file`, or `wacli send voice` for an OGG/Opus
voice note); the surrounding text rides along as the `--caption` of the first
caption-capable attachment, or is sent as its own message when it cannot.

- **Source** — any local path the daemon can read, or an `http(s)` URL. Local
  paths are **not** confined to the workspace: an agent is expected to attach
  files from the directories it works in. A relative source still resolves
  against the workspace, and `~` is never expanded. The path is resolved with
  `canonicalize()` and then opened `O_NOFOLLOW | O_NONBLOCK`, so a symlinked
  document resolves normally while a component swapped for a link between the
  resolve and the open is refused, a FIFO cannot wedge the open, and anything
  that is not a regular file (directory, device node) is rejected. URLs go
  through the shared SSRF policy (credentials in the URL, loopback, link-local
  and private ranges blocked, each redirect hop re-resolved and pinned).
- **Path policy** — `outbound_media_workspace_only = true` restores the previous
  behaviour: local sources go back through the workspace-confined, `O_NOFOLLOW`
  traversal, and anything outside the workspace degrades to literal text. It
  changes nothing else. Default is `false`.
- **Audit** — every admitted attachment is logged at `INFO`
  (`outbound media admitted`) with the resolved real path, byte size, detected
  class, MIME, recipient and effective policy; a refused or failed one is logged
  at `WARN` with the marker source and the policy. Because the path restriction
  is off by default, this log is the record of which file left the host.
- **Type** — decided from the file's own bytes by the media type identifier, not
  from the marker or the extension, so a JPEG named `photo.jfif` is sent as
  `photo.jpg` with `--mime image/jpeg`. A marker whose declared class disagrees
  with the content is logged and sent as the detected class.
- **Size** — 16 MiB for images and audio, 64 MiB for video and anything else.
- **Staging** — the admitted bytes are copied into a private (0600) temp file
  that is unlinked when the send finishes, fails, or unwinds; wacli never opens
  the model-supplied path itself.
- **Fallback** — a rejected or failed attachment is put back into a trailing
  text message in its original `[KIND:source]` form, which is exactly what the
  channel did before media send existed. Nothing is dropped and nothing is sent
  twice.

The size caps are fixed constants. The only outbound-media configuration key is
`outbound_media_workspace_only` (default `false`).

## Turn Duration

A non-ramflux channel turn has no wall-clock budget. It runs until it finishes,
until it is cancelled (a newer message from the same sender where
`interrupt_on_new_message` is on, or `prx tasks kill <id>`), or until the stall
detector judges it hung — `[runtime] idle_hang_secs`, unset (off) by default,
which measures *silence*, not duration, is reset by every provider chunk and
channel write, and is held open while a tool call runs. A turn that works for
hours is never ended for working for hours.

The ramflux channel is the exception. PRX supplies
`[channels_config.ramflux] turn_wall_clock_secs` (default 120, minimum 1).
When that duration elapses, PRX marks the turn budget-expired and cancels it.
A return without a terminal status then reports `turn.status` `failed` with
code `turn_timeout`. Explicit cancellation can report `cancelled`. See
[rf-contract/bridge.md](rf-contract/bridge.md).

The `[channels_config] message_timeout_secs` key that used to impose a global
per-turn budget is retired. A config that still sets it keeps loading and logs
a `WARN` naming the line to delete.

Because a long turn no longer ends on a clock, it says what it is doing instead.
On channels that support draft edits the draft carries a progress line — the
tool currently running, the iteration, and the elapsed time — for as long as the
turn has produced no text of its own; the first streamed token replaces it and
progress notes stop. Channels that support typing indicators keep those
refreshed throughout. Both are reports: neither can end anything.

## Turn Opening On Channel Turns

Every channel turn opens through the same turn opening as the console, chat and
gateway surfaces. The `session_opened` and `turn_opened` hooks run, and the user
message is stored with its attachment row (the memory preamble and the hook
contributions, masked for secrets). Recall is bounded by the window of the model,
as on those surfaces. Semantic recall leaves out memories autosaved from the
session's own earlier messages, because the replayed history already carries
them; memories of other sessions and memories without a source event are kept.

When the session log holds exactly the turns the channel cache holds, the
earlier turns come from the log as the gateway reads them: the newest context
handoff of the session first, then the turns after it, so a later switch
records that handoff as its parent. Any mismatch replays the cache. A Ramflux bridge conversation always reads its
earlier turns from the log, cut at the current message's own row; the cache is
used only when the log read fails (see
[rf-contract/bridge.md](rf-contract/bridge.md#history)).

Direct chats keep the session's memory index in the system prompt (recorded
once per session and replayed on later turns) and see the unseen
scheduled-results note. Group-like chats (a chat whose visibility is
session-shared) get only hook context: no memory index and no scheduled-results
note. A group chat reads and records no session prefix row, so a direct chat
and a group chat that share a session key never pass a prefix to each other;
the `session_opened` hooks run on every group turn instead of once per session.
Some channels report rooms as direct chats (Slack, Mattermost, Lark, QQ,
DingTalk, IRC and Nextcloud); their rooms are treated as direct chats here,
which is how those channels already classified them.

The earlier turns of a channel conversation still come from the in-memory
conversation cache, not from stored message events, so they carry no event ids.
The cache is cut at the current message, so a message that arrived after it in
the same chat is left to its own turn. An earlier user message that never
received a reply is folded into the request's text ahead of the current one,
so the request alternates between user and assistant turns.

## Tools On Channel Turns

In the current local candidate, an admitted channel input is recorded before
its source-bound decision. A smart-group classifier runs only after that
decision, through a resolver-built and physically accounted auxiliary call;
only its completed `NO` can end the admitted turn silently. Selected
Memory/Document/Session evidence supplies enrichment; recalled text does not
replace the original input or grant tools. Provider execution consumes the
same constrained decision and execution bindings as other admitted surfaces.
This is candidate behavior, with full entrypoint parity still under verification.

Approval requirements are durable and bound to the original owner, session,
operation and capability definition. A channel without an authenticated
approval surface leaves the action pending or refuses it. A conversational
reply such as "yes" does not manufacture a grant, and lack of an approval UI
does not authorize automatic execution. Review and revoke behavior is
specified in [Approvals](decision-engine.md#approvals).

A channel turn runs under the same tool policy as terminal chat or the
gateway: nothing is hidden by default. On top of ordinary per-turn capability
routing, the `[tool_tiering] channel_exclude` list (empty by default) is folded
into that turn's `always_exclude`. An operator who wants a narrower channel
surface can list the operations/development tools, for example:

`wasm_plugins_manage`, `wasm_plugin_reload`, `wasm_plugins_status`,
`hooks_manage`, `hooks_status`, `proxy_config`, `config_reload`, `gateway`,
`mcp_status`, `nodes`, `skills_manage`, `memory_reindex`,
`document_sync`, `document_ingest`.

Names listed in `channel_exclude` are not advertised to the model on a channel
turn even when the message names their capability. Naming one in
`always_include` restores it; an empty `channel_exclude` (the default) hides
nothing.
See [Tools](tools.md#per-turn-capability-routing).

## Sub-Agents On A Gateway Without Signal

`sessions_spawn` is registered on **every** gateway, whether or not a Signal
account is configured, so a webhook turn can always hand work to a sub-agent.
Both launch paths — the gateway the daemon runs (including after a hot reload)
and a standalone `prx gateway` — register the same tool surface.

What a missing IM channel changes is where the *result* goes. The tool's
`channel` argument is only the fallback announce destination. With Signal
configured, a finished run announces there. Without it, the gateway announces on
its own sink, which accepts the announcement and records it with a `tracing`
line instead of pushing it anywhere: the gateway is a request/response surface
and owns no conversation to send an unsolicited message into. `message_send` is
registered only when Signal is configured, for the same reason.

**On a Signal-less gateway a sub-agent result must therefore be pulled, not
awaited.** Nothing is lost — the tool records every run in the shared memory
fabric — but the caller has to go and read it:

- `sessions_spawn` `action="spawn_batch"` then `action="join"` with the returned
  `batch_id` waits for every member and returns all results inside the same
  turn;
- `sessions_spawn` `action="list"` / the `sessions_list` tool shows the runs and
  their state, and `action="history"` / `sessions_history` returns one run's
  transcript by `run_id`;
- `GET /api/runtime/tasks` on the gateway is the operator-plane view of live
  runs (`prx tasks list` / `prx tasks kill` on the host reach the same registry).

## Listener Liveness Reporting

Channel health is derived from what a listener has actually been observed doing,
not from a heartbeat timer. Each listener records three signals:

- **inbound** — a message was received and handed to the pipeline
- **outbound** — a reply was sent successfully
- **upstream** — one receive round-trip completed, *including one that returned
  nothing* (a long poll the server answered, a gateway heartbeat frame, one poll
  interval, one IMAP IDLE re-arm)

The upstream signal is what separates "idle" from "wedged": it keeps arriving
while nobody is talking. Channels with a bounded cadence declare the longest
normal gap between two round-trips; silence beyond three times that gap is
reported as a stall, together with how long the channel has been silent.

Channels that are purely push-driven with no keepalive of their own (webhook
receivers, the Signal SSE stream, local CLI/terminal input) declare no cadence.
They are reported as `passive`: their idle time is published, but no stall
verdict is claimed, because silence there is genuinely indistinguishable from a
wedge.

**A stall is a report, never an action.** prx does not impose execution timeouts,
and a listener blocking for a long time is a legitimate state — only an operator
can tell a wedged channel from a deliberately quiet one. Nothing restarts,
aborts, reconnects or cancels a channel because of a stall report.

### Where to see it

`GET /health` on the gateway exposes every `channel:<name>` component, each with
an `activity` object:

```json
"channel:telegram": {
  "state": "degraded",
  "status": "degraded",
  "last_error": "listener stalled: no receive activity for 240s (expected at least one every 135s)",
  "activity": {
    "liveness": "bounded",
    "idle_seconds": 240,
    "stall_threshold_seconds": 135,
    "stalled": true,
    "last_inbound_seconds_ago": 1802,
    "last_outbound_seconds_ago": 1801,
    "last_upstream_seconds_ago": 240
  }
}
```

A component that carries `"advisory": true` is reported in `/health`, the daemon
state file and `prx doctor` like any other, but it never decides readiness and never
goes stale: `/health` answers 503 only for required components. The evolution judge
(`evolution_judge`) is the one advisory component today, so a judge model that cannot
be built shows as `failed` with its reason while `/health` still answers 200.

`prx doctor` renders the same data per channel:

```
✅ channel:slack fresh (12s ago, idle 4s)
✅ channel:linq fresh (18s ago, push-only, idle 903s)
❌ channel:telegram listener stalled (no receive activity for 240s)
```

## Signal image preflight availability

Signal image preflight checks outbound authorization and identity-notice
acknowledgement before preparing image inputs or making an extra request. The
admitted turn supplies its actual selected provider, original deadline and
remaining token/money allowance. Supported physical transports reserve each send
and retain unknown liability across timeout or cancellation. A main-turn decision
alone is not a reusable permit for this additional request.

Preparation and sending obey cancellation and the original deadline. A valid
report requires status `ok`, a finite confidence of at least 0.60 and a nonempty
summary. Its context remains untrusted user content; the recorded original input
is preserved. Refusal, incomplete reports and unsupported transports keep the
existing uncertainty fallback. Non-image messages retain their normal path.

The terminal owner retains auxiliary observations and their physical accounting
scope. Aggregate vision traces do not create a second cost charge. This candidate
still requires real scoped validation and fixed-budget acceptance.

## WASM channels

With `wasm-plugins` compiled and `[plugins] enabled = true`, trusted plugins with
one `type = "channel"` capability join the channel supervisor as `wasm:NAME`.
They use `prx:plugin/channel-exports@0.1.0` `send` and `poll`, described in the
[plugin developer guide](plugin-developer-guide.md). Inbound senders require an
exact entry in the trusted manifest's comma-separated `config.allowed_users`;
an empty list admits nobody, and `*` is an explicit wildcard. The host supplies
channel identity and timestamps. Standard inbound processing and outbound policy
still apply. Existing channel proxies follow atomic plugin reloads; adding a
new channel name requires restarting the channel supervisor.

### Outgoing media pattern failures

Outgoing media extraction returns an error if its built-in pattern cannot compile.
Channel delivery stops on that error so raw media markers are never sent as a fallback.
