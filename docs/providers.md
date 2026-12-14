# Providers

See [provider management](provider-management.md) for inspection, configuration
transactions, credential references and recovery.

OpenPRX supports native and OpenAI-compatible LLM providers with model routing,
ordered fallback, token refresh, streaming, tools, and usage attribution. Every
outbound provider auth and API request sends `User-Agent: prx/<package version>`
from the Cargo package version. OpenRouter and `custom:` OpenAI-compatible
endpoints also send `HTTP-Referer` and `X-Title` app identification headers
unless `[providers] app_identification = false`; `[providers.endpoint_headers]`
adds operator headers per custom endpoint (see
[outbound connections](outbound-connections.md)). Each
binary embeds a validated [release model catalog](model-catalog.md) for offline
defaults, listings, and model evidence. `prx doctor models` (read-only) or
`prx models refresh --provider <id>` (cache-updating) adds current provider
discovery evidence when the provider exposes a model-list API. `prx doctor
models` probes only the providers configured in this install and
says which it skipped; `--all-providers` probes the whole catalog, and a key
from the process environment is sent only to a configured or explicitly named
provider. A provider is configured when it is named (default, fallback, named
agent, route, stored profile) and has a credential the operator gave it (an
inline key, a rotation key, a `credential_ref` or stored `cred-<name>`
reference, or an auth profile), or needs none (a local runtime such as
`ollama`, `llamacpp`, `vllm` or `lmstudio`, or a `custom:<url>` endpoint). The
`default_provider` that `prx init` writes without `--provider` has no
credential and is not configured; an environment key never makes a provider
configured. `prx models refresh` with no `--provider` and no configured
default provider contacts no host and prints one line saying how to set a
provider up; so does `prx doctor models` with nothing configured.
`prx go -k` infers the provider only from `sk-ant-`
(Anthropic), `sk-or-` (OpenRouter) or `sk-` (OpenAI); any other key needs
`--provider` and is not sent anywhere before that.

Declared request parameters are resolved from the embedded catalog before
adapter serialization. Codex effort constraints and Kimi Code's fixed
temperature follow the selected provider/model, including streaming requests;
a matching endpoint URL supplies no model facts. See the
[parameter resolution contract](model-catalog.md#format-and-validation).

## Login methods

Anthropic accepts a Console API key only. Subscription credentials, including
setup-tokens (`sk-ant-oat01`) and Claude Code's `~/.claude/.credentials.json`,
are refused. Max, Ultra, and Team plans include monthly API credits:
<https://support.claude.com/en/articles/17154008>. Stored profiles are not
deleted; `prx auth logout --provider anthropic` removes one.

Gemini uses an API key (`GEMINI_API_KEY` or `GOOGLE_API_KEY`). Gemini CLI
OAuth is not loaded.

OpenAI Codex uses [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source/sign-in)
loopback PKCE (`prx init --interactive` or `prx auth login --provider openai-codex`). Device code is not
part of that flow. If the callback is missed, paste it during the interactive wizard or with
`prx auth paste-redirect --provider openai-codex`. External Codex CLI `auth.json` files are not imported.

OpenRouter PKCE is `prx auth login --provider openrouter`. On a headless
machine, add `--device-code` and paste the code the browser shows.

GitHub Copilot login is disabled. PRX does not borrow VS Code's OAuth client
or call the private Copilot token endpoint. Saved cache files are left on disk
and are not sent.

Qwen Code OAuth is removed. Use DashScope (`qwen`) or a Bailian Coding Plan key
(`qwen-coding`). `prx init` warns that GLM Coding Plan and Bailian Coding Plan
keys are outside their terms when used from cron, webhooks, or the daemon.

MiniMax OAuth refresh uses the account host `/oauth2/token` endpoints. Set
`MINIMAX_OAUTH_CLIENT_ID` to a client MiniMax issued for prx; the built-in
default logs a warning.

Known Codex models default to `medium` reasoning effort, a behavior change from
`xhigh`; an explicit configured effort takes precedence. Unknown Codex models
retain `medium` verbosity and `xhigh` effort unless effort is configured.
Models with no declared parameters preserve the adapter's base request.
Anthropic effort alone does not enable thinking, and Ollama's boolean `think`
setting remains adapter-owned.

## Embedded release catalog baseline (2026-12-04)

| PRX provider | Curated default / current IDs | Endpoint and authoritative source | Live discovery |
|---|---|---|---|
| `kimi-code` | `k3`; `k3-256k`; `k3.1-pro`; `k3.1-pro-highspeed`; `kimi-for-coding`; `kimi-for-coding-highspeed` | `https://api.kimi.com/coding/v1`; [Kimi Code models](https://www.kimi.com/code/docs/en/kimi-code/models.html) | `GET /models`, bearer token |
| `openai` | `gpt-6.2-sol` (default); `gpt-6.2-sol-pro`; `gpt-6.2-astra`; `gpt-6.2-astra-pro`; `gpt-5.6-sol`; `gpt-5.6` and `gpt-5.2-codex` (deprecated); `gpt-6.1-sol`; `gpt-6-astra` | `https://api.openai.com/v1`; [OpenAI models](https://developers.openai.com/api/docs/models) | `GET /models`, bearer token |
| `openai-codex` | `gpt-6.2-sol` (default); `gpt-6.2-astra`; `gpt-6.1-sol`; `gpt-6.1-terra`; `gpt-6-astra`; `gpt-6-luna`; `gpt-5.2-codex` and `gpt-5-codex` (retired) | Responses API; [Codex models](https://learn.chatgpt.com/docs/models); [deprecations](https://developers.openai.com/api/docs/deprecations) | OAuth catalog is service-managed |
| `anthropic` | `claude-sonnet-5`; `claude-fable-5-2`; `claude-fable-5-1`; `claude-sonnet-5-5`; `claude-opus-5-5`; `claude-haiku-4-5-20251001` | `https://api.anthropic.com`; [Claude models](https://platform.claude.com/docs/en/about-claude/models/overview) | Anthropic models API, `x-api-key` |
| `gemini` | `gemini-3.8-flash` (default); `gemini-4-carbon`; `gemini-4-neon`; `gemini-4-hydrogen`; `gemini-4-argon` and `gemini-3.5-flash` (deprecated); `gemini-3.1-pro-preview`; `gemini-3.1-flash-lite` | Google Generative Language API; [Gemini models](https://ai.google.dev/gemini-api/docs/models) | `v1beta/models?key=...` |
| `qwen` | `qwen4-max` (default); `qwen4-35b-a3b`; `qwen3.7-plus`; `qwen3.8-max`; `qwen3.7-max`; `qwen3.6-flash` | China `dashscope.aliyuncs.com`, international `dashscope-intl.aliyuncs.com`, US `dashscope-us.aliyuncs.com`; [Model Studio models](https://help.aliyun.com/en/model-studio/models) | regional `GET /compatible-mode/v1/models` |
| `openrouter` | dynamic `vendor/model` IDs; catalog rows include `openrouter/auto`, `openrouter/auto-code`, late-2026 frontier models, and `:free` ids including `recursive/flint-v1.1:free`, `scaledown/toolcall:free`, `baidu/ernie-5.5-flash-preview:free`, and `particle-ai/particle-1:free` | `https://openrouter.ai/api/v1`; [model catalog](https://openrouter.ai/docs/guides/overview/models) | public `GET /models`; response `model` identifies router-selected model |
| `xai` | `grok-4.20-0309-reasoning` (catalog id `xai/grok-4.20`); `grok-4.20-0309-non-reasoning` (catalog id `xai/grok-4.20-non-reasoning-latest`); `grok-4.7` | `https://api.x.ai/v1`; [xAI models](https://docs.x.ai/developers/models) | `GET /models`, API key or Grok subscription OAuth bearer |
| `glm` / `zai` | `glm-5.4` (default); `glm-5.3`; `glm-5.2`; `glm-5` | global `api.z.ai`, China `open.bigmodel.cn`; [GLM-5](https://docs.z.ai/guides/llm/glm-5), [GLM-5.2](https://docs.bigmodel.cn/cn/guide/models/text/glm-5.2) | regional `GET /models` |
| `bedrock` | `anthropic.claude-sonnet-5`; `anthropic.claude-fable-5-2`; `anthropic.claude-opus-4-8`; Haiku 4.5 regional ID | AWS Converse; [model/API compatibility](https://docs.aws.amazon.com/bedrock/latest/userguide/models-api-compatibility.html) | AWS regional catalog; invocation uses Converse/ConverseStream |
| `copilot` | `gpt-5.4`; `gpt-5.3-codex`; `claude-sonnet-4.6` | GitHub Copilot service; [supported models](https://docs.github.com/en/copilot/reference/ai-models/supported-models) | login disabled; see Login methods |
| `ollama` | installed model tags | default `http://localhost:11434`; [list models](https://docs.ollama.com/api/tags) | unauthenticated `GET /api/tags` locally |
| `llamacpp` | server-loaded model ID | default `http://localhost:8080/v1`; [llama.cpp server](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) | `GET /v1/models`; capabilities depend on template/server flags |
| `vllm` | server-loaded model ID | default `http://localhost:8000/v1`; [vLLM OpenAI server](https://docs.vllm.ai/en/stable/serving/openai_compatible_server/) | `GET /v1/models`; tools depend on served model/parser |
| `tensvode` (`tv`) | server-loaded model ID | default `http://127.0.0.1:18080/v1`; sister Sylvode local runtime ([Tensvode](https://github.com/sylvode/tensvode)) | `GET /v1/models` (unauthenticated locally); streaming, native tools & JSON Schema FSM |
| `litellm` | proxy alias or upstream model ID | default `http://localhost:4000`; [LiteLLM proxy](https://docs.litellm.ai/) | `GET /v1/models`; upstream capabilities are route-dependent |
| `huggingface` | router model ID | `https://router.huggingface.co/v1`; [chat completion](https://huggingface.co/docs/inference-providers/en/tasks/chat-completion) | `GET /v1/models`, bearer token |
| `compatible` | endpoint-defined | configured OpenAI-compatible `/v1` base URL | `GET <base>/models`; capabilities are endpoint/model-dependent |

## Tensvode (`tv` / `tv-train`) — Sylvode Privacy Family Local Runtime

[Tensvode](https://github.com/sylvode/tensvode) (`tv` / `tv-train`) is OpenPRX's sister pure-Rust inference and training engine in the **Sylvode** product family, built specifically for **privacy-first and air-gapped AI**:

- **Zero Cloud Exposure**: `tensvode` is a built-in local provider (`default_provider = "tensvode"`, default endpoint `http://127.0.0.1:18080/v1`) that requires no API key on loopback and sends zero telemetry or user content outside the host.
- **Shared Rust Safety & Encryption Guarantees**: Like OpenPRX, Tensvode enforces workspace-wide `unsafe_code = "deny"`, `unwrap_used = "deny"`, and `expect_used = "deny"`, runs with zero vendor SDK build dependencies across Apple Silicon Metal, NVIDIA CUDA, Huawei Ascend CANN, AMD ROCm, Intel XMX, and CPU, and supports ChaCha20-Poly1305 AEAD encrypted NVMe KV persistence alongside `IsolationDomainId` multi-tenant KV partitioning.
- **Purpose-Built for Long-Running PRX Agent Loops**:
  - Real-time SSE streaming with incremental `delta.tool_calls`, `reasoning_content`, and full JSON Schema finite-state-machine (FSM) constrained decoding so local models emit schema-valid PRX tool arguments.
  - Sub-millisecond GPU Blit prefix snapshots (`99.8%` prefix KV cache reuse at 32K context) and multi-slot concurrent scheduling accelerate multi-turn coding sessions and parallel `sessions_spawn` / `spawn_batch` OS child processes.
- **Hybrid Tiering & Private Weight Evolution (`tv-train`)**: Configure `tensvode` either as your primary air-gapped provider or as a named local worker (`[agents.local_worker] provider = "tensvode"`) paired with a cloud planner. Verified OpenPRX trajectories and `auto-distill` lessons can be exported to `tv-train` for private local SFT/LoRA fine-tuning, keeping proprietary code and workflows strictly on-premise.

```sh
# Start local Tensvode server on loopback (port 18080 matches OpenPRX's default)
tv serve --model <path-to-gguf> --host 127.0.0.1 --port 18080

# Configure OpenPRX to use Tensvode natively
prx init --provider tensvode --model <served-model-id> --native-tools
prx chat
```

### Explicit Endpoint Override (`:18080` vs `:8080`) & J1 Model Identity Lock

OpenPRX defaults `tensvode` (`tv`) to `http://127.0.0.1:18080/v1`, whereas standalone `tv serve` defaults to port `8080` and falls back to the built-in `"tensvode-tier0"` (`backend: "tier0"`) demo backend if started without `--model`. To prevent silent misrouting or scoring against a demo/swapped model:

- **Endpoint Resolution Priority**: OpenPRX resolves the Tensvode `/v1` base URL in strict order and normalizes trailing `/v1` automatically (so `http://127.0.0.1:8080`, `http://127.0.0.1:8080/`, and `http://127.0.0.1:8080/v1` all address `http://127.0.0.1:8080/v1`):
  1. Explicit `api_url` / endpoint override in configuration (for example `api_url = "http://127.0.0.1:8080/v1"` or `"http://127.0.0.1:18080/v1"`).
  2. `PRX_TENSVODE_BASE_URL` environment variable.
  3. `TENSVODE_BASE_URL` environment variable.
  4. Built-in default `http://127.0.0.1:18080/v1`.
- **J1 Handshake Verification (`providers::tensvode::probe_tensvode_j1`)**:
  - Queries `<base_root>/health` (optional metadata) and `<base_v1>/models` (required discovery), recording an auditable `TensvodeJ1Receipt` with observed `model_id`, `backend`, `base_sha256`, `adapter_sha256`, `tokenizer_sha256`, `template_sha256`, `quantization`, `context_length`, and `is_demo_model`.
  - **Tier0 / Demo Rejection**: Any endpoint serving `tensvode-tier0`, a `demo*` / `mock*` model ID, `backend: "tier0"`, or `is_demo_model: true` is rejected (`demo_or_tier0_model_rejected`, `formal_scoring_allowed = false`) even when HTTP 200 succeeds.
  - **Digest Lock**: Any expected SHA-256 (`expected_base_sha256`, `expected_adapter_sha256`, `expected_tokenizer_sha256`, `expected_template_sha256`) that is missing or mismatched fails verification (`<field>_mismatch`), stopping formal runs if weights are swapped under the same model name.
  - **Liveness vs Formal Evaluation Separation**: `TensvodeProbeKind::Liveness` checks reachability and model discovery only and always sets `formal_scoring_allowed = false`. `TensvodeProbeKind::FormalEval` sets `formal_scoring_allowed = true` only after identity, digest, and any enabled deterministic semantic and `get_probe_token` tool-call probes pass.

```sh
# Target a `tv serve` instance listening on its default port 8080 without editing config
PRX_TENSVODE_BASE_URL=http://127.0.0.1:8080 prx chat
```

`xai` keeps the API-key path (`Authorization: Bearer` on `https://api.x.ai/v1`).
With no API key, a Grok subscription (SuperGrok or X Premium) signs in through
`prx auth login --provider xai` (browser PKCE on `127.0.0.1:56121`) or
`prx auth login --provider xai --device-code` (RFC 8628, for SSH and other
hosts without a browser). `prx init --interactive` offers the same choice.
The OAuth access token is refreshed automatically and is sent only to
`https://api.x.ai`. An explicit `api_key` overrides the subscription profile.
`prx init` is the setup command; there is no `onboard` command.

Release entries are onboarding defaults and model evidence within the adapter
ceiling; they do not grant credentials or transport support. Live discovery
also reads the active auth profile when `api_key` is absent, and custom
llama.cpp/vLLM/LiteLLM/Hugging Face/compatible base URLs are honored for model
discovery. Kimi Code's allowed set is the release catalog's active rows and
aliases, computed when the model is checked. A spelling outside that set is
refused, because the coding endpoint can silently accept or remap a mistype.
Other catalog providers do not reject an explicitly configured id the catalog
does not list: that selection stays unverified and runs with a warning.

Catalog lifecycle controls new selections: active and deprecated chat rows are
listed, with deprecated rows labeled with their replacement when one exists;
retired rows stay hidden. Ollama Cloud has no live model-list endpoint, so an
authenticated onboarding fallback uses the release rows and places `:cloud`
models before local-only ids.

## Allowlist derivation

For a provider the release catalog covers, the known model set is that
provider's active `api_model` values plus their aliases. PRX reads the set
from the embedded catalog at runtime. There is no separate hard-coded model
array for those providers.

Only Kimi Code rejects a configured model outside that set. Its endpoint can
return success for a model string it does not serve. Every other provider
keeps an explicitly configured unknown id on the unverified path: the resolver
marks it unverified and the call still runs, with a warning. Providers the
catalog does not cover have no catalog allowlist.

## Subscription billing

A catalog row may set `billing` to `subscription`. The field is optional;
omitted rows are per-token. A subscription row must not include a `pricing`
object. G6 admits the row and records no per-token charge. Admission logs
`subscription-billed, no per-token cost recorded`. The cost ledger status is
`subscription`, not `unknown_pricing` and not a zero-dollar usage row. The
settlement names the provider, the model, and the token counts, and it carries
no price. A turn and a decision attempt record
that same settlement. The decision attempt also reconciles its reserved hold
at zero micro-USD and does not write a priced row.
`prx doctor` and `prx providers test` show the same line.

Kimi Code, OpenAI Codex, and GitHub Copilot rows are subscription-billed.
xAI API rows keep their published token prices. A Grok subscription is an
OAuth sign-in for those priced API models, not a separate unpriced catalog
row. Other providers without a tariff stay unpriced until `[cost.prices]`
supplies one. An operator `[cost.prices]` entry always wins over the
subscription marker and is then billed as a token price.

## Capability contracts

- OpenAI-compatible providers support non-streaming and streaming text and
  preserve provider reasoning fields where the upstream format exposes them.
  Tool and vision support remains model/endpoint dependent.
- Anthropic uses native tool blocks and preserves thinking blocks across tool
  loops. See [extended thinking](https://platform.claude.com/docs/en/build-with-claude/extended-thinking).
  Both streaming and non-streaming requests carry tools.
  Prompt caching places at most four `cache_control` breakpoints per request:
  the last tool, the system prompt (when over 3 KB), the end of the replayed
  history (the message before the live user message), and the last message.
  The history-end breakpoint applies only when the conversation has more than
  four non-system messages and a live user message follows at least one earlier
  message. A prefix below the provider's minimum cacheable length is not cached
  and adds no cost.
- OpenRouter sends `cache_control` only for models whose id starts with
  `anthropic/`; other models get the same request as before, with no marks.
  The marks use the same rule as the native Anthropic provider, at most three
  per request: the system message (when over 3 KB) and the two conversation
  breakpoints (the end of the replayed history and the last message). Plain-text
  messages and tool results are marked, in array form, so a turn that ends with
  a tool result keeps its last-message mark; a breakpoint on an assistant
  tool-call message without text moves to the nearest earlier message that can
  carry it. Both streaming and
  non-streaming requests carry the marks. Tools are unchanged.
- OpenAI (direct) sends native `tools` with `tool_choice: "auto"` and parses
  streamed `tool_calls` deltas. Both the system-prompt and full-history streaming
  entry points use this transport and retain the selected model settings.
  Both streaming and non-streaming requests carry tools.
- Gemini sends native `functionDeclarations`, parses `functionCall`, sends
  `functionResponse` on the next turn, and converts validated image markers to
  Gemini `inlineData`. Gemini 3.x `thoughtSignature` values are retained across
  tool loops. Both streaming and non-streaming requests carry tools.
- Bedrock uses Converse/ConverseStream native content and tool blocks.
- Ollama uses its native chat/tool schema. llama.cpp, vLLM, LiteLLM, Hugging
  Face, and custom endpoints use the OpenAI-compatible adapter.
- OpenAI-compatible calls have a ten-second connection timeout but no
  whole-response deadline, in both buffered and streaming modes: a queued local
  request or healthy generation may run for hours unless it falls silent: a
  call that sends no byte for `[reliability] provider_stall_secs` (a buffered
  call that has not answered within it) is ended and retried as a timeout
  (see [configuration](configuration.md)).
- A transport error fails the current attempt explicitly. Responses API
  fallback is attempted only after an HTTP 404 proves that Chat Completions is
  unavailable; an ambiguous disconnect is never replayed through another API.
- Streaming retries are allowed only before any text, reasoning, or tool-call
  chunk has been emitted. After model output starts, an interruption fails the
  turn explicitly instead of replaying the request and risking duplicated text
  or tool side effects.
- Capability checks are request-mode-specific. Reliable failover exposes only
  the intersection supported by every candidate, so a fallback cannot silently
  invalidate a tool or vision request.

## Model descriptors and the resolver

PRX describes each `(provider, model)` pair with a typed descriptor: which
operations the model executes (`chat`, `embedding`, `decision_endpoint`,
`rerank`, `image_generation`, `audio_generation`, `video_generation`), which
chat features it has (`native_tools`, `vision_input`, `streaming`,
`structured_output`), and the tool dialects it speaks. Every fact is
`supported`, `unsupported` or `unverified`; an unverified fact never counts as
support. Evidence uses this precedence:

1. **The adapter table.** What the provider family's adapter can put on the
   wire at all. It is the upper bound: nothing can make an operation without an
   adapter executable. In this release chat has an adapter everywhere,
   embeddings only for `openai`, `openrouter` and `custom:` endpoints, and the
   decision endpoint, rerank and media generation have none.
2. **Negative discovery evidence.** `prx models refresh` and onboarding keep
   what a provider's model list says about each model (OpenRouter
   `architecture` and `supported_parameters`, Gemini
   `supportedGenerationMethods`). A provider record that rules out an
   operation or feature cannot be lifted by local configuration.
3. **Operator declarations** in `[[providers.models]]` (see
   [configuration.md](configuration.md#provider-model-descriptors)) override
   positive or absent discovery facts and release-catalog facts. They also set
   tool dialects where the adapter reads them.
4. **Positive discovery evidence.** A current provider record outranks the
   release baseline when no operator declaration settles the fact.
5. **The embedded release catalog.** `catalog/models.json` supplies the offline
   baseline and carries its release revision in descriptor provenance. A model
   absent from every evidence source is known by id only and remains
   unverified.

The resolver checks a selection against its descriptor before any provider is
constructed, so a refusal sends nothing: provider, then model, then
operation, then features, then dialects, and the credential last. A credential
is referenced, never copied, and is released only to the provider identity it
was issued for (the root `api_key`, `api_url` and `reliability.api_keys`
together, to the configured default provider). A model that is only
unverified keeps running when it is already selected, with a warning. A new
durable selection the operator makes accepts it too, marked unverified; a new
durable selection a model makes (an agent tool) refuses it until it is
declared or its metadata confirms it. A `hint:<route>` model is checked as
the `[[model_routes]]` destination it names, everywhere; an unknown hint, a
route whose model is itself a hint, and an empty hint or one containing
whitespace are refused. A configuration fails to load when two routes share a
hint or a route's `hint` contains whitespace (the router compares hints
exactly while the checks trim, so such a hint is selected unreliably). Hints
route in `prx chat` (including `--message` and `prx go --message`), cron and xin agent
jobs, gateway and channel turns, `delegate`, and `sessions_spawn` in task or
process mode. Each turn builds the selected route's provider, model and
credential together. A process worker checks the sealed route against its
pinned configuration before it sends a request. A direct-model override under
a routed parent uses the selected provider's connection: a named agent's own
credential stays with that agent, while a root child uses the root connection.
At routed-surface startup, each non-default route is resolved and built
independently. A refused or unbuildable route is skipped with a warning rather
than disabling the default or another route; selecting its `hint:` returns the
retained refusal without sending a provider request.

A root connection may configure an `api_url` or rotation keys without an
inline `api_key`. That is still an owner-bound Root selection: construction
asks the configured provider's own credential store for the missing primary
key, while the root URL and rotation material remain attached to that same
provider identity. A route with its own key is a separate credential and does
not inherit the root URL or root rotation keys. Each route is resolved and
built independently, so a refused route is retained as that hint's refusal and
does not disable the default provider or another route.

For the configured default provider the credential is chosen in this order:
any root connection material (the inline `api_key`, rotation keys, or an
`api_url`), then the credential reference `cred-<provider>` that
`prx providers credential set <provider>` stores under its default name (it
must be owned by that provider), then the provider's own credential store. An
unreadable credential store is logged as a warning and the provider's own store
is used.

Where the resolver runs. Every surface resolves before it builds a provider,
so a refusal sends nothing and names the model, the provider (URL userinfo
redacted), the evidence and the fix:

| Surface | What is resolved | Policy |
| --- | --- | --- |
| `prx chat` startup (every mode, including `--message` and `prx go`), `/model`, `/provider`; each `[[model_routes]]` destination is retained as either a ready route or a named refusal | chat | invocation |
| channel runtime start-up, channel `/model` (the route is left unchanged on a refusal); under the daemon, every hot reload that changes the default provider or model, the provider tables or the routes restarts the channel runtime, which resolves again, so a reload to a model that cannot chat is refused and the previous configuration stays active. A standalone `prx channels start` applies such changes only on restart | chat | invocation |
| gateway start-up and each configuration generation (a refused default rejects the generation; the previous one stays active) | chat | invocation |
| `delegate`, `sessions_spawn` (task and process workers) | chat | invocation |
| the internal agent engine (cron and xin agent jobs, skill evaluation): the selection and every configured `[[model_routes]]` destination, retained as ready or refused once per run | chat | invocation |
| the evolution judge: judges with the resolved default model (the route destination for a `hint:`). A default that cannot be resolved or built leaves only the deterministic mock scorer, which sends nothing: its verdict is a deferral in every mode — a proposed Auto-mode change is not written — and the `evolution_judge` health component and a warning say so. A model judge whose call fails, whose reply is not a score, or that does not answer within `[self_system] evolution_judge_timeout_secs` (default 180) is deferred the same way (`judge_failed`). Evolution changes are written only after an accepted verdict; a deferred cycle is logged as `deferred` (see [evolution](evolution.md#judge-verdicts)). | chat | invocation |
| memory embedders and `[[embedding_routes]]` (a refused embedder falls back to keyword recall) | embeddings | invocation |
| `prx init` quick setup and the interactive wizard; `POST /api/config` (and the Console) when the default changes | chat | operator |
| the agent `gateway` tool's `config.patch` (default, routes, agent bindings, embedding routes it changes) | chat / embeddings | model-made durable |
| the agent `cron` tool: a job's `model` on `add` and on `update`/`patch` (checked on the default provider; nothing is written on a refusal) | chat | model-made durable |

"Invocation" runs an id-only model with a warning. "Operator" is a durable
choice the operator makes: it refuses only a model the evidence rules out
(for example a decision-only model, or a model another provider's prefix
names) and accepts an id-only model marked unverified. Quick setup reads PRX's
embedded release models for the provider, and `POST /api/config` answers with a `warning`
field. "Model-made durable" refuses an id-only model until it is declared in
`[[providers.models]]` or confirmed by catalog metadata. At an effective
autonomy level of `Full` (the default), `config.patch` edits
`[[providers.models]]`, `[[providers.tool_dialects]]` and `[decision_engine]`
through the configuration transaction like any other key. Below `Full` it
does not change them: any patch whose result differs from them — an
addition, an edit, or a deletion through `null` on the table or a parent
key — is refused. `prx doctor` and
`prx models list` report how the configured default resolves. The `prx
agent` command's own selection is resolved when the agent loop is
restructured.

`/models <name>` in a channel keeps a spelling that selects another regional
endpoint (`/models qwen-us` is the US endpoint, not `qwen`) and never accepts
a URL. `local` and `none` are PRX's own embedders and always resolve; any
spelling of `openai` or `openrouter` builds its embedder, and a `custom:`
embedder is addressed at the URL its provider identity names.

**Model fallbacks on a declaring endpoint.** When a provider chain is built
from a resolved model (`create_provider_for`), each
`reliability.model_fallbacks` entry for that model is resolved too: it must
run the same request, and on an endpoint that reads dialect declarations
(`custom:`, vLLM, llama.cpp, LM Studio, LiteLLM) it must speak the same
tool dialect as the primary. Otherwise the chain is not built:

```
model fallback 'model-b' of 'model-a' on provider 'custom:http://127.0.0.1:8080/v1' speaks tool-schema dialect 'raw' and tool-call dialect 'Native', but 'model-a' speaks 'no_root_combinators' and 'Native'; one provider chain enforces one tool contract, so declare the same dialects for both or remove the fallback
```

Fix: declare the fallback's dialect (`[[providers.models]]` `model =
"model-b"` `tool_schema_dialect = "no_root_combinators"`), or move it off the
primary's `model_fallbacks`. Chat, CLI/cron/xin, channels, gateway, workers,
spawned children and the evolution judge all construct through the resolved
model factory, so the same configuration is refused on every entrypoint before
transport. Routed providers construct the default and every `hint:` destination
from separate resolved selections; two hints that name the same provider still
keep their own credential, model facts and fallback admission. A bad
non-default destination does not stop startup: its hint retains that exact
refusal and returns it if selected. The CLI `--model hint:<name>` path and a
channel `/models <provider>` switch while that hint is selected preserve the
same route-named refusal text.

At failover time, every fallback pair is checked against the primary turn's
admission facts before a request is sent. While a spend ceiling is configured, a fallback needs a valid cost entry
(except the existing local Ollama zero-cost case); without a ceiling an
unpriced fallback is admitted. A turn that published
native tools skips any fallback whose exact model lacks verified native-tool
support. A rate-limited primary therefore cannot move the request onto an
unpriced or tool-less fallback.

## Custom endpoint key and pricing

`prx init --provider custom:<url> --model <model> --native-tools --from-stdin`
(`https://example.invalid/v1` as the URL) stores the key from standard input
as the root connection `api_key`, which the resolver releases to the configured
default provider (see the credential order above). A `custom:<url>` provider
has no catalog name, so no `cred-<name>` reference exists for it; the key is
written encrypted with the rest of the configuration (`secrets.encrypt`, the
default) in the same init generation, so a key that cannot be stored leaves
nothing written. It is never written in plaintext, logged or echoed in an
error. For a catalog provider `--from-stdin` still stores `cred-<name>` in the
encrypted provider-reference store; if that store step fails after the files
were written, the error names the directory and what remains. `--from-env VAR`
sets the same root `api_key`.

The endpoint's models have no catalog price. With no spend ceiling configured
they run and their cost is not tracked; add `[cost.prices."<model>"]` (see
[`[cost.prices]` keys](configuration.md#costprices-keys)) to record cost, which
is required once a cost limit is set.

## Retries for rate limits and overload

A rate limit or an overload is a reason to wait, never a reason to fail.
An HTTP 429 that is not a billing or quota error, and an overload (HTTP 502,
503, 504 or 529, or an overloaded error body such as `overloaded_error`), are
waited out until the provider answers, the turn is cancelled or the total
wait limit (600 s by default) is reached, one bounded wait at a time.

- **The wait.** A positive `Retry-After` up to
  `[reliability] provider_stall_secs` (120 s by default) is honored exactly,
  plus a small additive spread. Without one, or with `Retry-After: 0`, the
  waits are 2, 6, 15, 30 and 60 seconds, then 60 seconds each time, with the
  same spread, never longer than `provider_stall_secs`. The number of
  retries is not counted.
- **A longer `Retry-After`** is not waited for: that candidate is given up
  for this request, with one log line and one operator line
  `<provider>/<model>: the provider is rate limited or overloaded and asked to
  wait <n> s, longer than the <limit> s limit; giving up this model for this
  request`, and the next candidate is tried. When none is left, the request
  fails with an error that names the condition and the requested wait. With
  `provider_stall_secs = 0` every `Retry-After` is honored, however long.
- **With a fallback candidate.** While another candidate can take the request,
  a rate limit or overload gets at most two short retries (2 and 6 seconds),
  and only when no `Retry-After` above 6 seconds came; otherwise the chain
  fails over at once. When the chain ends without an answer and a candidate
  failed this way, the chain waits for the earliest of those candidates'
  cool-downs and runs another pass over the ones whose cool-down has ended.
  Candidates that failed for another reason (authentication, a bad request)
  are not tried again.
- **The only candidate left** is retried in place without a count.
- **Open circuit.** When the only candidate left has an open circuit, the
  request waits for the probe time and probes, instead of failing.
- **Failures that waiting cannot fix still fail at once:** billing and quota
  429s, authentication, bad requests, context overflow.
- **Retries off.** `provider_retries = 0` still means one attempt per
  candidate and no later pass.
- **Total wait limit.** One request waits at most 600 seconds in all by
  default, then fails with `provider wait limit of 600 s reached (operator
  setting reliability.provider_wait_max_secs)` and the last failure; `0`
  sets no limit. See `reliability.provider_wait_max_secs` in the
  configuration reference.

Other retryable errors (timeouts, connection failures, other 5xx) use the
configured `max_retries`. Each kind is counted on its own on a candidate. When
all candidates fail, the error starts with "All providers/models failed" and
says that the failure applies to that model request only; earlier requests in
the same turn are not affected. Each failed attempt is listed as
`attempt <n>`; after a long wait only the 16 most recent failed attempts of
each candidate are listed, with a count of the earlier ones.

Every wait is shown when it starts, with its class, the retry number, its
length and its end time in UTC and local time. Outside the TUI that is one
stderr line, and a wait longer than a minute adds a "still waiting, N s left"
line at 60, 120, 240 seconds and so on. The wait ends at once when the turn is
cancelled, holds no lock and does not count as provider silence for the stall
watch; only the responses themselves reach the circuit breaker.

## Streaming failure rules

A streamed reply is used only if it ended the way the provider's protocol says
a finished reply ends. Otherwise the turn fails with the cause, and **no tool
call from that reply is run**. A call PRX cannot confirm as finished never
runs as `{}`.

- **Anthropic.** A reply fails if:
  - it ends without `message_stop`;
  - it carries an in-stream `event: error` (for example `overloaded_error`);
  - its last block is a `tool_use` and the `stop_reason` is anything other
    than `tool_use`, `end_turn` or `stop_sequence` (for example
    `max_tokens`, `model_context_window_exceeded`, `refusal`, `pause_turn`);
  - its last block is a `tool_use` and it ends with no `stop_reason` at all.
- **OpenAI and OpenAI-compatible (including Copilot and OpenRouter).**
  - A reply fails if it:
    - ends without `[DONE]` while a call is still buffered;
    - on direct OpenAI, ends without `[DONE]` and without a `finish_reason`
      (OpenAI-compatible endpoints accept such a text-only reply);
    - carries an in-stream `{"error": ...}` object;
    - ends with `finish_reason: length` while a call is buffered.
  - `finish_reason: content_filter` fails the reply:
    - always on direct OpenAI;
    - on OpenAI-compatible endpoints only while a call is buffered. A
      text-only filtered answer ends as a cut answer.
  - A call that got its name but no argument bytes fails the reply unless
    `finish_reason: tool_calls` confirms it. That covers `stop`, other finish
    reasons, and `[DONE]` with no `finish_reason`.
  - Complete calls ended by `stop`, or by `[DONE]` without a `finish_reason`,
    are delivered.
  - A direct OpenAI reply that has a `finish_reason` and no call buffered is
    complete even if the server omits `[DONE]`.
  - A streamed tool-call index above 128 fails the reply.
- **In the tool loop.** A call whose arguments are not a complete JSON object
  (cut-off JSON, or a non-object value such as `[1]`) is never run. The model
  gets an error result on the same call id that says the call was not run and
  why. The call is kept in the transcript with `{}` as its arguments.
- **After output, no replay.** A streaming failure after any text, reasoning
  or tool-call chunk is never retried, compacted or replayed, whatever its
  message says. Before any output, the usual retries and fallbacks apply.
  Exceptions: a content-filter stop reported in the stream
  (`finish_reason: content_filter`, or an in-stream error with code/type
  `content_filter`/`content_policy_violation`) and a tool-call index over the
  limit are not retried on the same provider, but the next fallback candidate
  is still tried. A filter refusal returned as an HTTP 400 is an ordinary
  non-retryable error, and vendor finish reasons such as GLM `sensitive` or
  DashScope `data_inspection_failed` are not filter stops.
- **No whole-request deadline.** Every provider client (OpenAI, Anthropic,
  OpenRouter, Gemini, Copilot, Bedrock, Ollama, OpenAI Codex and
  OpenAI-compatible endpoints), buffered or streaming, uses a ten-second
  connection timeout and no whole-response deadline. A dead connection is
  ended by TCP keepalive. `[reliability] provider_read_timeout_secs`, unset by
  default, adds a read timeout for operators who know their endpoint.
- **Silent calls.** `[reliability] provider_stall_secs` (120 s by default,
  `0` = off) ends a call that sends nothing with a retryable timeout: a
  streamed response that has sent at least two keep-alives (SSE comment
  lines, Anthropic `event: ping`) after that much silence, or four times its
  longest pause if that is longer; an SSE response without that cadence
  after that much silence since its last byte (or since its headers when no
  byte came); a streamed call whose response headers have not arrived that
  long after the call started; and a buffered call that has not answered
  that long after it started. Before any output the round is retried in
  place, then on the next fallback candidate, then by the agent loop's
  network retries, each shown as a retry line with class `timeout`. After
  output the no-replay rule above applies. Ollama calls, and Bedrock and
  Ollama bodies (no keep-alive form), are never ended this way, and a
  rate-limit or `Retry-After` wait is never measured (it is capped instead;
  see the next section). Keep-alives are not content: an SSE response that
  has delivered no content line (only blank lines, comment lines such as
  OpenRouter's `: OPENROUTER PROCESSING`, or Anthropic pings) that long after
  its headers is ended the same way, with the line `<provider>: only
  keep-alives and no content from the provider for <n> s; call ended,
  retrying`. Once content has arrived, the silence rules above apply. OpenAI Codex keeps its
  own idle timeout for its body,
  `[runtime] codex_stream_idle_timeout_secs` (45 s by default), classified as
  a timeout too.
- **Silence notices.** After `[reliability] provider_silence_notice_secs`
  (60 s by default) without a byte, and again at doubling intervals, the
  operator sees a line like
  `<provider>: no data from the provider for <n> s; still waiting`; for a
  buffered call the time counts from the request. A notice ends nothing.
- **Abandoned streams.** When a turn is abandoned (cancelled, or ended for
  another reason), the streaming task stops and its connection is closed on
  Anthropic, OpenAI, OpenAI-compatible, Copilot, OpenRouter, Gemini, Ollama
  and Bedrock (the last three once the response headers have arrived),
  directly or behind the retry/fallback wrapper. OpenAI Codex streams are not
  covered by this rule (a Codex stream's wait for response headers has no
  bound and is not released when the turn is abandoned; its body is bounded by
  an idle timeout, 45 s by default).

## Tool-schema dialects

A provider declares which rewrite of the published tool schemas it puts on the
wire, and the same declaration decides which document a model's tool call is
validated against — a constraint the provider strips is never enforced against
a model that was never shown it. `ToolSchemaDialect` names the rewrite:

| Dialect | Wire document |
| --- | --- |
| `raw` | The published document, byte for byte. |
| `gemini` | `SchemaCleanr::clean_for_gemini`. |
| `anthropic` | `SchemaCleanr::clean_for_anthropic` (`$ref`/`$defs`/`definitions`). |
| `no_root_combinators` | Root `allOf` of plain object fragments merged into the root; nested combinators untouched; every other root combinator refused. |

`no_root_combinators` is for endpoints that reject `allOf`, `anyOf` or `oneOf`
at the top level of a tool schema. PRX writes those keywords to express two
kinds of rule: a requirement conditional on an `action` discriminator, and a
choice between alternative required sets. Neither has a lossless expression as
a single object — merging the branches would require every branch's fields at
once, and dropping the keyword would require none of them. Rather than reshape
the contract or quietly omit the tool, the request fails before transport with
one diagnostic naming every refused tool and its keyword, the dialect, where
the dialect was declared and the configuration that would fix it (see
[Refused tools and how to exclude them](#refused-tools-and-how-to-exclude-them)).
On a current build roughly a third of the published tools are refused this way
on such an endpoint; the rest lower or pass through unchanged. Fail-closed is
the operator's decision: the rules are not carried into
prompt-visible descriptions to keep the tools available.

**What "merged losslessly" means, exactly.** The same document is enforced
against the model's answer, so a merge that is even slightly more permissive
than the published contract is PRX enforcing less than the tool author wrote.
A root `allOf` is merged only when *every* member is a plain object fragment:

- its keys are a subset of `type`, `properties`, `required`, `description`,
  `title` — an allowlist, so an unforeseen keyword refuses rather than being
  dropped;
- apart from the pure annotations `$comment`, `examples`, `default`,
  `deprecated`, `readOnly` and `writeOnly`, which constrain nothing and are
  dropped from the member (never hoisted onto the root) — only that member's
  prompt hint is lost, and what PRX enforces is unchanged. `$id`, `$schema`,
  `$anchor`, `$dynamicAnchor` and `$vocabulary` are not annotations (they
  rebase references or switch what the keywords mean) and stay refused;
- its `properties`, if present, is an object and its `required`, if present,
  is an array; a member of any other shape is refused rather than skipped;
- its `type` is absent or exactly `object`, and so is the root's (a member's
  `object` is carried into a root that declared none);
- it declares no `additionalProperties`, or declares literally `true`, which
  constrains nothing;
- no property name is declared differently in two members, or in a member and
  the root.

The merged document is the union of `properties` and the union of `required`
— `required` only ever grows, so no requirement can be dropped — and its
`additionalProperties` is the root's, untouched. A member's
`additionalProperties` is never hoisted: it is scoped to that member's own
`properties`, so carrying it over the union would admit exactly the names the
member forbade. For the same reason, a merge that widens the `properties` of a
root which declares `additionalProperties` is refused as well. Everything else
— `if`/`then`/`else`, `not`, a nested combinator, `$ref`, `$defs`, `enum`,
`const`, a bound, a non-object member type, a conflicting property — is
refused, naming the keyword. This matters beyond PRX's own tools: an MCP
server's `inputSchema` is forwarded verbatim into the tool contract, so the
shapes that reach this pass are not all ones PRX authored.

**The default is `raw`, for every endpoint, including `custom:<url>`.** PRX
cannot know what an arbitrary endpoint accepts, a URL is not evidence, and a
"conservative" default that lowered everything would also relax PRX's own
argument validation across the fleet. An operator declares a different dialect
per provider, or per `(provider, model)`, in `[[providers.tool_dialects]]`:

```toml
[[providers.tool_dialects]]
provider    = "custom:http://127.0.0.1:8080/v1"  # as in default_provider / fallback_providers / --provider
model       = "incoai/Qwen3.8-27B-Splash"        # optional; omitted = every model of this provider
tool_schema = "no_root_combinators"              # optional: "raw" | "no_root_combinators"
tool_call   = "xml_function_tags"                # optional: "native" | "xml_function_tags"; entries without `model` only
```

| Field | Values | Meaning |
| --- | --- | --- |
| `provider` | a `custom:<http(s) url>` endpoint, or `vllm`, `llamacpp`, `lmstudio`, `litellm` (any alias) | The provider identity the entry applies to. |
| `model` | a model id, optional | Only that model (ASCII case ignored); omitted means every model. |
| `tool_schema` | `raw` (default), `no_root_combinators` | The dialect tool schemas are put on the wire in, and validated against. |
| `tool_call` | `native` (default), `xml_function_tags` | Whether `<function=NAME>{json}</function>` in the content is read as a tool call. |

- **Scope.** Only providers whose constructor reads the declaration accept an
  entry: a `custom:<url>` OpenAI-compatible endpoint, and the four catalog
  entries that address an OpenAI-compatible server the operator runs. Any
  other provider — `gemini`, `anthropic`, `anthropic-custom:<url>`, a hosted
  catalog vendor, a `wasm:` provider, an unknown name — is refused at load
  with an error naming the entry, rather than accepted and ignored.
- **Identity, not spelling.** An entry matches the provider the way credential
  scoping does (C1's canonical identity): `custom:http://h:8080/v1`,
  `CUSTOM:http://H:8080/v1/` and a padded spelling are one endpoint; a
  different scheme, port or path is another; `v-llm` is `vllm`. A catalog
  entry is keyed by its name, whatever `api_url` points it at.
- **Most specific wins.** A model entry overrides the provider-wide entry for
  that model, so `tool_schema = "raw"` on one model pins it back to the
  published document under a provider-wide `no_root_combinators`.
- **Refused at load, never "last wins":** two entries for the same identity and
  model; an entry with neither `tool_schema` nor `tool_call`; an empty
  `provider` or `model`; `tool_call` on an entry with `model` (the response
  parser cannot tell models apart, so a per-model grammar would silently apply
  to every model of the endpoint); and any other value, including `gemini` and
  `anthropic` — those name a provider family's fixed rewrite, and declaring one
  for a single model would validate that model's calls against less than it
  was shown.
- **Hot reload.** The declarations are part of the configuration generation
  providers are rebuilt from, so an edited entry applies to providers built
  after the reload, like every other provider setting. The long-lived channel
  `image` tool resolves the provider and model catalog owned by the invoking
  generation; `sessions_spawn` uses the child provider binding admitted for
  that invocation. Provider, model, temperature, credential and capability
  declarations therefore move together after a reload.
- **Consequence of `no_root_combinators`.** Tools whose published contract uses
  a conditional or alternative root combinator are refused on that endpoint,
  and a request that includes any of them fails before transport, naming every
  one of them, the keyword and the entry: ``Declared by: `[[providers.tool_dialects]]`
  (provider '…', every model)``. See
  [Refused tools and how to exclude them](#refused-tools-and-how-to-exclude-them).
  Exclusion is by exact published tool name, and an MCP server can publish a
  new tool at runtime (`list_changed`), so a tool it adds later can start
  failing turns on that endpoint until it is excluded too.
- **One file owns the table.** Declare every entry in `config.toml` or in a
  single `config.d/` fragment. A fragment's array would replace the main
  file's wholesale, so two files declaring the table is a load error naming
  both, not a silent last-file-wins.
- **An entry nothing uses** (not the default provider, a fallback, a model
  route, a router model or an agent) still loads, with a warning naming the
  entry: it is usually a mistyped port or path.
- **Nested credentials in diagnostic text.** The shared secret scanner reads
  pair headers independently of their values, so a plain outer pair such as
  `failed: cause: token=value` cannot hide the inner credential. Names and
  separators stay visible; credential values are replaced at any nesting
  depth, with bare or quoted names and values. URL userinfo and credential
  query parameters are detected before pairs, including percent-encoded
  parameter names, even through plain `redact_secrets`. Noncredential query
  values remain visible there. Provider diagnostic rendering additionally
  masks every URL query value and fragment through `redact_provider_text`.
- **Secrets in the URL.** A `custom:` URL may carry `user:password@`. The
  table then holds that credential, exactly as `default_provider` does. The
  real URL is used only to reach the endpoint. PRX redacts the userinfo, as
  `custom:http://[redacted]@host/v1`, in the places listed below. What is
  guaranteed:
  - A provider label on its own (every chain member name, config value and
    tool output below) is redacted whenever the URL parser the transport
    uses reads a user name or a password from it, whatever the password
    holds and however the separator is spelled (`http://`, `http:/`,
    `http:`, `http:\\`, `http:\`, extra slashes, tab, LF or CR anywhere).
  - Free text (an error chain, an upstream error body, a log line, a hook or
    observer text) is scanned for every `scheme:` followed by the separators
    the parser accepts: for `http`, `https`, `ws`, `wss` and `ftp` any number
    of `/` or `\`, none included, and whatever follows them (whitespace too,
    so prose such as `https: see a@b` is redacted, the safe direction); for
    any other scheme (`postgres`, `redis`, `socks5`, …) at least two. Tab, LF
    and CR inside the scheme or the separator are skipped, and they also end
    the text before a URL, as does any character that cannot be part of a
    scheme (a URL glued to `502`, `1.`, `--` or `:` is found). The userinfo
    runs to the last `@` before the first `/`, `?` or `#`, and for a special
    scheme also `\` (a non-special scheme keeps `\` in its userinfo, as in
    `postgres://CORP\svc:pw@db`), but never into a later URL that carries its
    own userinfo. An authority written with `//` that does not parse (a `/`
    inside the password) is redacted through the last `@` before the next
    such URL. The scan never panics on any input, including non-ASCII text.

    What is tested: fixed tables (every spelling above, non-ASCII text around
    `:` and `@`, `\` in a non-special userinfo, glued schemes) and two seeded
    property tests. One generates 40,000 texts mixing credentialed URLs (all
    special spellings with and without the `custom:`/`anthropic-custom:`
    prefix, non-special schemes, empty and non-empty users including
    `CORP\svc`, passwords holding quotes, spaces, `@`, `:`, `/`, `\`, `?`,
    `#` and non-ASCII characters, hosts with ports, IPv6 and IDNA) with words,
    digits, punctuation, quotes, tab, LF, CR and non-ASCII text (three-byte
    East-Asian syllables, emoji, accented letters, typographic punctuation,
    NBSP). For every text, no
    password the parser reads survives, redacting twice changes nothing and
    no marker is doubled. The other runs 30,000 arbitrary strings built from
    the characters the scanner branches on and multibyte characters, and
    asserts that redaction never panics.

    Known limits of the free-text scan:
    - a scheme glued to a preceding letter is found only when it is written
      with at least two separators: two `/`, or, for a special scheme at the
      end of the glued word, any two of `/` and `\` (`xhttps://u:pw@h`,
      `xhttps:\\u:pw@h/`, `xhttps:/\u:pw@h/` and `completionshTTp` + line
      break + `S:\\u:pw@h` are redacted; `xhttp:/u:pw@h` is not, and
      neither is prose such as `news:alice@example.com`);
    - the password of a non-special URL (`redis`, `postgres`, …) that holds
      a special scheme followed by two or more `\` and a later `@`, such as
      `redis://u:ws:\\a@b@h`, is cut at that inner URL, so the part before
      it is printed. (A `/` always ends an authority, so no other inner URL
      can sit inside a password the parser reads.) A scheme word with a colon
      and no separators inside a password (`svc:k9-wss:Q…`), or `x:\\` in a
      non-special password, is not cut;
    - over-redaction: a URL with no path followed by text holding `@` before
      any `/`, `?` or `#`, on any later line, loses that text too (this is
      also what the parser reads); likewise a bare `http:`, `https:`, `ws:`,
      `wss:` or `ftp:` word in prose (`ftp: server refused login for
      anna@corp` becomes `ftp:[redacted]@corp`);
    - idempotence: redacting twice changes nothing on every tested text; in a
      rare shape where a URL's scheme starts inside the previous URL's
      authority, the second pass can redact more (never less).

    The scan runs in time linear in the text: the positions of `@` and of
    every authority terminator are indexed once, the scheme search looks at
    most 64 bytes back from a colon, and the conservative fallback does not
    parse an authority longer than 1 KiB (it treats it as unparseable, which
    only redacts more). A scaling test checks that four times the input
    costs at most eight times the time on the adversarial shapes, and that
    1 MB error bodies of every shape are sanitized promptly. The error
    sanitizer also scrubs at most the first 16 KiB of a text, since it
    prints only 200 characters, and an upstream error body is read into
    memory up to 64 KiB.

  The places:
  - this key's errors and warnings, the failover summary and every retry
    line, the warmup and observer log lines, and Prometheus labels;
  - channel replies; the `session_status`, `gateway`, `agents_list` and
    `delegate` tool output; the vision capability refusal;
  - hook payloads, WASM lifecycle hooks and the plugin event bus;
  - route, attempt and outcome records, usage records, and the
    `<provider>/<model>` sender or recipient of conversation events (a
    sender that is an identity, such as a webhook `reply_target`, is stored
    as given);
  - `prx status`, `GET /api/status`, `prx config show`, `GET /api/config`
    (including `memory.embedding_provider`), `prx doctor`, `prx init`,
    `prx models`, and the chat banner, status line, `/provider` and `/export`.

  **Still printed as configured:** saved chat session files (the label is
  read back on resume), WASM request middleware payloads, `agent.rs` and
  control-ladder traces, the heuristic router's logs and trace, the
  `sessions_spawn` provider-build error, DEBUG `provider=` lines in
  `delegate` and `sessions_spawn`, and `Unknown provider: …` for a label the
  factory cannot read. Records written by an earlier release are not
  rewritten. Prefer a credential in `api_key` over URL userinfo.

  **Pricing.** Usage records name the provider redacted. A `[cost].prices`
  key spelled with the credentials (`custom:http://u:pw@h/v1/model`) still
  prices that provider's spend: an exact key wins, otherwise the key whose
  redacted spelling matches. Two credentialed keys that redact to the same
  spelling (two accounts on one endpoint, same model) are a configuration
  error: the configuration does not load, reload or save, and the error names
  the key in its redacted form only. Should such a pair ever be reached at
  runtime anyway, the highest matching price is charged, so the spend always
  reaches the budget. Keep one key per endpoint and model, preferably without
  credentials (put them in `api_key`). The config API and
  `prx config show` show such a key with its userinfo redacted; posting it
  back unchanged keeps the stored key, and a redacted key that matches no
  stored key is refused. Every configured input, output, cache-write and
  cache-read price must be finite and nonnegative; invalid prices are refused
  at configuration validation rather than treated as free usage.
- **A declaration PRX suggests for such a provider** (after a refusal or an
  upstream rejection) prints it as `custom:http://<user>:<password>@host/v1`:
  write the provider exactly as in your configuration, credentials included,
  because a declaration matches by provider identity and a `[redacted]`
  label matches nothing.
- **`vllm`, `llamacpp`, `lmstudio`, `litellm` are one identity each**, whatever
  URL they reach: a `vllm` fallback built without the root `api_url` (so
  pointing at `localhost:8000`) shares the entry with a remote root `vllm`.

**Migration.** Each entry is the `(provider, model)` key plus two capability
fields of the per-(provider, model) capability descriptor, which will read this
table, emit one descriptor entry per row, and retire it; the value sets are
subsets of the descriptor's, so no semantic translation is needed.

`anthropic-custom:<url>` resolves to `anthropic`, matching the provider that
label constructs. A caller that knows the model — the chat driver — asks for
the dialect of the member and model that serve the request: an endpoint
answers its declaration for exactly that model, a router the dialect of the
destination the model routes to, a failover chain the dialect every
(member, model) pair that may serve it agrees on. A caller that does not know
the model gets the dialect every member and model would put on the wire, or
`raw` when they differ. Nothing ranks rewrites any more (`gemini` removes
keywords, `no_root_combinators` restructures the root; neither subsumes the
other): a declaration for one model of an endpoint no longer changes what
another model's turn is held to, and `raw`, the published document, is the
strict answer whenever no single rewrite is exact.

The internal agent engine (cron and xin agent jobs, skill evaluation) asks the provider
object, as `prx chat` does: each turn is validated against the dialect for the
model it requests, and after the call against the dialect of the chain member
that actually served it (a fallback across provider families is held to the
fallback's own rewrite). A declared `no_root_combinators` endpoint is
therefore validated against the merged document it was shown. The
`loop_enforcement_accepts_exactly_what_the_declared_wire_document_accepts`
test pins that the loop's dialect, the provider's dialect and the bytes an
endpoint actually receives are the same contract for a representative schema.

### Refused tools and how to exclude them

Fail-closed is **per request**: a turn whose offered tool slice contains even
one refused tool is not sent at all. The first unrouted turn of the
fullscreen chat offers the whole registry by design, so on a
`no_root_combinators` endpoint it is refused unless the tools are excluded.
On a current build these thirteen published tools carry a root conditional or
alternative and are refused:

`chat_profile_update`, `composio`, `cron`, `document_get_chunk`,
`document_ingest`, `gateway`, `mcp_call`, `memory_get`,
`nodes`, `proxy_config`, `skills_manage`, `subagents`, `xin`

(`tests/tool_schema_contract.rs` pins this list; a change is a finding either
way). MCP servers' `inputSchema`s are refused or lowered by the same rules.

The refusal is one error that lists every refused tool with its keyword
(`cron[allOf], memory_get[anyOf], …`) and then spells out the levers:

- **Every model:** `always_exclude = ["cron", "memory_get", …]` under
  `[tool_tiering]`.
- **One MCP alias** (`<prefix>__<server>__<tool>`): `deny_tools = ["<tool>"]`
  under `[mcp.servers.<server>]`. Tiering excludes whole tools, so it cannot
  remove a single alias of the MCP router; `deny_tools` does, for every model.
- **If the declaration is wrong** and the endpoint accepts root combinators:
  `tool_schema = "raw"` for that `(provider, model)`.

Limits: `[tool_tiering]` applies only on the paths that tier tools. Sub-agents
(`delegate`, `sessions_spawn`), session workers and `process_message` do not,
so they still refuse on such an endpoint (follow-up DIALECT-REACH).

**Never retried against the same provider.** The refusal is decided before
transport and is the same every time, so the reliability layer records it
once and moves on: no backoff, no second attempt, and not the
`reliability.api_keys` rotation instances of the same provider either. It
does fail over: a `fallback_providers` entry or a model fallback receives the
schema in its own dialect (an undeclared endpoint receives the published
document). The failover summary keeps the whole refusal; it is not clipped to
200 characters like upstream error bodies.

**What each surface reports.** The CLI, the REPL and the chat surfaces print
the whole refusal. An IM channel tells the user that the assistant's tool
configuration cannot be used with its AI service, that sending the message
again will not help, and gives the error ID; the tool list stays in the log
(failure class `tool_schema_refused`). The gateway webhook and the console
session API answer the authenticated caller with HTTP 500 and
`{"error": "tool_schema_refused", "tools": [...], "message": "..."}`, and log
the whole refusal.

**An undeclared endpoint that rejects a root combinator** answers with its own
400 or 422. When that body names `allOf`, `anyOf` or `oneOf` next to "tool"
or "schema", the error adds the declaration that would fix it:
``declare `[[providers.tool_dialects]]` provider = "…" model = "…" tool_schema = "no_root_combinators"``.
The hint changes no behaviour and PRX never infers the dialect from it.

## Textual tool-call grammars

Some chat templates answer a tool request with a textual grammar in the message
content — `<function=NAME>{json}</function>` is the Qwen/Llama spelling —
alongside, or instead of, the provider's native `tool_calls` array. Reading it
decides whether prose an endpoint produced becomes an executed tool call, so it
is a declared capability, not a courtesy.

**The default is off, fleet-wide.** `ToolCallDialect::Native`, which reads only
the native `tool_calls` array, applies to every endpoint unless an operator
declares `tool_call = "xml_function_tags"` for it in a provider-wide
`[[providers.tool_dialects]]` entry (see above). The grammar is read per
endpoint, not per model: the response parser does not know which model
produced a response, so a model-scoped `tool_call` entry is refused at load.

**Non-streaming turns only.** The declared grammar is read from buffered
responses. A streaming turn — the interactive chat surface streams — reads
only native `tool_calls`, and a `<function=…>` block in its text stays text:
nothing is executed, which is the fail-closed side. Reading it from a stream
would mean holding back text already destined for the screen until a block
closes; that is a separate follow-up (STREAM-XMLFN), not part of the native
streaming tool calls the direct providers now send.

**This changed the behaviour of every OpenAI-compatible endpoint.** The
`<function=` parser used to live unconditionally in the OpenAI-compatible
response path, so every label routed through it — including `custom:<url>` —
read that grammar out of prose without declaring it. They no longer do: an
endpoint that relied on the grammar now returns its content as text and
executes nothing until the dialect is declared for it. That is the fail-closed
direction, and it is the one user-visible regression of the change.

On a declared endpoint, a block that fails either check is reported rather than
skipped: exactly one redacted `tracing::warn!` per rejected block, naming the
provider, the tool and the reason. The checks are that the name is one this
request registered — a request that registered no tools has no such name, so
every block is rejected — and that the body parses as JSON. A rejected block is
never executed.

## Managing a model fallback

`prx providers add openai --fallback --model MODEL` plans an addition to
`reliability.model_fallbacks` for the current explicit default model. The change
applies directly; add `--dry-run` to print the plan only. The model list
is shared by the provider chain; it is not a provider-specific binding. Adding
the default provider does not duplicate it in `fallback_providers`. Each affected
provider/model pair must pass the normal capability and credential validation.
Remove the entry through the configuration transaction to roll back.

## Routing, fallback, and cost truth

Provider construction and availability checks use the same credential
resolver. A route receives only its own credential. Both streaming and
non-streaming execution retain ordered provider/model attempt traces, and the
successful attempt supplies final PRX provider/model attribution. If an
aggregator such as OpenRouter performs an additional internal fallback, its
response `model` is the authoritative upstream-model signal.

CLI `--provider` overrides and named delegates follow the same ownership rule:
the root `api_key` and `api_url` are reused only for the configured default
provider. A different provider resolves its route credential or active auth
profile unless the named delegate supplies an explicit `api_key`.

Static prices are recorded in the embedded release catalog only when the
provider publishes token prices for a stable model ID. Kimi Code catalog rows
are subscription-billed: G6 admits them and records no per-token charge
(`subscription-billed, no per-token cost recorded`). An operator `[cost.prices]`
entry still wins and is then billed as a token price. OpenRouter rows may reuse
the stable upstream tariff for recognized Anthropic, Google/Gemini, Moonshot,
OpenAI and xAI model IDs; other OpenRouter and proxy pricing remains dynamic
except for exact release rows with a published price. The release values are
checked against the providers' published pricing:
[Anthropic](https://platform.claude.com/docs/en/about-claude/pricing),
[Gemini](https://ai.google.dev/gemini-api/docs/pricing),
[xAI pricing](https://docs.x.ai/developers/pricing), and
[Moonshot/Kimi token tariffs](https://platform.kimi.ai/docs/pricing/chat)
(platform Kimi chat models, not Kimi Code).

A model with no price is admitted or refused according to whether a spend
ceiling applies to the turn. PRX sets no ceiling by default; one exists only
when the operator configures `[cost] daily_limit_usd` or `monthly_limit_usd`,
`[autonomy] max_cost_per_day_cents`, or a named agent's
`limits.max_cost_per_day_cents` (a child's allowance is carved out of its
parent's, so it is bounded exactly when the parent is).

- No ceiling: an unpriced model, including an unpriced OpenRouter row or a
  `custom:<url>` endpoint, runs. Its tokens are counted, its cost is not
  tracked (the settlement is `unknown_pricing`, never a zero-cost row), and
  `prx doctor` and `prx providers test` say so informationally
  (`cost of this model is not tracked: no price configured ...`). Add a
  `[cost.prices]` entry to have its cost recorded.
- A ceiling is configured: an unpriced non-subscription selection cannot be
  budgeted and is refused by G6 before a model call, even when credentials and
  model capabilities are valid. Supply an operator price override as
  described below or select a priced or subscription model. The generic
  user-facing policy reply does not expose configuration; operator logs,
  `prx doctor`, and `prx providers test` name the missing tariff and its
  configuration key. Selecting an unpriced default also prints a warning in
  the configuration change plan.

An uncertain model-specific price is omitted instead of inferred from another
generation. Router ranking cost is a separate catalog hint and is never used as
the input/output billing tariff.

OpenAI tariff snapshot (2026-10-17), USD per million tokens:

| Exact catalog model | Input | Cached input | Output | Published source |
| --- | ---: | ---: | ---: | --- |
| `gpt-4o` | 2.50 | 1.25 | 10.00 | [GPT-4o](https://developers.openai.com/api/docs/models/gpt-4o) |
| `gpt-4o-mini` | 0.15 | 0.075 | 0.60 | [GPT-4o Mini](https://developers.openai.com/api/docs/models/gpt-4o-mini) |
| `gpt-5.2-codex` | 1.75 | 0.175 | 14.00 | [GPT-5.2-Codex](https://developers.openai.com/api/docs/models/gpt-5.2-codex) |
| `gpt-5.6`, `gpt-5.6-sol` | 4.00 | 0.40 | 20.00 | [GPT-5.6 Sol and its alias](https://developers.openai.com/api/docs/models/gpt-5.6-sol) |
| `gpt-5.6-luna` | 0.20 | 0.02 | 1.20 | [GPT-5.6 Luna](https://developers.openai.com/api/docs/models/gpt-5.6-luna) |
| `gpt-5.6-terra` | 2.00 | 0.20 | 12.00 | [GPT-5.6 Terra](https://developers.openai.com/api/docs/models/gpt-5.6-terra) |
| `o1-preview` | 15.00 | 7.50 | 60.00 | [o1 Preview](https://developers.openai.com/api/docs/models/o1-preview) |

For the GPT-5.6 family, the cited pages price requests above 272,000 input
tokens at twice the input and cached-input rates and 1.5 times the output rate
for the whole request. OpenAI does not bill cache writes, so `cache_write` is
0 on the base price and on the long-context tier for `gpt-5.6`, `gpt-5.6-sol`,
`gpt-5.6-luna`, and `gpt-5.6-terra`. Cached input stays at the published rate.
The catalog records both tiers; these are not Router ranking costs.
Sol's published promotional tariff runs at least through 2026-11-21, so a later
release must recheck it rather than treating it as permanent. The catalog
stores that promotional input, cached-input, and output rate today. Bare
`gpt-5.6` is deprecated in revision `2026-10-31.2`: the public model list has
no separate id, the historical row keeps the Sol input, cached-input, and
output rates with cache write 0, and its replacement is `openai/gpt-5.6-sol`.
It is not an alias. An alias cannot repeat another row's API model.

Gemini 4 Argon is 2.00 input, 0.10 cached input and 10.00 output per million
tokens through 2026-11-30. From 2026-12-01 the published rate is 4.00/0.20/20.00.
The catalog stores today's rate. Its output limit is 1,048,576 tokens.
OpenRouter's completion cap for the same id is 943,718; the direct row follows
the vendor's 1M figure. Gemini 3.8 Flash and Gemini 3.6 Flash are
0.75/0.075/3.75 until 2027-01-01, when those rates double. The catalog stores
today's rate for both.

xAI long-context prices apply once the prompt is at least 200,000 tokens. The
catalog tier uses `above_input_tokens` 200000. Billing compares with a strict
greater-than, so the 200,000th token stays on the base rate. Direct Grok 4.20
rows use a 1,000,000-token context. OpenRouter's public metadata lists
2,000,000 for `x-ai/grok-4.20`; the direct row follows the vendor figure.
`grok-3` and `grok-4` stay retired because
[xAI's models page](https://docs.x.ai/developers/models) no longer lists them.
The catalog ids `xai/grok-4.20` and `xai/grok-4.20-non-reasoning-latest` stay
stable for saved settings. Their wire names are `grok-4.20-0309-reasoning` and
`grok-4.20-0309-non-reasoning`, and those dated strings are also aliases.
`mistral/codestral-latest` likewise keeps its id and sends `codestral-2508`.
Grok 4.7 encrypted reasoning and unsupported logprobs are request features,
not extra catalog prices. Cache write is 0 where the vendor publishes no
write fee.

Qwen prices are the Singapore list. Hong Kong and the US list 1.65 input and
4.951 output for Qwen3.8-Max; those regions need an operator override. Cached
input on the new Qwen rows is the published 10% of input. DeepSeek Flash and
V4 Pro store peak rates. The off-peak half rate is not a catalog tier. The
`openrouter/minimax/minimax-m3.1-flash` row stores the peak band of
OpenRouter's time-of-day tariff. Kimi
batch traffic at 60% of the token rate is the same kind of separate product.
Anthropic one-hour cache writes are the higher write rate on the pricing page
and are not the catalog's five-minute `cache_write`. Claude Fable 5 is active
and unpriced: the page publishes cache read 1.00 and does not publish output.

The same 2026-10-17 check pins Gemini 3.1 Flash-Lite text/image/video input,
cached input and text output at 0.25/0.025/1.50. Gemini 3.1 Pro Preview uses
2.00/0.20/12.00 through 200,000 input tokens and 4.00/0.40/18.00 above that
threshold, as published in [Gemini pricing](https://ai.google.dev/gemini-api/docs/pricing).
The token catalog does not represent explicit-cache hourly storage or search
fees. Kimi K2.6 uses the published 0.95 cache-miss input, 0.16 cache-hit input
and 4.00 output tariff; its cache-write field uses the miss rate, not an extra
charge on top of input. The Kimi page's rendered table is also published in its
[Markdown source](https://platform.kimi.ai/docs/pricing/chat.md).

Gemini 1.5 Pro, Gemini 2.0 Flash, Kimi K2.5 and Grok 3 are left unpriced in this
release: the fetched official pricing pages did not establish their exact
current tariffs. Old rates and zero cached-input placeholders are not reused as
proof. Exact operator price overrides still take precedence; release lifecycle
eligibility is unchanged by removing an unverified tariff.
The same rule applies to the older Claude 3 Haiku aliases and Claude 3.5
Sonnet, whose exact rates were absent from the fetched current table. Direct
Claude Sonnet 5 now matches its separately verified 2.00/10.00/2.50/0.20
input/output/default-cache-write/cache-read row on the cited Anthropic page.
OpenRouter Kimi K2.5 is also left unpriced: its model page and public model
metadata returned different input rates, so neither the old Moonshot rate nor
one arbitrarily selected provider rate is substituted. OpenRouter
[Jev 1.13](https://openrouter.ai/typesafe/jev-1.13) publishes 0.042 input and
zero output per million tokens; the catalog no longer invents an output charge.

Automatic Router candidates require an active release row, explicit Router
hints and a context limit, plus the same effective billing-tariff check used by
onboarding. This includes verified upstream tariffs for supported OpenRouter
IDs; a ranking hint alone never makes a row priced. The release includes active
[Gemini 3.1 Flash-Lite](https://ai.google.dev/gemini-api/docs/models/gemini-3.1-flash-lite)
and [Gemini 3.1 Pro Preview](https://ai.google.dev/gemini-api/docs/models/gemini-3.1-pro-preview)
candidates with their published limits. Direct OpenAI
tariffs remain available, but automatic hints wait for the catalog parameter
wire mapping: the current adapter always sends temperature and cannot choose
the required reasoning settings. GPT-5.2-Codex additionally supports Responses,
not that adapter's Chat Completions endpoint. Pricing is not transport proof.
`prx doctor` now reports when the actual registry expansion and provider filter
leave no Router candidates, including a direct-OpenAI-only configuration; the
diagnostic does not change the selected default or invent a fallback. Explicit
`[[router.models]]` entries remain operator choices and use the same filter.
For the default OpenRouter provider, [Claude Sonnet 5](https://openrouter.ai/anthropic/claude-sonnet-5)
has a 1,000,000-token context and a separately published 2.00/10.00 input/output
tariff. Its [public model metadata](https://openrouter.ai/api/v1/models) lists
0.20 cached input and 2.50 default cache writes per million tokens. One-hour
cache writes and regional endpoint uplifts are separate tariffs and need a
matching operator override; they are not silently treated as the default rate.
Router latency, cost ranking and initial quality values are project-owned
selection hints, not provider performance guarantees or billing prices.

OpenRouter `:free` variants settle at zero token cost unless an operator override
is present. The deprecated `:online` variant stays unpriced because its
separately billed web-search component is not representable by PRX's token-only
catalog tariff; use an exact `[cost.prices]` override or migrate to OpenRouter's
server web-search tool. The variant and its extra search pricing are documented
by [OpenRouter](https://openrouter.ai/docs/guides/features/server-tools/web-search).

`[cost.prices]` is an operator-override table and wins over the release catalog.
When neither source has a matching price, only `ollama` is treated as zero-cost
under a spend ceiling. LM Studio, llama.cpp, vLLM, and custom endpoints need an
explicit `cost.prices` entry before PRX can produce a cost estimate; while no
spend ceiling is configured they run without one and their cost is not tracked.

### Unpriced models and operator overrides

A subscription row does not need this table. The example below is an optional
operator budget tariff for `kimi-code/kimi-for-coding`. It wins over the
subscription marker and is not a published Kimi Code price. Replace all four
rates with the tariff you intend to use for budget accounting (USD per million
tokens):

```toml
[cost.prices."kimi-code/kimi-for-coding"]
input = 1.0
output = 2.0
cache_read = 0.5
cache_write = 1.0
```

For a model ID that already contains `/`, use that exact model ID as the key:
for example `[cost.prices."deepseek/deepseek-v3.2"]` on OpenRouter, with the same
four fields set to your chosen rates. Do not prepend another `openrouter/` to
that key. These overrides affect accounting and admission, not upstream billing.

OpenRouter chat traces retain reported prompt, completion, cached-input and
cache-write token counts, using the provider's
[usage fields](https://github.com/OpenRouterTeam/docs/blob/main/cookbook/administration/usage-accounting.mdx).
A priced turn is settled into `<workspace>/state/costs.jsonl`; missing usage
is not invented as a reported zero. Use `/cost` inside `prx chat` for the
current session summary, or `prx cost` (`prx cost --json`) to read the
workspace ledger without initializing configuration.

### Configuring fallback model IDs

`prx providers add <provider> --fallback` adds a provider, which is offered the
primary model ID. It has no model flag. An incompatible pair is refused with a
pointer to `[reliability.model_fallbacks]`; for example, Kimi Code cannot serve
`anthropic/claude-sonnet-5` inherited from an OpenRouter default.

Configure an alternate model in the existing model fallback table, for example
on an OpenRouter primary:

```toml
[reliability.model_fallbacks]
"anthropic/claude-sonnet-5" = ["openai/gpt-5.6"]
```

The map supplies model alternatives; it does not change provider compatibility.
Validation checks every configured provider/model pair, so adding a Kimi Code
fallback to that OpenRouter example still fails. Use models the configured
provider chain can serve, and supply missing prices before execution. Change
these non-secret settings through the existing configuration editor/API; enter
credentials through the provider credential commands.

### Router pricing and accounting

The Router's built-in candidates are limited to active release rows with a
published billing tariff. Retired or unpriced rows remain available only through
an explicit operator route; they are never automatic candidates. Onboarding
labels a selectable catalog row when its effective token tariff is unavailable.

The catalog's `ollama/*` entry seeds only the Router's conservative local
candidate. It does not assert vision, context-window, or verification facts for
an arbitrary local model; exact discovery or `[[providers.models]]` declarations
remain authoritative for those models.

The canonical routing, usage, and cost settlement boundary is described in
[provider routing and cost lifecycle](provider-routing-cost-lifecycle.md).
The 2026-10-04 local candidate adds source-bound Router ranking and bounded KNN
history for an actual `LocalHashEmbedding` instance. The configured local
embedding factory retains that concrete instance for Router construction;
embedded callers inject their configured engine through `AgentBuilder::router`.
A dynamic embedder's name does not establish local computation authority.
History is read only after a purpose-bound selected Retrieve grant. Selecting a
model then requires PMM binding and a new dependent decision before execution.

SQLite, PostgreSQL and Lucid's local SQLite delegation support this scoped
history and learning. The final serving attempt and authenticated terminal,
rather than the planned model, determine attribution. A failed read or
readmission closes the turn without a provider attempt; authenticated replay
preserves that historical result without granting new execution authority.
See the [cost lifecycle](provider-routing-cost-lifecycle.md#embedded-local-routing)
for domain, retention and session limits.

Separately billed Router embeddings, Signal vision summaries and smart-group
classification calls require a source-owned token, money and deadline allowance.
The supported OpenAI/compatible chat and OpenAI-compatible embedding transports
reserve before each physical send and settle reported usage separately. Their
actual endpoint, credential and model must match the captured factory targets;
provider display labels do not grant accounting authority. Other transports
refuse the auxiliary call before dispatch until their real sends are instrumented.

## Rate limiting (HTTP 429)

Rate-limit handling is entirely *reactive*. PRX never paces requests on its own
and never caps in-flight provider calls; everything below is triggered by an
explicit signal from the upstream.

- **`Retry-After` is honored on both paths.** Streaming carries it in the
  structured `StreamError::RateLimited` variant; non-streaming attaches it to
  the provider error as a `RetryAfterHint` source read from the real response
  header. When present it decides the wait; the local exponential backoff is
  only the floor.
- **No ceiling.** A `Retry-After` is never cut and never makes PRX give up;
  it is waited out as asked (see "Retries for rate limits and overload").
- **Retries never depend on the header.** A 429 or an overload without
  `Retry-After` is waited out on the wait schedule, on both the streaming and
  the non-streaming path.
- **Overloads are waited out like rate limits.** An HTTP 502, 503, 504 or 529,
  or an error body whose type/code says overloaded or rate limited (for example
  `engine_overloaded`), received before any content was streamed follows the
  same waits as a 429. Overload retries and rate-limit retries are counted
  separately. A failure after partial output is never retried, and the retry
  resends the same provider request, so no tool runs again.
- **Backoff is jittered.** Local exponential waits are spread over
  `[nominal/2, nominal]`; an honored `Retry-After` gets a small additive spread
  (never shorter than the server asked). Without this, requests throttled in the
  same instant retry in lock-step and re-create the burst that caused the 429.
- **Business 429s still fail fast.** Plan/quota/balance responses (including the
  Z.AI `code` values `1113` / `1311`) skip the retry budget on both paths. The
  code match requires a `code`-like key, so digits inside a `request_id` or a
  token counter can no longer condemn an ordinary 429.
- **One 429 defers the others.** A per-provider cool-down deadline is shared by
  every provider chain in the process, so concurrent requests (including
  in-process `mode = "task"` sub-agents) wait out a throttle learned by any one
  of them, for as long as the upstream asked, and show that wait when it is a
  second or longer. It stores a time, not a permit count — concurrency stays
  unbounded.
  Sub-agents started with `mode = "process"` are separate OS processes and do
  not observe this gate.
- **Sub-agents and delegated agents get the full chain.** A `sessions_spawn`
  provider override or a `delegate` agent builds a resilient provider, not a
  bare one. The pinned vendor is respected: `reliability.fallback_providers` and
  the rotation `reliability.api_keys` are dropped for those chains, while the
  retry budget, backoff and `model_fallbacks` carry over. The child's model is
  resolved before the chain is built (see "Where the resolver runs").
- **Telemetry.** The daemon's state file (`daemon_state.json`) carries a
  `rate_limits` block with per-provider counters (total, streaming,
  `Retry-After` honored, recovered, exhausted, gate deferrals) and a per-model
  breakdown. It is **not** on `GET /health`, which this page claimed until it
  was checked: that endpoint serializes `status`, `paired`, `readiness` and
  `runtime` only. The block is attached by `health::snapshot_json()`, which no
  gateway route calls: the daemon's state writer is what puts it on disk.

## Provider circuit breaker

Factory-built provider chains share a process-local circuit breaker. Five
consecutive failed attempts open a provider's circuit for 30 seconds. With the
default two retries, two consecutive failing requests can open it. While open,
all requests skip that provider, including its other models and rotated API
keys, and come back to it on a later pass after its probe time. The only
candidate left waits for the probe time and probes, shown as "provider circuit
open"; the request does not fail for an open circuit. With
`provider_retries = 0` an open circuit still fails the request at once.

| Attempt outcome | Circuit effect |
| --- | --- |
| 5xx (including 503), 408, timeout, transport failure, transient body-read failure | Count a failure |
| Success, 4xx/authentication error, context overflow, 429 (including billing/quota and Retry-After responses) | Reset consecutive failures; close a probe |
| Local accounting/tool-schema refusal, deterministic streaming content-filter or tool-index stop | Leave endpoint health unchanged |
| Error after streamed content starts | Leave the circuit unchanged; surface the error without fallback |

When the open window expires, the circuit becomes half-open and admits one
probe. Success or another upstream response closes it and resets the window to
30 seconds. A failed probe reopens it for twice the previous window, capped at
300 seconds. Cancelling a probe releases its slot for the next request.
Fallback admission and rate-limit cool-down still apply; the rate-limit gate
is waited out first and circuit admission follows it, so no probe slot is held
while waiting.

Configure `[reliability.circuit_breaker]` with `enabled` (default `true`),
`failure_threshold` (`5`), `open_secs` (`30`) and `max_open_secs` (`300`). Set
`enabled = false` to restore the previous retry behavior. Threshold and initial
window must be at least 1; the maximum window must be between `open_secs` and
3600 seconds. Invalid keys are rejected when loading the configuration; fix
the named key or delete the table to restore defaults.

Overlapping configuration generations share their circuits. Rebuilt chains use
new parameters; in-flight chains keep theirs. After the last chain releases an
entry, up to 256 retired circuits retain open protection temporarily for reloads.
Expired windows and the retirement cap can remove them; unleased closed entries
with no outstanding attempt can be removed immediately. Retired members do not
appear in the public snapshot.

The registry is in memory. It resets on daemon restart and does not cross the
process boundary of `mode = "process"` sub-agents, just like the rate-limit gate.

Inspect `provider_circuits` in `daemon_state.json`, `prx doctor`, or Console
Overview's **Provider circuits** field (`GET /api/status`). Public labels and
transition logs redact URL credentials and query secrets; private member keys
are never exposed. Labels that redact to the same value share one displayed
row with summed counters and the worst state.

## OpenAI Codex notes

- Malformed/unexpected response payloads fail fast with
  `provider_response_parse_error`.
- Stream idle timeout is controlled by
  `[runtime] codex_stream_idle_timeout_secs` (default 45 seconds, minimum 5).

A Root connection with `api_url` or `reliability.api_keys` but no `api_key`
keeps that owner-bound endpoint and rotation material, then performs the same
provider-store lookup as an otherwise unconfigured key: active auth profile,
environment credential, OAuth cache or subscription login, according to the
provider. Keyless providers still build when that lookup finds nothing. OpenAI
Codex is the exception in the other direction: it always uses its own login and
ignores Root API keys, URL and rotation keys. A Root connection is never
released to a different provider identity.

## Selecting model levels

The embedded catalog defines model levels and the parameters each adapter can
express. Inspect them with `prx models levels <canonical-id>` and manage saved
choices with `prx models settings <canonical-id>`. The CLI, Console and
onboarding use the same configuration transaction boundary. See
[saving a model level](model-catalog.md#saving-a-model-level).

Adapter output caps are defaults, so the release catalog and a saved level can
replace them. For example, Anthropic Sonnet 5 `high` sends `max_tokens: 8192`.
If neither supplies a limit, Anthropic and Bedrock retain the adapter output
limit so required request fields remain present.
Explicit caller limits still take precedence. Unknown models and rows with no
parameter declarations retain their adapter request, including Codex's legacy
medium verbosity and xhigh effort. Authentication retries reuse the first
preparation record. Parameter lookup uses the selected canonical provider
identity, including endpoints sharing the OpenAI transport.

Stale saved settings are adjusted once for each resolved provider generation,
with a warning when an invalid value is dropped or clamped. Repeated requests,
streams and inherited tasks reuse that preparation. Replacing the provider
generation prepares its settings again and can warn again.

## Release catalog lifecycle

`prx models catalog status` shows the embedded revision, digest and lifecycle
counts. Startup and doctor warn about deprecated, retired and absent model
references without rewriting stored selections. New retired selections are
refused. `prx models migrate-retired` previews published replacements;
It applies through PMM with normal validation and history (`--dry-run` only plans).
See [catalog lifecycle and migration](model-catalog.md#release-catalog-lifecycle)
for replacement conflicts, credential ownership and binary rollback.

## Catalog tariff citation coverage

Each priced release row maps to a published tariff below. The six legacy-row
citations were checked on 2026-10-20. Rates that revision `2026-10-31.1` did
not reprice keep that snapshot. Rows added or repriced on 2026-10-31 cite the
vendor pages in the table. Retirement preserves historical billing facts while
excluding those rows from new selections.

Haiku 4.5 and its dated alias stay active at 1/5 input/output and 1.25/0.1
five-minute cache write/cache read. The retired dated Opus 4 row keeps
15/75/18.75/1.5. Opus 4.6, Opus 4.7 and Opus 4.8 are active legacy rows at
5/25/6.25/0.50 input/output/cache-write/cache-read. Sonnet 4 (retired) and
Sonnet 4.6 use 3/15/3.75/0.3, from the cited Anthropic table. Gemini 2.5 Pro
uses 1.25/10 input/output and 0.125 cached input
through 200,000 input tokens, then 2.5/15/0.25; cache storage is separately
billed. Kimi K2.6's public model card lists 0.95 input, 4 output and 0.16 cache
hit. K2 cache misses use the input rate, including the catalog's cache-write
accounting field. All values are USD per million tokens.

`openai/gpt-5.6` keeps the historical Sol input, cached-input, and output
rates checked on 2026-10-20, cited from the
[Sol model tariff](https://developers.openai.com/api/docs/models/gpt-5.6-sol).
Revision `2026-10-31.2` stores cache write 0 because OpenAI does not bill cache
writes. Revision `2026-10-31.2` deprecates that id. The public model list does
not publish a separate bare id, and a catalog alias cannot collide with Sol's
API model, so the replacement is `openai/gpt-5.6-sol`. OpenAI documentation
links in this file use `developers.openai.com`.

<!-- catalog-tariff-citations:start -->
| Exact catalog row or zero-rule scope | Published source or documented zero rule |
| --- | --- |
| `anthropic/claude-haiku-4-5` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-haiku-4-5-20251001` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-opus-4-20250514` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-opus-4-8` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-sonnet-4-20250514` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-sonnet-4-6` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-sonnet-5` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `gemini/gemini-2.5-pro` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `gemini/gemini-3.1-flash-lite` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `gemini/gemini-3.1-pro-preview` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `moonshot/kimi-k2.6` | [Kimi K2.6 model tariff](https://platform.kimi.ai/) and [K2 billing semantics](https://platform.kimi.ai/docs/pricing/chat) |
| `openai/gpt-4o` | [OpenAI model tariff](https://developers.openai.com/api/docs/models/gpt-4o) |
| `openai/gpt-4o-mini` | [OpenAI model tariff](https://developers.openai.com/api/docs/models/gpt-4o-mini) |
| `openai/gpt-5.2-codex` | [OpenAI model tariff](https://developers.openai.com/api/docs/models/gpt-5.2-codex) |
| `openai/gpt-5.6` | [GPT-5.6 historical Sol tariff](https://developers.openai.com/api/docs/models/gpt-5.6-sol) |
| `openai/gpt-5.6-luna` | [OpenAI model tariff](https://developers.openai.com/api/docs/models/gpt-5.6-luna) |
| `openai/gpt-5.6-sol` | [OpenAI model tariff](https://developers.openai.com/api/docs/models/gpt-5.6-sol) |
| `openai/gpt-5.6-terra` | [OpenAI model tariff](https://developers.openai.com/api/docs/models/gpt-5.6-terra) |
| `openai/o1-preview` | [OpenAI model tariff](https://developers.openai.com/api/docs/models/o1-preview) |
| `openrouter/anthropic/claude-sonnet-5` | [OpenRouter model tariff](https://openrouter.ai/anthropic/claude-sonnet-5) |
| `openrouter/typesafe/jev-1.13` | [OpenRouter model tariff](https://openrouter.ai/typesafe/jev-1.13) |
| `anthropic/claude-opus-4-6` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-opus-4-7` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-fable-5-1` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-opus-5-5` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-sonnet-5-5` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `anthropic/claude-haiku-5-5` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `deepseek/deepseek-flash` | [DeepSeek peak token tariff](https://api-docs.deepseek.com/quick_start/pricing) |
| `deepseek/deepseek-v4-pro` | [DeepSeek peak token tariff](https://api-docs.deepseek.com/quick_start/pricing) |
| `gemini/gemini-4-argon` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `gemini/gemini-3.8-flash` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `gemini/gemini-3.6-flash` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `gemini/gemini-3.5-flash-lite` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `glm/glm-4.5-air` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `glm/glm-4.7` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `glm/glm-5` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `glm/glm-5.3` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `glm/glm-5.3-flash` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `glm/glm-5.3-flashx` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `glm/glm-5.2` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `glm/glm-5.1` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `minimax/MiniMax-M3.1-Flash` | [MiniMax token tariff](https://platform.minimax.io/docs/pricing/overview) |
| `minimax/MiniMax-M3` | [MiniMax token tariff](https://platform.minimax.io/docs/pricing/overview) |
| `mistral/codestral-latest` | [Mistral inference tariff](https://docs.mistral.ai/inference/pricing) |
| `mistral/mistral-small-2603` | [Mistral inference tariff](https://docs.mistral.ai/inference/pricing) |
| `moonshot/kimi-k3.1-pro` | [Kimi chat tariff](https://platform.kimi.ai/docs/pricing/chat) |
| `moonshot/kimi-k3.1-pro-highspeed` | [Kimi chat tariff](https://platform.kimi.ai/docs/pricing/chat) |
| `moonshot/kimi-k3` | [Kimi chat tariff](https://platform.kimi.ai/docs/pricing/chat) |
| `openai/gpt-6-astra` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-6.1-sol` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-6.1-terra` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-6-luna` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-6-sol` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-5.5` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openrouter/deepseek/deepseek-v4.1-flash` | [OpenRouter model tariff](https://openrouter.ai/deepseek/deepseek-v4.1-flash) |
| `openrouter/deepseek/deepseek-v4-pro` | [OpenRouter model tariff](https://openrouter.ai/deepseek/deepseek-v4-pro) |
| `openrouter/minimax/minimax-m3` | [OpenRouter model tariff](https://openrouter.ai/minimax/minimax-m3) |
| `openrouter/minimax/minimax-m3.1-flash` | [OpenRouter model tariff](https://openrouter.ai/minimax/minimax-m3.1-flash) |
| `openrouter/nvidia/nemotron-3-ultra-550b-a55b:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/recursive/flint-v1.0:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/liquid/lfm-3-1.7b:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/nvidia/nemotron-3.5-lightning:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/nvidia/nemotron-3.5-super-vl:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `qwen/qwen3.6-flash` | [Model Studio Singapore list price](https://www.alibabacloud.com/help/en/model-studio/model-pricing) |
| `qwen/qwen3.7-max` | [Model Studio Singapore list price](https://www.alibabacloud.com/help/en/model-studio/model-pricing) |
| `qwen/qwen3.7-plus` | [Model Studio Singapore list price](https://www.alibabacloud.com/help/en/model-studio/model-pricing) |
| `qwen/qwen3.8-max` | [Model Studio Singapore list price](https://www.alibabacloud.com/help/en/model-studio/model-pricing) |
| `qwen/qwen3.8-flash` | [Model Studio Singapore list price](https://www.alibabacloud.com/help/en/model-studio/model-pricing) |
| `xai/grok-4.20` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `xai/grok-4.20-non-reasoning-latest` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `xai/grok-4.7` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `xai/grok-4.6` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `xai/grok-4.5` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `xai/grok-4.3` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `xai/grok-4.20-multi-agent-0309` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `xai/grok-build-0.1` | [xAI model tariffs](https://docs.x.ai/developers/models) |
| `zai/glm-4.5-air` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-4.7` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-5` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-5.3` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-5.3-flash` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-5.3-flashx` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-5.2` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-5.1` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `openai/gpt-6.2-astra` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-6.2-astra-pro` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-6.2-sol` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `openai/gpt-6.2-sol-pro` | [OpenAI model tariff](https://developers.openai.com/api/docs/pricing) |
| `anthropic/claude-fable-5-2` | [Anthropic model and prompt-cache tariffs](https://platform.claude.com/docs/en/about-claude/pricing) |
| `gemini/gemini-4-carbon` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `gemini/gemini-4-neon` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `gemini/gemini-4-hydrogen` | [Gemini API paid-tier tariffs](https://ai.google.dev/gemini-api/docs/pricing) |
| `qwen/qwen4-max` | [Model Studio Singapore list price](https://www.alibabacloud.com/help/en/model-studio/model-pricing) |
| `qwen/qwen4-35b-a3b` | [Model Studio Singapore list price](https://www.alibabacloud.com/help/en/model-studio/model-pricing) |
| `minimax/MiniMax-M4` | [MiniMax token tariff](https://platform.minimax.io/docs/pricing/overview) |
| `glm/glm-5.4` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `zai/glm-5.4` | [Z.ai model tariffs](https://docs.z.ai/guides/overview/pricing) |
| `openrouter/openai/gpt-6.2-astra` | [OpenRouter model tariff](https://openrouter.ai/openai/gpt-6.2-astra) |
| `openrouter/openai/gpt-6.2-astra-pro` | [OpenRouter model tariff](https://openrouter.ai/openai/gpt-6.2-astra-pro) |
| `openrouter/openai/gpt-6.2-sol` | [OpenRouter model tariff](https://openrouter.ai/openai/gpt-6.2-sol) |
| `openrouter/openai/gpt-6.2-sol-pro` | [OpenRouter model tariff](https://openrouter.ai/openai/gpt-6.2-sol-pro) |
| `openrouter/anthropic/claude-fable-5.2` | [OpenRouter model tariff](https://openrouter.ai/anthropic/claude-fable-5.2) |
| `openrouter/google/gemini-4-carbon` | [OpenRouter model tariff](https://openrouter.ai/google/gemini-4-carbon) |
| `openrouter/google/gemini-4-neon` | [OpenRouter model tariff](https://openrouter.ai/google/gemini-4-neon) |
| `openrouter/google/gemini-4-hydrogen` | [OpenRouter model tariff](https://openrouter.ai/google/gemini-4-hydrogen) |
| `openrouter/qwen/qwen4-max` | [OpenRouter model tariff](https://openrouter.ai/qwen/qwen4-max) |
| `openrouter/qwen/qwen4-35b-a3b` | [OpenRouter model tariff](https://openrouter.ai/qwen/qwen4-35b-a3b) |
| `openrouter/minimax/minimax-m4` | [OpenRouter model tariff](https://openrouter.ai/minimax/minimax-m4) |
| `openrouter/z-ai/glm-5.4` | [OpenRouter model tariff](https://openrouter.ai/z-ai/glm-5.4) |
| `openrouter/stepfun/step-5` | [OpenRouter model tariff](https://openrouter.ai/stepfun/step-5) |
| `openrouter/amazon/ergo-1.0` | [OpenRouter model tariff](https://openrouter.ai/amazon/ergo-1.0) |
| `openrouter/tencent/hy4` | [OpenRouter model tariff](https://openrouter.ai/tencent/hy4) |
| `openrouter/tencent/hy4-flash` | [OpenRouter model tariff](https://openrouter.ai/tencent/hy4-flash) |
| `openrouter/meta/muse-ember` | [OpenRouter model tariff](https://openrouter.ai/meta/muse-ember) |
| `openrouter/recursive/flint-v1.1:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/scaledown/toolcall:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/baidu/ernie-5.5-flash-preview:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `openrouter/particle-ai/particle-1:free` | [OpenRouter models endpoint, zero price](https://openrouter.ai/api/v1/models) |
| `ollama/*` | [Documented Ollama zero rule](#ollama-zero-cost-rule) |
<!-- catalog-tariff-citations:end -->

### Ollama zero-cost rule

PRX retains its provider-level zero-cost exemption for all `ollama` selections,
including local, wildcard and cloud rows. Their catalog token rates are all
zero; this is the documented admission/accounting rule. Hosted subscription
or quota charges remain outside this token ledger. The operator retained this
rule in the 2026-10-20 finding 91 reconciliation. Other providers require a
published tariff or an explicit operator price override.

### Router ranking and diagnostics

The catalog's default Router ranking inputs track the published base input
rate when a row supplies both values; operator ranking overrides remain
independent of billing. The C4 release corrects the retained GPT-4o hint to
2.50 and the active OpenRouter Sonnet 5 hint to 2.00. Doctor checks candidate
reachability for the exact provider/model pair, matching the Router's route
filter. A route to another model on the same provider does not establish that
candidate's reachability.

### Moonshot release default and lifecycle

Moonshot's release default is now `moonshot/kimi-k3`. K2.6 stays listed as
deprecated through 2026-12-31, with replacement `moonshot/kimi-k3`, and keeps
its published 0.95 input, 4.00 output and 0.16 cache-hit tariff. The explicit
`kimi-k2.5` selection keeps its existing unpriced state. K2.5 is retired on
2026-08-31 and the older K2 Preview/Thinking rows on 2026-05-25, matching the
published discontinuation dates. Their published replacement is now
`moonshot/kimi-k3`. K3, K3.1 Pro and K3.1 Pro Highspeed use the 2026-10-31
[Kimi chat tariff](https://platform.kimi.ai/docs/pricing/chat). Batch requests
at 60% of the token rate are a separate product and are not a catalog tier.
`kimi-k3.1-pro-highspeed` context is 1,048,576 tokens from the Kimi Code model
list. The Moonshot platform list was not available for that id. K2.7 Code and
K2.7 Code Highspeed are active and unpriced. Their token price was not on the
fetched pages.

### Codex and OpenRouter free rows (2026-11-29)

Revision `2026-11-29.1` makes `openai-codex/gpt-6.2-sol` the Codex default.
The Codex rows `gpt-5.2-codex` and `gpt-5-codex` (OpenAI API shutdown
2026-07-23, notice 2026-04-22) and `gpt-5.1-codex-mini` (same shutdown date)
are retired with replacement `openai-codex/gpt-6.2-sol`, and the deprecated
Codex rows point at the same replacement. The six current Codex models
(`gpt-6.2-astra`, `gpt-6.2-sol`, `gpt-6-astra`, `gpt-6.1-sol`, `gpt-6.1-terra`,
`gpt-6-luna`) come from the [Codex models page](https://learn.chatgpt.com/docs/models).
Subscription rows carry no price. The context windows are the Codex defaults the
page states (272,000 for GPT-6.2 Astra, 500,000 for GPT-6.2 Sol and GPT-6.1
Sol); the other three windows are not stated and stay unknown. Only the generic
reasoning-effort vocabulary (`low` through `max`) is declared; verbosity and
output limits are not declared. Image input, tool calling and streaming come from
each model's [OpenAI model page](https://developers.openai.com/api/docs/models).
`o4-mini` keeps its row: the Codex page does not state its status.

The six `:free` OpenRouter rows carry the context window, output limit, tool
support and image input from the public
[OpenRouter models endpoint](https://openrouter.ai/api/v1/models) (read
2026-11-29), at a price of zero and with no parameter declarations.

### Anthropic tool schema restrictions

Native Anthropic (including its aliases) and OpenRouter `anthropic/*` models
apply `no_root_combinators` to tool schemas. OpenRouter resolves this by model
identity through the catalog; other hosted model families retain their dialect.
Claude through other gateways needs an explicit `[[providers.tool_dialects]]`
declaration for that provider/model with `tool_schema = "no_root_combinators"`;
the gateway URL does not imply the dialect. Built-in tools publish flat schemas
and validate their full conditional contract before approval, using the selected
dialect's existing lowering rules. Direct calls without a dialect enforce the
full original contract. An external/MCP schema with a root conditional or
alternative that cannot be lowered losslessly fails locally before streaming or
non-streaming transport. The error names the tool and how to republish or exclude
it through `[tool_tiering]`. An upstream OpenRouter root-schema rejection also carries a
fixed remediation hint after the sanitized error preview.

## Prompt-cache metrics

Successful provider round-trips in the main tool loop record raw prompt,
cache-read and cache-creation token sums, reported/hit request counts, and
system/tools prefix change counts per serving provider/model. Failed calls and
auxiliary calls (SignalVision, smart-group classification, compaction summaries,
decision-engine requests and approval-argument collection) are excluded. This
observation does not change prompts, routing or billing.

Anthropic, OpenRouter and OpenAI-compatible endpoints can report cache usage.
Native OpenAI, Gemini and Ollama do not currently report it through this metric.
A hit means a reported cache-read count greater than zero. Missing cache counts
are not treated as misses. Prompt-token semantics differ between providers, so
raw token sums are not combined into a cross-provider token ratio.

Prefix comparisons follow a hashed conversation identity: channel, chat and
session for scoped turns, otherwise the observational event channel/session.
Without either identity, comparisons cover only the current tool loop and
increment `series_unkeyed_total`. The first observation starts a series;
subsequent observations count continuations and system/tools hash changes.
The oldest inserted series is evicted at 4096 entries. At most 256 named
provider/model rows are retained; additional pairs accumulate in `other`.

Read the process-local counters in `daemon_state.json` under `prompt_cache`,
`prx doctor`, or Console Overview. They reset on process restart. Doctor reports
baseline facts as OK items without hit-rate warnings. Enable per-round debug
events with `RUST_LOG=openprx::prompt_cache=debug` (`RUST_LOG` can raise or
lower the level; foreground commands default to `warn` when it is unset);
events contain redacted
provider/model labels, hashes and usage counts, without prompts, schemas or
conversation identifiers.

## Test mock provider scripted tool calls

The `mock` provider exists only in builds with the `test-mock` Cargo feature.
It answers with `OPENPRX_MOCK_RESPONSE` and can script tool calls so a real
test drives a tool without a model request.

- `OPENPRX_MOCK_TOOL_CALL=name:args_json` scripts one call. A terminal
  `prx chat --message` turn (streaming) emits it on its first model call. A
  non-streaming turn emits it once per provider instance, only when the tool is
  offered and the latest user text names it, so it does not suit channel turns.
  Use the calls file below for channel (ramflux) turns and for gateway turns
  of a Console session.
- `OPENPRX_MOCK_TOOL_CALLS_FILE=<path>` points at a JSON array of
  `{"name":"memory_store","args":{"key":"home","content":"12 Main St"}}`
  entries. On non-streaming turns (channel turns, and gateway turns of a Console
  session) each tool-carrying turn consumes the next entry, counted across the whole process, so one daemon serves several scripted
  turns. The follow-up model call after a tool result does not consume an entry.
  The named tool need not be offered; if the turn did not expose it, the engine
  reports that instead of running it. When the file is set it takes precedence
  over `OPENPRX_MOCK_TOOL_CALL` on non-streaming turns. Streaming turns ignore
  it: terminal `prx chat` turns and gateway turns of an rf-route session, which
  stream to the rf client; script those with `OPENPRX_MOCK_SCRIPT`.
- `OPENPRX_MOCK_SCRIPT=<json>` holds `{"chunks":[...]}` (tool chunks
  `{"tool":{"id","name","args"}}` and text chunks `{"delta":"text"}`) and
  drives streaming turns.
