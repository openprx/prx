import { createSignal, For, onCleanup, Show } from "solid-js";
import { type MessageKey, t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import { ApiError, getWithHeaders, post, put } from "../../lib/api";
import { Button } from "../ui/button";
import { Card } from "../ui/card";
import { Input } from "../ui/input";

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

export function RawConfigEditor(props: { onConfigMutated?: () => void }) {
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
      if (!controller.signal.aborted) setBusy(false);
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
      if (!result.revision || `"${result.revision}"` !== base) {
        throw new ApiError(409, label("stale"));
      }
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
    ) {
      return;
    }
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
      props.onConfigMutated?.();
    });
  };

  void run(load);

  return (
    <div class="flex flex-col gap-4">
      <p class="text-[0.88rem] text-secondary">{label("description")}</p>
      <Show when={error()}>
        <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={busy()}>
        <p role="status" class="text-sm text-secondary">
          {label("busy")}
        </p>
      </Show>
      <Show when={notice()}>
        <Card>
          <pre dir="ltr" class="overflow-auto whitespace-pre-wrap break-words text-[0.8rem]">
            {JSON.stringify(notice(), null, 2)}
          </pre>
        </Card>
      </Show>

      <Card class="flex flex-col gap-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h2 class="text-[0.98rem] font-semibold text-primary">{label("files")}</h2>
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
                  props.onConfigMutated?.();
                })
              }
            >
              {label("reload")}
            </Button>
          </div>
        </div>
        <p class="break-all text-[0.78rem] text-secondary">
          {label("revision")}: <bdi class="font-mono">{revision() || "—"}</bdi>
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
                <p
                  role="status"
                  class="rounded-lg bg-subtle px-3 py-2 text-[0.82rem] text-secondary"
                >
                  {label("readOnly")}
                </p>
              </Show>
              <label class="flex flex-col gap-1.5 text-[0.84rem] font-medium text-primary">
                <span>{label("toml")}</span>
                <textarea
                  dir="ltr"
                  class="prx-input w-full font-mono text-[0.82rem]"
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
              <div>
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
              </div>
            </>
          )}
        </Show>

        <Show when={preview()}>
          {(p) => (
            <div class="flex flex-col gap-2 rounded-xl border border-line bg-subtle/40 p-4">
              <h3 class="text-[0.9rem] font-semibold text-primary">
                {label("preview")} · <bdi>{p().plan.risk}</bdi>
              </h3>
              <pre dir="ltr" class="overflow-auto whitespace-pre-wrap break-words text-[0.8rem]">
                {p().plan.plan}
              </pre>
              <details class="text-[0.82rem] text-secondary">
                <summary class="cursor-pointer font-medium text-primary">
                  {label("details")}
                </summary>
                <pre
                  dir="ltr"
                  class="mt-2 overflow-auto whitespace-pre-wrap break-words text-[0.78rem]"
                >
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
              <div class="flex flex-wrap gap-2 pt-1">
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
        <h2 class="text-[0.98rem] font-semibold text-primary">{label("secrets")}</h2>
        <p class="text-[0.86rem] text-secondary">{label("secretHelp")}</p>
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
              props.onConfigMutated?.();
            });
          }}
        >
          <label
            for="config-slot"
            class="flex flex-col gap-1.5 text-[0.84rem] font-medium text-primary"
          >
            <span>{label("slot")}</span>
            <Input
              id="config-slot"
              required
              class="w-full"
              value={slot()}
              onInput={(e) => setSlot(e.currentTarget.value)}
            />
          </label>
          <label
            for="config-secret"
            class="flex flex-col gap-1.5 text-[0.84rem] font-medium text-primary"
          >
            <span>{label("secretValue")}</span>
            <Input
              id="config-secret"
              ref={secret}
              required
              class="w-full"
              type="password"
              autocomplete="new-password"
            />
          </label>
          <div>
            <Button type="submit" disabled={busy() || !revision()}>
              {label("storeSecret")}
            </Button>
          </div>
        </form>
      </Card>
    </div>
  );
}
