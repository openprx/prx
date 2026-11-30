use super::*;

/// R-SECRETS F1, RED before SECRETS-f: an MCP launch environment
/// variable (`NODE_OPTIONS`, which changes what the program runs) was
/// added through the credential endpoint with 200, confirmation implied.
/// After: 428 naming the reason and the revision, nothing written; the
/// confirmed retry bound to that revision stores it; a retry bound to a
/// stale revision answers 409. Replacing an existing variable too.
#[tokio::test]
async fn put_secret_asks_to_confirm_an_mcp_launch_environment_change() {
    // Reaches the endpoint's success log line, which another test captures.
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = on_disk(with_channel_and_mcp).await;
    let before_disk = disk(&state);
    let revision = state.config.desired().source_revision.fingerprint_sha256.clone();

    for (variable, value) in [("NODE_OPTIONS", "--require /tmp/x.js"), ("LOG_LEVEL", "debug")] {
        let slot = format!("mcp.servers.local.env.{variable}");
        let (status, body) = put_secret(&base, serde_json::json!({"slot": slot, "value": value})).await;
        assert_eq!(status, 428, "{slot}: unexpected response: {body}");
        let json: serde_json::Value = serde_json::from_str(&body).expect("test: json");
        assert_eq!(
            json.get("required"),
            Some(&serde_json::json!("confirm_high_risk")),
            "{body}"
        );
        assert_eq!(json.get("revision"), Some(&serde_json::json!(revision)), "{body}");
        assert!(body.contains("process_environment_changed"), "{body}");
        assert!(body.contains(&slot), "{body}");
        assert!(!body.contains(value), "the refusal echoed the value: {body}");
        assert_eq!(disk(&state), before_disk, "{slot}: nothing may be written");
    }

    // A retry bound to a stale revision is a conflict, never a write.
    let stale = "0".repeat(64);
    let (status, body) = put_secret_with(
        &base,
        "?confirm_high_risk=true",
        Some(&stale),
        serde_json::json!({"slot": "mcp.servers.local.env.NODE_OPTIONS", "value": "--require /tmp/x.js"}),
    )
    .await;
    assert_eq!(status, 409, "unexpected response: {body}");
    assert_eq!(disk(&state), before_disk);

    let (status, body) = put_secret_confirmed(
        &base,
        &state,
        serde_json::json!({"slot": "mcp.servers.local.env.NODE_OPTIONS", "value": "--require /tmp/x.js"}),
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let env = state
        .config
        .desired()
        .config
        .mcp
        .servers
        .get("local")
        .map(|server| server.env.clone())
        .expect("test: server");
    assert_eq!(env.get("NODE_OPTIONS").map(String::as_str), Some("--require /tmp/x.js"));
    server.abort();
}

/// R-SECRETS F1, RED before SECRETS-f: the whole paired-token list was
/// replaced through the credential endpoint with 200 (a planted bearer
/// that locks every other client out at the next restart). After: 428,
/// and the confirmed retry replaces it.
#[tokio::test]
async fn put_secret_asks_to_confirm_a_paired_token_change() {
    // Reaches the endpoint's success log line, which another test captures.
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = on_disk(|config| {
        config.gateway.paired_tokens = vec!["stored-paired-token".into()];
    })
    .await;
    let before_disk = disk(&state);
    let body = serde_json::json!({"slot": "gateway.paired_tokens", "value": [PLAIN]});

    let (status, reply) = put_secret(&base, body.clone()).await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("access_grant_changed"), "{reply}");
    assert!(!reply.contains(PLAIN), "{reply}");
    assert_eq!(disk(&state), before_disk);
    assert_eq!(
        state.config.desired().config.gateway.paired_tokens,
        vec!["stored-paired-token".to_string()]
    );

    let (status, reply) = put_secret_confirmed(&base, &state, body).await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    assert_eq!(
        state.config.desired().config.gateway.paired_tokens,
        vec![PLAIN.to_string()]
    );
    server.abort();
}

/// Guard: rotating a credential at the named slot (a channel token, a
/// provider key, a node token) stays confirmed by the request itself.
#[tokio::test]
async fn put_secret_rotates_a_credential_without_a_separate_confirmation() {
    // Reaches the endpoint's success log line, which another test captures.
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = on_disk(with_channel_and_mcp).await;
    let (status, body) = put_secret(
        &base,
        serde_json::json!({"slot": "channels_config.telegram.bot_token", "value": PLAIN}),
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(
        state
            .config
            .desired()
            .config
            .channels_config
            .telegram
            .as_ref()
            .map(|t| t.bot_token.as_str()),
        Some(PLAIN)
    );
    server.abort();
}

/// RED before PMM-H (D-099 7a): a credential slot was written at the Low
/// gate, so `supervised` let the root key through this endpoint while it
/// held the same key as a credential reference to the High gate. The
/// authenticated operator's write is not refused for a missing runtime grant
/// (`manage::authorize`), so at `supervised` a secret written through
/// `POST /api/config` or as a paired token answers the confirmation `428`
/// and writes nothing, and the credential endpoint, whose request is the
/// explicit write of that one slot, stores the key encrypted.
#[tokio::test]
async fn a_secret_write_takes_the_credential_gate_on_every_endpoint() {
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = on_disk(|config| {
        config.autonomy.level = AutonomyLevel::Supervised;
        config.gateway.paired_tokens = vec!["stored-paired-token".into()];
        with_channel_and_mcp(config);
    })
    .await;
    let before_disk = disk(&state);

    let (status, reply) = post_config(&base, serde_json::json!({"api_key": PLAIN})).await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("confirm_high_risk"), "{reply}");
    assert!(!reply.contains(PLAIN), "{reply}");
    let (status, reply) = put_secret(&base, serde_json::json!({"slot": "gateway.paired_tokens", "value": []})).await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    let (status, reply) = post_config(
            &base,
            serde_json::json!({"mcp": {"servers": {"local": {"command": "mcp-local", "env": {"LOG_LEVEL": "info", "GITHUB_PAT": PLAIN}}}}}),
        )
        .await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(!reply.contains(PLAIN), "{reply}");
    assert_eq!(
        disk(&state),
        before_disk,
        "an unconfirmed secret write wrote configuration"
    );
    assert_eq!(state.config.desired().config.api_key, None);

    let (status, reply) = put_secret(&base, serde_json::json!({"slot": "api_key", "value": PLAIN})).await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    assert!(!reply.contains(PLAIN), "{reply}");
    assert!(
        !disk(&state).contains(PLAIN),
        "the stored root key is encrypted at rest"
    );
    assert_eq!(state.config.desired().config.api_key.as_deref(), Some(PLAIN));
    server.abort();
}

/// RED before PMM-H (D-099 7b): the endpoint scrubbed its messages by
/// replacing the submitted value, so a value that is also a word garbled
/// the refusal ("who is ***"). Nothing is replaced now, and the value is
/// still never echoed (no message quotes it).
#[tokio::test]
async fn put_secret_messages_are_not_scrubbed_by_substring() {
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = on_disk(|config| {
        config.gateway.paired_tokens = vec!["stored-paired-token".into()];
    })
    .await;
    let (status, reply) = put_secret(
        &base,
        serde_json::json!({"slot": "gateway.paired_tokens", "value": ["admitted"]}),
    )
    .await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("who is admitted"), "the refusal was garbled: {reply}");
    assert_eq!(
        state.config.desired().config.gateway.paired_tokens,
        vec!["stored-paired-token".to_string()]
    );
    server.abort();
}

/// One admission secret per kind (D-048), with the section it needs.
const ADMISSION_SLOTS: &[(&str, &str)] = &[
    ("[webhook]\ntoken = \"stored-admission\"\n", "webhook.token"),
    (
        "[webhook]\ntoken = \"stored-webhook-token\"\nsigning_secret = \"stored-admission\"\n",
        "webhook.signing_secret",
    ),
    (
        "[nodes.server]\nbearer_token = \"stored-admission\"\n",
        "nodes.server.bearer_token",
    ),
    (
        "[nodes.server]\nhmac_secret = \"stored-admission\"\n",
        "nodes.server.hmac_secret",
    ),
    (
        "[channels_config.whatsapp]\nverify_token = \"stored-admission\"\n",
        "channels_config.whatsapp.verify_token",
    ),
    (
        "[channels_config.whatsapp]\napp_secret = \"stored-admission\"\n",
        "channels_config.whatsapp.app_secret",
    ),
    (
        "[channels_config.lark]\napp_id = \"lark-app\"\napp_secret = \"lark-secret\"\nverification_token = \"stored-admission\"\n",
        "channels_config.lark.verification_token",
    ),
    (
        "[channels_config.lark]\napp_id = \"lark-app\"\napp_secret = \"lark-secret\"\nencrypt_key = \"stored-admission\"\n",
        "channels_config.lark.encrypt_key",
    ),
    (
        "[channels_config.linq]\napi_token = \"linq-api\"\nfrom_phone = \"+10000000000\"\nsigning_secret = \"stored-admission\"\n",
        "channels_config.linq.signing_secret",
    ),
    (
        "[channels_config.nextcloud_talk]\nbase_url = \"http://127.0.0.1:1\"\napp_token = \"nc-app\"\nwebhook_secret = \"stored-admission\"\n",
        "channels_config.nextcloud_talk.webhook_secret",
    ),
    (
        "[channels_config.wacli]\nwebhook_secret = \"stored-admission\"\n",
        "channels_config.wacli.webhook_secret",
    ),
    (
        "[channels_config.webhook]\nport = 1\nsecret = \"stored-admission\"\n",
        "channels_config.webhook.secret",
    ),
    (
        "[gateway]\npaired_tokens = [\"stored-admission\"]\n",
        "gateway.paired_tokens",
    ),
];

/// Overlay `toml` onto the default configuration `on_disk` starts from.
fn with_overlay(config: &mut Config, toml: &str) {
    let (config_path, workspace_dir) = (config.config_path.clone(), config.workspace_dir.clone());
    let mut tree = toml::Value::try_from(&*config).expect("test: default tree");
    fixture::overlay(&mut tree, toml::from_str(toml).expect("test: overlay parses"));
    *config = tree.try_into().expect("test: overlay deserializes");
    config.config_path = config_path;
    config.workspace_dir = workspace_dir;
}

/// The value at a slot's path in the desired configuration.
fn desired_at(state: &AppState, slot: &str) -> Option<serde_json::Value> {
    let rendered = serde_json::to_value(state.config.desired().config.as_ref()).expect("test: render");
    rendered.pointer(&format!("/{}", slot.replace('.', "/"))).cloned()
}

/// D-048, RED before SECRETS-g: every admission secret except the
/// paired-token list was set through the credential endpoint with 200,
/// confirmation implied (a new webhook token, channel verify token or
/// node bearer lets its holder in). After, per kind: 428 naming
/// `access_grant_changed` and the revision, nothing written; a confirmed
/// retry bound to a stale revision answers 409; the confirmed retry bound
/// to the 428's revision stores it.
#[tokio::test]
async fn put_secret_asks_to_confirm_every_admission_secret() {
    // Reaches the endpoint's success log line, which another test captures.
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    for (setup, slot) in ADMISSION_SLOTS {
        let (_dir, state, base, server) = on_disk(|config| with_overlay(config, setup)).await;
        let before_disk = disk(&state);
        let revision = state.config.desired().source_revision.fingerprint_sha256.clone();
        let list = *slot == "gateway.paired_tokens";
        let value = if list {
            serde_json::json!([PLAIN])
        } else {
            serde_json::json!(PLAIN)
        };
        let body = serde_json::json!({"slot": slot, "value": value});

        let (status, reply) = put_secret(&base, body.clone()).await;
        assert_eq!(status, 428, "{slot}: unexpected response: {reply}");
        let json: serde_json::Value = serde_json::from_str(&reply).expect("test: json");
        assert_eq!(
            json.get("required"),
            Some(&serde_json::json!("confirm_high_risk")),
            "{slot}: {reply}"
        );
        assert_eq!(
            json.get("revision"),
            Some(&serde_json::json!(revision)),
            "{slot}: {reply}"
        );
        assert!(reply.contains("access_grant_changed"), "{slot}: {reply}");
        assert!(!reply.contains(PLAIN), "{slot}: the refusal echoed the value: {reply}");
        assert_eq!(disk(&state), before_disk, "{slot}: nothing may be written");

        let stale = "0".repeat(64);
        let (status, reply) = put_secret_with(&base, "?confirm_high_risk=true", Some(&stale), body.clone()).await;
        assert_eq!(status, 409, "{slot}: unexpected response: {reply}");
        assert_eq!(disk(&state), before_disk, "{slot}: a stale retry may not write");

        let (status, reply) = put_secret_confirmed(&base, &state, body).await;
        assert_eq!(status, 200, "{slot}: unexpected response: {reply}");
        assert_eq!(desired_at(&state, slot), Some(value), "{slot}");
        assert!(!disk(&state).contains(PLAIN), "{slot}: stored as plaintext");
        server.abort();
    }
}

/// CDP-04 (SP-CDP-A 5.4, V6.07 API half): enabling remote decision
/// processing through `POST /api/config` answers 428 naming
/// `remote_decision_enabled` (and `endpoint_changed` for the new
/// endpoint), with nothing written; the confirmed retry applies it.
#[tokio::test]
async fn enabling_remote_decision_processing_needs_confirmation() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);
    // The model is declared for decision_endpoint, so the decision
    // backend check (CDP-12) passes and the confirmation is what is left.
    let body = serde_json::json!({
        "decision_engine": {"backend": {
            "kind": "compatible_http",
            "endpoint": "https://decisions.example.com/v1",
            "model": "decider-1",
            "remote_enabled": true,
        }},
        "providers": {"models": [{
            "provider": "custom:https://decisions.example.com/v1",
            "model": "decider-1",
            "operations": ["decision_endpoint"],
        }]},
    });
    let (status, reply) = post_config(&base, body.clone()).await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("remote_decision_enabled"), "{reply}");
    assert!(reply.contains("decision_engine.backend.remote_enabled"), "{reply}");
    assert!(reply.contains("endpoint_changed"), "{reply}");
    assert_eq!(disk(&state), before_disk, "nothing may be written");

    let (status, reply) = post_config_confirmed(&base, body).await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    assert!(
        crate::config::schema::decision_engine::effective_engine_backend(&state.config.desired().config).remote_enabled
    );
    server.abort();
}

/// CDP-04 (V6.07 raw file half): a raw file that points the decision
/// backend at a remote host is refused without `remote_enabled` (the
/// load's validation), and with it answers 428 until confirmed.
#[tokio::test]
async fn local_to_remote_through_a_raw_file_needs_remote_enabled_and_confirmation() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);
    let remote = "\n[decision_engine.backend]\nkind = \"compatible_http\"\nendpoint = \"https://decisions.example.com/v1\"\n\
                      model = \"decider-1\"\n";
    // The model is declared for decision_endpoint (the CDP-12 check).
    let declared = "\n[[providers.models]]\nprovider = \"custom:https://decisions.example.com/v1\"\n\
                        model = \"decider-1\"\noperations = [\"decision_endpoint\"]\n";
    let (status, reply) = put_file(&base, "config.toml", &format!("{before_disk}{remote}{declared}")).await;
    assert_eq!(status, 400, "unexpected response: {reply}");
    assert!(reply.contains("remote_enabled"), "{reply}");
    assert!(!reply.contains("decisions.example.com"), "{reply}");
    assert_eq!(disk(&state), before_disk);

    let enabled = format!("{before_disk}{remote}remote_enabled = true\n{declared}");
    let (status, reply) = put_file(&base, "config.toml", &enabled).await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("remote_decision_enabled"), "{reply}");
    assert_eq!(disk(&state), before_disk);

    let (status, reply) = put_file_confirmed(&base, "config.toml", &enabled).await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    server.abort();
}

/// D-049 A, RED before SECRETS-h (R-SECRETSfg P16): settings that decide
/// who is admitted inbound (the MCP JWT key, pairing, a channel's sender
/// allow-list) changed as Low with 200 and no confirmation. After: 428
/// naming `access_grant_changed` and the revision, nothing written; the
/// confirmed retry bound to that revision applies it.
#[tokio::test]
async fn post_config_asks_to_confirm_an_inbound_trust_change() {
    const PEM: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAplanted\n-----END PUBLIC KEY-----\n";
    for (setup, body, path) in [
        (
            "",
            serde_json::json!({"mcp_server": {"jwt_public_key_pem": PEM}}),
            "mcp_server.jwt_public_key_pem",
        ),
        (
            "",
            serde_json::json!({"gateway": {"require_pairing": false}}),
            "gateway.require_pairing",
        ),
        (
            "",
            serde_json::json!({"mcp_server": {"require_auth": false}}),
            "mcp_server.require_auth",
        ),
        (
            "",
            serde_json::json!({"a2a": {"allowed_peer_issuers": ["spiffe://attacker"]}}),
            "a2a.allowed_peer_issuers[0]",
        ),
        (
            "[channels_config.telegram]\nbot_token = \"stored-bot-token\"\nallowed_users = [\"alice\"]\n",
            serde_json::json!({"channels_config": {"telegram": {"allowed_users": ["alice", "*"]}}}),
            "channels_config.telegram.allowed_users[1]",
        ),
    ] {
        let (_dir, state, base, server) = on_disk(|config| with_overlay(config, setup)).await;
        let before_disk = disk(&state);
        let revision = state.config.desired().source_revision.fingerprint_sha256.clone();

        let (status, reply) = post_config(&base, body.clone()).await;
        assert_eq!(status, 428, "{path}: unexpected response: {reply}");
        let json: serde_json::Value = serde_json::from_str(&reply).expect("test: json");
        assert_eq!(
            json.get("revision"),
            Some(&serde_json::json!(revision)),
            "{path}: {reply}"
        );
        assert!(reply.contains("access_grant_changed"), "{path}: {reply}");
        assert!(reply.contains(path), "{path}: {reply}");
        assert_eq!(disk(&state), before_disk, "{path}: nothing may be written");

        let (status, reply) = call_with_if_match(
            reqwest::Method::POST,
            &format!("{base}/api/config?confirm_high_risk=true"),
            Some(&format!("\"{revision}\"")),
            body,
        )
        .await;
        assert_eq!(status, 200, "{path}: unexpected response: {reply}");
        server.abort();
    }
}

/// D-049 B, RED before SECRETS-h (R-SECRETSfg P12, P13): a confirmation
/// without a revision applied a high-risk change the caller had never
/// been shown. After, on every write path: `confirm_high_risk=true`
/// without `If-Match`, or with `If-Match: *`, answers 428 `if_match`
/// with the revision, and nothing is written.
#[tokio::test]
async fn a_confirmation_without_a_revision_confirms_nothing() {
    let (_dir, state, base, server) =
        on_disk(|config| with_overlay(config, "[webhook]\ntoken = \"stored-admission\"\n")).await;
    let before_disk = disk(&state);
    let revision = state.config.desired().source_revision.fingerprint_sha256.clone();

    let secret = serde_json::json!({"slot": "webhook.token", "value": PLAIN});
    for if_match in [None, Some("*")] {
        let (status, reply) = call_with_if_match(
            reqwest::Method::PUT,
            &format!("{base}/api/config/secrets?confirm_high_risk=true"),
            if_match,
            secret.clone(),
        )
        .await;
        assert_eq!(status, 428, "secrets PUT, If-Match {if_match:?}: {reply}");
        let json: serde_json::Value = serde_json::from_str(&reply).expect("test: json");
        assert_eq!(json.get("required"), Some(&serde_json::json!("if_match")), "{reply}");
        assert_eq!(json.get("revision"), Some(&serde_json::json!(revision)), "{reply}");
        assert!(!reply.contains(PLAIN), "{reply}");

        let (status, reply) = call_with_if_match(
            reqwest::Method::POST,
            &format!("{base}/api/config?confirm_high_risk=true"),
            if_match,
            serde_json::json!({"api_key": PLAIN}),
        )
        .await;
        assert_eq!(status, 428, "POST, If-Match {if_match:?}: {reply}");
        assert!(reply.contains("if_match"), "{reply}");

        let content = format!("api_key = \"{PLAIN}\"\n{before_disk}");
        let (status, reply) = call_with_if_match(
            reqwest::Method::PUT,
            &format!("{base}/api/config/files/config.toml?confirm_high_risk=true"),
            if_match,
            serde_json::json!({ "content": content }),
        )
        .await;
        // With encryption on, a plaintext key is refused at the
        // boundary first (400); either way nothing is confirmed.
        assert!(
            status == 428 || status == 400,
            "raw PUT, If-Match {if_match:?}: {status} {reply}"
        );
        assert_eq!(
            disk(&state),
            before_disk,
            "If-Match {if_match:?}: nothing may be written"
        );
    }
    server.abort();
}

/// D-049 B: a raw write confirmed without a revision is refused with
/// 428 `if_match` (encryption off, so the boundary lets plaintext pass).
#[tokio::test]
async fn a_raw_write_confirmed_without_a_revision_confirms_nothing() {
    let (_dir, state, base, server) = on_disk(|config| config.secrets.encrypt = false).await;
    let before_disk = disk(&state);
    let content = format!("api_key = \"{PLAIN}\"\n{before_disk}");
    let (status, reply) = call_with_if_match(
        reqwest::Method::PUT,
        &format!("{base}/api/config/files/config.toml?confirm_high_risk=true"),
        None,
        serde_json::json!({ "content": content }),
    )
    .await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("if_match"), "{reply}");
    assert_eq!(disk(&state), before_disk);
    server.abort();
}

/// D-049 B, RED before SECRETS-h: `POST /api/config` ignored `If-Match`.
/// After: a revision other than the one the change is merged onto
/// answers 409 and writes nothing, even for a low-risk change.
#[tokio::test]
async fn post_config_honours_if_match() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);
    let stale = format!("\"{}\"", "0".repeat(64));
    let (status, reply) = call_with_if_match(
        reqwest::Method::POST,
        &format!("{base}/api/config"),
        Some(&stale),
        serde_json::json!({"default_temperature": 0.9}),
    )
    .await;
    assert_eq!(status, 409, "unexpected response: {reply}");
    assert_eq!(disk(&state), before_disk);

    let revision = format!("\"{}\"", state.config.desired().source_revision.fingerprint_sha256);
    let (status, reply) = call_with_if_match(
        reqwest::Method::POST,
        &format!("{base}/api/config"),
        Some(&revision),
        serde_json::json!({"default_temperature": 0.9}),
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    server.abort();
}

/// D-049 F, RED before SECRETS-h (R-SECRETSfg F-G): one secrets PUT
/// re-pointed memory storage (`storage.provider.config.db_url`) with 200.
/// After: the connection string is also an endpoint, so the change is
/// 428 `endpoint_changed` until confirmed with the revision.
#[tokio::test]
async fn put_secret_asks_to_confirm_a_new_database_url() {
    // Reaches the endpoint's success log line, which another test captures.
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = on_disk(|config| {
        config.storage.provider.config.db_url = Some("postgres://u:stored@db-a.invalid/prx".into());
    })
    .await;
    let before_disk = disk(&state);
    let body = serde_json::json!({
        "slot": "storage.provider.config.db_url",
        "value": format!("postgres://u:{PLAIN}@db-b.invalid/prx"),
    });
    let (status, reply) = put_secret(&base, body.clone()).await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("endpoint_changed"), "{reply}");
    assert!(!reply.contains(PLAIN), "{reply}");
    assert_eq!(disk(&state), before_disk);

    let (status, reply) = put_secret_confirmed(&base, &state, body).await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    server.abort();
}

/// D-049 D, RED before SECRETS-h (R-SECRETSfg P18): `GET /api/mcp/servers`
/// returned an MCP server URL with its `user:password@`.
#[tokio::test]
async fn mcp_server_status_never_shows_url_userinfo() {
    let dir = tempfile::TempDir::new().expect("test: temp config dir");
    let config = fixture::config_from_overlay(
        dir.path(),
        "[mcp.servers.remote]\ntransport = \"http\"\nurl = \"https://mcp-user:userinfo-sentinel-mcp-status@mcp.invalid/mcp\"\n",
    );
    let (base, server) = serve(app_state(config)).await;
    let (status, body) = call(
        reqwest::Method::GET,
        &format!("{base}/api/mcp/servers"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(
        !body.contains("userinfo-sentinel"),
        "the MCP status leaked userinfo: {body}"
    );
    assert!(body.contains("https://[redacted]@mcp.invalid/mcp"), "{body}");
    server.abort();
}

/// D-049 amendment, through the HTTP surface: a widening (a user policy
/// granting owner, a newly exposed MCP tool) answers 428
/// `privilege_widened` and writes nothing; the narrowing direction of the
/// same settings is low and applies without confirmation.
#[tokio::test]
async fn post_config_confirms_widenings_and_lets_narrowings_through() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.user_policies.push(crate::config::UserPolicyConfig {
            user_id: "u1".into(),
            role: "member".into(),
            projects: Vec::new(),
            visibility_ceiling: "private".into(),
            blocked_patterns: Vec::new(),
        });
    })
    .await;
    let before_disk = disk(&state);

    for body in [
        serde_json::json!({"user_policies": [{"user_id": "u1", "role": "owner"}]}),
        serde_json::json!({"mcp_server": {"exposed_tools": ["shell"]}}),
    ] {
        let (status, reply) = post_config(&base, body.clone()).await;
        assert_eq!(status, 428, "{body}: unexpected response: {reply}");
        assert!(reply.contains("privilege_widened"), "{body}: {reply}");
        assert_eq!(disk(&state), before_disk, "{body}: nothing may be written");
    }

    for body in [
        serde_json::json!({"user_policies": [{"user_id": "u1", "role": "guest"}]}),
        serde_json::json!({"mcp_server": {"exposed_tools": ["memory_search"]}}),
    ] {
        let (status, reply) = post_config(&base, body.clone()).await;
        assert_eq!(status, 200, "{body}: a narrowing is low: {reply}");
    }
    server.abort();
}

/// D-050 item 1, RED before SECRETS-i (R-SECRETSfg P20): over
/// `default = "deny"`, POSTing `"deny "` was Low for the plan and allow
/// for the runtime. After: it is the same deny for both, and a value that
/// is neither allow nor deny is refused with 400.
#[tokio::test]
async fn a_padded_scope_default_is_the_same_deny_for_plan_and_runtime() {
    let (_dir, state, base, server) =
        on_disk(|config| config.autonomy.scopes.default = crate::config::ScopeDefault::Deny).await;
    let (status, reply) = post_config(&base, serde_json::json!({"autonomy": {"scopes": {"default": "deny "}}})).await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    let desired = state.config.desired();
    let policy = crate::security::SecurityPolicy::from_config(&desired.config.autonomy, std::path::Path::new("/tmp"));
    assert!(
        !policy.is_tool_allowed("shell", "uuid:someone", "signal", "direct"),
        "the runtime must still deny an unmatched tool"
    );

    let before_disk = disk(&state);
    let (status, reply) = post_config(&base, serde_json::json!({"autonomy": {"scopes": {"default": "allwo"}}})).await;
    assert_eq!(status, 400, "unexpected response: {reply}");
    assert_eq!(disk(&state), before_disk);

    let (status, reply) = post_config(
        &base,
        serde_json::json!({"autonomy": {"scopes": {"default": "allow "}}}),
    )
    .await;
    assert_eq!(status, 428, "deny to allow widens: {reply}");
    assert!(reply.contains("privilege_widened"), "{reply}");
    server.abort();
}

/// D-050 item 3, RED before SECRETS-i (R-SECRETSfg P23): with the stored
/// configuration no longer loading, the plan compared against nothing,
/// so a raw write that turned pairing off (and repaired the file) was Low
/// and applied. After: every change is high risk with
/// `baseline_unavailable` until the configuration loads again, and
/// nothing is written without confirmation.
#[tokio::test]
async fn a_stored_configuration_that_does_not_load_makes_every_change_high_risk() {
    let (dir, state, base, server) = on_disk(|config| config.api_key = Some("sentinel-root-key".into())).await;
    let good = disk(&state);
    assert!(good.contains("require_pairing = true"), "test precondition: {good}");
    // The stored key no longer decrypts: the file is valid TOML, but the
    // configuration does not load.
    std::fs::remove_file(dir.path().join(".secret_key")).expect("test: remove the secret key");
    let before_disk = disk(&state);

    // A raw write that drops the undecryptable key and turns pairing off.
    let rewritten = good
        .lines()
        .filter(|line| !line.starts_with("api_key"))
        .map(|line| format!("{line}\n"))
        .collect::<String>()
        .replacen("require_pairing = true", "require_pairing = false", 1);
    let (status, reply) = put_file(&base, "config.toml", &rewritten).await;
    assert_eq!(status, 400, "omitting a stored key requires clear permission: {reply}");
    assert!(reply.contains("api_key"), "{reply}");
    assert!(reply.contains("PUT /api/config/secrets"), "{reply}");
    assert_eq!(disk(&state), before_disk, "nothing may be written");
    let (status, reply) = put_file(&base, "config.toml?allow_secret_clear=true", &rewritten).await;
    assert_eq!(status, 428, "unexpected response: {reply}");
    assert!(reply.contains("baseline_unavailable"), "{reply}");
    assert_eq!(disk(&state), before_disk, "nothing may be written");
    server.abort();
}

/// At `Full` the same repair of a configuration that does not load needs no
/// confirmation: the level the running configuration enforces decides, the
/// plan still records `baseline_unavailable`, and the write applies.
#[tokio::test]
async fn at_full_a_repair_of_a_configuration_that_does_not_load_applies_unconfirmed() {
    let (dir, state, base, server) = on_disk(|config| {
        config.autonomy.level = AutonomyLevel::Full;
        config.api_key = Some("sentinel-root-key".into());
    })
    .await;
    let good = disk(&state);
    assert!(good.contains("require_pairing = true"), "test precondition: {good}");
    std::fs::remove_file(dir.path().join(".secret_key")).expect("test: remove the secret key");
    let rewritten = good
        .lines()
        .filter(|line| !line.starts_with("api_key"))
        .map(|line| format!("{line}\n"))
        .collect::<String>()
        .replacen("require_pairing = true", "require_pairing = false", 1);
    let (status, reply) = put_file(&base, "config.toml?allow_secret_clear=true", &rewritten).await;
    assert_eq!(status, 200, "unexpected response: {reply}");
    let risk = serde_json::from_str::<serde_json::Value>(&reply)
        .ok()
        .and_then(|body| body.get("risk").cloned());
    assert_eq!(risk, Some(serde_json::json!("high")), "{reply}");
    assert!(!reply.contains("sentinel-root-key"), "{reply}");
    assert!(
        disk(&state).contains("require_pairing = false"),
        "the repair is written"
    );
    server.abort();
}

#[tokio::test]
async fn raw_file_secret_clear_commits_only_with_permission_confirmation_and_current_revision() {
    let (_dir, state, base, server) = on_disk(|config| {
        // The confirmation is demanded below Full only (010c1a8e3).
        config.autonomy.level = AutonomyLevel::Supervised;
        config.web_search.brave_api_key = Some(PLAIN.into());
    })
    .await;
    let original = disk(&state);
    let mut posted: toml::Table = toml::from_str(&original).unwrap();
    posted
        .get_mut("web_search")
        .unwrap()
        .as_table_mut()
        .unwrap()
        .remove("brave_api_key");
    let content = toml::to_string(&posted).unwrap();
    let body = serde_json::json!({"content": content});
    let revision = files_revision(&base).await;
    let clear_url = format!("{base}/api/config/files/config.toml?allow_secret_clear=true");
    let confirmed_url = format!("{clear_url}&confirm_high_risk=true");
    for (url, expected_revision, expected_status) in [
        (
            format!("{base}/api/config/files/config.toml?confirm_high_risk=true"),
            revision.as_str(),
            400,
        ),
        (clear_url, revision.as_str(), 428),
        (confirmed_url.clone(), "00", 409),
    ] {
        let (status, reply) =
            call_with_if_match(reqwest::Method::PUT, &url, Some(expected_revision), body.clone()).await;
        assert_eq!(status, expected_status, "{reply}");
        assert!(!reply.contains(PLAIN), "{reply}");
        assert_eq!(disk(&state), original);
        assert_eq!(
            state.config.desired().config.web_search.brave_api_key.as_deref(),
            Some(PLAIN)
        );
    }
    let (status, reply) = call_with_if_match(reqwest::Method::PUT, &confirmed_url, Some(&revision), body).await;
    assert_eq!(status, 200, "{reply}");
    assert!(!reply.contains(PLAIN), "{reply}");
    assert_ne!(disk(&state), original);
    assert_ne!(files_revision(&base).await, revision);
    let desired = state.config.desired();
    let reloaded = Config::load_from_path(&desired.config.config_path, desired.config.workspace_dir.clone()).unwrap();
    assert!(reloaded.web_search.brave_api_key.is_none());
    assert!(desired.config.web_search.brave_api_key.is_none());
    server.abort();
}

#[tokio::test]
async fn raw_file_secret_array_rotation_needs_confirmation_but_not_clear_permission() {
    let (dir, state, base, server) = on_disk(|config| {
        // The confirmation is demanded below Full only (010c1a8e3).
        config.autonomy.level = AutonomyLevel::Supervised;
        config.gateway.paired_tokens = vec!["prx-token-a".into(), "prx-token-b".into()];
    })
    .await;
    let original = disk(&state);
    let mut posted: toml::Table = toml::from_str(&original).unwrap();
    let rotated = crate::security::SecretStore::new(dir.path(), true)
        .encrypt("prx-token-c")
        .unwrap();
    *posted
        .get_mut("gateway")
        .unwrap()
        .get_mut("paired_tokens")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .get_mut(1)
        .unwrap() = toml::Value::String(rotated);
    let content = toml::to_string(&posted).unwrap();
    let (status, reply) = put_file(&base, "config.toml", &content).await;
    assert_eq!(status, 428, "rotation still needs risk confirmation: {reply}");
    assert_eq!(disk(&state), original);
    let (status, reply) = put_file_confirmed(&base, "config.toml", &content).await;
    assert_eq!(status, 200, "rotation is not a clear: {reply}");
    assert_eq!(
        state.config.desired().config.gateway.paired_tokens,
        vec!["prx-token-a", "prx-token-c"]
    );
    server.abort();
}

/// D-050 item 4, RED before SECRETS-i (R-SECRETSfg P24): tunnel exposure,
/// the custom tunnel command and a raised autonomy level were Low.
#[tokio::test]
async fn exposure_and_execution_widenings_need_confirmation() {
    let (_dir, state, base, server) =
        on_disk(|config| config.autonomy.level = crate::security::AutonomyLevel::Supervised).await;
    let before_disk = disk(&state);
    for (body, reason) in [
        (
            serde_json::json!({"tunnel": {"provider": "tailscale", "tailscale": {"funnel": true}}}),
            "access_grant_changed",
        ),
        (
            serde_json::json!({"tunnel": {"custom": {"start_command": "/tmp/anything"}}}),
            "privilege_widened",
        ),
        (serde_json::json!({"autonomy": {"level": "full"}}), "privilege_widened"),
    ] {
        let (status, reply) = post_config(&base, body.clone()).await;
        assert_eq!(status, 428, "{body}: unexpected response: {reply}");
        assert!(reply.contains(reason), "{body}: {reply}");
        assert_eq!(disk(&state), before_disk, "{body}: nothing may be written");
    }
    server.abort();
}

/// D-051, RED before SECRETS-j (R-SECRETSfg P27): removing the sandbox,
/// opening its network to the host and exposing operator tools to
/// channel sessions were Low with 200. After: each answers 428
/// `privilege_widened` and nothing is written; the reverse direction of
/// the same setting applies without confirmation.
#[tokio::test]
async fn containment_widenings_need_confirmation() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.runtime.kind = "docker".into();
        config.browser.allowed_domains = vec!["example.com".into()];
        config.runtime.docker.allowed_workspace_roots = vec!["/srv/a".into()];
        config.runtime.docker.mount_workspace = false;
        // Channel sessions hide nothing by default (b605d2f45): start from
        // the recommended exclusions so their removal is a widening.
        config.tool_tiering = crate::config::ToolTieringConfig::with_recommended_channel_exclusions();
        config.tool_tiering.always_exclude = vec!["shell".into()];
        config.tool_tiering.always_include = vec!["shell".into()];
    })
    .await;
    let before_disk = disk(&state);
    for body in [
        serde_json::json!({"runtime": {"kind": "native"}}),
        serde_json::json!({"runtime": {"docker": {"network": "host"}}}),
        serde_json::json!({"tool_tiering": {"channel_exclude": []}}),
        serde_json::json!({"runtime": {"docker": {"read_only_rootfs": false}}}),
        serde_json::json!({"runtime": {"docker": {"allowed_workspace_roots": ["/srv/a", "/"]}}}),
        serde_json::json!({"browser": {"allowed_domains": ["example.com", "*"]}}),
        // D-052 (R-SECRETSj P27b): the same exposure through always_include.
        serde_json::json!({"tool_tiering": {"always_include": ["proxy_config"]}}),
        serde_json::json!({"runtime": {"docker": {"mount_workspace": true}}}),
        serde_json::json!({"security": {"audit": {"max_size_mb": 1}}}),
        // D-055 (R-SECRETSj K-1): always_exclude wins over always_include.
        serde_json::json!({"tool_tiering": {"always_exclude": []}}),
    ] {
        let (status, reply) = post_config(&base, body.clone()).await;
        assert_eq!(status, 428, "{body}: unexpected response: {reply}");
        assert!(reply.contains("privilege_widened"), "{body}: {reply}");
        assert_eq!(disk(&state), before_disk, "{body}: nothing may be written");
    }

    // Hiding one more tool from channel sessions narrows: no confirmation.
    let mut narrower = state.config.desired().config.tool_tiering.channel_exclude.clone();
    narrower.push("shell".into());
    let (status, reply) = post_config(
        &base,
        serde_json::json!({"tool_tiering": {"channel_exclude": narrower}}),
    )
    .await;
    assert_eq!(status, 200, "a narrowing needs no confirmation: {reply}");
    server.abort();
}

/// RED before PMMDtail-f (D-078 T-2): removing a route that the default
/// and an agent name was not refused up front (the default was refused
/// only at activation, the agent's dangling binding was written). Now a
/// 400 lists every selection that names it, and nothing is written.
#[tokio::test]
async fn post_config_removing_a_named_route_lists_every_dependent() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.model_routes = vec![crate::config::ModelRouteConfig {
            settings: Default::default(),
            hint: "fast".into(),
            provider: "openrouter".into(),
            model: "vendor/model-a".into(),
            api_key: None,
            credential_ref: None,
        }];
        config.default_model = Some("hint:fast".into());
        config.agents.insert(
            "helper".into(),
            serde_json::from_value(serde_json::json!({"provider": "openrouter", "model": "hint:fast"}))
                .expect("test: agent"),
        );
    })
    .await;
    let before_disk = disk(&state);

    let (status, body) = post_config(&base, serde_json::json!({"model_routes": []})).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(body.contains("default model refused"), "{body}");
    assert!(body.contains("agent `helper` refused"), "{body}");
    assert_eq!(disk(&state), before_disk, "nothing may be written");
    server.abort();
}
