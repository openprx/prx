import { AlertTriangle, ChevronDown, Code2, Plus, ShieldCheck, X } from "lucide";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { locale, t } from "../../i18n";
import { pickText } from "../../lib/configMetadata";
import {
  type FieldDescriptor,
  fieldDescription,
  fieldLabel,
  isMaskedSecret,
  isRecord,
  type ResolvedOption,
  sectionFieldStats,
} from "../../lib/configSchema";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";
import { Input } from "../ui/input";
import { ConfigMultiSelectField, ConfigSingleSelectField, FieldHeader } from "./ConfigSelectFields";

export type DynamicCatalogOptions = {
  readonly tools: readonly { name: string; read_only: boolean }[];
  readonly providers: readonly { id: string; isDefault?: boolean }[];
};

export type ConfigFormFieldProps = {
  descriptor: FieldDescriptor;
  value: unknown;
  originalValue: unknown;
  onChange: (path: string, nextValue: unknown) => void;
  dynamic: DynamicCatalogOptions;
  dirtyPaths: Set<string>;
  highlightedPath?: string;
  simple?: boolean;
  disabled?: boolean;
  depth?: number;
};

const MONO_KEY_RE = /(?:url|uri|path|bind|host|addr|cmd|endpoint|dir|image|pattern|regex|spiffe)/i;

function formatDefaultHint(val: unknown): string {
  if (val === undefined || val === null) return "";
  if (typeof val === "string") return val === "" ? '""' : val;
  if (typeof val === "number" || typeof val === "boolean") return String(val);
  return "";
}

export function ConfigFormField(props: ConfigFormFieldProps) {
  const depth = () => props.depth ?? 0;
  const lang = () => locale();
  const isDirty = () => props.dirtyPaths.has(props.descriptor.path);
  const isHighlighted = () => props.highlightedPath === props.descriptor.path;
  const label = () => fieldLabel(props.descriptor, lang());
  const description = () => fieldDescription(props.descriptor, lang());
  const meta = () => props.descriptor.meta;
  const placeholderText = (fallback: string) => {
    const ph = meta()?.placeholder;
    return ph ? pickText(ph, lang()) : fallback;
  };
  const unitText = () => meta()?.unit ?? "";
  const presetsList = () => meta()?.presets ?? [];
  const inputId = () => `cfg-field-${props.descriptor.path.replace(/\./g, "-")}`;

  const mergedOptions = createMemo<ResolvedOption[]>(() => {
    const base = [...props.descriptor.options];
    const seen = new Set(base.map((o) => o.value));
    if (props.descriptor.dynamicSource === "providers") {
      for (const p of props.dynamic.providers) {
        if (!seen.has(p.id)) {
          seen.add(p.id);
          base.push({
            value: p.id,
            labelEn: p.id,
            labelZh: p.id,
            descriptionEn: p.isDefault
              ? "Currently configured default provider"
              : "Configured provider",
            descriptionZh: p.isDefault ? "当前已配置的默认提供商" : "已配置的模型提供商",
            recommended: p.isDefault,
          });
        }
      }
    } else if (props.descriptor.dynamicSource === "tools") {
      for (const tool of props.dynamic.tools) {
        if (!seen.has(tool.name)) {
          seen.add(tool.name);
          base.push({
            value: tool.name,
            labelEn: tool.name,
            labelZh: tool.name,
            descriptionEn: tool.read_only ? "Read-only tool" : "Action / write tool",
            descriptionZh: tool.read_only ? "只读查询工具" : "可执行操作工具",
          });
        }
      }
    }
    return base;
  });

  const wrapperClass = () =>
    `rounded-xl border transition-colors ${
      isHighlighted()
        ? "border-accent bg-selected/45 ring-2 ring-accent/25"
        : isDirty()
          ? "border-warning/45 bg-card"
          : "border-line bg-card"
    }`;

  // === NESTED OBJECT ===
  if (props.descriptor.kind === "object") {
    const hasChildren = () => props.descriptor.children.length > 0;
    const hasDirtyDescendant = createMemo(() => {
      const prefix = `${props.descriptor.path}.`;
      for (const p of props.dirtyPaths) {
        if (p === props.descriptor.path || p.startsWith(prefix)) return true;
      }
      return false;
    });
    const hasHighlightedDescendant = createMemo(() => {
      const h = props.highlightedPath;
      return Boolean(
        h && (h === props.descriptor.path || h.startsWith(`${props.descriptor.path}.`)),
      );
    });
    const [open, setOpen] = createSignal(depth() === 0 && props.descriptor.children.length <= 5);
    createEffect(hasHighlightedDescendant, (highlighted) => {
      if (highlighted) setOpen(true);
    });

    const isUnsetNullable = () =>
      props.descriptor.nullable && (props.value === null || props.value === undefined);
    const stats = createMemo(() => sectionFieldStats(props.descriptor));
    const currentObj = () => (isRecord(props.value) ? props.value : {});
    const originalObj = () => (isRecord(props.originalValue) ? props.originalValue : {});

    if (!hasChildren()) {
      return null;
    }

    return (
      <div
        data-field-path={props.descriptor.path}
        class={`overflow-hidden rounded-xl border transition-colors ${
          hasHighlightedDescendant()
            ? "border-accent/60 bg-subtle/35"
            : hasDirtyDescendant()
              ? "border-warning/45 bg-subtle/25"
              : "border-line bg-subtle/25"
        }`}
      >
        <div class="flex items-center justify-between gap-3 px-4 py-3">
          <button
            type="button"
            aria-expanded={open() ? "true" : "false"}
            onClick={() => setOpen((prev) => !prev)}
            class="flex min-w-0 flex-1 items-center gap-2.5 text-start"
          >
            <Icon
              icon={ChevronDown}
              size={15}
              class="prx-chevron shrink-0 text-secondary"
              data-open={open() ? "true" : "false"}
            />
            <div class="min-w-0 flex-1">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-[0.9rem] font-semibold text-primary">{label()}</span>
                <Show when={!props.simple}>
                  <code class="rounded bg-subtle px-1.5 py-0.5 text-[0.7rem] text-secondary">
                    {props.descriptor.path}
                  </code>
                </Show>
                <span class="rounded-full bg-subtle px-2 py-0.5 text-[0.7rem] text-secondary prx-tabular">
                  {t("config.fieldCountShort", { count: stats().total })}
                </span>
                <Show when={hasDirtyDescendant()}>
                  <span
                    class="inline-block h-2 w-2 rounded-full bg-warning"
                    title={t("config.unsavedDot")}
                  />
                </Show>
              </div>
              <Show when={description()}>
                <p class="mt-0.5 text-[0.79rem] text-secondary">{description()}</p>
              </Show>
            </div>
          </button>

          <Show when={props.descriptor.nullable}>
            <Show
              when={isUnsetNullable()}
              fallback={
                <Button
                  variant="ghost"
                  disabled={props.disabled}
                  onClick={() => props.onChange(props.descriptor.path, null)}
                >
                  {t("config.disableGroup")}
                </Button>
              }
            >
              <Button
                variant="secondary"
                disabled={props.disabled}
                onClick={() => {
                  props.onChange(
                    props.descriptor.path,
                    isRecord(props.descriptor.defaultValue)
                      ? { ...props.descriptor.defaultValue }
                      : {},
                  );
                  setOpen(true);
                }}
              >
                {t("config.enableGroup")}
              </Button>
            </Show>
          </Show>
        </div>

        <Show when={open() && !isUnsetNullable()}>
          <div class="flex flex-col gap-3 border-t border-line/70 px-4 py-3.5">
            <For each={props.descriptor.children}>
              {(child) => (
                <ConfigFormField
                  descriptor={child}
                  value={currentObj()[child.key]}
                  originalValue={originalObj()[child.key]}
                  onChange={props.onChange}
                  dynamic={props.dynamic}
                  dirtyPaths={props.dirtyPaths}
                  highlightedPath={props.highlightedPath}
                  simple={props.simple}
                  disabled={props.disabled}
                  depth={depth() + 1}
                />
              )}
            </For>
          </div>
        </Show>
      </div>
    );
  }

  // === BOOLEAN TOGGLE ===
  if (props.descriptor.kind === "toggle") {
    const isMasked = () => props.value === "***";
    const resolvedBool = () => {
      if (typeof props.value === "boolean") return props.value;
      if (isMasked()) return Boolean(props.descriptor.defaultValue ?? true);
      if (props.value === null || props.value === undefined) {
        return typeof props.descriptor.defaultValue === "boolean"
          ? props.descriptor.defaultValue
          : false;
      }
      return Boolean(props.value);
    };

    if (props.descriptor.nullable) {
      const triState = () => (props.value === true ? "on" : props.value === false ? "off" : "auto");
      return (
        <div data-field-path={props.descriptor.path} class={`${wrapperClass()} px-4 py-3.5`}>
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="min-w-0 flex-1">
              <FieldHeader
                label={label()}
                path={props.descriptor.path}
                simple={props.simple}
                isDirty={isDirty()}
                restartRequired={meta()?.restartRequired}
                highRisk={meta()?.highRisk}
              />
              <Show when={description()}>
                <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
              </Show>
            </div>
            <fieldset class="prx-segmented m-0 shrink-0 border-0" aria-label={label()}>
              {(
                [
                  ["auto", null, "config.triAuto"],
                  ["on", true, "config.triOn"],
                  ["off", false, "config.triOff"],
                ] as const
              ).map(([id, val, key]) => (
                <button
                  type="button"
                  aria-pressed={triState() === id ? "true" : "false"}
                  disabled={props.disabled}
                  onClick={() => props.onChange(props.descriptor.path, val)}
                  class="prx-segment"
                >
                  {t(key)}
                </button>
              ))}
            </fieldset>
          </div>
        </div>
      );
    }

    return (
      <div data-field-path={props.descriptor.path} class={`${wrapperClass()} px-4 py-3.5`}>
        <div class="flex items-start justify-between gap-4">
          <div class="min-w-0 flex-1">
            <FieldHeader
              label={label()}
              path={props.descriptor.path}
              simple={props.simple}
              isDirty={isDirty()}
              restartRequired={meta()?.restartRequired}
              highRisk={meta()?.highRisk}
            />
            <Show when={description()}>
              <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
            </Show>
            <Show when={isMasked()}>
              <div class="mt-1.5">
                <Badge tone="success">
                  <Icon icon={ShieldCheck} size={12} />
                  <span>{t("config.secretSaved")}</span>
                </Badge>
              </div>
            </Show>
          </div>

          <button
            id={inputId()}
            type="button"
            role="switch"
            aria-checked={resolvedBool() ? "true" : "false"}
            aria-label={label()}
            disabled={props.disabled}
            onClick={() => props.onChange(props.descriptor.path, !resolvedBool())}
            class={`mt-0.5 inline-flex h-6 w-11 shrink-0 items-center rounded-full p-0.5 transition-colors ${
              resolvedBool() ? "justify-end bg-accent" : "justify-start bg-input-border/80"
            }`}
          >
            <span class="h-5 w-5 rounded-full bg-card shadow-sm transition-transform" />
          </button>
        </div>
      </div>
    );
  }

  // === SINGLE SELECT ===
  if (props.descriptor.kind === "single_select") {
    return (
      <ConfigSingleSelectField
        descriptor={props.descriptor}
        value={props.value}
        options={mergedOptions()}
        wrapperClass={wrapperClass()}
        inputId={inputId()}
        isDirty={isDirty()}
        simple={props.simple}
        disabled={props.disabled}
        onChange={props.onChange}
      />
    );
  }

  // === MULTI SELECT ===
  if (props.descriptor.kind === "multi_select") {
    return (
      <ConfigMultiSelectField
        descriptor={props.descriptor}
        value={props.value}
        options={mergedOptions()}
        wrapperClass={wrapperClass()}
        inputId={inputId()}
        isDirty={isDirty()}
        simple={props.simple}
        disabled={props.disabled}
        onChange={props.onChange}
      />
    );
  }

  // === TAG LIST ===
  if (props.descriptor.kind === "tag_list") {
    const masked = () => isMaskedSecret(props.value);
    const items = createMemo<string[]>(() =>
      Array.isArray(props.value) && !masked() ? props.value.map((v) => String(v)) : [],
    );
    const [tagInput, setTagInput] = createSignal("");

    const commitTags = (raw: string) => {
      const additions = raw
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      if (additions.length === 0) return;
      const merged = [...items()];
      for (const a of additions) {
        if (!merged.includes(a)) merged.push(a);
      }
      props.onChange(props.descriptor.path, merged);
      setTagInput("");
    };

    const removeTag = (target: string) => {
      props.onChange(
        props.descriptor.path,
        items().filter((i) => i !== target),
      );
    };

    return (
      <div
        data-field-path={props.descriptor.path}
        class={`${wrapperClass()} flex flex-col gap-2.5 px-4 py-3.5`}
      >
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="min-w-0 flex-1">
            <FieldHeader
              label={label()}
              path={props.descriptor.path}
              simple={props.simple}
              isDirty={isDirty()}
              restartRequired={meta()?.restartRequired}
              highRisk={meta()?.highRisk}
            />
            <Show when={description()}>
              <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
            </Show>
          </div>
          <Show when={masked()}>
            <Badge tone="success">
              <Icon icon={ShieldCheck} size={12} />
              <span>{t("config.secretSaved")}</span>
            </Badge>
          </Show>
        </div>

        <Show
          when={!masked()}
          fallback={
            <p class="rounded-lg bg-subtle/60 px-3 py-2 text-[0.8rem] text-secondary">
              {t("config.maskedListHint")}
            </p>
          }
        >
          <Show when={items().length > 0}>
            <div class="flex flex-wrap gap-1.5">
              <For each={items()}>
                {(item) => (
                  <span class="inline-flex items-center gap-1 rounded-full border border-line bg-subtle px-2.5 py-0.5 font-mono text-[0.76rem] text-primary">
                    <span>{item}</span>
                    <button
                      type="button"
                      disabled={props.disabled}
                      aria-label={t("config.removeItem")}
                      onClick={() => removeTag(item)}
                      class="rounded-full p-0.5 text-secondary hover:text-danger"
                    >
                      <Icon icon={X} size={12} />
                    </button>
                  </span>
                )}
              </For>
            </div>
          </Show>

          <div class="flex gap-2">
            <Input
              id={inputId()}
              class="flex-1 text-[0.84rem]"
              disabled={props.disabled}
              placeholder={placeholderText(t("config.tagPlaceholder"))}
              value={tagInput()}
              onInput={(e) => setTagInput(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === ",") {
                  e.preventDefault();
                  commitTags(tagInput());
                }
              }}
            />
            <Button
              variant="secondary"
              disabled={props.disabled || !tagInput().trim()}
              onClick={() => commitTags(tagInput())}
            >
              <Icon icon={Plus} size={14} />
              <span>{t("config.addTag")}</span>
            </Button>
          </div>
        </Show>
      </div>
    );
  }

  // === NUMBER ===
  if (props.descriptor.kind === "number") {
    const numStr = () =>
      props.value === null || props.value === undefined ? "" : String(props.value);
    const defaultHint = () => formatDefaultHint(props.descriptor.defaultValue);

    return (
      <div
        data-field-path={props.descriptor.path}
        class={`${wrapperClass()} flex flex-col gap-2.5 px-4 py-3.5`}
      >
        <div>
          <FieldHeader
            label={label()}
            path={props.descriptor.path}
            simple={props.simple}
            isDirty={isDirty()}
            restartRequired={meta()?.restartRequired}
            highRisk={meta()?.highRisk}
          />
          <Show when={description()}>
            <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
          </Show>
        </div>

        <Show when={presetsList().length > 0}>
          <div class="flex flex-wrap gap-2">
            <For each={presetsList()}>
              {(preset) => {
                const active = () => Number(props.value) === preset.value;
                return (
                  <button
                    type="button"
                    disabled={props.disabled}
                    aria-pressed={active() ? "true" : "false"}
                    onClick={() => props.onChange(props.descriptor.path, preset.value)}
                    class={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[0.8rem] font-medium transition-colors ${
                      active()
                        ? "border-accent bg-selected text-accent"
                        : "border-line bg-subtle/40 text-secondary hover:border-input-border hover:text-primary"
                    }`}
                  >
                    <span>{pickText(preset.label, lang())}</span>
                    <Show when={preset.recommended}>
                      <span class="rounded-full bg-success/15 px-1.5 py-0.2 text-[0.68rem] font-semibold text-success">
                        {t("config.recommended")}
                      </span>
                    </Show>
                  </button>
                );
              }}
            </For>
          </div>
        </Show>

        <div class="flex flex-wrap items-center gap-2">
          <div class="relative flex min-w-[10rem] flex-1 sm:max-w-xs">
            <input
              id={inputId()}
              type="number"
              step={props.descriptor.integer ? 1 : "any"}
              min={props.descriptor.min}
              max={props.descriptor.max}
              disabled={props.disabled}
              placeholder={defaultHint() ? `${t("config.defaultPrefix")} ${defaultHint()}` : ""}
              value={numStr()}
              onInput={(e) => {
                const raw = e.currentTarget.value.trim();
                if (raw === "") {
                  props.onChange(
                    props.descriptor.path,
                    props.descriptor.nullable ? null : (props.descriptor.defaultValue ?? 0),
                  );
                  return;
                }
                const parsed = Number(raw);
                if (!Number.isNaN(parsed)) {
                  props.onChange(
                    props.descriptor.path,
                    props.descriptor.integer ? Math.trunc(parsed) : parsed,
                  );
                }
              }}
              class={`prx-input w-full prx-tabular ${unitText() ? "pe-16" : ""}`}
            />
            <Show when={unitText()}>
              <span class="pointer-events-none absolute end-2.5 top-1/2 -translate-y-1/2 rounded bg-subtle px-1.5 py-0.5 text-[0.72rem] font-medium text-secondary">
                {unitText()}
              </span>
            </Show>
          </div>

          <Show
            when={
              defaultHint() ||
              props.descriptor.min !== undefined ||
              props.descriptor.max !== undefined
            }
          >
            <span class="text-[0.74rem] text-secondary prx-tabular">
              <Show when={defaultHint()}>
                <span>
                  {t("config.defaultPrefix")} {defaultHint()}
                </span>
              </Show>
              <Show when={props.descriptor.min !== undefined || props.descriptor.max !== undefined}>
                <span class="ms-2">
                  ({props.descriptor.min ?? "−∞"} ~ {props.descriptor.max ?? "+∞"})
                </span>
              </Show>
            </span>
          </Show>
        </div>
      </div>
    );
  }

  // === SECRET ===
  if (props.descriptor.kind === "secret") {
    const savedOnServer = () => props.originalValue === "***";
    const draftStr = () =>
      props.value === "***" || props.value === null || props.value === undefined
        ? ""
        : String(props.value);

    return (
      <div
        data-field-path={props.descriptor.path}
        class={`${wrapperClass()} flex flex-col gap-2.5 px-4 py-3.5`}
      >
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="min-w-0 flex-1">
            <FieldHeader
              label={label()}
              path={props.descriptor.path}
              simple={props.simple}
              isDirty={isDirty()}
              restartRequired={meta()?.restartRequired}
              highRisk={meta()?.highRisk}
            />
            <Show when={description()}>
              <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
            </Show>
          </div>
          <Show when={savedOnServer()}>
            <Badge tone="success">
              <Icon icon={ShieldCheck} size={12} />
              <span>{t("config.secretSaved")}</span>
            </Badge>
          </Show>
        </div>

        <input
          id={inputId()}
          type="password"
          autocomplete="new-password"
          disabled={props.disabled}
          value={draftStr()}
          placeholder={
            savedOnServer()
              ? t("config.secretKeepHint")
              : placeholderText(t("config.secretEnterHint"))
          }
          onInput={(e) => {
            const raw = e.currentTarget.value;
            if (raw === "" && savedOnServer()) {
              props.onChange(props.descriptor.path, "***");
            } else {
              props.onChange(
                props.descriptor.path,
                raw === "" && props.descriptor.nullable ? null : raw,
              );
            }
          }}
          class="prx-input w-full"
        />
      </div>
    );
  }

  // === OBJECT LIST / KEY-VALUE MAP (STRUCTURED JSON EDITOR) ===
  if (props.descriptor.kind === "object_list" || props.descriptor.kind === "key_value_map") {
    const fallbackEmpty = () => (props.descriptor.kind === "object_list" ? [] : {});
    const [textVal, setTextVal] = createSignal(
      JSON.stringify(props.value ?? fallbackEmpty(), null, 2),
    );
    const [jsonError, setJsonError] = createSignal("");

    createEffect(
      () => JSON.stringify(props.value ?? fallbackEmpty(), null, 2),
      (serialized) => {
        try {
          const parsedCurrent = JSON.parse(textVal());
          if (JSON.stringify(parsedCurrent) !== JSON.stringify(props.value ?? fallbackEmpty())) {
            setTextVal(serialized);
            setJsonError("");
          }
        } catch {
          // Keep user's in-progress text while they finish typing valid JSON.
        }
      },
    );

    const handleJsonInput = (raw: string) => {
      setTextVal(raw);
      try {
        const parsed = JSON.parse(raw) as unknown;
        const expectArray = props.descriptor.kind === "object_list";
        if (expectArray && !Array.isArray(parsed)) {
          setJsonError(t("config.jsonExpectArray"));
          return;
        }
        if (!expectArray && !isRecord(parsed)) {
          setJsonError(t("config.jsonExpectObject"));
          return;
        }
        setJsonError("");
        props.onChange(props.descriptor.path, parsed);
      } catch (err) {
        setJsonError(err instanceof Error ? err.message : t("config.jsonInvalid"));
      }
    };

    const formatJson = () => {
      try {
        const parsed = JSON.parse(textVal());
        setTextVal(JSON.stringify(parsed, null, 2));
        setJsonError("");
      } catch {
        // Ignore format request when JSON is invalid.
      }
    };

    return (
      <div
        data-field-path={props.descriptor.path}
        class={`${wrapperClass()} flex flex-col gap-2.5 px-4 py-3.5`}
      >
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="min-w-0 flex-1">
            <FieldHeader
              label={label()}
              path={props.descriptor.path}
              simple={props.simple}
              isDirty={isDirty()}
              restartRequired={meta()?.restartRequired}
              highRisk={meta()?.highRisk}
            />
            <Show when={description()}>
              <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
            </Show>
          </div>
          <Button
            variant="ghost"
            disabled={props.disabled || Boolean(jsonError())}
            onClick={formatJson}
          >
            <Icon icon={Code2} size={14} />
            <span>{t("config.formatJson")}</span>
          </Button>
        </div>

        <textarea
          id={inputId()}
          dir="ltr"
          rows={6}
          disabled={props.disabled}
          value={textVal()}
          onInput={(e) => handleJsonInput(e.currentTarget.value)}
          class="prx-input w-full font-mono text-[0.8rem] leading-relaxed"
        />

        <Show when={jsonError()}>
          <p role="alert" class="flex items-center gap-1.5 text-[0.78rem] text-danger">
            <Icon icon={AlertTriangle} size={13} />
            <span>{jsonError()}</span>
          </p>
        </Show>
      </div>
    );
  }

  // === TEXT INPUT (DEFAULT) ===
  const strVal = () =>
    props.value === null || props.value === undefined ? "" : String(props.value);
  const defaultHint = () => formatDefaultHint(props.descriptor.defaultValue);
  const useMono = () => MONO_KEY_RE.test(props.descriptor.key);

  return (
    <div
      data-field-path={props.descriptor.path}
      class={`${wrapperClass()} flex flex-col gap-2 px-4 py-3.5`}
    >
      <div>
        <FieldHeader
          label={label()}
          path={props.descriptor.path}
          simple={props.simple}
          isDirty={isDirty()}
          restartRequired={meta()?.restartRequired}
          highRisk={meta()?.highRisk}
        />
        <Show when={description()}>
          <p class="mt-1 text-[0.82rem] leading-relaxed text-secondary">{description()}</p>
        </Show>
      </div>

      <Input
        id={inputId()}
        disabled={props.disabled}
        class={`w-full ${useMono() ? "font-mono text-[0.84rem]" : ""}`}
        placeholder={placeholderText(
          defaultHint() ? `${t("config.defaultPrefix")} ${defaultHint()}` : "",
        )}
        value={strVal()}
        onInput={(e) => {
          const raw = e.currentTarget.value;
          props.onChange(
            props.descriptor.path,
            raw === "" && props.descriptor.nullable ? null : raw,
          );
        }}
      />
    </div>
  );
}
