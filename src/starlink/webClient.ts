/**
 * 纯浏览器 / 手机 PWA 版 Starlink 客户端。
 *
 * 与 `src-tauri/src/starlink.rs` 的 `StarlinkClient` 使用完全一致的线协议：
 *   - 文本帧（< 1024 B）与 gzip 二进制帧（>= 1024 B，上限 32 MiB）
 *   - `invoke` / `invoke.res`（含 JSON 字符串响应与 raw base64 响应）
 *   - `subscribe` / `unsubscribe` / `emit` / `event`
 *   - `channel`（按 index 保序投递给 `WebChannel`）
 *   - `asset` / `asset.res`（目标机图片读取）
 *   - 断线指数退避重连 + 手机切回前台/网络恢复即时重连
 */
import type { StarlinkStatus } from "./bridge";
import { defaultWebStarlinkServer } from "./env";

/** 与 `@tauri-apps/api/core` 的 `SERIALIZE_TO_IPC_FN` 保持一致，避免强绑定 Tauri 运行时模块。 */
const SERIALIZE_TO_IPC_FN = "__TAURI_TO_IPC_KEY__";

const MAX_FRAME_BYTES = 32 * 1024 * 1024;
const COMPRESS_MIN_BYTES = 1024;
const BINARY_ENVELOPE_MAGIC_0 = 0x4e; // 'N'
const BINARY_ENVELOPE_MAGIC_1 = 0x56; // 'V'
const BINARY_ENVELOPE_MAX_HEADER = 64 * 1024;
const BINARY_BODY_SYMBOL = Symbol("nvBinaryBody");
const CONNECT_TIMEOUT_MS = 15_000;
const ASSET_TIMEOUT_MS = 20_000;
const LIVENESS_PROBE_TIMEOUT_MS = 3_500;
const RECONNECT_DELAYS_MS = [1000, 2000, 5000, 10_000];

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

export function normalizeServerUrl(input: string, fallbackOrigin = defaultWebStarlinkServer()): string {
  const trimmed = (input || "").trim();
  const base = trimmed || fallbackOrigin;
  if (!base) return "";
  const withScheme = /^[a-z]+:\/\//i.test(base) ? base : `https://${base}`;
  return withScheme.replace(/\/+$/, "");
}

function toWebSocketBase(httpOrWs: string): string {
  if (httpOrWs.startsWith("https://")) return `wss://${httpOrWs.slice("https://".length)}`;
  if (httpOrWs.startsWith("http://")) return `ws://${httpOrWs.slice("http://".length)}`;
  return httpOrWs;
}

/** The browser authenticates with its Host-only HttpOnly cookie. */
export function buildStarlinkClientWsUrl(
  server: string,
  options: { version?: string; caps?: string } = {},
): string {
  const url = new URL(normalizeServerUrl(server));
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash) {
    throw new Error("无效的 Starlink 中转站地址");
  }
  if (typeof window !== "undefined" && url.origin !== window.location.origin) {
    throw new Error("Starlink 只能连接当前目标机");
  }
  const params = new URLSearchParams();
  if (options.version) params.set("version", options.version);
  if (options.caps) params.set("caps", options.caps);
  const query = params.toString();
  return toWebSocketBase(url.origin) + url.pathname.replace(/\/+$/, "") +
    "/v2/starlink/client" + (query ? "?" + query : "");
}

export function encodeBase64Bytes(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    const slice = bytes.subarray(i, Math.min(i + chunk, bytes.length));
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

export function decodeBase64Bytes(base64: string): Uint8Array {
  const binary = atob(base64.trim());
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

async function readStreamWithLimit(stream: ReadableStream<Uint8Array>, maxBytes: number): Promise<Uint8Array> {
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (!value) continue;
      total += value.byteLength;
      if (total > maxBytes) {
        await reader.cancel().catch(() => {});
        throw new Error("Starlink 帧超过 32 MiB");
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

export async function encodeStarlinkFrame(
  frame: Record<string, unknown>,
  zeroDecompressRoute = false,
): Promise<string | Uint8Array> {
  const json = JSON.stringify(frame);
  const raw = textEncoder.encode(json);
  if (raw.byteLength > MAX_FRAME_BYTES) {
    throw new Error("Starlink 帧超过 32 MiB");
  }
  if (raw.byteLength < COMPRESS_MIN_BYTES || typeof CompressionStream === "undefined") {
    return json;
  }
  try {
    const cs = new CompressionStream("gzip");
    const writer = cs.writable.getWriter();
    const writePromise = writer.write(raw).then(() => writer.close());
    const readPromise = readStreamWithLimit(cs.readable, MAX_FRAME_BYTES);
    const [, compressed] = await Promise.all([writePromise, readPromise]);
    if (zeroDecompressRoute) {
      return encodeStarlinkBinaryEnvelope({ op: "_z" }, compressed);
    }
    return compressed;
  } catch {
    // 浏览器不支持 gzip 流时安全退回纯文本帧（Host 侧同样接受 <=32MiB 文本帧）。
    return json;
  }
}

/** 构造零 Base64 NV 二进制封包：`[2B "NV"][4B headerLen BE][JSON header][binary body]`。 */
export function encodeStarlinkBinaryEnvelope(
  header: Record<string, unknown>,
  body: Uint8Array,
): Uint8Array {
  const headerBytes = textEncoder.encode(JSON.stringify(header));
  if (headerBytes.byteLength === 0 || headerBytes.byteLength > BINARY_ENVELOPE_MAX_HEADER) {
    throw new Error("Starlink 二进制帧头超限");
  }
  const total = 6 + headerBytes.byteLength + body.byteLength;
  if (total > MAX_FRAME_BYTES) {
    throw new Error("Starlink 二进制帧超过 32 MiB");
  }
  const out = new Uint8Array(total);
  out[0] = BINARY_ENVELOPE_MAGIC_0;
  out[1] = BINARY_ENVELOPE_MAGIC_1;
  const view = new DataView(out.buffer);
  view.setUint32(2, headerBytes.byteLength, false);
  out.set(headerBytes, 6);
  out.set(body, 6 + headerBytes.byteLength);
  return out;
}

export function getDecodedBinaryBody(frame: Record<string, unknown>): Uint8Array | undefined {
  return (frame as Record<symbol, unknown>)[BINARY_BODY_SYMBOL] as Uint8Array | undefined;
}

export async function decodeStarlinkFrame(data: string | ArrayBuffer | Uint8Array | Blob): Promise<Record<string, unknown>> {
  if (typeof data === "string") {
    if (textEncoder.encode(data).byteLength > MAX_FRAME_BYTES) {
      throw new Error("Starlink 帧超过 32 MiB");
    }
    return JSON.parse(data) as Record<string, unknown>;
  }
  const bytes = data instanceof Uint8Array
    ? data
    : data instanceof ArrayBuffer
      ? new Uint8Array(data)
      : new Uint8Array(await data.arrayBuffer());
  // NV 二进制直通封包（零 Base64）：`[2B "NV"][4B headerLen BE][JSON header][binary body]`。
  if (
    bytes.byteLength >= 6
    && bytes[0] === BINARY_ENVELOPE_MAGIC_0
    && bytes[1] === BINARY_ENVELOPE_MAGIC_1
  ) {
    if (bytes.byteLength > MAX_FRAME_BYTES) throw new Error("Starlink 二进制帧超过 32 MiB");
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const headerLen = view.getUint32(2, false);
    if (headerLen === 0 || headerLen > BINARY_ENVELOPE_MAX_HEADER || 6 + headerLen > bytes.byteLength) {
      throw new Error("Starlink 二进制帧头无效");
    }
    const header = JSON.parse(textDecoder.decode(bytes.subarray(6, 6 + headerLen))) as Record<string, unknown>;
    const body = bytes.subarray(6 + headerLen);
    if (header.op === "_z") {
      // 中转站零解压透传封包：body 为完整 gzip-JSON。
      return decodeStarlinkFrame(body);
    }
    Object.defineProperty(header, BINARY_BODY_SYMBOL, {
      value: body,
      enumerable: false,
      configurable: true,
    });
    return header;
  }
  const isGzip = bytes.byteLength >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b;
  if (!isGzip) {
    if (bytes.byteLength > MAX_FRAME_BYTES) throw new Error("Starlink 帧超过 32 MiB");
    return JSON.parse(textDecoder.decode(bytes)) as Record<string, unknown>;
  }
  if (typeof DecompressionStream === "undefined") {
    throw new Error("当前浏览器不支持 gzip 解压，请升级浏览器版本");
  }
  const ds = new DecompressionStream("gzip");
  const writer = ds.writable.getWriter();
  const inputCopy = new Uint8Array(bytes.byteLength);
  inputCopy.set(bytes);
  const writePromise = writer.write(inputCopy).then(() => writer.close());
  const readPromise = readStreamWithLimit(ds.readable, MAX_FRAME_BYTES);
  const [, raw] = await Promise.all([writePromise, readPromise]);
  return JSON.parse(textDecoder.decode(raw)) as Record<string, unknown>;
}

/** 计算与 Rust `target_id` 一致的 16 位十六进制标识（非安全 HTTP 下自动降级为确定性哈希）。 */
export async function computeTargetId(token: string): Promise<string> {
  const bytes = textEncoder.encode(token);
  if (typeof globalThis.crypto?.subtle?.digest === "function") {
    try {
      const digest = new Uint8Array(await globalThis.crypto.subtle.digest("SHA-256", bytes));
      return Array.from(digest.slice(0, 8), (b) => b.toString(16).padStart(2, "0")).join("");
    } catch {
      // fall through
    }
  }
  // 非 HTTPS 局域网测试环境可能没有 crypto.subtle，退回 64-bit FNV-1a 确定性摘要。
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < bytes.length; i += 1) {
    const b = bytes[i];
    h1 = Math.imul(h1 ^ b, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ (b + i), 0x85ebca6b) >>> 0;
  }
  return h1.toString(16).padStart(8, "0") + h2.toString(16).padStart(8, "0");
}

function serializeIpcValue(value: unknown): unknown {
  if (value == null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map(serializeIpcValue);
  const record = value as Record<string, unknown>;
  const custom = record[SERIALIZE_TO_IPC_FN];
  if (typeof custom === "function") {
    return (custom as () => unknown).call(value);
  }
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(record)) {
    if (v !== undefined) out[k] = serializeIpcValue(v);
  }
  return out;
}

// ---------------------------------------------------------------- WebChannel

type RawChannelDelivery = { message: unknown; index: number };
type ChannelCallback = (payload: RawChannelDelivery) => void;

const webChannelCallbacks = new Map<number, ChannelCallback>();
let nextWebChannelId = 1;

export function registerWebChannelCallback(cb: ChannelCallback): number {
  const id = nextWebChannelId++;
  webChannelCallbacks.set(id, cb);
  return id;
}

export function unregisterWebChannelCallback(id: number): void {
  webChannelCallbacks.delete(id);
}

export function dispatchWebChannelFrame(chId: number, payload: RawChannelDelivery): void {
  const cb = webChannelCallbacks.get(chId);
  if (!cb) return;
  try {
    cb(payload);
  } catch (error) {
    console.error("[starlink-web] Channel 回调执行失败", error);
  }
}

/** 兼容 `@tauri-apps/api/core` 的 `Channel<T>`：按 index 保序投递远端流消息（终端 PTY 等）。 */
export class WebChannel<T = unknown> {
  readonly id: number;
  private _onmessage: ((response: T) => void) | undefined;
  private nextIndex = 0;
  private pending = new Map<number, T>();

  constructor(onmessage?: (response: T) => void) {
    this._onmessage = onmessage;
    this.id = registerWebChannelCallback((raw) => {
      const msg = raw.message as T;
      const index = Number(raw.index);
      if (!Number.isSafeInteger(index) || index < this.nextIndex) return;
      this.pending.set(index, msg);
      this.flushPending();
    });
  }

  dispose(): void {
    unregisterWebChannelCallback(this.id);
    this.pending.clear();
    this._onmessage = undefined;
  }

  get onmessage(): ((response: T) => void) | undefined {
    return this._onmessage;
  }

  set onmessage(handler: ((response: T) => void) | undefined) {
    this._onmessage = handler;
    this.flushPending();
  }

  private flushPending(): void {
    while (this._onmessage && this.pending.has(this.nextIndex)) {
      const message = this.pending.get(this.nextIndex)!;
      this.pending.delete(this.nextIndex++);
      this._onmessage(message);
    }
  }

  [SERIALIZE_TO_IPC_FN](): string {
    return `__CHANNEL__:${this.id}`;
  }

  toJSON(): string {
    return this[SERIALIZE_TO_IPC_FN]();
  }
}

// ---------------------------------------------------------------- WebSocket 客户端

type PendingInvoke = {
  resolve: (value: unknown) => void;
  reject: (reason?: unknown) => void;
};

type PendingAsset = {
  resolve: (value: { mime: string; bytes: Uint8Array }) => void;
  reject: (reason?: unknown) => void;
  timer: ReturnType<typeof setTimeout>;
};

export interface WebSocketLike {
  readonly readyState: number;
  binaryType: string;
  onopen: ((ev: unknown) => void) | null;
  onmessage: ((ev: { data: string | ArrayBuffer | Uint8Array | Blob }) => void) | null;
  onerror: ((ev: unknown) => void) | null;
  onclose: ((ev: { code?: number; reason?: string }) => void) | null;
  send(data: string | ArrayBufferLike | Blob | ArrayBufferView): void;
  close(code?: number, reason?: string): void;
}

export type WebSocketFactory = (url: string) => WebSocketLike;

const WS_OPEN = 1;

function mapCloseReason(code?: number, reason?: string): string {
  if (reason && reason.trim()) return reason.trim();
  switch (code) {
    case 4401:
    case 1008:
      return "目标机 token 无效或未授权";
    case 4503:
      return "目标机不在线或未开启 Starlink";
    case 4404:
      return "中转站未提供 Starlink 端点或暂不支持浏览器直连，请升级中转站或使用桥接服务";
    default:
      return "Starlink 连接已断开，请检查中转站地址、浏览器鉴权支持与目标机在线状态";
  }
}

export type RemoteEventListener = (event: { event: string; id: number; payload: unknown }) => void;

export class WebStarlinkClient {
  private wsFactory: WebSocketFactory;
  private livenessTimeoutMs: number;
  private socket: WebSocketLike | null = null;
  private cancelHandshake?: () => void;
  private generation = 0;
  private nextRequestId = 1;
  private sendChain: Promise<void> = Promise.resolve();
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private reconnectAttempt = 0;
  private relayBinary = false;
  private lifecycleBound = false;
  private wasHidden = false;
  private pageFrozen = false;
  private livenessProbe: {
    socket: WebSocketLike;
    id: number;
    timer: ReturnType<typeof setTimeout>;
    notifyAlive: boolean;
    waiters: Array<(alive: boolean) => void>;
  } | null = null;

  private statusValue: StarlinkStatus = {
    active: false,
    state: "disconnected",
    server: "",
    targetId: "",
    hostName: "",
    hostVersion: "",
    lastError: null,
    localRelayServer: "",
    localStarlinkServer: "",
    host: {
      enabled: false,
      connected: false,
      clients: 0,
      name: "",
      hasToken: false,
      lastError: null,
    },
  };

  private pendingInvokes = new Map<number, PendingInvoke>();
  private pendingAssets = new Map<number, PendingAsset>();
  private subscribedEvents = new Set<string>();
  private statusListeners = new Set<(status: StarlinkStatus) => void>();
  private eventListeners = new Set<RemoteEventListener>();
  private livenessListeners = new Set<(probing: boolean) => void>();
  private foregroundAliveListeners = new Set<() => void>();
  private pageFrozenListeners = new Set<(frozen: boolean) => void>();

  constructor(wsFactory?: WebSocketFactory, options?: { livenessTimeoutMs?: number }) {
    this.wsFactory = wsFactory ?? ((url) => new WebSocket(url) as unknown as WebSocketLike);
    this.livenessTimeoutMs = options?.livenessTimeoutMs ?? LIVENESS_PROBE_TIMEOUT_MS;
  }

  getStatus(): StarlinkStatus {
    return { ...this.statusValue, host: { ...this.statusValue.host } };
  }

  isActive(): boolean {
    return this.statusValue.active;
  }

  isConnected(): boolean {
    return this.statusValue.active && this.statusValue.state === "connected" && this.socket?.readyState === WS_OPEN;
  }

  onStatusChange(listener: (status: StarlinkStatus) => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  onRemoteEvent(listener: RemoteEventListener): () => void {
    this.eventListeners.add(listener);
    return () => this.eventListeners.delete(listener);
  }

  isLivenessProbing(): boolean {
    return this.livenessProbe !== null;
  }

  onLivenessChange(listener: (probing: boolean) => void): () => void {
    this.livenessListeners.add(listener);
    return () => this.livenessListeners.delete(listener);
  }

  onForegroundAlive(listener: () => void): () => void {
    this.foregroundAliveListeners.add(listener);
    return () => this.foregroundAliveListeners.delete(listener);
  }

  onPageFrozenChange(listener: (frozen: boolean) => void): () => void {
    this.pageFrozenListeners.add(listener);
    return () => this.pageFrozenListeners.delete(listener);
  }

  /**
   * 主动向目标机发一次无副作用的只读 `starlink_ping`，确认底层 WebSocket 的双向链路仍存活；
   * 若正在进行前台切回探测则复用同一探针；超时或发送失败会自动触发 `forceReconnect` 并返回 `false`。
   */
  verifyConnectionAlive(): Promise<boolean> {
    if (!this.isConnected()) return Promise.resolve(false);
    return this.probeConnectionLiveness(false);
  }

  private emitLiveness(probing: boolean): void {
    for (const listener of [...this.livenessListeners]) {
      try {
        listener(probing);
      } catch (error) {
        console.error("[starlink-web] 活性探测监听失败", error);
      }
    }
  }

  private emitForegroundAlive(): void {
    for (const listener of [...this.foregroundAliveListeners]) {
      try {
        listener();
      } catch (error) {
        console.error("[starlink-web] 前台恢复回调失败", error);
      }
    }
  }

  private setPageFrozen(frozen: boolean): void {
    if (this.pageFrozen === frozen) return;
    this.pageFrozen = frozen;
    for (const listener of [...this.pageFrozenListeners]) {
      try {
        listener(frozen);
      } catch (error) {
        console.error("[starlink-web] 页面冻结状态监听失败", error);
      }
    }
  }

  private emitStatus(): void {
    const snap = this.getStatus();
    for (const listener of [...this.statusListeners]) {
      try {
        listener(snap);
      } catch (error) {
        console.error("[starlink-web] 状态监听失败", error);
      }
    }
  }

  private clearLivenessProbe(alive = false): void {
    const probe = this.livenessProbe;
    if (!probe) return;
    this.livenessProbe = null;
    clearTimeout(probe.timer);
    this.pendingInvokes.delete(probe.id);
    // 先通知 foregroundAlive（让桥接层立刻挂上状态对账闸门），再释放 probing 标志，消除空窗竞态。
    if (alive && probe.notifyAlive) {
      this.emitForegroundAlive();
    }
    this.emitLiveness(false);
    for (const resolve of probe.waiters) {
      try {
        resolve(alive);
      } catch {
        // ignore
      }
    }
  }

  private forceReconnect(reason: string): void {
    if (!this.statusValue.active) return;
    const generation = this.generation;
    this.cancelHandshake?.();
    const ws = this.socket;
    this.socket = null;
    if (ws) {
      ws.onopen = null;
      ws.onmessage = null;
      ws.onerror = null;
      ws.onclose = null;
      try { ws.close(4003, "mobile resume reconnect"); } catch { /* ignore */ }
    }
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.reconnectAttempt = 0;
    this.statusValue = {
      ...this.statusValue,
      state: "reconnecting",
      lastError: reason,
    };
    this.emitStatus();
    this.clearLivenessProbe(false);
    this.failPending(reason);
    void this.openSession(generation, false).catch((error) => {
      if (generation !== this.generation || !this.statusValue.active) return;
      this.statusValue = {
        ...this.statusValue,
        state: "reconnecting",
        lastError: error instanceof Error ? error.message : String(error),
      };
      this.emitStatus();
      this.scheduleReconnect(generation);
    });
  }

  private probeConnectionLiveness(notifyAlive = true): Promise<boolean> {
    const ws = this.socket;
    if (!this.statusValue.active || !ws || ws.readyState !== WS_OPEN || this.statusValue.state !== "connected") {
      return Promise.resolve(false);
    }
    if (this.livenessProbe?.socket === ws) {
      if (notifyAlive) this.livenessProbe.notifyAlive = true;
      return new Promise<boolean>((resolve) => {
        this.livenessProbe?.waiters.push(resolve);
      });
    }
    this.clearLivenessProbe(false);
    const id = this.nextRequestId++;
    const waiters: Array<(alive: boolean) => void> = [];
    const promise = new Promise<boolean>((resolve) => {
      waiters.push(resolve);
    });
    const timer = setTimeout(() => {
      if (this.livenessProbe?.id !== id || this.socket !== ws) return;
      this.forceReconnect("Starlink 连接已休眠中断，正在重新连接");
    }, this.livenessTimeoutMs);
    this.livenessProbe = { socket: ws, id, timer, notifyAlive, waiters };
    this.emitLiveness(true);
    const confirmAlive = () => {
      if (this.livenessProbe?.id === id) {
        this.clearLivenessProbe(true);
      }
    };
    this.pendingInvokes.set(id, {
      resolve: confirmAlive,
      reject: () => {
        // 收到目标机任何帧（含旧版主机的 invoke.res 错误）时 handleFrame 会先清掉 livenessProbe；
        // 若此处仍指向本次探测，说明是本地 ws.send 失败，需要立即重建连接。
        if (this.livenessProbe?.id === id && this.socket === ws) {
          this.forceReconnect("Starlink 连接已断开，正在重新连接");
        }
      },
    });
    if (!this.sendFrame({ op: "invoke", id, cmd: "starlink_ping", payload: {} })) {
      this.forceReconnect("Starlink 连接已断开，正在重新连接");
    }
    return promise;
  }

  private bindMobileLifecycle(): void {
    if (this.lifecycleBound || typeof window === "undefined") return;
    this.lifecycleBound = true;
    const handleResume = (checkOpenSocket: boolean) => {
      if (!this.statusValue.active) {
        this.setPageFrozen(false);
        return;
      }
      this.wasHidden = false;
      if (!this.socket) {
        this.reconnectAttempt = 0;
        if (this.reconnectTimer !== null) {
          clearTimeout(this.reconnectTimer);
          this.reconnectTimer = null;
        }
        const generation = this.generation;
        this.setPageFrozen(false);
        void this.openSession(generation, false).catch(() => this.scheduleReconnect(generation));
        return;
      }
      if (this.socket.readyState !== WS_OPEN || this.statusValue.state !== "connected") {
        // 后台冻结期间卡在 CONNECTING / CLOSING / CLOSED 的连接直接重建，不等握手超时。
        this.forceReconnect("Starlink 正在恢复连接");
        this.setPageFrozen(false);
        return;
      }
      if (checkOpenSocket) {
        void this.probeConnectionLiveness(true);
      }
      this.setPageFrozen(false);
    };
    window.addEventListener("online", () => handleResume(true));
    window.addEventListener("pagehide", () => {
      if (this.statusValue.active) {
        this.wasHidden = true;
        this.setPageFrozen(true);
      }
    });
    window.addEventListener("pageshow", (event) => {
      if ((event as PageTransitionEvent).persisted || this.wasHidden || this.pageFrozen) {
        handleResume(true);
      }
    });
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", () => {
        if (document.visibilityState === "hidden") {
          if (this.statusValue.active) this.wasHidden = true;
        } else if (document.visibilityState === "visible") {
          handleResume(this.wasHidden || this.pageFrozen);
        }
      });
    }
  }

  async connect(server: string): Promise<StarlinkStatus> {
    this.bindMobileLifecycle();
    const normalized = normalizeServerUrl(server);
    if (!normalized) throw new Error("请先填写 Starlink 中转站地址");
    this.shutdownInternal(false);
    const generation = ++this.generation;
    this.reconnectAttempt = 0;
    this.statusValue = {
      ...this.statusValue,
      active: false,
      state: "connecting",
      server: normalized,
      targetId: "",
      hostName: "",
      hostVersion: "",
      lastError: null,
      localStarlinkServer: normalized,
    };
    this.emitStatus();

    try {
      await this.openSession(generation, true);
      return this.getStatus();
    } catch (error) {
      if (generation === this.generation) {
        const message = error instanceof Error ? error.message : String(error);
        this.shutdownInternal(false);
        this.statusValue.lastError = message;
        this.emitStatus();
      }
      throw error;
    }
  }

  disconnect(): StarlinkStatus {
    this.shutdownInternal(true);
    return this.getStatus();
  }

  private shutdownInternal(emit: boolean): void {
    this.generation += 1;
    this.wasHidden = false;
    this.setPageFrozen(false);
    this.clearLivenessProbe(false);
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.cancelHandshake?.();
    const ws = this.socket;
    this.socket = null;
    if (ws) {
      ws.onopen = null;
      ws.onmessage = null;
      ws.onerror = null;
      ws.onclose = null;
      try { ws.close(1000, "disconnect"); } catch { /* ignore */ }
    }
    this.relayBinary = false;
    this.subscribedEvents.clear();
    this.failPending("Starlink 连接已断开");
    this.statusValue = {
      ...this.statusValue,
      active: false,
      state: "disconnected",
      hostName: "",
      hostVersion: "",
      lastError: null,
    };
    if (emit) this.emitStatus();
  }

  private failPending(message: string): void {
    const invokes = [...this.pendingInvokes.values()];
    this.pendingInvokes.clear();
    for (const item of invokes) item.reject(new Error(message));

    const assets = [...this.pendingAssets.values()];
    this.pendingAssets.clear();
    for (const item of assets) {
      clearTimeout(item.timer);
      item.reject(new Error(message));
    }
  }

  private openSession(generation: number, initial: boolean): Promise<void> {
    return new Promise<void>((resolve, reject) => {
      if (generation !== this.generation) {
        reject(new Error("连接已取消"));
        return;
      }
      let wsUrl: string;
      try {
        wsUrl = buildStarlinkClientWsUrl(this.statusValue.server, {
          version: typeof __NOVA_APP_VERSION__ !== "undefined" ? __NOVA_APP_VERSION__ : "",
          caps: "bin,batch",
        });
      } catch (error) {
        reject(error);
        return;
      }

      let ws: WebSocketLike;
      try {
        ws = this.wsFactory(wsUrl);
        ws.binaryType = "arraybuffer";
      } catch (error) {
        reject(error instanceof Error ? error : new Error(String(error)));
        return;
      }

      this.socket = ws;
      let handshakeDone = false;
      let settled = false;
      let handshakeTimer: ReturnType<typeof setTimeout> | null = setTimeout(() => {
        if (handshakeDone || generation !== this.generation) return;
        try { ws.close(4000, "handshake timeout"); } catch { /* ignore */ }
        finishFailure("连接 Starlink 超时，请检查中转站地址与目标机是否在线");
      }, CONNECT_TIMEOUT_MS);

      const cancel = () => finishFailure("连接已取消");
      this.cancelHandshake = cancel;
      const clearHandshakeTimer = () => {
        if (this.cancelHandshake === cancel) this.cancelHandshake = undefined;
        if (handshakeTimer !== null) {
          clearTimeout(handshakeTimer);
          handshakeTimer = null;
        }
      };

      const finishSuccess = () => {
        if (settled) return;
        settled = true;
        clearHandshakeTimer();
        resolve();
      };

      const finishFailure = (message: string) => {
        if (settled) return;
        settled = true;
        clearHandshakeTimer();
        reject(new Error(message));
      };

      let recvChain: Promise<void> = Promise.resolve();
      const handleDecodedFrame = async (frame: Record<string, unknown>) => {
        if (generation !== this.generation || this.socket !== ws) return;
        if (!handshakeDone) {
          if (frame.op === "ready") {
            this.reconnectAttempt = 0;
            this.relayBinary = frame.binaryEnvelope === true;
            const hostName = typeof frame.hostName === "string" ? frame.hostName : this.statusValue.hostName;
            const hostVersion = typeof frame.hostVersion === "string" ? frame.hostVersion : this.statusValue.hostVersion;
            let targetId = typeof frame.targetId === "string" && frame.targetId.trim()
              ? frame.targetId.trim()
              : this.statusValue.targetId;
            if (!targetId) {
              targetId = await computeTargetId(`cookie:${this.statusValue.server}:${hostName || "host"}`);
              if (generation !== this.generation || this.socket !== ws) return;
            }
            if (!initial && targetId !== this.statusValue.targetId) {
              // 同源其他标签页可能已切换账号，禁止继续沿用旧页面的指令、订阅和草稿。
              this.disconnect();
              finishFailure("目标机已变更，请重新连接");
              if (typeof window !== "undefined") window.location.reload();
              return;
            }
            handshakeDone = true;
            this.statusValue = {
              ...this.statusValue,
              active: true,
              state: "connected",
              targetId,
              hostName,
              hostVersion,
              lastError: null,
            };
            this.resubscribeAll();
            this.emitStatus();
            finishSuccess();
            return;
          }
          if (frame.op === "error") {
            const msg = typeof frame.error === "string" ? frame.error : "目标机拒绝连接";
            try { ws.close(4401, "denied"); } catch { /* ignore */ }
            finishFailure(msg);
            return;
          }
          try { ws.close(4002, "unexpected frame"); } catch { /* ignore */ }
          finishFailure("目标机未返回 Starlink 握手信息");
          return;
        }
        this.handleFrame(frame);
      };

      ws.onmessage = (event) => {
        if (generation !== this.generation) return;
        // 串行化解码与派发：避免大帧异步 gzip 解压被后续小文本帧超车导致流事件乱序。
        const decodePromise = decodeStarlinkFrame(event.data);
        recvChain = recvChain
          .then(() => decodePromise)
          .then(handleDecodedFrame, (error) => {
            const msg = error instanceof Error ? error.message : "Starlink 帧解析失败";
            if (!handshakeDone) {
              try { ws.close(4002, "bad frame"); } catch { /* ignore */ }
              finishFailure(msg);
            } else {
              console.error("[starlink-web]", msg);
            }
          });
      };

      ws.onerror = () => {
        // 详细错误会由紧随其后的 onclose 统一收口处理。
      };

      ws.onclose = (event) => {
        clearHandshakeTimer();
        if (generation !== this.generation || this.socket !== ws) return;
        this.socket = null;
        const message = mapCloseReason(event?.code, event?.reason);
        if (!handshakeDone) {
          this.clearLivenessProbe(false);
          if (initial) {
            finishFailure(message);
            return;
          }
          finishFailure(message);
        }
        // 已激活会话断线：先切到 reconnecting 再清理探针并拒绝在途请求，避免队列在空档误发。
        if (this.statusValue.active) {
          this.statusValue = {
            ...this.statusValue,
            state: "reconnecting",
            lastError: message,
          };
          this.emitStatus();
          this.clearLivenessProbe(false);
          this.failPending("Starlink 连接已中断，执行结果未知，请先确认目标机状态");
          this.scheduleReconnect(generation);
        } else {
          this.clearLivenessProbe(false);
        }
      };
    });
  }

  private scheduleReconnect(generation: number): void {
    if (generation !== this.generation || !this.statusValue.active) return;
    if (this.reconnectTimer !== null) return;
    const delay = RECONNECT_DELAYS_MS[Math.min(this.reconnectAttempt, RECONNECT_DELAYS_MS.length - 1)];
    this.reconnectAttempt += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (generation !== this.generation || !this.statusValue.active) return;
      void this.openSession(generation, false).catch((error) => {
        if (generation !== this.generation || !this.statusValue.active) return;
        this.statusValue = {
          ...this.statusValue,
          state: "reconnecting",
          lastError: error instanceof Error ? error.message : String(error),
        };
        this.emitStatus();
        this.scheduleReconnect(generation);
      });
    }, delay);
  }

  private sendFrame(frame: Record<string, unknown>): boolean {
    const ws = this.socket;
    if (!ws || ws.readyState !== WS_OPEN) return false;
    // 串行化编码与发送，避免异步压缩导致帧乱序。
    this.sendChain = this.sendChain
      .then(async () => {
        if (this.socket !== ws || ws.readyState !== WS_OPEN) return;
        const encoded = await encodeStarlinkFrame(frame, this.relayBinary);
        if (this.socket !== ws || ws.readyState !== WS_OPEN) return;
        ws.send(encoded);
      })
      .catch((error) => {
        if (this.socket !== ws) return;
        const id = Number(frame.id);
        const pending = this.pendingInvokes.get(id) || this.pendingAssets.get(id);
        if (pending) {
          this.pendingInvokes.delete(id);
          this.pendingAssets.delete(id);
          if ("timer" in pending) clearTimeout(pending.timer);
          pending.reject(error);
        } else {
          ws.close(4001, "send failed");
        }
      });
    return true;
  }

  private resubscribeAll(): void {
    for (const event of this.subscribedEvents) {
      this.sendFrame({ op: "subscribe", event });
    }
  }

  subscribe(event: string): void {
    if (!event) return;
    const first = !this.subscribedEvents.has(event);
    this.subscribedEvents.add(event);
    if (first && this.isConnected()) {
      this.sendFrame({ op: "subscribe", event });
    }
  }

  unsubscribe(event: string): void {
    if (this.subscribedEvents.delete(event) && this.isConnected()) {
      this.sendFrame({ op: "unsubscribe", event });
    }
  }

  emit(event: string, payload: unknown = null): void {
    if (this.isConnected()) {
      this.sendFrame({ op: "emit", event, payload });
    }
  }

  invoke<T = unknown>(
    cmd: string,
    args?: Record<string, unknown> | Uint8Array | ArrayBuffer | number[],
    headers?: Record<string, string>,
  ): Promise<T> {
    if (!this.isConnected()) {
      return Promise.reject(new Error("Starlink 正在重连中，未在目标机执行"));
    }
    const id = this.nextRequestId++;
    const frame: Record<string, unknown> = { op: "invoke", id, cmd };
    if (args instanceof ArrayBuffer) {
      frame.payload = null;
      frame.rawBodyBase64 = encodeBase64Bytes(new Uint8Array(args));
    } else if (args instanceof Uint8Array) {
      frame.payload = null;
      frame.rawBodyBase64 = encodeBase64Bytes(args);
    } else {
      frame.payload = serializeIpcValue(args ?? {});
    }
    if (headers && Object.keys(headers).length > 0) {
      frame.headers = headers;
    }
    return new Promise<T>((resolve, reject) => {
      this.pendingInvokes.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject,
      });
      if (!this.sendFrame(frame)) {
        this.pendingInvokes.delete(id);
        reject(new Error("Starlink 正在重连中，未在目标机执行"));
      }
    });
  }

  requestAsset(path: string): Promise<{ mime: string; bytes: Uint8Array }> {
    if (!this.isConnected()) {
      return Promise.reject(new Error("Starlink 未连接"));
    }
    const id = this.nextRequestId++;
    return new Promise<{ mime: string; bytes: Uint8Array }>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pendingAssets.delete(id);
        reject(new Error("读取目标机文件超时"));
      }, ASSET_TIMEOUT_MS);
      this.pendingAssets.set(id, { resolve, reject, timer });
      if (!this.sendFrame({ op: "asset", id, path })) {
        clearTimeout(timer);
        this.pendingAssets.delete(id);
        reject(new Error("Starlink 未连接"));
      }
    });
  }

  private handleFrame(frame: Record<string, unknown>): void {
    // 仅以本次 starlink_ping 的精确 invoke.res（含旧主机的 ok:false）确认双向链路存活，
    // 避免唤醒瞬间内核缓冲区吐出的旧 event/channel 帧误判半开连接仍健康。
    if (
      this.livenessProbe &&
      this.livenessProbe.socket === this.socket &&
      frame.op === "invoke.res" &&
      Number(frame.id) === this.livenessProbe.id
    ) {
      this.clearLivenessProbe(true);
      return;
    }
    const op = typeof frame.op === "string" ? frame.op : "";
    switch (op) {
      case "invoke.res": {
        const id = Number(frame.id);
        const pending = this.pendingInvokes.get(id);
        if (!pending) return;
        this.pendingInvokes.delete(id);
        if (frame.ok === true) {
          if (frame.kind === "raw") {
            const bin = getDecodedBinaryBody(frame);
            if (bin) {
              pending.resolve(bin.slice().buffer);
            } else {
              const b64 = typeof frame.dataBase64 === "string" ? frame.dataBase64 : "";
              pending.resolve(decodeBase64Bytes(b64).buffer);
            }
          } else {
            const rawData = frame.data;
            if (typeof rawData === "string") {
              try {
                pending.resolve(JSON.parse(rawData));
              } catch {
                pending.resolve(rawData);
              }
            } else {
              pending.resolve(rawData ?? null);
            }
          }
        } else {
          const err = frame.error;
          pending.reject(err != null ? err : "目标机执行失败");
        }
        break;
      }
      case "asset.res": {
        const id = Number(frame.id);
        const pending = this.pendingAssets.get(id);
        if (!pending) return;
        clearTimeout(pending.timer);
        this.pendingAssets.delete(id);
        const bin = getDecodedBinaryBody(frame);
        if (frame.ok === true && (bin || typeof frame.dataBase64 === "string")) {
          const mime = typeof frame.mime === "string" ? frame.mime : "application/octet-stream";
          try {
            pending.resolve({
              mime,
              bytes: bin ? new Uint8Array(bin) : decodeBase64Bytes(String(frame.dataBase64)),
            });
          } catch {
            pending.reject(new Error("目标机返回的图片数据无效"));
          }
        } else {
          pending.reject(new Error(typeof frame.error === "string" ? frame.error : "无法读取目标机文件"));
        }
        break;
      }
      case "event": {
        const eventName = typeof frame.event === "string" ? frame.event : "";
        if (!eventName) return;
        const entry = { event: eventName, id: Number(frame.id) || 0, payload: frame.payload ?? null };
        for (const listener of [...this.eventListeners]) {
          try {
            listener(entry);
          } catch (error) {
            console.error(`[starlink-web] 处理远端事件 ${eventName} 失败`, error);
          }
        }
        break;
      }
      case "channel": {
        this.dispatchChannelItem(frame);
        break;
      }
      case "channel.batch": {
        if (Array.isArray(frame.items)) {
          for (const item of frame.items) {
            if (item && typeof item === "object") {
              this.dispatchChannelItem(item as Record<string, unknown>);
            }
          }
        }
        break;
      }
      case "error": {
        const message = typeof frame.error === "string" ? frame.error : "目标机报告错误";
        this.statusValue = { ...this.statusValue, lastError: message };
        this.emitStatus();
        break;
      }
      default:
        break;
    }
  }

  private dispatchChannelItem(item: Record<string, unknown>): void {
    const chId = Number(item.chId);
    const index = Number(item.index) || 0;
    let message: unknown = item.data ?? null;
    if (item.kind === "raw" && typeof item.dataBase64 === "string") {
      try {
        message = decodeBase64Bytes(item.dataBase64).buffer;
      } catch {
        message = null;
      }
    }
    dispatchWebChannelFrame(chId, { message, index });
  }
}

export const webStarlinkClient = new WebStarlinkClient();

declare const __NOVA_APP_VERSION__: string | undefined;
