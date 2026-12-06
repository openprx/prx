import type { TurnTrace } from "./chatTrace";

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

const VALID_ACTIONS = new Set<A2UiClientActionName>([
  "open_drawer",
  "open_artifact",
  "navigate",
  "toast",
  "set_draft",
  "copy_text",
  "set_detail_mode",
]);

const VALID_FIELD_TYPES = new Set<A2UiFormFieldType>([
  "text",
  "textarea",
  "number",
  "select",
  "checkbox",
  "radio",
  "toggle",
  "date",
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function asNonEmptyString(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return trimmed ? trimmed : undefined;
}

function asFiniteNumber(value: unknown): number | undefined {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return undefined;
}

function unwrapJson(raw: unknown): unknown {
  if (typeof raw !== "string") return raw;
  const trimmed = raw.trim();
  if (!trimmed || (!trimmed.startsWith("{") && !trimmed.startsWith("["))) return null;
  try {
    return JSON.parse(trimmed);
  } catch {
    return null;
  }
}

export function normalizeActivityStatus(raw: unknown): ActivityItemStatus {
  const lower = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  if (lower === "completed" || lower === "done" || lower === "succeeded" || lower === "success") {
    return "completed";
  }
  if (lower === "in_progress" || lower === "running" || lower === "active" || lower === "working") {
    return "in_progress";
  }
  if (lower === "failed" || lower === "error" || lower === "denied" || lower === "cancelled") {
    return "failed";
  }
  return "pending";
}

function parseActivityItem(raw: unknown, fallbackIndex: number): ActivityItem | null {
  if (typeof raw === "string" && raw.trim()) {
    return { id: `item-${fallbackIndex + 1}`, label: raw.trim(), status: "pending" };
  }
  if (!isRecord(raw)) return null;
  const label =
    asNonEmptyString(raw.label) ??
    asNonEmptyString(raw.title) ??
    asNonEmptyString(raw.text) ??
    asNonEmptyString(raw.name);
  if (!label) return null;
  const id = asNonEmptyString(raw.id) ?? `item-${fallbackIndex + 1}`;
  const status = normalizeActivityStatus(
    raw.status ?? (raw.done === true ? "completed" : "pending"),
  );
  const detail = asNonEmptyString(raw.detail) ?? asNonEmptyString(raw.description);
  return detail ? { id, label, status, detail } : { id, label, status };
}

function parseActivityItems(raw: unknown): ActivityItem[] {
  if (!Array.isArray(raw)) return [];
  const items: ActivityItem[] = [];
  for (let i = 0; i < raw.length; i++) {
    const parsed = parseActivityItem(raw[i], i);
    if (parsed) items.push(parsed);
  }
  return items;
}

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

function parseSelectOptions(raw: unknown): A2UiSelectOption[] {
  if (!Array.isArray(raw)) return [];
  const options: A2UiSelectOption[] = [];
  for (const item of raw) {
    if (typeof item === "string" && item.trim()) {
      const v = item.trim();
      options.push({ label: v, value: v });
    } else if (isRecord(item)) {
      const value =
        asNonEmptyString(item.value) ?? asNonEmptyString(item.id) ?? asNonEmptyString(item.label);
      const label = asNonEmptyString(item.label) ?? value;
      if (value && label) options.push({ label, value });
    }
  }
  return options;
}

function parseFormFields(raw: unknown): A2UiFormField[] {
  if (!Array.isArray(raw)) return [];
  const fields: A2UiFormField[] = [];
  for (let i = 0; i < raw.length; i++) {
    const item = raw[i];
    if (!isRecord(item)) continue;
    const name = asNonEmptyString(item.name) ?? asNonEmptyString(item.id) ?? `field_${i + 1}`;
    const label = asNonEmptyString(item.label) ?? name;
    const rawType = (asNonEmptyString(item.type) ?? "text").toLowerCase();
    const type: A2UiFormFieldType = VALID_FIELD_TYPES.has(rawType as A2UiFormFieldType)
      ? (rawType as A2UiFormFieldType)
      : "text";
    const options = parseSelectOptions(item.options);
    const defaultRaw = item.default ?? item.defaultValue ?? item.value;
    const defaultValue =
      typeof defaultRaw === "string" ||
      typeof defaultRaw === "number" ||
      typeof defaultRaw === "boolean"
        ? defaultRaw
        : undefined;
    fields.push({
      name,
      label,
      type,
      placeholder: asNonEmptyString(item.placeholder),
      required: item.required === true,
      defaultValue,
      ...(options.length > 0 ? { options } : {}),
      min: asFiniteNumber(item.min),
      max: asFiniteNumber(item.max),
      step: asFiniteNumber(item.step),
      help: asNonEmptyString(item.help) ?? asNonEmptyString(item.description),
    });
  }
  return fields;
}

function normalizeVariant(raw: unknown): "primary" | "secondary" | "danger" | undefined {
  const lower = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  if (lower === "primary" || lower === "secondary" || lower === "danger") return lower;
  return undefined;
}

function normalizeTone(
  raw: unknown,
): "neutral" | "accent" | "success" | "warning" | "danger" | undefined {
  const lower = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  if (
    lower === "neutral" ||
    lower === "accent" ||
    lower === "success" ||
    lower === "warning" ||
    lower === "danger"
  ) {
    return lower;
  }
  return undefined;
}

function parseChoiceOptions(
  raw: unknown,
  isConfirm: boolean,
  data: Record<string, unknown>,
): A2UiChoiceOption[] {
  const options: A2UiChoiceOption[] = [];
  if (Array.isArray(raw)) {
    for (let i = 0; i < raw.length; i++) {
      const item = raw[i];
      if (typeof item === "string" && item.trim()) {
        const text = item.trim();
        options.push({ id: `opt-${i + 1}`, label: text, value: text });
      } else if (isRecord(item)) {
        const label =
          asNonEmptyString(item.label) ??
          asNonEmptyString(item.title) ??
          asNonEmptyString(item.value);
        if (!label) continue;
        const id = asNonEmptyString(item.id) ?? asNonEmptyString(item.value) ?? `opt-${i + 1}`;
        options.push({
          id,
          label,
          description: asNonEmptyString(item.description),
          value: asNonEmptyString(item.value) ?? label,
          variant: normalizeVariant(item.variant),
          disabled: item.disabled === true,
        });
      }
    }
  }
  if (options.length === 0 && isConfirm) {
    const confirmLabel = asNonEmptyString(data.confirm_label);
    const cancelLabel = asNonEmptyString(data.cancel_label);
    const confirmVariant =
      normalizeVariant(data.confirm_variant) ?? (data.danger === true ? "danger" : "primary");
    options.push(
      {
        id: "confirm",
        label: confirmLabel ?? "Confirm",
        value: "confirm",
        variant: confirmVariant,
      },
      {
        id: "cancel",
        label: cancelLabel ?? "Cancel",
        value: "cancel",
        variant: "secondary",
      },
    );
  }
  return options;
}

function parseTableData(data: Record<string, unknown>): A2UiTableSurface["data"] | null {
  const rawCols = Array.isArray(data.columns) ? data.columns : [];
  const rawRows = Array.isArray(data.rows) ? data.rows : [];
  const columns: A2UiTableColumn[] = [];

  for (let i = 0; i < rawCols.length; i++) {
    const col = rawCols[i];
    if (typeof col === "string" && col.trim()) {
      const text = col.trim();
      columns.push({ key: text, label: text, align: "start" });
    } else if (isRecord(col)) {
      const key =
        asNonEmptyString(col.key) ??
        asNonEmptyString(col.id) ??
        asNonEmptyString(col.label) ??
        `col_${i}`;
      const label = asNonEmptyString(col.label) ?? key;
      const rawAlign = typeof col.align === "string" ? col.align.trim().toLowerCase() : "";
      const numeric = col.numeric === true || col.type === "number";
      let align: "start" | "center" | "end" = numeric ? "end" : "start";
      if (rawAlign === "end" || rawAlign === "r" || rawAlign === "numeric") align = "end";
      else if (rawAlign === "center") align = "center";
      else if (rawAlign === "start" || rawAlign === "l") align = "start";
      else if (rawAlign.endsWith("ht")) align = "end";
      columns.push({ key, label, align, numeric });
    }
  }

  // Derive columns from first object row if omitted.
  if (columns.length === 0 && rawRows.length > 0 && isRecord(rawRows[0])) {
    for (const key of Object.keys(rawRows[0])) {
      columns.push({ key, label: key, align: "start" });
    }
  }
  if (columns.length === 0) return null;

  const rows: Record<string, unknown>[] = [];
  for (const row of rawRows) {
    if (isRecord(row)) {
      rows.push(row);
    } else if (Array.isArray(row)) {
      const mapped: Record<string, unknown> = {};
      for (let c = 0; c < columns.length; c++) {
        const col = columns[c];
        if (col) mapped[col.key] = row[c] ?? "";
      }
      rows.push(mapped);
    }
  }

  // Infer numeric columns when all non-empty values are finite numbers.
  for (const col of columns) {
    if (col.numeric !== undefined) continue;
    let numericCount = 0;
    let nonEmpty = 0;
    for (const row of rows) {
      const cell = row[col.key];
      if (cell === null || cell === undefined || cell === "") continue;
      nonEmpty += 1;
      if (typeof cell === "number" && Number.isFinite(cell)) numericCount += 1;
    }
    if (nonEmpty > 0 && numericCount === nonEmpty) {
      col.numeric = true;
      col.align = "end";
    }
  }

  return {
    columns,
    rows,
    searchable: data.searchable !== false,
    sortable: data.sortable !== false,
    exportable: data.exportable !== false,
    empty_text: asNonEmptyString(data.empty_text),
  };
}

function parseChartData(data: Record<string, unknown>): A2UiChartSurface["data"] | null {
  const rawType = (
    asNonEmptyString(data.chart_type) ??
    asNonEmptyString(data.chartType) ??
    asNonEmptyString(data.type) ??
    "bar"
  ).toLowerCase();
  const chart_type: A2UiChartType =
    rawType === "line" || rawType === "pie" || rawType === "donut" ? rawType : "bar";

  let labels: string[] = [];
  let series: A2UiChartSeries[] = [];

  if (Array.isArray(data.labels)) {
    labels = data.labels.map((item, idx) =>
      typeof item === "string" || typeof item === "number" ? String(item) : `#${idx + 1}`,
    );
  }

  if (Array.isArray(data.series)) {
    for (let i = 0; i < data.series.length; i++) {
      const s = data.series[i];
      if (!isRecord(s)) continue;
      const rawVals = Array.isArray(s.values) ? s.values : Array.isArray(s.data) ? s.data : [];
      const values = rawVals.map((v) => asFiniteNumber(v) ?? 0);
      if (values.length === 0) continue;
      series.push({
        name: asNonEmptyString(s.name) ?? asNonEmptyString(s.label) ?? `Series ${i + 1}`,
        values,
        color: asNonEmptyString(s.color),
      });
    }
  }

  // Also tolerate flat points/items arrays: [{ label, value }].
  if (series.length === 0) {
    const flat = Array.isArray(data.points)
      ? data.points
      : Array.isArray(data.items)
        ? data.items
        : Array.isArray(data.values)
          ? data.values
          : [];
    if (flat.length > 0) {
      if (flat.every((v) => typeof v === "number")) {
        const nums = flat.map((v) => (typeof v === "number" && Number.isFinite(v) ? v : 0));
        if (labels.length === 0) labels = nums.map((_, idx) => `#${idx + 1}`);
        series = [{ name: asNonEmptyString(data.series_name) ?? "Value", values: nums }];
      } else {
        const extractedLabels: string[] = [];
        const extractedValues: number[] = [];
        for (let i = 0; i < flat.length; i++) {
          const item = flat[i];
          if (!isRecord(item)) continue;
          const lbl =
            asNonEmptyString(item.label) ??
            asNonEmptyString(item.name) ??
            asNonEmptyString(item.x) ??
            `#${i + 1}`;
          const val = asFiniteNumber(item.value ?? item.y ?? item.count) ?? 0;
          extractedLabels.push(lbl);
          extractedValues.push(val);
        }
        if (extractedValues.length > 0) {
          if (labels.length === 0) labels = extractedLabels;
          series = [
            { name: asNonEmptyString(data.series_name) ?? "Value", values: extractedValues },
          ];
        }
      }
    }
  }

  if (series.length === 0) return null;
  const maxLen = Math.max(labels.length, ...series.map((s) => s.values.length));
  if (maxLen === 0) return null;
  if (labels.length < maxLen) {
    for (let i = labels.length; i < maxLen; i++) {
      labels.push(`#${i + 1}`);
    }
  }
  return {
    chart_type,
    labels,
    series,
    unit: asNonEmptyString(data.unit),
  };
}

function parseMetricsData(data: Record<string, unknown>): A2UiMetricsSurface["data"] | null {
  const rawItems = Array.isArray(data.items)
    ? data.items
    : Array.isArray(data.metrics)
      ? data.metrics
      : [];
  const items: A2UiMetricItem[] = [];
  for (const item of rawItems) {
    if (!isRecord(item)) continue;
    const label = asNonEmptyString(item.label) ?? asNonEmptyString(item.name);
    const valRaw = item.value;
    const value =
      typeof valRaw === "string"
        ? valRaw.trim()
        : typeof valRaw === "number" && Number.isFinite(valRaw)
          ? String(valRaw)
          : "";
    if (!label || !value) continue;
    const rawTrend = typeof item.trend === "string" ? item.trend.trim().toLowerCase() : "";
    const trend =
      rawTrend === "up" || rawTrend === "down" || rawTrend === "flat" ? rawTrend : undefined;
    items.push({
      label,
      value,
      delta: asNonEmptyString(item.delta) ?? asNonEmptyString(item.change),
      trend,
      tone: normalizeTone(item.tone),
      hint: asNonEmptyString(item.hint) ?? asNonEmptyString(item.subtext),
    });
  }
  return items.length > 0 ? { items } : null;
}

function parseCardData(data: Record<string, unknown>): A2UiCardSurface["data"] {
  const body =
    asNonEmptyString(data.body) ??
    asNonEmptyString(data.markdown) ??
    asNonEmptyString(data.content) ??
    asNonEmptyString(data.text);
  const badge = asNonEmptyString(data.badge) ?? asNonEmptyString(data.tag);
  const tone = normalizeTone(data.tone);

  const fields: A2UiCardField[] = [];
  const rawFields = data.fields ?? data.meta ?? data.metadata;
  if (Array.isArray(rawFields)) {
    for (const f of rawFields) {
      if (!isRecord(f)) continue;
      const label = asNonEmptyString(f.label) ?? asNonEmptyString(f.key);
      const val = f.value;
      const value =
        typeof val === "string"
          ? val.trim()
          : typeof val === "number" || typeof val === "boolean"
            ? String(val)
            : "";
      if (label && value) fields.push({ label, value });
    }
  } else if (isRecord(rawFields)) {
    for (const [key, val] of Object.entries(rawFields)) {
      if (val === null || val === undefined) continue;
      const value =
        typeof val === "string"
          ? val.trim()
          : typeof val === "number" || typeof val === "boolean"
            ? String(val)
            : JSON.stringify(val);
      if (value) fields.push({ label: key, value });
    }
  }

  const actions: A2UiCardAction[] = [];
  if (Array.isArray(data.actions)) {
    for (const act of data.actions) {
      if (typeof act === "string" && act.trim()) {
        actions.push({ label: act.trim(), prompt: act.trim() });
      } else if (isRecord(act)) {
        const label = asNonEmptyString(act.label) ?? asNonEmptyString(act.title);
        if (!label) continue;
        actions.push({
          id: asNonEmptyString(act.id),
          label,
          prompt: asNonEmptyString(act.prompt) ?? asNonEmptyString(act.value),
          variant: normalizeVariant(act.variant),
        });
      }
    }
  }

  return {
    ...(body ? { body } : {}),
    ...(badge ? { badge } : {}),
    ...(tone ? { tone } : {}),
    ...(fields.length > 0 ? { fields } : {}),
    ...(actions.length > 0 ? { actions } : {}),
  };
}

export function parseA2UiSurface(raw: unknown): A2UiSurface | null {
  const unpacked = unwrapJson(raw);
  if (!isRecord(unpacked)) return null;

  // Support direct surface payload or `{ surface: { ... } }` wrapper.
  const candidate =
    isRecord(unpacked.surface) && typeof unpacked.surface.kind === "string"
      ? unpacked.surface
      : unpacked;

  const rawKind = (asNonEmptyString(candidate.kind) ?? "").toLowerCase();
  const surfaceId = asNonEmptyString(candidate.surface_id) ?? asNonEmptyString(candidate.id) ?? "";
  if (!surfaceId) return null;

  const data = isRecord(candidate.data) ? candidate.data : {};
  const base: A2UiSurfaceBase = {
    a2ui_version: "1.0",
    surface_id: surfaceId,
    title: asNonEmptyString(candidate.title),
    description: asNonEmptyString(candidate.description),
    tool_call_id: asNonEmptyString(candidate.tool_call_id),
  };

  switch (rawKind) {
    case "form": {
      const fields = parseFormFields(data.fields);
      if (fields.length === 0) return null;
      return {
        ...base,
        kind: "form",
        data: {
          fields,
          submit_label: asNonEmptyString(data.submit_label),
        },
      };
    }

    case "choices":
    case "confirm": {
      const isConfirm = rawKind === "confirm";
      const options = parseChoiceOptions(data.options ?? data.choices, isConfirm, data);
      if (options.length === 0) return null;
      return {
        ...base,
        kind: isConfirm ? "confirm" : "choices",
        data: {
          options,
          multi: isConfirm ? false : data.multi === true,
          submit_label: asNonEmptyString(data.submit_label),
        },
      };
    }

    case "table": {
      const table = parseTableData(data);
      if (!table) return null;
      return { ...base, kind: "table", data: table };
    }

    case "chart": {
      const chart = parseChartData(data);
      if (!chart) return null;
      return { ...base, kind: "chart", data: chart };
    }

    case "metrics": {
      const metrics = parseMetricsData(data);
      if (!metrics) return null;
      return { ...base, kind: "metrics", data: metrics };
    }

    case "progress": {
      const items = parseActivityItems(data.items ?? data.steps ?? data.tasks);
      const percent = asFiniteNumber(data.percent);
      if (items.length === 0 && percent === undefined) return null;
      return {
        ...base,
        kind: "progress",
        data: {
          ...(percent !== undefined
            ? { percent: Math.min(100, Math.max(0, Math.round(percent))) }
            : {}),
          status: asNonEmptyString(data.status),
          items,
        },
      };
    }

    case "card": {
      const card = parseCardData(data);
      if (
        !card.body &&
        !card.fields?.length &&
        !card.actions?.length &&
        !base.title &&
        !base.description
      ) {
        return null;
      }
      return { ...base, kind: "card", data: card };
    }

    default:
      return null;
  }
}

export function parseClientAction(raw: unknown): A2UiClientAction | null {
  const unpacked = unwrapJson(raw);
  if (!isRecord(unpacked)) return null;
  const candidate = isRecord(unpacked.client_action) ? unpacked.client_action : unpacked;
  if (candidate.agui_client_action !== true) return null;
  const actionName = asNonEmptyString(candidate.action);
  if (!actionName || !VALID_ACTIONS.has(actionName as A2UiClientActionName)) return null;
  const params = isRecord(candidate.params) ? candidate.params : {};
  const toolCallId = asNonEmptyString(candidate.tool_call_id);
  return {
    agui_client_action: true,
    action: actionName as A2UiClientActionName,
    params,
    ...(toolCallId ? { tool_call_id: toolCallId } : {}),
  };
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
