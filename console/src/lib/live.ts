import {
  agents,
  bootstrap,
  cost,
  models,
  prompts,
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
      models.refresh(controller.signal),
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
  void refresh();
  const timer = setInterval(refresh, 30000);
  return () => {
    controller.abort();
    clearInterval(timer);
    clearTimeout(retry);
    socket?.close();
  };
}
