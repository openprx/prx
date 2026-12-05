import { ApiError } from "../lib/api";
import { t } from "./index";
export function describeError(error: unknown) {
  const status =
    typeof error === "object" && error !== null && "status" in error ? error.status : 0;
  if (error instanceof ApiError && error.reason) return error.reason;
  return t(
    status === 401
      ? "error.auth"
      : status === 403
        ? "error.forbidden"
        : status === 429
          ? "error.rate"
          : "state.loadFailed",
  );
}
