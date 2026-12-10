import { useLocation } from "@solidjs/router";
import { Menu, MessageSquare, PanelRight } from "lucide";
import { createSignal, For, onCleanup, Show } from "solid-js";
import { RightDrawer } from "../components/shell/RightDrawer";
import { SettingsModal } from "../components/shell/SettingsModal";
import { Sidebar } from "../components/shell/Sidebar";
import { Card } from "../components/ui/card";
import { Drawer } from "../components/ui/drawer";
import { Icon } from "../components/ui/icon";
import { Modal } from "../components/ui/modal";
import { diyProfile, startDiyRuntime } from "../diy/store";
import { t } from "../i18n";
import { startLive } from "../lib/live";
import {
  clamp,
  commandPaletteOpen,
  commandQuery,
  mobileDrawerOpen,
  openCommandPalette,
  openSettings,
  RIGHTBAR_MIN,
  rightBarMaxForTab,
  rightDrawerOpen,
  rightDrawerTab,
  rightDrawerWidth,
  SIDEBAR_COLLAPSED,
  SIDEBAR_MAX,
  SIDEBAR_MIN,
  setCommandPaletteOpen,
  setCommandQuery,
  setMobileDrawerOpen,
  setRightDrawerWidth,
  setSidebarWidth,
  sidebarCollapsed,
  sidebarWidth,
  toggleRightDrawer,
} from "../lib/workspace";
import { SlotHost } from "../slots/SlotHost";
import { Agents } from "./agents";
import { Approvals } from "./approvals";
import { Changes } from "./changes";
import { Channels } from "./channels";
import { Chat } from "./chat";
import { Config } from "./config";
import { Connectors } from "./connectors";
import { Cost } from "./cost";
import { DecisionEngine } from "./decision-engine";
import { Diy } from "./diy";
import { Hooks } from "./hooks";
import { Logs } from "./logs";
import { Market } from "./market";
import { Mcp } from "./mcp";
import { Memory } from "./memory";
import { Models } from "./models";
import { Overview } from "./overview";
import { PluginView } from "./plugin-view";
import { Plugins } from "./plugins";
import { Prompts } from "./prompts";
import { Providers } from "./providers";
import { pageFor, pages } from "./registry";
import { Routing } from "./routing";
import { Runtime } from "./runtime";
import { Schedules } from "./schedules";
import { Sessions } from "./sessions";
import { Skills } from "./skills";
import { Terminals } from "./terminals";
import { Xin } from "./xin";

function parsePluginPath(pathname: string): string | null {
  const match = /^\/plugin\/([^/]+)$/.exec(pathname);
  if (!match?.[1]) return null;
  try {
    return decodeURIComponent(match[1]);
  } catch {
    return null;
  }
}

function parseChatSession(pathname: string): string | undefined {
  const match = /^\/chat\/([^/]+)$/.exec(pathname);
  if (!match?.[1]) return undefined;
  try {
    return decodeURIComponent(match[1]);
  } catch {
    return undefined;
  }
}

function DragHandle(props: {
  side: "sidebar" | "rightbar";
  offsetPx: number;
  onStart: () => void;
  onDrag: (dx: number) => void;
  onEnd: () => void;
}) {
  const [dragging, setDragging] = createSignal(false);
  let activePointerId: number | null = null;
  let originX = 0;
  let latestX = 0;
  let raf: number | null = null;

  const finish = (el?: HTMLDivElement) => {
    if (activePointerId === null) return;
    const pid = activePointerId;
    activePointerId = null;
    if (raf !== null) {
      cancelAnimationFrame(raf);
      raf = null;
    }
    if (el?.hasPointerCapture(pid)) {
      el.releasePointerCapture(pid);
    }
    setDragging(false);
    props.onEnd();
  };

  onCleanup(() => {
    if (raf !== null) cancelAnimationFrame(raf);
  });

  const isRtlDir = () => document.documentElement.dir === "rtl";

  return (
    <div
      aria-hidden="true"
      class="prx-resize-handle hidden md:block"
      data-side={props.side}
      data-dragging={dragging() ? "true" : undefined}
      style={
        props.side === "sidebar"
          ? { "inset-inline-start": `${props.offsetPx}px` }
          : { "inset-inline-end": `${props.offsetPx}px` }
      }
      onPointerDown={(e) => {
        if (e.button !== 0 || activePointerId !== null) return;
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        activePointerId = e.pointerId;
        originX = e.clientX;
        latestX = e.clientX;
        props.onStart();
        setDragging(true);
      }}
      onPointerMove={(e) => {
        if (activePointerId !== e.pointerId) return;
        latestX = e.clientX;
        if (raf === null) {
          raf = requestAnimationFrame(() => {
            raf = null;
            const rawDx = latestX - originX;
            props.onDrag(isRtlDir() ? -rawDx : rawDx);
          });
        }
      }}
      onPointerUp={(e) => {
        if (activePointerId !== e.pointerId) return;
        const rawDx = e.clientX - originX;
        props.onDrag(isRtlDir() ? -rawDx : rawDx);
        finish(e.currentTarget);
      }}
      onPointerCancel={(e) => {
        if (activePointerId === e.pointerId) finish(e.currentTarget);
      }}
      onLostPointerCapture={(e) => {
        if (activePointerId === e.pointerId) finish(e.currentTarget);
      }}
    />
  );
}

export function Shell() {
  const studios = {
    "/agents": Agents,
    "/providers": Providers,
    "/models": Models,
    "/routing": Routing,
    "/memory": Memory,
    "/sessions": Sessions,
    "/terminals": Terminals,
    "/channels": Channels,
    "/connectors": Connectors,
    "/runtime": Runtime,
    "/approvals": Approvals,
    "/xin": Xin,
    "/schedules": Schedules,
    "/hooks": Hooks,
    "/decision-engine": DecisionEngine,
    "/skills": Skills,
    "/plugins": Plugins,
    "/mcp": Mcp,
    "/config": Config,
    "/changes": Changes,
    "/cost": Cost,
    "/logs": Logs,
    "/market": Market,
    "/diy": Diy,
  };

  const location = useLocation();
  const [dragging, setDragging] = createSignal(false);
  const [viewportWidth, setViewportWidth] = createSignal(
    typeof window !== "undefined" ? window.innerWidth : 1440,
  );

  let sidebarBase = SIDEBAR_MIN;
  let rightbarBase = RIGHTBAR_MIN;

  const onResize = () => setViewportWidth(window.innerWidth);
  window.addEventListener("resize", onResize);
  onCleanup(() => window.removeEventListener("resize", onResize));

  const active = () => {
    const pluginId = parsePluginPath(location.pathname);
    if (pluginId) return `/plugin/${encodeURIComponent(pluginId)}`;
    if (location.pathname === "/" || location.pathname === "") {
      return diyProfile().default_route || "/chat";
    }
    return pageFor(location.pathname)?.path ?? (diyProfile().default_route || "/chat");
  };

  const stopLive = startLive();
  const stopDiy = startDiyRuntime();
  onCleanup(() => {
    stopLive();
    stopDiy();
  });

  const shortcut = (e: KeyboardEvent) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      if (commandPaletteOpen()) setCommandPaletteOpen(false);
      else openCommandPalette();
    } else if ((e.metaKey || e.ctrlKey) && e.key === ",") {
      e.preventDefault();
      openSettings("general");
    }
  };
  window.addEventListener("keydown", shortcut);
  onCleanup(() => window.removeEventListener("keydown", shortcut));

  const isDesktop = () => viewportWidth() >= 768;
  const effectiveSidebarWidth = () =>
    !isDesktop() ? 0 : sidebarCollapsed() ? SIDEBAR_COLLAPSED : sidebarWidth();
  const effectiveRightWidth = () => {
    if (!isDesktop() || !rightDrawerOpen()) return 0;
    const isBrowser = rightDrawerTab() === "browser";
    const maxForTab = rightBarMaxForTab(rightDrawerTab());
    const viewportCap = Math.max(
      RIGHTBAR_MIN,
      Math.round(viewportWidth() * (isBrowser ? 0.68 : 0.52)),
    );
    return Math.min(rightDrawerWidth(), maxForTab, viewportCap);
  };

  const gridTemplateColumns = () =>
    isDesktop()
      ? `${effectiveSidebarWidth()}px minmax(0, 1fr) ${effectiveRightWidth()}px`
      : "minmax(0, 1fr)";

  const isChatRoute = () => active() === "/chat";
  const currentPluginId = () => parsePluginPath(location.pathname);

  return (
    <div
      class={`relative grid h-dvh overflow-hidden bg-bg text-primary ${
        dragging() ? "select-none" : "transition-[grid-template-columns] duration-150 ease-out"
      }`}
      style={{ "grid-template-columns": gridTemplateColumns() }}
    >
      {/* Column 1: dsh-style Left Sidebar (56px icon rail <-> 264px resizable sidebar) */}
      <Show when={isDesktop()}>
        <aside class="min-w-0 overflow-hidden border-e-[0.5px] border-line bg-nav">
          <Sidebar activePath={active()} />
        </aside>
      </Show>

      {/* Column 2: Center Main Workspace (Chat Studio full-bleed OR Global Panel) */}
      <main class="flex min-h-0 min-w-0 flex-col overflow-hidden bg-bg">
        <Show
          when={isChatRoute()}
          fallback={
            <>
              <header class="flex h-12 shrink-0 items-center justify-between gap-2 border-b border-line/60 bg-bg/90 px-4 sm:px-6">
                <div class="flex min-w-0 items-center gap-2">
                  <button
                    type="button"
                    aria-label={t("navigation")}
                    onClick={() => setMobileDrawerOpen(true)}
                    class="inline-flex h-8 w-8 items-center justify-center rounded-lg text-secondary hover:bg-subtle hover:text-primary md:hidden"
                  >
                    <Icon icon={Menu} size={17} />
                  </button>
                  <a
                    href="/chat"
                    class="inline-flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[0.8125rem] font-medium text-secondary transition-colors hover:bg-subtle hover:text-primary"
                  >
                    <Icon icon={MessageSquare} size={14} class="text-accent" />
                    <span>{t("nav.chat")}</span>
                  </a>
                  <SlotHost slot="statusBar" />
                </div>
                <button
                  type="button"
                  aria-label={t("chat.canvas")}
                  aria-expanded={rightDrawerOpen() ? "true" : "false"}
                  onClick={() => toggleRightDrawer()}
                  class={`inline-flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[0.8125rem] font-medium transition-colors ${
                    rightDrawerOpen()
                      ? "bg-subtle text-primary"
                      : "text-secondary hover:bg-subtle hover:text-primary"
                  }`}
                >
                  <Icon icon={PanelRight} size={15} />
                  <span class="hidden sm:inline">{t("chat.canvas")}</span>
                </button>
              </header>

              <div class="min-h-0 flex-1 overflow-y-auto">
                <div class="mx-auto flex w-full max-w-[68rem] flex-col gap-6 px-6 py-7 sm:px-8">
                  <Show
                    when={currentPluginId()}
                    fallback={
                      <Show
                        when={active() === "/overview"}
                        fallback={
                          <>
                            <h1 class="text-size-page font-semibold tracking-[-0.025em] text-primary">
                              {t(pageFor(active())?.label ?? "nav.overview")}
                            </h1>
                            <Show
                              when={active() === "/prompts" || active() in studios}
                              fallback={
                                <Card>
                                  <h2 class="font-semibold">{t("placeholder.title")}</h2>
                                  <p class="text-secondary">{t("placeholder.body")}</p>
                                </Card>
                              }
                            >
                              {(() => {
                                const path = active();
                                const Studio = studios[path as keyof typeof studios] ?? Prompts;
                                return <Studio />;
                              })()}
                            </Show>
                          </>
                        }
                      >
                        <Overview />
                      </Show>
                    }
                  >
                    {(id) => <PluginView pluginId={id()} />}
                  </Show>
                </div>
              </div>
            </>
          }
        >
          <Chat />
        </Show>
      </main>

      {/* Column 3: Dockable Right Inspector Drawer */}
      <Show when={isDesktop() && rightDrawerOpen()}>
        <div class="min-h-0 min-w-0 overflow-hidden">
          <RightDrawer sessionId={parseChatSession(location.pathname)} />
        </div>
      </Show>

      {/* Mobile Overlay Right Drawer */}
      <Show when={!isDesktop() && rightDrawerOpen()}>
        <div class="fixed inset-0 z-30 bg-bg">
          <RightDrawer sessionId={parseChatSession(location.pathname)} />
        </div>
      </Show>

      {/* Pointer-capture drag resize handles straddling the 0.5px column dividers */}
      <Show when={isDesktop() && !sidebarCollapsed()}>
        <DragHandle
          side="sidebar"
          offsetPx={effectiveSidebarWidth()}
          onStart={() => {
            sidebarBase = effectiveSidebarWidth();
            setDragging(true);
          }}
          onDrag={(dx) => {
            setSidebarWidth(clamp(sidebarBase + dx, SIDEBAR_MIN, SIDEBAR_MAX));
          }}
          onEnd={() => setDragging(false)}
        />
      </Show>

      <Show when={isDesktop() && rightDrawerOpen()}>
        <DragHandle
          side="rightbar"
          offsetPx={effectiveRightWidth()}
          onStart={() => {
            rightbarBase = effectiveRightWidth();
            setDragging(true);
          }}
          onDrag={(dx) => {
            setRightDrawerWidth(
              clamp(rightbarBase - dx, RIGHTBAR_MIN, rightBarMaxForTab(rightDrawerTab())),
            );
          }}
          onEnd={() => setDragging(false)}
        />
      </Show>

      {/* Mobile Left Sidebar Drawer */}
      <Show when={mobileDrawerOpen()}>
        <Drawer title={t("navigation")} onClose={() => setMobileDrawerOpen(false)}>
          <Sidebar activePath={active()} inDrawer />
        </Drawer>
      </Show>

      {/* Unified Settings Modal */}
      <SettingsModal />

      {/* Command Palette (⌘K) */}
      <Show when={commandPaletteOpen()}>
        <Modal title={t("command")} onClose={() => setCommandPaletteOpen(false)}>
          <input
            aria-label={t("command.search")}
            placeholder={t("command.search")}
            value={commandQuery()}
            onInput={(e) => setCommandQuery(e.currentTarget.value)}
            class="prx-input w-full py-2.5"
          />
          <div class="flex max-h-80 flex-col gap-0.5 overflow-y-auto">
            <For
              each={pages.filter((p) =>
                t(p.label).toLowerCase().includes(commandQuery().toLowerCase()),
              )}
            >
              {(p) => (
                <a
                  href={p.path}
                  class="flex items-center gap-2.5 rounded-lg px-3 py-2 text-sm text-primary transition-colors hover:bg-subtle"
                  onClick={() => setCommandPaletteOpen(false)}
                >
                  <Icon icon={p.icon} size={16} class="text-secondary" />
                  <span>{t(p.label)}</span>
                </a>
              )}
            </For>
            <SlotHost
              slot="commandPalette"
              query={commandQuery()}
              onSelect={() => setCommandPaletteOpen(false)}
            />
          </div>
        </Modal>
      </Show>
    </div>
  );
}
