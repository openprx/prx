import { createSignal, For } from "solid-js";
import { t } from "../../i18n";

type Notice = { id: number; text: string; tone: "success" | "danger" | "neutral" };
const [notices, setNotices] = createSignal<Notice[]>([]);
let nextId = 0;
function dismiss(id: number) {
  setNotices((items) => items.filter((item) => item.id !== id));
}
export function toast(text: string, tone: Notice["tone"] = "neutral") {
  const id = ++nextId;
  setNotices((items) => [...items, { id, text, tone }]);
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
