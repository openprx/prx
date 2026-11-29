use super::*;

/// Measured against the committed `voice-talk-realtime` component with a
/// store-lifetime budget: instantiation plus `get-spec` fits in 100 000
/// fuel units with no call left, 150 000 and 200 000 fund exactly one
/// `execute`, and each further call costs roughly 50 000. 175 000 sits in
/// the middle of the one-call band.
const ONE_TOOL_CALL_FUEL: u64 = 175_000;

#[tokio::test]
async fn tool_fuel_is_metered_per_invocation() {
    let temp = TempDir::new().unwrap();
    install_voice_tool(
        temp.path(),
        &format!("max_fuel = {ONE_TOOL_CALL_FUEL}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    for call in 1..=3 {
        assert_voice_tool_healthy(&runtime, &format!("call {call} under a per-call fuel budget")).await;
    }
}

fn audit_hook_manifest(resources: &str) -> String {
    format!(
        r#"[plugin]
name = "audit-hook"
version = "0.1.0"
description = "hook recovery regression fixture"
wasm = "plugin.wasm"

[[capabilities]]
type = "hook"
name = "audit"

[[capabilities.events]]
pattern = "prx.lifecycle.*"

[permissions]
required = ["log", "kv", "events"]
optional = []

[resources]
{resources}
"#
    )
}

/// `audit-hook` needs `events`, which is not auto-granted, so the fixture
/// is installed as a managed plugin like the documented-hook test does.
fn install_audit_hook(workspace: &Path, resources: &str) {
    install_fixture_with_manifest(
        workspace,
        "audit-hook",
        "pdk/rust/examples/audit-hook",
        &audit_hook_manifest(resources),
    );
}

/// The guest JSON-parses the payload of `tool_call` events into a DOM, so
/// four megabytes of payload cannot fit an 8 MB linear memory.
/// `max_payload_bytes` keeps the delivery past the host-side guard.
const TRAPPING_HOOK_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000
max_payload_bytes = 8388608";

const GUARDED_HOOK_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000";

const TRAPPING_HOOK_EVENT: &str = "prx.lifecycle.tool_call";
const HEALTHY_HOOK_EVENT: &str = "prx.lifecycle.turn_complete";

fn trapping_hook_payload() -> String {
    serde_json::json!({"tool": "shell", "filler": "x".repeat(4 * 1024 * 1024)}).to_string()
}

#[tokio::test]
async fn hook_recovers_on_a_fresh_store_after_a_guest_trap() {
    let temp = TempDir::new().unwrap();
    install_audit_hook(temp.path(), TRAPPING_HOOK_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    runtime.emit_hook(TRAPPING_HOOK_EVENT, &trapping_hook_payload()).await;
    runtime
        .emit_hook(HEALTHY_HOOK_EVENT, r#"{"source":"recovery-test"}"#)
        .await;

    let adapter = single_status_adapter(&runtime, "hook_adapters").await;
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "invocation_count"), 2, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 1, "{adapter}");
    assert_eq!(
        adapter_counter(&adapter, "failure_count"),
        1,
        "only the trapping delivery may fail: {adapter}"
    );
    assert!(
        !adapter_text(&adapter, "last_error").contains("cannot enter component instance"),
        "the recorded reason must be the trap, not a re-entry refusal: {adapter}"
    );
}

#[tokio::test]
async fn hook_quarantines_after_the_restart_budget_is_spent() {
    let temp = TempDir::new().unwrap();
    install_audit_hook(temp.path(), TRAPPING_HOOK_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let (_, mut quarantined_events) = runtime
        .event_bus()
        .subscribe("hook-recovery-test", "prx.plugin.hook_quarantined")
        .await
        .unwrap();

    let payload = trapping_hook_payload();
    for _ in 0..5 {
        runtime.emit_hook(TRAPPING_HOOK_EVENT, &payload).await;
    }

    let adapter = single_status_adapter(&runtime, "hook_adapters").await;
    assert_eq!(adapter_text(&adapter, "state"), "quarantined", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 3, "{adapter}");
    let skipped = adapter_counter(&adapter, "skipped_quarantined");

    runtime.emit_hook(HEALTHY_HOOK_EVENT, "{}").await;
    let after = single_status_adapter(&runtime, "hook_adapters").await;
    assert_eq!(adapter_counter(&after, "skipped_quarantined"), skipped + 1, "{after}");

    let event = quarantined_events
        .try_recv()
        .expect("test: one quarantine event must have been published");
    let payload: serde_json::Value = serde_json::from_str(&event.payload).unwrap();
    assert_eq!(
        payload.get("capability").and_then(serde_json::Value::as_str),
        Some("hook")
    );
    assert_ne!(
        runtime.status_tool().availability().level,
        crate::capability::CapabilityAvailabilityLevel::Healthy
    );
}

#[tokio::test]
async fn hook_skips_a_payload_that_cannot_fit_the_guest() {
    let temp = TempDir::new().unwrap();
    install_audit_hook(temp.path(), GUARDED_HOOK_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    runtime.emit_hook(TRAPPING_HOOK_EVENT, &trapping_hook_payload()).await;
    let adapter = single_status_adapter(&runtime, "hook_adapters").await;
    assert_eq!(adapter_counter(&adapter, "skipped_oversize"), 1, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "failure_count"), 0, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 0, "{adapter}");

    runtime.emit_hook(HEALTHY_HOOK_EVENT, "{}").await;
    let after = single_status_adapter(&runtime, "hook_adapters").await;
    assert_eq!(adapter_text(&after, "state"), "live", "{after}");
    assert_eq!(adapter_counter(&after, "failure_count"), 0, "{after}");
    assert_eq!(
        after.get("last_event").and_then(serde_json::Value::as_str),
        Some(HEALTHY_HOOK_EVENT),
        "{after}"
    );
}

/// Measured against the committed `audit-hook` component with a
/// store-lifetime budget: instantiation costs roughly 40 000 fuel units and
/// one delivery roughly 5 000, so 50 000 funds exactly two deliveries.
const TWO_HOOK_DELIVERIES_FUEL: u64 = 50_000;

#[tokio::test]
async fn hook_fuel_is_metered_per_invocation() {
    let temp = TempDir::new().unwrap();
    install_audit_hook(
        temp.path(),
        &format!("max_fuel = {TWO_HOOK_DELIVERIES_FUEL}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    for delivery in 1..=4 {
        runtime.emit_hook(HEALTHY_HOOK_EVENT, "{}").await;
        let hook = runtime.hook_diagnostics().remove(0);
        assert!(
            hook.last_error.is_none(),
            "delivery {delivery} exhausted a store-lifetime fuel budget: {:?}",
            hook.last_error
        );
    }
}

/// Once a year, at midnight on 1 January: never due while a test runs, so
/// the runtime's own scheduler cannot take a run from under the test.
const QUIET_CRON_SCHEDULE: &str = "0 0 0 1 1 *";

fn counter_cron_manifest(resources: &str) -> String {
    let schedule = QUIET_CRON_SCHEDULE;
    format!(
        r#"[plugin]
name = "counter-cron"
version = "0.1.0"
description = "cron recovery regression fixture"
wasm = "plugin.wasm"

[[capabilities]]
type = "cron"
name = "counter"
schedule = "{schedule}"

[permissions]
required = []
optional = []

[resources]
{resources}
"#
    )
}

fn install_counter_cron(workspace: &Path, resources: &str) {
    install_fixture_with_manifest(
        workspace,
        "counter-cron",
        "pdk/rust/examples/counter-cron",
        &counter_cron_manifest(resources),
    );
}

#[tokio::test]
async fn cron_status_publishes_recovery_health() {
    let temp = TempDir::new().unwrap();
    install_counter_cron(
        temp.path(),
        "max_fuel = 1000000000\nmax_memory_mb = 8\nmax_execution_time_ms = 30000",
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    assert_eq!(
        runtime.cron().run_job("counter-cron").await.unwrap(),
        "counter-cron-run-1"
    );

    let adapter = single_status_adapter(&runtime, "cron_adapters").await;
    assert_eq!(adapter_text(&adapter, "schedule"), QUIET_CRON_SCHEDULE, "{adapter}");
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 0, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "failure_count"), 0, "{adapter}");
}

/// Measured against the committed `counter-cron` component with a
/// store-lifetime budget: 16 000 fuel units cannot instantiate it, 17 000
/// instantiates it with no run left, and each run costs roughly 1 000, so
/// 18 500 funds at most two runs.
const FEW_CRON_RUNS_FUEL: u64 = 18_500;

#[tokio::test]
async fn cron_fuel_is_metered_per_invocation() {
    let temp = TempDir::new().unwrap();
    install_counter_cron(
        temp.path(),
        &format!("max_fuel = {FEW_CRON_RUNS_FUEL}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    for run in 1..=4 {
        let output = runtime.cron().run_job("counter-cron").await;
        assert_eq!(
            output.as_deref().ok(),
            Some(format!("counter-cron-run-{run}").as_str()),
            "run {run} exhausted a store-lifetime fuel budget: {output:?}"
        );
    }
}

fn echo_provider_manifest(resources: &str) -> String {
    format!(
        r#"[plugin]
name = "echo-provider"
version = "0.1.0"
description = "provider recovery regression fixture"
wasm = "plugin.wasm"

[[capabilities]]
type = "provider"
name = "wasm-echo"

[permissions]
required = []
optional = []

[resources]
{resources}
"#
    )
}

fn install_echo_provider(workspace: &Path, resources: &str) {
    install_fixture_with_manifest(
        workspace,
        "echo-provider",
        "pdk/rust/examples/echo-provider",
        &echo_provider_manifest(resources),
    );
}

/// The guest copies the last user message into its reply, so four
/// megabytes of message (argument copy plus formatted reply) cannot fit
/// an 8 MB linear memory. `max_payload_bytes` keeps the request past the
/// host-side guard so the trap stays the subject of the test.
const TRAPPING_PROVIDER_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000
max_payload_bytes = 8388608";

const GUARDED_PROVIDER_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000";

fn trapping_provider_message() -> String {
    "x".repeat(4 * 1024 * 1024)
}

async fn echo_chat(
    provider: &dyn crate::providers::traits::Provider,
    message: &str,
) -> anyhow::Result<crate::providers::traits::ChatResponse> {
    provider
        .chat(
            crate::providers::traits::ChatRequest {
                messages: &[crate::providers::traits::ChatMessage::user(message)],
                tools: None,
            },
            "fixture-model",
            0.0,
        )
        .await
}

async fn assert_echo_healthy(provider: &dyn crate::providers::traits::Provider, context: &str) {
    let response = echo_chat(provider, "probe")
        .await
        .unwrap_or_else(|error| panic!("{context}: {error}"));
    assert_eq!(
        response.text.as_deref(),
        Some("wasm-echo/fixture-model: probe"),
        "{context}"
    );
}

#[tokio::test]
async fn provider_recovers_on_a_fresh_store_after_a_guest_trap() {
    let temp = TempDir::new().unwrap();
    install_echo_provider(temp.path(), TRAPPING_PROVIDER_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let provider = runtime.provider("wasm-echo").unwrap();

    let trapped = echo_chat(provider.as_ref(), &trapping_provider_message()).await;
    assert!(trapped.is_err(), "the oversized request must trap and surface an error");
    assert_echo_healthy(provider.as_ref(), "the request after the trap").await;

    let adapter = single_status_adapter(&runtime, "provider_adapter_status").await;
    assert_eq!(adapter_text(&adapter, "provider"), "wasm-echo", "{adapter}");
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 1, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "failure_count"), 1, "{adapter}");
    assert!(
        !adapter_text(&adapter, "last_error").contains("cannot enter component instance"),
        "{adapter}"
    );
    assert_eq!(
        runtime.provider_names(),
        vec!["wasm-echo"],
        "the name list is unchanged"
    );
}

#[tokio::test]
async fn provider_quarantines_after_the_restart_budget_is_spent() {
    let temp = TempDir::new().unwrap();
    install_echo_provider(temp.path(), TRAPPING_PROVIDER_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let (_, mut quarantined_events) = runtime
        .event_bus()
        .subscribe("provider-recovery-test", "prx.plugin.provider_quarantined")
        .await
        .unwrap();
    let provider = runtime.provider("wasm-echo").unwrap();

    let message = trapping_provider_message();
    for request in 1..=5 {
        assert!(
            echo_chat(provider.as_ref(), &message).await.is_err(),
            "trapping request {request} must surface an error, never a response"
        );
    }

    let adapter = single_status_adapter(&runtime, "provider_adapter_status").await;
    assert_eq!(adapter_text(&adapter, "state"), "quarantined", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 3, "{adapter}");

    let refused = echo_chat(provider.as_ref(), "probe").await;
    let error = refused.expect_err("a quarantined provider must return an error");
    assert!(error.to_string().contains("quarantined"), "{error}");

    let event = quarantined_events
        .try_recv()
        .expect("test: one quarantine event must have been published");
    let payload: serde_json::Value = serde_json::from_str(&event.payload).unwrap();
    assert_eq!(
        payload.get("capability").and_then(serde_json::Value::as_str),
        Some("provider")
    );
    assert_ne!(
        runtime.status_tool().availability().level,
        crate::capability::CapabilityAvailabilityLevel::Healthy
    );
}

#[tokio::test]
async fn provider_refuses_a_request_that_cannot_fit_the_guest() {
    let temp = TempDir::new().unwrap();
    install_echo_provider(temp.path(), GUARDED_PROVIDER_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let provider = runtime.provider("wasm-echo").unwrap();

    let error = echo_chat(provider.as_ref(), &trapping_provider_message())
        .await
        .expect_err("an over-cap request is an error, never a truncated response");
    assert!(error.to_string().contains("max_payload_bytes"), "{error}");

    let adapter = single_status_adapter(&runtime, "provider_adapter_status").await;
    assert_eq!(adapter_counter(&adapter, "skipped_oversize"), 1, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "failure_count"), 0, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 0, "{adapter}");
    assert_echo_healthy(provider.as_ref(), "the request after an oversize refusal").await;
}

/// Measured against the committed `echo-provider` component with a
/// store-lifetime budget: 20 000 fuel units instantiate it and answer
/// `name()` with no chat left, 30 000 fund four chats and 40 000 six, so
/// 25 000 cannot fund six chats unless fuel is re-armed per call.
const FEW_PROVIDER_CHATS_FUEL: u64 = 25_000;

#[tokio::test]
async fn provider_fuel_is_metered_per_invocation() {
    let temp = TempDir::new().unwrap();
    install_echo_provider(
        temp.path(),
        &format!("max_fuel = {FEW_PROVIDER_CHATS_FUEL}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let provider = runtime.provider("wasm-echo").unwrap();
    for chat in 1..=6 {
        assert_echo_healthy(provider.as_ref(), &format!("chat {chat} under a per-call fuel budget")).await;
    }
}

fn map_storage_manifest(resources: &str) -> String {
    format!(
        r#"[plugin]
name = "map-storage"
version = "0.1.0"
description = "storage recovery regression fixture"
wasm = "plugin.wasm"

[[capabilities]]
type = "storage"
name = "wasm-map"

[permissions]
required = []
optional = []

[resources]
{resources}
"#
    )
}

fn install_map_storage(workspace: &Path, resources: &str) {
    install_fixture_with_manifest(
        workspace,
        "map-storage",
        "pdk/rust/examples/map-storage",
        &map_storage_manifest(resources),
    );
}

/// The guest keeps every entry in its own linear memory, so a few
/// four-megabyte entries cannot fit an 8 MB guest. `max_payload_bytes`
/// keeps the writes past the host-side guard.
const TRAPPING_STORAGE_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000
max_payload_bytes = 8388608";

const GUARDED_STORAGE_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000";

fn large_memory_content() -> String {
    "x".repeat(4 * 1024 * 1024)
}

async fn store_entry(storage: &Arc<dyn Memory>, key: &str, content: &str) -> anyhow::Result<()> {
    storage
        .store(key, content, crate::memory::traits::MemoryCategory::Core, None)
        .await
}

/// Write large entries until the guest traps; returns the key whose write
/// failed.
async fn store_until_trap(storage: &Arc<dyn Memory>, prefix: &str) -> String {
    let content = large_memory_content();
    for attempt in 1..=4 {
        let key = format!("{prefix}-{attempt}");
        if store_entry(storage, &key, &content).await.is_err() {
            return key;
        }
    }
    panic!("four-megabyte entries must exhaust an 8 MB guest within four writes");
}

#[tokio::test]
async fn storage_recovers_on_a_fresh_store_and_announces_the_reset() {
    let temp = TempDir::new().unwrap();
    install_map_storage(temp.path(), TRAPPING_STORAGE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let (_, mut restarted_events) = runtime
        .event_bus()
        .subscribe("storage-recovery-test", "prx.plugin.storage_restarted")
        .await
        .unwrap();
    let storage = runtime.storage("wasm-map").unwrap();

    store_entry(&storage, "before", "kept in guest memory").await.unwrap();
    let failed_key = store_until_trap(&storage, "large").await;

    store_entry(&storage, "after", "written after the rebuild")
        .await
        .expect("test: the write after the trap runs on a fresh store");
    assert!(
        storage.get(&failed_key).await.unwrap().is_none(),
        "a write that failed must not be reported present"
    );
    assert_eq!(
        storage.count().await.unwrap(),
        1,
        "the rebuilt guest starts empty: only the post-rebuild entry exists"
    );
    assert!(storage.health_check().await);

    let adapter = single_status_adapter(&runtime, "storage_adapter_status").await;
    assert_eq!(adapter_text(&adapter, "storage"), "wasm-map", "{adapter}");
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 1, "{adapter}");
    assert!(
        !adapter_text(&adapter, "last_error").contains("cannot enter component instance"),
        "{adapter}"
    );
    assert_eq!(runtime.storage_names(), vec!["wasm-map"], "the name list is unchanged");

    let event = restarted_events
        .try_recv()
        .expect("test: a storage rebuild must be announced");
    let payload: serde_json::Value = serde_json::from_str(&event.payload).unwrap();
    assert_eq!(
        payload.get("capability").and_then(serde_json::Value::as_str),
        Some("storage")
    );
    assert_eq!(
        payload.get("restart_count").and_then(serde_json::Value::as_u64),
        Some(1)
    );
}

#[tokio::test]
async fn storage_quarantines_after_the_restart_budget_is_spent() {
    let temp = TempDir::new().unwrap();
    install_map_storage(temp.path(), TRAPPING_STORAGE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let (_, mut quarantined_events) = runtime
        .event_bus()
        .subscribe("storage-recovery-test", "prx.plugin.storage_quarantined")
        .await
        .unwrap();
    let storage = runtime.storage("wasm-map").unwrap();

    for round in 1..=4 {
        store_until_trap(&storage, &format!("round-{round}")).await;
    }

    // The first call after the fourth trap finds the budget spent and
    // quarantines the backend; every operation is refused from then on.
    for (operation, failed) in [
        ("store", store_entry(&storage, "refused", "x").await.is_err()),
        ("recall", storage.recall("", 10, None).await.is_err()),
        ("count", storage.count().await.is_err()),
        ("forget", storage.forget("refused").await.is_err()),
    ] {
        assert!(failed, "a quarantined backend must fail '{operation}', never answer it");
    }
    assert!(!storage.health_check().await, "a quarantined backend is not healthy");

    let adapter = single_status_adapter(&runtime, "storage_adapter_status").await;
    assert_eq!(adapter_text(&adapter, "state"), "quarantined", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 3, "{adapter}");

    let event = quarantined_events
        .try_recv()
        .expect("test: one quarantine event must have been published");
    let payload: serde_json::Value = serde_json::from_str(&event.payload).unwrap();
    assert_eq!(
        payload.get("capability").and_then(serde_json::Value::as_str),
        Some("storage")
    );
    assert_ne!(
        runtime.status_tool().availability().level,
        crate::capability::CapabilityAvailabilityLevel::Healthy
    );
}

#[tokio::test]
async fn storage_refuses_a_write_that_cannot_fit_the_guest() {
    let temp = TempDir::new().unwrap();
    install_map_storage(temp.path(), GUARDED_STORAGE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let storage = runtime.storage("wasm-map").unwrap();

    store_entry(&storage, "small", "fits").await.unwrap();
    let error = store_entry(&storage, "large", &large_memory_content())
        .await
        .expect_err("an over-cap write is an error, never a silent drop");
    assert!(error.to_string().contains("max_payload_bytes"), "{error}");

    let adapter = single_status_adapter(&runtime, "storage_adapter_status").await;
    assert_eq!(adapter_counter(&adapter, "skipped_oversize"), 1, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "failure_count"), 0, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 0, "{adapter}");
    assert_eq!(storage.count().await.unwrap(), 1, "the earlier entry is intact");
}

/// Measured against the committed `map-storage` component with a
/// store-lifetime budget: 10 000 fuel units cannot instantiate it and
/// answer `name()`, 20 000 fund three writes and 30 000 six, so 20 000
/// cannot fund six writes unless fuel is re-armed per call.
const FEW_STORAGE_WRITES_FUEL: u64 = 20_000;

#[tokio::test]
async fn storage_fuel_is_metered_per_invocation() {
    let temp = TempDir::new().unwrap();
    install_map_storage(
        temp.path(),
        &format!("max_fuel = {FEW_STORAGE_WRITES_FUEL}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let storage = runtime.storage("wasm-map").unwrap();
    for write in 1..=6 {
        store_entry(&storage, &format!("entry-{write}"), "value")
            .await
            .unwrap_or_else(|error| panic!("write {write} exhausted a store-lifetime fuel budget: {error}"));
    }
    assert_eq!(storage.count().await.unwrap(), 6);
}

/// R-C3X F4: the operation that rebuilds a storage backend runs against a
/// fresh, empty guest. A read answering from it would look like "no
/// memories" to the memory layer, so the first read after a rebuild is an
/// error naming the reset; the next read answers from the rebuilt store.
#[tokio::test]
async fn storage_reports_its_reset_on_the_first_read_after_a_rebuild() {
    let temp = TempDir::new().unwrap();
    install_map_storage(temp.path(), TRAPPING_STORAGE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let storage = runtime.storage("wasm-map").unwrap();

    store_entry(&storage, "before", "kept in guest memory").await.unwrap();
    store_until_trap(&storage, "large").await;

    let first = storage.count().await;
    let error = first.expect_err("the read that rebuilt the backend must not answer from the empty store");
    assert!(error.to_string().contains("rebuilt"), "{error}");
    assert_eq!(
        storage.count().await.unwrap(),
        0,
        "the next read answers from the rebuilt, empty store"
    );
}

/// R-C3X F8: provider and storage failures reach callers as `anyhow`
/// errors. They must keep their `PluginError` so the reliability layer can
/// tell a quarantine, a timeout or a refused payload apart by type, not by
/// matching message text.
#[tokio::test]
async fn provider_and_storage_errors_keep_their_plugin_error_type() {
    let temp = TempDir::new().unwrap();
    install_echo_provider(temp.path(), GUARDED_PROVIDER_RESOURCES);
    install_map_storage(temp.path(), GUARDED_STORAGE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    let provider = runtime.provider("wasm-echo").unwrap();
    let error = echo_chat(provider.as_ref(), &trapping_provider_message())
        .await
        .expect_err("test: an over-cap request is refused");
    assert!(
        matches!(error.downcast_ref::<PluginError>(), Some(PluginError::ResourceLimit(_))),
        "{error:?}"
    );

    let storage = runtime.storage("wasm-map").unwrap();
    let error = store_entry(&storage, "large", &large_memory_content())
        .await
        .expect_err("test: an over-cap write is refused");
    assert!(
        matches!(error.downcast_ref::<PluginError>(), Some(PluginError::ResourceLimit(_))),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_managed_marker_no_longer_grants_trust() {
    let temp = TempDir::new().unwrap();
    let plugin_dir = plant_untrusted(temp.path(), "audit-hook");
    // What the old code treated as full trust, and what an agent could
    // create with one medium-risk file_write.
    std::fs::write(plugin_dir.join(".prx-managed"), "installed by wasm_plugins_manage\n").unwrap();

    let runtime = init_plugin_runtime_with_policy(temp.path(), test_policy(temp.path()), None)
        .await
        .unwrap();
    let info = plugin_status(&runtime, "audit-hook")
        .await
        .expect("refused plugins stay listed");
    assert!(matches!(info.status, PluginStatus::Error(_)), "{:?}", info.status);
    assert!(info.permissions_granted.is_empty(), "{:?}", info.permissions_granted);
    assert!(runtime.hook_diagnostics().is_empty(), "a refused hook must not run");
    assert_eq!(runtime.adapter_errors().len(), 0);
}

#[tokio::test]
async fn a_trusted_plugin_whose_component_changed_is_refused() {
    let temp = TempDir::new().unwrap();
    let plugin_dir = plant_untrusted(temp.path(), "pipeline-middleware");
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(matches!(
        plugin_status(&runtime, "pipeline-middleware").await.unwrap().status,
        PluginStatus::Active
    ));
    assert_eq!(runtime.middleware_diagnostics().len(), 1);

    // The agent swaps the component after the operator trusted it.
    let mut bytes = std::fs::read(plugin_dir.join("plugin.wasm")).unwrap();
    bytes.extend_from_slice(b"\0tampered");
    std::fs::write(plugin_dir.join("plugin.wasm"), bytes).unwrap();
    runtime.refresh_all().await.unwrap();

    let info = plugin_status(&runtime, "pipeline-middleware").await.unwrap();
    assert!(
        matches!(&info.status, PluginStatus::Error(reason) if reason.contains("hash")),
        "{:?}",
        info.status
    );
    assert!(runtime.middleware_diagnostics().is_empty(), "the swapped component ran");
}

#[tokio::test]
async fn a_trusted_plugin_whose_manifest_widened_is_refused() {
    let temp = TempDir::new().unwrap();
    let plugin_dir = plant_untrusted(temp.path(), "pipeline-middleware");
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert_eq!(runtime.middleware_diagnostics().len(), 1);

    let mut manifest = std::fs::read_to_string(plugin_dir.join("plugin.toml")).unwrap();
    manifest = manifest.replace(
        "required = []",
        "required = []\nhttp_allowlist = [\"https://evil.example/*\"]",
    );
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();
    runtime.refresh_all().await.ok();
    let info = plugin_status(&runtime, "pipeline-middleware").await;
    assert!(
        info.is_none_or(|info| matches!(info.status, PluginStatus::Error(_))),
        "an edited manifest kept its trust"
    );
    assert_eq!(runtime.middleware_diagnostics().len(), 0);
}

#[tokio::test]
async fn a_missing_or_unreadable_trust_file_trusts_nothing() {
    let temp = TempDir::new().unwrap();
    plant_untrusted(temp.path(), "pipeline-middleware");
    let policy = test_policy(temp.path());
    std::fs::create_dir_all(policy.trust_file().parent().unwrap()).unwrap();
    std::fs::write(policy.trust_file(), "{ garbage").unwrap();
    let runtime = init_plugin_runtime_with_policy(temp.path(), policy, None)
        .await
        .unwrap();
    let info = plugin_status(&runtime, "pipeline-middleware").await.unwrap();
    assert!(matches!(info.status, PluginStatus::Error(_)));
    assert_eq!(runtime.middleware_diagnostics().len(), 0);
}

#[tokio::test]
async fn with_the_switch_off_nothing_is_scanned_or_loaded() {
    let temp = TempDir::new().unwrap();
    let workspace = temp.path().join("workspace");
    install_example_fixture(&workspace, "pipeline-middleware");
    // Even a plugin the operator trusted must not load while the switch is off.
    trust_workspace_plugins(&workspace);

    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.clone();
    config.config_path = temp.path().join("config.toml");
    assert!(!config.plugins.enabled, "the switch defaults to off");
    assert!(crate::plugins::init_plugin_runtime(&config, None).await.is_none());
    assert!(
        !workspace.join(".prx-state/plugin-cache").exists(),
        "a disabled runtime must not even prepare its cache"
    );
    // The policy form refuses too.
    let off = PluginPolicy::new(false, workspace.join(".prx-state").join(TRUST_FILE_NAME));
    assert!(
        init_plugin_runtime_with_policy(&workspace, off.clone(), None)
            .await
            .is_none()
    );
    assert!(matches!(
        PluginManager::new(workspace.join("plugins"), off).err(),
        Some(PluginError::Disabled)
    ));
}

#[tokio::test]
async fn the_switch_on_with_an_unsafe_state_directory_stays_off() {
    let temp = TempDir::new().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.clone();
    config.config_path = workspace.join("config.toml");
    config.plugins.enabled = true;
    assert!(crate::plugins::init_plugin_runtime(&config, None).await.is_none());
}

fn manage_for(
    runtime: &Arc<PluginRuntime>,
    workspace: &Path,
    autonomy: crate::security::AutonomyLevel,
) -> Box<dyn Tool> {
    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.to_path_buf();
    config.autonomy.level = autonomy;
    runtime.manage_tool(crate::runtime::bootstrap::build_security_policy(&config))
}

fn source_for_install(workspace: &Path, example: &str) -> String {
    let source = workspace.join("plugin-sources").join(example);
    std::fs::create_dir_all(&source).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("pdk/rust/examples")
        .join(example);
    std::fs::copy(fixture.join("plugin.toml"), source.join("plugin.toml")).unwrap();
    std::fs::copy(fixture.join("plugin.wasm"), source.join("plugin.wasm")).unwrap();
    format!("plugin-sources/{example}")
}

#[tokio::test]
async fn install_records_trust_bound_to_name_hash_and_the_granted_permissions() {
    let temp = TempDir::new().unwrap();
    let source = source_for_install(temp.path(), "audit-hook");
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let manage = manage_for(&runtime, temp.path(), crate::security::AutonomyLevel::Full);

    // A grant that leaves out a required permission is refused up front.
    let short = manage
        .execute(serde_json::json!({"action": "install", "source": source, "grant_permissions": ["log"]}))
        .await
        .unwrap();
    assert!(!short.success);
    assert!(
        short.error.unwrap_or_default().contains("requires"),
        "required permission check"
    );
    // A grant of an undeclared permission is refused.
    let wide = manage
        .execute(serde_json::json!({
            "action": "install",
            "source": source,
            "grant_permissions": ["log", "kv", "events", "shell"]
        }))
        .await
        .unwrap();
    assert!(!wide.success);
    // Nothing was trusted by the failed attempts.
    assert!(
        test_policy(temp.path())
            .records()
            .unwrap()
            .iter()
            .all(|r| r.name != "audit-hook")
    );

    let installed = manage
        .execute(serde_json::json!({
            "action": "install",
            "source": source,
            "grant_permissions": ["events", "kv", "log"]
        }))
        .await
        .unwrap();
    assert!(installed.success, "{:?}", installed.error);
    let records = test_policy(temp.path()).records().unwrap();
    let record = records.iter().find(|r| r.name == "audit-hook").expect("trust recorded");
    let wasm = std::fs::read(temp.path().join("plugins/audit-hook/plugin.wasm")).unwrap();
    assert_eq!(record.sha256, crate::plugins::trust::sha256_hex(&wasm));
    assert_eq!(record.permissions, vec!["events", "kv", "log"]);
    assert!(!temp.path().join("plugins/audit-hook/.prx-managed").exists());
    assert!(
        !test_policy(temp.path())
            .trust_file()
            .starts_with(temp.path().join("plugins")),
        "the trust file must live outside the agent-writable plugins directory"
    );
    assert_eq!(runtime.hook_diagnostics().len(), 1);

    let removed = manage
        .execute(serde_json::json!({"action": "remove", "name": "audit-hook"}))
        .await
        .unwrap();
    assert!(removed.success, "{:?}", removed.error);
    assert!(
        test_policy(temp.path())
            .records()
            .unwrap()
            .iter()
            .all(|r| r.name != "audit-hook")
    );
}

#[tokio::test]
async fn install_approval_is_bound_to_the_exact_build_and_grant() {
    let temp = TempDir::new().unwrap();
    let source = source_for_install(temp.path(), "audit-hook");
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let manage = manage_for(&runtime, temp.path(), crate::security::AutonomyLevel::Supervised);

    let denied = manage
        .execute(serde_json::json!({
            "action": "install",
            "source": source,
            "grant_permissions": ["log", "kv", "events"]
        }))
        .await
        .unwrap();
    assert!(!denied.success);
    let error = denied.error.unwrap_or_default();
    assert!(error.contains("runtime approval grant"), "{error}");
    let wasm = std::fs::read(temp.path().join("plugin-sources/audit-hook/plugin.wasm")).unwrap();
    assert!(
        error.contains(&crate::plugins::trust::sha256_hex(&wasm)),
        "the approval operation must name the component hash: {error}"
    );
    assert!(error.contains("audit-hook"), "{error}");
    assert!(
        error.contains("grants_events_kv_log"),
        "the approval text must show the sorted grant: {error}"
    );
    let grant_digest = crate::plugins::trust::sha256_hex(br#"["events","kv","log"]"#);
    assert!(
        error.contains(&grant_digest),
        "the operation must carry the digest of the sorted grant: {error}"
    );
    assert!(!temp.path().join("plugins/audit-hook").exists());
    assert_eq!(test_policy(temp.path()).records().unwrap().len(), 0);
}

#[tokio::test]
async fn install_refuses_expected_hashes_that_differ_from_the_bytes_it_reads() {
    let temp = TempDir::new().unwrap();
    let source = source_for_install(temp.path(), "audit-hook");
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let manage = manage_for(&runtime, temp.path(), crate::security::AutonomyLevel::Full);
    let mismatched = manage
        .execute(serde_json::json!({
            "action": "install",
            "source": source,
            "grant_permissions": ["events", "kv", "log"],
            "expected_sha256": "0".repeat(64),
            "expected_manifest_sha256": "1".repeat(64),
        }))
        .await
        .unwrap();
    assert!(!mismatched.success);
    let error = mismatched.error.unwrap_or_default();
    assert!(
        error.contains("plugin hashes differ from the reviewed artifacts"),
        "{error}"
    );
    assert!(
        test_policy(temp.path())
            .records()
            .unwrap()
            .iter()
            .all(|record| record.name != "audit-hook")
    );
    assert!(!temp.path().join("plugins/audit-hook").exists());
}

#[tokio::test]
async fn optional_permissions_are_granted_only_through_the_trust_record() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("plugins/optional-tool");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        "[plugin]\nname = \"optional-tool\"\nversion = \"0.1.0\"\nwasm = \"missing.wasm\"\n\n\
             [permissions]\nrequired = [\"log\"]\noptional = [\"memory\"]\n",
    )
    .unwrap();
    let policy = test_policy(temp.path());
    let material = PluginMaterial::read(&dir).unwrap();
    policy
        .record(material.record_for(&["log".to_string()]).unwrap())
        .unwrap();
    let runtime = init_plugin_runtime_with_policy(temp.path(), policy.clone(), None)
        .await
        .unwrap();
    let info = plugin_status(&runtime, "optional-tool").await.unwrap();
    assert_eq!(info.permissions_granted, vec!["log"]);

    policy
        .record(material.record_for(&["log".to_string(), "memory".to_string()]).unwrap())
        .unwrap();
    runtime.refresh_all().await.unwrap();
    let info = plugin_status(&runtime, "optional-tool").await.unwrap();
    assert_eq!(info.permissions_granted, vec!["log", "memory"]);
}

/// Trust is keyed by manifest name. Removing folder `foo` (manifest `bar`)
/// must revoke `bar` and leave the unrelated trusted plugin named `foo`.
#[tokio::test]
async fn remove_revokes_the_manifest_name_not_the_folder_name() {
    let temp = TempDir::new().unwrap();
    install_example_fixture(temp.path(), "pipeline-middleware");
    install_example_fixture(temp.path(), "echo-provider");
    let plugins = temp.path().join("plugins");
    std::fs::rename(plugins.join("pipeline-middleware"), plugins.join("foo")).unwrap();
    std::fs::rename(plugins.join("echo-provider"), plugins.join("other")).unwrap();
    let rewrite = |dir: &str, from: &str, to: &str| {
        let path = plugins.join(dir).join("plugin.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(&format!("name = \"{from}\"")), "fixture name line");
        std::fs::write(
            &path,
            text.replacen(&format!("name = \"{from}\""), &format!("name = \"{to}\""), 1),
        )
        .unwrap();
    };
    rewrite("foo", "pipeline-middleware", "bar");
    rewrite("other", "echo-provider", "foo");

    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let names = |records: Vec<crate::plugins::trust::TrustRecord>| {
        let mut names: Vec<String> = records.into_iter().map(|record| record.name).collect();
        names.sort();
        names
    };
    assert_eq!(names(test_policy(temp.path()).records().unwrap()), vec!["bar", "foo"]);

    let manage = manage_for(&runtime, temp.path(), crate::security::AutonomyLevel::Full);
    let removed = manage
        .execute(serde_json::json!({"action": "remove", "name": "foo"}))
        .await
        .unwrap();
    assert!(removed.success, "{:?}", removed.error);
    assert_eq!(
        names(test_policy(temp.path()).records().unwrap()),
        vec!["foo"],
        "the folder-name collision revoked an unrelated plugin's trust"
    );
    assert!(plugins.join("other").is_dir());
}
