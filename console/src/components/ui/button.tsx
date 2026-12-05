import type { JSX } from "@solidjs/web";

type Props = JSX.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: "primary" | "secondary" | "ghost" | "danger";
  ariaLabel?: string;
};
export function Button(props: Props) {
  return (
    <button
      disabled={props.disabled}
      onClick={props.onClick}
      title={props.title}
      name={props.name}
      value={props.value}
      aria-pressed={props["aria-pressed"]}
      aria-expanded={props["aria-expanded"]}
      type={props.type ?? "button"}
      aria-label={props.ariaLabel ?? props["aria-label"]}
      class={["prx-button", `prx-button-${props.variant ?? "primary"}`, props.class]}
    >
      {props.children}
    </button>
  );
}
