import {
  ArrowDown,
  Bot,
  Check,
  Copy,
  Globe,
  Hand,
  ListChecks,
  RotateCcw,
  TriangleAlert,
} from "lucide";
import { For, Show } from "solid-js";
import { t } from "../../i18n";
import {
  type A2UiSurface,
  type CustomEventEntry,
  extractSurfacesFromTrace,
  parseA2UiUserSubmission,
  type RawEventEntry,
} from "../../lib/a2ui";
import {
  type ChatDetailLevel,
  type ChatMessage,
  splitTurnSteps,
  type TurnTrace,
} from "../../lib/chatTrace";
import { browserTakeoverNotice, openBrowserDrawer } from "../../lib/workspace";
import { SlotHost } from "../../slots/SlotHost";
import { Icon } from "../ui/icon";
import { A2UiSurfaceCard } from "./A2UiSurface";
import { CustomEventCard } from "./ActivityDock";
import { ConversationWidthControls } from "./ConversationWidthControls";
import { findLatestUserPromptBefore, type Live } from "./chatHelpers";
import { type Artifact, MarkdownAst } from "./MarkdownAst";
import { type TurnNavItem, TurnNavigator } from "./TurnNavigator";
import { RunningStatusRow, TurnProcess } from "./TurnProcess";
import { TurnUsagePill } from "./TurnUsagePill";

export function ChatTranscript(props: {
  sessionId?: string;
  chatWidth: number;
  onChatWidthChange: (next: number) => void;
  navTurns: TurnNavItem[];
  activeTurnIndex: number;
  onSelectTurn: (turnIndex: number) => void;
  onScrollRef: (el: HTMLDivElement) => void;
  onScroll: () => void;
  loading: boolean;
  error: boolean;
  messages: ChatMessage[];
  pairedTraces: Map<number, TurnTrace>;
  userTurnIndexByMsg: Map<number, number>;
  latestAssistantIndex: number;
  copiedKey: string | null;
  onCopyMessage: (key: string, content: string) => void;
  detailLevel: ChatDetailLevel;
  busy: boolean;
  hasActiveJob: boolean;
  showLiveBlock: boolean;
  activeTrace: TurnTrace | null;
  live: Live;
  mergedLiveSurfaces: A2UiSurface[];
  hydratedSubmittedSurfaces: Record<string, string>;
  liveCustomEvents: CustomEventEntry[];
  rawEvents: RawEventEntry[];
  notice: string;
  atBottom: boolean;
  onScrollToBottom: () => void;
  onApprovalResolved: () => void;
  onArtifact: (value: Artifact) => void;
  onSurfaceRespond: (surfaceId: string, message: string, summary: string) => void;
  onRegenerate: (promptText: string) => void;
  releasingBrowser: boolean;
  onReleaseBrowserTakeover: (sessionId: string) => void;
}) {
  const liveSplit = () => {
    const trace = props.activeTrace;
    return trace ? splitTurnSteps(trace) : null;
  };

  const latestFallbackTool = () => {
    const tools = props.live.tools;
    const last = tools[tools.length - 1];
    return last ? last.tool : null;
  };

  return (
    <>
      <div class="relative flex min-h-0 flex-1 flex-col">
        <ConversationWidthControls width={props.chatWidth} onChange={props.onChatWidthChange} />
        <TurnNavigator
          turns={props.navTurns}
          activeIndex={props.activeTurnIndex}
          onSelect={props.onSelectTurn}
        />
        <div
          ref={(el) => props.onScrollRef(el)}
          onScroll={() => props.onScroll()}
          class="flex min-h-0 flex-1 flex-col overflow-y-auto"
        >
          <div class="mx-auto flex w-full max-w-[var(--prx-chat-width,780px)] flex-1 flex-col gap-7 px-5 py-8 sm:px-8">
            <Show when={props.loading}>
              <div
                class="mx-auto my-auto flex items-center gap-2 text-sm text-secondary"
                role="status"
              >
                <span class="h-2 w-2 animate-pulse rounded-full bg-accent" />
                <span>{t("common.loading")}</span>
              </div>
            </Show>

            <Show when={props.error}>
              <p role="alert" class="rounded-xl bg-danger/10 px-4 py-3 text-sm text-danger">
                {t("state.loadFailed")}
              </p>
            </Show>

            <For
              each={props.messages}
              keyed={(message) => message.message_id ?? `${message.role}:${message.timestamp}`}
            >
              {(message, index) => {
                const isUser = () => message().role === "user";
                const msgKey = () => message().message_id || `${index()}-${message().timestamp}`;
                const trace = () => (!isUser() ? props.pairedTraces.get(index()) : undefined);
                const isCopied = () => props.copiedKey === msgKey();
                const userTurnIndex = () => props.userTurnIndexByMsg.get(index());
                const isLatestAssistant = () => !isUser() && index() === props.latestAssistantIndex;
                const regeneratePrompt = () =>
                  isLatestAssistant() ? findLatestUserPromptBefore(props.messages, index()) : null;
                return (
                  <article
                    data-turn-index={userTurnIndex()}
                    class={`group min-w-0 ${
                      isUser()
                        ? "ms-auto max-w-[82%] rounded-2xl bg-subtle px-4 py-3 text-primary"
                        : "w-full py-0.5"
                    }`}
                  >
                    <Show when={!isUser() && trace()}>
                      {(tr) => (
                        <TurnProcess
                          trace={tr()}
                          live={false}
                          detailLevel={props.detailLevel}
                          isLatestSettled={isLatestAssistant()}
                          sessionId={props.sessionId}
                          onApprovalResolved={props.onApprovalResolved}
                          onArtifact={props.onArtifact}
                        />
                      )}
                    </Show>

                    <div class={isUser() ? "text-[0.9375rem] leading-relaxed" : "leading-[1.72]"}>
                      <Show
                        when={isUser() ? parseA2UiUserSubmission(message().content) : null}
                        fallback={
                          <MarkdownAst text={message().content} onArtifact={props.onArtifact} />
                        }
                      >
                        {(sub) => (
                          <div class="grid gap-1.5">
                            <div class="flex items-center gap-1.5 text-[0.75rem] font-medium text-secondary">
                              <Icon icon={ListChecks} size={13} class="shrink-0 text-accent" />
                              <span class="truncate">
                                {sub().title ??
                                  t(sub().kind === "form" ? "a2ui.badgeForm" : "a2ui.badgeChoices")}
                              </span>
                            </div>
                            <Show
                              when={sub().kind === "form" && sub().entries.length > 0}
                              fallback={
                                <p class="text-[0.9rem] font-medium text-primary">
                                  {sub().summary}
                                </p>
                              }
                            >
                              <dl class="grid gap-1 text-[0.84rem]">
                                <For each={sub().entries}>
                                  {(entry) => (
                                    <div class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                                      <dt class="text-secondary">{entry.label}:</dt>
                                      <dd class="font-medium text-primary">{entry.value}</dd>
                                    </div>
                                  )}
                                </For>
                              </dl>
                            </Show>
                          </div>
                        )}
                      </Show>
                    </div>

                    <Show when={!isUser() && trace()}>
                      {(tr) => {
                        const surfaces = () => extractSurfacesFromTrace(tr());
                        return (
                          <Show when={surfaces().length > 0}>
                            <div class="mt-2 grid gap-2">
                              <For each={surfaces()}>
                                {(surface) => (
                                  <A2UiSurfaceCard
                                    surface={surface}
                                    busy={props.busy}
                                    submittedSummary={
                                      props.hydratedSubmittedSurfaces[surface.surface_id]
                                    }
                                    onRespond={(msg, summary) =>
                                      props.onSurfaceRespond(surface.surface_id, msg, summary)
                                    }
                                    onArtifact={props.onArtifact}
                                  />
                                )}
                              </For>
                            </div>
                          </Show>
                        );
                      }}
                    </Show>

                    <footer
                      class={`mt-2 flex flex-wrap items-center gap-1 transition-opacity ${
                        isUser()
                          ? "justify-end opacity-0 group-hover:opacity-100"
                          : "opacity-75 group-hover:opacity-100"
                      }`}
                    >
                      <button
                        type="button"
                        onClick={() => props.onCopyMessage(msgKey(), message().content)}
                        class="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[0.75rem] text-secondary transition-colors hover:bg-subtle hover:text-primary"
                      >
                        <Icon
                          icon={isCopied() ? Check : Copy}
                          size={12}
                          class={isCopied() ? "text-success" : undefined}
                        />
                        <span>{isCopied() ? t("chat.copied") : t("chat.copy")}</span>
                      </button>

                      <Show when={!props.busy ? regeneratePrompt() : null}>
                        {(promptText) => (
                          <button
                            type="button"
                            onClick={() => props.onRegenerate(promptText())}
                            class="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[0.75rem] text-secondary transition-colors hover:bg-subtle hover:text-primary"
                          >
                            <Icon icon={RotateCcw} size={12} />
                            <span>{t("chat.regenerate")}</span>
                          </button>
                        )}
                      </Show>

                      <Show when={!isUser() && trace()}>
                        {(tr) => <TurnUsagePill trace={tr()} />}
                      </Show>

                      <SlotHost
                        slot="chat.messageAction"
                        context={{
                          sessionId: props.sessionId,
                          role: message().role,
                          messageId: message().message_id,
                        }}
                      />
                    </footer>
                  </article>
                );
              }}
            </For>

            <Show when={props.showLiveBlock}>
              <section aria-live="polite" class="min-w-0 py-0.5">
                <Show
                  when={props.activeTrace}
                  fallback={
                    <div class="grid gap-3">
                      <Show when={props.live.gap}>
                        <p class="text-sm text-warning">{t("chat.streamGap")}</p>
                      </Show>
                      <Show when={props.live.tools.length > 0}>
                        <div class="flex flex-wrap gap-1.5">
                          <For each={props.live.tools}>
                            {(item) => (
                              <span class="rounded-full bg-subtle px-3 py-1 font-mono text-[0.75rem] text-secondary">
                                <bdi>{item.tool}</bdi> · <bdi>{item.phase}</bdi>
                              </span>
                            )}
                          </For>
                        </div>
                      </Show>
                      <Show when={props.live.text}>
                        <div class="leading-[1.72]">
                          <MarkdownAst text={props.live.text} onArtifact={props.onArtifact} />
                        </div>
                      </Show>
                      <RunningStatusRow fallbackTool={latestFallbackTool()} />
                    </div>
                  }
                >
                  {(trace) => (
                    <div class="grid gap-2">
                      <TurnProcess
                        trace={trace()}
                        live={true}
                        detailLevel={props.detailLevel}
                        sessionId={props.sessionId}
                        onApprovalResolved={props.onApprovalResolved}
                        onArtifact={props.onArtifact}
                      />
                      <Show when={liveSplit()?.tailText}>
                        {(text) => (
                          <div class="leading-[1.72]">
                            <MarkdownAst text={text()} onArtifact={props.onArtifact} />
                          </div>
                        )}
                      </Show>
                      <Show when={props.mergedLiveSurfaces.length > 0}>
                        <div class="grid gap-2">
                          <For each={props.mergedLiveSurfaces}>
                            {(surface) => (
                              <A2UiSurfaceCard
                                surface={surface}
                                busy={props.busy}
                                submittedSummary={
                                  props.hydratedSubmittedSurfaces[surface.surface_id]
                                }
                                onRespond={(msg, summary) =>
                                  props.onSurfaceRespond(surface.surface_id, msg, summary)
                                }
                                onArtifact={props.onArtifact}
                              />
                            )}
                          </For>
                        </div>
                      </Show>
                      <Show when={props.liveCustomEvents.length > 0}>
                        <div class="grid gap-1.5">
                          <For each={props.liveCustomEvents}>
                            {(evt) => <CustomEventCard event={evt} />}
                          </For>
                        </div>
                      </Show>
                      <Show when={props.detailLevel === "detailed" && props.rawEvents.length > 0}>
                        <div class="font-mono text-[0.72rem] text-secondary/75">
                          {t("a2ui.rawEvents", { count: props.rawEvents.length })}
                        </div>
                      </Show>
                      <Show when={trace().error}>
                        {(err) => (
                          <p
                            role="alert"
                            class="rounded-xl border border-danger/25 bg-danger/8 px-3.5 py-2.5 font-mono text-[0.8rem] text-danger"
                          >
                            {err()}
                          </p>
                        )}
                      </Show>
                      <Show when={trace().status === "running" || props.hasActiveJob}>
                        <RunningStatusRow startedAt={trace().started_at} trace={trace()} />
                      </Show>
                    </div>
                  )}
                </Show>
              </section>
            </Show>

            <Show when={props.notice}>
              <p
                role="status"
                class="whitespace-pre-wrap break-words rounded-xl bg-subtle px-4 py-3 text-sm text-secondary"
              >
                {props.notice}
              </p>
            </Show>
          </div>
        </div>

        <Show when={!props.atBottom}>
          <div class="pointer-events-none absolute inset-x-0 bottom-3">
            <div class="mx-auto flex w-full max-w-[var(--prx-chat-width,780px)] justify-end px-5 sm:px-8">
              <button
                type="button"
                aria-label={t("chat.scrollToBottom")}
                title={t("chat.scrollToBottom")}
                onClick={() => props.onScrollToBottom()}
                class="pointer-events-auto inline-flex h-9 w-9 items-center justify-center rounded-full border border-line bg-card/95 text-secondary shadow-[var(--prx-shadow-md)] backdrop-blur-xs transition-all hover:border-input-border hover:text-primary"
              >
                <Icon icon={ArrowDown} size={16} />
              </button>
            </div>
          </div>
        </Show>
      </div>

      <Show when={browserTakeoverNotice()}>
        {(banner) => {
          const isRequested = () => banner().state === "takeover_requested";
          return (
            <div class="mx-auto w-full max-w-[var(--prx-chat-width,780px)] px-5 pb-1.5 sm:px-8">
              <section
                role="alert"
                class={`flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3 py-2 shadow-[var(--prx-shadow-sm)] ${
                  isRequested()
                    ? "border-warning/45 bg-warning/12"
                    : "border-success/35 bg-success/10"
                }`}
              >
                <div class="flex min-w-0 flex-1 items-center gap-2">
                  <Show
                    when={isRequested()}
                    fallback={<Icon icon={Hand} size={14} class="shrink-0 text-success" />}
                  >
                    <span class="h-2 w-2 shrink-0 animate-pulse rounded-full bg-warning" />
                    <Icon icon={TriangleAlert} size={14} class="shrink-0 text-warning" />
                  </Show>
                  <div class="min-w-0 flex-1">
                    <p class="truncate text-[0.78rem] font-semibold text-primary">
                      {isRequested()
                        ? t("browser.takeoverBannerTitle")
                        : t("browser.takeoverHumanTitle")}
                    </p>
                    <Show when={banner().reason}>
                      <p class="truncate text-[0.74rem] text-secondary">{banner().reason}</p>
                    </Show>
                  </div>
                </div>
                <div class="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => openBrowserDrawer(banner().sessionId || undefined)}
                    class="inline-flex h-7 items-center gap-1 rounded-lg border border-line bg-card px-2.5 text-[0.75rem] font-medium text-primary transition-colors hover:bg-subtle"
                  >
                    <Icon icon={Globe} size={12} class="text-accent" />
                    <span>{t("browser.openLiveBrowser")}</span>
                  </button>
                  <Show when={banner().sessionId}>
                    <button
                      type="button"
                      disabled={props.releasingBrowser}
                      onClick={() => props.onReleaseBrowserTakeover(banner().sessionId)}
                      class="inline-flex h-7 items-center gap-1 rounded-lg bg-accent px-2.5 text-[0.75rem] font-medium text-accent-ink transition-opacity hover:opacity-90 disabled:opacity-50"
                    >
                      <Icon icon={Bot} size={12} />
                      <span>{t("browser.handBack")}</span>
                    </button>
                  </Show>
                </div>
              </section>
            </div>
          );
        }}
      </Show>
    </>
  );
}
