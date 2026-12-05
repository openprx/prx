//! Descriptor-relative owner document storage. Never follows symbolic links.
use super::{
    AppState, authorize_operator_mutation,
    prompts::{ApiError, error},
};
use crate::security::policy::ResourceRiskLevel;
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::Value;
#[cfg(unix)]
use serde_json::json;
use std::path::Path;

const MAX_WRITE: usize = 2 * 1024 * 1024;
#[derive(Deserialize)]
pub(super) struct FileQuery {
    path: String,
}
#[derive(Deserialize)]
pub(super) struct FileWrite {
    path: String,
    content: String,
}
fn invalid() -> ApiError {
    error(StatusCode::BAD_REQUEST, "Invalid owner file path or type")
}
fn safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('.')
        && !s.ends_with('.')
        && !s.ends_with(' ')
        && !s.chars().any(|c| c.is_control() || matches!(c, '\\' | ':'))
        && !matches!(
            s.to_ascii_lowercase().as_str(),
            "secret" | "secrets" | "credentials" | "ssh" | "keys" | "auth"
        )
}
fn validate(path: &str) -> Result<(), ApiError> {
    if path.len() > 4096 || path.split('/').count() > 16 || !path.split('/').all(safe_segment) {
        return Err(invalid());
    }
    Ok(())
}
#[cfg(unix)]
mod disk {
    use super::{ApiError, Path, StatusCode, Value, error, invalid, json, safe_segment};
    use rustix::{
        fd::OwnedFd,
        fs::{self, AtFlags, Dir, FileType, Mode, OFlags},
        io::Errno,
    };
    use std::io::{Read, Write};
    const MAX_READ: usize = 512 * 1024;
    const FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NONBLOCK);
    fn io_error(e: Errno) -> ApiError {
        match e {
            Errno::NOENT => error(StatusCode::NOT_FOUND, "Owner file not found"),
            Errno::LOOP | Errno::NOTDIR | Errno::ISDIR => invalid(),
            _ => error(StatusCode::INTERNAL_SERVER_ERROR, "Owner file storage unavailable"),
        }
    }
    fn directory(parent: &OwnedFd, name: &str, create: bool) -> Result<OwnedFd, Errno> {
        if create {
            match fs::mkdirat(parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(e) => return Err(e),
            }
        }
        fs::openat(parent, name, FLAGS | OFlags::DIRECTORY, Mode::empty())
    }
    fn root(workspace: &Path, create: bool) -> Result<OwnedFd, Errno> {
        let workspace = fs::open(workspace, FLAGS | OFlags::DIRECTORY, Mode::empty())?;
        directory(&workspace, "owner-files", create)
    }
    fn parent<'a>(workspace: &Path, path: &'a str, create: bool) -> Result<(OwnedFd, &'a str), ApiError> {
        let mut dir = root(workspace, create).map_err(io_error)?;
        let mut segments = path.split('/').peekable();
        while let Some(s) = segments.next() {
            if segments.peek().is_none() {
                return Ok((dir, s));
            }
            dir = directory(&dir, s, create).map_err(io_error)?;
        }
        Err(invalid())
    }
    fn regular(dir: &OwnedFd, name: &str) -> Result<fs::Stat, ApiError> {
        let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io_error)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(invalid());
        }
        Ok(stat)
    }
    fn walk(
        dir: &OwnedFd,
        prefix: &str,
        depth: usize,
        remaining: &mut usize,
        result: &mut Vec<Value>,
    ) -> Result<(), ApiError> {
        for entry in Dir::read_from(dir).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            if *remaining == 0 {
                return Err(error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Owner file listing limit exceeded",
                ));
            }
            *remaining -= 1;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if !safe_segment(name) {
                continue;
            }
            let path = format!("{prefix}{name}");
            if path.len() > 4096 {
                continue;
            }
            if depth < 16 && entry.file_type() == FileType::Directory {
                if let Ok(child) = directory(dir, name, false) {
                    walk(&child, &format!("{path}/"), depth + 1, remaining, result)?;
                }
            } else if let Ok(stat) = regular(dir, name) {
                result.push(json!({"path": path, "size": stat.st_size}));
            }
        }
        Ok(())
    }
    pub(super) fn list(workspace: &Path) -> Result<Value, ApiError> {
        let dir = match root(workspace, false) {
            Ok(dir) => dir,
            Err(Errno::NOENT) => return Ok(json!([])),
            Err(e) => return Err(io_error(e)),
        };
        let mut rows = Vec::new();
        walk(&dir, "", 1, &mut 10000, &mut rows)?;
        rows.sort_by(|a, b| {
            a.get("path")
                .and_then(Value::as_str)
                .cmp(&b.get("path").and_then(Value::as_str))
        });
        Ok(json!(rows))
    }
    pub(super) fn read(workspace: &Path, path: &str) -> Result<Value, ApiError> {
        let (dir, name) = parent(workspace, path, false)?;
        regular(&dir, name)?;
        let fd = fs::openat(&dir, name, FLAGS, Mode::empty()).map_err(io_error)?;
        let stat = fs::fstat(&fd).map_err(io_error)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        std::fs::File::from(fd)
            .take(MAX_READ as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Owner file read failed"))?;
        let truncated = bytes.len() > MAX_READ;
        bytes.truncate(MAX_READ);
        let content = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(e) if truncated && e.error_len().is_none() => {
                std::str::from_utf8(bytes.get(..e.valid_up_to()).ok_or_else(invalid)?).map_err(|_| invalid())?
            }
            Err(_) => return Err(error(StatusCode::UNPROCESSABLE_ENTITY, "Owner file is not UTF-8 text")),
        };
        Ok(json!({"path": path, "content": content, "truncated": truncated}))
    }
    pub(super) fn write(workspace: &Path, path: &str, content: &str) -> Result<Value, ApiError> {
        let (dir, name) = parent(workspace, path, true)?;
        match regular(&dir, name) {
            Ok(_) => (),
            Err(e) if e.0 == StatusCode::NOT_FOUND => (),
            Err(e) => return Err(e),
        }
        let temp = format!(".write-{}", uuid::Uuid::new_v4());
        let fd = fs::openat(
            &dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(io_error)?;
        let mut file = std::fs::File::from(fd);
        let result = (|| {
            file.write_all(content.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Owner file write failed"))?;
            match regular(&dir, name) {
                Ok(_) => (),
                Err(e) if e.0 == StatusCode::NOT_FOUND => (),
                Err(e) => return Err(e),
            }
            fs::renameat(&dir, temp.as_str(), &dir, name).map_err(io_error)
        })();
        if result.is_err() {
            let _ = fs::unlinkat(&dir, temp.as_str(), AtFlags::empty());
        }
        result?;
        Ok(json!({"path": path, "size": content.len()}))
    }
    pub(super) fn remove(workspace: &Path, path: &str) -> Result<(), ApiError> {
        let (dir, name) = parent(workspace, path, false)?;
        regular(&dir, name)?;
        fs::unlinkat(&dir, name, AtFlags::empty()).map_err(io_error)
    }
}
#[cfg(not(unix))]
mod disk {
    use super::{ApiError, Path, StatusCode, Value, error};
    fn unsupported() -> ApiError {
        error(
            StatusCode::NOT_IMPLEMENTED,
            "Safe owner file storage unavailable on this platform",
        )
    }
    pub(super) fn list(_: &Path) -> Result<Value, ApiError> {
        Err(unsupported())
    }
    pub(super) fn read(_: &Path, _: &str) -> Result<Value, ApiError> {
        Err(unsupported())
    }
    pub(super) fn write(_: &Path, _: &str, _: &str) -> Result<Value, ApiError> {
        Err(unsupported())
    }
    pub(super) fn remove(_: &Path, _: &str) -> Result<(), ApiError> {
        Err(unsupported())
    }
}
pub(super) async fn list(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(disk::list(&state.config.load().workspace_dir)?))
}
pub(super) async fn read(
    State(state): State<AppState>,
    Query(query): Query<FileQuery>,
) -> Result<Json<Value>, ApiError> {
    validate(&query.path)?;
    Ok(Json(disk::read(&state.config.load().workspace_dir, &query.path)?))
}
pub(super) async fn write(State(state): State<AppState>, Json(body): Json<FileWrite>) -> Result<Json<Value>, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:owner_files:write", ResourceRiskLevel::Low)?;
    validate(&body.path)?;
    if body.content.len() > MAX_WRITE {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "Owner file size limit exceeded"));
    }
    Ok(Json(disk::write(
        &state.config.load().workspace_dir,
        &body.path,
        &body.content,
    )?))
}
pub(super) async fn remove(
    State(state): State<AppState>,
    Query(query): Query<FileQuery>,
) -> Result<StatusCode, ApiError> {
    authorize_operator_mutation(&state, "gateway_api:owner_files:delete", ResourceRiskLevel::Low)?;
    validate(&query.path)?;
    disk::remove(&state.config.load().workspace_dir, &query.path)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::test_support::serve_config;
    use super::*;
    use reqwest::Method;
    #[tokio::test]
    async fn crud_and_auth() {
        let served = serve_config(|_| {}).await;
        let list = "/api/owner-files";
        let write = "/api/owner-files/write";
        let item = json!({"path":"notes/hello.txt","content":"hello"});
        assert_eq!(served.call_anonymous(Method::GET, list, None).await.0, 401);
        assert_eq!(
            served.call_anonymous(Method::PUT, write, Some(item.clone())).await.0,
            401
        );
        assert_eq!(served.call(Method::GET, list, None).await, (200, "[]".into()));
        assert_eq!(served.call(Method::PUT, write, Some(item)).await.0, 200);
        let rows: Value = serde_json::from_str(&served.call(Method::GET, list, None).await.1).unwrap();
        assert_eq!(rows, json!([{"path":"notes/hello.txt","size":5}]));
        let preview: Value = serde_json::from_str(
            &served
                .call(Method::GET, "/api/owner-files/read?path=notes/hello.txt", None)
                .await
                .1,
        )
        .unwrap();
        assert_eq!(
            preview,
            json!({"path":"notes/hello.txt","content":"hello","truncated":false})
        );
        assert_eq!(
            served
                .call(Method::DELETE, "/api/owner-files?path=notes/hello.txt", None)
                .await
                .0,
            204
        );
        assert_eq!(served.call(Method::GET, list, None).await, (200, "[]".into()));
    }
    #[test]
    fn rejects_unsafe_paths_and_links() {
        for path in [
            "../outside",
            "/absolute",
            "a/../b",
            "a//b",
            ".env",
            "secrets/key",
            "a\\b",
        ] {
            assert!(validate(path).is_err());
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("owner-files");
        std::fs::create_dir(&root).unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "safe").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::fs::hard_link(&outside, root.join("hard")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("dirlink")).unwrap();
        for path in ["link", "hard", "dirlink/outside"] {
            assert!(disk::read(dir.path(), path).is_err());
            assert!(disk::write(dir.path(), path, "changed").is_err());
            assert!(disk::remove(dir.path(), path).is_err());
        }
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "safe");
        assert_eq!(disk::list(dir.path()).unwrap(), json!([]));
    }
    #[tokio::test]
    async fn read_only() {
        let served =
            serve_config(|config| config.autonomy.level = crate::security::policy::AutonomyLevel::ReadOnly).await;
        assert_eq!(served.call(Method::GET, "/api/owner-files", None).await.0, 200);
        assert_eq!(
            served
                .call(
                    Method::PUT,
                    "/api/owner-files/write",
                    Some(json!({"path":"note","content":"text"}))
                )
                .await
                .0,
            403
        );
    }
}
