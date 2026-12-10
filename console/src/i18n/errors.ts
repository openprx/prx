import { ApiError } from "../lib/api";
import { type MessageKey, t } from "./index";

const codeKeys: Record<string, MessageKey> = {
  unauthorized: "error.auth",
  auth_required: "error.auth",
  invalid_token: "error.auth",
  forbidden: "error.forbidden",
  access_denied: "error.forbidden",
  rate_limited: "error.rate",
  too_many_requests: "error.rate",
  bad_request: "error.badRequest",
  invalid_request: "error.badRequest",
  not_found: "error.notFound",
  conflict: "error.conflict",
  stale_revision: "config.stale",
  precondition_required: "error.precondition",
  internal_error: "error.server",
  service_unavailable: "error.server",
};

function statusKey(status: number): MessageKey {
  if (status === 400 || status === 422) return "error.badRequest";
  if (status === 401) return "error.auth";
  if (status === 403) return "error.forbidden";
  if (status === 404) return "error.notFound";
  if (status === 409) return "error.conflict";
  if (status === 428) return "error.precondition";
  if (status === 429) return "error.rate";
  if (status >= 500) return "error.server";
  return "state.loadFailed";
}

export function describeError(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.reason) {
      const mapped = codeKeys[error.reason.trim().toLowerCase()];
      if (mapped) return t(mapped);
      return error.reason;
    }
    return t(statusKey(error.status));
  }
  if (error instanceof TypeError) {
    return t("error.network");
  }
  const status =
    typeof error === "object" &&
    error !== null &&
    "status" in error &&
    typeof error.status === "number"
      ? error.status
      : 0;
  return t(statusKey(status));
}
