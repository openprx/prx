#![cfg(test)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

use super::*;
use crate::agent::{live_frames::LiveFrameSink, tool_evidence::ToolCallOutcome, turn_contracts::ToolLoopEvent};
use crate::gateway::api::sessions::trace::{ConsoleTraceFinish, TurnTrace, TurnTraceUsage};
use crate::gateway::api::{router as api_router, test_support};
use axum::body::Body;
use tokio_stream::StreamExt as _;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

fn sample_trace(run_id: &str, status: &str) -> TurnTrace {
    TurnTrace {
        run_id: run_id.to_owned(),
        session_id: "console-s1".to_owned(),
        assistant_message_id: Some("msg-1".to_owned()),
        user_message_preview: Some("hi".to_owned()),
        status: status.to_owned(),
        started_at: "2026-12-06T00:00:00Z".to_owned(),
        finished_at: Some("2026-12-06T00:00:01Z".to_owned()),
        duration_ms: Some(1000),
        provider: Some("openai".to_owned()),
        model: Some("gpt-5.6".to_owned()),
        usage: Some(TurnTraceUsage {
            prompt_tokens: Some(1000),
            completion_tokens: Some(250),
            total_tokens: Some(1250),
            cache_read_input_tokens: Some(400),
            cache_creation_input_tokens: None,
            reasoning_tokens: Some(50),
        }),
        error: None,
        decision_id: Some("dec-42".to_owned()),
        steps: Vec::new(),
    }
}

#[test]
fn translator_emits_paired_sequences_for_full_turn_and_error() {
    let mut tr = AgUiStreamTranslator::new("console-s1");
    let events = [
        ConsoleStreamEvent::TurnStarted {
            trace: sample_trace("run-1", "running"),
        },
        ConsoleStreamEvent::StepUpsert {
            run_id: "run-1".to_owned(),
            step: TurnTraceStep::Reasoning {
                id: "r1".into(),
                status: "running".into(),
                text: "plan ".into(),
                started_at: "t0".into(),
                finished_at: None,
                duration_ms: None,
            },
        },
        ConsoleStreamEvent::ReasoningDelta {
            run_id: "run-1".into(),
            step_id: "r1".into(),
            delta: "more".into(),
        },
        ConsoleStreamEvent::StepUpsert {
            run_id: "run-1".to_owned(),
            step: TurnTraceStep::Reasoning {
                id: "r1".into(),
                status: "done".into(),
                text: "plan more".into(),
                started_at: "t0".into(),
                finished_at: Some("t1".into()),
                duration_ms: Some(12),
            },
        },
        ConsoleStreamEvent::StepUpsert {
            run_id: "run-1".to_owned(),
            step: TurnTraceStep::Tool {
                id: "t2".into(),
                tool_call_id: "c1".into(),
                name: "shell".into(),
                args: r#"{"cmd":"ls"}"#.into(),
                status: "running".into(),
                result: None,
                duration_ms: None,
                started_at: "t1".into(),
                finished_at: None,
            },
        },
        ConsoleStreamEvent::StepUpsert {
            run_id: "run-1".to_owned(),
            step: TurnTraceStep::Tool {
                id: "t2".into(),
                tool_call_id: "c1".into(),
                name: "shell".into(),
                args: r#"{"cmd":"ls"}"#.into(),
                status: "succeeded".into(),
                result: Some("ok".into()),
                duration_ms: Some(15),
                started_at: "t1".into(),
                finished_at: Some("t2".into()),
            },
        },
        ConsoleStreamEvent::StepUpsert {
            run_id: "run-1".to_owned(),
            step: TurnTraceStep::Retry {
                id: "rt3".into(),
                attempt: 1,
                retry_class: "rate_limit".into(),
                wait_ms: Some(250),
                started_at: "t2".into(),
            },
        },
        ConsoleStreamEvent::StepUpsert {
            run_id: "run-1".to_owned(),
            step: TurnTraceStep::Compaction {
                id: "cp4".into(),
                turns_before: 10,
                turns_after: 4,
                tokens_before: 8000,
                tokens_after: 2000,
                started_at: "t2".into(),
            },
        },
        ConsoleStreamEvent::StepUpsert {
            run_id: "run-1".to_owned(),
            step: TurnTraceStep::Text {
                id: "tx5".into(),
                text: "Hello ".into(),
                started_at: "t3".into(),
            },
        },
        ConsoleStreamEvent::TextDelta {
            run_id: "run-1".into(),
            step_id: "tx5".into(),
            delta: "world".into(),
        },
    ];
    let mut types: Vec<String> = events
        .iter()
        .flat_map(|ev| tr.translate(ev, None))
        .map(|f| {
            assert!(f.get("timestamp").and_then(Value::as_i64).is_some());
            f["type"].as_str().expect("type").to_owned()
        })
        .collect();
    let ctx = ContextMeterSnapshot {
        used_tokens: 1000,
        context_window: 10_000,
        percent: 10,
        prompt_tokens: Some(1000),
        completion_tokens: Some(250),
        cache_read_tokens: Some(400),
    };
    let finished = tr.translate(
        &ConsoleStreamEvent::TurnFinished {
            trace: sample_trace("run-1", "awaiting_approval"),
        },
        Some(&ctx),
    );
    types.extend(finished.iter().map(|f| f["type"].as_str().expect("type").to_owned()));
    assert_eq!(
        types,
        vec![
            "RUN_STARTED",
            "THINKING_START",
            "THINKING_TEXT_MESSAGE_START",
            "THINKING_TEXT_MESSAGE_CONTENT",
            "THINKING_TEXT_MESSAGE_CONTENT",
            "THINKING_TEXT_MESSAGE_END",
            "THINKING_END",
            "TOOL_CALL_START",
            "TOOL_CALL_ARGS",
            "ACTIVITY_SNAPSHOT",
            "TOOL_CALL_END",
            "TOOL_CALL_RESULT",
            "ACTIVITY_DELTA",
            "STEP_STARTED",
            "STEP_FINISHED",
            "RAW",
            "STEP_STARTED",
            "STEP_FINISHED",
            "RAW",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "STATE_DELTA",
            "RUN_FINISHED",
        ]
    );
    assert_eq!(
        finished.last().expect("RUN_FINISHED")["result"]["decision_id"],
        "dec-42"
    );

    let mut failed = sample_trace("run-2", "failed");
    failed.error = Some("provider timeout".to_owned());
    let err_frames = tr.translate(&ConsoleStreamEvent::TurnFinished { trace: failed }, None);
    assert_eq!(err_frames.len(), 1);
    assert_eq!(err_frames[0]["type"], "RUN_ERROR");
    assert_eq!(err_frames[0]["message"], "provider timeout");
}

#[test]
fn translator_emits_execution_activity_snapshot_and_deltas_across_tools() {
    let mut tr = AgUiStreamTranslator::new("console-s1");
    let _ = tr.translate(
        &ConsoleStreamEvent::TurnStarted {
            trace: sample_trace("run-exec", "running"),
        },
        None,
    );

    let frames1 = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-exec".into(),
            step: TurnTraceStep::Tool {
                id: "s1".into(),
                tool_call_id: "tc-1".into(),
                name: "file_read".into(),
                args: r#"{"path":"README.md"}"#.into(),
                status: "running".into(),
                result: None,
                duration_ms: None,
                started_at: "t0".into(),
                finished_at: None,
            },
        },
        None,
    );
    let snap = frames1
        .iter()
        .find(|f| f["type"] == "ACTIVITY_SNAPSHOT")
        .expect("initial EXECUTION ACTIVITY_SNAPSHOT");
    assert_eq!(snap["activityType"], "EXECUTION");
    assert_eq!(snap["messageId"], "exec-run-exec");
    assert_eq!(snap["replace"], true);
    assert_eq!(snap["content"]["title"], "Execution");
    assert_eq!(snap["content"]["percent"], 0);
    assert_eq!(snap["content"]["items"].as_array().expect("items").len(), 1);

    let frames2 = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-exec".into(),
            step: TurnTraceStep::Tool {
                id: "s1".into(),
                tool_call_id: "tc-1".into(),
                name: "file_read".into(),
                args: r#"{"path":"README.md"}"#.into(),
                status: "succeeded".into(),
                result: Some("contents".into()),
                duration_ms: Some(12),
                started_at: "t0".into(),
                finished_at: Some("t1".into()),
            },
        },
        None,
    );
    let delta1 = frames2
        .iter()
        .find(|f| f["type"] == "ACTIVITY_DELTA")
        .expect("ACTIVITY_DELTA on first tool finish");
    assert_eq!(delta1["messageId"], "exec-run-exec");
    assert_eq!(delta1["patch"][0]["op"], "replace");
    assert_eq!(delta1["patch"][0]["path"], "/percent");
    assert_eq!(delta1["patch"][0]["value"], 100);

    let frames3 = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-exec".into(),
            step: TurnTraceStep::Tool {
                id: "s2".into(),
                tool_call_id: "tc-2".into(),
                name: "shell".into(),
                args: r#"{"cmd":"cargo check"}"#.into(),
                status: "running".into(),
                result: None,
                duration_ms: None,
                started_at: "t2".into(),
                finished_at: None,
            },
        },
        None,
    );
    let delta2 = frames3
        .iter()
        .find(|f| f["type"] == "ACTIVITY_DELTA")
        .expect("ACTIVITY_DELTA on second tool start");
    assert_eq!(delta2["patch"][0]["value"], 50);
    assert_eq!(delta2["patch"][1]["path"], "/items");
    assert_eq!(delta2["patch"][1]["value"].as_array().expect("items").len(), 2);
}

#[test]
fn translator_emits_custom_a2ui_surface_plan_activity_and_client_action() {
    let mut tr = AgUiStreamTranslator::new("console-s1");
    let _ = tr.translate(
        &ConsoleStreamEvent::TurnStarted {
            trace: sample_trace("run-ui", "running"),
        },
        None,
    );

    let progress_result = json!({
        "a2ui_version": "1.0",
        "surface_id": "a2ui-plan1234",
        "kind": "progress",
        "title": "Deployment Plan",
        "data": {
            "items": [
                { "label": "Compile", "status": "done" },
                { "label": "Verify", "status": "running" }
            ]
        }
    })
    .to_string();
    let progress_frames = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-ui".into(),
            step: TurnTraceStep::Tool {
                id: "s-ui".into(),
                tool_call_id: "tc-ui-1".into(),
                name: "render_ui".into(),
                args: "{}".into(),
                status: "succeeded".into(),
                result: Some(progress_result),
                duration_ms: Some(3),
                started_at: "t0".into(),
                finished_at: Some("t1".into()),
            },
        },
        None,
    );

    let custom_ui = progress_frames
        .iter()
        .find(|f| f["type"] == "CUSTOM" && f["name"] == "a2ui.surface")
        .expect("CUSTOM a2ui.surface event");
    assert_eq!(custom_ui["value"]["tool_call_id"], "tc-ui-1");
    assert_eq!(custom_ui["value"]["a2ui_version"], "1.0");
    assert_eq!(custom_ui["value"]["surface_id"], "a2ui-plan1234");

    let plan_activity = progress_frames
        .iter()
        .find(|f| f["type"] == "ACTIVITY_SNAPSHOT" && f["activityType"] == "PLAN")
        .expect("PLAN ACTIVITY_SNAPSHOT for render_ui progress");
    assert_eq!(plan_activity["messageId"], "a2ui-plan1234");
    assert_eq!(plan_activity["replace"], true);
    assert_eq!(plan_activity["content"]["title"], "Deployment Plan");
    assert_eq!(plan_activity["content"]["percent"], 50);
    assert_eq!(plan_activity["content"]["items"].as_array().expect("items").len(), 2);

    let action_result = json!({
        "agui_client_action": true,
        "action": "open_drawer",
        "params": { "tab": "files" }
    })
    .to_string();
    let action_frames = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-ui".into(),
            step: TurnTraceStep::Tool {
                id: "s-act".into(),
                tool_call_id: "tc-act-1".into(),
                name: "ui_action".into(),
                args: "{}".into(),
                status: "succeeded".into(),
                result: Some(action_result),
                duration_ms: Some(1),
                started_at: "t2".into(),
                finished_at: Some("t3".into()),
            },
        },
        None,
    );
    let custom_action = action_frames
        .iter()
        .find(|f| f["type"] == "CUSTOM" && f["name"] == "agui.client_action")
        .expect("CUSTOM agui.client_action event");
    assert_eq!(custom_action["value"]["tool_call_id"], "tc-act-1");
    assert_eq!(custom_action["value"]["action"], "open_drawer");
    assert_eq!(custom_action["value"]["params"]["tab"], "files");

    // Failed render_ui must not emit CUSTOM.
    let failed_frames = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-ui".into(),
            step: TurnTraceStep::Tool {
                id: "s-fail".into(),
                tool_call_id: "tc-fail".into(),
                name: "render_ui".into(),
                args: "{}".into(),
                status: "failed".into(),
                result: Some(r#"{"a2ui_version":"1.0"}"#.into()),
                duration_ms: Some(1),
                started_at: "t4".into(),
                finished_at: Some("t5".into()),
            },
        },
        None,
    );
    assert!(!failed_frames.iter().any(|f| f["type"] == "CUSTOM"));
}

#[test]
fn translator_emits_raw_events_with_prx_gateway_source_for_retry_and_compaction() {
    let mut tr = AgUiStreamTranslator::new("console-s1");
    let retry_frames = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-raw".into(),
            step: TurnTraceStep::Retry {
                id: "rt-1".into(),
                attempt: 2,
                retry_class: "timeout".into(),
                wait_ms: Some(500),
                started_at: "t1".into(),
            },
        },
        None,
    );
    let retry_raw = retry_frames.iter().find(|f| f["type"] == "RAW").expect("RAW for Retry");
    assert_eq!(retry_raw["source"], "prx-gateway");
    assert_eq!(retry_raw["event"]["kind"], "retry");
    assert_eq!(retry_raw["event"]["attempt"], 2);

    let comp_frames = tr.translate(
        &ConsoleStreamEvent::StepUpsert {
            run_id: "run-raw".into(),
            step: TurnTraceStep::Compaction {
                id: "cp-1".into(),
                turns_before: 12,
                turns_after: 5,
                tokens_before: 9000,
                tokens_after: 3000,
                started_at: "t2".into(),
            },
        },
        None,
    );
    let comp_raw = comp_frames
        .iter()
        .find(|f| f["type"] == "RAW")
        .expect("RAW for Compaction");
    assert_eq!(comp_raw["source"], "prx-gateway");
    assert_eq!(comp_raw["event"]["kind"], "compaction");
    assert_eq!(comp_raw["event"]["turns_before"], 12);
}

#[tokio::test]
async fn ag_ui_sse_stream_and_traces_context_meter_work_end_to_end() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut config = crate::config::Config::default();
    config.workspace_dir = tmp.path().to_owned();
    config.config_path = tmp.path().join("config.toml");
    config.autonomy.level = crate::security::AutonomyLevel::Full;
    config.model_settings.insert(
        "openai/test-meter-model".to_owned(),
        crate::config::model_settings::ModelSettings {
            context_window: Some(10_000),
            ..Default::default()
        },
    );
    let state = test_support::app_state(config);
    let owner_id = crate::security::install_owner::InstallOwnerId::for_tests()
        .as_str()
        .to_owned();
    let auth_header = format!("Bearer {}", test_support::TOKEN);
    let router = api_router(state.clone()).with_state(state.clone());

    let session_id = "console-agui-route-test";
    state
        .mem
        .create_conversation_session(session_id, &owner_id)
        .await
        .expect("create session");
    state
        .mem
        .append_conversation_turn(
            session_id,
            "console",
            "console",
            "user",
            "earlier question",
            Some("2026-12-06T00:00:00Z"),
            Some("hist-msg-1"),
            Some(&owner_id),
            None,
        )
        .await
        .expect("append user turn");
    state
        .mem
        .append_conversation_turn(
            session_id,
            "console",
            "console",
            "assistant",
            "earlier answer",
            Some("2026-12-06T00:00:01Z"),
            None,
            Some(&owner_id),
            None,
        )
        .await
        .expect("append assistant turn");

    let bad_run = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/ag-ui/run")
                .header("authorization", &auth_header)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"messages":[{"role":"assistant","content":"hi"}]}"#))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(bad_run.status(), StatusCode::BAD_REQUEST);

    let sse_resp = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri(format!("/sessions/{session_id}/stream?protocol=ag-ui"))
                .header("authorization", &auth_header)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("sse response");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut stream = sse_resp.into_body().into_data_stream();

    let state_dir = crate::auth::state_dir_from_config(&state.config.load_full());
    let (sink, mut guard) = state.console_traces.start_turn(
        owner_id,
        session_id.to_owned(),
        "run-agui-1".to_owned(),
        Some("hi"),
        Some("openai".to_owned()),
        Some("test-meter-model".to_owned()),
        state_dir,
        CancellationToken::new(),
    );
    LiveFrameSink::emit(sink.as_ref(), &ToolLoopEvent::ReasoningDelta("hmm".to_owned()));
    LiveFrameSink::emit(
        sink.as_ref(),
        &ToolLoopEvent::ToolStarted {
            tool_call_id: "tc-1".into(),
            name: "read".into(),
            args: r#"{"path":"a"}"#.into(),
        },
    );
    LiveFrameSink::emit(
        sink.as_ref(),
        &ToolLoopEvent::ToolFinished {
            tool_call_id: "tc-1".into(),
            name: "read".into(),
            success: true,
            duration_ms: 9,
            result: "done".into(),
            outcome: ToolCallOutcome::Ok,
            refusal_cause: None,
        },
    );
    LiveFrameSink::emit(sink.as_ref(), &ToolLoopEvent::TextDelta("answer".to_owned()));
    guard
        .finish(ConsoleTraceFinish {
            status: "awaiting_approval".to_owned(),
            assistant_message_id: Some("evt-100".to_owned()),
            provider: Some("openai".to_owned()),
            model: Some("test-meter-model".to_owned()),
            usage: Some(TurnTraceUsage {
                prompt_tokens: Some(2500),
                completion_tokens: Some(300),
                total_tokens: Some(2800),
                cache_read_input_tokens: Some(500),
                cache_creation_input_tokens: None,
                reasoning_tokens: None,
            }),
            error: None,
            decision_id: Some("dec-99".to_owned()),
        })
        .await;

    let mut raw = String::new();
    while !raw.contains("\"RUN_FINISHED\"") {
        let chunk = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("frame timeout")
            .expect("frame present")
            .expect("frame ok");
        raw.push_str(&String::from_utf8_lossy(&chunk));
    }
    for marker in [
        "\"STATE_SNAPSHOT\"",
        "\"MESSAGES_SNAPSHOT\"",
        "\"hist-msg-1\"",
        "\"earlier question\"",
        "\"earlier answer\"",
        "\"RUN_STARTED\"",
        "\"THINKING_START\"",
        "\"TOOL_CALL_START\"",
        "\"ACTIVITY_SNAPSHOT\"",
        "\"TOOL_CALL_RESULT\"",
        "\"ACTIVITY_DELTA\"",
        "\"TEXT_MESSAGE_START\"",
        "\"STATE_DELTA\"",
        "\"RUN_FINISHED\"",
        "\"dec-99\"",
    ] {
        assert!(raw.contains(marker), "missing {marker} in {raw}");
    }

    let traces_resp = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri(format!("/sessions/{session_id}/traces"))
                .header("authorization", &auth_header)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("traces response");
    assert_eq!(traces_resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(traces_resp.into_body(), 64 * 1024)
        .await
        .expect("bytes");
    let payload: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(test_support::at(&payload, "/traces/0/decision_id"), "dec-99");
    assert_eq!(test_support::at(&payload, "/context/used_tokens"), 2500);
    assert_eq!(test_support::at(&payload, "/context/context_window"), 10_000);
    assert_eq!(test_support::at(&payload, "/context/percent"), 25);
    assert_eq!(test_support::at(&payload, "/context/prompt_tokens"), 2500);
    assert_eq!(test_support::at(&payload, "/context/completion_tokens"), 300);
    assert_eq!(test_support::at(&payload, "/context/cache_read_tokens"), 500);

    // Full RunAgentInput with tools + state must deserialize cleanly (not 422/400).
    let with_tools_and_state = router
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/ag-ui/run")
                .header("authorization", &auth_header)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "runId": "run-client-schema",
                        "messages": [{ "role": "user", "content": "hi" }],
                        "tools": [{
                            "name": "open_modal",
                            "description": "Open a UI modal",
                            "parameters": { "type": "object" }
                        }],
                        "state": { "theme": "dark" }
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_ne!(with_tools_and_state.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_ne!(with_tools_and_state.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn context_meter_falls_back_to_release_catalog_limits() {
    let release = crate::providers::catalog::ReleaseCatalog::embedded_ref().expect("embedded catalog");
    let model = release
        .models
        .iter()
        .find(|m| m.limits.context_window.is_some_and(|w| w > 0))
        .expect("catalog model with context_window");
    let window = u64::from(model.limits.context_window.expect("window"));
    let mut trace = sample_trace("run-cat", "completed");
    trace.provider = Some(model.provider.clone());
    trace.model = Some(model.api_model.clone());
    trace.usage = Some(TurnTraceUsage {
        prompt_tokens: Some(u32::try_from(window / 4).unwrap_or(1000)),
        completion_tokens: Some(100),
        total_tokens: None,
        cache_read_input_tokens: None,
        cache_creation_input_tokens: None,
        reasoning_tokens: None,
    });
    let cfg = crate::config::Config::default();
    let snap = compute_context_meter_snapshot(&cfg, None, &[trace]).expect("catalog context snapshot");
    assert_eq!(snap.context_window, window);
    assert_eq!(snap.percent, 25);
}

#[test]
fn extract_last_user_message_handles_string_and_content_parts() {
    let msgs = vec![
        AgUiInputMessage {
            role: "user".into(),
            content: json!("first"),
        },
        AgUiInputMessage {
            role: "user".into(),
            content: json!([
                { "type": "text", "text": "line one" },
                { "type": "image_url", "image_url": "ignored" },
                { "type": "text", "text": "line two" }
            ]),
        },
    ];
    assert_eq!(extract_last_user_message(&msgs).as_deref(), Some("line one\nline two"));
}

#[test]
fn run_agent_input_deserializes_tools_and_state_and_composes_message() {
    let parsed: AgUiRunInput = serde_json::from_value(json!({
        "threadId": "console-1",
        "runId": "run-9",
        "messages": [{ "role": "user", "content": "Show dashboard" }],
        "tools": [
            {
                "name": "highlight_card",
                "description": "Highlight a metric card",
                "parameters": { "type": "object", "properties": { "id": { "type": "string" } } }
            },
            {
                "name": "scroll_top"
            }
        ],
        "state": { "view": "overview", "filters": ["active"] },
        "forwardedProps": { "agent": "main" }
    }))
    .expect("deserialize RunAgentInput");

    assert_eq!(parsed.thread_id.as_deref(), Some("console-1"));
    assert_eq!(parsed.run_id.as_deref(), Some("run-9"));
    assert_eq!(parsed.tools.len(), 2);
    assert_eq!(parsed.tools[0].name, "highlight_card");
    assert_eq!(parsed.state.as_ref().expect("state")["view"], "overview");

    let untouched = compose_ag_ui_turn_message("Plain prompt".to_owned(), &[]);
    assert_eq!(untouched, "Plain prompt");

    let enriched = compose_ag_ui_turn_message("Show dashboard".to_owned(), &parsed.tools);
    assert!(enriched.starts_with("Show dashboard\n\n[ag-ui client tools]\n"));
    assert!(enriched.contains("- highlight_card: Highlight a metric card"));
    assert!(enriched.contains("- scroll_top"));
}
