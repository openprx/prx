import { Dialog } from "@kobalte/core/dialog";
import type { JSX } from "@solidjs/web";
import { t } from "../../i18n";
export type OverlayProps = { title: string; onClose: () => void; children?: JSX.Element };
export function Modal(props: OverlayProps & { drawer?: boolean }) {
  return (
    <Dialog
      open={true}
      onOpenChange={(open) => {
        if (!open) props.onClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="prx-scrim" />
        <Dialog.Content class={props.drawer ? "prx-drawer" : "prx-modal"}>
          <header class="flex items-center justify-between gap-3">
            <Dialog.Title class="text-size-section font-semibold">{props.title}</Dialog.Title>
            <Dialog.CloseButton class="prx-button prx-button-ghost" aria-label={t("common.close")}>
              ×
            </Dialog.CloseButton>
          </header>
          {props.children}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog>
  );
}
