import { Activity, RefreshCw } from "lucide";
import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import {
  awareness,
  type ChannelConnectionState,
  channelStateLabelKey,
  channelStateTone,
  extractChannelSnapshots,
  extractScheduleSnapshots,
  extractWorkerSnapshots,
  scheduleStatusLabelKey,
  scheduleStatusTone,
} from "../../lib/awareness";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Card, CardTitle } from "../ui/card";
import { Icon } from "../ui/icon";
import { EmptyState, TableSkeleton } from "../ui/state";

export function AwarenessOverviewCard(props: { class?: string }) {
  const [nowMs, setNowMs] = createSignal(Date.now());
  const clock = setInterval(() => setNowMs(Date.now()), 5000);
  onCleanup(() => clearInterval(clock));

  const snap = () => awareness.state().value;
  const channels = createMemo(() => extractChannelSnapshots(snap(), nowMs()));
  const schedules = createMemo(() => extractScheduleSnapshots(snap()));
  const workers = createMemo(() => extractWorkerSnapshots(snap()));

  const channelCounts = createMemo(() => {
    const counts: Record<ChannelConnectionState, number> = {
      connected: 0,
      connecting: 0,
      reconnecting: 0,
      degraded: 0,
      disconnected: 0,
      disabled: 0,
      unconfigured: 0,
      unknown: 0,
      stale: 0,
    };
    for (const ch of channels()) {
      counts[ch.state] = (counts[ch.state] ?? 0) + 1;
    }
    return counts;
  });

  const freshnessText = createMemo(() => {
    const observed = snap()?.observed_at_ms;
    if (!observed) return t("common.unknown");
    const elapsedSec = Math.max(0, Math.floor((nowMs() - observed) / 1000));
    return elapsedSec < 3
      ? t("awareness.freshNow")
      : t("awareness.freshSeconds", { seconds: elapsedSec });
  });

  const isWsLive = () => awareness.wsStatus() === "connected";

  return (
    <Card class={props.class}>
      <div class="flex flex-wrap items-start justify-between gap-2.5">
        <div class="min-w-0 flex-1">
          <div class="flex flex-wrap items-center gap-2">
            <Icon icon={Activity} size={16} class="shrink-0 text-accent" />
            <CardTitle>{t("awareness.title")}</CardTitle>
            <span class="inline-flex items-center gap-1.5 rounded-full bg-subtle px-2.5 py-0.5 text-[0.72rem] font-medium text-secondary">
              <span
                aria-hidden="true"
                class={`h-2 w-2 rounded-full ${isWsLive() ? "bg-success" : "bg-warning"}`}
              />
              <span>{t(isWsLive() ? "awareness.streamLive" : "awareness.streamPolling")}</span>
            </span>
          </div>
          <p class="mt-0.5 text-[0.8125rem] text-secondary">{t("awareness.subtitle")}</p>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <Show when={snap()}>
            {(s) => (
              <div class="flex flex-wrap items-center gap-1.5 text-[0.72rem] text-secondary">
                <span class="rounded-full bg-subtle px-2.5 py-1 prx-tabular">
                  {freshnessText()}
                </span>
                <code
                  dir="ltr"
                  class="rounded-full bg-subtle px-2.5 py-1 font-mono text-[0.7rem] text-secondary"
                >
                  {t("awareness.cursor", { cursor: s().cursor })}
                </code>
              </div>
            )}
          </Show>
          <Button
            variant="secondary"
            disabled={awareness.state().loading}
            onClick={() => void awareness.refresh()}
          >
            <Icon icon={RefreshCw} size={13} />
            <span>{t("control.refresh")}</span>
          </Button>
        </div>
      </div>

      <Show when={awareness.state().loading && !snap()}>
        <TableSkeleton rows={3} />
      </Show>

      <Show when={awareness.state().error && !snap()}>
        <p role="status" class="text-sm text-warning">
          {describeError(awareness.state().error)}
        </p>
      </Show>

      <Show when={snap()}>
        {(s) => (
          <>
            <dl class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <div class="prx-metric">
                <dt class="truncate text-[0.75rem] font-medium text-secondary">
                  {t("awareness.activeFlows")}
                </dt>
                <dd class="mt-1 text-[1.35rem] font-semibold tracking-[-0.02em] text-primary prx-tabular">
                  <bdi>{s().summary_counts.active_flows}</bdi>
                </dd>
              </div>

              <div class="prx-metric">
                <dt class="truncate text-[0.75rem] font-medium text-secondary">
                  {t("awareness.activeWorkers")}
                </dt>
                <dd class="mt-1 text-[1.35rem] font-semibold tracking-[-0.02em] text-primary prx-tabular">
                  <bdi>{s().summary_counts.active_workers}</bdi>
                </dd>
              </div>

              <div class="prx-metric">
                <dt class="truncate text-[0.75rem] font-medium text-secondary">
                  {t("awareness.channelsSummary")}
                </dt>
                <dd class="mt-1.5 flex flex-wrap items-center gap-1.5 text-[0.75rem]">
                  <Badge tone="success" class="prx-tabular">
                    {t("awareness.channelState.connected")}: {channelCounts().connected}
                  </Badge>
                  <Show when={channelCounts().reconnecting + channelCounts().connecting > 0}>
                    <Badge tone="warning" class="prx-tabular">
                      {t("awareness.channelState.reconnecting")}:{" "}
                      {channelCounts().reconnecting + channelCounts().connecting}
                    </Badge>
                  </Show>
                  <Show when={channelCounts().degraded + channelCounts().disconnected > 0}>
                    <Badge tone="danger" class="prx-tabular">
                      {t("awareness.channelState.degraded")}:{" "}
                      {channelCounts().degraded + channelCounts().disconnected}
                    </Badge>
                  </Show>
                  <Show when={channelCounts().stale > 0}>
                    <Badge tone="warning" class="prx-tabular">
                      {t("awareness.channelState.stale")}: {channelCounts().stale}
                    </Badge>
                  </Show>
                  <Show when={channelCounts().disabled > 0}>
                    <Badge tone="neutral" class="prx-tabular">
                      {t("awareness.channelState.disabled")}: {channelCounts().disabled}
                    </Badge>
                  </Show>
                </dd>
              </div>

              <div class="prx-metric">
                <dt class="truncate text-[0.75rem] font-medium text-secondary">
                  {t("awareness.schedulesSummary")}
                </dt>
                <dd class="mt-1.5 flex flex-wrap items-center gap-1.5 text-[0.75rem]">
                  <Show
                    when={schedules().length > 0}
                    fallback={<span class="text-xs text-secondary">{t("common.empty")}</span>}
                  >
                    <For each={schedules()}>
                      {(sched) => (
                        <Badge tone={scheduleStatusTone(sched.status)}>
                          <bdi>{sched.engine}</bdi>: {t(scheduleStatusLabelKey(sched.status))}
                        </Badge>
                      )}
                    </For>
                  </Show>
                </dd>
              </div>
            </dl>

            <div class="flex flex-wrap items-center gap-2 border-t border-line pt-3.5">
              <h3 class="text-[0.75rem] font-medium text-secondary">{t("nav.channels")}</h3>
              <For each={channels()} fallback={<EmptyState text={t("common.empty")} />}>
                {(ch) => (
                  <Badge tone={channelStateTone(ch.state)}>
                    <bdi>
                      {ch.channel}
                      {ch.account_label ? `:${ch.account_label}` : ""}
                    </bdi>
                    <span>·</span>
                    <span>{t(channelStateLabelKey(ch.state))}</span>
                    <Show when={ch.in_flight_turns > 0}>
                      <span class="prx-tabular">
                        ({t("awareness.inFlight", { count: ch.in_flight_turns })})
                      </span>
                    </Show>
                  </Badge>
                )}
              </For>

              <Show when={workers().length > 0}>
                <For each={workers()}>
                  {(worker) => (
                    <Badge tone="warning">
                      <bdi>{worker.agent_id || worker.work_kind}</bdi>
                      <span>·</span>
                      <bdi>{worker.status}</bdi>
                    </Badge>
                  )}
                </For>
              </Show>
            </div>
          </>
        )}
      </Show>
    </Card>
  );
}
