import type { MessageKey } from "./keys.gen";
import type { LocaleCode } from "./locales";

export type MessageBundle = Record<MessageKey, string>;
export type LazyLocaleCode = Exclude<LocaleCode, "en">;
type LocaleModule = { default: MessageBundle };

export const localeLoaders: Record<LazyLocaleCode, () => Promise<LocaleModule>> = {
  "zh-CN": () => import("../../../locales/console/zh-CN.json"),
  "zh-TW": () => import("../../../locales/console/zh-TW.json"),
  ja: () => import("../../../locales/console/ja.json"),
  ko: () => import("../../../locales/console/ko.json"),
  es: () => import("../../../locales/console/es.json"),
  fr: () => import("../../../locales/console/fr.json"),
  de: () => import("../../../locales/console/de.json"),
  "pt-BR": () => import("../../../locales/console/pt-BR.json"),
  ru: () => import("../../../locales/console/ru.json"),
  ar: () => import("../../../locales/console/ar.json"),
  hi: () => import("../../../locales/console/hi.json"),
  id: () => import("../../../locales/console/id.json"),
  it: () => import("../../../locales/console/it.json"),
  tr: () => import("../../../locales/console/tr.json"),
};
