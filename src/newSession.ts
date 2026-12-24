import { api } from "./ipc";
import type { SessionDelegateDraft } from "./orchestrator";
import { rememberPromptDisplay } from "./promptDisplay";
import { resolveSimpleModeTarget } from "./simpleMode";
import {
  assertBuiltinPrompt, createRoamingThread, createTerminalThread, createThread,
  createThreadOptimistic, lastUsed, modelChoices, sendPromptTo, state,
} from "./store";
import { isSupportedAgentKind, type PendingNewSessionSeed, type PromptImage, type SessionLink } from "./types";

export type StartOptions = { ephemeral?: boolean; worktree?: boolean; branch?: string; base?: string };
export type SessionProfile = PendingNewSessionSeed & StartOptions & {
  delegate?: SessionDelegateDraft | null;
  menuRevision?: string;
  simple?: boolean;
  /** Optional habit/user-selected Antigravity account override when the preset leaves account blank. */
  agyAccountId?: string;
};
export type SessionInput = {
  text: string;
  images: PromptImage[];
  displayText?: string;
  hiddenContext?: string;
};

export function terminalMenu(id?: string) {
  if (!id || !id.trim()) return;
  const preset = state.settings?.terminalMenuItems?.find(m => m.id === id && m.name.trim());
  if (!preset) throw Error("所选终端菜单已移除，请重新选择");
  return preset;
}

// Keep a reference to the Settings item. Do not copy its command, arguments
// or account credentials into a saved profile.
export async function menuRevision(id?: string) {
  const preset = terminalMenu(id);
  if (!preset) return;
  const bytes = new TextEncoder().encode(JSON.stringify(preset));
  // HTTP Starlink pages may lack SubtleCrypto. Keep the identical preset fingerprint.
  const digest = crypto.subtle ? await crypto.subtle.digest("SHA-256", bytes)
    : (await import("@noble/hashes/sha2.js")).sha256(bytes);
  return Array.from(new Uint8Array(digest), n => n.toString(16).padStart(2, "0")).join("");
}

export async function startNewSession(
  seed: SessionProfile,
  input: SessionInput,
  link?: SessionLink,
  assertActive?: () => void,
  options?: { background?: boolean },
) {
  const { agentKind, mode, reasoningEffort, terminalMenuId, delegate, roam } = seed;
  const simple = !!state.settings?.simpleMode;
  let model = seed.model;
  if (simple) {
    const managed = resolveSimpleModeTarget(state.modelOptions.lyra?.serverSceneModels);
    if (link && (!!terminalMenuId?.trim() || roam || model !== managed.model || agentKind !== managed.agentKind)) {
      throw Error("简易模式的模型配置已变化，请重新选择新建会话。");
    }
    model = managed.model;
  }
  if (link && seed.simple !== undefined && seed.simple !== simple) throw Error("会话模式已变化，请重新确认配置");
  const cwd = simple || (!roam && seed.freshScratch) ? await api.scratchDir() : seed.cwd;
  assertActive?.(); // The Bot may have been stopped while resolving its target scratch directory.
  const quote = seed.quote.trim();
  const prompt = quote ? "<nova_quote>\n" + quote + "\n</nova_quote>\n\n" + input.text.trim() : input.text.trim();
  const effectiveDisplayText = input.displayText?.trim() || (quote ? input.text.trim() : undefined);
  const { images } = input;
  if (terminalMenuId && terminalMenuId.trim()) {
    if (link && seed.menuRevision !== await menuRevision(terminalMenuId)) {
      throw Error("终端预设已变化，请重新确认账号、模型和权限");
    }
    assertActive?.(); // Checking a terminal preset can be asynchronous.
    const basePreset = terminalMenu(terminalMenuId)!;
    const pinnedAgyAccount = basePreset.agyAccountId?.trim() || undefined;
    const preset = basePreset.mode === "antigravity"
      ? {
          ...basePreset,
          agyAccountId: pinnedAgyAccount ?? (seed.agyAccountId?.trim() || undefined),
          ...(!basePreset.model?.trim() && seed.model?.trim() ? { model: seed.model.trim() } : {}),
        }
      : basePreset;
    const terminalText = quote ? prompt : input.text;
    if (effectiveDisplayText) rememberPromptDisplay(terminalText, effectiveDisplayText);
    return createTerminalThread(cwd, preset, { text: terminalText, images, displayText: effectiveDisplayText }, delegate, null, link, !!options?.background && preset.mode !== "command");
  }
  if (!isSupportedAgentKind(agentKind)) throw Error("此后端已移除，请先选择其他后端后再发送");
  const branch = seed.branch?.trim() ?? "", base = seed.base?.trim() ?? "";
  const worktree = !!seed.worktree && !simple;
  if (roam) {
    const peer = state.peers.find(p => p.token === roam.peerToken);
    if (!peer?.online || !peer.folders.some(f => f.path === roam.folder)) throw Error("漫游目标不可用，请检查共享目录");
    const remote = state.peerModels[peer.token];
    if (link && (!remote?.backends.includes(agentKind) || !modelChoices(agentKind, remote.options[agentKind]).some(m => m.value === model))) {
      throw Error("对端模型尚未确认，请打开新建会话刷新");
    }
    const id = await createRoamingThread(peer, roam.folder, agentKind, model, mode, prompt,
      worktree, branch, base, null, link);
    assertActive?.();
    await sendPromptTo(id, prompt, images);
    return id;
  }
  const ephemeral = !!seed.ephemeral;
  if (worktree || link) {
    assertBuiltinPrompt(input.text.trim(), images);
    // A task needs the durable thread ID, never the temporary optimistic pane.
    return createThread(
      cwd,
      agentKind,
      model,
      mode,
      reasoningEffort,
      ephemeral,
      worktree,
      branch,
      base,
      {
        text: prompt,
        images,
        displayText: input.displayText,
        hiddenContext: input.hiddenContext,
      },
      delegate,
      null,
      link,
      !!options?.background,
    );
  }
  if (!simple && !ephemeral) lastUsed.setModel(agentKind, model);
  createThreadOptimistic(cwd, agentKind, model, mode, reasoningEffort, prompt, images, ephemeral, "", delegate);
}
