import { createSignal } from "solid-js";
import { isWebStarlinkMode } from "./starlink/env";

// Keep desktop timing. In Web mode give the composer a paint before starting animations.
export const [effectsReady, startEffects] = createSignal(!isWebStarlinkMode());
