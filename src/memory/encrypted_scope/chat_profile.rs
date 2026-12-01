//! The sealed fields of a conversation profile: title, purpose, notes and
//! tags are sealed under kind `chat_profile` and the record ids
//! `{profile id}:title`, `{profile id}:purpose`, `{profile id}:notes` and
//! `{profile id}:tags`. The tags are sealed as one JSON array and stored as a
//! one-element list. The chat kind is stored in plain text.

use super::EncryptedScope;
use super::seal_format::SealKind;
use crate::memory::ChatProfile;
use crate::security::ramflux_aead::id_hash;

/// One sealed field of a profile.
#[derive(Clone, Copy)]
pub(super) enum ProfileField {
    Title,
    Purpose,
    Notes,
    Tags,
}

impl ProfileField {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Purpose => "purpose",
            Self::Notes => "notes",
            Self::Tags => "tags",
        }
    }
}

impl EncryptedScope {
    /// The stored chat id of a profile: the scope prefix and a hash of the
    /// channel and chat id, so no chat id is stored in plain text.
    pub(super) fn chat_profile_id(&self, channel: &str, chat_id: &str) -> anyhow::Result<String> {
        Ok(format!(
            "{}chat:{}",
            self.prefix(),
            id_hash(&serde_json::to_string(&(channel, chat_id))?)
        ))
    }

    /// Seal one field of the profile stored under `profile_id`.
    pub(super) fn seal_profile_field(
        &self,
        profile_id: &str,
        field: ProfileField,
        value: &str,
    ) -> anyhow::Result<String> {
        Ok(self.seal(SealKind::ChatProfile, &profile_record_id(profile_id, field), value)?)
    }

    /// Open the sealed fields of the profile stored under `profile_id` and
    /// give it back under the caller's `chat_id`. A field that does not open
    /// is dropped with a warning; its value is never logged.
    pub(super) fn reveal_chat_profile(&self, mut profile: ChatProfile, profile_id: &str, chat_id: &str) -> ChatProfile {
        profile.title = profile
            .title
            .and_then(|stored| self.open_profile_field(profile_id, ProfileField::Title, &stored));
        profile.purpose = profile
            .purpose
            .and_then(|stored| self.open_profile_field(profile_id, ProfileField::Purpose, &stored));
        profile.notes = profile
            .notes
            .and_then(|stored| self.open_profile_field(profile_id, ProfileField::Notes, &stored));
        profile.tags = match profile.tags.as_slice() {
            [] => Vec::new(),
            [stored] => self
                .open_profile_field(profile_id, ProfileField::Tags, stored)
                .and_then(|json| {
                    serde_json::from_str::<Vec<String>>(&json).map_or_else(
                        |_| {
                            tracing::warn!(field = "tags", "a sealed chat profile field is not a tag list");
                            None
                        },
                        Some,
                    )
                })
                .unwrap_or_default(),
            _ => {
                tracing::warn!(field = "tags", "a chat profile tag list is not one sealed value");
                Vec::new()
            }
        };
        profile.chat_id = chat_id.to_owned();
        profile
    }

    fn open_profile_field(&self, profile_id: &str, field: ProfileField, stored: &str) -> Option<String> {
        let opened = self.open_record(
            SealKind::ChatProfile,
            &profile_record_id(profile_id, field),
            stored,
            false,
        );
        if opened.is_none() {
            tracing::warn!(field = field.as_str(), "a sealed chat profile field did not open");
        }
        opened
    }
}

fn profile_record_id(profile_id: &str, field: ProfileField) -> String {
    format!("{profile_id}:{}", field.as_str())
}
