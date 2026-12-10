import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { type MessageKey, t } from "../i18n";
import { subscribeLogs } from "../lib/live";

const label = (key: string) => t(`logs.${key}` as MessageKey);
const levels = ["all", "ERROR", "WARN", "INFO", "DEBUG", "TRACE"] as const;
const maxLines = 500;
// Defense in depth: never retain obvious credentials or URL userinfo in the browser buffer.
function redact(line: string) {
  return (
    line
      // biome-ignore lint/suspicious/noControlCharactersInRegex: strip ANSI terminal color escapes.
      .replace(/\x1b\[[0-9;]*m/g, "")
      .replace(/\bBearer\s+[^\s,;"']+/gi, "Bearer [redacted]")
      .replace(
        /\b(?:https?|wss?):\/\/[^\s/@]+@/gi,
        (match) => `${match.split("://").at(0)}://[redacted]@`,
      )
      .replace(
        /(["']?\b(?:api[_-]?key|token|password|secret|authorization|credential|cookie)["']?\s*[:=]\s*)(?:"[^"\n]*"|'[^'\n]*'|[^\s,;]+)/gi,
        "$1[redacted]",
      )
      .replace(/([?&][^\s=&]+)=([^\s&#]+)/g, "$1=[redacted]")
  );
}
export function Logs() {
  const [lines, setLines] = createSignal<string[]>([]);
  const [status, setStatus] = createSignal<"connecting" | "connected" | "disconnected">(
    "connecting",
  );
  const [paused, setPaused] = createSignal(false);
  const [locked, setLocked] = createSignal(false);
  const [level, setLevel] = createSignal("all");
  const [query, setQuery] = createSignal("");
  const [regex, setRegex] = createSignal(false);
  let buffer!: HTMLDivElement;
  let pending: string[] = [];
  let pausedNow = false;
  const unsubscribe = subscribeLogs((line) => {
    if (pausedNow) return;
    pending.push(redact(line).slice(0, 4096));
    if (pending.length > maxLines) pending.shift();
  }, setStatus);
  const timer = setInterval(() => {
    if (pausedNow || !pending.length) return;
    const batch = pending;
    pending = [];
    setLines((old) => [...old, ...batch].slice(-maxLines));
  }, 150);
  onCleanup(() => {
    unsubscribe();
    clearInterval(timer);
    pending = [];
  });
  const pattern = () => {
    if (!regex() || !query()) return undefined;
    try {
      return new RegExp(query(), "i");
    } catch {
      return null;
    }
  };
  const filtered = () => {
    const re = pattern();
    const text = query().toLowerCase();
    const selected = level();
    if (re === null) return [];
    return lines().filter(
      (line) =>
        (selected === "all" || new RegExp(`\\b${selected}\\b`).test(line)) &&
        (!text || (re ? re.test(line) : line.toLowerCase().includes(text))),
    );
  };
  createEffect(
    () => [lines(), locked(), query(), level(), regex()],
    () => {
      if (!locked())
        requestAnimationFrame(() => {
          if (buffer && !locked()) buffer.scrollTop = buffer.scrollHeight;
        });
    },
  );
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("description")}</p>
      <Card class="flex flex-col gap-3">
        <p role="status">
          {label(status())} · {lines().length}/{maxLines} {label("lines")}
        </p>
        <div class="flex flex-wrap gap-2">
          <Button
            variant="secondary"
            onClick={() => {
              pausedNow = !pausedNow;
              setPaused(pausedNow);
              if (pausedNow) pending = [];
            }}
          >
            {label(paused() ? "resume" : "pause")}
          </Button>
          <Button
            variant="secondary"
            aria-pressed={locked() ? "true" : "false"}
            onClick={() => setLocked(!locked())}
          >
            {label(locked() ? "unlock" : "lock")}
          </Button>
          <Button
            variant="ghost"
            onClick={() => {
              pending = [];
              setLines([]);
            }}
          >
            {label("clear")}
          </Button>
        </div>
        <div class="flex flex-wrap items-end gap-3">
          <label>
            {label("level")}
            <select
              class="prx-input block"
              value={level()}
              onChange={(e) => setLevel(e.currentTarget.value)}
            >
              <For each={levels}>
                {(item) => <option value={item}>{item === "all" ? label("all") : item}</option>}
              </For>
            </select>
          </label>
          <label class="grow" for="logs-search">
            {label("search")}
            <Input
              id="logs-search"
              class="block w-full"
              value={query()}
              maxlength={128}
              onInput={(e) => setQuery(e.currentTarget.value)}
            />
          </label>
          <label class="flex items-center gap-2">
            <input
              type="checkbox"
              checked={regex()}
              onChange={(e) => setRegex(e.currentTarget.checked)}
            />
            {label("regex")}
          </label>
        </div>
        <Show when={pattern() === null}>
          <p role="alert" class="text-danger">
            {label("invalidRegex")}
          </p>
        </Show>
        <div
          ref={buffer}
          dir="ltr"
          class="h-[32rem] overflow-auto rounded border border-current/20 p-3 font-mono text-sm"
          role="log"
          aria-live="off"
        >
          <Show when={!filtered().length}>
            <p dir="auto" class="text-secondary">
              {label("empty")}
            </p>
          </Show>
          <For each={filtered()}>
            {(line) => (
              <div class="whitespace-pre-wrap break-all">
                <bdi>{line}</bdi>
              </div>
            )}
          </For>
        </div>
      </Card>
    </div>
  );
}
