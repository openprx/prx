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
        // Marks argument stream completion; tool remains running until TOOL_CALL_RESULT.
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

    es.onmessage = (event) => {
      opened = true;
      consecutivePreOpenErrors = 0;
      const frame = parseEventJson<AgUiFrame>(event);
      if (frame && !closed) dispatchAgUi(frame);
    };

    // Fallback tolerance for legacy named SSE events on older gateway builds.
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
