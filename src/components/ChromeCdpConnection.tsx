import { createSignal, For, onSettled, Show } from "solid-js";
import { api, type ChromeCdpStatus } from "../ipc";
import { updateBrowserStatus } from "../chromeCdp";

export function ChromeCdpConnection(props: { onGuide: () => Promise<void> }) {
  const [source, setSource] = createSignal("chrome");
  const [status, setStatus] = createSignal<ChromeCdpStatus>();
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [name, setName] = createSignal("");
  const [allowPrivate, setAllowPrivate] = createSignal(false);
  let address: HTMLInputElement | undefined;

  async function run(operation: Parameters<typeof api.chromeCdp>[0] | "guide", id?: string) {
    if (busy()) return;
    setBusy(true);
    setError("");
    try {
      if (operation === "guide") return await props.onGuide();
      const args = operation === "cdp_connect"
        ? { source: source(), name: name().trim(), allowPrivate: allowPrivate(),
            endpoint: source() === "manual" ? address?.value.trim() : undefined }
        : operation === "cdp_focus" ? { tab: id } : id ? { id } : {};
      if (operation === "cdp_connect" && address) address.value = "";
      const result = await api.chromeCdp(operation, args);
      setStatus(result);
      updateBrowserStatus(result);
      if (operation === "cdp_connect") {
        setName("");
        setAllowPrivate(false);
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }

  onSettled(() => {
    void run("cdp_status");
    // Read status only. Never retry a connection or prompt on a timer.
    const timer = setInterval(async () => {
      if (busy() || !status()?.connected) return;
      const prev = status();
      const next = await api.chromeCdp("cdp_status").catch(() => null);
      if (next && !busy() && prev === status() && (next.browsers.length !== prev?.browsers.length || next.loginSyncId !== prev?.loginSyncId)) {
        setStatus(next);
        updateBrowserStatus(next);
      }
    }, 3000);
    return () => clearInterval(timer);
  });

  return (
    <section class="settings-group">
      <h3 class="settings-group-title">连接 Chrome · CDP</h3>
      <p class="settings-group-desc">
        未连接时仅使用独立无头浏览器。连接后，Nova 会话可以查看和操作该实例的普通网页，包括已登录的页面。
        剑来可帮你打开 Chrome 144 及以上版本的 <code>chrome://inspect/#remote-debugging</code>。
        请亲自开启远程调试，回到这里连接，仅允许自己发起的请求。用完后请断开并在 Chrome 中关闭调试。
      </p>
      <div class="cdp-actions">
        <button type="button" class="btn secondary" disabled={busy()} onClick={() => void run("guide")}>用剑来打开调试设置</button>
        <button type="button" class="btn secondary" disabled={busy()} onClick={() => void run("cdp_status")}>刷新状态</button>
        <Show when={status()?.connected}>
          <button type="button" class="btn secondary" disabled={busy()} onClick={() => void run("cdp_tabs")}>查看标签</button>
        </Show>
      </div>
      <Show when={status()?.connected}>
        <p class="field-hint">
          开启登录态同步后，自动新建的网页和侧栏新标签会在所选 Chrome 的标签栏中后台打开。
          登录、续期和退出会双向生效。独立无头浏览器和无痕窗口仍保持隔离。停止同步后，已打开的标签保留在 Chrome 中。
        </p>
      </Show>
      <For each={status()?.browsers ?? []}>
        {browser => (
          <div class="cdp-actions">
            <strong>{browser.name}</strong>
            <span class="field-hint">{browser.allowPrivate ? "可新建无痕窗口" : "普通网页"}</span>
            <Show when={browser.id !== status()?.primary} fallback={<span class="field-hint">默认连接</span>}>
              <button type="button" class="btn secondary" disabled={busy()} onClick={() => void run("cdp_select", browser.id)}>设为默认</button>
            </Show>
            <Show when={status()?.loginSyncId === browser.id} fallback={
              <button type="button" class="btn secondary" disabled={busy() || !!status()?.loginSyncId}
                onClick={() => void run("cdp_sync_login", browser.id)}>同步登录态</button>
            }>
              <span>登录态同步中</span>
              <button type="button" class="btn secondary" disabled={busy()}
                onClick={() => void run("cdp_stop_sync", browser.id)}>停止同步</button>
            </Show>
            <button type="button" class="btn secondary" disabled={busy()} onClick={() => void run("cdp_disconnect", browser.id)}>断开 CDP</button>
          </div>
        )}
      </For>
      <For each={status()?.groups ?? []}>
        {group => (
          <div class="cdp-tabs">
            <strong>{group.name}</strong>
            <For each={group.tabs}>
              {tab => (
                <div class="cdp-actions">
                  <span>{tab.incognito ? "无痕 · " : ""}{tab.controlled ? "操作中 · " : ""}{tab.title || tab.tag}</span>
                  <button type="button" class="btn secondary" disabled={busy()} onClick={() => void run("cdp_focus", tab.tag)}>定位</button>
                  <button type="button" class="btn secondary" onClick={() => void navigator.clipboard.writeText(tab.tag).catch(() => setError(tab.tag))}>复制标签 ID</button>
                </div>
              )}
            </For>
          </div>
        )}
      </For>
      <div class="field">
        <select class="field-input" aria-label="调试浏览器" value={source()} disabled={busy()}
          onChange={e => setSource(e.currentTarget.value)}>
          <option value="chrome">Google Chrome</option>
          <option value="chromium">Chromium</option>
          <option value="manual">手动输入本机 CDP 地址</option>
        </select>
        <Show when={source() === "manual"}>
          <input ref={address} class="field-input" type="password" autocomplete="off"
            aria-label="本机 CDP WebSocket 地址" placeholder="ws://127.0.0.1:端口/devtools/browser/标识" disabled={busy()} />
          <span class="field-hint">仅用于你主动开启调试的本机实例。已有端口可能不会再次请求授权，地址仅用于本次连接。</span>
        </Show>
        <input class="field-input" aria-label="连接名称" maxlength={32} placeholder="连接名称（可选）" value={name()}
          onInput={e => setName(e.currentTarget.value)} disabled={busy()} />
        <label class="field-hint">
          <input type="checkbox" checked={allowPrivate()} disabled={busy()} onChange={e => setAllowPrivate(e.currentTarget.checked)} />
          允许 Nova 新建临时无痕窗口，断开后关闭。已有无痕窗口不接入。
        </label>
        <div class="cdp-actions">
          <button type="button" class="btn primary" disabled={busy()} onClick={() => void run("cdp_connect")}>
            {busy() ? "请稍候…" : status()?.connected ? "连接其他实例" : "连接 CDP"}
          </button>
          <span class="field-hint">{status()?.connected ? "已直连" : "仅无头模式"}</span>
        </div>
        <Show when={error()}><div class="onboarding-error" role="alert">{error()}</div></Show>
      </div>
    </section>
  );
}
