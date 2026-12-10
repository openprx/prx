# AGENTS.md — OpenPRX Engineering & Collaboration Protocol

This document defines the mandatory repository-wide engineering protocol for human developers and autonomous coding agents working in OpenPRX (`github.com/openprx/prx`). Read it alongside [CLAUDE.md](CLAUDE.md) before modifying code, configuration, workflows, or documentation.

## 1. Architecture Overview

OpenPRX (`openprx`, binary `prx` + `prx-node`) is a Rust-first autonomous agent runtime engineered for deterministic performance, compact binary footprint, strict type safety, and modular extensibility.

Capabilities are extended primarily by implementing narrow domain traits and registering concrete adapters in subsystem factory modules rather than weaving cross-cutting conditionals through core orchestration:

- `src/providers/traits.rs` — `Provider` (LLM / multimodal model transports)
- `src/channels/traits.rs` — `Channel` (interactive TUI, messaging platforms, webhooks)
- `src/tools/traits.rs` — `Tool` (shell, filesystem, memory, browser, MCP, awareness)
- `src/memory/traits.rs` — `Memory` (SQLite WAL & vector recall engines)
- `src/observability/traits.rs` — `Observer` (structured tracing, Prometheus, OTLP)
- `src/runtime/traits.rs` — `RuntimeAdapter` (native host process execution)

## 2. Foundational Codebase Realities

1. **Trait-and-factory modularity**: Subsystem contracts isolate provider wire formats, channel transports, storage engines, and tool implementations from `src/agent/` turn orchestration.
2. **Unrestricted `Full` autonomy with intact security boundaries**: At default `Full` autonomy, OpenPRX executes agent, child-session, cron, Xin, and skill actions without artificial permission gates, while strictly enforcing caller authentication/pairing, AEAD secret protection and log redaction, MAC/witness integrity, and sub-session depth limits (`1`).
3. **Footprint and build-budget discipline**: Release profiles (`opt-level = "z"`, `lto`, `panic = "abort"`) and minimal crate feature sets are deliberate product constraints; avoid pulling heavy transitive dependencies for minor convenience.
4. **Public configuration & CLI contracts**: `src/config/schema.rs` and CLI subcommands/flags form user-facing contracts whose behavior must always match `docs/*.md`.
5. **Parallel worktree isolation**: Multi-lane development cuts isolated module branches from `origin/next` with zero file overlap across concurrent lanes.

## 3. Normative Engineering Principles

### 3.1 Explicit Simplicity (KISS)

- Favor direct control flow, exhaustive `match` arms, and strongly typed Rust structs over macro magic or opaque dynamic dispatch.
- Keep failure branches local, typed, and immediately readable during audits.

### 3.2 Concrete Scope Only (YAGNI)

- Introduce config fields, trait methods, Cargo features, or CLI switches only when backed by an active, verified requirement and at least one real caller.
- Return explicit typed errors for unsupported operations instead of stubbed or partial fallbacks.

### 3.3 Rule-of-Three Sharing (DRY Without Coupling)

- Keep small, self-contained helpers local when sharing would couple independent providers, channels, or tools.
- Extract shared utilities only once a stable pattern repeats at least three times, respecting inward dependency direction.

### 3.4 Single Responsibility & Narrow Interfaces (SRP / ISP)

- Keep each file focused on one domain responsibility (targeting `<= 2,000` lines per source file and strictly below `scripts/ci/source_size_gate.py`).
- Separate policy (`src/security/`), transport (`src/channels/`, `src/gateway/`), model IO (`src/providers/`), storage (`src/memory/`), and orchestration (`src/agent/`).

### 3.5 Typed Error Propagation & Zero Silent Swallowing

- Propagate failures with `?` and `anyhow::Context` / `thiserror` domain enums.
- Never silently discard operational errors or log raw credentials, bearer tokens, or private payloads.

### 3.6 Deterministic Builds & Reproducible Verification

- Keep `Cargo.lock` synchronized (`--locked` across CI and release gates) and pin the compiler version across `rust-toolchain.toml`, `Cargo.toml`, `Dockerfile`, and `.github/workflows/*.yml` (`scripts/ci/rust_toolchain_sync_gate.sh`).
- Box large async turn/provider futures (`Box::pin`) where needed to keep stack frames bounded.

### 3.7 Atomic Reversibility

- Scope each branch and commit to a single coherent module or defect so any regression can be reverted cleanly without disentangling unrelated refactors.

### 3.8 Documentation & Repository Language Parity

- All repository source files, comments, commit messages, pull-request templates, and tracked Markdown documents must be written in English (`python3 scripts/ci/docs_cjk_gate.py`).
- Canonical documentation entry points (`README.md`, `CHANGELOG.md`, `docs/one-click-bootstrap.md`, `docs/configuration.md`, `docs/providers.md`, `docs/channels.md`, `docs/tools.md`, `docs/remote-nodes.md`, `docs/web-console.md`, `docs/security.md`) must stay synchronized with runtime behavior.

### 3.9 Panic-Free Production + Hardened Tests

A single panic inside `prx` terminates every active session in the process (`panic = "abort"` in release profiles), and unbounded test fixtures or subprocess reads can OOM or stall CI workers on Linux and macOS.

**Mandatory production rules (all code outside `#[cfg(test)]`)**:

- `.unwrap()`, `.expect()`, `panic!()`, `unreachable!()`, `todo!()`, `unimplemented!()`, panicking slice/array indexing, `std::sync::Mutex` / `RwLock`, and `#[allow(clippy::unwrap_used | expect_used | panic)]` overrides are forbidden without exception.
- Compile-time constant regexes or parsers store `LazyLock<Result<T, E>>` and propagate errors via `?` at call sites; broken internal invariants likewise return typed `Result` errors.
- Never treat `std::panic::catch_unwind` as an error-recovery mechanism (under `panic = "abort"` it never unwinds).

**Mandatory test & fuzzing rules (`#[cfg(test)]`, `tests/`, `fuzz/`)**:

- Follow the [Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html): `.expect("test: <invariant>")` and contextual `assert!` / `assert_eq!` messages are permitted inside `#[cfg(test)]`; prefer pattern matching (`let Some(...) = ... else { panic!(...) }`) over `is_some()` + `unwrap()`; place unit tests in leaf modules (`mod.rs` holds module declarations and re-exports only).
- **Bound every read**: Never call unbounded `read_to_end`, `read_to_string`, or `lines()` on external/peer streams; cap reads with `.take(MAX_BYTES)`.
- **Clamp allocations**: Never pass untrusted lengths directly into `Vec::with_capacity`, `String::with_capacity`, or `vec![0; len]`; clamp against a named constant first.
- **Bounded channels only**: Always use bounded `mpsc::channel(CAPACITY)`, never `unbounded_channel`.
- **Explicit timeouts & process cleanup**: Wrap async waits in `tokio::time::timeout` and configure spawned child processes with `kill_on_drop(true)`.
- **Bounded property/fuzz inputs**: Use named constants for iteration counts, recursion depth, and `-rss_limit_mb` / `-max_len` / `-timeout` fuzz flags.
- **Isolated temporary directories**: Use `tempfile::TempDir` for filesystem fixtures; never use hardcoded shared `/tmp` paths.

## 4. High-Level Repository Map

- `src/main.rs` & `src/bin/prx-node.rs` — CLI and remote-node binary entrypoints
- `src/lib.rs` — crate module graph and public exports
- `src/agent/` — agent turn loop, context compaction, and sub-session coordination
- `src/chat/` — fullscreen Ratatui TUI, slash commands, and PTY shell handoff
- `src/channels/` — messaging transports (CLI, Ramflux, Telegram, Discord, Slack, Matrix, Email, WhatsApp, Lark, etc.)
- `src/config/` — typed TOML configuration schema, deprecations, and `ArcSwap` hot-reload
- `src/console/` & `console/` — Web Console v2 API handlers and SolidJS frontend workspace
- `src/cron/` & `src/xin/` — scheduled cron jobs and autonomous Xin task/goal engine
- `src/daemon/` & `src/service/` — background daemon supervisor and OS service templates
- `src/gateway/` — Axum HTTP/WebSocket server, pairing, compatibility APIs, and `AwarenessHub`
- `src/memory/` — SQLite WAL persistence, FTS/vector recall, and session stores
- `src/nodes/` — distributed `prx-node` mTLS/SPIFFE transport
- `src/observability/` — tracing subscribers, Prometheus metrics, and blocking-client OTLP export
- `src/platform/` — cross-OS system permission probes and session posture
- `src/providers/` & `catalog/` — model provider adapters, router, and embedded model catalog
- `src/runtime/` — native process runtime adapters
- `src/security/` & `src/acl/` — AEAD `SecretStore`, capability tokens, and identity-scope ACLs
- `src/skills/` & `plugins/` — skill discovery/lifecycle and WASM Component Model plugins
- `src/tools/` — built-in agent tools and MCP client integration
- `tests/architecture_boundaries/` — standalone compile-time and source-tree invariant scanners
- `scripts/ci/` & `.github/workflows/` — local and GitHub Actions verification gates

## 5. Path Risk Tiers

Classify every change by its highest-risk touched surface when selecting verification depth:

- **Low risk**: Markdown documentation, comments, or issue/PR templates (`docs/**`, `*.md`).
- **Medium risk**: Isolated feature or UI/provider logic under `src/**` or `console/**` that does not alter security, process, or CI boundaries.
- **High risk**: `src/security/**`, `src/acl/**`, `src/runtime/**`, `src/gateway/**`, `src/tools/**`, `src/session_worker/**`, `Cargo.toml`, `deny.toml`, `install.*`, `scripts/bootstrap.sh`, and `.github/workflows/**`.

## 6. Module Lane & Worktree Workflow

### 6.1 Branching, Checkpoints & Promotion (`origin/next` -> `main`)

- Cut every feature or fix branch into a dedicated Git worktree from `origin/next` (one module per branch, zero overlapping files across parallel worktrees).
- Resolve open architectural parameters in the design spec before coding; stop and escalate rather than inventing unverified contract values.
- Commit clean, conventional English checkpoints (`feat(scope): ...`, `fix(scope): ...`, `refactor(scope): ...`, `chore(scope): ...`) with the contributor's Git identity and zero AI/tool attribution trailers.
- Coding lanes focus on production logic (updating existing tests mechanically only when an intentional contract change invalidates them) and run scoped local gates rather than full 20-minute `cargo test` builds.
- Every behavior change is verified against a real `prx` binary (compiled without `test-mock`) talking to live providers on an isolated state directory before landing onto `next` via `--ff-only`.
- `main` receives changes exclusively via fast-forward/PR promotion from `next` once local gates, real-run verification, `CI Run`, and `Sec Audit` are green.

### 6.2 Naming Conventions

- Follow standard Rust casing: `snake_case` modules/functions/variables, `PascalCase` types/traits/enums, `SCREAMING_SNAKE_CASE` constants/statics.
- Name implementations by domain role (`OpenRouterProvider`, `TelegramChannel`, `ShellTool`, `SqliteMemory`) rather than generic `Manager` / `Helper` suffixes.
- Keep factory keys lowercase and stable (`"openrouter"`, `"telegram"`, `"shell"`).

## 7. Subsystem Playbooks

- **New Provider / Channel / Tool**: Implement the subsystem trait (`Provider`, `Channel`, or `Tool`), register in the subsystem factory, enforce strict input validation and panic-free `Result` returns, and document configuration/usage in `docs/`.
- **Gateway / Security / Workflow Edits**: Verify authentication, secret redaction, and rollback behavior; changes under `.github/workflows/**` must pass `scripts/ci/test_*.py`, `release_gate_tests.sh`, and `rust_toolchain_sync_gate.sh` and comply with `docs/actions-source-policy.md`.
- **Installer & Container Edits**: Validate `sh -n install.sh`, `bash -n scripts/bootstrap.sh`, `./scripts/ci/installer_contract_gate.sh`, and `./scripts/test_dockerignore.sh`.

## 8. Scoped Local Validation Matrix

Run these fast inner-loop checks inside the active worktree before reporting a coding lane ready:

~~~sh
cargo fmt --check --all
cargo clippy --lib --bins -- -D warnings
cargo clippy --all-targets --all-features -- -D warnings
scripts/ci/build_architecture_boundaries.sh ./arch-scan && ./arch-scan --quiet
python3 scripts/ci/source_size_gate.py
~~~

For documentation, workflow, or manifest edits, additionally run:

~~~sh
python3 scripts/ci/docs_cjk_gate.py
./scripts/ci/docs_quality_gate.sh
./scripts/ci/rust_toolchain_sync_gate.sh
./scripts/ci/installer_contract_gate.sh
./scripts/test_dockerignore.sh
python3 -m unittest discover -s scripts/ci -p 'test_*.py'
~~~

## 9. Data Hygiene & Attribution Rules

### 9.1 Privacy & Project-Neutral Placeholders

- Never commit real API keys, bearer tokens, passwords, personal names, personal email addresses, phone numbers, street addresses, or private hostnames anywhere in code, tests, fixtures, docs, or commit messages.
- Use neutral OpenPRX placeholders whenever actor or host examples are required: `PRXAgent`, `PRXOperator`, `prx_user`, `prx_node`, `prx_workspace`, `example.com`.
- Scrub and anonymize any external reproduction payload prior to staging (`git diff --cached`).

### 9.2 Human Contributor Attribution on Consolidated PRs

- When consolidating or superseding another human contributor's pull request and carrying forward substantive code or design work, note `Supersedes #<id>` in the PR description and preserve human authorship in accordance with GitHub's standard trailer format; omit trailers when no code or design was carried over. Never add AI model or agent attribution trailers.
