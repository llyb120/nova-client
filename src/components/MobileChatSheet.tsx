import { onSettled } from "solid-js";
import { Portal, type JSX } from "@solidjs/web";
import { useMobileDismiss } from "../starlink/mobileHistory";
import { IconX } from "./icons";

/** Mount only while open. Keep the composer and its draft in the pane. */
export function MobileChatSheet(props: { title: string; onClose: () => void; children: JSX.Element }) {
  let panel!: HTMLElement;
  useMobileDismiss(() => true, props.onClose);
  onSettled(() => {
    const previous = document.activeElement;
    panel.focus({ preventScroll: true });
    return () => {
      if (previous instanceof HTMLButtonElement && previous.isConnected && panel.contains(document.activeElement)) {
        previous.focus({ preventScroll: true });
      }
    };
  });
  return (
    <Portal>
      <div class="mobile-chat-backdrop" onClick={event => {
        if (event.currentTarget === event.target) props.onClose();
      }}>
        <section ref={panel} class="mobile-chat-sheet" role="dialog" aria-modal="true"
          aria-label={props.title} tabindex="-1" onKeyDown={event => {
            if (event.key === "Escape") { event.stopPropagation(); props.onClose(); }
          }}>
          <header>
            <strong>{props.title}</strong>
            <button type="button" class="icon-btn" aria-label={`关闭${props.title}`} onClick={props.onClose}>
              <IconX size={18} />
            </button>
          </header>
          <div class="mobile-chat-sheet-body">{props.children}</div>
        </section>
      </div>
    </Portal>
  );
}
