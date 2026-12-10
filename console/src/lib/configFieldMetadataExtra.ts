import type { BiText, CuratedFieldMeta } from "./configMetadata";

export const TOOL_PICKER_META = (label: BiText, description: BiText): CuratedFieldMeta => ({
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

export const EXTRA_FIELD_META: Record<string, CuratedFieldMeta> = {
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
