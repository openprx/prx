import { createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import { del, get, put } from "../../lib/api";
import { Button } from "../ui/button";
import { Input } from "../ui/input";

type Row = { path: string; size: number };
type Preview = { path: string; content: string; truncated: boolean };
export function OwnerFiles(props: { onInsert: (path: string) => void }) {
  const [rows, setRows] = createSignal<Row[]>([]);
  const [path, setPath] = createSignal("");
  const [content, setContent] = createSignal("");
  const [truncated, setTruncated] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  const refresh = async () => setRows(await get<Row[]>("/api/owner-files"));
  async function perform(action: () => Promise<unknown>) {
    if (busy()) return;
    setBusy(true);
    setFailed(false);
    try {
      await action();
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }
  void perform(refresh);
  const clear = () => {
    setPath("");
    setContent("");
    setTruncated(false);
  };
  return (
    <div class="grid gap-2 overflow-auto">
      <div class="flex flex-wrap gap-2">
        <Button disabled={busy()} onClick={() => void perform(refresh)}>
          {t("chat.refresh")}
        </Button>
        <Button disabled={busy()} variant="secondary" onClick={clear}>
          {t("files.new")}
        </Button>
      </div>
      <Show when={failed()}>
        <p role="alert" class="text-danger">
          {t("state.loadFailed")}
        </p>
      </Show>
      <For each={rows()}>
        {(row) => (
          <div class="flex items-center gap-1">
            <button
              type="button"
              disabled={busy()}
              class="min-w-0 flex-1 truncate text-start hover:bg-selected"
              onClick={() =>
                void perform(async () => {
                  const preview = await get<Preview>(
                    `/api/owner-files/read?path=${encodeURIComponent(row.path)}`,
                  );
                  setPath(preview.path);
                  setContent(preview.content);
                  setTruncated(preview.truncated);
                })
              }
            >
              <bdi>{row.path}</bdi>
            </button>
            <Button variant="ghost" onClick={() => props.onInsert(row.path)}>
              {t("files.insert")}
            </Button>
            <Button
              variant="danger"
              disabled={busy()}
              onClick={() => {
                if (confirm(t("files.confirm", { path: row.path })))
                  void perform(async () => {
                    await del(`/api/owner-files?path=${encodeURIComponent(row.path)}`);
                    if (path() === row.path) clear();
                    await refresh();
                  });
              }}
            >
              {t("files.delete")}
            </Button>
          </div>
        )}
      </For>
      <Input
        aria-label={t("files.path")}
        placeholder={t("files.path")}
        value={path()}
        disabled={busy()}
        onInput={(e) => setPath(e.currentTarget.value)}
      />
      <Show when={truncated()}>
        <p class="text-warning">{t("chat.truncated")}</p>
      </Show>
      <textarea
        class="prx-input min-h-32"
        aria-label={t("files.content")}
        value={content()}
        disabled={busy() || truncated()}
        onInput={(e) => setContent(e.currentTarget.value)}
      />
      <Button
        disabled={busy() || truncated() || !path().trim()}
        onClick={() => {
          const target = path();
          const text = content();
          void perform(async () => {
            await put("/api/owner-files/write", { path: target, content: text });
            await refresh();
          });
        }}
      >
        {t("files.save")}
      </Button>
    </div>
  );
}
