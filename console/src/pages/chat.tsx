import { useLocation, useNavigate } from "@solidjs/router";
import { Boxes, Copy, FolderOpen, GitCompare, Menu, PanelRight, Sparkles, Terminal } from "lucide";
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { Composer, type ModelOptionGroup } from "../components/chat/Composer";
import { type Artifact, MarkdownAst } from "../components/chat/MarkdownAst";
import { Icon } from "../components/ui/icon";
import { toast } from "../components/ui/toast";
import { diyProfile, subscribeChatDraftInsert } from "../diy/store";
import { t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, post, put } from "../lib/api";
import { subscribeSync } from "../lib/live";
import { agents, defaults, models, prompts, sessions, status } from "../lib/store";
import {
  openArtifactInDrawer,
  rightDrawerOpen,
  rightDrawerTab,
  setMobileDrawerOpen,
  toggleRightDrawer,
} from "../lib/workspace";
import { SlotHost } from "../slots/SlotHost";

type Message = { role: string; content: string; timestamp: string; message_id?: string };
type Job = {
  job_id: string;
  label: string;
  status: string;
  http_status?: number;
  result?: { reply?: string; status?: string };
};
type Live = { text: string; tools: { tool: string; phase: string }[]; gap: boolean; run?: string };
const emptyLive = (): Live => ({ text: "", tools: [], gap: false });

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
        else if (
          !location.state ||
          !(typeof location.state === "object" && "promptSlug" in location.state)
        ) {
          setCurrent(undefined);
        } else setCurrent(undefined);
      }
    },
  );
  const [draft, setDraft] = createSignal("");
  const [agent, setAgent] = createSignal("");
  const [messages, setMessages] = createSignal<Message[]>([]);
  const [jobs, setJobs] = createSignal<Job[]>([]);
  const [live, setLive] = createSignal<Live>(emptyLive());
  const [sending, setSending] = createSignal(false);
  const [switchingModel, setSwitchingModel] = createSignal(false);
  const [error, setError] = createSignal(false);
  const [loading, setLoading] = createSignal(false);
  const [notice, setNotice] = createSignal("");
  let revision = 0;
  let disposed = false;
  const activeJob = () => jobs().find((j) => j.status === "running");
  const path = (id: string) => `/api/sessions/${encodeURIComponent(id)}` as const;

  async function refresh(id: string, version: number) {
    try {
      const [history, work] = await Promise.all([
        get<Message[]>(`${path(id)}/messages?limit=500`),
        get<{ jobs: Job[] }>("/api/jobs"),
      ]);
      if (disposed || version !== revision) return;
      const next = work.jobs.filter((j) => j.label === `gateway:session_message:${id}`);
      const previous = activeJob();
      setMessages(history);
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

  createEffect(current, (id) => {
    revision++;
    setMessages([]);
    setJobs([]);
    setLive(emptyLive());
    setNotice("");
    setError(false);
    setLoading(Boolean(id));
    if (id) void refresh(id, revision);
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
    if (!text || sending() || activeJob() || loading()) return;
    setSending(true);
    setNotice("");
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

  const modelGroups = (): ModelOptionGroup[] => {
    const raw = models.state().value?.models ?? [];
    const byProvider = new Map<
      string,
      Map<string, { key: string; provider: string; model: string; custom: boolean }>
    >();

    const add = (provider: string, model: string, custom: boolean) => {
      const p = provider.trim();
      const m = model.trim();
      if (!p || !m || m === "*") return;
      let bucket = byProvider.get(p);
      if (!bucket) {
        bucket = new Map();
        byProvider.set(p, bucket);
      }
      if (!bucket.has(m)) {
        bucket.set(m, { key: `${p}\u001f${m}`, provider: p, model: m, custom });
      }
    };

    const curProvider = activeProvider();
    const curModel = activeModel();
    if (curProvider && curModel) {
      add(curProvider, curModel, false);
    }

    for (const entry of raw) {
      const ops = Object.values(entry.operations ?? {});
      if (ops.some((val) => val.includes("retired"))) continue;
      const chatOp = entry.operations?.chat;
      if (chatOp?.toLowerCase().includes("unsupported")) continue;
      const isCustom = Boolean(entry.source && !entry.source.includes("catalog"));
      add(entry.provider, entry.model, isCustom);
    }

    const providers = [...byProvider.keys()].sort((a, b) => {
      if (a === curProvider && b !== curProvider) return -1;
      if (b === curProvider && a !== curProvider) return 1;
      return a.localeCompare(b);
    });

    return providers.map((provider) => {
      const items = [...(byProvider.get(provider)?.values() ?? [])];
      return { provider, models: items };
    });
  };

  async function selectModel(provider: string, model: string) {
    if (switchingModel() || (provider === activeProvider() && model === activeModel())) return;
    setSwitchingModel(true);
    try {
      await put("/api/defaults", { provider, model });
      await Promise.all([defaults.refresh(), status.refresh(), models.refresh()]);
    } catch (cause) {
      toast(describeError(cause), "danger");
    } finally {
      setSwitchingModel(false);
    }
  }

  const activeSessionTitle = () => {
    const id = current();
    if (!id) return t("nav.chat");
    const found = (sessions.state().value ?? []).find((s) => s.session_id === id);
    return found?.last_message_preview || id;
  };

  const showEmptyHero = () =>
    !loading() && !activeJob() && !sending() && (!current() || messages().length === 0);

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
            disabled={sending() || Boolean(activeJob())}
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
              busy={sending() || Boolean(activeJob())}
              disabled={loading()}
              onStop={() => void stop()}
              canStop={Boolean(activeJob())}
              templates={prompts.state().value ?? []}
              modelGroups={modelGroups()}
              activeModelKey={activeModelKey()}
              switchingModel={switchingModel()}
              onSelectModel={(provider, model) => void selectModel(provider, model)}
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
        <div class="flex min-h-0 flex-1 flex-col overflow-y-auto">
          <div class="mx-auto flex w-full max-w-[780px] flex-1 flex-col gap-6 px-5 py-8 sm:px-8">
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

            <For each={messages()}>
              {(message) => {
                const isUser = message.role === "user";
                return (
                  <article
                    class={`group min-w-0 ${
                      isUser
                        ? "ms-auto max-w-[82%] rounded-2xl bg-subtle px-4 py-3 text-primary"
                        : "w-full py-1"
                    }`}
                  >
                    <Show when={!isUser}>
                      <header class="mb-2 flex items-center gap-2 text-[0.75rem] font-medium text-secondary">
                        <span class="inline-flex h-5 w-5 items-center justify-center rounded-md bg-selected text-accent">
                          <Icon icon={Sparkles} size={11} />
                        </span>
                        <bdi class="capitalize">{message.role}</bdi>
                      </header>
                    </Show>
                    <div class={isUser ? "text-[0.9375rem] leading-relaxed" : "leading-[1.7]"}>
                      <MarkdownAst text={message.content} onArtifact={openArtifact} />
                    </div>
                    <footer
                      class={`mt-2 flex items-center gap-1 transition-opacity ${
                        isUser
                          ? "justify-end opacity-0 group-hover:opacity-100"
                          : "opacity-60 group-hover:opacity-100"
                      }`}
                    >
                      <SlotHost
                        slot="chat.messageAction"
                        context={{
                          sessionId: current(),
                          role: message.role,
                          messageId: message.message_id,
                        }}
                      />
                      <button
                        type="button"
                        onClick={() =>
                          void navigator.clipboard.writeText(message.content).catch(() => {})
                        }
                        class="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[0.75rem] text-secondary transition-colors hover:bg-subtle hover:text-primary"
                      >
                        <Icon icon={Copy} size={12} />
                        <span>{t("chat.copy")}</span>
                      </button>
                    </footer>
                  </article>
                );
              }}
            </For>

            <Show when={activeJob() || sending()}>
              <div role="status" class="grid gap-3 py-2">
                <div class="flex items-center gap-2 text-[0.8125rem] font-medium text-secondary">
                  <span class="h-2 w-2 animate-pulse rounded-full bg-accent" />
                  <span>{t("chat.running")}</span>
                </div>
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
                  <div class="leading-[1.7]">
                    <MarkdownAst text={live().text} onArtifact={openArtifact} />
                  </div>
                </Show>
              </div>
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

        <Composer
          value={draft()}
          onInput={setDraft}
          onSend={() => void send()}
          busy={sending() || Boolean(activeJob())}
          disabled={loading()}
          onStop={() => void stop()}
          canStop={Boolean(activeJob())}
          templates={prompts.state().value ?? []}
          modelGroups={modelGroups()}
          activeModelKey={activeModelKey()}
          switchingModel={switchingModel()}
          onSelectModel={(provider, model) => void selectModel(provider, model)}
        />
      </Show>
    </div>
  );
}
