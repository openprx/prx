import { Check, Copy } from "lucide";
import { createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import { Icon } from "../ui/icon";

export type Artifact = { language: string; text: string };
type TableAlign = "start" | "center" | "end";
type Block =
  | { kind: "heading"; level: number; text: string }
  | { kind: "paragraph" | "quote"; text: string }
  | { kind: "list"; text: string; marker?: string }
  | { kind: "hr" }
  | { kind: "table"; headers: string[]; aligns: TableAlign[]; rows: string[][] }
  | { kind: "code"; artifact: Artifact };

function splitTableRow(line: string): string[] {
  const trimmed = line.trim().replace(/^\|/, "").replace(/\|$/, "");
  const cells: string[] = [];
  let current = "";
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (ch === "\\" && i + 1 < trimmed.length && trimmed[i + 1] === "|") {
      current += "|";
      i += 1;
    } else if (ch === "|") {
      cells.push(current.trim());
      current = "";
    } else {
      current += ch;
    }
  }
  cells.push(current.trim());
  return cells;
}

function parseTableSeparator(line: string): TableAlign[] | null {
  const trimmed = line.trim();
  if (!trimmed.includes("|") && !trimmed.includes("-")) return null;
  const cells = splitTableRow(trimmed);
  if (cells.length === 0) return null;
  const aligns: TableAlign[] = [];
  for (const cell of cells) {
    if (!/^:?-{3,}:?$/.test(cell)) return null;
    if (cell.startsWith(":") && cell.endsWith(":")) aligns.push("center");
    else if (cell.endsWith(":")) aligns.push("end");
    else aligns.push("start");
  }
  return aligns;
}

function parse(text: string): Block[] {
  const blocks: Block[] = [];
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i] ?? "";
    const trimmed = line.trim();
    if (trimmed.startsWith("```")) {
      const language = trimmed.slice(3).trim().toLowerCase();
      const code: string[] = [];
      while (++i < lines.length && !(lines[i] ?? "").trim().startsWith("```")) {
        code.push(lines[i] ?? "");
      }
      blocks.push({ kind: "code", artifact: { language, text: code.join("\n") } });
    } else if (/^([-*_])\1{2,}$/.test(trimmed)) {
      blocks.push({ kind: "hr" });
    } else if (
      trimmed.includes("|") &&
      i + 1 < lines.length &&
      parseTableSeparator(lines[i + 1] ?? "") !== null
    ) {
      const headers = splitTableRow(trimmed);
      const aligns = parseTableSeparator(lines[i + 1] ?? "") ?? [];
      i += 1;
      const rows: string[][] = [];
      while (i + 1 < lines.length) {
        const nextLine = (lines[i + 1] ?? "").trim();
        if (!nextLine || !nextLine.includes("|")) break;
        i += 1;
        rows.push(splitTableRow(nextLine));
      }
      blocks.push({ kind: "table", headers, aligns, rows });
    } else if (/^(#{1,6})\s+/.test(line)) {
      const m = /^(#{1,6})\s+(.*)$/.exec(line);
      blocks.push({
        kind: "heading",
        level: m?.[1]?.length ?? 3,
        text: m?.[2] ?? line.replace(/^#+\s+/, ""),
      });
    } else if (/^>\s?/.test(line)) {
      blocks.push({ kind: "quote", text: line.replace(/^>\s?/, "") });
    } else if (/^[-*+]\s+/.test(trimmed)) {
      blocks.push({ kind: "list", text: trimmed.replace(/^[-*+]\s+/, "") });
    } else if (/^\d+\.\s+/.test(trimmed)) {
      const m = /^(\d+\.)\s+(.*)$/.exec(trimmed);
      blocks.push({ kind: "list", marker: m?.[1], text: m?.[2] ?? trimmed });
    } else if (trimmed) {
      blocks.push({ kind: "paragraph", text: line });
    }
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

function CodeBlock(props: { artifact: Artifact; onArtifact: (artifact: Artifact) => void }) {
  const [copied, setCopied] = createSignal(false);
  let timer: ReturnType<typeof setTimeout> | undefined;

  const copyCode = () => {
    void navigator.clipboard
      .writeText(props.artifact.text)
      .then(() => {
        setCopied(true);
        clearTimeout(timer);
        timer = setTimeout(() => setCopied(false), 1600);
      })
      .catch(() => {});
  };

  return (
    <div class="min-w-0 overflow-hidden rounded-xl border border-line bg-subtle/80">
      <div class="flex flex-wrap items-center gap-2 border-b border-line px-3.5 py-2 text-xs">
        <bdi class="font-mono text-secondary">{props.artifact.language || "code"}</bdi>
        <div class="ms-auto flex items-center gap-1">
          <button
            type="button"
            class="inline-flex items-center gap-1 rounded-md px-2 py-1 text-secondary transition-colors hover:bg-card hover:text-primary"
            onClick={copyCode}
          >
            <Icon
              icon={copied() ? Check : Copy}
              size={11}
              class={copied() ? "text-success" : undefined}
            />
            <span>{copied() ? t("chat.copied") : t("chat.copy")}</span>
          </button>
          <button
            type="button"
            class="rounded-md bg-card px-2 py-1 text-primary shadow-[0_1px_2px_rgba(0,0,0,0.04)] transition-colors hover:bg-selected"
            onClick={() => props.onArtifact(props.artifact)}
          >
            {t("chat.canvas")}
          </button>
        </div>
      </div>
      <pre class="overflow-x-auto p-3.5 text-[0.82rem] leading-relaxed">
        <code>{props.artifact.text}</code>
      </pre>
    </div>
  );
}

function tableAlignClass(align?: TableAlign): string {
  if (align === "center") return "text-center";
  if (align === "end") return "text-end";
  return "text-start";
}

function headingClass(level: number): string {
  if (level <= 1) return "mt-1.5 text-[1.15rem] font-semibold tracking-tight text-primary";
  if (level === 2) return "mt-1.5 text-[1.03rem] font-semibold tracking-tight text-primary";
  return "mt-1 text-[0.95rem] font-semibold text-primary";
}

export function MarkdownAst(props: { text: string; onArtifact: (artifact: Artifact) => void }) {
  return (
    <div class="grid gap-2.5 break-words">
      <For each={parse(props.text)}>
        {(block) => {
          if (block.kind === "code") {
            return <CodeBlock artifact={block.artifact} onArtifact={props.onArtifact} />;
          }
          if (block.kind === "hr") {
            return <hr class="my-1 border-0 border-t border-line/80" />;
          }
          if (block.kind === "table") {
            return (
              <div class="my-0.5 overflow-x-auto rounded-xl border border-line bg-card/70">
                <table class="w-full border-collapse text-[0.84rem]">
                  <thead>
                    <tr class="border-b border-line bg-subtle/75 text-secondary">
                      <For each={block.headers}>
                        {(cell, colIdx) => (
                          <th
                            scope="col"
                            class={`px-3 py-2 font-medium whitespace-nowrap ${tableAlignClass(block.aligns[colIdx()])}`}
                          >
                            <Inline text={cell} />
                          </th>
                        )}
                      </For>
                    </tr>
                  </thead>
                  <tbody>
                    <For each={block.rows}>
                      {(row) => (
                        <tr class="border-b border-line/60 last:border-b-0 hover:bg-subtle/40">
                          <For each={block.headers}>
                            {(_, colIdx) => (
                              <td
                                class={`px-3 py-2 text-primary/95 ${tableAlignClass(block.aligns[colIdx()])}`}
                              >
                                <Inline text={row[colIdx()] ?? ""} />
                              </td>
                            )}
                          </For>
                        </tr>
                      )}
                    </For>
                  </tbody>
                </table>
              </div>
            );
          }
          if (block.kind === "heading") {
            return (
              <h3 class={headingClass(block.level)}>
                <Inline text={block.text} />
              </h3>
            );
          }
          if (block.kind === "quote") {
            return (
              <blockquote class="border-s-2 border-accent/45 ps-3.5 text-secondary">
                <Inline text={block.text} />
              </blockquote>
            );
          }
          if (block.kind === "list") {
            return (
              <p class="flex items-start gap-2 ps-2">
                <Show
                  when={block.marker}
                  fallback={<span class="mt-[0.1rem] shrink-0 text-accent">•</span>}
                >
                  {(marker) => (
                    <span class="prx-tabular shrink-0 font-mono text-[0.82rem] text-secondary">
                      {marker()}
                    </span>
                  )}
                </Show>
                <span class="min-w-0 flex-1">
                  <Inline text={block.text} />
                </span>
              </p>
            );
          }
          return (
            <p class="whitespace-pre-wrap">
              <Inline text={block.text} />
            </p>
          );
        }}
      </For>
    </div>
  );
}
