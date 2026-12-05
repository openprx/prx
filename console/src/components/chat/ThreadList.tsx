import { createSignal, For } from "solid-js";
import { t } from "../../i18n";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
export type Thread = {
  session_id: string;
  channel: string;
  updated_at: string;
  last_message_preview: string;
  status: string;
};
export function ThreadList(props: {
  threads: Thread[];
  current?: string;
  busy: boolean;
  onNew: () => void;
  onSelect: (id: string) => void;
}) {
  const [query, setQuery] = createSignal("");
  const [pins, setPins] = createSignal<string[]>([]);
  const filtered = () =>
    props.threads
      .filter((x) =>
        `${x.session_id} ${x.channel} ${x.last_message_preview}`
          .toLowerCase()
          .includes(query().toLowerCase()),
      )
      .sort(
        (a, b) =>
          Number(pins().includes(b.session_id)) - Number(pins().includes(a.session_id)) ||
          b.updated_at.localeCompare(a.updated_at),
      );
  return (
    <aside class="flex min-h-0 w-full shrink-0 flex-col gap-2 border-e border-line bg-nav p-3 sm:w-60">
      <Button disabled={props.busy} onClick={props.onNew}>
        {t("chat.new")}
      </Button>
      <Input
        aria-label={t("chat.search")}
        placeholder={t("chat.search")}
        value={query()}
        onInput={(e) => setQuery(e.currentTarget.value)}
      />
      <div class="min-h-0 overflow-y-auto">
        <For each={filtered()}>
          {(thread) => (
            <div
              class={`flex items-center rounded-button ${props.current === thread.session_id ? "bg-selected" : ""}`}
            >
              <button
                type="button"
                class="min-w-0 flex-1 p-2 text-start hover:bg-selected"
                onClick={() => props.onSelect(thread.session_id)}
              >
                <bdi class="block truncate font-medium">
                  {thread.last_message_preview || thread.session_id}
                </bdi>
                <bdi class="text-size-caption text-secondary">
                  {thread.channel} · {thread.status}
                </bdi>
              </button>
              <Button
                variant="ghost"
                ariaLabel={t("chat.pin")}
                aria-pressed={pins().includes(thread.session_id) ? "true" : "false"}
                onClick={() =>
                  setPins((p) =>
                    p.includes(thread.session_id)
                      ? p.filter((id) => id !== thread.session_id)
                      : [...p, thread.session_id],
                  )
                }
              >
                {pins().includes(thread.session_id) ? "★" : "☆"}
              </Button>
            </div>
          )}
        </For>
      </div>
    </aside>
  );
}
