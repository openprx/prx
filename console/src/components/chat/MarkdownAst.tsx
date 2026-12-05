import { For, Show } from "solid-js";
import { t } from "../../i18n";
import { Button } from "../ui/button";

export type Artifact = { language: string; text: string };
type Block =
  | { kind: "heading" | "paragraph" | "quote" | "list"; text: string }
  | { kind: "code"; artifact: Artifact };
function parse(text: string): Block[] {
  const blocks: Block[] = [];
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i] ?? "";
    if (line.startsWith("```")) {
      const language = line.slice(3).trim().toLowerCase();
      const code: string[] = [];
      while (++i < lines.length && !(lines[i] ?? "").startsWith("```")) code.push(lines[i] ?? "");
      blocks.push({ kind: "code", artifact: { language, text: code.join("\n") } });
    } else if (/^#{1,6} /.test(line))
      blocks.push({ kind: "heading", text: line.replace(/^#+ /, "") });
    else if (/^> ?/.test(line)) blocks.push({ kind: "quote", text: line.replace(/^> ?/, "") });
    else if (/^[-*] /.test(line)) blocks.push({ kind: "list", text: line.slice(2) });
    else if (line) blocks.push({ kind: "paragraph", text: line });
  }
  return blocks;
}
function safeLink(value: string) {
  try {
    const url = new URL(value);
    return (url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password
      ? url.href
      : undefined;
  } catch {
    return undefined;
  }
}
function Inline(props: { text: string }) {
  return (
    <For each={props.text.split(/(`[^`\n]+`|\*\*[^*\n]+\*\*|\[[^\]\n]+\]\([^\s)]+\))/g)}>
      {(part) => {
        if (part.startsWith("`") && part.endsWith("`"))
          return <code class="rounded bg-selected px-1">{part.slice(1, -1)}</code>;
        if (part.startsWith("**") && part.endsWith("**"))
          return <strong>{part.slice(2, -2)}</strong>;
        const link = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(part);
        const href = link && safeLink(link[2] ?? "");
        return href && link ? (
          <a class="text-accent underline" href={href} target="_blank" rel="noopener noreferrer">
            {link[1]}
          </a>
        ) : (
          part
        );
      }}
    </For>
  );
}
export function MarkdownAst(props: { text: string; onArtifact: (artifact: Artifact) => void }) {
  return (
    <div class="grid gap-2 break-words">
      <For each={parse(props.text)}>
        {(block) => {
          if (block.kind === "code")
            return (
              <div class="min-w-0 rounded-card border border-line bg-input">
                <div class="flex flex-wrap items-center gap-2 border-b border-line p-2">
                  <bdi class="text-secondary">{block.artifact.language}</bdi>
                  <Button
                    variant="ghost"
                    onClick={() =>
                      void navigator.clipboard.writeText(block.artifact.text).catch(() => {})
                    }
                  >
                    {t("chat.copy")}
                  </Button>
                  <Button variant="secondary" onClick={() => props.onArtifact(block.artifact)}>
                    {t("chat.canvas")}
                  </Button>
                </div>
                <pre class="overflow-x-auto p-3 text-sm">
                  <code>{block.artifact.text}</code>
                </pre>
              </div>
            );
          return (
            <Show
              when={block.kind !== "heading"}
              fallback={
                <h3 class="font-semibold text-size-section">
                  <Inline text={block.text} />
                </h3>
              }
            >
              <Show
                when={block.kind !== "quote"}
                fallback={
                  <blockquote class="border-s-2 border-line ps-3 text-secondary">
                    <Inline text={block.text} />
                  </blockquote>
                }
              >
                <Show
                  when={block.kind !== "list"}
                  fallback={
                    <p class="ps-3">
                      • <Inline text={block.text} />
                    </p>
                  }
                >
                  <p class="whitespace-pre-wrap">
                    <Inline text={block.text} />
                  </p>
                </Show>
              </Show>
            </Show>
          );
        }}
      </For>
    </div>
  );
}
