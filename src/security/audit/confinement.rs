//! Symlink-, hardlink-, and FIFO-safe directory confinement for workspace audit files.

use std::ffi::OsStr;
use std::fs::File;
#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::path::{Component, Path, PathBuf};

/// Return the resolved target path inside `workspace_root` when `configured_rel` is a plain
/// relative path whose existing ancestor directories contain no symbolic links and stay inside
/// `workspace_root` (D-052, D-055, B2f F-3).
pub(super) fn resolve_confined_audit_file(workspace_root: &Path, configured_rel: &str) -> Option<PathBuf> {
    if configured_rel.trim().is_empty() {
        return None;
    }

    let rel_path = Path::new(configured_rel);
    let lexical_ok = rel_path
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !lexical_ok {
        return None;
    }

    #[cfg(unix)]
    if symlinked_log_directory(workspace_root, configured_rel).is_some() {
        return None;
    }

    let target = workspace_root.join(rel_path);
    let mut deepest_present = target.as_path();
    while !deepest_present.exists() && deepest_present != workspace_root {
        deepest_present = deepest_present.parent()?;
    }

    if deepest_present == workspace_root && !workspace_root.exists() {
        return Some(target);
    }

    let canon_root = workspace_root.canonicalize().ok()?;
    let canon_probe = deepest_present.canonicalize().ok()?;
    canon_probe.starts_with(&canon_root).then_some(target)
}

/// Inspect ancestor components of `configured_rel` under `workspace_root` and return the first
/// existing directory component that is a symbolic link (D-063 G-1).
#[cfg(unix)]
pub(crate) fn symlinked_log_directory(workspace_root: &Path, configured_rel: &str) -> Option<PathBuf> {
    let rel_parent = Path::new(configured_rel).parent()?;
    let mut cursor = workspace_root.to_path_buf();

    for part in rel_parent.components() {
        match part {
            Component::Normal(seg) => cursor.push(seg),
            Component::CurDir => continue,
            _ => return None,
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => return Some(cursor),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

pub(super) enum ConfinedOpenError {
    EscapedBoundary,
    SystemIo(std::io::Error),
}

#[cfg(unix)]
#[derive(Debug)]
struct IrregularAuditTarget;

#[cfg(unix)]
impl std::fmt::Display for IrregularAuditTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("audit target is not a single-link regular file")
    }
}

#[cfg(unix)]
impl std::error::Error for IrregularAuditTarget {}

pub(super) fn indicates_boundary_violation(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(libc::ELOOP) || err.get_ref().is_some_and(|cause| cause.is::<IrregularAuditTarget>())
    }
    #[cfg(not(unix))]
    {
        err.kind() == std::io::ErrorKind::InvalidInput
    }
}

/// Directory handle opened step-by-step with `O_NOFOLLOW` on Unix so middle-directory
/// swaps cannot redirect audit writes outside `workspace_root` (INT-2B AUDIT-SIGN, D-056).
#[cfg(unix)]
pub(super) struct ConfinedAuditDir {
    fd: std::os::fd::OwnedFd,
}

#[cfg(unix)]
impl ConfinedAuditDir {
    pub(super) fn open_parent(workspace_root: &Path, full_target: &Path) -> Result<Self, ConfinedOpenError> {
        use rustix::fs::{Mode, OFlags};

        let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let rel = full_target
            .strip_prefix(workspace_root)
            .map_err(|_| ConfinedOpenError::EscapedBoundary)?;

        let mut normal_parts = Vec::<&OsStr>::new();
        for part in rel.components() {
            match part {
                Component::Normal(seg) => normal_parts.push(seg),
                Component::CurDir => {}
                _ => return Err(ConfinedOpenError::EscapedBoundary),
            }
        }

        let Some((_leaf_name, ancestor_segments)) = normal_parts.split_last() else {
            return Err(ConfinedOpenError::EscapedBoundary);
        };

        let mut current_fd = rustix::fs::open(workspace_root, dir_flags, Mode::empty())
            .map_err(|errno| ConfinedOpenError::SystemIo(errno.into()))?;

        for seg in ancestor_segments {
            current_fd = rustix::fs::openat(&current_fd, *seg, dir_flags | OFlags::NOFOLLOW, Mode::empty()).map_err(
                |errno| {
                    if matches!(errno, rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) {
                        ConfinedOpenError::EscapedBoundary
                    } else {
                        ConfinedOpenError::SystemIo(errno.into())
                    }
                },
            )?;
        }

        Ok(Self { fd: current_fd })
    }

    fn open_verified_regular(&self, leaf: &OsStr, access_flags: rustix::fs::OFlags) -> std::io::Result<File> {
        use rustix::fs::{FileType, Mode, OFlags};

        let create_perms = Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH;
        let combined = access_flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;

        let opened = rustix::fs::openat(&self.fd, leaf, combined, create_perms).map_err(|errno| {
            if errno == rustix::io::Errno::NXIO {
                std::io::Error::other(IrregularAuditTarget)
            } else {
                errno.into()
            }
        })?;

        let meta = rustix::fs::fstat(&opened)?;
        if FileType::from_raw_mode(meta.st_mode) != FileType::RegularFile || meta.st_nlink != 1 {
            return Err(std::io::Error::other(IrregularAuditTarget));
        }

        Ok(File::from(opened))
    }

    pub(super) fn open_sidecar_lock(&self, leaf: &OsStr) -> std::io::Result<File> {
        let mut sidecar = leaf.to_os_string();
        sidecar.push(".lock");
        self.open_verified_regular(&sidecar, rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CREATE)
    }

    pub(super) fn open_append_log(&self, leaf: &OsStr) -> std::io::Result<File> {
        use rustix::fs::OFlags;
        self.open_verified_regular(leaf, OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE)
    }

    pub(super) fn probe_regular_bytes(&self, leaf: &OsStr) -> Option<u64> {
        let meta = rustix::fs::statat(&self.fd, leaf, rustix::fs::AtFlags::SYMLINK_NOFOLLOW).ok()?;
        (rustix::fs::FileType::from_raw_mode(meta.st_mode) == rustix::fs::FileType::RegularFile)
            .then(|| u64::try_from(meta.st_size).unwrap_or_default())
    }

    pub(super) fn rename_entry(&self, src_leaf: &OsStr, dst_leaf: &OsStr) -> std::io::Result<()> {
        Ok(rustix::fs::renameat(&self.fd, src_leaf, &self.fd, dst_leaf)?)
    }
}

#[cfg(not(unix))]
pub(super) struct ConfinedAuditDir {
    resolved_dir: PathBuf,
}

#[cfg(not(unix))]
impl ConfinedAuditDir {
    pub(super) fn open_parent(workspace_root: &Path, full_target: &Path) -> Result<Self, ConfinedOpenError> {
        let Some(parent_dir) = full_target.parent() else {
            return Err(ConfinedOpenError::EscapedBoundary);
        };
        let canon_root = workspace_root.canonicalize().map_err(ConfinedOpenError::SystemIo)?;
        let canon_parent = parent_dir.canonicalize().map_err(ConfinedOpenError::SystemIo)?;
        if canon_parent.starts_with(&canon_root) {
            Ok(Self {
                resolved_dir: canon_parent,
            })
        } else {
            Err(ConfinedOpenError::EscapedBoundary)
        }
    }

    fn open_checked(&self, leaf: &OsStr, opts: &mut OpenOptions) -> std::io::Result<File> {
        let candidate = self.resolved_dir.join(leaf);
        if std::fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "audit file cannot be a symbolic link",
            ));
        }
        opts.open(candidate)
    }

    pub(super) fn open_sidecar_lock(&self, leaf: &OsStr) -> std::io::Result<File> {
        let mut sidecar = leaf.to_os_string();
        sidecar.push(".lock");
        self.open_checked(
            &sidecar,
            OpenOptions::new().create(true).truncate(false).read(true).write(true),
        )
    }

    pub(super) fn open_append_log(&self, leaf: &OsStr) -> std::io::Result<File> {
        self.open_checked(leaf, OpenOptions::new().create(true).append(true))
    }

    pub(super) fn probe_regular_bytes(&self, leaf: &OsStr) -> Option<u64> {
        std::fs::symlink_metadata(self.resolved_dir.join(leaf))
            .ok()
            .filter(std::fs::Metadata::is_file)
            .map(|m| m.len())
    }

    pub(super) fn rename_entry(&self, src_leaf: &OsStr, dst_leaf: &OsStr) -> std::io::Result<()> {
        std::fs::rename(self.resolved_dir.join(src_leaf), self.resolved_dir.join(dst_leaf))
    }
}
