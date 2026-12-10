export class ApiError extends Error {
  constructor(
    public status: number,
    public reason?: string,
    public details?: Record<string, unknown>,
  ) {
    super(`HTTP ${status}`);
  }
}
const cookieName = "prx_console_token";
let token = "";
export function setToken(value: string) {
  token = value.trim();
  // biome-ignore lint/suspicious/noDocumentCookie: The gateway supports same-origin cookie authentication.
  document.cookie = `${cookieName}=${encodeURIComponent(token)}; Path=/; SameSite=Strict${location.protocol === "https:" ? "; Secure" : ""}${token ? "" : "; Max-Age=0"}`;
}
export function signOut() {
  setToken("");
  location.replace("/sign-in");
}
type ApiPath = `/api/${string}`;
type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
export function get<T>(path: ApiPath, signal?: AbortSignal): Promise<T> {
  return request<T>("GET", path, undefined, signal);
}
export async function getWithHeaders<T>(
  path: ApiPath,
  signal?: AbortSignal,
): Promise<{ data: T; headers: Headers }> {
  const response = await requestResponse("GET", path, undefined, signal);
  return { data: (await response.json()) as T, headers: response.headers };
}
export function post<T>(
  path: ApiPath,
  body?: unknown,
  signal?: AbortSignal,
  headers?: WriteHeaders,
): Promise<T> {
  return request<T>("POST", path, body, signal, headers);
}
export function postForm<T>(path: ApiPath, form: FormData, signal?: AbortSignal): Promise<T> {
  return request<T>("POST", path, form, signal);
}
export function put<T>(
  path: ApiPath,
  body: unknown,
  signal?: AbortSignal,
  headers?: WriteHeaders,
): Promise<T> {
  return request<T>("PUT", path, body, signal, headers);
}
export function patch<T>(path: ApiPath, body: unknown, signal?: AbortSignal): Promise<T> {
  return request<T>("PATCH", path, body, signal);
}
type WriteHeaders = { "If-Match"?: string; "Idempotency-Key"?: string };
export function del<T>(
  path: ApiPath,
  signal?: AbortSignal,
  options?: WriteHeaders | { provider: string; model: string },
): Promise<T> {
  return options && "model" in options
    ? request<T>("DELETE", path, options, signal)
    : request<T>("DELETE", path, undefined, signal, options);
}
function mutationAllowed(method: Method, path: string): boolean {
  const segment = "[^/]+";
  if (method === "POST")
    return (
      path === "/api/sessions" ||
      path === "/api/prompts" ||
      [
        "/api/providers",
        "/api/models",
        "/api/routes",
        "/api/memory/search",
        "/api/memory/recall",
        "/api/memory/store",
        "/api/memory/forget",
        "/api/config",
        "/api/config/plans",
        "/api/config/apply",
        "/api/config/reload",
        "/api/config/rollback",
        "/api/xin/goals",
        "/api/xin/tasks",
        "/api/cron/jobs",
        "/api/hooks",
        "/api/skills/install",
        "/api/skills/lifecycle/rollback",
        "/api/plugins/refresh",
        "/api/plugins/install",
        "/api/plugins/update",
        "/api/console/diy/patch/revert",
        "/api/console/diy/reload",
        "/api/console/diy/bundle/export",
        "/api/console/diy/bundle/import",
        "/api/console/skins/install",
        "/api/console/ui-plugins/install",
        "/api/console/market/sources",
        "/api/browser/sessions",
        "/api/connectors/composio/accounts",
      ].includes(path) ||
      new RegExp(`^/api/browser/sessions/${segment}/(takeover|release|navigate)$`).test(path) ||
      new RegExp(`^/api/browser/sessions/${segment}/record/(start|stop|save)$`).test(path) ||
      new RegExp(`^/api/(agents/${segment}/purge|providers/${segment}/test)$`).test(path) ||
      new RegExp(
        `^/api/sessions/${segment}/(message|messages/delete|messages/${segment}/delete|runs/${segment}/(cancel|reply/delete))$`,
      ).test(path) ||
      new RegExp(`^/api/runtime/tasks/${segment}/(message|kill)$`).test(path) ||
      new RegExp(
        `^/api/(chat-sessions/${segment}/assign|channels/${segment}/send|sessions/${segment}/approvals/${segment})$`,
      ).test(path) ||
      new RegExp(
        `^/api/(xin/(goals|tasks)/${segment}/(pause|resume|cancel|run)|xin/steps/${segment}/(retry|skip)|cron/jobs/${segment}/(pause|resume|run)|skills/lifecycle/proposals/${segment}/cancel|plugins/${segment}/(reload|enable|disable))$`,
      ).test(path) ||
      new RegExp(`^/api/jobs/${segment}/cancel$`).test(path)
    );
  if (method === "PUT")
    return (
      [
        "/api/owner-files/write",
        "/api/defaults",
        "/api/models/settings",
        "/api/gateway/targeted-agents",
        "/api/config/secrets",
        "/api/decision-engine/credential",
        "/api/console/diy/profile",
        "/api/console/diy/patch",
      ].includes(path) ||
      new RegExp(
        `^/api/(prompts/${segment}|agents/${segment}|channels/config/${segment}|connectors/${segment}|providers/${segment}/credential|config/files/${segment}|hooks/${segment}|console/ui-plugins/${segment}/kv)$`,
      ).test(path)
    );
  if (method === "PATCH")
    return (
      new RegExp(`^/api/skills/${segment}/toggle$`).test(path) ||
      new RegExp(`^/api/console/ui-plugins/${segment}/toggle$`).test(path) ||
      path === "/api/models" ||
      new RegExp(`^/api/(providers|routes)/${segment}$`).test(path)
    );
  if (method === "DELETE")
    return (
      new RegExp(
        `^/api/(chat-sessions/${segment}|browser/sessions/${segment}(/record)?|connectors/${segment}|sessions/${segment}/approvals/${segment}|xin/(goals|tasks)/${segment}|cron/jobs/${segment}|hooks/${segment}|skills/${segment}|plugins/${segment}|console/skins/${segment}|console/ui-plugins/${segment})$`,
      ).test(path) ||
      path === "/api/owner-files" ||
      path === "/api/models" ||
      new RegExp(
        `^/api/(agents/${segment}|channels/config/${segment}|providers/${segment}(/credential)?|routes/${segment})$`,
      ).test(path) ||
      new RegExp(`^/api/(prompts/${segment}|sessions/${segment}/agents/${segment}/history)$`).test(
        path,
      )
    );
  return method === "GET";
}
async function request<T>(
  method: Method,
  path: ApiPath,
  body?: unknown,
  signal?: AbortSignal,
  writeHeaders?: WriteHeaders,
): Promise<T> {
  const response = await requestResponse(method, path, body, signal, writeHeaders);
  return (response.status === 204 ? undefined : await response.json()) as T;
}
async function requestResponse(
  method: Method,
  path: ApiPath,
  body?: unknown,
  signal?: AbortSignal,
  writeHeaders?: WriteHeaders,
): Promise<Response> {
  const url = new URL(path, location.origin);
  if (
    !path.startsWith("/api/") ||
    url.origin !== location.origin ||
    !url.pathname.startsWith("/api/") ||
    path.includes("\\")
  )
    throw new Error("Invalid API path");
  if (!mutationAllowed(method, url.pathname)) throw new Error("Invalid API mutation");
  const isFormData = typeof FormData !== "undefined" && body instanceof FormData;
  const response = await fetch(url, {
    method,
    body: body === undefined ? undefined : isFormData ? body : JSON.stringify(body),
    redirect: "error",
    signal,
    credentials: "same-origin",
    cache: "no-store",
    headers: {
      ...(writeHeaders?.["If-Match"] ? { "If-Match": writeHeaders["If-Match"] } : {}),
      ...(writeHeaders?.["Idempotency-Key"]
        ? { "Idempotency-Key": writeHeaders["Idempotency-Key"] }
        : {}),
      ...(body === undefined || isFormData ? {} : { "Content-Type": "application/json" }),
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
    },
  });
  if (response.status === 401 && location.pathname !== "/sign-in") signOut();
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    const reason =
      typeof body?.reason === "string"
        ? body.reason
        : typeof body?.error === "string"
          ? body.error
          : typeof body?.error?.message === "string"
            ? body.error.message
            : typeof body?.error?.code === "string"
              ? body.error.code
              : undefined;
    const details =
      response.status === 428 || response.status === 409
        ? Object.fromEntries(
            ["plan", "revision", "required", "current_revision", "undoes", "risk_reasons"]
              .filter((key) => body && Object.hasOwn(body, key))
              .map((key) => [key, body[key]]),
          )
        : undefined;
    throw new ApiError(response.status, reason, details);
  }
  return response;
}

export type BrowserSessionState = "ai_control" | "takeover_requested" | "human_control" | "closed";

export type BrowserSessionSummary = {
  id: string;
  profile: string;
  state: BrowserSessionState;
  reason?: string | null;
  url: string;
  title: string;
  viewport_width: number;
  viewport_height: number;
  viewer_count: number;
  created_at: string;
  updated_at: string;
  requested_at?: string | null;
  external_cdp: boolean;
  recording?: boolean;
  recorded_steps?: number;
};

export type CreateBrowserSessionRequest = {
  profile?: string;
  start_url?: string;
  viewport_width?: number;
  viewport_height?: number;
};

export type BrowserNavigateRequest = {
  url?: string;
  action?: "back" | "forward" | "reload";
};

export function listBrowserSessions(signal?: AbortSignal) {
  return get<{ sessions: BrowserSessionSummary[] }>("/api/browser/sessions", signal);
}

export function createBrowserSession(body: CreateBrowserSessionRequest = {}, signal?: AbortSignal) {
  return post<{ session: BrowserSessionSummary }>("/api/browser/sessions", body, signal);
}

export function getBrowserSession(id: string, signal?: AbortSignal) {
  return get<{ session: BrowserSessionSummary }>(
    `/api/browser/sessions/${encodeURIComponent(id)}`,
    signal,
  );
}

export function takeoverBrowserSession(id: string, signal?: AbortSignal) {
  return post<{ session: BrowserSessionSummary }>(
    `/api/browser/sessions/${encodeURIComponent(id)}/takeover`,
    {},
    signal,
  );
}

export function releaseBrowserSession(id: string, signal?: AbortSignal) {
  return post<{ session: BrowserSessionSummary }>(
    `/api/browser/sessions/${encodeURIComponent(id)}/release`,
    {},
    signal,
  );
}

export function navigateBrowserSession(
  id: string,
  body: BrowserNavigateRequest,
  signal?: AbortSignal,
) {
  return post<{ session: BrowserSessionSummary }>(
    `/api/browser/sessions/${encodeURIComponent(id)}/navigate`,
    body,
    signal,
  );
}

export function deleteBrowserSession(id: string, signal?: AbortSignal) {
  return del<{ deleted: true }>(`/api/browser/sessions/${encodeURIComponent(id)}`, signal);
}

export type RecordedElement = {
  tag: string;
  selector?: string | null;
  label?: string | null;
  input_type?: string | null;
  is_sensitive: boolean;
};

export type RecordedActionKind =
  | "navigate"
  | "click"
  | "type"
  | "press_key"
  | "scroll"
  | "back"
  | "forward"
  | "reload";

export type RecordedAction = {
  seq: number;
  timestamp: string;
  kind: RecordedActionKind;
  url?: string | null;
  x?: number | null;
  y?: number | null;
  text?: string | null;
  key?: string | null;
  redacted: boolean;
  element?: RecordedElement | null;
  summary: string;
};

export type RecordingSnapshot = {
  session_id: string;
  recording: boolean;
  started_at?: string | null;
  stopped_at?: string | null;
  start_url?: string | null;
  steps: RecordedAction[];
  draft_markdown: string;
};

export type SaveRecordingRequest = {
  name: string;
  description: string;
  markdown?: string;
  overwrite?: boolean;
};

export type SaveRecordingResponse = {
  saved: boolean;
  name: string;
  path: string;
  markdown: string;
};

export function getBrowserRecording(id: string, signal?: AbortSignal) {
  return get<{ recording: RecordingSnapshot }>(
    `/api/browser/sessions/${encodeURIComponent(id)}/record`,
    signal,
  );
}

export function startBrowserRecording(id: string, signal?: AbortSignal) {
  return post<{ session: BrowserSessionSummary; recording: RecordingSnapshot }>(
    `/api/browser/sessions/${encodeURIComponent(id)}/record/start`,
    {},
    signal,
  );
}

export function stopBrowserRecording(id: string, signal?: AbortSignal) {
  return post<{ session: BrowserSessionSummary; recording: RecordingSnapshot }>(
    `/api/browser/sessions/${encodeURIComponent(id)}/record/stop`,
    {},
    signal,
  );
}

export function clearBrowserRecording(id: string, signal?: AbortSignal) {
  return del<{ recording: RecordingSnapshot }>(
    `/api/browser/sessions/${encodeURIComponent(id)}/record`,
    signal,
  );
}

export function saveBrowserRecording(id: string, body: SaveRecordingRequest, signal?: AbortSignal) {
  return post<SaveRecordingResponse>(
    `/api/browser/sessions/${encodeURIComponent(id)}/record/save`,
    body,
    signal,
  );
}

export type ConnectorFieldSpec = {
  key: string;
  label: string;
  placeholder?: string | null;
  required: boolean;
  secret: boolean;
  kind: "text" | "password" | "url" | "select";
  target: "env" | "header" | "url" | "arg" | "composio_key" | "composio_entity";
  target_key?: string | null;
  options?: string[];
};

export type ConnectorCategory =
  | "oauth_hub"
  | "dev"
  | "productivity"
  | "communication"
  | "data"
  | "custom";

export type ConnectorSpecSummary = {
  id: string;
  name: string;
  category: ConnectorCategory;
  description: string;
  transport: "composio" | "stdio" | "http";
  configured: boolean;
  connected: boolean;
  runtime_status: string;
  runtime_error?: string | null;
  tool_count: number;
  oauth_supported: boolean;
  docs_url?: string | null;
  setup_steps: string[];
  fields: ConnectorFieldSpec[];
  values: Record<string, string>;
  secrets_set: Record<string, boolean>;
  is_custom: boolean;
};

export type ConnectorsListResponse = {
  revision: string;
  restart_required: boolean;
  composio: {
    configured: boolean;
    entity_id: string;
    api_key_set: boolean;
  };
  connectors: ConnectorSpecSummary[];
};

export type SaveConnectorRequest = {
  values?: Record<string, string>;
  secrets?: Record<string, string>;
  custom?: {
    transport: "stdio" | "http";
    command?: string;
    args?: string[];
    url?: string;
  };
};

export type SaveConnectorResponse = {
  revision: string;
  restart_required: boolean;
  connector: ConnectorSpecSummary;
};

export type DeleteConnectorResponse = {
  revision: string;
  restart_required: boolean;
  deleted: boolean;
};

export type ComposioAccountSummary = {
  id: string;
  app: string;
  status: string;
};

export type ComposioAccountsResponse = {
  ok: boolean;
  accounts: ComposioAccountSummary[];
  error?: string | null;
};

export function listConnectors(signal?: AbortSignal) {
  return get<ConnectorsListResponse>("/api/connectors", signal);
}

export function saveConnector(
  id: string,
  body: SaveConnectorRequest,
  revision?: string,
  signal?: AbortSignal,
) {
  return put<SaveConnectorResponse>(
    `/api/connectors/${encodeURIComponent(id)}`,
    body,
    signal,
    revision ? { "If-Match": revision } : undefined,
  );
}

export function deleteConnector(id: string, revision?: string, signal?: AbortSignal) {
  return del<DeleteConnectorResponse>(
    `/api/connectors/${encodeURIComponent(id)}`,
    signal,
    revision ? { "If-Match": revision } : undefined,
  );
}

export function probeComposioAccounts(signal?: AbortSignal) {
  return post<ComposioAccountsResponse>("/api/connectors/composio/accounts", {}, signal);
}

export type OsPermissionStatus = "granted" | "denied" | "unknown" | "unsupported";

export type OsPermissionCheck = {
  id: string;
  label: string;
  status: OsPermissionStatus;
  detail: string;
  remediation?: string | null;
  settings_uri?: string | null;
};

export type OsPermissionsReport = {
  os: string;
  arch: string;
  session_kind: string;
  gui_ready: boolean;
  autonomous_ready: boolean;
  checks: OsPermissionCheck[];
};

export function getSystemPermissions(signal?: AbortSignal) {
  return get<OsPermissionsReport>("/api/system/permissions", signal);
}
