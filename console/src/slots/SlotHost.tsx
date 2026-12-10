import { Boxes, ExternalLink } from "lucide";
import { createSignal, For, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { Modal } from "../components/ui/modal";
import { pluginsForSlot } from "../diy/store";
import { t } from "../i18n";
import type { PluginSlot, UiPlugin } from "../lib/diy-api";
import { SandboxPluginFrame } from "../sdk/SandboxPluginFrame";

export function SlotHost(props: {
  slot: PluginSlot;
  activePath?: string;
  compactRail?: boolean;
  query?: string;
  context?: Record<string, unknown>;
  onSelect?: () => void;
}) {
  const mounted = () => pluginsForSlot(props.slot);
  const [activeModalPlugin, setActiveModalPlugin] = createSignal<UiPlugin | undefined>(undefined);

  return (
    <Show when={mounted().length > 0}>
      <Show when={props.slot === "sidebar.nav"}>
        <div class="border-t border-line pt-3">
          <Show when={!props.compactRail}>
            <h2 class="mb-1 px-2.5 text-[0.6875rem] font-semibold uppercase tracking-[0.06em] text-secondary/80">
              {t("slot.sidebarNav")}
            </h2>
          </Show>
          <For each={mounted()}>
            {(plugin) => {
              const target = `/plugin/${encodeURIComponent(plugin.id)}`;
              const isCurrent = () => props.activePath === target;
              return (
                <a
                  href={target}
                  title={plugin.name}
                  aria-current={isCurrent() ? "page" : undefined}
                  onClick={() => props.onSelect?.()}
                  class={`flex items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-[0.875rem] transition-colors ${
                    isCurrent()
                      ? "bg-card text-primary font-medium shadow-[0_1px_2px_rgba(0,0,0,0.06)]"
                      : "text-secondary hover:bg-subtle/80 hover:text-primary"
                  }`}
                >
                  <Icon icon={Boxes} size={16} class={isCurrent() ? "text-accent" : ""} />
                  <Show when={!props.compactRail}>
                    <span class="truncate">{plugin.name}</span>
                  </Show>
                </a>
              );
            }}
          </For>
        </div>
      </Show>

      <Show when={props.slot === "overview.widget"}>
        <div class="grid gap-4 lg:grid-cols-2">
          <For each={mounted()}>
            {(plugin) => (
              <Card>
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="flex items-center gap-2">
                    <h2 class="text-size-section font-semibold">{plugin.name}</h2>
                    <Badge>
                      <bdi>{plugin.tier}</bdi>
                    </Badge>
                  </div>
                  <a
                    href={`/plugin/${encodeURIComponent(plugin.id)}`}
                    class="inline-flex items-center gap-1 text-size-caption text-accent hover:underline"
                  >
                    {t("plugin.openFull")}
                    <Icon icon={ExternalLink} />
                  </a>
                </div>
                <SandboxPluginFrame plugin={plugin} variant="card" context={props.context} />
              </Card>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.slot === "statusBar"}>
        <div class="flex flex-wrap items-center gap-2">
          <For each={mounted()}>
            {(plugin) => (
              <div class="flex items-center gap-1">
                <a
                  href={`/plugin/${encodeURIComponent(plugin.id)}`}
                  title={plugin.name}
                  class="rounded-chip border border-line bg-card px-2 py-1 text-size-caption hover:bg-selected"
                >
                  <bdi>{plugin.name}</bdi>
                </a>
              </div>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.slot === "commandPalette"}>
        <For
          each={mounted().filter((plugin) => {
            const q = (props.query ?? "").trim().toLowerCase();
            if (!q) return true;
            return (
              plugin.name.toLowerCase().includes(q) ||
              plugin.id.toLowerCase().includes(q) ||
              plugin.description.toLowerCase().includes(q)
            );
          })}
        >
          {(plugin) => (
            <a
              href={`/plugin/${encodeURIComponent(plugin.id)}`}
              class="flex items-center justify-between gap-2 rounded-button p-2 hover:bg-selected"
              onClick={() => props.onSelect?.()}
            >
              <span class="flex items-center gap-2">
                <Icon icon={Boxes} />
                <span>{plugin.name}</span>
              </span>
              <Badge>{t("slot.pluginBadge")}</Badge>
            </a>
          )}
        </For>
      </Show>

      <Show when={props.slot === "chat.toolbar"}>
        <div class="flex flex-wrap items-center gap-1">
          <For each={mounted()}>
            {(plugin) => (
              <Button variant="ghost" onClick={() => setActiveModalPlugin(plugin)}>
                <Icon icon={Boxes} />
                {plugin.name}
              </Button>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.slot === "chat.messageAction"}>
        <div class="flex flex-wrap items-center gap-1">
          <For each={mounted()}>
            {(plugin) => (
              <Button variant="ghost" onClick={() => setActiveModalPlugin(plugin)}>
                {plugin.name}
              </Button>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.slot === "session.dashboard"}>
        <div class="grid gap-2 border-b border-line bg-nav p-2">
          <For each={mounted()}>
            {(plugin) => (
              <div class="grid gap-1">
                <span class="text-size-caption font-medium text-secondary">{plugin.name}</span>
                <SandboxPluginFrame plugin={plugin} variant="bar" context={props.context} />
              </div>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.slot === "chat.rightPanel"}>
        <div class="flex flex-col gap-3">
          <For each={mounted()}>
            {(plugin) => (
              <Card>
                <div class="flex items-center justify-between gap-2">
                  <span class="font-semibold">{plugin.name}</span>
                  <a
                    href={`/plugin/${encodeURIComponent(plugin.id)}`}
                    class="text-size-caption text-accent hover:underline"
                  >
                    {t("plugin.openFull")}
                  </a>
                </div>
                <SandboxPluginFrame plugin={plugin} variant="panel" context={props.context} />
              </Card>
            )}
          </For>
        </div>
      </Show>

      <Show when={activeModalPlugin()}>
        {(plugin) => (
          <Modal title={plugin().name} onClose={() => setActiveModalPlugin(undefined)}>
            <SandboxPluginFrame plugin={plugin()} variant="panel" context={props.context} />
          </Modal>
        )}
      </Show>
    </Show>
  );
}
