import type { JSX } from "@solidjs/web";
import { cx } from "../../lib/cx";

type Props = { children?: JSX.Element; class?: string };
export function Card(props: Props) {
  return <div class={cx("prx-card", props.class)}>{props.children}</div>;
}
export function CardTitle(props: Props) {
  return <h2 class={cx("text-size-section font-semibold", props.class)}>{props.children}</h2>;
}
