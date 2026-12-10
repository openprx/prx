//! JWT claim inspection for OpenAI OAuth access and ID tokens.

use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde_json::Value;

const ACCOUNT_CLAIM_KEYS: &[&str] = &[
    "account_id",
    "accountId",
    "acct",
    "sub",
    "https://api.openai.com/account_id",
];
const NESTED_AUTH_NAMESPACE: &str = "https://api.openai.com/auth";
const NESTED_ACCOUNT_KEY: &str = "chatgpt_account_id";

/// Extract an OpenAI account identifier from a JWT payload without verifying signatures.
pub fn extract_account_id_from_jwt(jwt: &str) -> Option<String> {
    let payload = parse_unverified_jwt_payload(jwt)?;

    for &claim in ACCOUNT_CLAIM_KEYS {
        if let Some(found) = non_blank_str(payload.get(claim)) {
            return Some(found.to_owned());
        }
    }

    payload
        .get(NESTED_AUTH_NAMESPACE)
        .and_then(|ns| non_blank_str(ns.get(NESTED_ACCOUNT_KEY)))
        .map(str::to_owned)
}

/// Resolve the account identifier from `access_token`, falling back to `id_token`.
pub fn extract_account_id(access_token: &str, id_token: Option<&str>) -> Option<String> {
    extract_account_id_from_jwt(access_token).or_else(|| id_token.and_then(extract_account_id_from_jwt))
}

/// Read the UTC expiration timestamp (`exp` claim) from a JWT payload.
pub fn extract_expiry_from_jwt(jwt: &str) -> Option<DateTime<Utc>> {
    let payload = parse_unverified_jwt_payload(jwt)?;
    let epoch_secs = payload.get("exp")?.as_i64()?;
    DateTime::<Utc>::from_timestamp(epoch_secs, 0)
}

fn non_blank_str(slot: Option<&Value>) -> Option<&str> {
    let text = slot?.as_str()?;
    (!text.trim().is_empty()).then_some(text)
}

fn parse_unverified_jwt_payload(jwt: &str) -> Option<Value> {
    let encoded_claims = jwt.split('.').nth(1)?;
    let raw_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded_claims)
        .ok()?;
    serde_json::from_slice(&raw_bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_test_jwt(claims_json: &str) -> String {
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        format!("{}.{}.sig", engine.encode("{}"), engine.encode(claims_json))
    }

    #[test]
    fn direct_account_id_claim_is_extracted() {
        let jwt = encode_test_jwt(r#"{"account_id":"acct_123"}"#);
        assert_eq!(
            extract_account_id_from_jwt(&jwt).as_deref(),
            Some("acct_123"),
            "top-level account_id claim must be returned"
        );
    }

    #[test]
    fn nested_chatgpt_claim_and_id_token_fallback_are_supported() {
        let nested = encode_test_jwt(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct_nested"}}"#);
        assert_eq!(
            extract_account_id_from_jwt(&nested).as_deref(),
            Some("acct_nested"),
            "nested chatgpt_account_id claim must be extracted"
        );

        let empty_access = encode_test_jwt("{}");
        let fallback_id = encode_test_jwt(r#"{"account_id":"acct_from_id"}"#);
        assert_eq!(
            extract_account_id(&empty_access, Some(&fallback_id)).as_deref(),
            Some("acct_from_id"),
            "id_token must supply account_id when access_token lacks one"
        );
    }

    #[test]
    fn exp_claim_converts_to_utc_timestamp() {
        let jwt = encode_test_jwt(r#"{"exp":1900000000}"#);
        assert_eq!(
            extract_expiry_from_jwt(&jwt).map(|dt| dt.timestamp()),
            Some(1_900_000_000),
            "exp integer must decode to matching Unix timestamp"
        );
    }
}
