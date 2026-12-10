import { createSignal } from "solid-js";
import type { MessageKey } from "../i18n";
import { get } from "./api";
import type { Snapshot } from "./store";

export type ChannelConnectionState =
  | "connected"
  | "connecting"
  | "reconnecting"
  | "degraded"
  | "disconnected"
  | "disabled"
  | "unconfigured"
  | "unknown"
  | "stale";

export type ChannelStateSnapshot = {
  channel: string;
  account_label?: string;
  bound_agent?: string;
  state: ChannelConnectionState;
  source: string;
  observed_at_ms: number;
  freshness_ttl_ms: number;
  delivery_ack_supported: boolean;
  recipient_read_supported: boolean;
  last_ok_at_ms?: number;
  last_inbound_ms_ago?: number;
  last_outbound_ms_ago?: number;
  outbox_pending?: number;
  in_flight_turns: number;
  restart_count: number;
  detail?: string;
};

export type MessageFlowStage = {
  stage: string;
  kind?: string;
  outcome?: string;
};

export type MessageFlowSnapshot = {
  channel: string;
  direction: "inbound" | "outbound" | "bidirectional";
  stage: MessageFlowStage;
  peer_fingerprint: string;
  transport_ack: string;
  recipient_read: string;
  payload_bytes?: number;
  latency_ms?: number;
  retry_count: number;
  error_code?: string;
};

export type WorkerLifecycleStatus =
  | "running"
  | "needs_input"
  | "orphaned"
  | "completed"
  | "failed"
  | "cancelled";

export type WorkerStateSnapshot = {
  work_kind: string;
  status: WorkerLifecycleStatus;
  run_id?: string;
  parent_run_id?: string;
  agent_id?: string;
  origin: string;
  elapsed_ms: number;
  detail?: string;
};

export type ScheduleEngine = "cron" | "xin" | "task";

export type ScheduleRunStatus =
  | "ready"
  | "claimed"
  | "running"
  | "completed"
  | "failed"
  | "cancelled"
  | "skipped"
  | "paused"
  | "disabled";

export type ScheduleStateSnapshot = {
  engine: ScheduleEngine;
  job_or_task_id: string;
  status: ScheduleRunStatus;
  duration_ms?: number;
  next_run_at_ms?: number;
  error_code?: string;
};

export type ProviderStateSnapshot = {
  provider: string;
  model: string;
  circuit_state: "closed" | "open" | "half_open";
  available: boolean;
  last_outcome_ok?: boolean;
  latency_ms?: number;
  rate_limited: boolean;
  retry_in_ms?: number;
  consecutive_failures: number;
  error_class?: string;
};

export type SystemStateSnapshot = {
  prx_version: string;
  pid: number;
  active_config_generation: number;
  config_revision_sha256_prefix: string;
  reload_status: string;
  reload_in_progress: boolean;
  restart_required?: string[];
  uptime_seconds: number;
  health_ready: boolean;
  detail?: string;
};

export type PipelineSelfHealth = {
  ring_capacity: number;
  ring_len: number;
  active_subscribers: number;
  max_subscribers: number;
  published_total: number;
  coalesced_updates: number;
  dropped_subscriber_frames: number;
  resync_count: number;
  ring_evicted_total: number;
};

export type RedactedOperationalState =
  | ({ domain: "channel" } & ChannelStateSnapshot)
  | ({ domain: "message_flow" } & MessageFlowSnapshot)
  | ({ domain: "worker" } & WorkerStateSnapshot)
  | ({ domain: "schedule" } & ScheduleStateSnapshot)
  | ({ domain: "provider" } & ProviderStateSnapshot)
  | ({ domain: "memory_index" } & Record<string, unknown>)
  | ({ domain: "system" } & SystemStateSnapshot)
  | ({ domain: "pipeline_health" } & PipelineSelfHealth);

export type AwarenessEnvelope = {
  schema_version: number;
  instance_id: string;
  producer: { subsystem: string; pid: number };
  event_id: string;
  stream_generation: number;
  stream: string;
  producer_seq: number;
  hub_seq: number;
  occurred_at_ms: number;
  observed_at_ms: number;
  kind: string;
  entity_id: string;
  correlation_id?: string;
  scope: Record<string, unknown>;
  redacted_state: RedactedOperationalState;
};

export type AwarenessSummaryCounts = {
  channels: number;
  active_flows: number;
  active_workers: number;
  schedules: number;
  providers: number;
  recent_history: number;
};

export type AwarenessSnapshot = {
  schema_version: number;
  instance_id: string;
  stream_generation: number;
  watermark_hub_seq: number;
  cursor: string;
  observed_at_ms: number;
  summary_counts: AwarenessSummaryCounts;
  pipeline_health: PipelineSelfHealth;
  channels: AwarenessEnvelope[];
  active_flows: AwarenessEnvelope[];
  active_workers: AwarenessEnvelope[];
  schedules: AwarenessEnvelope[];
  providers: AwarenessEnvelope[];
  system?: AwarenessEnvelope;
  recent_history: AwarenessEnvelope[];
};

export type ServerAwarenessFrame =
  | {
      type: "resync_snapshot";
      resync_reason: string;
      stream_generation: number;
      watermark_hub_seq: number;
      cursor: string;
      snapshot: AwarenessSnapshot;
    }
  | {
      type: "event";
      envelope: AwarenessEnvelope;
    }
  | {
      type: "lagged";
      skipped_frames: number;
      latest_hub_seq: number;
      stream_generation: number;
      resync_recommended: boolean;
    }
  | {
      type: "heartbeat";
      stream_generation: number;
      watermark_hub_seq: number;
      observed_at_ms: number;
    };

export type AwarenessWsStatus = "connecting" | "connected" | "reconnecting" | "degraded";

const MAX_RECENT_HISTORY = 64;

function upsertByEntityId(
  list: AwarenessEnvelope[],
  incoming: AwarenessEnvelope,
): AwarenessEnvelope[] {
  const idx = list.findIndex((item) => item.entity_id === incoming.entity_id);
  if (idx === -1) return [...list, incoming];
  const next = list.slice();
  next[idx] = incoming;
  return next;
}

function removeByEntityId(list: AwarenessEnvelope[], entityId: string): AwarenessEnvelope[] {
  if (!list.some((item) => item.entity_id === entityId)) return list;
  return list.filter((item) => item.entity_id !== entityId);
}

function pushHistory(list: AwarenessEnvelope[], incoming: AwarenessEnvelope): AwarenessEnvelope[] {
  const next = [...list, incoming];
  return next.length > MAX_RECENT_HISTORY ? next.slice(next.length - MAX_RECENT_HISTORY) : next;
}

function isActiveWorkerStatus(status: WorkerLifecycleStatus): boolean {
  return status === "running" || status === "needs_input" || status === "orphaned";
}

function isTerminalScheduleStatus(status: ScheduleRunStatus): boolean {
  return (
    status === "completed" || status === "failed" || status === "cancelled" || status === "skipped"
  );
}

export function applyAwarenessEnvelope(
  prev: AwarenessSnapshot,
  envelope: AwarenessEnvelope,
): AwarenessSnapshot {
  if (envelope.stream_generation !== prev.stream_generation) {
    return prev;
  }

  let channels = prev.channels;
  let activeFlows = prev.active_flows;
  let activeWorkers = prev.active_workers;
  let schedules = prev.schedules;
  let providers = prev.providers;
  let system = prev.system;
  let recentHistory = prev.recent_history;
  let pipelineHealth = prev.pipeline_health;

  const state = envelope.redacted_state;
  switch (state.domain) {
    case "channel":
      channels = upsertByEntityId(channels, envelope);
      break;
    case "message_flow":
      if (state.stage?.stage === "terminal_outcome") {
        activeFlows = removeByEntityId(activeFlows, envelope.entity_id);
        recentHistory = pushHistory(recentHistory, envelope);
      } else {
        activeFlows = upsertByEntityId(activeFlows, envelope);
      }
      break;
    case "worker":
      if (isActiveWorkerStatus(state.status)) {
        activeWorkers = upsertByEntityId(activeWorkers, envelope);
      } else {
        activeWorkers = removeByEntityId(activeWorkers, envelope.entity_id);
        recentHistory = pushHistory(recentHistory, envelope);
      }
      break;
    case "schedule":
      if (isTerminalScheduleStatus(state.status)) {
        schedules = removeByEntityId(schedules, envelope.entity_id);
        recentHistory = pushHistory(recentHistory, envelope);
      } else {
        schedules = upsertByEntityId(schedules, envelope);
      }
      break;
    case "provider":
      providers = upsertByEntityId(providers, envelope);
      break;
    case "system":
      system = envelope;
      break;
    case "memory_index":
      recentHistory = pushHistory(recentHistory, envelope);
      break;
    case "pipeline_health":
      pipelineHealth = {
        ring_capacity: state.ring_capacity,
        ring_len: state.ring_len,
        active_subscribers: state.active_subscribers,
        max_subscribers: state.max_subscribers,
        published_total: state.published_total,
        coalesced_updates: state.coalesced_updates,
        dropped_subscriber_frames: state.dropped_subscriber_frames,
        resync_count: state.resync_count,
        ring_evicted_total: state.ring_evicted_total,
      };
      break;
  }

  const watermark = Math.max(prev.watermark_hub_seq, envelope.hub_seq);
  return {
    ...prev,
    watermark_hub_seq: watermark,
    cursor: `${envelope.stream_generation}:${watermark}`,
    observed_at_ms: Math.max(prev.observed_at_ms, envelope.observed_at_ms),
    pipeline_health: pipelineHealth,
    channels,
    active_flows: activeFlows,
    active_workers: activeWorkers,
    schedules,
    providers,
    system,
    recent_history: recentHistory,
    summary_counts: {
      channels: channels.length,
      active_flows: activeFlows.length,
      active_workers: activeWorkers.length,
      schedules: schedules.length,
      providers: providers.length,
      recent_history: recentHistory.length,
    },
  };
}

const [awarenessState, setAwarenessState] = createSignal<Snapshot<AwarenessSnapshot>>({
  loading: true,
});
const [awarenessWsStatus, setAwarenessWsStatus] = createSignal<AwarenessWsStatus>("connecting");
let lastHttpSuccessSeq = 0;
const httpSuccessListeners = new Set<() => void>();

export function onAwarenessHttpSuccess(fn: () => void): () => void {
  httpSuccessListeners.add(fn);
  return () => {
    httpSuccessListeners.delete(fn);
  };
}

export const awareness = {
  state: awarenessState,
  wsStatus: awarenessWsStatus,
  setWsStatus: setAwarenessWsStatus,
  async refresh(signal: AbortSignal = new AbortController().signal) {
    try {
      const value = await get<AwarenessSnapshot>("/api/awareness/snapshot", signal);
      if (!signal.aborted) {
        setAwarenessState({ value, loading: false });
        lastHttpSuccessSeq += 1;
        for (const fn of httpSuccessListeners) {
          try {
            fn();
          } catch {
            // Isolate listener errors.
          }
        }
      }
    } catch (error) {
      if (!signal.aborted) {
        setAwarenessState((previous) => ({ ...previous, error, loading: false }));
      }
    }
  },
  applyServerFrame(frame: ServerAwarenessFrame): {
    resyncRequested: boolean;
    cursor?: string;
  } {
    if (!frame || typeof frame !== "object" || typeof frame.type !== "string") {
      return { resyncRequested: false };
    }
    if (frame.type === "resync_snapshot" && frame.snapshot) {
      setAwarenessState({ value: frame.snapshot, loading: false });
      return { resyncRequested: false, cursor: frame.cursor || frame.snapshot.cursor };
    }
    if (frame.type === "event" && frame.envelope) {
      let nextCursor: string | undefined;
      setAwarenessState((previous) => {
        if (!previous.value) return previous;
        const updated = applyAwarenessEnvelope(previous.value, frame.envelope);
        nextCursor = updated.cursor;
        return { value: updated, loading: false };
      });
      return { resyncRequested: false, cursor: nextCursor };
    }
    if (frame.type === "heartbeat") {
      let nextCursor: string | undefined;
      setAwarenessState((previous) => {
        if (!previous.value) return previous;
        if (previous.value.stream_generation !== frame.stream_generation) return previous;
        const watermark = Math.max(previous.value.watermark_hub_seq, frame.watermark_hub_seq);
        nextCursor = `${frame.stream_generation}:${watermark}`;
        return {
          value: {
            ...previous.value,
            watermark_hub_seq: watermark,
            cursor: nextCursor,
            observed_at_ms: Math.max(previous.value.observed_at_ms, frame.observed_at_ms),
          },
          loading: false,
        };
      });
      return { resyncRequested: false, cursor: nextCursor };
    }
    if (frame.type === "lagged") {
      return { resyncRequested: true };
    }
    return { resyncRequested: false };
  },
  get httpSuccessCount() {
    return lastHttpSuccessSeq;
  },
};

export function evaluateChannelFreshness(
  snap: ChannelStateSnapshot,
  nowMs: number = Date.now(),
): ChannelStateSnapshot {
  if (snap.state === "connected" && snap.freshness_ttl_ms > 0) {
    if (nowMs - snap.observed_at_ms > snap.freshness_ttl_ms * 2) {
      return { ...snap, state: "stale" };
    }
  }
  return snap;
}

export function extractChannelSnapshots(
  snapshot: AwarenessSnapshot | undefined,
  nowMs: number = Date.now(),
): ChannelStateSnapshot[] {
  if (!snapshot) return [];
  const out: ChannelStateSnapshot[] = [];
  for (const env of snapshot.channels) {
    if (env.redacted_state?.domain === "channel") {
      out.push(evaluateChannelFreshness(env.redacted_state, nowMs));
    }
  }
  return out;
}

const CHANNEL_STATE_PRIORITY: Record<ChannelConnectionState, number> = {
  connected: 9,
  reconnecting: 8,
  connecting: 7,
  degraded: 6,
  stale: 5,
  disconnected: 4,
  disabled: 3,
  unknown: 2,
  unconfigured: 1,
};

export function channelAwarenessFor(
  snapshot: AwarenessSnapshot | undefined,
  channelName: string,
  nowMs: number = Date.now(),
): ChannelStateSnapshot | undefined {
  const matches = extractChannelSnapshots(snapshot, nowMs).filter(
    (item) => item.channel === channelName,
  );
  if (matches.length === 0) return undefined;
  matches.sort((a, b) => {
    const prioDiff = CHANNEL_STATE_PRIORITY[b.state] - CHANNEL_STATE_PRIORITY[a.state];
    if (prioDiff !== 0) return prioDiff;
    return b.observed_at_ms - a.observed_at_ms;
  });
  return matches[0];
}

export function extractScheduleSnapshots(
  snapshot: AwarenessSnapshot | undefined,
): ScheduleStateSnapshot[] {
  if (!snapshot) return [];
  const out: ScheduleStateSnapshot[] = [];
  for (const env of snapshot.schedules) {
    if (env.redacted_state?.domain === "schedule") {
      out.push(env.redacted_state);
    }
  }
  return out;
}

export function extractWorkerSnapshots(
  snapshot: AwarenessSnapshot | undefined,
): WorkerStateSnapshot[] {
  if (!snapshot) return [];
  const out: WorkerStateSnapshot[] = [];
  for (const env of snapshot.active_workers) {
    if (env.redacted_state?.domain === "worker") {
      out.push(env.redacted_state);
    }
  }
  return out;
}

export function channelStateTone(
  state: ChannelConnectionState,
): "success" | "warning" | "danger" | "neutral" {
  switch (state) {
    case "connected":
      return "success";
    case "connecting":
    case "reconnecting":
    case "stale":
      return "warning";
    case "degraded":
    case "disconnected":
      return "danger";
    default:
      return "neutral";
  }
}

export function channelStateLabelKey(state: ChannelConnectionState): MessageKey {
  switch (state) {
    case "connected":
      return "awareness.channelState.connected";
    case "connecting":
      return "awareness.channelState.connecting";
    case "reconnecting":
      return "awareness.channelState.reconnecting";
    case "degraded":
      return "awareness.channelState.degraded";
    case "disconnected":
      return "awareness.channelState.disconnected";
    case "disabled":
      return "awareness.channelState.disabled";
    case "unconfigured":
      return "awareness.channelState.unconfigured";
    case "stale":
      return "awareness.channelState.stale";
    default:
      return "awareness.channelState.unknown";
  }
}

export function scheduleStatusTone(
  status: ScheduleRunStatus,
): "success" | "warning" | "danger" | "neutral" {
  switch (status) {
    case "ready":
    case "running":
    case "completed":
      return "success";
    case "claimed":
    case "paused":
    case "skipped":
      return "warning";
    case "failed":
      return "danger";
    default:
      return "neutral";
  }
}

export function scheduleStatusLabelKey(status: ScheduleRunStatus): MessageKey {
  switch (status) {
    case "ready":
      return "awareness.scheduleStatus.ready";
    case "claimed":
      return "awareness.scheduleStatus.claimed";
    case "running":
      return "awareness.scheduleStatus.running";
    case "completed":
      return "awareness.scheduleStatus.completed";
    case "failed":
      return "awareness.scheduleStatus.failed";
    case "cancelled":
      return "awareness.scheduleStatus.cancelled";
    case "skipped":
      return "awareness.scheduleStatus.skipped";
    case "paused":
      return "awareness.scheduleStatus.paused";
    default:
      return "awareness.scheduleStatus.disabled";
  }
}
