import { invoke } from "@tauri-apps/api/core";
import { createEffect, createSignal, For, Show } from "solid-js";
import { pendingDirPick, resolveRemoteDirectoryPicker } from "../starlink/bridge";
import { IconX } from "./icons";

interface RemoteDirListing {
  path: string;
  parent: string | null;
  entries: { name: string; path: string }[];
  shortcuts: { label: string; path: string }[];
  home: string;
}

/** 目标机目录选择：Starlink 下的 openDialog({ directory: true }) 落到这里。 */
export function RemoteDirPickerModal() {
  const [listing, setListing] = createSignal<RemoteDirListing | null>(null);
  const [draft, setDraft] = createSignal("");
  const [error, setError] = createSignal("");
  const [loading, setLoading] = createSignal(false);
  const [selected, setSelected] = createSignal<string | null>(null);

  const load = async (path?: string) => {
    setLoading(true);
    setError("");
    try {
      const next = await invoke<RemoteDirListing>("starlink_browse_dir", { path: path ?? null });
      setListing(next);
      setDraft(next.path);
      setSelected(next.path);
      return true;
    } catch (failure) {
      setError(String(failure));
      return false;
    } finally {
      setLoading(false);
    }
  };

  // 弹层常驻在 App 上，请求是后来才出现的：必须在请求出现时才去拉目录。
  // defaultPath 来自 openDialog，可能是目标机上已不存在的旧目录：失败就回退主目录。
  createEffect(() => pendingDirPick(), (request) => {
    if (!request) return;
    void (async () => {
      if (request.defaultPath && (await load(request.defaultPath))) return;
      await load();
    })();
  });

  /** 单击子目录只更新 selected（输入框仍是父目录），所以 selected 优先。 */
  const confirm = () => {
    const request = pendingDirPick();
    const pick = selected() || draft().trim() || listing()?.path;
    if (!pick) return;
    resolveRemoteDirectoryPicker(request?.multiple ? [pick] : pick);
  };

  return (
    <Show when={pendingDirPick()}>
      {(request) => (
        <div class="modal-backdrop" onClick={(event) => event.target === event.currentTarget && resolveRemoteDirectoryPicker(null)}>
          <div class="modal remote-dir-modal">
            <div class="modal-head">
              <span>{request().title}</span>
              <button class="icon-btn" aria-label="关闭" onClick={() => resolveRemoteDirectoryPicker(null)}>
                <IconX size={16} />
              </button>
            </div>
            <div class="modal-body">
              <div class="remote-dir-bar">
                <button
                  type="button"
                  class="btn secondary small"
                  disabled={!listing()?.parent || loading()}
                  onClick={() => void load(listing()?.parent ?? undefined)}
                >
                  上级
                </button>
                <input
                  class="field-input"
                  value={draft()}
                  spellcheck={false}
                  onInput={(event) => {
                    const text = event.currentTarget.value;
                    setDraft(text);
                    // 输入框即选择：回车之前直接点「选择此目录」也用这个路径。
                    setSelected(text.trim() || null);
                  }}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") void load(draft().trim() || undefined);
                  }}
                  placeholder="目标机目录路径，回车跳转"
                />
                <button type="button" class="btn secondary small" disabled={loading()} onClick={() => void load(draft().trim() || undefined)}>
                  跳转
                </button>
              </div>

              <Show when={listing()?.shortcuts.length}>
                <div class="remote-dir-shortcuts">
                  <For each={listing()!.shortcuts.slice(0, 14)}>
                    {(item) => (
                      <button
                        type="button"
                        class="remote-dir-chip"
                        title={item.path}
                        disabled={loading()}
                        onClick={() => void load(item.path)}
                      >
                        {item.label}
                      </button>
                    )}
                  </For>
                </div>
              </Show>

              <Show when={error()}>
                <p class="remote-dir-error">{error()}</p>
              </Show>

              <div class="remote-dir-list" role="listbox" aria-label="目标机子目录">
                <Show when={!loading()} fallback={<div class="sel-empty">读取中…</div>}>
                  <Show when={listing()?.entries.length} fallback={<div class="sel-empty">该目录下没有子目录</div>}>
                    <For each={listing()!.entries}>
                      {(entry) => (
                        <div
                          role="option"
                          aria-selected={selected() === entry.path ? "true" : "false"}
                          class={{ "remote-dir-row": true, active: selected() === entry.path }}
                          title={entry.path}
                          tabindex={0}
                          onClick={() => setSelected(entry.path)}
                          onDblClick={() => void load(entry.path)}
                          onKeyDown={(event) => {
                            if (event.key === "Enter") void load(entry.path);
                          }}
                        >
                          <span class="remote-dir-name">{entry.name}</span>
                          <button
                            type="button"
                            class="remote-dir-enter"
                            disabled={loading()}
                            onClick={(event) => {
                              event.stopPropagation();
                              void load(entry.path);
                            }}
                          >
                            进入
                          </button>
                        </div>
                      )}
                    </For>
                  </Show>
                </Show>
              </div>
            </div>
            <div class="modal-foot">
              <button class="btn secondary" onClick={() => resolveRemoteDirectoryPicker(null)}>
                取消
              </button>
              <button class="btn primary" disabled={!selected() || loading()} onClick={confirm}>
                选择此目录
              </button>
            </div>
          </div>
        </div>
      )}
    </Show>
  );
}
