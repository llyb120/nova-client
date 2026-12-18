import { onSettled, Show } from "solid-js";
import { pendingWebDialog, resolveWebDialog, setWebDialogHostMounted } from "../starlink/webFiles";
import { IconX } from "./icons";

/** Web Starlink 模式下承接 `confirm` / `ask` / `message` 的统一样式弹框。 */
export function WebDialogHost() {
  onSettled(() => {
    setWebDialogHostMounted(true);
    const onKeyDown = (event: KeyboardEvent) => {
      const current = pendingWebDialog();
      if (!current) return;
      if (event.key === "Escape") {
        event.preventDefault();
        resolveWebDialog(current.kind === "message");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      setWebDialogHostMounted(false);
    };
  });

  return (
    <Show when={pendingWebDialog()}>
      {(dialog) => (
        <div
          class="modal-backdrop web-dialog-backdrop"
          onClick={(event) => {
            if (event.target === event.currentTarget) {
              resolveWebDialog(dialog().kind === "message");
            }
          }}
        >
          <div
            class={["modal", "web-dialog-modal", dialog().tone ? `tone-${dialog().tone}` : ""]}
            role={dialog().kind === "confirm" ? "alertdialog" : "dialog"}
            aria-modal="true"
            aria-labelledby="web-dialog-title"
          >
            <div class="modal-head">
              <span id="web-dialog-title">{dialog().title}</span>
              <button
                type="button"
                class="icon-btn"
                aria-label="关闭"
                onClick={() => resolveWebDialog(dialog().kind === "message")}
              >
                <IconX size={16} />
              </button>
            </div>
            <div class="modal-body web-dialog-body">
              <p class="web-dialog-text">{dialog().body}</p>
            </div>
            <div class="modal-foot">
              <Show when={dialog().kind === "confirm"}>
                <button type="button" class="btn secondary" onClick={() => resolveWebDialog(false)}>
                  {dialog().cancelLabel}
                </button>
              </Show>
              <button type="button" class="btn primary" onClick={() => resolveWebDialog(true)}>
                {dialog().okLabel}
              </button>
            </div>
          </div>
        </div>
      )}
    </Show>
  );
}
