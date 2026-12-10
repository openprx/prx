import { X } from "lucide";
import { createSignal, For } from "solid-js";
import { t } from "../../i18n";
import { Icon } from "./icon";

type Notice = { id: number; text: string; tone: "success" | "danger" | "neutral" };
const MAX_VISIBLE_TOASTS = 3;
const AUTO_DISMISS_MS = 4500;
const [notices, setNotices] = createSignal<Notice[]>([]);
const timers = new Map<number, ReturnType<typeof setTimeout>>();
let nextId = 0;

function dismiss(id: number) {
  const timer = timers.get(id);
  if (timer !== undefined) {
    clearTimeout(timer);
    timers.delete(id);
  }
  setNotices((items) => items.filter((item) => item.id !== id));
}

export function toast(text: string, tone: Notice["tone"] = "neutral") {
  const id = ++nextId;
  setNotices((items) => {
    const next = [...items, { id, text, tone }];
    if (next.length > MAX_VISIBLE_TOASTS) {
      for (const dropped of next.slice(0, next.length - MAX_VISIBLE_TOASTS)) {
        const timer = timers.get(dropped.id);
        if (timer !== undefined) {
          clearTimeout(timer);
          timers.delete(dropped.id);
        }
      }
      return next.slice(next.length - MAX_VISIBLE_TOASTS);
    }
    return next;
  });
  const timer = setTimeout(() => dismiss(id), AUTO_DISMISS_MS);
  timers.set(id, timer);
  return () => dismiss(id);
}

export function ToastRegion() {
  return (
    <section class="prx-toasts" aria-label={t("toast.region")}>
      <For each={notices()}>
        {(notice) => (
          <div class="prx-toast">
            <div class="flex min-w-0 items-center gap-2.5">
              <span
                aria-hidden="true"
                class={`h-2 w-2 shrink-0 rounded-full ${
                  notice.tone === "success"
                    ? "bg-success"
                    : notice.tone === "danger"
                      ? "bg-danger"
                      : "bg-secondary"
                }`}
              />
              <p class="truncate text-primary" role={notice.tone === "danger" ? "alert" : "status"}>
                {notice.text}
              </p>
            </div>
            <button
              type="button"
              class="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-secondary hover:bg-subtle hover:text-primary"
              aria-label={t("toast.close")}
              onClick={() => dismiss(notice.id)}
            >
              <Icon icon={X} size={14} />
            </button>
          </div>
        )}
      </For>
    </section>
  );
}
