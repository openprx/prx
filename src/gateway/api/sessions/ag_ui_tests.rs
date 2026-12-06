#![cfg(test)]

use super::*;
use crate::agent::{live_frames::LiveFrameSink, tool_evidence::ToolCallOutcome, turn_contracts::ToolLoopEvent};
use crate::gateway::api::sessions::trace::{ConsoleTraceFinish, TurnTraceUsage};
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
            "TOOL_CALL_END",
            "TOOL_CALL_RESULT",
            "STEP_STARTED",
            "STEP_FINISHED",
            "STEP_STARTED",
            "STEP_FINISHED",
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
        "\"RUN_STARTED\"",
        "\"THINKING_START\"",
        "\"TOOL_CALL_START\"",
        "\"TOOL_CALL_RESULT\"",
        "\"TEXT_MESSAGE_START\"",
        "\"STATE_DELTA\"",
        "\"RUN_FINISHED\"",
        "\"dec-99\"",
    ] {
        assert!(raw.contains(marker), "missing {marker} in {raw}");
    }

    let traces_resp = router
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
