import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { ApiError, getWithHeaders, post, put } from "../lib/api";

type FileRow = {
  filename: string;
  path: string;
  content: string;
  editable: boolean;
  redacted: boolean;
};
type Change = { kind: "raw_file"; file: string; content: string };
type Plan = {
  plan: string;
  revision: string | null;
  risk: string;
  risk_reasons: unknown[];
  changes: unknown[];
  unverified: unknown[];
};
const label = (key: string) => t(`config.${key}` as MessageKey);
export function Config() {
  const controller = new AbortController();
  const [files, setFiles] = createSignal<FileRow[]>([]);
  const [revision, setRevision] = createSignal("");
  const [selected, setSelected] = createSignal<FileRow>();
  const [draft, setDraft] = createSignal("");
  const [preview, setPreview] = createSignal<{ plan: Plan; change: Change }>();
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const [notice, setNotice] = createSignal<unknown>();
  const [slot, setSlot] = createSignal("");
  let secret!: HTMLInputElement;
  onCleanup(() => {
    controller.abort();
    if (secret) secret.value = "";
  });
  const choose = (file?: FileRow) => {
    setSelected(file);
    setDraft(file?.content ?? "");
    setPreview(undefined);
  };
  const load = async () => {
    const result = await getWithHeaders<FileRow[]>("/api/config/files", controller.signal);
    setFiles(result.data);
    setRevision(result.headers.get("ETag") ?? "");
    choose(result.data.find((f) => f.filename === selected()?.filename) ?? result.data.at(0));
  };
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
  const change = (): Change | undefined => {
    const file = selected();
    if (!file?.editable || file.redacted || !revision()) return;
    return { kind: "raw_file", file: file.filename, content: draft() };
  };
  const plan = () => {
    const next = change();
    const base = revision();
    if (!next) return;
    setPreview(undefined);
    void run(async () => {
      const result = await post<Plan>("/api/config/plans", { change: next }, controller.signal);
      if (!result.revision || `"${result.revision}"` !== base)
        throw new ApiError(409, label("stale"));
      setPreview({ plan: result, change: next });
    });
  };
  const apply = (raw: boolean) => {
    const p = preview();
    if (
      !p?.plan.revision ||
      !selected()?.editable ||
      p.change.content !== draft() ||
      p.change.file !== selected()?.filename
    )
      return;
    const high = p.plan.risk === "high";
    if (high && !window.confirm(`${label("confirmRisk")}\n${p.plan.plan}`)) return;
    const headers = { "If-Match": p.plan.revision };
    const rawPath = `/api/config/files/${encodeURIComponent(p.change.file)}` as const;
    setPreview(undefined);
    void run(async () => {
      const result = raw
        ? await put(
            high ? `${rawPath}?confirm_high_risk=true` : rawPath,
            { content: p.change.content },
            controller.signal,
            headers,
          )
        : await post(
            high ? "/api/config/apply?confirm_high_risk=true" : "/api/config/apply",
            { change: p.change },
            controller.signal,
            headers,
          );
      setNotice(result);
      await load();
    });
  };
  void run(load);
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("description")}</p>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={busy()}>
        <p role="status">{label("busy")}</p>
      </Show>
      <Show when={notice()}>
        <Card>
          <pre dir="ltr" class="whitespace-pre-wrap break-words">
            {JSON.stringify(notice(), null, 2)}
          </pre>
        </Card>
      </Show>
      <Card class="flex flex-col gap-3">
        <h2 class="font-semibold">{label("files")}</h2>
        <div class="flex flex-wrap gap-2">
          <Button disabled={busy()} variant="secondary" onClick={() => void run(load)}>
            {label("refresh")}
          </Button>
          <Button
            disabled={busy()}
            variant="secondary"
            onClick={() =>
              void run(async () => {
                setNotice(await post("/api/config/reload", {}, controller.signal));
                await load();
              })
            }
          >
            {label("reload")}
          </Button>
        </div>
        <p class="break-all text-secondary">
          {label("revision")}: <bdi>{revision() || "—"}</bdi>
        </p>
        <div class="flex flex-wrap gap-2">
          <For each={files()}>
            {(file) => (
              <Button
                variant={selected()?.filename === file.filename ? "primary" : "secondary"}
                disabled={busy()}
                onClick={() => choose(file)}
              >
                <bdi>{file.path}</bdi>
              </Button>
            )}
          </For>
        </div>
        <Show when={selected()}>
          {(file) => (
            <>
              <Show when={!file().editable || file().redacted}>
                <p role="status">{label("readOnly")}</p>
              </Show>
              <label>
                {label("toml")}
                <textarea
                  dir="ltr"
                  class="prx-input w-full font-mono"
                  rows={16}
                  value={draft()}
                  readonly={!file().editable || file().redacted}
                  disabled={busy()}
                  onInput={(e) => {
                    setDraft(e.currentTarget.value);
                    setPreview(undefined);
                  }}
                />
              </label>
              <Button
                disabled={
                  busy() ||
                  !file().editable ||
                  file().redacted ||
                  !revision() ||
                  draft() === file().content
                }
                onClick={plan}
              >
                {label("plan")}
              </Button>
            </>
          )}
        </Show>
        <Show when={preview()}>
          {(p) => (
            <div class="flex flex-col gap-2">
              <h3 class="font-semibold">
                {label("preview")} · <bdi>{p().plan.risk}</bdi>
              </h3>
              <pre dir="ltr" class="overflow-auto whitespace-pre-wrap break-words">
                {p().plan.plan}
              </pre>
              <details>
                <summary>{label("details")}</summary>
                <pre dir="ltr" class="whitespace-pre-wrap break-words">
                  {JSON.stringify(
                    {
                      changes: p().plan.changes,
                      risk_reasons: p().plan.risk_reasons,
                      unverified: p().plan.unverified,
                    },
                    null,
                    2,
                  )}
                </pre>
              </details>
              <div class="flex flex-wrap gap-2">
                <Button disabled={busy()} onClick={() => apply(false)}>
                  {label("apply")}
                </Button>
                <Button disabled={busy()} variant="secondary" onClick={() => apply(true)}>
                  {label("saveRaw")}
                </Button>
                <Button variant="ghost" onClick={() => setPreview(undefined)}>
                  {label("cancel")}
                </Button>
              </div>
            </div>
          )}
        </Show>
      </Card>
      <Card class="flex flex-col gap-3">
        <h2 class="font-semibold">{label("secrets")}</h2>
        <p class="text-secondary">{label("secretHelp")}</p>
        <form
          class="flex flex-col gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            const value = secret.value;
            secret.value = "";
            const name = slot().trim();
            const base = revision();
            if (!name || !value || !base || busy()) return;
            setPreview(undefined);
            void run(async () => {
              setNotice(
                await put(
                  "/api/config/secrets",
                  {
                    slot: name,
                    value:
                      name === "reliability.api_keys" ? value.split("\n").filter(Boolean) : value,
                  },
                  controller.signal,
                  { "If-Match": base },
                ),
              );
              await load();
            });
          }}
        >
          <label for="config-slot">
            {label("slot")}
            <Input
              id="config-slot"
              required
              class="w-full"
              value={slot()}
              onInput={(e) => setSlot(e.currentTarget.value)}
            />
          </label>
          <label for="config-secret">
            {label("secretValue")}
            <Input
              id="config-secret"
              ref={secret}
              required
              class="w-full"
              type="password"
              autocomplete="new-password"
            />
          </label>
          <Button type="submit" disabled={busy() || !revision()}>
            {label("storeSecret")}
          </Button>
        </form>
      </Card>
    </div>
  );
}
