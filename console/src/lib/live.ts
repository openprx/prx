import { bootstrap, cost, setConnection, status } from "./store";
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
