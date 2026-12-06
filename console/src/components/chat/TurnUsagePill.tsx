import { Portal } from "@solidjs/web";
import { Database } from "lucide";
import { createEffect, createSignal, Show } from "solid-js";
import { formatNumber, t } from "../../i18n";
import {
  formatCompactTokens,
  formatDuration,
  type TurnTrace,
  traceElapsedMs,
  usageTotalTokens,
} from "../../lib/chatTrace";
import { Icon } from "../ui/icon";

type PopoverPos = {
  insetBlockEnd: number;
  insetInlineStart: number;
};

export function TurnUsagePill(props: { trace: TurnTrace }) {
  const [open, setOpen] = createSignal(false);
  const [pos, setPos] = createSignal<PopoverPos>({ insetBlockEnd: 0, insetInlineStart: 12 });
  let triggerRef: HTMLButtonElement | undefined;
  let panelRef: HTMLDivElement | undefined;

  const totalTokens = () => usageTotalTokens(props.trace.usage);
  const routeLabel = () => {
    const provider = props.trace.provider?.trim();
    const model = props.trace.model?.trim();
    if (provider && model) return `${provider}/${model}`;
    return model || provider || "";
  };

  const hasInfo = () => totalTokens() > 0 || Boolean(routeLabel());

  const cacheHitPercent = () => {
    const usage = props.trace.usage;
    const cacheRead = usage?.cache_read_input_tokens;
    if (typeof cacheRead !== "number" || cacheRead <= 0) return null;
    const prompt = usage?.prompt_tokens ?? 0;
    const denom = prompt >= cacheRead ? prompt : prompt + cacheRead;
    if (denom <= 0) return null;
    const pct = Math.min(100, Math.max(0, (cacheRead / denom) * 100));
    return pct.toFixed(1).replace(/\.0$/, "");
  };

  const durationText = () => {
    const ms = traceElapsedMs(props.trace);
    return ms !== undefined && ms > 0 ? formatDuration(ms) : "";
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
    <Show when={hasInfo()}>
      <span class="inline-flex min-w-0">
        <button
          ref={triggerRef}
          type="button"
          aria-haspopup="dialog"
          aria-expanded={open() ? "true" : "false"}
          onClick={() => setOpen(!open())}
          class="prx-tabular inline-flex max-w-64 items-center gap-1.5 rounded-md px-2 py-1 text-[0.75rem] text-secondary transition-colors hover:bg-subtle hover:text-primary"
        >
          <Icon icon={Database} size={12} class="shrink-0 opacity-80" />
          <Show when={totalTokens() > 0}>
            <span class="shrink-0 font-mono">
              {formatCompactTokens(totalTokens())} {t("chat.tokensUnit")}
            </span>
          </Show>
          <Show when={props.trace.model}>
            {(model) => (
              <span class="truncate text-secondary/75">
                <Show when={totalTokens() > 0}>· </Show>
                <bdi>{model()}</bdi>
              </span>
            )}
          </Show>
        </button>

        <Show when={open()}>
          <Portal>
            <div
              ref={panelRef}
              role="dialog"
              aria-label={t("chat.usageTitle")}
              style={{
                position: "fixed",
                "inset-block-end": `${pos().insetBlockEnd}px`,
                "inset-inline-start": `${pos().insetInlineStart}px`,
                "z-index": "60",
              }}
              class="w-[min(20rem,calc(100vw-24px))] rounded-2xl border border-line bg-card p-4 text-[0.78rem] text-secondary shadow-[var(--prx-shadow-lg)]"
            >
              <div class="mb-2.5 flex items-center justify-between gap-3 text-primary">
                <span class="inline-flex items-center gap-1.5 font-medium">
                  <Icon icon={Database} size={13} class="text-accent" />
                  <span>{t("chat.usageTitle")}</span>
                </span>
                <Show when={totalTokens() > 0}>
                  <span class="prx-tabular font-mono font-semibold">
                    {formatNumber(totalTokens())} {t("chat.tokensUnit")}
                  </span>
                </Show>
              </div>

              <div class="mb-2.5 border-t border-line/80" aria-hidden="true" />

              <dl class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5">
                <Show when={routeLabel()}>
                  {(route) => (
                    <>
                      <dt class="text-secondary/85">{t("chat.usageModel")}</dt>
                      <dd class="break-all text-end font-mono text-primary">
                        <bdi>{route()}</bdi>
                      </dd>
                    </>
                  )}
                </Show>

                <Show when={durationText()}>
                  {(dur) => (
                    <>
                      <dt class="text-secondary/85">{t("chat.usageDuration")}</dt>
                      <dd class="prx-tabular text-end font-mono text-primary">{dur()}</dd>
                    </>
                  )}
                </Show>

                <Show
                  when={
                    typeof props.trace.usage?.prompt_tokens === "number" &&
                    props.trace.usage.prompt_tokens >= 0
                  }
                >
                  <dt class="text-secondary/85">{t("chat.usageInput")}</dt>
                  <dd class="prx-tabular text-end font-mono text-primary">
                    {formatNumber(props.trace.usage?.prompt_tokens ?? 0)}
                  </dd>
                </Show>

                <Show
                  when={
                    typeof props.trace.usage?.cache_read_input_tokens === "number" &&
                    props.trace.usage.cache_read_input_tokens > 0
                  }
                >
                  <dt class="text-secondary/85">{t("chat.usageCacheRead")}</dt>
                  <dd class="prx-tabular text-end font-mono text-primary">
                    {formatNumber(props.trace.usage?.cache_read_input_tokens ?? 0)}
                    <Show when={cacheHitPercent()}>
                      {(pct) => <span class="ms-1 text-success">({pct()}%)</span>}
                    </Show>
                  </dd>
                </Show>

                <Show
                  when={
                    typeof props.trace.usage?.cache_creation_input_tokens === "number" &&
                    props.trace.usage.cache_creation_input_tokens > 0
                  }
                >
                  <dt class="text-secondary/85">{t("chat.usageCacheWrite")}</dt>
                  <dd class="prx-tabular text-end font-mono text-primary">
                    {formatNumber(props.trace.usage?.cache_creation_input_tokens ?? 0)}
                  </dd>
                </Show>

                <Show
                  when={
                    typeof props.trace.usage?.completion_tokens === "number" &&
                    props.trace.usage.completion_tokens >= 0
                  }
                >
                  <dt class="text-secondary/85">{t("chat.usageOutput")}</dt>
                  <dd class="prx-tabular text-end font-mono text-primary">
                    {formatNumber(props.trace.usage?.completion_tokens ?? 0)}
                  </dd>
                </Show>

                <Show
                  when={
                    typeof props.trace.usage?.reasoning_tokens === "number" &&
                    props.trace.usage.reasoning_tokens > 0
                  }
                >
                  <dt class="text-secondary/85">{t("chat.usageReasoning")}</dt>
                  <dd class="prx-tabular text-end font-mono text-primary">
                    {formatNumber(props.trace.usage?.reasoning_tokens ?? 0)}
                  </dd>
                </Show>
              </dl>
            </div>
          </Portal>
        </Show>
      </span>
    </Show>
  );
}
