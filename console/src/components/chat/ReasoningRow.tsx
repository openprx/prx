import { Brain, ChevronDown } from "lucide";
import { createEffect, createSignal, Show } from "solid-js";
import { t } from "../../i18n";
import {
  type ChatDetailLevel,
  firstNonEmptyLine,
  formatDuration,
  latestCompletedParagraphFirstLine,
  stepElapsedMs,
  type TurnTraceReasoningStep,
} from "../../lib/chatTrace";
import { cx } from "../../lib/cx";
import { Icon } from "../ui/icon";
import { type Artifact, MarkdownAst } from "./MarkdownAst";

export function ReasoningRow(props: {
  step: TurnTraceReasoningStep;
  live?: boolean;
  detailLevel?: ChatDetailLevel;
  onArtifact: (artifact: Artifact) => void;
}) {
  const isRunning = () => props.step.status === "running";
  const [userExpanded, setUserExpanded] = createSignal<boolean | null>(null);
  const [nowMs, setNowMs] = createSignal(Date.now());

  createEffect(
    () => isRunning(),
    (running) => {
      if (!running) return;
      setNowMs(Date.now());
      const timer = setInterval(() => setNowMs(Date.now()), 1000);
      return () => clearInterval(timer);
    },
  );

  // When a live reasoning block settles, return to default collapsed unless opened after settling.
  createEffect(
    () => isRunning(),
    (running, prev) => {
      if (prev === true && !running) {
        setUserExpanded(null);
      }
    },
  );

  const expanded = () => {
    const manual = userExpanded();
    if (manual !== null) return manual;
    return Boolean(props.live && isRunning() && props.detailLevel !== "compact");
  };

  const preview = () => {
    const text = props.step.text;
    if (!text.trim()) return "";
    return isRunning() ? latestCompletedParagraphFirstLine(text) : firstNonEmptyLine(text);
  };

  const durationText = () => {
    const elapsed = stepElapsedMs(props.step, nowMs());
    return elapsed !== undefined && elapsed > 0 ? formatDuration(elapsed) : "";
  };

  return (
    <div class="min-w-0">
      <button
        type="button"
        aria-expanded={expanded() ? "true" : "false"}
        onClick={() => setUserExpanded(!expanded())}
        class="group/row flex w-full min-w-0 items-center gap-1.5 rounded-lg px-2 py-1 text-start text-[0.8125rem] text-secondary transition-colors hover:bg-subtle/65 hover:text-primary"
      >
        <Icon
          icon={Brain}
          size={14}
          class={cx(
            "shrink-0 transition-colors",
            isRunning()
              ? "animate-pulse text-accent"
              : "text-secondary/80 group-hover/row:text-primary",
          )}
        />
        <span class="shrink-0 font-medium text-primary/85">{t("chat.thinking")}</span>

        <Show when={!expanded() && preview()}>
          <span aria-hidden="true" class="mx-1 h-0.5 w-0.5 shrink-0 rounded-full bg-secondary/50" />
          <span
            class={cx(
              "min-w-0 flex-1 truncate text-[0.79rem] text-secondary/85",
              isRunning() && "prx-stream-fade prx-shimmer-text",
            )}
          >
            <bdi>{preview()}</bdi>
          </span>
        </Show>

        <span class="ms-auto flex shrink-0 items-center gap-1.5 ps-2">
          <Show when={durationText()}>
            {(dur) => (
              <span class="prx-tabular font-mono text-[0.72rem] text-secondary/75">{dur()}</span>
            )}
          </Show>
          <span
            class="prx-chevron inline-flex text-secondary/65 group-hover/row:text-primary"
            data-open={expanded() ? "true" : "false"}
          >
            <Icon icon={ChevronDown} size={13} />
          </span>
        </span>
      </button>

      <Show when={!expanded() && props.detailLevel === "detailed" && preview()}>
        <p class="ms-7 me-2 mt-0.5 line-clamp-2 text-[0.76rem] leading-snug text-secondary/75">
          <bdi>{preview()}</bdi>
        </p>
      </Show>

      <Show when={expanded()}>
        <div class="ms-3.5 mt-1 mb-2 border-s-2 border-line/80 ps-4 text-[0.84rem] leading-relaxed text-secondary">
          <Show
            when={props.step.text.trim()}
            fallback={<p class="prx-shimmer-text text-[0.8125rem] italic">{t("chat.thinking")}…</p>}
          >
            <MarkdownAst text={props.step.text} onArtifact={props.onArtifact} />
          </Show>
        </div>
      </Show>
    </div>
  );
}
