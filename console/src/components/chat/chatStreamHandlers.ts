import type { Setter } from "solid-js";
import { t } from "../../i18n";
import {
  type A2UiSurface,
  type ActivitySnapshot,
  applyActivityPatch,
  type CustomEventEntry,
  mergeSurfaces,
  parseA2UiSurface,
  parseActivitySnapshot,
  type RawEventEntry,
} from "../../lib/a2ui";
import {
  applyStepDelta,
  applyStepUpsert,
  type ChatMessage,
  type ContextMeterSnapshot,
  type SessionStreamHandlers,
  type TurnTrace,
} from "../../lib/chatTrace";
import { sessions } from "../../lib/store";
import {
  activeBrowserSessionId,
  openBrowserDrawer,
  setBrowserTakeoverNotice,
} from "../../lib/workspace";
import {
  emptyLive,
  type Live,
  makeFallbackRunningTrace,
  traceContentScore,
  upsertTraceList,
} from "./chatHelpers";

export function buildChatSessionStreamHandlers(ctx: {
  sessionId: string;
  isCurrent: () => boolean;
  getActiveTrace: () => TurnTrace | null;
  setActiveTrace: Setter<TurnTrace | null>;
  setTraces: Setter<TurnTrace[]>;
  setContextMeter: Setter<ContextMeterSnapshot | null>;
  setMessages: Setter<ChatMessage[]>;
  setDismissedActivityId: Setter<string | null>;
  setLiveActivity: Setter<ActivitySnapshot | null>;
  setLiveSurfaces: Setter<A2UiSurface[]>;
  setLiveCustomEvents: Setter<CustomEventEntry[]>;
  setRawEvents: Setter<RawEventEntry[]>;
  setLive: Setter<Live>;
  setNotice: Setter<string>;
  nextEventId: (prefix: string) => string;
  runLiveClientAction: (raw: unknown, fallbackId?: string) => void;
  refreshSession: () => void;
}): SessionStreamHandlers {
  return {
    onSnapshot: ({ active, context }) => {
      if (!ctx.isCurrent()) return;
      if (context !== undefined) ctx.setContextMeter(context ?? null);
      if (active) {
        ctx.setActiveTrace((prev) => {
          if (
            prev &&
            prev.run_id === active.run_id &&
            prev.status === "running" &&
            traceContentScore(prev) > traceContentScore(active)
          ) {
            return prev;
          }
          return active;
        });
      } else if (ctx.getActiveTrace()?.status === "running") {
        ctx.setActiveTrace(null);
        ctx.refreshSession();
      }
    },
    onMessagesSnapshot: ({ messages: snapshotMessages }) => {
      if (!ctx.isCurrent() || snapshotMessages.length === 0) return;
      ctx.setMessages((prev) =>
        JSON.stringify(prev) === JSON.stringify(snapshotMessages) ? prev : snapshotMessages,
      );
    },
    onActivity: (event) => {
      if (!ctx.isCurrent()) return;
      ctx.setDismissedActivityId(null);
      if (event.kind === "snapshot") {
        const parsed = parseActivitySnapshot(event.content, {
          messageId: event.messageId,
          activityType: event.activityType,
          timestamp: event.timestamp,
        });
        if (!parsed) return;
        ctx.setLiveActivity((prev) => {
          if (event.replace || !prev || prev.messageId !== parsed.messageId) {
            return parsed;
          }
          return {
            ...prev,
            ...parsed,
            items: parsed.items.length > 0 ? parsed.items : prev.items,
          };
        });
      } else {
        ctx.setLiveActivity((prev) => {
          if (prev && prev.messageId !== event.messageId) {
            // Do not corrupt an explicit PLAN snapshot with an EXECUTION delta from a different messageId.
            if (prev.activityType === "PLAN") return prev;
          }
          return applyActivityPatch(prev, event.patch, {
            messageId: event.messageId,
            activityType: event.activityType,
            timestamp: event.timestamp,
          });
        });
      }
    },
    onCustom: ({ name, value, timestamp }) => {
      if (!ctx.isCurrent()) return;
      if (name === "a2ui.surface") {
        const parsed = parseA2UiSurface(value);
        if (parsed) {
          ctx.setLiveSurfaces((prev) => mergeSurfaces([prev, [parsed]]));
        }
        return;
      }
      if (name === "agui.client_action") {
        ctx.runLiveClientAction(value);
        return;
      }
      if (name === "browser.takeover_requested") {
        const data = value && typeof value === "object" ? (value as Record<string, unknown>) : {};
        const sid =
          (typeof data.session_id === "string" && data.session_id.trim()) ||
          (typeof data.sessionId === "string" && data.sessionId.trim()) ||
          activeBrowserSessionId() ||
          "";
        const reason =
          (typeof data.reason === "string" && data.reason.trim()) ||
          t("browser.takeoverDefaultReason");
        const url = typeof data.url === "string" ? data.url : undefined;
        const title = typeof data.title === "string" ? data.title : undefined;
        setBrowserTakeoverNotice({
          sessionId: sid,
          reason,
          url,
          title,
          state: "takeover_requested",
        });
        openBrowserDrawer(sid || undefined);
        return;
      }
      if (name === "browser.takeover_resolved") {
        const data = value && typeof value === "object" ? (value as Record<string, unknown>) : {};
        const sid =
          (typeof data.session_id === "string" && data.session_id.trim()) ||
          (typeof data.sessionId === "string" && data.sessionId.trim()) ||
          "";
        setBrowserTakeoverNotice((prev) => {
          if (!prev) return null;
          if (!sid || prev.sessionId === sid) return null;
          return prev;
        });
        return;
      }
      const entry: CustomEventEntry = {
        id: ctx.nextEventId("custom"),
        name,
        value,
        timestamp,
      };
      ctx.setLiveCustomEvents((prev) => [...prev.slice(-19), entry]);
    },
    onRaw: ({ event, source, timestamp }) => {
      if (!ctx.isCurrent()) return;
      const entry: RawEventEntry = {
        id: ctx.nextEventId("raw"),
        event,
        source,
        timestamp,
      };
      ctx.setRawEvents((prev) => [...prev.slice(-49), entry]);
    },
    onContextUpdate: (context) => {
      if (!ctx.isCurrent()) return;
      ctx.setContextMeter(context);
    },
    onTurnStarted: ({ trace }) => {
      if (!ctx.isCurrent()) return;
      ctx.setLive(emptyLive());
      ctx.setLiveSurfaces([]);
      ctx.setLiveCustomEvents([]);
      ctx.setNotice("");
      ctx.setActiveTrace(trace);
    },
    onStepUpsert: ({ run_id, step }) => {
      if (!ctx.isCurrent()) return;
      if (step.kind === "tool" && step.status === "succeeded" && step.result) {
        if (step.name === "render_ui") {
          const parsed = parseA2UiSurface(step.result);
          if (parsed) {
            ctx.setLiveSurfaces((prev) =>
              mergeSurfaces([
                prev,
                [parsed.tool_call_id ? parsed : { ...parsed, tool_call_id: step.tool_call_id }],
              ]),
            );
          }
        } else if (step.name === "ui_action") {
          ctx.runLiveClientAction(step.result, step.tool_call_id);
        }
      }
      ctx.setActiveTrace((prev) => {
        const base =
          prev && prev.run_id === run_id ? prev : makeFallbackRunningTrace(ctx.sessionId, run_id);
        return applyStepUpsert(base, step);
      });
    },
    onReasoningDelta: ({ run_id, step_id, delta }) => {
      if (!ctx.isCurrent()) return;
      ctx.setActiveTrace((prev) => {
        const base =
          prev && prev.run_id === run_id ? prev : makeFallbackRunningTrace(ctx.sessionId, run_id);
        return applyStepDelta(base, step_id, "reasoning", delta);
      });
    },
    onTextDelta: ({ run_id, step_id, delta }) => {
      if (!ctx.isCurrent()) return;
      ctx.setActiveTrace((prev) => {
        const base =
          prev && prev.run_id === run_id ? prev : makeFallbackRunningTrace(ctx.sessionId, run_id);
        return applyStepDelta(base, step_id, "text", delta);
      });
    },
    onTurnFinished: ({ trace }) => {
      if (!ctx.isCurrent()) return;
      ctx.setTraces((prev) => upsertTraceList(prev, trace));
      ctx.setActiveTrace(trace);
      ctx.setLive(emptyLive());
      ctx.refreshSession();
      void sessions.refresh();
    },
  };
}
