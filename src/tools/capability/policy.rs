//! Operator exclusions, the Plan intercept classifier and owner-isolation
//! identity rules shared by capability consumers.

/// Return whether a core dependency may be exposed under the turn's explicit
/// exclusions, so prompt compilers do not advertise unavailable capabilities.
pub fn core_dependency_is_available(name: &str, config: &crate::config::ToolTieringConfig) -> bool {
    !config.always_exclude.iter().any(|excluded| excluded == name)
}

/// The existing Plan scheduler classifier; unknown tools remain intercepted.
pub(crate) fn plan_intercepts_tool(name: &str) -> bool {
    !matches!(
        name,
        // Read & planning tools: safe to run in plan mode.
        "file_read"
            | "code_search"
            | "code_outline"
            | "find_files"
            | "git_inspect"
            | "build_diagnostics"
            | "task_plan"
            | "grep"
            | "web_search"
            | "web_search_tool"
            | "web_fetch"
            | "memory_recall"
            | "memory_search"
            | "memory_get"
            | "transcript_history_lookup"
            | "transcript_search"
            | "document_search"
            | "document_get_chunk"
            | "sessions_list"
            | "sessions_history"
            | "session_status"
            | "agents_list"
            | "os_permissions_status"
            | "instance_awareness"
            | "browser_session_status"
            | "render_ui"
            | "ui_action"
            | "image_info"
            | "hardware_board_info"
            | "hardware_memory_map"
            | "hardware_memory_read"
    )
}

/// Tools that enforce per-owner isolation for an owner-isolated origin
/// (V02-R9 / OQ-21).
///
/// An owner-isolated context — today an externally authenticated MCP caller —
/// may execute only these. Stateful tools rebuild their principal from the service-authored
/// `_prx_scope` and applies [`crate::tools::execution::scope_requires_owner_match`] (or the run registry's
/// owner scope) to every row it reads or deletes. Every other tool is refused:
/// autonomy approval is not consulted at `AutonomyLevel::Full`, so the operator's
/// `mcp_server.exposed_tools` list would otherwise be the only boundary between
/// an external caller and a mutating tool that does not scope its effect by
/// owner. A tool joins this list only once it is owner-aware or reads no private
/// runtime state. Web search is stateless; its provider key and quota are shared.
///
/// Gateway and terminal registrations share the same run registry for
/// `session_status` and `sessions_send`; both enforce its owner scope.
pub const OWNER_ISOLATION_AWARE_TOOLS: &[&str] = &[
    // Stateless public web reads; no access to another owner's local data.
    "web_search_tool",
    // Requires the admitted source-bound port; JSON scope cannot authorize it.
    "capability_search",
    "memory_search",
    "memory_recall",
    "memory_get",
    "transcript_search",
    "document_search",
    "document_get_chunk",
    "sessions_list",
    "sessions_history",
    "sessions_send",
    "session_status",
    "memory_forget",
    // Confines its write to the caller's own keys (owner_predicate::
    // isolated_store_owner / store_conflict_guard on both adapters).
    "memory_store",
    // Refuses host paths and non-private visibility for an isolated caller and
    // stores under an owner-namespaced document id (document_ingest.rs).
    // `document_sync` always takes a host path, so it is never admitted.
    "document_ingest",
    // The tool restricts isolated callers to owner-bound proposal reads/cancellation.
    // Shared projection, executable import and legacy workspace actions are refused.
    "skills_manage",
    // `cron` stays off this list. Visibility filtering does not make a shell
    // command safe for an owner-isolated origin. The HTTP cron routes are a
    // restricted subset: they call the store and the scheduler directly.
];

/// Both public identity and actual backend must name the audited implementation.
pub(crate) fn admits_owner_isolated_identity(public_name: &str, backend_name: &str) -> bool {
    (backend_name == public_name && OWNER_ISOLATION_AWARE_TOOLS.contains(&public_name))
        || (backend_name == "skills_manage"
            && matches!(public_name, "lifecycle_status" | "lifecycle_list" | "lifecycle_inspect"))
}

#[cfg(test)]
mod owner_isolation_tests {
    #[test]
    fn owner_isolation_requires_actual_audited_backend_identity() {
        assert!(super::admits_owner_isolated_identity(
            "web_search_tool",
            "web_search_tool"
        ));
        assert!(!super::admits_owner_isolated_identity("web_search_tool", "mcp"));
        assert!(!super::admits_owner_isolated_identity("web_search", "web_search_tool"));
        assert!(super::admits_owner_isolated_identity("skills_manage", "skills_manage"));
        assert!(!super::admits_owner_isolated_identity("skills_manage", "mcp"));
        assert!(!super::admits_owner_isolated_identity("shell", "shell"));
        assert!(super::admits_owner_isolated_identity("memory_search", "memory_search"));
        assert!(!super::admits_owner_isolated_identity("memory_search", "mcp"));
        assert!(!super::admits_owner_isolated_identity(
            "prx_memory_alias",
            "memory_search"
        ));
        assert!(!super::admits_owner_isolated_identity("file_write", "file_write"));
        assert!(!super::admits_owner_isolated_identity("file_edit", "file_edit"));
    }
}
