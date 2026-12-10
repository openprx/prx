//! Unix socket lifecycle for the ramflux bridge.
//!
//! The socket is bound inside a directory this process owns at mode `0700`,
//! then chmod'd to `0600`. Startup checks the directory entry: owner uid must
//! be this process, mode must be `0600`, and the path must not be a symlink.
//! Accept checks the peer uid and refuses a mismatch. `fstat` confirms the
//! listener fd is a socket. A second concurrent connection is rejected.
//! Frames are newline-delimited and read at any size: the only peer is the
//! same-uid, single, accepted connection.

#[cfg(unix)]
use super::protocol::{self, RpcErrorBody, RpcId};
#[cfg(unix)]
use super::{Inner, inbound};
use std::io;
#[cfg(unix)]
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;

pub const PING_FRESH_MS: u64 = 30_000;

/// Whether a ping timestamp is still inside the liveness window.
#[must_use]
pub const fn ping_is_fresh(last_ping_ms: u64, now_ms: u64) -> bool {
    last_ping_ms != 0 && now_ms.saturating_sub(last_ping_ms) <= PING_FRESH_MS
}

#[derive(Debug, thiserror::Error)]
pub enum SocketError {
    #[error("socket path is a symlink: {0}")]
    Symlink(PathBuf),
    #[error("socket mode is {mode:o} (directory entry {path_mode:o}), expected 0600: {path}")]
    Mode { path: PathBuf, mode: u32, path_mode: u32 },
    #[error("socket owner uid {owner} does not match process uid {own}: {path}")]
    Owner { path: PathBuf, owner: u32, own: u32 },
    #[error("socket path is not a unix socket: {0}")]
    NotSocket(PathBuf),
    #[error("frame ended before a newline")]
    Truncated,
    #[error("directory mode is {mode:o}, expected 0700: {path}")]
    DirMode { path: PathBuf, mode: u32 },
    #[error("peer uid {peer} does not match process uid {own}")]
    Peer { peer: u32, own: u32 },
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// What `prx doctor` can say about the socket path before the listener starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionCheck {
    Absent,
    Ok,
    Symlink,
    BadMode(u32),
    BadOwner { owner: u32, own: u32 },
    NotSocket,
    Io(String),
}

impl PermissionCheck {
    #[must_use]
    pub fn report(&self) -> String {
        match self {
            Self::Absent => "absent (will be created as 0600)".to_string(),
            Self::Ok => "ok (0600, owner matches)".to_string(),
            Self::Symlink => "refused: symlink".to_string(),
            Self::BadMode(mode) => format!("refused: mode {mode:o}"),
            Self::BadOwner { owner, own } => format!("refused: owner uid {owner}, process uid {own}"),
            Self::NotSocket => "refused: not a socket".to_string(),
            Self::Io(error) => format!("refused: {error}"),
        }
    }
}

/// Inspect a path without creating it.
#[must_use]
pub fn inspect(path: &Path) -> PermissionCheck {
    #[cfg(unix)]
    {
        inspect_unix(path)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        PermissionCheck::Io("ramflux channel requires a unix domain socket".to_string())
    }
}

/// Bind the listener or refuse a path that fails the ownership checks.
///
/// # Errors
///
/// Returns [`SocketError`] when the path is a symlink, has the wrong mode or
/// owner, or the bind fails.
#[cfg(unix)]
pub fn bind(path: &Path) -> Result<tokio::net::UnixListener, SocketError> {
    bind_unix(path)
}

/// Longest Unix socket path, in bytes, that `bind` accepts: `sun_path`
/// less its terminating NUL (104 bytes on macOS, 108 on Linux).
#[cfg(target_os = "macos")]
pub const MAX_SOCKET_PATH_BYTES: usize = 103;
/// Longest Unix socket path, in bytes, that `bind` accepts: `sun_path`
/// less its terminating NUL (104 bytes on macOS, 108 on Linux).
#[cfg(not(target_os = "macos"))]
pub const MAX_SOCKET_PATH_BYTES: usize = 107;

/// The path's length in bytes when it is over [`MAX_SOCKET_PATH_BYTES`].
#[must_use]
pub fn path_too_long(path: &Path) -> Option<usize> {
    let length = path.as_os_str().len();
    (length > MAX_SOCKET_PATH_BYTES).then_some(length)
}

/// Remove the sockets in `run_dir` that no configured account owns any more:
/// only this user's own 0600 sockets named `*.sock` that are not in `keep`.
/// Anything else in the directory is left alone. Failures are logged.
pub fn remove_stale_sockets(run_dir: &Path, keep: &[PathBuf]) {
    #[cfg(unix)]
    {
        let Ok(entries) = std::fs::read_dir(run_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "sock") || keep.contains(&path) {
                continue;
            }
            if matches!(classify_existing(&path), Ok(Existing::Reusable)) {
                if let Err(error) = std::fs::remove_file(&path) {
                    tracing::warn!(%error, "stale ramflux socket was not removed");
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (run_dir, keep);
    }
}

/// Accept one connection at a time until shutdown, then unlink the socket
/// file if it is still this listener's own (a later instance may have bound
/// a new socket at the same path).
#[cfg(unix)]
pub async fn accept_loop(inner: Arc<Inner>, listener: tokio::net::UnixListener) {
    accept_until_shutdown(&inner, &listener).await;
    unlink_own_socket(&listener, &inner.socket_path);
}

#[cfg(unix)]
fn unlink_own_socket(listener: &tokio::net::UnixListener, path: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(stat) = rustix::fs::fstat(listener) else {
        return;
    };
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    // The width of `st_dev` differs by target (`u64` on Linux, `i32` on macOS):
    // the checked conversion is a no-op on one target and needed on the other.
    #[allow(clippy::useless_conversion)]
    let same_dev = u64::try_from(stat.st_dev).is_ok_and(|dev| dev == meta.dev());
    #[allow(clippy::useless_conversion)]
    let same_ino = u64::try_from(stat.st_ino).is_ok_and(|ino| ino == meta.ino());
    if same_dev && same_ino {
        if let Err(error) = std::fs::remove_file(path) {
            tracing::warn!(%error, "ramflux socket was not unlinked at shutdown");
        }
    }
}

#[cfg(unix)]
async fn accept_until_shutdown(inner: &Arc<Inner>, listener: &tokio::net::UnixListener) {
    loop {
        tokio::select! {
            () = inner.shutdown.cancelled() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        #[cfg(unix)]
                        if let Err(error) = peer_matches(inner, &stream) {
                            tracing::warn!(error = %error, "ramflux peer uid refused");
                            reject_peer(stream).await;
                            continue;
                        }
                        if !inner.try_claim_connection() {
                            reject_second(stream).await;
                            continue;
                        }
                        super::awareness::sync_bridge_state(
                            inner,
                            super::awareness::BridgeStateHint::Accepted,
                        );
                        let session = Arc::clone(inner);
                        tokio::spawn(async move {
                            if let Err(error) = connection(Arc::clone(&session), stream).await {
                                tracing::warn!(error = %error, "ramflux connection ended");
                            }
                            session.release_connection();
                        });
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "ramflux accept failed");
                        if inner.shutdown.is_cancelled() {
                            break;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
async fn reject_peer(mut stream: UnixStream) {
    let body = protocol::encode_null_error(-32006, "peer uid refused");
    if !body.is_empty() {
        let _ = stream.write_all(&body).await;
        let _ = stream.write_all(b"\n").await;
    }
}

#[cfg(unix)]
async fn reject_second(mut stream: UnixStream) {
    let error = RpcErrorBody::new(-32004, "second bridge connection rejected");
    let id = RpcId::Number(0);
    if let Ok(body) = protocol::encode_error(&id, &error) {
        let _ = stream.write_all(&body).await;
        let _ = stream.write_all(b"\n").await;
    }
    tracing::warn!("rejected a second ramflux bridge connection");
}

#[cfg(unix)]
async fn connection(inner: Arc<Inner>, stream: UnixStream) -> Result<(), SocketError> {
    let (read, mut write) = stream.into_split();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    inner.rpc.set_writer(tx);
    let writer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if write.write_all(&frame).await.is_err()
                || write.write_all(b"\n").await.is_err()
                || write.flush().await.is_err()
            {
                break;
            }
        }
    });
    let mut reader = BufReader::new(read);
    loop {
        tokio::select! {
            () = inner.shutdown.cancelled() => break,
            frame = read_frame(&mut reader) => {
                match frame {
                    Ok(Some(bytes)) => {
                        if let Err(error) = inbound::on_frame(&inner, &bytes).await {
                            if matches!(error, inbound::InboundError::HelloRefused(_)) {
                                // The answer is queued; the writer drains it below.
                                tracing::warn!(error = %error, "ramflux connection closed after a refused hello");
                                break;
                            }
                            tracing::debug!(error = %error, bytes = bytes.len(), "ramflux frame was not applied");
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let (code, message) = match &error {
                            SocketError::Truncated => (-32700, "truncated frame"),
                            _ => (-32700, "frame read failed"),
                        };
                        inner.rpc.emit_null_error(code, message).await;
                        tracing::warn!(error = %error, "ramflux frame read failed");
                        break;
                    }
                }
            }
        }
    }
    // Snapshot lost turns before releasing RPC waiters: their guards may
    // otherwise unbind before reconnect status can be recorded.
    inner.on_bridge_lost();
    inner.rpc.clear_writer();
    inner.writer_ready.store(false, Ordering::Release);
    super::awareness::sync_bridge_state(&inner, super::awareness::BridgeStateHint::BridgeLost);
    // Queued frames, including the error for a truncated read,
    // have to reach the socket before this task ends. Abort only if the peer
    // never accepts them.
    let abort = writer.abort_handle();
    if tokio::time::timeout(std::time::Duration::from_secs(1), writer)
        .await
        .is_err()
    {
        abort.abort();
    }
    Ok(())
}

#[cfg(unix)]
async fn read_frame<R>(read: &mut R) -> Result<Option<Vec<u8>>, SocketError>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut buf = Vec::new();
    loop {
        let available = read.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(SocketError::Truncated);
        }
        if let Some(pos) = available.iter().position(|byte| *byte == b'\n') {
            let line = available
                .get(..pos)
                .ok_or_else(|| SocketError::Invalid("frame split failed".to_string()))?;
            buf.extend_from_slice(line);
            read.consume(pos.saturating_add(1));
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(buf));
        }
        let n = available.len();
        buf.extend_from_slice(available);
        read.consume(n);
    }
}

#[must_use]
pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(unix)]
fn inspect_unix(path: &Path) -> PermissionCheck {
    match classify_existing(path) {
        Ok(Existing::Absent) => PermissionCheck::Absent,
        Ok(Existing::Reusable) => PermissionCheck::Ok,
        Err(SocketError::Symlink(_)) => PermissionCheck::Symlink,
        Err(SocketError::Mode { mode, path_mode, .. }) => {
            PermissionCheck::BadMode(if path_mode == 0 { mode } else { path_mode })
        }
        Err(SocketError::Owner { owner, own, .. }) => PermissionCheck::BadOwner { owner, own },
        Err(SocketError::NotSocket(_)) => PermissionCheck::NotSocket,
        Err(error) => PermissionCheck::Io(error.to_string()),
    }
}

#[cfg(unix)]
fn bind_unix(path: &Path) -> Result<tokio::net::UnixListener, SocketError> {
    if let Some(length) = path_too_long(path) {
        return Err(SocketError::Invalid(format!(
            "socket path is {length} bytes, the Unix socket limit is {MAX_SOCKET_PATH_BYTES}"
        )));
    }
    prepare_parent(path)?;
    match classify_existing(path)? {
        Existing::Absent => {}
        Existing::Reusable => {
            std::fs::remove_file(path)?;
        }
    }
    let listener = tokio::net::UnixListener::bind(path)?;
    // macOS creates socket inodes as 0666 and rejects fchmod on them. chmod on the
    // path sets 0600. verify_listener reads that directory-entry mode.
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    verify_listener(&listener, path)?;
    Ok(listener)
}

#[cfg(unix)]
enum Existing {
    Absent,
    Reusable,
}

#[cfg(unix)]
fn classify_existing(path: &Path) -> Result<Existing, SocketError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Existing::Absent),
        Err(error) => return Err(SocketError::Io(error)),
    };
    if meta.file_type().is_symlink() {
        return Err(SocketError::Symlink(path.to_path_buf()));
    }
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::fs::MetadataExt;
    if !meta.file_type().is_socket() {
        return Err(SocketError::NotSocket(path.to_path_buf()));
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o600 {
        return Err(SocketError::Mode {
            path: path.to_path_buf(),
            mode,
            path_mode: mode,
        });
    }
    let own = own_uid();
    if meta.uid() != own {
        return Err(SocketError::Owner {
            path: path.to_path_buf(),
            owner: meta.uid(),
            own,
        });
    }
    Ok(Existing::Reusable)
}

#[cfg(unix)]
fn prepare_parent(path: &Path) -> Result<(), SocketError> {
    let Some(parent) = path.parent() else {
        return Err(SocketError::Invalid("socket path has no parent".to_string()));
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    // Each missing directory is created at mode 0700 by the mkdir itself, so
    // no other instance binding at the same time can see it open (create,
    // then chmod, left a moment at the umask's 0755 that a second instance
    // refused). An existing directory is left as it is and checked below.
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
    }
    verify_private_dir(parent)?;
    Ok(())
}

#[cfg(unix)]
fn verify_private_dir(dir: &Path) -> Result<(), SocketError> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Err(SocketError::Symlink(dir.to_path_buf()));
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o700 {
        return Err(SocketError::DirMode {
            path: dir.to_path_buf(),
            mode,
        });
    }
    let own = own_uid();
    if meta.uid() != own {
        return Err(SocketError::Owner {
            path: dir.to_path_buf(),
            owner: meta.uid(),
            own,
        });
    }
    Ok(())
}

#[cfg(unix)]
fn peer_matches(inner: &Inner, stream: &UnixStream) -> Result<(), SocketError> {
    let peer = peer_uid(stream)?;
    let own = inner.expected_peer.lock().unwrap_or_else(own_uid);
    if peer != own {
        return Err(SocketError::Peer { peer, own });
    }
    Ok(())
}

#[cfg(unix)]
fn peer_uid(stream: &UnixStream) -> Result<u32, SocketError> {
    let cred = stream.peer_cred()?;
    Ok(cred.uid())
}

#[cfg(unix)]
fn verify_listener(listener: &tokio::net::UnixListener, path: &Path) -> Result<(), SocketError> {
    use std::os::unix::fs::MetadataExt;
    let stat = rustix::fs::fstat(listener).map_err(std::io::Error::from)?;
    let kind = rustix::fs::FileType::from_raw_mode(stat.st_mode);
    if kind != rustix::fs::FileType::Socket {
        return Err(SocketError::NotSocket(path.to_path_buf()));
    }
    // `fstat` confirms this fd is the socket inode. On macOS that call keeps the
    // mode from bind (0666) even after chmod; the directory entry is what the
    // kernel checks on connect, so the mode gate uses it once the inode matches.
    let path_meta = std::fs::symlink_metadata(path)?;
    if path_meta.file_type().is_symlink() {
        return Err(SocketError::Symlink(path.to_path_buf()));
    }
    let path_mode = path_meta.mode() & 0o777;
    if path_mode != 0o600 {
        return Err(SocketError::Mode {
            path: path.to_path_buf(),
            mode: permission_bits(stat.st_mode),
            path_mode,
        });
    }
    let own = own_uid();
    let owner = uid_to_u32(stat.st_uid);
    if owner != own {
        return Err(SocketError::Owner {
            path: path.to_path_buf(),
            owner,
            own,
        });
    }
    Ok(())
}

#[cfg(unix)]
fn permission_bits(st_mode: rustix::fs::RawMode) -> u32 {
    let mode = rustix::fs::Mode::from_raw_mode(st_mode);
    // `mode_t` is `u16` on macOS and `u32` on Linux. Widen first, then mask.
    let bits = u64::from(mode.bits()) & 0o777;
    u32::try_from(bits).unwrap_or(0)
}

#[cfg(unix)]
fn own_uid() -> u32 {
    uid_to_u32(rustix::process::getuid().as_raw())
}

#[cfg(unix)]
fn uid_to_u32(raw: impl Into<u64>) -> u32 {
    u32::try_from(raw.into()).unwrap_or(u32::MAX)
}
