import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, post } from "../lib/api";
import { bootstrap } from "../lib/store";

const label = (key: string) => t(`control.${key}` as MessageKey);
type Approval = {
  session_id: string;
  decision_id: string;
  call_id?: string;
  tool: string | null;
  arguments: unknown;
  arguments_redacted: boolean;
  effect: string;
  call_digest: string;
  pending_expires_at: string;
};
export function Approvals() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [rows, setRows] = createSignal<Approval[]>([]);
  const [cursor, setCursor] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(true);
  const [error, setError] = createSignal<unknown>();
  const refresh = async (after: string | null) => {
    const page = await get<{ approvals: Approval[]; next_cursor: string | null }>(
      after
        ? `/api/sessions/approvals?cursor=${encodeURIComponent(after)}`
        : "/api/sessions/approvals",
      controller.signal,
    );
    setRows(page.approvals);
    setCursor(page.next_cursor);
  };
  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(undefined);
    try {
      await work();
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  void run(() => refresh(null));
  const review = (row: Approval, approved: boolean) => {
    const id = row.call_id || row.decision_id;
    if (!id || !row.session_id) return;
    void run(async () => {
      const sessions = await get<{ session_id: string; channel: string }[]>(
        `/api/sessions?search=${encodeURIComponent(row.session_id)}`,
        controller.signal,
      );
      const session = sessions.find((item) => item.session_id === row.session_id);
      if (!session) throw new Error(label("sessionUnknown"));
      await post(
        `/api/sessions/${encodeURIComponent(row.session_id)}/approvals/${encodeURIComponent(id)}`,
        session.channel === "rf" ? { decision: approved ? "approved" : "denied" } : { approved },
        controller.signal,
      );
      await refresh(null);
    });
  };
  return (
    <div class="flex flex-col gap-4">
      <div class="flex flex-wrap gap-2">
        <Button disabled={busy()} onClick={() => void run(() => refresh(null))}>
          {label("refresh")}
        </Button>
      </div>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {error() instanceof Error && (error() as Error).message === label("sessionUnknown")
            ? label("sessionUnknown")
            : describeError(error())}
        </p>
      </Show>
      <Show when={!busy() && !error() && rows().length === 0}>
        <EmptyState
          text={
            bootstrap.state().value?.autonomy.toLowerCase() === "full"
              ? label("fullAutonomy")
              : label("noApprovals")
          }
        />
      </Show>
      <For each={rows()}>
        {(row) => (
          <Card class="flex flex-col gap-2">
            <h2>
              <bdi>{row.tool ?? t("common.unknown")}</bdi> · <bdi>{row.effect}</bdi>
            </h2>
            <p class="break-all">
              <bdi>{row.session_id}</bdi> · <bdi>{row.call_id || row.decision_id}</bdi>
            </p>
            <p class="break-all text-secondary">
              <bdi>{row.call_digest}</bdi>
            </p>
            <p>
              {label("expires")}: <bdi>{row.pending_expires_at}</bdi>
            </p>
            <Show
              when={row.arguments_redacted}
              fallback={
                <pre dir="ltr" class="whitespace-pre-wrap break-all">
                  {JSON.stringify(row.arguments, null, 2)}
                </pre>
              }
            >
              <p>{label("redacted")}</p>
            </Show>
            <div class="flex gap-2">
              <Button
                disabled={busy() || !row.session_id || !(row.call_id || row.decision_id)}
                onClick={() => review(row, true)}
              >
                {label("approve")}
              </Button>
              <Button
                variant="danger"
                disabled={busy() || !row.session_id || !(row.call_id || row.decision_id)}
                onClick={() => review(row, false)}
              >
                {label("deny")}
              </Button>
            </div>
          </Card>
        )}
      </For>
      <Button disabled={busy() || !cursor()} onClick={() => void run(() => refresh(cursor()))}>
        {label("next")}
      </Button>
    </div>
  );
}
