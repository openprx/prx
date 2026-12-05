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
function resource<T>(path: `/api/${string}`) {
  const [state, set] = createSignal<Snapshot<T>>({ loading: true });
  return {
    state,
    async refresh(signal: AbortSignal) {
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
