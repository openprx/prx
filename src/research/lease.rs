//! B2.04 SQLite-backed Research Control Store: atomic CAS fencing-epoch leases,
//! idempotent effect reservations, budget enforcement, `RECONCILING` worst-case liability
//! retention, cancellation with irreducible-cost settlement, and diagnostic routing for stale workers.

use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::config::schema::CostConfig;
use crate::research::protocol::{FrozenStudyManifest, PreregisteredStudyContract};
use crate::research::{ResearchError, ResearchErrorCode, ensure_private_dir, is_lower_hex_64};

/// Strict step execution state machine for research attempts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResearchStepState {
    Planned,
    Leased,
    Running,
    Staged,
    Admitted,
    Failed,
    Cancelled,
    Expired,
    Reconciling,
}

impl ResearchStepState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "PLANNED",
            Self::Leased => "LEASED",
            Self::Running => "RUNNING",
            Self::Staged => "STAGED",
            Self::Admitted => "ADMITTED",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
            Self::Expired => "EXPIRED",
            Self::Reconciling => "RECONCILING",
        }
    }

    pub fn parse_strict(raw: &str) -> Result<Self> {
        let trimmed = raw.trim().to_ascii_uppercase();
        if trimmed == "SKIPPED" {
            return Err(ResearchError::new(
                ResearchErrorCode::SkippedNotAdmissible,
                "scheduler SKIPPED status is never admissible for research steps",
            )
            .into());
        }
        match trimmed.as_str() {
            "PLANNED" => Ok(Self::Planned),
            "LEASED" => Ok(Self::Leased),
            "RUNNING" => Ok(Self::Running),
            "STAGED" => Ok(Self::Staged),
            "ADMITTED" => Ok(Self::Admitted),
            "FAILED" => Ok(Self::Failed),
            "CANCELLED" => Ok(Self::Cancelled),
            "EXPIRED" => Ok(Self::Expired),
            "RECONCILING" => Ok(Self::Reconciling),
            _ => Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!("unknown research step state `{raw}`"),
            )
            .into()),
        }
    }
}

/// Verify that a raw status string satisfies required receipt admission (`ADMITTED` only; never `SKIPPED`).
pub fn assert_receipt_status_admissible(raw_status: &str) -> Result<()> {
    let parsed = ResearchStepState::parse_strict(raw_status)?;
    if parsed != ResearchStepState::Admitted {
        return Err(ResearchError::new(
            ResearchErrorCode::ReceiptIncomplete,
            format!(
                "step state `{}` does not satisfy ADMITTED receipt requirement",
                parsed.as_str()
            ),
        )
        .into());
    }
    Ok(())
}

/// Active lease handle carrying the monotonic fencing epoch for a single trial attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchLease {
    pub attempt_id: String,
    pub study_digest: String,
    pub trial_id: String,
    pub attempt_num: u32,
    pub worker_id: String,
    pub lease_epoch: u64,
    pub expires_at: DateTime<Utc>,
}

/// Effect lifecycle state inside the reservation accounting store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EffectStatus {
    Reserved,
    Reconciling,
    Settled,
    Cancelled,
}

impl EffectStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "RESERVED",
            Self::Reconciling => "RECONCILING",
            Self::Settled => "SETTLED",
            Self::Cancelled => "CANCELLED",
        }
    }

    fn parse_db(raw: &str) -> Result<Self> {
        match raw {
            "RESERVED" => Ok(Self::Reserved),
            "RECONCILING" => Ok(Self::Reconciling),
            "SETTLED" => Ok(Self::Settled),
            "CANCELLED" => Ok(Self::Cancelled),
            other => bail!("corrupted effect status `{other}` in research control store"),
        }
    }
}

/// Request to reserve worst-case budget and GPU capacity before executing an idempotent effect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectReservationRequest {
    pub tenant: String,
    pub study_digest: String,
    pub operation_id: String,
    pub request_digest: String,
    pub provider: String,
    pub worst_case_minor_units: u64,
    pub worst_case_gpu_secs: u64,
}

/// Persisted effect reservation receipt returned idempotently on retries with the same digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectReservationReceipt {
    pub tenant: String,
    pub study_digest: String,
    pub operation_id: String,
    pub request_digest: String,
    pub provider: String,
    pub external_id: Option<String>,
    pub status: EffectStatus,
    pub currency: String,
    pub reserved_minor_units: u64,
    pub settled_minor_units: u64,
    pub reserved_gpu_secs: u64,
    pub settled_gpu_secs: u64,
    pub receipt_json: Option<String>,
    pub replayed: bool,
}

/// Current budget accounting snapshot for a frozen study.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetAccountingSnapshot {
    pub currency: String,
    pub paid_allowed: bool,
    pub budget_limit_minor_units: u64,
    pub settled_minor_units: u64,
    pub outstanding_minor_units: u64,
    pub remaining_minor_units: u64,
    pub gpu_limit_secs: u64,
    pub settled_gpu_secs: u64,
    pub outstanding_gpu_secs: u64,
    pub remaining_gpu_secs: u64,
}

/// Diagnostic submission persisted when a stale-epoch worker attempts to commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleDiagnosticRecord {
    pub diag_id: String,
    pub attempt_id: String,
    pub worker_id: String,
    pub stale_epoch: u64,
    pub payload_json: String,
    pub recorded_at: String,
}

/// Outbox entry committed atomically alongside an `ADMITTED` receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchOutboxItem {
    pub outbox_id: String,
    pub attempt_id: String,
    pub kind: String,
    pub payload_json: String,
    pub acked: bool,
}

/// Durable SQLite control store for research studies, CAS leases, effect reservations, and outbox.
pub struct ResearchControlStore {
    conn: Mutex<Connection>,
}

impl ResearchControlStore {
    /// Open or initialize a durable SQLite control store at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_private_dir(parent)?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("failed opening research control db {}", db_path.display()))?;
        Self::init_connection(conn)
    }

    /// Open an isolated in-memory SQLite control store (useful for deterministic verification).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed opening in-memory research control db")?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .context("failed setting WAL mode on research control db")?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .context("failed enabling foreign_keys on research control db")?;
        conn.pragma_update(None, "busy_timeout", 5000)
            .context("failed setting busy_timeout on research control db")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS research_studies (
                study_digest TEXT PRIMARY KEY,
                tenant TEXT NOT NULL,
                study_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                manifest_json TEXT NOT NULL,
                frozen_at TEXT NOT NULL,
                UNIQUE(tenant, study_id, revision)
            );
            CREATE TABLE IF NOT EXISTS research_budgets (
                tenant TEXT NOT NULL,
                study_digest TEXT NOT NULL,
                currency TEXT NOT NULL,
                paid_allowed INTEGER NOT NULL,
                budget_limit_minor_units INTEGER NOT NULL,
                gpu_limit_secs INTEGER NOT NULL,
                PRIMARY KEY(tenant, study_digest)
            );
            CREATE TABLE IF NOT EXISTS research_attempts (
                attempt_id TEXT PRIMARY KEY,
                tenant TEXT NOT NULL,
                study_digest TEXT NOT NULL,
                trial_id TEXT NOT NULL,
                attempt_num INTEGER NOT NULL,
                state TEXT NOT NULL,
                lease_owner TEXT,
                lease_epoch INTEGER NOT NULL DEFAULT 0,
                lease_expires_at TEXT,
                receipt_digest TEXT,
                receipt_json TEXT,
                updated_at TEXT NOT NULL,
                UNIQUE(study_digest, trial_id, attempt_num)
            );
            CREATE TABLE IF NOT EXISTS research_diagnostics (
                diag_id TEXT PRIMARY KEY,
                attempt_id TEXT NOT NULL,
                worker_id TEXT NOT NULL,
                stale_epoch INTEGER NOT NULL,
                payload_json TEXT NOT NULL,
                recorded_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS research_effects (
                tenant TEXT NOT NULL,
                operation_id TEXT NOT NULL,
                study_digest TEXT NOT NULL,
                request_digest TEXT NOT NULL,
                provider TEXT NOT NULL,
                external_id TEXT,
                status TEXT NOT NULL,
                currency TEXT NOT NULL,
                reserved_minor_units INTEGER NOT NULL,
                settled_minor_units INTEGER NOT NULL,
                reserved_gpu_secs INTEGER NOT NULL,
                settled_gpu_secs INTEGER NOT NULL,
                receipt_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY(tenant, operation_id)
            );
            CREATE TABLE IF NOT EXISTS research_outbox (
                outbox_id TEXT PRIMARY KEY,
                tenant TEXT NOT NULL,
                attempt_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                acked INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );",
        )
        .context("failed initializing research control store schema")?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Persist a verified frozen study manifest and initialize all `PLANNED` trial rows and budget policy.
    pub fn register_frozen_study(&self, manifest: &FrozenStudyManifest, now: DateTime<Utc>) -> Result<()> {
        manifest.verify_frozen_integrity()?;
        let manifest_json = serde_json::to_string(manifest).context("failed serializing frozen study manifest")?;
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("failed starting study registration transaction")?;

        let existing: Option<String> = tx
            .query_row(
                "SELECT study_digest FROM research_studies WHERE tenant = ?1 AND study_id = ?2 AND revision = ?3",
                params![
                    manifest.draft.tenant,
                    manifest.draft.study_id,
                    i64::from(manifest.draft.revision)
                ],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing_digest) = existing {
            if existing_digest == manifest.study_digest {
                tx.commit()?;
                return Ok(());
            }
            return Err(ResearchError::new(
                ResearchErrorCode::ImmutableViolation,
                "frozen study revision already registered with a different study_digest",
            )
            .with_mismatch(existing_digest, manifest.study_digest.clone())
            .into());
        }

        tx.execute(
            "INSERT INTO research_studies (study_digest, tenant, study_id, revision, manifest_json, frozen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                manifest.study_digest,
                manifest.draft.tenant,
                manifest.draft.study_id,
                i64::from(manifest.draft.revision),
                manifest_json,
                manifest.frozen_at,
            ],
        )?;
        tx.execute(
            "INSERT INTO research_budgets (
                tenant, study_digest, currency, paid_allowed, budget_limit_minor_units, gpu_limit_secs
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                manifest.draft.tenant,
                manifest.study_digest,
                manifest.draft.budget.currency,
                i64::from(manifest.draft.budget.paid_allowed),
                i64::try_from(manifest.draft.budget.max_cost_minor_units).unwrap_or(i64::MAX),
                i64::try_from(manifest.draft.budget.max_gpu_seconds).unwrap_or(i64::MAX),
            ],
        )?;
        for trial in &manifest.expected_trials {
            let attempt_id = format!("{}:{}:1", manifest.study_digest, trial.trial_id);
            tx.execute(
                "INSERT INTO research_attempts (
                    attempt_id, tenant, study_digest, trial_id, attempt_num, state, lease_epoch, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 1, 'PLANNED', 0, ?5)",
                params![
                    attempt_id,
                    manifest.draft.tenant,
                    manifest.study_digest,
                    trial.trial_id,
                    now.to_rfc3339(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically claim a trial lease using compare-and-swap on state/expiry, advancing `lease_epoch`.
    pub fn claim_trial_lease(
        &self,
        study_digest: &str,
        trial_id: &str,
        attempt_num: u32,
        worker_id: &str,
        ttl_secs: u64,
        now: DateTime<Utc>,
    ) -> Result<Option<ResearchLease>> {
        if worker_id.trim().is_empty() || ttl_secs == 0 || attempt_num == 0 {
            bail!("claim_trial_lease requires non-empty worker_id, ttl_secs > 0, and attempt_num >= 1");
        }
        let expires_at = plus_secs(now, ttl_secs);
        let attempt_id = format!("{study_digest}:{trial_id}:{attempt_num}");
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let existing: Option<(String, Option<String>, i64)> = tx
            .query_row(
                "SELECT state, lease_expires_at, lease_epoch FROM research_attempts WHERE attempt_id = ?1",
                params![attempt_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let Some((state_raw, expires_raw, current_epoch)) = existing else {
            return Ok(None);
        };
        let state = ResearchStepState::parse_strict(&state_raw)?;
        let can_claim = match state {
            ResearchStepState::Planned | ResearchStepState::Expired => true,
            ResearchStepState::Leased | ResearchStepState::Running => expires_raw
                .as_deref()
                .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
                .is_none_or(|exp| exp.with_timezone(&Utc) < now),
            ResearchStepState::Staged
            | ResearchStepState::Admitted
            | ResearchStepState::Failed
            | ResearchStepState::Cancelled
            | ResearchStepState::Reconciling => false,
        };
        if !can_claim {
            return Ok(None);
        }

        let next_epoch = current_epoch.saturating_add(1);
        let changed = tx.execute(
            "UPDATE research_attempts
             SET state = 'LEASED', lease_owner = ?1, lease_epoch = ?2, lease_expires_at = ?3, updated_at = ?4
             WHERE attempt_id = ?5 AND lease_epoch = ?6",
            params![
                worker_id,
                next_epoch,
                expires_at.to_rfc3339(),
                now.to_rfc3339(),
                attempt_id,
                current_epoch,
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(ResearchLease {
            attempt_id,
            study_digest: study_digest.to_owned(),
            trial_id: trial_id.to_owned(),
            attempt_num,
            worker_id: worker_id.to_owned(),
            lease_epoch: u64::try_from(next_epoch).unwrap_or(0),
            expires_at,
        }))
    }

    /// Renew an active lease without changing its fencing epoch; fails closed if expired or superseded.
    pub fn renew_lease(
        &self,
        lease: &ResearchLease,
        ttl_secs: u64,
        now: DateTime<Utc>,
    ) -> Result<Option<ResearchLease>> {
        let expires_at = plus_secs(now, ttl_secs);
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE research_attempts
             SET lease_expires_at = ?1, updated_at = ?2
             WHERE attempt_id = ?3 AND lease_owner = ?4 AND lease_epoch = ?5
               AND state IN ('LEASED', 'RUNNING', 'STAGED')
               AND lease_expires_at >= ?2",
            params![
                expires_at.to_rfc3339(),
                now.to_rfc3339(),
                lease.attempt_id,
                lease.worker_id,
                i64::try_from(lease.lease_epoch).unwrap_or(i64::MAX),
            ],
        )?;
        tx.commit()?;
        Ok((changed > 0).then(|| ResearchLease {
            expires_at,
            ..lease.clone()
        }))
    }

    /// Transition a `LEASED` attempt to `RUNNING` under exact `(lease_owner, lease_epoch)` fencing.
    pub fn transition_running(&self, lease: &ResearchLease, now: DateTime<Utc>) -> Result<bool> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE research_attempts
             SET state = 'RUNNING', updated_at = ?1
             WHERE attempt_id = ?2 AND lease_owner = ?3 AND lease_epoch = ?4
               AND state IN ('LEASED', 'RUNNING')
               AND lease_expires_at >= ?1",
            params![
                now.to_rfc3339(),
                lease.attempt_id,
                lease.worker_id,
                i64::try_from(lease.lease_epoch).unwrap_or(i64::MAX),
            ],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Stage an attempt receipt under exact fencing epoch prior to final admission.
    pub fn stage_attempt(&self, lease: &ResearchLease, receipt_digest: &str, now: DateTime<Utc>) -> Result<bool> {
        if !is_lower_hex_64(receipt_digest) {
            bail!("receipt_digest must be 64-char lowercase hex");
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE research_attempts
             SET state = 'STAGED', receipt_digest = ?1, updated_at = ?2
             WHERE attempt_id = ?3 AND lease_owner = ?4 AND lease_epoch = ?5
               AND state IN ('LEASED', 'RUNNING', 'STAGED')
               AND lease_expires_at >= ?2",
            params![
                receipt_digest,
                now.to_rfc3339(),
                lease.attempt_id,
                lease.worker_id,
                i64::try_from(lease.lease_epoch).unwrap_or(i64::MAX),
            ],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Commit an `ADMITTED` receipt and outbox notification in one atomic transaction.
    ///
    /// If the caller's `lease_epoch` is stale or the lease has expired/been superseded, the payload
    /// is routed into `research_diagnostics` and an error (`LEASE_EXPIRED`) is returned — a stale
    /// worker can NEVER commit `ADMITTED`.
    pub fn commit_admitted_receipt(
        &self,
        lease: &ResearchLease,
        receipt_digest: &str,
        receipt_json: &str,
        outbox_kind: &str,
        outbox_payload: &str,
        now: DateTime<Utc>,
    ) -> Result<ResearchOutboxItem> {
        if !is_lower_hex_64(receipt_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "receipt_digest must be 64-char lowercase hex",
            )
            .into());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let row: Option<(String, String, Option<String>, i64, Option<String>)> = tx
            .query_row(
                "SELECT tenant, state, lease_owner, lease_epoch, lease_expires_at
                 FROM research_attempts WHERE attempt_id = ?1",
                params![lease.attempt_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((tenant, state_raw, owner_opt, current_epoch_i64, expires_raw)) = row else {
            return Err(ResearchError::new(
                ResearchErrorCode::ReceiptIncomplete,
                format!("unknown attempt `{}`", lease.attempt_id),
            )
            .into());
        };

        let current_epoch = u64::try_from(current_epoch_i64).unwrap_or(0);
        let state = ResearchStepState::parse_strict(&state_raw)?;
        let unexpired = expires_raw
            .as_deref()
            .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
            .is_some_and(|exp| exp.with_timezone(&Utc) >= now);
        let holder_matches = owner_opt.as_deref() == Some(lease.worker_id.as_str())
            && current_epoch == lease.lease_epoch
            && unexpired
            && matches!(
                state,
                ResearchStepState::Leased | ResearchStepState::Running | ResearchStepState::Staged
            );

        if !holder_matches {
            let diag_id = format!("diag-{}", uuid::Uuid::new_v4().simple());
            tx.execute(
                "INSERT INTO research_diagnostics (diag_id, attempt_id, worker_id, stale_epoch, payload_json, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    diag_id,
                    lease.attempt_id,
                    lease.worker_id,
                    i64::try_from(lease.lease_epoch).unwrap_or(i64::MAX),
                    receipt_json,
                    now.to_rfc3339(),
                ],
            )?;
            tx.commit()?;
            return Err(ResearchError::new(
                ResearchErrorCode::LeaseExpired,
                format!(
                    "stale worker `{}` with epoch {} routed to diagnostics; active epoch is {} (state={})",
                    lease.worker_id,
                    lease.lease_epoch,
                    current_epoch,
                    state.as_str()
                ),
            )
            .with_mismatch(current_epoch.to_string(), lease.lease_epoch.to_string())
            .with_evidence_ref(diag_id)
            .into());
        }

        tx.execute(
            "UPDATE research_attempts
             SET state = 'ADMITTED', receipt_digest = ?1, receipt_json = ?2,
                 lease_owner = NULL, lease_expires_at = NULL, updated_at = ?3
             WHERE attempt_id = ?4 AND lease_epoch = ?5",
            params![
                receipt_digest,
                receipt_json,
                now.to_rfc3339(),
                lease.attempt_id,
                current_epoch_i64,
            ],
        )?;
        let outbox_id = format!("obx-{}", uuid::Uuid::new_v4().simple());
        tx.execute(
            "INSERT INTO research_outbox (outbox_id, tenant, attempt_id, kind, payload_json, acked, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![
                outbox_id,
                tenant,
                lease.attempt_id,
                outbox_kind,
                outbox_payload,
                now.to_rfc3339(),
            ],
        )?;
        tx.commit()?;
        Ok(ResearchOutboxItem {
            outbox_id,
            attempt_id: lease.attempt_id.clone(),
            kind: outbox_kind.to_owned(),
            payload_json: outbox_payload.to_owned(),
            acked: false,
        })
    }

    /// Acknowledge an outbox item only after its backing attempt is `ADMITTED`.
    pub fn ack_outbox(&self, outbox_id: &str) -> Result<bool> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE research_outbox SET acked = 1
             WHERE outbox_id = ?1
               AND EXISTS (
                   SELECT 1 FROM research_attempts a
                   WHERE a.attempt_id = research_outbox.attempt_id AND a.state = 'ADMITTED'
               )",
            params![outbox_id],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Reserve budget and GPU allocation for an idempotent effect BEFORE external dispatch.
    ///
    /// - Replaying `(tenant, operation_id)` with the same `request_digest` returns the existing
    ///   receipt without double-charging.
    /// - Replaying `(tenant, operation_id)` with a different `request_digest` fails with
    ///   `IDEMPOTENCY_CONFLICT`.
    /// - Enforces `settled + outstanding + worst_case_new <= budget_limit` (default paid limit = 0).
    pub fn reserve_effect(
        &self,
        req: &EffectReservationRequest,
        workspace_cost_cap: Option<(&CostConfig, &Path)>,
        now: DateTime<Utc>,
    ) -> Result<EffectReservationReceipt> {
        if req.tenant.trim().is_empty()
            || req.operation_id.trim().is_empty()
            || req.provider.trim().is_empty()
            || !is_lower_hex_64(&req.request_digest)
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "effect reservation requires non-empty tenant, operation_id, provider, and 64-hex request_digest",
            )
            .into());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        if let Some(existing) = load_effect_row(&tx, &req.tenant, &req.operation_id)? {
            if existing.request_digest == req.request_digest {
                tx.commit()?;
                return Ok(EffectReservationReceipt {
                    replayed: true,
                    ..existing
                });
            }
            return Err(ResearchError::new(
                ResearchErrorCode::IdempotencyConflict,
                format!(
                    "operation_id `{}` already exists with a different request_digest",
                    req.operation_id
                ),
            )
            .with_mismatch(existing.request_digest, req.request_digest.clone())
            .into());
        }

        let budget = load_budget_snapshot(&tx, &req.tenant, &req.study_digest)?;
        if !budget.paid_allowed && req.worst_case_minor_units > 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "paid operation rejected because paid_allowed is false (default paid budget = 0)",
            )
            .into());
        }
        if req.worst_case_gpu_secs > 0 && budget.gpu_limit_secs == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "GPU allocation rejected because study gpu_limit_secs is 0",
            )
            .into());
        }
        let projected_cost = budget
            .settled_minor_units
            .checked_add(budget.outstanding_minor_units)
            .and_then(|v| v.checked_add(req.worst_case_minor_units))
            .ok_or_else(|| ResearchError::new(ResearchErrorCode::BudgetExceeded, "cost arithmetic overflow"))?;
        if projected_cost > budget.budget_limit_minor_units {
            return Err(ResearchError::new(
                ResearchErrorCode::BudgetExceeded,
                format!(
                    "projected cost {} exceeds study budget limit {} {}",
                    projected_cost, budget.budget_limit_minor_units, budget.currency
                ),
            )
            .with_mismatch(budget.budget_limit_minor_units.to_string(), projected_cost.to_string())
            .into());
        }
        let projected_gpu = budget
            .settled_gpu_secs
            .checked_add(budget.outstanding_gpu_secs)
            .and_then(|v| v.checked_add(req.worst_case_gpu_secs))
            .ok_or_else(|| ResearchError::new(ResearchErrorCode::BudgetExceeded, "gpu arithmetic overflow"))?;
        if projected_gpu > budget.gpu_limit_secs {
            return Err(ResearchError::new(
                ResearchErrorCode::BudgetExceeded,
                format!(
                    "projected GPU seconds {} exceeds study limit {}",
                    projected_gpu, budget.gpu_limit_secs
                ),
            )
            .with_mismatch(budget.gpu_limit_secs.to_string(), projected_gpu.to_string())
            .into());
        }

        // Optional workspace cost tracker cross-check (1 cent = 10,000 micro-USD).
        if let Some((cost_cfg, workspace_dir)) = workspace_cost_cap
            && req.worst_case_minor_units > 0
            && budget.currency.eq_ignore_ascii_case("USD")
        {
            let remaining_micro = crate::cost::tracker::remaining_micro_usd_read_only(cost_cfg, workspace_dir)?;
            let needed_micro = req.worst_case_minor_units.saturating_mul(10_000);
            if needed_micro > remaining_micro {
                return Err(ResearchError::new(
                    ResearchErrorCode::BudgetExceeded,
                    "workspace CostTracker ceiling exceeded by research effect reservation",
                )
                .into());
            }
        }

        tx.execute(
            "INSERT INTO research_effects (
                tenant, operation_id, study_digest, request_digest, provider, external_id,
                status, currency, reserved_minor_units, settled_minor_units,
                reserved_gpu_secs, settled_gpu_secs, receipt_json, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, 'RESERVED', ?6, ?7, 0, ?8, 0, NULL, ?9, ?9)",
            params![
                req.tenant,
                req.operation_id,
                req.study_digest,
                req.request_digest,
                req.provider,
                budget.currency,
                i64::try_from(req.worst_case_minor_units).unwrap_or(i64::MAX),
                i64::try_from(req.worst_case_gpu_secs).unwrap_or(i64::MAX),
                now.to_rfc3339(),
            ],
        )?;
        let saved =
            load_effect_row(&tx, &req.tenant, &req.operation_id)?.context("newly inserted research effect missing")?;
        tx.commit()?;
        Ok(saved)
    }

    /// Move a reserved effect into `RECONCILING` when remote provider state is unknown.
    /// Worst-case reserved liability stays charged in `outstanding` until confirmed!
    pub fn mark_effect_reconciling(
        &self,
        tenant: &str,
        operation_id: &str,
        external_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<EffectReservationReceipt> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE research_effects
             SET status = 'RECONCILING', external_id = COALESCE(?1, external_id), updated_at = ?2
             WHERE tenant = ?3 AND operation_id = ?4 AND status IN ('RESERVED', 'RECONCILING')",
            params![external_id, now.to_rfc3339(), tenant, operation_id],
        )?;
        if changed == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::ProviderUnknown,
                format!("cannot mark effect `{operation_id}` reconciling (not found or already terminal)"),
            )
            .into());
        }
        let row = load_effect_row(&tx, tenant, operation_id)?.context("reconciling effect missing")?;
        tx.commit()?;
        Ok(row)
    }

    /// Confirm final provider settlement, recording actual cost and releasing unused reservation.
    pub fn settle_effect(
        &self,
        tenant: &str,
        operation_id: &str,
        actual_minor_units: u64,
        actual_gpu_secs: u64,
        external_id: Option<&str>,
        receipt_json: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<EffectReservationReceipt> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing = load_effect_row(&tx, tenant, operation_id)?
            .ok_or_else(|| anyhow::anyhow!("unknown effect `{operation_id}`"))?;
        if existing.status == EffectStatus::Settled {
            if existing.settled_minor_units == actual_minor_units && existing.settled_gpu_secs == actual_gpu_secs {
                tx.commit()?;
                return Ok(EffectReservationReceipt {
                    replayed: true,
                    ..existing
                });
            }
            return Err(ResearchError::new(
                ResearchErrorCode::IdempotencyConflict,
                "conflicting settlement amounts for already-settled effect",
            )
            .into());
        }
        if actual_minor_units > existing.reserved_minor_units || actual_gpu_secs > existing.reserved_gpu_secs {
            return Err(ResearchError::new(
                ResearchErrorCode::BudgetExceeded,
                "settled usage exceeds worst-case reserved liability",
            )
            .into());
        }
        tx.execute(
            "UPDATE research_effects
             SET status = 'SETTLED',
                 settled_minor_units = ?1,
                 settled_gpu_secs = ?2,
                 external_id = COALESCE(?3, external_id),
                 receipt_json = COALESCE(?4, receipt_json),
                 updated_at = ?5
             WHERE tenant = ?6 AND operation_id = ?7",
            params![
                i64::try_from(actual_minor_units).unwrap_or(i64::MAX),
                i64::try_from(actual_gpu_secs).unwrap_or(i64::MAX),
                external_id,
                receipt_json,
                now.to_rfc3339(),
                tenant,
                operation_id,
            ],
        )?;
        let row = load_effect_row(&tx, tenant, operation_id)?.context("settled effect missing")?;
        tx.commit()?;
        Ok(row)
    }

    /// Cancel an attempt, revoking its active lease and settling any irreducible cost cleanly.
    pub fn cancel_attempt_and_settle_irreducible(
        &self,
        attempt_id: &str,
        expected_epoch: Option<u64>,
        irreducible_effect: Option<(&str, &str, u64, u64)>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT state, lease_epoch FROM research_attempts WHERE attempt_id = ?1",
                params![attempt_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((state_raw, current_epoch_i64)) = row else {
            bail!("unknown attempt `{attempt_id}`");
        };
        let state = ResearchStepState::parse_strict(&state_raw)?;
        if state == ResearchStepState::Admitted {
            return Err(ResearchError::new(
                ResearchErrorCode::ImmutableViolation,
                "cannot cancel an already ADMITTED attempt",
            )
            .into());
        }
        let current_epoch = u64::try_from(current_epoch_i64).unwrap_or(0);
        if let Some(exp) = expected_epoch
            && exp != current_epoch
        {
            return Err(ResearchError::new(
                ResearchErrorCode::LeaseExpired,
                "cancel expected_epoch does not match active lease_epoch",
            )
            .with_mismatch(current_epoch.to_string(), exp.to_string())
            .into());
        }
        tx.execute(
            "UPDATE research_attempts
             SET state = 'CANCELLED', lease_owner = NULL, lease_expires_at = NULL,
                 lease_epoch = lease_epoch + 1, updated_at = ?1
             WHERE attempt_id = ?2",
            params![now.to_rfc3339(), attempt_id],
        )?;
        if let Some((tenant, operation_id, irreducible_minor, irreducible_gpu)) = irreducible_effect {
            let existing = load_effect_row(&tx, tenant, operation_id)?
                .ok_or_else(|| anyhow::anyhow!("unknown effect `{operation_id}` during cancellation"))?;
            if irreducible_minor > existing.reserved_minor_units || irreducible_gpu > existing.reserved_gpu_secs {
                return Err(ResearchError::new(
                    ResearchErrorCode::BudgetExceeded,
                    "irreducible cancellation cost exceeds reserved worst-case cost",
                )
                .into());
            }
            tx.execute(
                "UPDATE research_effects
                 SET status = 'CANCELLED', settled_minor_units = ?1, settled_gpu_secs = ?2, updated_at = ?3
                 WHERE tenant = ?4 AND operation_id = ?5",
                params![
                    i64::try_from(irreducible_minor).unwrap_or(i64::MAX),
                    i64::try_from(irreducible_gpu).unwrap_or(i64::MAX),
                    now.to_rfc3339(),
                    tenant,
                    operation_id,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Inspect current budget snapshot (`settled`, `outstanding` including `RECONCILING`, `remaining`).
    pub fn budget_snapshot(&self, tenant: &str, study_digest: &str) -> Result<BudgetAccountingSnapshot> {
        let conn = self.conn.lock();
        load_budget_snapshot(&conn, tenant, study_digest)
    }

    /// Inspect current attempt state.
    pub fn attempt_state(&self, attempt_id: &str) -> Result<Option<ResearchStepState>> {
        let conn = self.conn.lock();
        let raw: Option<String> = conn
            .query_row(
                "SELECT state FROM research_attempts WHERE attempt_id = ?1",
                params![attempt_id],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|s| ResearchStepState::parse_strict(&s)).transpose()
    }

    /// List stale-worker diagnostic submissions routed out of `ADMITTED`.
    pub fn list_diagnostics(&self, attempt_id: &str) -> Result<Vec<StaleDiagnosticRecord>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT diag_id, attempt_id, worker_id, stale_epoch, payload_json, recorded_at
             FROM research_diagnostics WHERE attempt_id = ?1 ORDER BY recorded_at ASC",
        )?;
        let rows = stmt
            .query_map(params![attempt_id], |r| {
                Ok(StaleDiagnosticRecord {
                    diag_id: r.get(0)?,
                    attempt_id: r.get(1)?,
                    worker_id: r.get(2)?,
                    stale_epoch: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                    payload_json: r.get(4)?,
                    recorded_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// List outbox rows for an attempt.
    pub fn list_outbox(&self, attempt_id: &str) -> Result<Vec<ResearchOutboxItem>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT outbox_id, attempt_id, kind, payload_json, acked
             FROM research_outbox WHERE attempt_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt
            .query_map(params![attempt_id], |r| {
                Ok(ResearchOutboxItem {
                    outbox_id: r.get(0)?,
                    attempt_id: r.get(1)?,
                    kind: r.get(2)?,
                    payload_json: r.get(3)?,
                    acked: r.get::<_, i64>(4)? != 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn load_effect_row(conn: &Connection, tenant: &str, operation_id: &str) -> Result<Option<EffectReservationReceipt>> {
    let raw = conn
        .query_row(
            "SELECT tenant, study_digest, operation_id, request_digest, provider, external_id,
                    status, currency, reserved_minor_units, settled_minor_units,
                    reserved_gpu_secs, settled_gpu_secs, receipt_json
             FROM research_effects WHERE tenant = ?1 AND operation_id = ?2",
            params![tenant, operation_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, Option<String>>(12)?,
                ))
            },
        )
        .optional()?;
    raw.map(|row| {
        Ok(EffectReservationReceipt {
            tenant: row.0,
            study_digest: row.1,
            operation_id: row.2,
            request_digest: row.3,
            provider: row.4,
            external_id: row.5,
            status: EffectStatus::parse_db(&row.6)?,
            currency: row.7,
            reserved_minor_units: u64::try_from(row.8).unwrap_or(0),
            settled_minor_units: u64::try_from(row.9).unwrap_or(0),
            reserved_gpu_secs: u64::try_from(row.10).unwrap_or(0),
            settled_gpu_secs: u64::try_from(row.11).unwrap_or(0),
            receipt_json: row.12,
            replayed: false,
        })
    })
    .transpose()
}

fn load_budget_snapshot(conn: &Connection, tenant: &str, study_digest: &str) -> Result<BudgetAccountingSnapshot> {
    let (currency, paid_allowed_i64, limit_minor_i64, limit_gpu_i64): (String, i64, i64, i64) = conn
        .query_row(
            "SELECT currency, paid_allowed, budget_limit_minor_units, gpu_limit_secs
             FROM research_budgets WHERE tenant = ?1 AND study_digest = ?2",
            params![tenant, study_digest],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .with_context(|| format!("missing registered study budget for tenant `{tenant}` study `{study_digest}`"))?;

    let (settled_minor_i64, outstanding_minor_i64, settled_gpu_i64, outstanding_gpu_i64): (i64, i64, i64, i64) = conn
        .query_row(
        "SELECT
                COALESCE(SUM(CASE WHEN status IN ('SETTLED', 'CANCELLED') THEN settled_minor_units ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status IN ('RESERVED', 'RECONCILING') THEN reserved_minor_units ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status IN ('SETTLED', 'CANCELLED') THEN settled_gpu_secs ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status IN ('RESERVED', 'RECONCILING') THEN reserved_gpu_secs ELSE 0 END), 0)
             FROM research_effects WHERE tenant = ?1 AND study_digest = ?2",
        params![tenant, study_digest],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;

    let budget_limit_minor_units = u64::try_from(limit_minor_i64).unwrap_or(0);
    let settled_minor_units = u64::try_from(settled_minor_i64).unwrap_or(0);
    let outstanding_minor_units = u64::try_from(outstanding_minor_i64).unwrap_or(0);
    let gpu_limit_secs = u64::try_from(limit_gpu_i64).unwrap_or(0);
    let settled_gpu_secs = u64::try_from(settled_gpu_i64).unwrap_or(0);
    let outstanding_gpu_secs = u64::try_from(outstanding_gpu_i64).unwrap_or(0);

    Ok(BudgetAccountingSnapshot {
        currency,
        paid_allowed: paid_allowed_i64 != 0,
        budget_limit_minor_units,
        settled_minor_units,
        outstanding_minor_units,
        remaining_minor_units: budget_limit_minor_units
            .saturating_sub(settled_minor_units.saturating_add(outstanding_minor_units)),
        gpu_limit_secs,
        settled_gpu_secs,
        outstanding_gpu_secs,
        remaining_gpu_secs: gpu_limit_secs.saturating_sub(settled_gpu_secs.saturating_add(outstanding_gpu_secs)),
    })
}

fn plus_secs(now: DateTime<Utc>, secs: u64) -> DateTime<Utc> {
    TimeDelta::try_seconds(i64::try_from(secs).unwrap_or(i64::MAX))
        .and_then(|d| now.checked_add_signed(d))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::research::protocol::tests::sample_study_draft;

    const REQ_DIGEST_1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const REQ_DIGEST_2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const RECEIPT_DIGEST: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    #[test]
    fn t_b2_04_pos_idempotent_replay_reconciling_liability_and_cancellation() {
        let store = ResearchControlStore::open_in_memory().expect("in-memory store");
        let now = DateTime::parse_from_rfc3339("2026-12-15T12:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let mut draft = sample_study_draft();
        draft.budget.paid_allowed = true;
        draft.budget.max_cost_minor_units = 1_000;
        draft.budget.max_gpu_seconds = 600;
        let frozen = draft.freeze("2026-12-15T12:00:00Z", None, None).expect("freeze");
        store.register_frozen_study(&frozen, now).expect("register study");

        // 1. Reserve effect and replay identically -> single charge, replayed=true.
        let req = EffectReservationRequest {
            tenant: frozen.draft.tenant.clone(),
            study_digest: frozen.study_digest.clone(),
            operation_id: "op-gpu-1".to_owned(),
            request_digest: REQ_DIGEST_1.to_owned(),
            provider: "vast".to_owned(),
            worst_case_minor_units: 700,
            worst_case_gpu_secs: 400,
        };
        let first = store.reserve_effect(&req, None, now).expect("reserve");
        assert!(!first.replayed);
        let replay = store.reserve_effect(&req, None, now).expect("idempotent replay");
        assert!(replay.replayed);
        assert_eq!(replay.reserved_minor_units, 700);

        // 2. Move to RECONCILING -> full 700 worst-case liability stays locked, blocking another 400 spend!
        store
            .mark_effect_reconciling(&req.tenant, &req.operation_id, Some("ext-vast-9"), now)
            .expect("reconciling");
        let snap = store
            .budget_snapshot(&req.tenant, &frozen.study_digest)
            .expect("snapshot");
        assert_eq!(snap.outstanding_minor_units, 700);
        assert_eq!(snap.remaining_minor_units, 300);

        let second_req = EffectReservationRequest {
            operation_id: "op-gpu-2".to_owned(),
            worst_case_minor_units: 400,
            worst_case_gpu_secs: 100,
            ..req.clone()
        };
        assert!(
            store.reserve_effect(&second_req, None, now).is_err(),
            "RECONCILING liability must block over-budget new reservation"
        );

        // 3. Settle confirmed actual cost (350) -> releases unused 350 so 400 now fits!
        store
            .settle_effect(&req.tenant, &req.operation_id, 350, 200, Some("ext-vast-9"), None, now)
            .expect("settle");
        let after_settle = store
            .budget_snapshot(&req.tenant, &frozen.study_digest)
            .expect("after settle");
        assert_eq!(after_settle.settled_minor_units, 350);
        assert_eq!(after_settle.outstanding_minor_units, 0);
        assert_eq!(after_settle.remaining_minor_units, 650);

        store.reserve_effect(&second_req, None, now).expect("now fits");

        // 4. Cancel attempt -> revokes lease and settles irreducible cost cleanly.
        let trial_id = frozen.expected_trials[0].trial_id.clone();
        let lease = store
            .claim_trial_lease(&frozen.study_digest, &trial_id, 1, "worker-a", 60, now)
            .expect("claim")
            .expect("lease");
        store
            .cancel_attempt_and_settle_irreducible(
                &lease.attempt_id,
                Some(lease.lease_epoch),
                Some((&req.tenant, "op-gpu-2", 50, 10)),
                now,
            )
            .expect("cancel");
        assert_eq!(
            store.attempt_state(&lease.attempt_id).expect("state"),
            Some(ResearchStepState::Cancelled)
        );
        let final_snap = store
            .budget_snapshot(&req.tenant, &frozen.study_digest)
            .expect("final snap");
        assert_eq!(final_snap.settled_minor_units, 400);
        assert_eq!(final_snap.outstanding_minor_units, 0);
    }

    #[test]
    fn t_b2_04_neg_blocks_stale_worker_conflict_key_unauthorized_paid_and_skipped() {
        let store = ResearchControlStore::open_in_memory().expect("store");
        let t0 = DateTime::parse_from_rfc3339("2026-12-15T12:00:00Z")
            .expect("t0")
            .with_timezone(&Utc);
        let frozen = sample_study_draft()
            .freeze("2026-12-15T12:00:00Z", None, None)
            .expect("freeze");
        store.register_frozen_study(&frozen, t0).expect("register");

        // 1. Default paid_allowed=false rejects paid spend and unauthorized GPU rental.
        let paid_req = EffectReservationRequest {
            tenant: frozen.draft.tenant.clone(),
            study_digest: frozen.study_digest.clone(),
            operation_id: "op-paid".to_owned(),
            request_digest: REQ_DIGEST_1.to_owned(),
            provider: "vast".to_owned(),
            worst_case_minor_units: 1,
            worst_case_gpu_secs: 0,
        };
        assert!(store.reserve_effect(&paid_req, None, t0).is_err());

        // 2. Same operation_id with different request_digest fails with conflict.
        let free_req = EffectReservationRequest {
            worst_case_minor_units: 0,
            worst_case_gpu_secs: 0,
            provider: "local".to_owned(),
            ..paid_req
        };
        store.reserve_effect(&free_req, None, t0).expect("free local ok");
        let conflict_req = EffectReservationRequest {
            request_digest: REQ_DIGEST_2.to_owned(),
            ..free_req
        };
        let conflict_err = store
            .reserve_effect(&conflict_req, None, t0)
            .expect_err("different digest must conflict");
        assert!(conflict_err.to_string().contains("IDEMPOTENCY_CONFLICT"));

        // 3. Stale worker with expired epoch can ONLY write diagnostics, NEVER commit ADMITTED!
        let trial_id = frozen.expected_trials[0].trial_id.clone();
        let stale_lease = store
            .claim_trial_lease(&frozen.study_digest, &trial_id, 1, "worker-old", 30, t0)
            .expect("claim old")
            .expect("lease old");
        assert_eq!(stale_lease.lease_epoch, 1);

        let t_later = plus_secs(t0, 45);
        let fresh_lease = store
            .claim_trial_lease(&frozen.study_digest, &trial_id, 1, "worker-new", 60, t_later)
            .expect("reclaim")
            .expect("fresh lease");
        assert_eq!(fresh_lease.lease_epoch, 2);

        let stale_err = store
            .commit_admitted_receipt(
                &stale_lease,
                RECEIPT_DIGEST,
                "{\"from\":\"worker-old\"}",
                "trial.admitted",
                "{}",
                t_later,
            )
            .expect_err("stale worker must be fenced");
        assert!(stale_err.to_string().contains("LEASE_EXPIRED"));
        assert_eq!(store.list_diagnostics(&stale_lease.attempt_id).expect("diags").len(), 1);
        assert_ne!(
            store.attempt_state(&stale_lease.attempt_id).expect("state"),
            Some(ResearchStepState::Admitted)
        );

        // Fresh worker commits ADMITTED + outbox atomically, then ACKs.
        let obx = store
            .commit_admitted_receipt(
                &fresh_lease,
                RECEIPT_DIGEST,
                "{\"from\":\"worker-new\"}",
                "trial.admitted",
                "{\"ok\":true}",
                t_later,
            )
            .expect("fresh commit");
        assert!(store.ack_outbox(&obx.outbox_id).expect("ack"));
        assert_eq!(
            store.attempt_state(&fresh_lease.attempt_id).expect("state"),
            Some(ResearchStepState::Admitted)
        );

        // 4. Skipped status is never admissible.
        assert!(assert_receipt_status_admissible("skipped").is_err());
        assert!(assert_receipt_status_admissible("PLANNED").is_err());
        assert!(assert_receipt_status_admissible("ADMITTED").is_ok());
    }
}
