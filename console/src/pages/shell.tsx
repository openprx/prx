import { useLocation, useNavigate } from "@solidjs/router";
import { Menu, Search, X } from "lucide";
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Drawer } from "../components/ui/drawer";
import { Icon } from "../components/ui/icon";
import { Modal } from "../components/ui/modal";
import { type MessageKey, t } from "../i18n";
import { signOut } from "../lib/api";
import { startLive } from "../lib/live";
import { bootstrap, connection } from "../lib/store";
import { closeTab, openTab, openTabs, pinned } from "../lib/tabs";
import { Agents } from "./agents";
import { Approvals } from "./approvals";
import { Changes } from "./changes";
import { Channels } from "./channels";
import { Chat } from "./chat";
import { Config } from "./config";
import { Cost } from "./cost";
import { DecisionEngine } from "./decision-engine";
import { Hooks } from "./hooks";
import { Logs } from "./logs";
import { Mcp } from "./mcp";
import { Memory } from "./memory";
import { Models } from "./models";
import { Overview } from "./overview";
import { Plugins } from "./plugins";
import { Language, Theme } from "./preferences";
import { Prompts } from "./prompts";
import { Providers } from "./providers";
import { groups, pageFor, pages } from "./registry";
import { Routing } from "./routing";
import { Runtime } from "./runtime";
import { Schedules } from "./schedules";
import { Sessions } from "./sessions";
import { Skills } from "./skills";
import { Terminals } from "./terminals";
import { Xin } from "./xin";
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
  };
  const location = useLocation();
  const navigate = useNavigate();
  const [rail, setRail] = createSignal(false);
  const [drawer, setDrawer] = createSignal(false);
  const [palette, setPalette] = createSignal(false);
  const [query, setQuery] = createSignal("");
  const active = () => pageFor(location.pathname)?.path ?? "/overview";
  createEffect(active, (path) => openTab(path));
  const stop = startLive();
  onCleanup(stop);
  const shortcut = (e: KeyboardEvent) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      setPalette((value) => !value);
      setQuery("");
    }
  };
  window.addEventListener("keydown", shortcut);
  onCleanup(() => window.removeEventListener("keydown", shortcut));
  const close = (path: string) => {
    const next = closeTab(path);
    if (next && active() === path) navigate(next);
  };
  const nav = () => (
    <nav aria-label={t("navigation")} class="flex flex-col gap-4 p-2">
      <For each={groups}>
        {(group) => (
          <div>
            <Show when={!rail() || drawer()}>
              <h2 class="px-2 py-1 text-size-caption font-semibold uppercase text-secondary">
                {t(group.label as MessageKey)}
              </h2>
            </Show>
            <For each={group.pages}>
              {([id, icon]) => (
                <a
                  href={`/${id}`}
                  title={t(`nav.${id}` as MessageKey)}
                  aria-current={active() === `/${id}` ? "page" : undefined}
                  onClick={() => setDrawer(false)}
                  class={`flex items-center gap-3 rounded-button p-2 hover:bg-selected ${active() === `/${id}` ? "bg-selected text-accent" : ""}`}
                >
                  <Icon icon={icon} />
                  <Show when={!rail() || drawer()}>{t(`nav.${id}` as MessageKey)}</Show>
                </a>
              )}
            </For>
          </div>
        )}
      </For>
    </nav>
  );
  return (
    <div class="flex h-dvh overflow-hidden">
      <aside
        class={`hidden shrink-0 flex-col overflow-y-auto border-e border-line bg-nav md:flex ${rail() ? "w-14" : "w-60"}`}
      >
        <Button variant="ghost" ariaLabel={t("navigation")} onClick={() => setRail((x) => !x)}>
          <Icon icon={Menu} />
          <Show when={!rail()}>PRX</Show>
        </Button>
        {nav()}
      </aside>
      <div class="flex min-w-0 flex-1 flex-col">
        <header class="flex flex-wrap items-center gap-2 border-b border-line bg-nav p-2">
          <Button
            class="md:hidden"
            variant="ghost"
            ariaLabel={t("navigation")}
            onClick={() => setDrawer(true)}
          >
            <Icon icon={Menu} />
          </Button>
          <Button
            variant="ghost"
            onClick={() => {
              setQuery("");
              setPalette(true);
            }}
          >
            <Icon icon={Search} />
            {t("command")} <kbd>⌘K</kbd>
          </Button>
          <Badge tone={connection() === "connected" ? "success" : "warning"}>
            {t(connection())}
          </Badge>
          <Badge>
            <bdi>{bootstrap.state().value?.autonomy ?? t("common.unknown")}</bdi>
          </Badge>
          <div class="flex flex-wrap items-center gap-2 ms-auto">
            <Theme />
            <Language />
            <Button variant="secondary" onClick={signOut}>
              {t("signOut")}
            </Button>
          </div>
        </header>
        <div
          role="tablist"
          aria-label={t("tabs")}
          class="flex shrink-0 overflow-x-auto border-b border-line bg-nav"
        >
          <For each={openTabs()}>
            {(path) => (
              <div
                class={`flex shrink-0 items-center border-e border-line ${active() === path ? "bg-bg text-accent" : ""}`}
              >
                <a
                  role="tab"
                  aria-selected={active() === path ? "true" : "false"}
                  aria-controls={`panel${path}`}
                  id={`tab${path}`}
                  href={path}
                  class="px-3 py-2"
                  onAuxClick={(e) => {
                    if (e.button === 1) {
                      e.preventDefault();
                      close(path);
                    }
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Delete") close(path);
                  }}
                >
                  {t(pageFor(path)?.label ?? "nav.overview")}
                </a>
                <Show when={!pinned.includes(path)}>
                  <button
                    type="button"
                    aria-label={t("common.close")}
                    class="p-2"
                    onClick={() => close(path)}
                  >
                    <Icon icon={X} />
                  </button>
                </Show>
              </div>
            )}
          </For>
        </div>
        <main class="relative min-h-0 flex-1">
          <For each={openTabs()}>
            {(path) => {
              const shown = () => active() === path;
              return (
                <section
                  id={`panel${path}`}
                  role="tabpanel"
                  aria-labelledby={`tab${path}`}
                  inert={!shown()}
                  class={`absolute inset-0 overflow-y-auto ${shown() ? "" : "invisible"}`}
                >
                  <Show
                    when={path === "/chat"}
                    fallback={
                      <div class="mx-auto flex max-w-6xl flex-col gap-4 p-4">
                        <Show
                          when={path === "/overview"}
                          fallback={
                            <>
                              <h1 class="text-size-page font-semibold">
                                {t(pageFor(path)?.label ?? "nav.overview")}
                              </h1>
                              <Show
                                when={path === "/prompts" || path in studios}
                                fallback={
                                  <Card>
                                    <h2 class="font-semibold">{t("placeholder.title")}</h2>
                                    <p class="text-secondary">{t("placeholder.body")}</p>
                                  </Card>
                                }
                              >
                                {(() => {
                                  const Studio = studios[path as keyof typeof studios] ?? Prompts;
                                  return <Studio />;
                                })()}
                              </Show>
                            </>
                          }
                        >
                          <Overview />
                        </Show>
                      </div>
                    }
                  >
                    <Chat />
                  </Show>
                </section>
              );
            }}
          </For>
        </main>
      </div>
      <Show when={drawer()}>
        <Drawer title={t("navigation")} onClose={() => setDrawer(false)}>
          {nav()}
        </Drawer>
      </Show>
      <Show when={palette()}>
        <Modal title={t("command")} onClose={() => setPalette(false)}>
          <input
            aria-label={t("command.search")}
            placeholder={t("command.search")}
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
            class="rounded-input border border-line bg-input p-3"
          />
          <div class="max-h-80 overflow-y-auto">
            <For
              each={pages.filter((p) => t(p.label).toLowerCase().includes(query().toLowerCase()))}
            >
              {(p) => (
                <a
                  href={p.path}
                  class="flex items-center gap-2 rounded-button p-2 hover:bg-selected"
                  onClick={() => setPalette(false)}
                >
                  <Icon icon={p.icon} />
                  {t(p.label)}
                </a>
              )}
            </For>
          </div>
        </Modal>
      </Show>
    </div>
  );
}
