//! Workspace-owned media artifact admission and bounded source loading.

use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::path::Component;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use futures_util::StreamExt;
use parking_lot::Mutex as RegistryMutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::media::type_id::{MediaCategory, TypeHint};

const MAX_REMOTE_REDIRECTS: usize = 5;
const MAX_URL_BYTES: usize = 2048;
const MAX_MANAGED_ARTIFACTS: usize = 256;
const MAX_MANAGED_BYTES: u64 = 512 * 1024 * 1024;
const ARTIFACT_TTL: Duration = Duration::from_hours(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactSourceKind {
    DataUri,
    Remote,
    WorkspaceFile,
}

#[derive(Debug)]
pub struct LoadedArtifact {
    pub bytes: Vec<u8>,
    pub source_kind: ArtifactSourceKind,
    pub content_type_hint: Option<String>,
    pub path_hint: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ManagedArtifact {
    pub path: PathBuf,
    pub size_bytes: u64,
    /// Media class decided by [`crate::media::type_id::resolve`] from the stored
    /// bytes plus whatever hints the channel supplied.
    pub category: MediaCategory,
    /// Canonical extension the artifact was stored under, without the dot.
    pub extension: String,
    /// Canonical MIME type for the stored content, when the format is known.
    pub mime: Option<&'static str>,
}

#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error("media source exceeds {max_bytes} bytes: {input} ({actual_bytes} bytes)")]
    TooLarge {
        input: String,
        actual_bytes: u64,
        max_bytes: u64,
    },
    #[error("media source is outside the workspace: {0}")]
    OutsideWorkspace(String),
    #[error("media source is not a regular readable file: {0}")]
    InvalidLocalFile(String),
    #[error("invalid media data URI: {0}")]
    InvalidDataUri(String),
    #[error("remote media fetch is disabled: {0}")]
    RemoteDisabled(String),
    #[error("remote media URL is invalid: {0}")]
    InvalidUrl(String),
    #[error("remote media SSRF policy blocked host '{host}' for {url}")]
    SsrfBlocked { url: String, host: String },
    #[error("remote media redirect limit ({MAX_REMOTE_REDIRECTS}) exceeded: {0}")]
    RedirectLimit(String),
    #[error("remote media request failed for {url}: {reason}")]
    RemoteFailed { url: String, reason: String },
    #[error("media artifact I/O failed for {path}: {reason}")]
    Io { path: String, reason: String },
}

#[derive(Debug)]
struct ArtifactRecord {
    path: PathBuf,
    size_bytes: u64,
    created_at: SystemTime,
}

/// Sole process-level owner of media source admission and managed attachment files.
pub struct MediaArtifactOwner {
    workspace_dir: PathBuf,
    artifact_dir: PathBuf,
    records: tokio::sync::Mutex<VecDeque<ArtifactRecord>>,
}

impl Drop for MediaArtifactOwner {
    fn drop(&mut self) {
        if let Ok(mut records) = self.records.try_lock() {
            for record in records.drain(..) {
                let _ = std::fs::remove_file(record.path);
            }
        }
    }
}

impl MediaArtifactOwner {
    pub fn for_workspace(workspace_dir: &Path) -> Arc<Self> {
        static OWNERS: OnceLock<RegistryMutex<HashMap<PathBuf, Weak<MediaArtifactOwner>>>> = OnceLock::new();

        let workspace_dir = workspace_dir
            .canonicalize()
            .unwrap_or_else(|_| workspace_dir.to_path_buf());
        let owners = OWNERS.get_or_init(|| RegistryMutex::new(HashMap::new()));
        let mut owners = owners.lock();
        if let Some(owner) = owners.get(&workspace_dir).and_then(Weak::upgrade) {
            return owner;
        }

        let owner = Arc::new(Self {
            artifact_dir: workspace_dir.join(".openprx/media-artifacts"),
            workspace_dir: workspace_dir.clone(),
            records: tokio::sync::Mutex::new(VecDeque::new()),
        });
        owners.insert(workspace_dir, Arc::downgrade(&owner));
        owner
    }

    pub fn workspace_dir(&self) -> &Path {
        &self.workspace_dir
    }

    pub fn artifact_dir(&self) -> &Path {
        &self.artifact_dir
    }

    /// Register a trusted local TUI `chat-attachments` root (`<state_dir>/chat-attachments`)
    /// so user-attached clipboard and file-path copies remain readable by
    /// [`Self::load`] even when `workspace_dir` or an external `runtime.workdir`
    /// lives outside `<state_dir>` and autonomy is clamped below `Full` (such as
    /// `ReadOnly` external-project inspection).
    pub(crate) fn register_trusted_attachment_root(root: &Path) {
        let registry = trusted_attachment_roots();
        let mut guard = registry.lock();
        push_unique_path(&mut guard, root.to_path_buf());
        if let Ok(canon) = root.canonicalize() {
            push_unique_path(&mut guard, canon);
        }
    }

    /// Admit a local file by copying the bytes read through a descriptor-safe
    /// workspace traversal into the owner-managed artifact store.
    pub async fn admit_workspace_file(&self, source: &str, max_bytes: usize) -> Result<PathBuf, ArtifactError> {
        let (bytes, resolved) = read_workspace_source_bounded(&self.workspace_dir, source, max_bytes).await?;
        let resolved_name = resolved.to_string_lossy();
        let hint = TypeHint::new().with_file_name(&resolved_name);
        Ok(self.store_bytes(&bytes, &hint).await?.path)
    }

    pub async fn load(
        &self,
        source: &str,
        max_bytes: usize,
        allow_remote: bool,
    ) -> Result<LoadedArtifact, ArtifactError> {
        if source.starts_with("data:") {
            return self.decode_data_uri(source, max_bytes);
        }
        if source.starts_with("http://") || source.starts_with("https://") {
            if !allow_remote {
                return Err(ArtifactError::RemoteDisabled(source.to_string()));
            }
            return self.fetch_remote(source, max_bytes).await;
        }
        self.read_workspace_file(source, max_bytes).await
    }

    fn decode_data_uri(&self, source: &str, max_bytes: usize) -> Result<LoadedArtifact, ArtifactError> {
        let (header, payload) = source
            .split_once(',')
            .ok_or_else(|| ArtifactError::InvalidDataUri("missing payload separator".to_string()))?;
        if !header.contains(";base64") {
            return Err(ArtifactError::InvalidDataUri(
                "only base64 data URIs are supported".to_string(),
            ));
        }
        let payload = payload.trim();
        let estimated = payload.len().saturating_add(3) / 4 * 3;
        if estimated > max_bytes.saturating_add(2) {
            return Err(too_large(source, estimated as u64, max_bytes));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .map_err(|error| ArtifactError::InvalidDataUri(error.to_string()))?;
        enforce_size(source, bytes.len() as u64, max_bytes)?;
        let content_type_hint = header
            .strip_prefix("data:")
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase);
        Ok(LoadedArtifact {
            bytes,
            source_kind: ArtifactSourceKind::DataUri,
            content_type_hint,
            path_hint: None,
        })
    }

    async fn read_workspace_file(&self, source: &str, max_bytes: usize) -> Result<LoadedArtifact, ArtifactError> {
        let sandbox = crate::tools::effective_autonomy::evaluation_path_policy();
        let full = crate::tools::effective_autonomy::current() == Some(crate::security::AutonomyLevel::Full)
            && sandbox.is_none();
        if let Some(policy) = &sandbox {
            if !policy.is_path_allowed(source) {
                return Err(ArtifactError::OutsideWorkspace(source.to_owned()));
            }
            let requested = policy.workspace_dir.join(source);
            let resolved = tokio::fs::canonicalize(&requested)
                .await
                .map_err(|_| ArtifactError::InvalidLocalFile(source.to_owned()))?;
            if !policy.is_resolved_path_allowed(&resolved) || !policy.is_path_allowed(&resolved.to_string_lossy()) {
                return Err(ArtifactError::OutsideWorkspace(source.to_owned()));
            }
        }
        let (bytes, resolved) = if full {
            let active_root = crate::context::call::working_dir().unwrap_or_else(|| self.workspace_dir.clone());
            let resolved = crate::security::approval_operation::resolve_full_target(&active_root, source)
                .await
                .map_err(|_| ArtifactError::InvalidLocalFile(source.to_string()))?;
            (read_file_bounded(&resolved, max_bytes).await?, resolved)
        } else if sandbox.is_some() {
            read_workspace_source_bounded(&self.workspace_dir, source, max_bytes).await?
        } else {
            self.read_below_full_bounded(source, max_bytes).await?
        };
        Ok(LoadedArtifact {
            bytes,
            source_kind: ArtifactSourceKind::WorkspaceFile,
            content_type_hint: None,
            path_hint: Some(resolved),
        })
    }

    async fn read_below_full_bounded(
        &self,
        source: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, PathBuf), ArtifactError> {
        let is_abs = Path::new(source).is_absolute();
        let mut candidate_roots: Vec<(PathBuf, bool)> = Vec::new();
        if let Some(working_dir) = crate::context::call::working_dir() {
            let canon = working_dir.canonicalize().unwrap_or(working_dir);
            if canon != self.workspace_dir {
                candidate_roots.push((canon, false));
            }
        }
        candidate_roots.push((self.workspace_dir.clone(), false));

        if self.workspace_dir.file_name().is_some_and(|name| name == "workspace")
            && let Some(parent) = self.workspace_dir.parent()
        {
            let sibling_attachments = parent.join("chat-attachments");
            let canon = sibling_attachments.canonicalize().unwrap_or(sibling_attachments);
            if !candidate_roots.iter().any(|(existing, _)| existing == &canon) {
                candidate_roots.push((canon, true));
            }
        }
        {
            let registered = trusted_attachment_roots().lock().clone();
            for root in registered {
                let canon = root.canonicalize().unwrap_or(root);
                if !candidate_roots.iter().any(|(existing, _)| existing == &canon) {
                    candidate_roots.push((canon, true));
                }
            }
        }

        let mut first_non_outside: Option<ArtifactError> = None;
        for (root, absolute_only) in candidate_roots {
            if absolute_only && !is_abs {
                continue;
            }
            if absolute_only && !root.exists() {
                if Path::new(source).starts_with(&root) {
                    return Err(ArtifactError::InvalidLocalFile(source.to_string()));
                }
                continue;
            }
            match read_workspace_source_bounded(&root, source, max_bytes).await {
                Ok(found) => return Ok(found),
                Err(ArtifactError::OutsideWorkspace(_)) => {}
                Err(other) => {
                    if is_abs {
                        return Err(other);
                    }
                    if first_non_outside.is_none() {
                        first_non_outside = Some(other);
                    }
                }
            }
        }
        Err(first_non_outside.unwrap_or_else(|| ArtifactError::OutsideWorkspace(source.to_string())))
    }

    async fn fetch_remote(&self, source: &str, max_bytes: usize) -> Result<LoadedArtifact, ArtifactError> {
        let mut current = reqwest::Url::parse(source).map_err(|error| ArtifactError::InvalidUrl(error.to_string()))?;

        for redirect_count in 0..=MAX_REMOTE_REDIRECTS {
            let target = prepare_remote_target(&current).await?;
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .resolve_to_addrs(&target.host, &target.addrs)
                .build()
                .map_err(|error| ArtifactError::RemoteFailed {
                    url: current.to_string(),
                    reason: error.to_string(),
                })?;
            let response = client
                .get(current.clone())
                .send()
                .await
                .map_err(|error| ArtifactError::RemoteFailed {
                    url: current.to_string(),
                    reason: error.to_string(),
                })?;

            if response.status().is_redirection() {
                if redirect_count == MAX_REMOTE_REDIRECTS {
                    return Err(ArtifactError::RedirectLimit(source.to_string()));
                }
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| ArtifactError::RemoteFailed {
                        url: current.to_string(),
                        reason: "redirect missing valid Location header".to_string(),
                    })?;
                current = current
                    .join(location)
                    .map_err(|error| ArtifactError::InvalidUrl(error.to_string()))?;
                continue;
            }

            if !response.status().is_success() {
                return Err(ArtifactError::RemoteFailed {
                    url: current.to_string(),
                    reason: format!("HTTP {}", response.status()),
                });
            }
            if let Some(length) = response.content_length() {
                enforce_size(source, length, max_bytes)?;
            }
            let content_type_hint = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            let bytes = read_response_bounded(response, source, max_bytes).await?;
            return Ok(LoadedArtifact {
                bytes,
                source_kind: ArtifactSourceKind::Remote,
                content_type_hint,
                path_hint: None,
            });
        }

        Err(ArtifactError::RedirectLimit(source.to_string()))
    }

    /// Copy a trusted channel-managed local attachment into the workspace-owned store.
    ///
    /// The stored extension is decided by [`crate::media::type_id::resolve`] from
    /// the file's own bytes plus `hint`; the source path is folded in as the
    /// weakest signal so an unrecognised format keeps its original suffix.
    pub async fn import_channel_file(
        &self,
        source: &Path,
        hint: &TypeHint<'_>,
        max_bytes: usize,
    ) -> Result<ManagedArtifact, ArtifactError> {
        let source_path = source.to_path_buf();
        let bytes = crate::runtime::blocking::spawn_blocking(move || {
            read_local_file_no_follow_bounded(&source_path, max_bytes)
        })
        .await
        .map_err(|error| ArtifactError::Io {
            path: "channel attachment".to_string(),
            reason: error.to_string(),
        })??;
        let source_name = source.to_string_lossy();
        let hint = fill_file_name(hint, &source_name);
        self.store_bytes(&bytes, &hint).await
    }

    /// Stream a channel download into the workspace-owned store, typing it the
    /// same way [`MediaArtifactOwner::import_channel_file`] does.
    pub async fn import_channel_response(
        &self,
        response: reqwest::Response,
        source_label: &str,
        hint: &TypeHint<'_>,
        max_bytes: usize,
    ) -> Result<ManagedArtifact, ArtifactError> {
        if let Some(length) = response.content_length() {
            enforce_size(source_label, length, max_bytes)?;
        }
        let bytes = read_response_bounded(response, source_label, max_bytes).await?;
        self.store_bytes(&bytes, hint).await
    }

    async fn store_bytes(&self, bytes: &[u8], hint: &TypeHint<'_>) -> Result<ManagedArtifact, ArtifactError> {
        tokio::fs::create_dir_all(&self.artifact_dir)
            .await
            .map_err(|error| io_error(&self.artifact_dir, error))?;
        let resolved = crate::media::type_id::resolve(hint, bytes);
        let extension = sanitize_extension(&resolved.extension);
        let path = self
            .artifact_dir
            .join(format!("{}.{}", uuid::Uuid::new_v4(), extension));
        let mut options = tokio::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options.open(&path).await.map_err(|error| io_error(&path, error))?;
        if let Err(error) = file.write_all(bytes).await {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(io_error(&path, error));
        }
        if let Err(error) = file.flush().await {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(io_error(&path, error));
        }
        drop(file);

        let record = ArtifactRecord {
            path: path.clone(),
            size_bytes: bytes.len() as u64,
            created_at: SystemTime::now(),
        };
        let mut records = self.records.lock().await;
        records.push_back(record);
        cleanup_records(&mut records).await;
        Ok(ManagedArtifact {
            path,
            size_bytes: bytes.len() as u64,
            category: resolved.category,
            extension,
            mime: resolved.mime,
        })
    }
}

/// Add `file_name` to a hint that does not already carry one.
///
/// Channels pass the platform-supplied file name when they have one; otherwise
/// the local path is the only naming signal available.
fn fill_file_name<'a>(hint: &TypeHint<'a>, file_name: &'a str) -> TypeHint<'a> {
    if hint.has_file_name() {
        *hint
    } else {
        hint.with_file_name(file_name)
    }
}

#[derive(Debug)]
struct RemoteTarget {
    host: String,
    addrs: Vec<std::net::SocketAddr>,
}

async fn prepare_remote_target(url: &reqwest::Url) -> Result<RemoteTarget, ArtifactError> {
    if url.as_str().len() > MAX_URL_BYTES || !matches!(url.scheme(), "http" | "https") {
        return Err(ArtifactError::InvalidUrl(url.to_string()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ArtifactError::InvalidUrl(
            "credentials in media URLs are forbidden".to_string(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| ArtifactError::InvalidUrl("missing host".to_string()))?
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    // At Full (the call's or turn's level) private, loopback and link-local
    // destinations are reachable; unspecified and multicast never are.
    let full = crate::tools::http_request::call_is_full();
    let blocked_host = if full {
        crate::tools::http_request::is_unroutable_host(&host)
    } else {
        crate::tools::http_request::is_private_or_local_host(&host)
    };
    if blocked_host {
        return Err(ArtifactError::SsrfBlocked {
            url: url.to_string(),
            host,
        });
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| ArtifactError::InvalidUrl("missing port".to_string()))?;
    let addrs = crate::tools::http_request::lookup_host(&host, port)
        .await
        .map_err(|error| ArtifactError::RemoteFailed {
            url: url.to_string(),
            reason: format!("DNS resolution failed: {error}"),
        })?;
    if addrs.is_empty()
        || addrs.iter().any(|addr| {
            if full {
                crate::tools::http_request::is_unroutable_ip(addr.ip())
            } else {
                crate::tools::http_request::is_private_or_local_host(&addr.ip().to_string())
            }
        })
    {
        return Err(ArtifactError::SsrfBlocked {
            url: url.to_string(),
            host,
        });
    }
    Ok(RemoteTarget { host, addrs })
}

pub(crate) async fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ArtifactError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|error| io_error(path, error))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| io_error(path, error))?;
    enforce_size(&path.display().to_string(), bytes.len() as u64, max_bytes)?;
    Ok(bytes)
}

async fn read_workspace_source_bounded(
    workspace_dir: &Path,
    source: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, PathBuf), ArtifactError> {
    let workspace_dir = workspace_dir.to_path_buf();
    let source = source.to_string();
    let source_label = source.clone();
    crate::runtime::blocking::spawn_blocking(move || {
        #[cfg(unix)]
        {
            read_workspace_source_bounded_unix(&workspace_dir, &source, max_bytes)
        }
        #[cfg(not(unix))]
        {
            let requested = Path::new(&source);
            let joined = if requested.is_absolute() {
                requested.to_path_buf()
            } else {
                workspace_dir.join(requested)
            };
            let resolved = joined
                .canonicalize()
                .map_err(|_| ArtifactError::InvalidLocalFile(source.clone()))?;
            if !resolved.starts_with(&workspace_dir) {
                return Err(ArtifactError::OutsideWorkspace(source));
            }
            let bytes = read_local_file_no_follow_bounded(&resolved, max_bytes)?;
            Ok((bytes, resolved))
        }
    })
    .await
    .map_err(|error| ArtifactError::Io {
        path: source_label,
        reason: error.to_string(),
    })?
}

fn read_local_file_no_follow_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ArtifactError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path).map_err(|error| io_error(path, error))?;
    read_open_file_bounded(file, path, max_bytes)
}

fn read_open_file_bounded(
    file: std::fs::File,
    display_path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, ArtifactError> {
    use std::io::Read;
    let metadata = file.metadata().map_err(|error| io_error(display_path, error))?;
    if !metadata.is_file() {
        return Err(ArtifactError::InvalidLocalFile(display_path.display().to_string()));
    }
    enforce_size(&display_path.display().to_string(), metadata.len(), max_bytes)?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error(display_path, error))?;
    enforce_size(&display_path.display().to_string(), bytes.len() as u64, max_bytes)?;
    Ok(bytes)
}

#[cfg(unix)]
fn read_workspace_source_bounded_unix(
    workspace_dir: &Path,
    source: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, PathBuf), ArtifactError> {
    use std::ffi::OsString;
    use std::os::unix::fs::OpenOptionsExt;

    let requested = Path::new(source);
    let relative = if requested.is_absolute() {
        match requested.strip_prefix(workspace_dir) {
            Ok(relative) => relative.to_path_buf(),
            Err(_) => canonicalize_source_parent(requested)?
                .strip_prefix(workspace_dir)
                .map(Path::to_path_buf)
                .map_err(|_| ArtifactError::OutsideWorkspace(source.to_string()))?,
        }
    } else {
        requested.to_path_buf()
    };
    let mut components = Vec::<OsString>::new();
    let mut normalized = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(value) => {
                components.push(value.to_os_string());
                normalized.push(value);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ArtifactError::OutsideWorkspace(source.to_string()));
            }
        }
    }
    let (file_name, parents) = components
        .split_last()
        .ok_or_else(|| ArtifactError::InvalidLocalFile(source.to_string()))?;
    let mut root_options = std::fs::OpenOptions::new();
    root_options
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let mut parent = root_options
        .open(workspace_dir)
        .map_err(|error| io_error(workspace_dir, error))?;
    for component in parents {
        parent = rustix::fs::openat(
            &parent,
            component,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map(std::fs::File::from)
        .map_err(|error| io_error(&workspace_dir.join(&normalized), std::io::Error::from(error)))?;
    }
    let file = rustix::fs::openat(
        &parent,
        file_name,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(|error| io_error(&workspace_dir.join(&normalized), std::io::Error::from(error)))?;
    let display_path = workspace_dir.join(normalized);
    let bytes = read_open_file_bounded(file, &display_path, max_bytes)?;
    Ok((bytes, display_path))
}

/// Canonicalize the ancestors of an absolute source while preserving its final
/// component.  This accepts platform aliases such as macOS `/var` and
/// `/private/var` without following a final-file symlink: `openat` below still
/// uses `O_NOFOLLOW`, which preserves the admission race protection.
#[cfg(unix)]
fn canonicalize_source_parent(path: &Path) -> Result<PathBuf, ArtifactError> {
    use std::ffi::OsString;

    let leaf = path
        .file_name()
        .map(OsString::from)
        .ok_or_else(|| ArtifactError::InvalidLocalFile(path.display().to_string()))?;
    let mut parent = path
        .parent()
        .ok_or_else(|| ArtifactError::InvalidLocalFile(path.display().to_string()))?;
    let mut missing = Vec::new();
    while parent.canonicalize().is_err() {
        let name = parent
            .file_name()
            .map(OsString::from)
            .ok_or_else(|| ArtifactError::InvalidLocalFile(path.display().to_string()))?;
        missing.push(name);
        parent = parent
            .parent()
            .ok_or_else(|| ArtifactError::InvalidLocalFile(path.display().to_string()))?;
    }

    let mut resolved = parent.canonicalize().map_err(|error| io_error(parent, error))?;
    while let Some(segment) = missing.pop() {
        resolved.push(segment);
    }
    resolved.push(leaf);
    Ok(resolved)
}

pub(crate) async fn read_response_bounded(
    response: reqwest::Response,
    source: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, ArtifactError> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| ArtifactError::RemoteFailed {
            url: source.to_string(),
            reason: error.to_string(),
        })?;
        let next_len = bytes.len().saturating_add(chunk.len());
        enforce_size(source, next_len as u64, max_bytes)?;
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn cleanup_records(records: &mut VecDeque<ArtifactRecord>) {
    let now = SystemTime::now();
    loop {
        let total_bytes = records.iter().map(|record| record.size_bytes).sum::<u64>();
        let remove = records.front().is_some_and(|record| {
            records.len() > MAX_MANAGED_ARTIFACTS
                || total_bytes > MAX_MANAGED_BYTES
                || now
                    .duration_since(record.created_at)
                    .is_ok_and(|age| age > ARTIFACT_TTL)
        });
        if !remove {
            break;
        }
        if let Some(record) = records.pop_front() {
            let _ = tokio::fs::remove_file(record.path).await;
        }
    }
}

fn enforce_size(source: &str, actual_bytes: u64, max_bytes: usize) -> Result<(), ArtifactError> {
    if actual_bytes > max_bytes as u64 {
        return Err(too_large(source, actual_bytes, max_bytes));
    }
    Ok(())
}

fn too_large(source: &str, actual_bytes: u64, max_bytes: usize) -> ArtifactError {
    ArtifactError::TooLarge {
        input: source.to_string(),
        actual_bytes,
        max_bytes: max_bytes as u64,
    }
}

fn sanitize_extension(extension: &str) -> String {
    let value = extension
        .trim_start_matches('.')
        .chars()
        .filter(|value| value.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    if value.is_empty() { "bin".to_string() } else { value }
}

fn trusted_attachment_roots() -> &'static RegistryMutex<Vec<PathBuf>> {
    static TRUSTED_ATTACHMENT_ROOTS: OnceLock<RegistryMutex<Vec<PathBuf>>> = OnceLock::new();
    TRUSTED_ATTACHMENT_ROOTS.get_or_init(|| RegistryMutex::new(Vec::new()))
}

fn push_unique_path(list: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !list.iter().any(|existing| existing == &candidate) {
        list.push(candidate);
    }
}

fn io_error(path: &Path, error: std::io::Error) -> ArtifactError {
    ArtifactError::Io {
        path: path.display().to_string(),
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_has_one_artifact_owner() {
        let temp = tempfile::tempdir().unwrap();
        let first = MediaArtifactOwner::for_workspace(temp.path());
        let second = MediaArtifactOwner::for_workspace(temp.path());
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn local_source_is_workspace_bounded_and_stream_limited() {
        let temp = tempfile::tempdir().unwrap();
        let owner = MediaArtifactOwner::for_workspace(temp.path());
        std::fs::write(temp.path().join("ok.png"), [1_u8, 2, 3]).unwrap();
        let loaded = owner.load("ok.png", 3, false).await.unwrap();
        assert_eq!(loaded.bytes, [1, 2, 3]);

        let outside = tempfile::NamedTempFile::new().unwrap();
        let error = owner
            .load(outside.path().to_str().unwrap(), 10, false)
            .await
            .unwrap_err();
        assert!(matches!(error, ArtifactError::OutsideWorkspace(_)));

        let error = owner.load("ok.png", 2, false).await.unwrap_err();
        assert!(matches!(error, ArtifactError::TooLarge { .. }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn workspace_path_swap_cannot_escape_after_admission() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let owner = MediaArtifactOwner::for_workspace(temp.path());
        let source = temp.path().join("source.wav");
        let outside_file = outside.path().join("secret.wav");
        std::fs::write(&source, b"workspace-audio").unwrap();
        std::fs::write(&outside_file, b"outside-secret").unwrap();

        let admitted = owner.admit_workspace_file(source.to_str().unwrap(), 64).await.unwrap();
        std::fs::remove_file(&source).unwrap();
        symlink(&outside_file, &source).unwrap();

        assert_eq!(std::fs::read(admitted).unwrap(), b"workspace-audio");
        let error = owner.load(source.to_str().unwrap(), 64, false).await.unwrap_err();
        assert!(matches!(
            error,
            ArtifactError::Io { .. } | ArtifactError::InvalidLocalFile(_)
        ));
    }

    #[test]
    fn data_uri_rejects_before_large_decode() {
        let temp = tempfile::tempdir().unwrap();
        let owner = MediaArtifactOwner::for_workspace(temp.path());
        let source = format!("data:image/png;base64,{}", "A".repeat(4096));
        let error = owner.decode_data_uri(&source, 32).unwrap_err();
        assert!(matches!(error, ArtifactError::TooLarge { .. }));
    }

    /// B2f F-6, RED before: a remote media host was resolved through the
    /// system resolver, so this test asked live DNS. After: the test
    /// resolver answers, and a name outside its table fails without a
    /// network lookup.
    #[tokio::test]
    async fn remote_target_resolution_never_uses_live_dns_in_tests() {
        let url = reqwest::Url::parse("https://unlisted.test/a.png").unwrap();
        let error = prepare_remote_target(&url).await.unwrap_err();
        assert!(
            matches!(&error, ArtifactError::RemoteFailed { reason, .. } if reason.contains("test resolver")),
            "{error:?}"
        );
        let url = reqwest::Url::parse("https://example.com/a.png").unwrap();
        let target = prepare_remote_target(&url).await.unwrap();
        assert_eq!(target.addrs.len(), 1);
    }

    #[tokio::test]
    async fn every_remote_target_applies_ssrf_policy() {
        for raw in [
            "http://127.0.0.1/a.png",
            "http://169.254.169.254/meta",
            "http://[::1]/a.png",
        ] {
            let url = reqwest::Url::parse(raw).unwrap();
            let error = prepare_remote_target(&url).await.unwrap_err();
            assert!(matches!(error, ArtifactError::SsrfBlocked { .. }));
        }
    }

    #[tokio::test]
    async fn managed_import_is_workspace_owned_and_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let owner = MediaArtifactOwner::for_workspace(temp.path());
        let source = temp.path().join("channel.dat");
        std::fs::write(&source, [7_u8; 16]).unwrap();
        let hint = TypeHint::new();
        let artifact = owner.import_channel_file(&source, &hint, 16).await.unwrap();
        assert!(artifact.path.starts_with(owner.artifact_dir()));
        assert_eq!(artifact.size_bytes, 16);
        assert_eq!(std::fs::read(&artifact.path).unwrap(), [7_u8; 16]);
        // Unrecognised bytes keep the source file's own suffix rather than
        // being rewritten to `bin`.
        assert_eq!(artifact.extension, "dat");
        assert_eq!(artifact.category, MediaCategory::Other);
    }

    /// A channel that supplies no MIME and a misleading `.jfif` name still gets
    /// a `.jpg` artifact, because the stored bytes decide the extension.
    #[tokio::test]
    async fn managed_import_types_the_file_from_its_content() {
        let temp = tempfile::tempdir().unwrap();
        let owner = MediaArtifactOwner::for_workspace(temp.path());
        let source = temp.path().join("message-3AE3C082.jfif");
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        jpeg.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        std::fs::write(&source, &jpeg).unwrap();

        let hint = TypeHint::new().with_mime("");
        let artifact = owner.import_channel_file(&source, &hint, 4096).await.unwrap();
        assert_eq!(artifact.path.extension().and_then(|value| value.to_str()), Some("jpg"));
        assert_eq!(artifact.extension, "jpg");
        assert_eq!(artifact.category, MediaCategory::Image);
    }
}
