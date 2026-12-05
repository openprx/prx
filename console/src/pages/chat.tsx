import { useLocation, useNavigate } from "@solidjs/router";
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { Composer } from "../components/chat/Composer";
import { Inspector } from "../components/chat/Inspector";
import { type Artifact, MarkdownAst } from "../components/chat/MarkdownAst";
import { ThreadList } from "../components/chat/ThreadList";
import { Button } from "../components/ui/button";
import { subscribeChatDraftInsert } from "../diy/store";
import { t } from "../i18n";
import { get, post } from "../lib/api";
import { subscribeSync } from "../lib/live";
import { agents, prompts, sessions, status } from "../lib/store";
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
          const previous = current();
          if (previous) navigate(`/chat/${encodeURIComponent(previous)}`, { replace: true });
        } else setCurrent(undefined);
      }
    },
  );
  const [draft, setDraft] = createSignal("");
  const [agent, setAgent] = createSignal("");
  const [threadsOpen, setThreadsOpen] = createSignal(window.innerWidth >= 640);
  const [inspectorOpen, setInspectorOpen] = createSignal(false);
  const [artifact, setArtifact] = createSignal<Artifact>();
  const [messages, setMessages] = createSignal<Message[]>([]);
  const [jobs, setJobs] = createSignal<Job[]>([]);
  const [live, setLive] = createSignal<Live>(emptyLive());
  const [sending, setSending] = createSignal(false);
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
    setArtifact(undefined);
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
      const tool = frame.tool,
        phase = frame.phase;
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
  async function createThread() {
    if (sending()) return;
    setSending(true);
    try {
      const id = await newThread();
      if (id) navigate(`/chat/${encodeURIComponent(id)}`);
    } finally {
      setSending(false);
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
    setArtifact(value);
    setInspectorOpen(true);
  };
  return (
    <div class="flex h-full min-h-0 min-w-0 flex-col bg-bg">
      <header class="flex shrink-0 flex-wrap items-center gap-2 border-b border-line bg-card p-2">
        <Button
          variant="secondary"
          aria-expanded={threadsOpen() ? "true" : "false"}
          onClick={() => setThreadsOpen((x) => !x)}
        >
          {t("chat.threads")}
        </Button>
        <label class="flex items-center gap-1">
          {t("chat.agent")}
          <select
            class="prx-input max-w-40"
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
        <span class="text-secondary">
          {t("chat.model")}: <bdi>{status.state().value?.model ?? t("common.unknown")}</bdi>
        </span>
        <SlotHost slot="chat.toolbar" context={{ sessionId: current() }} />
        <Button
          class="ms-auto"
          variant="secondary"
          aria-expanded={inspectorOpen() ? "true" : "false"}
          onClick={() => setInspectorOpen((x) => !x)}
        >
          {t("chat.canvas")}
        </Button>
      </header>
      <div class="flex min-h-0 flex-1 flex-col overflow-auto sm:flex-row sm:overflow-hidden">
        <Show when={threadsOpen()}>
          <ThreadList
            threads={(sessions.state().value ?? []).map((x) => ({
              ...x,
              last_message_preview: x.last_message_preview ?? "",
            }))}
            current={current()}
            busy={sending()}
            onNew={() => void createThread()}
            onSelect={(id) => {
              if (sending()) return;
              navigate(`/chat/${encodeURIComponent(id)}`);
              if (window.innerWidth < 640) setThreadsOpen(false);
            }}
          />
        </Show>
        <section class="flex min-h-0 min-w-0 flex-1 flex-col">
          <SlotHost slot="session.dashboard" context={{ sessionId: current() }} />
          <div class="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
            <Show when={loading()}>
              <p role="status">{t("common.loading")}</p>
            </Show>
            <Show when={error()}>
              <p role="alert" class="text-danger">
                {t("state.loadFailed")}
              </p>
            </Show>
            <Show when={!current()}>
              <p class="m-auto text-secondary">{t("chat.select")}</p>
            </Show>
            <For each={messages()}>
              {(message) => (
                <article
                  class={`min-w-0 rounded-card border border-line p-3 ${message.role === "user" ? "bg-selected sm:ms-12" : "bg-card"}`}
                >
                  <header class="mb-2 flex items-center justify-between gap-2 text-size-caption text-secondary">
                    <bdi>{message.role}</bdi>
                    <div class="flex items-center gap-1">
                      <SlotHost
                        slot="chat.messageAction"
                        context={{
                          sessionId: current(),
                          role: message.role,
                          messageId: message.message_id,
                        }}
                      />
                      <Button
                        variant="ghost"
                        onClick={() =>
                          void navigator.clipboard.writeText(message.content).catch(() => {})
                        }
                      >
                        {t("chat.copy")}
                      </Button>
                    </div>
                  </header>
                  <MarkdownAst text={message.content} onArtifact={openArtifact} />
                </article>
              )}
            </For>
            <Show when={activeJob() || sending()}>
              <div role="status" class="grid gap-2 rounded-card border border-line bg-card p-3">
                <p class="text-secondary">{t("chat.running")}</p>
                <Show when={live().gap}>
                  <p>{t("chat.streamGap")}</p>
                </Show>
                <For each={live().tools}>
                  {(item) => (
                    <div class="rounded-button border border-line p-2">
                      <bdi>{item.tool}</bdi> · <bdi>{item.phase}</bdi>
                    </div>
                  )}
                </For>
                <Show when={live().text}>
                  <MarkdownAst text={live().text} onArtifact={openArtifact} />
                </Show>
              </div>
            </Show>
            <Show when={notice()}>
              <p role="status" class="whitespace-pre-wrap break-words">
                {notice()}
              </p>
            </Show>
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
          />
        </section>
        <SlotHost slot="chat.rightPanel" context={{ sessionId: current() }} />
        <Show when={inspectorOpen()}>
          <Inspector
            artifact={artifact()}
            onClose={() => setInspectorOpen(false)}
            onInsert={(path) =>
              setDraft(
                (previous) => `${previous}${previous ? " " : ""}@file:${JSON.stringify(path)} `,
              )
            }
          />
        </Show>
      </div>
    </div>
  );
}
