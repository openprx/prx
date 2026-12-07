import {
  ArrowLeft,
  ArrowRight,
  Bot,
  Globe,
  Hand,
  Monitor,
  Play,
  Plus,
  RefreshCw,
  RotateCw,
  Trash2,
  TriangleAlert,
  Wifi,
  WifiOff,
} from "lucide";
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import {
  type BrowserSessionSummary,
  createBrowserSession,
  deleteBrowserSession,
  getBrowserSession,
  listBrowserSessions,
  navigateBrowserSession,
  releaseBrowserSession,
  takeoverBrowserSession,
} from "../../lib/api";
import {
  type BrowserClientCommand,
  type BrowserLiveHandle,
  type BrowserLiveStatus,
  connectBrowserLive,
} from "../../lib/live";
import {
  activeBrowserSessionId,
  browserTakeoverNotice,
  setActiveBrowserSessionId,
  setBrowserTakeoverNotice,
} from "../../lib/workspace";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";
import { toast } from "../ui/toast";
import { BrowserRecorderPanel } from "./BrowserRecorderPanel";

const DEFAULT_VIEWPORT_WIDTH = 1280;
const DEFAULT_VIEWPORT_HEIGHT = 800;
const POINTER_MOVE_INTERVAL_MS = 33;

function mouseButtonName(button: number): "left" | "middle" | "right" {
  if (button === 1) return "middle";
  if (button === 2) return "right";
  return "left";
}

function keyModifierMask(e: KeyboardEvent): number {
  let mask = 0;
  if (e.altKey) mask |= 1;
  if (e.ctrlKey) mask |= 2;
  if (e.metaKey) mask |= 4;
  if (e.shiftKey) mask |= 8;
  return mask;
}

function normalizeUrlInput(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) return trimmed;
  return `https://${trimmed}`;
}

function mapPointerToViewport(
  canvas: HTMLCanvasElement,
  clientX: number,
  clientY: number,
  viewportWidth: number,
  viewportHeight: number,
): { x: number; y: number } | null {
  const rect = canvas.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0 || viewportWidth <= 0 || viewportHeight <= 0) {
    return null;
  }
  const normX = Math.min(Math.max((clientX - rect.left) / rect.width, 0), 1);
  const normY = Math.min(Math.max((clientY - rect.top) / rect.height, 0), 1);
  return {
    x: Math.round(normX * viewportWidth),
    y: Math.round(normY * viewportHeight),
  };
}

function sessionOptionLabel(session: BrowserSessionSummary): string {
  const label = session.title.trim() || session.url.trim() || session.id.slice(0, 8);
  const clipped = label.length > 36 ? `${label.slice(0, 35)}…` : label;
  return `${session.profile} · ${clipped}`;
}

function syncTakeoverNoticeFromSession(session: BrowserSessionSummary) {
  if (session.state === "takeover_requested" || session.state === "human_control") {
    setBrowserTakeoverNotice({
      sessionId: session.id,
      reason: session.reason?.trim() || t("browser.takeoverDefaultReason"),
      url: session.url || undefined,
      title: session.title || undefined,
      state: session.state,
    });
    return;
  }
  const currentNotice = browserTakeoverNotice();
  if (currentNotice && currentNotice.sessionId === session.id) {
    setBrowserTakeoverNotice(null);
  }
}

export function BrowserLiveDrawer() {
  const [sessions, setSessions] = createSignal<BrowserSessionSummary[]>([]);
  const [loadingList, setLoadingList] = createSignal(true);
  const [showLauncher, setShowLauncher] = createSignal(false);
  const [profileInput, setProfileInput] = createSignal("default");
  const [startUrlInput, setStartUrlInput] = createSignal("");
  const [launching, setLaunching] = createSignal(false);
  const [busyAction, setBusyAction] = createSignal(false);

  const [streamStatus, setStreamStatus] = createSignal<BrowserLiveStatus>("closed");
  const [streamError, setStreamError] = createSignal<string | null>(null);
  const [streamNotice, setStreamNotice] = createSignal<string | null>(null);
  const [hasFrame, setHasFrame] = createSignal(false);
  const [frameSize, setFrameSize] = createSignal({
    width: DEFAULT_VIEWPORT_WIDTH,
    height: DEFAULT_VIEWPORT_HEIGHT,
  });
  const [stageBox, setStageBox] = createSignal({ width: 0, height: 0 });
  const [stageNode, setStageNode] = createSignal<HTMLDivElement | undefined>(undefined);
  const [urlDraft, setUrlDraft] = createSignal("");
  const [urlFocused, setUrlFocused] = createSignal(false);

  let canvasEl: HTMLCanvasElement | undefined;
  let liveHandle: BrowserLiveHandle | undefined;
  let lastMoveTs = 0;
  let pendingFrame: { data: string; width: number; height: number } | null = null;
  let decodingFrame = false;
  let disposed = false;

  const selectedSession = createMemo<BrowserSessionSummary | null>(() => {
    const id = activeBrowserSessionId();
    const list = sessions();
    if (id) {
      const exact = list.find((s) => s.id === id);
      if (exact) return exact;
    }
    return null;
  });

  const viewportWidth = () =>
    frameSize().width || selectedSession()?.viewport_width || DEFAULT_VIEWPORT_WIDTH;
  const viewportHeight = () =>
    frameSize().height || selectedSession()?.viewport_height || DEFAULT_VIEWPORT_HEIGHT;

  const isInteractive = () => {
    const state = selectedSession()?.state;
    return state === "human_control" || state === "takeover_requested";
  };

  const canvasDisplayStyle = createMemo(() => {
    const vw = viewportWidth();
    const vh = viewportHeight();
    const box = stageBox();
    if (box.width > 0 && box.height > 0 && vw > 0 && vh > 0) {
      const scale = Math.min(box.width / vw, box.height / vh);
      return {
        width: `${Math.max(1, Math.floor(vw * scale))}px`,
        height: `${Math.max(1, Math.floor(vh * scale))}px`,
      };
    }
    return {
      width: "100%",
      "aspect-ratio": `${vw} / ${vh}`,
    };
  });

  const upsertSession = (incoming: BrowserSessionSummary) => {
    setSessions((prev) => {
      const idx = prev.findIndex((item) => item.id === incoming.id);
      if (idx === -1) return [incoming, ...prev];
      const next = prev.slice();
      next[idx] = incoming;
      return next;
    });
    syncTakeoverNoticeFromSession(incoming);
  };

  const pickBestSession = (list: BrowserSessionSummary[]): BrowserSessionSummary | undefined => {
    const open = list.filter((item) => item.state !== "closed");
    return (
      open.find((item) => item.state === "takeover_requested") ??
      open.find((item) => item.state === "human_control") ??
      open[0] ??
      list[0]
    );
  };

  async function refreshSessions(silent = false) {
    if (!silent) setLoadingList(true);
    try {
      const res = await listBrowserSessions();
      if (disposed) return;
      const list = Array.isArray(res.sessions) ? res.sessions : [];
      setSessions(list);

      const takeoverItem =
        list.find((item) => item.state === "takeover_requested") ??
        list.find((item) => item.state === "human_control");
      if (takeoverItem) {
        syncTakeoverNoticeFromSession(takeoverItem);
      } else {
        const notice = browserTakeoverNotice();
        if (notice && list.some((item) => item.id === notice.sessionId)) {
          setBrowserTakeoverNotice(null);
        }
      }

      const desiredId = activeBrowserSessionId();
      if (desiredId) {
        if (!list.some((item) => item.id === desiredId)) {
          try {
            const single = await getBrowserSession(desiredId);
            if (!disposed && single.session) {
              upsertSession(single.session);
              return;
            }
          } catch {
            // Fall through to picking another available session.
          }
          const fallback = pickBestSession(list);
          setActiveBrowserSessionId(fallback ? fallback.id : null);
        }
      } else if (!showLauncher() && list.length > 0) {
        const best = pickBestSession(list);
        if (best) setActiveBrowserSessionId(best.id);
      }
    } catch (cause) {
      if (!silent && !disposed) {
        setStreamError(describeError(cause));
      }
    } finally {
      if (!silent && !disposed) setLoadingList(false);
    }
  }

  const drawFrameToCanvas = (frame: { data: string; width: number; height: number }) => {
    if (disposed || !canvasEl || !frame.data) return;
    if (decodingFrame) {
      pendingFrame = frame;
      return;
    }
    decodingFrame = true;
    const img = new Image();
    img.onload = () => {
      decodingFrame = false;
      if (!disposed && canvasEl) {
        const targetW = frame.width > 0 ? frame.width : img.naturalWidth || DEFAULT_VIEWPORT_WIDTH;
        const targetH =
          frame.height > 0 ? frame.height : img.naturalHeight || DEFAULT_VIEWPORT_HEIGHT;
        if (canvasEl.width !== targetW || canvasEl.height !== targetH) {
          canvasEl.width = targetW;
          canvasEl.height = targetH;
        }
        const ctx = canvasEl.getContext("2d");
        if (ctx) {
          ctx.drawImage(img, 0, 0, targetW, targetH);
          setFrameSize({ width: targetW, height: targetH });
          setHasFrame(true);
        }
      }
      if (pendingFrame && !disposed) {
        const next = pendingFrame;
        pendingFrame = null;
        drawFrameToCanvas(next);
      }
    };
    img.onerror = () => {
      decodingFrame = false;
      if (pendingFrame && !disposed) {
        const next = pendingFrame;
        pendingFrame = null;
        drawFrameToCanvas(next);
      }
    };
    img.src = `data:image/jpeg;base64,${frame.data}`;
  };

  void refreshSessions(false);
  const pollTimer = setInterval(() => {
    void refreshSessions(true);
  }, 6000);

  onCleanup(() => {
    disposed = true;
    clearInterval(pollTimer);
    liveHandle?.close();
    liveHandle = undefined;
  });

  // Track stage container size so the <canvas> scales with exact viewport aspect ratio.
  createEffect(stageNode, (el) => {
    if (!el || typeof ResizeObserver === "undefined") return;
    const updateBox = () => {
      const rect = el.getBoundingClientRect();
      setStageBox({ width: Math.floor(rect.width), height: Math.floor(rect.height) });
    };
    updateBox();
    const ro = new ResizeObserver(updateBox);
    ro.observe(el);
    onCleanup(() => ro.disconnect());
  });

  // Sync address bar input when session URL updates and user is not editing.
  createEffect(
    () => selectedSession()?.url ?? "",
    (url) => {
      if (!urlFocused()) setUrlDraft(url);
    },
  );

  // Immediately load a newly focused session (e.g. from URL query or AG-UI takeover event).
  createEffect(activeBrowserSessionId, (id) => {
    if (!id) return;
    setShowLauncher(false);
    if (!sessions().some((item) => item.id === id)) {
      void refreshSessions(true);
    }
  });

  // Maintain WebSocket screencast connection for the currently selected open session.
  createEffect(
    () => {
      const session = selectedSession();
      if (!session || session.state === "closed" || showLauncher()) return null;
      return session.id;
    },
    (sessionId) => {
      liveHandle?.close();
      liveHandle = undefined;
      pendingFrame = null;
      decodingFrame = false;
      setHasFrame(false);
      setStreamError(null);
      setStreamNotice(null);

      if (!sessionId) {
        setStreamStatus("closed");
        return;
      }

      const current = selectedSession();
      if (current) {
        setFrameSize({
          width: current.viewport_width || DEFAULT_VIEWPORT_WIDTH,
          height: current.viewport_height || DEFAULT_VIEWPORT_HEIGHT,
        });
      }

      const handle = connectBrowserLive(sessionId, {
        onStatus: (status) => {
          if (!disposed) setStreamStatus(status);
        },
        onState: (session) => {
          if (disposed) return;
          upsertSession(session);
          if (!urlFocused() && session.url) {
            setUrlDraft(session.url);
          }
        },
        onFrame: (frame) => {
          if (disposed) return;
          setStreamError(null);
          drawFrameToCanvas(frame);
          if (frame.url || frame.title) {
            setSessions((prev) =>
              prev.map((item) =>
                item.id === sessionId
                  ? {
                      ...item,
                      url: frame.url ?? item.url,
                      title: frame.title ?? item.title,
                    }
                  : item,
              ),
            );
            if (!urlFocused() && frame.url) {
              setUrlDraft(frame.url);
            }
          }
        },
        onNotice: (message) => {
          if (!disposed) setStreamNotice(message);
        },
        onError: (message) => {
          if (!disposed) setStreamError(message);
        },
      });
      liveHandle = handle;

      onCleanup(() => {
        handle.close();
        if (liveHandle === handle) liveHandle = undefined;
      });
    },
  );

  const sendWsCommand = (cmd: BrowserClientCommand): boolean => {
    return liveHandle?.send(cmd) ?? false;
  };

  async function handleLaunch(e?: Event) {
    e?.preventDefault();
    if (launching()) return;
    setLaunching(true);
    setStreamError(null);
    try {
      const profile = profileInput().trim() || "default";
      const startUrl = normalizeUrlInput(startUrlInput());
      const res = await createBrowserSession({
        profile,
        ...(startUrl ? { start_url: startUrl } : {}),
      });
      if (disposed) return;
      upsertSession(res.session);
      setActiveBrowserSessionId(res.session.id);
      setShowLauncher(false);
      setStartUrlInput("");
    } catch (cause) {
      toast(`${t("browser.launchFailed")}: ${describeError(cause)}`, "danger");
    } finally {
      if (!disposed) setLaunching(false);
    }
  }

  async function handleTakeover() {
    const session = selectedSession();
    if (!session || busyAction()) return;
    setBusyAction(true);
    try {
      const res = await takeoverBrowserSession(session.id);
      if (!disposed) {
        upsertSession(res.session);
        canvasEl?.focus();
      }
    } catch (cause) {
      toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
    } finally {
      if (!disposed) setBusyAction(false);
    }
  }

  async function handleRelease() {
    const session = selectedSession();
    if (!session || busyAction()) return;
    setBusyAction(true);
    try {
      const res = await releaseBrowserSession(session.id);
      if (!disposed) {
        upsertSession(res.session);
      }
    } catch (cause) {
      toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
    } finally {
      if (!disposed) setBusyAction(false);
    }
  }

  async function handleCloseSession() {
    const session = selectedSession();
    if (!session || busyAction()) return;
    setBusyAction(true);
    try {
      await deleteBrowserSession(session.id);
      if (disposed) return;
      if (browserTakeoverNotice()?.sessionId === session.id) {
        setBrowserTakeoverNotice(null);
      }
      const remaining = sessions().filter((item) => item.id !== session.id);
      setSessions(remaining);
      const next = pickBestSession(remaining);
      setActiveBrowserSessionId(next ? next.id : null);
    } catch (cause) {
      toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
    } finally {
      if (!disposed) setBusyAction(false);
    }
  }

  async function handleNavAction(action: "back" | "forward" | "reload") {
    const session = selectedSession();
    if (!session || session.state === "closed") return;
    if (sendWsCommand({ type: action })) return;
    try {
      const res = await navigateBrowserSession(session.id, { action });
      if (!disposed) upsertSession(res.session);
    } catch (cause) {
      toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
    }
  }

  async function handleNavigateSubmit(e: Event) {
    e.preventDefault();
    const session = selectedSession();
    if (!session || session.state === "closed") return;
    const url = normalizeUrlInput(urlDraft());
    if (!url) return;
    setUrlDraft(url);
    if (sendWsCommand({ type: "navigate", url })) return;
    try {
      const res = await navigateBrowserSession(session.id, { url });
      if (!disposed) upsertSession(res.session);
    } catch (cause) {
      toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
    }
  }

  const handleCanvasPointerDown = (e: PointerEvent) => {
    if (!isInteractive() || !canvasEl) return;
    canvasEl.focus();
    const coords = mapPointerToViewport(
      canvasEl,
      e.clientX,
      e.clientY,
      viewportWidth(),
      viewportHeight(),
    );
    if (!coords) return;
    sendWsCommand({
      type: "mouse",
      event: "down",
      x: coords.x,
      y: coords.y,
      button: mouseButtonName(e.button),
      click_count: e.detail || 1,
    });
  };

  const handleCanvasPointerUp = (e: PointerEvent) => {
    if (!isInteractive() || !canvasEl) return;
    const coords = mapPointerToViewport(
      canvasEl,
      e.clientX,
      e.clientY,
      viewportWidth(),
      viewportHeight(),
    );
    if (!coords) return;
    sendWsCommand({
      type: "mouse",
      event: "up",
      x: coords.x,
      y: coords.y,
      button: mouseButtonName(e.button),
      click_count: e.detail || 1,
    });
  };

  const handleCanvasPointerMove = (e: PointerEvent) => {
    if (!isInteractive() || !canvasEl) return;
    const now = performance.now();
    if (now - lastMoveTs < POINTER_MOVE_INTERVAL_MS) return;
    lastMoveTs = now;
    const coords = mapPointerToViewport(
      canvasEl,
      e.clientX,
      e.clientY,
      viewportWidth(),
      viewportHeight(),
    );
    if (!coords) return;
    sendWsCommand({
      type: "mouse",
      event: "move",
      x: coords.x,
      y: coords.y,
    });
  };

  const handleCanvasWheel = (e: WheelEvent) => {
    if (!isInteractive() || !canvasEl) return;
    e.preventDefault();
    const coords = mapPointerToViewport(
      canvasEl,
      e.clientX,
      e.clientY,
      viewportWidth(),
      viewportHeight(),
    );
    if (!coords) return;
    sendWsCommand({
      type: "mouse",
      event: "wheel",
      x: coords.x,
      y: coords.y,
      delta_x: Math.round(e.deltaX),
      delta_y: Math.round(e.deltaY),
    });
  };

  const handleCanvasKeyDown = (e: KeyboardEvent) => {
    if (!isInteractive()) return;
    e.preventDefault();
    e.stopPropagation();
    const text = e.key.length === 1 && !e.ctrlKey && !e.metaKey ? e.key : undefined;
    sendWsCommand({
      type: "key",
      event: "down",
      key: e.key,
      code: e.code,
      ...(text ? { text } : {}),
      modifiers: keyModifierMask(e),
    });
  };

  const handleCanvasKeyUp = (e: KeyboardEvent) => {
    if (!isInteractive()) return;
    e.preventDefault();
    e.stopPropagation();
    sendWsCommand({
      type: "key",
      event: "up",
      key: e.key,
      code: e.code,
      modifiers: keyModifierMask(e),
    });
  };

  const showingLauncher = () => showLauncher() || (!loadingList() && !selectedSession());

  return (
    <div class="flex h-full min-h-0 flex-col gap-2.5">
      <Show
        when={!showingLauncher() && selectedSession()}
        fallback={
          <div class="flex flex-1 flex-col justify-center">
            <form
              onSubmit={(e) => void handleLaunch(e)}
              class="mx-auto flex w-full max-w-md flex-col gap-4 rounded-2xl border border-line bg-card p-5 shadow-[var(--prx-shadow-sm)]"
            >
              <div class="flex items-start gap-3">
                <div class="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-selected text-accent">
                  <Icon icon={Globe} size={20} />
                </div>
                <div class="min-w-0 flex-1">
                  <h2 class="text-[0.95rem] font-semibold text-primary">{t("browser.title")}</h2>
                  <p class="mt-1 text-[0.8125rem] leading-relaxed text-secondary">
                    {t("browser.explainer")}
                  </p>
                </div>
              </div>

              <div class="grid gap-3">
                <label class="grid gap-1 text-[0.78rem] font-medium text-secondary">
                  <span>{t("browser.profileLabel")}</span>
                  <input
                    type="text"
                    value={profileInput()}
                    onInput={(e) => setProfileInput(e.currentTarget.value)}
                    placeholder={t("browser.profilePlaceholder")}
                    class="prx-input w-full py-2 text-[0.84rem]"
                  />
                </label>

                <label class="grid gap-1 text-[0.78rem] font-medium text-secondary">
                  <span>{t("browser.startUrlLabel")}</span>
                  <input
                    type="text"
                    value={startUrlInput()}
                    onInput={(e) => setStartUrlInput(e.currentTarget.value)}
                    placeholder={t("browser.startUrlPlaceholder")}
                    class="prx-input w-full py-2 text-[0.84rem]"
                  />
                </label>
              </div>

              <div class="flex items-center justify-end gap-2">
                <Show when={sessions().length > 0}>
                  <Button
                    variant="ghost"
                    onClick={() => {
                      setShowLauncher(false);
                      if (!activeBrowserSessionId()) {
                        const best = pickBestSession(sessions());
                        if (best) setActiveBrowserSessionId(best.id);
                      }
                    }}
                  >
                    {t("common.close")}
                  </Button>
                </Show>
                <Button type="submit" variant="primary" disabled={launching()}>
                  <Icon icon={Play} size={14} />
                  <span>{launching() ? t("browser.launching") : t("browser.launch")}</span>
                </Button>
              </div>
            </form>
          </div>
        }
      >
        {(sessionAccessor) => {
          const session = () => sessionAccessor();
          const state = () => session().state;
          const isTakeoverRequested = () => state() === "takeover_requested";
          const isHumanControl = () => state() === "human_control";
          const isClosed = () => state() === "closed";

          return (
            <>
              {/* Session selector + state pill + controls */}
              <div class="flex shrink-0 flex-wrap items-center gap-1.5">
                <select
                  aria-label={t("browser.sessionSelect")}
                  value={session().id}
                  onChange={(e) => {
                    const nextId = e.currentTarget.value;
                    if (nextId) setActiveBrowserSessionId(nextId);
                  }}
                  class="prx-input min-w-0 flex-1 py-1.5 text-[0.78rem]"
                >
                  <For each={sessions()}>
                    {(item) => <option value={item.id}>{sessionOptionLabel(item)}</option>}
                  </For>
                </select>

                <span
                  class={`inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2.5 py-1 text-[0.72rem] font-medium ${
                    isTakeoverRequested()
                      ? "border-warning/40 bg-warning/15 text-warning"
                      : isHumanControl()
                        ? "border-success/40 bg-success/15 text-success"
                        : isClosed()
                          ? "border-line bg-subtle text-secondary"
                          : "border-accent/30 bg-selected text-accent"
                  }`}
                >
                  <Show when={isTakeoverRequested()}>
                    <span class="h-2 w-2 animate-pulse rounded-full bg-warning" />
                    <span>{t("browser.stateTakeoverRequested")}</span>
                  </Show>
                  <Show when={isHumanControl()}>
                    <Icon icon={Hand} size={12} />
                    <span>{t("browser.stateHumanControl")}</span>
                  </Show>
                  <Show when={state() === "ai_control"}>
                    <Icon icon={Bot} size={12} />
                    <span>{t("browser.stateAiControl")}</span>
                  </Show>
                  <Show when={isClosed()}>
                    <span>{t("browser.stateClosed")}</span>
                  </Show>
                </span>

                <button
                  type="button"
                  title={t("browser.refresh")}
                  aria-label={t("browser.refresh")}
                  onClick={() => void refreshSessions(false)}
                  class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle hover:text-primary"
                >
                  <Icon icon={RefreshCw} size={13} />
                </button>

                <button
                  type="button"
                  title={t("browser.newSession")}
                  aria-label={t("browser.newSession")}
                  onClick={() => setShowLauncher(true)}
                  class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle hover:text-primary"
                >
                  <Icon icon={Plus} size={14} />
                </button>

                <button
                  type="button"
                  title={t("browser.closeSession")}
                  aria-label={t("browser.closeSession")}
                  disabled={busyAction()}
                  onClick={() => void handleCloseSession()}
                  class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-danger/10 hover:text-danger disabled:opacity-50"
                >
                  <Icon icon={Trash2} size={13} />
                </button>
              </div>

              {/* Prominent amber takeover alert banner */}
              <Show when={isTakeoverRequested()}>
                <div
                  role="alert"
                  class="flex shrink-0 flex-col gap-2 rounded-xl border border-warning/45 bg-warning/12 px-3 py-2.5"
                >
                  <div class="flex items-start gap-2">
                    <Icon icon={TriangleAlert} size={15} class="mt-0.5 shrink-0 text-warning" />
                    <div class="min-w-0 flex-1">
                      <p class="text-[0.8rem] font-semibold text-primary">
                        {t("browser.takeoverBannerTitle")}
                      </p>
                      <p class="mt-0.5 text-[0.76rem] leading-snug text-secondary">
                        {session().reason?.trim() || t("browser.takeoverDefaultReason")}
                      </p>
                    </div>
                  </div>
                  <div class="flex flex-wrap items-center gap-2">
                    <Button
                      variant="primary"
                      disabled={busyAction()}
                      onClick={() => void handleTakeover()}
                      class="h-7 px-2.5 text-[0.76rem]"
                    >
                      <Icon icon={Hand} size={13} />
                      <span>{t("browser.takeOver")}</span>
                    </Button>
                    <Button
                      variant="secondary"
                      disabled={busyAction()}
                      onClick={() => void handleRelease()}
                      class="h-7 px-2.5 text-[0.76rem]"
                    >
                      <Icon icon={Bot} size={13} />
                      <span>{t("browser.doneHandBack")}</span>
                    </Button>
                  </div>
                </div>
              </Show>

              {/* Navigation bar + Take Over / Hand Back primary toggle */}
              <form
                onSubmit={(e) => void handleNavigateSubmit(e)}
                class="flex shrink-0 items-center gap-1"
              >
                <button
                  type="button"
                  title={t("browser.back")}
                  aria-label={t("browser.back")}
                  disabled={isClosed()}
                  onClick={() => void handleNavAction("back")}
                  class="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-line bg-card text-secondary transition-colors hover:bg-subtle hover:text-primary disabled:opacity-45"
                >
                  <Icon icon={ArrowLeft} size={14} />
                </button>
                <button
                  type="button"
                  title={t("browser.forward")}
                  aria-label={t("browser.forward")}
                  disabled={isClosed()}
                  onClick={() => void handleNavAction("forward")}
                  class="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-line bg-card text-secondary transition-colors hover:bg-subtle hover:text-primary disabled:opacity-45"
                >
                  <Icon icon={ArrowRight} size={14} />
                </button>
                <button
                  type="button"
                  title={t("browser.reload")}
                  aria-label={t("browser.reload")}
                  disabled={isClosed()}
                  onClick={() => void handleNavAction("reload")}
                  class="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-line bg-card text-secondary transition-colors hover:bg-subtle hover:text-primary disabled:opacity-45"
                >
                  <Icon icon={RotateCw} size={14} />
                </button>

                <input
                  type="text"
                  aria-label={t("browser.urlLabel")}
                  placeholder={t("browser.urlPlaceholder")}
                  disabled={isClosed()}
                  value={urlDraft()}
                  onInput={(e) => setUrlDraft(e.currentTarget.value)}
                  onFocus={() => setUrlFocused(true)}
                  onBlur={() => setUrlFocused(false)}
                  class="prx-input h-8 min-w-0 flex-1 py-1 font-mono text-[0.76rem]"
                />

                <Show when={!isClosed()}>
                  <Show
                    when={isHumanControl() || isTakeoverRequested()}
                    fallback={
                      <Button
                        variant="primary"
                        disabled={busyAction()}
                        onClick={() => void handleTakeover()}
                        class="h-8 shrink-0 px-2.5 text-[0.76rem]"
                      >
                        <Icon icon={Hand} size={13} />
                        <span>{t("browser.takeOver")}</span>
                      </Button>
                    }
                  >
                    <Button
                      variant="secondary"
                      disabled={busyAction()}
                      onClick={() => void handleRelease()}
                      class="h-8 shrink-0 px-2.5 text-[0.76rem]"
                    >
                      <Icon icon={Bot} size={13} />
                      <span>{t("browser.handBack")}</span>
                    </Button>
                  </Show>
                </Show>
              </form>

              {/* Phase 2B Teach Task recorder toolbar, timeline, and Save as Skill modal */}
              <BrowserRecorderPanel session={session()} onSessionUpdated={upsertSession} />

              {/* Notice / Error strip */}
              <Show when={streamError() || streamNotice()}>
                <div
                  class={`shrink-0 rounded-lg border px-2.5 py-1.5 text-[0.75rem] ${
                    streamError()
                      ? "border-danger/35 bg-danger/10 text-danger"
                      : "border-line bg-subtle text-secondary"
                  }`}
                >
                  {streamError() || streamNotice()}
                </div>
              </Show>

              {/* Live CDP Screencast <canvas> stage */}
              <div
                ref={setStageNode}
                class="relative flex min-h-56 flex-1 items-center justify-center overflow-hidden rounded-xl border border-line bg-nav"
              >
                <canvas
                  ref={canvasEl}
                  tabindex={0}
                  aria-label={t("browser.stageAriaLabel")}
                  style={canvasDisplayStyle()}
                  class={`block rounded-md bg-card shadow-[var(--prx-shadow-sm)] outline-none focus-visible:ring-2 focus-visible:ring-accent ${
                    isInteractive() ? "cursor-pointer" : "cursor-default"
                  }`}
                  onPointerDown={handleCanvasPointerDown}
                  onPointerUp={handleCanvasPointerUp}
                  onPointerMove={handleCanvasPointerMove}
                  onWheel={handleCanvasWheel}
                  onKeyDown={handleCanvasKeyDown}
                  onKeyUp={handleCanvasKeyUp}
                  onContextMenu={(e) => {
                    if (isInteractive()) e.preventDefault();
                  }}
                />

                <Show when={!hasFrame()}>
                  <div class="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-2 bg-nav/80 px-4 text-center text-secondary">
                    <Icon icon={Monitor} size={22} class="opacity-65" />
                    <p class="text-[0.8rem]">
                      {isClosed()
                        ? t("browser.closedNotice")
                        : streamStatus() === "reconnecting"
                          ? t("browser.reconnecting")
                          : streamStatus() === "connecting"
                            ? t("browser.connecting")
                            : t("browser.waitingFrame")}
                    </p>
                  </div>
                </Show>

                {/* Subtle AI-driving overlay hint */}
                <Show when={state() === "ai_control"}>
                  <div class="pointer-events-none absolute inset-x-3 bottom-3 flex justify-center">
                    <span class="inline-flex items-center gap-1.5 rounded-full border border-line bg-card/90 px-3 py-1 text-[0.74rem] font-medium text-secondary shadow-[var(--prx-shadow-sm)] backdrop-blur-xs">
                      <Icon icon={Bot} size={13} class="text-accent" />
                      <span>{t("browser.aiDrivingHint")}</span>
                    </span>
                  </div>
                </Show>
              </div>

              {/* Compact status footer */}
              <div class="flex shrink-0 items-center justify-between gap-2 text-[0.72rem] text-secondary">
                <div class="flex min-w-0 items-center gap-1.5">
                  <Icon
                    icon={streamStatus() === "connected" ? Wifi : WifiOff}
                    size={12}
                    class={streamStatus() === "connected" ? "text-success" : "text-secondary"}
                  />
                  <span class="truncate">
                    {isHumanControl()
                      ? t("browser.humanControlHint")
                      : streamStatus() === "reconnecting"
                        ? t("browser.reconnecting")
                        : streamStatus() === "connected"
                          ? `${viewportWidth()}×${viewportHeight()}`
                          : t("browser.disconnected")}
                  </span>
                </div>
                <Show when={session().external_cdp}>
                  <span class="shrink-0 rounded-full bg-subtle px-2 py-0.5 font-mono text-[0.68rem]">
                    {t("browser.externalCdp")}
                  </span>
                </Show>
              </div>
            </>
          );
        }}
      </Show>
    </div>
  );
}
