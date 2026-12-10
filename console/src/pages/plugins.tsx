import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post } from "../lib/api";

type Plugin = {
  name: string;
  version: string;
  description: string;
  status: unknown;
  capabilities: string[];
  permissions_required: string[];
  permissions_granted: string[];
};
const l = (key: string) => t(`automation.${key}` as MessageKey);
export function Plugins() {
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
  const [data, setData] = createSignal<{ plugins: Plugin[]; generation?: number; note?: string }>();
  const load = async () => setData(await get("/api/plugins", signal));
  const control = (name: string, action: "reload" | "enable" | "disable") =>
    void run(async () => {
      await post(`/api/plugins/${encodeURIComponent(name)}/${action}`, {}, signal);
      await load();
    });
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
      <Show when={data()?.note}>
        <p>{data()?.note}</p>
      </Show>
      <Button
        disabled={busy() || !!data()?.note}
        onClick={() =>
          void run(async () => {
            await post("/api/plugins/refresh", {}, signal);
            await load();
          })
        }
      >
        {l("refreshPlugins")}
      </Button>
      <For each={data()?.plugins} fallback={<EmptyState />}>
        {(p) => (
          <Card class="grid gap-2">
            <h2>
              <bdi>{p.name}</bdi> · <bdi>{p.version}</bdi>
            </h2>
            <p dir="auto">{p.description}</p>
            <p>
              {l("status")}: <bdi>{JSON.stringify(p.status)}</bdi>
            </p>
            <p>
              {l("capabilities")}: <bdi>{p.capabilities.join(", ")}</bdi>
            </p>
            <p>
              {l("requiredPermissions")}: <bdi>{p.permissions_required.join(", ")}</bdi>
            </p>
            <p>
              {l("grantedPermissions")}: <bdi>{p.permissions_granted.join(", ")}</bdi>
            </p>
            <div class="flex flex-wrap gap-2">
              <For each={["reload", "enable", "disable"] as const}>
                {(a) => (
                  <Button disabled={busy()} onClick={() => control(p.name, a)}>
                    {l(a)}
                  </Button>
                )}
              </For>
              <Button
                variant="danger"
                disabled={busy()}
                onClick={() => {
                  if (window.confirm(l("confirmRemove")))
                    void run(async () => {
                      await del(`/api/plugins/${encodeURIComponent(p.name)}`, signal);
                      await load();
                    });
                }}
              >
                {l("remove")}
              </Button>
            </div>
          </Card>
        )}
      </For>
      <Card>
        <form
          class="grid gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            const f = e.currentTarget;
            const d = new FormData(f);
            const body = {
              source: String(d.get("source")),
              sha256: String(d.get("sha256")),
              manifest_sha256: String(d.get("manifest")),
              permissions: String(d.get("permissions"))
                .split(",")
                .map((p) => p.trim())
                .filter(Boolean),
            };
            const update = d.get("operation") === "update";
            if (window.confirm(l("confirmInstall")))
              void run(async () => {
                if (update) await post("/api/plugins/update", body, signal);
                else await post("/api/plugins/install", body, signal);
                f.reset();
                await load();
              });
          }}
        >
          <h2>{l("reviewedPlugin")}</h2>
          <label>
            {l("kind")}
            <select name="operation" class="prx-input w-full">
              <option value="install">{l("install")}</option>
              <option value="update">{l("update")}</option>
            </select>
          </label>
          <label>
            {l("source")}
            <input name="source" class="prx-input w-full" required />
          </label>
          <label>
            SHA-256
            <input name="sha256" pattern="[a-fA-F0-9]{64}" class="prx-input w-full" required />
          </label>
          <label>
            {l("manifestHash")}
            <input name="manifest" pattern="[a-fA-F0-9]{64}" class="prx-input w-full" required />
          </label>
          <label>
            {l("grantedPermissions")}
            <input name="permissions" class="prx-input w-full" />
          </label>
          <Button type="submit" disabled={busy() || !!data()?.note}>
            {l("save")}
          </Button>
        </form>
      </Card>
    </div>
  );
}
