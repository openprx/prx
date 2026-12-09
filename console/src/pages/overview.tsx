import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";
import { AwarenessOverviewCard } from "../components/overview/AwarenessOverviewCard";
import { Card, CardTitle } from "../components/ui/card";
import { EmptyState, TableSkeleton } from "../components/ui/state";
import { diyProfile } from "../diy/store";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { bootstrap, cost, type Snapshot, status } from "../lib/store";
import { SlotHost } from "../slots/SlotHost";

function Section<T>(props: {
  title: MessageKey;
  snapshot: Snapshot<T>;
  class?: string;
  headerRight?: JSX.Element;
  children: (value: T) => JSX.Element;
}) {
  return (
    <Card class={props.class}>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <CardTitle>{t(props.title)}</CardTitle>
        {props.headerRight}
      </div>
      <Show when={props.snapshot.loading}>
        <TableSkeleton rows={3} />
      </Show>
      <Show when={props.snapshot.error}>
        <p role="status" class="text-sm text-warning">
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

function MetricTile(props: {
  label: MessageKey;
  value: string | number | undefined;
  large?: boolean;
  tone?: "success" | "warning";
  mono?: boolean;
}) {
  const display = () => props.value ?? t("common.unknown");
  return (
    <div class="prx-metric">
      <dt class="truncate text-[0.75rem] font-medium text-secondary">{t(props.label)}</dt>
      <dd
        title={String(display())}
        class={`mt-1 flex items-center gap-2 truncate font-semibold text-primary prx-tabular ${
          props.large ? "text-[1.4rem] tracking-[-0.02em]" : "text-[1.02rem]"
        } ${props.mono ? "font-mono text-[0.9rem]" : ""}`}
      >
        <Show when={props.tone}>
          {(tone) => (
            <span
              aria-hidden="true"
              class={`h-2 w-2 shrink-0 rounded-full ${
                tone() === "success" ? "bg-success" : "bg-warning"
              }`}
            />
          )}
        </Show>
        <bdi class="truncate">{display()}</bdi>
      </dd>
    </div>
  );
}

export function Overview() {
  const orderedWidgets = () =>
    [...diyProfile().overview_widgets].filter((w) => w.enabled).sort((a, b) => a.order - b.order);

  const welcomeHero = () => diyProfile().brand.welcome_hero.trim();

  return (
    <div class="flex flex-col gap-6">
      <header class="grid gap-1.5">
        <h1 class="text-size-page font-semibold tracking-[-0.025em] text-primary">
          {t("nav.overview")}
        </h1>
        <p class="text-[0.9375rem] text-secondary">{t("overview.description")}</p>
      </header>

      <Show when={welcomeHero()}>
        <div class="rounded-card border border-line border-s-2 border-s-accent bg-selected/60 px-5 py-4">
          <p class="font-medium text-primary" dir="auto">
            {welcomeHero()}
          </p>
        </div>
      </Show>

      <div class="grid gap-5 lg:grid-cols-2">
        <AwarenessOverviewCard class="lg:col-span-2" />

        <For each={orderedWidgets()}>
          {(widget) => {
            const isWide = () => widget.span >= 2;
            const spanClass = () => (isWide() ? "lg:col-span-2" : "");
            return (
              <>
                <Show when={widget.id === "builtin.status"}>
                  <Section
                    title="overview.health"
                    snapshot={status.state()}
                    class={spanClass()}
                    headerRight={
                      <Show when={status.state().value}>
                        {(s) => (
                          <span class="inline-flex items-center gap-1.5 rounded-full bg-subtle px-2.5 py-1 text-[0.75rem] font-medium text-secondary">
                            <span
                              aria-hidden="true"
                              class={`h-2 w-2 rounded-full ${
                                s().provider_degraded ? "bg-warning" : "bg-success"
                              }`}
                            />
                            <span>{t(s().provider_degraded ? "degraded" : "healthy")}</span>
                          </span>
                        )}
                      </Show>
                    }
                  >
                    {(s) => (
                      <>
                        <dl
                          class={`grid gap-3 ${
                            isWide() ? "sm:grid-cols-2 lg:grid-cols-4" : "sm:grid-cols-2"
                          }`}
                        >
                          <MetricTile label="overview.version" value={s.version} mono />
                          <MetricTile label="overview.uptime" value={s.uptime_seconds} />
                          <MetricTile label="overview.model" value={s.model} mono />
                          <MetricTile label="overview.memory" value={s.memory_backend} />
                          <MetricTile label="overview.port" value={s.gateway_port} mono />
                          <MetricTile
                            label="overview.generation"
                            value={s.active_config_generation}
                          />
                          <MetricTile label="overview.reload" value={s.config_reload_status} />
                          <MetricTile
                            label="overview.providers"
                            value={t(s.provider_degraded ? "degraded" : "healthy")}
                            tone={s.provider_degraded ? "warning" : "success"}
                          />
                        </dl>
                        <div class="flex flex-wrap items-center gap-2 border-t border-line pt-4">
                          <h3 class="text-[0.75rem] font-medium text-secondary">
                            {t("nav.channels")}
                          </h3>
                          <For each={s.channels} fallback={<EmptyState text={t("common.empty")} />}>
                            {(channel) => (
                              <span class="rounded-full bg-subtle px-3 py-1 text-[0.78rem] font-medium text-primary">
                                <bdi>{channel}</bdi>
                              </span>
                            )}
                          </For>
                        </div>
                      </>
                    )}
                  </Section>
                </Show>

                <Show when={widget.id === "builtin.cost"}>
                  <Section title="overview.cost" snapshot={cost.state()} class={spanClass()}>
                    {(c) => (
                      <>
                        <p class="text-[0.84rem] leading-relaxed text-secondary">
                          {t("overview.costNote")}
                        </p>
                        <dl class={`grid gap-3 ${isWide() ? "sm:grid-cols-3" : "sm:grid-cols-2"}`}>
                          <div class={isWide() ? "" : "sm:col-span-2"}>
                            <div class="prx-metric py-5">
                              <dt class="truncate text-[0.75rem] font-medium text-secondary">
                                {t("overview.spend")}
                              </dt>
                              <dd class="mt-1.5 text-[2rem] font-semibold tracking-[-0.03em] text-primary prx-tabular">
                                <bdi>{c.selected?.cost_usd ?? t("common.unknown")}</bdi>
                              </dd>
                            </div>
                          </div>
                          <MetricTile
                            label="overview.tokens"
                            value={c.selected?.total_tokens}
                            large
                          />
                          <MetricTile
                            label="overview.requests"
                            value={c.selected?.requests}
                            large
                          />
                        </dl>
                      </>
                    )}
                  </Section>
                </Show>

                <Show when={widget.id === "builtin.sessions"}>
                  <Section
                    title="overview.console"
                    snapshot={bootstrap.state()}
                    class={spanClass()}
                  >
                    {(b) => (
                      <dl
                        class={`grid gap-3 ${
                          isWide() ? "sm:grid-cols-2 lg:grid-cols-4" : "sm:grid-cols-2"
                        }`}
                      >
                        <MetricTile label="overview.autonomy" value={b.autonomy} />
                        <MetricTile
                          label="overview.defaultSkin"
                          value={t(`skin.${b.default_skin}` as MessageKey)}
                        />
                        <MetricTile label="overview.localesCount" value={b.locales.length} />
                        <MetricTile
                          label="overview.override"
                          value={t(b.override_active ? "overview.enabled" : "overview.embedded")}
                        />
                      </dl>
                    )}
                  </Section>
                </Show>
              </>
            );
          }}
        </For>
      </div>

      <SlotHost slot="overview.widget" />
    </div>
  );
}
