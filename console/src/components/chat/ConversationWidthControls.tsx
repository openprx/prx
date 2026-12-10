import { createSignal, onCleanup, Show } from "solid-js";
import { t } from "../../i18n";
import { clamp } from "../../lib/workspace";

export const CHAT_WIDTH_MIN = 640;
export const CHAT_WIDTH_MAX = 1160;
export const CHAT_WIDTH_DEFAULT = 780;

export function readStoredChatWidth(): number {
  try {
    const raw = localStorage.getItem("prx.chat.width");
    if (raw) {
      const parsed = Number.parseInt(raw, 10);
      if (Number.isFinite(parsed)) {
        return clamp(parsed, CHAT_WIDTH_MIN, CHAT_WIDTH_MAX);
      }
    }
  } catch {
    // Ignore restricted storage errors.
  }
  return CHAT_WIDTH_DEFAULT;
}

export function persistChatWidth(width: number): void {
  try {
    localStorage.setItem("prx.chat.width", String(clamp(width, CHAT_WIDTH_MIN, CHAT_WIDTH_MAX)));
  } catch {
    // Ignore storage quota/permission errors.
  }
}

function WidthRail(props: {
  side: "start" | "end";
  width: number;
  onChange: (next: number) => void;
  onDraggingChange: (dragging: boolean) => void;
}) {
  const [dragging, setDragging] = createSignal(false);
  let activePointerId: number | null = null;
  let originX = 0;
  let originWidth = props.width;
  let latestX = 0;
  let raf: number | null = null;

  const isRtlDir = () => document.documentElement.dir === "rtl";

  const computeWidth = (clientX: number) => {
    const rawDx = clientX - originX;
    const logicalDx = isRtlDir() ? -rawDx : rawDx;
    const sign = props.side === "end" ? 1 : -1;
    return clamp(originWidth + sign * logicalDx * 2, CHAT_WIDTH_MIN, CHAT_WIDTH_MAX);
  };

  const finish = (el?: HTMLDivElement) => {
    if (activePointerId === null) return;
    const pid = activePointerId;
    activePointerId = null;
    if (raf !== null) {
      cancelAnimationFrame(raf);
      raf = null;
    }
    if (el?.hasPointerCapture(pid)) {
      el.releasePointerCapture(pid);
    }
    setDragging(false);
    props.onDraggingChange(false);
  };

  onCleanup(() => {
    if (raf !== null) cancelAnimationFrame(raf);
  });

  const edgeStyle = () =>
    props.side === "start"
      ? { "inset-inline-start": `max(4px, calc(50% - var(--prx-chat-width, 780px) / 2 - 6px))` }
      : { "inset-inline-end": `max(4px, calc(50% - var(--prx-chat-width, 780px) / 2 - 6px))` };

  return (
    <div
      aria-hidden="true"
      title={t("chat.resizeWidth")}
      class="prx-chat-width-rail hidden lg:block"
      data-dragging={dragging() ? "true" : undefined}
      style={edgeStyle()}
      onDblClick={() => {
        props.onChange(CHAT_WIDTH_DEFAULT);
        persistChatWidth(CHAT_WIDTH_DEFAULT);
      }}
      onPointerDown={(e) => {
        if (e.button !== 0 || activePointerId !== null) return;
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        activePointerId = e.pointerId;
        originX = e.clientX;
        latestX = e.clientX;
        originWidth = props.width;
        setDragging(true);
        props.onDraggingChange(true);
      }}
      onPointerMove={(e) => {
        if (activePointerId !== e.pointerId) return;
        latestX = e.clientX;
        if (raf === null) {
          raf = requestAnimationFrame(() => {
            raf = null;
            props.onChange(computeWidth(latestX));
          });
        }
      }}
      onPointerUp={(e) => {
        if (activePointerId !== e.pointerId) return;
        const finalWidth = computeWidth(e.clientX);
        props.onChange(finalWidth);
        persistChatWidth(finalWidth);
        finish(e.currentTarget);
      }}
      onPointerCancel={(e) => {
        if (activePointerId === e.pointerId) finish(e.currentTarget);
      }}
    />
  );
}

export function ConversationWidthControls(props: {
  width: number;
  onChange: (next: number) => void;
}) {
  const [dragging, setDragging] = createSignal(false);

  return (
    <>
      <WidthRail
        side="start"
        width={props.width}
        onChange={props.onChange}
        onDraggingChange={setDragging}
      />
      <WidthRail
        side="end"
        width={props.width}
        onChange={props.onChange}
        onDraggingChange={setDragging}
      />
      <Show when={dragging()}>
        <div class="pointer-events-none fixed top-14 inset-x-0 z-30 flex justify-center">
          <span class="prx-tabular rounded-full border border-line bg-card/95 px-2.5 py-1 font-mono text-[0.72rem] font-medium text-primary shadow-[var(--prx-shadow-md)] backdrop-blur-xs">
            {props.width}px
          </span>
        </div>
      </Show>
    </>
  );
}
