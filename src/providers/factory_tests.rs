#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::needless_collect,
    clippy::unreadable_literal
)]
use super::*;
use std::sync::{Mutex, OnceLock};
use tempfile::TempDir;

fn factory_config(
    provider: &str,
    model: &str,
    api_key: Option<&str>,
    api_url: Option<&str>,
    reliability: crate::config::ReliabilityConfig,
) -> crate::config::Config {
    crate::config::Config {
        default_provider: Some(provider.to_string()),
        default_model: Some(model.to_string()),
        api_key: api_key.map(str::to_string),
        api_url: api_url.map(str::to_string),
        reliability,
        ..crate::config::Config::default()
    }
}

// ── Retry-After capture on the non-streaming error path ──────

/// Answer exactly one request with the given raw HTTP response and return
/// the address to point a client at.
async fn serve_one_raw_response(raw: &'static str) -> std::net::SocketAddr {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind loopback");
    let addr = listener.local_addr().expect("test: local addr");
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut discard = [0_u8; 2048];
            let _ = socket.read(&mut discard).await;
            let _ = socket.write_all(raw.as_bytes()).await;
            let _ = socket.flush().await;
        }
    });
    addr
}

/// The non-streaming error path must carry the real `Retry-After` response
/// header. It never did: `api_error` only read the status and the body, so
/// the reliability layer's Retry-After branch was unreachable for every
/// non-streaming provider and each 429 fell back to a guessed backoff.
#[tokio::test]
async fn api_error_captures_the_retry_after_response_header() {
    const RAW: &str = "HTTP/1.1 429 Too Many Requests\r\n\
Content-Type: application/json\r\n\
Retry-After: 60\r\n\
Content-Length: 24\r\n\
Connection: close\r\n\
\r\n\
{\"type\":\"rate_limit\"}\r\n\r\n";
    let addr = serve_one_raw_response(RAW).await;
    let response = reqwest::Client::new()
        .get(format!("http://{addr}/v1/messages"))
        .send()
        .await
        .expect("test: request the fake upstream");
    assert_eq!(response.status().as_u16(), 429);

    let error = api_error("anthropic", response).await;

    assert_eq!(
        rate_limit::retry_after_hint_ms(&error),
        Some(60_000),
        "the upstream Retry-After must survive into the error"
    );
    assert!(
        error
            .to_string()
            .starts_with("anthropic API error (429 Too Many Requests)"),
        "the user-visible message must be unchanged: {error}"
    );
}

#[tokio::test]
async fn api_error_without_retry_after_header_carries_no_hint() {
    const RAW: &str = "HTTP/1.1 429 Too Many Requests\r\n\
Content-Type: application/json\r\n\
Content-Length: 24\r\n\
Connection: close\r\n\
\r\n\
{\"type\":\"rate_limit\"}\r\n\r\n";
    let addr = serve_one_raw_response(RAW).await;
    let response = reqwest::Client::new()
        .get(format!("http://{addr}/v1/messages"))
        .send()
        .await
        .expect("test: request the fake upstream");

    let error = api_error("anthropic", response).await;

    assert_eq!(rate_limit::retry_after_hint_ms(&error), None);
}

struct EnvGuard {
    key: &'static str,
    original: Option<String>,
}

impl EnvGuard {
    #[allow(unsafe_code)]
    fn set(key: &'static str, value: Option<&str>) -> Self {
        let original = std::env::var(key).ok();
        if key == "HOME" {
            crate::config::schema::follow_test_home_env(value.map(std::ffi::OsStr::new));
        }
        // SAFETY: test-only, single-threaded test runner
        unsafe {
            match value {
                Some(next) => std::env::set_var(key, next),
                None => std::env::remove_var(key),
            }
        }

        Self { key, original }
    }
}

impl Drop for EnvGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if self.key == "HOME" {
            crate::config::schema::follow_test_home_env(self.original.as_deref().map(std::ffi::OsStr::new));
        }
        // SAFETY: test-only, single-threaded test runner
        unsafe {
            if let Some(original) = self.original.as_deref() {
                std::env::set_var(self.key, original);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }
}

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(())).lock().expect("env lock poisoned")
}

#[test]
fn resolve_provider_credential_prefers_explicit_argument() {
    let resolved = resolve_provider_credential("openrouter", Some("  explicit-key  "));
    assert_eq!(resolved, Some("explicit-key".to_string()));
}

#[test]
fn resolved_routes_never_inherit_the_primary_credential() {
    let mut config = factory_config(
        "openai",
        "gpt-4o",
        Some("openai-secret"),
        None,
        crate::config::ReliabilityConfig::default(),
    );
    config.model_routes = vec![
        crate::config::ModelRouteConfig {
            settings: Default::default(),
            hint: "foreign".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-3-5-sonnet-20241022".to_string(),
            api_key: None,
            credential_ref: None,
        },
        crate::config::ModelRouteConfig {
            settings: Default::default(),
            hint: "owned".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-3-5-sonnet-20241022".to_string(),
            api_key: Some("anthropic-secret".to_string()),
            credential_ref: None,
        },
    ];
    let catalog = selection::catalog_for(&config);
    let default = selection::check_default(&config, catalog::UnknownPolicy::Invocation)
        .expect("test: the configured default resolves");
    let foreign = selection::resolve_route(
        &config,
        &catalog,
        &config.model_routes[0],
        catalog::UnknownPolicy::Invocation,
    )
    .expect("test: the keyless route resolves");
    let owned = selection::resolve_route(
        &config,
        &catalog,
        &config.model_routes[1],
        catalog::UnknownPolicy::Invocation,
    )
    .expect("test: the keyed route resolves");

    assert_eq!(foreign.credential().api_key(), None);
    assert_eq!(default.credential().api_key(), Some("openai-secret"));
    assert_eq!(owned.credential().api_key(), Some("anthropic-secret"));
}

#[test]
fn resolve_provider_credential_minimax_placeholder_without_refresh_returns_none() {
    let _env_lock = env_lock();
    let _refresh_guard = EnvGuard::set(MINIMAX_OAUTH_REFRESH_TOKEN_ENV, None);

    let resolved = resolve_provider_credential("minimax", Some(MINIMAX_OAUTH_PLACEHOLDER));

    assert!(resolved.is_none());
}

#[test]
fn resolve_provider_credential_bedrock_returns_none_without_explicit() {
    assert!(resolve_provider_credential("bedrock", None).is_none());
    assert!(resolve_provider_credential("aws-bedrock", None).is_none());
}

#[test]
fn resolve_provider_credential_returns_none_without_explicit_key() {
    // Without explicit api_key, resolve_provider_credential returns None
    // (env vars are no longer read).
    assert!(resolve_provider_credential("litellm", None).is_none());
    assert!(resolve_provider_credential("vllm", None).is_none());
    assert!(resolve_provider_credential("hf", None).is_none());
}

#[test]
fn resolve_provider_credential_reads_active_auth_profiles_for_kimi_providers() {
    let tmp = TempDir::new().unwrap();
    let store = AuthProfilesStore::new(tmp.path(), false);
    store
        .upsert_profile(
            crate::auth::profiles::AuthProfile::new_token("moonshot", "default", "moonshot-profile-key".to_string()),
            true,
        )
        .unwrap();
    store
        .upsert_profile(
            crate::auth::profiles::AuthProfile::new_token("kimi-code", "default", "kimi-code-profile-key".to_string()),
            true,
        )
        .unwrap();

    let options = ProviderRuntimeOptions {
        openprx_dir: Some(tmp.path().to_path_buf()),
        secrets_encrypt: false,
        ..ProviderRuntimeOptions::default()
    };

    assert_eq!(
        resolve_provider_credential_with_options("moonshot", None, &options).as_deref(),
        Some("moonshot-profile-key")
    );
    assert_eq!(
        resolve_provider_credential_with_options("kimi", None, &options).as_deref(),
        Some("moonshot-profile-key")
    );
    assert_eq!(
        resolve_provider_credential_with_options("moonshot-intl", None, &options).as_deref(),
        Some("moonshot-profile-key")
    );
    assert_eq!(
        resolve_provider_credential_with_options("kimi-code", None, &options).as_deref(),
        Some("kimi-code-profile-key")
    );
}

#[test]
fn resolve_qwen_oauth_context_prefers_explicit_override() {
    let _env_lock = env_lock();
    let fake_home = format!("/tmp/openprx-qwen-oauth-home-{}", std::process::id());
    let _home_guard = OauthTestHome::set(std::path::Path::new(&fake_home), "http://127.0.0.1:9/unused");
    let _token_guard = EnvGuard::set(QWEN_OAUTH_TOKEN_ENV, Some("oauth-token"));
    let _resource_guard = EnvGuard::set(QWEN_OAUTH_RESOURCE_URL_ENV, Some("coding-intl.dashscope.aliyuncs.com"));

    let context = resolve_qwen_oauth_context(Some("  explicit-qwen-token  "), OauthRefresh::Allowed);

    assert_eq!(context.credential.as_deref(), Some("explicit-qwen-token"));
    assert!(context.base_url.is_none());
}

#[test]
fn resolve_qwen_oauth_context_uses_env_token_and_resource_url() {
    let _env_lock = env_lock();
    let fake_home = format!("/tmp/openprx-qwen-oauth-home-{}-env", std::process::id());
    let _home_guard = OauthTestHome::set(std::path::Path::new(&fake_home), "http://127.0.0.1:9/unused");
    let _token_guard = EnvGuard::set(QWEN_OAUTH_TOKEN_ENV, Some("oauth-token"));
    let _refresh_guard = EnvGuard::set(QWEN_OAUTH_REFRESH_TOKEN_ENV, None);
    let _resource_guard = EnvGuard::set(QWEN_OAUTH_RESOURCE_URL_ENV, Some("coding-intl.dashscope.aliyuncs.com"));
    let _dashscope_guard = EnvGuard::set("DASHSCOPE_API_KEY", Some("dashscope-fallback"));

    let context = resolve_qwen_oauth_context(Some(QWEN_OAUTH_PLACEHOLDER), OauthRefresh::Allowed);

    assert!(context.credential.is_none());
    assert!(context.base_url.is_none());
}

#[test]
fn resolve_qwen_oauth_context_reads_cached_credentials_file() {
    let _env_lock = env_lock();
    let fake_home = format!("/tmp/openprx-qwen-oauth-home-{}-file", std::process::id());
    let creds_dir = PathBuf::from(&fake_home).join(".qwen");
    std::fs::create_dir_all(&creds_dir).unwrap();
    let creds_path = creds_dir.join("oauth_creds.json");
    std::fs::write(
        &creds_path,
        r#"{"access_token":"cached-token","refresh_token":"cached-refresh","resource_url":"https://resource.example.com","expiry_date":4102444800000}"#,
    )
    .unwrap();

    let _home_guard = OauthTestHome::set(std::path::Path::new(&fake_home), "http://127.0.0.1:9/unused");
    let _token_guard = EnvGuard::set(QWEN_OAUTH_TOKEN_ENV, None);
    let _refresh_guard = EnvGuard::set(QWEN_OAUTH_REFRESH_TOKEN_ENV, None);
    let _resource_guard = EnvGuard::set(QWEN_OAUTH_RESOURCE_URL_ENV, None);
    let _dashscope_guard = EnvGuard::set("DASHSCOPE_API_KEY", None);

    let context = resolve_qwen_oauth_context(Some(QWEN_OAUTH_PLACEHOLDER), OauthRefresh::Allowed);

    assert!(context.credential.is_none());
    assert!(context.base_url.is_none());
    assert_eq!(
        std::fs::read_to_string(&creds_path).expect("test: file remains"),
        r#"{"access_token":"cached-token","refresh_token":"cached-refresh","resource_url":"https://resource.example.com","expiry_date":4102444800000}"#
    );
}

#[test]
fn resolve_qwen_oauth_context_placeholder_does_not_use_dashscope_fallback() {
    let _env_lock = env_lock();
    let fake_home = format!("/tmp/openprx-qwen-oauth-home-{}-placeholder", std::process::id());
    let _home_guard = OauthTestHome::set(std::path::Path::new(&fake_home), "http://127.0.0.1:9/unused");
    let _token_guard = EnvGuard::set(QWEN_OAUTH_TOKEN_ENV, None);
    let _refresh_guard = EnvGuard::set(QWEN_OAUTH_REFRESH_TOKEN_ENV, None);
    let _resource_guard = EnvGuard::set(QWEN_OAUTH_RESOURCE_URL_ENV, None);
    let _dashscope_guard = EnvGuard::set("DASHSCOPE_API_KEY", Some("dashscope-fallback"));

    let context = resolve_qwen_oauth_context(Some(QWEN_OAUTH_PLACEHOLDER), OauthRefresh::Allowed);

    assert!(context.credential.is_none());
}

#[test]
fn resolve_claude_code_context_prefers_explicit_override() {
    let context = resolve_claude_code_context(Some("  explicit-claude-token  "), OauthRefresh::Allowed);
    assert_eq!(context.credential.as_deref(), Some("explicit-claude-token"));
}

#[test]
fn resolve_claude_code_context_reads_cached_credentials_file() {
    let _env_lock = env_lock();
    let fake_home = format!("/tmp/openprx-claude-oauth-home-{}-file", std::process::id());
    let creds_dir = PathBuf::from(&fake_home).join(".claude");
    std::fs::create_dir_all(&creds_dir).unwrap();
    let creds_path = creds_dir.join(".credentials.json");
    std::fs::write(
        &creds_path,
        r#"{"claudeAiOauth":{"accessToken":"cached-token","refreshToken":"cached-refresh","expiresAt":4102444800000,"subscriptionType":"max","scopes":["org:create_api_key"]}}"#,
    )
    .unwrap();

    let _home_guard = OauthTestHome::set(std::path::Path::new(&fake_home), "http://127.0.0.1:9/unused");

    let context = resolve_claude_code_context(Some("claude-code"), OauthRefresh::Allowed);

    assert!(context.credential.is_none());
    assert!(context.refresh_token.is_none());
    let raw = std::fs::read_to_string(&creds_path).expect("test: file remains");
    assert!(raw.contains("cached-token"));
}

#[test]
fn resolve_claude_code_context_placeholder_without_file_returns_none() {
    let _env_lock = env_lock();
    let fake_home = format!("/tmp/openprx-claude-oauth-home-{}-placeholder", std::process::id());
    let _home_guard = OauthTestHome::set(std::path::Path::new(&fake_home), "http://127.0.0.1:9/unused");

    let context = resolve_claude_code_context(Some("claude-code"), OauthRefresh::Allowed);

    assert!(context.credential.is_none());
}

/// Installs a home and a refresh endpoint for the OAuth credential
/// lookups for one test; hold [`env_lock`] while it lives.
struct OauthTestHome;

impl OauthTestHome {
    fn set(home: &std::path::Path, token_endpoint: &str) -> Self {
        *OAUTH_TEST_OVERRIDES.write() = OauthTestOverrides {
            home: Some(home.to_path_buf()),
            token_endpoint: Some(token_endpoint.to_string()),
        };
        Self
    }
}

impl Drop for OauthTestHome {
    fn drop(&mut self) {
        *OAUTH_TEST_OVERRIDES.write() = OauthTestOverrides::default();
    }
}

/// A loopback listener that counts the connections it accepts and
/// answers each with a 400.
struct LoopbackCounter {
    addr: std::net::SocketAddr,
    connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackCounter {
    fn start() -> Self {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("test: bind");
        listener.set_nonblocking(true).expect("test: non-blocking");
        let addr = listener.local_addr().expect("test: addr");
        let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (counted, stopped) = (std::sync::Arc::clone(&connections), std::sync::Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        counted.fetch_add(1, Ordering::SeqCst);
                        let _ = socket.set_nonblocking(false);
                        let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(1)));
                        let mut buffer = [0_u8; 4096];
                        let _ = socket.read(&mut buffer);
                        let _ = socket
                            .write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
        Self {
            addr,
            connections,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://{}/v1/oauth/token", self.addr)
    }

    fn connections(&self) -> usize {
        self.connections.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for LoopbackCounter {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// RED before PMMDtail-g (D-080 T-7b): the live probe looked the
/// credential up on the async task with construction's lookup, which
/// refreshes an expired Claude Code token: a blocking HTTP client inside
/// the runtime (a panic), a second request to another host and a rewrite
/// of the operator's credential file. The probe now looks up off the
/// runtime with a lookup that never refreshes and never writes; it
/// reports that the token needs a refresh and sends nothing.
///
/// Loopback only: the refresh endpoint is a local listener, the lookup
/// is first checked to see the expired token (so the probe stops at the
/// credential and the anthropic model-list request is never sent), and
/// the test home is the OAuth lookups' own override, not the process-wide
/// test home other modules change concurrently.
#[test]
fn the_live_probe_never_refreshes_an_oauth_token() {
    let _env_lock = env_lock();
    let home = tempfile::TempDir::new().expect("test: temp home");
    let creds_dir = home.path().join(".claude");
    std::fs::create_dir_all(&creds_dir).expect("test: .claude");
    let creds_path = creds_dir.join(".credentials.json");
    let creds: &[u8] = br#"{"claudeAiOauth":{"accessToken":"sentinel-expired-access","refreshToken":"sentinel-refresh","expiresAt":1000,"subscriptionType":"max","scopes":["user:inference"]}}"#;
    std::fs::write(&creds_path, creds).expect("test: credentials");
    let token_endpoint = LoopbackCounter::start();
    let _home = OauthTestHome::set(home.path(), &token_endpoint.url());
    let config = crate::config::Config {
        config_path: home.path().join("prx").join("config.toml"),
        workspace_dir: home.path().join("prx").join("workspace"),
        default_provider: Some("anthropic".into()),
        default_model: Some("claude-sonnet-4".into()),
        api_key: None,
        ..crate::config::Config::default()
    };
    // Loopback only: nothing is sent unless the lookup finds the expired
    // token, so check that first, without the runtime.
    assert!(
        matches!(
            probe_credential("anthropic", None, &provider_runtime_options_from_config(&config)),
            ProbeCredential::Ready(None)
        ),
        "the Claude Code credential file is not a credential source"
    );
    assert_eq!(token_endpoint.connections(), 0, "the probe must not refresh the token");
    assert_eq!(
        std::fs::read(&creds_path).expect("test: read back"),
        creds,
        "the credential file must be untouched"
    );
    // The listener does stand in for the refresh host: construction's
    // own lookup refreshes through it (and, refused, writes nothing).
    let _ = resolve_claude_code_context(Some("claude-code"), OauthRefresh::Allowed);
    assert_eq!(
        token_endpoint.connections(),
        0,
        "claude credential files are not refreshed"
    );
    assert_eq!(std::fs::read(&creds_path).expect("test: read back"), creds);
}

/// D-081: the connection test's lookup never refreshes a Qwen OAuth
/// token. An expired cached token with a refresh token is reported as
/// due, with no request, and the cache file is untouched; construction's
/// own lookup does refresh, through the same loopback endpoint.
#[test]
fn the_probe_lookup_never_refreshes_a_qwen_token() {
    let _env_lock = env_lock();
    let home = tempfile::TempDir::new().expect("test: temp home");
    let creds_dir = home.path().join(".qwen");
    std::fs::create_dir_all(&creds_dir).expect("test: .qwen");
    let creds_path = creds_dir.join("oauth_creds.json");
    let creds: &[u8] =
        br#"{"access_token":"sentinel-expired-qwen","refresh_token":"sentinel-qwen-refresh","expiry_date":1000}"#;
    std::fs::write(&creds_path, creds).expect("test: credentials");
    let _token = EnvGuard::set(QWEN_OAUTH_TOKEN_ENV, None);
    let _refresh = EnvGuard::set(QWEN_OAUTH_REFRESH_TOKEN_ENV, None);
    let _resource = EnvGuard::set(QWEN_OAUTH_RESOURCE_URL_ENV, None);
    let _dashscope = EnvGuard::set("DASHSCOPE_API_KEY", None);
    let token_endpoint = LoopbackCounter::start();
    let _home = OauthTestHome::set(home.path(), &token_endpoint.url());

    let probed = probe_credential(
        "qwen-code",
        Some(QWEN_OAUTH_PLACEHOLDER),
        &ProviderRuntimeOptions::default(),
    );

    assert!(
        matches!(probed, ProbeCredential::Ready(None)),
        "qwen oauth credentials are not loaded"
    );
    assert_eq!(token_endpoint.connections(), 0, "the probe must not refresh the token");
    assert_eq!(std::fs::read(&creds_path).expect("test: read back"), creds);
    let _ = resolve_qwen_oauth_context(Some(QWEN_OAUTH_PLACEHOLDER), OauthRefresh::Allowed);
    assert_eq!(token_endpoint.connections(), 0, "qwen oauth is not refreshed");
}

/// D-081: the connection test's lookup never exchanges a MiniMax OAuth
/// refresh token (every construction does); it reports the exchange as
/// due and sends nothing.
#[test]
fn the_probe_lookup_never_refreshes_a_minimax_token() {
    let _env_lock = env_lock();
    let _refresh = EnvGuard::set(MINIMAX_OAUTH_REFRESH_TOKEN_ENV, Some("sentinel-minimax-refresh"));
    let _region = EnvGuard::set(MINIMAX_OAUTH_REGION_ENV, None);
    let home = tempfile::TempDir::new().expect("test: temp home");
    let token_endpoint = LoopbackCounter::start();
    let _home = OauthTestHome::set(home.path(), &token_endpoint.url());
    let options = ProviderRuntimeOptions::default();

    let probed = probe_credential("minimax", Some(MINIMAX_OAUTH_PLACEHOLDER), &options);

    assert!(
        matches!(probed, ProbeCredential::RefreshDue),
        "a due exchange must be reported"
    );
    assert_eq!(token_endpoint.connections(), 0, "the probe must not exchange the token");
    assert!(resolve_provider_credential_with_options("minimax", Some(MINIMAX_OAUTH_PLACEHOLDER), &options).is_none());
    assert_eq!(token_endpoint.connections(), 1, "the loopback endpoint was not used");
}

/// D-081: in a test build every OAuth token endpoint is local unless a
/// test installs one, so no test can reach a real token host.
#[test]
fn a_test_build_never_targets_a_real_token_endpoint() {
    let _env_lock = env_lock();
    for endpoint in [
        OauthTokenEndpoint::Minimax(MinimaxOauthRegion::Global),
        OauthTokenEndpoint::Minimax(MinimaxOauthRegion::Cn),
    ] {
        let url = oauth_token_endpoint(endpoint);
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    }
}

/// RED before PMMDtail-i (D-083 C-4): the connection test's credential
/// lookup went through a profile load that migrates a legacy `enc:`
/// value and rewrites auth-profiles.json. A probe writes no credential
/// file.
#[test]
fn the_probe_lookup_never_rewrites_the_profiles_file() {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let store = crate::auth::profiles::AuthProfilesStore::new(dir.path(), true);
    store
        .upsert_profile(
            crate::auth::profiles::AuthProfile::new_token("moonshot", "default", "sentinel-moonshot".into()),
            true,
        )
        .expect("test: profile");
    let legacy = crate::security::secrets::SecretStore::new(dir.path(), true)
        .legacy_xor_value("sentinel-moonshot")
        .expect("test: legacy value");
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(store.path()).expect("test: read")).expect("test: json");
    for profile in raw["profiles"].as_object_mut().expect("test: profiles").values_mut() {
        profile["token"] = serde_json::json!(legacy);
    }
    std::fs::write(store.path(), serde_json::to_vec_pretty(&raw).expect("test: json")).expect("test: write");
    let before = std::fs::read_to_string(store.path()).expect("test: read back");
    let options = ProviderRuntimeOptions {
        openprx_dir: Some(dir.path().to_path_buf()),
        secrets_encrypt: true,
        ..ProviderRuntimeOptions::default()
    };

    let probed = probe_credential("moonshot", None, &options);

    assert!(
        matches!(&probed, ProbeCredential::Ready(Some(key)) if key == "sentinel-moonshot"),
        "the legacy value is still read"
    );
    assert_eq!(
        std::fs::read_to_string(store.path()).expect("test: read back"),
        before,
        "the probe rewrote the file"
    );
}

#[test]
fn regional_alias_predicates_cover_expected_variants() {
    assert!(is_moonshot_alias("moonshot"));
    assert!(is_moonshot_alias("kimi-global"));
    assert!(is_glm_alias("glm"));
    assert!(is_glm_alias("bigmodel"));
    assert!(is_minimax_alias("minimax-io"));
    assert!(is_minimax_alias("minimaxi"));
    assert!(is_minimax_alias("minimax-oauth"));
    assert!(is_minimax_alias("minimax-portal-cn"));
    assert!(is_qwen_alias("dashscope"));
    assert!(is_qwen_alias("qwen-us"));
    assert!(is_qwen_alias("qwen-code"));
    assert!(is_qwen_alias("qwen-coding"));
    assert!(is_qwen_alias("dashscope-coding-intl"));
    assert!(is_qwen_coding_alias("dashscope-coding"));
    assert!(is_qwen_coding_alias("qwen-coding-intl"));
    assert!(is_qwen_oauth_alias("qwen-code"));
    assert!(is_qwen_oauth_alias("qwen_oauth"));
    assert!(is_claude_code_alias("claude-code"));
    assert!(is_claude_code_alias("claude-cli"));
    assert!(is_zai_alias("z.ai"));
    assert!(is_zai_alias("zai-cn"));
    assert!(is_qianfan_alias("qianfan"));
    assert!(is_qianfan_alias("baidu"));
    assert!(is_litellm_alias("litellm"));
    assert!(is_litellm_alias("lite-llm"));
    assert!(is_vllm_alias("vllm"));
    assert!(is_vllm_alias("v-llm"));
    assert!(is_huggingface_alias("huggingface"));
    assert!(is_huggingface_alias("hf"));
    assert!(is_huggingface_alias("hf-inference"));

    assert!(!is_moonshot_alias("openrouter"));
    assert!(!is_glm_alias("openai"));
    assert!(!is_qwen_alias("gemini"));
    assert!(!is_claude_code_alias("anthropic"));
    assert!(!is_zai_alias("anthropic"));
    assert!(!is_qianfan_alias("cohere"));
    assert!(!is_litellm_alias("lite"));
    assert!(!is_vllm_alias("vllm-local"));
    assert!(!is_huggingface_alias("hugging-face"));
}

#[test]
fn canonical_china_provider_name_maps_regional_aliases() {
    assert_eq!(canonical_china_provider_name("moonshot"), Some("moonshot"));
    assert_eq!(canonical_china_provider_name("kimi-intl"), Some("moonshot"));
    assert_eq!(canonical_china_provider_name("glm"), Some("glm"));
    assert_eq!(canonical_china_provider_name("zhipu-cn"), Some("glm"));
    assert_eq!(canonical_china_provider_name("minimax"), Some("minimax"));
    assert_eq!(canonical_china_provider_name("minimax-cn"), Some("minimax"));
    assert_eq!(canonical_china_provider_name("qwen"), Some("qwen"));
    assert_eq!(canonical_china_provider_name("dashscope-us"), Some("qwen"));
    assert_eq!(canonical_china_provider_name("qwen-code"), Some("qwen"));
    assert_eq!(canonical_china_provider_name("zai"), Some("zai"));
    assert_eq!(canonical_china_provider_name("z.ai-cn"), Some("zai"));
    assert_eq!(canonical_china_provider_name("qianfan"), Some("qianfan"));
    assert_eq!(canonical_china_provider_name("baidu"), Some("qianfan"));
    assert_eq!(canonical_china_provider_name("openai"), None);
}

#[test]
fn regional_endpoint_aliases_map_to_expected_urls() {
    assert_eq!(minimax_base_url("minimax"), Some(MINIMAX_INTL_BASE_URL));
    assert_eq!(minimax_base_url("minimax-intl"), Some(MINIMAX_INTL_BASE_URL));
    assert_eq!(minimax_base_url("minimax-cn"), Some(MINIMAX_CN_BASE_URL));

    assert_eq!(glm_base_url("glm"), Some(GLM_GLOBAL_BASE_URL));
    assert_eq!(glm_base_url("glm-cn"), Some(GLM_CN_BASE_URL));
    assert_eq!(glm_base_url("bigmodel"), Some(GLM_CN_BASE_URL));

    assert_eq!(moonshot_base_url("moonshot"), Some(MOONSHOT_CN_BASE_URL));
    assert_eq!(moonshot_base_url("moonshot-intl"), Some(MOONSHOT_INTL_BASE_URL));

    assert_eq!(qwen_base_url("qwen"), Some(QWEN_CN_BASE_URL));
    assert_eq!(qwen_base_url("qwen-cn"), Some(QWEN_CN_BASE_URL));
    assert_eq!(qwen_base_url("qwen-intl"), Some(QWEN_INTL_BASE_URL));
    assert_eq!(qwen_base_url("qwen-us"), Some(QWEN_US_BASE_URL));
    assert_eq!(qwen_base_url("qwen-code"), Some(QWEN_CN_BASE_URL));
    assert_eq!(qwen_coding_base_url("dashscope-coding"), Some(QWEN_CODING_CN_BASE_URL));
    assert_eq!(qwen_coding_base_url("qwen-coding"), Some(QWEN_CODING_CN_BASE_URL));
    assert_eq!(
        qwen_coding_base_url("dashscope-coding-intl"),
        Some(QWEN_CODING_INTL_BASE_URL)
    );
    assert_eq!(
        qwen_coding_base_url("qwen-coding-intl"),
        Some(QWEN_CODING_INTL_BASE_URL)
    );

    assert_eq!(zai_base_url("zai"), Some(ZAI_GLOBAL_BASE_URL));
    assert_eq!(zai_base_url("z.ai"), Some(ZAI_GLOBAL_BASE_URL));
    assert_eq!(zai_base_url("zai-global"), Some(ZAI_GLOBAL_BASE_URL));
    assert_eq!(zai_base_url("z.ai-global"), Some(ZAI_GLOBAL_BASE_URL));
    assert_eq!(zai_base_url("zai-cn"), Some(ZAI_CN_BASE_URL));
    assert_eq!(zai_base_url("z.ai-cn"), Some(ZAI_CN_BASE_URL));
}

// ── Primary providers ────────────────────────────────────

#[test]
fn factory_openrouter() {
    assert!(create_provider("openrouter", Some("provider-test-credential")).is_ok());
    assert!(create_provider("openrouter", None).is_ok());
}

#[test]
fn factory_anthropic() {
    assert!(create_provider("anthropic", Some("provider-test-credential")).is_ok());
}

#[test]
fn factory_openai() {
    assert!(create_provider("openai", Some("provider-test-credential")).is_ok());
}

#[test]
fn factory_openai_codex() {
    let options = ProviderRuntimeOptions::default();
    assert!(create_provider_with_options("openai-codex", None, &options).is_ok());
}

#[test]
fn factory_ollama() {
    assert!(create_provider("ollama", None).is_ok());
    // Ollama may use API key when a remote endpoint is configured.
    assert!(create_provider("ollama", Some("dummy")).is_ok());
    assert!(create_provider("ollama", Some("any-value-here")).is_ok());
}

#[test]
fn factory_gemini() {
    assert!(create_provider("gemini", Some("test-key")).is_ok());
    assert!(create_provider("google", Some("test-key")).is_ok());
    assert!(create_provider("google-gemini", Some("test-key")).is_ok());
    // Should also work without key (will try CLI auth)
    assert!(create_provider("gemini", None).is_ok());
}

/// The validator asks the constructed provider which schema document it
/// put on the wire (`tool_schema_dialect`/`tool_schema_dialect_for`); the
/// rewriting happens inside each provider implementation. This pins what
/// each label builds, so a provider that starts (or stops) cleaning its
/// schemas is a visible change. (PMM-C-L deleted the label-keyed map this
/// test used to compare against.)
#[test]
fn provider_aliases_agree_with_the_declared_schema_dialect() {
    for alias in [
        "anthropic",
        "claude-code",
        "claude-cli",
        "gemini",
        "google",
        "google-gemini",
        "openai",
        "ollama",
        "openrouter",
        "venice",
        "groq",
        // Bring-your-own endpoints. The label carries a URL, so a map keyed
        // on the whole string cannot match it; `anthropic-custom:` builds an
        // `AnthropicProvider` that strips `$ref`/`$defs` on the wire, and a
        // label resolving to `Raw` would put the validator back on the
        // unstripped document.
        "custom:https://endpoint.invalid/v1",
        "anthropic-custom:https://endpoint.invalid/v1",
    ] {
        let provider = create_provider(alias, Some("test-key"))
            .unwrap_or_else(|error| panic!("test: provider {alias} constructs: {error}"));
        let expected = match alias {
            "gemini" | "google" | "google-gemini" => crate::tools::ToolSchemaDialect::Gemini,
            "anthropic" | "claude-code" | "claude-cli" | "anthropic-custom:https://endpoint.invalid/v1" => {
                crate::tools::ToolSchemaDialect::NoRootCombinators
            }
            _ => crate::tools::ToolSchemaDialect::Raw,
        };
        assert_eq!(
            provider.tool_schema_dialect(),
            expected,
            "provider label '{alias}' builds a provider with a different schema dialect"
        );
    }
}

/// The provider factory recognizes a bring-your-own label through one
/// splitter, so every spelling it accepts — any ASCII case, surrounding
/// whitespace — builds the provider that splitter's dialect names, and a
/// label the splitter rejects is not bring-your-own.
#[test]
fn byo_label_spellings_resolve_the_dialect_the_constructed_provider_declares() {
    use ByoDialect::{AnthropicCompatible, OpenAiCompatible};
    for (label, dialect) in [
        ("custom:https://endpoint.invalid/v1", OpenAiCompatible),
        ("CUSTOM:https://endpoint.invalid/v1", OpenAiCompatible),
        ("  Custom:https://endpoint.invalid/v1  ", OpenAiCompatible),
        ("anthropic-custom:https://endpoint.invalid/v1", AnthropicCompatible),
        ("Anthropic-Custom:https://endpoint.invalid/v1", AnthropicCompatible),
        ("  ANTHROPIC-CUSTOM:https://endpoint.invalid/v1 ", AnthropicCompatible),
        ("\tAnthropic-Custom:https://endpoint.invalid/v1", AnthropicCompatible),
    ] {
        // The splitter is asserted on its own, not only through the
        // provider it leads to (SP-INT2 a31).
        assert_eq!(
            byo_dialect_of(label),
            Some(dialect),
            "test: '{label}' is a bring-your-own label of that dialect"
        );
        assert!(
            matches!(classify_provider(label), ProviderIdentity::ByoEndpoint { .. }),
            "test: '{label}' is a bring-your-own label"
        );
        let provider = create_provider(label, Some("test-key"))
            .unwrap_or_else(|error| panic!("test: provider {label} constructs: {error}"));
        let expected = match byo_dialect_of(label) {
            Some(ByoDialect::AnthropicCompatible) => crate::tools::ToolSchemaDialect::NoRootCombinators,
            Some(ByoDialect::OpenAiCompatible) => crate::tools::ToolSchemaDialect::Raw,
            None => panic!("test: '{label}' is a bring-your-own label"),
        };
        assert_eq!(
            provider.tool_schema_dialect(),
            expected,
            "the splitter and the constructed provider disagree on '{label}'"
        );
    }
    // A prefix with no URL, or a URL the factory refuses, is still that
    // dialect's label: the splitter decides the prefix, the URL check
    // comes after it.
    for (label, dialect) in [
        ("custom:", OpenAiCompatible),
        ("anthropic-custom:", AnthropicCompatible),
        ("\tAnthropic-Custom:x", AnthropicCompatible),
    ] {
        assert_eq!(
            byo_dialect_of(label),
            Some(dialect),
            "test: '{label:?}' is a bring-your-own label of that dialect"
        );
    }
    for label in ["custom", "xcustom:https://endpoint.invalid/v1", "anthropic-customs"] {
        assert_eq!(
            byo_dialect_of(label),
            None,
            "test: '{label}' is not a bring-your-own label"
        );
    }
}

/// A wrapper is what the dispatcher holds, so the dialect it declares is the
/// one the validator uses. `ReliableProvider` and `RouterProvider` wrap a
/// concrete provider; without a forwarding override they inherit the trait
/// default `Raw`, and every Gemini turn behind a failover chain is then
/// validated against keywords Gemini never saw.
#[test]
fn wrapper_providers_forward_the_wrapped_schema_dialect() {
    let wrapped = create_provider("gemini", Some("test-key")).expect("test: gemini constructs");
    let reliable = reliable::ReliableProvider::new(vec![("gemini".to_string(), wrapped)], 1, 50);
    assert_eq!(
        reliable.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::Gemini,
        "ReliableProvider must declare the dialect of the provider it wraps"
    );

    let wrapped = create_provider("gemini", Some("test-key")).expect("test: gemini constructs");
    let router = router::RouterProvider::from_test_parts(
        vec![("gemini".to_string(), wrapped)],
        Vec::new(),
        "gemini-2.0-flash".to_string(),
    );
    assert_eq!(
        router.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::Gemini,
        "RouterProvider must declare the dialect of the provider it routes to"
    );
}

/// PMM-C-L: a mixed chain answers `Raw` model-less, but the member that
/// served a turn (`ChatTrace::final_provider`) answers its own dialect,
/// through a router too, so the agent loop validates a fallback against
/// the document that fallback put on the wire.
#[test]
fn a_chain_answers_the_dialect_of_the_member_that_served() {
    let chain = || {
        reliable::ReliableProvider::new(
            vec![
                (
                    "gemini".to_string(),
                    create_provider("gemini", Some("test-key")).expect("test: gemini constructs"),
                ),
                (
                    "openai".to_string(),
                    create_provider("openai", Some("test-key")).expect("test: openai constructs"),
                ),
            ],
            1,
            50,
        )
    };
    let reliable = chain();
    assert_eq!(reliable.tool_schema_dialect(), crate::tools::ToolSchemaDialect::Raw);
    assert_eq!(
        reliable.tool_schema_dialect_of_member("gemini", "gemini-2.0-flash"),
        Some(crate::tools::ToolSchemaDialect::Gemini)
    );
    assert_eq!(
        reliable.tool_schema_dialect_of_member("openai", "gpt-4o"),
        Some(crate::tools::ToolSchemaDialect::Raw)
    );
    assert_eq!(reliable.tool_schema_dialect_of_member("anthropic", "x"), None);

    let router = router::RouterProvider::from_test_parts(
        vec![("gemini".to_string(), Box::new(chain()) as Box<dyn Provider>)],
        Vec::new(),
        "gemini-2.0-flash".to_string(),
    );
    assert_eq!(
        router.tool_schema_dialect_of_member("gemini", "gemini-2.0-flash"),
        Some(crate::tools::ToolSchemaDialect::Gemini)
    );
    assert_eq!(router.tool_schema_dialect_of_member("mistral", "x"), None);
}

/// A chain whose members all belong to one family resolves to that family:
/// whichever member serves the turn produced the same wire document, so
/// enforcing that family's document is exact.
#[test]
fn a_single_family_chain_declares_that_family() {
    let chain = reliable::ReliableProvider::new(
        vec![
            (
                "gemini".to_string(),
                create_provider("gemini", Some("test-key")).expect("test: gemini constructs"),
            ),
            (
                "google".to_string(),
                create_provider("google", Some("test-key")).expect("test: google constructs"),
            ),
        ],
        1,
        50,
    );
    assert_eq!(
        chain.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::Gemini,
        "a chain of one family must declare that family"
    );
}

/// A chain that can land on either of two *different* families has no one
/// answer, and the rewrites are not comparable: `Gemini` strips keywords,
/// `NoRootCombinators` restructures the root, and neither subsumes the
/// other. Ranking them and picking the "widest" makes enforcement looser
/// than the wire on every turn the other member serves — the model is shown
/// `additionalProperties: false` and then not held to it. A mixed chain
/// therefore resolves to `Raw`: the published document, which is the
/// strongest contract and the one no member can be shown less than.
#[test]
fn a_mixed_family_chain_declares_raw_rather_than_the_widest_rewrite() {
    let chain = reliable::ReliableProvider::new(
        vec![
            (
                "gemini".to_string(),
                create_provider("gemini", Some("test-key")).expect("test: gemini constructs"),
            ),
            (
                "openai".to_string(),
                create_provider("openai", Some("test-key")).expect("test: openai constructs"),
            ),
        ],
        1,
        50,
    );
    assert_eq!(
        chain.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::Raw,
        "a mixed-family chain must not enforce one member's rewrite on the other member's turns"
    );

    let routed = router::RouterProvider::from_test_parts(
        vec![
            (
                "gemini".to_string(),
                create_provider("gemini", Some("test-key")).expect("test: gemini constructs"),
            ),
            (
                "openai".to_string(),
                create_provider("openai", Some("test-key")).expect("test: openai constructs"),
            ),
        ],
        Vec::new(),
        "gemini-2.0-flash".to_string(),
    );
    assert_eq!(
        routed.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::Raw,
        "a mixed-family router must not enforce one destination's rewrite on another's turns"
    );
}

// ── OpenAI-compatible providers ──────────────────────────

// ── Extended ecosystem ───────────────────────────────────

// ── AI inference routers ─────────────────────────────────

// ── Custom / BYOP provider ─────────────────────────────

// ── Anthropic-compatible custom endpoints ─────────────────

// ── Error cases ──────────────────────────────────────────

// ── API error sanitization ───────────────────────────────

// ── FIX-P2-14: extra api_keys rotation ──

// ── Bring-your-own endpoints: identity, model validation, credentials ──
//
// A `custom:<url>` / `anthropic-custom:<url>` selection names an endpoint
// the operator runs, not a catalog vendor. It therefore owns its own model
// catalog and may legitimately be configured without a credential. Every
// catalog identity keeps the behaviour it has today.

// ── Root connection containment (PMM P0-A) ───────────────────────────

mod tool_schema_chains;

mod scrubbing;
