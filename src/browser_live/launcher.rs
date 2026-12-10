//! Persistent Chromium/Chrome discovery, launch, and external CDP resolution.

use super::types::BrowserLiveError;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

const DEVTOOLS_PORT_POLL_ATTEMPTS: usize = 100;
const DEVTOOLS_PORT_POLL_INTERVAL: Duration = Duration::from_millis(100);
const CDP_HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const TARGET_LIST_RETRY_ATTEMPTS: usize = 20;
const TARGET_LIST_RETRY_INTERVAL: Duration = Duration::from_millis(150);

/// Resolved CDP connection target and optional owned child process handle.
pub struct LaunchedBrowser {
    pub ws_debugger_url: String,
    pub child: Option<Child>,
    pub external_cdp: bool,
    pub initial_url: String,
    pub initial_title: String,
}

#[derive(Debug, Deserialize)]
struct DevToolsTarget {
    #[serde(rename = "type")]
    target_type: Option<String>,
    url: Option<String>,
    title: Option<String>,
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_debugger_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DevToolsVersion {
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_debugger_url: Option<String>,
}

/// Resolve an external CDP endpoint or launch a persistent local Chromium child.
pub async fn launch_or_attach(
    workspace_dir: &Path,
    profile: &str,
    start_url: &str,
    requested_cdp_url: Option<&str>,
    viewport_width: u32,
    viewport_height: u32,
    headed: bool,
) -> Result<LaunchedBrowser, BrowserLiveError> {
    let env_cdp = std::env::var("PRX_BROWSER_CDP_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let cdp_override = requested_cdp_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(env_cdp);

    if let Some(cdp_url) = cdp_override {
        return attach_external_cdp(&cdp_url, start_url).await;
    }

    let profile_dir = resolve_profile_dir(workspace_dir, profile);
    tokio::fs::create_dir_all(&profile_dir).await.map_err(|err| {
        BrowserLiveError::LaunchFailed(format!(
            "failed to create browser profile directory `{}`: {err}",
            profile_dir.display()
        ))
    })?;

    let binary = discover_browser_binary()?;
    launch_chromium_child(
        &binary,
        &profile_dir,
        start_url,
        viewport_width,
        viewport_height,
        headed,
    )
    .await
}

fn resolve_profile_dir(workspace_dir: &Path, profile: &str) -> PathBuf {
    if let Some(root) = std::env::var_os("PRX_BROWSER_PROFILE_DIR") {
        let root_path = PathBuf::from(root);
        if !root_path.as_os_str().is_empty() {
            return root_path.join(profile);
        }
    }
    workspace_dir.join("browser-profiles").join(profile)
}

fn discover_browser_binary() -> Result<PathBuf, BrowserLiveError> {
    if let Some(raw) = std::env::var_os("PRX_BROWSER_BIN") {
        let candidate = PathBuf::from(&raw);
        if !candidate.as_os_str().is_empty() {
            if candidate.is_file() {
                return Ok(candidate);
            }
            if let Ok(found) = which::which(&candidate) {
                return Ok(found);
            }
            return Err(BrowserLiveError::LaunchFailed(format!(
                "PRX_BROWSER_BIN `{}` was not found",
                candidate.display()
            )));
        }
    }

    #[cfg(target_os = "macos")]
    {
        let mut mac_candidates: Vec<PathBuf> = vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
            PathBuf::from("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
        ];
        if let Some(home) = crate::config::user_home_dir() {
            let home_apps = home.join("Applications");
            mac_candidates.push(home_apps.join("Google Chrome.app/Contents/MacOS/Google Chrome"));
            mac_candidates.push(home_apps.join("Chromium.app/Contents/MacOS/Chromium"));
            mac_candidates.push(home_apps.join("Brave Browser.app/Contents/MacOS/Brave Browser"));
            mac_candidates.push(home_apps.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge"));
        }
        for candidate in mac_candidates {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    for name in [
        "chromium",
        "google-chrome",
        "google-chrome-stable",
        "chromium-browser",
        "brave-browser",
        "microsoft-edge",
        "chrome",
    ] {
        if let Ok(found) = which::which(name) {
            return Ok(found);
        }
    }

    Err(BrowserLiveError::LaunchFailed(
        "no Chromium/Chrome binary found; set PRX_BROWSER_BIN or provide cdp_url / PRX_BROWSER_CDP_URL".to_owned(),
    ))
}

async fn attach_external_cdp(cdp_url: &str, start_url: &str) -> Result<LaunchedBrowser, BrowserLiveError> {
    let lower = cdp_url.to_ascii_lowercase();
    if lower.starts_with("ws://") || lower.starts_with("wss://") {
        return Ok(LaunchedBrowser {
            ws_debugger_url: cdp_url.to_owned(),
            child: None,
            external_cdp: true,
            initial_url: start_url.to_owned(),
            initial_title: String::new(),
        });
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let (ws_url, page_url, page_title) = resolve_http_cdp_target(cdp_url).await?;
        return Ok(LaunchedBrowser {
            ws_debugger_url: ws_url,
            child: None,
            external_cdp: true,
            initial_url: if page_url.is_empty() {
                start_url.to_owned()
            } else {
                page_url
            },
            initial_title: page_title,
        });
    }
    Err(BrowserLiveError::InvalidInput(
        "cdp_url must start with ws://, wss://, http://, or https://".to_owned(),
    ))
}

async fn launch_chromium_child(
    binary: &Path,
    profile_dir: &Path,
    start_url: &str,
    viewport_width: u32,
    viewport_height: u32,
    headed: bool,
) -> Result<LaunchedBrowser, BrowserLiveError> {
    let active_port_file = profile_dir.join("DevToolsActivePort");
    if let Err(err) = tokio::fs::remove_file(&active_port_file).await {
        if err.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                path = %active_port_file.display(),
                error = %err,
                "failed to remove stale DevToolsActivePort before launch"
            );
        }
    }

    let mut command = Command::new(binary);
    command
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--remote-debugging-port=0")
        .arg("--remote-debugging-address=127.0.0.1")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-background-networking")
        .arg(format!("--window-size={viewport_width},{viewport_height}"));
    if !headed {
        command.arg("--headless=new");
    }
    command
        .arg(start_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = command.spawn().map_err(|err| {
        BrowserLiveError::LaunchFailed(format!("failed to spawn browser binary `{}`: {err}", binary.display()))
    })?;

    let port = match poll_devtools_port(&active_port_file, &mut child).await {
        Ok(port) => port,
        Err(err) => {
            terminate_child(&mut child).await;
            return Err(err);
        }
    };

    let base_http = format!("http://127.0.0.1:{port}");
    match resolve_http_cdp_target_with_retry(&base_http).await {
        Ok((ws_debugger_url, page_url, page_title)) => Ok(LaunchedBrowser {
            ws_debugger_url,
            child: Some(child),
            external_cdp: false,
            initial_url: if page_url.is_empty() {
                start_url.to_owned()
            } else {
                page_url
            },
            initial_title: page_title,
        }),
        Err(err) => {
            terminate_child(&mut child).await;
            Err(err)
        }
    }
}

async fn poll_devtools_port(active_port_file: &Path, child: &mut Child) -> Result<u16, BrowserLiveError> {
    for _ in 0..DEVTOOLS_PORT_POLL_ATTEMPTS {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(BrowserLiveError::LaunchFailed(format!(
                "browser process exited before DevToolsActivePort became ready (status: {status})"
            )));
        }
        if let Ok(contents) = tokio::fs::read_to_string(active_port_file).await {
            if let Some(first_line) = contents.lines().next() {
                if let Ok(port) = first_line.trim().parse::<u16>() {
                    if port > 0 {
                        return Ok(port);
                    }
                }
            }
        }
        tokio::time::sleep(DEVTOOLS_PORT_POLL_INTERVAL).await;
    }
    Err(BrowserLiveError::LaunchFailed(
        "timed out waiting for Chromium DevToolsActivePort (10s)".to_owned(),
    ))
}

async fn resolve_http_cdp_target_with_retry(base_url: &str) -> Result<(String, String, String), BrowserLiveError> {
    let mut last_err = None;
    for _ in 0..TARGET_LIST_RETRY_ATTEMPTS {
        match resolve_http_cdp_target(base_url).await {
            Ok(found) => return Ok(found),
            Err(err) => {
                last_err = Some(err);
                tokio::time::sleep(TARGET_LIST_RETRY_INTERVAL).await;
            }
        }
    }
    Err(last_err
        .unwrap_or_else(|| BrowserLiveError::CdpFailed("failed to discover DevTools page WebSocket target".to_owned())))
}

async fn resolve_http_cdp_target(base_url: &str) -> Result<(String, String, String), BrowserLiveError> {
    let base = base_url.trim_end_matches('/');
    let client = crate::prx_http_client();

    let list_url = format!("{base}/json/list");
    if let Ok(resp) = client.get(&list_url).timeout(CDP_HTTP_TIMEOUT).send().await {
        if resp.status().is_success() {
            if let Ok(targets) = resp.json::<Vec<DevToolsTarget>>().await {
                if let Some(found) = pick_page_target(&targets) {
                    return Ok(found);
                }
            }
        }
    }

    // No open page target yet: ask Chromium to create a new blank page target.
    let new_url = format!("{base}/json/new?about:blank");
    for use_put in [true, false] {
        let req = if use_put {
            client.put(&new_url)
        } else {
            client.get(&new_url)
        };
        if let Ok(resp) = req.timeout(CDP_HTTP_TIMEOUT).send().await {
            if resp.status().is_success() {
                if let Ok(target) = resp.json::<DevToolsTarget>().await {
                    if let Some(ws_url) = target.ws_debugger_url.filter(|s| !s.is_empty()) {
                        return Ok((ws_url, target.url.unwrap_or_default(), target.title.unwrap_or_default()));
                    }
                }
            }
        }
    }

    // Fallback to `/json/version` browser endpoint when attaching to external CDP.
    let version_url = format!("{base}/json/version");
    let resp = client
        .get(&version_url)
        .timeout(CDP_HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|err| BrowserLiveError::CdpFailed(format!("failed to query CDP endpoint `{base}`: {err}")))?;
    if !resp.status().is_success() {
        return Err(BrowserLiveError::CdpFailed(format!(
            "CDP endpoint `{base}` returned HTTP {}",
            resp.status()
        )));
    }
    let version = resp
        .json::<DevToolsVersion>()
        .await
        .map_err(|err| BrowserLiveError::CdpFailed(format!("invalid CDP /json/version payload: {err}")))?;
    let ws_url = version
        .ws_debugger_url
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BrowserLiveError::CdpFailed("CDP /json/version missing webSocketDebuggerUrl".to_owned()))?;
    Ok((ws_url, String::new(), String::new()))
}

fn pick_page_target(targets: &[DevToolsTarget]) -> Option<(String, String, String)> {
    targets.iter().find_map(|target| {
        if target.target_type.as_deref() != Some("page") {
            return None;
        }
        let ws = target.ws_debugger_url.as_deref()?.trim();
        if ws.is_empty() {
            return None;
        }
        Some((
            ws.to_owned(),
            target.url.clone().unwrap_or_default(),
            target.title.clone().unwrap_or_default(),
        ))
    })
}

/// Terminate and reap a single spawned Chromium child process.
pub async fn terminate_child(child: &mut Child) {
    if let Err(err) = child.start_kill() {
        if err.kind() != std::io::ErrorKind::InvalidInput {
            tracing::warn!(error = %err, "failed to signal browser child process");
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}
