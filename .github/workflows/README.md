# OpenPRX GitHub Actions Layout

GitHub Actions discovers runnable workflow definitions exclusively inside `.github/workflows/*.yml` and `.github/workflows/*.yaml` (nested workflow files are ignored by GitHub).

## Directory Structure

1. **Workflow entry definitions** live directly under `.github/workflows/`:
   - `ci-run.yml` — primary pull-request and `main` verification pipeline.
   - `sec-audit.yml` — `cargo-audit`, `cargo-deny`, and scheduled dynamic/UB checks.
   - `release.yml` — exact-SHA gated cross-platform release builder and publisher.
   - `test-rust-build.yml` — reusable Rust command runner workflow.
2. **Workflow helper scripts** live under `.github/workflows/scripts/`:
   - `ci_workflow_owner_approval.js` — enforces owner review on `.github/workflows/**` PR edits.
   - `lint_feedback.js` — posts or clears actionable lint failure comments on pull requests.
   - `release_gate.py` & `test_release_gate.py` — exact-SHA release publication gate and offline fixture suite (`release_gate_fixtures/`).
3. **Portable local & CI gates** shared with developer hosts live under `scripts/ci/`.
4. **Branch promotion reference**: see `.github/workflows/main-branch-flow.md`.
