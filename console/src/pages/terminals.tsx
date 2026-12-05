import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post } from "../lib/api";

const label = (key: string) => t(`control.${key}` as MessageKey);
type Terminal = {
  session_id: string;
  label: string;
  pid: number | null;
  liveness: string;
  queued: number;
  accepted: number;
  delivered: number;
};
type Result = { assignment_id: string; session_label: string; status: string; summary: string };
export function Terminals() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [rows, setRows] = createSignal<Terminal[]>([]);
  const [results, setResults] = createSignal<Result[]>([]);
  const [cursor, setCursor] = createSignal(0);
  const [target, setTarget] = createSignal("");
  const [prompt, setPrompt] = createSignal("");
  const [busy, setBusy] = createSignal(true);
  const [error, setError] = createSignal<unknown>();
  const [notice, setNotice] = createSignal("");
  const refresh = async (after: number) => {
    const [sessions, page] = await Promise.all([
      get<{ sessions: Terminal[] }>("/api/chat-sessions", controller.signal),
      get<{ results: Result[]; next_seq: number }>(
        `/api/chat-sessions/results?after_seq=${after}`,
        controller.signal,
      ),
    ]);
    setRows(sessions.sessions);
    setResults(page.results);
    setCursor(page.next_seq);
  };
  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(undefined);
    setNotice("");
    try {
      await work();
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  void run(() => refresh(0));
  const assign = (id: string, task: string) =>
    void run(async () => {
      await post(
        `/api/chat-sessions/${encodeURIComponent(id)}/assign`,
        { task, disposition: "queue" },
        controller.signal,
      );
      setPrompt("");
      setNotice(label("queued"));
      await refresh(0);
    });
  const disconnect = (id: string) => {
    if (!window.confirm(label("disconnectConfirm"))) return;
    void run(async () => {
      await del(`/api/chat-sessions/${encodeURIComponent(id)}`, controller.signal);
      setTarget("");
      await refresh(0);
    });
  };
  return (
    <div class="flex flex-col gap-4">
      <div class="flex flex-wrap gap-2">
        <Button disabled={busy()} onClick={() => void run(() => refresh(0))}>
          {label("refresh")}
        </Button>
      </div>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={notice()}>
        <p role="status">{notice()}</p>
      </Show>
      <div class="grid gap-3 md:grid-cols-2">
        <For each={rows()} fallback={<EmptyState />}>
          {(row) => (
            <Card class="flex flex-col gap-2">
              <h2>
                <bdi>{row.label}</bdi>
              </h2>
              <p class="break-all text-secondary">
                <bdi>{row.session_id}</bdi> · <bdi>{row.pid ?? "—"}</bdi> ·{" "}
                <bdi>{row.liveness}</bdi>
              </p>
              <p>
                {label("queued")}: {row.queued} · {label("accepted")}: {row.accepted} ·{" "}
                {label("delivered")}: {row.delivered}
              </p>
              <div class="flex gap-2">
                <Button disabled={busy()} onClick={() => setTarget(row.session_id)}>
                  {label("assign")}
                </Button>
                <Button
                  variant="danger"
                  disabled={busy()}
                  onClick={() => disconnect(row.session_id)}
                >
                  {label("disconnect")}
                </Button>
              </div>
            </Card>
          )}
        </For>
      </div>
      <Show when={target()}>
        <Card>
          <form
            class="flex flex-col gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              const task = prompt().trim();
              if (!busy() && task && rows().some((row) => row.session_id === target()))
                assign(target(), task);
            }}
          >
            <h2>
              {label("assign")} · <bdi>{target()}</bdi>
            </h2>
            <label>
              {label("prompt")}
              <textarea
                class="prx-input w-full"
                required
                value={prompt()}
                onInput={(e) => setPrompt(e.currentTarget.value)}
              />
            </label>
            <Button type="submit" disabled={busy()}>
              {label("assign")}
            </Button>
          </form>
        </Card>
      </Show>
      <Card class="flex flex-col gap-2">
        <h2>{label("results")}</h2>
        <For each={results()} fallback={<EmptyState />}>
          {(row) => (
            <div class="border-b border-line pb-2">
              <p>
                <bdi>{row.session_label}</bdi> · <bdi>{row.status}</bdi>
              </p>
              <p class="whitespace-pre-wrap break-all" dir="auto">
                {row.summary}
              </p>
            </div>
          )}
        </For>
        <Button
          disabled={busy() || results().length === 0}
          onClick={() => void run(() => refresh(cursor()))}
        >
          {label("next")}
        </Button>
      </Card>
    </div>
  );
}
