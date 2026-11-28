pub(super) const GROUP_TARGET_PREFIX: &str = "group:";
pub(super) const SIGNAL_DM_DEDUPE_WINDOW_SECS: u64 = 5;
/// Slack added to the worst-case REST poll spacing before a missing round-trip
/// is reported (not acted upon) as a stall.
pub(super) const SIGNAL_LIVENESS_GRACE_SECS: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecipientTarget {
    Direct(String),
    Group(String),
}
