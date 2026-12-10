//! Google Gemini Generative Language API adapter and URL-redacting query builders.

mod client;
mod stream;
mod wire;

pub use self::wire::GeminiProvider;

use self::wire::GeminiAuth;

#[cfg(test)] // unit test re-exports
use {
    self::stream::{STREAM_DECODER_LABEL, drain_gemini_chunk, parse_gemini_sse_record},
    self::wire::{Content, GenerateContentRequest, GenerateContentResponse, GenerationConfig, RequestPart},
    crate::providers::traits::{ChatMessage, Provider, StreamChunk, StreamError, ToolCallChunkStatus, ToolsPayload},
    crate::providers::utf8_stream::SseTextDecoder,
    crate::tools::ToolSpec,
};

const GEMINI_PUBLIC_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";

fn qualify_gemini_model_path(model_id: &str) -> String {
    if model_id.starts_with("models/") {
        model_id.to_string()
    } else {
        format!("models/{model_id}")
    }
}

fn build_generate_content_url(model_id: &str, auth: &GeminiAuth) -> anyhow::Result<String> {
    if auth.is_retired_cli_oauth() {
        anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
    }
    let path_model = qualify_gemini_model_path(model_id);
    let base_url = format!("{GEMINI_PUBLIC_BASE}/{path_model}:generateContent");
    if auth.uses_query_key() {
        Ok(format!("{base_url}?key={}", auth.credential()))
    } else {
        Ok(base_url)
    }
}

fn build_stream_url(model_id: &str, auth: &GeminiAuth) -> anyhow::Result<String> {
    if auth.is_retired_cli_oauth() {
        anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
    }
    let path_model = qualify_gemini_model_path(model_id);
    let base = format!("{GEMINI_PUBLIC_BASE}/{path_model}:streamGenerateContent");
    if auth.uses_query_key() {
        Ok(format!("{base}?alt=sse&key={}", auth.credential()))
    } else {
        Ok(format!("{base}?alt=sse"))
    }
}

async fn warmup(http: &reqwest::Client, maybe_auth: Option<&GeminiAuth>) -> anyhow::Result<()> {
    let Some(auth) = maybe_auth else {
        return Ok(());
    };
    if auth.is_retired_cli_oauth() {
        anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
    }
    let probe_url = if auth.uses_query_key() {
        let with_query = format!(
            "https://generativelanguage.googleapis.com/v1beta/models?key={}", // secret_urls inventory builder
            auth.credential()                                                 // stripped via without_url below
        );
        with_query
    } else {
        format!("{GEMINI_PUBLIC_BASE}/models")
    };

    let checked = http.get(&probe_url).send().await.map_err(reqwest::Error::without_url)?;
    checked.error_for_status().map_err(reqwest::Error::without_url)?;
    Ok(())
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)] // unit test suite
mod tests;
