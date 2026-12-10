import { Show } from "solid-js";
import { SignatureWriting } from "./SignatureWriting";
import "./EngravedNumberMark.css";
import { signatureProgress, signatureVisible } from "./signatureOverlay";
import {
  exclusiveIdentityForToken,
  exclusiveNumberForToken,
  type ExclusiveChatIdentity,
} from "../exclusiveIdentity";

export { exclusiveIdentityForToken, exclusiveNumberForToken, type ExclusiveChatIdentity };

export function ExclusiveChatMark(props: { token: string }) {
  const identity = () => exclusiveIdentityForToken(props.token);

  return (
    <Show when={identity()}>
      {(value) => (
          <div
            class={["composer-engraved-watermark", {
              "awaiting-signature": !signatureVisible(),
              signing: signatureProgress() !== null,
            }]}
            aria-hidden="true"
          >
            <span class="composer-engraved-mark engraved-number-mark">
              <span class="engraved-number-mark-serial" style={{ opacity: signatureProgress() === null ? 1 : Math.min(1, signatureProgress()! * 5) }}>
                No. {value().number}
              </span>
              <Show keyed when={value().username.toLowerCase()}>
                {(username) => <SignatureWriting username={username} />}
              </Show>
            </span>
          </div>
      )}
    </Show>
  );
}
