import type { JSX } from "@solidjs/web";

type Props = JSX.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: "primary" | "secondary" | "ghost" | "danger";
  ariaLabel?: string;
};
export function Button(props: Props) {
  if (props.role === "tab") {
    return (
      <button
        role="tab"
        disabled={props.disabled}
        onClick={props.onClick}
        title={props.title}
        name={props.name}
        value={props.value}
        aria-selected={props["aria-selected"]}
        type={props.type ?? "button"}
        aria-label={props.ariaLabel ?? props["aria-label"]}
        class={["prx-button", `prx-button-${props.variant ?? "primary"}`, props.class]}
      >
        {props.children}
      </button>
    );
  }
  return (
    <button
      disabled={props.disabled}
      onClick={props.onClick}
      title={props.title}
      name={props.name}
      value={props.value}
      aria-pressed={props["aria-pressed"]}
      aria-expanded={props["aria-expanded"]}
      role={props.role}
      type={props.type ?? "button"}
      aria-label={props.ariaLabel ?? props["aria-label"]}
      class={["prx-button", `prx-button-${props.variant ?? "primary"}`, props.class]}
    >
      {props.children}
    </button>
  );
}
