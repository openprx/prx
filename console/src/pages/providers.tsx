import { createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { Modal } from "../components/ui/modal";
import { EmptyState, ErrorState, LoadingState } from "../components/ui/state";
import { t } from "../i18n";
import { ApiError, del, get, patch, post, put } from "../lib/api";

type Provider = {
  provider: string;
  identity: string;
  default: boolean;
  fallback: boolean;
  endpoint: string | null;
  used_by: string[];
};
type Runtime = {
  id: string;
  name: string;
  port: number;
  base_url: string;
  online: boolean;
  latency_ms: number | null;
};
type Probe = { os: string; runtimes: Runtime[] };
type Detail = {
  provider: Provider;
  credentials: { references: { id: string }[]; guidance: string };
};
type Report = {
  model: string;
  local: { resolved: boolean; detail: string };
  live: {
    reachable: boolean;
    http_status_class: string | null;
    model_listed: boolean | null;
    models_listed: number;
    latency_ms: number;
    error: string | null;
  } | null;
};
const pathFor = (id: string) => `/api/providers/${encodeURIComponent(id)}` as const;
const catalog = [
  "openrouter",
  "anthropic",
  "openai",
  "openai-codex",
  "gemini",
  "venice",
  "vercel",
  "cloudflare",
  "moonshot",
  "kimi-code",
  "synthetic",
  "opencode",
  "zai",
  "glm",
  "minimax",
  "bedrock",
  "qianfan",
  "qwen",
  "groq",
  "mistral",
  "xai",
  "deepseek",
  "together",
  "fireworks",
  "perplexity",
  "cohere",
  "copilot",
  "litellm",
  "huggingface",
  "nvidia",
  "ovhcloud",
  "docker-model-runner",
  "foundry-local",
  "lemonade",
  "omlx",
  "vllm-mlx",
  "tensvode",
];
const safeUrl = (value: string) => {
  try {
    const url = new URL(value);
    return (
      ["http:", "https:"].includes(url.protocol) &&
      !url.username &&
      !url.password &&
      !url.search &&
      !url.hash &&
      !value.includes("[REDACTED]")
    );
  } catch {
    return false;
  }
};
const safeId = (id: string) => {
  const custom = /^(?:custom|anthropic-custom):(.+)$/.exec(id);
  return custom ? safeUrl(custom[1] ?? "") : /^[a-z0-9][a-z0-9_-]*$/i.test(id);
};
const failure = (error: unknown) =>
  error instanceof ApiError ? `${error.message}: ${error.reason ?? ""}` : t("providers.failed");

export function Providers() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [rows, setRows] = createSignal<Provider[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [listError, setListError] = createSignal("");
  const [probe, setProbe] = createSignal<Probe>();
  const [probing, setProbing] = createSignal(true);
  const [probeError, setProbeError] = createSignal("");
  const [circuits, setCircuits] = createSignal<{ provider: string; state: string }[]>([]);
  const [draft, setDraft] = createSignal("");
  const [selected, setSelected] = createSignal<Provider>();
  const [endpoint, setEndpoint] = createSignal("");
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [notice, setNotice] = createSignal("");
  const [detail, setDetail] = createSignal<Detail>();
  const [report, setReport] = createSignal<Report>();
  const [model, setModel] = createSignal("");
  const [remove, setRemove] = createSignal<{ id: string; name?: string }>();
  let password: HTMLInputElement | undefined;
  let detailVersion = 0;
  let listVersion = 0;
  let probeVersion = 0;
  const clearPassword = () => {
    if (password) password.value = "";
  };
  onCleanup(clearPassword);
  const refresh = async () => {
    const version = ++listVersion;
    setLoading(true);
    setListError("");
    try {
      const result = await get<{ providers: Provider[] }>("/api/providers", controller.signal);
      if (version === listVersion) setRows(result.providers);
    } catch (cause) {
      if (version === listVersion) setListError(failure(cause));
    } finally {
      if (version === listVersion) setLoading(false);
    }
    try {
      const result = await get<{ provider_circuits: { provider: string; state: string }[] }>(
        "/api/status",
        controller.signal,
      );
      if (version === listVersion) setCircuits(result.provider_circuits);
    } catch {
      if (version === listVersion) setCircuits([]);
    }
  };
  const refreshProbe = async () => {
    const version = ++probeVersion;
    setProbing(true);
    setProbeError("");
    try {
      const result = await get<Probe>("/api/providers/local/probe", controller.signal);
      if (version === probeVersion) setProbe(result);
    } catch (cause) {
      if (version === probeVersion) {
        setProbe(undefined);
        setProbeError(failure(cause));
      }
    } finally {
      if (version === probeVersion) setProbing(false);
    }
  };
  const loadDetail = async (id: string) => {
    const version = ++detailVersion;
    setDetail(undefined);
    try {
      const result = await get<Detail>(pathFor(id), controller.signal);
      if (version === detailVersion) setDetail(result);
    } catch (cause) {
      if (version === detailVersion) setError(failure(cause));
    }
  };
  const choose = (row?: Provider) => {
    clearPassword();
    ++detailVersion;
    setSelected(row);
    setDetail(undefined);
    setReport(undefined);
    setModel("");
    setError("");
    setNotice("");
    setEndpoint(row?.endpoint && safeUrl(row.endpoint) ? row.endpoint : "");
    if (row && safeId(row.provider)) void loadDetail(row.provider);
  };
  const perform = async (action: () => Promise<unknown>) => {
    if (busy()) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await action();
    } catch (cause) {
      setError(failure(cause));
    } finally {
      setBusy(false);
    }
  };
  const add = (id: string) =>
    perform(async () => {
      if (!safeId(id)) {
        setError(t("providers.invalid"));
        return;
      }
      await post("/api/providers", { provider: id }, controller.signal);
      setDraft("");
      setNotice(t("providers.saved"));
      await refresh();
    });
  const connect = (runtime: Runtime) => {
    const id =
      runtime.id === "mlx"
        ? "mlx-lm"
        : ["ollama", "lmstudio", "llamacpp", "vllm", "sglang", "exo", "tensvode"].includes(
              runtime.id,
            )
          ? runtime.id
          : `custom:${runtime.base_url}`;
    const existing = rows().find((row) => row.provider === id || row.identity === `catalog:${id}`);
    choose(existing);
    setDraft(id);
  };
  void refresh();
  void refreshProbe();
  return (
    <div class="flex flex-col gap-4">
      <Card class="flex flex-col gap-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h2 class="font-semibold">{t("providers.local")}</h2>
          <Show when={probe()}>{(data) => <Badge>{data().os}</Badge>}</Show>
          <Button variant="secondary" disabled={probing()} onClick={() => void refreshProbe()}>
            {t("providers.refreshProbe")}
          </Button>
        </div>
        <p class="text-secondary">{t("providers.probeHint")}</p>
        <Show when={probing()}>
          <LoadingState />
        </Show>
        <Show when={probeError()}>
          <ErrorState text={probeError()} onRetry={() => void refreshProbe()} />
        </Show>
        <div class="grid gap-2 sm:grid-cols-2 xl:grid-cols-3">
          <For each={probe()?.runtimes ?? []}>
            {(runtime) => (
              <Card class="flex flex-col gap-2">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <strong>{runtime.name}</strong>
                  <Badge tone={runtime.online ? "success" : "neutral"}>
                    {t(runtime.online ? "providers.online" : "providers.offline")}
                  </Badge>
                </div>
                <p class="text-secondary">
                  {t("providers.port")}: <bdi>{runtime.port}</bdi> · {t("providers.latency")}:{" "}
                  <bdi>{runtime.latency_ms == null ? "—" : `${runtime.latency_ms} ms`}</bdi>
                </p>
                <p class="break-all text-secondary">
                  <bdi>{runtime.base_url}</bdi>
                </p>
                <Button variant="secondary" disabled={busy()} onClick={() => connect(runtime)}>
                  {t("providers.connect")}
                </Button>
              </Card>
            )}
          </For>
        </div>
      </Card>
      <div class="grid gap-4 lg:grid-cols-2">
        <div class="flex min-w-0 flex-col gap-3">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <h2 class="font-semibold">{t("providers.configured")}</h2>
            <Button
              variant="secondary"
              disabled={loading() || busy()}
              onClick={() => void refresh()}
            >
              {t("providers.refresh")}
            </Button>
          </div>
          <Show when={loading()}>
            <LoadingState />
          </Show>
          <Show when={listError()}>
            <ErrorState text={listError()} onRetry={() => void refresh()} />
          </Show>
          <Show when={!loading() && !listError() && !rows().length}>
            <EmptyState />
          </Show>
          <For each={rows()}>
            {(row) => (
              <Card class="flex flex-col gap-2">
                <strong class="break-all">
                  <bdi>{row.provider}</bdi>
                </strong>
                <div class="flex flex-wrap gap-2">
                  <Show when={row.default}>
                    <Badge tone="success">{t("providers.default")}</Badge>
                  </Show>
                  <Show when={row.fallback}>
                    <Badge>{t("providers.fallback")}</Badge>
                  </Show>
                  <Show when={circuits().find((item) => item.provider === row.provider)}>
                    {(circuit) => (
                      <Badge tone={circuit().state === "closed" ? "success" : "warning"}>
                        {t("providers.circuit")}: {circuit().state}
                      </Badge>
                    )}
                  </Show>
                </div>
                <Show when={row.endpoint}>
                  <p class="break-all text-secondary">
                    <bdi>{row.endpoint}</bdi>
                  </p>
                </Show>
                <For each={row.used_by}>
                  {(use) => (
                    <p class="break-all text-secondary">
                      <bdi>{use}</bdi>
                    </p>
                  )}
                </For>
                <div class="flex flex-wrap gap-2">
                  <Button
                    variant="secondary"
                    disabled={busy() || !safeId(row.provider)}
                    onClick={() => choose(row)}
                  >
                    {t("providers.manage")}
                  </Button>
                  <Button
                    variant="danger"
                    disabled={busy() || row.default || !safeId(row.provider)}
                    onClick={() => setRemove({ id: row.provider })}
                  >
                    {t("providers.delete")}
                  </Button>
                </div>
              </Card>
            )}
          </For>
        </div>
        <div class="flex min-w-0 flex-col gap-3">
          <Show when={error()}>
            <p role="alert" class="text-danger">
              {error()}
            </p>
          </Show>
          <Show when={notice()}>
            <p role="status">{notice()}</p>
          </Show>
          <Card>
            <form
              class="flex flex-col gap-3"
              onSubmit={(event) => {
                event.preventDefault();
                void add(draft().trim());
              }}
            >
              <h2 class="font-semibold">{t("providers.add")}</h2>
              <label for="providers-catalog" class="flex flex-col gap-1">
                {t("providers.catalog")}
                <Input
                  id="providers-catalog"
                  required
                  list="provider-catalog"
                  value={draft()}
                  disabled={busy()}
                  onInput={(event) => setDraft(event.currentTarget.value)}
                  placeholder="openai / custom:http://127.0.0.1:8080/v1"
                />
              </label>
              <datalist id="provider-catalog">
                <For each={catalog}>{(id) => <option value={id} />}</For>
              </datalist>
              <p class="text-secondary">{t("providers.addHint")}</p>
              <Button type="submit" disabled={busy()}>
                {t("providers.add")}
              </Button>
            </form>
          </Card>
          <Show when={selected()}>
            {(row) => (
              <Card class="flex flex-col gap-3">
                <div class="flex items-center justify-between gap-2">
                  <h2 class="break-all font-semibold">
                    <bdi>{row().provider}</bdi>
                  </h2>
                  <Button disabled={busy()} variant="ghost" onClick={() => choose()}>
                    {t("common.close")}
                  </Button>
                </div>
                <Show when={row().default}>
                  <form
                    class="flex flex-col gap-2"
                    onSubmit={(event) => {
                      event.preventDefault();
                      const id = row().provider;
                      const url = endpoint().trim();
                      void perform(async () => {
                        if (url && !safeUrl(url)) {
                          setError(t("providers.invalid"));
                          return;
                        }
                        await patch(pathFor(id), { api_url: url || null }, controller.signal);
                        setNotice(t("providers.saved"));
                        await refresh();
                      });
                    }}
                  >
                    <label for="providers-endpoint" class="flex flex-col gap-1">
                      {t("providers.endpoint")}
                      <Input
                        id="providers-endpoint"
                        value={endpoint()}
                        disabled={busy()}
                        onInput={(event) => setEndpoint(event.currentTarget.value)}
                      />
                    </label>
                    <p class="text-secondary">{t("providers.endpointHint")}</p>
                    <Button type="submit" disabled={busy()}>
                      {t("providers.save")}
                    </Button>
                  </form>
                </Show>
                <h3 class="font-semibold">{t("providers.credential")}</h3>
                <Show when={detail()}>
                  {(data) => (
                    <>
                      <p class="text-secondary">{data().credentials.guidance}</p>
                      <For each={data().credentials.references}>
                        {(reference) => (
                          <div class="flex flex-wrap items-center gap-2">
                            <Badge>
                              <bdi>{reference.id}</bdi>
                            </Badge>
                            <Button
                              variant="danger"
                              disabled={busy()}
                              onClick={() => {
                                clearPassword();
                                setRemove({
                                  id: row().provider,
                                  name: reference.id.replace(/^cred-/, ""),
                                });
                              }}
                            >
                              {t("providers.deleteCredential")}
                            </Button>
                          </div>
                        )}
                      </For>
                    </>
                  )}
                </Show>
                <form
                  class="flex flex-col gap-2"
                  onSubmit={(event) => {
                    event.preventDefault();
                    const id = row().provider;
                    const fields = new FormData(event.currentTarget);
                    const value = password?.value ?? "";
                    clearPassword();
                    const name = String(fields.get("name") ?? "").trim();
                    if (
                      !value.trim() ||
                      /^\*+$/.test(value.trim()) ||
                      value.includes("[REDACTED]")
                    ) {
                      setError(t("providers.invalidCredential"));
                      return;
                    }
                    void perform(async () => {
                      try {
                        await put(
                          `${pathFor(id)}/credential`,
                          { value, ...(name ? { name } : {}) },
                          controller.signal,
                        );
                      } catch (cause) {
                        setError(cause instanceof ApiError ? cause.message : t("providers.failed"));
                        return;
                      }
                      setNotice(t("providers.saved"));
                      await loadDetail(id);
                    });
                  }}
                >
                  <label for="providers-credentialName" class="flex flex-col gap-1">
                    {t("providers.credentialName")}
                    <Input
                      id="providers-credentialName"
                      name="name"
                      pattern="[a-z0-9][a-z0-9\\-]{0,47}"
                      maxlength={48}
                      required={!row().identity.startsWith("catalog:")}
                      disabled={busy()}
                    />
                  </label>
                  <label for="providers-credentialValue" class="flex flex-col gap-1">
                    {t("providers.credentialValue")}
                    <Input
                      id="providers-credentialValue"
                      ref={(element) => {
                        password = element;
                      }}
                      type="password"
                      autocomplete="new-password"
                      required
                      disabled={busy()}
                    />
                  </label>
                  <div class="flex gap-2">
                    <Button type="submit" disabled={busy()}>
                      {t("providers.saveCredential")}
                    </Button>
                    <Button variant="secondary" disabled={busy()} onClick={clearPassword}>
                      {t("providers.clear")}
                    </Button>
                  </div>
                </form>
                <form
                  class="flex flex-col gap-2"
                  onSubmit={(event) => {
                    event.preventDefault();
                    const id = row().provider;
                    const requested = model().trim();
                    clearPassword();
                    setReport(undefined);
                    void perform(async () =>
                      setReport(
                        await post<Report>(
                          `${pathFor(id)}/test`,
                          { live: true, ...(requested ? { model: requested } : {}) },
                          controller.signal,
                        ),
                      ),
                    );
                  }}
                >
                  <label for="providers-testModel" class="flex flex-col gap-1">
                    {t("providers.testModel")}
                    <Input
                      id="providers-testModel"
                      value={model()}
                      disabled={busy()}
                      onInput={(event) => setModel(event.currentTarget.value)}
                    />
                  </label>
                  <Button type="submit" disabled={busy()}>
                    {t("providers.test")}
                  </Button>
                </form>
                <Show when={report()}>
                  {(result) => (
                    <div class="flex flex-col gap-2" role="status">
                      <Badge tone={result().local.resolved ? "success" : "danger"}>
                        {t(result().local.resolved ? "providers.resolved" : "providers.refused")}
                      </Badge>
                      <p class="break-words">{result().local.detail}</p>
                      <Show when={result().live} fallback={<p>{t("providers.noLive")}</p>}>
                        {(live) => (
                          <>
                            <Badge
                              tone={
                                live().reachable &&
                                live().http_status_class === "2xx" &&
                                !live().error
                                  ? "success"
                                  : "danger"
                              }
                            >
                              {live().http_status_class ?? t("providers.unreachable")}
                            </Badge>
                            <p>
                              {t("providers.latency")}: {live().latency_ms} ms ·{" "}
                              {t("providers.modelsListed")}: {live().models_listed}
                            </p>
                            <Show when={live().model_listed !== null}>
                              <p>
                                {t(
                                  live().model_listed
                                    ? "providers.modelFound"
                                    : "providers.modelMissing",
                                )}
                              </p>
                            </Show>
                            <Show when={live().error}>
                              <p class="break-words text-danger">{live().error}</p>
                            </Show>
                          </>
                        )}
                      </Show>
                    </div>
                  )}
                </Show>
              </Card>
            )}
          </Show>
        </div>
      </div>
      <Show when={remove()}>
        {(target) => (
          <Modal
            title={t(target().name ? "providers.deleteCredential" : "providers.delete")}
            onClose={() => {
              if (!busy()) setRemove(undefined);
            }}
          >
            <p>
              {t("providers.confirmDelete")}: <bdi>{target().name ?? target().id}</bdi>
            </p>
            <div class="flex gap-2">
              <Button
                variant="danger"
                disabled={busy()}
                onClick={() => {
                  const { id, name } = target();
                  setRemove(undefined);
                  void perform(async () => {
                    if (name) {
                      await del(
                        `${pathFor(id)}/credential?name=${encodeURIComponent(name)}`,
                        controller.signal,
                      );
                      await loadDetail(id);
                    } else {
                      await del(pathFor(id), controller.signal);
                      choose();
                      await refresh();
                    }
                    setNotice(t("providers.deleted"));
                  });
                }}
              >
                {t("providers.delete")}
              </Button>
              <Button variant="secondary" onClick={() => setRemove(undefined)}>
                {t("common.close")}
              </Button>
            </div>
          </Modal>
        )}
      </Show>
    </div>
  );
}
