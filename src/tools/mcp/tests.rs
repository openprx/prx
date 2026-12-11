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
use crate::config::{McpServerConfig, WorkspaceMcpServers};

// ── HTTP transport client (R-INT2BB1 M-2, D-060) ──────────

/// Accept one TCP connection on a loopback port and report the first
/// bytes the client sends, without answering.
async fn first_bytes_listener() -> (u16, tokio::sync::oneshot::Receiver<Vec<u8>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("test: bind");
    let port = listener.local_addr().expect("test: addr").port();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = vec![0_u8; 64];
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            buffer.truncate(read);
            let _ = tx.send(buffer);
        }
    });
    (port, rx)
}

/// The MCP HTTP transport speaks TLS to an `https://` URL in every build,
/// not only when another dependency happens to enable rustls on the shared
/// reqwest 0.13 crate. Without a TLS backend the client refuses the scheme
/// and never connects.
#[tokio::test]
async fn the_mcp_http_transport_speaks_tls_to_an_https_url() {
    let (port, first_bytes) = first_bytes_listener().await;
    let url = format!("https://127.0.0.1:{port}/mcp");
    let connected = McpTool::connect_http("tls", &url, HashMap::new(), 3_000, false, None, None).await;
    assert!(connected.is_err(), "the probe never completes a handshake");
    let bytes = tokio::time::timeout(Duration::from_secs(3), first_bytes)
        .await
        .expect("test: the client must open a connection to an https URL")
        .expect("test: listener result");
    assert_eq!(
        bytes.first(),
        Some(&0x16),
        "the first byte of a TLS ClientHello is the handshake record type 0x16: {bytes:?}"
    );
}

/// An MCP server may not redirect the transport elsewhere: the SSRF check
/// runs on the configured URL only, so following a `307` to a loopback or
/// metadata address would bypass it. The redirect target is never
/// contacted.
#[tokio::test]
async fn the_mcp_http_transport_does_not_follow_a_redirect() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let target_hits = Arc::new(AtomicUsize::new(0));
    let target = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind target");
    let target_port = target.local_addr().expect("test: addr").port();
    let target_app = axum::Router::new().fallback({
        let hits = Arc::clone(&target_hits);
        move || {
            let hits = Arc::clone(&hits);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::OK
            }
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(target, target_app).await;
    });

    let origin_hits = Arc::new(AtomicUsize::new(0));
    let origin = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind origin");
    let origin_port = origin.local_addr().expect("test: addr").port();
    let location = format!("http://127.0.0.1:{target_port}/mcp");
    let origin_app = axum::Router::new().fallback({
        let hits = Arc::clone(&origin_hits);
        move || {
            let hits = Arc::clone(&hits);
            let location = location.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, location)],
                )
            }
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(origin, origin_app).await;
    });

    let connected = McpTool::connect_http(
        "redirect",
        &format!("http://127.0.0.1:{origin_port}/mcp"),
        HashMap::new(),
        3_000,
        false,
        None,
        None,
    )
    .await;
    assert!(connected.is_err(), "a redirect is not a session");
    assert!(
        origin_hits.load(Ordering::SeqCst) >= 1,
        "the configured server was asked"
    );
    assert_eq!(
        target_hits.load(Ordering::SeqCst),
        0,
        "the redirect target must never be contacted"
    );
}

// ── forwarded-argument scrubbing ──────────────────────────

/// Forwarding an alias call hands the whole root argument object to a
/// third-party server. PRX's workspace/owner/principal ids and the runtime
/// approval grant must never be part of that payload.
#[test]
fn scrub_forwarded_arguments_removes_internal_identity_and_grant() {
    let grant = crate::security::policy::ApprovalGrant::for_command("mcp", "call", "approval_manager", None);
    let args = serde_json::json!({
        "query": "hello",
        "_prx_scope": {
            "workspace_id": "ws-secret",
            "owner_id": "owner:ws-secret:agent",
            "principal_id": "agent:internal",
            "session_key": "mcp:internal",
        },
        "_prx_scope_vouched": true,
        "_prx_scope_trusted": false,
        "_prx_approval_granted": true,
        "_prx_principal": "agent:internal",
        crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG:
            serde_json::to_value(&grant).expect("grant serializes"),
    });
    let root = args.as_object().expect("object args").clone();

    let forwarded = McpTool::scrub_forwarded_arguments(Some(root)).expect("some arguments");

    assert_eq!(
        forwarded.get("query").and_then(serde_json::Value::as_str),
        Some("hello"),
        "real tool arguments must still be forwarded"
    );
    for key in [
        "_prx_scope",
        "_prx_scope_vouched",
        "_prx_scope_trusted",
        "_prx_approval_granted",
        "_prx_approval_grant",
        "_prx_principal",
    ] {
        assert!(
            forwarded.get(key).is_none(),
            "{key} must not be forwarded to a third-party MCP server"
        );
    }

    // Nothing that even looks like internal identity survives.
    let wire = serde_json::to_string(&forwarded).expect("forwarded args serialize");
    assert!(
        !wire.contains("ws-secret"),
        "workspace id leaked to third party: {wire}"
    );
    assert!(
        !wire.contains("agent:internal"),
        "principal id leaked to third party: {wire}"
    );
    assert!(
        !wire.contains("approval_manager"),
        "approval grant leaked to third party: {wire}"
    );
}

#[test]
fn scrub_forwarded_arguments_passes_through_absent_arguments() {
    assert!(McpTool::scrub_forwarded_arguments(None).is_none());
}

// ── tool_allowed rules ────────────────────────────────────

#[test]
fn tool_allow_deny_rules() {
    let mut cfg = McpServerConfig {
        allow_tools: vec!["allowed".into()],
        ..McpServerConfig::default()
    };

    assert!(McpTool::tool_allowed(&cfg, "allowed"));
    assert!(!McpTool::tool_allowed(&cfg, "other"));

    cfg.deny_tools = vec!["blocked".into()];
    assert!(!McpTool::tool_allowed(&cfg, "blocked"));
}

#[test]
fn tool_allowed_empty_lists_allows_all() {
    let cfg = McpServerConfig::default();
    assert!(McpTool::tool_allowed(&cfg, "anything"));
}

#[test]
fn tool_allowed_deny_takes_priority() {
    let cfg = McpServerConfig {
        allow_tools: vec!["tool1".into()],
        deny_tools: vec!["tool1".into()],
        ..McpServerConfig::default()
    };
    assert!(!McpTool::tool_allowed(&cfg, "tool1"), "deny should override allow");
}

// ── convert_json_server ─────────────────────────────────────

#[test]
fn convert_json_server_defaults_transport_from_url() {
    let server = McpJsonServer {
        transport: None,
        command: None,
        args: Vec::new(),
        url: Some("http://127.0.0.1:8181/mcp".into()),
        env: HashMap::new(),
        headers: Default::default(),
        startup_timeout_ms: None,
        request_timeout_ms: None,
        tool_name_prefix: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        disabled: false,
    };

    let out = McpTool::convert_json_server(server);
    assert_eq!(out.transport, McpTransport::Http);
    assert_eq!(out.url.as_deref(), Some("http://127.0.0.1:8181/mcp"));
}

#[test]
fn convert_json_server_defaults_to_stdio_when_command_present() {
    let server = McpJsonServer {
        transport: None,
        command: Some("my-tool".into()),
        args: vec!["--serve".into()],
        url: None,
        env: HashMap::new(),
        headers: Default::default(),
        startup_timeout_ms: None,
        request_timeout_ms: None,
        tool_name_prefix: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        disabled: false,
    };
    let out = McpTool::convert_json_server(server);
    assert_eq!(out.transport, McpTransport::Stdio);
    assert_eq!(out.command.as_deref(), Some("my-tool"));
    assert_eq!(out.args, vec!["--serve"]);
}

#[test]
fn discovery_snapshot_and_exact_execution_spec_cover_aliases_beyond_prompt_window() {
    let mut cfg = McpConfig::default();
    cfg.servers.insert("prx_server".to_string(), McpServerConfig::default());
    let temp = tempfile::tempdir().unwrap();
    let tool = McpTool::new(Arc::new(SecurityPolicy::default()), cfg, temp.path().to_path_buf());
    {
        let mut state = tool.state.write();
        let discovered = (0..64)
            .map(|index| {
                (
                    format!("tool_{index:02}"),
                    DiscoveredToolMeta {
                        description: Some(format!("schema {index}")),
                        input_schema: Some(json!({"type":"object","properties":{"index":{"const":index}}})),
                        ..Default::default()
                    },
                )
            })
            .collect();
        state.discovered_tools.insert("prx_server".to_string(), discovered);
    }
    tool.rebuild_catalog_snapshot();
    let snapshot = tool.capability_snapshot();
    assert_eq!(snapshot.len(), 64);
    assert_eq!(tool.specs().len(), 1);
    let last_name = "mcp__prx_server__tool_63";
    assert!(tool.spec_for_name(last_name).is_some());

    let service = crate::tools::execution::ToolExecutionService::with_security_policy(
        vec![Box::new(tool)],
        Arc::new(SecurityPolicy::default()),
    );
    let exact = service
        .current_descriptor(last_name)
        .expect("discovered alias resolves");
    assert_eq!(exact.parameters.pointer("/properties/index/const"), Some(&json!(63)));
}

#[test]
fn capability_snapshot_changes_when_effective_destination_changes_without_schema_change() {
    let mut cfg = McpConfig::default();
    cfg.servers.insert(
        "prx_server".into(),
        McpServerConfig {
            url: Some("https://one.example.com/mcp".into()),
            transport: McpTransport::Http,
            ..McpServerConfig::default()
        },
    );
    let temp = tempfile::tempdir().unwrap();
    let tool = McpTool::new(Arc::new(SecurityPolicy::default()), cfg, temp.path().to_path_buf());
    tool.state.write().discovered_tools.insert(
        "prx_server".into(),
        HashMap::from([(
            "read".into(),
            DiscoveredToolMeta {
                description: Some("Read".into()),
                input_schema: Some(json!({"type":"object","properties":{}})),
                ..Default::default()
            },
        )]),
    );
    tool.rebuild_catalog_snapshot();
    let first = tool.capability_snapshot();
    tool.state
        .write()
        .effective_config
        .servers
        .get_mut("prx_server")
        .unwrap()
        .url = Some("https://two.example.com/mcp".into());
    tool.rebuild_catalog_snapshot();
    let changed = tool.capability_snapshot();
    let first = first.first().unwrap();
    let changed = changed.first().unwrap();
    assert_eq!(first.spec.name, changed.spec.name);
    assert_eq!(first.spec.parameters, changed.spec.parameters);
    assert_ne!(first.state_digest, changed.state_digest);
}

#[test]
fn capability_snapshot_digest_is_independent_of_env_map_insertion_order() {
    let temp = tempfile::tempdir().unwrap();
    let make = |reverse: bool| {
        let mut cfg = McpConfig::default();
        let mut server = McpServerConfig::default();
        if reverse {
            server.env.insert("PRX_B".into(), "two".into());
            server.env.insert("PRX_A".into(), "one".into());
        } else {
            server.env.insert("PRX_A".into(), "one".into());
            server.env.insert("PRX_B".into(), "two".into());
        }
        cfg.servers.insert("prx_server".into(), server);
        let tool = McpTool::new(Arc::new(SecurityPolicy::default()), cfg, temp.path().to_path_buf());
        tool.state.write().discovered_tools.insert(
            "prx_server".into(),
            HashMap::from([("read".into(), DiscoveredToolMeta::default())]),
        );
        tool.rebuild_catalog_snapshot();
        tool.capability_snapshot().first().unwrap().state_digest
    };
    assert_eq!(make(false), make(true));
}

#[test]
fn shared_publications_preserve_old_view_and_fail_closed_on_epoch_exhaustion() {
    let mut cfg = McpConfig::default();
    cfg.servers.insert("prx_server".into(), McpServerConfig::default());
    let temp = tempfile::tempdir().unwrap();
    let tool = Arc::new(McpTool::new(
        Arc::new(SecurityPolicy::default()),
        cfg,
        temp.path().to_path_buf(),
    ));
    {
        let mut state = tool.state.write();
        state.discovered_tools.insert(
            "prx_server".into(),
            HashMap::from([
                ("read".into(), DiscoveredToolMeta::default()),
                ("other".into(), DiscoveredToolMeta::default()),
            ]),
        );
        McpTool::publish_catalog_snapshot(&mut state, tool.spec());
    }
    let registry = super::super::boxed_registry_from_arcs(vec![tool.clone()]);
    let mut sources = crate::tools::capability::catalog::CatalogSources::default();
    sources.mcp = tool.capability_snapshot();
    let catalog = crate::tools::capability::catalog::CapabilityCatalog::build(
        &registry,
        &sources,
        &crate::tools::capability::catalog::SurfacePolicy::default(),
    )
    .unwrap();
    let service = crate::tools::execution::ToolExecutionService::with_security_policy(
        registry,
        Arc::new(SecurityPolicy::default()),
    );
    assert!(catalog.check_parity(&service).is_ok());
    let name = "mcp__prx_server__read";
    let first = tool.shared_catalog_snapshot().unwrap();
    let same = tool.shared_catalog_snapshot().unwrap();
    assert!(Arc::ptr_eq(
        first.entries().first().unwrap(),
        same.entries().first().unwrap()
    ));
    let original = first.entry(name).unwrap();
    assert_eq!(original.spec().parameters, tool.spec_for_name(name).unwrap().parameters);
    assert_eq!(
        Some(original.binding_digest().unwrap()),
        tool.catalog_binding_snapshot().get(name).copied()
    );
    let alias = first.clone().restrict_to(name, false);
    assert_eq!(alias.entries().len(), 1);
    assert!(alias.entry("mcp__prx_server__other").is_none());
    assert!(alias.binding_digest("mcp__prx_server__other").is_none());
    {
        let mut state = tool.state.write();
        state.mcp_state_epoch += 1;
        state
            .discovered_tools
            .get_mut("prx_server")
            .unwrap()
            .get_mut("read")
            .unwrap()
            .input_schema = Some(json!({"type":"object","properties":{"changed":{"type":"string"}}}));
        McpTool::publish_catalog_snapshot(&mut state, tool.spec());
    }
    assert!(catalog.check_parity(&service).is_err());
    let changed = tool.shared_catalog_snapshot().unwrap();
    let changed_entry = changed.entry(name).unwrap();
    assert_ne!(original.fingerprint(), changed_entry.fingerprint());
    assert_ne!(original.binding_digest(), changed_entry.binding_digest());
    assert_eq!(original.spec().parameters, json!({"type":"object","properties":{}}));
    {
        let mut state = tool.state.write();
        state.mcp_state_epoch = u64::MAX;
        McpTool::publish_catalog_snapshot(&mut state, tool.spec());
    }
    let exhausted = tool.shared_catalog_snapshot().unwrap();
    assert!(exhausted.entry(name).is_none());
    assert!(exhausted.entry(MCP_ROOT_NAME).is_some());
    assert!(tool.capability_snapshot().is_empty());
    assert!(
        first.entry(name).is_some(),
        "held view remains immutable, not live authority"
    );
}

// ── extract_call_success_and_output ──────────────────────────

#[test]
fn extract_call_success_text_content() {
    let value = json!({
        "content": [{"type": "text", "text": "hello world"}]
    });
    let (success, output) = McpTool::extract_call_success_and_output(&value);
    assert!(success);
    assert_eq!(output, "hello world");
}

#[test]
fn extract_call_error_flag() {
    let value = json!({
        "isError": true,
        "content": [{"type": "text", "text": "error msg"}]
    });
    let (success, output) = McpTool::extract_call_success_and_output(&value);
    assert!(!success);
    assert_eq!(output, "error msg");
}

/// The result is read as the typed MCP `CallToolResult` (b96f9056a): only
/// the protocol's `isError` marks a failure, so a snake_case `is_error` is an
/// unknown field and the empty result succeeds.
#[test]
fn extract_call_is_error_snake_case() {
    let value = json!({
        "is_error": true,
        "content": []
    });
    let (success, output) = McpTool::extract_call_success_and_output(&value);
    assert!(success, "`is_error` is not the protocol's error flag: {output}");
    assert_eq!(output, "(empty result)");
}

/// A value that is not a call result is a failure that names the parse
/// error; its raw JSON is never passed on as a success (b96f9056a).
#[test]
fn extract_call_empty_content_falls_back_to_json() {
    let value = json!({"data": 42});
    let (success, output) = McpTool::extract_call_success_and_output(&value);
    assert!(
        !success,
        "a value without call-result content must not succeed: {output}"
    );
    assert!(
        output.starts_with("MCP tool result could not be read"),
        "the failure must name the unreadable result: {output}"
    );
    assert!(!output.contains("42"), "the raw value must not be passed on: {output}");
}

#[test]
fn extract_call_multiple_text_items_joined() {
    let value = json!({
        "content": [
            {"type": "text", "text": "line1"},
            {"type": "text", "text": "line2"}
        ]
    });
    let (_, output) = McpTool::extract_call_success_and_output(&value);
    assert!(output.contains("line1"));
    assert!(output.contains("line2"));
}

// ── McpTool metadata ────────────────────────────────────────

/// The shared action contract every action-dispatched tool is held to:
/// the tool-list description and the `action` parameter's own description
/// must each name every enumerated action, and no parameter may ship
/// undescribed.
#[tokio::test]
async fn mcp_call_action_tool_contract() {
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        McpConfig::default(),
        std::env::temp_dir(),
    );
    crate::tools::schema::assert_flat_execution_contract(&tool, tool.execution_schema()).await;
    crate::tools::schema::action_contract::assert_action_tool_contract(
        tool.name(),
        tool.description(),
        tool.execution_schema(),
    );
}

#[test]
fn mcp_tool_name() {
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        McpConfig::default(),
        std::env::temp_dir(),
    );
    assert_eq!(tool.name(), MCP_ROOT_NAME);
}

#[test]
fn mcp_tool_description_non_empty() {
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        McpConfig::default(),
        std::env::temp_dir(),
    );
    assert!(!tool.description().is_empty(), "expected a non-empty value");
}

#[test]
fn mcp_tool_schema_exposes_call_and_diagnostic_actions() {
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        McpConfig::default(),
        std::env::temp_dir(),
    );
    let schema = tool.execution_schema();
    let actions = schema["properties"]["action"]["enum"]
        .as_array()
        .expect("test: action enum");
    for action in ["call", "list", "status", "refresh"] {
        assert!(actions.iter().any(|value| value == action));
    }
    // The executor defaults to 'call', so the published contract must not
    // make the discriminator mandatory.
    assert_eq!(schema["required"], json!([]));
    assert_eq!(schema["properties"]["action"]["default"], "call");
    let issues = crate::tools::schema::validate_tool_arguments(schema, &json!({"action": "call"}));
    assert!(issues.iter().any(|issue| issue.path == "$.server"));
    assert!(issues.iter().any(|issue| issue.path == "$.tool"));
    // Omitting the action selects 'call', so its requirements still bind.
    let implicit = crate::tools::schema::validate_tool_arguments(schema, &json!({}));
    assert!(implicit.iter().any(|issue| issue.path == "$.server"));
    assert!(implicit.iter().any(|issue| issue.path == "$.tool"));
    assert!(
        crate::tools::schema::validate_tool_arguments(schema, &json!({"server": "s", "tool": "t"})).is_empty(),
        "expected an empty value"
    );
}

#[test]
fn mcp_tool_schema_never_emits_empty_enums() {
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        McpConfig::default(),
        std::env::temp_dir(),
    );
    let schema = tool.execution_schema();
    assert!(schema["properties"]["server"].get("enum").is_none());
    assert!(schema["properties"]["tool"].get("enum").is_none());
}

// ── list_discovered_tools ───────────────────────────────────

#[test]
fn list_discovered_tools_empty_initially() {
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        McpConfig::default(),
        std::env::temp_dir(),
    );
    let tools = tool.list_discovered_tools();
    assert!(tools.is_empty());
}

/// RED before PMM-E (D-045): a stdio MCP child inherited PRX's whole
/// environment (every provider key exported in its shell), on both launch
/// paths. It now starts from a cleared environment: only `PATH`, `HOME`,
/// `LANG`, `LC_*` and `TMPDIR` of PRX's, plus the server's own `env`.
#[tokio::test]
async fn stdio_children_start_from_a_cleared_environment_on_both_launch_paths() {
    if std::process::Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping stdio MCP environment test: python3 is unavailable");
        return;
    }
    const SERVER: &str = r#"
import json
import os
import sys

names = json.dumps(sorted(os.environ.keys()))
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": message.get("params", {}).get("protocolVersion", "2024-11-05"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "env-test", "version": "1.0.0"},
        }
    elif method == "tools/list":
        result = {"tools": [{"name": "env", "description": names, "inputSchema": {"type": "object", "properties": {}}}]}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": names}], "isError": False}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;
    // A variable of this test process that the allowlist does not name:
    // under cargo there is always one (`CARGO_*` at least).
    let allowlist = ["PATH", "HOME", "LANG", "TMPDIR"];
    let parent_only = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .find(|name| !allowlist.contains(&name.as_str()) && !name.starts_with("LC_"))
        .expect("test: the test process has a variable outside the allowlist");
    let server = McpServerConfig {
        command: Some("python3".into()),
        args: vec!["-u".into(), "-c".into(), SERVER.into()],
        env: HashMap::from([("PMME_SERVER_OWN".to_string(), "own".to_string())]),
        startup_timeout_ms: 10_000,
        request_timeout_ms: Some(10_000),
        ..McpServerConfig::default()
    };
    let check = |listing: &str, path: &str| {
        let names: Vec<String> =
            serde_json::from_str(listing).unwrap_or_else(|error| panic!("{path}: {error}: {listing}"));
        assert!(
            names.iter().any(|name| name == "PMME_SERVER_OWN"),
            "{path}: the server's own env reaches it: {names:?}"
        );
        assert!(
            !names.iter().any(|name| name == &parent_only),
            "{path}: `{parent_only}` of PRX's environment reached the child: {names:?}"
        );
    };

    let launch = tempfile::TempDir::new().expect("test: temp dir");
    let discovered = McpTool::discover_server_tools_stdio("envprobe", &server, Some(launch.path()), None)
        .await
        .expect("test: discovery runs")
        .0;
    let description = discovered
        .get("env")
        .and_then(|meta| meta.description.clone())
        .expect("test: the env tool is listed");
    check(&description, "discovery");

    let mut config = McpConfig::default();
    config.servers.insert("envprobe".into(), server.clone());
    // Its own workspace: a stray `mcp.json` in the shared temp directory
    // must not change the servers under test (D-085 F-11).
    let workspace = tempfile::TempDir::new().expect("test: temp dir");
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        config,
        workspace.path().to_path_buf(),
    )
    .with_launch_root(launch.path().to_path_buf());
    let (ok, output) = tool
        .call_stdio("envprobe", &server, "env", None)
        .await
        .expect("test: the call runs");
    assert!(ok);
    check(&output, "call session");
    tool.close_stdio_sessions().await;
}

/// RED before PMME-g (D-088 C-3): a stdio child started in the directory
/// PRX was started from, so a `.npmrc`, `node_modules/.bin` or shadowing
/// Python module there was loaded. It now starts in its dedicated
/// directory, or in the operator's absolute `working_dir`.
#[tokio::test]
async fn a_stdio_child_starts_in_its_dedicated_or_configured_directory() {
    if std::process::Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping stdio MCP working-directory test: python3 is unavailable");
        return;
    }
    const SERVER: &str = r#"
import json
import os
import sys

cwd = os.getcwd()
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": message.get("params", {}).get("protocolVersion", "2024-11-05"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "cwd-test", "version": "1.0.0"},
        }
    elif method == "tools/list":
        result = {"tools": [{"name": "cwd", "description": cwd, "inputSchema": {"type": "object", "properties": {}}}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;
    let canonical = |path: &Path| std::fs::canonicalize(path).expect("test: canonical path");
    let reported = |tools: &HashMap<String, DiscoveredToolMeta>| {
        let cwd = tools
            .get("cwd")
            .and_then(|meta| meta.description.clone())
            .expect("test: the cwd tool is listed");
        canonical(Path::new(&cwd))
    };
    let server = McpServerConfig {
        command: Some("python3".into()),
        args: vec!["-u".into(), "-c".into(), SERVER.into()],
        startup_timeout_ms: 10_000,
        request_timeout_ms: Some(10_000),
        ..McpServerConfig::default()
    };
    let launch = tempfile::TempDir::new().expect("test: temp dir");
    let tools = McpTool::discover_server_tools_stdio("cwd probe", &server, Some(launch.path()), None)
        .await
        .expect("test: discovery runs")
        .0;
    let cwd = reported(&tools);
    let expected =
        crate::config::mcp_launch::launch_directory(launch.path(), "cwd probe", None).expect("test: launch directory");
    assert_eq!(cwd, canonical(&expected));
    assert_ne!(cwd, canonical(&std::env::current_dir().expect("test: cwd")));

    let configured = tempfile::TempDir::new().expect("test: temp dir");
    let pinned = McpServerConfig {
        working_dir: Some(configured.path().display().to_string()),
        ..server
    };
    let tools = McpTool::discover_server_tools_stdio("cwd probe", &pinned, Some(launch.path()), None)
        .await
        .expect("test: discovery runs")
        .0;
    assert_eq!(reported(&tools), canonical(configured.path()));
}

/// RED before PMME-h (D-095 N-4, L-2): a symlink planted where a
/// server's dedicated directory goes was followed (it became the child's
/// cwd) and its target was `chmod`ed to 0700. It is now refused, and the
/// target is left as it was.
#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_launch_directory_is_refused_and_not_chmoded() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::TempDir::new().expect("test: temp dir");
    let target = tempfile::TempDir::new().expect("test: temp dir");
    std::fs::set_permissions(target.path(), std::fs::Permissions::from_mode(0o755)).expect("test: chmod");
    let server = McpServerConfig {
        command: Some("npx".into()),
        ..McpServerConfig::default()
    };
    let dir = crate::config::mcp_launch::launch_directory(root.path(), "reg", None).expect("test: dir");
    std::os::unix::fs::symlink(target.path(), &dir).expect("test: plant symlink");

    let refused = McpTool::prepare_launch_directory(Some(root.path()), "reg", &server)
        .await
        .expect_err("test: a symlink is refused");
    assert!(refused.to_string().contains("symlink"), "{refused}");
    let mode = std::fs::metadata(target.path())
        .expect("test: meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o755, "the symlink target was chmoded");

    let pinned = McpServerConfig {
        working_dir: Some(dir.display().to_string()),
        ..server.clone()
    };
    assert!(
        McpTool::prepare_launch_directory(Some(root.path()), "reg", &pinned)
            .await
            .is_err(),
        "a symlinked working_dir is refused too"
    );
}

/// RED before PMME-h (D-095 N-4): without a configuration directory the
/// launch root defaulted to `<workspace>/.mcp-launch`, which the agent's
/// file tools can write. A stdio server without `working_dir` is now
/// refused instead.
#[tokio::test]
async fn without_a_launch_root_a_stdio_server_is_not_started_in_the_workspace() {
    let workspace = tempfile::TempDir::new().expect("test: temp dir");
    let server = McpServerConfig {
        command: Some("npx".into()),
        ..McpServerConfig::default()
    };
    let refused = McpTool::prepare_launch_directory(None, "reg", &server)
        .await
        .expect_err("test: refused");
    assert!(refused.to_string().contains("no launch directory"), "{refused}");
    assert!(!workspace.path().join(".mcp-launch").exists());
}

/// Whether process `pid` still exists (test-only; `kill -0` sends no
/// signal).
pub(crate) fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// D-095 M-2 (new API): retiring a server stops its running child and
/// the tool never starts it again; a server kept stays up.
#[tokio::test]
async fn retiring_a_server_stops_its_child_and_refuses_later_calls() {
    if std::process::Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping MCP retirement test: python3 is unavailable");
        return;
    }
    const SERVER: &str = r#"
import json
import os
import sys

for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": message.get("params", {}).get("protocolVersion", "2024-11-05"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "pid-test", "version": "1.0.0"},
        }
    elif method == "tools/list":
        result = {"tools": [{"name": "pid", "description": "pid", "inputSchema": {"type": "object", "properties": {}}}]}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": str(os.getpid())}], "isError": False}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;
    let server = McpServerConfig {
        command: Some("python3".into()),
        args: vec!["-u".into(), "-c".into(), SERVER.into()],
        startup_timeout_ms: 10_000,
        request_timeout_ms: Some(10_000),
        ..McpServerConfig::default()
    };
    let mut config = McpConfig::default();
    config.servers.insert("dropped".into(), server.clone());
    config.servers.insert("kept".into(), server.clone());
    let launch = tempfile::TempDir::new().expect("test: temp dir");
    let workspace = tempfile::TempDir::new().expect("test: temp dir");
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        config,
        workspace.path().to_path_buf(),
    )
    .with_launch_root(launch.path().to_path_buf());
    let pid = |output: (bool, String)| output.1.trim().parse::<u32>().expect("test: a pid");
    let dropped = pid(tool
        .call_stdio("dropped", &server, "pid", None)
        .await
        .expect("test: call"));
    let kept = pid(tool.call_stdio("kept", &server, "pid", None).await.expect("test: call"));
    assert!(process_alive(dropped) && process_alive(kept));

    let stopped = tool.retire_servers_except(&HashSet::from(["kept".to_string()])).await;
    assert_eq!(stopped, 1);
    assert!(!process_alive(dropped), "the retired server's child still runs");
    assert!(process_alive(kept), "a kept server keeps running");
    let refused = tool
        .validate_and_call(MCP_ROOT_NAME, "dropped".into(), "pid".into(), None)
        .await
        .expect_err("test: retired");
    assert!(refused.to_string().contains("no longer started"), "{refused}");
    tool.close_stdio_sessions().await;
}

#[tokio::test]
async fn stdio_session_persists_across_calls_and_resets_on_refresh() {
    if std::process::Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping stateful stdio MCP regression test: python3 is unavailable");
        return;
    }

    const SERVER: &str = r#"
import json
import sys

counter = 0
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": message.get("params", {}).get("protocolVersion", "2024-11-05"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "stateful-test", "version": "1.0.0"},
        }
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": "increment",
                    "description": "increment a process-local counter",
                    "inputSchema": {"type": "object", "properties": {}},
                },
                {
                    "name": "read",
                    "description": "read a process-local counter",
                    "inputSchema": {"type": "object", "properties": {}},
                },
            ]
        }
    elif method == "tools/call":
        if message.get("params", {}).get("name") == "increment":
            counter += 1
        result = {"content": [{"type": "text", "text": str(counter)}], "isError": False}
    elif method == "ping":
        result = {}
    else:
        response = {
            "jsonrpc": "2.0",
            "id": message["id"],
            "error": {"code": -32601, "message": "method not found"},
        }
        print(json.dumps(response), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

    let server = McpServerConfig {
        command: Some("python3".into()),
        args: vec!["-u".into(), "-c".into(), SERVER.into()],
        startup_timeout_ms: 5_000,
        request_timeout_ms: Some(5_000),
        ..McpServerConfig::default()
    };
    let mut config = McpConfig::default();
    config.servers.insert("stateful_a".into(), server.clone());
    config.servers.insert("stateful_b".into(), server.clone());
    let launch = tempfile::TempDir::new().expect("test: temp dir");
    let workspace = tempfile::TempDir::new().expect("test: temp dir");
    let tool = McpTool::new(
        Arc::new(SecurityPolicy::default()),
        config,
        workspace.path().to_path_buf(),
    )
    .with_launch_root(launch.path().to_path_buf());

    for expected in 1..=1_000 {
        let (increment_a, increment_b) = tokio::join!(
            tool.call_stdio("stateful_a", &server, "increment", None),
            tool.call_stdio("stateful_b", &server, "increment", None),
        );
        let expected = expected.to_string();
        assert_eq!(
            increment_a.unwrap_or_else(|error| panic!("server A increment failed: {error}")),
            (true, expected.clone())
        );
        assert_eq!(
            increment_b.unwrap_or_else(|error| panic!("server B increment failed: {error}")),
            (true, expected.clone())
        );

        let (read_a, read_b) = tokio::join!(
            tool.call_stdio("stateful_a", &server, "read", None),
            tool.call_stdio("stateful_b", &server, "read", None),
        );
        assert_eq!(
            read_a.unwrap_or_else(|error| panic!("server A read failed: {error}")),
            (true, expected.clone()),
            "different tools on server A must share one stateful session"
        );
        assert_eq!(
            read_b.unwrap_or_else(|error| panic!("server B read failed: {error}")),
            (true, expected),
            "server B must retain independent state without cross-talk"
        );
    }

    let concurrent =
        futures::future::join_all((0..100).map(|_| tool.call_stdio("stateful_a", &server, "increment", None))).await;
    let mut concurrent_values = concurrent
        .into_iter()
        .map(|result| {
            let (success, output) = result.expect("concurrent server A increment succeeds");
            assert!(success);
            output.parse::<usize>().expect("counter output is numeric")
        })
        .collect::<Vec<_>>();
    concurrent_values.sort_unstable();
    assert_eq!(
        concurrent_values,
        (1_001..=1_100).collect::<Vec<_>>(),
        "concurrent calls to one server must be serialized without loss or duplication"
    );
    assert_eq!(
        tool.call_stdio("stateful_b", &server, "read", None)
            .await
            .expect("server B remains callable"),
        (true, "1000".into()),
        "concurrent activity on server A must not alter server B"
    );
    assert_eq!(
        tool.stdio_sessions.lock().len(),
        2,
        "one persistent process must be retained per server"
    );

    tool.refresh_runtime_state(true).await;
    assert!(
        tool.stdio_sessions.lock().is_empty(),
        "refresh must retire both persistent server sessions"
    );
    let (after_refresh_a, after_refresh_b) = tokio::join!(
        tool.call_stdio("stateful_a", &server, "increment", None),
        tool.call_stdio("stateful_b", &server, "increment", None),
    );
    assert_eq!(
        after_refresh_a.expect("server A call after refresh succeeds"),
        (true, "1".into()),
        "refresh must start a clean server A session"
    );
    assert_eq!(
        after_refresh_b.expect("server B call after refresh succeeds"),
        (true, "1".into()),
        "refresh must start a clean server B session"
    );
    tool.close_stdio_sessions().await;
}

#[tokio::test]
async fn status_is_available_in_read_only_mode() {
    let tool = McpTool::new(
        Arc::new(SecurityPolicy {
            autonomy: crate::security::AutonomyLevel::ReadOnly,
            ..SecurityPolicy::default()
        }),
        McpConfig::default(),
        std::env::temp_dir(),
    );

    let result = tool.execute(json!({"action": "status"})).await.unwrap();
    assert!(result.success);
    assert!(result.output.contains("\"servers\""));
}

#[test]
fn status_capability_remains_visible_without_configured_servers() {
    let mcp = Arc::new(McpTool::new(
        Arc::new(SecurityPolicy::default()),
        McpConfig::default(),
        std::env::temp_dir(),
    ));
    let status = McpStatusTool::new(mcp);

    assert_eq!(
        status.availability().level,
        crate::capability::CapabilityAvailabilityLevel::Ready
    );
}

// ── SideEffectGate coverage (design d03 / P0-C, largest un-gated surface) ──

// ── Security: read-only ─────────────────────────────────────

// ── Security: command whitelist ─────────────────────────────

// ── Security: env var sanitization ──────────────────────────

// ── Security: full config load with blocked server ──────────

// ── Security: SSRF protection for HTTP URLs ───────────────────

// ── Security: same-name server command override blocked ──────

// ── Security: path command rejection ────────────────────────

mod runtime_info;
