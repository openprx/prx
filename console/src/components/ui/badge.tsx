import type { JSX } from "@solidjs/web";
import { cx } from "../../lib/cx";
export function Badge(props: {
  children?: JSX.Element;
  tone?: "neutral" | "success" | "warning" | "danger";
  class?: string;
}) {
  return (
    <span class={cx("prx-badge", `prx-badge-${props.tone ?? "neutral"}`, props.class)}>
      {props.children}
    </span>
  );
}
