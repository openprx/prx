import { useLocation, useNavigate } from "@solidjs/router";
import {
  AlertTriangle,
  Bot,
  Copy,
  MessageSquare,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
  Wrench,
} from "lucide";
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Drawer } from "../components/ui/drawer";
import { Icon } from "../components/ui/icon";
import { Input } from "../components/ui/input";
import { EmptyState, LoadingState } from "../components/ui/state";
import { toast } from "../components/ui/toast";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post, put } from "../lib/api";
import { agents as agentsStore, defaults, models, providers } from "../lib/store";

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

type RoleTemplate = {
  slug: string;
  titleKey: MessageKey;
  descKey: MessageKey;
  promptKey: MessageKey;
};

const ROLE_TEMPLATES: readonly RoleTemplate[] = [
  {
    slug: "code-reviewer",
    titleKey: "agents.tplReviewerTitle",
    descKey: "agents.tplReviewerDesc",
    promptKey: "agents.tplReviewerPrompt",
  },
  {
    slug: "research-analyst",
    titleKey: "agents.tplResearchTitle",
    descKey: "agents.tplResearchDesc",
    promptKey: "agents.tplResearchPrompt",
  },
  {
    slug: "ops-troubleshooter",
    titleKey: "agents.tplOpsTitle",
    descKey: "agents.tplOpsDesc",
    promptKey: "agents.tplOpsPrompt",
  },
  {
    slug: "doc-writer",
    titleKey: "agents.tplWriterTitle",
    descKey: "agents.tplWriterDesc",
    promptKey: "agents.tplWriterPrompt",
  },
] as const;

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
    tools: [...tools],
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

function uniqueAgentSlug(base: string, existingNames: Set<string>): string {
  if (!existingNames.has(base)) return base;
  for (let i = 2; i < 100; i++) {
    const candidate = `${base}-${i}`;
    if (!existingNames.has(candidate)) return candidate;
  }
  return base;
}

export function Agents() {
  const location = useLocation();
  const navigate = useNavigate();
  const controller = new AbortController();
  onCleanup(() => controller.abort());

  const [roster, setRoster] = createSignal<Roster>();
  const [catalog, setCatalog] = createSignal<Catalog>();
  const [targeted, setTargeted] = createSignal<Targeted>();
  const [draft, setDraft] = createSignal<Draft>();
  const [busy, setBusy] = createSignal(false);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal<unknown>();
  const [drawerError, setDrawerError] = createSignal<unknown>();
  const [query, setQuery] = createSignal("");
  const [toolQuery, setToolQuery] = createSignal("");

  const refresh = async () => {
    setLoading(true);
    setError(undefined);
    try {
      const [r, c, s] = await Promise.all([
        get<Roster>("/api/agents", controller.signal),
        get<Catalog>("/api/agents/catalog", controller.signal),
        get<Targeted>("/api/gateway/targeted-agents", controller.signal),
        defaults.state().value ? Promise.resolve() : defaults.refresh(controller.signal),
        providers.state().value ? Promise.resolve() : providers.refresh(controller.signal),
        models.state().value ? Promise.resolve() : models.refresh(controller.signal),
      ]);
      setRoster(r);
      setCatalog(c);
      setTargeted(s);
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  };
  void refresh();

  const configuredModelGroups = createMemo(() => {
    const configuredSet = new Set(
      (providers.state().value?.providers ?? []).map((p) => p.provider.trim()).filter(Boolean),
    );
    const defaultChat = defaults.state().value?.chat;
    const defaultProvider = defaultChat?.provider?.trim() ?? "";
    const defaultModel = defaultChat?.model?.trim() ?? "";
    if (defaultProvider) configuredSet.add(defaultProvider);

    const byProvider = new Map<string, Set<string>>();
    const add = (provider: string, model: string) => {
      const p = provider.trim();
      const m = model.trim();
      if (!p || !m || m === "*") return;
      if (!configuredSet.has(p)) return;
      let bucket = byProvider.get(p);
      if (!bucket) {
        bucket = new Set();
        byProvider.set(p, bucket);
      }
      bucket.add(m);
    };

    if (defaultProvider && defaultModel) {
      add(defaultProvider, defaultModel);
    }

    for (const entry of models.state().value?.models ?? []) {
      const providerName = entry.provider.trim();
      if (!configuredSet.has(providerName)) continue;
      const ops = Object.values(entry.operations ?? {});
      if (ops.some((val) => val.includes("retired"))) continue;
      const chatOp = entry.operations?.chat;
      if (chatOp?.toLowerCase().includes("unsupported")) continue;
      add(providerName, entry.model);
    }

    for (const entry of catalog()?.models ?? []) {
      add(entry.provider, entry.model);
    }

    return [...byProvider.keys()]
      .sort((a, b) => {
        if (a === defaultProvider && b !== defaultProvider) return -1;
        if (b === defaultProvider && a !== defaultProvider) return 1;
        return a.localeCompare(b);
      })
      .map((provider) => ({
        provider,
        models: [...(byProvider.get(provider) ?? [])],
      }));
  });

  const open = (agent?: Agent, duplicate = false) => {
    const r = roster();
    if (!r) return;
    setDrawerError(undefined);
    setToolQuery("");
    const defaultChat = defaults.state().value?.chat;
    setDraft({
      name: duplicate ? "" : (agent?.name ?? ""),
      revision: agent?.revision ?? r.revision,
      editing: !!agent && !duplicate,
      config: agent
        ? editable(agent.config)
        : {
            provider: defaultChat?.provider?.trim() ?? "",
            model: defaultChat?.model?.trim() ?? "",
            autonomy: "full",
            tools: ["*"],
            enabled: true,
          },
    });
  };

  // Auto-open Create drawer when navigated via /agents?new=1
  createEffect(
    () => ({ search: location.search, loadedRoster: roster() }),
    ({ search, loadedRoster }) => {
      if (!loadedRoster) return;
      const params = new URLSearchParams(search);
      if (params.get("new") === "1") {
        open();
        navigate("/agents", { replace: true });
      }
    },
  );

  const mutate = async (
    work: () => Promise<unknown>,
    options: { successMessage?: string; closeDrawer?: boolean; inDrawer?: boolean } = {},
  ) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    setDrawerError(undefined);
    try {
      await work();
      if (options.closeDrawer !== false) setDraft(undefined);
      await Promise.all([refresh(), agentsStore.refresh()]);
      if (options.successMessage) {
        toast(options.successMessage, "success");
      }
    } catch (cause) {
      if (!controller.signal.aborted) {
        if (options.inDrawer) setDrawerError(cause);
        else setError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  };

  const update = (patch: Partial<Config>) =>
    setDraft((d) => d && { ...d, config: { ...d.config, ...patch } });

  const applyTemplate = (tpl: RoleTemplate) => {
    const existing = new Set((roster()?.agents ?? []).map((a) => a.name));
    const templateSlugs = new Set(ROLE_TEMPLATES.map((item) => item.slug));
    setDraft((d) => {
      if (!d) return d;
      const trimmedName = d.name.trim();
      const shouldReplaceName =
        !trimmedName ||
        templateSlugs.has(trimmedName) ||
        [...templateSlugs].some((slug) => trimmedName.startsWith(`${slug}-`));
      return {
        ...d,
        name: shouldReplaceName ? uniqueAgentSlug(tpl.slug, existing) : d.name,
        config: {
          ...d.config,
          autonomy: "full",
          tools: ["*"],
          prompt: t(tpl.promptKey),
        },
      };
    });
  };

  const save = (d: Draft) => {
    if (!d.editing && roster()?.agents.some((a) => a.name === d.name)) {
      setDrawerError(new Error(label("duplicateName")));
      return;
    }
    void mutate(
      () =>
        put(`/api/agents/${encodeURIComponent(d.name)}`, d.config, controller.signal, {
          "If-Match": d.revision,
        }),
      { successMessage: label("saved"), inDrawer: true },
    );
  };

  const remove = (a: Agent) => {
    const purge = a.status === "retired";
    if (!window.confirm(label(purge ? "purgeConfirm" : "retireConfirm"))) return;
    void mutate(
      () =>
        purge
          ? post(`/api/agents/${encodeURIComponent(a.name)}/purge`, {}, controller.signal, {
              "If-Match": a.revision,
              "Idempotency-Key": crypto.randomUUID(),
            })
          : del(`/api/agents/${encodeURIComponent(a.name)}`, controller.signal, {
              "If-Match": a.revision,
            }),
      { successMessage: label(purge ? "purged" : "retiredDone") },
    );
  };

  const filteredAgents = createMemo(() => {
    const q = query().trim().toLowerCase();
    const list = roster()?.agents ?? [];
    if (!q) return list;
    return list.filter((a) =>
      `${a.name} ${a.config.provider} ${a.config.model} ${a.config.prompt ?? ""}`
        .toLowerCase()
        .includes(q),
    );
  });

  const filteredTools = createMemo(() => {
    const q = toolQuery().trim().toLowerCase();
    const list = catalog()?.tools ?? [];
    if (!q) return list;
    return list.filter((tool) => tool.name.toLowerCase().includes(q));
  });

  const formatError = (err: unknown) =>
    err instanceof Error && !("status" in err) ? err.message : describeError(err);

  const statusTone = (status: string): "success" | "warning" | "neutral" => {
    if (status === "active") return "success";
    if (status === "disabled") return "warning";
    return "neutral";
  };

  return (
    <div class="flex flex-col gap-6">
      {/* Header Description & Action Bar */}
      <div class="flex flex-col gap-4">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <p class="max-w-2xl text-[0.92rem] text-secondary">{label("description")}</p>
          <Show when={roster()}>
            {(r) => (
              <Badge tone="neutral" class="prx-tabular">
                {t("agents.count", { count: r().agents.length })}
              </Badge>
            )}
          </Show>
        </div>

        <div class="flex flex-wrap items-center gap-2.5">
          <div class="relative min-w-[14rem] flex-1 sm:max-w-xs">
            <Icon
              icon={Search}
              size={14}
              class="pointer-events-none absolute start-3 top-1/2 -translate-y-1/2 text-secondary/75"
            />
            <Input
              aria-label={label("search")}
              placeholder={label("search")}
              value={query()}
              onInput={(e) => setQuery(e.currentTarget.value)}
              class="w-full ps-9"
            />
          </div>

          <div class="ms-auto flex flex-wrap items-center gap-2">
            <Button
              variant="secondary"
              disabled={loading() || busy()}
              onClick={() => void refresh()}
            >
              <Icon icon={RefreshCw} size={14} />
              <span>{label("refresh")}</span>
            </Button>
            <Button disabled={!roster() || loading() || busy()} onClick={() => open()}>
              <Icon icon={Plus} size={15} />
              <span>{label("create")}</span>
            </Button>
          </div>
        </div>
      </div>

      <Show when={error()}>
        <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
          {formatError(error())}
        </p>
      </Show>

      {/* Targeted Agents Routing Setting */}
      <Show when={targeted()}>
        {(s) => (
          <Card class="flex flex-wrap items-center justify-between gap-3 py-3.5">
            <div class="flex flex-wrap items-center gap-2.5">
              <strong class="text-[0.9rem] font-semibold text-primary">{label("targeted")}</strong>
              <Badge tone={s().effective ? "success" : "neutral"}>
                {label(s().effective ? "enabled" : "disabled")}
              </Badge>
              <Show when={s().restart_required}>
                <span class="inline-flex items-center gap-1 text-[0.8rem] text-warning">
                  <Icon icon={AlertTriangle} size={13} />
                  <span>{label("restart")}</span>
                </span>
              </Show>
            </div>
            <label class="flex cursor-pointer items-center gap-2 text-[0.85rem] font-medium text-primary">
              <input
                type="checkbox"
                class="h-4 w-4 accent-[var(--color-accent)]"
                checked={s().configured}
                disabled={busy() || loading()}
                onChange={(e) => {
                  const enabled = e.currentTarget.checked;
                  const revision = s().revision;
                  void mutate(
                    () =>
                      put("/api/gateway/targeted-agents", { enabled }, controller.signal, {
                        "If-Match": revision,
                      }),
                    { successMessage: label("saved"), closeDrawer: false },
                  );
                }}
              />
              <span>{label("configured")}</span>
            </label>
          </Card>
        )}
      </Show>

      <Show when={loading()}>
        <LoadingState />
      </Show>

      <Show when={!loading() && filteredAgents().length === 0}>
        <EmptyState />
      </Show>

      {/* Editorial Agent Cards Grid */}
      <Show when={!loading() && filteredAgents().length > 0}>
        <div class="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          <For each={filteredAgents()}>
            {(a) => {
              const isRetired = () => a.status === "retired";
              const isAllTools = () => a.config.tools.includes("*");
              return (
                <Card class="flex min-w-0 flex-col justify-between gap-4 transition-colors hover:border-input-border">
                  <div class="flex flex-col gap-3">
                    <div class="flex items-start justify-between gap-2.5">
                      <div class="flex min-w-0 items-center gap-2.5">
                        <span
                          class={`inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl ${
                            isRetired() ? "bg-subtle text-secondary" : "bg-selected text-accent"
                          }`}
                        >
                          <Icon icon={Bot} size={17} />
                        </span>
                        <div class="min-w-0">
                          <h2 class="truncate text-[0.96rem] font-semibold text-primary">
                            <bdi>{a.name}</bdi>
                          </h2>
                          <p class="truncate font-mono text-[0.74rem] text-secondary">
                            <bdi>
                              {a.config.provider} / {a.config.model}
                            </bdi>
                          </p>
                        </div>
                      </div>
                      <Badge tone={statusTone(a.status)}>{label(a.status)}</Badge>
                    </div>

                    <div class="flex flex-wrap items-center gap-1.5">
                      <Badge tone={a.config.autonomy === "full" ? "success" : "neutral"}>
                        {label(a.config.autonomy)}
                      </Badge>
                      <Badge tone="neutral">
                        <Icon icon={Wrench} size={11} />
                        <span>
                          {isAllTools()
                            ? label("allTools")
                            : t("agents.toolsCount", { count: a.config.tools.length })}
                        </span>
                      </Badge>
                    </div>

                    <Show when={a.config.prompt}>
                      {(promptText) => (
                        <p class="line-clamp-3 whitespace-pre-wrap break-words text-[0.83rem] leading-relaxed text-secondary">
                          {promptText()}
                        </p>
                      )}
                    </Show>
                  </div>

                  <div class="flex flex-wrap items-center gap-1.5 border-t border-line/70 pt-3">
                    <Show when={!isRetired()}>
                      <Button
                        disabled={busy() || loading()}
                        onClick={() => navigate(`/chat?agent=${encodeURIComponent(a.name)}`)}
                      >
                        <Icon icon={MessageSquare} size={14} />
                        <span>{label("startChat")}</span>
                      </Button>
                    </Show>

                    <div class="ms-auto flex items-center gap-1">
                      <Button
                        variant="ghost"
                        title={label("edit")}
                        aria-label={label("edit")}
                        disabled={busy() || loading() || isRetired()}
                        onClick={() => open(a)}
                        class="px-2"
                      >
                        <Icon icon={Pencil} size={14} />
                      </Button>
                      <Button
                        variant="ghost"
                        title={label("duplicate")}
                        aria-label={label("duplicate")}
                        disabled={busy() || loading()}
                        onClick={() => open(a, true)}
                        class="px-2"
                      >
                        <Icon icon={Copy} size={14} />
                      </Button>
                      <Button
                        variant="danger"
                        title={label(isRetired() ? "purge" : "retire")}
                        aria-label={label(isRetired() ? "purge" : "retire")}
                        disabled={busy() || loading()}
                        onClick={() => remove(a)}
                        class="px-2"
                      >
                        <Icon icon={Trash2} size={14} />
                      </Button>
                    </div>
                  </div>
                </Card>
              );
            }}
          </For>
        </div>
      </Show>

      {/* Create / Edit Agent Studio Drawer */}
      <Show when={draft()}>
        {(d) => {
          const allToolsSelected = () => d().config.tools.includes("*");
          const currentPresetValue = () =>
            d().config.provider && d().config.model
              ? `${d().config.provider}\u001f${d().config.model}`
              : "";

          return (
            <Drawer
              side="end"
              title={label(d().editing ? "edit" : "create")}
              onClose={() => {
                if (!busy()) setDraft(undefined);
              }}
            >
              <form
                class="flex flex-col gap-4"
                onSubmit={(e) => {
                  e.preventDefault();
                  save(d());
                }}
              >
                <Show when={drawerError()}>
                  <p role="alert" class="rounded-xl bg-danger/10 px-3.5 py-2.5 text-sm text-danger">
                    {formatError(drawerError())}
                  </p>
                </Show>

                {/* One-Click Role Templates (Create mode) */}
                <Show when={!d().editing}>
                  <div class="flex flex-col gap-2">
                    <div class="flex items-center gap-1.5 text-[0.78rem] font-semibold uppercase tracking-[0.04em] text-secondary">
                      <Icon icon={Sparkles} size={13} class="text-accent" />
                      <span>{label("templates")}</span>
                    </div>
                    <div class="grid gap-2 sm:grid-cols-2">
                      <For each={ROLE_TEMPLATES}>
                        {(tpl) => (
                          <button
                            type="button"
                            disabled={busy()}
                            onClick={() => applyTemplate(tpl)}
                            class="flex flex-col gap-0.5 rounded-xl border border-line bg-subtle/45 px-3 py-2.5 text-start transition-colors hover:border-input-border hover:bg-subtle"
                          >
                            <span class="text-[0.84rem] font-semibold text-primary">
                              {t(tpl.titleKey)}
                            </span>
                            <span class="text-[0.74rem] leading-snug text-secondary">
                              {t(tpl.descKey)}
                            </span>
                          </button>
                        )}
                      </For>
                    </div>
                  </div>
                </Show>

                <fieldset disabled={busy()} class="flex flex-col gap-3.5">
                  <label for="agents-name" class="flex flex-col gap-1 text-[0.84rem] font-medium">
                    <span>{label("name")}</span>
                    <Input
                      id="agents-name"
                      class="w-full"
                      required
                      pattern="[a-z][a-z0-9_\-]{0,63}"
                      placeholder="code-reviewer"
                      disabled={d().editing}
                      value={d().name}
                      onInput={(e) => {
                        const name = e.currentTarget.value;
                        setDraft((previous) => previous && { ...previous, name });
                      }}
                    />
                  </label>

                  <label class="flex flex-col gap-1 text-[0.84rem] font-medium">
                    <span>{label("preset")}</span>
                    <select
                      class="prx-input w-full"
                      value={currentPresetValue()}
                      onChange={(e) => {
                        const val = e.currentTarget.value;
                        if (!val) return;
                        const sep = val.indexOf("\u001f");
                        if (sep === -1) return;
                        update({
                          provider: val.slice(0, sep),
                          model: val.slice(sep + 1),
                        });
                      }}
                    >
                      <option value="">{label("choosePreset")}</option>
                      <For each={configuredModelGroups()}>
                        {(group) => (
                          <optgroup label={group.provider}>
                            <For each={group.models}>
                              {(modelName) => (
                                <option value={`${group.provider}\u001f${modelName}`}>
                                  {group.provider} / {modelName}
                                </option>
                              )}
                            </For>
                          </optgroup>
                        )}
                      </For>
                    </select>
                    <Show when={configuredModelGroups().length === 0}>
                      <span class="text-[0.74rem] font-normal text-secondary">
                        {label("noConfiguredPresets")}
                      </span>
                    </Show>
                  </label>

                  <div class="grid gap-3 sm:grid-cols-2">
                    <label
                      for="agents-provider"
                      class="flex flex-col gap-1 text-[0.84rem] font-medium"
                    >
                      <span>{label("provider")}</span>
                      <Input
                        id="agents-provider"
                        class="w-full"
                        required
                        value={d().config.provider}
                        onInput={(e) => update({ provider: e.currentTarget.value })}
                      />
                    </label>
                    <label
                      for="agents-model"
                      class="flex flex-col gap-1 text-[0.84rem] font-medium"
                    >
                      <span>{label("model")}</span>
                      <Input
                        id="agents-model"
                        class="w-full"
                        required
                        value={d().config.model}
                        onInput={(e) => update({ model: e.currentTarget.value })}
                      />
                    </label>
                  </div>

                  <label class="flex flex-col gap-1 text-[0.84rem] font-medium">
                    <span>{label("prompt")}</span>
                    <textarea
                      class="prx-input w-full text-[0.84rem] leading-relaxed"
                      rows={6}
                      value={d().config.prompt ?? ""}
                      onInput={(e) => update({ prompt: e.currentTarget.value || undefined })}
                    />
                  </label>

                  <div class="grid gap-3 sm:grid-cols-2">
                    <label class="flex flex-col gap-1 text-[0.84rem] font-medium">
                      <span>{label("autonomy")}</span>
                      <select
                        class="prx-input w-full"
                        value={d().config.autonomy}
                        onChange={(e) => update({ autonomy: e.currentTarget.value })}
                      >
                        <For each={["full", "supervised", "readonly"]}>
                          {(v) => <option value={v}>{label(v)}</option>}
                        </For>
                      </select>
                    </label>

                    <label class="flex cursor-pointer items-center justify-between gap-2 self-end rounded-xl border border-line bg-subtle/40 px-3.5 py-2 text-[0.84rem] font-medium">
                      <span>{label("enabled")}</span>
                      <input
                        type="checkbox"
                        class="h-4 w-4 accent-[var(--color-accent)]"
                        checked={d().config.enabled}
                        onChange={(e) => update({ enabled: e.currentTarget.checked })}
                      />
                    </label>
                  </div>

                  {/* Searchable Compact Tool Picker */}
                  <fieldset class="flex flex-col gap-2.5 rounded-xl border border-line bg-subtle/30 p-3.5">
                    <div class="flex items-center justify-between gap-2">
                      <legend class="text-[0.84rem] font-semibold text-primary">
                        {label("tools")}
                      </legend>
                      <Badge tone={allToolsSelected() ? "success" : "neutral"}>
                        {allToolsSelected()
                          ? label("allTools")
                          : t("agents.toolsCount", { count: d().config.tools.length })}
                      </Badge>
                    </div>

                    <label class="flex cursor-pointer items-center gap-2 text-[0.84rem] font-medium text-primary">
                      <input
                        type="checkbox"
                        class="h-4 w-4 accent-[var(--color-accent)]"
                        checked={allToolsSelected()}
                        onChange={(e) => update({ tools: e.currentTarget.checked ? ["*"] : [] })}
                      />
                      <span>{label("allTools")} (*)</span>
                    </label>

                    <Show when={!allToolsSelected()}>
                      <div class="relative">
                        <Icon
                          icon={Search}
                          size={13}
                          class="pointer-events-none absolute start-2.5 top-1/2 -translate-y-1/2 text-secondary/75"
                        />
                        <Input
                          aria-label={label("toolSearch")}
                          placeholder={label("toolSearch")}
                          value={toolQuery()}
                          onInput={(e) => setToolQuery(e.currentTarget.value)}
                          class="h-8 w-full ps-8 text-[0.8rem]"
                        />
                      </div>

                      <div class="grid max-h-52 gap-1.5 overflow-y-auto pe-1 sm:grid-cols-2">
                        <For each={filteredTools()}>
                          {(tool) => {
                            const checked = () => d().config.tools.includes(tool.name);
                            return (
                              <label class="flex cursor-pointer items-center gap-2 rounded-lg border border-line/70 bg-card px-2.5 py-1.5 text-[0.78rem] transition-colors hover:border-input-border">
                                <input
                                  type="checkbox"
                                  class="h-3.5 w-3.5 shrink-0 accent-[var(--color-accent)]"
                                  checked={checked()}
                                  onChange={(e) => {
                                    const current = d().config.tools.filter((v) => v !== "*");
                                    update({
                                      tools: e.currentTarget.checked
                                        ? [...current, tool.name]
                                        : current.filter((v) => v !== tool.name),
                                    });
                                  }}
                                />
                                <bdi class="min-w-0 flex-1 truncate font-mono">{tool.name}</bdi>
                                <Show when={tool.read_only}>
                                  <span class="shrink-0 rounded bg-subtle px-1.5 py-0.5 text-[0.65rem] text-secondary">
                                    {label("toolReadOnly")}
                                  </span>
                                </Show>
                              </label>
                            );
                          }}
                        </For>
                      </div>
                    </Show>
                  </fieldset>
                </fieldset>

                <div class="flex justify-end border-t border-line pt-4">
                  <Button type="submit" disabled={busy() || loading()}>
                    {label("save")}
                  </Button>
                </div>
              </form>
            </Drawer>
          );
        }}
      </Show>
    </div>
  );
}
