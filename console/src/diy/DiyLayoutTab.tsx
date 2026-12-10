import { ArrowDown, ArrowUp, RotateCcw, Save } from "lucide";
import { For } from "solid-js";
import { Button } from "../components/ui/button";
import { Card, CardTitle } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { type MessageKey, t } from "../i18n";
import type { Density, DiyProfile, OverviewWidgetConfig } from "../lib/diy-api";
import { pages } from "../pages/registry";

function widgetLabel(id: string): string {
  if (id === "builtin.status") return t("overview.health");
  if (id === "builtin.cost") return t("overview.cost");
  if (id === "builtin.sessions") return t("overview.console");
  return id;
}

export function DiyLayoutTab(props: {
  draft: DiyProfile;
  busy: boolean;
  onUpdateDraft: (updater: (prev: DiyProfile) => DiyProfile, livePreview?: boolean) => void;
  onSaveProfile: () => void;
  onResetDefaults: () => void;
  onMoveWidget: (index: number, delta: -1 | 1) => void;
  onToggleWidgetEnabled: (id: string) => void;
  onSetWidgetSpan: (id: string, span: number) => void;
  onToggleSidebarList: (field: "hidden" | "pinned", path: string) => void;
}) {
  const sortedWidgets = (): OverviewWidgetConfig[] =>
    [...props.draft.overview_widgets].sort((a, b) => a.order - b.order);

  return (
    <>
      <div class="grid gap-5 lg:grid-cols-2">
        <Card>
          <CardTitle>{t("diy.brandTitle")}</CardTitle>
          <label class="grid gap-1.5">
            <span class="text-size-caption font-medium text-secondary">{t("diy.brandName")}</span>
            <input
              class="prx-input"
              value={props.draft.brand.title}
              onInput={(e) =>
                props.onUpdateDraft((prev) => ({
                  ...prev,
                  brand: { ...prev.brand, title: e.currentTarget.value },
                }))
              }
            />
          </label>
          <label class="grid gap-1.5">
            <span class="text-size-caption font-medium text-secondary">
              {t("diy.brandSubtitle")}
            </span>
            <input
              class="prx-input"
              value={props.draft.brand.subtitle}
              onInput={(e) =>
                props.onUpdateDraft((prev) => ({
                  ...prev,
                  brand: { ...prev.brand, subtitle: e.currentTarget.value },
                }))
              }
            />
          </label>
          <label class="grid gap-1.5">
            <span class="text-size-caption font-medium text-secondary">{t("diy.welcomeHero")}</span>
            <textarea
              rows={3}
              class="prx-input"
              value={props.draft.brand.welcome_hero}
              placeholder={t("diy.welcomeHeroHint")}
              onInput={(e) =>
                props.onUpdateDraft((prev) => ({
                  ...prev,
                  brand: { ...prev.brand, welcome_hero: e.currentTarget.value },
                }))
              }
            />
          </label>
        </Card>

        <Card>
          <CardTitle>{t("diy.layoutSettings")}</CardTitle>
          <div class="grid gap-2">
            <span class="text-size-caption font-medium text-secondary">{t("diy.density")}</span>
            <div class="prx-segmented self-start">
              <For each={["compact", "comfortable", "zen"] as const}>
                {(d: Density) => (
                  <button
                    type="button"
                    class="prx-segment"
                    aria-pressed={props.draft.density === d ? "true" : "false"}
                    onClick={() => props.onUpdateDraft((prev) => ({ ...prev, density: d }), true)}
                  >
                    {t(`diy.density.${d}` as MessageKey)}
                  </button>
                )}
              </For>
            </div>
          </div>

          <label class="grid gap-1.5">
            <span class="text-size-caption font-medium text-secondary">
              {t("diy.defaultRoute")}
            </span>
            <select
              class="prx-input"
              value={props.draft.default_route}
              onChange={(e) =>
                props.onUpdateDraft((prev) => ({ ...prev, default_route: e.currentTarget.value }))
              }
            >
              <For each={pages}>
                {(p) => (
                  <option value={p.path}>
                    {t(p.label)} ({p.path})
                  </option>
                )}
              </For>
            </select>
          </label>

          <div class="flex flex-wrap gap-2 pt-2">
            <Button disabled={props.busy} onClick={() => props.onSaveProfile()}>
              <Icon icon={Save} size={15} />
              <span>{t("diy.saveProfile")}</span>
            </Button>
            <Button
              variant="secondary"
              disabled={props.busy}
              onClick={() => props.onResetDefaults()}
            >
              <Icon icon={RotateCcw} size={15} />
              <span>{t("diy.resetDefaults")}</span>
            </Button>
          </div>
        </Card>
      </div>

      <Card>
        <CardTitle>{t("diy.overviewWidgets")}</CardTitle>
        <div class="grid gap-2">
          <For each={sortedWidgets()}>
            {(w, index) => (
              <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-subtle px-3.5 py-2.5">
                <label class="flex items-center gap-2.5 text-sm">
                  <input
                    type="checkbox"
                    checked={w.enabled}
                    onChange={() => props.onToggleWidgetEnabled(w.id)}
                  />
                  <span class="font-medium text-primary">{widgetLabel(w.id)}</span>
                  <span class="font-mono text-size-caption text-secondary">
                    <bdi>{w.id}</bdi>
                  </span>
                </label>
                <div class="flex items-center gap-1.5">
                  <select
                    aria-label={t("diy.widgetSpan")}
                    class="prx-select-ghost"
                    value={String(w.span)}
                    onChange={(e) =>
                      props.onSetWidgetSpan(w.id, Number(e.currentTarget.value) || 1)
                    }
                  >
                    <option value="1">{t("diy.spanHalf")}</option>
                    <option value="2">{t("diy.spanFull")}</option>
                  </select>
                  <Button
                    variant="ghost"
                    ariaLabel={t("diy.moveUp")}
                    disabled={index() === 0}
                    onClick={() => props.onMoveWidget(index(), -1)}
                  >
                    <Icon icon={ArrowUp} size={14} />
                  </Button>
                  <Button
                    variant="ghost"
                    ariaLabel={t("diy.moveDown")}
                    disabled={index() === sortedWidgets().length - 1}
                    onClick={() => props.onMoveWidget(index(), 1)}
                  >
                    <Icon icon={ArrowDown} size={14} />
                  </Button>
                </div>
              </div>
            )}
          </For>
        </div>
      </Card>

      <Card>
        <CardTitle>{t("diy.sidebarConfig")}</CardTitle>
        <p class="text-size-caption text-secondary">{t("diy.sidebarHint")}</p>
        <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
          <For each={pages}>
            {(p) => {
              const isHidden = () => props.draft.sidebar.hidden.includes(p.path);
              const isPinned = () => props.draft.sidebar.pinned.includes(p.path);
              return (
                <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle px-3 py-2">
                  <span class="truncate text-[0.8125rem] font-medium text-primary">
                    {t(p.label)}
                  </span>
                  <div class="flex items-center gap-1">
                    <button
                      type="button"
                      onClick={() => props.onToggleSidebarList("pinned", p.path)}
                      class={`rounded-md px-2 py-1 text-[0.72rem] font-medium transition-colors ${
                        isPinned()
                          ? "bg-selected text-accent"
                          : "text-secondary hover:bg-card hover:text-primary"
                      }`}
                    >
                      {t("diy.pin")}
                    </button>
                    <button
                      type="button"
                      onClick={() => props.onToggleSidebarList("hidden", p.path)}
                      class={`rounded-md px-2 py-1 text-[0.72rem] font-medium transition-colors ${
                        isHidden()
                          ? "bg-danger/12 text-danger"
                          : "text-secondary hover:bg-card hover:text-primary"
                      }`}
                    >
                      {t(isHidden() ? "diy.hidden" : "diy.visible")}
                    </button>
                  </div>
                </div>
              );
            }}
          </For>
        </div>
      </Card>
    </>
  );
}
