//! Shared operation identity derivation for runtime approval producers.

/// Risk class a resource operation is issued at. Mirrors the risk the matching
/// tool passes to `SideEffectGate::authorize_resource_operation`, so the
/// no-escalation check in the v2 gate path never rejects a legitimately approved
/// call.
#[derive(Clone)]
pub(crate) enum GrantOp {
    /// Shell-style command, bound by command hash (v1 path; kept for cron/runner
    /// persisted-grant compatibility).
    Command(String),
    /// Exact resource operation id + the risk it is authorized at. Used when the
    /// agent loop can reconstruct the tool's gate op-id verbatim from the raw
    /// args (no runtime resolution involved).
    ResourceExact(String, crate::acl::approval_grant::RiskLevel),
    /// Conservative glob op pattern (`{tool}:{verb}:*`) + risk. Used when the
    /// tool derives its gate op-id from runtime-resolved state (canonicalized
    /// path, resolved recipient, owner-principal ref) that the loop cannot
    /// reproduce byte-for-byte. The glob is still tool+verb scoped (never a bare
    /// wildcard), and the grant remains principal-bound, time-bound, single-use
    /// and signed — far tighter than the removed v1 wildcard grant.
    ResourceGlob(String, crate::acl::approval_grant::RiskLevel),
}

/// Derive the operation a freshly approved tool call is authorized for.
///
/// For `ResourceExact` the returned op id MUST equal the `operation_name` the
/// target tool computes before calling the gate. For `ResourceGlob` the tool's
/// resolved op id must start with the `{tool}:{verb}:` prefix. Returning `None`
/// means we cannot bind even a tool+verb scope; with the d08-tightened gate such
/// a call is denied rather than wildcard-approved.
pub(crate) fn grant_op_for_call(tool_name: &str, args: &serde_json::Value) -> Option<GrantOp> {
    use crate::acl::approval_grant::RiskLevel;
    let string_arg = |name: &str| args.get(name).and_then(serde_json::Value::as_str);
    match tool_name {
        "shell" => string_arg("command").map(|command| GrantOp::Command(command.to_string())),
        "cron" => {
            let action = string_arg("action").unwrap_or_default();
            let command = if action == "update" {
                args.get("patch")
                    .and_then(|patch| patch.get("command"))
                    .and_then(serde_json::Value::as_str)
            } else {
                string_arg("command")
            };
            command.map(|command| GrantOp::Command(command.to_string()))
        }
        // ── Exact: loop reconstructs the tool's op-id verbatim from raw args ──
        "config_reload" => Some(GrantOp::ResourceExact(
            "config_reload:reload".to_string(),
            RiskLevel::Low,
        )),
        "memory_reindex" => Some(GrantOp::ResourceExact(
            "memory_reindex:rebuild".to_string(),
            RiskLevel::Medium,
        )),
        "proxy_config" => {
            let action = string_arg("action").unwrap_or_default();
            let (operation, risk) = match action {
                "set" | "apply_env" => ("proxy_config:set", RiskLevel::Medium),
                "disable" | "clear_env" => ("proxy_config:unset", RiskLevel::Medium),
                _ => ("proxy_config:show", RiskLevel::Low),
            };
            Some(GrantOp::ResourceExact(operation.to_string(), risk))
        }
        "nodes" => {
            let action = string_arg("action").unwrap_or_default();
            let node = string_arg("node").unwrap_or_default();
            let task_id = string_arg("task_id").unwrap_or_default();
            // Risk MUST match NodesTool::execute's authorize_resource_operation
            // risk for each action, or the v2 no-escalation check rejects an
            // approved call: exec=High, write=High, cancel=Medium, list=Low.
            let (operation, risk) = match action {
                "exec" => (format!("nodes:exec:{node}"), RiskLevel::High),
                "write" => (format!("nodes:write:{node}"), RiskLevel::High),
                "cancel" => (format!("nodes:cancel:{node}:{task_id}"), RiskLevel::Medium),
                _ => ("nodes:list".to_string(), RiskLevel::Low),
            };
            Some(GrantOp::ResourceExact(operation, risk))
        }
        "sessions_send" => {
            let run_id = string_arg("run_id").unwrap_or_default();
            Some(GrantOp::ResourceExact(
                format!("sessions_send:steer:{run_id}"),
                RiskLevel::Low,
            ))
        }
        "sessions_spawn" => {
            // Mirror SessionsSpawnTool::execute's per-action gate op-id + risk
            // verbatim, or the v2 no-escalation check rejects an approved call:
            //   spawn (default/unknown)     → sessions_spawn:spawn,           Medium
            //   kill                        → sessions_spawn:kill:<run_id>,   Medium
            //   steer                       → sessions_spawn:steer:<run_id>,  Low
            //   list / history (no gate)    → None
            // run_id is trimmed to match the tool, which trims it before
            // building the op-id (see execute_kill / execute_steer callers).
            let action = string_arg("action").unwrap_or("spawn");
            let run_id = string_arg("run_id").unwrap_or_default().trim();
            match action {
                "kill" => Some(GrantOp::ResourceExact(
                    format!("sessions_spawn:kill:{run_id}"),
                    RiskLevel::Medium,
                )),
                "steer" => Some(GrantOp::ResourceExact(
                    format!("sessions_spawn:steer:{run_id}"),
                    RiskLevel::Low,
                )),
                // list / history are read-only and the tool gates neither.
                "list" | "history" => None,
                // Default and any unrecognized action fall through to spawn,
                // exactly as the tool's `_ => {}` arm does.
                _ => Some(GrantOp::ResourceExact(
                    "sessions_spawn:spawn".to_string(),
                    RiskLevel::Medium,
                )),
            }
        }
        "subagents" => {
            let action = string_arg("action").unwrap_or("list");
            let run_id = string_arg("run_id").unwrap_or_default();
            let risk = if action == "kill" {
                RiskLevel::Medium
            } else {
                RiskLevel::Low
            };
            Some(GrantOp::ResourceExact(format!("subagents:{action}:{run_id}"), risk))
        }
        "gateway" => {
            let action = string_arg("action").unwrap_or_default();
            Some(GrantOp::ResourceExact(format!("gateway:{action}"), RiskLevel::Medium))
        }
        "skills_manage" => {
            skills_manage_lifecycle_operation(args).map(|(operation, risk)| GrantOp::ResourceExact(operation, risk))
        }
        // Mirrors `PushoverTool::execute`: one operation, High.
        "pushover" => Some(GrantOp::ResourceExact(
            super::op_id::op_id("pushover", "notify", &[]),
            RiskLevel::High,
        )),
        "composio" => composio_operation(args).map(|operation| GrantOp::ResourceExact(operation, RiskLevel::High)),
        // `HooksManageTool::authorize`: the trimmed action names the
        // operation, its one change classification gives the risk.
        "hooks_manage" => {
            let action = string_arg("action")?.trim();
            crate::hooks::HookChange::of_manage_action(action).map(|change| {
                GrantOp::ResourceExact(
                    format!("hooks_manage:{action}"),
                    super::policy::resource_risk_to_acl(change.risk()),
                )
            })
        }
        // `PluginManageTool::authorize`. Install and update are checked on the
        // trust operation of the exact build instead, which only the tool can
        // compute from the source it reads; they get no grant here.
        "wasm_plugins_manage" => {
            let action = string_arg("action")?.trim();
            if matches!(action, "install" | "update") {
                return None;
            }
            plugin_manage_action_risk(action).map(|risk| {
                GrantOp::ResourceExact(
                    format!("wasm_plugins_manage:{action}"),
                    super::policy::resource_risk_to_acl(risk),
                )
            })
        }
        // A root call names its server and tool in its arguments; an
        // incomplete call gets no grant (the gate refuses it anyway).
        "mcp_call" => mcp_call_operation(None, args)
            .ok()
            .map(|(operation, risk)| GrantOp::ResourceExact(operation, risk)),
        // ── Glob: tool derives op-id from runtime-resolved state ──────────────
        // file_write op-id uses the canonicalized resolved path; message_send /
        // memory_* use resolved recipient / owner-principal refs; http_request
        // uses the parsed URL host. The loop cannot reproduce these verbatim, so
        // we scope to `{tool}:{verb}:*` (still tool+verb bound, signed, single
        // use, principal bound).
        "file_write" => Some(GrantOp::ResourceGlob(
            "file_write:write:*".to_string(),
            RiskLevel::Medium,
        )),
        "file_edit" => Some(GrantOp::ResourceGlob("file_edit:edit:*".to_string(), RiskLevel::Medium)),
        "http_request" => {
            let url = reqwest::Url::parse(string_arg("url")?.trim()).ok()?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return None;
            }
            // The origin names the operation; the signed call digest also
            // binds the complete URL, method, headers and body. No glob grant.
            Some(GrantOp::ResourceExact(
                format!("http_request:request:{}", url.origin().ascii_serialization()),
                RiskLevel::Medium,
            ))
        }
        "message_send" => Some(GrantOp::ResourceGlob(
            "message_send:send:*".to_string(),
            RiskLevel::Medium,
        )),
        "memory_store" => Some(GrantOp::ResourceGlob(
            "memory_store:write:*".to_string(),
            RiskLevel::Medium,
        )),
        "memory_forget" => Some(GrantOp::ResourceGlob(
            "memory_forget:delete:*".to_string(),
            RiskLevel::High,
        )),
        // `DocumentIngestTool` / `DocumentSyncTool` bind the operation to the
        // owner of the service-authored `_prx_principal`, which the loop cannot
        // read: scoped to `{tool}:ingest:*` at the gate's Medium, as
        // `memory_store` is.
        "document_ingest" => Some(GrantOp::ResourceGlob(
            "document_ingest:ingest:*".to_string(),
            RiskLevel::Medium,
        )),
        "document_sync" => Some(GrantOp::ResourceGlob(
            "document_sync:ingest:*".to_string(),
            RiskLevel::Medium,
        )),
        // Unknown / unmodelled tools get no grant; the tightened gate denies
        // their supervised medium/high calls rather than wildcard-approving.
        _ => None,
    }
}

/// The operation `ComposioTool::execute` checks for `execute` and `connect`,
/// read from the same arguments in the same order; `None` for the actions it
/// does not gate.
fn composio_operation(args: &serde_json::Value) -> Option<String> {
    match args.get("action").and_then(serde_json::Value::as_str)? {
        "execute" => {
            let action_name = args
                .get("tool_slug")
                .or_else(|| args.get("action_name"))
                .and_then(serde_json::Value::as_str)?;
            Some(super::op_id::op_id("composio", "execute", &[action_name]))
        }
        "connect" => {
            let app = args.get("app").and_then(serde_json::Value::as_str);
            let auth_config_id = args.get("auth_config_id").and_then(serde_json::Value::as_str);
            if app.is_none() && auth_config_id.is_none() {
                return None;
            }
            let target = app.or(auth_config_id).unwrap_or("");
            Some(super::op_id::op_id("composio", "connect", &[target]))
        }
        _ => None,
    }
}

/// The risk `wasm_plugins_manage` checks a plugin management action at, or
/// `None` for the actions it does not gate. The one table behind
/// `PluginManageTool::authorize` and the approved-call grant.
pub(crate) fn plugin_manage_action_risk(action: &str) -> Option<super::policy::ResourceRiskLevel> {
    use super::policy::ResourceRiskLevel;
    match action {
        "refresh" | "enable" | "disable" => Some(ResourceRiskLevel::Low),
        "cron_run" | "storage_store" => Some(ResourceRiskLevel::Medium),
        // Install, update and remove change which code the operator trusts.
        "install" | "update" | "remove" | "storage_forget" => Some(ResourceRiskLevel::High),
        _ => None,
    }
}

/// [`grant_op_for_call`] for a call by its public name, read against the
/// capability catalog the call was admitted from when there is one: a
/// discovered MCP alias carries only its own arguments, so its operation is the
/// one its catalog entry pins, exactly as the approval ledger takes it.
///
/// A tool of [`resolves_at_call`] takes the operation it resolved itself when
/// it resolved one (a launch-definition or git-control file target, a plugin
/// build); `chat_profile_update` takes the chat the service authors into its
/// scope. Without that data such a call keeps what the table gives (a glob, or
/// no grant).
pub(crate) fn grant_op_for_public_call(
    public_name: &str,
    args: &serde_json::Value,
    inputs: CallGrantInputs<'_>,
) -> Option<GrantOp> {
    if let Some((operation, risk)) = inputs.resolved.filter(|_| resolves_at_call(public_name)) {
        return Some(GrantOp::ResourceExact(operation.to_owned(), risk));
    }
    let mcp_entry = inputs
        .catalog
        .and_then(|catalog| catalog.entry_for_public_name(public_name))
        .filter(|entry| entry.root == "mcp_call");
    if let Some(entry) = mcp_entry {
        return mcp_call_operation(Some(entry), args)
            .ok()
            .map(|(operation, risk)| GrantOp::ResourceExact(operation, risk));
    }
    if public_name == "chat_profile_update" {
        return inputs
            .scope_target
            .filter(|(channel, chat_id)| !channel.trim().is_empty() && !chat_id.trim().is_empty())
            .map(|(channel, chat_id)| {
                GrantOp::ResourceExact(
                    chat_profile_update_operation(channel, chat_id),
                    crate::acl::approval_grant::RiskLevel::Medium,
                )
            });
    }
    grant_op_for_call(public_name, args)
}

/// The operation and risk an approval of an MCP call is bound to; the one
/// derivation behind the approval ledger and the approved-call grant. A
/// discovered alias takes the single operation its catalog entry pins; a root
/// `mcp_call` builds it from its arguments. For `call` both equal what the gate
/// in `mcp.rs` checks: `mcp_call:call` over the exact server and tool, at High.
pub(crate) fn mcp_call_operation(
    entry: Option<&crate::tools::capability::catalog::CapabilityEntry>,
    arguments: &serde_json::Value,
) -> anyhow::Result<(String, crate::acl::approval_grant::RiskLevel)> {
    use anyhow::Context as _;
    let operation = if let Some(entry) = entry.filter(|entry| entry.public_name != "mcp_call") {
        anyhow::ensure!(
            entry.family == crate::tools::capability::contract::CapabilityTarget::Mcp && entry.op_ids.len() == 1,
            "MCP approval target is not pinned"
        );
        entry
            .op_ids
            .first()
            .context("MCP approval operation missing")?
            .as_str()
            .to_owned()
    } else {
        // Same default as the dispatch in `mcp.rs`: a missing or non-string action is `call`.
        let action = arguments
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("call");
        let server = || {
            arguments
                .get("server")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .context("MCP approval server missing")
        };
        match action {
            "call" => {
                let server = server()?;
                let target = arguments
                    .get("tool")
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.is_empty())
                    .context("MCP approval tool missing")?;
                super::op_id::op_id("mcp_call", "call", &[server, target])
            }
            "resources" | "read" | "subscribe" | "unsubscribe" | "task" => {
                super::op_id::op_id("mcp_call", action, &[server()?])
            }
            // A handle is not bound to a server; the retry it sends is the
            // server's own continuation of the call it answers.
            "list" | "status" | "refresh" | "respond" => super::op_id::op_id("mcp_call", action, &[]),
            _ => anyhow::bail!("MCP approval action unknown"),
        }
    };
    Ok((operation, crate::acl::approval_grant::RiskLevel::High))
}

/// What `skills_manage` needs for one lifecycle action: the operation it
/// checks (when the target arguments are present), the risk it checks it at,
/// and whether `SkillsManageTool::authorize` demands a signed one-shot grant
/// bound to that operation. This is the single table behind both the grant
/// minting and `requires_explicit_grant`, so the two cannot drift.
struct LifecycleAction {
    operation: Option<String>,
    risk: crate::acl::approval_grant::RiskLevel,
    grant_bound: bool,
}

fn skills_manage_lifecycle_action(args: &serde_json::Value) -> Option<LifecycleAction> {
    use crate::acl::approval_grant::RiskLevel;
    let arg = |name: &str| args.get(name).and_then(serde_json::Value::as_str).map(str::trim);
    let name = arg("action")?;
    if let Ok(action) = crate::runtime::h2_entry::EntryAction::parse(name) {
        let read_only = matches!(
            action,
            crate::runtime::h2_entry::EntryAction::Catalog
                | crate::runtime::h2_entry::EntryAction::Plan
                | crate::runtime::h2_entry::EntryAction::Inspect
                | crate::runtime::h2_entry::EntryAction::Lessons
        );
        return Some(LifecycleAction {
            operation: crate::runtime::h2_entry::arguments_digest(args)
                .ok()
                .map(|digest| format!("skills_manage:{name}:{digest}")),
            risk: if read_only { RiskLevel::Low } else { RiskLevel::High },
            grant_bound: !read_only,
        });
    }
    match name {
        "lifecycle_publish" => Some(LifecycleAction {
            operation: arg("proposal_id").map(|proposal| format!("skills_manage:lifecycle_publish:{proposal}")),
            risk: RiskLevel::High,
            grant_bound: true,
        }),
        // Cancel only withdraws a proposal; `SkillsManageTool::authorize`
        // gates it through the ordinary side-effect gate without requiring a
        // signed one-shot grant.
        "lifecycle_cancel" => Some(LifecycleAction {
            operation: arg("proposal_id").map(|proposal| format!("skills_manage:lifecycle_cancel:{proposal}")),
            risk: RiskLevel::Medium,
            grant_bound: false,
        }),
        // Bound to the directory and to the complete bundle hash the operator
        // reviewed (SL11); the same text `SkillsManageTool::authorize` builds.
        "lifecycle_import_executable" => Some(LifecycleAction {
            operation: arg("source")
                .zip(arg("revision_id"))
                .map(|(source, revision)| format!("skills_manage:lifecycle_import_executable:{source}:{revision}")),
            risk: RiskLevel::High,
            grant_bound: true,
        }),
        "lifecycle_rollback" => Some(LifecycleAction {
            operation: args
                .get("expected_generation")
                .and_then(serde_json::Value::as_u64)
                .zip(arg("skill_id").zip(arg("revision_id")))
                .map(|(generation, (skill, revision))| {
                    format!("skills_manage:lifecycle_rollback:{skill}:{revision}:{generation}")
                }),
            risk: RiskLevel::High,
            grant_bound: true,
        }),
        _ => None,
    }
}

/// The operation `skills_manage` checks for a lifecycle mutation, with the risk
/// it checks it at. It MUST equal what `SkillsManageTool::authorize` computes:
/// the target is bound into the operation, trimmed the same way, and a rollback
/// is also bound to the generation the caller observed. Read-only lifecycle
/// actions and the non-lifecycle actions get no grant here.
fn skills_manage_lifecycle_operation(
    args: &serde_json::Value,
) -> Option<(String, crate::acl::approval_grant::RiskLevel)> {
    let action = skills_manage_lifecycle_action(args)?;
    Some((action.operation?, action.risk))
}

/// The `skills_manage` actions the tool accepts only under a grant bound to
/// their target. A unit test pins this list to the table above.
pub(crate) const SKILLS_MANAGE_GRANT_BOUND_ACTIONS: [&str; 12] = [
    "lifecycle_publish",
    "lifecycle_rollback",
    "lifecycle_import_executable",
    "lifecycle_experiment_admit",
    "lifecycle_experiment_run",
    "lifecycle_experiment_cancel",
    "lifecycle_experiment_recover",
    "lifecycle_experiment_review",
    "lifecycle_experiment_publish",
    "lifecycle_experiment_annotate",
    "lifecycle_experiment_rollback",
    "lifecycle_experiment_retire",
];

/// True when the call can only succeed with its own human approval: the tool
/// itself demands a signed one-shot grant bound to the exact target below the
/// `full` autonomy level (at `full` it asks nothing). Below `full` execution
/// upgrades an Allow decision to Ask for these, and
/// session allowlisting must never mint a grant for them. Derived from the same
/// table as `skills_manage_lifecycle_operation`.
pub(crate) fn requires_explicit_grant(tool: &str, args: &serde_json::Value) -> bool {
    tool == "skills_manage" && skills_manage_lifecycle_action(args).is_some_and(|action| action.grant_bound)
}

/// Match memory tools' gate identity exactly. The optional principal is the
/// runtime-authored backend argument, not a display sender or owner fallback.
pub(crate) fn memory_write_operation(principal: Option<&str>) -> String {
    let owner = principal
        .map(super::op_id::ref_for_owner)
        .unwrap_or_else(|| "default".to_owned());
    super::op_id::op_id("memory_store", "write", &[&owner])
}

pub(crate) fn memory_delete_operation(principal: Option<&str>, key: &str) -> String {
    let owner = principal
        .map(super::op_id::ref_for_owner)
        .unwrap_or_else(|| "default".to_owned());
    let key_ref = super::op_id::fingerprint16(key);
    super::op_id::op_id("memory_forget", "delete", &[&owner, &key_ref])
}

/// Resolve the parent without creating directories. Missing suffixes are
/// appended only after reaching an existing canonical directory. Dangling
/// symlinks and non-directory ancestors are refused.
pub(crate) async fn resolve_file_target(
    workspace: &std::path::Path,
    path: &str,
    allow_missing_parent: bool,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::{Error, ErrorKind};
    let full = super::path_policy::resolve_request_path(workspace, path)?;
    let name = full
        .file_name()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "file name missing"))?;
    let mut ancestor = full
        .parent()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "file parent missing"))?
        .to_path_buf();
    let mut missing = Vec::new();
    let mut resolved = loop {
        match tokio::fs::canonicalize(&ancestor).await {
            Ok(resolved) => {
                if !tokio::fs::metadata(&resolved).await?.is_dir() {
                    return Err(Error::new(ErrorKind::NotADirectory, "file parent is not a directory"));
                }
                break resolved;
            }
            Err(error) if allow_missing_parent && error.kind() == ErrorKind::NotFound => {
                match tokio::fs::symlink_metadata(&ancestor).await {
                    Ok(_) => return Err(Error::new(ErrorKind::InvalidInput, "unresolved existing file parent")),
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                let part = ancestor
                    .file_name()
                    .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "no existing file ancestor"))?
                    .to_os_string();
                missing.push(part);
                if !ancestor.pop() {
                    return Err(Error::new(ErrorKind::InvalidInput, "no existing file ancestor"));
                }
            }
            Err(error) => return Err(error),
        }
    };
    for part in missing.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved.join(name))
}

/// Resolve a file tool target at Full: [`super::path_policy::resolve_full_request_path`],
/// then symlinks are followed. An existing target is canonicalised; a
/// symlink whose target does not exist yet is followed link by link, so the
/// tool opens the resolved path. A missing plain target keeps its
/// normalised path.
pub async fn resolve_full_target(root: &std::path::Path, path: &str) -> std::io::Result<std::path::PathBuf> {
    /// The link chain bound, as the kernel's own symlink limit.
    const MAX_LINK_HOPS: usize = 40;
    let mut target = super::path_policy::resolve_full_request_path(root, path)?;
    for _ in 0..MAX_LINK_HOPS {
        if let Ok(resolved) = tokio::fs::canonicalize(&target).await {
            return Ok(resolved);
        }
        match tokio::fs::symlink_metadata(&target).await {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let link = tokio::fs::read_link(&target).await?;
                let base = target.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
                target = super::path_policy::resolve_full_request_path(&base, &link.to_string_lossy())?;
            }
            _ => return Ok(target),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "too many levels of symbolic links",
    ))
}

/// Use the same operation and risk for approval and the backend's own gate.
pub(crate) fn file_operation(
    tool: &str,
    workspace: &std::path::Path,
    target: &std::path::Path,
) -> (String, super::policy::ResourceRiskLevel, bool, bool) {
    let launch = crate::config::mcp_launch::is_workspace_launch_file(workspace, target);
    let git = !launch && super::git_launch::is_git_control_file(target);
    let action = if tool == "file_edit" { "edit" } else { "write" };
    let (verb, risk) = if launch {
        (
            format!("{action}-launch-definition"),
            super::policy::ResourceRiskLevel::High,
        )
    } else if git {
        (format!("{action}-git-control"), super::policy::ResourceRiskLevel::High)
    } else {
        (action.to_owned(), super::policy::ResourceRiskLevel::Medium)
    };
    (
        super::op_id::op_id(tool, &verb, &[&super::op_id::ref_for_file(target)]),
        risk,
        launch,
        git,
    )
}

/// The approval operation of a below-Full file write or edit whose target is
/// a workspace launch definition or a git control file: the target resolved by
/// the same confinement the tool's gate runs, then [`file_operation`]. `None`
/// for any other target (those keep the `{tool}:{verb}:*` grant) and for a
/// path the confinement refuses. The grant names the target the mint saw, so
/// a path that resolves elsewhere by the time the gate runs is refused.
pub(crate) async fn confined_file_approval_operation(
    tool: &str,
    security: &super::SecurityPolicy,
    working_root: &std::path::Path,
    path: &str,
    allow_missing_parent: bool,
) -> Option<(String, crate::acl::approval_grant::RiskLevel)> {
    let target = super::path_policy::confine_file_target(security, working_root, path, allow_missing_parent)
        .await
        .ok()?
        .ok()?;
    let (operation, risk, launch, git) = file_operation(tool, &security.workspace_dir, &target);
    (launch || git).then(|| (operation, super::policy::resource_risk_to_acl(risk)))
}

/// The operation `chat_profile_update` checks: the chat the execution service
/// authors into the call's `_prx_scope`, trimmed as the tool reads it. The one
/// derivation behind the tool's gate and the approved-call grant.
pub(crate) fn chat_profile_update_operation(channel: &str, chat_id: &str) -> String {
    super::op_id::op_id(
        "chat_profile_update",
        "update",
        &[&format!("{}:{}", channel.trim(), chat_id.trim())],
    )
}

/// The tools whose gate operation the tool itself resolves from read-only
/// state (a resolved path, the bytes of a plugin source) before the mint; see
/// `Tool::resolve_approval_operation`.
const RESOLVED_AT_CALL: [&str; 3] = ["file_write", "file_edit", "wasm_plugins_manage"];

/// True when an approved call of `tool` takes its grant operation from the
/// tool's own resolution (`Tool::resolve_approval_operation`).
#[must_use]
pub(crate) fn resolves_at_call(tool: &str) -> bool {
    RESOLVED_AT_CALL.contains(&tool)
}

/// What a grant mint knows about one call besides its name and arguments.
/// Every field comes from the execution service, never from the call.
#[derive(Clone, Copy, Default)]
pub(crate) struct CallGrantInputs<'a> {
    /// The capability catalog the call was admitted from.
    pub(crate) catalog: Option<&'a crate::tools::capability::catalog::CapabilityCatalog>,
    /// The channel and chat id the service authors into the call's `_prx_scope`.
    pub(crate) scope_target: Option<(&'a str, &'a str)>,
    /// The operation the called tool resolved for this call, for the tools of
    /// [`resolves_at_call`].
    pub(crate) resolved: Option<(&'a str, crate::acl::approval_grant::RiskLevel)>,
}

#[cfg(test)]
mod grant_requirement_tests {
    use super::{GrantOp, grant_op_for_call, requires_explicit_grant};
    use serde_json::json;

    #[test]
    fn http_approval_is_origin_scoped_and_rejects_invalid_urls() {
        for raw in ["file:///tmp/test", "not a URL", "https://"] {
            assert!(grant_op_for_call("http_request", &json!({"url":raw})).is_none());
        }
        assert!(
            matches!(grant_op_for_call("http_request", &json!({"url":"https://example.com:443/path?q=value"})),
            Some(GrantOp::ResourceExact(operation, _)) if operation == "http_request:request:https://example.com")
        );
    }

    /// The three actions `SkillsManageTool::authorize` refuses without a signed
    /// one-shot grant bound to the target, with and without their target
    /// arguments (an incomplete call is still asked, then refused by the tool).
    #[test]
    fn exactly_the_grant_bound_lifecycle_actions_require_an_explicit_grant() {
        let revision = format!("r1-{}", "0".repeat(64));
        for args in [
            json!({"action": "lifecycle_publish", "proposal_id": "prop-1"}),
            json!({"action": "lifecycle_publish"}),
            json!({"action": "lifecycle_rollback", "skill_id": "a", "revision_id": revision, "expected_generation": 1}),
            json!({"action": "lifecycle_rollback", "skill_id": "a"}),
            json!({"action": "lifecycle_import_executable", "source": "/x", "revision_id": revision}),
            json!({"action": "lifecycle_import_executable"}),
        ] {
            assert!(requires_explicit_grant("skills_manage", &args), "{args}");
        }
        // Cancel only closes a proposal: the tool grant-binds it under
        // supervised autonomy through the ordinary gate, not at full.
        for args in [
            json!({"action": "lifecycle_cancel", "proposal_id": "prop-1"}),
            json!({"action": "lifecycle_status"}),
            json!({"action": "lifecycle_list"}),
            json!({"action": "lifecycle_inspect", "proposal_id": "prop-1"}),
            json!({"action": "create", "name": "x"}),
            json!({"action": "enable", "name": "x"}),
            json!({"action": "lifecycle_force_close", "proposal_id": "prop-1"}),
            json!({}),
        ] {
            assert!(!requires_explicit_grant("skills_manage", &args), "{args}");
        }
        // Only skills_manage: the same arguments on another tool are not it.
        assert!(!requires_explicit_grant(
            "shell",
            &json!({"action": "lifecycle_publish", "proposal_id": "prop-1"})
        ));
    }

    #[test]
    fn the_published_action_list_matches_the_table() {
        use super::SKILLS_MANAGE_GRANT_BOUND_ACTIONS;
        for action in SKILLS_MANAGE_GRANT_BOUND_ACTIONS {
            assert!(
                requires_explicit_grant("skills_manage", &json!({"action": action})),
                "{action}"
            );
        }
        for action in ["lifecycle_cancel", "lifecycle_status", "create", "enable"] {
            assert!(!SKILLS_MANAGE_GRANT_BOUND_ACTIONS.contains(&action));
            assert!(
                !requires_explicit_grant("skills_manage", &json!({"action": action})),
                "{action}"
            );
        }
    }

    /// The predicate and the minted operation come from one table: every call
    /// that mints a lifecycle operation other than cancel requires the grant.
    #[test]
    fn the_predicate_agrees_with_the_minted_operation() {
        let revision = format!("r1-{}", "0".repeat(64));
        for args in [
            json!({"action": "lifecycle_publish", "proposal_id": "prop-1"}),
            json!({"action": "lifecycle_cancel", "proposal_id": "prop-1"}),
            json!({"action": "lifecycle_rollback", "skill_id": "a", "revision_id": revision, "expected_generation": 1}),
            json!({"action": "lifecycle_import_executable", "source": "/x", "revision_id": revision}),
        ] {
            let minted = matches!(
                grant_op_for_call("skills_manage", &args),
                Some(GrantOp::ResourceExact(..))
            );
            assert!(minted, "{args}");
            assert_eq!(
                requires_explicit_grant("skills_manage", &args),
                args.get("action").and_then(serde_json::Value::as_str) != Some("lifecycle_cancel"),
                "{args}"
            );
        }
    }
}
