import { Check, ChevronDown, Circle, ListTodo, Sparkles, X } from "lucide";
import { createMemo, createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import {
  type A2UiProgressSurface,
  type ActivitySnapshot,
  type CustomEventEntry,
  computeActivityPercent,
} from "../../lib/a2ui";
import { cx } from "../../lib/cx";
import { Icon } from "../ui/icon";

export function ActivityDock(props: { activity: ActivitySnapshot | null; onDismiss?: () => void }) {
  const [expanded, setExpanded] = createSignal(false);

  const items = () => props.activity?.items ?? [];
  const doneCount = createMemo(() => items().filter((item) => item.status === "completed").length);
  const percent = createMemo(() => computeActivityPercent(items(), props.activity?.percent));
  const allDone = createMemo(() => items().length > 0 && doneCount() === items().length);
  const isComplete = createMemo(() => allDone() || percent() >= 100);

  const heading = () => {
    const raw = props.activity?.title?.trim();
    if (
      raw &&
      !(props.activity?.activityType === "EXECUTION" && raw.toLowerCase() === "execution")
    ) {
      return raw;
    }
    return props.activity?.activityType === "EXECUTION"
      ? t("a2ui.activityExecution")
      : t("a2ui.activityPlan");
  };

  return (
    <Show when={props.activity && items().length > 0}>
      <div class="mx-auto w-full max-w-[var(--prx-chat-width,780px)] px-5 pb-1.5 sm:px-8">
        <section
          aria-label={heading()}
          class="overflow-hidden rounded-xl border border-line bg-card/95 shadow-[var(--prx-shadow-sm)]"
        >
          <div class="flex min-w-0 items-center gap-2 px-3 py-2">
            <button
              type="button"
              aria-expanded={expanded() ? "true" : "false"}
              onClick={() => setExpanded(!expanded())}
              class="flex min-w-0 flex-1 items-center gap-2 text-start text-[0.78rem] text-primary transition-colors hover:text-accent"
            >
              <Icon
                icon={ListTodo}
                size={14}
                class={cx("shrink-0", isComplete() ? "text-success" : "text-accent")}
              />
              <span class="min-w-0 truncate font-medium">{heading()}</span>
              <span class="prx-tabular shrink-0 font-mono text-[0.72rem] text-secondary">
                {t("a2ui.activitySummary", {
                  done: doneCount(),
                  total: items().length,
                  percent: percent(),
                })}
              </span>
              <span class="ms-1 hidden h-1.5 w-20 shrink-0 overflow-hidden rounded-full bg-subtle sm:inline-block">
                <span
                  class={cx(
                    "block h-full rounded-full transition-all duration-300",
                    isComplete() ? "bg-success" : "bg-accent",
                  )}
                  style={{ width: `${percent()}%` }}
                />
              </span>
              <span
                class="prx-chevron ms-auto inline-flex shrink-0 text-secondary/70"
                data-open={expanded() ? "true" : "false"}
              >
                <Icon icon={ChevronDown} size={13} />
              </span>
            </button>

            <Show when={isComplete() && props.onDismiss}>
              <button
                type="button"
                title={t("a2ui.activityDismiss")}
                aria-label={t("a2ui.activityDismiss")}
                onClick={() => props.onDismiss?.()}
                class="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-secondary transition-colors hover:bg-subtle hover:text-primary"
              >
                <Icon icon={X} size={12} />
              </button>
            </Show>
          </div>

          <Show when={expanded()}>
            <ul class="grid max-h-48 gap-1 overflow-y-auto border-t border-line/65 bg-subtle/35 px-3 py-2">
              <For each={items()}>
                {(item) => (
                  <li class="flex items-start gap-2 rounded-lg px-1.5 py-1 text-[0.78rem]">
                    <span class="mt-0.5 shrink-0">
                      <Show when={item.status === "completed"}>
                        <Icon icon={Check} size={13} class="text-success" />
                      </Show>
                      <Show when={item.status === "in_progress"}>
                        <span class="mt-1 block h-2 w-2 animate-pulse rounded-full bg-accent" />
                      </Show>
                      <Show when={item.status === "failed"}>
                        <Icon icon={X} size={13} class="text-danger" />
                      </Show>
                      <Show when={item.status === "pending"}>
                        <Icon icon={Circle} size={12} class="text-secondary/50" />
                      </Show>
                    </span>
                    <div class="min-w-0 flex-1">
                      <p
                        class={cx(
                          "leading-snug",
                          item.status === "completed"
                            ? "text-primary/85"
                            : item.status === "failed"
                              ? "text-danger"
                              : "text-primary",
                        )}
                      >
                        {item.label}
                      </p>
                      <Show when={item.detail}>
                        {(detail) => (
                          <p class="mt-0.5 truncate text-[0.72rem] text-secondary">{detail()}</p>
                        )}
                      </Show>
                    </div>
                  </li>
                )}
              </For>
            </ul>
          </Show>
        </section>
      </div>
    </Show>
  );
}

export function A2UiProgressView(props: { surface: A2UiProgressSurface }) {
  const pct = createMemo(() =>
    computeActivityPercent(props.surface.data.items, props.surface.data.percent),
  );
  const doneCount = createMemo(
    () => props.surface.data.items.filter((i) => i.status === "completed").length,
  );

  return (
    <div class="grid gap-3">
      <div class="grid gap-1.5">
        <div class="flex items-center justify-between gap-2 text-[0.78rem]">
          <span class="text-secondary">
            <Show when={props.surface.data.status} fallback={t("a2ui.activityPlan")}>
              {(st) => st()}
            </Show>
          </span>
          <span class="prx-tabular font-mono font-semibold text-primary">
            <Show when={props.surface.data.items.length > 0} fallback={`${pct()}%`}>
              {t("a2ui.activitySummary", {
                done: doneCount(),
                total: props.surface.data.items.length,
                percent: pct(),
              })}
            </Show>
          </span>
        </div>
        <div class="h-1.5 w-full overflow-hidden rounded-full bg-subtle">
          <div
            class={cx(
              "h-full rounded-full transition-all duration-300",
              pct() >= 100 ? "bg-success" : "bg-accent",
            )}
            style={{ width: `${pct()}%` }}
          />
        </div>
      </div>

      <Show when={props.surface.data.items.length > 0}>
        <ul class="grid gap-1.5">
          <For each={props.surface.data.items}>
            {(item) => (
              <li class="flex items-start gap-2.5 rounded-lg bg-bg/55 px-2.5 py-1.5 text-[0.8125rem]">
                <span class="mt-0.5 shrink-0">
                  <Show when={item.status === "completed"}>
                    <span class="inline-flex h-4 w-4 items-center justify-center rounded-full bg-success/14 text-success">
                      <Icon icon={Check} size={11} />
                    </span>
                  </Show>
                  <Show when={item.status === "in_progress"}>
                    <span class="mt-1 block h-2.5 w-2.5 animate-pulse rounded-full bg-accent" />
                  </Show>
                  <Show when={item.status === "failed"}>
                    <span class="inline-flex h-4 w-4 items-center justify-center rounded-full bg-danger/14 text-danger">
                      <Icon icon={X} size={11} />
                    </span>
                  </Show>
                  <Show when={item.status === "pending"}>
                    <Icon icon={Circle} size={13} class="text-secondary/50" />
                  </Show>
                </span>
                <div class="min-w-0 flex-1">
                  <p
                    class={cx(
                      "leading-snug",
                      item.status === "completed"
                        ? "text-primary/90"
                        : item.status === "failed"
                          ? "text-danger"
                          : "text-primary",
                    )}
                  >
                    {item.label}
                  </p>
                  <Show when={item.detail}>
                    {(detail) => <p class="mt-0.5 text-[0.74rem] text-secondary">{detail()}</p>}
                  </Show>
                </div>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </div>
  );
}

export function CustomEventCard(props: { event: CustomEventEntry }) {
  const [open, setOpen] = createSignal(false);
  const formatted = () => {
    try {
      return typeof props.event.value === "string"
        ? props.event.value
        : JSON.stringify(props.event.value, null, 2);
    } catch {
      return String(props.event.value);
    }
  };

  return (
    <div class="my-1 rounded-xl border border-line bg-subtle/45">
      <button
        type="button"
        aria-expanded={open() ? "true" : "false"}
        onClick={() => setOpen(!open())}
        class="flex w-full items-center gap-2 px-3 py-2 text-start text-[0.78rem] text-secondary transition-colors hover:text-primary"
      >
        <Icon icon={Sparkles} size={13} class="shrink-0 text-accent" />
        <span class="font-medium text-primary">{t("a2ui.customEvent")}</span>
        <span class="truncate font-mono text-[0.74rem] text-secondary">
          <bdi>{props.event.name}</bdi>
        </span>
        <span
          class="prx-chevron ms-auto inline-flex text-secondary/70"
          data-open={open() ? "true" : "false"}
        >
          <Icon icon={ChevronDown} size={13} />
        </span>
      </button>
      <Show when={open()}>
        <pre class="max-h-56 overflow-auto border-t border-line/60 bg-card/85 px-3 py-2 font-mono text-[0.75rem] leading-relaxed whitespace-pre-wrap break-words text-secondary">
          <code>{formatted()}</code>
        </pre>
      </Show>
    </div>
  );
}
