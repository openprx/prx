import { Download, RotateCcw, Save, Trash2 } from "lucide";
import { For, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card, CardTitle } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { type MessageKey, t } from "../i18n";
import type { DiyProfile, SkinPack } from "../lib/diy-api";
import { contrastRatio, wcagGrade } from "./contrast";
import { BUILTIN_SKINS, diySkins, mode, skin } from "./store";

export const BUILTIN_MODE_SWATCHES: Record<
  string,
  { light: [string, string, string, string]; dark: [string, string, string, string] }
> = {
  jade: {
    light: ["#FAF9F5", "#FFFFFF", "#2B755C", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#5EB898", "#F2EFE9"],
  },
  amber: {
    light: ["#FAF9F5", "#FFFFFF", "#C25D3B", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#DA7756", "#F2EFE9"],
  },
  cyber: {
    light: ["#FAF9F5", "#FFFFFF", "#365EC0", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#7AA2F7", "#F2EFE9"],
  },
  crimson: {
    light: ["#FAF9F5", "#FFFFFF", "#A63A4B", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#E07A8B", "#F2EFE9"],
  },
  mono: {
    light: ["#FAF9F5", "#FFFFFF", "#1F1D1A", "#1F1D1A"],
    dark: ["#181715", "#21201D", "#EAE6DF", "#F2EFE9"],
  },
};

function skinPreviewPalette(
  s: SkinPack,
  currentMode: "light" | "dark",
): [string, string, string, string] {
  const builtin = s.builtin ? BUILTIN_MODE_SWATCHES[s.id] : undefined;
  if (builtin) return currentMode === "dark" ? builtin.dark : builtin.light;
  const fallback =
    currentMode === "dark"
      ? (["#181715", "#21201D", "#DA7756", "#F2EFE9"] as const)
      : (["#FAF9F5", "#FFFFFF", "#C25D3B", "#1F1D1A"] as const);
  return [
    s.preview_colors[0] || fallback[0],
    s.preview_colors[1] || fallback[1],
    s.preview_colors[2] || fallback[2],
    s.preview_colors[3] || fallback[3],
  ];
}

const COLOR_TOKENS: readonly {
  key: string;
  labelKey: MessageKey;
  fallbackLight: string;
  fallbackDark: string;
}[] = [
  {
    key: "--color-accent",
    labelKey: "diy.tokenAccent",
    fallbackLight: "#2b755c",
    fallbackDark: "#5eb898",
  },
  { key: "--color-bg", labelKey: "diy.tokenBg", fallbackLight: "#faf9f5", fallbackDark: "#181715" },
  {
    key: "--color-card",
    labelKey: "diy.tokenCard",
    fallbackLight: "#ffffff",
    fallbackDark: "#21201d",
  },
  {
    key: "--color-nav",
    labelKey: "diy.tokenNav",
    fallbackLight: "#f3f1ea",
    fallbackDark: "#131210",
  },
  {
    key: "--color-primary",
    labelKey: "diy.tokenPrimary",
    fallbackLight: "#1f1d1a",
    fallbackDark: "#f2efe9",
  },
  {
    key: "--color-secondary",
    labelKey: "diy.tokenSecondary",
    fallbackLight: "#6e6a63",
    fallbackDark: "#9c968d",
  },
  {
    key: "--color-line",
    labelKey: "diy.tokenLine",
    fallbackLight: "#e4e0d8",
    fallbackDark: "#2f2d29",
  },
];

const EXTRA_TOKENS: readonly { key: string; labelKey: MessageKey; placeholder: string }[] = [
  { key: "--radius-card", labelKey: "diy.tokenRadiusCard", placeholder: "0.875rem" },
  { key: "--radius-button", labelKey: "diy.tokenRadiusButton", placeholder: "0.55rem" },
  {
    key: "--font-sans",
    labelKey: "diy.tokenFontSans",
    placeholder: "Inter, system-ui, sans-serif",
  },
  { key: "--blur-glass", labelKey: "diy.tokenBlurGlass", placeholder: "12px" },
];

export function DiySkinsTab(props: {
  draft: DiyProfile;
  busy: boolean;
  tokenValue: (key: string, fallbackLight: string, fallbackDark: string) => string;
  onSetToken: (key: string, value: string) => void;
  onClearCustomTokens: () => void;
  onSaveProfile: () => void;
  onApplySkin: (skinId: string, skinName: string) => void;
  onDeleteSkin: (skinId: string) => void;
  packId: string;
  onPackIdChange: (value: string) => void;
  packName: string;
  onPackNameChange: (value: string) => void;
  packAuthor: string;
  onPackAuthorChange: (value: string) => void;
  packMode: "light" | "dark" | "both";
  onPackModeChange: (value: "light" | "dark" | "both") => void;
  packExtends: string;
  onPackExtendsChange: (value: string) => void;
  onInstallCustomSkin: (e: SubmitEvent) => void;
  onExportSkinJson: () => void;
}) {
  const previewBg = () => props.tokenValue("--color-bg", "#faf9f5", "#181715");
  const previewCard = () => props.tokenValue("--color-card", "#ffffff", "#21201d");
  const previewText = () => props.tokenValue("--color-primary", "#1f1d1a", "#f2efe9");
  const previewAccent = () => props.tokenValue("--color-accent", "#2b755c", "#5eb898");

  const textBgContrast = () => contrastRatio(previewText(), previewBg());
  const textCardContrast = () => contrastRatio(previewText(), previewCard());
  const accentCardContrast = () => contrastRatio(previewAccent(), previewCard());

  return (
    <>
      <Card>
        <CardTitle>{t("diy.availableSkins")}</CardTitle>
        <div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <For each={diySkins()}>
            {(s) => {
              const isActive = () => skin() === s.id;
              const palette = () => skinPreviewPalette(s, mode());
              return (
                <div
                  class={`flex flex-col gap-3 rounded-xl border p-3.5 transition-all ${
                    isActive()
                      ? "border-accent/60 bg-selected/40 ring-1 ring-accent/25"
                      : "border-line bg-bg/60 hover:border-input-border"
                  }`}
                >
                  <div
                    aria-hidden="true"
                    class="flex h-24 overflow-hidden rounded-lg border border-line/70"
                    style={{ background: palette()[0] }}
                  >
                    <div
                      class="flex w-1/4 flex-col gap-1.5 p-2"
                      style={{
                        background: palette()[1],
                        opacity: "0.9",
                      }}
                    >
                      <span class="h-2 w-8 rounded-full" style={{ background: palette()[2] }} />
                      <span
                        class="h-1.5 w-full rounded-full opacity-25"
                        style={{ background: palette()[3] }}
                      />
                      <span
                        class="h-1.5 w-3/4 rounded-full opacity-18"
                        style={{ background: palette()[3] }}
                      />
                    </div>
                    <div class="flex flex-1 flex-col justify-between p-2.5">
                      <div
                        class="flex flex-col gap-1.5 rounded-md p-2"
                        style={{ background: palette()[1] }}
                      >
                        <span
                          class="h-1.5 w-2/3 rounded-full opacity-80"
                          style={{ background: palette()[3] }}
                        />
                        <span
                          class="h-1.5 w-1/2 rounded-full opacity-35"
                          style={{ background: palette()[3] }}
                        />
                      </div>
                      <div class="flex items-center justify-between">
                        <div class="flex gap-1">
                          <span
                            class="h-2.5 w-2.5 rounded-full opacity-80"
                            style={{ background: palette()[2] }}
                          />
                          <span
                            class="h-2.5 w-2.5 rounded-full opacity-30"
                            style={{ background: palette()[3] }}
                          />
                        </div>
                        <span class="h-4 w-11 rounded-full" style={{ background: palette()[2] }} />
                      </div>
                    </div>
                  </div>

                  <div class="flex items-start justify-between gap-2">
                    <div class="min-w-0">
                      <div class="truncate text-[0.9375rem] font-semibold text-primary">
                        {s.name}
                      </div>
                      <div class="truncate text-[0.72rem] text-secondary">
                        <bdi>{s.id}</bdi> · <bdi>v{s.version}</bdi>
                      </div>
                    </div>
                    <Badge tone={isActive() ? "success" : "neutral"}>
                      {t(isActive() ? "market.active" : s.builtin ? "diy.builtin" : "diy.custom")}
                    </Badge>
                  </div>

                  <div class="mt-auto flex flex-wrap items-center gap-2 pt-0.5">
                    <Button
                      variant={isActive() ? "ghost" : "secondary"}
                      disabled={props.busy || isActive()}
                      class="flex-1"
                      onClick={() => props.onApplySkin(s.id, s.name)}
                    >
                      {t(isActive() ? "market.active" : "diy.applySkin")}
                    </Button>
                    <Show when={!s.builtin}>
                      <Button
                        variant="danger"
                        disabled={props.busy}
                        ariaLabel={t("diy.delete")}
                        onClick={() => props.onDeleteSkin(s.id)}
                      >
                        <Icon icon={Trash2} size={14} />
                      </Button>
                    </Show>
                  </div>
                </div>
              );
            }}
          </For>
        </div>
      </Card>

      <div class="grid gap-5 lg:grid-cols-2">
        <Card>
          <CardTitle>{t("diy.tokenEditor")}</CardTitle>
          <div class="grid gap-2.5">
            <For each={COLOR_TOKENS}>
              {(tok) => (
                <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                  <div class="min-w-0">
                    <div class="text-[0.8125rem] font-medium text-primary">{t(tok.labelKey)}</div>
                    <code dir="ltr" class="text-[0.7rem] text-secondary">
                      {tok.key}
                    </code>
                  </div>
                  <div class="flex items-center gap-2">
                    <input
                      type="color"
                      aria-label={t(tok.labelKey)}
                      value={props.tokenValue(tok.key, tok.fallbackLight, tok.fallbackDark)}
                      onInput={(e) => props.onSetToken(tok.key, e.currentTarget.value)}
                      class="h-8 w-9 cursor-pointer rounded-lg border border-line bg-transparent p-0.5"
                    />
                    <input
                      dir="ltr"
                      class="prx-input w-28 font-mono text-[0.78rem]"
                      value={props.draft.custom_tokens[tok.key] ?? ""}
                      placeholder={props.tokenValue(tok.key, tok.fallbackLight, tok.fallbackDark)}
                      onInput={(e) => props.onSetToken(tok.key, e.currentTarget.value)}
                    />
                  </div>
                </div>
              )}
            </For>
            <div class="grid gap-2.5 pt-2 sm:grid-cols-2">
              <For each={EXTRA_TOKENS}>
                {(tok) => (
                  <label class="grid gap-1">
                    <span class="text-size-caption font-medium text-secondary">
                      {t(tok.labelKey)}{" "}
                      <code dir="ltr" class="opacity-75">
                        {tok.key}
                      </code>
                    </span>
                    <input
                      dir="ltr"
                      class="prx-input font-mono text-[0.78rem]"
                      placeholder={tok.placeholder}
                      value={props.draft.custom_tokens[tok.key] ?? ""}
                      onInput={(e) => props.onSetToken(tok.key, e.currentTarget.value)}
                    />
                  </label>
                )}
              </For>
            </div>
          </div>
          <div class="flex flex-wrap gap-2 pt-2">
            <Button disabled={props.busy} onClick={() => props.onSaveProfile()}>
              <Icon icon={Save} size={15} />
              <span>{t("diy.saveTokens")}</span>
            </Button>
            <Button
              variant="secondary"
              disabled={props.busy}
              onClick={() => props.onClearCustomTokens()}
            >
              <Icon icon={RotateCcw} size={15} />
              <span>{t("diy.clearTokens")}</span>
            </Button>
          </div>
        </Card>

        <div class="flex flex-col gap-5">
          <Card>
            <CardTitle>{t("diy.wcagPreview")}</CardTitle>
            <div
              class="grid gap-3 rounded-xl border border-line p-4"
              style={{ background: previewBg(), color: previewText() }}
            >
              <div
                class="grid gap-2.5 rounded-xl border border-line p-4 shadow-[var(--prx-shadow-sm)]"
                style={{ background: previewCard(), color: previewText() }}
              >
                <div class="font-semibold">{props.draft.brand.title || "PRX Console"}</div>
                <p class="text-[0.8125rem] opacity-80" style={{ color: previewText() }}>
                  {t("diy.previewSample")}
                </p>
                <div class="flex flex-wrap items-center gap-2 pt-1">
                  <span
                    class="inline-flex items-center rounded-button px-3 py-1 text-[0.78rem] font-medium"
                    style={{ background: previewAccent(), color: "var(--prx-accent-ink)" }}
                  >
                    {t("diy.previewPrimary")}
                  </span>
                  <span class="rounded-full bg-subtle px-2.5 py-0.5 text-[0.72rem] text-secondary">
                    <bdi>{skin()}</bdi>
                  </span>
                </div>
              </div>
            </div>

            <div class="grid gap-2 text-[0.8125rem]">
              <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                <span class="text-secondary">{t("diy.contrastTextBg")}</span>
                <Badge tone={(textBgContrast() ?? 0) >= 4.5 ? "success" : "warning"}>
                  <bdi class="prx-tabular">
                    {(() => {
                      const r = textBgContrast();
                      return r !== null ? `${r.toFixed(2)}:1` : "—";
                    })()} · {wcagGrade(textBgContrast())}
                  </bdi>
                </Badge>
              </div>
              <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                <span class="text-secondary">{t("diy.contrastTextCard")}</span>
                <Badge tone={(textCardContrast() ?? 0) >= 4.5 ? "success" : "warning"}>
                  <bdi class="prx-tabular">
                    {(() => {
                      const r = textCardContrast();
                      return r !== null ? `${r.toFixed(2)}:1` : "—";
                    })()} · {wcagGrade(textCardContrast())}
                  </bdi>
                </Badge>
              </div>
              <div class="flex items-center justify-between gap-2 rounded-xl bg-subtle/70 px-3 py-2">
                <span class="text-secondary">{t("diy.contrastAccentCard")}</span>
                <Badge tone={(accentCardContrast() ?? 0) >= 3 ? "success" : "warning"}>
                  <bdi class="prx-tabular">
                    {(() => {
                      const r = accentCardContrast();
                      return r !== null ? `${r.toFixed(2)}:1` : "—";
                    })()} · {wcagGrade(accentCardContrast())}
                  </bdi>
                </Badge>
              </div>
            </div>
          </Card>

          <Card>
            <CardTitle>{t("diy.publishSkinTitle")}</CardTitle>
            <form class="grid gap-2.5" onSubmit={(e) => props.onInstallCustomSkin(e)}>
              <div class="grid gap-2 sm:grid-cols-2">
                <input
                  class="prx-input"
                  dir="ltr"
                  placeholder={t("diy.skinPackId")}
                  pattern="[a-z0-9_-]{1,64}"
                  value={props.packId}
                  onInput={(e) => props.onPackIdChange(e.currentTarget.value)}
                  required
                />
                <input
                  class="prx-input"
                  placeholder={t("diy.skinPackName")}
                  value={props.packName}
                  onInput={(e) => props.onPackNameChange(e.currentTarget.value)}
                  required
                />
              </div>
              <div class="grid gap-2 sm:grid-cols-3">
                <input
                  class="prx-input"
                  placeholder={t("diy.skinPackAuthor")}
                  value={props.packAuthor}
                  onInput={(e) => props.onPackAuthorChange(e.currentTarget.value)}
                />
                <select
                  aria-label={t("diy.skinPackMode")}
                  value={props.packMode}
                  onChange={(e) =>
                    props.onPackModeChange(e.currentTarget.value as "light" | "dark" | "both")
                  }
                >
                  <option value="both">both</option>
                  <option value="dark">dark</option>
                  <option value="light">light</option>
                </select>
                <select
                  aria-label={t("diy.skinPackExtends")}
                  value={props.packExtends}
                  onChange={(e) => props.onPackExtendsChange(e.currentTarget.value)}
                >
                  <For each={BUILTIN_SKINS}>{(b) => <option value={b.id}>{b.id}</option>}</For>
                </select>
              </div>
              <div class="flex flex-wrap gap-2 pt-1">
                <Button type="submit" disabled={props.busy}>
                  <Icon icon={Save} size={15} />
                  <span>{t("diy.saveInstallSkin")}</span>
                </Button>
                <Button variant="secondary" onClick={() => props.onExportSkinJson()}>
                  <Icon icon={Download} size={15} />
                  <span>{t("diy.exportSkinJson")}</span>
                </Button>
              </div>
            </form>
          </Card>
        </div>
      </div>
    </>
  );
}
