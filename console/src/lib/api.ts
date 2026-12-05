export class ApiError extends Error {
  constructor(
    public status: number,
    public reason?: string,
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
type Method = "GET" | "POST" | "PUT" | "DELETE";
export function get<T>(path: ApiPath, signal?: AbortSignal): Promise<T> {
  return request<T>("GET", path, undefined, signal);
}
export function post<T>(path: ApiPath, body?: unknown, signal?: AbortSignal): Promise<T> {
  return request<T>("POST", path, body, signal);
}
export function put<T>(path: ApiPath, body: unknown, signal?: AbortSignal): Promise<T> {
  return request<T>("PUT", path, body, signal);
}
export function del<T>(path: ApiPath, signal?: AbortSignal): Promise<T> {
  return request<T>("DELETE", path, undefined, signal);
}
function mutationAllowed(method: Method, path: string): boolean {
  const segment = "[^/]+";
  if (method === "POST")
    return (
      path === "/api/sessions" ||
      path === "/api/prompts" ||
      new RegExp(
        `^/api/sessions/${segment}/(message|messages/delete|messages/${segment}/delete|runs/${segment}/(cancel|reply/delete))$`,
      ).test(path) ||
      new RegExp(`^/api/runtime/tasks/${segment}/message$`).test(path) ||
      new RegExp(`^/api/jobs/${segment}/cancel$`).test(path)
    );
  if (method === "PUT")
    return path === "/api/owner-files/write" || new RegExp(`^/api/prompts/${segment}$`).test(path);
  if (method === "DELETE")
    return (
      path === "/api/owner-files" ||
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
): Promise<T> {
  const url = new URL(path, location.origin);
  if (
    !path.startsWith("/api/") ||
    url.origin !== location.origin ||
    !url.pathname.startsWith("/api/") ||
    path.includes("\\")
  )
    throw new Error("Invalid API path");
  if (!mutationAllowed(method, url.pathname)) throw new Error("Invalid API mutation");
  const response = await fetch(url, {
    method,
    body: body === undefined ? undefined : JSON.stringify(body),
    redirect: "error",
    signal,
    credentials: "same-origin",
    cache: "no-store",
    headers: {
      ...(body === undefined ? {} : { "Content-Type": "application/json" }),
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
          : undefined;
    throw new ApiError(response.status, reason);
  }
  return (response.status === 204 ? undefined : await response.json()) as T;
}
