import { ArrowUp, Brain, CornerDownLeft, FileText, Image, Paperclip, Square, X } from "lucide";
import { createSignal, For, Show } from "solid-js";
import { formatBytes, type MessageKey, t } from "../../i18n";
import type { ChatEnterMode } from "../../lib/chatTrace";
import { cx } from "../../lib/cx";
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
  attachments?: File[];
  onAddFiles?: (files: FileList | File[]) => void;
  onRemoveAttachment?: (index: number) => void;
  enterMode?: ChatEnterMode;
  onToggleEnterMode?: () => void;
}) {
  const [draggingFiles, setDraggingFiles] = createSignal(false);
  let dragDepth = 0;
  let fileInputRef: HTMLInputElement | undefined;

  const attachments = () => props.attachments ?? [];
  const enterMode = () => props.enterMode ?? "enter";
  const canSend = () =>
    !props.busy && !props.disabled && (Boolean(props.value.trim()) || attachments().length > 0);

  const handleModelChange = (encoded: string) => {
    const sep = encoded.indexOf("\u001f");
    if (sep <= 0) return;
    const provider = encoded.slice(0, sep);
    const model = encoded.slice(sep + 1);
    if (provider && model) props.onSelectModel(provider, model);
  };

  const hasDraggedFiles = (event: DragEvent) =>
    Boolean(event.dataTransfer?.types && Array.from(event.dataTransfer.types).includes("Files"));

  return (
    <div class="mx-auto w-full max-w-[var(--prx-chat-width,780px)] shrink-0 px-4 pb-5 pt-1 sm:px-8">
      <form
        class={cx(
          "relative rounded-2xl border bg-card shadow-[var(--prx-shadow-md)] transition-all focus-within:border-accent/55 focus-within:shadow-[var(--prx-shadow-lg)]",
          draggingFiles()
            ? "border-dashed border-accent bg-selected/45 ring-2 ring-accent/20"
            : "border-input-border",
        )}
        onSubmit={(e) => {
          e.preventDefault();
          if (canSend()) props.onSend();
        }}
        onDragEnter={(e) => {
          if (!props.onAddFiles || !hasDraggedFiles(e)) return;
          e.preventDefault();
          dragDepth += 1;
          setDraggingFiles(true);
        }}
        onDragOver={(e) => {
          if (!props.onAddFiles || !hasDraggedFiles(e)) return;
          e.preventDefault();
          if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
        }}
        onDragLeave={(e) => {
          if (!props.onAddFiles || !hasDraggedFiles(e)) return;
          dragDepth = Math.max(0, dragDepth - 1);
          if (dragDepth === 0) setDraggingFiles(false);
        }}
        onDrop={(e) => {
          if (!props.onAddFiles) return;
          e.preventDefault();
          dragDepth = 0;
          setDraggingFiles(false);
          if (e.dataTransfer?.files && e.dataTransfer.files.length > 0) {
            props.onAddFiles(e.dataTransfer.files);
          }
        }}
      >
        <input
          ref={fileInputRef}
          type="file"
          multiple
          class="hidden"
          onChange={(e) => {
            const list = e.currentTarget.files;
            if (list && list.length > 0 && props.onAddFiles) {
              props.onAddFiles(list);
            }
            e.currentTarget.value = "";
          }}
        />

        <Show when={draggingFiles()}>
          <div class="pointer-events-none absolute inset-0 z-10 flex items-center justify-center rounded-2xl bg-card/85 backdrop-blur-xs">
            <span class="inline-flex items-center gap-2 rounded-full border border-accent/40 bg-selected px-3.5 py-1.5 text-[0.82rem] font-medium text-accent">
              <Icon icon={Paperclip} size={14} />
              <span>{t("chat.dropFiles")}</span>
            </span>
          </div>
        </Show>

        <Show when={attachments().length > 0}>
          <div class="flex flex-wrap items-center gap-1.5 border-b border-line/65 px-3.5 pt-3 pb-2">
            <For each={attachments()}>
              {(file, index) => {
                const isImage = () => file.type.startsWith("image/");
                return (
                  <span class="inline-flex max-w-56 items-center gap-1.5 rounded-lg border border-line bg-subtle/80 ps-2 pe-1 py-1 text-[0.75rem] text-primary">
                    <Icon
                      icon={isImage() ? Image : FileText}
                      size={12}
                      class="shrink-0 text-accent"
                    />
                    <span class="min-w-0 truncate font-medium">
                      <bdi>{file.name}</bdi>
                    </span>
                    <span class="prx-tabular shrink-0 font-mono text-[0.68rem] text-secondary">
                      {formatBytes(file.size)}
                    </span>
                    <Show when={props.onRemoveAttachment}>
                      <button
                        type="button"
                        aria-label={t("chat.removeAttachment")}
                        title={t("chat.removeAttachment")}
                        disabled={props.busy || props.disabled}
                        onClick={() => props.onRemoveAttachment?.(index())}
                        class="inline-flex h-4 w-4 shrink-0 items-center justify-center rounded text-secondary transition-colors hover:bg-card hover:text-danger"
                      >
                        <Icon icon={X} size={11} />
                      </button>
                    </Show>
                  </span>
                );
              }}
            </For>
          </div>
        </Show>

        <textarea
          aria-label={t("chat.message")}
          placeholder={t("chat.message")}
          rows={2}
          class="block min-h-[3.75rem] max-h-52 w-full resize-none border-0 bg-transparent px-4 pt-3.5 pb-2 text-[0.9375rem] leading-relaxed text-primary placeholder:text-secondary/70 focus:outline-none"
          value={props.value}
          onInput={(e) => props.onInput(e.currentTarget.value)}
          onPaste={(e) => {
            if (!props.onAddFiles) return;
            const pastedFiles = e.clipboardData?.files;
            if (pastedFiles && pastedFiles.length > 0) {
              const plain = e.clipboardData?.getData("text/plain") ?? "";
              props.onAddFiles(pastedFiles);
              if (!plain) e.preventDefault();
            }
          }}
          onKeyDown={(e) => {
            if (e.isComposing || e.keyCode === 229) return;
            if (e.key !== "Enter") return;
            const modPressed = e.ctrlKey || e.metaKey;
            if (enterMode() === "enter") {
              if (!e.shiftKey && !e.altKey) {
                e.preventDefault();
                if (canSend()) props.onSend();
              }
            } else if (modPressed) {
              e.preventDefault();
              if (canSend()) props.onSend();
            }
          }}
        />
        <div class="flex flex-wrap items-center gap-1.5 px-3 pb-2.5 pt-1">
          <Show when={props.onAddFiles}>
            <button
              type="button"
              disabled={props.busy || props.disabled}
              aria-label={t("chat.attachFiles")}
              title={t("chat.attachFiles")}
              onClick={() => fileInputRef?.click()}
              class="inline-flex h-7 w-7 items-center justify-center rounded-lg text-secondary transition-colors hover:bg-subtle hover:text-primary"
            >
              <Icon icon={Paperclip} size={15} />
            </button>
          </Show>

          <button
            type="button"
            disabled={props.busy || props.disabled}
            onClick={() => props.onInput("/compact")}
            class="rounded-lg px-2 py-1 font-mono text-[0.75rem] text-secondary transition-colors hover:bg-subtle hover:text-primary"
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

            <Show when={props.onToggleEnterMode}>
              <button
                type="button"
                onClick={props.onToggleEnterMode}
                title={enterMode() === "enter" ? t("chat.enterSend") : t("chat.modEnterSend")}
                aria-label={enterMode() === "enter" ? t("chat.enterSend") : t("chat.modEnterSend")}
                class="hidden h-7 items-center gap-1 rounded-lg px-2 font-mono text-[0.7rem] text-secondary/80 transition-colors hover:bg-subtle hover:text-primary sm:inline-flex"
              >
                <Icon icon={CornerDownLeft} size={11} class="opacity-75" />
                <span>{enterMode() === "enter" ? "Enter" : "⌘↵"}</span>
              </button>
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
