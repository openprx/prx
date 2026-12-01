//! Progress of a held turn after a hello whose replay had nothing to send,
//! on the first connection and on a new connection after a reconnect.
use super::*;

/// Upper bound for each wait on the host side.
const DEADLINE: Duration = Duration::from_secs(15);
/// Bound on reconnect attempts while the previous connection is torn down.
const RECONNECT_ATTEMPTS: usize = 100;

/// Holds every provider call until the test hands out one permit for it.
struct GateProvider {
    entered: AtomicUsize,
    permits: tokio::sync::Semaphore,
}

impl GateProvider {
    async fn hold(&self) -> anyhow::Result<String> {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("test: gate closed"))?;
        permit.forget();
        Ok("gated reply".to_string())
    }
}

#[async_trait::async_trait]
impl Provider for GateProvider {
    async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
        self.hold().await
    }

    async fn chat_with_history(&self, _: &[ChatMessage], _: &str, _: f64) -> anyhow::Result<String> {
        self.hold().await
    }
}

fn is_progress_frame(frame: &Value) -> bool {
    match frame["method"].as_str() {
        Some("reply.typing" | "tool.event") => true,
        Some("turn.status") => !matches!(frame["params"]["state"].as_str(), Some("done" | "failed")),
        _ => false,
    }
}

/// Run one turn whose provider call is held: a progress frame of the turn
/// must reach the host while the call is held, then the released turn ends
/// `done`.
async fn held_turn_shows_progress(host: &mut Host, provider: &GateProvider, id: i64, message_id: &str) {
    let entered_before = provider.entered.load(Ordering::SeqCst);
    host.send(&inbound_message(
        id,
        "conv-1",
        message_id,
        "hold the provider",
        u64::try_from(id).unwrap_or(1),
    ))
    .await;
    let deadline = tokio::time::Instant::now() + DEADLINE;
    let mut seen = Vec::new();
    let mut progress = false;
    let held = |provider: &GateProvider| provider.entered.load(Ordering::SeqCst) > entered_before;
    while !(progress && held(provider)) && tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain.min(Duration::from_millis(200)), host.recv()).await else {
            continue;
        };
        if frame.get("method").is_some() {
            ack(host, &frame).await;
        }
        progress |= is_progress_frame(&frame) && frame["params"]["conversation_id"] == "conv-1";
        seen.push(frame);
    }
    assert!(
        held(provider),
        "turn {message_id} never reached the provider; frames: {seen:?}"
    );
    assert!(
        progress,
        "no typing or non-terminal turn.status of turn {message_id} reached the host while the provider held it; \
         frames: {seen:?}"
    );
    assert!(
        !seen.iter().any(|frame| frame["method"] == "reply.text"),
        "turn {message_id} replied while its provider call was held: {seen:?}"
    );

    provider.permits.add_permits(1);
    let deadline = tokio::time::Instant::now() + DEADLINE;
    let mut done = false;
    while !done && tokio::time::Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(frame) = tokio::time::timeout(remain, host.recv()).await else {
            break;
        };
        if frame.get("method").is_some() {
            ack(host, &frame).await;
        }
        done = frame["method"] == "turn.status" && frame["params"]["state"] == "done";
        seen.push(frame);
    }
    assert!(
        done,
        "released turn {message_id} did not end with turn.status done; frames: {seen:?}"
    );
}

/// Connect again once the previous connection is released and complete a
/// hello on the new connection.
async fn reconnect(channel: &RamfluxChannel) -> Host {
    for _ in 0..RECONNECT_ATTEMPTS {
        let mut host = Host::connect(channel.socket_path()).await;
        let answer = hello(&mut host, "full").await;
        if answer["result"]["ok"] == true {
            return host;
        }
        // Rejected as a second connection while the first is torn down.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("test: no hello was accepted on a new connection");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hello_progress_flows_after_an_empty_replay_on_first_and_new_connections() {
    let provider = Arc::new(GateProvider {
        entered: AtomicUsize::new(0),
        permits: tokio::sync::Semaphore::new(0),
    });
    let (_dir, channel, _memory, mut host) = boot(
        |_| RamfluxConfig::default(),
        Arc::clone(&provider) as Arc<dyn Provider>,
        Vec::new(),
        crate::config::ToolTieringConfig::default(),
        crate::security::AutonomyLevel::Full,
        "full",
    )
    .await;
    held_turn_shows_progress(&mut host, &provider, 3, "m1").await;
    drain_late_frames(&mut host).await;

    drop(host);
    let mut host = reconnect(&channel).await;
    held_turn_shows_progress(&mut host, &provider, 4, "m2").await;
}
