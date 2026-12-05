use super::AppState;
use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use rust_embed::RustEmbed;
use std::{io::Read, path::Path as FsPath};

const MAX_ASSET_BYTES: u64 = 32 * 1024 * 1024;

const INDEX_HTML: &str = "index.html";
const CACHE_INDEX: &str = "no-cache";
const CACHE_ASSET: &str = "public, max-age=31536000, immutable";

#[derive(RustEmbed)]
#[folder = "console/dist/"]
struct ConsoleDist;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(index_handler))
        .route("/assets/{*path}", get(asset_handler))
        .route("/_app/{*path}", get(app_asset_handler))
        .route("/console-assets/skins/{skin_id}/{*path}", get(skin_asset_handler))
        .route(
            "/console-assets/ui-plugins/{plugin_id}/{*path}",
            get(ui_plugin_asset_handler),
        )
        .fallback(get(spa_fallback_handler))
}

pub async fn index_handler(State(state): State<AppState>) -> Response {
    serve_console(&state, INDEX_HTML, CACHE_INDEX)
}

pub async fn asset_handler(State(state): State<AppState>, Path(path): Path<String>) -> Response {
    if !is_safe_asset_path(&path) {
        return not_found();
    }

    let embedded_path = format!("assets/{path}");
    serve_console(&state, &embedded_path, CACHE_ASSET)
}

pub async fn app_asset_handler(State(state): State<AppState>, Path(path): Path<String>) -> Response {
    if !is_safe_asset_path(&path) {
        return not_found();
    }

    let embedded_path = format!("_app/{path}");
    serve_console(&state, &embedded_path, CACHE_ASSET)
}

pub async fn spa_fallback_handler(State(state): State<AppState>, uri: axum::http::Uri) -> Response {
    if is_api_path(uri.path()) {
        return api_not_found();
    }
    if uri.path() == "/console-assets" || uri.path().starts_with("/console-assets/") {
        return not_found();
    }
    let path = uri.path().trim_start_matches('/');
    if !is_safe_asset_path(path) {
        return not_found();
    }
    if path.contains('.') {
        return serve_console(&state, path, CACHE_INDEX);
    }
    // Try serving the exact path as an embedded file first (e.g. /config → config.html)
    if !path.is_empty() && !path.contains('.') {
        let html_path = format!("{path}.html");
        let response = serve_console(&state, &html_path, CACHE_INDEX);
        if response.status() != StatusCode::NOT_FOUND {
            return response;
        }
    }
    // Fall back to index.html for SPA client-side routing
    serve_console(&state, INDEX_HTML, CACHE_INDEX)
}

/// A local override is trusted operator code, enabled by placing its entry point
/// in the state directory. No remote install or write API is provided.
pub(super) fn override_active(root: &FsPath) -> bool {
    read_asset(root, "console/override/index.html").is_some()
}

fn serve_console(state: &AppState, path: &str, cache_control: &'static str) -> Response {
    let root = crate::auth::state_dir_from_config(&state.config.load_full());
    if override_allowed(path)
        && override_active(&root)
        && let Some(bytes) = read_asset(&root, &format!("console/override/{path}"))
    {
        return asset_response(path, bytes, CACHE_INDEX);
    }
    serve_embedded(path, cache_control)
}

fn override_allowed(path: &str) -> bool {
    is_safe_asset_path(path) && content_type(path) != "application/octet-stream"
}

async fn skin_asset_handler(State(state): State<AppState>, Path((skin_id, path)): Path<(String, String)>) -> Response {
    if !skin_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || skin_id.is_empty()
        || !is_safe_asset_path(&path)
        || !skin_allowed(&path)
    {
        return not_found();
    }
    let root = crate::auth::state_dir_from_config(&state.config.load_full());
    let Some(bytes) = read_asset(&root, &format!("console/skins/{skin_id}/{path}")) else {
        return not_found();
    };
    if path.ends_with(".css") && !safe_skin_css(&bytes) {
        return not_found();
    }
    let mut response = asset_response(&path, bytes, CACHE_INDEX);
    // SVG may be navigated to directly; it must not become a same-origin
    // script document. Also prevent external resource loading in that context.
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'; style-src 'unsafe-inline'"),
    );
    response
}

const UI_PLUGIN_SANDBOX_CSP: &str = "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; form-action 'none'; frame-ancestors 'self'";

async fn ui_plugin_asset_handler(
    State(state): State<AppState>,
    Path((plugin_id, path)): Path<(String, String)>,
) -> Response {
    if plugin_id.is_empty()
        || plugin_id.len() > 64
        || !plugin_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || !is_safe_asset_path(&path)
        || !ui_plugin_allowed(&path)
    {
        return not_found();
    }
    let root = crate::auth::state_dir_from_config(&state.config.load_full());
    let Some(bytes) = read_asset(&root, &format!("console/plugins/{plugin_id}/{path}")) else {
        return not_found();
    };
    let mut response = asset_response(&path, bytes, CACHE_INDEX);
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(UI_PLUGIN_SANDBOX_CSP),
    );
    response
}

fn ui_plugin_allowed(path: &str) -> bool {
    matches!(
        FsPath::new(path).extension().and_then(|value| value.to_str()),
        Some("html" | "css" | "js" | "mjs" | "svg" | "png" | "webp" | "json")
    )
}

fn skin_allowed(path: &str) -> bool {
    matches!(
        FsPath::new(path).extension().and_then(|value| value.to_str()),
        Some("css" | "json" | "svg" | "png" | "webp" | "woff2")
    )
}

// W0 accepts token-only stylesheets, without imports or resource references.
// Reject comments as well so token validation cannot be bypassed by splitting.
pub(super) fn safe_skin_css(bytes: &[u8]) -> bool {
    let Ok(css) = std::str::from_utf8(bytes) else {
        return false;
    };
    let css = css.to_ascii_lowercase();
    !css.contains('@')
        && !css.contains('\\')
        && !css.contains("/*")
        && !css.contains("url(")
        && !css.contains("image-set(")
        && !css.contains("image(")
        && !css.contains('\"')
        && !css.contains('\'')
        && !css.contains("javascript:")
        && !css.contains("expression(")
}

fn read_asset(root: &FsPath, relative: &str) -> Option<Vec<u8>> {
    if !is_safe_asset_path(relative) {
        return None;
    }
    let file = open_asset(root, relative)?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_ASSET_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_ASSET_BYTES).then_some(bytes)
}

#[cfg(unix)]
fn open_asset(root: &FsPath, relative: &str) -> Option<std::fs::File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = open(root, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let mut segments = relative.split('/').peekable();
    while let Some(segment) = segments.next() {
        if segments.peek().is_none() {
            let fd = openat(&dir, segment, flags | OFlags::NONBLOCK, Mode::empty()).ok()?;
            if rustix::fs::fstat(&fd).ok()?.st_nlink != 1 {
                return None;
            }
            return Some(fd.into());
        }
        dir = openat(&dir, segment, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    }
    None
}

// Fail closed where descriptor-relative no-follow opening is not available.
#[cfg(not(unix))]
fn open_asset(_root: &FsPath, _relative: &str) -> Option<std::fs::File> {
    None
}

fn serve_embedded(path: &str, cache_control: &'static str) -> Response {
    let Some(file) = ConsoleDist::get(path) else {
        return not_found();
    };

    asset_response(path, file.data.into_owned(), cache_control)
}

fn asset_response(path: &str, bytes: Vec<u8>, cache_control: &'static str) -> Response {
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(path)));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// `/api` and everything below it belong to the management API; the console
/// fallback never answers them with HTML.
fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

fn api_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        axum::Json(serde_json::json!({"error": "not_found"})),
    )
        .into_response()
}

/// Check if a path is safe for embedded asset serving.
/// Returns `false` for paths containing traversal, backslash, or empty segments.
fn is_safe_asset_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
}

fn content_type(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") || path.ends_with(".mjs") {
        "text/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".json") {
        "application/json"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".gif") {
        "image/gif"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else if path.ends_with(".woff2") {
        "font/woff2"
    } else if path.ends_with(".woff") {
        "font/woff"
    } else if path.ends_with(".ttf") {
        "font/ttf"
    } else if path.ends_with(".map") {
        "application/json"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── is_safe_asset_path ──────────────────────────────────────

    #[test]
    fn safe_path_normal() {
        assert!(is_safe_asset_path("style.css"));
        assert!(is_safe_asset_path("js/app.mjs"));
        assert!(is_safe_asset_path("img/logo.png"));
    }

    #[test]
    fn safe_path_rejects_empty() {
        assert!(!is_safe_asset_path(""));
    }

    #[test]
    fn safe_path_rejects_dotdot() {
        assert!(!is_safe_asset_path(".."));
        assert!(!is_safe_asset_path("../etc/passwd"));
        assert!(!is_safe_asset_path("js/../../../etc/shadow"));
        assert!(!is_safe_asset_path("foo/bar/../../baz"));
    }

    #[test]
    fn safe_path_rejects_backslash() {
        assert!(!is_safe_asset_path("js\\app.js"));
        assert!(!is_safe_asset_path("..\\..\\etc\\passwd"));
    }

    #[test]
    fn safe_path_rejects_empty_segment() {
        assert!(!is_safe_asset_path("js//app.js"));
        assert!(!is_safe_asset_path("/leading"));
    }

    #[test]
    fn safe_path_allows_dots_in_filenames() {
        assert!(is_safe_asset_path("app.min.js"));
        assert!(is_safe_asset_path("data.v2.json"));
        assert!(is_safe_asset_path(".hidden")); // single-dot is fine (not "..")
    }

    #[test]
    fn api_paths_are_recognised() {
        assert!(is_api_path("/api"));
        assert!(is_api_path("/api/causal/tree"));
        assert!(!is_api_path("/apis"));
        assert!(!is_api_path("/some/page"));
    }

    // ── content_type ────────────────────────────────────────────

    #[test]
    fn content_type_html() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
    }

    #[test]
    fn content_type_js() {
        assert_eq!(content_type("app.js"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("chunk.mjs"), "text/javascript; charset=utf-8");
    }

    #[test]
    fn content_type_css() {
        assert_eq!(content_type("style.css"), "text/css; charset=utf-8");
    }

    #[test]
    fn content_type_json() {
        assert_eq!(content_type("data.json"), "application/json");
    }

    #[test]
    fn content_type_images() {
        assert_eq!(content_type("logo.svg"), "image/svg+xml");
        assert_eq!(content_type("photo.png"), "image/png");
        assert_eq!(content_type("photo.jpg"), "image/jpeg");
        assert_eq!(content_type("photo.jpeg"), "image/jpeg");
        assert_eq!(content_type("anim.gif"), "image/gif");
        assert_eq!(content_type("img.webp"), "image/webp");
        assert_eq!(content_type("favicon.ico"), "image/x-icon");
    }

    #[test]
    fn content_type_fonts() {
        assert_eq!(content_type("font.woff2"), "font/woff2");
        assert_eq!(content_type("font.woff"), "font/woff");
        assert_eq!(content_type("font.ttf"), "font/ttf");
    }

    #[test]
    fn content_type_sourcemap() {
        assert_eq!(content_type("app.js.map"), "application/json");
    }

    #[test]
    fn content_type_unknown_fallback() {
        assert_eq!(content_type("binary.dat"), "application/octet-stream");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }
}
