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

export type ChatDetailLevel = "compact" | "standard" | "detailed";
export type ChatEnterMode = "enter" | "mod-enter";

export type ContextMeterSnapshot = {
  used_tokens: number;
  context_window: number;
  percent: number;
  prompt_tokens?: number | null;
  completion_tokens?: number | null;
  cache_read_tokens?: number | null;
};

export type TurnTrace = {
  run_id: string;
  session_id: string;
  assistant_message_id?: string | null;
  user_message_preview?: string | null;
  decision_id?: string | null;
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
  context?: ContextMeterSnapshot | null;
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

export const MAX_DELTA_CHARS = 524_288;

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

export type ParsedShellOutput = {
  exitCode: number | null;
  stdout: string;
  stderr: string;
  raw: string;
  parsed: boolean;
};

export function extractShellCommand(name: string, args: string): string {
  const raw = args.trim();
  if (!raw) return "";
  try {
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed === "string") return parsed.trim();
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const record = parsed as Record<string, unknown>;
      for (const field of ["command", "cmd", "script"]) {
        const value = record[field];
        if (typeof value === "string" && value.trim()) return value.trim();
      }
    }
  } catch {
    if (classifyTool(name) === "shell") return raw;
  }
  return extractToolPreview(name, args);
}

export function extractToolFilePath(name: string, args: string): string | null {
  const raw = args.trim();
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const record = parsed as Record<string, unknown>;
      for (const field of ["path", "file_path", "filepath", "target_file", "file"]) {
        const value = record[field];
        if (typeof value === "string" && value.trim()) return value.trim();
      }
    }
  } catch {
    // Non-JSON arguments fall through.
  }
  const category = classifyTool(name);
  if (category === "read" || category === "edit") {
    const preview = extractToolPreview(name, args);
    return preview || null;
  }
  return null;
}

export function guessLanguageFromPath(path: string): string {
  const clean = path.trim().toLowerCase();
  const ext = clean.includes(".") ? (clean.split(".").pop() ?? "") : "";
  const map: Record<string, string> = {
    ts: "typescript",
    tsx: "tsx",
    js: "javascript",
    jsx: "jsx",
    mjs: "javascript",
    cjs: "javascript",
    rs: "rust",
    py: "python",
    go: "go",
    json: "json",
    toml: "toml",
    yaml: "yaml",
    yml: "yaml",
    md: "markdown",
    css: "css",
    html: "html",
    svg: "svg",
    sh: "bash",
    bash: "bash",
    zsh: "bash",
    sql: "sql",
    xml: "xml",
  };
  return map[ext] ?? (ext || "text");
}

export function parseShellOutput(result: string): ParsedShellOutput {
  const raw = result ?? "";
  const trimmed = raw.trim();
  if (!trimmed) {
    return { exitCode: null, stdout: "", stderr: "", raw, parsed: false };
  }

  if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        const rec = parsed as Record<string, unknown>;
        const codeRaw = rec.exit_code ?? rec.exitCode ?? rec.code;
        const exitCode = typeof codeRaw === "number" && Number.isFinite(codeRaw) ? codeRaw : null;
        const stdout = typeof rec.stdout === "string" ? rec.stdout : "";
        const stderr = typeof rec.stderr === "string" ? rec.stderr : "";
        if (exitCode !== null || typeof rec.stdout === "string" || typeof rec.stderr === "string") {
          return { exitCode, stdout, stderr, raw, parsed: true };
        }
      }
    } catch {
      // Fall through to text parser.
    }
  }

  let exitCode: number | null = null;
  let body = raw;
  const exitMatch =
    /^(?:Process exited with code|Command exited with code|Exit code:?|Exited with status:?)\s+(-?\d+)\s*(?:\r?\n|$)/i.exec(
      trimmed,
    );
  if (exitMatch) {
    const parsedCode = Number.parseInt(exitMatch[1] ?? "", 10);
    if (Number.isFinite(parsedCode)) exitCode = parsedCode;
    const matchInRaw =
      /(?:Process exited with code|Command exited with code|Exit code:?|Exited with status:?)\s+-?\d+[^\n]*(?:\r?\n)?/i.exec(
        raw,
      );
    if (matchInRaw) {
      body = raw.slice(matchInRaw.index + matchInRaw[0].length);
    }
  }

  const stdoutMarker = /(?:^|\r?\n)stdout:[ \t]*(?:\r?\n|$)/i.exec(body);
  const stderrMarker = /(?:^|\r?\n)stderr:[ \t]*(?:\r?\n|$)/i.exec(body);

  if (stdoutMarker || stderrMarker) {
    let stdout = "";
    let stderr = "";
    if (stdoutMarker && stderrMarker) {
      if (stdoutMarker.index < stderrMarker.index) {
        stdout = body.slice(stdoutMarker.index + stdoutMarker[0].length, stderrMarker.index);
        stderr = body.slice(stderrMarker.index + stderrMarker[0].length);
      } else {
        stderr = body.slice(stderrMarker.index + stderrMarker[0].length, stdoutMarker.index);
        stdout = body.slice(stdoutMarker.index + stdoutMarker[0].length);
      }
    } else if (stdoutMarker) {
      stdout = body.slice(stdoutMarker.index + stdoutMarker[0].length);
    } else if (stderrMarker) {
      stderr = body.slice(stderrMarker.index + stderrMarker[0].length);
    }
    return {
      exitCode,
      stdout: stdout.replace(/\s+$/, ""),
      stderr: stderr.replace(/\s+$/, ""),
      raw,
      parsed: true,
    };
  }

  const cleanBody = body.replace(/^\r?\n+/, "").replace(/\s+$/, "");
  if (exitCode !== null) {
    return {
      exitCode,
      stdout: exitCode === 0 ? cleanBody : "",
      stderr: exitCode !== 0 ? cleanBody : "",
      raw,
      parsed: true,
    };
  }

  return { exitCode: null, stdout: cleanBody, stderr: "", raw, parsed: false };
}

export type DiffLine = {
  kind: "add" | "del" | "hunk" | "context";
  text: string;
};

export type ParsedEditDiff = {
  path: string | null;
  added: number;
  removed: number;
  lines: DiffLine[];
};

const MAX_DIFF_LINES = 320;

function computeLineDiff(oldText: string, newText: string): DiffLine[] {
  const oldLines = oldText === "" ? [] : oldText.split(/\r?\n/);
  const newLines = newText === "" ? [] : newText.split(/\r?\n/);

  let prefix = 0;
  while (
    prefix < oldLines.length &&
    prefix < newLines.length &&
    oldLines[prefix] === newLines[prefix]
  ) {
    prefix += 1;
  }

  let suffix = 0;
  while (
    suffix < oldLines.length - prefix &&
    suffix < newLines.length - prefix &&
    oldLines[oldLines.length - 1 - suffix] === newLines[newLines.length - 1 - suffix]
  ) {
    suffix += 1;
  }

  const midOld = oldLines.slice(prefix, oldLines.length - suffix);
  const midNew = newLines.slice(prefix, newLines.length - suffix);

  const out: DiffLine[] = [];
  const contextLead = Math.max(0, prefix - 2);
  for (let i = contextLead; i < prefix; i++) {
    out.push({ kind: "context", text: oldLines[i] ?? "" });
  }

  if (midOld.length * midNew.length <= 20_000 && midOld.length > 0 && midNew.length > 0) {
    const m = midOld.length;
    const n = midNew.length;
    const dp: number[][] = Array.from({ length: m + 1 }, () => new Array<number>(n + 1).fill(0));
    for (let i = m - 1; i >= 0; i--) {
      const row = dp[i];
      const nextRow = dp[i + 1];
      if (!row || !nextRow) continue;
      for (let j = n - 1; j >= 0; j--) {
        if (midOld[i] === midNew[j]) {
          row[j] = (nextRow[j + 1] ?? 0) + 1;
        } else {
          row[j] = Math.max(nextRow[j] ?? 0, row[j + 1] ?? 0);
        }
      }
    }
    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (midOld[i] === midNew[j]) {
        out.push({ kind: "context", text: midOld[i] ?? "" });
        i += 1;
        j += 1;
      } else if ((dp[i + 1]?.[j] ?? 0) >= (dp[i]?.[j + 1] ?? 0)) {
        out.push({ kind: "del", text: midOld[i] ?? "" });
        i += 1;
      } else {
        out.push({ kind: "add", text: midNew[j] ?? "" });
        j += 1;
      }
    }
    while (i < m) {
      out.push({ kind: "del", text: midOld[i] ?? "" });
      i += 1;
    }
    while (j < n) {
      out.push({ kind: "add", text: midNew[j] ?? "" });
      j += 1;
    }
  } else {
    for (const line of midOld) out.push({ kind: "del", text: line });
    for (const line of midNew) out.push({ kind: "add", text: line });
  }

  const contextTail = Math.min(suffix, 2);
  const tailStart = oldLines.length - suffix;
  for (let i = 0; i < contextTail; i++) {
    out.push({ kind: "context", text: oldLines[tailStart + i] ?? "" });
  }
  return out;
}

function parseUnifiedDiffText(text: string): {
  path: string | null;
  lines: DiffLine[];
  added: number;
  removed: number;
} {
  const rawLines = text.split(/\r?\n/);
  const lines: DiffLine[] = [];
  let path: string | null = null;
  let added = 0;
  let removed = 0;

  for (const line of rawLines) {
    if (
      line.startsWith("*** Update File:") ||
      line.startsWith("*** Add File:") ||
      line.startsWith("*** Delete File:")
    ) {
      const candidate = line.replace(/^\*\*\* (?:Update|Add|Delete) File:\s*/, "").trim();
      if (candidate && !path) path = candidate;
      lines.push({ kind: "hunk", text: line });
      continue;
    }
    if (line.startsWith("+++ ") || line.startsWith("--- ")) {
      if (line.startsWith("+++ ") && !path) {
        const candidate = line
          .slice(4)
          .replace(/^[ab]\//, "")
          .trim();
        if (candidate && candidate !== "/dev/null") path = candidate;
      }
      lines.push({ kind: "hunk", text: line });
      continue;
    }
    if (line.startsWith("@@")) {
      lines.push({ kind: "hunk", text: line });
      continue;
    }
    if (line.startsWith("+")) {
      added += 1;
      lines.push({ kind: "add", text: line.slice(1) });
      continue;
    }
    if (line.startsWith("-")) {
      removed += 1;
      lines.push({ kind: "del", text: line.slice(1) });
      continue;
    }
    if (line.startsWith(" ")) {
      lines.push({ kind: "context", text: line.slice(1) });
    }
  }

  return { path, lines, added, removed };
}

export function parseEditDiff(
  name: string,
  args: string,
  result?: string | null,
): ParsedEditDiff | null {
  const raw = args.trim();
  let path: string | null = null;

  if (raw) {
    try {
      const parsed: unknown = JSON.parse(raw);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        const rec = parsed as Record<string, unknown>;
        for (const field of ["path", "file_path", "filepath", "target_file", "file"]) {
          if (typeof rec[field] === "string" && rec[field].trim()) {
            path = rec[field].trim();
            break;
          }
        }

        const oldPair: [unknown, unknown] = [
          rec.old_string ?? rec.old_text ?? rec.old ?? rec.search,
          rec.new_string ?? rec.new_text ?? rec.new ?? rec.replace,
        ];
        if (typeof oldPair[0] === "string" || typeof oldPair[1] === "string") {
          const oldText = typeof oldPair[0] === "string" ? oldPair[0] : "";
          const newText = typeof oldPair[1] === "string" ? oldPair[1] : "";
          const lines = computeLineDiff(oldText, newText);
          let added = 0;
          let removed = 0;
          for (const item of lines) {
            if (item.kind === "add") added += 1;
            else if (item.kind === "del") removed += 1;
          }
          if (added > 0 || removed > 0 || lines.length > 0) {
            return { path, added, removed, lines: lines.slice(0, MAX_DIFF_LINES) };
          }
        }

        const patchText = rec.patch ?? rec.diff ?? rec.input;
        if (typeof patchText === "string" && patchText.trim()) {
          const unified = parseUnifiedDiffText(patchText);
          if (unified.added > 0 || unified.removed > 0) {
            return {
              path: path ?? unified.path,
              added: unified.added,
              removed: unified.removed,
              lines: unified.lines.slice(0, MAX_DIFF_LINES),
            };
          }
        }

        const lower = name.toLowerCase();
        if (
          (lower.includes("write") || lower.includes("create")) &&
          typeof rec.content === "string" &&
          rec.content.length > 0
        ) {
          const contentLines = rec.content.split(/\r?\n/);
          return {
            path,
            added: contentLines.length,
            removed: 0,
            lines: contentLines
              .slice(0, MAX_DIFF_LINES)
              .map((line) => ({ kind: "add" as const, text: line })),
          };
        }
      }
    } catch {
      // Fall through to unified diff inspection on raw args/result.
    }
  }

  for (const candidate of [raw, result ?? ""]) {
    if (
      candidate.includes("\n+") ||
      candidate.includes("\n-") ||
      candidate.startsWith("@@") ||
      candidate.startsWith("*** ")
    ) {
      const unified = parseUnifiedDiffText(candidate);
      if (unified.added > 0 || unified.removed > 0) {
        return {
          path: path ?? unified.path,
          added: unified.added,
          removed: unified.removed,
          lines: unified.lines.slice(0, MAX_DIFF_LINES),
        };
      }
    }
  }

  return null;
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

export {
  connectSessionStream,
  pairTracesWithMessages,
  parseTimestampMs,
  type SessionStreamActivityEvent,
  type SessionStreamHandlers,
  splitTurnSteps,
  stepElapsedMs,
  summarizeSessionTraces,
  traceElapsedMs,
  usageTotalTokens,
} from "./chatSessionStream";
