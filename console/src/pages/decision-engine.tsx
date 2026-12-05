import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, put } from "../lib/api";

type Section = { title: string; value: unknown };

const l = (key: string) => t(`automation.${key}` as MessageKey);
export function DecisionEngine() {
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
  const [sections, setSections] = createSignal<Section[]>([]);
  const [saved, setSaved] = createSignal(false);
  const load = async () => {
    const [status, backends, analyses, outcomes] = await Promise.all([
      get("/api/decision-engine/status", signal),
      get("/api/decision-engine/backends", signal),
      get("/api/decision-engine/analyses", signal),
      get("/api/decision-engine/outcomes", signal),
    ]);
    setSections([
      { title: "status", value: status },
      { title: "backends", value: backends },
      { title: "analyses", value: analyses },
      { title: "outcomes", value: outcomes },
    ]);
  };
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
      <For each={sections()} fallback={<EmptyState />}>
        {(s) => (
          <Card>
            <h2 class="font-semibold">{l(s.title)}</h2>
            <pre dir="ltr" class="whitespace-pre-wrap break-all">
              {JSON.stringify(s.value, null, 2)}
            </pre>
          </Card>
        )}
      </For>
      <Card>
        <form
          class="grid gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            const form = e.currentTarget;
            const fields = new FormData(form);
            const value = String(fields.get("credential") ?? "");
            const revision = String(fields.get("revision") ?? "").trim();
            form.reset();
            setSaved(false);
            void run(async () => {
              await put(
                "/api/decision-engine/credential",
                { value },
                signal,
                revision ? { "If-Match": revision } : undefined,
              );
              setSaved(true);
              await load();
            });
          }}
        >
          <h2>{l("credential")}</h2>
          <label>
            {l("credential")}
            <input
              class="prx-input w-full"
              type="password"
              name="credential"
              autocomplete="new-password"
              required
            />
          </label>
          <label>
            {l("revision")}
            <input class="prx-input w-full" name="revision" />
          </label>
          <Button type="submit" disabled={busy()}>
            {l("save")}
          </Button>
          <Show when={saved()}>
            <p role="status">{l("saved")}</p>
          </Show>
        </form>
      </Card>
    </div>
  );
}
