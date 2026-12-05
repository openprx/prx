import { createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Drawer } from "../components/ui/drawer";
import { Input } from "../components/ui/input";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post, put } from "../lib/api";

type Config = {
  provider: string;
  model: string;
  autonomy: string;
  tools: string[];
  enabled: boolean;
  prompt?: string;
  approval_wait_secs?: number;
  limits?: unknown;
  parent?: string;
  profile?: unknown;
  skills?: string[];
  tool_approvals?: unknown;
};
type Agent = { name: string; revision: string; status: string; config: Config };
type Roster = { revision: string; agents: Agent[] };
type Catalog = {
  models: { provider: string; model: string }[];
  tools: { name: string; read_only: boolean }[];
  defaults: { autonomy: string };
};
type Targeted = {
  revision: string;
  configured: boolean;
  effective: boolean;
  restart_required: boolean;
};
type Draft = { name: string; revision: string; editing: boolean; config: Config };
const label = (key: string) => t(`agents.${key}` as MessageKey);
// Only fields accepted by the replace contract; never round-trip read-only metadata.
function editable(c: Config): Config {
  const {
    provider,
    model,
    autonomy,
    tools,
    enabled,
    prompt,
    approval_wait_secs,
    limits,
    parent,
    profile,
    skills,
    tool_approvals,
  } = c;
  return {
    provider,
    model,
    autonomy,
    tools,
    enabled,
    prompt,
    approval_wait_secs,
    limits,
    parent,
    profile,
    skills,
    tool_approvals,
  };
}
export function Agents() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [roster, setRoster] = createSignal<Roster>();
  const [catalog, setCatalog] = createSignal<Catalog>();
  const [targeted, setTargeted] = createSignal<Targeted>();
  const [draft, setDraft] = createSignal<Draft>();
  const [busy, setBusy] = createSignal(false);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal<unknown>();
  const [query, setQuery] = createSignal("");
  const refresh = async () => {
    setLoading(true);
    setError(undefined);
    try {
      const [r, c, s] = await Promise.all([
        get<Roster>("/api/agents", controller.signal),
        get<Catalog>("/api/agents/catalog", controller.signal),
        get<Targeted>("/api/gateway/targeted-agents", controller.signal),
      ]);
      setRoster(r);
      setCatalog(c);
      setTargeted(s);
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setLoading(false);
    }
  };
  void refresh();
  const mutate = async (work: () => Promise<unknown>) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    try {
      await work();
      setDraft(undefined);
      await refresh();
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  const open = (agent?: Agent, duplicate = false) => {
    const r = roster();
    if (!r) return;
    setDraft({
      name: duplicate ? "" : (agent?.name ?? ""),
      revision: agent?.revision ?? r.revision,
      editing: !!agent && !duplicate,
      config: agent
        ? editable(agent.config)
        : { provider: "", model: "", autonomy: "readonly", tools: [], enabled: true },
    });
  };
  const update = (patch: Partial<Config>) =>
    setDraft((d) => d && { ...d, config: { ...d.config, ...patch } });
  const save = (d: Draft) => {
    if (!d.editing && roster()?.agents.some((a) => a.name === d.name)) {
      setError(new Error(label("duplicateName")));
      return;
    }
    void mutate(() =>
      put(`/api/agents/${encodeURIComponent(d.name)}`, d.config, controller.signal, {
        "If-Match": d.revision,
      }),
    );
  };
  const remove = (a: Agent) => {
    const purge = a.status === "retired";
    if (!window.confirm(label(purge ? "purgeConfirm" : "retireConfirm"))) return;
    void mutate(() =>
      purge
        ? post(`/api/agents/${encodeURIComponent(a.name)}/purge`, {}, controller.signal, {
            "If-Match": a.revision,
            "Idempotency-Key": crypto.randomUUID(),
          })
        : del(`/api/agents/${encodeURIComponent(a.name)}`, controller.signal, {
            "If-Match": a.revision,
          }),
    );
  };
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("description")}</p>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {error() instanceof Error && !("status" in (error() as Error))
            ? (error() as Error).message
            : describeError(error())}
        </p>
      </Show>
      <Show when={targeted()}>
        {(s) => (
          <Card class="flex flex-wrap items-center gap-3">
            <strong>{label("targeted")}</strong>
            <Badge>{label(s().effective ? "enabled" : "disabled")}</Badge>
            <Show when={s().restart_required}>
              <span class="text-warning">{label("restart")}</span>
            </Show>
            <label class="flex items-center gap-2">
              <input
                type="checkbox"
                checked={s().configured}
                disabled={busy() || loading()}
                onChange={(e) => {
                  const enabled = e.currentTarget.checked;
                  const revision = s().revision;
                  void mutate(() =>
                    put("/api/gateway/targeted-agents", { enabled }, controller.signal, {
                      "If-Match": revision,
                    }),
                  );
                }}
              />
              {label("configured")}
            </label>
          </Card>
        )}
      </Show>
      <div class="flex flex-wrap gap-2">
        <Input
          aria-label={label("search")}
          placeholder={label("search")}
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
        <Button disabled={!roster() || loading() || busy()} onClick={() => open()}>
          {label("create")}
        </Button>
        <Button variant="secondary" disabled={loading() || busy()} onClick={() => void refresh()}>
          {label("refresh")}
        </Button>
      </div>
      <Show when={loading()}>
        <LoadingState />
      </Show>
      <Show when={!loading() && roster()?.agents.length === 0}>
        <EmptyState />
      </Show>
      <div class="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
        <For
          each={roster()?.agents.filter((a) =>
            `${a.name} ${a.config.provider} ${a.config.model}`
              .toLowerCase()
              .includes(query().toLowerCase()),
          )}
        >
          {(a) => (
            <Card class="flex min-w-0 flex-col gap-2">
              <h2 class="break-all font-semibold">
                <bdi>{a.name}</bdi>
              </h2>
              <div>
                <Badge>{label(a.status)}</Badge>
              </div>
              <p class="break-all text-secondary">
                <bdi>
                  {a.config.provider} / {a.config.model}
                </bdi>
              </p>
              <p>{label(a.config.autonomy)}</p>
              <p class="line-clamp-3 whitespace-pre-wrap break-words">{a.config.prompt}</p>
              <div class="flex flex-wrap gap-2">
                <Button
                  variant="secondary"
                  disabled={busy() || loading() || a.status === "retired"}
                  onClick={() => open(a)}
                >
                  {label("edit")}
                </Button>
                <Button
                  variant="secondary"
                  disabled={busy() || loading()}
                  onClick={() => open(a, true)}
                >
                  {label("duplicate")}
                </Button>
                <Button variant="danger" disabled={busy() || loading()} onClick={() => remove(a)}>
                  {label(a.status === "retired" ? "purge" : "retire")}
                </Button>
              </div>
            </Card>
          )}
        </For>
      </div>
      <Show when={draft()}>
        {(d) => (
          <Drawer
            title={label(d().editing ? "edit" : "create")}
            onClose={() => {
              if (!busy()) setDraft(undefined);
            }}
          >
            <form
              class="flex flex-col gap-3"
              onSubmit={(e) => {
                e.preventDefault();
                save(d());
              }}
            >
              <Show when={error()}>
                <p role="alert" class="text-danger">
                  {describeError(error())}
                </p>
              </Show>
              <fieldset disabled={busy()} class="flex flex-col gap-3">
                <label for="agents-name">
                  {label("name")}
                  <Input
                    id="agents-name"
                    class="w-full"
                    required
                    pattern="[a-z][a-z0-9_\-]{0,63}"
                    disabled={d().editing}
                    value={d().name}
                    onInput={(e) => {
                      const name = e.currentTarget.value;
                      setDraft((previous) => previous && { ...previous, name });
                    }}
                  />
                </label>
                <label>
                  {label("preset")}
                  <select
                    class="prx-input w-full"
                    value=""
                    onChange={(e) => {
                      if (!e.currentTarget.value) return;
                      const model = catalog()?.models[Number(e.currentTarget.value)];
                      if (model) update({ provider: model.provider, model: model.model });
                    }}
                  >
                    <option value="">{label("choosePreset")}</option>
                    <For each={catalog()?.models}>
                      {(m, i) => (
                        <option value={i()}>
                          {m.provider} / {m.model}
                        </option>
                      )}
                    </For>
                  </select>
                </label>
                <label for="agents-provider">
                  {label("provider")}
                  <Input
                    id="agents-provider"
                    class="w-full"
                    required
                    value={d().config.provider}
                    onInput={(e) => update({ provider: e.currentTarget.value })}
                  />
                </label>
                <label for="agents-model">
                  {label("model")}
                  <Input
                    id="agents-model"
                    class="w-full"
                    required
                    value={d().config.model}
                    onInput={(e) => update({ model: e.currentTarget.value })}
                  />
                </label>
                <label>
                  {label("prompt")}
                  <textarea
                    class="prx-input w-full"
                    rows={8}
                    value={d().config.prompt ?? ""}
                    onInput={(e) => update({ prompt: e.currentTarget.value || undefined })}
                  />
                </label>
                <label>
                  {label("autonomy")}
                  <select
                    class="prx-input w-full"
                    value={d().config.autonomy}
                    onChange={(e) => update({ autonomy: e.currentTarget.value })}
                  >
                    <For each={["readonly", "supervised", "full"]}>
                      {(v) => <option value={v}>{label(v)}</option>}
                    </For>
                  </select>
                </label>
                <label class="flex gap-2">
                  <input
                    type="checkbox"
                    checked={d().config.enabled}
                    onChange={(e) => update({ enabled: e.currentTarget.checked })}
                  />
                  {label("enabled")}
                </label>
                <fieldset class="flex flex-col gap-1">
                  <legend>{label("tools")}</legend>
                  <label class="flex gap-2">
                    <input
                      type="checkbox"
                      checked={d().config.tools.includes("*")}
                      onChange={(e) => update({ tools: e.currentTarget.checked ? ["*"] : [] })}
                    />
                    {label("allTools")}
                  </label>
                  <For each={catalog()?.tools}>
                    {(tool) => (
                      <label class="flex gap-2">
                        <input
                          type="checkbox"
                          disabled={d().config.tools.includes("*")}
                          checked={
                            d().config.tools.includes("*") || d().config.tools.includes(tool.name)
                          }
                          onChange={(e) => {
                            const current = d().config.tools;
                            update({
                              tools: e.currentTarget.checked
                                ? [...current, tool.name]
                                : current.filter((v) => v !== tool.name),
                            });
                          }}
                        />
                        <bdi>{tool.name}</bdi>
                      </label>
                    )}
                  </For>
                </fieldset>
              </fieldset>
              <Button type="submit" disabled={busy() || loading()}>
                {label("save")}
              </Button>
            </form>
          </Drawer>
        )}
      </Show>
    </div>
  );
}
