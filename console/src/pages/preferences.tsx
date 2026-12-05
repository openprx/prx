import { createSignal, For } from "solid-js";
import { locale, setLocale, t } from "../i18n";
import { locales } from "../i18n/locales";

const skins = ["jade", "cyber", "amber", "crimson", "mono"];
const [skin, setSkin] = createSignal(
  skins.find((x) => x === localStorage.getItem("prx.skin")) ?? "jade",
);
const [mode, setMode] = createSignal(
  localStorage.getItem("prx.mode") ??
    (matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light"),
);
export function applyTheme(nextSkin = skin(), nextMode = mode()) {
  document.documentElement.dataset.skin = nextSkin;
  document.documentElement.dataset.mode = nextMode;
}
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
          const next = e.currentTarget.value;
          setSkin(next);
          localStorage.setItem("prx.skin", next);
          applyTheme(next, mode());
        }}
      >
        <For each={skins}>{(s) => <option value={s}>{t(`skin.${s}` as "skin.jade")}</option>}</For>
      </select>
      <button
        type="button"
        class="rounded-button border border-line px-2"
        onClick={() => {
          const next = mode() === "dark" ? "light" : "dark";
          setMode(next);
          localStorage.setItem("prx.mode", next);
          applyTheme(skin(), next);
        }}
      >
        {t(mode() === "dark" ? "mode.light" : "mode.dark")}
      </button>
    </>
  );
}
