//! Built-in catalog of chat channels, model providers, tools, and host platforms.

use super::{IntegrationCategory, IntegrationEntry, IntegrationStatus};
use crate::config::Config;
use crate::providers::{
    is_glm_alias, is_huggingface_alias, is_litellm_alias, is_minimax_alias, is_moonshot_alias, is_qianfan_alias,
    is_qwen_alias, is_vllm_alias, is_zai_alias,
};

const fn configured_if(present: bool) -> IntegrationStatus {
    if present {
        IntegrationStatus::Configured
    } else {
        IntegrationStatus::Unconfigured
    }
}

fn has_default_provider(cfg: &Config, expected: &str) -> IntegrationStatus {
    configured_if(cfg.default_provider.as_deref() == Some(expected))
}

fn matches_provider_alias(cfg: &Config, matcher: fn(&str) -> bool) -> IntegrationStatus {
    configured_if(cfg.default_provider.as_deref().is_some_and(matcher))
}

fn has_model_prefix(cfg: &Config, prefix: &str) -> IntegrationStatus {
    configured_if(
        cfg.default_model
            .as_deref()
            .is_some_and(|model| model.starts_with(prefix)),
    )
}

const fn status_planned(_: &Config) -> IntegrationStatus {
    IntegrationStatus::Planned
}

const fn status_unconfigured(_: &Config) -> IntegrationStatus {
    IntegrationStatus::Unconfigured
}

const fn status_ready(_: &Config) -> IntegrationStatus {
    IntegrationStatus::Ready
}

const fn status_telegram(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.telegram.is_some())
}

const fn status_discord(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.discord.is_some())
}

const fn status_slack(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.slack.is_some())
}

const fn status_webhooks(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.webhook.is_some())
}

const fn status_whatsapp(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.whatsapp.is_some())
}

const fn status_signal(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.signal.is_some())
}

const fn status_imessage(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.imessage.is_some())
}

const fn status_dingtalk(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.dingtalk.is_some())
}

const fn status_qq(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.qq.is_some())
}

const fn status_email(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.channels_config.email.is_some())
}

fn status_openrouter(cfg: &Config) -> IntegrationStatus {
    configured_if(cfg.default_provider.as_deref() == Some("openrouter") && cfg.api_key.is_some())
}

fn status_anthropic(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "anthropic")
}

fn status_openai(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "openai")
}

fn status_google(cfg: &Config) -> IntegrationStatus {
    has_model_prefix(cfg, "google/")
}

fn status_deepseek(cfg: &Config) -> IntegrationStatus {
    has_model_prefix(cfg, "deepseek/")
}

fn status_xai(cfg: &Config) -> IntegrationStatus {
    has_model_prefix(cfg, "x-ai/")
}

fn status_mistral(cfg: &Config) -> IntegrationStatus {
    has_model_prefix(cfg, "mistral")
}

fn status_ollama(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "ollama")
}

fn status_perplexity(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "perplexity")
}

fn status_huggingface(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_huggingface_alias)
}

fn status_litellm(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_litellm_alias)
}

fn status_vllm(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_vllm_alias)
}

fn status_venice(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "venice")
}

fn status_vercel(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "vercel")
}

fn status_cloudflare_ai(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "cloudflare")
}

fn status_moonshot(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_moonshot_alias)
}

fn status_synthetic(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "synthetic")
}

fn status_opencode(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "opencode")
}

fn status_zai(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_zai_alias)
}

fn status_glm(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_glm_alias)
}

fn status_minimax(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_minimax_alias)
}

fn status_qwen(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_qwen_alias)
}

fn status_bedrock(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "bedrock")
}

fn status_qianfan(cfg: &Config) -> IntegrationStatus {
    matches_provider_alias(cfg, is_qianfan_alias)
}

fn status_groq(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "groq")
}

fn status_together(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "together")
}

fn status_fireworks(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "fireworks")
}

fn status_cohere(cfg: &Config) -> IntegrationStatus {
    has_default_provider(cfg, "cohere")
}

const fn status_macos(_: &Config) -> IntegrationStatus {
    if cfg!(target_os = "macos") {
        IntegrationStatus::Ready
    } else {
        IntegrationStatus::Unconfigured
    }
}

const fn status_linux(_: &Config) -> IntegrationStatus {
    if cfg!(target_os = "linux") {
        IntegrationStatus::Ready
    } else {
        IntegrationStatus::Unconfigured
    }
}

const fn spec(
    category: IntegrationCategory,
    name: &'static str,
    description: &'static str,
    status_fn: fn(&Config) -> IntegrationStatus,
) -> IntegrationEntry {
    IntegrationEntry {
        name,
        description,
        category,
        status_fn,
    }
}

const fn planned_spec(
    category: IntegrationCategory,
    name: &'static str,
    description: &'static str,
) -> IntegrationEntry {
    spec(category, name, description, status_planned)
}

static CATALOG_SPECS: &[fn() -> IntegrationEntry] = &[
    // Chat channels
    || {
        spec(
            IntegrationCategory::Chat,
            "Telegram",
            "Bot API long-polling adapter",
            status_telegram,
        )
    },
    || {
        spec(
            IntegrationCategory::Chat,
            "Discord",
            "Guilds, channels, and direct messages",
            status_discord,
        )
    },
    || {
        spec(
            IntegrationCategory::Chat,
            "Slack",
            "Workspace apps over Slack Web API",
            status_slack,
        )
    },
    || {
        spec(
            IntegrationCategory::Chat,
            "Webhooks",
            "Inbound HTTP trigger endpoint",
            status_webhooks,
        )
    },
    || {
        spec(
            IntegrationCategory::Chat,
            "WhatsApp",
            "Meta Cloud and Web session bridge",
            status_whatsapp,
        )
    },
    || {
        spec(
            IntegrationCategory::Chat,
            "Signal",
            "Encrypted messaging via signal-cli",
            status_signal,
        )
    },
    || {
        spec(
            IntegrationCategory::Chat,
            "iMessage",
            "macOS AppleScript messaging bridge",
            status_imessage,
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Chat,
            "Microsoft Teams",
            "Enterprise team messaging",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Chat,
            "Nostr",
            "Decentralized relay direct messages",
        )
    },
    || planned_spec(IntegrationCategory::Chat, "WebChat", "Embedded browser chat surface"),
    || {
        planned_spec(
            IntegrationCategory::Chat,
            "Nextcloud Talk",
            "Self-hosted Nextcloud conversations",
        )
    },
    || planned_spec(IntegrationCategory::Chat, "Zalo", "Zalo Bot platform messaging"),
    || {
        spec(
            IntegrationCategory::Chat,
            "DingTalk",
            "DingTalk Stream Mode bot adapter",
            status_dingtalk,
        )
    },
    || {
        spec(
            IntegrationCategory::Chat,
            "QQ Official",
            "Tencent QQ Bot API channel",
            status_qq,
        )
    },
    // AI model providers
    || {
        spec(
            IntegrationCategory::AiModel,
            "OpenRouter",
            "Unified multi-provider model routing",
            status_openrouter,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Anthropic",
            "Claude Sonnet and Opus model family",
            status_anthropic,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "OpenAI",
            "GPT and reasoning model endpoints",
            status_openai,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Google",
            "Gemini Pro and Flash model family",
            status_google,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "DeepSeek",
            "DeepSeek chat and reasoning models",
            status_deepseek,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "xAI",
            "Grok frontier language models",
            status_xai,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Mistral",
            "Mistral Large and Codestral models",
            status_mistral,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Ollama",
            "Local model server runtime",
            status_ollama,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Perplexity",
            "Search-grounded inference API",
            status_perplexity,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Hugging Face",
            "Open-weight hosted model inference",
            status_huggingface,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "LiteLLM",
            "OpenAI-compatible proxy gateway",
            status_litellm,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "vLLM",
            "High-throughput local serving engine",
            status_vllm,
        )
    },
    || {
        planned_spec(
            IntegrationCategory::AiModel,
            "LM Studio",
            "Desktop local inference server",
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Venice",
            "Privacy-oriented hosted inference",
            status_venice,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Vercel AI",
            "Vercel AI Gateway routing",
            status_vercel,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Cloudflare AI",
            "Cloudflare AI Gateway endpoints",
            status_cloudflare_ai,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Moonshot",
            "Kimi and Kimi Coding endpoints",
            status_moonshot,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Synthetic",
            "Synthetic hosted model endpoints",
            status_synthetic,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "OpenCode Zen",
            "Code-specialized inference models",
            status_opencode,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Z.AI",
            "Z.AI hosted model endpoints",
            status_zai,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "GLM",
            "Zhipu GLM model endpoints",
            status_glm,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "MiniMax",
            "MiniMax foundation model API",
            status_minimax,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Qwen",
            "DashScope Qwen model family",
            status_qwen,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Amazon Bedrock",
            "AWS managed foundation model service",
            status_bedrock,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Qianfan",
            "Baidu Qianfan model platform",
            status_qianfan,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Groq",
            "Low-latency LPU inference",
            status_groq,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Together AI",
            "Hosted open-weight model API",
            status_together,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Fireworks AI",
            "Fast open-weight model serving",
            status_fireworks,
        )
    },
    || {
        spec(
            IntegrationCategory::AiModel,
            "Cohere",
            "Command R+ chat and embeddings",
            status_cohere,
        )
    },
    // Productivity
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "GitHub",
            "Repositories, issues, and pull requests",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "Notion",
            "Pages and structured databases",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "Apple Notes",
            "macOS and iOS notes integration",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "Apple Reminders",
            "Native reminder lists",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "Obsidian",
            "Local Markdown vault graph",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "Things 3",
            "Personal task management",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "Bear Notes",
            "Markdown note organization",
        )
    },
    || planned_spec(IntegrationCategory::Productivity, "Trello", "Board and card workflows"),
    || {
        planned_spec(
            IntegrationCategory::Productivity,
            "Linear",
            "Engineering issue workflows",
        )
    },
    // Music & audio
    || planned_spec(IntegrationCategory::MusicAudio, "Spotify", "Media playback control"),
    || planned_spec(IntegrationCategory::MusicAudio, "Sonos", "Multi-room speaker control"),
    || planned_spec(IntegrationCategory::MusicAudio, "Shazam", "Audio track identification"),
    // Smart home
    || {
        planned_spec(
            IntegrationCategory::SmartHome,
            "Home Assistant",
            "Local home automation hub",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::SmartHome,
            "Philips Hue",
            "Connected lighting bridge",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::SmartHome,
            "8Sleep",
            "Smart mattress climate control",
        )
    },
    // Tools & automation
    || {
        spec(
            IntegrationCategory::ToolsAutomation,
            "Browser",
            "Headless Chrome/Chromium automation",
            status_unconfigured,
        )
    },
    || {
        spec(
            IntegrationCategory::ToolsAutomation,
            "Shell",
            "Subprocess command execution",
            status_ready,
        )
    },
    || {
        spec(
            IntegrationCategory::ToolsAutomation,
            "File System",
            "Workspace file read and write tools",
            status_ready,
        )
    },
    || {
        spec(
            IntegrationCategory::ToolsAutomation,
            "Cron",
            "Recurring scheduled task runner",
            status_unconfigured,
        )
    },
    || {
        planned_spec(
            IntegrationCategory::ToolsAutomation,
            "Voice",
            "Wake-word and spoken dialogue mode",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::ToolsAutomation,
            "Gmail",
            "Mailbox triggers and outbound mail",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::ToolsAutomation,
            "1Password",
            "Vault credential lookup",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::ToolsAutomation,
            "Weather",
            "Forecast and condition queries",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::ToolsAutomation,
            "Canvas",
            "Interactive visual workspace",
        )
    },
    // Media & creative
    || {
        planned_spec(
            IntegrationCategory::MediaCreative,
            "Image Gen",
            "Prompt-driven image synthesis",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::MediaCreative,
            "GIF Search",
            "Animated reaction lookup",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::MediaCreative,
            "Screen Capture",
            "Display capture and inspection",
        )
    },
    || {
        planned_spec(
            IntegrationCategory::MediaCreative,
            "Camera",
            "Still and video frame capture",
        )
    },
    // Social
    || planned_spec(IntegrationCategory::Social, "Twitter/X", "Timeline search and posting"),
    || {
        spec(
            IntegrationCategory::Social,
            "Email",
            "IMAP and SMTP mail adapter",
            status_email,
        )
    },
    // Platforms
    || {
        spec(
            IntegrationCategory::Platform,
            "macOS",
            "Native macOS runtime and AppleScript support",
            status_macos,
        )
    },
    || {
        spec(
            IntegrationCategory::Platform,
            "Linux",
            "Native Linux daemon and CLI runtime",
            status_linux,
        )
    },
    || {
        spec(
            IntegrationCategory::Platform,
            "Windows",
            "Windows host and WSL2 environments",
            status_unconfigured,
        )
    },
    || {
        spec(
            IntegrationCategory::Platform,
            "iOS",
            "Mobile access through chat channels",
            status_unconfigured,
        )
    },
    || {
        spec(
            IntegrationCategory::Platform,
            "Android",
            "Mobile access through chat channels",
            status_unconfigured,
        )
    },
];

/// Materialize the complete static integration catalog.
#[must_use]
pub fn all_integrations() -> Vec<IntegrationEntry> {
    CATALOG_SPECS.iter().map(|build| build()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CapabilityAvailabilityLevel;
    use crate::config::schema::{IMessageConfig, StreamMode, TelegramConfig};
    use std::collections::HashSet;

    fn lookup_entry<'a>(catalog: &'a [IntegrationEntry], target: &str) -> &'a IntegrationEntry {
        catalog
            .iter()
            .find(|item| item.name == target)
            .unwrap_or_else(|| panic!("test: missing integration '{target}'"))
    }

    #[test]
    fn catalog_defines_at_least_fifty_unique_non_empty_entries() {
        let catalog = all_integrations();
        assert!(
            catalog.len() >= 50,
            "catalog should expose 50+ integrations, found {}",
            catalog.len()
        );

        let mut names = HashSet::with_capacity(catalog.len());
        let cfg = Config::default();
        for item in &catalog {
            assert!(!item.name.is_empty(), "integration name must not be empty");
            assert!(
                !item.description.is_empty(),
                "integration '{}' must carry a description",
                item.name
            );
            assert!(names.insert(item.name), "duplicate catalog entry '{}'", item.name);
            let _ = (item.status_fn)(&cfg);
        }
    }

    #[test]
    fn every_category_is_populated_with_expected_depth() {
        let catalog = all_integrations();
        for category in IntegrationCategory::all() {
            let total = catalog.iter().filter(|item| item.category == *category).count();
            assert!(total > 0, "category {category:?} must contain at least one entry");
        }

        let chat_total = catalog
            .iter()
            .filter(|item| item.category == IntegrationCategory::Chat)
            .count();
        let model_total = catalog
            .iter()
            .filter(|item| item.category == IntegrationCategory::AiModel)
            .count();
        assert!(chat_total >= 5, "expected >= 5 chat entries, got {chat_total}");
        assert!(model_total >= 5, "expected >= 5 model entries, got {model_total}");
    }

    #[test]
    fn channel_entries_reflect_presence_of_channel_configuration() {
        let catalog = all_integrations();
        let default_cfg = Config::default();

        for absent_channel in ["Telegram", "iMessage", "WhatsApp", "Email"] {
            assert_eq!(
                (lookup_entry(&catalog, absent_channel).status_fn)(&default_cfg),
                IntegrationStatus::Unconfigured,
                "{absent_channel} should be unconfigured by default"
            );
        }

        let mut configured_cfg = Config::default();
        configured_cfg.channels_config.telegram = Some(TelegramConfig {
            bot_token: "100:TOKEN".to_owned(),
            allowed_users: vec!["prx_user".to_owned()],
            stream_mode: StreamMode::default(),
            draft_update_interval_ms: 1000,
            interrupt_on_new_message: false,
            mention_only: false,
            group_reply_mode: None,
        });
        configured_cfg.channels_config.imessage = Some(IMessageConfig {
            allowed_contacts: vec!["*".to_owned()],
            mention_only: false,
        });

        let tg = lookup_entry(&catalog, "Telegram");
        assert_eq!((tg.status_fn)(&configured_cfg), IntegrationStatus::Configured);
        let tg_avail = tg.availability(&configured_cfg);
        assert_eq!(tg_avail.level, CapabilityAvailabilityLevel::Configured);
        assert!(tg_avail.reason.contains("runtime readiness has not been probed"));

        let im = lookup_entry(&catalog, "iMessage");
        assert_eq!((im.status_fn)(&configured_cfg), IntegrationStatus::Configured);
    }

    #[test]
    fn builtin_tools_and_planned_entries_report_distinct_availability() {
        let cfg = Config::default();
        let catalog = all_integrations();

        for ready_tool in ["Shell", "File System"] {
            let item = lookup_entry(&catalog, ready_tool);
            assert_eq!((item.status_fn)(&cfg), IntegrationStatus::Ready);
            assert_eq!(item.availability(&cfg).level, CapabilityAvailabilityLevel::Ready);
        }

        for planned_name in ["Nostr", "Spotify", "Home Assistant"] {
            let item = lookup_entry(&catalog, planned_name);
            assert_eq!((item.status_fn)(&cfg), IntegrationStatus::Planned);
            let avail = item.availability(&cfg);
            assert_eq!(avail.level, CapabilityAvailabilityLevel::Declared);
            assert!(avail.reason.contains("no executable backend is registered"));
        }

        let mac_item = lookup_entry(&catalog, "macOS");
        let expected_mac = if cfg!(target_os = "macos") {
            IntegrationStatus::Ready
        } else {
            IntegrationStatus::Unconfigured
        };
        assert_eq!((mac_item.status_fn)(&cfg), expected_mac);
    }

    #[test]
    fn provider_aliases_activate_matching_ai_catalog_entries() {
        let catalog = all_integrations();
        let cases = [
            ("minimax-cn", "MiniMax"),
            ("glm-cn", "GLM"),
            ("moonshot-intl", "Moonshot"),
            ("qwen-intl", "Qwen"),
            ("zai-cn", "Z.AI"),
            ("baidu", "Qianfan"),
            ("lite-llm", "LiteLLM"),
            ("v-llm", "vLLM"),
            ("hf", "Hugging Face"),
        ];

        for (provider_alias, catalog_title) in cases {
            let cfg = Config {
                default_provider: Some(provider_alias.to_owned()),
                ..Config::default()
            };
            let entry = lookup_entry(&catalog, catalog_title);
            assert_eq!(
                (entry.status_fn)(&cfg),
                IntegrationStatus::Configured,
                "alias '{provider_alias}' should mark '{catalog_title}' configured"
            );
        }
    }
}
