import { createSignal } from "solid-js";
import { isRtl, locale } from "../i18n";
import {
  type Density,
  type DiyEventStatus,
  type DiyProfile,
  getDiyProfile,
  listSkins,
  listUiPlugins,
  type PluginSlot,
  reloadDiy,
  type SkinPack,
  subscribeDiyEvents,
  type UiPlugin,
} from "../lib/diy-api";

export const BUILTIN_SKINS: SkinPack[] = [
  {
    id: "jade",
    name: "Jade",
    author: "OpenPRX",
    version: "1.0.0",
    mode: "both",
    builtin: true,
    extends: null,
    tokens_css_url: null,
    overrides_css_url: null,
    preview_colors: ["#181715", "#21201D", "#5EB898", "#F2EFE9"],
  },
  {
    id: "amber",
    name: "Amber",
    author: "OpenPRX",
    version: "1.0.0",
    mode: "both",
    builtin: true,
    extends: null,
    tokens_css_url: null,
    overrides_css_url: null,
    preview_colors: ["#181715", "#21201D", "#DA7756", "#F2EFE9"],
  },
  {
    id: "cyber",
    name: "Cyber",
    author: "OpenPRX",
    version: "1.0.0",
    mode: "both",
    builtin: true,
    extends: null,
    tokens_css_url: null,
    overrides_css_url: null,
    preview_colors: ["#181715", "#21201D", "#7AA2F7", "#F2EFE9"],
  },
  {
    id: "crimson",
    name: "Crimson",
    author: "OpenPRX",
    version: "1.0.0",
    mode: "both",
    builtin: true,
    extends: null,
    tokens_css_url: null,
    overrides_css_url: null,
    preview_colors: ["#181715", "#21201D", "#E07A8B", "#F2EFE9"],
  },
  {
    id: "mono",
    name: "Mono",
    author: "OpenPRX",
    version: "1.0.0",
    mode: "both",
    builtin: true,
    extends: null,
    tokens_css_url: null,
    overrides_css_url: null,
    preview_colors: ["#181715", "#21201D", "#EAE6DF", "#F2EFE9"],
  },
];

export const DEFAULT_DIY_PROFILE: DiyProfile = {
  revision: 0,
  active_skin: "jade",
  density: "comfortable",
  default_route: "/chat",
  brand: {
    title: "PRX Console",
    subtitle: "Sovereign AI Studio",
    welcome_hero: "",
  },
  sidebar: {
    hidden: [],
    pinned: ["/chat", "/overview", "/market", "/diy"],
    order: [],
  },
  overview_widgets: [
    { id: "builtin.status", enabled: true, order: 0, span: 1 },
    { id: "builtin.cost", enabled: true, order: 1, span: 1 },
    { id: "builtin.sessions", enabled: true, order: 2, span: 2 },
  ],
  custom_tokens: {},
};

const SAFE_TOKEN_KEY_RE = /^--(color|radius|font|blur)-[a-z0-9-]+$/;
const FORBIDDEN_CSS_VALUE_RE =
  /(@import|javascript:|expression\s*\(|url\s*\(\s*['"]?https?:|[;{}<>])/i;
const SAFE_SKIN_URL_RE = /^\/console-assets\/skins\/[a-z0-9_-]+\/[a-zA-Z0-9._/-]+$/;

function readStoredSkin(): string {
  try {
    const raw = localStorage.getItem("prx.skin");
    if (raw && /^[a-z0-9_-]{1,64}$/.test(raw)) return raw;
  } catch {
    // Ignore storage access errors in restricted contexts.
  }
  return "jade";
}

function readStoredMode(): "light" | "dark" {
  try {
    const raw = localStorage.getItem("prx.mode");
    if (raw === "light" || raw === "dark") return raw;
  } catch {
    // Ignore storage access errors in restricted contexts.
  }
  if (typeof matchMedia === "function" && matchMedia("(prefers-color-scheme: dark)").matches) {
    return "dark";
  }
  return "light";
}

const [skin, setSkinSignal] = createSignal<string>(readStoredSkin());
const [mode, setModeSignal] = createSignal<"light" | "dark">(readStoredMode());
const [diyProfile, setDiyProfile] = createSignal<DiyProfile>(DEFAULT_DIY_PROFILE);
const [diySkins, setDiySkins] = createSignal<SkinPack[]>(BUILTIN_SKINS);
const [diyUiPlugins, setDiyUiPlugins] = createSignal<UiPlugin[]>([]);
const [diyGeneration, setDiyGeneration] = createSignal<number>(0);
const [diyEventStatus, setDiyEventStatus] = createSignal<DiyEventStatus>("connecting");
const [diyHydrated, setDiyHydrated] = createSignal<boolean>(false);
const [themeVersion, setThemeVersion] = createSignal<number>(0);

export {
  diyEventStatus,
  diyGeneration,
  diyHydrated,
  diyProfile,
  diySkins,
  diyUiPlugins,
  mode,
  skin,
  themeVersion,
};

const themeListeners = new Set<() => void>();
export function subscribeThemeChanges(fn: () => void): () => void {
  themeListeners.add(fn);
  return () => {
    themeListeners.delete(fn);
  };
}

function notifyThemeChanged() {
  setThemeVersion((v) => v + 1);
  for (const listener of themeListeners) {
    try {
      listener();
    } catch {
      // Isolate listener errors.
    }
  }
}

const draftListeners = new Set<(text: string) => void>();
export function subscribeChatDraftInsert(fn: (text: string) => void): () => void {
  draftListeners.add(fn);
  return () => {
    draftListeners.delete(fn);
  };
}
export function emitChatDraftInsert(text: string): void {
  for (const listener of draftListeners) {
    try {
      listener(text);
    } catch {
      // Isolate listener errors.
    }
  }
}

function syncLinkTag(id: string, href: string | null) {
  const existing = document.getElementById(id);
  if (!href || !SAFE_SKIN_URL_RE.test(href)) {
    existing?.remove();
    return;
  }
  if (existing instanceof HTMLLinkElement) {
    if (existing.getAttribute("href") !== href) {
      existing.setAttribute("href", href);
    }
    return;
  }
  existing?.remove();
  const link = document.createElement("link");
  link.id = id;
  link.rel = "stylesheet";
  link.href = href;
  document.head.appendChild(link);
}

function syncCustomTokensStyle(tokens: Record<string, string>) {
  const lines: string[] = [];
  for (const [rawKey, rawValue] of Object.entries(tokens)) {
    const key = rawKey.trim();
    const value = String(rawValue).trim();
    if (!key || !value) continue;
    if (!SAFE_TOKEN_KEY_RE.test(key)) continue;
    if (FORBIDDEN_CSS_VALUE_RE.test(value)) continue;
    lines.push(`  ${key}: ${value};`);
  }
  const existing = document.getElementById("prx-diy-tokens");
  if (lines.length === 0) {
    existing?.remove();
    return;
  }
  const css = `:root {\n${lines.join("\n")}\n}\n`;
  if (existing instanceof HTMLStyleElement) {
    existing.textContent = css;
    return;
  }
  existing?.remove();
  const style = document.createElement("style");
  style.id = "prx-diy-tokens";
  style.textContent = css;
  document.head.appendChild(style);
}

export function applyDiyDom(
  nextSkin = skin(),
  nextMode = mode(),
  profile = diyProfile(),
  skins = diySkins(),
): void {
  const matched = skins.find((item) => item.id === nextSkin);
  const baseSkin =
    matched?.extends && BUILTIN_SKINS.some((b) => b.id === matched.extends)
      ? matched.extends
      : BUILTIN_SKINS.some((b) => b.id === nextSkin)
        ? nextSkin
        : "jade";
  document.documentElement.dataset.skin = baseSkin;
  document.documentElement.dataset.theme = nextSkin;
  document.documentElement.dataset.mode = nextMode;
  document.documentElement.dataset.density = profile.density || "comfortable";
  syncLinkTag("prx-skin-tokens", matched && !matched.builtin ? matched.tokens_css_url : null);
  syncLinkTag("prx-skin-overrides", matched && !matched.builtin ? matched.overrides_css_url : null);
  syncCustomTokensStyle(profile.custom_tokens ?? {});
  notifyThemeChanged();
}

export function applyTheme(nextSkin = skin(), nextMode = mode()): void {
  applyDiyDom(nextSkin, nextMode, diyProfile(), diySkins());
}

export function setActiveSkin(nextSkin: string): void {
  const clean = nextSkin.trim();
  if (!/^[a-z0-9_-]{1,64}$/.test(clean)) return;
  setSkinSignal(clean);
  try {
    localStorage.setItem("prx.skin", clean);
  } catch {
    // Ignore storage access errors.
  }
  applyDiyDom(clean, mode(), diyProfile(), diySkins());
}

export function setColorMode(nextMode: "light" | "dark"): void {
  setModeSignal(nextMode);
  try {
    localStorage.setItem("prx.mode", nextMode);
  } catch {
    // Ignore storage access errors.
  }
  applyDiyDom(skin(), nextMode, diyProfile(), diySkins());
}

export function updateDiyProfileLocal(profile: DiyProfile, syncSkin = true): void {
  setDiyProfile(profile);
  const targetSkin = syncSkin && profile.active_skin ? profile.active_skin : skin();
  if (syncSkin && profile.active_skin) {
    setSkinSignal(profile.active_skin);
    try {
      localStorage.setItem("prx.skin", profile.active_skin);
    } catch {
      // Ignore storage access errors.
    }
  }
  applyDiyDom(targetSkin, mode(), profile, diySkins());
}

export function previewDiyDraft(
  density: Density,
  customTokens: Record<string, string>,
  activeSkin = skin(),
): void {
  const previewProfile: DiyProfile = {
    ...diyProfile(),
    active_skin: activeSkin,
    density,
    custom_tokens: customTokens,
  };
  applyDiyDom(activeSkin, mode(), previewProfile, diySkins());
}

export function getThemeSnapshot(): Record<string, string> {
  const styles = getComputedStyle(document.documentElement);
  const readVar = (name: string) => styles.getPropertyValue(name).trim();
  return {
    skin: skin(),
    theme: document.documentElement.dataset.theme ?? skin(),
    mode: mode(),
    density: diyProfile().density,
    locale: locale(),
    dir: isRtl(locale()) ? "rtl" : "ltr",
    bg: readVar("--color-bg") || readVar("--prx-bg"),
    nav: readVar("--color-nav") || readVar("--prx-nav"),
    card: readVar("--color-card") || readVar("--prx-card"),
    line: readVar("--color-line") || readVar("--prx-line"),
    text: readVar("--color-primary") || readVar("--prx-text"),
    muted: readVar("--color-secondary") || readVar("--prx-muted"),
    accent: readVar("--color-accent") || readVar("--prx-accent"),
    accentInk: readVar("--prx-accent-ink"),
  };
}

export function pluginsForSlot(slot: PluginSlot): UiPlugin[] {
  return diyUiPlugins().filter((plugin) => plugin.enabled && plugin.slots.includes(slot));
}

export async function hydrateDiy(signal?: AbortSignal): Promise<void> {
  const [profileRes, skinsRes, pluginsRes] = await Promise.allSettled([
    getDiyProfile(signal),
    listSkins(signal),
    listUiPlugins(signal),
  ]);
  if (signal?.aborted) return;

  let nextSkins = diySkins();
  if (skinsRes.status === "fulfilled" && Array.isArray(skinsRes.value.skins)) {
    const builtinMap = new Map(BUILTIN_SKINS.map((b) => [b.id, b]));
    nextSkins =
      skinsRes.value.skins.length > 0
        ? skinsRes.value.skins.map((item) => {
            const localBuiltin = item.builtin ? builtinMap.get(item.id) : undefined;
            return localBuiltin ? { ...item, preview_colors: localBuiltin.preview_colors } : item;
          })
        : BUILTIN_SKINS;
    setDiySkins(nextSkins);
  }

  let nextProfile = diyProfile();
  let nextSkin = skin();
  if (profileRes.status === "fulfilled" && profileRes.value) {
    nextProfile = {
      ...DEFAULT_DIY_PROFILE,
      ...profileRes.value,
      brand: { ...DEFAULT_DIY_PROFILE.brand, ...profileRes.value.brand },
      sidebar: { ...DEFAULT_DIY_PROFILE.sidebar, ...profileRes.value.sidebar },
      overview_widgets:
        Array.isArray(profileRes.value.overview_widgets) &&
        profileRes.value.overview_widgets.length > 0
          ? profileRes.value.overview_widgets
          : DEFAULT_DIY_PROFILE.overview_widgets,
      custom_tokens: profileRes.value.custom_tokens ?? {},
    };
    setDiyProfile(nextProfile);
    if (nextProfile.active_skin && /^[a-z0-9_-]{1,64}$/.test(nextProfile.active_skin)) {
      nextSkin = nextProfile.active_skin;
      setSkinSignal(nextSkin);
    }
  }

  if (pluginsRes.status === "fulfilled" && Array.isArray(pluginsRes.value.plugins)) {
    setDiyUiPlugins(pluginsRes.value.plugins);
  }

  setDiyHydrated(true);
  applyDiyDom(nextSkin, mode(), nextProfile, nextSkins);
}

export async function triggerDiyReload(signal?: AbortSignal) {
  const result = await reloadDiy(signal);
  setDiyGeneration(result.generation);
  await hydrateDiy(signal);
  return result;
}

export function startDiyRuntime(): () => void {
  const controller = new AbortController();
  void hydrateDiy(controller.signal);
  const stopEvents = subscribeDiyEvents(
    (event) => {
      if (event.generation > 0) setDiyGeneration(event.generation);
      void hydrateDiy(controller.signal);
    },
    (status) => setDiyEventStatus(status),
  );
  return () => {
    controller.abort();
    stopEvents();
  };
}
