import { Bot, Globe, Hand, Play, TriangleAlert } from "lucide";
import { Show } from "solid-js";
import { t } from "../../i18n";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";

export function BrowserLauncherCard(props: {
  profileInput: string;
  onProfileInput: (value: string) => void;
  startUrlInput: string;
  onStartUrlInput: (value: string) => void;
  hasSessions: boolean;
  launching: boolean;
  onCancel: () => void;
  onSubmit: (e: Event) => void;
}) {
  return (
    <div class="flex flex-1 flex-col justify-center">
      <form
        onSubmit={(e) => props.onSubmit(e)}
        class="mx-auto flex w-full max-w-md flex-col gap-4 rounded-2xl border border-line bg-card p-5 shadow-[var(--prx-shadow-sm)]"
      >
        <div class="flex items-start gap-3">
          <div class="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-selected text-accent">
            <Icon icon={Globe} size={20} />
          </div>
          <div class="min-w-0 flex-1">
            <h2 class="text-[0.95rem] font-semibold text-primary">{t("browser.title")}</h2>
            <p class="mt-1 text-[0.8125rem] leading-relaxed text-secondary">
              {t("browser.explainer")}
            </p>
          </div>
        </div>

        <div class="grid gap-3">
          <label class="grid gap-1 text-[0.78rem] font-medium text-secondary">
            <span>{t("browser.profileLabel")}</span>
            <input
              type="text"
              value={props.profileInput}
              onInput={(e) => props.onProfileInput(e.currentTarget.value)}
              placeholder={t("browser.profilePlaceholder")}
              class="prx-input w-full py-2 text-[0.84rem]"
            />
          </label>

          <label class="grid gap-1 text-[0.78rem] font-medium text-secondary">
            <span>{t("browser.startUrlLabel")}</span>
            <input
              type="text"
              value={props.startUrlInput}
              onInput={(e) => props.onStartUrlInput(e.currentTarget.value)}
              placeholder={t("browser.startUrlPlaceholder")}
              class="prx-input w-full py-2 text-[0.84rem]"
            />
          </label>
        </div>

        <div class="flex items-center justify-end gap-2">
          <Show when={props.hasSessions}>
            <Button variant="ghost" onClick={() => props.onCancel()}>
              {t("common.close")}
            </Button>
          </Show>
          <Button type="submit" variant="primary" disabled={props.launching}>
            <Icon icon={Play} size={14} />
            <span>{props.launching ? t("browser.launching") : t("browser.launch")}</span>
          </Button>
        </div>
      </form>
    </div>
  );
}

export function BrowserTakeoverAlertBanner(props: {
  reason?: string | null;
  busy: boolean;
  onTakeover: () => void;
  onRelease: () => void;
}) {
  return (
    <div
      role="alert"
      class="flex shrink-0 flex-col gap-2 rounded-xl border border-warning/45 bg-warning/12 px-3 py-2.5"
    >
      <div class="flex items-start gap-2">
        <Icon icon={TriangleAlert} size={15} class="mt-0.5 shrink-0 text-warning" />
        <div class="min-w-0 flex-1">
          <p class="text-[0.8rem] font-semibold text-primary">{t("browser.takeoverBannerTitle")}</p>
          <p class="mt-0.5 text-[0.76rem] leading-snug text-secondary">
            {props.reason?.trim() || t("browser.takeoverDefaultReason")}
          </p>
        </div>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <Button
          variant="primary"
          disabled={props.busy}
          onClick={() => props.onTakeover()}
          class="h-7 px-2.5 text-[0.76rem]"
        >
          <Icon icon={Hand} size={13} />
          <span>{t("browser.takeOver")}</span>
        </Button>
        <Button
          variant="secondary"
          disabled={props.busy}
          onClick={() => props.onRelease()}
          class="h-7 px-2.5 text-[0.76rem]"
        >
          <Icon icon={Bot} size={13} />
          <span>{t("browser.doneHandBack")}</span>
        </Button>
      </div>
    </div>
  );
}
