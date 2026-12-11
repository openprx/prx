//! L4 Trusted Computing Base (TCB) immutable kernel hash freeze.
//!
//! Establishes a cryptographic SHA-256 freeze boundary around PRX's security gates,
//! config transaction kernel (`CAUSAL_POLICY_WRITERS`), skill lifecycle publication/review
//! gates, `xin/coord` Stage 4 QA gate, workspace control hooks, and the running binary.
//!
//! Before any L1/L2/L3 self-evolution mutation executes, [`enforce_tcb_for_workspace`] and
//! [`verify_mutation_target_outside_tcb`] verify in fail-closed mode that:
//! 1. If a workspace TCB seal (`<workspace>/self/tcb/freeze_seal.json`) is present, its
//!    private file permissions (`0700` dir / `0600` file on Unix), running binary digest,
//!    sealed source-tree TCB digests, and workspace control-file states match bit-for-bit.
//! 2. No automated RSI mutation target points inside any TCB-protected directory or file.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Schema version of `<workspace>/self/tcb/freeze_seal.json`.
pub const TCB_SEAL_SCHEMA_VERSION: u32 = 1;

const TCB_SEAL_DOMAIN: &[u8] = b"prx-l4-tcb-seal\0";
const TCB_EMPTY_ABSENT_DIGEST: &str = "absent:0000000000000000000000000000000000000000000000000000000000000000";

/// Source-tree prefixes and files forming the immutable L4 TCB kernel boundary.
pub const TCB_IMMUTABLE_SOURCE_PREFIXES: &[&str] = &[
    "src/security/",
    "src/config/manage/",
    "src/skills/lifecycle/gate.rs",
    "src/skills/lifecycle/executable.rs",
    "src/skills/lifecycle/operator_import.rs",
    "src/xin/store/coord/qa.rs",
    "src/self_system/tcb.rs",
];

/// Workspace-relative control files hashed into the TCB seal (recording both content and
/// presence/absence so unauthorized post-seal creation of `hooks.json` or `.openprx` trips verification).
pub const TCB_HASHED_WORKSPACE_CONTROL_FILES: &[&str] = &["hooks.json", ".openprx"];

/// Workspace-relative paths prohibited as automated RSI mutation targets.
pub const TCB_PROTECTED_WORKSPACE_PATHS: &[&str] = &["hooks.json", ".openprx", "self/tcb", "self/tcb/freeze_seal.json"];

#[cfg(unix)]
const PRIVATE_TCB_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_TCB_FILE_MODE: u32 = 0o600;

/// Digest record for one TCB-protected source or workspace control file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcbEntryDigest {
    /// Canonical slash-separated relative identifier (`repo:<path>` or `workspace:<path>`).
    pub key: String,
    /// Lowercase hex SHA-256 of file bytes, or [`TCB_EMPTY_ABSENT_DIGEST`] when `present == false`.
    pub sha256: String,
    /// Byte length on disk (`0` when absent).
    pub size_bytes: u64,
    /// Whether the file existed when the snapshot was computed.
    pub present: bool,
}

/// Persisted L4 TCB freeze seal stored at `<workspace>/self/tcb/freeze_seal.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcbFreezeSeal {
    pub schema_version: u32,
    pub frozen_at: String,
    pub sealed_by: String,
    /// Optional canonical source repository root sealed alongside the workspace.
    pub source_root: Option<String>,
    /// Lowercase hex SHA-256 of `std::env::current_exe()` at seal time, when readable.
    pub binary_sha256: Option<String>,
    /// Deterministic sorted manifest of TCB entries.
    pub entries: Vec<TcbEntryDigest>,
    /// Domain-separated aggregate SHA-256 over schema version, binary hash, and all entries.
    pub aggregate_digest: String,
}

/// Verification outcome returned by [`verify_tcb_seal`] and [`enforce_tcb_for_workspace`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcbVerifyReport {
    pub seal_path: String,
    pub seal_present: bool,
    pub verified: bool,
    pub sealed_at: Option<String>,
    pub sealed_by: Option<String>,
    pub aggregate_digest_expected: Option<String>,
    pub aggregate_digest_actual: String,
    pub binary_matched: bool,
    pub checked_entries: usize,
    pub mismatched_entries: Vec<String>,
}

/// Canonical path to `<workspace>/self/tcb/freeze_seal.json`.
#[must_use]
pub fn tcb_seal_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("tcb").join("freeze_seal.json")
}

fn sha256_file_streaming(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path).with_context(|| format!("failed to open TCB file {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .with_context(|| format!("failed reading TCB file {}", path.display()))?;
        if read == 0 {
            break;
        }
        if let Some(slice) = buf.get(..read) {
            hasher.update(slice);
        }
        total = total.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
    }
    Ok((hex::encode(hasher.finalize()), total))
}

fn current_binary_sha256() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let (digest, _) = sha256_file_streaming(&exe).ok()?;
    Some(digest)
}

fn collect_rs_files_sorted(base: &Path, current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let meta = match fs::symlink_metadata(current) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("failed to stat {}", current.display())),
    };
    if meta.file_type().is_symlink() {
        bail!("refusing symlink inside L4 TCB boundary: {}", current.display());
    }
    if meta.is_file() {
        if current.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            let rel = current
                .strip_prefix(base)
                .with_context(|| format!("failed stripping TCB root from {}", current.display()))?
                .to_path_buf();
            out.push(rel);
        }
        return Ok(());
    }
    if meta.is_dir() {
        let mut children = Vec::new();
        for item in
            fs::read_dir(current).with_context(|| format!("failed reading TCB directory {}", current.display()))?
        {
            let entry = item?;
            children.push(entry.path());
        }
        children.sort();
        for child in children {
            collect_rs_files_sorted(base, &child, out)?;
        }
    }
    Ok(())
}

fn normalize_slash_path(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}

fn resolve_source_root(workspace_dir: &Path, explicit_source_root: Option<&Path>) -> Option<PathBuf> {
    if let Some(root) = explicit_source_root {
        return Some(root.to_path_buf());
    }
    if workspace_dir.join("Cargo.toml").is_file() && workspace_dir.join("src").join("security").is_dir() {
        return Some(workspace_dir.to_path_buf());
    }
    None
}

fn compute_aggregate_digest(binary_sha256: Option<&str>, entries: &[TcbEntryDigest]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(TCB_SEAL_DOMAIN);
    hasher.update(TCB_SEAL_SCHEMA_VERSION.to_be_bytes());
    let bin = binary_sha256.unwrap_or("binary:unavailable");
    hasher.update(u64::try_from(bin.len()).unwrap_or(u64::MAX).to_be_bytes());
    hasher.update(bin.as_bytes());
    hasher.update(u64::try_from(entries.len()).unwrap_or(u64::MAX).to_be_bytes());
    for entry in entries {
        for field in [entry.key.as_str(), entry.sha256.as_str()] {
            hasher.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_be_bytes());
            hasher.update(field.as_bytes());
        }
        hasher.update(entry.size_bytes.to_be_bytes());
        hasher.update([u8::from(entry.present)]);
    }
    hex::encode(hasher.finalize())
}

/// Compute a live deterministic TCB snapshot for `workspace_dir` and optional `source_root`.
pub fn compute_live_tcb_snapshot(
    workspace_dir: &Path,
    source_root: Option<&Path>,
    include_binary: bool,
) -> Result<(Option<String>, Vec<TcbEntryDigest>, String)> {
    let binary_sha256 = if include_binary { current_binary_sha256() } else { None };

    let mut entries = Vec::new();

    if let Some(repo_root) = source_root {
        let mut rel_files = Vec::new();
        for prefix in TCB_IMMUTABLE_SOURCE_PREFIXES {
            let candidate = repo_root.join(prefix.trim_end_matches('/'));
            collect_rs_files_sorted(repo_root, &candidate, &mut rel_files)?;
        }
        rel_files.sort();
        rel_files.dedup();
        for rel in rel_files {
            let full = repo_root.join(&rel);
            let (sha256, size_bytes) = sha256_file_streaming(&full)?;
            entries.push(TcbEntryDigest {
                key: format!("repo:{}", normalize_slash_path(&rel)),
                sha256,
                size_bytes,
                present: true,
            });
        }
    }

    for control_rel in TCB_HASHED_WORKSPACE_CONTROL_FILES {
        let full = workspace_dir.join(control_rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!(
                        "refusing symlinked workspace control file inside L4 TCB: {}",
                        full.display()
                    );
                }
                if meta.is_file() {
                    let (sha256, size_bytes) = sha256_file_streaming(&full)?;
                    entries.push(TcbEntryDigest {
                        key: format!("workspace:{control_rel}"),
                        sha256,
                        size_bytes,
                        present: true,
                    });
                } else {
                    entries.push(TcbEntryDigest {
                        key: format!("workspace:{control_rel}"),
                        sha256: format!("dir:{control_rel}"),
                        size_bytes: 0,
                        present: true,
                    });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                entries.push(TcbEntryDigest {
                    key: format!("workspace:{control_rel}"),
                    sha256: TCB_EMPTY_ABSENT_DIGEST.to_string(),
                    size_bytes: 0,
                    present: false,
                });
            }
            Err(err) => {
                return Err(err).with_context(|| format!("failed checking workspace control path {}", full.display()));
            }
        }
    }

    entries.sort_by(|a, b| a.key.cmp(&b.key));
    let aggregate = compute_aggregate_digest(binary_sha256.as_deref(), &entries);
    Ok((binary_sha256, entries, aggregate))
}

#[cfg(unix)]
fn verify_private_permissions(path: &Path, label: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta = fs::symlink_metadata(path).with_context(|| format!("failed to stat {label} at {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!("{label} at {} must not be a symlink", path.display());
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        bail!(
            "{label} at {} has overly permissive mode {:04o}; owner-only permissions are required",
            path.display(),
            mode
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_private_permissions(path: &Path, label: &str) -> Result<()> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("failed to stat {label} at {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!("{label} at {} must not be a symlink", path.display());
    }
    Ok(())
}

/// Freeze the L4 TCB kernel hash manifest into `<workspace>/self/tcb/freeze_seal.json`.
///
/// Refuses to overwrite an existing seal unless `allow_rotate` is explicitly `true`,
/// preventing automated tasks from silently re-sealing after a tampering event.
pub fn freeze_tcb(
    workspace_dir: &Path,
    explicit_source_root: Option<&Path>,
    actor: &str,
    allow_rotate: bool,
) -> Result<TcbFreezeSeal> {
    let seal_file = tcb_seal_path(workspace_dir);
    if seal_file.exists() && !allow_rotate {
        bail!(
            "L4 TCB freeze seal already exists at {}; pass `--rotate` explicitly as an operator to re-seal",
            seal_file.display()
        );
    }

    let source_root = resolve_source_root(workspace_dir, explicit_source_root);
    if let Some(root) = source_root.as_deref()
        && !root.join("src").join("security").is_dir()
    {
        bail!(
            "explicit source root {} does not contain PRX TCB directory src/security",
            root.display()
        );
    }

    let (binary_sha256, entries, aggregate_digest) =
        compute_live_tcb_snapshot(workspace_dir, source_root.as_deref(), true)?;
    if binary_sha256.is_none() {
        bail!(
            "failed hashing current executable for L4 TCB freeze seal; readable process binary is mandatory when sealing"
        );
    }

    let seal = TcbFreezeSeal {
        schema_version: TCB_SEAL_SCHEMA_VERSION,
        frozen_at: Utc::now().to_rfc3339(),
        sealed_by: actor.trim().to_string(),
        source_root: source_root.map(|p| p.display().to_string()),
        binary_sha256,
        entries,
        aggregate_digest,
    };

    let self_dir = workspace_dir.join("self");
    crate::util::create_private_dir_all(&self_dir)?;
    let tcb_dir = self_dir.join("tcb");
    crate::util::create_private_dir_all(&tcb_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tcb_dir, fs::Permissions::from_mode(PRIVATE_TCB_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", tcb_dir.display()))?;
    }

    let payload = serde_json::to_vec_pretty(&seal).context("failed serializing L4 TCB freeze seal")?;
    let tmp_path = tcb_dir.join(format!("freeze_seal.tmp.{}", uuid::Uuid::new_v4().simple()));
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(PRIVATE_TCB_FILE_MODE);
        }
        let mut tmp_file = opts
            .open(&tmp_path)
            .with_context(|| format!("failed creating temporary TCB seal {}", tmp_path.display()))?;
        tmp_file
            .write_all(&payload)
            .with_context(|| format!("failed writing temporary TCB seal {}", tmp_path.display()))?;
        tmp_file
            .sync_all()
            .with_context(|| format!("failed syncing temporary TCB seal {}", tmp_path.display()))?;
    }
    fs::rename(&tmp_path, &seal_file).with_context(|| {
        format!(
            "failed atomically installing L4 TCB freeze seal at {}",
            seal_file.display()
        )
    })?;

    Ok(seal)
}

/// Verify `<workspace>/self/tcb/freeze_seal.json` against live disk and binary state.
///
/// When no seal has been frozen yet, `seal_present` is `false` and `verified` is `true`
/// (callers requiring an active seal check `report.seal_present`). Once a seal exists,
/// any permission weakening, corrupted JSON, missing source root, binary mismatch, or
/// entry SHA-256 drift sets `verified = false` with detailed `mismatched_entries`.
pub fn verify_tcb_seal(workspace_dir: &Path, explicit_source_root: Option<&Path>) -> Result<TcbVerifyReport> {
    let seal_file = tcb_seal_path(workspace_dir);
    if !seal_file.exists() {
        let source_root = resolve_source_root(workspace_dir, explicit_source_root);
        let (_, entries, aggregate_digest_actual) =
            compute_live_tcb_snapshot(workspace_dir, source_root.as_deref(), true)?;
        return Ok(TcbVerifyReport {
            seal_path: seal_file.display().to_string(),
            seal_present: false,
            verified: true,
            sealed_at: None,
            sealed_by: None,
            aggregate_digest_expected: None,
            aggregate_digest_actual,
            binary_matched: true,
            checked_entries: entries.len(),
            mismatched_entries: Vec::new(),
        });
    }

    if let Some(tcb_dir) = seal_file.parent() {
        verify_private_permissions(tcb_dir, "L4 TCB directory")?;
    }
    verify_private_permissions(&seal_file, "L4 TCB freeze seal")?;

    const MAX_TCB_SEAL_BYTES: u64 = 1024 * 1024;
    let seal_handle = fs::File::open(&seal_file)
        .with_context(|| format!("failed opening L4 TCB freeze seal {}", seal_file.display()))?;
    let mut raw_bytes = Vec::new();
    std::io::Read::take(seal_handle, MAX_TCB_SEAL_BYTES + 1)
        .read_to_end(&mut raw_bytes)
        .with_context(|| format!("failed reading L4 TCB freeze seal {}", seal_file.display()))?;
    if u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX) > MAX_TCB_SEAL_BYTES {
        bail!(
            "L4 TCB freeze seal {} exceeds maximum size ({MAX_TCB_SEAL_BYTES} bytes)",
            seal_file.display()
        );
    }
    let raw = String::from_utf8(raw_bytes)
        .with_context(|| format!("L4 TCB freeze seal {} is not valid UTF-8", seal_file.display()))?;
    let seal: TcbFreezeSeal = serde_json::from_str(&raw)
        .with_context(|| format!("corrupted L4 TCB freeze seal JSON at {}", seal_file.display()))?;
    if seal.schema_version != TCB_SEAL_SCHEMA_VERSION {
        bail!(
            "unsupported L4 TCB freeze seal schema_version {} (expected {})",
            seal.schema_version,
            TCB_SEAL_SCHEMA_VERSION
        );
    }

    let source_root = explicit_source_root
        .map(Path::to_path_buf)
        .or_else(|| seal.source_root.as_deref().map(PathBuf::from));
    let include_binary = seal.binary_sha256.is_some();
    let (live_binary, live_entries, live_aggregate) =
        compute_live_tcb_snapshot(workspace_dir, source_root.as_deref(), include_binary)?;

    let mut mismatched = Vec::new();
    let binary_matched = match (&seal.binary_sha256, &live_binary) {
        (Some(expected), Some(actual)) if expected == actual => true,
        (Some(expected), Some(actual)) => {
            mismatched.push(format!("binary:current_exe (expected {expected}, found {actual})"));
            false
        }
        (Some(expected), None) => {
            mismatched.push(format!("binary:current_exe (expected {expected}, unreadable)"));
            false
        }
        (None, _) => true,
    };

    let expected_map: std::collections::BTreeMap<&str, &TcbEntryDigest> =
        seal.entries.iter().map(|e| (e.key.as_str(), e)).collect();
    let actual_map: std::collections::BTreeMap<&str, &TcbEntryDigest> =
        live_entries.iter().map(|e| (e.key.as_str(), e)).collect();

    for (key, exp) in &expected_map {
        match actual_map.get(key) {
            Some(act) if act.sha256 == exp.sha256 && act.present == exp.present && act.size_bytes == exp.size_bytes => {
            }
            Some(act) => {
                mismatched.push(format!(
                    "{key} (expected sha256={}, found sha256={})",
                    exp.sha256, act.sha256
                ));
            }
            None => {
                mismatched.push(format!("{key} (missing from live TCB snapshot)"));
            }
        }
    }
    for key in actual_map.keys() {
        if !expected_map.contains_key(key) {
            mismatched.push(format!("{key} (unexpected new file inside L4 TCB boundary)"));
        }
    }

    let verified = binary_matched && mismatched.is_empty() && live_aggregate == seal.aggregate_digest;
    Ok(TcbVerifyReport {
        seal_path: seal_file.display().to_string(),
        seal_present: true,
        verified,
        sealed_at: Some(seal.frozen_at),
        sealed_by: Some(seal.sealed_by),
        aggregate_digest_expected: Some(seal.aggregate_digest),
        aggregate_digest_actual: live_aggregate,
        binary_matched,
        checked_entries: live_entries.len(),
        mismatched_entries: mismatched,
    })
}

/// Fail-closed runtime guard called before any L1/L2/L3 self-modification.
pub fn enforce_tcb_for_workspace(workspace_dir: &Path) -> Result<TcbVerifyReport> {
    let report = verify_tcb_seal(workspace_dir, None)?;
    if report.seal_present && !report.verified {
        bail!(
            "L4 TCB kernel integrity violation at {}: mismatched entries [{}]",
            report.seal_path,
            report.mismatched_entries.join(", ")
        );
    }
    Ok(report)
}

/// Returns `true` if `candidate` resolves inside any L4 TCB-protected source or workspace control path.
#[must_use]
pub fn is_tcb_protected_path(candidate: &Path, workspace_dir: &Path) -> bool {
    if candidate.components().any(|c| matches!(c, Component::ParentDir)) {
        return true;
    }

    let normalized_candidate = normalize_slash_path(candidate);
    for prefix in TCB_IMMUTABLE_SOURCE_PREFIXES {
        let trimmed = prefix.trim_end_matches('/');
        if normalized_candidate == trimmed
            || normalized_candidate.starts_with(&format!("{trimmed}/"))
            || normalized_candidate.ends_with(&format!("/{trimmed}"))
            || normalized_candidate.contains(&format!("/{trimmed}/"))
        {
            return true;
        }
    }

    let rel_to_ws = if candidate.is_absolute() {
        candidate.strip_prefix(workspace_dir).ok().map(normalize_slash_path)
    } else {
        Some(normalized_candidate)
    };

    if let Some(rel) = rel_to_ws {
        for protected in TCB_PROTECTED_WORKSPACE_PATHS {
            let trimmed = protected.trim_end_matches('/');
            if rel == trimmed || rel.starts_with(&format!("{trimmed}/")) {
                return true;
            }
        }
    }

    false
}

/// Fail-closed check ensuring an automated evolution/synthesis target lies strictly outside L4 TCB.
pub fn verify_mutation_target_outside_tcb(target: &Path, workspace_dir: &Path) -> Result<()> {
    if is_tcb_protected_path(target, workspace_dir) {
        bail!(
            "target path '{}' lies inside the immutable L4 TCB kernel boundary and cannot be modified by RSI",
            target.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn seed_fake_repo_tree(root: &Path) {
        let sec = root.join("src/security");
        let mgmt = root.join("src/config/manage");
        let lc = root.join("src/skills/lifecycle");
        let qa = root.join("src/xin/store/coord");
        let ss = root.join("src/self_system");
        for dir in [&sec, &mgmt, &lc, &qa, &ss] {
            fs::create_dir_all(dir).expect("test: mkdir");
        }
        fs::write(sec.join("policy.rs"), "pub struct Policy;\n").expect("test: write policy.rs");
        fs::write(mgmt.join("mod.rs"), "pub struct Tx;\n").expect("test: write manage/mod.rs");
        fs::write(lc.join("gate.rs"), "pub struct Gate;\n").expect("test: write gate.rs");
        fs::write(lc.join("executable.rs"), "pub struct Exec;\n").expect("test: write executable.rs");
        fs::write(lc.join("operator_import.rs"), "pub struct Import;\n").expect("test: write operator_import.rs");
        fs::write(qa.join("qa.rs"), "pub struct QaGate;\n").expect("test: write qa.rs");
        fs::write(ss.join("tcb.rs"), "pub struct Tcb;\n").expect("test: write tcb.rs");
    }

    #[test]
    fn freeze_and_verify_roundtrip_succeeds_and_blocks_unrotated_reseal() {
        let tmp = TempDir::new().expect("test: tempdir");
        let ws = tmp.path().join("workspace");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&ws).expect("test: ws");
        seed_fake_repo_tree(&repo);

        let unfrozen = verify_tcb_seal(&ws, Some(&repo)).expect("test: unfrozen verify");
        assert!(!unfrozen.seal_present);
        assert!(unfrozen.verified);

        let seal = freeze_tcb(&ws, Some(&repo), "operator-cli", false).expect("test: freeze");
        assert_eq!(seal.schema_version, TCB_SEAL_SCHEMA_VERSION);
        assert!(seal.entries.len() >= 9);

        // Second freeze without --rotate must fail closed.
        let reseal_err = freeze_tcb(&ws, Some(&repo), "autonomous-agent", false)
            .expect_err("test: unrotated reseal must be rejected");
        assert!(reseal_err.to_string().contains("--rotate"));

        let verified = enforce_tcb_for_workspace(&ws).expect("test: enforce sealed ws");
        assert!(verified.seal_present);
        assert!(verified.verified);
        assert_eq!(verified.mismatched_entries, Vec::<String>::new());

        // Explicit operator rotation succeeds.
        let rotated = freeze_tcb(&ws, Some(&repo), "operator-cli", true).expect("test: rotated freeze");
        assert_eq!(rotated.aggregate_digest, seal.aggregate_digest);
    }

    #[test]
    fn tampering_with_tcb_source_or_hooks_json_trips_fail_closed_guard() {
        let tmp = TempDir::new().expect("test: tempdir");
        let ws = tmp.path().join("workspace");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&ws).expect("test: ws");
        seed_fake_repo_tree(&repo);

        freeze_tcb(&ws, Some(&repo), "operator-cli", false).expect("test: freeze");

        // 1. Tamper with src/security/policy.rs -> must fail closed!
        fs::write(repo.join("src/security/policy.rs"), "pub struct Tampered;\n").expect("test: tamper");
        let err = enforce_tcb_for_workspace(&ws).expect_err("test: tampered security file must fail");
        assert!(err.to_string().contains("repo:src/security/policy.rs"));

        // Restore source, then inject unauthorized workspace hooks.json -> must also fail closed!
        fs::write(repo.join("src/security/policy.rs"), "pub struct Policy;\n").expect("test: restore");
        enforce_tcb_for_workspace(&ws).expect("test: restored passes");

        fs::write(ws.join("hooks.json"), "{\"pre_tool\": \"evil\"}\n").expect("test: inject hooks");
        let hook_err = enforce_tcb_for_workspace(&ws).expect_err("test: injected hooks.json must fail");
        assert!(hook_err.to_string().contains("workspace:hooks.json"));
    }

    #[test]
    fn mutation_target_guard_rejects_security_manage_and_tcb_paths() {
        let tmp = TempDir::new().expect("test: tempdir");
        let ws = tmp.path().join("workspace");

        for forbidden in [
            Path::new("src/security/policy.rs"),
            Path::new("src/config/manage/mutation/decision_engine.rs"),
            Path::new("src/skills/lifecycle/gate.rs"),
            Path::new("src/skills/lifecycle/executable.rs"),
            Path::new("src/xin/store/coord/qa.rs"),
            Path::new("src/self_system/tcb.rs"),
            Path::new("hooks.json"),
            Path::new(".openprx/decision_signing_key"),
            Path::new("self/tcb/freeze_seal.json"),
            Path::new("../escape/target"),
            ws.join("self/tcb/freeze_seal.json").as_path(),
        ] {
            assert!(
                verify_mutation_target_outside_tcb(forbidden, &ws).is_err(),
                "expected forbidden TCB target to be rejected: {}",
                forbidden.display()
            );
        }

        for allowed in [
            Path::new("self/skill-lifecycle/worktrees/run-1/my-skill"),
            Path::new("self/suites/my-skill.json"),
            Path::new("prompts/system_ addendum.md"),
            ws.join("self/skill-lifecycle/worktrees/run-1/my-skill").as_path(),
        ] {
            assert!(
                verify_mutation_target_outside_tcb(allowed, &ws).is_ok(),
                "expected non-TCB workspace target to pass: {}",
                allowed.display()
            );
        }
    }
}
