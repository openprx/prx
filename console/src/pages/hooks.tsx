import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post, put } from "../lib/api";

type Hook = { id: string; event: string; command: string; url?: string; timeout_ms: number };
const events = [
  "agent_start",
  "agent_end",
  "llm_request",
  "llm_response",
  "tool_call_start",
  "tool_call",
  "turn_complete",
  "error",
];

const l = (key: string) => t(`automation.${key}` as MessageKey);
export function Hooks() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const signal = controller.signal;
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const run = async (fn: () => Promise<unknown>) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    try {
      await fn();
    } catch (cause) {
      if (!signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  const [rows, setRows] = createSignal<Hook[]>([]);
  const load = async () => setRows((await get<{ hooks: Hook[] }>("/api/hooks", signal)).hooks);

  void run(load);
  return (
    <div class="flex flex-col gap-4">
      <Button variant="secondary" disabled={busy()} onClick={() => void run(load)}>
        {l("refresh")}
      </Button>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Card>
        <form
          class="grid gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            const f = e.currentTarget;
            const d = new FormData(f);
            const event = String(d.get("event"));
            const command = String(d.get("command"));
            const timeout_ms = Number(d.get("timeout"));
            void run(async () => {
              await post("/api/hooks", { event, command, timeout_ms }, signal);
              f.reset();
              await load();
            });
          }}
        >
          <h2>{l("create")}</h2>
          <label>
            {l("event")}
            <select name="event" class="prx-input w-full">
              <For each={events}>{(event) => <option>{event}</option>}</For>
            </select>
          </label>
          <label>
            {l("command")}
            <input name="command" class="prx-input w-full" required />
          </label>
          <label>
            {l("timeout")}
            <input
              name="timeout"
              type="number"
              min="1"
              value="2000"
              class="prx-input w-full"
              required
            />
          </label>
          <Button type="submit" disabled={busy()}>
            {l("create")}
          </Button>
        </form>
      </Card>
      <For each={rows()} fallback={<EmptyState />}>
        {(row) => (
          <Card class="grid gap-2">
            <h2>
              <bdi>{row.event}</bdi> · <bdi>{row.id}</bdi>
            </h2>
            <p class="break-all">
              <bdi>{row.command || row.url}</bdi>
            </p>
            <form
              class="flex flex-wrap items-end gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                const timeout_ms = Number(new FormData(e.currentTarget).get("timeout"));
                void run(async () => {
                  await put(`/api/hooks/${encodeURIComponent(row.id)}`, { timeout_ms }, signal);
                  await load();
                });
              }}
            >
              <label>
                {l("timeout")}
                <input
                  name="timeout"
                  type="number"
                  min="1"
                  value={row.timeout_ms}
                  class="prx-input"
                  required
                />
              </label>
              <Button type="submit" disabled={busy()}>
                {l("save")}
              </Button>
            </form>
            <Button
              variant="danger"
              disabled={busy()}
              onClick={() => {
                if (window.confirm(l("confirmRemove")))
                  void run(async () => {
                    await del(`/api/hooks/${encodeURIComponent(row.id)}`, signal);
                    await load();
                  });
              }}
            >
              {l("remove")}
            </Button>
          </Card>
        )}
      </For>
    </div>
  );
}
