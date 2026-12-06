import { Database, MessageSquare, Wrench } from "lucide";
import { Show } from "solid-js";
import { t } from "../../i18n";
import { formatCompactTokens, summarizeSessionTraces, type TurnTrace } from "../../lib/chatTrace";
import { Icon } from "../ui/icon";

export function SessionStatsBar(props: { traces: TurnTrace[]; activeTrace: TurnTrace | null }) {
  const stats = () => summarizeSessionTraces(props.traces, props.activeTrace);

  return (
    <Show when={stats().turns > 0}>
      <div class="mx-auto flex w-full max-w-[48rem] flex-wrap items-center gap-x-3.5 gap-y-1 px-5 pb-1 text-[0.72rem] text-secondary/80 sm:px-9">
        <span class="prx-tabular inline-flex items-center gap-1">
          <Icon icon={MessageSquare} size={11} class="opacity-75" />
          <span>{t("chat.statsTurns", { count: stats().turns })}</span>
        </span>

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
      </div>
    </Show>
  );
}
