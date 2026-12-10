export const localeCodes = [
  "en",
  "zh-CN",
  "zh-TW",
  "ja",
  "ko",
  "es",
  "fr",
  "de",
  "pt-BR",
  "ru",
  "ar",
  "hi",
  "id",
  "it",
  "tr",
] as const;

export type LocaleCode = (typeof localeCodes)[number];
export type TextDirection = "ltr" | "rtl";

export type LocaleMeta = {
  code: LocaleCode;
  dir: TextDirection;
  nativeName: string;
  label: string;
};

const nativeNames: Record<LocaleCode, string> = {
  en: "English",
  "zh-CN": "简体中文",
  "zh-TW": "繁體中文",
  ja: "日本語",
  ko: "한국어",
  es: "Español",
  fr: "Français",
  de: "Deutsch",
  "pt-BR": "Português (Brasil)",
  ru: "Русский",
  ar: "العربية",
  hi: "हिन्दी",
  id: "Bahasa Indonesia",
  it: "Italiano",
  tr: "Türkçe",
};

export function isRtl(code: string): boolean {
  return code === "ar";
}

export function isLocaleCode(code: string): code is LocaleCode {
  return (localeCodes as readonly string[]).includes(code);
}

export const locales: readonly LocaleMeta[] = localeCodes.map((code) => ({
  code,
  dir: isRtl(code) ? "rtl" : "ltr",
  nativeName: nativeNames[code],
  label: nativeNames[code],
}));
