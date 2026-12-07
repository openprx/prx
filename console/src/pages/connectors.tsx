import {
  AlertTriangle,
  CheckCircle2,
  KeyRound,
  Layers,
  Plug,
  Plus,
  RefreshCw,
  Search,
  Settings2,
  Sparkles,
  Wrench,
} from "lucide";
import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import {
  ConnectorSetupDrawer,
  CustomConnectorDrawer,
  type CustomTransportFormState,
  connectorCategoryLabel,
  connectorStatusBadge,
} from "../components/connectors/ConnectorSetupDrawer";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { Input } from "../components/ui/input";
import { EmptyState, LoadingState } from "../components/ui/state";
import { toast } from "../components/ui/toast";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import {
  type ComposioAccountSummary,
  type ConnectorCategory,
  type ConnectorSpecSummary,
  type ConnectorsListResponse,
  deleteConnector,
  listConnectors,
  probeComposioAccounts,
  type SaveConnectorRequest,
  saveConnector,
} from "../lib/api";
import { status } from "../lib/store";

type CategoryFilter = "all" | ConnectorCategory;

const CATEGORY_TABS: readonly { id: CategoryFilter; labelKey: MessageKey }[] = [
  { id: "all", labelKey: "connectors.category.all" },
  { id: "oauth_hub", labelKey: "connectors.category.oauth_hub" },
  { id: "productivity", labelKey: "connectors.category.productivity" },
  { id: "dev", labelKey: "connectors.category.dev" },
  { id: "communication", labelKey: "connectors.category.communication" },
  { id: "data", labelKey: "connectors.category.data" },
  { id: "custom", labelKey: "connectors.category.custom" },
];

function connectorMonogram(name: string): string {
  const words = name
    .trim()
    .split(/[\s_-]+/)
    .filter(Boolean);
  if (words.length >= 2) {
    return `${words[0]?.[0] ?? ""}${words[1]?.[0] ?? ""}`.toUpperCase();
  }
  return name.trim().slice(0, 2).toUpperCase() || "MC";
}

function isMaskedPlaceholder(value: string): boolean {
  const trimmed = value.trim();
  return trimmed === "***" || /^\*{3,}$/.test(trimmed) || /^•{3,}$/.test(trimmed);
}

function parseCustomArgs(raw: string): string[] {
  const lines = raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (lines.length > 1) return lines;
  const first = lines[0];
  if (first) return first.split(/\s+/).filter(Boolean);
  return [];
}

function sanitizeCustomId(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
}

export function Connectors() {
  const controller = new AbortController();

  const [revision, setRevision] = createSignal("");
  const [restartRequired, setRestartRequired] = createSignal(false);
  const [composioMeta, setComposioMeta] = createSignal<ConnectorsListResponse["composio"]>({
    configured: false,
    entity_id: "default",
    api_key_set: false,
  });
  const [connectors, setConnectors] = createSignal<ConnectorSpecSummary[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal<unknown>();

  const [category, setCategory] = createSignal<CategoryFilter>("all");
  const [query, setQuery] = createSignal("");

  const [probingComposio, setProbingComposio] = createSignal(false);
  const [composioAccounts, setComposioAccounts] = createSignal<ComposioAccountSummary[] | null>(
    null,
  );
  const [composioProbeError, setComposioProbeError] = createSignal<string | null>(null);

  const [editingConnector, setEditingConnector] = createSignal<ConnectorSpecSummary | null>(null);
  const [creatingCustom, setCreatingCustom] = createSignal(false);
  const [fieldValues, setFieldValues] = createSignal<Record<string, string>>({});
  const [secretValues, setSecretValues] = createSignal<Record<string, string>>({});

  const [customId, setCustomId] = createSignal("");
  const [customTransport, setCustomTransport] = createSignal<"stdio" | "http">("stdio");
  const [customCommand, setCustomCommand] = createSignal("");
  const [customArgs, setCustomArgs] = createSignal("");
  const [customUrl, setCustomUrl] = createSignal("");

  const [saving, setSaving] = createSignal(false);
  const [drawerError, setDrawerError] = createSignal<unknown>();

  const clearSecrets = () => setSecretValues({});

  onCleanup(() => {
    clearSecrets();
    controller.abort();
  });

  const refresh = async () => {
    setLoading(true);
    setError(undefined);
    try {
      const data = await listConnectors(controller.signal);
      if (controller.signal.aborted) return;
      setRevision(data.revision ?? "");
      setRestartRequired(Boolean(data.restart_required));
      setComposioMeta(
        data.composio ?? { configured: false, entity_id: "default", api_key_set: false },
      );
      setConnectors(Array.isArray(data.connectors) ? data.connectors : []);
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  };
  void refresh();

  const composioConnector = createMemo(
    () =>
      connectors().find((item) => item.id === "composio") ??
      connectors().find((item) => item.category === "oauth_hub") ??
      null,
  );
  const connectedCount = createMemo(() => connectors().filter((item) => item.connected).length);
  const configuredCount = createMemo(() => connectors().filter((item) => item.configured).length);

  const categoryCounts = createMemo(() => {
    const counts: Record<CategoryFilter, number> = {
      all: connectors().length,
      oauth_hub: 0,
      productivity: 0,
      dev: 0,
      communication: 0,
      data: 0,
      custom: 0,
    };
    for (const item of connectors()) {
      counts[item.category] = (counts[item.category] ?? 0) + 1;
    }
    return counts;
  });

  const filteredConnectors = createMemo(() => {
    const activeCat = category();
    const q = query().trim().toLowerCase();
    return connectors().filter((item) => {
      if (activeCat !== "all" && item.category !== activeCat) return false;
      if (!q) return true;
      const haystack =
        `${item.id} ${item.name} ${item.description} ${item.category} ${item.transport}`.toLowerCase();
      return haystack.includes(q);
    });
  });

  const openConnectorDrawer = (connector: ConnectorSpecSummary) => {
    clearSecrets();
    setCreatingCustom(false);
    setDrawerError(undefined);
    const initialValues: Record<string, string> = {};
    for (const field of connector.fields) {
      if (!field.secret && field.kind !== "password") {
        initialValues[field.key] = connector.values[field.key] ?? "";
      }
    }
    setFieldValues(initialValues);
    if (connector.is_custom) {
      setCustomTransport(connector.transport === "http" ? "http" : "stdio");
      setCustomCommand(connector.values.command ?? "");
      setCustomArgs(connector.values.args ?? "");
      setCustomUrl(connector.values.url ?? "");
    }
    setEditingConnector(connector);
  };

  const openCustomDrawer = () => {
    clearSecrets();
    setEditingConnector(null);
    setDrawerError(undefined);
    setCustomId("");
    setCustomTransport("stdio");
    setCustomCommand("");
    setCustomArgs("");
    setCustomUrl("");
    setCreatingCustom(true);
  };

  const closeDrawer = () => {
    if (saving()) return;
    clearSecrets();
    setEditingConnector(null);
    setCreatingCustom(false);
    setDrawerError(undefined);
  };

  const upsertConnectorInList = (updated: ConnectorSpecSummary) => {
    setConnectors((prev) => {
      const idx = prev.findIndex((item) => item.id === updated.id);
      if (idx === -1) return [...prev, updated];
      const next = prev.slice();
      next[idx] = updated;
      return next;
    });
    if (updated.id === "composio" || updated.category === "oauth_hub") {
      setComposioMeta((prev) => ({
        configured: updated.configured,
        entity_id: updated.values.entity_id || prev.entity_id,
        api_key_set: Boolean(updated.secrets_set.api_key || prev.api_key_set),
      }));
    }
  };

  const buildCustomPayload = (): NonNullable<SaveConnectorRequest["custom"]> =>
    customTransport() === "http"
      ? { transport: "http", url: customUrl().trim() }
      : {
          transport: "stdio",
          command: customCommand().trim(),
          args: parseCustomArgs(customArgs()),
        };

  const customFormState = (): CustomTransportFormState => ({
    transport: customTransport(),
    command: customCommand(),
    args: customArgs(),
    url: customUrl(),
    onTransport: setCustomTransport,
    onCommand: setCustomCommand,
    onArgs: setCustomArgs,
    onUrl: setCustomUrl,
  });

  const handleProbeComposio = async () => {
    if (probingComposio()) return;
    setProbingComposio(true);
    setComposioProbeError(null);
    try {
      const res = await probeComposioAccounts(controller.signal);
      if (controller.signal.aborted) return;
      if (!res.ok) {
        setComposioAccounts([]);
        setComposioProbeError(res.error?.trim() || t("connectors.composioProbeFailed"));
      } else {
        setComposioAccounts(Array.isArray(res.accounts) ? res.accounts : []);
      }
    } catch (cause) {
      if (!controller.signal.aborted) {
        const msg = describeError(cause);
        setComposioProbeError(msg);
        toast(`${t("connectors.composioProbeFailed")}: ${msg}`, "danger");
      }
    } finally {
      if (!controller.signal.aborted) setProbingComposio(false);
    }
  };

  const handleSaveConnector = async (connector: ConnectorSpecSummary) => {
    if (saving()) return;
    setSaving(true);
    setDrawerError(undefined);
    try {
      const valuesPayload: Record<string, string> = {};
      const secretsPayload: Record<string, string> = {};
      const currentValues = fieldValues();
      const currentSecrets = secretValues();

      for (const field of connector.fields) {
        if (field.secret || field.kind === "password") {
          const raw = (currentSecrets[field.key] ?? "").trim();
          if (raw && !isMaskedPlaceholder(raw)) secretsPayload[field.key] = raw;
        } else {
          const raw = (currentValues[field.key] ?? "").trim();
          if (raw) valuesPayload[field.key] = raw;
        }
      }

      const body: SaveConnectorRequest = {
        ...(Object.keys(valuesPayload).length > 0 ? { values: valuesPayload } : {}),
        ...(Object.keys(secretsPayload).length > 0 ? { secrets: secretsPayload } : {}),
        ...(connector.is_custom ? { custom: buildCustomPayload() } : {}),
      };

      const res = await saveConnector(
        connector.id,
        body,
        revision() || undefined,
        controller.signal,
      );
      if (controller.signal.aborted) return;
      setRevision(res.revision);
      if (res.restart_required) setRestartRequired(true);
      upsertConnectorInList(res.connector);
      clearSecrets();
      setEditingConnector(null);
      toast(t("connectors.saved", { name: connector.name }), "success");
      void status.refresh();
    } catch (cause) {
      if (!controller.signal.aborted) {
        setDrawerError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      if (!controller.signal.aborted) setSaving(false);
    }
  };

  const handleSaveCustom = async () => {
    const id = sanitizeCustomId(customId());
    if (saving() || !id) return;
    setSaving(true);
    setDrawerError(undefined);
    try {
      const res = await saveConnector(
        id,
        { custom: buildCustomPayload() },
        revision() || undefined,
        controller.signal,
      );
      if (controller.signal.aborted) return;
      setRevision(res.revision);
      if (res.restart_required) setRestartRequired(true);
      upsertConnectorInList(res.connector);
      setCreatingCustom(false);
      toast(t("connectors.saved", { name: res.connector.name }), "success");
      void status.refresh();
    } catch (cause) {
      if (!controller.signal.aborted) {
        setDrawerError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      if (!controller.signal.aborted) setSaving(false);
    }
  };

  const handleDisconnect = async (connector: ConnectorSpecSummary) => {
    if (saving()) return;
    if (!window.confirm(t("connectors.disconnectConfirm", { name: connector.name }))) return;
    setSaving(true);
    setDrawerError(undefined);
    try {
      const res = await deleteConnector(connector.id, revision() || undefined, controller.signal);
      if (controller.signal.aborted) return;
      setRevision(res.revision);
      if (res.restart_required) setRestartRequired(true);
      clearSecrets();
      setEditingConnector(null);
      toast(t("connectors.disconnected", { name: connector.name }), "neutral");
      void refresh();
      void status.refresh();
    } catch (cause) {
      if (!controller.signal.aborted) {
        setDrawerError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      if (!controller.signal.aborted) setSaving(false);
    }
  };

  return (
    <div class="flex flex-col gap-6">
      {/* Hero Header */}
      <div class="flex flex-wrap items-center justify-between gap-3">
        <p class="max-w-2xl text-[0.92rem] text-secondary">{t("connectors.description")}</p>
        <div class="flex flex-wrap items-center gap-2">
          <Badge tone={connectedCount() > 0 ? "success" : "neutral"} class="prx-tabular">
            {t("connectors.connectedCount", {
              connected: connectedCount(),
              configured: configuredCount(),
            })}
          </Badge>
          <Button variant="primary" disabled={loading() || saving()} onClick={openCustomDrawer}>
            <Icon icon={Plus} size={14} />
            <span>{t("connectors.addCustom")}</span>
          </Button>
          <Button
            variant="secondary"
            disabled={loading() || saving()}
            onClick={() => void refresh()}
          >
            <Icon icon={RefreshCw} size={14} />
            <span>{t("control.refresh")}</span>
          </Button>
        </div>
      </div>

      {/* Restart Required Banner */}
      <Show when={restartRequired()}>
        <div
          role="status"
          class="flex items-start gap-2.5 rounded-xl border border-warning/30 bg-warning/10 px-4 py-3 text-[0.86rem] text-warning"
        >
          <Icon icon={AlertTriangle} size={16} class="mt-0.5 shrink-0" />
          <span>{t("connectors.restartBanner")}</span>
        </div>
      </Show>

      <Show when={error()}>
        <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
          {describeError(error())}
        </p>
      </Show>

      {/* Featured Composio 250+ OAuth Apps Hub Card */}
      <Card class="border-accent/25 bg-card">
        <div class="flex flex-col gap-4">
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="flex min-w-0 items-start gap-3">
              <span class="inline-flex h-11 w-11 shrink-0 items-center justify-center rounded-xl bg-selected text-accent">
                <Icon icon={Sparkles} size={20} />
              </span>
              <div class="min-w-0">
                <div class="flex flex-wrap items-center gap-2">
                  <h2 class="text-[1.02rem] font-semibold text-primary">
                    {t("connectors.composioTitle")}
                  </h2>
                  <Badge tone={composioMeta().configured ? "success" : "neutral"}>
                    {t(
                      composioMeta().configured
                        ? "connectors.composioConfigured"
                        : "connectors.composioNotConfigured",
                    )}
                  </Badge>
                </div>
                <p class="mt-1 max-w-2xl text-[0.85rem] leading-relaxed text-secondary">
                  {t("connectors.composioDesc")}
                </p>
                <Show when={composioMeta().configured && composioMeta().entity_id}>
                  <p class="mt-1.5 inline-flex items-center gap-1.5 rounded-md bg-subtle px-2 py-0.5 font-mono text-[0.73rem] text-secondary">
                    <Icon icon={KeyRound} size={11} />
                    <span>{t("connectors.composioEntity", { id: composioMeta().entity_id })}</span>
                  </p>
                </Show>
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-2">
              <Show when={composioConnector()}>
                {(spec) => (
                  <Button variant="primary" onClick={() => openConnectorDrawer(spec())}>
                    <Icon icon={Settings2} size={14} />
                    <span>{t("connectors.composioConfigure")}</span>
                  </Button>
                )}
              </Show>
              <Button
                variant="secondary"
                disabled={probingComposio() || !composioMeta().configured}
                onClick={() => void handleProbeComposio()}
              >
                <Icon icon={RefreshCw} size={14} />
                <span>
                  {probingComposio()
                    ? t("connectors.composioChecking")
                    : t("connectors.composioCheckApps")}
                </span>
              </Button>
            </div>
          </div>

          <Show when={composioProbeError()}>
            {(msg) => (
              <p role="alert" class="rounded-lg bg-danger/10 px-3 py-2 text-xs text-danger">
                {msg()}
              </p>
            )}
          </Show>

          <Show when={composioAccounts() !== null}>
            <div class="flex flex-col gap-2 border-t border-line/70 pt-3">
              <Show
                when={(composioAccounts()?.length ?? 0) > 0}
                fallback={
                  <p class="text-[0.8rem] text-secondary">
                    {t("connectors.composioAccountsEmpty")}
                  </p>
                }
              >
                <p class="text-[0.76rem] font-semibold uppercase tracking-[0.04em] text-secondary">
                  {t("connectors.composioAccountsTitle", {
                    count: composioAccounts()?.length ?? 0,
                  })}
                </p>
                <div class="flex flex-wrap gap-2">
                  <For each={composioAccounts() ?? []}>
                    {(account) => (
                      <Badge
                        tone={account.status.toLowerCase() === "active" ? "success" : "neutral"}
                        class="gap-1.5"
                      >
                        <Icon icon={CheckCircle2} size={11} />
                        <span class="font-medium">{account.app}</span>
                        <span class="opacity-75">· {account.status}</span>
                      </Badge>
                    )}
                  </For>
                </div>
              </Show>
            </div>
          </Show>
        </div>
      </Card>

      {/* Category Filter Pills & Instant Search */}
      <div class="flex flex-wrap items-center gap-2.5">
        <div
          class="flex flex-wrap items-center gap-1.5"
          role="tablist"
          aria-label={t("nav.connectors")}
        >
          <For each={CATEGORY_TABS}>
            {(tab) => {
              const selected = () => category() === tab.id;
              return (
                <button
                  type="button"
                  role="tab"
                  aria-selected={selected() ? "true" : "false"}
                  onClick={() => setCategory(tab.id)}
                  class={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1.5 text-[0.78rem] font-medium transition-colors ${
                    selected()
                      ? "border-accent/40 bg-selected text-accent"
                      : "border-line bg-card text-secondary hover:border-input-border hover:text-primary"
                  }`}
                >
                  <span>{t(tab.labelKey)}</span>
                  <span class="text-[0.7rem] opacity-75 prx-tabular">
                    {categoryCounts()[tab.id] ?? 0}
                  </span>
                </button>
              );
            }}
          </For>
        </div>

        <div class="relative min-w-[14rem] flex-1 sm:ms-auto sm:max-w-xs">
          <Icon
            icon={Search}
            size={14}
            class="pointer-events-none absolute start-3 top-1/2 -translate-y-1/2 text-secondary/75"
          />
          <Input
            aria-label={t("connectors.search")}
            placeholder={t("connectors.search")}
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
            class="w-full ps-9"
          />
        </div>
      </div>

      <Show when={loading()}>
        <LoadingState />
      </Show>

      {/* Responsive Connector Card Grid */}
      <Show when={!loading()}>
        <Show when={filteredConnectors().length > 0} fallback={<EmptyState />}>
          <div class="grid gap-3.5 sm:grid-cols-2 xl:grid-cols-3">
            <For each={filteredConnectors()}>
              {(connector) => {
                const statusMeta = connectorStatusBadge(connector);
                return (
                  <Card class="flex min-w-0 flex-col justify-between gap-3.5 transition-colors hover:border-input-border">
                    <div class="flex flex-col gap-2.5">
                      <div class="flex items-start justify-between gap-2.5">
                        <div class="flex min-w-0 items-center gap-2.5">
                          <span
                            class={`inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl text-[0.78rem] font-semibold tracking-tight ${
                              connector.connected || connector.configured
                                ? "bg-selected text-accent"
                                : "bg-subtle text-secondary"
                            }`}
                          >
                            {connectorMonogram(connector.name)}
                          </span>
                          <div class="min-w-0">
                            <h3 class="truncate text-[0.95rem] font-semibold text-primary">
                              {connector.name}
                            </h3>
                            <div class="mt-0.5 flex flex-wrap items-center gap-1.5">
                              <span class="text-[0.72rem] text-secondary">
                                {connectorCategoryLabel(connector.category)}
                              </span>
                              <Show when={connector.oauth_supported}>
                                <span class="rounded-full bg-selected px-1.5 py-0.5 text-[0.66rem] font-semibold text-accent">
                                  {t("connectors.oauthBadge")}
                                </span>
                              </Show>
                            </div>
                          </div>
                        </div>

                        <Badge tone={statusMeta.tone}>{t(statusMeta.labelKey)}</Badge>
                      </div>

                      <p class="text-[0.83rem] leading-relaxed text-secondary">
                        {connector.description}
                      </p>

                      <Show when={connector.runtime_error}>
                        {(errMsg) => (
                          <p class="truncate rounded-lg bg-danger/10 px-2.5 py-1 text-[0.74rem] text-danger">
                            {errMsg()}
                          </p>
                        )}
                      </Show>
                    </div>

                    <div class="flex items-center justify-between gap-2 border-t border-line/70 pt-3">
                      <div class="flex flex-wrap items-center gap-1.5 text-[0.72rem] text-secondary">
                        <span class="inline-flex items-center gap-1 rounded-md bg-subtle px-2 py-0.5 font-mono uppercase">
                          <Icon icon={Layers} size={11} />
                          <span>{connector.transport}</span>
                        </span>
                        <Show when={connector.tool_count > 0 || connector.connected}>
                          <span class="inline-flex items-center gap-1 rounded-md bg-subtle px-2 py-0.5 prx-tabular">
                            <Icon icon={Wrench} size={11} />
                            <span>
                              {t("connectors.toolsCount", { count: connector.tool_count })}
                            </span>
                          </span>
                        </Show>
                      </div>

                      <Button
                        variant={connector.configured ? "secondary" : "primary"}
                        disabled={saving()}
                        onClick={() => openConnectorDrawer(connector)}
                      >
                        <Icon icon={connector.configured ? Settings2 : Plug} size={14} />
                        <span>
                          {t(connector.configured ? "connectors.manage" : "connectors.connect")}
                        </span>
                      </Button>
                    </div>
                  </Card>
                );
              }}
            </For>
          </div>
        </Show>
      </Show>

      {/* Slide-over Guided Setup Drawer */}
      <Show when={editingConnector()}>
        {(connectorAccessor) => (
          <ConnectorSetupDrawer
            connector={connectorAccessor()}
            fieldValues={fieldValues()}
            secretValues={secretValues()}
            customState={customFormState()}
            saving={saving()}
            error={drawerError()}
            onFieldChange={(key, value) => setFieldValues((prev) => ({ ...prev, [key]: value }))}
            onSecretChange={(key, value) => setSecretValues((prev) => ({ ...prev, [key]: value }))}
            onSave={() => void handleSaveConnector(connectorAccessor())}
            onDisconnect={() => void handleDisconnect(connectorAccessor())}
            onClose={closeDrawer}
          />
        )}
      </Show>

      {/* Slide-over Add Custom MCP Drawer */}
      <Show when={creatingCustom()}>
        <CustomConnectorDrawer
          customId={customId()}
          validId={Boolean(sanitizeCustomId(customId()))}
          customState={customFormState()}
          saving={saving()}
          error={drawerError()}
          onCustomId={setCustomId}
          onSave={() => void handleSaveCustom()}
          onClose={closeDrawer}
        />
      </Show>
    </div>
  );
}
