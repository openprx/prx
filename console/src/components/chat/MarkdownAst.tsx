import { For, Show } from "solid-js";
import { t } from "../../i18n";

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
          return (
            <code class="rounded-md bg-subtle px-1.5 py-0.5 text-[0.84em] text-primary">
              {part.slice(1, -1)}
            </code>
          );
        if (part.startsWith("**") && part.endsWith("**"))
          return <strong class="font-semibold">{part.slice(2, -2)}</strong>;
        const link = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(part);
        const href = link && safeLink(link[2] ?? "");
        return href && link ? (
          <a
            class="text-accent underline decoration-accent/40 underline-offset-2 hover:decoration-accent"
            href={href}
            target="_blank"
            rel="noopener noreferrer"
          >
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
    <div class="grid gap-3 break-words">
      <For each={parse(props.text)}>
        {(block) => {
          if (block.kind === "code")
            return (
              <div class="min-w-0 overflow-hidden rounded-xl border border-line bg-subtle/80">
                <div class="flex flex-wrap items-center gap-2 border-b border-line px-3.5 py-2 text-xs">
                  <bdi class="font-mono text-secondary">{block.artifact.language || "code"}</bdi>
                  <div class="ms-auto flex items-center gap-1">
                    <button
                      type="button"
                      class="rounded-md px-2 py-1 text-secondary transition-colors hover:bg-card hover:text-primary"
                      onClick={() =>
                        void navigator.clipboard.writeText(block.artifact.text).catch(() => {})
                      }
                    >
                      {t("chat.copy")}
                    </button>
                    <button
                      type="button"
                      class="rounded-md bg-card px-2 py-1 text-primary shadow-[0_1px_2px_rgba(0,0,0,0.04)] transition-colors hover:bg-selected"
                      onClick={() => props.onArtifact(block.artifact)}
                    >
                      {t("chat.canvas")}
                    </button>
                  </div>
                </div>
                <pre class="overflow-x-auto p-3.5 text-[0.82rem] leading-relaxed">
                  <code>{block.artifact.text}</code>
                </pre>
              </div>
            );
          return (
            <Show
              when={block.kind !== "heading"}
              fallback={
                <h3 class="mt-1 text-size-section font-semibold text-primary">
                  <Inline text={block.text} />
                </h3>
              }
            >
              <Show
                when={block.kind !== "quote"}
                fallback={
                  <blockquote class="border-s-2 border-accent/45 ps-3.5 text-secondary">
                    <Inline text={block.text} />
                  </blockquote>
                }
              >
                <Show
                  when={block.kind !== "list"}
                  fallback={
                    <p class="ps-3">
                      <span class="me-2 text-accent">•</span>
                      <Inline text={block.text} />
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
