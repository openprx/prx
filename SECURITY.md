# OpenPRX Security Policy & Disclosure Guide

## Supported Release Branches

| Release Line | Security Patch Status |
| :--- | :--- |
| `0.9.x` (`main` / latest release) | Actively supported |
| `<= 0.8.x` | End of support — upgrade to `0.9.6+` |

## Coordinated Vulnerability Disclosure

**Never file a public GitHub issue or pull request containing an undisclosed vulnerability.**

Report suspected security defects confidentially through either channel:

1. **GitHub Private Vulnerability Reporting**: [Open a private advisory on `openprx/prx`](https://github.com/openprx/prx/security/advisories/new)
2. **Security Operations Email**: `soc@sylvode.org`

### Helpful Report Contents

- Affected OpenPRX version or commit SHA, deployment topology (CLI, `prx daemon`, `prx gateway`, or Docker), and OS.
- Minimal, deterministic reproduction steps or proof-of-concept payload (with any live credentials scrubbed).
- Security boundary crossed (authentication, pairing, secret redaction, integrity MAC/attestation, child depth, or SSRF/path boundary) and practical blast radius.
- Proposed remediation direction, if already identified.

### Target Response Cadence

- **Initial receipt confirmation**: within 48 hours.
- **Technical triage & severity classification**: within 7 calendar days.
- **Patch & coordinated advisory publication**: targeted within 14 calendar days for critical/high findings.

## Supply-Chain & Advisory Enforcement

OpenPRX pins `Cargo.lock` across all CI and release builds (`--locked`) and enforces continuous advisory, license, ban, and registry verification via `.github/workflows/sec-audit.yml` (`cargo audit` + `cargo deny check advisories` + `cargo deny check bans licenses sources`) against `deny.toml`:

- OpenSSL (`openssl`, `openssl-sys`, `native-tls`) is banned workspace-wide in favor of `rustls` and `ring`.
- Unapproved Cargo registries and external Git dependencies are denied (`unknown-registry = "deny"`, `unknown-git = "deny"`).
- Any narrow transitive `RUSTSEC-*` exception in `deny.toml` carries an explicit scope rationale and tracking identifier; every new unreviewed advisory blocks release publication via `.github/workflows/scripts/release_gate.py`.

## Runtime Security & Autonomy Model

Detailed architectural boundaries live in [docs/security.md](docs/security.md) and [docs/compliance-controls.md](docs/compliance-controls.md).

### Effective Autonomy Modes (`[autonomy] level`)

- **`Full` (default)**: Unrestricted execution across the main agent, named agents, child sessions, cron jobs, Xin tasks, and skill scripts without interactive approval prompts.
- **`Supervised`**: Side-effecting tool invocations require an explicit, single-use operator approval grant before execution.
- **`ReadOnly`**: Side-effecting tools are rejected; passive inspection and read-only tools remain available.

### Always-On Boundary Controls

Regardless of autonomy mode, OpenPRX enforces:

1. **Caller authentication & pairing**: Bearer token verification, gateway pairing tokens, loopback `0600` capability files, and channel sender allowlists.
2. **Secret protection & redaction**: `ChaCha20-Poly1305` (`enc2:`) credential storage (`zeroize` on drop) and automatic redaction of credentials from logs, tool outputs, and API error payloads.
3. **Cryptographic integrity & child depth**: Session-worker HMAC/witness attestation and bounded sub-session spawn depth (`1`).
4. **Optional operator-configured bounds**: Identity-scope ACL rules (`[autonomy.scopes]`), optional `workspace_only` / forbidden-path confinement below `Full`, and optional daily spend caps (`autonomy.max_cost_per_day_cents`).
5. **Compliance data boundaries**: Hashed interaction acknowledgement keys, transaction-scoped multi-owner storage isolation, and operator-controlled regulatory export generation without automatic external submission.

## Container Hardening Posture

The production `release` target in `Dockerfile` adheres to least-privilege container practices:

| Hardening Dimension | OpenPRX Implementation |
| :--- | :--- |
| Unprivileged runtime UID/GID | Executes as `65534:65534` (`nonroot`) |
| Minimal attack surface | `gcr.io/distroless/cc-debian13:nonroot` (zero shell, zero package manager) |
| Immutable root filesystem | Compatible with `docker run --read-only` when `/prx-data` is mounted as a volume |

Verify locally built production images with:

~~~sh
docker build --target release -t openprx:verify .
docker inspect --format='{{.Config.User}}' openprx:verify
docker run --rm --read-only -v openprx_state:/prx-data openprx:verify status
~~~
