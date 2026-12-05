import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get } from "../lib/api";

type Server = {
  name: string;
  url: string;
  status: string;
  last_error: string | null;
  last_refresh_at: string | null;
  usage?: unknown;
  tools: {
    name: string;
    title: string | null;
    description: string;
    annotations: unknown;
    has_output_schema: boolean;
  }[];
};

const l = (key: string) => t(`automation.${key}` as MessageKey);
export function Mcp() {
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
  const [data, setData] = createSignal<{ servers: Server[]; config_error: string | null }>();
  const load = async () => setData(await get("/api/mcp/servers", signal));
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
      <Show when={data()?.config_error}>
        <p role="alert">{data()?.config_error}</p>
      </Show>
      <For each={data()?.servers} fallback={<EmptyState />}>
        {(s) => (
          <Card class="grid gap-2">
            <h2 class="font-semibold">
              <bdi>{s.name}</bdi> · <bdi>{s.status}</bdi>
            </h2>
            <p class="break-all">
              <bdi>{s.url}</bdi>
            </p>
            <p>
              {l("lastRefresh")}: <bdi>{s.last_refresh_at ?? "—"}</bdi>
            </p>
            <Show when={s.last_error}>
              <p role="alert" dir="auto">
                {s.last_error}
              </p>
            </Show>
            <h3>
              {l("tools")} · {s.tools.length}
            </h3>
            <For each={s.tools}>
              {(tool) => (
                <details>
                  <summary>
                    <bdi>{tool.title ?? tool.name}</bdi>
                  </summary>
                  <p>
                    <bdi>{tool.name}</bdi>
                  </p>
                  <p dir="auto">{tool.description}</p>
                  <p>
                    {l("outputSchema")}: {tool.has_output_schema ? l("yes") : l("no")}
                  </p>
                  <pre dir="ltr" class="whitespace-pre-wrap break-all">
                    {JSON.stringify(tool.annotations, null, 2)}
                  </pre>
                </details>
              )}
            </For>
            <Show when={s.usage}>
              <details>
                <summary>{l("usage")}</summary>
                <pre dir="ltr" class="whitespace-pre-wrap break-all">
                  {JSON.stringify(s.usage, null, 2)}
                </pre>
              </details>
            </Show>
          </Card>
        )}
      </For>
    </div>
  );
}
