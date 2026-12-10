import {
  Boxes,
  CheckCircle2,
  Copy,
  Cpu,
  ExternalLink,
  Palette,
  Plus,
  RefreshCw,
  Search,
  Server,
  ShieldCheck,
  Sparkles,
  Trash2,
} from "lucide";
import { createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card, CardTitle } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { EmptyState, LoadingState } from "../components/ui/state";
import { toast } from "../components/ui/toast";
import {
  diyProfile,
  diySkins,
  diyUiPlugins,
  hydrateDiy,
  setActiveSkin,
  skin,
  updateDiyProfileLocal,
} from "../diy/store";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import {
  addMarketSource,
  deleteSkin,
  deleteUiPlugin,
  getMarketIndex,
  installSkin,
  installUiPlugin,
  type MarketIndexResponse,
  type MarketItem,
  type MarketItemKind,
  type PluginSlot,
  type SkinInstallRequest,
  saveDiyProfile,
  toggleUiPlugin,
  type UiPluginInstallRequest,
} from "../lib/diy-api";

const KINDS: readonly ("all" | MarketItemKind)[] = [
  "all",
  "ui-plugin",
  "skin",
  "skill",
  "wasm-plugin",
  "mcp-server",
];

function kindLabel(kind: "all" | MarketItemKind): string {
  const map: Record<"all" | MarketItemKind, MessageKey> = {
    all: "market.kindAll",
    "ui-plugin": "market.kindUiPlugin",
    skin: "market.kindSkin",
    skill: "market.kindSkill",
    "wasm-plugin": "market.kindWasm",
    "mcp-server": "market.kindMcp",
  };
  return t(map[kind]);
}

function kindIcon(kind: MarketItemKind) {
  switch (kind) {
    case "skin":
      return Palette;
    case "skill":
      return Sparkles;
    case "wasm-plugin":
      return Cpu;
    case "mcp-server":
      return Server;
    default:
      return Boxes;
  }
}

function buildSkinRequest(item: MarketItem): SkinInstallRequest {
  const p = (item.install_payload ?? {}) as Record<string, unknown>;
  const modeVal = p.mode === "light" || p.mode === "dark" || p.mode === "both" ? p.mode : "both";
  const preview = Array.isArray(p.preview_colors)
    ? p.preview_colors.filter((c): c is string => typeof c === "string")
    : ["#181715", "#21201D", "#DA7756", "#F2EFE9"];
  return {
    id: typeof p.id === "string" && p.id ? p.id : item.id,
    name: typeof p.name === "string" && p.name ? p.name : item.name,
    author: typeof p.author === "string" && p.author ? p.author : item.author,
    version: typeof p.version === "string" && p.version ? p.version : item.version,
    mode: modeVal,
    extends: typeof p.extends === "string" ? p.extends : null,
    tokens_css: typeof p.tokens_css === "string" ? p.tokens_css : ":root {}",
    overrides_css: typeof p.overrides_css === "string" ? p.overrides_css : "",
    preview_colors: preview,
    expected_sha256:
      typeof p.expected_sha256 === "string" ? p.expected_sha256 : item.sha256 || null,
  };
}

function buildUiPluginRequest(item: MarketItem): UiPluginInstallRequest {
  const p = (item.install_payload ?? {}) as Record<string, unknown>;
  const tierVal = p.tier === "native" ? "native" : "sandbox";
  const slots = Array.isArray(p.slots)
    ? (p.slots.filter((s): s is PluginSlot => typeof s === "string") as PluginSlot[])
    : item.slots;
  const permissions = Array.isArray(p.permissions)
    ? p.permissions.filter((s): s is string => typeof s === "string")
    : item.permissions;
  return {
    id: typeof p.id === "string" && p.id ? p.id : item.id,
    name: typeof p.name === "string" && p.name ? p.name : item.name,
    description:
      typeof p.description === "string" && p.description ? p.description : item.description,
    version: typeof p.version === "string" && p.version ? p.version : item.version,
    author: typeof p.author === "string" && p.author ? p.author : item.author,
    tier: tierVal,
    slots,
    permissions,
    entry_html:
      typeof p.entry_html === "string"
        ? p.entry_html
        : "<!doctype html><html><body>PRX UI Plugin</body></html>",
    expected_sha256:
      typeof p.expected_sha256 === "string" ? p.expected_sha256 : item.sha256 || null,
  };
}

export function Market() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const signal = controller.signal;

  const [kind, setKind] = createSignal<"all" | MarketItemKind>("all");
  const [query, setQuery] = createSignal("");
  const [data, setData] = createSignal<MarketIndexResponse | undefined>(undefined);
  const [loading, setLoading] = createSignal(true);
  const [busyId, setBusyId] = createSignal<string | null>(null);
  const [error, setError] = createSignal<unknown>(undefined);
  const [showSources, setShowSources] = createSignal(false);

  const [sourceId, setSourceId] = createSignal("");
  const [sourceName, setSourceName] = createSignal("");
  const [sourceUrl, setSourceUrl] = createSignal("");
  const [savingSource, setSavingSource] = createSignal(false);

  const load = async (nextKind = kind(), nextQuery = query()) => {
    setLoading(true);
    setError(undefined);
    try {
      const res = await getMarketIndex({ kind: nextKind, q: nextQuery }, signal);
      if (!signal.aborted) setData(res);
    } catch (cause) {
      if (!signal.aborted) setError(cause);
    } finally {
      if (!signal.aborted) setLoading(false);
    }
  };

  void load();

  const isInstalled = (item: MarketItem) => {
    if (item.kind === "ui-plugin") {
      return diyUiPlugins().some((p) => p.id === item.id) || item.installed;
    }
    if (item.kind === "skin") {
      return diySkins().some((s) => s.id === item.id) || item.installed;
    }
    return item.installed;
  };

  const isEnabled = (item: MarketItem) => {
    if (item.kind === "ui-plugin") {
      const live = diyUiPlugins().find((p) => p.id === item.id);
      return live ? live.enabled : item.enabled;
    }
    if (item.kind === "skin") {
      return skin() === item.id;
    }
    return item.enabled;
  };

  const withItemAction = async (id: string, fn: () => Promise<void>) => {
    if (busyId()) return;
    setBusyId(id);
    setError(undefined);
    try {
      await fn();
      await hydrateDiy(signal);
      await load();
    } catch (cause) {
      if (!signal.aborted) {
        setError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      setBusyId(null);
    }
  };

  const handleInstall = (item: MarketItem) => {
    if (item.kind === "ui-plugin") {
      void withItemAction(item.id, async () => {
        await installUiPlugin(buildUiPluginRequest(item), signal);
        toast(t("market.installedNotice", { name: item.name }), "success");
      });
      return;
    }
    if (item.kind === "skin") {
      void withItemAction(item.id, async () => {
        await installSkin(buildSkinRequest(item), signal);
        toast(t("market.installedNotice", { name: item.name }), "success");
      });
    }
  };

  const handleApplySkin = (item: MarketItem) => {
    void withItemAction(item.id, async () => {
      setActiveSkin(item.id);
      const saved = await saveDiyProfile({ ...diyProfile(), active_skin: item.id }, signal);
      updateDiyProfileLocal(saved);
      toast(t("diy.skinApplied", { name: item.name }), "success");
    });
  };

  const handleTogglePlugin = (item: MarketItem, nextEnabled: boolean) => {
    void withItemAction(item.id, async () => {
      await toggleUiPlugin(item.id, nextEnabled, signal);
      toast(
        t(nextEnabled ? "market.enabledNotice" : "market.disabledNotice", { name: item.name }),
        "success",
      );
    });
  };

  const handleUninstall = (item: MarketItem) => {
    void withItemAction(item.id, async () => {
      if (item.kind === "ui-plugin") {
        await deleteUiPlugin(item.id, signal);
      } else if (item.kind === "skin") {
        await deleteSkin(item.id, signal);
        if (skin() === item.id) {
          setActiveSkin("jade");
        }
      }
      toast(t("market.uninstalledNotice", { name: item.name }), "neutral");
    });
  };

  const handleAddSource = async (e: SubmitEvent) => {
    e.preventDefault();
    if (savingSource()) return;
    const id = sourceId().trim();
    const name = sourceName().trim();
    const url = sourceUrl().trim();
    if (!id || !name || !url) return;
    setSavingSource(true);
    setError(undefined);
    try {
      await addMarketSource({ id, name, url }, signal);
      setSourceId("");
      setSourceName("");
      setSourceUrl("");
      toast(t("market.sourceAdded"), "success");
      await load();
    } catch (cause) {
      if (!signal.aborted) {
        setError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      setSavingSource(false);
    }
  };

  const filteredItems = () => {
    const items = data()?.items ?? [];
    const selected = kind();
    const needle = query().trim().toLowerCase();
    return items.filter((item) => {
      if (selected !== "all" && item.kind !== selected) return false;
      if (!needle) return true;
      return (
        item.name.toLowerCase().includes(needle) ||
        item.id.toLowerCase().includes(needle) ||
        item.description.toLowerCase().includes(needle) ||
        item.tags.some((tag) => tag.toLowerCase().includes(needle))
      );
    });
  };

  const studioGuideFor = (item: MarketItem): { href: string; label: MessageKey } | null => {
    if (item.kind === "skill") return { href: "/skills", label: "nav.skills" };
    if (item.kind === "wasm-plugin") return { href: "/plugins", label: "nav.plugins" };
    if (item.kind === "mcp-server") return { href: "/mcp", label: "nav.mcp" };
    return null;
  };

  return (
    <div class="flex flex-col gap-6">
      <p class="-mt-3 text-[0.9375rem] text-secondary">{t("market.description")}</p>

      <div class="flex flex-col gap-3">
        <div class="flex flex-wrap items-center gap-2.5">
          <div class="relative min-w-60 flex-1">
            <Icon
              icon={Search}
              size={15}
              class="pointer-events-none absolute start-3.5 top-1/2 -translate-y-1/2 text-secondary/75"
            />
            <input
              type="search"
              aria-label={t("market.search")}
              placeholder={t("market.search")}
              value={query()}
              onInput={(e) => setQuery(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") void load(kind(), e.currentTarget.value);
              }}
              class="prx-input w-full rounded-xl bg-card py-2.5 ps-10 shadow-[var(--prx-shadow-sm)]"
            />
          </div>
          <Button variant="secondary" disabled={loading()} onClick={() => void load()}>
            <Icon icon={RefreshCw} size={15} />
            <span>{t("market.refresh")}</span>
          </Button>
          <Button
            variant={showSources() ? "primary" : "secondary"}
            onClick={() => setShowSources((v) => !v)}
          >
            {t("market.sources")} ({data()?.sources.length ?? 0})
          </Button>
        </div>

        <fieldset class="prx-segmented self-start border-0" aria-label={t("market.filterKind")}>
          <For each={KINDS}>
            {(k) => (
              <button
                type="button"
                class="prx-segment"
                aria-pressed={kind() === k ? "true" : "false"}
                onClick={() => {
                  setKind(k);
                  void load(k, query());
                }}
              >
                {kindLabel(k)}
              </button>
            )}
          </For>
        </fieldset>
      </div>

      <Show when={showSources()}>
        <Card>
          <CardTitle>{t("market.sourcesTitle")}</CardTitle>
          <div class="grid gap-2">
            <For each={data()?.sources ?? []} fallback={<EmptyState text={t("common.empty")} />}>
              {(src) => (
                <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-subtle px-3.5 py-2.5">
                  <div class="min-w-0">
                    <div class="text-sm font-medium text-primary">
                      {src.name}{" "}
                      <span class="font-mono text-size-caption text-secondary">
                        (<bdi>{src.id}</bdi>)
                      </span>
                    </div>
                    <div class="truncate font-mono text-size-caption text-secondary">
                      <bdi>{src.url}</bdi>
                    </div>
                  </div>
                  <Badge tone={src.status === "ready" ? "success" : "warning"}>
                    <bdi>{src.status}</bdi>
                  </Badge>
                </div>
              )}
            </For>
          </div>
          <form class="grid gap-2 sm:grid-cols-4" onSubmit={(e) => void handleAddSource(e)}>
            <input
              class="prx-input"
              placeholder={t("market.sourceId")}
              value={sourceId()}
              onInput={(e) => setSourceId(e.currentTarget.value)}
              pattern="[a-z0-9_-]{1,64}"
              required
            />
            <input
              class="prx-input"
              placeholder={t("market.sourceName")}
              value={sourceName()}
              onInput={(e) => setSourceName(e.currentTarget.value)}
              required
            />
            <input
              class="prx-input"
              placeholder={t("market.sourceUrl")}
              value={sourceUrl()}
              onInput={(e) => setSourceUrl(e.currentTarget.value)}
              dir="ltr"
              required
            />
            <Button type="submit" disabled={savingSource()}>
              <Icon icon={Plus} size={15} />
              {t("market.addSource")}
            </Button>
          </form>
        </Card>
      </Show>

      <Show when={error()}>
        <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
          {describeError(error())}
        </p>
      </Show>

      <Show when={loading()}>
        <LoadingState />
      </Show>

      <Show when={!loading()}>
        <div class="grid gap-5 lg:grid-cols-2">
          <For each={filteredItems()} fallback={<EmptyState text={t("market.empty")} />}>
            {(item) => {
              const installed = () => isInstalled(item);
              const enabled = () => isEnabled(item);
              const busy = () => busyId() === item.id;
              const guide = studioGuideFor(item);
              return (
                <article class="flex flex-col justify-between gap-4 rounded-card border border-line bg-card p-5 shadow-[var(--prx-shadow-sm)] transition-colors hover:border-input-border">
                  <div class="flex flex-col gap-3.5">
                    <div class="flex items-start justify-between gap-3">
                      <div class="flex min-w-0 items-start gap-3">
                        <span class="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-subtle text-accent">
                          <Icon icon={kindIcon(item.kind)} size={18} />
                        </span>
                        <div class="min-w-0">
                          <h2 class="truncate text-[1.02rem] font-semibold text-primary">
                            {item.name}
                          </h2>
                          <p class="truncate text-[0.75rem] text-secondary">
                            <bdi>{item.id}</bdi> · <bdi>v{item.version}</bdi> ·{" "}
                            <bdi>{item.author}</bdi>
                          </p>
                        </div>
                      </div>
                      <div class="flex shrink-0 flex-wrap items-center gap-1.5">
                        <Badge>{kindLabel(item.kind)}</Badge>
                        <Show when={item.verified}>
                          <Badge tone="success">
                            <Icon icon={ShieldCheck} size={12} />
                            <span>{t("market.verified")}</span>
                          </Badge>
                        </Show>
                        <Show when={installed()}>
                          <Badge tone={enabled() ? "success" : "warning"}>
                            <Icon icon={CheckCircle2} size={12} />
                            <span>{t(enabled() ? "market.active" : "market.installed")}</span>
                          </Badge>
                        </Show>
                      </div>
                    </div>

                    <p dir="auto" class="text-[0.875rem] leading-relaxed text-primary/90">
                      {item.description}
                    </p>

                    <div class="flex flex-col gap-2 text-[0.75rem] text-secondary">
                      <Show when={item.tags.length > 0}>
                        <div class="flex flex-wrap gap-1.5">
                          <For each={item.tags}>
                            {(tag) => (
                              <span class="text-secondary/90">
                                <bdi>#{tag}</bdi>
                              </span>
                            )}
                          </For>
                        </div>
                      </Show>

                      <Show when={item.slots.length > 0}>
                        <div class="flex flex-wrap items-center gap-1.5">
                          <span class="text-secondary/80">{t("market.slots")}:</span>
                          <For each={item.slots}>
                            {(slot) => (
                              <span class="rounded-md bg-subtle px-2 py-0.5 font-mono text-[0.7rem] text-secondary">
                                <bdi>{slot}</bdi>
                              </span>
                            )}
                          </For>
                        </div>
                      </Show>

                      <Show when={item.permissions.length > 0}>
                        <div class="flex flex-wrap items-center gap-1.5">
                          <span class="text-secondary/80">{t("market.permissions")}:</span>
                          <For each={item.permissions}>
                            {(perm) => (
                              <span class="rounded-md bg-subtle px-2 py-0.5 font-mono text-[0.7rem] text-secondary">
                                <bdi>{perm}</bdi>
                              </span>
                            )}
                          </For>
                        </div>
                      </Show>
                    </div>
                  </div>

                  <div class="mt-auto flex flex-wrap items-center justify-between gap-2 border-t border-line pt-3.5">
                    <div class="flex flex-wrap items-center gap-2">
                      <Show when={item.kind === "ui-plugin"}>
                        <Show
                          when={installed()}
                          fallback={
                            <Button disabled={busy()} onClick={() => handleInstall(item)}>
                              {t("market.install")}
                            </Button>
                          }
                        >
                          <Button
                            variant="secondary"
                            disabled={busy()}
                            onClick={() => handleTogglePlugin(item, !enabled())}
                          >
                            {t(enabled() ? "market.disable" : "market.enable")}
                          </Button>
                          <Show when={enabled()}>
                            <a
                              href={`/plugin/${encodeURIComponent(item.id)}`}
                              class="prx-button prx-button-secondary"
                            >
                              <span>{t("plugin.openFull")}</span>
                              <Icon icon={ExternalLink} size={14} />
                            </a>
                          </Show>
                          <Button
                            variant="danger"
                            disabled={busy()}
                            onClick={() => handleUninstall(item)}
                          >
                            <Icon icon={Trash2} size={14} />
                            <span>{t("market.uninstall")}</span>
                          </Button>
                        </Show>
                      </Show>

                      <Show when={item.kind === "skin"}>
                        <Show
                          when={installed()}
                          fallback={
                            <Button disabled={busy()} onClick={() => handleInstall(item)}>
                              {t("market.install")}
                            </Button>
                          }
                        >
                          <Button
                            variant={enabled() ? "secondary" : "primary"}
                            disabled={busy() || enabled()}
                            onClick={() => handleApplySkin(item)}
                          >
                            {t(enabled() ? "market.active" : "diy.applySkin")}
                          </Button>
                          <Button
                            variant="danger"
                            disabled={busy()}
                            onClick={() => handleUninstall(item)}
                          >
                            <Icon icon={Trash2} size={14} />
                            <span>{t("market.uninstall")}</span>
                          </Button>
                        </Show>
                      </Show>

                      <Show when={guide}>
                        {(g) => (
                          <div class="flex flex-wrap items-center gap-2 text-size-caption text-secondary">
                            <span>{t("market.studioGuide")}</span>
                            <a href={g().href} class="prx-button prx-button-secondary">
                              <span>{t(g().label)}</span>
                              <Icon icon={ExternalLink} size={14} />
                            </a>
                          </div>
                        )}
                      </Show>
                    </div>

                    <Show when={item.sha256}>
                      <button
                        type="button"
                        title={`SHA-256: ${item.sha256}`}
                        aria-label={t("market.copyHash")}
                        onClick={() => {
                          void navigator.clipboard
                            .writeText(item.sha256)
                            .then(() => toast(t("market.copiedHash"), "neutral"))
                            .catch(() => {});
                        }}
                        class="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 font-mono text-[0.7rem] text-secondary/80 transition-colors hover:bg-subtle hover:text-primary"
                      >
                        <bdi>{item.sha256.slice(0, 12)}…</bdi>
                        <Icon icon={Copy} size={12} />
                      </button>
                    </Show>
                  </div>
                </article>
              );
            }}
          </For>
        </div>
      </Show>
    </div>
  );
}
