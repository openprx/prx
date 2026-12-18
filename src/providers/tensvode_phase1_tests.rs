//! Phase 1 Track P1 tests: extended Tensvode J1 identity binding and `/v1/decisions` probe.

use super::tensvode::*;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::net::TcpListener;

#[derive(Clone)]
struct Phase1MockTvState {
    health_payload: Value,
    models_payload: Value,
    decision_status: StatusCode,
    decision_payload: Value,
}

async fn spawn_phase1_mock_tv(state: Phase1MockTvState) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind ephemeral Phase 1 mock Tensvode listener");
    let port = listener.local_addr().expect("test: read local addr").port();
    let shared = Arc::new(state);
    let app =
        Router::new()
            .route(
                "/health",
                get(|State(st): State<Arc<Phase1MockTvState>>| async move {
                    (StatusCode::OK, Json(st.health_payload.clone()))
                }),
            )
            .route(
                "/v1/models",
                get(|State(st): State<Arc<Phase1MockTvState>>| async move {
                    (StatusCode::OK, Json(st.models_payload.clone()))
                }),
            )
            .route(
                "/v1/decisions",
                post(
                    |State(st): State<Arc<Phase1MockTvState>>, Json(_req): Json<Value>| async move {
                        (st.decision_status, Json(st.decision_payload.clone()))
                    },
                ),
            )
            .with_state(shared);

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, handle)
}

fn phase1_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("test: build phase1 reqwest client")
}

fn valid_sha(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

fn healthy_phase1_state(model_id: &str) -> Phase1MockTvState {
    Phase1MockTvState {
        health_payload: json!({
            "status": "ok",
            "model": model_id,
            "backend": "metal",
            "base_sha256": valid_sha('1'),
            "tokenizer_sha256": valid_sha('2'),
            "template_sha256": valid_sha('3'),
            "compose_graph_sha256": valid_sha('a'),
            "jev_head_sha256": valid_sha('b'),
            "quant_codec": "tvqpack-ih4-v1",
            "abliteration_patch_sha256": valid_sha('c'),
            "context_length": 1_048_576
        }),
        models_payload: json!({
            "object": "list",
            "data": [{
                "id": model_id,
                "object": "model",
                "backend": "metal",
                "base_sha256": valid_sha('1'),
                "quant_codec": "tvqpack-ih4-v1"
            }]
        }),
        decision_status: StatusCode::OK,
        decision_payload: json!({
            "model": model_id,
            "probs": [0.85, 0.15],
            "best_index": 0,
            "confidence": 0.85,
            "entropy_nats": 0.4227,
            "should_abstain": false,
            "decision_ms": 3.2
        }),
    }
}

#[tokio::test]
async fn extended_identity_and_decision_probe_pass_when_all_fields_match() {
    let state = healthy_phase1_state("inkling-2-mor-8b");
    let (port, handle) = spawn_phase1_mock_tv(state).await;
    let client = phase1_http_client();

    let expected = TensvodeExpectedIdentity {
        run_id: "run-p1-valid".to_string(),
        endpoint: format!("http://127.0.0.1:{port}/v1"),
        expected_model_id: "inkling-2-mor-8b".to_string(),
        expected_base_sha256: Some(valid_sha('1')),
        expected_tokenizer_sha256: Some(valid_sha('2')),
        expected_template_sha256: Some(valid_sha('3')),
        compose_graph_sha256: Some(valid_sha('a')),
        jev_head_sha256: Some(valid_sha('b')),
        quant_codec: Some("TVQPACK-IH4-V1".to_string()),
        abliteration_patch_sha256: Some(valid_sha('c')),
        require_decision_probe: true,
        ..Default::default()
    };

    let receipt = probe_tensvode_j1(&client, &expected, TensvodeProbeKind::FormalEval).await;
    assert!(receipt.formal_scoring_allowed, "expected pass, got {receipt:?}");
    assert_eq!(receipt.decision_probe_ok, Some(true));
    let obs = receipt.observed.as_ref().expect("observed identity present");
    assert_eq!(obs.compose_graph_sha256.as_deref(), Some(valid_sha('a').as_str()));
    assert_eq!(obs.jev_head_sha256.as_deref(), Some(valid_sha('b').as_str()));
    assert_eq!(obs.quant_codec.as_deref(), Some("tvqpack-ih4-v1"));
    assert_eq!(obs.abliteration_patch_sha256.as_deref(), Some(valid_sha('c').as_str()));

    // Liveness never executes decision probe and never permits formal scoring.
    let liveness = probe_tensvode_j1(&client, &expected, TensvodeProbeKind::Liveness).await;
    assert!(!liveness.formal_scoring_allowed);
    assert_eq!(liveness.decision_probe_ok, None);

    handle.abort();
}

#[tokio::test]
async fn extended_identity_mismatch_or_missing_fails_closed() {
    let mut state = healthy_phase1_state("inkling-2-mor-8b");
    state
        .health_payload
        .as_object_mut()
        .expect("obj")
        .insert("jev_head_sha256".to_string(), json!(valid_sha('9')));
    state
        .health_payload
        .as_object_mut()
        .expect("obj")
        .remove("abliteration_patch_sha256");
    let (port, handle) = spawn_phase1_mock_tv(state).await;
    let client = phase1_http_client();

    let expected = TensvodeExpectedIdentity {
        run_id: "run-p1-mismatch".to_string(),
        endpoint: format!("http://127.0.0.1:{port}"),
        expected_model_id: "inkling-2-mor-8b".to_string(),
        compose_graph_sha256: Some(valid_sha('a')),
        jev_head_sha256: Some(valid_sha('b')),
        quant_codec: Some("gguf-q4_k_m".to_string()),
        abliteration_patch_sha256: Some(valid_sha('c')),
        require_decision_probe: true,
        ..Default::default()
    };

    let receipt = probe_tensvode_j1(&client, &expected, TensvodeProbeKind::FormalEval).await;
    assert!(!receipt.formal_scoring_allowed);
    assert!(
        receipt
            .failure_reasons
            .iter()
            .any(|r| r.starts_with("jev_head_sha256_mismatch:"))
    );
    assert!(
        receipt
            .failure_reasons
            .iter()
            .any(|r| r.starts_with("quant_codec_mismatch:"))
    );
    assert!(
        receipt
            .failure_reasons
            .iter()
            .any(|r| r.starts_with("abliteration_patch_sha256_mismatch:"))
    );

    handle.abort();
}

#[tokio::test]
async fn decision_probe_rejects_unnormalized_probs_and_missing_fields() {
    let mut bad_sum = healthy_phase1_state("inkling-2-mor-8b");
    bad_sum
        .decision_payload
        .as_object_mut()
        .expect("obj")
        .insert("probs".to_string(), json!([0.7, 0.7]));
    let (port1, h1) = spawn_phase1_mock_tv(bad_sum).await;
    let client = phase1_http_client();

    let receipt1 = probe_tensvode_j1(
        &client,
        &TensvodeExpectedIdentity {
            run_id: "run-bad-sum".to_string(),
            endpoint: format!("http://127.0.0.1:{port1}/v1"),
            expected_model_id: "inkling-2-mor-8b".to_string(),
            require_decision_probe: true,
            ..Default::default()
        },
        TensvodeProbeKind::FormalEval,
    )
    .await;
    assert!(!receipt1.formal_scoring_allowed);
    assert_eq!(receipt1.decision_probe_ok, Some(false));
    assert!(
        receipt1
            .failure_reasons
            .iter()
            .any(|r| r.contains("decision_probe_failed:") && r.contains("deviates from 1.0"))
    );
    h1.abort();

    let mut missing_abstain = healthy_phase1_state("inkling-2-mor-8b");
    missing_abstain
        .decision_payload
        .as_object_mut()
        .expect("obj")
        .remove("should_abstain");
    let (port2, h2) = spawn_phase1_mock_tv(missing_abstain).await;

    let receipt2 = probe_tensvode_j1(
        &client,
        &TensvodeExpectedIdentity {
            run_id: "run-missing-abstain".to_string(),
            endpoint: format!("http://127.0.0.1:{port2}/v1"),
            expected_model_id: "inkling-2-mor-8b".to_string(),
            require_decision_probe: true,
            ..Default::default()
        },
        TensvodeProbeKind::FormalEval,
    )
    .await;
    assert!(!receipt2.formal_scoring_allowed);
    assert_eq!(receipt2.decision_probe_ok, Some(false));
    assert!(receipt2.failure_reasons.iter().any(|r| r.contains("should_abstain")));
    h2.abort();
}

#[test]
fn verify_tensvode_request_binding_preserves_10_field_compat_and_enforces_extended_fields() {
    let legacy_json = json!({
        "model": "qwen3-8b",
        "adapter": null,
        "chat_template": valid_sha('3'),
        "tokenizer_sha256": valid_sha('2'),
        "semantic_digest": valid_sha('4'),
        "plan_digest": valid_sha('5'),
        "weight_digest": valid_sha('1'),
        "actual_backend": "metal",
        "snapshot_id": "snap-legacy",
        "generation": 2
    });
    let expected_legacy: TensvodeRequestBinding =
        serde_json::from_value(legacy_json.clone()).expect("legacy 10-field request deserializes");
    let observed_legacy: TensvodeObservedBinding =
        serde_json::from_value(legacy_json).expect("legacy 10-field observed deserializes");

    let j1_legacy = TensvodeJ1Receipt {
        run_id: "j1-legacy".to_string(),
        probe_kind: TensvodeProbeKind::FormalEval,
        endpoint: "http://127.0.0.1:18080/v1".to_string(),
        expected_model_id: "qwen3-8b".to_string(),
        observed: Some(TensvodeObservedIdentity {
            model_id: "qwen3-8b".to_string(),
            backend: Some("metal".to_string()),
            base_sha256: Some(valid_sha('1')),
            tokenizer_sha256: Some(valid_sha('2')),
            template_sha256: Some(valid_sha('3')),
            ..Default::default()
        }),
        model_discovery_ok: true,
        semantic_probe_ok: Some(true),
        tool_call_probe_ok: None,
        decision_probe_ok: None,
        formal_scoring_allowed: true,
        failure_reasons: Vec::new(),
        checked_at: "2026-12-18T08:00:00Z".to_string(),
    };
    let receipt = verify_tensvode_request_binding(&expected_legacy, &observed_legacy, &j1_legacy)
        .expect("existing 10-field caller passes 100% when extended fields are None");
    assert_eq!(receipt.compose_graph_sha256, None);

    // When extended fields are expected, missing from live J1 receipt MUST fail closed.
    let mut expected_ext = expected_legacy;
    expected_ext.compose_graph_sha256 = Some(valid_sha('a'));
    expected_ext.jev_head_sha256 = Some(valid_sha('b'));
    expected_ext.quant_codec = Some("tvqpack-ih4-v1".to_string());
    expected_ext.abliteration_patch_sha256 = Some(valid_sha('c'));

    let mut observed_ext = observed_legacy;
    observed_ext.compose_graph_sha256 = Some(valid_sha('a'));
    observed_ext.jev_head_sha256 = Some(valid_sha('b'));
    observed_ext.quant_codec = Some("tvqpack-ih4-v1".to_string());
    observed_ext.abliteration_patch_sha256 = Some(valid_sha('c'));

    let err = verify_tensvode_request_binding(&expected_ext, &observed_ext, &j1_legacy)
        .expect_err("missing extended digests on J1 receipt must fail closed");
    assert!(err.to_string().contains("j1.compose_graph_sha256"));
    assert!(err.to_string().contains("j1.jev_head_sha256"));
    assert!(err.to_string().contains("j1.quant_codec"));
    assert!(err.to_string().contains("j1.abliteration_patch_sha256"));

    // Matching extended fields on both observed and J1 receipt pass cleanly.
    let mut j1_ext = j1_legacy;
    if let Some(obs) = j1_ext.observed.as_mut() {
        obs.compose_graph_sha256 = Some(valid_sha('a'));
        obs.jev_head_sha256 = Some(valid_sha('b'));
        obs.quant_codec = Some("tvqpack-ih4-v1".to_string());
        obs.abliteration_patch_sha256 = Some(valid_sha('c'));
    }
    let verified =
        verify_tensvode_request_binding(&expected_ext, &observed_ext, &j1_ext).expect("matching extended digests pass");
    assert_eq!(verified.compose_graph_sha256.as_deref(), Some(valid_sha('a').as_str()));
    assert_eq!(verified.jev_head_sha256.as_deref(), Some(valid_sha('b').as_str()));
    assert_eq!(verified.quant_codec.as_deref(), Some("tvqpack-ih4-v1"));
    assert_eq!(
        verified.abliteration_patch_sha256.as_deref(),
        Some(valid_sha('c').as_str())
    );
}
