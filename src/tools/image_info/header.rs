//! Binary image header inspection for format and pixel-dimension discovery.

use serde_json::{Value, json};

/// Minimum header length required before inspecting magic signatures.
const MIN_SIGNATURE_LEN: usize = 4;

/// PNG signature prefix (`\x89PNG`).
const PNG_MAGIC: &[u8] = b"\x89PNG";
/// JPEG Start-Of-Image + marker prefix (`\xFF\xD8\xFF`).
const JPEG_MAGIC: &[u8] = b"\xFF\xD8\xFF";
/// GIF87a / GIF89a common prefix (`GIF8`).
const GIF_MAGIC: &[u8] = b"GIF8";
/// RIFF container prefix (`RIFF`) and WebP form type (`WEBP`).
const RIFF_MAGIC: &[u8] = b"RIFF";
const WEBP_FOURCC: &[u8] = b"WEBP";
/// Windows/OS2 bitmap prefix (`BM`).
const BMP_MAGIC: &[u8] = b"BM";

/// JSON parameter contract published by `image_info`.
pub(super) fn parameters_contract() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "Path to the image file (absolute or relative to workspace)"
            },
            "include_base64": {
                "type": "boolean",
                "description": "Include base64-encoded image data in output (default: false)"
            }
        },
        "required": ["path"]
    })
}

/// Identify the image container format from leading magic bytes.
pub(super) fn identify_image_format(data: &[u8]) -> &'static str {
    if data.len() < MIN_SIGNATURE_LEN {
        return "unknown";
    }
    if data.starts_with(PNG_MAGIC) {
        return "png";
    }
    if data.starts_with(JPEG_MAGIC) {
        return "jpeg";
    }
    if data.starts_with(GIF_MAGIC) {
        return "gif";
    }
    if data.starts_with(RIFF_MAGIC) {
        return if data.get(8..12) == Some(WEBP_FOURCC) {
            "webp"
        } else {
            "unknown"
        };
    }
    if data.starts_with(BMP_MAGIC) {
        return "bmp";
    }
    "unknown"
}

/// Map a detected format label to its data-URI MIME media type.
pub(super) fn media_type_for_format(format_label: &str) -> &'static str {
    match format_label {
        "png" => "image/png",
        "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

/// Read pixel `(width, height)` from header bytes when supported for `format_label`.
pub(super) fn parse_pixel_dimensions(data: &[u8], format_label: &str) -> Option<(u32, u32)> {
    match format_label {
        "png" => parse_png_ihdr_dimensions(data),
        "gif" => parse_gif_logical_screen(data),
        "bmp" => parse_bmp_dib_dimensions(data),
        "jpeg" => parse_jpeg_frame_dimensions(data),
        _ => None,
    }
}

fn read_fixed_bytes<const LEN: usize>(buf: &[u8], offset: usize) -> Option<[u8; LEN]> {
    let end = offset.checked_add(LEN)?;
    buf.get(offset..end)?.try_into().ok()
}

fn parse_png_ihdr_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let width = u32::from_be_bytes(read_fixed_bytes::<4>(data, 16)?);
    let height = u32::from_be_bytes(read_fixed_bytes::<4>(data, 20)?);
    Some((width, height))
}

fn parse_gif_logical_screen(data: &[u8]) -> Option<(u32, u32)> {
    let width = u32::from(u16::from_le_bytes(read_fixed_bytes::<2>(data, 6)?));
    let height = u32::from(u16::from_le_bytes(read_fixed_bytes::<2>(data, 8)?));
    Some((width, height))
}

fn parse_bmp_dib_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let width = u32::from_le_bytes(read_fixed_bytes::<4>(data, 18)?);
    let signed_height = i32::from_le_bytes(read_fixed_bytes::<4>(data, 22)?);
    Some((width, signed_height.unsigned_abs()))
}

fn parse_jpeg_frame_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    // Advance past the 2-byte SOI marker (0xFF, 0xD8).
    let mut cursor = 2usize;
    while let Some([marker_prefix, marker_code]) = read_fixed_bytes::<2>(data, cursor) {
        if marker_prefix != 0xFF {
            return None;
        }
        cursor = cursor.checked_add(2)?;

        // Baseline / extended / progressive / lossless SOF0..SOF3 frames store
        // 2-byte length, 1-byte sample precision, 2-byte height, 2-byte width.
        if (0xC0..=0xC3).contains(&marker_code) {
            let height_offset = cursor.checked_add(3)?;
            let width_offset = cursor.checked_add(5)?;
            let height = u32::from(u16::from_be_bytes(read_fixed_bytes::<2>(data, height_offset)?));
            let width = u32::from(u16::from_be_bytes(read_fixed_bytes::<2>(data, width_offset)?));
            return Some((width, height));
        }

        let segment_len = usize::from(u16::from_be_bytes(read_fixed_bytes::<2>(data, cursor)?));
        if segment_len < 2 {
            return None;
        }
        cursor = cursor.checked_add(segment_len)?;
    }
    None
}
