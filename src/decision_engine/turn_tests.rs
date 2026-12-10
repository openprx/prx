#![cfg(test)]

use super::*;
use crate::decision_engine::prediction::*;
use observe::{ObserveQueue, SqliteTelemetryWriter, TelemetryWriter};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn causal_adapter_maps_all_ten_questions() {
    let key = CandidateKey::from_parts("read", "file", None);
    let mut answers = BTreeMap::new();
    for q in GlobalQuestion::ALL {
        let answer = match q {
            GlobalQuestion::NextAction | GlobalQuestion::CapabilityTarget => DecisionAnswer::Choice(ChoiceAnswer {
                chosen: OptionId::code("read"),
                probabilities: BTreeMap::from([(OptionId::code("read"), Probability::new(1.0).unwrap())]),
                confidence: Probability::new(0.8).unwrap(),
            }),
            GlobalQuestion::SemanticRisk | GlobalQuestion::ExpectedGain => score(),
            _ => probability(),
        };
        answers.insert(QuestionId::global(q), answer);
    }
    for q in CandidateQuestion::ALL {
        answers.insert(
            QuestionId::candidate(&key, q),
            match q {
                CandidateQuestion::Risk | CandidateQuestion::Gain => score(),
                _ => probability(),
            },
        );
    }
    let engine = causal_adapter::CausalEngine {
        observations: ObserveQueue::disabled(),
    };
    let analysis = engine
        .analyze(IntentInput {
            decision_id: "decision_a",
            answers: &answers,
            candidates: std::slice::from_ref(&key),
        })
        .await
        .unwrap();
    assert_eq!(analysis.decision_id, "decision_a");
    assert_eq!(analysis.global.len(), 6);
    let candidate_answers = analysis
        .candidates
        .get(key.as_str())
        .unwrap_or_else(|| panic!("missing candidate key {}", key.as_str()));
    assert_eq!(candidate_answers.len(), 4);
    for q in GlobalQuestion::ALL {
        let value = analysis
            .global
            .get(q.as_str())
            .unwrap_or_else(|| panic!("missing global question key {}", q.as_str()));
        match q {
            GlobalQuestion::NextAction | GlobalQuestion::CapabilityTarget => assert_eq!(
                value,
                &IntentValue::Choice {
                    probabilities: BTreeMap::from([("read".into(), 1.0)]),
                    confidence: 0.8
                }
            ),
            GlobalQuestion::SemanticRisk | GlobalQuestion::ExpectedGain => assert_eq!(value, &expected_score()),
            _ => assert_eq!(value, &IntentValue::Probability(0.7)),
        }
    }
    for q in CandidateQuestion::ALL {
        assert_eq!(
            candidate_answers
                .get(q.as_str())
                .unwrap_or_else(|| panic!("missing candidate question key {}", q.as_str())),
            &match q {
                CandidateQuestion::Risk | CandidateQuestion::Gain => expected_score(),
                _ => IntentValue::Probability(0.7),
            }
        );
    }
    assert_eq!(std::mem::size_of::<noop::NoopEngine>(), 0);
}
fn probability() -> DecisionAnswer {
    DecisionAnswer::Noul(NoulAnswer {
        probability_true: Probability::new(0.7).unwrap(),
    })
}
fn score() -> DecisionAnswer {
    DecisionAnswer::Score(ScoreAnswer {
        distribution: vec![Probability::new(0.25).unwrap(), Probability::new(0.75).unwrap()],
        expected: 0.75,
        legend: vec![],
        confidence: Probability::new(0.9).unwrap(),
    })
}
fn expected_score() -> IntentValue {
    IntentValue::Score {
        distribution: vec![0.25, 0.75],
        expected: 0.75,
        confidence: 0.9,
    }
}
fn outcome(id: &str) -> TurnOutcome {
    TurnOutcome::new(
        Some(id.into()),
        vec!["file_read".into()],
        TurnResultClass::Completed,
        None,
        1,
    )
    .unwrap()
}

#[tokio::test]
async fn observe_queue_full_drops_and_counts_without_blocking() {
    let cancel = CancellationToken::new();
    struct GatedWriter {
        started: Option<tokio::sync::oneshot::Sender<()>>,
        release: std::sync::mpsc::Receiver<()>,
        written: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }
    impl TelemetryWriter for GatedWriter {
        fn append_fifo(&mut self, _: TelemetryRecord, _: usize) -> anyhow::Result<()> {
            if let Some(started) = self.started.take() {
                let _ = started.send(());
                self.release.recv()?;
            }
            self.written.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let written = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (queue, worker) = ObserveQueue::start(1, 10, cancel.clone(), || {
        Ok(Box::new(GatedWriter {
            started: Some(started),
            release: gate,
            written: std::sync::Arc::clone(&written),
        }))
    })
    .unwrap();
    assert_eq!(queue.observe(outcome("a")), ObserveAdmission::Accepted);
    // A blocking writer must leave this single-thread async runtime responsive.
    ready.await.unwrap();
    assert_eq!(queue.observe(outcome("b")), ObserveAdmission::Accepted);
    assert_eq!(queue.observe(outcome("c")), ObserveAdmission::Dropped);
    assert_eq!(queue.counters.dropped.load(Ordering::Relaxed), 1);
    cancel.cancel();
    release.send(()).unwrap();
    worker.unwrap().await.unwrap();
    assert_eq!(
        written.load(Ordering::Relaxed),
        2,
        "cancellation must drain accepted outcomes"
    );
    assert_eq!(queue.observe(outcome("closed")), ObserveAdmission::Dropped);
    assert_eq!(queue.counters.dropped.load(Ordering::Relaxed), 2);
    let (disabled, worker) = ObserveQueue::start(1, 0, CancellationToken::new(), || {
        panic!("zero cap must not open a store")
    })
    .unwrap();
    assert!(worker.is_none());
    assert_eq!(disabled.observe(outcome("c")), ObserveAdmission::Disabled);
    assert!(TurnOutcome::new(None, vec!["x".into(); 65], TurnResultClass::Failed, None, 0).is_err());
    assert!(TurnOutcome::new(None, vec!["x".repeat(129)], TurnResultClass::Failed, None, 0).is_err());
    struct FailingWriter;
    impl TelemetryWriter for FailingWriter {
        fn append_fifo(&mut self, _: TelemetryRecord, _: usize) -> anyhow::Result<()> {
            anyhow::bail!("test store failure")
        }
    }
    let (queue, worker) = ObserveQueue::start(1, 1, CancellationToken::new(), || Ok(Box::new(FailingWriter))).unwrap();
    let counters = std::sync::Arc::clone(&queue.counters);
    assert_eq!(queue.observe(outcome("error")), ObserveAdmission::Accepted);
    drop(queue);
    worker.unwrap().await.unwrap();
    assert_eq!(counters.store_errors.load(Ordering::Relaxed), 1);
}
#[tokio::test]
async fn observe_evicts_fifo_at_telemetry_cap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outcomes.sqlite");
    let (queue, worker) = ObserveQueue::start(4, 2, CancellationToken::new(), || {
        Ok(Box::new(SqliteTelemetryWriter::open(&path)?))
    })
    .unwrap();
    for id in ["a", "b", "c"] {
        assert_eq!(queue.observe(outcome(id)), ObserveAdmission::Accepted);
    }
    drop(queue);
    worker.unwrap().await.unwrap();
    let mut store = SqliteTelemetryWriter::open(&path).unwrap();
    assert_eq!(store.outcomes(10).unwrap(), vec![outcome("c"), outcome("b")]);
    store.append_fifo(TelemetryRecord::Outcome(outcome("d")), 2).unwrap();
    assert_eq!(store.outcomes(10).unwrap(), vec![outcome("d"), outcome("c")]);
}

fn analysis(id: &str) -> IntentAnalysis {
    IntentAnalysis {
        decision_id: id.into(),
        global: BTreeMap::from([("risk".into(), IntentValue::Probability(0.25))]),
        candidates: BTreeMap::from([
            (
                "a".into(),
                BTreeMap::from([("success".into(), IntentValue::Probability(0.5))]),
            ),
            ("b".into(), BTreeMap::new()),
        ]),
    }
}

/// CF-R11: the worker counts each analysis it durably stored; outcomes and
/// failed writes do not count.
#[tokio::test]
async fn observe_counts_stored_analyses_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(observe::TELEMETRY_FILE);
    let (queue, worker) = ObserveQueue::start(4, 10, CancellationToken::new(), || {
        Ok(Box::new(SqliteTelemetryWriter::open(&path)?))
    })
    .unwrap();
    let counters = std::sync::Arc::clone(&queue.counters);
    for id in ["a1", "a2"] {
        let record = AnalysisRecord::new(&analysis(id), format!("brief {id}"), 7, 5).unwrap();
        assert_eq!(
            queue.record(TelemetryRecord::Analysis(record)),
            ObserveAdmission::Accepted
        );
    }
    assert_eq!(queue.observe(outcome("o1")), ObserveAdmission::Accepted);
    drop(queue);
    worker.unwrap().await.unwrap();
    assert_eq!(counters.analyses.load(Ordering::Relaxed), 2);
    assert_eq!(counters.store_errors.load(Ordering::Relaxed), 0);

    struct FailingWriter;
    impl TelemetryWriter for FailingWriter {
        fn append_fifo(&mut self, _: TelemetryRecord, _: usize) -> anyhow::Result<()> {
            anyhow::bail!("test store failure")
        }
    }
    let (queue, worker) = ObserveQueue::start(1, 1, CancellationToken::new(), || Ok(Box::new(FailingWriter))).unwrap();
    let counters = std::sync::Arc::clone(&queue.counters);
    let record = AnalysisRecord::new(&analysis("f"), "brief f".into(), 7, 5).unwrap();
    assert_eq!(
        queue.record(TelemetryRecord::Analysis(record)),
        ObserveAdmission::Accepted
    );
    drop(queue);
    worker.unwrap().await.unwrap();
    assert_eq!(counters.analyses.load(Ordering::Relaxed), 0);
    assert_eq!(counters.store_errors.load(Ordering::Relaxed), 1);
}

/// P2-R10: the fresh store holds exactly `engine_analyses` and
/// `engine_outcomes`, each FIFO-capped; a zero cap opens no file; an old
/// `user_version` is recreated; CHECK refuses oversize values; no user text.
#[tokio::test]
async fn telemetry_store_holds_only_analyses_and_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(observe::TELEMETRY_FILE);
    // Caps and FIFO, per table.
    let mut store = SqliteTelemetryWriter::open(&path).unwrap();
    for id in ["a1", "a2", "a3"] {
        let record = AnalysisRecord::new(&analysis(id), format!("brief {id}"), 7, 5).unwrap();
        store.append_fifo(TelemetryRecord::Analysis(record), 2).unwrap();
    }
    store.append_fifo(TelemetryRecord::Outcome(outcome("o1")), 2).unwrap();
    let analyses = store.analyses(10).unwrap();
    assert_eq!(
        analyses.iter().map(AnalysisRecord::decision_id).collect::<Vec<_>>(),
        vec!["a3", "a2"]
    );
    assert_eq!(analyses.first().map(|row| row.brief_sha256().len()), Some(64));
    assert_eq!(store.outcomes(10).unwrap(), vec![outcome("o1")]);
    let connection = rusqlite::Connection::open(&path).unwrap();
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(tables, vec!["engine_analyses", "engine_outcomes"]);
    // Oversize values are refused by CHECK.
    assert!(
        connection
            .execute(
                "INSERT INTO engine_analyses (decision_id, created_at_ms, brief_redacted, brief_sha256, values_json) \
                 VALUES ('x', 0, ?1, ?2, '{}')",
                rusqlite::params!["b".repeat(16_385), "0".repeat(64)],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "INSERT INTO engine_outcomes (decision_id, tools, result, duration_ms) VALUES (?1, '[]', 'completed', 0)",
                [ "d".repeat(129) ],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "INSERT INTO engine_outcomes (tools, result, duration_ms) VALUES ('[]', 'succeeded', 0)",
                [],
            )
            .is_err()
    );
    drop(connection);
    drop(store);
    // An old `user_version` is dropped and recreated.
    let legacy_dir = tempfile::tempdir().unwrap();
    let legacy = legacy_dir.path().join(observe::TELEMETRY_FILE);
    {
        let connection = rusqlite::Connection::open(&legacy).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE engine_outcomes (sequence INTEGER PRIMARY KEY, decision_id TEXT, tools TEXT NOT NULL, succeeded INTEGER NOT NULL);
                 INSERT INTO engine_outcomes (decision_id, tools, succeeded) VALUES ('old', '[]', 1);",
            )
            .unwrap();
    }
    let reopened = SqliteTelemetryWriter::open(&legacy).unwrap();
    assert_eq!(reopened.outcomes(10).unwrap(), Vec::new());
    let version: i64 = rusqlite::Connection::open(&legacy)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
    // A zero cap never opens a file.
    let empty = tempfile::tempdir().unwrap();
    let never = empty.path().join(observe::TELEMETRY_FILE);
    let (queue, worker) = ObserveQueue::start(1, 0, CancellationToken::new(), || {
        Ok(Box::new(SqliteTelemetryWriter::open(&never)?))
    })
    .unwrap();
    assert!(worker.is_none());
    assert_eq!(queue.observe(outcome("x")), ObserveAdmission::Disabled);
    assert!(!never.exists());
    // No user text: the analysis keeps only the brief and typed values.
    let record = AnalysisRecord::new(&analysis("u"), "redacted brief".into(), 1, 1).unwrap();
    let values: serde_json::Value = serde_json::from_str(record.values_json()).unwrap();
    assert_eq!(
        values
            .get("candidates")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1),
        "capped to `candidates`"
    );
    assert_eq!(
        values
            .pointer("/global/risk/probability")
            .and_then(serde_json::Value::as_f64),
        Some(0.25)
    );
    assert!(!record.values_json().contains("user"));
}

/// P2-R10: `result` replaces `succeeded`; cost and duration are bounded and
/// stored as given.
#[test]
fn turn_outcome_records_cost_duration_and_result_class() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteTelemetryWriter::open(&dir.path().join(observe::TELEMETRY_FILE)).unwrap();
    let cells = [
        (TurnResultClass::Completed, Some(1_250), 40),
        (TurnResultClass::Failed, None, 0),
        (TurnResultClass::Cancelled, None, 9),
        (TurnResultClass::Refused, Some(0), 3),
    ];
    for (result, cost, duration) in cells {
        let outcome = TurnOutcome::new(Some("d".into()), vec!["shell".into()], result, cost, duration).unwrap();
        store.append_fifo(TelemetryRecord::Outcome(outcome), 10).unwrap();
    }
    let stored = store.outcomes(10).unwrap();
    let mut seen: Vec<_> = stored
        .iter()
        .map(|outcome| (outcome.result(), outcome.cost_micro_usd(), outcome.duration_ms()))
        .collect();
    seen.reverse();
    assert_eq!(seen, cells.to_vec());
    for result in ["completed", "failed", "cancelled", "refused"] {
        assert_eq!(
            TurnResultClass::parse(result).map(TurnResultClass::as_str),
            Some(result)
        );
    }
    assert!(TurnOutcome::new(None, Vec::new(), TurnResultClass::Completed, Some(u64::MAX), 0).is_err());
    assert!(TurnOutcome::new(None, Vec::new(), TurnResultClass::Completed, None, u64::MAX).is_err());
    assert!(TurnOutcome::new(Some(String::new()), Vec::new(), TurnResultClass::Completed, None, 0).is_err());
    let columns: Vec<String> = rusqlite::Connection::open(dir.path().join(observe::TELEMETRY_FILE))
        .unwrap()
        .prepare("SELECT name FROM pragma_table_info('engine_outcomes')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!columns.iter().any(|column| column == "succeeded"));
}

#[test]
fn observe_without_runtime_returns_typed_error_before_opening_store() {
    let result = ObserveQueue::start(1, 1, CancellationToken::new(), || panic!("must not open"));
    assert!(matches!(result, Err(observe::ObserveStartError::Runtime(_))));
}

#[test]
fn dedicated_observation_worker_does_not_hold_runtime_shutdown() {
    struct Writer;
    impl TelemetryWriter for Writer {
        fn append_fifo(&mut self, _: TelemetryRecord, _: usize) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let cancel = CancellationToken::new();
    let (queue, worker) =
        runtime.block_on(async { ObserveQueue::start(1, 1, cancel.clone(), || Ok(Box::new(Writer))).unwrap() });
    let (done, shutdown) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        drop(runtime);
        done.send(()).unwrap();
    });
    let result = shutdown.recv_timeout(std::time::Duration::from_secs(2));
    cancel.cancel();
    drop(queue);
    thread.join().unwrap();
    assert!(result.is_ok(), "idle telemetry must not hold runtime shutdown");
    assert!(worker.unwrap().blocking_recv().is_ok());
}

#[test]
fn disabled_direct_backend_timeout_obeys_legacy_upper_bound() {
    let mut config = config::DecisionEngineConfig {
        backend: Some(Default::default()),
        ..Default::default()
    };
    for timeout in [9, 5_001, u32::MAX] {
        config.backend.as_mut().unwrap().timeout_ms = timeout;
        assert!(config.validate().is_err());
    }
    for timeout in [10, 200, 500] {
        config.backend.as_mut().unwrap().timeout_ms = timeout;
        assert!(config.validate().is_ok());
    }
}

#[test]
fn process_seal_matches_inherited_backend_and_rejects_changed_override() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config {
        config_path: dir.path().join("config.toml"),
        workspace_dir: dir.path().join("workspace"),
        ..Default::default()
    };
    config
        .decision_engine
        .backend
        .get_or_insert_with(Default::default)
        .timeout_ms = 2_000;
    let generation = crate::config::new_shared(config.clone()).pin();
    let transport = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"prx-engine-seal-fixture");
    let key = crate::security::runtime_key::DecisionKey::from_worker_channel(
        &transport,
        "prx-workspace",
        "prx-run",
        "prx-config",
    )
    .unwrap();
    let binding = generation.bind_process(&key).unwrap();
    config.decision_engine.backend =
        Some(crate::config::schema::decision_engine::effective_engine_backend(&config).clone());
    crate::config::ConfigGeneration::restore_process(config.clone(), &binding, &key).unwrap();
    let mut changed_advice = config.clone();
    changed_advice.decision_engine.prompt_budget_tokens += 1;
    assert!(crate::config::ConfigGeneration::restore_process(changed_advice, &binding, &key).is_err());
    config.decision_engine.backend.as_mut().unwrap().timeout_ms = 250;
    assert!(crate::config::ConfigGeneration::restore_process(config, &binding, &key).is_err());
}

#[test]
fn rendered_brief_is_bounded_redacted_deterministic() {
    let mut analysis = IntentAnalysis::default();
    for i in 0..100 {
        analysis
            .global
            .insert(format!("question_{i:03}"), IntentValue::Probability(0.7));
    }
    analysis.global.insert(
        "authorization: Bearer sk-test-private-credential-value".into(),
        IntentValue::Probability(0.5),
    );
    let brief = render::render_decision_brief(&analysis, 50, 1);
    assert_eq!(brief, render::render_decision_brief(&analysis, 50, 1));
    assert!(crate::tokens::count::count_tokens(&brief) <= 50);
    assert!(!brief.contains("sk-test-private-credential-value"));
    assert!(brief.contains("question_"));
    assert_eq!(render::render_decision_brief(&analysis, 0, 0), "");
}

use crate::config::schema::decision_engine::{DecisionEngineConfig, DecisionMode};
use crate::providers::{ChatMessage, ChatRequest, ChatResponse, Provider, ToolCall};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

/// Outcome rows already in the telemetry store; an absent file or table
/// counts as none.
fn recorded_outcome_rows(store: &std::path::Path) -> i64 {
    if !store.exists() {
        return 0;
    }
    let connection = rusqlite::Connection::open_with_flags(store, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("test: read-only telemetry store");
    connection
        .query_row("SELECT COUNT(*) FROM engine_outcomes", [], |row| row.get(0))
        .unwrap_or(0)
}

#[derive(Default)]
struct RequestSpy {
    requests: Mutex<Vec<serde_json::Value>>,
    store: Option<std::path::PathBuf>,
}
#[async_trait::async_trait]
impl Provider for RequestSpy {
    fn capabilities(&self) -> crate::providers::traits::ProviderCapabilities {
        crate::providers::traits::ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        }
    }
    async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
        anyhow::bail!("unexpected completion path")
    }
    async fn chat(&self, request: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
        // P2-R10: pre/both modes record the analysis with the brief the
        // first send carries, so the store may exist here; the outcome row
        // is written only after the final provider outcome.
        if let Some(store) = &self.store {
            assert_eq!(
                recorded_outcome_rows(store),
                0,
                "observe must run after the final provider outcome"
            );
        }
        let mut requests = self.requests.lock();
        let first = requests.is_empty();
        requests.push(serde_json::json!({"messages": request.messages, "tools": request.tools}));
        Ok(ChatResponse {
            text: Some(if first { "" } else { "done" }.into()),
            reasoning_content: None,
            tool_calls: if first {
                vec![ToolCall {
                    id: "call_a".into(),
                    name: "file_read".into(),
                    arguments: "{}".into(),
                }]
            } else {
                vec![]
            },
        })
    }
}
struct DispatchSpy(Arc<AtomicUsize>);
#[async_trait::async_trait]
impl crate::tools::Tool for DispatchSpy {
    fn name(&self) -> &str {
        "file_read"
    }
    fn description(&self) -> &str {
        "Records one admitted dispatch"
    }
    fn categories(&self) -> &'static [crate::tools::ToolCategory] {
        &[crate::tools::ToolCategory::FileSystem]
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type":"object","properties":{}})
    }
    async fn execute(&self, _: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(crate::tools::ToolResult {
            success: true,
            output: "probe complete".into(),
            error: None,
        })
    }
}
struct TurnProbe {
    requests: Vec<serde_json::Value>,
    store: std::path::PathBuf,
    dispatches: usize,
    store_opens: usize,
    credential_reads: usize,
    _directory: tempfile::TempDir,
}
async fn exercise(config: Option<DecisionEngineConfig>, advice: Option<IntentAnalysis>) -> TurnProbe {
    use crate::agent::turn_request::*;
    let directory = tempfile::tempdir().unwrap();
    let spy = access_spy::AccessSpy::new(directory.path());
    let mut runtime = crate::config::Config {
        workspace_dir: directory.path().to_path_buf(),
        ..Default::default()
    };
    runtime.autonomy.level = crate::security::AutonomyLevel::Full;
    // Give the builtin selector a read-only filesystem identity and concrete
    // path intent; a generic native spy abstains at the commit threshold.
    // Publish the spy directly and retain real admission and execution gates.
    runtime.tool_tiering.always_include.push("file_read".into());
    if let Some(config) = config {
        runtime.decision_engine = config;
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let tools: Arc<Vec<Box<dyn crate::tools::Tool>>> = Arc::new(vec![Box::new(DispatchSpy(Arc::clone(&calls)))]);
    let admission = crate::agent::test_admission::AdmittedTurn::with_config(
        runtime,
        "Use file_read to inspect ./fixture.txt.",
        Arc::clone(&tools),
    )
    .await;
    let provider = RequestSpy {
        store: Some(directory.path().join("decision-engine.sqlite")),
        ..Default::default()
    };
    let mut history = vec![
        ChatMessage::system("system policy"),
        ChatMessage::user("Use file_read to inspect ./fixture.txt."),
    ];
    let (_, _trace) = crate::agent::turn_engine::run_turn(
        &mut history,
        TurnRequest {
            advice,
            channel_name: "cli",
            scope: None,
            mode: Default::default(),
            silent: true,
            expose_stay_silent: false,
            multimodal: &crate::config::MultimodalConfig::default(),
            schedule: TurnSchedule {
                read_only_tool_concurrency_window: 1,
                priority_scheduling_enabled: false,
                low_priority_tool_names: vec![],
            },
            compaction: None,
            decision: admission.decision(),
        },
        TurnServices {
            provider: &provider,
            provider_name: "ollama",
            model: "prx-local-model",
            temperature: 0.0,
            tools_registry: tools,
            observer: &crate::observability::NoopObserver {},
            hooks: &crate::hooks::HookManager::new(directory.path().to_path_buf()),
            approval: None,
            approval_resolver: None,
            runtime_adapter: Some(admission.adapter()),
            memory: ToolLoopMemory::none(),
        },
        TurnDelivery {
            cancellation: None,
            on_delta: None,
            on_tool_call: None,
        },
    )
    .await
    .unwrap();
    let store = directory.path().join("decision-engine.sqlite");
    assert!(
        admission
            .decision()
            .service
            .drain_writes(std::time::Instant::now() + std::time::Duration::from_secs(2))
            .await
    );
    drop(admission);
    TurnProbe {
        requests: provider.requests.into_inner(),
        store,
        dispatches: calls.load(Ordering::SeqCst),
        store_opens: spy.counts.stores.load(Ordering::SeqCst),
        credential_reads: spy.counts.credentials.load(Ordering::SeqCst),
        _directory: directory,
    }
}
fn enabled(mode: DecisionMode) -> DecisionEngineConfig {
    DecisionEngineConfig {
        enabled: true,
        mode,
        prompt_budget_tokens: 50,
        ..Default::default()
    }
}
fn long_analysis() -> IntentAnalysis {
    let mut analysis = IntentAnalysis {
        decision_id: "decision_a".into(),
        ..Default::default()
    };
    analysis.global.insert(
        "authorization: Bearer sk-test-private-credential-value".into(),
        IntentValue::Probability(0.5),
    );
    for i in 0..100 {
        analysis
            .global
            .insert(format!("question_{i:03}"), IntentValue::Probability(0.7));
    }
    analysis
}
async fn recorded(probe: &TurnProbe) -> Vec<TurnOutcome> {
    // Observe is nonblocking; wait for the real writer's committed transaction.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if probe.store.exists() {
            let store = SqliteTelemetryWriter::open(&probe.store).unwrap();
            let records = store.outcomes(100).unwrap();
            if !records.is_empty() {
                return records;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "observation worker did not persist outcome"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}
#[tokio::test]
async fn disabled_engine_is_byte_identical_in_one_build() {
    let before = exercise(None, None).await;
    let after = exercise(
        Some(DecisionEngineConfig {
            enabled: false,
            ..Default::default()
        }),
        None,
    )
    .await;
    assert_eq!(
        serde_json::to_vec(&before.requests).unwrap(),
        serde_json::to_vec(&after.requests).unwrap()
    );
    let before_tools = before
        .requests
        .get(0)
        .and_then(|request| request.get("tools"))
        .expect("disabled_engine_is_byte_identical_in_one_build: baseline request tools missing");
    let after_tools = after
        .requests
        .get(0)
        .and_then(|request| request.get("tools"))
        .expect("disabled_engine_is_byte_identical_in_one_build: disabled request tools missing");
    assert_eq!(before_tools, after_tools);
    let tools = before_tools.as_array().expect("baseline tools must be published");
    assert!(
        tools
            .iter()
            .any(|tool| tool.get("name").and_then(serde_json::Value::as_str) == Some("file_read"))
    );
    assert_eq!(
        crate::agent::prompt::prompt_sha256(&before_tools.to_string()),
        crate::agent::prompt::prompt_sha256(&after_tools.to_string())
    );
    assert_eq!(before.dispatches, 1, "provider requests: {:?}", before.requests);
    assert_eq!(after.dispatches, 1);
    assert_eq!(before.store_opens, 0);
    assert_eq!(after.store_opens, 0);
    // Kept as a disabled-path guard against future credential work. Current advisory
    // projection reads validated answers only; actual-site positive control lives in
    // access_spies_observe_actual_store_and_credential_sites.
    assert_eq!(before.credential_reads, 0);
    assert_eq!(after.credential_reads, 0);
    assert!(!before.store.exists());
    assert!(!after.store.exists());
    assert!(
        !serde_json::to_string(&after.requests)
            .expect("test: serialized wire requests")
            .contains("Decision advice"),
        "test: advice presence must follow engine mode"
    );
}
#[tokio::test]
async fn pre_mode_brief_is_bounded_redacted_and_deterministic() {
    let first = exercise(Some(enabled(DecisionMode::Pre)), Some(long_analysis())).await;
    let second = exercise(Some(enabled(DecisionMode::Pre)), Some(long_analysis())).await;
    let messages = first
        .requests
        .get(0)
        .and_then(|request| request.get("messages"))
        .and_then(serde_json::Value::as_array)
        .expect("pre_mode_brief_is_bounded_redacted_and_deterministic: request messages missing");
    let system_messages = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.get("role").and_then(serde_json::Value::as_str) == Some("system"))
        .collect::<Vec<_>>();
    assert_eq!(system_messages.len(), 1);
    let (system_index, system_message) = system_messages
        .get(0)
        .expect("pre_mode_brief_is_bounded_redacted_and_deterministic: leading system message missing");
    assert_eq!(*system_index, 0);
    let system = system_message
        .get("content")
        .and_then(serde_json::Value::as_str)
        .expect("pre_mode_brief_is_bounded_redacted_and_deterministic: system content missing");
    let expected_brief = render::render_decision_brief(&long_analysis(), 50, enabled(DecisionMode::Pre).candidates);
    assert!(system.ends_with(&expected_brief));
    let brief = system
        .get(system.len() - expected_brief.len()..)
        .expect("pre_mode_brief_is_bounded_redacted_and_deterministic: brief suffix missing");
    assert!(crate::tokens::count::count_tokens(brief) <= 50);
    assert!(!brief.contains("sk-test-private-credential-value"));
    assert_eq!(first.requests, second.requests);
    assert_eq!(first.dispatches, 1);
}
#[tokio::test]
async fn post_mode_records_outcome_without_brief() {
    let probe = exercise(Some(enabled(DecisionMode::Post)), None).await;
    assert_eq!(probe.store_opens, 1, "post mode must open the telemetry store once");
    assert!(
        !serde_json::to_string(&probe.requests)
            .expect("test: serialized wire requests")
            .contains("Decision advice"),
        "test: advice presence must follow engine mode"
    );
    assert!(
        !serde_json::to_string(&probe.requests)
            .unwrap()
            .contains("Decision advice")
    );
    let records = recorded(&probe).await;
    assert_eq!(records.len(), 1);
    let outcome = records
        .get(0)
        .expect("post_mode_records_outcome_without_brief: recorded outcome missing");
    assert_eq!(outcome.result(), TurnResultClass::Completed);
    assert!(outcome.decision_id().is_none());
    assert_eq!(probe.dispatches, 1);
}
#[tokio::test]
async fn both_mode_links_outcome_to_analysis_decision_id() {
    let probe = exercise(Some(enabled(DecisionMode::Both)), Some(long_analysis())).await;
    assert_eq!(probe.store_opens, 1, "both mode must open the telemetry store once");
    assert!(
        serde_json::to_string(&probe.requests)
            .expect("test: serialized wire requests")
            .contains("Decision advice"),
        "test: advice presence must follow engine mode"
    );
    let records = recorded(&probe).await;
    let outcome = records
        .get(0)
        .expect("both_mode_links_outcome_to_analysis_decision_id: recorded outcome missing");
    assert_eq!(outcome.decision_id(), Some("decision_a"));
    assert_eq!(probe.dispatches, 1);
}
#[tokio::test]
async fn zero_telemetry_cap_opens_no_store_and_still_renders_brief() {
    let probe = exercise(
        Some(DecisionEngineConfig {
            telemetry_cap: 0,
            ..enabled(DecisionMode::Both)
        }),
        Some(long_analysis()),
    )
    .await;
    assert!(
        serde_json::to_string(&probe.requests)
            .expect("test: serialized wire requests")
            .contains("Decision advice"),
        "test: advice presence must follow engine mode"
    );
    assert!(!probe.store.exists());
    assert_eq!(probe.dispatches, 1);
}
struct AnalysisFailure {
    hang: bool,
    calls: AtomicUsize,
}
#[async_trait::async_trait]
impl DecisionEngine for AnalysisFailure {
    async fn analyze(&self, _: IntentInput<'_>) -> Result<IntentAnalysis, EngineError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.hang {
            std::future::pending::<()>().await;
        }
        Err(EngineError::OutcomeBounds)
    }
    fn observe(&self, _: TurnOutcome) -> ObserveAdmission {
        ObserveAdmission::Disabled
    }
    fn identity(&self) -> &'static str {
        "test"
    }
}
async fn failed_analysis(hang: bool) -> Option<IntentAnalysis> {
    let engine = AnalysisFailure {
        hang,
        calls: AtomicUsize::new(0),
    };
    let start = tokio::time::Instant::now();
    let config = enabled(DecisionMode::Pre);
    let advice = turn::analyze(
        &engine,
        &config,
        IntentInput {
            decision_id: "decision_a",
            answers: &BTreeMap::new(),
            candidates: &[],
        },
        &CancellationToken::new(),
    )
    .await;
    assert!(tokio::time::Instant::now() - start <= std::time::Duration::from_millis(u64::from(config.timeout_ms)));
    assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
    advice
}
#[tokio::test(start_paused = true)]
async fn analyze_timeout_delays_at_most_timeout_ms_and_tool_still_dispatches() {
    let advice = failed_analysis(true).await;
    assert!(advice.is_none());
    tokio::time::resume();
    let probe = exercise(Some(enabled(DecisionMode::Pre)), advice).await;
    assert_eq!(probe.dispatches, 1);
    assert!(
        !serde_json::to_string(&probe.requests)
            .expect("test: serialized wire requests")
            .contains("Decision advice"),
        "test: advice presence must follow engine mode"
    );
}
#[tokio::test]
async fn analyze_error_yields_no_brief_and_tool_still_dispatches() {
    let advice = failed_analysis(false).await;
    assert!(advice.is_none());
    let probe = exercise(Some(enabled(DecisionMode::Pre)), advice).await;
    assert_eq!(probe.dispatches, 1);
    assert!(
        !serde_json::to_string(&probe.requests)
            .expect("test: serialized wire requests")
            .contains("Decision advice"),
        "test: advice presence must follow engine mode"
    );
}

#[tokio::test]
async fn cancelled_analysis_is_not_polled() {
    let engine = AnalysisFailure {
        hang: true,
        calls: AtomicUsize::new(0),
    };
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let advice = turn::analyze(
        &engine,
        &enabled(DecisionMode::Pre),
        IntentInput {
            decision_id: "decision_a",
            answers: &BTreeMap::new(),
            candidates: &[],
        },
        &cancellation,
    )
    .await;
    assert!(advice.is_none());
    assert_eq!(engine.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn render_top_k_uses_highest_expected_gain() {
    let mut analysis = IntentAnalysis::default();
    for (name, expected) in [("a_low", 0.1), ("z_high", 0.9)] {
        analysis.candidates.insert(
            name.into(),
            BTreeMap::from([(
                "gain".into(),
                IntentValue::Score {
                    distribution: vec![],
                    expected,
                    confidence: 1.0,
                },
            )]),
        );
    }
    let brief = render::render_decision_brief(&analysis, 2000, 1);
    assert!(brief.contains("z_high"));
    assert!(!brief.contains("a_low"));
}

#[tokio::test]
async fn pre_and_both_preserve_disabled_serving_tools_and_fingerprint() {
    let disabled = exercise(None, None).await;
    let baseline = disabled
        .requests
        .get(0)
        .and_then(|request| request.get("tools"))
        .expect("pre_and_both_preserve_disabled_serving_tools_and_fingerprint: disabled tools missing");
    assert!(baseline.is_array());
    for mode in [DecisionMode::Pre, DecisionMode::Both] {
        let enabled = exercise(Some(enabled(mode)), Some(long_analysis())).await;
        let tools = enabled
            .requests
            .get(0)
            .and_then(|request| request.get("tools"))
            .expect("pre_and_both_preserve_disabled_serving_tools_and_fingerprint: enabled tools missing");
        assert_eq!(tools, baseline);
        assert_eq!(
            crate::agent::prompt::prompt_sha256(&tools.to_string()),
            crate::agent::prompt::prompt_sha256(&baseline.to_string())
        );
    }
}

#[test]
fn access_spies_observe_actual_store_and_credential_sites() {
    use crate::providers::credentials::CredentialRef;
    let directory = tempfile::tempdir().unwrap();
    let spy = access_spy::AccessSpy::new(directory.path());
    let config = crate::config::Config {
        workspace_dir: directory.path().to_owned(),
        ..Default::default()
    };
    SqliteTelemetryWriter::open(&directory.path().join("decision-engine.sqlite")).unwrap();
    let catalog = crate::providers::selection::catalog_for(&config);
    let _ = crate::providers::selection::check_decision_backend(
        &config,
        &catalog,
        "ollama",
        "prx-local-model",
        CredentialRef::None,
    );
    assert_eq!(spy.counts.stores.load(Ordering::SeqCst), 1);
    assert_eq!(spy.counts.credentials.load(Ordering::SeqCst), 1);
}

/// R21: the core move changes module paths only. The legacy bridge path
/// names the very candidate-set type the engine generates (authenticated
/// replay reads it unchanged), and the advisory driver's analysis equals the
/// analysis composed by hand from the moved modules (generator, derived
/// state, question compiler, builtin prediction, turn analysis), repeatably.
#[tokio::test]
async fn analysis_is_identical_before_and_after_core_move() {
    use crate::decision_engine::candidate_generator::{
        CandidatePolicy, CandidateSet, CausalCandidateGenerator, DiscoveredRefs,
    };
    use crate::decision_engine::prediction::factory::{DecisionBackendFactory, FactoryDeps};
    use crate::decision_engine::prediction_port::{PredictionPort, derive_state};
    use crate::decision_engine::questions::{CompilerPolicy, QuestionCompiler};
    use crate::runtime::decision_advisory::DecisionAdvisory;
    use crate::runtime::decision_advisory::tests::{analysis_input, enabled_config};
    use crate::tools::capability::catalog::CatalogScope;
    use std::sync::Arc;

    let temp = tempfile::tempdir().unwrap();
    let config = enabled_config(temp.path());
    let key = crate::decision_engine::state::fixtures::key();
    let cancellation = CancellationToken::new();
    let builtin = || {
        DecisionBackendFactory::from_config(
            &config,
            FactoryDeps {
                catalog: &crate::providers::catalog::CatalogView::from_config(&config),
                key: Some(Arc::clone(&key)),
                transports: &crate::decision_engine::prediction::compatible_http::HttpDecisionTransports,
                config_generation: 1,
                events: Arc::new(crate::observability::causal_event::testing::RecordingSink::default()),
            },
        )
        .expect("test: builtin factory")
    };
    let advisory = DecisionAdvisory::new(Arc::clone(&config), Some(builtin()));
    let input = analysis_input(&config, &key, advisory.request_limits());
    let decision_id = input.decision_id.to_string();
    let mut again = analysis_input(&config, &key, advisory.request_limits());
    again.decision_id = input.decision_id;

    // Hand composition over the moved modules, from the same input.
    let view = input
        .catalog
        .view(&CatalogScope::default())
        .with_surface(&input.publication_policy);
    let observed_latency = BTreeMap::new();
    let cost_model =
        crate::decision_engine::cost_model::RuntimeCostModel::new(&input.model, &config, &observed_latency);
    let discovered = DiscoveredRefs::empty();
    let policy = CandidatePolicy {
        key: &key,
        max_candidates: usize::from(config.decision_engine.max_candidates),
        can_deliver_text: true,
        may_delegate: false,
        delegation_target: None,
        cost_model: &cost_model,
        discovered_refs: &discovered,
    };
    let candidates = CausalCandidateGenerator::generate(&input.state, &view, &policy).expect("test: candidates");
    let CandidateSet::Legal { candidates: legal, .. } = &candidates else {
        panic!("test: the fixture has a legal candidate set");
    };
    let keys = legal
        .iter()
        .map(|candidate| candidate.candidate_id().key())
        .collect::<Vec<_>>();
    assert!(
        !keys.is_empty(),
        "the fixture analyses at least the terminal candidates"
    );
    let mut state = input.state.clone();
    state.derived = derive_state(&candidates, &view).expect("test: derived state");
    let factory = builtin();
    let compiled = QuestionCompiler::compile(
        &state,
        &candidates,
        &CompilerPolicy {
            key: &key,
            model: factory.request_model().or_else(|| Some(input.model.model())),
            expires_at: std::time::Instant::now() + std::time::Duration::from_secs(30),
            limits: input.request_limits,
        },
    )
    .expect("test: compiled request");
    let lineage = crate::observability::causal_event::CausalLineage {
        workspace_id: Arc::clone(&state.trusted.parts().workspace_id),
        owner_id: state.trusted.parts().owner_id.clone(),
        session_key: state.trusted.parts().session_key.clone(),
        run_id: state.trusted.parts().run_id.clone(),
        task_id: state.trusted.parts().task_id.clone(),
        source_event_id: state.trusted.parts().source_event_id.clone(),
        causation_event_id: state.trusted.parts().causation_event_id.clone(),
        decision_id: None,
    };
    let accounting: &dyn crate::cost::decision_attempt::DecisionAttemptAccounting = input.accounting.as_ref();
    let prediction = factory
        .prediction_port(Some(accounting))
        .predict(compiled.request(), &lineage)
        .await
        .expect("test: builtin prediction");
    let mut answers = BTreeMap::new();
    for question in GlobalQuestion::ALL
        .into_iter()
        .map(QuestionId::global)
        .chain(keys.iter().flat_map(|candidate| {
            CandidateQuestion::ALL
                .into_iter()
                .map(move |q| QuestionId::candidate(candidate, q))
        }))
    {
        if let Some(answer) = prediction.served.answer(&question) {
            answers.insert(question, answer.clone());
        }
    }
    let engine = causal_adapter::CausalEngine {
        observations: ObserveQueue::disabled(),
    };
    let composed = turn::analyze(
        &engine,
        &config.decision_engine,
        IntentInput {
            decision_id: &decision_id,
            answers: &answers,
            candidates: &keys,
        },
        &cancellation,
    )
    .await
    .expect("test: composed analysis");

    let driven = advisory
        .analyze(input, &cancellation)
        .await
        .expect("test: driver analysis");
    let repeated = DecisionAdvisory::new(Arc::clone(&config), Some(builtin()))
        .analyze(again, &cancellation)
        .await
        .expect("test: repeated driver analysis");
    assert_eq!(driven, composed, "the driver composes exactly the moved modules");
    assert_eq!(driven, repeated, "the analysis is repeatable");
}

/// How the metered turn of [`metered_turn_outcome`] ends after its first,
/// metered provider round.
#[derive(Clone, Copy, Debug)]
enum TurnEnding {
    Failure,
    Cancellation,
    SendRefusal,
}

/// The first round reports metered usage and asks for `file_read`; the second
/// round fails, is cancelled while in flight, or is refused at send admission.
struct MeteredThenEnds {
    ending: TurnEnding,
    calls: AtomicUsize,
    cancel: CancellationToken,
}
#[async_trait::async_trait]
impl Provider for MeteredThenEnds {
    fn capabilities(&self) -> crate::providers::traits::ProviderCapabilities {
        crate::providers::traits::ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        }
    }
    async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
        anyhow::bail!("unexpected completion path")
    }
    async fn chat_traced(
        &self,
        _: ChatRequest<'_>,
        model: &str,
        _: f64,
    ) -> anyhow::Result<crate::providers::traits::ChatTrace> {
        if self.calls.fetch_add(1, Ordering::SeqCst) > 0 {
            return match self.ending {
                TurnEnding::Failure => Err(anyhow::anyhow!("test: the second provider round fails")),
                TurnEnding::Cancellation => {
                    self.cancel.cancel();
                    std::future::pending::<anyhow::Result<crate::providers::traits::ChatTrace>>().await
                }
                TurnEnding::SendRefusal => Err(anyhow::anyhow!("test: a refused send never reaches the provider")),
            };
        }
        if matches!(self.ending, TurnEnding::SendRefusal) {
            // A spend ceiling of zero after the metered round, so the next
            // send is refused at admission (an exhausted default-derived token
            // slice only warns and sends since b84d56a68).
            crate::agent::send_admission::TEST_MONEY_CEILING.set(Some(0));
        }
        let now = chrono::Utc::now();
        Ok(crate::providers::traits::ChatTrace {
            response: ChatResponse {
                text: Some(String::new()),
                reasoning_content: None,
                tool_calls: vec![ToolCall {
                    id: "call_a".into(),
                    name: "file_read".into(),
                    arguments: "{}".into(),
                }],
            },
            attempts: vec![crate::llm::route_decision::ProviderAttempt {
                seq: 1,
                provider: "ollama".into(),
                model: model.into(),
                started_at: now,
                finished_at: now,
                status: crate::llm::route_decision::AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id: None,
            }],
            final_provider: "ollama".into(),
            final_model: model.into(),
            served_member: None,
            tokens_used: crate::llm::route_decision::TokenUsage {
                prompt_tokens: Some(500_000),
                completion_tokens: Some(250_000),
                total_tokens: Some(750_000),
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                reasoning_tokens: None,
                source: crate::llm::route_decision::TokenUsageSource::Reported,
            },
        })
    }
}

/// One real turn whose provider is metered once and then `ending`; returns
/// the result of the turn and the outcome the engine persisted.
async fn metered_turn_outcome(ending: TurnEnding) -> (anyhow::Result<()>, Vec<TurnOutcome>) {
    use crate::agent::turn_request::*;
    let _reset = crate::agent::send_admission::HookReset;
    let directory = tempfile::tempdir().unwrap();
    let mut runtime = crate::config::Config {
        workspace_dir: directory.path().to_path_buf(),
        ..Default::default()
    };
    runtime.autonomy.level = crate::security::AutonomyLevel::Full;
    runtime.tool_tiering.always_include.push("file_read".into());
    runtime.decision_engine = enabled(DecisionMode::Post);
    // 500 000 prompt tokens at 2 USD and 250 000 completion tokens at 4 USD
    // per million: exactly 2 USD, 2 000 000 micro-USD.
    runtime.cost.prices.insert(
        crate::config::schema::usage_pricing_key("ollama", "prx-local-model"),
        crate::config::schema::ModelPricing {
            input: 2.0,
            output: 4.0,
            cache_write: 0.0,
            cache_read: 0.0,
        },
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let tools: Arc<Vec<Box<dyn crate::tools::Tool>>> = Arc::new(vec![Box::new(DispatchSpy(Arc::clone(&calls)))]);
    let admission = crate::agent::test_admission::AdmittedTurn::with_config(
        runtime,
        "Use file_read to inspect ./fixture.txt.",
        Arc::clone(&tools),
    )
    .await;
    let cancel = CancellationToken::new();
    let provider = MeteredThenEnds {
        ending,
        calls: AtomicUsize::new(0),
        cancel: cancel.clone(),
    };
    // The same retained evidence the turn's terminal settles from.
    let retained = Arc::new(crate::agent::turn_contracts::RetainedProviderTrace::default());
    let mut adapter = admission.adapter();
    adapter.provider_trace = Some(Arc::clone(&retained));
    let mut history = vec![
        ChatMessage::system("system policy"),
        ChatMessage::user("Use file_read to inspect ./fixture.txt."),
    ];
    let result = crate::agent::turn_engine::run_turn(
        &mut history,
        TurnRequest {
            advice: None,
            channel_name: "cli",
            scope: None,
            mode: Default::default(),
            silent: true,
            expose_stay_silent: false,
            multimodal: &crate::config::MultimodalConfig::default(),
            schedule: TurnSchedule {
                read_only_tool_concurrency_window: 1,
                priority_scheduling_enabled: false,
                low_priority_tool_names: vec![],
            },
            compaction: None,
            decision: admission.decision(),
        },
        TurnServices {
            provider: &provider,
            provider_name: "ollama",
            model: "prx-local-model",
            temperature: 0.0,
            tools_registry: tools,
            observer: &crate::observability::NoopObserver {},
            hooks: &crate::hooks::HookManager::new(directory.path().to_path_buf()),
            approval: None,
            approval_resolver: None,
            runtime_adapter: Some(adapter),
            memory: ToolLoopMemory::none(),
        },
        TurnDelivery {
            cancellation: Some(cancel),
            on_delta: None,
            on_tool_call: None,
        },
    )
    .await
    .map(|_| ());
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        match ending {
            TurnEnding::SendRefusal => 1,
            TurnEnding::Failure | TurnEnding::Cancellation => 2,
        }
    );
    assert!(
        retained.snapshot().0.is_some(),
        "the metered round is retained for the terminal settlement"
    );
    assert!(
        admission
            .decision()
            .service
            .drain_writes(std::time::Instant::now() + std::time::Duration::from_secs(2))
            .await
    );
    let probe = TurnProbe {
        requests: Vec::new(),
        store: directory.path().join("decision-engine.sqlite"),
        dispatches: calls.load(Ordering::SeqCst),
        store_opens: 0,
        credential_reads: 0,
        _directory: directory,
    };
    let outcomes = recorded(&probe).await;
    drop(admission);
    (result, outcomes)
}

/// P2-R10: a turn that is metered and then fails, is cancelled or is refused
/// at send records the settled cost of its metered usage, the same usage the
/// terminal settles from the retained provider evidence, with its class.
#[tokio::test]
async fn ended_turns_record_the_settled_metered_cost() {
    for (ending, class) in [
        (TurnEnding::Failure, TurnResultClass::Failed),
        (TurnEnding::Cancellation, TurnResultClass::Cancelled),
        (TurnEnding::SendRefusal, TurnResultClass::Refused),
    ] {
        let (result, outcomes) = metered_turn_outcome(ending).await;
        assert!(result.is_err(), "{ending:?}: the turn does not complete");
        assert_eq!(outcomes.len(), 1, "{ending:?}");
        let outcome = outcomes.first().expect("test: outcome");
        assert_eq!(outcome.result(), class, "{ending:?}");
        assert_eq!(outcome.cost_micro_usd(), Some(2_000_000), "{ending:?}");
    }
}
