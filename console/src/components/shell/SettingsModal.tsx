import { Dialog } from "@kobalte/core/dialog";
import { useNavigate } from "@solidjs/router";
import {
  Check,
  Cpu,
  ExternalLink,
  LogOut,
  Moon,
  Palette,
  Search,
  Shield,
  SlidersHorizontal,
  Sun,
  X,
} from "lucide";
import { createSignal, For, Show } from "solid-js";
import {
  diyProfile,
  diySkins,
  mode,
  setActiveSkin,
  setColorMode,
  skin,
  updateDiyProfileLocal,
} from "../../diy/store";
import { locale, type MessageKey, setLocale, t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import { locales } from "../../i18n/locales";
import { put, signOut } from "../../lib/api";
import { type Density, saveDiyProfile } from "../../lib/diy-api";
import { bootstrap, connection, defaults, models, status } from "../../lib/store";
import {
  type SettingsTab,
  setSettingsOpen,
  setSettingsTab,
  settingsOpen,
  settingsTab,
} from "../../lib/workspace";
import { Models } from "../../pages/models";
import { Providers } from "../../pages/providers";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";
import { toast } from "../ui/toast";
import { OsPermissionsCard } from "./OsPermissionsCard";

const BUILTIN_SKIN_SWATCHES: Record<
  string,
  { light: [string, string, string]; dark: [string, string, string] }
> = {
  jade: { light: ["#FAF9F5", "#FFFFFF", "#2B755C"], dark: ["#181715", "#21201D", "#5EB898"] },
  amber: { light: ["#FAF9F5", "#FFFFFF", "#C25D3B"], dark: ["#181715", "#21201D", "#DA7756"] },
  cyber: { light: ["#FAF9F5", "#FFFFFF", "#365EC0"], dark: ["#181715", "#21201D", "#7AA2F7"] },
  crimson: { light: ["#FAF9F5", "#FFFFFF", "#A63A4B"], dark: ["#181715", "#21201D", "#E07A8B"] },
  mono: { light: ["#FAF9F5", "#FFFFFF", "#1F1D1A"], dark: ["#181715", "#21201D", "#EAE6DF"] },
};

const TABS: readonly { id: SettingsTab; label: MessageKey; icon: typeof SlidersHorizontal }[] = [
  { id: "general", label: "diy.tabLayout", icon: SlidersHorizontal },
  { id: "appearance", label: "diy.tabSkins", icon: Palette },
  { id: "models", label: "nav.models", icon: Cpu },
  { id: "permissions", label: "overview.console", icon: Shield },
];

export function SettingsModal() {
  const navigate = useNavigate();
  const [busy, setBusy] = createSignal(false);
  const [modelsSubTab, setModelsSubTab] = createSignal<"quick" | "models" | "providers">("quick");
  const [modelQuery, setModelQuery] = createSignal("");

  const close = () => setSettingsOpen(false);

  const jumpTo = (path: string) => {
    close();
    navigate(path);
  };

  const applySkin = async (skinId: string, name: string) => {
    if (busy()) return;
    setBusy(true);
    try {
      setActiveSkin(skinId);
      const saved = await saveDiyProfile({ ...diyProfile(), active_skin: skinId });
      updateDiyProfileLocal(saved);
      toast(t("diy.skinApplied", { name }), "success");
    } catch (err) {
      toast(describeError(err), "danger");
    } finally {
      setBusy(false);
    }
  };

  const applyDensity = async (density: Density) => {
    if (busy()) return;
    setBusy(true);
    try {
      const saved = await saveDiyProfile({ ...diyProfile(), density });
      updateDiyProfileLocal(saved);
    } catch (err) {
      toast(describeError(err), "danger");
    } finally {
      setBusy(false);
    }
  };

  const activeProvider = () => defaults.state().value?.chat.provider ?? "";
  const activeModel = () => defaults.state().value?.chat.model || status.state().value?.model || "";

  const groupedActiveModels = () => {
    const raw = models.state().value?.models ?? [];
    const needle = modelQuery().trim().toLowerCase();
    const byProvider = new Map<string, { provider: string; model: string; source?: string }[]>();
    for (const entry of raw) {
      if (!entry.provider || !entry.model || entry.model === "*") continue;
      const ops = Object.values(entry.operations ?? {});
      if (ops.some((v) => v.includes("retired"))) continue;
      if (entry.operations?.chat?.toLowerCase().includes("unsupported")) continue;
      if (needle && !`${entry.provider} ${entry.model}`.toLowerCase().includes(needle)) continue;
      const bucket = byProvider.get(entry.provider) ?? [];
      if (!bucket.some((x) => x.model === entry.model)) {
        bucket.push({ provider: entry.provider, model: entry.model, source: entry.source });
      }
      byProvider.set(entry.provider, bucket);
    }
    const cur = activeProvider();
    return [...byProvider.entries()].sort(([a], [b]) => {
      if (a === cur && b !== cur) return -1;
      if (b === cur && a !== cur) return 1;
      return a.localeCompare(b);
    });
  };

  const selectDefaultModel = async (provider: string, model: string) => {
    if (busy()) return;
    setBusy(true);
    try {
      await put("/api/defaults", { provider, model });
      await Promise.all([defaults.refresh(), status.refresh(), models.refresh()]);
      toast(`${provider} · ${model}`, "success");
    } catch (err) {
      toast(describeError(err), "danger");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Show when={settingsOpen()}>
      <Dialog
        open={true}
        onOpenChange={(open) => {
          if (!open) close();
        }}
      >
        <Dialog.Portal>
          <Dialog.Overlay class="prx-scrim" />
          <Dialog.Content class="fixed inset-0 z-41 m-auto flex h-[min(42rem,88dvh)] w-[min(58rem,calc(100%-2rem))] flex-col overflow-hidden rounded-2xl border border-line bg-card shadow-[var(--prx-shadow-lg)] md:flex-row">
            {/* Left Settings Navigation */}
            <aside class="flex shrink-0 flex-row gap-1 overflow-x-auto border-b border-line bg-nav p-3 md:w-52 md:flex-col md:border-e md:border-b-0">
              <div class="hidden items-center justify-between px-2.5 pb-3 pt-1 md:flex">
                <Dialog.Title class="text-[0.95rem] font-semibold text-primary">
                  {t("nav.config")}
                </Dialog.Title>
              </div>
              <For each={TABS}>
                {(item) => {
                  const active = () => settingsTab() === item.id;
                  return (
                    <button
                      type="button"
                      onClick={() => setSettingsTab(item.id)}
                      class={`flex shrink-0 items-center gap-2.5 rounded-xl px-3 py-2 text-[0.84rem] transition-colors ${
                        active()
                          ? "bg-card font-medium text-primary shadow-[0_1px_2px_rgba(0,0,0,0.05)]"
                          : "text-secondary hover:bg-subtle hover:text-primary"
                      }`}
                    >
                      <Icon icon={item.icon} size={15} class={active() ? "text-accent" : ""} />
                      <span>{t(item.label)}</span>
                    </button>
                  );
                }}
              </For>
              <div class="mt-auto hidden pt-4 md:block">
                <button
                  type="button"
                  onClick={signOut}
                  class="flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-[0.84rem] text-danger/90 transition-colors hover:bg-danger/10"
                >
                  <Icon icon={LogOut} size={15} />
                  <span>{t("signOut")}</span>
                </button>
              </div>
            </aside>

            {/* Right Settings Content Pane */}
            <div class="flex min-h-0 min-w-0 flex-1 flex-col bg-bg/50">
              <header class="flex h-13 shrink-0 items-center justify-between border-b border-line/70 px-6">
                <h2 class="text-[1rem] font-semibold text-primary">
                  {t(TABS.find((item) => item.id === settingsTab())?.label ?? "nav.config")}
                </h2>
                <Dialog.CloseButton
                  aria-label={t("common.close")}
                  class="inline-flex h-8 w-8 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle hover:text-primary"
                >
                  <Icon icon={X} size={16} />
                </Dialog.CloseButton>
              </header>

              <div class="min-h-0 flex-1 overflow-y-auto p-6">
                {/* TAB 1: GENERAL */}
                <Show when={settingsTab() === "general"}>
                  <div class="flex flex-col gap-5">
                    <div class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-line bg-card p-4">
                      <div>
                        <div class="text-sm font-medium text-primary">{t("language")}</div>
                        <div class="text-xs text-secondary">
                          {bootstrap.state().value?.locales.length ?? 15}{" "}
                          {t("overview.localesCount")}
                        </div>
                      </div>
                      <select
                        aria-label={t("language")}
                        value={locale()}
                        onChange={(e) => void setLocale(e.currentTarget.value)}
                      >
                        <For each={locales}>{(l) => <option value={l.code}>{l.label}</option>}</For>
                      </select>
                    </div>

                    <div class="grid gap-3 sm:grid-cols-2">
                      <div class="prx-metric">
                        <div class="text-xs text-secondary">{t("overview.health")}</div>
                        <div class="mt-1 flex items-center gap-2 text-sm font-semibold text-primary">
                          <span
                            class={`h-2 w-2 rounded-full ${
                              connection() === "connected" ? "bg-success" : "bg-warning"
                            }`}
                          />
                          <span>{t(connection())}</span>
                        </div>
                      </div>
                      <div class="prx-metric">
                        <div class="text-xs text-secondary">{t("overview.autonomy")}</div>
                        <div class="mt-1 text-sm font-semibold text-primary">
                          <bdi>{bootstrap.state().value?.autonomy ?? t("common.unknown")}</bdi>
                        </div>
                      </div>
                      <div class="prx-metric">
                        <div class="text-xs text-secondary">{t("overview.version")}</div>
                        <div class="mt-1 font-mono text-sm font-semibold text-primary">
                          <bdi>{status.state().value?.version ?? t("common.unknown")}</bdi>
                        </div>
                      </div>
                      <div class="prx-metric">
                        <div class="text-xs text-secondary">{t("chat.model")}</div>
                        <div class="mt-1 truncate font-mono text-sm font-semibold text-primary">
                          <bdi>{activeModel() || t("common.unknown")}</bdi>
                        </div>
                      </div>
                    </div>

                    <div class="flex flex-wrap items-center justify-between gap-2 border-t border-line pt-4">
                      <Button variant="secondary" onClick={() => jumpTo("/overview")}>
                        <span>{t("nav.overview")}</span>
                        <Icon icon={ExternalLink} size={14} />
                      </Button>
                      <Button variant="danger" onClick={signOut}>
                        <Icon icon={LogOut} size={14} />
                        <span>{t("signOut")}</span>
                      </Button>
                    </div>
                  </div>
                </Show>

                {/* TAB 2: APPEARANCE & SKINS */}
                <Show when={settingsTab() === "appearance"}>
                  <div class="flex flex-col gap-5">
                    <div class="grid gap-2">
                      <div class="text-xs font-medium text-secondary">
                        {t("mode.light")} / {t("mode.dark")}
                      </div>
                      <div class="grid grid-cols-2 gap-3">
                        <button
                          type="button"
                          onClick={() => setColorMode("light")}
                          class={`flex items-center gap-3 rounded-xl border p-3.5 text-start transition-all ${
                            mode() === "light"
                              ? "border-accent/60 bg-selected/50 ring-1 ring-accent/25"
                              : "border-line bg-card hover:border-input-border"
                          }`}
                        >
                          <span class="flex h-9 w-9 items-center justify-center rounded-lg bg-[#FAF9F5] text-[#C25D3B] border border-black/10">
                            <Icon icon={Sun} size={17} />
                          </span>
                          <span class="text-sm font-medium text-primary">{t("mode.light")}</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => setColorMode("dark")}
                          class={`flex items-center gap-3 rounded-xl border p-3.5 text-start transition-all ${
                            mode() === "dark"
                              ? "border-accent/60 bg-selected/50 ring-1 ring-accent/25"
                              : "border-line bg-card hover:border-input-border"
                          }`}
                        >
                          <span class="flex h-9 w-9 items-center justify-center rounded-lg bg-[#181715] text-[#DA7756] border border-white/10">
                            <Icon icon={Moon} size={17} />
                          </span>
                          <span class="text-sm font-medium text-primary">{t("mode.dark")}</span>
                        </button>
                      </div>
                    </div>

                    <div class="grid gap-2">
                      <div class="flex items-center justify-between">
                        <span class="text-xs font-medium text-secondary">
                          {t("diy.availableSkins")}
                        </span>
                        <button
                          type="button"
                          onClick={() => jumpTo("/diy")}
                          class="inline-flex items-center gap-1 text-xs font-medium text-accent hover:underline"
                        >
                          <span>{t("nav.diy")}</span>
                          <Icon icon={ExternalLink} size={12} />
                        </button>
                      </div>
                      <div class="grid gap-2.5 sm:grid-cols-3">
                        <For each={diySkins()}>
                          {(s) => {
                            const active = () => skin() === s.id;
                            const pair = () => {
                              const builtin = s.builtin ? BUILTIN_SKIN_SWATCHES[s.id] : undefined;
                              if (builtin) return mode() === "dark" ? builtin.dark : builtin.light;
                              return [
                                s.preview_colors[0] || "#181715",
                                s.preview_colors[1] || "#21201D",
                                s.preview_colors[2] || "#DA7756",
                              ] as const;
                            };
                            return (
                              <button
                                type="button"
                                disabled={busy()}
                                onClick={() => void applySkin(s.id, s.name)}
                                class={`flex flex-col gap-2 rounded-xl border p-3 text-start transition-all ${
                                  active()
                                    ? "border-accent/60 bg-selected/45 ring-1 ring-accent/25"
                                    : "border-line bg-card hover:border-input-border"
                                }`}
                              >
                                <div
                                  class="flex h-11 items-end justify-between rounded-lg border border-line/60 p-2"
                                  style={{ background: pair()[0] }}
                                >
                                  <span
                                    class="h-3.5 w-10 rounded"
                                    style={{ background: pair()[1] }}
                                  />
                                  <span
                                    class="h-3.5 w-7 rounded-full"
                                    style={{ background: pair()[2] }}
                                  />
                                </div>
                                <div class="flex items-center justify-between gap-1">
                                  <span class="truncate text-xs font-semibold text-primary">
                                    {s.name}
                                  </span>
                                  <Show when={active()}>
                                    <Icon icon={Check} size={14} class="text-accent" />
                                  </Show>
                                </div>
                              </button>
                            );
                          }}
                        </For>
                      </div>
                    </div>

                    <div class="grid gap-2">
                      <span class="text-xs font-medium text-secondary">{t("diy.density")}</span>
                      <div class="prx-segmented self-start">
                        <For each={["compact", "comfortable", "zen"] as const}>
                          {(d) => (
                            <button
                              type="button"
                              class="prx-segment"
                              aria-pressed={diyProfile().density === d ? "true" : "false"}
                              onClick={() => void applyDensity(d)}
                            >
                              {t(`diy.density.${d}` as MessageKey)}
                            </button>
                          )}
                        </For>
                      </div>
                    </div>
                  </div>
                </Show>

                {/* TAB 3: MODELS & PROVIDERS */}
                <Show when={settingsTab() === "models"}>
                  <div class="flex flex-col gap-4">
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <div class="prx-segmented">
                        <button
                          type="button"
                          class="prx-segment"
                          aria-pressed={modelsSubTab() === "quick" ? "true" : "false"}
                          onClick={() => setModelsSubTab("quick")}
                        >
                          {t("routing.default")}
                        </button>
                        <button
                          type="button"
                          class="prx-segment"
                          aria-pressed={modelsSubTab() === "models" ? "true" : "false"}
                          onClick={() => setModelsSubTab("models")}
                        >
                          {t("nav.models")}
                        </button>
                        <button
                          type="button"
                          class="prx-segment"
                          aria-pressed={modelsSubTab() === "providers" ? "true" : "false"}
                          onClick={() => setModelsSubTab("providers")}
                        >
                          {t("nav.providers")}
                        </button>
                      </div>
                    </div>

                    <Show when={modelsSubTab() === "quick"}>
                      <div class="relative flex items-center">
                        <Icon
                          icon={Search}
                          size={14}
                          class="pointer-events-none absolute start-3 text-secondary/75"
                        />
                        <input
                          type="search"
                          aria-label={t("chat.model")}
                          placeholder={t("chat.model")}
                          value={modelQuery()}
                          onInput={(e) => setModelQuery(e.currentTarget.value)}
                          class="prx-input w-full rounded-xl bg-card py-2 ps-9 text-[0.84rem]"
                        />
                      </div>
                      <div class="flex flex-col gap-4">
                        <For each={groupedActiveModels()}>
                          {([provider, items]) => (
                            <div class="flex flex-col gap-2">
                              <div class="flex items-center justify-between px-1">
                                <span class="text-xs font-semibold uppercase tracking-[0.05em] text-secondary">
                                  <bdi>{provider}</bdi>
                                </span>
                                <span class="text-xs text-secondary/75 prx-tabular">
                                  {items.length}
                                </span>
                              </div>
                              <div class="grid gap-2 sm:grid-cols-2">
                                <For each={items}>
                                  {(item) => {
                                    const isCurrent = () =>
                                      item.provider === activeProvider() &&
                                      item.model === activeModel();
                                    return (
                                      <button
                                        type="button"
                                        disabled={busy()}
                                        onClick={() =>
                                          void selectDefaultModel(item.provider, item.model)
                                        }
                                        class={`flex items-center justify-between gap-2 rounded-xl border px-3.5 py-2.5 text-start transition-all ${
                                          isCurrent()
                                            ? "border-accent/60 bg-selected/45 ring-1 ring-accent/25"
                                            : "border-line bg-card hover:border-input-border"
                                        }`}
                                      >
                                        <span class="min-w-0">
                                          <bdi class="block truncate font-mono text-[0.8rem] font-medium text-primary">
                                            {item.model}
                                          </bdi>
                                          <Show when={item.source}>
                                            <span class="block truncate text-[0.7rem] text-secondary">
                                              {item.source}
                                            </span>
                                          </Show>
                                        </span>
                                        <Show when={isCurrent()}>
                                          <Icon
                                            icon={Check}
                                            size={15}
                                            class="shrink-0 text-accent"
                                          />
                                        </Show>
                                      </button>
                                    );
                                  }}
                                </For>
                              </div>
                            </div>
                          )}
                        </For>
                      </div>
                    </Show>

                    <Show when={modelsSubTab() === "models"}>
                      <Models />
                    </Show>

                    <Show when={modelsSubTab() === "providers"}>
                      <Providers />
                    </Show>
                  </div>
                </Show>

                {/* TAB 4: CONFIG & PERMISSIONS */}
                <Show when={settingsTab() === "permissions"}>
                  <div class="flex flex-col gap-4">
                    <div class="grid gap-3 sm:grid-cols-2">
                      <div class="prx-metric">
                        <div class="text-xs text-secondary">{t("overview.autonomy")}</div>
                        <div class="mt-1 text-base font-semibold text-primary">
                          <bdi>{bootstrap.state().value?.autonomy ?? t("common.unknown")}</bdi>
                        </div>
                      </div>
                      <div class="prx-metric">
                        <div class="text-xs text-secondary">{t("overview.memory")}</div>
                        <div class="mt-1 text-base font-semibold text-primary">
                          <bdi>{status.state().value?.memory_backend ?? t("common.unknown")}</bdi>
                        </div>
                      </div>
                    </div>

                    <OsPermissionsCard />

                    <div class="grid gap-2 sm:grid-cols-2">
                      <Button variant="secondary" onClick={() => jumpTo("/config")}>
                        <span>{t("nav.config")}</span>
                        <Icon icon={ExternalLink} size={14} />
                      </Button>
                      <Button variant="secondary" onClick={() => jumpTo("/approvals")}>
                        <span>{t("nav.approvals")}</span>
                        <Icon icon={ExternalLink} size={14} />
                      </Button>
                      <Button variant="secondary" onClick={() => jumpTo("/routing")}>
                        <span>{t("nav.routing")}</span>
                        <Icon icon={ExternalLink} size={14} />
                      </Button>
                      <Button variant="secondary" onClick={() => jumpTo("/logs")}>
                        <span>{t("nav.logs")}</span>
                        <Icon icon={ExternalLink} size={14} />
                      </Button>
                    </div>
                  </div>
                </Show>
              </div>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog>
    </Show>
  );
}
