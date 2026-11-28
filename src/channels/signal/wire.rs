use serde::Deserialize;

// ── signal-cli SSE event JSON shapes ────────────────────────────

#[derive(Debug, Deserialize)]
pub(super) struct SseEnvelope {
    #[serde(default)]
    pub(super) envelope: Option<Envelope>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct Envelope {
    #[serde(default)]
    pub(super) source: Option<String>,
    #[serde(rename = "sourceNumber", default)]
    pub(super) source_number: Option<String>,
    #[serde(rename = "dataMessage", default)]
    pub(super) data_message: Option<DataMessage>,
    #[serde(rename = "editMessage", default)]
    pub(super) edit_message: Option<serde_json::Value>,
    #[serde(rename = "typingMessage", default)]
    pub(super) typing_message: Option<serde_json::Value>,
    #[serde(rename = "receiptMessage", default)]
    pub(super) receipt_message: Option<serde_json::Value>,
    #[serde(rename = "syncMessage", default)]
    pub(super) sync_message: Option<serde_json::Value>,
    #[serde(rename = "storyMessage", default)]
    pub(super) story_message: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) timestamp: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct DataMessage {
    #[serde(default)]
    pub(super) message: Option<String>,
    #[serde(default)]
    pub(super) timestamp: Option<u64>,
    #[serde(rename = "groupInfo", default)]
    pub(super) group_info: Option<GroupInfo>,
    #[serde(default)]
    pub(super) attachments: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub(super) mentions: Option<Vec<SignalMention>>,
    #[serde(default)]
    pub(super) contacts: Option<serde_json::Value>,
    #[serde(rename = "contactMessage", alias = "contact", default)]
    pub(super) contact_message: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) quote: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) reaction: Option<serde_json::Value>,
    #[serde(rename = "remoteDelete", default)]
    pub(super) remote_delete: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) sticker: Option<serde_json::Value>,
    #[serde(rename = "expiresInSeconds", default)]
    pub(super) expires_in_seconds: Option<u64>,
    #[serde(rename = "isExpirationUpdate", default)]
    pub(super) is_expiration_update: Option<bool>,
    #[serde(rename = "storyReply", alias = "storyReplyMessage", alias = "story_reply", default)]
    pub(super) story_reply: Option<serde_json::Value>,
    #[serde(
        rename = "storyContext",
        alias = "storyReplyContext",
        alias = "story_context",
        default
    )]
    pub(super) story_context: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct SignalMention {
    #[serde(default)]
    pub(super) uuid: Option<String>,
    #[serde(default)]
    pub(super) number: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) start: Option<u64>,
    #[serde(default)]
    pub(super) length: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct GroupInfo {
    #[serde(rename = "groupId", default)]
    pub(super) group_id: Option<String>,
    #[serde(rename = "groupName", alias = "name", default)]
    pub(super) group_name: Option<String>,
    #[serde(default)]
    pub(super) r#type: Option<String>,
    #[serde(default)]
    pub(super) members: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(rename = "membersAdded", default)]
    pub(super) members_added: Option<Vec<serde_json::Value>>,
    #[serde(rename = "membersRemoved", default)]
    pub(super) members_removed: Option<Vec<serde_json::Value>>,
}
