//! Multi-platform messaging transport layer, per-sender turn routing, and listener supervision.
//! Platform adapters implement [`traits::Channel`] and are launched via [`start_channels`]
//! under the active [`crate::config::ConfigGeneration`]. New adapters register their module
//! here and wire construction into [`startup`].

#![allow(clippy::print_stdout, clippy::print_stderr)]

pub mod activity;
pub mod cli;
pub mod dingtalk;
pub mod discord;
pub mod email_channel;
pub mod imessage;
pub mod irc;
pub mod lark;
pub mod linq;
pub mod mattermost;
pub mod nextcloud_talk;
pub mod outbound_registry;
pub mod pre_gate;
pub mod qq;
pub mod ramflux;
#[cfg(test)]
mod recording_fixture;
pub mod rich;
pub mod rich_turn;
pub mod signal;
pub mod signal_native;
pub mod slack;
pub mod telegram;
pub mod terminal;
pub mod traits;
pub(crate) mod turn_source;
pub mod wacli;
pub(crate) mod webhook_server;
pub mod whatsapp;
#[cfg(feature = "whatsapp-web")] // optional web transport
pub mod whatsapp_storage;
#[cfg(feature = "whatsapp-web")] // optional web transport
pub mod whatsapp_web;

#[cfg(feature = "whatsapp-web")] // optional web transport
pub use self::whatsapp_web::WhatsAppWebChannel;
pub use self::{
    cli::CliChannel,
    dingtalk::DingTalkChannel,
    discord::DiscordChannel,
    email_channel::EmailChannel,
    imessage::IMessageChannel,
    irc::IrcChannel,
    lark::LarkChannel,
    linq::LinqChannel,
    mattermost::MattermostChannel,
    nextcloud_talk::NextcloudTalkChannel,
    qq::QQChannel,
    ramflux::RamfluxChannel,
    rich::RichChannel,
    signal::SignalChannel,
    signal_native::SignalNativeChannel,
    slack::SlackChannel,
    telegram::TelegramChannel,
    terminal::TerminalChannel,
    traits::{Channel, ChatKind, SendMessage},
    wacli::WacliChannel,
    whatsapp::WhatsAppChannel,
};

mod dispatch;
mod doctor;
mod history;
mod inbound_policy;
mod prompt_context;
mod response_sanitize;
mod runtime_commands;
mod service;
mod signal_vision;
mod smart_gate;
mod startup;
mod supervisor;
mod turn;
pub(crate) mod turn_awareness;
mod turn_failure;
mod turn_keepalive;

pub use self::doctor::*;
use self::history::append_sender_turn;
use self::inbound_policy::{ConversationKey, chat_kind_from_message};
pub use self::prompt_context::*;
pub(crate) use self::response_sanitize::*;
#[cfg(test)]
pub(crate) use self::runtime_commands::*;
pub use self::startup::*;
#[cfg(test)]
pub(crate) use self::turn_failure::*;

use crate::agent::document_ingest::DocumentIngestRuntime;
/// Canonical maximum characters per injected workspace file.
pub use crate::agent::prompt::{BOOTSTRAP_MAX_CHARS, build_identity_prompt};
use crate::agent::response_guard::strip_fabricated_tool_markers_from_assistant_turns;
use crate::agent::turn_contracts::ScopeContext;
use crate::config::Config;
use crate::hooks::HookManager;
use crate::identity;
#[cfg(test)] // unit-test import
use crate::memory::MemoryEventRecording;
use crate::memory::{self, ChatProfile, Memory, MemoryFabric, MemoryPrincipal, MemoryVisibility, MemoryWriteContext};
use crate::observability::{self, Observer};
use crate::providers::{self, ChatMessage, ChatRequest, Provider};
use crate::runtime;
use crate::runtime::envelope::RuntimeEnvelope;
#[cfg(test)]
use crate::security::SideEffectGate;
use crate::security::inbound_gate::InboundGate;
#[cfg(test)]
use crate::security::policy::ResourceRiskLevel;
use crate::tools::{self, Tool};
use crate::util::truncate_with_ellipsis;
use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// Maximum history messages retained per sender conversation.
const MAX_CHANNEL_HISTORY: usize = 200;
/// Maximum number of persisted sessions hydrated during channel startup.
const MAX_HYDRATED_SESSIONS: usize = 100;
const DEFAULT_CHANNEL_INITIAL_BACKOFF_SECS: u64 = 1 + 1;
const DEFAULT_CHANNEL_MAX_BACKOFF_SECS: u64 = 30 * 2;
/// Bounded depth of the shared inbound listener queue providing upstream backpressure.
const CHANNEL_INBOUND_QUEUE_CAPACITY: usize = 100;
const CHANNEL_CIRCUIT_BREAKER_FAILURES: u32 = 5;
const CHANNEL_CIRCUIT_BREAKER_BACKOFF_MULTIPLIER: u32 = 5;
const CHANNEL_TYPING_REFRESH_INTERVAL_SECS: u64 = 2 * 2;
const CHANNEL_HEALTH_HEARTBEAT_SECS: u64 = 15 * 2;
const MODEL_CACHE_FILE: &str = concat!("models_cache", ".json");
const MODEL_CACHE_PREVIEW_LIMIT: usize = 5 * 2;
const SIGNAL_IMAGE_UNCERTAINTY_FALLBACK: &str =
    "I could not identify this image with confidence. Please send a clearer picture or add some context.";

const SYSTEMD_STATUS_ARGS: [&str; 3] = ["--user", "is-active", "prx.service"];
const SYSTEMD_RESTART_ARGS: [&str; 3] = ["--user", "restart", "prx.service"];
const OPENRC_STATUS_ARGS: [&str; 2] = ["prx", "status"];
const OPENRC_RESTART_ARGS: [&str; 2] = ["prx", "restart"];

type ProviderCacheKey = providers::generation::GenerationProviderCacheKey;
type ProviderCacheMap = providers::generation::GenerationProviderCache;
type ConversationHistoryMap = std::sync::Arc<parking_lot::Mutex<HashMap<String, Vec<ChatMessage>>>>;
type RouteSelectionMap = std::sync::Arc<parking_lot::Mutex<HashMap<String, ChannelRouteSelection>>>;

mod runtime_state {
    use super::{ConversationHistoryMap, ProviderCacheMap, RouteSelectionMap, turn_source};
    use crate::channels::traits::Channel;
    use crate::hooks::HookManager;
    use crate::memory::{Memory, MemoryEventRecording};
    use crate::observability::Observer;
    use crate::providers;
    #[cfg(test)]
    use crate::providers::Provider;
    use crate::tools::Tool;
    use serde::Deserialize;
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::sync::Arc as Shared;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    type Text = std::string::String;
    type Flag = core::primitive::bool;
    type Temp = core::primitive::f64;

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) struct RouteOverride {
        pub(super) provider: Text,
        pub(super) model: Text,
    }

    impl RouteOverride {
        pub(super) fn display_provider(&self) -> std::borrow::Cow<'_, str> {
            providers::redact_endpoint_userinfo(&self.provider)
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) enum RuntimeSlashDirective {
        ShowProviders, // list available providers
        SetProvider(Text),
        ShowModel, // inspect active model
        SetModel(Text),
    }

    #[derive(Clone, Debug, Default, Deserialize)]
    pub(super) struct CachedModelsFile {
        pub(super) entries: std::vec::Vec<CachedProviderModels>,
    }

    #[derive(Clone, Debug, Default, Deserialize)]
    pub(super) struct CachedProviderModels {
        pub(super) provider: Text,
        pub(super) models: std::vec::Vec<Text>,
    }

    #[derive(Clone, Debug)]
    pub(super) struct DefaultRouteSpec {
        pub(super) default_provider: Text,
        pub(super) model: Text,
        pub(super) temperature: Temp,
    }

    #[derive(Clone)]
    pub(super) struct TurnConfigSnapshot {
        pub(super) multimodal: crate::config::schema::MultimodalConfig,
        pub(super) read_only_tool_concurrency_window: usize,
        pub(super) priority_scheduling_enabled: Flag,
        pub(super) low_priority_tools: std::vec::Vec<Text>,
        pub(super) tool_tiering: crate::config::ToolTieringConfig,
    }

    /// Legacy test fixture for the pre-ConfigGeneration channel security swap.
    #[cfg(test)]
    #[derive(Clone)]
    pub(super) struct SecurityGen {
        pub(super) security: Shared<crate::security::SecurityPolicy>,
    }

    #[derive(Clone, Debug)]
    pub(super) struct InboundPolicyConfig {
        pub(super) dm_policy: crate::config::DmPolicy,
        pub(super) group_policy: crate::config::GroupPolicy,
        pub(super) allowed_from: HashSet<Text>,
        pub(super) group_allow_from: HashSet<Text>,
    }

    #[cfg_attr(all(), derive(Clone))]
    pub(super) struct RuntimeContext {
        pub(super) publication_slot: Shared<turn_source::publication_slot::ChannelPublicationSlot>,
        pub(super) config: crate::config::SharedConfig,
        #[cfg(test)]
        pub(super) config_generation: Shared<crate::config::ConfigGeneration>,
        pub(super) channels_by_name: Shared<HashMap<Text, Shared<dyn Channel>>>,
        #[cfg(test)]
        pub(super) provider: Shared<dyn Provider>,
        #[cfg(test)]
        pub(super) default_provider: Shared<Text>,
        pub(super) memory: Shared<dyn Memory>,
        pub(super) tools_registry: Shared<std::vec::Vec<Box<dyn Tool>>>,
        pub(super) observer: Shared<dyn Observer>,
        pub(super) hooks: Shared<HookManager>,
        #[cfg(test)]
        pub(super) model: Shared<Text>,
        #[cfg(test)]
        pub(super) temperature: Temp,
        pub(super) auto_save_memory: Flag,
        pub(super) memory_event_recording: MemoryEventRecording,
        #[cfg(test)]
        pub(super) read_only_tool_concurrency_window: usize,
        #[cfg(test)]
        pub(super) priority_scheduling_enabled: Flag,
        #[cfg(test)]
        pub(super) low_priority_tools: std::vec::Vec<Text>,
        pub(super) conversation_histories: ConversationHistoryMap,
        pub(super) provider_cache: ProviderCacheMap,
        pub(super) route_overrides: RouteSelectionMap,
        #[cfg(test)]
        pub(super) api_key: core::option::Option<Text>,
        #[cfg(test)]
        pub(super) api_url: core::option::Option<Text>,
        #[cfg(test)]
        pub(super) reliability: Shared<crate::config::ReliabilityConfig>,
        pub(super) provider_runtime_options: providers::ProviderRuntimeOptions,
        pub(super) workspace_dir: Shared<PathBuf>,
        pub(super) interrupt_on_new_message: Flag,
        #[cfg(test)]
        pub(super) multimodal: crate::config::schema::MultimodalConfig,
        #[cfg(test)]
        pub(super) security: Shared<arc_swap::ArcSwap<SecurityGen>>,
        #[cfg(test)]
        pub(super) tool_tiering: crate::config::ToolTieringConfig,
        pub(super) signal_inbound_policy: Option<InboundPolicyConfig>,
        pub(super) whatsapp_inbound_policy: Option<InboundPolicyConfig>,
        pub(super) bot_names: std::vec::Vec<Text>,
        pub(super) bot_uuids: std::vec::Vec<Text>,
        pub(super) mention_only_by_channel: HashMap<Text, Flag>,
        pub(super) group_reply_mode_by_channel: HashMap<Text, crate::config::GroupReplyMode>,
        pub(super) smart_reply_cooldown: Shared<parking_lot::Mutex<HashMap<Text, std::time::Instant>>>,
        #[cfg(test)]
        pub(super) test_inbound_authorizer:
            Option<Shared<dyn crate::security::inbound_gate::InboundAuthorizer + Send + Sync>>,
    }

    #[cfg_attr(all(), derive(Clone))]
    pub(super) struct ActiveSenderTurn {
        pub(super) task_id: core::primitive::u64,
        pub(super) cancellation: CancellationToken,
        pub(super) completion: Shared<TurnCompletionLatch>,
    }

    pub(super) struct TurnCompletionLatch {
        settled: AtomicBool,
        waker: Notify,
    }

    pub(super) struct TurnCompletionGuard(pub(super) Shared<TurnCompletionLatch>);

    impl Drop for TurnCompletionGuard {
        fn drop(&mut self) {
            self.0.mark_done();
        }
    }

    impl TurnCompletionLatch {
        pub(super) const fn new() -> Self {
            let settled = AtomicBool::new(false);
            let waker = Notify::const_new();
            Self { settled, waker }
        }

        pub(super) fn mark_done(&self) {
            self.settled.store(true, Ordering::Release);
            self.waker.notify_one();
        }

        pub(super) async fn wait(&self) {
            if !self.settled.load(Ordering::Acquire) {
                self.waker.notified().await;
            }
        }
    }
}

#[cfg(test)] // unit-test reexport
use runtime_state::SecurityGen;
use runtime_state::{
    ActiveSenderTurn as InFlightSenderTaskState, CachedModelsFile as ModelCacheState,
    DefaultRouteSpec as ChannelRuntimeDefaults, InboundPolicyConfig, RouteOverride as ChannelRouteSelection,
    RuntimeContext as ChannelRuntimeContext, RuntimeSlashDirective as ChannelRuntimeCommand,
    TurnCompletionGuard as InFlightTaskCompletionGuard, TurnCompletionLatch as InFlightTaskCompletion,
    TurnConfigSnapshot as ChannelMessageRuntimeSnapshot,
};

#[cfg(test)] // unit-test module
mod tests;
#[cfg(test)] // unit-test entrypoints
pub(crate) use tests::{drive_disabled_engine_channel_entry, drive_search_channel_entry};
