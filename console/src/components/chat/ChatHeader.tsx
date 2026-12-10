import {
  Boxes,
  FolderOpen,
  GitCompare,
  Globe,
  Menu,
  PanelRight,
  Plus,
  SlidersHorizontal,
  Terminal,
} from "lucide";
import { For, Show } from "solid-js";
import { t } from "../../i18n";
import type { ChatDetailLevel } from "../../lib/chatTrace";
import { agents } from "../../lib/store";
import {
  browserTakeoverNotice,
  type RightDrawerTab,
  rightDrawerOpen,
  rightDrawerTab,
  setMobileDrawerOpen,
  toggleRightDrawer,
} from "../../lib/workspace";
import { SlotHost } from "../../slots/SlotHost";
import { Icon } from "../ui/icon";

export function ChatHeader(props: {
  title: string;
  sessionId?: string;
  agent: string;
  onAgentChange: (next: string) => void;
  onCreateAgent: () => void;
  detailLevel: ChatDetailLevel;
  onDetailLevelChange: (next: ChatDetailLevel) => void;
  busy: boolean;
}) {
  const drawerTabActive = (tab: RightDrawerTab) => rightDrawerOpen() && rightDrawerTab() === tab;
  const hasBrowserTakeoverAlert = () => browserTakeoverNotice()?.state === "takeover_requested";

  return (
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
        <bdi>{props.title}</bdi>
      </h1>

      <span aria-hidden="true" class="text-line">
        /
      </span>

      <div class="inline-flex shrink-0 items-center gap-0.5">
        <label class="inline-flex shrink-0 items-center gap-1 text-[0.8125rem] text-secondary">
          <select
            aria-label={t("chat.agent")}
            class="prx-select-ghost max-w-36"
            disabled={props.busy}
            value={props.agent}
            onChange={(e) => props.onAgentChange(e.currentTarget.value)}
          >
            <option value="">{t("chat.main")}</option>
            <Show
              when={
                props.agent &&
                !(agents.state().value?.agents ?? []).some(
                  (item) => item.name === props.agent && item.status !== "retired",
                )
              }
            >
              <option value={props.agent}>{props.agent}</option>
            </Show>
            <For
              each={(agents.state().value?.agents ?? []).filter(
                (item) => item.status !== "retired",
              )}
            >
              {(item) => <option value={item.name}>{item.name}</option>}
            </For>
          </select>
        </label>
        <button
          type="button"
          title={t("agents.create")}
          aria-label={t("agents.create")}
          onClick={() => props.onCreateAgent()}
          class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle hover:text-primary"
        >
          <Icon icon={Plus} size={14} />
        </button>
      </div>

      <label class="hidden shrink-0 items-center gap-1 rounded-lg ps-1.5 text-[0.78rem] text-secondary transition-colors hover:bg-subtle/60 hover:text-primary sm:inline-flex">
        <Icon icon={SlidersHorizontal} size={13} class="shrink-0 opacity-75" />
        <select
          aria-label={t("chat.detailLevel")}
          title={t("chat.detailLevel")}
          class="prx-select-ghost text-[0.78rem]"
          value={props.detailLevel}
          onChange={(e) => {
            const val = e.currentTarget.value;
            if (val === "compact" || val === "standard" || val === "detailed") {
              props.onDetailLevelChange(val);
            }
          }}
        >
          <option value="compact">{t("chat.detailCompact")}</option>
          <option value="standard">{t("chat.detailStandard")}</option>
          <option value="detailed">{t("chat.detailDetailed")}</option>
        </select>
      </label>

      <SlotHost slot="chat.toolbar" context={{ sessionId: props.sessionId }} />
      <SlotHost slot="statusBar" />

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
            title={t("browser.tab")}
            aria-label={t("browser.tab")}
            aria-pressed={drawerTabActive("browser") ? "true" : "false"}
            onClick={() => toggleRightDrawer("browser")}
            class={`inline-flex h-8 items-center gap-1.5 rounded-lg px-2 text-[0.78rem] font-medium transition-colors ${
              hasBrowserTakeoverAlert()
                ? "bg-warning/15 text-warning hover:bg-warning/25"
                : "text-secondary hover:bg-subtle/70 hover:text-primary"
            }`}
          >
            <Icon icon={Globe} size={15} />
            <span class="hidden lg:inline">{t("browser.tab")}</span>
            <Show when={hasBrowserTakeoverAlert()}>
              <span class="h-2 w-2 animate-pulse rounded-full bg-warning" />
            </Show>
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
  );
}
