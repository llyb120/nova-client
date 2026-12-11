import { createSignal, For, onSettled, Show } from "solid-js";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { showToast } from "../store";
import "./VaultPop.css";

/** 密码本条目（列表不返回凭据内容）。 */
type Item = { id: string; name: string; condition: string; usedAt: number; usedFor: string };
type Draft = { id?: string; condition: string; content: string };
const EMPTY: Draft = { condition: "", content: "" };

/** 通用密码本：每条凭据写明使用条件，本机加密保存并按需只读取用。 */
export default function VaultPop() {
  const [items, setItems] = createSignal<Item[]>([]);
  const [draft, setDraft] = createSignal<Draft | null>(null);
  const refresh = () => invoke<Item[]>("vault_list").then(setItems, (e) => showToast(String(e)));
  onSettled(() => {
    void refresh();
    // 另一窗口 / 另一台机器改过密码本时列表要跟着变（含新增与删除）。
    let disposed = false;
    let off: (() => void) | undefined;
    void listen("vault:changed", () => void refresh()).then((fn) => {
      if (disposed) fn();
      else off = fn;
    }).catch(() => {});
    return () => {
      disposed = true;
      off?.();
    };
  });
  const patch = (p: Partial<Draft>) => setDraft((d) => d && { ...d, ...p });
  const save = async () => {
    const d = draft();
    if (!d) return;
    try {
      // 名称会出现在通知与列表中，只取使用条件，不带凭据内容。
      await invoke("vault_save", { entry: { ...d, name: d.condition.trim().slice(0, 30) } });
      setDraft(null);
      void refresh();
    } catch (e) { showToast(String(e)); }
  };
  const remove = (i: Item) => {
    if (!confirm(`删除凭据「${i.name}」？`)) return;
    invoke("vault_delete", { id: i.id }).then(() => void refresh(), (e) => showToast(String(e)));
  };
  return (
    <section class="settings-group vault-settings">
      <h3 class="settings-group-title">密码本</h3>
      <Show when={draft()} fallback={
        <>
          <p class="settings-group-desc">账号密码、API Key、Token、私钥等都可以存。需要凭据时按使用条件取用，内容在本机加密保存，不暴露明文。</p>
          <Show when={items().length} fallback={<p class="settings-group-desc">还没有凭据。</p>}>
            <ul class="vault-list">
              <For each={items()}>{(i) => (
                <li class="vault-item">
                  <div class="vault-item-head">
                    <strong>{i.name}</strong>
                  </div>
                  <small>使用条件：{i.condition}</small>
                  <Show when={i.usedAt}><small>最近取用：{new Date(i.usedAt).toLocaleString()}{i.usedFor ? ` · ${i.usedFor}` : ""}</small></Show>
                  <div class="vault-item-actions">
                    <button type="button" class="btn secondary small" onClick={() => setDraft({ id: i.id, condition: i.condition, content: "" })}>编辑</button>
                    <button type="button" class="btn danger small" onClick={() => remove(i)}>删除</button>
                  </div>
                </li>
              )}</For>
            </ul>
          </Show>
          <button type="button" class="btn secondary vault-add" onClick={() => setDraft({ ...EMPTY })}>+ 新增凭据</button>
        </>
      }>
        {(d) => (
          <form class="vault-form" onSubmit={(ev) => { ev.preventDefault(); void save(); }}>
            <h3 class="settings-group-title">{d().id ? "编辑凭据" : "新增凭据"}</h3>
            <label class="field">
              <span class="field-label">使用条件</span>
              <textarea rows={2} value={d().condition} class="field-input" maxlength={500} required placeholder="什么情况下可以使用，如：登录 TAPD 时" onInput={(ev) => patch({ condition: ev.currentTarget.value })} />
            </label>
            <label class="field">
              <span class="field-label">凭据内容{d().id ? "（留空不改）" : ""}</span>
              <textarea rows={5} value={d().content} class="field-input" maxlength={16000} required={!d().id} autocomplete="off" spellcheck={false} placeholder="账号密码、API Key、Token、私钥等，支持多行" onInput={(ev) => patch({ content: ev.currentTarget.value })} />
            </label>
            <div class="vault-actions">
              <button type="button" class="btn secondary" onClick={() => setDraft(null)}>取消</button>
              <button type="submit" class="btn primary">保存</button>
            </div>
          </form>
        )}
      </Show>
    </section>
  );
}