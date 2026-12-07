import { useNavigate } from "@solidjs/router";
import {
  ArrowDownUp,
  ArrowLeft,
  ArrowRight,
  BookmarkCheck,
  CheckCircle2,
  ChevronDown,
  Circle,
  ExternalLink,
  Globe,
  Keyboard,
  Lock,
  MousePointerClick,
  RotateCw,
  Save,
  Square,
  Trash2,
} from "lucide";
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { type MessageKey, t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import {
  type BrowserSessionSummary,
  clearBrowserRecording,
  getBrowserRecording,
  type RecordedAction,
  type RecordedActionKind,
  type RecordingSnapshot,
  type SaveRecordingResponse,
  saveBrowserRecording,
  startBrowserRecording,
  stopBrowserRecording,
} from "../../lib/api";
import { skills } from "../../lib/store";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Icon } from "../ui/icon";
import { Input } from "../ui/input";
import { Modal } from "../ui/modal";
import { toast } from "../ui/toast";

const RECORD_POLL_MS = 1500;

const STEP_ICONS: Record<RecordedActionKind, typeof Globe> = {
  navigate: Globe,
  click: MousePointerClick,
  type: Keyboard,
  press_key: Keyboard,
  scroll: ArrowDownUp,
  back: ArrowLeft,
  forward: ArrowRight,
  reload: RotateCw,
};

function slugifySkillName(raw: string): string {
  const cleaned = raw
    .toLowerCase()
    .replace(/^https?:\/\/(www\.)?/, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  return cleaned || "recorded-browser-task";
}

function suggestSkillMeta(session: BrowserSessionSummary, snapshot: RecordingSnapshot | null) {
  const rawUrl = snapshot?.start_url || session.url;
  const count = snapshot?.steps.length ?? session.recorded_steps ?? 0;
  let host = "";
  let name = session.title.trim() ? slugifySkillName(session.title) : "recorded-browser-task";
  if (rawUrl) {
    try {
      const parsed = new URL(rawUrl);
      host = parsed.hostname;
      const hostPart = parsed.hostname.replace(/^www\./, "").split(".")[0] ?? "";
      const pathPart = parsed.pathname.split("/").filter(Boolean).slice(0, 2).join("-");
      const combined = [hostPart, pathPart].filter(Boolean).join("-");
      if (combined) name = slugifySkillName(`${combined}-workflow`);
    } catch {
      // Keep title/default suggestion.
    }
  }
  const description = host
    ? `Automate recorded browser workflow on ${host} (${count} steps).`
    : `Automate recorded browser workflow (${count} steps).`;
  return { name, description };
}

export function BrowserRecorderPanel(props: {
  session: BrowserSessionSummary;
  onSessionUpdated: (session: BrowserSessionSummary) => void;
}) {
  const navigate = useNavigate();

  const [snapshot, setSnapshot] = createSignal<RecordingSnapshot | null>(null);
  const [timelineOpen, setTimelineOpen] = createSignal(false);
  const [busy, setBusy] = createSignal(false);

  const [saveOpen, setSaveOpen] = createSignal(false);
  const [savingSkill, setSavingSkill] = createSignal(false);
  const [skillName, setSkillName] = createSignal("");
  const [skillDesc, setSkillDesc] = createSignal("");
  const [draftMarkdown, setDraftMarkdown] = createSignal("");
  const [overwrite, setOverwrite] = createSignal(false);
  const [saveError, setSaveError] = createSignal<string | null>(null);
  const [savedResult, setSavedResult] = createSignal<SaveRecordingResponse | null>(null);

  let disposed = false;
  onCleanup(() => {
    disposed = true;
  });

  const isClosed = () => props.session.state === "closed";
  const isRecording = () => snapshot()?.recording ?? Boolean(props.session.recording);
  const steps = createMemo<RecordedAction[]>(() => snapshot()?.steps ?? []);
  const stepCount = () => snapshot()?.steps.length ?? props.session.recorded_steps ?? 0;

  async function fetchSnapshot(
    sessionId: string,
    silent = true,
  ): Promise<RecordingSnapshot | null> {
    try {
      const res = await getBrowserRecording(sessionId);
      if (disposed || props.session.id !== sessionId) return null;
      setSnapshot(res.recording);
      return res.recording;
    } catch (cause) {
      if (!silent && !disposed) {
        toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
      }
      return null;
    }
  }

  // Load recording state whenever the active browser session changes.
  createEffect(
    () => props.session.id,
    (sessionId) => {
      setSnapshot(null);
      setSaveOpen(false);
      setSavedResult(null);
      setSaveError(null);
      if (!sessionId) return;
      void fetchSnapshot(sessionId, true).then((loaded) => {
        if (!disposed && loaded && (loaded.recording || loaded.steps.length > 0)) {
          setTimelineOpen(true);
        }
      });
    },
  );

  // Poll recorded steps live while recording is active.
  createEffect(
    () => (isRecording() && !isClosed() ? props.session.id : null),
    (activeId) => {
      if (!activeId) return;
      const timer = setInterval(() => {
        void fetchSnapshot(activeId, true);
      }, RECORD_POLL_MS);
      onCleanup(() => clearInterval(timer));
    },
  );

  async function handleToggleRecording() {
    if (busy() || isClosed()) return;
    setBusy(true);
    const id = props.session.id;
    try {
      if (isRecording()) {
        const res = await stopBrowserRecording(id);
        if (disposed) return;
        setSnapshot(res.recording);
        props.onSessionUpdated(res.session);
        toast(t("browser.recordStopped", { count: res.recording.steps.length }), "neutral");
      } else {
        const res = await startBrowserRecording(id);
        if (disposed) return;
        setSnapshot(res.recording);
        props.onSessionUpdated(res.session);
        setTimelineOpen(true);
        toast(t("browser.recordStarted"), "success");
      }
    } catch (cause) {
      if (!disposed) {
        toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
      }
    } finally {
      if (!disposed) setBusy(false);
    }
  }

  async function handleClearSteps() {
    if (busy() || stepCount() === 0) return;
    setBusy(true);
    try {
      const res = await clearBrowserRecording(props.session.id);
      if (disposed) return;
      setSnapshot(res.recording);
      props.onSessionUpdated({ ...props.session, recorded_steps: 0 });
      toast(t("browser.recordCleared"), "neutral");
    } catch (cause) {
      if (!disposed) {
        toast(`${t("browser.actionFailed")}: ${describeError(cause)}`, "danger");
      }
    } finally {
      if (!disposed) setBusy(false);
    }
  }

  async function handleOpenSaveModal() {
    if (busy()) return;
    setBusy(true);
    setSaveError(null);
    setSavedResult(null);
    setOverwrite(false);
    try {
      const latest = (await fetchSnapshot(props.session.id, false)) ?? snapshot();
      if (disposed) return;
      const suggested = suggestSkillMeta(props.session, latest);
      setSkillName(suggested.name);
      setSkillDesc(suggested.description);
      setDraftMarkdown(latest?.draft_markdown ?? "");
      setSaveOpen(true);
    } finally {
      if (!disposed) setBusy(false);
    }
  }

  async function handleSaveSkill(e: Event) {
    e.preventDefault();
    const cleanName = slugifySkillName(skillName());
    const cleanDesc = skillDesc().trim();
    if (savingSkill() || !cleanName || !cleanDesc) return;
    setSavingSkill(true);
    setSaveError(null);
    try {
      const res = await saveBrowserRecording(props.session.id, {
        name: cleanName,
        description: cleanDesc,
        markdown: draftMarkdown(),
        overwrite: overwrite(),
      });
      if (disposed) return;
      setSavedResult(res);
      void skills.refresh();
      toast(t("browser.recordSavedDetail", { path: res.path }), "success");
    } catch (cause) {
      if (!disposed) {
        const msg = describeError(cause);
        setSaveError(msg);
        toast(`${t("browser.recordSaveFailed")}: ${msg}`, "danger");
      }
    } finally {
      if (!disposed) setSavingSkill(false);
    }
  }

  const closeSaveModal = () => {
    if (savingSkill()) return;
    setSaveOpen(false);
  };

  return (
    <Show when={!isClosed() || stepCount() > 0}>
      <div class="flex shrink-0 flex-col gap-2 rounded-xl border border-line bg-card/90 px-2.5 py-2">
        {/* Recorder Toolbar */}
        <div class="flex flex-wrap items-center gap-1.5">
          <Show when={!isClosed()}>
            <button
              type="button"
              disabled={busy()}
              onClick={() => void handleToggleRecording()}
              class={`inline-flex h-7 items-center gap-1.5 rounded-lg border px-2.5 text-[0.75rem] font-medium transition-colors disabled:opacity-50 ${
                isRecording()
                  ? "border-danger/45 bg-danger/15 text-danger hover:bg-danger/20"
                  : "border-line bg-subtle text-primary hover:border-input-border hover:bg-subtle/80"
              }`}
            >
              <Show
                when={isRecording()}
                fallback={
                  <>
                    <Icon icon={Circle} size={11} class="fill-danger text-danger" />
                    <span>{t("browser.recordStart")}</span>
                  </>
                }
              >
                <span class="h-2 w-2 animate-pulse rounded-full bg-danger" />
                <Icon icon={Square} size={11} class="fill-current" />
                <span class="prx-tabular">{t("browser.recordStop", { count: stepCount() })}</span>
              </Show>
            </button>
          </Show>

          <Show when={stepCount() > 0}>
            <Button
              variant="primary"
              disabled={busy()}
              onClick={() => void handleOpenSaveModal()}
              class="h-7 px-2.5 text-[0.75rem]"
            >
              <Icon icon={Save} size={12} />
              <span>{t("browser.recordSaveSkill")}</span>
            </Button>
          </Show>

          <Show when={isRecording() || stepCount() > 0}>
            <button
              type="button"
              aria-expanded={timelineOpen() ? "true" : "false"}
              onClick={() => setTimelineOpen((open) => !open)}
              class="ms-auto inline-flex h-7 items-center gap-1 rounded-lg px-2 text-[0.74rem] font-medium text-secondary transition-colors hover:bg-subtle hover:text-primary"
            >
              <span class="prx-tabular">
                {timelineOpen()
                  ? t("browser.recordHideSteps")
                  : t("browser.recordShowSteps", { count: stepCount() })}
              </span>
              <Icon
                icon={ChevronDown}
                size={13}
                class="prx-chevron"
                data-open={timelineOpen() ? "true" : "false"}
              />
            </button>
          </Show>
        </div>

        {/* Expandable Recorded Steps Timeline */}
        <Show when={timelineOpen() && (isRecording() || stepCount() > 0)}>
          <div class="flex flex-col gap-1.5 border-t border-line/70 pt-2">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-1.5">
                <span class="text-[0.72rem] font-semibold uppercase tracking-[0.04em] text-secondary">
                  {t("browser.recordTimelineTitle")}
                </span>
                <span class="rounded-full bg-subtle px-1.5 py-0.5 text-[0.68rem] font-medium text-secondary prx-tabular">
                  {stepCount()}
                </span>
              </div>
              <Show when={stepCount() > 0}>
                <button
                  type="button"
                  disabled={busy()}
                  onClick={() => void handleClearSteps()}
                  class="inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[0.72rem] text-secondary transition-colors hover:bg-danger/10 hover:text-danger disabled:opacity-45"
                >
                  <Icon icon={Trash2} size={11} />
                  <span>{t("browser.recordClear")}</span>
                </button>
              </Show>
            </div>

            <Show
              when={steps().length > 0}
              fallback={
                <p class="rounded-lg bg-subtle/60 px-2.5 py-2 text-[0.75rem] text-secondary">
                  {t("browser.recordEmptySteps")}
                </p>
              }
            >
              <ol class="flex max-h-40 flex-col gap-1 overflow-y-auto pe-0.5">
                <For each={steps()}>
                  {(step) => {
                    const contextBadge = step.element?.selector || step.url || null;
                    return (
                      <li class="flex items-start gap-2 rounded-lg border border-line/70 bg-subtle/45 px-2.5 py-1.5 text-[0.75rem]">
                        <span class="mt-0.5 shrink-0 font-mono text-[0.68rem] text-secondary prx-tabular">
                          #{step.seq}
                        </span>
                        <span class="mt-0.5 inline-flex shrink-0 items-center gap-1 rounded-md bg-card px-1.5 py-0.5 text-[0.68rem] font-medium text-secondary">
                          <Icon icon={STEP_ICONS[step.kind]} size={11} class="text-accent" />
                          <span>{t(`browser.recordStepKind.${step.kind}` as MessageKey)}</span>
                        </span>
                        <div class="min-w-0 flex-1">
                          <p class="truncate font-medium text-primary">{step.summary}</p>
                          <div class="mt-0.5 flex flex-wrap items-center gap-1.5">
                            <Show when={contextBadge}>
                              {(badge) => (
                                <span class="max-w-full truncate rounded bg-card/90 px-1.5 py-0.5 font-mono text-[0.68rem] text-secondary">
                                  <bdi>{badge()}</bdi>
                                </span>
                              )}
                            </Show>
                            <Show when={step.redacted}>
                              <Badge tone="warning" class="text-[0.68rem]">
                                <Icon icon={Lock} size={10} />
                                <span>{t("browser.recordRedactedBadge")}</span>
                              </Badge>
                            </Show>
                          </div>
                        </div>
                      </li>
                    );
                  }}
                </For>
              </ol>
            </Show>
          </div>
        </Show>

        {/* Save as Reusable Skill Modal */}
        <Show when={saveOpen()}>
          <Modal title={t("browser.recordSaveModalTitle")} onClose={closeSaveModal}>
            <Show
              when={savedResult()}
              fallback={
                <form class="flex flex-col gap-3.5" onSubmit={(e) => void handleSaveSkill(e)}>
                  <Show when={saveError()}>
                    {(msg) => (
                      <p role="alert" class="rounded-xl bg-danger/10 px-3 py-2 text-xs text-danger">
                        {msg()}
                      </p>
                    )}
                  </Show>

                  <div class="flex flex-col gap-1">
                    <label for="record-skill-name" class="text-[0.82rem] font-medium text-primary">
                      {t("browser.recordSkillNameLabel")}
                    </label>
                    <Input
                      id="record-skill-name"
                      required
                      value={skillName()}
                      onInput={(e) => setSkillName(e.currentTarget.value)}
                      placeholder={t("browser.recordSkillNamePlaceholder")}
                      class="w-full font-mono text-[0.82rem]"
                    />
                    <span class="text-[0.72rem] text-secondary">
                      {t("browser.recordSkillNameHint")}
                    </span>
                  </div>

                  <div class="flex flex-col gap-1">
                    <label for="record-skill-desc" class="text-[0.82rem] font-medium text-primary">
                      {t("browser.recordSkillDescLabel")}
                    </label>
                    <Input
                      id="record-skill-desc"
                      required
                      value={skillDesc()}
                      onInput={(e) => setSkillDesc(e.currentTarget.value)}
                      placeholder={t("browser.recordSkillDescPlaceholder")}
                      class="w-full"
                    />
                  </div>

                  <label class="flex flex-col gap-1 text-[0.82rem] font-medium text-primary">
                    <span>{t("browser.recordDraftLabel")}</span>
                    <textarea
                      rows={9}
                      value={draftMarkdown()}
                      onInput={(e) => setDraftMarkdown(e.currentTarget.value)}
                      class="prx-input w-full font-mono text-[0.76rem] leading-relaxed"
                    />
                  </label>

                  <label class="flex cursor-pointer items-center gap-2 text-[0.8rem] text-secondary">
                    <input
                      type="checkbox"
                      checked={overwrite()}
                      onChange={(e) => setOverwrite(e.currentTarget.checked)}
                      class="h-4 w-4 accent-[var(--color-accent)]"
                    />
                    <span>{t("browser.recordOverwrite")}</span>
                  </label>

                  <div class="flex items-center justify-end gap-2 border-t border-line pt-3">
                    <Button variant="ghost" disabled={savingSkill()} onClick={closeSaveModal}>
                      {t("common.close")}
                    </Button>
                    <Button type="submit" variant="primary" disabled={savingSkill()}>
                      <Icon icon={BookmarkCheck} size={14} />
                      <span>
                        {savingSkill() ? t("browser.recordSaving") : t("browser.recordSaveCta")}
                      </span>
                    </Button>
                  </div>
                </form>
              }
            >
              {(result) => (
                <div class="flex flex-col gap-4">
                  <div class="flex items-start gap-3 rounded-xl border border-success/35 bg-success/10 p-3.5">
                    <Icon icon={CheckCircle2} size={18} class="mt-0.5 shrink-0 text-success" />
                    <div class="min-w-0 flex-1">
                      <p class="text-sm font-semibold text-primary">
                        {t("browser.recordSavedTitle")}
                      </p>
                      <p class="mt-1 text-xs text-secondary">
                        {t("browser.recordSavedDetail", { path: result().path })}
                      </p>
                      <code class="mt-2 block truncate rounded-lg bg-card px-2.5 py-1.5 font-mono text-[0.74rem] text-primary">
                        <bdi>{result().path}</bdi>
                      </code>
                    </div>
                  </div>
                  <div class="flex items-center justify-end gap-2">
                    <Button variant="ghost" onClick={closeSaveModal}>
                      {t("common.close")}
                    </Button>
                    <Button
                      variant="primary"
                      onClick={() => {
                        setSaveOpen(false);
                        navigate("/skills");
                      }}
                    >
                      <Icon icon={ExternalLink} size={14} />
                      <span>{t("browser.recordOpenSkills")}</span>
                    </Button>
                  </div>
                </div>
              )}
            </Show>
          </Modal>
        </Show>
      </div>
    </Show>
  );
}
