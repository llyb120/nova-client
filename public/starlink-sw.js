// Nova Starlink 轻量 Service Worker：
// 仅拦截 ./__starlink-asset/<encodedPath> 图片请求，通过 MessageChannel 向页面内的
// Starlink WebSocket 通道取回目标机字节；不缓存业务脚本，避免发布更新后出现旧资源残留。

const ASSET_MARKER = "__starlink-asset/";

self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

function extractAssetPath(urlString) {
  const idx = urlString.indexOf(ASSET_MARKER);
  if (idx < 0) return null;
  const encoded = urlString.slice(idx + ASSET_MARKER.length).split(/[?#]/)[0];
  if (!encoded) return null;
  try {
    return decodeURIComponent(encoded);
  } catch {
    return encoded;
  }
}

async function fetchFromClient(clientId, path) {
  let client = clientId ? await self.clients.get(clientId) : null;
  if (!client) {
    const all = await self.clients.matchAll({ type: "window", includeUncontrolled: false });
    client = all[0] || null;
  }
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
              "Cache-Control": "private, max-age=60",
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
  const path = extractAssetPath(event.request.url);
  if (!path) return;
  event.respondWith(fetchFromClient(event.clientId, path));
});
