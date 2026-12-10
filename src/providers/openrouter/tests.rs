#![allow(clippy::indexing_slicing)]

use super::client::OpenRouterProvider;
use super::wire::{
    FullOpenRouterReplyMessage, FullOpenRouterRequest, FullOpenRouterResponse, OpenRouterContent,
    OpenRouterFunctionCall, OpenRouterToolCall, OpenRouterUsage, OpenRouterWireMessage, PlainChatRequest,
    PlainChatResponse, PlainMessage, UsageIncludeOption, map_openrouter_messages_for_model,
};
use crate::llm::route_decision::TokenUsage;
use crate::providers::traits::{ChatMessage, ChatRequest as ProviderChatRequest, Provider, StreamOptions};
use crate::tools::ToolSpec;
use futures_util::StreamExt;

#[test]
fn openrouter_usage_reports_cache_and_reasoning_fields() {
    let decoded: FullOpenRouterResponse = serde_json::from_value(serde_json::json!({
        "choices": [],
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "prompt_tokens_details": { "cached_tokens": 30, "cache_write_tokens": 10 },
            "completion_tokens_details": { "reasoning_tokens": 5 }
        }
    }))
    .expect("test: deserialize usage response");

    let tokens = decoded.usage.expect("test: usage present").into_token_usage();
    assert_eq!(
        tokens,
        TokenUsage::reported_with_cache(Some(100), Some(20), Some(120), Some(10), Some(30))
            .with_reasoning_tokens(Some(5))
    );

    for empty_case in [serde_json::json!({}), serde_json::json!({"total_tokens": 12})] {
        let parsed: OpenRouterUsage = serde_json::from_value(empty_case).expect("test: deserialize empty usage");
        let reported = parsed.into_token_usage();
        assert_eq!(reported.prompt_tokens, None);
        assert_eq!(reported.completion_tokens, None);
        assert_eq!(reported.cache_read_input_tokens, None);
        assert_eq!(reported.cache_creation_input_tokens, None);
    }

    let absent: FullOpenRouterResponse =
        serde_json::from_str(r#"{"choices":[]}"#).expect("test: deserialize missing usage");
    assert!(absent.usage.is_none());
}

#[tokio::test]
async fn anthropic_schema_rejection_blocks_before_transport() {
    let probe = crate::providers::credential_probe::CredentialProbe::start().await;
    let mut adapter = OpenRouterProvider::new(Some("prx-test-credential"));
    adapter.chat_endpoint = Some(format!("{}/chat/completions", probe.base_url()));

    let bad_tools = vec![ToolSpec {
        name: "mcp_fixture".into(),
        description: "fixture".into(),
        parameters: serde_json::json!({"type": "object", "anyOf": [{"required": ["a"]}, {"required": ["b"]}]}),
    }];
    let history = vec![ChatMessage::user("fixture")];

    let chat_err = adapter
        .chat(
            ProviderChatRequest {
                messages: &history,
                tools: Some(&bad_tools),
            },
            "anthropic/fixture",
            0.0,
        )
        .await
        .expect_err("test: root combinator must be refused");
    assert!(
        chat_err
            .downcast_ref::<crate::providers::ProviderCapabilityError>()
            .is_some()
    );
    for token in ["mcp_fixture", "anyOf", "no_root_combinators", "tool_tiering"] {
        assert!(chat_err.to_string().contains(token), "{chat_err}");
    }

    let stream_items = adapter
        .stream_chat_with_history(
            &history,
            "anthropic/fixture",
            0.0,
            StreamOptions {
                tools: Some(bad_tools.clone()),
                ..StreamOptions::default()
            },
        )
        .collect::<Vec<_>>()
        .await;
    assert_eq!(stream_items.len(), 1);
    assert!(
        stream_items[0]
            .as_ref()
            .expect_err("test: stream must fail before transport")
            .to_string()
            .contains("no_root_combinators")
    );

    let legacy_json = vec![serde_json::json!({
        "type": "function",
        "function": { "name": "mcp_fixture", "parameters": bad_tools[0].parameters }
    })];
    let tools_err = adapter
        .chat_with_tools(&history, &legacy_json, "anthropic/fixture", 0.0)
        .await
        .expect_err("test: chat_with_tools must refuse combinator");
    assert!(
        tools_err
            .downcast_ref::<crate::providers::ProviderCapabilityError>()
            .is_some()
    );
    assert!(
        probe.requests().is_empty(),
        "refused requests must never contact endpoint"
    );
    assert!(adapter.convert_tools(Some(&bad_tools), "openai/fixture").is_ok());

    let valid_tools = vec![ToolSpec {
        name: "flat_fixture".into(),
        description: "fixture".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": { "action": { "type": "string", "enum": ["list"] } },
            "required": ["action"]
        }),
    }];
    let ok_reply = adapter
        .chat(
            ProviderChatRequest {
                messages: &history,
                tools: Some(&valid_tools),
            },
            "anthropic/fixture",
            0.0,
        )
        .await
        .expect("test: flat tool schema succeeds");
    assert_eq!(
        ok_reply.text.as_deref(),
        Some(crate::providers::credential_probe::PROBE_REPLY)
    );
    assert_eq!(probe.requests().len(), 1);
}

#[test]
fn catalog_and_provider_agree_on_model_family_dialects() {
    use crate::tools::ToolSchemaDialect::{NoRootCombinators, Raw};
    let adapter = OpenRouterProvider::new(None);
    for (model_id, expected) in [
        ("anthropic/fixture", NoRootCombinators),
        ("ANTHROPIC/fixture", NoRootCombinators),
        ("openai/fixture", Raw),
        ("anthropic-fixture", Raw),
    ] {
        let described = crate::providers::catalog::CatalogView::default()
            .describe(&crate::providers::ProviderId::of("openrouter"), model_id);
        assert_eq!(described.dialects.tool_schema, expected);
        assert_eq!(adapter.tool_schema_dialect_for(model_id), expected);
    }
}

#[tokio::test]
async fn priced_turn_records_settlement_in_cost_ledger() -> anyhow::Result<()> {
    use crate::agent::agent::Agent;
    use crate::agent::dispatcher::XmlToolDispatcher;
    use crate::providers::credential_probe::{CredentialProbe, PROBE_REPLY};
    use std::sync::Arc;

    let workspace = tempfile::tempdir()?;
    let probe = CredentialProbe::start().await;
    let mut adapter = OpenRouterProvider::new(Some("prx-test-credential"));
    adapter.chat_endpoint = Some(format!("{}/chat/completions", probe.base_url()));

    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.path().to_owned();
    config.config_path = workspace.path().join("config.toml");
    config.default_provider = Some("openrouter".into());
    config.default_model = Some("anthropic/claude-sonnet-5".into());
    config.api_key = Some("prx-test-credential".into());
    config.autonomy.level = crate::security::AutonomyLevel::ReadOnly;

    let memory = Arc::new(crate::memory::SqliteMemory::new(workspace.path())?);
    let mut agent = Agent::builder()
        .runtime_config(config, "openrouter")
        .provider(Box::new(adapter))
        .tools(Vec::new())
        .memory(memory)
        .observer(Arc::new(crate::observability::NoopObserver {}))
        .tool_dispatcher(Box::new(XmlToolDispatcher))
        .build()?;

    assert_eq!(agent.turn("What is 2 + 2?").await?, PROBE_REPLY);
    assert_eq!(probe.requests().len(), 1);

    let ledger = std::fs::read_to_string(workspace.path().join("state/costs.jsonl"))?;
    let rows: Vec<crate::cost::types::CostRecord> =
        ledger.lines().map(serde_json::from_str).collect::<Result<_, _>>()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].settlement_provider.as_deref(), Some("openrouter"));
    assert_eq!(rows[0].usage.model, "openrouter/anthropic/claude-sonnet-5");
    assert_eq!(rows[0].usage.input_tokens, 1);
    assert_eq!(rows[0].usage.output_tokens, 1);
    assert!(rows[0].usage.cost_usd > 0.0);
    assert!(rows[0].settlement_id.is_some());
    Ok(())
}

#[test]
fn constructor_and_streaming_flag_behave_as_expected() {
    let with_key = OpenRouterProvider::new(Some("openrouter-test-credential"));
    assert_eq!(with_key.credential.as_deref(), Some("openrouter-test-credential"));
    assert!(with_key.supports_streaming());

    let keyless = OpenRouterProvider::new(None);
    assert!(keyless.credential.is_none());
}

#[tokio::test]
async fn keyless_warmup_is_noop_and_keyless_calls_error() {
    let adapter = OpenRouterProvider::new(None);
    assert!(adapter.warmup().await.is_ok());

    let sys_err = adapter
        .chat_with_system(Some("system"), "hello", "openai/gpt-4o", 0.2)
        .await
        .expect_err("test: missing key");
    assert!(sys_err.to_string().contains("API key not set"));

    let hist_err = adapter
        .chat_with_history(&[ChatMessage::user("hello")], "anthropic/claude-sonnet-4", 0.7)
        .await
        .expect_err("test: missing key");
    assert!(hist_err.to_string().contains("API key not set"));

    let tool_err = adapter
        .chat_with_tools(
            &[ChatMessage::user("date?")],
            &[serde_json::json!({
                "type": "function",
                "function": { "name": "shell", "description": "run", "parameters": {"type": "object"} }
            })],
            "deepseek/deepseek-chat",
            0.5,
        )
        .await
        .expect_err("test: missing key");
    assert!(tool_err.to_string().contains("API key not set"));
}

#[test]
fn wire_requests_and_responses_roundtrip() {
    let plain_req = PlainChatRequest {
        model: "anthropic/claude-sonnet-4".into(),
        messages: vec![
            PlainMessage {
                role: "system".into(),
                content: "Be concise".into(),
            },
            PlainMessage {
                role: "user".into(),
                content: "Summarize".into(),
            },
        ],
        temperature: 0.5,
        prompt_cache_key: Some("cache-1".into()),
    };
    let encoded = serde_json::to_value(plain_req).expect("test: serialize plain request");
    assert_eq!(encoded["model"], "anthropic/claude-sonnet-4");
    assert_eq!(encoded["prompt_cache_key"], "cache-1");

    let plain_resp: PlainChatResponse =
        serde_json::from_str(r#"{"choices":[{"message":{"content":"Hi from OpenRouter"}}]}"#)
            .expect("test: deserialize plain response");
    assert_eq!(
        plain_resp.choices[0].message.content.as_deref(),
        Some("Hi from OpenRouter")
    );

    let stream_req = FullOpenRouterRequest {
        model: "openai/gpt-4o".into(),
        messages: vec![OpenRouterWireMessage {
            role: "user".into(),
            content: Some(OpenRouterContent::Text("hello".into())),
            tool_call_id: None,
            tool_calls: None,
        }],
        temperature: 0.2,
        stream: true,
        usage: Some(UsageIncludeOption { include: true }),
        tools: None,
        tool_choice: None,
        prompt_cache_key: None,
    };
    let stream_val = serde_json::to_value(stream_req).expect("test: serialize stream request");
    assert_eq!(stream_val["stream"], true);
    assert_eq!(stream_val["usage"]["include"], true);
}

#[test]
fn response_parser_preserves_tool_calls_and_reasoning_separation() {
    let reply = OpenRouterProvider::parse_native_response(FullOpenRouterReplyMessage {
        content: Some("Here you go.".into()),
        reasoning_content: Some("step-by-step".into()),
        tool_calls: Some(vec![OpenRouterToolCall {
            id: Some("call_789".into()),
            kind: Some("function".into()),
            function: OpenRouterFunctionCall {
                name: "file_read".into(),
                arguments: r#"{"path":"test.txt"}"#.into(),
            },
        }]),
    });

    assert_eq!(reply.text.as_deref(), Some("Here you go."));
    assert_eq!(reply.reasoning_content.as_deref(), Some("step-by-step"));
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.tool_calls[0].id, "call_789");
    assert_eq!(reply.tool_calls[0].name, "file_read");
}

#[test]
fn message_conversion_handles_tools_images_and_anthropic_cache_marks() {
    let history = vec![
        ChatMessage::system("a".repeat(3100)),
        ChatMessage::user("inspect status [IMAGE:data:image/png;base64,iVBORw0KGgo=]"),
        ChatMessage::assistant(
            r#"{"content":"Using tool","tool_calls":[{"id":"call_abc","name":"shell","arguments":"{\"command\":\"pwd\"}"}]}"#,
        ),
        ChatMessage::tool(r#"{"tool_call_id":"call_xyz","content":"done"}"#),
        ChatMessage::assistant("ok"),
        ChatMessage::user("plain follow-up"),
    ];

    let mapped = map_openrouter_messages_for_model(&history, "anthropic/claude-sonnet-4");
    assert_eq!(mapped.len(), 6);

    let sys_json = serde_json::to_value(&mapped[0]).expect("test: system json");
    assert_eq!(sys_json["content"][0]["cache_control"]["type"], "ephemeral");

    let img_json = serde_json::to_value(&mapped[1]).expect("test: image json");
    assert_eq!(img_json["content"][0]["text"], "inspect status");
    assert_eq!(
        img_json["content"][1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0KGgo="
    );

    let call_json = serde_json::to_value(&mapped[2]).expect("test: tool call json");
    assert_eq!(call_json["tool_calls"][0]["id"], "call_abc");

    let res_json = serde_json::to_value(&mapped[3]).expect("test: tool result json");
    assert_eq!(res_json["tool_call_id"], "call_xyz");

    let tail_json = serde_json::to_value(&mapped[5]).expect("test: tail json");
    assert_eq!(tail_json["content"][0]["cache_control"]["type"], "ephemeral");

    let non_anthropic = OpenRouterProvider::convert_messages(&[ChatMessage::user("plain follow-up")]);
    let plain_val = serde_json::to_value(&non_anthropic[0]).expect("test: plain json");
    assert_eq!(plain_val["content"], "plain follow-up");
}
