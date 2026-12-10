import { toast } from "../components/ui/toast";
import { emitChatDraftInsert, getThemeSnapshot, subscribeThemeChanges } from "../diy/store";
import { isRtl, locale } from "../i18n";
import { get } from "../lib/api";
import { getPluginKv, setPluginKv, type UiPlugin } from "../lib/diy-api";
import { agents, cost, sessions, status } from "../lib/store";

export const PRX_RPC_VERSION = "1.0";

const SAFE_ENTRY_URL_RE = /^\/console-assets\/ui-plugins\/[a-z0-9_-]+\/[a-zA-Z0-9._/-]+$/;

export function isSafePluginEntryUrl(url: string): boolean {
  return SAFE_ENTRY_URL_RE.test(url) && !url.includes("..");
}

interface RpcRequest {
  prx_rpc: "1.0";
  id: string;
  method: string;
  params?: Record<string, unknown>;
}

export interface BridgeCallbacks {
  navigate?: (path: string) => void;
  context?: Record<string, unknown>;
}

function hasPermission(plugin: UiPlugin, method: string): boolean {
  const perms = new Set(plugin.permissions);
  switch (method) {
    case "ui:theme":
      return perms.has("ui:theme");
    case "ui:i18n":
      return perms.has("ui:i18n");
    case "ui:toast":
      return perms.has("ui:toast");
    case "ui:navigate":
      return perms.has("ui:navigate");
    case "read:status":
      return perms.has("read:status");
    case "read:cost":
      return perms.has("read:cost");
    case "read:sessions":
      return perms.has("read:sessions");
    case "read:agents":
      return perms.has("read:agents");
    case "read:xin":
      return perms.has("read:xin");
    case "chat:insertDraft":
      return perms.has("chat:insertDraft");
    case "storage:get":
      return perms.has("storage:plugin") || perms.has("storage:get");
    case "storage:set":
      return perms.has("storage:plugin") || perms.has("storage:set");
    default:
      return false;
  }
}

function postToGuest(iframe: HTMLIFrameElement, payload: Record<string, unknown>) {
  // Sandboxed iframes run in an opaque origin;
  // we post strictly to the owned contentWindow reference and never transmit credentials.
  iframe.contentWindow?.postMessage(payload, "*");
}

export function pushThemeEvent(iframe: HTMLIFrameElement, plugin: UiPlugin): void {
  if (!plugin.permissions.includes("ui:theme")) return;
  postToGuest(iframe, {
    prx_rpc: PRX_RPC_VERSION,
    event: "theme_changed",
    data: getThemeSnapshot(),
  });
}

export function pushLocaleEvent(iframe: HTMLIFrameElement, plugin: UiPlugin): void {
  if (!plugin.permissions.includes("ui:i18n")) return;
  const activeLocale = locale();
  postToGuest(iframe, {
    prx_rpc: PRX_RPC_VERSION,
    event: "locale_changed",
    data: {
      locale: activeLocale,
      dir: isRtl(activeLocale) ? "rtl" : "ltr",
    },
  });
}

async function dispatchMethod(
  plugin: UiPlugin,
  method: string,
  params: Record<string, unknown>,
  callbacks: BridgeCallbacks,
  signal: AbortSignal,
): Promise<unknown> {
  switch (method) {
    case "ui:theme":
      return getThemeSnapshot();
    case "ui:i18n": {
      const code = locale();
      return { locale: code, dir: isRtl(code) ? "rtl" : "ltr" };
    }
    case "ui:toast": {
      const rawMessage =
        typeof params.message === "string"
          ? params.message
          : typeof params.text === "string"
            ? params.text
            : "";
      const clean = rawMessage.trim().slice(0, 240);
      if (!clean) throw new Error("Toast message must be a non-empty string");
      const tone =
        params.tone === "success" || params.tone === "danger" || params.tone === "neutral"
          ? params.tone
          : "neutral";
      toast(clean, tone);
      return { ok: true };
    }
    case "ui:navigate": {
      const path = typeof params.path === "string" ? params.path.trim() : "";
      if (!path.startsWith("/") || path.startsWith("//") || path.includes("\\")) {
        throw new Error("Navigation target must be an internal console path");
      }
      callbacks.navigate?.(path);
      return { ok: true, path };
    }
    case "read:status":
      return status.state().value ?? (await get("/api/status", signal));
    case "read:cost":
      return cost.state().value ?? (await get("/api/cost?window=today", signal));
    case "read:sessions":
      return sessions.state().value ?? (await get("/api/sessions", signal));
    case "read:agents":
      return agents.state().value ?? (await get("/api/agents", signal));
    case "read:xin": {
      const [goals, tasks] = await Promise.all([
        get<unknown>("/api/xin/goals", signal),
        get<unknown>("/api/xin/tasks", signal),
      ]);
      return { goals, tasks };
    }
    case "chat:insertDraft": {
      const text = typeof params.text === "string" ? params.text.slice(0, 16384) : "";
      if (!text.trim()) throw new Error("Draft text must be non-empty");
      emitChatDraftInsert(text);
      return { ok: true };
    }
    case "storage:get": {
      const kv = await getPluginKv(plugin.id, signal);
      if (typeof params.key === "string" && params.key.length > 0) {
        return {
          key: params.key,
          value: Object.hasOwn(kv.entries, params.key) ? kv.entries[params.key] : null,
          entries: kv.entries,
          bytes: kv.bytes,
          limit_bytes: kv.limit_bytes,
        };
      }
      return kv;
    }
    case "storage:set": {
      if (params.entries && typeof params.entries === "object" && !Array.isArray(params.entries)) {
        const updated = await setPluginKv(
          plugin.id,
          params.entries as Record<string, unknown>,
          signal,
        );
        return { ok: true, ...updated };
      }
      if (typeof params.key === "string" && params.key.length > 0) {
        const current = await getPluginKv(plugin.id, signal);
        const nextEntries: Record<string, unknown> = { ...current.entries };
        if (params.value === undefined) {
          delete nextEntries[params.key];
        } else {
          nextEntries[params.key] = params.value;
        }
        const updated = await setPluginKv(plugin.id, nextEntries, signal);
        return { ok: true, ...updated };
      }
      throw new Error("storage:set requires either { key, value } or { entries }");
    }
    default:
      throw new Error(`Unsupported RPC method: ${method}`);
  }
}

export function attachSandboxBridge(
  iframe: HTMLIFrameElement,
  plugin: UiPlugin,
  callbacks: BridgeCallbacks = {},
): () => void {
  const controller = new AbortController();

  const onMessage = (event: MessageEvent) => {
    if (event.source !== iframe.contentWindow) return;
    const data = event.data as Partial<RpcRequest> | null;
    if (!data || typeof data !== "object") return;
    if (data.prx_rpc !== PRX_RPC_VERSION) return;
    if (typeof data.id !== "string" || typeof data.method !== "string") return;

    const reqId = data.id;
    const method = data.method;
    const params =
      data.params && typeof data.params === "object" && !Array.isArray(data.params)
        ? (data.params as Record<string, unknown>)
        : {};

    if (!hasPermission(plugin, method)) {
      postToGuest(iframe, {
        prx_rpc: PRX_RPC_VERSION,
        id: reqId,
        error: {
          code: "permission_denied",
          message: `Plugin ${plugin.id} does not declare permission for ${method}`,
        },
      });
      return;
    }

    void dispatchMethod(plugin, method, params, callbacks, controller.signal)
      .then((result) => {
        if (controller.signal.aborted) return;
        postToGuest(iframe, {
          prx_rpc: PRX_RPC_VERSION,
          id: reqId,
          result,
        });
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        const message = error instanceof Error ? error.message : "RPC execution failed";
        postToGuest(iframe, {
          prx_rpc: PRX_RPC_VERSION,
          id: reqId,
          error: { code: "rpc_error", message },
        });
      });
  };

  window.addEventListener("message", onMessage);
  const unsubTheme = subscribeThemeChanges(() => {
    pushThemeEvent(iframe, plugin);
  });

  return () => {
    controller.abort();
    window.removeEventListener("message", onMessage);
    unsubTheme();
  };
}
