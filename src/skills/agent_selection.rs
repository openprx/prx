//! Per-agent skills selection (PRX-120, `agents.<name>.skills`): which of the
//! skills a surface advertises appear in a named agent's system prompt. It is
//! persona composition, not a permission: it filters only the list handed to
//! the prompt builder, never the published surface, so `skill_read`,
//! `skill_execute` and the other skill tools still reach every installed skill
//! at every level.
use super::Skill;
use std::borrow::Cow;

/// The skills of `skills` a prompt advertises under `selection`: all of them
/// when `selection` is `None` (today's behaviour), none for `[]`, otherwise
/// those whose name is listed, in the order of `skills`. A listed name that is
/// not installed matches nothing (the agent readback reports it as
/// `skills_unavailable`).
pub(crate) fn advertised<'a>(skills: &'a [Skill], selection: Option<&[String]>) -> Cow<'a, [Skill]> {
    match selection {
        None => Cow::Borrowed(skills),
        Some(names) => Cow::Owned(
            skills
                .iter()
                .filter(|skill| names.iter().any(|name| *name == skill.name))
                .cloned()
                .collect(),
        ),
    }
}
