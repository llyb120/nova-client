// Nova Starlink 轻量 Service Worker：
//   1. 拦截 `./__starlink-asset/<encodedPath>` 远程图片请求，经页面 Starlink WS 取回目标机字节；
//   2. 对明确允许公开缓存、带内容哈希的不可变前端构建块（`.../assets/*`）使用浏览器 Cache Storage 做 Cache-First 加速，
//      手机弱网二次打开免拉取；永不缓存 HTML（确保桌面端升级后入口立即刷新）。

const ASSET_MARKER = "__starlink-asset/";
const STATIC_CACHE_NAME = "nova-starlink-assets-v2";
const STATIC_CACHE_MAX_ENTRIES = 200;

self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((key) => key.startsWith("nova-starlink-assets-") && key !== STATIC_CACHE_NAME)
            .map((key) => caches.delete(key)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

function extractAssetPath(urlString) {
  const prefix = new URL(ASSET_MARKER, self.registration.scope).href;
  if (!urlString.startsWith(prefix)) return null;
  const encoded = urlString.slice(prefix.length).split(/[?#]/)[0];
  if (!encoded) return null;
  try {
    return decodeURIComponent(encoded);
  } catch {
    return encoded;
  }
}

function isImmutableHashedAsset(request) {
  if (request.method !== "GET") return false;
  let url;
  try {
    url = new URL(request.url);
  } catch {
    return false;
  }
  if (!url.href.startsWith(new URL("assets/", self.registration.scope).href) || url.search) return false;
  // 仅缓存 Vite 生成的带哈希 assets/* 子资源，绝不缓存 index.html、manifest 或接口。
  return /(?:^|\/)assets\/.+-[A-Za-z0-9_-]{6,}\.[a-z0-9]+$/i.test(url.pathname);
}

async function trimStaticCache(cache) {
  try {
    const keys = await cache.keys();
    if (keys.length <= STATIC_CACHE_MAX_ENTRIES) return;
    const excess = keys.length - STATIC_CACHE_MAX_ENTRIES;
    for (let i = 0; i < excess; i += 1) {
      await cache.delete(keys[i]);
    }
  } catch {
    // 忽略浏览器配额异常。
  }
}

async function serveImmutableAsset(request) {
  // Cache Storage ignores HTTP revalidation. A shared IP can pair with a
  // different Host at the very same URL, even for a hashed theme asset.
  // Leave private responses in the HTTP cache so the relay checks the
  // current session and ETag (304) before the browser reuses the bytes.
  const cache = await caches.open(STATIC_CACHE_NAME).catch(() => null);
  if (!cache) return fetch(request);
  const cached = await cache.match(request).catch(() => undefined);
  if (cached) return cached;
  const response = await fetch(request);
  const policy = (response.headers.get("Cache-Control") || "").toLowerCase().split(",").map(value => value.trim());
  if (response.status === 200 && policy.includes("public") && policy.includes("immutable") &&
      !policy.some(value => /^(private|no-store|no-cache|must-revalidate)\b/.test(value))) {
    const clone = response.clone();
    void cache.put(request, clone).then(() => trimStaticCache(cache)).catch(() => {});
  }
  return response;
}

async function fetchFromClient(clientId, path) {
  const client = clientId ? await self.clients.get(clientId) : null;
  if (!client) {
    return new Response("Starlink 页面未就绪", { status: 503 });
  }
  return new Promise((resolve) => {
    const channel = new MessageChannel();
    const timer = setTimeout(() => {
      resolve(new Response("读取目标机图片超时", { status: 504 }));
    }, 22000);
    channel.port1.onmessage = (event) => {
      clearTimeout(timer);
      const reply = event.data;
      if (reply && reply.ok && reply.buffer) {
        resolve(
          new Response(reply.buffer, {
            status: 200,
            headers: {
              "Content-Type": reply.mime || "application/octet-stream",
              "Cache-Control": "no-store",
              "X-Content-Type-Options": "nosniff",
              "Content-Security-Policy": "default-src 'none'; sandbox",
            },
          }),
        );
      } else {
        resolve(
          new Response((reply && reply.error) || "无法读取目标机图片", {
            status: 404,
            headers: { "Content-Type": "text/plain; charset=utf-8" },
          }),
        );
      }
    };
    client.postMessage({ type: "starlink:asset", path }, [channel.port2]);
  });
}

self.addEventListener("fetch", (event) => {
  const remotePath = extractAssetPath(event.request.url);
  if (remotePath && event.request.destination === "image") {
    event.respondWith(fetchFromClient(event.clientId, remotePath));
    return;
  }
  if (isImmutableHashedAsset(event.request)) {
    event.respondWith(serveImmutableAsset(event.request));
  }
});
