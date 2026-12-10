use super::*;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
struct RecordedRequest {
    request_line: String,
    headers: BTreeMap<String, String>,
    body: String,
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> RecordedRequest {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader
        .read_line(&mut request_line)
        .await
        .expect("test: read request line");
    let request_line = request_line.trim().to_string();

    let mut headers = BTreeMap::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await.expect("test: read header line");
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_string();
            if key == "content-length" {
                content_length = val.parse::<usize>().unwrap_or(0).min(64 * 1024);
            }
            headers.insert(key, val);
        }
    }

    let mut body_bytes = vec![0_u8; content_length];
    if content_length > 0 {
        reader
            .read_exact(&mut body_bytes)
            .await
            .expect("test: read request body");
    }
    let body = String::from_utf8(body_bytes).expect("test: utf-8 body");
    RecordedRequest {
        request_line,
        headers,
        body,
    }
}

fn sample_event_json(spec: &str, id: &str, event_type: &str, project_key: Option<&str>) -> String {
    let project = project_key.map_or(serde_json::Value::Null, |key| {
        serde_json::json!({
            "id": "11111111-1111-4111-8111-111111111111",
            "key": key,
            "name": "OpenPRX"
        })
    });
    serde_json::json!({
        "spec": spec,
        "id": id,
        "type": event_type,
        "occurred_at": "2026-12-05T20:00:00Z",
        "workspace_id": "22222222-2222-4222-8222-222222222222",
        "bot_id": "33333333-3333-4333-8333-333333333333",
        "project": project,
        "actor": {
            "id": "44444444-4444-4444-8444-444444444444",
            "name": "PRXOperator"
        },
        "subject": {
            "task_id": "PRX-129"
        }
    })
    .to_string()
}

fn base_connector_config(base_url: String) -> SylvodeConnectorConfig {
    let mut routes = BTreeMap::new();
    routes.insert("PRX".to_string(), "proj-prx-local".to_string());
    SylvodeConnectorConfig {
        enabled: true,
        connector_id: "prx-bot-main".to_string(),
        base_url: Some(base_url),
        token: None,
        refresh_token: None,
        oauth_client_id: None,
        oauth_resource: None,
        mode: SylvodeStreamMode::Bot,
        mcp_surface: "mcp_http".to_string(),
        ca_cert_path: None,
        types: vec!["task.assigned".to_string(), "approval.requested".to_string()],
        project_id: None,
        project_key: Some("PRX".to_string()),
        project_routes: routes,
        ramflux_channel: None,
        ramflux_conversation_id: None,
    }
}

#[test]
fn stream_url_supports_bot_and_oauth_modes_without_token_query() {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let store = SylvodeCursorStore::new(dir.path());
    let bot_cfg = base_connector_config("https://10.72.0.10:8443/sv/".to_string());
    let bot_client = SylvodeStreamClient::new(bot_cfg, "svb_secret_token", store.clone()).expect("test: bot client");
    let bot_url = bot_client.stream_url().expect("test: bot stream url");
    assert_eq!(bot_url.path(), "/sv/api/v1/bot/events/stream");
    let bot_query = bot_url.query().unwrap_or_default();
    assert!(
        bot_query.contains("types=task.assigned%2Capproval.requested"),
        "missing types query param: {bot_query}"
    );
    assert!(
        bot_query.contains("project_key=PRX"),
        "missing project_key query param: {bot_query}"
    );
    assert!(
        !bot_query.contains("token") && !bot_query.contains("svb_"),
        "token must never appear in query string: {bot_query}"
    );

    let mut oauth_cfg = base_connector_config("https://100.72.0.20".to_string());
    oauth_cfg.mode = SylvodeStreamMode::OAuth;
    oauth_cfg.project_id = Some("11111111-1111-4111-8111-111111111111".to_string());
    let oauth_client = SylvodeStreamClient::new(oauth_cfg, "sva_secret_token", store).expect("test: oauth client");
    let oauth_url = oauth_client.stream_url().expect("test: oauth stream url");
    assert_eq!(oauth_url.path(), "/api/v1/oauth/events/stream");
    let oauth_query = oauth_url.query().unwrap_or_default();
    assert!(
        oauth_query.contains("spec=v2"),
        "oauth stream must pass spec=v2: {oauth_query}"
    );
    assert!(
        oauth_query.contains("project_id=11111111-1111-4111-8111-111111111111"),
        "missing project_id query param: {oauth_query}"
    );
}

#[test]
fn sse_parser_handles_chunk_splits_multiline_data_and_keepalive_comments() {
    let mut parser = SseFrameParser::new();
    let payload = concat!(
        ": keep-alive\r\n\r\n",
        "id: cur_001\r\n",
        "event: sv.event\r\n",
        "data: {\"part\":\r\n",
        "data: 1}\r\n\r\n",
        ": keep-alive\n\n"
    );
    let mut collected = Vec::new();
    for chunk in payload.as_bytes().chunks(7) {
        collected.extend(parser.push_chunk(chunk).expect("test: parse chunk"));
    }
    if let Some(tail) = parser.finish().expect("test: finish parser") {
        collected.push(tail);
    }
    assert_eq!(collected.len(), 1, "keep-alive comments must not yield frames");
    let frame = collected.first().expect("test: single frame");
    assert_eq!(frame.id.as_deref(), Some("cur_001"));
    assert_eq!(frame.event.as_deref(), Some("sv.event"));
    assert_eq!(frame.data, "{\"part\":\n1}");
}

#[test]
fn cursor_store_persists_atomically_deduplicates_and_bounds_ring() {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let store = SylvodeCursorStore::with_capacity(dir.path(), 3);

    assert!(
        store
            .record_handled_event("c1", Some("cur-1"), "evt-1")
            .expect("test: record 1")
    );
    assert!(
        !store
            .record_handled_event("c1", Some("cur-1"), "evt-1")
            .expect("test: duplicate 1"),
        "replayed event id must be deduplicated"
    );
    assert!(
        store
            .record_handled_event("c1", Some("cur-2"), "evt-2")
            .expect("test: record 2")
    );
    assert!(
        store
            .record_handled_event("c1", Some("cur-3"), "evt-3")
            .expect("test: record 3")
    );
    assert!(
        store
            .record_handled_event("c1", Some("cur-4"), "evt-4")
            .expect("test: record 4")
    );

    // Fresh store instance simulates a process restart.
    let reloaded = SylvodeCursorStore::with_capacity(dir.path(), 3);
    assert_eq!(
        reloaded.last_event_id("c1").expect("test: read last cursor").as_deref(),
        Some("cur-4")
    );
    assert!(
        !reloaded.is_duplicate("c1", "evt-1").expect("test: evicted check"),
        "oldest event should be evicted once ring capacity is exceeded"
    );
    assert!(
        reloaded.is_duplicate("c1", "evt-4").expect("test: retained check"),
        "recent event must survive restart"
    );

    reloaded.clear_cursor("c1").expect("test: clear cursor");
    assert_eq!(
        reloaded.last_event_id("c1").expect("test: cleared cursor"),
        None,
        "clear_cursor must drop Last-Event-ID"
    );
    assert!(
        reloaded.is_duplicate("c1", "evt-4").expect("test: dedup kept"),
        "clear_cursor must retain dedup history for resync safety"
    );
}

#[test]
fn custom_ca_pem_loads_and_invalid_pem_fails_without_leaking_contents() {
    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let store = SylvodeCursorStore::new(dir.path());

    let mut params = rcgen::CertificateParams::new(vec!["sylvode.local".to_string()]).expect("test: cert params");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let key_pair = rcgen::KeyPair::generate().expect("test: key pair");
    let cert = params.self_signed(&key_pair).expect("test: self-signed cert");
    let ca_path = dir.path().join("sv-ca.pem");
    std::fs::write(&ca_path, cert.pem()).expect("test: write CA PEM");

    let mut cfg = base_connector_config("https://10.72.0.10:8443".to_string());
    cfg.ca_cert_path = Some(ca_path.to_string_lossy().into_owned());
    let client = SylvodeStreamClient::new(cfg.clone(), "svb_test_token", store.clone())
        .expect("test: valid CA PEM builds client");
    let debug_out = format!("{client:?}");
    assert!(
        !debug_out.contains("svb_test_token"),
        "Debug must redact bearer token: {debug_out}"
    );

    let sentinel = "SYLVODE_CA_SECRET_SENTINEL";
    let bad_ca = dir.path().join("bad-ca.pem");
    std::fs::write(&bad_ca, format!("not pem {sentinel}\n")).expect("test: write invalid CA");
    cfg.ca_cert_path = Some(bad_ca.to_string_lossy().into_owned());
    let err = SylvodeStreamClient::new(cfg, "svb_test_token", store)
        .expect_err("test: invalid CA PEM must fail")
        .to_string();
    assert!(!err.contains(sentinel), "CA error must never leak file contents: {err}");
}

#[tokio::test]
async fn sse_loopback_handles_headers_routing_dedup_retry_after_resync_and_revoked() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind loopback sse server");
    let addr = listener.local_addr().expect("test: local addr");
    let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);

    let server = tokio::spawn(async move {
        // Attempt 1: HTTP 429 with Retry-After: 0 to verify backoff path without slow waits.
        let (mut s1, _) = listener.accept().await.expect("test: accept 1");
        let req1 = read_http_request(&mut s1).await;
        recorded.lock().await.push(req1);
        s1.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n")
            .await
            .expect("test: write 429");
        drop(s1);

        // Attempt 2: Stream keep-alive + task.assigned + replayed duplicate + approval.requested, then EOF.
        let (mut s2, _) = listener.accept().await.expect("test: accept 2");
        let req2 = read_http_request(&mut s2).await;
        recorded.lock().await.push(req2);
        let evt1 = sample_event_json(SPEC_BOT_EVENT_V1, "evt-1", "task.assigned", Some("PRX"));
        let evt2 = sample_event_json(SPEC_BOT_EVENT_V1, "evt-2", "approval.requested", Some("PRX"));
        let body2 = format!(
            ": keep-alive\n\n\
             id: sealed_cur_1\nevent: sv.event\ndata: {evt1}\n\n\
             id: sealed_cur_1\nevent: sv.event\ndata: {evt1}\n\n\
             id: sealed_cur_2\nevent: sv.event\ndata: {evt2}\n\n"
        );
        let resp2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body2}",
            body2.len()
        );
        s2.write_all(resp2.as_bytes()).await.expect("test: write stream 2");
        drop(s2);

        // Attempt 3: Client reconnects with Last-Event-ID: sealed_cur_2; server emits resync_required.
        let (mut s3, _) = listener.accept().await.expect("test: accept 3");
        let req3 = read_http_request(&mut s3).await;
        recorded.lock().await.push(req3);
        let body3 = "event: sv.control\ndata: {\"type\":\"resync_required\",\"reason\":\"cursor_expired\",\"retry_after_secs\":0}\n\n";
        let resp3 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body3}",
            body3.len()
        );
        s3.write_all(resp3.as_bytes()).await.expect("test: write stream 3");
        drop(s3);

        // Attempt 4: Client reconnects without Last-Event-ID; server replays evt-2 (deduped!) then sends revoked.
        let (mut s4, _) = listener.accept().await.expect("test: accept 4");
        let req4 = read_http_request(&mut s4).await;
        recorded.lock().await.push(req4);
        let body4 = format!(
            "id: sealed_cur_2\nevent: sv.event\ndata: {evt2}\n\n\
             event: sv.control\ndata: {{\"type\":\"revoked\",\"reason\":\"token_rotated\"}}\n\n"
        );
        let resp4 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body4}",
            body4.len()
        );
        s4.write_all(resp4.as_bytes()).await.expect("test: write stream 4");
        drop(s4);
    });

    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let store = SylvodeCursorStore::new(dir.path());
    let cfg = base_connector_config(format!("http://{addr}"));
    let client = SylvodeStreamClient::with_backoff(
        cfg,
        "svb_live_loopback_token",
        store.clone(),
        SylvodeBackoffConfig {
            initial: Duration::from_millis(10),
            max: Duration::from_millis(50),
        },
    )
    .expect("test: stream client");

    let received: Arc<Mutex<Vec<SylvodeStreamItem>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    let cancel = CancellationToken::new();

    let stop = tokio::time::timeout(
        Duration::from_secs(5),
        client.run(cancel, move |item| {
            let sink = Arc::clone(&sink);
            async move {
                sink.lock().await.push(item);
                Ok(())
            }
        }),
    )
    .await
    .expect("test: stream run must complete within deadline")
    .expect("test: stream run result");

    assert_eq!(
        stop,
        SylvodeStreamStopReason::ControlStop(SylvodeControlType::Revoked),
        "revoked control frame must stop reconnect loop cleanly"
    );
    server.await.expect("test: mock server join");

    let reqs = requests.lock().await;
    assert_eq!(reqs.len(), 4, "expected 4 HTTP connections across retry/resync/revoked");
    for req in reqs.iter() {
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer svb_live_loopback_token"),
            "every request must carry Authorization Bearer header"
        );
        assert_eq!(
            req.headers.get("x-sylvode-mcp-surface").map(String::as_str),
            Some("mcp_http"),
            "every request must carry X-Sylvode-Mcp-Surface header"
        );
        assert!(
            !req.request_line.contains("token="),
            "token must never be passed in query string: {}",
            req.request_line
        );
    }
    assert_eq!(
        reqs.get(2)
            .and_then(|req| req.headers.get("last-event-id"))
            .map(String::as_str),
        Some("sealed_cur_2"),
        "attempt 3 must send persisted Last-Event-ID"
    );
    assert_eq!(
        reqs.get(3).and_then(|req| req.headers.get("last-event-id")),
        None,
        "attempt 4 must omit Last-Event-ID after resync_required cleared cursor"
    );

    let items = received.lock().await;
    assert_eq!(
        items.len(),
        4,
        "expected 2 deduplicated events + resync_required + revoked, got {items:?}"
    );
    match items.first() {
        Some(SylvodeStreamItem::Event(routed)) => {
            assert_eq!(routed.event.id, "evt-1");
            assert_eq!(routed.event.event_type, "task.assigned");
            assert_eq!(routed.local_project_id.as_deref(), Some("proj-prx-local"));
            assert_eq!(routed.cursor_id, "sealed_cur_1");
        }
        other => panic!("expected first item to be routed task.assigned event, got {other:?}"),
    }
    match items.get(1) {
        Some(SylvodeStreamItem::Event(routed)) => {
            assert_eq!(routed.event.id, "evt-2");
            assert_eq!(routed.event.event_type, "approval.requested");
            assert_eq!(routed.local_project_id.as_deref(), Some("proj-prx-local"));
        }
        other => panic!("expected second item to be routed approval.requested event, got {other:?}"),
    }
    assert!(matches!(
        items.get(2),
        Some(SylvodeStreamItem::Control(SylvodeControlFrame {
            control_type: SylvodeControlType::ResyncRequired,
            ..
        }))
    ));
    assert!(matches!(
        items.get(3),
        Some(SylvodeStreamItem::Control(SylvodeControlFrame {
            control_type: SylvodeControlType::Revoked,
            ..
        }))
    ));

    // Verify dedup state survived the resync and persists on disk.
    let reloaded = SylvodeCursorStore::new(dir.path());
    assert!(
        reloaded
            .is_duplicate("prx-bot-main", "evt-2")
            .expect("test: persisted dedup"),
        "evt-2 must remain in durable dedup store"
    );
}

#[tokio::test]
async fn execute_delegated_action_sends_idempotency_key_and_payload() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind loopback action server");
    let addr = listener.local_addr().expect("test: local addr");
    let captured: Arc<Mutex<Option<RecordedRequest>>> = Arc::new(Mutex::new(None));
    let captured_slot = Arc::clone(&captured);

    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("test: accept action");
        let req = read_http_request(&mut socket).await;
        *captured_slot.lock().await = Some(req);
        let body = r#"{"ok":true,"action_id":"act-9001"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket
            .write_all(resp.as_bytes())
            .await
            .expect("test: write action resp");
    });

    let dir = tempfile::TempDir::new().expect("test: temp dir");
    let store = SylvodeCursorStore::new(dir.path());
    let mut cfg = base_connector_config(format!("http://{addr}"));
    cfg.mode = SylvodeStreamMode::OAuth;
    let client = SylvodeStreamClient::new(cfg, "sva_oauth_token", store).expect("test: oauth client");

    let action_req = DelegatedActionRequest {
        action_token: "sva1.secret_action_payload".to_string(),
        action: DELEGATED_ACTION_APPROVE_DRAFT.to_string(),
        payload: Some(serde_json::json!({ "comment": "Approved by PRX" })),
    };
    let debug_req = format!("{action_req:?}");
    assert!(
        !debug_req.contains("sva1.secret_action_payload"),
        "DelegatedActionRequest Debug must redact action_token: {debug_req}"
    );

    let resp = tokio::time::timeout(
        Duration::from_secs(5),
        client.execute_delegated_action("idem-key-42", &action_req),
    )
    .await
    .expect("test: action writeback deadline")
    .expect("test: action writeback succeeded");

    server.await.expect("test: action server join");

    assert_eq!(resp.status_code, 200);
    assert_eq!(
        resp.body.get("action_id").and_then(serde_json::Value::as_str),
        Some("act-9001")
    );

    let req = captured.lock().await.clone().expect("test: captured request");
    assert_eq!(req.request_line, "POST /api/v1/oauth/actions/execute HTTP/1.1");
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer sva_oauth_token")
    );
    assert_eq!(
        req.headers.get("idempotency-key").map(String::as_str),
        Some("idem-key-42")
    );
    let parsed_body: serde_json::Value = serde_json::from_str(&req.body).expect("test: parse json body");
    let obj = parsed_body.as_object().expect("test: json object body");
    assert_eq!(obj.len(), 3, "only action_token, action, payload allowed: {obj:?}");
    assert_eq!(
        obj.get("action_token").and_then(serde_json::Value::as_str),
        Some("sva1.secret_action_payload")
    );
    assert_eq!(
        obj.get("action").and_then(serde_json::Value::as_str),
        Some("approve_draft")
    );
    assert_eq!(
        obj.get("payload")
            .and_then(|value| value.get("comment"))
            .and_then(serde_json::Value::as_str),
        Some("Approved by PRX")
    );
    assert!(obj.get("decision").is_none(), "legacy decision field must not be sent");

    let bare_req = DelegatedActionRequest {
        action_token: "sva1.bare".to_string(),
        action: DELEGATED_ACTION_REJECT_DRAFT.to_string(),
        payload: None,
    };
    let bare_json = serde_json::to_value(&bare_req).expect("test: serialize bare req");
    assert!(
        bare_json.get("payload").is_none(),
        "payload: None should be omitted on the wire"
    );
}

#[test]
fn actor_ref_defaults_handle_partial_or_null_actors_and_sva_svb_tokens() {
    for actor_json in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!({ "id": "u-1" }),
        serde_json::json!({ "name": "Alice" }),
    ] {
        let raw = serde_json::json!({
            "spec": SPEC_DELEGATED_EVENT_V2,
            "id": "evt-actor-1",
            "type": "approval.requested",
            "occurred_at": "2026-12-07T12:00:00Z",
            "workspace_id": "22222222-2222-4222-8222-222222222222",
            "actor": actor_json,
            "subject": { "draft_id": "dr-1" },
            "action_token": "sva1.tok"
        });
        let frame: SylvodeEventFrame =
            serde_json::from_value(raw).expect("test: partial or null actor must deserialize cleanly");
        assert_eq!(frame.event_type, "approval.requested");
    }

    let hello: SylvodeControlFrame = serde_json::from_str(
        r#"{"cursor":"cur-hello","grant_id":"g-1","server_time":"2026-12-07T16:19:14Z","type":"hello","workspace_id":"w-1"}"#,
    )
    .expect("test: sv.control hello frame must deserialize cleanly");
    assert_eq!(hello.control_type, SylvodeControlType::Hello);
    assert_eq!(hello.cursor.as_deref(), Some("cur-hello"));

    let unknown: SylvodeControlFrame =
        serde_json::from_str(r#"{"type":"future_control_hint","extra":true}"#).expect("test: unknown control");
    assert_eq!(unknown.control_type, SylvodeControlType::Unknown);
}
