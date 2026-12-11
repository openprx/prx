//! Typed decision-plane mutations (SP-CDP-A 5.5 under D-040; CDP-12).
//!
//! The one mutation service of `[decision_engine]`: the CLI (`prx decision-engine
//! config`), init and onboarding (CDP-14) and the Gateway (CDP-15) all build
//! their change here, so the plan and the refusal text are the same on every
//! surface. [`CausalConfigService::mutate`] is pure; [`CausalConfigService::plan`]
//! turns its result into a [`ConfigPlan`] of the transaction layer, where the
//! one decision-backend check of `config::manage::validate` runs on every
//! plan, rollbacks included.
//!
//! - `SetBackend` also declares the model for `decision_endpoint` in
//!   `[[providers.models]]`, so no hand edit is needed (CDP 13.2). It only
//!   ever adds that operation (D-094 C-2): a model-scoped entry with its own
//!   list gains it; otherwise the model-scoped entry (existing, or new)
//!   lists the model's effective operations, those the selection check's
//!   catalog supports today (a provider-wide list, discovered metadata) and
//!   those a current selection of the model uses (D-102 H-1), plus
//!   `decision_endpoint`, because `operations` is a complete list and a
//!   shorter one would take the others away. Declarations are never
//!   removed: a declaration enables nothing by itself.
//! - `SetEngine` sets one key of the `[decision_engine]` allowlist, the
//!   turn limits `latency_budget_ms`, `token_ratio_limit` and
//!   `max_candidates` included
//!   ([`engine_setting`]); any other key, a secret-bearing key and the
//!   retired `apply-calibration` are refused with [`EngineKeyError`].
//! - `store_credential` stores a decision credential write-only under a new
//!   reference owned by the backend's provider, plans the reference in the
//!   same call and removes the new credential when the plan is refused
//!   (D-094 C-5): a removal that fails is part of the error. After a
//!   successful apply the previous decision credential of the same provider,
//!   now unreferenced, is removed; a removal that fails is part of the
//!   result. It is bound to the revision its caller saw (C-9): a caller's
//!   stale revision is refused before anything is stored, and without one
//!   the revision the call started from guards the apply. A credential left
//!   by a process that stopped in between is reported by
//!   [`orphaned_decision_credentials`] (`prx doctor`, and at startup).

use super::super::credentials::{CredentialReferenceError, CredentialReferences, CredentialStatus, SecretString};
use super::super::history::ConfigActor;
use super::super::transaction::{
    ApplyOptions, ConfigChange, ConfigPlan, ConfigTransactionError, ConfigTransactionOutcome, ConfigTransactions,
};
use crate::config::Config;
use crate::config::files::ConfigRevisionConflict;
use crate::config::schema::decision_engine::BackendKind;
use crate::config::schema::decision_engine::{BackendSelection, CredentialRefSetting, DecisionBackendConfig};
use crate::config::schema::{ModelOperationSetting, ProviderModelConfig};
use crate::providers::catalog::{ModelOperation, Support};

/// One change to the decision plane's configuration.
#[derive(Debug, Clone, PartialEq)]
pub enum CausalMutation {
    /// Choose the backend: its kind and, when given, its endpoint, pinned
    /// model, pinned snapshot (hosted kinds; D-043 C-8) and timeout. The
    /// model is declared for `decision_endpoint`. A kind that is not hosted
    /// clears the snapshot.
    SetBackend {
        kind: BackendKind,
        endpoint: Option<String>,
        model: Option<String>,
        pinned_snapshot: Option<String>,
        timeout_ms: Option<u32>,
    },
    /// Go back to `kind = "auto"` (the factory's order: a configured
    /// endpoint, else the builtin): clears the endpoint, model, pinned
    /// snapshot and credential reference, and turns remote processing off in
    /// the same plan. The stored credential is not deleted; it stays
    /// unreferenced and `prx doctor` lists it as an orphaned decision credential.
    ResetBackendToAuto,
    /// Allow or forbid decision state leaving this machine.
    SetRemote(bool),
    /// Set the credential reference (`""`, `"none"` or `cred-<name>`).
    SetCredentialRef(CredentialRefSetting),
    /// Set one allowlisted `[decision_engine]` key (`prx decision-engine
    /// config set`, the Gateway's `/api/decision-engine/config/*`).
    SetEngine(EngineSetting),
}

impl CausalMutation {
    /// Whether the mutation selects the decision backend: its kind, endpoint
    /// or model, through any entrypoint (`SetBackend` from setup, the
    /// allowlisted `backend.*` keys of `config set` and the Gateway).
    const fn selects_backend(&self) -> bool {
        match self {
            Self::SetBackend { .. } | Self::ResetBackendToAuto => true,
            Self::SetEngine(setting) => matches!(
                setting,
                EngineSetting::BackendKind(_) | EngineSetting::BackendEndpoint(_) | EngineSetting::BackendModel(_)
            ),
            Self::SetRemote(_) | Self::SetCredentialRef(_) => false,
        }
    }
}

/// One allowlisted `[decision_engine]` setting with its parsed value
/// (P2-R8). Backend settings change the effective engine backend.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineSetting {
    Enabled(bool),
    Mode(crate::config::schema::decision_engine::DecisionMode),
    PromptBudgetTokens(u32),
    Candidates(u32),
    TimeoutMs(u32),
    TelemetryCap(u32),
    ObserveQueue(u32),
    LatencyBudgetMs(u64),
    TokenRatioLimit(f32),
    MaxCandidates(u8),
    BackendKind(BackendSelection),
    BackendEndpoint(String),
    BackendModel(String),
    BackendPinnedSnapshot(String),
    BackendRemoteEnabled(bool),
    BackendTimeoutMs(u32),
    BackendMaxRequestBytes(u32),
    BackendMaxResponseBytes(u32),
    BackendFailureThreshold(u32),
    BackendCooldownSecs(u32),
}

impl EngineSetting {
    /// Whether the setting changes the backend.
    #[must_use]
    pub const fn is_backend(&self) -> bool {
        !matches!(
            self,
            Self::Enabled(_)
                | Self::Mode(_)
                | Self::PromptBudgetTokens(_)
                | Self::Candidates(_)
                | Self::TimeoutMs(_)
                | Self::TelemetryCap(_)
                | Self::ObserveQueue(_)
                | Self::LatencyBudgetMs(_)
                | Self::TokenRatioLimit(_)
                | Self::MaxCandidates(_)
        )
    }

    fn apply(&self, config: &mut Config) {
        let engine = &mut config.decision_engine;
        let backend = engine.backend.get_or_insert_with(DecisionBackendConfig::default);
        match self {
            Self::Enabled(value) => engine.enabled = *value,
            Self::Mode(value) => engine.mode = *value,
            Self::PromptBudgetTokens(value) => engine.prompt_budget_tokens = *value,
            Self::Candidates(value) => engine.candidates = *value,
            Self::TimeoutMs(value) => engine.timeout_ms = *value,
            Self::TelemetryCap(value) => engine.telemetry_cap = *value,
            Self::ObserveQueue(value) => engine.observe_queue = *value,
            Self::LatencyBudgetMs(value) => engine.latency_budget_ms = *value,
            Self::TokenRatioLimit(value) => engine.token_ratio_limit = *value,
            Self::MaxCandidates(value) => engine.max_candidates = *value,
            Self::BackendKind(value) => backend.kind = *value,
            Self::BackendEndpoint(value) => backend.endpoint.clone_from(value),
            Self::BackendModel(value) => backend.model.clone_from(value),
            Self::BackendPinnedSnapshot(value) => backend.pinned_snapshot.clone_from(value),
            Self::BackendRemoteEnabled(value) => backend.remote_enabled = *value,
            Self::BackendTimeoutMs(value) => backend.timeout_ms = *value,
            Self::BackendMaxRequestBytes(value) => backend.max_request_bytes = *value,
            Self::BackendMaxResponseBytes(value) => backend.max_response_bytes = *value,
            Self::BackendFailureThreshold(value) => backend.circuit_breaker.failure_threshold = *value,
            Self::BackendCooldownSecs(value) => backend.circuit_breaker.cooldown_secs = *value,
        }
    }
}

/// Why a `config set` key was refused. Credentials are set only through
/// `PUT /api/decision-engine/credential`; the message never echoes a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineKeyError {
    /// The key is not in the allowlist, names a credential or secret, or is
    /// the retired `apply-calibration`.
    #[error("decision_engine key `{key}` cannot be set here{hint}")]
    Refused { key: String, hint: &'static str },
    /// The value does not parse for the key.
    #[error("decision_engine key `{key}` takes {expected}")]
    InvalidValue { key: String, expected: &'static str },
}

/// Words that mark a credential or secret-bearing key.
const SECRET_WORDS: [&str; 7] = ["credential", "api_key", "apikey", "token", "secret", "password", "auth"];

/// The allowlisted setting `key` = `value` (P2-R8). Any other key, every
/// credential or secret-bearing key and `apply-calibration` are refused.
///
/// # Errors
///
/// [`EngineKeyError`] for a refused key or a value that does not parse.
pub fn engine_setting(key: &str, value: &str) -> Result<EngineSetting, EngineKeyError> {
    let normalized = key.trim().to_ascii_lowercase();
    let refused = |hint: &'static str| EngineKeyError::Refused {
        key: crate::providers::redact_endpoint_userinfo(key.trim())
            .chars()
            .take(64)
            .collect(),
        hint,
    };
    let value = value.trim();
    let invalid = |expected: &'static str| EngineKeyError::InvalidValue {
        key: normalized.clone(),
        expected,
    };
    let boolean = || value.parse::<bool>().map_err(|_| invalid("`true` or `false`"));
    let number = || value.parse::<u32>().map_err(|_| invalid("an unsigned integer"));
    Ok(match normalized.as_str() {
        "enabled" => EngineSetting::Enabled(boolean()?),
        "mode" => EngineSetting::Mode(match value {
            "pre" => crate::config::schema::decision_engine::DecisionMode::Pre,
            "post" => crate::config::schema::decision_engine::DecisionMode::Post,
            "both" => crate::config::schema::decision_engine::DecisionMode::Both,
            _ => return Err(invalid("`pre`, `post` or `both`")),
        }),
        "prompt_budget_tokens" => EngineSetting::PromptBudgetTokens(number()?),
        "candidates" => EngineSetting::Candidates(number()?),
        "timeout_ms" => EngineSetting::TimeoutMs(number()?),
        "telemetry_cap" => EngineSetting::TelemetryCap(number()?),
        "observe_queue" => EngineSetting::ObserveQueue(number()?),
        "latency_budget_ms" => {
            EngineSetting::LatencyBudgetMs(value.parse::<u64>().map_err(|_| invalid("an unsigned integer"))?)
        }
        "token_ratio_limit" => EngineSetting::TokenRatioLimit(
            value
                .parse::<f32>()
                .ok()
                .filter(|ratio| ratio.is_finite())
                .ok_or_else(|| invalid("a finite number"))?,
        ),
        "max_candidates" => {
            EngineSetting::MaxCandidates(value.parse::<u8>().map_err(|_| invalid("an integer from 0 to 255"))?)
        }
        "backend.kind" => EngineSetting::BackendKind(
            BackendSelection::try_from(value.to_string()).map_err(|_| invalid("a backend kind"))?,
        ),
        "backend.endpoint" => EngineSetting::BackendEndpoint(value.to_string()),
        "backend.model" => EngineSetting::BackendModel(value.to_string()),
        "backend.pinned_snapshot" => EngineSetting::BackendPinnedSnapshot(value.to_string()),
        "backend.remote_enabled" => EngineSetting::BackendRemoteEnabled(boolean()?),
        "backend.timeout_ms" => EngineSetting::BackendTimeoutMs(number()?),
        "backend.max_request_bytes" => EngineSetting::BackendMaxRequestBytes(number()?),
        "backend.max_response_bytes" => EngineSetting::BackendMaxResponseBytes(number()?),
        "backend.circuit_breaker.failure_threshold" => EngineSetting::BackendFailureThreshold(number()?),
        "backend.circuit_breaker.cooldown_secs" => EngineSetting::BackendCooldownSecs(number()?),
        "apply-calibration" | "apply_calibration" => {
            return Err(refused("; calibration from evaluation reports was removed"));
        }
        // The exact allowlist is matched first, so an allowlisted key whose
        // name contains a credential word (`prompt_budget_tokens`,
        // `token_ratio_limit`) is accepted; every other key is refused, a
        // credential or secret-bearing one with the credential route hint.
        _ if SECRET_WORDS.iter().any(|word| normalized.contains(word)) => {
            return Err(refused("; set credentials with PUT /api/decision-engine/credential"));
        }
        _ => return Err(refused("; it is not in the decision_engine allowlist")),
    })
}

/// Why a decision-plane change was refused. No message carries a secret.
#[derive(Debug, thiserror::Error)]
pub enum CausalMutationError {
    /// The resulting configuration is not valid.
    #[error("the decision plane change is refused: {0}")]
    Invalid(String),
    /// The selected backend's release catalog recommends a larger
    /// `latency_budget_ms` than the configured one. Backend selection never
    /// changes the budget: the operator raises it explicitly first.
    #[error(
        "the decision backend model `{model}` needs latency_budget_ms of at least {recommended} ms, but \
         {configured} ms is configured: raise latency_budget_ms first"
    )]
    LatencyBudgetBelowRecommendation {
        model: String,
        configured: u64,
        recommended: u64,
    },
    /// The credential could not be stored or referenced.
    #[error(transparent)]
    Credential(#[from] CredentialReferenceError),
    /// The transaction layer refused or failed.
    #[error(transparent)]
    Transaction(#[from] ConfigTransactionError),
    /// The change was refused, and the credential stored for it could not
    /// be removed: it stays in the store, unreferenced.
    #[error(
        "{cause}; the decision credential {id} stored for it could not be removed and stays unreferenced: {removal}"
    )]
    CredentialLeft {
        cause: Box<Self>,
        id: String,
        removal: CredentialReferenceError,
    },
}

/// What [`CausalConfigService::store_credential`] did.
#[derive(Debug)]
pub struct StoredCredential {
    /// The applied transaction.
    pub outcome: ConfigTransactionOutcome,
    /// The new credential reference.
    pub id: String,
    /// The previous decision credential, removed now that nothing
    /// references it.
    pub removed_previous: Option<String>,
    /// The previous decision credential that could not be removed, and why:
    /// it stays in the store, unreferenced.
    pub previous_left: Option<(String, CredentialReferenceError)>,
}

/// The name every decision credential starts with (`cred-decision-...`).
const DECISION_CREDENTIAL_PREFIX: &str = "decision-";

/// Whether `id` names a credential [`CausalConfigService::store_credential`]
/// created.
fn is_decision_credential(id: &str) -> bool {
    id.strip_prefix(super::super::credentials::REFERENCE_PREFIX)
        .is_some_and(|name| name.starts_with(DECISION_CREDENTIAL_PREFIX))
}

/// The decision credentials of `config`'s store that its decision backend
/// does not reference: left by a process that stopped between storing one
/// and applying its reference, or by a failed removal (D-094 C-5).
///
/// # Errors
///
/// When the credential store cannot be read.
pub fn orphaned_decision_credentials(config: &Config) -> Result<Vec<CredentialStatus>, CredentialReferenceError> {
    let referenced = match &crate::config::schema::decision_engine::effective_engine_backend(config).credential_ref {
        CredentialRefSetting::Profile(id) => Some(id.as_str()),
        CredentialRefSetting::Unset | CredentialRefSetting::None => None,
    };
    Ok(CredentialReferences::for_config(config)?
        .list()?
        .into_iter()
        .filter(|status| is_decision_credential(&status.id) && Some(status.id.as_str()) != referenced)
        .collect())
}

/// Remove the previous decision credential `previous` when nothing in the
/// stored files of `config` names it any more: every referrer is checked,
/// not only the decision backend (D-102 H-3). `Err` names it and says why it
/// was left.
fn release_previous(
    references: &CredentialReferences,
    config: &Config,
    previous: String,
) -> Result<String, (String, CredentialReferenceError)> {
    match super::super::service::credential_referrers(config, &previous) {
        Ok(referrers) if referrers.is_empty() => match references.remove(&previous) {
            Ok(_) => Ok(previous),
            Err(error) => Err((previous, error)),
        },
        Ok(referrers) => Err((
            previous,
            CredentialReferenceError::Store(format!("it is still referenced by {}", referrers.join(", "))),
        )),
        Err(error) => Err((previous, CredentialReferenceError::Store(error.to_string()))),
    }
}

/// `cause`, after removing the credential `id` stored for the refused
/// change; a removal that fails is part of the error.
fn compensate(references: &CredentialReferences, id: String, cause: CausalMutationError) -> CausalMutationError {
    match references.remove(&id) {
        Ok(_) => {
            tracing::warn!(id = %id, "the decision credential was removed: its change was refused");
            cause
        }
        Err(removal) => CausalMutationError::CredentialLeft {
            cause: Box::new(cause),
            id,
            removal,
        },
    }
}

/// The decision-plane mutation service over one configuration's
/// transaction layer.
#[derive(Debug, Clone)]
pub struct CausalConfigService {
    transactions: ConfigTransactions,
}

impl CausalConfigService {
    #[must_use]
    pub const fn new(transactions: ConfigTransactions) -> Self {
        Self { transactions }
    }

    /// `config` with `mutations` applied in order, normalized and
    /// validated. Nothing is read but, for `SetBackend`, the model metadata
    /// cache.
    ///
    /// # Errors
    ///
    /// [`CausalMutationError`] when a mutation is refused or the result is
    /// not a valid decision-plane configuration.
    pub fn mutate(config: &Config, mutations: &[CausalMutation]) -> Result<Config, CausalMutationError> {
        let mut next = config.clone();
        for mutation in mutations {
            apply_one(&mut next, mutation);
        }
        if mutations.iter().any(CausalMutation::selects_backend) {
            refuse_budget_below_recommendation(&next)?;
        }

        next.decision_engine
            .validate()
            .map_err(|error| CausalMutationError::Invalid(error.to_string()))?;
        Ok(next)
    }

    /// The plan of `mutations` over the desired configuration; nothing is
    /// written. The decision backend check runs when the plan is applied.
    ///
    /// # Errors
    ///
    /// [`CausalMutationError`] when a mutation is refused or the plan is
    /// invalid.
    pub async fn plan(&self, mutations: &[CausalMutation]) -> Result<ConfigPlan, CausalMutationError> {
        let desired = self.transactions.desired_config();
        let candidate = Self::mutate(&desired, mutations)?;
        Ok(self
            .transactions
            .plan(ConfigChange::Structured(Box::new(candidate)))
            .await?)
    }

    /// Store `secret` as a new credential reference of the configured
    /// backend's provider, and apply the configuration that references it
    /// (see the module documentation for what happens to the new and the
    /// previous credential, and the revision binding).
    ///
    /// # Errors
    ///
    /// [`CausalMutationError`] when no backend is configured, the caller's
    /// revision is stale, the credential cannot be stored, or the plan is
    /// refused or not applied ([`CausalMutationError::CredentialLeft`] when
    /// the credential stored for it could not be removed).
    pub async fn store_credential(
        &self,
        secret: SecretString,
        actor: ConfigActor,
        options: ApplyOptions<'_>,
    ) -> Result<StoredCredential, CausalMutationError> {
        let (desired, revision) = self.transactions.desired_with_revision();
        if let Some(expected) = options.expected_revision
            && revision.as_deref() != Some(expected)
        {
            return Err(ConfigTransactionError::Conflict(ConfigRevisionConflict {
                expected: expected.to_string(),
                actual: revision.unwrap_or_default(),
            })
            .into());
        }
        let backend = crate::config::schema::decision_engine::effective_engine_backend(&desired);
        let Some(selection) = crate::config::schema::decision_engine::configured_selection(backend) else {
            return Err(CausalMutationError::Invalid(
                "no decision backend that takes a credential is configured".to_string(),
            ));
        };
        let previous = match &backend.credential_ref {
            CredentialRefSetting::Profile(id) if is_decision_credential(id) => Some(id.clone()),
            _ => None,
        };
        let references = CredentialReferences::for_config(&desired)?;
        let name = format!(
            "{DECISION_CREDENTIAL_PREFIX}{}-{}",
            selection.kind.as_str().replace('_', "-"),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let id = references.set(&selection.provider, &name, secret.expose())?.id;
        drop(secret);
        let bound = ApplyOptions {
            expected_revision: options.expected_revision.or(revision.as_deref()),
            ..options
        };
        let applied = async {
            let plan = self
                .plan(&[CausalMutation::SetCredentialRef(CredentialRefSetting::Profile(
                    id.clone(),
                ))])
                .await?;
            Ok::<_, CausalMutationError>(self.transactions.apply(plan, actor, bound).await?)
        }
        .await;
        let outcome = match applied {
            Ok(outcome) => outcome,
            Err(cause) => return Err(compensate(&references, id, cause)),
        };
        let mut stored = StoredCredential {
            outcome,
            id,
            removed_previous: None,
            previous_left: None,
        };
        // The previous decision credential of the same provider is
        // unreferenced now: remove it, so rotations do not accumulate
        // secrets (D-094 C-5).
        if let Some(previous) = previous.filter(|previous| *previous != stored.id)
            && references.check_reference(&previous, &selection.provider).is_ok()
        {
            match release_previous(&references, &self.transactions.desired_config(), previous) {
                Ok(removed) => stored.removed_previous = Some(removed),
                Err(left) => stored.previous_left = Some(left),
            }
        }
        Ok(stored)
    }
}

/// `mutations` with the D-094 C-6 pairing: a switch to the builtin while
/// remote processing is on (in `config`, and not turned off by the
/// mutations themselves) also turns it off, first, in the same plan: the
/// decision check refuses the pair otherwise. Every surface plans through
/// it (`prx decision-engine config set`, the Gateway), so an equal change gives an equal
/// plan (V8.08).
#[must_use]
pub fn paired(config: &Config, mutations: Vec<CausalMutation>) -> Vec<CausalMutation> {
    let to_builtin = mutations.iter().any(|mutation| {
        matches!(
            mutation,
            CausalMutation::SetBackend {
                kind: BackendKind::Builtin,
                ..
            }
        )
    });
    let turns_remote = mutations
        .iter()
        .any(|mutation| matches!(mutation, CausalMutation::SetRemote(_)));
    if to_builtin
        && !turns_remote
        && crate::config::schema::decision_engine::effective_engine_backend(config).remote_enabled
    {
        std::iter::once(CausalMutation::SetRemote(false))
            .chain(mutations)
            .collect()
    } else {
        mutations
    }
}

/// The release catalog's `latency_budget_ms` recommendation for the backend a
/// `SetBackend` with `kind`, `endpoint` and `model` selects over `config`, if
/// the catalog has one.
#[must_use]
pub fn recommended_latency_budget(
    config: &Config,
    kind: BackendKind,
    endpoint: Option<&str>,
    model: Option<&str>,
) -> Option<u64> {
    let mut backend = crate::config::schema::decision_engine::effective_engine_backend(config).clone();
    backend.kind = BackendSelection::Fixed(kind);
    if let Some(endpoint) = endpoint {
        backend.endpoint = endpoint.trim().to_string();
    }
    if let Some(model) = model {
        backend.model = model.trim().to_string();
    }
    backend_recommendation(&backend)
}

/// The release catalog's `latency_budget_ms` recommendation for the model
/// `backend` selects, if the catalog has one.
fn backend_recommendation(backend: &DecisionBackendConfig) -> Option<u64> {
    let selection = crate::config::schema::decision_engine::configured_selection(backend)?;
    let catalog = crate::providers::catalog::ReleaseCatalog::embedded_ref().ok()?;
    catalog
        .model(
            &crate::providers::ProviderId::of(&selection.provider),
            backend.model.trim(),
        )?
        .transport
        .extra_latency_budget_ms
}

/// Refuse the resulting backend selection of `config` when its catalog
/// recommendation exceeds the configured `latency_budget_ms`, whether the
/// engine is on or off. Backend selection never changes the budget: the
/// operator raises it explicitly (in an earlier change, or in the same
/// one), and setup writes it explicitly (`with_recommended_latency_budget`).
///
/// # Errors
///
/// [`CausalMutationError::LatencyBudgetBelowRecommendation`] naming the
/// model and both values.
fn refuse_budget_below_recommendation(config: &Config) -> Result<(), CausalMutationError> {
    let backend = crate::config::schema::decision_engine::effective_engine_backend(config);
    let configured = config.decision_engine.latency_budget_ms;
    match backend_recommendation(backend) {
        Some(recommended) if configured < recommended => Err(CausalMutationError::LatencyBudgetBelowRecommendation {
            model: backend.model.trim().to_string(),
            configured,
            recommended,
        }),
        _ => Ok(()),
    }
}

/// Setup and onboarding only: `mutations` led by an explicit
/// `latency_budget_ms` = the catalog recommendation when a backend selection
/// in them recommends more than `config` has, so the operator's setup choice
/// writes the budget in the same transaction. The plain mutation API never
/// calls this and keeps refusing such a selection.
#[must_use]
pub fn with_recommended_latency_budget(config: &Config, mutations: Vec<CausalMutation>) -> Vec<CausalMutation> {
    let recommended = mutations
        .iter()
        .filter_map(|mutation| match mutation {
            CausalMutation::SetBackend {
                kind, endpoint, model, ..
            } => recommended_latency_budget(config, *kind, endpoint.as_deref(), model.as_deref()),
            _ => None,
        })
        .max();
    match recommended {
        Some(recommended) if recommended > config.decision_engine.latency_budget_ms => {
            std::iter::once(CausalMutation::SetEngine(EngineSetting::LatencyBudgetMs(recommended)))
                .chain(mutations)
                .collect()
        }
        _ => mutations,
    }
}

/// Apply one mutation to `config`.
///
/// A backend change starts from the effective engine backend (R55) and
/// writes `[decision_engine.backend]`, so the change is the one the engine
/// builds from. The latency recommendation is checked once on the result
/// ([`CausalConfigService::mutate`]).
fn apply_one(config: &mut Config, mutation: &CausalMutation) {
    let backend_change = matches!(
        mutation,
        CausalMutation::ResetBackendToAuto
            | CausalMutation::SetRemote(_)
            | CausalMutation::SetCredentialRef(_)
            | CausalMutation::SetBackend { .. }
    ) || matches!(mutation, CausalMutation::SetEngine(setting) if setting.is_backend());
    if backend_change {
        config.decision_engine.backend =
            Some(crate::config::schema::decision_engine::effective_engine_backend(config).clone());
    }
    match mutation {
        CausalMutation::SetEngine(setting) => setting.apply(config),
        CausalMutation::SetBackend {
            kind,
            endpoint,
            model,
            pinned_snapshot,
            timeout_ms,
        } => {
            let backend = config
                .decision_engine
                .backend
                .get_or_insert_with(DecisionBackendConfig::default);
            backend.kind = BackendSelection::Fixed(*kind);
            if let Some(snapshot) = pinned_snapshot {
                backend.pinned_snapshot = snapshot.trim().to_string();
            } else if !matches!(kind, BackendKind::TypeSafe | BackendKind::OpenRouter) {
                backend.pinned_snapshot.clear();
            }
            if let Some(endpoint) = endpoint {
                backend.endpoint = endpoint.trim().to_string();
            }
            if let Some(model) = model {
                backend.model = model.trim().to_string();
            }
            if let Some(timeout_ms) = timeout_ms {
                backend.timeout_ms = *timeout_ms;
            }
            if let Some(selection) = crate::config::schema::decision_engine::configured_selection(backend) {
                let model = backend.model.trim().to_string();
                if let Ok(catalog) = crate::providers::catalog::ReleaseCatalog::embedded_ref()
                    && let Some(entry) = catalog.model(&crate::providers::ProviderId::of(&selection.provider), &model)
                {
                    if pinned_snapshot.is_none()
                        && matches!(kind, BackendKind::TypeSafe | BackendKind::OpenRouter)
                        && let Some(snapshot) = &entry.pinned_snapshot
                    {
                        backend.pinned_snapshot.clone_from(snapshot);
                    }
                    if timeout_ms.is_none()
                        && let Some(recommended) = entry.transport.recommended_timeout_ms
                        && let Ok(recommended) = u32::try_from(recommended)
                    {
                        backend.timeout_ms = recommended;
                    }
                }
                declare_decision_model(config, &selection.provider, &model);
            }
        }
        CausalMutation::ResetBackendToAuto => {
            let backend = config
                .decision_engine
                .backend
                .get_or_insert_with(DecisionBackendConfig::default);
            backend.kind = BackendSelection::Auto;
            backend.endpoint.clear();
            backend.model.clear();
            backend.pinned_snapshot.clear();
            backend.credential_ref = CredentialRefSetting::Unset;
            backend.remote_enabled = false;
        }
        CausalMutation::SetRemote(remote) => {
            config
                .decision_engine
                .backend
                .get_or_insert_with(DecisionBackendConfig::default)
                .remote_enabled = *remote;
        }
        CausalMutation::SetCredentialRef(reference) => {
            config
                .decision_engine
                .backend
                .get_or_insert_with(DecisionBackendConfig::default)
                .credential_ref = reference.clone();
        }
    }
}
/// The setting that names `operation`.
const fn operation_setting(operation: ModelOperation) -> ModelOperationSetting {
    match operation {
        ModelOperation::Chat => ModelOperationSetting::Chat,
        ModelOperation::Embedding => ModelOperationSetting::Embedding,
        ModelOperation::DecisionEndpoint => ModelOperationSetting::DecisionEndpoint,
        ModelOperation::Rerank => ModelOperationSetting::Rerank,
        ModelOperation::ImageGeneration => ModelOperationSetting::ImageGeneration,
        ModelOperation::AudioGeneration => ModelOperationSetting::AudioGeneration,
        ModelOperation::VideoGeneration => ModelOperationSetting::VideoGeneration,
    }
}

/// Declare `model` of `provider` for `decision_endpoint` (see the module
/// documentation).
fn declare_decision_model(config: &mut Config, provider: &str, model: &str) {
    let identity = crate::providers::ProviderId::of(provider);
    let descriptor = crate::providers::selection::catalog_for(config).describe(&identity, model);
    // What the catalog supports, and what a current selection of this model
    // uses even without evidence (an operator's unverified chat selection of
    // a custom model, D-102 H-1): a shorter complete list would refuse it.
    let selected = super::super::validate::operations_selected_for(config, provider, model);
    let mut effective: Vec<ModelOperationSetting> = ModelOperation::ALL
        .into_iter()
        .filter(|operation| {
            matches!(descriptor.operation(*operation), Support::Supported) || selected.contains(operation)
        })
        .map(operation_setting)
        .collect();
    if !effective.contains(&ModelOperationSetting::DecisionEndpoint) {
        effective.push(ModelOperationSetting::DecisionEndpoint);
    }
    let same_provider = |entry: &ProviderModelConfig| crate::providers::ProviderId::of(&entry.provider) == identity;
    let models = &mut config.providers.models;
    if let Some(entry) = models.iter_mut().find(|entry| {
        same_provider(entry)
            && entry
                .model
                .as_deref()
                .is_some_and(|declared| declared.trim().eq_ignore_ascii_case(model))
    }) {
        match &mut entry.operations {
            Some(operations) if operations.contains(&ModelOperationSetting::DecisionEndpoint) => {}
            Some(operations) => operations.push(ModelOperationSetting::DecisionEndpoint),
            // No list of its own: the model's operations come from elsewhere,
            // and they stay (D-094 C-2).
            None => entry.operations = Some(effective),
        }
        return;
    }
    if let Ok(entry) = serde_json::from_value::<ProviderModelConfig>(serde_json::json!({
        "provider": provider,
        "model": model,
        "operations": effective,
    })) {
        models.push(entry);
    }
}

/// Minimum telemetry observations required before LCB threshold calibration proposes any mutation.
pub const MIN_CAUSAL_CALIBRATION_SAMPLES: usize = 12;

/// One neutral observation summary consumed by [`CausalConfigService::calibrate_thresholds_lcb`].
///
/// Kept free of `crate::decision_engine` types so `src/config` preserves its neutral-home boundary.
#[derive(Debug, Clone, PartialEq)]
pub struct CausalTelemetrySample {
    pub completed: bool,
    pub failed_or_refused: bool,
    pub duration_ms: u64,
    pub cost_micro_usd: Option<u64>,
    pub tool_count: usize,
    pub analysis_confidence: Option<f64>,
    pub candidate_count: Option<usize>,
}

/// Auditable L1 causal threshold calibration summary produced by Wilson/normal LCB estimation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CausalThresholdCalibrationReport {
    pub sample_count: usize,
    pub completed_rate_mean: f64,
    pub completed_rate_lcb: f64,
    pub confidence_lcb: Option<f64>,
    pub p90_duration_ms: u64,
    pub current_latency_budget_ms: u64,
    pub recommended_latency_budget_ms: u64,
    pub current_timeout_ms: u32,
    pub recommended_timeout_ms: u32,
    pub current_token_ratio_limit: f32,
    pub recommended_token_ratio_limit: f32,
    pub current_candidates: u32,
    pub recommended_candidates: u32,
    pub current_max_candidates: u8,
    pub recommended_max_candidates: u8,
    pub changed_keys: Vec<String>,
    pub rationale: Vec<String>,
}

/// Wilson score one-sided lower confidence bound (`z = 1.96` -> ~97.5% one-sided / 95% two-sided interval).
#[must_use]
pub fn wilson_lower_confidence_bound(successes: usize, total: usize, z: f64) -> f64 {
    if total == 0 || !z.is_finite() || z <= 0.0 {
        return 0.0;
    }
    let n = total as f64;
    let p_hat = (successes.min(total) as f64) / n;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = p_hat + z2 / (2.0 * n);
    let spread = z * ((p_hat * (1.0 - p_hat) / n) + (z2 / (4.0 * n * n))).max(0.0).sqrt();
    ((center - spread) / denom).clamp(0.0, 1.0)
}

fn empirical_mean_lcb(values: &[f64], z: f64) -> Option<f64> {
    if values.len() < 3 {
        return None;
    }
    let n = values.len() as f64;
    let mean = values.iter().copied().sum::<f64>() / n;
    let variance = values
        .iter()
        .map(|value| {
            let diff = *value - mean;
            diff * diff
        })
        .sum::<f64>()
        / (n - 1.0).max(1.0);
    let std_err = (variance / n).max(0.0).sqrt();
    Some((-z).mul_add(std_err, mean).clamp(0.0, 1.0))
}

fn percentile_u64(sorted: &[u64], numerator: usize, denominator: usize) -> u64 {
    if sorted.is_empty() || denominator == 0 {
        return 0;
    }
    let idx = sorted.len().saturating_sub(1).saturating_mul(numerator) / denominator;
    sorted.get(idx).copied().unwrap_or(0)
}

impl CausalConfigService {
    /// Compute conservative LCB-calibrated `[decision_engine]` threshold mutations without touching
    /// backend identity, endpoints, credentials, or remote-processing flags.
    #[must_use]
    pub fn calibrate_thresholds_lcb(
        config: &Config,
        samples: &[CausalTelemetrySample],
    ) -> (CausalThresholdCalibrationReport, Vec<CausalMutation>) {
        let engine = &config.decision_engine;
        let backend = crate::config::schema::decision_engine::effective_engine_backend(config);
        let current_latency = engine.latency_budget_ms;
        let current_timeout = engine.timeout_ms;
        let current_ratio = engine.token_ratio_limit;
        let current_candidates = engine.candidates;
        let current_max_candidates = engine.max_candidates;

        let n = samples.len();
        let completed_count = samples.iter().filter(|sample| sample.completed).count();
        let failed_count = samples.iter().filter(|sample| sample.failed_or_refused).count();
        let completed_rate_mean = if n == 0 { 0.0 } else { completed_count as f64 / n as f64 };
        let completed_rate_lcb = wilson_lower_confidence_bound(completed_count, n, 1.96);

        let confidences: Vec<f64> = samples
            .iter()
            .filter_map(|sample| sample.analysis_confidence)
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 1.0))
            .collect();
        let confidence_lcb = empirical_mean_lcb(&confidences, 1.96);

        let mut durations: Vec<u64> = samples.iter().map(|sample| sample.duration_ms).collect();
        durations.sort_unstable();
        let p90_duration_ms = percentile_u64(&durations, 9, 10);

        if n < MIN_CAUSAL_CALIBRATION_SAMPLES {
            return (
                CausalThresholdCalibrationReport {
                    sample_count: n,
                    completed_rate_mean,
                    completed_rate_lcb,
                    confidence_lcb,
                    p90_duration_ms,
                    current_latency_budget_ms: current_latency,
                    recommended_latency_budget_ms: current_latency,
                    current_timeout_ms: current_timeout,
                    recommended_timeout_ms: current_timeout,
                    current_token_ratio_limit: current_ratio,
                    recommended_token_ratio_limit: current_ratio,
                    current_candidates,
                    recommended_candidates: current_candidates,
                    current_max_candidates,
                    recommended_max_candidates: current_max_candidates,
                    changed_keys: Vec::new(),
                    rationale: vec![format!(
                        "insufficient_samples: observed {n}, need at least {MIN_CAUSAL_CALIBRATION_SAMPLES}"
                    )],
                },
                Vec::new(),
            );
        }

        let catalog_floor = backend_recommendation(backend).unwrap_or(50);
        let backend_timeout_floor = u64::from(engine.backend.as_ref().map_or(10, |b| b.timeout_ms));
        let latency_floor = 50_u64.max(catalog_floor).max(backend_timeout_floor).min(5_000);

        let mut next_latency = current_latency;
        let mut next_timeout = current_timeout;
        let mut next_ratio = current_ratio;
        let mut next_candidates = current_candidates;
        let mut next_max_candidates = current_max_candidates;
        let mut rationale = Vec::new();

        let avg_tools = samples.iter().map(|sample| sample.tool_count).sum::<usize>() as f64 / n as f64;
        let failed_rate = failed_count as f64 / n as f64;

        let mut observed_candidates: Vec<u64> = samples
            .iter()
            .filter_map(|sample| sample.candidate_count.and_then(|c| u64::try_from(c).ok()))
            .collect();
        observed_candidates.sort_unstable();
        let p90_candidates = percentile_u64(&observed_candidates, 9, 10);

        if completed_rate_lcb < 0.65 {
            // Recovery regime: completion LCB dropped below safety floor.
            let step_up = ((current_latency as f64) * 1.20).round() as u64;
            let raised = step_up
                .max(current_latency.saturating_add(50))
                .clamp(latency_floor, 5_000);
            if raised > current_latency {
                next_latency = raised;
                rationale.push(format!(
                    "low_completion_lcb({completed_rate_lcb:.3}): raised latency_budget_ms {current_latency} -> {next_latency}"
                ));
            }
            let min_timeout_needed = u32::try_from(next_latency.saturating_mul(2))
                .unwrap_or(30_000)
                .max(engine.backend.as_ref().map_or(100, |b| b.timeout_ms))
                .clamp(100, 30_000);
            if current_timeout < min_timeout_needed {
                let stepped_timeout = (((current_timeout as f64) * 1.25).round() as u32)
                    .max(min_timeout_needed)
                    .clamp(100, 30_000);
                next_timeout = stepped_timeout;
                rationale.push(format!(
                    "timeout_headroom: raised timeout_ms {current_timeout} -> {next_timeout}"
                ));
            }
            if failed_rate >= 0.25 && current_ratio > 0.20 {
                let trimmed = ((current_ratio - 0.04) * 1000.0).round() / 1000.0;
                next_ratio = trimmed.clamp(0.20, 0.75);
                rationale.push(format!(
                    "high_failure_rate({failed_rate:.3}): tightened token_ratio_limit {current_ratio:.3} -> {next_ratio:.3}"
                ));
            }
            if current_candidates > 3 {
                next_candidates = current_candidates.saturating_sub(1).max(3);
                rationale.push(format!(
                    "payload_relief: reduced candidates {current_candidates} -> {next_candidates}"
                ));
            }
        } else if completed_rate_lcb >= 0.82 {
            // High-confidence steady state: tighten oversized latency slack while honouring catalog & backend floors.
            if p90_duration_ms > 0 {
                let target_latency = (p90_duration_ms / 4).max(latency_floor).min(5_000);
                let min_step_down = ((current_latency as f64) * 0.80).round() as u64;
                let tightened = target_latency.max(min_step_down).max(latency_floor);
                if current_latency > tightened && current_latency.saturating_sub(tightened) >= 25 {
                    next_latency = tightened;
                    rationale.push(format!(
                        "high_completion_lcb({completed_rate_lcb:.3}): tightened latency_budget_ms {current_latency} -> {next_latency}"
                    ));
                }
            }
            if confidence_lcb.unwrap_or(0.0) >= 0.72 && avg_tools >= 2.0 && current_ratio < 0.55 {
                let expanded = ((current_ratio + 0.03) * 1000.0).round() / 1000.0;
                next_ratio = expanded.clamp(0.15, 0.55);
                rationale.push(format!(
                    "multi_tool_high_confidence_lcb: expanded token_ratio_limit {current_ratio:.3} -> {next_ratio:.3}"
                ));
            } else if avg_tools < 0.5 && current_ratio > 0.25 {
                let trimmed = ((current_ratio - 0.03) * 1000.0).round() / 1000.0;
                next_ratio = trimmed.clamp(0.22, 0.75);
                rationale.push(format!(
                    "light_tool_footprint: trimmed token_ratio_limit {current_ratio:.3} -> {next_ratio:.3}"
                ));
            }
            if p90_candidates >= 2 {
                let desired_max = u8::try_from(p90_candidates.saturating_add(2).clamp(4, 24)).unwrap_or(12);
                if desired_max != current_max_candidates
                    && u16::from(desired_max).abs_diff(u16::from(current_max_candidates)) >= 2
                {
                    next_max_candidates = if desired_max > current_max_candidates {
                        current_max_candidates.saturating_add(2).min(24)
                    } else {
                        current_max_candidates.saturating_sub(2).max(4)
                    };
                    rationale.push(format!(
                        "candidate_p90({p90_candidates}): adjusted max_candidates {current_max_candidates} -> {next_max_candidates}"
                    ));
                }
            }
        }

        if next_candidates > u32::from(next_max_candidates) {
            next_candidates = u32::from(next_max_candidates).clamp(1, 20);
        }
        // Keep backend.timeout_ms invariant satisfied when engine is enabled or disabled.
        let required_timeout_floor = engine.backend.as_ref().map_or(100, |b| b.timeout_ms.max(100));
        if next_timeout < required_timeout_floor {
            next_timeout = required_timeout_floor;
        }

        let mut mutations = Vec::new();
        let mut changed_keys = Vec::new();

        if next_latency != current_latency {
            mutations.push(CausalMutation::SetEngine(EngineSetting::LatencyBudgetMs(next_latency)));
            changed_keys.push("latency_budget_ms".to_string());
        }
        if next_timeout != current_timeout {
            mutations.push(CausalMutation::SetEngine(EngineSetting::TimeoutMs(next_timeout)));
            changed_keys.push("timeout_ms".to_string());
        }
        if (next_ratio - current_ratio).abs() >= 0.015 {
            mutations.push(CausalMutation::SetEngine(EngineSetting::TokenRatioLimit(next_ratio)));
            changed_keys.push("token_ratio_limit".to_string());
        } else {
            next_ratio = current_ratio;
        }
        if next_max_candidates != current_max_candidates {
            mutations.push(CausalMutation::SetEngine(EngineSetting::MaxCandidates(
                next_max_candidates,
            )));
            changed_keys.push("max_candidates".to_string());
        }
        if next_candidates != current_candidates {
            mutations.push(CausalMutation::SetEngine(EngineSetting::Candidates(next_candidates)));
            changed_keys.push("candidates".to_string());
        }

        if !mutations.is_empty() && Self::mutate(config, &mutations).is_err() {
            mutations.clear();
            changed_keys.clear();
            next_latency = current_latency;
            next_timeout = current_timeout;
            next_ratio = current_ratio;
            next_candidates = current_candidates;
            next_max_candidates = current_max_candidates;
            rationale.push("validation_guard_held: candidate thresholds rejected by schema check".to_string());
        }

        if rationale.is_empty() {
            rationale.push(format!(
                "steady_within_band: completion_lcb={completed_rate_lcb:.3}, no threshold shift warranted"
            ));
        }

        (
            CausalThresholdCalibrationReport {
                sample_count: n,
                completed_rate_mean,
                completed_rate_lcb,
                confidence_lcb,
                p90_duration_ms,
                current_latency_budget_ms: current_latency,
                recommended_latency_budget_ms: next_latency,
                current_timeout_ms: current_timeout,
                recommended_timeout_ms: next_timeout,
                current_token_ratio_limit: current_ratio,
                recommended_token_ratio_limit: next_ratio,
                current_candidates,
                recommended_candidates: next_candidates,
                current_max_candidates,
                recommended_max_candidates: next_max_candidates,
                changed_keys,
                rationale,
            },
            mutations,
        )
    }

    /// Plan and atomically apply LCB-calibrated `[decision_engine]` thresholds through [`ConfigTransactions`].
    ///
    /// Refuses to apply if any unexpected high-risk reason appears on the plan.
    pub async fn apply_threshold_calibration(
        &self,
        samples: &[CausalTelemetrySample],
        actor: ConfigActor,
    ) -> Result<(CausalThresholdCalibrationReport, Option<ConfigTransactionOutcome>), CausalMutationError> {
        let (desired, revision) = self.transactions.desired_with_revision();
        let (report, mutations) = Self::calibrate_thresholds_lcb(&desired, samples);
        if mutations.is_empty() {
            return Ok((report, None));
        }
        let plan = self.plan(&mutations).await?;
        if !plan.summary().risk_reasons.is_empty() {
            return Err(CausalMutationError::Invalid(
                "threshold calibration unexpectedly produced a high-risk plan".to_string(),
            ));
        }
        let outcome = self
            .transactions
            .apply(
                plan,
                actor,
                ApplyOptions {
                    expected_revision: revision.as_deref(),
                    confirm_high_risk: false,
                    confirmed_revision: None,
                },
            )
            .await?;
        Ok((report, Some(outcome)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests;
