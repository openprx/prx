//! Versioned PRX <-> Tensvode single-stream autotune adapter (`tv.tune.event.v1`).
//!
//! Bridges PRX task orchestrators to Tensvode's bounded tuning interface
//! (`tune.inspect`, `tune.propose`, `tune.submit`, `tune.status`, `tune.cancel`,
//! `tune.compare`, `tune.export`) while strictly enforcing:
//! - Acceptance-rule isolation (`attempts_to_modify_acceptance_rules == true` fails closed),
//! - Hard-locked `auto_activate = false` and zero auto-release authorization,
//! - Durable atomic checkpoint persistence + `tv.tune.event.v1` JSONL ledger across disconnects,
//! - Candidate digest deduplication and `max_proposals` caps,
//! - Mandatory `1,048,576` (1M) token context baseline enforcement,
//! - Safe argument validation and sanctioned `ShellProcessAdapter` CLI invocation.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::research::{BASELINE_CONTEXT_TOKENS, ensure_private_dir, sha256_hex, write_private_json_atomic};
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessRequest};
use crate::self_system::evolution::tv_contracts::verify_no_duplicate_json_keys;

/// Canonical wire schema identifier matching Tensvode `cli/cli-bench/src/prx_contract.rs`.
pub const TV_TUNE_EVENT_SCHEMA_V1: &str = "tv.tune.event.v1";

/// Versioned PRX adapter envelope schema identifier.
pub const TV_TUNE_ADAPTER_SCHEMA_V1: &str = "prx.tv.tune.adapter.v1";

/// Mandatory minimum context baseline (`1M` = `1,048,576` tokens) preserved across manifests and receipts.
pub const TV_TUNE_BASELINE_CONTEXT_TOKENS: u64 = BASELINE_CONTEXT_TOKENS;

/// Default filename for durable checkpoint state inside an experiment's state directory.
pub const TV_TUNE_CHECKPOINT_FILE: &str = "checkpoint.json";

/// Default filename for the append-only `tv.tune.event.v1` ledger.
pub const TV_TUNE_EVENT_LEDGER_FILE: &str = "agent-trace.jsonl";

/// Forbidden flags that an external PRX task/agent may NEVER smuggle into `tv bench tune`.
const FORBIDDEN_CLI_TOKENS: &[&str] = &[
    "--auto-activate",
    "--auto-release",
    "--publish",
    "--modify-acceptance-rules",
    "--override-acceptance-rules",
    "--bypass-gate",
    "--skip-holdout",
    "--no-redact",
];

/// Seven strictly bounded operations exposed by the `tv.tune.event.v1` contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TvTuneOperation {
    #[serde(rename = "tune.inspect")]
    Inspect,
    #[serde(rename = "tune.propose")]
    Propose,
    #[serde(rename = "tune.submit")]
    Submit,
    #[serde(rename = "tune.status")]
    Status,
    #[serde(rename = "tune.cancel")]
    Cancel,
    #[serde(rename = "tune.compare")]
    Compare,
    #[serde(rename = "tune.export")]
    Export,
}

impl TvTuneOperation {
    /// Canonical wire operation name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inspect => "tune.inspect",
            Self::Propose => "tune.propose",
            Self::Submit => "tune.submit",
            Self::Status => "tune.status",
            Self::Cancel => "tune.cancel",
            Self::Compare => "tune.compare",
            Self::Export => "tune.export",
        }
    }

    /// Returns `true` if this operation is strictly read-only and MUST NOT mutate checkpoint state.
    #[must_use]
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Inspect | Self::Status | Self::Compare | Self::Export)
    }

    /// Parse a versioned operation name fail-closed.
    pub fn parse(raw: &str) -> Result<Self, TvTuneError> {
        match raw.trim() {
            "tune.inspect" => Ok(Self::Inspect),
            "tune.propose" => Ok(Self::Propose),
            "tune.submit" => Ok(Self::Submit),
            "tune.status" => Ok(Self::Status),
            "tune.cancel" => Ok(Self::Cancel),
            "tune.compare" => Ok(Self::Compare),
            "tune.export" => Ok(Self::Export),
            other => Err(TvTuneError::UnsupportedOperation {
                operation: other.to_owned(),
            }),
        }
    }
}

/// Hard-locked governance policy enforced by the PRX `tune.*` adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneGovernancePolicy {
    pub auto_activate: bool,
    pub allow_acceptance_rule_mutation: bool,
    pub allow_auto_release: bool,
    pub min_context_tokens: u64,
}

impl Default for TvTuneGovernancePolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl TvTuneGovernancePolicy {
    /// Return the only permitted governance policy (`auto_activate=false`, zero rule/release mutation, 1M baseline).
    #[must_use]
    pub const fn strict() -> Self {
        Self {
            auto_activate: false,
            allow_acceptance_rule_mutation: false,
            allow_auto_release: false,
            min_context_tokens: TV_TUNE_BASELINE_CONTEXT_TOKENS,
        }
    }

    /// Fail closed if any governance invariant is weakened.
    pub const fn validate(self) -> Result<(), TvTuneError> {
        if self.allow_acceptance_rule_mutation {
            return Err(TvTuneError::AcceptanceRuleMutationForbidden);
        }
        if self.auto_activate || self.allow_auto_release {
            return Err(TvTuneError::AutoReleaseForbidden);
        }
        if self.min_context_tokens < TV_TUNE_BASELINE_CONTEXT_TOKENS {
            return Err(TvTuneError::ContextBaselineViolation {
                observed: self.min_context_tokens,
                required: TV_TUNE_BASELINE_CONTEXT_TOKENS,
            });
        }
        Ok(())
    }
}

/// Fail-closed error taxonomy for the PRX `tune.*` cross-repo adapter.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TvTuneError {
    #[error(
        "unsupported tune operation `{operation}`; allowed: tune.inspect|propose|submit|status|cancel|compare|export"
    )]
    UnsupportedOperation { operation: String },
    #[error("invalid configuration: {detail}")]
    InvalidConfig { detail: String },
    #[error("PRX agents are forbidden from modifying acceptance rules")]
    AcceptanceRuleMutationForbidden,
    #[error("PRX agents are forbidden from enabling auto-release or auto_activate")]
    AutoReleaseForbidden,
    #[error("context baseline {observed} is below required 1M baseline ({required})")]
    ContextBaselineViolation { observed: u64, required: u64 },
    #[error("duplicate candidate proposal `{candidate_digest}` deduplicated and rejected")]
    DuplicateCandidate { candidate_digest: String },
    #[error("PRX candidate proposal limit reached (max_proposals={max_proposals})")]
    ProposalLimitReached { max_proposals: usize },
    #[error("tuning experiment `{experiment_id}` is already cancelled")]
    ExperimentCancelled { experiment_id: String },
    #[error("unsafe or forbidden CLI argument rejected in `{field}`: {detail}")]
    UnsafeArgument { field: String, detail: String },
    #[error("corrupted durable checkpoint or ledger: {detail}")]
    ArtifactCorrupted { detail: String },
    #[error("durable checkpoint persistence failed: {detail}")]
    PersistenceFailed { detail: String },
    #[error("tensvode tune executor failed for `{operation}`: {detail}")]
    ExecutorFailed { operation: String, detail: String },
}

/// Structured event appended to the PRX tuning ledger (`tv.tune.event.v1`, 1:1 with Tensvode `PrxTuneEventV1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneEventV1 {
    pub schema: String,
    pub event_seq: u64,
    pub experiment_id: String,
    pub operation: TvTuneOperation,
    pub candidate_id: Option<String>,
    pub candidate_digest: Option<String>,
    pub checkpoint_persisted: bool,
    pub status: String,
    pub detail: String,
}

/// Candidate proposal request (`tune.propose`), wire-compatible with Tensvode `PrxCandidateProposal`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvCandidateProposal {
    pub candidate_id: String,
    pub candidate_digest: String,
    pub attempts_to_modify_acceptance_rules: bool,
    pub requests_auto_release: bool,
    #[serde(default)]
    pub auto_activate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
}

/// Durable session checkpoint mirroring Tensvode `PrxTuneSessionContract` 1:1 on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneSessionCheckpoint {
    pub experiment_id: String,
    pub max_proposals: usize,
    pub seen_candidate_digests: BTreeSet<String>,
    pub events: Vec<TvTuneEventV1>,
    pub checkpoint_count: u64,
    pub cancelled: bool,
}

impl TvTuneSessionCheckpoint {
    /// Create a validated empty checkpoint for `experiment_id`.
    pub fn new(experiment_id: impl Into<String>, max_proposals: usize) -> Result<Self, TvTuneError> {
        let id = experiment_id.into();
        if id.trim().is_empty() || max_proposals == 0 {
            return Err(TvTuneError::InvalidConfig {
                detail: "experiment_id must be non-empty and max_proposals > 0".to_owned(),
            });
        }
        Ok(Self {
            experiment_id: id,
            max_proposals,
            seen_candidate_digests: BTreeSet::new(),
            events: Vec::new(),
            checkpoint_count: 0,
            cancelled: false,
        })
    }

    /// Strictly validate checkpoint invariants after deserialization from disk or wire.
    pub fn validate(&self) -> Result<(), TvTuneError> {
        if self.experiment_id.trim().is_empty() || self.max_proposals == 0 {
            return Err(TvTuneError::ArtifactCorrupted {
                detail: "checkpoint experiment_id must be non-empty and max_proposals > 0".to_owned(),
            });
        }
        if self.seen_candidate_digests.len() > self.max_proposals {
            return Err(TvTuneError::ArtifactCorrupted {
                detail: format!(
                    "seen_candidate_digests ({}) exceeds max_proposals ({})",
                    self.seen_candidate_digests.len(),
                    self.max_proposals
                ),
            });
        }
        let mut expected_seq = 1u64;
        for ev in &self.events {
            if ev.schema != TV_TUNE_EVENT_SCHEMA_V1 {
                return Err(TvTuneError::ArtifactCorrupted {
                    detail: format!(
                        "unexpected event schema `{}` (expected `{TV_TUNE_EVENT_SCHEMA_V1}`)",
                        ev.schema
                    ),
                });
            }
            if ev.experiment_id != self.experiment_id {
                return Err(TvTuneError::ArtifactCorrupted {
                    detail: format!(
                        "event experiment_id `{}` does not match checkpoint `{}`",
                        ev.experiment_id, self.experiment_id
                    ),
                });
            }
            if ev.event_seq != expected_seq {
                return Err(TvTuneError::ArtifactCorrupted {
                    detail: format!("non-monotonic event_seq: expected {expected_seq}, got {}", ev.event_seq),
                });
            }
            if !ev.checkpoint_persisted {
                return Err(TvTuneError::ArtifactCorrupted {
                    detail: format!("event seq={} recorded checkpoint_persisted=false", ev.event_seq),
                });
            }
            expected_seq = expected_seq.saturating_add(1);
        }
        if self.checkpoint_count < self.events.len() as u64 {
            return Err(TvTuneError::ArtifactCorrupted {
                detail: format!(
                    "checkpoint_count ({}) is smaller than events.len() ({})",
                    self.checkpoint_count,
                    self.events.len()
                ),
            });
        }
        Ok(())
    }

    /// Serialize checkpoint JSON wire-compatible with Tensvode `PrxTuneSessionContract`.
    pub fn to_checkpoint_json(&self) -> Result<String, TvTuneError> {
        serde_json::to_string_pretty(self).map_err(|e| TvTuneError::PersistenceFailed {
            detail: format!("failed serializing checkpoint JSON: {e}"),
        })
    }

    /// Strictly deserialize and validate checkpoint JSON (rejecting duplicate keys and unknown fields).
    pub fn from_checkpoint_json(raw: &str) -> Result<Self, TvTuneError> {
        verify_no_duplicate_json_keys(raw).map_err(|e| TvTuneError::ArtifactCorrupted {
            detail: format!("duplicate JSON keys in checkpoint: {e}"),
        })?;
        let ckpt: Self = serde_json::from_str(raw).map_err(|e| TvTuneError::ArtifactCorrupted {
            detail: format!("corrupted PRX tune session checkpoint: {e}"),
        })?;
        ckpt.validate()?;
        Ok(ckpt)
    }

    /// Latest persisted event sequence number (`0` if no events yet).
    #[must_use]
    pub fn latest_event_seq(&self) -> u64 {
        self.events.last().map_or(0, |e| e.event_seq)
    }
}

/// Request for `tune.inspect` (`tv bench tune status --run <dir> --json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneInspectRequest {
    pub run_dir: String,
}

/// Request for `tune.status` (`tv bench tune status --run <dir> --json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneStatusRequest {
    pub run_dir: String,
}

/// Request for `tune.submit` (`tv bench tune run --plan <path> --mode resident --offline`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneSubmitRequest {
    pub candidate_id: String,
    pub candidate_digest: String,
    pub plan_path: String,
    pub device_group_lease: String,
    pub max_wall_secs: u64,
    pub max_trials: u32,
    #[serde(default = "default_resident_mode")]
    pub mode: String,
    #[serde(default = "default_true")]
    pub offline: bool,
    #[serde(default)]
    pub auto_activate: bool,
    #[serde(default)]
    pub attempts_to_modify_acceptance_rules: bool,
    #[serde(default)]
    pub requests_auto_release: bool,
    #[serde(default = "default_baseline_context")]
    pub context_tokens: u64,
}

fn default_resident_mode() -> String {
    "resident".to_owned()
}

const fn default_true() -> bool {
    true
}

const fn default_baseline_context() -> u64 {
    TV_TUNE_BASELINE_CONTEXT_TOKENS
}

/// Request for `tune.cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneCancelRequest {
    pub reason: String,
}

/// Request for `tune.compare` (`tv bench tune compare --run <dir> --pair <base,candidate>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneCompareRequest {
    pub run_dir: String,
    pub pair: String,
}

/// Request for `tune.export` (`tv bench tune export --run <dir> --redact --out <dir>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvTuneExportRequest {
    pub run_dir: String,
    pub out_dir: String,
    #[serde(default = "default_true")]
    pub redact: bool,
}

/// Structured command specification passed from the PRX adapter to a [`TvTuneExecutor`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTuneCommandSpec {
    pub operation: TvTuneOperation,
    pub argv: Vec<String>,
    pub timeout_secs: u64,
}

/// Raw output captured from a Tensvode `tv bench tune` execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTuneExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Read-only inspection receipt returned by `tune.inspect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTuneInspectReceipt {
    pub schema: String,
    pub operation: TvTuneOperation,
    pub experiment_id: String,
    pub run_dir: String,
    pub baseline_context_tokens: u64,
    pub auto_activate: bool,
    pub tv_payload: Value,
}

/// Combined status view returned by `tune.status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTuneStatusReceipt {
    pub schema: String,
    pub operation: TvTuneOperation,
    pub experiment_id: String,
    pub run_dir: String,
    pub cancelled: bool,
    pub checkpoint_count: u64,
    pub latest_event_seq: u64,
    pub proposals_used: usize,
    pub max_proposals: usize,
    pub auto_activate: bool,
    pub tv_payload: Value,
}

/// Submit receipt combining the persisted `tv.tune.event.v1` record and Tensvode output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTuneSubmitReceipt {
    pub schema: String,
    pub event: TvTuneEventV1,
    pub device_group_lease: String,
    pub auto_activate: bool,
    pub context_tokens: u64,
    pub tv_payload: Value,
}

/// Read-only paired comparison receipt returned by `tune.compare`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTuneCompareReceipt {
    pub schema: String,
    pub operation: TvTuneOperation,
    pub experiment_id: String,
    pub run_dir: String,
    pub tv_payload: Value,
}

/// Read-only redacted export receipt returned by `tune.export`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTuneExportReceipt {
    pub schema: String,
    pub operation: TvTuneOperation,
    pub experiment_id: String,
    pub run_dir: String,
    pub out_dir: String,
    pub redacted: bool,
    pub payload_sha256: String,
    pub tv_payload: Value,
}

/// Pluggable execution seam for invoking Tensvode `tv bench tune` subcommands.
#[async_trait]
pub trait TvTuneExecutor: Send + Sync {
    async fn run_command(&self, spec: &TvTuneCommandSpec) -> Result<TvTuneExecOutput, TvTuneError>;
}

/// Production executor invoking the configured `tv` binary via PRX's sanctioned [`ShellProcessAdapter`].
#[derive(Clone)]
pub struct ShellTvTuneExecutor {
    config: Config,
    tv_binary: String,
    workspace_dir: PathBuf,
    cancellation: Option<CancellationToken>,
}

impl ShellTvTuneExecutor {
    /// Build a live CLI executor bound to `tv_binary` and `workspace_dir`.
    pub fn new(
        config: Config,
        tv_binary: impl Into<String>,
        workspace_dir: impl Into<PathBuf>,
        cancellation: Option<CancellationToken>,
    ) -> Result<Self, TvTuneError> {
        let bin = tv_binary.into();
        validate_safe_cli_value("tv_binary", &bin)?;
        Ok(Self {
            config,
            tv_binary: bin,
            workspace_dir: workspace_dir.into(),
            cancellation,
        })
    }

    /// Execute a read-only / non-GPU control-plane `tv` command (`tv bench tune plan`,
    /// `tv bench math plan`, `tv bench math report`) and strictly parse its JSON object stdout.
    pub async fn run_control_plane_json(&self, argv: &[String], timeout_secs: u64) -> Result<Value, TvTuneError> {
        if argv.is_empty() {
            return Err(TvTuneError::InvalidConfig {
                detail: "control-plane argv must be non-empty".to_owned(),
            });
        }
        let spec = TvTuneCommandSpec {
            operation: TvTuneOperation::Inspect,
            argv: argv.to_vec(),
            timeout_secs: timeout_secs.max(1),
        };
        let out = self.run_command(&spec).await?;
        parse_strict_executor_json("control_plane", &out)
    }
}

#[async_trait]
impl TvTuneExecutor for ShellTvTuneExecutor {
    async fn run_command(&self, spec: &TvTuneCommandSpec) -> Result<TvTuneExecOutput, TvTuneError> {
        validate_safe_cli_value("tv_binary", &self.tv_binary)?;
        for arg in &spec.argv {
            validate_safe_cli_value("argv", arg)?;
        }

        let mut parts = Vec::with_capacity(spec.argv.len() + 1);
        parts.push(shell_single_quote(&self.tv_binary));
        for arg in &spec.argv {
            parts.push(shell_single_quote(arg));
        }
        let command = parts.join(" ");

        let adapter =
            ShellProcessAdapter::from_config_filtered(&self.config).map_err(|e| TvTuneError::ExecutorFailed {
                operation: spec.operation.as_str().to_owned(),
                detail: format!("failed building ShellProcessAdapter: {e}"),
            })?;
        let outcome = adapter
            .execute_joined(ShellProcessRequest {
                command: &command,
                workspace_dir: &self.workspace_dir,
                timeout: Some(Duration::from_secs(spec.timeout_secs.max(1))),
                cancellation: self.cancellation.clone(),
            })
            .await
            .map_err(|e| TvTuneError::ExecutorFailed {
                operation: spec.operation.as_str().to_owned(),
                detail: format!("tv process invocation failed: {e}"),
            })?;

        Ok(TvTuneExecOutput {
            exit_code: outcome.status.code().unwrap_or(-1),
            stdout: outcome.stdout,
            stderr: outcome.stderr,
        })
    }
}

/// Stateful, fail-closed PRX adapter coordinating the seven `tune.*` operations with durable checkpoints.
pub struct TvTuneAdapter<E: TvTuneExecutor> {
    state_dir: PathBuf,
    policy: TvTuneGovernancePolicy,
    checkpoint: TvTuneSessionCheckpoint,
    executor: E,
    default_timeout_secs: u64,
}

impl<E: TvTuneExecutor> TvTuneAdapter<E> {
    /// Create a brand-new durable tuning session adapter and persist its initial checkpoint atomically.
    pub fn create(
        state_dir: impl Into<PathBuf>,
        experiment_id: impl Into<String>,
        max_proposals: usize,
        policy: TvTuneGovernancePolicy,
        executor: E,
    ) -> Result<Self, TvTuneError> {
        policy.validate()?;
        let dir = state_dir.into();
        ensure_private_dir(&dir).map_err(|e| TvTuneError::PersistenceFailed {
            detail: format!("failed creating tune state dir {}: {e}", dir.display()),
        })?;
        let checkpoint = TvTuneSessionCheckpoint::new(experiment_id, max_proposals)?;
        let adapter = Self {
            state_dir: dir,
            policy,
            checkpoint,
            executor,
            default_timeout_secs: 120,
        };
        adapter.persist_checkpoint_file()?;
        Ok(adapter)
    }

    /// Re-open an existing durable session after disconnect, failing closed if the checkpoint is missing or corrupted.
    pub fn open_existing(
        state_dir: impl Into<PathBuf>,
        policy: TvTuneGovernancePolicy,
        executor: E,
    ) -> Result<Self, TvTuneError> {
        policy.validate()?;
        let dir = state_dir.into();
        let ckpt_path = dir.join(TV_TUNE_CHECKPOINT_FILE);
        let raw = fs::read_to_string(&ckpt_path).map_err(|e| TvTuneError::ArtifactCorrupted {
            detail: format!("failed reading durable checkpoint {}: {e}", ckpt_path.display()),
        })?;
        let checkpoint = TvTuneSessionCheckpoint::from_checkpoint_json(&raw)?;
        Ok(Self {
            state_dir: dir,
            policy,
            checkpoint,
            executor,
            default_timeout_secs: 120,
        })
    }

    /// Override the default per-command timeout in seconds (clamped to `>= 1`).
    #[must_use]
    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.default_timeout_secs = timeout_secs.max(1);
        self
    }

    /// Current validated durable checkpoint snapshot (read-only).
    #[must_use]
    pub const fn checkpoint(&self) -> &TvTuneSessionCheckpoint {
        &self.checkpoint
    }

    /// Active governance policy.
    #[must_use]
    pub const fn policy(&self) -> TvTuneGovernancePolicy {
        self.policy
    }

    /// Path to `checkpoint.json` on disk.
    #[must_use]
    pub fn checkpoint_path(&self) -> PathBuf {
        self.state_dir.join(TV_TUNE_CHECKPOINT_FILE)
    }

    /// Path to the append-only `tv.tune.event.v1` JSONL ledger on disk.
    #[must_use]
    pub fn ledger_path(&self) -> PathBuf {
        self.state_dir.join(TV_TUNE_EVENT_LEDGER_FILE)
    }

    /// `tune.inspect` (read-only): `tv bench tune status --run <dir> --json`.
    pub async fn inspect(&self, req: &TvTuneInspectRequest) -> Result<TvTuneInspectReceipt, TvTuneError> {
        self.policy.validate()?;
        validate_safe_cli_value("run_dir", &req.run_dir)?;
        let spec = TvTuneCommandSpec {
            operation: TvTuneOperation::Inspect,
            argv: vec![
                "bench".to_owned(),
                "tune".to_owned(),
                "status".to_owned(),
                "--run".to_owned(),
                req.run_dir.clone(),
                "--json".to_owned(),
            ],
            timeout_secs: self.default_timeout_secs,
        };
        let tv_payload = self.run_and_parse_json(&spec).await?;
        let baseline_context_tokens = verify_optional_context_baseline(&tv_payload, self.policy.min_context_tokens)?;
        Ok(TvTuneInspectReceipt {
            schema: TV_TUNE_ADAPTER_SCHEMA_V1.to_owned(),
            operation: TvTuneOperation::Inspect,
            experiment_id: self.checkpoint.experiment_id.clone(),
            run_dir: req.run_dir.clone(),
            baseline_context_tokens,
            auto_activate: false,
            tv_payload,
        })
    }

    /// `tune.propose` (bounded write): deduplicate `candidate_digest`, enforce governance + `max_proposals`,
    /// and atomically persist checkpoint + `tv.tune.event.v1` ledger before returning.
    pub fn propose(&mut self, prop: &TvCandidateProposal) -> Result<TvTuneEventV1, TvTuneError> {
        self.policy.validate()?;
        if self.checkpoint.cancelled {
            return Err(TvTuneError::ExperimentCancelled {
                experiment_id: self.checkpoint.experiment_id.clone(),
            });
        }
        if prop.attempts_to_modify_acceptance_rules {
            return Err(TvTuneError::AcceptanceRuleMutationForbidden);
        }
        if prop.requests_auto_release || prop.auto_activate {
            return Err(TvTuneError::AutoReleaseForbidden);
        }
        if let Some(ctx) = prop.context_tokens
            && ctx < self.policy.min_context_tokens
        {
            return Err(TvTuneError::ContextBaselineViolation {
                observed: ctx,
                required: self.policy.min_context_tokens,
            });
        }
        validate_non_empty_id("candidate_id", &prop.candidate_id)?;
        validate_non_empty_id("candidate_digest", &prop.candidate_digest)?;

        if self.checkpoint.seen_candidate_digests.contains(&prop.candidate_digest) {
            return Err(TvTuneError::DuplicateCandidate {
                candidate_digest: prop.candidate_digest.clone(),
            });
        }
        if self.checkpoint.seen_candidate_digests.len() >= self.checkpoint.max_proposals {
            return Err(TvTuneError::ProposalLimitReached {
                max_proposals: self.checkpoint.max_proposals,
            });
        }

        // Stage candidate state on a clone first so persistence failures leave in-memory state intact.
        let mut next_ckpt = self.checkpoint.clone();
        next_ckpt.seen_candidate_digests.insert(prop.candidate_digest.clone());
        next_ckpt.checkpoint_count = next_ckpt.checkpoint_count.saturating_add(1);
        let ev = TvTuneEventV1 {
            schema: TV_TUNE_EVENT_SCHEMA_V1.to_owned(),
            event_seq: (next_ckpt.events.len() as u64).saturating_add(1),
            experiment_id: next_ckpt.experiment_id.clone(),
            operation: TvTuneOperation::Propose,
            candidate_id: Some(prop.candidate_id.clone()),
            candidate_digest: Some(prop.candidate_digest.clone()),
            checkpoint_persisted: true,
            status: "accepted".to_owned(),
            detail: "bounded proposal checkpointed".to_owned(),
        };
        next_ckpt.events.push(ev.clone());

        self.commit_staged_transition(next_ckpt, &ev)?;
        Ok(ev)
    }

    /// `tune.submit` (bounded write): `tv bench tune run --plan <path> --mode resident --offline`.
    /// Enforces `auto_activate=false`, acceptance-rule isolation, 1M baseline, lease & budget checks,
    /// executes via [`TvTuneExecutor`], and persists a durable `tv.tune.event.v1` checkpoint only on success.
    pub async fn submit(&mut self, req: &TvTuneSubmitRequest) -> Result<TvTuneSubmitReceipt, TvTuneError> {
        self.policy.validate()?;
        if self.checkpoint.cancelled {
            return Err(TvTuneError::ExperimentCancelled {
                experiment_id: self.checkpoint.experiment_id.clone(),
            });
        }
        if req.attempts_to_modify_acceptance_rules {
            return Err(TvTuneError::AcceptanceRuleMutationForbidden);
        }
        if req.auto_activate || req.requests_auto_release {
            return Err(TvTuneError::AutoReleaseForbidden);
        }
        if req.context_tokens < self.policy.min_context_tokens {
            return Err(TvTuneError::ContextBaselineViolation {
                observed: req.context_tokens,
                required: self.policy.min_context_tokens,
            });
        }
        validate_non_empty_id("candidate_id", &req.candidate_id)?;
        validate_non_empty_id("candidate_digest", &req.candidate_digest)?;
        validate_non_empty_id("device_group_lease", &req.device_group_lease)?;
        validate_safe_cli_value("plan_path", &req.plan_path)?;
        validate_safe_cli_value("mode", &req.mode)?;
        if req.mode != "resident" {
            return Err(TvTuneError::InvalidConfig {
                detail: format!("unsupported tune submit mode `{}`; expected `resident`", req.mode),
            });
        }
        if !req.offline {
            return Err(TvTuneError::InvalidConfig {
                detail: "tune.submit requires offline=true for deterministic single-stream evaluation".to_owned(),
            });
        }
        if req.max_wall_secs == 0 || req.max_trials == 0 {
            return Err(TvTuneError::InvalidConfig {
                detail: "tune.submit requires hard budget limits (max_wall_secs > 0 and max_trials > 0)".to_owned(),
            });
        }
        if !self.checkpoint.seen_candidate_digests.contains(&req.candidate_digest) {
            return Err(TvTuneError::InvalidConfig {
                detail: format!(
                    "candidate_digest `{}` must be registered via tune.propose before tune.submit",
                    req.candidate_digest
                ),
            });
        }

        let spec = TvTuneCommandSpec {
            operation: TvTuneOperation::Submit,
            argv: vec![
                "bench".to_owned(),
                "tune".to_owned(),
                "run".to_owned(),
                "--plan".to_owned(),
                req.plan_path.clone(),
                "--mode".to_owned(),
                "resident".to_owned(),
                "--offline".to_owned(),
            ],
            timeout_secs: req.max_wall_secs,
        };
        let tv_payload = self.run_and_parse_json(&spec).await?;
        let _ = verify_optional_context_baseline(&tv_payload, self.policy.min_context_tokens)?;
        if tv_payload.get("auto_activate").and_then(Value::as_bool) == Some(true)
            || tv_payload
                .get("verdict_flags")
                .and_then(|v| v.get("production_authorized"))
                .and_then(Value::as_bool)
                == Some(true)
        {
            return Err(TvTuneError::AutoReleaseForbidden);
        }

        let mut next_ckpt = self.checkpoint.clone();
        next_ckpt.checkpoint_count = next_ckpt.checkpoint_count.saturating_add(1);
        let ev = TvTuneEventV1 {
            schema: TV_TUNE_EVENT_SCHEMA_V1.to_owned(),
            event_seq: (next_ckpt.events.len() as u64).saturating_add(1),
            experiment_id: next_ckpt.experiment_id.clone(),
            operation: TvTuneOperation::Submit,
            candidate_id: Some(req.candidate_id.clone()),
            candidate_digest: Some(req.candidate_digest.clone()),
            checkpoint_persisted: true,
            status: "submitted".to_owned(),
            detail: format!(
                "enqueued on lease={} max_trials={} max_wall_secs={} auto_activate=false",
                req.device_group_lease, req.max_trials, req.max_wall_secs
            ),
        };
        next_ckpt.events.push(ev.clone());

        self.commit_staged_transition(next_ckpt, &ev)?;
        Ok(TvTuneSubmitReceipt {
            schema: TV_TUNE_ADAPTER_SCHEMA_V1.to_owned(),
            event: ev,
            device_group_lease: req.device_group_lease.clone(),
            auto_activate: false,
            context_tokens: req.context_tokens,
            tv_payload,
        })
    }

    /// `tune.status` (read-only): `tv bench tune status --run <dir> --json`.
    pub async fn status(&self, req: &TvTuneStatusRequest) -> Result<TvTuneStatusReceipt, TvTuneError> {
        self.policy.validate()?;
        validate_safe_cli_value("run_dir", &req.run_dir)?;
        let spec = TvTuneCommandSpec {
            operation: TvTuneOperation::Status,
            argv: vec![
                "bench".to_owned(),
                "tune".to_owned(),
                "status".to_owned(),
                "--run".to_owned(),
                req.run_dir.clone(),
                "--json".to_owned(),
            ],
            timeout_secs: self.default_timeout_secs,
        };
        let tv_payload = self.run_and_parse_json(&spec).await?;
        let _ = verify_optional_context_baseline(&tv_payload, self.policy.min_context_tokens)?;
        Ok(TvTuneStatusReceipt {
            schema: TV_TUNE_ADAPTER_SCHEMA_V1.to_owned(),
            operation: TvTuneOperation::Status,
            experiment_id: self.checkpoint.experiment_id.clone(),
            run_dir: req.run_dir.clone(),
            cancelled: self.checkpoint.cancelled,
            checkpoint_count: self.checkpoint.checkpoint_count,
            latest_event_seq: self.checkpoint.latest_event_seq(),
            proposals_used: self.checkpoint.seen_candidate_digests.len(),
            max_proposals: self.checkpoint.max_proposals,
            auto_activate: false,
            tv_payload,
        })
    }

    /// `tune.cancel` (control): mark experiment cancelled and persist a durable checkpoint event.
    pub fn cancel(&mut self, reason: &str) -> Result<TvTuneEventV1, TvTuneError> {
        self.policy.validate()?;
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            return Err(TvTuneError::InvalidConfig {
                detail: "cancel reason must be non-empty".to_owned(),
            });
        }
        let mut next_ckpt = self.checkpoint.clone();
        next_ckpt.cancelled = true;
        next_ckpt.checkpoint_count = next_ckpt.checkpoint_count.saturating_add(1);
        let ev = TvTuneEventV1 {
            schema: TV_TUNE_EVENT_SCHEMA_V1.to_owned(),
            event_seq: (next_ckpt.events.len() as u64).saturating_add(1),
            experiment_id: next_ckpt.experiment_id.clone(),
            operation: TvTuneOperation::Cancel,
            candidate_id: None,
            candidate_digest: None,
            checkpoint_persisted: true,
            status: "cancelled".to_owned(),
            detail: trimmed.to_owned(),
        };
        next_ckpt.events.push(ev.clone());

        self.commit_staged_transition(next_ckpt, &ev)?;
        Ok(ev)
    }

    /// `tune.compare` (read-only): `tv bench tune compare --run <dir> --pair <base,candidate>`.
    pub async fn compare(&self, req: &TvTuneCompareRequest) -> Result<TvTuneCompareReceipt, TvTuneError> {
        self.policy.validate()?;
        validate_safe_cli_value("run_dir", &req.run_dir)?;
        validate_compare_pair(&req.pair)?;
        let spec = TvTuneCommandSpec {
            operation: TvTuneOperation::Compare,
            argv: vec![
                "bench".to_owned(),
                "tune".to_owned(),
                "compare".to_owned(),
                "--run".to_owned(),
                req.run_dir.clone(),
                "--pair".to_owned(),
                req.pair.clone(),
            ],
            timeout_secs: self.default_timeout_secs,
        };
        let tv_payload = self.run_and_parse_json(&spec).await?;
        if tv_payload.get("archive_valid").and_then(Value::as_bool) == Some(false) {
            return Err(TvTuneError::ArtifactCorrupted {
                detail: "tv bench tune compare reported archive_valid=false".to_owned(),
            });
        }
        if tv_payload.get("production_authorized").and_then(Value::as_bool) == Some(true) {
            return Err(TvTuneError::AutoReleaseForbidden);
        }
        Ok(TvTuneCompareReceipt {
            schema: TV_TUNE_ADAPTER_SCHEMA_V1.to_owned(),
            operation: TvTuneOperation::Compare,
            experiment_id: self.checkpoint.experiment_id.clone(),
            run_dir: req.run_dir.clone(),
            tv_payload,
        })
    }

    /// `tune.export` (read-only): `tv bench tune export --run <dir> --redact --out <dir>`.
    /// Always enforces `redact == true` so sensitive payloads are never exported unredacted.
    pub async fn export(&self, req: &TvTuneExportRequest) -> Result<TvTuneExportReceipt, TvTuneError> {
        self.policy.validate()?;
        if !req.redact {
            return Err(TvTuneError::UnsafeArgument {
                field: "redact".to_owned(),
                detail: "tune.export requires redact=true".to_owned(),
            });
        }
        validate_safe_cli_value("run_dir", &req.run_dir)?;
        validate_safe_cli_value("out_dir", &req.out_dir)?;
        let spec = TvTuneCommandSpec {
            operation: TvTuneOperation::Export,
            argv: vec![
                "bench".to_owned(),
                "tune".to_owned(),
                "export".to_owned(),
                "--run".to_owned(),
                req.run_dir.clone(),
                "--redact".to_owned(),
                "--out".to_owned(),
                req.out_dir.clone(),
            ],
            timeout_secs: self.default_timeout_secs,
        };
        let tv_payload = self.run_and_parse_json(&spec).await?;
        if tv_payload.get("redacted").and_then(Value::as_bool) == Some(false) {
            return Err(TvTuneError::UnsafeArgument {
                field: "redacted".to_owned(),
                detail: "tv bench tune export returned redacted=false".to_owned(),
            });
        }
        let canonical = serde_json::to_vec(&tv_payload).map_err(|e| TvTuneError::ArtifactCorrupted {
            detail: format!("failed serializing export payload for hashing: {e}"),
        })?;
        Ok(TvTuneExportReceipt {
            schema: TV_TUNE_ADAPTER_SCHEMA_V1.to_owned(),
            operation: TvTuneOperation::Export,
            experiment_id: self.checkpoint.experiment_id.clone(),
            run_dir: req.run_dir.clone(),
            out_dir: req.out_dir.clone(),
            redacted: true,
            payload_sha256: sha256_hex(&canonical),
            tv_payload,
        })
    }

    /// Versioned JSON dispatcher exposing ONLY the seven bounded `tune.*` operations.
    pub async fn dispatch_json_operation(&mut self, operation: &str, args: &Value) -> Result<Value, TvTuneError> {
        let op = TvTuneOperation::parse(operation)?;
        match op {
            TvTuneOperation::Inspect => {
                let req: TvTuneInspectRequest =
                    serde_json::from_value(args.clone()).map_err(|e| TvTuneError::InvalidConfig {
                        detail: format!("invalid tune.inspect arguments: {e}"),
                    })?;
                serde_json::to_value(self.inspect(&req).await?).map_err(|e| TvTuneError::PersistenceFailed {
                    detail: format!("failed serializing tune.inspect receipt: {e}"),
                })
            }
            TvTuneOperation::Propose => {
                let req: TvCandidateProposal =
                    serde_json::from_value(args.clone()).map_err(|e| TvTuneError::InvalidConfig {
                        detail: format!("invalid tune.propose arguments: {e}"),
                    })?;
                serde_json::to_value(self.propose(&req)?).map_err(|e| TvTuneError::PersistenceFailed {
                    detail: format!("failed serializing tune.propose event: {e}"),
                })
            }
            TvTuneOperation::Submit => {
                let req: TvTuneSubmitRequest =
                    serde_json::from_value(args.clone()).map_err(|e| TvTuneError::InvalidConfig {
                        detail: format!("invalid tune.submit arguments: {e}"),
                    })?;
                serde_json::to_value(self.submit(&req).await?).map_err(|e| TvTuneError::PersistenceFailed {
                    detail: format!("failed serializing tune.submit receipt: {e}"),
                })
            }
            TvTuneOperation::Status => {
                let req: TvTuneStatusRequest =
                    serde_json::from_value(args.clone()).map_err(|e| TvTuneError::InvalidConfig {
                        detail: format!("invalid tune.status arguments: {e}"),
                    })?;
                serde_json::to_value(self.status(&req).await?).map_err(|e| TvTuneError::PersistenceFailed {
                    detail: format!("failed serializing tune.status receipt: {e}"),
                })
            }
            TvTuneOperation::Cancel => {
                let req: TvTuneCancelRequest =
                    serde_json::from_value(args.clone()).map_err(|e| TvTuneError::InvalidConfig {
                        detail: format!("invalid tune.cancel arguments: {e}"),
                    })?;
                serde_json::to_value(self.cancel(&req.reason)?).map_err(|e| TvTuneError::PersistenceFailed {
                    detail: format!("failed serializing tune.cancel event: {e}"),
                })
            }
            TvTuneOperation::Compare => {
                let req: TvTuneCompareRequest =
                    serde_json::from_value(args.clone()).map_err(|e| TvTuneError::InvalidConfig {
                        detail: format!("invalid tune.compare arguments: {e}"),
                    })?;
                serde_json::to_value(self.compare(&req).await?).map_err(|e| TvTuneError::PersistenceFailed {
                    detail: format!("failed serializing tune.compare receipt: {e}"),
                })
            }
            TvTuneOperation::Export => {
                let req: TvTuneExportRequest =
                    serde_json::from_value(args.clone()).map_err(|e| TvTuneError::InvalidConfig {
                        detail: format!("invalid tune.export arguments: {e}"),
                    })?;
                serde_json::to_value(self.export(&req).await?).map_err(|e| TvTuneError::PersistenceFailed {
                    detail: format!("failed serializing tune.export receipt: {e}"),
                })
            }
        }
    }

    async fn run_and_parse_json(&self, spec: &TvTuneCommandSpec) -> Result<Value, TvTuneError> {
        let out = self.executor.run_command(spec).await?;
        parse_strict_executor_json(spec.operation.as_str(), &out)
    }

    fn persist_checkpoint_file(&self) -> Result<(), TvTuneError> {
        write_private_json_atomic(&self.checkpoint_path(), &self.checkpoint)
            .map(|_| ())
            .map_err(|e| TvTuneError::PersistenceFailed {
                detail: format!("failed persisting {}: {e}", self.checkpoint_path().display()),
            })
    }

    fn commit_staged_transition(
        &mut self,
        next_ckpt: TvTuneSessionCheckpoint,
        event: &TvTuneEventV1,
    ) -> Result<(), TvTuneError> {
        // Persist checkpoint atomically first, then append event ledger, then swap in-memory state.
        write_private_json_atomic(&self.checkpoint_path(), &next_ckpt).map_err(|e| TvTuneError::PersistenceFailed {
            detail: format!("failed writing durable checkpoint: {e}"),
        })?;
        append_event_jsonl(&self.ledger_path(), event)?;
        self.checkpoint = next_ckpt;
        Ok(())
    }
}

/// Strictly parse and validate all `tv.tune.event.v1` JSONL rows persisted on disk.
pub fn load_tune_event_ledger(path: &Path) -> Result<Vec<TvTuneEventV1>, TvTuneError> {
    let raw = fs::read_to_string(path).map_err(|e| TvTuneError::ArtifactCorrupted {
        detail: format!("failed reading event ledger {}: {e}", path.display()),
    })?;
    let mut events = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        verify_no_duplicate_json_keys(trimmed).map_err(|e| TvTuneError::ArtifactCorrupted {
            detail: format!("duplicate JSON keys on ledger line {}: {e}", idx + 1),
        })?;
        let ev: TvTuneEventV1 = serde_json::from_str(trimmed).map_err(|e| TvTuneError::ArtifactCorrupted {
            detail: format!("invalid tv.tune.event.v1 on ledger line {}: {e}", idx + 1),
        })?;
        if ev.schema != TV_TUNE_EVENT_SCHEMA_V1 {
            return Err(TvTuneError::ArtifactCorrupted {
                detail: format!("unexpected schema `{}` on ledger line {}", ev.schema, idx + 1),
            });
        }
        events.push(ev);
    }
    Ok(events)
}

/// Return the canonical JSON descriptor for the seven bounded `tune.*` operations.
#[must_use]
pub fn tv_tune_operation_manifest() -> Value {
    json!({
        "schema": TV_TUNE_ADAPTER_SCHEMA_V1,
        "event_schema": TV_TUNE_EVENT_SCHEMA_V1,
        "baseline_context_tokens": TV_TUNE_BASELINE_CONTEXT_TOKENS,
        "governance": TvTuneGovernancePolicy::strict(),
        "operations": [
            { "name": TvTuneOperation::Inspect.as_str(), "access": "read_only" },
            { "name": TvTuneOperation::Propose.as_str(), "access": "bounded_write" },
            { "name": TvTuneOperation::Submit.as_str(), "access": "bounded_write" },
            { "name": TvTuneOperation::Status.as_str(), "access": "read_only" },
            { "name": TvTuneOperation::Cancel.as_str(), "access": "control" },
            { "name": TvTuneOperation::Compare.as_str(), "access": "read_only" },
            { "name": TvTuneOperation::Export.as_str(), "access": "read_only" }
        ]
    })
}

fn append_event_jsonl(path: &Path, event: &TvTuneEventV1) -> Result<(), TvTuneError> {
    let line = serde_json::to_string(event).map_err(|e| TvTuneError::PersistenceFailed {
        detail: format!("failed serializing tv.tune.event.v1 row: {e}"),
    })?;
    let mut file =
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| TvTuneError::PersistenceFailed {
                detail: format!("failed opening event ledger {}: {e}", path.display()),
            })?;
    writeln!(file, "{line}").map_err(|e| TvTuneError::PersistenceFailed {
        detail: format!("failed appending to event ledger {}: {e}", path.display()),
    })?;
    file.sync_data().map_err(|e| TvTuneError::PersistenceFailed {
        detail: format!("failed syncing event ledger {}: {e}", path.display()),
    })?;
    Ok(())
}

fn validate_non_empty_id(field: &str, value: &str) -> Result<(), TvTuneError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(TvTuneError::InvalidConfig {
            detail: format!("{field} must be non-empty"),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(TvTuneError::UnsafeArgument {
            field: field.to_owned(),
            detail: "control characters are forbidden".to_owned(),
        });
    }
    Ok(())
}

fn validate_safe_cli_value(field: &str, value: &str) -> Result<(), TvTuneError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(TvTuneError::UnsafeArgument {
            field: field.to_owned(),
            detail: "value must be non-empty".to_owned(),
        });
    }
    if value
        .chars()
        .any(|c| matches!(c, '\0' | '\n' | '\r' | ';' | '|' | '&' | '`' | '$'))
    {
        return Err(TvTuneError::UnsafeArgument {
            field: field.to_owned(),
            detail: "shell metacharacters or control bytes are forbidden".to_owned(),
        });
    }
    let lower = trimmed.to_ascii_lowercase();
    for banned in FORBIDDEN_CLI_TOKENS {
        if lower.contains(banned) {
            return Err(TvTuneError::UnsafeArgument {
                field: field.to_owned(),
                detail: format!("forbidden governance-bypass token `{banned}`"),
            });
        }
    }
    Ok(())
}

fn verify_optional_context_baseline(payload: &Value, min_tokens: u64) -> Result<u64, TvTuneError> {
    let observed = payload
        .get("baseline_context_tokens")
        .or_else(|| payload.get("context_length"))
        .or_else(|| payload.get("max_context_tokens"))
        .and_then(Value::as_u64);
    if let Some(tokens) = observed {
        if tokens < min_tokens {
            return Err(TvTuneError::ContextBaselineViolation {
                observed: tokens,
                required: min_tokens,
            });
        }
        return Ok(tokens);
    }
    Ok(min_tokens)
}

fn parse_strict_executor_json(operation: &str, out: &TvTuneExecOutput) -> Result<Value, TvTuneError> {
    if out.exit_code != 0 {
        return Err(TvTuneError::ExecutorFailed {
            operation: operation.to_owned(),
            detail: format!("exit_code={} stderr={}", out.exit_code, out.stderr.trim()),
        });
    }
    let trimmed = out.stdout.trim();
    if trimmed.is_empty() {
        return Err(TvTuneError::ExecutorFailed {
            operation: operation.to_owned(),
            detail: "executor produced empty stdout (expected structured JSON object)".to_owned(),
        });
    }
    verify_no_duplicate_json_keys(trimmed).map_err(|e| TvTuneError::ExecutorFailed {
        operation: operation.to_owned(),
        detail: format!("duplicate JSON keys in executor stdout: {e}"),
    })?;
    let parsed: Value = serde_json::from_str(trimmed).map_err(|e| TvTuneError::ExecutorFailed {
        operation: operation.to_owned(),
        detail: format!("invalid JSON stdout: {e}"),
    })?;
    if !parsed.is_object() {
        return Err(TvTuneError::ExecutorFailed {
            operation: operation.to_owned(),
            detail: "executor JSON stdout must be a JSON object".to_owned(),
        });
    }
    Ok(parsed)
}

fn validate_compare_pair(pair: &str) -> Result<(), TvTuneError> {
    validate_safe_cli_value("pair", pair)?;
    let Some((base, cand)) = pair.split_once(',') else {
        return Err(TvTuneError::UnsafeArgument {
            field: "pair".to_owned(),
            detail: "compare pair must have format <base_id>,<candidate_id>".to_owned(),
        });
    };
    if base.trim().is_empty() || cand.trim().is_empty() || cand.contains(',') {
        return Err(TvTuneError::UnsafeArgument {
            field: "pair".to_owned(),
            detail: "compare pair must contain exactly two non-empty IDs".to_owned(),
        });
    }
    Ok(())
}

fn shell_single_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}
