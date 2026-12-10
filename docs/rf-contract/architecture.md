# rf contract: architecture

How a Ramflux (rf) client reaches PRX. Two transports carry two different
kinds of traffic, and a feature belongs to exactly one of them.

## What goes over the bridge

Conversations run over the bridge channel, `src/channels/ramflux/`: a
newline-delimited JSON-RPC 2.0 connection on a same-user Unix socket between
PRX and a local `ramflux-agent-host`. The host owns the ramflux keys, the
signing and the transport; PRX owns the model, the tool loop and the memory.
Each enabled named agent that carries an `rf_account_id` has its own channel
instance and its own socket.

- Messages: `inbound.message`, `inbound.surface_action`, `inbound.task_event`,
  `inbound.message_deleted`, `inbound.control`, `turn.cancel`, and the replies
  `reply.text`, `reply.surface`, `reply.typing`, `reply.task_update`.
- Progress: `turn.status` (`started`, `thinking`, `tool_running`,
  `awaiting_approval`, `done`, `failed`) and `tool.event`.
- In-turn approvals: `approval.request`, `approval.decision`,
  `approval.resolved`. Nothing is asked at autonomy level `full`.
- Attachments: `attachment.fetch` for inbound files and `reply.attachment`
  for files the agent attaches, inline or as files in the connection's
  `object_dir`.
- Replay: replayable frames are sealed, stored and sent again after the next
  `bridge.hello`.

The bridge conversation history is read from the session log, and bridge
sessions stay off the gateway sync journal.

## What stays on the gateway HTTP API

The gateway API (`/api`) keeps everything that is not a conversation turn:

- Agent management: `GET /api/agents`, `PUT` and `DELETE /api/agents/{name}`,
  the agent catalog and the main agent's readback. An agent write also
  reconciles the bridge instances.
- Policy: per-agent limits, approval presets and the capability list
  (`GET /api/capabilities`).
- Catalog: models, providers and their declared capabilities.
- Erase: history erase and the agent memory purge. The purge also erases the
  bridge data of the agent's current account and of every account it named
  before.
- The sync stream: `GET /api/sync/snapshot` and the durable
  `GET /api/sync/ws` for conversations that run through the gateway.

## Diagram

```text
 Ramflux client
      |
 ramflux-agent-host  (keys, signing, transport)
      |                         |
      | Unix socket (bridge)    | HTTP /api (gateway)
      |  messages, progress,    |  agent management, policy, catalog,
      |  approvals, attachments |  erase, sync stream
      v                         v
 +------------------------------------------------+
 | PRX: bridge channel src/channels/ramflux/      |
 |      gateway API                                |
 |      one turn engine, one session log          |
 +------------------------------------------------+
```

Contract changes are announced before the code changes. The frames and
fields of the bridge are in [bridge.md](bridge.md); the tokens each side
advertises are in [capability-tokens.md](capability-tokens.md).
