# PRX 0.9 release notes

PRX 0.9 ends the development stage and is the first beta. It is a fresh-install
release: there is no upgrade path, no downgrade path and no legacy-data
migration. The complete list of changes is in the [changelog](../CHANGELOG.md).

## Highlights

### Context engine

- Provider requests are built from one unified turn context with a hard budget
  preflight, tool-round admission, and a keep-progress trim: the newest tool
  round of the current turn survives lossy trims and the overflow retry.
- Compaction reports its token figures on the provider view.
- See [unified turn context](unified-turn-context.md).

### Agents and delegation

- Named agents carry their own credential, autonomy level, tools and
  conversation partition; children of a bridge turn serve the bound agent
  (`serving_agent`).
- Delegate runs have a live registry row under their run id and show as running
  inside their caller; `/msg` accepts a child's run id.
- Recursive delegation is on by default. Full autonomy has no permission limits.
- Agent profile and prompt text that carries a credential is refused with
  `400 field_invalid`.

### Scheduled work (cron and Xin)

- Xin runs on an event-driven dispatcher; goals are dependency graphs with
  `prx xin goals|steps|runs` and API routes.
- A Xin task records `origin_provider` and `origin_model`; the model order is
  explicit, named agent, recorded origin, default. A manual run of a running
  task reports `running`.
- Cron one-shots are deleted after their run, agent jobs run through
  `cron run`, a scheduled result is delivered back to the creating conversation
  and addressed to the creating session's agent.
- See [scheduled work](scheduled-work.md).

### Memory and erase

- A history erase returns its receipt once the rows are deleted; index clean-up
  continues in the background (`index_cleanup: "background"`).
- Message retention logs every pass and a final `backlog drained` line and sizes
  its batches adaptively.
- `memory_forget` removes autosave copies of the forgotten value.
- Inbound user messages are masked before they are stored and in the live
  history of later requests.

### Providers and liveness

- A provider call that sends only keep-alives and no content is ended after
  `provider_stall_secs` (120 s by default) and retried.
- Rate limits and overloads are waited out with visible notices; total waiting
  on one call is bounded by `reliability.provider_wait_max_secs` (600 s by
  default) and each single wait stays capped by `provider_stall_secs`.
- Tool calls have no default total deadline; a running call is never ended by
  time alone.
- See [providers](providers.md).

### rf bridge integration

- Conversations, progress, in-turn approvals and two-way attachments run over
  the bridge channel; agent management stays on the gateway HTTP API.
- Bridge task ids are unique per turn (`<turn>.<tool>-<n>`,
  `<turn>.progress-<uuid>`); scheduled results arrive as unsolicited turns when
  the host declares `bridge_unsolicited_turn_v1`.
- See the [bridge contract](rf-contract/bridge.md).

### CLI and configuration

- Management commands apply without `--yes`; `--dry-run` prints the plan and
  writes nothing.
- The default `[webhook] bind` is `127.0.0.1:16899`.
- The `gateway` tool's `restart` inside a chat or session-worker process sends
  no signal to the process itself; `/rewind` and `/apply` ask for no approval at
  Full.

## 0.9.x updates through 0.9.27

- **Recursive Self-Improvement (RSI) & Tensvode Joint Protocol Alignment (`0.9.27`)**:
  - **Repeatable Builds & Unified Lesson/Ledger Domains (`PRX-01`, `PRX-05`)**: Aligned `terminal-tui` feature gates so `--no-default-features` builds and tests cleanly; introduced a single-source-of-truth evolution domain taxonomy (`canonicalize_evolution_domain`, `expand_domain_aliases`, `map_evolution_domain_to_negative`) so `auto_distill_hook`, `runtime_prompt`, `auto_distill`, and `s8_sandbox_loop` reliably write and recall `"coding"` / `"runtime"` / `"global"` lessons and `S8CodeProposal` negatives across restarts while isolating unrelated and expired entries.
  - **Full Failure Criteria, Identity-Paired Baselines & Fail-Closed Promotion (`PRX-02`, `PRX-03`, `PRX-04`)**: `autopilot` forwards the complete failing case set, immutable suite manifest, timeouts, and `expected_substring` assertions to S8; benchmark baselines pair strictly by `(case_id, case_digest)` with legacy positional arrays, empty suites, and flat `0/N` snapshots blocked from passing; S8 separates `DraftOnly` / `FastCheckStaged` / `RegressionVerified` / `Promotable` with parent-vs-candidate dual-worktree digests and independent holdout requirements.
  - **Causal Recovery Attribution, Honest Gain Metrics & Hidden Skill Assertions (`PRX-06`, `PRX-07`, `PRX-08`, `PRX-09`)**: `auto_distill_hook` records structured redacted error classes, effective parameter diffs, recovery evidence, and injected `[lesson:<id>]` attribution; `pipeline` / `replay` / `calibration` decouple selection estimates from empirically measured gain and preserve frozen L1 baselines; skill evaluation adds non-leaking hidden business assertions and task-family split isolation; `autopilot` adds versioned `G0 -> G1` repair-strategy handoff with approval expiry, active-load receipts, and rollback/disable safety.
  - **Tensvode J1 Identity Lock & J2 Trajectory Export (`PRX-10`, `PRX-11`)**: Added explicit Tensvode endpoint resolution (`api_url` > `PRX_TENSVODE_BASE_URL` > `TENSVODE_BASE_URL` > `:18080/v1`, supporting `:8080` and `:18080`), J1 model/SHA/Tier0 verification (`src/providers/tensvode.rs`) separating `Liveness` from `FormalEval`, and `j2_export` (`prx-trajectory-v1` JSONL + frozen SHA-256 manifest) aligned 1:1 with `tv-train ingest`.
- **Built for Privacy — Complete Sylvode Open-Source Family**: First-class built-in `tensvode` provider (`http://127.0.0.1:18080/v1`, unauthenticated locally, streaming + native tools) pairing OpenPRX with its sister pure-Rust inference and training engine [Tensvode](https://github.com/sylvode/tensvode) (`tv` / `tv-train`), alongside the wider [Sylvode](https://sylvode.org) privacy stack: [Ramflux](https://github.com/ramfluxhq/ramflux) (E2EE messaging), [Sylvode](https://github.com/openprx/sylvode) (projects, governance & agent tasking), [Fluxpeer](https://github.com/fluxpeer/fluxpeer) (WireGuard-compatible split-tunnel private mesh), [PRX-SD](https://github.com/openprx/prx-sd), [PRX-WAF](https://github.com/openprx/prx-waf), and [Fenfa](https://github.com/openprx/fenfa).
- **Resilient Guarded Streaming & Provider Recovery (`0.9.26`)**: Guarded streaming turns (`prx chat`, `prx chat --message`, tool-call loops) automatically discard unpersisted partial buffers and perform bounded exponential-backoff retries on transient mid-stream I/O timeouts, HTTP body decode/truncation errors (`status = None`), and truncated SSE frames while refusing unsafe replay once visible text has been relayed on unguarded streams. Buffered provider paths (including subagent workers) also treat `error decoding response body` and `unexpected eof` as retryable.
- **Autonomous Engineering & Multi-Process Planning (`0.9.15`–`0.9.24`)**:
  - `task_plan` gains DAG `depends_on` validation with cycle detection, `action="next"` ready-step selection, verbatim `verify_cmd`, per-worker isolated plan IDs (`plan_worker-<run_id>.json`), and paused-by-default `promote_to_xin` (`auto_run = false`).
  - Added pure-Rust `code_outline`, lock-free read-only `git_inspect` (`--no-optional-locks` + `--` revision separator), multi-language `build_diagnostics` with deduplicated root errors, `file_edit` bounded-Levenshtein closest-match hints, and `shell` 30/70 head+tail oversized output preservation.
- **Online Self-Evolution (`auto-distill` & `evolution autopilot`)**: Post-turn automatic lesson/negative-ledger distillation (redact-before-truncate, canonical deduplication, scheduled-card preamble stripping) coupled with `evolution autopilot` periodic ticks and passing-baseline pinning against regressions.
- **Ramflux E2EE Group Collaboration (`0.9.20`–`0.9.25`)**: Added `group.peers` roster injection and `reply.text.mentions` handling, plus eliminated conversation-sticky `reply_to` echo/leakage across group turns (verified 5/5 in joint dual-bot `JOINT-BOT-GROUP-01` runs).
- **Toolchain & Build Hygiene**: Synchronized MSRV and CI/Docker pins to Rust `1.100.1`, hardened BuildKit `Dockerfile` cache mounts, fixed `install.ps1` onboarding guidance (`prx init --interactive`), and made `rust_toolchain_sync_gate.sh` portable across macOS Bash 3.2 and Bash 5.x.

## Breaking changes

The changelog marks each of these as BREAKING. Install fresh; no migration is
offered.

- The legacy decision plane and `[causal_tree]` are gone; the decision engine
  gives advice only and is off by default.
- The git-specific shell rules and the `git_operations` tool are removed.
- The Xin store is schema version 4 with no migration; an older store fails with
  `xin_store_schema_outdated`.
- Worker relaunch is removed; the session-worker transport secret is strict;
  the runtime key moved to `<ws>/self/runtime/runtime.key`.
- `allow_recursive_delegation` and the recursive depth keys are removed.
- The Matrix channel is removed, and so is the router's reply escalation.
- `proxy.scope = "environment"` is inactive and the previous general scope value
  is no longer accepted; PRX no longer writes the process environment.
- The approval resume route
  `POST /api/sessions/{id}/approvals/{decision_id}/resume` is removed.
- Tool calls no longer end by time alone (MCP, `http_request`, `web_search`,
  `web_fetch`, nodes and skill commands have no default total deadline).
- The ramflux channel no longer refuses input for capacity (`queue_full` is
  retired).
- Command hooks read the `PRX_HOOK_*` variables; the `ZERO_HOOK_*` variables are
  gone.
- `web_fetch` and `http_request` connect only to the checked address.
- Skill discovery answers `400 unsupported_source` for unsupported sources.

## Known limits

- The Postgres backend is deferred; SQLite is the supported backend.
- Third-party IM channels are out of scope of 0.9.
- `workspace_dir` over the rf bridge is not in 0.9.
- A process that deliberately leaves its session (`setsid`) is out of reach of
  the child kill.
- A non-TUI build keeps the raw user text in the live history of the running
  process.
- Index clean-up after a large history erase runs in the background at roughly
  80-130 rows/s.

## Benchmark

Terminal-Bench score: to be added with the promotion.
