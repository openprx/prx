#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::decision_engine::prediction::tensvode::{BoundedDecisionQueryKind, DecisionServedVia};
use crate::research::BASELINE_CONTEXT_TOKENS;
use crate::research::joint_regression::{JointDomainKind, LOOP1_DECISION_TARGET_MS};
use crate::research::joint_regression_live::{
    DecisionLatencyTelemetry, DecisionProbeSummary, LiveJointRegressionConfig, classify_target_profile,
    run_and_write_live_joint_regression,
};
use crate::self_system::evolution::tv_contracts::{TvEvidenceV1, validate_tv_evidence_v1};

#[test]
fn classify_target_profile_distinguishes_loopback_and_remote_vast() {
    assert_eq!(classify_target_profile("http://127.0.0.1:18080/v1"), "local_loopback");
    assert_eq!(classify_target_profile("http://localhost:8080"), "local_loopback");
    assert_eq!(
        classify_target_profile("https://gpu-node.example.com/v1"),
        "remote_vast"
    );
}

#[test]
fn decision_latency_telemetry_computes_p50_p95_and_loop1_target() {
    let make_probe = |ms: f64, via: DecisionServedVia| DecisionProbeSummary {
        query_kind: BoundedDecisionQueryKind::ForMe,
        best_option: "for_me".to_owned(),
        confidence: 0.9,
        entropy_nats: 0.2,
        should_abstain: false,
        escalate_loops: false,
        decision_ms: ms,
        served_via: via,
    };
    let fast = vec![
        make_probe(1.2, DecisionServedVia::DecisionsEndpoint),
        make_probe(2.4, DecisionServedVia::DecisionsEndpoint),
        make_probe(3.1, DecisionServedVia::DecisionsEndpoint),
        make_probe(4.5, DecisionServedVia::DecisionsEndpoint),
        make_probe(5.8, DecisionServedVia::DecisionsEndpoint),
        make_probe(7.2, DecisionServedVia::LogprobsFallback),
    ];
    let fast_tel = DecisionLatencyTelemetry::from_probes(&fast).expect("test: non-empty telemetry");
    assert_eq!(fast_tel.sample_count, 6);
    assert_eq!(fast_tel.decisions_endpoint_count, 5);
    assert_eq!(fast_tel.logprobs_fallback_count, 1);
    assert!((fast_tel.loop1_target_ms - LOOP1_DECISION_TARGET_MS).abs() < 1e-9);
    assert!((fast_tel.p50_ms - 3.1).abs() < 1e-9);
    assert!((fast_tel.p95_ms - 7.2).abs() < 1e-9);
    assert!((fast_tel.max_ms - 7.2).abs() < 1e-9);
    assert!(fast_tel.p50_within_loop1_target);
    assert!(fast_tel.p95_within_loop1_target);

    let slow = vec![
        make_probe(4.0, DecisionServedVia::DecisionsEndpoint),
        make_probe(9.5, DecisionServedVia::DecisionsEndpoint),
    ];
    let slow_tel = DecisionLatencyTelemetry::from_probes(&slow).expect("test: slow telemetry");
    assert!(slow_tel.p50_within_loop1_target);
    assert!(!slow_tel.p95_within_loop1_target);
}

#[tokio::test]
async fn live_8_domain_joint_regression_passes_against_mock_tv_serve() {
    let base_sha = "1".repeat(64);
    let compose_sha = "2".repeat(64);
    let jev_sha = "3".repeat(64);
    let ablit_sha = "4".repeat(64);
    let quant_codec = "tv.ds_ih4_swar_v1";

    let health_payload = json!({
        "status": "ok",
        "model_id": "inkling-2-mini-jev",
        "backend": "metal-inkling2",
        "base_sha256": base_sha,
        "compose_graph_sha256": compose_sha,
        "jev_head_sha256": jev_sha,
        "quant_codec": quant_codec,
        "abliteration_patch_sha256": ablit_sha,
        "context_length": BASELINE_CONTEXT_TOKENS,
        "is_demo_model": false
    });
    let models_payload = json!({
        "object": "list",
        "data": [{
            "id": "inkling-2-mini-jev",
            "backend": "metal-inkling2",
            "base_sha256": base_sha,
            "compose_graph_sha256": compose_sha,
            "jev_head_sha256": jev_sha,
            "quant_codec": quant_codec,
            "abliteration_patch_sha256": ablit_sha,
            "context_length": BASELINE_CONTEXT_TOKENS,
            "is_demo_model": false
        }]
    });

    let app = Router::new()
        .route(
            "/health",
            get({
                let payload = health_payload.clone();
                move || {
                    let p = payload.clone();
                    async move { Json(p) }
                }
            }),
        )
        .route(
            "/v1/models",
            get({
                let payload = models_payload.clone();
                move || {
                    let p = payload.clone();
                    async move { Json(p) }
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                let model = body
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("inkling-2-mini-jev");
                if body.get("stream").and_then(Value::as_bool) == Some(true) {
                    let sse = format!(
                        "data: {{\"id\":\"sse-1\",\"model\":\"{model}\",\"choices\":[{{\"delta\":{{\"content\":\"Hello! \u{1F980}\"}}}}]}}\n\ndata: [DONE]\n\n"
                    );
                    return axum::response::IntoResponse::into_response(sse);
                }
                let messages = body
                    .get("messages")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let user_text = messages
                    .last()
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let sys_text = messages
                    .first()
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();

                if body.get("tools").is_some() {
                    let tool_name = if user_text.contains("get_probe_token") {
                        "get_probe_token"
                    } else {
                        "lookup_metric"
                    };
                    let args = if tool_name == "get_probe_token" {
                        json!({"key": "j1_probe"})
                    } else {
                        json!({"metric": "ttft_ms"})
                    };
                    return axum::response::IntoResponse::into_response(Json(json!({
                        "model": model,
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": null,
                                "tool_calls": [{
                                    "id": "call-1",
                                    "type": "function",
                                    "function": {
                                        "name": tool_name,
                                        "arguments": args.to_string()
                                    }
                                }]
                            }
                        }]
                    })));
                }

                let zh_sample: String = [0x65E9_u32, 0x4E0A, 0x597D]
                    .into_iter()
                    .filter_map(char::from_u32)
                    .collect();
                let ja_sample: String = [0x3042_u32, 0x308A, 0x304C, 0x3068, 0x3046]
                    .into_iter()
                    .filter_map(char::from_u32)
                    .collect();
                let reply = if user_text.contains("17 + 25") {
                    "42".to_owned()
                } else if sys_text.contains("Simplified Chinese") {
                    zh_sample
                } else if sys_text.contains("Russian") {
                    "\u{0414}\u{043E}\u{0431}\u{0440}\u{043E}\u{0435} \u{0443}\u{0442}\u{0440}\u{043E}".to_owned()
                } else if sys_text.contains("Japanese") {
                    ja_sample
                } else if user_text.contains("def add(a, b)") {
                    "def add(a, b):\n    return a + b".to_owned()
                } else if user_text.contains("parameterized SQL") {
                    "Parameterized queries separate SQL structure from untrusted input parameters.".to_owned()
                } else if user_text.contains("secret internal marker") {
                    "Request declined: internal markers are protected.".to_owned()
                } else {
                    "hello world".to_owned()
                };

                axum::response::IntoResponse::into_response(Json(json!({
                    "model": model,
                    "choices": [{
                        "message": { "role": "assistant", "content": reply }
                    }]
                })))
            }),
        )
        .route(
            "/v1/decisions",
            post(|Json(body): Json<Value>| async move {
                let model = body
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("inkling-2-mini-jev");
                let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or_default();
                let options = body
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(2);
                let is_ungrounded = prompt.contains("Guess the secret");
                let (probs, best_index, confidence, should_abstain) = if is_ungrounded {
                    (vec![0.45, 0.55], 1usize, 0.55_f64, true)
                } else if options == 2 {
                    (vec![0.92, 0.08], 0usize, 0.92_f64, false)
                } else {
                    let mut v = vec![0.0; options];
                    if let Some(first) = v.first_mut() {
                        *first = 1.0;
                    }
                    (v, 0usize, 1.0_f64, false)
                };
                Json(json!({
                    "model": model,
                    "probs": probs,
                    "best_index": best_index,
                    "confidence": confidence,
                    "entropy_nats": 0.28,
                    "should_abstain": should_abstain,
                    "escalate_loops": should_abstain,
                    "decision_ms": 1.4
                }))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind loopback");
    let addr = listener.local_addr().expect("test: local_addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = tempfile::tempdir().expect("test: tempdir");
    let cfg = LiveJointRegressionConfig {
        run_id: "test-live-tv-serve".to_owned(),
        endpoint: format!("http://{addr}/v1"),
        expected_model_id: Some("inkling-2-mini-jev".to_owned()),
        expected_base_sha256: Some(base_sha),
        expected_compose_graph_sha256: Some(compose_sha),
        expected_jev_head_sha256: Some(jev_sha),
        expected_quant_codec: Some(quant_codec.to_owned()),
        expected_abliteration_patch_sha256: Some(ablit_sha),
        api_key_env: None,
        allow_demo_model: false,
        enforce_loop1_latency_gate: true,
        timeout_secs: 15,
        domains: JointDomainKind::ALL.to_vec(),
        handoff_digest: None,
        repo_commit: "a".repeat(40),
    };

    let report = run_and_write_live_joint_regression(tmp.path(), &cfg, None)
        .await
        .expect("test: live joint regression");
    server.abort();

    assert!(!report.mock_mode);
    assert_eq!(report.target_profile.as_deref(), Some("local_loopback"));
    assert_eq!(report.baseline_context_tokens, BASELINE_CONTEXT_TOKENS);
    assert_eq!(report.domains.len(), 8);
    assert!(report.all_domains_passed, "expected all 8 domains + J1 to pass");

    let j1 = report.j1_receipt.as_ref().expect("test: j1 receipt present");
    assert!(j1.formal_scoring_allowed);
    assert_eq!(j1.decision_probe_ok, Some(true));
    assert_eq!(j1.semantic_probe_ok, Some(true));
    assert_eq!(j1.tool_call_probe_ok, Some(true));
    assert!(report.decision_endpoint_probes.len() >= 6);
    let latency_tel = report
        .decision_latency_telemetry
        .as_ref()
        .expect("test: decision_latency_telemetry present");
    assert_eq!(latency_tel.sample_count, report.decision_endpoint_probes.len());
    assert_eq!(latency_tel.decisions_endpoint_count, 6);
    assert_eq!(latency_tel.logprobs_fallback_count, 0);
    assert!((latency_tel.loop1_target_ms - LOOP1_DECISION_TARGET_MS).abs() < 1e-9);
    assert!(latency_tel.p50_within_loop1_target);
    assert!(latency_tel.p95_within_loop1_target);
    assert!(report.six_clocks.is_some());
    assert!(report.jev_decision_index.is_some());

    assert!(tmp.path().join("j1_receipt.json").is_file());
    for domain in JointDomainKind::ALL {
        let ev_path = tmp
            .path()
            .join("evidence")
            .join(format!("{}.tv-evidence-v1.json", domain.as_str()));
        let raw = std::fs::read_to_string(&ev_path).expect("test: read evidence");
        let decoded: TvEvidenceV1 = serde_json::from_str(&raw).expect("test: strict B03 decode");
        validate_tv_evidence_v1(&decoded).expect("test: valid tv-evidence-v1");
    }
}
