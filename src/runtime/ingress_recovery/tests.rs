#![cfg(test)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic, clippy::print_stdout)]

use super::*;
use crate::agent::{agent::Agent, dispatcher::XmlToolDispatcher};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, TokenUsage, TokenUsageSource};
use crate::memory::SqliteMemory;
use crate::providers::traits::ChatTrace;
use crate::providers::{ChatRequest, ChatResponse, Provider};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const CHILD: &str = "runtime::ingress_recovery::tests::fresh_process_ingress_child";
const MODEL: &str = "prx-ingress-model";
const INPUT: &str = "memory_search: Explain the Rust expression `2 + 2`.";
const PROBE: &str = "Explain the current probe result.";
const ACK: &str = "PRX_INGRESS_ACK:";

#[derive(Serialize, Deserialize)]
struct Report {
    pid: u32,
    calls: usize,
    historical_resends: usize,
    events: Vec<MessageEvent>,
}

async fn report(memory: &Arc<dyn Memory>, workspace: &Path, calls: usize, historical_resends: usize) -> Report {
    let workspace_id = workspace.to_string_lossy().into_owned();
    let owner_id = format!("owner:{workspace_id}:agent_api:embedded-caller");
    let event_ids = {
        let conn = rusqlite::Connection::open_with_flags(
            workspace.join("memory/brain.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut statement = conn
            .prepare("SELECT event_id FROM message_events WHERE workspace_id=?1 AND owner_id=?2 ORDER BY id LIMIT 129")
            .unwrap();
        let rows = statement
            .query_map(rusqlite::params![workspace_id, owner_id], |row| row.get::<_, String>(0))
            .unwrap();
        let ids = rows.collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert!(ids.len() <= 128, "fixture must not truncate event evidence");
        ids
    }; // Close the read-only observer connection before awaiting the actual repository readback.
    assert!(!event_ids.is_empty(), "expected a non-empty value");
    let mut events = Vec::new();
    for event_id in event_ids {
        let event = memory
            .find_owned_message_event(&workspace_id, &owner_id, &event_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.workspace_id, workspace_id);
        assert_eq!(event.owner_id.as_deref(), Some(owner_id.as_str()));
        events.push(event);
    }
    events.sort_by_key(|row| row.id);
    assert!(
        events
            .windows(2)
            .all(|pair| matches!(pair, [left, right] if left.id < right.id)),
        "duplicate durable row IDs in evidence"
    );
    let mut event_ids = std::collections::BTreeSet::new();
    assert!(
        events.iter().all(|row| event_ids.insert(row.event_id.as_str())),
        "duplicate durable event identities in evidence"
    );
    Report {
        pid: std::process::id(),
        calls,
        historical_resends,
        events,
    }
}

fn acknowledge(report: &Report) {
    println!("{ACK}{}", serde_json::to_string(report).unwrap());
    std::io::stdout().flush().unwrap();
}

struct RecordedProvider {
    memory: Arc<dyn Memory>,
    workspace: PathBuf,
    calls: Arc<AtomicUsize>,
    historical_resends: Arc<AtomicUsize>,
    mode: String,
}

#[async_trait::async_trait]
impl Provider for RecordedProvider {
    async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
        anyhow::bail!("fixture requires the actual traced provider dispatch")
    }

    async fn chat_traced(&self, request: ChatRequest<'_>, model: &str, _: f64) -> anyhow::Result<ChatTrace> {
        assert_eq!(model, MODEL);
        let calls = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.mode == "probe" {
            // A resend replays the historical input as a message of its own.
            // The owner's memory is recalled by design into two places only:
            // the memory index at the end of the system prompt (the fixture's
            // core note carries the input's text) and the recall prefix of
            // the probe's own request, ahead of the probe's text. Neither is a
            // resend.
            let resent = request.messages.iter().any(|message| {
                if message.role == "system" {
                    return false;
                }
                message
                    .content
                    .split_once(PROBE)
                    .map_or_else(|| message.content.contains(INPUT), |(_, after)| after.contains(INPUT))
            });
            self.historical_resends.fetch_add(usize::from(resent), Ordering::SeqCst);
            assert!(
                !resent,
                "test: recovery must never resend the historical input to the provider"
            );
            assert!(
                request.messages.iter().any(|message| message.content.contains(PROBE)),
                "test: the new probe owns this provider request"
            );
        }
        assert_eq!(calls, 1, "a source may not be resent");
        if self.mode == "pending" {
            acknowledge(
                &report(
                    &self.memory,
                    &self.workspace,
                    calls,
                    self.historical_resends.load(Ordering::SeqCst),
                )
                .await,
            );
            // Parent kills only this owned process after the durable-source/provider-entry acknowledgement.
            // No fabricated provider completion, token usage or terminal is returned.
            std::future::pending::<()>().await;
        }
        let now = chrono::Utc::now();
        Ok(ChatTrace {
            response: ChatResponse {
                text: Some("The expression adds two integers.".into()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            },
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "ollama".into(),
                model: model.into(),
                started_at: now,
                finished_at: now,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id: None,
            }],
            final_provider: "ollama".into(),
            final_model: model.into(),
            served_member: None,
            tokens_used: TokenUsage {
                prompt_tokens: Some(17),
                completion_tokens: Some(5),
                total_tokens: Some(22),
                source: TokenUsageSource::Reported,
                ..TokenUsage::default()
            },
        })
    }
}

fn turn<'a>(
    agent: &'a mut Agent,
    input: &'a str,
) -> std::pin::Pin<Box<impl std::future::Future<Output = anyhow::Result<String>> + 'a>> {
    Box::pin(agent.turn(input))
}

#[tokio::test]
#[ignore = "child mode is invoked only by the owned fresh-process ingress tests"]
async fn fresh_process_ingress_child() {
    let workspace = PathBuf::from(std::env::var_os("PRX_INGRESS_TEST_WORKSPACE").expect("owned child workspace"));
    let mode = std::env::var("PRX_INGRESS_TEST_MODE").expect("owned child mode");
    assert!(matches!(
        mode.as_str(),
        "completed" | "pending" | "probe" | "float-first" | "float-next"
    ));
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&workspace).unwrap());
    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.clone();
    config.config_path = workspace.join("config.toml");
    config.default_model = Some(MODEL.into());
    if mode.starts_with("float-") {
        config.cost.prices.insert(
            format!("ollama/{MODEL}"),
            crate::config::schema::ModelPricing {
                input: 0.002_917_600_000_000_000_2_f64 * 1_000_000.0 / 17.0,
                output: 0.0,
                cache_write: 0.0,
                cache_read: 0.0,
            },
        );
    }
    config.autonomy.level = crate::security::AutonomyLevel::ReadOnly;
    config.providers.models.push(
        toml::from_str(&format!(
            "provider = \"ollama\"\nmodel = \"{MODEL}\"\noperations = [\"chat\"]\nnative_tools = true\n"
        ))
        .unwrap(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let historical_resends = Arc::new(AtomicUsize::new(0));
    let mut agent = Agent::builder()
        .runtime_config(config, "ollama")
        .provider(Box::new(RecordedProvider {
            memory: Arc::clone(&memory),
            workspace: workspace.clone(),
            calls: Arc::clone(&calls),
            historical_resends: Arc::clone(&historical_resends),
            mode: mode.clone(),
        }))
        .tools(vec![Box::new(crate::tools::memory_search::MemorySearchTool::new(
            workspace.clone(),
            Arc::clone(&memory),
            true,
        ))])
        .memory(Arc::clone(&memory))
        .observer(Arc::new(crate::observability::NoopObserver {}))
        .tool_dispatcher(Box::new(XmlToolDispatcher))
        .build()
        .unwrap();
    let input = if mode == "probe" {
        PROBE
    } else if mode == "float-next" {
        "memory_search: Explain the saved Rust expression `2 + 2` again."
    } else {
        INPUT
    };
    if mode != "probe" {
        agent.seed_scoped_query_memory_for_test(input).await;
    }
    let result = turn(&mut agent, input).await;
    assert!(result.is_ok(), "actual ingress failed: {result:?}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "test: every new input owns exactly one provider call"
    );
    drop(agent);
    acknowledge(
        &report(
            &memory,
            &workspace,
            calls.load(Ordering::SeqCst),
            historical_resends.load(Ordering::SeqCst),
        )
        .await,
    );
}

struct OwnedChild {
    child: Child,
    ack: std::sync::mpsc::Receiver<Report>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl OwnedChild {
    fn start(workspace: &Path, mode: &str) -> Self {
        let stderr = std::fs::File::create(workspace.join(format!("{mode}.stderr"))).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([CHILD, "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env("PRX_INGRESS_TEST_WORKSPACE", workspace)
            .env("PRX_INGRESS_TEST_MODE", mode)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sent, ack) = std::sync::mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            let mut consumed = 0;
            let mut sent = Some(sent);
            let bounded = std::io::Read::take(stdout, 256 * 1024 + 1);
            for line in std::io::BufReader::new(bounded).lines() {
                let line = line.unwrap();
                consumed += line.len();
                assert!(consumed <= 256 * 1024, "bounded child diagnostic output");
                if let Some((_, json)) = line.split_once(ACK) {
                    sent.take()
                        .expect("one acknowledgement per child")
                        .send(serde_json::from_str(json).unwrap())
                        .unwrap();
                }
            }
        });
        Self {
            child,
            ack,
            reader: Some(reader),
        }
    }

    fn acknowledgement(&self) -> Report {
        self.ack
            .recv_timeout(Duration::from_mins(1))
            .expect("actual child phase acknowledgement")
    }

    fn finish(&mut self, killed: bool) {
        if killed {
            self.child.kill().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.success(), !killed, "owned child exit: {status}");
                break;
            }
            assert!(Instant::now() < deadline, "owned child did not terminate");
            // Bounded exit watchdog only; neither crash nor recovery phase is selected by elapsed time.
            std::thread::park_timeout(Duration::from_millis(10));
        }
        self.reader.take().unwrap().join().unwrap();
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn source<'a>(report: &'a Report, input: &str) -> &'a MessageEvent {
    let sources: Vec<_> = report
        .events
        .iter()
        .filter(|row| {
            row.role == "user"
                && row.content == input
                && row
                    .raw_payload_json
                    .as_deref()
                    .is_some_and(|raw| raw.contains("prx_ingress_capsule"))
        })
        .collect();
    assert_eq!(
        sources.len(),
        1,
        "exactly one stored ingress source: {:?}",
        report
            .events
            .iter()
            .filter(|row| row.role == "user")
            .map(|row| (
                row.content.chars().take(80).collect::<String>(),
                row.raw_payload_json
                    .as_deref()
                    .map(|raw| raw.chars().take(160).collect::<String>())
            ))
            .collect::<Vec<_>>()
    );
    sources.into_iter().next().unwrap()
}

fn final_for<'a>(report: &'a Report, event: &MessageEvent) -> Option<&'a MessageEvent> {
    let key = format!("turn:{}:final", event.run_id.as_ref().unwrap());
    report
        .events
        .iter()
        .find(|row| row.idempotency_key.as_deref() == Some(&key))
}

fn verify_recovery(completed: bool) {
    let workspace = tempfile::tempdir().unwrap().keep();
    println!("retained ingress recovery fixture: {}", workspace.display());
    let mut first = OwnedChild::start(workspace.as_path(), if completed { "completed" } else { "pending" });
    let before = first.acknowledgement();
    assert_eq!(before.pid, first.child.id());
    assert_eq!(before.calls, 1);
    let original = source(&before, INPUT);
    let before_final = final_for(&before, original);
    assert_eq!(before_final.is_some(), completed);
    first.finish(!completed);
    let mut next = OwnedChild::start(workspace.as_path(), "probe");
    let after = next.acknowledgement();
    assert_eq!(after.pid, next.child.id());
    next.finish(false);
    assert_ne!(before.pid, after.pid);
    assert_eq!(after.calls, 1, "test: the new probe owns one provider call");
    assert_eq!(
        after.historical_resends, 0,
        "test: no historical provider call may be resent"
    );
    let restored = source(&after, INPUT);
    assert_eq!(
        serde_json::to_value(original).unwrap(),
        serde_json::to_value(restored).unwrap()
    );
    let probe = source(&after, PROBE);
    assert_ne!(
        original.session_key, probe.session_key,
        "new instance is a new session, not restored live authority"
    );
    assert_ne!(original.run_id, probe.run_id);
    assert_eq!(original.owner_id, probe.owner_id);
    let old_capsule = capsule_from_event(original).unwrap();
    let new_capsule = capsule_from_event(probe).unwrap();
    assert_eq!(old_capsule.backend_namespace, new_capsule.backend_namespace);
    let probe_final = final_for(&after, probe).expect("test: actual provider-completed probe terminal");
    let probe_payload: serde_json::Value = serde_json::from_str(
        probe_final
            .raw_payload_json
            .as_ref()
            .expect("test: probe terminal payload"),
    )
    .expect("test: probe terminal JSON");
    assert!(
        probe_payload
            .get("provider_outcome")
            .is_some_and(|value| !value.is_null()),
        "test: the probe terminal retains its own provider outcome"
    );
    let state = if completed { "reconciled" } else { "unconfirmed" };
    let recovery_key = format!("ingress:{}:{state}", original.event_id);
    let evidence: Vec<_> = after
        .events
        .iter()
        .filter(|row| row.idempotency_key.as_deref() == Some(&recovery_key))
        .collect();
    assert_eq!(evidence.len(), 1);
    let evidence = evidence.into_iter().next().unwrap();
    // A completed turn is reconciled by its owner, in its own terminal commit,
    // before the process exits; the next process neither rewrites nor relabels
    // it. A killed turn is left to the next process.
    let owner_written = before
        .events
        .iter()
        .find(|row| row.idempotency_key.as_deref() == Some(&recovery_key));
    assert_eq!(owner_written.is_some(), completed);
    if let Some(owner_written) = owner_written {
        assert_eq!(
            serde_json::to_value(owner_written).unwrap(),
            serde_json::to_value(evidence).unwrap()
        );
        assert_eq!(evidence.content, "turn.ingress.reconciled final committed by its owner");
        let relabel = format!("ingress:{}:unconfirmed", original.event_id);
        assert!(
            !after
                .events
                .iter()
                .any(|row| row.idempotency_key.as_deref() == Some(&relabel)),
            "the next process never relabels a row its owner settled"
        );
    }
    assert_eq!(evidence.causation_event_id.as_deref(), Some(original.event_id.as_str()));
    assert_eq!(evidence.run_id, original.run_id);
    assert_eq!(evidence.owner_id, original.owner_id);
    assert_eq!(evidence.session_key, original.session_key);
    let payload: serde_json::Value = serde_json::from_str(evidence.raw_payload_json.as_ref().unwrap()).unwrap();
    assert_eq!(
        payload
            .pointer("/ingress_recovery/state")
            .and_then(serde_json::Value::as_str),
        Some(state)
    );
    assert_eq!(
        payload.pointer("/ingress_recovery/capsule").expect("recovery capsule"),
        &serde_json::to_value(&old_capsule).unwrap()
    );
    if let Some(before_final) = before_final {
        let old_final = final_for(&after, original).unwrap();
        assert_eq!(
            serde_json::to_value(before_final).unwrap(),
            serde_json::to_value(old_final).unwrap()
        );
        let old: serde_json::Value = serde_json::from_str(old_final.raw_payload_json.as_ref().unwrap()).unwrap();
        assert_eq!(
            old.pointer("/provider_outcome/tokens_used/prompt_tokens")
                .and_then(serde_json::Value::as_u64),
            Some(17)
        );
        assert_eq!(
            old.pointer("/provider_outcome/tokens_used/completion_tokens")
                .and_then(serde_json::Value::as_u64),
            Some(5)
        );
        assert_eq!(
            old.pointer("/provider_outcome/tokens_used/total_tokens")
                .and_then(serde_json::Value::as_u64),
            Some(22)
        );
    } else {
        assert!(
            final_for(&after, original).is_none(),
            "missing completion stays unknown"
        );
        assert!(evidence.content.contains("usage remain unconfirmed"));
    }
}

#[test]
fn fresh_process_rejoins_original_signed_final_without_restoring_session_or_resending() {
    verify_recovery(true);
}

#[test]
fn killed_process_input_stays_unconfirmed_without_provider_resend_or_fake_terminal() {
    verify_recovery(false);
}

#[test]
fn normally_completed_agent_float_turn_restarts_and_accepts_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = OwnedChild::start(dir.path(), "float-first");
    let before = first.acknowledgement();
    first.finish(false);
    assert_eq!(before.calls, 1);
    let source = source(&before, INPUT);
    let receipt = final_for(&before, source).expect("normally completed first turn");
    let payload: serde_json::Value = serde_json::from_str(receipt.raw_payload_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        payload
            .pointer("/usage_settlement/cost_usd")
            .and_then(serde_json::Value::as_f64),
        Some(0.002_917_600_000_000_000_2_f64)
    );
    let mut next = OwnedChild::start(dir.path(), "float-next");
    let after = next.acknowledgement();
    next.finish(false);
    assert_eq!(after.calls, 1, "the next agent turn must reach the provider");
    assert_ne!(before.pid, after.pid);
    // The owner reconciled its own row before it exited.
    for report in [&before, &after] {
        assert!(
            report
                .events
                .iter()
                .any(|row| row.event_type == "turn.ingress.reconciled"
                    && row.causation_event_id.as_deref() == Some(source.event_id.as_str()))
        );
    }
    assert!(
        !after
            .events
            .iter()
            .any(|row| row.event_type == "turn.ingress.quarantined")
    );
}

fn recovery_config(workspace: &Path) -> crate::config::Config {
    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.to_path_buf();
    config
}

fn recovery_input(workspace: &Path, run: &str) -> MessageEventInput {
    serde_json::from_value(serde_json::json!({
        "event_id": null, "idempotency_key": format!("turn:{run}:input"),
        "workspace_id": workspace.to_string_lossy(), "owner_id": "prx_user",
        "source": "agent", "channel": "agent_api", "session_key": "prx_session",
        "run_id": run, "role": "user", "event_type": "message.created",
        "content": "recovery fixture", "raw_payload_json": null,
        "visibility": "session"
    }))
    .unwrap()
}

async fn recovery_recorder(
    memory: Arc<dyn Memory>,
    config: &crate::config::Config,
) -> (Arc<IngressRecorder>, super::super::turn_cleanup::CleanupTicket) {
    let tracker = Arc::new(super::super::turn_cleanup::CleanupTracker::default());
    let ticket = tracker.register(tokio_util::sync::CancellationToken::new()).unwrap();
    let recorder = IngressRecorder::prepare(memory, config, &ticket)
        .await
        .unwrap()
        .unwrap();
    (recorder, ticket)
}

#[tokio::test]
async fn recovery_with_unavailable_key_stays_unrecorded_without_retry() {
    let dir = tempfile::tempdir().unwrap();
    let config = recovery_config(dir.path());
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).unwrap());
    let generation = crate::config::ConfigGenerationManager::new(config).pin();
    let tracker = Arc::new(super::super::turn_cleanup::CleanupTracker::default());
    let recovery = RecoveryScope::prepare(
        &generation,
        memory,
        crate::tools::capability::turn_state::TurnSurfaceKind::AgentLoop,
        &tracker,
    )
    .await
    .expect("missing decision key does not abort repository recovery");
    assert!(recovery.ingress_recovery_enabled());
    assert!(
        !dir.path().join("self/causal_tree/.decision_key").exists(),
        "decision key must not be created without a plane-on workspace key"
    );
    assert!(!dir.path().join("self/causal_tree/decisions.db").exists());
    tracker
        .drain(tokio::time::Instant::now() + Duration::from_secs(5))
        .await
        .unwrap();
}

#[tokio::test]
async fn crash_after_ingress_record_marks_interrupted_after_reopen_without_decision_service() {
    let dir = tempfile::tempdir().unwrap();
    let config = recovery_config(dir.path());
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).unwrap());
    let (recorder, ticket) = recovery_recorder(memory.clone(), &config).await;
    let event = recorder
        .append(recovery_input(dir.path(), "prx_old_run"))
        .await
        .unwrap();
    ticket.finish(true);
    drop(recorder);
    drop(memory);
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).unwrap());
    let (recorder, ticket) = recovery_recorder(memory.clone(), &config).await;
    recorder
        .append(recovery_input(dir.path(), "prx_next_run"))
        .await
        .unwrap();
    let interrupted = memory
        .find_owned_message_event_by_idempotency_key(
            &dir.path().to_string_lossy(),
            "prx_user",
            &format!("ingress:{}:unconfirmed", event.event_id),
        )
        .await
        .unwrap()
        .expect("interrupted input must recover without a decision service");
    assert_eq!(interrupted.event_type, "turn.ingress.interrupted");
    ticket.finish(true);
}

/// P2-R21: a pre-Part-2 (v1/v2) capsule is excluded by the recovery scan in
/// SQL. Recovery reads no legacy key, writes no marker and leaves its state.
#[tokio::test]
async fn legacy_capsules_are_ignored_without_key_reads() {
    let dir = tempfile::tempdir().unwrap();
    let config = recovery_config(dir.path());
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).unwrap());
    let (recorder, ticket) = recovery_recorder(memory.clone(), &config).await;
    let run = "prx_legacy_run";
    let event_id = uuid::Uuid::new_v4().to_string();
    let capsule = crate::memory::ingress_recovery::IngressCapsule {
        version: 2,
        key_id: None,
        backend_namespace: recorder.backend_namespace().to_owned(),
        scope: crate::memory::ingress_recovery::IngressRecoveryScope {
            workspace_id: dir.path().to_string_lossy().into_owned(),
            owner_id: "prx_user".into(),
            source: crate::memory::MessageEventSource::Agent,
        },
        lifetime: uuid::Uuid::nil().to_string(),
        input_event_id: event_id.clone(),
        input_key: format!("turn:{run}:input"),
        run_id: run.to_owned(),
        input_digest: "00".repeat(32),
        authentication: "00".repeat(32),
    };
    let capsule_json = serde_json::to_string(&capsule).unwrap();
    let mut input = recovery_input(dir.path(), run);
    input.event_id = Some(event_id.clone());
    input.raw_payload_json =
        Some(serde_json::json!({"prx_ingress_capsule": capsule, "original_payload_json": null}).to_string());
    let planted = memory.append_message_event(input).await.unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("memory/brain.db")).unwrap();
    conn.execute(
        "INSERT INTO ingress_recovery(cursor, input_event_id, workspace_id, owner_id, source, input_key, lifetime,
            capsule_json, state) VALUES(?1, ?2, ?3, 'prx_user', 'agent', ?4, ?5, ?6, 'pending')",
        rusqlite::params![
            planted.id,
            event_id,
            dir.path().to_string_lossy(),
            capsule.input_key,
            capsule.lifetime,
            capsule_json
        ],
    )
    .unwrap();
    // An unreadable legacy key: any key read during recovery would fail it.
    let key = dir.path().join("self/causal_tree/.decision_key");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, [42_u8; 32]).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    ticket.finish(true);
    drop(recorder);

    let (next, next_ticket) = recovery_recorder(memory.clone(), &config).await;
    next.append(recovery_input(dir.path(), "prx_next_run")).await.unwrap();
    for marker in ["unconfirmed", "reconciled", "quarantine"] {
        assert!(
            memory
                .find_owned_message_event_by_idempotency_key(
                    &dir.path().to_string_lossy(),
                    "prx_user",
                    &format!("ingress:{event_id}:{marker}"),
                )
                .await
                .unwrap()
                .is_none(),
            "a legacy capsule gets no {marker} marker"
        );
    }
    let state: String = conn
        .query_row(
            "SELECT state FROM ingress_recovery WHERE input_event_id = ?1",
            [&event_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "pending", "the legacy row keeps its state");
    next_ticket.finish(true);
}

fn terminal_scope(memory: Arc<dyn Memory>, workspace: &Path) -> RecoveryScope {
    RecoveryScope {
        memory,
        workspace: workspace.to_path_buf(),
        workspace_id: workspace.to_string_lossy().into_owned(),
        recordable: true,
        surface: crate::tools::capability::turn_state::TurnSurfaceKind::AgentLoop,
        authority: Arc::new(RecoveryAuthority { repository: None }),
    }
}

#[tokio::test]
async fn rejoin_with_wrong_owner_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).unwrap());
    let mut input = recovery_input(dir.path(), "prx_run");
    input.idempotency_key = Some("turn:prx_run:final".into());
    memory.append_message_event(input).await.unwrap();
    let error = terminal_scope(memory, dir.path())
        .rejoin_terminal("prx_run", "prx_other")
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "terminal replay scope does not match its owner");
}

#[tokio::test]
async fn rejoin_with_foreign_workspace_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).unwrap());
    let scope = terminal_scope(memory.clone(), dir.path());
    let (recorder, ticket) = recovery_recorder(memory, &recovery_config(dir.path())).await;
    let event = recorder.append(recovery_input(dir.path(), "prx_run")).await.unwrap();
    let mut capsule = capsule_from_event(&event).unwrap();
    capsule.scope.workspace_id = "prx_foreign_workspace".into();
    let error = scope
        .rejoin_ingress_terminal(&capsule, Instant::now() + Duration::from_secs(5), &ticket.owner())
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "recovery service workspace differs from capsule");
    ticket.finish(true);
}

#[tokio::test]
async fn recovery_off_when_user_message_recording_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = recovery_config(dir.path());
    config.memory.events.record_user_messages = false;
    let config = Arc::new(config);
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).unwrap());
    let tracker = Arc::new(super::super::turn_cleanup::CleanupTracker::default());
    let ticket = tracker.register(tokio_util::sync::CancellationToken::new()).unwrap();
    assert!(
        IngressRecorder::prepare(Arc::clone(&memory), &config, &ticket)
            .await
            .unwrap()
            .is_none()
    );
    let fabric = crate::memory::MemoryFabric::new(memory.clone(), dir.path().to_string_lossy().into_owned())
        .with_ingress_recovery(&config, &ticket)
        .await
        .unwrap();
    let event = memory
        .append_message_event(recovery_input(dir.path(), "prx_run"))
        .await
        .unwrap();
    fabric.verify_ingress_input(&event).unwrap();
    let generation = crate::config::ConfigGenerationManager::new(config.as_ref().clone()).pin();
    let recovery = RecoveryScope::prepare(
        &generation,
        memory,
        crate::tools::capability::turn_state::TurnSurfaceKind::AgentLoop,
        &tracker,
    )
    .await
    .unwrap();
    assert!(!recovery.ingress_recovery_enabled());
    assert!(!dir.path().join("self/causal_tree/decisions.db").exists());
    ticket.finish(true);
    tracker
        .drain(tokio::time::Instant::now() + Duration::from_secs(5))
        .await
        .unwrap();
}

#[path = "auth_02_2a_tests.rs"]
mod auth_02_2a_tests;

#[tokio::test]
async fn recovery_settled_receipt_each_bound_field_is_refused() {
    auth_02_2a_tests::recovery_settled_receipt_each_bound_field_is_refused().await;
}

#[path = "auth_02_3_tests.rs"]
mod auth_02_3_tests;

#[tokio::test]
async fn recovery_terminal_loser_touches_no_outbox_or_ledger() {
    auth_02_3_tests::recovery_terminal_loser_touches_no_outbox_or_ledger().await;
}

#[tokio::test]
async fn recovery_nonmonetary_pricing_commits_disposition() {
    auth_02_3_tests::recovery_nonmonetary_pricing_commits_disposition().await;
}

#[tokio::test]
async fn recovery_terminal_claim_each_bound_field_is_refused() {
    auth_02_3_tests::recovery_terminal_claim_each_bound_field_is_refused().await;
}

#[tokio::test]
async fn recovery_terminal_commit_wrapped_backends_contract() {
    auth_02_3_tests::recovery_terminal_commit_wrapped_backends_contract().await;
}

#[tokio::test]
async fn recovery_terminal_commit_survives_restart() {
    auth_02_3_tests::recovery_terminal_commit_survives_restart().await;
}

#[tokio::test]
async fn recovery_erasure_indexes_settlement_terminal() {
    auth_02_3_tests::recovery_erasure_indexes_settlement_terminal().await;
}

#[test]
fn recovery_restart_from_killed_process() {
    auth_02_3_tests::recovery_restart_from_killed_process();
}

#[path = "outcome_tests.rs"]
mod outcome_tests;

#[path = "subscription_recovery_tests.rs"]
mod subscription_recovery_tests;

#[tokio::test]
async fn recovery_subscription_commit_survives_restart() {
    subscription_recovery_tests::recovery_subscription_commit_survives_restart().await;
}

#[test]
fn recovery_subscription_restart_from_killed_process() {
    subscription_recovery_tests::recovery_subscription_restart_from_killed_process();
}

#[ignore = "child mode is invoked only by the owned recovery restart test"]
#[tokio::test]
async fn fresh_process_recovery_child() {
    auth_02_3_tests::fresh_process_recovery_child().await;
}
