//! Agent identity subsystem: workspace markdown files, delegated roles, and AIEOS JSON profiles.

pub mod aieos;
pub mod delegated;
pub mod roles;
pub mod root;
pub mod scaffold;

pub use aieos::{
    AieosIdentity, CapabilitiesSection, HistorySection, IdentitySection, InterestsSection, LinguisticsSection,
    MotivationsSection, Names, OceanTraits, PhysicalitySection, PsychologySection, aieos_to_system_prompt,
    is_aieos_configured, load_aieos_identity,
};
