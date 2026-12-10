//! Integration tests for gateway WhatsApp `sha256=` HMAC webhook authentication.

use anyhow::ensure;
use hmac::{Hmac, Mac};
use openprx::gateway::verify_whatsapp_signature;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

fn sign_webhook_frame(shared_key: &str, payload: &[u8]) -> anyhow::Result<String> {
    let mut engine = HmacSha256::new_from_slice(shared_key.as_bytes())
        .map_err(|err| anyhow::anyhow!("HMAC key initialization failed: {err}"))?;
    engine.update(payload);
    let digest = engine.finalize().into_bytes();
    Ok(format!("sha256={}", hex::encode(digest)))
}

#[core::prelude::v1::test]
fn authentic_hmac_header_passes_verification() -> anyhow::Result<()> {
    let key = "prx_wh_signing_secret_alpha";
    let body = br#"{"object":"whatsapp_business_account","entry":[]}"#;
    let header = sign_webhook_frame(key, body)?;

    ensure!(
        verify_whatsapp_signature(key, body, &header),
        "authentic sha256=<hex> HMAC header must verify cleanly"
    );
    Ok(())
}

#[core::prelude::v1::test]
fn malformed_or_missing_signature_headers_are_rejected() -> anyhow::Result<()> {
    let key = "prx_wh_signing_secret_alpha";
    let body = br#"{"event":"ping"}"#;

    let malformed_headers = [
        "",
        "sha256=",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "sha1=0123456789abcdef0123456789abcdef01234567",
        "sha256=zzzz_non_hex_characters_zzzz",
        "sha256=deadbeef",
    ];

    for bad_header in malformed_headers {
        ensure!(
            !verify_whatsapp_signature(key, body, bad_header),
            "malformed or wrong-length signature header '{bad_header}' must be rejected"
        );
    }
    Ok(())
}

#[core::prelude::v1::test]
fn payload_mutation_invalidates_previously_computed_mac() -> anyhow::Result<()> {
    let key = "prx_wh_signing_secret_beta";
    let original = br#"{"amount":100,"currency":"USD"}"#;
    let altered = br#"{"amount":900,"currency":"USD"}"#;
    let original_mac = sign_webhook_frame(key, original)?;

    ensure!(
        !verify_whatsapp_signature(key, altered, &original_mac),
        "mutated webhook body must fail constant-time MAC check"
    );
    Ok(())
}

#[core::prelude::v1::test]
fn distinct_app_secrets_produce_mutually_incompatible_signatures() -> anyhow::Result<()> {
    let key_primary = "prx_secret_slot_one";
    let key_rotated = "prx_secret_slot_two";
    let frame = br#"{"id":"wamid.001"}"#;

    let mac_primary = sign_webhook_frame(key_primary, frame)?;
    let mac_rotated = sign_webhook_frame(key_rotated, frame)?;
    ensure!(
        mac_primary != mac_rotated,
        "independent secrets must derive distinct HMAC digests"
    );

    ensure!(verify_whatsapp_signature(key_primary, frame, &mac_primary));
    ensure!(verify_whatsapp_signature(key_rotated, frame, &mac_rotated));
    ensure!(
        !verify_whatsapp_signature(key_rotated, frame, &mac_primary),
        "signature computed under primary key must fail under rotated key"
    );
    ensure!(
        !verify_whatsapp_signature(key_primary, frame, &mac_rotated),
        "signature computed under rotated key must fail under primary key"
    );
    Ok(())
}
