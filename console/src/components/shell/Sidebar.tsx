import { useLocation, useNavigate } from "@solidjs/router";
import {
  Clock,
  MessageSquare,
  Moon,
  MoreHorizontal,
  Network,
  Palette,
  PanelLeft,
  PanelLeftClose,
  Plug,
  Plus,
  Search,
  Settings,
  Sparkles,
  Store,
  Sun,
  Users,
} from "lucide";
import { createSignal, For, onCleanup, Show } from "solid-js";
import { diyProfile, mode, setColorMode } from "../../diy/store";
import { type MessageKey, t } from "../../i18n";
import { cleanSessionTitle } from "../../lib/a2ui";
import { post } from "../../lib/api";
import { bootstrap, connection, sessions } from "../../lib/store";
import {
  openCommandPalette,
  openSettings,
  setMobileDrawerOpen,
  setSidebarCollapsed,
  sidebarCollapsed,
} from "../../lib/workspace";
import { groups } from "../../pages/registry";
import { SlotHost } from "../../slots/SlotHost";
import { Icon } from "../ui/icon";
import { toast } from "../ui/toast";

const PINNED_PANELS = [
  { path: "/agents", label: "nav.agents" as MessageKey, icon: Users },
  { path: "/channels", label: "nav.channels" as MessageKey, icon: Network },
  { path: "/connectors", label: "nav.connectors" as MessageKey, icon: Plug },
  { path: "/schedules", label: "nav.schedules" as MessageKey, icon: Clock },
  { path: "/market", label: "nav.market" as MessageKey, icon: Store },
  { path: "/diy", label: "nav.diy" as MessageKey, icon: Palette },
] as const;

const PINNED_PATHS = new Set<string>(["/chat", ...PINNED_PANELS.map((p) => p.path)]);

export function Sidebar(props: { activePath: string; inDrawer?: boolean }) {
  const location = useLocation();
  const navigate = useNavigate();
  const [creating, setCreating] = createSignal(false);
  const [moreOpen, setMoreOpen] = createSignal(false);
  const [sessionQuery, setSessionQuery] = createSignal("");
  const [pinnedSessions, setPinnedSessions] = createSignal<string[]>([]);

  const collapsed = () => !props.inDrawer && sidebarCollapsed();
  const wide = () => !collapsed();

  const currentChatSessionId = () => {
    const match = /^\/chat\/([^/]+)$/.exec(location.pathname);
    if (!match?.[1]) return undefined;
    try {
      return decodeURIComponent(match[1]);
    } catch {
      return undefined;
    }
  };

  const brandTitle = () => diyProfile().brand.title.trim() || "PRX";
  const brandSubtitle = () => diyProfile().brand.subtitle.trim();

  const visiblePinnedPanels = () => {
    const hidden = diyProfile().sidebar.hidden;
    return PINNED_PANELS.filter((item) => !hidden.includes(item.path));
  };

  const secondaryGroups = () => {
    const hidden = diyProfile().sidebar.hidden;
    return groups
      .map((g) => ({
        label: g.label as MessageKey,
        items: g.pages.filter(([id]) => {
          const path = `/${id}`;
          return !PINNED_PATHS.has(path) && !hidden.includes(path);
        }),
      }))
      .filter((g) => g.items.length > 0);
  };

  const filteredSessions = () => {
    const list = sessions.state().value ?? [];
    const q = sessionQuery().trim().toLowerCase();
    const pins = pinnedSessions();
    return [...list]
      .filter(
        (s) =>
          !q ||
          `${s.session_id} ${s.channel} ${s.last_message_preview ?? ""}`.toLowerCase().includes(q),
      )
      .sort(
        (a, b) =>
          Number(pins.includes(b.session_id)) - Number(pins.includes(a.session_id)) ||
          b.updated_at.localeCompare(a.updated_at),
      );
  };

  const handleNewChat = async () => {
    if (creating()) return;
    setCreating(true);
    setMoreOpen(false);
    setMobileDrawerOpen(false);
    try {
      const result = await post<{ session_id: string }>("/api/sessions", {});
      void sessions.refresh();
      navigate(`/chat/${encodeURIComponent(result.session_id)}`);
    } catch {
      toast(t("chat.failed"), "danger");
      navigate("/chat");
    } finally {
      setCreating(false);
    }
  };

  const closeOverlays = () => {
    setMoreOpen(false);
    setMobileDrawerOpen(false);
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Escape" && moreOpen()) {
      setMoreOpen(false);
    }
  };
  window.addEventListener("keydown", onKeyDown);
  onCleanup(() => window.removeEventListener("keydown", onKeyDown));

  return (
    <div
      class={`relative flex h-full flex-col bg-nav text-primary select-none ${
        wide() ? "px-2.5 py-2" : "items-center px-2 py-3"
      }`}
    >
      {/* Top Brand + Collapse Row */}
      <div
        class={`flex h-11 shrink-0 items-center ${
          wide() ? "justify-between gap-2 ps-1.5" : "justify-center"
        }`}
      >
        <Show when={wide()}>
          <button
            type="button"
            onClick={() => {
              closeOverlays();
              navigate("/chat");
            }}
            class="flex min-w-0 items-center gap-2.5 rounded-lg py-1 text-start"
          >
            <span class="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-accent text-accent-ink shadow-xs">
              <Icon icon={Sparkles} size={14} />
            </span>
            <span class="min-w-0">
              <span class="block truncate text-[0.9rem] font-semibold tracking-[-0.015em] text-primary">
                {brandTitle()}
              </span>
              <Show when={brandSubtitle()}>
                <span class="block truncate text-[0.68rem] text-secondary">{brandSubtitle()}</span>
              </Show>
            </span>
          </button>
        </Show>

        <Show when={!props.inDrawer}>
          <button
            type="button"
            aria-label={t("navigation")}
            title={t("navigation")}
            onClick={() => setSidebarCollapsed((c) => !c)}
            class={`group inline-flex shrink-0 items-center justify-center rounded-xl text-secondary transition-colors hover:bg-subtle hover:text-primary ${
              wide() ? "h-8 w-8" : "h-9 w-9"
            }`}
          >
            <Show
              when={wide()}
              fallback={
                <>
                  <span class="flex h-7 w-7 items-center justify-center rounded-lg bg-accent text-accent-ink group-hover:hidden">
                    <Icon icon={Sparkles} size={14} />
                  </span>
                  <Icon icon={PanelLeft} size={18} class="hidden group-hover:inline-flex" />
                </>
              }
            >
              <Icon icon={PanelLeftClose} size={16} />
            </Show>
          </button>
        </Show>
      </div>

      {/* Prominent New Chat CTA (dsh signature bar) */}
      <div class={`shrink-0 ${wide() ? "mt-1.5 mb-2.5 px-0.5" : "mt-2 mb-3"}`}>
        <button
          type="button"
          disabled={creating()}
          aria-label={t("chat.new")}
          title={t("chat.new")}
          onClick={() => void handleNewChat()}
          class={
            wide()
              ? "flex h-[38px] w-full items-center justify-center gap-2 rounded-xl border border-line bg-card px-3 text-[0.875rem] font-medium text-primary shadow-[var(--prx-shadow-sm)] transition-colors hover:border-input-border hover:bg-subtle"
              : "flex h-9 w-9 items-center justify-center rounded-xl border border-line bg-card text-primary shadow-[var(--prx-shadow-sm)] transition-colors hover:bg-subtle"
          }
        >
          <Icon icon={Plus} size={wide() ? 15 : 17} class="text-accent" />
          <Show when={wide()}>
            <span class="truncate">{t("chat.new")}</span>
          </Show>
        </button>
      </div>

      {/* Compact Pinned Global Panels (5 rows + More popover) */}
      <nav
        aria-label={t("navigation")}
        class={`flex shrink-0 flex-col gap-0.5 ${wide() ? "" : "items-center"}`}
      >
        <For each={visiblePinnedPanels()}>
          {(item) => {
            const isActive = () => props.activePath === item.path;
            return (
              <a
                href={item.path}
                title={t(item.label)}
                aria-current={isActive() ? "page" : undefined}
                onClick={closeOverlays}
                class={`group flex items-center rounded-xl transition-colors ${
                  wide() ? "h-8 gap-2.5 px-2.5 text-[0.855rem]" : "h-9 w-9 justify-center"
                } ${
                  isActive()
                    ? "bg-card font-medium text-primary shadow-[0_1px_2px_rgba(0,0,0,0.05)]"
                    : "text-secondary hover:bg-subtle/80 hover:text-primary"
                }`}
              >
                <Icon
                  icon={item.icon}
                  size={wide() ? 16 : 18}
                  class={isActive() ? "text-accent" : "text-secondary group-hover:text-primary"}
                />
                <Show when={wide()}>
                  <span class="truncate">{t(item.label)}</span>
                </Show>
              </a>
            );
          }}
        </For>

        {/* More (...) Popover Launcher */}
        <div class="relative">
          <button
            type="button"
            aria-haspopup="menu"
            aria-expanded={moreOpen() ? "true" : "false"}
            title={t("command")}
            onClick={() => setMoreOpen((open) => !open)}
            class={`group flex items-center rounded-xl transition-colors ${
              wide() ? "h-8 w-full gap-2.5 px-2.5 text-[0.855rem]" : "h-9 w-9 justify-center"
            } ${
              moreOpen()
                ? "bg-card font-medium text-primary shadow-[0_1px_2px_rgba(0,0,0,0.05)]"
                : "text-secondary hover:bg-subtle/80 hover:text-primary"
            }`}
          >
            <Icon
              icon={MoreHorizontal}
              size={wide() ? 16 : 18}
              class={moreOpen() ? "text-accent" : "text-secondary group-hover:text-primary"}
            />
            <Show when={wide()}>
              <span class="truncate">{t("command")}</span>
              <kbd class="ms-auto">⌘K</kbd>
            </Show>
          </button>

          <Show when={moreOpen()}>
            <button
              type="button"
              aria-label={t("common.close")}
              class="fixed inset-0 z-30 cursor-default bg-transparent"
              onClick={() => setMoreOpen(false)}
            />
            <div
              role="menu"
              class="fixed start-[16.5rem] top-20 z-40 max-h-[75dvh] w-64 overflow-y-auto rounded-2xl border border-line bg-card p-2 shadow-[var(--prx-shadow-lg)]"
              style={collapsed() ? { "inset-inline-start": "4rem" } : undefined}
            >
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  setMoreOpen(false);
                  openCommandPalette();
                }}
                class="mb-2 flex w-full items-center gap-2 rounded-xl bg-subtle px-3 py-2 text-[0.8125rem] text-secondary transition-colors hover:text-primary"
              >
                <Icon icon={Search} size={14} />
                <span>{t("command.search")}</span>
                <kbd class="ms-auto">⌘K</kbd>
              </button>

              <div class="flex flex-col gap-3">
                <For each={secondaryGroups()}>
                  {(group) => (
                    <div class="flex flex-col gap-0.5">
                      <div class="px-2.5 py-1 text-[0.68rem] font-semibold uppercase tracking-[0.06em] text-secondary/75">
                        {t(group.label)}
                      </div>
                      <For each={group.items}>
                        {([id, icon]) => {
                          const target = `/${id}`;
                          const isCurrent = () => props.activePath === target;
                          return (
                            <a
                              role="menuitem"
                              href={target}
                              onClick={closeOverlays}
                              class={`flex items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-[0.825rem] transition-colors ${
                                isCurrent()
                                  ? "bg-selected font-medium text-accent"
                                  : "text-primary/90 hover:bg-subtle"
                              }`}
                            >
                              <Icon icon={icon as typeof Store} size={15} class="text-secondary" />
                              <span class="truncate">{t(`nav.${id}` as MessageKey)}</span>
                            </a>
                          );
                        }}
                      </For>
                    </div>
                  )}
                </For>
              </div>
            </div>
          </Show>
        </div>

        <SlotHost
          slot="sidebar.nav"
          activePath={props.activePath}
          compactRail={collapsed()}
          onSelect={closeOverlays}
        />
      </nav>

      {/* Scrollable Middle Hero Area: Live Conversations / Sessions */}
      <Show when={wide()}>
        <div class="mt-3 flex min-h-0 flex-1 flex-col border-t border-line/70 pt-3">
          <div class="mb-2 flex items-center justify-between px-2">
            <span class="text-[0.6875rem] font-semibold uppercase tracking-[0.06em] text-secondary/80">
              {t("chat.threads")}
            </span>
            <Show when={(sessions.state().value?.length ?? 0) > 0}>
              <span class="text-[0.7rem] text-secondary/75 prx-tabular">
                {sessions.state().value?.length}
              </span>
            </Show>
          </div>

          <Show when={(sessions.state().value?.length ?? 0) > 3}>
            <div class="relative mb-2 flex items-center px-0.5">
              <Icon
                icon={Search}
                size={13}
                class="pointer-events-none absolute start-3 text-secondary/70"
              />
              <input
                aria-label={t("chat.search")}
                placeholder={t("chat.search")}
                value={sessionQuery()}
                onInput={(e) => setSessionQuery(e.currentTarget.value)}
                class="prx-input h-8 w-full rounded-lg bg-card/70 py-1 ps-8 text-[0.78rem]"
              />
            </div>
          </Show>

          <div class="flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto pe-0.5">
            <For
              each={filteredSessions()}
              fallback={
                <p class="px-2.5 py-6 text-center text-[0.78rem] text-secondary/75">
                  {t("chat.select")}
                </p>
              }
            >
              {(session) => {
                const isActive = () => currentChatSessionId() === session.session_id;
                const isPinned = () => pinnedSessions().includes(session.session_id);
                return (
                  <div
                    class={`group flex items-center rounded-xl transition-colors ${
                      isActive()
                        ? "bg-card shadow-[0_1px_2px_rgba(0,0,0,0.05)]"
                        : "hover:bg-subtle/80"
                    }`}
                  >
                    <button
                      type="button"
                      onClick={() => {
                        closeOverlays();
                        navigate(`/chat/${encodeURIComponent(session.session_id)}`);
                      }}
                      class="flex min-w-0 flex-1 items-center gap-2 px-2.5 py-2 text-start"
                    >
                      <Icon
                        icon={MessageSquare}
                        size={14}
                        class={isActive() ? "text-accent" : "text-secondary/70"}
                      />
                      <span class="min-w-0 flex-1">
                        <bdi
                          class={`block truncate text-[0.825rem] ${
                            isActive() ? "font-medium text-primary" : "text-primary/90"
                          }`}
                        >
                          {cleanSessionTitle(session.last_message_preview, session.session_id)}
                        </bdi>
                        <bdi class="block truncate text-[0.68rem] text-secondary/80">
                          {session.channel} · {session.status}
                        </bdi>
                      </span>
                    </button>
                    <button
                      type="button"
                      aria-label={t("chat.pin")}
                      aria-pressed={isPinned() ? "true" : "false"}
                      onClick={() =>
                        setPinnedSessions((prev) =>
                          prev.includes(session.session_id)
                            ? prev.filter((id) => id !== session.session_id)
                            : [...prev, session.session_id],
                        )
                      }
                      class={`me-1 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-xs transition-opacity hover:bg-subtle ${
                        isPinned()
                          ? "text-accent opacity-100"
                          : "text-secondary opacity-0 group-hover:opacity-100"
                      }`}
                    >
                      {isPinned() ? "★" : "☆"}
                    </button>
                  </div>
                );
              }}
            </For>
          </div>
        </div>
      </Show>

      <Show when={!wide()}>
        <div class="flex-1" />
      </Show>

      {/* Clean Footer: Settings + Mode Toggle + Live Status Dot */}
      <div
        class={`mt-2 flex shrink-0 border-t border-line/70 pt-2 ${
          wide() ? "items-center gap-1" : "flex-col items-center gap-1.5"
        }`}
      >
        <button
          type="button"
          title={t("nav.config")}
          aria-label={t("nav.config")}
          onClick={() => {
            closeOverlays();
            openSettings("general");
          }}
          class={
            wide()
              ? "flex h-9 min-w-0 flex-1 items-center gap-2.5 rounded-xl px-2.5 text-[0.84rem] font-medium text-secondary transition-colors hover:bg-subtle hover:text-primary"
              : "flex h-9 w-9 items-center justify-center rounded-xl text-secondary transition-colors hover:bg-subtle hover:text-primary"
          }
        >
          <Icon icon={Settings} size={wide() ? 16 : 18} />
          <Show when={wide()}>
            <span class="truncate">{t("nav.config")}</span>
            <span
              title={`${t(connection())} · ${bootstrap.state().value?.autonomy ?? t("common.unknown")}`}
              class={`ms-auto h-2 w-2 shrink-0 rounded-full ${
                connection() === "connected"
                  ? "bg-success shadow-[0_0_0_3px_color-mix(in_srgb,var(--prx-success)_18%,transparent)]"
                  : "bg-warning"
              }`}
            />
          </Show>
        </button>

        <button
          type="button"
          aria-label={t(mode() === "dark" ? "mode.light" : "mode.dark")}
          title={t(mode() === "dark" ? "mode.light" : "mode.dark")}
          onClick={() => setColorMode(mode() === "dark" ? "light" : "dark")}
          class="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl text-secondary transition-colors hover:bg-subtle hover:text-primary"
        >
          <Icon icon={mode() === "dark" ? Sun : Moon} size={wide() ? 16 : 18} />
        </button>
      </div>
    </div>
  );
}
