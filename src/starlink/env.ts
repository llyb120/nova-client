/**
 * Starlink 运行环境判定与 Web 端连接凭据/启动参数管理。
 *
 * 注意：Web 控制面数据统一使用 `__sl_web:` 前缀，绕过 `isolateLocalStorage` 的目标机前缀隔离。
 */

export const WEB_STORAGE_PREFIX = "__sl_web:";
const SESSION_KEY = `${WEB_STORAGE_PREFIX}session`;
const PROFILES_KEY = `${WEB_STORAGE_PREFIX}profiles`;

export interface WebStarlinkSession {
  server: string;
  token: string;
  remember: boolean;
  hostName?: string;
}

export interface WebStarlinkProfile {
  id: string;
  server: string;
  token: string;
  hostName: string;
  lastUsedAt: number;
}

export interface WebStarlinkLaunchParams {
  server: string;
  token: string;
  hasToken: boolean;
}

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

/** 检测是否由内置 Web Starlink 桥接服务器托管（同源 `/v2/starlink/client` 支持代理上游中转站）。 */
export function isStarlinkWebProxyHost(): boolean {
  if (typeof window === "undefined") return false;
  if ((window as unknown as { __NOVA_STARLINK_PROXY__?: boolean }).__NOVA_STARLINK_PROXY__ === true) {
    return true;
  }
  const meta = typeof document !== "undefined"
    ? document.querySelector('meta[name="nova-starlink-proxy"]')?.getAttribute("content")
    : null;
  return meta === "1" || meta === "true";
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

/** 解析 URL query / hash 里的 `?token=...&server=...`（兼容二维码扫码直连）。 */
export function parseWebStarlinkLaunchParams(
  search = typeof window !== "undefined" ? window.location.search : "",
  hash = typeof window !== "undefined" ? window.location.hash : "",
): WebStarlinkLaunchParams {
  const queryParams = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const hashRaw = hash.startsWith("#") ? hash.slice(1) : hash;
  const hashQuery = hashRaw.includes("?") ? hashRaw.slice(hashRaw.indexOf("?") + 1) : hashRaw;
  const hashParams = hashQuery.includes("=") ? new URLSearchParams(hashQuery) : new URLSearchParams();
  const token = (queryParams.get("token") || hashParams.get("token") || "").trim();
  const server = (queryParams.get("server") || hashParams.get("server") || "").trim();
  return { server, token, hasToken: token.length > 0 };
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

export function readWebStarlinkSession(): WebStarlinkSession | null {
  if (typeof window === "undefined") return null;
  for (const key of ["sessionStorage", "localStorage"] as const) {
    try {
      const storage = window[key];
      const raw = storage.getItem(SESSION_KEY);
      if (!raw) continue;
      const parsed = JSON.parse(raw) as Partial<WebStarlinkSession> | null;
      if (parsed && typeof parsed.token === "string" && parsed.token.trim()) {
        return {
          server: typeof parsed.server === "string" ? parsed.server.trim() : "",
          token: parsed.token.trim(),
          remember: key === "localStorage" || parsed.remember === true,
          hostName: typeof parsed.hostName === "string" ? parsed.hostName : undefined,
        };
      }
    } catch {
      // 忽略损坏或被禁用的存储。
    }
  }
  return null;
}

export function saveWebStarlinkSession(session: WebStarlinkSession): void {
  if (typeof window === "undefined") return;
  const payload = JSON.stringify({
    server: session.server.trim(),
    token: session.token.trim(),
    remember: session.remember,
    hostName: session.hostName || "",
  });
  try {
    window.sessionStorage.setItem(SESSION_KEY, payload);
  } catch {
    // ignore
  }
  try {
    if (session.remember) window.localStorage.setItem(SESSION_KEY, payload);
    else window.localStorage.removeItem(SESSION_KEY);
  } catch {
    // ignore
  }
}

export function clearWebStarlinkSession(): void {
  if (typeof window === "undefined") return;
  try { window.sessionStorage.removeItem(SESSION_KEY); } catch { /* ignore */ }
  try { window.localStorage.removeItem(SESSION_KEY); } catch { /* ignore */ }
}

export function readWebStarlinkProfiles(): WebStarlinkProfile[] {
  if (typeof window === "undefined") return [];
  try {
    const raw = window.localStorage.getItem(PROFILES_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((item): item is WebStarlinkProfile => (
        !!item
        && typeof item.id === "string"
        && typeof item.server === "string"
        && typeof item.token === "string"
        && item.token.trim().length > 0
      ))
      .sort((a, b) => (b.lastUsedAt || 0) - (a.lastUsedAt || 0))
      .slice(0, 8);
  } catch {
    return [];
  }
}

export function upsertWebStarlinkProfile(profile: Omit<WebStarlinkProfile, "lastUsedAt">): WebStarlinkProfile[] {
  const existing = readWebStarlinkProfiles().filter(
    (item) => !(item.id === profile.id && item.server === profile.server),
  );
  const next: WebStarlinkProfile[] = [
    { ...profile, lastUsedAt: Date.now() },
    ...existing,
  ].slice(0, 8);
  try {
    window.localStorage.setItem(PROFILES_KEY, JSON.stringify(next));
  } catch {
    // ignore
  }
  return next;
}

export function removeWebStarlinkProfile(id: string, server: string): WebStarlinkProfile[] {
  const next = readWebStarlinkProfiles().filter((item) => !(item.id === id && item.server === server));
  try {
    window.localStorage.setItem(PROFILES_KEY, JSON.stringify(next));
  } catch {
    // ignore
  }
  return next;
}
