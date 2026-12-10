use super::*;
use crate::plugins::trust::TRUST_FILE_NAME;
use tempfile::TempDir;

/// Runtime over a workspace whose current plugins the operator trusted.
async fn init_plugin_runtime(workspace: &Path, memory: Option<Arc<dyn Memory>>) -> Option<Arc<PluginRuntime>> {
    init_test_plugin_runtime(workspace, memory).await
}

/// `wasm_plugins_manage` dispatches on `action` like `cron` and `xin`, so it
/// owes the same contract: every parameter an action cannot be called
/// without has to name that action, and no parameter may ship undescribed.
#[test]
fn manage_schema_names_every_action_in_the_parameters_it_requires() {
    crate::tools::schema::action_contract::assert_action_tool_contract(
        "wasm_plugins_manage",
        PLUGIN_MANAGE_DESCRIPTION,
        plugin_manage_execution_schema(),
    );
}

fn write_manifest(dir: &Path, version: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        format!(
            r#"[plugin]
name = "atomic-test"
version = "{version}"
description = "atomic reload test"
wasm = "missing.wasm"

[permissions]
required = []
optional = []
"#
        ),
    )
    .unwrap();
}

fn install_example_fixture(workspace: &Path, example: &str) {
    let plugin_dir = workspace.join("plugins").join(example);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("pdk/rust/examples")
        .join(example);
    std::fs::copy(fixture.join("plugin.toml"), plugin_dir.join("plugin.toml")).unwrap();
    std::fs::copy(fixture.join("plugin.wasm"), plugin_dir.join("plugin.wasm")).unwrap();
}

#[tokio::test]
async fn wasm_channel_polls_filters_recovers_and_follows_generation_reload() {
    use crate::channels::traits::SendMessage;
    let temp = TempDir::new().unwrap();
    install_example_fixture(temp.path(), "echo-channel");
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let proxy = runtime.channels().pop().unwrap();
    assert_eq!(proxy.name(), "wasm:echo-channel");
    let adapter = runtime.generation.load().channels.get(proxy.name()).unwrap().clone();
    let messages = adapter.poll().await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages.first().unwrap().sender, "prx_user");
    assert_eq!(messages.first().unwrap().channel, "wasm:echo-channel");
    assert!(adapter.poll().await.unwrap().is_empty());
    proxy.send(&SendMessage::new("normal", "prx_chat")).await.unwrap();
    assert!(
        proxy
            .send(&SendMessage::new("PRX_TRAP_PROBE", "prx_chat"))
            .await
            .is_err()
    );
    proxy.send(&SendMessage::new("recovered", "prx_chat")).await.unwrap();
    assert!(proxy.health_check().await);
    let path = temp.path().join("plugins/echo-channel/plugin.toml");
    let manifest = std::fs::read_to_string(&path)
        .unwrap()
        .replace("allowed_users = \"prx_user\"", "allowed_users = \"prx_other\"");
    std::fs::write(path, manifest).unwrap();
    trust_workspace_plugins(temp.path());
    runtime.reload_plugin("echo-channel").await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let listener = tokio::spawn(async move { proxy.listen(tx).await });
    let message = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(message.sender, "prx_other");
    drop(rx);
    tokio::time::timeout(std::time::Duration::from_secs(5), listener)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(runtime.channel_diagnostics().len(), 1);
}

#[tokio::test]
async fn workspace_has_one_process_runtime_owner() {
    let temp = TempDir::new().unwrap();
    let first = init_plugin_runtime(temp.path(), None).await.unwrap();
    let second = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(Arc::ptr_eq(&first.event_bus(), &second.event_bus()));
}

#[tokio::test]
async fn reload_swaps_complete_generation_and_failed_candidate_preserves_old() {
    let temp = TempDir::new().unwrap();
    let plugin_dir = temp.path().join("plugins/atomic-test");
    write_manifest(&plugin_dir, "1.0.0");
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert_eq!(runtime.generation_id(), 1);

    write_manifest(&plugin_dir, "2.0.0");
    assert_eq!(runtime.reload_plugin("atomic-test").await.unwrap(), 2);
    let plugins = runtime.list_plugins().await;
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins.first().unwrap().version, "2.0.0");

    std::fs::write(plugin_dir.join("plugin.toml"), "invalid = [").unwrap();
    assert!(runtime.reload_plugin("atomic-test").await.is_err());
    assert_eq!(runtime.generation_id(), 2);
    assert_eq!(runtime.list_plugins().await.first().unwrap().version, "2.0.0");
}

#[tokio::test]
async fn agent_control_tools_expose_generation_and_root_call_fallback() {
    let temp = TempDir::new().unwrap();
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let router = runtime.tool_router();
    let status = runtime.status_tool();

    assert_eq!(router.name(), "wasm_plugin_call");
    assert_eq!(
        router.specs().first().map(|spec| spec.name.as_str()),
        Some("wasm_plugin_call")
    );
    assert!(router.supports_name("wasm_plugin_call"));
    assert!(
        router.parameters_schema().pointer("/properties/tool/enum").is_none(),
        "an empty plugin generation must not publish an invalid empty enum"
    );

    let result = status.execute(serde_json::json!({})).await.unwrap();
    assert!(result.success);
    assert!(result.output.contains("\"generation\": 1"));
}

#[tokio::test]
async fn manage_schema_declares_action_specific_required_fields() {
    let temp = TempDir::new().unwrap();
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let config = crate::config::Config {
        workspace_dir: temp.path().to_path_buf(),
        ..crate::config::Config::default()
    };
    let manage = runtime.manage_tool(crate::runtime::bootstrap::build_security_policy(&config));
    crate::tools::schema::assert_flat_execution_contract(manage.as_ref(), plugin_manage_execution_schema()).await;
    let schema = plugin_manage_execution_schema();
    let conditions = schema
        .get("allOf")
        .and_then(serde_json::Value::as_array)
        .expect("manage schema should publish action-specific requirements");

    assert!(conditions.iter().any(|condition| {
        condition.pointer("/if/properties/action/const") == Some(&serde_json::json!("storage_forget"))
            && condition.pointer("/then/required") == Some(&serde_json::json!(["key"]))
    }));
    assert!(conditions.iter().any(|condition| {
        condition
            .pointer("/if/properties/action/enum")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|actions| actions.contains(&serde_json::json!("storage_forget")))
            && condition.pointer("/then/required") == Some(&serde_json::json!(["name"]))
    }));

    let message_items = schema
        .pointer("/properties/messages/items")
        .and_then(serde_json::Value::as_object)
        .expect("messages items should be an object schema");
    let message_properties = message_items
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .expect("messages items should define its required properties");
    for required in ["role", "content"] {
        assert!(
            message_properties.contains_key(required),
            "required message property '{required}' must be defined"
        );
    }
    assert_eq!(
        message_properties.get("role").and_then(|value| value.get("type")),
        Some(&serde_json::json!("string"))
    );
    assert_eq!(
        message_properties.get("content").and_then(|value| value.get("type")),
        Some(&serde_json::json!("string"))
    );
}

#[tokio::test]
async fn plugin_instantiation_arms_epoch_deadline_after_engine_has_advanced() {
    let temp = TempDir::new().unwrap();
    install_example_fixture(temp.path(), "pipeline-middleware");

    // A Store created with epoch interruption starts with deadline zero.
    // Advancing the shared engine makes a missing pre-instantiation deadline
    // fail deterministically with `wasm trap: interrupt`.
    crate::plugins::shared_wasm_engine()
        .expect("test: shared wasm engine")
        .increment_epoch();

    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let output = runtime
        .middleware()
        .process(
            super::super::capabilities::middleware::MiddlewareStage::Outbound,
            r#"{"text":"epoch-ready"}"#,
        )
        .await;
    assert!(output.contains("[wasm-middleware] epoch-ready"), "{output}");
}

#[tokio::test]
async fn manage_tool_runs_install_call_disable_enable_remove_lifecycle() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("plugin-sources/voice-talk-realtime");
    std::fs::create_dir_all(&source).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/voice-talk-realtime");
    std::fs::copy(fixture.join("plugin.toml"), source.join("plugin.toml")).unwrap();
    std::fs::copy(fixture.join("plugin.wasm"), source.join("plugin.wasm")).unwrap();

    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let mut config = crate::config::Config::default();
    config.workspace_dir = temp.path().to_path_buf();
    let manage = runtime.manage_tool(crate::runtime::bootstrap::build_security_policy(&config));

    let installed = manage
        .execute(serde_json::json!({
            "action": "install",
            "source": "plugin-sources/voice-talk-realtime",
            "grant_permissions": ["log", "config", "kv"]
        }))
        .await
        .unwrap();
    assert!(installed.success, "install failed: {:?}", installed.error);
    assert!(
        runtime
            .list_plugins()
            .await
            .iter()
            .any(|plugin| plugin.name == "voice-talk-realtime")
    );

    let called = runtime
        .tool_router()
        .execute_named("voice_session", serde_json::json!({"provider": "openai"}))
        .await
        .unwrap();
    assert!(called.success, "WASM call failed: {:?}", called.error);
    assert!(called.output.contains("wss://api.openai.com"));

    let disabled = manage
        .execute(serde_json::json!({"action": "disable", "name": "voice-talk-realtime"}))
        .await
        .unwrap();
    assert!(disabled.success, "disable failed: {:?}", disabled.error);
    assert!(runtime.list_plugins().await.is_empty());

    let enabled = manage
        .execute(serde_json::json!({"action": "enable", "name": "voice-talk-realtime"}))
        .await
        .unwrap();
    assert!(enabled.success, "enable failed: {:?}", enabled.error);
    assert_eq!(runtime.list_plugins().await.len(), 1);

    let removed = manage
        .execute(serde_json::json!({"action": "remove", "name": "voice-talk-realtime"}))
        .await
        .unwrap();
    assert!(removed.success, "remove failed: {:?}", removed.error);
    assert!(runtime.list_plugins().await.is_empty());
    assert!(temp.path().join(".plugins-trash").is_dir());
}

#[tokio::test]
async fn documented_audit_hook_instantiates_and_records_real_delivery() {
    let temp = TempDir::new().unwrap();
    let plugin_dir = temp.path().join("plugins/audit-hook");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("pdk/rust/examples/audit-hook");
    std::fs::copy(fixture.join("plugin.toml"), plugin_dir.join("plugin.toml")).unwrap();
    std::fs::copy(fixture.join("plugin.wasm"), plugin_dir.join("plugin.wasm")).unwrap();

    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let before = runtime.hook_diagnostics();
    assert_eq!(before.len(), 1);
    assert_eq!(before.first().unwrap().invocation_count, 0);

    runtime
        .emit_hook("prx.lifecycle.turn_complete", r#"{"source":"regression-test"}"#)
        .await;

    let after = runtime.hook_diagnostics();
    let hook = after.first().unwrap();
    assert_eq!(hook.invocation_count, 1);
    assert_eq!(hook.last_event.as_deref(), Some("prx.lifecycle.turn_complete"));
    assert!(hook.last_error.is_none(), "{:?}", hook.last_error);
}

#[tokio::test]
async fn every_wasm_capability_executes_through_the_live_generation() {
    let temp = TempDir::new().unwrap();
    for example in ["pipeline-middleware", "counter-cron", "echo-provider", "map-storage"] {
        install_example_fixture(temp.path(), example);
    }

    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    assert_eq!(runtime.middleware_diagnostics().len(), 1);
    assert_eq!(runtime.cron_diagnostics().len(), 1);
    assert_eq!(runtime.provider_names(), vec!["wasm-echo"]);
    assert_eq!(runtime.storage_names(), vec!["wasm-map"]);

    let middleware_output = runtime
        .middleware()
        .process(
            super::super::capabilities::middleware::MiddlewareStage::Outbound,
            r#"{"text":"hello"}"#,
        )
        .await;
    let middleware_output: serde_json::Value = serde_json::from_str(&middleware_output).unwrap();
    assert_eq!(
        middleware_output.get("text").and_then(serde_json::Value::as_str),
        Some("[wasm-middleware] hello")
    );
    assert_eq!(
        middleware_output
            .pointer("/middleware_probe/stage")
            .and_then(serde_json::Value::as_str),
        Some("outbound")
    );

    // The committed fixture is scheduled every 30 s and is due at start-up,
    // so the runtime's own scheduler may run it between these manual runs
    // (every run is its own task and yields); the counter still has to
    // advance strictly from one manual run to the next.
    let run_number = |output: String| -> u64 {
        output
            .strip_prefix("counter-cron-run-")
            .and_then(|number| number.parse().ok())
            .unwrap_or_else(|| panic!("unexpected cron output: {output}"))
    };
    let first = run_number(runtime.cron().run_job("counter-cron").await.unwrap());
    let second = run_number(runtime.cron().run_job("counter-cron").await.unwrap());
    assert!(second > first, "run {second} must follow run {first}");

    let provider = runtime.provider("wasm-echo").unwrap();
    let response = provider
        .chat(
            crate::providers::traits::ChatRequest {
                messages: &[crate::providers::traits::ChatMessage::user("provider probe")],
                tools: None,
            },
            "fixture-model",
            0.0,
        )
        .await
        .unwrap();
    assert_eq!(
        response.text.as_deref(),
        Some("wasm-echo/fixture-model: provider probe")
    );
    assert!(crate::providers::create_provider("wasm:wasm-echo", None).is_ok());

    let storage = runtime.storage("wasm-map").unwrap();
    storage
        .store(
            "fixture-key",
            "fixture-content",
            crate::memory::traits::MemoryCategory::Core,
            Some("fixture-session"),
        )
        .await
        .unwrap();
    assert!(storage.health_check().await);
    assert_eq!(storage.count().await.unwrap(), 1);
    let recalled = storage.recall("fixture", 10, Some("fixture-session")).await.unwrap();
    assert_eq!(recalled.len(), 1);
    assert_eq!(recalled.first().map(|entry| entry.key.as_str()), Some("fixture-key"));
    assert!(storage.forget("fixture-key").await.unwrap());
    assert_eq!(storage.count().await.unwrap(), 0);

    runtime.refresh_all().await.unwrap();
    let refreshed = provider
        .simple_chat("after refresh", "fixture-model", 0.0)
        .await
        .unwrap();
    assert_eq!(refreshed, "wasm-echo/fixture-model: after refresh");
    assert!(
        storage.health_check().await,
        "storage proxy must resolve the refreshed generation"
    );
}

#[tokio::test]
async fn mixed_capability_stress_executes_one_thousand_component_calls() {
    let temp = TempDir::new().unwrap();
    for example in ["pipeline-middleware", "counter-cron", "echo-provider", "map-storage"] {
        install_example_fixture(temp.path(), example);
    }
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    let provider = runtime.provider("wasm-echo").unwrap();
    let storage = runtime.storage("wasm-map").unwrap();

    let mut calls = 0usize;
    for index in 0..200usize {
        let middleware_output = runtime
            .middleware()
            .process(
                super::super::capabilities::middleware::MiddlewareStage::LlmRequest,
                &serde_json::json!({"index": index}).to_string(),
            )
            .await;
        assert!(middleware_output.contains("middleware_probe"));
        calls += 1;

        let cron_output = runtime.cron().run_job("counter-cron").await.unwrap();
        assert!(cron_output.starts_with("counter-cron-run-"));
        calls += 1;

        let response = provider
            .simple_chat(&format!("probe-{index}"), "stress-model", 0.0)
            .await
            .unwrap();
        assert!(response.ends_with(&format!("probe-{index}")));
        calls += 1;

        let key = format!("stress-{index}");
        storage
            .store(
                &key,
                "stress-content",
                crate::memory::traits::MemoryCategory::Custom("stress".to_string()),
                None,
            )
            .await
            .unwrap();
        calls += 1;

        let recalled = storage.recall(&key, 1, None).await.unwrap();
        assert_eq!(recalled.first().map(|entry| entry.key.as_str()), Some(key.as_str()));
        calls += 1;
    }

    assert_eq!(calls, 1_000);
    assert_eq!(storage.count().await.unwrap(), 200);
}

/// The committed `pipeline-middleware` component is reused verbatim; only
/// its `[resources]` table changes, so no WASM guest has to be rebuilt to
/// drive a store-poisoning trap.
const MIDDLEWARE_RECOVERY_STAGE: super::super::capabilities::middleware::MiddlewareStage =
    super::super::capabilities::middleware::MiddlewareStage::Outbound;

/// Keeps the fixture healthy for ordinary envelopes while leaving one
/// deterministic trap reachable: the guest DOM-parses the whole envelope, so
/// a multi-megabyte envelope cannot fit an 8 MB linear memory and
/// `trap_on_grow_failure` turns the failed `memory.grow` into a trap.
/// `max_payload_bytes` is the largest value `validate()` accepts for an 8 MB
/// guest, which keeps this trap reachable past the host-side oversize guard
/// so the trap, not the guard, stays the subject of these tests.
const TRAPPING_MIDDLEWARE_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000
max_payload_bytes = 8388608";

/// Same guest memory and timeout, host-side oversize guard left at its
/// derived default (`max_memory_mb` / 8 = 1 MiB here).
const GUARDED_MIDDLEWARE_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000";

/// Fuel the `middleware_fuel_is_metered_per_invocation` test grants: the
/// measured cost of instantiating the fixture and serving one call, plus
/// half again. Fuel cost differs per platform and wasmtime version
/// (instantiation is tens of thousands of units on one target and nearly
/// free on another), so no figure is hard-coded; see
/// `measure_one_call_fuel`.
fn funded_middleware_fuel(measured_one_call_fuel: u64) -> u64 {
    measured_one_call_fuel.saturating_add(measured_one_call_fuel / 2)
}

/// Outcome of loading the middleware fixture under `max_fuel` and sending
/// it one envelope.
#[derive(Debug, PartialEq, Eq)]
enum FuelProbe {
    /// The adapter loaded and the call returned the transformed text.
    Funded,
    /// The adapter never loaded because the budget ran out.
    StarvedAtLoad,
    /// The adapter loaded but the call did not return the transformed text.
    StarvedAtCall,
}

async fn probe_middleware_fuel(max_fuel: u64) -> FuelProbe {
    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(
        temp.path(),
        &format!("max_fuel = {max_fuel}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    if !runtime.adapter_errors().is_empty() {
        assert!(
            runtime
                .adapter_errors()
                .iter()
                .any(|error| error.contains("all fuel consumed")),
            "the adapter must be missing because the budget ran out, not for another reason \
                 (max_fuel {max_fuel}): {:?}",
            runtime.adapter_errors()
        );
        return FuelProbe::StarvedAtLoad;
    }
    let output = runtime
        .middleware()
        .process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#)
        .await;
    if transformed_middleware_text(&output).as_deref() == Some("[wasm-middleware] hello") {
        FuelProbe::Funded
    } else {
        FuelProbe::StarvedAtCall
    }
}

/// Measures, on the current platform and engine, the smallest `max_fuel`
/// that instantiates the fixture and serves one `process` call, as the
/// boundary between a starved and a funded probe. Returns
/// `(largest_starved, smallest_funded)`, at most `PRECISION` apart. Fuel
/// cost is deterministic for a given engine and guest, so the probe is
/// monotonic and the search needs no retries.
async fn measure_one_call_fuel() -> (u64, u64) {
    const PRECISION: u64 = 64;
    const CEILING: u64 = 1_000_000_000;
    let mut starved = 0u64;
    let mut funded = 1_024u64;
    while probe_middleware_fuel(funded).await != FuelProbe::Funded {
        assert!(
            funded < CEILING,
            "one middleware call is not funded even by {CEILING} fuel"
        );
        starved = funded;
        funded = funded.saturating_mul(2);
    }
    while funded - starved > PRECISION {
        let middle = starved + (funded - starved) / 2;
        if probe_middleware_fuel(middle).await == FuelProbe::Funded {
            funded = middle;
        } else {
            starved = middle;
        }
    }
    (starved, funded)
}

/// The per-invocation fuel limit is real and discriminating, on every
/// platform. Fuel costs differ per target and wasmtime version, so the
/// oracle is measured here rather than hard-coded:
///
/// 1. `measure_one_call_fuel` finds the boundary between a budget that
///    cannot instantiate the fixture and serve one call and a budget that
///    can.
/// 2. A budget just below the boundary must fail, either because the
///    adapter runs out of fuel while loading (`all fuel consumed`) or, when
///    instantiation is nearly free, because the call itself runs out. In
///    both cases the call must not return the transformed text.
/// 3. A budget half again above the boundary must serve several calls in
///    a row; each call that succeeds after the first proves fuel is reset
///    per invocation, since the sum of the calls exceeds that budget.
///
/// The old oracle asserted that instantiation alone costs over 48 000
/// fuel, which holds on aarch64 but not on x86_64.
#[tokio::test]
async fn the_per_invocation_fuel_bound_stays_discriminating() {
    let (starved_fuel, funded_fuel) = measure_one_call_fuel().await;
    assert!(starved_fuel > 0, "a zero-fuel budget must not fund a call");

    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(
        temp.path(),
        &format!("max_fuel = {starved_fuel}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let starved = init_plugin_runtime(temp.path(), None).await.unwrap();
    if starved.adapter_errors().is_empty() {
        let output = starved
            .middleware()
            .process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#)
            .await;
        assert_ne!(
            transformed_middleware_text(&output).as_deref(),
            Some("[wasm-middleware] hello"),
            "a budget below the measured boundary ({starved_fuel}..{funded_fuel}) must not fund a call: {output}"
        );
    } else {
        assert!(
            starved.middleware_diagnostics().is_empty(),
            "a starved load must publish no middleware: {:?}",
            starved.middleware_diagnostics()
        );
        assert!(
            starved
                .adapter_errors()
                .iter()
                .any(|error| error.contains("all fuel consumed")),
            "the adapter must be missing because the budget ran out, not for another reason: {:?}",
            starved.adapter_errors()
        );
    }

    let budget = funded_middleware_fuel(funded_fuel);
    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(
        temp.path(),
        &format!("max_fuel = {budget}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    for call in 1..=8 {
        let output = runtime
            .middleware()
            .process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#)
            .await;
        assert_eq!(
            transformed_middleware_text(&output).as_deref(),
            Some("[wasm-middleware] hello"),
            "call {call} under {budget} fuel (boundary {funded_fuel}) must succeed: {output}"
        );
    }
}

fn install_middleware_fixture_with_resources(workspace: &Path, resources: &str) {
    let plugin_dir = workspace.join("plugins").join("pipeline-middleware");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("pdk/rust/examples/pipeline-middleware");
    std::fs::copy(fixture.join("plugin.wasm"), plugin_dir.join("plugin.wasm")).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        format!(
            r#"[plugin]
name = "pipeline-middleware"
version = "0.1.0"
description = "middleware recovery regression fixture"
wasm = "plugin.wasm"

[[capabilities]]
type = "middleware"
name = "pipeline-marker"
priority = 10

[permissions]
required = []
optional = []

[resources]
{resources}
"#
        ),
    )
    .unwrap();
}

/// Four megabytes of envelope: three live copies inside the guest (argument,
/// parsed value, serialized result) cannot fit an 8 MB linear memory.
fn oversized_middleware_envelope() -> String {
    serde_json::json!({"text": "hello", "filler": "x".repeat(4 * 1024 * 1024)}).to_string()
}

fn middleware_adapter_status(runtime: &PluginRuntime) -> serde_json::Value {
    let mut adapters = runtime.middleware_diagnostics();
    assert_eq!(adapters.len(), 1, "{adapters:?}");
    adapters.remove(0)
}

fn adapter_counter(adapter: &serde_json::Value, field: &str) -> u64 {
    adapter
        .get(field)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(|| panic!("adapter status must publish '{field}': {adapter}"))
}

fn adapter_text(adapter: &serde_json::Value, field: &str) -> String {
    adapter
        .get(field)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("adapter status must publish '{field}': {adapter}"))
        .to_string()
}

fn transformed_middleware_text(output: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(output)
        .ok()?
        .get("text")
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string)
}

#[tokio::test]
async fn middleware_recovers_on_a_fresh_store_after_a_guest_trap() {
    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(temp.path(), TRAPPING_MIDDLEWARE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    let trapping = oversized_middleware_envelope();
    let trapped = runtime.middleware().process(MIDDLEWARE_RECOVERY_STAGE, &trapping).await;
    assert!(
        !trapped.contains("middleware_probe"),
        "the oversized envelope must trap the guest"
    );

    let recovered = runtime
        .middleware()
        .process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#)
        .await;
    assert_eq!(
        transformed_middleware_text(&recovered).as_deref(),
        Some("[wasm-middleware] hello"),
        "{recovered}"
    );

    let adapter = middleware_adapter_status(&runtime);
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 1, "{adapter}");
    assert_eq!(
        adapter_counter(&adapter, "failure_count"),
        1,
        "the healthy call must not have entered the poisoned store: {adapter}"
    );
    let last_error = adapter_text(&adapter, "last_error");
    assert!(
        !last_error.contains("cannot enter component instance"),
        "the recorded reason must be the first trap, not a re-entry refusal: {last_error}"
    );
    assert!(
        adapter
            .get("last_error_at")
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "{adapter}"
    );
}

#[tokio::test]
async fn middleware_quarantines_after_the_restart_budget_is_spent() {
    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(temp.path(), TRAPPING_MIDDLEWARE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    let trapping = oversized_middleware_envelope();
    for _ in 0..5 {
        let output = runtime.middleware().process(MIDDLEWARE_RECOVERY_STAGE, &trapping).await;
        assert_eq!(output.len(), trapping.len(), "every trapping call must fail open");
    }

    let adapter = middleware_adapter_status(&runtime);
    assert_eq!(adapter_text(&adapter, "state"), "quarantined", "{adapter}");
    assert!(!adapter_text(&adapter, "last_error").is_empty(), "{adapter}");
    assert_eq!(
        adapter_counter(&adapter, "restart_count"),
        3,
        "quarantine must follow a spent budget, not a shortcut around it: {adapter}"
    );
    let failures = adapter_counter(&adapter, "failure_count");
    let skipped = adapter_counter(&adapter, "skipped_quarantined");

    let refused = runtime
        .middleware()
        .process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#)
        .await;
    assert_eq!(refused, r#"{"text":"hello"}"#, "a quarantined adapter still fails open");
    let after = middleware_adapter_status(&runtime);
    assert_eq!(adapter_text(&after, "state"), "quarantined", "{after}");
    assert_eq!(
        adapter_counter(&after, "failure_count"),
        failures,
        "a refused call must not be counted as a new guest failure: {after}"
    );
    assert_eq!(
        adapter_counter(&after, "skipped_quarantined"),
        skipped + 1,
        "a refused call must be visible as a quarantined skip: {after}"
    );

    let status = runtime.status_tool();
    assert_ne!(
        status.availability().level,
        crate::capability::CapabilityAvailabilityLevel::Healthy,
        "availability must degrade while an adapter is quarantined"
    );
    let reported = status.execute(serde_json::json!({})).await.unwrap();
    assert!(reported.output.contains("\"quarantined\""), "{}", reported.output);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_middleware_waiter_never_enters_a_poisoned_store() {
    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(temp.path(), TRAPPING_MIDDLEWARE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    let chain = runtime.middleware();
    let trapping = oversized_middleware_envelope();
    // Announce only after the trapping call owns the real store mutex and
    // has checked the live state. Copying the envelope and scheduling the
    // detached guest task must not let the healthy caller enter first.
    let (entered, has_entered) = tokio::sync::oneshot::channel();
    chain.notify_next_store_entry(entered);
    let trapping_call = tokio::spawn({
        let chain = Arc::clone(&chain);
        async move { chain.process(MIDDLEWARE_RECOVERY_STAGE, &trapping).await }
    });
    has_entered.await.unwrap();
    // A late waiter may observe the already-recorded trap; either way, it
    // must rebuild exactly once instead of entering the poisoned store.
    let healthy_call = tokio::spawn({
        let chain = Arc::clone(&chain);
        async move { chain.process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#).await }
    });

    let trapped = trapping_call.await.unwrap();
    let healthy = healthy_call.await.unwrap();
    assert!(
        !trapped.contains("middleware_probe"),
        "the oversized envelope must trap"
    );
    assert_eq!(
        transformed_middleware_text(&healthy).as_deref(),
        Some("[wasm-middleware] hello"),
        "the queued waiter must run against a live store: {healthy}"
    );

    let adapter = middleware_adapter_status(&runtime);
    assert_eq!(
        adapter_counter(&adapter, "failure_count"),
        1,
        "only the trapping caller may record a failure: {adapter}"
    );
    // Exactly one: the waiter found the store dead and rebuilt it. Zero
    // would mean the healthy caller won the lock and nothing ever queued,
    // which is the ordering this test exists to rule out.
    assert_eq!(
        adapter_counter(&adapter, "restart_count"),
        1,
        "the waiter must have queued behind the trapping caller and rebuilt once: {adapter}"
    );
    assert!(
        !adapter_text(&adapter, "last_error").contains("cannot enter component instance"),
        "{adapter}"
    );
}

#[tokio::test]
async fn middleware_skips_a_payload_that_cannot_fit_the_guest() {
    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(temp.path(), GUARDED_MIDDLEWARE_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    let oversize = oversized_middleware_envelope();
    let passed_through = runtime.middleware().process(MIDDLEWARE_RECOVERY_STAGE, &oversize).await;
    assert_eq!(passed_through, oversize, "an over-cap payload passes through unchanged");

    let adapter = middleware_adapter_status(&runtime);
    assert_eq!(adapter_counter(&adapter, "skipped_oversize"), 1, "{adapter}");
    assert_eq!(
        adapter_counter(&adapter, "skipped_quarantined"),
        0,
        "an oversize skip is not a quarantine: {adapter}"
    );
    assert_eq!(
        adapter_counter(&adapter, "failure_count"),
        0,
        "an over-cap payload must never reach the guest: {adapter}"
    );
    assert_eq!(adapter_counter(&adapter, "restart_count"), 0, "{adapter}");
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
    assert_eq!(adapter.get("last_error"), Some(&serde_json::Value::Null), "{adapter}");

    let next = runtime
        .middleware()
        .process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#)
        .await;
    assert_eq!(
        transformed_middleware_text(&next).as_deref(),
        Some("[wasm-middleware] hello"),
        "{next}"
    );
}

#[tokio::test]
async fn middleware_fuel_is_metered_per_invocation() {
    let (_, funded_fuel) = measure_one_call_fuel().await;
    let one_call_fuel = funded_middleware_fuel(funded_fuel);
    let temp = TempDir::new().unwrap();
    install_middleware_fixture_with_resources(
        temp.path(),
        &format!("max_fuel = {one_call_fuel}\nmax_memory_mb = 8\nmax_execution_time_ms = 30000"),
    );
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    for call in 1..=3 {
        let output = runtime
            .middleware()
            .process(MIDDLEWARE_RECOVERY_STAGE, r#"{"text":"hello"}"#)
            .await;
        assert_eq!(
            transformed_middleware_text(&output).as_deref(),
            Some("[wasm-middleware] hello"),
            "call {call} exhausted a store-lifetime fuel budget: {output}"
        );
    }

    let adapter = middleware_adapter_status(&runtime);
    assert_eq!(adapter_counter(&adapter, "failure_count"), 0, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 0, "{adapter}");
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
}

/// Install `fixture/plugin.wasm` under `plugins/<name>` with a test-written
/// manifest, so a committed component can be driven into a trap by its
/// `[resources]` table alone.
fn install_fixture_with_manifest(workspace: &Path, name: &str, fixture: &str, manifest: &str) {
    let plugin_dir = workspace.join("plugins").join(name);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture);
    std::fs::copy(source.join("plugin.wasm"), plugin_dir.join("plugin.wasm")).unwrap();
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();
}

/// `adapter_key` of `wasm_plugins_status`, which is where operators and the
/// model read adapter health.
async fn status_adapters(runtime: &Arc<PluginRuntime>, adapter_key: &str) -> Vec<serde_json::Value> {
    let status = runtime.status_tool().execute(serde_json::json!({})).await.unwrap();
    let status: serde_json::Value = serde_json::from_str(&status.output).unwrap();
    status
        .get(adapter_key)
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_else(|| panic!("wasm_plugins_status must publish '{adapter_key}': {status}"))
}

async fn single_status_adapter(runtime: &Arc<PluginRuntime>, adapter_key: &str) -> serde_json::Value {
    let mut adapters = status_adapters(runtime, adapter_key).await;
    assert_eq!(adapters.len(), 1, "{adapters:?}");
    adapters.remove(0)
}

fn voice_tool_manifest(resources: &str) -> String {
    format!(
        r#"[plugin]
name = "voice-talk-realtime"
version = "0.1.0"
description = "tool recovery regression fixture"
wasm = "plugin.wasm"

[[capabilities]]
type = "tool"
name = "voice_session"

[permissions]
required = ["log", "config", "kv"]
optional = []

[resources]
{resources}
"#
    )
}

fn install_voice_tool(workspace: &Path, resources: &str) {
    install_fixture_with_manifest(
        workspace,
        "voice-talk-realtime",
        "plugins/voice-talk-realtime",
        &voice_tool_manifest(resources),
    );
}

/// The guest parses its arguments into a DOM and echoes `instructions`
/// into its result, so four megabytes of instructions cannot fit an 8 MB
/// linear memory. `max_payload_bytes` keeps the call past the host-side
/// guard so the trap stays the subject of the test.
const TRAPPING_TOOL_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000
max_payload_bytes = 8388608";

/// Same guest memory, host-side guard at its derived default (1 MiB here).
const GUARDED_TOOL_RESOURCES: &str = "max_fuel = 1000000000
max_memory_mb = 8
max_execution_time_ms = 30000";

fn trapping_tool_args() -> serde_json::Value {
    serde_json::json!({"provider": "openai", "instructions": "x".repeat(4 * 1024 * 1024)})
}

async fn call_voice_tool(runtime: &Arc<PluginRuntime>, args: serde_json::Value) -> ToolResult {
    runtime
        .tool_router()
        .execute_named("voice_session", args)
        .await
        .unwrap()
}

async fn assert_voice_tool_healthy(runtime: &Arc<PluginRuntime>, context: &str) {
    let result = call_voice_tool(runtime, serde_json::json!({"provider": "openai"})).await;
    assert!(result.success, "{context}: {:?}", result.error);
    assert!(
        result.output.contains("wss://api.openai.com"),
        "{context}: {}",
        result.output
    );
}

#[tokio::test]
async fn tool_recovers_on_a_fresh_store_after_a_guest_trap() {
    let temp = TempDir::new().unwrap();
    install_voice_tool(temp.path(), TRAPPING_TOOL_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    assert_voice_tool_healthy(&runtime, "before the trap").await;

    let trapped = call_voice_tool(&runtime, trapping_tool_args()).await;
    assert!(!trapped.success, "four megabytes of instructions must trap the guest");

    assert_voice_tool_healthy(&runtime, "the call after the trap").await;

    let adapter = single_status_adapter(&runtime, "tool_adapters").await;
    assert_eq!(adapter_text(&adapter, "state"), "live", "{adapter}");
    assert_eq!(adapter_text(&adapter, "tool"), "voice_session", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 1, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "failure_count"), 1, "{adapter}");
    assert!(
        !adapter_text(&adapter, "last_error").contains("cannot enter component instance"),
        "the recorded reason must be the trap, not a re-entry refusal: {adapter}"
    );
}

#[tokio::test]
async fn tool_quarantines_after_the_restart_budget_is_spent() {
    let temp = TempDir::new().unwrap();
    install_voice_tool(temp.path(), TRAPPING_TOOL_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());
    let (_, mut quarantined_events) = runtime
        .event_bus()
        .subscribe("tool-recovery-test", "prx.plugin.tool_quarantined")
        .await
        .unwrap();

    for call in 1..=5 {
        let result = call_voice_tool(&runtime, trapping_tool_args()).await;
        assert!(!result.success, "trapping call {call} must fail, never report success");
    }

    let adapter = single_status_adapter(&runtime, "tool_adapters").await;
    assert_eq!(adapter_text(&adapter, "state"), "quarantined", "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 3, "{adapter}");
    let skipped = adapter_counter(&adapter, "skipped_quarantined");

    let refused = call_voice_tool(&runtime, serde_json::json!({"provider": "openai"})).await;
    assert!(!refused.success, "a quarantined tool must return a tool error");
    assert!(
        refused.error.as_deref().unwrap_or_default().contains("quarantined"),
        "{refused:?}"
    );
    let after = single_status_adapter(&runtime, "tool_adapters").await;
    assert_eq!(adapter_counter(&after, "skipped_quarantined"), skipped + 1, "{after}");

    let event = quarantined_events
        .try_recv()
        .expect("test: one quarantine event must have been published");
    let payload: serde_json::Value = serde_json::from_str(&event.payload).unwrap();
    assert_eq!(
        payload.get("capability").and_then(serde_json::Value::as_str),
        Some("tool")
    );
    assert_eq!(
        payload.get("plugin").and_then(serde_json::Value::as_str),
        Some("voice-talk-realtime")
    );

    assert!(
        runtime.tool_router().supports_name("voice_session"),
        "a quarantined tool stays listed so the model is told why it fails"
    );
    assert_ne!(
        runtime.tool_router().availability().level,
        crate::capability::CapabilityAvailabilityLevel::Healthy
    );
    assert_ne!(
        runtime.status_tool().availability().level,
        crate::capability::CapabilityAvailabilityLevel::Healthy
    );
}

#[tokio::test]
async fn tool_refuses_arguments_that_cannot_fit_the_guest() {
    let temp = TempDir::new().unwrap();
    install_voice_tool(temp.path(), GUARDED_TOOL_RESOURCES);
    let runtime = init_plugin_runtime(temp.path(), None).await.unwrap();
    assert!(runtime.adapter_errors().is_empty(), "{:?}", runtime.adapter_errors());

    let refused = call_voice_tool(&runtime, trapping_tool_args()).await;
    assert!(!refused.success, "an over-cap call is a tool error, not a success");
    assert!(
        refused
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("max_payload_bytes"),
        "{refused:?}"
    );

    let adapter = single_status_adapter(&runtime, "tool_adapters").await;
    assert_eq!(adapter_counter(&adapter, "skipped_oversize"), 1, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "failure_count"), 0, "{adapter}");
    assert_eq!(adapter_counter(&adapter, "restart_count"), 0, "{adapter}");
    assert_voice_tool_healthy(&runtime, "the call after an oversize refusal").await;
}

// ── Finding 95: trust, switch, install binding ──────────────────────

/// Copy a committed example into `plugins/<example>` without trusting it.
fn plant_untrusted(workspace: &Path, example: &str) -> PathBuf {
    install_example_fixture(workspace, example);
    workspace.join("plugins").join(example)
}

async fn plugin_status(runtime: &PluginRuntime, name: &str) -> Option<PluginInfo> {
    runtime
        .list_plugins()
        .await
        .into_iter()
        .find(|plugin| plugin.name == name)
}

#[tokio::test]
async fn an_untrusted_plugin_that_asks_for_nothing_is_still_refused() {
    let temp = TempDir::new().unwrap();
    plant_untrusted(temp.path(), "pipeline-middleware");
    let runtime = init_plugin_runtime_with_policy(temp.path(), test_policy(temp.path()), None)
        .await
        .unwrap();
    let info = plugin_status(&runtime, "pipeline-middleware").await.unwrap();
    assert!(matches!(&info.status, PluginStatus::Error(reason) if reason.contains("not trusted")));
    assert_eq!(runtime.middleware_diagnostics().len(), 0);
    let output = runtime
        .middleware()
        .process(
            super::super::capabilities::middleware::MiddlewareStage::Outbound,
            r#"{"text":"hello"}"#,
        )
        .await;
    assert!(!output.contains("[wasm-middleware]"), "{output}");
}

mod fuel_and_hooks;
