import { createSignal } from "solid-js";
import en from "../../../locales/console/en.json";
import zh from "../../../locales/console/zh-CN.json";
import { locales } from "./locales";
export type MessageKey = keyof typeof en;
const chinese: Record<MessageKey, string> = zh;
const [locale, update] = createSignal(
  locales.find((x) => x.code === localStorage.getItem("prx.locale"))?.code ?? "en",
);

export { locale };
export function setLocale(code: string) {
  if (!locales.some((x) => x.code === code)) return;
  update(code);
  localStorage.setItem("prx.locale", code);
  applyLocale(code);
}
export function applyLocale(code = locale()) {
  document.documentElement.lang = code;
  document.documentElement.dir = code === "ar" ? "rtl" : "ltr";
}
export function t(key: MessageKey, params: Record<string, string | number> = {}) {
  return (locale() === "zh-CN" ? chinese[key] : en[key]).replace(/\{(\w+)\}/g, (all, k: string) =>
    String(params[k] ?? all),
  );
}
export function tn(base: string, count: number) {
  const category = new Intl.PluralRules(locale()).select(count);
  const key = `${base}.${category}`;
  return t((Object.hasOwn(en, key) ? key : `${base}.other`) as MessageKey, { count });
}
