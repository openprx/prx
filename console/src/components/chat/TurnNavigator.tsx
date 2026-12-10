import { createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import { cx } from "../../lib/cx";

export type TurnNavItem = {
  turnIndex: number;
  prompt: string;
  replyPreview: string;
};

export function TurnNavigator(props: {
  turns: TurnNavItem[];
  activeIndex: number;
  onSelect: (turnIndex: number) => void;
}) {
  const [hovered, setHovered] = createSignal<TurnNavItem | null>(null);

  return (
    <Show when={props.turns.length >= 2}>
      <nav
        aria-label={t("chat.turnNav")}
        class="pointer-events-none absolute inset-y-4 end-3 z-10 hidden items-center xl:flex"
      >
        <div
          class="pointer-events-auto relative flex flex-col items-end gap-1.5 rounded-full py-2 px-1"
          onPointerLeave={() => setHovered(null)}
        >
          <Show when={hovered()}>
            {(item) => (
              <div class="pointer-events-none absolute top-1/2 end-7 w-64 -translate-y-1/2 rounded-xl border border-line bg-card/98 p-3 text-start shadow-[var(--prx-shadow-lg)] backdrop-blur-xs">
                <div class="mb-1 flex items-center justify-between gap-2 text-[0.68rem] font-medium uppercase tracking-wide text-accent">
                  <span>{t("chat.turnNumber", { index: item().turnIndex + 1 })}</span>
                </div>
                <p class="line-clamp-2 text-[0.78rem] font-medium leading-snug text-primary">
                  <bdi>{item().prompt}</bdi>
                </p>
                <Show when={item().replyPreview}>
                  <p class="mt-1 line-clamp-1 text-[0.72rem] text-secondary/85">
                    <bdi>{item().replyPreview}</bdi>
                  </p>
                </Show>
              </div>
            )}
          </Show>

          <For each={props.turns}>
            {(item) => {
              const isActive = () => item.turnIndex === props.activeIndex;
              const isHovered = () => hovered()?.turnIndex === item.turnIndex;
              return (
                <button
                  type="button"
                  aria-label={t("chat.turnNumber", { index: item.turnIndex + 1 })}
                  aria-current={isActive() ? "true" : undefined}
                  onPointerEnter={() => setHovered(item)}
                  onFocus={() => setHovered(item)}
                  onBlur={() => {
                    if (hovered()?.turnIndex === item.turnIndex) setHovered(null);
                  }}
                  onClick={() => props.onSelect(item.turnIndex)}
                  class="group flex h-2.5 w-6 items-center justify-end"
                >
                  <span
                    class={cx(
                      "block rounded-full transition-all duration-150",
                      isActive()
                        ? "h-[2.5px] w-4.5 bg-accent"
                        : isHovered()
                          ? "h-[2px] w-4 bg-primary/75"
                          : "h-[2px] w-2.5 bg-secondary/35 group-hover:w-4 group-hover:bg-primary/70",
                    )}
                  />
                </button>
              );
            }}
          </For>
        </div>
      </nav>
    </Show>
  );
}
