import { Moon, Sun } from "lucide";
import { For } from "solid-js";
import { Icon } from "../components/ui/icon";
import { applyTheme, diySkins, mode, setActiveSkin, setColorMode, skin } from "../diy/store";
import { locale, type MessageKey, setLocale, t } from "../i18n";
import { locales } from "../i18n/locales";

export { applyTheme };

const BUILTIN_SKIN_KEYS: Record<string, MessageKey> = {
  jade: "skin.jade",
  cyber: "skin.cyber",
  amber: "skin.amber",
  crimson: "skin.crimson",
  mono: "skin.mono",
};

export function Language() {
  return (
    <select
      aria-label={t("language")}
      class="prx-select-ghost max-w-[7.5rem] truncate"
      value={locale()}
      onChange={(e) => {
        void setLocale(e.currentTarget.value);
      }}
    >
      <For each={locales}>{(l) => <option value={l.code}>{l.label}</option>}</For>
    </select>
  );
}

export function Theme() {
  return (
    <div class="flex items-center gap-1">
      <select
        aria-label={t("skin")}
        class="prx-select-ghost"
        value={skin()}
        onChange={(e) => {
          setActiveSkin(e.currentTarget.value);
        }}
      >
        <For each={diySkins()}>
          {(s) => {
            const builtinKey = BUILTIN_SKIN_KEYS[s.id];
            return (
              <option value={s.id} selected={s.id === skin()}>
                {builtinKey ? t(builtinKey) : s.name}
              </option>
            );
          }}
        </For>
      </select>
      <button
        type="button"
        class="inline-flex h-8 w-8 items-center justify-center rounded-button text-secondary transition-colors hover:bg-subtle hover:text-primary"
        aria-label={t(mode() === "dark" ? "mode.light" : "mode.dark")}
        title={t(mode() === "dark" ? "mode.light" : "mode.dark")}
        onClick={() => {
          const next = mode() === "dark" ? "light" : "dark";
          setColorMode(next);
        }}
      >
        <Icon icon={mode() === "dark" ? Sun : Moon} size={16} />
      </button>
    </div>
  );
}
