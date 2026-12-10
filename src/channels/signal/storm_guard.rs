use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub(super) struct SignalStormSettings {
    pub(super) dedupe_ttl: Duration,
    min_reply_interval: Duration,
    abnormal_threshold: usize,
    abnormal_window: Duration,
    breaker_duration: Duration,
}

impl From<crate::config::schema::SignalStormProtectionConfig> for SignalStormSettings {
    fn from(value: crate::config::schema::SignalStormProtectionConfig) -> Self {
        Self {
            dedupe_ttl: Duration::from_secs(value.dedupe_ttl_secs),
            min_reply_interval: Duration::from_secs(value.min_reply_interval_secs),
            abnormal_threshold: value.abnormal_threshold,
            abnormal_window: Duration::from_secs(value.abnormal_window_secs),
            breaker_duration: Duration::from_secs(value.breaker_duration_secs),
        }
    }
}

#[derive(Debug)]
pub(super) struct SignalStormGuard {
    pub(super) settings: SignalStormSettings,
    seen_fingerprints: HashMap<String, Instant>,
    last_reply_by_target: HashMap<String, Instant>,
    non_user_events: HashMap<String, VecDeque<Instant>>,
    breaker_until: HashMap<String, Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UserEventGuardDecision {
    Allowed,
    BreakerOpen,
    Duplicate,
    MinReplyInterval,
}

impl SignalStormGuard {
    pub(super) fn new(config: crate::config::schema::SignalStormProtectionConfig) -> Self {
        Self {
            settings: config.into(),
            seen_fingerprints: HashMap::new(),
            last_reply_by_target: HashMap::new(),
            non_user_events: HashMap::new(),
            breaker_until: HashMap::new(),
        }
    }

    pub(super) fn is_breaker_open(&mut self, key: &str, now: Instant) -> bool {
        if let Some(until) = self.breaker_until.get(key).copied() {
            if until > now {
                return true;
            }
            self.breaker_until.remove(key);
        }
        false
    }

    pub(super) fn record_non_user_event(&mut self, key: &str, now: Instant) -> bool {
        if self.settings.abnormal_threshold == 0
            || self.settings.abnormal_window.is_zero()
            || self.settings.breaker_duration.is_zero()
        {
            return false;
        }

        let events = self.non_user_events.entry(key.to_string()).or_default();
        while let Some(front) = events.front().copied() {
            if now.duration_since(front) > self.settings.abnormal_window {
                let _ = events.pop_front();
            } else {
                break;
            }
        }

        events.push_back(now);
        if events.len() >= self.settings.abnormal_threshold {
            self.breaker_until
                .insert(key.to_string(), now + self.settings.breaker_duration);
            events.clear();
            return true;
        }

        false
    }

    pub(super) fn is_duplicate(&self, fingerprint: &str, ttl: Duration, now: Instant) -> bool {
        if ttl.is_zero() {
            return false;
        }
        self.seen_fingerprints
            .get(fingerprint)
            .is_some_and(|seen_at| now.duration_since(*seen_at) <= ttl)
    }

    pub(super) fn within_min_reply_interval(&self, key: &str, now: Instant) -> bool {
        if self.settings.min_reply_interval.is_zero() {
            return false;
        }
        self.last_reply_by_target
            .get(key)
            .is_some_and(|last_at| now.duration_since(*last_at) < self.settings.min_reply_interval)
    }

    pub(super) fn record_user_pass(
        &mut self,
        key: &str,
        fingerprint: &str,
        now: Instant,
        enforce_min_reply_interval: bool,
    ) {
        if !self.settings.dedupe_ttl.is_zero() {
            self.seen_fingerprints.insert(fingerprint.to_string(), now);
        }
        if enforce_min_reply_interval && !self.settings.min_reply_interval.is_zero() {
            self.last_reply_by_target.insert(key.to_string(), now);
        }
        self.prune(now);
    }

    fn prune(&mut self, now: Instant) {
        if !self.settings.dedupe_ttl.is_zero() {
            self.seen_fingerprints
                .retain(|_, seen_at| now.duration_since(*seen_at) <= self.settings.dedupe_ttl);
        } else {
            self.seen_fingerprints.clear();
        }

        if !self.settings.min_reply_interval.is_zero() {
            self.last_reply_by_target
                .retain(|_, last_at| now.duration_since(*last_at) <= self.settings.min_reply_interval);
        } else {
            self.last_reply_by_target.clear();
        }

        self.breaker_until.retain(|_, until| *until > now);

        if self.settings.abnormal_window.is_zero() {
            self.non_user_events.clear();
        } else {
            self.non_user_events.retain(|_, events| {
                while let Some(front) = events.front().copied() {
                    if now.duration_since(front) > self.settings.abnormal_window {
                        let _ = events.pop_front();
                    } else {
                        break;
                    }
                }
                !events.is_empty()
            });
        }
    }
}
