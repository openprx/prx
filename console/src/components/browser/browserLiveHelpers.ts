import { t } from "../../i18n";
import type { BrowserSessionSummary } from "../../lib/api";
import { browserTakeoverNotice, setBrowserTakeoverNotice } from "../../lib/workspace";

export const DEFAULT_VIEWPORT_WIDTH = 1280;
export const DEFAULT_VIEWPORT_HEIGHT = 800;
export const POINTER_MOVE_INTERVAL_MS = 33;

export function mouseButtonName(button: number): "left" | "middle" | "right" {
  if (button === 1) return "middle";
  if (button === 2) return "right";
  return "left";
}

export function keyModifierMask(e: KeyboardEvent): number {
  let mask = 0;
  if (e.altKey) mask |= 1;
  if (e.ctrlKey) mask |= 2;
  if (e.metaKey) mask |= 4;
  if (e.shiftKey) mask |= 8;
  return mask;
}

export function normalizeUrlInput(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) return trimmed;
  return `https://${trimmed}`;
}

export function mapPointerToViewport(
  canvas: HTMLCanvasElement,
  clientX: number,
  clientY: number,
  viewportWidth: number,
  viewportHeight: number,
): { x: number; y: number } | null {
  const rect = canvas.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0 || viewportWidth <= 0 || viewportHeight <= 0) {
    return null;
  }
  const normX = Math.min(Math.max((clientX - rect.left) / rect.width, 0), 1);
  const normY = Math.min(Math.max((clientY - rect.top) / rect.height, 0), 1);
  return {
    x: Math.round(normX * viewportWidth),
    y: Math.round(normY * viewportHeight),
  };
}

export function sessionOptionLabel(session: BrowserSessionSummary): string {
  const label = session.title.trim() || session.url.trim() || session.id.slice(0, 8);
  const clipped = label.length > 36 ? `${label.slice(0, 35)}…` : label;
  return `${session.profile} · ${clipped}`;
}

export function pickBestSession(list: BrowserSessionSummary[]): BrowserSessionSummary | undefined {
  const open = list.filter((item) => item.state !== "closed");
  return (
    open.find((item) => item.state === "takeover_requested") ??
    open.find((item) => item.state === "human_control") ??
    open[0] ??
    list[0]
  );
}

export function syncTakeoverNoticeFromSession(session: BrowserSessionSummary) {
  if (session.state === "takeover_requested" || session.state === "human_control") {
    setBrowserTakeoverNotice({
      sessionId: session.id,
      reason: session.reason?.trim() || t("browser.takeoverDefaultReason"),
      url: session.url || undefined,
      title: session.title || undefined,
      state: session.state,
    });
    return;
  }
  const currentNotice = browserTakeoverNotice();
  if (currentNotice && currentNotice.sessionId === session.id) {
    setBrowserTakeoverNotice(null);
  }
}
