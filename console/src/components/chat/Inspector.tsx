import { X } from "lucide";
import { createSignal, Show } from "solid-js";
import { t } from "../../i18n";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";
import type { Artifact } from "./MarkdownAst";
import { OwnerFiles } from "./OwnerFiles";

export function Inspector(props: {
  artifact?: Artifact;
  onClose: () => void;
  onInsert: (path: string) => void;
}) {
  const [files, setFiles] = createSignal(false);

  return (
    <aside class="flex min-h-0 w-full shrink-0 flex-col gap-3 border-s border-line bg-card/85 p-4 sm:w-80">
      <header class="flex items-center justify-between">
        <h2 class="text-[0.9375rem] font-semibold text-primary">{t("chat.canvas")}</h2>
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={props.onClose}
          class="inline-flex h-7 w-7 items-center justify-center rounded-lg text-secondary hover:bg-subtle hover:text-primary"
        >
          <Icon icon={X} size={15} />
        </button>
      </header>

      <div class="prx-segmented w-full">
        <button
          type="button"
          class="prx-segment flex-1"
          aria-pressed={!files() ? "true" : "false"}
          onClick={() => setFiles(false)}
        >
          {t("chat.canvas")}
        </button>
        <button
          type="button"
          class="prx-segment flex-1"
          aria-pressed={files() ? "true" : "false"}
          onClick={() => setFiles(true)}
        >
          {t("chat.files")}
        </button>
      </div>

      <Show when={files()}>
        <OwnerFiles onInsert={props.onInsert} />
      </Show>

      <Show when={!files()}>
        <Show
          when={props.artifact}
          fallback={<p class="py-8 text-center text-sm text-secondary">{t("common.empty")}</p>}
        >
          {(artifact) => (
            <>
              <span class="self-start rounded-full bg-subtle px-2.5 py-0.5 font-mono text-[0.72rem] text-secondary">
                <bdi>{artifact().language || "text"}</bdi>
              </span>
              <Show when={["html", "svg"].includes(artifact().language.toLowerCase())}>
                <iframe
                  title={t("chat.preview")}
                  sandbox="allow-scripts"
                  srcdoc={`<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'">${artifact().text}`}
                  class="min-h-48 w-full rounded-xl border border-line bg-bg"
                />
              </Show>
              <pre class="min-h-0 flex-1 overflow-auto whitespace-pre-wrap break-words rounded-xl bg-subtle p-3 text-xs leading-relaxed">
                {artifact().text}
              </pre>
              <div class="flex gap-2">
                <Button
                  variant="secondary"
                  class="flex-1"
                  onClick={() =>
                    void navigator.clipboard.writeText(artifact().text).catch(() => {})
                  }
                >
                  {t("chat.copy")}
                </Button>
                <Button
                  variant="secondary"
                  class="flex-1"
                  onClick={() => {
                    const url = URL.createObjectURL(
                      new Blob([artifact().text], { type: "text/plain" }),
                    );
                    const a = document.createElement("a");
                    a.href = url;
                    a.download = "artifact.txt";
                    a.click();
                    setTimeout(() => URL.revokeObjectURL(url), 1000);
                  }}
                >
                  {t("chat.download")}
                </Button>
              </div>
            </>
          )}
        </Show>
      </Show>
    </aside>
  );
}
