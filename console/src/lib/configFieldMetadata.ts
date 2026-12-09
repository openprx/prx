import { EXTRA_FIELD_META, TOOL_PICKER_META } from "./configFieldMetadataExtra";
import type { CuratedFieldMeta } from "./configMetadata";

export const FIELD_META: Record<string, CuratedFieldMeta> = {
  // === CORE & DEFAULTS ===
  default_provider: {
    label: { en: "Default Provider", zh: "默认提供商" },
    description: {
      en: "Provider ID used when no explicit provider is requested (leave empty to follow release catalog default).",
      zh: "未显式指定提供商时使用的默认提供商 ID（留空则沿用系统默认目录）。",
    },
    kindOverride: "single_select",
    dynamicSource: "providers",
    allowCustom: true,
    placeholder: {
      en: "e.g. openrouter, anthropic, ollama",
      zh: "如 openrouter、anthropic、ollama",
    },
  },
  default_model: {
    label: { en: "Default Model", zh: "默认模型" },
    description: {
      en: "Model ID sent to the default provider (e.g. anthropic/claude-sonnet-4-6 or gpt-5.2).",
      zh: "向默认提供商请求的模型 ID（例如 anthropic/claude-sonnet-4-6）。",
    },
    placeholder: { en: "e.g. anthropic/claude-sonnet-4-6", zh: "如 anthropic/claude-sonnet-4-6" },
  },
  default_temperature: {
    label: { en: "Response Style (Temperature)", zh: "回复风格（温度）" },
    description: {
      en: "Lower values give steady, factual answers for coding; higher values make writing more creative (0.0–2.0).",
      zh: "数值越低回答越严谨稳定（适合写代码、查资料），数值越高越具想象力（0.0–2.0）。",
    },
    presets: [
      { value: 0.2, label: { en: "Precise 0.2", zh: "严谨精确 0.2" } },
      { value: 0.7, label: { en: "Balanced 0.7", zh: "日常均衡 0.7" }, recommended: true },
      { value: 1.2, label: { en: "Creative 1.2", zh: "创意发散 1.2" } },
    ],
  },
  api_url: {
    label: { en: "Custom API Base URL", zh: "自定义 API 地址" },
    description: {
      en: "Overrides the base URL for the default provider (useful for remote Ollama or enterprise proxies).",
      zh: "覆盖默认提供商的 API 基础地址（适用于远程 Ollama 或企业内部模型网关）。",
    },
    placeholder: { en: "https://api.example.com/v1", zh: "https://api.example.com/v1" },
  },
  api_key: {
    label: { en: "Default Provider API Key", zh: "默认提供商 API 密钥" },
    description: {
      en: "Fallback API key when no encrypted provider profile exists. Stored securely; leave blank to keep unchanged.",
      zh: "当未单独配置提供商凭据时使用的默认 API 密钥。安全存储，留空则保持不变。",
    },
    kindOverride: "secret",
  },
  "chat.max_concurrent_visible_turns": {
    label: { en: "Max Concurrent Visible Turns", zh: "最大并发可见轮次" },
    description: {
      en: "Maximum number of foreground interactive chat turns allowed to stream simultaneously.",
      zh: "允许同时在前台流式输出的最大交互式对话轮次数量。",
    },
  },
  "chat.daemon.url": {
    label: { en: "Remote Daemon URL", zh: "守护进程连接地址" },
    description: {
      en: "Gateway URL used by `prx chat` to attach to a running daemon instead of starting a local turn.",
      zh: "`prx chat` 连接运行中守护进程的网关地址（留空则本地直连运行）。",
    },
    placeholder: { en: "http://127.0.0.1:16830", zh: "http://127.0.0.1:16830" },
  },
  "chat.daemon.token": {
    label: { en: "Daemon Bearer Token", zh: "守护进程访问令牌" },
    description: {
      en: "Authentication token used when attaching CLI chat sessions to the remote daemon.",
      zh: "CLI 对话连接守护进程时使用的鉴权令牌。",
    },
    kindOverride: "secret",
  },
  "identity.format": {
    label: { en: "Identity Spec Format", zh: "身份规范格式" },
    description: {
      en: "Determines how PRX loads persona, traits, and workspace identity definitions.",
      zh: "决定 PRX 如何读取并注入代理的人设、性格与身份定义文件。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "openclaw",
        label: { en: "OpenClaw Markdown", zh: "OpenClaw Markdown 文件" },
        description: {
          en: "Load workspace markdown persona files (SOUL.md, IDENTITY.md, USER.md). Recommended default.",
          zh: "加载工作区 Markdown 人设文件（SOUL.md / IDENTITY.md / USER.md），推荐默认方式。",
        },
        recommended: true,
      },
      {
        value: "aieos",
        label: { en: "AIEOS JSON", zh: "AIEOS JSON 规范" },
        description: {
          en: "Load structured AIEOS JSON identity schema from a file path or inline JSON.",
          zh: "从本地路径或内联 JSON 加载结构化的 AIEOS 身份标准规范。",
        },
      },
    ],
  },
  "identity.aieos_path": {
    label: { en: "AIEOS File Path", zh: "AIEOS 文件路径" },
    description: {
      en: "Path to an AIEOS JSON file when identity.format is set to aieos.",
      zh: "当身份格式设为 aieos 时加载的本地 JSON 文件路径。",
    },
  },
  "identity.aieos_inline": {
    label: { en: "AIEOS Inline JSON", zh: "AIEOS 内联 JSON" },
    description: {
      en: "Inline AIEOS JSON payload used when no external AIEOS file path is provided.",
      zh: "未指定外部文件时直接内联嵌入的 AIEOS JSON 内容。",
    },
  },

  // === AGENT & AUTONOMY ===
  "autonomy.level": {
    label: { en: "Default Autonomy Level", zh: "默认自主权限级别" },
    description: {
      en: "Controls whether the agent executes tools autonomously, asks for approval, or stays read-only. PRX defaults to full.",
      zh: "决定代理是直接执行工具、遇到高风险动作请求审批，还是仅允许只读操作（PRX 默认 full）。",
    },
    highRisk: true,
    kindOverride: "single_select",
    options: [
      {
        value: "full",
        label: { en: "Full Autonomy", zh: "完全自主执行" },
        description: {
          en: "Unrestricted execution by default across main agent, subagents, cron, and skills — no approval prompts.",
          zh: "默认直接完成任务不反复弹窗打扰，主代理、子任务与定时任务均可顺畅运行。",
        },
        recommended: true,
      },
      {
        value: "supervised",
        label: { en: "Supervised", zh: "受控审批模式" },
        description: {
          en: "Allows routine operations but pauses for operator approval before high-risk shell, write, or external actions.",
          zh: "常规操作可直接执行，涉及高风险命令、写入或外发动作前暂停并等待人工批准。",
        },
      },
      {
        value: "readonly",
        label: { en: "Read-Only", zh: "只读观察模式" },
        description: {
          en: "Restricts the agent to read-only inspection and search tools; mutating tools are disabled.",
          zh: "仅允许使用只读查询与检索工具，禁止一切文件修改、命令执行与外部变更。",
        },
      },
    ],
  },
  "autonomy.scopes.default": {
    label: { en: "Default Cross-Channel Scope", zh: "跨渠道默认外发策略" },
    description: {
      en: "Fallback decision when an agent tries to send messages to a different channel than the trigger channel.",
      zh: "当代理尝试向非当前来源渠道发送消息且未命中显式规则时的默认判定。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "allow",
        label: { en: "Allow by Default", zh: "默认允许" },
        description: {
          en: "Permit cross-channel outbound sends unless a matching rule explicitly denies them.",
          zh: "允许跨渠道主动发送消息，除非命中显式拒绝规则。",
        },
      },
      {
        value: "deny",
        label: { en: "Deny by Default", zh: "默认拒绝" },
        description: {
          en: "Block cross-channel sends unless explicitly permitted by a scope rule.",
          zh: "默认阻止跨渠道外发消息，仅放行规则列表显式允许的目标。",
        },
      },
    ],
  },
  "autonomy.workspace_only": {
    label: { en: "Restrict to Workspace", zh: "仅限工作区目录" },
    description: {
      en: "When enabled (under supervised/readonly), prevents file operations outside the configured workspace root.",
      zh: "开启后（在非 full 模式下）禁止读写当前工作区根目录之外的文件路径。",
    },
  },
  "autonomy.forbidden_paths": {
    label: { en: "Forbidden Paths", zh: "禁止访问路径" },
    description: {
      en: "Explicit path denylist enforced when autonomy level is below full.",
      zh: "低于 full 自主级别时生效的敏感路径黑名单。",
    },
    placeholder: { en: "e.g. /etc, ~/.ssh", zh: "如 /etc、~/.ssh" },
  },
  "autonomy.max_cost_per_day_cents": {
    label: { en: "Daily Autonomy Cost Cap", zh: "每日自主消费上限" },
    description: {
      en: "Optional daily spend ceiling in USD cents (leave empty for no limit).",
      zh: "可选每日花费上限（单位：美分；留空表示不限制）。",
    },
    unit: "cents",
  },
  "agent.compact_context": {
    label: { en: "Compact Context Mode", zh: "精简上下文模式" },
    description: {
      en: "Reduces prompt boilerplate and trims verbose tool metadata for smaller context windows.",
      zh: "精简系统提示词与冗余工具元数据，适合上下文窗口较小的模型。",
    },
  },
  "agent.approval_wait_secs": {
    label: { en: "Approval Wait Timeout", zh: "审批等待超时" },
    description: {
      en: "Maximum seconds a supervised turn waits for a human approval response before timing out.",
      zh: "受控模式下等待人工审批回复的最长秒数，超时自动中止该操作。",
    },
    unit: "s",
  },
  "agent.read_only_tool_concurrency_window": {
    label: { en: "Read-Only Tool Concurrency", zh: "只读工具并发数" },
    description: {
      en: "Maximum number of read-only tool calls executed in parallel within a single assistant turn.",
      zh: "单轮对话中允许同时并行执行的只读工具调用数量上限。",
    },
  },
  "agent.priority_scheduling_enabled": {
    label: { en: "Priority Tool Scheduling", zh: "工具优先级调度" },
    description: {
      en: "Prioritize interactive tools ahead of low_priority_tools when turn execution slots are busy.",
      zh: "执行队列繁忙时，优先调度常规交互工具而非低优先级后台工具。",
    },
  },
  "agent.low_priority_tools": TOOL_PICKER_META(
    { en: "Low-Priority Tools", zh: "低优先级工具" },
    {
      en: "Tools queued behind normal interactive tools when priority scheduling is enabled.",
      zh: "开启优先级调度时靠后排队的后台或耗时工具列表。",
    },
  ),
  "agent.compaction.mode": {
    label: { en: "Context Compaction Strategy", zh: "上下文压缩模式" },
    description: {
      en: "Chooses how long conversation histories are compacted when approaching the token budget.",
      zh: "选择对话历史接近上下文长度上限时的压缩处理策略。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "off",
        label: { en: "Standard (Off)", zh: "标准压缩（关闭切换）" },
        description: {
          en: "Use standard in-turn history summarization with the active model.",
          zh: "使用当前主模型执行常规上下文摘要压缩。",
        },
      },
      {
        value: "switch",
        label: { en: "Switch-Model Compaction", zh: "切换模型压缩" },
        description: {
          en: "Offload history compaction to a dedicated fast/cheap compaction model strategy.",
          zh: "启用模型切换压缩策略，降低长对话摘要压缩的耗时与成本。",
        },
      },
    ],
  },
  "agent.compaction.max_context_tokens": {
    label: { en: "Max Context Tokens", zh: "最大上下文 Token 数" },
    description: {
      en: "Context window ceiling used to trigger automatic conversation compaction.",
      zh: "触发自动对话上下文压缩的 Token 总量阈值。",
    },
    unit: "tokens",
  },
  "agent.compaction.keep_recent_messages": {
    label: { en: "Keep Recent Messages", zh: "保留最近消息条数" },
    description: {
      en: "Number of most recent verbatim messages preserved untouched during compaction.",
      zh: "执行上下文压缩时完整保留、不被折叠的最近消息条数。",
    },
  },
  "agent.compaction.reserve_tokens": {
    label: { en: "Reserved Output Tokens", zh: "预留输出 Token" },
    description: {
      en: "Headroom tokens reserved for the next model response and tool calls.",
      zh: "为下一轮模型生成与工具调用预留的上下文安全余量。",
    },
    unit: "tokens",
  },
  "agent.prompt.share_host_identity": {
    label: { en: "Share Host Identity in Prompt", zh: "提示词共享宿主机信息" },
    description: {
      en: "Includes OS, hostname, and workspace path hints in the system prompt for better local tooling.",
      zh: "在系统提示词中提供操作系统、主机名和工作目录信息，帮助代理更准确执行本地命令。",
    },
  },
  "sessions_spawn.default_mode": {
    label: { en: "Default Spawn Mode", zh: "默认子会话运行模式" },
    description: {
      en: "Determines how `sessions_spawn` launches child agents by default.",
      zh: "决定 `sessions_spawn` 默认以何种隔离级别启动派生子代理。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "task",
        label: { en: "In-Process Task", zh: "进程内轻量任务（task）" },
        description: {
          en: "Lightweight async child turn inside the current process — fastest startup and lowest overhead.",
          zh: "在当前进程内以异步任务启动，启动最快、资源开销最低。",
        },
      },
      {
        value: "process",
        label: { en: "Isolated Worker Process", zh: "独立隔离进程（process）" },
        description: {
          en: "Dedicated OS worker process with isolated working directory for heavy or risky parallel jobs.",
          zh: "以独立操作系统进程和专属工作目录运行，适合重型或需要隔离的并行任务。",
        },
      },
    ],
  },
  "sessions_spawn.process_memory_strategy": {
    label: { en: "Worker Process Memory Strategy", zh: "工作进程记忆策略" },
    description: {
      en: "Controls whether spawned worker processes share the parent memory database or use an isolated store.",
      zh: "控制独立子进程是共享主工作区记忆库，还是使用完全独立的私有记忆库。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "shared_fabric",
        label: { en: "Shared Fabric", zh: "共享记忆织网（shared_fabric）" },
        description: {
          en: "Worker reads and writes the shared workspace memory fabric so findings flow back immediately.",
          zh: "子进程读写主工作区共享记忆库，调研结果与上下文可立即互通。",
        },
      },
      {
        value: "isolated_private",
        label: { en: "Isolated Private", zh: "独立私有记忆（isolated_private）" },
        description: {
          en: "Each worker process gets its own private memory store to prevent cross-task pollution.",
          zh: "每个子进程使用独立私有存储，彻底避免多任务记忆互相干扰。",
        },
      },
    ],
  },
  "sessions_spawn.cleanup_on_complete": {
    label: { en: "Cleanup Worker on Complete", zh: "完成后自动清理工作区" },
    description: {
      en: "Automatically removes temporary worker directories once a spawned child process finishes.",
      zh: "子进程执行结束后自动回收临时工作目录。",
    },
  },
  "tool_tiering.always_include": TOOL_PICKER_META(
    { en: "Always Include Tools", zh: "始终直接发布的工具" },
    {
      en: "Tools always included directly in the model's tool definitions, even when defer_unlisted is active.",
      zh: "即使启用延迟加载，也始终直接注入模型工具定义列表的核心工具。",
    },
  ),
  "tool_tiering.always_exclude": TOOL_PICKER_META(
    { en: "Always Exclude Tools", zh: "全局排除的工具" },
    {
      en: "Tools never published to the model (takes precedence over always_include).",
      zh: "全局隐藏、永不向模型发布的工具（优先级高于始终发布列表）。",
    },
  ),
  "tool_tiering.channel_exclude": TOOL_PICKER_META(
    { en: "IM Channel Excluded Tools", zh: "IM 渠道隐藏工具" },
    {
      en: "Additional tools hidden only in external IM channel sessions (e.g. Telegram/Slack).",
      zh: "仅在外部 IM 渠道对话中额外隐藏的工具，不影响本地 CLI 或 Web 控制台。",
    },
  ),
  "tool_tiering.core_tools": TOOL_PICKER_META(
    { en: "Core Tier Tools", zh: "核心层工具" },
    {
      en: "Tools always included in the primary tier.",
      zh: "默认始终暴露在核心层的常用工具集合。",
    },
  ),
  "tool_tiering.extended_tools": TOOL_PICKER_META(
    { en: "Extended Tier Tools", zh: "扩展层工具" },
    {
      en: "Tools loaded on demand for complex turns.",
      zh: "仅在复杂任务轮次按需加载的扩展工具集合。",
    },
  ),
  "tool_tiering.disabled_tools": TOOL_PICKER_META(
    { en: "Disabled Tools", zh: "禁用工具" },
    {
      en: "Tools disabled from agent publication.",
      zh: "禁止暴露给代理的工具集合。",
    },
  ),
  "tool_tiering.defer_unlisted": {
    label: { en: "Defer Unlisted Tools", zh: "延迟加载非核心工具" },
    description: {
      en: "Auto (unset): defers only if tool schemas exceed 25% of context. On: hides unlisted tools behind capability_search. Off: always publishes all tools.",
      zh: "自动（未设）：仅当工具定义超过上下文 25% 时延迟加载；开启：仅暴露核心工具；关闭：始终全量发布。",
    },
  },
  "task_routing.default_intent": {
    label: { en: "Default Task Intent", zh: "默认任务意图" },
    description: {
      en: "Execution path used when a user message does not match any explicit task_routing rule.",
      zh: "用户消息未命中任何显式任务路由规则时的默认执行通道。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "simple",
        label: { en: "Simple (Direct)", zh: "直接处理（simple）" },
        description: {
          en: "Handle the request directly in the current main agent turn.",
          zh: "由当前主代理在本次对话轮次直接完成响应。",
        },
      },
      {
        value: "delegate",
        label: { en: "Delegate", zh: "委派子代理（delegate）" },
        description: {
          en: "Route the task to a matching specialist agent or spawned subagent.",
          zh: "自动委派给专职代理或派生子代理异步处理。",
        },
      },
      {
        value: "stream",
        label: { en: "Streaming Flow", zh: "流式长任务（stream）" },
        description: {
          en: "Execute as a streaming long-running workflow with incremental progress updates.",
          zh: "作为流式长运行流程执行并持续推送阶段进度。",
        },
      },
    ],
  },

  // === GATEWAY & NETWORK ===
  "gateway.host": {
    label: { en: "Gateway Bind Host", zh: "网关监听地址" },
    description: {
      en: "Network interface address for the HTTP/WebSocket gateway (127.0.0.1 for local-only, 0.0.0.0 for LAN/public).",
      zh: "网关绑定的网络接口地址（127.0.0.1 仅本机可访问，0.0.0.0 允许局域网/公网访问）。",
    },
    restartRequired: true,
    highRisk: true,
  },
  "gateway.port": {
    label: { en: "Gateway Port", zh: "网关监听端口" },
    description: {
      en: "TCP port served by the PRX gateway and Web Console (default 16830).",
      zh: "PRX 网关与 Web 控制台监听的 TCP 端口（默认 16830）。",
    },
    restartRequired: true,
  },
  "gateway.allow_public_bind": {
    label: { en: "Allow Public Bind", zh: "允许非回环地址监听" },
    description: {
      en: "Explicit safety acknowledgment required before binding the gateway to non-loopback interfaces.",
      zh: "允许网关绑定到非 127.0.0.1 公网/局域网接口前的显式安全确认开关。",
    },
    restartRequired: true,
    highRisk: true,
  },
  "gateway.require_pairing": {
    label: { en: "Require Pairing Auth", zh: "启用配对令牌鉴权" },
    description: {
      en: "Enforces bearer token / pairing authentication on gateway API and Console routes. Strongly recommended.",
      zh: "要求所有网关 API 与控制台请求携带有效配对令牌。强烈建议保持开启。",
    },
    highRisk: true,
  },
  "gateway.targeted_agents": {
    label: { en: "Targeted Agent Routing", zh: "启用定向代理路由" },
    description: {
      en: "Allows clients and channels to target specific named agents directly via gateway endpoints.",
      zh: "允许客户端与 IM 渠道直接向指定的命名代理发送消息。",
    },
  },
  "gateway.trust_forwarded_headers": {
    label: { en: "Trust X-Forwarded-* Headers", zh: "信任反向代理转发头" },
    description: {
      en: "Enable only when PRX runs behind a trusted reverse proxy (Nginx/Caddy/Cloudflare) for real client IP rate limiting.",
      zh: "仅在受信任反向代理（Nginx/Caddy/Cloudflare）后部署时开启，用于识别真实客户端 IP。",
    },
    highRisk: true,
  },
  "gateway.api_rate_limit_per_minute": {
    label: { en: "API Rate Limit", zh: "API 限流阈值" },
    description: {
      en: "Maximum unauthenticated API requests per minute per client IP.",
      zh: "单个客户端 IP 每分钟允许发起的最大 API 请求数。",
    },
    unit: "/min",
  },
  "gateway.webhook_rate_limit_per_minute": {
    label: { en: "Webhook Rate Limit", zh: "Webhook 限流阈值" },
    description: {
      en: "Maximum inbound webhook requests per minute per client IP.",
      zh: "单个客户端 IP 每分钟允许发起的最大 Webhook 回调请求数。",
    },
    unit: "/min",
  },
  "gateway.pair_rate_limit_per_minute": {
    label: { en: "Pairing Rate Limit", zh: "配对尝试限流" },
    description: {
      en: "Maximum pairing code verification attempts per minute to prevent brute-force guessing.",
      zh: "每分钟允许尝试配对码验证的最大次数，用于防止暴力破解。",
    },
    unit: "/min",
  },
  "gateway.idempotency_ttl_secs": {
    label: { en: "Idempotency Key TTL", zh: "幂等键缓存时长" },
    description: {
      en: "How long gateway deduplication caches Idempotency-Key responses.",
      zh: "网关缓存 Idempotency-Key 防止重复提交的有效时长。",
    },
    unit: "s",
  },
  "proxy.scope": {
    label: { en: "Proxy Scope", zh: "代理生效范围" },
    description: {
      en: "Determines which outbound network traffic routes through the configured proxy URLs.",
      zh: "决定哪些出站网络流量经过下方配置的代理服务器转发。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "prx",
        label: { en: "All PRX Traffic", zh: "全部 PRX 出站流量" },
        description: {
          en: "Route all PRX-managed outbound HTTP requests (models, channels, tools, memory) through the proxy.",
          zh: "所有由 PRX 发起的出站请求（模型、渠道、工具、记忆等）统一走代理。",
        },
        recommended: true,
      },
      {
        value: "services",
        label: { en: "Selected Services Only", zh: "仅选定服务模块（services）" },
        description: {
          en: "Apply proxy strictly to the service namespaces selected in proxy.services below.",
          zh: "仅对下方「代理服务列表」中勾选的模块走代理，其余流量直连。",
        },
      },
      {
        value: "environment",
        label: { en: "Environment Variables Only", zh: "仅使用系统环境变量（environment）" },
        description: {
          en: "Legacy passive mode: ignore proxy URLs here and rely solely on process HTTP_PROXY/HTTPS_PROXY variables.",
          zh: "传统模式：忽略此处代理地址，仅遵循系统进程级 HTTP_PROXY/HTTPS_PROXY 环境变量。",
        },
      },
    ],
  },
  "proxy.services": {
    label: { en: "Proxied Service Selectors", zh: "启用代理的服务模块" },
    description: {
      en: "Used when proxy.scope = services. Pick which subsystems should route outbound traffic through the proxy.",
      zh: "当代理范围设为 services 时生效，按子系统精细选择需要走代理的出站模块。",
    },
    kindOverride: "multi_select",
    allowCustom: true,
    options: [
      {
        value: "provider.*",
        label: { en: "LLM Providers", zh: "大模型 API（provider.*）" },
        description: {
          en: "Outbound API calls to OpenAI, Anthropic, OpenRouter, Gemini, and custom LLM providers.",
          zh: "调用 OpenAI、Anthropic、OpenRouter、Gemini 等大模型接口的流量。",
        },
      },
      {
        value: "channel.*",
        label: { en: "IM Channels", zh: "IM 通讯渠道（channel.*）" },
        description: {
          en: "Bot gateways & webhooks for Telegram, Discord, Slack, Lark, DingTalk, etc.",
          zh: "Telegram、Discord、Slack、飞书、钉钉等外部 IM 渠道通信流量。",
        },
      },
      {
        value: "tool.*",
        label: { en: "Web & HTTP Tools", zh: "联网与 HTTP 工具（tool.*）" },
        description: {
          en: "Web search, web fetch, and built-in http_request tool traffic.",
          zh: "联网搜索、网页抓取以及内置 HTTP 请求工具发起的外部请求。",
        },
      },
      {
        value: "memory.*",
        label: { en: "Memory & Embeddings", zh: "记忆与向量服务（memory.*）" },
        description: {
          en: "Remote embedding APIs and external memory backends.",
          zh: "远程向量嵌入 API 与外部记忆存储请求。",
        },
      },
      {
        value: "tunnel.*",
        label: { en: "Public Tunnels", zh: "内网穿透隧道（tunnel.*）" },
        description: {
          en: "Outbound tunnel control connections (Cloudflare, ngrok, Tailscale).",
          zh: "Cloudflare、ngrok、Tailscale 等隧道控制链路。",
        },
      },
      {
        value: "decision.*",
        label: { en: "Decision Engine", zh: "辅助决策后端（decision.*）" },
        description: {
          en: "Hosted or remote HTTP advisory decision engine calls.",
          zh: "托管或远程 HTTP 辅助决策引擎请求。",
        },
      },
      {
        value: "hook.*",
        label: { en: "Outbound Webhooks", zh: "出站 Webhook（hook.*）" },
        description: {
          en: "Event notifications and external hook callbacks.",
          zh: "事件回调与外部 Hook 推送请求。",
        },
      },
    ],
  },
  "proxy.http_proxy": {
    label: { en: "HTTP Proxy URL", zh: "HTTP 代理地址" },
    description: {
      en: "Proxy server for plain HTTP outbound requests (e.g. http://127.0.0.1:7890).",
      zh: "用于 HTTP 出站请求的代理服务器地址（如 http://127.0.0.1:7890）。",
    },
    placeholder: { en: "http://127.0.0.1:7890", zh: "http://127.0.0.1:7890" },
  },
  "proxy.https_proxy": {
    label: { en: "HTTPS Proxy URL", zh: "HTTPS 代理地址" },
    description: {
      en: "Proxy server for HTTPS outbound requests (e.g. http://127.0.0.1:7890 or socks5h://127.0.0.1:1080).",
      zh: "用于 HTTPS 出站请求的代理服务器地址（支持 http:// 或 socks5h://）。",
    },
    placeholder: { en: "http://127.0.0.1:7890", zh: "http://127.0.0.1:7890" },
  },
  "proxy.all_proxy": {
    label: { en: "Fallback All-Protocol Proxy", zh: "通用代理地址（all_proxy）" },
    description: {
      en: "Catch-all proxy used when neither http_proxy nor https_proxy is explicitly set.",
      zh: "当未分别设置 http_proxy / https_proxy 时的通用代理地址。",
    },
    placeholder: { en: "socks5h://127.0.0.1:7891", zh: "socks5h://127.0.0.1:7891" },
  },
  "proxy.no_proxy": {
    label: { en: "No-Proxy Bypass List", zh: "直连白名单（no_proxy）" },
    description: {
      en: "Hostnames, suffixes, or CIDRs that bypass the proxy completely.",
      zh: "跳过代理直接连接的域名、后缀或网段（如 localhost、127.0.0.1、.internal）。",
    },
    placeholder: {
      en: "localhost, 127.0.0.1, .internal",
      zh: "如 localhost、127.0.0.1、.internal",
    },
  },
  "tunnel.provider": {
    label: { en: "Tunnel Provider", zh: "穿透隧道服务商" },
    description: {
      en: "Select how to expose your local PRX gateway to external webhooks or remote clients.",
      zh: "选择将本地 PRX 网关安全暴露至公网接收回调或远程访问的隧道方案。",
    },
    restartRequired: true,
    kindOverride: "single_select",
    options: [
      {
        value: "none",
        label: { en: "None (Local Only)", zh: "关闭（仅本地访问）" },
        description: {
          en: "Do not launch any public tunnel. Gateway remains accessible only on its local bind interface.",
          zh: "不启动任何公网隧道，网关仅在本地绑定地址提供服务。",
        },
        recommended: true,
      },
      {
        value: "cloudflare",
        label: { en: "Cloudflare Tunnel", zh: "Cloudflare Tunnel（cloudflared）" },
        description: {
          en: "Zero-trust outbound tunnel via `cloudflared` using a Cloudflare tunnel token.",
          zh: "通过 `cloudflared` 与令牌建立零信任公网隧道，无需开放公网端口。",
        },
      },
      {
        value: "tailscale",
        label: { en: "Tailscale", zh: "Tailscale Serve / Funnel" },
        description: {
          en: "Expose gateway to your private Tailnet (Serve) or public internet (Funnel).",
          zh: "通过 Tailscale 暴露至私有 Tailnet 组网或启用 Funnel 公网访问。",
        },
      },
      {
        value: "ngrok",
        label: { en: "ngrok", zh: "ngrok 隧道" },
        description: {
          en: "Managed HTTPS tunnel via ngrok auth token and optional custom domain.",
          zh: "使用 ngrok 令牌与可选固定域名快速建立 HTTPS 公网通道。",
        },
      },
      {
        value: "custom",
        label: { en: "Custom Command", zh: "自定义启动命令" },
        description: {
          en: "Run your own tunnel command (e.g. frpc, bore, SSH reverse tunnel) configured under tunnel.custom.",
          zh: "执行自定义隧道命令（如 frpc、bore 或 SSH 反向隧道）。",
        },
      },
    ],
  },
  "http_request.max_response_size": {
    label: { en: "Max Response Size", zh: "最大响应体字节数" },
    description: {
      en: "Maximum bytes downloaded by a single http_request tool call before truncation.",
      zh: "单次 http_request 工具调用允许读取的最大响应字节数。",
    },
    unit: "bytes",
  },
  "http_request.timeout_secs": {
    label: { en: "HTTP Request Timeout", zh: "请求超时时间" },
    description: {
      en: "Optional per-request timeout in seconds for the http_request tool.",
      zh: "内置 http_request 工具单次请求的超时秒数（留空采用默认值）。",
    },
    unit: "s",
  },
  "webhook.bind": {
    label: { en: "Webhook Listen Address", zh: "Webhook 监听地址" },
    description: {
      en: "Host:port socket address for the standalone webhook event receiver.",
      zh: "独立 Webhook 事件接收服务监听的 IP 与端口（默认 127.0.0.1:16899）。",
    },
    restartRequired: true,
  },
  "webhook.sylvode.mode": {
    label: { en: "Sylvode Auth Mode", zh: "Sylvode 连接认证方式" },
    description: {
      en: "Authentication mode used by the native Sylvode SSE event stream connector.",
      zh: "原生 Sylvode SSE 事件流连接器使用的身份认证方式。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "bot",
        label: { en: "Bot Token (bot)", zh: "机器人令牌（bot）" },
        description: {
          en: "Authenticate with a static Sylvode bot API token (simplest for single workspace).",
          zh: "使用静态 Sylvode Bot 令牌认证，适合单一工作区快速接入。",
        },
      },
      {
        value: "oauth",
        label: { en: "OAuth Client (oauth)", zh: "OAuth 客户端认证（oauth）" },
        description: {
          en: "Authenticate via OAuth client credentials with scoped token refresh.",
          zh: "使用 OAuth 客户端凭据认证并支持自动令牌刷新。",
        },
      },
    ],
  },

  // === MEMORY & STORAGE ===
  "memory.backend": {
    label: { en: "Memory Backend", zh: "记忆存储后端" },
    description: {
      en: "Engine used to persist and search long-term agent memories and conversation history.",
      zh: "负责持久化与检索长期记忆、知识片段及会话历史的底层存储引擎。",
    },
    restartRequired: true,
    kindOverride: "single_select",
    options: [
      {
        value: "sqlite",
        label: { en: "SQLite Local Database", zh: "本地 SQLite 数据库" },
        description: {
          en: "Zero-dependency local SQLite with FTS5 full-text + vector hybrid search. Best default for all installs.",
          zh: "零外部依赖的本地数据库，内置全文与语义混合检索，开箱即用最省心。",
        },
        recommended: true,
      },
      {
        value: "markdown",
        label: { en: "Plain Markdown Files", zh: "纯 Markdown 文件" },
        description: {
          en: "Store memories as human-readable markdown files directly in the workspace.",
          zh: "以人类可读的纯 Markdown 文件形式直接保存在工作区目录中。",
        },
      },
      {
        value: "lucid",
        label: { en: "Lucid Memory Engine", zh: "Lucid 外部记忆引擎" },
        description: {
          en: "Delegates recall and storage to an external Lucid CLI/engine with local fallback.",
          zh: "将记忆召回与写入委托给外部 Lucid 记忆引擎，并保留本地回退机制。",
        },
      },
      {
        value: "postgres",
        label: { en: "PostgreSQL", zh: "外部 PostgreSQL" },
        description: {
          en: "Store memories in an external PostgreSQL server configured under [storage].",
          zh: "使用外部 PostgreSQL 数据库存储记忆（需同步配置 [storage] 连接参数）。",
        },
      },
      {
        value: "none",
        label: { en: "Disabled (none)", zh: "禁用持久化记忆（none）" },
        description: {
          en: "Turn off persistent memory storage completely (stateless sessions only).",
          zh: "完全关闭持久化记忆读写，仅保留当前会话上下文。",
        },
      },
    ],
  },
  "memory.embedding_provider": {
    label: { en: "Embedding Provider", zh: "向量嵌入提供商" },
    description: {
      en: "Generates vector embeddings for semantic memory recall. You may also enter custom:<URL> for an OpenAI-compatible server.",
      zh: "用于语义记忆召回的文本向量化引擎；也支持填写 custom:<URL> 接入自定义 OpenAI 兼容服务。",
    },
    kindOverride: "single_select",
    allowCustom: true,
    options: [
      {
        value: "none",
        label: { en: "None (Lexical FTS5 Only)", zh: "不启用向量（仅 FTS5 词法检索）" },
        description: {
          en: "Uses pure keyword/FTS5 search with zero embedding model overhead.",
          zh: "仅使用关键词与 FTS5 全文检索，无额外嵌入模型开销。",
        },
      },
      {
        value: "local",
        label: { en: "Local Built-in Embedding", zh: "本地内置语义向量" },
        description: {
          en: "Runs locally with no external API calls or token cost.",
          zh: "完全在本地计算向量，无需外网 API 调用且零费用。",
        },
        recommended: true,
      },
      {
        value: "openai",
        label: { en: "OpenAI Embeddings API", zh: "OpenAI 嵌入接口（openai）" },
        description: {
          en: "Uses OpenAI's embeddings API for high-accuracy multilingual semantic recall.",
          zh: "调用 OpenAI Embeddings API，提供高精度的跨语言语义召回能力。",
        },
      },
    ],
    placeholder: { en: "custom:http://127.0.0.1:11434/v1", zh: "custom:http://127.0.0.1:11434/v1" },
  },
  "memory.auto_save": {
    label: { en: "Remember Past Conversations", zh: "记住历史对话" },
    description: {
      en: "Automatically save key facts, preferences, and decisions from chats into long-term memory.",
      zh: "自动将对话中的重要信息、你的偏好与结论保存到长期记忆中，下次聊不用重复说明。",
    },
  },
  "memory.auto_hydrate": {
    label: { en: "Auto-Recall Relevant Memories", zh: "对话前自动回忆相关内容" },
    description: {
      en: "Automatically search past memories and supply relevant context before the assistant replies.",
      zh: "每次提问前自动翻找相关历史记忆，让助手更懂你的背景和习惯。",
    },
  },
  ...EXTRA_FIELD_META,
};
