import { toast } from "../components/ui/toast";
import { t } from "../i18n";
import type { A2UiClientAction } from "./a2ui";
import type { ChatDetailLevel } from "./chatTrace";
import {
  openArtifactInDrawer,
  openRightDrawer,
  openSettings,
  type RightDrawerTab,
  type SettingsTab,
  setActiveBrowserSessionId,
  toggleRightDrawer,
} from "./workspace";

const ALLOWED_CONSOLE_PATHS = new Set<string>([
  "/chat",
  "/overview",
  "/agents",
  "/skills",
  "/prompts",
  "/cron",
  "/schedules",
  "/approvals",
  "/logs",
  "/cost",
  "/settings",
  "/config",
  "/market",
  "/diy",
  "/memory",
  "/channels",
  "/mcp",
  "/sessions",
  "/terminals",
  "/runtime",
  "/xin",
  "/hooks",
  "/providers",
  "/models",
  "/routing",
  "/plugins",
  "/changes",
  "/decision-engine",
]);

const ALLOWED_DRAWER_TABS = new Set<RightDrawerTab>([
  "files",
  "changes",
  "terminal",
  "browser",
  "plugins",
]);
const ALLOWED_SETTINGS_TABS = new Set<SettingsTab>([
  "general",
  "appearance",
  "models",
  "permissions",
]);

export type ClientActionDeps = {
  navigate: (path: string) => void;
  setDraft: (text: string) => void;
  setDetailMode: (mode: ChatDetailLevel) => void;
};

export type ClientActionOutcome = {
  executed: boolean;
  summary: string;
};

function asString(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

function normalizeRoutePath(raw: string): string | null {
  const cleaned = raw.trim().split("?")[0]?.split("#")[0] ?? "";
  if (!cleaned.startsWith("/")) return null;
  const trimmed = cleaned.length > 1 ? cleaned.replace(/\/+$/, "") : cleaned;
  return ALLOWED_CONSOLE_PATHS.has(trimmed) ? trimmed : null;
}

export function describeClientAction(action: A2UiClientAction): string {
  const params = action.params;
  switch (action.action) {
    case "open_drawer": {
      const tab = asString(params.tab) || "files";
      return t("chat.uiActionDrawer", { tab });
    }
    case "open_artifact": {
      const title = asString(params.title) || asString(params.language);
      return title ? `${t("chat.uiActionArtifact")}: ${title}` : t("chat.uiActionArtifact");
    }
    case "navigate": {
      const path = asString(params.path) || asString(params.route) || "/";
      return t("chat.uiActionNavigate", { path });
    }
    case "toast":
      return t("chat.uiActionToast");
    case "set_draft":
      return t("chat.uiActionDraft");
    case "copy_text":
      return t("chat.uiActionCopied");
    case "set_detail_mode": {
      const mode = asString(params.mode) || "standard";
      return t("chat.uiActionDetailMode", { mode });
    }
    default:
      return t("chat.uiActionExecuted");
  }
}

export function executeClientAction(
  action: A2UiClientAction,
  deps: ClientActionDeps,
): ClientActionOutcome {
  const params = action.params;

  switch (action.action) {
    case "open_drawer": {
      const rawTab = asString(params.tab).toLowerCase();
      const tab = ALLOWED_DRAWER_TABS.has(rawTab as RightDrawerTab)
        ? (rawTab as RightDrawerTab)
        : undefined;
      if (tab === "browser") {
        const sid = asString(params.session_id) || asString(params.sessionId);
        if (sid) setActiveBrowserSessionId(sid);
      }
      if (params.toggle === true) {
        toggleRightDrawer(tab);
      } else {
        openRightDrawer(tab);
      }
      return { executed: true, summary: describeClientAction(action) };
    }

    case "open_artifact": {
      const content =
        typeof params.content === "string"
          ? params.content
          : typeof params.text === "string"
            ? params.text
            : "";
      if (!content) return { executed: false, summary: describeClientAction(action) };
      const title = asString(params.title);
      const lang = asString(params.language) || "text";
      openArtifactInDrawer({
        language: title ? `${title} · ${lang}` : lang,
        text: content,
      });
      return { executed: true, summary: describeClientAction(action) };
    }

    case "navigate": {
      const rawPath = asString(params.path) || asString(params.route);
      const allowed = normalizeRoutePath(rawPath);
      if (!allowed) return { executed: false, summary: describeClientAction(action) };
      if (allowed === "/settings") {
        const rawTab = asString(params.tab).toLowerCase();
        const tab = ALLOWED_SETTINGS_TABS.has(rawTab as SettingsTab)
          ? (rawTab as SettingsTab)
          : "general";
        openSettings(tab);
      } else if (allowed === "/cron") {
        deps.navigate("/schedules");
      } else {
        deps.navigate(allowed);
      }
      return { executed: true, summary: describeClientAction(action) };
    }

    case "toast": {
      const message = asString(params.message) || asString(params.text);
      if (!message) return { executed: false, summary: describeClientAction(action) };
      const rawTone = asString(params.tone).toLowerCase();
      const tone: "success" | "danger" | "neutral" =
        rawTone === "success" || rawTone === "danger" ? rawTone : "neutral";
      toast(message, tone);
      return { executed: true, summary: describeClientAction(action) };
    }

    case "set_draft": {
      const text = typeof params.text === "string" ? params.text : "";
      deps.setDraft(text);
      return { executed: true, summary: describeClientAction(action) };
    }

    case "copy_text": {
      const text = typeof params.text === "string" ? params.text : "";
      if (!text) return { executed: false, summary: describeClientAction(action) };
      if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
        void navigator.clipboard
          .writeText(text)
          .then(() => toast(t("chat.uiActionCopied"), "success"))
          .catch(() => {});
      }
      return { executed: true, summary: describeClientAction(action) };
    }

    case "set_detail_mode": {
      const mode = asString(params.mode).toLowerCase();
      if (mode === "compact" || mode === "standard" || mode === "detailed") {
        deps.setDetailMode(mode);
        return { executed: true, summary: describeClientAction(action) };
      }
      return { executed: false, summary: describeClientAction(action) };
    }

    default:
      return { executed: false, summary: t("chat.uiActionExecuted") };
  }
}
