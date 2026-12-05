import { createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { post } from "../lib/api";

type Hit = {
  key: string;
  content: string;
  scope: string;
  source: string;
  category?: string;
  score?: number;
};
type Results = { empty: boolean; output: string; hits: Hit[]; source: string };
type Search = { query: string; limit: number; mode: "search" | "recall"; minScore: number };
const label = (key: string) => t(`memory.${key}` as MessageKey);
export function Memory() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [query, setQuery] = createSignal("");
  const [limit, setLimit] = createSignal(20);
  const [mode, setMode] = createSignal<Search["mode"]>("search");
  const [score, setScore] = createSignal(0);
  const [last, setLast] = createSignal<Search>();
  const [results, setResults] = createSignal<Results>();
  const [key, setKey] = createSignal("");
  const [content, setContent] = createSignal("");
  const [category, setCategory] = createSignal("core");
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const [notice, setNotice] = createSignal<"stored" | "forgotten">();
  const run = async (work: () => Promise<void>) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      await work();
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  const search = async (s: Search) => {
    setResults(undefined);
    const next =
      s.mode === "search"
        ? await post<Results>(
            "/api/memory/search",
            { query: s.query, max_results: s.limit, minScore: s.minScore },
            controller.signal,
          )
        : await post<Results>(
            "/api/memory/recall",
            { query: s.query, limit: s.limit },
            controller.signal,
          );
    setResults(next);
    setLast(s);
  };
  const forget = (k: string) => {
    if (!window.confirm(label("forgetConfirm"))) return;
    const s = last();
    void run(async () => {
      await post("/api/memory/forget", { key: k }, controller.signal);
      setNotice("forgotten");
      if (s) await search(s);
    });
  };
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("description")}</p>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={notice()}>
        <p role="status">{label(notice() ?? "stored")}</p>
      </Show>
      <div class="grid gap-4 lg:grid-cols-2">
        <Card class="flex flex-col gap-3">
          <h2 class="font-semibold">{label("explore")}</h2>
          <form
            class="flex flex-col gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              const s = { query: query().trim(), limit: limit(), mode: mode(), minScore: score() };
              if (s.query) void run(() => search(s));
            }}
          >
            <label for="memory-query">
              {label("query")}
              <Input
                id="memory-query"
                required
                class="w-full"
                value={query()}
                onInput={(e) => setQuery(e.currentTarget.value)}
              />
            </label>
            <label>
              {label("mode")}
              <select
                class="prx-input w-full"
                value={mode()}
                onChange={(e) => setMode(e.currentTarget.value === "recall" ? "recall" : "search")}
              >
                <option value="search">{label("search")}</option>
                <option value="recall">{label("recall")}</option>
              </select>
            </label>
            <label for="memory-limit">
              {label("limit")}
              <Input
                id="memory-limit"
                type="number"
                required
                min={1}
                max={500}
                value={limit()}
                class="w-full"
                onInput={(e) => setLimit(e.currentTarget.valueAsNumber)}
              />
            </label>
            <Show when={mode() === "search"}>
              <label for="memory-minimumScore">
                {label("minimumScore")}
                <Input
                  id="memory-minimumScore"
                  type="number"
                  required
                  min={0}
                  max={1}
                  step={0.05}
                  class="w-full"
                  value={score()}
                  onInput={(e) => setScore(e.currentTarget.valueAsNumber)}
                />
              </label>
            </Show>
            <Button type="submit" disabled={busy()}>
              {label("run")}
            </Button>
          </form>
        </Card>
        <Card class="flex flex-col gap-3">
          <h2 class="font-semibold">{label("store")}</h2>
          <form
            class="flex flex-col gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              const payload = {
                key: key().trim(),
                content: content().trim(),
                category: category().trim(),
              };
              const s = last();
              if (!payload.key || !payload.content) return;
              void run(async () => {
                await post("/api/memory/store", payload, controller.signal);
                setKey("");
                setContent("");
                setNotice("stored");
                if (s) await search(s);
              });
            }}
          >
            <label for="memory-key">
              {label("key")}
              <Input
                id="memory-key"
                required
                class="w-full"
                value={key()}
                onInput={(e) => setKey(e.currentTarget.value)}
              />
            </label>
            <label for="memory-category">
              {label("category")}
              <Input
                id="memory-category"
                required
                class="w-full"
                value={category()}
                onInput={(e) => setCategory(e.currentTarget.value)}
              />
            </label>
            <p class="text-secondary text-size-caption">{label("categoryHelp")}</p>
            <label>
              {label("content")}
              <textarea
                required
                class="prx-input w-full"
                rows={5}
                value={content()}
                onInput={(e) => setContent(e.currentTarget.value)}
              />
            </label>
            <Button type="submit" disabled={busy()}>
              {label("store")}
            </Button>
          </form>
        </Card>
      </div>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <Show when={results()}>
        {(r) => (
          <div class="flex flex-col gap-3">
            <h2 class="font-semibold">
              {label("results")} · {r().hits.length} <Badge>{r().source}</Badge>
            </h2>
            <Show when={r().empty}>
              <EmptyState />
            </Show>
            <div class="grid gap-3 md:grid-cols-2">
              <For each={r().hits}>
                {(hit) => (
                  <Card class="flex min-w-0 flex-col gap-2">
                    <h3 class="break-all font-semibold">
                      <bdi>{hit.key}</bdi>
                    </h3>
                    <p class="whitespace-pre-wrap break-words">
                      <bdi>{hit.content}</bdi>
                    </p>
                    <div class="flex flex-wrap gap-2">
                      <Badge>{hit.source}</Badge>
                      <Show when={hit.category}>
                        <Badge>{hit.category}</Badge>
                      </Show>
                      <Show when={hit.score !== undefined}>
                        <Badge>{hit.score}</Badge>
                      </Show>
                    </div>
                    <Button variant="danger" disabled={busy()} onClick={() => forget(hit.key)}>
                      {label("forget")}
                    </Button>
                  </Card>
                )}
              </For>
            </div>
            <details class="prx-card">
              <summary>{label("rawOutput")}</summary>
              <pre class="whitespace-pre-wrap break-words">{r().output}</pre>
            </details>
          </div>
        )}
      </Show>
    </div>
  );
}
