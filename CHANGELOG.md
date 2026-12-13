# OpenPRX Release Notes

Chronological record of user-visible enhancements, architectural changes, and security fixes across OpenPRX releases (following Semantic Versioning `MAJOR.MINOR.PATCH`).

## [Unreleased]

## [0.9.23] - 2026-12-13

### Fixed

- **Stage D Auto-Distillation & Autopilot Convergence (`R22-DISTILL-F1`, `R22-DISTILL-F2`, `R22-DISTILL-O1`, `R22-EVO-O1`)**:
  - Redacted secrets **before** truncating tool error snippets and distillation fields (`src/agent/turn_engine/{state,auto_distill_hook}.rs`) so secrets straddling truncation boundaries never leave partial prefixes on disk.
  - Sourced turn-end distillation task fingerprints from un-enriched `CanonicalHistory` user messages (plus injected context preamble stripping for non-chat callers), guaranteeing idempotent deduplication of lessons and negative-result entries across reruns.
  - Recorded exact within-turn repeated failure counts (`attempts_count >= 2`) via `record_negative_result_with_count` so a single turn with repeated failures immediately surfaces as recurring in `autopilot-tick`.
  - Pinned automatic `autopilot-tick` baseline resolution strictly to previously accepted passing reports (`gate_passed == true`) so regressed snapshots never mask ongoing regressions on subsequent ticks.

## [0.9.22] - 2026-12-13

### Added

- **Hands-Free Turn-End Auto-Distillation (`src/agent/turn_engine/auto_distill_hook.rs`)**:
  - Tracked bounded in-turn tool failures and recoveries in `TurnState` and wired fail-open `maybe_distill_turn_outcome` at turn completion so failure-then-recovery turns automatically distill secret-redacted, deduplicated Unified Operational Lessons and `NegativeResultLedger` entries (and repeated unrecovered failures record negative entries) with zero overhead on clean turns.
- **Daemon Evolution Autopilot Tick (`src/self_system/evolution/autopilot.rs`, `src/daemon/mod.rs`, `src/evolution_cli.rs`)**:
  - Added `run_autopilot_tick` and `prx evolution autopilot-tick` scanning recurring `NegativeResultLedger` clusters, running holdout `benchmark-gate` suites (explicit or `default_suite.json`), optionally staging isolated-worktree `s8-loop` PR proposals on regressions (`--use-model --repo`), and persisting `autopilot_last.json` (`0600`) + `autopilot_history.jsonl` (`0600`).
  - Wired fail-open autopilot tick invocation into `run_evolution_scheduler_worker` after scheduled evolution runs.

## [0.9.21] - 2026-12-13

### Fixed

- **Pytest Bare-Assert & Repeated Summary Deduplication (`R20-DIAG-N1`, `src/tools/build_diagnostics.rs`)**:
  - Tracked pytest `___ <test> ___` failure section headers and `E   <detail>` lines so bare `path.py:line: AssertionError` frames attach both test name and assertion detail, deduplicated repeated `-ra` `FAILED` summary lines, and preserved separation across distinct parametrized cases (`test[1]` vs `test[2]`) in the same file.
- **Ramflux Roster Prompt Escaping & Group Surface Backstop (`R20` F1/F2, `src/channels/ramflux/{roster,outbound}.rs`)**:
  - JSON-escaped `principal_id` and `kind` alongside `display_name` in `format_group_roster_prompt` for defense-in-depth at the host-trust boundary, and defaulted `send_surface`'s group fallback backstop `is_final` to `false` when unset.
- **Mid-Turn Aging Serialized-Size Non-Growth Guard (`src/agent/turn_engine/mid_turn_aging.rs`)**:
  - Verified the final re-serialized JSON envelope shrinks strictly below the original message byte length before committing native `tool` message aging.

## [0.9.20] - 2026-12-13

### Added

- **Ramflux Group Peer Roster & Reply Mentions (`PRX-58` / `cas-pin/f63c577c56cd`, `src/channels/ramflux/`)**:
  - Negotiated `bridge_group_roster_v1` and `bridge_reply_mentions_v1` capabilities during `bridge.hello` with reset on reconnect/clear.
  - Added paginated `group.peers` client (`src/channels/ramflux/roster.rs`, `limit` clamped `1..=32`, short 60 s bounded cache, `-32602` permanent non-retry vs `-32603` retryable, defensive `display_name` sanitization as untrusted data-only context, invalidated on member join/leave and erasure).
  - Wired optional `mentions` on group `reply.text` with per-turn cumulative 8-mention cap across chunks (omitted on DM or when capability absent), non-terminal `-32602` single retry without `mentions` so turns never hang open, and group `reply.surface` suppression falling back to `reply.text`.

### Fixed

- **R19 Edge-Case Convergence (`R19-PLAN-N1`, `R19-GATE-N2`, `R19-DIAG-N3..N5`, `R19-AGING-N6..N7`)**:
  - `src/tools/task_plan.rs`: Explicitly reject `set` plans with `> 32` steps without truncating or modifying any existing plan; aligned `parallel_batch.max_workers` description with schema bounds (`1..=8`).
  - `scripts/ci/installer_contract_gate.sh`: Strip single- and double-quoted shell string literals before checking for post-command `--mount=` flags, eliminating false positives on quoted strings while preserving all negative controls.
  - `src/tools/build_diagnostics.rs`: Seek and read the trailing `2 MiB` window on oversized log files with explicit `input_truncated`, `input_window` (`full`/`tail`), `input_bytes_total`, and `input_bytes_read` fields; added Go `vet:` prefix recognition and pytest traceback+summary failure deduplication.
  - `src/agent/turn_engine/mid_turn_aging.rs`: Preserved trailing non-ref error snippets alongside verbatim `[document_ingest_ref]` blocks and kept native `tool_call_id` JSON envelopes valid when `content` is a non-string JSON value.

## [0.9.19] - 2026-12-13

### Added

- **Long-Run Mid-Turn Context Aging, Structured Build Diagnostics & `verify_cmd` Guard (`src/agent/turn_engine/`, `src/tools/build_diagnostics.rs`)**:
  - Added `mid_turn_aging::age_stale_tool_results` to progressively fold older oversized tool outputs (`> 1.5 KiB`) once accumulated tool history exceeds `48 KiB`, preserving recent messages, native `tool_call_id` envelopes, `[document_ingest_ref]` blocks, and tail errors.
  - Added pure-Rust read-only parallel-safe `build_diagnostics` tool (`cargo_json`, `rustc`, `tsc`, `pytest`, `go`, `auto`) registered in `default_tools` (`10 -> 11`), `STATIC_PUBLIC_TOOL_NAMES` (`68 -> 69`), `READ_ONLY_TOOLS`, and Plan mode.
  - Wired executed `shell` command tracking in `turn_engine` to verify `task_plan` `Done` steps' `verify_cmd` execution evidence before premature turn completion.
- **Durable `xin` Plan Bridge & Parallel DAG Fan-Out (`src/xin/plan_bridge.rs`, `src/tools/task_plan.rs`)**:
  - Added idempotent `promote_plan_to_xin` and `sync_plan_from_xin` bridging in-session `task_plan` DAGs to durable SQLite `xin` goals/steps across restarts (`action = "promote_to_xin" | "sync_from_xin"`).
  - Added `task_plan(action = "parallel_batch")` producing ready-to-call `sessions_spawn(action = "spawn_batch", mode = "process", ...)` payloads for independent dependency-satisfied DAG steps.
- **S8 Isolated-Worktree Dev Loop, Auto-Distillation & Holdout Benchmark Gate (`src/self_system/evolution/{s8_sandbox_loop,auto_distill}.rs`, `src/evolution_cli.rs`)**:
  - Added `run_s8_sandbox_loop` + `prx evolution s8-loop`: multi-round RAII detached git-worktree patch-apply -> real `verify_cmd` execution -> error-tail feedback -> `NegativeResultLedger` logging -> verified `CodeProposalRecord` staging with live repository left untouched.
  - Added `distill_turn_outcome` (`prx evolution distill`) for secret-redacted automatic distillation into Unified Operational Lessons and `NegativeResultLedger`, plus `run_benchmark_gate` (`prx evolution benchmark-gate`) for isolated quantitative holdout non-regression gating.

### Fixed

- **Hardened `task_plan` DAG & `verify_cmd` Validation (`R18-DAG-N2`, `R18-PLAN-N1`, `src/tools/task_plan.rs`)**:
  - Rejected `depends_on` lists exceeding 16 entries explicitly without silent truncation, preserving any existing plan untouched.
  - Restricted `verify_cmd` clearing strictly to exact empty string `""`, rejecting non-empty whitespace-only strings (`"\t\n"`, `"   "`) on both `set` and `update` while preserving valid commands with internal whitespace/newlines verbatim.
- **Dockerfile Comment-Line Continuation Handling (`R18-GATE-N3`, `scripts/ci/installer_contract_gate.sh`)**:
  - Preserved `in_run` state across standalone `#` comment lines inside backslash-continued `RUN` instructions in `check_dockerfile_mounts` with negative and positive regression fixtures.

## [0.9.18] - 2026-12-13

### Added

- **In-Session Autonomous DAG Planning (`src/tools/task_plan.rs`)**:
  - Added optional `depends_on` step prerequisites with unique-ID, unknown-target, and cycle validation on `set`, plus `action = "next"` returning dependency-satisfied ready steps and progress counts.
- **Bounded Fuzzy Typo Recovery in `file_edit` (`R17-EDIT-O1`, `src/tools/file_edit.rs`)**:
  - Added bounded Levenshtein line-similarity scoring (`>= 65%` floor) to `closest_match_hint` so single-character typos (`price / 11` vs `price / 10`) locate exact `L<start>-L<end>` lines while unrelated strings still emit no misleading hint.

### Fixed

- **Raw Control-Character Validation on `verify_cmd` (`R17-PLAN-N1`, `src/tools/task_plan.rs`)**:
  - Validated raw `verify_cmd` strings for disallowed control characters (`\r`, `\x0b`, `\x0c`, `\0`, etc.) before trimming on both `set` and `update`, preserving internal whitespace, tabs, and newlines verbatim.
- **Case-Insensitive & Indented Dockerfile `RUN --mount` Gate (`R17-GATE-N2`, `scripts/ci/installer_contract_gate.sh`)**:
  - Matched `^[[:space:]]*[Rr][Uu][Nn][[:space:]]` in `check_dockerfile_mounts` with negative controls for lowercase `run` and indented `  RUN` plus a valid indented lowercase positive control.

## [0.9.17] - 2026-12-13

### Added

- **1-Turn Autonomous `file_edit` Mismatch Recovery (`src/tools/file_edit.rs`)**:
  - When `old_string` fails to match verbatim, `file_edit` now computes the closest normalized-whitespace line window and returns an actionable `L<start>-L<end>` + `file_read(start_line, end_line, with_line_numbers=true)` hint instead of forcing full-file re-reads.
- **Automatic Subagent `task_plan` Isolation (`R16-QA-ISO-01`, `src/tools/task_plan.rs`, `src/session_worker/runner/run.rs`)**:
  - Added `TaskPlanTool::with_default_plan_id` and wired spawned session workers to default to `worker-<run_id>` so background/QA subagents never overwrite the parent workspace's `active_plan.json` when omitting `plan_id`.

### Fixed

- **Strict Read-Only & Unambiguous `git_inspect` (`R16-GIT-N1`, `R16-GIT-N2`, `src/tools/git_inspect.rs`)**:
  - Passed `--no-optional-locks` to every `git_inspect` invocation so `status` never refreshes or mutates `.git/index`.
  - Appended `--` after the revision on `show`, `diff`, and `log` even without a path filter so repositories containing a file named `HEAD` never fail with `ambiguous argument 'HEAD'`.
- **Command-Fidelity `task_plan` `verify_cmd` (`R16-PLAN-N3`, `src/tools/task_plan.rs`)**:
  - Preserved internal whitespace and newlines verbatim in `verify_cmd` via dedicated `validate_verify_cmd` validation (supporting both `set` and `update`).
- **Dockerfile Same-Line `--mount` Gate (`R16-OBS-GATE-01`, `scripts/ci/installer_contract_gate.sh`)**:
  - Upgraded the Dockerfile `RUN` mount checker to tokenize every word on `RUN` lines (catching same-line `RUN cmd && --mount=...`) and added an inline negative-control fixture.
- **Rust `1.100.1` Cargo Layout & Full CI Convergence**:
  - Updated `doctor` `is_cargo_build_dir` and `shell_parity_working_root` binary lookup to handle Cargo `1.100.1`'s `target/<profile>/build/<pkg>/<hash>/out/` artifact layout, and synced `default_tools_contract_names_descriptions_and_schemas` (`10` core tools) and `for_child_fingerprint_encoding_is_unchanged`.

## [0.9.16] - 2026-12-13

### Added

- **Native Structural Code Outline Tool (`src/tools/code_outline.rs`)**:
  - Added pure-Rust, read-only, parallel-safe `code_outline` to extract declarations (`fn`, `struct`, `enum`, `trait`, `impl`, `mod`, `class`, `interface`, `def`, `func`, `type`) with exact 1-based line numbers across Rust, TypeScript/JavaScript, Python, Go, and C-style files while skipping `.git`, `target`, and `node_modules`.
- **Hardened Read-Only Git Inspection Tool (`src/tools/git_inspect.rs`)**:
  - Added parallel-safe `git_inspect` (`status`, `diff`, `log`, `show`, `branch`) built on `crate::security::git_launch::git_command` with stripped environment, neutralized repository hooks, `DIFF_SAFETY_ARGS`, bounded 32 KiB output, timeout + `kill_on_drop`, and flag-injection guards (`--` path separation).
- **Multi-Plan Concurrent Worker Isolation (`src/tools/task_plan.rs`)**:
  - Added optional `plan_id` (sanitized slug isolating concurrent subagent/session plans under `<workspace>/self/plans/plan_<slug>.json`), `action = "list"`, and optional per-step `verify_cmd` rendering in checkpoints.

### Fixed

- **Native Tool-Calling Loop & Identical-Call Thrash Guard (`src/agent/turn_engine/tool_round.rs`, `state.rs`)**:
  - Delivered `repeated_hint` into native `tool_calls` results (previously only appended in XML/prompt mode) and added consecutive identical `(tool_name, args)` thrash detection (`>= 3` repeats) to break unproductive autonomous loops early.
- **Head + Tail Preservation for Oversized `shell` Outputs (`src/agent/tool_result_recording.rs`)**:
  - Preserved a 30/70 head+tail split for oversized `shell` outputs (`max_inline_chars >= 512`) so compiler errors, stack traces, and `FAILED` test summaries at the tail remain immediately visible alongside the `[document_ingest_ref]` anchor.
- **R15 Packaging & Toolchain Gate Convergence (`R15-W5-D1..D4`)**:
  - Moved Dockerfile BuildKit `--mount=type=cache,...` flags directly onto the `RUN` instruction (`Dockerfile:23-26`) and added a static Dockerfile `--mount` ordering assertion to `scripts/ci/installer_contract_gate.sh` (`R15-W5-D1`).
  - Updated `install.ps1` next-step guidance from removed `prx onboard --interactive` to `prx init --interactive` with an installer contract assertion (`R15-W5-D2`).
  - Synchronized `docs/one-click-bootstrap.md` with current `Cargo.toml` and latest GitHub Release `v0.9.6` (`R15-W5-D3`).
  - Replaced bash-4-only `mapfile` in `scripts/ci/rust_toolchain_sync_gate.sh` with a portable `while IFS= read -r` loop verified on both stock macOS Bash 3.2 and Homebrew Bash 5 (`R15-W5-D4`).

## [0.9.15] - 2026-12-13

### Added

- **Native Codebase Analysis Tools (`src/tools/code_search.rs`, `src/tools/find_files.rs`)**:
  - Added pure-Rust, read-only, parallel-schedulable `code_search` (regex/literal search with file glob filters, context lines, and automatic `.git`/`target`/`node_modules` skipping) and `find_files` (recursive glob/substring file discovery with depth caps) to `default_tools_with_runtime`, `all_tools`, `READ_ONLY_TOOLS`, and Plan mode.
- **Surgical Coding Upgrades (`src/tools/file_read/reader.rs`, `src/tools/file_edit.rs`)**:
  - Added `start_line`, `end_line`, and `with_line_numbers` slicing to `file_read` for low-token targeted file inspection.
  - Added atomic all-or-nothing batched multi-edit support (`edits: [{old_string, new_string, replace_all}]`) to `file_edit` inside `mutate_file_atomic_cas`.
- **Persistent Autonomous Decomposition & Long-Running Execution (`src/tools/task_plan.rs`, `src/agent/turn_engine/`, `src/agent/runtime_prompt.rs`)**:
  - Added first-class `task_plan` tool persisting ordered, verifiable plans (`<workspace>/self/plans/active_plan.json`) across context compactions (`overflow.rs` + `runtime_prompt.rs`) with a bounded anti-premature-stop continuation guard in `turn_engine/reply.rs` and stronger multi-step engineering discipline in `OrchestrationSection`.
- **Higher Parallel Read/Analysis Throughput (`src/config/schema/agent.rs`)**:
  - Raised default `[agent] read_only_tool_concurrency_window` from `2` to `8` (including delegated and spawned task workers).

### Fixed

- **Harbor Isolated `TMPDIR` Propagation (`R14-HARBOR-01`)**:
  - Explicitly created and passed a private `0700` `TMPDIR` inside `invoke_prx` in `scripts/bench/harbor/rsi_l1_to_l4_harbor_eval.py` (with regression test coverage) so L1 config staging succeeds under strict write sandboxes.
- **Strict-Delta Test Clippy Compliance**:
  - Replaced three direct `[0]` slice accesses in `lessons.rs`, `replay.rs`, and `rsi_e2e_tests.rs` tests with `.first().expect(...)` to satisfy `clippy::indexing_slicing` in CI strict delta gates.

### Changed

- **Rust Toolchain & MSRV Synchronization (`1.100.1`)**:
  - Updated pinned Rust toolchain, MSRV (`Cargo.toml`), Docker builder image (`rust:1.100.1-slim` pinned by OCI digest), GitHub Actions workflows, `install.sh`, CI contract gates, and contributor/bootstrap documentation from `1.99.0` to `1.100.1`.

## [0.9.14] - 2026-12-13

### Added

- **Unified Operational Lesson Layer (`src/self_system/evolution/lessons.rs`)**:
  - Persists deduplicated, outcome-scored operational lessons (`<workspace>/self/evolve/lessons.json`) with Laplace-smoothed effectiveness scoring, automatic retirement of stale or consistently failing rules, canonical runtime system prompt injection (`src/agent/runtime_prompt.rs`), L3/S8 proposer context injection, and `prx evolution lessons {list,add,feedback,context}` CLI commands.
- **Negative-Result Ledger (`src/self_system/evolution/negative_ledger.rs`)**:
  - Persists rejected, rolled-back, QA-failed, dry-run-failed, and replay-diverged hypotheses (`<workspace>/self/evolve/negative_results.jsonl`) with automatic capture from L3 `qa_gate` rejections and S8 dry-run failures, automatic proposer prompt injection to avoid repeating dead ends, and `prx evolution negatives {list,add}` CLI commands.
- **Offline Transcript Replay Evaluator (`src/self_system/evolution/replay.rs`)**:
  - Replays recorded multi-turn transcripts against baseline vs. candidate (deterministic `--candidate-transcript` or live `--use-model`) without executing external side effects: matching tool calls are answered from recorded tool stubs, divergent tool calls are flagged and blocked, and reports are persisted under `<workspace>/self/evolve/replays/` via `prx evolution replay` / `prx evolution replays`.

## [0.9.13] - 2026-12-13

### Added

- **L3 Multi-File & Local Stdio MCP Tool Bundle Synthesis (`src/skills/lifecycle/l3_bundles.rs`)**:
  - Extended `prx skills lifecycle synthesize-executable --kind <script|multi-file|mcp>` to synthesize SL11-reviewed multi-file bundles (shared POSIX helper library `scripts/lib/common.sh`, primary & verification entrypoints, and `references/schema.json`) and stdlib-only local stdio JSON-RPC 2.0 MCP tool server bundles (`scripts/<tool>_mcp.sh`, `mcp/server.py`, `mcp/manifest.json`) with static Python/shell safety guards, `python3 -m py_compile`, per-entrypoint `--self-test`, and real piped JSON-RPC 2.0 `initialize`/`tools/list`/`tools/call` QA handshake verification.
- **S8 Controlled Source-Code PR Proposal Engine (`src/self_system/evolution/code_proposals.rs`)**:
  - Added `prx evolution propose-code`, `prx evolution proposals`, and `prx evolution show-proposal` to draft, in-memory dry-run verify, and stage human-reviewable source-code patch proposals (`proposal.json`, `candidate.patch`, `PR_DRAFT.md`) under `<workspace>/self/evolve/proposals/` without mutating the live repository.
- **Controlled RSI Operations Guide (`docs/rsi-evolution-guide.md`)**:
  - Added `shadow` and `auto` configuration templates and CLI workflows covering L1 calibration, L2 lifecycle ticks, L3 `script`/`multi-file`/`mcp` synthesis, and S8 source-code proposals.

### Fixed

- **OpenRouter `EvolutionModel` Attempt Accounting & Transport Binding (`src/providers/openrouter/client.rs`)**:
  - Wired `OpenRouterProvider` through `attempt_accounting::send_json` and implemented `accounting_targets` / `supports_attempt_accounting`, enabling live `EvolutionModel` calls (L2/L3/S8) on OpenRouter without failing with `"evolution provider has no transport binding"`.

### Removed

- **L4 TCB Kernel Freeze Restrictions (`src/self_system/tcb.rs`, `prx evolution tcb`)**:
  - Removed L4 TCB seal checks, `prx evolution tcb` subcommands, and TCB path-exclusion gates across L1 calibration, L2 pipeline trigger, L3 skill synthesis, and S8 source-code proposals in accordance with PRX's unrestricted-by-default autonomy policy.

## [0.9.12] - 2026-12-13

### Fixed

- **POSIX Shell-Quoted Stale-Marker Reset Guidance (`R12-INIT-01`)**:
  - Unified `prx init` active-workspace redirection notices and stale-marker recovery errors (`src/runtime/init_cli.rs`) onto a single `format_default_workspace_reset_command` / `shell_quoted_path` helper so reset commands copy-paste cleanly even when `HOME` contains spaces or shell metacharacters, backed by a whitespace-`HOME` end-to-end test in `tests/init_cli.rs`.
- **Harbor Live Evaluation Relative `--repo-root` & `--prx-bin` Resolution (`R12-HARBOR-01`)**:
  - Normalized `--prx-bin` and `--repo-root` to absolute paths via `.resolve()` before spawning isolated-`cwd` subprocesses in `scripts/bench/harbor/rsi_l1_to_l4_harbor_eval.py`, ensuring documented relative invocations (`--prx-bin ./target/release/prx --repo-root .`) behave identically to absolute paths, backed by a relative-path unit regression test.

## [0.9.11] - 2026-12-13

### Added

- **Built-In `tensvode` (`tv`) Local OpenAI-Compatible Provider**:
  - Registered `tensvode` (alias `tv`, default endpoint `http://127.0.0.1:18080/v1`) across provider aliases, factory, catalog metadata, unauthenticated live `/v1/models` discovery, `prx init` Tier 5 local runtime wizard & loopback port detection across all 15 CLI locales, Gateway `/api/providers/local/probe`, Web Console provider catalog & quick-connect, and provider documentation.

### Fixed

- **Complete `prx init` Active-Workspace Marker Guard & Stale-Marker Recovery (`W6-R11-01`, `W2-R11-N1`)**:
  - Extended `--activate` active-workspace marker gating to `prx init --channels-only` (`run_channels_repair_wizard_with_activation` / `maybe_persist_workspace_selection`) so explicit `--dir` / `--config-dir` invocations across all `init` modes leave `~/.openprx/active_workspace.toml` untouched unless `--activate` is passed.
  - Added canonicalized path comparison for non-default `active_workspace.toml` resolution, a direct stderr notice during bare `prx init` redirections, and actionable marker-reset guidance (`prx init --dir ~/.openprx --force --activate`) when a stale marker target fails initialization.
- **L3 Synthesis RAII Worktree Cleanup & L4 TCB Binary Seal Binding (`R11` Convergence)**:
  - Replaced branch-specific L3 worktree cleanup with an RAII `WorktreeCleanupGuard` (`Drop` scope-guard disarmed only after Stage 4 QA gate acceptance) so early `?` I/O or `xin/coord` errors never leak worktree directories (`W4-R11-N1`), and logged explicit warnings across all `FrozenSuite` store-install `Ok(false)` branches (`W4-R11-N2`).
  - Required a readable current executable SHA-256 digest when freezing an L4 TCB seal (`freeze_tcb` fails closed if `binary_sha256` cannot be computed, `I-4` / `OBS-W3-R5`), enforced active L4 TCB workspace seals before zero-candidate early exits in `EvolutionPipeline::run_for_layer` (`W3-OBS-01`), and hardened JSON parsing + L3 CLI assertions in `rsi_l1_to_l4_harbor_eval.py`.

## [0.9.10] - 2026-12-11

### Fixed

- **Isolated `prx init --dir` Active-Workspace Marker Guard (`W4-DEF-01`)**:
  - Stopped standard and `--interactive` `prx init --dir <DIR>` / `--config-dir <DIR>` runs from unconditionally overwriting `~/.openprx/active_workspace.toml` unless `--activate` is explicitly passed (bare default-dir initialization and `--dir ~/.openprx --activate` clear existing markers), and added a `tracing::warn` diagnostic whenever a bare command resolves through a non-default `active_workspace.toml`.
- **L4 TCB Circuit-Breaker CLI Diagnostics & Defensive Hardening (`R10` Convergence)**:
  - Updated `prx evolution calibrate` and `prx evolution trigger` to report L4 TCB kernel seal violations (`l4_tcb_integrity_violation`) and `prx evolution tcb verify` / `--rotate` remediation accurately on stderr/stdout instead of suggesting `autonomy = "full"` (`W4 OBS-1`).
  - Added rejection-path worktree cleanup (`OBS-W3-R1`) and suite bootstrap/registration warning logs (`OBS-W3-R2`) in L3 synthesis, char-safe prefix slicing (`OBS-W3-R4`), a 1 MiB bounded size limit when reading `freeze_seal.json` (`OBS-W3-R5` read cap), explicit `qa_gate_rejected` refusal on conflicting verdicts against already-`accepted` tasks (`OBS-W2-R10-2`), automatic clearing of stale `'uncertain'` `qa_verdict` display posture upon recovery/re-delivery (`OBS-W2-R10-3`), and live `MissingSkill` experience seeding + `executables_published >= 1` assertions in `rsi_l1_to_l4_harbor_eval.py --prx-bin` (`OBS-W6-1`).

## [0.9.9] - 2026-12-11

### Added

- **Native Controlled Recursive Self-Improvement (`RSI` L1–L4 Architecture)**:
  - **L1 Parameter & Routing Adaptation**: Calibrated router quality tiers, structural code-marker intent detection, normalized token cost scoring, UCB1 cold-start exploration, and online Contextual Bandit weight tuning with durable intent-scoped weight persistence; added LCB causal decision-plane threshold calibration routed exclusively through `CAUSAL_POLICY_WRITERS` (`CausalConfigService` + `ConfigTransactions`).
  - **L2 Skill Consolidation, FrozenSuite Bootstrap & Daemon Evaluation Loop**: Wired `LedgerAnalyzerDataSource`, empirical gate metrics, diff severity scoring, and learning fitness; added automatic experience consolidation, draft auto-review, regression rollback, deterministic 6-case `FrozenSuite` synthesis (`prx skills lifecycle bootstrap-suite` + workspace suite sync), and automatic `Evaluating -> Evaluated -> Gate -> Publish` progression in the daemon scheduler.
  - **L3 Controlled `MissingSkill` Executable Bundle Synthesis**: Added `synthesize_executable_skill_for_pattern` (`prx skills lifecycle synthesize-executable`) driving serialized 1-slot `xin/coord` worktree synthesis (`prx-rsi-l3-synthesis` / `rsi_l3_worktree`), deterministic SL11 executable bundle review, independent `real_runtime` Stage 4 `qa_gate` verification (`sh -n` + `--self-test` under `ShellProcessAdapter` + post-run digest immutability check), and `Auto`-mode executable publication with `FrozenSuite` registration.
  - **L4 Immutable TCB Kernel Hash Freeze & Circuit-Breaker**: Added `prx evolution tcb status|freeze|verify` sealing security policy, config mutation, skill lifecycle, `xin/coord`, and TCB source trees alongside the running binary and workspace hooks (`tcb_seal.json`), failing closed across L1 calibration and L3 synthesis immediately upon unauthorized modification.
  - **End-to-End RSI & Harbor Verification Suites**: Added in-process 5-stage L1–L4 Rust E2E integration tests (`self_system::evolution::rsi_e2e_tests`) and standalone + live-binary Harbor evaluation harness (`scripts/bench/harbor/rsi_l1_to_l4_harbor_eval.py`).

### Changed

- Unified all internal runtime scope and security metadata markers under `_prx_*` / `prx_*` prefixes across tools, gateway, hooks, and tests.

### Fixed

- **Project Task Coordination `R9` Residual Convergence (`W2-R9-N1` & Hygiene Hardening)**:
  - Bumped `lease_epoch` when `record_runtime_event_idempotent` transitions an `uncertain` execution outcome into `pending_verification` (aligning with `report_task_outcome`) and guarded `record_dev_delivery` / `evaluate_qa_gate` against bypassing unresolved `pending_verification` holds.
  - Preserved existing `qa_verdict` display posture on `qa_evaluate` gate rejections (`OBS-R9-01`), bounded automatic notice delivery sweep retries on unresolvable recipients (`OBS-W3-02`), added `TEST_FAIL` output-marker symmetry (`OBS-W3-03`), bounded binary header sniffing in `dep_precheck` to 512 bytes (`S4`), and aligned `deps.rs` monotonic readiness documentation (`S1`).

## [0.9.8] - 2026-12-11

### Fixed

- **Project Task Coordination Lifecycle, Blocker Taxonomy & Dependency Precheck Hardening (`PRX-REQ-AUTO-01` R8 Convergence)**:
  - Made DAG dependency readiness monotonic across `task_complete -> task_deliver -> task_ack -> qa_evaluate` for tasks without mandatory `qa_mode_required` gates while preserving strict `accepted` gating whenever `qa_mode_required` is configured.
  - Added terminal-state (`accepted` / `cancelled`) and `current_run_id` mismatch fences across `task_deliver`, `task_execute_record`, `task_ack`, and `qa_evaluate`, persisted and inherited `verification_mode` across `task_complete` / `task_deliver` / `qa_evaluate`, and routed `uncertain` delivery/outcome reports to `pending_verification`.
  - Expanded `BlockerClass` and `classify_task_outcome_with_class` to cover `permission_or_scope`, `human_decision`, `missing_dep`, and capability/scope aliases symmetrically across `blocker_class`, `error_code`, and output markers, with explicit `matched_by` / `fallback_used` provenance and strict validation of unknown `blocker_class` values.
  - Exposed `include_all` on `coord_poll_notices`, surfaced both `pending` and `delivered` unacknowledged notices to read-only polls, and validated recipient session existence in `brain.db` before marking mailbox deliveries `delivered`.
  - Enabled `dep_precheck` to probe real executable binaries and scripts (`--version` / `-V` / `version`) as well as bare `PATH` tool names without reading >64 KiB binaries as text manifests, added a strict `cancelling_awaiting_exit` state guard to `task_finish_cancel_exit`, added automatic pre-migration `tasks.db` backups, and tightened terminal/epoch/priority state guards across `project_coord`.

## [0.9.7] - 2026-12-11

### Added

- **Deterministic Ordinary Project Task Coordination & Reliability (`PRX-REQ-AUTO-01`, `AUTO-01..AUTO-09`)**:
  - Extended `xin/tasks.db` (non-destructive `v5 -> v6` migration) and `project_coord` with DAG-validated persistent task dependencies (`task_register`, `task_reconcile`), `0`-execution gating on unmet dependencies, and deduplicated stage-ready coordination notifications (`xin_coord_notices` + `StageCompletionCoordinator`) that queue behind active turns without interruption (`0` busy interruptions, `0` wakeups when no approved follow-up is ready).
  - Added 4-stage monotonic result receipts (`executed -> delivered -> acknowledged -> accepted`) with `lease_epoch` CAS fencing, `pending_verification` crash-recovery gating, and idempotent scheduled-result recording (`record_runtime_event_idempotent`).
  - Added 6-class deterministic blocker classification (`real_failure`, `resource_wait`, `dependency_missing`, `not_executed` preserving shell `exit 75` `EX_TEMPFAIL`, `capability_unavailable`, `human_decision_required`), evidence-fingerprint-gated bounded retry (`0` retries without new evidence, max `1` retry with new evidence, 2nd failure -> `blocked`), named resource slot pools (`slot_configure` / `slot_status` / FIFO-within-priority fair queueing), approved local dependency precheck & RAII scratch preparation (`dep_precheck` / `dep_prepare_isolated`), anti-self-certification independent QA exit gates (`task_deliver` / `qa_evaluate`), and hard `project_pause` / `task_cancel` / `human_decision_gate` latches.
  - Added scheduling execution context capability diagnostics (`schedule_capability_diag`, task card `[Execution Context Capabilities]` headers, `cron` & `chat_schedule` `capabilities` actions, `"cron-chat"` health recognition, and `<workspace>/state/schedule-sources.json` single-active-schedule-source conflict guard with zero privilege expansion).

### Changed

- Completed clean-room modular rewrite across channels, providers, tools, memory, security/auth, runtime, integration tests, and CI workflows, and aligned dual `MIT OR Apache-2.0` copyright and attribution manifests (`LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, `README.md`).

### Security

- Upgraded `lettre` to `0.11.26` (`RUSTSEC-2026-0665`..`RUSTSEC-2026-0669`).

## [0.9.6] - 2026-12-09

### Added

- **Real-Time Instance Operational Awareness (`AwarenessHub`, TUI, Console, and Tool)**:
  - Added bounded in-memory `AwarenessHub` with zero-config loopback `0600` `awareness.token` capability authentication, `GET /api/awareness/snapshot`, `GET /api/awareness/ws` cursor-resumable live WebSocket delta streaming, and periodic baseline health refresh across long-lived streams.
  - Added TUI `/aware [on|off|status]` (immediately actionable during active turns without queueing), `Alt+A` awareness drawer, default-clean 0-row top chrome with optional `/aware on` live `INSTANCE` ribbon, and Console v2 `/overview` live WebSocket operational posture plus `Settings -> OS Permissions & Session Posture`.
  - Added passive read-only `instance_awareness` tool for scoped daemon, channel, flow, schedule, and provider status inspection.
- **Unified `/status` Runtime Command & Multi-Provider Model Routing UX**:
  - Added `/status` (including active-turn `local > /status`, localized headings, `--plain` parity, and inline child-focus `/status` rendering inside `Viewing #N agent` with explicit child and parent session identity) reporting session/project posture, model/route/context/token/cache/cost metrics, live instance status, and tasks/queue/MCP diagnostics.
  - Surfaced configured `[[model_routes]]` (`hint:<name>`) across `/model`, the `/model <prefix>` interactive selector, compact/wide TUI status bars, and `sessions_spawn(model="hint:<name>")`, and persisted served route provider/model identity consistently across per-round usage records and `prx chat --transcript`.
- **Workspace Organization, External Project Trust, and `/mcp` Diagnostics**:
  - Scaffolded canonical `projects/`, `docs/`, `artifacts/`, and `tmp/` workspace layout directories during `prx init` (preserving legacy files in place) and injected workspace organization guidance across main and worker system prompts.
  - Added external project Git-root discovery, interactive `[1] Trust / [2] Read-only / [3] Reject` startup confirmation (with safe non-interactive stop), `/project` trust lifecycle commands, and isolated per-project session indexing.
  - Added read-only `/mcp` status diagnostics across idle turns, active turns (`local > /mcp`), slash completion, and child-session scopes.

### Fixed

- Rooted `session-worker` shared tool configuration (`CronTool`, `XinTool`, `ProjectCoordTool`, `InstanceAwarenessTool`, and `DaemonMessageSendTool`) at the authenticated parent workspace so `prx daemon` naturally claims and executes worker-scheduled one-shot and recurring tasks.
- Fixed TUI multimodal `@file` and clipboard image wire serialization, `--continue` attachment resume, and bounded per-image token budgeting (`768` tokens/image) with draft preservation on text-only model refusal.
- Separated active vs. historical child tasks in the TUI (`Background tasks` active-only passive panel, `Ctrl+G` `Active`/`History` tabs, process-worker redacted log/result viewer, and cross-chat session scoping).
- Preserved Cron one-shot jobs when `delete_after_run=false`, allowed optional literal empty sibling IDs (`goal_id=""`, `step_id=""`) in published `xin` tool schemas, kept gateway `/health` readiness unaffected by passive idle Ramflux peer sockets, supported colons in Ramflux bridge `conversation_id`s, and added Sylvode OAuth `refresh_token` auto-renewal and `sv.control` hello handling.
- Added concurrency-safe task-lease Docker image reference counting in Terminal-Bench `DiskGuard`, split oversized Console TSX/TS modules under 950 lines, and updated `serde` / `serde_core` / `serde_derive` off yanked upstream releases.

## [0.9.5] - 2026-12-07

### Changed

- **Unified `/model` Reasoning Effort Picker in TUI**:
  - Merged reasoning effort selection directly into the `/model` slash popup (`Up`/`Down` selects the model, `Left`/`Right` cycles reasoning effort, `Enter` applies both together) and removed the redundant standalone `/effort` slash command and `Alt+T` / `F3` shortcut.
  - Aligned selectable effort levels 1-to-1 with each model's declared `parameters.reasoning_effort` levels in the release catalog (for example `low`, `medium`, `high`, `xhigh`, `max` on `openai-codex/gpt-6.2-sol`, and `none` through `max` on `openai/gpt-5.6`), sending exact `reasoning_effort` overrides and showing exact `effort:<level>` badges in the status bar.
  - Moved the Effort selector out of individual model rows into a dedicated high-contrast bottom footer bar inside the `/model` overlay (with a crisp divider, solid accent active pill, clear foreground inactive options, and narrow-terminal compact fallback).

### Security

- Upgraded `serde_json` from `1.0.151` to `1.0.157` to address `RUSTSEC-2026-0649` and `RUSTSEC-2026-0650`.

## [0.9.4] - 2026-12-07

### Added

- **Persistent Browser Live View & One-Click Human Takeover**:
  - Added native `src/browser_live/` persistent Chromium launcher (preserving cookies and logins across turns under `<workspace>/browser-profiles/<profile>`, with external `PRX_BROWSER_CDP_URL`, `PRX_BROWSER_PROFILE_DIR`, and `PRX_BROWSER_BIN` overrides for cloud VM deployments) and native `tokio-tungstenite` CDP screencast (`Page.startScreencast` + immediate ACK) and mouse/keyboard/navigation passthrough.
  - Added authenticated REST and WebSocket endpoints (`/api/browser/sessions`, `/{id}/takeover`, `/{id}/release`, `/{id}/navigate`, `/{id}/ws` using Bearer or same-origin cookie auth with zero query-string tokens, rejecting path traversal and non-`http(s)` navigation schemes).
  - Added native tools `browser_session_status` (read-only) and `browser_request_takeover` (for human-operated sign-in, 2FA, checkout, or verification in the visible UI, emitting AG-UI `browser.takeover_requested` / `browser.takeover_resolved` events and unblocking on release).
  - Added the Console v2 Live Browser right-drawer tab (`BrowserLiveDrawer.tsx`) with aspect-ratio-preserving `<canvas>` streaming, pointer coordinate mapping, AI-control stray-input guard, one-click Take Over / Hand Back to AI controls, header status indicator, and chat takeover banner.
- **Teach-a-Task Browser Action Recorder & Skill Synthesis**:
  - Added CDP `Runtime.evaluate` element inspection (`selector`, `label`, `input_type`) during recording, automatic sensitive-field detection (`type="password"`, OTP/credit-card/secret fields) with zero-plaintext redaction to `{{secret_input}}`, keystroke/scroll coalescing, and atomic `SKILL.md` synthesis & activation (`/api/browser/sessions/{id}/record/{start,stop,save}`, `GET/DELETE .../record`).
  - Added `BrowserRecorderPanel.tsx` in the Live Browser drawer with live recorded-steps timeline, secret-redacted badges, editable `SKILL.md` preview, and one-click save directly into `/skills`.
- **Guided App & OAuth Connectors Center (`/connectors`)**:
  - Added `ManagedChange` variants (`PutMcpServer`, `RemoveMcpServer`, `PutComposio`) and `/api/connectors` (`GET`, `PUT`, `DELETE` with `If-Match` revision guard, `SecretStore` `enc2:` encryption at rest, partial-update secret preservation, redaction-mask rejection, and live `POST /api/connectors/composio/accounts` probe).
  - Built a 14-app Guided Connectors catalog (`Composio OAuth Hub`, `GitHub`, `Slack`, `Notion`, `Linear`, `Google Workspace`, `Jira`, `Figma`, `Stripe`, `Sentry`, `PostgreSQL`, `SQLite`, `Filesystem`, `Brave Search`) plus custom `stdio`/`http` MCP server setup in `/connectors` (pinned in the Console sidebar).
- **Ramflux Group Multi-Bot Safety & A2UI Surface Projection**:
  - Added `[channels_config.ramflux].max_bot_hops` (default `4`, validated `>= 1`, synced `tests/fixtures/config-schema.json`), `sender.is_self` self-echo drop, and per-conversation consecutive `HeadlessAi` group hop limiting with automatic reset on any human post.
  - Added `render_ui` A2UI-to-`reply.surface` projection (`a2ui_surface.rs`) supporting all 8 A2UI kinds with complete `fallback_text`, concise human-readable `actions[].id`, safe `https://` domain filtering, and `surface_schema::validate` pre-validation.
- **Complete 15-Locale Internationalization**:
  - Expanded all 15 Console locales natively to `1,066` keys each (`+129` new browser live-view, recorder, and connectors keys) with 0 physical directional CSS classes, global neutral channel grouping, and verified RTL parity.
- **TUI Reasoning Effort & Reliable Clipboard Copy**:
  - Added `/effort` slash command (with `/level`, `/think`, and `/reasoning` aliases), `xhigh`/`max`/`default` support, one-key `Alt+T` / `F3` effort cycling, live `effort:<level>` status-bar indicator, and explicit switch feedback.
  - Fixed TUI transcript copy: `arboard` native clipboard primary with `pbcopy`/OS fallback and tmux-wrapped SSH-only OSC 52, exact Ratatui buffer word-wrap extraction, high-contrast `Modifier::REVERSED` selection highlight, persistent drag highlight with copy notices, and live `Alt+M` / `/mouse` native terminal selection toggle.

## [0.9.3] - 2026-12-06

### Added

- **Full AG-UI 24-Event Protocol & A2UI Declarative Generative UI**:
  - Completed canonical 24-event AG-UI coverage on `GET /api/sessions/{id}/stream?protocol=ag-ui` and `POST /api/ag-ui/run` (adding `MESSAGES_SNAPSHOT`, `ACTIVITY_SNAPSHOT` / `ACTIVITY_DELTA`, `CUSTOM`, `RAW`, and `RunAgentInput.tools` / `state`).
  - Added built-in read-only declarative UI tools `render_ui` (`form`, `choices`, `confirm`, `table`, `chart` [`bar`|`line`|`pie`], `metrics`, `progress`, `card`) and `ui_action` (strictly allowlisted frontend actions: `open_drawer`, `open_artifact`, `navigate`, `toast`, `set_draft`, `copy_text`, `set_detail_mode`).
  - Built native SolidJS 2.0 A2UI rendering engine (pure SVG charts, searchable/sortable CSV tables, interactive forms & choice cards with persisted submission state, collapsible `ActivityDock`, and live-only non-replaying client tool execution).
- **Web Console Conversation Experience**:
  - Added live turn-process SSE/history tracing (`/api/sessions/{id}/stream`, `/api/sessions/{id}/traces`), collapsible/zoomable execution timelines, specialized `shell` / `file_edit` diff / `file_read` cards, inline approval cards, `ContextMeter`, `TurnNavigator`, resizable conversation width, reasoning effort selector, configured-provider-only model filtering, and upgraded GFM Markdown rendering (tables, ordered lists, headings, code copy feedback).
- **External IM Integration Center & Multi-Agent Studio**:
  - Added structured external IM configuration API (`GET/PUT/DELETE /api/channels/config`) backed by `ManagedChange` atomic writes and `SecretStore` encryption-at-rest (zero plaintext secret exposure, `If-Match` concurrency, secret preservation on partial updates).
  - Rebuilt `/channels` into a 14-platform visual IM integration center (`lark`, `dingtalk`, `qq`, `telegram`, `discord`, `slack`, `whatsapp`, `webhook`, `mattermost`, `nextcloud_talk`, `email`, `irc`, `signal`, `imessage`) and upgraded `/agents` with `full` autonomy defaults, configured-provider model presets, one-click role templates, direct chat launch, and pinned sidebar navigation.
- **Form-Based Configuration Center (`/config`)**:
  - Added `ETag` concurrency header on `GET /api/config` and rebuilt `/config` with a 3-mode experience: beginner-friendly **Common Settings** (7 everyday sections with recommended badges, temperature presets, and plain-language option explanations), **All Advanced Settings** (all 57 sections / 505 schema-driven parameters with global instant search, single-select option explanations, and fixed/dynamic multi-select pickers), and **Raw TOML & Secrets**.
- **Complete 15-Locale Internationalization**:
  - Completed native translations across all 15 Console locales (`937` keys each, 0 physical directional CSS, verified Arabic RTL parity).

### Changed

- Semantically renamed all 46 `section_*.rs` source files across `src/` to responsibility-based module names.

### Fixed

- Fixed cold-start Console turn submission envelope workspace ID resolution (`config.workspace_id()`).
- Detached `recover_console_history` onto `tokio::spawn` so client HTTP disconnects during browser reload cannot drop an in-flight `CleanupTicket` unfinished and poison the runtime cleanup owner.
- Fixed live `ToolStarted` args emission, OpenAI Codex streaming usage accounting, and keyed message rendering preventing poll collapse.

## [0.9.1] - 2026-12-06

### Added

- **Web Console v2 Refactor (SolidJS 2.0, Phases W0-W5)**:
  - Full 16-page control plane, automation, and observability suite (`/sessions`, `/terminals`, `/channels`, `/runtime`, `/approvals`, `/xin`, `/schedules`, `/hooks`, `/decision-engine`, `/skills`, `/plugins`, `/mcp`, `/config`, `/changes`, `/cost`, `/logs`).
  - 15-language native internationalization (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`, `fr`, `de`, `pt-BR`, `ru`, `ar`, `hi`, `id`, `it`, `tr`) with compile-time `MessageKey` generation, 14 lazy-loaded Vite locale chunks, logical-CSS enforcement, `scripts/ci/console_i18n_gate.py`, and Arabic RTL desktop/mobile parity.
  - Unified 5-kind Discover Marketplace (`/market`) supporting `ui-plugin`, `skin`, `skill`, `wasm-plugin`, and `mcp-server`, backed by modular `/api/console/{diy,skins,ui-plugins,market}/*` routes and CSP-hardened `/console-assets/ui-plugins/{id}/{*path}` asset serving.
  - 4-layer Visual DIY & Skin Studio (`/diy`) with `@prx/ui-sdk` Tier A sandboxed `iframe` JSON-RPC bridge (`sandbox="allow-scripts allow-forms"`, zero token/cookie leakage), 8 declarative UI extension slots, isolated 1 MiB per-plugin KV storage, declarative `console.patch.toml` with backup/revert, live SSE reload events, and credential-free `.prxbundle.json` export/import.
- **Cross-OS System Permissions & GUI Session Architecture**:
  - Passive cross-OS permission diagnostics (`src/platform/permissions/` for macOS, Linux, and Windows) with static OS Settings URI whitelist, `prx permissions status [--json]` / `prx permissions open <target>`, non-blocking `prx doctor` summary, `os_permissions_status` read-only agent tool, and `GET /api/system/permissions`.
  - Upgraded `prx service install` templates with macOS `LimitLoadToSessionType=Aqua` + `ProcessType=Interactive` and Linux systemd `PassEnvironment` for GUI desktop session inheritance.
- **Project Identity, Memory Isolation & Session Lifecycle**:
  - Canonical `ProjectIdentity` registry with git worktree common-dir resolution, SQLite `memories` project isolation, lineage metadata, unspaced-script FTS, and relevance/deduplication/provenance recall ranking.
  - Exclusive `fs2`-locked atomic file CAS with SHA-256 conflict detection and bounded `.md` snapshot history; non-destructive Xin v5 migration and `project_coord` multi-controller coordination tool.
  - In-process `CronChatHost` for `prx chat`, durable SQLite `chat_schedule` recovery across restarts, native `chat_compact` tool, top-level `sessions_send`, and `--continue` project-scoped session isolation.
- **Native Sylvode Connector & Per-Server Custom PEM CA**:
  - Added `[webhook.sylvode]` native SSE client (`src/webhook/sylvode_stream.rs`) supporting Bot (`GET /api/v1/bot/events/stream`) and OAuth (`delegated_event.v2`) streams, durable `Last-Event-ID` cursor ring with deduplication, `sv.control` handling, `project.key` routing, and idempotent `actions/execute` writeback.
  - Added `mcp.servers.<name>.ca_cert_path` for per-server custom PEM CA bundles on private HTTPS MCP endpoints.

### Fixed

- Fixed TUI active-turn attach/detach, cross-OS clipboard copy, scroll routing, status-bar separation, `/model` active catalog entries, and hanging-indent wrapping for wide/CJK user prompts.
- Fixed `file_edit` experiment cleanup-owner propagation across `spawn_blocking` and isolated CAS locks outside workspace scratch directories.
- Defensive rejection of non-SSE HTTP 200 JSON auth error envelopes in the Sylvode SSE connector.

### Security

- Updated `wasmtime` and `wasmtime-wasi` to `50.0.4`, resolving `RUSTSEC-2026-0633` through `RUSTSEC-2026-0648`.

## [0.9.0] - 2026-12-04

### Removed

- External Codex CLI `auth.json` import (`[auth] codex_auth_json_auto_import`
  and `codex_auth_json_path`) is removed. Sign in to OpenAI Codex using
  compliant Sign in with ChatGPT loopback PKCE in `prx init --interactive` or
  `prx auth login --provider openai-codex`.
- The tool scheduler's shared-resource barriers are removed. Tool calls of
  different sessions run concurrently: a long `shell`, `delegate` or memory
  write in one session no longer makes another session's `shell`,
  `file_write`, `cron`, `memory_store`, `sessions_spawn` or similar call wait,
  and no call is refused after 60 seconds with "could not acquire
  shared-resource barrier". The `barrier_timeout` refusal cause is gone from
  `tool.call.refused` rows and the rf `tool_status` frame. Stateful calls of
  one model reply still run in the order the model issued them.
- BREAKING (operators): the git-specific rules of the shell path are removed.
  A command that runs git is an ordinary shell command at every autonomy
  level: below Full it is no longer refused, and operator cron and Xin jobs,
  xin system tasks and node `exec_shell` commands no longer get the hardened
  git environment (no forced `core.hooksPath`, `GIT_CONFIG_*` or
  `GIT_NO_LAZY_FETCH`). `prx doctor` no longer lists shell jobs stored without
  a recorded creator. PRX's own git invocations (skill installs, the chat diff
  view) keep their hardened launch.
- BREAKING (agents): the structured `git_operations` tool is removed. Agents
  run git through the `shell` tool. A
  configuration that still names `git_operations` (`tool_tiering`,
  `agents.<name>.allowed_tools`, scope-rule `tools_allow` / `tools_deny`)
  loads normally; the name matches nothing and is ignored.
- BREAKING (operators): the legacy decision plane is gone and no decision
  data is carried over. `decisions.db`, `self/causal_tree/.decision_key` and
  `self/child_authority/journal.db` are never opened; if any exists, one
  warning per process says it is ignored. To start clean, stop PRX and point
  it at a new workspace, or delete `<ws>/self/causal_tree/`,
  `<ws>/self/child_authority/` and `<ws>/memory/`. Keeping an old workspace is
  harmless, but interrupted turns and pending approvals from before the
  upgrade are not recovered or resumed. See
  [docs/decision-engine.md](docs/decision-engine.md#runtime-key-and-legacy-files).
- BREAKING (operators): a configuration that still contains a `[causal_tree]`
  table is refused at load as an unknown configuration path; nothing imports,
  warns about or strips it. Its three turn limits moved to `[decision_engine]`
  as `latency_budget_ms`, `token_ratio_limit` and `max_candidates`, with the
  same defaults (500, 0.35, 12) and bounds. When `[decision_engine.backend]`
  is absent, the backend default applies (the same one `prx init` writes).
- BREAKING (operators): restart recovery of interrupted turns needs a memory
  backend with a recovery repository (SQLite, or Lucid's local store) and
  recording on. On other backends a terminal is unrecorded and settled
  directly; it is not recovered after a restart.
- BREAKING (operators): `prx causal …` prints one deprecation line pointing at
  `prx decision-engine` and exits 0. Every `/api/causal/*` route answers 410
  with `{"error":"gone","see":"/api/decision-engine"}`. Use
  `prx decision-engine` and `/api/decision-engine/*`; the Console page is
  now **Intent analysis**, and the decision inspector page is removed.
- BREAKING (operators): the historical approval resume route
  `POST /api/sessions/{id}/approvals/{decision_id}/resume` is removed, along
  with the Console's "Run approved call" action. Approvals are run-keyed; an
  approved call is not re-executed from a saved snapshot.
- BREAKING (operators): worker relaunch is removed. A worker that ends is not
  relaunched from a recorded recipe; restart recovery handles absent workers.
- BREAKING (operators): the session-worker transport secret is strict.
  `SESSION_WORKER_SECRET` must be exactly 32 bytes; otherwise PRX uses one
  persisted 32-byte file (`OPENPRX_SESSION_WORKER_SECRET_PATH`, else
  `<config_dir>/keys/session_worker.secret`, mode 0600, owner-only). A
  missing, malformed, symlinked or widened secret refuses the launch; there
  is no process-local fallback key. Workers launched by an older build fail
  to start.
- BREAKING (operators): the runtime key moved to
  `<ws>/self/runtime/runtime.key`. The old `self/causal_tree/.decision_key`
  is not read; a new key is created at the new path.
- BREAKING (operators): `allow_recursive_delegation` and the recursive depth
  keys are removed (see Changed: recursive delegation is on by default).
- BREAKING (operators): with `[decision_engine] enabled = true` the engine
  gives advice only. Every turn opens the same way whatever the engine
  setting; the engine no longer selects Clarify, Refuse, RequestApproval,
  Retrieve, Discover or Execute, never changes the published tool surface
  and never refuses a request. Its analysis is charged to the turn's own
  budget and is skipped when the budget is too tight. The legacy selection
  pipeline (selector, scorer, rehearsal, exploration) is gone.
- BREAKING (operators): Full autonomy has no permission limits. Identity
  scope ACLs, forced explicit-grant approvals and child manifest tool
  membership no longer restrict a Full turn. Integrity checks, budgets,
  recursive money and spawn depth still apply. Supervised and ReadOnly are
  unchanged.
- BREAKING (operators): the Matrix channel and its vendored SDK were removed,
  including the `channel-matrix` feature and the `matrix-sdk` dependency.
  Existing `[channels_config.matrix]` sections are ignored with one warning at
  load; delete them from configuration. Values in a stale section are not kept after
  the next config save. Remove `channel.matrix` from `proxy.services` too; it is
  ignored with a warning and never routes traffic. Use ramflux for external
  messaging.
- BREAKING (operators): automix reply escalation was removed in 0.8.171.
  `[router.automix]` is ignored with one warning at load; remove this section
  from operator configuration. Turns return the serving model's reply without
  a premium continuation. Authenticated historical v1 replies remain readable.
- SkillForge (unused auto-integration pipeline); skill discovery moved to skills::discovery.
  Failed integrations already cleaned staging; successful integrations had no rollback.
- BREAKING (operators): the Xin store has a new schema (version 2) with no
  migration. Opening a `{workspace}/xin/tasks.db` written by an earlier build
  fails with `xin_store_schema_outdated: remove {path} and restart (no
  migration exists)`. Legacy-task adoption and the `xin.adopt_legacy_tasks`
  key are removed (a configured key loads with a warning); the stored
  `max_failures`, `target_completion_at`, step `sequence` and the `agent` task
  kind are gone, and the `xin` tool parameters `sequence` and
  `target_completion_at` and the `prx xin` flags `--sequence` and
  `--target-completion-at` with them.

### Fixed

- Ramflux bridge: the queued frames of an unsolicited turn are replayed only
  when the current `bridge.hello` lists `bridge_unsolicited_turn_v1`;
  otherwise they are dropped from the outbox with one warning per turn and
  the session record is kept.
- Ramflux bridge: denied approvals are tool results and the turn ends `done`
  with the model's reply, however many calls are denied; the model reads a
  distinct text for declined, expired and host-refused asks. No frame of a
  turn follows its terminal `turn.status` (a failed turn's notice is the
  terminal `error.message`, not a late `reply.text`). Every `tool.event`
  `started` gets one final event, `failed`/`cancelled` when the turn ends
  first. Each turn has its own `progress:<uuid>` task that ends with the turn,
  and progress events carry `tool_name` `tool_loop`. A refused first hello
  (`-32003`) closes the connection so the next one can handshake. The socket
  directories are created at mode `0700` by the mkdir itself, so concurrent
  instances no longer refuse a `0755` run directory. The hello answer adds
  `bridge_terminal_replay_v1`, `bridge_admission_dedupe_v1`,
  `bridge_client_ai_marker_v1`, `bridge_durable_approvals_v1` and
  `bridge_reply_replay_durable_v1`.
- Tool calls no longer fail because a store lock stays held. The configuration
  writer lock (`proxy_config`, `config.patch`, the configuration API and CLI)
  and the skills lifecycle store locks are waited for without a deadline, with
  one warning after five seconds and then at most one every thirty seconds.
  Start-up recovery, experience capture and background logs keep their short
  bound. A `proxy_config set` or `config.patch` that loses a race with another
  configuration writer is built again on the configuration that writer left
  and saved, so concurrent changes to different keys both land; the management
  API and CLI still answer a stale revision with a conflict.
- New workspace `state` and selected evolution/fitness `self` directories are
  created privately under group-writable umasks. Cost state directories must be
  owned by the effective uid, including when running as root; `sudo prx` on a
  user's workspace and uid-mismatched container mounts are refused. Existing
  writable state directories require an explicit `chmod 700 <workspace>/state`;
  ownership mismatches require `chown <euid> <workspace>/state` or running as owner.

- Engine-on Clarify degrades to a plain answer with no selected tools only when a legal Answer passed its gate; the control tools stay available, and abstention accounting is preserved.

- `prx agent`, `prx chat`, `prx go`, `prx doctor`, `prx status`, and other
  foreground commands default to `warn`-level tracing on stderr when
  `RUST_LOG` is unset, so `prx agent 'What is 2+2?'` prints only the reply
  on stdout. Those commands previously wrote tracing to stdout (except the
  few that already used stderr). `RUST_LOG` can raise or lower the level.
  Interactive `prx chat` writes the same filter to `chat.log`, so that file
  records WARN+ by default unless `RUST_LOG` raises it. `prx daemon`,
  `prx gateway`, and `prx channel start` keep `info` on their current
  destination. Durable audit records are unchanged.

- The ramflux channel honours the host-supplied `turn_id` on outbound frames
  and cancel, while retaining fresh internal run UUIDs.

- Terminal replay signatures preserve floating-point costs across JSON storage
  and reload in chat and agent mode. Both use the same memory store, with
  separate recovery scopes for `terminal:local-user` and `cli:local-user`.
  Unverifiable ingress records and terminals bound to a replaced decision store
  are quarantined with authenticated markers and diagnostics naming the stores
  and run. Inbound write failures name `brain.db` and suggest a recovery step.
  `chat.log` honours both `--config-dir` and `OPENPRX_CONFIG_DIR`.
  Recovery failures retain the run and store filenames in the chat reply and
  the full redacted error chain in `chat.log`. Unauthenticated quarantine
  markers warn once per marker per run with recovery guidance.
- A recurring Xin task paused while it ran is rescheduled as `pending` when
  the run commits, so it runs again once resumed instead of staying
  `completed` or `failed` until a manual run.
- `prx chat` keeps every earlier exchange on screen across a context switch or
  compaction and inserts a divider line at that point naming the kind, the
  trigger and the generation. The handoff note is shown as a readable
  `Context handoff` block instead of raw JSON. Each provider retry (network
  failures, rate limits with their `Retry-After` wait, server errors) shows one
  status line with the retry number, the class of the failure and the wait, and
  a move to the next provider or model shows the candidate tried next. `--plain`
  prints the divider and the network retry lines; other surfaces print what
  they printed before. What is sent to the model, what is stored and the retry
  policy are unchanged.
- A ramflux attachment cached by one message and carried again by a later
  message of the same conversation stays owned by the first message: deleting
  the first message removes the sealed cached bytes, and deleting the later
  message no longer removes them. In file mode the erase index entry is written
  before the cached file.
- A `proxy_config set` or `config.patch` that loses a race with another
  configuration writer reloads the configuration files before it applies its
  change again, so a process without a configuration file watcher (for example
  `prx chat`) no longer retries the same stale revision forever. A failed
  reload is returned as the error; the 50 ms pause between attempts is gone.
- `chat_profile_update` works on ramflux conversations: the encrypted scope
  implements the profile update and seals `purpose`, `notes` and `tags` with
  the account key, and reading the profile opens them again. Before, the tool
  failed on every encrypted conversation.
- An agent purge erases the agent's current rf account and every account it
  recorded, except one that another configured agent names now. The agent
  management write records the account the agent names before and after the
  write, and the purge removes those records once it completes. An account
  set by hand-editing the configuration file is recorded only at the next
  `PUT`. See [the agent purge](docs/rf-contract/capability-tokens.md#agent-purge-agent_memory_purge_v1).
- A ramflux erase-index row that names an unknown or missing table, or carries
  an unparseable value, is skipped, logged at `WARN` with its table label and
  row id only, and kept; the rest of its origin is erased and the origin
  completes. An account erase continues past an origin that fails, and an
  agent purge past an account that fails; `503 purge_pending` is answered
  only while an origin or account really failed.
- The system prompt is fitted to the request's final tool set. Sentences that
  name a tool or tell the model to use tools are removed or rewritten when
  `allowed_tools`, `agentic = false`, the context-window fit or request
  middleware leave the tool out, so the model is no longer told to call
  `shell`, `file_read` or `capability_search` when it cannot. With every named
  tool present the prompt is unchanged.
- A model configured with `native_tools = false` receives the tool surface as
  prompt text instead of an empty one, and its tool calls are no longer
  refused as not exposed.
- `prx cost` counts every provider send of a turn and its children, including
  tool rounds, not one request per settled turn. Tokens and cost are unchanged.
- A user-requested stop of a live child is recorded and listed as `cancelled`
  instead of `failed`, also after a restart; the `sessions_list` and
  `subagents` status filter accepts `cancelled`, and `failed` still lists them.
- A resent ramflux `inbound.message` (same account, conversation and
  `message_id`) is answered `{"ok":true,"duplicate":true}` at admission, also
  after a restart, instead of starting another turn.
- `prx chat` `/tools` prints a compact list, and system lines render in the
  default foreground.
- Discovered MCP tool aliases contain only `[A-Za-z0-9_-]` and at most 64
  characters, so every provider accepts them; a longer or colliding alias gets
  a hash suffix. Calls still send the original tool name.

### Added

- End-to-end invocation traceability and KV cache forwarding: `delegate` records
  full parent lineage (`parent_run_id`, `parent_session_key`,
  `parent_operation_id`) across delegate events and transcripts; MCP
  `mcp.request` logs correlate caller `(operation_id, run_id)` without modifying
  JSON-RPC wire payloads, and cumulative MCP usage counters persist to
  `<workspace_dir>/memory/mcp-usage.json` (mode `0600`, atomic replacement,
  symlink refusal with `O_NOFOLLOW | O_NONBLOCK`, 1 MiB read cap, fail-open);
  providers capture sanitized upstream `provider_response_id` and reasoning or
  cached token telemetry (including Gemini `cachedContentTokenCount` and
  `thoughtsTokenCount`) and forward a hashed `prompt_cache_key` (`prx-<32hex>`)
  on OpenAI and OpenRouter requests.
- Redesigned interactive `prx init --interactive` wizard with a centered
  animated terminal stage, zero-emoji layout, and guided OpenAI Codex loopback
  PKCE OAuth login (including paste-redirect fallback).
- Unified 5-theme terminal palette (`jade` default deep ink-emerald, `cyber`,
  `amber`, `crimson`, `mono`) shared by `prx init` and `prx chat`, with live
  switching (`t` in `prx init --interactive`, `/theme <name>` in `prx chat`),
  `PRX_THEME` / `PRX_CHAT_THEME` environment overrides, and persistence in
  `<state_dir>/state/theme`.
- Complete 15-locale CLI, `prx init`, and `prx chat` TUI internationalization
  (`ar`, `de`, `en`, `es`, `fr`, `hi`, `id`, `it`, `ja`, `ko`, `pt-BR`, `ru`,
  `tr`, `zh-CN`, `zh-TW`; 1,070 localized keys per locale) aligned with
  Ramflux, supporting `--lang <tag>`, `PRX_LANG`, persisted
  `<state_dir>/state/locale`, BCP 47 system locale detection, the live `l`
  locale picker in `prx init --interactive`, and `/lang` in `prx chat`.
- OS-aware 2026 local inference runtimes and loopback port detection: adds
  first-class local OpenAI-compatible runtime support for `sglang`,
  `docker-model-runner` (`dmr`, `docker`), `foundry-local` (`foundry`),
  `lemonade` (`lemonade-server`), `exo`, `omlx`, `vllm-mlx` (`vllm-metal`), and
  `mlx-lm` (`mlx`) alongside `ollama`, `lmstudio`, `llamacpp`, and `vllm`, with
  platform-prioritized wizard ordering (prioritizing Apple Silicon MLX runtimes
  on macOS) and fast 150 ms loopback port detection in `prx init --interactive`.
- Path-independent workspace identity (`<workspace_dir>/memory/workspace-id`,
  mode `0600`, `ws-<uuid>`): moving or copying a state directory preserves the
  same workspace identity, session continuation (`--continue`), and Main agent
  incarnation without creating a fresh incarnation. Pre-existing stores without
  a `workspace-id` file adopt their stored identity on first write-mode load,
  and mismatched values fail closed on startup cross-check.
- Broken installed skills now appear in `skills_list` and `prx skills list`
  with their parse error (`file`, `line`, `column`, `kind`) instead of
  vanishing, `skills_manage` adds deterministic backup-preserving `repair`
  (also `prx skills repair`) and atomic `edit` actions, and symlinked skill
  directories are followed in catalog metadata while symlinked manifest files
  remain refused.
- Per-tool turn-surface freshness checks (`TurnSurface`): modifying a skill or
  backend mid-turn refuses only the changed tools until the next turn
  republishes, instead of invalidating unrelated tools in the active turn.
  Same-turn process children omit changed skill-family tools with an INFO log
  rather than aborting.
- Ramflux bridge group conversations: unmentioned group posts
  (`chat.mentioned = false`) are stored as conversation context and answered
  `{"ok": true, "context": true}` without starting or interrupting a turn;
  group turns share one history per group
  (`channel:ramflux:<account_hash>:#group:<conversation_id>[:e<epoch>]`); and a
  mentioned `/new` advances the durable group epoch with no permission gate.
- Unified invocation traceability and observability: `call_id == operation_id`
  across tool scheduling, transcript records, and `skill.load.recorded` (with
  `workflow_lineage`); `ChildSessionRecord.parent_operation_id` links spawned
  children to the invoking tool call; payload-free `skill_usage` INFO logs
  track skill operations; and Ramflux bridge logs emit payload-free
  `conversation_id`, `message_id`, `turn_id`, and 12-hex account hashes.
- Context engine reliability and overflow recovery: recorded-IDs-first
  provenance resolution (`ProvenanceGap` split into `SearchBudget`,
  `PoolUnproven`, and `RecordedMismatch`) with resume reconciliation for
  answered turns; durable lossy fold (`context.compaction.folded`) preventing
  repeated overflow loops on relaunch; and SHA-256 digest-based scrubbing of
  forgotten identifier tokens (6+ chars containing a digit; documented scope
  limit) from handoff summaries, failing closed if the forget set is
  unreadable.
- Cross-process MCP binding parity: HMAC-sealed `McpProcessBinding` snapshots
  let `sessions_spawn mode="process"` workers preserve refreshed MCP state
  parity while retaining in-process ABA invalidation.
- Fullscreen TUI idle key repaint within one frame and isolation of raw stdout
  writes away from the fullscreen surface.
- Aligned dual MIT / Apache-2.0 licence texts, `NOTICE`, and `README.md`
  copyright and third-party dependency attribution records.

- The ramflux bridge can start an agent turn with no user message before
  it: a host that lists `bridge_unsolicited_turn_v1` in its `bridge.hello`
  gets the result of a scheduled run or Xin goal created in a bridge
  conversation (`deliver = "message"`), a cron `announce` delivery to a
  bridge instance, and a child's completion notice after its turn ended as
  an ordinary turn in that conversation: `started`, one final `reply.text`,
  `done`, with a fresh turn id, replayed from the outbox like any reply. Only
  a conversation prx has seen inbound traffic for on that account is used.
  The reply is appended to the triggering session (the job's creating
  message, the spawning turn) as its assistant message, so the agent's next
  turn there sees it.
  prx advertises the token in its hello answer (16 tokens). Without the token
  nothing goes on the bridge for such a message: the bare `reply.text` a
  child's late notice used to produce is no longer sent, and the delivery
  keeps its local record. See
  [the bridge contract](docs/rf-contract/bridge.md#unsolicited-turns).

- The ramflux bridge tells the host about every inbound attachment it did
  not use because it failed verification: a host that lists
  `bridge_attachment_refused_v1` in its `bridge.hello` gets one
  `attachment.refused` frame (`conversation_id`, `turn_id`, `object_id`,
  `code`) per refused attachment, with `code` `attachment_size_mismatch`,
  `attachment_digest_mismatch`, `attachment_name_invalid` or
  `attachment_file_refused`. prx advertises the token in its hello answer
  (15 tokens). The model's text and the turn are unchanged; a host that does
  not list the token sees no change. See
  [the bridge contract](docs/rf-contract/bridge.md#refused-attachments).

- Dormant A2A messaging foundation: envelope and session types, ChildSession
  registry reconstruction in a dedicated child store, relaunch recipe, provenance sealing, remote-tree
  counters (migration `prx_remote_tree`), worker frame types, and `[a2a]`
  TLS / peer / credential / `remote_tree` config. `messaging_enabled` stays
  false and no production path reads the new keys yet. Enabling messaging with
  a non-loopback `a2a.bind` requires `tls_cert_path` and `tls_key_path` at load.

- Default-off advisory decision engine with bounded pre-turn briefs, FIFO outcome
  telemetry, and endpoint-free status and doctor diagnostics. See
  [the decision engine reference](docs/decision-engine.md).

- Prompt-cache metrics per provider/model (cache-read tokens, hit requests, system/tools prefix change counts) in the daemon state, `prx doctor` and the Console Overview.

- Add a local `ramflux` channel: a same-user `0600` Unix socket bridge with
  typed rich turns, supervised or host-declared full autonomy, and at-rest
  encryption for that channel's memory. prx does not hold ramflux keys.
- Xin goal steps form a dependency graph: a step names its dependencies by
  key (`depends_on`); without one it depends on the step created just before
  it. Every step whose dependencies are completed or skipped is ready at
  once. A failing step is retried without a ceiling after a growing wait
  (`[xin] step_retry_backoff_secs = 10`, doubling, at most
  `step_retry_backoff_max_secs = 900`); an optional per-step `max_attempts`
  makes the failure terminal and the goal `failed` once nothing else can run.
  Each attempt is recorded in `xin_step_runs`. The store validates keys,
  unknown and self dependencies and cycles in the insert transaction.

- `prx chat --transcript <SESSION|last> [--last-run]` prints the stored record
  of a chat session as one JSON document: runs with their status (`interrupted`
  when the turn was killed), user and assistant steps, tool calls with their
  stored arguments, tool results with the full stored output (read back from the
  tool-output document when the row holds a preview), and per-request usage. It
  reads only the state directory. The per-request usage row
  (`llm.request.usage.reported`) gains `usage_source`. The Harbor benchmark
  adapter builds its ATIF trajectory from it and takes a killed trial's token
  counts from it. See [docs/chat-transcript-export.md](docs/chat-transcript-export.md).
- Gateway Xin routes for workflows: `POST /api/xin/tasks` and
  `POST /api/xin/goals` create a task, or a goal with its whole step graph
  (`key`, `depends_on`, `max_attempts`, `retry_backoff_secs`, `provider`,
  `model`) in one call; goals gain run, cancel, steps, step add, step runs and
  events; steps gain read, retry, skip and remove; tasks gain run now (`202` with
  the claimed run id, `409 xin_task_busy`), cancel, runs and events. Goal rows show status, step counters, `deliver` and the origin
  session and run. A rejected graph answers `400` with the store's code.
  Work made with `prx xin` is visible to a paired bearer, as cron jobs are.
  See [docs/web-console.md](docs/web-console.md).

- Workflow lineage on the transcript: a run made for a Xin goal step, and every
  child it starts, writes the goal id into `message_events.goal_id` and the
  `workflow_id` / `step_id` payload keys on its tool, request, result and
  worker rows, so all tool calls of one workflow can be listed in order
  (new index `idx_message_events_goal`). Rows outside any workflow are
  unchanged. See [workflow lineage](docs/unified-turn-context.md#workflow-lineage).
- The `xin` tool creates a goal with all its steps and dependencies in one
  `goal_add` call: each step takes `key`, `depends_on`, `max_attempts`,
  `retry_backoff_secs`, `provider` and `model` (also accepted by `step_add`).
  New actions `goal_run` (clear every pending step's retry wait), `step_skip`
  and `step_remove`; `runs` with `goal_id` or `step_id` lists the step
  attempts. Goals and steps are returned as JSON with `blocked` and the
  dependency keys. A goal or task the tool creates records the creating
  session and run, a goal also the calling turn's provider and model as its
  default, and `goal_add` accepts `deliver`. A recurring task needs
  `interval_secs >= 1`; the 60 s floor is gone.
- `prx xin goals add` takes `--steps` or `--steps-file` (a JSON array with the
  tool's step fields) and `--deliver`; `prx xin steps add` takes `--key`,
  `--depends-on` (comma separated or repeated), `--no-depends`,
  `--max-attempts`, `--retry-backoff-secs`, `--provider` and `--model`. New:
  `prx xin goals run|steps|runs`, `prx xin steps retry|skip|remove|runs`, and
  `--json` on the goal and step commands. Goal and step listings are tables
  that show dependency keys and a `blocked` marker. `prx xin add` takes
  `--context` and `--deliver`, and a recurring task needs `--interval-secs >= 1`.
  See [the xin CLI reference](docs/xin-cli.md).
- `prx chat` (fullscreen, `--plain`, `--message`) runs the Xin dispatcher
  itself while no live daemon serves the workspace (`[xin]
  in_process_scheduler = true`), so a goal created from a chat starts at once
  and its result comes back into the creating terminal session and wakes it.
  Scheduler processes keep a heartbeat row in the new `xin_workers` table; a
  daemon always dispatches, a chat only while no live daemon is registered,
  the work of a process whose heartbeat is over 20 s old is released to the
  others, and a stopping process releases its own work at once. `prx chat
  --message` waits for the goals and one-off tasks its turn created (one stderr
  line per finished goal) unless `--detach` is given. BREAKING (operators): the
  Xin store schema is version 3 with no migration; a version 2 store fails
  with `xin_store_schema_outdated` naming the file to delete.
- A provider stream that has sent at least two keep-alives and then goes
  silent for `[reliability] provider_stall_secs` (120 s by default, `0` turns
  it off, otherwise at least 30; four times the longest pause when that is
  longer) ends that provider round with a retryable timeout, which the
  existing retry and fallback path handles with a visible `timeout` retry
  line. After output the round is not replayed. `[reliability] provider_silence_notice_secs`
  (60 s by default) shows that PRX is still waiting and ends nothing;
  `[reliability] provider_read_timeout_secs` (unset by default) sets a read
  timeout on provider clients. Outside the TUI a timeout retry now prints
  `Provider timed out; retrying (attempt n).` on stderr. See
  [configuration](docs/configuration.md) and [providers](docs/providers.md).
- Provider waits: a rate-limited (429) or overloaded (502, 503, 504, 529)
  provider is waited out, not failed. `Retry-After` is honoured uncut; without
  it the waits are 2, 6, 15, 30 and 60 s, then 60 s each time, with upward
  jitter. While other candidates remain, a request retries twice and moves on,
  then runs another pass after the earliest cool-down; the only candidate left
  retries without a count, an open circuit on it waits for the probe, and
  `provider_retries = 0` still turns retries off. The retry budgets of 5 and
  2, the 30 s overload cap and the 120 s `Retry-After` ceiling are removed.
  `[reliability] provider_wait_max_secs` (default 600 seconds; the configuration
  reference describes the other values) bounds the total wait of one request. A request that waits for hours
  keeps the 16 latest failed attempts per candidate in its error text. Billing
  429s and the no-replay-after-output rule are unchanged.
- Provider waits are shown: `prx chat` prints the retry, the class, the wait
  and its end time (UTC and local) and counts the wait down in the status bar;
  other command-line runs print a line with the end time and a "still waiting"
  line at 60, 120 and 240 s; the gateway run stream sends a `provider_wait`
  live frame (the run stays `running`); and a ramflux host that lists
  `turn_status_provider_waiting_v1` in `bridge.hello` gets `turn.status`
  `provider_waiting` with `wait_ms` and `retry_at`. See
  [the bridge contract](docs/rf-contract/bridge.md#provider-waits).
- A named agent takes its own ramflux account: the optional `rf_account_id` of
  an agent record (set through `PUT /api/agents/{name}`) gives that agent its
  own bridge instance and socket, `<workspace>/ramflux/run/<hash>.sock`, with
  the agent's prompt, provider, model and level, and an agent write starts and
  stops instances without a daemon restart; an instance whose inputs did not
  change keeps its socket and running turns. One account belongs to one agent.
  The TOML `accounts` table is removed, and `prx doctor` lists every agent with
  an account. The hello answer adds `bridge_multi_account_v1` and
  `bridge_named_agent_v1`.
- Ramflux bridge defaults: `authorization_mode` is `full` (or `supervised`;
  `follow_rf` is removed) and the lower of it and the optional
  `bridge.hello` `authorization` applies. A bridge turn has no wall clock
  unless `turn_wall_clock_secs` is set, a supervised decision wait has no
  expiry unless `approval_wait_secs` is set, and prx waits for host answers
  without a deadline; a pending wait still ends on a cancel or a disconnect.
- Ramflux bridge attachments are verified and local files: a fetched
  attachment is checked against its declared size and `sha256` before it is
  cached; a host that passes `object_dir` in `bridge.hello` exchanges files by
  `object_name` instead of base64 (`bridge_object_ref_v1`); `reply.attachment`
  carries the files the agent attaches, sent when the turn is done; a verified
  inbound attachment is also saved as a file under
  `<workspace>/ramflux-inbox/<account>/<conversation>/<message>/` and the model
  is told its relative path. Cached and saved files are sealed in 1 MiB
  chunks, and the copy is removed by message delete, conversation erase,
  account erase and the agent purge.
- Ramflux bridge replay survives a prx restart: every replayable frame is
  stored sealed before it is written and removed when the host answers it; a
  turn cut by a restart gets a stored terminal `turn.status` (`failed` with
  `prx_restarted`, or `done` when its final reply was stored) after a hello.
  `turn.cancel` takes an optional `turn_id` (without it every running turn of
  the conversation is cancelled).
- The text of a ramflux `inbound.message` and of a gateway rf message, and of
  fetched attachments, has its media markers (`[IMAGE:...]`) made inert at
  admission, so typed text never makes prx read a file or fetch a URL.
- Gateway: `GET /api/sessions/{session_id}/runs/{run_id}` reads back an rf run
  from durable state (`run_readback_v1`), history rows carry
  `client_message_id` and `run_id`, `agent_hierarchy_v1` and
  `tool_approval_scope_v1` are advertised, and
  `GET /api/sessions/spawn:<id>/messages` reads a spawned child's history. The
  rf approval body takes an optional `scope` (`once` or `session`): a session
  answer allows the same tool in that session without further prompts until
  the history is erased or the agent is purged. The Console sends a message
  that is exactly `/compact` as the compaction command.
- Named agents have a roster: optional `parent`, `profile`, `skills` (the skills
  the agent's prompt lists; absent means all, `[]` none) and `tool_approvals`
  (a per-tool `allow` or `ask`; `allow` skips the Supervised prompt for that
  tool; Full is unchanged), with `profile` and `tool_approvals` also under
  `[agent]`. The prompt of an agent lists its enabled sub-agents. Children and
  scheduled jobs of a named agent decide with that agent's `tool_approvals`.
- Scheduled work: cron jobs and Xin tasks take `deliver` (`note`, `message` or
  `none`) and `context`; a successful `message` result is sent to the session of
  the creating message, and every run records its result. `prx cron add --agent`
  creates an agent job whose positional text is its prompt.
- MCP: the client prefers protocol 2026-07-28 and falls back to 2025-11-25;
  tool lists refresh on `listChanged` and `ttlMs`; `mcp_call` lists and reads
  resources and subscribes to them (updates reach the subscribing session);
  HTTP servers take a `headers` table (stored as secrets, masked everywhere);
  every result block is rendered for the model.
- MCP tasks and input requests: the client opts in to the tasks extension and
  declares elicitation. A call answered with a task is polled to its end
  (`pollIntervalMs` of at least 500 ms; no deadline unless `request_timeout_ms`
  is set; dropping the wait sends `tasks/cancel`), `background = true` returns
  the task id at once and its end is delivered into the session, and
  `mcp_call` `action=task` (`get` or `cancel`) and `action=respond` answer a
  task or input request by handle. `mcp_call` is logged with its operation
  and run ids, and `mcp_call` status and `GET /api/mcp/servers` show usage.
- `memory.message_retention_days` (default 0, keep everything; 1 to 14 run as
  15) deletes aged message-log runs with a retention notice.
- `gateway.api_rate_limit_authenticated` and
  `mcp_server.rate_limit_authenticated` (default `false`): authenticated API
  and MCP callers are not rate limited; failed authentication stays limited
  per client address.
- The `transcript_search` read tool searches the owner's earlier messages with
  the current agent. Hooks: a hook action may name a `url` (a signed JSON POST
  of the hook envelope), `security.workspace_hooks` is on by default, and
  command hooks read `PRX_HOOK_*`.
- xAI Grok subscription login (`prx auth login`, browser PKCE or device code),
  `prx service install --dry-run`, and
  `agent.prompt.share_host_identity` to keep the host name and workspace path
  out of the system prompt.
- Delegate and process children of a bridge turn serve the turn's named agent:
  the worker manifest carries an optional `serving_agent`, so scheduled work a
  child creates is attributed to the agent bound to the rf account instead of
  `main`.
- A running delegate has its own row in the live registry under its run id:
  `sessions_list` shows it as `source=runtime(delegate)`, running inside its
  caller's delegate call, instead of a run recovered from memory.
- `/msg` accepts a child's run id (running or finished) and delivers to the
  child's session, as `sessions_send` does; before, it answered
  `receiver_unknown`.
- `prx cron add` and the cron tool say that scheduled jobs run only while the
  daemon (or another scheduler) runs, and a cron run outside the daemon says
  when it delivers to the mailbox.
- A cron job created in a channel, Console or gateway conversation with
  neither `deliver` nor `delivery` given defaults to `deliver = "message"`, so
  its result reaches that conversation (an unsolicited turn on a Ramflux
  bridge conversation, a mailbox message otherwise). A silent agent job
  (`deliver = "none"`, no announce) gets a note to set `deliver` to `message`
  from every entry, and a once call that names an agent job creates an agent
  one-shot with the same defaults.
- The `xin` tool and `prx xin run` answer a manual run of a task the scheduler
  already claimed with status `running`, the task id and the reason, instead
  of `failed`.
- A history erase answers with its receipt as soon as the rows are deleted and
  verified; the transcript index clean-up continues in the background, and the
  receipt then carries the optional field `index_cleanup: "background"`. The
  background drain removes the queued index entries, then truncates the WAL.
- `memory_forget` also removes the conversation autosave copies (`user_msg:`
  rows) that contain the forgotten value exactly, in the same transaction; the
  tool result reports how many were removed and how many were unreadable.
- Message retention logs every continued pass with its counts and, at the end
  of a backlog, one `message log retention backlog drained` line with the
  passes, deleted events and elapsed time. Batch sizes adapt to the writer
  time of the last batch, so a batch stays well under 250 ms.
- The mailbox idle-scope sweep collects expired rows of owners whose traffic
  used one stream; the daemon tick starts it, at most 64 scopes per tick.
- MCP: a 401 or 403 from an HTTP server that is configured with headers says
  the server rejected the configured credential; an `input_required` answer
  keeps its handle with the newest `requestState`; a server that declares
  `resources.listChanged` is listened to for it and its resources are
  relisted.
- A bridge turn repeats `turn.status thinking` every 60 s while its provider
  call is silent, and repeats the shown `provider_waiting` frame during a
  scheduled wait, so the host's per-turn silence timer is fed.

### Security

- Harden skill manifest handling, bridge identity parsing, and workspace
  identity loading: refuse symlinked `SKILL.toml` / `SKILL.md` manifests across
  diagnosis, loading, repair, and editing (`O_NOFOLLOW` + `symlink_metadata`);
  enforce the 256 KiB manifest bound on `skills_manage edit` `SKILL.md` writes;
  reject `:`, `#`, and ASCII control bytes (`-32602`) in Ramflux
  `conversation_id` and `principal_id` fields alongside percent-encoded group
  keys to prevent cross-group/epoch and DM-vs-group session collisions; refuse
  symlinked `memory/` and `memory/workspace-id` paths with `O_NOFOLLOW |
  O_NONBLOCK` bounded reads; and never fall back to interpreting `workspace_id`
  as a filesystem path in ingress recovery or agent erasure.

- BREAKING (operators behind a mandatory proxy): the `web_fetch` and
  `http_request` tools resolve a host once, refuse it when any address is
  private or local, and connect to exactly the checked address (DNS
  rebinding); `web_fetch` does so for every redirect hop. Both now connect
  directly: a general proxy (`proxy.scope = "prx"`) and inherited
  `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` are no longer used by them, because
  a proxy resolves the name itself. `http_request` uses the proxy only with
  `proxy.scope = "services"` and the exact key `tool.http_request` in
  `proxy.services` (the wildcard `tool.*` does not select it); the proxy must then enforce its own egress rules.
  `web_fetch` never uses a proxy.

- BREAKING (operators): PRX no longer writes the process environment.
  `proxy.scope = "environment"` is inactive: a saved configuration that has
  it still loads, with one warning, and its proxy URLs route no traffic.
  Migrate to `proxy.scope = "prx"` (all PRX traffic) or to
  `proxy.scope = "services"` with `proxy.services`; to rely on inherited
  variables, start PRX with them set. The agent `proxy_config` tool refuses
  `set` with scope `environment`, `apply_env` and `clear_env`, and changes
  nothing when it refuses.

- Console third-party skill installs require explicit confirmation and publish
  quarantined, inactive skills for owner review before activation.

- Redact credentials inside nested diagnostic pairs and error context chains,
  including URL userinfo and credential query values in plain-text secret
  scans. Apply shared redaction before error chains reach diagnostic logs,
  runtime records, tool errors, or operator notices.
  This deliberately fails safe for credential-like prose and paths:
  `error: Token: expired` and `path=/var/run/token:abc` also mask the value
  after `token`, even when it is not a credential.

### Changed

- Refresh the embedded model catalog to revision `2026-12-04.1` (260 models
  across 31 providers; +45 models added, 4 deprecated, and 5 provider defaults
  upgraded: `openai/gpt-6.2-sol`, `qwen/qwen4-max`, `minimax/MiniMax-M4`,
  `glm/glm-5.4`, and `zai/glm-5.4`).
- Align default `prx init` scaffolded workspace templates (`SOUL.md`,
  `IDENTITY.md`, `AGENTS.md`, `THINKING.md`, `USER.md`, `BOOTSTRAP.md`,
  `MEMORY.md`, `TOOLS.md`, `HEARTBEAT.md`) with the commander `SOUL.md`
  identity baseline.
- ramflux bridge: approval outcomes are reported with `approval.resolved`
  (approved, denied, expired, cancelled, with the reason `host_decision`,
  `deadline` or `request_refused`); a host `expired` decision is no longer
  reported as cancelled. Bridge turns of a named agent now use that agent's
  credential (when it sets a provider and a model), autonomy level, approval
  presets and tools. The hello answer adds `bridge_approval_outcome_v1` and
  `bridge_agent_runtime_v1`. See [bridge contract](docs/rf-contract/bridge.md).
- ramflux bridge: a bridge conversation reads its earlier turns from the
  session log like the gateway, so a turn that ended without a reply no longer
  makes later context switches fail with `turn_unmatched`.
- ramflux bridge conversations stay off the sync journal and the sync
  snapshot, together with the children and woken runs of a bridge turn.
- Refresh the embedded release catalog to revision `2026-11-29.1`: the Codex
  default is `gpt-6.2-sol`, retired Codex rows point at it, and six
  OpenRouter `:free` rows are added.
- BREAKING (operators): the general proxy scope value (`proxy.scope`) is now
  `"prx"`; the previous value is no longer accepted and a configuration that
  still has it fails to load.
- BREAKING (operators): recursive delegation is on by default, so a child
  session equals the main session. Omitting `allow_delegation` on
  `sessions_spawn` gives a child that can spawn its own children, bounded only
  by the sealed spawn depth, the funding carve from the parent's allowance and
  integrity checks. Where the bound leaves no room, an omitted flag gives a
  child that cannot spawn and an explicit `true` is refused; pass `false` for
  a child that must never spawn. A Supervised task-mode child now asks the
  parent run's approval resolver, as the root does.
- BREAKING (operators): Kimi Code (`kimi-code` and its aliases) now honours the
  root `api_url` for chat, `prx models refresh` and `prx providers test --live`;
  it was ignored before. The URL must be `https`, or `http` only for loopback
  and `host.containers.internal`, without userinfo, query or fragment; any other
  value fails provider construction and never falls back to `api.kimi.com`.
  A configuration with a stray `api_url` next to a Kimi default now sends the
  Kimi credential there: clear it with
  `prx providers update kimi-code --clear-api-url` unless it is intended.
- Markdown memory stores each value on one line: line breaks in a key or value
  are replaced with spaces, so a multi-line value reads back as one entry with
  its own key. Existing multi-line files are read as before.
- Scoped prompt recall no longer uses Lucid service hits that carry no source
  event: they have no owner or event provenance. Lucid hits remain available
  to unscoped reads.

- **BREAKING (gateway API):** skill discovery returns 400 `unsupported_source`,
  429 `rate_limited`, and 502 `upstream_error` for invalid sources or upstream
  failures instead of 200 with empty or partial results. `POST /api/skills/install`
  installs disabled and returns `skill.enabled`.

- **BREAKING (operators):** the decision plane no longer gates execution. The
  decision engine is off by default. G6's grouped native-file token-sum predicate
  is retired; per-call token admission enforces the called tool's own estimate.

- Catalog-backed model checks read the active release rows and aliases at
  runtime. Kimi Code still refuses a spelling outside that set, because its
  endpoint can accept a mistype. Other providers keep an explicitly configured
  unknown id unverified, with a warning.
- Subscription catalog rows use `billing = "subscription"` and carry no
  per-token price. G6 admits them and logs
  `subscription-billed, no per-token cost recorded`. A turn and a decision
  attempt both record `subscription` with the provider, model, and token
  counts, and neither writes a priced usage row. The decision attempt
  reconciles its reserved hold at zero micro-USD. Kimi Code, OpenAI Codex,
  and GitHub Copilot rows use this marker. An operator `[cost.prices]` entry
  still wins. Catalog revision `2026-10-31.3`.
- Confidence abstention now uses a gated model-backed answer or a reason-specific
  clarification on every text surface. Tool selection retains confidence,
  evidence, side-effect thresholds and margin checks even for exact names.
- Interrupted scoring retains commits only after complete scoring. Cancelled
  work does not count as failure or success calibration; failed tools are not
  selected again in the same turn, including through an aliasing plan.
  Corrective replies recheck execution intent
  without bypassing the unverified-execution guard.

- **Breaking:** provider auth and API requests identify as `User-Agent: prx/<version>`.
  Provider-specific user agents (`OpenPRX/0.1`, `KimiCLI/0.77`, `QwenCode/1.0`,
  `GithubCopilot/…`) are no longer sent.
- Preserve operator memory snapshots on empty exports; scrub only Ramflux-attributed or case-sensitive `rf:` entries.
- **Breaking:** Anthropic subscription credentials are removed. Setup-tokens
  (`sk-ant-oat01`) and Claude Code OAuth in `~/.claude/.credentials.json` are
  not read, refreshed, or sent. Use an Anthropic Console API key. Max, Ultra,
  and Team plans include monthly API credits:
  <https://support.claude.com/en/articles/17154008>. Stored profiles are not
  deleted; remove one with `prx auth logout --provider anthropic`.
- **Breaking:** Gemini CLI OAuth (`~/.gemini/oauth_creds.json`, `cloudcode-pa`)
  is not loaded. Use a Gemini API key.
- **Breaking:** Qwen Code OAuth (`~/.qwen/oauth_creds.json`, the free tier that
  ended 2026-04-15) is removed. Use a DashScope API key (`qwen`) or a Bailian
  Coding Plan key (`qwen-coding`).
- **Breaking:** GitHub Copilot login is disabled. PRX does not use VS Code's
  OAuth client, `copilot_internal`, or `Editor-Version: vscode`. Saved Copilot
  cache files are not deleted and are not sent. A compliant path needs an
  OAuth App you register for prx plus the Copilot SDK, which this build does
  not embed.
- **Breaking:** OpenAI Codex login uses Sign in with ChatGPT for open-source
  local apps (loopback PKCE on `http://127.0.0.1:1455/auth/callback`). The
  issued `oaiapp_…` client id is stored and reused. Device code is not part of
  that flow; if the callback is missed, use `prx auth paste-redirect`. Profiles
  without an issued client id must sign in again. `~/.codex/auth.json` import
  is opt-in (`[auth] codex_auth_json_auto_import = true`).
- MiniMax OAuth refresh uses `https://account.minimax.io/oauth2/token` and
  `https://account.minimaxi.com/oauth2/token`. The default client id is
  OpenClaw's and logs a warning; set `MINIMAX_OAUTH_CLIENT_ID` for a prx client.
- `prx init` warns when a GLM Coding Plan (`zai`) or Bailian Coding Plan
  (`qwen-coding`) key is chosen: cron, webhook, and daemon use are outside
  those terms. OpenRouter PKCE login is `prx auth login --provider openrouter`
  (`--device-code` pastes the headless code).
- Refresh the embedded release catalog to revision `2026-10-31.2`, including
  current provider defaults, published tariffs, and lifecycle replacements.
  Previous defaults `gpt-5.6`, `kimi-k2.6`, and `mistral-large-latest` are
  deprecated; dated price changes are in the embedded catalog baseline in
  `docs/providers.md`.

- **BREAKING (operators):** `router.models[].max_context/reserved_output_tokens`
  are deprecated as context-window sources (still read, with a WARN once per
  process). Use `[model_settings."<id>"]` with `context_window` and
  `reserved_output_tokens` instead. cl100k token counting no longer depends on
  the `llm-router` feature.
- **BREAKING (operators)**: Providers that fail 5 consecutive attempts (5xx, timeouts, transport errors) are skipped for 30 s (doubling to 300 s); a request whose every candidate is open waits for the earliest probe (it fails immediately only with `provider_retries = 0`). New `[reliability.circuit_breaker]` (`enabled`, `failure_threshold`, `open_secs`, `max_open_secs`); set `enabled = false` for the previous behaviour.
- **Xin dispatches on events instead of ticks.** Every ready goal step and
  every due task is claimed and started as its own run as soon as it is ready
  (on every Xin store write, at least once a second), with no concurrency cap;
  a goal advances the moment a step commits, and a long run no longer delays
  other work. Each goal step runs in its own session
  `xin:goal:{goal_id}:{step_id}` and its card carries the outputs of its
  dependencies; a goal records one result when it completes or fails (step
  runs record none). A goal step that ends on a refused tool call counts as a
  failed attempt. `[heartbeat] active_hours` now defaults to `[]` (always
  active); `[xin] interval_minutes` is only the maintenance cadence. A stored
  creator with an unreadable spelling runs at Main's level instead of being
  capped at Supervised. The retired `xin:memory_evolution` and
  `xin:fitness_report` handlers are removed.
- Session messages are no longer capped: the per-target queue of 64, the
  per-owner row (4,096), body byte (64 MiB) and receipt (16,384) quotas, the
  10 per second accept rates, the 256 KiB body limit, the process child's 64
  pending sends and its 30 s wait, and the worker's 2 MiB control line are
  gone, so `sessions_send` no longer answers `queue_full`, `rate_limited`,
  `quota_rows|bodies|receipts|streams|outbox` or `body_too_large`. Messages
  that wait for an idle target stay in the store (memory keeps a cursor and
  claimed ids only) and start one turn each, oldest first; restart recovery
  wakes every adopted message, not the newest 64. A process child's pending
  send fails with `mailbox_storage_error` when the parent's pipe closes.
  Retention runs every 5 minutes per active owner. Kept: the wake depth 8, the
  1,024 open sequence gaps of a stream (gaps below the consume cursor no longer
  count), and the a2a listener's per-peer rate and 256 KiB request bound. A
  worker's `Consumed` ack is no longer skipped while the parent is busy, and a
  busy child's requeued message is no longer dropped. Fresh installs only: an
  existing database keeps its 256 KiB body column check. See
  [tools](docs/tools.md#messages-between-sessions).
- The idle (no-progress) detector no longer ends a turn while one of its tool
  calls is running: an executing tool call holds the window open however long
  it runs. `[runtime] idle_hang_secs` is now unset by default, which turns the
  detector off; the previous 1800-second default is removed. Operators who
  want stall recovery set the key (at least 30 seconds). See
  [configuration](docs/configuration.md).
- BREAKING (operators): tool calls no longer end by time alone. The total
  deadline of an MCP tool call (`mcp.servers.<name>.request_timeout_ms`), of
  `http_request` (`http_request.timeout_secs`), of `web_search` and `web_fetch`
  (`web_search.timeout_secs`), of a remote node call (`nodes.request_timeout_ms`)
  and of a node command (`nodes.server.exec_timeout_ms`) is unset by default,
  as is the 5-minute deadline of a lifecycle-managed skill command; each key
  still applies when set. Connecting keeps its own limit. A call ends when it
  returns, fails or its turn is cancelled. Tool listing, resource and
  subscription requests of an MCP server keep a 30 s deadline while
  `request_timeout_ms` is unset. Generated config files no longer write
  `http_request.timeout_secs = 30`.
- BREAKING (rf hosts and operators): the ramflux channel no longer refuses
  inbound input for capacity. `-32005 queue_full` is retired: every accepted
  message is stored sealed with the account key until its turn binds, survives
  a reconnect and a process restart, and starts after the next `bridge.hello`
  or `agent_online`, oldest first; a started turn is not rerun. Deletes are
  never refused for depth. An `agent_revoked` erase fences only its own
  conversation (`-32001` elsewhere means `agent_offline`, or an account-wide
  erase). prx reads bridge frames of any size. `attachment.fetch` asks for the
  declared `size` (or the new optional `attachment_fetch.max_bytes`, unset by
  default), fetches every attachment with no per-turn count, and waits without
  a deadline; `attachment_fetch.max_per_turn` is removed (a configured key no
  longer loads). `[multimodal] max_images` and `max_image_size_mb` are
  unset by default, with no limit; when an operator sets them they apply
  unclamped. Fresh installs only. See [ramflux channel](docs/rf-contract/bridge.md).
- Provider clients have no whole-response deadline any more: the 120-second
  limit of the OpenAI, Anthropic, OpenRouter, Gemini, Copilot and Bedrock
  clients and the 300-second limit of Ollama, which cut streams and buffered
  answers that ran longer, are removed; the ten-second connection timeout
  stays. Gemini, Ollama and Bedrock streams now close their connection when
  the turn is abandoned. The OpenAI Codex stream idle timeout is reported as
  a retryable timeout. See [providers](docs/providers.md).
- BREAKING (operators): command hooks no longer receive `ZERO_HOOK_EVENT`,
  `ZERO_HOOK_PAYLOAD`, `ZERO_HOOK_PAYLOAD_TRUNCATED` or
  `ZERO_HOOK_PAYLOAD_FILE`; read the `PRX_HOOK_*` variables, which carry the
  same values.
- A default install is unrestricted: every available tool is offered directly
  (`[tool_tiering] defer_unlisted` unset defers the rest only when the tool
  definitions exceed a quarter of the model window), `workspace_only` and
  `forbidden_paths` are unset and apply below Full only,
  `nodes.server.allowed_commands` is empty (any command from an authenticated
  caller), `channel_exclude` is empty, remote images are fetched, no cost
  ceiling is set, `gateway.targeted_agents` is `true`, and a named agent is
  `agentic` by default with an empty `allowed_tools` meaning all tools.
  `prx init` writes none of the restrictive keys.
- The `[agent.compaction.os_paging]` section is retired; an existing file
  loads with a deprecation warning.
- A SQLite writer held over 250 ms logs one warning with the duration and the
  code location on release. Observation only; nothing is limited or aborted.
- Provider calls that send only keep-alives and no content are ended after
  `provider_stall_secs` (120 s by default) and retried: a streaming call whose
  headers or SSE body deliver no content for that long, and a buffered call
  that stays pending past the no-data limit, end with the same retryable
  timeout and the existing retry and fallback path. `provider_stall_secs = 0`
  turns it off; Ollama is exempt. Every wait before a retry is capped at
  `provider_stall_secs`; a `Retry-After` past it gives that candidate up for
  the request.
- Total waiting on a rate-limited or overloaded provider is bounded:
  `reliability.provider_wait_max_secs` defaults to 600 seconds, after which the
  call ends with an error that names the key; each single wait stays capped by
  `reliability.provider_stall_secs` (120 s).
- Rf bridge progress and tool task ids on the wire are `<turn>.<tool>-<n>` and
  `<turn>.progress-<uuid>`: unique per turn and limited to `[A-Za-z0-9_.-]`
  (any other byte is sent as `-`, at most 512 bytes). A resent id of an
  earlier turn no longer collides with a new one.
- The `gateway` tool's `restart` inside a chat or session-worker process sends
  no signal to the process itself: it answers that nothing was restarted and
  when written configuration changes take effect. `prx chat` no longer exits
  with 129 in the middle of the call.
- `/rewind` and `/apply` ask for no approval at the Full level; lower levels
  keep their prompt.
- A committed user message that carried a credential is replaced by its masked
  stored text in the live history of later requests (terminal chat turns and
  provider view, channel conversation cache); the current turn still sees the
  text as typed. The redactor also masks a credential written after a secret
  word without `=` or `:` (`token abc123zz`), including in the autosaved
  `user_msg:` copy written by `prx agent` and the embedded Agent API.
- Cron: a one-shot shell job is deleted after its successful run, as an agent
  one-shot is; `POST /api/cron/jobs/{id}/run` runs an agent job (and `prx cron
  run`) without the command check that applies to shell jobs only; an announce
  to the conversation that already received the run's message sends one
  delivery; the high-frequency warning applies only to agent jobs more
  frequent than every five minutes.
- A scheduled result and a child's completion notice are addressed to the
  named agent of the creating session, so they are no longer refused with
  `receiver_agent_mismatch`. Retiring or purging a named agent pauses or
  removes every cron job, Xin task and Xin goal it created, rf conversations
  included.
- Xin: a task records the provider and model of the creating turn
  (`origin_provider`, `origin_model`; Xin store schema version 4, no
  migration) and runs on, in order, the explicit job or step model, the
  creating named agent's model, the recorded origin model, then the default. A
  manual run from a tool call runs on its own task.
- `PUT` of a named agent answers 400 `field_invalid` naming the field when
  `profile.display_name`, `profile.description`, `profile.avatar` or the
  system prompt carries a credential; nothing is written.
- `prx config ...`, `prx providers migrate --apply`, `prx plugin
  trust|revoke|reload|enable` and the other management commands apply their
  plan without `--yes`; `--dry-run` prints the plan and writes nothing.
  `--yes` and `--confirm-high-risk` are still accepted.
- The default of `[webhook] bind` is `127.0.0.1:16899`.
- `memory_search` no longer returns the running turn's own prompt autosave,
  and saved terminal chat records (`chat_session:<id>`) are kept out of
  recall, `memory_search` and `/memory`.
- A shell call returns once the shell has exited and a background job holds
  the output pipes (collection stops when both pipes reach EOF or are quiet
  for 500 ms). A kill of a finished run by run id ends the background process
  groups its workers recorded.
- At Full, `config.patch` edits `[[providers.models]]`,
  `[[providers.tool_dialects]]` and `[decision_engine]`, and a config write
  against a broken stored configuration or the decision credential answers no
  `428`.

### Fixed

- Partial configuration settings inherit their documented defaults, including
  `[autonomy]` with only `level`, `[memory]` with only `backend`, and
  `[channels_config.telegram]` without `cli`. Required credentials, endpoints,
  identities and allowlists stay required. An empty `config.toml` parses;
  omitted `default_provider` and `default_model` remain unset across saves,
  while `default_temperature` defaults to 0.7. Security defaults stay closed:
  `workspace_only` remains `true`, `acknowledge_unrestricted_profile` remains
  `false`, and `forbidden_paths` keeps the built-in denylist. See
  [configuration](docs/configuration.md).

- **BREAKING (operators):** Evolution now proposes prompt revisions exclusively
  through the skills lifecycle. Strategy and memory evolution layers are removed.
  In `evolution_config.toml`, `strategy.*`, `memory.max_tokens`,
  `memory.retrieval_fusion.*`, `retrieval.*` and non-skill `prompt.mutable_files`
  entries are ignored with a WARN on each load. Evolution no longer trashes
  memories or writes workspace files directly. The scheduler runs only with
  `[skills_lifecycle]` enabled; an eligible managed target needs usable evidence.
  Manual triggers default to L2; `prx evolution trigger --layer L1/L3` is removed.
  Existing stored history and proposal drafts remain readable. The main config
  schema is unchanged. Rollback: revert this change; existing target files and
  legacy rollback directories remain on disk.
- Terminal chat: Ctrl-C exits when idle with an empty input line.
- The provider unverified-model warning is shown once per process instead of
  once per tool call, and the compatible provider's buffered errors carry
  `Retry-After`, so the retry honours it.
- `sessions_list` shows a child once (segment runs fold into the child's row)
  and a finished run never shows a live state as its detail.
- A lossy context trim and the overflow retry trims keep the current turn's
  newest tool round, so the model no longer repeats the same calls without
  converging.
- Memory tool-output document sweeps stay inside their own workspace: a forget
  or delete in one workspace no longer removes another workspace's identical
  tool-output document.

## [0.8.171] - 2026-10-31

### Added

- Add bounded sequential and parallel two-round instruction refinement, with
  conservative development selection and one final independent evaluation.
- Add an optional independently verified holdout and budgeted private gate review
  before the existing separate publication authorization.
- Store authenticated adopted lessons and deliver bounded lesson context to
  managed editors across tasks, with exact physical request ownership receipts,
  retention barriers, retirement and fail-closed replay protection.

### Fixed

- Update Wasmtime and WASI to 50.0.1 for RUSTSEC-2026-0420,
  RUSTSEC-2026-0422, RUSTSEC-2026-0423 and RUSTSEC-2026-0424.

- Preserve complete ordered refinement patches while limiting parent context to
  instruction content and retaining the original edit and resource ceilings.
- Keep adopted-lesson wire evidence within existing size limits and reject
  uncertain handoffs without granting improvement or causal credit.

## [0.8.170] - 2026-10-30

### Added

- Add bounded instruction experiment planning, admission, stage execution,
  inspection, cancellation and recovery through the existing skill lifecycle.
  Frozen pins, shared physical request budgets and independent artifact evidence
  keep incomplete, uncertain or neutral results from qualifying.

### Fixed

- Preserve original completion evidence in review repairs for single-message
  providers and record content-free rejection diagnostics before failing closed.
- Quarantine evaluation workspaces when cancellation grace returns an unconfirmed
  runtime cleanup error, as well as when the grace itself expires.
- Keep late session-save acknowledgements from changing the active chat identity
  after a session switch.
- Supply selected and served runtime model identities to completion review,
  retaining unknown values and the existing evidence and execution constraints.
- Make builtin-v4 capability targets conditional on the preferred action,
  retain lower-effect tie handling and model-managed delegation planning,
  and preserve numerical weights and execution gates.
- Represent all admitted, exactly named native file operations in one candidate
  and project current approval admission without changing executor authority.
- Reuse canonical native capability identity rules when restoring authenticated
  process catalogs, preserving legacy Shell and document IDs.
- Update pulldown-cmark to 0.13.5 for the wikilink parser denial of service
  affecting document ingestion with all Markdown extensions enabled.
- Reserve up to one eighth of the effective input window (capped at 8,192 and
  the configured ratio) for complete structured decisions, subtracting the
  same amount from serving input while retaining monetary/time gates.
- Keep managed Jev credential references resolvable during isolated instruction
  evaluations without copying credentials into solver workspaces.
- Omit unused terminal/global predictions from decision requests while retaining
  the existing decision budget, candidate bound and execution gates.
- Preserve the authenticated original request in approval-resume decision data
  while retaining the current raw source binding and single-use execution gates.
- Separate Shell decision discovery from filesystem tools, require positive
  applicability for exact-action shortcuts, and keep low-utility metadata
  recovery within its validated capability family.
- Resolve Chat execution intent before ordinary tool dispatch and reuse that
  result across retries, refusing informational or uncertain tool proposals.
- Keep direct skill lifecycle roots discoverable for unnamed approval collection.
- Use stable provider-compatible names for instruction skills while preserving
  their original display names, exact bindings and read arguments.
- Persist source-bound no-operation collection receipts so capability questions
  can return a clarification without creating approval or claiming execution.
- Ask for clarification instead of returning an internal error when the
  current turn's execution requirement cannot be determined.
- Keep a named tool request visible to the builtin decision model when the
  same request also mentions delegation.
- Propagate evolution cancellation to managed skill revision proposals.
- Share the model token, monetary and time allowance across a pipeline's
  proposal and judge calls, including their physical retries.
- Refuse proposal request replays that change the model or generation budget.
- Require CI Contracts on every required-gate path and enforce a tracked
  first-party source file limit of 5,000 physical lines.

## [0.8.169] - 2026-10-28

### Fixed

- Remove the unused Wasmtime compilation cache feature and its vulnerable
  zstd dependencies. PRX's own WASM precompile cache remains enabled.

## [0.8.168] - 2026-10-28

### Changed

- Consolidate persistent setup under `prx init`, including interactive setup,
  explicit model/credential options and channel-only repair. Remove `onboard`
  and update bootstrap scripts to `--init` and `--interactive-init`.
- Share identity templates and delegated prompt composition across execution
  modes. Publish main role files under `workspace/identities/main`, preserving
  legacy root files as migration backups and keeping user/memory files scoped
  to the workspace.
- Add `prx config agents new` with automatic identity directory allocation,
  configuration preview/apply and compensation of failed creation.

## [0.8.167] - 2026-10-26

### Added

- Add authenticated `prx plugin reload` with stdin-token input and a dry-run
  mode for reloading trusted WASM plugins through the gateway.

### Fixed

- Anchor relative configuration and runtime directories before deriving paths.
- Expose owner-scoped skill lifecycle reads in Supervised mode and discover
  lifecycle mutations before collecting exact-call approval proposals.
- Bind Shell and HTTP approvals to their complete arguments, preserve one-shot
  execution on resume, and reject replay or altered calls.
- Require skill metadata only for concrete skill targets, preserving execution
  through capability adapters.
- Join owned container cleanup after cancellation and dropped executions while
  preserving the original work failure when cleanup also fails.

### Documentation

- Document approval review and resume, plugin reload authentication, and native,
  container, and opt-in Linux cgroup containment boundaries.

## [0.8.166] - 2026-10-25

### Fixed

- Raise Tokio to 1.53.3 to address RUSTSEC-2026-0386 without adding an advisory exception.
- Check model-extracted completion constraints against full-turn tool counts and
  exact command hashes, preserving violations after detailed evidence eviction.
  Preserve runtime backend identities behind public aliases and repair invalid
  quoted constraint extraction once without dispatching additional tools.
- Let the only explicitly named read acquire its own evidence even when the
  request also names a tool with side effects; retain all admission gates.
- Keep historical approval notices as context data on the single text-only
  execution retry, without changing approval policy.
- Guide missing capabilities through discovery, durable recall through memory,
  and immediate work through execution rather than scheduling.
- Keep configured direct tools discoverable after a narrowed selection, and
  describe durable memory readers so catalog search can distinguish retrieval
  from storage.

## [0.8.163-0.8.165] - Local Closeout

Unreleased changes merged during local closeout. Deployment, real messaging,
paid-provider validation and external PostgreSQL/platform acceptance remain
pending. See the migration warnings below before upgrading.

### Added

- Opt-in, owner-scoped skill lifecycle support: immutable revisions and per-task
  skill pins, selection and terminal receipts, knowledge consolidation, managed
  provider proposal staging, frozen-suite evaluation and deterministic gates,
  and generation-checked publication, rollback and recovery. The lifecycle
  service exposes approval-bound management actions and
  `prx skills lifecycle status|list|inspect|publish|cancel|rollback|force-close`.
  It defaults to disabled and `draft_only`; automatic proposal scheduling is
  not wired. See [skill lifecycle](docs/skill-lifecycle.md).
- Zero-baseline instruction-skill proposals from repeated uncovered completed
  root tasks, compared against a frozen no-skill baseline before gated first
  publication. This evidence does not verify task success or establish learning;
  local acceptance scenarios prove mechanics only. Uncovered-task recording
  stops at the 4096-experience threshold; automatic retention is not wired.
- Reviewed executable lifecycle bundles through operator-authorized
  `skills_manage` action `lifecycle_import_executable`, with a signed one-shot
  grant bound to the source directory and complete bundle hash. Managed
  execution checks the pinned revision's review lineage, clears the native
  process environment down to an allowlist, and joins process cleanup.
  The legacy `skill_execute` path refuses lifecycle projections under
  `skills/<dir>/` regardless of `owner_scope`, including when it is unset.
  An invalid configured owner scope or an unreadable lifecycle store causes
  refusal, never fallback to legacy execution.
  Proposals may change only `SKILL.md`; script generation remains unsupported.
  A native child that deliberately escapes with `setsid` is outside process-group
  cleanup; docker runtime containment is the current option for that case.
- Release catalog inspection and retired-model migration commands, plus
  persistent `low`/`medium`/`high` levels and typed model parameter selections
  through transactional configuration management. CLI, chat, onboarding and
  Console share the same saved settings and catalog generation. Catalog
  revision and digest are carried in authenticated child provenance. See
  [the model catalog contract](docs/model-catalog.md).
- Explicit recursive child delegation, disabled by default, with a maximum
  depth of one, one child slot and a signed share of the parent's remaining
  allowance. See [recursive child grants](docs/tools.md).

### Changed

- Built-in tools now publish flat object schemas without root combinators for
  Anthropic compatibility. Conditional and alternative requirements move to
  typed validation before policy, approval and idempotency reservation, with the
  existing dialect lowering (including Gemini clamps) preserved. Direct calls
  retain the full original contract. Native Anthropic and OpenRouter
  `anthropic/*` reject unlowerable external tool schemas locally before transport;
  upstream OpenRouter schema errors include a remediation hint. External schema
  consumers must handle execution-time conditional errors. See
  [upgrade actions](docs/migration-unreleased.md).

- OpenAI-compatible providers now retain reported cached prompt tokens and
  account for them at the effective `cache_read` and `cache_write` rates; these
  detail fields were previously dropped, so all prompt tokens used the input
  rate. Existing price overrides keep their values,
  so review cache rates and budget expectations before upgrading. This changes
  PRX accounting, not provider invoices. See [migration notes](docs/migration-unreleased.md).

- Lifecycle publish and rollback now refresh the `skills/<dir>/` compatibility
  projection and invalidate catalog snapshots after the binding commits.
  `CommittedRepairRequired` means the binding is live but repair remains;
  recovery repairs the projection and resets its disabled marker to the
  binding's enabled state. First publication refuses an unmanaged directory
  with different content. macOS replacement uses two renames and can briefly
  leave the projection absent. See [projection recovery](docs/skill-lifecycle.md#compatibility-projection).
- Migration marks legacy executable bundles `ExecutableNeedsReview` and skips
  automatic import. Managed execution of an older unreviewed revision, including
  after rollback, requires operator re-import of the reviewed bundle. See the
  [upgrade actions](docs/migration-unreleased.md).
- Skill lifecycle evidence: the terminal experience record now stores
  infrastructure, permission and adherence facts, and the execution trace
  snapshot gains an optional `unavailable_attempts` counter. Rollback note:
  `ExecutionTraceSnapshot`, `TerminalJoin` and the new `TerminalFacts` use
  `deny_unknown_fields`, so a binary from before this change cannot read
  payloads or experience records written after it. Retain the newer build and
  its evidence for recovery; do not delete experience records or terminal
  markers to force a downgrade. See the
  [upgrade notes](docs/migration-unreleased.md). A new optional `required-tools`
  frontmatter key declares the tools a skill needs (see
  [skill evidence](docs/skills-catalog-security.md)).

- Ordinary causal telemetry reserves channel headroom for Applied/Drain controls.

- The Moonshot release default is now the cited, priced `kimi-k2.6` model.
  K2.5 and older K2 Preview/Thinking models are retired according to the
  provider's published discontinuation dates. Stored selections remain intact;
  `prx models migrate-retired` previews replacements. See the
  [Moonshot catalog correction](docs/providers.md#moonshot-release-default-and-lifecycle).

- Known Codex models now default to `medium` reasoning effort instead of the
  pre-C2 `xhigh`. Explicit configured effort still takes precedence. Unknown
  models retain the pre-C2 base request (`medium` verbosity and `xhigh` effort).

- Ordinary causal telemetry and Applied/Drain controls now use separate bounded
  channels, so ordinary backlog cannot consume control capacity.
- Recursive child grants now subtract a strict half-share from the parent's
  remaining monetary balance, rounded down to whole cents. Authenticated
  approval resume keeps the original run's one-child slot and balance.
- Operator-worker and admin store preparation runs off Tokio workers.
- Workspace cost configuration views remain pinned across reloads.
- Failed creation directory sync rolls back the new entry so retries cannot
  skip that sync.

- Automix premium escalation now has a separate window starting at the cheap
  reply: `router.automix.escalation_window_ms`, default 30,000 ms, range
  1–120,000 ms. It includes main settlement and premium reservation, sharing
  the original token/money balance. Decision 500 ms and Router 100 ms are
  unchanged. Existing configurations use the default.
- Decision-store preparation runs off Tokio workers behind per-path gates;
  SQLite migration and WAL fsync no longer hold the global store registry.
  Cancelled publication retains preparation and queue cleanup ownership.
  Runtime startup warms accounting tokenizers. Reservation and cost appends
  reuse the workspace tracker and sync directories on journal creation,
  retaining per-write file sync and existing security checks.

- Causal telemetry deferral is now admission-local and expires at that
  admission's deadline. Applied events bypass deferred phases; drain flushes
  earlier events without waiting for unrelated admissions. No admission budget
  is raised.
- Decision accounting permits one in-flight physical attempt per scope, so a
  concurrent same-scope attempt can expire while waiting for the first call.
  Deferred reported-usage settlement retains the dispatched estimate during
  I/O, but a crash before canonical cost-row sync can lose actual cost above
  that estimate. The window contains at most one reported pending settlement
  per scope and has no fixed storage-latency bound. See
  [the accounting contract](docs/decision-plane.md#admission-and-backend-selection).
- Provider request serializers now resolve declared catalog parameters through
  a closed vocabulary, including streaming, Gemini OAuth and signed Bedrock
  bodies. Release data replaces the Kimi URL temperature heuristic and Codex
  model-ID effort clamps; unsupported values are dropped, numeric bounds and
  recognized effort values are clamped, and invalid explicit caller types fail
  locally. Unverified models use the adapter base request. Known catalog rows
  omit undeclared optional canonical fields, including legacy overrides and
  adapter defaults; API-required output limits retain a positive default. An
  empty parameter declaration preserves the adapter base request. Catalog changes roll back
  with the binary; operator TOML and credential ownership are unchanged.
  Prepared values and revision stay in the existing main and auxiliary outcome
  records, including failed auxiliary calls, without a separate event write.
  Auxiliary owners keep their own capture rather than borrowing an outer turn.

- Upgrade compatibility: the decision accounting reservation journal now writes
  `estimated_unsent_v1` when a durable dispatch receipt never reached transport.
  Older binaries reject this event and refuse the entire cost ledger. Once it
  has been written, a binary downgrade cannot safely reuse that workspace's
  ledger; retain the upgraded binary and journal for recovery. Do not delete
  ledger rows or reset spending limits to make an older binary start.

- `causal_tree.policy.extra_token_ratio_limit` must now be finite and greater
  than 0; a zero, negative or non-finite value is rejected at config load
  instead of refusing every Agent turn at admission.

- Fresh configurations now select `openrouter` with
  `anthropic/claude-sonnet-5`; `prx init` writes that pair, and the unset
  `Config` default follows the release catalog. Stable direct Gemini tariffs
  now come from the same catalog as other built-in prices.

- Provider defaults, onboarding choices, model listings, prices, context
  windows, Router candidates, model tool/vision features, and hosted decision
  transport defaults now read the validated `catalog/models.json` embedded in
  the binary. `[cost.prices]` remains an operator override. The release catalog
  has a versioned JSON schema, typed model facts and `low`/`medium`/`high` model
  levels; live discovery and `[[providers.models]]` keep their documented
  precedence. Child process snapshots pin the embedded catalog revision and
  refuse a mixed-version mismatch. See
  [the model catalog contract](docs/model-catalog.md).

- Matrix channel support is now opt-in with the `channel-matrix` Cargo feature.
  Default and release binaries omit Matrix; source builds can enable it with
  `--features channel-matrix`. Onboarding only offers Matrix in an enabled
  build, while `prx doctor` and channel startup report a configured Matrix
  channel as unavailable when the running binary lacks the feature.

- The former internal `agent::loop_` module and its positional turn helpers are
  removed. Internal entrypoints now admit their source through their owning
  adapter and invoke the typed `agent::turn_engine::run_turn` API with
  `TurnRequest`, `TurnServices`, and `TurnDelivery`. There is no old-path
  compatibility facade. This is a Rust source-layout break only; it requires no
  stored-data or configuration migration. See the
  [source migration and module ownership notes](docs/agent-turn-engine-migration.md).

- `[causal_tree]` has a new schema (the decision plane). A configuration
  written by an earlier release is mapped on load and written in the new form
  on the next save, currently with `schema_version = 2`. Keys left at their old default
  take the new default. Other values move to their new home, for example
  `policy.max_branches` to `policy.max_candidates` and
  `policy.rehearsal_timeout_ms` to `rehearsal.timeout_ms`. Under D-073/D-074,
  versioned schema 1 or current schema 2 plus `enabled = false` stays disabled, including
  an init-default sidecar that also records false. Only recognized unversioned
  legacy-default signatures, including the old bare false template, treat that
  false as unset; unversioned false with modern non-legacy settings stays
  explicit. Loading alone does not rewrite the file. The load
  refuses a legacy value that has no equivalent or does not fit its new key,
  naming the file and key and never the value. Each refusal, its exact
  error and the fix:
  - `w_confidence` other than `0.5`: `<file>: causal_tree.w_confidence holds a
    non-default value with no equivalent in this release; the single
    confidence weight is retired; set the weights in
    [causal_tree.scoring.weights] and remove the key`. Fix: remove the key and
    set `[causal_tree.scoring.weights]` if you need other weights.
  - `policy.default_side_effect_mode` other than `"ReadOnly"`: `... holds a
    non-default value with no equivalent in this release; rehearsal is
    read-only (CDP 9.3); remove the key`. Fix: remove the key.
  - A legacy key and its replacement both set: `... is set together with
    causal_tree.<new key> (in <file>), the key that replaces it; keep only
    causal_tree.<new key>`. Fix: delete the legacy key.
  - `policy.max_branches` above 255, or a negative or oversized
    `policy.rehearsal_timeout_ms` or `policy.circuit_breaker_*`: `... holds a
    value causal_tree.<new key>, the key that replaces it, cannot hold; set
    causal_tree.<new key> within its documented range and remove the key`.
  - A moved value outside the new range: `policy.max_branches` above 32,
    `policy.rehearsal_timeout_ms` above `policy.extra_latency_budget_ms`
    (500 unless set), `policy.circuit_breaker_threshold` above 100, or
    `policy.circuit_breaker_cooldown_secs` above 3600. These fail validation
    with `causal_tree.<new key> must be <range>`, for example
    `causal_tree.rehearsal.timeout_ms must be at most
    causal_tree.policy.extra_latency_budget_ms`. This happens even with
    `enabled = false`. Fix: set the new key within its documented range and
    the existing approved budget; this candidate does not relax performance
    or admission budgets.
  - A remote `https` decision endpoint now needs
    `causal_tree.backend.remote_enabled = true`. A literal loopback endpoint
    does not.

- Turns use source-bound decision authority, selected retrieval and constrained
  capabilities. Recovery retains authenticated input/decision/terminal evidence
  and owned backend work; interrupted or uncertain execution is not relabeled
  successful or automatically resent. Child replay separates logical lineage
  from the actual durable store namespace.
- The local Router candidate adds bounded KNN with a concrete local hash
  embedder, purpose-bound history reads and dependent model readmission. Learning
  uses actual serving and terminal evidence; newly constructed embedded Agents
  do not inherit an earlier session's statistics. New authenticated Router
  projections require readers that understand them.
- Supported premium AutoMix escalation now reserves and settles its own
  physical attempt within the parent allowance; failure retains the cheap
  reply and any incurred liability. Separately billed embedding and auxiliary
  Channel vision summaries remain blocked by `BudgetUnproven`; ordinary chat
  authority does not permit those additional sends.

- `[agent] tool_dispatcher` is removed because it was never read: the tool-call
  wire form follows the provider's capabilities. A file that still carries it
  loads with a deprecation warning and the value is ignored. Likewise
  `[causal_tree.observability]` (`decision_log`, `metrics`, and the earlier
  `write_decision_log` / `write_metrics`) is removed; a file that carries it
  still loads, the keys are dropped and the load logs which. Decision events
  follow the configured `[observability]` backend. See the
  [upgrade actions](docs/migration-unreleased.md).

- Native and plugin hooks deliver through a bounded background queue, with
  bounded per-event delivery and shutdown draining. Delegate and spawned
  children share the parent's hook manager. Selection receipts and recovered
  terminal skill settlement run outside the turn path; uncertain outcomes do
  not train successful skill use.

### Fixed

- Local v0.8.165: retain authenticated discovered capabilities, canonicalize
  named skills and their loaders, preserve scoped memory retrieval, and refresh
  chat capability catalogs after quiescent lifecycle changes. Record gate
  rejection counts and classify shell execution using its actual catalog class.
- Separate approval proposal history from the current request without changing
  permission policy. Repair assessment protocol fixtures and asynchronous test
  ownership, and synchronize the cost-lock test on its durable usage event.
- Observe CI test resource usage and termination while preserving the existing
  guarded test command, exit status, network restrictions and assertions.

- Local v0.8.164: review tool-backed chat completion drafts against the request
  and observed results, with one corrective attempt for unsupported delivery
  claims. Preserve metric definitions and expose uncertain completion explicitly.
- Align execution-state colors across tool cards, activity, sessions and worker
  status: active cyan, success green, failure red, waiting/cancellation yellow.
  Cancelled pending tool cards now retain a distinct cancellation label.

- Local v0.8.163 shell patch: retain typed process start, exit/signal, output
  completion and truncation facts through tool wrappers, execution receipts,
  cancellation and idempotent replay. Agent result handling uses typed status.
- Tool-enabled Chat assesses final replies with no tool results, using the
  configured model and one bounded corrective execution round. Invalid or
  uncertain assessments fail explicitly. This prediction does not establish
  task completion and does not change permission or sandbox policy.

- Invalid saved model settings are dropped or clamped with diagnostics at
  runtime and remain readable in the Console for repair. Misspelled route keys
  are refused at load. Retired-model migration refuses changes that would
  silently discard a model variant.
- Catalog parameter preparation preserves caller precedence, required provider
  output limits and adapter defaults for undeclared models. Streaming system
  prompts use OpenAI's native chat transport. Doctor recognizes custom Cargo
  build directories from their layout.
- Router learning is serialized within its existing deadline. Decision-store
  preparation, cleanup and accounting persistence retain ownership through
  cancellation without blocking Tokio workers or widening admission budgets.

- Existing configurations no longer mistake the previously serialized 500 ms
  decision latency default for an operator override when selecting a hosted
  decision backend. Published cache and long-context tariffs are retained in
  billing, OpenRouter `:free` is zero-cost while `:online` remains explicitly
  unpriced, automatic Router candidates exclude retired or unpriced rows, and
  onboarding marks selections that need a `[cost.prices]` override.

- OpenRouter's release default and recognized upstream models remain
  cost-admissible when `[cost.prices]` is empty. Router ranking estimates are
  no longer treated as input/output billing tariffs, and the Router-only
  `ollama/*` row no longer marks every local model as non-vision, 32K-context,
  or catalog-verified.

- A tool the user names exactly in a message (for example an MCP tool that
  needs approval) now produces an approval request instead of a plain answer
  when a verified approval scope exists. The override applies only to exact
  mentions and still needs the bound call fingerprint, an approval channel and
  a non-read-only turn; an unnamed tool never triggers it.
- The PostgreSQL memory backend now counts useful recalls
  (`increment_useful_count` incremented nothing before). An unknown id updates
  nothing and is not an error, as in SQLite.

### Security

- Raise the minimum Rustls, trusted-root bundle and Wasmtime patch versions.
  A dated `RUSTSEC-2026-0381` policy exception remains for `webpki-roots` 0.26.11,
  which re-exports patched 1.0.10 roots; review by 2026-11-21 or when upstream
  removes the bridge. This exception does not make an unfiltered advisory scan
  clean. See [dependency policy](docs/security.md#dependency-advisory-exception).

- **Breaking: WASM plugins are off and need operator trust.**
  `[plugins] enabled` defaults to `false`; nothing under `<workspace>/plugins`
  is scanned or loaded until it is set to `true` (restart required). Existing
  installs must set `[plugins] enabled = true` **and reinstall each plugin**
  with `wasm_plugins_manage install` (passing `grant_permissions`; the approval
  is high risk and bound to the plugin name, component hash, manifest hash and
  permissions). The `.prx-managed` marker no longer confers trust, a plugin
  without a record in `plugin-trust.json` (beside `config.toml`) is refused, and
  an optional permission is granted only through that record. Outbound
  `http-outbound` / `websocket-outbound`: an empty `http_allowlist` now denies
  every URL, entries are URL patterns (`https://host/*`, `*.` subdomains; the
  old string-prefix form `https://host*` is a manifest error), private,
  loopback, link-local, CGNAT and metadata addresses are refused (also after DNS
  and on redirects), and `max_http_requests_per_call` is enforced. Writing under
  `plugins/` or to the trust file or cache with the file tools is a high-risk
  operation. The precompile cache moved out of the workspace to `plugin-cache/`
  beside the trust file and is keyed by SHA-256; old `plugins/.cwasm-cache` is
  ignored. See `docs/configuration.md` (WASM plugins).

- Worker transport signing keys are published without clobbering an existing
  key, existing key permissions are tightened, and a per-process fallback logs
  its cause. Recursive approvals retain the original run's child slot and
  balance across authenticated resume.
- `hooks.json` rejects working-directory overrides, so hook actions retain the
  admitted workspace boundary.

## [0.8.162] - 19 September 2026

### Fixed

- The MCP owner id is composed verbatim from issuer and subject, so every
  owner id, identity binding, idempotency scope and rate-budget key is
  byte-identical to earlier releases for every input (the 0.8.159 encoding
  of `:` and `%`, which would have moved the id of any issuer URL or SPIFFE
  subject and orphaned that caller's history, is withdrawn before release).
  The delimiter-collision class is closed at configuration load instead:
  `mcp_server.jwt_issuer` may not equal, or start with, a built-in origin
  name (`spiffe`, `mtls`, `anonymous`) followed by `:`.
- `document_get_chunk`, which is exposed over MCP by default, applies the
  same owner isolation as the other reads: an owner-isolated caller sees a
  chunk only when its owner id matches, an unattributed chunk is hidden from
  such a caller, and non-isolated callers are unchanged.
- The memory-draft lifecycle memory events now record their owner in both
  adapters, so draft rows created at session or private visibility are
  attributed from birth instead of being invisible to their own
  owner-isolated author. Document-ingest events record the owner as well;
  they still carry no session key, so a session- or private-visibility
  ingest event remains unreadable through the session arms (tracked
  separately).

## [0.8.161] - 19 September 2026

### Changed

- The architecture guard decides tool-execution exemptions by binding and call
  count, never by name: a field or accessor receiver (`self.conn`,
  `checkout.client_mut()?`) carries no binding and must be listed as a reviewed
  site; a producer expression is matched by its canonical shape and receiver
  rather than by substring; and every allowlisted direct invocation carries an
  exact occurrence count, so a second direct tool call added inside an
  allowlisted function, a stale entry, or a shadowed handle fails the guard.

## [0.8.160] - 19 September 2026

### Changed

- The channel test that proves a two-hour turn is never cut off by a wall clock
  now keeps that turn observably progressing while it waits, so it no longer
  contradicts the idle (no-progress) detector once turn silence is measured on
  the runtime clock. A silent two-hour turn is still terminated, as documented.

## [0.8.159] - 19 September 2026

### Fixed

- MCP session and private reads are isolated by owner. Two authenticated MCP
  identities that present the same subject under different issuers no longer
  share `session`- or `private`-visibility history through `sessions_list`,
  `sessions_history`, `session_status`, `sessions_send` or `document_search`.
  Externally authenticated envelopes are marked owner-isolated; under that mark
  the `session` and `private` arms of every principal-scoped read in the SQLite
  and Postgres adapters, the legacy-key read merge included, additionally
  require `owner_id` equality, and an isolated principal without an owner id
  reads no such row. `workspace` and `global` visibility keep their shared
  contract and in-process callers are unaffected. `memory_events` gains an
  `owner_id` column through an idempotent migration (SQLite schema v16,
  Postgres v22); existing rows are preserved, stay readable by non-isolated
  principals, and unattributed rows can be assigned to an owner with the
  bounded statements documented in `docs/tools.md`. (This entry originally
  also percent-encoded `:` and `%` in the issuer and subject components of
  the owner id; that change is withdrawn in 0.8.162 before any release.)

## [0.8.158] - 19 September 2026

### Fixed

- The idle (no-progress) hang detector measures a turn's silence on the tokio
  runtime clock (identical to `std::time::Instant` in a release build), so its
  regression tests can drive time deterministically instead of racing a loaded
  CI runner. The tool-execution idempotency ledger's reservation and terminal
  writes are recorded as progress once they return; a write that never returns
  still records nothing, so a wedged blocking pool is still terminated. No
  threshold, default or configuration bound changed.

## [0.8.157] - 19 September 2026

### Fixed

- The architecture guard no longer exempts a direct tool execution because of
  the name its receiver happens to have. Every `execute` call form is recorded,
  and a call is exempt only when the receiver's binding in the enclosing
  function proves a non-tool type or the site is listed with its file, function,
  receiver, exact call count and cited declaration. Shadowing a database handle
  with a `Tool`, an extra call at a listed site, or a stale entry now fails the
  guard.

## [0.8.156] - 19 September 2026

### Fixed

- The fabricated `[Used tools: ...]` marker cleaner and its corrective-retry
  detector now follow CommonMark fenced-code rules through one shared fence
  walker: a closing fence must use the opening fence's character, be at least
  as long and carry only trailing whitespace; a fence may be indented up to
  three spaces; a backtick fence's info string may not contain a backtick; an
  unterminated fence runs to the end of the text. Prose after a mixed fence is
  no longer mistaken for code (the marker is detected and stripped again), and a
  marker inside a longer fence is no longer deleted out of a code example.

## [0.8.155] - 18 September 2026

### Fixed

- A chat session that reports on an assignment the operator has already
  killed is now refused with `assignment_cancelled` (HTTP 409) carrying the
  cancellation summary, instead of being answered with the operator's result
  sequence as if its own report had been recorded. Genuine replays of the
  session's own report still return the original sequence.
- The mailbox pull samples the poll counter and the wall clock inside the
  critical section that mints the ordering revision, so a higher revision can
  never carry a lower poll count.
- The MCP rate limiter keeps each caller's window across configuration
  reloads; changing `mcp_server.rate_limit_rps` adopts the new budget in place
  instead of resetting every caller.
- Tests: the discovery-routing exclusion tests use a registry where discovery
  would expose an excluded tool, so they fail if exclusions stop outranking
  discovery; the gateway mailbox contention test restores the process store it
  swaps in.

## [0.8.154] - 18 September 2026

### Fixed

- The unspaced-script table behind discovery routing is expressed as code
  point ranges and its test fixtures use Thai text, so the repository guard
  that keeps CJK characters and escapes out of `src/` and `tests/` passes
  again. Routing behaviour is unchanged.

## [0.8.153] - 18 September 2026

### Added

- `POST /mcp/v1/tools/call` honours an `Idempotency-Key` header (trimmed,
  256-byte cap shared with `/webhook`), scoped per caller as
  `{prx_owner_id}:{key}` and attached to the durable tool idempotency ledger,
  so a transport retry with the same key executes once and replays the first
  response, a reused key with a different body is rejected, and two callers
  sharing a key string both execute. With a key but no ledger-capable memory
  backend, side-effecting tools fail closed with an explicit error while
  read-only tools proceed; without a key, behaviour is unchanged and retries
  are not deduplicated.
- `mcp_server.rate_limit_rps` is now enforced on `/mcp/v1/tools/call` as a
  per-caller one-second budget (`0` disables); over budget returns 429.

### Changed

- `tools/list` on the MCP endpoint reports the real effect (`readonly` or
  `act`) of each exposed tool instead of a hard-coded `readonly`, and config
  load warns when `mcp_server.exposed_tools` names a side-effecting tool.

## [0.8.152] - 18 September 2026

### Fixed

- An established chat session with a narrow pinned tool set can now discover a
  different capability on a later substantive request that the keyword table
  does not recognise (another language or an unrecognised paraphrase). Such an
  unrouted turn is classified structurally, by concrete objects (URLs, paths,
  flags, code spans) or request weight measured per script class, and earns a
  one-turn discovery exposure of the tools operator policy allows; the exposure
  is never absorbed into the session, so greetings, closings and one-word
  follow-ups still republish the pinned set. Channel exclusions, model
  allowlists and worker manifests are unchanged and still outrank discovery.

## [0.8.151] - 18 September 2026

### Changed

- Skills catalog tests pin both community skill roots (open-skills and
  OpenClaw) inside each fixture's own temporary directory instead of falling
  back to the home-directory defaults, so a machine holding real community
  checkouts no longer fails twenty unrelated tests. Default resolver behaviour
  is unchanged and still covered by its own tests. Test-only change.

## [0.8.150] - 18 September 2026

### Fixed

- `prx init --force` no longer hides a committed configuration reset when a
  later step fails. Post-commit work (defaults sidecar, workspace tree,
  scaffolding, permissions) is grouped after the commit; a failure there is
  recorded on the report, so the reset warning, the exact unique archive path
  and the preserved settings are still printed together with an `ERROR:` line,
  and the command exits non-zero naming both the reset and the failing step.
  A real CLI integration test covers the obstructed-workspace case.

## [0.8.149] - 18 September 2026

### Fixed

- The vector candidate window is now ordered by a monotonic `update_seq`
  column maintained by triggers instead of `rowid`, so a refreshed old memory
  stays eligible for vector recall when more rows than the cap match. The
  column is covered by a partial index (`provider, model, dimensions,
  update_seq` where an embedding exists) and existing databases migrate on
  open with the sequence backfilled from `rowid`, preserving their candidate
  set. The FTS update trigger now fires only when `key` or `content` change,
  which also stops metadata-only updates from rewriting the FTS index. The
  candidate cap policy is unchanged.

## [0.8.148] - 18 September 2026

### Fixed

- Chat assignment mailbox persistence is now ordered, idempotent and atomic.
  Every store write carries the revision it was planned at and stale flushes
  write nothing, so a slow pull can no longer overwrite a newer acknowledgement
  on disk or roll liveness counters back; existing databases gain the revision
  columns on open. Re-attaching the store merges the result feed by sequence
  instead of duplicating it. Completion and deregistration cascades retire the
  assignment and record its result in one SQLite transaction, and a replayed
  report answers with the original sequence. Gateway mailbox handlers run their
  SQLite work on the tracked blocking pool with one contention budget per
  request, so a locked database no longer stalls unrelated HTTP requests;
  degradation is visible through the pool statistics surface.

## [0.8.147] - 18 September 2026

### Fixed

- Fabricated `[Used tools: ...]` markers embedded inside a sentence are now
  handled with the same rules as whole-line markers: an assistant response
  carrying one without a real tool execution spends the corrective retry, and
  the marker is removed before streaming, history, compaction summaries,
  channel replay and TUI session resume. Fenced code blocks, inline code
  spans, other bracketed prose, user turns, native tool-call ids and reasoning
  boundaries are preserved.

## [0.8.146] - 18 September 2026

### Changed

- The architecture guard in `tests/architecture_boundaries.rs` now inventories
  every direct `Tool` execution form (`execute`, the cancellation variants,
  `execute_named*`, UFCS and fully qualified calls, multi-line chains) with a
  token-level scanner that blanks comments and string literals first. Every
  call site outside `ToolExecutionService` must appear in an explicit allowlist
  with its reason, and every gateway call site must document the gate chain
  that replaces the service (`GATEWAY_DIRECT_TOOL_INVOCATION_GATES`), which now
  records both `post_channel_send` and `post_config_reload`. No production
  code was rerouted.

## [0.8.145] - 18 September 2026

### Fixed

- Schema composition (`allOf`, `anyOf`, `oneOf`, `if`/`then`/`else`) is now
  evaluated for scalar and array values, not only objects. A field published as
  `{"allOf": [{"type": "integer", "minimum": 1}]}` previously compiled its
  member and never evaluated it, so invalid scalars and arrays reached the
  executor unchecked. Production execution-service tests prove such arguments
  are rejected before the backend runs; unfollowable references and cycles
  still compile to no constraints and are documented as such.

## [0.8.144] - 18 September 2026

### Changed

- Release publication is now gated on the exact tag SHA: a new `release-gate` job
  reads the newest completed `CI Run` and `Sec Audit` runs for that commit and
  fails closed when any required job is missing, skipped, failed, cancelled, or
  still running after a bounded wait. The decision logic lives in
  `.github/workflows/scripts/release_gate.py` with recorded fixtures and a local
  test runner (`scripts/ci/release_gate_tests.sh`). The gate job requests
  `actions: read`. See `docs/release-gate.md`.

## [0.8.143] - 17 September 2026

### Fixed

- A stored `[Used tools: ...]` marker no longer reaches the model through the
  quoting surfaces. 0.8.137 closed the paths a *newly written* marker takes, but
  the ~150 assistant rows that started the imitation were still quoted back into
  every prompt by `[Current session context]`, `[Recent shared workspace events]`,
  the replayed conversation turns and `[Document evidence]` -- and those builders
  flatten content to a single line, which turned a whole marker line into an
  in-line fragment the line-level detector could never see again. Assistant-role
  quoted content is now stripped before it is flattened, with a second,
  sentence-safe strip for markers that are already in-line
  (`strip_inline_fabricated_tool_markers`: only a `[Used tools: ...]` fragment
  that names at least one tool and closes on the same line is dropped; every
  other bracketed text is left byte-for-byte alone). User turns are still never
  rewritten, and persisted rows are still untouched.
- Recalled OS-paging context pages are stripped the same way. A page is a
  verbatim transcript of earlier turns, so the markers written before 0.8.137 sat
  in the recall text as well.
- A marker written in the same response that carries real tool calls no longer
  enters history. That text became the assistant message requesting the batch,
  which the final-response guard never inspects, so it survived into compaction,
  summaries and the next prompt.
- A tool batch now counts as tool use only once at least one call came back with
  a result that is neither an error nor a denial. The flag was set at dispatch,
  so a batch whose every call was refused by the permission layer or the
  idempotency ledger silently spent the turn's right to a corrective retry.
- The chat mailbox database keeps its `-wal` and `-shm` sidecars `0600`, not just
  the database file. Under `journal_mode = WAL` everything written since the last
  checkpoint lives in the sidecar, and SQLite created those with the mode of the
  main file it found: the file the module promised was owner-only held a 4 KiB
  header while the assignment bodies and plaintext origins sat next to it
  world-readable. The database file is now created `0600` before SQLite opens it
  (so sidecars are born private) and all three are restricted after migration (so
  a database an older build left behind is fixed on open). The
  "the token is nowhere in the file" assertion, which read the empty main file
  and could not have failed, now scans all three.
- `synchronous` is now `FULL` for that database. Under WAL with `NORMAL` a commit
  is not flushed, so a power cut -- the incident this store was built after --
  could take back an acceptance the caller had already been given, while the
  module documented "accepted" and "durable" as the same instant.
- A chat pull no longer performs its SQLite writes while holding the session
  state lock. The writes are planned under the lock and executed after it, and
  the mailbox connection now uses a bounded busy handler (5 s) instead of the
  unbounded one: a second process holding the database lock used to block a chat
  pull indefinitely, which is precisely the outage the mailbox's "a failed write
  costs durability and nothing else" trade-off exists to avoid, and the tested
  error branch was unreachable for the real store.
- A chat re-registers itself at most once a minute. A daemon that answers every
  pull with "unknown session" made the poller register again -- and announce it
  -- every 1.5 s.
- `prx doctor`'s daemon-PATH check no longer demands its own directory when that
  directory is a Cargo build output. `cargo run -- doctor` and
  `./target/release/prx doctor` warned about a healthy daemon and told the
  operator to add a build directory to the unit's `PATH`. The required directory
  now comes from the daemon binary recorded in `daemon_state.json` (the daemon
  writes `binary_path` there), falling back to the doctor's own directory only
  when it is not a build directory.
- `prx doctor` checks that the pid in the daemon state file still belongs to a
  prx process before reading `/proc/<pid>/environ`. A reused pid made the daemon
  PATH verdict come from an unrelated process' environment; it is now an explicit
  skip.
- The six daemon-PATH helpers in `src/doctor/mod.rs` are compiled only where they
  are used. On a non-Linux target they were dead code, so `cargo check` for
  macOS and Windows carried six `never used` warnings against the zero-warning
  rule.

### Changed

- Narrowed three CHANGELOG claims in the unreleased 0.8.137, 0.8.140 and 0.8.142
  entries to what their code actually does: "or replayed", the enforcement scope
  of the `git_operations` action contract, and the mailbox database's `0600`
  promise plus the byte-level token assertion behind it.

## [0.8.142] - 17 September 2026

### Added

- The daemon's chat-session mailbox is now durable. `chat_sessions` kept its
  registry and every queued assignment in process memory, and said so: a daemon
  restart forgot every session and every assignment somebody had already been
  told was accepted, and every `prx chat` had to register again before it could
  be given work. Registrations, queued assignments, deliveries,
  acknowledgements, deregistrations and results are now written through to
  `{workspace}/state/chat-mailbox.db` (SQLite, owner-only, parameterised
  throughout) before the caller is answered, and the gateway replays the file on
  the way up -- the one startup path both `prx gateway` and the daemon's
  supervised gateway pass through, so there is a single attachment point and the
  replay is idempotent against the supervisor restarting the gateway in-process.
  A chat keeps its session id *and* its token across the restart: only the
  token's SHA-256 is stored, so the comparison that authenticates the first pull
  after a restart is the comparison it always was, and
  `the_mailbox_file_never_holds_a_plaintext_token` asserts the secret appears in
  none of the stored rows. Work handed out and never acknowledged returns to the
  head of the queue on replay, exactly as it does on the next pull; work that
  *was* acknowledged is restored as acknowledged, because the chat holding it
  usually outlives the daemon and redelivering would be the runtime deciding for
  it that it had lost work it is still doing. Liveness is restored from the
  stored evidence rather than reset, so a chat that died with the daemon reads
  as `silent` instead of as freshly `polling`.
- Durability never costs availability: a store that cannot be written logs at
  `error` and the in-memory mailbox carries on, so a full disk degrades the
  guarantee instead of refusing live work.
  `a_store_that_fails_every_write_still_delivers_work` holds that trade-off to
  an assignment being accepted, delivered and reported while every write fails.

## [0.8.141] - 17 September 2026

### Fixed

- The session worker's manifest is now bound to its tool filter in one place.
  `run_validated_manifest` read `manifest.allowed_tools` and
  `manifest.channel_excluded_tools` out at the call site and handed them to
  `select_tools_for_worker`, and no test reached that wiring: the covering test
  called the filter with a list it computed itself, so replacing the exclusion
  argument with `&[]` left the suite green even though the worker lost a layer of
  the channel boundary. The call site now goes through
  `select_tools_for_manifest(source, &manifest)`, which cannot be handed a list
  that did not come from the sealed manifest, and
  `a_worker_manifest_binds_its_channel_exclusions_to_the_tool_filter` drives that
  binding, with the architecture guard
  `a_session_worker_selects_its_tools_through_its_manifest` holding the call site
  to it -- a unit test on the binding helper alone does not close this, because
  the call site can stop using the helper. No behaviour change: the worker's own
  tool loop already re-filtered against the inherited list, so this closes a test
  gap in a redundant defence rather than an escalation path.

### Changed

- The gateway's two launch paths register one tool surface from one body. The
  gateway the daemon runs (rebuilt on every hot reload) and a standalone
  `prx gateway` each carried a symmetric copy of the same block — the channel
  routing registry, `message_send` behind Signal, `sessions_spawn`
  unconditionally, `config_reload` — and only the daemon copy had tests, so a
  change to one could silently give the two launch modes different tools. Both
  now call `register_gateway_turn_tools`, and
  `both_gateway_launch_paths_publish_the_same_tool_surface` asserts the two paths
  publish the same tool names. The published surface is unchanged: 37 tools
  without Signal, 38 with it.
- Two architecture guards in `tests/architecture_boundaries.rs` keep both of the
  above single. `a_session_worker_selects_its_tools_through_its_manifest` pins
  that `run_validated_manifest` selects through `select_tools_for_manifest` and
  that no other production site in the module calls the tool filter directly;
  `both_gateway_launch_paths_register_their_tools_from_one_body` pins that
  `build_gateway_turn_runtime` and `run_gateway` both go through
  `register_gateway_turn_tools` and that `sessions_spawn` is constructed at
  exactly one production site in the gateway. Both scan the source text, so
  re-inlining either seam fails a test instead of shipping.
- `docs/channels.md` documents what a gateway without Signal does with a
  sub-agent result. `sessions_spawn` is registered on every gateway, but with no
  IM channel the completion announcement is recorded in a `tracing` line rather
  than pushed anywhere, so the result has to be pulled back with
  `spawn_batch` + `join`, `sessions_list` / `sessions_history`, or
  `GET /api/runtime/tasks`.

## [0.8.140] - 17 September 2026

### Changed

- Every action-dispatched tool is now held to the shared action contract
  (`tools::schema::action_contract::assert_action_tool_contract`), not just the
  five wired in 0.8.133. `mcp_call`, `git_operations`, `gateway`,
  `skills_manage`, `composio`, `nodes`, `subagents`, `proxy_config`,
  `chat_schedule`, `managed_session` and `hooks_manage` each gained a test in
  their own module, bringing the enforced set to sixteen surfaces. One of those
  sixteen is enforced on a narrower discriminator than it dispatches on:
  `git_operations` dispatches on `operation` (ten values) and the shared contract
  reads `action`, so what it holds there is the four-value `'stash'` sub-action
  enum. `docs/tool-schema-and-child-capability-parity.md` records that gap; the
  ten `operation` values are described but not contract-enforced. The contract
  requires that the tool-list description, the `action` parameter's own
  description, and the description of every parameter an action cannot be called
  without each name that action, so a capability can no longer be published as a
  bare enum identifier the model has to guess at.
- Rewrote the tool and parameter descriptions those eleven tools publish so each
  names its actions explicitly: `mcp_call` now spells out `'call'`, `'list'`,
  `'status'` and `'refresh'`; `git_operations` names its ten operations and the
  four `'stash'` sub-actions; `gateway`, `nodes`, `subagents`, `skills_manage`,
  `proxy_config`, `chat_schedule`, `managed_session` and `hooks_manage` name
  every enumerated action and say which action each required parameter belongs
  to; `composio` names `'connect'` and `'execute'` on the parameters those two
  actions require. No executor behaviour, action enum or required-field set
  changed.
- Added the missing `action` parameter description to the `skills_manage`,
  `proxy_config` and `hooks_manage` schemas and the missing `event` description
  to `hooks_manage`. These were published with no description at all, leaving
  the model the bare property name; the enums, defaults and conditional
  requirements are unchanged, so existing calls validate exactly as before.

## [0.8.139] - 17 September 2026

### Added

- `prx doctor` now inspects the live daemon's own `PATH` instead of only the doctor
  process's. It takes the pid from the daemon state file, reads `/proc/<pid>/environ`
  on Linux, and checks that the daemon's `PATH` contains the directory the running
  `prx` binary lives in plus `~/.cargo/bin` when that directory exists. A missing
  directory is reported as a warning naming the directory and the fix — add
  `Environment="PATH=…"` to the unit or re-run `prx service install` — which is the
  case for hand-written units that were never given the installer's absolute `PATH`
  and therefore make the shell tool answer `sh: prx: not found` inside the daemon.
  When the `PATH` is complete the check prints the daemon `PATH` it saw. The check
  never turns the run red on its own: a state file without a pid, an unreadable or
  dead `/proc` entry, and non-Linux hosts are all reported as an explicit skip. Both
  `prx doctor` and `prx doctor runtime` run it.

## [0.8.138] - 17 September 2026

### Changed

- Recalled OS-paging context pages are now framed as history instead of arriving as bare
  quoted text. The injected recall message keeps `[Recalled context from earlier in this
  session]` as its first line and adds a history notice directly underneath: the excerpts
  are a verbatim transcript of earlier turns, every number, version, commit hash, status,
  path, and command output in them describes the state at the time it was recorded, they
  must not be presented as something done, run, or verified in the current turn, and a
  current value has to be re-measured with a fresh tool call. Each excerpt is also
  introduced by its own `[page evicted_at=<timestamp>]` source line (taken from the page
  chunk's creation time, reduced to `[page]` when the backend supplies none) so the model
  can see how old the excerpt is. Recall thresholds, page counts, injection role, and
  injection position are unchanged.

## [0.8.137] - 17 September 2026

### Fixed

- A fabricated `[Used tools: ...]` line can no longer be claimed or delivered, and the
  replay path through cached channel turns is closed.
  A final response that carries such a line while the turn never dispatched a tool now
  spends the existing corrective retry; if the next response still carries one, only the
  marker lines are removed and the real answer is still delivered (a response that is
  nothing but a marker keeps failing closed as before). The surviving text is stripped
  before it reaches the stream, the history, or the recorded assistant message, and
  cached channel turns are stripped again on the way back to the model in both
  `normalize_cached_channel_turns` and `merged_history`. Previously the runtime only
  rejected a response that was *entirely* a marker, so a marker appended to a real answer
  was persisted, replayed, and imitated: a WhatsApp session announced tool runs for a week
  without ever emitting a single tool call. Persisted rows are untouched — only the copy
  handed to the model and the user is cleaned. The other routes a *stored* marker takes
  back into a prompt — the session and shared event preambles, recalled context pages, and
  the assistant message that carries a real tool batch — are closed in 0.8.143.

## [0.8.136] - 16 September 2026

### Fixed

- The gateway webhook turn's spawn boundary is now enforced at the production seam.
  Seeding the turn's spawn execution context and scoping the tool loop inside it moved
  into a single `within_gateway_turn_spawn_context` function, covered by a test that
  reads the context exactly as `sessions_spawn` does, plus an architecture guard that
  the webhook turn still routes through it and scopes no context of its own. Previously
  only the context builder was covered, so emptying the inherited exclusion list at the
  call site would have let a sub-agent spawned from a webhook turn reach tools the
  operator hid from the gateway, with the whole suite green.

### Changed

- The `sec-audit` workflow's Miri comment now quotes the measured start-up cost
  (about 3 minutes over this test binary) instead of an unsourced ten-minute figure.

## [0.8.135] - 16 September 2026

### Fixed

- The scheduled `Sec Audit` Miri job runs an explicit allowlist of pure-computation
  modules instead of the whole library. `cargo miri test --lib` could never pass:
  `ring` resolves its CPU feature flags through the foreign function
  `OPENSSL_cpuid_setup` before any primitive runs, Miri refuses foreign calls, and
  the refusal aborts the entire test binary at the first test that touches crypto —
  which is why the run reported only `test exited abnormally` with no error text.
  `ring` sits on the witness-keyring, session-worker HMAC, GLM signing and rustls
  provider paths, so ignoring the one reported test would only move the abort. The
  library's ~6700 unit tests, many of them async or filesystem-bound, do not fit
  Miri's isolation model or the job's 45-minute budget either. The job now runs
  `agent::stream_buffer`, `providers::utf8_stream` and `memory::chunker` under
  `-Zmiri-strict-provenance` — 51 tests, clean — with the admission rule and the
  remaining `unsafe`-coverage gap recorded in the workflow. No undefined behaviour
  was found and no production code changed.

## [0.8.134] - 16 September 2026

### Fixed

- Gateway: `sessions_spawn` is now registered on every gateway, not only when a
  Signal channel is configured. The channel passed to the tool is only the
  fallback destination for a run's completion announcement, so a deployment
  without Signal silently lost the ability to start sub-agents from a webhook
  turn. Signal remains the announce destination wherever it is configured;
  without it the gateway falls back to its own sink, which records the
  announcement in the log — the result itself stays available through the tool's
  `join` action, `sessions_list` / `sessions_history`, and
  `GET /api/runtime/tasks`. No new outbound transport and no new listener.

### Changed

- Gateway: a webhook turn now seeds a turn-root spawn execution context. A
  sub-agent started from that turn inherits the turn's run id as its parent
  (previously it had none) and the gateway's own hidden tool names. The gateway
  is not an IM channel and has no `channel_exclude` list, so the inherited
  boundary is exactly `tool_tiering.always_exclude`: a spawned sub-agent's tool
  surface is the gateway's own surface minus what the operator hid from it, and
  `always_include` is unaffected.

## [0.8.133] - 16 September 2026

### Changed

- Hold every action-dispatched tool to the *whole* schema contract, not just the
  half of it that fits in a conditional-required clause. `assert_action_schema_contract`
  now also requires the `action` enum's own description to name every action it
  enumerates, and a new `assert_action_tool_contract` requires the tool-list
  description to name them too — the two pieces of text a model reads before it
  can choose a tool and then an action. Both checks used to exist only inside
  `sessions_spawn`'s private test module, which is why the convention had
  silently stopped holding elsewhere: `cron`, `xin` and `wasm_plugins_manage` all
  shipped `"Action to perform."` as the entire action description, `xin`'s
  tool-list summary named none of its 23 actions, and `message_send` advertised
  two of its six. All five schemas are brought into compliance. The 0.8.116 note
  that the schema-contract tests "continue to hold" was true only of
  `sessions_spawn`; it holds across all five from this version.

### Fixed

- Stop `docs/tools.md` contradicting itself about what an IM channel turn may
  do. The entrypoint table said hooks were unavailable on a channel supervisor
  and its footnote listed seven excluded tools, while the routing section below
  listed fifteen — hooks in fact fire normally and only the management and
  status tools are hidden. Both places are now derived from
  `DEFAULT_CHANNEL_EXCLUDED_TOOLS`, and a new section explains the two distinct
  reasons a tool can be absent from a turn: intent routing, which
  `[tool_tiering] always_include` overrides by name, and channel exclusion,
  which outranks routing entirely.

## [0.8.132] - 16 September 2026

### Fixed

- A corrective retry no longer hands the model a second consecutive user turn,
  and labels its own words. The instruction was pushed as its own `user`
  message, producing `[system, user, user]`: no provider in this crate merges a
  same-role run, and a strict chat template rejects the alternation break
  outright. It is now appended to the trailing user turn as a paragraph marked
  `[system note]`, so the request shape is unchanged and anything reading the
  turn back — including a model that quotes it at the user — can tell the
  runtime's instruction from the operator's words. The system prefix is still
  byte-identical across the retry.
- A delegate or spawned sub-loop records its own
  `context.compaction.degraded` event. The child inherits the parent's
  `source_message_event_id`, so both carried the same `turn_key`, and the
  per-turn idempotency key collapsed the two events into one: a turn in which
  parent and child both degraded reported only the parent. The child runtime
  now derives a nested turn key, and the session worker does the same for each
  segment it runs. Repeated degradation inside one runtime is still one event.
- `prx init --force` exits non-zero when a setting is reset because this build
  can no longer represent it. A key whose parent the templates now write as a
  scalar is data loss exactly like one the rewriter could not place, but it
  only printed a warning, so a script read the run as clean. It is now listed
  under its own heading in both the warning and the error.

### Changed

- The `--force` archive carries the `.init-defaults.toml` defaults record
  alongside `config.toml` and the fragments. The record is the baseline the
  next `--force` classifies against, so an archive without it could not restore
  a tree that behaves the way it did before. A tree written by an older build
  has no record and is archived without one.
- The tool-snapshot render cache decides a hit by comparing the snapshot. The
  `Arc::ptr_eq` short-circuit in front of that comparison could never return
  true — each iteration compiles a freshly canonicalized `Vec` — so it was
  removed rather than left reading as a working optimization.

## [0.8.131] - 15 September 2026

### Security

- The channel surface's hidden tool set crosses the process boundary. A
  sub-agent started with `mode: "process"`, and a session worker resumed from a
  manifest, ran with the full operations surface: the exclusion list lived only
  in a task-local the OS child never saw, and the worker registers `gateway` and
  `config_reload` itself. A conversation partner on an IM channel could
  therefore reach `gateway`, `config_reload`, `proxy_config`, `nodes` and
  `git_operations` by asking for a spawn in process mode — the same route
  0.8.130 closed for task mode, with one argument changed. The list now travels
  in `WorkerManifest`, which the parent capability seals, so it cannot be
  stripped in transit; the worker applies it after the agent's own
  `allowed_tools`, so naming a hidden tool there does not re-open it; and
  everything the worker spawns in turn inherits the same boundary. Names an
  operator re-enables through `[tool_tiering] always_include` are unaffected.
- An excluded tool published under an alias is hidden too. The exclusion was
  matched against each backend's root name, so an MCP router or WASM alias that
  answers to an excluded public name stayed exposed.
- Compiling a tool schema is bounded. `$ref` resolution pops its stack, so a
  non-cyclic document that names the same definition from `k` places at each of
  `n` levels expanded to `k^n` nodes; MCP and WASM contracts are caller-supplied
  and are compiled on their first call, so such a document could burn a turn
  inside the validator. Past the budget the remaining subtrees compile to no
  constraints and a warning is logged. The bound is a work count, not a clock:
  the same document always costs the same.
- The compiled-schema fingerprint distinguishes the three JSON number
  representations. Without a discriminator `minimum: -1` and
  `minimum: 18446744073709551615` hashed to the same eight bytes, as did `1` and
  the smallest subnormal `f64`, so two different caller-supplied contracts could
  share a cache slot.

### Fixed

- A whole number written in float form reaches the executor as an integer.
  0.8.128 made `type: "integer"` accept `200.0`, as JSON Schema requires, but
  executors read integers with `as_u64()` / `as_i64()`, which answer `None` for
  `Float(200.0)` and fall back to a default — so an accepted call silently ran
  with the wrong value and the model got no signal, where before it got a
  correctable rejection. The execution service now normalizes integral floats
  against the published schema after validation and before dispatch, including
  inside nested objects, arrays, `patternProperties`, `additionalProperties` and
  the taken branch of an `if` / `then` / `else`. A non-integral value is still a
  violation and is still rejected.
- `enum` and `const` read whole numbers the way `type` does. `serde_json`
  compares numbers by representation, so one document could accept `1.0` for
  `type: "integer"` and reject it for `enum: [1]`. Distinct 64-bit integers are
  still distinct.
- A `context.compaction.degraded` event the backend refused is retried instead
  of claimed. The turn marked itself as having recorded the event before
  attempting the write, so a backend that was briefly unavailable lost the event
  for the rest of the turn — silently, because the failure is only a debug line.
  The claim now follows a write that landed; duplicates remain impossible
  through the turn-derived idempotency key.
- The chat thinking-progress batcher flushes its final window on a failed turn
  as well as a completed one. `StreamFailed` retires the draft, so the reasoning
  that led up to the failure was dropped — the part a reader most needs.

### Changed

- The published-contract sweep derives its example calls from the schema alone.
  The generator repaired a seed against the validator's own complaints until the
  validator stopped complaining, and the test then asserted that the validator
  does not complain: the assertion was the loop's exit condition and could not
  fail. Examples are now read off `required`, `type`, `enum`, `const`,
  `minimum`, `minLength`, `minItems`, `pattern` and local `$ref`, with `if` /
  `then` / `else` decided by a predicate written in the test, and validated
  once with no repair; a contract that cannot be satisfied this way is pinned by
  name with the reason. Paired accept/reject cases cover the five keywords
  0.8.128 changed, none of which appear in any schema PRX itself publishes.

## [0.8.130] - 15 September 2026

### Fixed

- A session whose `switch` rollover keeps degrading records one
  `context.compaction.degraded` event per turn instead of one per tool-loop
  iteration. The event id doubled as the idempotency key, so every call was a
  guaranteed insert and the key could never reject anything; the key is now
  derived from the turn, and the turn also claims the write once in process. The
  pre-provider budget check alone runs on every iteration, so a long degraded
  session used to open one synchronous write transaction per iteration for the
  rest of its life.
- A corrective retry no longer rewrites the system prefix of the request. The
  "previous response was empty" and "previous response was a tool summary"
  instructions were appended as request-local `system` messages, which the
  front-coalescing pass then folded into the leading system message: the retry
  round missed the provider-side prefix cache for the whole conversation, on the
  one turn that had already paid for a wasted provider call. They ride at the
  tail of the request instead, so the system message stays byte-identical and
  every provider still sees exactly one system message at index 0.
- `switch` compaction makes progress when the cold window is nothing but tool
  round-trips. The boundary that keeps a tool result from being orphaned could
  only walk backwards, so a window that sat entirely inside one long round-trip
  chain walked back to the start, reported "nothing to compact", and left the
  session silently running on the lossy trim from then on. The boundary now
  walks forward to the first message that can head the hot window, and the
  window folds into one handoff.
- OS-paging no longer strands a tool result at the head of the hot window. An
  eviction span that ended between an assistant `tool_calls` envelope and the
  result answering it left an orphan every native provider rejects; the stranded
  round-trip is paged out with its request, so the output stays recallable
  instead of being dropped.
- The chat thinking-progress batcher publishes its final window. Reasoning that
  arrived after the last 120 ms boundary stayed in the buffer and never reached
  the live counter, so the counter stopped short of the body the completed turn
  goes on to show.

### Changed

- A sub-agent that `sessions_spawn` or `delegate` runs inside the parent process
  inherits the tool exclusions of the channel surface that spawned it. Sub-agent
  loops run without tiering of their own, so a conversation partner on an IM
  channel could reach the operations surface the channel hides simply by asking
  for a spawn. Names an operator re-enables through `[tool_tiering]
  always_include` are unaffected, and operator entry points (terminal chat,
  gateway, console) seed no exclusions. `mode: "process"` spawns and resumed
  session workers are a separate process and were **not** covered by this
  change; 0.8.131 carries the list across that boundary.
- The canonical tool order is a pure function of the exposed set even when two
  entries share a name. Duplicate names were collapsed by keeping whichever copy
  came first, so an MCP or WASM alias shadowing a built-in, or a middleware pass
  that rewrote one description, made the rendered prompt depend on registry
  order. Ties are broken by content digest instead.
- Compiling a turn's tool context no longer copies the snapshot. Canonicalizing
  it deep-copied every `ToolSpec` — tens of kilobytes of JSON schema — once per
  tool-loop iteration, and the render cache copied it a second time; the
  snapshot is sorted in place and shared.

### Removed

- The unreachable legacy chat stream driver (`#[cfg(test)]`-only, no callers).

## [0.8.129] - 15 September 2026

### Fixed

- `prx init --force` no longer discards a value written under a quoted key or a
  quoted table header. The folder decoded key paths with a bare-key scanner that
  returned nothing for a segment containing a quote, so `[cost.prices."gpt-4.1"]`
  and `"gpt-4.1" = [...]` were neither carried over nor reported: the operator's
  value was replaced by the shipped default in silence. Key paths are now
  decoded and re-emitted through the TOML grammar itself, and anything the
  rewriter still cannot place is named on stderr and exits the command non-zero
  rather than disappearing.
- Two `prx init --force` runs in the same second each keep their own archive.
  The archive directory was stamped to the second and created with
  `create_dir_all`, so the second run copied over the first run's files and the
  earlier configuration was gone. The stamp carries milliseconds, the directory
  is created exclusively, and a taken name takes a numeric suffix.

### Changed

- `prx init --force` refreshes defaults that moved instead of pinning the ones an
  older `prx init` wrote. `prx init` records the values its own templates produce
  in `.init-defaults.toml` next to `config.toml`, which lets `--force` tell a
  value the operator typed from an untouched default. The report now prints the
  three outcomes separately: preserved explicit settings, defaults this version
  adds, and untouched settings reset to a refreshed default. A tree with no such
  record keeps every value currently on disk, as before.
- `prx chat` shows the inherited embedding-default notice where a chat user can
  read it: one stderr line before the TUI takes the screen, and one line on the
  first screen of the session. The warning `dispatch` logs went to `chat.log`,
  which is exactly where the interactive entry point never looks.

### Added

- Tests for `starts_agent_runtime`, which decides which entry points announce the
  inherited embedding default and previously had none.

## [0.8.128] - 15 September 2026

### Security

- Route `Agent::execute_tool_call` through the shared tool execution service.
  The `Agent::run_single` shell called `Tool::execute_named` directly, so a
  model-authored argument document reached a tool with no autonomy policy
  decision, no approval gate, no published-schema check and no audit record —
  the second execution path left over after 0.8.126 closed the gateway one. It
  now builds the same `ToolExecutionService` every other entry point uses, with
  a fail-closed approval strategy because this shell cannot prompt anyone, and
  `AgentBuilder::security_policy` binds the policy it decides under. The runtime
  scope block is authored by the service from the agent's own context instead of
  being scrubbed in place, and the scope is deliberately not the local-operator
  tuple, so the destructive-action guard still refuses.
  `tests/architecture_boundaries.rs` fails if a direct call comes back.
  Two behaviour changes come with it. A failed tool call on this path now
  emits `HookEvent::Error` where it used to emit `HookEvent::ToolCall` with
  `success: false`, so a hook that counts failures by subscribing to `ToolCall`
  stops seeing them. And `_prx_scope_authored` — which asserts "the runtime, not
  the caller, wrote this scope block" — is `true` on this path, where the old
  code forced it to `false`; the marker that gates destructive `gateway`
  actions is `_prx_scope_trusted`, and that one is still `false` here.

### Fixed

- A key matched by `patternProperties` is no longer rejected by
  `additionalProperties: false`. JSON Schema counts a pattern-matched key as
  declared, so a dynamic MCP or WASM contract that closes its property set and
  names the open part by pattern had every legal call refused. The pattern
  subschemas are enforced for the keys they claim, and a pattern this build
  cannot compile leaves the property set open rather than closed, because no key
  can then be shown to be outside it.
- `type: "integer"` accepts a whole number written as a float. JSON Schema
  defines `integer` by mathematical value, so `1.0` is one and `1.5` is not;
  several providers emit whole numbers in float form and every one of those
  calls was refused.
- `oneOf` no longer rejects a call because this subset cannot tell two branches
  apart. Branches that differ only by a keyword the validator does not model
  (`pattern`, `format`, `not`, `multipleOf`) compile to the same weaker rules
  and both match, which used to fail the "exactly one" count. The rule is now
  explicit: where every branch is expressible in the modelled subset — which
  covers every contract PRX itself emits — "exactly one" is enforced as written;
  where a branch is not, the test relaxes to "at least one", so an undecidable
  `oneOf` can still reject a document no branch accepts but can never reject one
  on multiplicity alone.
- `if` / `then` / `else` written at a schema's own level is enforced, not only
  inside an `allOf` member. Both spellings are the same contract.
- Local `$ref` entries are resolved against the document's `$defs` and
  `definitions` before compilation, so the subtree behind a reference is
  enforced instead of silently unconstrained. Resolution carries a reference
  stack that stops a cycle, and a reference that points outside the document —
  or at a missing definition — compiles to no constraints rather than to a
  rejection.
- The compiled-schema cache keys on the whole contract instead of the tool name,
  so two documents advertised under one name each keep a slot. Alternating
  between them missed on every call and took the global write lock every time,
  which is exactly what an MCP router swapping servers or a WASM alias reload
  does.
- A full compiled-schema cache evicts its least recently used entries instead of
  clearing the table. Past the capacity, clearing meant every new name dropped
  every cached contract, so a runtime with more live aliases than the capacity
  recompiled every schema on every call — worse than having no cache at all.

### Changed

- The compiled-schema fingerprint is SHA-256 over the provider dialect, the
  public tool name and the complete schema document, replacing a 64-bit
  `DefaultHasher`. Dynamic MCP and WASM schemas are caller-controlled content,
  and a collision would validate a new contract against the rules compiled for
  an old one. Every variable-length field is length-prefixed.

## [0.8.127] - 14 September 2026

### Fixed

- `prx --config-dir <DIR> init --force` no longer rewrites the default
  configuration. The init branch read only its own `--dir` argument, so a run
  scoped to another directory archived and regenerated `~/.openprx` instead —
  reordering the operator's live configuration tree and deleting emptied tables
  while leaving the requested directory untouched. `init` now resolves its
  target through one shared precedence: `--dir`, then the global `--config-dir`,
  then `OPENPRX_CONFIG_DIR` / `OPENPRX_WORKSPACE` / the active-workspace marker,
  then `~/.openprx`. Passing `--dir` and `--config-dir` with different
  directories is rejected rather than guessed, a blank value for either is
  rejected, and a target that does not exist yet is created.
- Key material now follows the resolved config directory instead of anchoring on
  `$HOME`. The runtime witness key and the session-worker secret are created
  lazily from call sites that hold no `Config`, so a run scoped with
  `--config-dir` or `OPENPRX_CONFIG_DIR` still wrote `~/.openprx/keys/`. The CLI
  now publishes the directory it resolved and both paths follow it, with the
  historical `$HOME/.openprx` location kept as the fallback for library
  embeddings and the existing path-override environment variables unchanged.

### Added

- `prx init --force` prints a notice when a live `prx daemon` is running out of
  the resolved target directory, stating that the daemon will hot-reload the
  regenerated configuration. Liveness is read from a held `daemon.lock` or a
  freshly written `daemon_state.json`; the notice never blocks the run.
- `docs/configuration.md` documents the configuration-directory precedence.

## [0.8.126] - 14 September 2026

### Security

- Route the gateway MCP endpoint through the shared tool execution service.
  `POST /mcp/v1/tools/call` called `Tool::execute_named` directly, so a request
  body an authenticated external MCP client fully controls reached a tool with
  no autonomy policy decision, no approval gate, no published-schema check and
  no audit record — none of which the 0.8.123 schema enforcement could see,
  because that enforcement lives in `ToolExecutionService::execute`. The
  endpoint now builds the same service every other entry point uses. Approval
  there is fail-closed (`DenyApprovalStrategy`): a remote client cannot answer a
  prompt, so a tool the autonomy level wants confirmed is refused rather than
  auto-approved. The success and tool-failure response shapes are unchanged, and
  a service-level refusal reuses the same envelope with `is_error: true`.
  `exposed_tools` semantics are unchanged.
  `tests/architecture_boundaries.rs` now pins the inventory of production call
  sites that invoke a tool directly, so a new bypass fails a test.

### Fixed

- Validate tool arguments against the schema the provider was actually shown.
  Gemini's API rejects `additionalProperties`, `minLength`, `minimum` and a
  dozen more keywords, so those are stripped before the request goes out — but
  validation ran against the unstripped document, so every tool that closes its
  property set (30+ of them) rejected otherwise-correct Gemini calls for a field
  the model was never told about. Execution now carries the provider's schema
  dialect and replays the same `SchemaCleanr` strategy before validating, so the
  relaxation list is the cleaner's list rather than a second copy of it.
  Everything that survives the rewrite stays enforced, and OpenAI and
  OpenAI-compatible endpoints are validated against the published document
  unchanged.
- Print the `prx init` report instead of logging it. `prx init` returns before
  any tracing subscriber is installed, so the archive directory, the list of
  preserved keys and the reset warning all went nowhere: an operator whose whole
  configuration had just been reset to templates saw no output at all. The
  report is now written to stdout/stderr directly.
- Stop `prx init --force` from resetting a configuration silently. When the
  preserved values fail staged validation the command still falls back to bare
  templates — that is how `--force` repairs a configuration this build cannot
  load — but it now prints an uppercase warning naming the archive directory and
  the validation error, and exits non-zero.
- Order the vector recall candidate window by insertion (`rowid`) instead of
  `updated_at`. `updated_at` is a local-offset RFC 3339 string ordered as text,
  so a DST transition, a machine timezone change, or a store shared between
  processes in different zones reordered whole blocks of rows and truncated the
  wrong ones. The partial index is replaced by
  `idx_memories_embedding_candidates`, which leads with the three
  embedding-identity columns every vector query filters on; the previous index
  led with `updated_at` and carried none of them, so a store whose embedding
  model had changed scanned past large runs of non-matching rows.
  `idx_memories_embedding_recency` is dropped on open.

### Added

- `[memory] vector_candidate_cap` (default 2000) bounds how many embedded
  memories one vector recall scores. In a store holding more embedded memories
  than the cap, an old-but-highly-relevant memory is never scored and therefore
  never recalled; the key makes that trade-off tunable, and vector recall now
  warns once per process when a recall actually hits the cap instead of logging
  it at `debug`. `docs/configuration.md` documents the trade-off in both
  directions.

### Changed

- The vector recall candidate count is the configured cap, raised only to the
  requested result count. It was `max(limit * 50, 2000)` with nothing to tune,
  which meant a caller asking for many results silently widened the scan and an
  operator could not narrow it.
- `prx init` exits non-zero when it resets a configuration to templates. A
  script that treated `prx init --force` as always-clean will now see the
  failure it was hiding; the tree on disk is still valid and usable.

## [0.8.125] - 14 September 2026

### Security

- Upgrade rustls to 0.23.45 for RUSTSEC-2026-0285 (TLS 1.3 handshake
  messages accepted across encryption level boundaries).

## [0.8.124] - 14 September 2026

### Fixed

- Stop `prx init --force` from resetting explicit configuration. Regenerating
  the managed templates now refreshes structure, comments and defaults only:
  every key written in `config.toml` or in a managed `config.d/*.toml` fragment
  keeps its value, keys the template does not mention are carried into the table
  they came from, and a value written in `config.toml` still out-ranks the
  fragment template's default. The previous tree is copied to
  `config.d.pre-<version>-<timestamp>/` before anything is written, preserved
  keys are listed in the command output, and a preserved value this build can no
  longer represent is reported as reset instead of disappearing. Previously the
  templates were written verbatim, so an operator who had turned local vector
  recall off lost that decision on the next `--force`.
- Make the local vector recall default flip visible on upgrade. A configuration
  written before 0.8.10x has no `memory.embedding_provider` key, so upgrading the
  binary alone switched vector recall on. `prx doctor memory` now reports the
  inherited default and `prx chat`, `prx daemon`, `prx gateway` and
  `prx channel start` log it once at startup, naming the key that turns it off.
  The notice disappears as soon as the key is written either way.

### Changed

- Generated memory templates state `embedding_provider`, `embedding_model` and
  `embedding_dimensions` explicitly, with the line that turns vector recall off,
  instead of only mentioning them in comments. A generated configuration no
  longer depends on which side of the default flip the binary is on.
- Move local embedding computation off the async runtime worker. The built-in
  feature-hash provider is synchronous CPU work with no I/O; batches above an
  inline budget are handed to the blocking pool, and the comment claiming the
  call awaited I/O is corrected.
- Bound the unindexed cosine scan in SQLite vector recall by recency instead of
  scoring every embedded memory on every turn, backed by a partial index on
  embedded rows. The bound is a candidate cap: in a store holding more embedded
  memories than the cap, the ones outside the window are not scored and
  therefore cannot be recalled by vector search at all, however relevant they
  are. The cap was fixed at `max(limit * 50, 2000)` here and became the
  configurable `[memory] vector_candidate_cap` (default 2000) in 0.8.126.

## [0.8.123] - 14 September 2026

### Fixed

- Enforce the published tool schema on the production execution path. The
  canonical validator existed since 0.8.110 but every call site was inside
  `#[cfg(test)]`: the shipped pipeline checked only the root `required` list, so
  an out-of-range action, a missing action-specific field, a wrong scalar type
  or an undeclared property reached the executor. `ToolExecutionService::execute`
  now validates each call against its own descriptor schema — the same document
  the provider was shown — for native, skill, MCP alias and WASM plugin tools
  alike. Rejection happens before the approval prompt and before any backend
  runs, produces an `InvalidArguments` outcome naming every offending path so the
  model can correct itself, and is audited like any other terminal outcome.
  Validation is fail-open on JSON Schema keywords PRX does not model and
  fail-closed on the ones it does, so richer dynamic MCP and WASM contracts stay
  callable. Contracts are compiled once per tool name and schema fingerprint, so
  per-call validation does not re-derive rules and a re-advertised alias with a
  changed contract is recompiled rather than checked against stale ones.

  This is a behaviour change, not only an internal one: the constraints every
  tool already published take effect in production for the first time here. A
  tool that declares `additionalProperties: false` (30+ of them do) now rejects
  a call carrying any field it does not declare, an `enum` rejects a value
  outside it, a declared type rejects a differently typed value, and
  `minLength` / `maxLength` / `minimum` / `maximum` / `minItems` / `maxItems`
  are enforced. Three spellings that executors used to accept are now refused
  before they run, because the published schema never allowed them:
  `git_operations` with `action: "save"` (the stash enum is
  `push` / `pop` / `list` / `drop`), `proxy_config` with a mixed-case `action`
  such as `"GET"`, and `http_request` with a lowercase `method` such as `"get"`
  or a non-string value in `headers`.
- Stop the published schema from contradicting the executor for tools with a
  default action. `sessions_spawn`, `mcp_call`, `message_send` (both
  implementations), `subagents` and `managed_session` no longer declare the
  discriminator as a root `required` field — the executor has always accepted
  its absence — and instead publish the default and bind that action's required
  fields when it is omitted. Without this, turning on runtime enforcement would
  have rejected calls that were valid before, and omitting the action would have
  escaped its field requirements entirely.

## [0.8.122] - 14 September 2026

### Changed

- Make `src/` and `tests/` English-only. Every behavioural keyword table that
  used to carry Chinese entries is now English with a language-neutral
  fallback, so no natural language is privileged over any other: capability
  routing, router intent classification, automix confidence, the channel
  pre-gate's interrogative and social-noise tables, memory topic/greeting
  classification, the memory autosave blocklist and the sensitive-content
  patterns. Where a table no longer reads a request, the existing default
  applies - the pre-gate falls through to its classifier and fails open, the
  router returns its default category, automix keeps its base confidence, and
  capability routing stays unrouted, which publishes the caller's fallback
  surface rather than trimming on a guess. The pre-gate answer parser gained
  explicit negated phrases ("should not reply", "no need to reply") so a
  verbose negative no longer parses as the affirmative token it contains.
  User-visible copy, test fixtures, assertion messages and comments are
  English too; fixtures that need multi-byte input use language-neutral
  substitutes. A new `architecture_boundaries` guard fails the build on any CJK
  character in `src/` or `tests/`, literal or `\u{...}`-escaped.

## [0.8.121] - 13 September 2026

### Fixed

- Make the Redux request-context wiring guard tolerate multi-line builder
  chains instead of asserting one exact source line.

## [0.8.120] - 13 September 2026

### Fixed

- Stop one unreadable turn from pinning a chat session at the whole tool
  catalog. Capability routing falls back to the full registry when its
  English-only keyword table activates no category, which is right for an entry
  point that keeps no memory between turns but wrong for chat: the session's
  cumulative exposure absorbed that fallback, so a single greeting, a closing
  "thanks, that is all", or any non-English turn widened the session to every
  tool and held it there for good. A captured session went 14 tools, 16 tools,
  then 43 tools (49 KB of schemas) on a closing pleasantry, and stayed at 43.
  `select_tools_for_intent` now returns `RoutingOutcome::Unrouted` instead of a
  set and the entry point picks the fallback through `UnroutedToolPolicy`:
  channels, gateway, console, delegated and worker turns still publish
  everything operator policy allows, while a chat session republishes the set it
  already had. A session whose *first* turn is unrouted still gets the whole
  registry — there is no earlier decision to keep — so a non-English opener
  loses nothing. `always_exclude` continues to outrank every fallback.

## [0.8.119] - 13 September 2026

### Fixed

- Tell the user when context is dropped without a recoverable handoff. A
  `switch` rollover that cannot resolve exact transcript provenance answers the
  turn on a token-aware trim instead of ending it, but the redux chat driver
  only logged the downgrade: the session kept replying while its oldest messages
  were deleted with no summary and no event to look them up with. The driver now
  dispatches `HistoryCompactionDegraded`, which the reducer turns into one line
  (`Context trimmed (lossy): N older messages dropped …`) in the transcript and,
  when no renderer is attached (`--plain`, piped), on stdout. Repeats inside one
  turn are collapsed, so a turn that degrades on every tool iteration still
  prints a single line.
- Record the durable `context.compaction.degraded` event on the redux driver
  rollover as well. The 0.8.115 entry claimed all three degradation paths wrote
  it; only the two inside the shared tool loop did. The event is written once per
  degradation and only when a compaction audit runtime is attached, so sessions
  with no durable transcript scope add no writes.
- State in the `switch` handoff note how much tool traffic it folds away. The
  note is a list of event ids, and tool round-trips never became events of their
  own, so an agentic window handed over a pointer list that silently omitted its
  tool output. The note now carries `folded_tool_roundtrips` (count plus the
  tools called) and a plain sentence saying that output is not recoverable in
  this window. Tool results are still not persisted as their own events — doing
  so would add a synchronous write per tool call — so the note discloses the gap
  rather than closing it.

### Changed

- Hold every action-dispatched tool schema to one enforceable contract.
  `sessions_spawn`, `cron`, `xin`, `message_send` and `wasm_plugins_manage` are
  now checked against a shared assertion derived from each schema's own
  conditional-required clauses: a parameter an action cannot be called without
  has to name that action, and no parameter may ship without a description.
  `cron`, `xin`, `message_send` and `wasm_plugins_manage` are brought into
  compliance — `cron` had stopped naming `history`, `events` and `cancel` in
  `job_id` at all, and eleven `wasm_plugins_manage` parameters carried no
  description.

## [0.8.118] - 13 September 2026

### Fixed

- Keep the skill section of the system prompt stable across the turns of one
  session. The section is rebuilt from a relevance ranking of the current user
  message and sits ahead of the identity and runtime sections, so every
  rephrasing invalidated the provider's cacheable prefix for the whole
  conversation — the tool-catalog work in 0.8.113 stabilized a later section
  than the one that actually moved. A catalog of at most `[skill_rag] top_k`
  skills is now published whole and rendered in a canonical, de-duplicated
  order, which makes the section a pure function of the installed skills; the
  default `top_k` is raised from 5 to 32 because the section carries metadata
  only. Oversized catalogs still fall back to retrieval.
- Route terminal chat on the raw user text. The chat driver passed no routing
  input to the tool loop, so routing fell back to the last history message —
  which chat has already enriched with memory recall and the
  `[Recent shared workspace events]` block. Any participant could therefore
  widen the published tool surface by posting a URL into the shared workspace.
  Every other entry point already pinned the raw text.

### Changed

- Publish one cumulative tool set per chat session. Intent routing is a per-turn
  decision, but the `tools` array is part of the provider's cacheable request
  prefix: re-deciding it on every turn re-prefilled the whole conversation each
  time the user rephrased, which cost more than the tool schemas it saved. A
  chat session now exposes the union of every set routed so far, through the
  existing `[tool_tiering] always_include` knob, so the prefix moves only the
  first time a new capability is named. `/new` and `/clear` reset the union;
  channel, gateway, console and worker turns are one-session-per-turn and are
  unaffected.
- Intent keywords are English-only, with a language-neutral fallback. The
  classifier table no longer carries non-English entries, and the English side
  gained the words the removed ones covered (`store`, `save`, `screenshot`,
  `voice`, `audio`, `webpage`, `repository`, `picture`, `recurring`, `send`).
  A message that activates no category is now unrouted: the whole registry is
  published instead of the core floor, because a keyword table that cannot read
  the request is not evidence for removing capabilities from it.
  `always_exclude`, `channel_exclude` and `model_allowlists` are unchanged and
  still outrank the fallback.

## [0.8.117] - 13 September 2026

### Fixed

- Satisfy strict clippy gates in the prompt cache, thinking progress, and
  tool surface budget tests.

## [0.8.116] - 13 September 2026

### Changed

- Route capabilities on the terminal chat driver. The redux chat turn owner
  passed no `[tool_tiering]` policy to the shared tool loop, which does not mean
  "use the defaults" — it disables intent routing outright, so `prx chat`
  re-serialized the entire registry into every request of every iteration while
  channels, gateway, console, session workers, `sessions_spawn` and `delegate`
  all routed normally. Terminal chat is back on the same boundary; a tool that
  routing drops is restored by name through `[tool_tiering] always_include`.
- Hide the operations/development tool surface from IM channel sessions by
  default, through a new `[tool_tiering] channel_exclude` list:
  `wasm_plugins_manage`, `wasm_plugin_reload`, `wasm_plugins_status`,
  `hooks_manage`, `hooks_status`, `proxy_config`, `config_reload`, `gateway`,
  `mcp_status`, `nodes`, `git_operations`, `skills_manage`, `memory_reindex`,
  `document_sync`, `document_ingest`. The list is folded into that turn's
  `always_exclude`, so those tools stay hidden even when the message names their
  capability. Terminal chat, the gateway/webhook surface and the web console are
  unaffected. `always_include` still wins per tool, and `channel_exclude = []`
  turns the default off.
- Compress the tool schemas the model pays for on every turn. `sessions_spawn`,
  `cron`, `message_send`, `xin` and `wasm_plugins_manage` carried per-action
  prose that restated the same action/parameter mapping in four places; the
  descriptions are condensed while field names, types, enums, defaults and the
  conditional required-field clauses stay byte-for-byte the same. The
  schema-contract tests that require every action to be named where the model
  reads it only covered `sessions_spawn` at this point, and `cron` left the
  compression no longer naming its actions; 0.8.119 generalizes the contract and
  brings the other four schemas back into compliance.

## [0.8.115] - 13 September 2026

### Fixed

- Unblock `switch` context compaction for sessions that contain tool calls.
  Transcript provenance refused to resolve whenever the cold window held a
  `role="tool"` result, the assistant envelope carrying native `tool_calls`, or
  the prompt-mode `[Tool results]` block, because none of those are persisted as
  their own `message.created` event. They are now folded into the assistant turn
  that produced them, so a real agentic session can roll over instead of
  answering every message with the same non-retryable
  `context switch could not reduce the provider window` error.
- Never end a turn because a hard switch cannot stay lossless. The pre-provider
  budget check, the provider-overflow retry, and the redux driver rollover now
  fall back to the token-aware trim instead of failing the draft. The two paths
  inside the shared tool loop also record a durable
  `context.compaction.degraded` event; the redux driver rollover only logged the
  downgrade until 0.8.119.
- Stop compaction and lossy trims from leaving a tool result without the
  assistant message that requested it. The compaction boundary walks back past a
  tool round-trip, and every trim drops tool results stranded at the cut, so the
  retained window stays a transcript providers accept.

## [0.8.114] - 13 September 2026

### Added

- Show live thinking progress in the chat TUI while a reasoning model streams.
  Reasoning deltas now reach the reducer as `StreamReasoningReceived`, and the
  pre-first-token activity line reports `Thinking (elapsed - N chars (~M tok) -
  Esc to interrupt)` with a one-line preview of the newest reasoning text
  instead of an opaque spinner for the whole 4-40s thinking burst. Reasoning
  deltas share the text-delta version counter, so stale and reordered deltas are
  dropped by the same strict-monotonic guard.
- Batch reasoning deltas behind a 120ms window so the fine-grained reasoning
  stream cannot redraw faster than the visible text stream.

## [0.8.113] - 13 September 2026

### Fixed

- Keep the system prompt prefix stable across turns of one session. The
  `## Runtime Capabilities` inventory and the prompt-guided tool catalog are now
  rendered from a canonical snapshot (name-sorted, one entry per name), so two
  turns that expose the same tools produce byte-identical system prompts and the
  provider-side prefix cache keeps hitting instead of missing whenever intent
  routing returned the same tools in a different order.

### Changed

- Memoize the compiled tool snapshot's rendered prompt sections and SHA-256
  fingerprint for the duration of a turn. The snapshot is still rebuilt on every
  iteration so dynamic backends cannot go stale, but an unchanged tool set is no
  longer re-rendered and re-hashed per iteration. The compiled request-context
  event and the `openprx::prompt` debug record now report the render cache's hit
  and miss counts.
- Canonicalize the provider-native tool array with the same ordering, so the
  tool list sent to native providers is also stable for a given exposed set.

## [0.8.112] - 13 September 2026

### Changed

- Remove the learning subscore from fitness weighting until PRX records a
  durable retrieval outcome linked to a later terminal result. Normalize the
  remaining four weights to full coverage and derive Final status from the
  configured `min_coverage`, so Final reports are structurally reachable.

### Fixed

- Reject `self/fitness/*` at the shared memory-write validator for SQLite,
  Lucid, Markdown, PostgreSQL, and WASM-backed persistent stores.
- Report legacy fitness row and projection counts in `prx doctor`, and support
  equivalent export-plus-transactional-delete migration for PostgreSQL.
- Attribute delayed evolution outcomes to the three closed fitness windows
  immediately after a change instead of the newest three reports in storage.

## [0.8.111] - 12 September 2026

### Changed

- Publish and document one explicit inventory of 54 static public tools plus
  bounded Skill, MCP, and WASM aliases.
- Project canonical tool schemas through the shared Gemini schema cleaner on
  both native serialization paths.

### Fixed

- Align executor and schema contracts for alternative inputs, action-specific
  messaging, Xin task updates, cron one-shot scheduling, and integration
  parameter constraints.
- Extend the canonical contract validator to schema-valued additional
  properties and exclusive alternatives. (Corrected in 0.8.123: the validator
  was reachable only from tests until runtime enforcement landed.)

## [0.8.110] - 12 September 2026

### Changed

- Add a canonical tool-argument contract layer that publishes action-specific
  requirements, alternative field sets, nested requirements, scalar and union
  types, enums, lengths, numeric bounds, and unknown-field rejection.
  (Corrected in 0.8.123: this release published those contracts to providers
  but did not enforce them at runtime; the production pipeline still checked
  only the root `required` list.)
- Give OS-process session workers the same general agentic orchestration
  surfaces as task-mode children, including sessions, sub-agent management,
  daemon messaging, image analysis, configuration reload, and Gateway controls,
  while preserving scope and approval enforcement.
- Stop reapplying request-local intent tiering inside process workers after the
  parent has explicitly selected and sealed the worker tool boundary.

### Fixed

- Prevent multi-action tools such as Xin, cron, MCP, Skills, Hooks, sessions,
  nodes, Git, Composio, and messaging from advertising structurally incomplete
  calls as valid.
- Preserve multiple explicitly allowed MCP, WASM, or Skill aliases backed by a
  single dynamic router when selecting process-worker capabilities.
- Refresh dynamic registries before resolving explicit child allowlists so a
  configured alias is not rejected merely because discovery had not run yet.

## [0.8.109] - 12 September 2026

### Changed

- Unify runtime autonomy guidance and request-local tool discovery: `TOOLS.md`
  now holds only environment notes, while the final `ToolSpec` snapshot supplies
  the exact executable capability list to every provider request.
- Stop injecting the preserved first-run `BOOTSTRAP.md` after
  `workspace/state/bootstrap.completed` is created.
- Replace memory-backed fitness reports with versioned, atomic daily snapshots
  under `workspace/self/fitness`, calendar scheduling over closed local days,
  evidence-derived optional subscores across root and process-worker events,
  explicit coverage/confidence, and real fitness trends for delayed evolution
  validation.

### Fixed

- Scope root provider credentials and URLs to their configured provider so CLI
  overrides and delegated agents resolve the target provider's route credential
  or active auth profile instead of inheriting an unrelated provider secret.
- Stop fitness telemetry from entering general recall, `MEMORY.md`, and
  `MEMORY_SNAPSHOT.md`; add a backed-up transactional migration command for
  existing `self/fitness/daily/*` memory rows and Markdown projections.

### Tests

- Cover daemon catch-up and idempotent skip behavior, efficiency medians,
  proactive job classification, fitness aggregation thresholds, PostgreSQL
  descendant event visibility, and PostgreSQL legacy migration SQL.

## [0.8.108] - 8 September 2026

### Fixed

- Declare the generated-binding `wit-bindgen` dependencies in all Rust PDK
  examples as intentional cargo-machete false positives, restoring the unused
  dependency CI gate without removing dependencies required to rebuild them.

## [0.8.107] - 8 September 2026

### Fixed

- Satisfy the strict CI lint gate for model allowlist helpers and WASM schema
  regression assertions without weakening the project-wide Clippy policy.

## [0.8.106] - 8 September 2026

### Security

- Upgrade `wasmtime` and `wasmtime-wasi` from 45.0.3 to 46.0.3 to resolve
  RUSTSEC-2026-0269, a high-severity WASI filesystem sandbox escape involving
  paths or symbolic links with trailing slashes.
- Refresh `chacha20` from the yanked 0.10.0 release to 0.10.2.
- Remove obsolete audit suppressions for advisories already resolved by the
  `lettre` and `wasmtime` upgrades.

## [0.8.105] - 8 September 2026

### Added

- Add exact-model tool allowlists under `tool_tiering.model_allowlists`, so
  smaller local models receive a bounded native-tool schema and matching
  prompt catalog without reducing the tool surface available to larger models.

## [0.8.104] - 8 September 2026

### Security

- Upgrade `lettre` from 0.11.19 to 0.11.23, removing the dependency version
  affected by RUSTSEC-2026-0141 while preserving the Rustls-only SMTP backend.

## [0.8.103] - 4 September 2026

### Fixed

- Register interruptible Telegram turns in receive order so an older task can
  never cancel a newer message because of Tokio scheduling order. Completion
  now also wakes the successor if a turn exits unexpectedly.
- Keep `HEARTBEAT.md` out of interactive channel prompts, preventing spurious
  heartbeat acknowledgements in normal conversations.
- Classify `openprx`, `prx`, and `vano` topics as PRX before checking the
  overlapping `openpr` alias.
- Persist quick-setup workspace selection beneath the explicitly supplied home
  directory instead of leaking state into the process user's real home.
- Preserve config-generation audit events emitted by filesystem watcher threads
  by scheduling them on the gateway's captured Tokio runtime.
- Normalize filesystem-watcher paths before config relevance checks and expose
  watcher readiness, so macOS `/var` aliases cannot drop hot-reload events.

### Tests

- Restore auto-save, workspace prompt injection, project inference, quick setup,
  webhook key uniqueness, and Chat session resume regressions to the default
  test suites.

## [0.8.102] - 4 September 2026

### Fixed

- Normalize macOS `/var` and `/private/var` aliases before enforcing
  workspace ownership, while preserving symlink-escape and traversal checks
  for media artifacts and evolution rollback writes.
- Reliably reap and classify macOS process groups and zombies after session
  cancellation, including detached descendants and PTY-backed commands.
- Run WASM plugins through one process-shared engine and use Wasmtime's
  POSIX-signal trap backend on macOS. Concurrent shell/session-worker activity
  can no longer abort the test process from Wasmtime's Mach-port handler.

### Tests

- Make provider deadline, Lucid context merge, process cleanup, and WASM
  resource-limit coverage deterministic under the default parallel test runner.

## [0.8.101] - 4 September 2026

### Fixed

- Give `sessions_spawn(mode="process")` workers the same runtime system
  prompt contract as Chat: exposed tools, workspace, skills, safety, and
  native-tool guidance are now present before agent-specific instructions.
  Workers no longer rely on a short generic delegate prompt that allowed a
  tool-capable model to return an unverified prose-only completion.

### Tests

- Assert that a worker prompt retains both the Chat tool contract and its named
  agent instructions.

## [0.8.100] - 4 September 2026

### Fixed

- Preserve a named delegate agent's non-empty system prompt when a
  `sessions_spawn(mode="process")` worker is created. The signed worker
  manifest now carries the same execution contract as task-mode delegation.

### Tests

- Assert that a process worker manifest retains the resolved agent prompt.

## [0.8.99] - 4 September 2026

### Fixed

- Publish structurally valid WASM tool schemas so strict function-calling
  providers, including K3, can call `wasm_plugins_manage`.
- Keep default-provider credentials and base URLs out of process-mode child
  agents that explicitly select a different provider. Qwen-parent/K3-child
  runs now use the K3 auth profile instead of receiving the Qwen key.

### Tests

- Cover WASM schema validity and process-worker credential isolation, then
  verify a full-screen Chat Qwen-to-K3 OS-process delegation end to end.

## [0.8.98] - 3 September 2026

### Fixed

- Pin capability routing to the exact user-authored turn input before recalled
  memory, shared events, middleware, or provider-history enrichment. TUI, CLI,
  Gateway, WhatsApp/other IM channels, and process session workers can no longer
  inherit stale MCP/WASM intent from contextual text.

### Tests

- Prove that positive MCP intent in recalled context cannot override a current
  Skill-only request that explicitly excludes MCP and browser tools.

## [0.8.97] - 3 September 2026

### Fixed

- Treat explicit negative capability instructions such as "do not use MCP" and
  "do not call the browser/MCP" as exclusions during intent routing. Forbidden dynamic
  capabilities no longer cold-start merely because their names appear in the
  user's constraint, while a later positive contrast still activates them.

### Tests

- Cover English and Chinese negative instructions, positive contrast clauses,
  and the shared model loop's dynamic refresh boundary.

## [0.8.96] - 3 September 2026

### Fixed

- Coalesce request-local system context into the leading system message before
  every provider call. Empty-response and tool-summary corrective retries,
  OS-paging recall, and WASM request middleware can no longer create an invalid
  mid-conversation system role for strict templates such as Qwen.

### Tests

- Exercise an empty-response retry against a provider that rejects every system
  message outside position zero, while proving the correction stays out of
  persisted conversation history.

## [0.8.95] - 3 September 2026

### Fixed

- Route each model turn before refreshing dynamic capabilities, so unrelated
  Skill, document, and ordinary chat requests no longer wait for cold MCP or
  WASM backends. Explicit MCP/WASM intents still refresh before their current
  schemas are exposed. The shared loop applies this ordering to TUI, CLI,
  Gateway, WhatsApp/Wacli, and every other IM channel.

### Tests

- Prove that a Skill/PDF turn does not refresh an MCP capability while an
  explicit MCP/browser turn still does.

## [0.8.94] - 3 September 2026

### Fixed

- Parse `name` and `description` from `SKILL.md` YAML frontmatter for installed
  workspace skills instead of exposing the `---` delimiter as their catalog
  description.
- Keep both Markdown and TOML skill catalog snapshots metadata-only and report
  every enabled skill as lazy; `skill_read` is the single instruction hydration
  path across TUI, CLI, Gateway, WhatsApp/Wacli, and other IM channels.

## [0.8.93] - 3 September 2026

### Changed

- Keep installed skill instructions out of the reusable system prompt and load
  `SKILL.md` through `skill_read` only when a skill is selected. TUI, CLI,
  Gateway, WhatsApp/Wacli, and other IM channels now share this metadata-only
  catalog behavior while retaining declared skill tool metadata.

### Fixed

- Remove completed-turn elapsed-time lines from the TUI transcript and status
  event bridge while preserving live working elapsed time and per-tool timing.

### Tests

- Exercise 1,000 progressing model/tool iterations without an artificial turn
  ceiling, alongside the persistent MCP and WASM 1,000-call stress regressions.

## [0.8.92] - 3 September 2026

### Fixed

- Resolve MCP, WASM, and skill aliases that are discovered after the unified
  execution service captures its startup catalog, requiring both current
  backend support and a live advertised spec before dispatch.

## [0.8.91] - 3 September 2026

### Fixed

- Preserve absolute installer `PATH` entries in generated launchd and systemd
  user services, so daemon-owned IM, gateway, hook, and scheduled turns can
  launch the same stdio MCP commands (`npx`, `uvx`, `bun`, and similar) as the
  interactive CLI.

## [0.8.90] - 3 September 2026

### Fixed

- Keep one ordinary main provider turn out of the TUI worker/session chrome, so
  internal command summaries such as `run npx ...` cannot appear below the
  composer; concurrent turns and explicit worker diagnostics remain visible.
- Separate transcript output from the gray status bar with a stable blank row
  and use the same neutral filled marker for completed tools and assistant text.
- Expose the live hook status/management tools in standalone `process_message`
  and process-isolated session-worker entrypoints.
- Make `allowed_tools = ["*"]` actually inherit the complete tool registry in
  task and process sub-agents, preserving dynamic MCP/WASM alias specs and
  named-call dispatch through the proxy boundary.
- Let explicit delegated allowlists select one dynamic MCP/WASM alias without
  exposing sibling aliases, and share the live Hooks/WASM control objects with
  in-process delegates across every model-running entrypoint.

## [0.8.89] - 3 September 2026

### Added

- Execute middleware, cron, provider, and storage WASM adapters through the
  current atomic plugin generation, with direct operational probes and real
  component fixtures.
- Resolve explicit `wasm:` providers and memory backends in chat, agent CLI,
  gateway, IM channels, daemon tasks, delegates, and session workers.

### Fixed

- Run all four middleware stages in the shared agent loop used by TUI, CLI,
  gateway, and IM delivery, isolating malformed plugin output.
- Publish action-specific required fields in the WASM management tool schema.

## [0.8.88] - 3 September 2026

### Fixed

- Make documented WASM hook manifests load by accepting both string event lists
  and `[[capabilities.events]]` pattern tables.
- Dispatch canonical `prx.lifecycle.*` topics to WASM hooks, support exact,
  wildcard, and legacy short-name matching, and expose invocation diagnostics.
- Align middleware, hook, and cron host registration with the canonical PDK KV
  result ABI and complete HTTP, memory, events, WebSocket, and WASI surface.
- Make the Rust `audit-hook` example build as a real component and connect live
  memory backends to non-tool adapters.

## [0.8.87] - 3 September 2026

### Added

- Add model-visible Hooks status and lifecycle management for validation,
  atomic replacement, refresh, recoverable removal, and synthetic event tests.
- Add model-visible WASM plugin install, update, enable, disable, refresh,
  inspection, and recoverable removal across chat, agent, gateway, and channel
  entrypoints.

### Fixed

- Register the shared WASM plugin runtime in `prx chat` and the runtime
  bootstrap instead of exposing plugin tools only in daemon/channel paths.
- Match the versioned WIT logging ABI's enum parameter so real plugin
  components instantiate and execute instead of appearing loaded but unusable.
- Surface isolated WASM adapter construction failures in plugin status and
  reject or roll back lifecycle changes that do not produce an operational
  adapter.
- Reuse the executing HookManager in chat and agent loops so control-plane
  diagnostics and changes address the same live hook generation.

## [0.8.86] - 3 September 2026

### Changed

- Make `/new` save the current chat and create a fresh session identity instead
  of aliasing `/clear`; `/clear` now explicitly keeps the current session.

### Fixed

- Reset the visible title, turns, context budget, token usage, child-session
  summaries, and pending interaction state when starting a new chat session.
- Defer `/new` and `/clear` behind an active provider turn so its ordered
  completion and durable save cannot cross the session boundary.

## [0.8.85] - 3 September 2026

### Fixed

- Hide cumulative provider-worker payload/token counters after all workers are
  terminal so completed turns and `/new` no longer display stale `wtok` state.

## [0.8.84] - 3 September 2026

### Fixed

- Enforce detached MCP child stderr through `rmcp`'s transport builder; its
  convenience constructor otherwise overwrote the command-level setting and
  continued leaking `npx` notices into the TUI.

## [0.8.83] - 3 September 2026

### Changed

- Align assistant and tool-call transcript hierarchy with Codex-style neutral
  filled markers, action wording, branch glyphs, and block spacing.
- Bound MCP output inserted into model history to 16K characters per call while
  retaining oversized results through the existing document reference path.

### Fixed

- Detach stdio MCP child stderr from the interactive terminal so `npx` and
  package-manager notices cannot overwrite the TUI input or status rows.
- Retry an empty model response once with a request-local corrective instruction
  and fail honestly if the retry is also empty instead of completing a false
  successful turn.
- Republish main-queue status after immediate dequeue so fast slash commands
  such as `/new` cannot leave a stale `queue:1` badge behind.

## [0.8.82] - 3 September 2026

### Fixed

- Keep one stateful stdio MCP client alive per configured server so browser and
  other session-oriented MCP tools retain context across separate calls.
- Serialize calls to the same stdio server, close cached sessions on explicit
  refresh or configuration changes, and reset failed transports without
  replaying potentially side-effecting calls.

## [0.8.81] - 3 September 2026

### Added

- Added approval-gated `skills_manage` lifecycle actions for creating,
  installing, updating, enabling, disabling, validating, synchronizing, and
  removing skills, with matching CLI update/enable/disable commands.
- Added executable `skill_execute` support and bounded dynamic aliases for
  declared shell, script, and HTTP skill tools.

### Changed

- Added a first-class `skill` tool adapter so declared skill tools use the same
  provider catalog and execution service as native, MCP, and WASM tools.
- Persist disabled workspace skills without deleting them and keep them visible
  to control-plane inventory while excluding them from prompts and execution.

## [0.8.80] - 3 September 2026

### Added

- Added catalog-backed `skills_list` and path-confined `skill_read` tools for
  workspace and lazy community skills.
- Added approval-gated `document_ingest` and stable-source `document_sync`
  tools for the durable document store.
- Added MCP status/error discovery and WASM plugin status/reload/root-call
  tools, with deterministic bounded alias exposure.

### Changed

- Extended the canonical tool catalog with backend-reported availability and a
  distinct WASM adapter kind; declared-only capabilities are no longer exposed
  to providers as executable ToolSpecs.
- Applied the same per-turn intent selection to native and prompt-guided tool
  catalogs, and refresh dynamic backends before each catalog snapshot.
- Rebuilt Document FTS together with Memory FTS during `memory_reindex`.
- Replaced line-number-based Markdown hydration and line splitting with
  CommonMark block parsing, nested heading paths, stable content anchors, and
  atomic list/code/table/frontmatter handling.

### Fixed

- Blocked SSRF/private-network targets and out-of-allowlist domains in
  `http_request`, including legacy numeric IP spellings, and bounded the body
  while streaming instead of after unlimited buffering.
- Retained MCP configuration/discovery failures for diagnostics and retried
  failed discovery with bounded backoff instead of silently treating a failed
  first attempt as initialized forever.
- Canonicalized the workspace root before applying ACL protection to Memory
  Markdown and SQLite files, closing a symlinked-temporary-directory bypass.
- Preserved dynamic specs, refresh hooks, cancellation dispatch, recipient
  routing, and runtime availability through the shared `Arc` tool adapter.

## [0.8.79] - 2 September 2026

### Added

- Completed Xin task management with editable tasks, immediate execution,
  retained run history, explicit cancellation, trusted-owner isolation, and a
  `prx xin` CLI.
- Exposed durable Goal/Step authoring and operations through both the `xin` LLM
  tool and CLI, including pause, resume, cancellation, removal, append, and
  ordered retry.

### Changed

- Retained completed user and agent Xin tasks until explicit removal so their
  execution results and run history remain inspectable.
- Active Xin task and Goal/Step leases now observe operator cancellation within
  one second and stop through the existing cooperative cancellation path.
- Cancelled active Xin tasks now retain a `cancelled` run-history record for
  post-run inspection.

## [0.8.78] - 2 September 2026

### Fixed

- Removed the five-minute wall-clock timeout from summary compaction. Slow
  local inference is now awaited and falls back to deterministic trimming only
  on a real provider error.
- Removed fixed context-overflow retry counts from Agent, Chat, Redux TUI and
  channel execution paths. Retries now continue while compaction measurably
  reduces history and stop only when no further progress is possible.
- Removed the hidden 1,000-message mid-turn trim and retired
  `agent.max_history_messages`; context retention is now governed by the
  configured token budget rather than arbitrary message counts.
- Calculated proactive compaction and OS-paging thresholds consistently from
  the usable input window after response-token reservation.
- Identified cl100k token measurements as a proxy instead of reporting them as
  the active model's real tokenizer.

## [0.8.77] - 2 September 2026

### Fixed

- Kept failed Xin tasks enabled and recurring work scheduled instead of
  silently disabling it after a persisted failure-count threshold.
- Made failed Goal/Step attempts return to the pending queue without a hidden
  retry ceiling; retry counters remain available for observability.
- Excluded Xin and cron lifecycle records from sub-agent session recovery, so
  scheduled work no longer appears as a process-like session.
- Reported whether memory hygiene actually ran or was skipped by its cadence
  gate instead of claiming completion for both outcomes.

### Changed

- Added Goal and Step state counts to `xin status`, separate from recurring
  task/loop counts.
- Removed the unused namespace due-task query that still accepted a batch
  limit, and retained legacy failure-cap database fields as ignored
  compatibility data.

## [0.8.76] - 2 September 2026

### Fixed

- Stopped Xin from registering duplicate fitness and memory-evolution schedules;
  existing persisted duplicates are disabled while their internal handlers stay
  available for backward-compatible goal recovery.
- Reported rescheduled Xin and cron work as pending instead of presenting it as
  a running, unmanageable sub-agent session.
- Changed generated core-memory Markdown backups to update by key and collapse
  stale generated duplicates, preventing repeated fitness reports from growing
  every future system prompt.

### Changed

- Removed the `xin.max_concurrent` and `xin.max_tasks` ceilings. Due work now
  starts without an arbitrary configuration cap, while leases, heartbeats,
  checkpoints and explicit cancellation continue to provide crash safety.
- Reduced the default Xin maintenance set to health checks, stale cleanup and
  memory hygiene; dedicated self-system workers remain the sole owners of
  fitness reporting and memory evolution.

## [0.8.75] - 2 September 2026

### Changed

- Removed the main-agent, chat, delegated-agent and spawned-session tool-round
  ceilings. Progressing work now continues until completion, explicit failure
  or user cancellation; the TUI reports `Step N` without a false denominator.
- Retired `agent.max_tool_iterations`, per-agent `max_iterations`, and the
  `sessions_spawn` `max_iterations` argument. Existing configuration keys are
  ignored with a migration warning instead of stopping startup.
- Removed wall-clock deadlines from delegated model calls, task-mode
  sub-agents, process-isolated session workers, and shell subprocesses. The
  `sessions_spawn.timeout_seconds` argument and the 24-hour
  `runtime.idle_hang_max_total_secs` ceiling are retired; active work now ends
  only through completion, a real error, no-progress hang detection, or an
  explicit cancellation such as `prx tasks kill`.

## [0.8.74] - 2 September 2026

### Fixed

- Preserved plain UTF-8 text while enabling terminal keyboard enhancements so
  Chinese and other IME-composed input renders correctly in the full-screen
  chat composer, including direct iTerm2 and tmux sessions.

## [0.8.73] - 2 September 2026

### Fixed

- Redirected chat tracing before configuration loads so routine startup logs
  remain in `~/.openprx/chat.log` instead of reappearing in the terminal when
  the full-screen TUI exits.

## [0.8.72] - 2 September 2026

### Fixed

- Removed the post-response `Thinking` card from the primary TUI transcript so
  each turn ends with a single `Worked for` summary and the assistant answer.
  Reasoning data remains available in the verbose transcript, and hidden
  reasoning no longer intercepts the tool-card `Tab` shortcut.

## [0.8.71] - 2 September 2026

### Changed

- Replaced the empty assistant waiting cursor with transcript-native, animated
  turn activity and elapsed time; running tools now own their spinner, completed
  turns retain a compact duration summary, and the pinned status bar no longer
  duplicates generation or turn-count state.
- Updated the main TUI composer prompt to `›` while retaining `>` for ASCII
  fallback and explicit labels for attached session targets.

## [0.8.70] - 2 September 2026

### Fixed

- Removed the OpenAI-compatible buffered-response two-minute deadline and
  stopped replaying ambiguous transport failures through the Responses API.
- Added WhatsApp typing and paused presence updates to long-running wacli turns.

## [0.8.69] - 31 August 2026

### Added

- Added an explicit wacli Message Yourself mode that accepts linked-account
  messages as owner input and uses wacli's opt-in self-send path for replies.

### Fixed

- Correlated self-chat replies with wacli's returned outbound message IDs so
  webhook echoes cannot re-enter the agent as new commands, including the race
  where an echo arrives before the send subprocess returns.

## [0.8.68] - 31 August 2026

### Fixed

- Included configured wacli channels in `prx channel list`, `prx channel doctor`,
  and `prx status`, and documented wacli in the channel command help.

## [0.8.67] - 31 August 2026

### Fixed

- Prevented healthy OpenAI-compatible SSE generations from being terminated by
  the non-streaming two-minute whole-response timeout.
- Prevented Chat and Agent streaming paths from replaying a request after any
  text, reasoning, or tool-call output has already been emitted.

## [0.8.20] - 26 July 2026

### Added

- Added pre-built-first `install.sh` and `install.ps1` entry points with exact
  version selection, SHA-256 verification, and atomic binary installation.
- Added installer and Rust toolchain contract gates to normal CI and the release
  workflow.

### Changed

- Aligned the declared, local, CI, audit, release, and Docker Rust toolchains on
  Rust 1.97.1.
- Updated the README and installation/configuration references to the real
  `prx` CLI and current release asset names.

### Fixed

- Removed host-shell ACL, command-text policy, OS sandbox, environment clearing,
  and synthetic PATH enforcement from interactive ShellTool, background shell,
  PTY, Cron shell, and Xin shell execution paths. Direct commands now inherit
  the parent environment and support normal host paths, `/dev/null`, variables,
  substitutions, pipelines, and background-process bookkeeping.
- Removed the obsolete `[autonomy.sandbox]` schema/templates and Landlock build
  feature so deleting the old switch cannot silently activate isolation.

## [0.8.19] - 19 July 2026

- Fixes group-chat `chat_profile_update` guidance and neutralizes internal
  scope wording in model-visible descriptions and errors.
- Adds safe compatible-provider fallback parsing for registered-tool
  `<function=NAME>{json}</function>` responses.
- Keeps runtime scope injection and target-field rejection unchanged.

## [0.8.18] - 19 July 2026

- Removes the `http_request` domain allowlist and all request permission
  gates. The tool is an unrestricted native HTTP primitive.
- Retains only transport behavior such as HTTP(S) URL syntax, timeout,
  response-size truncation, and response handling.

## [0.8.12] - 17 July 2026

### Fixed

- Kept synchronous PostgreSQL Cron operations and client shutdown off Tokio
  runtime threads, preventing deployed `cron` commands and scheduler calls from
  panicking while initializing or querying the shared PostgreSQL store.
- Made every release platform required, failed artifact uploads on missing
  files, and added a 20-file completeness assertion before publication.
- Added a Windows MSVC check to normal Rust CI so Windows compile failures are
  caught before an immutable release tag is created.

### Release status

- `v0.8.11` published a complete cross-platform GitHub Release, but its Stage 5
  deployment was rolled back after the isolated PostgreSQL legacy-Cron check
  reproduced the Tokio runtime panic. Production returned to healthy 0.8.7.

## [0.8.11] - 17 July 2026

### Fixed

- Restored the Windows release build by making the OpenRC shell-quoting helper
  available to the platform-independent script renderer.
- Prevented the release job from publishing incomplete assets when a required
  platform build fails.

### Release status

- `v0.8.10` was stopped before deployment after its Windows build failed. Its
  incomplete GitHub Release was removed and its immutable tag retained. Upgrade
  directly from the deployed 0.8.7 baseline to 0.8.12.
- `v0.8.11` was later stopped during Stage 5 and rolled back after its isolated
  PostgreSQL Cron deployment check exposed a Tokio runtime panic.

## [0.8.10] - 17 July 2026

### Fixed

- Made Cron's SQLite schema upgrade add the legacy `cron_runs.attempt_id` and
  `worker_id` columns before creating the attempt-identity index. Existing
  0.8.7 workspaces now initialize the scheduler without losing run history.

### Release status

- `v0.8.8`, `v0.8.9`, and `v0.8.10` were stopped before deployment. 0.8.9 exposed
  this legacy Cron upgrade-order defect during Stage 5 local-binary deployment;
  production was rolled back atomically and remained on 0.8.7. The 0.8.10
  Windows release build later failed, so its incomplete GitHub Release was
  removed without moving its tag. Upgrade directly from 0.8.7 to 0.8.12.

## [0.8.9] - 17 July 2026

### Fixed

- Preserved the immutable SQLite version-4 and PostgreSQL version-5 migration
  checksum anchors published by 0.8.7. New MessageEvent execution-metadata
  columns now have new migration registry versions instead of rewriting
  previously applied history, so read-only preflight and startup accept an
  existing 0.8.7 ledger.

### Release status

- `v0.8.8` was stopped before deployment after its production-ledger preflight
  found the checksum regression. Upgrade directly from 0.8.7 to 0.8.9.

## [0.8.8] - 16 July 2026

### Added

- One process-level `ConfigGenerationManager` now owns runtime configuration
  publication. Turns, messages, Cron/Xin work, webhooks, channels, and runtime
  events retain a typed, pinned configuration generation.
- Durable event, idempotency, usage/cost, process ownership, readiness, and
  recovery contracts now cover both SQLite and PostgreSQL-backed operation.
- Stage 9 runtime domains add bounded Nodes, a process-level Skill catalog,
  generation-owned Plugins/hooks, bounded media artifacts, and truthful
  provider routing/cost settlement.

### Changed

- Configuration reloads are transactional and field-aware. Snapshot-hot fields
  apply to newly admitted work, rebuild-and-swap fields publish only after
  candidate readiness, and process-only fields are reported as
  `restart_required` without falsely advancing active state.
- Chat and agent turns share authoritative tool execution, terminal commit,
  MessageEvent, approval, and usage/cost paths. Tool calls use durable
  reserve/execute/commit/replay semantics.
- Cron, Xin/Heartbeat, Channels, webhook, and self-system supervisors use
  generation fencing, readiness, rollback, and no-overlap replacement.
- `prx chat` now defaults to the fullscreen terminal UI on TTYs. Native terminal
  scrollback is no longer the chat transcript surface; use in-app scrolling while
  chatting and `/export [md|json]` to save a transcript. `PRX_TUI=0 prx chat`,
  `prx chat --plain`, and non-TTY stdin still use the plain reedline fallback.
  The previous `[chat].tui_mode` / `PRX_TUI_MODE` inline-vs-fullscreen selector
  is removed because fullscreen is now the only TUI renderer.

### Fixed

- Prevented partial terminal commits when workspace validation or usage/cost
  settlement fails; retries remain recoverable and idempotent.
- Scoped MessageEvent idempotency by workspace in both persistence backends.
- Enforced at-most-once tool execution across Chat and agent entry points.
- Made process kill, Cron leases, webhook ingestion, service status, health,
  readiness, migration diagnostics, and configured-backend selection truthful.

### Security

- **BREAKING** — leaving `OPENPRX_APPROVAL_OVERRIDE` unset no longer silently
  auto-approves tool approval in supervised mode. The TUI card plus Y/N
  keyboard path (full T5-1) remains Task #11; until that UI is connected, the
  fail-safe is deny. Setting `OPENPRX_APPROVAL_OVERRIDE=allow` restores the old
  behaviour; `deny` / `no` / `n` / `0` and unset all refuse. Codex S5 P0-3
  feedback: never silently auto-approve. `autonomy_level=Full` does not take
  this path; that behaviour is unchanged.

## [0.3.0] - 19 March 2026

### New Capabilities

- **Xin, from the Chinese word for heart, autonomous task engine** — Configuration-driven heartbeat
  scheduler for system-level autonomous work.
  - 5 built-in system tasks: health check, stale cleanup, memory
    evolution, fitness report, memory hygiene
  - 3 execution modes: Internal (Rust fn), AgentSession (LLM),
    Shell (command)
  - SQLite-backed task persistence with execution history
    (`xin/tasks.db`)
  - LLM tool (`xin`) with 7 actions: list, add, get, remove, status,
    pause, resume
  - Configurable: interval, max_concurrent, max_tasks, stale_timeout,
    builtin_tasks
  - Evolution/fitness integration mode — xin can take over standalone
    schedulers
  - Supervisor with exponential backoff restart and health monitoring
- **Chat module** — Extracted conversational session management with
  named constants
- **Terminal channel** — Dedicated terminal-based messaging channel
- `SecretStore::decrypt_and_migrate()` — Auto-migrate legacy `enc:`
  to `enc2:` (ChaCha20-Poly1305 AEAD)
- `SecretStore::needs_migration()` / `is_secure_encrypted()` — Secret
  format detection
- **Telegram mention_only mode** — Bot only responds to @-mentions
  in group chats

### Security

- **26-finding comprehensive audit** — Full regression audit of 170K+
  LOC, all findings fixed:
  - (C-1) SQLite foreign keys enabled in memory backend
  - (C-2) Cron atomic job claiming prevents double-execution
  - (C-3) SSRF DNS rebinding defense with resolved IP validation
  - (H-1..H-8) Memory LRU eviction, content hash expansion (128-bit),
    tool argument schema validation, MCP debug log redaction, rate
    limiting for web_fetch/http_request
  - (M-1..M-11) Optimistic concurrency for xin/cron stores, magic
    number constants, flaky test serialization
  - (L-1..L-4) Code quality improvements
- **Web console hardening** — 9 additional fixes:
  - (C-1) Rate limiter time arithmetic safety
  - (C-2) Config dual-store atomic update (Mutex + ArcSwap)
  - (C-3) Upload path traversal defense — reject absolute paths
    and `..` components
  - (H-1) Auth middleware now supports cookie authentication with
    CSRF protection
  - (H-2) Skill install URL validation — strict host parsing
    prevents prefix bypass
  - (H-3) WebSocket log stream connection limit (max 64 concurrent)
  - (M-1) Extended sensitive key detection patterns
  - (M-3) Pagination clamp allows small page sizes
  - (L-1) API error responses no longer leak internal Rust error
    details
- **Legacy XOR cipher migration**: `enc:` prefix deprecated,
  auto-migrated to `enc2:`

### Defect Fixes

- **Flaky proxy cache test** — Added `Mutex` serialization to prevent
  global cache race condition
- **Onboarding channel menu** — Enum-backed selector instead of
  hard-coded numeric match arms
- **OpenAI native tool spec** — Owned serializable structs for tool
  schema validation
- **Router audit fixes** — Provider reachability filtering, lock-safe
  async persistence, reserved `router/` namespace

### Deprecated

- `enc:` prefix for encrypted secrets — Use `enc2:`
  (ChaCha20-Poly1305) instead

## [0.2.1] - 11 March 2026

### Added

- **LLM Router Phase 1-5** — Delivered heuristic routing, capability
  registry, feedback loop updates, KNN semantic routing, and Automix
  adaptive escalation.

### Fixed

- **Router audit fixes** — Applied critical/high audit hardening for
  provider reachability filtering, lock-safe async outcome persistence,
  and reserved `router/` namespace enforcement.

## [0.1.0] - 13 February 2026

### Initial Runtime Surface

- **Modular Trait Core**: Pluggable Rust traits covering `Provider`, `Channel`, `Tool`, `Memory`, `Observer`, and `RuntimeAdapter`.
- **OpenRouter Model Backend**: Unified HTTPS provider integration for Anthropic, OpenAI, Gemini, and open-weight models.
- **Terminal Messaging Surface**: Interactive REPL and single-turn CLI invocation modes.
- **Structured Telemetry**: Composable `NoopObserver`, `LogObserver`, and `MultiObserver` fan-out sinks.
- **Policy & Autonomy Engine**: `ReadOnly`, `Supervised`, and `Full` operational modes with path-boundary and rate controls.
- **Built-in Workspace Tools**: Path-validated file read/write tools and subprocess execution tool.
- **Persistent Memory Stores**: Bundled SQLite full-text memory backend alongside human-readable Markdown workspace notes.
- **Periodic Heartbeat Runner**: Scheduled background task execution driven by `HEARTBEAT.md`.
- **Native Host Runtime**: Cross-platform native process adapter across Linux, macOS, and ARM64 SBCs.
- **TOML Configuration & Setup Wizard**: Schema-typed `config.toml` defaults and interactive workspace initialization CLI.
- **Primary CLI Subcommands**: Initial `chat`/`agent`, `gateway`, `status`, `cron`, `channel`, `tools`, and `init` commands.
- **Cross-Platform Release Automation**: Multi-architecture CI and release builds targeting Linux, macOS, and Windows.
- **Baseline Verification & Footprint**: Unit test coverage across core subsystems in a self-contained ~3 MiB stripped binary with bundled SQLite.

### Baseline Hardening

- Canonicalized path resolution preventing `..` directory traversal escapes.
- Subprocess argument and shell-metacharacter validation against command injection.
- Symlink and workspace-boundary checks when workspace confinement is enabled.
- Sensitive host path guards covering system configuration and SSH key directories.
