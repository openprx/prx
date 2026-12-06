import { useNavigate } from "@solidjs/router";
import {
  Ban,
  Bot,
  Check,
  ChevronDown,
  Copy,
  Database,
  FileText,
  Globe,
  type IconNode,
  Layers,
  Pencil,
  Plug,
  RotateCw,
  Search,
  ShieldAlert,
  Terminal,
  Wrench,
  X,
} from "lucide";
import { createEffect, createSignal, Show } from "solid-js";
import { t } from "../../i18n";
import {
  classifyTool,
  extractToolPreview,
  formatCompactTokens,
  formatDuration,
  formatToolInput,
  formatToolOutput,
  stepElapsedMs,
  type ToolCategory,
  type TurnTraceCompactionStep,
  type TurnTraceRetryStep,
  type TurnTraceToolStep,
} from "../../lib/chatTrace";
import { cx } from "../../lib/cx";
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
  const preview = () => extractToolPreview(props.step.name, props.step.args);
  const formattedInput = () => formatToolInput(props.step.name, props.step.args);
  const formattedOutput = () => (props.step.result ? formatToolOutput(props.step.result) : "");
  const hasDetails = () => Boolean(formattedInput().text || formattedOutput());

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
          <Icon icon={CATEGORY_ICONS[category()]} size={14} class={cx("shrink-0", iconTone())} />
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
                <CopyMicroButton text={formattedOutput()} />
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
