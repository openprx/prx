import type { MessageKey } from "../i18n";

export type BiText = {
  readonly en: string;
  readonly zh: string;
};

export type CuratedOption = {
  readonly value: string;
  readonly label: BiText;
  readonly description: BiText;
  readonly recommended?: boolean;
};

export type NumberPreset = {
  readonly value: number;
  readonly label: BiText;
  readonly recommended?: boolean;
};

export type CuratedFieldMeta = {
  readonly label: BiText;
  readonly description: BiText;
  readonly unit?: string;
  readonly restartRequired?: boolean;
  readonly highRisk?: boolean;
  readonly kindOverride?: "single_select" | "multi_select" | "tag_list" | "secret";
  readonly dynamicSource?: "tools" | "providers";
  readonly allowCustom?: boolean;
  readonly options?: readonly CuratedOption[];
  readonly presets?: readonly NumberPreset[];
  readonly placeholder?: BiText;
};

export type CommonGroup = {
  readonly id: string;
  readonly title: BiText;
  readonly description: BiText;
  readonly fields: readonly string[];
  readonly dedicatedRoute?: string;
  readonly dedicatedPageKey?: MessageKey;
};

export type QuickShortcut = {
  readonly id: string;
  readonly prompt: BiText;
  readonly action: BiText;
  readonly route: string;
};

export const QUICK_SHORTCUTS: readonly QuickShortcut[] = [
  {
    id: "channels",
    prompt: {
      en: "Connect Telegram, Slack, Lark, or DingTalk?",
      zh: "想接入飞书 / 钉钉 / Telegram？",
    },
    action: { en: "External IM Channels", zh: "外部 IM 渠道" },
    route: "/channels",
  },
  {
    id: "agents",
    prompt: { en: "Create multiple specialized assistants?", zh: "想创建多个专属助手？" },
    action: { en: "Agents & Presets", zh: "智能体与预设" },
    route: "/agents",
  },
  {
    id: "providers",
    prompt: { en: "Configure model API keys & providers?", zh: "想配置模型 API Key？" },
    action: { en: "Providers & Models", zh: "供应商与模型" },
    route: "/providers",
  },
];

export const COMMON_GROUPS: readonly CommonGroup[] = [
  {
    id: "basics",
    title: { en: "Chat & Model Basics", zh: "基础对话与模型" },
    description: {
      en: "Choose the AI provider, default model, response style, and persona format used in everyday chats.",
      zh: "设置日常对话默认使用的模型提供商、模型名称、回答风格与人设加载方式。",
    },
    fields: ["default_provider", "default_model", "default_temperature", "identity.format"],
    dedicatedRoute: "/models",
    dedicatedPageKey: "nav.models",
  },
  {
    id: "safety",
    title: { en: "Autonomy & Security", zh: "自主执行与安全" },
    description: {
      en: "Decide how freely your assistant runs commands, sends cross-channel messages, and encrypts saved keys.",
      zh: "决定助手执行操作时是否需要人工确认、跨渠道消息策略以及本地密钥加密保护。",
    },
    fields: ["autonomy.level", "autonomy.scopes.default", "secrets.encrypt"],
  },
  {
    id: "memory",
    title: { en: "Long-Term Memory", zh: "长期记忆" },
    description: {
      en: "Control whether PRX remembers past conversations, recalls facts automatically, and how memories are stored.",
      zh: "控制助手是否自动记住历史对话、自动回忆上下文，以及底层记忆库与语义搜索方式。",
    },
    fields: [
      "memory.backend",
      "memory.auto_save",
      "memory.auto_hydrate",
      "memory.embedding_provider",
    ],
    dedicatedRoute: "/memory",
    dedicatedPageKey: "nav.memory",
  },
  {
    id: "search-media",
    title: { en: "Web Search & Media", zh: "联网搜索与多模态" },
    description: {
      en: "Configure web search engine, voice transcription, video frame reading, and image attachment limits.",
      zh: "配置联网搜索引擎、语音消息转写、视频画面理解以及图片附件加载规则。",
    },
    fields: [
      "web_search.provider",
      "web_search.brave_api_key",
      "web_search.max_results",
      "media.audio_provider",
      "media.video_provider",
      "multimodal.allow_remote_fetch",
      "multimodal.max_images",
    ],
  },
  {
    id: "network",
    title: { en: "Proxy & Public Access", zh: "网络代理与公网访问" },
    description: {
      en: "Set up an HTTP/SOCKS proxy for restricted networks or expose your local gateway via a secure tunnel.",
      zh: "在需要代理的网络环境中配置出站代理，或通过安全内网穿透暴露本地网关。",
    },
    fields: [
      "proxy.http_proxy",
      "proxy.https_proxy",
      "proxy.scope",
      "proxy.services",
      "proxy.no_proxy",
      "tunnel.provider",
    ],
  },
  {
    id: "runtime",
    title: { en: "Service & Runtime", zh: "服务与运行环境" },
    description: {
      en: "Adjust the local web console port, pairing login protection, and whether commands run natively or in Docker.",
      zh: "调整本地网关控制台端口、登录配对鉴权以及命令在宿主机或 Docker 中运行。",
    },
    fields: ["gateway.port", "gateway.require_pairing", "runtime.kind"],
    dedicatedRoute: "/runtime",
    dedicatedPageKey: "nav.runtime",
  },
  {
    id: "budget",
    title: { en: "Budget & Reliability", zh: "费用预算与稳定性" },
    description: {
      en: "Set optional daily/monthly USD spend alerts and backup providers so chats stay smooth even during outages.",
      zh: "设置可选的每日/每月消费预警，并配置备用提供商确保主模型故障或限流时自动切换。",
    },
    fields: [
      "cost.daily_limit_usd",
      "cost.monthly_limit_usd",
      "cost.warn_at_percent",
      "reliability.provider_retries",
      "reliability.provider_stall_secs",
      "reliability.fallback_providers",
    ],
    dedicatedRoute: "/cost",
    dedicatedPageKey: "nav.cost",
  },
];

export type SectionMeta = {
  readonly title: BiText;
  readonly description: BiText;
  readonly dedicatedRoute?: string;
  readonly dedicatedPageKey?: MessageKey;
  readonly emptyNote?: BiText;
};

export type CategoryId =
  | "core"
  | "agent"
  | "network"
  | "memory"
  | "security"
  | "reliability"
  | "tools"
  | "protocols";

export type ConfigCategory = {
  readonly id: CategoryId;
  readonly titleKey: MessageKey;
  readonly sections: readonly string[];
};

export function pickText(text: BiText, lang: string): string {
  return lang === "zh-CN" || lang === "zh-TW" ? text.zh : text.en;
}

export const CONFIG_CATEGORIES: readonly ConfigCategory[] = [
  {
    id: "core",
    titleKey: "config.cat.core" as MessageKey,
    sections: [
      "default_provider",
      "default_model",
      "default_temperature",
      "api_url",
      "api_key",
      "chat",
      "identity",
    ],
  },
  {
    id: "agent",
    titleKey: "config.cat.agent" as MessageKey,
    sections: [
      "agent",
      "autonomy",
      "sessions_spawn",
      "tool_tiering",
      "smart_group",
      "task_routing",
      "agents",
    ],
  },
  {
    id: "network",
    titleKey: "config.cat.network" as MessageKey,
    sections: ["gateway", "proxy", "tunnel", "http_request", "webhook"],
  },
  {
    id: "memory",
    titleKey: "config.cat.memory" as MessageKey,
    sections: ["memory", "storage"],
  },
  {
    id: "security",
    titleKey: "config.cat.security" as MessageKey,
    sections: [
      "runtime",
      "security",
      "secrets",
      "compliance",
      "auth",
      "user_policies",
      "identity_bindings",
    ],
  },
  {
    id: "reliability",
    titleKey: "config.cat.reliability" as MessageKey,
    sections: [
      "reliability",
      "cost",
      "router",
      "query_classification",
      "providers",
      "model_routes",
      "embedding_routes",
      "model_settings",
    ],
  },
  {
    id: "tools",
    titleKey: "config.cat.tools" as MessageKey,
    sections: [
      "web_search",
      "browser",
      "media",
      "multimodal",
      "skills",
      "skills_lifecycle",
      "skill_rag",
      "composio",
    ],
  },
  {
    id: "protocols",
    titleKey: "config.cat.protocols" as MessageKey,
    sections: [
      "observability",
      "mcp",
      "mcp_server",
      "a2a",
      "nodes",
      "heartbeat",
      "scheduler",
      "cron",
      "xin",
      "plugins",
      "decision_engine",
      "self_system",
      "channels_config",
    ],
  },
];

export const SECTION_CATEGORY_MAP: Record<string, CategoryId> = Object.fromEntries(
  CONFIG_CATEGORIES.flatMap((cat) => cat.sections.map((sec) => [sec, cat.id])),
) as Record<string, CategoryId>;

export const SECTION_META: Record<string, SectionMeta> = {
  default_provider: {
    title: { en: "Default Provider", zh: "默认模型提供商" },
    description: {
      en: "Primary LLM provider used when an agent or route does not specify its own provider.",
      zh: "当代理或路由未单独指定提供商时使用的默认大模型提供商。",
    },
    dedicatedRoute: "/providers",
    dedicatedPageKey: "nav.providers",
  },
  default_model: {
    title: { en: "Default Model", zh: "默认模型" },
    description: {
      en: "Default model identifier routed through the default provider for new chats and tasks.",
      zh: "新建对话与任务时通过默认提供商调用的默认模型标识。",
    },
    dedicatedRoute: "/models",
    dedicatedPageKey: "nav.models",
  },
  default_temperature: {
    title: { en: "Default Temperature", zh: "默认采样温度" },
    description: {
      en: "Baseline sampling randomness (0.0 = deterministic, 2.0 = highly creative).",
      zh: "模型输出的基础采样温度（0.0 更稳定精确，2.0 更具发散性）。",
    },
  },
  api_url: {
    title: { en: "API Base URL Override", zh: "API 基础地址覆盖" },
    description: {
      en: "Optional custom base URL for OpenAI-compatible gateways or self-hosted endpoints.",
      zh: "可选自定义接口地址，用于 OpenAI 兼容网关或自建模型服务。",
    },
    dedicatedRoute: "/providers",
    dedicatedPageKey: "nav.providers",
  },
  api_key: {
    title: { en: "Default API Key", zh: "默认 API 密钥" },
    description: {
      en: "Fallback API key for the default provider when no per-provider auth profile is stored.",
      zh: "默认提供商的后备 API 密钥（优先使用各提供商独立保存的凭据）。",
    },
    dedicatedRoute: "/providers",
    dedicatedPageKey: "nav.providers",
  },
  chat: {
    title: { en: "Chat & Daemon Link", zh: "对话与守护进程" },
    description: {
      en: "Controls interactive chat concurrency and CLI-to-daemon remote attachment.",
      zh: "控制交互式对话并发轮次以及 CLI 与守护进程的连接参数。",
    },
  },
  identity: {
    title: { en: "Agent Identity Format", zh: "身份与人设格式" },
    description: {
      en: "Selects how workspace persona files (OpenClaw markdown or AIEOS JSON) are loaded.",
      zh: "配置工作区人设与身份文件的加载规范（OpenClaw Markdown 或 AIEOS JSON）。",
    },
  },
  agent: {
    title: { en: "Agent Execution Loop", zh: "主代理执行参数" },
    description: {
      en: "Context compaction, tool concurrency, prompt identity sharing, and approval wait limits.",
      zh: "控制上下文压缩策略、只读工具并发窗口、提示词身份共享与审批等待上限。",
    },
    dedicatedRoute: "/agents",
    dedicatedPageKey: "nav.agents",
  },
  autonomy: {
    title: { en: "Autonomy & Scopes", zh: "自主级别与外发范围" },
    description: {
      en: "Defines the default autonomy level, cross-channel send scopes, and optional command/path bounds.",
      zh: "定义代理默认自主权限、跨渠道消息外发规则及可选路径/花费边界。",
    },
  },
  sessions_spawn: {
    title: { en: "Sub-Session Spawning", zh: "子会话与工作进程" },
    description: {
      en: "Controls whether spawned child agents run in-process or as isolated worker processes.",
      zh: "控制派生子代理以轻量任务还是独立隔离进程模式运行，以及记忆隔离策略。",
    },
  },
  tool_tiering: {
    title: { en: "Tool Tiering & Exposure", zh: "工具分层与发布策略" },
    description: {
      en: "Controls which tools are always published, excluded globally, hidden on IM channels, or deferred.",
      zh: "配置常驻发布、全局排除、IM 渠道隐藏以及上下文不足时延迟加载的工具集合。",
    },
  },
  smart_group: {
    title: { en: "Smart Group Classifier", zh: "群聊智能响应分类器" },
    description: {
      en: "Lightweight model settings for deciding when the bot should reply in multi-user group chats.",
      zh: "用于多人消息群聊中判断助手是否应当插话回复的轻量分类器配置。",
    },
  },
  task_routing: {
    title: { en: "Task Intent Routing", zh: "任务意图路由" },
    description: {
      en: "Routes incoming requests between direct handling, subagent delegation, and streaming flows.",
      zh: "根据规则将请求分发至主会话直答、子代理委派或长任务流式执行。",
    },
    dedicatedRoute: "/routing",
    dedicatedPageKey: "nav.routing",
  },
  agents: {
    title: { en: "Named Agents Roster", zh: "命名代理配置表" },
    description: {
      en: "Map of named specialist agents with dedicated providers, prompts, tools, and schedules.",
      zh: "以名称索引的专属代理定义表，每个代理可独立配置模型、提示词与工具。",
    },
    dedicatedRoute: "/agents",
    dedicatedPageKey: "nav.agents",
  },
  gateway: {
    title: { en: "HTTP Gateway & Auth", zh: "HTTP 网关与访问控制" },
    description: {
      en: "Bind host/port, device pairing, rate limits, idempotency cache, and targeted agent routing.",
      zh: "网关监听地址与端口、设备配对认证、接口限流、幂等缓存与定向代理路由。",
    },
  },
  proxy: {
    title: { en: "Outbound Proxy", zh: "出站网络代理" },
    description: {
      en: "HTTP/HTTPS/SOCKS proxy URLs, bypass rules, and granular per-service proxy scope.",
      zh: "配置 HTTP/HTTPS/SOCKS 出站代理、直连白名单以及按服务模块粒度的代理作用域。",
    },
  },
  tunnel: {
    title: { en: "Public Tunnel", zh: "公网内网穿透隧道" },
    description: {
      en: "Expose the local gateway securely via Cloudflare Tunnel, Tailscale, ngrok, or a custom command.",
      zh: "通过 Cloudflare Tunnel、Tailscale、ngrok 或自定义命令安全暴露本地网关。",
    },
  },
  http_request: {
    title: { en: "HTTP Request Tool", zh: "HTTP 请求工具" },
    description: {
      en: "Response body size cap and timeout limits for the built-in outbound HTTP fetch tool.",
      zh: "内置 HTTP 请求工具的最大响应体积与超时限制。",
    },
  },
  webhook: {
    title: { en: "Webhook Receiver & Sylvode", zh: "Webhook 接收与 Sylvode 连接" },
    description: {
      en: "Standalone event receiver bind address, verification tokens, and Sylvode SSE connector.",
      zh: "独立 Webhook 接收监听地址、签名校验令牌以及原生 Sylvode 事件流连接器。",
    },
    dedicatedRoute: "/hooks",
    dedicatedPageKey: "nav.hooks",
  },
  memory: {
    title: { en: "Memory & Embeddings", zh: "记忆引擎与向量检索" },
    description: {
      en: "Storage backend, embedding provider, hybrid keyword/vector weights, and retention hygiene.",
      zh: "持久化记忆后端、向量嵌入提供商、混合检索权重与对话保留清理策略。",
    },
    dedicatedRoute: "/memory",
    dedicatedPageKey: "nav.memory",
  },
  storage: {
    title: { en: "External Storage Backend", zh: "外部存储后端" },
    description: {
      en: "Connection pool, schema, and URL settings when backing memory with SQLite or PostgreSQL.",
      zh: "使用 SQLite 或 PostgreSQL 存储记忆时的连接地址、连接池与表结构配置。",
    },
    dedicatedRoute: "/memory",
    dedicatedPageKey: "nav.memory",
  },
  runtime: {
    title: { en: "Execution Runtime & Docker", zh: "执行运行时与 Docker 沙箱" },
    description: {
      en: "Choose native host execution or Docker container isolation, working directory, and timeouts.",
      zh: "选择宿主机原生执行或 Docker 容器隔离，以及工作目录、资源限额与挂起检测。",
    },
    dedicatedRoute: "/runtime",
    dedicatedPageKey: "nav.runtime",
  },
  security: {
    title: { en: "Security Audit & Hooks", zh: "安全审计与工作区钩子" },
    description: {
      en: "Audit log rotation settings and workspace hook execution policy.",
      zh: "安全审计日志路径、容量上限以及是否加载工作区自定义钩子。",
    },
  },
  secrets: {
    title: { en: "Secrets Encryption", zh: "密钥静态加密" },
    description: {
      en: "Controls at-rest encryption for API keys and tokens stored in configuration files.",
      zh: "控制配置文件中 API 密钥与访问令牌的静态加密保护开关。",
    },
  },
  compliance: {
    title: { en: "Compliance & AI Disclosure", zh: "合规与 AI 交互披露" },
    description: {
      en: "EU AI Act risk classification, conformity declaration metadata, and user interaction notice.",
      zh: "EU AI Act 风险分类、合规声明元数据以及面向终端用户的 AI 交互告知。",
    },
  },
  auth: {
    title: { en: "OAuth & Auth Store", zh: "OAuth 认证存储" },
    description: {
      en: "OAuth credentials are managed interactively via `prx auth login` and stored encrypted.",
      zh: "OAuth 凭据通过 `prx auth login` 交互式获取并存入加密凭据库，此处无静态配置项。",
    },
    emptyNote: {
      en: "The [auth] section has no static keys. Run `prx auth login` or manage provider credentials from the Providers page.",
      zh: "[auth] 段落不包含静态键值。请通过 `prx auth login` 命令或在「提供商」页面管理 OAuth 与凭据。",
    },
    dedicatedRoute: "/providers",
    dedicatedPageKey: "nav.providers",
  },
  user_policies: {
    title: { en: "User Access Policies", zh: "用户策略表" },
    description: {
      en: "Per-user capability and autonomy policy rules across channels and sessions.",
      zh: "按用户维度配置的跨渠道与会话能力策略规则列表。",
    },
  },
  identity_bindings: {
    title: { en: "Identity Bindings", zh: "多渠道身份绑定" },
    description: {
      en: "Links external channel accounts (Telegram, Slack, Discord, etc.) to unified PRX user identities.",
      zh: "将不同 IM 渠道账号映射绑定至统一的 PRX 用户身份标识。",
    },
  },
  reliability: {
    title: { en: "Reliability & Circuit Breaker", zh: "可靠性、重试与熔断" },
    description: {
      en: "Provider fallback chains, retries, stall detection timeouts, and automatic circuit breakers.",
      zh: "故障转移提供商链、请求重试退避、首字节卡顿超时检测及自动熔断保护。",
    },
  },
  cost: {
    title: { en: "Cost Budgets & Pricing", zh: "费用预算与单价表" },
    description: {
      en: "Optional daily/monthly USD spending alerts, overrides, and custom per-model token pricing.",
      zh: "可选的每日/每月美元预算告警阈值、超限策略以及自定义模型 token 价格表。",
    },
    dedicatedRoute: "/cost",
    dedicatedPageKey: "nav.cost",
  },
  router: {
    title: { en: "Adaptive Model Router", zh: "自适应模型路由器" },
    description: {
      en: "KNN & multi-objective weighting parameters (alpha/beta/gamma/delta/epsilon) for automatic model selection.",
      zh: "基于历史表现与多目标权重（延迟/质量/成本）自动选择最优模型的路由器参数。",
    },
    dedicatedRoute: "/routing",
    dedicatedPageKey: "nav.routing",
  },
  query_classification: {
    title: { en: "Query Classification Rules", zh: "查询分类规则" },
    description: {
      en: "Pattern and heuristic rules that classify incoming prompts to route them to specialized models.",
      zh: "根据关键词或模式将用户请求分类并引导至特定模型或路由的规则列表。",
    },
    dedicatedRoute: "/routing",
    dedicatedPageKey: "nav.routing",
  },
  providers: {
    title: { en: "Provider Overrides & Dialects", zh: "提供商高级覆盖" },
    description: {
      en: "App identification headers, Ollama context size, custom endpoint headers, and tool dialects.",
      zh: "应用识别请求头、Ollama 上下文长度、自定义端点请求头与工具调用方言覆盖。",
    },
    dedicatedRoute: "/providers",
    dedicatedPageKey: "nav.providers",
  },
  model_routes: {
    title: { en: "Model Routes", zh: "模型路由映射" },
    description: {
      en: "Maps logical model hints or aliases to concrete provider + model pairs.",
      zh: "将逻辑模型别名或路由提示映射到具体的提供商与目标模型。",
    },
    dedicatedRoute: "/routing",
    dedicatedPageKey: "nav.routing",
  },
  embedding_routes: {
    title: { en: "Embedding Routes", zh: "向量嵌入路由" },
    description: {
      en: "Routes embedding requests by hint or workload to specific embedding providers and dimensions.",
      zh: "按提示词或场景将文本向量化请求路由至指定的嵌入提供商与维度配置。",
    },
    dedicatedRoute: "/routing",
    dedicatedPageKey: "nav.routing",
  },
  model_settings: {
    title: { en: "Per-Model Settings", zh: "单模型参数覆盖" },
    description: {
      en: "Per-model overrides such as reasoning effort, max output tokens, and temperature.",
      zh: "按 `provider/model` 维度单独配置推理强度、输出上限与温度等参数。",
    },
    dedicatedRoute: "/models",
    dedicatedPageKey: "nav.models",
  },
  web_search: {
    title: { en: "Web Search & Fetch", zh: "联网搜索与抓取" },
    description: {
      en: "Search engine selection (DuckDuckGo or Brave), result count, fetch character cap, and timeout.",
      zh: "配置联网搜索引擎（DuckDuckGo 免密钥或 Brave API）、返回条数与网页抓取字符上限。",
    },
  },
  browser: {
    title: { en: "Browser & Computer Use", zh: "浏览器自动化与桌面控制" },
    description: {
      en: "Permitted automation domains and optional computer-use API key settings.",
      zh: "浏览器自动化允许访问的域名范围及桌面操控服务凭据配置。",
    },
  },
  media: {
    title: { en: "Audio & Video Processing", zh: "音视频理解与转写" },
    description: {
      en: "Configure Whisper audio transcription and ffmpeg video keyframe extraction limits.",
      zh: "配置语音转写引擎（Ollama Whisper / 外部 CLI）与视频关键帧抽取参数。",
    },
  },
  multimodal: {
    title: { en: "Multimodal Images", zh: "多模态图像设置" },
    description: {
      en: "Controls remote image fetching, maximum image count per turn, and image size limits.",
      zh: "控制是否允许拉取远程图片链接、单轮最大图片数及单张图片体积上限。",
    },
  },
  skills: {
    title: { en: "Skills & Sync Repositories", zh: "技能目录与同步仓库" },
    description: {
      en: "External skill directories, GitHub token, and Git repositories synced by `prx skills sync`.",
      zh: "外部技能加载目录、GitHub 同步令牌以及 `prx skills sync` 拉取的 Git 仓库列表。",
    },
    dedicatedRoute: "/skills",
    dedicatedPageKey: "nav.skills",
  },
  skills_lifecycle: {
    title: { en: "Skills Auto-Evolution Lifecycle", zh: "技能生命周期与自进化" },
    description: {
      en: "Controls automated skill drafting, shadow evaluation, holdout validation, and promotion limits.",
      zh: "配置技能自动起草、影子评估、留出集校验与自动晋升的运行模式及安全阈值。",
    },
    dedicatedRoute: "/skills",
    dedicatedPageKey: "nav.skills",
  },
  skill_rag: {
    title: { en: "Skill Retrieval", zh: "技能检索" },
    description: {
      en: "Reserved section — PRX publishes the full skill catalog directly in the prompt.",
      zh: "保留段落 —— PRX 当前在提示词中完整发布技能目录，无需额外配置项。",
    },
    emptyNote: {
      en: "The [skill_rag] section currently has no configurable keys because PRX publishes the full skill catalog directly.",
      zh: "[skill_rag] 段落当前无配置项，PRX 会直接将完整技能目录提供给代理使用。",
    },
    dedicatedRoute: "/skills",
    dedicatedPageKey: "nav.skills",
  },
  composio: {
    title: { en: "Composio Integrations", zh: "Composio 第三方工具平台" },
    description: {
      en: "API key and entity ID for connecting managed SaaS tools via Composio.",
      zh: "用于接入 Composio 托管 SaaS 工具生态的 API 密钥与实体标识。",
    },
  },
  observability: {
    title: { en: "Observability & Telemetry", zh: "可观测性与指标导出" },
    description: {
      en: "Tracing and metrics backend selection (Logs, Prometheus, or OpenTelemetry OTLP).",
      zh: "选择运行指标与链路追踪后端（结构化日志、Prometheus 或 OpenTelemetry OTLP）。",
    },
  },
  mcp: {
    title: { en: "MCP Client Servers", zh: "MCP 客户端服务器" },
    description: {
      en: "External MCP tool servers PRX connects to and policy for workspace `.mcp.json` files.",
      zh: "管理 PRX 作为客户端连接的外部 MCP 工具服务以及工作区 `.mcp.json` 加载策略。",
    },
    dedicatedRoute: "/mcp",
    dedicatedPageKey: "nav.mcp",
  },
  mcp_server: {
    title: { en: "Built-in MCP Server", zh: "内置 MCP 服务端" },
    description: {
      en: "Expose PRX memory and session tools to external MCP clients with JWT/CORS/rate-limit controls.",
      zh: "将 PRX 记忆与会话工具通过 MCP 协议对外暴露，支持 JWT 认证、CORS 与限流。",
    },
    dedicatedRoute: "/mcp",
    dedicatedPageKey: "nav.mcp",
  },
  a2a: {
    title: { en: "Agent-to-Agent (A2A) Protocol", zh: "A2A 代理互联协议" },
    description: {
      en: "Cross-instance agent discovery, SPIFFE identity trust domains, card signing, and peer routing.",
      zh: "跨实例代理发现、SPIFFE 信任域校验、身份卡签名与对等代理通信配置。",
    },
  },
  nodes: {
    title: { en: "Remote Execution Nodes", zh: "远程执行节点" },
    description: {
      en: "Remote worker node registry and built-in node server sandbox, TLS, and command rules.",
      zh: "远程计算节点列表与内置节点服务端的监听地址、TLS 证书与命令执行限制。",
    },
  },
  heartbeat: {
    title: { en: "Periodic Heartbeat", zh: "周期心跳巡检" },
    description: {
      en: "Proactive periodic check-in interval, active hours window, and heartbeat prompt.",
      zh: "主动周期巡检的间隔分钟数、活跃时段窗口与默认巡检提示词。",
    },
    dedicatedRoute: "/schedules",
    dedicatedPageKey: "nav.schedules",
  },
  scheduler: {
    title: { en: "Task Scheduler Engine", zh: "任务调度器" },
    description: {
      en: "Concurrency cap and lease duration for background scheduled task workers.",
      zh: "后台调度任务的并发上限与任务认领租约超时时间。",
    },
    dedicatedRoute: "/schedules",
    dedicatedPageKey: "nav.schedules",
  },
  cron: {
    title: { en: "Cron History Retention", zh: "定时任务历史" },
    description: {
      en: "Controls how many recent execution runs are retained per cron job.",
      zh: "控制每个 Cron 定时任务保留的历史执行记录条数。",
    },
    dedicatedRoute: "/schedules",
    dedicatedPageKey: "nav.schedules",
  },
  xin: {
    title: { en: "Xin Goal Engine", zh: "Xin 目标自主引擎" },
    description: {
      en: "In-process scheduler loop, tick interval, stale step timeout, and retry backoff for Xin goals.",
      zh: "Xin 长期目标引擎的进程内调度开关、轮询间隔、超时判定与步骤重试退避。",
    },
    dedicatedRoute: "/xin",
    dedicatedPageKey: "nav.xin",
  },
  plugins: {
    title: { en: "WASM & Native Plugins", zh: "插件运行时" },
    description: {
      en: "Master switch for loading and executing external PRX plugins.",
      zh: "控制是否启用外部 PRX 插件加载与执行的总开关。",
    },
    dedicatedRoute: "/plugins",
    dedicatedPageKey: "nav.plugins",
  },
  decision_engine: {
    title: { en: "Advisory Decision Engine", zh: "辅助决策引擎" },
    description: {
      en: "Optional fast System-1 advisory evaluator for pre-action selection and post-action auditing.",
      zh: "可选的轻量级快思考辅助决策引擎，用于动作前候选评估与动作后质量审计。",
    },
    dedicatedRoute: "/decision-engine",
    dedicatedPageKey: "nav.decision-engine",
  },
  self_system: {
    title: { en: "Self-Evolution & Fitness", zh: "自省与适应度评估" },
    description: {
      en: "Automated fitness scoring schedules, evaluation budgets, and evolution cycle parameters.",
      zh: "自动化适应度打分调度、评估费用/Token 预算与自演化周期设置。",
    },
  },
  channels_config: {
    title: { en: "External IM Channels", zh: "外部 IM 通讯渠道" },
    description: {
      en: "Full configuration for CLI and 17+ IM platforms (Telegram, Slack, Discord, Lark, DingTalk, etc.).",
      zh: "命令行及 17+ 外部 IM 平台（Telegram、Slack、Discord、飞书、钉钉等）的完整参数；推荐使用专属渠道中心可视化管理。",
    },
    dedicatedRoute: "/channels",
    dedicatedPageKey: "nav.channels",
  },
};

export { FIELD_META } from "./configFieldMetadata";
