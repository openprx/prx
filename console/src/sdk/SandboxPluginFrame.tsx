import { useNavigate } from "@solidjs/router";
import { createEffect, createSignal, onCleanup, Show } from "solid-js";
import { locale, t } from "../i18n";
import type { UiPlugin } from "../lib/diy-api";
import {
  attachSandboxBridge,
  isSafePluginEntryUrl,
  pushLocaleEvent,
  pushThemeEvent,
} from "./bridge";

export type FrameVariant = "card" | "panel" | "bar" | "pill" | "full";

const HEIGHT_CLASS: Record<FrameVariant, string> = {
  card: "h-64 w-full",
  panel: "h-80 w-full",
  bar: "h-28 w-full",
  pill: "h-8 w-44",
  full: "h-[70vh] min-h-96 w-full",
};

export function SandboxPluginFrame(props: {
  plugin: UiPlugin;
  variant?: FrameVariant;
  reloadNonce?: number;
  context?: Record<string, unknown>;
  class?: string;
}) {
  const navigate = useNavigate();
  const [frameEl, setFrameEl] = createSignal<HTMLIFrameElement | undefined>(undefined);
  const [loaded, setLoaded] = createSignal(false);

  const safeUrl = () => {
    if (!isSafePluginEntryUrl(props.plugin.entry_url)) return "";
    const nonce = props.reloadNonce;
    if (!nonce) return props.plugin.entry_url;
    const sep = props.plugin.entry_url.includes("?") ? "&" : "?";
    return `${props.plugin.entry_url}${sep}r=${nonce}`;
  };

  createEffect(
    () => ({ el: frameEl(), plugin: props.plugin }),
    ({ el, plugin }) => {
      if (!el) return;
      const detach = attachSandboxBridge(el, plugin, {
        navigate: (path) => navigate(path),
        context: props.context,
      });
      onCleanup(detach);
    },
  );

  createEffect(
    () => ({ el: frameEl(), code: locale(), plugin: props.plugin }),
    ({ el, plugin }) => {
      if (!el || !loaded()) return;
      pushLocaleEvent(el, plugin);
    },
  );

  const variant = () => props.variant ?? "card";

  return (
    <Show
      when={safeUrl()}
      fallback={
        <p role="alert" class="text-danger text-size-caption">
          {t("plugin.invalidEntry")}
        </p>
      }
    >
      <div
        class={`relative overflow-hidden rounded-button border border-line bg-bg ${props.class ?? ""}`}
      >
        <Show when={!loaded() && variant() !== "pill"}>
          <div class="p-3 text-size-caption text-secondary">{t("common.loading")}</div>
        </Show>
        <iframe
          ref={setFrameEl}
          title={props.plugin.name}
          src={safeUrl()}
          sandbox="allow-scripts allow-forms"
          referrerpolicy="no-referrer"
          class={`block border-0 ${HEIGHT_CLASS[variant()]}`}
          onLoad={(e) => {
            setLoaded(true);
            pushThemeEvent(e.currentTarget, props.plugin);
            pushLocaleEvent(e.currentTarget, props.plugin);
          }}
        />
      </div>
    </Show>
  );
}
