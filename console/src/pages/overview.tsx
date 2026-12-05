import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";
import { Card, CardTitle } from "../components/ui/card";
import { EmptyState, TableSkeleton } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { bootstrap, cost, type Snapshot, status } from "../lib/store";

function Section<T>(props: {
  title: MessageKey;
  snapshot: Snapshot<T>;
  children: (value: T) => JSX.Element;
}) {
  return (
    <Card>
      <CardTitle>{t(props.title)}</CardTitle>
      <Show when={props.snapshot.loading}>
        <TableSkeleton rows={3} />
      </Show>
      <Show when={props.snapshot.error}>
        <p role="status" class="text-warning">
          {describeError(props.snapshot.error)}
        </p>
      </Show>
      <Show when={props.snapshot.value}>{(value) => props.children(value())}</Show>
      <Show when={!props.snapshot.loading && !props.snapshot.error && !props.snapshot.value}>
        <EmptyState text={t("common.empty")} />
      </Show>
    </Card>
  );
}
function Fact(props: { label: MessageKey; value: string | number | undefined }) {
  return (
    <div class="min-w-0 rounded-card border border-line p-3">
      <dt class="text-secondary text-sm">{t(props.label)}</dt>
      <dd class="break-all font-medium">
        <bdi>{props.value ?? t("common.unknown")}</bdi>
      </dd>
    </div>
  );
}
export function Overview() {
  return (
    <>
      <h1 class="text-size-page font-semibold">{t("nav.overview")}</h1>
      <p class="text-secondary">{t("overview.description")}</p>
      <Section title="overview.health" snapshot={status.state()}>
        {(s) => (
          <>
            <dl class="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
              <Fact label="overview.version" value={s.version} />
              <Fact label="overview.uptime" value={s.uptime_seconds} />
              <Fact label="overview.model" value={s.model} />
              <Fact label="overview.memory" value={s.memory_backend} />
              <Fact label="overview.port" value={s.gateway_port} />
              <Fact label="overview.generation" value={s.active_config_generation} />
              <Fact label="overview.reload" value={s.config_reload_status} />
              <Fact
                label="overview.providers"
                value={t(s.provider_degraded ? "degraded" : "healthy")}
              />
            </dl>
            <h3>{t("nav.channels")}</h3>
            <div class="flex flex-wrap gap-2">
              <For each={s.channels} fallback={<EmptyState text={t("common.empty")} />}>
                {(channel) => (
                  <span class="rounded-chip bg-selected px-2 py-1">
                    <bdi>{channel}</bdi>
                  </span>
                )}
              </For>
            </div>
          </>
        )}
      </Section>
      <div class="grid gap-4 lg:grid-cols-2">
        <Section title="overview.cost" snapshot={cost.state()}>
          {(c) => (
            <>
              <p class="text-secondary">{t("overview.costNote")}</p>
              <dl class="grid gap-2">
                <Fact label="overview.spend" value={c.selected?.cost_usd} />
                <Fact label="overview.tokens" value={c.selected?.total_tokens} />
                <Fact label="overview.requests" value={c.selected?.requests} />
              </dl>
            </>
          )}
        </Section>
        <Section title="overview.console" snapshot={bootstrap.state()}>
          {(b) => (
            <dl class="grid gap-2">
              <Fact label="overview.autonomy" value={b.autonomy} />
              <Fact
                label="overview.defaultSkin"
                value={t(`skin.${b.default_skin}` as MessageKey)}
              />
              <Fact label="overview.localesCount" value={b.locales.length} />
              <Fact
                label="overview.override"
                value={t(b.override_active ? "overview.enabled" : "overview.embedded")}
              />
            </dl>
          )}
        </Section>
      </div>
    </>
  );
}
