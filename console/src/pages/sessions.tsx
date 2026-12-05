import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, post } from "../lib/api";
import type { SessionSummary } from "../lib/store";

const label = (key: string) => t(`control.${key}` as MessageKey);
type Message = {
  role: string;
  content: string;
  timestamp: string;
  message_id: string | null;
  agent?: string;
};
export function Sessions() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [rows, setRows] = createSignal<SessionSummary[]>([]);
  const [query, setQuery] = createSignal("");
  const [filter, setFilter] = createSignal("");
  const [offset, setOffset] = createSignal(0);
  const [busy, setBusy] = createSignal(true);
  const [error, setError] = createSignal<unknown>();
  const [selected, setSelected] = createSignal("");
  const [selectedChannel, setSelectedChannel] = createSignal("");
  const [messages, setMessages] = createSignal<Message[]>([]);
  const [previewBusy, setPreviewBusy] = createSignal(false);
  let revision = 0;
  const refresh = async (start: number) => {
    setBusy(true);
    setError(undefined);
    try {
      const next = await get<SessionSummary[]>(
        `/api/sessions?limit=50&offset=${start}`,
        controller.signal,
      );
      setRows(next);
      setOffset(start);
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  const preview = async (id: string, channel: string) => {
    const current = ++revision;
    setSelected(id);
    setSelectedChannel(channel);
    setMessages([]);
    setPreviewBusy(true);
    setError(undefined);
    try {
      const next = await get<Message[]>(
        `/api/sessions/${encodeURIComponent(id)}/messages`,
        controller.signal,
      );
      if (revision === current) setMessages(next);
    } catch (cause) {
      if (revision === current && !controller.signal.aborted) setError(cause);
    } finally {
      if (revision === current) setPreviewBusy(false);
    }
  };
  const removeMessage = async (id: string, messageId: string, channel: string) => {
    if (!window.confirm(label("deleteConfirm"))) return;
    setPreviewBusy(true);
    try {
      await post(
        `/api/sessions/${encodeURIComponent(id)}/messages/${encodeURIComponent(messageId)}/delete`,
        {},
        controller.signal,
      );
      await preview(id, channel);
      await refresh(offset());
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setPreviewBusy(false);
    }
  };
  void refresh(0);
  const filtered = () =>
    rows().filter(
      (row) =>
        (!filter() || row.status === filter()) &&
        `${row.session_id} ${row.sender} ${row.channel} ${row.last_message_preview ?? ""}`
          .toLowerCase()
          .includes(query().toLowerCase()),
    );
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("sessionNote")}</p>
      <div class="flex flex-wrap gap-2">
        <Input
          aria-label={label("searchPage")}
          placeholder={label("searchPage")}
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
        <select
          class="prx-input"
          aria-label={label("status")}
          value={filter()}
          onChange={(e) => setFilter(e.currentTarget.value)}
        >
          <option value="">{label("all")}</option>
          <For each={["active", "pending", "empty"]}>
            {(s) => <option value={s}>{label(s)}</option>}
          </For>
        </select>
        <Button disabled={busy()} onClick={() => void refresh(offset())}>
          {label("refresh")}
        </Button>
      </div>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <div class="grid gap-4 lg:grid-cols-2">
        <Card class="flex flex-col gap-3">
          <For each={filtered()} fallback={<EmptyState />}>
            {(row) => (
              <div class="border-b border-line pb-3 break-all">
                <p class="font-medium">
                  <bdi>{row.sender}</bdi> · <bdi>{row.channel}</bdi> · {label(row.status)}
                </p>
                <p class="text-secondary text-sm">
                  <bdi>{row.session_id}</bdi> · <bdi>{row.message_count}</bdi> ·{" "}
                  <bdi>{row.updated_at}</bdi>
                </p>
                <p>
                  <bdi>{row.last_message_preview}</bdi>
                </p>
                <div class="flex flex-wrap gap-2">
                  <Button
                    variant="secondary"
                    onClick={() => void preview(row.session_id, row.channel)}
                  >
                    {label("preview")}
                  </Button>
                  <a
                    class="prx-button prx-button-secondary"
                    href={`/chat/${encodeURIComponent(row.session_id)}`}
                  >
                    {label("openChat")}
                  </a>
                </div>
              </div>
            )}
          </For>
          <div class="flex gap-2">
            <Button
              disabled={busy() || offset() === 0}
              onClick={() => void refresh(Math.max(0, offset() - 50))}
            >
              {label("previous")}
            </Button>
            <Button
              disabled={busy() || rows().length < 50}
              onClick={() => void refresh(offset() + 50)}
            >
              {label("next")}
            </Button>
          </div>
        </Card>
        <Card class="flex flex-col gap-3">
          <h2>{label("preview")}</h2>
          <p class="break-all text-secondary">
            <bdi>{selected()}</bdi>
          </p>
          <Show when={previewBusy()}>
            <LoadingState />
          </Show>
          <For each={messages()} fallback={<EmptyState />}>
            {(message) => (
              <div class="border-b border-line pb-2">
                <p class="text-secondary">
                  <bdi>{message.role}</bdi> · <bdi>{message.timestamp}</bdi>
                </p>
                <p class="whitespace-pre-wrap break-all" dir="auto">
                  {message.content}
                </p>
                <Show
                  when={selectedChannel() === "rf" && message.role === "user" && message.message_id}
                >
                  <Button
                    variant="danger"
                    disabled={previewBusy()}
                    onClick={() => {
                      if (message.message_id)
                        void removeMessage(selected(), message.message_id, selectedChannel());
                    }}
                  >
                    {label("deleteMessage")}
                  </Button>
                </Show>
              </div>
            )}
          </For>
        </Card>
      </div>
    </div>
  );
}
