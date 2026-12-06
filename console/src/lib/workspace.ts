import { createSignal } from "solid-js";
import type { Artifact } from "../components/chat/MarkdownAst";

export type RightDrawerTab = "files" | "changes" | "terminal" | "browser" | "plugins";
export type SettingsTab = "general" | "appearance" | "models" | "permissions";

export const SIDEBAR_COLLAPSED = 56;
export const SIDEBAR_MIN = 220;
export const SIDEBAR_MAX = 380;
export const SIDEBAR_DEFAULT = 264;

export const RIGHTBAR_MIN = 300;
export const RIGHTBAR_MAX = 640;
export const RIGHTBAR_BROWSER_MAX = 920;
export const RIGHTBAR_DEFAULT = 396;
export const RIGHTBAR_BROWSER_DEFAULT = 560;

export function rightBarMaxForTab(tab: RightDrawerTab): number {
  return tab === "browser" ? RIGHTBAR_BROWSER_MAX : RIGHTBAR_MAX;
}

export type BrowserTakeoverNotice = {
  sessionId: string;
  reason: string;
  url?: string;
  title?: string;
  state: "takeover_requested" | "human_control";
};

export const [sidebarCollapsed, setSidebarCollapsed] = createSignal(false);
export const [sidebarWidth, setSidebarWidth] = createSignal(SIDEBAR_DEFAULT);
export const [mobileDrawerOpen, setMobileDrawerOpen] = createSignal(false);

export const [rightDrawerOpen, setRightDrawerOpen] = createSignal(false);
export const [rightDrawerTab, setRightDrawerTab] = createSignal<RightDrawerTab>("files");
export const [rightDrawerWidth, setRightDrawerWidth] = createSignal(RIGHTBAR_DEFAULT);
export const [rightDrawerFullscreen, setRightDrawerFullscreen] = createSignal(false);

export const [activeArtifact, setActiveArtifact] = createSignal<Artifact | undefined>(undefined);
export const [activeBrowserSessionId, setActiveBrowserSessionId] = createSignal<string | null>(
  null,
);
export const [browserTakeoverNotice, setBrowserTakeoverNotice] =
  createSignal<BrowserTakeoverNotice | null>(null);

export const [settingsOpen, setSettingsOpen] = createSignal(false);
export const [settingsTab, setSettingsTab] = createSignal<SettingsTab>("general");

export const [commandPaletteOpen, setCommandPaletteOpen] = createSignal(false);
export const [commandQuery, setCommandQuery] = createSignal("");

export function openRightDrawer(tab?: RightDrawerTab) {
  if (tab) setRightDrawerTab(tab);
  setRightDrawerOpen(true);
}

export function toggleRightDrawer(tab?: RightDrawerTab) {
  if (tab && (!rightDrawerOpen() || rightDrawerTab() !== tab)) {
    setRightDrawerTab(tab);
    setRightDrawerOpen(true);
    return;
  }
  setRightDrawerOpen((open) => {
    if (open) setRightDrawerFullscreen(false);
    return !open;
  });
}

export function closeRightDrawer() {
  setRightDrawerOpen(false);
  setRightDrawerFullscreen(false);
}

export function openArtifactInDrawer(artifact: Artifact) {
  setActiveArtifact(artifact);
  setRightDrawerTab("files");
  setRightDrawerOpen(true);
}

export function openBrowserDrawer(sessionId?: string) {
  if (sessionId) setActiveBrowserSessionId(sessionId);
  if (rightDrawerWidth() < RIGHTBAR_BROWSER_DEFAULT) {
    setRightDrawerWidth(RIGHTBAR_BROWSER_DEFAULT);
  }
  setRightDrawerTab("browser");
  setRightDrawerOpen(true);
}

export function openSettings(tab: SettingsTab = "general") {
  setSettingsTab(tab);
  setSettingsOpen(true);
}

export function openCommandPalette() {
  setCommandQuery("");
  setCommandPaletteOpen(true);
}

export function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, Math.round(value)));
}
