import { createSignal, For, onCleanup, Show } from "solid-js";
import catalog from "../../../catalog/models.json";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card, CardTitle } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { EmptyState, ErrorState, LoadingState } from "../components/ui/state";
import { t } from "../i18n";
import { ApiError, del, get, post, put } from "../lib/api";

type Entry = {
  provider: string;
  model: string;
  source: string;
  context_window: number | null;
  lifecycle_warning: string | null;
  features: Record<string, string>;
  operations: Record<string, string>;
};
type Settings = {
  model: string;
  levels: Record<string, unknown>;
  default_level?: string;
  settings: Record<string, unknown> | null;
  validation_error?: string;
};
const releaseRows = catalog.models.filter((row) => row.api_model !== "*");
const metadata = (row: Entry) =>
  releaseRows.find((item) => item.provider === row.provider && item.api_model === row.model);
const blank = () => ({ provider: "", model: "", context: "", operation: "chat" });
const features = ["native_tools", "vision_input", "streaming"] as const;

export function Models() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [entries, setEntries] = createSignal<Entry[]>([]);
  const [query, setQuery] = createSignal("");
  const [provider, setProvider] = createSignal("");
  const [lifecycle, setLifecycle] = createSignal("");
  const [loading, setLoading] = createSignal(true);
  const [loadError, setLoadError] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [draft, setDraft] = createSignal(blank());
  const [selected, setSelected] = createSignal<Entry>();
  const [settings, setSettings] = createSignal<Settings>();
  const [level, setLevel] = createSignal("");
  const [context, setContext] = createSignal("");
  const [reserved, setReserved] = createSignal("");
  const refresh = async () => {
    setLoading(true);
    setLoadError(false);
    try {
      const live = (await get<{ models: Entry[] }>("/api/models", controller.signal)).models;
      const retired: Entry[] = releaseRows
        .filter(
          (row) =>
            row.lifecycle.status === "retired" &&
            !live.some((item) => item.provider === row.provider && item.model === row.api_model),
        )
        .map((row) => ({
          provider: row.provider,
          model: row.api_model,
          source: "embedded release catalog",
          context_window: row.limits.context_window ?? null,
          lifecycle_warning: null,
          features: Object.fromEntries(
            Object.entries(row.features).map(([key, value]) => [
              key,
              value ? "supported" : "unsupported",
            ]),
          ),
          operations: {},
        }));
      setEntries([...live, ...retired]);
    } catch {
      if (!controller.signal.aborted) setLoadError(true);
    } finally {
      setLoading(false);
    }
  };
  void refresh();
  const failure = (cause: unknown) =>
    setError(cause instanceof ApiError ? (cause.reason ?? cause.message) : t("models.failed"));
  const status = (row: Entry) =>
    metadata(row)?.lifecycle.status ??
    (row.lifecycle_warning
      ? "deprecated"
      : Object.values(row.operations).some((value) => value.includes("retired model"))
        ? "retired"
        : row.source === "embedded release catalog"
          ? "active"
          : "unknown");
  const filtered = () =>
    entries().filter(
      (row) =>
        (!provider() || row.provider === provider()) &&
        (!lifecycle() || status(row) === lifecycle()) &&
        `${row.provider} ${row.model}`.toLowerCase().includes(query().trim().toLowerCase()),
    );
  const mutate = async (action: () => Promise<unknown>, reset?: () => void) => {
    if (busy() || loading()) return;
    setBusy(true);
    setError("");
    try {
      await action();
      reset?.();
      await refresh();
    } catch (cause) {
      failure(cause);
    } finally {
      setBusy(false);
    }
  };
  const close = () => {
    setSelected(undefined);
    setSettings(undefined);
  };
  const edit = async (row: Entry) => {
    if (busy()) return;
    setBusy(true);
    setError("");
    close();
    setSelected(row);
    try {
      const value = await get<Settings>(
        `/api/models/settings?provider=${encodeURIComponent(row.provider)}&model=${encodeURIComponent(row.model)}`,
        controller.signal,
      );
      setSettings(value);
      setLevel(String(value.settings?.level ?? ""));
      setContext(String(value.settings?.context_window ?? ""));
      setReserved(String(value.settings?.reserved_output_tokens ?? ""));
    } catch (cause) {
      failure(cause);
    } finally {
      setBusy(false);
    }
  };
  const save = () => {
    const current = settings();
    if (!current) return;
    const payload = { ...current.settings };
    for (const [key, value] of Object.entries({
      level: level(),
      context_window: context(),
      reserved_output_tokens: reserved(),
    })) {
      if (!value) delete payload[key];
      else payload[key] = key === "level" ? value : Number(value);
    }
    void mutate(
      () =>
        put("/api/models/settings", { model: current.model, settings: payload }, controller.signal),
      close,
    );
  };
  const add = () => {
    const current = draft();
    void mutate(
      () =>
        post(
          "/api/models",
          {
            provider: current.provider.trim(),
            model: current.model.trim(),
            operations: [current.operation],
            ...(current.context ? { context_window: Number(current.context) } : {}),
          },
          controller.signal,
        ),
      () => setDraft(blank()),
    );
  };
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{t("models.description")}</p>
      <Card class="grid gap-3 sm:grid-cols-2">
        <label for="models-field-1" class="grid gap-1">
          {t("models.search")}
          <Input
            id="models-field-1"
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
          />
        </label>
        <label class="grid gap-1">
          {t("models.provider")}
          <select
            class="prx-input"
            value={provider()}
            onChange={(e) => setProvider(e.currentTarget.value)}
          >
            <option value="">{t("models.all")}</option>
            <For each={[...new Set(entries().map((row) => row.provider))].sort()}>
              {(value) => <option value={value}>{value}</option>}
            </For>
          </select>
        </label>
        <label class="grid gap-1">
          {t("models.lifecycle")}
          <select
            class="prx-input"
            value={lifecycle()}
            onChange={(e) => setLifecycle(e.currentTarget.value)}
          >
            <option value="">{t("models.all")}</option>
            <option value="active">{t("models.active")}</option>
            <option value="deprecated">{t("models.deprecated")}</option>
            <option value="retired">{t("models.retired")}</option>
            <option value="unknown">{t("common.unknown")}</option>
          </select>
        </label>
        <Button variant="secondary" disabled={busy() || loading()} onClick={() => void refresh()}>
          {t("models.refresh")}
        </Button>
      </Card>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {error()}
        </p>
      </Show>
      <Card class="grid gap-3">
        <CardTitle>{t("models.add")}</CardTitle>
        <form
          class="grid gap-3 sm:grid-cols-2"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <label for="models-field-2" class="grid gap-1">
            {t("models.provider")}
            <Input
              id="models-field-2"
              required
              value={draft().provider}
              disabled={busy()}
              onInput={(e) => setDraft((old) => ({ ...old, provider: e.currentTarget.value }))}
            />
          </label>
          <label for="models-field-3" class="grid gap-1">
            {t("models.model")}
            <Input
              id="models-field-3"
              required
              value={draft().model}
              disabled={busy()}
              onInput={(e) => setDraft((old) => ({ ...old, model: e.currentTarget.value }))}
            />
          </label>
          <label class="grid gap-1">
            {t("models.operation")}
            <select
              class="prx-input"
              value={draft().operation}
              disabled={busy()}
              onChange={(e) => setDraft((old) => ({ ...old, operation: e.currentTarget.value }))}
            >
              <option value="chat">{t("models.chat")}</option>
              <option value="embedding">{t("models.embedding")}</option>
            </select>
          </label>
          <label for="models-field-4" class="grid gap-1">
            {t("models.context")}
            <Input
              id="models-field-4"
              type="number"
              min="1"
              max="4294967295"
              step="1"
              value={draft().context}
              disabled={busy()}
              onInput={(e) => setDraft((old) => ({ ...old, context: e.currentTarget.value }))}
            />
          </label>
          <Button
            type="submit"
            disabled={busy() || loading() || !draft().provider.trim() || !draft().model.trim()}
          >
            {t("models.add")}
          </Button>
        </form>
      </Card>
      <Show when={selected()}>
        {(row) => (
          <Card class="grid gap-3">
            <CardTitle>
              {t("models.settings")}: <bdi>{row().model}</bdi>
            </CardTitle>
            <Show when={settings()}>
              {(value) => (
                <form
                  class="grid gap-3"
                  onSubmit={(e) => {
                    e.preventDefault();
                    save();
                  }}
                >
                  <Show when={value().validation_error}>
                    <p class="text-danger">{value().validation_error}</p>
                  </Show>
                  <label class="grid gap-1">
                    {t("models.level")}
                    <select
                      class="prx-input"
                      value={level()}
                      disabled={busy()}
                      onChange={(e) => setLevel(e.currentTarget.value)}
                    >
                      <option value="">
                        {t("models.inherit")} {value().default_level ?? ""}
                      </option>
                      <For
                        each={[
                          ...new Set([
                            ...Object.keys(value().levels ?? {}),
                            ...(level() ? [level()] : []),
                          ]),
                        ]}
                      >
                        {(item) => <option value={item}>{item}</option>}
                      </For>
                    </select>
                  </label>
                  <label for="models-field-5" class="grid gap-1">
                    {t("models.context")}
                    <Input
                      id="models-field-5"
                      type="number"
                      min="1"
                      max="9007199254740991"
                      step="1"
                      value={context()}
                      disabled={busy()}
                      onInput={(e) => setContext(e.currentTarget.value)}
                    />
                  </label>
                  <label for="models-field-6" class="grid gap-1">
                    {t("models.reserved")}
                    <Input
                      id="models-field-6"
                      type="number"
                      min="1"
                      max="9007199254740991"
                      step="1"
                      value={reserved()}
                      disabled={busy()}
                      onInput={(e) => setReserved(e.currentTarget.value)}
                    />
                  </label>
                  <Button type="submit" disabled={busy() || loading()}>
                    {t("models.save")}
                  </Button>
                </form>
              )}
            </Show>
            <Button variant="secondary" disabled={busy()} onClick={close}>
              {t("common.close")}
            </Button>
          </Card>
        )}
      </Show>
      <Show when={loading()}>
        <LoadingState />
      </Show>
      <Show when={loadError()}>
        <ErrorState onRetry={() => void refresh()} />
      </Show>
      <Show when={!loading() && !loadError() && !filtered().length}>
        <EmptyState />
      </Show>
      <p class="text-secondary">{t("models.count", { count: filtered().length })}</p>
      <div class="grid gap-3 lg:grid-cols-2">
        <For each={filtered()}>
          {(row) => (
            <Card class="grid min-w-0 gap-2">
              <CardTitle>
                <bdi>{row.model}</bdi>
              </CardTitle>
              <p class="break-all text-secondary">
                <bdi>{row.provider}</bdi> · {row.source}
              </p>
              <div class="flex flex-wrap gap-2">
                <Badge>
                  {status(row) === "active"
                    ? t("models.active")
                    : status(row) === "deprecated"
                      ? t("models.deprecated")
                      : status(row) === "retired"
                        ? t("models.retired")
                        : t("common.unknown")}
                </Badge>
              </div>
              <Show when={row.lifecycle_warning}>
                <p class="text-warning">{row.lifecycle_warning}</p>
              </Show>
              <p>
                {t("models.billing")}:{" "}
                {metadata(row)?.billing === "subscription"
                  ? t("models.subscription")
                  : metadata(row)?.pricing
                    ? t("models.tokenBilling")
                    : t("common.unknown")}
              </p>
              <Show when={metadata(row)?.pricing}>
                {(price) => (
                  <p>
                    {t("models.price", {
                      input: price().input ?? "—",
                      output: price().output ?? "—",
                    })}
                  </p>
                )}
              </Show>
              <p>
                {t("models.context")}: {row.context_window ?? t("common.unknown")}
              </p>
              <For each={features}>
                {(feature) => (
                  <p>
                    {feature === "native_tools"
                      ? t("models.tools")
                      : feature === "vision_input"
                        ? t("models.vision")
                        : t("models.streaming")}
                    : {row.features[feature] ?? t("common.unknown")}
                  </p>
                )}
              </For>
              <div class="flex flex-wrap gap-2">
                <Button
                  variant="secondary"
                  disabled={busy() || loading() || status(row) === "retired" || !metadata(row)}
                  onClick={() => void edit(row)}
                >
                  {t("models.settings")}
                </Button>
                <Show when={row.source === "operator declaration"}>
                  <Button
                    variant="danger"
                    disabled={busy() || loading()}
                    onClick={() => {
                      if (window.confirm(t("models.deleteConfirm", { model: row.model })))
                        void mutate(
                          () =>
                            del("/api/models", controller.signal, {
                              provider: row.provider,
                              model: row.model,
                            }),
                          close,
                        );
                    }}
                  >
                    {t("models.delete")}
                  </Button>
                </Show>
              </div>
            </Card>
          )}
        </For>
      </div>
    </div>
  );
}
