import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { locale, type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get } from "../lib/api";

type Totals = {
  cost_usd: number;
  input_tokens: number;
  output_tokens: number;
  total_tokens: number;
  requests: number;
  reported_requests: number;
  subscription_requests: number;
  billing?: string;
};
type Report = {
  selected: Totals;
  by_model: Record<string, Totals>;
  as_of_utc: string;
  outstanding_reservation_micro_usd: number;
  reserved_requests: number;
  unsettled_dispatched_requests: number;
};
const windows = ["today", "month", "all"] as const;
type Window = (typeof windows)[number];
const label = (key: string) => t(`cost.${key}` as MessageKey);
const money = (value: number) =>
  new Intl.NumberFormat(locale(), {
    style: "currency",
    currency: "USD",
    maximumFractionDigits: 6,
  }).format(value);
const count = (value: number) => new Intl.NumberFormat(locale()).format(value);
function Bar(props: { value: number; total: number; name: string }) {
  return (
    <svg
      role="img"
      aria-label={props.name}
      viewBox="0 0 100 8"
      class="h-3 w-full"
      preserveAspectRatio="none"
    >
      <rect width="100" height="8" rx="2" fill="currentColor" opacity="0.12" />
      <rect
        width={props.total > 0 ? Math.min(100, Math.max(0, (props.value / props.total) * 100)) : 0}
        height="8"
        rx="2"
        fill="currentColor"
      />
    </svg>
  );
}
export function Cost() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [window, setWindow] = createSignal<Window>("today");
  const [report, setReport] = createSignal<Report>();
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const load = async (next: Window) => {
    if (busy()) return;
    setWindow(next);
    setReport(undefined);
    setBusy(true);
    setError(undefined);
    try {
      setReport(await get<Report>(`/api/cost?window=${next}`, controller.signal));
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  void load("today");
  const models = () =>
    Object.entries(report()?.by_model ?? {}).sort((a, b) => b[1].cost_usd - a[1].cost_usd);
  return (
    <div class="flex flex-col gap-4">
      <p class="text-secondary">{label("description")}</p>
      <div class="flex flex-wrap gap-2">
        <For each={windows}>
          {(w) => (
            <Button
              variant={window() === w ? "primary" : "secondary"}
              disabled={busy()}
              onClick={() => void load(w)}
            >
              {label(w)}
            </Button>
          )}
        </For>
        <Button variant="ghost" disabled={busy()} onClick={() => void load(window())}>
          {label("refresh")}
        </Button>
      </div>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={report()}>
        {(r) => (
          <>
            <p class="text-secondary">
              {label("asOf")}: {r().as_of_utc}
            </p>
            <div class="grid gap-3 md:grid-cols-3">
              <Card>
                <h2>{label("spend")}</h2>
                <p class="text-2xl font-semibold">{money(r().selected.cost_usd)}</p>
              </Card>
              <Card>
                <h2>{label("requests")}</h2>
                <p class="text-2xl font-semibold">{count(r().selected.requests)}</p>
                <p>
                  {label("reported")}: {count(r().selected.reported_requests)}
                </p>
                <p>
                  {label("subscription")}: {count(r().selected.subscription_requests)}
                </p>
              </Card>
              <Card>
                <h2>{label("reservations")}</h2>
                <p class="text-2xl font-semibold">
                  {money(r().outstanding_reservation_micro_usd / 1_000_000)}
                </p>
                <p>
                  {label("reserved")}: {r().reserved_requests}
                </p>
                <p>
                  {label("unsettled")}: {r().unsettled_dispatched_requests}
                </p>
              </Card>
            </div>
            <Card class="flex flex-col gap-3">
              <h2 class="font-semibold">
                {label("tokens")} · {count(r().selected.total_tokens)}
              </h2>
              <p>
                {label("input")}: {count(r().selected.input_tokens)}
              </p>
              <Bar
                value={r().selected.input_tokens}
                total={r().selected.input_tokens + r().selected.output_tokens}
                name={label("input")}
              />
              <p>
                {label("output")}: {count(r().selected.output_tokens)}
              </p>
              <Bar
                value={r().selected.output_tokens}
                total={r().selected.input_tokens + r().selected.output_tokens}
                name={label("output")}
              />
              <h3 class="font-semibold">{label("cache")}</h3>
              <p class="text-secondary">{label("cacheUnavailable")}</p>
            </Card>
            <Card class="flex flex-col gap-3">
              <h2 class="font-semibold">{label("models")}</h2>
              <Show when={!models().length}>
                <EmptyState />
              </Show>
              <For each={models()}>
                {([model, total]) => (
                  <div class="flex flex-col gap-1">
                    <div class="flex flex-wrap justify-between gap-2">
                      <bdi class="break-all">{model}</bdi>
                      <span>
                        {money(total.cost_usd)} · {count(total.requests)} {label("requests")}
                      </span>
                    </div>
                    <Bar
                      name={model}
                      value={total.cost_usd}
                      total={models().at(0)?.[1].cost_usd ?? 0}
                    />
                  </div>
                )}
              </For>
            </Card>
          </>
        )}
      </Show>
    </div>
  );
}
