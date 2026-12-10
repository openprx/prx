//! Unit tests for `ComposioTool` schema contracts, HTTPS/secret guarantees,
//! SideEffectGate integration, and loopback TLS protocol flows.

#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::ComposioTool;
use super::operations::{
    AuthConfigRecord, ComposioAction, ConnectedAccountRecord, LATEST_TOOLKIT_VERSION, V2ActionListEnvelope,
    V3ToolListEnvelope, account_cache_slot_key, canonical_entity_id, canonical_toolkit_slug, convert_v3_tools,
    format_missing_account_guidance, infer_toolkit_from_identifier, read_connected_account_id, read_oauth_redirect_url,
    to_v2_action_code, to_v3_tool_slug, v3_execute_payload, v3_tools_query_params,
};
use super::transport::{
    ComposioHttpTransport, PRODUCTION_COMPOSIO_ORIGIN, RedactedApiCredential, default_api_origin, enforce_https_scheme,
    parse_upstream_error_detail, redact_diagnostic_text,
};
use crate::security::policy::{ApprovalGrant, RUNTIME_APPROVAL_GRANT_ARG};
use crate::security::{AutonomyLevel, SecurityPolicy, op_id};
use crate::tools::traits::{Tool, ToolCategory, ToolTier};
use reqwest::Client;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const MAX_FIXTURE_REQUEST_BYTES: usize = 16 * 1024;
const TEST_DEADLINE: Duration = Duration::from_secs(5);

fn full_policy() -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy::default())
}

fn supervised_policy() -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    })
}

fn readonly_policy() -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::ReadOnly,
        ..SecurityPolicy::default()
    })
}

struct LoopbackTlsFixture {
    listener: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    client: Client,
    origin: String,
}

impl LoopbackTlsFixture {
    async fn bind() -> anyhow::Result<Self> {
        let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])?;
        let cert_der = certified.cert.der().clone();
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into());

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)?;

        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls_cfg));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let client = Client::builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_der(cert_der.as_ref())?)
            .timeout(TEST_DEADLINE)
            .build()?;

        Ok(Self {
            listener,
            acceptor,
            client,
            origin: format!("https://{addr}"),
        })
    }

    async fn serve_once(&self, status_line: &str, response_json: &str) -> anyhow::Result<String> {
        let (tcp, _) = self.listener.accept().await?;
        let mut stream = self.acceptor.accept(tcp).await?;

        let mut buf = Vec::with_capacity(512);
        let mut header_end = None;
        while header_end.is_none() {
            let byte = stream.read_u8().await?;
            buf.push(byte);
            anyhow::ensure!(buf.len() <= MAX_FIXTURE_REQUEST_BYTES, "fixture header exceeded cap");
            if buf.ends_with(b"\r\n\r\n") {
                header_end = Some(buf.len());
            }
        }

        let head_text = std::str::from_utf8(&buf)?.to_owned();
        let content_len = head_text
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| val.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        anyhow::ensure!(
            content_len <= MAX_FIXTURE_REQUEST_BYTES,
            "fixture body content-length exceeded cap"
        );

        let mut body_bytes = vec![0_u8; content_len];
        if content_len > 0 {
            stream.read_exact(&mut body_bytes).await?;
        }
        let full_request = format!("{head_text}{}", String::from_utf8_lossy(&body_bytes));

        let reply = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_json}",
            response_json.len()
        );
        stream.write_all(reply.as_bytes()).await?;
        stream.shutdown().await?;
        Ok(full_request)
    }
}

#[tokio::test]
async fn schema_and_action_contract_match_published_goldens() {
    let tool = ComposioTool::new("prx-fixture-key", None, full_policy());
    assert_eq!(tool.name(), "composio");
    assert_eq!(tool.tier(), ToolTier::Extended);
    assert_eq!(tool.categories(), &[ToolCategory::Automation]);
    assert!(tool.description().contains("1000+"));

    crate::tools::schema::assert_flat_execution_contract(&tool, ComposioTool::execution_contract()).await;
    crate::tools::schema::action_contract::assert_action_tool_contract(
        tool.name(),
        tool.description(),
        ComposioTool::execution_contract(),
    );
}

#[test]
fn api_key_is_always_redacted_in_debug_and_error_diagnostics() {
    let raw_secret = "composio-sensitive-credential-998877";
    let credential = RedactedApiCredential::new(raw_secret);
    let transport = ComposioHttpTransport::new(raw_secret);
    let tool = ComposioTool::new(raw_secret, Some("prx_user"), full_policy());

    for formatted in [format!("{credential:?}"), format!("{transport:?}"), format!("{tool:?}")] {
        assert!(
            !formatted.contains(raw_secret),
            "Debug output must never expose raw API key: {formatted}"
        );
        assert!(
            formatted.contains("[REDACTED]"),
            "Debug output must explicitly mark credential as [REDACTED]: {formatted}"
        );
    }

    let leaked_upstream = format!("upstream rejected key {raw_secret} for connected_account_id=ca_77");
    let scrubbed = redact_diagnostic_text(&leaked_upstream, raw_secret);
    assert!(
        !scrubbed.contains(raw_secret),
        "scrubbed diagnostic leaked secret: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("connected_account_id"),
        "field name must be redacted: {scrubbed}"
    );
    assert!(scrubbed.contains("[REDACTED]"));
}

#[tokio::test]
async fn non_https_endpoints_are_rejected_before_any_socket_connection() -> anyhow::Result<()> {
    assert!(enforce_https_scheme("http://backend.composio.dev/api/v3/tools").is_err());
    assert!(enforce_https_scheme("ws://127.0.0.1:8080/api").is_err());
    assert!(enforce_https_scheme("https://").is_err());
    assert!(enforce_https_scheme("https://backend.composio.dev/api/v3/tools").is_ok());

    let plain_listener = TcpListener::bind("127.0.0.1:0").await?;
    let plain_addr = plain_listener.local_addr()?;
    let insecure_origin = format!("http://{plain_addr}");

    let client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build()?;
    let tool =
        ComposioTool::new("prx-secret-never-sent", None, full_policy()).with_test_transport(client, insecure_origin);

    let outcome = tool.execute(json!({"action": "list"})).await?;
    assert!(!outcome.success, "HTTP transport must fail closed");
    assert!(
        outcome.error.as_deref().unwrap_or_default().contains("non-HTTPS"),
        "error should explain HTTPS enforcement: {:?}",
        outcome.error
    );

    let accept_attempt = tokio::time::timeout(Duration::from_millis(40), plain_listener.accept()).await;
    assert!(
        accept_attempt.is_err(),
        "transport must reject non-HTTPS URL before opening a TCP connection or sending x-api-key"
    );
    Ok(())
}

#[test]
fn test_profile_origin_is_isolated_loopback() {
    assert_eq!(PRODUCTION_COMPOSIO_ORIGIN, "https://backend.composio.dev");
    assert!(
        default_api_origin().starts_with("https://127.0.0.1:"),
        "D-081 requires test builds to default to dead loopback HTTPS"
    );
}

#[tokio::test]
async fn list_execute_and_connect_succeed_over_loopback_tls() -> anyhow::Result<()> {
    let fixture = LoopbackTlsFixture::bind().await?;
    let tool = ComposioTool::new("prx-tls-key", Some("prx_workspace"), full_policy())
        .with_test_transport(fixture.client.clone(), fixture.origin.clone());

    // 1. Unknown action fails schema validation without hitting network.
    let bad_err = tool.execute(json!({"action": "bogus_verb"})).await.unwrap_err();
    let arg_err = bad_err
        .downcast_ref::<crate::tools::schema::ToolArgumentError>()
        .expect("test: schema argument error");
    assert!(arg_err.issues.iter().any(|item| item.path == "$.action"));

    // 2. `list` hits `/api/v3/tools` with `x-api-key`.
    let list_body = r#"{"items":[{"slug":"github-create-issue","name":"Create Issue","description":"Open an issue","toolkit":{"slug":"github"}}]}"#;
    let (list_res, seen_req) = tokio::time::timeout(TEST_DEADLINE, async {
        tokio::join!(
            tool.execute(json!({"action": "list", "app": "github"})),
            fixture.serve_once("200 OK", list_body)
        )
    })
    .await?;
    let req_text = seen_req?;
    assert!(
        req_text.starts_with("GET /api/v3/tools?"),
        "unexpected request line: {req_text}"
    );
    assert!(req_text.to_ascii_lowercase().contains("x-api-key: prx-tls-key"));
    let list_out = list_res?;
    assert!(list_out.success, "{:?}", list_out.error);
    assert!(list_out.output.contains("github-create-issue (github): Open an issue"));

    // 3. `connect` resolves auth_config then posts `/api/v3/connected_accounts/link` and caches account ID.
    let auth_cfg_json = r#"{"items":[{"id":"ac_gh_1","status":"ENABLED"}]}"#;
    let link_json = r#"{"redirect_url":"https://connect.example.test/oauth","connected_account_id":"ca_gh_99"}"#;
    let server_flow = async {
        let req1 = fixture.serve_once("200 OK", auth_cfg_json).await?;
        let req2 = fixture.serve_once("200 OK", link_json).await?;
        Ok::<_, anyhow::Error>((req1, req2))
    };
    let (connect_res, connect_reqs) = tokio::time::timeout(TEST_DEADLINE, async {
        tokio::join!(tool.execute(json!({"action": "connect", "app": "github"})), server_flow)
    })
    .await?;
    let (cfg_req, link_req) = connect_reqs?;
    assert!(cfg_req.starts_with("GET /api/v3/auth_configs?"));
    assert!(link_req.starts_with("POST /api/v3/connected_accounts/link "));
    let connect_out = connect_res?;
    assert!(connect_out.success, "{:?}", connect_out.error);
    assert!(connect_out.output.contains("https://connect.example.test/oauth"));
    assert!(connect_out.output.contains("ca_gh_99"));

    // 4. `execute` reuses cached `ca_gh_99` without an extra connected_accounts round-trip!
    let exec_json = r#"{"data":{"issue_number":42}}"#;
    let (exec_res, exec_req) = tokio::time::timeout(TEST_DEADLINE, async {
        tokio::join!(
            tool.execute(json!({
                "action": "execute",
                "tool_slug": "github-create-issue",
                "params": {"title": "Clean-room verification"}
            })),
            fixture.serve_once("200 OK", exec_json)
        )
    })
    .await?;
    let exec_req_text = exec_req?;
    assert!(exec_req_text.starts_with("POST /api/v3/tools/execute/github-create-issue "));
    assert!(exec_req_text.contains("\"connected_account_id\":\"ca_gh_99\""));
    assert!(exec_req_text.contains("\"user_id\":\"prx_workspace\""));
    let exec_out = exec_res?;
    assert!(exec_out.success, "{:?}", exec_out.error);
    assert!(exec_out.output.contains("\"issue_number\": 42"));
    Ok(())
}

#[tokio::test]
async fn side_effect_gate_and_autonomy_levels_hold_for_execute_and_connect() {
    // Read-only mode denies both `execute` and `connect`.
    let ro_tool = ComposioTool::new("prx-key", None, readonly_policy());
    let ro_exec = ro_tool
        .execute(json!({"action": "execute", "tool_slug": "gmail-send-email"}))
        .await
        .expect("test: readonly execute returns ToolResult");
    assert!(!ro_exec.success);
    assert!(ro_exec.error.as_deref().unwrap_or_default().contains("read-only mode"));

    let ro_conn = ro_tool
        .execute(json!({"action": "connect", "app": "gmail"}))
        .await
        .expect("test: readonly connect returns ToolResult");
    assert!(!ro_conn.success);
    assert!(ro_conn.error.as_deref().unwrap_or_default().contains("read-only mode"));

    // Supervised mode enforces matching ApprovalGrant with exact op_id for execute & connect,
    // while keeping read-only discovery (`list`, `list_accounts`, `connected_accounts`) ungated.
    let sup_tool = ComposioTool::new("prx-key", None, supervised_policy());

    for discovery_action in ["list", "list_accounts", "connected_accounts"] {
        let res = sup_tool
            .execute(json!({"action": discovery_action}))
            .await
            .expect("test: discovery returns ToolResult");
        assert!(
            !res.error
                .as_deref()
                .unwrap_or_default()
                .contains("requires runtime approval grant"),
            "discovery action '{discovery_action}' must never be gated: {:?}",
            res.error
        );
    }

    let unapproved_exec = sup_tool
        .execute(json!({"action": "execute", "action_name": "GMAIL_SEND_EMAIL"}))
        .await
        .expect("test: unapproved execute returns ToolResult");
    assert!(!unapproved_exec.success);
    assert!(
        unapproved_exec
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("requires runtime approval grant")
    );

    let wrong_grant_op = op_id::op_id("composio", "execute", &["SLACK_POST_MESSAGE"]);
    let mismatched_exec = sup_tool
        .execute(json!({
            "action": "execute",
            "action_name": "GMAIL_SEND_EMAIL",
            RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
                "composio", &wrong_grant_op, "fixture", None
            ),
        }))
        .await
        .expect("test: mismatched grant returns ToolResult");
    assert!(!mismatched_exec.success);
    assert!(
        mismatched_exec
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("requires runtime approval grant")
    );

    let matching_exec_op = op_id::op_id("composio", "execute", &["GMAIL_SEND_EMAIL"]);
    assert_eq!(matching_exec_op, "composio:execute:gmail_send_email");
    let approved_exec = sup_tool
        .execute(json!({
            "action": "execute",
            "action_name": "GMAIL_SEND_EMAIL",
            RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
                "composio", &matching_exec_op, "fixture", None
            ),
        }))
        .await
        .expect("test: approved execute passes gate and fails on loopback transport");
    assert!(
        !approved_exec
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("requires runtime approval grant"),
        "matching execute grant must pass SideEffectGate: {:?}",
        approved_exec.error
    );

    let unapproved_connect = sup_tool
        .execute(json!({"action": "connect", "auth_config_id": "ac_notion_1"}))
        .await
        .expect("test: unapproved connect returns ToolResult");
    assert!(!unapproved_connect.success);
    assert!(
        unapproved_connect
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("requires runtime approval grant")
    );

    let matching_connect_op = op_id::op_id("composio", "connect", &["ac_notion_1"]);
    let approved_connect = sup_tool
        .execute(json!({
            "action": "connect",
            "auth_config_id": "ac_notion_1",
            RUNTIME_APPROVAL_GRANT_ARG: ApprovalGrant::for_resource_operation(
                "composio", &matching_connect_op, "fixture", None
            ),
        }))
        .await
        .expect("test: approved connect passes gate");
    assert!(
        !approved_connect
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("requires runtime approval grant"),
        "matching connect grant must pass SideEffectGate: {:?}",
        approved_connect.error
    );

    // Full autonomy (the PRX default) traverses execute & connect with zero approval gate!
    let full_tool = ComposioTool::new("prx-key", None, full_policy());
    let full_exec = full_tool
        .execute(json!({"action": "execute", "tool_slug": "gmail-send-email"}))
        .await
        .expect("test: full autonomy execute");
    assert!(
        !full_exec.error.as_deref().unwrap_or_default().contains("approval"),
        "Full autonomy must never gate Composio execution: {:?}",
        full_exec.error
    );
}

#[test]
fn slug_normalizers_and_payload_helpers_cover_v2_and_v3_shapes() {
    assert_eq!(canonical_entity_id(None), "default");
    assert_eq!(canonical_entity_id(Some("   ")), "default");
    assert_eq!(canonical_entity_id(Some(" prx_actor ")), "prx_actor");

    assert_eq!(to_v3_tool_slug(" GMAIL_FETCH_EMAILS "), "gmail-fetch-emails");
    assert_eq!(to_v2_action_code(" gmail-fetch-emails "), "GMAIL_FETCH_EMAILS");
    assert_eq!(canonical_toolkit_slug(" GitHub__App "), "github-app");
    assert_eq!(
        infer_toolkit_from_identifier("SLACK_POST_MESSAGE").as_deref(),
        Some("slack")
    );
    assert_eq!(
        infer_toolkit_from_identifier("notion-create-page").as_deref(),
        Some("notion")
    );
    assert!(infer_toolkit_from_identifier("ping").is_none());
    assert_eq!(account_cache_slot_key("GMAIL", " prx_user "), "prx_user::gmail");

    let query_map: HashMap<String, String> = v3_tools_query_params(Some(" linear ")).into_iter().collect();
    assert_eq!(query_map.get("limit").map(String::as_str), Some("200"));
    assert_eq!(
        query_map.get("toolkit_versions").map(String::as_str),
        Some(LATEST_TOOLKIT_VERSION)
    );
    assert_eq!(query_map.get("toolkits").map(String::as_str), Some("linear"));
    assert_eq!(query_map.get("toolkit_slug").map(String::as_str), Some("linear"));

    let payload = v3_execute_payload(json!({"k": 1}), None, Some("   "));
    assert_eq!(payload["arguments"], json!({"k": 1}));
    assert_eq!(payload["version"], json!(LATEST_TOOLKIT_VERSION));
    assert!(payload.get("user_id").is_none());
    assert!(payload.get("connected_account_id").is_none());

    let hint = format_missing_account_guidance(Some("gmail"), Some("prx_user"), None);
    assert!(hint.contains("list_accounts") && hint.contains("gmail") && hint.contains("prx_user"));
    assert_eq!(
        format_missing_account_guidance(Some("gmail"), Some("prx_user"), Some("ca_1")),
        ""
    );

    assert_eq!(
        read_oauth_redirect_url(&json!({"data": {"redirectUrl": "https://oauth.example/v2"}})).as_deref(),
        Some("https://oauth.example/v2")
    );
    assert_eq!(
        read_connected_account_id(&json!({"data": {"connectedAccountId": "ca_55"}})).as_deref(),
        Some("ca_55")
    );
    assert_eq!(
        parse_upstream_error_detail(r#"{"error":{"message":"quota exceeded"}}"#).as_deref(),
        Some("quota exceeded")
    );
}

#[test]
fn wire_envelopes_and_account_selection_handle_edge_cases() {
    let raw_v3 =
        r#"{"items":[{"slug":"slack-send","name":"Send","description":"Post msg","toolkit":{"slug":"slack"}}]}"#;
    let parsed_v3: V3ToolListEnvelope = serde_json::from_str(raw_v3).unwrap();
    let actions = convert_v3_tools(parsed_v3.items);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].name, "slack-send");
    assert_eq!(actions[0].app_name.as_deref(), Some("slack"));

    let empty_v2: V2ActionListEnvelope = serde_json::from_str("{}").unwrap();
    assert!(empty_v2.items.is_empty());

    let null_action: ComposioAction =
        serde_json::from_str(r#"{"name":"A","appName":null,"description":null,"enabled":false}"#).unwrap();
    assert!(!null_action.enabled && null_action.app_name.is_none());

    let records = [
        ConnectedAccountRecord {
            id: "ca_expired".to_owned(),
            status: "EXPIRED".to_owned(),
            toolkit: None,
        },
        ConnectedAccountRecord {
            id: "ca_ready".to_owned(),
            status: "ACTIVE".to_owned(),
            toolkit: None,
        },
    ];
    let first_usable = records.iter().find(|r| r.can_execute()).map(|r| r.id.as_str());
    assert_eq!(first_usable, Some("ca_ready"));

    let active_cfg = AuthConfigRecord {
        id: "cfg_a".to_owned(),
        status: Some("ENABLED".to_owned()),
        enabled: None,
    };
    let inactive_cfg = AuthConfigRecord {
        id: "cfg_b".to_owned(),
        status: Some("DISABLED".to_owned()),
        enabled: Some(false),
    };
    assert!(active_cfg.is_active());
    assert!(!inactive_cfg.is_active());
}
