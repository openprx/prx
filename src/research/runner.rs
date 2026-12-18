//! B2.05 Research Execution Dispatch, Signed Execution Grants, and Tensvode Identity Binding.
//!
//! Coordinates `research.run.v1` step dispatch from Xin and `prx research run`:
//! - Validates signed execution grants (scope, expiry, tenant, study, backend, budget).
//! - Verifies prerequisite receipts exist and are `ADMITTED`.
//! - Reserves idempotent budget effects and claims monotonic CAS leases before execution.
//! - Invokes real `tv` / `tv-train` binaries via PRX's shared `ShellProcessAdapter` in isolated
//!   per-attempt directories (with process-group teardown and cancellation propagation) or
//!   verifies certified HTTP Tensvode endpoints via `probe_tensvode_j1` + `verify_tensvode_request_binding`.
//! - Commits `ADMITTED` + outbox ACK only after verifying receipt identity and fencing epoch.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::providers::tensvode::{
    TensvodeBindingReceipt, TensvodeExpectedIdentity, TensvodeJ1Receipt, TensvodeObservedBinding, TensvodeProbeKind,
    TensvodeRequestBinding, probe_tensvode_j1, verify_tensvode_request_binding,
};
use crate::research::lease::{
    EffectReservationRequest, ResearchControlStore, ResearchLease, ResearchStepState, assert_receipt_status_admissible,
};
use crate::research::protocol::{ExpectedTrial, FrozenStudyManifest, ModelStudyArm, PreregisteredStudyContract};
use crate::research::{
    ResearchError, ResearchErrorCode, canonical_json_string, canonical_serialize_sha256, ensure_private_dir,
    hmac_sha256_hex, is_lower_hex_64, read_json_value_strict, sha256_hex, verify_hmac_sha256_hex,
    write_private_json_atomic,
};
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessRequest};

/// Exact step schema tag carried by Xin research dispatch steps.
pub const RESEARCH_RUN_SCHEMA_V1: &str = crate::xin::store::RESEARCH_RUN_STEP_SCHEMA_V1;

/// Authorized execution scope carried by a signed execution grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionGrantScope {
    LocalOnly,
    BoundedRemote,
    ReplayOnly,
}

/// Signed execution grant authorizing a bounded study run, backend set, and budget ceiling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedExecutionGrant {
    pub grant_id: String,
    pub tenant: String,
    pub study_digest: String,
    pub scope: ExecutionGrantScope,
    pub allowed_backends: Vec<String>,
    pub max_cost_minor_units: u64,
    pub max_gpu_secs: u64,
    pub max_wall_secs: u64,
    pub issuer: String,
    pub expires_at: String,
    pub signature_hex: String,
}

impl SignedExecutionGrant {
    /// Sign a grant payload using HMAC-SHA256 over its canonical unsigned fields.
    #[allow(clippy::too_many_arguments)]
    pub fn sign_hmac(
        grant_id: impl Into<String>,
        tenant: impl Into<String>,
        study_digest: impl Into<String>,
        scope: ExecutionGrantScope,
        allowed_backends: Vec<String>,
        max_cost_minor_units: u64,
        max_gpu_secs: u64,
        max_wall_secs: u64,
        issuer: impl Into<String>,
        expires_at: impl Into<String>,
        key: &[u8],
    ) -> Result<Self> {
        let mut grant = Self {
            grant_id: grant_id.into(),
            tenant: tenant.into(),
            study_digest: study_digest.into(),
            scope,
            allowed_backends,
            max_cost_minor_units,
            max_gpu_secs,
            max_wall_secs,
            issuer: issuer.into(),
            expires_at: expires_at.into(),
            signature_hex: String::new(),
        };
        let payload = grant.canonical_signing_bytes()?;
        grant.signature_hex = hmac_sha256_hex(key, &payload)?;
        Ok(grant)
    }

    fn canonical_signing_bytes(&self) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct UnsignedGrant<'a> {
            grant_id: &'a str,
            tenant: &'a str,
            study_digest: &'a str,
            scope: ExecutionGrantScope,
            allowed_backends: &'a [String],
            max_cost_minor_units: u64,
            max_gpu_secs: u64,
            max_wall_secs: u64,
            issuer: &'a str,
            expires_at: &'a str,
        }
        let val = serde_json::to_value(UnsignedGrant {
            grant_id: &self.grant_id,
            tenant: &self.tenant,
            study_digest: &self.study_digest,
            scope: self.scope,
            allowed_backends: &self.allowed_backends,
            max_cost_minor_units: self.max_cost_minor_units,
            max_gpu_secs: self.max_gpu_secs,
            max_wall_secs: self.max_wall_secs,
            issuer: &self.issuer,
            expires_at: &self.expires_at,
        })?;
        Ok(canonical_json_string(&val)?.into_bytes())
    }

    /// Verify cryptographic signature (when `signing_key` is supplied), expiry, scope, backend,
    /// study binding, and budget ceiling.
    pub fn verify(
        &self,
        expected_tenant: &str,
        expected_study_digest: &str,
        requested_backend: &str,
        requested_cost_minor: u64,
        requested_gpu_secs: u64,
        required_scope: Option<ExecutionGrantScope>,
        signing_key: Option<&[u8]>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        if self.grant_id.trim().is_empty() || self.issuer.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "execution grant requires non-empty grant_id and issuer",
            )
            .into());
        }
        if !is_lower_hex_64(&self.signature_hex) {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "execution grant signature_hex must be 64-char lowercase hex",
            )
            .into());
        }
        if let Some(key) = signing_key {
            let payload = self.canonical_signing_bytes()?;
            if !verify_hmac_sha256_hex(key, &payload, &self.signature_hex)? {
                return Err(ResearchError::new(
                    ResearchErrorCode::UnauthorizedGrant,
                    "execution grant HMAC signature verification failed",
                )
                .into());
            }
        }
        let expiry = DateTime::parse_from_rfc3339(&self.expires_at)
            .map_err(|err| {
                ResearchError::new(
                    ResearchErrorCode::UnauthorizedGrant,
                    format!("invalid expires_at: {err}"),
                )
            })?
            .with_timezone(&Utc);
        if expiry < now {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                format!("execution grant `{}` expired at {}", self.grant_id, self.expires_at),
            )
            .into());
        }
        if self.tenant != expected_tenant {
            return Err(
                ResearchError::new(ResearchErrorCode::UnauthorizedGrant, "execution grant tenant mismatch")
                    .with_mismatch(expected_tenant, self.tenant.clone())
                    .into(),
            );
        }
        if self.study_digest != expected_study_digest {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "execution grant study_digest mismatch",
            )
            .with_mismatch(expected_study_digest, self.study_digest.clone())
            .into());
        }
        if let Some(req_scope) = required_scope
            && self.scope != req_scope
        {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                format!(
                    "execution grant scope {:?} does not match required {:?}",
                    self.scope, req_scope
                ),
            )
            .into());
        }
        if self.scope == ExecutionGrantScope::LocalOnly && requested_cost_minor > 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "local_only grant forbids paid operations",
            )
            .into());
        }
        if !self
            .allowed_backends
            .iter()
            .any(|b| b.trim().eq_ignore_ascii_case(requested_backend.trim()))
        {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                format!(
                    "backend `{requested_backend}` is not authorized by grant `{}`",
                    self.grant_id
                ),
            )
            .into());
        }
        if requested_cost_minor > self.max_cost_minor_units || requested_gpu_secs > self.max_gpu_secs {
            return Err(ResearchError::new(
                ResearchErrorCode::BudgetExceeded,
                "requested trial resources exceed execution grant ceiling",
            )
            .into());
        }
        Ok(())
    }
}

/// Resource limits attached to a `research.run.v1` step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchResourceLimits {
    pub max_wall_secs: u64,
    pub max_cost_minor_units: u64,
    pub max_gpu_secs: u64,
}

/// Typed `research.run.v1` step payload dispatched through `src/xin/runner/step_run.rs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchRunStepV1 {
    pub schema: String,
    pub job_ref: String,
    pub study_path: PathBuf,
    pub grant_path: PathBuf,
    pub trial_id: String,
    pub lease_epoch: u64,
    pub runner_id: String,
    pub out_dir: PathBuf,
    pub resource_limits: ResearchResourceLimits,
    #[serde(default)]
    pub prerequisite_receipt_digests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tv_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tv_command: Option<String>,
}

/// Immutable per-trial execution receipt persisted and verified before `ADMITTED` + ACK.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptReceipt {
    pub schema: String,
    pub study_digest: String,
    pub revision: u32,
    pub trial_id: String,
    pub attempt_id: String,
    pub arm: ModelStudyArm,
    pub project: String,
    pub root: String,
    pub case: String,
    pub train_seed: u64,
    pub eval_seed: u64,
    pub repeat: u32,
    pub expected_epoch: u64,
    pub observed_epoch: u64,
    pub runner: String,
    pub actual_backend: String,
    pub executed_nodes: u64,
    pub spent_minor_units: u64,
    pub outstanding_minor_units: u64,
    pub binding: TensvodeBindingReceipt,
    pub raw_evidence_digest: String,
    pub raw_rows_digest: String,
    pub outcome_passed: bool,
    pub step_status: String,
    #[serde(default)]
    pub prerequisite_receipt_digests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output_excerpt: Option<String>,
    pub recorded_at: String,
    pub receipt_digest: String,
}

impl AttemptReceipt {
    /// Compute canonical SHA-256 digest over all immutable fields except `receipt_digest`.
    pub fn compute_digest(&self) -> Result<String> {
        #[derive(Serialize)]
        struct Body<'a> {
            schema: &'a str,
            study_digest: &'a str,
            revision: u32,
            trial_id: &'a str,
            attempt_id: &'a str,
            arm: ModelStudyArm,
            project: &'a str,
            root: &'a str,
            case: &'a str,
            train_seed: u64,
            eval_seed: u64,
            repeat: u32,
            expected_epoch: u64,
            observed_epoch: u64,
            runner: &'a str,
            actual_backend: &'a str,
            executed_nodes: u64,
            spent_minor_units: u64,
            outstanding_minor_units: u64,
            binding: &'a TensvodeBindingReceipt,
            raw_evidence_digest: &'a str,
            raw_rows_digest: &'a str,
            outcome_passed: bool,
            step_status: &'a str,
            prerequisite_receipt_digests: &'a [String],
            raw_output_excerpt: Option<&'a str>,
            recorded_at: &'a str,
        }
        canonical_serialize_sha256(&Body {
            schema: &self.schema,
            study_digest: &self.study_digest,
            revision: self.revision,
            trial_id: &self.trial_id,
            attempt_id: &self.attempt_id,
            arm: self.arm,
            project: &self.project,
            root: &self.root,
            case: &self.case,
            train_seed: self.train_seed,
            eval_seed: self.eval_seed,
            repeat: self.repeat,
            expected_epoch: self.expected_epoch,
            observed_epoch: self.observed_epoch,
            runner: &self.runner,
            actual_backend: &self.actual_backend,
            executed_nodes: self.executed_nodes,
            spent_minor_units: self.spent_minor_units,
            outstanding_minor_units: self.outstanding_minor_units,
            binding: &self.binding,
            raw_evidence_digest: &self.raw_evidence_digest,
            raw_rows_digest: &self.raw_rows_digest,
            outcome_passed: self.outcome_passed,
            step_status: &self.step_status,
            prerequisite_receipt_digests: &self.prerequisite_receipt_digests,
            raw_output_excerpt: self.raw_output_excerpt.as_deref(),
            recorded_at: &self.recorded_at,
        })
    }

    /// Re-verify receipt digest, epoch match, node count, and admissible status.
    pub fn verify_integrity(&self) -> Result<()> {
        if self.schema != "prx-research/attempt-receipt/v1" {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!("unsupported attempt receipt schema `{}`", self.schema),
            )
            .into());
        }
        assert_receipt_status_admissible(&self.step_status)?;
        if self.expected_epoch != self.observed_epoch || self.expected_epoch == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::LeaseExpired,
                "receipt expected_epoch/observed_epoch mismatch or zero",
            )
            .with_mismatch(self.expected_epoch.to_string(), self.observed_epoch.to_string())
            .into());
        }
        if self.executed_nodes == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::ReceiptIncomplete,
                "receipt executed_nodes must be > 0",
            )
            .into());
        }
        if !is_lower_hex_64(&self.raw_evidence_digest) || !is_lower_hex_64(&self.raw_rows_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::ReceiptIncomplete,
                "receipt missing valid raw_evidence_digest or raw_rows_digest",
            )
            .into());
        }
        let expected = self.compute_digest()?;
        if self.receipt_digest != expected {
            return Err(ResearchError::new(
                ResearchErrorCode::ContractChainInvalid,
                "attempt receipt digest mismatch",
            )
            .with_mismatch(expected, self.receipt_digest.clone())
            .into());
        }
        Ok(())
    }
}

/// Raw execution result returned by a [`TrialExecutor`] prior to receipt verification and admission.
#[derive(Clone, Debug)]
pub struct RawTrialExecution {
    pub observed_epoch: u64,
    pub j1_receipt: TensvodeJ1Receipt,
    pub observed_binding: TensvodeObservedBinding,
    pub executed_nodes: u64,
    pub actual_cost_minor_units: u64,
    pub actual_gpu_secs: u64,
    pub outcome_passed: bool,
    pub raw_evidence_bytes: Vec<u8>,
    pub raw_rows_bytes: Vec<u8>,
    pub excerpt: Option<String>,
}

/// Input handed to a [`TrialExecutor`] inside an isolated per-attempt run directory.
#[derive(Clone, Debug)]
pub struct TrialExecutionContext<'a> {
    pub manifest: &'a FrozenStudyManifest,
    pub trial: &'a ExpectedTrial,
    pub lease: &'a ResearchLease,
    pub expected_binding: &'a TensvodeRequestBinding,
    pub isolated_run_dir: &'a Path,
    pub timeout_secs: u64,
    pub cancellation: Option<CancellationToken>,
}

/// Execution backend trait implemented by the real `tv`/`tv-train` binary + HTTP adapter.
#[async_trait::async_trait]
pub trait TrialExecutor: Send + Sync {
    async fn execute_trial(&self, ctx: &TrialExecutionContext<'_>) -> Result<RawTrialExecution>;
}

/// Real Tensvode CLI / HTTP executor invoking `tv` or `tv-train` inside an isolated run directory
/// through PRX's shared `ShellProcessAdapter::execute_joined` (clean env + process-group cleanup).
pub struct TvProcessExecutor {
    pub config: Config,
    pub tv_command: String,
    pub tv_endpoint: Option<String>,
    pub expected_generation: u64,
}

#[async_trait::async_trait]
impl TrialExecutor for TvProcessExecutor {
    async fn execute_trial(&self, ctx: &TrialExecutionContext<'_>) -> Result<RawTrialExecution> {
        let j1_receipt = if let Some(ref endpoint) = self.tv_endpoint {
            let client = crate::prx_http_client();
            let expected_j1 = TensvodeExpectedIdentity {
                run_id: ctx.lease.attempt_id.clone(),
                endpoint: endpoint.clone(),
                expected_model_id: ctx.expected_binding.model.clone(),
                expected_base_sha256: Some(ctx.expected_binding.weight_digest.clone()),
                expected_adapter_sha256: ctx.expected_binding.adapter.clone(),
                expected_tokenizer_sha256: Some(ctx.expected_binding.tokenizer_sha256.clone()),
                expected_template_sha256: Some(ctx.expected_binding.chat_template.clone()),
                allow_demo_model: false,
                require_tool_call_probe: false,
                require_semantic_probe: true,
                ..Default::default()
            };
            probe_tensvode_j1(&client, &expected_j1, TensvodeProbeKind::FormalEval).await
        } else {
            return Err(ResearchError::new(
                ResearchErrorCode::BindingMismatch,
                "live TvProcessExecutor requires a certified tv_endpoint for J1 FormalEval probe",
            )
            .into());
        };

        if self.tv_command.trim().is_empty() {
            return Err(ResearchError::new(ResearchErrorCode::SchemaInvalid, "tv_command must not be empty").into());
        }

        let adapter = ShellProcessAdapter::from_config_filtered(&self.config)
            .context("failed building ShellProcessAdapter for TvProcessExecutor")?;
        let outcome = adapter
            .execute_joined(ShellProcessRequest {
                command: &self.tv_command,
                workspace_dir: ctx.isolated_run_dir,
                timeout: Some(Duration::from_secs(ctx.timeout_secs.max(1))),
                cancellation: ctx.cancellation.clone(),
            })
            .await
            .context("isolated tv/tv-train process execution failed")?;

        let stdout_trimmed = outcome.stdout.trim();
        let parsed: serde_json::Value = serde_json::from_str(stdout_trimmed)
            .context("tv/tv-train stdout must emit a structured JSON execution report")?;
        let observed_binding: TensvodeObservedBinding = serde_json::from_value(
            parsed
                .get("binding")
                .cloned()
                .context("tv report missing `binding` object")?,
        )
        .context("failed parsing observed binding from tv report")?;
        let executed_nodes = parsed
            .get("executed_nodes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let actual_cost_minor_units = parsed
            .get("actual_cost_minor_units")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let actual_gpu_secs = parsed
            .get("actual_gpu_secs")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let outcome_passed = outcome.status.success()
            && parsed
                .get("outcome_passed")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
        let observed_epoch = parsed
            .get("observed_epoch")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(ctx.lease.lease_epoch);

        Ok(RawTrialExecution {
            observed_epoch,
            j1_receipt,
            observed_binding,
            executed_nodes,
            actual_cost_minor_units,
            actual_gpu_secs,
            outcome_passed,
            raw_evidence_bytes: outcome.stdout.as_bytes().to_vec(),
            raw_rows_bytes: serde_json::to_vec(&parsed).unwrap_or_default(),
            excerpt: Some(crate::util::truncate_with_ellipsis(stdout_trimmed, 240)),
        })
    }
}

/// Coordinates lease acquisition, grant validation, prerequisite checks, budget reservation,
/// isolated execution, Tensvode identity binding verification, and atomic `ADMITTED` + ACK commit.
pub struct TvResearchRunner<'a> {
    store: &'a ResearchControlStore,
    runner_id: String,
    signing_key: Option<Vec<u8>>,
}

impl<'a> TvResearchRunner<'a> {
    #[must_use]
    pub fn new(store: &'a ResearchControlStore, runner_id: impl Into<String>, signing_key: Option<Vec<u8>>) -> Self {
        Self {
            store,
            runner_id: runner_id.into(),
            signing_key,
        }
    }

    /// Execute one trial of a frozen study inside an isolated run directory and commit `ADMITTED` + ACK.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_trial(
        &self,
        manifest: &FrozenStudyManifest,
        grant: &SignedExecutionGrant,
        trial: &ExpectedTrial,
        expected_generation: u64,
        prerequisite_receipt_digests: &[String],
        admitted_receipt_digests: &BTreeSet<String>,
        worst_case_cost_minor: u64,
        worst_case_gpu_secs: u64,
        out_dir: &Path,
        executor: &dyn TrialExecutor,
        cancellation: Option<CancellationToken>,
        now: DateTime<Utc>,
    ) -> Result<AttemptReceipt> {
        manifest.verify_frozen_integrity()?;
        if !manifest.expected_trials.iter().any(|t| t.trial_id == trial.trial_id) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!(
                    "trial `{}` is not part of frozen study `{}`",
                    trial.trial_id, manifest.study_digest
                ),
            )
            .into());
        }

        // 1. Verify prerequisite receipts are already ADMITTED.
        for prereq in prerequisite_receipt_digests {
            if !is_lower_hex_64(prereq) || !admitted_receipt_digests.contains(prereq) {
                return Err(ResearchError::new(
                    ResearchErrorCode::ParentDependency,
                    format!("missing required ADMITTED prerequisite receipt `{prereq}`"),
                )
                .into());
            }
        }

        // 2. Verify signed execution grant.
        grant.verify(
            &manifest.draft.tenant,
            &manifest.study_digest,
            &manifest.draft.backend,
            worst_case_cost_minor,
            worst_case_gpu_secs,
            None,
            self.signing_key.as_deref(),
            now,
        )?;

        // 3. Reserve idempotent budget effect BEFORE dispatch.
        let operation_id = format!("trial:{}:{}", manifest.study_digest, trial.trial_id);
        let request_digest = canonical_serialize_sha256(&(
            &manifest.study_digest,
            &trial.trial_id,
            &grant.grant_id,
            expected_generation,
        ))?;
        self.store.reserve_effect(
            &EffectReservationRequest {
                tenant: manifest.draft.tenant.clone(),
                study_digest: manifest.study_digest.clone(),
                operation_id: operation_id.clone(),
                request_digest,
                provider: manifest.draft.backend.clone(),
                worst_case_minor_units: worst_case_cost_minor,
                worst_case_gpu_secs,
            },
            None,
            now,
        )?;

        // 4. Claim monotonic CAS lease.
        let lease = self
            .store
            .claim_trial_lease(
                &manifest.study_digest,
                &trial.trial_id,
                1,
                &self.runner_id,
                grant.max_wall_secs.max(30),
                now,
            )?
            .ok_or_else(|| {
                ResearchError::new(
                    ResearchErrorCode::LeaseExpired,
                    format!("unable to acquire active lease for trial `{}`", trial.trial_id),
                )
            })?;
        if !self.store.transition_running(&lease, now)? {
            return Err(ResearchError::new(
                ResearchErrorCode::LeaseExpired,
                "lost lease before transitioning attempt to RUNNING",
            )
            .into());
        }

        // 5. Build expected Tensvode binding for this arm.
        let arm_spec = match trial.arm {
            ModelStudyArm::Control => &manifest.draft.control,
            ModelStudyArm::Candidate => &manifest.draft.candidate,
        };
        let expected_binding = TensvodeRequestBinding {
            model: arm_spec.model_id.clone(),
            adapter: arm_spec.adapter_id.clone(),
            chat_template: arm_spec.chat_template_sha256.clone(),
            tokenizer_sha256: arm_spec.tokenizer_sha256.clone(),
            semantic_digest: arm_spec.semantic_digest.clone(),
            plan_digest: arm_spec.plan_digest.clone(),
            weight_digest: arm_spec.weight_digest.clone(),
            actual_backend: manifest.draft.backend.clone(),
            snapshot_id: arm_spec.snapshot_id.clone(),
            generation: expected_generation,
            compose_graph_sha256: None,
            jev_head_sha256: None,
            quant_codec: None,
            abliteration_patch_sha256: None,
        };

        // 6. Prepare isolated per-attempt directory and execute.
        let safe_trial_dir = sanitize_dir_component(&trial.trial_id);
        let isolated_run_dir = out_dir
            .join(&manifest.study_digest)
            .join(format!("{safe_trial_dir}-ep{}", lease.lease_epoch));
        ensure_private_dir(&isolated_run_dir)?;

        let exec_ctx = TrialExecutionContext {
            manifest,
            trial,
            lease: &lease,
            expected_binding: &expected_binding,
            isolated_run_dir: &isolated_run_dir,
            timeout_secs: grant.max_wall_secs.min(manifest.draft.budget.max_wall_seconds),
            cancellation,
        };
        let raw = executor.execute_trial(&exec_ctx).await?;

        // 7. Verify fencing epoch & Tensvode request binding strictly BEFORE admission.
        if raw.observed_epoch != lease.lease_epoch {
            return Err(ResearchError::new(
                ResearchErrorCode::LeaseExpired,
                "executor returned receipt for mismatched lease_epoch",
            )
            .with_mismatch(lease.lease_epoch.to_string(), raw.observed_epoch.to_string())
            .into());
        }
        if raw.executed_nodes == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::ReceiptIncomplete,
                "executor reported zero executed_nodes",
            )
            .into());
        }
        let binding = verify_tensvode_request_binding(&expected_binding, &raw.observed_binding, &raw.j1_receipt)?;

        let raw_evidence_digest = sha256_hex(&raw.raw_evidence_bytes);
        let raw_rows_digest = sha256_hex(&raw.raw_rows_bytes);
        let _ = crate::research::write_private_bytes_atomic(
            &isolated_run_dir.join("raw_evidence.bin"),
            &raw.raw_evidence_bytes,
        )?;
        let _ =
            crate::research::write_private_bytes_atomic(&isolated_run_dir.join("raw_rows.bin"), &raw.raw_rows_bytes)?;

        let mut receipt = AttemptReceipt {
            schema: "prx-research/attempt-receipt/v1".to_owned(),
            study_digest: manifest.study_digest.clone(),
            revision: manifest.draft.revision,
            trial_id: trial.trial_id.clone(),
            attempt_id: lease.attempt_id.clone(),
            arm: trial.arm,
            project: trial.project.clone(),
            root: trial.root.clone(),
            case: trial.case.clone(),
            train_seed: trial.train_seed,
            eval_seed: trial.eval_seed,
            repeat: trial.repeat,
            expected_epoch: lease.lease_epoch,
            observed_epoch: raw.observed_epoch,
            runner: self.runner_id.clone(),
            actual_backend: binding.actual_backend.clone(),
            executed_nodes: raw.executed_nodes,
            spent_minor_units: raw.actual_cost_minor_units,
            outstanding_minor_units: 0,
            binding,
            raw_evidence_digest,
            raw_rows_digest,
            outcome_passed: raw.outcome_passed,
            step_status: ResearchStepState::Admitted.as_str().to_owned(),
            prerequisite_receipt_digests: prerequisite_receipt_digests.to_vec(),
            raw_output_excerpt: raw.excerpt,
            recorded_at: now.to_rfc3339(),
            receipt_digest: String::new(),
        };
        receipt.receipt_digest = receipt.compute_digest()?;
        receipt.verify_integrity()?;

        // 8. Stage, persist receipt.json atomically, commit ADMITTED + outbox, settle cost, and ACK.
        if !self.store.stage_attempt(&lease, &receipt.receipt_digest, now)? {
            return Err(ResearchError::new(ResearchErrorCode::LeaseExpired, "lost lease during staging").into());
        }
        let receipt_path = isolated_run_dir.join("receipt.json");
        let _ = write_private_json_atomic(&receipt_path, &receipt)?;
        let receipt_json = serde_json::to_string(&receipt).context("failed serializing attempt receipt")?;
        let outbox = self.store.commit_admitted_receipt(
            &lease,
            &receipt.receipt_digest,
            &receipt_json,
            "research.trial.admitted",
            &receipt_json,
            now,
        )?;
        self.store.settle_effect(
            &manifest.draft.tenant,
            &operation_id,
            raw.actual_cost_minor_units,
            raw.actual_gpu_secs,
            Some(&lease.attempt_id),
            Some(&receipt_json),
            now,
        )?;
        let acked = self.store.ack_outbox(&outbox.outbox_id)?;
        if !acked {
            bail!("failed acknowledging outbox after ADMITTED commit");
        }
        Ok(receipt)
    }
}

/// Verify that a prerequisite Xin step exists and is admissible (strictly `completed`, never `skipped`).
pub fn verify_xin_prerequisite_step(config: &Config, step_id: &str) -> Result<()> {
    let step = crate::xin::store::get_step(config, step_id)
        .with_context(|| format!("failed loading prerequisite Xin step `{step_id}`"))?;
    crate::xin::store::verify_step_admissible_for_research(&step)
}

/// Entrypoint invoked by `src/xin/runner/step_run.rs` for typed `research.run.v1` steps.
pub async fn dispatch_xin_research_step(
    config: &Config,
    payload: &str,
    live_lease_epoch: u64,
    cancellation: Option<CancellationToken>,
) -> (bool, String) {
    match dispatch_xin_research_step_inner(config, payload, live_lease_epoch, cancellation).await {
        Ok(receipt) => match serde_json::to_string(&receipt) {
            Ok(json) => (true, json),
            Err(err) => (false, format!("failed serializing research receipt: {err}")),
        },
        Err(err) => (false, format!("research.run.v1 rejected: {err:#}")),
    }
}

async fn dispatch_xin_research_step_inner(
    config: &Config,
    payload: &str,
    live_lease_epoch: u64,
    cancellation: Option<CancellationToken>,
) -> Result<AttemptReceipt> {
    let env: ResearchRunStepV1 =
        serde_json::from_str(payload).context("failed parsing research.run.v1 step envelope")?;
    if env.schema != RESEARCH_RUN_SCHEMA_V1 {
        bail!("invalid research step schema `{}`", env.schema);
    }
    if env.job_ref.trim().is_empty() {
        bail!("research.run.v1 requires non-empty job_ref");
    }
    if env.lease_epoch != live_lease_epoch {
        return Err(ResearchError::new(
            ResearchErrorCode::LeaseExpired,
            "research.run.v1 payload lease_epoch does not match active Xin lease epoch",
        )
        .with_mismatch(live_lease_epoch.to_string(), env.lease_epoch.to_string())
        .into());
    }
    let manifest: FrozenStudyManifest =
        serde_json::from_value(read_json_value_strict(&env.study_path)?).context("failed parsing frozen study")?;
    let grant: SignedExecutionGrant =
        serde_json::from_value(read_json_value_strict(&env.grant_path)?).context("failed parsing execution grant")?;
    let trial = manifest
        .expected_trials
        .iter()
        .find(|t| t.trial_id == env.trial_id)
        .ok_or_else(|| anyhow::anyhow!("trial `{}` not found in frozen study", env.trial_id))?
        .clone();

    let db_path = env.out_dir.join("research_control.db");
    let store = ResearchControlStore::open(&db_path)?;
    let now = Utc::now();
    store.register_frozen_study(&manifest, now)?;
    let admitted = collect_admitted_receipt_digests(&env.out_dir)?;

    let executor = TvProcessExecutor {
        config: config.clone(),
        tv_command: env.tv_command.unwrap_or_default(),
        tv_endpoint: env.tv_endpoint,
        expected_generation: 1,
    };
    let runner = TvResearchRunner::new(&store, env.runner_id, None);
    runner
        .run_trial(
            &manifest,
            &grant,
            &trial,
            1,
            &env.prerequisite_receipt_digests,
            &admitted,
            env.resource_limits.max_cost_minor_units,
            env.resource_limits.max_gpu_secs,
            &env.out_dir,
            &executor,
            cancellation,
            now,
        )
        .await
}

/// Scan an attempts output directory for verified `AttemptReceipt` files.
pub fn load_attempt_receipts_from_dir(dir: &Path) -> Result<Vec<AttemptReceipt>> {
    let mut receipts = Vec::new();
    collect_receipts_recursive(dir, &mut receipts)?;
    receipts.sort_by(|a, b| {
        a.trial_id
            .cmp(&b.trial_id)
            .then_with(|| a.attempt_id.cmp(&b.attempt_id))
    });
    Ok(receipts)
}

fn collect_receipts_recursive(dir: &Path, out: &mut Vec<AttemptReceipt>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir).with_context(|| format!("failed listing {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_receipts_recursive(&path, out)?;
        } else if path.file_name().and_then(|n| n.to_str()) == Some("receipt.json") {
            let val = read_json_value_strict(&path)?;
            let receipt: AttemptReceipt =
                serde_json::from_value(val).with_context(|| format!("invalid receipt {}", path.display()))?;
            out.push(receipt);
        }
    }
    Ok(())
}

fn collect_admitted_receipt_digests(dir: &Path) -> Result<BTreeSet<String>> {
    let receipts = load_attempt_receipts_from_dir(dir)?;
    let mut digests = BTreeSet::new();
    for receipt in receipts {
        if receipt.verify_integrity().is_ok() {
            digests.insert(receipt.receipt_digest);
        }
    }
    Ok(digests)
}

fn sanitize_dir_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    if cleaned.is_empty() {
        "trial".to_owned()
    } else {
        cleaned
    }
}

/// Build a `BTreeMap` of trial receipts keyed by `trial_id` for quick prerequisite checks.
#[must_use]
pub fn index_receipts_by_trial(receipts: &[AttemptReceipt]) -> BTreeMap<String, AttemptReceipt> {
    receipts.iter().map(|r| (r.trial_id.clone(), r.clone())).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::providers::tensvode::TensvodeObservedIdentity;
    use crate::research::protocol::tests::sample_study_draft;

    struct StubTvExecutor {
        backend_override: Option<String>,
        weight_override: Option<String>,
        epoch_override: Option<u64>,
        j1_formal_allowed: bool,
    }

    #[async_trait::async_trait]
    impl TrialExecutor for StubTvExecutor {
        async fn execute_trial(&self, ctx: &TrialExecutionContext<'_>) -> Result<RawTrialExecution> {
            let actual_backend = self
                .backend_override
                .clone()
                .unwrap_or_else(|| ctx.expected_binding.actual_backend.clone());
            let weight_digest = self
                .weight_override
                .clone()
                .unwrap_or_else(|| ctx.expected_binding.weight_digest.clone());
            let observed_binding = TensvodeObservedBinding {
                model: ctx.expected_binding.model.clone(),
                adapter: ctx.expected_binding.adapter.clone(),
                chat_template: ctx.expected_binding.chat_template.clone(),
                tokenizer_sha256: ctx.expected_binding.tokenizer_sha256.clone(),
                semantic_digest: ctx.expected_binding.semantic_digest.clone(),
                plan_digest: ctx.expected_binding.plan_digest.clone(),
                weight_digest: weight_digest.clone(),
                actual_backend: actual_backend.clone(),
                snapshot_id: ctx.expected_binding.snapshot_id.clone(),
                generation: ctx.expected_binding.generation,
                compose_graph_sha256: ctx.expected_binding.compose_graph_sha256.clone(),
                jev_head_sha256: ctx.expected_binding.jev_head_sha256.clone(),
                quant_codec: ctx.expected_binding.quant_codec.clone(),
                abliteration_patch_sha256: ctx.expected_binding.abliteration_patch_sha256.clone(),
            };
            let j1_receipt = TensvodeJ1Receipt {
                run_id: ctx.lease.attempt_id.clone(),
                probe_kind: TensvodeProbeKind::FormalEval,
                endpoint: "http://127.0.0.1:18080/v1".to_owned(),
                expected_model_id: ctx.expected_binding.model.clone(),
                observed: Some(TensvodeObservedIdentity {
                    model_id: ctx.expected_binding.model.clone(),
                    backend: Some(actual_backend),
                    base_sha256: Some(weight_digest),
                    adapter_sha256: ctx.expected_binding.adapter.clone(),
                    tokenizer_sha256: Some(ctx.expected_binding.tokenizer_sha256.clone()),
                    template_sha256: Some(ctx.expected_binding.chat_template.clone()),
                    quantization: Some("Q4_K_M".to_owned()),
                    context_length: Some(1_048_576),
                    is_demo_model: false,
                    ..Default::default()
                }),
                model_discovery_ok: true,
                semantic_probe_ok: Some(true),
                tool_call_probe_ok: None,
                decision_probe_ok: None,
                formal_scoring_allowed: self.j1_formal_allowed,
                failure_reasons: Vec::new(),
                checked_at: "2026-12-15T12:00:00Z".to_owned(),
            };
            Ok(RawTrialExecution {
                observed_epoch: self.epoch_override.unwrap_or(ctx.lease.lease_epoch),
                j1_receipt,
                observed_binding,
                executed_nodes: 4,
                actual_cost_minor_units: 0,
                actual_gpu_secs: 0,
                outcome_passed: true,
                raw_evidence_bytes: b"{\"ok\":true}".to_vec(),
                raw_rows_bytes: b"[{\"case\":\"c1\",\"passed\":true}]".to_vec(),
                excerpt: Some("ok".to_owned()),
            })
        }
    }

    #[tokio::test]
    async fn t_b2_05_pos_binds_candidate_plan_backend_and_commits_admitted_plus_ack() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = ResearchControlStore::open_in_memory().expect("store");
        let now = DateTime::parse_from_rfc3339("2026-12-15T12:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let frozen = sample_study_draft()
            .freeze("2026-12-15T12:00:00Z", None, None)
            .expect("freeze");
        store.register_frozen_study(&frozen, now).expect("register");

        let grant_key = b"grant-signing-key";
        let grant = SignedExecutionGrant::sign_hmac(
            "grant-local-1",
            &frozen.draft.tenant,
            &frozen.study_digest,
            ExecutionGrantScope::LocalOnly,
            vec!["metal".to_owned()],
            0,
            0,
            600,
            "operator",
            "2026-12-16T00:00:00Z",
            grant_key,
        )
        .expect("sign grant");

        let runner = TvResearchRunner::new(&store, "worker-local-1", Some(grant_key.to_vec()));
        let exec = StubTvExecutor {
            backend_override: None,
            weight_override: None,
            epoch_override: None,
            j1_formal_allowed: true,
        };
        let receipt = runner
            .run_trial(
                &frozen,
                &grant,
                &frozen.expected_trials[0],
                1,
                &[],
                &BTreeSet::new(),
                0,
                0,
                tmp.path(),
                &exec,
                None,
                now,
            )
            .await
            .expect("trial admitted");
        receipt.verify_integrity().expect("receipt valid");
        assert_eq!(receipt.actual_backend, "metal");
        assert_eq!(receipt.expected_epoch, 1);
        assert_eq!(receipt.observed_epoch, 1);
        assert_eq!(
            store.attempt_state(&receipt.attempt_id).expect("state"),
            Some(ResearchStepState::Admitted)
        );
        let outbox = store.list_outbox(&receipt.attempt_id).expect("outbox");
        assert_eq!(outbox.len(), 1);
        assert!(outbox[0].acked);
    }

    #[tokio::test]
    async fn t_b2_05_neg_rejects_digest_mismatch_backend_fallback_missing_prereq_and_bad_grant() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = ResearchControlStore::open_in_memory().expect("store");
        let now = DateTime::parse_from_rfc3339("2026-12-15T12:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let frozen = sample_study_draft()
            .freeze("2026-12-15T12:00:00Z", None, None)
            .expect("freeze");
        store.register_frozen_study(&frozen, now).expect("register");

        let grant_key = b"grant-signing-key";
        let valid_grant = SignedExecutionGrant::sign_hmac(
            "grant-local-1",
            &frozen.draft.tenant,
            &frozen.study_digest,
            ExecutionGrantScope::LocalOnly,
            vec!["metal".to_owned()],
            0,
            0,
            600,
            "operator",
            "2026-12-16T00:00:00Z",
            grant_key,
        )
        .expect("sign grant");
        let runner = TvResearchRunner::new(&store, "worker-local-1", Some(grant_key.to_vec()));

        // 1. Missing prerequisite receipt rejected before claiming lease.
        let ok_exec = StubTvExecutor {
            backend_override: None,
            weight_override: None,
            epoch_override: None,
            j1_formal_allowed: true,
        };
        assert!(
            runner
                .run_trial(
                    &frozen,
                    &valid_grant,
                    &frozen.expected_trials[0],
                    1,
                    &["f".repeat(64)],
                    &BTreeSet::new(),
                    0,
                    0,
                    tmp.path(),
                    &ok_exec,
                    None,
                    now,
                )
                .await
                .is_err()
        );

        // 2. Unauthorized/tampered grant rejected.
        let mut tampered_grant = valid_grant.clone();
        tampered_grant.max_cost_minor_units = 9999;
        assert!(
            runner
                .run_trial(
                    &frozen,
                    &tampered_grant,
                    &frozen.expected_trials[0],
                    1,
                    &[],
                    &BTreeSet::new(),
                    0,
                    0,
                    tmp.path(),
                    &ok_exec,
                    None,
                    now,
                )
                .await
                .is_err()
        );

        // 3. Silent backend fallback (requested metal, actual cpu) rejected!
        let cpu_fallback = StubTvExecutor {
            backend_override: Some("cpu".to_owned()),
            weight_override: None,
            epoch_override: None,
            j1_formal_allowed: true,
        };
        assert!(
            runner
                .run_trial(
                    &frozen,
                    &valid_grant,
                    &frozen.expected_trials[0],
                    1,
                    &[],
                    &BTreeSet::new(),
                    0,
                    0,
                    tmp.path(),
                    &cpu_fallback,
                    None,
                    now,
                )
                .await
                .is_err()
        );

        // 4. Weight digest mismatch rejected!
        let bad_weight = StubTvExecutor {
            backend_override: None,
            weight_override: Some("e".repeat(64)),
            epoch_override: None,
            j1_formal_allowed: true,
        };
        assert!(
            runner
                .run_trial(
                    &frozen,
                    &valid_grant,
                    &frozen.expected_trials[1],
                    1,
                    &[],
                    &BTreeSet::new(),
                    0,
                    0,
                    tmp.path(),
                    &bad_weight,
                    None,
                    now,
                )
                .await
                .is_err()
        );

        // 5. Liveness-only / failed J1 (formal_scoring_allowed=false) rejected!
        let bad_j1 = StubTvExecutor {
            backend_override: None,
            weight_override: None,
            epoch_override: None,
            j1_formal_allowed: false,
        };
        assert!(
            runner
                .run_trial(
                    &frozen,
                    &valid_grant,
                    &frozen.expected_trials[2],
                    1,
                    &[],
                    &BTreeSet::new(),
                    0,
                    0,
                    tmp.path(),
                    &bad_j1,
                    None,
                    now,
                )
                .await
                .is_err()
        );
    }

    #[test]
    fn xin_research_step_forbids_skip_and_enforces_prerequisite_admissibility() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut cfg = Config::default();
        cfg.workspace_dir = tmp.path().to_path_buf();
        let goal = crate::xin::store::add_goal(
            &cfg,
            &crate::xin::types::NewXinGoal {
                owner_id: None,
                topic_id: None,
                parent_task_id: None,
                source_message_event_id: None,
                origin_link: crate::xin::types::XinWorkLink::default(),
                name: "research-goal".to_owned(),
                description: Some("B2.05 test".to_owned()),
                kind: crate::xin::types::TaskKind::System,
                priority: crate::xin::types::TaskPriority::Normal,
                deliver: crate::cron::ScheduledDeliver::default(),
                default_provider: None,
                default_model: None,
                initial_steps: Vec::new(),
            },
        )
        .expect("add goal");
        let payload = serde_json::json!({
            "schema": RESEARCH_RUN_SCHEMA_V1,
            "job_ref": "job-1",
            "study_path": tmp.path().join("study.json"),
            "grant_path": tmp.path().join("grant.json"),
            "trial_id": "t-1",
            "lease_epoch": 1,
            "out_dir": tmp.path().join("out"),
            "max_wall_secs": 30
        })
        .to_string();
        let research_step = crate::xin::store::add_step(
            &cfg,
            &goal.id,
            &crate::xin::types::NewXinStep {
                key: Some("res-step".to_owned()),
                depends_on: Some(Vec::new()),
                name: "research trial".to_owned(),
                description: None,
                execution_mode: crate::xin::types::ExecutionMode::Internal,
                payload,
                max_attempts: Some(1),
                retry_backoff_secs: None,
                provider: None,
                model: None,
                approval_grant_json: None,
                lease_ttl_secs: 60,
            },
        )
        .expect("add research step");

        // Skipping a research.run.v1 step MUST be rejected (B10).
        let skip_err = crate::xin::store::skip_step(&cfg, &research_step.id).expect_err("skip must fail");
        assert!(skip_err.to_string().contains("SKIPPED_NOT_ADMISSIBLE"));

        // Non-research prerequisite step marked skipped MUST fail verify_xin_prerequisite_step.
        let prep_step = crate::xin::store::add_step(
            &cfg,
            &goal.id,
            &crate::xin::types::NewXinStep {
                key: Some("prep-step".to_owned()),
                depends_on: Some(Vec::new()),
                name: "prep".to_owned(),
                description: None,
                execution_mode: crate::xin::types::ExecutionMode::Internal,
                payload: "prep".to_owned(),
                max_attempts: Some(1),
                retry_backoff_secs: None,
                provider: None,
                model: None,
                approval_grant_json: None,
                lease_ttl_secs: 60,
            },
        )
        .expect("add prep step");
        crate::xin::store::skip_step(&cfg, &prep_step.id).expect("skip ordinary prep");
        let prereq_err = verify_xin_prerequisite_step(&cfg, &prep_step.id).expect_err("skipped prereq rejected");
        assert!(prereq_err.to_string().contains("SKIPPED_NOT_ADMISSIBLE"));
    }

    #[test]
    fn tensvode_request_binding_verifies_all_ten_identity_fields() {
        let (tok, tpl, sem, plan, wt) = (
            "1".repeat(64),
            "2".repeat(64),
            "3".repeat(64),
            "4".repeat(64),
            "5".repeat(64),
        );
        let j1 = TensvodeJ1Receipt {
            run_id: "j1-bind".to_owned(),
            probe_kind: TensvodeProbeKind::FormalEval,
            endpoint: "http://127.0.0.1:8080/v1".to_owned(),
            expected_model_id: "qwen3-8b".to_owned(),
            observed: Some(crate::providers::tensvode::TensvodeObservedIdentity {
                model_id: "qwen3-8b".to_owned(),
                backend: Some("metal".to_owned()),
                base_sha256: Some(wt.clone()),
                adapter_sha256: Some("adapter-a".to_owned()),
                tokenizer_sha256: Some(tok.clone()),
                template_sha256: Some(tpl.clone()),
                quantization: Some("Q4_K_M".to_owned()),
                context_length: Some(crate::research::BASELINE_CONTEXT_TOKENS),
                is_demo_model: false,
                ..Default::default()
            }),
            model_discovery_ok: true,
            semantic_probe_ok: Some(true),
            tool_call_probe_ok: Some(true),
            decision_probe_ok: None,
            formal_scoring_allowed: true,
            failure_reasons: Vec::new(),
            checked_at: "2026-12-15T12:00:00Z".to_owned(),
        };
        let req = TensvodeRequestBinding {
            model: "qwen3-8b".to_owned(),
            adapter: Some("adapter-a".to_owned()),
            chat_template: tpl.clone(),
            tokenizer_sha256: tok.clone(),
            semantic_digest: sem.clone(),
            plan_digest: plan.clone(),
            weight_digest: wt.clone(),
            actual_backend: "metal".to_owned(),
            snapshot_id: "snap-1".to_owned(),
            generation: 7,
            compose_graph_sha256: None,
            jev_head_sha256: None,
            quant_codec: None,
            abliteration_patch_sha256: None,
        };
        let mut obs = TensvodeObservedBinding {
            model: req.model.clone(),
            adapter: req.adapter.clone(),
            chat_template: tpl,
            tokenizer_sha256: tok,
            semantic_digest: sem,
            plan_digest: plan,
            weight_digest: wt,
            actual_backend: "metal".to_owned(),
            snapshot_id: "snap-1".to_owned(),
            generation: 7,
            compose_graph_sha256: None,
            jev_head_sha256: None,
            quant_codec: None,
            abliteration_patch_sha256: None,
        };
        assert_eq!(
            verify_tensvode_request_binding(&req, &obs, &j1)
                .expect("bind")
                .generation,
            7
        );
        obs.actual_backend = "cuda".to_owned();
        obs.generation = 8;
        let err = verify_tensvode_request_binding(&req, &obs, &j1).expect_err("drift rejected");
        assert!(err.to_string().contains("BINDING_MISMATCH"));
    }
}
