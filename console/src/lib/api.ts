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
export async function get<T>(path: `/api/${string}`, signal?: AbortSignal): Promise<T> {
  const url = new URL(path, location.origin);
  if (
    !path.startsWith("/api/") ||
    url.origin !== location.origin ||
    !url.pathname.startsWith("/api/") ||
    path.includes("\\")
  )
    throw new Error("Invalid API path");
  const response = await fetch(url, {
    redirect: "error",
    signal,
    credentials: "same-origin",
    cache: "no-store",
    headers: token ? { Authorization: `Bearer ${token}` } : {},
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
  return (await response.json()) as T;
}
