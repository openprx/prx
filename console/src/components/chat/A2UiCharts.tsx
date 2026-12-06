import { createMemo, createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import type { A2UiChartSurface } from "../../lib/a2ui";
import { cx } from "../../lib/cx";

const EDITORIAL_PALETTE = [
  "#C45735",
  "#2E6F5E",
  "#3B6EA5",
  "#D48A28",
  "#7A5BA8",
  "#B85070",
] as const;

function formatAxisNumber(value: number): string {
  const abs = Math.abs(value);
  if (abs >= 1_000_000) return `${(value / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  if (abs >= 1_000) return `${(value / 1_000).toFixed(1).replace(/\.0$/, "")}K`;
  if (Number.isInteger(value)) return String(value);
  return value.toFixed(1).replace(/\.0$/, "");
}

type ChartHover = {
  label: string;
  series: string;
  value: number;
  percent?: number;
  color: string;
};

function sliceColor(index: number, explicit?: string): string {
  if (explicit && /^#[0-9a-fA-F]{3,8}$/.test(explicit)) return explicit;
  return EDITORIAL_PALETTE[index % EDITORIAL_PALETTE.length] ?? "#C45735";
}

function polarToCartesian(cxPos: number, cyPos: number, radius: number, angleDeg: number) {
  const rad = ((angleDeg - 90) * Math.PI) / 180;
  return {
    x: cxPos + radius * Math.cos(rad),
    y: cyPos + radius * Math.sin(rad),
  };
}

function describeArcSlice(
  cxPos: number,
  cyPos: number,
  outerR: number,
  innerR: number,
  startDeg: number,
  endDeg: number,
): string {
  const sweep = Math.min(359.99, Math.max(0.01, endDeg - startDeg));
  const largeArc = sweep > 180 ? 1 : 0;
  const outerStart = polarToCartesian(cxPos, cyPos, outerR, startDeg);
  const outerEnd = polarToCartesian(cxPos, cyPos, outerR, startDeg + sweep);
  if (innerR <= 0) {
    return [
      `M ${cxPos} ${cyPos}`,
      `L ${outerStart.x.toFixed(2)} ${outerStart.y.toFixed(2)}`,
      `A ${outerR} ${outerR} 0 ${largeArc} 1 ${outerEnd.x.toFixed(2)} ${outerEnd.y.toFixed(2)}`,
      "Z",
    ].join(" ");
  }
  const innerEnd = polarToCartesian(cxPos, cyPos, innerR, startDeg + sweep);
  const innerStart = polarToCartesian(cxPos, cyPos, innerR, startDeg);
  return [
    `M ${outerStart.x.toFixed(2)} ${outerStart.y.toFixed(2)}`,
    `A ${outerR} ${outerR} 0 ${largeArc} 1 ${outerEnd.x.toFixed(2)} ${outerEnd.y.toFixed(2)}`,
    `L ${innerEnd.x.toFixed(2)} ${innerEnd.y.toFixed(2)}`,
    `A ${innerR} ${innerR} 0 ${largeArc} 0 ${innerStart.x.toFixed(2)} ${innerStart.y.toFixed(2)}`,
    "Z",
  ].join(" ");
}

function niceAxisUpper(rawMax: number): number {
  if (rawMax <= 0) return 1;
  const roughStep = rawMax / 4;
  const pow = 10 ** Math.floor(Math.log10(roughStep));
  const frac = roughStep / pow;
  const niceFrac = frac <= 1 ? 1 : frac <= 2 ? 2 : frac <= 2.5 ? 2.5 : frac <= 5 ? 5 : 10;
  return niceFrac * pow * 4;
}

export function A2UiChartView(props: { surface: A2UiChartSurface }) {
  const [hovered, setHovered] = createSignal<ChartHover | null>(null);
  const data = () => props.surface.data;
  const unitSuffix = () => (data().unit ? ` ${data().unit}` : "");

  const isRadial = () => data().chart_type === "pie" || data().chart_type === "donut";

  const chartBounds = createMemo(() => {
    let maxVal = 0;
    let minVal = 0;
    for (const s of data().series) {
      for (const v of s.values) {
        if (v > maxVal) maxVal = v;
        if (v < minVal) minVal = v;
      }
    }
    if (maxVal === minVal) maxVal = minVal + 1;
    if (minVal >= 0) {
      const upper = niceAxisUpper(maxVal * 1.08);
      return { min: 0, max: upper > 0 ? upper : 1 };
    }
    const range = maxVal - minVal;
    const paddedMax = maxVal + range * 0.12;
    const paddedMin = minVal - range * 0.1;
    return { min: paddedMin, max: paddedMax > paddedMin ? paddedMax : paddedMin + 1 };
  });

  const radialSlices = createMemo(() => {
    const firstSeries = data().series[0];
    if (!firstSeries) return [];
    const values = firstSeries.values.map((v) => Math.max(0, v));
    const total = values.reduce((acc, v) => acc + v, 0);
    if (total <= 0) return [];
    let cursor = 0;
    return values.map((value, idx) => {
      const pct = (value / total) * 100;
      const startDeg = cursor;
      const sweep = (value / total) * 360;
      cursor += sweep;
      return {
        label: data().labels[idx] ?? `#${idx + 1}`,
        value,
        percent: pct,
        color: sliceColor(idx),
        startDeg,
        endDeg: startDeg + sweep,
      };
    });
  });

  const radialTotal = createMemo(() => radialSlices().reduce((acc, item) => acc + item.value, 0));

  // Cartesian chart geometry constants
  const W = 600;
  const H = 236;
  const padStart = 48;
  const padEnd = 16;
  const padTop = 18;
  const padBottom = 34;
  const plotW = W - padStart - padEnd;
  const plotH = H - padTop - padBottom;

  const yPos = (value: number) => {
    const { min, max } = chartBounds();
    const ratio = (value - min) / (max - min);
    return padTop + plotH - ratio * plotH;
  };

  const gridTicks = createMemo(() => {
    const { min, max } = chartBounds();
    const steps = 4;
    return Array.from({ length: steps + 1 }, (_, i) => {
      const val = min + ((max - min) * i) / steps;
      return { value: val, y: yPos(val) };
    });
  });

  const labelStep = createMemo(() => {
    const count = data().labels.length;
    if (count <= 8) return 1;
    return Math.ceil(count / 8);
  });

  return (
    <div class="grid gap-3">
      {/* Live hover readout strip */}
      <div class="flex min-h-6 flex-wrap items-center justify-between gap-2 text-[0.76rem]">
        <Show
          when={hovered()}
          fallback={
            <div class="flex flex-wrap items-center gap-3">
              <For each={isRadial() ? [] : data().series}>
                {(series, sIdx) => (
                  <span class="inline-flex items-center gap-1.5 text-secondary">
                    <span
                      class="h-2.5 w-2.5 shrink-0 rounded-full"
                      style={{ background: sliceColor(sIdx(), series.color) }}
                    />
                    <span>{series.name}</span>
                  </span>
                )}
              </For>
            </div>
          }
        >
          {(tip) => (
            <div class="inline-flex items-center gap-2 rounded-full border border-line bg-subtle/85 px-2.5 py-0.5 text-primary">
              <span class="h-2 w-2 shrink-0 rounded-full" style={{ background: tip().color }} />
              <span class="font-medium">{tip().label}</span>
              <Show when={!isRadial() && data().series.length > 1}>
                <span class="text-secondary">· {tip().series}</span>
              </Show>
              <span class="prx-tabular font-mono font-semibold text-accent">
                {tip().value.toLocaleString()}
                {unitSuffix()}
              </span>
              <Show when={tip().percent !== undefined}>
                <span class="prx-tabular font-mono text-secondary">
                  ({(tip().percent ?? 0).toFixed(1)}%)
                </span>
              </Show>
            </div>
          )}
        </Show>
      </div>

      <Show
        when={!isRadial()}
        fallback={
          <div class="grid items-center gap-4 sm:grid-cols-[minmax(0,220px)_1fr]">
            <Show
              when={radialSlices().length > 0}
              fallback={<p class="text-sm text-secondary">{t("a2ui.noData")}</p>}
            >
              <svg
                viewBox="0 0 220 220"
                class="mx-auto h-48 w-48 overflow-visible"
                role="img"
                aria-label={props.surface.title ?? t("a2ui.badgeChart")}
              >
                <For each={radialSlices()}>
                  {(slice) => {
                    const innerR = data().chart_type === "donut" ? 54 : 0;
                    const isActive = () => hovered()?.label === slice.label;
                    return (
                      <path
                        role="option"
                        aria-selected={isActive() ? "true" : "false"}
                        tabindex={0}
                        aria-label={`${slice.label}: ${slice.value.toLocaleString()}${unitSuffix()} (${slice.percent.toFixed(1)}%)`}
                        d={describeArcSlice(
                          110,
                          110,
                          isActive() ? 94 : 88,
                          innerR,
                          slice.startDeg,
                          slice.endDeg,
                        )}
                        fill={slice.color}
                        stroke="var(--color-card)"
                        stroke-width="2"
                        class="cursor-pointer transition-all duration-150"
                        onMouseEnter={() =>
                          setHovered({
                            label: slice.label,
                            series: data().series[0]?.name ?? "",
                            value: slice.value,
                            percent: slice.percent,
                            color: slice.color,
                          })
                        }
                        onFocus={() =>
                          setHovered({
                            label: slice.label,
                            series: data().series[0]?.name ?? "",
                            value: slice.value,
                            percent: slice.percent,
                            color: slice.color,
                          })
                        }
                        onMouseLeave={() => setHovered(null)}
                        onBlur={() => setHovered(null)}
                      />
                    );
                  }}
                </For>
                <Show when={data().chart_type === "donut"}>
                  <text
                    x="110"
                    y="106"
                    text-anchor="middle"
                    class="fill-primary text-[16px] font-semibold"
                    style={{ "font-variant-numeric": "tabular-nums" }}
                  >
                    {formatAxisNumber(radialTotal())}
                  </text>
                  <Show when={data().unit}>
                    {(u) => (
                      <text x="110" y="124" text-anchor="middle" class="fill-secondary text-[11px]">
                        {u()}
                      </text>
                    )}
                  </Show>
                </Show>
              </svg>

              <div class="grid gap-1.5">
                <For each={radialSlices()}>
                  {(slice) => (
                    <button
                      type="button"
                      onMouseEnter={() =>
                        setHovered({
                          label: slice.label,
                          series: data().series[0]?.name ?? "",
                          value: slice.value,
                          percent: slice.percent,
                          color: slice.color,
                        })
                      }
                      onFocus={() =>
                        setHovered({
                          label: slice.label,
                          series: data().series[0]?.name ?? "",
                          value: slice.value,
                          percent: slice.percent,
                          color: slice.color,
                        })
                      }
                      onMouseLeave={() => setHovered(null)}
                      onBlur={() => setHovered(null)}
                      class={cx(
                        "flex w-full items-center gap-2 rounded-lg px-2 py-1 text-start text-[0.8rem] transition-colors",
                        hovered()?.label === slice.label ? "bg-subtle" : "hover:bg-subtle/60",
                      )}
                    >
                      <span
                        class="h-2.5 w-2.5 shrink-0 rounded-full"
                        style={{ background: slice.color }}
                      />
                      <span class="min-w-0 flex-1 truncate text-primary">{slice.label}</span>
                      <span class="prx-tabular font-mono text-[0.76rem] text-secondary">
                        {slice.value.toLocaleString()}
                        {unitSuffix()}
                      </span>
                      <span class="prx-tabular w-12 text-end font-mono text-[0.74rem] text-secondary/80">
                        {slice.percent.toFixed(1)}%
                      </span>
                    </button>
                  )}
                </For>
              </div>
            </Show>
          </div>
        }
      >
        <div class="w-full overflow-x-auto">
          <svg
            viewBox={`0 0 ${W} ${H}`}
            class="h-auto w-full min-w-[340px]"
            role="img"
            aria-label={props.surface.title ?? t("a2ui.badgeChart")}
          >
            {/* Horizontal gridlines + Y labels */}
            <For each={gridTicks()}>
              {(tick) => (
                <g>
                  <line
                    x1={padStart}
                    y1={tick.y}
                    x2={W - padEnd}
                    y2={tick.y}
                    stroke="var(--color-line)"
                    stroke-dasharray={tick.value === 0 ? undefined : "3 3"}
                  />
                  <text
                    x={padStart - 8}
                    y={tick.y + 4}
                    text-anchor="end"
                    class="fill-secondary text-[10.5px]"
                    style={{ "font-variant-numeric": "tabular-nums" }}
                  >
                    {formatAxisNumber(tick.value)}
                  </text>
                </g>
              )}
            </For>

            {/* Bar Chart */}
            <Show when={data().chart_type === "bar"}>
              {(() => {
                const count = Math.max(1, data().labels.length);
                const seriesCount = Math.max(1, data().series.length);
                const groupW = plotW / count;
                const innerW = Math.min(groupW * 0.72, seriesCount * 38);
                const barW = Math.max(6, innerW / seriesCount - 3);
                const baselineY = yPos(Math.max(chartBounds().min, 0));

                return (
                  <For each={data().labels}>
                    {(label, idx) => {
                      const groupStart = padStart + idx() * groupW + (groupW - innerW) / 2;
                      return (
                        <g>
                          <For each={data().series}>
                            {(series, sIdx) => {
                              const val = series.values[idx()] ?? 0;
                              const color = sliceColor(sIdx(), series.color);
                              const topY = Math.min(yPos(val), baselineY);
                              const barH = Math.max(2, Math.abs(baselineY - yPos(val)));
                              const x = groupStart + sIdx() * (barW + 3);
                              const active = () =>
                                hovered()?.label === label && hovered()?.series === series.name;
                              return (
                                <g
                                  role="option"
                                  aria-selected={active() ? "true" : "false"}
                                  tabindex={0}
                                  aria-label={`${label} · ${series.name}: ${val.toLocaleString()}${unitSuffix()}`}
                                  class="cursor-pointer"
                                  onMouseEnter={() =>
                                    setHovered({ label, series: series.name, value: val, color })
                                  }
                                  onFocus={() =>
                                    setHovered({ label, series: series.name, value: val, color })
                                  }
                                  onMouseLeave={() => setHovered(null)}
                                  onBlur={() => setHovered(null)}
                                >
                                  <rect
                                    x={x}
                                    y={topY}
                                    width={barW}
                                    height={barH}
                                    rx="4"
                                    fill={color}
                                    opacity={hovered() && !active() ? 0.55 : 0.92}
                                  />
                                  <Show when={count <= 8 && seriesCount === 1}>
                                    <text
                                      x={x + barW / 2}
                                      y={Math.max(12, topY - 5)}
                                      text-anchor="middle"
                                      class="fill-secondary text-[10px]"
                                      style={{ "font-variant-numeric": "tabular-nums" }}
                                    >
                                      {formatAxisNumber(val)}
                                    </text>
                                  </Show>
                                </g>
                              );
                            }}
                          </For>
                        </g>
                      );
                    }}
                  </For>
                );
              })()}
            </Show>

            {/* Line Chart */}
            <Show when={data().chart_type === "line"}>
              {(() => {
                const count = Math.max(1, data().labels.length);
                const xAt = (idx: number) =>
                  count === 1 ? padStart + plotW / 2 : padStart + (idx / (count - 1)) * plotW;

                return (
                  <For each={data().series}>
                    {(series, sIdx) => {
                      const color = sliceColor(sIdx(), series.color);
                      const points = series.values.map((val, idx) => ({
                        x: xAt(idx),
                        y: yPos(val),
                        val,
                        label: data().labels[idx] ?? `#${idx + 1}`,
                      }));
                      const polyline = points
                        .map((p) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`)
                        .join(" ");
                      return (
                        <g>
                          <polyline
                            fill="none"
                            stroke={color}
                            stroke-width="2.25"
                            stroke-linecap="round"
                            stroke-linejoin="round"
                            points={polyline}
                          />
                          <For each={points}>
                            {(pt) => {
                              const active = () =>
                                hovered()?.label === pt.label && hovered()?.series === series.name;
                              return (
                                <circle
                                  role="option"
                                  aria-selected={active() ? "true" : "false"}
                                  tabindex={0}
                                  aria-label={`${pt.label} · ${series.name}: ${pt.val.toLocaleString()}${unitSuffix()}`}
                                  cx={pt.x}
                                  cy={pt.y}
                                  r={active() ? 5.5 : 3.5}
                                  fill="var(--color-card)"
                                  stroke={color}
                                  stroke-width="2.25"
                                  class="cursor-pointer transition-all"
                                  onMouseEnter={() =>
                                    setHovered({
                                      label: pt.label,
                                      series: series.name,
                                      value: pt.val,
                                      color,
                                    })
                                  }
                                  onFocus={() =>
                                    setHovered({
                                      label: pt.label,
                                      series: series.name,
                                      value: pt.val,
                                      color,
                                    })
                                  }
                                  onMouseLeave={() => setHovered(null)}
                                  onBlur={() => setHovered(null)}
                                />
                              );
                            }}
                          </For>
                        </g>
                      );
                    }}
                  </For>
                );
              })()}
            </Show>

            {/* X-axis labels */}
            <For each={data().labels}>
              {(label, idx) => {
                const count = Math.max(1, data().labels.length);
                const x =
                  data().chart_type === "line"
                    ? count === 1
                      ? padStart + plotW / 2
                      : padStart + (idx() / (count - 1)) * plotW
                    : padStart + (idx() + 0.5) * (plotW / count);
                return (
                  <Show when={idx() % labelStep() === 0 || idx() === count - 1}>
                    <text
                      x={x}
                      y={H - 10}
                      text-anchor="middle"
                      class="fill-secondary text-[10.5px]"
                    >
                      {label.length > 14 ? `${label.slice(0, 13)}…` : label}
                    </text>
                  </Show>
                );
              }}
            </For>
          </svg>
        </div>
      </Show>
    </div>
  );
}
