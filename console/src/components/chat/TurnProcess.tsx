import {
  Activity,
  AlertTriangle,
  Ban,
  Check,
  ChevronDown,
  Maximize2,
  Minimize2,
  ShieldAlert,
  Sparkles,
  X,
} from "lucide";
import { createEffect, createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import { post } from "../../lib/api";
import {
  type ChatDetailLevel,
  extractToolPreview,
  formatDuration,
  parseTimestampMs,
  splitTurnSteps,
  type TurnTrace,
  type TurnTraceStep,
  traceElapsedMs,
} from "../../lib/chatTrace";
import { cx } from "../../lib/cx";
import { Icon } from "../ui/icon";
import { toast } from "../ui/toast";
import { type Artifact, MarkdownAst } from "./MarkdownAst";
import { ReasoningRow } from "./ReasoningRow";
import { CompactionStepRow, RetryStepRow, ToolStepRow } from "./ToolStepRow";

function ProcessStepList(props: {
  steps: TurnTraceStep[];
  live: boolean;
  detailLevel: ChatDetailLevel;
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
                  detailLevel={props.detailLevel}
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

function InlineApprovalCard(props: {
  sessionId: string;
  decisionId: string;
  toolStep?: Extract<TurnTraceStep, { kind: "tool" }>;
  onResolved?: () => void;
}) {
  const [submitting, setSubmitting] = createSignal(false);
  const [resolution, setResolution] = createSignal<"approved" | "denied" | null>(null);

  const decide = async (approved: boolean) => {
    if (submitting() || resolution() !== null) return;
    const sessionId = props.sessionId;
    const decisionId = props.decisionId;
    setSubmitting(true);
    try {
      await post(
        `/api/sessions/${encodeURIComponent(sessionId)}/approvals/${encodeURIComponent(decisionId)}`,
        { approved },
      );
      setResolution(approved ? "approved" : "denied");
      props.onResolved?.();
    } catch (cause) {
      toast(describeError(cause), "danger");
    } finally {
      setSubmitting(false);
    }
  };

  const toolPreview = () =>
    props.toolStep ? extractToolPreview(props.toolStep.name, props.toolStep.args) : "";

  return (
    <section
      aria-label={t("chat.approvalRequired")}
      class="mt-2 flex flex-col gap-2.5 rounded-xl border border-warning/35 bg-warning/8 p-3 text-[0.8125rem]"
    >
      <div class="flex items-start gap-2">
        <Icon icon={ShieldAlert} size={16} class="mt-0.5 shrink-0 text-warning" />
        <div class="min-w-0 flex-1">
          <p class="font-medium text-primary">{t("chat.approvalRequired")}</p>
          <Show when={props.toolStep}>
            {(step) => (
              <p class="mt-0.5 truncate font-mono text-[0.75rem] text-secondary">
                <bdi>{step().name}</bdi>
                <Show when={toolPreview()}>
                  {" · "}
                  <bdi>{toolPreview()}</bdi>
                </Show>
              </p>
            )}
          </Show>
        </div>
      </div>

      <Show
        when={resolution() === null}
        fallback={
          <div class="flex items-center gap-1.5 text-[0.78rem] font-medium">
            <Icon
              icon={resolution() === "approved" ? Check : X}
              size={14}
              class={resolution() === "approved" ? "text-success" : "text-danger"}
            />
            <span class={resolution() === "approved" ? "text-success" : "text-danger"}>
              {resolution() === "approved" ? t("chat.approvalApproved") : t("chat.approvalDenied")}
            </span>
          </div>
        }
      >
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={submitting()}
            onClick={() => void decide(true)}
            class="prx-button prx-button-primary min-h-8 px-3 py-1 text-[0.78rem]"
          >
            <Icon icon={Check} size={13} />
            <span>{t("control.approve")}</span>
          </button>
          <button
            type="button"
            disabled={submitting()}
            onClick={() => void decide(false)}
            class="prx-button prx-button-danger min-h-8 px-3 py-1 text-[0.78rem]"
          >
            <Icon icon={X} size={13} />
            <span>{t("control.deny")}</span>
          </button>
        </div>
      </Show>
    </section>
  );
}

export function TurnProcess(props: {
  trace: TurnTrace;
  live: boolean;
  detailLevel?: ChatDetailLevel;
  isLatestSettled?: boolean;
  sessionId?: string;
  onApprovalResolved?: () => void;
  onArtifact: (artifact: Artifact) => void;
}) {
  const detail = () => props.detailLevel ?? "standard";
  const [userOpen, setUserOpen] = createSignal<boolean | null>(null);
  const [fullHeight, setFullHeight] = createSignal(false);
  const [isOverflowing, setIsOverflowing] = createSignal(false);
  const [nowMs, setNowMs] = createSignal(Date.now());
  let bodyEl: HTMLDivElement | undefined;

  // Reset manual open override when switching between live/settled or changing detail mode.
  createEffect(
    () => [props.live, detail()] as const,
    () => {
      setUserOpen(null);
    },
  );

  // Live timer for running header elapsed time.
  createEffect(
    () => props.live,
    (isLive) => {
      if (!isLive) return;
      setNowMs(Date.now());
      const timer = setInterval(() => setNowMs(Date.now()), 1000);
      return () => clearInterval(timer);
    },
  );

  const open = () => {
    const manual = userOpen();
    if (manual !== null) return manual;
    if (props.live) return detail() !== "compact";
    return detail() === "detailed" && Boolean(props.isLatestSettled);
  };

  const processSteps = () => splitTurnSteps(props.trace).processSteps;
  const reasoningCount = () => processSteps().filter((s) => s.kind === "reasoning").length;
  const toolSteps = () =>
    processSteps().filter((s): s is Extract<TurnTraceStep, { kind: "tool" }> => s.kind === "tool");

  const pendingApprovalTool = () => toolSteps().find((s) => s.status === "awaiting_approval");
  const showInlineApproval = () =>
    Boolean(
      props.sessionId &&
        props.trace.decision_id &&
        (props.trace.status === "awaiting_approval" || pendingApprovalTool()),
    );

  // Measure overflow so we only show the Expand/Fit zoom toggle when steps actually exceed the scroll cap.
  createEffect(
    () => [open(), processSteps().length, fullHeight()] as const,
    () => {
      if (!open()) {
        setIsOverflowing(false);
        return;
      }
      requestAnimationFrame(() => {
        if (!bodyEl) return;
        setIsOverflowing(bodyEl.scrollHeight > bodyEl.clientHeight + 10);
      });
    },
  );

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
    const ms = traceElapsedMs(props.trace, props.live ? nowMs() : undefined);
    return ms !== undefined && ms > 0 ? formatDuration(ms) : "";
  };

  const liveHeaderLabel = () => {
    const steps = processSteps();
    for (let i = steps.length - 1; i >= 0; i--) {
      const step = steps[i];
      if (!step) continue;
      if (step.kind === "tool" && step.status === "running") {
        return `${step.name} · ${t("chat.statsSteps", { count: steps.length })}`;
      }
      if (step.kind === "reasoning" && step.status === "running") {
        return `${t("chat.thinking")} · ${t("chat.statsSteps", { count: steps.length })}`;
      }
    }
    return t("chat.processLive", { count: steps.length });
  };

  const headerLabel = () => {
    if (props.live) return liveHeaderLabel();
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
    showInlineApproval() ||
    props.trace.status === "failed" ||
    props.trace.status === "cancelled" ||
    props.trace.status === "awaiting_approval";

  const showZoomToggle = () => open() && (isOverflowing() || fullHeight());

  return (
    <Show
      when={props.live ? processSteps().length > 0 || showInlineApproval() : hasVisibleContent()}
    >
      <div class="mb-3.5 min-w-0">
        <div class="flex min-w-0 items-center gap-1 border-b border-line/65 pb-2">
          <button
            type="button"
            aria-expanded={open() ? "true" : "false"}
            onClick={() => setUserOpen(!open())}
            class="group/proc flex min-w-0 flex-1 items-center gap-2 text-start text-[0.8125rem] text-secondary transition-colors hover:text-primary"
          >
            <Show
              when={props.live}
              fallback={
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
              }
            >
              <span class="prx-running-dot ms-0.5 shrink-0" aria-hidden="true" />
            </Show>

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

          <Show when={showZoomToggle()}>
            <button
              type="button"
              title={fullHeight() ? t("chat.fitHeight") : t("chat.expandHeight")}
              aria-label={fullHeight() ? t("chat.fitHeight") : t("chat.expandHeight")}
              onClick={() => setFullHeight(!fullHeight())}
              class="inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 text-[0.7rem] font-medium text-secondary/80 transition-colors hover:bg-subtle hover:text-primary"
            >
              <Icon icon={fullHeight() ? Minimize2 : Maximize2} size={11} />
              <span class="hidden sm:inline">
                {fullHeight() ? t("chat.fitHeight") : t("chat.expandHeight")}
              </span>
            </button>
          </Show>
        </div>

        <Show when={open()}>
          <div
            ref={bodyEl}
            class={cx(
              "mt-2 grid gap-2 border-b border-line/45 pb-3",
              !fullHeight() && "prx-process-scroll max-h-[min(400px,50vh)] overflow-y-auto pe-1",
            )}
          >
            <Show when={processSteps().length > 0}>
              <ProcessStepList
                steps={processSteps()}
                live={props.live}
                detailLevel={detail()}
                onArtifact={props.onArtifact}
              />
            </Show>
            <Show when={props.trace.error && !props.live}>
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

        <Show when={showInlineApproval()}>
          <InlineApprovalCard
            sessionId={props.sessionId ?? ""}
            decisionId={props.trace.decision_id ?? ""}
            toolStep={pendingApprovalTool()}
            onResolved={props.onApprovalResolved}
          />
        </Show>
      </div>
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
