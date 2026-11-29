use super::*;
use crate::config::generation::{ConfigGeneration, ConfigGenerationParticipant, PreparedConfigGeneration};
use crate::config::secret_paths::fixture;
use std::collections::BTreeMap;

/// A runtime participant that refuses any generation whose default
/// temperature is above 1.5, as a provider rebuild refuses a bad default.
struct RefusesHotTemperature;

struct Accepted;

impl PreparedConfigGeneration for Accepted {
    fn commit(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn rollback(&mut self) {}
}

impl ConfigGenerationParticipant for RefusesHotTemperature {
    fn name(&self) -> &'static str {
        "test_refuses_hot_temperature"
    }

    fn prepares_for_field(&self, field: &str) -> bool {
        field == "default_temperature"
    }

    fn prepare(
        &self,
        generation: Arc<ConfigGeneration>,
        _changed_fields: &[String],
    ) -> anyhow::Result<Box<dyn PreparedConfigGeneration>> {
        if generation.effective.default_temperature > 1.5 {
            anyhow::bail!("test participant refuses a temperature above 1.5");
        }
        Ok(Box::new(Accepted))
    }
}

/// A participant of the CLI's own validation reload that, while the CLI
/// activates, plays a running PRX settling the deferred record as
/// `activated`, then refuses the CLI's activation.
struct SettlesThenRefuses {
    config_path: PathBuf,
}

struct RefusesCliActivation;

impl ConfigGenerationParticipant for RefusesCliActivation {
    fn name(&self) -> &'static str {
        "test_refuses_cli_activation"
    }

    fn prepares_for_field(&self, field: &str) -> bool {
        field == "default_temperature"
    }

    fn prepare(
        &self,
        _generation: Arc<ConfigGeneration>,
        _changed_fields: &[String],
    ) -> anyhow::Result<Box<dyn PreparedConfigGeneration>> {
        anyhow::bail!("test CLI activation refused")
    }
}

impl ConfigGenerationParticipant for SettlesThenRefuses {
    fn name(&self) -> &'static str {
        "test_settles_then_refuses"
    }

    fn prepares_for_field(&self, field: &str) -> bool {
        field == "default_temperature"
    }

    fn prepare(
        &self,
        _generation: Arc<ConfigGeneration>,
        _changed_fields: &[String],
    ) -> anyhow::Result<Box<dyn PreparedConfigGeneration>> {
        let history = ConfigHistory::for_config(&self.config_path)?;
        for mut record in history.list()? {
            if record.status == RecordStatus::ActivationDeferred {
                record.status = RecordStatus::Activated;
                history.update(&mut record)?;
            }
        }
        anyhow::bail!("test participant refuses after the daemon settled the change")
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    shared: SharedConfig,
    _participant: Arc<dyn ConfigGenerationParticipant>,
}

impl Fixture {
    fn config_path(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn tree(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        out.insert(
            self.config_path(),
            std::fs::read(self.config_path()).expect("test: read config.toml"),
        );
        if let Ok(entries) = std::fs::read_dir(self.dir.path().join("config.d")) {
            for entry in entries {
                let path = entry.expect("test: entry").path();
                out.insert(path.clone(), std::fs::read(&path).expect("test: read fragment"));
            }
        }
        out
    }

    fn service(&self) -> ConfigTransactions {
        ConfigTransactions::new(Arc::clone(&self.shared))
    }

    fn desired(&self) -> Config {
        self.shared.desired().config.as_ref().clone()
    }
}

/// The secret fixture saved in the split layout and loaded through the
/// real load path, with the refusing participant registered.
async fn fixture() -> Fixture {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let mut config = fixture::config_in(dir.path());
    // The confirmation tests exercise the rule below Full (at Full none is demanded).
    config.autonomy.level = crate::security::AutonomyLevel::Supervised;
    crate::config::files::write_split_config(&config, false)
        .await
        .expect("test: write split fixture");
    let loaded = Config::load_from_path(&config.config_path, config.workspace_dir.clone()).expect("test: load fixture");
    let shared = crate::config::new_shared(loaded);
    let participant: Arc<dyn ConfigGenerationParticipant> = Arc::new(RefusesHotTemperature);
    shared.register_participant(&participant);
    Fixture {
        dir,
        shared,
        _participant: participant,
    }
}

async fn apply_structured(
    fixture: &Fixture,
    change: impl FnOnce(&mut Config),
    expected: Option<&str>,
) -> Result<ConfigTransactionOutcome, ConfigTransactionError> {
    let service = fixture.service();
    let mut config = fixture.desired();
    change(&mut config);
    let plan = service.plan(ConfigChange::Structured(Box::new(config))).await?;
    // The confirmation names the revision the change is checked against.
    let planned = plan.planned_revision().map(str::to_string);
    service
        .apply(
            plan,
            ConfigActor::GatewayConfigApi,
            ApplyOptions {
                expected_revision: expected,
                confirm_high_risk: true,
                confirmed_revision: expected.or(planned.as_deref()),
            },
        )
        .await
}

#[tokio::test]
async fn an_activated_change_is_recorded_with_its_redacted_plan() {
    let fixture = fixture().await;
    let generation = fixture.shared.active_generation_id();

    let outcome = apply_structured(&fixture, |config| config.default_temperature = 0.4, None)
        .await
        .expect("test: apply");

    assert_ne!(fixture.shared.active_generation_id(), generation);
    assert!((fixture.shared.load_full().default_temperature - 0.4).abs() < f64::EPSILON);
    let record_id = outcome.record_id.expect("test: recorded");
    let record = fixture
        .service()
        .history()
        .expect("test: history")
        .get(&record_id)
        .expect("test: record");
    assert_eq!(record.status, RecordStatus::Activated);
    assert_eq!(
        record
            .summary
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect::<Vec<_>>(),
        vec!["default_temperature"]
    );
    assert_eq!(
        record.committed_revision,
        ConfigTransactions::base_revision(&fixture.shared.desired())
    );
}

/// Apply `change` as the `prx` CLI does: a process without the daemon's
/// participants, recording `activation_deferred`.
async fn apply_deferred(fixture: &Fixture, change: impl FnOnce(&mut Config)) -> String {
    let cli = ConfigTransactions::new(crate::config::new_shared(fixture.desired())).deferring_activation();
    let mut config = fixture.desired();
    change(&mut config);
    let plan = cli
        .plan(ConfigChange::Structured(Box::new(config)))
        .await
        .expect("test: plan");
    let outcome = cli
        .apply(plan, ConfigActor::Cli, ApplyOptions::default())
        .await
        .expect("test: the CLI writes it");
    let record = outcome.record_id.expect("test: recorded");
    assert_eq!(
        fixture
            .service()
            .history()
            .expect("test: history")
            .get(&record)
            .expect("test: record")
            .status,
        RecordStatus::ActivationDeferred
    );
    record
}

/// What the watcher saw of a successful reload.
fn watcher_active(report: &ConfigApplyReport) -> WatcherActivation {
    WatcherActivation {
        revision: report.desired_source_revision.fingerprint_sha256.clone(),
        outcome: WatcherOutcome::Active {
            restart_required: report.restart_required.clone(),
        },
    }
}

/// What the watcher saw of a refused reload: bound to the revision the
/// reload evaluated.
fn watcher_refused(fixture: &Fixture, error: &anyhow::Error) -> WatcherActivation {
    WatcherActivation {
        revision: fixture
            .shared
            .status()
            .last_failure
            .and_then(|failure| failure.desired_source_revision)
            .map(|revision| revision.fingerprint_sha256)
            .expect("test: the refused reload names its revision"),
        outcome: WatcherOutcome::Refused {
            reason: format!("{error:#}"),
        },
    }
}

fn record_of(fixture: &Fixture, id: &str) -> HistoryRecord {
    fixture
        .service()
        .history()
        .expect("test: history")
        .get(id)
        .expect("test: record")
}

/// RED before PMM-H (D-085 F-4): a change the CLI wrote stayed
/// `activation_deferred` whatever the running PRX did with it. The
/// daemon's watcher now settles it: `activated` when the reload took it.
#[tokio::test]
async fn the_watcher_marks_a_deferred_change_it_activated() {
    let fixture = fixture().await;
    let record = apply_deferred(&fixture, |config| config.default_temperature = 0.4).await;

    let report = fixture
        .shared
        .reload_from_disk(ConfigReloadTrigger::FileWatcher)
        .expect("test: the daemon takes it");
    let settled = fixture
        .service()
        .settle_deferred_activation(watcher_active(&report))
        .await;

    assert_eq!(settled, Settlement::Settled(RecordStatus::Activated));
    let stored = record_of(&fixture, &record);
    assert_eq!(stored.status, RecordStatus::Activated);
    assert_eq!(stored.active_generation, Some(fixture.shared.active_generation_id().0));
    // Settled once: nothing names the revision any more.
    assert_eq!(
        fixture
            .service()
            .settle_deferred_activation(watcher_active(&report))
            .await,
        Settlement::NotYet
    );
}

/// RED before PMM-H (D-085 F-4): a CLI change the running PRX refused
/// stayed on disk (desired and active disagreed) and the record said
/// `activation_deferred`. The watcher now restores the before-image,
/// re-activates it, and records `rolled_back` with the reason.
#[tokio::test]
async fn the_watcher_restores_a_deferred_change_it_refused() {
    let fixture = fixture().await;
    let before = fixture.tree();
    let generation = fixture.shared.active_generation_id();
    let record = apply_deferred(&fixture, |config| config.default_temperature = 1.9).await;
    assert_ne!(fixture.tree(), before, "test precondition: the CLI wrote the change");

    let refused = fixture
        .shared
        .reload_from_disk(ConfigReloadTrigger::FileWatcher)
        .expect_err("test: the daemon's participant refuses it");
    let settled = fixture
        .service()
        .settle_deferred_activation(watcher_refused(&fixture, &refused))
        .await;

    assert_eq!(settled, Settlement::Settled(RecordStatus::RolledBack));
    assert_eq!(fixture.tree(), before, "the refused change is still on disk");
    assert!((fixture.shared.load_full().default_temperature - 1.9).abs() > f64::EPSILON);
    let stored = record_of(&fixture, &record);
    assert_eq!(stored.status, RecordStatus::RolledBack);
    let reason = stored.reason.unwrap_or_default();
    assert!(reason.contains("refuses a temperature above 1.5"), "{reason}");
    assert!(fixture.shared.active_generation_id().0 >= generation.0);
}

/// RED before PMMH-f (D-101 F-1, R-PMMH race A): a second CLI write that
/// lands between the watcher's refused reload of the first and its
/// settlement was compensated with the first write's refusal (the valid
/// second change rolled back, the refused content written back). The
/// settlement is bound to the refused revision now: nothing is restored
/// over the later write, the refused record becomes `superseded`, and
/// the second record is left for its own outcome.
#[tokio::test]
async fn a_refusal_never_restores_over_a_later_write() {
    let fixture = fixture().await;
    let first = apply_deferred(&fixture, |config| config.default_temperature = 1.9).await;
    let refused = fixture
        .shared
        .reload_from_disk(ConfigReloadTrigger::FileWatcher)
        .expect_err("test: the daemon's participant refuses it");
    let seen = watcher_refused(&fixture, &refused);
    // The second write lands before the settlement.
    let second = apply_deferred(&fixture, |config| config.default_temperature = 0.4).await;
    let after_second = fixture.tree();

    let settled = fixture.service().settle_deferred_activation(seen).await;

    assert_eq!(settled, Settlement::Settled(RecordStatus::Superseded));
    assert_eq!(fixture.tree(), after_second, "the later write was reverted");
    assert_eq!(record_of(&fixture, &first).status, RecordStatus::Superseded);
    assert_eq!(record_of(&fixture, &second).status, RecordStatus::ActivationDeferred);
    // The second write's own outcome settles it.
    let report = fixture
        .shared
        .reload_from_disk(ConfigReloadTrigger::FileWatcher)
        .expect("test: the daemon takes the second write");
    assert_eq!(
        fixture
            .service()
            .settle_deferred_activation(watcher_active(&report))
            .await,
        Settlement::Settled(RecordStatus::Activated)
    );
    assert_eq!(record_of(&fixture, &second).status, RecordStatus::Activated);
}

#[tokio::test]
async fn a_stale_refusal_after_return_to_baseline_does_not_restore_over_a_newer_write() {
    let fixture = fixture().await;
    let baseline = fixture.tree();
    let baseline_revision =
        crate::config::files::current_config_revision(&fixture.config_path()).expect("test: baseline revision");
    let first = apply_deferred(&fixture, |config| config.default_temperature = 1.9).await;
    let refused = fixture
        .shared
        .reload_from_disk(ConfigReloadTrigger::FileWatcher)
        .expect_err("test: watcher refuses R1 before settlement");
    let seen = watcher_refused(&fixture, &refused);

    // Stage the exact R0 files while the captured R1 refusal is still
    // pending. The CLI's structured rendering is not byte-identical.
    for (path, bytes) in baseline {
        std::fs::write(path, bytes).expect("test: restore exact R0 file");
    }
    assert_eq!(
        crate::config::files::current_config_revision(&fixture.config_path()).expect("test: R0 revision"),
        baseline_revision,
        "test: R0 returned to byte-identical files"
    );
    let second = apply_deferred(&fixture, |config| config.default_temperature = 0.4).await;
    let after_second = fixture.tree();

    assert_eq!(
        fixture.service().settle_deferred_activation(seen).await,
        Settlement::Settled(RecordStatus::Superseded)
    );
    assert_eq!(fixture.tree(), after_second, "stale R1 outcome restored over R2");
    assert_eq!(record_of(&fixture, &first).status, RecordStatus::Superseded);
    assert_eq!(record_of(&fixture, &second).status, RecordStatus::ActivationDeferred);

    let report = fixture
        .shared
        .reload_from_disk(ConfigReloadTrigger::FileWatcher)
        .expect("test: watcher loads R2");
    assert_eq!(
        fixture
            .service()
            .settle_deferred_activation(watcher_active(&report))
            .await,
        Settlement::Settled(RecordStatus::Activated)
    );
    assert_eq!(record_of(&fixture, &second).status, RecordStatus::Activated);
}

/// RED before PMMH-f (D-101 F-1, R-PMMH race B): the CLI recorded its
/// committed revision only after its own validation reload, so a
/// watcher reload that ran first found no record and nothing retried. The
/// revision is recorded right after the commit now, and an outcome that
/// finds no record yet reports `NotYet`, so the watcher retries and
/// settles it once the record names the revision.
#[tokio::test]
async fn an_outcome_that_finds_no_record_yet_is_settled_on_retry() {
    let fixture = fixture().await;
    let record = apply_deferred(&fixture, |config| config.default_temperature = 0.4).await;
    let recorded = record_of(&fixture, &record);
    let committed = recorded
        .committed_revision
        .clone()
        .expect("test: recorded right after the commit");
    assert_eq!(
        Some(committed.as_str()),
        crate::config::files::current_config_revision(&fixture.config_path())
            .ok()
            .as_deref()
    );
    // The window before the CLI recorded its commit.
    let history = fixture.service().history().expect("test: history");
    let mut hidden = recorded.clone();
    hidden.status = RecordStatus::Pending;
    hidden.committed_revision = None;
    history.update(&mut hidden).expect("test: hide the record");
    let report = fixture
        .shared
        .reload_from_disk(ConfigReloadTrigger::FileWatcher)
        .expect("test: the daemon takes it");
    assert_eq!(
        fixture
            .service()
            .settle_deferred_activation(watcher_active(&report))
            .await,
        Settlement::NotYet
    );
    // The CLI records it; the retry settles it.
    let mut shown = recorded;
    history.update(&mut shown).expect("test: record it");
    assert_eq!(
        fixture
            .service()
            .settle_deferred_activation(watcher_active(&report))
            .await,
        Settlement::Settled(RecordStatus::Activated)
    );
}

/// RED before PMMH-f (D-101 F-4): the transaction scrubbed its reasons by
/// replacing every secret value of the candidate as a substring, so a
/// short value garbled unrelated words of a refusal ("a *** above
/// 1.5"). Reasons are redacted by shape now: the refusal reads as
/// written, and a secret-shaped token is still masked.
#[tokio::test]
async fn a_refusal_reason_is_not_garbled_by_a_secret_value() {
    let fixture = fixture().await;
    let error = apply_structured(
        &fixture,
        |config| {
            config.api_key = Some("temperature".into());
            config.default_temperature = 1.9;
        },
        None,
    )
    .await
    .expect_err("test: the participant refuses");
    let ConfigTransactionError::NotApplied { reason, record_id, .. } = error else {
        panic!("expected NotApplied, got {error}");
    };
    assert!(reason.contains("refuses a temperature above 1.5"), "{reason}");
    let stored = record_of(&fixture, &record_id.expect("test: recorded"));
    assert!(
        stored
            .reason
            .unwrap_or_default()
            .contains("refuses a temperature above 1.5"),
        "the history reason was garbled"
    );
    assert!(
        !redacted_reason("provider said: invalid key sk-proj-abcdefghijklmnopqrstuvwxyz0123")
            .contains("abcdefghijklmnop"),
        "a secret-shaped token must stay masked"
    );
}

/// RED before PMMH-g (D-104 C-4): when the CLI's own validation
/// reload failed after a running PRX had already settled its change,
/// the CLI compensated anyway and overwrote the settled record. A
/// settled record is left as it is now, and so are the files.
#[tokio::test]
async fn the_cli_never_overwrites_a_settled_record() {
    let fixture = fixture().await;
    let cli_shared = crate::config::new_shared(fixture.desired());
    let participant: Arc<dyn ConfigGenerationParticipant> = Arc::new(SettlesThenRefuses {
        config_path: fixture.config_path(),
    });
    cli_shared.register_participant(&participant);
    let cli = ConfigTransactions::new(cli_shared).deferring_activation();
    let mut config = fixture.desired();
    config.default_temperature = 0.4;
    let plan = cli
        .plan(ConfigChange::Structured(Box::new(config)))
        .await
        .expect("test: plan");

    let error = cli
        .apply(plan, ConfigActor::Cli, ApplyOptions::default())
        .await
        .expect_err("test: the CLI's validation is refused");
    let ConfigTransactionError::NotApplied { record_id, reason, .. } = error else {
        panic!("expected NotApplied, got {error}");
    };
    let record = record_of(&fixture, &record_id.expect("test: recorded"));

    assert_eq!(
        record.status,
        RecordStatus::Activated,
        "the settled record was overwritten"
    );
    assert!(reason.contains("already settled"), "{reason}");
    let on_disk = Config::load_from_path(&fixture.config_path(), fixture.desired().workspace_dir).expect("test: load");
    assert!(
        (on_disk.default_temperature - 0.4).abs() < f64::EPSILON,
        "the settled change was undone"
    );
}

/// The other process starts settlement after the CLI read its deferred
/// record. It must wait for the CLI's compensation and then see the
/// final status, rather than marking a restored change as activated.
#[tokio::test]
async fn a_settlement_after_the_cli_read_cannot_race_compensation() {
    use fs2::FileExt as _;

    let fixture = fixture().await;
    let cli_shared = crate::config::new_shared(fixture.desired());
    let participant: Arc<dyn ConfigGenerationParticipant> = Arc::new(RefusesCliActivation);
    cli_shared.register_participant(&participant);
    let mut cli = ConfigTransactions::new(cli_shared).deferring_activation();
    let history = cli.history().expect("test: history");
    let lock_path = fixture.dir.path().join(".config-history.settlement.lock");
    let contender = Arc::new(parking_lot::Mutex::new(None));
    let contender_for_hook = Arc::clone(&contender);
    cli.after_deferred_read = Some(Arc::new(move || {
        let second = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .expect("test: second lock handle");
        assert!(
            second.try_lock_exclusive().is_err(),
            "the CLI holds the cross-process lock after its status read"
        );
        let record = history
            .list()
            .expect("test: history")
            .into_iter()
            .find(|record| record.status == RecordStatus::ActivationDeferred)
            .expect("test: deferred record");
        let record_id = record.id;
        let history = history.clone();
        let (ready, started) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            ready.send(()).expect("test: contender ready");
            let _lock = history.lock_settlement().expect("test: contender lock");
            let mut stored = history.get(&record_id).expect("test: settled record");
            if stored.status == RecordStatus::ActivationDeferred {
                stored.status = RecordStatus::Activated;
                history.update(&mut stored).expect("test: settle");
            }
            stored.status
        });
        started.recv().expect("test: contender started");
        *contender_for_hook.lock() = Some(handle);
    }));
    let mut config = fixture.desired();
    config.default_temperature = 0.4;
    let plan = cli
        .plan(ConfigChange::Structured(Box::new(config)))
        .await
        .expect("test: plan");
    let error = cli
        .apply(plan, ConfigActor::Cli, ApplyOptions::default())
        .await
        .expect_err("test: CLI activation refused");
    let ConfigTransactionError::NotApplied { record_id, .. } = error else {
        panic!("expected NotApplied, got {error}");
    };
    let observed = contender
        .lock()
        .take()
        .expect("test: contender")
        .join()
        .expect("test: contender joined");
    assert_eq!(observed, RecordStatus::RolledBack);
    assert_eq!(
        record_of(&fixture, &record_id.expect("test: record id")).status,
        RecordStatus::RolledBack
    );
    let on_disk =
        Config::load_from_path(&fixture.config_path(), fixture.desired().workspace_dir).expect("test: restored config");
    assert_ne!(on_disk.default_temperature, 0.4);
}

/// RED before PMMH-g (D-104 C-5): a credential record that never reached
/// `credential_replaced` (`pending` after a crash, `commit_failed`) was
/// still offered for rollback. Restorability follows what the record
/// changed, not only its status.
#[tokio::test]
async fn an_unfinished_credential_record_is_not_rolled_back() {
    let fixture = fixture().await;
    let history = fixture.service().history().expect("test: history");
    let before = crate::config::files::current_before_image(&fixture.config_path()).expect("test: image");
    for status in [RecordStatus::Pending, RecordStatus::CommitFailed] {
        let mut record = history
            .create_pending(
                NewRecord {
                    actor: ConfigActor::Cli,
                    base_revision: None,
                    restores: None,
                    summary: ConfigChangeSummary::credential_reference_replaced("cred-x"),
                },
                &before,
            )
            .expect("test: record");
        record.status = status;
        history.update(&mut record).expect("test: update");
        assert!(!record.is_restorable());
        let error = fixture
            .service()
            .plan_rollback(&record.id)
            .await
            .expect_err("test: not restorable");
        assert!(
            error.to_string().contains("prx providers credential set"),
            "{status:?}: {error}"
        );
    }
}

/// D-104 C-1 ruling: a configuration with two embedding routes sharing
/// a hint keeps loading and accepts unrelated changes, but a change to
/// the embedding routes that creates or keeps a duplicate is refused,
/// with nothing written.
#[tokio::test]
async fn a_change_to_embedding_routes_may_not_keep_a_duplicate_hint() {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let route = |model: &str| crate::config::EmbeddingRouteConfig {
        hint: "semantic".into(),
        provider: "openai".into(),
        model: model.into(),
        dimensions: None,
        api_key: None,
        credential_ref: None,
    };
    let mut config = fixture::config_in(dir.path());
    config.embedding_routes = vec![route("text-embedding-3-small"), route("text-embedding-3-large")];
    crate::config::files::write_split_config(&config, false)
        .await
        .expect("test: write a stored duplicate");
    let loaded = Config::load_from_path(&config.config_path, config.workspace_dir.clone())
        .expect("test: an existing duplicate still loads");
    let service = ConfigTransactions::new(crate::config::new_shared(loaded.clone()));

    let mut unrelated = loaded.clone();
    unrelated.default_temperature = 0.3;
    service
        .plan(ConfigChange::Structured(Box::new(unrelated)))
        .await
        .expect("test: an unrelated change is planned");

    let mut kept = loaded.clone();
    if let Some(route) = kept.embedding_routes.last_mut() {
        route.model = "text-embedding-ada-002".into();
    }
    let error = service
        .plan(ConfigChange::Structured(Box::new(kept)))
        .await
        .expect_err("test: a change that keeps the duplicate is refused");
    assert!(error.to_string().contains("both use hint 'semantic'"), "{error}");

    let mut fixed = loaded;
    fixed.embedding_routes.truncate(1);
    service
        .plan(ConfigChange::Structured(Box::new(fixed)))
        .await
        .expect("test: removing the duplicate is planned");
}

/// D-101 F-2: a replaced credential's record is not restorable; a
/// rollback of it is refused with the way to set the credential again.
#[tokio::test]
async fn a_replaced_credential_record_is_not_rolled_back() {
    let fixture = fixture().await;
    let history = fixture.service().history().expect("test: history");
    let before = crate::config::files::current_before_image(&fixture.config_path()).expect("test: image");
    let mut record = history
        .create_pending(
            NewRecord {
                actor: ConfigActor::Cli,
                base_revision: None,
                restores: None,
                summary: ConfigChangeSummary::credential_reference_replaced("cred-x"),
            },
            &before,
        )
        .expect("test: record");
    record.status = RecordStatus::CredentialReplaced;
    history.update(&mut record).expect("test: update");
    let tree = fixture.tree();

    let error = fixture
        .service()
        .plan_rollback(&record.id)
        .await
        .expect_err("test: not restorable");
    assert!(error.to_string().contains("prx providers credential set"), "{error}");
    assert_eq!(fixture.tree(), tree);
}

/// RED before D-3 (the raw PUT and POST paths saved, then activated,
/// and left a refused candidate on disk): a refused activation restores
/// the exact before-image, keeps the active generation, re-aligns the
/// desired configuration, and records `rolled_back` without a secret.
#[tokio::test]
async fn a_refused_activation_restores_the_before_image() {
    let fixture = fixture().await;
    let before = fixture.tree();
    let generation = fixture.shared.active_generation_id();
    let revision = ConfigTransactions::base_revision(&fixture.shared.desired());

    let error = apply_structured(&fixture, |config| config.default_temperature = 1.9, None)
        .await
        .expect_err("test: the participant refuses");

    let ConfigTransactionError::NotApplied {
        record_id,
        reason,
        outcome,
    } = &error
    else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(*outcome, NotAppliedOutcome::Restored, "{error}");
    assert!(reason.contains("refuses a temperature"), "{reason}");
    assert!(
        error.to_string().contains("previous configuration was restored"),
        "{error}"
    );
    assert_eq!(fixture.tree(), before, "disk must hold the before-image again");
    assert_eq!(fixture.shared.active_generation_id(), generation);
    assert!(fixture.shared.desired().config.default_temperature < 1.5);
    assert_eq!(ConfigTransactions::base_revision(&fixture.shared.desired()), revision);

    let history = fixture.service().history().expect("test: history");
    let record = history
        .get(record_id.as_deref().expect("test: recorded"))
        .expect("test: record");
    assert_eq!(record.status, RecordStatus::RolledBack);
    let json = serde_json::to_string(&record).expect("test: json");
    assert!(!json.contains(fixture::SENTINEL_PREFIX), "{json}");
}

#[tokio::test]
async fn a_stale_base_revision_is_a_conflict_with_nothing_written() {
    let fixture = fixture().await;
    let base = ConfigTransactions::base_revision(&fixture.shared.desired()).expect("test: disk revision");
    // Another writer lands first.
    let manual = fixture.dir.path().join("config.d/memory.toml");
    let mut edited = std::fs::read_to_string(&manual).expect("test: read");
    edited.push_str("\n# another writer\n");
    std::fs::write(&manual, edited).expect("test: write");
    let on_disk = fixture.tree();
    let history_dir = fixture.dir.path().join(crate::config::manage::history::HISTORY_DIR);

    let error = apply_structured(&fixture, |config| config.default_temperature = 0.2, Some(&base))
        .await
        .expect_err("test: conflict");

    assert!(matches!(error, ConfigTransactionError::Conflict(_)), "{error}");
    assert_eq!(fixture.tree(), on_disk);
    assert!(!history_dir.exists(), "a refused commit records nothing");
}

#[tokio::test]
async fn an_injected_commit_failure_leaves_the_before_image_and_records_it() {
    let fixture = fixture().await;
    let before = fixture.tree();
    *crate::config::files::mutation_failure_hook()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(crate::config::files::MutationFailureHook {
        config_path: fixture.config_path(),
        writes_remaining: 1,
    });

    let error = apply_structured(&fixture, |config| config.default_temperature = 0.3, None)
        .await
        .expect_err("test: injected failure");

    assert!(matches!(error, ConfigTransactionError::Failed(_)), "{error}");
    assert_eq!(fixture.tree(), before, "the journal restores a partial write");
    let records = fixture
        .service()
        .history()
        .expect("test: history")
        .list()
        .expect("test: list");
    assert_eq!(records.len(), 1);
    assert_eq!(
        records.first().map(|record| record.status),
        Some(RecordStatus::CommitFailed)
    );
}

#[tokio::test]
async fn concurrent_transactions_based_on_one_revision_never_lose_an_update() {
    let fixture = fixture().await;
    let base = ConfigTransactions::base_revision(&fixture.shared.desired()).expect("test: revision");

    let first = apply_structured(&fixture, |config| config.default_temperature = 0.6, Some(&base));
    let second = apply_structured(
        &fixture,
        |config| {
            config.default_model = Some("second-writer".into());
            let provider = crate::providers::selection::default_provider(config).to_owned();
            declare_chat(config, &provider, "second-writer");
        },
        Some(&base),
    );
    let (first, second) = tokio::join!(first, second);

    let conflicts = [&first, &second]
        .iter()
        .filter(|result| matches!(result, Err(ConfigTransactionError::Conflict(_))))
        .count();
    assert_eq!(conflicts, 1, "exactly one writer wins: {first:?} / {second:?}");
}

#[tokio::test]
async fn raw_replacement_protects_secrets_outside_the_effective_config() {
    for filename in ["tools.toml", "zz-local.toml"] {
        let fixture = fixture().await;
        let target = fixture.dir.path().join("config.d").join(filename);
        let original = std::fs::read_to_string(&target).unwrap_or_default();
        let stored = format!("{original}\n[future_section]\nclient_secret = 'prx-hidden-fixture'\n");
        std::fs::write(&target, &stored).unwrap();
        let before = fixture.tree();
        let error = fixture
            .service()
            .plan(ConfigChange::RawFile {
                filename: filename.into(),
                contents: original.clone(),
                allow_secret_clear: false,
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("future_section.client_secret"), "{error}");
        assert!(error.to_string().contains("PUT /api/config/secrets"), "{error}");
        assert!(!error.to_string().contains("prx-hidden-fixture"), "{error}");
        assert_eq!(fixture.tree(), before);
        fixture
            .service()
            .plan(ConfigChange::RawFile {
                filename: filename.into(),
                contents: original,
                allow_secret_clear: true,
            })
            .await
            .unwrap();
        assert_eq!(fixture.tree(), before, "planning never writes");
    }
}

#[tokio::test]
async fn raw_replacement_requires_permission_when_the_stored_file_cannot_be_inspected() {
    for (filename, broken) in [
        ("tools.toml", b"api_key = 'prx-stored-fixture'\n[broken".as_slice()),
        ("zz-local.toml", b"api_key = 'prx-stored-fixture'\n[broken".as_slice()),
        ("zz-local.toml", &[0xff]),
    ] {
        let fixture = fixture().await;
        let target = fixture.dir.path().join("config.d").join(filename);
        let original = std::fs::read_to_string(&target).unwrap_or_default();
        std::fs::write(&target, broken).unwrap();
        let before = fixture.tree();
        let error = fixture
            .service()
            .plan(ConfigChange::RawFile {
                filename: filename.into(),
                contents: original.clone(),
                allow_secret_clear: false,
            })
            .await
            .unwrap_err()
            .to_string();
        for expected in ["Cannot inspect stored secrets", filename, "--allow-credential-clear"] {
            assert!(error.contains(expected), "{error}");
        }
        assert!(
            error.contains(&format!("PUT /api/config/files/{filename}?allow_secret_clear=true")),
            "{error}"
        );
        assert!(!error.contains("prx-stored-fixture"), "{error}");
        assert_eq!(fixture.tree(), before);
        let plan = fixture
            .service()
            .plan(ConfigChange::RawFile {
                filename: filename.into(),
                contents: original,
                allow_secret_clear: true,
            })
            .await
            .unwrap();
        if filename == "tools.toml" {
            assert!(plan.summary().risk_reasons.contains(&RiskReason::BaselineUnavailable));
        }
        assert_eq!(fixture.tree(), before, "planning a repair never writes");
    }
}

#[tokio::test]
async fn raw_posted_parse_error_precedes_secret_omission_and_uninspectable_storage() {
    for stored_is_broken in [false, true] {
        let fixture = fixture().await;
        if stored_is_broken {
            std::fs::write(fixture.dir.path().join("config.d/tools.toml"), "[broken").unwrap();
        }
        let before = fixture.tree();
        for allow_secret_clear in [false, true] {
            let error = fixture
                .service()
                .plan(ConfigChange::RawFile {
                    filename: "tools.toml".into(),
                    contents: "api_key = 'prx-posted-fixture\n".into(),
                    allow_secret_clear,
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("Invalid TOML"), "{error}");
            assert!(error.contains("line 1"), "{error}");
            assert!(!error.contains("would drop"), "{error}");
            assert!(!error.contains("Cannot inspect"), "{error}");
            assert!(!error.contains("prx-posted-fixture"), "{error}");
            assert_eq!(fixture.tree(), before);
        }
    }
}

#[tokio::test]
async fn an_invalid_raw_file_is_refused_before_anything_is_written() {
    let fixture = fixture().await;
    let before = fixture.tree();
    let service = fixture.service();

    let error = service
        .plan(ConfigChange::RawFile {
            allow_secret_clear: false,
            filename: "memory.toml".into(),
            contents: "[memory]\nbackend = 7\n".into(),
        })
        .await
        .expect_err("test: invalid");

    assert!(matches!(error, ConfigTransactionError::Invalid(_)), "{error}");
    assert_eq!(fixture.tree(), before);
}

/// A raw write of a well-formed but undecryptable ciphertext is refused
/// at plan time: the candidate is loaded with the live key first.
#[tokio::test]
async fn an_undecryptable_credential_is_refused_at_plan_time() {
    let fixture = fixture().await;
    let main = std::fs::read_to_string(fixture.config_path()).expect("test: read");
    let bogus = format!("api_key = \"enc2:{}\"\n{}", "00".repeat(40), strip_root_api_key(&main));

    let error = fixture
        .service()
        .plan(ConfigChange::RawFile {
            allow_secret_clear: false,
            filename: "config.toml".into(),
            contents: bogus,
        })
        .await
        .expect_err("test: undecryptable");

    assert!(matches!(error, ConfigTransactionError::Invalid(_)), "{error}");
}

fn strip_root_api_key(main: &str) -> String {
    main.lines()
        .filter(|line| !line.starts_with("api_key"))
        .map(|line| format!("{line}\n"))
        .collect()
}

// ── Rollback (D-4) ────────────────────────────────────────────────────

#[tokio::test]
async fn an_ordinary_plan_cannot_select_a_retired_model_by_naming_the_rollback_actor() {
    let fixture = fixture().await;
    let before = fixture.tree();
    let service = fixture.service();
    let mut candidate = fixture.desired();
    candidate.default_provider = Some("openai".into());
    candidate.default_model = Some("gpt-4o".into());
    let plan = service
        .plan(ConfigChange::Structured(Box::new(candidate)))
        .await
        .expect("test: ordinary structured plan");
    assert!(plan.restores.is_none());
    let error = service
        .apply(plan, ConfigActor::Rollback, ApplyOptions::default())
        .await
        .expect_err("test: actor does not grant a lifecycle exception");
    assert!(error.to_string().contains("retired"), "{error}");
    assert_eq!(fixture.tree(), before);
}

/// Apply A, apply B, roll back B's record: the stored files are byte
/// for byte those after A (ciphertext included, so no mask and no
/// re-encryption), and the rollback has its own record.
#[tokio::test]
async fn rollback_restores_the_recorded_stored_bytes() {
    let fixture = fixture().await;
    apply_structured(&fixture, |config| config.default_temperature = 0.5, None)
        .await
        .expect("test: apply A");
    let after_a = fixture.tree();
    let b = apply_structured(
        &fixture,
        |config| {
            config.default_temperature = 0.9;
            config.api_key = Some("sentinel-rotated-root".into());
        },
        None,
    )
    .await
    .expect("test: apply B");
    assert_eq!(
        fixture.shared.desired().config.api_key.as_deref(),
        Some("sentinel-rotated-root")
    );

    let b_id = b.record_id.expect("test: B recorded");
    let outcome = fixture
        .service()
        .rollback(RollbackRequest {
            record_id: &b_id,
            expected_revision: &current_revision(&fixture),
            confirm: true,
            restore_credentials: true,
            disable_encryption: false,
        })
        .await
        .expect("test: rollback");

    assert_eq!(fixture.tree(), after_a, "rollback must restore the exact stored bytes");
    assert_eq!(
        fixture.shared.desired().config.api_key.as_deref(),
        Some("sentinel-root")
    );
    assert!((fixture.shared.load_full().default_temperature - 0.5).abs() < f64::EPSILON);
    let record = fixture
        .service()
        .history()
        .expect("test: history")
        .get(&outcome.record_id.expect("test: rollback recorded"))
        .expect("test: record");
    assert_eq!(record.actor, ConfigActor::Rollback);
    assert_eq!(record.restores.as_deref(), Some(b_id.as_str()));
    assert_eq!(record.status, RecordStatus::Activated);
}

fn current_revision(fixture: &Fixture) -> String {
    crate::config::files::current_config_revision(&fixture.config_path()).expect("test: revision")
}

// ── PMMD-f (R-PMMD) ──────────────────────────────────────────────────

// ── PMMD-g (R-PMMDf) ─────────────────────────────────────────────────

/// Declares chat and native tools for `model` on `provider`, so the
/// capability check admits the selection the test writes.
fn declare_chat(config: &mut crate::config::Config, provider: &str, model: &str) {
    config.providers.models.push(
        toml::from_str(&format!(
            "provider = \"{provider}\"\nmodel = \"{model}\"\noperations = [\"chat\"]\nnative_tools = true\n"
        ))
        .expect("test: a valid [[providers.models]] entry"),
    );
}

// ── PMMD-h (R-PMMDg) ─────────────────────────────────────────────────

// ── PMMD-i (R-PMMDh) ─────────────────────────────────────────────────

// ── PMM-D-5: model validation for every affected selection ───────────

// ── PMM-D-8b: URL userinfo re-introduced by a rollback ───────────────

// ── PMMDtail-g (D-080) ───────────────────────────────────────────────

mod rollback;
