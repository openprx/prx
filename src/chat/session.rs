//! Chat session persistence — schema-versioned conversation storage.
//!
//! Each `ChatSession` captures a full conversation (turns, metadata, timestamps)
//! and can be serialized/deserialized for persistence via the Memory backend.

use crate::agent::turn_contracts::ChatMode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Current schema version — bump on breaking changes to the session format.
pub const SCHEMA_VERSION: u32 = 1;

/// Memory category key prefix for stored sessions.
pub const SESSION_MEMORY_PREFIX: &str = "chat_session";

/// A single turn in the conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatTurn {
    /// "user", "assistant", or "system"
    pub role: String,
    /// The message content
    pub content: String,
    /// When this turn was recorded
    pub timestamp: DateTime<Utc>,
    /// Optional summary of tool calls made during this turn
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallSummary>,
    /// Provenance: the turn is a context handoff note the compaction code
    /// wrote (kept through later compactions, loads, branches and rewinds),
    /// never a model reply. Only such a turn's note may be persisted under
    /// the handoff sanitizing exception.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context_handoff: bool,
    /// The runtime's record of the tool calls this assistant reply made,
    /// replayed to the provider with the reply. `None` for every turn that
    /// was not recorded through a driver turn (user turns, untracked paths,
    /// turns saved before the record existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_evidence: Option<crate::agent::tool_evidence::TurnToolEvidence>,
    /// Event id of the `message.created` row that stores this turn, when the
    /// terminal knows it. Provenance of a later context switch resolves the
    /// turn to exactly that row. `None` for turns saved before the field
    /// existed and for turns whose row is not known; older binaries ignore
    /// the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
}

/// Condensed record of a tool call for session replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallSummary {
    pub name: String,
    pub args_preview: String,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
}

/// Per-provider-call token usage recorded for a chat session or child agent
/// session.
pub type MainSessionTokenUsageRecord = crate::llm::route_decision::MeteredTokenUsageRecord;

/// Backward-compatible neutral name for child-session usage propagation.
pub type SessionTokenUsageRecord = MainSessionTokenUsageRecord;

/// Cumulative token/cost summary derived from usage records.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct MainSessionTokenUsageSummary {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub reported_tokens: u64,
    pub estimated_tokens: u64,
    pub request_count: u64,
    pub known_cost_usd: f64,
    pub unknown_cost_requests: u64,
    /// Unpriced records settled by subscription (CF-R8): not unknown cost.
    #[serde(default)]
    pub subscription_requests: u64,
}

/// Backward-compatible neutral name for shared token usage display.
pub type SessionTokenUsageSummary = MainSessionTokenUsageSummary;

impl MainSessionTokenUsageSummary {
    #[must_use]
    pub const fn has_usage(self) -> bool {
        self.total_tokens > 0 || self.prompt_tokens > 0 || self.completion_tokens > 0
    }

    #[must_use]
    pub const fn has_estimates(self) -> bool {
        self.estimated_tokens > 0
    }

    #[must_use]
    pub const fn cost_is_unknown(self) -> bool {
        self.unknown_cost_requests > 0
    }

    #[must_use]
    pub fn from_records(records: &[MainSessionTokenUsageRecord]) -> Self {
        let mut summary = Self::default();
        for record in records {
            summary.request_count = summary.request_count.saturating_add(1);
            summary.prompt_tokens = summary.prompt_tokens.saturating_add(record.prompt_tokens);
            summary.completion_tokens = summary.completion_tokens.saturating_add(record.completion_tokens);
            summary.total_tokens = summary.total_tokens.saturating_add(record.total_tokens);
            summary.cache_creation_input_tokens = summary
                .cache_creation_input_tokens
                .saturating_add(record.cache_creation_input_tokens);
            summary.cache_read_input_tokens = summary
                .cache_read_input_tokens
                .saturating_add(record.cache_read_input_tokens);
            match record.source {
                crate::llm::route_decision::TokenUsageSource::Reported => {
                    summary.reported_tokens = summary.reported_tokens.saturating_add(record.total_tokens);
                }
                crate::llm::route_decision::TokenUsageSource::Estimated => {
                    summary.estimated_tokens = summary.estimated_tokens.saturating_add(record.total_tokens);
                }
            }
            if let Some(cost) = record.cost_usd.filter(|cost| cost.is_finite() && *cost >= 0.0) {
                summary.known_cost_usd += cost;
            } else if record.settlement_class == Some(crate::llm::route_decision::UsageSettlementClass::Subscription) {
                summary.subscription_requests = summary.subscription_requests.saturating_add(1);
            } else {
                summary.unknown_cost_requests = summary.unknown_cost_requests.saturating_add(1);
            }
        }
        summary
    }
}

/// Compact token count used by status bars, `/cost`, and child-session rows.
#[must_use]
pub fn format_token_count_compact(tokens: u64) -> String {
    if tokens >= 10_000_000 {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Format a non-negative USD cost for compact chat display.
#[must_use]
pub fn format_cost_usd(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        "$0.0000".to_string()
    } else if cost >= 1.0 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.4}")
    }
}

/// A cost on a chat line: two decimals, four only between $0 and $0.01.
#[must_use]
pub fn format_cost_usd_short(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        "$0.00".to_owned()
    } else if cost < 0.01 {
        format!("${cost:.4}")
    } else {
        format!("${cost:.2}")
    }
}

/// Usage of one session in the chat's row grammar: `~12.3k tok · $0.00`
/// (the same cost rule as the status line), `None` without usage.
#[must_use]
pub fn format_session_usage_short(summary: SessionTokenUsageSummary) -> Option<String> {
    if !summary.has_usage() {
        return None;
    }
    let prefix = if summary.has_estimates() { "~" } else { "" };
    let cost = match (summary.cost_is_unknown(), summary.subscription_requests) {
        (true, 0) => "cost unknown".to_owned(),
        (false, 0) => format_cost_usd_short(summary.known_cost_usd),
        _ => format_session_cost(summary),
    };
    Some(format!(
        "{prefix}{} tok \u{00B7} {cost}",
        format_token_count_compact(summary.total_tokens)
    ))
}

/// Display compact usage for one session row, returning `None` when no usage is
/// known. Estimated totals get a leading `~`; known costs are shown, while
/// unpriced requests explicitly render as unknown instead of `$0`.
#[must_use]
pub fn format_session_token_usage_inline(summary: SessionTokenUsageSummary) -> Option<String> {
    if !summary.has_usage() {
        return None;
    }
    let prefix = if summary.has_estimates() { "~" } else { "" };
    let mut out = format!("{prefix}{} tok", format_token_count_compact(summary.total_tokens));
    if summary.cost_is_unknown() && summary.subscription_requests == 0 {
        out.push_str(" | cost unknown");
    } else {
        out.push_str(" | ");
        out.push_str(&format_session_cost(summary));
    }
    Some(out)
}

/// The cost label of a session summary (CF-R8): `subscription` when every
/// unpriced record is subscription-settled (after the known cost, if any),
/// `cost unknown (known $x; N subscription)` when subscription and unknown
/// records mix, `cost unknown (known $x)` / `cost unknown` otherwise.
#[must_use]
pub fn format_session_cost(summary: SessionTokenUsageSummary) -> String {
    let known = format_cost_usd(summary.known_cost_usd);
    match (summary.cost_is_unknown(), summary.subscription_requests) {
        (true, 0) if summary.known_cost_usd > 0.0 => format!("cost unknown (known {known})"),
        (true, 0) => "cost unknown".to_owned(),
        (true, subscription) => format!("cost unknown (known {known}; {subscription} subscription)"),
        (false, 0) => known,
        (false, _) if summary.known_cost_usd > 0.0 => format!("{known} + subscription"),
        (false, _) => "subscription".to_owned(),
    }
}

#[must_use]
pub fn summarize_session_token_usage(records: &[SessionTokenUsageRecord]) -> Option<SessionTokenUsageSummary> {
    let summary = SessionTokenUsageSummary::from_records(records);
    summary.has_usage().then_some(summary)
}

/// A complete chat session with versioned schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSession {
    /// Unique session identifier
    pub id: String,
    /// Schema version for migration support
    pub schema_version: u32,
    /// Human-readable title (auto-generated or user-set)
    pub title: String,
    /// Provider used for this session
    pub provider: String,
    /// Model used for this session
    pub model: String,
    /// When the session was created
    pub created_at: DateTime<Utc>,
    /// When the session was last updated
    pub updated_at: DateTime<Utc>,
    /// Ordered conversation turns
    pub turns: Vec<ChatTurn>,
    /// Optional stable project key attributed from `.prx-project-id`, canonical
    /// git common-dir, or `runtime.workdir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    /// Canonical working directory active when this session was created/resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Optional logical child identity in this registry record (no live handles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_session: Option<crate::chat::sessions::child::ChildSessionMetadata>,
    /// Summaries of child sessions (agent / shell / pty) that ran during
    /// this chat session (v4). Persisted so a reloaded chat session can show
    /// what its background tasks produced. Reload restores **summaries only** —
    /// it never revives a process, sub-agent, or PTY. `#[serde(default)]` keeps
    /// older session blobs (written before v4) loadable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_sessions: Vec<crate::chat::sessions::PersistedSessionSummary>,
    /// Main chat token usage records. These are main-session only; child session
    /// token propagation is intentionally deferred to token metering Phase 4.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub token_usage_records: Vec<MainSessionTokenUsageRecord>,
    /// Active interaction mode (plan/edit/auto). Not persisted to JSON so
    /// resumed sessions always start back in the default mode — the user
    /// re-issues `/plan` if they want it.
    #[serde(skip)]
    pub mode: ChatMode,
}

/// Display row for the saved chat-session history picker.
///
/// This is deliberately separate from child-TUI `SwitcherEntry`: these entries
/// represent persisted chat histories, not live child sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSessionPickerEntry {
    pub id: String,
    pub title: String,
    pub turn_count: usize,
    pub updated_at: DateTime<Utc>,
    pub provider: String,
    pub model: String,
    pub is_current: bool,
}

impl SavedSessionPickerEntry {
    #[must_use]
    pub fn from_session(session: &ChatSession, current_session_id: &str) -> Self {
        Self {
            id: session.id.clone(),
            title: session.title.clone(),
            turn_count: session.turn_count(),
            updated_at: session.updated_at,
            provider: session.provider.clone(),
            model: session.model.clone(),
            is_current: session.id == current_session_id,
        }
    }
}

/// Overlay state for the saved chat-session history picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSessionPickerState {
    pub entries: Vec<SavedSessionPickerEntry>,
    pub selected: usize,
}

impl SavedSessionPickerState {
    #[must_use]
    pub const fn new(entries: Vec<SavedSessionPickerEntry>) -> Self {
        Self { entries, selected: 0 }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    pub const fn clamp_selected(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.entries.len().saturating_sub(1);
        if self.selected > last {
            self.selected = last;
        }
    }

    pub const fn select_prev(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn select_next(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.entries.len().saturating_sub(1);
        self.selected = self.selected.saturating_add(1).min(last);
    }

    #[must_use]
    pub fn selected_entry(&self) -> Option<&SavedSessionPickerEntry> {
        self.entries.get(self.selected)
    }
}

impl ChatSession {
    /// Create a new empty session.
    pub fn new(provider: &str, model: &str) -> Self {
        let now = Utc::now();
        Self {
            id: new_chat_session_id(),
            schema_version: SCHEMA_VERSION,
            title: String::new(),
            provider: provider.to_string(),
            model: model.to_string(),
            created_at: now,
            updated_at: now,
            turns: Vec::new(),
            project_key: None,
            working_dir: None,
            child_session: None,
            background_sessions: Vec::new(),
            token_usage_records: Vec::new(),
            mode: ChatMode::default(),
        }
    }

    /// Update the interactive mode for this session.
    pub const fn set_mode(&mut self, mode: ChatMode) {
        self.mode = mode;
    }

    /// Add a user turn.
    pub fn add_user_turn(&mut self, content: &str) {
        self.turns.push(ChatTurn {
            role: "user".to_string(),
            content: content.to_string(),
            timestamp: Utc::now(),
            tool_calls: Vec::new(),
            context_handoff: false,
            tool_evidence: None,
            event_id: None,
        });
        self.updated_at = Utc::now();

        // Auto-title from first user message if title is empty
        if self.title.is_empty() {
            self.title = truncate_title(content);
        }
    }

    /// Add an assistant turn with optional tool call summaries.
    pub fn add_assistant_turn(&mut self, content: &str, tool_calls: Vec<ToolCallSummary>) {
        self.turns.push(ChatTurn {
            role: "assistant".to_string(),
            content: content.to_string(),
            timestamp: Utc::now(),
            tool_calls,
            context_handoff: false,
            tool_evidence: None,
            event_id: None,
        });
        self.updated_at = Utc::now();
    }

    /// Number of turns in this session.
    pub const fn turn_count(&self) -> usize {
        self.turns.len()
    }

    /// Upsert a background-session summary (v4), dedup by id. A later record for
    /// the same id replaces the earlier one. Records **summary only** — never
    /// revives a process / sub-agent / PTY. Mirrors the Redux reducer's
    /// `reduce_background_session_recorded` so the legacy (non-TUI) persistence
    /// path stores the same data.
    pub fn record_background_session(&mut self, summary: crate::chat::sessions::PersistedSessionSummary) {
        if let Some(existing) = self.background_sessions.iter_mut().find(|s| s.id == summary.id) {
            *existing = summary;
        } else {
            self.background_sessions.push(summary);
        }
    }

    pub fn record_provider_usage(
        &mut self,
        outcome: &crate::llm::route_decision::ProviderExecutionOutcome,
        cost_config: &crate::config::schema::CostConfig,
    ) -> Option<MainSessionTokenUsageRecord> {
        let record = MainSessionTokenUsageRecord::from_provider_outcome(outcome, cost_config)?;
        self.record_usage_settlement(record)
    }

    /// Project a metered terminal settlement into the session ledger exactly
    /// once. Returns the inserted record, or `None` for a replay.
    pub fn record_usage_settlement(
        &mut self,
        record: MainSessionTokenUsageRecord,
    ) -> Option<MainSessionTokenUsageRecord> {
        if let Some(settlement_id) = record.settlement_id.as_deref()
            && self
                .token_usage_records
                .iter()
                .any(|existing| existing.settlement_id.as_deref() == Some(settlement_id))
        {
            return None;
        }
        self.token_usage_records.push(record.clone());
        Some(record)
    }

    #[must_use]
    pub fn token_usage_summary(&self) -> MainSessionTokenUsageSummary {
        MainSessionTokenUsageSummary::from_records(&self.token_usage_records)
    }

    /// Memory key for storing this session.
    ///
    /// Chat is the one session subsystem whose durable key is **not** derived
    /// through [`crate::runtime::RuntimeEnvelope::canonical_session_key`]: the
    /// whole session is persisted as a single JSON blob under
    /// `chat_session:{id}` (a session-id basis, no channel/sender/recipient
    /// component). This `session-id` form is kept deliberately — the recipient-
    /// aware durable-key migration is deferred to a dedicated wave (see the D7
    /// session-contract notes on `canonical_session_key`). Chat still derives a
    /// consistent canonical identity at the envelope layer for cross-mode recall;
    /// only this blob storage key stays on the legacy format.
    pub fn memory_key(&self) -> String {
        format!("{SESSION_MEMORY_PREFIX}:{}", self.id)
    }

    /// Serialize to JSON for persistence.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Deserialize from JSON.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

fn new_chat_session_id() -> String {
    let uuid = Uuid::new_v4();
    let mut id = String::with_capacity("chat-".len() + 32);
    id.push_str("chat-");
    for byte in uuid.as_bytes() {
        id.push(char::from(b'a' + (byte >> 4)));
        id.push(char::from(b'a' + (byte & 0x0f)));
    }
    id
}

/// Truncate content to a title (max 50 chars, break at word boundary).
pub(crate) fn truncate_title(content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.chars().count() <= 50 {
        return trimmed.to_string();
    }
    // Find a word boundary near 50 chars
    let mut end = 0;
    for (i, _) in trimmed.char_indices() {
        if i > 50 {
            break;
        }
        end = i;
    }
    // Try to break at a space
    trimmed[..end].rfind(' ').map_or_else(
        || format!("{}...", &trimmed[..end]),
        |space_pos| format!("{}...", &trimmed[..space_pos]),
    )
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_has_correct_defaults() {
        let session = ChatSession::new("openrouter", "anthropic/claude-sonnet-4");
        assert_eq!(session.schema_version, SCHEMA_VERSION);
        assert_eq!(session.provider, "openrouter");
        assert_eq!(session.model, "anthropic/claude-sonnet-4");
        assert!(session.title.is_empty(), "expected an empty value");
        assert!(session.turns.is_empty());
        assert!(session.id.starts_with("chat-"));
        assert!(session.id.chars().all(|ch| ch == '-' || ch.is_ascii_lowercase()));
    }

    #[test]
    fn add_user_turn_auto_titles() {
        let mut session = ChatSession::new("test", "test-model");
        session.add_user_turn("Hello, help me with Rust programming");
        assert_eq!(session.turn_count(), 1);
        assert_eq!(session.title, "Hello, help me with Rust programming");
    }

    #[test]
    fn title_truncation() {
        let long = "This is a very long message that exceeds fifty characters and should be truncated at a word boundary somewhere around here";
        let title = truncate_title(long);
        assert!(title.len() <= 55); // 50 + "..."
        assert!(title.ends_with("..."));
    }

    #[test]
    fn serialization_roundtrip() {
        let mut session = ChatSession::new("provider", "model");
        session.add_user_turn("test input");
        session.add_assistant_turn(
            "test response",
            vec![ToolCallSummary {
                name: "shell".to_string(),
                args_preview: "ls -la".to_string(),
                success: true,
                task_id: None,
                sequence: None,
            }],
        );

        let json = session.to_json().unwrap();
        let restored = ChatSession::from_json(&json).unwrap();
        assert_eq!(restored.id, session.id);
        assert_eq!(restored.turn_count(), 2);
        assert_eq!(restored.turns[1].tool_calls.len(), 1);
        assert_eq!(restored.turns[1].tool_calls[0].name, "shell");
    }

    #[test]
    fn memory_key_format() {
        let session = ChatSession::new("p", "m");
        let key = session.memory_key();
        assert!(key.starts_with("chat_session:"));
        assert!(key.len() > "chat_session:".len());
    }

    fn sample_summary(id: &str, status: &str) -> crate::chat::sessions::PersistedSessionSummary {
        crate::chat::sessions::PersistedSessionSummary {
            id: id.to_string(),
            seq: 1,
            kind: "agent".to_string(),
            origin: "user".to_string(),
            status: status.to_string(),
            title: "do the thing".to_string(),
            summary: "all done".to_string(),
            token_usage_records: Vec::new(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn background_sessions_round_trip() {
        let mut session = ChatSession::new("p", "m");
        session.record_background_session(sample_summary("run-1", "completed"));
        session.record_background_session(sample_summary("run-2", "failed"));

        let json = session.to_json().expect("test: serialize");
        let restored = ChatSession::from_json(&json).expect("test: deserialize");
        assert_eq!(restored.background_sessions.len(), 2);
        assert_eq!(restored.background_sessions[0].id, "run-1");
        assert_eq!(restored.background_sessions[0].status, "completed");
        assert_eq!(restored.background_sessions[1].status, "failed");
    }

    #[test]
    fn old_format_without_background_sessions_still_loads() {
        // A pre-v4 blob has no `background_sessions` key at all. `#[serde(default)]`
        // must let it deserialize with an empty vec rather than failing.
        let legacy = r#"{
            "id": "abc",
            "schema_version": 1,
            "title": "old",
            "provider": "p",
            "model": "m",
            "created_at": "2024-01-01T00:00:00Z",
            "updated_at": "2024-01-01T00:00:00Z",
            "turns": []
        }"#;
        let restored = ChatSession::from_json(legacy).expect("test: legacy blob must load");
        assert_eq!(restored.id, "abc");
        assert!(restored.background_sessions.is_empty(), "expected an empty value");
    }

    #[test]
    fn empty_background_sessions_are_not_serialized() {
        // skip_serializing_if keeps the wire format identical to pre-v4 when no
        // child sessions ran, so nothing changes for the common case.
        let session = ChatSession::new("p", "m");
        let json = session.to_json().expect("test: serialize");
        assert!(!json.contains("background_sessions"));
    }

    #[test]
    fn record_background_session_upserts_by_id() {
        let mut session = ChatSession::new("p", "m");
        session.record_background_session(sample_summary("run-1", "running"));
        // A later record for the same id replaces the earlier one (e.g. a
        // terminal status superseding an interim one). No duplicate is added.
        let mut updated = sample_summary("run-1", "completed");
        updated.summary = "finished cleanly".to_string();
        session.record_background_session(updated);

        assert_eq!(session.background_sessions.len(), 1);
        assert_eq!(session.background_sessions[0].status, "completed");
        assert_eq!(session.background_sessions[0].summary, "finished cleanly");
    }

    #[test]
    fn provider_usage_record_computes_cost_when_cost_tracking_disabled() {
        let decision = crate::llm::route_decision::RouteDecision::single_candidate("openai", "gpt-4o-mini");
        let outcome = crate::llm::route_decision::ProviderExecutionOutcome::success_for_decision_with_usage(
            &decision,
            Utc::now(),
            crate::llm::route_decision::TokenUsage::reported(Some(1_000), Some(500), Some(1_500)),
        );
        let config = crate::config::schema::CostConfig::default();

        let record = MainSessionTokenUsageRecord::from_provider_outcome(&outcome, &config)
            .expect("reported usage should produce a record");

        assert_eq!(record.prompt_tokens, 1_000);
        assert_eq!(record.completion_tokens, 500);
        assert_eq!(record.total_tokens, 1_500);
        assert_eq!(record.source, crate::llm::route_decision::TokenUsageSource::Reported);
        let cost = record.cost_usd.expect("default openai price should compute cost");
        assert!(
            (cost - 0.000_45).abs() < 0.000_000_1,
            "cost should be computed independently of cost.enabled: {cost}"
        );
    }

    #[test]
    fn provider_usage_record_leaves_subscription_billed_kimi_code_cost_unknown() {
        let decision = crate::llm::route_decision::RouteDecision::single_candidate("kimi-code", "k3");
        let outcome = crate::llm::route_decision::ProviderExecutionOutcome::success_for_decision_with_usage(
            &decision,
            Utc::now(),
            crate::llm::route_decision::TokenUsage::reported(Some(1_000), Some(500), Some(1_500)),
        );

        let record =
            MainSessionTokenUsageRecord::from_provider_outcome(&outcome, &crate::config::schema::CostConfig::default())
                .expect("reported usage should produce a record");

        assert_eq!(record.prompt_tokens, 1_000);
        assert_eq!(record.completion_tokens, 500);
        assert_eq!(record.total_tokens, 1_500);
        assert_eq!(record.source, crate::llm::route_decision::TokenUsageSource::Reported);
        assert_eq!(record.cost_usd, None);
    }

    #[test]
    fn provider_usage_record_marks_ollama_cost_unknown() {
        let decision = crate::llm::route_decision::RouteDecision::single_candidate("ollama", "llama3");
        let outcome = crate::llm::route_decision::ProviderExecutionOutcome::success_for_decision_with_usage(
            &decision,
            Utc::now(),
            crate::llm::route_decision::TokenUsage::estimated(None, Some(100), Some(100)),
        );

        let record =
            MainSessionTokenUsageRecord::from_provider_outcome(&outcome, &crate::config::schema::CostConfig::default())
                .expect("estimated usage should produce a record");

        assert_eq!(record.source, crate::llm::route_decision::TokenUsageSource::Estimated);
        assert_eq!(record.total_tokens, 100);
        assert_eq!(record.cost_usd, None);
    }

    #[test]
    fn usage_settlement_replay_is_projected_once() {
        let decision = crate::llm::route_decision::RouteDecision::single_candidate("openai", "gpt-4o-mini");
        let outcome = crate::llm::route_decision::ProviderExecutionOutcome::success_for_decision_with_usage(
            &decision,
            Utc::now(),
            crate::llm::route_decision::TokenUsage::reported(Some(10), Some(5), Some(15)),
        );
        let mut record =
            MainSessionTokenUsageRecord::from_provider_outcome(&outcome, &crate::config::schema::CostConfig::default())
                .expect("reported usage should produce a settlement");
        record.settlement_id = Some("turn-1".to_string());
        let mut session = ChatSession::new("openai", "gpt-4o-mini");

        assert!(session.record_usage_settlement(record.clone()).is_some());
        assert!(session.record_usage_settlement(record).is_none());
        assert_eq!(session.token_usage_records.len(), 1);
        assert_eq!(session.token_usage_summary().request_count, 1);
    }

    fn classed(
        class: Option<crate::llm::route_decision::UsageSettlementClass>,
        cost: Option<f64>,
    ) -> MainSessionTokenUsageRecord {
        MainSessionTokenUsageRecord {
            root_agent: None,
            settlement_id: None,
            provider: "kimi-code".to_owned(),
            model: "kimi-for-coding".to_owned(),
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            source: crate::llm::route_decision::TokenUsageSource::Reported,
            cost_usd: cost,
            settlement_class: class,
        }
    }

    #[test]
    fn subscription_mixed_and_unknown_records_are_summarized_by_class() {
        use crate::llm::route_decision::UsageSettlementClass::{Metered, Subscription, Unknown};
        let subscription = MainSessionTokenUsageSummary::from_records(&[
            classed(Some(Subscription), None),
            classed(Some(Subscription), None),
        ]);
        assert_eq!(subscription.subscription_requests, 2);
        assert!(!subscription.cost_is_unknown());
        assert_eq!(format_session_cost(subscription), "subscription");
        assert_eq!(
            format_session_token_usage_inline(subscription).as_deref(),
            Some("30 tok | subscription")
        );

        let mixed = MainSessionTokenUsageSummary::from_records(&[
            classed(Some(Metered), Some(0.5)),
            classed(Some(Subscription), None),
            classed(Some(Unknown), None),
        ]);
        assert_eq!((mixed.subscription_requests, mixed.unknown_cost_requests), (1, 1));
        assert_eq!(
            format_session_cost(mixed),
            "cost unknown (known $0.5000; 1 subscription)"
        );

        let unknown = MainSessionTokenUsageSummary::from_records(&[classed(Some(Unknown), None), classed(None, None)]);
        assert_eq!(unknown.unknown_cost_requests, 2);
        assert_eq!(format_session_cost(unknown), "cost unknown");
        assert_eq!(
            format_session_token_usage_inline(unknown).as_deref(),
            Some("30 tok | cost unknown")
        );
    }
}
