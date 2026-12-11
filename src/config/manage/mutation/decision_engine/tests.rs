use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::config::manage::history::RecordStatus;
use crate::config::manage::transaction::RollbackRequest;

const LOOPBACK: &str = "http://127.0.0.1:8900/v1";

fn loopback_backend(model: &str) -> CausalMutation {
    CausalMutation::SetBackend {
        kind: BackendKind::CompatibleHttp,
        endpoint: Some(LOOPBACK.to_string()),
        model: Some(model.to_string()),
        pinned_snapshot: None,
        timeout_ms: None,
    }
}

fn declarations(config: &Config) -> Vec<(String, Option<String>, Vec<ModelOperationSetting>)> {
    config
        .providers
        .models
        .iter()
        .map(|entry| {
            (
                entry.provider.clone(),
                entry.model.clone(),
                entry.operations.clone().unwrap_or_default(),
            )
        })
        .collect()
}

/// CDP 13.2: choosing a backend declares its model for
/// `decision_endpoint` in the same change; a provider-wide list is copied
/// into a new model-scoped entry, and a model-scoped entry gains the
/// operation.
#[test]
fn set_backend_writes_the_decision_declaration_in_the_same_plan() {
    let next = CausalConfigService::mutate(&Config::default(), &[loopback_backend("decider-1")]).unwrap();
    assert_eq!(
        declarations(&next),
        [(
            format!("custom:{LOOPBACK}"),
            Some("decider-1".to_string()),
            vec![ModelOperationSetting::DecisionEndpoint]
        )]
    );
    assert_eq!(
        crate::config::schema::decision_engine::effective_engine_backend(&next).kind,
        BackendSelection::Fixed(BackendKind::CompatibleHttp)
    );

    let mut wide = Config::default();
    wide.providers.models.push(
        serde_json::from_value(serde_json::json!({
            "provider": format!("custom:{LOOPBACK}"),
            "operations": ["chat"],
        }))
        .unwrap(),
    );
    let next = CausalConfigService::mutate(&wide, &[loopback_backend("decider-1")]).unwrap();
    assert_eq!(next.providers.models.len(), 2, "the provider-wide entry stays");
    assert_eq!(
        declarations(&next)[1].2,
        [ModelOperationSetting::Chat, ModelOperationSetting::DecisionEndpoint]
    );

    let again = CausalConfigService::mutate(&next, &[loopback_backend("decider-1")]).unwrap();
    assert_eq!(
        declarations(&again),
        declarations(&next),
        "declaring twice changes nothing"
    );
    let switched = CausalConfigService::mutate(
        &again,
        &[CausalMutation::SetBackend {
            kind: BackendKind::Builtin,
            endpoint: None,
            model: None,
            pinned_snapshot: None,
            timeout_ms: None,
        }],
    )
    .unwrap();
    assert_eq!(
        declarations(&switched),
        declarations(&again),
        "a switch never removes a declaration"
    );
}

#[test]
fn reset_backend_to_auto_clears_the_hosted_choice_and_remote() {
    let catalog = crate::providers::catalog::ReleaseCatalog::embedded_ref().expect("release catalog");
    let entry = catalog
        .model(&crate::providers::ProviderId::of("openrouter"), "typesafe/jev-1.13")
        .expect("hosted decision entry");
    // The operator raises the budget to the catalog recommendation first
    // (code audit r1, finding 6).
    let mut base = Config::default();
    base.decision_engine.latency_budget_ms = 3_000;
    let hosted = CausalConfigService::mutate(
        &base,
        &[
            CausalMutation::SetBackend {
                kind: BackendKind::OpenRouter,
                endpoint: None,
                model: Some(entry.api_model.clone()),
                pinned_snapshot: None,
                timeout_ms: None,
            },
            CausalMutation::SetCredentialRef(CredentialRefSetting::Profile("cred-decision-openrouter".to_string())),
            CausalMutation::SetRemote(true),
        ],
    )
    .expect("hosted backend");
    assert!(matches!(
        crate::config::schema::decision_engine::effective_engine_backend(&hosted).kind,
        BackendSelection::Fixed(_)
    ));
    let auto = CausalConfigService::mutate(&hosted, &[CausalMutation::ResetBackendToAuto]).expect("back to auto");
    let backend = crate::config::schema::decision_engine::effective_engine_backend(&auto);
    assert_eq!(backend.kind, BackendSelection::Auto);
    assert!(backend.endpoint.is_empty() && backend.model.is_empty() && backend.pinned_snapshot.is_empty());
    assert_eq!(backend.credential_ref, CredentialRefSetting::Unset);
    assert!(!backend.remote_enabled);
}

#[test]
fn set_backend_applies_hosted_transport_defaults_from_release_catalog() {
    let catalog = crate::providers::catalog::ReleaseCatalog::embedded_ref().expect("release catalog");
    let entry = catalog
        .model(&crate::providers::ProviderId::of("openrouter"), "typesafe/jev-1.13")
        .expect("hosted decision entry");
    let recommended = entry.transport.extra_latency_budget_ms.expect("catalog latency budget");
    let mut budgeted = Config::default();
    budgeted.decision_engine.latency_budget_ms = recommended;
    let next = CausalConfigService::mutate(
        &budgeted,
        &[CausalMutation::SetBackend {
            kind: BackendKind::OpenRouter,
            endpoint: None,
            model: Some(entry.api_model.clone()),
            pinned_snapshot: None,
            timeout_ms: None,
        }],
    )
    .expect("catalog defaults produce a valid hosted backend");

    assert_eq!(
        crate::config::schema::decision_engine::effective_engine_backend(&next).pinned_snapshot,
        entry.pinned_snapshot.as_deref().expect("catalog snapshot")
    );
    assert_eq!(
        u64::from(crate::config::schema::decision_engine::effective_engine_backend(&next).timeout_ms),
        entry.transport.recommended_timeout_ms.expect("catalog timeout")
    );
    assert_eq!(
        next.decision_engine.latency_budget_ms, recommended,
        "the budget is unchanged"
    );
    assert!(next.cost.prices.is_empty(), "built-in prices stay in the catalog");
    assert!(matches!(
        crate::llm::route_decision::usage_cost_resolution(
            "openrouter",
            &entry.api_model,
            1,
            1,
            0,
            0,
            &next.cost,
        ),
        crate::llm::route_decision::UsagePrice::Priced(cost) if cost > 0.0
    ));
}

/// Backend selection never changes `latency_budget_ms`: a budget below
/// the catalog recommendation refuses the selection with both values,
/// with the engine on or off; an equal or larger budget is kept as is,
/// and raising the budget first in the same plan admits the selection.
#[test]
fn set_backend_never_changes_the_latency_budget() {
    let hosted = CausalMutation::SetBackend {
        kind: BackendKind::OpenRouter,
        endpoint: None,
        model: Some("typesafe/jev-1.13".to_string()),
        pinned_snapshot: None,
        timeout_ms: None,
    };
    for enabled in [false, true] {
        let mut config = Config::default();
        config.decision_engine.enabled = enabled;
        let configured = config.decision_engine.latency_budget_ms;
        let refused = CausalConfigService::mutate(&config, std::slice::from_ref(&hosted));
        match refused {
            Err(CausalMutationError::LatencyBudgetBelowRecommendation {
                model,
                configured: named,
                recommended,
            }) => {
                assert_eq!(model, "typesafe/jev-1.13");
                assert_eq!(named, configured);
                assert_eq!(recommended, 3_000, "the catalog recommendation of typesafe/jev-1.13");
                let message = CausalMutationError::LatencyBudgetBelowRecommendation {
                    model,
                    configured: named,
                    recommended,
                }
                .to_string();
                assert!(
                    message.contains("3000") && message.contains(&configured.to_string()),
                    "{message}"
                );
            }
            other => panic!("enabled = {enabled}: expected the typed refusal, got {other:?}"),
        }
    }
    let mut larger = Config::default();
    larger.decision_engine.latency_budget_ms = 5_000;
    let kept = CausalConfigService::mutate(&larger, std::slice::from_ref(&hosted)).unwrap();
    assert_eq!(kept.decision_engine.latency_budget_ms, 5_000);
    let raised_first = CausalConfigService::mutate(
        &Config::default(),
        &[
            CausalMutation::SetEngine(engine_setting("latency_budget_ms", "3000").unwrap()),
            hosted,
        ],
    )
    .unwrap();
    assert_eq!(raised_first.decision_engine.latency_budget_ms, 3_000);
}

/// The `config set` / Gateway keys select a backend through `SetEngine`:
/// the resulting selection is held to the same recommendation, with the
/// engine on or off, and a budget raised in the same change (in any
/// order) admits it.
#[test]
fn set_engine_backend_selection_is_held_to_the_latency_recommendation() {
    let selection = || {
        vec![
            CausalMutation::SetEngine(engine_setting("backend.kind", "openrouter").unwrap()),
            CausalMutation::SetEngine(engine_setting("backend.model", "typesafe/jev-1.13").unwrap()),
            CausalMutation::SetEngine(engine_setting("backend.pinned_snapshot", "typesafe/jev-1.13-20260917").unwrap()),
        ]
    };
    for enabled in [false, true] {
        let mut config = Config::default();
        config.decision_engine.enabled = enabled;
        let configured = config.decision_engine.latency_budget_ms;
        match CausalConfigService::mutate(&config, &selection()) {
            Err(CausalMutationError::LatencyBudgetBelowRecommendation {
                model,
                configured: named,
                recommended,
            }) => {
                assert_eq!(model, "typesafe/jev-1.13");
                assert_eq!(named, configured);
                assert_eq!(recommended, 3_000);
            }
            other => panic!("enabled = {enabled}: expected the typed refusal, got {other:?}"),
        }
    }
    let raise = CausalMutation::SetEngine(engine_setting("latency_budget_ms", "3000").unwrap());
    let mut after = selection();
    after.push(raise.clone());
    let mut before = vec![raise];
    before.extend(selection());
    for mutations in [after, before] {
        let next = CausalConfigService::mutate(&Config::default(), &mutations)
            .unwrap_or_else(|error| panic!("the raised budget admits the selection: {error}"));
        assert_eq!(next.decision_engine.latency_budget_ms, 3_000);
        assert_eq!(
            crate::config::schema::decision_engine::effective_engine_backend(&next).model,
            "typesafe/jev-1.13"
        );
    }
    // A change that selects nothing is not refused for the budget.
    let unrelated = CausalConfigService::mutate(
        &Config::default(),
        &[CausalMutation::SetEngine(
            engine_setting("telemetry_cap", "10").unwrap(),
        )],
    );
    assert!(unrelated.is_ok(), "{unrelated:?}");
}

/// D-094 C-2: a model-scoped entry without its own list (here one
/// that only sets a tool dialect) keeps the operations it inherits from
/// the provider-wide entry, and only gains `decision_endpoint`.
#[test]
fn set_backend_keeps_the_effective_operations() {
    let mut config = Config::default();
    config.providers.models.push(
        serde_json::from_value(serde_json::json!({
            "provider": format!("custom:{LOOPBACK}"),
            "operations": ["chat"],
        }))
        .unwrap(),
    );
    config.providers.models.push(
        serde_json::from_value(serde_json::json!({
            "provider": format!("custom:{LOOPBACK}"),
            "model": "decider-1",
            "native_tools": true,
        }))
        .unwrap(),
    );
    let next = CausalConfigService::mutate(&config, &[loopback_backend("decider-1")]).unwrap();
    assert_eq!(next.providers.models.len(), 2, "no entry is added");
    assert_eq!(
        declarations(&next)[1].2,
        [ModelOperationSetting::Chat, ModelOperationSetting::DecisionEndpoint]
    );
    assert_eq!(next.providers.models[1].native_tools, Some(true));
    let catalog = crate::providers::catalog::CatalogView::from_config(&next);
    let descriptor = catalog.describe(
        &crate::providers::ProviderId::of(&format!("custom:{LOOPBACK}")),
        "decider-1",
    );
    assert!(matches!(descriptor.operation(ModelOperation::Chat), Support::Supported));
}

/// D-102 H-1: a custom model the default chat selection uses without
/// any evidence keeps chat when it becomes the decision model too.
#[test]
fn set_backend_keeps_the_operations_selections_use() {
    let mut config = Config::default();
    config.default_provider = Some(format!("custom:{LOOPBACK}"));
    config.default_model = Some("decider-1".to_string());
    let next = CausalConfigService::mutate(&config, &[loopback_backend("decider-1")]).unwrap();
    assert_eq!(
        declarations(&next)[0].2,
        [ModelOperationSetting::Chat, ModelOperationSetting::DecisionEndpoint]
    );
}

/// The three turn limits are written under `[decision_engine]` through
/// the allowlist and validated with today's bounds.
#[test]
fn turn_limits_are_engine_settings_and_validated() {
    let next = CausalConfigService::mutate(
        &Config::default(),
        &[
            CausalMutation::SetEngine(engine_setting("latency_budget_ms", "3000").unwrap()),
            CausalMutation::SetEngine(engine_setting("token_ratio_limit", "0.5").unwrap()),
            CausalMutation::SetEngine(engine_setting("max_candidates", "4").unwrap()),
        ],
    )
    .unwrap();
    assert_eq!(next.decision_engine.latency_budget_ms, 3_000);
    assert!((next.decision_engine.token_ratio_limit - 0.5).abs() < f32::EPSILON);
    assert_eq!(next.decision_engine.max_candidates, 4);
    for (key, value) in [
        ("latency_budget_ms", "49"),
        ("latency_budget_ms", "5001"),
        ("token_ratio_limit", "0"),
        ("max_candidates", "0"),
        ("max_candidates", "33"),
    ] {
        assert!(
            matches!(
                CausalConfigService::mutate(
                    &Config::default(),
                    &[CausalMutation::SetEngine(engine_setting(key, value).unwrap())],
                ),
                Err(CausalMutationError::Invalid(_))
            ),
            "{key} = {value}"
        );
    }
    assert!(matches!(
        engine_setting("token_ratio_limit", "NaN"),
        Err(EngineKeyError::InvalidValue { .. })
    ));
}

/// P2-R8: the allowlist parses every listed key; any other key, every
/// secret-bearing key and `apply-calibration` are refused.
#[test]
fn engine_setting_accepts_only_the_allowlist() {
    for (key, value) in [
        ("enabled", "true"),
        ("mode", "both"),
        ("prompt_budget_tokens", "300"),
        ("candidates", "5"),
        ("timeout_ms", "1500"),
        ("telemetry_cap", "0"),
        ("observe_queue", "64"),
        ("latency_budget_ms", "500"),
        ("token_ratio_limit", "0.35"),
        ("max_candidates", "12"),
        ("backend.kind", "builtin"),
        ("backend.endpoint", LOOPBACK),
        ("backend.model", "decider-1"),
        ("backend.pinned_snapshot", "snap"),
        ("backend.remote_enabled", "false"),
        ("backend.timeout_ms", "500"),
        ("backend.max_request_bytes", "65536"),
        ("backend.max_response_bytes", "65536"),
        ("backend.circuit_breaker.failure_threshold", "3"),
        ("backend.circuit_breaker.cooldown_secs", "30"),
    ] {
        assert!(engine_setting(key, value).is_ok(), "{key}");
    }
    for key in [
        "backend.credential_ref",
        "backend.api_key",
        "token",
        "apply-calibration",
        "policy.max_candidates",
    ] {
        assert!(
            matches!(engine_setting(key, "x"), Err(EngineKeyError::Refused { .. })),
            "{key}"
        );
    }
    assert!(matches!(
        engine_setting("enabled", "maybe"),
        Err(EngineKeyError::InvalidValue { .. })
    ));
    let next = CausalConfigService::mutate(
        &Config::default(),
        &[CausalMutation::SetEngine(
            engine_setting("telemetry_cap", "10").unwrap(),
        )],
    )
    .unwrap();
    assert_eq!(next.decision_engine.telemetry_cap, 10);
    assert!(
        CausalConfigService::mutate(
            &Config::default(),
            &[CausalMutation::SetEngine(engine_setting("candidates", "0").unwrap())],
        )
        .is_err(),
        "the engine section is validated"
    );
}

/// A service over a configuration written to `dir`.
async fn service(dir: &Path) -> (CausalConfigService, crate::config::SharedConfig) {
    service_with_engine(dir, false).await
}

async fn service_with_engine(dir: &Path, engine_enabled: bool) -> (CausalConfigService, crate::config::SharedConfig) {
    service_at_level(dir, engine_enabled, crate::security::AutonomyLevel::default()).await
}

async fn service_at_level(
    dir: &Path,
    engine_enabled: bool,
    level: crate::security::AutonomyLevel,
) -> (CausalConfigService, crate::config::SharedConfig) {
    let mut config = Config {
        config_path: dir.join("config.toml"),
        workspace_dir: dir.join("workspace"),
        ..Config::default()
    };
    config.autonomy.level = level;
    config.secrets.encrypt = false;
    config.decision_engine.enabled = engine_enabled;
    crate::config::files::write_split_config(&config, false)
        .await
        .expect("test: write");
    let loaded = Config::load_from_path(&config.config_path, config.workspace_dir.clone()).expect("test: load");
    let shared = crate::config::new_shared(loaded);
    (
        CausalConfigService::new(ConfigTransactions::new(Arc::clone(&shared))),
        shared,
    )
}

fn confirmed(revision: Option<&str>) -> ApplyOptions<'_> {
    ApplyOptions {
        expected_revision: revision,
        confirm_high_risk: true,
        confirmed_revision: revision,
    }
}

async fn apply(
    service: &CausalConfigService,
    mutations: &[CausalMutation],
) -> Result<ConfigTransactionOutcome, CausalMutationError> {
    let plan = service.plan(mutations).await?;
    let revision = plan.planned_revision().map(str::to_string);
    Ok(service
        .transactions
        .apply(plan, ConfigActor::GatewayConfigApi, confirmed(revision.as_deref()))
        .await?)
}

/// V2.02 (R-CXR P0-B t1): a credential reference owned by another
/// provider is refused before anything is written.
#[tokio::test]
async fn a_cross_owner_credential_ref_is_rejected_before_the_plan() {
    let temp = tempfile::TempDir::new().unwrap();
    let (service, shared) = service_with_engine(temp.path(), true).await;
    let config = shared.desired().config.as_ref().clone();
    let references = CredentialReferences::for_config(&config).unwrap();
    references
        .set("openai", "chat-key", "sk-CROSS-OWNER-SENTINEL-000")
        .unwrap();
    let before = std::fs::read(temp.path().join("config.toml")).unwrap();
    let refused = apply(
        &service,
        &[
            // An enabled engine: a disabled one never opens the credential
            // store (D-082 N-9).
            CausalMutation::SetEngine(EngineSetting::Enabled(true)),
            loopback_backend("decider-1"),
            CausalMutation::SetCredentialRef(CredentialRefSetting::Profile("cred-chat-key".to_string())),
        ],
    )
    .await;
    let message = format!("{:#}", refused.expect_err("test: refused"));
    assert!(
        message.contains("belongs to") || message.contains("owner") || message.contains("credential"),
        "{message}"
    );
    assert!(!message.contains("CROSS-OWNER-SENTINEL"), "{message}");
    assert_eq!(
        std::fs::read(temp.path().join("config.toml")).unwrap(),
        before,
        "nothing written"
    );
}

/// R-CXR P0-B t3: a rollback restores the enabled switch and the backend
/// together, in one transaction, and the restored configuration passes
/// the same decision check.
#[tokio::test]
async fn rollback_restores_mode_and_backend_in_one_transaction() {
    let temp = tempfile::TempDir::new().unwrap();
    let (service, shared) = {
        let mut config = Config {
            config_path: temp.path().join("config.toml"),
            workspace_dir: temp.path().join("workspace"),
            ..Config::default()
        };
        config.secrets.encrypt = false;
        crate::config::files::write_split_config(&config, false)
            .await
            .expect("test: write");
        let loaded = Config::load_from_path(&config.config_path, config.workspace_dir.clone()).expect("test: load");
        let shared = crate::config::new_shared(loaded);
        (
            CausalConfigService::new(ConfigTransactions::new(Arc::clone(&shared))),
            shared,
        )
    };
    let first = apply(
        &service,
        &[
            CausalMutation::SetEngine(EngineSetting::Enabled(true)),
            loopback_backend("decider-1"),
        ],
    )
    .await
    .expect("test: applied");
    // The engine activates on the next start without a rebuilding
    // participant; the desired configuration holds the change.
    assert!(shared.desired().config.decision_engine.enabled);
    let record = first.record_id.expect("test: recorded");
    let revision = ConfigTransactions::base_revision(&shared.desired()).expect("test: revision");
    service
        .transactions
        .rollback(RollbackRequest {
            record_id: &record,
            expected_revision: &revision,
            confirm: true,
            restore_credentials: false,
            disable_encryption: false,
        })
        .await
        .expect("test: rolled back");
    let desired = shared.desired().config.clone();
    assert!(!desired.decision_engine.enabled);
    assert_eq!(
        crate::config::schema::decision_engine::effective_engine_backend(&desired).kind,
        BackendSelection::Auto
    );
    let history = service.transactions.history().unwrap();
    assert_eq!(history.get(&record).unwrap().status, RecordStatus::Activated);
}

/// A refused plan removes the credential it stored; an applied one keeps
/// it, owned by the backend's provider and referenced by the
/// configuration.
#[tokio::test]
async fn a_refused_plan_removes_the_credential_it_stored() {
    // At Full (the default) no high-risk confirmation is demanded
    // (010c1a8e3), so the refusal runs below Full.
    let supervised = crate::security::AutonomyLevel::Supervised;
    let temp = tempfile::TempDir::new().unwrap();
    let (service, shared) = service_with_backend_at(temp.path(), supervised).await;
    let references = CredentialReferences::for_config(&shared.load_full()).unwrap();
    let revision = ConfigTransactions::base_revision(&shared.desired());
    // Refused: a credential change is high risk and this one is not
    // confirmed.
    let refused = service
        .store_credential(
            SecretString::from("sk-REFUSED-PLAN-SENTINEL-0001".to_string()),
            ConfigActor::GatewayCredential,
            ApplyOptions {
                expected_revision: revision.as_deref(),
                ..ApplyOptions::default()
            },
        )
        .await;
    assert!(refused.is_err());
    assert!(
        references.list().unwrap().is_empty(),
        "the stored credential was removed"
    );
    assert_eq!(
        crate::config::schema::decision_engine::effective_engine_backend(&shared.desired().config).credential_ref,
        CredentialRefSetting::Unset
    );

    let (service, shared) = service_with_backend_at(temp.path(), supervised).await;
    // A credential change is high risk: it is confirmed against the
    // revision the caller saw.
    let revision = ConfigTransactions::base_revision(&shared.desired());
    let stored = service
        .store_credential(
            SecretString::from("sk-KEPT-SENTINEL-0002".to_string()),
            ConfigActor::GatewayCredential,
            confirmed(revision.as_deref()),
        )
        .await
        .expect("test: applied");
    assert!(stored.outcome.record_id.is_some());
    let desired = shared.desired().config.clone();
    assert_eq!(
        crate::config::schema::decision_engine::effective_engine_backend(&desired).credential_ref,
        CredentialRefSetting::Profile(stored.id.clone())
    );
    let listed = CredentialReferences::for_config(&desired).unwrap().list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, stored.id);
    assert_eq!(listed[0].owner, format!("custom:{LOOPBACK}"));
}

/// D-094 C-9: a caller's stale revision is refused before anything is
/// stored: the credential store is not even created.
#[tokio::test]
async fn a_stale_revision_stores_nothing() {
    let temp = tempfile::TempDir::new().unwrap();
    let (service, shared) = service_with_backend(temp.path()).await;
    let store = shared.load_full().config_path.with_file_name("auth-profiles.json");
    let refused = service
        .store_credential(
            SecretString::from("sk-STALE-REVISION-SENTINEL-0003".to_string()),
            ConfigActor::GatewayCredential,
            confirmed(Some("not-the-current-revision")),
        )
        .await;
    assert!(
        matches!(
            refused,
            Err(CausalMutationError::Transaction(ConfigTransactionError::Conflict(_)))
        ),
        "{refused:?}"
    );
    assert!(!store.exists(), "nothing was stored");
}

/// D-094 C-5: a rotation removes the previous decision credential, so
/// exactly one remains, the referenced one; none is an orphan.
#[tokio::test]
async fn a_rotation_leaves_exactly_one_decision_credential() {
    let temp = tempfile::TempDir::new().unwrap();
    let (service, shared) = service_with_backend(temp.path()).await;
    let mut ids = Vec::new();
    for secret in ["sk-ROTATION-SENTINEL-0004", "sk-ROTATION-SENTINEL-0005"] {
        let revision = ConfigTransactions::base_revision(&shared.desired());
        let stored = service
            .store_credential(
                SecretString::from(secret.to_string()),
                ConfigActor::GatewayCredential,
                confirmed(revision.as_deref()),
            )
            .await
            .expect("test: applied");
        assert!(stored.previous_left.is_none());
        assert_eq!(stored.removed_previous, ids.last().cloned());
        ids.push(stored.id);
    }
    let desired = shared.desired().config.clone();
    let listed = CredentialReferences::for_config(&desired).unwrap().list().unwrap();
    assert_eq!(
        listed.iter().map(|status| status.id.as_str()).collect::<Vec<_>>(),
        [ids[1].as_str()]
    );
    assert!(
        orphaned_decision_credentials(&desired).unwrap().is_empty(),
        "expected an empty value"
    );
}

/// D-102 H-3: the previous decision credential is removed only when
/// nothing in the stored files names it; a reference outside the
/// decision section (here a section this build does not load) keeps it,
/// and the refusal names the path, never the value.
#[tokio::test]
async fn a_credential_referenced_elsewhere_is_never_released() {
    let temp = tempfile::TempDir::new().unwrap();
    let (_service, shared) = service_with_backend(temp.path()).await;
    let config = shared.load_full();
    let references = CredentialReferences::for_config(&config).unwrap();
    let provider = format!("custom:{LOOPBACK}");
    let kept = references
        .set(
            &provider,
            "decision-compatible-http-0000a001",
            "sk-H3-KEPT-SENTINEL-0008",
        )
        .unwrap();
    let free = references
        .set(
            &provider,
            "decision-compatible-http-0000a002",
            "sk-H3-FREE-SENTINEL-0009",
        )
        .unwrap();
    let mut stored = std::fs::read_to_string(&config.config_path).unwrap();
    stored.push_str(&format!(
        "\n[decision.backends.hosted]\ncredential_ref = \"{}\"\n",
        kept.id
    ));
    std::fs::write(&config.config_path, stored).unwrap();

    let (left, why) = release_previous(&references, &config, kept.id.clone()).expect_err("test: kept");
    assert_eq!(left, kept.id);
    let why = why.to_string();
    assert!(why.contains("decision.backends.hosted.credential_ref"), "{why}");
    assert!(!why.contains("SENTINEL"), "{why}");
    assert_eq!(
        release_previous(&references, &config, free.id.clone()),
        Ok(free.id.clone())
    );
    let listed: Vec<String> = references.list().unwrap().into_iter().map(|status| status.id).collect();
    assert!(listed.contains(&kept.id) && !listed.contains(&free.id), "{listed:?}");
}

/// D-094 C-5: a decision credential nothing references (left by a
/// process that stopped between store and apply) is an orphan; a
/// removal that fails is part of the error, never only a log line.
#[tokio::test]
async fn orphans_are_reported_and_a_failed_removal_is_surfaced() {
    let temp = tempfile::TempDir::new().unwrap();
    let (_service, shared) = service_with_backend(temp.path()).await;
    let config = shared.load_full();
    let references = CredentialReferences::for_config(&config).unwrap();
    let left = references
        .set(
            &format!("custom:{LOOPBACK}"),
            "decision-compatible-http-0badc0de",
            "sk-ORPHAN-SENTINEL-0006",
        )
        .unwrap();
    references
        .set("openai", "chat-key", "sk-NOT-A-DECISION-CREDENTIAL-0007")
        .unwrap();
    let orphans = orphaned_decision_credentials(&config).unwrap();
    assert_eq!(
        orphans.iter().map(|status| status.id.as_str()).collect::<Vec<_>>(),
        [left.id.as_str()]
    );

    std::fs::write(config.config_path.with_file_name("auth-profiles.json"), "not json").unwrap();
    let error = compensate(
        &references,
        left.id.clone(),
        CausalMutationError::Invalid("refused".to_string()),
    );
    let message = error.to_string();
    assert!(
        matches!(&error, CausalMutationError::CredentialLeft { id, .. } if *id == left.id),
        "{message}"
    );
    assert!(message.contains(&left.id) && !message.contains("SENTINEL"), "{message}");
}

/// A service whose stored configuration already selects a declared
/// loopback backend.
async fn service_with_backend(dir: &Path) -> (CausalConfigService, crate::config::SharedConfig) {
    service_with_backend_at(dir, crate::security::AutonomyLevel::default()).await
}

async fn service_with_backend_at(
    dir: &Path,
    level: crate::security::AutonomyLevel,
) -> (CausalConfigService, crate::config::SharedConfig) {
    let fresh = dir.join("with-backend");
    std::fs::create_dir_all(&fresh).unwrap();
    let (service, shared) = service_at_level(&fresh, false, level).await;
    apply(&service, &[loopback_backend("decider-1")])
        .await
        .expect("test: backend");
    (service, shared)
}

/// Every plan runs the decision backend check, whatever built it: a
/// structured change to an undeclared decision model is refused before
/// anything is written.
#[tokio::test]
async fn an_undeclared_decision_model_is_refused_by_every_plan() {
    let temp = tempfile::TempDir::new().unwrap();
    let (service, shared) = service(temp.path()).await;
    let mut candidate = shared.desired().config.as_ref().clone();
    candidate
        .decision_engine
        .backend
        .get_or_insert_with(Default::default)
        .kind = BackendSelection::Fixed(BackendKind::CompatibleHttp);
    candidate
        .decision_engine
        .backend
        .get_or_insert_with(Default::default)
        .endpoint = LOOPBACK.to_string();
    candidate
        .decision_engine
        .backend
        .get_or_insert_with(Default::default)
        .model = "undeclared".to_string();
    let before = std::fs::read(temp.path().join("config.toml")).unwrap();
    let plan = service
        .transactions
        .plan(ConfigChange::Structured(Box::new(candidate)))
        .await
        .unwrap();
    let revision = plan.planned_revision().map(str::to_string);
    let refused = service
        .transactions
        .apply(plan, ConfigActor::GatewayConfigApi, confirmed(revision.as_deref()))
        .await;
    assert!(
        matches!(refused, Err(ConfigTransactionError::Invalid(ref error)) if format!("{error:#}").contains("decision_engine.backend")),
        "{refused:?}"
    );
    assert_eq!(std::fs::read(temp.path().join("config.toml")).unwrap(), before);
}

#[test]
fn calibrate_thresholds_lcb_requires_minimum_sample_floor() {
    let config = Config::default();
    let samples = vec![
        CausalTelemetrySample {
            completed: true,
            failed_or_refused: false,
            duration_ms: 400,
            cost_micro_usd: Some(120),
            tool_count: 1,
            analysis_confidence: Some(0.9),
            candidate_count: Some(4),
        };
        MIN_CAUSAL_CALIBRATION_SAMPLES - 1
    ];
    let (report, mutations) = CausalConfigService::calibrate_thresholds_lcb(&config, &samples);
    assert_eq!(mutations, Vec::new());
    assert_eq!(report.changed_keys, Vec::<String>::new());
    assert!(
        report
            .rationale
            .iter()
            .any(|item| item.starts_with("insufficient_samples"))
    );
}

#[test]
fn calibrate_thresholds_lcb_relaxes_latency_and_trims_token_ratio_when_lcb_drops() {
    let config = Config::default();
    let mut samples = Vec::new();
    for idx in 0..20 {
        let ok = idx < 9;
        samples.push(CausalTelemetrySample {
            completed: ok,
            failed_or_refused: !ok,
            duration_ms: 1_800,
            cost_micro_usd: Some(900),
            tool_count: 2,
            analysis_confidence: Some(0.55),
            candidate_count: Some(6),
        });
    }
    let (report, mutations) = CausalConfigService::calibrate_thresholds_lcb(&config, &samples);
    assert!(report.completed_rate_lcb < 0.65, "lcb={}", report.completed_rate_lcb);
    assert!(report.recommended_latency_budget_ms > report.current_latency_budget_ms);
    assert!(report.recommended_token_ratio_limit < report.current_token_ratio_limit);
    assert_ne!(mutations, Vec::new());
    let mutated = CausalConfigService::mutate(&config, &mutations).expect("valid calibrated config");
    assert_eq!(
        mutated.decision_engine.latency_budget_ms,
        report.recommended_latency_budget_ms
    );
}

#[test]
fn calibrate_thresholds_lcb_tightens_latency_respecting_backend_floor() {
    let mut config = Config::default();
    config.decision_engine.latency_budget_ms = 1_200;
    config.decision_engine.backend = Some(DecisionBackendConfig {
        timeout_ms: 350,
        ..DecisionBackendConfig::default()
    });
    let samples = vec![
        CausalTelemetrySample {
            completed: true,
            failed_or_refused: false,
            duration_ms: 600,
            cost_micro_usd: Some(100),
            tool_count: 3,
            analysis_confidence: Some(0.88),
            candidate_count: Some(6),
        };
        40
    ];
    let (report, mutations) = CausalConfigService::calibrate_thresholds_lcb(&config, &samples);
    assert!(report.completed_rate_lcb >= 0.82, "lcb={}", report.completed_rate_lcb);
    assert!(report.recommended_latency_budget_ms < 1_200);
    assert!(report.recommended_latency_budget_ms >= 350);
    assert!(report.recommended_token_ratio_limit > report.current_token_ratio_limit);
    assert_ne!(mutations, Vec::new());
    CausalConfigService::mutate(&config, &mutations).expect("calibrated thresholds validate");
}

#[tokio::test]
async fn apply_threshold_calibration_commits_reversibly_through_config_transactions() {
    let temp = tempfile::TempDir::new().unwrap();
    let (service, shared) = service(temp.path()).await;
    let samples = vec![
        CausalTelemetrySample {
            completed: false,
            failed_or_refused: true,
            duration_ms: 2_200,
            cost_micro_usd: Some(500),
            tool_count: 1,
            analysis_confidence: Some(0.45),
            candidate_count: Some(5),
        };
        18
    ];
    let (report, outcome) = service
        .apply_threshold_calibration(&samples, ConfigActor::AgentConfigPatch)
        .await
        .expect("calibration applied");
    let outcome = outcome.expect("transaction committed");
    assert!(outcome.record_id.is_some());
    assert_eq!(
        shared.desired().config.decision_engine.latency_budget_ms,
        report.recommended_latency_budget_ms
    );
}
