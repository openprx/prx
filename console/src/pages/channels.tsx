import {
  AlertTriangle,
  ChevronDown,
  RefreshCw,
  Search,
  Send,
  Settings2,
  ShieldCheck,
  Trash2,
} from "lucide";
import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Drawer } from "../components/ui/drawer";
import { Icon } from "../components/ui/icon";
import { Input } from "../components/ui/input";
import { EmptyState, LoadingState } from "../components/ui/state";
import { toast } from "../components/ui/toast";
import { t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post, put } from "../lib/api";
import {
  awareness,
  channelAwarenessFor,
  channelStateLabelKey,
  channelStateTone,
} from "../lib/awareness";
import {
  buildInitialFormValues,
  CHANNEL_GROUPS,
  CHANNEL_SPECS,
  type ChannelConfigEntry,
  type ChannelFieldSpec,
  type ChannelSpec,
  type ChannelsConfigResponse,
  channelHighlightText,
  isFieldRequired,
  isFieldVisible,
  serializeChannelPayload,
} from "../lib/channelCatalog";
import { status } from "../lib/store";

type FilterMode = "all" | "configured" | "unconfigured";

type PutChannelResponse = {
  revision: string;
  channel: ChannelConfigEntry;
  restart_required: boolean;
};

type DeleteChannelResponse = {
  revision: string;
  name: string;
  configured: false;
  restart_required: boolean;
};

function emptyEntry(name: string): ChannelConfigEntry {
  return {
    name,
    configured: false,
    enabled: false,
    restart_required: false,
    config: {},
    secrets: {},
  };
}

export function Channels() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());

  const [revision, setRevision] = createSignal("");
  const [entriesByName, setEntriesByName] = createSignal<Record<string, ChannelConfigEntry>>({});
  const [loading, setLoading] = createSignal(true);
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const [drawerError, setDrawerError] = createSignal<unknown>();
  const [restartHint, setRestartHint] = createSignal(false);

  const [filter, setFilter] = createSignal<FilterMode>("all");
  const [query, setQuery] = createSignal("");

  const [editingSpec, setEditingSpec] = createSignal<ChannelSpec | null>(null);
  const [formValues, setFormValues] = createSignal<Record<string, unknown>>({});

  const [testOpen, setTestOpen] = createSignal(false);
  const [testTarget, setTestTarget] = createSignal("");
  const [testRecipient, setTestRecipient] = createSignal("");
  const [testMessage, setTestMessage] = createSignal("");
  const [testSending, setTestSending] = createSignal(false);
  const [testNotice, setTestNotice] = createSignal("");
  const [testError, setTestError] = createSignal<unknown>();

  const entryFor = (name: string): ChannelConfigEntry => entriesByName()[name] ?? emptyEntry(name);

  const refresh = async () => {
    setLoading(true);
    setError(undefined);
    try {
      const data = await get<ChannelsConfigResponse>("/api/channels/config", controller.signal);
      const map: Record<string, ChannelConfigEntry> = {};
      for (const ch of data.channels ?? []) {
        map[ch.name] = ch;
      }
      setRevision(data.revision ?? "");
      setEntriesByName(map);
      void awareness.refresh(controller.signal);
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  };
  void refresh();

  const configuredCount = createMemo(() =>
    CHANNEL_SPECS.reduce((acc, spec) => acc + (entryFor(spec.name).configured ? 1 : 0), 0),
  );

  const configuredSpecs = createMemo(() =>
    CHANNEL_SPECS.filter((spec) => entryFor(spec.name).configured),
  );

  const anyRestartRequired = createMemo(
    () =>
      restartHint() ||
      Object.values(entriesByName()).some((entry) => Boolean(entry.restart_required)),
  );

  const groupedSpecs = createMemo(() => {
    const q = query().trim().toLowerCase();
    const mode = filter();
    return CHANNEL_GROUPS.map((group) => {
      const items = CHANNEL_SPECS.filter((spec) => {
        if (spec.group !== group.id) return false;
        const configured = entryFor(spec.name).configured;
        if (mode === "configured" && !configured) return false;
        if (mode === "unconfigured" && configured) return false;
        if (!q) return true;
        const haystack =
          `${spec.name} ${t(spec.titleKey)} ${t(spec.summaryKey)} ${t(spec.transportKey)}`.toLowerCase();
        return haystack.includes(q);
      });
      const groupConnected = items.reduce(
        (acc, spec) => acc + (entryFor(spec.name).configured ? 1 : 0),
        0,
      );
      return { group, items, groupConnected };
    }).filter((bucket) => bucket.items.length > 0);
  });

  const openDrawer = (spec: ChannelSpec) => {
    setDrawerError(undefined);
    setFormValues(buildInitialFormValues(spec, entryFor(spec.name)));
    setEditingSpec(spec);
  };

  const closeDrawer = () => {
    if (saving()) return;
    setEditingSpec(null);
    setDrawerError(undefined);
  };

  const setFieldValue = (key: string, value: unknown) => {
    setFormValues((prev) => ({ ...prev, [key]: value }));
  };

  const handleSave = async (spec: ChannelSpec) => {
    if (saving()) return;
    setSaving(true);
    setDrawerError(undefined);
    try {
      const currentEntry = entryFor(spec.name);
      const payload = serializeChannelPayload(spec, formValues(), currentEntry);
      const res = await put<PutChannelResponse>(
        `/api/channels/config/${encodeURIComponent(spec.name)}`,
        payload,
        controller.signal,
        revision() ? { "If-Match": revision() } : undefined,
      );
      setRevision(res.revision);
      setEntriesByName((prev) => ({ ...prev, [spec.name]: res.channel }));
      if (res.restart_required || res.channel.restart_required) {
        setRestartHint(true);
      }
      setEditingSpec(null);
      toast(t("channels.saved", { name: t(spec.titleKey) }), "success");
      void status.refresh();
      void awareness.refresh(controller.signal);
    } catch (cause) {
      if (!controller.signal.aborted) {
        setDrawerError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      if (!controller.signal.aborted) setSaving(false);
    }
  };

  const handleRemove = async (spec: ChannelSpec) => {
    if (saving()) return;
    if (!window.confirm(t("channels.removeConfirm", { name: t(spec.titleKey) }))) return;
    setSaving(true);
    setDrawerError(undefined);
    try {
      const res = await del<DeleteChannelResponse>(
        `/api/channels/config/${encodeURIComponent(spec.name)}`,
        controller.signal,
        revision() ? { "If-Match": revision() } : undefined,
      );
      setRevision(res.revision);
      setEntriesByName((prev) => ({ ...prev, [spec.name]: emptyEntry(spec.name) }));
      if (res.restart_required) setRestartHint(true);
      if (testTarget() === spec.name) setTestTarget("");
      setEditingSpec(null);
      toast(t("channels.removed", { name: t(spec.titleKey) }), "neutral");
      void status.refresh();
      void awareness.refresh(controller.signal);
    } catch (cause) {
      if (!controller.signal.aborted) {
        setDrawerError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      if (!controller.signal.aborted) setSaving(false);
    }
  };

  const handleTestSend = async () => {
    const name = testTarget();
    const to = testRecipient().trim();
    const text = testMessage().trim();
    if (testSending() || !name || !to || !text) return;
    setTestSending(true);
    setTestError(undefined);
    setTestNotice("");
    try {
      const res = await post<{ delivered: boolean; detail: string }>(
        `/api/channels/${encodeURIComponent(name)}/send`,
        { recipient: to, message: text },
        controller.signal,
      );
      const feedback = res.delivered ? t("control.delivered") : res.detail;
      setTestNotice(feedback);
      toast(feedback, res.delivered ? "success" : "neutral");
      if (res.delivered) setTestMessage("");
    } catch (cause) {
      if (!controller.signal.aborted) {
        setTestError(cause);
        toast(describeError(cause), "danger");
      }
    } finally {
      if (!controller.signal.aborted) setTestSending(false);
    }
  };

  const renderField = (field: ChannelFieldSpec, secrets: Record<string, boolean>) => {
    const values = formValues();
    if (!isFieldVisible(field, values)) return null;
    const required = isFieldRequired(field, values, secrets);
    const secretIsSet = field.kind === "secret" && Boolean(secrets[field.key]);
    const inputId = `channel-field-${field.key}`;

    if (field.kind === "boolean") {
      return (
        <label class="flex cursor-pointer items-center justify-between gap-3 rounded-xl border border-line bg-subtle/40 px-3.5 py-2.5 text-sm transition-colors hover:bg-subtle/75">
          <span class="font-medium text-primary">{t(field.labelKey)}</span>
          <input
            type="checkbox"
            class="h-4 w-4 accent-[var(--color-accent)]"
            checked={Boolean(values[field.key])}
            onChange={(e) => setFieldValue(field.key, e.currentTarget.checked)}
          />
        </label>
      );
    }

    return (
      <div class="flex flex-col gap-1.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <label for={inputId} class="text-[0.84rem] font-medium text-primary">
            {t(field.labelKey)}
            <Show when={required}>
              <span class="ms-1 text-danger" aria-hidden="true">
                *
              </span>
            </Show>
          </label>
          <Show
            when={secretIsSet}
            fallback={
              <Show when={!required && field.kind !== "list"}>
                <span class="text-[0.72rem] text-secondary">{t("channels.optional")}</span>
              </Show>
            }
          >
            <Badge tone="success">
              <Icon icon={ShieldCheck} size={12} />
              <span>{t("channels.secretSaved")}</span>
            </Badge>
          </Show>
        </div>

        <Show when={field.kind === "secret"}>
          <input
            id={inputId}
            type="password"
            autocomplete="new-password"
            required={required}
            placeholder={secretIsSet ? t("channels.secretKeepHint") : (field.placeholder ?? "")}
            value={String(values[field.key] ?? "")}
            onInput={(e) => setFieldValue(field.key, e.currentTarget.value)}
            class="prx-input w-full"
          />
        </Show>

        <Show when={field.kind === "text"}>
          <Input
            id={inputId}
            class="w-full"
            required={required}
            placeholder={field.placeholder}
            value={String(values[field.key] ?? "")}
            onInput={(e) => setFieldValue(field.key, e.currentTarget.value)}
          />
        </Show>

        <Show when={field.kind === "number"}>
          <input
            id={inputId}
            type="number"
            min={field.min}
            max={field.max}
            required={required}
            placeholder={field.placeholder}
            value={String(values[field.key] ?? "")}
            onInput={(e) => setFieldValue(field.key, e.currentTarget.value)}
            class="prx-input w-full prx-tabular"
          />
        </Show>

        <Show when={field.kind === "select"}>
          <select
            id={inputId}
            class="prx-input w-full"
            value={String(values[field.key] ?? field.defaultValue ?? "")}
            onChange={(e) => setFieldValue(field.key, e.currentTarget.value)}
          >
            <For each={field.options ?? []}>
              {(opt) => <option value={opt.value}>{t(opt.labelKey)}</option>}
            </For>
          </select>
        </Show>

        <Show when={field.kind === "list"}>
          <textarea
            id={inputId}
            rows={2}
            placeholder={field.placeholder}
            value={String(values[field.key] ?? "")}
            onInput={(e) => setFieldValue(field.key, e.currentTarget.value)}
            class="prx-input w-full font-mono text-[0.82rem]"
          />
        </Show>

        <Show when={field.hintKey}>
          {(hint) => <p class="text-[0.74rem] text-secondary">{t(hint())}</p>}
        </Show>
      </div>
    );
  };

  return (
    <div class="flex flex-col gap-6">
      {/* Intro & Controls Bar */}
      <div class="flex flex-col gap-4">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <p class="max-w-2xl text-[0.92rem] text-secondary">{t("channels.description")}</p>
          <Badge tone={configuredCount() > 0 ? "success" : "neutral"} class="prx-tabular">
            {t("channels.connectedCount", {
              count: configuredCount(),
              total: CHANNEL_SPECS.length,
            })}
          </Badge>
        </div>

        <div class="flex flex-wrap items-center gap-2.5">
          <div class="prx-segmented" role="tablist" aria-label={t("nav.channels")}>
            {(
              [
                ["all", "channels.filterAll"],
                ["configured", "channels.filterConfigured"],
                ["unconfigured", "channels.filterUnconfigured"],
              ] as const
            ).map(([mode, labelKey]) => (
              <button
                type="button"
                role="tab"
                aria-selected={filter() === mode ? "true" : "false"}
                onClick={() => setFilter(mode)}
                class="prx-segment"
              >
                {t(labelKey)}
              </button>
            ))}
          </div>

          <div class="relative min-w-[14rem] flex-1 sm:max-w-xs">
            <Icon
              icon={Search}
              size={14}
              class="pointer-events-none absolute start-3 top-1/2 -translate-y-1/2 text-secondary/75"
            />
            <Input
              aria-label={t("channels.search")}
              placeholder={t("channels.search")}
              value={query()}
              onInput={(e) => setQuery(e.currentTarget.value)}
              class="w-full ps-9"
            />
          </div>

          <Button
            variant="secondary"
            disabled={loading() || saving()}
            onClick={() => void refresh()}
            class="ms-auto"
          >
            <Icon icon={RefreshCw} size={14} />
            <span>{t("control.refresh")}</span>
          </Button>
        </div>
      </div>

      {/* Restart Hint Banner */}
      <Show when={anyRestartRequired()}>
        <div
          role="status"
          class="flex items-start gap-2.5 rounded-xl border border-warning/30 bg-warning/10 px-4 py-3 text-[0.86rem] text-warning"
        >
          <Icon icon={AlertTriangle} size={16} class="mt-0.5 shrink-0" />
          <span>{t("channels.restartBanner")}</span>
        </div>
      </Show>

      <Show when={error()}>
        <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
          {describeError(error())}
        </p>
      </Show>

      <Show when={loading()}>
        <LoadingState />
      </Show>

      {/* Grouped Platform Cards */}
      <Show when={!loading()}>
        <Show when={groupedSpecs().length > 0} fallback={<EmptyState />}>
          <div class="flex flex-col gap-7">
            <For each={groupedSpecs()}>
              {(bucket) => (
                <section class="flex flex-col gap-3">
                  <div class="flex items-center gap-2.5">
                    <h2 class="text-[0.95rem] font-semibold text-primary">
                      {t(bucket.group.labelKey)}
                    </h2>
                    <span class="rounded-full bg-subtle px-2 py-0.5 text-[0.72rem] font-medium text-secondary prx-tabular">
                      {bucket.groupConnected} / {bucket.items.length}
                    </span>
                  </div>

                  <div class="grid gap-3.5 sm:grid-cols-2 xl:grid-cols-3">
                    <For each={bucket.items}>
                      {(spec) => {
                        const entry = () => entryFor(spec.name);
                        const highlight = () => channelHighlightText(spec, entry());
                        const liveSnap = () =>
                          channelAwarenessFor(awareness.state().value, spec.name);
                        return (
                          <Card class="flex min-w-0 flex-col justify-between gap-3.5 transition-colors hover:border-input-border">
                            <div class="flex flex-col gap-2.5">
                              <div class="flex items-start justify-between gap-2.5">
                                <div class="flex min-w-0 items-center gap-2.5">
                                  <span
                                    class={`inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl text-[0.78rem] font-semibold tracking-tight ${
                                      entry().configured
                                        ? "bg-selected text-accent"
                                        : "bg-subtle text-secondary"
                                    }`}
                                  >
                                    {spec.monogram}
                                  </span>
                                  <div class="min-w-0">
                                    <h3 class="truncate text-[0.95rem] font-semibold text-primary">
                                      {t(spec.titleKey)}
                                    </h3>
                                    <span class="text-[0.72rem] text-secondary">
                                      {t(spec.transportKey)}
                                    </span>
                                  </div>
                                </div>

                                <Show
                                  when={entry().configured && liveSnap()}
                                  fallback={
                                    <Badge tone={entry().configured ? "success" : "neutral"}>
                                      {t(
                                        entry().configured
                                          ? "channels.configured"
                                          : "channels.unconfigured",
                                      )}
                                    </Badge>
                                  }
                                >
                                  {(snap) => (
                                    <Badge tone={channelStateTone(snap().state)}>
                                      {t(channelStateLabelKey(snap().state))}
                                    </Badge>
                                  )}
                                </Show>
                              </div>

                              <p class="text-[0.83rem] leading-relaxed text-secondary">
                                {t(spec.summaryKey)}
                              </p>

                              <Show when={entry().configured && liveSnap()}>
                                {(snap) => (
                                  <div class="flex flex-wrap items-center gap-1.5 text-[0.72rem]">
                                    <Badge tone="neutral" class="prx-tabular">
                                      {t("awareness.inFlight", { count: snap().in_flight_turns })}
                                    </Badge>
                                    <Show
                                      when={
                                        snap().outbox_pending !== undefined &&
                                        snap().outbox_pending !== null
                                      }
                                    >
                                      <Badge
                                        tone={
                                          (snap().outbox_pending ?? 0) > 0 ? "warning" : "neutral"
                                        }
                                        class="prx-tabular"
                                      >
                                        {t("awareness.outbox", {
                                          count: snap().outbox_pending ?? 0,
                                        })}
                                      </Badge>
                                    </Show>
                                    <Badge tone="neutral">
                                      <bdi>{t("awareness.source", { source: snap().source })}</bdi>
                                    </Badge>
                                  </div>
                                )}
                              </Show>

                              <Show when={highlight()}>
                                {(val) => (
                                  <p class="truncate rounded-lg bg-subtle/70 px-2.5 py-1 font-mono text-[0.74rem] text-secondary">
                                    <bdi>{val()}</bdi>
                                  </p>
                                )}
                              </Show>
                            </div>

                            <div class="flex items-center justify-end border-t border-line/70 pt-3">
                              <Button
                                variant={entry().configured ? "secondary" : "primary"}
                                disabled={saving()}
                                onClick={() => openDrawer(spec)}
                              >
                                <Icon icon={Settings2} size={14} />
                                <span>
                                  {t(entry().configured ? "channels.manage" : "channels.configure")}
                                </span>
                              </Button>
                            </div>
                          </Card>
                        );
                      }}
                    </For>
                  </div>
                </section>
              )}
            </For>
          </div>
        </Show>
      </Show>

      {/* Collapsible Outbound Test Send Card */}
      <Card class="gap-0 p-0">
        <button
          type="button"
          aria-expanded={testOpen() ? "true" : "false"}
          onClick={() => setTestOpen((open) => !open)}
          class="flex w-full items-center justify-between gap-3 px-5 py-4 text-start transition-colors hover:bg-subtle/40"
        >
          <div class="flex min-w-0 items-center gap-3">
            <span class="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-subtle text-accent">
              <Icon icon={Send} size={15} />
            </span>
            <div class="min-w-0">
              <h2 class="text-[0.95rem] font-semibold text-primary">{t("control.testSend")}</h2>
              <p class="text-[0.8rem] text-secondary">{t("channels.testSendDesc")}</p>
            </div>
          </div>
          <Icon
            icon={ChevronDown}
            size={16}
            class="prx-chevron shrink-0 text-secondary"
            data-open={testOpen() ? "true" : "false"}
          />
        </button>

        <Show when={testOpen()}>
          <div class="border-t border-line px-5 py-4">
            <Show
              when={configuredSpecs().length > 0}
              fallback={<p class="text-sm text-secondary">{t("channels.noConfiguredForTest")}</p>}
            >
              <form
                class="flex flex-col gap-3.5"
                onSubmit={(e) => {
                  e.preventDefault();
                  void handleTestSend();
                }}
              >
                <div class="grid gap-3 sm:grid-cols-2">
                  <label class="flex flex-col gap-1 text-[0.84rem] font-medium text-primary">
                    <span>{t("nav.channels")}</span>
                    <select
                      required
                      class="prx-input w-full"
                      value={testTarget()}
                      onChange={(e) => setTestTarget(e.currentTarget.value)}
                    >
                      <option value="">{t("control.select")}</option>
                      <For each={configuredSpecs()}>
                        {(spec) => (
                          <option value={spec.name}>
                            {t(spec.titleKey)} ({spec.name})
                          </option>
                        )}
                      </For>
                    </select>
                  </label>

                  <label
                    for="channels-test-recipient"
                    class="flex flex-col gap-1 text-[0.84rem] font-medium text-primary"
                  >
                    <span>{t("control.recipient")}</span>
                    <Input
                      required
                      id="channels-test-recipient"
                      class="w-full"
                      maxlength={512}
                      value={testRecipient()}
                      onInput={(e) => setTestRecipient(e.currentTarget.value)}
                    />
                  </label>
                </div>

                <label class="flex flex-col gap-1 text-[0.84rem] font-medium text-primary">
                  <span>{t("control.message")}</span>
                  <textarea
                    required
                    rows={3}
                    class="prx-input w-full"
                    value={testMessage()}
                    onInput={(e) => setTestMessage(e.currentTarget.value)}
                  />
                </label>

                <Show when={testError()}>
                  <p role="alert" class="text-sm text-danger">
                    {describeError(testError())}
                  </p>
                </Show>

                <Show when={testNotice()}>
                  <p role="status" class="text-sm text-secondary">
                    {testNotice()}
                  </p>
                </Show>

                <div class="flex items-center justify-between gap-3">
                  <p class="text-[0.76rem] text-secondary">{t("control.channelNote")}</p>
                  <Button type="submit" disabled={testSending() || !testTarget()}>
                    <Icon icon={Send} size={14} />
                    <span>{t("control.testSend")}</span>
                  </Button>
                </div>
              </form>
            </Show>
          </div>
        </Show>
      </Card>

      {/* Channel Configuration Drawer */}
      <Show when={editingSpec()}>
        {(specAccessor) => {
          const spec = () => specAccessor();
          const currentEntry = () => entryFor(spec().name);
          return (
            <Drawer side="end" title={t(spec().titleKey)} onClose={closeDrawer}>
              <div class="flex flex-col gap-4">
                <div class="flex flex-wrap items-center gap-2">
                  <Badge tone={currentEntry().configured ? "success" : "neutral"}>
                    {t(currentEntry().configured ? "channels.configured" : "channels.unconfigured")}
                  </Badge>
                  <Badge>{t(spec().transportKey)}</Badge>
                </div>
                <p class="text-[0.85rem] text-secondary">{t(spec().summaryKey)}</p>

                <Show when={drawerError()}>
                  <p role="alert" class="rounded-xl bg-danger/10 px-3.5 py-2.5 text-sm text-danger">
                    {describeError(drawerError())}
                  </p>
                </Show>

                <form
                  class="flex flex-col gap-4"
                  onSubmit={(e) => {
                    e.preventDefault();
                    void handleSave(spec());
                  }}
                >
                  <fieldset disabled={saving()} class="flex flex-col gap-3.5">
                    <For each={spec().fields}>
                      {(field) => renderField(field, currentEntry().secrets ?? {})}
                    </For>
                  </fieldset>

                  <div class="flex flex-wrap items-center justify-between gap-2 border-t border-line pt-4">
                    <Show when={currentEntry().configured} fallback={<span />}>
                      <Button
                        variant="danger"
                        disabled={saving()}
                        onClick={() => void handleRemove(spec())}
                      >
                        <Icon icon={Trash2} size={14} />
                        <span>{t("channels.remove")}</span>
                      </Button>
                    </Show>

                    <Button type="submit" disabled={saving()}>
                      {t("channels.save")}
                    </Button>
                  </div>
                </form>
              </div>
            </Drawer>
          );
        }}
      </Show>
    </div>
  );
}
