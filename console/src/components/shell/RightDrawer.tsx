import {
  Boxes,
  ExternalLink,
  FolderOpen,
  GitCompare,
  Globe,
  Maximize2,
  Minimize2,
  PanelRightClose,
  Terminal,
} from "lucide";
import { For, Show } from "solid-js";
import { emitChatDraftInsert, pluginsForSlot } from "../../diy/store";
import { type MessageKey, t } from "../../i18n";
import {
  activeArtifact,
  browserTakeoverNotice,
  closeRightDrawer,
  type RightDrawerTab,
  rightDrawerFullscreen,
  rightDrawerTab,
  setRightDrawerFullscreen,
  setRightDrawerTab,
} from "../../lib/workspace";
import { Changes } from "../../pages/changes";
import { Terminals } from "../../pages/terminals";
import { SlotHost } from "../../slots/SlotHost";
import { BrowserLiveDrawer } from "../browser/BrowserLiveDrawer";
import { OwnerFiles } from "../chat/OwnerFiles";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";

const TABS: readonly { id: RightDrawerTab; label: MessageKey; icon: typeof FolderOpen }[] = [
  { id: "files", label: "chat.files", icon: FolderOpen },
  { id: "changes", label: "nav.changes", icon: GitCompare },
  { id: "terminal", label: "nav.terminals", icon: Terminal },
  { id: "browser", label: "browser.tab", icon: Globe },
  { id: "plugins", label: "slot.sidebarNav", icon: Boxes },
];

export function RightDrawer(props: { sessionId?: string }) {
  const hasDrawerPlugins = () =>
    pluginsForSlot("chat.rightPanel").length > 0 || pluginsForSlot("overview.widget").length > 0;

  return (
    <aside
      aria-label={t("chat.canvas")}
      class={`flex h-full min-h-0 flex-col border-s border-line bg-bg ${
        rightDrawerFullscreen() ? "fixed inset-0 z-30 border-s-0" : "w-full"
      }`}
    >
      {/* Slim dsh-style top strip with dock tabs + fullscreen/collapse controls */}
      <header class="flex h-12 shrink-0 items-center justify-between gap-2 border-b border-line/70 px-2.5">
        <div
          role="tablist"
          aria-label={t("chat.canvas")}
          class="flex min-w-0 items-center gap-0.5 overflow-x-auto"
        >
          <For each={TABS}>
            {(item) => {
              const active = () => rightDrawerTab() === item.id;
              return (
                <button
                  type="button"
                  role="tab"
                  aria-selected={active() ? "true" : "false"}
                  onClick={() => setRightDrawerTab(item.id)}
                  class={`inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-2.5 text-[0.78rem] font-medium transition-colors ${
                    active()
                      ? "bg-subtle text-primary"
                      : "text-secondary hover:bg-subtle/60 hover:text-primary"
                  }`}
                >
                  <Icon icon={item.icon} size={14} class={active() ? "text-accent" : ""} />
                  <span>{t(item.label)}</span>
                  <Show
                    when={
                      item.id === "browser" &&
                      browserTakeoverNotice()?.state === "takeover_requested"
                    }
                  >
                    <span class="h-2 w-2 animate-pulse rounded-full bg-warning" />
                  </Show>
                </button>
              );
            }}
          </For>
        </div>

        <div class="flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            aria-label={t("chat.preview")}
            onClick={() => setRightDrawerFullscreen((f) => !f)}
            class="inline-flex h-7 w-7 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle hover:text-primary"
          >
            <Icon icon={rightDrawerFullscreen() ? Minimize2 : Maximize2} size={14} />
          </button>
          <button
            type="button"
            aria-label={t("common.close")}
            onClick={closeRightDrawer}
            class="inline-flex h-7 w-7 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle hover:text-primary"
          >
            <Icon icon={PanelRightClose} size={15} />
          </button>
        </div>
      </header>

      <div
        class={
          rightDrawerTab() === "browser"
            ? "flex min-h-0 flex-1 flex-col overflow-y-auto p-3"
            : "min-h-0 flex-1 overflow-y-auto p-4"
        }
      >
        <Show when={rightDrawerTab() === "files"}>
          <div class="flex flex-col gap-4">
            <Show when={activeArtifact()}>
              {(artifact) => (
                <div class="flex flex-col gap-2.5 rounded-xl border border-line bg-card p-3.5 shadow-[var(--prx-shadow-sm)]">
                  <div class="flex items-center justify-between gap-2">
                    <span class="rounded-full bg-subtle px-2.5 py-0.5 font-mono text-[0.72rem] text-secondary">
                      <bdi>{artifact().language || "artifact"}</bdi>
                    </span>
                    <div class="flex items-center gap-1.5">
                      <Button
                        variant="ghost"
                        onClick={() =>
                          void navigator.clipboard.writeText(artifact().text).catch(() => {})
                        }
                      >
                        {t("chat.copy")}
                      </Button>
                      <Button
                        variant="secondary"
                        onClick={() => {
                          const url = URL.createObjectURL(
                            new Blob([artifact().text], { type: "text/plain" }),
                          );
                          const a = document.createElement("a");
                          a.href = url;
                          a.download = "artifact.txt";
                          a.click();
                          setTimeout(() => URL.revokeObjectURL(url), 1000);
                        }}
                      >
                        {t("chat.download")}
                      </Button>
                    </div>
                  </div>
                  <Show when={["html", "svg"].includes(artifact().language.toLowerCase())}>
                    <iframe
                      title={t("chat.preview")}
                      sandbox="allow-scripts"
                      srcdoc={`<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'">${artifact().text}`}
                      class="min-h-48 w-full rounded-lg border border-line bg-bg"
                    />
                  </Show>
                  <pre class="max-h-64 overflow-auto whitespace-pre-wrap break-words rounded-lg bg-subtle p-3 text-xs leading-relaxed">
                    {artifact().text}
                  </pre>
                </div>
              )}
            </Show>

            <OwnerFiles
              onInsert={(path) => emitChatDraftInsert(`@file:${JSON.stringify(path)} `)}
            />
          </div>
        </Show>

        <Show when={rightDrawerTab() === "changes"}>
          <Changes />
        </Show>

        <Show when={rightDrawerTab() === "terminal"}>
          <Terminals />
        </Show>

        <Show when={rightDrawerTab() === "browser"}>
          <BrowserLiveDrawer />
        </Show>

        <Show when={rightDrawerTab() === "plugins"}>
          <div class="flex flex-col gap-4">
            <SlotHost slot="chat.rightPanel" context={{ sessionId: props.sessionId }} />
            <SlotHost slot="overview.widget" context={{ sessionId: props.sessionId }} />
            <Show when={!hasDrawerPlugins()}>
              <div class="flex flex-col items-center gap-3 rounded-2xl border border-line bg-card p-6 text-center">
                <div class="flex h-10 w-10 items-center justify-center rounded-xl bg-subtle text-accent">
                  <Icon icon={Boxes} size={18} />
                </div>
                <p class="text-sm text-secondary">{t("diy.noPlugins")}</p>
                <a
                  href="/market"
                  onClick={closeRightDrawer}
                  class="prx-button prx-button-secondary"
                >
                  <span>{t("nav.market")}</span>
                  <Icon icon={ExternalLink} size={14} />
                </a>
              </div>
            </Show>
          </div>
        </Show>
      </div>
    </aside>
  );
}
