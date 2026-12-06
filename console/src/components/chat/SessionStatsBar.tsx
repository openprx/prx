import { Database, MessageSquare, Wrench } from "lucide";
import { Show } from "solid-js";
import { t } from "../../i18n";
import {
  type ContextMeterSnapshot,
  formatCompactTokens,
  summarizeSessionTraces,
  type TurnTrace,
} from "../../lib/chatTrace";
import { Icon } from "../ui/icon";
import { ContextMeter } from "./ContextMeter";

export function SessionStatsBar(props: {
  traces: TurnTrace[];
  activeTrace: TurnTrace | null;
  context?: ContextMeterSnapshot | null;
  onCompact?: () => void;
  busy?: boolean;
}) {
  const stats = () => summarizeSessionTraces(props.traces, props.activeTrace);
  const hasContext = () => Boolean(props.context && props.context.context_window > 0);

  return (
    <Show when={stats().turns > 0 || hasContext()}>
      <div class="mx-auto flex w-full max-w-[var(--prx-chat-width,780px)] flex-wrap items-center gap-x-3.5 gap-y-1 px-5 pb-1 text-[0.72rem] text-secondary/80 sm:px-9">
        <Show when={stats().turns > 0}>
          <span class="prx-tabular inline-flex items-center gap-1">
            <Icon icon={MessageSquare} size={11} class="opacity-75" />
            <span>{t("chat.statsTurns", { count: stats().turns })}</span>
          </span>
        </Show>

        <Show when={stats().toolSteps > 0}>
          <span class="prx-tabular inline-flex items-center gap-1">
            <Icon icon={Wrench} size={11} class="opacity-75" />
            <span>{t("chat.statsSteps", { count: stats().toolSteps })}</span>
          </span>
        </Show>

        <Show when={stats().totalTokens > 0}>
          <span class="prx-tabular inline-flex items-center gap-1 font-mono">
            <Icon icon={Database} size={11} class="opacity-75" />
            <span>
              {formatCompactTokens(stats().totalTokens)} {t("chat.tokensUnit")}
            </span>
          </span>
        </Show>

        <Show when={hasContext()}>
          <div class="ms-auto">
            <ContextMeter
              context={props.context ?? null}
              onCompact={props.onCompact}
              busy={props.busy}
            />
          </div>
        </Show>
      </div>
    </Show>
  );
}
