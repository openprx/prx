import { Check, Plus, Sparkles, X } from "lucide";
import { createMemo, createSignal, For, Show } from "solid-js";
import { locale, t } from "../../i18n";
import { pickText } from "../../lib/configMetadata";
import {
  type FieldDescriptor,
  fieldDescription,
  fieldLabel,
  type ResolvedOption,
} from "../../lib/configSchema";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";
import { Input } from "../ui/input";

export function FieldHeader(props: {
  label: string;
  path: string;
  simple?: boolean;
  isDirty: boolean;
  restartRequired?: boolean;
  highRisk?: boolean;
}) {
  return (
    <div class="flex flex-wrap items-center gap-1.5">
      <span class="text-[0.9rem] font-semibold text-primary">{props.label}</span>
      <Show when={props.isDirty}>
        <span class="inline-block h-2 w-2 rounded-full bg-warning" title={t("config.unsavedDot")} />
      </Show>
      <Show when={!props.simple}>
        <code class="rounded bg-subtle px-1.5 py-0.5 text-[0.69rem] text-secondary">
          {props.path}
        </code>
      </Show>
      <Show when={props.restartRequired}>
        <Badge tone="warning">{t("config.effectRestart")}</Badge>
      </Show>
      <Show when={!props.restartRequired && props.simple}>
        <span class="inline-flex items-center gap-1 rounded-full bg-subtle px-2 py-0.5 text-[0.68rem] font-medium text-secondary">
          <Icon icon={Sparkles} size={10} />
          <span>{t("config.effectInstant")}</span>
        </span>
      </Show>
      <Show when={props.highRisk && !props.simple}>
        <Badge tone="danger">{t("config.highRiskBadge")}</Badge>
      </Show>
    </div>
  );
}

type SelectFieldSharedProps = {
  descriptor: FieldDescriptor;
  value: unknown;
  options: ResolvedOption[];
  wrapperClass: string;
  inputId: string;
  isDirty: boolean;
  simple?: boolean;
  disabled?: boolean;
  onChange: (path: string, nextValue: unknown) => void;
};

export function ConfigSingleSelectField(props: SelectFieldSharedProps) {
  const lang = () => locale();
  const label = () => fieldLabel(props.descriptor, lang());
  const description = () => fieldDescription(props.descriptor, lang());
  const meta = () => props.descriptor.meta;
  const placeholderText = (fallback: string) => {
    const ph = meta()?.placeholder;
    return ph ? pickText(ph, lang()) : fallback;
  };
  const optLabel = (opt: ResolvedOption) =>
    lang() === "zh-CN" || lang() === "zh-TW" ? opt.labelZh : opt.labelEn;
  const optDesc = (opt: ResolvedOption) =>
    lang() === "zh-CN" || lang() === "zh-TW" ? opt.descriptionZh : opt.descriptionEn;

  const currentStr = () =>
    typeof props.value === "string"
      ? props.value
      : props.value === null || props.value === undefined
        ? typeof props.descriptor.defaultValue === "string" && !props.descriptor.nullable
          ? props.descriptor.defaultValue
          : ""
        : String(props.value);

  const opts = () => props.options;
  const isCurrentInOptions = createMemo(() => opts().some((o) => o.value === currentStr()));
  const [customMode, setCustomMode] = createSignal(false);
  const showingCustomInput = () =>
    Boolean(props.descriptor.allowCustom) &&
    (customMode() || (currentStr() !== "" && !isCurrentInOptions()));

  const useRadioCards = () =>
    opts().length > 0 &&
    opts().length <= 4 &&
    !props.descriptor.dynamicSource &&
    !showingCustomInput();

  const selectedOption = createMemo(() => opts().find((o) => o.value === currentStr()));

  return (
    <div
      data-field-path={props.descriptor.path}
      class={`${props.wrapperClass} flex flex-col gap-3 px-4 py-3.5`}
    >
      <div>
        <FieldHeader
          label={label()}
          path={props.descriptor.path}
          simple={props.simple}
          isDirty={props.isDirty}
          restartRequired={meta()?.restartRequired}
          highRisk={meta()?.highRisk}
        />
        <Show when={description()}>
          <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
        </Show>
      </div>

      <Show
        when={useRadioCards()}
        fallback={
          <div class="flex flex-col gap-2.5">
            <select
              id={props.inputId}
              disabled={props.disabled}
              class="prx-input w-full"
              value={showingCustomInput() ? "__custom__" : currentStr()}
              onChange={(e) => {
                const next = e.currentTarget.value;
                if (next === "__custom__") {
                  setCustomMode(true);
                  return;
                }
                setCustomMode(false);
                props.onChange(
                  props.descriptor.path,
                  next === "" && props.descriptor.nullable ? null : next,
                );
              }}
            >
              <Show when={props.descriptor.nullable || currentStr() === ""}>
                <option value="">{t("config.selectDefaultOption")}</option>
              </Show>
              <For each={opts()}>
                {(opt) => (
                  <option value={opt.value}>
                    {optLabel(opt)} ({opt.value})
                    {opt.recommended ? ` · ${t("config.recommended")}` : ""}
                  </option>
                )}
              </For>
              <Show when={props.descriptor.allowCustom}>
                <option value="__custom__">{t("config.customOption")}</option>
              </Show>
            </select>

            <Show when={showingCustomInput()}>
              <Input
                class="w-full font-mono text-[0.84rem]"
                disabled={props.disabled}
                value={currentStr()}
                placeholder={placeholderText(t("config.customValuePlaceholder"))}
                onInput={(e) => {
                  const val = e.currentTarget.value;
                  props.onChange(
                    props.descriptor.path,
                    val === "" && props.descriptor.nullable ? null : val,
                  );
                }}
              />
            </Show>

            <Show when={selectedOption()}>
              {(opt) => (
                <Show when={optDesc(opt())}>
                  <div class="flex items-start gap-2 rounded-lg border border-line/80 bg-subtle/50 px-3 py-2 text-[0.8rem] text-secondary">
                    <span class="mt-0.5 shrink-0 font-mono text-[0.72rem] font-medium text-accent">
                      {opt().value}
                    </span>
                    <span class="leading-relaxed">{optDesc(opt())}</span>
                  </div>
                </Show>
              )}
            </Show>

            <Show when={opts().length > 1 && opts().some((o) => optDesc(o))}>
              <details class="text-[0.78rem] text-secondary">
                <summary class="cursor-pointer font-medium text-secondary hover:text-primary">
                  {t("config.viewAllOptions", { count: opts().length })}
                </summary>
                <ul class="mt-2 flex flex-col gap-1.5 rounded-lg border border-line/70 bg-subtle/35 p-2.5">
                  <For each={opts()}>
                    {(opt) => (
                      <li class="flex flex-wrap items-baseline gap-1.5">
                        <span class="font-medium text-primary">{optLabel(opt)}</span>
                        <code class="rounded bg-card px-1.5 py-0.5 text-[0.7rem] text-secondary">
                          {opt.value}
                        </code>
                        <Show when={opt.recommended}>
                          <Badge tone="success">{t("config.recommended")}</Badge>
                        </Show>
                        <Show when={optDesc(opt)}>
                          <span class="text-secondary">— {optDesc(opt)}</span>
                        </Show>
                      </li>
                    )}
                  </For>
                </ul>
              </details>
            </Show>
          </div>
        }
      >
        <div class="flex flex-col gap-2">
          <fieldset aria-label={label()} class="m-0 grid gap-2 border-0 p-0 sm:grid-cols-2">
            <For each={opts()}>
              {(opt) => {
                const active = () => currentStr() === opt.value;
                return (
                  <button
                    type="button"
                    aria-pressed={active() ? "true" : "false"}
                    disabled={props.disabled}
                    onClick={() => props.onChange(props.descriptor.path, opt.value)}
                    class={`flex flex-col gap-1 rounded-xl border p-3 text-start transition-all ${
                      active()
                        ? "border-accent bg-selected/65 shadow-xs"
                        : "border-line bg-subtle/30 hover:border-input-border hover:bg-subtle/60"
                    }`}
                  >
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex min-w-0 flex-wrap items-center gap-1.5">
                        <span
                          class={`inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full border ${
                            active()
                              ? "border-accent bg-accent text-card"
                              : "border-input-border bg-card"
                          }`}
                        >
                          <Show when={active()}>
                            <Icon icon={Check} size={10} />
                          </Show>
                        </span>
                        <span class="text-[0.85rem] font-semibold text-primary">
                          {optLabel(opt)}
                        </span>
                        <Show when={opt.recommended}>
                          <Badge tone="success">{t("config.recommended")}</Badge>
                        </Show>
                      </div>
                      <code class="shrink-0 rounded bg-card/80 px-1.5 py-0.5 text-[0.68rem] text-secondary">
                        {opt.value}
                      </code>
                    </div>
                    <Show when={optDesc(opt)}>
                      <p class="ps-5.5 text-[0.78rem] leading-relaxed text-secondary">
                        {optDesc(opt)}
                      </p>
                    </Show>
                  </button>
                );
              }}
            </For>
          </fieldset>
          <Show when={props.descriptor.allowCustom}>
            <div class="flex items-center justify-end">
              <button
                type="button"
                disabled={props.disabled}
                onClick={() => setCustomMode(true)}
                class="text-[0.76rem] font-medium text-accent hover:underline"
              >
                {t("config.enterCustomValue")}
              </button>
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
}

export function ConfigMultiSelectField(props: SelectFieldSharedProps) {
  const lang = () => locale();
  const label = () => fieldLabel(props.descriptor, lang());
  const description = () => fieldDescription(props.descriptor, lang());
  const meta = () => props.descriptor.meta;
  const placeholderText = (fallback: string) => {
    const ph = meta()?.placeholder;
    return ph ? pickText(ph, lang()) : fallback;
  };
  const optLabel = (opt: ResolvedOption) =>
    lang() === "zh-CN" || lang() === "zh-TW" ? opt.labelZh : opt.labelEn;
  const optDesc = (opt: ResolvedOption) =>
    lang() === "zh-CN" || lang() === "zh-TW" ? opt.descriptionZh : opt.descriptionEn;

  const selectedList = createMemo<string[]>(() =>
    Array.isArray(props.value) ? props.value.map((v) => String(v)) : [],
  );
  const selectedSet = createMemo(() => new Set(selectedList()));
  const [filterText, setFilterText] = createSignal("");
  const [customDraft, setCustomDraft] = createSignal("");

  const opts = () => props.options;
  const knownValues = createMemo(() => new Set(opts().map((o) => o.value)));
  const customSelected = createMemo(() => selectedList().filter((v) => !knownValues().has(v)));
  const filteredOpts = createMemo(() => {
    const q = filterText().trim().toLowerCase();
    if (!q) return opts();
    return opts().filter((o) =>
      `${o.value} ${optLabel(o)} ${optDesc(o)}`.toLowerCase().includes(q),
    );
  });
  const hasRichDescriptions = createMemo(
    () => opts().length <= 10 && opts().some((o) => optDesc(o).length > 0),
  );

  const toggleItem = (val: string) => {
    const current = selectedList();
    const next = current.includes(val) ? current.filter((item) => item !== val) : [...current, val];
    props.onChange(props.descriptor.path, next);
  };

  const addCustom = () => {
    const trimmed = customDraft().trim();
    if (!trimmed) return;
    if (!selectedList().includes(trimmed)) {
      props.onChange(props.descriptor.path, [...selectedList(), trimmed]);
    }
    setCustomDraft("");
  };

  return (
    <div
      data-field-path={props.descriptor.path}
      class={`${props.wrapperClass} flex flex-col gap-3 px-4 py-3.5`}
    >
      <div class="flex flex-wrap items-start justify-between gap-2">
        <div class="min-w-0 flex-1">
          <FieldHeader
            label={label()}
            path={props.descriptor.path}
            simple={props.simple}
            isDirty={props.isDirty}
            restartRequired={meta()?.restartRequired}
            highRisk={meta()?.highRisk}
          />
          <Show when={description()}>
            <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
          </Show>
        </div>
        <Badge tone={selectedList().length > 0 ? "success" : "neutral"} class="prx-tabular">
          {t("config.selectedCount", { count: selectedList().length })}
        </Badge>
      </div>

      <Show when={opts().length > 10}>
        <Input
          class="w-full"
          placeholder={t("config.filterOptionsPlaceholder")}
          value={filterText()}
          onInput={(e) => setFilterText(e.currentTarget.value)}
        />
      </Show>

      <Show
        when={filteredOpts().length > 0}
        fallback={<p class="text-[0.8rem] text-secondary">{t("config.noDynamicOptions")}</p>}
      >
        <div
          class={
            hasRichDescriptions()
              ? "grid gap-2 sm:grid-cols-2"
              : "flex max-h-56 flex-wrap gap-1.5 overflow-y-auto rounded-lg border border-line/70 bg-subtle/25 p-2.5"
          }
        >
          <For each={filteredOpts()}>
            {(opt) => {
              const checked = () => selectedSet().has(opt.value);
              return (
                <Show
                  when={hasRichDescriptions()}
                  fallback={
                    <button
                      type="button"
                      disabled={props.disabled}
                      aria-pressed={checked() ? "true" : "false"}
                      onClick={() => toggleItem(opt.value)}
                      class={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[0.78rem] font-medium transition-colors ${
                        checked()
                          ? "border-accent bg-selected text-accent"
                          : "border-line bg-card text-secondary hover:border-input-border hover:text-primary"
                      }`}
                    >
                      <Show when={checked()}>
                        <Icon icon={Check} size={12} />
                      </Show>
                      <span class="font-mono">{opt.value}</span>
                    </button>
                  }
                >
                  <button
                    type="button"
                    disabled={props.disabled}
                    aria-pressed={checked() ? "true" : "false"}
                    onClick={() => toggleItem(opt.value)}
                    class={`flex flex-col gap-1 rounded-xl border p-2.5 text-start transition-colors ${
                      checked()
                        ? "border-accent bg-selected/60"
                        : "border-line bg-subtle/30 hover:border-input-border hover:bg-subtle/60"
                    }`}
                  >
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex items-center gap-2">
                        <span
                          class={`inline-flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
                            checked()
                              ? "border-accent bg-accent text-card"
                              : "border-input-border bg-card"
                          }`}
                        >
                          <Show when={checked()}>
                            <Icon icon={Check} size={10} />
                          </Show>
                        </span>
                        <span class="text-[0.82rem] font-semibold text-primary">
                          {optLabel(opt)}
                        </span>
                      </div>
                      <code class="rounded bg-card/80 px-1.5 py-0.5 text-[0.68rem] text-secondary">
                        {opt.value}
                      </code>
                    </div>
                    <Show when={optDesc(opt)}>
                      <p class="ps-6 text-[0.75rem] leading-relaxed text-secondary">
                        {optDesc(opt)}
                      </p>
                    </Show>
                  </button>
                </Show>
              );
            }}
          </For>
        </div>
      </Show>

      <Show when={customSelected().length > 0}>
        <div class="flex flex-wrap gap-1.5">
          <For each={customSelected()}>
            {(item) => (
              <span class="inline-flex items-center gap-1 rounded-full border border-accent/40 bg-selected/60 px-2.5 py-0.5 font-mono text-[0.76rem] text-primary">
                <span>{item}</span>
                <button
                  type="button"
                  disabled={props.disabled}
                  aria-label={t("config.removeItem")}
                  onClick={() => toggleItem(item)}
                  class="rounded-full p-0.5 text-secondary hover:text-danger"
                >
                  <Icon icon={X} size={12} />
                </button>
              </span>
            )}
          </For>
        </div>
      </Show>

      <Show when={props.descriptor.allowCustom}>
        <div class="flex gap-2">
          <Input
            class="flex-1 text-[0.82rem]"
            disabled={props.disabled}
            placeholder={placeholderText(t("config.addCustomEntry"))}
            value={customDraft()}
            onInput={(e) => setCustomDraft(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                addCustom();
              }
            }}
          />
          <Button
            variant="secondary"
            disabled={props.disabled || !customDraft().trim()}
            onClick={addCustom}
          >
            <Icon icon={Plus} size={14} />
            <span>{t("config.addTag")}</span>
          </Button>
        </div>
      </Show>
    </div>
  );
}
