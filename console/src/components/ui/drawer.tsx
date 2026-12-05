import { Modal, type OverlayProps } from "./modal";
export function Drawer(props: OverlayProps) {
  return (
    <Modal title={props.title} onClose={props.onClose} drawer>
      {props.children}
    </Modal>
  );
}
