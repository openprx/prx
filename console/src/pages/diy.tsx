import {
  ArrowDown,
  ArrowUp,
  Copy,
  Download,
  ExternalLink,
  RefreshCw,
  RotateCcw,
  Save,
  Trash2,
  Upload,
} from "lucide";
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card, CardTitle } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { EmptyState } from "../components/ui/state";
import { toast } from "../components/ui/toast";
import { buildTokensCss, contrastRatio, downloadJsonFile, wcagGrade } from "../diy/contrast";
import {
  BUILTIN_SKINS,
  DEFAULT_DIY_PROFILE,
  diyEventStatus,
  diyGeneration,
  diyProfile,
  diySkins,
  diyUiPlugins,
  hydrateDiy,
  mode,
  pluginsForSlot,
  previewDiyDraft,
  setActiveSkin,
  skin,
  triggerDiyReload,
  updateDiyProfileLocal,
} from "../diy/store";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import {
  type Density,
  type DiyBundle,
  type DiyBundleImportResponse,
  type DiyPatchResponse,
  type DiyProfile,
  deleteSkin,
  deleteUiPlugin,
  exportDiyBundle,
  getDiyPatch,
  importDiyBundle,
  installSkin,
  type OverviewWidgetConfig,
  PLUGIN_SLOTS,
  revertDiyPatch,
  type SkinPack,
  saveDiyPatch,
  saveDiyProfile,
  toggleUiPlugin,
} from "../lib/diy-api";
import { pages } from "./registry";

type DiyTab = "layout" | "skins" | "patch" | "plugins" | "bundles";

const BUILTIN_MODE_SWATCHES: Record<
  string,
  { light: [string, string, string, string]; dark: [string, string, string, string] }
> = {
  jade: {
    light: ["#FAF9F5", "#FFFFFF", "#2B755C", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#5EB898", "#F2EFE9"],
  },
  amber: {
    light: ["#FAF9F5", "#FFFFFF", "#C25D3B", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#DA7756", "#F2EFE9"],
  },
  cyber: {
    light: ["#FAF9F5", "#FFFFFF", "#365EC0", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#7AA2F7", "#F2EFE9"],
  },
  crimson: {
    light: ["#FAF9F5", "#FFFFFF", "#A63A4B", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#E07A8B", "#F2EFE9"],
  },
  mono: {
    light: ["#FAF9F5", "#FFFFFF", "#1F1D1A", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#EAE6DF", "#F2EFE9"],
  },
};

function skinPreviewPalette(
  s: SkinPack,
  currentMode: "light" | "dark",
): [string, string, string, string] {
  const builtin = s.builtin ? BUILTIN_MODE_SWATCHES[s.id] : undefined;
  if (builtin) return currentMode === "dark" ? builtin.dark : builtin.light;
  const fallback =
    currentMode === "dark"
      ? (["#181715", "#21201D", "#DA7756", "#F2EFE9"] as const)
      : (["#FAF9F5", "#FFFFFF", "#C25D3B", "#1F1D1A"] as const);
  return [
    s.preview_colors[0] || fallback[0],
    s.preview_colors[1] || fallback[1],
    s.preview_colors[2] || fallback[2],
    s.preview_colors[3] || fallback[3],
  ];
}

const COLOR_TOKENS: readonly {
  key: string;
  labelKey: MessageKey;
  fallbackLight: string;
  fallbackDark: string;
}[] = [
  {
    key: "--color-accent",
    labelKey: "diy.tokenAccent",
    fallbackLight: "#2b755c",
    fallbackDark: "#5eb898",
  },
  { key: "--color-bg", labelKey: "diy.tokenBg", fallbackLight: "#faf9f5", fallbackDark: "#181715" },
  {
    key: "--color-card",
    labelKey: "diy.tokenCard",
    fallbackLight: "#ffffff",
    fallbackDark: "#21201d",
  },
  {
    key: "--color-nav",
    labelKey: "diy.tokenNav",
    fallbackLight: "#f3f1ea",
    fallbackDark: "#131210",
  },
  {
    key: "--color-primary",
    labelKey: "diy.tokenPrimary",
    fallbackLight: "#1f1d1a",
    fallbackDark: "#f2efe9",
  },
  {
    key: "--color-secondary",
    labelKey: "diy.tokenSecondary",
    fallbackLight: "#6e6a63",
    fallbackDark: "#9c968d",
  },
  {
    key: "--color-line",
    labelKey: "diy.tokenLine",
    fallbackLight: "#e4e0d8",
    fallbackDark: "#2f2d29",
  },
];

const EXTRA_TOKENS: readonly { key: string; labelKey: MessageKey; placeholder: string }[] = [
  { key: "--radius-card", labelKey: "diy.tokenRadiusCard", placeholder: "0.875rem" },
  { key: "--radius-button", labelKey: "diy.tokenRadiusButton", placeholder: "0.55rem" },
  {
    key: "--font-sans",
    labelKey: "diy.tokenFontSans",
    placeholder: "Inter, system-ui, sans-serif",
  },
  { key: "--blur-glass", labelKey: "diy.tokenBlurGlass", placeholder: "12px" },
];

function cloneProfile(source: DiyProfile): DiyProfile {
  return {
    ...source,
    brand: { ...source.brand },
    sidebar: {
      hidden: [...source.sidebar.hidden],
      pinned: [...source.sidebar.pinned],
      order: [...source.sidebar.order],
    },
    overview_widgets: source.overview_widgets.map((w) => ({ ...w })),
    custom_tokens: { ...source.custom_tokens },
  };
}

export function Diy() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const signal = controller.signal;

  const [tab, setTab] = createSignal<DiyTab>("skins");
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>(undefined);

  const [draft, setDraft] = createSignal<DiyProfile>(cloneProfile(diyProfile()));
  createEffect(diyProfile, (latest) => {
    setDraft(cloneProfile(latest));
  });

  const [packId, setPackId] = createSignal("");
  const [packName, setPackName] = createSignal("");
  const [packAuthor, setPackAuthor] = createSignal("Workspace Owner");
  const [packMode, setPackMode] = createSignal<"light" | "dark" | "both">("both");
  const [packExtends, setPackExtends] = createSignal<string>("jade");

  const [patchToml, setPatchToml] = createSignal("# Declarative console patch\n");
  const [patchMeta, setPatchMeta] = createSignal<DiyPatchResponse | undefined>(undefined);
  const [patchLoaded, setPatchLoaded] = createSignal(false);

  const [exportedBundle, setExportedBundle] = createSignal<DiyBundle | undefined>(undefined);
  const [importJson, setImportJson] = createSignal("");
  const [importPreview, setImportPreview] = createSignal<DiyBundleImportResponse | undefined>(
    undefined,
  );

  const runAction = async (fn: () => Promise<void>) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    try {
      await fn();
    } catch (cause) {
      if (!signal.aborted) {
        setError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      setBusy(false);
    }
  };

  const loadPatch = async () => {
    const res = await getDiyPatch(signal);
    if (!signal.aborted) {
      setPatchMeta(res);
      setPatchToml(res.toml);
      setPatchLoaded(true);
    }
  };

  createEffect(tab, (nextTab) => {
    if (nextTab === "patch" && !patchLoaded()) {
      void runAction(loadPatch);
    }
  });

  const updateDraft = (updater: (prev: DiyProfile) => DiyProfile, livePreview = false) => {
    const next = updater(draft());
    setDraft(next);
    if (livePreview) {
      previewDiyDraft(next.density, next.custom_tokens, next.active_skin);
    }
  };

  const saveProfileDraft = () =>
    void runAction(async () => {
      const current = draft();
      const saved = await saveDiyProfile(
        {
          active_skin: current.active_skin,
          density: current.density,
          default_route: current.default_route,
          brand: current.brand,
          sidebar: current.sidebar,
          overview_widgets: current.overview_widgets.map((w, idx) => ({ ...w, order: idx })),
          custom_tokens: current.custom_tokens,
        },
        signal,
      );
      updateDiyProfileLocal(saved);
      toast(t("diy.profileSaved"), "success");
    });

  const resetProfileDefaults = () =>
    void runAction(async () => {
      const reset = cloneProfile(DEFAULT_DIY_PROFILE);
      const saved = await saveDiyProfile(reset, signal);
      updateDiyProfileLocal(saved);
      setDraft(cloneProfile(saved));
      toast(t("diy.profileReset"), "neutral");
    });

  const handleHotReload = () =>
    void runAction(async () => {
      const res = await triggerDiyReload(signal);
      if (patchLoaded()) {
        await loadPatch();
      }
      toast(t("diy.reloadedNotice", { generation: res.generation }), "success");
    });

  const moveWidget = (index: number, delta: -1 | 1) => {
    updateDraft((prev) => {
      const list = [...prev.overview_widgets].sort((a, b) => a.order - b.order);
      const target = index + delta;
      if (target < 0 || target >= list.length) return prev;
      const item = list[index];
      const swapped = list[target];
      if (!item || !swapped) return prev;
      list[index] = swapped;
      list[target] = item;
      return {
        ...prev,
        overview_widgets: list.map((w, order) => ({ ...w, order })),
      };
    });
  };

  const toggleWidgetEnabled = (id: string) => {
    updateDraft((prev) => ({
      ...prev,
      overview_widgets: prev.overview_widgets.map((w) =>
        w.id === id ? { ...w, enabled: !w.enabled } : w,
      ),
    }));
  };

  const setWidgetSpan = (id: string, span: number) => {
    updateDraft((prev) => ({
      ...prev,
      overview_widgets: prev.overview_widgets.map((w) => (w.id === id ? { ...w, span } : w)),
    }));
  };

  const toggleSidebarList = (field: "hidden" | "pinned", path: string) => {
    updateDraft((prev) => {
      const list = prev.sidebar[field];
      const next = list.includes(path) ? list.filter((p) => p !== path) : [...list, path];
      return {
        ...prev,
        sidebar: {
          ...prev.sidebar,
          [field]: next,
        },
      };
    });
  };

  const activeSkinAccent = () => {
    const swatches = BUILTIN_MODE_SWATCHES[skin()];
    const fallback = mode() === "dark" ? "#5EB898" : "#2B755C";
    if (!swatches) return fallback;
    return mode() === "dark" ? swatches.dark[2] : swatches.light[2];
  };

  const tokenValue = (key: string, fallbackLight: string, fallbackDark: string) => {
    const existing = draft().custom_tokens[key];
    if (existing) return existing;
    if (key === "--color-accent") return activeSkinAccent();
    return mode() === "dark" ? fallbackDark : fallbackLight;
  };

  const setToken = (key: string, value: string) => {
    updateDraft((prev) => {
      const nextTokens = { ...prev.custom_tokens };
      const clean = value.trim();
      if (!clean) {
        delete nextTokens[key];
      } else {
        nextTokens[key] = clean;
      }
      return { ...prev, custom_tokens: nextTokens };
    }, true);
  };

  const clearCustomTokens = () => {
    updateDraft((prev) => ({ ...prev, custom_tokens: {} }), true);
  };

  const previewBg = () => tokenValue("--color-bg", "#faf9f5", "#181715");
  const previewCard = () => tokenValue("--color-card", "#ffffff", "#21201d");
  const previewText = () => tokenValue("--color-primary", "#1f1d1a", "#f2efe9");
  const previewAccent = () => tokenValue("--color-accent", "#2b755c", "#5eb898");

  const textBgContrast = () => contrastRatio(previewText(), previewBg());
  const textCardContrast = () => contrastRatio(previewText(), previewCard());
  const accentCardContrast = () => contrastRatio(previewAccent(), previewCard());

  const handleApplySkin = (skinId: string, skinName: string) =>
    void runAction(async () => {
      setActiveSkin(skinId);
      const next = { ...draft(), active_skin: skinId };
      setDraft(next);
      const saved = await saveDiyProfile(next, signal);
      updateDiyProfileLocal(saved);
      toast(t("diy.skinApplied", { name: skinName }), "success");
    });

  const handleDeleteSkin = (skinId: string) =>
    void runAction(async () => {
      await deleteSkin(skinId, signal);
      if (skin() === skinId) {
        setActiveSkin("jade");
      }
      await hydrateDiy(signal);
      toast(t("diy.skinDeleted"), "neutral");
    });

  const handleInstallCustomSkin = (e: SubmitEvent) => {
    e.preventDefault();
    const id = packId().trim().toLowerCase();
    const name = packName().trim();
    if (!id || !name) return;
    const tokensCss = buildTokensCss(draft().custom_tokens);
    const previewColors = [previewBg(), previewCard(), previewAccent(), previewText()];
    void runAction(async () => {
      await installSkin(
        {
          id,
          name,
          author: packAuthor().trim() || "Workspace Owner",
          version: "1.0.0",
          mode: packMode(),
          extends: packExtends() || null,
          tokens_css: tokensCss,
          overrides_css: "",
          preview_colors: previewColors,
          expected_sha256: null,
        },
        signal,
      );
      await hydrateDiy(signal);
      setActiveSkin(id);
      const saved = await saveDiyProfile({ ...draft(), active_skin: id }, signal);
      updateDiyProfileLocal(saved);
      setPackId("");
      setPackName("");
      toast(t("diy.skinInstalled", { name }), "success");
    });
  };

  const handleExportSkinJson = () => {
    const id = packId().trim().toLowerCase() || `custom-${skin()}`;
    const name = packName().trim() || `Custom ${skin()}`;
    downloadJsonFile(`${id}.skin.json`, {
      id,
      name,
      author: packAuthor().trim() || "Workspace Owner",
      version: "1.0.0",
      mode: packMode(),
      extends: packExtends() || null,
      tokens_css: buildTokensCss(draft().custom_tokens),
      overrides_css: "",
      preview_colors: [previewBg(), previewCard(), previewAccent(), previewText()],
    });
    toast(t("diy.skinExported"), "success");
  };

  const handleSavePatch = () =>
    void runAction(async () => {
      const res = await saveDiyPatch(patchToml(), signal);
      setPatchMeta(res);
      setPatchToml(res.toml);
      await hydrateDiy(signal);
      toast(t("diy.patchSaved"), "success");
    });

  const handleRevertPatch = () =>
    void runAction(async () => {
      const res = await revertDiyPatch(signal);
      setPatchMeta(res);
      setPatchToml(res.toml);
      await hydrateDiy(signal);
      toast(t("diy.patchReverted"), "neutral");
    });

  const handleTogglePlugin = (id: string, enabled: boolean) =>
    void runAction(async () => {
      await toggleUiPlugin(id, enabled, signal);
      await hydrateDiy(signal);
      toast(t(enabled ? "diy.pluginEnabled" : "diy.pluginDisabled"), "success");
    });

  const handleDeletePlugin = (id: string) =>
    void runAction(async () => {
      await deleteUiPlugin(id, signal);
      await hydrateDiy(signal);
      toast(t("diy.pluginRemoved"), "neutral");
    });

  const handleExportBundle = () =>
    void runAction(async () => {
      const bundle = await exportDiyBundle(signal);
      setExportedBundle(bundle);
      toast(t("diy.bundleExported"), "success");
    });

  const parseImportJson = (): unknown | null => {
    try {
      return JSON.parse(importJson());
    } catch {
      toast(t("diy.invalidJson"), "danger");
      return null;
    }
  };

  const handleDryRunImport = () => {
    const parsed = parseImportJson();
    if (!parsed) return;
    void runAction(async () => {
      const res = await importDiyBundle(parsed, true, signal);
      setImportPreview(res);
      toast(t("diy.bundleValidated"), "success");
    });
  };

  const handleApplyImport = () => {
    const parsed = parseImportJson();
    if (!parsed) return;
    void runAction(async () => {
      const res = await importDiyBundle(parsed, false, signal);
      setImportPreview(res);
      await hydrateDiy(signal);
      toast(t("diy.bundleImported"), "success");
    });
  };

  const handleBundleFileUpload = (file: File | undefined) => {
    if (!file) return;
    void file.text().then((content) => {
      setImportJson(content);
      setImportPreview(undefined);
    });
  };

  const tabs: readonly { id: DiyTab; label: MessageKey }[] = [
    { id: "layout", label: "diy.tabLayout" },
    { id: "skins", label: "diy.tabSkins" },
    { id: "patch", label: "diy.tabPatch" },
    { id: "plugins", label: "diy.tabPlugins" },
    { id: "bundles", label: "diy.tabBundles" },
  ];

  const sortedWidgets = (): OverviewWidgetConfig[] =>
    [...draft().overview_widgets].sort((a, b) => a.order - b.order);

  const widgetLabel = (id: string): string => {
    if (id === "builtin.status") return t("overview.health");
    if (id === "builtin.cost") return t("overview.cost");
    if (id === "builtin.sessions") return t("overview.console");
    return id;
  };

  return (
    <div class="flex flex-col gap-6">
      <div class="-mt-3 flex flex-wrap items-center justify-between gap-3">
        <p class="text-[0.9375rem] text-secondary">{t("diy.description")}</p>
        <div class="flex flex-wrap items-center gap-2.5">
          <span class="inline-flex items-center gap-1.5 rounded-full bg-subtle px-2.5 py-1 text-[0.75rem] text-secondary">
            <span
              aria-hidden="true"
              class={`h-2 w-2 rounded-full ${
                diyEventStatus() === "connected" ? "bg-success" : "bg-warning"
              }`}
            />
            <span>
              {t("diy.liveSync")}: <bdi>{diyEventStatus()}</bdi>
            </span>
          </span>
          <Show when={diyGeneration() > 0}>
            <span class="rounded-full bg-subtle px-2.5 py-1 text-[0.75rem] text-secondary prx-tabular">
              {t("diy.generation")}: <bdi>{diyGeneration()}</bdi>
            </span>
          </Show>
          <Button variant="secondary" disabled={busy()} onClick={handleHotReload}>
            <Icon icon={RefreshCw} size={14} />
            <span>{t("diy.hotReload")}</span>
          </Button>
        </div>
      </div>

      <div role="tablist" aria-label={t("nav.diy")} class="prx-segmented self-start">
        <For each={tabs}>
          {(item) => (
            <button
              type="button"
              role="tab"
              aria-selected={tab() === item.id ? "true" : "false"}
              class="prx-segment"
              onClick={() => setTab(item.id)}
            >
              {t(item.label)}
            </button>
          )}
        </For>
      </div>

      <Show when={error()}>
        <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
          {describeError(error())}
        </p>
      </Show>

      {/* TAB 1: LAYOUT & BRAND */}
      <Show when={tab() === "layout"}>
        <div class="grid gap-5 lg:grid-cols-2">
          <Card>
            <CardTitle>{t("diy.brandTitle")}</CardTitle>
            <label class="grid gap-1.5">
              <span class="text-size-caption font-medium text-secondary">{t("diy.brandName")}</span>
              <input
                class="prx-input"
                value={draft().brand.title}
                onInput={(e) =>
                  updateDraft((prev) => ({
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
                value={draft().brand.subtitle}
                onInput={(e) =>
                  updateDraft((prev) => ({
                    ...prev,
                    brand: { ...prev.brand, subtitle: e.currentTarget.value },
                  }))
                }
              />
            </label>
            <label class="grid gap-1.5">
              <span class="text-size-caption font-medium text-secondary">
                {t("diy.welcomeHero")}
              </span>
              <textarea
                rows={3}
                class="prx-input"
                value={draft().brand.welcome_hero}
                placeholder={t("diy.welcomeHeroHint")}
                onInput={(e) =>
                  updateDraft((prev) => ({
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
                      aria-pressed={draft().density === d ? "true" : "false"}
                      onClick={() => updateDraft((prev) => ({ ...prev, density: d }), true)}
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
                value={draft().default_route}
                onChange={(e) =>
                  updateDraft((prev) => ({ ...prev, default_route: e.currentTarget.value }))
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
              <Button disabled={busy()} onClick={saveProfileDraft}>
                <Icon icon={Save} size={15} />
                <span>{t("diy.saveProfile")}</span>
              </Button>
              <Button variant="secondary" disabled={busy()} onClick={resetProfileDefaults}>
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
                      onChange={() => toggleWidgetEnabled(w.id)}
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
                      onChange={(e) => setWidgetSpan(w.id, Number(e.currentTarget.value) || 1)}
                    >
                      <option value="1">{t("diy.spanHalf")}</option>
                      <option value="2">{t("diy.spanFull")}</option>
                    </select>
                    <Button
                      variant="ghost"
                      ariaLabel={t("diy.moveUp")}
                      disabled={index() === 0}
                      onClick={() => moveWidget(index(), -1)}
                    >
                      <Icon icon={ArrowUp} size={14} />
                    </Button>
                    <Button
                      variant="ghost"
                      ariaLabel={t("diy.moveDown")}
                      disabled={index() === sortedWidgets().length - 1}
                      onClick={() => moveWidget(index(), 1)}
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
                const isHidden = () => draft().sidebar.hidden.includes(p.path);
                const isPinned = () => draft().sidebar.pinned.includes(p.path);
                return (
                  <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle px-3 py-2">
                    <span class="truncate text-[0.8125rem] font-medium text-primary">
                      {t(p.label)}
                    </span>
                    <div class="flex items-center gap-1">
                      <button
                        type="button"
                        onClick={() => toggleSidebarList("pinned", p.path)}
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
                        onClick={() => toggleSidebarList("hidden", p.path)}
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
      </Show>

      {/* TAB 2: SKIN STUDIO */}
      <Show when={tab() === "skins"}>
        <Card>
          <CardTitle>{t("diy.availableSkins")}</CardTitle>
          <div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
            <For each={diySkins()}>
              {(s) => {
                const isActive = () => skin() === s.id;
                const palette = () => skinPreviewPalette(s, mode());
                return (
                  <div
                    class={`flex flex-col gap-3 rounded-xl border p-3.5 transition-all ${
                      isActive()
                        ? "border-accent/60 bg-selected/40 ring-1 ring-accent/25"
                        : "border-line bg-bg/60 hover:border-input-border"
                    }`}
                  >
                    {/* Miniature UI Window Preview */}
                    <div
                      aria-hidden="true"
                      class="flex h-24 overflow-hidden rounded-lg border border-line/70"
                      style={{ background: palette()[0] }}
                    >
                      <div
                        class="flex w-1/4 flex-col gap-1.5 p-2"
                        style={{
                          background: palette()[1],
                          opacity: "0.9",
                        }}
                      >
                        <span class="h-2 w-8 rounded-full" style={{ background: palette()[2] }} />
                        <span
                          class="h-1.5 w-full rounded-full opacity-25"
                          style={{ background: palette()[3] }}
                        />
                        <span
                          class="h-1.5 w-3/4 rounded-full opacity-18"
                          style={{ background: palette()[3] }}
                        />
                      </div>
                      <div class="flex flex-1 flex-col justify-between p-2.5">
                        <div
                          class="flex flex-col gap-1.5 rounded-md p-2"
                          style={{ background: palette()[1] }}
                        >
                          <span
                            class="h-1.5 w-2/3 rounded-full opacity-80"
                            style={{ background: palette()[3] }}
                          />
                          <span
                            class="h-1.5 w-1/2 rounded-full opacity-35"
                            style={{ background: palette()[3] }}
                          />
                        </div>
                        <div class="flex items-center justify-between">
                          <div class="flex gap-1">
                            <span
                              class="h-2.5 w-2.5 rounded-full opacity-80"
                              style={{ background: palette()[2] }}
                            />
                            <span
                              class="h-2.5 w-2.5 rounded-full opacity-30"
                              style={{ background: palette()[3] }}
                            />
                          </div>
                          <span
                            class="h-4 w-11 rounded-full"
                            style={{ background: palette()[2] }}
                          />
                        </div>
                      </div>
                    </div>

                    <div class="flex items-start justify-between gap-2">
                      <div class="min-w-0">
                        <div class="truncate text-[0.9375rem] font-semibold text-primary">
                          {s.name}
                        </div>
                        <div class="truncate text-[0.72rem] text-secondary">
                          <bdi>{s.id}</bdi> · <bdi>v{s.version}</bdi>
                        </div>
                      </div>
                      <Badge tone={isActive() ? "success" : "neutral"}>
                        {t(isActive() ? "market.active" : s.builtin ? "diy.builtin" : "diy.custom")}
                      </Badge>
                    </div>

                    <div class="mt-auto flex flex-wrap items-center gap-2 pt-0.5">
                      <Button
                        variant={isActive() ? "ghost" : "secondary"}
                        disabled={busy() || isActive()}
                        class="flex-1"
                        onClick={() => handleApplySkin(s.id, s.name)}
                      >
                        {t(isActive() ? "market.active" : "diy.applySkin")}
                      </Button>
                      <Show when={!s.builtin}>
                        <Button
                          variant="danger"
                          disabled={busy()}
                          ariaLabel={t("diy.delete")}
                          onClick={() => handleDeleteSkin(s.id)}
                        >
                          <Icon icon={Trash2} size={14} />
                        </Button>
                      </Show>
                    </div>
                  </div>
                );
              }}
            </For>
          </div>
        </Card>

        <div class="grid gap-5 lg:grid-cols-2">
          <Card>
            <CardTitle>{t("diy.tokenEditor")}</CardTitle>
            <div class="grid gap-2.5">
              <For each={COLOR_TOKENS}>
                {(tok) => (
                  <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                    <div class="min-w-0">
                      <div class="text-[0.8125rem] font-medium text-primary">{t(tok.labelKey)}</div>
                      <code dir="ltr" class="text-[0.7rem] text-secondary">
                        {tok.key}
                      </code>
                    </div>
                    <div class="flex items-center gap-2">
                      <input
                        type="color"
                        aria-label={t(tok.labelKey)}
                        value={tokenValue(tok.key, tok.fallbackLight, tok.fallbackDark)}
                        onInput={(e) => setToken(tok.key, e.currentTarget.value)}
                        class="h-8 w-9 cursor-pointer rounded-lg border border-line bg-transparent p-0.5"
                      />
                      <input
                        dir="ltr"
                        class="prx-input w-28 font-mono text-[0.78rem]"
                        value={draft().custom_tokens[tok.key] ?? ""}
                        placeholder={tokenValue(tok.key, tok.fallbackLight, tok.fallbackDark)}
                        onInput={(e) => setToken(tok.key, e.currentTarget.value)}
                      />
                    </div>
                  </div>
                )}
              </For>
              <div class="grid gap-2.5 pt-2 sm:grid-cols-2">
                <For each={EXTRA_TOKENS}>
                  {(tok) => (
                    <label class="grid gap-1">
                      <span class="text-size-caption font-medium text-secondary">
                        {t(tok.labelKey)}{" "}
                        <code dir="ltr" class="opacity-75">
                          {tok.key}
                        </code>
                      </span>
                      <input
                        dir="ltr"
                        class="prx-input font-mono text-[0.78rem]"
                        placeholder={tok.placeholder}
                        value={draft().custom_tokens[tok.key] ?? ""}
                        onInput={(e) => setToken(tok.key, e.currentTarget.value)}
                      />
                    </label>
                  )}
                </For>
              </div>
            </div>
            <div class="flex flex-wrap gap-2 pt-2">
              <Button disabled={busy()} onClick={saveProfileDraft}>
                <Icon icon={Save} size={15} />
                <span>{t("diy.saveTokens")}</span>
              </Button>
              <Button variant="secondary" disabled={busy()} onClick={clearCustomTokens}>
                <Icon icon={RotateCcw} size={15} />
                <span>{t("diy.clearTokens")}</span>
              </Button>
            </div>
          </Card>

          <div class="flex flex-col gap-5">
            <Card>
              <CardTitle>{t("diy.wcagPreview")}</CardTitle>
              <div
                class="grid gap-3 rounded-xl border border-line p-4"
                style={{ background: previewBg(), color: previewText() }}
              >
                <div
                  class="grid gap-2.5 rounded-xl border border-line p-4 shadow-[var(--prx-shadow-sm)]"
                  style={{ background: previewCard(), color: previewText() }}
                >
                  <div class="font-semibold">{draft().brand.title || "PRX Console"}</div>
                  <p class="text-[0.8125rem] opacity-80" style={{ color: previewText() }}>
                    {t("diy.previewSample")}
                  </p>
                  <div class="flex flex-wrap items-center gap-2 pt-1">
                    <span
                      class="inline-flex items-center rounded-button px-3 py-1 text-[0.78rem] font-medium"
                      style={{ background: previewAccent(), color: "var(--prx-accent-ink)" }}
                    >
                      {t("diy.previewPrimary")}
                    </span>
                    <span class="rounded-full bg-subtle px-2.5 py-0.5 text-[0.72rem] text-secondary">
                      <bdi>{skin()}</bdi>
                    </span>
                  </div>
                </div>
              </div>

              <div class="grid gap-2 text-[0.8125rem]">
                <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                  <span class="text-secondary">{t("diy.contrastTextBg")}</span>
                  <Badge tone={(textBgContrast() ?? 0) >= 4.5 ? "success" : "warning"}>
                    <bdi class="prx-tabular">
                      {(() => {
                        const r = textBgContrast();
                        return r !== null ? `${r.toFixed(2)}:1` : "—";
                      })()} · {wcagGrade(textBgContrast())}
                    </bdi>
                  </Badge>
                </div>
                <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                  <span class="text-secondary">{t("diy.contrastTextCard")}</span>
                  <Badge tone={(textCardContrast() ?? 0) >= 4.5 ? "success" : "warning"}>
                    <bdi class="prx-tabular">
                      {(() => {
                        const r = textCardContrast();
                        return r !== null ? `${r.toFixed(2)}:1` : "—";
                      })()} · {wcagGrade(textCardContrast())}
                    </bdi>
                  </Badge>
                </div>
                <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                  <span class="text-secondary">{t("diy.contrastAccentCard")}</span>
                  <Badge tone={(accentCardContrast() ?? 0) >= 3 ? "success" : "warning"}>
                    <bdi class="prx-tabular">
                      {(() => {
                        const r = accentCardContrast();
                        return r !== null ? `${r.toFixed(2)}:1` : "—";
                      })()} · {wcagGrade(accentCardContrast())}
                    </bdi>
                  </Badge>
                </div>
              </div>
            </Card>

            <Card>
              <CardTitle>{t("diy.publishSkinTitle")}</CardTitle>
              <form class="grid gap-2.5" onSubmit={handleInstallCustomSkin}>
                <div class="grid gap-2 sm:grid-cols-2">
                  <input
                    class="prx-input"
                    dir="ltr"
                    placeholder={t("diy.skinPackId")}
                    pattern="[a-z0-9_-]{1,64}"
                    value={packId()}
                    onInput={(e) => setPackId(e.currentTarget.value)}
                    required
                  />
                  <input
                    class="prx-input"
                    placeholder={t("diy.skinPackName")}
                    value={packName()}
                    onInput={(e) => setPackName(e.currentTarget.value)}
                    required
                  />
                </div>
                <div class="grid gap-2 sm:grid-cols-3">
                  <input
                    class="prx-input"
                    placeholder={t("diy.skinPackAuthor")}
                    value={packAuthor()}
                    onInput={(e) => setPackAuthor(e.currentTarget.value)}
                  />
                  <select
                    aria-label={t("diy.skinPackMode")}
                    value={packMode()}
                    onChange={(e) =>
                      setPackMode(e.currentTarget.value as "light" | "dark" | "both")
                    }
                  >
                    <option value="both">both</option>
                    <option value="dark">dark</option>
                    <option value="light">light</option>
                  </select>
                  <select
                    aria-label={t("diy.skinPackExtends")}
                    value={packExtends()}
                    onChange={(e) => setPackExtends(e.currentTarget.value)}
                  >
                    <For each={BUILTIN_SKINS}>{(b) => <option value={b.id}>{b.id}</option>}</For>
                  </select>
                </div>
                <div class="flex flex-wrap gap-2 pt-1">
                  <Button type="submit" disabled={busy()}>
                    <Icon icon={Save} size={15} />
                    <span>{t("diy.saveInstallSkin")}</span>
                  </Button>
                  <Button variant="secondary" onClick={handleExportSkinJson}>
                    <Icon icon={Download} size={15} />
                    <span>{t("diy.exportSkinJson")}</span>
                  </Button>
                </div>
              </form>
            </Card>
          </div>
        </div>
      </Show>

      {/* TAB 3: DECLARATIVE PATCH (console.patch.toml) */}
      <Show when={tab() === "patch"}>
        <Card>
          <div class="flex flex-wrap items-center justify-between gap-2">
            <CardTitle>
              <bdi>console.patch.toml</bdi>
            </CardTitle>
            <div class="flex flex-wrap items-center gap-2">
              <Badge tone={patchMeta()?.valid === false ? "danger" : "success"}>
                {t(patchMeta()?.valid === false ? "diy.patchInvalid" : "diy.patchValid")}
              </Badge>
              <Show when={patchMeta()?.has_backup}>
                <Badge>{t("diy.backupAvailable")}</Badge>
              </Show>
            </div>
          </div>
          <p class="text-size-caption text-secondary">{t("diy.patchDescription")}</p>
          <textarea
            dir="ltr"
            rows={14}
            spellcheck={false}
            class="prx-input w-full font-mono text-[0.8125rem] leading-relaxed"
            value={patchToml()}
            onInput={(e) => setPatchToml(e.currentTarget.value)}
          />
          <div class="flex flex-wrap gap-2">
            <Button disabled={busy()} onClick={handleSavePatch}>
              <Icon icon={Save} size={15} />
              <span>{t("diy.validateSavePatch")}</span>
            </Button>
            <Button
              variant="secondary"
              disabled={busy() || !patchMeta()?.has_backup}
              onClick={handleRevertPatch}
            >
              <Icon icon={RotateCcw} size={15} />
              <span>{t("diy.revertBackup")}</span>
            </Button>
            <Button variant="secondary" disabled={busy()} onClick={handleHotReload}>
              <Icon icon={RefreshCw} size={15} />
              <span>{t("diy.hotReload")}</span>
            </Button>
          </div>
          <Show when={patchMeta()?.parsed && Object.keys(patchMeta()?.parsed ?? {}).length > 0}>
            <div class="grid gap-1.5">
              <span class="text-size-caption font-medium text-secondary">
                {t("diy.parsedPreview")}
              </span>
              <pre
                dir="ltr"
                class="max-h-60 overflow-auto rounded-xl bg-subtle p-3.5 text-size-caption"
              >
                {JSON.stringify(patchMeta()?.parsed ?? {}, null, 2)}
              </pre>
            </div>
          </Show>
        </Card>
      </Show>

      {/* TAB 4: UI PLUGINS & SLOTS */}
      <Show when={tab() === "plugins"}>
        <Card>
          <div class="flex flex-wrap items-center justify-between gap-2">
            <CardTitle>{t("diy.slotsOverview")}</CardTitle>
            <a href="/market" class="prx-button prx-button-secondary">
              <span>{t("nav.market")}</span>
              <Icon icon={ExternalLink} size={14} />
            </a>
          </div>
          <div class="flex flex-wrap gap-2">
            <For each={PLUGIN_SLOTS}>
              {(slot) => (
                <Badge tone={pluginsForSlot(slot).length > 0 ? "success" : "neutral"}>
                  <bdi>{slot}</bdi>: {pluginsForSlot(slot).length}
                </Badge>
              )}
            </For>
          </div>
        </Card>

        <div class="grid gap-5 lg:grid-cols-2">
          <For each={diyUiPlugins()} fallback={<EmptyState text={t("diy.noPlugins")} />}>
            {(plugin) => (
              <Card>
                <div class="flex flex-wrap items-start justify-between gap-2">
                  <div>
                    <h2 class="text-size-section font-semibold">{plugin.name}</h2>
                    <p class="text-size-caption text-secondary">
                      <bdi>{plugin.id}</bdi> · <bdi>v{plugin.version}</bdi> ·{" "}
                      <bdi>{plugin.author}</bdi>
                    </p>
                  </div>
                  <div class="flex items-center gap-1.5">
                    <Badge>
                      <bdi>{plugin.tier}</bdi>
                    </Badge>
                    <Badge tone={plugin.enabled ? "success" : "warning"}>
                      {t(plugin.enabled ? "diy.enabled" : "diy.disabled")}
                    </Badge>
                  </div>
                </div>
                <p dir="auto" class="text-[0.875rem] leading-relaxed text-primary/90">
                  {plugin.description}
                </p>
                <div class="flex flex-wrap items-center gap-1.5 text-size-caption">
                  <span class="text-secondary">{t("market.slots")}:</span>
                  <For each={plugin.slots}>
                    {(slot) => (
                      <span class="rounded-md bg-subtle px-2 py-0.5 font-mono text-[0.7rem] text-secondary">
                        <bdi>{slot}</bdi>
                      </span>
                    )}
                  </For>
                </div>
                <div class="flex flex-wrap items-center gap-1.5 text-size-caption">
                  <span class="text-secondary">{t("market.permissions")}:</span>
                  <For each={plugin.permissions}>
                    {(perm) => (
                      <span class="rounded-md bg-subtle px-2 py-0.5 font-mono text-[0.7rem] text-secondary">
                        <bdi>{perm}</bdi>
                      </span>
                    )}
                  </For>
                </div>
                <div class="flex flex-wrap items-center gap-2 border-t border-line pt-3">
                  <Button
                    variant="secondary"
                    disabled={busy()}
                    onClick={() => handleTogglePlugin(plugin.id, !plugin.enabled)}
                  >
                    {t(plugin.enabled ? "market.disable" : "market.enable")}
                  </Button>
                  <Show when={plugin.enabled}>
                    <a
                      href={`/plugin/${encodeURIComponent(plugin.id)}`}
                      class="prx-button prx-button-secondary"
                    >
                      <span>{t("plugin.openFull")}</span>
                      <Icon icon={ExternalLink} size={14} />
                    </a>
                  </Show>
                  <Button
                    variant="danger"
                    disabled={busy()}
                    onClick={() => handleDeletePlugin(plugin.id)}
                  >
                    <Icon icon={Trash2} size={14} />
                    <span>{t("market.uninstall")}</span>
                  </Button>
                </div>
              </Card>
            )}
          </For>
        </div>
      </Show>

      {/* TAB 5: PORTABLE BUNDLES (.prxbundle) */}
      <Show when={tab() === "bundles"}>
        <div class="grid gap-5 lg:grid-cols-2">
          <Card>
            <div class="flex flex-wrap items-center justify-between gap-2">
              <CardTitle>{t("diy.bundleExportTitle")}</CardTitle>
              <Badge tone="success">{t("diy.credentialFree")}</Badge>
            </div>
            <p class="text-size-caption text-secondary">{t("diy.bundleExportDesc")}</p>
            <div class="flex flex-wrap gap-2">
              <Button disabled={busy()} onClick={handleExportBundle}>
                <Icon icon={Download} size={15} />
                <span>{t("diy.generateBundle")}</span>
              </Button>
              <Show when={exportedBundle()}>
                {(bundle) => (
                  <>
                    <Button
                      variant="secondary"
                      onClick={() => downloadJsonFile("console.prxbundle.json", bundle())}
                    >
                      <Icon icon={Download} size={15} />
                      <span>{t("diy.downloadJson")}</span>
                    </Button>
                    <Button
                      variant="ghost"
                      onClick={() =>
                        void navigator.clipboard
                          .writeText(JSON.stringify(bundle(), null, 2))
                          .then(() => toast(t("diy.copiedBundle"), "neutral"))
                          .catch(() => {})
                      }
                    >
                      <Icon icon={Copy} size={15} />
                      <span>{t("diy.copyJson")}</span>
                    </Button>
                  </>
                )}
              </Show>
            </div>
            <Show when={exportedBundle()}>
              {(bundle) => (
                <pre
                  dir="ltr"
                  class="max-h-72 overflow-auto rounded-xl bg-subtle p-3.5 text-size-caption"
                >
                  {JSON.stringify(bundle(), null, 2)}
                </pre>
              )}
            </Show>
          </Card>

          <Card>
            <CardTitle>{t("diy.bundleImportTitle")}</CardTitle>
            <p class="text-size-caption text-secondary">{t("diy.bundleImportDesc")}</p>
            <label class="inline-flex cursor-pointer items-center gap-2 text-size-caption text-secondary hover:text-primary">
              <Icon icon={Upload} size={15} />
              <span>{t("diy.uploadBundleFile")}</span>
              <input
                type="file"
                accept=".json,.prxbundle.json,application/json"
                class="text-size-caption"
                onChange={(e) => handleBundleFileUpload(e.currentTarget.files?.[0])}
              />
            </label>
            <textarea
              dir="ltr"
              rows={10}
              spellcheck={false}
              class="prx-input w-full font-mono text-size-caption"
              placeholder='{"schema":"prx.console.bundle.v1", ...}'
              value={importJson()}
              onInput={(e) => {
                setImportJson(e.currentTarget.value);
                setImportPreview(undefined);
              }}
            />
            <div class="flex flex-wrap gap-2">
              <Button
                variant="secondary"
                disabled={busy() || !importJson().trim()}
                onClick={handleDryRunImport}
              >
                {t("diy.dryRunPreview")}
              </Button>
              <Button disabled={busy() || !importJson().trim()} onClick={handleApplyImport}>
                {t("diy.applyImport")}
              </Button>
            </div>
            <Show when={importPreview()}>
              {(preview) => (
                <div class="grid gap-2 rounded-xl bg-subtle p-3.5 text-size-caption">
                  <div class="font-semibold text-primary">
                    {t(preview().valid ? "diy.bundleValid" : "diy.bundleInvalid")}
                  </div>
                  <div class="flex flex-wrap gap-2">
                    <Badge>{t("diy.summarySkins", { count: preview().summary.skins })}</Badge>
                    <Badge>{t("diy.summaryPlugins", { count: preview().summary.plugins })}</Badge>
                    <Badge>{t("diy.summaryPrompts", { count: preview().summary.prompts })}</Badge>
                    <Badge>
                      {t(
                        preview().summary.has_patch ? "diy.summaryHasPatch" : "diy.summaryNoPatch",
                      )}
                    </Badge>
                  </div>
                </div>
              )}
            </Show>
          </Card>
        </div>
      </Show>
    </div>
  );
}
