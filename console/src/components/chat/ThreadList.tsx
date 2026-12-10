import { Plus, Search } from "lucide";
import { createSignal, For } from "solid-js";
import { t } from "../../i18n";
import { Icon } from "../ui/icon";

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
    <aside class="flex min-h-0 w-full shrink-0 flex-col gap-3 border-e border-line bg-nav/60 p-3 sm:w-64">
      <button
        type="button"
        disabled={props.busy}
        onClick={props.onNew}
        class="inline-flex h-9 w-full items-center justify-center gap-2 rounded-xl border border-line bg-card px-3 text-[0.84rem] font-medium text-primary shadow-[var(--prx-shadow-sm)] transition-colors hover:bg-subtle"
      >
        <Icon icon={Plus} size={15} class="text-accent" />
        <span>{t("chat.new")}</span>
      </button>

      <div class="relative flex items-center">
        <Icon
          icon={Search}
          size={14}
          class="pointer-events-none absolute start-3 text-secondary/75"
        />
        <input
          aria-label={t("chat.search")}
          placeholder={t("chat.search")}
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
          class="prx-input w-full py-1.5 ps-9 text-[0.8125rem]"
        />
      </div>

      <div class="flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto">
        <For each={filtered()}>
          {(thread) => {
            const isActive = () => props.current === thread.session_id;
            const isPinned = () => pins().includes(thread.session_id);
            return (
              <div
                class={`group flex items-center rounded-xl transition-colors ${
                  isActive() ? "bg-card shadow-[0_1px_2px_rgba(0,0,0,0.05)]" : "hover:bg-subtle/80"
                }`}
              >
                <button
                  type="button"
                  class="min-w-0 flex-1 px-2.5 py-2 text-start"
                  onClick={() => props.onSelect(thread.session_id)}
                >
                  <bdi
                    class={`block truncate text-[0.84rem] ${
                      isActive() ? "font-medium text-primary" : "text-primary/90"
                    }`}
                  >
                    {(thread.last_message_preview || thread.session_id)
                      .replace(/^[\s#*-]+/, "")
                      .replace(/[*_`]+/g, "")
                      .trim() || thread.session_id}
                  </bdi>
                  <bdi class="block truncate text-[0.7rem] text-secondary">
                    {thread.channel} · {thread.status}
                  </bdi>
                </button>
                <button
                  type="button"
                  aria-label={t("chat.pin")}
                  aria-pressed={isPinned() ? "true" : "false"}
                  onClick={() =>
                    setPins((p) =>
                      p.includes(thread.session_id)
                        ? p.filter((id) => id !== thread.session_id)
                        : [...p, thread.session_id],
                    )
                  }
                  class={`me-1.5 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-xs transition-opacity hover:bg-subtle ${
                    isPinned()
                      ? "text-accent opacity-100"
                      : "text-secondary opacity-0 group-hover:opacity-100"
                  }`}
                >
                  {isPinned() ? "★" : "☆"}
                </button>
              </div>
            );
          }}
        </For>
      </div>
    </aside>
  );
}
