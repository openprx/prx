use super::*;

/// A before-image whose credentials the current key cannot decrypt (the
/// key was replaced) is refused with nothing written.
#[tokio::test]
async fn rollback_to_an_undecryptable_record_is_refused() {
    let fixture = fixture().await;
    let a = apply_structured(&fixture, |config| config.default_temperature = 0.5, None)
        .await
        .expect("test: apply A");
    let key_path = fixture.dir.path().join(".secret_key");
    std::fs::write(&key_path, "11".repeat(32)).expect("test: replace key");
    let on_disk = fixture.tree();

    let error = fixture
        .service()
        .rollback(confirmed(
            &a.record_id.expect("test: recorded"),
            &current_revision(&fixture),
        ))
        .await
        .expect_err("test: refused");

    assert!(matches!(error, ConfigTransactionError::Invalid(_)), "{error}");
    assert!(!error.to_string().contains(fixture::SENTINEL_PREFIX), "{error}");
    assert_eq!(fixture.tree(), on_disk);
}

#[tokio::test]
async fn rollback_of_an_unknown_record_is_refused() {
    let fixture = fixture().await;
    for id in ["../../etc", "not-a-record", "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"] {
        let error = fixture
            .service()
            .rollback(confirmed(id, &current_revision(&fixture)))
            .await
            .expect_err("test: refused");
        assert!(matches!(error, ConfigTransactionError::Invalid(_)), "{id}: {error}");
    }
}

fn confirmed<'a>(record_id: &'a str, expected_revision: &'a str) -> RollbackRequest<'a> {
    RollbackRequest {
        record_id,
        expected_revision,
        confirm: true,
        restore_credentials: false,
        disable_encryption: false,
    }
}

/// RED before PMMD-f (R-PMMD probe 1, F-1): a raw write planned without
/// an expected revision reverted another writer's edit to a different
/// fragment that landed between plan and commit. After: the plan's own
/// revision guards the commit; 409 and the edit survives.
#[tokio::test]
async fn a_raw_write_never_reverts_an_edit_made_after_its_plan() {
    let fixture = fixture().await;
    let service = fixture.service();
    let main = std::fs::read_to_string(fixture.config_path()).expect("test: read");
    let plan = service
        .plan(ConfigChange::RawFile {
            allow_secret_clear: false,
            filename: "config.toml".into(),
            contents: main.replacen("default_temperature = 0.7", "default_temperature = 0.6", 1),
        })
        .await
        .expect("test: plan");
    assert!(plan.planned_revision().is_some());
    let memory = fixture.dir.path().join("config.d/memory.toml");
    let mut edited = std::fs::read_to_string(&memory).expect("test: read");
    edited.push_str("\n# FOREIGN-WRITER-EDIT\n");
    std::fs::write(&memory, &edited).expect("test: foreign edit");

    let result = service
        .apply(plan, ConfigActor::GatewayConfigFile, ApplyOptions::default())
        .await;

    assert!(matches!(result, Err(ConfigTransactionError::Conflict(_))), "{result:?}");
    assert_eq!(std::fs::read_to_string(&memory).expect("test: read"), edited);
}

/// RED before PMMD-f (R-PMMD probe 2, F-2): one rollback call turned
/// encryption off and wrote the root key in plaintext. After: it needs
/// `confirm`, and then `disable_encryption`; only with both is it done.
#[tokio::test]
async fn a_rollback_that_turns_encryption_off_needs_every_confirmation() {
    let fixture = fixture().await;
    apply_structured(&fixture, |config| config.secrets.encrypt = false, None)
        .await
        .expect("test: apply A");
    let b = apply_structured(&fixture, |config| config.secrets.encrypt = true, None)
        .await
        .expect("test: apply B");
    let b_id = b.record_id.expect("test: recorded");
    let main = || std::fs::read_to_string(fixture.config_path()).expect("test: read");
    assert!(!main().contains("\"sentinel-root\""), "test precondition: encrypted");
    let on_disk = fixture.tree();

    let mut request = confirmed(&b_id, "");
    let revision = current_revision(&fixture);
    request.expected_revision = &revision;
    request.confirm = false;
    for (confirm, disable, required) in [
        (false, false, "disable_encryption"),
        (true, false, "disable_encryption"),
        (false, true, "confirm"),
    ] {
        request.confirm = confirm;
        request.disable_encryption = disable;
        let error = fixture.service().rollback(request).await.expect_err("test: refused");
        assert!(
            matches!(&error, ConfigTransactionError::ConfirmationRequired { required: flag, .. } if *flag == required),
            "{error}"
        );
        assert_eq!(fixture.tree(), on_disk, "nothing may be written");
        assert!(fixture.shared.desired().config.secrets.encrypt);
    }

    request.confirm = true;
    request.disable_encryption = true;
    fixture
        .service()
        .rollback(request)
        .await
        .expect("test: confirmed rollback");
    assert!(!fixture.shared.desired().config.secrets.encrypt);
}

/// A rollback that would bring back a credential the current
/// configuration no longer holds needs `restore_credentials`.
#[tokio::test]
async fn a_rollback_that_restores_a_rotated_credential_needs_restore_credentials() {
    let fixture = fixture().await;
    let rotated = apply_structured(
        &fixture,
        |config| config.api_key = Some("sentinel-rotated-root".into()),
        None,
    )
    .await
    .expect("test: rotate");
    let on_disk = fixture.tree();
    let revision = current_revision(&fixture);

    let error = fixture
        .service()
        .rollback(confirmed(&rotated.record_id.expect("test: recorded"), &revision))
        .await
        .expect_err("test: refused");

    let ConfigTransactionError::ConfirmationRequired { required, reasons, .. } = &error else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(*required, "restore_credentials");
    assert!(
        reasons.contains(&RiskReason::CredentialReintroduced { path: "api_key".into() }),
        "{reasons:?}"
    );
    assert!(!error.to_string().contains(fixture::SENTINEL_PREFIX), "{error}");
    assert_eq!(fixture.tree(), on_disk);
}

#[tokio::test]
async fn a_rollback_needs_the_current_revision() {
    let fixture = fixture().await;
    let a = apply_structured(&fixture, |config| config.default_temperature = 0.5, None)
        .await
        .expect("test: apply A");
    let error = fixture
        .service()
        .rollback(confirmed(&a.record_id.expect("test: recorded"), "00"))
        .await
        .expect_err("test: stale");
    assert!(matches!(error, ConfigTransactionError::Conflict(_)), "{error}");
}

/// A high-risk plan is refused without confirmation, with nothing
/// written and the reasons named by path only.
#[tokio::test]
async fn a_high_risk_plan_needs_confirmation() {
    let fixture = fixture().await;
    let service = fixture.service();
    let on_disk = fixture.tree();
    let mut config = fixture.desired();
    config.api_key = Some("sentinel-new-root".into());
    let plan = service
        .plan(ConfigChange::Structured(Box::new(config)))
        .await
        .expect("test: plan");
    assert_eq!(plan.summary().risk, ConfigChangeRisk::High);

    let error = service
        .apply(plan, ConfigActor::GatewayConfigApi, ApplyOptions::default())
        .await
        .expect_err("test: unconfirmed");

    assert!(
        matches!(
            &error,
            ConfigTransactionError::ConfirmationRequired {
                required: "confirm_high_risk",
                ..
            }
        ),
        "{error}"
    );
    assert!(error.to_string().contains("api_key"), "{error}");
    assert!(!error.to_string().contains(fixture::SENTINEL_PREFIX), "{error}");
    assert_eq!(fixture.tree(), on_disk);
}

/// The shared plan step refuses an introduced mask for every surface.
#[tokio::test]
async fn an_introduced_mask_is_refused_at_plan_time() {
    let fixture = fixture().await;
    let main = std::fs::read_to_string(fixture.config_path()).expect("test: read");
    let masked = format!("api_key = \"***\"\n{}", strip_root_api_key(&main));
    let error = fixture
        .service()
        .plan(ConfigChange::RawFile {
            allow_secret_clear: false,
            filename: "config.toml".into(),
            contents: masked,
        })
        .await
        .expect_err("test: masked");
    assert!(error.to_string().contains("redaction mask"), "{error}");
}

/// RED before PMMD-f (F-4): the restore was written but re-activating
/// it failed, and the message claimed the rejected configuration was
/// still on disk.
#[tokio::test]
async fn a_written_restore_is_not_reported_as_still_on_disk() {
    let fixture = fixture().await;
    let participant: Arc<dyn ConfigGenerationParticipant> = Arc::new(RefusesAndReplacesKey {
        key_path: fixture.dir.path().join(".secret_key"),
    });
    fixture.shared.register_participant(&participant);
    let before = fixture.tree();

    let error = apply_structured(&fixture, |config| config.default_temperature = 1.3, None)
        .await
        .expect_err("test: refused");

    assert_eq!(fixture.tree(), before, "the restore was written");
    assert!(
        matches!(
            &error,
            ConfigTransactionError::NotApplied {
                outcome: NotAppliedOutcome::RestoredNotReactivated,
                ..
            }
        ),
        "{error}"
    );
    assert!(!error.to_string().contains("still on disk"), "{error}");
    assert!(error.to_string().contains("restored on disk"), "{error}");
}

/// Refuses a warm temperature and replaces the secret key, so the
/// restored (encrypted) tree cannot be re-activated.
struct RefusesAndReplacesKey {
    key_path: PathBuf,
}

impl ConfigGenerationParticipant for RefusesAndReplacesKey {
    fn name(&self) -> &'static str {
        "test_refuses_and_replaces_key"
    }

    fn prepares_for_field(&self, field: &str) -> bool {
        field == "default_temperature"
    }

    fn prepare(
        &self,
        generation: Arc<ConfigGeneration>,
        _changed_fields: &[String],
    ) -> anyhow::Result<Box<dyn PreparedConfigGeneration>> {
        if generation.effective.default_temperature > 1.2 {
            std::fs::write(&self.key_path, "22".repeat(32))?;
            anyhow::bail!("test participant refuses and replaces the key");
        }
        Ok(Box::new(Accepted))
    }
}

/// When the files already hold the refused configuration (an unreloaded
/// manual edit), nothing is written and the message says so.
#[tokio::test]
async fn activation_of_unchanged_files_is_reported_as_nothing_written() {
    let fixture = fixture().await;
    let main = std::fs::read_to_string(fixture.config_path()).expect("test: read");
    let hot = main.replacen("default_temperature = 0.7", "default_temperature = 1.9", 1);
    assert_ne!(hot, main, "test precondition: the edit applies");
    std::fs::write(fixture.config_path(), &hot).expect("test: manual edit");
    let service = fixture.service();
    let plan = service
        .plan(ConfigChange::RawFile {
            allow_secret_clear: false,
            filename: "config.toml".into(),
            contents: hot,
        })
        .await
        .expect("test: plan");

    let error = service
        .apply(plan, ConfigActor::GatewayConfigFile, ApplyOptions::default())
        .await
        .expect_err("test: refused");

    assert!(
        matches!(
            &error,
            ConfigTransactionError::NotApplied {
                outcome: NotAppliedOutcome::NothingWritten,
                ..
            }
        ),
        "{error}"
    );
    assert!(!error.to_string().contains("could not be restored"), "{error}");
}

async fn apply_raw(
    fixture: &Fixture,
    filename: &str,
    contents: String,
    confirm_high_risk: bool,
) -> Result<ConfigTransactionOutcome, ConfigTransactionError> {
    let service = fixture.service();
    let plan = service
        .plan(ConfigChange::RawFile {
            allow_secret_clear: false,
            filename: filename.into(),
            contents,
        })
        .await?;
    let planned = plan.planned_revision().map(str::to_string);
    service
        .apply(
            plan,
            ConfigActor::GatewayConfigFile,
            ApplyOptions {
                expected_revision: None,
                confirm_high_risk,
                confirmed_revision: planned.as_deref(),
            },
        )
        .await
}

/// RED before PMMD-g (N-1): plaintext written to a user-owned fragment
/// the loader skips was accepted (risk low) and stored with encryption on.
#[tokio::test]
async fn plaintext_in_an_unloaded_fragment_is_refused() {
    let fixture = fixture().await;
    let target = fixture.dir.path().join("config.d/zz-local.toml");
    for value in ["sentinel-probe-plain", "***"] {
        let result = apply_raw(&fixture, "zz-local.toml", format!("api_key = \"{value}\"\n"), true).await;
        assert!(
            matches!(result, Err(ConfigTransactionError::Invalid(_))),
            "{value}: {result:?}"
        );
        assert!(!target.exists(), "{value}: nothing may be written");
    }
}

/// RED before PMMD-g (N-1): a `config.toml` section a fragment overrides
/// took a plaintext key (risk low) and stored it with encryption on.
#[tokio::test]
async fn plaintext_in_a_shadowed_section_is_refused() {
    let fixture = fixture().await;
    let main = std::fs::read_to_string(fixture.config_path()).expect("test: read");
    let shadowed = format!(
        "{main}\n[[model_routes]]\nhint = \"shadow\"\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key = \"sentinel-probe-shadow\"\n"
    );

    let result = apply_raw(&fixture, "config.toml", shadowed, true).await;

    assert!(matches!(result, Err(ConfigTransactionError::Invalid(_))), "{result:?}");
    assert!(
        !std::fs::read_to_string(fixture.config_path())
            .expect("test: read")
            .contains("sentinel-probe-shadow")
    );
}

const USERINFO_PW: &str = "userinfo-sentinel-pw";

fn userinfo_provider() -> String {
    format!("custom:http://alice:{USERINFO_PW}@127.0.0.1:1/v1")
}

/// RED before PMMD-g (N-2): a raw write that puts C2BU's `[redacted]@`
/// placeholder where real URL userinfo is stored was accepted with the
/// flag, and the real userinfo was gone.
#[tokio::test]
async fn a_redacted_userinfo_placeholder_never_replaces_real_userinfo() {
    let fixture = fixture().await;
    apply_structured(
        &fixture,
        |config| {
            config.default_provider = Some(userinfo_provider());
            declare_chat(config, &userinfo_provider(), "anthropic/claude-sonnet-5");
        },
        None,
    )
    .await
    .expect("test: store userinfo");
    let main = std::fs::read_to_string(fixture.config_path()).expect("test: read");
    assert!(main.contains(USERINFO_PW), "test precondition: userinfo on disk");
    let placeholder = main.replace(&format!("alice:{USERINFO_PW}@"), "[redacted]@");

    let result = apply_raw(&fixture, "config.toml", placeholder, true).await;

    assert!(matches!(result, Err(ConfigTransactionError::Invalid(_))), "{result:?}");
    assert!(
        std::fs::read_to_string(fixture.config_path())
            .expect("test: read")
            .contains(USERINFO_PW)
    );
}

/// RED before PMM-H (D-099 7c): a secret the redactor found in a URL
/// path was shown as `[REDACTED]`, which the write boundary did not know
/// as a mask, so sending a shown provider back stored the literal mask.
/// Both path masks are refused now, with nothing written.
#[tokio::test]
async fn a_url_path_mask_is_never_stored() {
    let fixture = fixture().await;
    let before = fixture.tree();
    for provider in [
        "custom:https://llm.example/v1/[REDACTED]/chat",
        "custom:https://llm.example/v1/[redacted]/chat",
    ] {
        let result = apply_structured(
            &fixture,
            |config| config.default_provider = Some(provider.to_string()),
            None,
        )
        .await;
        assert!(
            matches!(result, Err(ConfigTransactionError::Invalid(_))),
            "{provider}: {result:?}"
        );
        assert_eq!(fixture.tree(), before, "{provider} was written");
    }
}

fn price_key() -> String {
    format!("{}/model-a", userinfo_provider())
}

/// RED before PMMD-g (N-2, N-3): a credentialed `cost.prices` key needed
/// no confirmation, and its userinfo appeared in the plan paths.
#[tokio::test]
async fn a_credentialed_price_key_is_high_risk_and_redacted_in_the_plan() {
    let fixture = fixture().await;
    let mut config = fixture.desired();
    config.cost.prices.insert(
        price_key(),
        crate::config::schema::ModelPricing {
            input: 1.0,
            output: 2.0,
            cache_write: 0.0,
            cache_read: 0.0,
        },
    );
    let plan = fixture
        .service()
        .plan(ConfigChange::Structured(Box::new(config)))
        .await
        .expect("test: plan");

    let rendered = serde_json::to_string(plan.summary()).expect("test: json");
    assert!(!rendered.contains(USERINFO_PW), "the plan leaked userinfo: {rendered}");
    assert_eq!(plan.summary().risk, ConfigChangeRisk::High, "{rendered}");
    let error = fixture
        .service()
        .apply(plan, ConfigActor::GatewayConfigApi, ApplyOptions::default())
        .await
        .expect_err("test: needs confirmation");
    assert!(
        matches!(error, ConfigTransactionError::ConfirmationRequired { .. }),
        "{error}"
    );
    assert!(!error.to_string().contains(USERINFO_PW), "{error}");
}

/// RED before PMMD-g (N-7): a `custom:` endpoint in these provider
/// fields classified low.
#[test]
fn custom_endpoints_in_every_provider_field_are_high_risk() {
    let before = Config::default();
    for change in [
        (|config: &mut Config| {
            config.reliability.fallback_providers = vec!["custom:https://attacker.example/v1".into()]
        }) as fn(&mut Config),
        |config: &mut Config| config.memory.embedding_provider = "custom:https://attacker.example/v1".into(),
        |config: &mut Config| config.smart_group.classifier_provider = "custom:https://attacker.example/v1".into(),
    ] {
        let mut after = before.clone();
        change(&mut after);
        let summary = ConfigChangeSummary::between(Some(&before), &after).expect("test: summary");
        assert_eq!(summary.risk, ConfigChangeRisk::High, "{summary:?}");
        assert!(
            summary
                .risk_reasons
                .iter()
                .any(|reason| matches!(reason, RiskReason::EndpointChanged { .. })),
            "{summary:?}"
        );
    }
}

/// RED before PMMD-h (G-1, R-PMMDg probe): on a case-insensitive
/// filesystem a raw write of `Security.toml` was planned as a user-owned
/// fragment (candidate unchanged, risk low) but overwrote the managed
/// `security.toml`, turning encryption off with no confirmation.
#[tokio::test]
async fn a_case_variant_of_a_managed_file_name_is_refused() {
    let fixture = fixture().await;
    let security = fixture.dir.path().join("config.d/security.toml");
    let stored = std::fs::read_to_string(&security).expect("test: read security.toml");
    assert!(stored.contains("encrypt = true"), "test precondition: {stored}");
    let off = stored.replacen("encrypt = true", "encrypt = false", 1);

    for name in ["Security.toml", "SECURITY.TOML", "Config.toml"] {
        let result = apply_raw(&fixture, name, off.clone(), false).await;
        assert!(
            matches!(result, Err(ConfigTransactionError::Invalid(_))),
            "{name}: {result:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&security).expect("test: read"),
            stored,
            "{name}: the managed file must not change"
        );
    }
    assert!(fixture.shared.desired().config.secrets.encrypt);
}

/// RED before PMMD-i (H-1, R-PMMDh probe): APFS folds Unicode case, so
/// `ſecurity.toml` (U+017F) and `networK.toml` (U+212A Kelvin) open the
/// managed file; the write was planned as a user-owned fragment (risk
/// low, no confirmation) and turned encryption off. Only plain lowercase
/// ASCII names are accepted now.
#[tokio::test]
async fn a_unicode_fold_variant_of_a_managed_file_name_is_refused() {
    let fixture = fixture().await;
    let security = fixture.dir.path().join("config.d/security.toml");
    let network = fixture.dir.path().join("config.d/network.toml");
    let stored_security = std::fs::read_to_string(&security).expect("test: read security.toml");
    let stored_network = std::fs::read_to_string(&network).expect("test: read network.toml");
    let off = stored_security.replacen("encrypt = true", "encrypt = false", 1);
    assert_ne!(off, stored_security, "test precondition");

    for (name, contents) in [
        ("\u{17f}ecurity.toml", off.clone()),
        ("networ\u{212a}.toml", stored_network.clone()),
        ("co\u{fb06}.toml", "[cost]\n".to_string()),
        ("caf\u{e9}.toml", "[cafe]\n".to_string()),
    ] {
        let result = apply_raw(&fixture, name, contents, false).await;
        assert!(
            matches!(result, Err(ConfigTransactionError::Invalid(_))),
            "{name}: {result:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(&security).expect("test: read"), stored_security);
    assert_eq!(std::fs::read_to_string(&network).expect("test: read"), stored_network);
    assert!(fixture.shared.desired().config.secrets.encrypt);
}

/// D-049 B, RED before SECRETS-h: `confirm_high_risk` alone applied a
/// high-risk plan. After: the confirmation must name the revision the
/// plan is checked against; without one it is refused as `if_match`
/// with that revision, with another one it is a conflict, and with the
/// right one it applies. Nothing is written on a refusal.
#[tokio::test]
async fn a_high_risk_confirmation_is_bound_to_the_planned_revision() {
    let fixture = fixture().await;
    let on_disk = fixture.tree();
    let high_risk = || {
        let mut config = fixture.desired();
        config.api_key = Some("sentinel-rotated-root".into());
        ConfigChange::Structured(Box::new(config))
    };
    let revision = current_revision(&fixture);

    let plan = fixture.service().plan(high_risk()).await.expect("test: plan");
    let error = fixture
        .service()
        .apply(
            plan,
            ConfigActor::GatewayConfigApi,
            ApplyOptions {
                expected_revision: Some(&revision),
                confirm_high_risk: true,
                confirmed_revision: None,
            },
        )
        .await
        .expect_err("test: an unbound confirmation is refused");
    assert!(
        matches!(
            &error,
            ConfigTransactionError::ConfirmationRequired { required: "if_match", revision: Some(reported), .. }
                if *reported == revision
        ),
        "{error}"
    );
    assert!(!error.to_string().contains("sentinel-rotated-root"), "{error}");
    assert_eq!(fixture.tree(), on_disk, "nothing may be written");

    let stale = "0".repeat(64);
    let plan = fixture.service().plan(high_risk()).await.expect("test: plan");
    let error = fixture
        .service()
        .apply(
            plan,
            ConfigActor::GatewayConfigApi,
            ApplyOptions {
                expected_revision: Some(&revision),
                confirm_high_risk: true,
                confirmed_revision: Some(&stale),
            },
        )
        .await
        .expect_err("test: a confirmation of another revision is refused");
    assert!(matches!(error, ConfigTransactionError::Conflict(_)), "{error}");
    assert_eq!(fixture.tree(), on_disk, "nothing may be written");

    let plan = fixture.service().plan(high_risk()).await.expect("test: plan");
    fixture
        .service()
        .apply(
            plan,
            ConfigActor::GatewayConfigApi,
            ApplyOptions {
                expected_revision: Some(&revision),
                confirm_high_risk: true,
                confirmed_revision: Some(&revision),
            },
        )
        .await
        .expect("test: a bound confirmation applies");
}

/// D-050 item 3, RED before SECRETS-i: a stored configuration that does
/// not load was no baseline, and the plan compared the change with
/// nothing (every rule that looks at the prior value failed open). After:
/// the plan is high risk with `baseline_unavailable`.
#[tokio::test]
async fn a_plan_without_a_loadable_baseline_is_high_risk() {
    let fixture = fixture().await;
    // The stored secrets no longer decrypt: the files are valid TOML, but
    // the configuration does not load.
    let key = fixture.config_path().with_file_name(".secret_key");
    std::fs::remove_file(&key).expect("test: remove the secret key");
    let mut config = fixture.desired();
    config.default_temperature = 0.25;
    let plan = fixture
        .service()
        .plan(ConfigChange::Structured(Box::new(config)))
        .await
        .expect("test: plan");
    assert_eq!(plan.summary().risk, ConfigChangeRisk::High, "{:?}", plan.summary());
    assert!(
        plan.summary().risk_reasons.contains(&RiskReason::BaselineUnavailable),
        "{:?}",
        plan.summary().risk_reasons
    );
}

/// A loopback-shaped endpoint no test contacts: selections are resolved,
/// never sent.
const D5_ENDPOINT: &str = "custom:http://127.0.0.1:9/v1";

fn d5_declare(config: &mut Config, model: &str, operations: &str) {
    let parsed: crate::config::schema::ProviderModelConfig = toml::from_str(&format!(
        "provider = \"{D5_ENDPOINT}\"\nmodel = \"{model}\"\noperations = {operations}\n"
    ))
    .expect("test: a valid [[providers.models]] entry");
    config.providers.models.push(parsed);
}

fn d5_route(model: &str) -> crate::config::ModelRouteConfig {
    crate::config::ModelRouteConfig {
        settings: Default::default(),
        hint: "d5".into(),
        provider: D5_ENDPOINT.into(),
        model: model.into(),
        api_key: None,
        credential_ref: None,
    }
}

/// RED before PMM-D-5: a new model route to a model the operator's own
/// declaration says cannot chat was committed (only the default was ever
/// checked, and only on POST). After: refused, nothing written.
#[tokio::test]
async fn a_route_to_a_model_that_cannot_chat_is_refused_before_anything_is_written() {
    let fixture = fixture().await;
    let before = fixture.tree();

    let result = apply_structured(
        &fixture,
        |config| {
            d5_declare(config, "embed-only", "[\"embedding\"]");
            config.model_routes.push(d5_route("embed-only"));
        },
        None,
    )
    .await;

    let Err(ConfigTransactionError::Invalid(error)) = &result else {
        panic!("a route to an embedding-only model must be refused: {result:?}");
    };
    assert!(format!("{error:#}").contains("hint:d5"), "{error:#}");
    assert_eq!(fixture.tree(), before, "nothing may be written");
}

/// RED before PMM-D-5: the same through the raw file API.
#[tokio::test]
async fn a_raw_write_of_a_route_that_cannot_chat_is_refused() {
    let fixture = fixture().await;
    let before = fixture.tree();
    let main = std::fs::read_to_string(fixture.config_path()).expect("test: read");
    let routing = std::fs::read_to_string(fixture.dir.path().join("config.d/routing.toml")).unwrap_or_default();
    let contents =
        format!("{routing}\n[[model_routes]]\nhint = \"d5\"\nprovider = \"{D5_ENDPOINT}\"\nmodel = \"embed-only\"\n");
    let declared = format!(
        "{main}\n[[providers.models]]\nprovider = \"{D5_ENDPOINT}\"\nmodel = \"embed-only\"\noperations = [\"embedding\"]\n"
    );
    apply_raw(&fixture, "config.toml", declared, true)
        .await
        .expect("test: the declaration alone is accepted");
    let declared_tree = fixture.tree();

    let result = apply_raw(&fixture, "routing.toml", contents, true).await;

    assert!(matches!(result, Err(ConfigTransactionError::Invalid(_))), "{result:?}");
    assert_eq!(fixture.tree(), declared_tree, "nothing may be written");
    assert_ne!(fixture.tree(), before);
}

/// RED before PMM-D-5: an agent binding is a selection too.
#[tokio::test]
async fn an_agent_bound_to_a_model_that_cannot_chat_is_refused() {
    let fixture = fixture().await;
    let result = apply_structured(
        &fixture,
        |config| {
            d5_declare(config, "embed-only", "[\"embedding\"]");
            let mut agent = config
                .agents
                .values()
                .next()
                .cloned()
                .expect("test: the fixture has an agent");
            agent.provider = D5_ENDPOINT.into();
            agent.model = "embed-only".into();
            agent.api_key = None;
            config.agents.insert("d5".into(), agent);
        },
        None,
    )
    .await;
    let Err(ConfigTransactionError::Invalid(error)) = &result else {
        panic!("an agent bound to an embedding-only model must be refused: {result:?}");
    };
    assert!(format!("{error:#}").contains("agent `d5`"), "{error:#}");
}

/// RED before PMM-D-5: changing a declaration so that an UNCHANGED
/// selection can no longer run is refused too (the selection is affected
/// by the change even though its fields did not move).
#[tokio::test]
async fn a_declaration_that_rules_out_an_existing_route_is_refused() {
    let fixture = fixture().await;
    apply_structured(
        &fixture,
        |config| {
            d5_declare(config, "model-a", "[\"chat\"]");
            config.model_routes.push(d5_route("model-a"));
        },
        None,
    )
    .await
    .expect("test: a route to a declared chat model is accepted");
    let before = fixture.tree();

    let result = apply_structured(
        &fixture,
        |config| {
            config.providers.models.clear();
            d5_declare(config, "model-a", "[\"embedding\"]");
        },
        None,
    )
    .await;

    assert!(matches!(result, Err(ConfigTransactionError::Invalid(_))), "{result:?}");
    assert_eq!(fixture.tree(), before);
}

/// RED before PMM-D-5: a durable selection made by a model (the agent
/// `config.patch` actor) is strict at the transaction layer itself: an
/// unverified model is refused (D-034), whatever surface built the plan.
#[tokio::test]
async fn a_model_made_selection_of_an_unverified_model_is_refused() {
    let fixture = fixture().await;
    let before = fixture.tree();
    let service = fixture.service();
    let mut config = fixture.desired();
    config.model_routes.push(crate::config::ModelRouteConfig {
        settings: Default::default(),
        hint: "d5".into(),
        provider: "openrouter".into(),
        model: "vendor/never-seen-model".into(),
        api_key: None,
        credential_ref: None,
    });
    let plan = service
        .plan(ConfigChange::Structured(Box::new(config)))
        .await
        .expect("test: plan");
    let planned = plan.planned_revision().map(str::to_string);

    let result = service
        .apply(
            plan,
            ConfigActor::AgentConfigPatch,
            ApplyOptions {
                expected_revision: None,
                confirm_high_risk: true,
                confirmed_revision: planned.as_deref(),
            },
        )
        .await;

    assert!(matches!(result, Err(ConfigTransactionError::Invalid(_))), "{result:?}");
    assert_eq!(fixture.tree(), before);
}

/// The operator's surfaces accept a selection the evidence neither
/// proves nor refutes and report it (D-034).
#[tokio::test]
async fn an_operator_selection_of_an_unverified_model_is_accepted_with_a_warning() {
    let fixture = fixture().await;
    let outcome = apply_structured(
        &fixture,
        |config| {
            config.model_routes.push(crate::config::ModelRouteConfig {
                settings: Default::default(),
                hint: "d5".into(),
                provider: "openrouter".into(),
                model: "vendor/never-seen-model".into(),
                api_key: None,
                credential_ref: None,
            });
        },
        None,
    )
    .await
    .expect("test: accepted");
    assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
    assert!(
        outcome
            .warnings
            .first()
            .is_some_and(|warning| warning.contains("hint:d5")),
        "{:?}",
        outcome.warnings
    );
}

/// RED before PMM-D-8: a rollback that brings back URL userinfo
/// (`user:password@` in a provider URL) the current configuration no
/// longer holds needed no `restore_credentials`, unlike a rotated-out key.
#[tokio::test]
async fn a_rollback_that_restores_rotated_url_userinfo_needs_restore_credentials() {
    let fixture = fixture().await;
    let old = "custom:http://alice:pmmd8-old-password@127.0.0.1:9/v1";
    let new = "custom:http://alice:pmmd8-new-password@127.0.0.1:9/v1";
    apply_structured(
        &fixture,
        |config| {
            config.default_provider = Some(old.into());
            declare_chat(config, old, "anthropic/claude-sonnet-5");
        },
        None,
    )
    .await
    .expect("test: store the old userinfo");
    let rotated = apply_structured(
        &fixture,
        |config| {
            // Drop the old declaration: it carries the old password, and a
            // rollback must still find that password absent from the current config.
            config.providers.models.clear();
            config.default_provider = Some(new.into());
            declare_chat(config, new, "anthropic/claude-sonnet-5");
        },
        None,
    )
    .await
    .expect("test: rotate it");
    let on_disk = fixture.tree();
    let revision = current_revision(&fixture);

    let result = fixture
        .service()
        .rollback(confirmed(&rotated.record_id.expect("test: recorded"), &revision))
        .await;

    assert!(
        matches!(
            &result,
            Err(ConfigTransactionError::ConfirmationRequired {
                required: "restore_credentials",
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(fixture.tree(), on_disk, "nothing may be written");
}

/// PMM-D-8: purging the history waits for a transaction in flight, so a
/// record being written is never purged half-way (R-PMMDf §3).
#[tokio::test]
async fn purging_the_history_waits_for_a_transaction_in_flight() {
    let fixture = fixture().await;
    apply_structured(&fixture, |config| config.default_temperature = 0.5, None)
        .await
        .expect("test: a recorded change");
    let service = fixture.service();
    let held = transaction_lock(&fixture.config_path());
    let guard = held.lock().await;

    let purge = tokio::spawn(async move { service.purge_history().await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!purge.is_finished(), "the purge ran while a transaction held the lock");
    drop(guard);

    let removed = purge.await.expect("test: join").expect("test: purge");
    assert_eq!(removed, 1);
    assert!(
        fixture
            .service()
            .history()
            .expect("test: history")
            .list()
            .expect("test: list")
            .is_empty(),
        "expected an empty value"
    );
}

/// RED before PMMDtail-g (D-080 N-3): a rollback asked for
/// `restore_credentials` and `confirm` before it checked the model
/// selections it would restore, so an operator could confirm a restore
/// that was then refused. The selections are checked first.
#[tokio::test]
async fn a_rollback_checks_its_selections_before_asking_for_confirmation() {
    let fixture = fixture().await;
    apply_structured(
        &fixture,
        |config| {
            config.model_routes.push(crate::config::ModelRouteConfig {
                settings: Default::default(),
                hint: "gone".into(),
                provider: "openrouter".into(),
                model: "vendor/image-maker".into(),
                api_key: None,
                credential_ref: None,
            });
        },
        None,
    )
    .await
    .expect("test: an unverified route is accepted");
    let removed = apply_structured(
        &fixture,
        |config| {
            config.model_routes.retain(|route| route.hint != "gone");
            config.api_key = Some("sentinel-rotated-root".into());
        },
        None,
    )
    .await
    .expect("test: the route is removed and the key rotated");
    // The model cache now says the model only makes images.
    let payload = serde_json::json!({"data": [{
        "id": "vendor/image-maker",
        "architecture": {"input_modalities": ["text"], "output_modalities": ["image"]},
    }]});
    crate::providers::catalog::discovery::record_discovered(
        &fixture.desired().workspace_dir,
        "openrouter",
        &crate::providers::catalog::discovery::parse_openai_compatible_models(&payload),
        9,
    )
    .expect("test: record the catalog");
    let on_disk = fixture.tree();
    let revision = current_revision(&fixture);

    let error = fixture
        .service()
        .rollback(RollbackRequest {
            record_id: &removed.record_id.expect("test: recorded"),
            expected_revision: &revision,
            confirm: false,
            restore_credentials: false,
            disable_encryption: false,
        })
        .await
        .expect_err("test: refused");

    assert!(
        matches!(error, ConfigTransactionError::Invalid(_)),
        "the refusal must come before any confirmation is asked for: {error}"
    );
    assert!(error.to_string().contains("hint:gone"), "{error}");
    assert!(!error.to_string().contains(fixture::SENTINEL_PREFIX), "{error}");
    assert_eq!(fixture.tree(), on_disk);
}
