import { Modal, type OverlayProps } from "./modal";
export function Drawer(props: OverlayProps & { side?: "start" | "end" }) {
  return (
    <Modal title={props.title} onClose={props.onClose} drawer side={props.side} class={props.class}>
      {props.children}
    </Modal>
  );
}
