import { createSignal, Show } from "solid-js";
import { t } from "../../i18n";
import { Button } from "../ui/button";
import type { Artifact } from "./MarkdownAst";
import { OwnerFiles } from "./OwnerFiles";
export function Inspector(props: {
  artifact?: Artifact;
  onClose: () => void;
  onInsert: (path: string) => void;
}) {
  const [files, setFiles] = createSignal(false);
  return (
    <aside class="flex min-h-0 w-full shrink-0 flex-col gap-3 border-s border-line bg-card p-3 sm:w-80">
      <header class="flex items-center justify-between">
        <h2 class="font-semibold">{t("chat.canvas")}</h2>
        <Button variant="ghost" onClick={props.onClose}>
          {t("common.close")}
        </Button>
      </header>
      <div class="flex gap-2">
        <Button variant="secondary" onClick={() => setFiles(false)}>
          {t("chat.canvas")}
        </Button>
        <Button variant="secondary" onClick={() => setFiles(true)}>
          {t("chat.files")}
        </Button>
      </div>
      <Show when={files()}>
        <OwnerFiles onInsert={props.onInsert} />
      </Show>
      <Show when={!files()}>
        <Show when={props.artifact} fallback={<p class="text-secondary">{t("common.empty")}</p>}>
          {(artifact) => (
            <>
              <bdi>{artifact().language}</bdi>
              <Show when={["html", "svg"].includes(artifact().language.toLowerCase())}>
                <iframe
                  title={t("chat.preview")}
                  sandbox="allow-scripts"
                  srcdoc={`<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'">${artifact().text}`}
                  class="min-h-48 w-full border border-line"
                />
              </Show>
              <Button
                variant="secondary"
                onClick={() => void navigator.clipboard.writeText(artifact().text).catch(() => {})}
              >
                {t("chat.copy")}
              </Button>
              <pre class="min-h-0 overflow-auto whitespace-pre-wrap break-words rounded-card bg-input p-2">
                {artifact().text}
              </pre>
              <Button
                variant="secondary"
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
            </>
          )}
        </Show>
      </Show>
    </aside>
  );
}
