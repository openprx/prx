import { createSignal, For } from "solid-js";
import { t } from "../../i18n";

type Notice = { id: number; text: string; tone: "success" | "danger" | "neutral" };
const MAX_VISIBLE_TOASTS = 4;
const AUTO_DISMISS_MS = 5000;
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
            <p role={notice.tone === "danger" ? "alert" : "status"}>{notice.text}</p>
            <button
              type="button"
              class="prx-button prx-button-ghost"
              aria-label={t("toast.close")}
              onClick={() => dismiss(notice.id)}
            >
              ×
            </button>
          </div>
        )}
      </For>
    </section>
  );
}
