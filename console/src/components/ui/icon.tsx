import { createElement, type IconNode } from "lucide";
import { createEffect } from "solid-js";
import { cx } from "../../lib/cx";

/** Lucide supplies SVG nodes; no markup strings are parsed. */
export function Icon(props: { icon: IconNode; size?: number; class?: string }) {
  let host!: HTMLSpanElement;
  createEffect(
    () => [props.icon, props.size] as const,
    ([icon, size]) => {
      const svg = createElement(icon, {
        width: size ?? 18,
        height: size ?? 18,
        focusable: "false",
      });
      host.replaceChildren(svg);
    },
  );
  return <span ref={host} aria-hidden="true" class={cx("prx-icon", props.class)} />;
}
