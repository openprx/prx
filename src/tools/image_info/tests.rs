#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use super::ImageInfoTool;
use crate::security::{AutonomyLevel, SecurityPolicy};
use crate::tools::traits::{Tool, ToolCategory, ToolTier};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

/// Valid 1x1 RGB PNG fixture (67 bytes).
const TINY_PNG_FIXTURE: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49,
    0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE2, 0x21, 0xBC, 0x33,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn make_policy(workspace: &Path, autonomy: AutonomyLevel, workspace_only: bool) -> Arc<SecurityPolicy> {
    Arc::new(SecurityPolicy {
        autonomy,
        workspace_dir: workspace.to_path_buf(),
        workspace_only,
        forbidden_paths: Vec::new(),
        ..SecurityPolicy::default()
    })
}

#[test]
fn metadata_and_schema_contract_hold() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let tool = ImageInfoTool::new(make_policy(tmp.path(), AutonomyLevel::Full, false));

    assert_eq!(tool.name(), "image_info", "tool name must match catalog key");
    assert!(
        tool.description().contains("image"),
        "description must explain image inspection"
    );
    assert_eq!(tool.tier(), ToolTier::Standard);
    assert_eq!(tool.categories(), &[ToolCategory::Media]);

    let schema = tool.parameters_schema();
    assert!(schema["properties"]["path"].is_object());
    assert!(schema["properties"]["include_base64"].is_object());
    let required = schema["required"].as_array().expect("test: required list");
    assert!(required.contains(&json!("path")));

    let spec = tool.spec();
    assert_eq!(spec.name, "image_info");
    assert!(spec.parameters.is_object());
}

#[test]
fn format_detection_recognizes_known_containers_and_rejects_noise() {
    assert_eq!(ImageInfoTool::detect_format(b"\x89PNG\r\n\x1a\n"), "png");
    assert_eq!(ImageInfoTool::detect_format(b"\xFF\xD8\xFF\xE0"), "jpeg");
    assert_eq!(ImageInfoTool::detect_format(b"GIF89a"), "gif");
    assert_eq!(ImageInfoTool::detect_format(b"RIFF\x00\x00\x00\x00WEBP"), "webp");
    assert_eq!(ImageInfoTool::detect_format(b"RIFF\x00\x00\x00\x00WAVE"), "unknown");
    assert_eq!(ImageInfoTool::detect_format(b"BM\x00\x00"), "bmp");
    assert_eq!(ImageInfoTool::detect_format(b"\x00\x01"), "unknown");
    assert_eq!(ImageInfoTool::detect_format(b"plain text content"), "unknown");
}

#[test]
fn dimension_parser_handles_png_gif_bmp_jpeg_and_corrupt_frames() {
    let mut png_header = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
        0x03, 0x20, // 800
        0x00, 0x00, 0x02, 0x58, // 600
    ];
    png_header.extend_from_slice(&[0u8; 8]);
    assert_eq!(ImageInfoTool::extract_dimensions(&png_header, "png"), Some((800, 600)));

    let gif_header = [0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x40, 0x01, 0xF0, 0x00];
    assert_eq!(ImageInfoTool::extract_dimensions(&gif_header, "gif"), Some((320, 240)));

    let mut bmp_header = vec![0u8; 26];
    bmp_header[0..2].copy_from_slice(b"BM");
    bmp_header[18..22].copy_from_slice(&1024_u32.to_le_bytes());
    bmp_header[22..26].copy_from_slice(&(-768_i32).to_le_bytes());
    assert_eq!(ImageInfoTool::extract_dimensions(&bmp_header, "bmp"), Some((1024, 768)));

    let mut jpeg_header = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    jpeg_header.extend_from_slice(&[0u8; 14]);
    jpeg_header.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0x01, 0xE0, 0x02, 0x80]);
    assert_eq!(
        ImageInfoTool::extract_dimensions(&jpeg_header, "jpeg"),
        Some((640, 480))
    );

    let zero_len_jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00];
    assert!(
        ImageInfoTool::extract_dimensions(&zero_len_jpeg, "jpeg").is_none(),
        "zero-length JPEG segment must terminate cleanly"
    );

    assert!(ImageInfoTool::extract_dimensions(b"arbitrary", "unknown").is_none());
}

#[tokio::test]
async fn execute_rejects_missing_argument_and_missing_file() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let tool = ImageInfoTool::new(make_policy(tmp.path(), AutonomyLevel::Full, false));

    assert!(
        tool.execute(json!({})).await.is_err(),
        "missing path parameter must return an error"
    );

    let missing = tmp.path().join("absent.png");
    let outcome = tool
        .execute(json!({"path": missing.to_string_lossy()}))
        .await
        .expect("test: missing file yields structured ToolResult");
    assert!(!outcome.success);
    assert!(
        outcome.error.as_deref().unwrap_or_default().contains("not found"),
        "expected not found message, got {:?}",
        outcome.error
    );
}

#[tokio::test]
async fn execute_reads_png_metadata_and_optional_data_uri() {
    let tmp = TempDir::new().expect("test: create temp dir");
    let image_path = tmp.path().join("sample.png");
    tokio::fs::write(&image_path, TINY_PNG_FIXTURE)
        .await
        .expect("test: write sample png");

    let tool = ImageInfoTool::new(make_policy(tmp.path(), AutonomyLevel::Full, false));
    let plain = tool
        .execute(json!({"path": image_path.to_string_lossy()}))
        .await
        .expect("test: inspect sample png");
    assert!(plain.success);
    assert!(plain.output.contains("Format: png"));
    assert!(plain.output.contains("Dimensions: 1x1"));
    assert!(!plain.output.contains("data:"));

    let with_data = tool
        .execute(json!({"path": image_path.to_string_lossy(), "include_base64": true}))
        .await
        .expect("test: inspect sample png with base64");
    assert!(with_data.success);
    assert!(with_data.output.contains("data:image/png;base64,"));
}
