import { useLocation, useNavigate } from "@solidjs/router";
import {
  ArrowDown,
  Boxes,
  Check,
  Copy,
  FolderOpen,
  GitCompare,
  Menu,
  PanelRight,
  Sparkles,
  Terminal,
} from "lucide";
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { Composer, type ModelOptionGroup } from "../components/chat/Composer";
import { type Artifact, MarkdownAst } from "../components/chat/MarkdownAst";
import { SessionStatsBar } from "../components/chat/SessionStatsBar";
import { RunningStatusRow, TurnProcess } from "../components/chat/TurnProcess";
import { TurnUsagePill } from "../components/chat/TurnUsagePill";
import { Icon } from "../components/ui/icon";
import { toast } from "../components/ui/toast";
import { diyProfile, subscribeChatDraftInsert } from "../diy/store";
import { t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, post, put } from "../lib/api";
import {
  applyStepDelta,
  applyStepUpsert,
  type ChatMessage,
  connectSessionStream,
  pairTracesWithMessages,
  type SessionTracesResponse,
  splitTurnSteps,
  type TurnTrace,
} from "../lib/chatTrace";
import { subscribeSync } from "../lib/live";
import { agents, defaults, models, prompts, providers, sessions, status } from "../lib/store";
import {
  openArtifactInDrawer,
  rightDrawerOpen,
  rightDrawerTab,
  setMobileDrawerOpen,
  toggleRightDrawer,
} from "../lib/workspace";
import { SlotHost } from "../slots/SlotHost";

type Job = {
  job_id: string;
  label: string;
  status: string;
  http_status?: number;
  result?: { reply?: string; status?: string };
};
type Live = { text: string; tools: { tool: string; phase: string }[]; gap: boolean; run?: string };
const emptyLive = (): Live => ({ text: "", tools: [], gap: false });

function upsertTraceList(list: TurnTrace[], incoming: TurnTrace): TurnTrace[] {
  const index = list.findIndex((item) => item.run_id === incoming.run_id);
  if (index === -1) return [...list, incoming];
  const next = list.slice();
  next[index] = incoming;
  return next;
}

function makeFallbackRunningTrace(sessionId: string, runId: string): TurnTrace {
  return {
    run_id: runId,
    session_id: sessionId,
    status: "running",
    started_at: new Date().toISOString(),
    steps: [],
  };
}

function traceContentScore(trace: TurnTrace): number {
  let score = trace.steps.length * 100;
  for (const step of trace.steps) {
    if (step.kind === "reasoning" || step.kind === "text") {
      score += step.text.length;
    } else if (step.kind === "tool") {
      score += step.args.length + (step.result?.length ?? 0);
    }
  }
  return score;
}

export function Chat(props: { sessionId?: string } = {}) {
  const location = useLocation();
  const navigate = useNavigate();
  const routeSession = () => {
    if (props.sessionId) return props.sessionId;
    const match = /^\/chat\/([^/]+)$/.exec(location.pathname);
    if (!match) return undefined;
    try {
      return decodeURIComponent(match[1] ?? "");
    } catch {
      return undefined;
    }
  };
  const [current, setCurrent] = createSignal(routeSession());
  createEffect(
    () => location.pathname,
    (pathname) => {
      if (pathname === "/chat" || pathname.startsWith("/chat/")) {
        const id = routeSession();
        if (id) setCurrent(id);
        else setCurrent(undefined);
      }
    },
  );

  const [draft, setDraft] = createSignal("");
  const [agent, setAgent] = createSignal("");
  const [messages, setMessages] = createSignal<ChatMessage[]>([]);
  const [traces, setTraces] = createSignal<TurnTrace[]>([]);
  const [activeTrace, setActiveTrace] = createSignal<TurnTrace | null>(null);
  const [jobs, setJobs] = createSignal<Job[]>([]);
  const [live, setLive] = createSignal<Live>(emptyLive());
  const [sending, setSending] = createSignal(false);
  const [switchingModel, setSwitchingModel] = createSignal(false);
  const [switchingReasoning, setSwitchingReasoning] = createSignal(false);
  const [error, setError] = createSignal(false);
  const [loading, setLoading] = createSignal(false);
  const [notice, setNotice] = createSignal("");
  const [copiedKey, setCopiedKey] = createSignal<string | null>(null);
  const [atBottom, setAtBottom] = createSignal(true);

  let scrollEl: HTMLDivElement | undefined;
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let revision = 0;
  let disposed = false;

  const activeJob = () => jobs().find((j) => j.status === "running");
  const isTurnBusy = () => Boolean(activeJob() || activeTrace()?.status === "running");
  const path = (id: string) => `/api/sessions/${encodeURIComponent(id)}` as const;

  const scrollToBottom = (smooth = false) => {
    if (!scrollEl) return;
    scrollEl.scrollTo({
      top: scrollEl.scrollHeight,
      behavior: smooth ? "smooth" : "auto",
    });
    setAtBottom(true);
  };

  const handleScroll = () => {
    if (!scrollEl) return;
    const distance = scrollEl.scrollHeight - scrollEl.scrollTop - scrollEl.clientHeight;
    setAtBottom(distance < 96);
  };

  const copyMessage = (key: string, content: string) => {
    void navigator.clipboard
      .writeText(content)
      .then(() => {
        setCopiedKey(key);
        clearTimeout(copyTimer);
        copyTimer = setTimeout(() => setCopiedKey(null), 1600);
      })
      .catch(() => {});
  };

  async function refresh(id: string, version: number) {
    try {
      const [history, work, tracePayload] = await Promise.all([
        get<ChatMessage[]>(`${path(id)}/messages?limit=500`),
        get<{ jobs: Job[] }>("/api/jobs"),
        get<SessionTracesResponse>(`${path(id)}/traces`).catch(() => null),
      ]);
      if (disposed || version !== revision) return;
      const next = work.jobs.filter((j) => j.label === `gateway:session_message:${id}`);
      const previous = activeJob();
      setMessages((prev) => (JSON.stringify(prev) === JSON.stringify(history) ? prev : history));
      setJobs(next);

      if (tracePayload) {
        const fetchedTraces = Array.isArray(tracePayload.traces) ? tracePayload.traces : [];
        setTraces((prev) =>
          JSON.stringify(prev) === JSON.stringify(fetchedTraces) ? prev : fetchedTraces,
        );
        const serverActive = tracePayload.active ?? null;
        setActiveTrace((prev) => {
          if (serverActive) {
            if (
              prev &&
              prev.run_id === serverActive.run_id &&
              prev.status === "running" &&
              traceContentScore(prev) > traceContentScore(serverActive)
            ) {
              return prev;
            }
            return serverActive;
          }
          // Server reports no active run; drop any stale/settled local activeTrace once refreshed.
          if (prev && prev.status !== "running") return null;
          if (!next.some((j) => j.status === "running")) return null;
          return prev;
        });
      }

      if (previous && !next.some((j) => j.job_id === previous.job_id && j.status === "running")) {
        const finished = next.find((j) => j.job_id === previous.job_id);
        setLive(emptyLive());
        if (finished?.status === "failed" || (finished?.http_status ?? 0) >= 400)
          setNotice(t("chat.failed"));
        else if (finished?.status === "cancelled") setNotice(t("chat.cancelled"));
        else if (
          finished?.result?.reply &&
          !history.some((m) => m.role === "assistant" && m.content === finished.result?.reply)
        )
          setNotice(finished.result.reply);
        void sessions.refresh();
      }
      setError(false);
    } catch {
      if (!disposed && version === revision) setError(true);
    } finally {
      if (!disposed && version === revision) setLoading(false);
    }
  }

  createEffect(current, (id) => {
    revision++;
    const myVersion = revision;
    setMessages([]);
    setTraces([]);
    setActiveTrace(null);
    setJobs([]);
    setLive(emptyLive());
    setNotice("");
    setError(false);
    setAtBottom(true);
    setLoading(Boolean(id));
    if (!id) return;
    void refresh(id, myVersion);

    const closeStream = connectSessionStream(id, {
      onSnapshot: ({ active }) => {
        if (disposed || myVersion !== revision) return;
        if (active) {
          setActiveTrace((prev) => {
            if (
              prev &&
              prev.run_id === active.run_id &&
              prev.status === "running" &&
              traceContentScore(prev) > traceContentScore(active)
            ) {
              return prev;
            }
            return active;
          });
        } else if (activeTrace()?.status === "running") {
          setActiveTrace(null);
          void refresh(id, myVersion);
        }
      },
      onTurnStarted: ({ trace }) => {
        if (disposed || myVersion !== revision) return;
        setLive(emptyLive());
        setNotice("");
        setActiveTrace(trace);
      },
      onStepUpsert: ({ run_id, step }) => {
        if (disposed || myVersion !== revision) return;
        setActiveTrace((prev) => {
          const base = prev && prev.run_id === run_id ? prev : makeFallbackRunningTrace(id, run_id);
          return applyStepUpsert(base, step);
        });
      },
      onReasoningDelta: ({ run_id, step_id, delta }) => {
        if (disposed || myVersion !== revision) return;
        setActiveTrace((prev) => {
          const base = prev && prev.run_id === run_id ? prev : makeFallbackRunningTrace(id, run_id);
          return applyStepDelta(base, step_id, "reasoning", delta);
        });
      },
      onTextDelta: ({ run_id, step_id, delta }) => {
        if (disposed || myVersion !== revision) return;
        setActiveTrace((prev) => {
          const base = prev && prev.run_id === run_id ? prev : makeFallbackRunningTrace(id, run_id);
          return applyStepDelta(base, step_id, "text", delta);
        });
      },
      onTurnFinished: ({ trace }) => {
        if (disposed || myVersion !== revision) return;
        setTraces((prev) => upsertTraceList(prev, trace));
        setActiveTrace(trace);
        setLive(emptyLive());
        void refresh(id, myVersion);
        void sessions.refresh();
      },
    });

    return () => closeStream();
  });

  createEffect(
    () => ({ state: location.state, templates: prompts.state().value }),
    ({ state, templates }) => {
      if (
        location.pathname !== "/chat" ||
        !state ||
        typeof state !== "object" ||
        !("promptSlug" in state) ||
        typeof state.promptSlug !== "string" ||
        !templates
      )
        return;
      const template = templates.find((item) => item.slug === state.promptSlug);
      if (template)
        setDraft((previous) =>
          previous.trim() ? `${previous}\n\n${template.content}` : template.content,
        );
      setCurrent(undefined);
      navigate("/chat", { replace: true, state: null });
    },
  );

  // Follow the thread bottom smoothly while the user is near the bottom.
  createEffect(
    () => [messages().length, activeTrace(), live(), sending()] as const,
    () => {
      if (!atBottom()) return;
      requestAnimationFrame(() => {
        if (scrollEl && atBottom()) {
          scrollEl.scrollTop = scrollEl.scrollHeight;
        }
      });
    },
  );

  let polling = false;
  const timer = setInterval(async () => {
    const id = current();
    if (!id || polling || sending()) return;
    polling = true;
    try {
      await refresh(id, revision);
    } finally {
      polling = false;
    }
  }, 2500);

  const unsub = subscribeSync((frame) => {
    const id = current();
    if (!id) return;
    if (frame.type === "stream_gap" && frame.run_id === live().run) {
      setLive((x) => ({ ...x, gap: true, text: "" }));
      return;
    }
    if (frame.type !== "stream" || frame.session !== id || typeof frame.run_id !== "string") return;
    if (live().run && live().run !== frame.run_id) return;
    if (frame.kind === "delta" && typeof frame.text === "string") {
      const text = frame.text;
      setLive((x) => ({
        ...x,
        run: frame.run_id,
        text: x.gap ? "" : (x.text + text).slice(0, 262144),
      }));
    }
    if (
      frame.kind === "tool_status" &&
      typeof frame.tool === "string" &&
      typeof frame.phase === "string"
    ) {
      const tool = frame.tool;
      const phase = frame.phase;
      setLive((x) => ({
        ...x,
        run: frame.run_id,
        tools: [...x.tools, { tool, phase }].slice(-100),
      }));
    }
  });

  const unsubDraft = subscribeChatDraftInsert((text) => {
    setDraft((previous) => (previous.trim() ? `${previous}\n${text}` : text));
  });

  onCleanup(() => {
    disposed = true;
    clearInterval(timer);
    clearTimeout(copyTimer);
    unsub();
    unsubDraft();
  });

  async function newThread() {
    try {
      const result = await post<{ session_id: string }>("/api/sessions", {});
      void sessions.refresh();
      return result.session_id;
    } catch {
      setNotice(t("chat.failed"));
      return undefined;
    }
  }

  async function send() {
    const text = draft().trim();
    if (!text || sending() || isTurnBusy() || loading()) return;
    setSending(true);
    setNotice("");
    setAtBottom(true);
    try {
      const id = current() ?? (await newThread());
      if (!id) return;
      if (current() !== id) navigate(`/chat/${encodeURIComponent(id)}`);
      const selected = agent();
      const result = await post<{ job_id: string }>(`${path(id)}/message?mode=async`, {
        message: text,
        ...(selected ? { agent: selected } : {}),
      });
      if (current() === id) {
        setDraft("");
        setJobs([
          { job_id: result.job_id, status: "running", label: `gateway:session_message:${id}` },
        ]);
        await refresh(id, revision);
      }
    } catch {
      setNotice(t("chat.failed"));
    } finally {
      setSending(false);
    }
  }

  async function stop() {
    const job = activeJob();
    if (!job) return;
    try {
      await post(`/api/jobs/${encodeURIComponent(job.job_id)}/cancel`);
      const id = current();
      if (id) await refresh(id, revision);
    } catch {
      setNotice(t("chat.failed"));
    }
  }

  const openArtifact = (value: Artifact) => {
    openArtifactInDrawer(value);
  };

  const activeProvider = () => defaults.state().value?.chat.provider ?? "";
  const activeModel = () => defaults.state().value?.chat.model || status.state().value?.model || "";
  const activeModelKey = () =>
    activeProvider() && activeModel() ? `${activeProvider()}\u001f${activeModel()}` : "";

  const reasoningKind = () => defaults.state().value?.chat.reasoning_kind ?? null;
  const reasoningLevels = () => defaults.state().value?.chat.reasoning_levels ?? [];
  const reasoningEffort = () => {
    const currentEffort = defaults.state().value?.chat.reasoning_effort;
    if (currentEffort) return currentEffort;
    return reasoningLevels()[0] ?? "";
  };

  const modelGroups = (): ModelOptionGroup[] => {
    const raw = models.state().value?.models ?? [];
    const configuredSet = new Set(
      (providers.state().value?.providers ?? []).map((p) => p.provider.trim()).filter(Boolean),
    );
    const curProvider = activeProvider().trim();
    const curModel = activeModel().trim();
    if (curProvider) configuredSet.add(curProvider);

    const byProvider = new Map<
      string,
      Map<string, { key: string; provider: string; model: string; custom: boolean }>
    >();

    const add = (provider: string, model: string, custom: boolean) => {
      const p = provider.trim();
      const m = model.trim();
      if (!p || !m || m === "*") return;
      if (!configuredSet.has(p)) return;
      let bucket = byProvider.get(p);
      if (!bucket) {
        bucket = new Map();
        byProvider.set(p, bucket);
      }
      if (!bucket.has(m)) {
        bucket.set(m, { key: `${p}\u001f${m}`, provider: p, model: m, custom });
      }
    };

    if (curProvider && curModel) {
      add(curProvider, curModel, false);
    }

    for (const entry of raw) {
      const providerName = entry.provider.trim();
      if (!configuredSet.has(providerName)) continue;
      const ops = Object.values(entry.operations ?? {});
      if (ops.some((val) => val.includes("retired"))) continue;
      const chatOp = entry.operations?.chat;
      if (chatOp?.toLowerCase().includes("unsupported")) continue;
      const isCustom = Boolean(entry.source && !entry.source.includes("catalog"));
      add(providerName, entry.model, isCustom);
    }

    const providerNames = [...byProvider.keys()].sort((a, b) => {
      if (a === curProvider && b !== curProvider) return -1;
      if (b === curProvider && a !== curProvider) return 1;
      return a.localeCompare(b);
    });

    return providerNames.map((provider) => {
      const items = [...(byProvider.get(provider)?.values() ?? [])];
      return { provider, models: items };
    });
  };

  async function selectModel(provider: string, model: string) {
    if (switchingModel() || (provider === activeProvider() && model === activeModel())) return;
    setSwitchingModel(true);
    try {
      await put("/api/defaults", { provider, model });
      await Promise.all([
        defaults.refresh(),
        status.refresh(),
        models.refresh(),
        providers.refresh(),
      ]);
    } catch (cause) {
      toast(describeError(cause), "danger");
    } finally {
      setSwitchingModel(false);
    }
  }

  async function selectReasoning(level: string) {
    const provider = activeProvider().trim();
    const model = activeModel().trim();
    if (!provider || !model || !level || switchingReasoning()) return;
    const kind = reasoningKind();
    setSwitchingReasoning(true);
    try {
      await put("/api/defaults", {
        provider,
        model,
        settings: kind === "reasoning_effort" ? { reasoning_effort: level } : { level },
      });
      await Promise.all([defaults.refresh(), status.refresh()]);
    } catch (cause) {
      toast(describeError(cause), "danger");
    } finally {
      setSwitchingReasoning(false);
    }
  }

  const pairedTraces = createMemo(() => pairTracesWithMessages(messages(), traces()));

  const pairedRunIds = createMemo(() => {
    const ids = new Set<string>();
    for (const tr of pairedTraces().values()) {
      ids.add(tr.run_id);
    }
    return ids;
  });

  const activeTraceAlreadyInMessages = () => {
    const trace = activeTrace();
    if (!trace || trace.status === "running") return false;
    if (pairedRunIds().has(trace.run_id)) return true;
    if (
      trace.assistant_message_id &&
      messages().some((m) => m.message_id === trace.assistant_message_id)
    ) {
      return true;
    }
    return false;
  };

  const showLiveBlock = () => {
    const trace = activeTrace();
    if (trace && !activeTraceAlreadyInMessages()) return true;
    return Boolean(activeJob() || sending());
  };

  const liveSplit = () => {
    const trace = activeTrace();
    return trace ? splitTurnSteps(trace) : null;
  };

  const latestFallbackTool = () => {
    const tools = live().tools;
    const last = tools[tools.length - 1];
    return last ? last.tool : null;
  };

  const activeSessionTitle = () => {
    const id = current();
    if (!id) return t("nav.chat");
    const found = (sessions.state().value ?? []).find((s) => s.session_id === id);
    const raw = found?.last_message_preview || id;
    return (
      raw
        .replace(/^[\s#*-]+/, "")
        .replace(/[*_`]+/g, "")
        .trim() || id
    );
  };

  const showEmptyHero = () =>
    !loading() &&
    !isTurnBusy() &&
    !sending() &&
    (!current() || (messages().length === 0 && !activeTrace()));

  const heroTitle = () =>
    diyProfile().brand.welcome_hero.trim() || diyProfile().brand.title.trim() || "PRX";

  const quickPrompts = () => (prompts.state().value ?? []).slice(0, 4);

  const drawerTabActive = (tab: "files" | "changes" | "terminal" | "plugins") =>
    rightDrawerOpen() && rightDrawerTab() === tab;

  return (
    <div class="flex h-full min-h-0 min-w-0 flex-col bg-bg">
      {/* Slim dsh-style Conversation Header (no heavy bar, quick right-drawer triggers) */}
      <header class="flex h-12 shrink-0 items-center gap-2 border-b border-line/60 bg-bg/90 px-4">
        <button
          type="button"
          aria-label={t("navigation")}
          onClick={() => setMobileDrawerOpen(true)}
          class="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-secondary hover:bg-subtle hover:text-primary md:hidden"
        >
          <Icon icon={Menu} size={17} />
        </button>

        <h1 class="min-w-0 truncate text-[0.9rem] font-semibold text-primary">
          <bdi>{activeSessionTitle()}</bdi>
        </h1>

        <span aria-hidden="true" class="text-line">
          /
        </span>

        <label class="inline-flex shrink-0 items-center gap-1 text-[0.8125rem] text-secondary">
          <select
            aria-label={t("chat.agent")}
            class="prx-select-ghost max-w-36"
            disabled={sending() || isTurnBusy()}
            value={agent()}
            onChange={(e) => setAgent(e.currentTarget.value)}
          >
            <option value="">{t("chat.main")}</option>
            <For each={agents.state().value?.agents ?? []}>
              {(item) => <option value={item.name}>{item.name}</option>}
            </For>
          </select>
        </label>

        <SlotHost slot="chat.toolbar" context={{ sessionId: current() }} />
        <SlotHost slot="statusBar" />

        {/* Right Inspector Drawer quick tab triggers (shown when drawer is collapsed, matching dsh) */}
        <Show when={!rightDrawerOpen()}>
          <div class="ms-auto flex shrink-0 items-center gap-0.5">
            <button
              type="button"
              title={t("chat.files")}
              aria-label={t("chat.files")}
              aria-pressed={drawerTabActive("files") ? "true" : "false"}
              onClick={() => toggleRightDrawer("files")}
              class="inline-flex h-8 items-center gap-1.5 rounded-lg px-2 text-[0.78rem] font-medium text-secondary transition-colors hover:bg-subtle/70 hover:text-primary"
            >
              <Icon icon={FolderOpen} size={15} />
              <span class="hidden lg:inline">{t("chat.files")}</span>
            </button>

            <button
              type="button"
              title={t("nav.changes")}
              aria-label={t("nav.changes")}
              aria-pressed={drawerTabActive("changes") ? "true" : "false"}
              onClick={() => toggleRightDrawer("changes")}
              class="inline-flex h-8 items-center gap-1.5 rounded-lg px-2 text-[0.78rem] font-medium text-secondary transition-colors hover:bg-subtle/70 hover:text-primary"
            >
              <Icon icon={GitCompare} size={15} />
              <span class="hidden xl:inline">{t("nav.changes")}</span>
            </button>

            <button
              type="button"
              title={t("nav.terminals")}
              aria-label={t("nav.terminals")}
              aria-pressed={drawerTabActive("terminal") ? "true" : "false"}
              onClick={() => toggleRightDrawer("terminal")}
              class="inline-flex h-8 items-center gap-1.5 rounded-lg px-2 text-[0.78rem] font-medium text-secondary transition-colors hover:bg-subtle/70 hover:text-primary"
            >
              <Icon icon={Terminal} size={15} />
              <span class="hidden xl:inline">{t("nav.terminals")}</span>
            </button>

            <button
              type="button"
              title={t("slot.sidebarNav")}
              aria-label={t("slot.sidebarNav")}
              aria-pressed={drawerTabActive("plugins") ? "true" : "false"}
              onClick={() => toggleRightDrawer("plugins")}
              class="inline-flex h-8 w-8 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle/70 hover:text-primary"
            >
              <Icon icon={Boxes} size={15} />
            </button>

            <button
              type="button"
              title={t("chat.canvas")}
              aria-label={t("chat.canvas")}
              aria-expanded="false"
              onClick={() => toggleRightDrawer()}
              class="inline-flex h-8 w-8 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle/70 hover:text-primary"
            >
              <Icon icon={PanelRight} size={16} />
            </button>
          </div>
        </Show>
      </header>

      <SlotHost slot="session.dashboard" context={{ sessionId: current() }} />

      <Show
        when={!showEmptyHero()}
        fallback={
          <div class="flex min-h-0 flex-1 flex-col items-center justify-center overflow-y-auto px-4 pb-16 pt-6">
            <div class="mb-7 flex max-w-lg flex-col items-center gap-3.5 text-center">
              <div class="flex h-12 w-12 items-center justify-center rounded-2xl bg-selected text-accent shadow-[var(--prx-shadow-sm)]">
                <Icon icon={Sparkles} size={22} />
              </div>
              <div class="grid gap-1.5">
                <h2 class="prx-editorial-heading text-[2.15rem] leading-tight text-primary">
                  {heroTitle()}
                </h2>
                <p class="text-[0.9375rem] text-secondary">{t("chat.select")}</p>
              </div>
            </div>
            <Composer
              value={draft()}
              onInput={setDraft}
              onSend={() => void send()}
              busy={sending() || isTurnBusy()}
              disabled={loading()}
              onStop={() => void stop()}
              canStop={Boolean(activeJob())}
              templates={prompts.state().value ?? []}
              modelGroups={modelGroups()}
              activeModelKey={activeModelKey()}
              switchingModel={switchingModel()}
              onSelectModel={(provider, model) => void selectModel(provider, model)}
              reasoningLevels={reasoningLevels()}
              reasoningEffort={reasoningEffort()}
              switchingReasoning={switchingReasoning()}
              onSelectReasoning={(level) => void selectReasoning(level)}
            />
            <Show when={quickPrompts().length > 0}>
              <div class="mt-2 flex max-w-[44rem] flex-wrap justify-center gap-2 px-4">
                <For each={quickPrompts()}>
                  {(tpl) => (
                    <button
                      type="button"
                      onClick={() => setDraft(tpl.content)}
                      class="rounded-full border border-line bg-card px-3.5 py-1.5 text-[0.8125rem] text-secondary shadow-[var(--prx-shadow-sm)] transition-colors hover:border-input-border hover:text-primary"
                    >
                      {tpl.title}
                    </button>
                  )}
                </For>
              </div>
            </Show>
          </div>
        }
      >
        <div class="relative flex min-h-0 flex-1 flex-col">
          <div
            ref={scrollEl}
            onScroll={handleScroll}
            class="flex min-h-0 flex-1 flex-col overflow-y-auto"
          >
            <div class="mx-auto flex w-full max-w-[780px] flex-1 flex-col gap-7 px-5 py-8 sm:px-8">
              <Show when={loading()}>
                <div
                  class="mx-auto my-auto flex items-center gap-2 text-sm text-secondary"
                  role="status"
                >
                  <span class="h-2 w-2 animate-pulse rounded-full bg-accent" />
                  <span>{t("common.loading")}</span>
                </div>
              </Show>

              <Show when={error()}>
                <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
                  {t("state.loadFailed")}
                </p>
              </Show>

              <For
                each={messages()}
                keyed={(message) => message.message_id ?? `${message.role}:${message.timestamp}`}
              >
                {(message, index) => {
                  const isUser = () => message().role === "user";
                  const msgKey = () => message().message_id || `${index()}-${message().timestamp}`;
                  const trace = () => (!isUser() ? pairedTraces().get(index()) : undefined);
                  const isCopied = () => copiedKey() === msgKey();
                  return (
                    <article
                      class={`group min-w-0 ${
                        isUser()
                          ? "ms-auto max-w-[82%] rounded-2xl bg-subtle px-4 py-3 text-primary"
                          : "w-full py-0.5"
                      }`}
                    >
                      <Show when={!isUser() && trace()}>
                        {(tr) => (
                          <TurnProcess trace={tr()} live={false} onArtifact={openArtifact} />
                        )}
                      </Show>

                      <div class={isUser() ? "text-[0.9375rem] leading-relaxed" : "leading-[1.72]"}>
                        <MarkdownAst text={message().content} onArtifact={openArtifact} />
                      </div>

                      <footer
                        class={`mt-2 flex flex-wrap items-center gap-1 transition-opacity ${
                          isUser()
                            ? "justify-end opacity-0 group-hover:opacity-100"
                            : "opacity-75 group-hover:opacity-100"
                        }`}
                      >
                        <button
                          type="button"
                          onClick={() => copyMessage(msgKey(), message().content)}
                          class="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[0.75rem] text-secondary transition-colors hover:bg-subtle hover:text-primary"
                        >
                          <Icon
                            icon={isCopied() ? Check : Copy}
                            size={12}
                            class={isCopied() ? "text-success" : undefined}
                          />
                          <span>{isCopied() ? t("chat.copied") : t("chat.copy")}</span>
                        </button>

                        <Show when={!isUser() && trace()}>
                          {(tr) => <TurnUsagePill trace={tr()} />}
                        </Show>

                        <SlotHost
                          slot="chat.messageAction"
                          context={{
                            sessionId: current(),
                            role: message().role,
                            messageId: message().message_id,
                          }}
                        />
                      </footer>
                    </article>
                  );
                }}
              </For>

              <Show when={showLiveBlock()}>
                <section aria-live="polite" class="min-w-0 py-0.5">
                  <Show
                    when={activeTrace()}
                    fallback={
                      <div class="grid gap-3">
                        <Show when={live().gap}>
                          <p class="text-sm text-warning">{t("chat.streamGap")}</p>
                        </Show>
                        <Show when={live().tools.length > 0}>
                          <div class="flex flex-wrap gap-1.5">
                            <For each={live().tools}>
                              {(item) => (
                                <span class="rounded-full bg-subtle px-3 py-1 font-mono text-[0.75rem] text-secondary">
                                  <bdi>{item.tool}</bdi> · <bdi>{item.phase}</bdi>
                                </span>
                              )}
                            </For>
                          </div>
                        </Show>
                        <Show when={live().text}>
                          <div class="leading-[1.72]">
                            <MarkdownAst text={live().text} onArtifact={openArtifact} />
                          </div>
                        </Show>
                        <RunningStatusRow fallbackTool={latestFallbackTool()} />
                      </div>
                    }
                  >
                    {(trace) => (
                      <div class="grid gap-2">
                        <TurnProcess trace={trace()} live={true} onArtifact={openArtifact} />
                        <Show when={liveSplit()?.tailText}>
                          {(text) => (
                            <div class="leading-[1.72]">
                              <MarkdownAst text={text()} onArtifact={openArtifact} />
                            </div>
                          )}
                        </Show>
                        <Show when={trace().error}>
                          {(err) => (
                            <p
                              role="alert"
                              class="rounded-xl border border-danger/25 bg-danger/8 px-3.5 py-2.5 font-mono text-[0.8rem] text-danger"
                            >
                              {err()}
                            </p>
                          )}
                        </Show>
                        <Show when={trace().status === "running" || Boolean(activeJob())}>
                          <RunningStatusRow startedAt={trace().started_at} trace={trace()} />
                        </Show>
                      </div>
                    )}
                  </Show>
                </section>
              </Show>

              <Show when={notice()}>
                <p
                  role="status"
                  class="whitespace-pre-wrap break-words rounded-xl bg-subtle px-4 py-3 text-sm text-secondary"
                >
                  {notice()}
                </p>
              </Show>
            </div>
          </div>

          <Show when={!atBottom()}>
            <div class="pointer-events-none absolute inset-x-0 bottom-3 flex justify-center">
              <button
                type="button"
                aria-label={t("chat.scrollToBottom")}
                title={t("chat.scrollToBottom")}
                onClick={() => scrollToBottom(true)}
                class="pointer-events-auto inline-flex h-9 w-9 items-center justify-center rounded-full border border-line bg-card/95 text-secondary shadow-[var(--prx-shadow-md)] backdrop-blur-xs transition-all hover:border-input-border hover:text-primary"
              >
                <Icon icon={ArrowDown} size={16} />
              </button>
            </div>
          </Show>
        </div>

        <SessionStatsBar traces={traces()} activeTrace={activeTrace()} />

        <Composer
          value={draft()}
          onInput={setDraft}
          onSend={() => void send()}
          busy={sending() || isTurnBusy()}
          disabled={loading()}
          onStop={() => void stop()}
          canStop={Boolean(activeJob())}
          templates={prompts.state().value ?? []}
          modelGroups={modelGroups()}
          activeModelKey={activeModelKey()}
          switchingModel={switchingModel()}
          onSelectModel={(provider, model) => void selectModel(provider, model)}
          reasoningLevels={reasoningLevels()}
          reasoningEffort={reasoningEffort()}
          switchingReasoning={switchingReasoning()}
          onSelectReasoning={(level) => void selectReasoning(level)}
        />
      </Show>
    </div>
  );
}
