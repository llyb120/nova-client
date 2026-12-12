/* @refresh reload */
import { render } from "@solidjs/web";
import { Errored } from "solid-js";
// The prewarmed overlay must not load main-window CSS, fonts, session listeners or prompt queues.
if (new URLSearchParams(window.location.search).get("meteor") === "1") {
  document.documentElement.classList.add("meteor-mode");
  const { default: MeteorOverlay } = await import("./components/MeteorOverlay");
  render(() => <MeteorOverlay />, document.getElementById("root")!);
} else {
  // Starlink 必须先于 App/store 初始化：它要抢在任何代码读写 localStorage、注册事件监听
  // 之前完成存储隔离与远端桥接，否则拿到的会是 A 机的旧状态。
  const { initStarlinkBridge } = await import("./starlink/bridge");
  await initStarlinkBridge();
  const [{ default: App }, { initTheme, migrateLocalModelSelections }, { SolidErrorDialog }] = await Promise.all([
    import("./App"), import("./store"), import("./components/SolidErrorDialog"), import("./app.css"),
    import("@fontsource-variable/inter"), import("@fontsource-variable/jetbrains-mono"),
  ]);
  initTheme();
  // HomeView reads lastUsed when constructed, before App.onSettled/initStore.
  await migrateLocalModelSelections();
  render(() => <Errored fallback={error => <SolidErrorDialog error={error} />}><App /></Errored>, document.getElementById("root")!);
}
