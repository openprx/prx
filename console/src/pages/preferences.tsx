import { For } from "solid-js";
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
    <>
      <select
        aria-label={t("skin")}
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
        class="rounded-button border border-line px-2"
        onClick={() => {
          const next = mode() === "dark" ? "light" : "dark";
          setColorMode(next);
        }}
      >
        {t(mode() === "dark" ? "mode.light" : "mode.dark")}
      </button>
    </>
  );
}
