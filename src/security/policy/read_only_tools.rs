//! Phase 1 read-only tool inventory for unified policy and parallel tool scheduling.

/// Phase 1 read-only tool name list — the **single source of truth** for the
/// "no side effects" classification.
///
/// These tools have no side effects, so they are always `Allow`ed (even under
/// `read_only`) and never require approval. Both the unified [`decide`] entry
/// point (via [`is_read_only_tool`]) and the agent loop's parallel scheduler
/// classify read-only tools through this one list, so the two can never drift.
/// Phase 2 replaces this hard-coded list with the dynamic
/// [`super::ToolOperation::Read`] / risk classification driven by the `Tool` trait.
/// Keep this conservative: only genuinely observational tools belong here, and
/// every entry must be a real registered tool name.
///
/// [`decide`]: super::SecurityPolicy::decide
pub const READ_ONLY_TOOLS: &[&str] = &[
    "capability_search",
    // Filesystem / memory reads.
    "file_read",
    "code_search",
    "code_outline",
    "find_files",
    "git_inspect",
    "build_diagnostics",
    "memory_recall",
    "memory_search",
    "memory_get",
    "transcript_history_lookup",
    "transcript_search",
    // Document retrieval (RAG) reads.
    "document_search",
    "document_get_chunk",
    "skills_list",
    "lifecycle_status",
    "lifecycle_list",
    "lifecycle_inspect",
    "skill_read",
    "wasm_plugins_status",
    "hooks_status",
    "mcp_status",
    // Web reads.
    "web_fetch",
    "web_search_tool",
    // Media inspection (metadata only, no mutation).
    "image_info",
    // Session / cron / agent / instance introspection.
    "sessions_list",
    "sessions_history",
    "session_status",
    "agents_list",
    "os_permissions_status",
    "instance_awareness",
    "browser_session_status",
    // Declarative A2UI / AG-UI client projections (no host side effects).
    "render_ui",
    "ui_action",
    // Hardware introspection (read board info / memory / registers only).
    "hardware_board_info",
    "hardware_memory_map",
    "hardware_memory_read",
];

/// Returns `true` when `tool_name` is a Phase 1 read-only (no-side-effect) tool.
#[must_use]
pub fn is_read_only_tool(tool_name: &str) -> bool {
    READ_ONLY_TOOLS.contains(&tool_name)
}
