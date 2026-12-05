import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { ApiError, get, post } from "../lib/api";

type RecordRow = {
  id: string;
  created_at: string;
  actor: string;
  status: string;
  plan: string;
  restores?: string;
  reason?: string;
  restart_required: string[];
};
type History = { revision: string | null; records: RecordRow[] };
type RollbackPreview = {
  revision: string;
  plan: string;
  undoes: string;
  required: string;
  risk_reasons: unknown[];
};
const label = (key: string) => t(`changes.${key}` as MessageKey);
export function Changes() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [history, setHistory] = createSignal<History>();
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const [preview, setPreview] = createSignal<{ id: string; data: RollbackPreview }>();
  const [notice, setNotice] = createSignal<unknown>();
  const load = async () => {
    setPreview(undefined);
    setHistory(await get<History>("/api/config/history", controller.signal));
  };
  const run = async (work: () => Promise<void>) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      await work();
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  const rollback = (id: string, base: string, confirm: boolean) => {
    setPreview(undefined);
    void run(async () => {
      try {
        const result = await post(
          "/api/config/rollback",
          { record_id: id, confirm },
          controller.signal,
          { "If-Match": base },
        );
        setNotice(result);
        await load();
      } catch (cause) {
        if (cause instanceof ApiError && cause.status === 428) {
          const data = cause.details as RollbackPreview | undefined;
          if (data?.revision === base && typeof data.plan === "string") {
            setPreview({ id, data });
            return;
          }
        }
        throw cause;
      }
    });
  };
  void run(load);
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("description")}</p>
      <Button
        class="self-start"
        variant="secondary"
        disabled={busy()}
        onClick={() => void run(load)}
      >
        {label("refresh")}
      </Button>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={busy()}>
        <p role="status">{label("busy")}</p>
      </Show>
      <Show when={notice()}>
        <Card>
          <pre dir="ltr" class="whitespace-pre-wrap break-words">
            {JSON.stringify(notice(), null, 2)}
          </pre>
        </Card>
      </Show>
      <Show when={preview()}>
        {(p) => (
          <Card class="flex flex-col gap-3">
            <h2 class="font-semibold">{label("preview")}</h2>
            <p>{label("warning")}</p>
            <pre dir="ltr" class="whitespace-pre-wrap break-words">
              {p().data.plan}
            </pre>
            <details>
              <summary>{label("original")}</summary>
              <pre dir="ltr" class="whitespace-pre-wrap break-words">
                {p().data.undoes}
              </pre>
            </details>
            <pre dir="ltr" class="whitespace-pre-wrap break-words">
              {JSON.stringify(p().data.risk_reasons, null, 2)}
            </pre>
            <Show when={p().data.required !== "confirm"}>
              <p role="alert">
                {label("extraRisk")} (<bdi>{p().data.required}</bdi>)
              </p>
            </Show>
            <div class="flex gap-2">
              <Button
                variant="danger"
                disabled={busy() || p().data.required !== "confirm"}
                onClick={() => rollback(p().id, p().data.revision, true)}
              >
                {label("confirm")}
              </Button>
              <Button variant="secondary" onClick={() => setPreview(undefined)}>
                {label("cancel")}
              </Button>
            </div>
          </Card>
        )}
      </Show>
      <Show when={history()}>
        {(h) => (
          <>
            <p class="break-all text-secondary">
              {label("revision")}: <bdi>{h().revision ?? "—"}</bdi>
            </p>
            <Show when={!h().records.length}>
              <EmptyState />
            </Show>
            <For each={h().records}>
              {(row) => (
                <Card class="flex flex-col gap-2">
                  <h3 class="break-all font-semibold">
                    <bdi>{row.id}</bdi>
                  </h3>
                  <p>
                    <bdi>{row.created_at}</bdi> · <bdi>{row.actor}</bdi> · <bdi>{row.status}</bdi>
                  </p>
                  <Show when={row.restores}>
                    <p>
                      {label("restores")}: <bdi>{row.restores}</bdi>
                    </p>
                  </Show>
                  <Show when={row.reason}>
                    <p dir="auto">{row.reason}</p>
                  </Show>
                  <Show when={row.restart_required.length}>
                    <p>
                      {label("restart")}: <bdi>{row.restart_required.join(", ")}</bdi>
                    </p>
                  </Show>
                  <pre dir="ltr" class="whitespace-pre-wrap break-words">
                    {row.plan}
                  </pre>
                  <Button
                    class="self-start"
                    variant="secondary"
                    disabled={busy() || !h().revision || row.status === "credential_replaced"}
                    onClick={() => {
                      const base = h().revision;
                      if (base) rollback(row.id, base, false);
                    }}
                  >
                    {label("rollback")}
                  </Button>
                </Card>
              )}
            </For>
          </>
        )}
      </Show>
    </div>
  );
}
