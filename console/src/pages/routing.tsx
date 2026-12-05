import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card, CardTitle } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { EmptyState, ErrorState, LoadingState } from "../components/ui/state";
import { t } from "../i18n";
import { ApiError, del, get, patch, post, put } from "../lib/api";

type Selection = { provider: string; model: string };
type Route = Selection & { hint: string; has_own_key?: boolean };
type Defaults = { chat: Selection & { status: string }; embedding: Selection };
const blank = (): Route => ({ hint: "", provider: "", model: "" });

export function Routing() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [defaults, setDefaults] = createSignal<Defaults>();
  const [selection, setSelection] = createSignal<Selection>({ provider: "", model: "" });
  const [credential, setCredential] = createSignal("");
  const [routes, setRoutes] = createSignal<Route[]>([]);
  const [draft, setDraft] = createSignal<Route>(blank());
  const [editing, setEditing] = createSignal<string>();
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal(false);
  const [loadError, setLoadError] = createSignal(false);
  const [error, setError] = createSignal("");
  const refresh = async () => {
    setLoading(true);
    setLoadError(false);
    try {
      const [value, list] = await Promise.all([
        get<Defaults>("/api/defaults", controller.signal),
        get<{ routes: Route[] }>("/api/routes", controller.signal),
      ]);
      setDefaults(value);
      setSelection({ provider: value.chat.provider, model: value.chat.model });
      setCredential("");
      setRoutes(list.routes);
    } catch {
      if (!controller.signal.aborted) setLoadError(true);
    } finally {
      setLoading(false);
    }
  };
  void refresh();
  const mutate = async (action: () => Promise<unknown>, reset?: () => void) => {
    if (busy() || loading() || loadError()) return;
    setBusy(true);
    setError("");
    try {
      await action();
      reset?.();
      await refresh();
    } catch (cause) {
      setError(cause instanceof ApiError ? (cause.reason ?? cause.message) : t("routing.failed"));
    } finally {
      setBusy(false);
    }
  };
  const reset = () => {
    setDraft(blank());
    setEditing(undefined);
  };
  const saveDefault = () => {
    const current = selection();
    const choice = credential();
    const payload = {
      provider: current.provider.trim(),
      model: current.model.trim(),
      ...(choice && current.provider.trim() !== defaults()?.chat.provider
        ? { root_credential: choice }
        : {}),
    };
    void mutate(() => put("/api/defaults", payload, controller.signal));
  };
  const saveRoute = () => {
    const current = draft();
    const hint = editing();
    const payload = { provider: current.provider.trim(), model: current.model.trim() };
    void mutate(
      () =>
        hint
          ? patch(`/api/routes/${encodeURIComponent(hint)}`, payload, controller.signal)
          : post("/api/routes", { ...payload, hint: current.hint.trim() }, controller.signal),
      reset,
    );
  };
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{t("routing.description")}</p>
      <Button variant="secondary" disabled={busy() || loading()} onClick={() => void refresh()}>
        {t("routing.refresh")}
      </Button>
      <Show when={loading()}>
        <LoadingState />
      </Show>
      <Show when={loadError()}>
        <ErrorState onRetry={() => void refresh()} />
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {error()}
        </p>
      </Show>
      <Show when={defaults() && !loadError()}>
        <Card class="flex flex-col gap-3">
          <CardTitle>{t("routing.default")}</CardTitle>
          <p class="text-secondary break-words">{defaults()?.chat.status}</p>
          <form
            class="grid gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              saveDefault();
            }}
          >
            <label for="routing-field-1" class="grid gap-1">
              {t("routing.provider")}
              <Input
                id="routing-field-1"
                required
                disabled={busy() || loading()}
                value={selection().provider}
                onInput={(e) =>
                  setSelection((old) => ({ ...old, provider: e.currentTarget.value }))
                }
              />
            </label>
            <label for="routing-field-2" class="grid gap-1">
              {t("routing.model")}
              <Input
                id="routing-field-2"
                required
                disabled={busy() || loading()}
                value={selection().model}
                onInput={(e) => setSelection((old) => ({ ...old, model: e.currentTarget.value }))}
              />
            </label>
            <Show when={selection().provider.trim() !== defaults()?.chat.provider}>
              <label class="grid gap-1">
                {t("routing.rootChoice")}
                <select
                  class="prx-input"
                  disabled={busy() || loading()}
                  value={credential()}
                  onChange={(e) => setCredential(e.currentTarget.value)}
                >
                  <option value="">{t("routing.rootUnspecified")}</option>
                  <option value="keep">{t("routing.rootKeep")}</option>
                  <option value="clear">{t("routing.rootClear")}</option>
                </select>
              </label>
            </Show>
            <Button
              type="submit"
              disabled={
                busy() || loading() || !selection().provider.trim() || !selection().model.trim()
              }
            >
              {t("routing.save")}
            </Button>
          </form>
        </Card>
        <Card class="flex flex-col gap-3">
          <CardTitle>{editing() ? t("routing.edit") : t("routing.add")}</CardTitle>
          <form
            class="grid gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              saveRoute();
            }}
          >
            <label for="routing-field-3" class="grid gap-1">
              {t("routing.hint")}
              <Input
                id="routing-field-3"
                required
                disabled={busy() || loading() || editing() !== undefined}
                value={draft().hint}
                onInput={(e) => setDraft((old) => ({ ...old, hint: e.currentTarget.value }))}
              />
            </label>
            <label for="routing-field-4" class="grid gap-1">
              {t("routing.provider")}
              <Input
                id="routing-field-4"
                required
                disabled={busy() || loading()}
                value={draft().provider}
                onInput={(e) => setDraft((old) => ({ ...old, provider: e.currentTarget.value }))}
              />
            </label>
            <label for="routing-field-5" class="grid gap-1">
              {t("routing.model")}
              <Input
                id="routing-field-5"
                required
                disabled={busy() || loading()}
                value={draft().model}
                onInput={(e) => setDraft((old) => ({ ...old, model: e.currentTarget.value }))}
              />
            </label>
            <div class="flex flex-wrap gap-2">
              <Button
                type="submit"
                disabled={
                  busy() ||
                  loading() ||
                  !draft().hint.trim() ||
                  !draft().provider.trim() ||
                  !draft().model.trim()
                }
              >
                {t("routing.save")}
              </Button>
              <Button variant="secondary" disabled={busy()} onClick={reset}>
                {t("routing.cancel")}
              </Button>
            </div>
          </form>
          <p class="text-secondary">{t("routing.hintHelp")}</p>
        </Card>
        <Card class="flex flex-col gap-3">
          <CardTitle>{t("routing.routes")}</CardTitle>
          <Show when={!loading() && !routes().length}>
            <EmptyState />
          </Show>
          <For each={routes()}>
            {(row) => (
              <div class="grid gap-2 border-b border-border pb-3">
                <strong class="break-all">
                  <bdi>hint:{row.hint}</bdi>
                </strong>
                <p class="break-all">
                  <bdi>
                    {row.provider} / {row.model}
                  </bdi>
                </p>
                <Show when={row.has_own_key}>
                  <p class="text-secondary">{t("routing.ownKey")}</p>
                </Show>
                <div class="flex flex-wrap gap-2">
                  <Button
                    variant="secondary"
                    disabled={busy() || loading()}
                    onClick={() => {
                      setDraft({ ...row });
                      setEditing(row.hint);
                    }}
                  >
                    {t("routing.edit")}
                  </Button>
                  <Button
                    variant="danger"
                    disabled={busy() || loading()}
                    onClick={() => {
                      if (window.confirm(t("routing.deleteConfirm", { hint: row.hint })))
                        void mutate(
                          () =>
                            del(`/api/routes/${encodeURIComponent(row.hint)}`, controller.signal),
                          () => {
                            if (editing() === row.hint) reset();
                          },
                        );
                    }}
                  >
                    {t("routing.delete")}
                  </Button>
                </div>
              </div>
            )}
          </For>
        </Card>
      </Show>
    </div>
  );
}
