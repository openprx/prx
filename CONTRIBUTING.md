# OpenPRX Contributor Guide

Thank you for helping improve OpenPRX (`github.com/openprx/prx`). Please read this guide alongside [AGENTS.md](AGENTS.md) and [CLAUDE.md](CLAUDE.md) before opening a pull request.

## Toolchain & Local Inner Loop

OpenPRX pins its Rust toolchain in `rust-toolchain.toml` (`1.100.1`, Rust 2024 edition) and uses `--locked` dependencies.

~~~sh
git clone https://github.com/openprx/prx.git
cd prx

# Fast local verification loop (keep builds scoped to what changed)
cargo fmt --check --all
cargo clippy --lib --bins -- -D warnings
scripts/ci/build_architecture_boundaries.sh ./arch-check && ./arch-check --quiet
python3 scripts/ci/source_size_gate.py
python3 scripts/ci/docs_cjk_gate.py
~~~

Keep local iteration lightweight: compiling the entire workspace test archive requires ~20 minutes and ~20 GiB of target artifacts, so full test sharding and `--all-features` sweeps run in CI (`.github/workflows/ci-run.yml`). When editing a specific subsystem's unit tests, run targeted module checks or verify end-to-end behavior with a real `prx` binary against an isolated state directory.

## Subsystem Layout & Extension Traits

OpenPRX is organized around narrow, swappable domain traits registered through explicit factory modules:

~~~text
openprx/src/
  agent/           Orchestration loop, compaction, and turn state
  channels/        Messaging transports          (Channel trait)
  config/          Typed TOML schema & hot-swap  (Config public contract)
  console/         Web Console v2 API endpoints
  gateway/         Axum HTTP/WebSocket server & pairing auth
  memory/          SQLite & vector recall stores (Memory trait)
  nodes/           Distributed prx-node RPC mesh
  observability/   Tracing, Prometheus, & OTLP   (Observer trait)
  platform/        Cross-OS permissions & service templates
  providers/       Model API adapters & routing  (Provider trait)
  runtime/         Host execution adapters       (RuntimeAdapter trait)
  security/        ACLs, AEAD secrets, & policy  (SecurityPolicy)
  skills/          Skill catalog & lifecycle
  tools/           Agent capability surface      (Tool trait)
  xin/             Autonomous heartbeat & goal engine
~~~

### Extending OpenPRX

- **Adding a model provider**: Implement `Provider` under `src/providers/<name>.rs` and wire it into `src/providers/mod.rs` + `catalog/models.json`.
- **Adding a messaging channel**: Implement `Channel` under `src/channels/<name>.rs` with consistent `send`, `listen`, and `health_check` semantics, and update `src/config/schema/` + `docs/channels.md`.
- **Adding an agent tool**: Implement `Tool` under `src/tools/<name>.rs` with strict JSON Schema validation, typed `ToolResult` errors (zero panics), factory registration, and matching `docs/tools.md` documentation.

## Production Code & Documentation Standards

1. **Panic-free production Rust**: `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, `unreachable!()`, panicking slice indexing, and `std::sync::Mutex` / `RwLock` are denied by Clippy outside `#[cfg(test)]`. Use `?`, typed errors, `parking_lot` (sync), or `tokio::sync` (async).
2. **Focused file responsibilities**: Keep each source file focused on a single responsibility (well under the repository's `source_size_gate.py` ceiling, targeting `<= 2,000` lines per file).
3. **Public contract synchronization**: Any change to `src/config/schema.rs` or CLI flags must update the matching reference under `docs/`. All repository prose, comments, and commits are written in English (`docs_cjk_gate.py`).
4. **Zero secret or personal-identity leakage**: Never commit real API keys, tokens, personal names, emails, or private endpoints; use project-scoped placeholders (`prx_user`, `PRXAgent`, `example.com`).
5. **Conventional Commit titles**: Format commit subjects as `feat(scope): ...`, `fix(scope): ...`, `refactor(scope): ...`, `docs(scope): ...`, or `chore(scope): ...`.

## Pre-Submission Checklist

- [ ] `cargo fmt --check --all` reports zero formatting diffs.
- [ ] `cargo clippy --lib --bins -- -D warnings` (and `--all-targets --all-features` when touching feature-gated code or test signatures) compiles with zero warnings.
- [ ] Standalone `scripts/ci/build_architecture_boundaries.sh` scanner binary passes 100% of probes.
- [ ] `python3 scripts/ci/source_size_gate.py` and `python3 scripts/ci/docs_cjk_gate.py` pass.
- [ ] Matching `docs/*.md` runtime contract pages are updated for any CLI, tool, channel, provider, or config change.
- [ ] Pull request template (`.github/pull_request_template.md`) is completed with verification evidence and rollback notes.

## Security Reports & Dual License

- Report security vulnerabilities privately per [SECURITY.md](SECURITY.md) (`soc@sylvode.org` or GitHub Security Advisories).
- Contributions submitted to OpenPRX are dual-licensed under **MIT OR Apache-2.0** to match the repository license.
