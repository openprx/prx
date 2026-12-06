import type { BiText, CuratedFieldMeta } from "./configMetadata";

const TOOL_PICKER_META = (label: BiText, description: BiText): CuratedFieldMeta => ({
  label,
  description,
  kindOverride: "multi_select",
  dynamicSource: "tools",
  allowCustom: true,
  placeholder: {
    en: "Add tool name (e.g. memory_search)",
    zh: "输入自定义工具名（如 memory_search）",
  },
});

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
  "memory.vector_weight": {
    label: { en: "Vector Similarity Weight", zh: "向量语义权重" },
    description: {
      en: "Weight (0.0–1.0) assigned to vector similarity in hybrid recall scoring (paired with keyword_weight).",
      zh: "混合召回评分中向量语义相似度的权重（0.0–1.0，与关键词权重配合使用）。",
    },
  },
  "memory.keyword_weight": {
    label: { en: "Keyword FTS Weight", zh: "关键词全文权重" },
    description: {
      en: "Weight (0.0–1.0) assigned to exact keyword/FTS5 matches in hybrid recall scoring.",
      zh: "混合召回评分中精确关键词与 FTS5 匹配的权重（0.0–1.0）。",
    },
  },
  "memory.min_relevance_score": {
    label: { en: "Min Relevance Score", zh: "最低相关度阈值" },
    description: {
      en: "Minimum similarity score (0.0–1.0) required for a memory hit to be injected into context.",
      zh: "记忆条目被召回并注入上下文所需的最低相关度分数（0.0–1.0）。",
    },
  },
  "memory.archive_after_days": {
    label: { en: "Archive After Days", zh: "自动归档天数" },
    description: {
      en: "Days before older daily memories are compacted/archived.",
      zh: "普通日常记忆在多少天后自动归档压缩。",
    },
    unit: "days",
  },
  "memory.purge_after_days": {
    label: { en: "Purge After Days", zh: "彻底清理天数" },
    description: {
      en: "Days before expired archived entries are permanently deleted.",
      zh: "已归档过期记忆在多少天后被永久清理。",
    },
    unit: "days",
  },
  "storage.provider.config.provider": {
    label: { en: "Storage Engine", zh: "存储数据库类型" },
    description: {
      en: "Database backend used by the [storage] layer when external storage is enabled.",
      zh: "启用外部存储层时使用的底层数据库引擎类型。",
    },
    restartRequired: true,
    kindOverride: "single_select",
    options: [
      {
        value: "sqlite",
        label: { en: "SQLite (Embedded)", zh: "SQLite（本地嵌入式）" },
        description: {
          en: "Embedded local SQLite database file — zero external server required.",
          zh: "本地嵌入式 SQLite 文件数据库，无需额外部署数据库服务。",
        },
      },
      {
        value: "postgres",
        label: { en: "PostgreSQL", zh: "PostgreSQL（外部服务）" },
        description: {
          en: "External PostgreSQL server via db_url connection string.",
          zh: "通过 db_url 连接的外部 PostgreSQL 数据库服务。",
        },
      },
    ],
  },
  "storage.provider.config.pool_max_size": {
    label: { en: "Connection Pool Max Size", zh: "连接池最大连接数" },
    description: {
      en: "Maximum reusable pooled database connections (size against your database max_connections).",
      zh: "数据库连接池允许维护的最大连接数（应小于数据库本身的 max_connections）。",
    },
  },
  "storage.provider.config.connect_timeout_secs": {
    label: { en: "Connect Timeout", zh: "建连超时" },
    description: {
      en: "TCP/startup handshake timeout in seconds (defaults to 15s when unset).",
      zh: "与远程数据库建立连接握手的超时秒数（留空默认 15 秒）。",
    },
    unit: "s",
  },

  // === RUNTIME & SECURITY ===
  "runtime.kind": {
    label: { en: "Execution Runtime", zh: "命令执行运行时" },
    description: {
      en: "Controls whether agent shell and build commands run directly on the host OS or inside Docker.",
      zh: "控制代理执行终端命令和构建任务时是在宿主机直接运行，还是在 Docker 容器内隔离执行。",
    },
    restartRequired: true,
    highRisk: true,
    kindOverride: "single_select",
    options: [
      {
        value: "native",
        label: { en: "Native Host Execution", zh: "本机直接运行（native）" },
        description: {
          en: "Run commands directly on the host machine with full local toolchain access and zero container overhead.",
          zh: "直接在当前电脑上运行命令，无需安装 Docker，响应最快。",
        },
        recommended: true,
      },
      {
        value: "docker",
        label: { en: "Docker Container", zh: "Docker 容器沙箱（docker）" },
        description: {
          en: "Isolate shell and workspace commands inside a resource-limited Docker container.",
          zh: "在限制 CPU、内存与网络的 Docker 容器沙箱中隔离执行命令。",
        },
      },
    ],
  },
  "runtime.docker.network": {
    label: { en: "Docker Network Mode", zh: "Docker 容器网络模式" },
    description: {
      en: "Network isolation policy applied to containers spawned when runtime.kind = docker.",
      zh: "当运行时为 docker 时，容器进程使用的网络隔离策略。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "none",
        label: { en: "None (Offline)", zh: "无网络隔离（none）" },
        description: {
          en: "Disable all container networking for maximum sandbox isolation.",
          zh: "彻底禁用容器网络连接，提供最高级别的离线沙箱隔离。",
        },
      },
      {
        value: "bridge",
        label: { en: "Bridge Network", zh: "桥接网络（bridge）" },
        description: {
          en: "Standard Docker bridge networking with outbound internet access but isolated from host loopback.",
          zh: "使用默认 Docker 桥接网络，可访问外网但与宿主机回环接口隔离。",
        },
      },
      {
        value: "host",
        label: { en: "Host Network", zh: "宿主机共享网络（host）" },
        description: {
          en: "Share the host network stack directly (required to reach local services on 127.0.0.1).",
          zh: "直接共享宿主机网络协议栈（如需访问宿主机 127.0.0.1 本地服务时选用）。",
        },
      },
    ],
  },
  "runtime.docker.memory_limit_mb": {
    label: { en: "Docker Memory Limit", zh: "容器内存上限" },
    description: {
      en: "Maximum RAM allocated to each Docker execution container.",
      zh: "分配给每个 Docker 执行容器的最大内存容量。",
    },
    unit: "MB",
  },
  "runtime.docker.cpu_limit": {
    label: { en: "Docker CPU Limit", zh: "容器 CPU 核心上限" },
    description: {
      en: "Fractional CPU cores allocated per container (e.g. 1.0 = one full core).",
      zh: "分配给单个容器的 CPU 核心配额（例如 1.0 表示 1 个完整核心）。",
    },
  },
  "runtime.docker.read_only_rootfs": {
    label: { en: "Read-Only Container Rootfs", zh: "容器根文件系统只读" },
    description: {
      en: "Mounts the container root filesystem read-only so changes stay inside the mounted workspace.",
      zh: "将容器根文件系统设为只读，限制写入仅发生在挂载的工作区目录中。",
    },
  },
  "runtime.idle_hang_secs": {
    label: { en: "Idle Hang Watchdog", zh: "静默卡死检测超时" },
    description: {
      en: "Seconds without command output before flagging a shell command as hung.",
      zh: "子命令连续无任何输出超过该秒数后判定为挂起卡死。",
    },
    unit: "s",
  },
  "runtime.long_task_warn_secs": {
    label: { en: "Long Task Warning Threshold", zh: "长耗时命令提醒阈值" },
    description: {
      en: "Seconds after which a running command emits a long-running progress notice.",
      zh: "命令持续运行超过该秒数后输出进度提示。",
    },
    unit: "s",
  },
  "security.workspace_hooks": {
    label: { en: "Workspace Hooks Policy", zh: "工作区钩子加载策略" },
    description: {
      en: "Controls whether PRX loads and executes hook scripts declared inside untrusted project workspaces.",
      zh: "控制是否允许加载并执行项目工作区目录内定义的自动化 Hook 脚本。",
    },
    highRisk: true,
    kindOverride: "single_select",
    options: [
      {
        value: "off",
        label: { en: "Off (Safe Default)", zh: "关闭（安全默认）" },
        description: {
          en: "Ignore workspace-defined hooks to prevent arbitrary code execution when opening external repos.",
          zh: "忽略工作区内的自定义钩子，避免打开第三方仓库时自动执行未知脚本。",
        },
      },
      {
        value: "on",
        label: { en: "On (Load Workspace Hooks)", zh: "开启（允许加载工作区钩子）" },
        description: {
          en: "Load and run hooks declared inside the active workspace directory.",
          zh: "允许加载并触发当前工作区目录中定义的自定义钩子。",
        },
      },
    ],
  },
  "security.audit.log_path": {
    label: { en: "Audit Log Path", zh: "安全审计日志路径" },
    description: {
      en: "File path where security and tool execution audit records are appended.",
      zh: "记录安全事件与敏感操作审计日志的文件路径。",
    },
  },
  "security.audit.max_size_mb": {
    label: { en: "Audit Log Max Size", zh: "审计日志最大体积" },
    description: {
      en: "Maximum audit log file size before automatic rotation.",
      zh: "触发审计日志自动轮转的单文件最大容量。",
    },
    unit: "MB",
  },
  "secrets.encrypt": {
    label: { en: "Encrypt Secrets at Rest", zh: "配置文件密钥静态加密" },
    description: {
      en: "Encrypts API keys and tokens stored in config.toml using the local machine key. Keep enabled.",
      zh: "使用本机密钥自动加密保存在 config.toml 中的 API 密钥与令牌。建议保持开启。",
    },
    highRisk: true,
  },
  "compliance.eu_ai_act.classification.status": {
    label: { en: "EU AI Act Risk Classification", zh: "EU AI Act 风险分类状态" },
    description: {
      en: "Records the organization's compliance assessment under the EU AI Act.",
      zh: "记录当前部署在欧盟人工智能法案（EU AI Act）下的合规风险评估结论。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "unclassified",
        label: { en: "Unclassified", zh: "未评估（unclassified）" },
        description: {
          en: "Formal risk classification has not yet been completed.",
          zh: "尚未完成正式的合规风险分级评估。",
        },
      },
      {
        value: "high_risk",
        label: { en: "High-Risk AI System", zh: "高风险系统（high_risk）" },
        description: {
          en: "Subject to EU AI Act high-risk obligations (conformity declaration & incident logging).",
          zh: "适用 EU AI Act 高风险系统义务（需维护合规声明与事件日志）。",
        },
      },
      {
        value: "not_high_risk",
        label: { en: "Not High-Risk", zh: "非高风险（not_high_risk）" },
        description: {
          en: "Assessed and documented as outside the high-risk AI categories.",
          zh: "经评估确认不属于高风险人工智能系统类别。",
        },
      },
    ],
  },
  "compliance.interaction_notice.applicability": {
    label: { en: "AI Interaction Disclosure", zh: "AI 交互告知适用性" },
    description: {
      en: "Controls whether end users receive a disclosure notice stating they are interacting with an AI system.",
      zh: "控制是否向终端用户展示“您正在与 AI 系统交互”的合规透明告知。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "required",
        label: { en: "Required", zh: "必须披露（required）" },
        description: {
          en: "Disclose AI interaction to end users using the configured notice text.",
          zh: "按配置的告知文案向终端用户明确披露 AI 交互身份。",
        },
      },
      {
        value: "not_applicable",
        label: { en: "Not Applicable", zh: "豁免/不适用（not_applicable）" },
        description: {
          en: "AI disclosure notice is exempt for this internal or obvious-AI deployment.",
          zh: "当前内部使用或显式 AI 场景豁免自动披露通知。",
        },
      },
    ],
  },

  // === RELIABILITY & COST ===
  "reliability.fallback_providers": {
    label: { en: "Fallback Providers Chain", zh: "故障转移提供商链" },
    description: {
      en: "Ordered list of backup providers tried automatically when the primary provider fails or hits rate limits.",
      zh: "主提供商请求失败或触发 429 限流时，按顺序自动接管重试的备用提供商列表。",
    },
    kindOverride: "multi_select",
    dynamicSource: "providers",
    allowCustom: true,
    placeholder: { en: "Add provider ID (e.g. openrouter)", zh: "输入提供商 ID（如 openrouter）" },
  },
  "reliability.provider_retries": {
    label: { en: "Provider Retry Attempts", zh: "提供商请求重试次数" },
    description: {
      en: "Number of retry attempts per provider on transient network or 5xx errors.",
      zh: "遇到临时网络抖动或 5xx 错误时对单个提供商的重试次数。",
    },
  },
  "reliability.provider_backoff_ms": {
    label: { en: "Retry Initial Backoff", zh: "重试初始退避间隔" },
    description: {
      en: "Base delay in milliseconds before the first retry (doubles exponentially).",
      zh: "首次重试前的等待毫秒数（后续按指数退避增长）。",
    },
    unit: "ms",
  },
  "reliability.provider_stall_secs": {
    label: { en: "Stream Stall Timeout", zh: "流式首字节/卡顿超时" },
    description: {
      en: "Abort and fail over if a model stream produces zero bytes for this many seconds.",
      zh: "模型流式响应连续无字节输出超过该秒数后自动中止并故障转移（默认 120 秒）。",
    },
    unit: "s",
  },
  "reliability.provider_silence_notice_secs": {
    label: { en: "Silence Progress Notice", zh: "静默等待提示阈值" },
    description: {
      en: "Emit a subtle waiting status update if a model is silent for this long.",
      zh: "模型思考或等待响应超过该秒数时发出等待状态提示。",
    },
    unit: "s",
  },
  "reliability.provider_wait_max_secs": {
    label: { en: "Max Total Provider Wait", zh: "单次调用总等待上限" },
    description: {
      en: "Hard upper bound in seconds for a single provider request including retries.",
      zh: "包含所有重试在内的单次模型调用总等待秒数上限。",
    },
    unit: "s",
  },
  "reliability.circuit_breaker.enabled": {
    label: { en: "Enable Circuit Breaker", zh: "启用提供商熔断器" },
    description: {
      en: "Temporarily skips consistently failing providers so requests fail over immediately.",
      zh: "当某个提供商连续故障时自动短时熔断，直接走备用提供商减少等待。",
    },
  },
  "reliability.circuit_breaker.failure_threshold": {
    label: { en: "Failure Threshold", zh: "触发熔断连续失败数" },
    description: {
      en: "Consecutive failures required to open the circuit breaker for a provider.",
      zh: "连续失败达到此次数后打开该提供商的熔断开关。",
    },
  },
  "reliability.circuit_breaker.open_secs": {
    label: { en: "Breaker Open Cooldown", zh: "熔断冷却时长" },
    description: {
      en: "Initial seconds a tripped provider stays bypassed before probing recovery.",
      zh: "熔断触发后跳过该提供商的初始冷却秒数，之后尝试半开探测恢复。",
    },
    unit: "s",
  },
  "cost.daily_limit_usd": {
    label: { en: "Daily Cost Limit", zh: "每日费用告警上限" },
    description: {
      en: "Optional daily spend budget in USD (leave empty for unlimited).",
      zh: "可选的每日模型消费预算（美元，留空表示不限制）。",
    },
    unit: "USD",
  },
  "cost.monthly_limit_usd": {
    label: { en: "Monthly Cost Limit", zh: "每月费用告警上限" },
    description: {
      en: "Optional monthly spend budget in USD (leave empty for unlimited).",
      zh: "可选的每月模型消费预算（美元，留空表示不限制）。",
    },
    unit: "USD",
  },
  "cost.warn_at_percent": {
    label: { en: "Warning Threshold", zh: "预算预警比例" },
    description: {
      en: "Emit a budget warning once spending crosses this percentage of your limit.",
      zh: "当累计消费达到预算上限的该百分比时发出预警提醒。",
    },
    unit: "%",
  },
  "cost.allow_override": {
    label: { en: "Allow Budget Override", zh: "允许超预算继续执行" },
    description: {
      en: "Permit explicit turns to proceed even after a configured cost limit is reached.",
      zh: "达到费用预算上限后，是否允许人工显式覆盖并继续执行请求。",
    },
  },

  // === TOOLS, MEDIA & SKILLS ===
  "web_search.provider": {
    label: { en: "Web Search Engine", zh: "联网搜索引擎" },
    description: {
      en: "Search backend used by the built-in web_search tool.",
      zh: "内置 web_search 工具使用的搜索引擎提供商。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "duckduckgo",
        label: { en: "DuckDuckGo (Free)", zh: "DuckDuckGo（免费免密钥）" },
        description: {
          en: "Free public search with no API key required — works out of the box.",
          zh: "开箱即用、无需申请任何 API Key 的免费联网搜索方案。",
        },
        recommended: true,
      },
      {
        value: "brave",
        label: { en: "Brave Search API", zh: "Brave Search API" },
        description: {
          en: "High-reliability commercial search API with cleaner snippets (requires brave_api_key).",
          zh: "稳定性与结果质量更高的商业搜索 API（需填写下方 brave_api_key）。",
        },
      },
    ],
  },
  "web_search.brave_api_key": {
    label: { en: "Brave Search API Key", zh: "Brave Search API 密钥" },
    description: {
      en: "API key required when web_search.provider is set to brave.",
      zh: "当搜索引擎设为 brave 时所需的 API 密钥。",
    },
    kindOverride: "secret",
  },
  "web_search.max_results": {
    label: { en: "Max Search Results", zh: "单次搜索最大结果数" },
    description: {
      en: "Maximum number of search results returned per query.",
      zh: "单次联网搜索返回给代理的最大条目数。",
    },
  },
  "web_search.fetch_max_chars": {
    label: { en: "Web Fetch Max Chars", zh: "网页抓取最大字符数" },
    description: {
      en: "Character truncation cap when reading a webpage into the agent context.",
      zh: "抓取单个网页正文并注入上下文时的最大字符数上限。",
    },
  },
  "web_search.timeout_secs": {
    label: { en: "Search Timeout", zh: "搜索请求超时" },
    description: {
      en: "Optional timeout in seconds for web search and page fetch requests.",
      zh: "联网搜索与网页抓取请求的超时秒数。",
    },
    unit: "s",
  },
  "browser.allowed_domains": {
    label: { en: "Browser Allowed Domains", zh: "浏览器允许访问域名" },
    description: {
      en: "Permitted hostnames or domain suffixes for browser automation (empty allows all in Full mode).",
      zh: "浏览器自动化工具允许导航访问的域名白名单。",
    },
    placeholder: { en: "e.g. github.com, docs.rs", zh: "如 github.com、docs.rs" },
  },
  "media.audio_provider": {
    label: { en: "Audio Transcription Provider", zh: "语音转写引擎" },
    description: {
      en: "Engine used to transcribe inbound voice messages and audio attachments.",
      zh: "用于将语音消息与音频附件转写为文本的后端引擎。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "none",
        label: { en: "Disabled (none)", zh: "关闭（none）" },
        description: {
          en: "Disable automatic audio transcription.",
          zh: "不自动转写音频与语音附件。",
        },
      },
      {
        value: "ollama",
        label: { en: "Local Ollama Whisper", zh: "本地 Ollama Whisper（ollama）" },
        description: {
          en: "Transcribe audio via a local Ollama endpoint using the configured audio_model.",
          zh: "调用本地 Ollama 服务与指定 Whisper 模型进行离线语音转写。",
        },
      },
      {
        value: "cli",
        label: { en: "External Whisper CLI", zh: "外部 Whisper 命令行（cli）" },
        description: {
          en: "Invoke a locally installed Whisper CLI binary for speech-to-text.",
          zh: "调用本机安装的外部 Whisper CLI 可执行程序进行语音转写。",
        },
      },
    ],
  },
  "media.video_provider": {
    label: { en: "Video Understanding Provider", zh: "视频理解引擎" },
    description: {
      en: "Controls how video attachments are sampled for multimodal models.",
      zh: "控制如何解析视频附件以便多模态模型理解视频内容。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "none",
        label: { en: "Disabled (none)", zh: "关闭（none）" },
        description: {
          en: "Do not process or extract frames from video files.",
          zh: "不对视频附件进行抽帧或解析。",
        },
      },
      {
        value: "frames",
        label: { en: "FFmpeg Keyframe Extraction", zh: "FFmpeg 关键帧抽取（frames）" },
        description: {
          en: "Extract up to video_max_frames representative frames via ffmpeg and pass them to vision models.",
          zh: "使用 ffmpeg 抽取关键帧图片后交由视觉多模态模型理解。",
        },
      },
    ],
  },
  "media.max_audio_size_mb": {
    label: { en: "Max Audio File Size", zh: "最大音频文件体积" },
    description: {
      en: "Maximum size in megabytes accepted for audio transcription.",
      zh: "允许送入转写处理的单个音频文件最大体积。",
    },
    unit: "MB",
  },
  "media.max_video_size_mb": {
    label: { en: "Max Video File Size", zh: "最大视频文件体积" },
    description: {
      en: "Maximum size in megabytes accepted for video frame extraction.",
      zh: "允许抽帧处理的单个视频文件最大体积。",
    },
    unit: "MB",
  },
  "multimodal.allow_remote_fetch": {
    label: { en: "Allow Remote Image Fetch", zh: "允许拉取远程图片 URL" },
    description: {
      en: "Allows PRX to download external HTTP/HTTPS image links referenced in messages for vision models.",
      zh: "允许下载消息中引用的外部图片链接并提供给视觉模型分析。",
    },
  },
  "multimodal.max_image_size_mb": {
    label: { en: "Max Image Size", zh: "单张图片最大体积" },
    description: {
      en: "Optional maximum size per image attachment in megabytes.",
      zh: "单张图像附件允许的最大体积（MB）。",
    },
    unit: "MB",
  },
  "multimodal.max_images": {
    label: { en: "Max Images Per Turn", zh: "单轮最大图片数" },
    description: {
      en: "Optional maximum number of images attached to a single model request.",
      zh: "单次模型请求中允许附带的最大图片数量。",
    },
  },
  "skills.sync_repositories": {
    label: { en: "Skill Sync Repositories", zh: "技能同步 Git 仓库" },
    description: {
      en: "Git repository URLs cloned or updated when running `prx skills sync`.",
      zh: "执行 `prx skills sync` 时拉取和更新技能的 Git 仓库地址列表。",
    },
    placeholder: {
      en: "https://github.com/org/skills-repo",
      zh: "https://github.com/org/skills-repo",
    },
  },
  "skills_lifecycle.mode": {
    label: { en: "Skill Lifecycle Mode", zh: "技能自进化运行模式" },
    description: {
      en: "Controls how automatically proposed skill improvements are evaluated and promoted.",
      zh: "控制自动生成的技能改进提案如何评估与上线。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "draft_only",
        label: { en: "Draft Only", zh: "仅起草草稿（draft_only）" },
        description: {
          en: "Generate skill improvement drafts for human review without activating them automatically.",
          zh: "仅生成改进草稿供人工审阅，不会自动上线生效。",
        },
      },
      {
        value: "shadow",
        label: { en: "Shadow Evaluation", zh: "影子评估模式（shadow）" },
        description: {
          en: "Run candidate skills in shadow evaluation suites to measure gains without altering live behavior.",
          zh: "在影子评测集中验证候选技能收益，不影响线上实际行为。",
        },
      },
      {
        value: "auto",
        label: { en: "Auto-Promote", zh: "校验通过后自动晋升（auto）" },
        description: {
          en: "Automatically promote skills that pass holdout evaluation criteria.",
          zh: "通过留出集与质量门槛验证后自动启用新版本技能。",
        },
      },
    ],
  },

  // === PROTOCOLS & AUTOMATION ===
  "observability.backend": {
    label: { en: "Observability Backend", zh: "可观测性导出后端" },
    description: {
      en: "Selects where runtime traces, latency metrics, and telemetry events are exported.",
      zh: "选择运行时指标、请求延迟与链路追踪数据的导出目标。",
    },
    restartRequired: true,
    kindOverride: "single_select",
    options: [
      {
        value: "none",
        label: { en: "Disabled (none)", zh: "关闭（none）" },
        description: {
          en: "No external telemetry exporter enabled (zero overhead).",
          zh: "不启用外部指标/链路导出器，零额外开销。",
        },
      },
      {
        value: "log",
        label: { en: "Structured Logs (log)", zh: "结构化日志（log）" },
        description: {
          en: "Emit structured observability events directly to PRX tracing logs.",
          zh: "将观测指标与事件直接写入 PRX 结构化追踪日志。",
        },
      },
      {
        value: "prometheus",
        label: { en: "Prometheus Metrics", zh: "Prometheus 指标抓取" },
        description: {
          en: "Expose a Prometheus-compatible metrics endpoint for scraping.",
          zh: "暴露符合 Prometheus 标准的指标抓取端点供监控系统采集。",
        },
      },
      {
        value: "otel",
        label: { en: "OpenTelemetry (OTLP)", zh: "OpenTelemetry（otel）" },
        description: {
          en: "Export distributed traces and metrics via OTLP to otel_endpoint.",
          zh: "通过 OTLP 协议将分布式追踪与指标推送至 otel_endpoint。",
        },
      },
    ],
  },
  "mcp.workspace_servers": {
    label: { en: "Workspace MCP Servers Policy", zh: "工作区 .mcp.json 策略" },
    description: {
      en: "Controls whether project-level `.mcp.json` files inside a workspace may add new MCP servers.",
      zh: "控制是否允许项目工作区内的 `.mcp.json` 自动引入新的 MCP 工具服务器。",
    },
    highRisk: true,
    kindOverride: "single_select",
    options: [
      {
        value: "off",
        label: { en: "Off (Config Only)", zh: "关闭（仅信任全局配置）" },
        description: {
          en: "Ignore new servers in workspace `.mcp.json` — workspace files may only narrow global servers.",
          zh: "禁止工作区新增 MCP 服务器，仅允许裁剪全局配置中已定义的服务器。",
        },
      },
      {
        value: "http_only",
        label: { en: "HTTP/SSE Only", zh: "仅允许远程 HTTP/SSE 服务" },
        description: {
          en: "Allow workspace `.mcp.json` to declare HTTP/SSE MCP servers (blocking private network SSRF targets).",
          zh: "允许工作区声明 HTTP/SSE 类型 MCP 服务器（自动阻止私网 SSRF 地址）。",
        },
      },
      {
        value: "stdio",
        label: { en: "Allow Local Stdio + HTTP", zh: "允许本地 Stdio 与 HTTP 服务" },
        description: {
          en: "Allow both HTTP and local stdio MCP launchers from the sanitized launch environment.",
          zh: "同时允许 HTTP 与在清理后环境中启动的本地 stdio MCP 服务器。",
        },
      },
    ],
  },
  "mcp_server.exposed_tools": TOOL_PICKER_META(
    { en: "Exposed MCP Server Tools", zh: "对外暴露的 MCP 工具" },
    {
      en: "Tools published by PRX's built-in MCP server to external MCP clients (defaults to safe read-only memory/session tools).",
      zh: "PRX 内置 MCP 服务端向外部 MCP 客户端公开的工具列表（默认仅暴露只读记忆与会话工具）。",
    },
  ),
  "mcp_server.allowed_origins": {
    label: { en: "Allowed CORS Origins", zh: "允许的 CORS 来源" },
    description: {
      en: "Web origins allowed to connect to the built-in MCP server endpoint.",
      zh: "允许跨域连接内置 MCP 服务端的来源域名列表。",
    },
    placeholder: { en: "e.g. claude.ai, localhost", zh: "如 claude.ai、localhost" },
  },
  "mcp_server.rate_limit_rps": {
    label: { en: "MCP Rate Limit", zh: "MCP 服务限流速率" },
    description: {
      en: "Maximum requests per second per client to the built-in MCP server.",
      zh: "内置 MCP 服务端允许单客户端每秒发起的最大请求数。",
    },
    unit: "rps",
  },
  "decision_engine.enabled": {
    label: { en: "Enable Decision Engine", zh: "启用辅助决策引擎" },
    description: {
      en: "Enables fast advisory pre/post evaluation alongside main agent turns.",
      zh: "开启轻量级快思考辅助决策引擎，为代理动作提供前置筛选或事后审计。",
    },
  },
  "decision_engine.mode": {
    label: { en: "Decision Engine Mode", zh: "决策引擎运行阶段" },
    description: {
      en: "Choose when the advisory decision engine runs during a turn.",
      zh: "选择辅助决策引擎在代理执行轮次中的介入时机。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "pre",
        label: { en: "Pre-Action Advisory (pre)", zh: "动作前建议（pre）" },
        description: {
          en: "Evaluate and rank candidates before executing the selected action.",
          zh: "在动作执行前评估并筛选最优候选方案。",
        },
      },
      {
        value: "post",
        label: { en: "Post-Action Audit (post)", zh: "动作后审计（post）" },
        description: {
          en: "Observe and audit outcomes after actions complete without adding pre-action latency.",
          zh: "在动作完成后异步观察与审计结果，不增加执行前延迟。",
        },
      },
      {
        value: "both",
        label: { en: "Pre + Post (both)", zh: "前后双阶段（both）" },
        description: {
          en: "Run both pre-action candidate advice and post-action outcome auditing.",
          zh: "同时启用动作前候选建议与动作后质量审计。",
        },
      },
    ],
  },
  "decision_engine.backend.kind": {
    label: { en: "Decision Backend Kind", zh: "决策后端类型" },
    description: {
      en: "Selects which evaluator implementation powers the System-1 decision engine.",
      zh: "选择驱动快思考决策引擎的具体评估后端实现。",
    },
    kindOverride: "single_select",
    options: [
      {
        value: "auto",
        label: { en: "Auto-Select (auto)", zh: "自动选择（auto）" },
        description: {
          en: "Automatically pick the best configured available backend in factory priority order.",
          zh: "按内置优先级自动选择当前可用的最佳决策后端。",
        },
      },
      {
        value: "builtin",
        label: { en: "Built-in Local Heuristic", zh: "内置本地启发式（builtin）" },
        description: {
          en: "Zero-network local heuristic evaluator — ultra-low latency and zero API cost.",
          zh: "纯本地启发式评估器，无网络延迟且零模型费用。",
        },
      },
      {
        value: "compatible_http",
        label: { en: "OpenAI-Compatible HTTP", zh: "自定义 HTTP 端点（compatible_http）" },
        description: {
          en: "Call a custom OpenAI-compatible HTTP endpoint configured in backend.endpoint.",
          zh: "调用下方 endpoint 指定的自建或第三方 OpenAI 兼容评估接口。",
        },
      },
      {
        value: "typesafe",
        label: { en: "TypeSafe Hosted", zh: "TypeSafe 托管服务（typesafe）" },
        description: {
          en: "Hosted TypeSafe advisory evaluator service with pinned model snapshots.",
          zh: "使用托管 TypeSafe 决策评估服务并支持固定模型快照。",
        },
      },
      {
        value: "openrouter",
        label: { en: "OpenRouter Hosted", zh: "OpenRouter 托管服务（openrouter）" },
        description: {
          en: "Hosted evaluation via OpenRouter with dated snapshot pinning.",
          zh: "通过 OpenRouter 托管模型执行决策评估（需固定快照版本）。",
        },
      },
    ],
  },
  "decision_engine.latency_budget_ms": {
    label: { en: "Decision Latency Budget", zh: "单轮决策延迟预算" },
    description: {
      en: "Maximum extra milliseconds a turn may spend waiting on the decision engine (50–5000 ms).",
      zh: "单轮对话允许为决策评估付出的最大额外延迟（50–5000 ms）。",
    },
    unit: "ms",
  },
  "decision_engine.timeout_ms": {
    label: { en: "Decision Timeout", zh: "决策请求超时" },
    description: {
      en: "Hard timeout for decision engine calls in milliseconds.",
      zh: "决策引擎调用的硬超时毫秒数。",
    },
    unit: "ms",
  },
  "decision_engine.prompt_budget_tokens": {
    label: { en: "Prompt Budget", zh: "决策提示词预算" },
    description: {
      en: "Maximum tokens allowed in the advisory prompt sent to the decision backend.",
      zh: "发送给决策后端的摘要提示词 Token 上限。",
    },
    unit: "tokens",
  },
  "heartbeat.interval_minutes": {
    label: { en: "Heartbeat Interval", zh: "心跳巡检间隔" },
    description: {
      en: "Minutes between proactive heartbeat checks (set 0 to disable periodic heartbeats).",
      zh: "主动心跳巡检的间隔分钟数（设为 0 表示关闭周期心跳）。",
    },
    unit: "min",
  },
  "cron.max_run_history": {
    label: { en: "Max Cron Run History", zh: "定时任务最大历史条数" },
    description: {
      en: "Number of historical run logs kept per cron job.",
      zh: "每个定时任务保留的最近执行历史记录条数。",
    },
  },
  "scheduler.claim_lease_secs": {
    label: { en: "Task Claim Lease", zh: "任务认领租约时长" },
    description: {
      en: "Seconds a worker holds a lease on a claimed background task before stale recovery.",
      zh: "后台执行器认领任务后的租约有效秒数，超时将被判定失效并回收。",
    },
    unit: "s",
  },
  "xin.in_process_scheduler": {
    label: { en: "Run Xin Scheduler In-Process", zh: "启用进程内 Xin 调度器" },
    description: {
      en: "Runs the Xin autonomous goal progression loop inside the gateway/daemon process.",
      zh: "在网关/守护进程内部运行 Xin 自主目标推进调度循环。",
    },
  },
  "xin.interval_minutes": {
    label: { en: "Xin Tick Interval", zh: "Xin 调度轮询间隔" },
    description: {
      en: "Minutes between Xin goal evaluation ticks.",
      zh: "Xin 引擎检查并推进活跃目标步骤的间隔分钟数。",
    },
    unit: "min",
  },
  "xin.stale_timeout_minutes": {
    label: { en: "Xin Stale Step Timeout", zh: "Xin 步骤停滞超时" },
    description: {
      en: "Minutes before an active Xin step with no heartbeat is marked stale and retried.",
      zh: "运行中的 Xin 步骤无进展超过该分钟数后标记停滞并触发重试。",
    },
    unit: "min",
  },
  "plugins.enabled": {
    label: { en: "Enable Plugins Runtime", zh: "启用插件运行时" },
    description: {
      en: "Master switch to load installed WASM and native plugins on startup.",
      zh: "控制启动时是否加载已安装的 WASM 与原生插件的总开关。",
    },
    restartRequired: true,
  },
};
