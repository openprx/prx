import { useNavigate } from "@solidjs/router";
import { createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { Modal } from "../components/ui/modal";
import { EmptyState, ErrorState, LoadingState } from "../components/ui/state";
import { locale, t } from "../i18n";
import { ApiError, del, post, put } from "../lib/api";
import { prompts } from "../lib/store";

type Draft = { slug: string; title: string; description: string; content: string; tags: string };
const blank = (): Draft => ({ slug: "", title: "", description: "", content: "", tags: "" });

function promptError(error: unknown) {
  const status = error instanceof ApiError ? error.status : 0;
  return t(
    status === 403
      ? "error.forbidden"
      : status === 409
        ? "prompts.conflict"
        : status === 400
          ? "prompts.invalid"
          : "prompts.failed",
  );
}

export function Prompts() {
  const navigate = useNavigate();
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const refresh = () => prompts.refresh(controller.signal);
  void refresh();
  const [query, setQuery] = createSignal("");
  const [tag, setTag] = createSignal("");
  const [draft, setDraft] = createSignal<Draft>(blank());
  const [editing, setEditing] = createSignal<string | undefined>();
  const [deleteSlug, setDeleteSlug] = createSignal<string | undefined>();
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const list = () => prompts.state().value ?? [];
  const tags = () => [...new Set(list().flatMap((item) => item.tags))].sort();
  const filtered = () =>
    list().filter(
      (item) =>
        (!tag() || item.tags.includes(tag())) &&
        [item.slug, item.title, item.description, item.content, ...item.tags].some((value) =>
          value.toLowerCase().includes(query().trim().toLowerCase()),
        ),
    );
  const update = (field: keyof Draft, value: string) =>
    setDraft((previous) => ({ ...previous, [field]: value }));
  const reset = () => {
    setDraft(blank());
    setEditing(undefined);
    setError(undefined);
  };
  const save = async () => {
    if (busy()) return;
    const current = draft();
    const payload = {
      ...current,
      slug: current.slug.trim(),
      title: current.title.trim(),
      tags: [
        ...new Set(
          current.tags
            .split(",")
            .map((value) => value.trim())
            .filter(Boolean),
        ),
      ],
    };
    const slug = editing();
    setBusy(true);
    setError(undefined);
    try {
      if (slug) await put(`/api/prompts/${encodeURIComponent(slug)}`, payload);
      else await post("/api/prompts", payload);
      reset();
      await refresh();
    } catch (cause) {
      setError(cause);
    } finally {
      setBusy(false);
    }
  };
  const remove = async (slug: string) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    try {
      await del(`/api/prompts/${encodeURIComponent(slug)}`);
      if (editing() === slug) reset();
      setDeleteSlug(undefined);
      await refresh();
    } catch (cause) {
      setError(cause);
      setDeleteSlug(undefined);
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <p class="text-secondary">{t("prompts.description")}</p>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {promptError(error())}
        </p>
      </Show>
      <div class="grid gap-4 lg:grid-cols-2">
        <div class="flex min-w-0 flex-col gap-3">
          <Card class="flex flex-col gap-3">
            <Input
              placeholder={t("prompts.search")}
              aria-label={t("prompts.search")}
              value={query()}
              onInput={(e) => setQuery(e.currentTarget.value)}
            />
            <label class="flex flex-col gap-1">
              {t("prompts.filterTag")}
              <select
                class="prx-input"
                value={tag()}
                onChange={(e) => setTag(e.currentTarget.value)}
              >
                <option value="">{t("prompts.allTags")}</option>
                <For each={tags()}>{(value) => <option value={value}>{value}</option>}</For>
              </select>
            </label>
            <Button variant="secondary" onClick={() => void refresh()} disabled={busy()}>
              {t("prompts.refresh")}
            </Button>
          </Card>
          <Show when={prompts.state().loading}>
            <LoadingState />
          </Show>
          <Show when={prompts.state().error}>
            <ErrorState text={promptError(prompts.state().error)} onRetry={() => void refresh()} />
          </Show>
          <Show when={!prompts.state().loading && !prompts.state().error && !filtered().length}>
            <EmptyState text={t("prompts.empty")} />
          </Show>
          <For each={filtered()}>
            {(item) => (
              <Card class="flex min-w-0 flex-col gap-2">
                <h2 class="break-all font-semibold">
                  <bdi>{item.title}</bdi>
                </h2>
                <p class="break-all text-secondary">
                  <bdi>{item.slug}</bdi>
                </p>
                <p class="whitespace-pre-wrap break-words">
                  <bdi>{item.description}</bdi>
                </p>
                <div class="flex flex-wrap gap-1">
                  <For each={item.tags}>
                    {(value) => (
                      <Badge>
                        <bdi>{value}</bdi>
                      </Badge>
                    )}
                  </For>
                </div>
                <p class="text-size-caption text-secondary">
                  {t("prompts.updated")}:{" "}
                  <bdi>
                    {new Intl.DateTimeFormat(locale(), {
                      dateStyle: "medium",
                      timeStyle: "short",
                    }).format(new Date(item.updated_at))}
                  </bdi>
                </p>
                <div class="flex flex-wrap gap-2">
                  <Button onClick={() => navigate("/chat", { state: { promptSlug: item.slug } })}>
                    {t("prompts.use")}
                  </Button>
                  <Button
                    variant="secondary"
                    disabled={busy()}
                    onClick={() => {
                      setEditing(item.slug);
                      setDraft({
                        slug: item.slug,
                        title: item.title,
                        description: item.description,
                        content: item.content,
                        tags: item.tags.join(", "),
                      });
                      setError(undefined);
                    }}
                  >
                    {t("prompts.edit")}
                  </Button>
                  <Button
                    variant="danger"
                    disabled={busy()}
                    onClick={() => setDeleteSlug(item.slug)}
                  >
                    {t("prompts.delete")}
                  </Button>
                </div>
              </Card>
            )}
          </For>
        </div>
        <div class="flex min-w-0 flex-col gap-3">
          <Card>
            <form
              class="flex flex-col gap-3"
              onSubmit={(event) => {
                event.preventDefault();
                void save();
              }}
            >
              <h2 class="font-semibold">{t(editing() ? "prompts.edit" : "prompts.create")}</h2>
              <label for="prompt-slug" class="flex flex-col gap-1">
                {t("prompts.slug")}
                <Input
                  id="prompt-slug"
                  required
                  disabled={busy() || !!editing()}
                  value={draft().slug}
                  onInput={(e) => update("slug", e.currentTarget.value)}
                />
              </label>
              <label for="prompt-title" class="flex flex-col gap-1">
                {t("prompts.title")}
                <Input
                  id="prompt-title"
                  required
                  disabled={busy()}
                  value={draft().title}
                  onInput={(e) => update("title", e.currentTarget.value)}
                />
              </label>
              <label for="prompt-summary" class="flex flex-col gap-1">
                {t("prompts.summary")}
                <Input
                  id="prompt-summary"
                  disabled={busy()}
                  value={draft().description}
                  onInput={(e) => update("description", e.currentTarget.value)}
                />
              </label>
              <label for="prompt-tags" class="flex flex-col gap-1">
                {t("prompts.tags")}
                <Input
                  id="prompt-tags"
                  disabled={busy()}
                  value={draft().tags}
                  onInput={(e) => update("tags", e.currentTarget.value)}
                />
              </label>
              <label class="flex flex-col gap-1">
                {t("prompts.content")}
                <textarea
                  required
                  disabled={busy()}
                  class="prx-input min-h-40"
                  value={draft().content}
                  onInput={(e) => update("content", e.currentTarget.value)}
                />
              </label>
              <div class="flex flex-wrap gap-2">
                <Button type="submit" disabled={busy()}>
                  {t("prompts.save")}
                </Button>
                <Button variant="secondary" disabled={busy()} onClick={reset}>
                  {t("prompts.create")}
                </Button>
              </div>
            </form>
          </Card>
          <Card class="flex min-w-0 flex-col gap-2">
            <h2 class="font-semibold">{t("prompts.preview")}</h2>
            <pre class="whitespace-pre-wrap break-words" dir="auto">
              {draft().content || t("prompts.previewEmpty")}
            </pre>
          </Card>
        </div>
      </div>
      <Show when={deleteSlug()}>
        {(slug) => (
          <Modal
            title={t("prompts.delete")}
            onClose={() => {
              if (!busy()) setDeleteSlug(undefined);
            }}
          >
            <p>{t("prompts.deleteConfirm", { slug: slug() })}</p>
            <div class="flex gap-2">
              <Button variant="danger" disabled={busy()} onClick={() => void remove(slug())}>
                {t("prompts.delete")}
              </Button>
              <Button
                variant="secondary"
                disabled={busy()}
                onClick={() => setDeleteSlug(undefined)}
              >
                {t("common.close")}
              </Button>
            </div>
          </Modal>
        )}
      </Show>
    </>
  );
}
