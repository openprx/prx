import {
  applyStepDelta,
  applyStepUpsert,
  type ChatMessage,
  type ContextMeterSnapshot,
  MAX_DELTA_CHARS,
  type TurnTrace,
  type TurnTraceCompactionStep,
  type TurnTraceReasoningStep,
  type TurnTraceRetryStep,
  type TurnTraceStatus,
  type TurnTraceStep,
  type TurnTraceTextStep,
  type TurnTraceToolStatus,
  type TurnTraceToolStep,
  type TurnTraceUsage,
} from "./chatTrace";

export function parseTimestampMs(iso?: string | null): number | undefined {
  if (!iso) return undefined;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : undefined;
}

export function traceElapsedMs(trace: TurnTrace, nowMs?: number): number | undefined {
  if (typeof trace.duration_ms === "number" && Number.isFinite(trace.duration_ms)) {
    return Math.max(0, trace.duration_ms);
  }
  const start = parseTimestampMs(trace.started_at);
  if (start === undefined) return undefined;
  const end = parseTimestampMs(trace.finished_at) ?? nowMs;
  if (end === undefined) return undefined;
  return Math.max(0, end - start);
}

export function stepElapsedMs(
  step: TurnTraceReasoningStep | TurnTraceToolStep,
  nowMs?: number,
): number | undefined {
  if (typeof step.duration_ms === "number" && Number.isFinite(step.duration_ms)) {
    return Math.max(0, step.duration_ms);
  }
  const start = parseTimestampMs(step.started_at);
  if (start === undefined) return undefined;
  const end = parseTimestampMs(step.finished_at) ?? (step.status === "running" ? nowMs : undefined);
  if (end === undefined) return undefined;
  return Math.max(0, end - start);
}

export function usageTotalTokens(usage?: TurnTraceUsage | null): number {
  if (!usage) return 0;
  if (typeof usage.total_tokens === "number" && Number.isFinite(usage.total_tokens)) {
    return Math.max(0, usage.total_tokens);
  }
  const prompt = usage.prompt_tokens ?? 0;
  const completion = usage.completion_tokens ?? 0;
  return Math.max(0, prompt + completion);
}

export function splitTurnSteps(trace: TurnTrace): {
  processSteps: TurnTraceStep[];
  tailText: string;
} {
  const steps = trace.steps;
  let lastNonTextIndex = -1;
  for (let i = steps.length - 1; i >= 0; i--) {
    const step = steps[i];
    if (step && step.kind !== "text") {
      lastNonTextIndex = i;
      break;
    }
  }
  const processSteps = steps.slice(0, lastNonTextIndex + 1);
  const tailSteps = steps.slice(lastNonTextIndex + 1);
  const tailText = tailSteps
    .map((step) => (step.kind === "text" ? step.text : ""))
    .filter(Boolean)
    .join("\n\n");
  return { processSteps, tailText };
}

export type SessionStreamActivityEvent =
  | {
      kind: "snapshot";
      messageId: string;
      activityType: "PLAN" | "EXECUTION";
      content: unknown;
      replace: boolean;
      timestamp: string;
    }
  | {
      kind: "delta";
      messageId: string;
      activityType: "PLAN" | "EXECUTION";
      patch: Array<{ op: string; path: string; value?: unknown }>;
      timestamp: string;
    };

export type SessionStreamHandlers = {
  onSnapshot?: (payload: {
    session_id: string;
    active: TurnTrace | null;
    context?: ContextMeterSnapshot | null;
  }) => void;
  onMessagesSnapshot?: (payload: { messages: ChatMessage[]; timestamp: string }) => void;
  onActivity?: (payload: SessionStreamActivityEvent) => void;
  onCustom?: (payload: { name: string; value: unknown; timestamp: string }) => void;
  onRaw?: (payload: { event: Record<string, unknown>; source?: string; timestamp: string }) => void;
  onContextUpdate?: (context: ContextMeterSnapshot | null) => void;
  onTurnStarted?: (payload: { trace: TurnTrace }) => void;
  onStepUpsert?: (payload: { run_id: string; step: TurnTraceStep }) => void;
  onReasoningDelta?: (payload: { run_id: string; step_id: string; delta: string }) => void;
  onTextDelta?: (payload: { run_id: string; step_id: string; delta: string }) => void;
  onTurnFinished?: (payload: { trace: TurnTrace }) => void;
};

type AgUiFrame = {
  type: string;
  threadId?: string;
  runId?: string;
  timestamp?: number | string;
  messageId?: string;
  role?: string;
  delta?: unknown;
  toolCallId?: string;
  toolCallName?: string;
  parentMessageId?: string;
  content?: unknown;
  status?: string;
  duration_ms?: number;
  stepName?: string;
  metadata?: Record<string, unknown>;
  messages?: Array<{
    id?: string;
    message_id?: string;
    role?: string;
    content?: unknown;
    timestamp?: number | string;
  }>;
  activityType?: string;
  replace?: boolean;
  patch?: Array<{ op: string; path: string; value?: unknown }>;
  name?: string;
  value?: unknown;
  event?: Record<string, unknown>;
  source?: string;
  snapshot?: {
    session_id?: string;
    active?: TurnTrace | null;
    context?: ContextMeterSnapshot | null;
  };
  result?: {
    status?: string;
    duration_ms?: number | null;
    provider?: string | null;
    model?: string | null;
    usage?: TurnTraceUsage | null;
    assistant_message_id?: string | null;
    decision_id?: string | null;
    error?: string | null;
  };
  message?: string;
};

function toIsoTimestamp(value?: number | string): string {
  if (typeof value === "string" && value.trim()) return value;
  if (typeof value === "number" && Number.isFinite(value)) {
    const ms = value < 1e12 ? value * 1000 : value;
    return new Date(ms).toISOString();
  }
  return new Date().toISOString();
}

function normalizeToolStatus(status?: string): TurnTraceToolStatus {
  const lower = (status ?? "").trim().toLowerCase();
  if (lower === "failed" || lower === "error") return "failed";
  if (lower === "denied") return "denied";
  if (lower === "cancelled" || lower === "canceled") return "cancelled";
  if (lower === "awaiting_approval" || lower === "pending_approval") return "awaiting_approval";
  if (lower === "running" || lower === "in_progress") return "running";
  return "succeeded";
}

function normalizeTurnStatus(status?: string): TurnTraceStatus {
  const lower = (status ?? "").trim().toLowerCase();
  if (lower === "failed" || lower === "error") return "failed";
  if (lower === "cancelled" || lower === "canceled") return "cancelled";
  if (lower === "awaiting_approval" || lower === "pending_approval") return "awaiting_approval";
  if (lower === "running") return "running";
  return "completed";
}

function createAgUiDispatcher(sessionId: string, handlers: SessionStreamHandlers) {
  let currentTrace: TurnTrace | null = null;
  let activeThinkingId: string | null = null;
  let activeTextId: string | null = null;
  let stepSeq = 0;

  const nextId = (prefix: string) => `${prefix}-${++stepSeq}`;

  const ensureTrace = (runId?: string, threadId?: string, timestamp?: number | string) => {
    const targetRunId = runId || currentTrace?.run_id || `run-${Date.now()}`;
    if (!currentTrace || (runId && currentTrace.run_id !== runId)) {
      currentTrace = {
        run_id: targetRunId,
        session_id: threadId || sessionId,
        status: "running",
        started_at: toIsoTimestamp(timestamp),
        steps: [],
      };
    }
    return currentTrace;
  };

  return (frame: AgUiFrame) => {
    if (!frame || typeof frame.type !== "string") return;
    const nowIso = toIsoTimestamp(frame.timestamp);

    switch (frame.type) {
      case "STATE_SNAPSHOT": {
        const snap = frame.snapshot;
        if (!snap) return;
        currentTrace = snap.active ? { ...snap.active, steps: [...snap.active.steps] } : null;
        handlers.onSnapshot?.({
          session_id: snap.session_id || sessionId,
          active: currentTrace,
          context: snap.context ?? null,
        });
        if (snap.context !== undefined) {
          handlers.onContextUpdate?.(snap.context ?? null);
        }
        return;
      }

      case "STATE_DELTA": {
        if (!Array.isArray(frame.delta)) return;
        for (const entry of frame.delta) {
          if (!entry || typeof entry !== "object") continue;
          const patch = entry as { op?: string; path?: string; value?: unknown };
          if (patch.path === "/context") {
            if (patch.op === "remove" || patch.value === null) {
              handlers.onContextUpdate?.(null);
            } else if (patch.value && typeof patch.value === "object") {
              handlers.onContextUpdate?.(patch.value as ContextMeterSnapshot);
            }
          } else if (patch.path === "/active") {
            if (patch.op === "remove" || patch.value === null) {
              currentTrace = null;
              handlers.onSnapshot?.({ session_id: sessionId, active: null });
            } else if (patch.value && typeof patch.value === "object") {
              currentTrace = patch.value as TurnTrace;
              handlers.onSnapshot?.({ session_id: sessionId, active: currentTrace });
            }
          }
        }
        return;
      }

      case "RUN_STARTED": {
        activeThinkingId = null;
        activeTextId = null;
        currentTrace = {
          run_id: frame.runId || `run-${Date.now()}`,
          session_id: frame.threadId || sessionId,
          status: "running",
          started_at: nowIso,
          steps: [],
        };
        handlers.onTurnStarted?.({ trace: currentTrace });
        return;
      }

      case "THINKING_START": {
        ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        return;
      }

      case "THINKING_TEXT_MESSAGE_START": {
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const stepId = frame.messageId || nextId("reasoning");
        activeThinkingId = stepId;
        const step: TurnTraceReasoningStep = {
          id: stepId,
          kind: "reasoning",
          status: "running",
          text: "",
          started_at: nowIso,
        };
        currentTrace = applyStepUpsert(trace, step);
        handlers.onStepUpsert?.({ run_id: trace.run_id, step });
        return;
      }

      case "THINKING_TEXT_MESSAGE_CONTENT": {
        if (typeof frame.delta !== "string" || !frame.delta) return;
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const stepId = frame.messageId || activeThinkingId || nextId("reasoning");
        activeThinkingId = stepId;
        currentTrace = applyStepDelta(trace, stepId, "reasoning", frame.delta);
        handlers.onReasoningDelta?.({ run_id: trace.run_id, step_id: stepId, delta: frame.delta });
        return;
      }

      case "THINKING_TEXT_MESSAGE_END":
      case "THINKING_END": {
        if (!currentTrace) return;
        const targetId = frame.messageId || activeThinkingId;
        const existing = targetId
          ? currentTrace.steps.find((s) => s.kind === "reasoning" && s.id === targetId)
          : [...currentTrace.steps]
              .reverse()
              .find((s) => s.kind === "reasoning" && s.status === "running");
        if (existing && existing.kind === "reasoning") {
          const startedMs = parseTimestampMs(existing.started_at);
          const endMs = parseTimestampMs(nowIso);
          const doneStep: TurnTraceReasoningStep = {
            ...existing,
            status: "done",
            finished_at: nowIso,
            duration_ms:
              existing.duration_ms ??
              (startedMs !== undefined && endMs !== undefined
                ? Math.max(0, endMs - startedMs)
                : null),
          };
          currentTrace = applyStepUpsert(currentTrace, doneStep);
          handlers.onStepUpsert?.({ run_id: currentTrace.run_id, step: doneStep });
        }
        if (!frame.messageId || frame.messageId === activeThinkingId) {
          activeThinkingId = null;
        }
        return;
      }

      case "TOOL_CALL_START": {
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const callId = frame.toolCallId || nextId("tool");
        const existing = trace.steps.find(
          (s): s is TurnTraceToolStep =>
            s.kind === "tool" && (s.tool_call_id === callId || s.id === callId),
        );
        const step: TurnTraceToolStep = existing
          ? {
              ...existing,
              name: frame.toolCallName || existing.name,
              status: "running",
            }
          : {
              id: callId,
              kind: "tool",
              tool_call_id: callId,
              name: frame.toolCallName || "tool",
              args: "",
              status: "running",
              started_at: nowIso,
            };
        currentTrace = applyStepUpsert(trace, step);
        handlers.onStepUpsert?.({ run_id: trace.run_id, step });
        return;
      }

      case "TOOL_CALL_ARGS": {
        if (typeof frame.delta !== "string" || !frame.delta) return;
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const callId = frame.toolCallId || nextId("tool");
        const existing = trace.steps.find(
          (s): s is TurnTraceToolStep =>
            s.kind === "tool" && (s.tool_call_id === callId || s.id === callId),
        );
        const prevArgs = existing?.args ?? "";
        const nextArgs =
          prevArgs.length >= MAX_DELTA_CHARS
            ? prevArgs
            : (prevArgs + frame.delta).slice(0, MAX_DELTA_CHARS);
        const step: TurnTraceToolStep = existing
          ? { ...existing, args: nextArgs }
          : {
              id: callId,
              kind: "tool",
              tool_call_id: callId,
              name: frame.toolCallName || "tool",
              args: nextArgs,
              status: "running",
              started_at: nowIso,
            };
        currentTrace = applyStepUpsert(trace, step);
        handlers.onStepUpsert?.({ run_id: trace.run_id, step });
        return;
      }

      case "TOOL_CALL_END": {
        return;
      }

      case "TOOL_CALL_RESULT": {
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const callId = frame.toolCallId || frame.messageId || nextId("tool");
        const existing = trace.steps.find(
          (s): s is TurnTraceToolStep =>
            s.kind === "tool" && (s.tool_call_id === callId || s.id === callId),
        );
        const contentText =
          typeof frame.content === "string"
            ? frame.content
            : frame.content != null
              ? JSON.stringify(frame.content)
              : null;
        const startedMs = existing ? parseTimestampMs(existing.started_at) : undefined;
        const endMs = parseTimestampMs(nowIso);
        const durationMs =
          typeof frame.duration_ms === "number"
            ? frame.duration_ms
            : (existing?.duration_ms ??
              (startedMs !== undefined && endMs !== undefined
                ? Math.max(0, endMs - startedMs)
                : null));
        const step: TurnTraceToolStep = existing
          ? {
              ...existing,
              status: normalizeToolStatus(frame.status),
              result: contentText ?? existing.result ?? null,
              duration_ms: durationMs,
              finished_at: nowIso,
            }
          : {
              id: callId,
              kind: "tool",
              tool_call_id: callId,
              name: frame.toolCallName || "tool",
              args: "",
              status: normalizeToolStatus(frame.status),
              result: contentText,
              duration_ms: durationMs,
              started_at: nowIso,
              finished_at: nowIso,
            };
        currentTrace = applyStepUpsert(trace, step);
        handlers.onStepUpsert?.({ run_id: trace.run_id, step });
        return;
      }

      case "TEXT_MESSAGE_START": {
        if (frame.role && frame.role !== "assistant") return;
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const stepId = frame.messageId || nextId("text");
        activeTextId = stepId;
        const step: TurnTraceTextStep = {
          id: stepId,
          kind: "text",
          text: "",
          started_at: nowIso,
        };
        currentTrace = applyStepUpsert(trace, step);
        handlers.onStepUpsert?.({ run_id: trace.run_id, step });
        return;
      }

      case "TEXT_MESSAGE_CONTENT": {
        if (typeof frame.delta !== "string" || !frame.delta) return;
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const stepId = frame.messageId || activeTextId || nextId("text");
        activeTextId = stepId;
        currentTrace = applyStepDelta(trace, stepId, "text", frame.delta);
        handlers.onTextDelta?.({ run_id: trace.run_id, step_id: stepId, delta: frame.delta });
        return;
      }

      case "TEXT_MESSAGE_END": {
        if (!frame.messageId || frame.messageId === activeTextId) {
          activeTextId = null;
        }
        return;
      }

      case "STEP_STARTED":
      case "STEP_FINISHED": {
        const trace = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const meta = frame.metadata ?? {};
        const stepName = (frame.stepName ?? "").trim().toLowerCase();
        if (stepName === "retry") {
          const attempt = typeof meta.attempt === "number" ? meta.attempt : 1;
          const stepId = typeof meta.step_id === "string" ? meta.step_id : `retry-${attempt}`;
          const step: TurnTraceRetryStep = {
            id: stepId,
            kind: "retry",
            attempt,
            retry_class:
              typeof meta.retry_class === "string"
                ? meta.retry_class
                : typeof meta.reason === "string"
                  ? meta.reason
                  : "retry",
            wait_ms: typeof meta.wait_ms === "number" ? meta.wait_ms : null,
            started_at: nowIso,
          };
          currentTrace = applyStepUpsert(trace, step);
          handlers.onStepUpsert?.({ run_id: trace.run_id, step });
        } else if (stepName === "compaction") {
          const stepId = typeof meta.step_id === "string" ? meta.step_id : nextId("compaction");
          const step: TurnTraceCompactionStep = {
            id: stepId,
            kind: "compaction",
            turns_before: typeof meta.turns_before === "number" ? meta.turns_before : 0,
            turns_after: typeof meta.turns_after === "number" ? meta.turns_after : 0,
            tokens_before: typeof meta.tokens_before === "number" ? meta.tokens_before : 0,
            tokens_after: typeof meta.tokens_after === "number" ? meta.tokens_after : 0,
            started_at: nowIso,
          };
          currentTrace = applyStepUpsert(trace, step);
          handlers.onStepUpsert?.({ run_id: trace.run_id, step });
        }
        return;
      }

      case "RUN_FINISHED": {
        const base = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const res = frame.result ?? {};
        const finalizedSteps = base.steps.map((step) =>
          step.kind === "reasoning" && step.status === "running"
            ? { ...step, status: "done" as const, finished_at: step.finished_at ?? nowIso }
            : step,
        );
        const finishedTrace: TurnTrace = {
          ...base,
          status: normalizeTurnStatus(res.status),
          finished_at: nowIso,
          duration_ms: res.duration_ms ?? base.duration_ms ?? null,
          provider: res.provider ?? base.provider ?? null,
          model: res.model ?? base.model ?? null,
          usage: res.usage ?? base.usage ?? null,
          assistant_message_id: res.assistant_message_id ?? base.assistant_message_id ?? null,
          decision_id: res.decision_id ?? base.decision_id ?? null,
          error: res.error ?? base.error ?? null,
          steps: finalizedSteps,
        };
        currentTrace = null;
        activeThinkingId = null;
        activeTextId = null;
        handlers.onTurnFinished?.({ trace: finishedTrace });
        return;
      }

      case "RUN_ERROR": {
        const base = ensureTrace(frame.runId, frame.threadId, frame.timestamp);
        const failedTrace: TurnTrace = {
          ...base,
          status: "failed",
          finished_at: nowIso,
          error: frame.message || base.error || "Run failed",
        };
        currentTrace = null;
        activeThinkingId = null;
        activeTextId = null;
        handlers.onTurnFinished?.({ trace: failedTrace });
        return;
      }

      case "MESSAGES_SNAPSHOT": {
        if (!Array.isArray(frame.messages)) return;
        const normalized: ChatMessage[] = [];
        for (const item of frame.messages) {
          if (!item || typeof item !== "object") continue;
          const role =
            typeof item.role === "string" && item.role.trim() ? item.role.trim() : "assistant";
          const content =
            typeof item.content === "string"
              ? item.content
              : item.content != null
                ? JSON.stringify(item.content)
                : "";
          const msgId =
            typeof item.id === "string" && item.id.trim()
              ? item.id.trim()
              : typeof item.message_id === "string" && item.message_id.trim()
                ? item.message_id.trim()
                : undefined;
          normalized.push({
            role,
            content,
            timestamp: toIsoTimestamp(item.timestamp ?? frame.timestamp),
            ...(msgId ? { message_id: msgId } : {}),
          });
        }
        handlers.onMessagesSnapshot?.({ messages: normalized, timestamp: nowIso });
        return;
      }

      case "ACTIVITY_SNAPSHOT": {
        const rawType = (frame.activityType ?? "PLAN").trim().toUpperCase();
        const activityType = rawType === "EXECUTION" ? "EXECUTION" : "PLAN";
        const messageId =
          typeof frame.messageId === "string" && frame.messageId.trim()
            ? frame.messageId.trim()
            : `activity-${activityType.toLowerCase()}`;
        handlers.onActivity?.({
          kind: "snapshot",
          messageId,
          activityType,
          content: frame.content,
          replace: frame.replace !== false,
          timestamp: nowIso,
        });
        return;
      }

      case "ACTIVITY_DELTA": {
        if (!Array.isArray(frame.patch)) return;
        const rawType = (frame.activityType ?? "PLAN").trim().toUpperCase();
        const activityType = rawType === "EXECUTION" ? "EXECUTION" : "PLAN";
        const messageId =
          typeof frame.messageId === "string" && frame.messageId.trim()
            ? frame.messageId.trim()
            : `activity-${activityType.toLowerCase()}`;
        handlers.onActivity?.({
          kind: "delta",
          messageId,
          activityType,
          patch: frame.patch,
          timestamp: nowIso,
        });
        return;
      }

      case "CUSTOM": {
        const name = typeof frame.name === "string" ? frame.name.trim() : "";
        if (!name) return;
        handlers.onCustom?.({
          name,
          value: frame.value,
          timestamp: nowIso,
        });
        return;
      }

      case "RAW": {
        if (!frame.event || typeof frame.event !== "object" || Array.isArray(frame.event)) return;
        handlers.onRaw?.({
          event: frame.event,
          source: typeof frame.source === "string" ? frame.source : undefined,
          timestamp: nowIso,
        });
        return;
      }
    }
  };
}

function parseEventJson<T>(event: Event): T | null {
  if (!("data" in event) || typeof (event as MessageEvent).data !== "string") return null;
  try {
    return JSON.parse((event as MessageEvent).data) as T;
  } catch {
    return null;
  }
}

export function connectSessionStream(
  sessionId: string,
  handlers: SessionStreamHandlers,
): () => void {
  let closed = false;
  let source: EventSource | undefined;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let backoffMs = 1000;
  let consecutivePreOpenErrors = 0;

  const url = `/api/sessions/${encodeURIComponent(sessionId)}/stream?protocol=ag-ui`;
  const dispatchAgUi = createAgUiDispatcher(sessionId, handlers);

  const scheduleReconnect = () => {
    if (closed) return;
    if (consecutivePreOpenErrors >= 3) return;
    clearTimeout(retryTimer);
    retryTimer = setTimeout(open, backoffMs);
    backoffMs = Math.min(backoffMs * 2, 15_000);
  };

  const open = () => {
    if (closed || typeof EventSource === "undefined") return;
    let opened = false;
    const es = new EventSource(url, { withCredentials: true });
    source = es;

    es.onopen = () => {
      opened = true;
      backoffMs = 1000;
      consecutivePreOpenErrors = 0;
    };

    es.onmessage = (event) => {
      opened = true;
      consecutivePreOpenErrors = 0;
      const frame = parseEventJson<AgUiFrame>(event);
      if (frame && !closed) dispatchAgUi(frame);
    };

    es.addEventListener("snapshot", (event) => {
      opened = true;
      consecutivePreOpenErrors = 0;
      const data = parseEventJson<{
        session_id: string;
        active: TurnTrace | null;
        context?: ContextMeterSnapshot | null;
      }>(event);
      if (data && !closed) {
        handlers.onSnapshot?.(data);
        if (data.context !== undefined) handlers.onContextUpdate?.(data.context ?? null);
      }
    });

    es.addEventListener("turn_started", (event) => {
      const data = parseEventJson<{ trace: TurnTrace }>(event);
      if (data?.trace && !closed) handlers.onTurnStarted?.(data);
    });

    es.addEventListener("step_upsert", (event) => {
      const data = parseEventJson<{ run_id: string; step: TurnTraceStep }>(event);
      if (data?.run_id && data.step && !closed) handlers.onStepUpsert?.(data);
    });

    es.addEventListener("reasoning_delta", (event) => {
      const data = parseEventJson<{ run_id: string; step_id: string; delta: string }>(event);
      if (data?.run_id && data.step_id && typeof data.delta === "string" && !closed) {
        handlers.onReasoningDelta?.(data);
      }
    });

    es.addEventListener("text_delta", (event) => {
      const data = parseEventJson<{ run_id: string; step_id: string; delta: string }>(event);
      if (data?.run_id && data.step_id && typeof data.delta === "string" && !closed) {
        handlers.onTextDelta?.(data);
      }
    });

    es.addEventListener("turn_finished", (event) => {
      const data = parseEventJson<{ trace: TurnTrace }>(event);
      if (data?.trace && !closed) handlers.onTurnFinished?.(data);
    });

    es.onerror = () => {
      es.close();
      if (source === es) source = undefined;
      if (!opened) consecutivePreOpenErrors += 1;
      scheduleReconnect();
    };
  };

  open();

  return () => {
    closed = true;
    clearTimeout(retryTimer);
    source?.close();
    source = undefined;
  };
}

export function pairTracesWithMessages(
  messages: ChatMessage[],
  traces: TurnTrace[],
): Map<number, TurnTrace> {
  const paired = new Map<number, TurnTrace>();
  if (messages.length === 0 || traces.length === 0) return paired;

  const usedTraceIds = new Set<string>();
  const traceByMessageId = new Map<string, TurnTrace>();
  for (const trace of traces) {
    if (trace.assistant_message_id) {
      traceByMessageId.set(trace.assistant_message_id, trace);
    }
  }

  const unmatchedAssistantIndices: number[] = [];
  for (let i = 0; i < messages.length; i++) {
    const msg = messages[i];
    if (msg?.role !== "assistant") continue;
    if (msg.message_id) {
      const exact = traceByMessageId.get(msg.message_id);
      if (exact && !usedTraceIds.has(exact.run_id)) {
        paired.set(i, exact);
        usedTraceIds.add(exact.run_id);
        continue;
      }
    }
    unmatchedAssistantIndices.push(i);
  }

  const unmatchedTraces = traces
    .filter((trace) => !usedTraceIds.has(trace.run_id) && trace.status !== "running")
    .sort((a, b) => {
      const ta = parseTimestampMs(a.started_at) ?? 0;
      const tb = parseTimestampMs(b.started_at) ?? 0;
      return ta - tb;
    });

  if (unmatchedAssistantIndices.length === 0 || unmatchedTraces.length === 0) {
    return paired;
  }

  const count = Math.min(unmatchedAssistantIndices.length, unmatchedTraces.length);
  const msgOffset = unmatchedAssistantIndices.length - count;
  const traceOffset = unmatchedTraces.length - count;
  for (let k = 0; k < count; k++) {
    const msgIdx = unmatchedAssistantIndices[msgOffset + k];
    const trace = unmatchedTraces[traceOffset + k];
    if (msgIdx !== undefined && trace) {
      paired.set(msgIdx, trace);
    }
  }

  return paired;
}

export function summarizeSessionTraces(
  traces: TurnTrace[],
  active: TurnTrace | null,
): {
  turns: number;
  toolSteps: number;
  totalTokens: number;
  cacheReadTokens: number;
} {
  const seen = new Map<string, TurnTrace>();
  for (const trace of traces) {
    seen.set(trace.run_id, trace);
  }
  if (active) {
    seen.set(active.run_id, active);
  }
  let toolSteps = 0;
  let totalTokens = 0;
  let cacheReadTokens = 0;
  for (const trace of seen.values()) {
    for (const step of trace.steps) {
      if (step.kind === "tool") toolSteps += 1;
    }
    totalTokens += usageTotalTokens(trace.usage);
    cacheReadTokens += Math.max(0, trace.usage?.cache_read_input_tokens ?? 0);
  }
  return {
    turns: seen.size,
    toolSteps,
    totalTokens,
    cacheReadTokens,
  };
}
