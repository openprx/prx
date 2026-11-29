use super::*;

/// F2 repair path: the credential endpoint fixes the provider slot, a
/// full-array POST fixes the paired tokens, and then an unrelated change
/// is accepted. No mask is left on disk or active.
#[tokio::test]
async fn stored_masks_are_repaired_through_the_credential_endpoint_and_a_full_array() {
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = with_stored_masks().await;

    let (status, body) = put_secret(
        &base,
        serde_json::json!({"slot": "model_routes.fast.api_key", "value": PLAIN}),
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let (status, body) =
        post_config_confirmed(&base, serde_json::json!({"gateway": {"paired_tokens": [PLAIN_2]}})).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let (status, body) = post_config(&base, serde_json::json!({"default_temperature": 0.9})).await;
    assert_eq!(status, 200, "unexpected response: {body}");

    let desired = state.config.desired();
    assert_eq!(
        desired.config.model_routes.first().and_then(|r| r.api_key.as_deref()),
        Some(PLAIN)
    );
    assert_eq!(desired.config.gateway.paired_tokens, vec![PLAIN_2.to_string()]);
    let tree: toml::Value = toml::from_str(&disk(&state)).expect("test: stored config parses");
    assert!(
        secret_paths::scan(&tree).masked.is_empty(),
        "no mask may remain on disk"
    );
    server.abort();
}

/// F4, RED before PMMA-f: a secret-free file was served byte for byte,
/// comments included, so a commented-out credential came back in clear.
#[tokio::test]
async fn get_config_files_does_not_serve_a_commented_out_credential() {
    for comment in [
        format!("# api_key = \"{PLAIN}\""),
        format!("#[[model_routes]] api_key = \"{PLAIN}\""),
        format!("default_temperature = 0.7 # old brave_api_key = \"{PLAIN}\""),
    ] {
        let (_dir, state, base, server) = on_disk(|_| {}).await;
        let path = state.config.desired().config.config_path.clone();
        std::fs::write(
            &path,
            format!("{comment}\n{}", disk(&state).replace("default_temperature = 0.7\n", "")),
        )
        .expect("test: write commented credential");

        let (status, body) = call(
            reqwest::Method::GET,
            &format!("{base}/api/config/files"),
            Some(TOKEN),
            None,
        )
        .await;
        assert_eq!(status, 200, "unexpected response: {body}");
        assert!(
            !body.contains(PLAIN),
            "a commented credential leaked ({comment}): {body}"
        );
        let files: serde_json::Value = serde_json::from_str(&body).expect("test: json");
        assert_eq!(files.pointer("/0/redacted"), Some(&serde_json::json!(true)));
        server.abort();
    }
}

/// Ordinary comments keep a secret-free file verbatim and editable.
#[tokio::test]
async fn get_config_files_keeps_ordinary_comments_verbatim() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let path = state.config.desired().config.config_path.clone();
    let content = format!("# tuned for the lab box; see api_key docs\n{}", disk(&state));
    std::fs::write(&path, &content).expect("test: write comment");
    let (status, body) = call(
        reqwest::Method::GET,
        &format!("{base}/api/config/files"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let files: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    assert_eq!(files.pointer("/0/redacted"), Some(&serde_json::json!(false)));
    assert_eq!(files.pointer("/0/content"), Some(&serde_json::json!(content)));
    server.abort();
}

/// The documented downgrade path: turning encryption off through the
/// structured API rewrites the route key as plaintext, which an older
/// release reads correctly.
#[tokio::test]
async fn turning_encryption_off_rewrites_route_keys_as_plaintext_for_downgrade() {
    let (_dir, state, base, server) = on_disk(|config| {
        config.model_routes = vec![route("openrouter", Some(PLAIN))];
    })
    .await;
    assert!(!disk(&state).contains(PLAIN), "test precondition: encrypted");
    let (status, body) = post_config_confirmed(&base, serde_json::json!({"secrets": {"encrypt": false}})).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let tree: toml::Value = toml::from_str(&disk(&state)).expect("test: parses");
    let stored_key = tree
        .get("model_routes")
        .and_then(|routes| routes.get(0))
        .and_then(|route| route.get("api_key"))
        .and_then(toml::Value::as_str);
    assert_eq!(stored_key, Some(PLAIN), "an older release must find the plaintext key");
    server.abort();
}

const USERINFO: &str = "userinfo-sentinel-pw";

async fn userinfo_on_disk() -> (tempfile::TempDir, AppState, String, tokio::task::JoinHandle<()>) {
    on_disk(|config| {
        config.default_provider = Some(format!("custom:http://alice:{USERINFO}@127.0.0.1:1/v1"));
        config.reliability.fallback_providers = vec![format!("custom:http://bob:{USERINFO}@127.0.0.1:2/v1")];
        config.model_routes = vec![route(&format!("custom:http://carol:{USERINFO}@127.0.0.1:3/v1"), None)];
    })
    .await
}

/// R-C2Kf S-2: `GET /api/config` returned `default_provider`,
/// `fallback_providers` and `model_routes[].provider` verbatim, so a
/// `custom:` URL's userinfo reached every console reader.
#[tokio::test]
async fn get_config_redacts_url_userinfo_in_provider_labels() {
    let (_dir, _state, base, server) = userinfo_on_disk().await;
    let (status, body) = call(reqwest::Method::GET, &format!("{base}/api/config"), Some(TOKEN), None).await;
    assert_eq!(status, 200, "unexpected body: {body}");
    assert!(!body.contains(USERINFO), "GET /api/config leaked URL userinfo: {body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("test: json body");
    assert_eq!(
        json.pointer("/default_provider"),
        Some(&serde_json::json!("custom:http://[redacted]@127.0.0.1:1/v1"))
    );

    let (status, body) = call(
        reqwest::Method::GET,
        &format!("{base}/api/config/files"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, 200, "unexpected body: {body}");
    assert!(!body.contains(USERINFO), "the raw file API leaked URL userinfo: {body}");
    server.abort();
}

/// The console posts back what it read. The redacted labels it sends
/// unchanged must keep the stored endpoints, credential included.
#[tokio::test]
async fn post_config_round_trip_keeps_the_stored_endpoint_userinfo() {
    let (_dir, state, base, server) = userinfo_on_disk().await;
    let mut current = get_config_json(&base).await;
    *current
        .pointer_mut("/default_temperature")
        .expect("test: temperature present") = serde_json::json!(0.25);
    let (status, body) = post_config(&base, current).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains(USERINFO), "the response leaked URL userinfo: {body}");

    let config = state.config.desired().config.clone();
    assert_eq!(
        config.default_provider.as_deref(),
        Some(format!("custom:http://alice:{USERINFO}@127.0.0.1:1/v1").as_str())
    );
    assert_eq!(
        config.reliability.fallback_providers,
        vec![format!("custom:http://bob:{USERINFO}@127.0.0.1:2/v1")]
    );
    assert_eq!(
        config.model_routes.first().map(|route| route.provider.as_str()),
        Some(format!("custom:http://carol:{USERINFO}@127.0.0.1:3/v1").as_str())
    );
    assert!((config.default_temperature - 0.25).abs() < f64::EPSILON);
    assert!(!disk(&state).contains("[redacted]"), "a mask must never reach disk");
    server.abort();
}

/// RED before PMME-g (D-088 C-6): `GET /api/config` redacted only URL
/// userinfo, so a token in a provider URL's query (any parameter name)
/// or fragment reached every reader. It is now redacted, and a round
/// trip of the redacted value keeps the stored one.
#[tokio::test]
async fn get_config_redacts_url_query_values_and_a_round_trip_keeps_them() {
    const QUERY: &str = "custom:http://127.0.0.1:2/v1?sig=sentinel-query-sig&flag#sentinel-fragment";
    let (_dir, state, base, server) = on_disk(|config| {
        config.reliability.fallback_providers = vec![QUERY.to_string()];
    })
    .await;
    let mut current = get_config_json(&base).await;
    let shown = current.to_string();
    assert!(
        !shown.contains("sentinel-"),
        "GET /api/config leaked a query value: {shown}"
    );
    assert!(
        shown.contains("custom:http://127.0.0.1:2/v1?sig=[redacted]&[redacted]#[redacted]"),
        "{shown}"
    );

    *current
        .pointer_mut("/default_temperature")
        .expect("test: temperature present") = serde_json::json!(0.25);
    let (status, body) = post_config(&base, current).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!body.contains("sentinel-"), "{body}");
    assert_eq!(
        state.config.desired().config.reliability.fallback_providers,
        vec![QUERY.to_string()],
        "the stored URL is kept"
    );
    server.abort();
}

/// A redacted label inside a changed array cannot be matched to the stored
/// one, and a redacted label for a new endpoint names no endpoint at all:
/// both are refused and nothing is written.
#[tokio::test]
async fn post_config_refuses_a_redacted_label_it_cannot_restore() {
    let (_dir, state, base, server) = userinfo_on_disk().await;
    let before_disk = disk(&state);

    let mut current = get_config_json(&base).await;
    current
        .pointer_mut("/reliability/fallback_providers")
        .and_then(serde_json::Value::as_array_mut)
        .expect("test: fallback list present")
        .push(serde_json::json!("openrouter"));
    let (status, body) = post_config(&base, current).await;
    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(
        body.contains("reliability.fallback_providers[0]"),
        "the refusal must name the path: {body}"
    );
    assert_eq!(disk(&state), before_disk, "nothing may be written");

    let (status, body) = post_config(
        &base,
        serde_json::json!({"default_provider": "custom:http://[redacted]@127.0.0.1:9/v1"}),
    )
    .await;
    assert_eq!(
        status, 400,
        "a redacted label for a new endpoint must be refused: {body}"
    );
    assert_eq!(disk(&state), before_disk, "nothing may be written");
    server.abort();
}

/// R-C2BUf F-1b: `GET /api/config` and `prx config show` redact every
/// spelling the URL parser reads userinfo from, not only `scheme://`.
#[tokio::test]
async fn get_config_and_config_show_redact_every_hostile_userinfo_spelling() {
    for (label, secret) in crate::providers::label_redaction_tests::HOSTILE_USERINFO {
        let dir = tempfile::TempDir::new().expect("test: temp config dir");
        let mut config = Config::default();
        config.config_path = dir.path().join("config.toml");
        config.workspace_dir = dir.path().join("workspace");
        config.default_provider = Some((*label).to_string());
        let show = secret_paths::redacted_stored_toml(&config)
            .expect("test: config show rendering")
            .to_string();
        assert!(!show.contains(secret), "config show printed {label:?}: {show}");
        let (base, server) = serve(app_state(config)).await;
        let (status, body) = call(reqwest::Method::GET, &format!("{base}/api/config"), Some(TOKEN), None).await;
        server.abort();
        assert_eq!(status, 200, "unexpected body: {body}");
        let json: serde_json::Value = serde_json::from_str(&body).expect("test: json body");
        let shown = json
            .pointer("/default_provider")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        assert!(!shown.contains(secret), "GET /api/config printed {label:?}: {shown}");
        assert!(!shown.contains("alice"), "GET /api/config printed {label:?}: {shown}");
    }
}

/// RED before PMME-h (D-095 N-3): two stored price keys that redact
/// alike (`...?sig=A` and `...?sig=B`) both matched a posted redacted
/// key, and the first one was edited on a guess. The ambiguous key is
/// now refused and nothing is written.
#[tokio::test]
async fn an_ambiguous_redacted_price_key_is_refused() {
    let pricing = |output: f64| crate::config::schema::ModelPricing {
        input: 1.0,
        output,
        cache_write: 0.0,
        cache_read: 0.0,
    };
    let (_dir, state, base, server) = on_disk(|config| {
        config.cost.prices.insert(
            "custom:http://127.0.0.1:1/v1/model-a?sig=sentinel-a".into(),
            pricing(2.0),
        );
        config.cost.prices.insert(
            "custom:http://127.0.0.1:1/v1/model-a?sig=sentinel-b".into(),
            pricing(3.0),
        );
    })
    .await;
    let before = disk(&state);
    let (status, body) = post_config(
        &base,
        serde_json::json!({"cost": {"prices": {"custom:http://127.0.0.1:1/v1/model-a?sig=[redacted]": {
            "input": 9.0, "output": 9.0, "cache_write": 0.0, "cache_read": 0.0
        }}}}),
    )
    .await;
    assert_eq!(status, 400, "an ambiguous redacted key was applied: {body}");
    assert!(body.contains("redaction mask"), "refused as a mask: {body}");
    assert!(!body.contains("sentinel-"), "{body}");
    assert_eq!(disk(&state), before, "nothing was written");
    server.abort();
}

/// R-C2BUf F-3 residual: a `[cost].prices` key may spell a provider with
/// its credentials. The config API and `config show` mask the userinfo in
/// the key, and a round trip keeps the stored key and its price.
#[tokio::test]
async fn a_credentialed_price_key_is_masked_and_survives_a_round_trip() {
    let key = format!("custom:http://alice:{USERINFO}@127.0.0.1:1/v1/model-a");
    let (_dir, state, base, server) = on_disk(|config| {
        config.cost.prices.insert(
            key.clone(),
            crate::config::schema::ModelPricing {
                input: 1.5,
                output: 2.5,
                cache_write: 0.0,
                cache_read: 0.0,
            },
        );
    })
    .await;
    let show = secret_paths::redacted_stored_toml(&state.config.desired().config)
        .expect("test: config show rendering")
        .to_string();
    assert!(!show.contains(USERINFO), "config show printed the price key: {show}");

    let (status, body) = call(reqwest::Method::GET, &format!("{base}/api/config"), Some(TOKEN), None).await;
    assert_eq!(status, 200, "unexpected body: {body}");
    assert!(
        !body.contains(USERINFO),
        "GET /api/config printed the price key: {body}"
    );
    assert!(
        body.contains("custom:http://[redacted]@127.0.0.1:1/v1/model-a"),
        "{body}"
    );

    let before_keys: std::collections::BTreeSet<String> =
        state.config.desired().config.cost.prices.keys().cloned().collect();
    let mut current: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    *current
        .pointer_mut("/default_temperature")
        .expect("test: temperature present") = serde_json::json!(0.25);
    let (status, body) = post_config(&base, current).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let prices = state.config.desired().config.cost.prices.clone();
    let after_keys: std::collections::BTreeSet<String> = prices.keys().cloned().collect();
    assert_eq!(after_keys, before_keys, "the round trip added or lost a price key");
    assert!(
        prices
            .get(&key)
            .is_some_and(|price| (price.output - 2.5).abs() < f64::EPSILON),
        "the stored price changed"
    );
    assert!(
        prices.contains_key(&key),
        "the stored key was replaced: {:?}",
        prices.keys()
    );
    assert!(!disk(&state).contains("[redacted]"), "a mask must never reach disk");

    // A redacted key for a price nobody stored names no endpoint: refused.
    let before = disk(&state);
    let (status, body) = post_config(
        &base,
        serde_json::json!({"cost": {"prices": {"custom:http://[redacted]@127.0.0.1:9/v1/m": {
            "input": 1.0, "output": 1.0, "cache_write": 0.0, "cache_read": 0.0
        }}}}),
    )
    .await;
    assert_eq!(status, 400, "a redacted key for a new price must be refused: {body}");
    assert_eq!(disk(&state), before, "nothing may be written");
    server.abort();
}

/// D-027: `POST /api/config` cannot add a price key that collides with a
/// stored credentialed key once redacted; nothing is written and the
/// error names the redacted key only.
#[tokio::test]
async fn post_config_refuses_a_colliding_credentialed_price_key() {
    let key = format!("custom:http://alice:{USERINFO}@127.0.0.1:1/v1/model-a");
    let (_dir, state, base, server) = on_disk(|config| {
        config.cost.prices.insert(
            key.clone(),
            crate::config::schema::ModelPricing {
                input: 1.0,
                output: 1.0,
                cache_write: 0.0,
                cache_read: 0.0,
            },
        );
    })
    .await;
    let before = disk(&state);
    let (status, body) = post_config(
        &base,
        serde_json::json!({"cost": {"prices": {"custom:http://bob:other-d027@127.0.0.1:1/v1/model-a": {
            "input": 9.0, "output": 9.0, "cache_write": 0.0, "cache_read": 0.0
        }}}}),
    )
    .await;
    assert_eq!(status, 400, "a colliding price key must be refused: {body}");
    assert!(
        body.contains("custom:http://[redacted]@127.0.0.1:1/v1/model-a"),
        "{body}"
    );
    assert!(!body.contains(USERINFO) && !body.contains("other-d027"), "{body}");
    assert_eq!(disk(&state), before, "nothing may be written");
    server.abort();
}

/// INT-2B a55 (R-C2BUh, D-027): the raw file route refuses the same
/// colliding credentialed price key as `POST /api/config`. Coverage for
/// working code (no red-before): the refusal comes from the shared
/// configuration validation every write path stages.
#[tokio::test]
async fn put_config_file_refuses_a_colliding_credentialed_price_key() {
    let key = format!("custom:http://alice:{USERINFO}@127.0.0.1:1/v1/model-a");
    let (_dir, state, base, server) = on_disk(|config| {
        config.cost.prices.insert(
            key.clone(),
            crate::config::schema::ModelPricing {
                input: 1.0,
                output: 1.0,
                cache_write: 0.0,
                cache_read: 0.0,
            },
        );
    })
    .await;
    let before = disk(&state);
    let content = format!(
        "default_temperature = 0.7\n\n[cost.prices.\"{key}\"]\ninput = 1.0\noutput = 1.0\n\n\
             [cost.prices.\"custom:http://bob:other-d027@127.0.0.1:1/v1/model-a\"]\ninput = 9.0\noutput = 9.0\n"
    );
    let (status, body) = put_file(&base, "config.toml", &content).await;
    assert_eq!(status, 400, "a colliding price key must be refused: {body}");
    assert!(
        body.contains("custom:http://[redacted]@127.0.0.1:1/v1/model-a"),
        "{body}"
    );
    assert!(!body.contains(USERINFO) && !body.contains("other-d027"), "{body}");
    assert_eq!(disk(&state), before, "nothing may be written");
    server.abort();
}

/// B2f (R-INT2BB2 F-10), RED before: `POST /api/config` carrying
/// `security.audit.sign_events` answered 200 and dropped the key
/// silently. After: the body carries the removed-key warning a file load
/// logs, and nothing is stored for the key.
#[tokio::test]
async fn post_config_warns_about_a_removed_key() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let (status, body) = post_config(
        &base,
        serde_json::json!({"security": {"audit": {"sign_events": true}}, "default_temperature": 0.4}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("security.audit.sign_events"), "{body}");
    assert!(body.contains("Ignoring removed configuration key"), "{body}");
    assert!(!disk(&state).contains("sign_events"), "nothing is stored for the key");
    server.abort();
}

/// B2f, RED before: a raw file write that sets
/// `security.audit.sign_events` answered 200 with no mention of it (only
/// the load logged it). After: the response carries the same removed-key
/// warning as the structured writes; the file is stored as written and
/// the key has no effect.
#[tokio::test]
async fn put_config_file_warns_about_a_removed_key() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let stored = disk(&state);
    assert!(stored.contains("[security.audit]\n"), "test precondition: {stored}");
    let content = stored.replacen("[security.audit]\n", "[security.audit]\nsign_events = true\n", 1);
    let (status, body) = put_file(&base, "config.toml", &content).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("security.audit.sign_events"), "{body}");
    assert!(body.contains("Ignoring removed configuration key"), "{body}");
    server.abort();
}

/// INT-2B D045-I4 (R-PMMDi I-4), RED before: a raw file name longer than
/// the filesystem allows reached staging and answered with the OS error
/// ("File name too long (os error 63)"). After: a typed 400 naming the
/// 255-byte limit, before any filesystem access; nothing is written.
#[tokio::test]
async fn put_config_file_refuses_an_overlong_name_with_a_typed_error() {
    let (dir, state, base, server) = on_disk(|_| {}).await;
    let before = disk(&state);
    let name = format!("{}.toml", "a".repeat(295));
    let (status, body) = put_file(&base, &name, "[cost]\n").await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("255 bytes"), "the limit is named: {body}");
    assert!(!body.contains("os error"), "no OS error text: {body}");
    assert_eq!(disk(&state), before, "nothing may be written");
    assert!(!dir.path().join("config.d").join(&name).exists());

    // The longest allowed name is still accepted by the name rule.
    let longest = format!("{}.toml", "b".repeat(250));
    assert_eq!(longest.len(), 255);
    crate::config::files::validate_raw_config_file_name(&longest).expect("test: 255 bytes is allowed");
    server.abort();
}

/// A runtime participant that refuses a generation whose default
/// temperature is above 1.5 or whose root key is `REFUSED_KEY`, as a
/// provider rebuild refuses an unusable default.
struct RefusingParticipant;

/// The root key the refusing participant rejects. Not a real secret.
const REFUSED_KEY: &str = "refused-sentinel-credential";

struct AcceptedGeneration;

impl crate::config::PreparedConfigGeneration for AcceptedGeneration {
    fn commit(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn rollback(&mut self) {}
}

impl crate::config::ConfigGenerationParticipant for RefusingParticipant {
    fn name(&self) -> &'static str {
        "test_refusing_participant"
    }

    fn supports_rebuild_field(&self, field: &str) -> bool {
        field == "api_key"
    }

    fn prepares_for_field(&self, field: &str) -> bool {
        field == "default_temperature" || field == "api_key"
    }

    fn prepare(
        &self,
        generation: Arc<crate::config::ConfigGeneration>,
        _changed_fields: &[String],
    ) -> anyhow::Result<Box<dyn crate::config::PreparedConfigGeneration>> {
        if generation.effective.default_temperature > 1.5 {
            anyhow::bail!("test participant refuses a temperature above 1.5");
        }
        if generation.effective.api_key.as_deref() == Some(REFUSED_KEY) {
            anyhow::bail!("test participant refuses this key");
        }
        Ok(Box::new(AcceptedGeneration))
    }
}

fn register_refusing_participant(state: &AppState) -> Arc<dyn crate::config::ConfigGenerationParticipant> {
    let participant: Arc<dyn crate::config::ConfigGenerationParticipant> = Arc::new(RefusingParticipant);
    state.config.register_participant(&participant);
    participant
}

fn history_records(state: &AppState) -> Vec<serde_json::Value> {
    let dir = state
        .config
        .desired()
        .config
        .config_path
        .parent()
        .expect("test: config dir")
        .join(".config-history");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .map(|entry| {
            let path = entry.expect("test: entry").path().join("record.json");
            serde_json::from_str(&std::fs::read_to_string(path).expect("test: record")).expect("test: json")
        })
        .collect()
}

/// RED before PMM-D-3: `POST /api/config` saved the candidate, then the
/// runtime refused it, and disk kept the refused candidate (500 "Saved
/// configuration but failed to activate it"). After: 422, the previous
/// bytes are back on disk, the active generation is unchanged, and the
/// history says `rolled_back`.
#[tokio::test]
async fn post_config_refused_by_the_runtime_restores_the_previous_configuration() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let _participant = register_refusing_participant(&state);
    let before_disk = disk(&state);
    let before_generation = state.config.active_generation_id();

    let (status, body) = post_config(&base, serde_json::json!({"default_temperature": 1.9})).await;

    assert_eq!(status, 422, "unexpected response: {body}");
    assert!(body.contains("previous configuration was restored"), "{body}");
    assert_eq!(disk(&state), before_disk, "the refused candidate must not stay on disk");
    assert_eq!(state.config.active_generation_id(), before_generation);
    assert!(state.config.desired().config.default_temperature < 1.5);
    let records = history_records(&state);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records.first().and_then(|record| record.get("status")),
        Some(&serde_json::json!("rolled_back"))
    );
    server.abort();
}

/// RED before PMM-D-3: the raw PUT committed the file, activation was
/// refused, and the answer blamed "TOML syntax" with the refused file
/// left on disk. After: 422 and the previous file is restored.
#[tokio::test]
async fn put_config_file_refused_by_the_runtime_restores_the_previous_file() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let _participant = register_refusing_participant(&state);
    let before_disk = disk(&state);
    let before_generation = state.config.active_generation_id();
    let content = before_disk.replacen("default_temperature = 0.7", "default_temperature = 1.9", 1);
    assert_ne!(content, before_disk, "test precondition: the edit applies");

    let (status, body) = put_file(&base, "config.toml", &content).await;

    assert_eq!(status, 422, "unexpected response: {body}");
    assert!(!body.contains("TOML syntax"), "{body}");
    assert_eq!(disk(&state), before_disk);
    assert_eq!(state.config.active_generation_id(), before_generation);
    server.abort();
}

/// RED before PMM-D-3: the credential endpoint saved a key the runtime
/// then refused, and the refused key stayed stored. After: 422, the
/// stored file is the previous one, and nothing echoes the key.
#[tokio::test]
async fn put_secret_refused_by_the_runtime_restores_the_previous_key() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let _participant = register_refusing_participant(&state);
    let before_disk = disk(&state);

    let (status, body) = put_secret(&base, serde_json::json!({"slot": "api_key", "value": REFUSED_KEY})).await;

    assert_eq!(status, 422, "unexpected response: {body}");
    assert!(!body.contains(REFUSED_KEY), "{body}");
    assert_eq!(disk(&state), before_disk);
    let reloaded = Config::load_from_path(
        &state.config.desired().config.config_path,
        state.config.desired().config.workspace_dir.clone(),
    )
    .expect("test: reload");
    assert_eq!(reloaded.api_key, None);
    server.abort();
}

/// RED before PMM-D-3 (lost update): a manual edit that the process has
/// not reloaded yet was overwritten by an unrelated `POST`, which merges
/// onto the older desired configuration. After: 409, the edit survives.
#[tokio::test]
async fn post_config_never_overwrites_an_edit_it_has_not_seen() {
    let (_dir, state, base, server) = on_disk(|config| {
        let provider = crate::providers::selection::default_provider(config).to_owned();
        declare_chat_model(config, &provider, "posted-model");
    })
    .await;
    let path = state.config.desired().config.config_path.clone();
    let edited = disk(&state).replacen("default_temperature = 0.7", "default_temperature = 0.4", 1);
    assert_ne!(edited, disk(&state), "test precondition: the edit applies");
    std::fs::write(&path, &edited).expect("test: manual edit");

    let (status, body) = post_config(&base, serde_json::json!({"default_model": "posted-model"})).await;

    assert_eq!(status, 409, "unexpected response: {body}");
    assert_eq!(disk(&state), edited, "the manual edit must survive");
    server.abort();
}

async fn put_file_if_match(base: &str, name: &str, content: &str, revision: &str) -> (u16, String) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("test: http client");
    let response = client
        .put(format!("{base}/api/config/files/{name}"))
        .bearer_auth(TOKEN)
        .header("If-Match", format!("\"{revision}\""))
        .json(&serde_json::json!({ "content": content }))
        .send()
        .await
        .expect("test: request");
    let status = response.status().as_u16();
    (status, response.text().await.expect("test: body"))
}

/// RED before PMM-D-3: the raw editor overwrote whatever was on disk.
/// After: a write based on a stale revision (`If-Match`) is refused with
/// 409 and nothing is written; a current revision is accepted.
#[tokio::test]
async fn put_config_file_with_a_stale_revision_is_refused() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let path = state.config.desired().config.config_path.clone();
    let stale = state.config.desired().source_revision.fingerprint_sha256.clone();
    let edited = disk(&state).replacen("default_temperature = 0.7", "default_temperature = 0.4", 1);
    std::fs::write(&path, &edited).expect("test: another writer");

    let content = edited.replacen("default_temperature = 0.4", "default_temperature = 0.6", 1);
    let (status, body) = put_file_if_match(&base, "config.toml", &content, &stale).await;

    assert_eq!(status, 409, "unexpected response: {body}");
    assert_eq!(disk(&state), edited);
    server.abort();
}

/// The revision `GET /api/config/files` reports as its `ETag` is the one
/// a raw write names in `If-Match`; a current revision is accepted.
#[tokio::test]
async fn put_config_file_with_the_current_revision_is_accepted() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let client = reqwest::Client::builder().no_proxy().build().expect("test: client");
    let response = client
        .get(format!("{base}/api/config/files"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .expect("test: get files");
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .expect("test: ETag header")
        .trim_matches('"')
        .to_string();
    assert_eq!(etag, state.config.desired().source_revision.fingerprint_sha256);

    let content = disk(&state).replacen("default_temperature = 0.7", "default_temperature = 0.6", 1);
    let (status, body) = put_file_if_match(&base, "config.toml", &content, &etag).await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(disk(&state), content);
    assert!((state.config.load_full().default_temperature - 0.6).abs() < f64::EPSILON);
    let records = history_records(&state);
    assert_eq!(records.len(), 1);
    let record = records.first().expect("test: record");
    assert_eq!(record.get("status"), Some(&serde_json::json!("activated")));
    assert_eq!(record.get("actor"), Some(&serde_json::json!("gateway_config_file")));
    server.abort();
}

/// PMMD-f (F-2): a credential written through `POST /api/config` needs
/// `confirm_high_risk`; without it the answer is 428, naming the path
/// only, and nothing is written.
#[tokio::test]
async fn post_config_credential_write_needs_confirmation() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);

    let (status, body) = post_config(&base, serde_json::json!({"api_key": PLAIN})).await;

    assert_eq!(status, 428, "unexpected response: {body}");
    assert!(body.contains("confirm_high_risk"), "{body}");
    assert!(body.contains("api_key"), "{body}");
    assert!(!body.contains(PLAIN), "{body}");
    assert_eq!(disk(&state), before_disk);

    let (status, body) = post_config_confirmed(&base, serde_json::json!({"api_key": PLAIN})).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert!(!disk(&state).contains(PLAIN), "stored encrypted");
    server.abort();
}

/// PMMD-f (F-7): `If-Match` uses strong comparison; a weak validator is
/// refused.
#[tokio::test]
async fn put_config_file_refuses_a_weak_if_match() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let revision = state.config.desired().source_revision.fingerprint_sha256.clone();
    let client = reqwest::Client::builder().no_proxy().build().expect("test: client");
    let response = client
        .put(format!("{base}/api/config/files/config.toml"))
        .bearer_auth(TOKEN)
        .header("If-Match", format!("W/\"{revision}\""))
        .json(&serde_json::json!({ "content": disk(&state) }))
        .send()
        .await
        .expect("test: request");
    assert_eq!(response.status().as_u16(), 400);
    server.abort();
}

/// RED before PMMD-g (N-5): the credential endpoint confirmed the whole
/// plan, so a desired configuration that differs from disk under the
/// same revision (here an endpoint change) was written with the key,
/// unconfirmed. After: only the slot's own credential change is
/// confirmed; anything else answers 428 and nothing is written.
#[tokio::test]
async fn put_secret_confirms_only_its_own_slot() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);
    let mut drifted = state.config.desired().config.as_ref().clone();
    drifted.api_url = Some("https://elsewhere.example/v1".into());
    state
        .config
        .apply_runtime_config(drifted, crate::config::ConfigReloadTrigger::Test)
        .expect("test: in-memory drift under the disk revision");

    let (status, body) = put_secret(&base, serde_json::json!({"slot": "api_key", "value": PLAIN})).await;

    assert_eq!(status, 428, "unexpected response: {body}");
    assert!(body.contains("api_url"), "{body}");
    assert!(!body.contains(PLAIN), "{body}");
    assert_eq!(disk(&state), before_disk, "nothing may be written");
    server.abort();
}

/// RED before PMMD-h (G-1): the raw file API accepted a case variant of a
/// managed fragment name; it answers 400 now, naming the managed name.
#[tokio::test]
async fn put_config_file_refuses_a_case_variant_of_a_managed_name() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);

    for name in ["Security.toml", "Routing.toml", "CONFIG.toml"] {
        let (status, body) = put_file(&base, name, "[secrets]\nencrypt = false\n").await;
        assert_eq!(status, 400, "{name}: unexpected response: {body}");
        assert!(body.to_lowercase().contains(&name.to_lowercase()), "{name}: {body}");
    }
    assert_eq!(disk(&state), before_disk);
    server.abort();
}

/// RED before PMMD-h (G-2): a 428 carries the revision the refused plan
/// was computed against, so a confirmed retry can be bound to it with
/// `If-Match` (a change in between then answers 409).
#[tokio::test]
async fn a_confirmation_required_answer_carries_the_planned_revision() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let revision = state.config.desired().source_revision.fingerprint_sha256.clone();
    let content = format!("api_url = \"https://elsewhere.example/v1\"\n{}", disk(&state));

    let (status, body) = put_file(&base, "config.toml", &content).await;

    assert_eq!(status, 428, "unexpected response: {body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    assert_eq!(json.get("revision"), Some(&serde_json::json!(revision)), "{body}");

    // The files change while the operator reads the dialog: the bound,
    // confirmed retry is refused instead of approving other risks.
    let path = state.config.desired().config.config_path.clone();
    let edited = disk(&state).replacen("default_temperature = 0.7", "default_temperature = 0.4", 1);
    std::fs::write(&path, &edited).expect("test: another writer");
    let client = reqwest::Client::builder().no_proxy().build().expect("test: client");
    let retry = client
        .put(format!("{base}/api/config/files/config.toml?confirm_high_risk=true"))
        .bearer_auth(TOKEN)
        .header("If-Match", format!("\"{revision}\""))
        .json(&serde_json::json!({ "content": content }))
        .send()
        .await
        .expect("test: retry");
    assert_eq!(retry.status().as_u16(), 409);
    assert_eq!(disk(&state), edited);
    server.abort();
}

/// RED before PMMD-i (H-1 over HTTP, R-PMMDh probe): the percent-encoded
/// U+017F alias of `security.toml` answered 200 and turned encryption off.
#[tokio::test]
async fn put_config_file_refuses_a_non_ascii_file_name() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);

    for name in ["%C5%BFecurity.toml", "networ%E2%84%AA.toml", "config%C3%A9.toml"] {
        let (status, body) = put_file(&base, name, "[secrets]\nencrypt = false\n").await;
        assert_eq!(status, 400, "{name}: unexpected response: {body}");
    }
    assert_eq!(disk(&state), before_disk);
    assert!(state.config.desired().config.secrets.encrypt);
    server.abort();
}

/// RED before SECRETS-OTHER: 400 "unknown credential slot". After: a
/// channel token and an MCP environment value are set write-only, stored
/// `enc2:`, activated, and never returned by any read surface.
#[tokio::test]
async fn put_secret_sets_a_channel_token_and_an_mcp_env_value_encrypted() {
    // Reaches the endpoint's success log line, which another test captures.
    let _serial = fixture::LOG_CALLSITE_LOCK.lock().await;
    let (_dir, state, base, server) = on_disk(with_channel_and_mcp).await;

    // A channel token is rotated by the request alone; an MCP launch
    // environment value needs the confirmed, revision-bound retry.
    for (slot, value, confirmed) in [
        ("channels_config.telegram.bot_token", PLAIN, false),
        ("mcp.servers.local.env.GITHUB_PAT", PLAIN_2, true),
    ] {
        let body = serde_json::json!({"slot": slot, "value": value});
        let (status, body) = if confirmed {
            put_secret_confirmed(&base, &state, body).await
        } else {
            put_secret(&base, body).await
        };
        assert_eq!(status, 200, "{slot}: unexpected response: {body}");
        assert!(
            !body.contains(value),
            "{slot}: the response echoed the credential: {body}"
        );
    }

    let stored = disk(&state);
    assert!(
        !stored.contains(PLAIN) && !stored.contains(PLAIN_2),
        "stored as plaintext:\n{stored}"
    );
    let tree: toml::Value = toml::from_str(&stored).expect("test: stored config parses");
    let token = tree
        .get("channels_config")
        .and_then(|channels| channels.get("telegram"))
        .and_then(|telegram| telegram.get("bot_token"))
        .and_then(toml::Value::as_str)
        .expect("test: stored telegram token");
    assert!(crate::security::SecretStore::is_secure_encrypted(token), "{token}");

    let desired = state.config.desired();
    assert_eq!(
        desired
            .config
            .channels_config
            .telegram
            .as_ref()
            .map(|t| t.bot_token.as_str()),
        Some(PLAIN)
    );
    let env = &desired.config.mcp.servers.get("local").expect("test: mcp server").env;
    assert_eq!(env.get("GITHUB_PAT").map(String::as_str), Some(PLAIN_2));
    assert_eq!(
        env.get("LOG_LEVEL").map(String::as_str),
        Some("info"),
        "other variables stay"
    );

    let (status, body) = call(reqwest::Method::GET, &format!("{base}/api/config"), Some(TOKEN), None).await;
    assert_eq!(status, 200);
    assert!(!body.contains(PLAIN) && !body.contains(PLAIN_2), "GET leaked: {body}");
    let (status, body) = call(
        reqwest::Method::GET,
        &format!("{base}/api/config/files"),
        Some(TOKEN),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert!(!body.contains(PLAIN) && !body.contains(PLAIN_2), "files leaked: {body}");
    server.abort();
}

/// RED before SECRETS-OTHER: with the high-risk change confirmed, 200,
/// and the plaintext bot token was committed to disk. After: 400 naming
/// the path only, nothing written, confirmed or not.
#[tokio::test]
async fn put_config_file_refuses_a_plaintext_channel_token() {
    let (_dir, state, base, server) = on_disk(|_| {}).await;
    let before_disk = disk(&state);
    let before_generation = state.config.active_generation_id();

    let content = format!("{before_disk}\n[channels_config.telegram]\nbot_token = \"{PLAIN}\"\nallowed_users = []\n");
    let (status, body) = put_file_confirmed(&base, "config.toml", &content).await;

    assert_eq!(status, 400, "unexpected response: {body}");
    assert!(!body.contains(PLAIN), "the response echoed the secret: {body}");
    assert!(
        body.contains("channels_config.telegram.bot_token"),
        "the refusal must name the path: {body}"
    );
    assert_eq!(disk(&state), before_disk, "nothing may be written");
    assert_eq!(state.config.active_generation_id(), before_generation);
    server.abort();
}

/// Guard: the whole-config `GET`→`POST` round trip keeps a channel token,
/// an MCP environment value and a paired token as stored; the masks are
/// never written.
#[tokio::test]
async fn get_post_round_trip_keeps_channel_mcp_and_paired_secrets() {
    let (_dir, state, base, server) = on_disk(|config| {
        with_channel_and_mcp(config);
        config.gateway.paired_tokens = vec!["stored-paired-token".into()];
    })
    .await;
    let (status, body) = call(reqwest::Method::GET, &format!("{base}/api/config"), Some(TOKEN), None).await;
    assert_eq!(status, 200);
    assert!(!body.contains("stored-"), "GET leaked: {body}");
    let mut shown: serde_json::Value = serde_json::from_str(&body).expect("test: json");
    if let Some(temperature) = shown.get_mut("default_temperature") {
        *temperature = serde_json::json!(0.9);
    }
    let (status, body) = post_config(&base, shown).await;
    assert_eq!(status, 200, "unexpected response: {body}");

    let desired = state.config.desired();
    assert_eq!(
        desired
            .config
            .channels_config
            .telegram
            .as_ref()
            .map(|t| t.bot_token.as_str()),
        Some("stored-telegram-token")
    );
    assert_eq!(
        desired
            .config
            .mcp
            .servers
            .get("local")
            .and_then(|server| server.env.get("LOG_LEVEL"))
            .map(String::as_str),
        Some("info")
    );
    assert_eq!(
        desired.config.gateway.paired_tokens,
        vec!["stored-paired-token".to_string()]
    );
    assert!(
        !disk(&state).contains(secret_paths::REDACTION_MASK),
        "a mask was stored"
    );
    server.abort();
}
