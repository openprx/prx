import { useNavigate } from "@solidjs/router";
import {
  AlertTriangle,
  ArrowUpRight,
  ChevronDown,
  FileCode2,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  SlidersHorizontal,
  Sparkles,
  Wrench,
  X,
} from "lucide";
import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { ConfigFormField, type DynamicCatalogOptions } from "../components/config/ConfigFormField";
import { RawConfigEditor } from "../components/config/RawConfigEditor";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { Input } from "../components/ui/input";
import { Modal } from "../components/ui/modal";
import { EmptyState, LoadingState } from "../components/ui/state";
import { toast } from "../components/ui/toast";
import { locale, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { ApiError, get, getWithHeaders, post } from "../lib/api";
import {
  type CategoryId,
  COMMON_GROUPS,
  CONFIG_CATEGORIES,
  pickText,
  QUICK_SHORTCUTS,
  SECTION_META,
} from "../lib/configMetadata";
import {
  buildAllSectionDescriptors,
  type ConfigSearchHit,
  cloneJson,
  collectDirtyPaths,
  computeConfigPatch,
  countPatchLeaves,
  type FieldDescriptor,
  findFieldDescriptor,
  getValueAtPath,
  humanizeKey,
  type JsonSchema,
  searchConfigFields,
  sectionFieldStats,
  setValueAtPath,
} from "../lib/configSchema";

type ViewMode = "simple" | "advanced" | "raw";

type ConfigSaveResponse = {
  status?: string;
  restart_required?: boolean;
  applied?: boolean;
  rebuilt?: boolean;
  active_source_revision?: string;
  desired_source_revision?: string;
  warning?: string | null;
};

type RiskPromptState = {
  reasons: string[];
  revision: string;
};

type CatalogResponse = {
  tools?: { name: string; read_only: boolean }[];
};

type ProvidersResponse = {
  providers?: { provider: string; default?: boolean }[];
};

export function Config() {
  const navigate = useNavigate();
  const controller = new AbortController();
  let highlightTimer: ReturnType<typeof setTimeout> | undefined;

  onCleanup(() => {
    controller.abort();
    if (highlightTimer) clearTimeout(highlightTimer);
  });

  const [mode, setMode] = createSignal<ViewMode>("simple");
  const [loading, setLoading] = createSignal(true);
  const [saving, setSaving] = createSignal(false);
  const [reloading, setReloading] = createSignal(false);
  const [loadError, setLoadError] = createSignal<unknown>();
  const [saveError, setSaveError] = createSignal<unknown>();
  const [conflictStale, setConflictStale] = createSignal(false);
  const [restartRequired, setRestartRequired] = createSignal(false);
  const [saveWarning, setSaveWarning] = createSignal("");
  const [riskPrompt, setRiskPrompt] = createSignal<RiskPromptState | null>(null);

  const [schema, setSchema] = createSignal<JsonSchema>({});
  const [original, setOriginal] = createSignal<Record<string, unknown>>({});
  const [draft, setDraft] = createSignal<Record<string, unknown>>({});
  const [revision, setRevision] = createSignal("");
  const [dynamic, setDynamic] = createSignal<DynamicCatalogOptions>({ tools: [], providers: [] });

  const [activeCommonId, setActiveCommonId] = createSignal(COMMON_GROUPS[0]?.id ?? "basics");
  const [activeSectionKey, setActiveSectionKey] = createSignal("default_provider");
  const [openCategories, setOpenCategories] = createSignal<Record<CategoryId, boolean>>({
    core: true,
    agent: true,
    network: false,
    memory: false,
    security: false,
    reliability: false,
    tools: false,
    protocols: false,
  });

  const [searchQuery, setSearchQuery] = createSignal("");
  const [searchFocused, setSearchFocused] = createSignal(false);
  const [highlightedPath, setHighlightedPath] = createSignal<string | undefined>();

  const lang = () => locale();

  const sectionDescriptors = createMemo<Record<string, FieldDescriptor>>(() =>
    buildAllSectionDescriptors(schema()),
  );

  const patch = createMemo<Record<string, unknown>>(() =>
    computeConfigPatch(original(), draft(), sectionDescriptors()),
  );

  const dirtyCount = createMemo(() => countPatchLeaves(patch()));
  const dirtyPaths = createMemo(() => collectDirtyPaths(patch()));
  const dirtySections = createMemo(() => new Set(Object.keys(patch())));

  const commonGroupDirty = (groupId: string) => {
    const group = COMMON_GROUPS.find((g) => g.id === groupId);
    if (!group) return false;
    const paths = dirtyPaths();
    return group.fields.some((f) => paths.has(f));
  };

  const categoryDirty = (catId: CategoryId) => {
    const cat = CONFIG_CATEGORIES.find((c) => c.id === catId);
    if (!cat) return false;
    const dirty = dirtySections();
    return cat.sections.some((sec) => dirty.has(sec));
  };

  const loadConfigSnapshot = async () => {
    const res = await getWithHeaders<Record<string, unknown>>("/api/config", controller.signal);
    const data = res.data ?? {};
    setOriginal(cloneJson(data));
    setDraft(cloneJson(data));
    setRevision(res.headers.get("ETag") ?? "");
    setConflictStale(false);
    setSaveError(undefined);
  };

  const loadAll = async () => {
    setLoading(true);
    setLoadError(undefined);
    try {
      const [schemaRes, configRes, catalogRes, providersRes] = await Promise.all([
        get<JsonSchema>("/api/config/schema", controller.signal),
        getWithHeaders<Record<string, unknown>>("/api/config", controller.signal),
        get<CatalogResponse>("/api/agents/catalog", controller.signal).catch(() => null),
        get<ProvidersResponse>("/api/providers", controller.signal).catch(() => null),
      ]);
      if (controller.signal.aborted) return;
      setSchema(schemaRes ?? {});
      const data = configRes.data ?? {};
      setOriginal(cloneJson(data));
      setDraft(cloneJson(data));
      setRevision(configRes.headers.get("ETag") ?? "");
      setConflictStale(false);
      setDynamic({
        tools: catalogRes?.tools ?? [],
        providers: (providersRes?.providers ?? []).map((p) => ({
          id: p.provider,
          isDefault: p.default,
        })),
      });
    } catch (cause) {
      if (!controller.signal.aborted) setLoadError(cause);
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  };

  void loadAll();

  const handleFieldChange = (path: string, nextValue: unknown) => {
    setDraft((prev) => setValueAtPath(prev, path, nextValue));
    setSaveError(undefined);
    setConflictStale(false);
  };

  const handleReset = () => {
    setDraft(cloneJson(original()));
    setSaveError(undefined);
    setConflictStale(false);
    toast(t("config.resetDone"), "neutral");
  };

  const submitPatch = async (confirmHighRisk = false, overrideRevision?: string) => {
    const body = patch();
    if (saving() || Object.keys(body).length === 0) return;
    setSaving(true);
    setSaveError(undefined);
    setConflictStale(false);
    setSaveWarning("");
    try {
      const rev = (overrideRevision ?? revision()).trim();
      const target = confirmHighRisk
        ? ("/api/config?confirm_high_risk=true" as const)
        : ("/api/config" as const);
      const res = await post<ConfigSaveResponse>(
        target,
        body,
        controller.signal,
        rev ? { "If-Match": rev } : undefined,
      );
      setRiskPrompt(null);
      if (res.restart_required) setRestartRequired(true);
      if (res.warning) setSaveWarning(res.warning);
      toast(t("config.savedSuccess"), "success");
      await loadConfigSnapshot();
    } catch (cause) {
      if (controller.signal.aborted) return;
      if (cause instanceof ApiError && cause.status === 428) {
        const rawReasons = cause.details?.risk_reasons;
        const reasons = Array.isArray(rawReasons)
          ? rawReasons.map((r) => String(r))
          : cause.reason
            ? [cause.reason]
            : [t("config.highRiskFallback")];
        const nextRev =
          typeof cause.details?.revision === "string" ? cause.details.revision : revision();
        setRiskPrompt({ reasons, revision: nextRev });
        return;
      }
      if (cause instanceof ApiError && cause.status === 409) {
        setConflictStale(true);
        toast(t("config.stale"), "danger");
        return;
      }
      setSaveError(cause);
      toast(describeError(cause), "danger");
    } finally {
      if (!controller.signal.aborted) setSaving(false);
    }
  };

  const handleRuntimeReload = async () => {
    if (reloading()) return;
    setReloading(true);
    try {
      await post("/api/config/reload", {}, controller.signal);
      toast(t("config.reloadedSuccess"), "success");
      await loadConfigSnapshot();
    } catch (cause) {
      if (!controller.signal.aborted) toast(describeError(cause), "danger");
    } finally {
      if (!controller.signal.aborted) setReloading(false);
    }
  };

  const searchHits = createMemo<ConfigSearchHit[]>(() =>
    searchConfigFields(sectionDescriptors(), lang(), searchQuery()),
  );

  const jumpToSearchHit = (hit: ConfigSearchHit) => {
    setSearchQuery("");
    setSearchFocused(false);
    if (mode() === "simple" && hit.commonGroupId) {
      setActiveCommonId(hit.commonGroupId);
    } else {
      setMode("advanced");
      const cat = hit.categoryId as CategoryId;
      setOpenCategories((prev) => ({ ...prev, [cat]: true }));
      setActiveSectionKey(hit.sectionKey);
    }
    setHighlightedPath(hit.path);
    if (highlightTimer) clearTimeout(highlightTimer);
    highlightTimer = setTimeout(() => setHighlightedPath(undefined), 2800);
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        const el = document.querySelector(`[data-field-path="${CSS.escape(hit.path)}"]`);
        el?.scrollIntoView({ behavior: "smooth", block: "center" });
      });
    });
  };

  const activeCommonGroup = createMemo(
    () => COMMON_GROUPS.find((g) => g.id === activeCommonId()) ?? COMMON_GROUPS[0],
  );

  const activeSectionDescriptor = createMemo<FieldDescriptor | undefined>(
    () => sectionDescriptors()[activeSectionKey()],
  );
  const activeSectionMeta = createMemo(() => SECTION_META[activeSectionKey()]);
  const activeSectionStats = createMemo(() => sectionFieldStats(activeSectionDescriptor()));

  const sectionDisplayTitle = (key: string) => {
    const meta = SECTION_META[key];
    return meta ? pickText(meta.title, lang()) : humanizeKey(key);
  };

  const activeSectionDescription = () => {
    const metaDesc = activeSectionMeta()?.description;
    if (metaDesc) return pickText(metaDesc, lang());
    return activeSectionDescriptor()?.schemaDescription ?? "";
  };

  const activeSectionEmptyNote = () => {
    const note = activeSectionMeta()?.emptyNote;
    return note ? pickText(note, lang()) : t("config.emptySectionNote");
  };

  const dedicatedButtonLabel = (pageKey?: (typeof SECTION_META)[string]["dedicatedPageKey"]) =>
    pageKey ? t("config.openDedicatedNamed", { page: t(pageKey) }) : t("config.openDedicated");

  const toggleCategory = (catId: CategoryId) => {
    setOpenCategories((prev) => ({ ...prev, [catId]: !prev[catId] }));
  };

  return (
    <div class="flex flex-col gap-5 pb-20">
      {/* Top Intro & 3-Mode Switcher */}
      <div class="flex flex-col gap-3.5">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <p class="max-w-2xl text-[0.9rem] text-secondary">{t("config.subtitle")}</p>
          <div class="flex flex-wrap items-center gap-2">
            <div class="prx-segmented" role="tablist" aria-label={t("config.modeSwitcher")}>
              <button
                type="button"
                role="tab"
                aria-selected={mode() === "simple" ? "true" : "false"}
                onClick={() => setMode("simple")}
                class="prx-segment"
              >
                <Icon icon={Sparkles} size={14} />
                <span>{t("config.modeSimple")}</span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={mode() === "advanced" ? "true" : "false"}
                onClick={() => setMode("advanced")}
                class="prx-segment"
              >
                <Icon icon={SlidersHorizontal} size={14} />
                <span>{t("config.modeAdvanced")}</span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={mode() === "raw" ? "true" : "false"}
                onClick={() => setMode("raw")}
                class="prx-segment"
              >
                <Icon icon={FileCode2} size={14} />
                <span>{t("config.modeRaw")}</span>
              </button>
            </div>

            <Show when={mode() !== "raw"}>
              <Button
                variant="secondary"
                disabled={loading() || saving()}
                onClick={() => void loadAll()}
              >
                <Icon icon={RefreshCw} size={14} />
                <span>{t("config.refresh")}</span>
              </Button>
            </Show>
          </div>
        </div>

        {/* Global Search Bar (for Simple & Advanced Form Modes) */}
        <Show when={mode() !== "raw"}>
          <div class="relative">
            <Icon
              icon={Search}
              size={15}
              class="pointer-events-none absolute start-3.5 top-1/2 -translate-y-1/2 text-secondary/75"
            />
            <Input
              aria-label={t("config.searchPlaceholder")}
              placeholder={t("config.searchPlaceholder")}
              value={searchQuery()}
              onFocus={() => setSearchFocused(true)}
              onBlur={() => setTimeout(() => setSearchFocused(false), 180)}
              onInput={(e) => setSearchQuery(e.currentTarget.value)}
              class="w-full pe-9 ps-10"
            />
            <Show when={searchQuery().trim().length > 0}>
              <button
                type="button"
                aria-label={t("config.clearSearch")}
                onClick={() => setSearchQuery("")}
                class="absolute end-2.5 top-1/2 -translate-y-1/2 rounded-md p-1 text-secondary hover:bg-subtle hover:text-primary"
              >
                <Icon icon={X} size={14} />
              </button>
            </Show>

            <Show when={searchFocused() && searchQuery().trim().length > 0}>
              <div class="absolute inset-x-0 top-full z-30 mt-1.5 max-h-96 overflow-y-auto rounded-xl border border-line bg-card p-1.5 shadow-lg">
                <Show
                  when={searchHits().length > 0}
                  fallback={
                    <p class="px-3 py-4 text-center text-[0.84rem] text-secondary">
                      {t("config.searchEmpty")}
                    </p>
                  }
                >
                  <div class="flex flex-col gap-0.5">
                    <For each={searchHits()}>
                      {(hit) => (
                        <button
                          type="button"
                          onMouseDown={(e) => e.preventDefault()}
                          onClick={() => jumpToSearchHit(hit)}
                          class="flex flex-col gap-0.5 rounded-lg px-3 py-2 text-start transition-colors hover:bg-subtle/75"
                        >
                          <div class="flex flex-wrap items-center gap-2">
                            <span class="text-[0.86rem] font-semibold text-primary">
                              {hit.label}
                            </span>
                            <code class="rounded bg-subtle px-1.5 py-0.5 text-[0.7rem] text-secondary">
                              {hit.path}
                            </code>
                            <Badge>{sectionDisplayTitle(hit.sectionKey)}</Badge>
                          </div>
                          <Show when={hit.description}>
                            <p class="line-clamp-1 text-[0.76rem] text-secondary">
                              {hit.description}
                            </p>
                          </Show>
                        </button>
                      )}
                    </For>
                  </div>
                </Show>
              </div>
            </Show>
          </div>
        </Show>
      </div>

      {/* Banners: Restart Required, Stale 409 Conflict, Warning, Save Error */}
      <Show when={restartRequired()}>
        <div
          role="status"
          class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warning/35 bg-warning/10 px-4 py-3 text-[0.86rem] text-warning"
        >
          <div class="flex items-start gap-2.5">
            <Icon icon={AlertTriangle} size={16} class="mt-0.5 shrink-0" />
            <span>{t("config.restartBanner")}</span>
          </div>
          <Button
            variant="secondary"
            disabled={reloading()}
            onClick={() => void handleRuntimeReload()}
          >
            <Icon icon={RefreshCw} size={14} />
            <span>{t("config.reload")}</span>
          </Button>
        </div>
      </Show>

      <Show when={saveWarning()}>
        <div
          role="status"
          class="flex items-start gap-2.5 rounded-xl border border-warning/30 bg-warning/10 px-4 py-3 text-[0.84rem] text-warning"
        >
          <Icon icon={AlertTriangle} size={15} class="mt-0.5 shrink-0" />
          <span>{saveWarning()}</span>
        </div>
      </Show>

      <Show when={conflictStale()}>
        <div
          role="alert"
          class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger/30 bg-danger/10 px-4 py-3 text-[0.86rem] text-danger"
        >
          <span>{t("config.conflictBanner")}</span>
          <Button variant="secondary" onClick={() => void loadConfigSnapshot()}>
            <Icon icon={RefreshCw} size={14} />
            <span>{t("config.reloadLatest")}</span>
          </Button>
        </div>
      </Show>

      <Show when={saveError()}>
        <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
          {describeError(saveError())}
        </p>
      </Show>

      {/* RAW TOML & SECRETS MODE */}
      <Show when={mode() === "raw"}>
        <RawConfigEditor onConfigMutated={() => void loadAll()} />
      </Show>

      {/* FORM MODES (SIMPLE & ADVANCED) */}
      <Show when={mode() !== "raw"}>
        <Show when={loadError()}>
          <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
            {describeError(loadError())}
          </p>
        </Show>

        <Show when={loading()}>
          <LoadingState />
        </Show>

        <Show when={!loading() && !loadError()}>
          {/* === SIMPLE / COMMON MODE (DEFAULT) === */}
          <Show when={mode() === "simple"}>
            {/* Friendly Quick Shortcuts Row */}
            <div class="grid gap-2.5 sm:grid-cols-3">
              <For each={QUICK_SHORTCUTS}>
                {(shortcut) => (
                  <button
                    type="button"
                    onClick={() => navigate(shortcut.route)}
                    class="flex items-center justify-between gap-3 rounded-xl border border-line bg-card px-4 py-3 text-start transition-colors hover:border-accent/50 hover:bg-subtle/40"
                  >
                    <div class="min-w-0">
                      <p class="text-[0.76rem] text-secondary">
                        {pickText(shortcut.prompt, lang())}
                      </p>
                      <p class="mt-0.5 text-[0.88rem] font-semibold text-primary">
                        {pickText(shortcut.action, lang())}
                      </p>
                    </div>
                    <Icon icon={ArrowUpRight} size={16} class="shrink-0 text-accent" />
                  </button>
                )}
              </For>
            </div>

            <div class="flex flex-col gap-5 lg:flex-row lg:items-start">
              {/* Left 7-Group Common Navigator */}
              <aside class="flex w-full shrink-0 flex-col gap-1.5 lg:sticky lg:top-4 lg:w-64">
                <Card class="gap-1 p-2">
                  <For each={COMMON_GROUPS}>
                    {(group) => {
                      const active = () => activeCommonId() === group.id;
                      const dirty = () => commonGroupDirty(group.id);
                      return (
                        <button
                          type="button"
                          onClick={() => setActiveCommonId(group.id)}
                          class={`flex items-center justify-between gap-2 rounded-lg px-3 py-2.5 text-start text-[0.86rem] transition-colors ${
                            active()
                              ? "bg-selected font-semibold text-primary"
                              : "text-secondary hover:bg-subtle/70 hover:text-primary"
                          }`}
                        >
                          <span class="truncate">{pickText(group.title, lang())}</span>
                          <div class="flex shrink-0 items-center gap-1.5">
                            <Show when={dirty()}>
                              <span
                                class="inline-block h-2 w-2 rounded-full bg-warning"
                                title={t("config.unsavedDot")}
                              />
                            </Show>
                            <span class="rounded-full bg-subtle px-1.5 py-0.5 text-[0.68rem] text-secondary prx-tabular">
                              {group.fields.length}
                            </span>
                          </div>
                        </button>
                      );
                    }}
                  </For>
                </Card>

                <button
                  type="button"
                  onClick={() => setMode("advanced")}
                  class="flex items-center justify-between gap-2 rounded-xl border border-dashed border-line px-3.5 py-2.5 text-start text-[0.8rem] text-secondary transition-colors hover:border-accent/50 hover:text-primary"
                >
                  <span class="flex items-center gap-2">
                    <Icon icon={Wrench} size={14} class="shrink-0 text-accent" />
                    <span>{t("config.switchToAdvancedHint")}</span>
                  </span>
                  <Icon icon={ArrowUpRight} size={14} class="shrink-0" />
                </button>
              </aside>

              {/* Right Active Common Group Form */}
              <Show when={activeCommonGroup()}>
                {(group) => (
                  <section class="flex min-w-0 flex-1 flex-col gap-4">
                    <Card class="gap-3">
                      <div class="flex flex-wrap items-start justify-between gap-3">
                        <div class="min-w-0 flex-1">
                          <h2 class="text-[1.08rem] font-semibold text-primary">
                            {pickText(group().title, lang())}
                          </h2>
                          <p class="mt-1 text-[0.86rem] leading-relaxed text-secondary">
                            {pickText(group().description, lang())}
                          </p>
                        </div>
                        <Show when={group().dedicatedRoute}>
                          {(route) => (
                            <Button variant="secondary" onClick={() => navigate(route())}>
                              <span>{dedicatedButtonLabel(group().dedicatedPageKey)}</span>
                              <Icon icon={ArrowUpRight} size={14} />
                            </Button>
                          )}
                        </Show>
                      </div>
                    </Card>

                    <div class="flex flex-col gap-3">
                      <For each={group().fields}>
                        {(fieldPath) => {
                          const desc = () => findFieldDescriptor(sectionDescriptors(), fieldPath);
                          return (
                            <Show when={desc()}>
                              {(d) => (
                                <ConfigFormField
                                  descriptor={d()}
                                  value={getValueAtPath(draft(), fieldPath)}
                                  originalValue={getValueAtPath(original(), fieldPath)}
                                  onChange={handleFieldChange}
                                  dynamic={dynamic()}
                                  dirtyPaths={dirtyPaths()}
                                  highlightedPath={highlightedPath()}
                                  simple={true}
                                  disabled={saving()}
                                />
                              )}
                            </Show>
                          );
                        }}
                      </For>
                    </div>
                  </section>
                )}
              </Show>
            </div>
          </Show>

          {/* === ADVANCED MODE (ALL 57 SECTIONS / 505 PARAMETERS) === */}
          <Show when={mode() === "advanced"}>
            <div class="flex flex-col gap-5 lg:flex-row lg:items-start">
              {/* Left 8-Category Collapsible Navigator */}
              <aside class="flex w-full shrink-0 flex-col gap-2 lg:sticky lg:top-4 lg:max-h-[calc(100vh-8rem)] lg:w-72 lg:overflow-y-auto">
                <Card class="gap-1.5 p-2">
                  <For each={CONFIG_CATEGORIES}>
                    {(cat) => {
                      const isOpen = () => Boolean(openCategories()[cat.id]);
                      const hasDirty = () => categoryDirty(cat.id);
                      return (
                        <div class="flex flex-col">
                          <button
                            type="button"
                            aria-expanded={isOpen() ? "true" : "false"}
                            onClick={() => toggleCategory(cat.id)}
                            class="flex items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-start text-[0.82rem] font-semibold text-primary hover:bg-subtle/70"
                          >
                            <span class="flex min-w-0 items-center gap-1.5">
                              <Icon
                                icon={ChevronDown}
                                size={14}
                                class="prx-chevron shrink-0 text-secondary"
                                data-open={isOpen() ? "true" : "false"}
                              />
                              <span class="truncate">{t(cat.titleKey)}</span>
                            </span>
                            <div class="flex shrink-0 items-center gap-1.5">
                              <Show when={hasDirty()}>
                                <span
                                  class="inline-block h-2 w-2 rounded-full bg-warning"
                                  title={t("config.unsavedDot")}
                                />
                              </Show>
                              <span class="text-[0.7rem] font-normal text-secondary prx-tabular">
                                {cat.sections.length}
                              </span>
                            </div>
                          </button>

                          <Show when={isOpen()}>
                            <div class="flex flex-col gap-0.5 pb-1 ps-3">
                              <For each={cat.sections}>
                                {(secKey) => {
                                  const active = () => activeSectionKey() === secKey;
                                  const secDirty = () => dirtySections().has(secKey);
                                  const stats = () =>
                                    sectionFieldStats(sectionDescriptors()[secKey]);
                                  return (
                                    <button
                                      type="button"
                                      onClick={() => setActiveSectionKey(secKey)}
                                      class={`flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-start text-[0.81rem] transition-colors ${
                                        active()
                                          ? "bg-selected font-semibold text-primary"
                                          : "text-secondary hover:bg-subtle/60 hover:text-primary"
                                      }`}
                                    >
                                      <span class="truncate">{sectionDisplayTitle(secKey)}</span>
                                      <div class="flex shrink-0 items-center gap-1.5">
                                        <Show when={secDirty()}>
                                          <span
                                            class="inline-block h-1.5 w-1.5 rounded-full bg-warning"
                                            title={t("config.unsavedDot")}
                                          />
                                        </Show>
                                        <span class="text-[0.68rem] text-secondary/80 prx-tabular">
                                          {stats().total}
                                        </span>
                                      </div>
                                    </button>
                                  );
                                }}
                              </For>
                            </div>
                          </Show>
                        </div>
                      );
                    }}
                  </For>
                </Card>
              </aside>

              {/* Right Active Section Panel */}
              <section class="flex min-w-0 flex-1 flex-col gap-4">
                <Show when={activeSectionDescriptor()} fallback={<EmptyState />}>
                  {(desc) => (
                    <>
                      <Card class="gap-3">
                        <div class="flex flex-wrap items-start justify-between gap-3">
                          <div class="min-w-0 flex-1">
                            <div class="flex flex-wrap items-center gap-2">
                              <h2 class="text-[1.08rem] font-semibold text-primary">
                                {sectionDisplayTitle(activeSectionKey())}
                              </h2>
                              <code class="rounded bg-subtle px-2 py-0.5 text-[0.74rem] text-secondary">
                                {activeSectionKey()}
                              </code>
                            </div>
                            <Show when={activeSectionDescription()}>
                              <p class="mt-1 text-[0.85rem] leading-relaxed text-secondary">
                                {activeSectionDescription()}
                              </p>
                            </Show>
                          </div>

                          <Show when={activeSectionMeta()?.dedicatedRoute}>
                            {(route) => (
                              <Button variant="secondary" onClick={() => navigate(route())}>
                                <span>
                                  {dedicatedButtonLabel(activeSectionMeta()?.dedicatedPageKey)}
                                </span>
                                <Icon icon={ArrowUpRight} size={14} />
                              </Button>
                            )}
                          </Show>
                        </div>

                        <div class="flex flex-wrap items-center gap-2 border-t border-line/70 pt-2.5 text-[0.75rem] text-secondary prx-tabular">
                          <Badge>
                            {t("config.statsSummary", {
                              total: activeSectionStats().total,
                              select: activeSectionStats().singleSelect,
                              multi: activeSectionStats().multiSelect,
                              toggle: activeSectionStats().toggle,
                            })}
                          </Badge>
                          <Show when={revision()}>
                            <span class="ms-auto truncate font-mono text-[0.7rem] text-secondary/75">
                              {t("config.revision")}:{" "}
                              {revision().replace(/^"|"$/g, "").slice(0, 12)}
                            </span>
                          </Show>
                        </div>
                      </Card>

                      <Show
                        when={desc().kind === "object" && desc().children.length > 0}
                        fallback={
                          <Show
                            when={desc().kind !== "object"}
                            fallback={
                              <Card class="text-[0.86rem] text-secondary">
                                {activeSectionEmptyNote()}
                              </Card>
                            }
                          >
                            <ConfigFormField
                              descriptor={desc()}
                              value={draft()[activeSectionKey()]}
                              originalValue={original()[activeSectionKey()]}
                              onChange={handleFieldChange}
                              dynamic={dynamic()}
                              dirtyPaths={dirtyPaths()}
                              highlightedPath={highlightedPath()}
                              simple={false}
                              disabled={saving()}
                            />
                          </Show>
                        }
                      >
                        <div class="flex flex-col gap-3">
                          <For each={desc().children}>
                            {(child) => (
                              <ConfigFormField
                                descriptor={child}
                                value={getValueAtPath(draft(), child.path)}
                                originalValue={getValueAtPath(original(), child.path)}
                                onChange={handleFieldChange}
                                dynamic={dynamic()}
                                dirtyPaths={dirtyPaths()}
                                highlightedPath={highlightedPath()}
                                simple={false}
                                disabled={saving()}
                              />
                            )}
                          </For>
                        </div>
                      </Show>
                    </>
                  )}
                </Show>
              </section>
            </div>
          </Show>
        </Show>
      </Show>

      {/* Sticky Bottom Save Bar */}
      <Show when={mode() !== "raw" && dirtyCount() > 0}>
        <div class="sticky bottom-3 z-20 flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-accent/40 bg-card/95 px-4 py-3 shadow-lg backdrop-blur">
          <div class="flex items-center gap-2.5">
            <span class="inline-block h-2.5 w-2.5 rounded-full bg-warning" />
            <span class="text-[0.88rem] font-semibold text-primary prx-tabular">
              {t("config.unsavedCount", { count: dirtyCount() })}
            </span>
          </div>
          <div class="flex items-center gap-2">
            <Button variant="secondary" disabled={saving()} onClick={handleReset}>
              <Icon icon={RotateCcw} size={14} />
              <span>{t("config.resetChanges")}</span>
            </Button>
            <Button disabled={saving()} onClick={() => void submitPatch(false)}>
              <Icon icon={Save} size={14} />
              <span>{saving() ? t("config.saving") : t("config.saveChanges")}</span>
            </Button>
          </div>
        </div>
      </Show>

      {/* 428 High-Risk Confirmation Modal */}
      <Show when={riskPrompt()}>
        {(prompt) => (
          <Modal title={t("config.highRiskModalTitle")} onClose={() => setRiskPrompt(null)}>
            <div class="flex flex-col gap-4">
              <p class="text-[0.88rem] leading-relaxed text-secondary">
                {t("config.highRiskModalDesc")}
              </p>
              <ul class="flex flex-col gap-1.5 rounded-xl border border-warning/35 bg-warning/10 p-3.5 text-[0.84rem] text-warning">
                <For each={prompt().reasons}>
                  {(reason) => (
                    <li class="flex items-start gap-2">
                      <Icon icon={AlertTriangle} size={14} class="mt-0.5 shrink-0" />
                      <span>{reason}</span>
                    </li>
                  )}
                </For>
              </ul>
              <div class="flex justify-end gap-2">
                <Button variant="ghost" disabled={saving()} onClick={() => setRiskPrompt(null)}>
                  {t("config.cancel")}
                </Button>
                <Button
                  variant="danger"
                  disabled={saving()}
                  onClick={() => void submitPatch(true, prompt().revision)}
                >
                  {saving() ? t("config.saving") : t("config.confirmHighRiskSave")}
                </Button>
              </div>
            </div>
          </Modal>
        )}
      </Show>
    </div>
  );
}
