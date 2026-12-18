import { createSignal, Show } from "solid-js";
import { disconnectStarlink, webAutoConnectError } from "../starlink/bridge";
import { defaultWebStarlinkServer, isCookieAuthWebHost, privateStarlinkHttp } from "../starlink/env";
import { IconNovaMark } from "./icons";
import "./StarlinkConnectScreen.css";

export function StarlinkConnectScreen() {
  const [server, setServer] = createSignal(defaultWebStarlinkServer());
  const [error, setError] = createSignal(webAutoConnectError() || "");
  // Cookie 登录失败时只允许同源重试或退出，不能回落到在 WS 网址中传递凭据。
  if (isCookieAuthWebHost()) {
    return (
      <div class="sl-connect-page">
        <div class="sl-connect-card">
          <h1>Nova Starlink</h1>
          <p class="sl-connect-error" role="alert">{error() || "正在连接目标机…"}</p>
          <button class="btn primary" onClick={() => window.location.reload()}>重新连接</button>
          <button class="btn secondary" onClick={() => void disconnectStarlink().catch(e => setError(String(e)))}>退出登录</button>
        </div>
      </div>
    );
  }
  // A standalone build may navigate to a relay, but must never collect
  // another machine's credentials or reuse its own JS for that machine.
  const openEntry = () => {
    try {
      const url = new URL(server().trim());
      if (url.username || url.password || url.search || url.hash ||
          (url.protocol !== "https:" && !privateStarlinkHttp(url))) {
        throw new Error();
      }
      url.pathname = url.pathname.replace(/\/+$/, "").replace(/\/starlink$/, "") + "/starlink/";
      window.location.assign(url.href);
    } catch {
      setError("公网 HTTP 请用本机保存的 Starlink.html。此处可打开可信私网 HTTP 或 HTTPS 入口。");
    }
  };

  return (
    <div class="sl-connect-page">
      <div class="sl-connect-card">
        <header class="sl-connect-head">
          <div class="sl-connect-logo">
            <IconNovaMark size={28} />
          </div>
          <div class="sl-connect-titles">
            <h1>Nova Starlink</h1>
            <p>在手机或浏览器上直接操控目标机 Nova（完整会话、文件、Git、终端与设置）</p>
          </div>
        </header>

        <form
          class="sl-connect-form"
          onSubmit={(event) => {
            event.preventDefault();
            openEntry();
          }}
        >
          <label class="sl-connect-field">
            <span class="sl-connect-label">中转站地址</span>
            <input
              type="url"
              class="sl-connect-input"
              value={server()}
              onInput={(e) => setServer(e.currentTarget.value)}
              placeholder="https://relay.example.com"
              autocomplete="url"
              autocapitalize="off"
              spellcheck={false}
            />
            <span class="sl-connect-hint">仅在可信局域网或加密私网使用 HTTP。连接后，在中转站配对页输入配对码。</span>
          </label>
          <Show when={error()}><div class="sl-connect-error" role="alert">{error()}</div></Show>
          <button type="submit" class="btn primary sl-connect-submit" disabled={!server().trim()}>前往配对</button>
        </form>
      </div>
    </div>
  );
}
