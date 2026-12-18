import { defineConfig } from "vite";
import solid from "@solidjs/vite-plugin";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const pkg = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8")) as { version?: string };

// Univer 文档自动断词字典（~4MB，按语言动态 import）换成空模块：loadPattern 拿不到字典会直接 return，
// 内联的 en-us 仍可用；表格不用断词，文档断词默认关闭。
const univerHyphenStub = {
  name: "univer-hyphen-stub",
  enforce: "pre" as const,
  load(id: string) {
    if (/@univerjs[\\/]engine-render[\\/]lib[\\/]es[\\/](?!index\.js)[^\\/]+\.js$/.test(id)) return "export {}";
  },
};

// Starlink：把业务代码对 Tauri API 的 import 指到 src/starlink/*Shim.ts，
// 桌面 Tauri 下由 shim 决定走本机还是目标机，纯浏览器 Web Starlink 模式下自动切到 WS 与 Web API。
// 只改非 src/starlink/ 里的导入，让 shim 自己还能拿到真实模块。
const starlinkShims: Record<string, string> = {
  "@tauri-apps/api/event": "src/starlink/eventShim.ts",
  "@tauri-apps/api/core": "src/starlink/coreShim.ts",
  "@tauri-apps/api/app": "src/starlink/appShim.ts",
  "@tauri-apps/api/window": "src/starlink/windowShim.ts",
  "@tauri-apps/api/webview": "src/starlink/webviewShim.ts",
  "@tauri-apps/plugin-dialog": "src/starlink/dialogShim.ts",
};

const starlinkTauriShims = {
  name: "starlink-tauri-shims",
  enforce: "pre" as const,
  resolveId(source: string, importer: string | undefined) {
    const target = starlinkShims[source];
    if (!target) return null;
    // shim 内部对真实包的 import 必须放行，否则会自引用。
    if (importer && /[\\/]src[\\/]starlink[\\/]/.test(importer)) return null;
    return fileURLToPath(new URL(target, import.meta.url));
  },
};

const devPort = 5173;

export default defineConfig({
  // 统一相对路径：桌面端 Tauri 内嵌 dist/ 与中转站 /starlink/ 子路径共享同一份构建产物。
  base: "./",
  define: {
    __NOVA_APP_VERSION__: JSON.stringify(pkg.version ?? "0.0.0"),
  },
  plugins: [
    {
      name: "nova-dev-cache",
      apply: "serve",
      config({ cacheDir, server, optimizeDeps }) {
        // 只扫描应用入口，不递归查找 Rust 构建产物和临时测试里的 HTML。
        const fixture = (server?.port ?? devPort) !== devPort || optimizeDeps?.entries !== undefined;
        return {
          cacheDir: cacheDir ?? (fixture ? "node_modules/.vite-test" : "node_modules/.vite-nova"),
          optimizeDeps: optimizeDeps?.entries === undefined ? { entries: [fixture ? "*.html" : "index.html"] } : undefined,
        };
      },
    },
    {
      // WebKit caches failed module imports. Record the emitted theme URLs for
      // a retry without preloading artwork or shipping a second copy of code.
      name: "nova-theme-chunks",
      apply: "build",
      transformIndexHtml(_html, { bundle }) {
        const files = Object.values(bundle ?? {}).flatMap(chunk =>
          chunk.type === "chunk" && chunk.isDynamicEntry && /[/\\]components[/\\](fate|shinjuku)[/\\]/.test(chunk.facadeModuleId ?? "")
            ? [chunk.fileName] : []);
        return [{ tag: "meta", attrs: { name: "nova-theme-chunks", content: files.join(" ") } }];
      },
    },
    starlinkTauriShims,
    univerHyphenStub,
    solid({ refresh: false }),
  ],
  clearScreen: false,
  optimizeDeps: {
    // 这些包被 shim 再导出，预打包会把 shim 内联进去，导致 dev 与 build 行为不一致。
    exclude: Object.keys(starlinkShims),
  },
  server: {
    host: "127.0.0.1",
    port: devPort,
    strictPort: true,
    hmr: false,
    watch: {
      ignored: ["**/dist/**", "**/src-tauri/**", "**/.cargo-target/**", "**/tmp/**", "**/artifacts/**"],
    },
  },
  build: {
    target: "es2022",
  },
});
