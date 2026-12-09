import { Copy, Download, ExternalLink, RefreshCw, RotateCcw, Save, Trash2, Upload } from "lucide";
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card, CardTitle } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { EmptyState } from "../components/ui/state";
import { toast } from "../components/ui/toast";
import { buildTokensCss, downloadJsonFile } from "../diy/contrast";
import { DiyLayoutTab } from "../diy/DiyLayoutTab";
import { BUILTIN_MODE_SWATCHES, DiySkinsTab } from "../diy/DiySkinsTab";
import {
  DEFAULT_DIY_PROFILE,
  diyEventStatus,
  diyGeneration,
  diyProfile,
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
  PLUGIN_SLOTS,
  revertDiyPatch,
  saveDiyPatch,
  saveDiyProfile,
  toggleUiPlugin,
} from "../lib/diy-api";

type DiyTab = "layout" | "skins" | "patch" | "plugins" | "bundles";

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
        <DiyLayoutTab
          draft={draft()}
          busy={busy()}
          onUpdateDraft={updateDraft}
          onSaveProfile={saveProfileDraft}
          onResetDefaults={resetProfileDefaults}
          onMoveWidget={moveWidget}
          onToggleWidgetEnabled={toggleWidgetEnabled}
          onSetWidgetSpan={setWidgetSpan}
          onToggleSidebarList={toggleSidebarList}
        />
      </Show>

      {/* TAB 2: SKIN STUDIO */}
      <Show when={tab() === "skins"}>
        <DiySkinsTab
          draft={draft()}
          busy={busy()}
          tokenValue={tokenValue}
          onSetToken={setToken}
          onClearCustomTokens={clearCustomTokens}
          onSaveProfile={saveProfileDraft}
          onApplySkin={handleApplySkin}
          onDeleteSkin={handleDeleteSkin}
          packId={packId()}
          onPackIdChange={setPackId}
          packName={packName()}
          onPackNameChange={setPackName}
          packAuthor={packAuthor()}
          onPackAuthorChange={setPackAuthor}
          packMode={packMode()}
          onPackModeChange={setPackMode}
          packExtends={packExtends()}
          onPackExtendsChange={setPackExtends}
          onInstallCustomSkin={handleInstallCustomSkin}
          onExportSkinJson={handleExportSkinJson}
        />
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
