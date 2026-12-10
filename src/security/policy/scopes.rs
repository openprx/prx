//! Identity scope ACL evaluation for tool calls, outbound recipients, and chat session assignment.

use super::is_read_only_tool;
use super::types::{AutonomyLevel, SecurityPolicy, ToolDecision};

impl SecurityPolicy {
    /// Evaluate first-match-wins scope rules for `tool_name` given `(sender, channel, chat_type)`.
    pub fn is_tool_allowed(&self, tool_name: &str, sender: &str, channel: &str, chat_type: &str) -> bool {
        for rule in &self.scope_rules {
            if !context_matches_rule(rule, sender, channel, chat_type) {
                continue;
            }
            if rule.tools_deny.iter().any(|pat| pat == "*" || pat == tool_name) {
                return false;
            }
            if rule.tools_allow.is_empty() {
                return true;
            }
            return rule.tools_allow.iter().any(|pat| pat == "*" || pat == tool_name);
        }
        self.scope_default_allow
    }

    /// Evaluate outbound messaging authorization when turn origin and implicit reply channel coincide.
    #[must_use]
    pub fn is_outbound_allowed(
        &self,
        level: AutonomyLevel,
        sender: &str,
        src_channel: &str,
        chat_type: &str,
        dst_channel: &str,
        dst_recipient: &str,
    ) -> bool {
        self.is_outbound_allowed_for_turn(
            level,
            sender,
            src_channel,
            src_channel,
            chat_type,
            dst_channel,
            dst_recipient,
        )
    }

    /// Evaluate outbound messaging authorization distinguishing `src_channel` (rule matching)
    /// from `reply_channel` (same-channel implicit fallback outside `Full`).
    #[must_use]
    pub fn is_outbound_allowed_for_turn(
        &self,
        level: AutonomyLevel,
        sender: &str,
        src_channel: &str,
        reply_channel: &str,
        chat_type: &str,
        dst_channel: &str,
        dst_recipient: &str,
    ) -> bool {
        let mut active_whitelist: Option<&crate::config::ScopeRule> = None;

        for rule in &self.scope_rules {
            if rule.send_allow.is_empty() && rule.send_deny.is_empty() {
                continue;
            }
            if !context_matches_rule(rule, sender, src_channel, chat_type) {
                continue;
            }
            if rule
                .send_deny
                .iter()
                .any(|spec| deny_recipient_matches(spec, dst_channel, dst_recipient))
            {
                return false;
            }
            if active_whitelist.is_none() && !rule.send_allow.is_empty() {
                active_whitelist = Some(rule);
            }
        }

        if level == AutonomyLevel::Full {
            return true;
        }

        active_whitelist.map_or_else(
            || dst_channel == reply_channel,
            |rule| {
                rule.send_allow
                    .iter()
                    .any(|spec| outbound_entry_matches(spec, dst_channel, dst_recipient))
            },
        )
    }

    /// Default-deny authorization check for handing work from `(sender, channel, chat_type)`
    /// to a registered chat session `(target_label, target_session_id)`.
    #[must_use]
    pub fn is_assignment_allowed(
        &self,
        sender: &str,
        channel: &str,
        chat_type: &str,
        target_label: &str,
        target_session_id: &str,
    ) -> bool {
        let mut active_whitelist: Option<&crate::config::ScopeRule> = None;

        for rule in &self.scope_rules {
            if rule.assign_allow.is_empty() && rule.assign_deny.is_empty() {
                continue;
            }
            if !context_matches_rule(rule, sender, channel, chat_type) {
                continue;
            }
            if rule
                .assign_deny
                .iter()
                .any(|spec| pair_pattern_matches(spec, target_label, target_session_id))
            {
                return false;
            }
            if active_whitelist.is_none() && !rule.assign_allow.is_empty() {
                active_whitelist = Some(rule);
            }
        }

        if self
            .assign_owners
            .iter()
            .any(|spec| pair_pattern_matches(spec, channel, sender))
        {
            return true;
        }

        active_whitelist.is_some_and(|rule| {
            rule.assign_allow
                .iter()
                .any(|spec| pair_pattern_matches(spec, target_label, target_session_id))
        })
    }

    /// Unified Phase-1 tool authorization entry point.
    ///
    /// At [`AutonomyLevel::Full`], every tool call returns [`ToolDecision::Allow`] without
    /// consulting scope restrictions or prompting.
    #[must_use]
    pub fn decide(&self, tool_name: &str, sender: &str, channel: &str, chat_type: &str) -> ToolDecision {
        if self.autonomy != AutonomyLevel::Full && !self.is_tool_allowed(tool_name, sender, channel, chat_type) {
            return ToolDecision::Deny;
        }
        if is_read_only_tool(tool_name) {
            return ToolDecision::Allow;
        }
        match self.autonomy {
            AutonomyLevel::Full => ToolDecision::Allow,
            AutonomyLevel::ReadOnly => ToolDecision::Deny,
            AutonomyLevel::Supervised => ToolDecision::Ask,
        }
    }
}

pub(super) fn outbound_entry_matches(spec: &str, dst_channel: &str, dst_recipient: &str) -> bool {
    pair_pattern_matches(spec, dst_channel, dst_recipient)
}

fn pair_pattern_matches(spec: &str, lhs_actual: &str, rhs_actual: &str) -> bool {
    let cleaned = spec.trim();
    if cleaned == "*" {
        return true;
    }
    let Some((lhs_pat, rhs_pat)) = cleaned.split_once(':') else {
        return false;
    };
    let lhs_pat = lhs_pat.trim();
    if lhs_pat != "*" && lhs_pat != lhs_actual {
        return false;
    }
    let rhs_pat = rhs_pat.trim();
    rhs_pat == "*" || rhs_pat == rhs_actual
}

fn deny_recipient_matches(spec: &str, dst_channel: &str, dst_recipient: &str) -> bool {
    if outbound_entry_matches(spec, dst_channel, dst_recipient) {
        return true;
    }
    let Some((chan_pat, rcpt_pat)) = spec.trim().split_once(':') else {
        return false;
    };
    let chan_pat = chan_pat.trim();
    if chan_pat != "*" && chan_pat != dst_channel {
        return false;
    }
    let rcpt_pat = rcpt_pat.trim();
    rcpt_pat != "*" && fold_recipient(rcpt_pat) == fold_recipient(dst_recipient)
}

/// Canonicalize recoverable recipient alias spellings (`+` prefix, JID `:device` suffix,
/// JID domain case, and UUID hyphenation/case) for `send_deny` matching.
pub(super) fn fold_recipient(raw_recipient: &str) -> String {
    let cleaned = raw_recipient.trim();
    if let Some((local_part, domain_part)) = cleaned.split_once('@') {
        let bare_domain = drop_jid_device(domain_part).to_ascii_lowercase();
        let canonical_user = normalize_user_token(drop_jid_device(local_part));
        format!("{canonical_user}@{bare_domain}")
    } else {
        normalize_user_token(cleaned)
    }
}

fn normalize_user_token(token: &str) -> String {
    let without_plus = token.strip_prefix('+').unwrap_or(token);
    uuid::Uuid::parse_str(without_plus)
        .map_or_else(|_| without_plus.to_owned(), |parsed| parsed.as_hyphenated().to_string())
}

fn drop_jid_device(segment: &str) -> &str {
    segment.split_once(':').map_or(segment, |(head, _device)| head)
}

fn context_matches_rule(rule: &crate::config::ScopeRule, sender: &str, channel: &str, chat_type: &str) -> bool {
    let user_ok = rule.user.as_deref().is_none_or(|pat| pat == "*" || pat == sender);
    let chan_ok = rule.channel.as_deref().is_none_or(|pat| pat == "*" || pat == channel);
    let kind_ok = rule
        .chat_type
        .as_deref()
        .is_none_or(|pat| pat == "*" || pat == chat_type);
    user_ok && chan_ok && kind_ok
}
