import { Portal } from "@solidjs/web";
import { Layers } from "lucide";
import { createEffect, createSignal, Show } from "solid-js";
import { formatNumber, t } from "../../i18n";
import { type ContextMeterSnapshot, formatCompactTokens } from "../../lib/chatTrace";
import { cx } from "../../lib/cx";
import { Icon } from "../ui/icon";

type PopoverPos = {
  insetBlockEnd: number;
  insetInlineStart: number;
};

const RING_RADIUS = 5.5;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

export function ContextMeter(props: {
  context: ContextMeterSnapshot | null;
  onCompact?: () => void;
  busy?: boolean;
}) {
  const [open, setOpen] = createSignal(false);
  const [pos, setPos] = createSignal<PopoverPos>({ insetBlockEnd: 0, insetInlineStart: 12 });
  let triggerRef: HTMLButtonElement | undefined;
  let panelRef: HTMLDivElement | undefined;

  const percent = () => {
    const ctx = props.context;
    if (!ctx || ctx.context_window <= 0) return 0;
    const raw =
      typeof ctx.percent === "number" && Number.isFinite(ctx.percent)
        ? ctx.percent
        : (ctx.used_tokens / ctx.context_window) * 100;
    return Math.min(100, Math.max(0, raw));
  };

  const roundedPercent = () => Math.round(percent());

  const dashOffset = () => RING_CIRCUMFERENCE * (1 - percent() / 100);

  const toneClass = () => {
    const pct = percent();
    if (pct >= 90) return "text-danger";
    if (pct >= 75) return "text-warning";
    return "text-accent";
  };

  const barClass = () => {
    const pct = percent();
    if (pct >= 90) return "bg-danger";
    if (pct >= 75) return "bg-warning";
    return "bg-accent";
  };

  const cacheHitPercent = () => {
    const ctx = props.context;
    const cacheRead = ctx?.cache_read_tokens;
    if (typeof cacheRead !== "number" || cacheRead <= 0) return null;
    const prompt = ctx?.prompt_tokens ?? 0;
    const denom = prompt >= cacheRead ? prompt : prompt + cacheRead;
    if (denom <= 0) return null;
    return Math.min(100, Math.max(0, (cacheRead / denom) * 100))
      .toFixed(1)
      .replace(/\.0$/, "");
  };

  const updatePosition = () => {
    if (!triggerRef) return;
    const rect = triggerRef.getBoundingClientRect();
    const isRtl = document.documentElement.dir === "rtl";
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const rawStart = isRtl ? vw - rect.right : rect.left;
    const clampedStart = Math.max(12, Math.min(rawStart, vw - 312));
    const clampedBottom = Math.max(12, vh - rect.top + 8);
    setPos({ insetBlockEnd: clampedBottom, insetInlineStart: clampedStart });
  };

  createEffect(
    () => open(),
    (isOpen) => {
      if (!isOpen) return;
      updatePosition();

      const onKeyDown = (event: KeyboardEvent) => {
        if (event.key === "Escape") {
          setOpen(false);
          triggerRef?.focus();
        }
      };
      const onPointerDown = (event: PointerEvent) => {
        const target = event.target as Node | null;
        if (target && (triggerRef?.contains(target) || panelRef?.contains(target))) {
          return;
        }
        setOpen(false);
      };
      const onViewportChange = () => updatePosition();

      window.addEventListener("keydown", onKeyDown);
      window.addEventListener("pointerdown", onPointerDown, true);
      window.addEventListener("resize", onViewportChange);
      window.addEventListener("scroll", onViewportChange, true);
      return () => {
        window.removeEventListener("keydown", onKeyDown);
        window.removeEventListener("pointerdown", onPointerDown, true);
        window.removeEventListener("resize", onViewportChange);
        window.removeEventListener("scroll", onViewportChange, true);
      };
    },
  );

  return (
    <Show when={props.context && props.context.context_window > 0}>
      <span class="inline-flex items-center">
        <button
          ref={triggerRef}
          type="button"
          aria-haspopup="dialog"
          aria-expanded={open() ? "true" : "false"}
          aria-label={t("chat.contextTitle")}
          title={t("chat.contextTitle")}
          onClick={() => setOpen(!open())}
          class={cx(
            "prx-tabular inline-flex items-center gap-1.5 rounded-md px-1.5 py-0.5 font-mono text-[0.72rem] transition-colors hover:bg-subtle hover:text-primary",
            percent() >= 90
              ? "text-danger"
              : percent() >= 75
                ? "text-warning"
                : "text-secondary/85",
          )}
        >
          <svg
            width="14"
            height="14"
            viewBox="0 0 16 16"
            aria-hidden="true"
            class="shrink-0 -rotate-90"
          >
            <circle
              cx="8"
              cy="8"
              r={RING_RADIUS}
              fill="none"
              stroke="currentColor"
              stroke-opacity="0.22"
              stroke-width="2"
            />
            <circle
              cx="8"
              cy="8"
              r={RING_RADIUS}
              fill="none"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
              stroke-dasharray={String(RING_CIRCUMFERENCE)}
              stroke-dashoffset={String(dashOffset())}
              class={cx("transition-[stroke-dashoffset] duration-300", toneClass())}
            />
          </svg>
          <span>{roundedPercent()}%</span>
        </button>

        <Show when={open() && props.context}>
          {(ctx) => (
            <Portal>
              <div
                ref={panelRef}
                role="dialog"
                aria-label={t("chat.contextTitle")}
                style={{
                  position: "fixed",
                  "inset-block-end": `${pos().insetBlockEnd}px`,
                  "inset-inline-start": `${pos().insetInlineStart}px`,
                  "z-index": "60",
                }}
                class="w-[min(19.5rem,calc(100vw-24px))] rounded-2xl border border-line bg-card p-4 text-[0.78rem] text-secondary shadow-[var(--prx-shadow-lg)]"
              >
                <div class="mb-2 flex items-center justify-between gap-2 text-primary">
                  <span class="inline-flex items-center gap-1.5 font-medium">
                    <Icon icon={Layers} size={13} class={toneClass()} />
                    <span>{t("chat.contextTitle")}</span>
                  </span>
                  <span class={cx("prx-tabular font-mono font-semibold", toneClass())}>
                    {roundedPercent()}%
                  </span>
                </div>

                <div class="mb-2.5 h-1.5 w-full overflow-hidden rounded-full bg-subtle">
                  <div
                    class={cx("h-full rounded-full transition-all duration-300", barClass())}
                    style={{ width: `${percent()}%` }}
                  />
                </div>

                <p class="prx-tabular mb-3 font-mono text-[0.75rem] text-primary">
                  {t("chat.contextUsed", {
                    used: formatCompactTokens(ctx().used_tokens),
                    window: formatCompactTokens(ctx().context_window),
                  })}
                </p>

                <dl class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 border-t border-line/75 pt-2.5">
                  <Show
                    when={
                      typeof ctx().prompt_tokens === "number" && (ctx().prompt_tokens ?? -1) >= 0
                    }
                  >
                    <dt class="text-secondary/85">{t("chat.usageInput")}</dt>
                    <dd class="prx-tabular text-end font-mono text-primary">
                      {formatNumber(ctx().prompt_tokens ?? 0)}
                    </dd>
                  </Show>

                  <Show
                    when={
                      typeof ctx().cache_read_tokens === "number" &&
                      (ctx().cache_read_tokens ?? 0) > 0
                    }
                  >
                    <dt class="text-secondary/85">{t("chat.usageCacheRead")}</dt>
                    <dd class="prx-tabular text-end font-mono text-primary">
                      {formatNumber(ctx().cache_read_tokens ?? 0)}
                      <Show when={cacheHitPercent()}>
                        {(pct) => <span class="ms-1 text-success">({pct()}%)</span>}
                      </Show>
                    </dd>
                  </Show>

                  <Show
                    when={
                      typeof ctx().completion_tokens === "number" &&
                      (ctx().completion_tokens ?? -1) >= 0
                    }
                  >
                    <dt class="text-secondary/85">{t("chat.usageOutput")}</dt>
                    <dd class="prx-tabular text-end font-mono text-primary">
                      {formatNumber(ctx().completion_tokens ?? 0)}
                    </dd>
                  </Show>
                </dl>

                <Show when={props.onCompact}>
                  <div class="mt-3 border-t border-line/75 pt-2.5">
                    <button
                      type="button"
                      disabled={props.busy}
                      onClick={() => {
                        setOpen(false);
                        props.onCompact?.();
                      }}
                      class="prx-button prx-button-secondary w-full text-[0.76rem]"
                    >
                      <Icon icon={Layers} size={13} />
                      <span>{t("chat.contextCompact")}</span>
                    </button>
                  </div>
                </Show>
              </div>
            </Portal>
          )}
        </Show>
      </span>
    </Show>
  );
}
