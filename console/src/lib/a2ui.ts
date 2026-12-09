import {
  asFiniteNumber,
  asNonEmptyString,
  isRecord,
  normalizeActivityStatus,
  parseA2UiSurface,
  parseActivityItem,
  parseActivityItems,
  parseClientAction,
  unwrapJson,
} from "./a2uiParsers";
import type { TurnTrace } from "./chatTrace";

export { normalizeActivityStatus, parseA2UiSurface, parseClientAction };

export type A2UiSurfaceKind =
  | "form"
  | "choices"
  | "confirm"
  | "table"
  | "chart"
  | "metrics"
  | "progress"
  | "card";

export type A2UiFormFieldType =
  | "text"
  | "textarea"
  | "number"
  | "select"
  | "checkbox"
  | "radio"
  | "toggle"
  | "date";

export type A2UiSelectOption = {
  label: string;
  value: string;
};

export type A2UiFormField = {
  name: string;
  label: string;
  type: A2UiFormFieldType;
  placeholder?: string;
  required?: boolean;
  defaultValue?: string | number | boolean;
  options?: A2UiSelectOption[];
  min?: number;
  max?: number;
  step?: number;
  help?: string;
};

export type A2UiChoiceOption = {
  id: string;
  label: string;
  description?: string;
  value?: string;
  variant?: "primary" | "secondary" | "danger";
  disabled?: boolean;
};

export type A2UiTableColumn = {
  key: string;
  label: string;
  align?: "start" | "center" | "end";
  numeric?: boolean;
};

export type A2UiChartType = "bar" | "line" | "pie" | "donut";

export type A2UiChartSeries = {
  name: string;
  values: number[];
  color?: string;
};

export type A2UiMetricItem = {
  label: string;
  value: string;
  delta?: string;
  trend?: "up" | "down" | "flat";
  tone?: "neutral" | "accent" | "success" | "warning" | "danger";
  hint?: string;
};

export type ActivityItemStatus = "pending" | "in_progress" | "completed" | "failed";

export type ActivityItem = {
  id: string;
  label: string;
  status: ActivityItemStatus;
  detail?: string;
};

export type ActivityType = "PLAN" | "EXECUTION";

export type ActivitySnapshot = {
  messageId: string;
  activityType: ActivityType;
  title?: string;
  percent?: number;
  items: ActivityItem[];
  timestamp?: string;
};

export type JsonPatchOp = {
  op: string;
  path: string;
  value?: unknown;
};

export type A2UiCardField = {
  label: string;
  value: string;
};

export type A2UiCardAction = {
  id?: string;
  label: string;
  prompt?: string;
  variant?: "primary" | "secondary" | "danger";
};

type A2UiSurfaceBase = {
  a2ui_version: "1.0";
  surface_id: string;
  title?: string;
  description?: string;
  tool_call_id?: string;
};

export type A2UiFormSurface = A2UiSurfaceBase & {
  kind: "form";
  data: {
    fields: A2UiFormField[];
    submit_label?: string;
  };
};

export type A2UiChoicesSurface = A2UiSurfaceBase & {
  kind: "choices" | "confirm";
  data: {
    options: A2UiChoiceOption[];
    multi?: boolean;
    submit_label?: string;
  };
};

export type A2UiTableSurface = A2UiSurfaceBase & {
  kind: "table";
  data: {
    columns: A2UiTableColumn[];
    rows: Record<string, unknown>[];
    searchable?: boolean;
    sortable?: boolean;
    exportable?: boolean;
    empty_text?: string;
  };
};

export type A2UiChartSurface = A2UiSurfaceBase & {
  kind: "chart";
  data: {
    chart_type: A2UiChartType;
    labels: string[];
    series: A2UiChartSeries[];
    unit?: string;
  };
};

export type A2UiMetricsSurface = A2UiSurfaceBase & {
  kind: "metrics";
  data: {
    items: A2UiMetricItem[];
  };
};

export type A2UiProgressSurface = A2UiSurfaceBase & {
  kind: "progress";
  data: {
    percent?: number;
    status?: string;
    items: ActivityItem[];
  };
};

export type A2UiCardSurface = A2UiSurfaceBase & {
  kind: "card";
  data: {
    body?: string;
    badge?: string;
    tone?: "neutral" | "accent" | "success" | "warning" | "danger";
    fields?: A2UiCardField[];
    actions?: A2UiCardAction[];
  };
};

export type A2UiSurface =
  | A2UiFormSurface
  | A2UiChoicesSurface
  | A2UiTableSurface
  | A2UiChartSurface
  | A2UiMetricsSurface
  | A2UiProgressSurface
  | A2UiCardSurface;

export type A2UiClientActionName =
  | "open_drawer"
  | "open_artifact"
  | "navigate"
  | "toast"
  | "set_draft"
  | "copy_text"
  | "set_detail_mode";

export type A2UiClientAction = {
  agui_client_action: true;
  action: A2UiClientActionName;
  params: Record<string, unknown>;
  tool_call_id?: string;
};

export type CustomEventEntry = {
  id: string;
  name: string;
  value: unknown;
  timestamp: string;
};

export type RawEventEntry = {
  id: string;
  event: Record<string, unknown>;
  source?: string;
  timestamp: string;
};

export function computeActivityPercent(items: ActivityItem[], explicit?: number): number {
  if (typeof explicit === "number" && Number.isFinite(explicit)) {
    return Math.min(100, Math.max(0, Math.round(explicit)));
  }
  if (items.length === 0) return 0;
  const completed = items.filter((item) => item.status === "completed").length;
  return Math.round((completed / items.length) * 100);
}

export function parseActivitySnapshot(
  raw: unknown,
  meta?: { messageId?: string; activityType?: string; timestamp?: string },
): ActivitySnapshot | null {
  const unpacked = unwrapJson(raw);
  if (!isRecord(unpacked)) return null;
  const items = parseActivityItems(unpacked.items ?? unpacked.steps ?? unpacked.tasks);
  const title = asNonEmptyString(unpacked.title);
  const percent = asFiniteNumber(unpacked.percent);
  const rawType = (meta?.activityType ?? asNonEmptyString(unpacked.activityType) ?? "PLAN")
    .trim()
    .toUpperCase();
  const activityType: ActivityType = rawType === "EXECUTION" ? "EXECUTION" : "PLAN";
  const messageId =
    asNonEmptyString(meta?.messageId) ??
    asNonEmptyString(unpacked.messageId) ??
    `activity-${activityType.toLowerCase()}`;
  return {
    messageId,
    activityType,
    ...(title ? { title } : {}),
    ...(percent !== undefined ? { percent: Math.min(100, Math.max(0, Math.round(percent))) } : {}),
    items,
    ...(meta?.timestamp ? { timestamp: meta.timestamp } : {}),
  };
}

export function applyActivityPatch(
  current: ActivitySnapshot | null,
  patch: JsonPatchOp[],
  meta?: { messageId?: string; activityType?: ActivityType; timestamp?: string },
): ActivitySnapshot | null {
  if (!Array.isArray(patch) || patch.length === 0) return current;
  let next: ActivitySnapshot = current
    ? {
        ...current,
        items: current.items.map((item) => ({ ...item })),
        ...(meta?.timestamp ? { timestamp: meta.timestamp } : {}),
      }
    : {
        messageId: meta?.messageId || "activity-live",
        activityType: meta?.activityType || "PLAN",
        items: [],
        ...(meta?.timestamp ? { timestamp: meta.timestamp } : {}),
      };

  for (const entry of patch) {
    if (!entry || typeof entry.op !== "string" || typeof entry.path !== "string") continue;
    const op = entry.op.toLowerCase();
    const path = entry.path.trim();

    if (path === "/percent") {
      if (op === "remove") {
        const { percent: _removed, ...rest } = next;
        next = rest;
      } else if (op === "replace" || op === "add") {
        const num = asFiniteNumber(entry.value);
        if (num !== undefined) {
          next = { ...next, percent: Math.min(100, Math.max(0, Math.round(num))) };
        }
      }
      continue;
    }

    if (path === "/title") {
      if (op === "remove") {
        const { title: _removed, ...rest } = next;
        next = rest;
      } else if (op === "replace" || op === "add") {
        const title = asNonEmptyString(entry.value);
        if (title) next = { ...next, title };
      }
      continue;
    }

    if (path === "/items") {
      if (op === "remove") {
        next = { ...next, items: [] };
      } else if (op === "replace" || op === "add") {
        next = { ...next, items: parseActivityItems(entry.value) };
      }
      continue;
    }

    if (path === "/items/-" && (op === "add" || op === "replace")) {
      const added = parseActivityItem(entry.value, next.items.length);
      if (added) {
        next = { ...next, items: [...next.items, added] };
      }
      continue;
    }

    const itemMatch = /^\/items\/(\d+)(?:\/(id|label|status|detail))?$/.exec(path);
    if (!itemMatch) continue;
    const idx = Number.parseInt(itemMatch[1] ?? "", 10);
    const field = itemMatch[2];
    if (!Number.isFinite(idx) || idx < 0) continue;

    const items = next.items.slice();
    if (!field) {
      if (op === "remove") {
        if (idx < items.length) {
          items.splice(idx, 1);
          next = { ...next, items };
        }
      } else if (op === "add") {
        const parsed = parseActivityItem(entry.value, idx);
        if (parsed) {
          if (idx >= items.length) items.push(parsed);
          else items.splice(idx, 0, parsed);
          next = { ...next, items };
        }
      } else if (op === "replace") {
        const parsed = parseActivityItem(entry.value, idx);
        if (parsed && idx < items.length) {
          items[idx] = parsed;
          next = { ...next, items };
        }
      }
      continue;
    }

    const target = items[idx];
    if (!target) continue;
    const updated: ActivityItem = { ...target };
    if (field === "status" && (op === "replace" || op === "add")) {
      updated.status = normalizeActivityStatus(entry.value);
    } else if (field === "label" && (op === "replace" || op === "add")) {
      const label = asNonEmptyString(entry.value);
      if (label) updated.label = label;
    } else if (field === "id" && (op === "replace" || op === "add")) {
      const id = asNonEmptyString(entry.value);
      if (id) updated.id = id;
    } else if (field === "detail") {
      if (op === "remove") {
        delete updated.detail;
      } else if (op === "replace" || op === "add") {
        const detail = asNonEmptyString(entry.value);
        if (detail) updated.detail = detail;
        else delete updated.detail;
      }
    }
    items[idx] = updated;
    next = { ...next, items };
  }

  return next;
}

export function mergeSurfaces(lists: A2UiSurface[][]): A2UiSurface[] {
  const order: string[] = [];
  const byId = new Map<string, A2UiSurface>();
  for (const list of lists) {
    for (const surface of list) {
      if (!byId.has(surface.surface_id)) {
        order.push(surface.surface_id);
      }
      byId.set(surface.surface_id, surface);
    }
  }
  const out: A2UiSurface[] = [];
  for (const id of order) {
    const item = byId.get(id);
    if (item) out.push(item);
  }
  return out;
}

export function extractSurfacesFromTrace(trace: TurnTrace): A2UiSurface[] {
  const found: A2UiSurface[] = [];
  for (const step of trace.steps) {
    if (step.kind !== "tool" || step.name !== "render_ui" || step.status !== "succeeded") continue;
    if (!step.result) continue;
    const parsed = parseA2UiSurface(step.result);
    if (!parsed) continue;
    found.push(parsed.tool_call_id ? parsed : { ...parsed, tool_call_id: step.tool_call_id });
  }
  return mergeSurfaces([found]);
}

export function extractLatestProgressActivity(
  active: TurnTrace | null,
  traces: TurnTrace[],
): ActivitySnapshot | null {
  const candidates: TurnTrace[] = [];
  if (active) candidates.push(active);
  for (let i = traces.length - 1; i >= 0; i--) {
    const tr = traces[i];
    if (tr && (!active || tr.run_id !== active.run_id)) {
      candidates.push(tr);
      break; // Only inspect the active turn or the single most recent settled turn.
    }
  }

  for (const trace of candidates) {
    const surfaces = extractSurfacesFromTrace(trace);
    for (let i = surfaces.length - 1; i >= 0; i--) {
      const surface = surfaces[i];
      if (surface && surface.kind === "progress" && surface.data.items.length > 0) {
        return {
          messageId: surface.surface_id,
          activityType: "PLAN",
          title: surface.title,
          percent: surface.data.percent,
          items: surface.data.items,
          timestamp: trace.finished_at ?? trace.started_at,
        };
      }
    }
  }
  return null;
}

export interface ParsedA2UiSubmission {
  kind: "form" | "choices";
  surfaceId: string;
  title?: string;
  summary: string;
  entries: Array<{ label: string; value: string }>;
}

/**
 * Parses a structured A2UI form or choice submission message so the chat UI
 * can render a sleek user bubble and restore submitted surface badges across
 * page reloads without displaying raw JSON payloads.
 */
export function parseA2UiUserSubmission(content: string): ParsedA2UiSubmission | null {
  const trimmed = content.trim();
  if (!trimmed) return null;

  const jsonMatch = /```json\s*([\s\S]*?)\s*```/.exec(trimmed);
  if (!jsonMatch?.[1]) return null;

  let payload: unknown;
  try {
    payload = JSON.parse(jsonMatch[1]);
  } catch {
    return null;
  }
  if (!isRecord(payload)) return null;
  const surfaceId = asNonEmptyString(payload.surface_id);
  if (!surfaceId) return null;

  const firstLine = trimmed.split(/\r?\n/, 1)[0]?.trim() ?? "";

  if (isRecord(payload.values)) {
    const titleMatch = /^Submitted form "([^"]+)"/.exec(firstLine);
    const title = titleMatch?.[1]?.trim();
    const entries: Array<{ label: string; value: string }> = [];
    const labelByKey = new Map<string, string>();
    for (const line of trimmed.split(/\r?\n/)) {
      const m = /^-\s+\*\*(.+?)\*\*\s+\(`([^`]+)`\):\s*(.*)$/.exec(line.trim());
      if (m?.[1] && m[2]) {
        labelByKey.set(m[2], m[1].trim());
      }
    }
    for (const [key, rawVal] of Object.entries(payload.values)) {
      const label = labelByKey.get(key) ?? key;
      const val =
        rawVal === undefined || rawVal === null || rawVal === ""
          ? ""
          : typeof rawVal === "boolean"
            ? rawVal
              ? "true"
              : "false"
            : String(rawVal);
      if (val) entries.push({ label, value: val });
    }
    const summary =
      entries
        .slice(0, 3)
        .map((e) => `${e.label}: ${e.value}`)
        .join(" · ") || surfaceId;
    return { kind: "form", surfaceId, title, summary, entries };
  }

  if (payload.selected !== undefined) {
    const titleMatch = /^Selected for "([^"]+)":\s*(.+)$/.exec(firstLine);
    const plainMatch = /^Selected:\s*(.+)$/.exec(firstLine);
    const title = titleMatch?.[1]?.trim();
    const labelText = (titleMatch?.[2] ?? plainMatch?.[1] ?? "").trim();
    const labels = labelText
      ? labelText
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean)
      : Array.isArray(payload.selected)
        ? payload.selected.map((v) => String(v))
        : [String(payload.selected)];
    const summary = labels.join(", ") || surfaceId;
    return {
      kind: "choices",
      surfaceId,
      title,
      summary,
      entries: labels.map((label) => ({ label: title ?? "", value: label })),
    };
  }

  return null;
}

/**
 * Normalizes a raw session preview string into a crisp single-line title by
 * stripping markdown headings, bullets, bold/code wrappers, and raw newlines.
 */
export function cleanSessionTitle(raw?: string | null, fallback = ""): string {
  if (!raw) return fallback;
  const sub = parseA2UiUserSubmission(raw);
  if (sub) {
    return sub.title ? `${sub.title}: ${sub.summary}` : sub.summary;
  }
  const lines = raw
    .split(/\r?\n/)
    .map((line) =>
      line
        .trim()
        .replace(/^#{1,6}\s+/, "")
        .replace(/^[-*+•]\s+/, "")
        .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
        .replace(/[*_`~]+/g, "")
        .replace(/\s+/g, " ")
        .trim(),
    )
    .filter(Boolean);
  return lines[0] || fallback;
}

export function formatFormSubmissionMessage(
  surface: A2UiFormSurface,
  values: Record<string, unknown>,
): string {
  const header = surface.title
    ? `Submitted form "${surface.title}" (${surface.surface_id}):`
    : `Submitted form (${surface.surface_id}):`;
  const lines = surface.data.fields.map((field) => {
    const rawVal = values[field.name];
    const display =
      typeof rawVal === "boolean"
        ? rawVal
          ? "true"
          : "false"
        : rawVal === undefined || rawVal === null || rawVal === ""
          ? "(empty)"
          : String(rawVal);
    return `- **${field.label}** (\`${field.name}\`): ${display}`;
  });
  return `${header}\n${lines.join("\n")}\n\n\`\`\`json\n${JSON.stringify({ surface_id: surface.surface_id, values }, null, 2)}\n\`\`\``;
}

export function formatChoiceSubmissionMessage(
  surface: A2UiChoicesSurface,
  selected: A2UiChoiceOption[],
): string {
  const labels = selected.map((opt) => opt.label);
  const values = selected.map((opt) => opt.value ?? opt.id);
  const header = surface.title
    ? `Selected for "${surface.title}": ${labels.join(", ")}`
    : `Selected: ${labels.join(", ")}`;
  return `${header}\n\n\`\`\`json\n${JSON.stringify(
    {
      surface_id: surface.surface_id,
      selected: values.length === 1 && !surface.data.multi ? values[0] : values,
    },
    null,
    2,
  )}\n\`\`\``;
}

function escapeCsvCell(value: unknown): string {
  const text =
    value === null || value === undefined
      ? ""
      : typeof value === "string"
        ? value
        : typeof value === "number" || typeof value === "boolean"
          ? String(value)
          : JSON.stringify(value);
  if (/[",\r\n]/.test(text)) {
    return `"${text.replaceAll('"', '""')}"`;
  }
  return text;
}

export function tableToCsv(columns: A2UiTableColumn[], rows: Record<string, unknown>[]): string {
  const header = columns.map((col) => escapeCsvCell(col.label)).join(",");
  const body = rows.map((row) => columns.map((col) => escapeCsvCell(row[col.key])).join(","));
  return [header, ...body].join("\r\n");
}
