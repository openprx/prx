# AGENTS.md — PRX Agent Engineering Protocol

This file defines the default working protocol for coding agents in this repository.
Scope: entire repository.

## 1) Project Snapshot (Read First)

PRX is a Rust-first autonomous agent runtime optimized for:

- high performance
- high efficiency
- high stability
- high extensibility
- high sustainability
- high security

Core architecture is trait-driven and modular. Most extension work should be done by implementing traits and registering in factory modules.

Key extension points:

- `src/providers/traits.rs` (`Provider`)
- `src/channels/traits.rs` (`Channel`)
- `src/tools/traits.rs` (`Tool`)
- `src/memory/traits.rs` (`Memory`)
- `src/observability/traits.rs` (`Observer`)
- `src/runtime/traits.rs` (`RuntimeAdapter`)

## 2) Deep Architecture Observations (Why This Protocol Exists)

These codebase realities should drive every design decision:

1. **Trait + factory architecture is the stability backbone**
    - Extension points are intentionally explicit and swappable.
    - Most features should be added via trait implementation + factory registration, not cross-cutting rewrites.
2. **Security-critical surfaces are first-class and internet-adjacent**
    - `src/gateway/`, `src/security/`, `src/tools/`, `src/runtime/` carry high blast radius.
    - Defaults already lean secure-by-default (pairing, bind safety, limits, secret handling); keep it that way.
3. **Performance and binary size are product goals, not nice-to-have**
    - `Cargo.toml` release profile and dependency choices optimize for size and determinism.
    - Convenience dependencies and broad abstractions can silently regress these goals.
4. **Config and runtime contracts are user-facing API**
    - `src/config/schema.rs` and CLI commands are effectively public interfaces.
    - Backward compatibility and explicit migration matter.
5. **The project now runs in high-concurrency collaboration mode**
    - CI + docs governance + label routing are part of the product delivery system.
    - PR throughput is a design constraint; not just a maintainer inconvenience.

## 3) Engineering Principles (Normative)

These principles are mandatory by default. They are not slogans; they are implementation constraints.

### 3.1 KISS (Keep It Simple, Stupid)

**Why here:** Runtime + security behavior must stay auditable under pressure.

Required:

- Prefer straightforward control flow over clever meta-programming.
- Prefer explicit match branches and typed structs over hidden dynamic behavior.
- Keep error paths obvious and localized.

### 3.2 YAGNI (You Aren't Gonna Need It)

**Why here:** Premature features increase attack surface and maintenance burden.

Required:

- Do not add new config keys, trait methods, feature flags, or workflow branches without a concrete accepted use case.
- Do not introduce speculative “future-proof” abstractions without at least one current caller.
- Keep unsupported paths explicit (error out) rather than adding partial fake support.

### 3.3 DRY + Rule of Three

**Why here:** Naive DRY can create brittle shared abstractions across providers/channels/tools.

Required:

- Duplicate small, local logic when it preserves clarity.
- Extract shared utilities only after repeated, stable patterns (rule-of-three).
- When extracting, preserve module boundaries and avoid hidden coupling.

### 3.4 SRP + ISP (Single Responsibility + Interface Segregation)

**Why here:** Trait-driven architecture already encodes subsystem boundaries.

Required:

- Keep each module focused on one concern.
- Extend behavior by implementing existing narrow traits whenever possible.
- Avoid fat interfaces and “god modules” that mix policy + transport + storage.

### 3.5 Fail Fast + Explicit Errors

**Why here:** Silent fallback in agent runtimes can create unsafe or costly behavior.

Required:

- Prefer explicit `bail!`/errors for unsupported or unsafe states.
- Never silently broaden permissions/capabilities.
- Document fallback behavior when fallback is intentional and safe.

### 3.6 Secure by Default + Least Privilege

**Why here:** Gateway/tools/runtime can execute actions with real-world side effects.

Required:

- Deny-by-default for access and exposure boundaries.
- Never log secrets, raw tokens, or sensitive payloads.
- Keep network/filesystem/shell scope as narrow as possible unless explicitly justified.

### 3.7 Determinism + Reproducibility

**Why here:** Reliable CI and low-latency triage depend on deterministic behavior.

Required:

- Prefer reproducible commands and locked dependency behavior in CI-sensitive paths.
- Keep tests deterministic (no flaky timing/network dependence without guardrails).
- Ensure local validation commands map to CI expectations.

### 3.8 Reversibility + Rollback-First Thinking

**Why here:** Fast recovery is mandatory under high PR volume.

Required:

- Keep changes easy to revert (small scope, clear blast radius).
- For risky changes, define rollback path before merge.
- Avoid mixed mega-patches that block safe rollback.

### 3.9 Panic-Free Production + Hardened Tests

**Why here:** A panic in the agent runtime kills every session in the process (release builds use `panic = "abort"`), and test code that reads hostile input can exhaust memory or hang Linux and macOS hosts.

Required in production code (everything outside `#[cfg(test)]`):

- No `.unwrap()`, `.expect()`, `panic!`, `unreachable!`, `todo!`, `unimplemented!` or panicking indexing, and no `#[allow(clippy::unwrap_used | expect_used | panic)]` to get around the lints. There is no exception, including hardcoded constants: store `LazyLock<Result<Regex, regex::Error>>` and propagate the error on use.
- Broken internal invariants return a typed error too.
- `panic::catch_unwind` is not an error path: under `panic = "abort"` it catches nothing (Google Rust Style Guide: banned in first-party code except as defense in depth that nothing relies on).

Required in test code:

Test code follows the Google Rust Style Guide (https://google.github.io/styleguide/rustguide.html) and the module flow in §6.1. From the guide:

- Panics are allowed in tests for assertions: `.unwrap()`, `.expect()`, `assert!`, `panic!` are fine under `#[cfg(test)]` (clippy.toml `allow-*-in-tests`). Prefer `.expect("test: <what>")` over `.unwrap()` so the failure says why.
- Every non-trivial `assert!` / `assert_eq!` carries a context message that says what broke (API misuse vs implementation bug); it must not just repeat the condition.
- Prefer `if let` / `match` / `assert_matches!` over check-then-unwrap (`is_some()` followed by `unwrap()`).
- Unit tests live in `#[cfg(test)] mod tests` of the leaf module; `use super::*;` is allowed there. Non-leaf `mod.rs` files hold only declarations and re-exports.
- No `panic::catch_unwind` in tests; use `#[should_panic]` or assert on the returned `Err`.
- `#[rustfmt::skip]` only for manual alignment or generated data, never for personal style.

Test code is attack surface too: a test that reads a hostile fixture, socket, subprocess or env var can exhaust memory or hang the host (Linux and macOS CI alike). PRX rules (not in the Google guide):

- **Bound every read.** Never `read_to_end` / `read_to_string` / `lines()` on input the test does not fully control; use `.take(MAX_BYTES)` and fail on overflow.
- **Never size an allocation from input.** No `Vec::with_capacity(len)`, `vec![0; len]` or `String::with_capacity(len)` where `len` comes from bytes, headers, env or a peer; clamp to a named constant first.
- **Bounded queues only.** `mpsc::channel(N)` with an explicit `N`; no `unbounded_channel` in tests.
- **Every async test and child process has a deadline.** Wrap waits in `tokio::time::timeout`; spawn children with `kill_on_drop(true)`; never wait on a peer without a timeout.
- **Bound generated data and recursion.** Sizes, iteration counts and nesting depth in tests and property tests are named constants, never derived from input.
- **Isolate the filesystem.** Use `tempfile::TempDir`; never a fixed `/tmp` path (symlink / pre-creation attacks); never write outside the temp dir.
- **Fuzz targets** run with explicit `-rss_limit_mb`, `-max_len` and `-timeout`.
- No flaky timing tests: thresholds at 2x expected, or mock time.
- Test error paths, not just happy paths.

## 4) Repository Map (High-Level)

- `src/main.rs` — CLI entrypoint and command routing
- `src/lib.rs` — module exports and shared command enums
- `src/config/` — schema + config loading/merging
- `src/agent/` — orchestration loop
- `src/gateway/` — webhook/gateway server
- `src/security/` — policy, pairing, secret store
- `src/memory/` — markdown/sqlite memory backends + embeddings/vector merge
- `src/providers/` — model providers and resilient wrapper
- `src/channels/` — Telegram/Discord/Slack/etc channels
- `src/tools/` — tool execution surface (shell, file, memory, browser)
- `src/runtime/` — runtime adapters (currently native)
- `docs/` — task-oriented documentation system (hubs, unified TOC, references, operations, security proposals, multilingual guides)
- `.github/` — CI, templates, automation workflows

## 4.1 Documentation System Contract (Required)

Treat documentation as a first-class product surface, not a post-merge artifact.

Canonical entry points:

- root project overview: `README.md`
- installation contract: `docs/one-click-bootstrap.md`
- runtime topics: `docs/configuration.md`, `docs/providers.md`,
  `docs/channels.md`, `docs/tools.md`
- release history: `CHANGELOG.md`

Runtime-contract references (must track behavior changes):

- `docs/one-click-bootstrap.md`
- `docs/configuration.md`
- `docs/providers.md`
- `docs/channels.md`
- `docs/tools.md`
- `docs/remote-nodes.md`
- `docs/web-console.md`

Required docs governance rules:

- Keep README/hub top navigation and quick routes intuitive and non-duplicative.
- Keep proposal/roadmap docs explicitly labeled; avoid mixing proposal text into runtime-contract docs.
- Keep project snapshots date-stamped and immutable once superseded by a newer date.
- Do not list missing docs or translations as canonical entry points. Add
  language parity requirements only when those entry points exist in-tree.

## 5) Risk Tiers by Path (Review Depth Contract)

Use these tiers when deciding validation depth and review rigor.

- **Low risk**: docs/chore/tests-only changes
- **Medium risk**: most `src/**` behavior changes without boundary/security impact
- **High risk**: `src/security/**`, `src/runtime/**`, `src/gateway/**`, `src/tools/**`, `.github/workflows/**`, access-control boundaries

When uncertain, classify as higher risk.

## 6) Agent Workflow (Required)

1. **Read before write**
    - Inspect existing module, factory wiring, and adjacent tests before editing.
2. **Define scope boundary**
    - One concern per PR; avoid mixed feature+refactor+infra patches.
3. **Implement minimal patch**
    - Apply KISS/YAGNI/DRY rule-of-three explicitly.
4. **Validate by risk tier**
    - Docs-only: lightweight checks.
    - Code/risky changes: full relevant checks and focused scenarios.
5. **Document impact**
    - Update docs/PR notes for behavior, risk, side effects, and rollback.
    - If CLI/config/provider/channel behavior changed, update corresponding runtime-contract references.
    - If docs entry points changed, keep all in-tree entry points aligned.
6. **Respect queue hygiene**
    - If replacing old PR: declare `Supersedes #...`.

### 6.1 Branch / Commit / PR Flow (Required)

All contributors (human or agent) must follow the same collaboration flow:

- Create and work from a non-`main` branch.
- Commit changes to that branch with clear, scoped commit messages.
- The unit of work is one module: one branch, landed whole. The controller settles every open design value in the design document before coding; stop and ask instead of inventing one.
- While coding, commit checkpoints on the branch. A lane does not push, open a PR or land.
- A lane writes no test code (owner 2026-11-20). When the module passes the lane's gates (the scoped checks; a lane runs no `cargo test` — the existing suite runs once in the controller's full gate), the lane reports and the branch gets a real test on a debug binary. The full gate is the controller's local full gate (the ci-run.yml gate set plus supply-chain checks, run on the build hosts).
- There is no code review after coding. Each test must exercise the changed path through real components; there are no break-the-fix checks.
- Work is cut from and rebased onto `origin/next`. When the local full gate is green on the branch rebased onto the live `origin/next`, the controller lands it in `next` by fast-forward and deletes the branch. `main` only receives `next`, through a promotion PR, after the full gate and GitHub CI are green. GitHub CI runs on `next` after the push. A change to Windows-only code, installers or `.github/workflows` goes through a PR and GitHub CI first.
- A red `next` becomes the next task.

### 6.2 Worktree Workflow (Required for Multi-Track Agent Work)

Use Git worktrees to isolate concurrent agent/human tracks safely and predictably:

- Use one worktree per active branch/PR stream to avoid cross-task contamination.
- Keep each worktree on a single branch; do not mix unrelated edits in one worktree.
- Run validation commands inside the corresponding worktree before commit/PR.
- Name worktrees clearly by scope (for example: `wt/ci-hardening`, `wt/provider-fix`) and remove stale worktrees when no longer needed.
- PR checkpoint rules from section 6.1 still apply to worktree-based development.

### 6.3 Code Naming Contract (Required)

Apply these naming rules for all code changes unless a subsystem has a stronger existing pattern.

- Use Rust standard casing consistently: modules/files `snake_case`, types/traits/enums `PascalCase`, functions/variables `snake_case`, constants/statics `SCREAMING_SNAKE_CASE`.
- Name types and modules by domain role, not implementation detail (for example `DiscordChannel`, `SecurityPolicy`, `MemoryStore` over vague names like `Manager`/`Helper`).
- Keep trait implementer naming explicit and predictable: `<ProviderName>Provider`, `<ChannelName>Channel`, `<ToolName>Tool`, `<BackendName>Memory`.
- Keep factory registration keys stable, lowercase, and user-facing (for example `"openai"`, `"discord"`, `"shell"`), and avoid alias sprawl without migration need.
- Name tests by behavior/outcome (`<subject>_<expected_behavior>`) and keep fixture identifiers neutral/project-scoped.
- If identity-like naming is required in tests/examples, use PRX-native labels only (`PRXAgent`, `prx_user`, `prx_node`).

### 6.4 Architecture Boundary Contract (Required)

Use these rules to keep the trait/factory architecture stable under growth.

- Extend capabilities by adding trait implementations + factory wiring first; avoid cross-module rewrites for isolated features.
- Keep dependency direction inward to contracts: concrete integrations depend on trait/config/util layers, not on other concrete integrations.
- Avoid creating cross-subsystem coupling (for example provider code importing channel internals, tool code mutating gateway policy directly).
- Keep module responsibilities single-purpose: orchestration in `agent/`, transport in `channels/`, model I/O in `providers/`, policy in `security/`, execution in `tools/`.
- Introduce new shared abstractions only after repeated use (rule-of-three), with at least one real caller in current scope.
- For config/schema changes, treat keys as public contract: document defaults, compatibility impact, and migration/rollback path.

## 7) Change Playbooks

### 7.1 Adding a Provider

- Implement `Provider` in `src/providers/`.
- Register in `src/providers/mod.rs` factory.
- Add focused tests for factory wiring and error paths.
- Avoid provider-specific behavior leaks into shared orchestration code.

### 7.2 Adding a Channel

- Implement `Channel` in `src/channels/`.
- Keep `send`, `listen`, `health_check`, typing semantics consistent.
- Cover auth/allowlist/health behavior with tests.

### 7.3 Adding a Tool

- Implement `Tool` in `src/tools/` with strict parameter schema.
- Validate and sanitize all inputs.
- Return structured `ToolResult`; no panics anywhere in production code (§3.9).

### 7.4 Security / Runtime / Gateway Changes

- Include threat/risk notes and rollback strategy.
- Add/update tests or validation evidence for failure modes and boundaries.
- Keep observability useful but non-sensitive.
- For `.github/workflows/**` changes, include Actions allowlist impact in PR notes and update `docs/actions-source-policy.md` when sources change.

### 7.5 Docs System / README / IA Changes

- Treat docs navigation as product UX: preserve clear pathing from README to
  installation and runtime-topic docs.
- Keep top-level nav concise; avoid duplicative links across adjacent nav blocks.
- When runtime surfaces change, update the corresponding installation,
  provider, channel, tool, or configuration reference.
- Keep every in-tree translated entry point aligned when nav or key wording changes.
- For docs snapshots, add new date-stamped files for new sprints rather than rewriting historical context.

## 8) Validation Matrix

Default local checks for code changes (a scoped inner loop; the controller's local full gate runs once on the finished branch):

```bash
cargo fmt --all
cargo clippy --lib --bins -- -D warnings                    # inner loop: production code only
cargo clippy --all-targets --all-features -- -D warnings    # once, before reporting
scripts/ci/build_architecture_boundaries.sh /tmp/arch && /tmp/arch   # boundary scanners, standalone build
```

Do not write test code (owner 2026-11-20): a lane writes business logic only. It keeps the existing tests compiling and passing with the smallest mechanical edit, deletes a test that asserts behaviour the change intentionally replaces, and lists every such edit in its report. A change is verified by a real test: a debug `prx` built from the branch, run against real providers on an isolated state directory. Rules below about test style and placement apply to the existing tests when they are edited. A test that needs the real `prx` binary is an integration test under `tests/` (it gets `CARGO_BIN_EXE_prx`); a lib unit test must not depend on the binary artifact, because building both in one CI archive exhausts the hosted runner's memory.

A lane does not run the whole-workspace suite, mutation batches or stress loops. It runs no `cargo test` at all.

Additional expectations by change type:

- **Docs/template-only**:
  - run markdown lint, link-integrity, and CJK (`./scripts/ci/docs_cjk_gate.sh`) checks
  - if touching README or installation docs, verify every linked in-tree entry point
  - if touching installer/bootstrap docs or scripts, run
    `sh -n install.sh`, `bash -n scripts/bootstrap.sh`, and
    `./scripts/ci/installer_contract_gate.sh`
- **Workflow changes**: validate YAML syntax; run workflow lint/sanity checks when available.
- **Security/runtime/gateway/tools**: include at least one boundary/failure-mode validation.

If full checks are impractical, run the most relevant subset and document what was skipped and why.

## 9) Collaboration and PR Discipline

- Follow `.github/pull_request_template.md` fully (including side effects / blast radius).
- Keep PR descriptions concrete: problem, change, non-goals, risk, rollback.
- Use conventional commit titles.
- All repository text (code, comments, commits, docs) is English.
- Prefer small PRs (`size: XS/S/M`) when possible.
- Agent-assisted PRs are welcome, **but contributors remain accountable for understanding what their code will do**.

### 9.1 Privacy/Sensitive Data and Neutral Wording (Required)

Treat privacy and neutrality as merge gates, not best-effort guidelines.

- Never commit personal or sensitive data in code, docs, tests, fixtures, snapshots, logs, examples, or commit messages.
- Prohibited data includes (non-exhaustive): real names, personal emails, phone numbers, addresses, access tokens, API keys, credentials, IDs, and private URLs.
- Use neutral project-scoped placeholders (for example: `user_a`, `test_user`, `project_bot`, `example.com`) instead of real identity data.
- Test names/messages/fixtures must be impersonal and system-focused; avoid first-person or identity-specific language.
- If identity-like context is unavoidable, use PRX-scoped roles/labels only (for example: `PRXAgent`, `PRXOperator`, `prx_user`) and avoid real-world personas.
- Recommended identity-safe naming palette (use when identity-like context is required):
  - actor labels: `PRXAgent`, `PRXOperator`, `PRXMaintainer`, `prx_user`
  - service/runtime labels: `prx_bot`, `prx_service`, `prx_runtime`, `prx_node`
  - environment labels: `prx_project`, `prx_workspace`, `prx_channel`
- If reproducing external incidents, redact and anonymize all payloads before committing.
- Before push, review `git diff --cached` specifically for accidental sensitive strings and identity leakage.

### 9.2 Superseded-PR Attribution (Required)

When a PR supersedes another contributor's PR and carries forward substantive code or design decisions, preserve authorship explicitly.

- In the integrating commit message, add one `Co-authored-by: Name <email>` trailer per superseded contributor whose work is materially incorporated.
- Use a GitHub-recognized email (`<login@users.noreply.github.com>` or the contributor's verified commit email) so attribution is rendered correctly.
- Keep trailers on their own lines after a blank line at commit-message end; never encode them as escaped `\\n` text.
- In the PR body, list superseded PR links and briefly state what was incorporated from each.
- If no actual code/design was incorporated (only inspiration), do not use `Co-authored-by`; give credit in PR notes instead.

### 9.3 Superseded-PR PR Template (Recommended)

When superseding multiple PRs, use a consistent title/body structure to reduce reviewer ambiguity.

- Recommended title format: `feat(<scope>): unify and supersede #<pr_a>, #<pr_b> [and #<pr_n>]`
- If this is docs/chore/meta only, keep the same supersede suffix and use the appropriate conventional-commit type.
- In the PR body, include the following template (fill placeholders, remove non-applicable lines):

```md
## Supersedes
- #<pr_a> by @<author_a>
- #<pr_b> by @<author_b>
- #<pr_n> by @<author_n>

## Integrated Scope
- From #<pr_a>: <what was materially incorporated>
- From #<pr_b>: <what was materially incorporated>
- From #<pr_n>: <what was materially incorporated>

## Attribution
- Co-authored-by trailers added for materially incorporated contributors: Yes/No
- If No, explain why (for example: no direct code/design carry-over)

## Non-goals
- <explicitly list what was not carried over>

## Risk and Rollback
- Risk: <summary>
- Rollback: <revert commit/PR strategy>
```

### 9.4 Superseded-PR Commit Template (Recommended)

When a commit unifies or supersedes prior PR work, use a deterministic commit message layout so attribution is machine-parsed and reviewer-friendly.

- Keep one blank line between message sections, and exactly one blank line before trailer lines.
- Keep each trailer on its own line; do not wrap, indent, or encode as escaped `\n` text.
- Add one `Co-authored-by` trailer per materially incorporated contributor, using GitHub-recognized email.
- If no direct code/design is carried over, omit `Co-authored-by` and explain attribution in the PR body instead.

```text
feat(<scope>): unify and supersede #<pr_a>, #<pr_b> [and #<pr_n>]

<one-paragraph summary of integrated outcome>

Supersedes:
- #<pr_a> by @<author_a>
- #<pr_b> by @<author_b>
- #<pr_n> by @<author_n>

Integrated scope:
- <subsystem_or_feature_a>: from #<pr_x>
- <subsystem_or_feature_b>: from #<pr_y>

Co-authored-by: <Name A> <login_a@users.noreply.github.com>
Co-authored-by: <Name B> <login_b@users.noreply.github.com>
```

Reference docs:

- `CONTRIBUTING.md`
- `docs/one-click-bootstrap.md`
- `docs/configuration.md`
- `docs/providers.md`
- `docs/channels.md`
- `docs/tools.md`
- `docs/actions-source-policy.md`

## 10) Anti-Patterns (Do Not)

- Do not add heavy dependencies for minor convenience.
- Do not silently weaken security policy or access constraints.
- Do not add speculative config/feature flags “just in case”.
- Do not mix massive formatting-only changes with functional changes.
- Do not modify unrelated modules “while here”.
- Do not bypass failing checks without explicit explanation.
- Do not hide behavior-changing side effects in refactor commits.
- Do not include personal identity or sensitive information in test data, examples, docs, or commits.

## 11) Handoff Template (Agent -> Agent / Maintainer)

When handing off work, include:

1. What changed
2. What did not change
3. Validation run and results
4. Remaining risks / unknowns
5. Next recommended action

## 12) Vibe Coding Guardrails

When working in fast iterative mode:

- Keep each iteration reversible (small commits, clear rollback).
- Validate assumptions with code search before implementing.
- Prefer deterministic behavior over clever shortcuts.
- Do not “ship and hope” on security-sensitive paths.
- If uncertain, stop and ask (record the open question in the lane report); never leave a TODO, stub or hidden guess in code.
