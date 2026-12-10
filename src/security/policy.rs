//! Tool and shell command security policy enforcement.
//!
//! At [`AutonomyLevel::Full`] (PRX's default posture), all commands and tool operations
//! execute unrestricted without allowlists, approval prompts, or argument gates.

mod gate;
mod grants;
mod read_only_tools;
mod scopes;
mod shell_lex;
mod types;

pub use self::gate::SideEffectGate;
pub use self::grants::{
    ApprovalGrant, command_operation_hash, command_operation_hash_v2, resource_operation_hash,
    resource_operation_hash_v2,
};
pub(crate) use self::types::resource_risk_to_acl;
pub use self::types::{
    AutonomyLevel, CommandRiskLevel, PERSISTED_APPROVAL_GRANT_TTL_SECS, RUNTIME_APPROVAL_GRANT_ARG,
    RUNTIME_APPROVAL_GRANTED_ARG, ResourceRiskLevel, SecurityPolicy, ToolDecision, ToolOperation,
};
pub use read_only_tools::{READ_ONLY_TOOLS, is_read_only_tool};

pub(super) use self::shell_lex::{QuoteState, fold_shell_line_continuations, split_unquoted_segments};

#[cfg(test)] // test-only helpers re-exported to policy/tests.rs
use {
    self::grants::{GateDepthGuard, MAX_GATE_DEPTH, try_consume_v2_grant},
    self::scopes::{fold_recipient, outbound_entry_matches},
    std::path::PathBuf,
};

use self::shell_lex::{
    CARGO_WRITE_VERBS, DESTRUCTIVE_PATTERNS, FS_MUTATION_BINARIES, GIT_WRITE_SUBCOMMANDS, HIGH_RISK_BINARIES,
    JS_PKG_MANAGERS, JS_PKG_WRITE_VERBS, has_standalone_background_amp, has_unquoted_char, strip_leading_env_vars,
};
use self::types::CommandRiskLevel as CmdRisk;
use super::command_paths::{
    contains_active_shell_substitution, forbidden_path_argument, forbidden_path_argument_inner,
};
use crate::security::redaction::redact_secrets;
use std::path::Path;

impl self::types::SecurityPolicy {
    /// Grade the highest risk tier across all unquoted command segments in `shell_line`.
    pub fn command_risk_level(&self, shell_line: &str) -> CmdRisk {
        let normalized = fold_shell_line_continuations(shell_line);
        let mut elevated_medium = false;

        for raw_seg in split_unquoted_segments(&normalized) {
            let stripped = strip_leading_env_vars(&raw_seg);
            let mut tokens = stripped.split_whitespace();
            if let Some(program_token) = tokens.next() {
                let binary = program_token
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let first_subcommand = tokens.next().map(str::to_ascii_lowercase);
                let lowered_seg = stripped.to_ascii_lowercase();

                if HIGH_RISK_BINARIES.contains(&binary.as_str())
                    || DESTRUCTIVE_PATTERNS.iter().any(|pat| lowered_seg.contains(pat))
                {
                    return CmdRisk::High;
                }

                let is_medium_tier = if binary == "git" {
                    first_subcommand
                        .as_deref()
                        .is_some_and(|sub| GIT_WRITE_SUBCOMMANDS.contains(&sub))
                } else if JS_PKG_MANAGERS.contains(&binary.as_str()) {
                    first_subcommand
                        .as_deref()
                        .is_some_and(|sub| JS_PKG_WRITE_VERBS.contains(&sub))
                } else if binary == "cargo" {
                    first_subcommand
                        .as_deref()
                        .is_some_and(|sub| CARGO_WRITE_VERBS.contains(&sub))
                } else {
                    FS_MUTATION_BINARIES.contains(&binary.as_str())
                };

                elevated_medium |= is_medium_tier;
            }
        }

        if elevated_medium { CmdRisk::Medium } else { CmdRisk::Low }
    }

    /// Validate `shell_line` against workspace root and active autonomy rules.
    pub fn validate_command_execution(&self, shell_line: &str, approval_granted: bool) -> Result<CmdRisk, String> {
        self.validate_command_execution_at(None, None, shell_line, approval_granted)
    }

    /// Validate `shell_line` against `execution_root` and optional per-call `caller_level`
    /// (at `AutonomyLevel::Full` outside evaluation sandboxes, path-argument restrictions
    /// are bypassed and only embedded NUL bytes are rejected).
    pub fn validate_command_execution_at(
        &self,
        caller_level: Option<AutonomyLevel>,
        execution_root: Option<&Path>,
        shell_line: &str,
        approval_granted: bool,
    ) -> Result<CmdRisk, String> {
        if caller_level == Some(AutonomyLevel::Full) && !self.evaluation_sandbox {
            if shell_line.contains('\0') {
                return Err(
                    crate::security::PathRefusal::shell(crate::security::PathRefusalReason::InvalidPath, "")
                        .to_string(),
                );
            }
        } else {
            let root_dir = crate::security::path_policy::effective_root(execution_root, self);
            if let Some(refusal) = forbidden_path_argument(self, root_dir, shell_line) {
                return Err(refusal.into_refusal().to_string());
            }
        }

        if !self.is_command_allowed(shell_line) {
            let refusal_msg = format!("Command not allowed by security policy: {}", redact_secrets(shell_line));
            return Err(refusal_msg);
        }

        let tier = self.command_risk_level(shell_line);
        if self.autonomy == AutonomyLevel::Full {
            return Ok(tier);
        }

        if self.autonomy == AutonomyLevel::Supervised
            && !approval_granted
            && matches!(tier, CmdRisk::Medium | CmdRisk::High)
        {
            return Err("Command requires runtime approval grant: risky operation".to_owned());
        }

        Ok(tier)
    }

    /// Structural shell command filter: denies all commands in `ReadOnly`, allows all
    /// non-empty commands in `Full`, and enforces subshell/redirection/argument safety in `Supervised`.
    pub fn is_command_allowed(&self, shell_line: &str) -> bool {
        if !self.can_act() {
            return self.can_act();
        }

        let normalized = fold_shell_line_continuations(shell_line);
        let text = normalized.as_str();
        let enforce_syntax_guards = self.autonomy != AutonomyLevel::Full;

        if enforce_syntax_guards {
            let forbidden_operator = contains_active_shell_substitution(text)
                || has_unquoted_char(text, '>')
                || has_standalone_background_amp(text)
                || text.split_whitespace().any(|tok| tok == "tee" || tok.ends_with("/tee"));
            if forbidden_operator {
                return !forbidden_operator;
            }
        }

        let parts = split_unquoted_segments(text);
        let mut saw_executable = false;

        for part in &parts {
            let body = strip_leading_env_vars(part);
            let mut tokens = body.split_whitespace();
            if let Some(raw_prog) = tokens.next() {
                let prog_leaf = raw_prog.rsplit('/').next().unwrap_or_default();
                if !prog_leaf.is_empty() {
                    saw_executable = true;
                    if enforce_syntax_guards {
                        let lowered_tail: Vec<String> = tokens.map(str::to_ascii_lowercase).collect();
                        let safe_tail = self.is_args_safe(prog_leaf, &lowered_tail);
                        if !safe_tail {
                            return safe_tail;
                        }
                    }
                }
            }
        }

        saw_executable
    }

    fn is_args_safe(&self, prog_leaf: &str, lowered_tail: &[String]) -> bool {
        let normalized_prog = prog_leaf.to_ascii_lowercase();
        if normalized_prog == "find" {
            return !lowered_tail.iter().any(|flag| flag == "-exec" || flag == "-ok");
        }
        if normalized_prog == "git" {
            return !lowered_tail.iter().any(|flag| {
                matches!(flag.as_str(), "config" | "alias" | "-c")
                    || flag.starts_with("config.")
                    || flag.starts_with("alias.")
            });
        }
        true
    }

    /// Check static shell path arguments against `root_dir` without blocking generic shell expansions.
    pub(crate) fn validate_command_paths_at(
        &self,
        root_dir: &Path,
        shell_line: &str,
    ) -> Result<(), crate::security::PathRefusal> {
        forbidden_path_argument_inner(self, root_dir, shell_line, 0, false)
            .map_or(Ok(()), |refusal| Err(refusal.into_refusal()))
    }

    /// Return `true` whenever `autonomy` permits state-changing operations (`Supervised` or `Full`).
    pub const fn can_act(&self) -> bool {
        !matches!(self.autonomy, AutonomyLevel::ReadOnly)
    }

    /// Verify that `op_kind` is permitted under the active autonomy level.
    pub fn enforce_tool_operation(&self, op_kind: ToolOperation, op_label: &str) -> Result<(), String> {
        if op_kind == ToolOperation::Act && !self.can_act() {
            let denial = format!(
                "Security policy: read-only mode, cannot perform '{}'",
                redact_secrets(op_label)
            );
            return Err(denial);
        }
        Ok(())
    }
}

#[cfg(test)] // policy unit test submodule
mod tests;
