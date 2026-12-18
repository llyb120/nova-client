/** Browser environment and relay entry. Older builds saved credentials under this prefix. */
export const WEB_STORAGE_PREFIX = "__sl_web:";
const SESSION_KEY = `${WEB_STORAGE_PREFIX}session`;
const PROFILES_KEY = `${WEB_STORAGE_PREFIX}profiles`;

/** 是否运行在真实 Tauri WebView 中；纯浏览器 / 手机 PWA 返回 false。 */
export function isTauriRuntime(): boolean {
  if (typeof window === "undefined") return false;
  const internals = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: unknown } }).__TAURI_INTERNALS__;
  return typeof internals?.invoke === "function";
}

/** 是否处于纯浏览器 Web Starlink 模式。 */
export function isWebStarlinkMode(): boolean {
  return !isTauriRuntime();
}

/** 检测是否由纯中转站托管且已通过同源 HttpOnly Cookie 完成鉴权（WS 连接无需在 URL 暴露 token）。 */
export function isCookieAuthWebHost(): boolean {
  if (typeof window === "undefined") return false;
  if ((window as unknown as { __NOVA_STARLINK_COOKIE_AUTH__?: boolean }).__NOVA_STARLINK_COOKIE_AUTH__ === true) {
    return true;
  }
  const meta = typeof document !== "undefined"
    ? document.querySelector('meta[name="nova-starlink-auth"]')?.getAttribute("content")
    : null;
  return meta?.trim().toLowerCase() === "cookie";
}

declare const __NOVA_APP_VERSION__: string | undefined;

// 仅 Cookie 配对页由 Host 分发。同一目标升级后 WebSocket 可重连，已执行的 JS 仍是旧版。
export const starlinkPageVersion = typeof __NOVA_APP_VERSION__ === "string" ? __NOVA_APP_VERSION__ : "";

export function starlinkVersionMismatch(hostVersion: string): boolean {
  const release = /^\d+\.\d+\.\d+$/;
  return isWebStarlinkMode() && isCookieAuthWebHost()
    && release.test(starlinkPageVersion) && release.test(hostVersion) && starlinkPageVersion !== hostVersion;
}

// 保留当前页的编辑器和草稿。新页使用同源 Cookie，不复制配对参数或片段。
export function openFreshStarlinkPage() {
  window.open(window.location.origin + window.location.pathname, "_blank", "noopener,noreferrer");
}

/**
 * 根据浏览器当前页面位置推导同源中转站根地址：
 *   - `https://host/starlink/` → `https://host`
 *   - `https://host/nova/starlink/` → `https://host/nova`（兼容子路径反代，保证 WS 连向 `/nova/v2/starlink/client`）
 *   - 独立托管路径 `/` → `https://host`
 */
export function deriveWebStarlinkBaseUrl(origin: string, pathname: string): string {
  const cleanOrigin = origin.trim().replace(/\/+$/, "");
  if (!cleanOrigin) return "";
  const normalizedPath = pathname || "/";
  const match = normalizedPath.match(/^(.*)\/starlink(?:\/.*)?$/i);
  if (match) {
    const prefix = (match[1] || "").replace(/\/+$/, "");
    return prefix ? `${cleanOrigin}${prefix}` : cleanOrigin;
  }
  return cleanOrigin;
}

/** 默认中转站地址：在浏览器托管时优先回退当前站点（保留反向代理子路径前缀）。 */
export function defaultWebStarlinkServer(): string {
  if (typeof window === "undefined") return "";
  const injected = (window as unknown as { __NOVA_STARLINK_DEFAULT_SERVER__?: string }).__NOVA_STARLINK_DEFAULT_SERVER__;
  if (typeof injected === "string" && injected.trim()) return injected.trim().replace(/\/+$/, "");
  const meta = typeof document !== "undefined"
    ? document.querySelector('meta[name="nova-starlink-server"]')?.getAttribute("content")
    : null;
  if (meta?.trim()) return meta.trim().replace(/\/+$/, "");
  if (window.location.protocol === "http:" || window.location.protocol === "https:") {
    return deriveWebStarlinkBaseUrl(window.location.origin, window.location.pathname);
  }
  return "";
}

/** Host pages never solicit a second machine's code. Switch via the neutral relay. */
export function pairingEntry(href: string): string | null {
  const entry = new URL("./", href);
  if (!/^sl-[a-f0-9]{32}\./.test(entry.hostname)) return null;
  entry.hostname = entry.hostname.slice(entry.hostname.indexOf(".") + 1);
  return entry.href;
}

/** Erase credentials left by older standalone Web builds. */
export function clearWebStarlinkSession(): void {
  if (typeof window === "undefined") return;
  try { window.sessionStorage.removeItem(SESSION_KEY); } catch { /* storage unavailable */ }
  try {
    window.localStorage.removeItem(SESSION_KEY);
    window.localStorage.removeItem(PROFILES_KEY);
  } catch { /* storage unavailable */ }
}

/** 扫码直连读取完 token 后立即从地址栏剥离，避免留存在浏览器历史或截图中。 */
export function scrubLaunchTokenFromUrl(): void {
  if (typeof window === "undefined" || typeof window.history?.replaceState !== "function") return;
  try {
    const url = new URL(window.location.href);
    let changed = false;
    if (url.searchParams.has("token")) {
      url.searchParams.delete("token");
      changed = true;
    }
    if (url.hash && /(?:^|[#?&])token=/.test(url.hash)) {
      url.hash = "";
      changed = true;
    }
    if (changed) {
      window.history.replaceState(window.history.state, "", url.pathname + url.search + url.hash);
    }
  } catch {
    // 忽略特殊 origin 下 replaceState 限制。
  }
}
