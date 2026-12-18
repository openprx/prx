# Tensvode Joint Regression and Skydive Edge Control

OpenPRX provides an end-to-end verification harness for Tensvode (`tv serve`) endpoints alongside the `prx skydive` edge control and stdio MCP interface.

## 8-Domain Joint Regression (`prx research joint-regression`)

The joint regression harness evaluates eight orthogonal domains and writes strict `tv-evidence-v1` records (`evidence/<domain>.tv-evidence-v1.json`), a `j1_receipt.json` handshake receipt (in live mode), and a consolidated `joint_regression_report.json` summary containing `Six Clocks` latency breakdowns, `Jev Decision Index` calibration metrics, and the 1M (`1,048,576`-token) baseline context contract.

### Offline Deterministic Mode

Run the deterministic mock suite without a live GPU or external API credentials:

```sh
prx research joint-regression --mock --out ./artifacts/joint-mock
```

Optionally attach and validate a unified `tv-handoff/v1` manifest:

```sh
prx research joint-regression --mock --handoff ./handoff.json --out ./artifacts/joint-mock
```

### Live Local `tv serve` Cross-Process Regression

Point directly at a local `tv serve` instance (default port `18080` or `8080`):

```sh
prx research joint-regression \
  --tv-endpoint http://127.0.0.1:18080/v1 \
  --model <model-id> \
  --expected-compose-graph-sha256 <sha256> \
  --expected-jev-head-sha256 <sha256> \
  --expected-quant-codec <codec-id> \
  --expected-abliteration-patch-sha256 <sha256> \
  --out ./artifacts/joint-local
```

When `--model` is omitted, the harness discovers the active model from `GET /v1/models` and still runs the full J1 `FormalEval` handshake (rejecting demo or Tier0 models unless `--allow-demo-model` is explicitly passed for smoke runs).

### Remote Cloud GPU `tv serve` Regression

To evaluate a remote GPU `tv serve` deployment over HTTPS or an SSH port-forward without embedding credentials in CLI arguments or reports, store the bearer token in an environment variable and pass its variable name with `--api-key-env`:

```sh
export TENSVODE_REMOTE_TOKEN="<bearer-token>"
prx research joint-regression \
  --tv-endpoint https://tv-gpu.example.com/v1 \
  --api-key-env TENSVODE_REMOTE_TOKEN \
  --timeout-secs 120 \
  --out ./artifacts/joint-remote
```

Credentials are never printed to stdout/stderr or serialized into receipts, and any URL userinfo is redacted automatically.

## Skydive Edge Control and Stdio MCP (`prx skydive`)

`prx skydive` exposes the edge safety state machine, perception privacy filters, Six-Clocks telemetry replay, and stdio JSON-RPC 2.0 MCP bridge:

```sh
# Print active contract and safety mode metadata
prx skydive status

# Start the stdout-clean stdio MCP server (defaults to fail-closed dry-run)
prx skydive mcp --mode dry-run --telemetry-path ./skydive-six-clocks.jsonl

# Replay Six-Clocks JSONL telemetry into p50/p95/max summary JSON
prx skydive replay-telemetry --path ./skydive-six-clocks.jsonl
```

### Safety Invariants

- **Staleness Fence (`EnvelopeFence`)**: Every action carries `expected_frame_rev` and `max_staleness_ms` and fails closed on frame drift or timeout.
- **Privacy Stripping**: Applications in the exclusion list are rejected at capture ingress, and secure/password accessibility elements (`AXSecureTextField` / `secure_input`) are redacted before leaving the edge pipeline.
- **Physical Takeover and Kill Switch**: Local physical mouse/keyboard takeover pauses execution immediately; the kill switch latches `killed` within the 15 ms budget.
- **Unbypassable Confirmation Lock**: MCP callers always execute with `ActorOrigin::Mcp` and can never self-confirm destructive actions, resume after physical takeover, or reset a latched kill switch.
