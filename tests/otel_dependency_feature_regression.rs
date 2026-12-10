//! Manifest regression check keeping `opentelemetry-otlp` on the blocking `reqwest` exporter.

use anyhow::ensure;

#[core::prelude::v1::test]
fn cargo_manifest_pins_otlp_exporter_to_blocking_reqwest_transport() -> anyhow::Result<()> {
    let parsed_manifest: toml::Value = toml::from_str(include_str!("../Cargo.toml"))?;
    let feature_array = parsed_manifest
        .get("dependencies")
        .and_then(|deps| deps.get("opentelemetry-otlp"))
        .and_then(|spec| spec.get("features"))
        .and_then(toml::Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("dependencies.opentelemetry-otlp.features array missing in Cargo.toml"))?;

    let enabled: Vec<&str> = feature_array.iter().filter_map(toml::Value::as_str).collect();
    ensure!(
        enabled.contains(&"reqwest-blocking-client"),
        "opentelemetry-otlp features must enable reqwest-blocking-client so batch threads do not require a Tokio reactor, got: {enabled:?}"
    );
    ensure!(
        !enabled.contains(&"reqwest-client"),
        "opentelemetry-otlp features must omit async reqwest-client, got: {enabled:?}"
    );
    Ok(())
}
