import {
  Activity,
  BarChart3,
  Check,
  ChevronRight,
  ClipboardList,
  LayoutGrid,
  ListChecks,
  Minus,
  Sparkles,
  Table2,
  TrendingDown,
  TrendingUp,
} from "lucide";
import { createSignal, For, Show } from "solid-js";
import { type MessageKey, t } from "../../i18n";
import {
  type A2UiCardSurface,
  type A2UiChartSurface,
  type A2UiChoiceOption,
  type A2UiChoicesSurface,
  type A2UiFormField,
  type A2UiFormSurface,
  type A2UiMetricsSurface,
  type A2UiProgressSurface,
  type A2UiSurface,
  type A2UiSurfaceKind,
  type A2UiTableSurface,
  formatChoiceSubmissionMessage,
  formatFormSubmissionMessage,
} from "../../lib/a2ui";
import { cx } from "../../lib/cx";
import { Icon } from "../ui/icon";
import { A2UiChartView } from "./A2UiCharts";
import { A2UiTableView } from "./A2UiTable";
import { A2UiProgressView } from "./ActivityDock";
import { type Artifact, MarkdownAst } from "./MarkdownAst";

function kindMeta(kind: A2UiSurfaceKind): { label: MessageKey; icon: typeof Sparkles } {
  switch (kind) {
    case "form":
      return { label: "a2ui.badgeForm", icon: ClipboardList };
    case "choices":
      return { label: "a2ui.badgeChoices", icon: ListChecks };
    case "confirm":
      return { label: "a2ui.badgeConfirm", icon: ListChecks };
    case "table":
      return { label: "a2ui.badgeTable", icon: Table2 };
    case "chart":
      return { label: "a2ui.badgeChart", icon: BarChart3 };
    case "metrics":
      return { label: "a2ui.badgeMetrics", icon: LayoutGrid };
    case "progress":
      return { label: "a2ui.badgeProgress", icon: Activity };
    case "card":
      return { label: "a2ui.badgeSurface", icon: Sparkles };
  }
}

function initialFormValues(fields: A2UiFormField[]): Record<string, string | number | boolean> {
  const map: Record<string, string | number | boolean> = {};
  for (const field of fields) {
    if (field.defaultValue !== undefined) {
      map[field.name] = field.defaultValue;
    } else if (field.type === "checkbox" || field.type === "toggle") {
      map[field.name] = false;
    } else if (field.type === "select" && field.options && field.options.length > 0) {
      map[field.name] = field.options[0]?.value ?? "";
    } else {
      map[field.name] = "";
    }
  }
  return map;
}

function A2UiFormRenderer(props: {
  surface: A2UiFormSurface;
  busy?: boolean;
  submittedSummary?: string;
  onRespond: (message: string, summary: string) => void;
}) {
  const [values, setValues] = createSignal<Record<string, string | number | boolean>>(
    initialFormValues(props.surface.data.fields),
  );
  const [validationError, setValidationError] = createSignal("");
  const isLocked = () => Boolean(props.submittedSummary);

  const setFieldValue = (name: string, next: string | number | boolean) => {
    setValidationError("");
    setValues((prev) => ({ ...prev, [name]: next }));
  };

  const handleSubmit = (event: SubmitEvent) => {
    event.preventDefault();
    if (props.busy || isLocked()) return;
    const current = values();
    const missing: string[] = [];
    for (const field of props.surface.data.fields) {
      if (!field.required) continue;
      const val = current[field.name];
      if (field.type === "checkbox" || field.type === "toggle") {
        if (val !== true) missing.push(field.label);
      } else if (val === undefined || val === null || String(val).trim() === "") {
        missing.push(field.label);
      }
    }
    if (missing.length > 0) {
      setValidationError(t("a2ui.formRequired", { fields: missing.join(", ") }));
      return;
    }
    const summaryParts = props.surface.data.fields
      .slice(0, 3)
      .map((f) => `${f.label}: ${String(current[f.name] ?? "")}`);
    const summary = summaryParts.join(" · ");
    props.onRespond(formatFormSubmissionMessage(props.surface, current), summary);
  };

  return (
    <form onSubmit={handleSubmit} class="grid gap-3.5">
      <div class="grid gap-3">
        <For each={props.surface.data.fields}>
          {(field) => {
            const val = () => values()[field.name];
            const disabled = () => Boolean(props.busy || isLocked());
            const inputId = `a2ui-${props.surface.surface_id}-${field.name}`;
            return (
              <div class="grid gap-1.5">
                <Show
                  when={
                    field.type !== "checkbox" && field.type !== "toggle" && field.type !== "radio"
                  }
                >
                  <label
                    for={inputId}
                    class="flex items-center gap-1 text-[0.8125rem] font-medium text-primary"
                  >
                    <span>{field.label}</span>
                    <Show when={field.required}>
                      <span class="text-danger" title={t("a2ui.required")} aria-hidden="true">
                        *
                      </span>
                    </Show>
                  </label>
                </Show>

                <Show when={field.type === "radio"}>
                  <span class="flex items-center gap-1 text-[0.8125rem] font-medium text-primary">
                    <span>{field.label}</span>
                    <Show when={field.required}>
                      <span class="text-danger" title={t("a2ui.required")} aria-hidden="true">
                        *
                      </span>
                    </Show>
                  </span>
                </Show>

                <Show
                  when={field.type === "text" || field.type === "date" || field.type === "number"}
                >
                  <input
                    id={inputId}
                    type={field.type}
                    value={String(val() ?? "")}
                    placeholder={field.placeholder}
                    min={field.min}
                    max={field.max}
                    step={field.step}
                    disabled={disabled()}
                    aria-required={field.required ? "true" : undefined}
                    onInput={(e) => {
                      if (field.type === "number") {
                        const raw = e.currentTarget.value;
                        setFieldValue(field.name, raw === "" ? "" : Number(raw));
                      } else {
                        setFieldValue(field.name, e.currentTarget.value);
                      }
                    }}
                    class="prx-input w-full"
                  />
                </Show>

                <Show when={field.type === "textarea"}>
                  <textarea
                    id={inputId}
                    rows={3}
                    value={String(val() ?? "")}
                    placeholder={field.placeholder}
                    disabled={disabled()}
                    aria-required={field.required ? "true" : undefined}
                    onInput={(e) => setFieldValue(field.name, e.currentTarget.value)}
                    class="prx-input w-full resize-y"
                  />
                </Show>

                <Show when={field.type === "select"}>
                  <select
                    id={inputId}
                    value={String(val() ?? "")}
                    disabled={disabled()}
                    aria-required={field.required ? "true" : undefined}
                    onChange={(e) => setFieldValue(field.name, e.currentTarget.value)}
                    class="prx-input w-full cursor-pointer pe-8"
                  >
                    <For each={field.options ?? []}>
                      {(opt) => <option value={opt.value}>{opt.label}</option>}
                    </For>
                  </select>
                </Show>

                <Show when={field.type === "radio"}>
                  <div class="flex flex-wrap gap-2">
                    <For each={field.options ?? []}>
                      {(opt) => {
                        const checked = () => String(val() ?? "") === opt.value;
                        return (
                          <label
                            class={cx(
                              "inline-flex cursor-pointer items-center gap-2 rounded-lg border px-3 py-1.5 text-[0.8125rem] transition-colors",
                              checked()
                                ? "border-accent bg-selected text-primary"
                                : "border-line bg-bg/60 text-secondary hover:border-input-border hover:text-primary",
                              disabled() && "cursor-not-allowed opacity-60",
                            )}
                          >
                            <input
                              type="radio"
                              name={`${props.surface.surface_id}:${field.name}`}
                              value={opt.value}
                              checked={checked()}
                              disabled={disabled()}
                              onChange={() => setFieldValue(field.name, opt.value)}
                              class="accent-accent"
                            />
                            <span>{opt.label}</span>
                          </label>
                        );
                      }}
                    </For>
                  </div>
                </Show>

                <Show when={field.type === "checkbox" || field.type === "toggle"}>
                  <label
                    class={cx(
                      "inline-flex cursor-pointer items-center gap-2.5 rounded-lg border border-line bg-bg/50 px-3 py-2 text-[0.84rem] text-primary",
                      disabled() && "cursor-not-allowed opacity-65",
                    )}
                  >
                    <input
                      type="checkbox"
                      checked={val() === true}
                      disabled={disabled()}
                      onChange={(e) => setFieldValue(field.name, e.currentTarget.checked)}
                      class="h-4 w-4 rounded accent-accent"
                    />
                    <span class="flex-1">{field.label}</span>
                    <Show when={field.required}>
                      <span class="text-danger" title={t("a2ui.required")} aria-hidden="true">
                        *
                      </span>
                    </Show>
                  </label>
                </Show>

                <Show when={field.help}>
                  {(help) => <p class="text-[0.75rem] text-secondary">{help()}</p>}
                </Show>
              </div>
            );
          }}
        </For>
      </div>

      <Show when={validationError()}>
        {(err) => (
          <p role="alert" class="rounded-lg bg-danger/10 px-3 py-2 text-[0.78rem] text-danger">
            {err()}
          </p>
        )}
      </Show>

      <div class="flex flex-wrap items-center justify-between gap-2 border-t border-line/60 pt-3">
        <Show
          when={!isLocked()}
          fallback={
            <div class="inline-flex min-w-0 items-center gap-2 text-[0.8rem] font-medium text-success">
              <Icon icon={Check} size={14} class="shrink-0" />
              <span>{t("a2ui.submitted")}</span>
              <Show when={props.submittedSummary}>
                {(sum) => <span class="truncate font-normal text-secondary">· {sum()}</span>}
              </Show>
            </div>
          }
        >
          <button
            type="submit"
            disabled={props.busy}
            class="prx-button prx-button-primary min-h-8.5 px-4 text-[0.8125rem]"
          >
            <span>{props.surface.data.submit_label ?? t("a2ui.submit")}</span>
          </button>
        </Show>
      </div>
    </form>
  );
}

function A2UiChoicesRenderer(props: {
  surface: A2UiChoicesSurface;
  busy?: boolean;
  submittedSummary?: string;
  onRespond: (message: string, summary: string) => void;
}) {
  const [selectedIds, setSelectedIds] = createSignal<string[]>([]);
  const isMulti = () => props.surface.data.multi === true;
  const isLocked = () => Boolean(props.submittedSummary);

  const toggleId = (id: string) => {
    if (props.busy || isLocked()) return;
    setSelectedIds((prev) =>
      prev.includes(id) ? prev.filter((item) => item !== id) : [...prev, id],
    );
  };

  const chooseSingle = (opt: A2UiChoiceOption) => {
    if (props.busy || isLocked() || opt.disabled) return;
    setSelectedIds([opt.id]);
    props.onRespond(formatChoiceSubmissionMessage(props.surface, [opt]), opt.label);
  };

  const submitMulti = () => {
    if (props.busy || isLocked()) return;
    const picked = props.surface.data.options.filter((opt) => selectedIds().includes(opt.id));
    if (picked.length === 0) return;
    props.onRespond(
      formatChoiceSubmissionMessage(props.surface, picked),
      picked.map((opt) => opt.label).join(", "),
    );
  };

  const variantClasses = (opt: A2UiChoiceOption, selected: boolean) => {
    if (selected) return "border-accent bg-selected text-primary shadow-[var(--prx-shadow-sm)]";
    if (opt.variant === "danger") {
      return "border-danger/30 bg-danger/6 text-danger hover:border-danger/55 hover:bg-danger/12";
    }
    if (opt.variant === "primary") {
      return "border-accent/40 bg-accent/8 text-primary hover:border-accent hover:bg-accent/14";
    }
    return "border-line bg-bg/65 text-primary hover:border-input-border hover:bg-subtle/75";
  };

  return (
    <div class="grid gap-3">
      <div
        class={cx(
          "grid gap-2",
          props.surface.data.options.length <= 3 &&
            !props.surface.data.options.some((o) => o.description)
            ? "sm:grid-cols-2"
            : "grid-cols-1",
        )}
      >
        <For each={props.surface.data.options}>
          {(opt) => {
            const isSelected = () => selectedIds().includes(opt.id);
            return (
              <button
                type="button"
                disabled={Boolean(props.busy || isLocked() || opt.disabled)}
                onClick={() => (isMulti() ? toggleId(opt.id) : chooseSingle(opt))}
                class={cx(
                  "group/opt flex min-w-0 items-center gap-2.5 rounded-xl border px-3.5 py-2.5 text-start transition-all",
                  variantClasses(opt, isSelected()),
                  isLocked() && !isSelected() && "opacity-60",
                )}
              >
                <span
                  class={cx(
                    "inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full border text-[0.7rem] transition-colors",
                    isSelected()
                      ? "border-accent bg-accent text-accent-ink"
                      : "border-input-border bg-card text-transparent group-hover/opt:border-accent/60",
                  )}
                >
                  <Icon icon={Check} size={11} />
                </span>
                <span class="grid min-w-0 flex-1 gap-0.5">
                  <span class="text-[0.85rem] font-medium">{opt.label}</span>
                  <Show when={opt.description}>
                    {(desc) => <span class="text-[0.77rem] text-secondary">{desc()}</span>}
                  </Show>
                </span>
                <Show when={!isMulti() && !isLocked()}>
                  <Icon
                    icon={ChevronRight}
                    size={14}
                    class="shrink-0 text-secondary/50 transition-transform group-hover/opt:translate-x-0.5 group-hover/opt:text-accent"
                  />
                </Show>
              </button>
            );
          }}
        </For>
      </div>

      <Show when={isMulti() && !isLocked()}>
        <div class="flex flex-wrap items-center justify-between gap-2 border-t border-line/60 pt-2.5">
          <span class="prx-tabular text-[0.76rem] text-secondary">
            {t("a2ui.selectedCount", { count: selectedIds().length })}
          </span>
          <button
            type="button"
            disabled={props.busy || selectedIds().length === 0}
            onClick={submitMulti}
            class="prx-button prx-button-primary min-h-8 px-3.5 text-[0.8rem]"
          >
            <span>{props.surface.data.submit_label ?? t("a2ui.submitSelection")}</span>
          </button>
        </div>
      </Show>

      <Show when={isLocked()}>
        <div class="inline-flex items-center gap-1.5 text-[0.79rem] font-medium text-success">
          <Icon icon={Check} size={14} />
          <span>{t("a2ui.submitted")}</span>
          <Show when={props.submittedSummary}>
            {(sum) => <span class="truncate font-normal text-secondary">· {sum()}</span>}
          </Show>
        </div>
      </Show>
    </div>
  );
}

function A2UiMetricsRenderer(props: { surface: A2UiMetricsSurface }) {
  const toneBorder = (tone?: string) => {
    if (tone === "success") return "border-s-2 border-s-success";
    if (tone === "warning") return "border-s-2 border-s-warning";
    if (tone === "danger") return "border-s-2 border-s-danger";
    if (tone === "accent") return "border-s-2 border-s-accent";
    return "";
  };

  const deltaClass = (trend?: string, tone?: string) => {
    if (tone === "danger" || trend === "down") return "prx-badge prx-badge-danger";
    if (tone === "success" || trend === "up") return "prx-badge prx-badge-success";
    if (tone === "warning") return "prx-badge prx-badge-warning";
    return "prx-badge";
  };

  return (
    <div class="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
      <For each={props.surface.data.items}>
        {(item) => (
          <div
            class={cx(
              "grid gap-1 rounded-xl border border-line/80 bg-subtle/60 px-3.5 py-2.5",
              toneBorder(item.tone),
            )}
          >
            <span class="truncate text-[0.74rem] font-medium text-secondary">{item.label}</span>
            <div class="flex flex-wrap items-baseline gap-2">
              <span class="prx-tabular text-[1.25rem] font-semibold tracking-tight text-primary">
                {item.value}
              </span>
              <Show when={item.delta}>
                {(delta) => (
                  <span class={cx("prx-tabular text-[0.7rem]", deltaClass(item.trend, item.tone))}>
                    <Show when={item.trend === "up"}>
                      <Icon icon={TrendingUp} size={11} />
                    </Show>
                    <Show when={item.trend === "down"}>
                      <Icon icon={TrendingDown} size={11} />
                    </Show>
                    <Show when={item.trend === "flat"}>
                      <Icon icon={Minus} size={11} />
                    </Show>
                    <span>{delta()}</span>
                  </span>
                )}
              </Show>
            </div>
            <Show when={item.hint}>
              {(hint) => <span class="text-[0.72rem] text-secondary/85">{hint()}</span>}
            </Show>
          </div>
        )}
      </For>
    </div>
  );
}

function A2UiCardRenderer(props: {
  surface: A2UiCardSurface;
  busy?: boolean;
  onRespond: (message: string, summary: string) => void;
  onArtifact: (artifact: Artifact) => void;
}) {
  return (
    <div class="grid gap-3">
      <Show when={props.surface.data.body}>
        {(body) => (
          <div class="text-[0.875rem] leading-relaxed text-primary/95">
            <MarkdownAst text={body()} onArtifact={props.onArtifact} />
          </div>
        )}
      </Show>

      <Show when={(props.surface.data.fields?.length ?? 0) > 0}>
        <dl class="grid gap-2 rounded-xl border border-line/70 bg-subtle/50 p-3 sm:grid-cols-2">
          <For each={props.surface.data.fields ?? []}>
            {(field) => (
              <div class="min-w-0">
                <dt class="text-[0.72rem] font-medium text-secondary">{field.label}</dt>
                <dd class="truncate text-[0.82rem] font-medium text-primary">{field.value}</dd>
              </div>
            )}
          </For>
        </dl>
      </Show>

      <Show when={(props.surface.data.actions?.length ?? 0) > 0}>
        <div class="flex flex-wrap items-center gap-2 border-t border-line/60 pt-2.5">
          <For each={props.surface.data.actions ?? []}>
            {(action) => (
              <button
                type="button"
                disabled={props.busy}
                onClick={() => props.onRespond(action.prompt || action.label, action.label)}
                class={cx(
                  "prx-button min-h-8 px-3 text-[0.8rem]",
                  action.variant === "primary"
                    ? "prx-button-primary"
                    : action.variant === "danger"
                      ? "prx-button-danger"
                      : "prx-button-secondary",
                )}
              >
                {action.label}
              </button>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}

export function A2UiSurfaceCard(props: {
  surface: A2UiSurface;
  busy?: boolean;
  submittedSummary?: string;
  onRespond: (message: string, summary: string) => void;
  onArtifact: (artifact: Artifact) => void;
}) {
  const meta = () => kindMeta(props.surface.kind);
  const badgeText = () =>
    props.surface.kind === "card" && props.surface.data.badge
      ? props.surface.data.badge
      : t(meta().label);

  const badgeToneClass = () => {
    if (props.surface.kind !== "card") return "prx-badge";
    const tone = props.surface.data.tone;
    if (tone === "success") return "prx-badge prx-badge-success";
    if (tone === "warning") return "prx-badge prx-badge-warning";
    if (tone === "danger") return "prx-badge prx-badge-danger";
    return "prx-badge";
  };

  return (
    <section
      aria-label={props.surface.title ?? badgeText()}
      class="my-2 grid min-w-0 gap-3 rounded-2xl border border-line bg-card p-4 shadow-[var(--prx-shadow-sm)]"
    >
      <header class="flex flex-wrap items-start justify-between gap-2">
        <div class="grid min-w-0 flex-1 gap-0.5">
          <Show when={props.surface.title}>
            {(title) => (
              <h4 class="text-[0.95rem] font-semibold tracking-tight text-primary">{title()}</h4>
            )}
          </Show>
          <Show when={props.surface.description}>
            {(desc) => <p class="text-[0.8125rem] text-secondary">{desc()}</p>}
          </Show>
        </div>
        <span class={cx("shrink-0", badgeToneClass())}>
          <Icon icon={meta().icon} size={12} class="text-accent" />
          <span>{badgeText()}</span>
        </span>
      </header>

      <Show when={props.surface.kind === "form"}>
        <A2UiFormRenderer
          surface={props.surface as A2UiFormSurface}
          busy={props.busy}
          submittedSummary={props.submittedSummary}
          onRespond={props.onRespond}
        />
      </Show>

      <Show when={props.surface.kind === "choices" || props.surface.kind === "confirm"}>
        <A2UiChoicesRenderer
          surface={props.surface as A2UiChoicesSurface}
          busy={props.busy}
          submittedSummary={props.submittedSummary}
          onRespond={props.onRespond}
        />
      </Show>

      <Show when={props.surface.kind === "table"}>
        <A2UiTableView surface={props.surface as A2UiTableSurface} />
      </Show>

      <Show when={props.surface.kind === "chart"}>
        <A2UiChartView surface={props.surface as A2UiChartSurface} />
      </Show>

      <Show when={props.surface.kind === "metrics"}>
        <A2UiMetricsRenderer surface={props.surface as A2UiMetricsSurface} />
      </Show>

      <Show when={props.surface.kind === "progress"}>
        <A2UiProgressView surface={props.surface as A2UiProgressSurface} />
      </Show>

      <Show when={props.surface.kind === "card"}>
        <A2UiCardRenderer
          surface={props.surface as A2UiCardSurface}
          busy={props.busy}
          onRespond={props.onRespond}
          onArtifact={props.onArtifact}
        />
      </Show>
    </section>
  );
}
