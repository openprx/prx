import { useNavigate } from "@solidjs/router";
import {
  Ban,
  Bot,
  Check,
  ChevronDown,
  Copy,
  Database,
  FileText,
  FolderOpen,
  Globe,
  type IconNode,
  Layers,
  LayoutGrid,
  Pencil,
  Plug,
  RotateCw,
  Search,
  ShieldAlert,
  Sparkles,
  Terminal,
  Wrench,
  X,
} from "lucide";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import { parseA2UiSurface, parseClientAction } from "../../lib/a2ui";
import {
  classifyTool,
  extractShellCommand,
  extractToolFilePath,
  extractToolPreview,
  formatCompactTokens,
  formatDuration,
  formatToolInput,
  formatToolOutput,
  guessLanguageFromPath,
  parseEditDiff,
  parseShellOutput,
  stepElapsedMs,
  type ToolCategory,
  type TurnTraceCompactionStep,
  type TurnTraceRetryStep,
  type TurnTraceToolStep,
} from "../../lib/chatTrace";
import { describeClientAction } from "../../lib/clientTools";
import { cx } from "../../lib/cx";
import { openArtifactInDrawer, openRightDrawer } from "../../lib/workspace";
import { Icon } from "../ui/icon";

const CATEGORY_ICONS: Record<ToolCategory, IconNode> = {
  shell: Terminal,
  read: FileText,
  edit: Pencil,
  search: Search,
  web: Globe,
  agent: Bot,
  memory: Database,
  mcp: Plug,
  other: Wrench,
};

function CopyMicroButton(props: { text: string }) {
  const [copied, setCopied] = createSignal(false);
  let timer: ReturnType<typeof setTimeout> | undefined;

  const handleCopy = (event: MouseEvent) => {
    event.stopPropagation();
    void navigator.clipboard
      .writeText(props.text)
      .then(() => {
        setCopied(true);
        clearTimeout(timer);
        timer = setTimeout(() => setCopied(false), 1600);
      })
      .catch(() => {});
  };

  return (
    <button
      type="button"
      onClick={handleCopy}
      class="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[0.72rem] text-secondary transition-colors hover:bg-card hover:text-primary"
    >
      <Icon
        icon={copied() ? Check : Copy}
        size={11}
        class={copied() ? "text-success" : undefined}
      />
      <span>{copied() ? t("chat.copied") : t("chat.copy")}</span>
    </button>
  );
}

export function ToolStepRow(props: { step: TurnTraceToolStep }) {
  const navigate = useNavigate();
  const [expanded, setExpanded] = createSignal(false);
  const [nowMs, setNowMs] = createSignal(Date.now());

  const isRunning = () => props.step.status === "running";
  const isError = () => props.step.status === "failed" || props.step.status === "denied";

  createEffect(
    () => isRunning(),
    (running) => {
      if (!running) return;
      setNowMs(Date.now());
      const timer = setInterval(() => setNowMs(Date.now()), 500);
      return () => clearInterval(timer);
    },
  );

  const category = () => classifyTool(props.step.name);
  const isShell = () => category() === "shell";
  const isEdit = () => category() === "edit";
  const isRead = () => category() === "read";
  const isRenderUi = () => props.step.name === "render_ui";
  const isUiAction = () => props.step.name === "ui_action";

  const parsedSurface = createMemo(() =>
    isRenderUi() && props.step.result ? parseA2UiSurface(props.step.result) : null,
  );
  const parsedClientAction = createMemo(() =>
    isUiAction() && props.step.result ? parseClientAction(props.step.result) : null,
  );

  const stepIcon = (): IconNode => {
    if (isRenderUi()) return LayoutGrid;
    if (isUiAction()) return Sparkles;
    return CATEGORY_ICONS[category()];
  };

  const shellCommand = createMemo(() =>
    isShell() ? extractShellCommand(props.step.name, props.step.args) : "",
  );
  const shellParsed = createMemo(() =>
    isShell() && props.step.result ? parseShellOutput(props.step.result) : null,
  );
  const editDiff = createMemo(() =>
    isEdit() ? parseEditDiff(props.step.name, props.step.args, props.step.result) : null,
  );
  const filePath = createMemo(() =>
    isRead() || isEdit() ? extractToolFilePath(props.step.name, props.step.args) : null,
  );

  const preview = () => {
    const surface = parsedSurface();
    if (isRenderUi() && surface) {
      return surface.title ?? surface.surface_id;
    }
    const action = parsedClientAction();
    if (isUiAction() && action) {
      return describeClientAction(action);
    }
    if (isShell() && shellCommand()) return `$ ${shellCommand()}`;
    if (isEdit() && editDiff()?.path) return editDiff()?.path ?? "";
    if (isRead() && filePath()) return filePath() ?? "";
    return extractToolPreview(props.step.name, props.step.args);
  };

  const formattedInput = () => formatToolInput(props.step.name, props.step.args);
  const formattedOutput = () => (props.step.result ? formatToolOutput(props.step.result) : "");
  const hasDetails = () =>
    Boolean(formattedInput().text || formattedOutput() || (editDiff()?.lines.length ?? 0) > 0);

  const durationText = () => {
    const elapsed = stepElapsedMs(props.step, nowMs());
    return elapsed !== undefined ? formatDuration(elapsed) : "";
  };

  const iconTone = () => {
    if (isRunning()) return "text-accent";
    if (isError()) return "text-danger";
    if (props.step.status === "awaiting_approval" || props.step.status === "cancelled") {
      return "text-warning";
    }
    return "text-secondary/80 group-hover/row:text-primary";
  };

  const openFileInDrawer = (event: MouseEvent) => {
    event.stopPropagation();
    const path = filePath();
    const result = props.step.result;
    if (result?.trim()) {
      openArtifactInDrawer({
        language: path ? guessLanguageFromPath(path) : "text",
        text: result,
      });
    } else {
      openRightDrawer("files");
    }
  };

  const diffCopyText = () => {
    const diff = editDiff();
    if (!diff) return formattedInput().text;
    return diff.lines
      .map((line) => {
        if (line.kind === "add") return `+${line.text}`;
        if (line.kind === "del") return `-${line.text}`;
        if (line.kind === "hunk") return line.text;
        return ` ${line.text}`;
      })
      .join("\n");
  };

  return (
    <div class="min-w-0">
      <div class="flex min-w-0 items-center gap-1">
        <button
          type="button"
          disabled={!hasDetails()}
          aria-expanded={hasDetails() ? (expanded() ? "true" : "false") : undefined}
          onClick={() => {
            if (hasDetails()) setExpanded(!expanded());
          }}
          class={cx(
            "group/row flex min-w-0 flex-1 items-center gap-1.5 rounded-lg px-2 py-1 text-start text-[0.8125rem] transition-colors",
            hasDetails() ? "hover:bg-subtle/65" : "cursor-default disabled:opacity-100",
          )}
        >
          <Icon icon={stepIcon()} size={14} class={cx("shrink-0", iconTone())} />
          <span class="shrink-0 font-mono text-[0.78rem] font-medium text-primary/90">
            <bdi>{props.step.name}</bdi>
          </span>

          <Show when={preview()}>
            <span
              aria-hidden="true"
              class="mx-0.5 h-0.5 w-0.5 shrink-0 rounded-full bg-secondary/50"
            />
            <span
              class={cx(
                "min-w-0 flex-1 truncate font-mono text-[0.76rem]",
                isError() ? "text-danger/90" : "text-secondary/85",
              )}
            >
              <bdi>{preview()}</bdi>
            </span>
          </Show>

          <span class="ms-auto flex shrink-0 items-center gap-1.5 ps-2">
            {/* A2UI render_ui surface kind pill */}
            <Show when={isRenderUi() && parsedSurface()}>
              {(surface) => (
                <span class="rounded-full border border-accent/25 bg-accent/10 px-1.5 py-0.2 font-mono text-[0.68rem] font-medium text-accent">
                  {surface().kind}
                </span>
              )}
            </Show>

            {/* AG-UI client tool ui_action executed badge */}
            <Show when={isUiAction() && props.step.status === "succeeded"}>
              <span class="rounded-full border border-success/25 bg-success/10 px-1.5 py-0.2 text-[0.68rem] font-medium text-success">
                {t("chat.uiActionExecuted")}
              </span>
            </Show>

            {/* Shell exit code pill badge */}
            <Show
              when={
                isShell() &&
                props.step.status !== "running" &&
                shellParsed()?.exitCode !== null &&
                shellParsed()?.exitCode !== undefined
              }
            >
              {(() => {
                const code = () => shellParsed()?.exitCode ?? 0;
                const ok = () => code() === 0;
                return (
                  <span
                    class={cx(
                      "prx-tabular rounded-full border px-1.5 py-0.2 font-mono text-[0.68rem] font-medium",
                      ok()
                        ? "border-success/25 bg-success/10 text-success"
                        : "border-danger/25 bg-danger/10 text-danger",
                    )}
                  >
                    {t("chat.shellExit", { code: code() })}
                  </span>
                );
              })()}
            </Show>

            {/* File edit +N / -M delta badge */}
            <Show
              when={
                isEdit() &&
                editDiff() &&
                ((editDiff()?.added ?? 0) > 0 || (editDiff()?.removed ?? 0) > 0)
              }
            >
              <span class="prx-tabular inline-flex items-center gap-1 rounded-full bg-subtle px-1.5 py-0.2 font-mono text-[0.68rem] font-medium">
                <Show when={(editDiff()?.added ?? 0) > 0}>
                  <span class="text-success">+{editDiff()?.added}</span>
                </Show>
                <Show when={(editDiff()?.removed ?? 0) > 0}>
                  <span class="text-danger">-{editDiff()?.removed}</span>
                </Show>
              </span>
            </Show>

            <Show when={props.step.status === "running"}>
              <span class="inline-flex items-center gap-1.5 text-[0.72rem] text-accent">
                <span class="h-1.5 w-1.5 animate-pulse rounded-full bg-accent" />
                <Show when={durationText()}>
                  {(dur) => <span class="prx-tabular font-mono">{dur()}</span>}
                </Show>
              </span>
            </Show>

            <Show when={props.step.status === "succeeded"}>
              <span class="inline-flex items-center gap-1 text-[0.72rem] text-secondary/80">
                <Icon icon={Check} size={12} class="text-success" />
                <Show when={durationText()}>
                  {(dur) => <span class="prx-tabular font-mono">{dur()}</span>}
                </Show>
              </span>
            </Show>

            <Show when={props.step.status === "failed"}>
              <span class="inline-flex items-center gap-1 text-[0.72rem] text-danger">
                <Icon icon={X} size={12} />
                <span>{t("chat.stepFailed")}</span>
                <Show when={durationText()}>
                  {(dur) => <span class="prx-tabular font-mono opacity-80">{dur()}</span>}
                </Show>
              </span>
            </Show>

            <Show when={props.step.status === "denied"}>
              <span class="inline-flex items-center gap-1 text-[0.72rem] text-danger">
                <Icon icon={Ban} size={12} />
                <span>{t("chat.stepDenied")}</span>
              </span>
            </Show>

            <Show when={props.step.status === "cancelled"}>
              <span class="inline-flex items-center gap-1 text-[0.72rem] text-warning">
                <Icon icon={Ban} size={12} />
                <span>{t("chat.stepCancelled")}</span>
              </span>
            </Show>

            <Show when={hasDetails()}>
              <span
                class="prx-chevron inline-flex text-secondary/65 group-hover/row:text-primary"
                data-open={expanded() ? "true" : "false"}
              >
                <Icon icon={ChevronDown} size={13} />
              </span>
            </Show>
          </span>
        </button>

        {/* Quick Open in Files action for File Read steps */}
        <Show when={isRead() && filePath()}>
          <button
            type="button"
            title={t("chat.openInFiles")}
            aria-label={t("chat.openInFiles")}
            onClick={openFileInDrawer}
            class="inline-flex shrink-0 items-center gap-1 rounded-lg px-2 py-1 text-[0.72rem] font-medium text-secondary transition-colors hover:bg-subtle hover:text-primary"
          >
            <Icon icon={FolderOpen} size={12} />
            <span class="hidden sm:inline">{t("chat.openInFiles")}</span>
          </button>
        </Show>

        <Show when={props.step.status === "awaiting_approval"}>
          <a
            href="/approvals"
            onClick={(event) => {
              event.preventDefault();
              navigate("/approvals");
            }}
            class="inline-flex shrink-0 items-center gap-1 rounded-full border border-warning/30 bg-warning/10 px-2 py-0.5 text-[0.72rem] font-medium text-warning transition-colors hover:bg-warning/18"
          >
            <Icon icon={ShieldAlert} size={12} />
            <span>{t("chat.awaitingApproval")}</span>
          </a>
        </Show>
      </div>

      <Show when={expanded() && hasDetails()}>
        {/* Specialized Shell / Terminal expanded card */}
        <Show
          when={isShell()}
          fallback={
            /* Specialized File Edit / Diff expanded card */
            <Show
              when={isEdit() && (editDiff()?.lines.length ?? 0) > 0}
              fallback={
                /* Standard / File Read expanded card */
                <div class="ms-3.5 mt-1.5 mb-2 grid gap-2.5 rounded-xl border border-line bg-subtle/45 p-3">
                  <Show when={formattedInput().text}>
                    <div class="grid min-w-0 gap-1">
                      <div class="flex items-center justify-between gap-2">
                        <span class="text-[0.72rem] font-medium uppercase tracking-wide text-secondary">
                          {t("chat.stepInput")}
                        </span>
                        <CopyMicroButton text={formattedInput().text} />
                      </div>
                      <pre class="max-h-48 overflow-auto rounded-lg border border-line/70 bg-card/85 px-3 py-2 text-[0.77rem] leading-relaxed whitespace-pre-wrap break-words text-primary/90">
                        <code>{formattedInput().text}</code>
                      </pre>
                    </div>
                  </Show>

                  <Show when={formattedOutput()}>
                    <div class="grid min-w-0 gap-1">
                      <div class="flex items-center justify-between gap-2">
                        <span
                          class={cx(
                            "text-[0.72rem] font-medium uppercase tracking-wide",
                            isError() ? "text-danger" : "text-secondary",
                          )}
                        >
                          {t("chat.stepOutput")}
                        </span>
                        <div class="flex items-center gap-1">
                          <Show when={isRead() && filePath()}>
                            <button
                              type="button"
                              onClick={openFileInDrawer}
                              class="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[0.72rem] text-secondary transition-colors hover:bg-card hover:text-primary"
                            >
                              <Icon icon={FolderOpen} size={11} />
                              <span>{t("chat.openInFiles")}</span>
                            </button>
                          </Show>
                          <CopyMicroButton text={formattedOutput()} />
                        </div>
                      </div>
                      <pre
                        class={cx(
                          "max-h-64 overflow-auto rounded-lg border px-3 py-2 text-[0.77rem] leading-relaxed whitespace-pre-wrap break-words",
                          isError()
                            ? "border-danger/30 bg-danger/5 text-danger"
                            : "border-line/70 bg-card/85 text-secondary",
                        )}
                      >
                        <code>{formattedOutput()}</code>
                      </pre>
                    </div>
                  </Show>
                </div>
              }
            >
              <div class="ms-3.5 mt-1.5 mb-2 grid gap-2 rounded-xl border border-line bg-subtle/45 p-3">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="flex min-w-0 items-center gap-2">
                    <Show when={editDiff()?.path}>
                      {(p) => (
                        <span class="truncate font-mono text-[0.75rem] font-medium text-primary">
                          <bdi>{p()}</bdi>
                        </span>
                      )}
                    </Show>
                    <span class="prx-tabular inline-flex items-center gap-1.5 font-mono text-[0.72rem]">
                      <Show when={(editDiff()?.added ?? 0) > 0}>
                        <span class="text-success">+{editDiff()?.added}</span>
                      </Show>
                      <Show when={(editDiff()?.removed ?? 0) > 0}>
                        <span class="text-danger">-{editDiff()?.removed}</span>
                      </Show>
                    </span>
                  </div>
                  <CopyMicroButton text={diffCopyText()} />
                </div>

                <div class="max-h-72 overflow-auto rounded-lg border border-line/70 bg-card/90 py-1 font-mono text-[0.76rem] leading-relaxed">
                  <For each={editDiff()?.lines ?? []}>
                    {(line) => (
                      <div
                        class={cx(
                          "prx-tabular flex min-w-0 px-2.5 py-0.5 whitespace-pre-wrap break-words",
                          line.kind === "add" && "bg-success/10 text-success",
                          line.kind === "del" && "bg-danger/10 text-danger",
                          line.kind === "hunk" && "bg-subtle/80 font-medium text-secondary",
                          line.kind === "context" && "text-secondary/85",
                        )}
                      >
                        <span class="me-2 inline-block w-3 shrink-0 select-none opacity-75">
                          {line.kind === "add"
                            ? "+"
                            : line.kind === "del"
                              ? "-"
                              : line.kind === "hunk"
                                ? "@"
                                : " "}
                        </span>
                        <span class="min-w-0 flex-1">{line.text}</span>
                      </div>
                    )}
                  </For>
                </div>

                <Show when={formattedOutput() && isError()}>
                  <pre class="max-h-40 overflow-auto rounded-lg border border-danger/30 bg-danger/5 px-3 py-2 text-[0.76rem] leading-relaxed whitespace-pre-wrap break-words text-danger">
                    <code>{formattedOutput()}</code>
                  </pre>
                </Show>
              </div>
            </Show>
          }
        >
          <div class="prx-terminal-block ms-3.5 mt-1.5 mb-2 grid gap-2 rounded-xl border border-line p-3">
            <Show when={shellCommand() || formattedInput().text}>
              <div class="flex items-start justify-between gap-2 border-b border-line/65 pb-2">
                <pre class="min-w-0 flex-1 overflow-x-auto font-mono text-[0.77rem] leading-relaxed whitespace-pre-wrap break-words text-primary">
                  <code>
                    <span class="me-1.5 select-none text-accent">$</span>
                    {shellCommand() || formattedInput().text}
                  </code>
                </pre>
                <CopyMicroButton text={shellCommand() || formattedInput().text} />
              </div>
            </Show>

            <Show
              when={shellParsed()?.parsed}
              fallback={
                <Show when={formattedOutput()}>
                  <div class="grid min-w-0 gap-1">
                    <div class="flex items-center justify-between gap-2">
                      <span class="text-[0.7rem] font-medium uppercase tracking-wide text-secondary">
                        {t("chat.stepOutput")}
                      </span>
                      <CopyMicroButton text={formattedOutput()} />
                    </div>
                    <pre
                      class={cx(
                        "max-h-64 overflow-auto rounded-lg border px-3 py-2 font-mono text-[0.76rem] leading-relaxed whitespace-pre-wrap break-words",
                        isError()
                          ? "border-danger/30 bg-danger/8 text-danger"
                          : "border-line/60 bg-card/75 text-secondary",
                      )}
                    >
                      <code>{formattedOutput()}</code>
                    </pre>
                  </div>
                </Show>
              }
            >
              <Show when={shellParsed()?.stdout}>
                {(out) => (
                  <div class="grid min-w-0 gap-1">
                    <div class="flex items-center justify-between gap-2">
                      <span class="font-mono text-[0.68rem] uppercase tracking-wide text-secondary/80">
                        {t("chat.shellStdout")}
                      </span>
                      <CopyMicroButton text={out()} />
                    </div>
                    <pre class="max-h-64 overflow-auto rounded-lg border border-line/60 bg-card/75 px-3 py-2 font-mono text-[0.76rem] leading-relaxed whitespace-pre-wrap break-words text-primary/90">
                      <code>{out()}</code>
                    </pre>
                  </div>
                )}
              </Show>

              <Show when={shellParsed()?.stderr}>
                {(errText) => (
                  <div class="grid min-w-0 gap-1">
                    <div class="flex items-center justify-between gap-2">
                      <span class="font-mono text-[0.68rem] uppercase tracking-wide text-danger">
                        {t("chat.shellStderr")}
                      </span>
                      <CopyMicroButton text={errText()} />
                    </div>
                    <pre class="max-h-56 overflow-auto rounded-lg border border-danger/30 bg-danger/8 px-3 py-2 font-mono text-[0.76rem] leading-relaxed whitespace-pre-wrap break-words text-danger">
                      <code>{errText()}</code>
                    </pre>
                  </div>
                )}
              </Show>
            </Show>
          </div>
        </Show>
      </Show>
    </div>
  );
}

export function RetryStepRow(props: { step: TurnTraceRetryStep }) {
  const wait = () =>
    typeof props.step.wait_ms === "number" && props.step.wait_ms > 0
      ? formatDuration(props.step.wait_ms)
      : "";

  return (
    <div class="flex min-w-0 items-center gap-1.5 rounded-lg px-2 py-1 text-[0.78rem] text-warning">
      <Icon icon={RotateCw} size={13} class="shrink-0" />
      <span class="min-w-0 truncate">
        {t("chat.stepRetry", {
          attempt: props.step.attempt,
          reason: props.step.retry_class,
        })}
      </span>
      <Show when={wait()}>
        {(w) => (
          <span class="prx-tabular ms-auto shrink-0 font-mono text-[0.72rem] opacity-80">
            {w()}
          </span>
        )}
      </Show>
    </div>
  );
}

export function CompactionStepRow(props: { step: TurnTraceCompactionStep }) {
  return (
    <div class="flex min-w-0 items-center gap-1.5 rounded-lg px-2 py-1 text-[0.78rem] text-secondary">
      <Icon icon={Layers} size={13} class="shrink-0 text-secondary/80" />
      <span class="min-w-0 truncate">
        {t("chat.stepCompaction", {
          turnsBefore: props.step.turns_before,
          turnsAfter: props.step.turns_after,
          tokensBefore: formatCompactTokens(props.step.tokens_before),
          tokensAfter: formatCompactTokens(props.step.tokens_after),
        })}
      </span>
    </div>
  );
}
