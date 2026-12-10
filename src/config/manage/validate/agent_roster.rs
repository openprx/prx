//! Shape validation of the agent roster keys (PRX-120): `parent`, `profile`,
//! `skills` and `tool_approvals` of every named agent, and `profile` and
//! `tool_approvals` of Main.
//!
//! None of it is a permission. Each refusal names input PRX cannot store as
//! given: a parent that is not Main or a configured top-level agent (the
//! config mirror of child depth one), a malformed skill list, a malformed
//! tool name, or profile text outside its bounds. Free text (`profile` and
//! `system_prompt`) that carries a credential is refused too: secret
//! protection, never a permission. A refusal names the key, never the value
//! it holds.
//!
//! Only refusals a change introduces are reported ([`check`]), so a
//! hand-written configuration that already breaks a rule still accepts
//! every unrelated write.

use crate::config::Config;
use crate::config::agent_name::AgentName;
use crate::config::schema::{
    AGENT_SKILLS_MAX, AgentProfile, PROFILE_AVATAR_MAX_BYTES, PROFILE_DESCRIPTION_MAX_BYTES,
    PROFILE_DISPLAY_NAME_MAX_BYTES, ToolApprovals,
};
use std::borrow::Cow;
use std::collections::BTreeSet;

/// The longest tool name a `tool_approvals` key may hold, in bytes.
const TOOL_NAME_MAX_BYTES: usize = 128;

/// The closed code a roster refusal answers with on the agent routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RosterCode {
    /// `parent` is not Main or a configured top-level agent.
    ParentInvalid,
    /// `skills` holds an invalid or repeated name, or too many.
    SkillsInvalid,
    /// A `tool_approvals` key is not a tool name.
    ToolsInvalid,
    /// `profile` text is outside its bounds.
    FieldInvalid,
}

impl RosterCode {
    /// The route error code.
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ParentInvalid => "agent_parent_invalid",
            Self::SkillsInvalid => "agent_skills_invalid",
            Self::ToolsInvalid => "agent_tools_invalid",
            Self::FieldInvalid => "field_invalid",
        }
    }
}

/// A refused roster change: the code of its first refusal and one sentence
/// per refusal, joined. It names keys only, never their values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub(crate) struct RosterRefusal {
    pub(crate) code: RosterCode,
    pub(crate) message: String,
}

/// Refuse every roster rule `candidate` breaks that `current` did not
/// already break (every one when there is no `current`).
///
/// # Errors
///
/// The refusals, joined, under the code of the first.
pub(crate) fn check(current: Option<&Config>, candidate: &Config) -> Result<(), RosterRefusal> {
    let known = current.map(refusals).unwrap_or_default();
    let added = refusals(candidate)
        .into_iter()
        .filter(|found| !known.iter().any(|old| old.same_subject(found)))
        .collect::<Vec<_>>();
    let Some(first) = added.first() else {
        return Ok(());
    };
    Err(RosterRefusal {
        code: first.refusal.code,
        message: added
            .iter()
            .map(|found| found.refusal.message.as_str())
            .collect::<Vec<_>>()
            .join("; "),
    })
}

/// A refusal and what it is about: the config path of the agent (`agents.<name>`
/// or `agent`) and the offending key under it. Two findings are the same
/// refusal when their code, path and key match, whatever the message says.
struct Finding {
    refusal: RosterRefusal,
    path: String,
    key: &'static str,
}

impl Finding {
    fn new(refusal: Option<RosterRefusal>, path: &str, key: &'static str) -> Option<Self> {
        refusal.map(|refusal| Self {
            refusal,
            path: path.to_owned(),
            key,
        })
    }

    fn same_subject(&self, other: &Self) -> bool {
        self.refusal.code == other.refusal.code && self.path == other.path && self.key == other.key
    }
}

/// The configured agents that name `name` as their `parent`, sorted: the
/// referrers that keep a purge of `name` from removing it.
pub(crate) fn sub_agents_of(config: &Config, name: &str) -> Vec<String> {
    let mut referrers = config
        .agents
        .iter()
        .filter(|(_, agent)| agent.parent.as_deref() == Some(name))
        .map(|(referrer, _)| referrer.clone())
        .collect::<Vec<_>>();
    referrers.sort();
    referrers
}

/// Every roster rule `config` breaks, in a stable order: named agents by
/// name, then Main.
fn refusals(config: &Config) -> Vec<Finding> {
    let mut agents = config.agents.iter().collect::<Vec<_>>();
    agents.sort_by(|left, right| left.0.cmp(right.0));
    let mut found = Vec::new();
    for (name, agent) in &agents {
        let path = format!("agents.{name}");
        if let Some(parent) = agent.parent.as_deref() {
            found.extend(Finding::new(
                parent_refusal(config, name, parent, &path),
                &path,
                "parent",
            ));
        }
        if let Some(skills) = agent.skills.as_deref() {
            found.extend(Finding::new(skills_refusal(skills, &path), &path, "skills"));
        }
        if let Some(profile) = agent.profile.as_ref() {
            found.extend(profile_refusals(profile, &path));
        }
        if agent.system_prompt.as_deref().is_some_and(credential_shaped) {
            found.push(Finding {
                refusal: refusal(
                    RosterCode::FieldInvalid,
                    format!("{path}.system_prompt (the `prompt` field) must not carry a credential"),
                ),
                path: path.clone(),
                key: "system_prompt",
            });
        }
        found.extend(Finding::new(
            tools_refusal(&agent.tool_approvals, &path),
            &path,
            "tool_approvals",
        ));
    }
    if let Some(profile) = config.agent.profile.as_ref() {
        found.extend(profile_refusals(profile, "agent"));
    }
    found.extend(Finding::new(
        tools_refusal(&config.agent.tool_approvals, "agent"),
        "agent",
        "tool_approvals",
    ));
    found
}

const fn refusal(code: RosterCode, message: String) -> RosterRefusal {
    RosterRefusal { code, message }
}

/// `parent` names Main, or a configured top-level agent other than the
/// agent itself; and an agent other agents name as their parent takes none.
fn parent_refusal(config: &Config, name: &str, parent: &str, path: &str) -> Option<RosterRefusal> {
    let invalid = |reason: &str| Some(refusal(RosterCode::ParentInvalid, format!("{path}.parent {reason}")));
    let Ok(parsed) = AgentName::parse(parent) else {
        return invalid("must be \"main\" or the name of a configured top-level agent");
    };
    if parsed.is_reserved() && !parsed.is_main() {
        return invalid("must be \"main\" or the name of a configured top-level agent");
    }
    if parent == name {
        return invalid("cannot name the agent itself");
    }
    if !parsed.is_main() {
        match config.agents.get(parent) {
            None => return invalid("names an agent that is not configured"),
            Some(named) if named.parent.is_some() => {
                return invalid("names a sub-agent; a parent must be Main or a top-level agent");
            }
            Some(_) => {}
        }
    }
    if config
        .agents
        .iter()
        .any(|(other, agent)| other != name && agent.parent.as_deref() == Some(name))
    {
        return invalid("is set on an agent that is itself a parent; a parent must be top-level");
    }
    None
}

/// At most [`AGENT_SKILLS_MAX`] distinct names, each a valid skill name.
/// Names that are not installed are accepted.
fn skills_refusal(skills: &[String], path: &str) -> Option<RosterRefusal> {
    let invalid = |reason: String| Some(refusal(RosterCode::SkillsInvalid, format!("{path}.skills {reason}")));
    if skills.len() > AGENT_SKILLS_MAX {
        return invalid(format!("holds more than {AGENT_SKILLS_MAX} names"));
    }
    if let Some(index) = skills
        .iter()
        .position(|skill| crate::skills::validate_skill_name(skill).is_err())
    {
        return invalid(format!(
            "[{index}] is not a skill name (1 to 128 bytes, no `/`, `\\`, control characters, `.` or `..`)"
        ));
    }
    let mut seen = BTreeSet::new();
    if !skills.iter().all(|skill| seen.insert(skill.as_str())) {
        return invalid("names a skill twice".to_owned());
    }
    None
}

/// Every key is a tool name: non-empty, unpadded, at most
/// [`TOOL_NAME_MAX_BYTES`], no control characters, never `*`. Whether the
/// tool exists is checked by the agent routes against their catalog.
fn tools_refusal(approvals: &ToolApprovals, path: &str) -> Option<RosterRefusal> {
    let malformed = approvals.keys().any(|tool| {
        tool.is_empty()
            || tool == "*"
            || tool.trim() != tool
            || tool.len() > TOOL_NAME_MAX_BYTES
            || tool.chars().any(char::is_control)
    });
    malformed.then(|| {
        refusal(
            RosterCode::ToolsInvalid,
            format!("{path}.tool_approvals keys must be tool names (no `*`), each `ask` or `allow`"),
        )
    })
}

/// The profile bounds: `display_name` at most 128 bytes without control
/// characters, `avatar` at most 2048 bytes without control characters,
/// `description` at most 512 bytes; none of them credential-shaped.
fn profile_refusals(profile: &AgentProfile, path: &str) -> Vec<Finding> {
    let mut found = Vec::new();
    let mut refuse = |key: &'static str, message: String| {
        found.push(Finding {
            refusal: refusal(RosterCode::FieldInvalid, message),
            path: path.to_owned(),
            key,
        });
    };
    if profile.display_name.as_deref().is_some_and(|text| {
        text.len() > PROFILE_DISPLAY_NAME_MAX_BYTES || text.chars().any(char::is_control) || credential_shaped(text)
    }) {
        refuse(
            "profile.display_name",
            format!(
                "{path}.profile.display_name must be at most {PROFILE_DISPLAY_NAME_MAX_BYTES} bytes without control \
             characters, and must not carry a credential"
            ),
        );
    }
    if profile.avatar.as_deref().is_some_and(|text| {
        text.len() > PROFILE_AVATAR_MAX_BYTES || text.chars().any(char::is_control) || credential_shaped(text)
    }) {
        refuse(
            "profile.avatar",
            format!(
                "{path}.profile.avatar must be at most {PROFILE_AVATAR_MAX_BYTES} bytes without control characters, \
             and must not carry a credential"
            ),
        );
    }
    if profile
        .description
        .as_deref()
        .is_some_and(|text| text.len() > PROFILE_DESCRIPTION_MAX_BYTES || credential_shaped(text))
    {
        refuse(
            "profile.description",
            format!(
                "{path}.profile.description must be at most {PROFILE_DESCRIPTION_MAX_BYTES} bytes, and must not carry \
                 a credential"
            ),
        );
    }
    found
}

/// The first free-text field of an agent write that carries a credential,
/// named as the agent routes spell it: `profile.display_name`,
/// `profile.description`, `profile.avatar` or `prompt`. Secret protection,
/// not a permission: the agent routes refuse such a write before anything is
/// written.
pub(crate) fn credential_text_field(profile: Option<&AgentProfile>, prompt: Option<&str>) -> Option<&'static str> {
    let carries = |text: Option<&str>| text.is_some_and(credential_shaped);
    if let Some(profile) = profile {
        if carries(profile.display_name.as_deref()) {
            return Some("profile.display_name");
        }
        if carries(profile.description.as_deref()) {
            return Some("profile.description");
        }
        if carries(profile.avatar.as_deref()) {
            return Some("profile.avatar");
        }
    }
    carries(prompt).then_some("prompt")
}

/// Whether `text` carries URL userinfo or anything the secret redaction
/// would mask: the test agent names get on the routes
/// (`looks_secret` of the gateway's management module).
fn credential_shaped(text: &str) -> bool {
    matches!(crate::providers::redact_endpoint_userinfo(text), Cow::Owned(_))
        || crate::security::redaction::redact_secrets(text) != text
}
