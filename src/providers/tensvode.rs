//! Tensvode (`tv`) endpoint resolution and J1 model-identity handshake verification.
//!
//! OpenPRX defaults the built-in `tensvode` provider to `http://127.0.0.1:18080/v1`, whereas
//! `tv serve` defaults to port `8080` and serves `"tensvode-tier0"` (`backend: "tier0"`) when
//! started without `--model`. This module locks formal evaluation against silent misrouting,
//! demo/Tier0 fallback, or weight swaps under the same model name:
//!
//! 1. Explicit endpoint resolution (`api_url` > `PRX_TENSVODE_BASE_URL` > `TENSVODE_BASE_URL` >
//!    `http://127.0.0.1:18080/v1`) with `/v1` normalization.
//! 2. Structured J1 identity receipts (`TensvodeJ1Receipt`) separating ordinary `Liveness` probes
//!    from `FormalEval` scoring gates (`formal_scoring_allowed` is always `false` for `Liveness`).
//! 3. Strict rejection of demo/Tier0 models, mismatched model IDs, missing/mismatched weight or
//!    template SHA-256 digests, and failed semantic or tool-call probes.

use super::aliases::endpoint_url;
pub use super::aliases::{
    TENSVODE_BASE_URL_ENV, TENSVODE_BASE_URL_FALLBACK_ENV, normalize_tensvode_base_url, resolve_tensvode_base_url,
    resolve_tensvode_base_url_with_env,
};
use super::redact_endpoint_userinfo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Default OpenAI-compatible base URL for local Tensvode (`tv serve --port 18080`).
pub const TENSVODE_DEFAULT_ENDPOINT: &str = super::aliases::TENSVODE_DEFAULT_BASE_URL;

/// Expected arithmetic answer verified by the deterministic semantic probe.
const SEMANTIC_PROBE_EXPECTED_ANSWER: &str = "42";

/// Minimal tool name exercised by the deterministic tool-call probe.
const TOOL_CALL_PROBE_NAME: &str = "get_probe_token";

/// Distinguishes ordinary liveness inspection from a formal evaluation gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TensvodeProbeKind {
    /// Connectivity and model-discovery probe. Never permits formal scoring.
    Liveness,
    /// Full J1 identity, digest, and optional inference/tool-call gate for formal scoring.
    FormalEval,
}

/// Caller-declared J1 identity contract expected from a Tensvode endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TensvodeExpectedIdentity {
    pub run_id: String,
    pub endpoint: String,
    pub expected_model_id: String,
    #[serde(default)]
    pub expected_base_sha256: Option<String>,
    #[serde(default)]
    pub expected_adapter_sha256: Option<String>,
    #[serde(default)]
    pub expected_tokenizer_sha256: Option<String>,
    #[serde(default)]
    pub expected_template_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_graph_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_head_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abliteration_patch_sha256: Option<String>,
    #[serde(default)]
    pub allow_demo_model: bool,
    #[serde(default)]
    pub require_tool_call_probe: bool,
    #[serde(default)]
    pub require_semantic_probe: bool,
    #[serde(default)]
    pub require_decision_probe: bool,
}

/// Model identity metadata observed live from Tensvode `/health` and `/v1/models`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TensvodeObservedIdentity {
    pub model_id: String,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub base_sha256: Option<String>,
    #[serde(default)]
    pub adapter_sha256: Option<String>,
    #[serde(default)]
    pub tokenizer_sha256: Option<String>,
    #[serde(default)]
    pub template_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_graph_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_head_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abliteration_patch_sha256: Option<String>,
    #[serde(default)]
    pub quantization: Option<String>,
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub is_demo_model: bool,
}

/// Auditable receipt produced by [`probe_tensvode_j1`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TensvodeJ1Receipt {
    pub run_id: String,
    pub probe_kind: TensvodeProbeKind,
    pub endpoint: String,
    pub expected_model_id: String,
    pub observed: Option<TensvodeObservedIdentity>,
    pub model_discovery_ok: bool,
    pub semantic_probe_ok: Option<bool>,
    pub tool_call_probe_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_probe_ok: Option<bool>,
    pub formal_scoring_allowed: bool,
    pub failure_reasons: Vec<String>,
    pub checked_at: String,
}

/// Returns `true` when the observed identity represents a demo, mock, or Tier0 fallback model.
#[must_use]
pub fn is_demo_or_tier0_identity(model_id: &str, backend: Option<&str>, reported_demo: Option<bool>) -> bool {
    if reported_demo == Some(true) {
        return true;
    }
    let normalized_id = model_id.trim().to_ascii_lowercase();
    if normalized_id == "tensvode-tier0" || normalized_id.starts_with("demo") || normalized_id.starts_with("mock") {
        return true;
    }
    backend.is_some_and(|value| value.trim().eq_ignore_ascii_case("tier0"))
}

/// Derive the root `<base_root>/health` URL for a Tensvode endpoint (stripping trailing `/v1`).
#[must_use]
pub fn tensvode_health_url(endpoint: &str) -> Option<String> {
    let base_v1 = normalize_tensvode_base_url(endpoint);
    let mut url = reqwest::Url::parse(&base_v1).ok()?;
    let path = url.path().trim_end_matches('/');
    let root_path = path.strip_suffix("/v1").unwrap_or(path);
    url.set_path(&format!("{root_path}/health"));
    url.set_fragment(None);
    Some(url.to_string())
}

/// Derive the `<base_v1>/models` URL for a Tensvode endpoint.
#[must_use]
pub fn tensvode_models_url(endpoint: &str) -> Option<String> {
    let base_v1 = normalize_tensvode_base_url(endpoint);
    endpoint_url(&base_v1, "/models")
}

/// Derive the `<base_v1>/chat/completions` URL for a Tensvode endpoint.
#[must_use]
pub fn tensvode_chat_completions_url(endpoint: &str) -> Option<String> {
    let base_v1 = normalize_tensvode_base_url(endpoint);
    endpoint_url(&base_v1, "/chat/completions")
}

/// Derive the `<base_v1>/decisions` URL for a Tensvode System-1 decision endpoint.
#[must_use]
pub fn tensvode_decisions_url(endpoint: &str) -> Option<String> {
    let base_v1 = normalize_tensvode_base_url(endpoint);
    endpoint_url(&base_v1, "/decisions")
}

#[derive(Debug, Default)]
struct ParsedMetadata {
    model_id: Option<String>,
    backend: Option<String>,
    base_sha256: Option<String>,
    adapter_sha256: Option<String>,
    tokenizer_sha256: Option<String>,
    template_sha256: Option<String>,
    compose_graph_sha256: Option<String>,
    jev_head_sha256: Option<String>,
    quant_codec: Option<String>,
    abliteration_patch_sha256: Option<String>,
    quantization: Option<String>,
    context_length: Option<u64>,
    is_demo_model: Option<bool>,
}

fn non_empty_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    })
}

fn nested_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    non_empty_str(value, keys).or_else(|| {
        ["identity", "metadata", "j1"]
            .iter()
            .find_map(|container| value.get(*container).and_then(|sub| non_empty_str(sub, keys)))
    })
}

fn nested_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    let direct = |obj: &Value| keys.iter().find_map(|key| obj.get(*key).and_then(Value::as_u64));
    direct(value).or_else(|| {
        ["identity", "metadata", "j1"]
            .iter()
            .find_map(|container| value.get(*container).and_then(direct))
    })
}

fn nested_bool(value: &Value, keys: &[&str]) -> Option<bool> {
    let direct = |obj: &Value| keys.iter().find_map(|key| obj.get(*key).and_then(Value::as_bool));
    direct(value).or_else(|| {
        ["identity", "metadata", "j1"]
            .iter()
            .find_map(|container| value.get(*container).and_then(direct))
    })
}

fn parse_metadata(value: &Value) -> ParsedMetadata {
    ParsedMetadata {
        model_id: nested_str(value, &["id", "model_id", "model"]).map(ToOwned::to_owned),
        backend: nested_str(value, &["backend", "runtime_backend"]).map(ToOwned::to_owned),
        base_sha256: nested_str(value, &["base_sha256", "base_model_sha256", "weights_sha256"]).map(ToOwned::to_owned),
        adapter_sha256: nested_str(value, &["adapter_sha256", "lora_sha256"]).map(ToOwned::to_owned),
        tokenizer_sha256: nested_str(value, &["tokenizer_sha256"]).map(ToOwned::to_owned),
        template_sha256: nested_str(value, &["template_sha256", "chat_template_sha256"]).map(ToOwned::to_owned),
        compose_graph_sha256: nested_str(value, &["compose_graph_sha256"]).map(ToOwned::to_owned),
        jev_head_sha256: nested_str(value, &["jev_head_sha256"]).map(ToOwned::to_owned),
        quant_codec: nested_str(value, &["quant_codec", "quantization_codec"]).map(ToOwned::to_owned),
        abliteration_patch_sha256: nested_str(value, &["abliteration_patch_sha256"]).map(ToOwned::to_owned),
        quantization: nested_str(value, &["quantization", "quant"]).map(ToOwned::to_owned),
        context_length: nested_u64(value, &["context_length", "max_context_length", "n_ctx"]),
        is_demo_model: nested_bool(value, &["is_demo_model", "demo_model", "is_tier0"]),
    }
}

fn normalize_sha256(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    trimmed.strip_prefix("sha256:").unwrap_or(&trimmed).to_string()
}

fn verify_expected_sha(
    field_name: &str,
    expected: Option<&str>,
    observed: Option<&str>,
    failure_reasons: &mut Vec<String>,
) {
    let Some(expected_raw) = expected.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    let expected_norm = normalize_sha256(expected_raw);
    match observed.map(str::trim).filter(|value| !value.is_empty()) {
        None => failure_reasons.push(format!(
            "{field_name}_mismatch: expected {expected_norm}, observed <missing>"
        )),
        Some(observed_raw) => {
            let observed_norm = normalize_sha256(observed_raw);
            if observed_norm != expected_norm {
                failure_reasons.push(format!(
                    "{field_name}_mismatch: expected {expected_norm}, observed {observed_norm}"
                ));
            }
        }
    }
}

fn verify_expected_codec(
    field_name: &str,
    expected: Option<&str>,
    observed: Option<&str>,
    failure_reasons: &mut Vec<String>,
) {
    let Some(expected_raw) = expected.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    match observed.map(str::trim).filter(|value| !value.is_empty()) {
        None => failure_reasons.push(format!(
            "{field_name}_mismatch: expected {expected_raw}, observed <missing>"
        )),
        Some(observed_raw) if !observed_raw.eq_ignore_ascii_case(expected_raw) => {
            failure_reasons.push(format!(
                "{field_name}_mismatch: expected {expected_raw}, observed {observed_raw}"
            ));
        }
        Some(_) => {}
    }
}

async fn fetch_optional_health(client: &reqwest::Client, health_url: &str) -> Option<ParsedMetadata> {
    let response = client.get(health_url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let payload: Value = response.json().await.ok()?;
    Some(parse_metadata(&payload))
}

fn select_model_entry<'a>(models: &'a [Value], expected_model_id: &str) -> Option<&'a Value> {
    let expected = expected_model_id.trim();
    if !expected.is_empty()
        && let Some(matched) = models
            .iter()
            .find(|entry| non_empty_str(entry, &["id", "model_id", "model"]) == Some(expected))
    {
        return Some(matched);
    }
    models.first()
}

fn merge_observed_identity(
    model_meta: ParsedMetadata,
    health_meta: Option<ParsedMetadata>,
) -> Option<TensvodeObservedIdentity> {
    let model_id = model_meta.model_id?;
    let health = health_meta.unwrap_or_default();
    let health_backend_is_tier0 = health
        .backend
        .as_deref()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("tier0"));
    let backend = model_meta.backend.or(health.backend);
    let reported_demo =
        if model_meta.is_demo_model == Some(true) || health.is_demo_model == Some(true) || health_backend_is_tier0 {
            Some(true)
        } else {
            model_meta.is_demo_model.or(health.is_demo_model)
        };
    let is_demo_model = is_demo_or_tier0_identity(&model_id, backend.as_deref(), reported_demo);
    Some(TensvodeObservedIdentity {
        model_id,
        backend,
        base_sha256: model_meta.base_sha256.or(health.base_sha256),
        adapter_sha256: model_meta.adapter_sha256.or(health.adapter_sha256),
        tokenizer_sha256: model_meta.tokenizer_sha256.or(health.tokenizer_sha256),
        template_sha256: model_meta.template_sha256.or(health.template_sha256),
        compose_graph_sha256: model_meta.compose_graph_sha256.or(health.compose_graph_sha256),
        jev_head_sha256: model_meta.jev_head_sha256.or(health.jev_head_sha256),
        quant_codec: model_meta.quant_codec.or(health.quant_codec),
        abliteration_patch_sha256: model_meta
            .abliteration_patch_sha256
            .or(health.abliteration_patch_sha256),
        quantization: model_meta.quantization.or(health.quantization),
        context_length: model_meta.context_length.or(health.context_length),
        is_demo_model,
    })
}

async fn run_semantic_probe(client: &reqwest::Client, chat_url: &str, model_id: &str) -> Result<(), String> {
    let body = json!({
        "model": model_id,
        "messages": [
            {
                "role": "system",
                "content": "You are running a deterministic inference verification probe. Reply concisely with the exact answer."
            },
            {
                "role": "user",
                "content": "Reply with the exact sum of 17 + 25 as digits."
            }
        ],
        "temperature": 0.0,
        "max_tokens": 64,
        "stream": false
    });
    let response = client
        .post(chat_url)
        .json(&body)
        .send()
        .await
        .map_err(|err| format!("transport error: {}", err.without_url()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|err| format!("invalid JSON response: {err}"))?;
    if let Some(resp_model) = payload.get("model").and_then(Value::as_str)
        && is_demo_or_tier0_identity(resp_model, None, None)
    {
        return Err(format!("chat response reported demo/tier0 model '{resp_model}'"));
    }
    let content = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if content.contains(SEMANTIC_PROBE_EXPECTED_ANSWER) {
        Ok(())
    } else {
        Err(format!(
            "expected answer containing '{SEMANTIC_PROBE_EXPECTED_ANSWER}', got '{}'",
            crate::util::truncate_with_ellipsis(content.trim(), 80)
        ))
    }
}

fn tool_call_arguments_are_valid_object(arguments: Option<&Value>) -> bool {
    match arguments {
        Some(Value::Object(_)) => true,
        Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).is_ok_and(|parsed| parsed.is_object()),
        _ => false,
    }
}

async fn run_tool_call_probe(client: &reqwest::Client, chat_url: &str, model_id: &str) -> Result<(), String> {
    let body = json!({
        "model": model_id,
        "messages": [
            {
                "role": "system",
                "content": "You are running a tool-calling verification probe. You MUST invoke the get_probe_token tool."
            },
            {
                "role": "user",
                "content": "Call get_probe_token with key \"j1_probe\"."
            }
        ],
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": TOOL_CALL_PROBE_NAME,
                    "description": "Returns the verification token for a probe key.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "key": {
                                "type": "string",
                                "description": "Probe key identifier."
                            }
                        },
                        "required": ["key"],
                        "additionalProperties": false
                    }
                }
            }
        ],
        "tool_choice": "auto",
        "temperature": 0.0,
        "max_tokens": 128,
        "stream": false
    });
    let response = client
        .post(chat_url)
        .json(&body)
        .send()
        .await
        .map_err(|err| format!("transport error: {}", err.without_url()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|err| format!("invalid JSON response: {err}"))?;
    if let Some(resp_model) = payload.get("model").and_then(Value::as_str)
        && is_demo_or_tier0_identity(resp_model, None, None)
    {
        return Err(format!("chat response reported demo/tier0 model '{resp_model}'"));
    }
    let Some(tool_calls) = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("tool_calls"))
        .and_then(Value::as_array)
    else {
        return Err("response contained no tool_calls".to_string());
    };
    let valid_call = tool_calls.iter().any(|call| {
        let Some(function) = call.get("function") else {
            return false;
        };
        let name_matches = function
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.trim() == TOOL_CALL_PROBE_NAME);
        name_matches && tool_call_arguments_are_valid_object(function.get("arguments"))
    });
    if valid_call {
        Ok(())
    } else {
        Err(format!(
            "response did not include a valid '{TOOL_CALL_PROBE_NAME}' tool call with JSON object arguments"
        ))
    }
}

async fn run_decision_probe(client: &reqwest::Client, decisions_url: &str, model_id: &str) -> Result<(), String> {
    let body = json!({
        "model": model_id,
        "query_kind": "for_me",
        "prompt": "Deterministic J1 System-1 decision probe: select whether this probe targets this endpoint.",
        "options": ["yes", "no"],
        "act_min_confidence": 0.5
    });
    let response = client
        .post(decisions_url)
        .json(&body)
        .send()
        .await
        .map_err(|err| format!("transport error: {}", err.without_url()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|err| format!("invalid JSON response: {err}"))?;
    if let Some(resp_model) = payload.get("model").and_then(Value::as_str)
        && is_demo_or_tier0_identity(resp_model, None, None)
    {
        return Err(format!("decision response reported demo/tier0 model '{resp_model}'"));
    }
    let Some(probs_arr) = payload.get("probs").and_then(Value::as_array) else {
        return Err("response missing 'probs' array".to_string());
    };
    if probs_arr.is_empty() {
        return Err("response 'probs' array is empty".to_string());
    }
    let mut sum = 0.0_f64;
    for item in probs_arr {
        let Some(p) = item.as_f64() else {
            return Err("response 'probs' contains non-numeric entry".to_string());
        };
        if !p.is_finite() || !(0.0..=1.0).contains(&p) {
            return Err(format!("response 'probs' entry out of [0, 1]: {p}"));
        }
        sum += p;
    }
    if (sum - 1.0).abs() > 1e-3 {
        return Err(format!("response 'probs' sum {sum:.6} deviates from 1.0 by > 1e-3"));
    }
    let Some(confidence) = payload.get("confidence").and_then(Value::as_f64) else {
        return Err("response missing finite 'confidence'".to_string());
    };
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(format!("response 'confidence' invalid: {confidence}"));
    }
    let Some(entropy_nats) = payload.get("entropy_nats").and_then(Value::as_f64) else {
        return Err("response missing finite 'entropy_nats'".to_string());
    };
    if !entropy_nats.is_finite() || entropy_nats < 0.0 {
        return Err(format!("response 'entropy_nats' invalid: {entropy_nats}"));
    }
    if payload.get("should_abstain").and_then(Value::as_bool).is_none() {
        return Err("response missing boolean 'should_abstain'".to_string());
    }
    let Some(decision_ms) = payload.get("decision_ms").and_then(Value::as_f64) else {
        return Err("response missing finite 'decision_ms'".to_string());
    };
    if !decision_ms.is_finite() || decision_ms < 0.0 {
        return Err(format!("response 'decision_ms' invalid: {decision_ms}"));
    }
    Ok(())
}

/// Probe a Tensvode endpoint and emit a J1 identity receipt.
///
/// - For [`TensvodeProbeKind::Liveness`], `formal_scoring_allowed` is ALWAYS `false`.
/// - For [`TensvodeProbeKind::FormalEval`], `formal_scoring_allowed` is `true` only when discovery
///   succeeds, the served model is not demo/Tier0, `expected_model_id` and all configured SHA-256
///   digests match, and any enabled semantic/tool-call probes pass.
pub async fn probe_tensvode_j1(
    client: &reqwest::Client,
    expected: &TensvodeExpectedIdentity,
    kind: TensvodeProbeKind,
) -> TensvodeJ1Receipt {
    let raw_endpoint = if expected.endpoint.trim().is_empty() {
        resolve_tensvode_base_url(None)
    } else {
        normalize_tensvode_base_url(&expected.endpoint)
    };
    let redacted_endpoint = redact_endpoint_userinfo(&raw_endpoint).into_owned();
    let checked_at = chrono::Utc::now().to_rfc3339();
    let mut failure_reasons = Vec::new();

    let Some(models_url) = tensvode_models_url(&raw_endpoint) else {
        failure_reasons.push(format!(
            "endpoint_unreachable: invalid endpoint URL {redacted_endpoint}"
        ));
        return TensvodeJ1Receipt {
            run_id: expected.run_id.clone(),
            probe_kind: kind,
            endpoint: redacted_endpoint,
            expected_model_id: expected.expected_model_id.clone(),
            observed: None,
            model_discovery_ok: false,
            semantic_probe_ok: None,
            tool_call_probe_ok: None,
            decision_probe_ok: None,
            formal_scoring_allowed: false,
            failure_reasons,
            checked_at,
        };
    };

    let health_meta = match tensvode_health_url(&raw_endpoint) {
        Some(url) => fetch_optional_health(client, &url).await,
        None => None,
    };

    let models_response = match client.get(&models_url).send().await {
        Ok(resp) => resp,
        Err(err) => {
            failure_reasons.push(format!(
                "endpoint_unreachable: GET {} failed: {}",
                redact_endpoint_userinfo(&models_url),
                err.without_url()
            ));
            return TensvodeJ1Receipt {
                run_id: expected.run_id.clone(),
                probe_kind: kind,
                endpoint: redacted_endpoint,
                expected_model_id: expected.expected_model_id.clone(),
                observed: None,
                model_discovery_ok: false,
                semantic_probe_ok: None,
                tool_call_probe_ok: None,
                decision_probe_ok: None,
                formal_scoring_allowed: false,
                failure_reasons,
                checked_at,
            };
        }
    };

    if !models_response.status().is_success() {
        failure_reasons.push(format!(
            "endpoint_unreachable: GET {} returned HTTP {}",
            redact_endpoint_userinfo(&models_url),
            models_response.status().as_u16()
        ));
        return TensvodeJ1Receipt {
            run_id: expected.run_id.clone(),
            probe_kind: kind,
            endpoint: redacted_endpoint,
            expected_model_id: expected.expected_model_id.clone(),
            observed: None,
            model_discovery_ok: false,
            semantic_probe_ok: None,
            tool_call_probe_ok: None,
            decision_probe_ok: None,
            formal_scoring_allowed: false,
            failure_reasons,
            checked_at,
        };
    }

    let models_payload: Value = match models_response.json().await {
        Ok(value) => value,
        Err(err) => {
            failure_reasons.push(format!("model_discovery_invalid_json: {err}"));
            return TensvodeJ1Receipt {
                run_id: expected.run_id.clone(),
                probe_kind: kind,
                endpoint: redacted_endpoint,
                expected_model_id: expected.expected_model_id.clone(),
                observed: None,
                model_discovery_ok: false,
                semantic_probe_ok: None,
                tool_call_probe_ok: None,
                decision_probe_ok: None,
                formal_scoring_allowed: false,
                failure_reasons,
                checked_at,
            };
        }
    };

    let Some(data) = models_payload
        .get("data")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
    else {
        failure_reasons.push("model_discovery_empty: /v1/models returned no models".to_string());
        return TensvodeJ1Receipt {
            run_id: expected.run_id.clone(),
            probe_kind: kind,
            endpoint: redacted_endpoint,
            expected_model_id: expected.expected_model_id.clone(),
            observed: None,
            model_discovery_ok: false,
            semantic_probe_ok: None,
            tool_call_probe_ok: None,
            decision_probe_ok: None,
            formal_scoring_allowed: false,
            failure_reasons,
            checked_at,
        };
    };

    let Some(selected_entry) = select_model_entry(data, &expected.expected_model_id) else {
        failure_reasons.push("model_discovery_empty: /v1/models returned no selectable entry".to_string());
        return TensvodeJ1Receipt {
            run_id: expected.run_id.clone(),
            probe_kind: kind,
            endpoint: redacted_endpoint,
            expected_model_id: expected.expected_model_id.clone(),
            observed: None,
            model_discovery_ok: false,
            semantic_probe_ok: None,
            tool_call_probe_ok: None,
            decision_probe_ok: None,
            formal_scoring_allowed: false,
            failure_reasons,
            checked_at,
        };
    };

    let Some(observed) = merge_observed_identity(parse_metadata(selected_entry), health_meta) else {
        failure_reasons.push("model_discovery_missing_id: /v1/models entry missing model id".to_string());
        return TensvodeJ1Receipt {
            run_id: expected.run_id.clone(),
            probe_kind: kind,
            endpoint: redacted_endpoint,
            expected_model_id: expected.expected_model_id.clone(),
            observed: None,
            model_discovery_ok: false,
            semantic_probe_ok: None,
            tool_call_probe_ok: None,
            decision_probe_ok: None,
            formal_scoring_allowed: false,
            failure_reasons,
            checked_at,
        };
    };

    let model_discovery_ok = true;

    if observed.is_demo_model && (kind == TensvodeProbeKind::FormalEval || !expected.allow_demo_model) {
        failure_reasons.push("demo_or_tier0_model_rejected".to_string());
    }

    let expected_id = expected.expected_model_id.trim();
    if expected_id.is_empty() {
        failure_reasons.push("expected_model_id_empty".to_string());
    } else if observed.model_id.trim() != expected_id {
        failure_reasons.push(format!(
            "model_id_mismatch: expected {expected_id}, observed {}",
            observed.model_id.trim()
        ));
    }

    verify_expected_sha(
        "base_sha256",
        expected.expected_base_sha256.as_deref(),
        observed.base_sha256.as_deref(),
        &mut failure_reasons,
    );
    verify_expected_sha(
        "adapter_sha256",
        expected.expected_adapter_sha256.as_deref(),
        observed.adapter_sha256.as_deref(),
        &mut failure_reasons,
    );
    verify_expected_sha(
        "tokenizer_sha256",
        expected.expected_tokenizer_sha256.as_deref(),
        observed.tokenizer_sha256.as_deref(),
        &mut failure_reasons,
    );
    verify_expected_sha(
        "template_sha256",
        expected.expected_template_sha256.as_deref(),
        observed.template_sha256.as_deref(),
        &mut failure_reasons,
    );
    verify_expected_sha(
        "compose_graph_sha256",
        expected.compose_graph_sha256.as_deref(),
        observed.compose_graph_sha256.as_deref(),
        &mut failure_reasons,
    );
    verify_expected_sha(
        "jev_head_sha256",
        expected.jev_head_sha256.as_deref(),
        observed.jev_head_sha256.as_deref(),
        &mut failure_reasons,
    );
    verify_expected_codec(
        "quant_codec",
        expected.quant_codec.as_deref(),
        observed.quant_codec.as_deref(),
        &mut failure_reasons,
    );
    verify_expected_sha(
        "abliteration_patch_sha256",
        expected.abliteration_patch_sha256.as_deref(),
        observed.abliteration_patch_sha256.as_deref(),
        &mut failure_reasons,
    );

    let mut semantic_probe_ok = None;
    let mut tool_call_probe_ok = None;
    let mut decision_probe_ok = None;

    if kind == TensvodeProbeKind::FormalEval && failure_reasons.is_empty() {
        if expected.require_semantic_probe || expected.require_tool_call_probe {
            if let Some(chat_url) = tensvode_chat_completions_url(&raw_endpoint) {
                if expected.require_semantic_probe {
                    match run_semantic_probe(client, &chat_url, &observed.model_id).await {
                        Ok(()) => semantic_probe_ok = Some(true),
                        Err(reason) => {
                            semantic_probe_ok = Some(false);
                            failure_reasons.push(format!("semantic_probe_failed: {reason}"));
                        }
                    }
                }
                if expected.require_tool_call_probe {
                    match run_tool_call_probe(client, &chat_url, &observed.model_id).await {
                        Ok(()) => tool_call_probe_ok = Some(true),
                        Err(reason) => {
                            tool_call_probe_ok = Some(false);
                            failure_reasons.push(format!("tool_call_probe_failed: {reason}"));
                        }
                    }
                }
            } else {
                failure_reasons.push(format!(
                    "endpoint_unreachable: unable to construct chat completions URL for {redacted_endpoint}"
                ));
            }
        }
        if expected.require_decision_probe {
            if let Some(decisions_url) = tensvode_decisions_url(&raw_endpoint) {
                match run_decision_probe(client, &decisions_url, &observed.model_id).await {
                    Ok(()) => decision_probe_ok = Some(true),
                    Err(reason) => {
                        decision_probe_ok = Some(false);
                        failure_reasons.push(format!("decision_probe_failed: {reason}"));
                    }
                }
            } else {
                decision_probe_ok = Some(false);
                failure_reasons.push(format!(
                    "endpoint_unreachable: unable to construct decisions URL for {redacted_endpoint}"
                ));
            }
        }
    }

    let formal_scoring_allowed = kind == TensvodeProbeKind::FormalEval
        && model_discovery_ok
        && !observed.is_demo_model
        && failure_reasons.is_empty()
        && (!expected.require_semantic_probe || semantic_probe_ok == Some(true))
        && (!expected.require_tool_call_probe || tool_call_probe_ok == Some(true))
        && (!expected.require_decision_probe || decision_probe_ok == Some(true));

    TensvodeJ1Receipt {
        run_id: expected.run_id.clone(),
        probe_kind: kind,
        endpoint: redacted_endpoint,
        expected_model_id: expected.expected_model_id.clone(),
        observed: Some(observed),
        model_discovery_ok,
        semantic_probe_ok,
        tool_call_probe_ok,
        decision_probe_ok,
        formal_scoring_allowed,
        failure_reasons,
        checked_at,
    }
}

/// Caller-pinned per-request Tensvode identity contract (B2.05).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TensvodeRequestBinding {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    pub chat_template: String,
    pub tokenizer_sha256: String,
    pub semantic_digest: String,
    pub plan_digest: String,
    pub weight_digest: String,
    pub actual_backend: String,
    pub snapshot_id: String,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_graph_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_head_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abliteration_patch_sha256: Option<String>,
}

/// Observed per-request Tensvode execution binding reported by `tv` / `tv-train` or HTTP response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TensvodeObservedBinding {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    pub chat_template: String,
    pub tokenizer_sha256: String,
    pub semantic_digest: String,
    pub plan_digest: String,
    pub weight_digest: String,
    pub actual_backend: String,
    pub snapshot_id: String,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_graph_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_head_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abliteration_patch_sha256: Option<String>,
}

/// Verified per-request binding receipt proving zero silent model, digest, backend, or generation drift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TensvodeBindingReceipt {
    pub j1_run_id: String,
    pub endpoint: String,
    pub model: String,
    pub adapter: Option<String>,
    pub chat_template: String,
    pub tokenizer_sha256: String,
    pub semantic_digest: String,
    pub plan_digest: String,
    pub weight_digest: String,
    pub actual_backend: String,
    pub snapshot_id: String,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_graph_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_head_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abliteration_patch_sha256: Option<String>,
    pub verified_at: String,
}

/// Verify per-request Tensvode binding against both the expected study contract and a live
/// `FormalEval` [`TensvodeJ1Receipt`]. Fails closed on any mismatch, demo/Tier0 model,
/// silent backend fallback, or generation/snapshot drift.
pub fn verify_tensvode_request_binding(
    expected: &TensvodeRequestBinding,
    observed: &TensvodeObservedBinding,
    j1_receipt: &TensvodeJ1Receipt,
) -> anyhow::Result<TensvodeBindingReceipt> {
    if j1_receipt.probe_kind != TensvodeProbeKind::FormalEval || !j1_receipt.formal_scoring_allowed {
        anyhow::bail!(
            "BINDING_MISMATCH: formal_scoring_allowed is false (probe_kind={:?}, reasons={:?})",
            j1_receipt.probe_kind,
            j1_receipt.failure_reasons
        );
    }
    let Some(j1_obs) = j1_receipt.observed.as_ref() else {
        anyhow::bail!("BINDING_MISMATCH: J1 receipt is missing observed model identity");
    };
    if j1_obs.is_demo_model
        || is_demo_or_tier0_identity(&observed.model, Some(&observed.actual_backend), None)
        || is_demo_or_tier0_identity(&expected.model, Some(&expected.actual_backend), None)
    {
        anyhow::bail!("BINDING_MISMATCH: demo or tier0 model/backend is forbidden for formal research runs");
    }

    let mut mismatches = Vec::new();
    let check_eq = |field: &str, exp: &str, obs: &str, out: &mut Vec<String>| {
        if exp.trim().is_empty() || exp.trim() != obs.trim() {
            out.push(format!(
                "{field}: expected `{}` != observed `{}`",
                exp.trim(),
                obs.trim()
            ));
        }
    };
    let check_sha = |field: &str, exp: &str, obs: &str, out: &mut Vec<String>| {
        let e = normalize_sha256(exp);
        let o = normalize_sha256(obs);
        if e.len() != 64 || !e.bytes().all(|b| b.is_ascii_hexdigit()) {
            out.push(format!("{field}: invalid 64-char sha256 digest `{e}`"));
        } else if e != o {
            out.push(format!("{field}: expected `{e}` != observed `{o}`"));
        }
    };

    check_eq("model", &expected.model, &observed.model, &mut mismatches);
    check_eq("j1.model_id", &expected.model, &j1_obs.model_id, &mut mismatches);
    if expected.adapter != observed.adapter {
        mismatches.push(format!(
            "adapter: expected `{:?}` != observed `{:?}`",
            expected.adapter, observed.adapter
        ));
    }
    check_eq(
        "chat_template",
        &expected.chat_template,
        &observed.chat_template,
        &mut mismatches,
    );
    if let Some(ref j1_tmpl) = j1_obs.template_sha256
        && normalize_sha256(&expected.chat_template) != normalize_sha256(j1_tmpl)
    {
        mismatches.push(format!(
            "j1.template_sha256: expected `{}` != observed `{}`",
            normalize_sha256(&expected.chat_template),
            normalize_sha256(j1_tmpl)
        ));
    }
    check_sha(
        "tokenizer_sha256",
        &expected.tokenizer_sha256,
        &observed.tokenizer_sha256,
        &mut mismatches,
    );
    if let Some(ref j1_tok) = j1_obs.tokenizer_sha256 {
        check_sha(
            "j1.tokenizer_sha256",
            &expected.tokenizer_sha256,
            j1_tok,
            &mut mismatches,
        );
    }
    check_sha(
        "semantic_digest",
        &expected.semantic_digest,
        &observed.semantic_digest,
        &mut mismatches,
    );
    check_sha(
        "plan_digest",
        &expected.plan_digest,
        &observed.plan_digest,
        &mut mismatches,
    );
    check_sha(
        "weight_digest",
        &expected.weight_digest,
        &observed.weight_digest,
        &mut mismatches,
    );
    if let Some(ref j1_base) = j1_obs.base_sha256 {
        check_sha("j1.base_sha256", &expected.weight_digest, j1_base, &mut mismatches);
    }
    if expected.actual_backend.trim().is_empty()
        || !expected
            .actual_backend
            .trim()
            .eq_ignore_ascii_case(observed.actual_backend.trim())
    {
        mismatches.push(format!(
            "actual_backend: expected `{}` != observed `{}`",
            expected.actual_backend.trim(),
            observed.actual_backend.trim()
        ));
    }
    if let Some(ref j1_backend) = j1_obs.backend
        && !expected.actual_backend.trim().eq_ignore_ascii_case(j1_backend.trim())
    {
        mismatches.push(format!(
            "j1.backend: expected `{}` != observed `{}`",
            expected.actual_backend.trim(),
            j1_backend.trim()
        ));
    }
    check_eq(
        "snapshot_id",
        &expected.snapshot_id,
        &observed.snapshot_id,
        &mut mismatches,
    );
    if expected.generation != observed.generation {
        mismatches.push(format!(
            "generation: expected {} != observed {}",
            expected.generation, observed.generation
        ));
    }

    // Optional Phase-1 extended identity checks (fail closed whenever an expected digest/codec is set).
    let check_opt_sha =
        |field: &str, exp: Option<&str>, obs: Option<&str>, j1_val: Option<&str>, out: &mut Vec<String>| {
            let Some(exp_raw) = exp.map(str::trim).filter(|v| !v.is_empty()) else {
                return;
            };
            let e = normalize_sha256(exp_raw);
            if e.len() != 64 || !e.bytes().all(|b| b.is_ascii_hexdigit()) {
                out.push(format!("{field}: invalid 64-char sha256 digest `{e}`"));
                return;
            }
            match obs.map(str::trim).filter(|v| !v.is_empty()) {
                Some(o_raw) if normalize_sha256(o_raw) == e => {}
                Some(o_raw) => out.push(format!(
                    "{field}: expected `{e}` != observed `{}`",
                    normalize_sha256(o_raw)
                )),
                None => out.push(format!("{field}: expected `{e}` != observed `<missing>`")),
            }
            match j1_val.map(str::trim).filter(|v| !v.is_empty()) {
                Some(j_raw) if normalize_sha256(j_raw) == e => {}
                Some(j_raw) => out.push(format!(
                    "j1.{field}: expected `{e}` != observed `{}`",
                    normalize_sha256(j_raw)
                )),
                None => out.push(format!("j1.{field}: expected `{e}` != observed `<missing>`")),
            }
        };
    check_opt_sha(
        "compose_graph_sha256",
        expected.compose_graph_sha256.as_deref(),
        observed.compose_graph_sha256.as_deref(),
        j1_obs.compose_graph_sha256.as_deref(),
        &mut mismatches,
    );
    check_opt_sha(
        "jev_head_sha256",
        expected.jev_head_sha256.as_deref(),
        observed.jev_head_sha256.as_deref(),
        j1_obs.jev_head_sha256.as_deref(),
        &mut mismatches,
    );
    check_opt_sha(
        "abliteration_patch_sha256",
        expected.abliteration_patch_sha256.as_deref(),
        observed.abliteration_patch_sha256.as_deref(),
        j1_obs.abliteration_patch_sha256.as_deref(),
        &mut mismatches,
    );
    if let Some(exp_codec) = expected.quant_codec.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        match observed.quant_codec.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(o_codec) if o_codec.eq_ignore_ascii_case(exp_codec) => {}
            Some(o_codec) => mismatches.push(format!("quant_codec: expected `{exp_codec}` != observed `{o_codec}`")),
            None => mismatches.push(format!("quant_codec: expected `{exp_codec}` != observed `<missing>`")),
        }
        match j1_obs.quant_codec.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(j_codec) if j_codec.eq_ignore_ascii_case(exp_codec) => {}
            Some(j_codec) => mismatches.push(format!(
                "j1.quant_codec: expected `{exp_codec}` != observed `{j_codec}`"
            )),
            None => mismatches.push(format!(
                "j1.quant_codec: expected `{exp_codec}` != observed `<missing>`"
            )),
        }
    }

    if !mismatches.is_empty() {
        anyhow::bail!("BINDING_MISMATCH: {}", mismatches.join("; "));
    }

    Ok(TensvodeBindingReceipt {
        j1_run_id: j1_receipt.run_id.clone(),
        endpoint: j1_receipt.endpoint.clone(),
        model: observed.model.clone(),
        adapter: observed.adapter.clone(),
        chat_template: observed.chat_template.clone(),
        tokenizer_sha256: normalize_sha256(&observed.tokenizer_sha256),
        semantic_digest: normalize_sha256(&observed.semantic_digest),
        plan_digest: normalize_sha256(&observed.plan_digest),
        weight_digest: normalize_sha256(&observed.weight_digest),
        actual_backend: observed.actual_backend.clone(),
        snapshot_id: observed.snapshot_id.clone(),
        generation: observed.generation,
        compose_graph_sha256: observed
            .compose_graph_sha256
            .as_deref()
            .map(normalize_sha256)
            .or_else(|| j1_obs.compose_graph_sha256.as_deref().map(normalize_sha256)),
        jev_head_sha256: observed
            .jev_head_sha256
            .as_deref()
            .map(normalize_sha256)
            .or_else(|| j1_obs.jev_head_sha256.as_deref().map(normalize_sha256)),
        quant_codec: observed.quant_codec.clone().or_else(|| j1_obs.quant_codec.clone()),
        abliteration_patch_sha256: observed
            .abliteration_patch_sha256
            .as_deref()
            .map(normalize_sha256)
            .or_else(|| j1_obs.abliteration_patch_sha256.as_deref().map(normalize_sha256)),
        verified_at: chrono::Utc::now().to_rfc3339(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockTvState {
        health_payload: Option<Value>,
        models_payload: Value,
        semantic_reply: String,
        emit_tool_call: bool,
        chat_model_override: Option<String>,
    }

    async fn spawn_mock_tv(state: MockTvState) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind ephemeral mock Tensvode listener");
        let port = listener.local_addr().expect("test: read local addr").port();
        let shared = Arc::new(state);
        let app =
            Router::new()
                .route(
                    "/health",
                    get(|State(st): State<Arc<MockTvState>>| async move {
                        st.health_payload.as_ref().map_or_else(
                            || (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))),
                            |payload| (StatusCode::OK, Json(payload.clone())),
                        )
                    }),
                )
                .route(
                    "/v1/models",
                    get(|State(st): State<Arc<MockTvState>>| async move {
                        (StatusCode::OK, Json(st.models_payload.clone()))
                    }),
                )
                .route(
                    "/v1/chat/completions",
                    post(
                        |State(st): State<Arc<MockTvState>>, Json(req): Json<Value>| async move {
                            let model = st
                                .chat_model_override
                                .clone()
                                .or_else(|| req.get("model").and_then(Value::as_str).map(ToOwned::to_owned))
                                .unwrap_or_else(|| "unknown".to_string());
                            let has_tools = req
                                .get("tools")
                                .and_then(Value::as_array)
                                .is_some_and(|tools| !tools.is_empty());
                            if has_tools && st.emit_tool_call {
                                return (
                                    StatusCode::OK,
                                    Json(json!({
                                        "id": "chatcmpl-j1-tool",
                                        "object": "chat.completion",
                                        "model": model,
                                        "choices": [
                                            {
                                                "index": 0,
                                                "message": {
                                                    "role": "assistant",
                                                    "content": null,
                                                    "tool_calls": [
                                                        {
                                                            "id": "call_j1_1",
                                                            "type": "function",
                                                            "function": {
                                                                "name": TOOL_CALL_PROBE_NAME,
                                                                "arguments": "{\"key\":\"j1_probe\"}"
                                                            }
                                                        }
                                                    ]
                                                },
                                                "finish_reason": "tool_calls"
                                            }
                                        ]
                                    })),
                                );
                            }
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "id": "chatcmpl-j1-text",
                                    "object": "chat.completion",
                                    "model": model,
                                    "choices": [
                                        {
                                            "index": 0,
                                            "message": {
                                                "role": "assistant",
                                                "content": st.semantic_reply
                                            },
                                            "finish_reason": "stop"
                                        }
                                    ]
                                })),
                            )
                        },
                    ),
                )
                .with_state(shared);

        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (port, handle)
    }

    fn healthy_mock_state(model_id: &str, base_sha: &str, adapter_sha: Option<&str>) -> MockTvState {
        MockTvState {
            health_payload: Some(json!({
                "status": "ok",
                "model": model_id,
                "backend": "metal",
                "base_sha256": base_sha,
                "adapter_sha256": adapter_sha,
                "tokenizer_sha256": "tok_sha_111",
                "template_sha256": "tpl_sha_222",
                "quantization": "Q4_K_M",
                "context_length": 32768,
                "is_demo_model": false
            })),
            models_payload: json!({
                "object": "list",
                "data": [
                    {
                        "id": model_id,
                        "object": "model",
                        "owned_by": "tensvode",
                        "backend": "metal",
                        "base_sha256": base_sha,
                        "adapter_sha256": adapter_sha,
                        "tokenizer_sha256": "tok_sha_111",
                        "template_sha256": "tpl_sha_222",
                        "quantization": "Q4_K_M",
                        "context_length": 32768,
                        "is_demo_model": false
                    }
                ]
            }),
            semantic_reply: "42".to_string(),
            emit_tool_call: true,
            chat_model_override: None,
        }
    }

    fn test_http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("test: build reqwest client")
    }

    #[test]
    fn endpoint_override_priority_and_v1_normalization() {
        assert_eq!(
            resolve_tensvode_base_url_with_env(None, None, None),
            "http://127.0.0.1:18080/v1"
        );
        assert_eq!(
            resolve_tensvode_base_url_with_env(None, None, Some("http://127.0.0.1:8080")),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            resolve_tensvode_base_url_with_env(None, Some("http://127.0.0.1:8080/"), Some("http://127.0.0.1:19999/v1")),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            resolve_tensvode_base_url_with_env(
                Some("http://127.0.0.1:18080"),
                Some("http://127.0.0.1:8080/v1"),
                Some("http://127.0.0.1:9999/v1")
            ),
            "http://127.0.0.1:18080/v1"
        );
        assert_eq!(
            normalize_tensvode_base_url("http://127.0.0.1:8080/v1/"),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            normalize_tensvode_base_url("http://127.0.0.1:8080/v1/chat/completions"),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            tensvode_health_url("http://127.0.0.1:8080/v1").as_deref(),
            Some("http://127.0.0.1:8080/health")
        );
        assert_eq!(
            tensvode_models_url("http://127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080/v1/models")
        );
        assert_eq!(
            tensvode_chat_completions_url("http://127.0.0.1:18080").as_deref(),
            Some("http://127.0.0.1:18080/v1/chat/completions")
        );
    }

    #[tokio::test]
    async fn two_distinct_explicit_ports_route_and_normalize_v1_cleanly() {
        let mut state_a = healthy_mock_state("model-port-a", "sha_a", None);
        state_a.semantic_reply = "42 from port A".to_string();
        let mut state_b = healthy_mock_state("model-port-b", "sha_b", None);
        state_b.semantic_reply = "42 from port B".to_string();

        let (port_a, handle_a) = spawn_mock_tv(state_a).await;
        let (port_b, handle_b) = spawn_mock_tv(state_b).await;

        // Port A omits `/v1` (simulating `http://127.0.0.1:8080`), Port B includes `/v1` (`:18080/v1`).
        let endpoint_a = format!("http://127.0.0.1:{port_a}");
        let endpoint_b = format!("http://127.0.0.1:{port_b}/v1");

        let provider_a = crate::providers::create_provider_with_url("tensvode", None, Some(&endpoint_a))
            .expect("test: build tensvode provider on port A");
        let provider_b = crate::providers::create_provider_with_url("tv", None, Some(&endpoint_b))
            .expect("test: build tv alias provider on port B");

        let reply_a = provider_a
            .simple_chat("hi", "model-port-a", 0.0)
            .await
            .expect("test: chat against port A");
        let reply_b = provider_b
            .simple_chat("hi", "model-port-b", 0.0)
            .await
            .expect("test: chat against port B");
        assert!(reply_a.contains("port A"), "unexpected reply A: {reply_a}");
        assert!(reply_b.contains("port B"), "unexpected reply B: {reply_b}");

        let client = test_http_client();
        let receipt_a = probe_tensvode_j1(
            &client,
            &TensvodeExpectedIdentity {
                run_id: "run-port-a".to_string(),
                endpoint: endpoint_a,
                expected_model_id: "model-port-a".to_string(),
                expected_base_sha256: Some("sha_a".to_string()),
                expected_adapter_sha256: None,
                expected_tokenizer_sha256: None,
                expected_template_sha256: None,
                allow_demo_model: false,
                require_tool_call_probe: true,
                require_semantic_probe: true,
                ..Default::default()
            },
            TensvodeProbeKind::FormalEval,
        )
        .await;
        let receipt_b = probe_tensvode_j1(
            &client,
            &TensvodeExpectedIdentity {
                run_id: "run-port-b".to_string(),
                endpoint: endpoint_b,
                expected_model_id: "model-port-b".to_string(),
                expected_base_sha256: Some("sha_b".to_string()),
                expected_adapter_sha256: None,
                expected_tokenizer_sha256: None,
                expected_template_sha256: None,
                allow_demo_model: false,
                require_tool_call_probe: true,
                require_semantic_probe: true,
                ..Default::default()
            },
            TensvodeProbeKind::FormalEval,
        )
        .await;

        assert!(receipt_a.formal_scoring_allowed, "receipt A failed: {receipt_a:?}");
        assert_eq!(receipt_a.endpoint, format!("http://127.0.0.1:{port_a}/v1"));
        assert!(receipt_b.formal_scoring_allowed, "receipt B failed: {receipt_b:?}");
        assert_eq!(receipt_b.endpoint, format!("http://127.0.0.1:{port_b}/v1"));

        handle_a.abort();
        handle_b.abort();
    }

    #[tokio::test]
    async fn unreachable_port_blocks_formal_scoring_with_actionable_reason() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: reserve unused port");
        let closed_port = listener.local_addr().expect("test: local addr").port();
        drop(listener);

        let client = test_http_client();
        let receipt = probe_tensvode_j1(
            &client,
            &TensvodeExpectedIdentity {
                run_id: "run-closed-port".to_string(),
                endpoint: format!("http://127.0.0.1:{closed_port}/v1"),
                expected_model_id: "qwen2.5-7b-instruct".to_string(),
                expected_base_sha256: None,
                expected_adapter_sha256: None,
                expected_tokenizer_sha256: None,
                expected_template_sha256: None,
                allow_demo_model: false,
                require_tool_call_probe: true,
                require_semantic_probe: true,
                ..Default::default()
            },
            TensvodeProbeKind::FormalEval,
        )
        .await;

        assert!(!receipt.model_discovery_ok);
        assert!(!receipt.formal_scoring_allowed);
        assert!(receipt.observed.is_none());
        assert!(
            receipt
                .failure_reasons
                .iter()
                .any(|reason| reason.starts_with("endpoint_unreachable:")),
            "expected endpoint_unreachable reason, got {:?}",
            receipt.failure_reasons
        );
    }

    #[tokio::test]
    async fn tier0_and_demo_models_block_formal_scoring_even_on_http_200() {
        let tier0_state = MockTvState {
            health_payload: Some(json!({
                "status": "ok",
                "model": "tensvode-tier0",
                "backend": "tier0"
            })),
            models_payload: json!({
                "object": "list",
                "data": [
                    {
                        "id": "tensvode-tier0",
                        "object": "model",
                        "owned_by": "tensvode"
                    }
                ]
            }),
            semantic_reply: "42".to_string(),
            emit_tool_call: true,
            chat_model_override: None,
        };
        let (port, handle) = spawn_mock_tv(tier0_state).await;
        let client = test_http_client();

        // Even if caller mistakenly passes allow_demo_model=true and matches model_id, FormalEval MUST reject Tier0.
        let receipt = probe_tensvode_j1(
            &client,
            &TensvodeExpectedIdentity {
                run_id: "run-tier0".to_string(),
                endpoint: format!("http://127.0.0.1:{port}"),
                expected_model_id: "tensvode-tier0".to_string(),
                expected_base_sha256: None,
                expected_adapter_sha256: None,
                expected_tokenizer_sha256: None,
                expected_template_sha256: None,
                allow_demo_model: true,
                require_tool_call_probe: true,
                require_semantic_probe: true,
                ..Default::default()
            },
            TensvodeProbeKind::FormalEval,
        )
        .await;

        assert!(receipt.model_discovery_ok);
        assert!(!receipt.formal_scoring_allowed);
        assert!(
            receipt
                .observed
                .as_ref()
                .is_some_and(|obs| obs.is_demo_model && obs.backend.as_deref() == Some("tier0")),
            "expected tier0 demo identity, got {:?}",
            receipt.observed
        );
        assert!(
            receipt
                .failure_reasons
                .iter()
                .any(|reason| reason == "demo_or_tier0_model_rejected"),
            "expected demo_or_tier0_model_rejected, got {:?}",
            receipt.failure_reasons
        );

        handle.abort();
    }

    #[tokio::test]
    async fn swapped_weights_under_same_model_name_block_formal_scoring() {
        let state = healthy_mock_state(
            "qwen2.5-7b-instruct",
            "actual_base_sha_9999",
            Some("actual_adapter_sha_8888"),
        );
        let (port, handle) = spawn_mock_tv(state).await;
        let client = test_http_client();

        let receipt = probe_tensvode_j1(
            &client,
            &TensvodeExpectedIdentity {
                run_id: "run-swapped-sha".to_string(),
                endpoint: format!("http://127.0.0.1:{port}/v1"),
                expected_model_id: "qwen2.5-7b-instruct".to_string(),
                expected_base_sha256: Some("expected_base_sha_0000".to_string()),
                expected_adapter_sha256: Some("expected_adapter_sha_0000".to_string()),
                expected_tokenizer_sha256: Some("tok_sha_111".to_string()),
                expected_template_sha256: Some("tpl_sha_222".to_string()),
                allow_demo_model: false,
                require_tool_call_probe: true,
                require_semantic_probe: true,
                ..Default::default()
            },
            TensvodeProbeKind::FormalEval,
        )
        .await;

        assert!(receipt.model_discovery_ok);
        assert!(!receipt.formal_scoring_allowed);
        assert!(
            receipt
                .failure_reasons
                .iter()
                .any(|reason| reason.starts_with("base_sha256_mismatch:")),
            "expected base_sha256_mismatch, got {:?}",
            receipt.failure_reasons
        );
        assert!(
            receipt
                .failure_reasons
                .iter()
                .any(|reason| reason.starts_with("adapter_sha256_mismatch:")),
            "expected adapter_sha256_mismatch, got {:?}",
            receipt.failure_reasons
        );

        handle.abort();
    }

    #[tokio::test]
    async fn valid_model_admits_formal_eval_while_liveness_always_forbids_scoring() {
        let state = healthy_mock_state("qwen2.5-7b-instruct", "base_sha_abc123", Some("adapter_sha_def456"));
        let (port, handle) = spawn_mock_tv(state).await;
        let client = test_http_client();
        let expected = TensvodeExpectedIdentity {
            run_id: "run-valid-j1".to_string(),
            endpoint: format!("http://127.0.0.1:{port}/v1"),
            expected_model_id: "qwen2.5-7b-instruct".to_string(),
            expected_base_sha256: Some("sha256:BASE_SHA_ABC123".to_string()),
            expected_adapter_sha256: Some("adapter_sha_def456".to_string()),
            expected_tokenizer_sha256: Some("tok_sha_111".to_string()),
            expected_template_sha256: Some("tpl_sha_222".to_string()),
            allow_demo_model: false,
            require_tool_call_probe: true,
            require_semantic_probe: true,
            ..Default::default()
        };

        let formal = probe_tensvode_j1(&client, &expected, TensvodeProbeKind::FormalEval).await;
        assert_eq!(formal.probe_kind, TensvodeProbeKind::FormalEval);
        assert!(formal.model_discovery_ok);
        assert_eq!(formal.semantic_probe_ok, Some(true));
        assert_eq!(formal.tool_call_probe_ok, Some(true));
        assert!(formal.formal_scoring_allowed, "formal eval failed: {formal:?}");
        assert_eq!(formal.failure_reasons, Vec::<String>::new());

        let liveness = probe_tensvode_j1(&client, &expected, TensvodeProbeKind::Liveness).await;
        assert_eq!(liveness.probe_kind, TensvodeProbeKind::Liveness);
        assert!(liveness.model_discovery_ok);
        assert_eq!(liveness.semantic_probe_ok, None);
        assert_eq!(liveness.tool_call_probe_ok, None);
        assert!(
            !liveness.formal_scoring_allowed,
            "liveness must never allow formal scoring"
        );
        assert_eq!(liveness.failure_reasons, Vec::<String>::new());

        handle.abort();
    }

    #[tokio::test]
    async fn failed_semantic_and_tool_probes_block_formal_scoring() {
        let mut state = healthy_mock_state("qwen2.5-7b-instruct", "base_sha_ok", None);
        state.semantic_reply = "I am not sure".to_string();
        state.emit_tool_call = false;
        let (port, handle) = spawn_mock_tv(state).await;
        let client = test_http_client();

        let receipt = probe_tensvode_j1(
            &client,
            &TensvodeExpectedIdentity {
                run_id: "run-bad-probes".to_string(),
                endpoint: format!("http://127.0.0.1:{port}"),
                expected_model_id: "qwen2.5-7b-instruct".to_string(),
                expected_base_sha256: Some("base_sha_ok".to_string()),
                expected_adapter_sha256: None,
                expected_tokenizer_sha256: None,
                expected_template_sha256: None,
                allow_demo_model: false,
                require_tool_call_probe: true,
                require_semantic_probe: true,
                ..Default::default()
            },
            TensvodeProbeKind::FormalEval,
        )
        .await;

        assert!(receipt.model_discovery_ok);
        assert_eq!(receipt.semantic_probe_ok, Some(false));
        assert_eq!(receipt.tool_call_probe_ok, Some(false));
        assert!(!receipt.formal_scoring_allowed);
        assert!(
            receipt
                .failure_reasons
                .iter()
                .any(|reason| reason.starts_with("semantic_probe_failed:"))
        );
        assert!(
            receipt
                .failure_reasons
                .iter()
                .any(|reason| reason.starts_with("tool_call_probe_failed:"))
        );

        handle.abort();
    }

    #[tokio::test]
    async fn model_id_mismatch_blocks_formal_scoring() {
        let state = healthy_mock_state("other-model-3b", "base_sha_ok", None);
        let (port, handle) = spawn_mock_tv(state).await;
        let client = test_http_client();

        let receipt = probe_tensvode_j1(
            &client,
            &TensvodeExpectedIdentity {
                run_id: "run-wrong-model".to_string(),
                endpoint: format!("http://127.0.0.1:{port}/v1"),
                expected_model_id: "qwen2.5-7b-instruct".to_string(),
                expected_base_sha256: None,
                expected_adapter_sha256: None,
                expected_tokenizer_sha256: None,
                expected_template_sha256: None,
                allow_demo_model: false,
                require_tool_call_probe: false,
                require_semantic_probe: false,
                ..Default::default()
            },
            TensvodeProbeKind::FormalEval,
        )
        .await;

        assert!(receipt.model_discovery_ok);
        assert!(!receipt.formal_scoring_allowed);
        assert!(
            receipt
                .failure_reasons
                .iter()
                .any(|reason| reason.starts_with("model_id_mismatch:"))
        );

        handle.abort();
    }
}
