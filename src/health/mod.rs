//! Process-wide component health registry, readiness evaluation, and state-file JSON projection.

mod sanitize;
mod store;
mod types;

#[cfg(test)]
pub use self::store::readiness;
pub use self::store::{
    bump_component_restart, mark_component_advisory, mark_component_degraded, mark_component_error, mark_component_ok,
    mark_component_starting, mark_component_stopped, mark_component_stopping, readiness_from_snapshot,
    register_component, set_component_activity, snapshot, snapshot_json, touch_component, wait_until_ready,
};
pub use self::types::{ComponentActivity, ComponentHealth, ComponentState, HealthSnapshot};

#[cfg(test)]
mod provider_circuits;
#[cfg(test)]
mod tests;
