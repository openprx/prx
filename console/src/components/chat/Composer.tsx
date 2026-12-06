import { ArrowUp, Brain, Square } from "lucide";
import { For, Show } from "solid-js";
import { type MessageKey, t } from "../../i18n";
import { Icon } from "../ui/icon";

export type ModelOptionGroup = {
  provider: string;
  models: { key: string; provider: string; model: string; custom: boolean }[];
};

const REASONING_KEY_MAP: Record<string, MessageKey> = {
  none: "chat.reasoning.none",
  minimal: "chat.reasoning.minimal",
  low: "chat.reasoning.low",
  medium: "chat.reasoning.medium",
  high: "chat.reasoning.high",
  xhigh: "chat.reasoning.xhigh",
  max: "chat.reasoning.max",
};

function reasoningLabel(level: string): string {
  const key = REASONING_KEY_MAP[level.trim().toLowerCase()];
  return key ? t(key) : level;
}

export function Composer(props: {
  value: string;
  onInput: (value: string) => void;
  onSend: () => void;
  busy: boolean;
  disabled: boolean;
  onStop: () => void;
  canStop: boolean;
  templates: { title: string; content: string }[];
  modelGroups: ModelOptionGroup[];
  activeModelKey: string;
  switchingModel: boolean;
  onSelectModel: (provider: string, model: string) => void;
  reasoningLevels: string[];
  reasoningEffort: string;
  switchingReasoning: boolean;
  onSelectReasoning: (level: string) => void;
}) {
  const canSend = () => !props.busy && !props.disabled && Boolean(props.value.trim());

  const handleModelChange = (encoded: string) => {
    const sep = encoded.indexOf("\u001f");
    if (sep <= 0) return;
    const provider = encoded.slice(0, sep);
    const model = encoded.slice(sep + 1);
    if (provider && model) props.onSelectModel(provider, model);
  };

  return (
    <div class="mx-auto w-full max-w-[48rem] shrink-0 px-4 pb-5 pt-1 sm:px-8">
      <form
        class="rounded-2xl border border-input-border bg-card shadow-[var(--prx-shadow-md)] transition-all focus-within:border-accent/55 focus-within:shadow-[var(--prx-shadow-lg)]"
        onSubmit={(e) => {
          e.preventDefault();
          props.onSend();
        }}
      >
        <textarea
          aria-label={t("chat.message")}
          placeholder={t("chat.message")}
          rows={2}
          class="block min-h-[3.75rem] max-h-52 w-full resize-none border-0 bg-transparent px-4 pt-3.5 pb-2 text-[0.9375rem] leading-relaxed text-primary placeholder:text-secondary/70 focus:outline-none"
          value={props.value}
          onInput={(e) => props.onInput(e.currentTarget.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
              e.preventDefault();
              props.onSend();
            }
          }}
        />
        <div class="flex flex-wrap items-center gap-1.5 px-3 pb-2.5 pt-1">
          <button
            type="button"
            disabled={props.busy || props.disabled}
            onClick={() => props.onInput("/compact")}
            class="rounded-lg px-2.5 py-1 font-mono text-[0.75rem] text-secondary transition-colors hover:bg-subtle hover:text-primary"
          >
            /compact
          </button>
          <select
            aria-label={t("nav.prompts")}
            class="prx-select-ghost max-w-40"
            value=""
            onChange={(e) => {
              const template = props.templates[Number(e.currentTarget.value)];
              if (e.currentTarget.value !== "" && template) props.onInput(template.content);
              e.currentTarget.value = "";
            }}
          >
            <option value="">{t("nav.prompts")}</option>
            <For each={props.templates}>
              {(template, index) => <option value={index()}>{template.title}</option>}
            </For>
          </select>

          <div class="ms-auto flex flex-wrap items-center gap-1.5">
            <Show when={props.reasoningLevels.length > 0}>
              <label class="inline-flex items-center gap-1 rounded-lg ps-1.5 text-secondary transition-colors hover:bg-subtle/60 hover:text-primary">
                <Icon icon={Brain} size={13} class="shrink-0 opacity-80" />
                <select
                  aria-label={t("chat.reasoningEffort")}
                  title={t("chat.reasoningEffort")}
                  disabled={props.busy || props.switchingReasoning || props.switchingModel}
                  value={props.reasoningEffort}
                  onChange={(e) => props.onSelectReasoning(e.currentTarget.value)}
                  class="prx-select-ghost max-w-28 truncate text-[0.75rem]"
                >
                  <For each={props.reasoningLevels}>
                    {(level) => (
                      <option value={level} selected={level === props.reasoningEffort}>
                        {reasoningLabel(level)}
                      </option>
                    )}
                  </For>
                </select>
              </label>
            </Show>

            <Show when={props.modelGroups.length > 0}>
              <select
                aria-label={t("chat.model")}
                disabled={props.busy || props.switchingModel}
                value={props.activeModelKey}
                onChange={(e) => handleModelChange(e.currentTarget.value)}
                class="prx-select-ghost max-w-56 truncate font-mono text-[0.75rem]"
              >
                <For each={props.modelGroups}>
                  {(group) => (
                    <optgroup label={group.provider}>
                      <For each={group.models}>
                        {(item) => (
                          <option value={item.key} selected={item.key === props.activeModelKey}>
                            {item.model}
                          </option>
                        )}
                      </For>
                    </optgroup>
                  )}
                </For>
              </select>
            </Show>

            <Show when={props.canStop}>
              <button
                type="button"
                aria-label={t("chat.stop")}
                title={t("chat.stop")}
                onClick={props.onStop}
                class="inline-flex h-8 items-center gap-1.5 rounded-full bg-danger/12 px-3 text-[0.78rem] font-medium text-danger transition-colors hover:bg-danger/20"
              >
                <Icon icon={Square} size={12} />
                <span>{t("chat.stop")}</span>
              </button>
            </Show>
            <button
              type="submit"
              aria-label={t("chat.send")}
              title={t("chat.send")}
              disabled={!canSend()}
              class="inline-flex h-8 w-8 items-center justify-center rounded-full bg-accent text-accent-ink shadow-xs transition-all hover:brightness-95 disabled:opacity-35"
            >
              <Icon icon={ArrowUp} size={16} />
            </button>
          </div>
        </div>
      </form>
    </div>
  );
}
