# Built-in execution contract baseline

These JSON documents pin the complete built-in schemas published at commit
`4c61e2a9`, before FINDING 111 flattened their provider-facing roots. Tests compare
the current private execution contracts with these independent documents before
running invalid-input probes. Changing the implementation and its generated
probe corpus together cannot change this baseline.

All 20 schema construction expressions were checked against `4c61e2a9` before
evaluating them for capture; the schema construction helpers were unchanged.
`skills_manage_lifecycle.json` also pins the lifecycle-enabled variant.
`sessions_spawn.json` uses the existing schema fixture with no configured named
agents. Configured agent names affect its description; they do not change its
validation rules. Both configuration-dependent contracts cache per instance;
other contracts cache statically.

These are historical fixtures. Any intentional contract change requires an
explicit compatibility decision and a separately explained golden update.

On 2026-11-01 `wasm_plugins_manage` gained two optional string properties,
`expected_sha256` and `expected_manifest_sha256`. They are not conditionally
required. The schema sets `additionalProperties` to false, so a caller that
passes the hashes the operator reviewed would be rejected unless the properties
are declared. Install and update compare a present value with the bytes read
in the call that records trust. Both this execution golden and
`published/wasm_plugins_manage.json` include the properties. The baseline
identifiers `4c61e2a9` and `4d107353` stay as the messages on the assertions.

The `published/` documents pin the flat provider-facing schemas accepted at
`4d107353`. They were derived once from the historical contracts by removing only
the root `allOf`, `anyOf` and `oneOf` keys, matching that commit's publication
rule. Tests compare actual `parameters_schema()` output with these fixed files;
they never regenerate expected output through `publish_flat_schema`. All 20
tools and the lifecycle-enabled variant are pinned, including descriptions,
aliases, types and unconditional requirements. The execution goldens stay the
comparison target, including the explained `wasm_plugins_manage` update above.

On 2026-11-29 seven execution goldens and their `published/` documents were
updated to contract changes that landed on purpose; each `published/` document
is again the execution golden without its root `allOf`, `anyOf` and `oneOf`:

- `hooks_manage`: the `event` enum names the envelope events added by
  `13f5a8eed` (session, turn, approval, child, reduction, schedule, budget and
  hook-failure events).
- `cron`: optional `context` (`task`, `fresh`) and `deliver` (`note`,
  `message`, `none`), and the `patch` description that names them
  (`7ae8c46c7`).
- `xin`: the same `context` and `deliver` properties, which also satisfy the
  `update` requirement (`7ae8c46c7`).
- `mcp_call`: actions `resources`, `read`, `subscribe` and `unsubscribe`, the
  `uri` property and the conditional requirements for them (`646cfca81`).
- `proxy_config`: `http_proxy`, `https_proxy` and `all_proxy` accept `null`,
  which clears the value like an empty string (`bb95895d5`).
- `sessions_spawn`: optional `brief` and `references` for `spawn` and
  `continue` (`31a54044d`), and `transcript` for `history` (`145664dcb`).
- `subagents`: the `status` filter gains `cancelled` (`e61aaa7e1`).

On 2026-11-30 both `mcp_call` documents were updated again for the MCP client
modules of protocol 2026-07-28:

- `mcp_call`: action `respond`, the `handle` and `responses` properties and
  the `respond` requirement (input requests, `eceb374d7`).
- `mcp_call`: action `task`, the `task_id` and `op` properties, the
  `background` flag of `call`, the `task` requirement and the `server`
  description that names it (tasks extension).

On 2026-12-09 both `cron` documents were updated so `delete_after_run`'s
description documents that `'once'` defaults `delete_after_run` to `true` and
retains the job and run history when `delete_after_run: false` is set. Both
`xin` documents were also updated to move `minLength: 1` on `task_id`,
`goal_id` and `step_id` out of the root `properties` object and into the
action-specific `then` clauses of `xin.json` (including `runs`'s `anyOf`
branches), so flat-schema callers can pass `""` for unused sibling IDs while
every action still requires its target ID to be non-empty.
