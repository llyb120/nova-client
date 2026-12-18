import { createSignal, For, Show } from "solid-js";
import {
  connectStarlink,
  disconnectStarlink,
  webAutoConnectError,
  webInitialServer,
  webInitialToken,
} from "../starlink/bridge";
import {
  defaultWebStarlinkServer,
  isStarlinkWebProxyHost,
  isCookieAuthWebHost,
  readWebStarlinkProfiles,
  removeWebStarlinkProfile,
  type WebStarlinkProfile,
} from "../starlink/env";
import { IconNovaMark, IconTrash } from "./icons";
import "./StarlinkConnectScreen.css";

export function StarlinkConnectScreen(props: { onConnected: () => void }) {
  const [server, setServer] = createSignal(webInitialServer() || defaultWebStarlinkServer());
  const [token, setToken] = createSignal(webInitialToken() || "");
  const [showToken, setShowToken] = createSignal(false);
  const [remember, setRemember] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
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
  const [profiles, setProfiles] = createSignal<WebStarlinkProfile[]>(readWebStarlinkProfiles());

  const doConnect = async (targetServer = server(), targetToken = token(), shouldRemember = remember()) => {
    if (busy()) return;
    const cleanServer = targetServer.trim();
    const cleanToken = targetToken.trim();
    if (!cleanServer) {
      setError("请先填写 Starlink 中转站地址");
      return;
    }
    if (!cleanToken) {
      setError("请先填写目标机的Starlink 配对码");
      return;
    }
    setBusy(true);
    setError("");
    try {
      await connectStarlink(cleanServer, cleanToken, { remember: shouldRemember });
      setProfiles(readWebStarlinkProfiles());
      props.onConnected();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };

  const deleteProfile = (profile: WebStarlinkProfile) => {
    setProfiles(removeWebStarlinkProfile(profile.id, profile.server));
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
            void doConnect();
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
              disabled={busy()}
            />
            <Show when={isStarlinkWebProxyHost()}>
              <span class="sl-connect-hint">
                已通过本地 Web 桥接代理托管，使用代理预先配置的中转站地址。
              </span>
            </Show>
          </label>

          <label class="sl-connect-field">
            <span class="sl-connect-label">目标机Starlink 配对码</span>
            <div class="sl-connect-token-row">
              <input
                type={showToken() ? "text" : "password"}
                class="sl-connect-input"
                value={token()}
                onInput={(e) => setToken(e.currentTarget.value)}
                placeholder="目标机「Starlink → 手机扫码接入」中的配对码"
                autocomplete="off"
                autocapitalize="off"
                spellcheck={false}
                disabled={busy()}
              />
              <button
                type="button"
                class="btn secondary small sl-connect-eye"
                onClick={() => setShowToken(!showToken())}
                disabled={busy()}
              >
                {showToken() ? "隐藏" : "显示"}
              </button>
            </div>
            <span class="sl-connect-hint">
              目标电脑需在「设置 → Starlink」中开启本机服务；也可在桌面端直接扫描 Starlink 手机二维码接入。
            </span>
          </label>

          <label class="sl-connect-remember">
            <input
              type="checkbox"
              checked={remember()}
              onChange={(e) => setRemember(e.currentTarget.checked)}
              disabled={busy()}
            />
            <span>在此设备浏览器记住连接凭据（下次打开自动重连）</span>
          </label>

          <Show when={error()}>
            <div class="sl-connect-error" role="alert">
              {error()}
            </div>
          </Show>

          <button
            type="submit"
            class="btn primary sl-connect-submit"
            disabled={busy() || !token().trim() || !server().trim()}
          >
            {busy() ? "正在验证并连接目标机…" : "连接目标机"}
          </button>
        </form>

        <Show when={profiles().length > 0}>
          <section class="sl-connect-profiles" aria-label="最近连接过的主机">
            <div class="sl-connect-profiles-head">最近连接的主机</div>
            <div class="sl-connect-profile-list">
              <For each={profiles()}>
                {(profile) => (
                  <div class="sl-connect-profile-row">
                    <button
                      type="button"
                      class="sl-connect-profile-btn"
                      disabled={busy()}
                      onClick={() => {
                        setServer(profile.server);
                        setToken(profile.token);
                        void doConnect(profile.server, profile.token, true);
                      }}
                    >
                      <span class="sl-connect-profile-name">{profile.hostName || profile.id}</span>
                      <span class="sl-connect-profile-server">{profile.server}</span>
                    </button>
                    <button
                      type="button"
                      class="icon-btn sl-connect-profile-del"
                      aria-label={`移除 ${profile.hostName || profile.id}`}
                      title="移除此记录"
                      disabled={busy()}
                      onClick={() => deleteProfile(profile)}
                    >
                      <IconTrash size={14} />
                    </button>
                  </div>
                )}
              </For>
            </div>
          </section>
        </Show>
      </div>
    </div>
  );
}
