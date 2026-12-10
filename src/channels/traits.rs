//! Core messaging channel adapter trait, inbound/outbound envelopes, and outbound attachment safety floor.

use crate::channels::activity::LivenessModel;
#[cfg(test)]
use async_trait::async_trait as channel_async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

static RE_OUTGOING_MEDIA: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"\[(IMAGE|DOCUMENT|AUDIO|VOICE|VIDEO):([^\]]+)\]"));

fn re_outgoing_media() -> Result<&'static Regex, &'static regex::Error> {
    RE_OUTGOING_MEDIA.as_ref()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    #[default]
    Dm,
    Group,
    Thread,
}

impl ChatKind {
    #[must_use]
    pub const fn scope_chat_type(self) -> &'static str {
        match self {
            Self::Dm => "direct",
            Self::Group => "group",
            Self::Thread => "thread",
        }
    }

    #[must_use]
    pub const fn is_group_like(self) -> bool {
        matches!(self, Self::Group | Self::Thread)
    }
}

mod envelopes {
    use super::{ChannelCapabilities, ChatKind, LivenessModel, OutboundAttachment, conservative_outbound_attachment};
    use anyhow::{Result as AnyResult, anyhow};
    use async_trait::async_trait as channel_async_trait;
    use tokio::sync::mpsc::Sender as MpscSender;

    type Text = std::string::String;
    type OptText = core::option::Option<std::string::String>;
    type EpochSecs = core::primitive::u64;
    type Flag = core::primitive::bool;

    /// Inbound or synthetic message envelope delivered across the channel bus.
    #[derive(Clone, Debug)]
    pub struct InboundChannelEnvelope {
        pub id: Text,
        pub sender: Text,
        pub reply_target: Text,
        pub content: Text,
        pub channel: Text,
        pub timestamp: EpochSecs,
        pub chat_kind: ChatKind,
        pub chat_title: OptText,
        pub sender_display: OptText,
        /// Platform thread anchor used when posting threaded responses.
        pub thread_ts: OptText,
        /// Explicit user identifiers mentioned inside the message body.
        pub mentioned_uuids: std::vec::Vec<Text>,
        /// Channel-detected explicit bot mention (`@bot` or direct reply-to-bot).
        pub mentioned: Flag,
        /// Channel-supplied group/guild origin signal for bare numeric room IDs.
        pub is_group_hint: Flag,
        /// Platform-verified flag indicating the sender account is an automated bot.
        pub sender_is_bot: Flag,
    }

    impl Default for InboundChannelEnvelope {
        fn default() -> Self {
            Self {
                id: Text::new(),
                sender: Text::new(),
                reply_target: Text::new(),
                content: Text::new(),
                channel: Text::new(),
                timestamp: 0,
                chat_kind: ChatKind::Dm,
                chat_title: None,
                sender_display: None,
                thread_ts: None,
                mentioned_uuids: Vec::new(),
                mentioned: false,
                is_group_hint: false,
                sender_is_bot: false,
            }
        }
    }

    /// Outbound payload dispatched through [`ChannelAdapter::send`].
    #[derive(Clone, Debug, Default)]
    pub struct OutboundChannelEnvelope {
        pub content: Text,
        pub recipient: Text,
        pub subject: OptText,
        /// Optional thread anchor for platforms supporting threaded replies.
        pub thread_ts: OptText,
        /// Quoted message timestamp for reply-to quoting.
        pub quote_timestamp: Option<EpochSecs>,
        /// Quoted message author identifier for reply-to quoting.
        pub quote_author: OptText,
    }

    impl OutboundChannelEnvelope {
        /// Construct a plain outbound message targeting `to` with body `body`.
        pub fn new(body: impl Into<Text>, to: impl Into<Text>) -> Self {
            let mut msg = Self::default();
            msg.content = body.into();
            msg.recipient = to.into();
            msg
        }

        /// Construct an outbound message carrying an explicit subject line (e.g. Email).
        pub fn with_subject(body: impl Into<Text>, to: impl Into<Text>, title: impl Into<Text>) -> Self {
            let mut msg = Self::new(body, to);
            msg.subject = Some(title.into());
            msg
        }

        /// Attach an optional platform thread anchor to this outbound message.
        #[must_use]
        pub fn in_thread(mut self, anchor: OptText) -> Self {
            self.thread_ts = anchor;
            self // with thread anchor
        }
    }

    /// Uniform transport contract implemented by every messaging platform integration.
    #[channel_async_trait]
    pub trait ChannelAdapter: Send + Sync {
        /// Canonical lowercase platform identifier (`"telegram"`, `"discord"`, `"cli"`, ...).
        fn name<'a>(&'a self) -> &'a str;

        /// Platform account handle or display identity of the bot when known.
        fn bot_identity(&self) -> OptText {
            None
        }

        /// True when the remote platform UI natively badges the account as an AI agent.
        fn client_marks_ai(&self) -> Flag {
            false
        }

        /// True when duplicate-receipt replays should terminate silently without a user notice.
        fn duplicate_input_is_silent(&self) -> Flag {
            false
        }

        /// Deliver a complete outbound message to its recipient.
        async fn send(&self, payload: &OutboundChannelEnvelope) -> AnyResult<()>;

        /// Run the platform receive loop and forward inbound envelopes onto `sink`.
        async fn listen(&self, sink: MpscSender<InboundChannelEnvelope>) -> AnyResult<()>;

        /// Probe adapter connectivity and authentication readiness.
        async fn health_check(&self) -> Flag {
            true
        }

        /// Report whether `text` would trigger a local file upload on this channel's outbound path.
        fn outbound_attachment(&self, text: &str) -> Option<OutboundAttachment> {
            conservative_outbound_attachment(text)
        }

        /// Declare the upstream heartbeat cadence expected by the listener supervisor.
        fn liveness_expectation(&self) -> LivenessModel {
            LivenessModel::Passive
        }

        /// Begin emitting a platform typing/processing indicator to `target`.
        async fn start_typing(&self, _target: &str) -> AnyResult<()> {
            Ok(())
        }

        /// Clear any active typing/processing indicator for `target`.
        async fn stop_typing(&self, _target: &str) -> AnyResult<()> {
            Ok(())
        }

        /// True when progressive streaming updates via draft message edits are supported.
        fn supports_draft_updates(&self) -> Flag {
            false
        }

        /// Publish an initial streaming draft and return its platform message identifier.
        async fn send_draft(&self, _payload: &OutboundChannelEnvelope) -> AnyResult<OptText> {
            let no_draft: OptText = None;
            Ok(no_draft)
        }

        /// Replace an in-progress streaming draft body with accumulated text.
        async fn update_draft(&self, _target: &str, _draft_id: &str, _body: &str) -> AnyResult<()> {
            Ok(())
        }

        /// Commit final formatting to a completed streaming draft message.
        async fn finalize_draft(&self, _target: &str, _draft_id: &str, _body: &str) -> AnyResult<()> {
            Ok(())
        }

        /// Retract an aborted streaming draft message when supported by the platform.
        async fn cancel_draft(&self, _target: &str, _draft_id: &str) -> AnyResult<()> {
            Ok(())
        }

        /// Advertise supported post-send message actions (edit, delete, thread, react).
        fn capabilities(&self) -> ChannelCapabilities {
            ChannelCapabilities::default()
        }

        /// Modify a previously delivered message in place.
        async fn edit_message(&self, _channel_id: &str, _message_id: &str, _new_text: &str) -> AnyResult<()> {
            Err(anyhow!("edit not supported on this channel"))
        }

        /// Retract (unsend) a previously delivered message.
        async fn delete_message(&self, _channel_id: &str, _message_id: &str) -> AnyResult<()> {
            Err(anyhow!("delete not supported on this channel"))
        }

        /// Post a reply anchored to `thread_id` within `channel_id`.
        async fn send_thread_reply(&self, _channel_id: &str, _thread_id: &str, _message: &str) -> AnyResult<()> {
            Err(anyhow!("thread reply not supported on this channel"))
        }

        /// Expose the optional rich-event channel extension when implemented.
        fn as_rich(&self) -> Option<&dyn crate::channels::rich::RichChannel> {
            None
        }
    }
}

pub use envelopes::{
    ChannelAdapter as Channel, InboundChannelEnvelope as ChannelMessage, OutboundChannelEnvelope as SendMessage,
};

/// Describes which extended messaging actions a channel implementation supports.
#[derive(Debug, Clone, Default)]
pub struct ChannelCapabilities {
    /// Whether the channel supports editing previously sent messages.
    pub edit: bool,
    /// Whether the channel supports deleting (unsending) sent messages.
    pub delete: bool,
    /// Whether the channel natively supports threaded replies.
    pub thread: bool,
    /// Whether the channel supports emoji reactions.
    pub react: bool,
}

/// Extract media markers from outgoing message text.
///
/// # Errors
/// Returns the pattern error if the built-in media matcher cannot compile.
/// Callers must stop delivery rather than send unprocessed media markers.
pub fn extract_outgoing_media(text: &str) -> Result<(String, Vec<(String, String)>), &'static regex::Error> {
    extract_outgoing_media_with_pattern(text, re_outgoing_media())
}

fn extract_outgoing_media_with_pattern(
    text: &str,
    pattern: Result<&Regex, &'static regex::Error>,
) -> Result<(String, Vec<(String, String)>), &'static regex::Error> {
    let mut media = Vec::new();
    let clean = pattern?
        .replace_all(text, |caps: &regex::Captures| {
            let kind = caps.get(1).map_or("", |m| m.as_str()).to_string();
            let path = caps.get(2).map_or("", |m| m.as_str()).to_string();
            media.push((kind, path));
            String::new()
        })
        .trim()
        .to_string();
    Ok((clean, media))
}

/// Coarse media class an outgoing `[KIND:path]` marker claims.
pub fn outgoing_marker_category(marker: &str) -> Option<crate::media::MediaCategory> {
    use crate::media::MediaCategory;
    Some(match marker.trim().to_ascii_uppercase().as_str() {
        "IMAGE" | "PHOTO" => MediaCategory::Image,
        "VIDEO" => MediaCategory::Video,
        "VOICE" | "AUDIO" => MediaCategory::Audio,
        _ => return None,
    })
}

/// Marker kinds that *some* channel's outbound parser turns into a file upload.
const ATTACHMENT_MARKER_KINDS: &[&str] = &[
    "IMAGE",
    "PHOTO",
    "PICTURE",
    "DOCUMENT",
    "FILE",
    "ATTACHMENT",
    "AUDIO",
    "VOICE",
    "VIDEO",
    "GIF",
    "STICKER",
];

/// The part of an outbound text that a channel would resolve into a file upload
/// instead of printing as words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundAttachment {
    /// A `[KIND:target]` marker. Carries the canonical upper-case kind only.
    Marker(&'static str),
    /// The whole message is a lone path or URL that a channel may upload as-is.
    BarePath,
}

/// The conservative, channel-agnostic reading of "would this become a file?".
#[must_use]
pub fn conservative_outbound_attachment(text: &str) -> Option<OutboundAttachment> {
    if let Some(kind) = first_attachment_marker_kind(text) {
        return Some(OutboundAttachment::Marker(kind));
    }
    if looks_like_bare_path_message(text) {
        return Some(OutboundAttachment::BarePath);
    }
    None
}

fn first_attachment_marker_kind(text: &str) -> Option<&'static str> {
    for (open, _) in text.match_indices('[') {
        let Some(rest) = text.get(open + 1..) else {
            continue;
        };
        let Some(close) = rest.find(']') else {
            continue;
        };
        let Some(body) = rest.get(..close) else {
            continue;
        };
        let Some((kind, target)) = body.split_once(':') else {
            continue;
        };
        if target.is_empty() {
            continue;
        }
        let kind = kind.trim();
        if let Some(known) = ATTACHMENT_MARKER_KINDS
            .iter()
            .find(|known| kind.eq_ignore_ascii_case(known))
        {
            return Some(known);
        }
    }
    None
}

fn looks_like_bare_path_message(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return false;
    }
    let candidate = trimmed.trim_matches(|c| matches!(c, '`' | '"' | '\''));
    if candidate.is_empty() || candidate.chars().any(char::is_whitespace) {
        return false;
    }
    let candidate = candidate.strip_prefix("file://").unwrap_or(candidate);
    candidate.contains('/') || candidate.contains('\\') || has_file_extension(candidate)
}

fn has_file_extension(candidate: &str) -> bool {
    let Some((stem, ext)) = candidate.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && !ext.is_empty() && ext.len() <= 8 && ext.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)] // unit-test module
mod tests {
    use super::*;

    struct StubAdapter;

    #[channel_async_trait]
    impl Channel for StubAdapter {
        fn name<'a>(&'a self) -> &'a str {
            "prx_stub"
        }

        async fn send(&self, _payload: &SendMessage) -> anyhow::Result<()> {
            Ok(())
        }

        async fn listen(&self, sink: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
            let sample = ChannelMessage {
                id: "evt-1".to_owned(),
                sender: "prx_user".to_owned(),
                reply_target: "prx_channel".to_owned(),
                content: "ready".to_owned(),
                channel: "prx_stub".to_owned(),
                timestamp: 1_700_000_000,
                ..ChannelMessage::default()
            };
            let sent = sink.send(sample).await;
            sent.map_err(|send_err| anyhow::anyhow!("stub channel closed: {send_err}"))
        }
    }

    #[cfg_attr(test, test)]
    fn envelope_builders_and_clone_retain_metadata() {
        let mut msg = ChannelMessage::default();
        msg.id = "msg-9".to_owned();
        msg.sender = "prx_user".to_owned();
        msg.reply_target = "prx_room".to_owned();
        msg.content = "status".to_owned();
        msg.channel = "prx_stub".to_owned();
        msg.timestamp = 512;

        let copy = msg.clone();
        assert_eq!(copy.id, msg.id);
        assert_eq!(copy.id, "msg-9");
        assert_eq!(copy.sender, "prx_user");
        assert_eq!(copy.reply_target, "prx_room");
        assert_eq!(copy.timestamp, 512);

        let outbound = SendMessage::with_subject("body", "prx_user", "alert").in_thread(Some("thr-1".to_owned()));
        assert_eq!(outbound.subject.as_deref(), Some("alert"));
        assert_eq!(outbound.thread_ts.as_deref(), Some("thr-1"));
    }

    #[cfg_attr(test, tokio::test)]
    async fn default_adapter_hooks_succeed_and_listener_delivers_envelope() {
        let adapter = StubAdapter;
        assert_eq!(adapter.name(), "prx_stub");
        assert!(adapter.health_check().await, "default health_check must report healthy");
        assert!(!adapter.supports_draft_updates(), "draft updates default to disabled");

        let start_fut = adapter.start_typing("prx_user");
        start_fut.await.expect("test: default start_typing");
        let stop_fut = adapter.stop_typing("prx_user");
        stop_fut.await.expect("test: default stop_typing");

        let outbound = SendMessage::new("ack", "prx_user");
        adapter.send(&outbound).await.expect("test: stub send");
        let draft_id = adapter.send_draft(&outbound).await.expect("test: default send_draft");
        assert!(draft_id.is_none(), "default send_draft yields None");
        let upd_fut = adapter.update_draft("prx_user", "d1", "partial");
        upd_fut.await.expect("test: default update_draft");
        let fin_fut = adapter.finalize_draft("prx_user", "d1", "done");
        fin_fut.await.expect("test: default finalize_draft");
        let can_fut = adapter.cancel_draft("prx_user", "d1");
        can_fut.await.expect("test: default cancel_draft");

        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let timed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            adapter.listen(tx).await.expect("test: stub listen");
            rx.recv().await.expect("test: receive stub envelope")
        });
        let delivered = timed.await.expect("test: listener timed out");
        assert_eq!(delivered.sender, "prx_user");
        assert_eq!(delivered.content, "ready");
    }

    #[cfg_attr(test, test)]
    fn traits_hardcoded_patterns_compile() {
        assert!(re_outgoing_media().is_ok(), "hardcoded re_outgoing_media must compile");
    }

    #[cfg_attr(test, test)]
    fn outgoing_media_propagates_pattern_error() {
        static ERROR: LazyLock<regex::Error> =
            LazyLock::new(|| regex::Error::Syntax("test: injected pattern failure".to_string()));
        assert!(
            extract_outgoing_media_with_pattern("[IMAGE:example.png]", Err(&ERROR)).is_err(),
            "broken media pattern must reject unprocessed output"
        );
    }
}
