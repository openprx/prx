//! AWS credential discovery and Signature Version 4 (SigV4) request signing.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub(super) const RUNTIME_HOST_PREFIX: &str = "bedrock-runtime";
pub(super) const SIGV4_SERVICE_NAME: &str = "bedrock";
pub(super) const FALLBACK_AWS_REGION: &str = "us-east-1";

/// AWS access-key credentials and target region used to sign Bedrock requests.
#[derive(Clone, Debug)]
pub(super) struct AwsCredentials {
    pub(super) access_key_id: String,
    pub(super) secret_access_key: String,
    pub(super) session_token: Option<String>,
    pub(super) region: String,
}

impl AwsCredentials {
    /// Discover AWS credentials from environment variables first, falling back
    /// to `~/.aws/credentials` and `~/.aws/config` `[default]` sections.
    pub(super) fn resolve() -> Option<Self> {
        Self::load_from_environment().or_else(Self::load_from_shared_files)
    }

    fn load_from_environment() -> Option<Self> {
        let access_key_id = non_blank_env("AWS_ACCESS_KEY_ID")?;
        let secret_access_key = non_blank_env("AWS_SECRET_ACCESS_KEY")?;
        let session_token = non_blank_env("AWS_SESSION_TOKEN");
        let region = non_blank_env("AWS_REGION")
            .or_else(|| non_blank_env("AWS_DEFAULT_REGION"))
            .unwrap_or_else(|| FALLBACK_AWS_REGION.to_string());

        Some(Self {
            access_key_id,
            secret_access_key,
            session_token,
            region,
        })
    }

    fn load_from_shared_files() -> Option<Self> {
        let aws_dir = crate::config::user_home_dir()?.join(".aws");
        let raw_creds = std::fs::read_to_string(aws_dir.join("credentials")).ok()?;
        let (access_key_id, secret_access_key, session_token) = Self::parse_aws_credentials_file(&raw_creds)?;

        let region = std::fs::read_to_string(aws_dir.join("config"))
            .ok()
            .and_then(|raw_cfg| Self::parse_aws_config_region(&raw_cfg))
            .unwrap_or_else(|| FALLBACK_AWS_REGION.to_string());

        Some(Self {
            access_key_id,
            secret_access_key,
            session_token,
            region,
        })
    }

    /// Extract `(access_key_id, secret_access_key, session_token)` from the `[default]` INI section.
    pub(super) fn parse_aws_credentials_file(raw: &str) -> Option<(String, String, Option<String>)> {
        let mut active_default = false;
        let mut key_id: Option<String> = None;
        let mut secret: Option<String> = None;
        let mut token: Option<String> = None;

        for raw_line in raw.lines() {
            let line = raw_line.trim();
            if line.starts_with('[') {
                active_default = line == "[default]";
                continue;
            }
            if !active_default {
                continue;
            }
            let Some((lhs, rhs)) = line.split_once('=') else {
                continue;
            };
            let val = rhs.trim();
            if val.is_empty() {
                continue;
            }
            match lhs.trim() {
                "aws_access_key_id" => key_id = Some(val.to_string()),
                "aws_secret_access_key" => secret = Some(val.to_string()),
                "aws_session_token" => token = Some(val.to_string()),
                _ => {}
            }
        }

        Some((key_id?, secret?, token))
    }

    /// Extract `region` from `[default]` or `[profile default]` in `~/.aws/config`.
    pub(super) fn parse_aws_config_region(raw: &str) -> Option<String> {
        let mut active_default = false;
        for raw_line in raw.lines() {
            let line = raw_line.trim();
            if line.starts_with('[') {
                active_default = matches!(line, "[default]" | "[profile default]");
                continue;
            }
            if !active_default {
                continue;
            }
            if let Some((lhs, rhs)) = line.split_once('=')
                && lhs.trim() == "region"
            {
                let region_val = rhs.trim();
                if !region_val.is_empty() {
                    return Some(region_val.to_string());
                }
            }
        }
        None
    }

    pub(super) fn host(&self) -> String {
        format!("{RUNTIME_HOST_PREFIX}.{}.amazonaws.com", self.region)
    }
}

fn non_blank_env(var_name: &str) -> Option<String> {
    std::env::var(var_name).ok().filter(|val| !val.trim().is_empty())
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    hex::encode(digest.finalize())
}

pub(super) fn hmac_sha256(secret_key: &[u8], message: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret_key).map_err(|err| anyhow::anyhow!("SigV4 HMAC key error: {err}"))?;
    mac.update(message);
    Ok(mac.finalize().into_bytes().to_vec())
}

pub(super) fn derive_signing_key(secret: &str, yyyymmdd: &str, region: &str, service: &str) -> anyhow::Result<Vec<u8>> {
    let seed = format!("AWS4{secret}");
    let date_key = hmac_sha256(seed.as_bytes(), yyyymmdd.as_bytes())?;
    let region_key = hmac_sha256(&date_key, region.as_bytes())?;
    let service_key = hmac_sha256(&region_key, service.as_bytes())?;
    hmac_sha256(&service_key, b"aws4_request")
}

/// Construct an `AWS4-HMAC-SHA256` `Authorization` header.
///
/// Callers must pass `sorted_headers` pre-ordered by lowercase header name.
pub(super) fn build_authorization_header(
    creds: &AwsCredentials,
    http_method: &str,
    canonical_path: &str,
    canonical_query: &str,
    sorted_headers: &[(String, String)],
    body_bytes: &[u8],
    signed_at: &chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<String> {
    let short_date = signed_at.format("%Y%m%d").to_string();
    let iso_timestamp = signed_at.format("%Y%m%dT%H%M%SZ").to_string();

    let mut header_block = String::new();
    let mut header_names = Vec::with_capacity(sorted_headers.len());
    for (name, val) in sorted_headers {
        header_block.push_str(name);
        header_block.push(':');
        header_block.push_str(val);
        header_block.push('\n');
        header_names.push(name.as_str());
    }
    let signed_headers_list = header_names.join(";");
    let body_digest = sha256_hex(body_bytes);

    let canonical_req = format!(
        "{http_method}\n{canonical_path}\n{canonical_query}\n{header_block}\n{signed_headers_list}\n{body_digest}"
    );
    let scope = format!("{short_date}/{}/{SIGV4_SERVICE_NAME}/aws4_request", creds.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{iso_timestamp}\n{scope}\n{}",
        sha256_hex(canonical_req.as_bytes())
    );

    let derived_key = derive_signing_key(&creds.secret_access_key, &short_date, &creds.region, SIGV4_SERVICE_NAME)?;
    let sig_hex = hex::encode(hmac_sha256(&derived_key, string_to_sign.as_bytes())?);

    Ok(format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers_list}, Signature={sig_hex}",
        creds.access_key_id
    ))
}
