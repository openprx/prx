//! Provider authentication profile management, OAuth flows, and credential resolution.

pub mod anthropic_token;
pub mod discovery;
pub mod openai_oauth;
pub mod openrouter_oauth;
pub mod profiles;
mod service;
pub mod terms;
pub mod xai_oauth;

pub use self::service::{
    AuthService, default_profile_id, normalize_provider, select_profile_id, state_dir_from_config,
};
