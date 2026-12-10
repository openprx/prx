import type {
  A2UiCardAction,
  A2UiCardField,
  A2UiCardSurface,
  A2UiChartSeries,
  A2UiChartSurface,
  A2UiChartType,
  A2UiChoiceOption,
  A2UiClientAction,
  A2UiClientActionName,
  A2UiFormField,
  A2UiFormFieldType,
  A2UiMetricItem,
  A2UiMetricsSurface,
  A2UiSelectOption,
  A2UiSurface,
  A2UiTableColumn,
  A2UiTableSurface,
  ActivityItem,
  ActivityItemStatus,
} from "./a2ui";

type A2UiSurfaceBase = {
  a2ui_version: "1.0";
  surface_id: string;
  title?: string;
  description?: string;
  tool_call_id?: string;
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

export function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

export function asNonEmptyString(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return trimmed ? trimmed : undefined;
}

export function asFiniteNumber(value: unknown): number | undefined {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return undefined;
}

export function unwrapJson(raw: unknown): unknown {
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

export function parseActivityItem(raw: unknown, fallbackIndex: number): ActivityItem | null {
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

export function parseActivityItems(raw: unknown): ActivityItem[] {
  if (!Array.isArray(raw)) return [];
  const items: ActivityItem[] = [];
  for (let i = 0; i < raw.length; i++) {
    const parsed = parseActivityItem(raw[i], i);
    if (parsed) items.push(parsed);
  }
  return items;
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
