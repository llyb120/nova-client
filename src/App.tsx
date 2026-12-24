import { trackVegaAvailability } from "./vegaAvailability";
import { createEffect, createMemo, createSignal, lazy, onSettled, Show, Loading } from "solid-js";
import { Portal } from "@solidjs/web";
import { listen } from "@tauri-apps/api/event";
import { effectsReady } from "./themeEffects";
import { SkyBackdrop } from "./components/SkyBackdrop";
import { ExclusiveChatMark } from "./components/ExclusiveChatMark";
import { RoamRequestModal } from "./components/RoamRequestModal";
import { OnboardingWizard, type OnboardingStep } from "./components/OnboardingWizard";
import { SettingsModal, type SettingsTab } from "./components/SettingsModal";
import { ShareInboxModal } from "./components/ShareInboxModal";
import { RemoteDirPickerModal } from "./components/RemoteDirPickerModal";
import { Sidebar } from "./components/Sidebar";
import { SignatureSplash } from "./components/SignatureSplash";
import { UpdateModal } from "./components/UpdateModal";
import { setTitlebarSide, useWindowDragRegion } from "./components/TitleBar";
import { SessionTabs } from "./components/SessionTabs";
import { SessionSearchModal } from "./components/SessionSearchModal";
import { PaneColumnsHost } from "./components/PaneColumnsHost";
import { GlobalRightDock, rightDockDocked } from "./components/GlobalRightDock";
import { HomeView } from "./components/HomeView";
import { BotPanel, MobileBotSwitch } from "./components/BotPanel";
import {
  available as botsAvailable,
  botId,
  collapsed as botCollapsed,
  panel as botPanelOpen,
  select as openBot,
  setCollapsed as setBotCollapsed,
  setPanel as setBotPanel,
} from "./bots/runtime";
import "./promptQueue";
import { initLayoutEvents } from "./layoutStore";
import { scenesReady } from "./types";
import { selectedChatText } from "./chatSelection";
import {
  closeThread,
  dismissToast,
  initStore,
  isSubagentThread,
  isPendingThreadId,
  openNextUnreadThread,
  setTheme,
  setView,
  showToast,
  state,
  toastPayloadSignal,
  type ToastPayload,
} from "./store";
import { canAccessTheme } from "./themes";
import { hostWindowTabs, hostWindowTabsNotice, isHostWindowThread } from "./starlink/windowTabs";
import { disconnectStarlink, pendingDirPick, resolveRemoteDirectoryPicker, starlinkStatus } from "./starlink/bridge";
import {
  claimAltAltTrigger,
  isShortcutCaptureActive,
  mountBrowserTabShortcuts,
  mountSessionShortcuts,
  setShortcutRecordingActive,
} from "./sessionShortcuts";
import {
  activeTabRootId,
  activateTab,
  allSessionsOpen,
  allSessionsInitialTab,
  allSessionsProjectFilter,
  closeAllSessionsModal,
  closeTab,
  focusedColumnId,
  openAllSessionsModal,
  openTabIds,
  openNewSessionInColumn,
  paneColumns,
  reopenLastClosedTab,
  switchTabByIndex,
  switchTabRelative,
  toggleAllSessionsModal,
} from "./sessionTabsStore";
import { WebDialogHost } from "./components/WebDialogHost";
import { IconChevron, IconMenu, IconPanelRight, IconPlus, IconSearch } from "./components/icons";
import { StageRail } from "./components/StageRail";
import { mobileTabMenu, setMobileTabMenu, isMobileViewport, mobileNavOpen, setMobileNavOpen } from "./responsive";
import { mobileDismiss, mountMobileBack } from "./starlink/mobileHistory";
import { pendingWebDialog, resolveWebDialog } from "./starlink/webFiles";
import { isWebStarlinkMode, openFreshStarlinkPage, starlinkPageVersion, starlinkVersionMismatch } from "./starlink/env";
import { setWorkspaceLayout, syncWorkspaceOpen } from "./workspaceLayout";
import { initWindowResizeGuard } from "./windowResize";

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

/** 全局轻提示：优先贴着焦点分屏的提示词输入框显示，找不到输入框退回底部居中。 */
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
    el.style.visibility = "hidden";
    requestAnimationFrame(() => {
      const activeBotComposer =
        document.activeElement?.closest(".bot-panel:not(.bot-collapsed)")?.querySelector(".bot-composer");
      const composer =
        activeBotComposer ??
        document.querySelector(".pane-column.is-focused .home-composer") ??
        document.querySelector(".pane-column.is-focused .composer") ??
        document.querySelector(".home-composer") ??
        document.querySelector(".composer") ??
        document.querySelector(".bot-panel.bot-focused:not(.bot-collapsed) .bot-composer");
      if (!el) return;
      if (composer) {
        const rect = composer.getBoundingClientRect();
        const gap = 10;
        el.style.bottom = "auto";
        el.classList.add("bubble");
        el.style.left = `${rect.left}px`;
        el.style.transform = "none";
        const above = rect.top - el.offsetHeight - gap;
        if (above >= 8) {
          el.style.top = `${above}px`;
        } else {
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

function FullScreenStageView(props: {
  hideBody?: boolean;
  onOpenStarlinkSettings: () => void;
}) {
  let barEl: HTMLElement | undefined;
  useWindowDragRegion(() => barEl);
  return (
    <div class="app-fullview-column">
      <header ref={barEl} class="pane-titlebar is-focused">
        <SessionTabs
          columnId={focusedColumnId()}
          columnIndex={0}
          columnCount={1}
          focused
          allColumns
          showGlobalTools
          showWindowControls
          onOpenStarlinkSettings={props.onOpenStarlinkSettings}
        />
      </header>
      <div class="app-fullview-body">
        <Show when={!props.hideBody}>
          <Show
            when={state.view === "home"}
            fallback={
              <Show
                when={state.view === "schedule"}
                fallback={
                  <Show
                    when={state.view === "knowledge" && state.settings?.knowledgeGraphEnabled}
                    fallback={<Loading><JianpuView /></Loading>}
                  >
                    <Loading><KnowledgeGraphView /></Loading>
                  </Show>
                }
              >
                <Loading><ScheduleView /></Loading>
              </Show>
            }
          >
            <HomeView />
          </Show>
        </Show>
      </div>
    </div>
  );
}

function MobileBar() {
  const showOpenTabs = () => !!hostWindowTabs() || openTabIds().length > 0;
  const current = createMemo(() => state.threads.find(t => t.id === state.currentId));
  const canOpenWorkspace = () => state.view === "home" && !!state.currentId && !isPendingThreadId(state.currentId)
    && !isSubagentThread(state.currentId) && current()?.roamingRole !== "guest";
  const title = () => {
    if (state.view === "home" && state.currentId) return current()?.title || "会话";
    if (state.view === "schedule") return "日程";
    if (state.view !== "home") return "知识图谱";
    return "Nova";
  };
  const connection = () => starlinkStatus().state === "connected"
    ? starlinkStatus().hostName || "Starlink"
    : "正在重连…";
  return (
    <header class="mobile-bar">
      <MobileBotSwitch />
      <button type="button" aria-label="打开导航" aria-expanded={mobileNavOpen() ? "true" : "false"}
        onClick={() => setMobileNavOpen(true)}><IconMenu size={19} /></button>
      <button type="button" class="mobile-current" aria-label={showOpenTabs() ? "已打开标签" : "全部会话"}
        aria-describedby="mobile-tab-title" aria-haspopup="dialog" onClick={() => openAllSessionsModal(showOpenTabs() ? "open" : "all")}>
        <span class="mobile-title"><strong id="mobile-tab-title">{title()}</strong><IconChevron size={15} open /></span>
        <small role="status">
          <i class={`starlink-dot ${starlinkStatus().state}`} />
          <Show when={showOpenTabs()}>{hostWindowTabsNotice() || `${openTabIds().length} 个标签`} · </Show>{connection()}
        </small>
      </button>
      <Show keyed when={state.view === "home" && state.currentId}>
        {id => <StageRail threadId={id} columnId={focusedColumnId()} mobile />}
      </Show>
      <button type="button" aria-label="搜索会话" onClick={() => openAllSessionsModal("all")}><IconSearch size={18} /></button>
      <Show when={canOpenWorkspace()}>
        <button type="button" aria-label="打开工作区" onClick={() => {
          if (botPanelOpen() && !botCollapsed()) setBotCollapsed(true);
          setWorkspaceLayout({ open: true });
        }}>
          <IconPanelRight size={18} />
        </button>
      </Show>
      <button type="button" aria-label="新建会话" onClick={() => {
        setBotPanel(false);
        openNewSessionInColumn(focusedColumnId());
      }}><IconPlus size={21} /></button>
    </header>
  );
}

export default function App() {
  let leftBrandEl: HTMLDivElement | undefined;
  useWindowDragRegion(() => leftBrandEl);

  if (isWebStarlinkMode()) {
    createEffect(() => starlinkStatus().hostVersion, version => {
      if (starlinkVersionMismatch(version)) {
        showToast(`网页 ${starlinkPageVersion}，目标机 ${version}`, 15000, {
          label: "另开网页",
          onClick: openFreshStarlinkPage,
        });
      }
    });
  }

  const [showSettings, setShowSettings] = createSignal(false);
  const [settingsTab, setSettingsTab] = createSignal<SettingsTab | undefined>(undefined);
  const openSettings = (tab?: SettingsTab) => {
    setSettingsTab(tab);
    setShowSettings(true);
  };
  const scenesMissing = () => !!state.settings && !scenesReady(state.settings.sceneModels);
  const [onboardingFlow, setOnboardingFlow] = createSignal<OnboardingStep | "manual" | null>(null);
  createEffect(
    () => scenesMissing(),
    (missing) => {
      if (missing && onboardingFlow() === null) {
        setOnboardingFlow("choose");
      } else if (!missing && onboardingFlow() === "choose") {
        setOnboardingFlow(null);
      }
    },
  );
  const [showUpdate, setShowUpdate] = createSignal(false);
  const [showInbox, setShowInbox] = createSignal(false);
  let dismissMobileWorkspace: (() => void) | undefined;
  if (isWebStarlinkMode()) mountMobileBack(
    () => {
      const id = state.view === "home" && !isPendingThreadId(state.currentId) ? state.currentId : null;
      return { target: starlinkStatus().targetId, view: state.view, id, mirrored: !!id && isHostWindowThread(id) };
    },
    () => {
      const dialog = pendingWebDialog();
      if (dialog) return { dismiss: () => resolveWebDialog(dialog.kind === "message") };
      if (pendingDirPick()) return { dismiss: () => resolveRemoteDirectoryPicker(null) };
      const picker = mobileDismiss("popup");
      if (picker) return { dismiss: picker };
      if (showUpdate()) return { dismiss: () => setShowUpdate(false) };
      if (mobileTabMenu()) return { dismiss: () => setMobileTabMenu(null) };
      if (allSessionsOpen()) {
        const tab = allSessionsInitialTab(), filter = allSessionsProjectFilter();
        return { dismiss: closeAllSessionsModal, reopen: () => openAllSessionsModal(tab, filter) };
      }
      if (showSettings()) return { dismiss: () => setShowSettings(false) };
      if (showInbox()) return { dismiss: () => setShowInbox(false) };
      if (mobileNavOpen()) return { dismiss: () => setMobileNavOpen(false), reopen: () => setMobileNavOpen(true) };
      if (rightDockDocked() && dismissMobileWorkspace) return { dismiss: dismissMobileWorkspace };
      const content = mobileDismiss("content");
      if (content) return { dismiss: content };
    },
    route => {
      if (!route.id) return true;
      const thread = state.threads.find(t => t.id === route.id);
      return !!thread && (!(route.mirrored || thread.terminalThread) || isHostWindowThread(route.id));
    },
    route => {
      if (route.id) void activateTab(route.id, { exactThread: true, viewOnly: true }).catch(error => showToast(String(error)));
      else {
        setView(route.view);
        if (route.view === "home" && state.currentId) closeThread();
      }
    },
  );
  createEffect(
    () => state.view === "knowledge" && !state.settings?.knowledgeGraphEnabled,
    disabled => { if (disabled) setView("home"); },
  );

  // 侧栏开合同步：单列按会话记忆；多分屏模式下保持开合稳定、仅跟随焦点列切换内容（零抖动）。
  createEffect(
    () => [state.currentId, paneColumns().length > 1] as const,
    ([id, multiPane]) => syncWorkspaceOpen(id, multiPane),
  );

  const inAnySession = createMemo(() =>
    state.view === "home" && Boolean(state.currentId),
  );

  trackVegaAvailability();
  onSettled(() => {
    setShortcutRecordingActive(false);
    void initStore();
    initLayoutEvents();
    const disposeWindowResizeGuard = initWindowResizeGuard();

    let disposed = false;
    const unlistens: Array<() => void> = [];
    const onGlobalShortcut = <T = unknown>(event: string, handler: (payload: T) => void) =>
      void listen<T>(event, (ev) => handler(ev.payload)).then((remove) => {
        if (disposed) remove();
        else unlistens.push(remove);
      });
    onGlobalShortcut("session-shortcut:new-session", () => {
      setBotPanel(false);
      openNewSessionInColumn(focusedColumnId(), selectedChatText());
    });
    onGlobalShortcut("session-shortcut:open-unread", () => void openNextUnreadThread());
    onGlobalShortcut<{ toggle?: boolean } | null>("session-shortcut:open-search", (payload) => {
      if (payload?.toggle) {
        if (isShortcutCaptureActive()) return;
        if (!claimAltAltTrigger("native")) return;
        toggleAllSessionsModal("all");
        return;
      }
      claimAltAltTrigger("native");
      openAllSessionsModal("all");
    });
    return () => {
      disposeWindowResizeGuard();
      disposed = true;
      for (const unlisten of unlistens) unlisten();
    };
  });

  // 仅保留既有快捷键，全部作用于当前焦点分屏（不新增任何快捷键）。
  mountSessionShortcuts({
    allowedActions: ["openUnread"],
    onOpenUnread: () => void openNextUnreadThread(),
  });

  mountBrowserTabShortcuts({
    onNewSession: () => {
      setBotPanel(false);
      openNewSessionInColumn(focusedColumnId(), selectedChatText());
    },
    onCloseTab: () => {
      if (!state.currentId) return;
      const rootId = activeTabRootId(focusedColumnId());
      if (rootId) void closeTab(rootId, { columnId: focusedColumnId() });
    },
    onReopenClosedTab: () => void reopenLastClosedTab(focusedColumnId()),
    onNextTab: () => void switchTabRelative(1, focusedColumnId()),
    onPrevTab: () => void switchTabRelative(-1, focusedColumnId()),
    onOpenAllSessions: () => toggleAllSessionsModal("all"),
    onOpenProjects: () => toggleAllSessionsModal("all"),
    onSwitchTabIndex: (index) => void switchTabByIndex(index, focusedColumnId()),
  });

  createEffect(() => state.updatePromptAt, at => {
    if (at > 0) setShowUpdate(true);
  });

  createEffect(() => state.inboxPromptAt, at => {
    if (at > 0) setShowInbox(true);
  });

  createEffect(() => state.settings?.relayToken, tok => {
    if (state.settings && !canAccessTheme(state.theme, tok)) {
      setTheme("ink-dark");
    }
  });

  // 新会话页（!state.currentId）与日程/知识图谱永远保持全屏单视图，不进入分屏。
  const showSplitWorkbench = () => state.view === "home" && Boolean(state.currentId);
  // Bot 与首页（及无会话工具视图）绝不同屏：仅在有活动会话时才与聊天分屏，否则独占主舞台。
  const botFullStage = () => botsAvailable() && botPanelOpen() && !botCollapsed() && !showSplitWorkbench();

  return (
    <div
      class={{
        app: true,
        "app-in-session": inAnySession() || botFullStage(),
        "app-multi-pane": showSplitWorkbench() && paneColumns().length > 1,
        "app-bot-full": botFullStage(),
      }}
    >
      {/* 全局星野：整扇窗口一张画布，压在应用层之下，暗色主题才出银河 */}
      <Show when={effectsReady()}><SkyBackdrop atlas={state.view === "home" && !state.currentId && !botFullStage()} /></Show>
      <ExclusiveChatMark token={state.settings?.relayToken || ""} />

      <Show when={isWebStarlinkMode()}><Portal><WebDialogHost /></Portal></Show>
      <Show when={isMobileViewport() && !rightDockDocked()}><MobileBar /></Show>
      <div class="app-workbench">
        {/* 左侧 52px 贯通窄轨：顶部 44px 承接 Nova 图标 + 下方 Sidebar */}
        <Show when={mobileNavOpen()}>
          <button class="mobile-scrim" type="button" aria-label="收起导航" onClick={() => setMobileNavOpen(false)} />
        </Show>
        <div class={["app-left-shell", { "mobile-open": mobileNavOpen() }]}
          onClick={(e) => {
            if (mobileNavOpen() && e.target instanceof Element && e.target.closest("button")) setMobileNavOpen(false);
          }}>
          <Show when={isMobileViewport()}>
            <button type="button" class="mobile-host" onClick={() => openSettings("starlink")}>
              <i class={`starlink-dot ${starlinkStatus().state}`} />
              <span>{starlinkStatus().hostName || "Starlink"}<small>连接详情与断开</small></span>
            </button>
          </Show>
          <div
            ref={(el) => {
              leftBrandEl = el;
              setTitlebarSide(el);
            }}
            class="titlebar-side rail-aligned"
          />
          <Sidebar
            onOpenSettings={openSettings}
            onOpenUpdate={() => setShowUpdate(true)}
            onOpenInbox={() => setShowInbox(true)}
          />
        </div>

        <BotPanel fullStage={botFullStage()} />
        {/* 主工作区：自 TitleBar 顶部开始竖向分列，新会话页与工具视图永远全屏 */}
        <div class="app-main-stage">
          <Show
            when={showSplitWorkbench()}
            fallback={<FullScreenStageView hideBody={botFullStage()} onOpenStarlinkSettings={() => openSettings("starlink")} />}
          >
            <PaneColumnsHost
              rightDockOpen={rightDockDocked()}
              onOpenStarlinkSettings={() => openSettings("starlink")}
            />
          </Show>
        </div>

        {/* 全窗唯一右侧侧边栏：实时跟随当前焦点分屏（普通聊天 / CLI 均支持） */}
        <Show when={showSplitWorkbench()}>
          <GlobalRightDock onBackReady={dismiss => { dismissMobileWorkspace = dismiss; }} onOpenStarlinkSettings={() => openSettings("starlink")} />
        </Show>
      </div>

      {/* 全部会话管理器 / 全局搜索弹窗 (Ctrl+K)，全窗仅挂载一份 */}
      <Show when={allSessionsOpen()}>
        <Portal>
          <SessionSearchModal
            onOpen={async (id) => {
              if (isMobileViewport()) setBotPanel(false);
              await activateTab(id, { exactThread: true, userSelection: true });
            }}
            onClose={closeAllSessionsModal}
          />
        </Portal>
      </Show>

      <Show when={(onboardingFlow() === "choose" && !botPanelOpen()) || onboardingFlow() === "simple" || onboardingFlow() === "chrome"}>
        <OnboardingWizard
          step={onboardingFlow() as OnboardingStep}
          onStepChange={(step) => setOnboardingFlow(step)}
          onSelectManual={() => setOnboardingFlow("manual")}
          onOpenBots={botsAvailable() ? () => openBot(botId()) : undefined}
          onFinish={() => setOnboardingFlow(null)}
        />
      </Show>
      <Show when={onboardingFlow() === "manual"}>
        <Show
          when={state.settings}
          fallback={<SettingsLoadingModal onClose={() => setOnboardingFlow("choose")} />}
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
          <SettingsModal
            onClose={() => setShowSettings(false)}
            initialTab={settingsTab()}
            onEnterSimpleMode={() => { setShowSettings(false); setOnboardingFlow("simple"); }}
          />
        </Show>
      </Show>
      <Show when={showInbox()}>
        <ShareInboxModal onClose={() => setShowInbox(false)} />
      </Show>
      <RoamRequestModal />
      <RemoteDirPickerModal />
      <UpdateModal show={showUpdate()} onClose={() => setShowUpdate(false)} />
      <SignatureSplash />
      <AppToast />
    </div>
  );
}
