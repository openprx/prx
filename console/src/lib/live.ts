import type { BrowserSessionSummary } from "./api";
import { awareness, onAwarenessHttpSuccess, type ServerAwarenessFrame } from "./awareness";
import {
  agents,
  bootstrap,
  cost,
  defaults,
  models,
  prompts,
  providers,
  sessions,
  setConnection,
  skills,
  status,
} from "./store";
export type SyncFrame = {
  type?: string;
  seq?: number;
  kind?: string;
  run_id?: string;
  session_id?: string;
  text?: string;
  [key: string]: unknown;
};
const subscribers = new Set<(frame: SyncFrame) => void>();
export function subscribeSync(fn: (frame: SyncFrame) => void) {
  subscribers.add(fn);
  return () => {
    subscribers.delete(fn);
  };
}
export function startLive() {
  const controller = new AbortController();
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout>;
  let running = false;
  const refresh = async () => {
    if (running || controller.signal.aborted) return;
    running = true;
    await Promise.all([
      status.refresh(controller.signal),
      bootstrap.refresh(controller.signal),
      cost.refresh(controller.signal),
      sessions.refresh(controller.signal),
      agents.refresh(controller.signal),
      skills.refresh(controller.signal),
      prompts.refresh(controller.signal),
      providers.refresh(controller.signal),
      models.refresh(controller.signal),
      defaults.refresh(controller.signal),
      awareness.refresh(controller.signal),
    ]);
    running = false;
  };
  const connect = () => {
    if (controller.signal.aborted) return;
    setConnection("reconnecting");
    socket = new WebSocket(
      `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/sync/ws`,
    );
    const ws = socket;
    ws.onopen = () => ws.send(JSON.stringify({ type: "hello", proto: 1, cursor: null }));
    ws.onmessage = (event) => {
      try {
        const frame = JSON.parse(event.data);
        if (frame.type === "welcome") setConnection("connected");
        if (frame.type === "ping") ws.send(JSON.stringify({ type: "pong" }));
        for (const subscriber of subscribers) {
          try {
            subscriber(frame);
          } catch (error) {
            console.error("Sync listener failed", error);
          }
        }
        if (typeof frame.seq === "number") ws.send(JSON.stringify({ type: "ack", seq: frame.seq }));
      } catch {
        ws.close();
      }
    };
    ws.onclose = () => {
      if (controller.signal.aborted) return;
      setConnection("degraded");
      retry = setTimeout(connect, 5000);
    };
  };
  connect();
  const stopAwareness = connectAwarenessLive(controller.signal);
  void refresh();
  const timer = setInterval(refresh, 30000);
  return () => {
    controller.abort();
    clearInterval(timer);
    clearTimeout(retry);
    socket?.close();
    stopAwareness();
  };
}

export function connectAwarenessLive(signal: AbortSignal): () => void {
  let stopped = false;
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let resumeCursor: string | null = null;
  let attempt = 0;
  let preOpenFailures = 0;
  let pausedUntilHttp = false;

  const connect = () => {
    if (stopped || signal.aborted || pausedUntilHttp) return;
    awareness.setWsStatus(attempt === 0 ? "connecting" : "reconnecting");
    const basePath = "/api/awareness/ws";
    const wsPath = resumeCursor
      ? `${basePath}?cursor=${encodeURIComponent(resumeCursor)}`
      : basePath;
    const ws = new WebSocket(
      `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}${wsPath}`,
    );
    socket = ws;
    let receivedFrame = false;

    ws.onopen = () => {
      if (stopped || signal.aborted) {
        ws.close();
        return;
      }
      awareness.setWsStatus("connected");
    };

    ws.onmessage = (event) => {
      if (stopped || signal.aborted || typeof event.data !== "string") return;
      try {
        const frame = JSON.parse(event.data) as ServerAwarenessFrame;
        if (!frame || typeof frame !== "object" || typeof frame.type !== "string") return;
        receivedFrame = true;
        attempt = 0;
        preOpenFailures = 0;
        awareness.setWsStatus("connected");
        const outcome = awareness.applyServerFrame(frame);
        if (outcome.cursor) {
          resumeCursor = outcome.cursor;
        }
        if (frame.type === "heartbeat" && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: "pong" }));
        } else if (outcome.resyncRequested && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: "resync" }));
        }
      } catch {
        // Ignore malformed server frame.
      }
    };

    ws.onclose = () => {
      if (socket === ws) socket = undefined;
      if (stopped || signal.aborted) return;
      awareness.setWsStatus("degraded");
      if (!receivedFrame) {
        resumeCursor = null;
        preOpenFailures += 1;
        if (preOpenFailures >= 3) {
          pausedUntilHttp = true;
          return;
        }
      }
      const delayMs = Math.min(30000, 2000 * 2 ** Math.min(attempt, 4));
      attempt += 1;
      retry = setTimeout(connect, delayMs);
    };
  };

  const unsubHttp = onAwarenessHttpSuccess(() => {
    if (stopped || signal.aborted) return;
    if (pausedUntilHttp && !socket) {
      pausedUntilHttp = false;
      preOpenFailures = 0;
      attempt = 0;
      connect();
    }
  });

  connect();

  return () => {
    stopped = true;
    unsubHttp();
    clearTimeout(retry);
    const current = socket;
    socket = undefined;
    current?.close();
  };
}

export function subscribeLogs(
  onLine: (line: string) => void,
  onStatus: (status: "connecting" | "connected" | "disconnected") => void,
): () => void {
  let stopped = false;
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  const connect = () => {
    if (stopped) return;
    onStatus("connecting");
    const ws = new WebSocket(
      `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/logs/stream`,
    );
    socket = ws;
    ws.onopen = () => {
      if (!stopped) onStatus("connected");
    };
    ws.onmessage = (event) => {
      if (!stopped && typeof event.data === "string") onLine(event.data);
    };
    ws.onclose = () => {
      if (stopped) return;
      onStatus("disconnected");
      retry = setTimeout(connect, 5000);
    };
  };
  connect();
  return () => {
    stopped = true;
    clearTimeout(retry);
    socket?.close();
  };
}

export type BrowserServerMessage =
  | { type: "state"; session: BrowserSessionSummary }
  | {
      type: "frame";
      data: string;
      width: number;
      height: number;
      url?: string;
      title?: string;
    }
  | { type: "notice"; message: string }
  | { type: "error"; message: string };

export type BrowserClientCommand =
  | {
      type: "mouse";
      event: "down" | "up" | "move" | "wheel";
      x: number;
      y: number;
      button?: "left" | "middle" | "right";
      click_count?: number;
      delta_x?: number;
      delta_y?: number;
    }
  | {
      type: "key";
      event: "down" | "up" | "char";
      key: string;
      code?: string;
      text?: string;
      modifiers?: number;
    }
  | { type: "navigate"; url: string }
  | { type: "reload" }
  | { type: "back" }
  | { type: "forward" }
  | { type: "takeover" }
  | { type: "release" };

export type BrowserLiveStatus = "connecting" | "connected" | "reconnecting" | "closed";

export type BrowserLiveCallbacks = {
  onState?: (session: BrowserSessionSummary) => void;
  onFrame?: (frame: {
    data: string;
    width: number;
    height: number;
    url?: string;
    title?: string;
  }) => void;
  onNotice?: (message: string) => void;
  onError?: (message: string) => void;
  onStatus?: (status: BrowserLiveStatus) => void;
};

export type BrowserLiveHandle = {
  send: (cmd: BrowserClientCommand) => boolean;
  close: () => void;
};

export function connectBrowserLive(
  sessionId: string,
  callbacks: BrowserLiveCallbacks,
): BrowserLiveHandle {
  let stopped = false;
  let terminal = false;
  let attempt = 0;
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;

  const connect = () => {
    if (stopped || terminal) return;
    callbacks.onStatus?.(attempt === 0 ? "connecting" : "reconnecting");
    const ws = new WebSocket(
      `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/browser/sessions/${encodeURIComponent(sessionId)}/ws`,
    );
    socket = ws;

    ws.onopen = () => {
      if (stopped) {
        ws.close();
        return;
      }
      attempt = 0;
      callbacks.onStatus?.("connected");
    };

    ws.onmessage = (event) => {
      if (stopped || typeof event.data !== "string") return;
      try {
        const parsed = JSON.parse(event.data) as BrowserServerMessage;
        if (!parsed || typeof parsed !== "object" || typeof parsed.type !== "string") return;
        switch (parsed.type) {
          case "state":
            if (parsed.session) {
              if (parsed.session.state === "closed") {
                terminal = true;
              }
              callbacks.onState?.(parsed.session);
            }
            break;
          case "frame":
            if (typeof parsed.data === "string") {
              callbacks.onFrame?.({
                data: parsed.data,
                width: typeof parsed.width === "number" ? parsed.width : 0,
                height: typeof parsed.height === "number" ? parsed.height : 0,
                url: parsed.url,
                title: parsed.title,
              });
            }
            break;
          case "notice":
            if (typeof parsed.message === "string") {
              callbacks.onNotice?.(parsed.message);
            }
            break;
          case "error":
            if (typeof parsed.message === "string") {
              callbacks.onError?.(parsed.message);
            }
            break;
        }
      } catch {
        // Ignore malformed server frame.
      }
    };

    ws.onclose = () => {
      if (socket === ws) socket = undefined;
      if (stopped || terminal) {
        callbacks.onStatus?.("closed");
        return;
      }
      callbacks.onStatus?.("reconnecting");
      const delayMs = Math.min(10000, 1000 * 2 ** Math.min(attempt, 4));
      attempt += 1;
      retry = setTimeout(connect, delayMs);
    };
  };

  connect();

  return {
    send(cmd: BrowserClientCommand) {
      if (stopped || !socket || socket.readyState !== WebSocket.OPEN) {
        return false;
      }
      socket.send(JSON.stringify(cmd));
      return true;
    },
    close() {
      if (stopped) return;
      stopped = true;
      clearTimeout(retry);
      const current = socket;
      socket = undefined;
      current?.close();
      callbacks.onStatus?.("closed");
    },
  };
}
