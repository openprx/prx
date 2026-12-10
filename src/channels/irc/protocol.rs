//! RFC 1459 / IRCv3 wire frame parser, SASL PLAIN credential encoder, and 512-byte line chunker.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

/// Plain-text formatting reminder prepended to inbound IRC turns so LLM responses
/// avoid Markdown fences, tables, and HTML tags in plain-text IRC clients.
pub(super) const IRC_PLAIN_TEXT_DIRECTIVE: &str = "[context: IRC plain-text transport. \
Output plain text only without Markdown formatting, tables, HTML/XML tags, or triple-backtick fences. \
Separate paragraphs with a single blank line and keep lines brief and direct.]\n";

/// Byte budget reserved on outbound `PRIVMSG` frames for the server-added `:nick!user@host ` prefix.
pub(super) const SERVER_PREFIX_BUDGET_BYTES: usize = 64;
/// Standard RFC 1459 wire frame byte ceiling (including trailing `\r\n`).
pub(super) const MAX_IRC_WIRE_BYTES: usize = 512;

/// Decoded inbound IRC wire frame (`[:source] VERB [arg1 arg2 ...] [:trailing]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IrcWireFrame {
    pub(super) source: Option<String>,
    pub(super) verb: String,
    pub(super) args: Vec<String>,
}

impl IrcWireFrame {
    /// Parse a single CRLF-terminated IRC protocol line.
    pub(super) fn decode(raw_line: &str) -> Option<Self> {
        let stripped = raw_line.trim_end_matches(['\r', '\n']);
        if stripped.is_empty() {
            return None;
        }

        let (source, remainder) = if let Some(without_colon) = stripped.strip_prefix(':') {
            let (src, after_space) = without_colon.split_once(' ')?;
            (Some(src.to_owned()), after_space)
        } else {
            (None, stripped)
        };

        let (middle_tokens, trailing_text) = match remainder.split_once(" :") {
            Some((head, tail)) => (head, Some(tail)),
            None => (remainder, None),
        };

        let mut token_iter = middle_tokens.split_whitespace();
        let verb = token_iter.next()?.to_ascii_uppercase();
        let mut args: Vec<String> = token_iter.map(str::to_owned).collect();
        if let Some(trailing) = trailing_text {
            args.push(trailing.to_owned());
        }

        Some(Self { source, verb, args })
    }

    /// Extract the sender nickname from a `:nick!user@host` or `:server` prefix.
    pub(super) fn sender_nick(&self) -> Option<&str> {
        let raw_source = self.source.as_deref()?;
        let nick = raw_source.split_once('!').map_or(raw_source, |(lhs, _)| lhs);
        if nick.is_empty() { None } else { Some(nick) }
    }
}

/// Format SASL PLAIN payload `base64("\0<nick>\0<password>")`.
pub(super) fn encode_sasl_plain_token(nickname: &str, password: &str) -> String {
    let mut raw = Vec::with_capacity(nickname.len() + password.len() + 2);
    raw.push(0);
    raw.extend_from_slice(nickname.as_bytes());
    raw.push(0);
    raw.extend_from_slice(password.as_bytes());
    BASE64_STANDARD.encode(raw)
}

/// Compute maximum UTF-8 payload bytes per `PRIVMSG <target> :<text>\r\n` frame.
pub(super) const fn max_privmsg_payload_bytes(recipient: &str) -> usize {
    // Frame layout: [server sender prefix] + "PRIVMSG " (8) + recipient + " :" (2) + payload + "\r\n" (2)
    let framing_overhead = SERVER_PREFIX_BUDGET_BYTES + 8 + recipient.len() + 2 + 2;
    MAX_IRC_WIRE_BYTES.saturating_sub(framing_overhead)
}

/// Split an outbound message on line breaks and UTF-8 character boundaries so no
/// `PRIVMSG` contains embedded CR/LF bytes or exceeds `byte_limit`.
pub(super) fn chunk_irc_payload(text: &str, byte_limit: usize) -> Vec<String> {
    if byte_limit == 0 {
        let collapsed: Vec<&str> = text
            .split('\n')
            .map(|l| l.trim_end_matches('\r'))
            .filter(|l| !l.is_empty())
            .collect();
        return if collapsed.is_empty() {
            vec![String::new()]
        } else {
            vec![collapsed.join(" ")]
        };
    }

    let mut segments = Vec::new();

    for raw_line in text.split('\n') {
        let clean_line = raw_line.trim_end_matches('\r');
        if clean_line.is_empty() {
            continue;
        }

        if clean_line.len() <= byte_limit {
            segments.push(clean_line.to_owned());
            continue;
        }

        let mut cursor = clean_line;
        while !cursor.is_empty() {
            if cursor.len() <= byte_limit {
                segments.push(cursor.to_owned());
                break;
            }

            let split_offset = cursor
                .char_indices()
                .take_while(|&(idx, ch)| idx + ch.len_utf8() <= byte_limit)
                .last()
                .map_or_else(
                    || cursor.chars().next().map_or(cursor.len(), char::len_utf8),
                    |(idx, ch)| idx + ch.len_utf8(),
                );

            if let Some(head) = cursor.get(..split_offset) {
                segments.push(head.to_owned());
            }
            cursor = cursor.get(split_offset..).unwrap_or_default();
        }
    }

    if segments.is_empty() {
        segments.push(String::new());
    }

    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_frame_decoder_handles_prefixes_numerics_caps_and_crlf() {
        let chan_msg = IrcWireFrame::decode(":op_user!ident@irc.example.org PRIVMSG #prx :build green\r\n")
            .expect("test: decode channel PRIVMSG");
        assert_eq!(chan_msg.source.as_deref(), Some("op_user!ident@irc.example.org"));
        assert_eq!(chan_msg.sender_nick(), Some("op_user"));
        assert_eq!(chan_msg.verb, "PRIVMSG");
        assert_eq!(chan_msg.args, vec!["#prx", "build green"]);

        let ping = IrcWireFrame::decode("ping :irc.example.org\r\n").expect("test: decode lowercase ping");
        assert!(ping.source.is_none());
        assert!(ping.sender_nick().is_none());
        assert_eq!(ping.verb, "PING");
        assert_eq!(ping.args, vec!["irc.example.org"]);

        let welcome =
            IrcWireFrame::decode(":irc.example.org 001 prx_bot :Welcome aboard").expect("test: decode 001 numeric");
        assert_eq!(welcome.sender_nick(), Some("irc.example.org"));
        assert_eq!(welcome.verb, "001");
        assert_eq!(welcome.args, vec!["prx_bot", "Welcome aboard"]);

        let cap_ack = IrcWireFrame::decode(":irc.example.org CAP * ACK :sasl").expect("test: decode CAP ACK");
        assert_eq!(cap_ack.verb, "CAP");
        assert_eq!(cap_ack.args, vec!["*", "ACK", "sasl"]);

        let auth_plus = IrcWireFrame::decode("AUTHENTICATE +").expect("test: decode AUTHENTICATE +");
        assert_eq!(auth_plus.verb, "AUTHENTICATE");
        assert_eq!(auth_plus.args, vec!["+"]);

        assert!(IrcWireFrame::decode("").is_none());
        assert!(IrcWireFrame::decode("\r\n").is_none());
    }

    #[test]
    fn sasl_plain_encoder_matches_rfc4616_test_vectors() {
        assert_eq!(encode_sasl_plain_token("jilles", "sesame"), "AGppbGxlcwBzZXNhbWU=");
        assert_eq!(encode_sasl_plain_token("nick", ""), "AG5pY2sA");
    }

    #[test]
    fn payload_chunker_splits_newlines_and_multibyte_utf8_safely() {
        assert_eq!(chunk_irc_payload("brief line", 200), vec!["brief line"]);
        assert_eq!(chunk_irc_payload("", 200), vec![""]);
        assert_eq!(chunk_irc_payload("\n\r\n\n", 200), vec![""]);
        assert_eq!(
            chunk_irc_payload("alpha\r\n\nbeta\ngamma\n", 200),
            vec!["alpha", "beta", "gamma"]
        );

        let repeated = "x".repeat(600);
        let parts = chunk_irc_payload(&repeated, 300);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts.first().map(String::len), Some(300));
        assert_eq!(parts.get(1).map(String::len), Some(300));

        // 2-byte UTF-8 characters ('é') with 3-byte cap must never split mid-codepoint.
        assert_eq!(chunk_irc_payload("ééé", 3), vec!["é", "é", "é"]);
    }
}
