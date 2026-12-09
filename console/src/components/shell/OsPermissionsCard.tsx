import { Check, Copy, RefreshCw, ShieldCheck } from "lucide";
import { createSignal, For, onCleanup, Show } from "solid-js";
import { type MessageKey, t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import {
  getSystemPermissions,
  type OsPermissionCheck,
  type OsPermissionStatus,
  type OsPermissionsReport,
} from "../../lib/api";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";
import { EmptyState, TableSkeleton } from "../ui/state";
import { toast } from "../ui/toast";

function statusTone(status: OsPermissionStatus): "success" | "warning" | "neutral" {
  if (status === "granted") return "success";
  if (status === "denied") return "warning";
  return "neutral";
}

function statusLabelKey(status: OsPermissionStatus): MessageKey {
  switch (status) {
    case "granted":
      return "permissions.status.granted";
    case "denied":
      return "permissions.status.denied";
    case "unsupported":
      return "permissions.status.unsupported";
    default:
      return "permissions.status.unknown";
  }
}

export function OsPermissionsCard() {
  const controller = new AbortController();
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => {
    controller.abort();
    clearTimeout(copyTimer);
  });

  const [report, setReport] = createSignal<OsPermissionsReport | undefined>(undefined);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal<unknown>(undefined);
  const [copiedId, setCopiedId] = createSignal<string | null>(null);

  const refresh = async () => {
    setLoading(true);
    setError(undefined);
    try {
      const next = await getSystemPermissions(controller.signal);
      if (!controller.signal.aborted) {
        setReport(next);
      }
    } catch (cause) {
      if (!controller.signal.aborted) {
        setError(cause);
      }
    } finally {
      if (!controller.signal.aborted) {
        setLoading(false);
      }
    }
  };

  void refresh();

  const copyOpenCommand = (check: OsPermissionCheck) => {
    const cmd = `prx permissions open ${check.id}`;
    void navigator.clipboard
      .writeText(cmd)
      .then(() => {
        setCopiedId(check.id);
        clearTimeout(copyTimer);
        copyTimer = setTimeout(() => setCopiedId(null), 1600);
        toast(t("permissions.copiedCmd"), "neutral");
      })
      .catch(() => {});
  };

  return (
    <section class="flex flex-col gap-3 rounded-xl border border-line bg-subtle/30 p-4">
      <div class="flex flex-wrap items-start justify-between gap-2.5">
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2">
            <Icon icon={ShieldCheck} size={16} class="shrink-0 text-accent" />
            <h4 class="text-[0.9rem] font-semibold text-primary">{t("permissions.title")}</h4>
          </div>
          <p class="mt-0.5 text-[0.78rem] leading-relaxed text-secondary">
            {t("permissions.subtitle")}
          </p>
        </div>
        <Button variant="secondary" disabled={loading()} onClick={() => void refresh()}>
          <Icon icon={RefreshCw} size={13} />
          <span>{t("control.refresh")}</span>
        </Button>
      </div>

      <Show when={loading() && !report()}>
        <TableSkeleton rows={3} />
      </Show>

      <Show when={error()}>
        <p role="alert" class="rounded-lg bg-danger/10 px-3 py-2 text-xs text-danger">
          {describeError(error())}
        </p>
      </Show>

      <Show when={report()}>
        {(data) => (
          <>
            <div class="grid gap-2.5 sm:grid-cols-3">
              <div class="prx-metric">
                <div class="text-xs text-secondary">{t("permissions.platform")}</div>
                <div class="mt-1 truncate font-mono text-[0.82rem] font-semibold text-primary">
                  <bdi>
                    {data().os}/{data().arch}
                  </bdi>{" "}
                  · <bdi>{data().session_kind}</bdi>
                </div>
              </div>

              <div class="prx-metric">
                <div class="text-xs text-secondary">{t("permissions.guiReady")}</div>
                <div class="mt-1.5 flex items-center gap-2">
                  <Badge tone={data().gui_ready ? "success" : "neutral"}>
                    {t(data().gui_ready ? "permissions.ready" : "permissions.notReady")}
                  </Badge>
                </div>
              </div>

              <div class="prx-metric">
                <div class="text-xs text-secondary">{t("permissions.autonomousReady")}</div>
                <div class="mt-1.5 flex items-center gap-2">
                  <Badge tone={data().autonomous_ready ? "success" : "warning"}>
                    {t(data().autonomous_ready ? "permissions.ready" : "permissions.notReady")}
                  </Badge>
                </div>
              </div>
            </div>

            <div class="flex flex-col gap-2">
              <For each={data().checks} fallback={<EmptyState text={t("common.empty")} />}>
                {(check) => {
                  const cmd = () => `prx permissions open ${check.id}`;
                  const isCopied = () => copiedId() === check.id;
                  return (
                    <div class="flex flex-col gap-1.5 rounded-xl border border-line/80 bg-card p-3">
                      <div class="flex flex-wrap items-center justify-between gap-2">
                        <div class="flex min-w-0 flex-wrap items-center gap-2">
                          <span class="text-[0.84rem] font-semibold text-primary">
                            <bdi>{check.label}</bdi>
                          </span>
                          <code
                            dir="ltr"
                            class="rounded bg-subtle px-1.5 py-0.5 font-mono text-[0.68rem] text-secondary"
                          >
                            {check.id}
                          </code>
                        </div>
                        <Badge tone={statusTone(check.status)}>
                          {t(statusLabelKey(check.status))}
                        </Badge>
                      </div>

                      <p class="text-[0.78rem] leading-relaxed text-secondary">
                        <bdi>{check.detail}</bdi>
                      </p>

                      <Show when={check.remediation}>
                        {(rem) => (
                          <p class="rounded-lg bg-subtle/65 px-2.5 py-1.5 text-[0.75rem] leading-relaxed text-primary/90">
                            <span class="font-medium text-secondary">
                              {t("permissions.remediation")}:{" "}
                            </span>
                            <bdi>{rem()}</bdi>
                          </p>
                        )}
                      </Show>

                      <Show when={check.settings_uri}>
                        <div class="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                          <span class="text-[0.72rem] text-secondary">
                            {t("permissions.openHint")}:
                          </span>
                          <button
                            type="button"
                            onClick={() => copyOpenCommand(check)}
                            class="inline-flex items-center gap-1.5 rounded-lg border border-line bg-subtle/60 px-2.5 py-1 font-mono text-[0.72rem] text-primary transition-colors hover:border-input-border hover:bg-subtle"
                          >
                            <code dir="ltr">{cmd()}</code>
                            <Icon
                              icon={isCopied() ? Check : Copy}
                              size={12}
                              class={isCopied() ? "text-success" : "text-secondary"}
                            />
                          </button>
                        </div>
                      </Show>
                    </div>
                  );
                }}
              </For>
            </div>
          </>
        )}
      </Show>
    </section>
  );
}
