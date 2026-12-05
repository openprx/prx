import { createSignal } from "solid-js";
import en from "../../../locales/console/en.json";
import type { MessageKey } from "./keys.gen";
import { type LazyLocaleCode, localeLoaders, type MessageBundle } from "./loaders";
import { isLocaleCode, isRtl, type LocaleCode, locales } from "./locales";

export type { MessageKey } from "./keys.gen";
export type { MessageBundle } from "./loaders";
export { isLocaleCode, isRtl, type LocaleCode, locales } from "./locales";

const fallbackMessages: MessageBundle = en;
const bundleCache = new Map<LocaleCode, MessageBundle>([["en", fallbackMessages]]);

function readStoredLocale(): LocaleCode {
  try {
    const stored = localStorage.getItem("prx.locale");
    if (stored && isLocaleCode(stored)) return stored;
  } catch {
    // Ignore storage access errors in restricted environments.
  }
  return "en";
}

const initialLocale = readStoredLocale();
const [locale, updateLocale] = createSignal<LocaleCode>(initialLocale);
const [messages, setMessages] = createSignal<MessageBundle>(fallbackMessages);
const [localeLoading, setLocaleLoading] = createSignal(false);
let loadSeq = 0;

async function loadLocaleBundle(code: LazyLocaleCode): Promise<void> {
  const seq = ++loadSeq;
  setLocaleLoading(true);
  try {
    const mod = await localeLoaders[code]();
    const bundle = mod.default;
    bundleCache.set(code, bundle);
    if (seq === loadSeq) {
      setMessages(bundle);
    }
  } catch {
    if (seq === loadSeq) {
      setMessages(fallbackMessages);
    }
  } finally {
    if (seq === loadSeq) {
      setLocaleLoading(false);
    }
  }
}

if (initialLocale !== "en") {
  void loadLocaleBundle(initialLocale);
}

export { locale, localeLoading };

export function applyLocale(code: LocaleCode = locale()): void {
  document.documentElement.lang = code;
  document.documentElement.dir = isRtl(code) ? "rtl" : "ltr";
}

export async function setLocale(code: string): Promise<void> {
  if (!isLocaleCode(code)) return;
  const nextLocale: LocaleCode = code;
  try {
    localStorage.setItem("prx.locale", nextLocale);
  } catch {
    // Ignore storage quota/permission errors.
  }
  applyLocale(nextLocale);
  updateLocale(nextLocale);
  if (nextLocale === "en") {
    loadSeq += 1;
    setLocaleLoading(false);
    setMessages(fallbackMessages);
    return;
  }
  const cached = bundleCache.get(nextLocale);
  if (cached) {
    loadSeq += 1;
    setLocaleLoading(false);
    setMessages(cached);
    return;
  }
  await loadLocaleBundle(nextLocale);
}

function interpolate(template: string, params: Record<string, string | number>): string {
  return template.replace(/\{(\w+)\}/g, (all, k: string) =>
    Object.hasOwn(params, k) ? String(params[k]) : all,
  );
}

export function t(key: MessageKey, params: Record<string, string | number> = {}): string {
  const template = messages()[key] ?? fallbackMessages[key];
  return interpolate(template, params);
}

export function tn(
  base: string,
  count: number,
  params: Record<string, string | number> = {},
): string {
  const category = new Intl.PluralRules(locale()).select(count);
  const candidate = `${base}.${category}`;
  const key = (
    Object.hasOwn(fallbackMessages, candidate) ? candidate : `${base}.other`
  ) as MessageKey;
  return t(key, { count, ...params });
}

export function formatNumber(value: number, options?: Intl.NumberFormatOptions): string {
  return new Intl.NumberFormat(locale(), options).format(value);
}

export function formatCurrency(
  value: number,
  currency = "USD",
  options?: Intl.NumberFormatOptions,
): string {
  return new Intl.NumberFormat(locale(), {
    style: "currency",
    currency,
    maximumFractionDigits: 6,
    ...options,
  }).format(value);
}

export function formatDateTime(
  value: Date | number | string,
  options: Intl.DateTimeFormatOptions = { dateStyle: "medium", timeStyle: "short" },
): string {
  const date = value instanceof Date ? value : new Date(value);
  if (Number.isNaN(date.getTime())) return String(value);
  return new Intl.DateTimeFormat(locale(), options).format(date);
}

export function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let size = Math.max(0, bytes);
  let idx = 0;
  while (size >= 1024 && idx < units.length - 1) {
    size /= 1024;
    idx += 1;
  }
  const formatted = formatNumber(size, { maximumFractionDigits: idx === 0 ? 0 : 1 });
  return `${formatted} ${units[idx] ?? "B"}`;
}

// Runtime namespace registry for Phase W5 UI plugins and skins.
const pluginMessages = new Map<string, Map<string, Record<string, string>>>();
const [pluginVersion, setPluginVersion] = createSignal(0);

export function registerPluginMessages(
  pluginId: string,
  lang: string,
  dict: Record<string, string>,
): void {
  const cleanId = pluginId.trim();
  const cleanLang = lang.trim();
  if (!cleanId || !cleanLang) return;
  let byLocale = pluginMessages.get(cleanId);
  if (!byLocale) {
    byLocale = new Map<string, Record<string, string>>();
    pluginMessages.set(cleanId, byLocale);
  }
  byLocale.set(cleanLang, { ...(byLocale.get(cleanLang) ?? {}), ...dict });
  setPluginVersion((v) => v + 1);
}

export function unregisterPluginMessages(pluginId: string): void {
  if (pluginMessages.delete(pluginId.trim())) {
    setPluginVersion((v) => v + 1);
  }
}

export function tp(
  pluginId: string,
  key: string,
  fallback = key,
  params: Record<string, string | number> = {},
): string {
  // Track plugin dictionary revisions and active locale reactively.
  pluginVersion();
  const active = locale();
  const byLocale = pluginMessages.get(pluginId);
  const template = byLocale?.get(active)?.[key] ?? byLocale?.get("en")?.[key] ?? fallback;
  return interpolate(template, params);
}

export { locales as supportedLocales };
