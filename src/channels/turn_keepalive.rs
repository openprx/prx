//! Keepalive of a rich turn that waits on a silent provider.
//!
//! While a provider call of the turn is in flight, no content frame of the
//! turn has been sent since that call started, and the turn has sent no
//! frame for the channel's interval, the turn repeats `turn.status`
//! `thinking` with its own turn id. A content frame, a new frame of any kind,
//! the end of the call, or the end of the model work stops it; the next
//! provider call of the turn arms it again. Nothing ends the wait: the user
//! can cancel the turn. While a scheduled provider wait the peer was shown
//! lasts, the repeated frame is that same `provider_waiting` (same `wait_ms`
//! and `retry_at`) instead, so the peer keeps its countdown. The frame takes
//! the channel's normal path, so a progress frame with no connection is
//! dropped as any other.

use super::rich::{RichChannel, RichReply, TurnState, TurnStatus};
use crate::runtime::provider_activity::TurnProviderCalls;
use tokio::time::Instant;

/// A scheduled provider wait the peer was shown: its `wait_ms` and
/// `retry_at`.
pub(super) type ShownWait = (u64, chrono::DateTime<chrono::Utc>);

/// Repeats `thinking`, or the shown `provider_waiting`, for one turn of a
/// rich channel.
pub(super) struct TurnKeepalive<'a> {
    pub(super) rich: &'a dyn RichChannel,
    pub(super) conversation_id: &'a str,
    pub(super) turn_id: &'a str,
    pub(super) calls: &'a TurnProviderCalls,
}

impl TurnKeepalive<'_> {
    /// When the turn is next due, if it is waiting on its provider now;
    /// `None` when the channel sends no keepalive for it.
    pub(super) fn next_check(&self) -> Option<Instant> {
        let marks = self.rich.turn_keepalive(self.conversation_id, self.turn_id)?;
        Some(
            marks
                .last_frame
                .checked_add(marks.interval)
                .unwrap_or_else(Instant::now),
        )
    }

    /// Send `thinking`, or `shown_wait` again while it lasts, when the turn
    /// is due. Returns when to look again: after a full interval when
    /// nothing was due or the frame went out, at the turn's own deadline
    /// while it is not due yet.
    pub(super) async fn tick(&self, shown_wait: Option<ShownWait>) -> Option<Instant> {
        let marks = self.rich.turn_keepalive(self.conversation_id, self.turn_id)?;
        let now = Instant::now();
        let later = now.checked_add(marks.interval);
        let Some(waiting_since) = self.calls.waiting_since() else {
            return later;
        };
        if marks.last_content.is_some_and(|content| content >= waiting_since) {
            // The provider is not silent: its answer is being sent.
            return later;
        }
        let idle = now.saturating_duration_since(marks.last_frame);
        if idle < marks.interval {
            return marks.last_frame.checked_add(marks.interval).or(later);
        }
        let idle_ms = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
        // A peer that no longer shows provider waits (a new connection
        // without the capability) gets `thinking`.
        let shown_wait = shown_wait.filter(|_| self.rich.shows_provider_waits(self.conversation_id));
        let (state, sent) = match shown_wait {
            Some((wait_ms, retry_at)) => (
                "provider_waiting",
                self.rich
                    .send_provider_wait(self.conversation_id, self.turn_id, wait_ms, retry_at)
                    .await,
            ),
            None => {
                let status = RichReply::Status(TurnStatus {
                    conversation_id: self.conversation_id.to_owned(),
                    turn_id: self.turn_id.to_owned(),
                    state: TurnState::Thinking,
                    error: None,
                    approval_id: None,
                });
                ("thinking", self.rich.send_rich(&status).await)
            }
        };
        match sent {
            Ok(()) => tracing::debug!(turn_id = %self.turn_id, idle_ms, state, "ramflux turn keepalive sent"),
            Err(error) => {
                tracing::debug!(%error, turn_id = %self.turn_id, idle_ms, state, "ramflux turn keepalive was not sent");
            }
        }
        later
    }
}
