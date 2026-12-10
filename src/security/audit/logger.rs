//! Thread- and process-safe confined JSONL audit writer (`AuditLogger`).

use super::confinement::{
    ConfinedAuditDir, ConfinedOpenError, indicates_boundary_violation, resolve_confined_audit_file,
};
use super::event::{AuditEvent, AuditEventType, CommandExecutionLog, SideEffectDecisionLog};
use crate::config::AuditConfig;
use anyhow::Result;
use fs2::FileExt as _;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};

const BYTES_PER_MIB: u64 = 1024 * 1024;
const ROTATION_GENERATIONS: u32 = 10;

type InProcessFileMutex = Arc<Mutex<()>>;

static IN_PROCESS_AUDIT_MUTEXES: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn acquire_path_mutex(log_file: &Path) -> InProcessFileMutex {
    let normalized_key = log_file
        .parent()
        .and_then(|dir| dir.canonicalize().ok())
        .and_then(|dir| log_file.file_name().map(|leaf| dir.join(leaf)))
        .unwrap_or_else(|| log_file.to_path_buf());

    let mut registry = IN_PROCESS_AUDIT_MUTEXES.lock();
    registry.retain(|_path, weak| weak.strong_count() > 0);
    if let Some(existing) = registry.get(&normalized_key).and_then(Weak::upgrade) {
        return existing;
    }

    let fresh = Arc::new(Mutex::new(()));
    registry.insert(normalized_key, Arc::downgrade(&fresh));
    fresh
}

#[cfg(test)]
thread_local! {
    static TEST_MID_OPEN_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
fn fire_test_mid_open_hook() {
    if let Some(cb) = TEST_MID_OPEN_HOOK.with(|cell| cell.borrow_mut().take()) {
        cb();
    }
}

struct ConfinedTarget {
    full_path: PathBuf,
    mutex: InProcessFileMutex,
}

/// Workspace-confined JSONL security audit writer with size-based file rotation.
pub struct AuditLogger {
    workspace_root: PathBuf,
    confined: Option<ConfinedTarget>,
    rotation_limit_mb: u32,
}

impl AuditLogger {
    /// Build an [`AuditLogger`] confined strictly within `workspace_root`.
    ///
    /// If `config.log_path` escapes `workspace_root` or traverses a symbolic link,
    /// no fallback path is substituted and subsequent [`Self::log`] calls fail closed.
    pub fn new(config: &AuditConfig, workspace_root: PathBuf) -> Result<Self> {
        let confined = resolve_confined_audit_file(&workspace_root, &config.log_path).map(|full_path| ConfinedTarget {
            mutex: acquire_path_mutex(&full_path),
            full_path,
        });

        if confined.is_none() {
            tracing::error!(
                path = %config.log_path,
                "audit log path must be a relative path inside the workspace without symbolic links; audit writes disabled"
            );
        }

        Ok(Self {
            workspace_root,
            confined,
            rotation_limit_mb: config.max_size_mb,
        })
    }

    /// Serialize `event` as one newline-terminated JSON object, rotate if needed, and `fsync`.
    pub fn log(&self, event: &AuditEvent) -> Result<()> {
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');

        let Some(dest) = &self.confined else {
            return Err(boundary_refusal_error(None));
        };

        let _thread_guard = dest.mutex.lock();
        let dir_handle = match ConfinedAuditDir::open_parent(&self.workspace_root, &dest.full_path) {
            Ok(handle) => handle,
            Err(ConfinedOpenError::EscapedBoundary) => {
                return Err(boundary_refusal_error(Some(&dest.full_path)));
            }
            Err(ConfinedOpenError::SystemIo(io_err)) => return Err(io_err.into()),
        };

        let Some(leaf_name) = dest.full_path.file_name() else {
            return Err(boundary_refusal_error(Some(&dest.full_path)));
        };

        #[cfg(test)]
        fire_test_mid_open_hook();

        let sidecar = dir_handle.open_sidecar_lock(leaf_name).map_err(|io_err| {
            if indicates_boundary_violation(&io_err) {
                let mut lock_os = dest.full_path.clone().into_os_string();
                lock_os.push(".lock");
                boundary_refusal_error(Some(Path::new(&lock_os)))
            } else {
                io_err.into()
            }
        })?;
        sidecar.lock_exclusive()?;

        rotate_generations_if_over_limit(&dir_handle, leaf_name, self.rotation_limit_mb)?;

        let mut log_handle = dir_handle.open_append_log(leaf_name).map_err(|io_err| {
            if indicates_boundary_violation(&io_err) {
                boundary_refusal_error(Some(&dest.full_path))
            } else {
                io_err.into()
            }
        })?;

        log_handle.write_all(&line)?;
        log_handle.sync_all()?;
        Ok(())
    }

    /// Record a redacted shell command execution event.
    pub fn log_command_event(&self, info: CommandExecutionLog<'_>) -> Result<()> {
        let sanitized_cmd = crate::security::redaction::redact_secrets(info.command);
        let record = AuditEvent::new(AuditEventType::CommandExecution)
            .with_actor(info.channel.to_owned(), None, None)
            .with_action(sanitized_cmd, info.risk_level.to_owned(), info.approved, info.allowed)
            .with_result(info.success, None, info.duration_ms, None);

        self.log(&record)
    }

    /// Record a [`crate::security::SideEffectGate`] authorization verdict with redacted
    /// operation/error text and EU AI Act Art. 12 correlation fields.
    pub fn log_side_effect_decision(&self, info: SideEffectDecisionLog<'_>) -> Result<()> {
        let mut op_desc = format!(
            "{}:{}",
            info.tool_name,
            crate::security::redaction::redact_secrets(info.operation_name)
        );
        if let Some(gid) = info.grant_id {
            op_desc.push_str(" grant_id=");
            op_desc.push_str(gid);
        }

        let sanitized_err = info.error.map(crate::security::redaction::redact_secrets);
        let record = AuditEvent::new(AuditEventType::ToolGate)
            .with_actor(
                "side_effect_gate".to_owned(),
                info.principal_id.map(str::to_owned),
                None,
            )
            .with_action(op_desc, info.risk_level.to_owned(), info.approved, info.allowed)
            .with_result(info.allowed, None, 0, sanitized_err);

        self.log(&record)
    }

    /// Positional convenience wrapper around [`Self::log_command_event`].
    #[allow(clippy::too_many_arguments)]
    pub fn log_command(
        &self,
        channel: &str,
        command: &str,
        risk_level: &str,
        approved: bool,
        allowed: bool,
        success: bool,
        duration_ms: u64,
    ) -> Result<()> {
        self.log_command_event(CommandExecutionLog {
            channel,
            command,
            risk_level,
            approved,
            allowed,
            success,
            duration_ms,
        })
    }
}

fn boundary_refusal_error(offending_path: Option<&Path>) -> anyhow::Error {
    let label = offending_path.map_or_else(|| "(unconfined)".to_owned(), |p| p.display().to_string());
    tracing::error!(
        path = %label,
        "refusing audit write: target leaves workspace boundary or traverses an irregular/linked file"
    );
    anyhow::anyhow!("audit record skipped: the audit log path is not confined to the workspace")
}

fn rotate_generations_if_over_limit(dir: &ConfinedAuditDir, leaf: &OsStr, limit_mb: u32) -> Result<()> {
    let Some(byte_len) = dir.probe_regular_bytes(leaf) else {
        return Ok(());
    };
    if byte_len / BYTES_PER_MIB < u64::from(limit_mb) {
        return Ok(());
    }

    let archive_name = |slot: u32| {
        let mut s = leaf.to_os_string();
        s.push(format!(".{slot}.log"));
        s
    };

    for idx in (1..ROTATION_GENERATIONS).rev() {
        let _ = dir.rename_entry(&archive_name(idx), &archive_name(idx + 1));
    }
    dir.rename_entry(leaf, &archive_name(1))?;
    Ok(())
}

/// Best-effort side-effect gate audit emitter that silently skips synthetic `.` or empty workspaces.
pub fn record_side_effect_decision_best_effort(
    workspace_dir: &Path,
    config: &AuditConfig,
    entry: SideEffectDecisionLog<'_>,
) {
    if workspace_dir.as_os_str().is_empty() || workspace_dir == Path::new(".") {
        return;
    }
    let Ok(writer) = AuditLogger::new(config, workspace_dir.to_path_buf()) else {
        return;
    };
    if let Err(err) = writer.log_side_effect_decision(entry) {
        tracing::debug!(error = %err, "best-effort side-effect audit write skipped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn build_logger(root: &Path, rel: &str) -> Result<AuditLogger> {
        AuditLogger::new(
            &AuditConfig {
                log_path: rel.to_owned(),
                max_size_mb: 10,
                ..AuditConfig::default()
            },
            root.to_path_buf(),
        )
    }

    fn sample_event() -> AuditEvent {
        AuditEvent::new(AuditEventType::SecurityEvent).with_action("probe".into(), "low".into(), false, true)
    }

    #[test]
    fn event_builder_populates_unique_ids_and_roundtrips_json() {
        let a = AuditEvent::new(AuditEventType::CommandExecution);
        let b = AuditEvent::new(AuditEventType::CommandExecution)
            .with_actor("telegram".into(), Some("u1".into()), Some("@op".into()))
            .with_action("ls -la".into(), "low".into(), false, true)
            .with_result(true, Some(0), 12, None);
        assert_ne!(a.event_id, b.event_id);

        let encoded = serde_json::to_string(&b).expect("test: serialize AuditEvent");
        let decoded: AuditEvent = serde_json::from_str(&encoded).expect("test: deserialize AuditEvent");
        assert_eq!(decoded.actor.as_ref().map(|x| x.channel.as_str()), Some("telegram"));
        assert_eq!(
            decoded.action.as_ref().and_then(|x| x.command.as_deref()),
            Some("ls -la")
        );
        assert_eq!(decoded.result.as_ref().and_then(|x| x.duration_ms), Some(12));
    }

    #[test]
    fn side_effect_decision_records_compliance_fields_and_redacts_secrets() -> Result<()> {
        let dir = TempDir::new()?;
        let logger = AuditLogger::new(&AuditConfig::default(), dir.path().to_path_buf())?;

        logger.log_side_effect_decision(SideEffectDecisionLog {
            tool_name: "shell",
            operation_name: "shell:exec:aws configure AKIAIOSFODNN7EXAMPLE --password=xxxsecret",
            risk_level: "high",
            approved: true,
            allowed: false,
            error: Some("denied: ghp_abcdefghijklmnop0123 sk-proj-abcdefghijklmnop --token=zq"),
            principal_id: Some("telegram:prx_user"),
            grant_id: Some("grant-77"),
        })?;

        let raw = std::fs::read_to_string(dir.path().join("audit.log"))?;
        assert!(raw.contains(r#""event_type":"tool_gate""#));
        assert!(raw.contains("grant_id=grant-77"));
        assert!(raw.contains("telegram:prx_user"));
        assert!(raw.contains("[REDACTED]"));
        for leaked in [
            "AKIAIOSFODNN7EXAMPLE",
            "xxxsecret",
            "ghp_abcdefghijklmnop0123",
            "sk-proj-abcdefghijklmnop",
            "--token=zq",
        ] {
            assert!(!raw.contains(leaked), "secret {leaked} must not appear in audit.log");
        }
        Ok(())
    }

    #[test]
    fn concurrent_writers_and_zero_threshold_rotation_preserve_valid_jsonl() -> Result<()> {
        const THREADS: usize = 6;
        const PER_THREAD: usize = 20;

        let dir = TempDir::new()?;
        let root = dir.path().to_path_buf();
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::new();

        for tid in 0..THREADS {
            let r = root.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || -> Result<()> {
                let writer = AuditLogger::new(
                    &AuditConfig {
                        max_size_mb: 100,
                        ..AuditConfig::default()
                    },
                    r,
                )?;
                b.wait();
                for seq in 0..PER_THREAD {
                    writer.log(&AuditEvent::new(AuditEventType::SecurityEvent).with_action(
                        format!("t={tid} s={seq}"),
                        "low".into(),
                        false,
                        true,
                    ))?;
                }
                Ok(())
            }));
        }
        for h in handles {
            h.join().expect("test: writer thread panicked")?;
        }

        let lines = std::fs::read_to_string(dir.path().join("audit.log"))?;
        let rows: Vec<&str> = lines.lines().collect();
        assert_eq!(rows.len(), THREADS * PER_THREAD);
        for row in rows {
            serde_json::from_str::<AuditEvent>(row).expect("test: valid JSONL row");
        }

        let rot_dir = TempDir::new()?;
        std::fs::write(rot_dir.path().join("audit.log"), "seed\n")?;
        let rot_logger = AuditLogger::new(
            &AuditConfig {
                max_size_mb: 0,
                ..AuditConfig::default()
            },
            rot_dir.path().to_path_buf(),
        )?;
        rot_logger.log(&sample_event())?;
        assert!(rot_dir.path().join("audit.log.1.log").is_file());
        Ok(())
    }

    #[test]
    fn escaping_paths_symlinks_hardlinks_and_fifos_are_refused() -> Result<()> {
        let external = TempDir::new()?;
        let box_dir = TempDir::new()?;
        let ws = box_dir.path().join("ws");
        std::fs::create_dir_all(&ws)?;

        let mut bad_paths = vec![
            "../outside.log".to_owned(),
            "sub/../../outside.log".to_owned(),
            external.path().join("abs.log").display().to_string(),
            String::new(),
        ];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(external.path(), ws.join("ext_link"))?;
            bad_paths.push("ext_link/audit.log".into());
        }

        for candidate in bad_paths {
            let logger = build_logger(&ws, &candidate)?;
            assert!(logger.confined.is_none(), "{candidate:?} must fail confinement");
            assert!(logger.log(&sample_event()).is_err());
        }

        #[cfg(unix)]
        {
            let victim = external.path().join("victim.txt");
            std::fs::write(&victim, "untouched\n")?;

            // Dangling & live symlink at audit.log or audit.log.lock
            let sym_ws = TempDir::new()?;
            std::os::unix::fs::symlink(&victim, sym_ws.path().join("audit.log"))?;
            assert!(build_logger(sym_ws.path(), "audit.log")?.log(&sample_event()).is_err());
            assert_eq!(std::fs::read_to_string(&victim)?, "untouched\n");

            // Hardlink at audit.log
            let hl_ws = TempDir::new()?;
            std::fs::hard_link(&victim, hl_ws.path().join("audit.log"))?;
            assert!(build_logger(hl_ws.path(), "audit.log")?.log(&sample_event()).is_err());
            assert_eq!(std::fs::read_to_string(&victim)?, "untouched\n");

            // Mid-open directory swap race (INT-2B AUDIT-SIGN)
            let race_ws = TempDir::new()?;
            std::fs::create_dir_all(race_ws.path().join("logs/deep"))?;
            std::fs::create_dir_all(external.path().join("deep"))?;
            let race_logger = build_logger(race_ws.path(), "logs/deep/audit.log")?;
            let orig_logs = race_ws.path().join("logs");
            let relocated = race_ws.path().join("logs-relocated");
            let ext_target = external.path().to_path_buf();
            TEST_MID_OPEN_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    std::fs::rename(&orig_logs, &relocated).expect("test: rename checked dir");
                    std::os::unix::fs::symlink(&ext_target, &orig_logs).expect("test: symlink swap");
                }));
            });
            race_logger.log(&sample_event())?;
            assert!(!external.path().join("deep/audit.log").exists());
            assert!(race_ws.path().join("logs-relocated/deep/audit.log").is_file());

            // FIFO non-blocking refusal
            let fifo_ws = TempDir::new()?;
            let fifo_path = fifo_ws.path().join("audit.log");
            let status = std::process::Command::new("mkfifo").arg(&fifo_path).status()?;
            assert!(status.success());
            let fifo_err = build_logger(fifo_ws.path(), "audit.log")?
                .log(&sample_event())
                .expect_err("test: FIFO must fail closed");
            assert!(fifo_err.to_string().contains("not confined to the workspace"));
        }

        Ok(())
    }
}
