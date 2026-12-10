//! Data model for the static integration catalog and capability readiness mapping.

use crate::capability::{CapabilityAvailability, CapabilityAvailabilityLevel};
use crate::config::Config;

/// Configuration-level status derived purely from static inspection of [`Config`].
///
/// Catalog status intentionally stops short of claiming live network health; live
/// transport health belongs to runtime component probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationStatus {
    /// Known integration whose required configuration keys are absent.
    Unconfigured,
    /// Configuration keys are present, though live connectivity has not been verified.
    Configured,
    /// Built-in adapter or host capability available without external credentials.
    Ready,
    /// Catalog entry reserved for a future adapter with no registered backend yet.
    Planned,
}

/// Functional grouping used when rendering the integration catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationCategory {
    Chat,
    AiModel,
    Productivity,
    MusicAudio,
    SmartHome,
    ToolsAutomation,
    MediaCreative,
    Social,
    Platform,
}

const ORDERED_CATEGORIES: [IntegrationCategory; 9] = [
    IntegrationCategory::Chat,
    IntegrationCategory::AiModel,
    IntegrationCategory::Productivity,
    IntegrationCategory::MusicAudio,
    IntegrationCategory::SmartHome,
    IntegrationCategory::ToolsAutomation,
    IntegrationCategory::MediaCreative,
    IntegrationCategory::Social,
    IntegrationCategory::Platform,
];

impl IntegrationCategory {
    /// Human-facing section heading for CLI listings and detail views.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat Providers",
            Self::AiModel => "AI Models",
            Self::Productivity => "Productivity",
            Self::MusicAudio => "Music & Audio",
            Self::SmartHome => "Smart Home",
            Self::ToolsAutomation => "Tools & Automation",
            Self::MediaCreative => "Media & Creative",
            Self::Social => "Social",
            Self::Platform => "Platforms",
        }
    }

    /// Canonical display order across all integration categories.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &ORDERED_CATEGORIES
    }
}

/// Descriptor for a single entry in the integration catalog.
pub struct IntegrationEntry {
    pub name: &'static str,
    pub description: &'static str,
    pub category: IntegrationCategory,
    pub status_fn: fn(&Config) -> IntegrationStatus,
}

impl IntegrationEntry {
    /// Translate static catalog status into the unified capability availability model.
    #[must_use]
    pub fn availability(&self, cfg: &Config) -> CapabilityAvailability {
        let title = self.name;
        match (self.status_fn)(cfg) {
            IntegrationStatus::Unconfigured => CapabilityAvailability::declared(format!(
                "{title} is declared, but required configuration was not detected"
            )),
            IntegrationStatus::Configured => CapabilityAvailability::configured(format!(
                "{title} configuration was detected; runtime readiness has not been probed"
            )),
            IntegrationStatus::Ready => {
                CapabilityAvailability::ready(format!("{title} has an executable built-in backend registered"))
            }
            IntegrationStatus::Planned => CapabilityAvailability::declared(format!(
                "{title} is catalog-only; no executable backend is registered"
            )),
        }
    }
}

/// Badge icon and short title corresponding to a capability availability tier.
#[must_use]
pub(crate) const fn availability_badge(level: CapabilityAvailabilityLevel) -> (&'static str, &'static str) {
    match level {
        CapabilityAvailabilityLevel::Declared => ("⚪", "Declared"),
        CapabilityAvailabilityLevel::Configured => ("🟡", "Configured"),
        CapabilityAvailabilityLevel::Ready => ("✅", "Ready"),
        CapabilityAvailabilityLevel::Healthy => ("💚", "Healthy"),
    }
}
