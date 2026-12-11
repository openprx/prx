# Configuration

OpenPRX uses `~/.openprx/config.toml` as the main configuration file.

Turn work has several independent owners. Do not treat the advisory decision
engine as owning everything:

- **Prompt recall** is independent scoped recall (owner, workspace, session). It
  is not selected by the decision engine.
- **Tool surface** is built by the surface owner: registry ∩ ACL ∩
  `always_exclude` / channel exclusions ∩ catalog eligibility.
  The surface is built even when the advisory engine is off. Authorized search
  stays available when deferred tools exist, including for brief inputs.
- **Targeted gateway turns** (`[gateway] targeted_agents`, default `true`) use
  a named memory partition (`name` + incarnation), not Main's history. Set
  it to `false` to refuse named targets.
- **Advisory decision engine** (`[decision_engine]`, default `enabled = false`)
  only advises; there is no `[causal_tree]` table any more.
- **Recovery** needs the workspace database together with its `.recovery_keys`
  and the runtime key (`self/runtime/runtime.key`). Keep those backups together.

For the engine, turn gates, approvals and restart recovery, see the
[decision engine reference](decision-engine.md).

The engine only advises. Every turn opens without a prediction hop, whether the
engine is on or off: the serving model chooses tools from the published surface,
and an enabled engine adds at most a brief. The engine never selects, delegates,
retrieves, clarifies or refuses on its own, so a `refuse` or `clarify` prediction
does not change the turn. Its analysis is charged to the turn's own budget and is
skipped when that budget is tight; the request is never refused because of it.
Advisory inference requires `[decision_engine] enabled = true`.

The embedded [model catalog](model-catalog.md) owns declared request parameter
defaults and model levels. The existing Codex reasoning override remains an
explicit caller value; the resolver applies the selected model's constraints.
`runtime.codex_reasoning_effort` accepts `none`, `minimal`, `low`, `medium`,
`high`, `xhigh`, or `max`; invalid values fail typed validation when configuration
loads. With no override, known Codex models now use `medium` effort instead of
`xhigh`. Unknown Codex models retain `medium` verbosity and `xhigh` effort.
Kimi Code's temperature constraint follows its selected model, without inferring
model support from the endpoint URL. These changes do not write configuration.

## Partial Sections

Configuration sections accept partial settings: omitted fields with documented
defaults take those values, so `[autonomy]` with only `level = "full"`,
`[memory]` with only `backend = "sqlite"`, or a `[channels_config.telegram]`
entry without its parent section's `cli` setting can load. Integration entries still require
credentials, endpoints, identities, and explicit allowlists where no safe default
exists. An empty `config.toml` parses with `default_temperature = 0.7`;
omitted `default_provider` and `default_model` remain unset so saving does not
pin a release catalog default. Autonomy defaults are open: `workspace_only = false`
and `forbidden_paths` is empty; a limit exists only when the operator writes it.
A `[causal_tree]` table is
refused at load as an unknown configuration path; delete it and set the turn
limits under `[decision_engine]` (see
[the decision engine](decision-engine.md#configuration)).

## Section index

Every omitted field takes the default in this index. Nested structs use the
same omitted-field defaults. `workspace_dir` and `config_path` are computed
and are not written. Each state directory also carries a path-independent
workspace identity in `<workspace_dir>/memory/workspace-id` (one UTF-8 line,
1–512 bytes, mode `0600`, not a TOML key). On write-capable startup, PRX reads
that file if present; if absent and `memory/brain.db` exists, it adopts the
stored identity from existing Main incarnations and memories (choosing the
candidate with the most `memories` rows when multiple exist, or failing on a
tie without writing); otherwise it mints a fresh `ws-<uuid-v4>` and writes it
once atomically (concurrent first starts converge on the winning file).
Read-only commands resolve the identity without writing to disk. At startup,
if `memory/brain.db` already contains Main incarnations and none carries the
value in `workspace-id`, startup fails with a cross-check message naming the
stored identity and the file. Moving or restoring a state directory preserves
its identity; copying a state directory creates a clone carrying the same
identity with its own database and ingress lock directory. `enabled` keys
listed under Removed Configuration Keys and the module-gate family are absorbed
on load; they are not live switches.

### Root keys

| Key | Default |
| --- | --- |
| `default_provider`, `default_model` | unset (do not pin the catalog) |
| `default_temperature` | `0.7` |
| `api_key`, `api_url` | unset |
| `model_settings` | `{}` |
| `agents` | `{}` |
| `identity_bindings`, `user_policies`, `model_routes`, `embedding_routes` | `[]` |

### Tables

| Section | Keys and defaults |
| --- | --- |
| `[observability]` | `backend = "none"`; `otel_endpoint` unset; `otel_service_name` unset (collector name `"prx"` when backend is `otel`) |
| `[autonomy]` | `level = "full"`; `workspace_only = false`; `forbidden_paths = []` (both apply below `full` only); `max_cost_per_day_cents` unset (no ceiling); `acknowledge_unrestricted_profile` accepted and ignored; `[autonomy.scopes] default = "allow"`, `rules = []`, `assign_owners = []`. A rule may set `user`/`channel`/`chat_type` and `tools_allow`/`tools_deny`/`send_allow`/`send_deny`/`assign_allow`/`assign_deny` (all empty when omitted) |
| `[runtime]` | `kind = "native"`; `shell_env_allowlist = []`; `managed_cgroup_root` unset; `reasoning_enabled` unset; `codex_stream_idle_timeout_secs` unset; `codex_reasoning_effort` unset; `max_blocking_threads` unset (derived, floor 2048); `long_task_warn_secs` unset (900); `idle_hang_secs` unset (off) |
| `[runtime.docker]` | `image = "alpine:3.20"`; `network = "none"`; `memory_limit_mb = 512`; `cpu_limit = 1.0`; `read_only_rootfs = true`; `mount_workspace = true`; `allowed_workspace_roots = []` |
| `[reliability]` | `provider_retries = 2`; `provider_backoff_ms = 500`; `fallback_providers = []`; `acknowledge_single_provider_risk = false`; `api_keys = []`; `model_fallbacks = {}`; `channel_initial_backoff_secs = 2`; `channel_max_backoff_secs = 60`; `scheduler_poll_secs = 15`; `scheduler_retries = 2`; `provider_stall_secs = 120`; `provider_read_timeout_secs` unset (off); `provider_silence_notice_secs = 60`; `provider_wait_max_secs = 600` |
| `[reliability.circuit_breaker]` | `enabled = true`; `failure_threshold = 5`; `open_secs = 30`; `max_open_secs = 300` |
| `[scheduler]` | `max_tasks = 64`; `claim_lease_secs = 90` |
| `[agent]` | `compact_context = false`; `read_only_tool_concurrency_window = 2`; `priority_scheduling_enabled = false`; `low_priority_tools = ["sessions_spawn", "delegate"]`; `[agent.prompt] share_host_identity = true`; `profile` unset; `tool_approvals = {}` |
| `[agent]` roster keys | `profile` (`[agent.profile]`): Main's display metadata, the same shape and bounds as `agents.<name>.profile`; unset means none. `tool_approvals`: Main's per-tool approval preset, the same shape as `agents.<name>.tool_approvals`; empty means every tool asks |
| `[agent.compaction]` | `mode = "switch"`; `reserve_tokens = 4096`; `keep_recent_messages = 12`; `max_context_tokens = 128000` |
| `[agent.compaction]` mode values | `mode` accepts `off` and `switch` (default `switch`). The removed values `safeguard` and `aggressive` load as `switch` with a warning, and a config written back is saved as `switch` |
| `[agent.compaction]` window rules | `reserve_tokens` is an upper bound: the reply reserve used is `min(reserve_tokens, window / 4)`, and the reply reserve plus the measured tool surface never exceed `window / 2` (never below `reserve_tokens` itself). `keep_recent_messages` is an upper bound on the messages a `switch` keeps word for word: the newest messages are kept while together they stay within `min(window / 4, (window - reserve) / 2)` tokens, and the newest message is always kept, so a short history of large messages is folded. `max_context_tokens` is the window. The hard input limit of a request is `max_context_tokens` minus that reserve, so on a small window the limit can be half the window: with `max_context_tokens = 16000` a reply reserve of 4096 plus a tool surface of 3904 tokens or more reaches the `window / 2 = 8000` cap, giving `hard_limit = 8000` and a warning threshold of 85 percent of it (6800). This is intended (`reserved_budget_config` in `src/agent/budget_inputs.rs`) |
| `[agent.compaction]` hard limit and threshold | `max_context_tokens` is the whole window. The hard limit of the history is `max_context_tokens - R`, where `R` is the reply reserve plus the decision slice plus the measured tool surface under the cap above; the warning threshold is 0.85 of the hard limit. The decision slice is the share of the input window every turn holds for decision work, whether or not `[decision_engine]` is enabled: `min((max_context_tokens - reserve_tokens) / 8, 8192)`, also capped by `[decision_engine] token_ratio_limit` times that window (`DecisionTokenReservation` in `src/cost/estimate.rs`). With `max_context_tokens = 30000`, `reserve_tokens = 4096` and a tool surface of 3217 tokens the slice is 3238 and the hard limit `30000 - (4096 + 3238 + 3217) = 19449`. With `max_context_tokens = 16000`, the default `reserve_tokens = 4096` (reply reserve `min(4096, 4000) = 4000`) and a tool surface of 4000 tokens or more (the sum is capped at `window / 2 = 8000`), the hard limit is `16000 - 8000 = 8000` and the warning threshold is `6800`. The history is compared with these numbers by an estimate: the local count of the history plus the tool surface, scaled by the ratio of the provider's reported input tokens to the local count of the last request (used only between 0.800 and 1.600, and only for requests of at least 500 tokens), plus a margin of 2% (at least 16), less the tool-surface reserve. Before the first response, after a response with no reported usage or an unusable ratio, or when the system prompt, the tool surface or the model changed, the local estimate alone is used. No limit is added by this: a request still over the window after the reduction steps is sent and the provider-overflow recovery handles it. At the first request of each process, if the hard input limit minus the system prompt and the tool surface leaves less than the kept-recent token budget, one WARN logs the window, the hard limit and the system-plus-tool tokens (counts only); nothing is refused or trimmed for it |
| `[sessions_spawn]` | `default_mode = "task"`; `process_memory_strategy = "shared_fabric"`; `worker_workspace_root` unset; `cleanup_on_complete = true` |
| `[chat]` | `max_concurrent_visible_turns = 1` (one visible turn at a time; a prompt sent while a turn runs is queued and starts when it ends; set 2 or more to run turns concurrently); `awareness_enabled = true` (live operational state surfaced in `/status` and the `Alt+A` / `/aware` read-only operational drawer, optional 1-row top `INSTANCE` overview ribbon pinned via `/aware on`, loopback `/api/awareness/ws` subscription via `0600` `awareness.token`, and bounded `<= 200`-token `mode="data_only_not_instructions"` turn-boundary operational delta notes; set `false`, export `PRX_DISABLE_AWARENESS=1`, or run `/aware off` to disable with zero background tasks or chrome rows) |
| `[chat.daemon]` | `url = ""` (derived from `[gateway]`); `token = ""` |
| `[self_system]` | `fitness_interval_hours = 24` (accepted, unused for scheduling); `evolution_interval_hours = 24`; `evolution_config_path` unset; `evolution_debug_raw = false`; `evolution_judge_timeout_secs = 180`; `evolution_model_max_tokens = 16384`; `evolution_model_max_micro_usd = 0` |
| `[self_system.fitness]` | `auto_run = true`; `timezone = "UTC"`; `run_at = "00:10"`; `retention_days = 180`; `max_backfill_days = 7`; `min_samples = 5`; `min_coverage = 0.60` |
| `[skills]` | `open_skills_dir` unset (`$HOME/open-skills` when used); `openclaw_skills_dir` unset (`$HOME/.openprx/openclaw-skills/` when used); `github_token` unset (unauthenticated discovery); `sync_repositories = ["https://github.com/besoeasy/open-skills", "https://github.com/openclaw/openclaw"]` |
| `[skill_rag]` | no keys; the skill catalog is published whole. `top_k` is removed (accepted with a warning and ignored) |
| `[plugins]` | `enabled = false` |
| `[skills_lifecycle]` | `enabled = false`; `mode = "draft_only"`; `owner_scope` required when enabled; `storage_dir = "self/skill-lifecycle"`; `require_holdout = true`; `min_cases_floor = 3`; `max_concurrent_evaluations = 1`; `max_proposals_per_cycle = 1`; `max_edit_tokens = 300`; `max_edit_fraction = 0.20`; `allow_executable_proposals = false`; `suites = []` |
| `[[model_routes]]` | `hint`, `provider`, `model` required; `api_key`/`credential_ref` unset; flattened model settings |
| `[[embedding_routes]]` | `hint`, `provider`, `model` required; `dimensions` unset; `api_key`/`credential_ref` unset |
| `[query_classification]` | `rules = []`. A rule: `hint` required; `keywords = []`; `patterns = []`; `min_length`/`max_length` unset; `priority = 0` |
| `[task_routing]` | `default_intent = "simple"`; `rules = []`. A rule: `keywords = []`; `intent = "simple"`; `model_hint`/`sub_agent_model` unset; `priority = 0` |
| `[router]` | `alpha = 0.0`; `beta = 0.5`; `gamma = 0.3`; `delta = 0.1`; `epsilon = 0.1`; `knn_min_records = 10`; `knn_k = 7`; `models = []`. A model: `model_id`/`provider` required; `cost_per_million_tokens = 0`; `max_context = 1000000`; `reserved_output_tokens` unset; `latency_ms = 2000`; `categories = []`; `elo_rating = 1000`. See [router.md](router.md) |
| `[smart_group]` | `classifier_provider = ""`; `classifier_model = ""`; `classifier_timeout_secs = 5`; `classifier_temperature = 0.0`; `classifier_max_context_messages = 3` |
| `[heartbeat]` | `interval_minutes = 30`; `active_hours = []` (always active; `[start, end]` local hours keeps HEARTBEAT.md tasks from starting outside the window); `prompt = "Check HEARTBEAT.md and follow instructions."` |
| `[xin]` | `interval_minutes = 5` (maintenance cadence: HEARTBEAT.md reconcile, cleanup, progress log; work is dispatched on every store write and at least once a second); `stale_timeout_minutes = 60` (task lease length); `step_retry_backoff_secs = 10` (first wait before a failed goal step is retried, doubling per failure; `0` retries at once); `step_retry_backoff_max_secs = 900` (longest wait); `in_process_scheduler = true` (`prx chat` runs the Xin dispatcher itself while no live daemon serves the workspace; `false` leaves all Xin work to a daemon). `adopt_legacy_tasks` is removed |
| `[cron]` | `max_run_history = 50` |
| `[channels_config]` | `cli = true`. Optional tables below. `[channels_config.matrix]` is removed. Channel credentials have no safe default |
| `[channels_config.telegram]` | `bot_token` and `allowed_users` required; `stream_mode = "off"` (`"partial"` to edit a draft); `draft_update_interval_ms = 1000`; `interrupt_on_new_message = false`; `mention_only = false`; `group_reply_mode` unset (derived from `mention_only`: `true` → `"mention-only"`, `false` → `"off"`; set `"smart"` for model-decided group replies) |
| `[channels_config.discord]` | `bot_token` required; `guild_id` unset; `allowed_users = []`; `listen_to_bots = false`; `mention_only = false`; `group_reply_mode` unset (same derivation as telegram) |
| `[channels_config.slack]` | `bot_token` required; `app_token` unset; `channel_id` unset; `allowed_users = []`; `mention_only = false` |
| `[channels_config.mattermost]` | `url` and `bot_token` required; `channel_id` unset; `allowed_users = []`; `thread_replies` unset (runtime `true`); `mention_only` unset (runtime `false`) |
| `[channels_config.webhook]` | `port` required; `secret` unset |
| `[channels_config.imessage]` | `allowed_contacts` required; `mention_only = false` |
| `[channels_config.signal]` | `account` required; `http_url = "http://localhost:8080"`; `mode` unset (runtime `"rest"`; `"native"` ignores `http_url` and uses `daemon_http_port` or 16866); `cli_path`/`data_dir`/`daemon_http_port`/`group_id` unset; `daemon_mode` ignored; `allowed_from = []`; `ignore_attachments = false`; `ignore_stories = false`; `startup_timeout_ms = 30000`; `dm_policy = "allowlist"`; `group_policy = "allowlist"`; `group_allow_from = []`; `mention_only = false`; `storm_protection.dedupe_ttl_secs = 60`, `min_reply_interval_secs = 2`, `abnormal_threshold = 10`, `abnormal_window_secs = 60`, `breaker_duration_secs = 300` |
| `[channels_config.whatsapp]` | Cloud: `phone_number_id`/`access_token`/`verify_token`; Web: `session_path`. `app_secret`/`pair_phone`/`pair_code`/`ws_url`/`read_pool_size` unset; `allowed_numbers = []` (alias `allowed_from`); `dm_policy = "allowlist"`; `group_policy = "allowlist"`; `group_allow_from = []`; `mention_only = false`; `group_reply_mode` unset (same derivation as telegram) |
| `[channels_config.wacli]` | `webhook_listen = "127.0.0.1:16868"`; `webhook_path = "/wacli"`; `webhook_secret` unset; `allow_unsigned_loopback = false`; `allowed_from = ["*"]`; `cli_path`/`store_dir`/`bot_jid`/`bot_number`/`bot_lid` unset; `self_chat_mode = false`; `outbound_media_workspace_only = false`; `mention_only = false`; `group_reply_mode` unset (same derivation as telegram). Legacy `host`/`port` are refused at load |
| `[channels_config.linq]` | `api_token` and `from_phone` required; `signing_secret` unset; `allowed_senders = []`; `mention_only = false` |
| `[channels_config.nextcloud_talk]` | `base_url` and `app_token` required; `webhook_secret` unset; `allowed_users = []`; `mention_only = false` |
| `[channels_config.email]` | `imap_host`, `smtp_host`, `username`, `password`, `from_address` required; `imap_port = 993`; `imap_folder = "INBOX"`; `smtp_port = 465`; `smtp_tls = true`; `idle_timeout_secs = 1740` (alias `poll_interval_secs`); `allowed_senders = []` |
| `[channels_config.irc]` | `server` and `nickname` required; `port = 6697`; `username` unset; `channels = []`; `allowed_users = []`; `mention_only = false`; `server_password`/`nickserv_password`/`sasl_password` unset; `verify_tls` unset (runtime `true`) |
| `[channels_config.lark]` | `app_id` and `app_secret` required; `encrypt_key`/`verification_token` unset; `allowed_users = []`; `use_feishu = false`; `receive_mode = "websocket"`; `port` unset; `mention_only = false`. `receive_mode = "webhook"` requires `verification_token` at load |
| `[channels_config.dingtalk]` | `client_id` and `client_secret` required; `allowed_users = []`; `mention_only = false` |
| `[channels_config.qq]` | `app_id` and `app_secret` required; `allowed_users = []`; `mention_only = false` |
| `[channels_config.ramflux]` | optional (the bridge runs whenever an enabled named agent carries `rf_account_id`; the table only overrides these defaults); one instance and socket per enabled named agent carrying `rf_account_id` (`<workspace>/ramflux/run/<first 16 hex of sha256(account id)>.sock`; none: no socket); `socket_path` unset (only for an instance without an account); `authorization_mode = "full"` (`full` or `supervised`; the effective mode is the lowest of this, the agent record's `autonomy` and the deprecated optional `bridge.hello.authorization`, which defaults to `full`); `max_in_flight_per_conversation = 1`; `max_bot_hops = 4` (minimum 1; consecutive group turns triggered by headless AI accounts before downgrading to context-only); `on_new_message = "queue"`; `turn_wall_clock_secs` unset (no wall clock; minimum 1 when set); `approval_wait_secs` unset (a supervised decision waits without expiry and `expires_at_ms` is `null`; minimum 1 when set); `encrypt_at_rest = true`; `surface_limits.max_blocks`, `max_actions`, `max_bytes` unset (no limit; minimum 1 when set); `attachment_fetch.max_bytes` unset (each fetch asks for the attachment's declared size; set it to cap every fetch); `allowed_block_types` the built-in surface set (Text, Markdown, Heading, KeyValue, Metric, List, TableFallback, Form, Input, Select, Progress, LogStream, Warning, Error, Success, Approval, ActionGroup, FilePreview, Fallback). There is no `accounts` table: accounts are the `rf_account_id` of named agents (`[agents.<name>]`, written through `/api/agents`), whose prompt, provider and model the instance uses |
| `[memory]` | `backend = "sqlite"`; `auto_save = true`; `acl_enabled = false`; `legacy_conversation_turns_visible = true`; `archive_after_days = 7`; `purge_after_days = 30`; `conversation_retention_days = 3`; `daily_retention_days = 7`; `saved_session_retention_days = 0`; `message_retention_days = 0`; `embedding_provider = "local"`; `embedding_model = "prx-local-hash-v1"`; `embedding_dimensions = 384`; `vector_weight = 0.7`; `keyword_weight = 0.3`; `min_relevance_score = 0.4`; `embedding_cache_size = 10000`; `vector_candidate_cap = 2000`; `auto_hydrate = true`; `sqlite_open_timeout_secs` unset; `sqlite_read_pool_size` unset; `lucid_cmd` unset (`lucid`); `lucid_budget` unset (200); `lucid_recall_timeout_ms = 5000`; `lucid_store_timeout_ms = 3000`; `lucid_local_hit_threshold = 3`; `lucid_failure_cooldown_ms = 60000` |
| `[memory.events]` | `record_user_messages = true`; `record_assistant_messages = true`; `record_tool_events = true` |
| `[memory.semantic]` | `auto_promote_user_messages = true`; `auto_promote_assistant_messages = false`; `min_chars = 30` |
| `[[identity_bindings]]` | `user_id`, `channel`, `channel_account` required; `display_name` unset |
| `[[user_policies]]` | `user_id` required; `role = "guest"`; `projects = []`; `visibility_ceiling = "private"`; `blocked_patterns = []` |
| `[storage.provider.config]` | `provider = ""`; `db_url` unset (aliases `dbURL`, `database_url`, `databaseUrl`); `schema = "public"`; `table = "memories"`; `connect_timeout_secs` unset (15s handshake); `pool_max_size = 32` |
| `[tunnel]` | `provider = "none"`; `cloudflare`/`tailscale`/`ngrok`/`custom` unset. Cloudflare needs `token`; Tailscale `funnel = false`, `hostname` unset; ngrok `auth_token` required, `domain` unset; custom `start_command` required, `health_url`/`url_pattern` unset |
| `[gateway]` | `port = 16830`; `host = "127.0.0.1"`; `require_pairing = true`; `allow_public_bind = false`; `paired_tokens = []`; `pair_rate_limit_per_minute = 10`; `webhook_rate_limit_per_minute = 60`; `api_rate_limit_per_minute = 60`; `api_rate_limit_authenticated = false`; `trust_forwarded_headers = false`; `rate_limit_max_keys = 10000`; `idempotency_ttl_secs = 300`; `idempotency_max_keys = 10000`; `channel_webhook_dedup_ttl_secs = 86400`; `targeted_agents = true` |
| `[webhook]` | `bind = "127.0.0.1:16899"`; `token` unset (required when enabled); `signing_secret` unset |
| `[composio]` | `api_key` unset; `entity_id = "default"` |
| `[mcp]` | `servers = {}`; `workspace_servers = "off"` (`http_only` or `stdio` to widen). A server: `transport = "stdio"`; `command`/`url` unset; `args = []`; `env = {}`; `headers = {}`; `startup_timeout_ms = 10000`; `request_timeout_ms` unset (an MCP tool call has no deadline; a set value also bounds tool listing, resources and subscriptions, which use 30000 while it is unset); `tool_name_prefix = "mcp"`; `allow_tools`/`deny_tools = []`; `working_dir` unset |
| `[mcp_server]` | `bind = "127.0.0.1:16831"`; `require_auth = true`; `exposed_tools` the read-only set (`memory_search`, `memory_recall`, `memory_get`, `document_search`, `document_get_chunk`, `sessions_list`, `sessions_history`); `allowed_origins = ["claude.ai", "openai.com", "localhost"]`; `rate_limit_rps = 10`; `rate_limit_authenticated = false`; JWT fields unset; `jwt_jwks_cache_ttl_secs = 300`; `jwt_algorithms = ["RS256"]` |
| `[a2a]` | Messaging is disabled by default (`messaging_enabled = false`). `bind = "127.0.0.1:16832"`, `trust_domain = "prx.local"`. Run `prx a2a init` before enabling messaging. The dedicated listener always requires pinned mutual TLS, including on loopback. `[a2a.peers.<name>]` has `spiffe_id`, `fingerprints` (one or two full SHA-256 certificate fingerprints), `address` (`host:port`), `owner`, `sessions` and `agents` (default `["*"]`). Legacy discovery/card fields retain their existing behavior. |
| `[auth]` | Reserved for authentication settings; OAuth credentials are stored via `prx init --interactive` or `prx auth login` |
| `[secrets]` | `encrypt = true` |
| `[browser]` | `allowed_domains = []` (`web_fetch`); `computer_use.api_key` unset (retained for secret handling; browser automation tools are gone) |
| `[http_request]` | `max_response_size = 1000000`; `timeout_secs` unset (no total deadline; connecting is limited to 10 s) |
| `[multimodal]` | `max_images` unset (no limit on images per request); `max_image_size_mb` unset (no limit on one image's size); `allow_remote_fetch = true`. Both limits are operator options: when set, a request over them fails the turn |
| `[web_search]` | `provider = "duckduckgo"`; `brave_api_key` unset; `max_results = 15`; `timeout_secs` unset (no total deadline for `web_search` and `web_fetch`; connecting is limited to 15 s); `fetch_max_chars = 50000` |
| `[proxy]` | `http_proxy`/`https_proxy`/`all_proxy` unset; `no_proxy = []`; `scope = "prx"`; `services = []` |
| `[identity]` | `format = "openclaw"`; `aieos_path` unset; `aieos_inline` unset |
| `[cost]` | `daily_limit_usd` unset (no limit); `monthly_limit_usd` unset (no limit); `warn_at_percent = 80` (applies only to a configured limit); `allow_override = false`; `prices = {}` (each price: `input`/`output`/`cache_write`/`cache_read = 0`) |
| `[nodes]` | `request_timeout_ms` unset (no total deadline; connecting is limited to 15 s); `retry_max = 2`; `nodes = []`. A node: `id`, `endpoint`, `bearer_token` required; `hmac_secret` unset; `timeout_ms`/`retry_max` unset |
| `[nodes.server]` | `listen_addr = "127.0.0.1:8787"`; `bearer_token = ""`; `hmac_secret` unset; `sandbox_root = "."`; `exec_timeout_ms` unset (a command runs until it exits or is cancelled); `max_output_bytes = 1048576`; `max_concurrent_tasks = 8`; `task_result_ttl_ms = 3600000`; `allowed_commands = []` (any command from an authenticated caller; `["*"]` is the same); `blocked_commands = []`; `tls_required = true`; `tls_cert`/`tls_key` unset |
| `[agents.<name>]` | `provider`/`model` required; `system_prompt`/`api_key`/`credential_ref`/`temperature`/`identity_dir`/`memory_scope`/`spawn_enabled`/`autonomy` unset; `max_depth = 8`; `agentic = true`; `allowed_tools = []` (empty means all tools, the same as `["*"]`); `enabled = true`; `parent`/`profile`/`skills` unset; `tool_approvals = {}` |
| `[agents.<name>]` roster keys | `parent`: `"main"` or the name of a configured top-level agent; unset means top-level. An agent named as a parent takes none (the config mirror of child depth one); it organises and advertises, it grants nothing. `profile` (`[agents.<name>.profile]`): optional `display_name` (at most 128 bytes, no control characters), `avatar` (opaque client reference, at most 2048 bytes, no control characters; never fetched) and `description` (at most 512 bytes), none of them credential-shaped (anything secret redaction would mask, or URL userinfo); unset means none. `system_prompt` (the agent routes' `prompt`) must not be credential-shaped either. `skills`: at most 256 distinct skill names; unset advertises every installed skill, `[]` none; names that are not installed are kept; it never blocks a skill tool. `tool_approvals`: map of tool name (no `*`) to `"ask"` or `"allow"`, consulted only where the policy would ask (never at `full`); empty means every tool asks. A change planned through the configuration transaction (the agent routes, `POST /api/config` and every other surface that plans through it) that breaks one of these rules is refused with nothing written; rules a stored file already breaks do not block unrelated writes. Every key is optional and skipped when unset, so a file without them loads unchanged, is not rewritten, and keeps its agent revisions; no migration step exists |
| `[media]` | `audio_provider = "none"`; `audio_model = "whisper"`; `audio_ollama_url = "http://localhost:11434"`; `video_provider = "none"`; `video_max_frames = 4`; `max_audio_size_mb = 20`; `max_video_size_mb = 50` |
| `[decision_engine]` | `enabled = false`; `mode = "pre"`; `prompt_budget_tokens = 300`; `candidates = 5`; `timeout_ms = 1500`; `telemetry_cap = 1000`; `observe_queue = 64`; `latency_budget_ms = 500`; `token_ratio_limit = 0.35`; `max_candidates = 12`; `backend` unset |
| `[decision_engine.backend]` | optional; absent = `kind = "auto"`, `remote_enabled = false`, `endpoint = ""`, `model = ""`, `pinned_snapshot = ""`, `credential_ref` unset, `timeout_ms = 250`, `max_request_bytes = 65536`, `max_response_bytes = 262144`, `circuit_breaker = { failure_threshold = 5, cooldown_secs = 60 }` |
| `[security.audit]` | `log_path = "audit.log"`; `max_size_mb = 100` |
| `[security]` | `workspace_hooks` omitted when on |
| `[compliance.interaction_notice]` | `version = "1"`; default notice text; `applicability = "required"`; `exception_owner`/`exception_reviewed_at` unset |
| `[compliance.eu_ai_act]` | classification `status = "unclassified"`; `owner`/`assessed_at` unset; `incident_store_path` unset; declaration fields all optional/empty |
| `[tool_tiering]` | `always_include = []`; `always_exclude = []`; `channel_exclude = []` (nothing hidden from channel sessions); `defer_unlisted` unset (every available tool is published to the model, unless their definitions would take more than a quarter of the model's context window; then that turn defers them) |
| `[providers]` | `app_identification = true`; `[providers.endpoint_headers]` empty. `[providers.ollama] num_ctx` unset. `[[providers.tool_dialects]]`: `provider` required; `model` unset (all models); `tool_schema`/`tool_call` unset (`raw` / `native`). `[[providers.models]]`: `provider` required; `model` unset; `operations`, `native_tools`, `vision_input`, `streaming`, `structured_output`, `tool_schema_dialect`, `tool_call_dialect`, `context_window` all unset. See later sections |
| `[model_settings.<id>]` | catalog levels and explicit parameters; omitted keys stay with the catalog |

When `mcp_server.jwt_jwks_uri` is set, the gateway keeps the fetched key set for
`jwt_jwks_cache_ttl_secs`. A failed fetch is retried at most every 30 seconds per URI,
and concurrent requests share one fetch; while a fetch is backing off, a stale or
missing key set still rejects the token.

## Interactive chat sessions

In interactive `prx chat`, `/clear` and `/new` discard the
in-memory conversation history and start a new session immediately. Chat saves
the previous session and resets its session-specific UI and accounting state.
Stored memories, including those from the previous session, other sessions, channels, and Console,
are preserved. Turns within a session share its session ID and each have their
own run ID.

The input box takes up to 1 MiB of text; text beyond that is ignored and the
box title says so. A paste of more than 5 lines or more than 1000 characters is
shown as one placeholder, `[Pasted text #N: L lines, C chars]`; Backspace or
Delete removes it whole, and Enter sends the full text. Pasted text is data:
a `[IMAGE:...]` marker inside it is made inert and never read. On a terminal
without bracketed paste, a pasted line break becomes a newline in the box, so a
paste never sends itself. A sent message of more than 12 lines is shown as its
first 8 lines and a `... N more lines` row; `Ctrl+O` shows it whole, and the
input history (`Ctrl+P` / `Ctrl+N`; the arrow keys scroll the transcript)
brings the placeholders back. A user message is stored with its
secrets masked and cut at 1 MiB; a message of any size the input box accepts
is stored whole and sent as one message. If the store refuses a message and
nothing of it was stored, the turn does not run: the conversation shows one
line `Not sent: the message (N bytes) could not be stored: <cause>.`, the
message goes back to the input box (or the input history when a new draft is
being typed), and the chat goes on. Only a write whose outcome cannot be
confirmed ends the chat, so that a restart can recover it.

`Ctrl+C` interrupts a running turn and clears a draft in the input box. On an
empty input with no turn running, the first `Ctrl+C` only shows `Press Ctrl+C
again to exit` on the status line; a second `Ctrl+C` within 2 seconds ends the
chat, and any other key cancels it. `Ctrl+D` on an empty input and `/quit` end
the chat at once.

To attach an image, paste (or drop) the path of a png, jpeg, gif or webp file
(spaces in one whole path need no quoting), or several such paths, quoted or
escaped, and nothing else: the box shows `[Image #N name WxH]`,
and the image is copied once into `<state dir>/chat-attachments/<run>/`
(owner-only). The message carries the label and an `[IMAGE:<copy>]` marker, so
later turns and a resumed session send the image again. A copy that no admitted
message names (a deleted chip, a draft never sent, a refused message) is
deleted when the chat exits, and a chat that ended without that sweep is swept
at the next start. `@shot.png` attaches the image to that
turn only, instead of reading the file as text. `Ctrl+V` or `Alt+V` in the
input box attaches the image on the system clipboard as `[Image #N clipboard
WxH]`, reduced to at most 2048 px on the long side and stored as PNG in the same
directory; a file copied in a file manager is attached as its own file instead.
The clipboard is read in the background (5 s at most); with no image on it the
chat says `No image on the clipboard.` Over SSH the clipboard read is that of
the host `prx` runs on, and a host without a display has none: paste an image
file path there. The terminal's own text paste (`Cmd+V`, or `Ctrl+Shift+V`) is
unchanged. A model declared without image
input (`vision_input`) is reported before the message is admitted, and the
message is put back in the input box (into the input history when another
draft is being typed).

While no `prx daemon` serves the workspace, `prx chat` also runs the Xin
dispatcher (`[xin] in_process_scheduler`, default `true`), so goals and tasks
created from the chat start at once and their results come back into the
creating session. `prx chat --message` waits for the Xin work its turn created
unless `--detach` is given. See `docs/scheduled-work.md`, "Scheduling inside
`prx chat`".

## Tracing and `RUST_LOG`

Foreground CLI commands (`prx chat`, `prx go`, `prx doctor`,
`prx status`, and other commands whose stdout is the product) default to
`warn` when `RUST_LOG` is unset, and they write tracing only to stderr.
`prx daemon`, `prx gateway`, `prx channel start`, and the session-worker
process keep the `info` default on their current destination. `RUST_LOG` can raise
or lower the level (`RUST_LOG=info`, `RUST_LOG=error`, or a more specific
filter such as `RUST_LOG=openprx::prompt_cache=debug`). Interactive
`prx chat` applies the same filter to `chat.log`, so that file records
WARN+ by default unless `RUST_LOG` raises it. Durable audit records
written to files or the database are independent of this filter.

## Quick Setup

```bash
# Interactive setup wizard
prx init --interactive

# Inspect the effective configuration
prx config show
```

Sign in to OpenAI Codex with `prx init --interactive` or
`prx auth login --provider openai-codex` (Sign in with ChatGPT loopback PKCE).
Anthropic setup-tokens are not accepted; use a Console API key. Max, Ultra,
and Team plans include monthly API credits:
<https://support.claude.com/en/articles/17154008>.

## Choosing the Configuration Directory

`init` is the sole persistent setup entry point. The former `onboard` command
has been removed; replace it with `init` in scripts. Bare `prx init` remains
noninteractive and uses the release catalog's default provider/model.

```bash
prx init --spec full --dir /path/to/config
prx init --interactive
prx init --provider openrouter --model openai/gpt-5-mini --from-env PRX_SETUP_KEY
prx init --channels-only

# Grok subscription (SuperGrok / X Premium). Headless hosts use --device-code.
prx auth login --provider xai
prx auth login --provider xai --device-code
```

For a model outside PRX's release catalog, quick setup requires exactly one
of `--native-tools` or `--no-native-tools` (also with `--from-stdin`). For example:

```sh
prx init --provider openrouter --model vendor/custom-chat --native-tools --from-stdin
```

Init records `[[providers.models]]` with the selected `provider`, `model`,
`operations = ["chat"]` and `native_tools = true` (or `false` for
`--no-native-tools`). `native_tools = false` does not remove tools: the model
receives the turn's tools as prompt text (prompt-guided tool calling) instead of
a native tools array. Without either flag it fails nonzero with the typed
`model_capabilities_unknown` message naming both flags; nothing is written.
Catalog models keep their existing behavior and require neither flag.
Agent creation/replacement and Main model changes through management APIs
reject a model absent from both the release catalog and operator declarations
with HTTP 400 and `error.code = "model_capabilities_unknown"`. Declare custom
models through model management first. Existing on-disk configurations are
not migrated.

Full setup over existing configuration requires `--force`. This repairs the
configuration and retains explicit settings; supplied selections replace only
their fields. `--interactive` rejects quick-setup value flags. `--channels-only`
requires existing configuration and accepts only target selection, leaving
models, agents and other sections intact. Interactive setup retains channel,
tunnel, integration, memory, persona and decision setup, plus optional channel
launch after configuration is saved. Noninteractive setup does not launch a
service. Hosted decision credentials still use `--decision-credential-stdin`;
remote decision processing remains separately opt-in.

Configuration generation is journaled. Identity publication and decision
credential/configuration setup have separate completion steps: an error after
the base configuration commits explicitly reports that fact. Do not interpret
every nonzero setup exit as "nothing was written."

### Managed identities

New initialization puts the main role's `SOUL.md`, `AGENTS.md`, `IDENTITY.md`
and `THINKING.md` under `workspace/identities/main/`. Existing root role files
are copied verbatim and retained as migration backups. Once the managed main
identity is published, edit its files; root backup copies are no longer the
active persona. Workspaces not yet migrated continue to load the legacy root
layout. `USER.md`, `TOOLS.md`, `MEMORY.md`, `BOOTSTRAP.md`, `HEARTBEAT.md` and
bootstrap completion state remain workspace-scoped.

```bash
# Preview creation, then apply the same operation.
prx config agents new reviewer --provider openrouter --model openai/gpt-5-mini
prx config agents new reviewer --provider openrouter --model openai/gpt-5-mini
```

Creation automatically writes `identity_dir = "identities/reviewer"` and
creates compact `AGENTS.md` and `SOUL.md` files. If the configuration plan
requires a revision-bound high-risk confirmation, use the revision printed by
the preview. Role IDs are stable lowercase identifiers; `main` is reserved.
Existing roles or directories are never overwritten. A failed transaction
compensates unchanged new files; a crash or indeterminate commit can leave a
`.creation-pending` marker for inspection, and a retry refuses to overwrite it.
Model rebinding with `config agents set` leaves the identity path unchanged.

All three delegation paths now compose identity files followed by nonempty
`system_prompt` instructions. An explicit prompt no longer suppresses the
identity directory in process mode, and task mode honors it as well. Directory
selection does not imply inheritance of the main persona, separate memory or
additional permissions. Process workers copy the selected role into their
temporary worker directory; those copies are not persistent identity sources.

Every command accepts the global `--config-dir <DIR>`. It selects the whole
configuration tree the run reads and writes: `config.toml`, `config.d/`,
`workspace/`, `daemon.lock`, `daemon_state.json`, and the key material under
`keys/`.

An explicit `--config-dir <DIR>` takes precedence over `OPENPRX_WORKSPACE`:
the run's workspace is `<DIR>/workspace`, even when that environment variable
names a different directory. Omit `--config-dir` (and `OPENPRX_CONFIG_DIR`) when
you intend to select the workspace through `OPENPRX_WORKSPACE`.

`OPENPRX_CONFIG_DIR` combines with `OPENPRX_WORKSPACE`: the configuration tree
comes from `OPENPRX_CONFIG_DIR` and the workspace from `OPENPRX_WORKSPACE`.
When `OPENPRX_WORKSPACE` is unset or empty, the workspace is
`$OPENPRX_CONFIG_DIR/workspace`.

On Unix, new workspace `state` directories are created with mode `0700` even
under umask `0002`; workspace parents retain their normal umask permissions.
Cost storage refuses an existing group- or world-writable state directory:
inspect its contents, then run `chmod 700 <workspace>/state` explicitly.
The directory must also belong to the process's effective uid, with no root
exemption. For `sudo prx` or container bind mounts, run as the directory owner
or explicitly correct ownership with `chown <euid> <workspace>/state`.
Inherited setgid is accepted. Evolution storage rooted at `<workspace>/self`
or below it, and fitness migration, create a missing `self` privately;
external evolution storage roots leave `self` alone. Existing directories are
not changed by creation.

The session-worker transport secret is strict. It is either the
`SESSION_WORKER_SECRET` environment value, which must be exactly 32 bytes, or
one persisted 32-byte file at `OPENPRX_SESSION_WORKER_SECRET_PATH`, else
`<config_dir>/keys/session_worker.secret`. PRX creates that file once with mode
`0600` (published atomically on first use, so concurrent minting and
verification use the same complete key) and never rewrites it. A missing,
malformed, symlinked or widened secret refuses the worker launch; there is no
fallback key and no permission tightening. The key is never logged. See
[Child sessions and delegation](decision-engine.md#child-sessions-and-delegation).

`prx init` resolves its target directory in this order, highest first:

1. `prx init --dir <DIR>` — the init-specific target;
2. the global `--config-dir <DIR>`;
3. `OPENPRX_CONFIG_DIR`, then `OPENPRX_WORKSPACE`, then the active-workspace
   marker in `~/.openprx/active_workspace.toml`;
4. `~/.openprx`.

Giving `--dir` and `--config-dir` different directories is an error rather than
a guess: `init` rewrites a whole configuration generation, and picking the wrong
one destroys the structure of a configuration you did not mean to touch. A
resolved target that does not exist yet is created. When `--dir` or `--config-dir` is passed explicitly across standard,
`--interactive`, or `--channels-only` initialization, `prx init` leaves the
global `~/.openprx/active_workspace.toml` marker untouched unless `--activate`
is also supplied, keeping isolated test or project setups from redirecting
subsequent bare `prx` invocations. To clear a stale marker and reset active
resolution back to the default `~/.openprx` directory, run
`prx init --dir ~/.openprx --force --activate`.

`prx init --force` regenerates the configuration it finds in the resolved
directory, preserving the values you set explicitly (see below). When a live
`prx daemon` is running out of that directory, `init --force` prints a notice
that the daemon will hot-reload the regenerated configuration; it is a notice,
not a block.

## Configuration Tree Transactions

`config.toml` and the recognized files under `config.d/` form one effective
configuration generation. PRX stages and validates the complete effective tree
before split, merge, or `prx init --force` mutations, then publishes it through
an odd/even `.config-generation` barrier. Runtime loaders and hot reload retry
while a generation is being committed, so they do not accept a mixed set of
old and new files. A failed commit restores the previous managed files before
the stable generation is republished.

`prx init --force` owns only the recognized managed fragment names. It removes
managed files that are obsolete for the selected preset, but never deletes
unknown operator-owned files under `config.d/`; unknown fragments remain
skipped and are not loaded as configuration: startup logs one WARN line naming each
such file (`skipped, not a managed fragment`). Put those settings in `config.toml`
or in the managed fragment that owns the section. A process that finds an odd
generation left by an interrupted commit fails closed; restore the last
known-good configuration and an even generation before restarting.

Raw `prx config plan|apply --file` writes default to `config.toml`. If a later
managed fragment prevents a changed field from taking effect, planning refuses the write
and reports `shadowed by config.d/<file>; use --target <file>` instead of a
misleading no-change plan. Prepare that fragment's complete contents and pass
its basename, for example `--target tools.toml` for `web_search.provider`.
Other files remain unchanged; the tool does not redirect or apply the write
automatically. An unchanged base file is still accepted.

A raw replacement also refuses to omit or empty a stored secret, including a
secret inside a removed table or array. The error names the affected path and
points to `PUT /api/config/secrets`; it never prints the value. This check uses
the file being replaced, including secrets hidden by other fragments or in an
unmanaged file. `config show` is a redacted view, not a file backup: `***` is
never a keep-value marker for a raw replacement. Keep the original stored
values, or use the secrets API to update a credential (`"value": null` clears
it). If the raw-file removal is intentional, pass `--allow-credential-clear` to
both `config plan --file ... --target ...` and `config apply --file ... --target ...`.
The flag permits the omission; it does not fill in missing values, accept
`***` or plaintext in encrypted slots, confirm high-risk changes, or bypass
revision checks. A plan still writes nothing, and apply still needs its normal
confirmation.

Rotating a populated string-array secret (for example, replacing one paired
token with another) does not require the clear flag. Reducing its populated
count does. This compares the number of non-empty entries, not their positions:
`['A', 'B']` to `['', 'C', 'D']` still has two populated entries and is accepted
without clear permission. The rotation and array growth do not count as a drop;
ordinary risk confirmation still applies. If the stored file cannot be read or parsed, replacement is refused
unless clearing is explicitly allowed, because its secret slots cannot be
checked. Invalid posted TOML is refused before the secret-omission check, with
a location-only parse error.

## Runtime Configuration Generations

The disk transaction barrier above is separate from the process runtime
generation. A running daemon has one `ConfigGenerationManager` with:

- `desired`: the latest valid merged configuration accepted from disk;
- `active`: the configuration and runtime objects PRX currently guarantees are
  in effect;
- a monotonic process-local generation id pinned when a turn, message, cron
  job, Xin task, or webhook task is admitted.

The file watcher, config API, and `config_reload` tool all use this same
manager. Components cannot publish configuration directly. A reload is
serialized, validated, and classified before publication:

- snapshot-hot fields apply to newly admitted work while in-flight work keeps
  its pinned generation;
- provider, model, tools, and security-baked runtime objects are rebuilt as one
  candidate and swapped only after preparation succeeds;
- Channels, Cron, Xin/Heartbeat, webhook, and self-system workers use
  generation-scoped supervisors and controlled restart;
- memory/storage/runtime backends, gateway bind/tunnel, module topology, and
  configuration-source paths remain process-restart-only.

For process-restart-only changes, `desired` advances but `active` does not. The
reload response reports those fields in `restart_required`; it never reports
them as live. If candidate construction, readiness, or commit fails, PRX keeps
the old active generation and records the failure in runtime status.

`GET /api/status` exposes the active and desired source revisions, active
generation id, reload state, registered generation participants,
restart-required fields, and the most recent reload failure. Runtime
`message_events` also persist typed `config_generation_id` and
`config_source_revision` columns for SQLite and PostgreSQL.

`evolution_config.toml` is a separate self-system policy document. It is loaded
once when an evolution supervisor generation starts; it has no private file
watcher and cannot publish the process `Config`. The evolution pipeline may
atomically update its in-memory adaptive policy during a run, but a disk policy
change is adopted only through the owning supervisor lifecycle.

`[runtime] storage_dir` in `evolution_config.toml` (default `self/evolution`)
holds the evolution logs and `judge_review_queue.jsonl`. A relative value is
resolved against the workspace directory, never the process's current
directory; an absolute value is used as given. Files an earlier build wrote
into a current directory are not migrated.

Evolution prompt generation and judging use the resolved default model through
the managed provider and physical-attempt accounting path. Configure their
allowance under `[self_system]`:

```toml
[self_system]
evolution_model_max_tokens = 16384
evolution_model_max_micro_usd = 0
evolution_judge_timeout_secs = 180
```

Within one evolution pipeline run, proposal and judge calls share one token,
monetary and time allowance. Passing to an owned proposal or verdict task
does not renew it. Standalone model invocations use a separate allowance.
The token allowance includes input, output and retries; zero disables model
calls. Its maximum is 1,048,576. The monetary allowance defaults to zero, so
paid models need an explicit allowance; local models still need valid price
metadata. Workspace daily/monthly cost limits remain effective. These amounts
are reservation estimates, not vendor billing caps. Missing usage retains an
unknown liability rather than becoming free. The timeout bounds both proposal
and judge calls from the first accounted call in the pipeline. A provider
without physical-attempt accounting is refused.

Prompt generation has no canned-text fallback. A complete model rewrite is
classified at severity 4 and follows the configured human-review threshold,
immutable-section checks, autonomy gate and judge verdict. Default review
settings therefore do not automatically apply a generated rewrite. These
settings do not enable generated executable skill proposals.

## Daily Fitness Snapshots

Fitness v2 scores the most recently closed calendar day from durable runtime
evidence. Reports are operational telemetry and are stored independently at
`<workspace>/self/fitness/daily/YYYY-MM-DD.json`; they are never written to the
memory backend, `MEMORY.md`, or `MEMORY_SNAPSHOT.md`. Evidence includes the
root workspace and process workers below the configured
`sessions_spawn.worker_workspace_root`; descendant queries require an internal
system principal.

```toml
[self_system.fitness]
auto_run = true
timezone = "Asia/Tbilisi" # IANA timezone defining the calendar day
run_at = "00:10"          # local HH:MM; evaluates the previous day
retention_days = 180
max_backfill_days = 7
min_samples = 5
min_coverage = 0.60
```

The five weights remain task quality 35%, no-repeat behavior 25%, proactive
execution 20%, learning effectiveness 10%, and efficiency 10%. A metric with
missing or too-small evidence is marked `unavailable` or `insufficient_data`
and contributes no synthetic fallback value. The available weights are
renormalized only when `min_coverage` is met; otherwise `final_score` is null.
Efficiency compares token and latency medians with the preceding 30 days, so a
local model with zero API price is not automatically assigned a perfect score.

Use `prx fitness status`, `prx fitness run`, and `prx fitness history`. Before
removing reports created by older releases, inspect
`prx fitness migrate-legacy`; add `--apply` to create an online SQLite backup,
archive the old JSON, delete its exact key namespace transactionally, rebuild
the snapshot, and verify that both database and Markdown projections are clean.
The old `self_system.fitness_interval_hours` key remains accepted only for
configuration compatibility and no longer controls scheduling.

## Example Configuration

```toml
# ~/.openprx/config.toml

default_provider = "anthropic"
default_model = "claude-opus-4-6"
default_temperature = 0.3

# [gateway] has no request timeout. An HTTP request that starts an agent turn
# is allowed to take as long as the turn takes; the gateway runs such work as a
# detached job instead of holding it inside the request future, so a disconnect
# never destroys it. Use `prx tasks list` / `prx tasks kill <id>` (or
# `GET /api/jobs`) to see and end long work.

[gateway]
# Trust boundary. The gateway binds to loopback by default and refuses a public
# bind unless a tunnel is configured or `allow_public_bind = true`.
# `trust_forwarded_headers` (default false) tells it that a reverse proxy sits in
# front: it then takes the client IP from `X-Forwarded-For` / `X-Real-IP` for
# rate limiting, and the caller identity of MCP tool calls from
# `X-Client-Cert-Subject`, `X-Forwarded-Client-Cert`, `X-Spiffe-Id`,
# `X-Spiffe-Svid` and `X-Client-Cert-Pem`. With it off those identity headers
# are ignored (the first request carrying each header logs a warning that names
# the header, never its value; later ones log at debug) and an MCP caller must
# present a bearer JWT. Enable it only when every request passes through a proxy that
# removes or overwrites all of these headers; otherwise any client can claim any
# identity, including a SPIFFE SVID copied from another peer.
# trust_forwarded_headers = false
#
# How long an already-accepted platform webhook delivery (`/whatsapp`, `/linq`,
# `/nextcloud-talk`) is remembered, in seconds.
#
# These three routes answer the platform as soon as the delivery is accepted and
# run the agent turn as a detached job, because every sender on them enforces a
# response deadline no agent turn can promise to meet (Linq documents a 10-second
# response timeout, and Meta retries a WhatsApp delivery "with decreasing
# frequency ... for up to 7 days"). Fast acks make redelivery rare but not
# impossible — a dropped connection or a proxy timeout still produces one — so
# each delivery is recorded and a redelivery of the same payload is answered
# instead of run a second time.
#
# Size it against the sender's retry schedule, not against the agent: a window
# shorter than the platform's retry window lets a late retry start the turn
# again. Must be greater than 0. Default: 86400 (24 hours).
# channel_webhook_dedup_ttl_secs = 86400

# Switch for targeted agent turns (`agent` on
# POST /api/sessions/{id}/message). Default true. While false, any otherwise-valid named
# target answers 409 `agent_disabled` and never runs as the main agent.
# A named target on a memory backend that does not keep agent scope answers
# 409 `agent_backend_unsupported` after the disabled and unknown checks.
# While true (the default), a named target
# uses its own memory partition (agent name + incarnation), not Main's history.
# A memory backend that does not keep agent scope answers 409
# `agent_backend_unsupported`.
# targeted_agents = true

[runtime]
# `kind` accepts "native" (default) or "docker". `kind = "cloudflare"` is
# recognized by name only: runtime creation fails with a "not implemented" error.
# kind = "native"

# Extra host environment variable names available to the generic shell tool.
# Default: []; exact uppercase ASCII names only, no wildcards or values.
# Adding a name grants access to its value and is a high-risk config change.
# Takes effect on process restart. See tools.md, "Shell environment".
# shell_env_allowlist = ["PRX_BUILD_CACHE"]

# Hard cap on the tokio blocking-thread pool (optional).
#
# PRX places no ceiling on concurrent turns, sub-agents, or sessions, which
# makes this pool the last implicit concurrency gate in the process — and it
# fails by deadlock rather than rejection: once every slot is held, further
# blocking work (SQLite writes, subprocess reaps, config reloads) queues
# forever with no timeout.
#
# Leave it unset to derive the cap from `available_parallelism()`, which is
# cgroup-aware, with a floor of 2048 and a ceiling of 16384. Set it explicitly
# to go beyond that ceiling, or to pin a value for reproducible capacity
# planning. Must be greater than 0.
#
# Read during process bootstrap, before the tokio runtime exists, so it takes
# effect only on restart: hot reload cannot resize a live pool.
# max_blocking_threads = 8192

# Seconds after which a still-running work item is reported in the log.
#
# NOTIFICATION ONLY — nothing is ever terminated because of this threshold.
# PRX does not cut work off on a clock: a research run, a build, or a long
# agent turn can legitimately take hours, and ending one on a timer is a worse
# outcome than letting it finish. The warning exists so a task that is
# genuinely wedged becomes visible, leaving the decision to an operator
# (`prx tasks list`, then `prx tasks kill <id>` if it really is stuck).
#
# Unset uses the 900s default. Set 0 to silence the warning entirely. Enabled
# values must be at least 10 seconds; below that the sweeper would warn about
# ordinary tool calls and bury the signal it exists to raise.
# long_task_warn_secs = 900

# Seconds an agent turn may produce NO OBSERVABLE PROGRESS AT ALL before it is
# judged hung and terminated.
#
# This is NOT a turn timeout. The window is reset by every sign of life — a
# provider stream chunk, a tool call starting or finishing, history compaction,
# output written to a channel — so a turn that keeps working runs as long as it
# needs to, however long that is. A tool call that is still executing holds the
# window open for its whole run, however long and however quiet: tool use has
# no time limit. Only complete silence for the whole window with no tool call
# running counts, and that is a stall, not a slow task.
#
# Compare `long_task_warn_secs` directly above; they are opposites and must not
# be conflated:
#
#   long_task_warn_secs  measures elapsed run time, is NOT reset by progress,
#                        and NEVER terminates anything (warning only).
#   idle_hang_secs       measures time since the last progress event, IS reset
#                        by progress, and DOES terminate the turn.
#
# A healthy six-hour turn is warned about repeatedly and never terminated.
#
# Completed serving-request preparation counts as progress (`request_prepared`).
# The event follows actual compilation; merely starting an iteration does not
# report a provider response or repeatedly refresh a pending request's window.
#
# Termination goes through the normal cancellation path and the runtime
# registry's kill path, so child process groups are cleaned up (`killpg`) and
# the event is recorded in the registry. The error says explicitly that the turn
# hung, which is how it is told apart from a task that failed and from a turn an
# operator ended with `prx tasks kill`.
#
# Unset (the default) disables hang detection: nothing ends a turn by time.
# Set 0 to disable it explicitly. Enabled values must be at least 30 seconds.
# idle_hang_secs = 1800

[memory]
backend = "sqlite"
# Compatibility gate for semantic promotion. Message events are controlled below.
auto_save = true

[memory.events]
record_user_messages = true
record_assistant_messages = true
record_tool_events = true

[memory.semantic]
auto_promote_user_messages = true
auto_promote_assistant_messages = false
min_chars = 30

# Optional standalone external-event receiver. Durable topic, participant,
# memory, ingestion-state, and outbox writes use one SQLite transaction.
[webhook]
bind = "127.0.0.1:16899"
token = "replace-with-a-secret-token"
# When set, requests must also send X-Webhook-Signature: sha256=<HMAC hex>.
signing_secret = "replace-with-a-separate-hmac-secret"

[channels_config.signal]
account = "+1234567890"
# `dm_policy = "pairing"` is accepted but has no pairing flow: it is evaluated
# exactly as "allowlist" and logs a warning.
dm_policy = "allowlist"
allowed_from = ["uuid:your-uuid"]

[channels_config.wacli]
webhook_listen = "127.0.0.1:16868"
webhook_path = "/wacli"
webhook_secret = "replace-with-secret"
store_dir = "/path/to/wacli-store" # required for group-title fallback and inbound downloaded images
# Optional Message Yourself owner-command mode. Requires bot_jid or bot_number
# and a wacli build with `send text --allow-self-send`.
# bot_jid = "1234567890@s.whatsapp.net"
# self_chat_mode = true
# Outbound [IMAGE:…]/[DOCUMENT:…] markers may name any readable path by default.
# Set to true to confine them to the workspace again (see docs/channels.md).
outbound_media_workspace_only = false

# Local ramflux agent-host bridge. prx holds no ramflux keys.
# authorization_mode: full (default) | supervised
# Effective mode = the lowest of this, the agent's autonomy and the deprecated
# bridge.hello.authorization (absent = full).
[channels_config.ramflux]
authorization_mode = "full"
max_in_flight_per_conversation = 1
max_bot_hops = 4
on_new_message = "queue" # queue | interrupt
# turn_wall_clock_secs = 600 # unset (default): no wall clock
# approval_wait_secs = 900   # unset (default): supervised decisions wait without expiry
encrypt_at_rest = true
# One socket per enabled agent with an rf account:
# <workspace>/ramflux/run/<first 16 hex of sha256(account id)>.sock
# The account is the agent's `rf_account_id` (set through PUT /api/agents/{name}).

[heartbeat]
interval_minutes = 30
active_hours = [8, 23]

[agent]
# Agent tool rounds have no numeric ceiling. A progressing turn continues until
# it completes, fails explicitly, or is cancelled with Esc / `prx tasks kill`.
# Read-only tool calls in one model iteration always run in parallel; there is
# no switch that turns that off. Tool execution is never time-bounded either —
# a long-running tool is normal agent business. Use `prx tasks list|kill` to see
# and stop work that is actually running away.
# Stateful tool calls of one model reply run one after another, in the order
# the model issued them. Tool calls of different sessions run concurrently:
# the scheduler holds no lock shared across sessions, so a long `shell` or
# `delegate` in one session never makes another session's call wait or fail.
# Stores keep their own write serialization (database transactions, the
# config writer lock).
# Max concurrent read-only tools in one batch (default: 2)
read_only_tool_concurrency_window = 2
# Enable priority scheduling so foreground tools run before background batches.
priority_scheduling_enabled = false
# Optional list of low-priority/background tools.
# NOTE: priority is matched by tool name only (not by action), so `cron` is not
# listed here — adding it would demote every cron action, not just background runs.
low_priority_tools = ["sessions_spawn", "delegate"]

# Per-turn capability policy. The surface owner applies these filters (they are
# not owned by the decision engine). Every available tool is published to the
# model by default, unless their definitions would take more than a quarter of
# the model's context window: a small window (for example 8k or 32k) then
# defers them for that turn, a 128k or 200k window publishes them all.
# `defer_unlisted = false` always publishes every tool, whatever the window.
# `defer_unlisted = true` is the operator option that
# publishes only the core tools (file_read, file_write, file_edit, shell) plus
# `always_include`; every other tool then waits behind `capability_search` and
# can also be called by its exact name. `always_exclude` removes names from the
# surface. `channel_exclude` applies to IM
# channel sessions only (Signal / Telegram / Discord / WhatsApp / …) and is empty
# by default, so nothing is hidden. To hide the operations/development surface on
# channels list its names, for example: wasm_plugins_manage, wasm_plugin_reload,
# wasm_plugins_status, hooks_manage, hooks_status, proxy_config, config_reload,
# gateway, mcp_status, nodes, skills_manage, memory_reindex,
# document_sync, document_ingest. Terminal chat, the gateway and the console are
# unaffected. Name a tool in `always_include` to put it back on channels.
# `always_include` does not override `always_exclude`: a name in `always_exclude`
# is excluded everywhere.
[tool_tiering]
always_include = []
always_exclude = []
# channel_exclude = []
# defer_unlisted = true   # unset: publish all, deferring only on a small window

# A request that advertises skill metadata also admits its live skill_read
# dependency. Missing or denied readers suppress that metadata with a diagnostic.
# Chat sessions_spawn is deferred by default; always_include can opt it into the
# direct surface when policy permits.

# WASM plugins. Off by default: nothing under <workspace>/plugins is scanned
# or loaded, and no plugin tool, provider, memory backend, hook, cron job or
# middleware exists. Read at process start. Which plugins may run, and with
# which permissions, is decided by the operator trust file `plugin-trust.json`
# beside this file, never by anything inside the workspace (see "WASM plugins").
[plugins]
enabled = false

# See docs/skill-lifecycle.md for concepts, commands and recovery.
# Skill lifecycle: new instruction skills and revisions are evaluated against an
# operator-owned frozen suite, gated and only then published. Everything here is
# operator-owned; no tool or model output can change it. The section is read at
# process start (changing it needs a restart) and is validated when the
# configuration loads. Off by default: nothing is offered to the agent and no
# store is opened.
#   mode = "draft_only"  drafts and reviews only (default)
#   mode = "shadow"      adds bounded evaluation and gating, never publishes
#   mode = "auto"        publishes an eligible proposal after every gate
# A weaker publication policy is refused at load, not downgraded:
# `require_holdout = false` and `min_cases_floor` below 3 do not load.
# `allow_executable_proposals = true` enables explicit private script drafts
# from operator templates, never automatic publication. Executable bundles
# still enter through a separate import of the exact operator-reviewed hash.
# `storage_dir` only accepts the default, the location
# `skill_read` and recovery use. `owner_scope` names the owner whose store this
# installation manages and is required when enabled; an agent run from another
# owner, or from a caller whose owner the runtime cannot derive, does not reach
# the lifecycle actions of `skills_manage` (the refusal names both owner ids,
# and `prx skills lifecycle status` shows the configured one). The runtime
# derives the caller's owner id from its trusted scope: the scope's `owner_id`
# when it has one (gateway, console and webhook turns carry it), otherwise
# "owner:<workspace>:<channel>:<sender>" composed from the workspace path, the
# channel the session runs on (terminal chat, the Web Console and each IM
# channel have their own channel name, for example "telegram") and the sender
# (the operator or chat user id). Set `owner_scope` to exactly that id for the
# sessions that should manage skills. An owner-isolated caller without its own
# owner id never matches. Each `suites`
# entry registers the frozen suite (by SHA-256 digest) that governs one skill.
# Operate it with `prx skills lifecycle status|list|inspect|publish|cancel|
# rollback|force-close`. `force-close` (CLI only) closes an authorized proposal
# stuck on a transaction conflict as failed or stale with a recorded reason; it
# never publishes and leaves the active revision as it is (a publication that
# turns out to be live is recorded Committed instead of closed). Automatic
# proposal scheduling is not wired; enabling it does not start proposal runs.
# With the daemon, an enabled lifecycle runs a recovery sweep at start
# (retrying with backoff while
# another process holds the store lock) and `status` lists any proposal it had
# to skip. Publishing or rolling back through `skills_manage` needs a signed
# one-shot approval grant bound to the proposal (or to skill, revision and
# observed generation for a rollback), below the `full` autonomy level; the grant
# is spent on use. At `full` no grant is asked. `skills_manage` action
# `lifecycle_import_executable` publishes a reviewed directory in auto mode, with
# a signed one-shot grant below `full` bound to `source`
# and `revision_id` (the complete bundle hash). Enabling the lifecycle does not
# authorize executable imports or waive execution-time review lineage checks.
[skills_lifecycle]
enabled = false
mode = "draft_only"
# owner_scope = "<trusted runtime owner id>"
storage_dir = "self/skill-lifecycle"
require_holdout = true
min_cases_floor = 3
max_concurrent_evaluations = 1
max_proposals_per_cycle = 1
max_edit_tokens = 300
max_edit_fraction = 0.20
allow_executable_proposals = false
# [[skills_lifecycle.suites]]
# skill_id = "release-notes"
# suite_digest = "<64 lowercase hex digits>"

# `full` has no permission limits: no confirmation prompts, and the native file
# tools and shell skip `workspace_only` and `forbidden_paths`. Below `full`,
# those two keys confine every file tool path and shell path argument (see
# "Path policy by autonomy level" below).
[autonomy]
level = "full"
# For `supervised` or `readonly`, confine file and shell paths explicitly:
# workspace_only = true
# forbidden_paths = ["/etc", "/root", "/home", "/opt", "/tmp", "~/.ssh"]
# max_cost_per_day_cents = 500   # unset means no ceiling

# Multi-agent setup
[agents.researcher]
provider = "anthropic"
model = "claude-sonnet-4-6"
# agentic defaults to true; `agentic = false` makes the agent answer-only
# with no tools. An empty or omitted allowed_tools means all tools.
agentic = true
allowed_tools = ["web_search", "file_read"]
# Targeted turns (`agent` on POST /api/sessions/{id}/message, needs
# [gateway] targeted_agents, default true): `enabled = false` answers 409
# `agent_disabled`; the agent's own `autonomy` applies (it is not capped at
# the main agent's level).
# History is a named partition, not Main's. Names must match
# ^[a-z][a-z0-9_-]{0,63}$ and cannot be `main`.
# enabled = true
# autonomy = "supervised"

# Model fallbacks
[reliability.model_fallbacks]
claude-opus-4-6 = ["claude-sonnet-4-6"]

# Provider fallbacks (this key lives on [reliability], not inside model_fallbacks)
[reliability]
fallback_providers = ["xai"]
```

The provider circuit breaker is enabled by default. It counts consecutive
transient endpoint failures across requests and models in this process:

```toml
[reliability.circuit_breaker]
enabled = true
failure_threshold = 5
open_secs = 30
max_open_secs = 300
```

`failure_threshold` and `open_secs` must be at least 1. `max_open_secs` must be
at least `open_secs` and at most 3600. These checks apply even when disabled;
invalid configurations name the key and are rejected. Fix the key or delete
this table to restore defaults. Configurations without the table get these
defaults. Set `enabled = false` to restore the previous retry behavior.

Provider clients have a ten-second connection timeout and no whole-response
deadline: a response may take as long as the model needs. Three keys decide
how a silent provider response is handled:

```toml
[reliability]
provider_stall_secs = 120          # 0 = off; otherwise at least 30
# provider_read_timeout_secs = 300 # unset (default) or 0 = no read timeout
provider_silence_notice_secs = 60  # 0 = no notice
```

- `provider_stall_secs` ends a provider call that sends nothing, with a
  retryable timeout that goes through the usual retry and fallback path:
  - a streamed response that has already sent at least two keep-alives (SSE
    comment lines or Anthropic `event: ping`) is ended when it then sends no
    byte for the limit, or for four times the longest pause it made,
    whichever is longer;
  - a streamed SSE response without that keep-alive cadence is ended when it
    sends no byte for the limit, counted from its last byte, or from the
    response headers when no byte came;
  - a streamed SSE response that has delivered nothing but keep-alives
    (blank lines, comment lines, Anthropic pings) for the limit, counted from
    its response headers, is ended although its keep-alives still arrive;
  - the wait for the response headers of a streamed call is ended at the
    limit, counted from the call start;
  - a buffered (non-streaming) call that has not answered within the limit,
    counted from its start, is ended. A buffered answer arrives only when
    generation ends, so a model that needs longer than the limit for a whole
    answer fails every attempt; raise the value for such a model.

  `0` turns all of this off. Ollama calls and Bedrock and Ollama response
  bodies are never ended this way, and rate-limit, overload and
  `Retry-After` waits are waits between calls, never measured. The same
  value caps each of those waits: a `Retry-After` longer than it gives that
  candidate up for the request instead of being waited for. Total turn
  time, tools, approvals and child sessions are never measured, and a turn
  is never ended by it. Each cut shows one line such as
  `OpenAI-compatible: no data from the provider for 120 s; call ended,
  retrying`. After any text, reasoning or tool-call output the round is not
  replayed: the turn ends with the partial text kept and no tool call of
  that response runs. OpenAI Codex keeps its own
  `[runtime] codex_stream_idle_timeout_secs` for its response body.
- `provider_read_timeout_secs` sets a read timeout on every provider client:
  it covers the wait for headers and every body read, and a timeout retries
  like any other. Unset by default, because a buffered answer arrives only
  when generation ends; set it only for an endpoint whose answer time is
  known.
- `provider_silence_notice_secs` shows a line such as
  `OpenAI-compatible: no data from the provider for 60 s; still waiting` after
  that much silence, again at twice and four times the value and so on. It
  ends nothing. The TUI shows it as a system line; `--plain`, `--message` and
  daemons write it to stderr.

A dead connection is still detected by TCP keepalive (about a minute) and
fails as a timeout.

A rate limit (HTTP 429) or an overload (HTTP 502, 503, 504 or 529) is waited
out until the provider answers or the turn is cancelled: `Retry-After` is
honored exactly up to `provider_stall_secs`, and a longer one gives that
candidate up for the request (see
[Retries for rate limits and overload](providers.md#retries-for-rate-limits-and-overload)).
One key bounds the total:

```toml
[reliability]
provider_wait_max_secs = 600     # 0 = no limit
```

- `provider_wait_max_secs` caps the total time one provider request spends
  waiting out rate limits, overloads, shared cool-downs and open circuits,
  over all its retries and passes. A wait that would go past it is not
  started: the request fails at once with
  `provider wait limit of N s reached (operator setting reliability.provider_wait_max_secs)`,
  followed by the last provider failure, so a turn that keeps getting rate
  limits or overloads ends by itself. The default is 600 seconds of waiting
  (the time of the requests themselves is not counted); `0` sets no limit.
  `provider_retries = 0` still turns retries off.

A failed probe doubles the open window up to the maximum. An answered probe
closes the circuit. Open candidates are skipped and come back on a later pass;
when the only candidate left is open, the request waits for its probe time and
probes instead of failing (with `provider_retries = 0` it fails at once). Rebuilt chains share
entries that are still leased or retained for reloads, and use the new parameters;
in-flight chains keep their parameters. State resets on daemon restart and is
not shared with process-mode sub-agents. See [Provider circuit breaker](providers.md#provider-circuit-breaker)
for retention limits, counted failure classes and status surfaces.

When the `wasm-plugins` feature is enabled, an installed provider component can
be selected with `default_provider = "wasm:<exported-name>"`. Likewise,
`memory.backend = "wasm:<exported-name>"` selects an installed storage
component. The explicit `wasm:` namespace is required so plugins cannot shadow
built-in provider or memory backend names. These selections are supported by
TUI, line-mode and one-shot chat, the internal agent engine, gateway turns, standalone IM channels, delegated
agents, and process-isolated session workers.

### Path policy by autonomy level

- `full`: no path limits. The native file tools and the shell skip
  `workspace_only` and `forbidden_paths`; the native file tools still refuse
  parent traversal (`..`).
- `supervised` and `readonly`: a path is allowed exactly when it resolves
  inside the workspace (with `workspace_only = true`, default `false`) and outside
  every `forbidden_paths` entry (default empty), however it is written: relative,
  absolute, or `~/`. Set both keys when you lower the level.
  An absolute path inside the workspace is allowed; a path outside it, a
  forbidden path, and a symlink inside the workspace that resolves outside it
  are refused. Parent traversal (`..`), URL-encoded traversal and NUL bytes are
  refused at every level below `full`. `readonly` still refuses mutations.
- Below `full`, `file_read`, `file_write`, `file_edit` and `shell` check their
  paths before any approval prompt or reservation. A refused call ends with a
  `denied` status, no prompt and no reservation, and the result names the
  reason: `Path not allowed: <path> is outside the workspace`,
  `Path not allowed: <path> is a forbidden path`, or `Path not allowed: <path>
  resolves outside the workspace through a symlink` (for shell arguments:
  `path argument is outside the workspace: <arg>` or
  `forbidden path argument: <arg>`). The tool checks the same path again when it
  runs, because the file can change in between.

There is no spend ceiling unless you configure one. Leave
`max_cost_per_day_cents`, `[cost] daily_limit_usd` and `[cost] monthly_limit_usd`
out of the file for no limit; set a key and exactly that limit applies (`0`
refuses every priced turn). The signed child manifest carries "no ceiling" as
`u32::MAX` cents (4294967295, the same value the key accepts). Spend is still
recorded in the cost journal. With no limit set, no budget warning or
"budget exhausted" notice is produced. Neither `workspace_only` nor
`forbidden_paths` is set by default, and at level `full` the file tools and
shell ignore both anyway. `prx doctor` prints one neutral line
with the active autonomy level and never warns about absent limits.
`acknowledge_unrestricted_profile` is kept so existing configs still load and
no longer changes any output. There is no hourly action cap.

### Decision admission and autonomy

The shared turn decision service derives runtime effect permission from its
pinned execution security policy: `readonly` excludes side-effecting tools
(`read_only` is accepted as a compatibility alias; saved values use `readonly`)
and delegation, `supervised` requires applicable approval, and `full` permits
those candidates to be considered. This does not guarantee selection or bypass
scope ACLs, model support, cost limits, structural restrictions, or inherited
child capability limits.

Under `supervised`, a capability without exact call-scoped operation IDs cannot
supply an approval grant. It can be deferred or excluded and the turn can close;
this is not a promise that every write or delegation opens an approval prompt.
A resumed approval remains bound to its original exact call and cannot authorize
a different capability. Configuration defaults are unchanged.

### Scope rules

`[[autonomy.scopes.rules]]` narrows what a given sender / channel / chat type
may do. A rule matches when its `user`, `channel`, and `chat_type` criteria all
match; an unset criterion matches anything, and `"*"` matches explicitly.

A rule carries two independent ACLs, and they are **evaluated differently**:

| Field | Governs | Deny/allow order | Rule ordering |
|---|---|---|---|
| `tools_allow` / `tools_deny` | which tools may run | `tools_deny` first, then `tools_allow` (empty = no whitelist) | first matching rule decides |
| `send_allow` / `send_deny` | which recipients `message_send` may reach | `send_deny` first, then `send_allow` (empty = no whitelist) | every matching rule that carries an outbound entry is consulted |
| `assign_allow` / `assign_deny` | which `prx chat` sessions may be handed work | `assign_deny` first, then `assign_allow` (empty = **no reach at all**) | every matching rule that carries an assignment entry is consulted |

The outbound half is not first-match-wins on purpose. A rule with neither
`send_allow` nor `send_deny` says nothing about recipients and is skipped
entirely, and `send_deny` is checked against **every** matching rule. Without
that, a rule written for some unrelated reason — a `tools_deny`-only rule over
the same scope, say — would match first and silently disable every `send_deny`
below it, with no error and no denial. Only `send_allow` still depends on
order: the first matching rule with a non-empty whitelist is the one that
applies, and a whitelist that an earlier rule already shadows is a hard config
error rather than dead configuration.

When no rule matches, or a matching rule sets no `send_allow`, the destination
channel decides: sending on the turn's **own** channel is allowed (the
long-standing behaviour), and `message_send`'s explicit `channel` argument
pointing anywhere else is denied. Cross-channel sending is therefore opt-in per
sender, and a denial is never retried on the current channel.

Outbound entries are `{channel}:{recipient}`; a bare `"*"` matches every
destination and either segment may be `"*"`. The entry is split at its first
colon, so recipients that contain colons themselves (JIDs, group ids) stay
intact. A malformed entry — no colon, or an empty segment — is a hard config
error, because a `send_deny` typo that silently matched nothing would fail
open.

#### Recipient spellings

The same person is reachable under more than one string. `send_deny` therefore
matches the recipient after folding the spellings that are **derivable from the
identifier itself**:

- a JID's `:device` suffix, in either position (`1234@s.whatsapp.net`,
  `1234:2@s.whatsapp.net` and `1234@lid:2`), and the server's letter case;
- one leading `+` — the WhatsApp Cloud API strips it before sending, so
  `+15550001111` and `15550001111` are one account;
- a UUID's letter case and hyphenation, both of which Signal accepts.

A colon in a recipient that is *not* a JID is left alone, because it is part of
the identifier: a Telegram forum topic is `{chat_id}:{thread_id}` and denying it
must not deny the parent chat.

`send_allow` gets **none** of this folding and is matched exactly as written.
Folding is a guess about which two spellings mean the same person; a wrong guess
may refuse a send, but it must never be what grants reach to one.

> **Aliases that are not derivable are not covered.** A WhatsApp LID
> (`<id>@lid`) carries a different number from the same contact's phone JID
> (`<number>@s.whatsapp.net`), and a Signal account's UUID is unrelated to its
> E.164 number. Correlating either pair needs a mapping table — whatsmeow's
> `whatsmeow_lid_map`, or the Signal server — that the policy layer does not
> hold, and that may simply be absent, in which case "no mapping" would read as
> "not the same person" and fail open. Write one `send_deny` entry per
> identifier form the contact can appear under, or deny the whole channel with
> `"{channel}:*"`, which is the only alias-proof form.

```toml
[[autonomy.scopes.rules]]
channel = "wacli"
# WhatsApp turns may never message this number, on any channel.
send_deny = ["*:+15550001111"]

[[autonomy.scopes.rules]]
user = "uuid:untrusted-user-uuid"
tools_allow = ["memory_recall"]        # whitelist-only tools
send_allow = ["telegram:12345"]        # whitelist-only recipients
```

The outbound decision defaults to **allow for the channel the turn already
owns** and **deny for any other channel**: sending a reply back where the
message came from behaves exactly as it did before scope rules existed, while
reaching a different channel requires an explicit `send_allow` entry. Rejections
name only the destination channel and the recipient's stable audit fingerprint,
never the plaintext recipient. `autonomy.scopes.default` applies to tool access
only — it does not gate recipients.

A send that arrives over `POST /api/channels/{name}/send` (what `prx chat` uses,
see [`[chat.daemon]`](#chatdaemon)) has no inbound conversation behind it, so it
is authorized as a send **from the operator plane channel `api`** by an unknown
sender with an unknown chat type. Two consequences: it is always cross-channel,
so it is denied until an operator opts in; and rules for it are written against
`channel`, since `user` and `chat_type` cannot match it.

```toml
[[autonomy.scopes.rules]]
channel = "api"
# Let a chat session message this one WhatsApp number through the daemon.
send_allow = ["wacli:15550001111@s.whatsapp.net"]
```

A turn driven by the gateway's webhook surface is the same story from the other
side. It owns no messaging channel of its own — its replies leave through
whichever channel handle the daemon registered — so scope rules are matched
against the channel the turn actually **came from**: `webhook` for
`POST /webhook`, and the platform's own name (`whatsapp`, `linq`, …) for a
channel webhook. The same-channel default still measures against the handle the
turn replies through, so naming the origin only brings more rules into play; it
never mutes a turn that no rule constrains.

```toml
[[autonomy.scopes.rules]]
channel = "webhook"
# A generic webhook turn may answer, but never reach out to anyone else.
send_deny = ["telegram:*", "signal:*"]
```

### Assigning work to a `prx chat` session

A message arriving on a channel can make a **specific** `prx chat` session do
something: the daemon keeps a mailbox per registered session and chat pulls from
it (`POST /api/chat-sessions/{id}/assign`, see the chat-session API). Because an
assignment starts work on a *different* entry point, it is governed separately
from outbound messaging and the default is the other way round.

**Assignment is default-deny.** With nothing configured, no channel
correspondent can assign anything — not even on their own channel, and
regardless of `autonomy.scopes.default`, which governs tool access only. There
are exactly three ways through:

1. **An owner.** `autonomy.scopes.assign_owners` lists `{channel}:{sender}`
   origins that may hand work to any session this daemon knows about. The
   identity compared is the one the runtime recorded for the turn, not anything
   a model or a request body claimed.
2. **An explicit grant.** `assign_allow` on a matching rule names the sessions
   that scope may reach, as `{label}:{session_id}` pairs.
3. **The operator plane.** A request that satisfied the gateway's bearer token
   is already the local operator and does not consult these rules. It may
   optionally name an origin (`on_behalf_of`), which only *adds* that origin's
   rules — it can never widen what the token already permits.

`assign_deny` sweeps **every** matching rule, so it can never be shadowed by an
earlier one, and it outranks both `assign_allow` and `assign_owners` — an owner
named in a deny entry is refused. Only `assign_allow` depends on order, and a
whitelist an earlier rule already shadows is a hard config error, exactly as for
`send_allow`.

Assignment entries are matched **literally**: a chat session id is generated by
this daemon and has one spelling, so there is no alias to fold and no guess to
make. The `label` half is the name the chat process registered under, which is
convenient for following one workstation across restarts — but it is
**self-declared**, so where that matters, name the session id instead.

```toml
[autonomy.scopes]
# The phone that owns this daemon may assign work to any chat session.
assign_owners = ["wacli:15550001111@s.whatsapp.net"]

[[autonomy.scopes.rules]]
channel = "telegram"
# A Telegram correspondent may only drive the session labelled "workstation",
# and never the one quarantined below.
assign_allow = ["workstation:*"]

[[autonomy.scopes.rules]]
assign_deny = ["*:11111111-2222-3333-4444-555555555555"]
```

Refusals name the origin and the target session only by their stable audit
fingerprints, never in plaintext — the same fingerprints the work registry and
the session listing use, so one party reads identically everywhere.

Every accepted assignment gets a row in the work registry (`prx tasks list`) for
as long as it is outstanding, and killing that row discards it from the mailbox
and records a `cancelled` result. That is deliberate: nothing here expires, so a
session that has stopped pulling is *reported* as `silent` and never evicted,
and being seen is what makes a stuck assignment endable.

**The mailbox survives a daemon restart.** Registrations, queued assignments,
acknowledgements and results are written through to
`{workspace}/state/chat-mailbox.db` (SQLite, created `0600`) before the caller
is answered, and the gateway replays the file on the way up. Three consequences
are worth knowing:

- **A chat keeps its session id and its token.** Only the token's SHA-256 is
  stored, so the check that authenticates a pull after a restart is the same
  check it was before one. A chat does not need restarting, and does not
  re-register.
- **Work handed out but never acknowledged goes back to the head of the queue**,
  exactly as it does on the next pull. Work the session *did* acknowledge stays
  acknowledged: the chat holding it usually outlives the daemon, and
  redelivering it would be the daemon deciding a live chat had lost it.
- **Liveness is not reset by the restart.** A restored session reports the age
  of its last real pull, so a chat that died with the daemon reads as `silent`
  rather than as freshly `polling`.

Durability never costs availability: if the database cannot be written, the
mutation is logged at `error` and the in-memory mailbox carries on, so a full
disk degrades the guarantee instead of refusing live work. Deleting the file
while the daemon is down is therefore a supported way to reset the mailbox — a
chat whose session went with it registers again by itself on its next poll.
Degraded durability is reported rather than only logged: the mailbox publishes
`writes_total`, `writes_failed`, `lock_contention` and `durable` next to every
other database this process keeps, in `prx tasks pools` and
`GET /api/runtime/pools`.

Three further guarantees hold while more than one request touches a session at
once:

- **A later transition always wins on disk.** Mailbox writes leave the session
  state lock before they run, so a contended database cannot freeze a session;
  each write carries the revision it was planned at and the store refuses one
  older than the row already holds. An acknowledgement therefore cannot be
  overwritten by a delivery that was planned before it, and no restart hands
  acknowledged work back out.
- **Retiring work and recording its result are one commit**, as are a
  deregistration and the cancellations that cascade with it. A write that fails
  leaves the work outstanding — where the next pull or the next restart finds
  it — instead of losing the work and the answer together.
- **Reporting a result is idempotent.** A chat whose report lost its response
  retries it and is answered with the sequence the first report recorded, for as
  long as that record is retained. A retry never mints a second completion.

Mailbox persistence runs on the blocking pool rather than on the API's async
workers, and one request spends **one** contention budget however many rows it
touches. A database another process is holding therefore slows the chat sessions
using it and leaves the rest of the API answering.

### Chat recovery diagnostics

Local recovery failures show the run and store filenames in the chat reply.
Full store paths stay in the redacted error chain in `chat.log`. Invalid
quarantine markers warn once per marker per run with recovery guidance.

### Debug dump of compiled requests

Set `OPENPRX_DEBUG_REQUEST_DUMP=<dir>` to write one JSON file per compiled
model request. It is an environment variable only (no config key), read once
per process; unset or empty writes nothing. The directory is created with mode
`0700` when missing; an existing directory keeps its mode and only the files are
forced to `0600`. On non-unix platforms the files inherit the directory's
permissions.

Files are named `<run>-<round>.json`: `<run>` is the run id with every byte
outside `[A-Za-z0-9_-]` replaced by `_` (`norun-<unix millis>` when the request
has no run id) and `<round>` is the round number in the run, starting at 1. An
existing name is never overwritten; `-<n>` is appended instead. Each file holds
`model`, `provider`, `system`, `messages` (role and content; tool calls and
tool results are part of the content as sent) and `tools` (names only).

Every string value is masked with the same secret redaction the rest of PRX
uses. A message content that is a JSON object or array (native tool calls and
tool results) is masked field by field and written as structure, including JSON
held inside a string such as tool call `arguments`; the provider text uses the
provider renderer, which also masks URL query values. The files still contain
user text in masked form. Memory forget and erase do not remove these files.
Delete them after use. A write failure logs one warning per process with the error kind only and
never affects the turn.

### `[chat.daemon]`

`prx chat` deliberately opens no IM connection: a second listener on the same
account would race the daemon for inbound messages. Its `message_send` therefore
asks the daemon to deliver, which is an ordinary authenticated call to the
daemon's control plane.

| Key | Default | Meaning |
|---|---|---|
| `chat.daemon.url` | derived from `[gateway] host`/`port` | Base URL of the daemon gateway. The default is right whenever chat and daemon share a host; `0.0.0.0` resolves to loopback. |
| `chat.daemon.token` | empty | Bearer token for the control plane. Required unless the daemon runs with `gateway.require_pairing = false`; without it the daemon answers `401` and the send is refused. |

```toml
[chat.daemon]
url = "http://127.0.0.1:16830"
token = "prx_..."
```

The token is the same kind `prx tasks --token` takes. A paired token is stored
in `gateway.paired_tokens` as a hash, not as plaintext, so the value here is the
one handed out once at pairing time — a hash copied from the config file will
not authenticate.

#### Being assigned work

The same two keys decide whether this chat *takes* work as well as sends it.
When either `chat.daemon.url` or a usable credential is present, chat registers
itself with the daemon at startup, polls its mailbox, runs what it is handed
through the ordinary turn machinery, and reports the reply back. With neither
set it does not try: the fallback daemon address is `[gateway]`'s own bind,
which every chat has whether or not a daemon listens there, so an unconfigured
chat that tried anyway would announce a refusal on every start.

- **It never blocks startup.** Registration runs in the background; a daemon
  that is down costs this chat the ability to be assigned work and nothing else,
  and says so once in the transcript.
- **It registers under the workspace directory's name.** That is the `{label}`
  segment an `assign_allow` entry matches. The daemon treats it as self-declared
  and does not verify it, so name the session id instead when that matters.
- **Assigned work is never silent.** Each arrival is announced with the channel
  and redacted sender it came from and how it was dispatched, and each result
  handed back is announced too.
- **The poller is ordinary in-flight work.** `/sessions` lists it and
  `/kill --daemon d<N>` ends it, the same as any other daemon request.
- **The mailbox is not rate limited.** By default no authenticated `/api`
  request is rate limited (`gateway.api_rate_limit_authenticated = false`);
  `gateway.api_rate_limit_per_minute` then bounds only requests that fail
  authentication, per client address. Setting `api_rate_limit_authenticated =
  true` restores the older per-token quota on authenticated routes. The two
  mailbox endpoints (`POST /api/chat-sessions/{id}/inbox/pull` and
  `.../result`) stay outside the quota layer either way, because they are one
  local process polling for work already addressed to it rather than a caller
  reaching in. What guards a mailbox is the per-session token, not a quota.
  Migration: `api_rate_limit_authenticated` is an additive key; a config that
  sets `api_rate_limit_per_minute` keeps that value, which now applies to
  failed-authentication traffic only unless the new key is set.
- **Exiting withdraws the session.** Nothing on the daemon side expires a chat
  session, so a chat killed with `SIGKILL` leaves a row listed as `silent` until
  an operator reaps it with `DELETE /api/chat-sessions/{id}`. The row survives a
  daemon restart too — the mailbox is persisted — so reaping it is an operator
  act rather than something a restart does by accident.
- **A daemon restart no longer loses assignments.** Queued work is replayed from
  `{workspace}/state/chat-mailbox.db` and the chat carries on pulling with the
  same session id and token. If the file *is* removed, the pull is refused with
  `unknown_session` and the chat registers again by itself on its next poll.
- **A report of work that was killed is refused, not acknowledged.** Reporting an
  assignment twice answers with the original sequence, so a retry after a lost
  response is safe. Reporting one an operator killed in the meantime is answered
  `409` with code `assignment_cancelled` and the reason the work ended: the
  cancellation already stands in the result feed, and the late report is neither
  recorded as a second result nor silently acknowledged as the session's own.

The three dispositions map onto paths chat already had: `queue` joins the input
backlog, `steer` joins it in front (the same place `/now` puts a typed line),
and `interrupt` ends the turn in flight through the same local path `Ctrl+C`
uses and *then* joins it in front. `interrupt` is an explicit act by whoever
assigned the work — never a timeout, and nothing here runs a clock.

Agentic delegates fail closed when `allowed_tools` is missing or empty. Named
entries select only matching eligible parent tools. Use `allowed_tools = ["*"]`
to explicitly inherit every eligible parent tool except `delegate`; the
wildcard cannot be mixed with names. Tool inheritance does not bypass the
child runtime envelope, scope policy, side-effect gate, approval, or audit.

Compliance controls are operator-classified and evidence-bearing. Generated
server/full configurations enable the first-contact AI interaction notice but
leave the EU risk classification as `unclassified`; PRX does not infer legal
applicability. First-contact notices serialize per channel, peer and notice
version; a slow peer does not hold up notices for other peers. See [Evidence-bearing compliance controls](compliance-controls.md)
for high-risk classification, declaration, incident workflow, evidence, and
rollback examples.

`HEARTBEAT.md` remains the editable periodic checklist. When heartbeat is
enabled, its dash-bullet entries are reconciled into stable recurring Xin
tasks; Xin is the always-available execution scheduler.
Reordering the file preserves task IDs, removed entries are disabled, and the
configured prompt, interval, and active-hour window remain authoritative.

Xin has an operator CLI matching the LLM tool management surface:

```bash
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

Use `pause` to prevent future claims while allowing active work to finish. Use
`cancel` to revoke an active task/step lease and stop that execution. Calendar,
timezone, and delayed scheduling remain the responsibility of `prx cron`; Xin
owns autonomous interval work and durable ordered workflows.

## Shared Memory Fabric

PRX treats `chat`, `agent`, `gateway`, `channel`, `delegate`, and `sessions_spawn` as different message entrypoints over one workspace memory fabric.

- `message_events` stores normalized user, assistant, tool, and worker events.
- `memory_events` is the outbox/cursor stream used by SQLite polling watchers.
- `memories` stores promoted long-term semantic facts.
- `auto_save` no longer controls the base message log; it gates semantic promotion for backward compatibility.
- An inbound user message is stored with its secrets masked, by the same redaction as event rows and tool texts, on every entry: terminal chat, `prx agent`, the embedded `Agent` API, the gateway (webhook and Console, rf `context` input included) and every channel (the Ramflux bridge included). That covers its `message.created` event (and so the gateway sync stream), the Console and channel transcript rows, and the promoted copy. Text without a secret is stored byte for byte; a message that is only a secret is stored as the mask. The model receives the message as typed for that turn; later turns replay the stored, masked text, also within the same running process (the live history of a terminal chat and the conversation cache of a channel hold the masked text once the message's own turn is over). Attachments and their digests are not changed. Scheduled (cron, Xin) and worker inputs are stored as given.
- A promoted user message (`user_msg:<run-id>`, from chat, `prx agent` and the embedded `Agent` API) is stored with its secrets masked by the same redaction as event rows and tool texts, including a credential-shaped value written after a secret word without `=` or `:` (`token abc123zz`, `api key 0123abcd4567`). A memory stored with the `memory_store` tool keeps its content as given.
- The embedded `Agent` API additionally honors `semantic.auto_promote_user_messages` and `semantic.min_chars`. It promotes only original user input, using an owner-scoped `user_msg:<run-id>` key and source session/event metadata. It leaves legacy `user_msg` entries intact. Unsupported owner-aware writes are skipped with a content-free warning; model execution continues. See [embedded API admission](unified-turn-context.md#embedded-agent-api-admission).

`[memory.events]` controls raw/quasi-raw event recording. Turning it off stops new fabric event rows for entrypoints wired through `MemoryFabric`. `record_tool_events` (default `true`) controls the `tool.call.recorded` and `tool.result.recorded` rows: one per tool call and one per result, with the run, round and call id in the payload, the redacted inline result text, and the document reference when an oversized output was stored. They are not chat messages and are not sent on the gateway sync stream. On the gateway session route (Console and rf) the next turn's request replays the previous turns' tool calls and results from those rows, between the user message and the assistant reply, paired by run, round and call id; a result with a stored document is replayed as its preview plus the reference. When the request would exceed the compaction warning threshold, the oldest replayed results become one-line stubs (tool, status, size, document reference) before the context switch runs. The same setting stores, in a `message.attachment.recorded` row, the recalled-memory text and date line sent with each user message, so an earlier user message keeps its bytes on later turns; with the setting off, sessions are replayed as before. Terminal chat (`prx chat`) replays them too: after each turn, and when a saved session is resumed and its saved turns pair one to one with the message events, each reply's tool rounds are read back from these rows and placed before it; a reply that cannot be tied to its run keeps its tool evidence line. `prx chat --transcript <SESSION>` prints these rows, with the session's messages and per-request usage, as one JSON document ([chat transcript export](chat-transcript-export.md)).

`[memory.semantic]` controls promotion from event/message content into durable semantic memory. Assistant promotion is disabled by default to reduce noisy self-generated memory.

Unseen scheduled results reach the owner as a note. Each scheduled run writes a `schedule.result.recorded` row. Results of tasks and jobs created from the `prx xin add` / `prx cron` CLI or from the terminal are written under the terminal owner, so they appear as this note in `prx chat`. At the opening of the owner's next Console or terminal chat turn, the rows of the owner's agent partition that the owner has not seen are read, newest first, and shown in one `[Scheduled results]` block placed after the hook context and before the date line. Rows are grouped per scheduled session: one line per group shows the newest run; older failed attempts are dropped, and older successful runs count as `(+k earlier)`. The note shows at most 10 lines, and only results finished within the last 7 days; each line keeps at most 200 characters of the reply. The block is stored with the turn and replayed with it. The seen mark is a `schedule.result.seen` row in the same step, so the next turn does not repeat the note. Webhook, scheduled and child turns show no note. A result whose task is owned by another owner, or that belongs to another agent partition, is not shown. Encrypted-scope memories show no note.

For `sessions_spawn`, `task` runs an in-process sub-agent and `process` launches a worker process. Process mode uses a manifest with `memory_strategy`, `shared_memory_db_path`, and `worker_memory_db_path`; the default `shared_fabric` strategy writes worker events into the parent workspace fabric while still keeping the execution boundary explicit. Set `[sessions_spawn].process_memory_strategy = "isolated_private"` for a private worker DB. `hybrid` is fail-closed because no production merge consumer or merge/reject/ack/cleanup protocol exists; use `shared_fabric` or `isolated_private` instead.

A process worker keeps a private per-run directory (`<workspace>/workers/<run_id>` unless `worker_workspace_root` is set) for its own state only: the sealed manifest snapshot, the isolated memory database, the identity copy and the cleanup target. Its tools, security policy root, hooks and prompt skills use the parent workspace, and its shell and file working directory is the sealed `runtime.workdir` or, when that is unset, the parent workspace. Files a process child writes by relative path therefore persist in the parent workspace after `cleanup_on_complete` removes the private directory, and the child sees the workspace skills, `mcp.json` and `.env` like a task child.

Recursive child delegation is the default: a child session equals the main
session, so a spawn without `allow_delegation` (or with `true`) lets the child
spawn its own children, and an explicit `allow_delegation: false` makes a
child that cannot. Where the depth bound leaves no room, a spawn without the
flag gives a child that cannot spawn, while an explicit `true` is refused.
There is no operator setting. A child's `sessions_spawn` passes
the same gates as a root session's at the same autonomy level (Full: no
approval; Supervised: the ordinary side-effect approval; ReadOnly: refused).
Only spawn depth, the funded budget and integrity checks bound nesting. See
[recursive child grants](tools.md).

The two modes also differ in the credential a named agent's child uses when the agent's `provider` is the gateway's own provider (any spelling of the same identity). Task mode reuses the gateway's provider chain, with the root `api_key` at the root `api_url`, and ignores the agent's own `api_key`. Process mode passes the agent's `api_key` to the worker, which presents it to that provider's default catalog host, because an `[agents.<name>]` entry has no URL field. In both modes a key only goes to its own provider identity.

## Standalone Webhook Ingestion

`[webhook]` is the authenticated external-event receiver used to synchronize
topics. `token` is always required when enabled. `signing_secret` is optional;
when configured, bearer/token authentication and a valid HMAC-SHA256
`X-Webhook-Signature` are both required.

Durable ingestion currently supports configured `sqlite` and `lucid` memory
backends. Other configured backends fail startup explicitly instead of silently
writing a separate local `brain.db`. SQLite/Lucid ingestion persists a durable
pending/committed/failed state and atomically commits the topic, participant,
eligible memory, and memory-fabric outbox row. Failed or expired pending attempts
can be retried with the same idempotency identity.

### Native Sylvode SSE Connector (`[webhook.sylvode]`)

PRX includes a native Server-Sent Events (SSE) connector for Sylvode bot streams
(`sylvode.bot_event.v1`) and user OAuth delegated streams
(`sylvode.delegated_event.v2`):

```toml
[webhook.sylvode]
enabled = true
connector_id = "prx-main"
base_url = "https://sylvode.example.com"
# Optional bearer token (svb_... for bot mode, sva_... for oauth mode); encrypted at rest.
# Falls back to OPENPRX_SYLVODE_TOKEN when omitted.
# token = "sva_..."
# Optional OAuth 2.1 refresh token for automatic silent renewal on reauth/401; encrypted at rest.
# Falls back to OPENPRX_SYLVODE_REFRESH_TOKEN when omitted.
# refresh_token = "..."
# oauth_client_id = "ramflux"
# oauth_resource = "https://sylvode.example.com/api"
mode = "bot" # or "oauth" (/api/v1/oauth/events/stream?spec=v2)
mcp_surface = "mcp_http"
ca_cert_path = "/etc/ssl/sylvode-ca.pem"
types = ["task.assigned", "approval.requested"]
project_key = "PRX"
# Optional Ramflux delivery target for interactive approval.requested Button cards:
# ramflux_channel = "main"
# ramflux_conversation_id = "conv-ops-1"

[webhook.sylvode.project_routes]
PRX = "proj-prx-local"
```

When `enabled = true` and `base_url` is set, `prx daemon` supervises the native
Sylvode SSE stream under hot-reloading config generations. Authentication uses
`Authorization: Bearer <token>` and optional `X-Sylvode-Mcp-Surface` headers
(tokens are never placed in query parameters). In `oauth` (`delegated_event.v2`)
mode with `ramflux_conversation_id` configured, incoming `approval.requested`
events carrying an `action_token` are delivered as interactive Ramflux
`reply.surface` cards with `Approve` (`primary`) and `Reject` (`danger`) buttons
(without exposing `action_token` on the wire or binding Ramflux's internal
`Approval` host slot). Clicking a button returns `inbound.surface_action` to PRX,
which directly executes `POST /api/v1/oauth/actions/execute` with
`{"action_token", "action", "payload"}` and a deterministic `Idempotency-Key`.
Resumption cursors (`Last-Event-ID`) and a bounded 2,048-entry deduplication
ring are persisted atomically to `<workspace_dir>/state/sylvode-cursors.json`
under an exclusive `fs2` file lock. HTTP `429`/`503` `Retry-After` responses are
honored, `sv.control` `resync_required` clears the stored cursor before
reconnecting, and `revoked`/`reauth` stop the stream cleanly.

## Removed Configuration Keys

prx does not cap how much work runs at once and does not impose timeouts on
agent work, so the keys that expressed those ceilings are gone. A few others
named limits no code path ever applied.

A config that still contains one of these keys **keeps loading**: the key is
dropped and a `WARN` names the file and line so you can delete it when
convenient. Nothing rewrites your config files. A `POST /api/config` body
or a `config.patch` that carries one of these keys is applied without it,
and the response's `warning` names the key; a raw
`PUT /api/config/files/{name}` stores the file as written (the key has no
effect) and its response carries the same `warning`.

| Removed key | Why |
|---|---|
| `agent.max_tool_iterations` | progressing agent work has no arbitrary tool-round ceiling |
| `agent.max_history_messages` | conversation retention is by age (`memory.message_retention_days`, `memory.conversation_retention_days`), not by a message count; the context-token budget decides what is sent, not what is kept |
| `agent.parallel_tools` | no concurrency ceiling to switch |
| `agent.tool_dispatcher` | never read: the tool-call wire form follows the provider's capabilities |
| `agent.read_only_tool_timeout_secs` | no timeouts on agent work |
| `agent.concurrency_kill_switch_force_serial` | staged rollout retired |
| `agent.concurrency_rollout_stage` | staged rollout retired |
| `agent.concurrency_rollout_sample_percent` | staged rollout retired |
| `agent.concurrency_rollout_channels` | staged rollout retired |
| `agent.concurrency_auto_rollback_enabled` | staged rollout retired |
| `agent.concurrency_rollback_timeout_rate_threshold` | staged rollout retired |
| `agent.concurrency_rollback_cancel_rate_threshold` | staged rollout retired |
| `agent.concurrency_rollback_error_rate_threshold` | staged rollout retired |
| `[agent.compaction.os_paging]` (whole table) | OS paging was removed; long sessions are handed off by the context switch |
| `agent.compaction.memory_flush` | the memory flush belonged to the removed summary modes |
| `sessions_spawn.max_concurrent` | sub-agent fan-out is uncapped; use `prx tasks` to see and end runs |
| `sessions_spawn.max_spawn_depth` | legacy global limit is ignored; nesting is bounded by the sealed spawn depth |
| `sessions_spawn.max_children_per_agent` | per-session fan-out is uncapped |
| `scheduler.max_concurrent` | due cron jobs all start at once; use `prx tasks` to see and end them |
| `xin.max_concurrent` | due Xin work is no longer capped by an arbitrary configuration ceiling |
| `xin.max_tasks` | the persisted Xin task store no longer has an arbitrary task-count ceiling |
| `autonomy.max_actions_per_hour` | no hourly action budget |
| `gateway.request_timeout_secs` | no request deadline on gateway handlers |
| `channels_config.message_timeout_secs` | the global per-turn channel wall clock is gone; ramflux still uses `channels_config.ramflux.turn_wall_clock_secs`. A stalled turn is ended by `runtime.idle_hang_secs` when the operator sets it, any turn by `prx tasks kill` |
| `channels_config.matrix` | the Matrix channel was removed; the section is ignored and can be deleted |
| `runtime.idle_hang_max_total_secs` | no absolute wall-clock ceiling on a progressing turn |
| `agents.<name>.max_iterations` | delegated agents have no arbitrary tool-round ceiling |
| `security.audit.sign_events` | audit signing was never implemented; the setting had no effect |
| `[security.resources]` (whole table) | never enforced by any code path |
| `memory.events.retention_days` | never read by the hygiene pass |
| `skill_rag.top_k` | the prompt publishes the skill catalog whole; the key is accepted with a warning and ignored |
| `[causal_tree]` (whole table, every key) | removed with the decision plane; refused at load as an unknown configuration path. The turn limits moved to `[decision_engine]` |

The `sessions_spawn` tool also no longer accepts `max_iterations` or
`timeout_seconds`; task-mode and process-mode sub-agents share the same
unbounded execution contract.

A key that is merely **misspelled** is still a hard error. The exact paths
above are absorbed, and so is a second family of removed **module gates**
(boolean switches that used to turn whole capabilities on). Those include
`modules.*` (`memory`, `channels`, `network`, `security`, `scheduler`,
`agent`, `identity`, `routing`, `tools`, `integrations`, `nodes`, `cost`,
`observability`), plus `cost.enabled`, `heartbeat.enabled`,
`query_classification.enabled`, `task_routing.enabled`, `scheduler.enabled`,
`xin.enabled`, `http_request.enabled`, `web_search.enabled`,
`multimodal.enabled`, `skills.enabled`, `skills.auto_discover`,
`skill_rag.enabled`, `sessions_spawn.enabled`, `self_system.enabled`,
`webhook.enabled`, `memory.events.enabled`, `nodes.enabled`,
`router.enabled`, `composio.enabled`, `channels_config.wacli.enabled`,
`security.audit.enabled`, and `agent.compaction.os_paging.enabled`. A typo
such as `max_actions_per_hourr` still stops the load with
`Unknown configuration path(s)`.

## Workspace Files

| File | Purpose | Editable by agent |
|------|---------|-------------------|
| `SOUL.md` | Core values and personality | Never |
| `AGENTS.md` | Operating rules | Yes |
| `THINKING.md` | Cognitive framework | High bar |
| `IDENTITY.md` | Self-description | Yes |
| `MEMORY.md` | Long-term memory | Yes |
| `HEARTBEAT.md` | Periodic task checklist | Yes |
| `USER.md` | User profiles and permissions | Observations only |
| `TOOLS.md` | Tool-specific notes | Yes |
| `memory/YYYY-MM-DD.md` | Daily logs | Auto-created |

These files are automatically injected into the agent context at startup.

When `MEMORY.md` is longer than the per-file cap (60,000 characters, or 6,000 with `agent.compact_context = true`), the prompt does not keep its head. It shows an index: a count line `[Memory index: newest first, N of M entries]`, then the newest generated entries (those written as `- [<stamp>] **<key>**:`) in reverse file order, each cut to 400 characters, and a footer counting the older entries that memory search or `memory_get` can read. Entries that the SQLite mirror has updated are moved to the end of the file, so they appear first. Any text before the first entry is kept only up to a quarter of the cap. A file under the cap, or one without generated entries, is injected unchanged. This is a system-prompt rendering only; who may write `MEMORY.md` is unchanged.

**Session memory index.** Each session also gets a memory index of its newest core memories (owner and agent partition only, `sensitivity = 'normal'` only, newest first by write order). It is read at the first turn of a session and recorded once as a `context.prefix.recorded` row; every later turn of that session sends the same recorded text, even when memories changed meanwhile. The index is refreshed only after a context handoff (`context.switch.created`) of the session. The index is at most 200 memories, 160 characters of content each, and 4,000 characters in total (1,500 with `agent.compact_context = true`); a longer index ends with a count of the entries not shown. A session with no core memory sends no index section and records a marker row with no sections, so the store is read once per session and a later memory write does not add an index until a handoff. Forgetting or deleting a memory deletes the session index rows of its owner and workspace, so the next turn renders a fresh index. With `memory.events.record_tool_events = false` the index rows are not stored, so the index is rendered again on every turn; this is the operator's choice. No setting turns the index off.

## Memory Backends

| Backend | Description |
|---------|-------------|
| **SQLite** | Default, local, FTS5 full-text search + vector search |
| **Lucid** | Local SQLite store plus a Lucid executable for remote recall |
| **PostgreSQL** | Scalable, multi-user |
| **Markdown** | File-based, human-readable |

Run-keyed approvals and turn-terminal recovery need
`memory.events.record_user_messages = true` and a memory backend with a
recovery repository: `sqlite`, or `lucid` through its local SQLite store.
PostgreSQL has dedicated read-only ports but no recovery repository, and
`markdown`/`none` are unsupported. See the
[backend support matrix](decision-engine.md#memory-backend-support) and
[Terminal evidence and restart recovery](decision-engine.md#terminal-evidence-and-restart-recovery).

With event recording enabled, SQLite, Lucid's local store, and encrypted
SQLite scopes commit the terminal events, recovery attestation, and an
authenticated cost outbox together. A metered terminal records
`projection_pending`; cost projection follows the commit and retries at startup,
including when the advisory decision engine is disabled. Projection failures after
the durable commit are logged and deferred; they do not fail the committed turn.
Repeated authenticated acknowledgements succeed. Projection reuses an
identical settlement, leaves I/O failures retryable, and blocks conflicting or
incomplete ledger rows without truncating them. Restart repair does not repeat
provider or tool execution. Subscription and unknown pricing dispositions do
not append monetary ledger rows. PostgreSQL retains its existing terminal path.
When reply text would exceed the serialized recovery-claim limit, the terminal
binds its SHA-256 digest and byte length instead of retaining the text in the
claim. Assistant history retains the reply for subsequent turns. The first
webhook response still returns the reply. A duplicate, including after a restart,
returns `409` with `status: "replay_unavailable"` and `result_hash`, without
calling the provider again. Altered or unavailable authentication evidence
refuses replay. All recovery size limits remain unchanged.

Keep the workspace's `.recovery_keys` directory with its database backups.
Conversation erasure removes the recovery attestation while retaining the
outbox's redacted usage facts. Rollback must preserve both keys and stored
records.

Prompt memory recall is produced independently of decision selection. Each turn
uses its authenticated owner, workspace and session scope, including owner
isolation for external origins. The composed recalled context is capped at
24,576 bytes. On a small window (a recall budget of 8,192 bytes or less, which callers derive from a window of about 16k tokens), the semantic memory block is placed before the shared events, so the shared block is the first to be cut. When `memory.events.record_user_messages = false`, historical user-message
recall is suppressed; semantic facts, documents and assistant history remain
available. Scoped recall excludes stale and future-dated rows and projects image
markers before bounding the retrieval query to 1024 bytes, including in traces.
When scored semantic recall has no matches, scoped prompt recall also uses the
repository’s bounded keyword read (up to five fresh, redacted summaries). This
fallback skips content retrieval when the source-scoped keyword count is empty.
It can add up to five seconds before the prompt; backend errors and timeouts
produce a warning without query text or backend error details.
The current turn’s semantic promotion is excluded by its autosave key and, when
available, its source message event ID. Scored and keyword recall apply these
exclusions across CLI, chat, channels, gateway (webhook, WhatsApp and Linq), and
child turns; custom-loader reads in agent turns apply both too. The key exclusion
also applies when user-message recording is disabled or event
persistence fails. Recall never compares memory content with the live input, so a
prior fact whose text equals the live input is kept. Historical user turns whose
trimmed text equals the trimmed live input are still skipped in the current-session
context; this comparison uses the untransformed input, not the 1024-byte retrieval
query. Unscoped remote hits are never used for scoped prompt recall: a Lucid service
hit carries no owner or event provenance, so it is dropped even when its text
matches. Markdown entries are stored on one line (embedded line breaks become
spaces), so each stored value reads back as one entry with its own key. Remaining
limitation: a Markdown key that contains `**:` is split at that marker on read. Keyword
hits have no semantic score; `memory.min_relevance_score` continues to filter
scored semantic recall. Decision-selected retrieval remains available to the
decision engine. Channel and child turns that close without execution skip prompt
recall and its document trace.

### Embeddings and vector recall

New installations enable credential-free local embeddings by default:

```toml
[memory]
embedding_provider = "local"
embedding_model = "prx-local-hash-v1"
embedding_dimensions = 384
vector_weight = 0.7
keyword_weight = 0.3
```

The built-in provider is deterministic, keeps memory content on the host, and
requires no model download or API key. It combines token and character n-gram
features, so it improves similarity recall over keyword-only search without
claiming the semantic quality of a dedicated embedding model. Set
`embedding_provider = "none"` to opt out explicitly, or configure `openai` or
`custom:<URL>` with a compatible model for richer semantic matching. Changing
provider, model, or dimensions requires reindexing existing vector-bearing
memory rows; stale vectors are not mixed with the active index.

#### Upgrading from a configuration written before 0.8.10x

`memory.embedding_provider` defaulted to `"none"` before 0.8.10x. A
configuration that never wrote the key therefore turns local vector recall **on**
when the binary is upgraded, with no configuration change: recall then spends
one embedding computation and one similarity scan per turn. Nothing else about
the memory store changes, and keyword/FTS recall is unaffected.

`prx doctor memory` reports the inherited default, and `prx chat`, `prx daemon`,
`prx gateway` and `prx channel start` log it once at startup:

```
embedding_provider not set; defaulting to local vector recall since 0.8.10x,
set memory.embedding_provider = "none" to disable
```

`prx chat` redirects its log to `chat.log`. The directory is selected by
`--config-dir`, then `OPENPRX_CONFIG_DIR`, then the default `~/.openprx`.
For that entry point the line is also written to stderr before the TUI takes
the screen and shown once on the first screen of the session:

```
note > embedding_provider not set; defaulting to local vector recall since 0.8.10x, set memory.embedding_provider = "none" to disable
```

Write the key either way to settle it and silence the notice:

```toml
[memory]
embedding_provider = "none"   # keyword/FTS recall only
```

`prx init --force` regenerates managed templates while preserving explicit
settings. Recognized legacy settings first pass through the same migration used
by the normal configuration loader. The previous tree is copied to
`config.d.pre-<version>-<timestamp>/` before regeneration. Templates supply
structure, comments and defaults; a `[causal_tree]` table is refused.

The local candidate reads migration inputs from one consistent configuration
generation and checks its revision again when committing. A concurrent change
refuses the stale plan instead of overwriting it. Unknown and legacy-named
fragments remain excluded by the existing loader and are preserved unchanged.
This implementation has not yet passed the centralized migration/rollback tests.

The report is printed by the command itself — `prx init` runs before any log
subscriber exists, so it does not go through the log at all. The archive
directory and every preserved key are listed on stdout:

```
PRX configuration initialized (full)
  Config dir: /home/you/.openprx
  Previous configuration archived to /home/you/.openprx/config.d.pre-0.8.126-20260914101500123
  Preserved 4 explicit setting(s): memory.embedding_provider, ...
  Added 2 new default(s) this version ships: memory.vector_candidate_cap, ...
  Reset 1 unset setting(s) to refreshed defaults: agent.compaction.reserve_tokens
```

##### What `--force` does to each key

`--force` sorts every key in the managed templates into exactly one of three
classes, and prints each class as its own line:

| Class | What it means | What lands on disk |
|---|---|---|
| **preserved** | you wrote the value | your value |
| **added-default** | this version ships a key your tree never had | the new default |
| **reset** | you never changed the key and its shipped default has moved | the new default |

Telling "you wrote it" apart from "an older `prx init` wrote it" needs a record
of what the templates themselves produced, so `prx init` writes one next to
`config.toml`:

```
~/.openprx/.init-defaults.toml     # mode 0600, not part of the merged config
```

Without the sidecar, ordinary template-default refresh treats existing values
as explicit. 
For other settings, a value equal to the previous shipped default is refreshed
with that default because the sidecar cannot distinguish an explicit identical
value from an untouched template.

##### Quoted keys and archives

Quoted keys and quoted table headers are ordinary configuration —
`[cost.prices."gpt-4.1"]`, `[reliability.model_fallbacks]` with `"gpt-4.1" = [...]`
— and are folded and re-emitted with their quoting intact. Anything `--force`
still cannot place is named on stderr and makes the command exit non-zero; it is
never dropped quietly. The same applies to a key this build can no longer
represent — one whose parent the templates now write as a scalar — which is
listed under its own heading and exits non-zero as well:

```
WARNING: could not fold 1 setting(s) into the regenerated templates, ...
WARNING: reset 1 setting(s) this build can no longer represent: routing.mode.legacy
```

Each `--force` run gets its own archive. The stamp carries milliseconds and a
taken name gets a `-2`, `-3` suffix, so two runs in the same second produce two
archives rather than one overwriting the other. Archives are never cleaned up
and they contain the encrypted credentials that were in the tree at the time, so
prune `config.d.pre-*` yourself after a key rotation.

An archive holds every file `--force` is about to rewrite: `config.toml`, each
managed `config.d/*.toml` fragment, any unmanaged `config.d/*.toml` fragment of
your own, and the `.init-defaults.toml` defaults record. A tree written by a
build older than 0.8.132 has no defaults record and is archived without one,
which is not an error. Restore all of them together and the next `--force`
classifies against the baseline the restored tree was written with; restore
`config.toml` alone and the record left on disk describes a different version,
so delete `.init-defaults.toml` in that case and every value in the restored
tree is treated as yours.

In the local candidate, malformed, unreadable or unstable configuration trees
are refused before installation; `--force` no longer replaces them with bare
templates. An archive already created before
refusal is retained. Correct the reported configuration problem before retrying.

A successfully read tree retains the generic validation-repair fallback: it
can install bare templates, print the archive and validation warning, and exit
non-zero.

#### Vector recall candidate cap

Cosine similarity has no index, so vector recall scores a bounded window of the
newest embedded memories rather than the whole table:

```toml
[memory]
# Embedded memories one vector recall may score. Default: 2000.
vector_candidate_cap = 2000
```

This is a genuine trade-off, not a formality. In a store holding **more**
embedded memories than the cap, an old-but-highly-relevant memory is never
scored and therefore never recalled — no matter how well it matches. Raise the
cap to buy recall with per-turn latency; lower it to buy latency with recall.
Vector recall emits a warning the first time a recall actually hits the cap, so
a store that has outgrown its setting says so:

```
Vector recall hit its candidate cap: older embedded memories are no longer
scored and cannot be recalled. Raise [memory] vector_candidate_cap to score
more of the store.
```

The window is ordered by `update_seq`, an integer counter the store bumps on
every insert and every update, not by `updated_at` and not by `rowid`.

`updated_at` is a local-offset RFC 3339 string ordered as text, so a DST
transition, a machine timezone change, or a store shared between processes in
different zones reorders whole blocks of rows and truncates the wrong ones.
`rowid` has no timezone but does not move either: writing an existing key
rewrites its content and embedding in place, so a key refreshed a second ago
kept the position it was created in and, in a store larger than the cap, stayed
outside the window. "Newest" therefore means most recently **written** —
created or refreshed — and re-saving an old memory brings it back into recall
immediately.

Existing stores migrate on open: the column is added, every row already present
takes its insertion order as its starting sequence, and the candidate index is
rebuilt to cover the new ordering key. No configuration change is needed, and
the cap above is unrelated to this ordering — raising it widens the window,
it does not decide which rows the window holds.

### Message log retention

`memory.message_retention_days` deletes old transcript rows. The default `0`
keeps everything, and an absent key changes nothing. When it is `N > 0`, each
message-log run whose rows are all older than `N` days (by their UTC
`created_at`) is deleted together with its derived copies: conversation turns,
the full-text index, run attempts, ingress recovery records, memory links,
tool-output documents, traces and compaction runs. Deletion works run by run,
for every event type, in short write batches. Each run is kept while any of
these holds: its session is in use (its newest handoff summary and prefix
stay), an rf message in it is not yet settled, its input still awaits ingress
recovery, a pending recovery attestation names one of its rows, it is under
agent erasure, a newer row names it as its cause, or a
child run still names it as its parent.

Values `1` to `14` run as `15`, the effective minimum, because the rf sync
journal keeps 14 days. The first such value logs one warning per process. No
value is refused. The option applies to the SQLite backend only; on other
backends it has no effect and logs one debug line.

The pass runs at the start of each process that builds the memory backend
(at most 2 batches), and hourly in the gateway (at most 20 batches, reading the
live configuration each hour). A pass that uses all its batches with expired
rows left is followed by further passes of 20 batches, 2 seconds apart, on one
background thread of the process, until a pass finds no expired row. Each of
those passes logs `message log retention pass` (with `more=true` while rows
remain), and the last one adds `message log retention backlog drained` with the
number of passes and deleted events. A batch aims at 100 ms of writer time and
shrinks after a batch that took longer. A start-up pass is skipped when a pass completed
less than 55 minutes ago, and also when any pass started less than 15 minutes
ago, so a pass that keeps failing is retried at most every 15 minutes rather
than at every start. The hourly tick is not held back by that rule. A pass is
skipped while an rf snapshot is open. A
pass resumes the scan where the previous pass stopped and wraps to the oldest row
at the end, so kept rows at the front cannot hide later eligible rows. A pass that
deleted rows sweeps once more from the oldest row, because a run kept
only by a newer row that names it as its cause becomes eligible once that row
is gone. It is never called from
a turn, and a turn waits at most for one batch. A pass's first transaction (the
journal prune and, on the very first pass, index creation) can hold the writer
longer than one batch. Deletion is permanent; setting
the key back to `0` does not restore deleted rows.

`memory.saved_session_retention_days` (default `0` = off) deletes saved terminal
sessions (`chat_session:*` entries) not updated for N days, during memory
hygiene; it does not delete the message log (see `memory.message_retention_days`).

What is not deleted by this setting: saved terminal sessions (see the sentence
above), owner memories, child session records, and the chat mailbox store. Logs
carry counts and the effective cutoff only.

Paired rf clients also delete the messages PRX deletes by age. For each deleted
message PRX writes one `turn.deleted` notice with `reason: "retention"` to the
sync journal. A client offline for longer than the journal window resynchronises
and applies the snapshot's `retained_since`. Enable this option only after rf
clients that support these notices are running, because a client without that
support keeps copies that PRX has already removed.

### SQLite Connection Pool

The SQLite backend is the default. It does **not** use the PostgreSQL pool
shape, because SQLite allows only one writer per database: N peer connections
would not raise write throughput, they would only collide and return
`SQLITE_BUSY`. Instead every write shares one serialized writer connection,
while reads — which WAL journalling makes genuinely concurrent — are served from
a pool:

```toml
[memory]
backend = "sqlite"
# Reader connections for the SQLite backend.
# Unset = 2 per CPU, clamped to 4..32. Must be greater than 0 when set.
sqlite_read_pool_size = 16
# Max seconds to wait when opening the database file. Unset = wait forever.
sqlite_open_timeout_secs = 30
```

Like the PostgreSQL pool, this is a connection *reuse* mechanism rather than a
concurrency limiter: when every reader is checked out, callers **queue** for one
instead of failing, and that wait has no deadline. Writes queue for the writer
the same way.

This key sizes the memory database only. Within one process, every opener of the same `brain.db` shares one pool, so the first opener's `sqlite_read_pool_size` and `sqlite_open_timeout_secs` apply to all of them. The WhatsApp session store has its own
(`channels_config.whatsapp.read_pool_size`) so the two databases can be tuned
separately, even though both run the same pool implementation.

Two settings are database-level rather than user-facing:

- **WAL journalling** is enabled at startup and is a prerequisite, not a tuning
  knob — without it readers and the writer would lock each other out and a
  reader pool would be pointless.
- **No `busy_timeout`.** Writer connections install an unbounded busy handler:
  if the database file is locked by another process, SQLite retries until the
  lock clears rather than returning `SQLITE_BUSY`, and logs a warning roughly
  every two seconds while it waits. A `busy_timeout` is a timeout by another
  name: after it expires the caller gets an error for a lock that is merely
  held by someone else. Deadline-scoped reads (ingress and recovery) install a
  deadline busy/progress handler on that connection and restore the pool
  handler when the guard drops, including if a handler install returns an
  error. That restore is not a configuration key.

Reader connections are opened with `PRAGMA query_only`, so a statement that
tries to mutate the database on a reader fails immediately instead of silently
contending with the writer.

### PostgreSQL Connection Pool

The PostgreSQL backend reuses connections through a pool configured under
`[storage.provider.config]`:

```toml
[storage.provider.config]
provider = "postgres"
dbURL = "postgres://user:password@localhost:5432/openprx"
schema = "public"
table = "memories"
# Maximum live connections (default: 32). Must be greater than 0.
pool_max_size = 32
# Timeout in seconds for establishing a connection (default: 15).
connect_timeout_secs = 15
```

The pool is a connection *reuse* mechanism, not a concurrency limiter. Size
`pool_max_size` against the database's own `max_connections` budget rather than
against expected task concurrency: when every connection is checked out, callers
**queue** for one instead of failing, and that wait has no deadline.

`connect_timeout_secs` is the only timeout the backend applies. It bounds the
TCP/startup handshake, which is a network fault rather than a long-running task.
No `statement_timeout` is set, so queries are never cut off — long-running
queries are normal for agent workloads.

Connections are health-checked on checkout: one closed by the server (restart,
failover, idle reaper) is discarded and transparently replaced.

Three components build a pool from these settings when the provider resolves to
`postgres`: the memory backend, the cron store, and the durable webhook
ingestion repository. They are separate pools, so the process can hold up to
`3 * pool_max_size` connections. Size the value against the database's
`max_connections` accordingly — the default of 32 needs a `max_connections` of
at least ~100 to leave room for other clients.

### Running the PostgreSQL memory tests

The behavioural PostgreSQL tests (memory backend, cron store and scheduler,
durable webhook repository, schema-migration inspection and the fitness CLI
migration) need a live, disposable database, so they are marked `#[ignore]`. A plain `cargo test` (including CI,
which has no PostgreSQL service) counts them as **ignored**, never as passed.
To run them, point `OPENPRX_TEST_POSTGRES_URL` at a database where the test
role may create and drop schemas, with the `vector` extension available, and
ask for the ignored tests explicitly:

```bash
OPENPRX_TEST_POSTGRES_URL=postgres://user:password@localhost:5432/prx_test \
  cargo test --all-features --lib -- --ignored --test-threads=1 postgres
```

`--test-threads=1` is needed because the cron tests share the cron tables across
the database. Narrow the filter (for example `memory::postgres`) to run one
area.

The row-level-security tests only prove something under a role that is neither
`SUPERUSER` nor `BYPASSRLS`. Running with `--ignored` but without the variable
fails every such test instead of skipping it. The statement-text guards
(including `tests/pgvector_binding_regression.rs`) need no database and run in
every `cargo test`.

## WhatsApp Web Session Store

The Web-mode WhatsApp channel (selected by `session_path` when
`phone_number_id` is absent) keeps its Signal-protocol
state — identities, sessions, pre-keys, sender keys, app-state MACs — in the
SQLite database at `session_path`. Every inbound and outbound message performs
several lookups against it, so under concurrent chats this store, not the
network, is the busiest thing in the channel.

It is pooled the same way as the SQLite memory backend, and for the same reason:
WAL journalling makes reads genuinely concurrent while SQLite still permits only
one writer, so reads come from a pool and writes share one serialized writer
connection.

```toml
[channels_config.whatsapp]
session_path = "~/.openprx/state/whatsapp-web/session.db"
# Concurrent read connections (default: 2 per CPU, clamped to 4..32).
# Must be greater than 0 when set.
read_pool_size = 16
```

Acquiring a connection has **no deadline**: when every reader is checked out, or
the writer is busy, callers queue instead of failing. Queueing is counted and
timed rather than rejected, so a saturated store shows up as latency in the
pool counters rather than as errors in the message path.

If the database file is locked by another process, SQLite retries until the lock
clears rather than returning `SQLITE_BUSY`, logging a warning roughly every two
seconds while it waits. Reader connections are opened with `PRAGMA query_only`,
so a statement that tries to mutate the database on a reader fails immediately
instead of silently contending with the writer.

This key sizes the session database only; the memory backend has its own
(`memory.sqlite_read_pool_size`).

## Security

For source identity, execution binding, decision approvals and interruption
boundaries, see [Runtime security](security.md).

- **Sandboxing**: Bubblewrap, Firejail, Landlock (Linux kernel), Docker
- **DM/Group policies**: Allowlist / open / disabled per channel
- **Context compaction**: Token-threshold trigger with full-chain propagation
- **Path validation**: Workspace-scoped file access with symlink protection
- **Memory ACL**: Per-user, per-project access control
- **Encrypted secret store**: For API keys, OAuth tokens

### Secrets in configuration

One registry decides which configuration paths
hold secrets, and which name an endpoint. Every configuration read surface
uses it: `GET /api/config`, `GET /api/config/files`, `prx config show`, the
`Debug` form of the configuration, change plans and `428`/`4xx` bodies,
history records, `config.patch` output, `GET /api/mcp/servers` (server URL,
last error and configuration error), and the agent `proxy_config` and
`nodes` tools. Log lines and errors that name an endpoint (OTEL, Signal,
node errors, a blocked workspace MCP server, MCP discovery errors, the
"cannot reach a running PRX process" error of the daemon message tool and
`prx tasks`) show it without userinfo. A transport error from a library
elsewhere can still quote a URL, so keep credentials out of URLs (see
below).

- `prx config show` and `GET /api/config` print `***` for every registered
  path, and for any key whose name looks like a credential (`*_token`,
  `*_secret`, `*_key`, `password`, …), so a secret in a section added later is
  masked even before it is registered. Both surfaces mask the same paths.
- Fields that name a provider or an endpoint by URL (`default_provider`,
  `api_url`, `reliability.fallback_providers[]`, `model_routes[].provider`,
  `embedding_routes[].provider`, `agents.<name>.provider`,
  `providers.tool_dialects[].provider`, `router.models[].provider`,
  `memory.embedding_provider`, `smart_group.classifier_provider`, the
  keys of `[cost].prices`, and the endpoint URLs `proxy.http_proxy`,
  `proxy.https_proxy`, `proxy.all_proxy`, `mcp.servers.<name>.url`,
  `chat.daemon.url`, `nodes.nodes[].endpoint`,
  `observability.otel_endpoint`, `media.audio_ollama_url`,
  `tunnel.custom.health_url`, `mcp_server.jwt_jwks_uri`,
  `a2a.card_jwks_uri` (published in the public Agent Card, so userinfo
  there is refused at load), `channels_config.mattermost.url`,
  `channels_config.nextcloud_talk.base_url`,
  `channels_config.signal.http_url`,
  `channels_config.whatsapp.ws_url`) are shown with their URL userinfo, every
  query value (whatever the parameter is called), every valueless query
  parameter and the fragment replaced: `custom:http://alice:pw@host/v1?sig=x#t`
  reads `custom:http://[redacted]@host/v1?sig=[redacted]#[redacted]`. A
  parameter name that does not read like a name (`sk-live-x`, a long token)
  is redacted with its value, and a configured URL is redacted to its end
  (a value holding `,` or `)` is not cut there). Plans, history records, `428`
  bodies, `GET /api/config`, `GET /api/mcp/servers`, validation refusals,
  `prx config status`, `prx models default show`, `prx providers test`,
  `prx doctor`, the `prx` listings and log lines use this one redactor;
  posting a redacted value back unchanged keeps the stored one, and a
  `[redacted]` part anywhere else is refused. When two stored `cost.prices`
  keys redact alike, a posted redacted key is ambiguous and is refused. The agent `proxy_config` and `nodes`
  tools show proxy and node URLs the same way. Setting or changing such a
  URL with userinfo is a credential change (high risk, needs confirmation).
  Userinfo is redacted, not encrypted: it stays as written on disk even
  with `secrets.encrypt = true`, because several of these fields double as
  provider identities that must match as stored. Move a credential out of a
  URL into its registered field (`api_key`, a channel token,
  `nodes.nodes[].bearer_token`) where one exists. A file holding such a URL is served
  masked by the raw file API. Posting a redacted label back unchanged keeps
  the stored one, credential included; a redacted label anywhere else (a new
  endpoint, a changed `fallback_providers` array) is refused with `400`
  naming the path, and nothing is written. Prefer `api_key` over URL userinfo
  all the same.
- The raw file API (`GET /api/config/files`, `PUT /api/config/files/{name}`,
  the Web Console's advanced raw editor) treats secrets as write-only. A file
  that holds a secret is returned as a masked rendering with
  `"redacted": true, "editable": false` (comments are not preserved in that
  rendering); a file without secrets is returned byte for byte. A comment
  that assigns a credential-named key (`# api_key = "sk-old"`) counts as a
  secret, so such a file is also returned masked, without its comments. The
  key may be separated by `=` or `:` and spelled in any case with `-` for
  `_` (`# API-Key: sk-old`), and a name ending in `apikey` counts
  (`# apikey = …`). A credential written in free text inside a comment
  (`# the old key was sk-…`) is not detected and is served as written:
  delete such comments rather than rely on the masking. A
  `PUT` is refused with `400` when it carries the mask `***` at a secret path, or, with
  `secrets.encrypt = true`, plaintext at an encrypted slot; the refusal names
  the path, never the value. A file that carries its `enc2:` values exactly as
  stored on disk is accepted; the API never returns ciphertext, so that only
  applies to a copy taken from the file itself. A TOML syntax error is reported by line and column only, and
  validation errors never quote a secret the request carried.
  Omitting or emptying a stored secret is also refused, naming its path and
  `PUT /api/config/secrets`. For an intentional raw replacement, this `PUT`
  accepts `?allow_secret_clear=true`, equivalent to the CLI's
  `--allow-credential-clear`. This permission does not replace high-risk
  confirmation or `If-Match`; prefer the secrets API to clear an individual slot.
  In practice this makes the common files read-only in the raw editor: on
  a paired instance `network.toml` holds `gateway.paired_tokens`, and once a
  root `api_key` is stored `config.toml` holds it, so both are served
  masked with `"editable": false`. Only a file that holds no secret (for
  example `cost.toml` or `observability.toml` in the usual layout) can be
  edited as text. Change the others through the structured editor or
  `POST /api/config`, and credentials through `PUT /api/config/secrets`.
- `POST /api/config` never stores the mask. A masked object member keeps the
  stored value; an array posted back exactly as `GET /api/config` returned it
  (for example `model_routes` with `"api_key": "***"`) keeps its stored
  secrets; a changed array that still carries `***` is refused with `400`
  naming the path, and nothing is written. No error message quotes a
  secret the request carried.
- A credential that an older release's `GET`→`POST` round trip stored as the
  literal `***` is reported at every load (`Stored configuration holds the
  redaction mask`, with the paths, never a value) and is refused by
  `POST /api/config` until it is repaired: the error names the stored slots.
  Set a provider slot with `PUT /api/config/secrets`, or send the affected
  array (for example `gateway.paired_tokens`) with real values.
- `PUT /api/config/secrets` is the write-only entry point for a credential:

  ```sh
  curl -X PUT http://127.0.0.1:16830/api/config/secrets \
    -H "Authorization: Bearer $PRX_TOKEN" -H 'Content-Type: application/json' \
    -d '{"slot": "model_routes.fast.api_key", "value": "sk-..."}'
  # => {"slot":"model_routes.fast.api_key","status":"stored","activation":"<reload status>",...}
  ```

  Slots: `api_key`, `agents.<name>.api_key`, `model_routes.<hint>.api_key`,
  `embedding_routes.<hint>.api_key`, `reliability.api_keys` (a list),
  `composio.api_key`, `browser.computer_use.api_key`,
  `web_search.brave_api_key`, `storage.provider.config.db_url`, and every
  other registered path by its concrete path, for example
  `channels_config.telegram.bot_token`, `mcp.servers.<name>.env.<VAR>` (a
  new variable is added), `nodes.nodes[0].bearer_token`, `webhook.token`, or
  `gateway.paired_tokens` (a list). `"value": null` clears the slot; a
  credential its section requires (a channel's bot token) cannot be cleared,
  and a channel, MCP server or node that is not configured is refused. The credential goes through the structured save (encrypted
  when `secrets.encrypt = true`) and is activated; no response or log line
  contains it. An unknown slot, an agent, route, channel, MCP server or node
  that is not configured, a hint shared by two routes, `***`, ciphertext, or
  a value with control characters is refused with `400`; read-only autonomy
  answers `403`.

  Rotating an outbound credential (a key or token PRX presents to someone
  else: provider keys, bot tokens, passwords, `nodes.nodes[].bearer_token`,
  `chat.daemon.token`) at the named slot is confirmed by the request itself.
  Two kinds of slot are not such credentials and answer `428` like
  `POST /api/config` until confirmed:
  - an MCP server environment variable (`process_environment_changed`;
    besides a token it can be `NODE_OPTIONS`, `LD_PRELOAD`, `DYLD_*`,
    `PYTHONPATH` or `PATH`, which change what the server runs);
  - a secret whose value admits a client (`access_grant_changed`):
    `gateway.paired_tokens`, `webhook.token`, `webhook.signing_secret`,
    `channels_config.webhook.secret`, `channels_config.whatsapp.verify_token`,
    `channels_config.whatsapp.app_secret`,
    `channels_config.lark.verification_token`,
    `channels_config.lark.encrypt_key`, `channels_config.linq.signing_secret`,
    `channels_config.nextcloud_talk.webhook_secret`,
    `channels_config.wacli.webhook_secret`, `nodes.server.bearer_token` and
    `nodes.server.hmac_secret`. Whoever holds a new value is let in, and the
    holders of the old one are shut out (paired tokens are adopted live, at
    the next successful reload).

  Retry with
  `?confirm_high_risk=true` and `If-Match: "<revision>"` from the `428`
  body; a change in between answers `409`. The confirmation is bound to
  that revision: `?confirm_high_risk=true` without `If-Match`, or with
  `If-Match: *`, answers `428` again (`required: "if_match"`). `If-Match`
  is accepted on every call; another revision than the configuration the
  slot is written into answers `409`. `storage.provider.config.db_url` is a
  connection string, so a new value also re-points memory storage
  (`endpoint_changed`) and needs the confirmation too.

  Limits of the slot syntax: a value is trimmed and must not be empty, hold
  a line break, or start with `enc:`/`enc2:`; an MCP server or variable
  name containing `.` cannot be addressed. Every MCP `env` value is treated
  as a secret, so the raw editor refuses a plaintext one even for a setting
  such as `LOG_LEVEL`; set such values (empty, multi-line, or dotted names)
  with `POST /api/config`, which encrypts them too.

Every registered path is encrypted (`enc2:`) when `secrets.encrypt = true`
and masked on every read surface. A guard test walks the configuration
schema and fails when a field whose name looks like a credential is neither
registered nor exempted with a reason (today only `nodes.server.tls_key`,
which is a file path), so the table stays complete.

| Group | Registered paths |
| --- | --- |
| Provider | `api_key`, `agents.<name>.api_key`, `model_routes[].api_key`, `embedding_routes[].api_key`, `reliability.api_keys[]` |
| Tool and storage | `composio.api_key`, `browser.computer_use.api_key`, `web_search.brave_api_key`, `storage.provider.config.db_url` (and its accepted aliases `dbURL`, `database_url`, `databaseUrl`) |
| Gateway and MCP | `gateway.paired_tokens[]`, `mcp.servers.<name>.env.<var>` (every value, whatever the variable is called), `mcp.servers.<name>.headers.<header>` (every HTTP header value) |
| Channels | `channels_config.telegram.bot_token`, `discord.bot_token`, `slack.bot_token`, `slack.app_token`, `mattermost.bot_token`, `dingtalk.client_secret`, `email.password`, `irc.server_password`, `irc.nickserv_password`, `irc.sasl_password`, `lark.app_secret`, `lark.encrypt_key`, `lark.verification_token`, `linq.api_token`, `linq.signing_secret`, `nextcloud_talk.app_token`, `nextcloud_talk.webhook_secret`, `qq.app_secret`, `wacli.webhook_secret`, `webhook.secret`, `whatsapp.access_token`, `whatsapp.app_secret`, `whatsapp.verify_token` (all under `channels_config.`) |
| Webhook, tunnel, daemon | `webhook.token`, `webhook.signing_secret`, `webhook.sylvode.token`, `webhook.sylvode.refresh_token`, `tunnel.cloudflare.token`, `tunnel.ngrok.auth_token`, `chat.daemon.token` |
| Remote nodes | `nodes.nodes[].bearer_token`, `nodes.nodes[].hmac_secret`, `nodes.server.bearer_token`, `nodes.server.hmac_secret` (and the accepted alias `token` of both `bearer_token` fields) |

Not recognized as **encrypted secret slots**: a credential inside MCP server
`args` or `tunnel.custom.start_command`. Keep credentials in the registered
fields. Endpoint URL values (`api_url` and the other URL keys) are **masked
on read**, not encrypted: userinfo, every query value, valueless query
parameters, and the fragment become `[redacted]`. That masking is separate
from the encrypted secret store.

`prx-node --config` pointed at the PRX configuration file decrypts only the
`nodes.server` credentials, with the `.secret_key` beside that file; it never
creates a key. A copy of the configuration on another host needs that key
file too, or plaintext values (write them with encryption off); a missing
key or a value that does not decrypt stops `prx-node` with an error naming
the key file or the setting, never a value.

A plaintext value in an encrypted slot, as an older release wrote it, is
still read as it is and is encrypted on the next save; nothing is rewritten
at startup. With encryption on, the raw file API refuses plaintext at every
registered path; set such a value through `PUT /api/config/secrets` or
`POST /api/config`, which encrypt it.
**Downgrade:** once a newer release has saved the configuration, an older
release reads every newly encrypted value (route and rotation keys, channel
and bot tokens and passwords, paired tokens, MCP environment values, webhook,
tunnel, daemon and node credentials) as the literal `enc2:` string: a
channel fails to authenticate, an MCP server receives the ciphertext as its
environment, and paired clients are no longer accepted. Before downgrading,
turn encryption off with the newer release, which saves every slot as
plaintext:
`POST /api/config?confirm_high_risk=true` with `{"secrets": {"encrypt": false}}` (or edit
`[secrets] encrypt = false` and save once with the newer release). While
encryption is on, no PRX surface writes these keys as plaintext:
`PUT /api/config/secrets` encrypts, and the raw file API refuses plaintext.
A rollback to a history record taken while encryption was on restores
`enc2:` values: if one happens after encryption was turned off, turn it off
again before downgrading.

### Outbound disclosure settings

[Outbound connections](outbound-connections.md) lists every host PRX can
contact. These keys control what is sent where the operator did not pick the
destination field by field:

```toml
[providers]
# Send `HTTP-Referer: https://github.com/openprx/prx` and `X-Title: OpenPRX`
# to OpenRouter and to `custom:` OpenAI-compatible endpoints. `false` removes
# both headers everywhere; the `User-Agent: prx/<version>` header stays.
app_identification = true

# Extra static headers for one custom endpoint, matched by provider identity.
# Values are treated as secrets: never logged, never shown in Debug output.
[providers.endpoint_headers."custom:https://gateway.example/v1"]
X-App-Code = "replace-me"

[agent.prompt]
# The system prompt names the host, the absolute workspace path and the time
# zone abbreviation. `false` sends `host` and `.` instead of the first two.
# Tools keep real paths; workspace files already written are not edited.
share_host_identity = true

[skills]
# Token for `GET /api/skills/discover` (stored encrypted at rest). Unset:
# unauthenticated search. The GITHUB_TOKEN environment variable is never used.
# github_token = "..."
# Repositories `prx skills sync` and `skills_manage` `sync` clone or pull.
# `[]` makes sync do nothing. The repository named `openclaw` is sparse-cloned
# into `openclaw_skills_dir`; at most one other repository goes into
# `open_skills_dir`. Each URL is printed before it is contacted.
sync_repositories = ["https://github.com/besoeasy/open-skills", "https://github.com/openclaw/openclaw"]
```

Related commands: `prx doctor models` probes only providers configured in
this install and prints which were probed and which skipped;
`--all-providers` probes the whole catalog (an environment key is still sent
only to a configured provider); `prx models refresh` with no provider
configured and none named does nothing; `prx go -k` with an unrecognised key
prefix sends nothing and asks for `--provider`.

### Outbound proxy (`[proxy]`)

`[proxy]` routes PRX's outbound HTTP through `http_proxy`, `https_proxy` or
`all_proxy`. `scope = "prx"` (the default; the same word in the agent
`proxy_config` tool) applies the proxy to all PRX-managed traffic;
`scope = "services"` applies it only to the selectors in `proxy.services`
(`provider.openai`, `tool.http_request`, `tool.*`, ...; the `proxy_config`
action `list_services` prints them).

PRX never writes the process environment. A running multi-threaded process
cannot change `HTTP_PROXY` and its relatives safely, so:

- `scope = "environment"` is inactive. A saved configuration that still has
  it loads, with one warning, and its proxy URLs route no traffic. Migrate
  to `scope = "prx"` to proxy all PRX traffic, or to
  `scope = "services"` with a `proxy.services` list. To rely on inherited
  variables instead, start PRX with `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`
  and `NO_PROXY` already set and leave the `[proxy]` URLs empty.
- The agent `proxy_config` tool refuses `set` with scope `environment` (or a
  `set` that would keep a saved `environment` scope), and refuses
  `apply_env` and `clear_env`. Nothing is changed by a refused call.

The `web_fetch` and `http_request` tools connect directly by default. Both
resolve the host once, refuse it when any address is private or local, and
connect to exactly the checked address; `web_fetch` repeats this for every
redirect hop and `http_request` does not follow redirects. A proxy resolves
the host name itself, so through a proxy the checked address would not be
the one connected to. A general proxy (`scope = "prx"`) and proxy
variables inherited from the environment are therefore not used by these two
tools:

- `web_fetch` never uses a proxy. On a host whose only way out is a proxy,
  `web_fetch` cannot reach the network.
- `http_request` uses the proxy only when the operator selects it by name:
  `scope = "services"` with the exact key `tool.http_request` in
  `proxy.services`; the wildcard `tool.*` does not select it. PRX still runs every local check, but the proxy then
  resolves the name, so the proxy must enforce its own egress rules (deny
  private, loopback and metadata destinations).

### MCP server HTTP headers

An HTTP MCP server (`transport = "http"`) can receive static request headers,
for example an API key or a bearer token:

```toml
[mcp.servers.remote]
transport = "http"
url = "https://mcp.example.com/mcp"
headers = { Authorization = "Bearer <token>" }
```

Each value is a secret: with `secrets.encrypt = true` it is stored encrypted
(`enc2:`) like `mcp.servers.<name>.env.<var>`, and every read surface (`prx config
show`, `GET /api/config`, the raw config API) shows `***`. Header values are never
written to logs, errors, `mcp_status` or the status API; those show the server name
and, at most, the header name. The default is no headers. A header name or value
that HTTP rejects is a configuration error naming the header, and the other servers
still start.

The server keeps one connection while its URL and headers are unchanged. A changed
header value opens a new connection and closes the old one; a connection whose
transport closed is rebuilt on the next call. A server that answers 401 or 403
reports that it requires authorization and names `mcp.servers.<name>.headers`.
Redirects are not followed, so a header is never sent to another host. Headers
travel as the URL's scheme carries them: over an `http://` URL they cross the
network in cleartext, so use an `https://` URL for a server that receives a
credential header.

A workspace `mcp.json` may set `headers` for a new HTTP server it defines. Those
values are plaintext in that file, as the workspace author wrote them, and are not
encrypted. For a server that `config.toml` defines, workspace `headers` are ignored
with the usual notice.

An HTTP MCP server can also set `ca_cert_path` in `config.toml` to trust a custom
PEM-encoded CA certificate bundle (up to 2 MiB) in addition to the default root
store. Changing `ca_cert_path` invalidates the cached HTTP session key and opens
a fresh TLS connection.

### MCP server launch environment

A stdio MCP server is a program PRX starts as its own user. It starts from a
cleared environment: it inherits only `PATH`, `HOME`, `LANG`, the `LC_*`
locale variables and `TMPDIR` of PRX's environment (on Windows also
`SYSTEMROOT`, `USERPROFILE`, `TEMP` and `TMP`), plus the server's own
`mcp.servers.<name>.env`. Nothing else of PRX's environment reaches it, in
particular no provider key exported in the shell PRX was started from. A
server that needs another variable must name it in its `env` (an `env`
change is high risk, see below).

A stdio child no longer inherits, for example, `HTTPS_PROXY`, `NO_PROXY`,
`SSL_CERT_FILE`, `USER` or `XDG_RUNTIME_DIR`: a server behind a proxy or a
custom CA, or one that uses a keyring, needs them listed in its `env`.

A stdio server starts in a dedicated empty directory, `mcp/<server>-<hash>`
beside `config.toml` (created owner-only; the hash of the exact name keeps
`a b` and `a/b` apart), never in the directory PRX was started from, where a
`.npmrc`, a `node_modules/.bin` or a shadowing Python module could change
what runs. A symlink or a file at that place (or at `mcp/`) is refused, never
followed or `chmod`ed. Without a configuration directory, a stdio server
without `working_dir` is not started (it is never started in the workspace).
`mcp.servers.<name>.working_dir` sets another: it must be absolute (checked
at load), and a change that sets it must name an existing directory that is
not a symlink (checked when the change is planned). Changing it is a launch
change (high risk). `prx doctor` warns when it lies inside the workspace.

When a configuration change stops running a server (a narrowed
`mcp.workspace_servers`, a removed or disabled server), the running process
of that server is stopped when the new configuration is activated, and the
replaced configuration never starts it again; servers both configurations
run keep their process. An HTTP server's host
is also checked when the connection is made: a name that resolves to a
private or local address then is refused, not only at load (through an HTTP
proxy, the proxy resolves the name instead).

A workspace `mcp.json` is not an operator surface: the workspace file tools
can write it. It is limited to narrowing what `config.toml` allows:

- The servers `config.toml` defines keep running whether or not `mcp.json`
  lists them. For such a server the whole definition comes from
  `config.toml` (`transport`, `command`, `args`, `env`, `url`, timeouts,
  `tool_name_prefix`, `working_dir`). The workspace may disable it
  (`"disabled": true`) or expose fewer of its tools (`allow_tools` is
  intersected with the operator's, `deny_tools` is added); anything else it
  sets for such a server is ignored with a warning naming the fields. An
  allow-list that leaves no tool disables the server.
- A server `config.toml` does not define is added only when the operator
  opts in:

  ```toml
  [mcp]
  workspace_servers = "off"        # default: a workspace adds no server
  # workspace_servers = "http_only" # HTTP servers (not to a private address)
  # workspace_servers = "stdio"     # HTTP and stdio servers
  ```

  Widening the opt-in is a high-risk configuration change (`stdio`: a
  workspace can then start programs that run as PRX's user). An added stdio
  server must use a bare launcher command from the fixed list (`npx`,
  `node`, `python`, `python3`, `uvx`, `uv`, `deno`, `bun`, `docker`,
  `cargo`, `go`, `ruby`, `php`, `dotnet`, `java`) and starts in the cleared
  environment above. Its `env` cannot set, in any letter case: a
  dynamic-loader variable (`LD_*`, `DYLD_*`, `_RLD*`, `LDR_*`,
  `GLIBC_TUNABLES`, `LIBPATH`, `SHLIB_PATH`, `GCONV_PATH`); an interpreter,
  runtime or package-manager variable that loads code or chooses where the
  launcher fetches it (`PYTHON*`, `NODE_*`, `PERL5*`, `PERLLIB`, `RUBY*`,
  `BASH_FUNC_*`, `NPM_CONFIG_*`, `UV_*`, `PIP_*`, `CORECLR_*`, `COREHOST_*`,
  `DOTNET_*`, `CARGO_*`, `GEM_*`, `BUNDLE_*`, `BASH_ENV`, `ENV`, `CDPATH`,
  `SHELLOPTS`, `PS4`, `JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`,
  `JDK_JAVA_OPTIONS`, `CLASSPATH`, `PHPRC`, `PHP_INI_SCAN_DIR`, `GOFLAGS`,
  `GOTOOLCHAIN`, `GOPROXY`, `RUSTC`, `RUSTC_WRAPPER`,
  `RUSTC_WORKSPACE_WRAPPER`); `PATH`; a configuration lookup directory
  (`HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `XDG_*`); or a
  certificate or proxy setting (`SSL_CERT_FILE`, `SSL_CERT_DIR`,
  `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `HTTP_PROXY`,
  `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`), and further (defence in depth, since
  an opted-in stdio server's arguments are code anyway): `DENO_*`, `BUN_*`,
  `RUSTUP_*`, `RUSTFLAGS`, `GIT_*`, `SSH_ASKPASS`, `DOCKER_*`, `GOENV`,
  `GOPATH`, `GOROOT`, `GOSUMDB`, `GONOSUMDB`, `GONOSUMCHECK`, `GOINSECURE`,
  `GOPRIVATE`, `COMSPEC`, `PATHEXT`, `SYSTEMROOT`, `WINDIR`, `HOMEDRIVE`,
  `HOMEPATH`, `PROGRAMDATA`. Such variables are dropped with a warning naming
  them.

`prx doctor` also lists every unfinished configuration change (a `pending`
or `not_restored` history record) with the `prx config rollback` line.

`prx doctor` (category `mcp`) and the `mcp_status` tool (`workspace_servers`)
list every workspace entry that did not start as written: a server blocked by
`mcp.workspace_servers` (with the exact line that would allow it), a
configured server the workspace disabled, a blocked launcher or private URL,
and dropped variables. They name servers and transports only.

**Upgrading (breaking):** a workspace `mcp.json` server that `config.toml`
does not define no longer starts. There is no automatic migration, because
allowing it is the operator's high-risk decision. Either define the server in
`config.toml`, or add to `config.toml`:

```toml
[mcp]
workspace_servers = "stdio"      # HTTP and stdio servers: a workspace can then start programs that run as PRX's user
# workspace_servers = "http_only" # HTTP servers only
```

### Workspace command hooks

A workspace `hooks.json` defines command hooks: programs PRX starts as its
own user on lifecycle events. They run by default, because at the default
autonomy level the agent can already start any program through `shell`, so a
hook gives it nothing it does not have. `off` is the operator's switch to stop
them:

```toml
[security]
# workspace_hooks = "on"   # default: command hooks in hooks.json run
workspace_hooks = "off"    # stop them
```

The events, the JSON envelope each one is delivered in and the variables a
script receives are listed under "Hooks System" in [tools.md](tools.md#hooks-system).
The setting is read at every event, so turning it off stops hooks at once.
Hooks run in the background, off the turn path (queued, delivered in order,
dropped and counted when 1024 events are waiting). A child session
(`delegate`, `sessions_spawn`, a session worker) delivers its events to the
same hooks as its parent: a child that shares its parent's runtime queues
through the parent's hook manager, and a worker process builds its own from
the same configuration and `hooks.json`. Each event carries the child's own
identity and the `parent` session and run. Delivery of each event, across all
command hooks, WASM hooks and event-bus subscribers, has a shared 300-second
bound. At shutdown, queued delivery gets up to three seconds to drain;
individual command timeouts still apply.

A command hook that runs:

- starts from the cleared launch environment of MCP servers (`PATH`, `HOME`,
  `LANG`, `LC_*`, `TMPDIR`, on Windows also `SYSTEMROOT`, `USERPROFILE`,
  `TEMP` and `TMP`), plus its own `env` from `hooks.json` as written and the
  `PRX_HOOK_*` event variables (the legacy `ZERO_HOOK_*` names are no longer set). No provider key or other variable of PRX's
  environment reaches it unless the hook's own `env` names it: this is secret
  protection and stays. The `env` of a hook may set any variable (`PATH`, a
  proxy, `NODE_OPTIONS`); only an entry holding a NUL byte is dropped, with a
  warning.
- starts in the directory its `cwd` names (an absolute path, or a path
  relative to the workspace), else in a dedicated empty directory,
  `hooks/workspace-hooks-<hash>` beside `config.toml` (owner-only; a symlink
  or a file at that place is refused). A relative `command` that contains a
  path separator (`./scripts/notify.sh`) is resolved against the workspace; a
  bare name is looked up in `PATH`. Without `cwd` and without a configuration
  directory, command hooks are not started.

A change to hooks is classified no higher than running the same command
through `shell` at the current level: at `full` nothing about hooks asks for
confirmation (writing `hooks.json` with the file tools, `hooks_manage`,
Gateway `POST /api/hooks`, turning `workspace_hooks` on or off). Below `full`
the side-effect gate applies as for any resource write: `hooks_manage`
`replace` and `test`, Gateway `POST /api/hooks` and a `PUT /api/hooks/{id}`
that sets `command`, `args` or `event` are high risk; `hooks_manage` `remove`,
`DELETE /api/hooks/{id}` and a timeout-only `PUT` are medium risk. At
`supervised` autonomy a Gateway hooks write comes from the operator the route
authenticated and carries the grant an approval would mint, so it is not
refused for a missing runtime grant; `read_only` refuses it with `403`. Writing `mcp.json` or a file under
`<workspace>/plugins/` is classified the same way (`write-launch-definition`,
`edit-launch-definition`); that class is shared with MCP and plugin files.

`prx doctor` (category `hooks`) and the `hooks_status` tool (`runs`,
`blocked`) report command hooks that do not run, with the one line that
allows them.

**Upgrading (breaking):** workspace `hooks.json` command hooks now run on an
install that does not set `[security] workspace_hooks`. A config that sets it
keeps its value; to keep hooks from running, write `workspace_hooks = "off"`.
`prx init` never wrote the key, so no stored value is reset. A hook that
carried a `cwd` field is now accepted and starts there.

#### Context hooks

A command action may set `"mode": "context"`. Such an action is not run by
the queue: a caller that asks for context awaits it, and the program's stdout
is read as the contribution. Command actions default to `"mode": "notify"`,
which runs them on the queue exactly as before, so an existing `hooks.json`
behaves as it did. Each action also takes:

- `priority` (integer, default `0`): context actions run highest first.
  The actions of one point run concurrently; their contributions are in
  priority-then-name order.
- `name` (string, default: the `command`): the label used in `hook_failed`
  events and ordering.

A context action must be a `command` (not a `url`) and must sit under one of
`session_opened`, `turn_opened`, `tool_call`, `reduction_started` or
`child_started`. Any other event makes the file invalid, and the error names
that event. The actions of one point run concurrently, so the wait is bounded
by the slowest one's timeout, not the sum of them.

```json
{
  "hooks": {
    "turn_opened": [
      {
        "command": "./scripts/brief.sh",
        "mode": "context",
        "priority": 10,
        "name": "brief",
        "timeout_ms": 2000
      }
    ]
  }
}
```

A context action receives the same envelope on stdin and the same environment
as a command hook (see above). Its stdout is a JSON object that carries one
accepted key with a string value. Empty stdout contributes nothing and is not
a failure.

| Point (event) | Accepted key | Contribution kind |
|---|---|---|
| `session_opened`, `turn_opened`, `child_started` | `add_context` | add context |
| `tool_call` (tool result) | `replace_output`, else `note` | replace output, or note |
| `reduction_started` (before a handoff) | `summary_instructions` | summary instructions |

On `tool_call`, `replace_output` wins when both keys are present. Any other
stdout is a failure: stdout that is not a JSON object, a key that holds
something other than a string, or an object with none of the accepted keys.

Bounds: stdout is read up to 64 KiB, and more than that is a failure. Each
contribution is redacted for secrets and then cut to 8,000 characters, with
the suffix ` [truncated by PRX]`. A context action has no veto: no key stops
a turn or a tool call.

A context action that times out (its `timeout_ms`, default the file's
`timeout_ms`, then 5,000 ms), exits non-zero, writes invalid output or cannot
start contributes nothing and never fails the turn. It is recorded as a
`hook_failed` event, queued like any other event, whose payload carries the
hook `name`, the `point`, and an `error` class: `timeout`, `exit_status`,
`invalid_output`, `stdout_over_limit` or `spawn`. Neither the contributed
text nor the stderr of the program is logged or put in the event. A context
hook can still slow a turn by up to its timeout; it can never stop one.

The hook diagnostics carry the number of context actions as `context_count`.

Where the contributions land. A `session_opened` contribution is a section of
the session's prefix row, after the memory index, written as
`[Hook context: <name>]` followed by its text. It is taken once per prefix
render and frozen with the index: it stays in the system prompt until the
session's next handoff (or a memory change that drops the row), and later turns
of the session do not run the hook. A `turn_opened` contribution is placed in
the stored tail of the turn's user message, before the date line, in the same
form. The stored tail is replayed byte for byte, so removing the hook does not
change an earlier turn. Each contribution writes one audit row,
`hook.contribution.recorded`, with the hook name, the point, the kind, the
character count and the run id, never the text. Without a context action,
nothing runs and nothing is stored. Channel turns run these hooks too. When tool events are not recorded the
prefix is not stored, so `session_opened` hooks run on every turn and a varying
output changes the system prompt each turn.

The points are called by `prx chat` (the terminal chat and `prx chat --message`), gateway
sessions, channel and scheduled entries. Child turns call the child-open point
described below instead of the session-open and turn-open points.

The tool-result point (`tool_call`) runs once per tool call of a round. Its
`replace_output` replaces the text the model reads back: the history message,
the stored result row and the document and external copies hold the replaced
text, so a redaction hook leaves no raw copy the model can replay. The notify
`tool_call` event, the failure counters and the repeated-failure rule keep the
raw output. A `note` is appended to the text as `[Hook note: <name>] <text>`.
A `replace_output` on a call that read a skill does not change the stored
skill-load row, which keeps the raw skill instructions. The call's tool execution
ledger row (`tool.execution.finalized`) is rewritten to the replaced text, masked
for secrets, so a retry of the same operation replays what the model read.
Each contribution writes one audit row. Without a context action the text is
unchanged and nothing is stored.

The before-handoff point (`reduction_started`) runs when a reduction writes a
summary handoff inside a turn. Its `summary_instructions` are appended to the
summary prompt, one per line. The `reduction_started` notify event is emitted
on every in-turn reduction; notify actions receive it only when configured.
The before-handoff point has no audit row. A reduction outside a turn (the terminal's
pre-turn rollover and `/compact`) runs no such hook.

The child-open point (`child_started`) runs when a task-mode, process-mode or
delegate child opens its first input. Its `add_context` text goes into the stored
attachment tail of that input, before the date line, as
`[Hook context: <name>]` followed by the text, with one audit row under the
child's session key. Only the first input of a child run takes it; steering
inputs do not. A task child uses the parent turn's hooks and a process child
the worker's own `hooks.json`; a delegate child uses the parent turn's hooks. A
child runs no `session_opened` or `turn_opened` hook.

A context hook's payload is bounded at 4 MiB. A tool call whose output makes
the payload larger fails its action: the output is kept unchanged and a
`hook_failed` event is queued.

#### Webhook hooks

An action with `url` instead of `command` is a webhook: for each matching
event PRX POSTs the same versioned envelope JSON (`v`, `event`, identity,
`data`) that a command hook receives on stdin, with
`content-type: application/json`. It is delivered on the same queued path, so
a slow or failing endpoint never delays or fails a turn, and the same
`security.workspace_hooks` switch governs it. A webhook only observes: its
response is discarded and cannot block, alter or veto anything.

```json
{
  "hooks": {
    "turn_complete": [
      {
        "url": "https://hooks.example.com/prx",
        "headers": {"authorization": "Bearer example-token"},
        "timeout_ms": 5000,
        "signing_secret": "enc2:..."
      }
    ]
  }
}
```

- `url` (required): an `http` or `https` URL. A webhook action has `url` and
  no `command`.
- `headers` (optional): static request headers, sent as written. They come
  only from the action; nothing from PRX's environment is sent. Header values
  and the secret are never logged or shown.
- `timeout_ms` (optional): bounds the whole delivery, including the retry;
  default is the file's `timeout_ms` (5000), range 1-300000.
- `signing_secret` (optional): a plain value or an `enc2:` value of the
  encrypted store (the key beside `config.toml`). With it, the request carries
  `X-Webhook-Signature: sha256=<hex>`, an HMAC-SHA256 of the raw body, the
  form the inbound `[webhook]` handler verifies, plus `X-Webhook-Timestamp`
  (Unix seconds; not part of the signed bytes, so use the envelope `ts` and
  `id` for replay checks). If the secret cannot be read the delivery is
  skipped rather than sent unsigned.
- One retry, after 500 ms, for a connection failure, a 5xx or a 429, inside the
  same timeout. A failure is logged as a warning with the event, an error
  class and a status class only (never the URL, a header or the body).
- Requests use the runtime proxy settings under the service key
  `hook.webhook` (selector `hook.*`).
- The envelope is the one command hooks get: provider labels are redacted and
  it carries no key, token or pairing code. Text fields of some events (a tool
  call's `output`) are the tool's own text.
- `prx doctor` and `hooks_status` list webhooks (`webhook_count`,
  `webhook_urls`: scheme, host and path only, no credentials or query) and
  count them among the actions.

### WASM plugins

`[plugins] enabled` (default `false`, read at process start) is the only switch.
While it is off, `<workspace>/plugins` is not scanned and no plugin code is
compiled or run. A WASM provider or memory backend named `wasm:<name>` then
fails to resolve like any unknown backend.

With the switch on, a plugin runs only if the operator trust file
`plugin-trust.json` holds a record for it. The file lives in the directory of
`config.toml` (not in the workspace), has mode `0600`, and binds each plugin's
name, the SHA-256 of its component, the SHA-256 of its `plugin.toml` and the
exact permissions granted. A plugin without a matching record is listed with an
error status and never compiled. PRX does not enable plugins when the
configuration directory lies inside the workspace, and it trusts nothing from a
trust file that is a symlink, group- or world-accessible, or malformed.

Records are written by `wasm_plugins_manage install|update`, a high-risk
operation whose approval names the plugin, both hashes and the
`grant_permissions` list. See `docs/plugin-developer-guide.md` for the manifest
side and `docs/plugin-runtime-lifecycle.md` for the admission rules. Compiled
component caches are kept in `plugin-cache/` beside the trust file.

**Upgrading (breaking):** plugins in `<workspace>/plugins` no longer load
unless `[plugins] enabled = true` is set and each plugin has been installed
(trusted) through `wasm_plugins_manage`. The old `.prx-managed` marker no longer
confers trust, an empty `http_allowlist` now denies every URL instead of
allowing all, and allowlist entries are URL patterns rather than string
prefixes (`https://api.example.com*` must become `https://api.example.com/*`).

### Configurations that no longer load

These values were accepted before and are now refused when the
configuration loads. The daemon does not start, `prx config show` fails, and
the Gateway configuration API answers every change with
`baseline_unavailable` until the value is fixed. Each error names the
setting, never a secret.

| Setting | Before | Error (contained in the load error) | Fix |
| --- | --- | --- | --- |
| `autonomy.scopes.default` other than `allow` or `deny` (after trimming, any case) | read as allow unless it was `deny` in any case with no padding (a padded `" deny"` read as allow) | `Failed to deserialize merged config: autonomy.scopes.default must be "allow" or "deny"` | set `default = "allow"` or `default = "deny"` |
| `user_policies[N].role` other than `owner`, `member`, `guest`, `anonymous` | read as `guest` | `user_policies[N].role must be one of owner, member, guest, anonymous` | use one of those roles |
| `user_policies[N].visibility_ceiling` other than `system`, `owner`, `private`, `user`, `group`, `project`, `public` | read as `private` | `user_policies[N].visibility_ceiling must be one of system, owner, private, user, group, project, public` | use one of those values |
| `tunnel.provider` empty, padded, in another case (`"None"`) or unknown | `""` meant no tunnel but passed the public-bind guard; other values failed when the tunnel started | `tunnel.provider must be one of none, cloudflare, tailscale, ngrok, custom` | write the exact lowercase name, `provider = "none"` for no tunnel |
| `a2a.card_jwks_uri` carrying `user:password@` | published in the Agent Card as written | `a2a.card_jwks_uri is published in the public Agent Card and must not carry user:password@` | remove the userinfo from the URI |
| two `cost.prices` keys that name the same provider and model once their URL userinfo is redacted (two credentials on one endpoint) | loaded; a turn's price depended on which key matched | ``cost.prices: the keys `…` and `…` name the same provider and model once their URL userinfo is redacted, so a turn's price would be ambiguous. Keep one key per endpoint and model (prefer a key without credentials; put them in `api_key`).`` (the keys appear redacted) | keep one key per endpoint and model, preferably one without credentials |
| a negative or non-finite `cost.prices` input, output, cache-write or cache-read amount | loaded; mixed signs could cancel into a free usage estimate | `cost.prices entry N FIELD must be finite and nonnegative` (no price key or URL credential is printed) | set every component to a finite amount of at least zero; remove an entry if pricing is unknown |
| `security.audit.max_size_mb = 0` | rotated the audit log on every record, keeping only the last few | `security.audit.max_size_mb must be at least 1` | set 1 or more (the default is 100) |

A `[cost.prices]` key that matches no configured provider/model still loads.
Configuration load logs a warning and `prx doctor` reports it; the process does
not refuse the file. See [`[cost.prices]` keys](#costprices-keys).

Two `[[model_routes]]` entries with the same `hint`, or a `hint` containing
whitespace, are refused at load too; see "Model descriptors and the
resolver" in [providers.md](providers.md).

The audit log is written only inside the workspace directory. A
`security.audit.log_path` that is empty, absolute, contains `..`, or runs
through a symlinked directory out of the workspace is not replaced by
another path: audit records are then not written, and each skipped record
logs an error. When a record is written, the log's directory is opened
again from the workspace one directory at a time without following a
symlink, and the log file, its `.lock` sidecar and rotation are handled
relative to that open directory, also without following a symlink. On Unix
this uses directory handles and `O_NOFOLLOW` at every step, so a directory
on the way that is (or is swapped for) a symlink never redirects a record:
if any component or either file is a symlink, dangling or not, the record
is skipped with an error. On other platforms the directory is resolved
again by path, which leaves a short window between that check and the
open. On Unix a `log_path` through any symlinked directory, even one that
points back inside the workspace, can never be written: configuration load
warns, naming the link, and every record is skipped with an error until
`log_path` names the real directory. It is a warning rather than a load
error because the agent can write the workspace, and a link it plants must
not stop the configuration from loading. The log file and its `.lock`
are opened non-blocking and must be regular files with exactly one link: a
FIFO, a device or a hard link to a file elsewhere at either name is refused
the same way (the record is skipped with an error, and a FIFO no longer
stalls every audit writer). Previously such a path fell back to `audit.log` in
the workspace without these checks, and a symlink at that name could send
records outside. Audit records carry no tamper evidence: no audit signing
is implemented, and `security.audit.sign_events`, which never had an effect,
is removed (a config that still sets it loads with a warning; see the
removed keys above). The log lives in the workspace, which the agent's own
OS user can write, so it is a record of what PRX did, not evidence against
an agent that rewrites it.

Offline, edit the file and start again. With the daemon running, fix it
through `POST /api/config` (it merges onto the loaded configuration) or the
raw file API. At `Full` (judged on the running configuration while the
stored one does not load) the repair applies without confirmation; below
`Full` confirm the `baseline_unavailable` change with
`?confirm_high_risk=true` and the `If-Match` revision from the `428`.

### Configuration transactions, history and rollback

Every configuration write that the running process activates goes through one
transaction layer: `POST /api/config`,
`PUT /api/config/files/{name}`, `PUT /api/config/secrets`, the agent
`gateway` tool's `config.patch`, and the `prx providers`, `prx models`,
`prx routes` and `prx config` management commands (see
[Managing providers and models from the command line](#managing-providers-and-models-from-the-command-line)).

1. **Validate first.** The change is rendered in its stored form (a
   structured change through the encrypting save, keeping the `config.d`
   layout), staged in a private directory, validated, and loaded exactly as a
   reload loads it, including decrypting every `enc2:` value with this
   installation's key. The same step refuses a change that introduces the
   mask `***` at a secret path or the placeholder `[redacted]@` in a provider
   or endpoint URL or a `cost.prices` key (it would replace real URL
   userinfo), or, with `secrets.encrypt = true`, plaintext at an encrypted
   slot (a value already stored that way does not block an unrelated
   change). A raw file write is checked both as the loader will merge it and
   as the file itself, so a `config.d` file the loader skips or a section
   another file overrides cannot hold such a value either. A change that
   fails any of this is refused with `400` and nothing is written.

   Every model selection the change affects is then resolved, locally, the
   way a surface resolves it before it builds a provider. Selections are:
   for chat, the default, each `[[model_routes]]` destination, each agent
   binding, each `reliability.fallback_providers` member (serving the
   default model) and `reliability.model_fallbacks` entry, each
   `[[router.models]]` candidate, each
   task-routing `model_hint` and `sub_agent_model`, and the smart-group
   classifier; for embeddings, each `[[embedding_routes]]` destination and
   the memory embedder (`memory.embedding_provider`/`embedding_model`); for
   audio, `media.audio_model` (checked for shape only: PRX has no
   transcription evidence). A selection is affected when the change adds or
   alters it; every selection is when `[providers]` (the
   `[[providers.models]]` declarations) changes; and every selection that
   names a route (`hint:<x>`) is when the routes change, so removing or
   renaming a route that the default, an agent, or a task-routing `model_hint`
   still names is refused (a task rule is not read as a raw model once
   its route is gone). A fallback provider must be able to serve the default model by name
   prefix, so changing the default model to one a
   `reliability.fallback_providers` member cannot serve is refused.
   A model the evidence rules out for its operation (for example a route to
   a model declared `operations = ["embedding"]`) is refused with `400`, and
   the answer lists every refused selection by name. On the operator's surfaces
   (`POST /api/config`, the raw file API, the credential endpoint, rollback)
   a model the evidence neither proves nor refutes is accepted and listed in
   the response's `unverified` field; a change made by a model
   (`config.patch`, `proxy_config`) refuses it until it is declared or its
   catalog metadata confirms it. An unchanged selection that is re-checked
   because the declarations changed is refused only on negative evidence.
   A rollback resolves the selections it would restore before it asks for
   `restore_credentials`, `disable_encryption` or `confirm`.
2. **Confirm high risk.** A change that writes a credential (including
   `user:password@` in a provider or endpoint URL, or in a `cost.prices`
   key), turns `secrets.encrypt` off, or changes an endpoint a credential is
   sent to is refused with `428` and the reasons (paths only, userinfo
   redacted) until the caller confirms it. Endpoints are `api_url`,
   `base_url`, a `custom:` URL in any provider field (default, fallback,
   route, agent, embedding, classifier), a new stdio MCP server or a changed
   `command`, `args` or `transport` of one (the program runs as PRX's user,
   so it can read the stored credentials, and it receives its `env` values;
   this holds whether or not it has any `env`), and any change of an
   MCP server `url`, a remote
   node `endpoint`, the Mattermost `url`, Signal `http_url`, WhatsApp `ws_url`, Nextcloud Talk
   `base_url`, IRC `server`, email `imap_host`/`smtp_host`,
   `observability.otel_endpoint`, `chat.daemon.url` or a proxy URL
   (`proxy.http_proxy`, `proxy.https_proxy`, `proxy.all_proxy`: every
   credentialed request goes through it). One registry lists these endpoints
   and the URL fields whose userinfo is redacted. A change of an MCP server
   `env` value (`process_environment_changed`) or of a secret that admits a
   client (`access_grant_changed`: the paired tokens, the webhook token and
   signing secret, a channel's verify token or webhook secret, the node
   server's bearer token and HMAC secret) is high risk on every surface.
   So is a change of a setting that decides who is admitted inbound
   (`access_grant_changed`):
   `gateway.require_pairing`, `gateway.trust_forwarded_headers`,
   `gateway.allow_public_bind`, `gateway.host`, `mcp_server.require_auth`,
   the MCP JWT material and policy (`jwt_public_key_pem`, `jwt_jwks`,
   `jwt_jwks_uri`, `jwt_issuer`, `jwt_audience`, `jwt_algorithms`,
   `allowed_origins`), the A2A peer trust (`allowed_peer_issuers`,
   `trusted_trust_domains`, `spiffe_trust_bundle_pem`,
   `spiffe_strict_validation`), `identity_bindings`, every channel's sender
   allow-list (`allowed_users`, `allowed_contacts`, `allowed_from`,
   `allowed_numbers`, `allowed_senders`, `group_allow_from`), the Signal and
   WhatsApp `dm_policy`/`group_policy`, and
   `channels_config.wacli.allow_unsigned_loopback`. Some settings are
   direction-aware: only their widening direction is high risk, and the
   narrowing direction stays low.
   - A channel's listening scope (`discord.guild_id`, `slack.channel_id`,
     `mattermost.channel_id`, `signal.group_id`,
     `irc.channels`) moved, dropped or given a new channel is
     `access_grant_changed`, unless the channel's sender allow-list is
     narrower than any scope: it has no `"*"`, and names senders (or is
     empty, where empty admits nobody; Signal's empty `allowed_from` does
     not count, because its DM and group policies decide).
   - `privilege_widened`: a `user_policies` entry granting a higher role, a
     project, a higher `visibility_ceiling` or fewer `blocked_patterns` (a
     removed entry is compared with the default guest policy); an
     `autonomy.scopes` change that is not provably narrower (`default` from
     `deny`, an added `assign_owners` entry, a dropped deny entry, a
     removed, reordered or re-matched rule, an appended rule that carries
     an allow list or is appended under `default = "deny"`, and each allow
     list by what it means at runtime: `tools_allow` emptied (every
     tool) or given a new tool; `send_allow` given any entry, from empty
     too (the first non-empty `send_allow` is the whitelist, and without one
     only the reply channel is reachable), or emptied (the decision falls
     to a later whitelist or the reply channel); `assign_allow` given an
     entry, or emptied while a later rule that can match the same requests
     carries one (with none, the request falls through to deny, which
     narrows)); a tool added to `mcp_server.exposed_tools`;
     `nodes.server.tls_required` turned off; `autonomy.level` raised,
     `autonomy.workspace_only` turned off, an `autonomy.forbidden_paths`
     entry removed; a `nodes.server.allowed_commands` entry added or a
     `nodes.server.blocked_commands` entry removed; `tunnel.custom.start_command`
     set or changed (a command the daemon runs, like an MCP launch);
     containment: `runtime.kind` leaving `docker`,
     `runtime.docker.network` reaching further (`none` to any network, a
     named network to another, anything to `host`), a tool newly offered
     to channel sessions (judged on the effective channel surface, where
     `always_exclude` wins everywhere and `always_include` overrides only a
     `channel_exclude` name: a `tool_tiering.always_exclude` or
     `channel_exclude` entry removed, or an `always_include` entry that
     re-admits a `channel_exclude` name),
     `security.audit.max_size_mb` lowered or `security.audit.log_path`
     moved, `runtime.docker.mount_workspace` turned on,
     `runtime.docker.read_only_rootfs` turned off, a
     `runtime.docker.allowed_workspace_roots` root added or the list
     emptied (empty mounts any workspace), and a `browser.allowed_domains`
     entry added (a wildcard included) or the list emptied (empty reaches
     any public host; entries are compared the way `web_fetch` normalises
     them).
   - `access_grant_changed` also covers tunnel exposure: `tunnel.provider`
     switched to anything but `none`, and `tunnel.tailscale.funnel` turned
     on.
   - `remote_decision_enabled`: decision state is sent off this machine,
     or to a different remote backend. It is raised when
     `decision_engine.backend.remote_enabled` is turned on, when
     `decision_engine.enabled` is turned on while a remote decision backend is
     configured, and, while decisions are sent remotely, when the backend
     `kind`, `endpoint`, `model` or `credential_ref` changes. Turning remote
     off, selecting `builtin`, and changes to a loopback backend are low. The
     decision endpoint also receives the backend's credential, so a new
     endpoint is `endpoint_changed`, and a new `credential_ref` is
     `credential_changed`. A hand edit of the files that turns decisions
     towards remote is applied by a reload with a warning.
   - `decision_engine.backend.endpoint` is the decision backend's base URL.
     Compatible HTTP and TypeSafe requests go to `{endpoint}/v1/systemone`.
     Leave `/v1` off (for example `http://127.0.0.1:8900`); an endpoint
     that already ends in `/v1` or `/v1/systemone` is accepted without
     doubling the route. OpenRouter uses `{endpoint}/api/alpha/decisions`;
     an override ending in `/v1` keeps that path segment.
   - Before a decision request leaves the machine, it is checked for every
     secret value of the configuration and for the decision backend's
     credential, in their raw and JSON-escaped forms, and refused if it
     carries one. A value shorter than 8 characters is not looked for (it
     would match ordinary text and refuse every request); the load warns
     once per generation, naming the setting that holds it, never the value.
   - `autonomy.scopes.default` is read once, at load: `allow` or `deny` in
     any case and padding, stored canonically, and anything else is refused
     (the runtime and the plan read the same value). So are the
     `user_policies` `role` (`owner`, `member`, `guest`, `anonymous`) and
     `visibility_ceiling` values, and `tunnel.provider` must be one of
     `none`, `cloudflare`, `tailscale`, `ngrok`, `custom` exactly.
   - `baseline_unavailable`: when the stored configuration exists but does
     not load, a change cannot be compared with what it replaces, so every
     change is high risk until it loads again; below `Full` repairing it
     needs the confirmation (at `Full` the reason is recorded and nothing is
     confirmed).
   Bind addresses that still authenticate every request
   (`mcp_server.bind`, `webhook.bind`, `a2a.bind`,
   `channels_config.wacli.webhook_listen`) stay low. A change of
   `storage.provider.config.db_url` re-points memory storage and is an
   endpoint change. Confirm with
   `?confirm_high_risk=true` on `POST /api/config` and
   `PUT /api/config/files/{name}`, or `"confirm_high_risk": true` for
   `config.patch`. The `428` body carries the `revision` the refused change
   was computed against. The confirmation is bound to it: the
   confirmed retry must send it as `If-Match` (the `revision` argument for
   `config.patch`); without it, or with `If-Match: *`, the answer is `428`
   again with `required: "if_match"`, and a change in between answers `409`
   instead of applying risks nobody saw. `POST /api/config` also honours an
   `If-Match` on an unconfirmed change: another revision answers `409`.
   The raw file API accepts only plain lowercase ASCII file names
   (`[a-z0-9][a-z0-9._-]*.toml`, no `..`, at most 255 bytes) and refuses
   every other name with `400` before touching the filesystem: on a case-insensitive filesystem a name such as `Security.toml`,
   `ſecurity.toml` (long s) or `networK.toml` (Kelvin sign) is the managed
   file itself, so a raw write can reach a managed file only under its own
   name, where these checks apply.
   `PUT /api/config/secrets` names one credential slot, so the request
   confirms rotating that slot's outbound credential and nothing else: an
   MCP `env` slot, an admission secret, and any other high-risk difference,
   answers `428`
   and takes `?confirm_high_risk=true` with `If-Match`. The Console raw editor sends the
   revision it loaded the files at as `If-Match` on every save (a change
   made after loading answers `409`), and asks before retrying a `428` save
   with the confirmation and the `428`'s revision (an older embedded Console
   build shows the `428` message instead). For `config.patch`, the
   confirmation is an argument the model sets: at
   `autonomy.level = "supervised"` the approval prompt shows it; at `full` no
   human sees it, so run supervised when an agent may change credentials or
   endpoints. The approval level each surface requires is unchanged.
   The agent `proxy_config` tool's `set` is a configuration transaction
   (history record, revision check, restore on refusal) and is classified by
   the same plan: the plan's risk is its approval tier (High for a new or
   changed proxy URL, since every credentialed request goes through it;
   Medium otherwise), and its output reports `risk` and `risk_reasons`. At
   `supervised` a High `set` needs a runtime approval grant. At `full`
   autonomy the gate approves every resource operation, High included,
   without asking anyone: the classification is then recorded, not
   enforced. The same holds for `config.patch`, whose confirmation the
   model itself supplies at `full`.
3. **No lost update.** Every change is based on a revision (the fingerprint of
   `config.toml` and every `config.d` fragment). `POST /api/config`, the
   credential endpoint and `config.patch` use the revision of the
   configuration they merged into; the raw editor sends the `ETag` of
   `GET /api/config/files` as `If-Match` (a strong validator; `W/` is
   refused), and without `If-Match` the revision read when the change was
   planned is used. If the files changed since (another writer, or a manual
   edit that has not been reloaded yet), the answer is `409` and nothing is
   written; read again (`POST /api/config/reload` picks up a manual edit) and
   retry. On a deployment without the file watcher, every manual edit needs
   that reload before the next API write. The check runs under the same file
   lock every PRX writer takes, so it also holds between two processes.
4. **Recorded, then committed.** Before any file changes, the exact stored
   content of every file the change touches is recorded, sealed, in
   `.config-history/<id>/before.json`, with a redacted `record.json`. The
   files are then written with the existing crash-safe commit (temporary
   file, fsync, rename, odd/even generation barrier and journal): a crash
   leaves the old or the new configuration, never a mix.
5. **Activated or restored.** The new configuration is activated at once. If
   the running process refuses it (a runtime component cannot use it), the
   previous files are put back and re-activated, and the answer is `422`
   "Not applied: … The previous configuration was restored." with the
   `record_id`. If the previous files are back but re-activating them fails,
   or they could not be put back because another writer changed them, the
   answer is `500` and the message says which. A refusal is per process: a
   second PRX process on the same directory may briefly load the refused
   files before they are restored.

`.config-history/` sits next to `config.toml` (directory `0700`, re-applied
when it exists, files `0600`). Each before-image is sealed with this
installation's secret key (`.secret_key`), whatever `secrets.encrypt` says,
so no credential in it (encrypted slots, channel tokens, MCP environment
values, or plaintext written with encryption off) is readable at rest;
replacing the key makes the old records unreadable. The file watcher ignores
the directory. The newest 20 finished records are kept; a `pending` or
`not_restored` record is never removed by retention. Record states:
`pending` (the process stopped before the transaction finished: disk holds
either version, nothing is applied automatically), `commit_failed`,
`activated`, `activation_deferred` (written by a `prx` command; a running
PRX's watcher settles it, see below), `rolled_back`, `not_restored`,
`superseded` (a `prx` change a later write replaced before a running PRX
settled it; nothing was restored, and its before-image stays restorable),
`credential_replaced` (a credential reference's stored value was replaced;
not restorable, because the previous value is not kept: `prx config
rollback` refuses it and `--last` skips it). If the history directory cannot
be written (not a directory, a symlink, a full disk), every write through the
transaction layer fails closed with nothing written.

A rollback restores the files **to how they were before** a recorded change,
which also undoes every later change to those files. It is a new transaction
with the same validation and boundary checks, and it is refused, with
nothing written, unless the caller confirms it and names the current
revision. It additionally needs an explicit flag to bring back a credential
the current configuration no longer holds (a key rotated out after a leak,
or a `user:password@` in a provider URL that was changed since) or to turn
`secrets.encrypt` off, and a record whose before-image this
installation's key cannot unseal or decrypt is refused. On the command line:
`prx config history` lists the records, `prx config history show <id>` shows
one (its redacted plan and reason), `prx config rollback <id>` or
`prx config rollback --last` shows what is undone and rolls back
(`--dry-run` only shows it; add `--restore-credentials` or `--disable-encryption` when the
refusal names them), and `prx config status` shows the revision, how the
default model resolves, and any `pending` or `not_restored` record. The
Gateway exposes authenticated `GET /api/config/history` and
`POST /api/config/rollback`; rollback retains revision and confirmation checks.
See [provider management](provider-management.md) for the management interfaces.

**The decision backend check.** Every plan, rollback and reload checks the
`[decision_engine.backend]` decision backend: its model must be declared for
`decision_endpoint`, and a `credential_ref` must exist and belong to the
backend's provider. The hosted services (`kind = "typesafe"` or
`"openrouter"`) take only a `cred-` reference owned by the service
(`decision:typesafe` or `openrouter`, never the root key), one exact
`model` version, and for OpenRouter the exact dated snapshot it answers
with in `pinned_snapshot`; any other answering model falls back to the builtin.
When a managed backend change selects a release-catalog decision model and
omits the snapshot or timeout, the same transaction writes the catalog's pinned
snapshot and recommended timeout. It also raises `[decision_engine] latency_budget_ms` to the catalog's
recommended budget when the stored value is lower. Explicit command values
remain operator choices. Built-in decision-model
pricing comes from the catalog; `[cost.prices]` is only an override.
Automatic Router candidates and doctor use those configured price overrides
when filtering active release rows with Router metadata.
Loading an already-configured hosted backend does not raise its current
ceiling: when it is below the model's catalog recommendation, `prx doctor`
reports it (loading does not warn). Set `latency_budget_ms` explicitly to
adopt a larger budget; the report itself changes neither admission limits nor
backend credentials.
An `endpoint` replaces a hosted service's base URL, and the backend stays
remote, so it is used only with `remote_enabled`. The hosted credential
belongs to the service, not to the URL: re-pointing the override sends that
credential to the new host. The change is high risk (`endpoint_changed`),
so it needs the confirmation that names the revision, and nothing is sent
while `remote_enabled` is off. While the engine is
disabled, the credential is not resolved and the credential store is not
opened. Only a change that owns a problem is refused: one that
touches `[decision_engine.backend]`, or one that makes a backend that passes the check
fail it (removing its model declaration, for example). A change elsewhere
that finds the section already refused, or the credential store unreadable,
is applied with a warning, and the decision engine runs builtin-only until
the section is fixed. Startup never fails for it either: `prx doctor` and the
startup log say that the engine runs builtin-only, and why. `prx doctor` also
lists decision credentials (`cred-decision-...`) that nothing references,
which a process stopped between storing a credential and applying it can
leave; a rotation removes the credential it replaces.

Decision requests bind the retained backend's configured model before sealing;
the main model remains part of the turn's provenance. A model mismatch is
refused before cache lookup, health probing or HTTP I/O. `pinned_snapshot`
checks the answering version separately from the configured request model.
The Agent turn service continues to exclude configured slots without proven
budget admission.

**Rolling back past a decision credential.** A rollback runs the same check,
so it is refused when the configuration it restores references a decision
credential that was removed since (a rotation removes the one it replaces),
or that now belongs to another provider. To recover, roll back to a record
whose configuration selects the builtin backend (or none), then configure
the backend and store a new credential; nothing is sent while the builtin
is selected.

**After a credential leak**, rotate the credential, then purge the
configuration history: it still holds the old value (sealed) in up to 20
before-images. The purge the management surfaces will offer takes the same
two locks a change holds while it records and commits (the process's
transaction lock and the configuration writer lock), so it never removes a
record while that record is being created. A change in another process
updates its record once more after activation, outside the writer lock; a
purge that lands in between removes the record, and that last update is
lost and logged, nothing else. The command is
`prx config history purge` (`--dry-run` shows the count only).

Each record and each successful response carries the risk class (`low` or
`high`) and its reasons.

Writers not yet on the transaction layer (they still save through the
validated, crash-safe commit, but without the revision check, history and
restore): pairing-token persistence and the
Telegram in-channel bind (each reloads right after saving), and the offline
CLI writers `prx channel bind-telegram`, onboarding, `prx config split` and
`prx config merge` (a running daemon picks their change up through the file
watcher). They take the same file lock, so a transaction never overwrites
their change (it answers `409`), but they can overwrite a transaction's.

### Managing providers and models from the command line

The management commands call the same service the Gateway uses, in-process:
the same validation, the same plan and the same refusal text for the same
change. Every mutating command prints its plan and applies it; `--dry-run` prints
the plan and writes nothing. `--yes` and `--confirm-high-risk <REVISION>` are
accepted and need not be given at `Full`; below `Full`, a high-risk plan (a
credential, an endpoint, a stdio MCP launch, …) still needs
`--confirm-high-risk <REVISION>` naming the revision the plan printed, so a change
made in between is refused (`409`-style) instead of being confirmed unseen. The CLI writes through the transaction
(revision check, history record, load validation); a running PRX picks the
change up through its configuration watcher. An operator's command accepts a
model PRX cannot verify and lists it under `Unverified:`; a model the
evidence rules out is refused.

| Command | What it changes |
| --- | --- |
| `prx providers` / `prx providers list` | nothing: the supported providers, then the configured ones with their roles and every selection that uses them |
| `prx providers show <provider>` | nothing: identity, roles, uses, declarations, and where its credentials are (never a value) |
| `prx providers add <provider> --fallback` | appends it to the failover chain, `reliability.fallback_providers` (the role is required; the default is set with `prx models default set`) |
| `prx providers update <provider> --api-url <url>` / `--clear-api-url` | `api_url`, which only the default provider uses (high risk) |
| `prx providers remove <provider>` | removes its failover membership and its `[[providers.models]]`/`[[providers.tool_dialects]]` rows (not its auth profiles or `cred-` references); refused while any selection (the default, a route, an agent, an embedding route, the memory embedder, …) uses it, naming each |
| `prx providers test [<provider>] [--model <m>] [--live]` | nothing: resolves locally; `--live` sends one model-list request, never a generation, to the host provider construction addresses: a configured `api_url` for the adapters that honour it (`openai`, `ollama`, llama.cpp, LiteLLM, vLLM, the Qwen OAuth aliases, Kimi Code), else the provider's own endpoint. `prx models refresh` and `POST /api/providers/{id}/test` use the same host |
| `prx providers credential set <provider> [--name <n>] [--from-stdin \| --from-env VAR]` | stores the credential reference `cred-<name>` (default name: the catalog provider's name) in the encrypted auth-profile store; the value comes from a hidden prompt, standard input or an environment variable, never an argument. A model route, embedding route or agent of that provider uses it once it names it in `credential_ref` (see below); an enabled decision backend can use a configured reference. The output also names the key PRX sends the provider when nothing names a reference (`prx auth paste-token --provider <p> --from-stdin`, or the root `api_key`). Replacing an existing reference is recorded in the configuration history (by id, never the value) |
| `prx providers credential remove <name>` | removes it; refused while the stored configuration names it in a `credential_ref`, listing where |
| `prx providers credential status [<provider>]` | nothing: every reference and who names it, or one provider's root connection, inline keys, auth profiles and references |
| `prx providers migrate [--apply [--dry-run]]` | without `--apply` nothing: a redacted report of what is legacy (inline keys of routes, embedding routes and agents, the root connection, `[[providers.tool_dialects]]` rows, selections the evidence does not verify or no longer resolves, auth profiles stored under a catalog alias such as `google`, which no provider reads). With `--apply` the plan, and unless `--dry-run` is given it stores each inline key as a credential reference (`cred-<kind>-<name>-<hash>`, owned by the selection's provider), writes the selections with `credential_ref` instead of `api_key`, and moves the dialect rows into `[[providers.models]]`, through the configuration transaction (high risk: it rewrites credentials). `prx config rollback <record> --restore-credentials` restores the files byte for byte; a second run has nothing to migrate. The root connection stays; alias-stored tokens are reported only |
| `prx models add\|update --provider <p> [--model <m>] [--operations chat,embedding] [--native-tools true] …` | one `[[providers.models]]` declaration (update replaces only the facts given) |
| `prx models remove --provider <p> [--model <m>]` | removes that declaration |
| `prx models list --operation <op> [--executable]` / `prx models show <provider> <model>` | nothing: every model PRX knows of (configured selections, declarations, the `prx models refresh` cache) with what the evidence says it can do; `--operation` leaves out models the evidence rules out for it, `--executable` keeps only models the evidence proves can execute it (unverified ones are left out). `prx models list` without these flags prints the cached catalog as before |
| `prx models default show` / `set <provider> <model> [--operation chat\|embedding]` | `default_provider`/`default_model`, or `memory.embedding_provider`/`embedding_model` |
| `prx routes list\|add\|update\|remove [--operation chat\|embedding]` | `[[model_routes]]` or `[[embedding_routes]]`, by hint; removing a route a selection names is refused |
| `prx config agents list\|set <agent> <provider> <model>` | `agents.<name>.provider`/`model` of an existing agent |
| `prx config plan --file <path> [--target <name>]` / `prx config apply …` | one raw configuration file, checked like the raw editor's `PUT` (a TOML error is reported by position only; no message quotes a secret the file carried) |

If `prx providers migrate --apply` would change `[[embedding_routes]]`, make
their hints unique first. An existing configuration with duplicate hints still
loads, but a migration that changes those routes is refused before writing
configuration or storing credential references.

Kimi Code (`kimi-code`, `kimi_coding`, `kimi_for_coding`) honours `api_url`
when it is the default provider: chat, `prx models refresh` and
`prx providers test --live` all address that base URL in place of
`https://api.kimi.com/coding/v1`, and the provider name, catalog entry and
billing stay Kimi Code's. The URL must be `https`, or `http` only for
`localhost`, a loopback address or `host.containers.internal`, and must carry
no userinfo, query or fragment. Any other value is refused when the provider is
built, before a request is sent, and it never falls back to the vendor host.
Earlier versions ignored `api_url` for Kimi Code. A configuration that still
holds a stray value now sends Kimi requests and the Kimi credential to that
URL, or fails to start the provider if the value is not allowed: run
`prx providers update kimi-code --clear-api-url` unless the override is
intended.

The root connection (`api_key`, `api_url`, `reliability.api_keys`) belongs
to the default provider. `prx models default set` refuses to switch the
default to another provider while it holds anything, unless the command says
`--keep-root-credential` (it now belongs to the new provider) or
`--clear-root-credential` (cleared with the switch, a high-risk change).
Both are refused with `--operation embedding`. On every write path (the
Gateway, the raw editor, `config.patch`, the CLI) a switch of the default
provider while `api_key` or `reliability.api_keys` holds a key, and a route,
embedding route or agent that moves to another provider while it holds its
own `api_key`, is a high-risk change (`credential_owner_changed`): the key
is sent to the new provider.

A `prx` command does not run the configuration's runtime: it validates and
loads the change, writes it, and records it as `activation_deferred`, never
`activated`; the command cannot confirm the activation, and says so. The
record names the revision the command wrote as soon as the files are
written. A running PRX settles the record from what its watcher saw of
exactly that revision: `activated` when its runtime took it; when its
runtime refused it, it restores the configuration from before the change
only while the files are still at that revision, re-activates it and records
`rolled_back` with the reason (`not_restored` if the restore fails). If a
later write already replaced the refused content, nothing is restored and
the record becomes `superseded`; so does any deferred record whose revision
was replaced before a running PRX settled it. When the watcher finds no
record for what it loaded yet, it tries again for a few seconds. A PRX
started on the files marks the record `activated` when its watcher starts.
`prx config status` and `prx doctor` list records still deferred and
superseded ones.

Commands that only read (`prx doctor`, `prx providers` list/show/test,
`prx providers migrate` without `--apply` or with `--dry-run`, `prx providers credential status`,
`prx config status|show|history|plan|schema`, `prx config agents list`,
`prx models list|show`, `prx routes list`) load an existing
configuration read-only and write nothing. Every other command upgrades a
legacy `enc:` value in `config.toml` or a `config.d` fragment when it loads
the configuration, under the transaction lock and only if no other write
landed meanwhile (otherwise at the next start); with `secrets.encrypt =
false` such a value is never rewritten (it keeps loading).

**Credential references in the configuration.** A model route, an embedding
route or an agent can name a credential reference instead of an inline key:

```toml
[[model_routes]]
hint = "fast"
provider = "groq"
model = "llama-3.3-70b-versatile"
credential_ref = "cred-groq-fast"   # prx providers credential set groq --name groq-fast
```

The reference is sent only to the provider it was issued for: a change that
names a missing reference, or one issued for another provider, is refused
when it is planned (a rollback that would restore a reference removed since
included), and at run time such a reference is not sent (a warning names the
id). Setting both `api_key` and `credential_ref` is refused at load. Setting
or changing a `credential_ref` is a high-risk change like writing a key, and
`prx providers credential remove` refuses a reference any of them names.
Replacing a reference's value (`prx providers credential set`, or the
Gateway credential `PUT`) is recorded as `credential_replaced`. A running
consumer sends the new value only if it resolves that reference again. Gateway
agent and tool consumers rebuilt on a configuration change can do so (a reload
of unchanged files, or of restart-only fields, rebuilds nothing); consumers
whose providers were built at startup need a restart. A Gateway configuration
generation and a channel runtime started with `default_model = "hint:<route>"`
use that route's destination and owner-bound credential. Channel per-sender
hint selections and delegated or spawned children resolve their selected route
individually. A direct model keeps its configured provider connection.
Restart PRX to apply a rotation to startup-built consumers.
The `[[providers.tool_dialects]]` table still loads, with a deprecation
warning; `prx providers migrate --apply` moves it into `[[providers.models]]`.

A secret on the command line is visible to other local users in the process
list and stays in the shell history. `prx init --api-key`, `prx go -k`
and `prx auth paste-token --token` still accept one, and print a
deprecation warning on stderr; use `prx init --from-stdin` or
`--from-env VAR`, `prx go --from-stdin` or `--from-env VAR`, and
`prx auth paste-token --from-stdin` (or its hidden prompt) instead.

### Managing providers and models through the Gateway

The Gateway endpoints call the same management service as the commands
above, in-process. The same change gives the same plan text (`plan`) and
the same refusal text (`error`) as `prx`. Every endpoint needs the Gateway
bearer token (or the Console cookie), and read-only autonomy refuses every
write with `403`.

**Autonomy gate.** A write that has a plan passes the resource gate at a
level derived from what the plan changes, not from the endpoint it arrived
at. The same change therefore meets the same gate on every endpoint:
`POST /api/config`, the raw editor (`PUT /api/config/files/{name}`), the
typed endpoints below, `POST /api/config/apply` and rollback.

- **High:** a plan that creates or changes a secret (a provider key, channel,
  webhook or paired token, or MCP environment value), or attaches a stored
  credential reference. This is the same level as `PUT /api/config/secrets`
  and the credential reference `PUT`, so a key meets one gate whichever
  endpoint writes it.
- **Medium:** a plan that only clears secrets. Secrets are compared by
  identity (a route's hint, an agent's name, a list value), so removing a
  route in front of one that holds a key is no secret change.
- **Medium:** a plan that changes the provider set (`default_provider`,
  `reliability.fallback_providers`, `api_url`), re-points a provider
  endpoint, or hands a stored key to another provider.
- **Low:** every other plan.

The credential endpoints have no plan; they are High.

| Endpoint | Does | Gate |
| --- | --- | --- |
| `GET /api/providers`, `GET /api/providers/{id}` | lists the configured providers; shows one provider's roles, uses and where its credentials are (never a value) | read |
| `POST /api/providers` `{"provider"}` | adds a failover provider | from the plan (Medium) |
| `PATCH /api/providers/{id}` `{"api_url": "<url>" \| null}` | sets or clears the default provider's endpoint (a high-risk plan) | from the plan (Medium) |
| `DELETE /api/providers/{id}` | removes the provider; `409` with `referrers` while a selection uses it | from the plan (Medium when it was a failover member) |
| `PUT /api/providers/{id}/credential` `{"value", "name"?}` | stores the reference `cred-<name>`; answers `204` with no body. The request itself confirms it: there is no `428` and no `If-Match` | High |
| `DELETE /api/providers/{id}/credential?name=<n>` | removes the provider's reference; `409` with `referrers` while the configuration names it | High |
| `POST /api/providers/{id}/test` `{"model"?, "live"?}` | tests a configured provider only (`404` otherwise); sends nothing unless `"live": true`, and then exactly one model-list request | read (`live`: Low) |
| `GET /api/models?provider=&model=&operation=&executable=` | the model read model of `prx models list` / `show` | read |
| `POST`/`PATCH`/`DELETE /api/models` (declaration in the body) | `[[providers.models]]` | from the plan |
| `GET`/`PUT /api/defaults` `{"operation"?, "provider", "model", "root_credential"?}` | the chat or embedding default | from the plan (Medium when the default provider changes) |
| `GET`/`POST /api/routes`, `PATCH`/`DELETE /api/routes/{hint}` (`?operation=chat\|embedding`) | `[[model_routes]]` / `[[embedding_routes]]` | from the plan |
| `GET /api/agents`, `PUT /api/agents/{name}` `{"provider", "model"}` | an agent's model binding | from the plan |
| `POST /api/config/plans` `{"change": {...}}` | dry run of any change above (`"kind": "add_route"`, `"set_default"`, …) or a raw file (`"kind": "raw_file"`, with the raw editor's file checks); nothing is written | read |
| `POST /api/config/apply` `{"change": {...}}` | the same change, committed; a raw file answers the raw editor's removed-keys `warning` | from the plan |
| `GET /api/config/history` | the redacted history records with their plan text | read |
| `POST /api/config/rollback` `{"record_id", "confirm", "restore_credentials"?, "disable_encryption"?}` | restores the configuration from before a record. `plan` is what the restore writes (it also undoes every later change); `undoes` is the recorded change | from the restore plan |

The `raw_file` change on `POST /api/config/plans` and `POST /api/config/apply`
does not accept a secret-clear option. To intentionally clear stored secrets,
use `PUT /api/config/secrets`, or use the CLI's `--allow-credential-clear` flag
for a raw-file replacement. The separate raw editor endpoint,
`PUT /api/config/files/{name}`, accepts `?allow_secret_clear=true` as described
above; high-risk confirmation and revision checks still apply.

Rules that hold on every endpoint:

- **Model ids go in the query or the body, never the path.** A model id can
  contain `/` (for example `openai/gpt-4o`). A provider or hint in the path
  is percent-encoded (`custom%3Ahttp%3A%2F%2F127.0.0.1%3A8080%2Fv1`).
- **No credential in a URL.** The request is refused with `400` and nothing
  is stored when the URL carries any of these:
  - URL userinfo;
  - a credential-shaped token;
  - a query parameter the endpoints do not take. They take `provider`,
    `model`, `operation`, `executable`, `confirm_high_risk` and `name`.

  A credential is accepted only in the body of the credential `PUT`.
- **Provider text is redacted.** Every provider an answer names has its
  URL userinfo, query values and fragment redacted. That covers list
  entries, refusals and the test report.
- **Optimistic concurrency.** Every write with a plan takes
  `If-Match: "<revision>"`. It must equal the revision the plan was read
  from, otherwise the answer is `409` and nothing is written.
  - The plan answers, `GET /api/defaults`, `GET /api/providers` and
    `GET /api/config/history` report the current `revision`.
  - A raw file's plan reads the files, so its revision is the files' own.
  - Without `If-Match` a change is applied to whatever revision it was
    planned on.
  - The credential endpoints take no `If-Match`.
- **Install at `Full`: no confirmation.** When the configuration the plan
  was made against has `autonomy.level = "full"` (the default), no high-risk
  confirmation is demanded and no `428 confirmation_required` is returned,
  on every config write route (`POST /api/config`,
  `PUT /api/config/files/{name}`, `PUT /api/config/secrets`, the management
  routes) and on the CLI (`prx config apply`, `prx config autonomy`,
  `prx config brave-key`, `prx providers migrate --apply`, ...). The level is
  read before the change: a write that raises the level from supervised or
  read-only to `full` still confirms; a write made at `full`, including one
  that lowers the level, does not. When the stored configuration exists but
  does not load, the level of the running configuration decides, so a repair
  at `Full` is not held either. The risk class and its reasons are still
  computed and written to the history record.
  `PUT /api/decision-engine/credential` at `Full` takes `If-Match` but does
  not require it. `?confirm_high_risk=true`, `If-Match`,
  `--confirm-high-risk <revision>` and `--allow-credential-clear` stay
  accepted so existing clients and scripts keep working; the first three are
  simply not required at `Full`. A stale revision still answers `409`;
  a CLI write applies without `--yes`. `--allow-credential-clear` (and
  `allow_secret_clear=true` on the raw file API) is not a confirmation: it
  permits a raw-file replacement that would drop stored secrets and stays
  required. Below `Full` the rules below apply unchanged. A rollback at `Full`
  needs no `confirm` (`POST /api/config/rollback`) and no further
  confirmation; its `restore_credentials` and `disable_encryption` flags are
  secret protection and stay required when they apply. `prx config rollback`
  needs no `--yes`.
- **High-risk confirmation (below `Full`).** A high-risk plan answers `428` with
  `required`, `risk_reasons`, `revision` and the `plan` text. Examples: an
  endpoint change, clearing the root key, or moving the root key to another
  default provider (`credential_owner_changed`). To confirm, resend with
  `?confirm_high_risk=true` and `If-Match` set to that `revision`. Without
  `If-Match`, or with `If-Match: *`, it answers `428` again with
  `required: "if_match"`. A rollback confirms the same way, with its flags
  in the body, each counting only with `If-Match`.
- **Plans are stateless.** There is no stored plan id. Bind a plan to its
  apply by resending the same change with `If-Match` set to the plan's
  `revision`: then any change in between answers `409` instead of applying
  something nobody saw.
- **Switching the default provider.** A switch away from a root `api_key`
  needs `"root_credential": "keep"` or `"clear"`; without one it answers
  `400`. Both choices are high-risk plans: `keep` hands the key to the new
  provider, and `clear` writes the credential.
- **Supervised autonomy.** A management write (`/api/config`, the raw
  editor, `/api/config/apply`, rollback, `/api/providers`, `/api/models`,
  `/api/defaults` and the decision-engine routes) comes from the operator
  the route authenticated, and that request carries the grant an approval
  would mint, so at `supervised` a Medium or High write is not refused for
  a missing runtime grant. The same holds for the operator's other Gateway
  writes: cron jobs (with the job's command), Xin task and goal pause,
  resume and remove, `/api/runtime/tasks/{id}/kill` and `/message`, and
  chat-session deregister and assign. A high-risk plan still answers `428`
  until it is confirmed with the revision it names; `read_only` refuses
  every write with `403`.

## Provider Tool Dialects

`[[providers.tool_dialects]]` declares what an OpenAI-compatible endpoint the
operator runs accepts in a tool schema, and whether its textual
`<function=NAME>{json}</function>` tool-call grammar is read. PRX never infers
either from a URL: an endpoint with no entry is sent the published tool
schemas unchanged (`raw`) and only its native `tool_calls` array is read
(`native`).

```toml
# An endpoint that rejects allOf/anyOf/oneOf at the top level of a tool schema
# (HTTP 400 "unsupported top-level tool schema keyword(s)").
[[providers.tool_dialects]]
provider    = "custom:http://127.0.0.1:8080/v1"
tool_schema = "no_root_combinators"
tool_call   = "xml_function_tags"   # provider-wide entries only

# One model behind the same endpoint that accepts the published document.
[[providers.tool_dialects]]
provider    = "custom:http://127.0.0.1:8080/v1"
model       = "published-schema-model"
tool_schema = "raw"

# A catalog local server, keyed by its catalog name (api_url may point anywhere).
[[providers.tool_dialects]]
provider    = "vllm"
tool_schema = "no_root_combinators"
```

`provider` accepts a `custom:<http(s) url>` endpoint or `vllm`, `llamacpp`,
`lmstudio`, `litellm` (under any alias); every other provider is refused at
load. `tool_schema` is `raw` or `no_root_combinators`; `tool_call` is `native`
or `xml_function_tags`. An entry is matched by provider identity, so spellings
that differ only in case, padding or a trailing slash are the same entry, and
a duplicate entry is a load error. Declare the whole table in one file
(`config.toml` or one managed `config.d/` fragment, that is one of the file
names the split layout uses, such as `routing.toml`; any other file in
`config.d/` is not read): two files declaring it is a load error, because a
fragment's array would otherwise replace the other file's. No managed
fragment owns `[providers]`, so the first structured save (the Web
Console, `POST /api/config`, `config.patch`) moves a table declared in a
fragment into `config.toml` and removes it from the fragment.
`xml_function_tags` is read on non-streaming turns only. A URL with
`user:password@` keeps that credential in this table, as it does in
`default_provider`; output redacts it. The value table, the refusal rules and what
`no_root_combinators` does to a tool that cannot be lowered are in
[providers.md](providers.md#tool-schema-dialects).

## Provider Model Descriptors

`[[providers.models]]` declares what a provider's models can do. PRX reads it
as operator evidence over the embedded [release model catalog](model-catalog.md)
when it checks a selection (see
[providers.md](providers.md#model-descriptors-and-the-resolver)); it never
makes an operation executable that the provider's adapter cannot run.

```toml
# A decision-only model: the resolver refuses it for chat.
[[providers.models]]
provider   = "openrouter"
model      = "vendor/decision-model"
operations = ["decision_endpoint"]

# A local endpoint's model, fully declared.
[[providers.models]]
provider            = "custom:http://127.0.0.1:8080/v1"
model               = "incoai/Qwen3.8-27B-Splash"   # omit to cover every model
operations          = ["chat"]
native_tools        = true
vision_input        = false
streaming           = true
tool_schema_dialect = "no_root_combinators"
context_window      = 131072

# Provider-wide: the endpoint's textual tool-call grammar.
[[providers.models]]
provider          = "custom:http://127.0.0.1:8080/v1"
tool_call_dialect = "xml_function_tags"
```

Every field but `provider` is optional and declares nothing when omitted.
`operations` is the complete list: an operation not listed is unsupported for
that model. `native_tools`, `vision_input`, `streaming` and `structured_output`
are `true` or `false`. A model-scoped entry overrides the provider-wide entry
field by field. A declaration overrides release-catalog facts and positive
discovery evidence. Negative discovery evidence still wins, and the provider
adapter remains the upper bound.

`tool_schema_dialect` and `tool_call_dialect` take the values of
`[[providers.tool_dialects]]` `tool_schema` / `tool_call`, for the same
providers (`custom:` endpoints and `vllm`, `llamacpp`, `lmstudio`, `litellm`),
and `tool_call_dialect` only on an entry without `model`.
`[[providers.tool_dialects]]` stays accepted; a `(provider, model)` may declare
a dialect in only one of the two tables.

The load refuses, naming the entry by index: an empty or unknown provider, an
empty `model`, an entry that declares nothing, an empty `operations` list, an
unknown operation (the error lists the accepted values), `context_window = 0`,
a dialect on a provider that does not read one, a per-model
`tool_call_dialect`, a duplicate `(provider, model)`, and a dialect declared in
both tables. Declare the whole table in one file (`config.toml` or one
managed `config.d/` fragment; the first structured save moves it into
`config.toml`, as for `[[providers.tool_dialects]]`). A `user:password@` in
a `custom:` URL is redacted in every error.

## LLM Router

The candidate's embedded Agent Router supports local heuristic ranking
(capability + Elo + cost + latency). Scoped KNN requires an admitted history
read, an authenticated embedding domain and enough records in the same source
domain. The 2026-10-05 source addendum wires supported configured paid embeddings
through per-physical-attempt accounting. Merely
configuring a model is insufficient: source/model admission, a supported actual
transport, pinned prices and remaining original token/money budgets are required.
See the [current candidate addendum](router.md#source-addendum-2026-10-05) for scope,
unsupported cases and verification status.

Minimum router config (single reachable provider). Provider and model defaults
are top-level keys, not a `[general]` table:

```toml
default_provider = "openrouter"
default_model = "openai/gpt-4o-mini"

[router]
knn_min_records = 10

[[router.models]]
model_id = "gpt-4o-mini"
provider = "openrouter"
categories = ["conversation"]
```

For full examples, field-by-field reference, flow, and security boundaries, see [docs/router.md](router.md).

CLI, chat and gateway turns use the shared turn decision service. With the
advisory engine disabled they still run a built-in conservative decision and
constrained tool selection; they do not enable a remote decision backend. Prompt recall and the tool surface stay
with their own owners (see the top of this page). Child-session capability
parity and PRX-to-PRX messaging are planned; they are not current behaviour.

A one-shot `prx chat --message 'msg'` turn that closes as a policy refusal still prints the reply on stdout and exits `2`. Exit `1` remains a command or runtime failure. Configuration-actionable refusals (missing price or tariff, exhausted budget, invalid configured price) append one `Reason:` line after the generic sentence. Gate codes that also cover channel eligibility, stale capability references, or decision-transport failure stay on the generic sentence, as do security and policy-internal refusals (including approval internals). A child turn's close reply is the parent tool result, so the same hint reaches `delegate` / `sessions_spawn` callers. Interactive `prx chat` prints the reply and continues.

An exhausted budget refuses only priced turns. A turn whose model is not metered (subscription-billed or local, so its cost estimate is $0) is still admitted when `[cost] daily_limit_usd` or `max_cost_per_day_cents` is used up. The first such turn of a process prints one notice, on stderr in `--plain` and `--message` (stdout stays the reply) and as a system line in the TUI: `Budget exhausted ($<spent> of $<limit> today, UTC); this turn is admitted because <provider>/<model> is not metered.` The amount named is the exhausted limit with the lower remaining. A one-shot reads the limits when it starts, so an edit applies to the next invocation. A running interactive `prx chat` keeps the limits it started with; restart it after a change (spend itself is re-read from the ledger on every send).

### `[cost.prices]` keys

`[cost.prices]` is an operator-override table. G6 looks up a key with this
exact rule: if the model id already contains `/`, the key is that model id;
otherwise the key is `{provider}/{model}`. A credentialed URL in the key
matches the same way G6 does (exact key, then a userinfo-redacted spelling).

That is why hosted rows differ:

- `kimi-code` / `kimi-for-coding` → `[cost.prices."kimi-code/kimi-for-coding"]`
- `openrouter` / `deepseek/deepseek-v3.2` → `[cost.prices."deepseek/deepseek-v3.2"]`
  (do not prepend `openrouter/`)
- `custom:<url>` / `moonshotai/kimi-k2.5` → `[cost.prices."moonshotai/kimi-k2.5"]`
  (the bare model id, not `custom:<url>/moonshotai/kimi-k2.5`)
- `custom:<url>` / `kimi-k2.5` → `[cost.prices."custom:<url>/kimi-k2.5"]`

A model with no entry here and no catalog tariff is admitted while no spend
ceiling is configured (`[cost] daily_limit_usd` or `monthly_limit_usd`,
`[autonomy] max_cost_per_day_cents`, an agent's `limits.max_cost_per_day_cents`):
its tokens run, its cost is not tracked (`unknown_pricing`, never zero). Once any
ceiling is configured G6 refuses such a model with `G6 budget admission refuses
unpriced model`, because it cannot be budgeted; add its price to lift that.

A key that matches no configured provider/model under that rule, and no
catalog-derived router candidate when `[[router.models]]` is empty, is a
warning at load and in `prx doctor`, not a load error. For a `custom:<url>`
provider the warning names the expected key. Displayed keys and custom
endpoints are redacted, including URL query values. Duplicate redacted keys
and non-finite or negative amounts remain load errors (table above).

### Workspace cost report

`prx cost` reads the existing workspace ledger without initializing configuration,
creating a database, migrating legacy state, or changing reservations. Use
`prx cost --json` for machine-readable output. Logging goes to stderr; the same
rule now applies to `prx evolution --json`.

The report shows settled ledger totals for today, the current month (both UTC),
and all time, plus an all-time breakdown by redacted model label. Request counts
separate provider-reported usage from estimated or legacy records. Outstanding
reservations are shown separately from settled charges, including dispatched
requests awaiting settlement even when their monetary reservation is zero.
Reservation amounts include estimates and are not vendor billing caps.

`requests` counts the provider sends of answered model rounds, for the turn and
every child it ran; a round that ends in an error is not counted.
`provider.final_outcome` and the `provider.attempt_*` rows are written once per
turn for its final round, not once per model round; a turn with tool rounds has
more `llm.request.context.compiled` rows than outcome rows.

This is an advisory snapshot, not a billing export or a budget authorization.
Concurrent writes may require retrying it. Each ledger read is bounded to 8 MiB;
unsafe paths, incomplete or malformed rows, duplicate settlements and legacy
state requiring migration produce errors instead of an empty report. It uses
the existing Unix file-handle safety checks. There is no new persisted format;
rolling back removes the command without changing the ledger.

### Cost settlement replay

A terminal usage settlement is recorded once under its stable settlement ID.
Reusing that ID with a different persisted model, token count or charge returns
an error instead of silently reporting a successful replay. New cost rows also
retain a versioned digest of provider/model identity, cache token counts and
usage source; older rows are checked against the fields they actually contain.
A matching replay does not append another charge. Unknown pricing remains
explicit and is not converted to zero. This settlement check does not reserve
funds before a provider call; prospective budget admission remains a separate
requirement.

Cost ledger loading and refresh reject malformed nonblank rows, invalid amounts,
and overflowing current-period aggregates. Budget admission, recording, and
reporting return an error rather than silently undercounting the ledger. Preserve
the original ledger for diagnosis and restore verified records before retrying;
blank lines remain accepted.

Budget checks use integer micro-USD totals: each recorded charge and proposed
charge rounds upward, while daily and monthly limits round downward. Displayed
USD totals remain the recorded amounts; admission can therefore reject a request
whose unrounded display total appears below the limit. Ledger refresh and reopen
reconstruct the same per-record rounded totals. Invalid or out-of-range limits
refuse admission. If a known terminal charge has already occurred, it is persisted
before returning a budget-assessment error; an identical settlement replay does
not charge it twice. These checks are not atomic prospective reservations.

The local candidate now includes a bounded `state/costs.reservations.jsonl`
accounting journal. Its append operations share the cost-ledger process lock and
sync both the file and its directory. Outstanding reservations reduce mutable
budget checks and read-only remaining-budget snapshots, including across period
rollover. Each turn retains one allowance; each attempt retains its request and
binding digest. Dispatch consumes a reservation once, rechecks current cost
limits, and persists before the caller may send. Only an unsent reservation can
be explicitly released. Dropping a receipt does not release it; malformed or
incomplete journal data blocks admission without rewriting evidence.

The 2026-10-05 source addendum connects configured decision attempts and
supported auxiliary chat/embedding transports to versioned estimated
reservations. Builtin and cache-only decisions open no ledger. This does not
claim that every ordinary main-chat physical retry uses this auxiliary scope;
main terminal usage retains its existing aggregate settlement contract.
Reconciliation requires
an already persisted canonical cost row whose settlement ID is the physical
attempt ID. It verifies the exact replay fingerprint before recording the
terminal reservation state. The journal also binds a versioned digest of the
complete typed cost row, including model/token data, period timestamp, record ID
and session ID. Retaining an old settlement digest while changing those fields
cannot restore admission. This cross-file integrity check does not establish
transport price bounds or authenticate against an actor able to rewrite both
files. A crash between those writes retains both the actual charge and the
hold until reconciliation; matching replay does not
append another transition. Settled actual cost still consumes the turn allowance.
Recovery reconstructs accounting receipts without permitting another dispatch.
Request token sizing can overlap a prior physical attempt's background ledger
settlement. Preparation reuses only that request's sizing result and grants no
allowance; the next physical send still requires the prior durable settlement
and its own durable reservation within the original decision deadline.
Missing or conflicting cost projections block admission. Estimated reservations
record fully reported actual token counts and charges even when they exceed the
estimate; they do not classify ordinary underestimation as legacy bound
corruption. Actual debits reduce the remaining allowance and may prevent further
admission. Partial, missing or estimated usage retains the unresolved hold.
Legacy reservation records keep their original over-bound rejection semantics.

Fresh-process execution, cancellation/recovery, concurrency and fixed-budget
performance acceptance remain pending. Unsupported or unfunded calls remain
refused. Do not delete the journal to recover capacity or treat process exit,
timeout or cancellation as proof of zero charge.

### Embedded Agent model selection

For library callers using `AgentBuilder::runtime_config`, non-delegated
`task_routing` model hints take precedence over `query_classification` rules.
Selection uses each turn's original input. A same-provider route is resolved to
its concrete model before execution; an unmatched subsequent turn uses the
base model again. An initial hint must preserve the primary injected provider's
label and credential source. Per-turn cross-provider routes require an actual
instance registered with `AgentBuilder::route_provider`; selection must match
that instance's declared provider and credential source. Missing and duplicate
connection bindings are refused. A configured `Delegate` intent keeps the parent
connection unchanged and passes its child model hint only to the admitted
`sessions_spawn` process request. Pinned configuration can propose delegation
without inserting a tool name into the original input. This target is passed
internally to candidate generation: only the named delegator and applicable
clarification/refusal/approval outcomes are eligible. Other delegators, ordinary
tools and parent-model answers do not replace a configured delegation request.
All existing model, policy, scope and budget gates still apply. Execution requires
a selected `Delegate` directive and `sessions_spawn` capability, then uses the
shared tool execution service and child cleanup/terminal path. A closed decision
is honored; a different runnable action cannot silently invoke the parent model
instead. Successful launch returns its bounded run identity after parent terminal
commit; it does not claim the child task has completed. Full launch, model scope,
cancellation and allocation acceptance remain pending. See [embedded API admission](unified-turn-context.md#embedded-agent-api-admission)
for remaining compatibility limits; CLI and gateway routing contracts are separate.

Background chat approval waiters bind cleanup to an individual registration,
not just a run ID. Replacing a waiter closes the older request with deny; older
cancellation or completion cannot remove the replacement, restore its running
status or clear its approval banner. Delivering a decision consumes the sender
once, and a superseded resolver cannot return an earlier grant. Registration
sequence exhaustion refuses a new waiter. This in-process suspension safeguard
is separate from durable decision review, claim and one-use execution authority;
it does not extend approvals to another entry point.

Admitted Cron/Xin model turns obtain a source-bound decision after recording
their raw input. Enabled mode requires an exact durable owner-scoped event;
disabled mode may use in-memory input without inventing an event ID. The
proof pins task/run/configuration, actual provider/model selection and
creator execution actor. Prompt recall on that Agent path is independent
scoped recall (owner, workspace, session), not a decision-selected memory
set; `[memory]` recording and promotion keys stay the memory owner.
Constrained execution and terminal settlement follow the admitted decision.
Operator-created tasks retain the existing CLI execution tuple and semantic
mirror eligibility; other tasks retain their creator-derived context and
effective policy. Admission does not enable interactive clarification or an
approval delivery channel.

## Skill lifecycle guide

See [Skill lifecycle](skill-lifecycle.md) for new instruction skills from
uncovered completed root tasks, frozen no-skill baselines, reviewed executable
imports, publication gates and recovery. Completed turns are not verified task
success, and local acceptance is not evidence of learning. Uncovered-task
recording stops at the 4096-experience threshold; this is not a hard cap on
managed-skill experiences. When the evolution scheduler and skill lifecycle
are enabled, each evolution tick removes at most 128 unreferenced terminal
experiences older than `runtime.retention.cold_days` in the evolution config.
Open tasks, task pins, parent-task lineage, and references from retained
patterns (including history) and proposals remain protected. Unreadable
evidence defers the sweep before deletion; incomplete tasks require terminal
recovery and are never aged out solely because they were idle.

Publication and rollback refresh the compatibility projection after commit;
`CommittedRepairRequired` leaves the binding live for recovery to repair.
Recovery resets the disabled marker to the binding's enabled state. First
publication refuses different unmanaged content. Linux and other non-macOS
platforms use native atomic directory exchange where supported and otherwise
a recoverable two-rename fallback. On macOS an existing projection is
exchanged in place; an unsupported exchange leaves that projection in place
and reports `CommittedRepairRequired`. See
[compatibility projection](skill-lifecycle.md#compatibility-projection).
Legacy executables are marked `ExecutableNeedsReview` and need operator
re-import to run managed. Managed native execution clears
the environment down to an allowlist and joins process cleanup; deliberate
`setsid` escape requires docker runtime containment today. See the
[upgrade actions](migration-unreleased.md) before adopting managed execution.

## Per-model levels and parameters

`[model_settings."<canonical catalog ID>"]` stores an optional `level`
(`low`, `medium`, `high`) and explicit declared parameters. Route entries can
set their own level and parameters, above the model settings. Durable changes
are validated and written through PMM transactions; invalid values are refused
before writing. See [model levels and selection commands](model-catalog.md#saving-a-model-level)
for examples, precedence, session-only chat choices and rollback.

Model entries also accept positive integer `context_window` and
`reserved_output_tokens` keys. The reserve requires a window in the same entry
and must be smaller. These keys are TOML-only and are refused under
`[[model_routes]]`. Lookup first tries `<canonical provider>/<selected model>`
(or the trimmed provider string when there is no catalog identity), then the
catalog row ID. Exact tagged keys take precedence over a shared row-ID window.
For a local model absent from the catalog:

```toml
[model_settings."ollama/my-local-model:latest"]
context_window = 32768
```

Window-only entries need no catalog row; entries with levels or parameters keep
strict validation.
Explicit agent compaction wins over model settings, followed by deprecated
router window metadata, catalog limits and the existing fallback. Legacy
`router.models[].max_context/reserved_output_tokens` remain readable with a
migration warning once per process.

Provider-reported context overflow triggers at most three recovery passes per
turn. Recovery preserves the current request and retries only when the restored
history is smaller. If recovery makes no progress, reaches the pass limit, or
the TUI's system instructions plus current request cannot fit, the turn stops
with a context-capacity message. Shorten the request or select a model with a
larger context window; the live request is never silently truncated. Channel
replies use a dedicated capacity notice and preserve provider diagnostics in
the logs. In terminal chat, compaction saves the completed conversation; the
pending request is added once when its turn commits.

## Release catalog lifecycle

`prx models catalog status` shows the embedded revision, digest and lifecycle
counts. Startup and doctor warn about deprecated, retired and absent model
references without rewriting stored selections. New retired selections are
refused. `prx models migrate-retired` previews published replacements;
`--yes` applies through PMM with normal validation, confirmation and history.
See [catalog lifecycle and migration](model-catalog.md#release-catalog-lifecycle)
for replacement conflicts, credential ownership and binary rollback.

`prx doctor` reports a hosted decision backend whose configured
`[decision_engine] latency_budget_ms` is below the catalog recommendation. The
report never changes the configured ceiling.

### Brave credential intake

Run `prx config brave-key --from-stdin` to inspect the current revision without
reading stdin. Then pipe the key to the same command (below `Full`, add
`--confirm-high-risk REVISION`; use `--dry-run` to only inspect). The confirmed transaction accepts at most 16 KiB,
validates the credential, and stores it through the existing secret encryption
policy. The key is never a CLI argument or part of plan output. A stale revision
is refused before stdin is consumed. Replacing or clearing it uses the same
managed configuration history and secret rules as other credentials.

### Managed script process containment

`[runtime] managed_cgroup_root = "/sys/fs/cgroup/prx-skills"` optionally selects
an operator-delegated Linux cgroup v2 subtree for managed native skill scripts.
PRX creates a unique child cgroup, joins it before exec, and writes `cgroup.kill`
on success, timeout, cancellation or abort. Normal completion waits up to five
seconds for the empty cgroup directory to be removed. Nested cgroups are disabled.
An unavailable root, missing kill interface, invalid filesystem or unsupported
platform refuses the script before execution. The setting is unset by default.

On macOS, or without this setting, cleanup uses process groups: a descendant
that calls `setsid` can escape. This is not a filesystem sandbox, nor protection
against a same-UID process explicitly migrating itself through a writable cgroup
hierarchy. Use OS/container access controls for hostile code. See the
[Linux cgroup v2 contract](https://docs.kernel.org/admin-guide/cgroup-v2.html).
The setting applies to lifecycle-managed native scripts; it does not claim to
change generic shell or Docker-container cleanup. Unset it to restore the
previous process-group behavior.

The Linux containment regression requires an empty, delegated cgroup v2 root:

```sh
PRX_TEST_CGROUP_ROOT=/sys/fs/cgroup/prx-test cargo test --lib setsid_descendant_is_killed_and_the_managed_group_is_removed -- --ignored
```

It starts a descendant in a new session, verifies its cgroup membership, kills the
managed group, joins the shell, and checks removal. This test is opt-in because an
ordinary developer shell does not necessarily own a delegated cgroup.

### Relative configuration directories and managed container cleanup

`--config-dir`, `OPENPRX_CONFIG_DIR` and `OPENPRX_WORKSPACE` are anchored to the
process working directory before subsystems derive paths. A relative directory
need not exist yet. Evolution analysis and other workspace paths therefore do
not append the configuration directory a second time.

Docker shell calls carry a fresh ownership label. After normal completion,
cancellation or timeout, PRX force-removes matching owned containers and checks
that none remain, within a ten-second cleanup deadline. A daemon failure or
unconfirmed removal is reported as a cleanup failure, never successful joined
cleanup. This supplements host process-group termination. Abrupt host/runtime
shutdown and an unreachable container daemon cannot provide synchronous cleanup
confirmation. Native macOS still has no cgroup boundary: use the Docker runtime
for managed scripts that can detach with `setsid`; a native process group alone
cannot contain them. Linux native containment requires the explicitly delegated
`managed_cgroup_root` described above.

Dropping an in-flight Docker call schedules bounded removal under the turn's
cleanup owner, so the turn cannot acknowledge cleanup before that task settles.
If work and terminal cleanup both fail, the error chain retains the original
work failure as well as the unconfirmed-cleanup marker.

## Advisory decision engine

`[decision_engine]` is default-off. It does not own prompt recall or the tool
surface. See the
[decision engine reference](decision-engine.md) for modes, telemetry and cache cost.

```toml
[decision_engine]
enabled = false
mode = "pre"                 # pre | post | both
prompt_budget_tokens = 300   # 50–2000
candidates = 5               # 1–20
timeout_ms = 1500            # 100–30000
telemetry_cap = 1000         # 0–100000; 0 opens no store
observe_queue = 64           # 1–1024; overflow drops and counts
latency_budget_ms = 500      # 50–5000; extra latency one turn may spend
token_ratio_limit = 0.35     # finite, > 0; extra tokens as a ratio of baseline
max_candidates = 12          # 1–32; candidates and mentions a turn considers
```

| Key | Default | Contract |
| --- | --- | --- |
| `enabled` | `false` | Disable to stop all advisory work; restart to apply |
| `mode` | `"pre"` | `pre`, `post`, or `both`; disabled status is `off` |
| `prompt_budget_tokens` | `300` | 50–2000 tokens in the system prompt brief |
| `candidates` | `5` | 1–20 candidates in the brief |
| `timeout_ms` | `1500` | 100–30000 ms; failed analysis yields no brief |
| `telemetry_cap` | `1000` | 0–100000 FIFO outcomes; zero opens no store |
| `observe_queue` | `64` | 1–1024 pending outcomes; overflow drops and counts |
| `latency_budget_ms` | `500` | 50–5000 ms of extra latency per turn; also the ceiling for the backend transport timeout. Applies whether or not the engine is enabled |
| `token_ratio_limit` | `0.35` | Finite number greater than 0: extra tokens as a ratio of the turn's baseline tokens |
| `max_candidates` | `12` | 1–32 candidates and mentions a turn considers |
| `backend` | absent | Optional `[decision_engine.backend]` table; absent means `kind = "auto"` with `remote_enabled = false` |

When `token_ratio_limit` is set to a value other than `0.35`, a provider send whose
answer estimate exceeds the turn's remaining decision slice is refused. With the default
value, the same send proceeds and logs a warning. A decision-accounting settlement
failure always refuses the send, whatever the ratio.

`[decision_engine.backend]` keys are `kind` (`auto`, `builtin`,
`compatible_http`, `typesafe`, `openrouter`), `remote_enabled`, `endpoint`,
`model`, `pinned_snapshot`, `credential_ref`, `timeout_ms` (default 250),
`max_request_bytes` (65536), `max_response_bytes` (262144) and
`circuit_breaker` (`failure_threshold` 5, `cooldown_secs` 60). An explicit empty
backend table selects the same defaults. Decision state leaves the machine only
with `remote_enabled = true`. A `[causal_tree]` table is refused at load; the
three turn limits above replace its former limits. Roll back by setting
`enabled = false` and restarting; retained telemetry stays in the workspace.

### Native tool working directory and Full autonomy

`runtime.workdir` optionally selects an absolute, existing directory for the shell,
and native file tools. `prx chat --workdir /absolute/task` overrides
it before chat startup (every chat mode, including `--message`); invalid CLI paths fail with exit 2, invalid configuration
paths with exit 1. The CLI canonicalizes the directory. The default remains the
workspace directory. Changes require restart and setting or changing the directory
is classified as a privilege widening. Remove the key to restore the default.
Process workers inherit the effective root through the signed parent configuration
binding. They restore it after loading disk configuration and before authenticating
the effective snapshot; a worker cannot replace or discard that signed root.
The security workspace, memory ACL and audit/experiment roots do not move.
`runtime.project_id` optionally pins an explicit project identifier (`proj-...` or `[A-Za-z0-9._:-]`), overriding automatic project resolution from the `.git` common directory or `.prx-project-id` marker; `PRX_PROJECT_ID` overrides it per process.
Docker also requires the directory to satisfy `runtime.docker.allowed_workspace_roots`.

At effective Full autonomy the shell inherits the parent environment except known provider credentials, worker secrets,
`MINIMAX_OAUTH_*` and `OPENPRX_*`. This environment hygiene is not a security boundary:
a Full shell can read local configuration. Native file tools may access paths outside
the workspace and forbidden paths; parent traversal (`..`) remains refused. Private
owner filesystems and memory ACL checks retain their own rules. Supervised and ReadOnly
resolve relative native file requests and shell path arguments against the selected
working root. All forbidden-path and workspace-only limits are evaluated on that
resolved path; ReadOnly still refuses mutations. Configured roots are canonicalized
at load, just like CLI roots, so a symlink alias is checked against its real directory.
With `workspace_only = true`, a root outside the security workspace
refuses every relative native file request and every shell path argument containing
`/`. With `workspace_only = false`, a root outside the workspace under a configured
forbidden prefix such as `/home`, `/tmp` or `/var` still refuses those paths; the
workspace ancestor exemption applies only inside the security workspace.
A child's effective level cannot exceed its manifest or the current service level.
Direct tool calls without runtime authority keep the Supervised behavior.
Docker continues to use the shell environment allowlist at every level. Native Full
ignores that allowlist for admission, but invalid entries are still rejected.

### Named-agent rf admission limits

Each `[agents.<name>.limits]` may set `max_concurrent_turns` (1–1024) and
`max_cost_per_day_cents` (1–1,000,000,000). Both are unset by default.
The limits gate new rf-targeted turns across the agent's sessions; child runs
consume no concurrency slot but their usage counts toward the root agent's
UTC daily spend. A running turn is allowed to finish. The agent PUT route
replaces these settings with the rest of its managed configuration.
See [the rf contract](rf-contract/capability-tokens.md#agent-admission-limits-agent_limits_v1)
for readback, refusal and retry semantics.

The rf gateway's approve-and-continue wait is `approval_wait_secs`: set it in
`[agent]` for Main or `[agents.<name>]` for a named agent. It defaults to 600
seconds and accepts 1–86400. Waiting pauses that turn's idle detector; other
turns retain their own idle windows. Console approval expiry remains four
minutes. See [the rf live-frame and approval contract](rf-contract/capability-tokens.md#live-frames-and-run-approvals-b2).

## Session messaging

`[agent.messaging] inbound = true` controls Main. Each
`[agents.<name>.messaging] inbound = true` controls that agent. Both default to
true. Messages are user data; an approval-looking body grants no permission.
Addresses use the full SPIFFE ID in `instance` when initialized; duplicate
peer UUIDs across trust domains and the local UUID are refused.
An idle receiver starts a turn at its own level and budget; a busy receiver
queues it. After eight automatic hops, delivery continues without starting a
turn. The chain bound stops loops between honest instances; peers can be revoked.

For cross-machine messaging, initialize each instance, exchange its printed
SPIFFE ID and full certificate fingerprint, and add each side explicitly:

```sh
prx a2a init
prx a2a peer add peer_a --spiffe spiffe://prx.local/prx/00000000-0000-4000-8000-000000000001 --fingerprint <64-lowercase-hex> --address example.com:16832 --owner <local-receiving-owner>
prx a2a peer list
prx a2a peer remove peer_a
```

Set `a2a.messaging_enabled = true` and the listener bind, then run the daemon or
gateway. Identity files live under the workspace's `a2a/`: directory mode 0700,
private files 0600. Wider permissions are refused. Unix mode enforcement does
not apply on Windows. Keys are separate from memory exports and backups.

Use `prx a2a init --prepare-rotate` to stage a new certificate/key and print
its fingerprint while the current identity remains active. Add that fingerprint
on the other instance using the existing peer name, then run `prx a2a init
--rotate` to activate the staged identity atomically. It keeps the persisted
UUID and SPIFFE ID. Remove the old pin with `a2a peer remove <name>
--fingerprint <old-fingerprint>`. A peer accepts at most two fingerprints during
overlap. Removal and rotation close connections and cancel outstanding client
requests; interrupted deliveries retry. Activation deletes retired key/cert
files and stale temporary files; the staged pair is kept until activation.
TLS sessions are never resumed. Certificates expire after five years.
`a2a init` displays the local expiry; `a2a peer list` obtains each remote expiry
through authenticated TLS and reports when a peer is unreachable or refused.

The outbox persists retries for up to 24 hours, below the seven-day replay
window. Authentication, authorization, malformed-chain and oversized-message
refusals are permanent. Network failures, client rotation/cancellation, 408, 429 and server failures retry with
jitter and `Retry-After`, independently for each peer. Malformed messages
return 400 `field_invalid`; 422 is reserved for chain cycles. Pin tokens are
opaque authenticated ciphertext and disclose no workspace path or owner.
A receiver pin is refreshed before each attempt;
recipient incarnation changes fail rather than redirect old data. To roll back,
disable messaging and restart the gateway; retain the outbox and identity files.
There are no remote-tree permission caps. Queue/body storage bounds remain.

Mailbox children derive their tool allowlist from current configuration. Console
roots receive child approval requests in their owner-scoped approval inbox and
review them through the root session endpoint; the wait remains four minutes.
An rf root uses its connected live surface and configured wait. Without a live
approval surface the call is denied with `no_approval_surface`.

Mailbox authorization refusals keep the public `mailbox_unauthorized` error and
emit a typed, content-free `reason` at WARN. Reasons identify missing caller
receipts, owner/instance/agent mismatches, unknown receivers, disabled inbound
messaging, missing peers and scope-binding failures; no message, token or key
is logged. Local targets default to the authenticated sender's owner. Remote
targets use the full SPIFFE ID and session; the receiving owner is learned
from its authenticated pins response. Typed routing refusals include
`peer_unknown`, `peer_not_allowed`, `owner_mismatch`, and `remote_not_enabled`;
a peer that cannot be reached returns `peer_unavailable` or `peer_unreachable`
with a `reason` field naming the transport failure (no address). A failed
delivery attempt logs `A2A outbound attempt failed` at WARN with `reason`,
`os_code`, the peer `spiffe_id` and `address`, `message_id` and `attempts`; a
message still undelivered 24 hours after it was created logs
`A2A outbound message expired undelivered` once.

Fresh `prx init` starts with no paired bearer. A serialized empty
`gateway.paired_tokens = []` does not block pairing. `prx token issue --out ...`
explicitly installs a bearer and records its hash in this list; the gateway
then reports pairing ACTIVE and accepts that bearer instead of offering a new
one-time pairing code. Keep and use the issued file; do not remove valid
paired credentials just to request a second pairing. A token added to or
removed from `gateway.paired_tokens` takes effect on the running gateway after
the config reload, with no restart needed. After removing a token, check that
the reload succeeded: an invalid field anywhere in the file blocks the whole
reload, and the token stays valid until a reload succeeds.

For mTLS messaging, run `prx a2a init`, then `prx a2a bind 127.0.0.1:16832`.
Initialization prints the terminal-chat owner alongside the public SPIFFE identity
and fingerprint. `prx a2a peer add` requires an explicit `--owner`: this is the
**local receiving owner** whose sessions this peer may message. Use the local
owner on each instance, even when the instances have different default owners.
Restart running daemons and chats after A2A setup or listener/identity changes.
Peer grants and revocations are also rechecked during live delivery.

`prx config autonomy supervised` selects Supervised through the shared
configuration transaction; `readonly` and `full` are also accepted. An increase
prints the revision required by `--confirm-high-risk`. Restart running sessions
to apply it. `prx config agents new NAME --provider kimi-code --model k3`
creates a named role; apply the printed high-risk revision if required.
For a peer, `--owner` is the LOCAL owner allowed to send to and receive from that
peer; the remote destination owner is learned from the receiver's pins response.
