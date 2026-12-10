import { del, get, patch, post, put } from "./api";

export type Density = "compact" | "comfortable" | "zen";

export interface OverviewWidgetConfig {
  id: string;
  enabled: boolean;
  order: number;
  span: number;
}

export interface DiyBrand {
  title: string;
  subtitle: string;
  welcome_hero: string;
}

export interface DiySidebarConfig {
  hidden: string[];
  pinned: string[];
  order: string[];
}

export interface DiyProfile {
  revision: number;
  active_skin: string;
  density: Density;
  default_route: string;
  brand: DiyBrand;
  sidebar: DiySidebarConfig;
  overview_widgets: OverviewWidgetConfig[];
  custom_tokens: Record<string, string>;
}

export type DiyProfileInput = Omit<DiyProfile, "revision"> & { revision?: number };

export interface DiyPatchResponse {
  toml: string;
  valid: boolean;
  parsed: Record<string, unknown>;
  has_backup: boolean;
}

export interface DiyReloadResponse {
  generation: number;
  reloaded_at: string;
  skins_count: number;
  ui_plugins_count: number;
}

export interface DiyReloadEvent {
  generation: number;
  reloaded_at: string;
}

export interface DiyBundleSkin {
  id: string;
  name: string;
  version: string;
  tokens_css: string;
  overrides_css: string;
  author?: string;
  mode?: string;
  extends?: string | null;
  preview_colors?: string[];
}

export interface DiyBundlePlugin {
  id: string;
  name: string;
  version: string;
  enabled: boolean;
  sha256: string;
}

export interface DiyBundlePrompt {
  id: string;
  title: string;
  command: string;
  body: string;
  variables: string[];
}

export interface DiyBundle {
  schema: "prx.console.bundle.v1";
  exported_at: string;
  profile: DiyProfile;
  patch_toml: string;
  installed_skins: DiyBundleSkin[];
  installed_ui_plugins: DiyBundlePlugin[];
  prompts: DiyBundlePrompt[];
}

export interface DiyBundleImportSummary {
  skins: number;
  plugins: number;
  prompts: number;
  has_patch: boolean;
}

export interface DiyBundleImportResponse {
  valid: boolean;
  applied?: boolean;
  summary: DiyBundleImportSummary;
}

export interface SkinPack {
  id: string;
  name: string;
  author: string;
  version: string;
  mode: "light" | "dark" | "both" | string;
  builtin: boolean;
  extends: string | null;
  tokens_css_url: string | null;
  overrides_css_url: string | null;
  preview_colors: string[];
}

export interface SkinInstallRequest {
  id: string;
  name: string;
  author: string;
  version: string;
  mode: "light" | "dark" | "both";
  extends: string | null;
  tokens_css: string;
  overrides_css: string;
  preview_colors: string[];
  expected_sha256: string | null;
}

export interface SkinsResponse {
  skins: SkinPack[];
}

export const PLUGIN_SLOTS = [
  "sidebar.nav",
  "overview.widget",
  "chat.rightPanel",
  "chat.toolbar",
  "chat.messageAction",
  "session.dashboard",
  "commandPalette",
  "statusBar",
] as const;

export type PluginSlot = (typeof PLUGIN_SLOTS)[number];

export interface UiPlugin {
  id: string;
  name: string;
  description: string;
  version: string;
  author: string;
  tier: "sandbox" | "native" | string;
  enabled: boolean;
  slots: PluginSlot[];
  permissions: string[];
  entry_url: string;
  sha256: string;
}

export interface UiPluginInstallRequest {
  id: string;
  name: string;
  description: string;
  version: string;
  author: string;
  tier: "sandbox" | "native";
  slots: PluginSlot[];
  permissions: string[];
  entry_html: string;
  expected_sha256: string | null;
}

export interface UiPluginsResponse {
  plugins: UiPlugin[];
}

export interface UiPluginKvResponse {
  entries: Record<string, unknown>;
  bytes: number;
  limit_bytes: number;
}

export type MarketItemKind = "ui-plugin" | "skin" | "skill" | "wasm-plugin" | "mcp-server";

export interface MarketSource {
  id: string;
  name: string;
  url: string;
  enabled: boolean;
  status: string;
}

export interface MarketItem {
  id: string;
  kind: MarketItemKind;
  name: string;
  description: string;
  version: string;
  author: string;
  verified: boolean;
  tags: string[];
  sha256: string;
  installed: boolean;
  enabled: boolean;
  source_id: string;
  permissions: string[];
  slots: PluginSlot[];
  install_payload?: Record<string, unknown> | null;
}

export interface MarketIndexResponse {
  sources: MarketSource[];
  items: MarketItem[];
}

export interface MarketSourcesResponse {
  sources: MarketSource[];
}

export function getDiyProfile(signal?: AbortSignal): Promise<DiyProfile> {
  return get<DiyProfile>("/api/console/diy/profile", signal);
}

export function saveDiyProfile(
  profile: DiyProfileInput,
  signal?: AbortSignal,
): Promise<DiyProfile> {
  return put<DiyProfile>("/api/console/diy/profile", profile, signal);
}

export function getDiyPatch(signal?: AbortSignal): Promise<DiyPatchResponse> {
  return get<DiyPatchResponse>("/api/console/diy/patch", signal);
}

export function saveDiyPatch(toml: string, signal?: AbortSignal): Promise<DiyPatchResponse> {
  return put<DiyPatchResponse>("/api/console/diy/patch", { toml }, signal);
}

export function revertDiyPatch(signal?: AbortSignal): Promise<DiyPatchResponse> {
  return post<DiyPatchResponse>("/api/console/diy/patch/revert", {}, signal);
}

export function reloadDiy(signal?: AbortSignal): Promise<DiyReloadResponse> {
  return post<DiyReloadResponse>("/api/console/diy/reload", {}, signal);
}

export function exportDiyBundle(signal?: AbortSignal): Promise<DiyBundle> {
  return post<DiyBundle>("/api/console/diy/bundle/export", {}, signal);
}

export function importDiyBundle(
  bundle: unknown,
  dryRun: boolean,
  signal?: AbortSignal,
): Promise<DiyBundleImportResponse> {
  return post<DiyBundleImportResponse>(
    "/api/console/diy/bundle/import",
    { bundle, dry_run: dryRun },
    signal,
  );
}

export function listSkins(signal?: AbortSignal): Promise<SkinsResponse> {
  return get<SkinsResponse>("/api/console/skins", signal);
}

export function installSkin(
  payload: SkinInstallRequest,
  signal?: AbortSignal,
): Promise<SkinPack | { skin: SkinPack }> {
  return post<SkinPack | { skin: SkinPack }>("/api/console/skins/install", payload, signal);
}

export function deleteSkin(id: string, signal?: AbortSignal): Promise<{ deleted?: boolean }> {
  return del<{ deleted?: boolean }>(`/api/console/skins/${encodeURIComponent(id)}`, signal);
}

export function listUiPlugins(signal?: AbortSignal): Promise<UiPluginsResponse> {
  return get<UiPluginsResponse>("/api/console/ui-plugins", signal);
}

export function installUiPlugin(
  payload: UiPluginInstallRequest,
  signal?: AbortSignal,
): Promise<UiPlugin | { plugin: UiPlugin }> {
  return post<UiPlugin | { plugin: UiPlugin }>("/api/console/ui-plugins/install", payload, signal);
}

export function toggleUiPlugin(
  id: string,
  enabled: boolean,
  signal?: AbortSignal,
): Promise<UiPlugin | { enabled: boolean }> {
  return patch<UiPlugin | { enabled: boolean }>(
    `/api/console/ui-plugins/${encodeURIComponent(id)}/toggle`,
    { enabled },
    signal,
  );
}

export function deleteUiPlugin(id: string, signal?: AbortSignal): Promise<{ deleted?: boolean }> {
  return del<{ deleted?: boolean }>(`/api/console/ui-plugins/${encodeURIComponent(id)}`, signal);
}

export function getPluginKv(id: string, signal?: AbortSignal): Promise<UiPluginKvResponse> {
  return get<UiPluginKvResponse>(`/api/console/ui-plugins/${encodeURIComponent(id)}/kv`, signal);
}

export function setPluginKv(
  id: string,
  entries: Record<string, unknown>,
  signal?: AbortSignal,
): Promise<UiPluginKvResponse> {
  return put<UiPluginKvResponse>(
    `/api/console/ui-plugins/${encodeURIComponent(id)}/kv`,
    { entries },
    signal,
  );
}

export function getMarketIndex(
  params: { kind?: string; q?: string; source?: string } = {},
  signal?: AbortSignal,
): Promise<MarketIndexResponse> {
  const qs = new URLSearchParams();
  if (params.kind && params.kind !== "all") qs.set("kind", params.kind);
  if (params.q?.trim()) qs.set("q", params.q.trim());
  if (params.source?.trim()) qs.set("source", params.source.trim());
  const suffix = qs.toString();
  const path = suffix
    ? (`/api/console/market/index?${suffix}` as const)
    : ("/api/console/market/index" as const);
  return get<MarketIndexResponse>(path, signal);
}

export function listMarketSources(signal?: AbortSignal): Promise<MarketSourcesResponse> {
  return get<MarketSourcesResponse>("/api/console/market/sources", signal);
}

export function addMarketSource(
  source: { id: string; name: string; url: string },
  signal?: AbortSignal,
): Promise<MarketSourcesResponse> {
  return post<MarketSourcesResponse>("/api/console/market/sources", source, signal);
}

export type DiyEventStatus = "connecting" | "connected" | "degraded" | "unavailable";

export function subscribeDiyEvents(
  onReload: (event: DiyReloadEvent) => void,
  onStatus?: (status: DiyEventStatus) => void,
): () => void {
  if (typeof EventSource === "undefined") {
    onStatus?.("unavailable");
    return () => {};
  }
  let stopped = false;
  let source: EventSource | undefined;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let openedOnce = false;
  let failures = 0;

  const connect = () => {
    if (stopped) return;
    onStatus?.("connecting");
    try {
      const es = new EventSource("/api/console/diy/events", { withCredentials: true });
      source = es;
      es.onopen = () => {
        if (stopped) return;
        openedOnce = true;
        failures = 0;
        onStatus?.("connected");
      };
      es.addEventListener("console_diy_reloaded", (raw) => {
        if (stopped) return;
        try {
          const parsed = JSON.parse((raw as MessageEvent).data) as Partial<DiyReloadEvent>;
          onReload({
            generation: typeof parsed.generation === "number" ? parsed.generation : 0,
            reloaded_at:
              typeof parsed.reloaded_at === "string"
                ? parsed.reloaded_at
                : new Date().toISOString(),
          });
        } catch {
          onReload({ generation: 0, reloaded_at: new Date().toISOString() });
        }
      });
      es.onerror = () => {
        if (stopped) return;
        es.close();
        source = undefined;
        failures += 1;
        // Gracefully stop retrying when the backend SSE route is not available yet (e.g., 404).
        if (!openedOnce && failures >= 2) {
          onStatus?.("unavailable");
          return;
        }
        onStatus?.("degraded");
        const delay = Math.min(30000, 5000 * failures);
        retryTimer = setTimeout(connect, delay);
      };
    } catch {
      onStatus?.("unavailable");
    }
  };

  connect();
  return () => {
    stopped = true;
    clearTimeout(retryTimer);
    source?.close();
  };
}
