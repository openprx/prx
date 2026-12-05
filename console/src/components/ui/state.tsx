import { For } from "solid-js";
import { t } from "../../i18n";
import { Button } from "./button";
export function TableSkeleton(props: { rows?: number }) {
  return (
    <div role="status" aria-label={t("common.loading")} class="grid gap-2">
      <For each={Array.from({ length: props.rows ?? 4 }, (_, i) => i)}>
        {() => <div aria-hidden="true" class="prx-skeleton" />}
      </For>
    </div>
  );
}
export function LoadingState() {
  return <TableSkeleton rows={1} />;
}
export function EmptyState(props: { text?: string }) {
  return <p class="prx-state text-secondary">{props.text ?? t("common.empty")}</p>;
}
export function ErrorState(props: { text?: string; onRetry?: () => void }) {
  return (
    <div class="prx-state text-danger" role="alert">
      <p>{props.text ?? t("state.loadFailed")}</p>
      {props.onRetry && (
        <Button variant="secondary" onClick={props.onRetry}>
          {t("common.retry")}
        </Button>
      )}
    </div>
  );
}
export function DegradedState(props: { text?: string }) {
  return (
    <p class="prx-state text-warning" role="status">
      {props.text ?? t("degraded")}
    </p>
  );
}
