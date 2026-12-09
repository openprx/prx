import { useLocation, useNavigate } from "@solidjs/router";
import { Sparkles } from "lucide";
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { ActivityDock } from "../components/chat/ActivityDock";
import { ChatHeader } from "../components/chat/ChatHeader";
import { ChatTranscript } from "../components/chat/ChatTranscript";
import { Composer, type ModelOptionGroup } from "../components/chat/Composer";
import { readStoredChatWidth } from "../components/chat/ConversationWidthControls";
import {
  buildChatModelGroups,
  buildNavTurns,
  buildUserTurnIndexByMsg,
  emptyLive,
  findLatestAssistantIndex,
  type Job,
  type Live,
  MAX_ATTACHMENT_BYTES,
  MAX_ATTACHMENTS,
  readStoredDetailLevel,
  readStoredEnterMode,
  traceContentScore,
} from "../components/chat/chatHelpers";
import { buildChatSessionStreamHandlers } from "../components/chat/chatStreamHandlers";
import type { Artifact } from "../components/chat/MarkdownAst";
import { SessionStatsBar } from "../components/chat/SessionStatsBar";
import type { TurnNavItem } from "../components/chat/TurnNavigator";
import { Icon } from "../components/ui/icon";
import { toast } from "../components/ui/toast";
import { diyProfile, subscribeChatDraftInsert } from "../diy/store";
import { t } from "../i18n";
import { describeError } from "../i18n/errors";
import {
  type A2UiSurface,
  type ActivitySnapshot,
  type CustomEventEntry,
  cleanSessionTitle,
  computeActivityPercent,
  extractLatestProgressActivity,
  extractSurfacesFromTrace,
  mergeSurfaces,
  parseA2UiUserSubmission,
  parseClientAction,
  type RawEventEntry,
} from "../lib/a2ui";
import { get, post, postForm, put, releaseBrowserSession } from "../lib/api";
import {
  type ChatDetailLevel,
  type ChatEnterMode,
  type ChatMessage,
  type ContextMeterSnapshot,
  connectSessionStream,
  pairTracesWithMessages,
  type SessionTracesResponse,
  type TurnTrace,
} from "../lib/chatTrace";
import { executeClientAction } from "../lib/clientTools";
import { subscribeSync } from "../lib/live";
import { agents, defaults, models, prompts, providers, sessions, status } from "../lib/store";
import {
  openArtifactInDrawer,
  openBrowserDrawer,
  setBrowserTakeoverNotice,
} from "../lib/workspace";
import { SlotHost } from "../slots/SlotHost";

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
  const [attachments, setAttachments] = createSignal<File[]>([]);
  const [agent, setAgent] = createSignal("");

  createEffect(
    () => ({ pathname: location.pathname, search: location.search }),
    ({ pathname, search }) => {
      if (pathname !== "/" && pathname !== "/chat" && !pathname.startsWith("/chat/")) return;
      const params = new URLSearchParams(search);
      const browserSession = params.get("browser_session")?.trim();
      if (browserSession) {
        openBrowserDrawer(browserSession);
      }
      if (pathname === "/") return;
      const requested = params.get("agent")?.trim();
      if (!requested) return;
      setAgent(requested);
      if (!(agents.state().value?.agents ?? []).some((item) => item.name === requested)) {
        void agents.refresh();
      }
      if (pathname === "/chat") {
        setCurrent(undefined);
        navigate("/chat", { replace: true });
      }
    },
  );
  const [detailLevel, setDetailLevel] = createSignal<ChatDetailLevel>(readStoredDetailLevel());
  const [chatWidth, setChatWidth] = createSignal<number>(readStoredChatWidth());
  const [enterMode, setEnterMode] = createSignal<ChatEnterMode>(readStoredEnterMode());
  const [messages, setMessages] = createSignal<ChatMessage[]>([]);
  const [traces, setTraces] = createSignal<TurnTrace[]>([]);
  const [activeTrace, setActiveTrace] = createSignal<TurnTrace | null>(null);
  const [contextMeter, setContextMeter] = createSignal<ContextMeterSnapshot | null>(null);
  const [liveSurfaces, setLiveSurfaces] = createSignal<A2UiSurface[]>([]);
  const [liveActivity, setLiveActivity] = createSignal<ActivitySnapshot | null>(null);
  const [dismissedActivityId, setDismissedActivityId] = createSignal<string | null>(null);
  const [liveCustomEvents, setLiveCustomEvents] = createSignal<CustomEventEntry[]>([]);
  const [rawEvents, setRawEvents] = createSignal<RawEventEntry[]>([]);
  const [submittedSurfaces, setSubmittedSurfaces] = createSignal<Record<string, string>>({});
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
  const [activeTurnIndex, setActiveTurnIndex] = createSignal(0);

  let scrollEl: HTMLDivElement | undefined;
  let scrollRaf: number | null = null;
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let revision = 0;
  let disposed = false;
  let customEventSeq = 0;
  const executedActionIds = new Set<string>();

  const activeJob = () => jobs().find((j) => j.status === "running");
  const isTurnBusy = () => Boolean(activeJob() || activeTrace()?.status === "running");
  const path = (id: string) => `/api/sessions/${encodeURIComponent(id)}` as const;

  const updateDetailLevel = (next: ChatDetailLevel) => {
    setDetailLevel(next);
    try {
      localStorage.setItem("prx.chat.detail", next);
    } catch {
      // Ignore storage errors.
    }
  };

  const toggleEnterMode = () => {
    const next: ChatEnterMode = enterMode() === "enter" ? "mod-enter" : "enter";
    setEnterMode(next);
    try {
      localStorage.setItem("prx.chat.enter", next);
    } catch {
      // Ignore storage errors.
    }
  };

  const addFiles = (incoming: FileList | File[]) => {
    const list = Array.from(incoming);
    if (list.length === 0) return;
    setAttachments((prev) => {
      const next = prev.slice();
      for (const file of list) {
        if (next.length >= MAX_ATTACHMENTS) {
          toast(t("chat.attachLimitCount", { max: MAX_ATTACHMENTS }), "danger");
          break;
        }
        if (file.size > MAX_ATTACHMENT_BYTES) {
          toast(t("chat.attachLimitSize", { max: 20, name: file.name }), "danger");
          continue;
        }
        next.push(file);
      }
      return next;
    });
  };

  const removeAttachment = (index: number) => {
    setAttachments((prev) => prev.filter((_, i) => i !== index));
  };

  const scrollToBottom = (smooth = false) => {
    if (!scrollEl) return;
    scrollEl.scrollTo({
      top: scrollEl.scrollHeight,
      behavior: smooth ? "smooth" : "auto",
    });
    setAtBottom(true);
  };

  const updateActiveTurnFromScroll = () => {
    if (!scrollEl) return;
    const nodes = scrollEl.querySelectorAll<HTMLElement>("[data-turn-index]");
    if (nodes.length === 0) return;
    const containerRect = scrollEl.getBoundingClientRect();
    const anchorY = containerRect.top + containerRect.height * 0.28;
    let best = 0;
    for (const node of nodes) {
      const idx = Number.parseInt(node.dataset.turnIndex ?? "", 10);
      if (!Number.isFinite(idx)) continue;
      if (node.getBoundingClientRect().top <= anchorY) {
        best = idx;
      } else {
        break;
      }
    }
    setActiveTurnIndex(best);
  };

  const handleScroll = () => {
    if (!scrollEl) return;
    const distance = scrollEl.scrollHeight - scrollEl.scrollTop - scrollEl.clientHeight;
    setAtBottom(distance < 96);
    if (scrollRaf === null) {
      scrollRaf = requestAnimationFrame(() => {
        scrollRaf = null;
        updateActiveTurnFromScroll();
      });
    }
  };

  const scrollToTurn = (turnIndex: number) => {
    if (!scrollEl) return;
    const target = scrollEl.querySelector<HTMLElement>(`[data-turn-index="${turnIndex}"]`);
    if (!target) return;
    target.scrollIntoView({ behavior: "smooth", block: "start" });
    setActiveTurnIndex(turnIndex);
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
      const [historyRes, workRes, traceRes] = await Promise.allSettled([
        get<ChatMessage[]>(`${path(id)}/messages?limit=500`),
        get<{ jobs: Job[] }>("/api/jobs"),
        get<SessionTracesResponse>(`${path(id)}/traces`),
      ]);
      if (disposed || version !== revision) return;
      const tracePayload = traceRes.status === "fulfilled" ? traceRes.value : null;
      const work = workRes.status === "fulfilled" ? workRes.value : { jobs: jobs() };
      const next = work.jobs.filter((j) => j.label === `gateway:session_message:${id}`);
      const previous = activeJob();

      if (tracePayload) {
        const fetchedTraces = Array.isArray(tracePayload.traces) ? tracePayload.traces : [];
        setTraces((prev) =>
          JSON.stringify(prev) === JSON.stringify(fetchedTraces) ? prev : fetchedTraces,
        );
        if (tracePayload.context !== undefined) {
          setContextMeter(tracePayload.context ?? null);
        }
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

      if (historyRes.status !== "fulfilled") {
        setError(true);
        return;
      }
      const history = historyRes.value;
      setMessages((prev) => (JSON.stringify(prev) === JSON.stringify(history) ? prev : history));
      setJobs(next);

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

  const runLiveClientAction = (raw: unknown, fallbackId?: string) => {
    const parsed = parseClientAction(raw);
    if (!parsed) return;
    const dedupKey =
      parsed.tool_call_id || fallbackId || `${parsed.action}:${JSON.stringify(parsed.params)}`;
    if (executedActionIds.has(dedupKey)) return;
    executedActionIds.add(dedupKey);
    executeClientAction(parsed, {
      navigate: (target) => navigate(target),
      setDraft: (text) => setDraft(text),
      setDetailMode: (mode) => updateDetailLevel(mode),
    });
  };

  createEffect(current, (id) => {
    revision++;
    const myVersion = revision;
    setMessages([]);
    setTraces([]);
    setActiveTrace(null);
    setContextMeter(null);
    setLiveSurfaces([]);
    setLiveActivity(null);
    setDismissedActivityId(null);
    setLiveCustomEvents([]);
    setRawEvents([]);
    setSubmittedSurfaces({});
    executedActionIds.clear();
    setAttachments([]);
    setJobs([]);
    setLive(emptyLive());
    setNotice("");
    setError(false);
    setAtBottom(true);
    setActiveTurnIndex(0);
    setLoading(Boolean(id));
    if (!id) return;
    void refresh(id, myVersion);

    const closeStream = connectSessionStream(
      id,
      buildChatSessionStreamHandlers({
        sessionId: id,
        isCurrent: () => !disposed && myVersion === revision,
        getActiveTrace: activeTrace,
        setActiveTrace,
        setTraces,
        setContextMeter,
        setMessages,
        setDismissedActivityId,
        setLiveActivity,
        setLiveSurfaces,
        setLiveCustomEvents,
        setRawEvents,
        setLive,
        setNotice,
        nextEventId: (prefix) => `${prefix}-${++customEventSeq}`,
        runLiveClientAction,
        refreshSession: () => {
          void refresh(id, myVersion);
        },
      }),
    );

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
    if (scrollRaf !== null) cancelAnimationFrame(scrollRaf);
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

  async function submitMessage(text: string, files: File[], clearDraftOnSuccess: boolean) {
    const trimmed = text.trim();
    if ((!trimmed && files.length === 0) || sending() || isTurnBusy() || loading()) return;
    setSending(true);
    setNotice("");
    setAtBottom(true);
    try {
      const id = current() ?? (await newThread());
      if (!id) return;
      if (current() !== id) navigate(`/chat/${encodeURIComponent(id)}`);
      const selected = agent();
      let result: { job_id: string };
      if (files.length > 0) {
        const form = new FormData();
        form.append("message", trimmed);
        if (selected) form.append("agent", selected);
        for (const file of files) {
          form.append("files", file);
        }
        result = await postForm<{ job_id: string }>(`${path(id)}/message?mode=async`, form);
      } else {
        result = await post<{ job_id: string }>(`${path(id)}/message?mode=async`, {
          message: trimmed,
          ...(selected ? { agent: selected } : {}),
        });
      }
      if (current() === id) {
        if (clearDraftOnSuccess) {
          setDraft("");
          setAttachments([]);
        }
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

  async function send() {
    await submitMessage(draft(), attachments(), true);
  }

  async function sendDirectPrompt(prompt: string) {
    await submitMessage(prompt, [], false);
  }

  const handleSurfaceRespond = (surfaceId: string, message: string, summary: string) => {
    setSubmittedSurfaces((prev) => ({ ...prev, [surfaceId]: summary }));
    void sendDirectPrompt(message);
  };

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

  const [releasingBrowser, setReleasingBrowser] = createSignal(false);
  const handleReleaseBrowserTakeover = async (sessionId: string) => {
    if (!sessionId || releasingBrowser()) return;
    setReleasingBrowser(true);
    try {
      await releaseBrowserSession(sessionId);
      setBrowserTakeoverNotice(null);
    } catch (cause) {
      toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
    } finally {
      setReleasingBrowser(false);
    }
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

  const modelGroups = (): ModelOptionGroup[] =>
    buildChatModelGroups(
      models.state().value?.models ?? [],
      providers.state().value?.providers ?? [],
      activeProvider(),
      activeModel(),
    );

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
  const latestAssistantIndex = createMemo(() => findLatestAssistantIndex(messages()));
  const userTurnIndexByMsg = createMemo(() => buildUserTurnIndexByMsg(messages()));
  const navTurns = createMemo<TurnNavItem[]>(() => buildNavTurns(messages()));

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

  const mergedLiveSurfaces = createMemo(() => {
    const trace = activeTrace();
    const fromTrace = trace ? extractSurfacesFromTrace(trace) : [];
    return mergeSurfaces([fromTrace, liveSurfaces()]);
  });

  const hydratedSubmittedSurfaces = createMemo<Record<string, string>>(() => {
    const merged: Record<string, string> = {};
    for (const msg of messages()) {
      if (msg.role !== "user") continue;
      const parsed = parseA2UiUserSubmission(msg.content);
      if (parsed) {
        merged[parsed.surfaceId] = parsed.summary;
      }
    }
    return { ...merged, ...submittedSurfaces() };
  });

  const effectiveActivity = createMemo<ActivitySnapshot | null>(() => {
    const busy = isTurnBusy() || sending();
    const liveAct = liveActivity();
    if (liveAct && liveAct.items.length > 0) {
      if (dismissedActivityId() === liveAct.messageId) return null;
      const pct = computeActivityPercent(liveAct.items, liveAct.percent);
      if (busy || pct < 100) return liveAct;
      if (liveAct.activityType === "EXECUTION") return liveAct;
      return null;
    }
    const candidate = extractLatestProgressActivity(activeTrace(), traces());
    if (!candidate || candidate.items.length === 0) return null;
    if (dismissedActivityId() === candidate.messageId) return null;
    const pct = computeActivityPercent(candidate.items, candidate.percent);
    // Avoid duplicating a 100%-settled progress card right below its inline A2UI surface.
    if (!busy && pct >= 100) return null;
    return candidate;
  });

  const activeSessionTitle = () => {
    const id = current();
    if (!id) return t("nav.chat");
    const found = (sessions.state().value ?? []).find((s) => s.session_id === id);
    return cleanSessionTitle(found?.last_message_preview, id);
  };

  const showEmptyHero = () =>
    !loading() &&
    !isTurnBusy() &&
    !sending() &&
    (!current() || (messages().length === 0 && !activeTrace()));

  const heroTitle = () =>
    diyProfile().brand.welcome_hero.trim() || diyProfile().brand.title.trim() || "PRX";

  const quickPrompts = () => (prompts.state().value ?? []).slice(0, 4);

  return (
    <div
      class="flex h-full min-h-0 min-w-0 flex-col bg-bg"
      style={{ "--prx-chat-width": `${chatWidth()}px` }}
    >
      <ChatHeader
        title={activeSessionTitle()}
        sessionId={current()}
        agent={agent()}
        onAgentChange={setAgent}
        onCreateAgent={() => navigate("/agents?new=1")}
        detailLevel={detailLevel()}
        onDetailLevelChange={updateDetailLevel}
        busy={sending() || isTurnBusy()}
      />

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
              attachments={attachments()}
              onAddFiles={addFiles}
              onRemoveAttachment={removeAttachment}
              enterMode={enterMode()}
              onToggleEnterMode={toggleEnterMode}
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
        <ChatTranscript
          sessionId={current()}
          chatWidth={chatWidth()}
          onChatWidthChange={setChatWidth}
          navTurns={navTurns()}
          activeTurnIndex={activeTurnIndex()}
          onSelectTurn={scrollToTurn}
          onScrollRef={(el) => {
            scrollEl = el;
          }}
          onScroll={handleScroll}
          loading={loading()}
          error={error()}
          messages={messages()}
          pairedTraces={pairedTraces()}
          userTurnIndexByMsg={userTurnIndexByMsg()}
          latestAssistantIndex={latestAssistantIndex()}
          copiedKey={copiedKey()}
          onCopyMessage={copyMessage}
          detailLevel={detailLevel()}
          busy={sending() || isTurnBusy()}
          hasActiveJob={Boolean(activeJob())}
          showLiveBlock={showLiveBlock()}
          activeTrace={activeTrace()}
          live={live()}
          mergedLiveSurfaces={mergedLiveSurfaces()}
          hydratedSubmittedSurfaces={hydratedSubmittedSurfaces()}
          liveCustomEvents={liveCustomEvents()}
          rawEvents={rawEvents()}
          notice={notice()}
          atBottom={atBottom()}
          onScrollToBottom={() => scrollToBottom(true)}
          onApprovalResolved={() => {
            const id = current();
            if (id) void refresh(id, revision);
          }}
          onArtifact={openArtifact}
          onSurfaceRespond={handleSurfaceRespond}
          onRegenerate={(promptText) => void sendDirectPrompt(promptText)}
          releasingBrowser={releasingBrowser()}
          onReleaseBrowserTakeover={(sessionId) => void handleReleaseBrowserTakeover(sessionId)}
        />

        <ActivityDock
          activity={effectiveActivity()}
          onDismiss={() => {
            const act = effectiveActivity();
            if (act) setDismissedActivityId(act.messageId);
          }}
        />

        <SessionStatsBar
          traces={traces()}
          activeTrace={activeTrace()}
          context={contextMeter()}
          onCompact={() => void sendDirectPrompt("/compact")}
          busy={sending() || isTurnBusy()}
        />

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
          attachments={attachments()}
          onAddFiles={addFiles}
          onRemoveAttachment={removeAttachment}
          enterMode={enterMode()}
          onToggleEnterMode={toggleEnterMode}
        />
      </Show>
    </div>
  );
}
