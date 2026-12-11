use super::super::test_support::declare_chat_model;
use super::AppState;
use crate::config::Config;
use crate::config::secret_paths::{self, fixture};
use crate::gateway::{GatewayRateLimiter, IdempotencyStore};
use crate::hooks::HookManager;
use crate::memory::SqliteMemory;
use crate::observability::NoopObserver;
use crate::providers::Provider;
use crate::security::pairing::PairingGuard;
use crate::security::policy::AutonomyLevel;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// The bearer token the served router accepts. Not a real credential.
const TOKEN: &str = "prx_config_api_test_token";

/// Provider the gateway state needs but these tests never reach.
struct UnusedProvider;

#[async_trait]
impl Provider for UnusedProvider {
    async fn chat_with_system(
        &self,
        _system: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        Err(anyhow::anyhow!("test: the provider is never called"))
    }

    async fn chat(
        &self,
        _request: crate::providers::ChatRequest<'_>,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<crate::providers::ChatResponse> {
        Err(anyhow::anyhow!("test: the provider is never called"))
    }
}

fn app_state(config: Config) -> AppState {
    let workspace = config.workspace_dir.clone();
    std::fs::create_dir_all(&workspace).expect("test: workspace dir");
    let memory = SqliteMemory::new(&workspace).expect("test: sqlite memory");
    AppState {
        rf_streams: Default::default(),
        rf_approvals: Default::default(),
        console_diy: Default::default(),
        console_traces: Default::default(),
        browser_live: Default::default(),
        config: crate::config::new_shared(config),
        provider: Arc::new(UnusedProvider),
        model: "test-model".into(),
        temperature: 0.0,
        mem: Arc::new(memory),
        auto_save: false,
        tools_registry: Arc::new(vec![]),
        mcp_tool: None,
        turn_runtime: None,
        hooks: Arc::new(HookManager::new(workspace)),
        webhook_token_hash: None,
        webhook_signing_secret: None,
        pairing: Arc::new(
            PairingGuard::new(true, &[TOKEN.to_string()])
                .with_install_owner(crate::security::install_owner::InstallOwnerId::for_tests()),
        ),
        trust_forwarded_headers: false,
        rate_limiter: Arc::new(GatewayRateLimiter::new(10_000, 10_000, 10_000, 10_000)),
        idempotency_store: Arc::new(IdempotencyStore::new(Duration::from_mins(5), 1000)),
        whatsapp: None,
        signal: None,
        whatsapp_app_secret: None,
        linq: None,
        linq_signing_secret: None,
        nextcloud_talk: None,
        nextcloud_talk_webhook_secret: None,
        observer: Arc::new(NoopObserver),
        start_time: Instant::now(),
        gateway_port: 0,
        logs_broadcast_tx: broadcast::channel(16).0,
        #[cfg(feature = "wasm-plugins")]
        plugin_runtime: None,
    }
}

/// Serve the real API router, with the auth and rate-limit layers the
/// daemon mounts, on an ephemeral loopback port.
async fn serve(state: AppState) -> (String, tokio::task::JoinHandle<()>) {
    let app = axum::Router::new()
        .nest("/api", super::super::router(state.clone()))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind ephemeral port");
    let port = listener.local_addr().expect("test: local addr").port();
    let handle = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            tracing::warn!("test: config api server stopped: {error}");
        }
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

/// Send one request and return `(status, body)`.
async fn call(
    method: reqwest::Method,
    url: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (u16, String) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("test: http client");
    let mut request = client.request(method, url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("test: request");
    let status = response.status().as_u16();
    let text = response.text().await.expect("test: response body");
    (status, text)
}

/// Guard (A-1): `GET /api/config` and `prx config show` decide what a
/// secret is through the same registry, so they mask the same paths and
/// neither leaks a sentinel. Through the real router and auth layer.
#[tokio::test]
async fn get_config_masks_the_same_paths_as_config_show() {
    let dir = tempfile::TempDir::new().expect("test: temp config dir");
    let config = fixture::config_in(dir.path());
    let show = secret_paths::redacted_stored_toml(&config).expect("test: config show rendering");
    let (base, server) = serve(app_state(config)).await;

    let (status, _) = call(reqwest::Method::GET, &format!("{base}/api/config"), None, None).await;
    assert_eq!(status, 401, "the config API must stay behind the auth layer");

    let (status, body) = call(reqwest::Method::GET, &format!("{base}/api/config"), Some(TOKEN), None).await;
    assert_eq!(status, 200, "unexpected body: {body}");
    assert!(
        !body.contains(fixture::SENTINEL_PREFIX),
        "GET /api/config leaked a sentinel: {body}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).expect("test: json body");
    assert_eq!(fixture::masked_paths(&json), fixture::masked_paths(&show));
    server.abort();
}

#[test]
fn config_api_resource_gate_blocks_readonly_mutations() {
    let config = crate::config::Config {
        autonomy: crate::config::AutonomyConfig {
            level: AutonomyLevel::ReadOnly,
            ..crate::config::AutonomyConfig::default()
        },
        ..crate::config::Config::default()
    };

    let error = super::super::authorize_resource_mutation_for_config(
        &config,
        "gateway_api:config:update",
        crate::security::policy::ResourceRiskLevel::Low,
    )
    .unwrap_err();
    assert!(
        error
            .1
            .0
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .contains("read-only mode")
    );
}

#[test]
fn config_api_resource_gate_allows_supervised_mutations() {
    let config = crate::config::Config::default();
    assert!(
        super::super::authorize_resource_mutation_for_config(
            &config,
            "gateway_api:config:update",
            crate::security::policy::ResourceRiskLevel::Low,
        )
        .is_ok()
    );
}

// ── Raw config file API (A-3) ─────────────────────────────────────────

/// A credential-shaped sentinel. Not a real secret.
const PLAIN: &str = "plain-sentinel-credential";

/// A config saved to a temp dir through the real save path, loaded through
/// the real load path, and served with the real router and auth layer.
async fn on_disk(
    mutate: impl FnOnce(&mut Config),
) -> (tempfile::TempDir, AppState, String, tokio::task::JoinHandle<()>) {
    let dir = tempfile::TempDir::new().expect("test: temp config dir");
    let mut config = Config::default();
    config.config_path = dir.path().join("config.toml");
    config.workspace_dir = dir.path().join("workspace");
    // The confirmation tests exercise the rule below Full (at Full none is demanded).
    config.autonomy.level = AutonomyLevel::Supervised;
    mutate(&mut config);
    config.save().await.expect("test: save initial config");
    let loaded =
        Config::load_from_path(&config.config_path, config.workspace_dir.clone()).expect("test: load initial config");
    let state = app_state(loaded);
    let (base, server) = serve(state.clone()).await;
    (dir, state, base, server)
}

fn disk(state: &AppState) -> String {
    std::fs::read_to_string(&state.config.desired().config.config_path).expect("test: read config.toml")
}

async fn put_file(base: &str, name: &str, content: &str) -> (u16, String) {
    call(
        reqwest::Method::PUT,
        &format!("{base}/api/config/files/{name}"),
        Some(TOKEN),
        Some(serde_json::json!({ "content": content })),
    )
    .await
}

fn route(provider: &str, api_key: Option<&str>) -> crate::config::ModelRouteConfig {
    crate::config::ModelRouteConfig {
        settings: Default::default(),
        hint: "fast".into(),
        provider: provider.into(),
        model: "route-model".into(),
        api_key: api_key.map(str::to_string),
        credential_ref: None,
    }
}

/// RED before A-3: 200, and the plaintext key was committed to disk and
/// activated. After: 400 naming the path only; disk, active generation
/// and response free of the sentinel.
#[tokio::test]
async fn put_config_file_refuses_a_plaintext_provider_key() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);
    let before_generation = state.config.active_generation_id();

    let content = format!("api_key = \"{PLAIN}\"\n{before_disk}");
    let (status, body) = put_file(&base, "config.toml", &content).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "the response echoed the secret: {body}");
    assert!(body.contains("api_key"), "the refusal must name the path: {body}");
    assert_eq!(disk(&state), before_disk, "nothing may be written");
    assert!(!disk(&state).contains(PLAIN));
    assert_eq!(state.config.active_generation_id(), before_generation);
    assert_eq!(state.config.desired().config.api_key, None);
    server.abort();
}

/// RED before A-3 (confirms P1-A A4): the TOML parse error reflected the
/// offending line, secret included. After: line and column only.
#[tokio::test]
async fn put_config_file_parse_error_does_not_echo_the_offending_line() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);

    let content = format!("default_temperature = 0.7\napi_key = \"{PLAIN}\n");
    let (status, body) = put_file(&base, "config.toml", &content).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "the parse error echoed the secret: {body}");
    assert!(body.contains("line 2"), "the error must locate the problem: {body}");
    assert_eq!(disk(&state), before_disk);
    server.abort();
}

/// RED before A-3: a posted-back mask was stored as the credential.
#[tokio::test]
async fn put_config_file_refuses_a_redaction_mask() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);

    let content = format!("api_key = \"***\"\n{before_disk}");
    let (status, body) = put_file(&base, "config.toml", &content).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(body.contains("api_key"), "the refusal must name the path: {body}");
    assert_eq!(disk(&state), before_disk, "a mask must never be stored");
    assert_eq!(state.config.desired().config.api_key, None);
    server.abort();
}

/// A value in the wrong shape at a secret path fails validation; the
/// error must not carry the value either.
#[tokio::test]
async fn put_config_file_validation_error_does_not_echo_a_secret() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);

    let content = format!("{before_disk}\n[reliability]\napi_keys = \"{PLAIN}\"\n");
    let (status, body) = put_file(&base, "config.toml", &content).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "the validation error echoed the secret: {body}");
    assert_eq!(disk(&state), before_disk);
    server.abort();
}

/// RED before A-3: the raw file API returned plaintext keys verbatim.
/// After: masked, and the file is flagged redacted and not editable.
#[tokio::test]
async fn get_config_files_masks_secrets_and_flags_the_file() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.secrets.encrypt = false;
        config.model_routes = vec![route("openrouter", Some(PLAIN))];
    })
    .await;
    assert!(
        disk(&state).contains(PLAIN),
        "test precondition: a plaintext key on disk"
    );

    let (status, body) = call(
        reqwest::Method::GET,
        &format!("{base}/api/config/files"),
        Some(TOKEN),
        None,
    )
    .await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "the raw file API leaked the key: {body}");
    let files: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    let main = files
        .as_array()
        .and_then(|files| {
            files
                .iter()
                .find(|file| file.get("filename") == Some(&serde_json::json!("config.toml")))
        })
        .expect("test: config.toml listed");
    assert_eq!(main.get("redacted"), Some(&serde_json::json!(true)));
    assert_eq!(main.get("editable"), Some(&serde_json::json!(false)));
    let content = main
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    assert!(
        content.contains("api_key = \"***\""),
        "the key must show as masked: {content}"
    );
    server.abort();
}

/// A file without secrets is served verbatim and stays editable.
#[tokio::test]
async fn get_config_files_serves_a_secret_free_file_verbatim() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let (status, body) = call(
        reqwest::Method::GET,
        &format!("{base}/api/config/files"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let files: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    let main = files.get(0).expect("test: config.toml listed");
    assert_eq!(main.get("redacted"), Some(&serde_json::json!(false)));
    assert_eq!(main.get("editable"), Some(&serde_json::json!(true)));
    assert_eq!(main.get("content"), Some(&serde_json::json!(disk(&state))));
    server.abort();
}

/// Guard: a file that carries its stored `enc2:` values back unchanged
/// still stages, commits and reloads a non-secret edit.
#[tokio::test]
async fn put_config_file_accepts_an_encrypted_round_trip_with_a_non_secret_edit() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.model_routes = vec![route("openrouter", Some(PLAIN))];
    })
    .await;
    let stored = disk(&state);
    assert!(
        !stored.contains(PLAIN) && stored.contains("enc2:"),
        "test precondition: encrypted route key"
    );
    assert!(
        stored.contains("default_temperature = 0.7"),
        "test precondition: {stored}"
    );

    let edited = stored.replace("default_temperature = 0.7", "default_temperature = 0.9");
    let (status, body) = put_file(&base, "config.toml", &edited).await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(disk(&state), edited);
    let desired = state.config.desired();
    assert!((desired.config.default_temperature - 0.9).abs() < f64::EPSILON);
    assert_eq!(
        desired.config.model_routes.first().and_then(|r| r.api_key.as_deref()),
        Some(PLAIN)
    );
    server.abort();
}

/// With `secrets.encrypt = false` plaintext is the stored form, so a raw
/// plaintext key is accepted (the operator opted out of encryption).
#[tokio::test]
async fn put_config_file_accepts_plaintext_when_encryption_is_disabled() {
    let (_dir, state, base, server) = on_disk(|config| config.secrets.encrypt = false).await;
    let content = format!("api_key = \"{PLAIN}\"\n{}", disk(&state));
    let (status, body) = put_file_confirmed(&base, "config.toml", &content).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(PLAIN));
    assert_eq!(state.config.desired().config.api_key.as_deref(), Some(PLAIN));
    server.abort();
}

// ── Structured config API: masks never persist (A-4) ──────────────────

async fn get_config_json(base: &str) -> serde_json::Value {
    let (status, body) = call(reqwest::Method::GET, &format!("{base}/api/config"), Some(TOKEN), None).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "GET /api/config leaked the key: {body}");
    serde_json::from_str(&body).expect("test: json")
}

/// A high-risk write (credential, encryption off, endpoint) confirmed
/// with `?confirm_high_risk=true`.
/// The revision `GET /api/config/files` reports in its `ETag`.
async fn files_revision(base: &str) -> String {
    let client = reqwest::Client::builder().no_proxy().build().expect("test: client");
    let response = client
        .get(format!("{base}/api/config/files"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .expect("test: request");
    response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim_matches('"').to_string())
        .expect("test: ETag of GET /api/config/files")
}

/// A request with an optional `If-Match`.
async fn call_with_if_match(
    method: reqwest::Method,
    url: &str,
    if_match: Option<&str>,
    body: serde_json::Value,
) -> (u16, String) {
    let client = reqwest::Client::builder().no_proxy().build().expect("test: client");
    let mut request = client.request(method, url).bearer_auth(TOKEN).json(&body);
    if let Some(revision) = if_match {
        request = request.header("If-Match", revision);
    }
    let response = request.send().await.expect("test: request");
    let status = response.status().as_u16();
    (status, response.text().await.expect("test: body"))
}

/// A confirmed `POST /api/config` bound to the current revision
/// (`If-Match`), as a confirmed retry of a `428` is (D-049 B).
async fn post_config_confirmed(base: &str, body: serde_json::Value) -> (u16, String) {
    let revision = files_revision(base).await;
    call_with_if_match(
        reqwest::Method::POST,
        &format!("{base}/api/config?confirm_high_risk=true"),
        Some(&format!("\"{revision}\"")),
        body,
    )
    .await
}

/// A confirmed raw write bound to the current revision (`If-Match`).
async fn put_file_confirmed(base: &str, name: &str, content: &str) -> (u16, String) {
    let revision = files_revision(base).await;
    call_with_if_match(
        reqwest::Method::PUT,
        &format!("{base}/api/config/files/{name}?confirm_high_risk=true"),
        Some(&format!("\"{revision}\"")),
        serde_json::json!({ "content": content }),
    )
    .await
}

async fn post_config(base: &str, body: serde_json::Value) -> (u16, String) {
    call(
        reqwest::Method::POST,
        &format!("{base}/api/config"),
        Some(TOKEN),
        Some(body),
    )
    .await
}

fn stored_route_key(state: &AppState) -> Option<String> {
    let config = state.config.desired().config.clone();
    let reloaded = Config::load_from_path(&config.config_path, config.workspace_dir.clone()).expect("test: reload");
    reloaded.model_routes.first().and_then(|route| route.api_key.clone())
}

/// RED before A-4: posting back what `GET /api/config` returned replaced
/// the `model_routes` array wholesale and stored `***` as the route key,
/// which the router then sent as the bearer credential. After: an array
/// posted back exactly as it was redacted keeps the stored secret.
/// D-034: a default changed through the configuration API is an operator
/// selection: refused on negative evidence with nothing written.
#[tokio::test]
async fn post_config_default_change_refuses_negative_evidence() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.default_provider = Some("openrouter".to_string());
        config.default_model = Some("vendor/chat-model".to_string());
        config.providers.models.push(
            toml::from_str(
                "provider = \"openrouter\"\nmodel = \"jev-decision-test\"\noperations = [\"decision_endpoint\"]\n",
            )
            .expect("test: declaration"),
        );
    })
    .await;
    let before = disk(&state);
    let (status, body) = post_config(&base, serde_json::json!({"default_model": "jev-decision-test"})).await;
    assert_eq!(status, 400, "a decision-only default was accepted: {body}");
    assert!(body.contains("cannot be used for chat"), "{body}");
    assert_eq!(disk(&state), before, "nothing was written");

    server.abort();
}

/// RED before PMME-f (D-085 F-3): switching the default provider from
/// one catalog provider to another while the root `api_key` is set hands
/// the key to the new vendor. It was applied at once (low risk); it now
/// needs the high-risk confirmation, and nothing is written before it.
#[tokio::test]
async fn post_config_switching_the_default_away_from_the_root_key_needs_confirmation() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.default_provider = Some("openai".to_string());
        config.default_model = Some("gpt-4o".to_string());
        config.api_key = Some("sentinel-root-owner-key".to_string());
        declare_chat_model(config, "anthropic", "claude-sonnet-4-5");
    })
    .await;
    let before = disk(&state);
    let (status, body) = post_config(
        &base,
        serde_json::json!({"default_provider": "anthropic", "default_model": "claude-sonnet-4-5"}),
    )
    .await;
    assert_eq!(status, 428, "the root key changed hands unconfirmed: {body}");
    assert!(body.contains("credential_owner_changed"), "{body}");
    assert!(!body.contains("sentinel-root-owner-key"), "{body}");
    assert_eq!(disk(&state), before, "nothing was written");
    server.abort();
}

/// D-087 (5): the raw editor gets the same PMME-f classification as
/// `POST /api/config`: a `config.toml` that switches the default
/// provider away from the root key is high risk (`428`,
/// `credential_owner_changed`), nothing is written before the
/// confirmation, and the confirmed write applies.
#[tokio::test]
async fn put_config_file_switching_the_default_away_from_the_root_key_needs_confirmation() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.default_provider = Some("openai".to_string());
        config.default_model = Some("gpt-4o".to_string());
        config.api_key = Some(PLAIN.to_string());
        declare_chat_model(config, "anthropic", "claude-sonnet-4-5");
    })
    .await;
    let stored = disk(&state);
    assert!(
        stored.contains("default_provider = \"openai\"") && stored.contains("default_model = \"gpt-4o\""),
        "test precondition: {stored}"
    );
    let edited = stored
        .replace("default_provider = \"openai\"", "default_provider = \"anthropic\"")
        .replace("default_model = \"gpt-4o\"", "default_model = \"claude-sonnet-4-5\"");

    let (status, body) = put_file(&base, "config.toml", &edited).await;
    assert_eq!(status, 428, "the root key changed hands unconfirmed: {body}");
    assert!(body.contains("credential_owner_changed"), "{body}");
    assert!(!body.contains(PLAIN), "{body}");
    assert_eq!(disk(&state), stored, "nothing was written");

    let (status, body) = put_file_confirmed(&base, "config.toml", &edited).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(
        state.config.desired().config.default_provider.as_deref(),
        Some("anthropic")
    );
    server.abort();
}

/// RED before PMME-h (D-095 N-1): a `POST /api/config` validation
/// refusal quoted the provider with its URL query values.
#[tokio::test]
async fn post_config_refusal_redacts_provider_url_query_values() {
    const PROVIDER: &str = "custom:http://127.0.0.1:1/v1?tenant=sentinel-refusal-tenant";
    let (_dir, state, base, server) = on_disk(|config| {
        config.providers.models.push(
            toml::from_str(&format!(
                "provider = \"{PROVIDER}\"\nmodel = \"embed-only\"\noperations = [\"embedding\"]\n"
            ))
            .expect("test: declaration"),
        );
    })
    .await;
    let before = disk(&state);
    let (status, body) = post_config(
        &base,
        serde_json::json!({"default_provider": PROVIDER, "default_model": "embed-only"}),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(!body.contains("sentinel-refusal-tenant"), "{body}");
    assert_eq!(disk(&state), before);
    server.abort();
}

/// RED before PMME-h (D-095 N-4): a `working_dir` that does not exist was
/// accepted (as a high-risk launch change) and failed only at launch. The
/// plan now refuses it; a relative one fails validation.
#[tokio::test]
async fn post_config_refuses_a_missing_or_relative_working_dir() {
    let (dir, state, base, server) = on_disk(|_| {}).await;
    let before = disk(&state);
    let missing = dir.path().join("no-such-dir").display().to_string();
    for working_dir in [missing.as_str(), "relative/dir"] {
        let (status, body) = post_config(
            &base,
            serde_json::json!({"mcp": {"servers": {"pinned": {"command": "npx", "working_dir": working_dir}}}}),
        )
        .await;
        assert_eq!(status, 400, "{working_dir}: {body}");
        assert!(body.contains("working_dir"), "{body}");
    }
    assert_eq!(disk(&state), before);
    server.abort();
}

/// `POST /api/config` rebuilds the configuration from JSON; the decision
/// engine settings survive the round trip.
#[tokio::test]
async fn post_config_keeps_the_decision_engine_settings() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.decision_engine.max_candidates = 5;
        config.decision_engine.latency_budget_ms = 3_000;
    })
    .await;
    let (status, body) = post_config(&base, serde_json::json!({"default_temperature": 0.5})).await;
    assert_eq!(status, 200, "{body}");
    let engine = state.config.desired().config.decision_engine.clone();
    assert_eq!(engine.max_candidates, 5);
    assert_eq!(engine.latency_budget_ms, 3_000);
    let config = state.config.desired().config.clone();
    let reloaded = Config::load_from_path(&config.config_path, config.workspace_dir.clone()).expect("test: reload");
    assert_eq!(reloaded.decision_engine, engine);
    server.abort();
}

/// R-PMMCh C-2: a default model posted with padding is stored trimmed.
#[tokio::test]
async fn post_config_stores_the_default_model_trimmed() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.default_provider = Some("openrouter".to_string());
        config.default_model = Some("vendor/chat-model".to_string());
    })
    .await;
    let (status, body) = post_config(&base, serde_json::json!({"default_model": "  openai/gpt-5-mini \t"})).await;
    assert_eq!(status, 200, "{body}");
    let config = state.config.desired().config.clone();
    let reloaded = Config::load_from_path(&config.config_path, config.workspace_dir.clone()).expect("test: reload");
    assert_eq!(reloaded.default_model.as_deref(), Some("openai/gpt-5-mini"));
    server.abort();
}

#[tokio::test]
async fn post_config_round_trip_never_persists_a_mask() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.model_routes = vec![route("openrouter", Some(PLAIN))];
        config.reliability.api_keys = vec![PLAIN.to_string()];
    })
    .await;

    let current = get_config_json(&base).await;
    let (status, body) = post_config(&base, current).await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(PLAIN));
    assert_eq!(
        stored_route_key(&state).as_deref(),
        Some(PLAIN),
        "the stored key must survive"
    );
    assert_eq!(
        state.config.desired().config.reliability.api_keys,
        vec![PLAIN.to_string()]
    );
    assert!(
        !disk(&state).contains(REDACTION_MASK_TEXT),
        "a mask must never reach disk"
    );
    server.abort();
}

const REDACTION_MASK_TEXT: &str = "\"***\"";

/// RED before A-4: a changed array that still carries a mask stored the
/// mask. After: 400 naming the path; nothing written.
#[tokio::test]
async fn post_config_refuses_a_mask_inside_a_changed_array() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.model_routes = vec![route("openrouter", Some(PLAIN))];
    })
    .await;
    let before_disk = disk(&state);

    let mut current = get_config_json(&base).await;
    let model = current
        .pointer_mut("/model_routes/0/model")
        .expect("test: route model present");
    *model = serde_json::json!("another-model");
    let (status, body) = post_config(&base, current).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(
        body.contains("model_routes[0].api_key"),
        "the refusal must name the path: {body}"
    );
    assert_eq!(disk(&state), before_disk, "nothing may be written");

    let (status, body) = post_config(
            &base,
            serde_json::json!({"model_routes": [{"hint": "new", "provider": "openrouter", "model": "m", "api_key": "***"}]}),
        )
        .await;
    assert_eq!(status, 400, "a new route with a mask must be refused: {body}");
    assert_eq!(disk(&state), before_disk);
    server.abort();
}

/// Guard: a real key posted through the structured API is stored
/// encrypted (A-2) and never echoed.
#[tokio::test]
async fn post_config_stores_a_new_route_key_encrypted() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let (status, body) = post_config_confirmed(
            &base,
            serde_json::json!({"model_routes": [{"hint": "fast", "provider": "openrouter", "model": "m", "api_key": PLAIN}]}),
        )
        .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(PLAIN));
    assert!(!disk(&state).contains(PLAIN), "the key must be stored encrypted");
    assert_eq!(stored_route_key(&state).as_deref(), Some(PLAIN));
    server.abort();
}

/// A malformed secret value must not come back in the error: serde's
/// "invalid type" message quotes the string it rejected.
#[tokio::test]
async fn post_config_error_does_not_echo_a_secret() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);
    let (status, body) = post_config(&base, serde_json::json!({"reliability": {"api_keys": PLAIN}})).await;
    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "the error echoed the secret: {body}");
    assert_eq!(disk(&state), before_disk);
    server.abort();
}

// ── Write-only credential endpoint (A-5) ──────────────────────────────

const PLAIN_2: &str = "plain-sentinel-credential-two";

async fn put_secret(base: &str, body: serde_json::Value) -> (u16, String) {
    call(
        reqwest::Method::PUT,
        &format!("{base}/api/config/secrets"),
        Some(TOKEN),
        Some(body),
    )
    .await
}

/// A log sink for the current thread. `#[tokio::test]` runs the served
/// router on this same thread, so the handler's events land here.
#[derive(Clone, Default)]
struct LogSink(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The endpoint stores the credential encrypted through the structured
/// save, activates it, and neither the response, the logs, nor any later
/// read surface carries it. A list slot takes a list; `null` clears.
#[tokio::test]
async fn put_secret_stores_a_route_key_encrypted_and_never_echoes_it() {
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let sink = LogSink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(sink.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    // Other tests reach the same callsites on other threads; recompute
    // their cached interest now that this thread has a subscriber.
    tracing::callsite::rebuild_interest_cache();

    let (_dir, state, base, server) = on_disk(|config| {
        config.model_routes = vec![route("openrouter", None)];
    })
    .await;

    let (status, body) = put_secret(
        &base,
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": PLAIN}),
    )
    .await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "the response echoed the secret: {body}");
    let reply: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    assert_eq!(reply.get("slot"), Some(&serde_json::json!("model_routes.fast.api_key")));
    assert_eq!(reply.get("status"), Some(&serde_json::json!("stored")));

    let stored = disk(&state);
    assert!(!stored.contains(PLAIN), "the key must be stored encrypted");
    assert!(stored.contains("enc2:"));
    assert_eq!(stored_route_key(&state).as_deref(), Some(PLAIN));
    assert_eq!(
        state
            .config
            .desired()
            .config
            .model_routes
            .first()
            .and_then(|r| r.api_key.as_deref()),
        Some(PLAIN),
        "the credential must be active"
    );

    for surface in ["/api/config", "/api/config/files"] {
        let (status, body) = call(reqwest::Method::GET, &format!("{base}{surface}"), Some(TOKEN), None).await;
        assert_eq!(status, 200);
        assert!(!body.contains(PLAIN), "{surface} leaked the stored credential");
    }

    // A list slot, then clearing a slot.
    let (status, body) = put_secret(
        &base,
        serde_json::json!({"slot": "reliability.api_keys", "value": [PLAIN, PLAIN_2]}),
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(PLAIN_2));
    assert!(!disk(&state).contains(PLAIN_2));
    assert_eq!(
        state.config.desired().config.reliability.api_keys,
        vec![PLAIN.to_string(), PLAIN_2.to_string()]
    );

    let (status, body) = put_secret(
        &base,
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": null}),
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let reply: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    assert_eq!(reply.get("status"), Some(&serde_json::json!("cleared")));
    assert_eq!(stored_route_key(&state), None);

    let logs = String::from_utf8_lossy(&sink.0.lock()).to_string();
    assert!(
        logs.contains("model_routes.fast.api_key"),
        "the update must be logged by slot: {logs}"
    );
    assert!(
        logs.contains("reliability.api_keys"),
        "the update must be logged by slot: {logs}"
    );
    assert!(!logs.contains(PLAIN), "the logs carry the credential: {logs}");
    assert!(!logs.contains(PLAIN_2), "the logs carry the credential: {logs}");
    server.abort();
}

/// Unknown slot, missing target, a mask, ciphertext, a wrong shape: 400,
/// nothing written, and the value never echoed.
#[tokio::test]
async fn put_secret_refuses_bad_slots_and_values_without_writing() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.model_routes = vec![route("openrouter", None)];
    })
    .await;
    let before_disk = disk(&state);

    for body in [
        serde_json::json!({"slot": format!("channels_config.{PLAIN}"), "value": PLAIN}),
        serde_json::json!({"slot": "gateway.paired_tokens", "value": PLAIN}),
        serde_json::json!({"slot": "model_routes.missing.api_key", "value": PLAIN}),
        serde_json::json!({"slot": "agents.missing.api_key", "value": PLAIN}),
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": "***"}),
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": "enc2:00ff"}),
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": "   "}),
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": format!("{PLAIN}\nX-Injected: 1")}),
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": [PLAIN]}),
        serde_json::json!({"slot": "reliability.api_keys", "value": PLAIN}),
    ] {
        let (status, reply) = put_secret(&base, body.clone()).await;
        assert_eq!(status, 400, "{body} must be refused: {reply}");
        assert!(!reply.contains(PLAIN), "the refusal echoed the value: {reply}");
        assert_eq!(disk(&state), before_disk, "{body} must not write");
    }
    server.abort();
}

/// Read-only autonomy blocks the endpoint through the same resource gate
/// as every other config write.
#[tokio::test]
async fn put_secret_is_blocked_in_read_only_mode() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.autonomy.level = AutonomyLevel::ReadOnly;
    })
    .await;
    let before_disk = disk(&state);
    let (status, body) = put_secret(&base, serde_json::json!({"slot": "api_key", "value": PLAIN})).await;
    assert_eq!(status, 403, "unexpected response: {body}");
    assert!(!body.contains(PLAIN));
    assert_eq!(disk(&state), before_disk);

    let (status, _) = call(
        reqwest::Method::PUT,
        &format!("{base}/api/config/secrets"),
        None,
        Some(serde_json::json!({"slot": "api_key", "value": PLAIN})),
    )
    .await;
    assert_eq!(status, 401, "the endpoint must stay behind the auth layer");
    server.abort();
}

// ── PMMA-f ─────────────────────────────────────────────────────────────

/// Put `line` into the stored `[storage.provider.config]` table.
fn with_storage_line(stored: &str, line: &str) -> String {
    let header = "[storage.provider.config]\n";
    assert!(stored.contains(header), "test precondition: storage table present");
    stored.replacen(header, &format!("{header}{line}\n"), 1)
}

/// F1, RED before PMMA-f: `db_url` under a serde alias was not a secret
/// path, so the raw file API served it in cleartext and flagged the file
/// editable.
#[tokio::test]
async fn get_config_files_masks_db_url_under_every_alias() {
    for alias in ["dbURL", "database_url", "databaseUrl"] {
        let (_dir, state, base, server) = on_disk(|_| {}).await;
        let path = state.config.desired().config.config_path.clone();
        let content = with_storage_line(&disk(&state), &format!("{alias} = \"postgres://u:{PLAIN}@h/db\""));
        std::fs::write(&path, content).expect("test: write alias");

        let (status, body) = call(
            reqwest::Method::GET,
            &format!("{base}/api/config/files"),
            Some(TOKEN),
            None,
        )
        .await;
        assert_eq!(status, 200, "unexpected response: {body}");
        assert!(!body.contains(PLAIN), "{alias} leaked through the raw file API: {body}");
        let files: serde_json::Value = serde_json::from_str(&body).expect("test: json");
        let main = files.get(0).expect("test: config.toml listed");
        assert_eq!(main.get("redacted"), Some(&serde_json::json!(true)), "{alias}");
        server.abort();
    }
}

/// F1, RED before PMMA-f: with encryption on, a plaintext `db_url` under
/// an alias was accepted by the raw PUT and stored in cleartext.
#[tokio::test]
async fn put_config_file_refuses_a_plaintext_db_url_under_an_alias() {
    for alias in ["dbURL", "database_url", "databaseUrl"] {
        let (_dir, state, base, server) = on_disk(|_| {}).await;
        let before_disk = disk(&state);
        let content = with_storage_line(&before_disk, &format!("{alias} = \"postgres://u:{PLAIN}@h/db\""));
        let (status, body) = put_file(&base, "config.toml", &content).await;
        assert_eq!(status, 400, "{alias}: unexpected response: {body}");
        assert!(!body.contains(PLAIN), "{alias}: {body}");
        assert!(body.contains(alias), "the refusal must name the path: {body}");
        assert_eq!(disk(&state), before_disk);
        server.abort();
    }
}

/// A config whose stored route key and paired token are the literal mask,
/// as the pre-A-4 `GET`→`POST` round trip left them.
async fn with_stored_masks() -> (tempfile::TempDir, AppState, String, tokio::task::JoinHandle<()>) {
    on_disk(|config| {
        config.model_routes = vec![route("openrouter", Some("***"))];
        config.gateway.paired_tokens = vec!["***".to_string()];
    })
    .await
}

/// F2, RED before PMMA-f: an unrelated change was refused because of a
/// mask stored earlier, with a message blaming the request's array.
/// After: still refused (nothing stored, nothing activated), but the error
/// names the stored slots and the way to repair them.
#[tokio::test]
async fn post_config_names_a_pre_existing_stored_mask_and_writes_nothing() {
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = with_stored_masks().await;
    let before_disk = disk(&state);
    let before_generation = state.config.active_generation_id();

    let (status, body) = post_config(&base, serde_json::json!({"default_temperature": 0.9})).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(
        body.contains("already holds"),
        "the error must say the mask is stored: {body}"
    );
    assert!(body.contains("model_routes[0].api_key"), "{body}");
    assert!(body.contains("gateway.paired_tokens[0]"), "{body}");
    assert!(body.contains("PUT /api/config/secrets"), "{body}");
    assert!(
        !body.contains("Secret value in array"),
        "must not blame the request: {body}"
    );
    assert_eq!(disk(&state), before_disk);
    assert_eq!(state.config.active_generation_id(), before_generation);
    server.abort();
}

// ── Configuration transactions (PMM-D) ───────────────────────────────

// ── SECRETS-OTHER: channel, gateway and MCP credentials ────────────────

fn telegram(bot_token: &str) -> crate::config::TelegramConfig {
    toml::from_str(&format!("bot_token = \"{bot_token}\"\nallowed_users = []\n")).expect("test: telegram config")
}

fn with_channel_and_mcp(config: &mut Config) {
    config.channels_config.telegram = Some(telegram("stored-telegram-token"));
    let server: crate::config::McpServerConfig =
        toml::from_str("command = \"mcp-local\"\nenv = { LOG_LEVEL = \"info\" }\n").expect("test: mcp server");
    config.mcp.servers.insert("local".into(), server);
}

/// `PUT /api/config/secrets?confirm_high_risk=true` with `If-Match`
/// naming the current revision: the confirmed retry of a `428`.
async fn put_secret_confirmed(base: &str, state: &AppState, body: serde_json::Value) -> (u16, String) {
    let revision = state.config.desired().source_revision.fingerprint_sha256.clone();
    put_secret_with(base, "?confirm_high_risk=true", Some(&revision), body).await
}

async fn put_secret_with(base: &str, query: &str, if_match: Option<&str>, body: serde_json::Value) -> (u16, String) {
    let client = reqwest::Client::builder().no_proxy().build().expect("test: client");
    let mut request = client
        .put(format!("{base}/api/config/secrets{query}"))
        .bearer_auth(TOKEN)
        .json(&body);
    if let Some(revision) = if_match {
        request = request.header("If-Match", format!("\"{revision}\""));
    }
    let response = request.send().await.expect("test: request");
    let status = response.status().as_u16();
    (status, response.text().await.expect("test: body"))
}

// ── CDP-04: the decision plane ─────────────────────────────────────────

// ── SECRETS-h (D-049) ──────────────────────────────────────────────────

// ── SECRETS-i (D-050) ──────────────────────────────────────────────────

// ── SECRETS-j (D-051) ──────────────────────────────────────────────────

mod credential_repair;

mod secret_confirmation;
