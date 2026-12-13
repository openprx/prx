# Controlled Recursive Self-Improvement (RSI) Guide

OpenPRX supports controlled, measurable self-improvement across four layers while remaining unrestricted by default at `Full` autonomy:

- **L1 Parameter & Routing Calibration (`prx evolution calibrate`)**: Reads SQLite decision telemetry (`decision-engine.sqlite`), computes 95% Wilson/Normal Lower Confidence Bound (LCB) thresholds, and applies bounded `DecisionEngineConfig` updates via `ConfigTransactions`.
- **L2 Prompt & Skill Lifecycle Evolution (`prx skills lifecycle tick`)**: Clusters repeated task outcomes into `KnowledgePattern` records, generates deterministic 6-case `FrozenSuite` benchmarks (validation + holdout, `max_regressions = 0`), evaluates candidates, and promotes winning revisions.
- **L3 Executable Skill & Local MCP Synthesis (`prx skills lifecycle synthesize-executable`)**: Turns repeated uncovered `MissingSkill` patterns into audited SL11 executable skill bundles inside a bounded `xin/coord` worktree (`rsi_l3_worktree`) with independent real-runtime QA verification (`rsi-l3-synthesizer` != `rsi-l3-qa-verifier`). Supported `--kind` modes:
  - `script`: single POSIX `/bin/sh` tool bundle (`SKILL.md`, `SKILL.toml`, `scripts/<tool>.sh`).
  - `multi-file`: modular workflow bundle (`scripts/lib/common.sh`, primary `scripts/<tool>.sh`, verifier `scripts/helpers/<tool>_verify.sh`, and `references/schema.json`).
  - `mcp`: local stdio JSON-RPC 2.0 Python MCP server bundle (`mcp/server.py`, `mcp/manifest.json`, and launcher `scripts/<tool>_mcp.sh`), verified via `sh -n`, `python3 -m py_compile`, `--self-test`, and live piped JSON-RPC `initialize` / `tools/list` / `tools/call` probes.
- **S8 Controlled Source-Code PR Proposals (`prx evolution propose-code`)**: Stages dry-run-verified unified diff proposals (`proposal.json`, `candidate.patch`, `PR_DRAFT.md`) under `<workspace>/self/evolve/proposals/<proposal_id>/` without mutating the live repository or auto-merging. Any repository-relative file path may be targeted (L4 TCB path restrictions are intentionally disabled).

## Phase 1 Configuration Template: Shadow Observation Window

Use `mode = "shadow"` first to collect telemetry, inspect candidate revisions, and verify real-runtime QA without automatic promotion.

### `config.toml` (Shadow)

```toml
[autonomy]
level = "supervised"
workspace_only = true

[runtime]
kind = "native"
shell_env_allowlist = []
long_task_warn_secs = 900

[decision_engine]
enabled = true
mode = "both"
prompt_budget_tokens = 300
candidates = 5
timeout_ms = 1500
telemetry_cap = 5000
observe_queue = 128
latency_budget_ms = 500
token_ratio_limit = 0.35
max_candidates = 12

[router]
alpha = 0.0
beta = 0.40
gamma = 0.35
delta = 0.15
epsilon = 0.10
knn_min_records = 10
knn_k = 7

[self_system]
evolution_interval_hours = 6
evolution_config_path = "evolution_config.toml"
evolution_debug_raw = false
evolution_judge_timeout_secs = 180
evolution_model_max_tokens = 16384
evolution_model_max_micro_usd = 50000

[self_system.fitness]
auto_run = true
timezone = "UTC"
run_at = "00:10"
retention_days = 90
max_backfill_days = 7
min_samples = 20
min_coverage = 0.60

[skills_lifecycle]
enabled = true
mode = "shadow"
owner_scope = "replace-with-your-owner-scope"
storage_dir = "self/skill-lifecycle"
require_holdout = true
min_cases_floor = 3
max_concurrent_evaluations = 1
max_proposals_per_cycle = 1
max_edit_tokens = 300
max_edit_fraction = 0.20
allow_executable_proposals = false
```

### `evolution_config.toml` (Shadow)

```toml
[runtime]
mode = "shadow"
storage_dir = "self/evolution"
batch_size = 64

[runtime.retention]
hot_days = 30
warm_days = 90
cold_days = 180

[runtime.data_thresholds]
decision_log = 200
memory_access = 800
same_failure = 25

[gate]
min_improvement = 0.03
max_regression = -0.05
max_token_degradation = 0.10

[rollback]
max_versions = 10
circuit_breaker_threshold = 5
cooldown_after_rollback_hours = 24
```

## Phase 2 Configuration Template: Full Controlled Auto RSI

Keep `owner_scope` identical to Phase 1 when switching to `Full` autonomy and `mode = "auto"`.

### `config.toml` (Auto)

```toml
[autonomy]
level = "full"

[runtime]
kind = "native"
shell_env_allowlist = []
long_task_warn_secs = 900

[decision_engine]
enabled = true
mode = "both"
prompt_budget_tokens = 300
candidates = 5
timeout_ms = 1500
telemetry_cap = 10000
observe_queue = 256
latency_budget_ms = 500
token_ratio_limit = 0.35
max_candidates = 12

[router]
alpha = 0.0
beta = 0.40
gamma = 0.35
delta = 0.15
epsilon = 0.10
knn_min_records = 10
knn_k = 7

[self_system]
evolution_interval_hours = 6
evolution_config_path = "evolution_config.toml"
evolution_debug_raw = false
evolution_judge_timeout_secs = 180
evolution_model_max_tokens = 24576
evolution_model_max_micro_usd = 100000

[self_system.fitness]
auto_run = true
timezone = "UTC"
run_at = "00:10"
retention_days = 180
max_backfill_days = 7
min_samples = 20
min_coverage = 0.65

[skills_lifecycle]
enabled = true
mode = "auto"
owner_scope = "replace-with-your-owner-scope"
storage_dir = "self/skill-lifecycle"
require_holdout = true
min_cases_floor = 3
max_concurrent_evaluations = 2
max_proposals_per_cycle = 2
max_edit_tokens = 400
max_edit_fraction = 0.20
allow_executable_proposals = true
```

### `evolution_config.toml` (Auto)

```toml
[runtime]
mode = "auto"
storage_dir = "self/evolution"
batch_size = 64

[runtime.retention]
hot_days = 30
warm_days = 90
cold_days = 180

[runtime.data_thresholds]
decision_log = 200
memory_access = 800
same_failure = 20

[gate]
min_improvement = 0.03
max_regression = -0.03
max_token_degradation = 0.10

[rollback]
max_versions = 10
circuit_breaker_threshold = 3
cooldown_after_rollback_hours = 24
```

## CLI Operations Quick Reference

```bash
# L1: Preview or apply SQLite telemetry LCB calibration
prx evolution calibrate
prx evolution calibrate --apply

# L2: Inspect lifecycle status and advance one tick
prx skills lifecycle status
prx skills lifecycle tick

# L3: Synthesize executable bundles (script, multi-file, or local stdio MCP)
prx skills lifecycle synthesize-executable --kind script --publish
prx skills lifecycle synthesize-executable --kind multi-file --publish
prx skills lifecycle synthesize-executable --kind mcp --publish

# S8: Stage a dry-run-verified source-code PR proposal (model-drafted or via --patch-file)
prx evolution propose-code \
  --title "Improve retry backoff logging" \
  --hypothesis "Surface structured retry delay on transient provider 429s" \
  --target src/providers/reliable.rs \
  --repo-root .

# S8: Inspect staged proposals and PR drafts
prx evolution proposals --json
prx evolution show-proposal <proposal_id> --json

# Unified Lesson Layer: record, score, and preview injected prompt context
prx evolution lessons add --scope rust --trigger "editing production modules" --guidance "avoid unwrap() outside tests"
prx evolution lessons feedback <lesson_id>
prx evolution lessons list --json
prx evolution lessons context --tag rust

# Negative-Result Ledger: inspect or append rejected/failed hypotheses
prx evolution negatives list --json
prx evolution negatives add --domain s8 --subject src/lib.rs --hypothesis "stale hunk" --kind dry-run-failed --reason "hunk context mismatch"

# Offline Transcript Replay: evaluate candidates against recorded tool stubs (zero external side effects)
prx evolution replay --transcript ./fixture.json --candidate-transcript ./candidate.json --record-negative --json
prx evolution replay --transcript ./fixture.json --use-model --record-negative --json
prx evolution replays --json

# S8 Isolated-Worktree Dev Loop: multi-round patch -> real verify_cmd -> error feedback -> verified proposal
prx evolution --json s8-loop \
  --repo . \
  --title "Fix parser edge case" \
  --goal "Handle empty trailing token without error" \
  --verify-cmd "cargo test --locked --lib parser_edge_case" \
  --max-rounds 3 \
  --use-model

# Auto-Distillation: turn task/failure outcomes into redacted Unified Lessons & Negative-Result Ledger entries
prx evolution --json distill \
  --task "Normalize line endings in file_edit" \
  --failure "CRLF fixture mismatched LF template" \
  --resolution "Inspect EOL style before editing" \
  --domain coding \
  --tag rust

# Quantitative Holdout Benchmark Gate: run manifest cases in isolated workdirs and enforce non-regression
prx evolution --json benchmark-gate --suite ./bench/suite.json --baseline-report ./bench/baseline.json

# Evolution Autopilot Tick: scan recurring failures, run holdout benchmark gate, and optionally stage S8 proposals
prx evolution --json autopilot-tick
prx evolution --json autopilot-tick --repo . --suite ./bench/suite.json --max-rounds 3 --use-model
```
