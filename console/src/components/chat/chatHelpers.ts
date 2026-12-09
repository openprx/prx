import { parseA2UiUserSubmission } from "../../lib/a2ui";
import {
  type ChatDetailLevel,
  type ChatEnterMode,
  type ChatMessage,
  firstNonEmptyLine,
  type TurnTrace,
} from "../../lib/chatTrace";
import type { ConfiguredProvider, ModelCatalogEntry } from "../../lib/store";
import type { ModelOptionGroup } from "./Composer";
import type { TurnNavItem } from "./TurnNavigator";

export type Job = {
  job_id: string;
  label: string;
  status: string;
  http_status?: number;
  result?: { reply?: string; status?: string };
};

export type Live = {
  text: string;
  tools: { tool: string; phase: string }[];
  gap: boolean;
  run?: string;
};

export const emptyLive = (): Live => ({ text: "", tools: [], gap: false });

export const MAX_ATTACHMENTS = 10;
export const MAX_ATTACHMENT_BYTES = 20 * 1024 * 1024;

export function readStoredDetailLevel(): ChatDetailLevel {
  try {
    const raw = localStorage.getItem("prx.chat.detail");
    if (raw === "compact" || raw === "standard" || raw === "detailed") return raw;
  } catch {
    // Ignore restricted storage errors.
  }
  return "standard";
}

export function readStoredEnterMode(): ChatEnterMode {
  try {
    const raw = localStorage.getItem("prx.chat.enter");
    if (raw === "enter" || raw === "mod-enter") return raw;
  } catch {
    // Ignore restricted storage errors.
  }
  return "enter";
}

export function upsertTraceList(list: TurnTrace[], incoming: TurnTrace): TurnTrace[] {
  const index = list.findIndex((item) => item.run_id === incoming.run_id);
  if (index === -1) return [...list, incoming];
  const next = list.slice();
  next[index] = incoming;
  return next;
}

export function makeFallbackRunningTrace(sessionId: string, runId: string): TurnTrace {
  return {
    run_id: runId,
    session_id: sessionId,
    status: "running",
    started_at: new Date().toISOString(),
    steps: [],
  };
}

export function traceContentScore(trace: TurnTrace): number {
  let score = trace.steps.length * 100;
  for (const step of trace.steps) {
    if (step.kind === "reasoning" || step.kind === "text") {
      score += step.text.length;
    } else if (step.kind === "tool") {
      score += step.args.length + (step.result?.length ?? 0);
    }
  }
  return score;
}

export function buildChatModelGroups(
  rawModels: ModelCatalogEntry[],
  configuredProviders: ConfiguredProvider[],
  currentProvider: string,
  currentModel: string,
): ModelOptionGroup[] {
  const configuredSet = new Set(configuredProviders.map((p) => p.provider.trim()).filter(Boolean));
  const curProvider = currentProvider.trim();
  const curModel = currentModel.trim();
  if (curProvider) configuredSet.add(curProvider);

  const byProvider = new Map<
    string,
    Map<string, { key: string; provider: string; model: string; custom: boolean }>
  >();

  const add = (provider: string, model: string, custom: boolean) => {
    const p = provider.trim();
    const m = model.trim();
    if (!p || !m || m === "*") return;
    if (!configuredSet.has(p)) return;
    let bucket = byProvider.get(p);
    if (!bucket) {
      bucket = new Map();
      byProvider.set(p, bucket);
    }
    if (!bucket.has(m)) {
      bucket.set(m, { key: `${p}\u001f${m}`, provider: p, model: m, custom });
    }
  };

  if (curProvider && curModel) {
    add(curProvider, curModel, false);
  }

  for (const entry of rawModels) {
    const providerName = entry.provider.trim();
    if (!configuredSet.has(providerName)) continue;
    const ops = Object.values(entry.operations ?? {});
    if (ops.some((val) => val.includes("retired"))) continue;
    const chatOp = entry.operations?.chat;
    if (chatOp?.toLowerCase().includes("unsupported")) continue;
    const isCustom = Boolean(entry.source && !entry.source.includes("catalog"));
    add(providerName, entry.model, isCustom);
  }

  const providerNames = [...byProvider.keys()].sort((a, b) => {
    if (a === curProvider && b !== curProvider) return -1;
    if (b === curProvider && a !== curProvider) return 1;
    return a.localeCompare(b);
  });

  return providerNames.map((provider) => {
    const items = [...(byProvider.get(provider)?.values() ?? [])];
    return { provider, models: items };
  });
}

export function findLatestAssistantIndex(list: ChatMessage[]): number {
  for (let i = list.length - 1; i >= 0; i--) {
    if (list[i]?.role === "assistant") return i;
  }
  return -1;
}

export function findLatestUserPromptBefore(list: ChatMessage[], msgIndex: number): string | null {
  for (let i = msgIndex - 1; i >= 0; i--) {
    const item = list[i];
    if (item?.role === "user" && item.content.trim()) return item.content;
  }
  return null;
}

export function buildUserTurnIndexByMsg(list: ChatMessage[]): Map<number, number> {
  const map = new Map<number, number>();
  let turnIdx = 0;
  for (let i = 0; i < list.length; i++) {
    if (list[i]?.role === "user") {
      map.set(i, turnIdx);
      turnIdx += 1;
    }
  }
  return map;
}

export function buildNavTurns(list: ChatMessage[]): TurnNavItem[] {
  const items: TurnNavItem[] = [];
  let turnIdx = 0;
  for (let i = 0; i < list.length; i++) {
    const msg = list[i];
    if (msg?.role !== "user") continue;
    let replyPreview = "";
    for (let j = i + 1; j < list.length; j++) {
      const next = list[j];
      if (next?.role === "user") break;
      if (next?.role === "assistant" && next.content.trim()) {
        replyPreview = firstNonEmptyLine(next.content);
        break;
      }
    }
    const parsedSub = parseA2UiUserSubmission(msg.content);
    items.push({
      turnIndex: turnIdx,
      prompt: parsedSub
        ? parsedSub.title
          ? `${parsedSub.title}: ${parsedSub.summary}`
          : parsedSub.summary
        : firstNonEmptyLine(msg.content) || msg.content.trim(),
      replyPreview,
    });
    turnIdx += 1;
  }
  return items;
}
