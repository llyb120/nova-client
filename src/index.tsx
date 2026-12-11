/* @refresh reload */
import { render } from "@solidjs/web";
import { Errored } from "solid-js";
// The prewarmed overlay must not load main-window CSS, fonts, session listeners or prompt queues.
if (new URLSearchParams(window.location.search).get("meteor") === "1") {
  document.documentElement.classList.add("meteor-mode");
  const { default: MeteorOverlay } = await import("./components/MeteorOverlay");
  render(() => <MeteorOverlay />, document.getElementById("root")!);
} else if (new URLSearchParams(window.location.search).get("bubble") === "1") {
  // Taskbar island bubble: same lightweight isolation as the overlay.
  document.documentElement.classList.add("bubble-mode");
  const { default: TaskbarBubble } = await import("./components/TaskbarBubble");
  render(() => <TaskbarBubble />, document.getElementById("root")!);
} else if (new URLSearchParams(window.location.search).get("ask") === "1") {
  // 待确认小气泡：与蝴蝶面板同样的轻量隔离，只渲染要确认的事。
  document.documentElement.classList.add("bubble-mode");
  const { TaskbarAsk } = await import("./components/TaskbarBubble");
  render(() => <TaskbarAsk />, document.getElementById("root")!);
} else {
  const [{ initResponsiveLayout }, { isWebStarlinkMode }, { initStarlinkBridge, markWebAppMounted }] = await Promise.all([
    import("./responsive"),
    import("./starlink/env"),
    import("./starlink/bridge"),
  ]);
  initResponsiveLayout();
  // Starlink 必须先于 App/store 初始化：它要抢在任何代码读写 localStorage、注册事件监听
  // 之前完成存储隔离与远端桥接，否则拿到的会是 A 机的旧状态。
  const connected = await initStarlinkBridge();
  const webMode = isWebStarlinkMode();

  if (webMode && !connected) {
    const [{ StarlinkConnectScreen }, { WebDialogHost }, { SolidErrorDialog }] = await Promise.all([
      import("./components/StarlinkConnectScreen"),
      import("./components/WebDialogHost"),
      import("./components/SolidErrorDialog"),
      import("./app.css"),
    ]);
    await new Promise<void>((resolve) => {
      let disposeConnect: (() => void) | undefined;
      disposeConnect = render(
        () => (
          <Errored fallback={(error) => <SolidErrorDialog error={error} />}>
            <StarlinkConnectScreen
              onConnected={() => {
                disposeConnect?.();
                disposeConnect = undefined;
                resolve();
              }}
            />
            <WebDialogHost />
          </Errored>
        ),
        document.getElementById("root")!,
      );
    });
  }

  if (webMode) markWebAppMounted();
  const [{ default: App }, { initTheme, migrateLocalModelSelections }, { SolidErrorDialog }] = await Promise.all([
    import("./App"),
    import("./store"),
    import("./components/SolidErrorDialog"),
    import("./app.css"),
    ...(webMode ? [] : [import("@fontsource-variable/inter"), import("@fontsource-variable/jetbrains-mono")]),
  ]);
  if (webMode) {
    // 移动端/Web 模式异步补载字体，避免首屏阻塞。
    void import("@fontsource-variable/inter").catch(() => {});
    void import("@fontsource-variable/jetbrains-mono").catch(() => {});
  }
  initTheme();
  // HomeView reads lastUsed when constructed, before App.onSettled/initStore.
  await migrateLocalModelSelections();
  render(() => <Errored fallback={error => <SolidErrorDialog error={error} />}><App /></Errored>, document.getElementById("root")!);
}
