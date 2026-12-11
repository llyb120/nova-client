import { createEffect, createSignal, Errored, lazy, onSettled, Show, Loading } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { AchievementsModal } from "./components/AchievementsModal";
import { ChatView } from "./components/ChatView";
import { SkyBackdrop } from "./components/SkyBackdrop";
import { HomeView } from "./components/HomeView";
import { ExclusiveChatMark } from "./components/ExclusiveChatMark";
import { RoamRequestModal } from "./components/RoamRequestModal";
import { OnboardingWizard, type OnboardingStep } from "./components/OnboardingWizard";
import { SettingsModal, type SettingsTab } from "./components/SettingsModal";
import { ShareInboxModal } from "./components/ShareInboxModal";
import { RemoteDirPickerModal } from "./components/RemoteDirPickerModal";
import { Sidebar } from "./components/Sidebar";
import { SignatureSplash } from "./components/SignatureSplash";
import { UpdateModal } from "./components/UpdateModal";
import { TitleBar } from "./components/TitleBar";
import { WebDialogHost } from "./components/WebDialogHost";
import "./promptQueue";
import { initLayoutEvents } from "./layoutStore";
import { isMobileViewport } from "./responsive";
import { isWebStarlinkMode } from "./starlink/env";
import { scenesReady } from "./types";
import { selectedChatText } from "./chatSelection";
import { closeThread, dismissToast, initStore, openNewSession, openNextUnreadThread, setTheme, setView, state, toastPayloadSignal, type ToastPayload } from "./store";
import { canAccessTheme } from "./themes";
import { disconnectStarlink, starlinkStatus } from "./starlink/bridge";
import { mountSessionShortcuts, setShortcutRecordingActive } from "./sessionShortcuts";
import { syncWorkspaceOpen } from "./workspaceLayout";
const TerminalSessionView = lazy(() => import("./components/TerminalSessionView"));
const KnowledgeGraphView = lazy(() => import("./components/KnowledgeGraphView"));
const JianpuView = lazy(() => import("./components/JianpuView"));
const ScheduleView = lazy(() => import("./components/ScheduleView"));

function SettingsLoadingModal(props: { onClose: () => void }) {
  return (
    <div class="modal-backdrop">
      <div class="modal settings-modal">
        <div class="modal-head">
          <span>设置</span>
          <button class="icon-btn" onClick={props.onClose}>
            ×
          </button>
        </div>
        <div class="modal-body">
          <div class="field-hint">正在读取已保存配置…</div>
          {/* 目标机离线时 settings 永远拉不回来，这里必须留一条断开出口。 */}
          <Show when={starlinkStatus().active}>
            <div class="starlink-card">
              <span class="starlink-card-sub">
                当前 Starlink 连着 {starlinkStatus().hostName || "目标机"}，配置尚未读取成功。
              </span>
              <button type="button" class="btn danger small" onClick={() => void disconnectStarlink().catch(() => {})}>
                断开 Starlink 返回本机
              </button>
            </div>
          </Show>
        </div>
      </div>
    </div>
  );
}

/** 全局轻提示：优先贴着提示词输入框显示（发送后用户视线停留在输入框处），找不到输入框退回底部居中。 */
export function AppToast() {
  return (
    <Show when={toastPayloadSignal()} keyed>
      {(toast) => <AppToastChip toast={toast} />}
    </Show>
  );
}

function AppToastChip(props: { toast: ToastPayload }) {
  let el: HTMLDivElement | undefined;
  onSettled(() => {
    if (!el) return;
    // 发送方随后才会清空输入框/附件/引用，首页居中布局随之收缩下移；
    // 先隐藏，等下一帧布局稳定后再测量定位，避免贴着「收缩前」的输入框。
    el.style.visibility = "hidden";
    requestAnimationFrame(() => {
      const composer = document.querySelector(".home-composer") ?? document.querySelector(".composer");
      if (!el) return;
      if (composer) {
        const rect = composer.getBoundingClientRect();
        const gap = 10;
        el.style.bottom = "auto";
        el.classList.add("bubble");
        // 左对齐到输入框左上角，不再水平居中。
        el.style.left = `${rect.left}px`;
        el.style.transform = "none";
        const above = rect.top - el.offsetHeight - gap;
        if (above >= 8) {
          el.style.top = `${above}px`;
        } else {
          // 上方放不下时退到输入框下方，气泡尾巴翻到上侧。
          el.classList.add("below");
          el.style.top = `${rect.bottom + gap}px`;
        }
      }
      el.style.visibility = "";
    });
  });
  const clickable = () => Boolean(props.toast.action);
  const triggerAction = () => {
    const action = props.toast.action;
    if (!action) return;
    dismissToast();
    action.onClick();
  };
  return (
    <div
      ref={el}
      class={["app-toast", { clickable: clickable() }]}
      role={clickable() ? "button" : "status"}
      tabindex={clickable() ? 0 : undefined}
      onClick={clickable() ? triggerAction : undefined}
      onKeyDown={
        clickable()
          ? (e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                triggerAction();
              }
            }
          : undefined
      }
    >
      <span class="app-toast-text">{props.toast.text}</span>
      <Show when={props.toast.action}>
        {(action) => (
          <span class="app-toast-action">{action().label || "查看 →"}</span>
        )}
      </Show>
    </div>
  );
}

export default function App() {
  const currentIsTerminal = () => !!state.threads.find((thread) => thread.id === state.currentId)?.terminalThread;
  const [showSettings, setShowSettings] = createSignal(false);
  // 点 Starlink 胶囊直接落到 Starlink 设置页。
  const [settingsTab, setSettingsTab] = createSignal<SettingsTab | undefined>(undefined);
  const openSettings = (tab?: SettingsTab) => {
    setSettingsTab(tab);
    setShowSettings(true);
  };
  // 先决条件：三个场景都至少配置一个模型，否则启动即弹出不可关闭的新手引导（简易模式 / 手动模式）。
  // 用显式状态保存引导进度，避免简易模式写完场景模型后提前卸载后续的「安装 Chrome 扩展」提示页。
  const scenesMissing = () => !!state.settings && !scenesReady(state.settings.sceneModels);
  const [onboardingFlow, setOnboardingFlow] = createSignal<OnboardingStep | "manual" | null>(null);
  createEffect(
    () => scenesMissing(),
    (missing) => {
      if (missing && onboardingFlow() === null) {
        setOnboardingFlow("choose");
      }
    },
  );
  const [showAchievements, setShowAchievements] = createSignal(false);
  const [showUpdate, setShowUpdate] = createSignal(false);
  const [showInbox, setShowInbox] = createSignal(false);
  createEffect(
    () => state.view === "knowledge" && !state.settings?.knowledgeGraphEnabled,
    disabled => { if (disabled) setView("home"); },
  );
  // 侧栏开合跟着会话走：切走时记下、切回来恢复，不在会话之间串。
  createEffect(() => state.currentId, id => syncWorkspaceOpen(id));

  onSettled(() => {
    setShortcutRecordingActive(false);
    void initStore();
    initLayoutEvents();

    // Native global shortcut events also arrive while the WebView is unfocused/minimized.
    let disposed = false;
    const unlistens: Array<() => void> = [];
    const onGlobalShortcut = (event: string, handler: () => void) =>
      void listen(event, handler).then((remove) => {
        if (disposed) remove();
        else unlistens.push(remove);
      });
    onGlobalShortcut("session-shortcut:new-session", () => openNewSession(selectedChatText()));
    onGlobalShortcut("session-shortcut:open-unread", () => void openNextUnreadThread());
    // Butterfly 快捷入口：关闭当前会话并切换主区域。
    void listen<{ view: "knowledge" | "schedule" }>("nova:open-view", event => {
      const view = event.payload?.view;
      if (view !== "knowledge" && view !== "schedule") return;
      if (view === "knowledge" && !state.settings?.knowledgeGraphEnabled) return;
      closeThread();
      setView(view);
    })
      .then(remove => { if (disposed) remove(); else unlistens.push(remove); });
    return () => {
      disposed = true;
      for (const unlisten of unlistens) unlisten();
    };
  });

  // 「打开未读消息」在应用聚焦时的按键处理；全局注册（Rust 侧）覆盖最小化/失焦场景。
  mountSessionShortcuts({
    allowedActions: ["openUnread"],
    onOpenUnread: () => void openNextUnreadThread(),
  });

  // 空闲时后端请求更新（update:prompt）→ 自动弹出更新对话框，由用户选择是否现在更新。
  createEffect(() => state.updatePromptAt, at => {
    if (at > 0) setShowUpdate(true);
  });

  // 漫游召回的快照到达 → 自动弹出收件箱，用户直接选项目接收
  createEffect(() => state.inboxPromptAt, at => {
    if (at > 0) setShowInbox(true);
  });

  // 专属主题可见性守卫：若切换或清空 relayToken 后不再属于 No.000 / No.004，则自动回落至默认主题
  createEffect(() => state.settings?.relayToken, tok => {
    if (state.settings && !canAccessTheme(state.theme, tok)) {
      setTheme("ink-dark");
    }
  });

  // 同步移动端浏览器地址栏/状态栏 theme-color
  createEffect(() => state.theme, () => {
    if (typeof document === "undefined") return;
    queueMicrotask(() => {
      const bg = getComputedStyle(document.documentElement).getPropertyValue("--bg").trim();
      const meta = document.querySelector('meta[name="theme-color"]');
      if (meta && bg) meta.setAttribute("content", bg);
    });
  });

  const mobileViewTitle = () => {
    if (state.currentId) return "";
    if (state.view === "schedule") return "日程";
    if (state.view === "knowledge" || state.view === "jianpu") return "知识图谱";
    return "Nova";
  };

  return (
    <div class={{ app: true, "app-in-session": Boolean(state.currentId), "app-mobile": isMobileViewport(), "app-web": isWebStarlinkMode() }}>
      {/* 全局星野：整扇窗口一张画布，压在应用层之下，暗色主题才出银河 */}
      <SkyBackdrop />
      <ExclusiveChatMark token={state.settings?.relayToken || ""} />
      <TitleBar
        onOpenStarlinkSettings={() => openSettings("starlink")}
        mobileTitle={mobileViewTitle()}
        onMobileNewSession={() => openNewSession()}
      />
      <div class="app-body">
        <Sidebar
        onOpenSettings={() => openSettings()}
        onOpenAchievements={() => setShowAchievements(true)}
        onOpenUpdate={() => setShowUpdate(true)}
        onOpenInbox={() => setShowInbox(true)}
      />
      <Show
        when={state.currentId}
        fallback={
          <Show
            when={state.view === "schedule"}
            fallback={
              <Show when={state.view === "knowledge" && state.settings?.knowledgeGraphEnabled} fallback={
                <Show when={state.view === "jianpu"} fallback={<HomeView />}>
                  <Loading><JianpuView /></Loading>
                </Show>
              }>
                <Loading><KnowledgeGraphView /></Loading>
              </Show>
            }
          >
            <Loading><ScheduleView /></Loading>
          </Show>
        }
      >
        <Show
          when={currentIsTerminal()}
          fallback={<ChatView />}
        >
          <Show keyed when={state.currentId}>
            {(id) => (
              <Errored
                fallback={(error) => (
                  <main class="chat terminal-session-view">
                    <p role="alert" class="workspace-error">终端会话加载失败：{String(error())}</p>
                  </main>
                )}
              >
                <Loading fallback={<main class="chat terminal-session-view"><p role="status">正在加载终端…</p></main>}>
                  <TerminalSessionView threadId={id} />
                </Loading>
              </Errored>
            )}
          </Show>
        </Show>
      </Show>
      </div>
      <Show when={onboardingFlow() === "choose" || onboardingFlow() === "simple" || onboardingFlow() === "chrome"}>
        <OnboardingWizard
          step={onboardingFlow() as OnboardingStep}
          onStepChange={(step) => setOnboardingFlow(step)}
          onSelectManual={() => setOnboardingFlow("manual")}
          onFinish={() => setOnboardingFlow(null)}
        />
      </Show>
      <Show when={onboardingFlow() === "manual"}>
        <Show
          when={state.settings}
          fallback={<SettingsLoadingModal onClose={() => setOnboardingFlow(null)} />}
        >
          <SettingsModal
            onboarding
            onBackToModeChoice={() => setOnboardingFlow("choose")}
            onClose={() => setOnboardingFlow(null)}
          />
        </Show>
      </Show>
      <Show when={onboardingFlow() === null && showSettings()}>
        <Show
          when={state.settings}
          fallback={<SettingsLoadingModal onClose={() => setShowSettings(false)} />}
        >
          <SettingsModal onClose={() => setShowSettings(false)} initialTab={settingsTab()} onEnterSimpleMode={() => { setShowSettings(false); setOnboardingFlow("simple"); }} />
        </Show>
      </Show>
      <Show when={showAchievements()}>
        <AchievementsModal onClose={() => setShowAchievements(false)} />
      </Show>
      <Show when={showInbox()}>
        <ShareInboxModal onClose={() => setShowInbox(false)} />
      </Show>
      <RoamRequestModal />
      <RemoteDirPickerModal />
      <WebDialogHost />
      <UpdateModal show={showUpdate()} onClose={() => setShowUpdate(false)} />
      <SignatureSplash />
      <AppToast />
    </div>
  );
}
