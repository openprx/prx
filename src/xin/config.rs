//! Configuration for the xin autonomous task engine.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const fn default_interval_minutes() -> u32 {
    5
}
const fn default_stale_timeout_minutes() -> u32 {
    60
}
const fn default_step_retry_backoff_secs() -> u64 {
    10
}
const fn default_step_retry_backoff_max_secs() -> u64 {
    900
}
const fn default_in_process_scheduler() -> bool {
    true
}
/// Configuration for the xin autonomous task engine (`[xin]`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct XinConfig {
    /// Tick interval in minutes (minimum 1). Default: 5.
    #[serde(default = "default_interval_minutes")]
    pub interval_minutes: u32,

    /// Minutes after which a running task is marked stale. Default: 60.
    #[serde(default = "default_stale_timeout_minutes")]
    pub stale_timeout_minutes: u32,

    /// Wait in seconds before the first retry of a failed goal step that sets
    /// no `retry_backoff_secs` of its own; each further failure doubles it.
    /// 0 retries at once. Pacing only: the step is never refused. Default: 10.
    #[serde(default = "default_step_retry_backoff_secs")]
    pub step_retry_backoff_secs: u64,

    /// Longest wait in seconds between retries of a failed goal step.
    /// Default: 900.
    #[serde(default = "default_step_retry_backoff_max_secs")]
    pub step_retry_backoff_max_secs: u64,

    /// Whether `prx chat` (fullscreen, `--plain` and `--message`) runs the Xin
    /// dispatcher itself while no live `prx daemon` serves the workspace, so
    /// goals and tasks created from a chat run without a daemon. `false`
    /// leaves all Xin work to a daemon. Default: true.
    #[serde(default = "default_in_process_scheduler")]
    pub in_process_scheduler: bool,
}

impl Default for XinConfig {
    fn default() -> Self {
        Self {
            interval_minutes: default_interval_minutes(),
            stale_timeout_minutes: default_stale_timeout_minutes(),
            step_retry_backoff_secs: default_step_retry_backoff_secs(),
            step_retry_backoff_max_secs: default_step_retry_backoff_max_secs(),
            in_process_scheduler: default_in_process_scheduler(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_recovery_cadence() {
        let cfg = XinConfig::default();
        assert_eq!(cfg.interval_minutes, 5);
        assert_eq!(cfg.stale_timeout_minutes, 60);
        assert_eq!(cfg.step_retry_backoff_secs, 10);
        assert_eq!(cfg.step_retry_backoff_max_secs, 900);
    }

    #[test]
    fn deserialize_minimal_toml() {
        let toml_str = "";
        let cfg: XinConfig = toml::from_str(toml_str).expect("parse minimal xin config");
        assert_eq!(cfg.interval_minutes, 5);
    }

    #[test]
    fn deserialize_full_toml() {
        let toml_str = r#"
            interval_minutes = 10
            stale_timeout_minutes = 120
        "#;
        let cfg: XinConfig = toml::from_str(toml_str).expect("parse full xin config");
        assert_eq!(cfg.interval_minutes, 10);
        assert_eq!(cfg.stale_timeout_minutes, 120);
    }
}
