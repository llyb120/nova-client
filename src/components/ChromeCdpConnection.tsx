import { createSignal, onSettled, Show } from "solid-js";
import { api } from "../ipc";

export function ChromeCdpConnection() {
  const [source, setSource] = createSignal("chrome");
  const [connected, setConnected] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  let address: HTMLInputElement | undefined;

  async function run(operation: "cdp_status" | "cdp_connect" | "cdp_disconnect") {
    if (busy()) return;
    setBusy(true);
    setError("");
    try {
      const endpoint = operation === "cdp_connect" && source() === "manual" ? address?.value.trim() : undefined;
      if (operation === "cdp_connect" && address) address.value = "";
      const args = operation === "cdp_connect" ? { source: source(), endpoint } : {};
      setConnected((await api.chromeCdp(operation, args)).connected);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }
  onSettled(() => { void run("cdp_status"); });

  return (
    <section class="settings-group">
      <h3 class="settings-group-title">直接连接 Chrome · 无需扩展</h3>
      <p class="settings-group-desc">
        在 Chrome 144 或更高版本打开 <code>chrome://inspect/#remote-debugging</code>，开启远程调试。
        点击连接后，请在浏览器中确认。连接期间，本机 Nova 的会话可查看并操作默认配置中的普通网页，包括已登录的页面。
        只允许自己发起的连接，用完请断开并关闭远程调试。
      </p>
      <div class="field">
        <Show when={!connected()}>
          <select class="field-input" aria-label="调试浏览器" value={source()} disabled={busy()}
            onChange={e => setSource(e.currentTarget.value)}>
            <option value="chrome">Google Chrome</option>
            <option value="chromium">Chromium</option>
            <option value="manual">手动输入本机 CDP 地址</option>
          </select>
          <Show when={source() === "manual"}>
            <input ref={address} class="field-input" type="password" autocomplete="off"
              aria-label="本机 CDP WebSocket 地址" placeholder="ws://127.0.0.1:端口/devtools/browser/标识" disabled={busy()} />
            <span class="field-hint">仅用于你主动开启调试的本机实例。已有调试端口可能不会再弹出授权提示，地址仅用于本次连接。</span>
          </Show>
        </Show>
        <div style={{ display: "flex", gap: "8px", "align-items": "center" }}>
          <button type="button" class="btn primary" disabled={busy()}
            onClick={() => void run(connected() ? "cdp_disconnect" : "cdp_connect")}>
            {busy() ? "请稍候…" : connected() ? "断开 CDP" : "连接 CDP"}
          </button>
          <button type="button" class="btn secondary" disabled={busy()} onClick={() => void run("cdp_status")}>刷新状态</button>
          <span class="field-hint" role="status">{connected() ? "已直连，断开后需手动重连" : "未直连"}</span>
        </div>
        <Show when={error()}><span class="field-hint" role="alert">{error()}</span></Show>
      </div>
    </section>
  );
}
