//! Bounded 24-byte `tv-tcp/v1` binary framing codec and live pre-judgment round-trip probe
//! for `PRX-Skydive` <-> `tensvode` (`tv serve`) real-time sessions.
//!
//! Wire header layout (24 bytes, network byte order / big-endian):
//! - `0..2`: magic `b"TV"`
//! - `2`: protocol version (`0x01`)
//! - `3`: frame kind opcode (`0x01 SessionInit`, `0x02 SessionReady`, `0x06 ControlInterrupt`,
//!   `0x10 SessionClose`, `0x11 StateTick`, `0x12 JevPreJudge`, `0x13 ActionStreamLine`, ...)
//! - `4`: flags (`u8`)
//! - `5`: codec_id (`u8`)
//! - `6..8`: track_id (`u16`)
//! - `8..12`: sequence number (`u32`)
//! - `12..16`: JSON payload byte length (`u32`, clamped to [`MAX_TV_TCP_PAYLOAD_BYTES`])
//! - `16..24`: monotonic capture timestamp in microseconds (`u64`)

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::research::BASELINE_CONTEXT_TOKENS;

/// 2-byte wire magic identifying a `tv-tcp/v1` binary frame.
pub const TV_TCP_MAGIC: [u8; 2] = *b"TV";

/// Supported `tv-tcp/v1` wire protocol version byte.
pub const TV_TCP_VERSION: u8 = 0x01;

/// Fixed byte length of every `tv-tcp/v1` binary header.
pub const TV_TCP_HEADER_BYTES: usize = 24;

/// Hard upper bound (1 MiB) on a single decoded `tv-tcp/v1` JSON payload.
pub const MAX_TV_TCP_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Canonical `tv-tcp/v1` frame opcodes shared across `tensvode`, `ramflux-aura`, and `PRX-Skydive`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum TvTcpFrameKind {
    SessionInit = 0x01,
    SessionReady = 0x02,
    TextInputDelta = 0x03,
    ControlInterrupt = 0x06,
    TextOutputDelta = 0x07,
    Ping = 0x0B,
    Pong = 0x0C,
    ErrorFrame = 0x0D,
    SessionClose = 0x10,
    StateTick = 0x11,
    JevPreJudge = 0x12,
    ActionStreamLine = 0x13,
}

impl TvTcpFrameKind {
    /// Decode a wire opcode byte into [`TvTcpFrameKind`].
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0x01 => Some(Self::SessionInit),
            0x02 => Some(Self::SessionReady),
            0x03 => Some(Self::TextInputDelta),
            0x06 => Some(Self::ControlInterrupt),
            0x07 => Some(Self::TextOutputDelta),
            0x0B => Some(Self::Ping),
            0x0C => Some(Self::Pong),
            0x0D => Some(Self::ErrorFrame),
            0x10 => Some(Self::SessionClose),
            0x11 => Some(Self::StateTick),
            0x12 => Some(Self::JevPreJudge),
            0x13 => Some(Self::ActionStreamLine),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Decoded 24-byte `tv-tcp/v1` frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTcpHeader {
    pub version: u8,
    pub kind: TvTcpFrameKind,
    pub flags: u8,
    pub codec_id: u8,
    pub track_id: u16,
    pub seq: u32,
    pub payload_len: u32,
    pub timestamp_us: u64,
}

impl TvTcpHeader {
    /// Encode this header into its exact 24-byte big-endian wire representation.
    #[must_use]
    pub const fn encode(&self) -> [u8; TV_TCP_HEADER_BYTES] {
        let [m0, m1] = TV_TCP_MAGIC;
        let [t0, t1] = self.track_id.to_be_bytes();
        let [s0, s1, s2, s3] = self.seq.to_be_bytes();
        let [p0, p1, p2, p3] = self.payload_len.to_be_bytes();
        let [u0, u1, u2, u3, u4, u5, u6, u7] = self.timestamp_us.to_be_bytes();
        [
            m0,
            m1,
            self.version,
            self.kind.as_u8(),
            self.flags,
            self.codec_id,
            t0,
            t1,
            s0,
            s1,
            s2,
            s3,
            p0,
            p1,
            p2,
            p3,
            u0,
            u1,
            u2,
            u3,
            u4,
            u5,
            u6,
            u7,
        ]
    }

    /// Decode and validate a 24-byte big-endian `tv-tcp/v1` header fail-closed.
    pub fn decode(raw: &[u8; TV_TCP_HEADER_BYTES]) -> Result<Self> {
        let [
            m0,
            m1,
            version,
            kind_raw,
            flags,
            codec_id,
            t0,
            t1,
            s0,
            s1,
            s2,
            s3,
            p0,
            p1,
            p2,
            p3,
            u0,
            u1,
            u2,
            u3,
            u4,
            u5,
            u6,
            u7,
        ] = *raw;
        let [exp_m0, exp_m1] = TV_TCP_MAGIC;
        if m0 != exp_m0 || m1 != exp_m1 {
            bail!("invalid tv-tcp/v1 magic: {m0:02x} {m1:02x}");
        }
        if version != TV_TCP_VERSION {
            bail!("unsupported tv-tcp/v1 version: {version}");
        }
        let kind = TvTcpFrameKind::from_u8(kind_raw)
            .ok_or_else(|| anyhow::anyhow!("unknown tv-tcp/v1 frame kind: 0x{kind_raw:02x}"))?;
        let track_id = u16::from_be_bytes([t0, t1]);
        let seq = u32::from_be_bytes([s0, s1, s2, s3]);
        let payload_len = u32::from_be_bytes([p0, p1, p2, p3]);
        let timestamp_us = u64::from_be_bytes([u0, u1, u2, u3, u4, u5, u6, u7]);
        if (payload_len as usize) > MAX_TV_TCP_PAYLOAD_BYTES {
            bail!("tv-tcp/v1 payload_len {payload_len} exceeds cap {MAX_TV_TCP_PAYLOAD_BYTES}");
        }
        Ok(Self {
            version,
            kind,
            flags,
            codec_id,
            track_id,
            seq,
            payload_len,
            timestamp_us,
        })
    }
}

/// Complete decoded `tv-tcp/v1` binary frame carrying a JSON payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvTcpFrame {
    pub header: TvTcpHeader,
    pub payload: Value,
}

impl TvTcpFrame {
    /// Serialize and write one `tv-tcp/v1` frame onto `writer`.
    pub fn write_to<W: Write>(
        writer: &mut W,
        kind: TvTcpFrameKind,
        seq: u32,
        timestamp_us: u64,
        payload: &Value,
    ) -> Result<()> {
        let body = serde_json::to_vec(payload).context("failed serializing tv-tcp/v1 JSON payload")?;
        if body.len() > MAX_TV_TCP_PAYLOAD_BYTES {
            bail!(
                "tv-tcp/v1 outbound payload {} bytes exceeds cap {MAX_TV_TCP_PAYLOAD_BYTES}",
                body.len()
            );
        }
        let payload_len = u32::try_from(body.len()).context("tv-tcp/v1 payload length overflow")?;
        let header = TvTcpHeader {
            version: TV_TCP_VERSION,
            kind,
            flags: 0,
            codec_id: 0,
            track_id: 0,
            seq,
            payload_len,
            timestamp_us,
        };
        writer
            .write_all(&header.encode())
            .context("failed writing tv-tcp/v1 24-byte header")?;
        writer
            .write_all(&body)
            .context("failed writing tv-tcp/v1 payload bytes")?;
        writer.flush().context("failed flushing tv-tcp/v1 stream")?;
        Ok(())
    }

    /// Read and validate one bounded `tv-tcp/v1` frame from `reader`.
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self> {
        let mut hdr_bytes = [0u8; TV_TCP_HEADER_BYTES];
        reader
            .read_exact(&mut hdr_bytes)
            .context("failed reading tv-tcp/v1 24-byte header")?;
        let header = TvTcpHeader::decode(&hdr_bytes)?;
        let len = (header.payload_len as usize).min(MAX_TV_TCP_PAYLOAD_BYTES);
        let payload = if len == 0 {
            Value::Null
        } else {
            let mut body = vec![0u8; len];
            reader
                .read_exact(&mut body)
                .context("failed reading tv-tcp/v1 payload bytes")?;
            serde_json::from_slice(&body).context("failed parsing tv-tcp/v1 JSON payload")?
        };
        Ok(Self { header, payload })
    }
}

/// Auditable receipt from a live `tv-tcp/v1` `StateTick -> JevPreJudge -> ActionStreamLine` probe.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TvTcpRoundTripReceipt {
    pub addr: String,
    pub model: String,
    pub rt_session_id: String,
    pub max_context_tokens: u64,
    pub baseline_1m_ok: bool,
    pub frame_rev: u64,
    pub jev_pre_judge: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_stream_line: Option<Value>,
    pub round_trip_ms: f64,
}

/// Execute a live `tv-tcp/v1` `SessionInit -> SessionReady -> StateTick -> JevPreJudge +
/// ActionStreamLine -> SessionClose` round-trip against a local or remote `tv serve` TCP port.
pub fn probe_tv_tcp_state_tick(
    addr: &str,
    model: &str,
    frame_rev: u64,
    timeout: Duration,
) -> Result<TvTcpRoundTripReceipt> {
    let mut stream =
        TcpStream::connect(addr).with_context(|| format!("failed connecting to tv-tcp/v1 endpoint {addr}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .context("failed setting tv-tcp/v1 read timeout")?;
    stream
        .set_write_timeout(Some(timeout))
        .context("failed setting tv-tcp/v1 write timeout")?;

    TvTcpFrame::write_to(
        &mut stream,
        TvTcpFrameKind::SessionInit,
        1,
        0,
        &json!({
            "model": model,
            "session_id": format!("prx-skydive-probe-{frame_rev}")
        }),
    )?;
    let ready = TvTcpFrame::read_from(&mut stream)?;
    if ready.header.kind != TvTcpFrameKind::SessionReady {
        bail!(
            "expected tv-tcp/v1 SessionReady (0x02), got {:?}: {}",
            ready.header.kind,
            ready.payload
        );
    }
    let rt_session_id = ready
        .payload
        .get("rt_session_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let max_context_tokens = ready
        .payload
        .get("max_context_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let baseline_1m_ok = max_context_tokens >= BASELINE_CONTEXT_TOKENS;

    let started = Instant::now();
    TvTcpFrame::write_to(
        &mut stream,
        TvTcpFrameKind::StateTick,
        2,
        1_000_000,
        &json!({
            "frame_rev": frame_rev,
            "prompt": "User said 'click Save'. AX elements: btn_save (Save), btn_delete (Delete).",
            "options": ["click:btn_save", "click:btn_delete"],
            "act_min_confidence": 0.50,
            "zone_c_reset": true,
            "six_clocks_t0_us": 1_000_000
        }),
    )?;

    let first = TvTcpFrame::read_from(&mut stream)?;
    let round_trip_ms = started.elapsed().as_secs_f64() * 1000.0;
    if first.header.kind != TvTcpFrameKind::JevPreJudge {
        bail!(
            "expected tv-tcp/v1 JevPreJudge (0x12) after StateTick, got {:?}: {}",
            first.header.kind,
            first.payload
        );
    }

    // Read optional immediate ActionStreamLine (0x13) with short bounded wait.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(750)));
    let action_stream_line = match TvTcpFrame::read_from(&mut stream) {
        Ok(frame) if frame.header.kind == TvTcpFrameKind::ActionStreamLine => Some(frame.payload),
        _ => None,
    };

    let _ = TvTcpFrame::write_to(&mut stream, TvTcpFrameKind::SessionClose, 3, 0, &json!({}));

    Ok(TvTcpRoundTripReceipt {
        addr: addr.to_owned(),
        model: model.to_owned(),
        rt_session_id,
        max_context_tokens,
        baseline_1m_ok,
        frame_rev,
        jev_pre_judge: first.payload,
        action_stream_line,
        round_trip_ms,
    })
}
