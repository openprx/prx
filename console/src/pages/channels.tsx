import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, post } from "../lib/api";

const label = (key: string) => t(`control.${key}` as MessageKey);
type Channel = { name: string; enabled: boolean; type: string; status: string };
export function Channels() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [rows, setRows] = createSignal<Channel[]>([]);
  const [target, setTarget] = createSignal("");
  const [recipient, setRecipient] = createSignal("");
  const [message, setMessage] = createSignal("");
  const [busy, setBusy] = createSignal(true);
  const [error, setError] = createSignal<unknown>();
  const [notice, setNotice] = createSignal("");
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
  const refresh = () =>
    run(async () => {
      const data = await get<{ channels: Channel[] }>("/api/channels/status", controller.signal);
      setRows(data.channels);
    });
  void refresh();
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("channelNote")}</p>
      <div class="flex flex-wrap gap-2">
        <Button disabled={busy()} onClick={() => void refresh()}>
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
      <div class="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
        <For each={rows()} fallback={<EmptyState />}>
          {(row) => (
            <Card>
              <h2 class="font-semibold">
                <bdi>{row.name}</bdi>
              </h2>
              <p>
                <bdi>{row.type}</bdi> · {label("configured")}
              </p>
              <p>
                <bdi>{row.status}</bdi>
              </p>
            </Card>
          )}
        </For>
      </div>
      <Card>
        <form
          class="flex flex-col gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            const name = target(),
              to = recipient().trim(),
              text = message().trim();
            if (busy() || !to || !text || !rows().some((row) => row.name === name && row.enabled))
              return;
            void run(async () => {
              const result = await post<{ delivered: boolean; detail: string }>(
                `/api/channels/${encodeURIComponent(name)}/send`,
                { recipient: to, message: text },
                controller.signal,
              );
              setNotice(result.delivered ? label("delivered") : result.detail);
              if (result.delivered) setMessage("");
            });
          }}
        >
          <h2>{label("testSend")}</h2>
          <label>
            {t("nav.channels")}
            <select
              required
              class="prx-input w-full"
              value={target()}
              onChange={(e) => setTarget(e.currentTarget.value)}
            >
              <option value="">{label("select")}</option>
              <For each={rows().filter((row) => row.enabled)}>
                {(row) => <option value={row.name}>{row.name}</option>}
              </For>
            </select>
          </label>
          <label for="control-recipient">
            {label("recipient")}
            <Input
              required
              class="w-full"
              id="control-recipient"
              maxlength={512}
              value={recipient()}
              onInput={(e) => setRecipient(e.currentTarget.value)}
            />
          </label>
          <label>
            {label("message")}
            <textarea
              required
              class="prx-input w-full"
              value={message()}
              onInput={(e) => setMessage(e.currentTarget.value)}
            />
          </label>
          <Button type="submit" disabled={busy() || !target()}>
            {label("testSend")}
          </Button>
        </form>
      </Card>
    </div>
  );
}
