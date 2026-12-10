# Tool Schema and Child Capability Parity

Status: implementation in progress and acceptance contract
Date: 2026-09-12

## Implementation status

Completed in version 0.8.110:

- canonical schema construction, validation, retry diagnostics, and registry
  admission checks;
- action-specific schema migration for the native multi-action surfaces listed
  below;
- preflight rejection before runtime scope and approval injection (published in
  0.8.110 but only reachable from tests until 0.8.123, see below);
- task/process selection parity for multiple aliases exported by one dynamic
  router;
- on-demand dynamic discovery before resolving explicit child allowlists;
- reconstruction and startup verification of general process-worker tools,
  including orchestration, messaging, image, configuration, Gateway, Skill,
  MCP, WASM, Hook, memory, network, and scheduling surfaces.

Completed in version 0.8.111:

- audited the 54 static public names and the three bounded dynamic alias
  families, which can produce a maximum of 150 public names;
- aligned alternative and action-specific contracts for document ingest,
  image input, profile updates, memory and document identifier aliases,
  Composio connect/execute, channel and daemon messaging, Xin update, and cron
  one-shot scheduling;
- aligned declared bounds and enums for memory search, HTTP requests, Pushover,
  and proxy configuration;
- added canonical validation for schema-valued `additionalProperties` and
  exclusive action alternatives;
- routed both Gemini native-tool serialization paths through the shared Gemini
  schema projection.

Completed in version 0.8.123:

- runtime enforcement of the canonical contract on the production execution
  path: `ToolExecutionService::execute` validates every native, skill, MCP alias
  and WASM plugin call against its own descriptor schema before approval and
  before executor dispatch, and audits the rejection;
- removal of the root `required` discriminator from tools whose executor applies
  a default action, so enforcement does not reject previously valid calls and an
  omitted action is still held to its action contract;
- per tool-name/schema-fingerprint compilation of contracts, so validating every
  call does not re-derive rules from the schema document.

Remaining architecture work:

- seal the exact parent public capability snapshot and schema hashes into the
  worker manifest;
- add the authenticated parent broker for live parent-owned capabilities;
- compare parent, task-child, and process-child catalogs before the first model
  request;
- complete deployed fullscreen-TUI acceptance across the matrix in section 8.

## 1. Problem statement

PRX exposes native tools, Skills, MCP tools, WASM tools, hook controls, session
controls, channel actions, and runtime controls to language models. Two contracts
must hold across every agentic entrypoint:

1. A tool schema must describe every executable public operation, including the
   parameters required by the selected operation.
2. A child agent must inherit the parent's effective capabilities by default.
   Isolation may restrict authority, lifetime, workspace, or recursion depth, but
   must not silently replace the capability set with a smaller unrelated set.

The current implementation violates both contracts. Most multi-action schemas
only require the discriminator (`action` or `operation`), while executors require
additional fields after dispatch. In-process task children reference the parent's
live registry, but OS-process workers rebuild a base registry from configuration
and therefore lose entrypoint-owned tools and live handles.

## 2. Terminology

- **Tool implementation**: one Rust `Tool` object capable of executing one or
  more public tool names.
- **Public tool**: one `ToolSpec` name visible to a model. Dynamic MCP and WASM
  aliases are public tools even when one router executes them.
- **Action contract**: the discriminator value and its required parameters,
  parameter constraints, and accepted defaults.
- **Capability manifest**: the immutable, request-local inventory of public tool
  specs and execution locations available to a parent turn.
- **Local capability**: executable inside the worker from sealed configuration.
- **Parent capability**: requires a live object owned by the parent process and
  is invoked through authenticated IPC.
- **Authority**: whether the caller may perform an operation. Capability
  inheritance never bypasses security policy, approval, scope, or depth limits.

## 3. Required invariants

### 3.1 Schema invariants

1. Every advertised public tool has an object schema.
2. Every executor-required input is represented by the advertised schema.
3. Multi-action tools declare discriminator-specific requirements.
4. The same action contract drives provider advertisement and runtime preflight.
5. Runtime validation checks types, enums, nested required fields, and conditional
   requirements before invoking the executor.
6. Validation errors include the action, missing/invalid fields, expected types,
   and a retryable example shape without inventing values.
7. Dynamic MCP/WASM schemas are validated at discovery time. Missing or invalid
   upstream schemas are explicitly marked degraded and receive a safe object
   fallback; they are never treated as verified schemas.
8. Provider-specific schema projection may remove unsupported annotations but
   must preserve required semantics. If a provider cannot express conditional
   requirements, PRX still enforces the canonical contract locally.

### 3.2 Parent/child capability invariants

1. With no explicit allowlist, or with `allowed_tools = ["*"]`, a child receives
   the parent's effective public capability manifest.
2. Explicit allowlists narrow that manifest and may not broaden it.
3. `transcript_history_lookup` is added when context recovery requires it.
4. Dynamic aliases preserve public names, descriptions, schemas, and execution.
5. Task and process modes expose the same public capability names for the same
   parent turn, except capabilities explicitly declared parent-only by policy.
6. Parent-only tools are callable through a parent broker when safe; otherwise
   they appear as unavailable with a deterministic reason rather than silently
   disappearing.
7. Recursion is governed by `max_depth` and runtime lineage, not by deleting
   delegation tools from the child's catalog.
8. Security scope, approval grants, channel identity, owner/topic/task lineage,
   cancellation, and audit events cross the boundary as sealed data.
9. Tool tiering operates on the assigned task and cannot hide explicitly
   inherited orchestration dependencies. An explicit allowlist is an exposure
   decision, not merely a registry-selection hint.

## 4. Canonical schema design

PRX will add a small schema-contract layer in `src/tools/schema.rs`:

- `ActionRequirement` describes one discriminator value and required fields.
- `with_action_requirements` appends canonical JSON Schema conditional clauses.
- `validate_tool_arguments` evaluates the canonical subset used by PRX before
  executor dispatch.
- `format_argument_validation_error` produces structured, model-retryable
  diagnostics.

The supported canonical subset is deliberately small and auditable:

- object `properties`
- root and nested `required`
- scalar and union `type`
- `enum` and `const`
- `anyOf` and `oneOf`
- `allOf` containing `if.properties.<discriminator>.const|enum` plus
  `then.required`
- array `items`
- string and array lengths
- numeric bounds
- `additionalProperties: false`

Complex business validation remains in executors. The contract layer prevents
calls that are structurally impossible and keeps error recovery deterministic.

Initial migration covers every multi-action native surface:

- `xin`
- `cron`
- `sessions_spawn`
- `subagents`
- `skills_manage`
- `hooks_manage`
- `wasm_plugins_manage`
- `gateway`
- `nodes`
- `mcp`
- `composio`
- `message_send`
- TUI `managed_session`
- TUI `chat_schedule`

`proxy_config` accepts partial global updates, but `set` with
`scope="services"` requires a non-empty `services` object. Its schema also
rejects the removed `clear_env` field and constrains `scope` to executable
values.

Future multi-action tools must declare action requirements in the same change
that introduces executor branches.

### 4.x Registry drift during a root turn

The catalog a root publication pins is a snapshot, while some tools publish
live specs (`skill_execute` lists the installed skills, MCP refreshes). When the
live registry differs from the pinned catalog during a turn, the turn continues
on its pinned surface and its one service: nothing is rebuilt mid-turn and the
budget, recovery and trace state are untouched. One info line per turn records
the catalog generation.

Freshness is checked per tool, not per registry. At publication the turn
surface stores, for each published name, a digest of that tool's exact live
definition: its descriptor and its dispatch binding (destination and epoch),
read through the same resolution that dispatch uses. Each call recomputes the
digest of the called tool only. An equal digest admits the call; a different or
missing digest, or a tool that is no longer available, refuses that call with
`tool '<name>' changed during this turn (the skill catalog or its backend
changed); it is available again from the next turn. Finish this turn without
it.` A change to one tool therefore refuses only that tool: after a skill
install, update, repair or file edit, `shell`, `file_*`, `skills_manage` and
`skills_list` keep working in the same turn, while `skill_execute`,
`skill_read` and `skill__*` aliases whose own definitions changed are refused
until the next turn. A call never runs under a definition other than the one
the model was shown for that tool. A digest that cannot be computed at
publication publishes no tools for the turn; one that cannot be computed at
call time refuses that call. A call to a name the live registry no longer has
and that was never published returns the ordinary unknown-tool result. The service is not reused
for the next turn: the chat, gateway and channel owners compare the live
registry at the turn boundary and publish again, and each scheduled run builds
its own service. The checks that stay exact are the service and actor identity of
a turn, every check across the worker-process boundary (manifest verification
and child parity), child publication, and the check made right after a catalog is
built.

## 5. Capability inheritance design

### 5.1 Task mode

Task mode continues to proxy the parent's live `Arc<dyn Tool>` registry. The
selection layer preserves every public spec exported by an inherited root tool.
Explicit allowlists may name root tools or multiple dynamic aliases from the
same router. Delegation tools remain present; depth enforcement is performed
when executing them.

### 5.2 Process mode

The parent snapshots the effective public `ToolSpec` catalog into the sealed
worker manifest. Each entry records an execution location:

- `worker_local`: the worker reconstructed an equivalent public tool.
- `parent_proxy`: execution must be sent to the parent-owned tool instance.
- `unavailable`: policy deliberately refuses the capability and supplies a
  reason.

The worker compares its reconstructed local catalog with the manifest before the
first model request. Missing parent capabilities cannot be silently ignored.

A parity failure names the first entry that failed and the comparison, with no
argument or schema content: `catalog and execution registry differ: tool
'<name>' (<reason>)`, or `catalog and execution registry differ (<reason>)`
when no single entry is at fault. The reasons are `missing` (no entry or no
live executor for the name), `generation` (the sealed reference or manifest
belongs to another catalog generation), `fingerprint` (the sealed reference's
schema fingerprint differs from the catalog entry), `unavailable` (the entry is
unavailable or not configured), `descriptor` (the live descriptor differs from
the catalog entry), `binding` (the live dispatch binding differs), `argument`
(a skill or node entry's dispatch argument no longer matches its root),
`authority` (the scope, manifest or publication authority did not verify) and
`drift` (a root publication's live registry moved on). A child refusal logs the
same name and reason at WARN.

The manifest also carries the published surface the parent decided for the
worker (allowed, hidden and direct names) inside its sealed `call_context`
(see `docs/unified-turn-context.md`). The worker publishes exactly that surface;
it does not read the tool tiering from its own configuration. The parity check
above is unchanged.

For dynamic MCP aliases, the sealed `ProcessCatalogSnapshot` carries each
entry's canonical effective server-configuration digest and the parent's runtime
counters (`state_epoch`, `server_generation`) alongside `binding_digest`. A
process worker seeds its uninitialized `McpTool` with that authenticated
baseline so its initial discovery aligns with the parent's sealed
`binding_digest` if and only if the worker's canonical effective server
configuration matches the parent's sealed digest bit-for-bit. The baseline is
one-shot and consumed on initial discovery: any config drift, schema drift, or
subsequent in-process refresh or tool-list change inside the worker advances the
counters and fails parity or dispatch with `binding` / `StaleCapability`.

Parent-proxy execution uses a bidirectional framed protocol separate from final
human-readable output. Each request carries run id, tool call id, public tool
name, arguments, sealed scope, and cancellation identity. The parent resolves
the name against the exact frozen registry used to build the manifest, applies
normal runtime validation and security gates, executes it, records ordinary tool
events, and returns a `ToolResult` frame.

The first implementation may classify inherently interactive TUI operations as
unavailable in process mode, but the mismatch must be explicit and testable.

## 6. Exposure and routing

Capability inheritance and intent-based prompt-size optimization are separate:

- inherited/default capabilities establish what the child may use;
- intent routing chooses the initial advertised subset;
- explicit task instructions and explicit allowlists force the named capability
  category into the advertised subset;
- after a structural tool error, the retry keeps the failed tool advertised;
- orchestration routing uses language-independent semantic intent signals. It
  does not depend on hard-coded phrases from any specific natural language.

## 7. Security requirements

- The worker never receives a reusable parent-wide bearer credential.
- Capability manifests are covered by the existing worker HMAC.
- Parent-proxy requests are accepted only on the private child pipe for the
  active run and only for names in that run's manifest.
- Runtime arguments supplied by the model cannot forge trusted scope or approval
  fields; the parent injects those fields after stripping untrusted copies.
- Channel sends, configuration mutation, process control, and destructive file
  operations retain their current approval and resource gates.
- Cancellation terminates both the worker call and any parent-proxied operation.

## 8. Verification matrix

### 8.1 Automated contract tests

- Enumerate every registered static and dynamic public `ToolSpec`.
- Validate canonical schema syntax and provider projections.
- For every action contract, test one valid argument object and one object
  missing each required field.
- Assert that runtime preflight refuses invalid calls before executor side
  effects.
- Assert schema/action parity for all migrated tools.

`tools::schema::action_contract::assert_action_tool_contract` is the executable
form of that parity assertion. It reads the action enum off the published
schema and fails unless the tool-list description, the `action` parameter's own
description, and the description of every parameter an action cannot be called
without each name that action. Nothing about it is hand-maintained: the pairs
come from the schema's own conditional-required clauses, so adding an action or
rewriting a description without naming it turns the test red.

As of 0.8.140 all sixteen action-dispatched surfaces are wired to it, each from
a test in its own module whose name ends in `action_tool_contract` (the five
wired in 0.8.133 keep their original test names):

| Tool | Module |
| --- | --- |
| `xin` | `src/tools/xin.rs` |
| `cron` | `src/tools/cron.rs` |
| `message_send` (channel and daemon schemas) | `src/tools/message_send.rs` |
| `sessions_spawn` | `src/tools/sessions_spawn/tool.rs` |
| `wasm_plugins_manage` | `src/plugins/runtime.rs` |
| `mcp_call` | `src/tools/mcp.rs` |
| `gateway` | `src/tools/gateway.rs` |
| `skills_manage` | `src/tools/skills.rs` |
| `composio` | `src/tools/composio.rs` |
| `nodes` | `src/tools/nodes.rs` |
| `subagents` | `src/tools/subagents.rs` |
| `proxy_config` | `src/tools/proxy_config.rs` |
| `chat_schedule` | `src/chat/scheduled_input.rs` |
| `managed_session` | `src/chat/managed_session.rs` |
| `hooks_manage` | `src/hooks/mod.rs` |

A new action-dispatched tool is expected to add its own `action_tool_contract`
test in the same change that introduces the executor branches.

### 8.2 Parent/child parity tests

- Compare parent, task child, and process child public names and schema hashes.
- Exercise one static tool, one Skill tool, one MCP alias, one WASM alias, one
  memory tool, one Xin/cron operation, and one parent-proxied entrypoint tool.
- Verify explicit allowlists narrow both task and process modes identically.
- Verify recursive delegation is available but refused at configured depth.
- Verify scope, approvals, cancellation, audit events, and transcript recovery.

### 8.3 Live acceptance

All final agentic acceptance runs use `prx chat` TUI and record tool arguments,
tool results, observable side effects, session history, and daemon logs. Coverage
includes Skills and Office artifacts, MCP browser, WASM, different child models,
self-planning, scheduled tasks, execution, analysis, allocation, architecture,
audit, and decisions. TUI success does not substitute for configured Gateway or
IM delivery tests; credential-less channels remain explicitly unverified.

## 9. Delivery phases

1. Canonical validator and error recovery.
2. Migrate every multi-action schema and add parity tests.
3. Fix task-mode public-name inheritance and explicit exposure semantics.
4. Add capability manifest comparison for process workers.
5. Add parent tool broker for non-reconstructible capabilities.
6. Run focused tests, full locked test suite, release build, atomic deployment,
   doctor, and TUI end-to-end regression.

## 10. Rollback

Each phase is kept in a separate commit. The canonical validator can be reverted
without changing executor behavior. Process capability manifests are versioned;
workers reject unsupported versions rather than falling back. The parent broker
is additive and process mode can be returned to local-only reconstruction by
reverting its commit without affecting task mode.
