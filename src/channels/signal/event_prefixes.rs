use super::{DataMessage, Envelope, SignalChannel};

impl SignalChannel {
    pub(super) fn build_event_prefixes(envelope: &Envelope, data_msg: Option<&DataMessage>) -> Vec<String> {
        let mut prefixes: Vec<String> = Vec::new();

        if let Some(data_msg) = data_msg {
            let contacts = Self::contact_payloads(data_msg);
            if !contacts.is_empty() {
                let mut contacts_meta = serde_json::Map::new();
                contacts_meta.insert("type".to_string(), serde_json::Value::String("contacts".to_string()));
                contacts_meta.insert(
                    "count".to_string(),
                    serde_json::Value::Number(u64::try_from(contacts.len()).unwrap_or(u64::MAX).into()),
                );
                let mut fragments = Vec::new();
                for contact in contacts {
                    Self::collect_contact_number_fragments(contact, false, &mut fragments);
                }
                if !fragments.is_empty() {
                    contacts_meta.insert(
                        "number_fragments".to_string(),
                        serde_json::Value::Array(fragments.into_iter().map(serde_json::Value::String).collect()),
                    );
                }
                prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(contacts_meta)));
            }

            if let Some((story_payload, source_field)) = Self::story_reply_payload(data_msg) {
                let mut story_reply_meta = serde_json::Map::new();
                story_reply_meta.insert("type".to_string(), serde_json::Value::String("storyReply".to_string()));
                story_reply_meta.insert(
                    "source_field".to_string(),
                    serde_json::Value::String(source_field.to_string()),
                );
                if let Some(author) = Self::json_string(story_payload, &["author", "targetAuthor", "storyAuthor"]) {
                    story_reply_meta.insert("target_author".to_string(), serde_json::Value::String(author));
                }
                if let Some(target_timestamp) = Self::json_u64(
                    story_payload,
                    &[
                        "targetTimestamp",
                        "targetSentTimestamp",
                        "storyTimestamp",
                        "timestamp",
                        "messageId",
                    ],
                ) {
                    story_reply_meta.insert(
                        "target_timestamp".to_string(),
                        serde_json::Value::Number(target_timestamp.into()),
                    );
                }
                prefixes.push(format!(
                    "[signal-event {}]",
                    serde_json::Value::Object(story_reply_meta)
                ));
            }

            if let Some(group_info) = data_msg.group_info.as_ref() {
                if let Some(group_update_meta) = Self::group_info_update_meta(group_info) {
                    prefixes.push(format!(
                        "[signal-event {}]",
                        serde_json::Value::Object(group_update_meta)
                    ));
                }
            }

            if let Some(mentions) = data_msg.mentions.as_ref().filter(|mentions| !mentions.is_empty()) {
                let mut mentions_meta = serde_json::Map::new();
                mentions_meta.insert("type".to_string(), serde_json::Value::String("mentions".to_string()));
                mentions_meta.insert(
                    "count".to_string(),
                    serde_json::Value::Number(u64::try_from(mentions.len()).unwrap_or(u64::MAX).into()),
                );
                let mut mention_entries = Vec::new();
                for mention in mentions {
                    let mut mention_entry = serde_json::Map::new();
                    if let Some(uuid) = mention.uuid.clone() {
                        mention_entry.insert("uuid".to_string(), serde_json::Value::String(uuid));
                    }
                    if let Some(number) = mention.number.clone() {
                        mention_entry.insert("number".to_string(), serde_json::Value::String(number));
                    }
                    if let Some(name) = mention.name.clone() {
                        mention_entry.insert("name".to_string(), serde_json::Value::String(name));
                    }
                    if let Some(start) = mention.start {
                        mention_entry.insert("start".to_string(), serde_json::Value::Number(start.into()));
                    }
                    if let Some(length) = mention.length {
                        mention_entry.insert("length".to_string(), serde_json::Value::Number(length.into()));
                    }
                    if !mention_entry.is_empty() {
                        mention_entries.push(serde_json::Value::Object(mention_entry));
                    }
                }
                if !mention_entries.is_empty() {
                    mentions_meta.insert("mentions".to_string(), serde_json::Value::Array(mention_entries));
                    prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(mentions_meta)));
                }
            }

            if let Some(quote) = data_msg.quote.as_ref() {
                let mut quote_meta = serde_json::Map::new();
                quote_meta.insert("type".to_string(), serde_json::Value::String("quote".to_string()));
                if let Some(author) = Self::json_string(quote, &["author", "quoteAuthor", "targetAuthor"]) {
                    quote_meta.insert("author".to_string(), serde_json::Value::String(author));
                }
                if let Some(target_timestamp) = Self::json_u64(
                    quote,
                    &[
                        "id",
                        "quoteTimestamp",
                        "targetSentTimestamp",
                        "targetTimestamp",
                        "timestamp",
                    ],
                ) {
                    quote_meta.insert(
                        "target_timestamp".to_string(),
                        serde_json::Value::Number(target_timestamp.into()),
                    );
                }
                if let Some(quoted_text) = Self::json_string(quote, &["text", "message", "body"]) {
                    quote_meta.insert("text".to_string(), serde_json::Value::String(quoted_text));
                }
                prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(quote_meta)));
            }

            if let Some(reaction) = data_msg.reaction.as_ref() {
                let mut reaction_meta = serde_json::Map::new();
                reaction_meta.insert("type".to_string(), serde_json::Value::String("reaction".to_string()));
                if let Some(emoji) = Self::json_string(reaction, &["emoji", "reaction"]) {
                    reaction_meta.insert("emoji".to_string(), serde_json::Value::String(emoji));
                }
                if let Some(remove) = Self::json_bool(reaction, &["remove"]) {
                    reaction_meta.insert("remove".to_string(), serde_json::Value::Bool(remove));
                }
                if let Some(target_author) = Self::json_string(reaction, &["targetAuthor", "target_author", "author"]) {
                    reaction_meta.insert("target_author".to_string(), serde_json::Value::String(target_author));
                }
                if let Some(target_timestamp) =
                    Self::json_u64(reaction, &["targetSentTimestamp", "targetTimestamp", "timestamp"])
                {
                    reaction_meta.insert(
                        "target_timestamp".to_string(),
                        serde_json::Value::Number(target_timestamp.into()),
                    );
                }
                prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(reaction_meta)));
            }

            if let Some(remote_delete) = data_msg.remote_delete.as_ref() {
                let mut remote_delete_meta = serde_json::Map::new();
                remote_delete_meta.insert(
                    "type".to_string(),
                    serde_json::Value::String("remoteDelete".to_string()),
                );
                if let Some(target_timestamp) =
                    Self::json_u64(remote_delete, &["targetSentTimestamp", "targetTimestamp", "timestamp"])
                {
                    remote_delete_meta.insert(
                        "target_timestamp".to_string(),
                        serde_json::Value::Number(target_timestamp.into()),
                    );
                }
                prefixes.push(format!(
                    "[signal-event {}]",
                    serde_json::Value::Object(remote_delete_meta)
                ));
            }

            if let Some(sticker) = data_msg.sticker.as_ref() {
                let mut sticker_meta = serde_json::Map::new();
                sticker_meta.insert("type".to_string(), serde_json::Value::String("sticker".to_string()));
                if let Some(sticker_id) = Self::json_u64(sticker, &["stickerId", "id"]) {
                    sticker_meta.insert("sticker_id".to_string(), serde_json::Value::Number(sticker_id.into()));
                }
                prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(sticker_meta)));
            }

            if data_msg.is_expiration_update.unwrap_or(false) || data_msg.expires_in_seconds.unwrap_or(0) > 0 {
                let mut expiration_meta = serde_json::Map::new();
                expiration_meta.insert(
                    "type".to_string(),
                    serde_json::Value::String("expirationUpdate".to_string()),
                );
                expiration_meta.insert(
                    "is_expiration_update".to_string(),
                    serde_json::Value::Bool(data_msg.is_expiration_update.unwrap_or(false)),
                );
                if let Some(expires_in_seconds) = data_msg.expires_in_seconds {
                    expiration_meta.insert(
                        "expires_in_seconds".to_string(),
                        serde_json::Value::Number(expires_in_seconds.into()),
                    );
                }
                prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(expiration_meta)));
            }
        }

        if let Some(edit) = envelope.edit_message.as_ref() {
            let mut edit_meta = serde_json::Map::new();
            edit_meta.insert("type".to_string(), serde_json::Value::String("editMessage".to_string()));
            if let Some(target_author) = Self::json_string(edit, &["targetAuthor", "target_author", "author"]) {
                edit_meta.insert("target_author".to_string(), serde_json::Value::String(target_author));
            }
            if let Some(target_timestamp) =
                Self::json_u64(edit, &["targetSentTimestamp", "targetTimestamp", "timestamp"])
            {
                edit_meta.insert(
                    "target_timestamp".to_string(),
                    serde_json::Value::Number(target_timestamp.into()),
                );
            }
            let edited_text = Self::json_string(edit, &["message"]).or_else(|| {
                edit.get("dataMessage")
                    .and_then(|data_message| Self::json_string(data_message, &["message"]))
            });
            if let Some(edited_text) = edited_text {
                edit_meta.insert("message".to_string(), serde_json::Value::String(edited_text));
            }
            prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(edit_meta)));
        }

        if envelope.typing_message.is_some() {
            prefixes.push(r#"[signal-event {"type":"typingMessage"}]"#.to_string());
        }
        if envelope.receipt_message.is_some() {
            prefixes.push(r#"[signal-event {"type":"receiptMessage"}]"#.to_string());
        }
        if let Some(story_message) = envelope.story_message.as_ref() {
            let mut story_meta = serde_json::Map::new();
            story_meta.insert(
                "type".to_string(),
                serde_json::Value::String("storyMessage".to_string()),
            );
            if let Some(author) = Self::json_string(story_message, &["author", "source", "sourceUuid", "sourceNumber"])
            {
                story_meta.insert("author".to_string(), serde_json::Value::String(author));
            }
            if let Some(story_timestamp) = Self::json_u64(
                story_message,
                &["timestamp", "storyTimestamp", "sentTimestamp", "targetTimestamp"],
            ) {
                story_meta.insert(
                    "story_timestamp".to_string(),
                    serde_json::Value::Number(story_timestamp.into()),
                );
            }
            prefixes.push(format!("[signal-event {}]", serde_json::Value::Object(story_meta)));
        }
        if envelope.sync_message.is_some() {
            if let Some(group_update_meta) = envelope.sync_message.as_ref().and_then(Self::sync_group_update_meta) {
                prefixes.push(format!(
                    "[signal-event {}]",
                    serde_json::Value::Object(group_update_meta)
                ));
            }
            prefixes.push(r#"[signal-event {"type":"syncMessage"}]"#.to_string());
        }

        prefixes
    }
}
