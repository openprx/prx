import { createSignal } from "solid-js";
import { get } from "./api";
export interface Status {
  version: string;
  uptime_seconds: number;
  model: string;
  memory_backend: string;
  gateway_port: number;
  channels: string[];
  provider_degraded: boolean;
  active_config_generation: number;
  config_reload_status: string;
}
export interface Bootstrap {
  autonomy: string;
  version: string;
  default_skin: string;
  skins: string[];
  locales: string[];
  override_active: boolean;
}
export interface Cost {
  selected: { cost_usd?: number; total_tokens?: number; requests?: number } | null;
}
export type Snapshot<T> = { value?: T; error?: unknown; loading: boolean };
export function resource<T>(path: `/api/${string}`) {
  const [state, set] = createSignal<Snapshot<T>>({ loading: true });
  return {
    state,
    async refresh(signal: AbortSignal = new AbortController().signal) {
      try {
        const value = await get<T>(path, signal);
        if (!signal.aborted) set({ value, loading: false });
      } catch (error) {
        if (!signal.aborted) set((previous) => ({ ...previous, error, loading: false }));
      }
    },
  };
}
export const status = resource<Status>("/api/status");
export const bootstrap = resource<Bootstrap>("/api/console/bootstrap");
export const cost = resource<Cost>("/api/cost?window=today");
export const [connection, setConnection] = createSignal<"connected" | "reconnecting" | "degraded">(
  "reconnecting",
);

export interface SessionSummary {
  session_id: string;
  sender: string;
  channel: string;
  status: string;
  created_at: string;
  updated_at: string;
  message_count: number;
  last_message_preview?: string;
}
export interface PromptTemplate {
  slug: string;
  title: string;
  description: string;
  content: string;
  tags: string[];
  updated_at: string;
}
export const sessions = resource<SessionSummary[]>("/api/sessions");
export const agents = resource<{ agents: { name: string; status?: string }[] }>("/api/agents");
export const skills = resource<{
  skills: { name: string; description: string; enabled: boolean }[];
}>("/api/skills");
export const prompts = resource<PromptTemplate[]>("/api/prompts");
export interface ModelCatalogEntry {
  provider: string;
  model: string;
  source?: string;
  context_window?: number | null;
  lifecycle_warning?: string | null;
  operations?: Record<string, string>;
}
export interface ConfiguredProvider {
  provider: string;
  default?: boolean;
  fallback?: boolean;
  declarations?: number;
  endpoint?: string | null;
}
export interface ChatDefaults {
  chat: {
    provider: string;
    model: string;
    resolved?: boolean;
    status?: string;
    reasoning_kind?: "reasoning_effort" | "level" | null;
    reasoning_levels?: string[];
    reasoning_effort?: string | null;
  };
  embedding?: {
    provider: string;
    model: string;
  };
}
export const providers = resource<{ providers: ConfiguredProvider[] }>("/api/providers");
export const models = resource<{
  models: ModelCatalogEntry[];
}>("/api/models");
export const defaults = resource<ChatDefaults>("/api/defaults");
