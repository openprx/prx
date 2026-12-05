import type { JSX } from "@solidjs/web";
export function Input(props: JSX.InputHTMLAttributes<HTMLInputElement>) {
  return <input {...props} class={["prx-input", props.class]} />;
}
