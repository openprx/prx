export type TurnTraceUsage = {
  prompt_tokens?: number | null;
  completion_tokens?: number | null;
  total_tokens?: number | null;
  cache_read_input_tokens?: number | null;
  cache_creation_input_tokens?: number | null;
  reasoning_tokens?: number | null;
};

export type TurnTraceReasoningStep = {
  id: string;
  kind: "reasoning";
  status: "running" | "done";
  text: string;
  started_at: string;
  finished_at?: string | null;
  duration_ms?: number | null;
};

export type TurnTraceToolStatus =
  | "running"
  | "succeeded"
  | "failed"
  | "denied"
  | "cancelled"
  | "awaiting_approval";

export type TurnTraceToolStep = {
  id: string;
  kind: "tool";
  tool_call_id: string;
  name: string;
  args: string;
  status: TurnTraceToolStatus;
  result?: string | null;
  duration_ms?: number | null;
  started_at: string;
  finished_at?: string | null;
};

export type TurnTraceTextStep = {
  id: string;
  kind: "text";
  text: string;
  started_at: string;
};

export type TurnTraceRetryStep = {
  id: string;
  kind: "retry";
  attempt: number;
  retry_class: string;
  wait_ms?: number | null;
  started_at: string;
};

export type TurnTraceCompactionStep = {
  id: string;
  kind: "compaction";
  turns_before: number;
  turns_after: number;
  tokens_before: number;
  tokens_after: number;
  started_at: string;
};

export type TurnTraceStep =
  | TurnTraceReasoningStep
  | TurnTraceToolStep
  | TurnTraceTextStep
  | TurnTraceRetryStep
  | TurnTraceCompactionStep;

export type TurnTraceStatus =
  | "running"
  | "completed"
  | "failed"
  | "cancelled"
  | "awaiting_approval";

export type TurnTrace = {
  run_id: string;
  session_id: string;
  assistant_message_id?: string | null;
  user_message_preview?: string | null;
  status: TurnTraceStatus;
  started_at: string;
  finished_at?: string | null;
  duration_ms?: number | null;
  provider?: string | null;
  model?: string | null;
  usage?: TurnTraceUsage | null;
  error?: string | null;
  steps: TurnTraceStep[];
};

export type SessionTracesResponse = {
  session_id: string;
  active: TurnTrace | null;
  traces: TurnTrace[];
};

export type ChatMessage = {
  role: string;
  content: string;
  timestamp: string;
  message_id?: string;
};

export type ToolCategory =
  | "shell"
  | "read"
  | "edit"
  | "search"
  | "web"
  | "agent"
  | "memory"
  | "mcp"
  | "other";

const MAX_DELTA_CHARS = 524_288;

export function applyStepUpsert(trace: TurnTrace, step: TurnTraceStep): TurnTrace {
  const index = trace.steps.findIndex((item) => item.id === step.id);
  if (index === -1) {
    return { ...trace, steps: [...trace.steps, step] };
  }
  const nextSteps = trace.steps.slice();
  const existing = nextSteps[index];
  if (
    existing &&
    existing.kind === "reasoning" &&
    step.kind === "reasoning" &&
    step.text === "" &&
    existing.text !== ""
  ) {
    nextSteps[index] = { ...step, text: existing.text };
  } else if (
    existing &&
    existing.kind === "text" &&
    step.kind === "text" &&
    step.text === "" &&
    existing.text !== ""
  ) {
    nextSteps[index] = { ...step, text: existing.text };
  } else {
    nextSteps[index] = step;
  }
  return { ...trace, steps: nextSteps };
}

export function applyStepDelta(
  trace: TurnTrace,
  stepId: string,
  kind: "reasoning" | "text",
  delta: string,
): TurnTrace {
  if (!delta) return trace;
  const index = trace.steps.findIndex((item) => item.id === stepId);
  if (index === -1) {
    const now = new Date().toISOString();
    const created: TurnTraceStep =
      kind === "reasoning"
        ? {
            id: stepId,
            kind: "reasoning",
            status: "running",
            text: delta.slice(0, MAX_DELTA_CHARS),
            started_at: now,
          }
        : {
            id: stepId,
            kind: "text",
            text: delta.slice(0, MAX_DELTA_CHARS),
            started_at: now,
          };
    return { ...trace, steps: [...trace.steps, created] };
  }
  const existing = trace.steps[index];
  if (!existing || existing.kind !== kind) return trace;
  const combined =
    existing.text.length >= MAX_DELTA_CHARS
      ? existing.text
      : (existing.text + delta).slice(0, MAX_DELTA_CHARS);
  if (combined === existing.text) return trace;
  const nextSteps = trace.steps.slice();
  nextSteps[index] = { ...existing, text: combined };
  return { ...trace, steps: nextSteps };
}

export function classifyTool(name: string): ToolCategory {
  const lower = name.trim().toLowerCase();
  if (!lower) return "other";
  if (lower.startsWith("mcp__") || lower.startsWith("mcp:") || lower.startsWith("mcp.")) {
    return "mcp";
  }
  if (
    lower === "shell" ||
    lower === "bash" ||
    lower === "exec" ||
    lower === "terminal" ||
    lower.includes("command") ||
    lower.includes("shell") ||
    lower.includes("process")
  ) {
    return "shell";
  }
  if (
    lower.includes("edit") ||
    lower.includes("write") ||
    lower.includes("patch") ||
    lower.includes("delete_file") ||
    lower.includes("create_file") ||
    lower.includes("move_file")
  ) {
    return "edit";
  }
  if (
    lower.includes("read") ||
    lower === "ls" ||
    lower === "glob" ||
    lower === "list_dir" ||
    lower === "file_list" ||
    lower === "tree" ||
    lower.includes("view_file")
  ) {
    return "read";
  }
  if (
    lower.includes("grep") ||
    lower.includes("ripgrep") ||
    lower.includes("find") ||
    (lower.includes("search") && !lower.includes("web") && !lower.includes("memory"))
  ) {
    return "search";
  }
  if (
    lower.includes("web") ||
    lower.includes("fetch") ||
    lower.includes("http") ||
    lower.includes("browser") ||
    lower.includes("url")
  ) {
    return "web";
  }
  if (
    lower.includes("memory") ||
    lower.includes("recall") ||
    lower.includes("knowledge") ||
    lower.includes("kb_")
  ) {
    return "memory";
  }
  if (
    lower.includes("agent") ||
    lower.includes("session") ||
    lower.includes("spawn") ||
    lower.includes("delegate") ||
    lower.includes("subagent")
  ) {
    return "agent";
  }
  return "other";
}

const PREVIEW_FIELD_PRIORITY: Record<ToolCategory, readonly string[]> = {
  shell: ["command", "cmd", "script", "args", "cwd"],
  read: ["path", "file_path", "filepath", "target_file", "directory", "dir", "pattern"],
  edit: ["path", "file_path", "filepath", "target_file", "file"],
  search: ["pattern", "query", "regex", "text", "path", "glob"],
  web: ["url", "uri", "query", "q", "search_query"],
  agent: ["task", "prompt", "message", "agent", "role", "session_id", "goal"],
  memory: ["query", "key", "content", "topic", "category", "id"],
  mcp: ["query", "path", "url", "command", "name", "id", "title", "message"],
  other: [
    "command",
    "path",
    "file_path",
    "query",
    "pattern",
    "url",
    "task",
    "prompt",
    "message",
    "name",
    "title",
    "key",
    "id",
  ],
};

function compactOneLine(value: string, maxLen = 120): string {
  const single = value.replace(/\s+/g, " ").trim();
  if (single.length <= maxLen) return single;
  return `${single.slice(0, maxLen - 1)}…`;
}

function scalarToPreview(value: unknown): string | null {
  if (typeof value === "string") {
    const cleaned = value.trim();
    return cleaned ? compactOneLine(cleaned) : null;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  if (Array.isArray(value) && value.length > 0) {
    const joined = value
      .slice(0, 4)
      .map((item) => (typeof item === "string" || typeof item === "number" ? String(item) : null))
      .filter((item): item is string => Boolean(item))
      .join(" ");
    return joined ? compactOneLine(joined) : null;
  }
  return null;
}

export function extractToolPreview(name: string, args: string): string {
  const raw = args.trim();
  if (!raw) return "";
  try {
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed === "string") return compactOneLine(parsed);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const record = parsed as Record<string, unknown>;
      const category = classifyTool(name);
      for (const field of PREVIEW_FIELD_PRIORITY[category]) {
        if (Object.hasOwn(record, field)) {
          const preview = scalarToPreview(record[field]);
          if (preview) return preview;
        }
      }
      for (const [key, val] of Object.entries(record)) {
        const preview = scalarToPreview(val);
        if (preview) return compactOneLine(`${key}: ${preview}`);
      }
      const keys = Object.keys(record);
      if (keys.length > 0) return compactOneLine(keys.join(", "));
      return "";
    }
  } catch {
    // Non-JSON raw arguments fall through to one-line text preview.
  }
  return compactOneLine(raw);
}

export function formatToolInput(name: string, args: string): { text: string; isCommand: boolean } {
  const raw = args.trim();
  if (!raw) return { text: "", isCommand: false };
  try {
    const parsed: unknown = JSON.parse(raw);
    if (
      classifyTool(name) === "shell" &&
      parsed &&
      typeof parsed === "object" &&
      !Array.isArray(parsed)
    ) {
      const record = parsed as Record<string, unknown>;
      const cmd = typeof record.command === "string" ? record.command : record.cmd;
      if (typeof cmd === "string" && cmd.trim()) {
        const extras = Object.entries(record).filter(
          ([k, v]) => k !== "command" && k !== "cmd" && v !== undefined && v !== null && v !== "",
        );
        if (extras.length === 0) {
          return { text: cmd.trim(), isCommand: true };
        }
        const meta = extras
          .map(([k, v]) => `# ${k}: ${typeof v === "string" ? v : JSON.stringify(v)}`)
          .join("\n");
        return { text: `${meta}\n${cmd.trim()}`, isCommand: true };
      }
    }
    return { text: JSON.stringify(parsed, null, 2), isCommand: false };
  } catch {
    return { text: raw, isCommand: classifyTool(name) === "shell" };
  }
}

export function formatToolOutput(result: string): string {
  const trimmed = result.trim();
  if (!trimmed) return "";
  if (
    (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]"))
  ) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      return JSON.stringify(parsed, null, 2);
    } catch {
      return result;
    }
  }
  return result;
}

export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "0ms";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const totalSec = ms / 1000;
  if (totalSec < 10) return `${totalSec.toFixed(1)}s`;
  if (totalSec < 60) return `${Math.round(totalSec)}s`;
  const totalWholeSec = Math.round(totalSec);
  const mins = Math.floor(totalWholeSec / 60);
  const secs = totalWholeSec % 60;
  if (mins < 60) return secs === 0 ? `${mins}m` : `${mins}m ${secs}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return remMins === 0 ? `${hours}h` : `${hours}h ${remMins}m`;
}

export function formatCompactTokens(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "0";
  if (n < 1000) return String(Math.round(n));
  if (n < 1_000_000) {
    const k = n / 1000;
    return `${k >= 100 ? Math.round(k) : k.toFixed(1).replace(/\.0$/, "")}K`;
  }
  const m = n / 1_000_000;
  return `${m.toFixed(2).replace(/\.?0+$/, "")}M`;
}

export function firstNonEmptyLine(text: string): string {
  for (const rawLine of text.split(/\r?\n/)) {
    const cleaned = rawLine.replaceAll("**", "").trim();
    if (cleaned) return cleaned;
  }
  return "";
}

export function latestCompletedParagraphFirstLine(text: string): string {
  let summary = "";
  let paragraphStart = 0;
  const separator = /\r?\n(?:[\t ]*\r?\n)+/g;
  while (true) {
    const nextParagraph = separator.exec(text);
    const paragraphEnd =
      nextParagraph === null ? text.length : nextParagraph.index + nextParagraph[0].indexOf("\n");
    const newline = text.indexOf("\n", paragraphStart);
    if (newline !== -1 && newline <= paragraphEnd) {
      const candidate = text.slice(paragraphStart, newline).replaceAll("**", "").trim();
      if (candidate !== "") summary = candidate;
    }
    if (nextParagraph === null) {
      return summary || firstNonEmptyLine(text);
    }
    paragraphStart = nextParagraph.index + nextParagraph[0].length;
  }
}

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

export type SessionStreamHandlers = {
  onSnapshot?: (payload: { session_id: string; active: TurnTrace | null }) => void;
  onTurnStarted?: (payload: { trace: TurnTrace }) => void;
  onStepUpsert?: (payload: { run_id: string; step: TurnTraceStep }) => void;
  onReasoningDelta?: (payload: { run_id: string; step_id: string; delta: string }) => void;
  onTextDelta?: (payload: { run_id: string; step_id: string; delta: string }) => void;
  onTurnFinished?: (payload: { trace: TurnTrace }) => void;
};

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

  const url = `/api/sessions/${encodeURIComponent(sessionId)}/stream`;

  const scheduleReconnect = () => {
    if (closed) return;
    // If the stream endpoint never opens (e.g. older gateway returning 404), stop retrying after 3 attempts.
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

    es.addEventListener("snapshot", (event) => {
      opened = true;
      consecutivePreOpenErrors = 0;
      const data = parseEventJson<{ session_id: string; active: TurnTrace | null }>(event);
      if (data && !closed) handlers.onSnapshot?.(data);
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

  // Tail-aligned chronological pairing so the newest traces match the newest assistant messages.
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
