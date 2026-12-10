import {
  COMMON_GROUPS,
  type CuratedFieldMeta,
  type CuratedOption,
  FIELD_META,
  pickText,
  SECTION_CATEGORY_MAP,
  SECTION_META,
} from "./configMetadata";

export type JsonSchema = {
  $defs?: Record<string, JsonSchema>;
  $ref?: string;
  type?: string | string[];
  title?: string;
  description?: string;
  default?: unknown;
  enum?: unknown[];
  const?: unknown;
  anyOf?: JsonSchema[];
  oneOf?: JsonSchema[];
  properties?: Record<string, JsonSchema>;
  additionalProperties?: boolean | JsonSchema;
  items?: JsonSchema;
  minimum?: number;
  maximum?: number;
  format?: string;
};

export type FieldKind =
  | "toggle"
  | "single_select"
  | "multi_select"
  | "tag_list"
  | "number"
  | "text"
  | "secret"
  | "object"
  | "object_list"
  | "key_value_map";

export type ResolvedOption = {
  readonly value: string;
  readonly labelEn: string;
  readonly labelZh: string;
  readonly descriptionEn: string;
  readonly descriptionZh: string;
  readonly recommended?: boolean;
};

export type FieldDescriptor = {
  readonly path: string;
  readonly key: string;
  readonly kind: FieldKind;
  readonly nullable: boolean;
  readonly integer: boolean;
  readonly min?: number;
  readonly max?: number;
  readonly defaultValue?: unknown;
  readonly schemaDescription?: string;
  readonly options: readonly ResolvedOption[];
  readonly children: readonly FieldDescriptor[];
  readonly isSecret: boolean;
  readonly dynamicSource?: "tools" | "providers";
  readonly allowCustom?: boolean;
  readonly meta?: CuratedFieldMeta;
};

export type SectionStats = {
  readonly total: number;
  readonly singleSelect: number;
  readonly multiSelect: number;
  readonly toggle: number;
};

export type ConfigSearchHit = {
  readonly sectionKey: string;
  readonly categoryId: string;
  readonly commonGroupId?: string;
  readonly path: string;
  readonly label: string;
  readonly description: string;
  readonly kind: FieldKind;
};

const SECRET_KEY_RE =
  /(?:^|_)(?:api_key|token|secret|password|signing_secret|bearer_token|private_key|pem)$/i;

const ACRONYMS: Record<string, string> = {
  a2a: "A2A",
  acl: "ACL",
  ai: "AI",
  aieos: "AIEOS",
  api: "API",
  cli: "CLI",
  cors: "CORS",
  cpu: "CPU",
  db: "DB",
  eu: "EU",
  fts: "FTS",
  hmac: "HMAC",
  http: "HTTP",
  https: "HTTPS",
  id: "ID",
  im: "IM",
  json: "JSON",
  jwks: "JWKS",
  jwt: "JWT",
  knn: "KNN",
  mb: "MB",
  mcp: "MCP",
  ms: "ms",
  oauth: "OAuth",
  otel: "OTEL",
  pem: "PEM",
  prx: "PRX",
  rag: "RAG",
  rps: "RPS",
  secs: "Seconds",
  spiffe: "SPIFFE",
  sql: "SQL",
  sqlite: "SQLite",
  sse: "SSE",
  tls: "TLS",
  toml: "TOML",
  ttl: "TTL",
  url: "URL",
  uri: "URI",
  usd: "USD",
};

const COMMON_GROUP_BY_PATH: Record<string, string> = Object.fromEntries(
  COMMON_GROUPS.flatMap((group) => group.fields.map((path) => [path, group.id])),
);

export function humanizeKey(key: string): string {
  return key
    .split("_")
    .filter(Boolean)
    .map((part) => {
      const lower = part.toLowerCase();
      if (ACRONYMS[lower]) return ACRONYMS[lower];
      return lower.charAt(0).toUpperCase() + lower.slice(1);
    })
    .join(" ");
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isMaskedSecret(value: unknown): boolean {
  if (value === "***") return true;
  if (Array.isArray(value) && value.length > 0 && value.every((item) => item === "***")) {
    return true;
  }
  return false;
}

export function cloneJson<T>(value: T): T {
  if (value === undefined) return value;
  return JSON.parse(JSON.stringify(value)) as T;
}

type ResolvedSchema = JsonSchema & {
  nullable: boolean;
  primaryType?: string;
};

function mergeSchemaMeta(target: JsonSchema, outer: JsonSchema): JsonSchema {
  return {
    ...target,
    description: outer.description ?? target.description,
    default: outer.default !== undefined ? outer.default : target.default,
    title: outer.title ?? target.title,
  };
}

function resolveSchemaNode(
  node: JsonSchema | undefined,
  defs: Record<string, JsonSchema>,
  seen: Set<string> = new Set(),
): ResolvedSchema {
  if (!node) return { nullable: false };

  if (node.$ref) {
    const refName = node.$ref.split("/").pop() ?? "";
    if (refName && !seen.has(refName) && defs[refName]) {
      const nextSeen = new Set(seen);
      nextSeen.add(refName);
      const merged = mergeSchemaMeta(defs[refName], node);
      const { $ref: _ref, ...rest } = merged;
      return resolveSchemaNode(rest, defs, nextSeen);
    }
  }

  for (const key of ["anyOf", "oneOf"] as const) {
    const variants = node[key];
    if (Array.isArray(variants) && variants.length > 0) {
      const hasNull = variants.some((v) => v.type === "null");
      const nonNull = variants.filter((v) => v.type !== "null");
      if (hasNull && nonNull.length === 1) {
        const inner = resolveSchemaNode(nonNull[0], defs, seen);
        return {
          ...inner,
          description: node.description ?? inner.description,
          default: node.default !== undefined ? node.default : inner.default,
          nullable: true,
        };
      }
    }
  }

  let nullable = false;
  let primaryType: string | undefined;
  if (Array.isArray(node.type)) {
    nullable = node.type.includes("null");
    primaryType = node.type.find((t) => t !== "null");
  } else if (typeof node.type === "string") {
    primaryType = node.type;
  }

  return {
    ...node,
    nullable,
    primaryType,
  };
}

function extractSchemaOptions(node: ResolvedSchema): ResolvedOption[] {
  const result: ResolvedOption[] = [];
  if (Array.isArray(node.enum)) {
    for (const raw of node.enum) {
      if (typeof raw !== "string") continue;
      result.push({
        value: raw,
        labelEn: humanizeKey(raw),
        labelZh: humanizeKey(raw),
        descriptionEn: "",
        descriptionZh: "",
      });
    }
  } else if (Array.isArray(node.oneOf)) {
    const allConst = node.oneOf.every(
      (entry) => typeof entry.const === "string" || Array.isArray(entry.enum),
    );
    if (allConst) {
      for (const entry of node.oneOf) {
        const val =
          typeof entry.const === "string"
            ? entry.const
            : Array.isArray(entry.enum) && typeof entry.enum[0] === "string"
              ? entry.enum[0]
              : null;
        if (!val) continue;
        const desc = (entry.description ?? "").trim();
        result.push({
          value: val,
          labelEn: humanizeKey(val),
          labelZh: humanizeKey(val),
          descriptionEn: desc,
          descriptionZh: desc,
        });
      }
    }
  }
  return result;
}

function mergeCuratedOptions(
  schemaOptions: readonly ResolvedOption[],
  curatedOptions?: readonly CuratedOption[],
): ResolvedOption[] {
  if (!curatedOptions || curatedOptions.length === 0) return [...schemaOptions];
  const byValue = new Map<string, ResolvedOption>();
  for (const opt of curatedOptions) {
    byValue.set(opt.value, {
      value: opt.value,
      labelEn: opt.label.en,
      labelZh: opt.label.zh,
      descriptionEn: opt.description.en,
      descriptionZh: opt.description.zh,
      recommended: opt.recommended,
    });
  }
  for (const opt of schemaOptions) {
    if (!byValue.has(opt.value)) {
      byValue.set(opt.value, opt);
    }
  }
  return Array.from(byValue.values());
}

function buildFieldDescriptor(
  path: string,
  key: string,
  rawNode: JsonSchema,
  defs: Record<string, JsonSchema>,
  depth: number,
): FieldDescriptor {
  const node = resolveSchemaNode(rawNode, defs);
  const meta = FIELD_META[path];
  const schemaOptions = extractSchemaOptions(node);
  const options = mergeCuratedOptions(schemaOptions, meta?.options);
  const primaryType = node.primaryType;

  let kind: FieldKind = "text";
  let children: FieldDescriptor[] = [];
  let isSecret = meta?.kindOverride === "secret" || SECRET_KEY_RE.test(key);

  if (primaryType === "boolean") {
    kind = "toggle";
    isSecret = false;
  } else if (primaryType === "integer" || primaryType === "number") {
    kind = "number";
    isSecret = false;
  } else if (primaryType === "array") {
    const itemSchema = resolveSchemaNode(node.items, defs);
    if (itemSchema.primaryType === "string" || itemSchema.primaryType === "integer") {
      kind = meta?.kindOverride === "multi_select" ? "multi_select" : "tag_list";
    } else {
      kind = "object_list";
    }
    isSecret = SECRET_KEY_RE.test(key);
  } else if (primaryType === "object") {
    const propKeys = node.properties ? Object.keys(node.properties) : [];
    if (propKeys.length > 0 && depth < 4) {
      kind = "object";
      children = propKeys.map((childKey) =>
        buildFieldDescriptor(
          `${path}.${childKey}`,
          childKey,
          node.properties?.[childKey] ?? {},
          defs,
          depth + 1,
        ),
      );
    } else if (node.additionalProperties) {
      kind = "key_value_map";
    } else {
      kind = "object";
    }
    isSecret = false;
  } else if (
    meta?.kindOverride === "single_select" ||
    options.length > 0 ||
    meta?.dynamicSource === "providers"
  ) {
    kind = "single_select";
    isSecret = false;
  } else if (isSecret) {
    kind = "secret";
  } else {
    kind = "text";
  }

  return {
    path,
    key,
    kind,
    nullable: node.nullable,
    integer: primaryType === "integer",
    min: typeof node.minimum === "number" ? node.minimum : undefined,
    max: typeof node.maximum === "number" ? node.maximum : undefined,
    defaultValue: node.default,
    schemaDescription: node.description?.trim(),
    options,
    children,
    isSecret,
    dynamicSource: meta?.dynamicSource,
    allowCustom: meta?.allowCustom,
    meta,
  };
}

export function buildAllSectionDescriptors(schema: JsonSchema): Record<string, FieldDescriptor> {
  const defs = schema.$defs ?? {};
  const props = schema.properties ?? {};
  const out: Record<string, FieldDescriptor> = {};
  for (const [key, propSchema] of Object.entries(props)) {
    out[key] = buildFieldDescriptor(key, key, propSchema, defs, 0);
  }
  return out;
}

export function findFieldDescriptor(
  sections: Record<string, FieldDescriptor>,
  path: string,
): FieldDescriptor | undefined {
  const parts = path.split(".");
  const rootKey = parts[0];
  if (!rootKey) return undefined;
  let current: FieldDescriptor | undefined = sections[rootKey];
  for (let i = 1; i < parts.length && current; i += 1) {
    const seg = parts[i];
    current = current.children.find((child) => child.key === seg);
  }
  return current;
}

export function sectionFieldStats(descriptor: FieldDescriptor | undefined): SectionStats {
  if (!descriptor) return { total: 0, singleSelect: 0, multiSelect: 0, toggle: 0 };
  if (descriptor.kind !== "object" || descriptor.children.length === 0) {
    return {
      total: descriptor.kind === "object" ? 0 : 1,
      singleSelect: descriptor.kind === "single_select" ? 1 : 0,
      multiSelect: descriptor.kind === "multi_select" ? 1 : 0,
      toggle: descriptor.kind === "toggle" ? 1 : 0,
    };
  }
  let total = 0;
  let singleSelect = 0;
  let multiSelect = 0;
  let toggle = 0;
  const walk = (node: FieldDescriptor) => {
    if (node.kind === "object" && node.children.length > 0) {
      for (const child of node.children) walk(child);
      return;
    }
    if (node.kind === "object") return;
    total += 1;
    if (node.kind === "single_select") singleSelect += 1;
    else if (node.kind === "multi_select") multiSelect += 1;
    else if (node.kind === "toggle") toggle += 1;
  };
  walk(descriptor);
  return { total, singleSelect, multiSelect, toggle };
}

export function getValueAtPath(root: Record<string, unknown>, path: string): unknown {
  const parts = path.split(".");
  let cursor: unknown = root;
  for (const seg of parts) {
    if (!isRecord(cursor)) return undefined;
    cursor = cursor[seg];
  }
  return cursor;
}

export function setValueAtPath(
  root: Record<string, unknown>,
  path: string,
  value: unknown,
): Record<string, unknown> {
  const parts = path.split(".");
  const clone = { ...root };
  let cursor: Record<string, unknown> = clone;
  for (let i = 0; i < parts.length - 1; i += 1) {
    const seg = parts[i] ?? "";
    const next = cursor[seg];
    const copied = isRecord(next) ? { ...next } : {};
    cursor[seg] = copied;
    cursor = copied;
  }
  const leaf = parts[parts.length - 1] ?? "";
  cursor[leaf] = value;
  return clone;
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return false;
    return a.every((item, idx) => deepEqual(item, b[idx]));
  }
  if (isRecord(a) && isRecord(b)) {
    const keysA = Object.keys(a);
    const keysB = Object.keys(b);
    if (keysA.length !== keysB.length) return false;
    return keysA.every((k) => Object.hasOwn(b, k) && deepEqual(a[k], b[k]));
  }
  return false;
}

function diffNode(
  original: unknown,
  draft: unknown,
  descriptor: FieldDescriptor | undefined,
): { changed: boolean; value?: unknown } {
  if (deepEqual(original, draft)) return { changed: false };

  // Never send unchanged masked secrets or masked placeholder arrays back to the backend.
  if (isMaskedSecret(draft)) return { changed: false };
  if (
    descriptor?.kind === "secret" &&
    (draft === "" || draft === undefined) &&
    original === "***"
  ) {
    return { changed: false };
  }

  if (descriptor?.kind === "object" && descriptor.children.length > 0) {
    if (draft === null) {
      return original === null || original === undefined
        ? { changed: false }
        : { changed: true, value: null };
    }
    if (isRecord(draft)) {
      const origObj = isRecord(original) ? original : {};
      const patch: Record<string, unknown> = {};
      for (const child of descriptor.children) {
        const res = diffNode(origObj[child.key], draft[child.key], child);
        if (res.changed) patch[child.key] = res.value;
      }
      if (Object.keys(patch).length === 0) return { changed: false };
      return { changed: true, value: patch };
    }
  }

  return { changed: true, value: draft };
}

export function computeConfigPatch(
  original: Record<string, unknown>,
  draft: Record<string, unknown>,
  sections: Record<string, FieldDescriptor>,
): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  const keys = new Set([...Object.keys(sections), ...Object.keys(draft)]);
  for (const key of keys) {
    const res = diffNode(original[key], draft[key], sections[key]);
    if (res.changed) {
      patch[key] = res.value;
    }
  }
  return patch;
}

export function countPatchLeaves(patch: unknown): number {
  if (!isRecord(patch)) return 1;
  const entries = Object.entries(patch);
  if (entries.length === 0) return 0;
  let count = 0;
  for (const [, val] of entries) {
    count += isRecord(val) ? Math.max(1, countPatchLeaves(val)) : 1;
  }
  return count;
}

export function collectDirtyPaths(patch: Record<string, unknown>, prefix = ""): Set<string> {
  const out = new Set<string>();
  for (const [key, val] of Object.entries(patch)) {
    const full = prefix ? `${prefix}.${key}` : key;
    if (isRecord(val) && Object.keys(val).length > 0) {
      for (const nested of collectDirtyPaths(val, full)) out.add(nested);
    } else {
      out.add(full);
    }
  }
  return out;
}

export function fieldLabel(descriptor: FieldDescriptor, lang: string): string {
  if (descriptor.meta?.label) return pickText(descriptor.meta.label, lang);
  const secMeta = SECTION_META[descriptor.path];
  if (secMeta) return pickText(secMeta.title, lang);
  return humanizeKey(descriptor.key);
}

export function fieldDescription(descriptor: FieldDescriptor, lang: string): string {
  if (descriptor.meta?.description) return pickText(descriptor.meta.description, lang);
  const secMeta = SECTION_META[descriptor.path];
  if (secMeta) return pickText(secMeta.description, lang);
  return descriptor.schemaDescription ?? "";
}

export function searchConfigFields(
  sections: Record<string, FieldDescriptor>,
  lang: string,
  rawQuery: string,
  limit = 28,
): ConfigSearchHit[] {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return [];
  const hits: Array<{ score: number; hit: ConfigSearchHit }> = [];

  const visit = (sectionKey: string, node: FieldDescriptor) => {
    const label = fieldLabel(node, lang);
    const description = fieldDescription(node, lang);
    const pathLower = node.path.toLowerCase();
    const labelLower = label.toLowerCase();
    const descLower = description.toLowerCase();
    const schemaDescLower = (node.schemaDescription ?? "").toLowerCase();

    let score = 0;
    if (pathLower === q || labelLower === q) score = 100;
    else if (pathLower.startsWith(q) || labelLower.startsWith(q)) score = 75;
    else if (labelLower.includes(q)) score = 60;
    else if (pathLower.includes(q)) score = 50;
    else if (descLower.includes(q) || schemaDescLower.includes(q)) score = 25;

    if (score > 0) {
      if (COMMON_GROUP_BY_PATH[node.path]) score += 10;
      hits.push({
        score,
        hit: {
          sectionKey,
          categoryId: SECTION_CATEGORY_MAP[sectionKey] ?? "protocols",
          commonGroupId: COMMON_GROUP_BY_PATH[node.path],
          path: node.path,
          label,
          description,
          kind: node.kind,
        },
      });
    }

    if (node.kind === "object" && node.children.length > 0) {
      for (const child of node.children) {
        visit(sectionKey, child);
      }
    }
  };

  for (const [sectionKey, descriptor] of Object.entries(sections)) {
    visit(sectionKey, descriptor);
  }

  hits.sort((a, b) => b.score - a.score || a.hit.path.localeCompare(b.hit.path));
  return hits.slice(0, limit).map((entry) => entry.hit);
}
