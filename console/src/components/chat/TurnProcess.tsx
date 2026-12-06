import { Activity, AlertTriangle, Ban, ChevronDown, ShieldAlert, Sparkles } from "lucide";
import { createEffect, createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import {
  formatDuration,
  parseTimestampMs,
  splitTurnSteps,
  type TurnTrace,
  type TurnTraceStep,
  traceElapsedMs,
} from "../../lib/chatTrace";
import { cx } from "../../lib/cx";
import { Icon } from "../ui/icon";
import { type Artifact, MarkdownAst } from "./MarkdownAst";
import { ReasoningRow } from "./ReasoningRow";
import { CompactionStepRow, RetryStepRow, ToolStepRow } from "./ToolStepRow";

function ProcessStepList(props: {
  steps: TurnTraceStep[];
  live: boolean;
  onArtifact: (artifact: Artifact) => void;
}) {
  return (
    <div class="grid gap-1">
      <For each={props.steps} keyed={(step) => step.id}>
        {(step) => {
          const current = step;
          return (
            <>
              <Show when={current().kind === "reasoning"}>
                <ReasoningRow
                  step={current() as Extract<TurnTraceStep, { kind: "reasoning" }>}
                  live={props.live}
                  onArtifact={props.onArtifact}
                />
              </Show>
              <Show when={current().kind === "tool"}>
                <ToolStepRow step={current() as Extract<TurnTraceStep, { kind: "tool" }>} />
              </Show>
              <Show when={current().kind === "retry"}>
                <RetryStepRow step={current() as Extract<TurnTraceStep, { kind: "retry" }>} />
              </Show>
              <Show when={current().kind === "compaction"}>
                <CompactionStepRow
                  step={current() as Extract<TurnTraceStep, { kind: "compaction" }>}
                />
              </Show>
              <Show when={current().kind === "text"}>
                <div class="ms-3.5 my-1 border-s-2 border-line/70 ps-3.5 text-[0.86rem] leading-relaxed text-secondary">
                  <MarkdownAst
                    text={(current() as Extract<TurnTraceStep, { kind: "text" }>).text}
                    onArtifact={props.onArtifact}
                  />
                </div>
              </Show>
            </>
          );
        }}
      </For>
    </div>
  );
}

export function TurnProcess(props: {
  trace: TurnTrace;
  live: boolean;
  onArtifact: (artifact: Artifact) => void;
}) {
  const [open, setOpen] = createSignal(false);

  const processSteps = () => splitTurnSteps(props.trace).processSteps;
  const reasoningCount = () => processSteps().filter((s) => s.kind === "reasoning").length;
  const toolSteps = () =>
    processSteps().filter((s): s is Extract<TurnTraceStep, { kind: "tool" }> => s.kind === "tool");

  const summaryChips = () => {
    const chips: string[] = [];
    if (reasoningCount() > 0) chips.push(t("chat.thoughtFor"));
    const counts = new Map<string, number>();
    for (const step of toolSteps()) {
      counts.set(step.name, (counts.get(step.name) ?? 0) + 1);
    }
    let added = 0;
    for (const [name, count] of counts.entries()) {
      if (added >= 3) break;
      chips.push(count > 1 ? `${name} ×${count}` : name);
      added += 1;
    }
    return chips;
  };

  const durationText = () => {
    const ms = traceElapsedMs(props.trace);
    return ms !== undefined && ms > 0 ? formatDuration(ms) : "";
  };

  const headerLabel = () => {
    const tools = toolSteps().length;
    const hasReasoning = reasoningCount() > 0;
    const status = props.trace.status;
    if (status === "failed") {
      return tools > 0 ? t("chat.processFailedSteps", { count: tools }) : t("chat.processFailed");
    }
    if (status === "cancelled") {
      return tools > 0 ? t("chat.processStoppedSteps", { count: tools }) : t("chat.processStopped");
    }
    if (status === "awaiting_approval") {
      return t("chat.awaitingApproval");
    }
    if (hasReasoning && tools > 0) {
      return t("chat.processThoughtAndSteps", { count: tools });
    }
    if (tools > 0) {
      return t("chat.processRanSteps", { count: tools });
    }
    if (hasReasoning) {
      return t("chat.processThoughtOnly");
    }
    return t("chat.processCompleted");
  };

  const headerIcon = () => {
    if (props.trace.status === "failed") return AlertTriangle;
    if (props.trace.status === "cancelled") return Ban;
    if (props.trace.status === "awaiting_approval") return ShieldAlert;
    if (toolSteps().length > 0) return Activity;
    return Sparkles;
  };

  const hasVisibleContent = () =>
    processSteps().length > 0 ||
    Boolean(props.trace.error) ||
    props.trace.status === "failed" ||
    props.trace.status === "cancelled" ||
    props.trace.status === "awaiting_approval";

  return (
    <Show when={props.live ? processSteps().length > 0 : hasVisibleContent()}>
      <Show
        when={!props.live}
        fallback={
          <div class="mb-3 grid gap-1">
            <ProcessStepList steps={processSteps()} live={true} onArtifact={props.onArtifact} />
          </div>
        }
      >
        <div class="mb-3.5 min-w-0">
          <button
            type="button"
            aria-expanded={open() ? "true" : "false"}
            onClick={() => setOpen(!open())}
            class="group/proc flex w-full min-w-0 items-center gap-2 border-b border-line/65 pb-2 text-start text-[0.8125rem] text-secondary transition-colors hover:text-primary"
          >
            <Icon
              icon={headerIcon()}
              size={14}
              class={cx(
                "shrink-0",
                props.trace.status === "failed" && "text-danger",
                (props.trace.status === "cancelled" ||
                  props.trace.status === "awaiting_approval") &&
                  "text-warning",
              )}
            />
            <span class="min-w-0 truncate font-medium">
              {headerLabel()}
              <Show when={durationText()}>
                {(dur) => (
                  <>
                    {" · "}
                    <span class="prx-tabular font-mono text-[0.76rem] font-normal text-secondary/80">
                      {dur()}
                    </span>
                  </>
                )}
              </Show>
            </span>

            <Show when={!open() && summaryChips().length > 0}>
              <span class="ms-1 hidden shrink-0 items-center gap-1 sm:inline-flex">
                <For each={summaryChips()}>
                  {(chip) => (
                    <span class="rounded-md bg-subtle/85 px-1.5 py-0.5 font-mono text-[0.68rem] text-secondary/85">
                      <bdi>{chip}</bdi>
                    </span>
                  )}
                </For>
              </span>
            </Show>

            <span
              class="prx-chevron ms-auto inline-flex shrink-0 text-secondary/65 group-hover/proc:text-primary"
              data-open={open() ? "true" : "false"}
            >
              <Icon icon={ChevronDown} size={14} />
            </span>
          </button>

          <Show when={open()}>
            <div class="mt-2.5 grid gap-2 border-b border-line/45 pb-3">
              <Show when={processSteps().length > 0}>
                <ProcessStepList
                  steps={processSteps()}
                  live={false}
                  onArtifact={props.onArtifact}
                />
              </Show>
              <Show when={props.trace.error}>
                {(err) => (
                  <p
                    role="alert"
                    class="rounded-lg border border-danger/25 bg-danger/8 px-3 py-2 font-mono text-[0.78rem] text-danger"
                  >
                    {err()}
                  </p>
                )}
              </Show>
            </div>
          </Show>
        </div>
      </Show>
    </Show>
  );
}

export function RunningStatusRow(props: {
  startedAt?: string | null;
  trace?: TurnTrace | null;
  fallbackTool?: string | null;
}) {
  const [mountTime] = createSignal(Date.now());
  const [nowMs, setNowMs] = createSignal(Date.now());

  createEffect(
    () => props.startedAt ?? null,
    () => {
      setNowMs(Date.now());
      const timer = setInterval(() => setNowMs(Date.now()), 1000);
      return () => clearInterval(timer);
    },
  );

  const elapsed = () => {
    const start = parseTimestampMs(props.startedAt) ?? mountTime();
    return formatDuration(Math.max(1000, nowMs() - start));
  };

  const statusLabel = () => {
    const steps = props.trace?.steps ?? [];
    for (let i = steps.length - 1; i >= 0; i--) {
      const step = steps[i];
      if (!step) continue;
      if (step.kind === "tool" && step.status === "running") {
        return t("chat.runningTool", { tool: step.name, duration: elapsed() });
      }
      if (step.kind === "reasoning" && step.status === "running") {
        return t("chat.runningThinking", { duration: elapsed() });
      }
    }
    if (props.fallbackTool) {
      return t("chat.runningTool", { tool: props.fallbackTool, duration: elapsed() });
    }
    return t("chat.runningWorking", { duration: elapsed() });
  };

  return (
    <div
      role="status"
      aria-live="polite"
      class="mt-2 flex items-center gap-2.5 border-t border-line/60 pt-2.5 text-[0.8125rem] select-none"
    >
      <span class="prx-running-dot shrink-0" aria-hidden="true" />
      <span class="prx-shimmer-text prx-tabular truncate font-medium">{statusLabel()}</span>
    </div>
  );
}
