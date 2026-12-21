import { BotRail } from "./BotPanel";
import { setPanel as setBotPanel } from "../bots/runtime";
import { getVersion } from "@tauri-apps/api/app";
import { createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { allSessionsOpen, toggleAllSessionsModal } from "../sessionTabsStore";
import {
  checkAndStageUpdate,
  closeThread,
  openNewSession,
  setView,
  state,
} from "../store";
import {
  IconBell,
  IconBroadcast,
  IconCalendar,
  IconClue,
  IconDownload,
  IconGear,
  IconNovaMark,
  IconPlus,
  IconPrism,
  IconSearch,
} from "./icons";
import { titlebarSide } from "./TitleBar";

export function Sidebar(props: {
  onOpenSettings: (tab?: "appearance") => void;
  onOpenUpdate: () => void;
  onOpenInbox: () => void;
}) {
  const [version, setVersion] = createSignal("");
  let updateCheckTimer: number | undefined;
  let updateCheckClick = 0;

  onSettled(() => { void getVersion().then(setVersion); });
  onCleanup(() => {
    updateCheckClick += 1;
    if (updateCheckTimer !== undefined) window.clearTimeout(updateCheckTimer);
  });

  const checkUpdateSilently = () => {
    const click = ++updateCheckClick;
    if (updateCheckTimer !== undefined) window.clearTimeout(updateCheckTimer);
    updateCheckTimer = window.setTimeout(() => {
      updateCheckTimer = undefined;
      if (click !== updateCheckClick) return;
      void checkAndStageUpdate().catch(() => {});
    }, 300);
  };

  // ===== 团队在线状态 =====
  const myToken = () => state.settings?.relayToken ?? "";
  const onlinePeers = createMemo(() => {
    const me = myToken();
    return [...state.peers.filter((p) => p.online)].sort(
      (a, b) => (a.token === me ? -1 : b.token === me ? 1 : 0),
    );
  });
  const onlineCount = createMemo(() => onlinePeers().length);

  // ===== 主视图切换 =====
  const goHome = () => {
    setBotPanel(false);
    openNewSession();
  };
  const switchView = (view: typeof state.view) => {
    setBotPanel(false);
    setView(view);
    closeThread();
  };

  return (
    <div class="sidebar-shell rail-only">
      {/* 标题栏左上角 52px：仅放置 Nova 图标（悬停可看版本号、检查更新及团队在线成员） */}
      <Show when={titlebarSide()} keyed>
        {(mount) => (
          <Portal mount={mount}>
            <div class="rail-brand-wrap">
              <button
                type="button"
                class="rail-brand-btn"
                title={version() ? `Nova v${version()} · 点击返回首页` : "Nova"}
                aria-label="Nova 主页"
                onClick={goHome}
              >
                <IconNovaMark size={19} class="brand-icon" />
                <Show when={state.relay.enabled && state.relay.connected}>
                  <span class="rail-brand-online-dot" aria-hidden="true" />
                </Show>
              </button>
              <div class="rail-brand-pop">
                <div class="rail-brand-pop-head">
                  <strong>Nova</strong>
                  <Show when={version()}>
                    <button
                      type="button"
                      class="rail-brand-version-btn"
                      title="点击静默检查更新"
                      onClick={checkUpdateSilently}
                    >
                      v{version()}
                    </button>
                  </Show>
                </div>
                <Show when={state.relay.enabled}>
                  <div class="rail-brand-pop-section">
                    <div class="rail-brand-pop-sub">
                      <IconBroadcast size={12} />
                      {state.relay.connected ? `本群组在线 · ${onlineCount()} 人` : "团队中转站未连接"}
                    </div>
                    <Show when={state.relay.connected && onlinePeers().length > 0}>
                      <div class="rail-brand-peers">
                        <For each={onlinePeers()}>
                          {(p) => {
                            const pv = () => (p.token === myToken() ? version() || p.version : p.version)?.trim();
                            return (
                              <div class="relay-pop-peer" title={p.name}>
                                <span class="relay-pop-dot" />
                                <span class="relay-pop-name">{p.name}</span>
                                <Show when={p.token === myToken()}>
                                  <span class="relay-pop-me">我</span>
                                </Show>
                                <span class="relay-pop-version">{pv() ? `v${pv()}` : "未上报"}</span>
                              </div>
                            );
                          }}
                        </For>
                      </div>
                    </Show>
                  </div>
                </Show>
              </div>
            </div>
          </Portal>
        )}
      </Show>

      {/* ===== 左侧 52px 窄图标轨道 ===== */}
      <nav class="sidebar-rail" aria-label="快捷导航">
        {/* 组 1：新建会话、搜索与全部会话 */}
        <div class="sidebar-rail-group">
          <button
            type="button"
            class="rail-btn"
            title="新建会话 (Ctrl+T)"
            aria-label="新建会话"
            onClick={goHome}
          >
            <IconPlus size={18} />
          </button>

          <button
            type="button"
            class={["rail-btn", { active: allSessionsOpen() }]}
            title="搜索与全部会话 (Ctrl+K / Ctrl+P / 全局 Alt+Alt)"
            aria-label="搜索全部会话"
            aria-expanded={allSessionsOpen() ? "true" : "false"}
            onClick={() => toggleAllSessionsModal("all")}
          >
            <IconSearch size={18} />
          </button>
        </div>

        <div class="sidebar-rail-divider" aria-hidden="true" />

        {/* 组 2：中部视图（日程、知识图谱） */}
        <div class="sidebar-rail-group">
          <button
            type="button"
            class={["rail-btn", { active: !state.currentId && state.view === "schedule" }]}
            title="日程表"
            aria-label="日程表"
            onClick={() => switchView("schedule")}
          >
            <IconCalendar size={18} />
          </button>

          <Show when={state.settings?.knowledgeGraphEnabled}>
            <button
              type="button"
              class={["rail-btn", { active: !state.currentId && (state.view === "knowledge" || state.view === "jianpu") }]}
              title="知识图谱"
              aria-label="知识图谱"
              onClick={() => switchView("knowledge")}
            >
              <IconClue size={18} />
            </button>
          </Show>
        </div>

        <BotRail />
        <div class="sidebar-rail-spacer" />
        <div class="sidebar-rail-divider" aria-hidden="true" />

        {/* 组 3：底部工具（收件箱、更新、外观、设置） */}
        <div class="sidebar-rail-group">
          <Show when={state.inbox.length > 0 || state.relay.enabled}>
            <button
              type="button"
              class="rail-btn"
              title={state.inbox.length > 0 ? `收件箱（${state.inbox.length} 条未处理）` : "收件箱"}
              aria-label="收件箱"
              onClick={() => props.onOpenInbox()}
            >
              <IconBell size={18} />
              <Show when={state.inbox.length > 0}>
                <span class="sidebar-rail-dot" />
              </Show>
            </button>
          </Show>

          <Show when={state.update?.staged || state.updateStaging}>
            <button
              type="button"
              class="rail-btn"
              title={state.updateStaging ? "正在下载新版本…" : "版本更新已就绪"}
              aria-label="版本更新"
              onClick={() => props.onOpenUpdate()}
            >
              <Show when={state.updateStaging} fallback={<IconDownload size={18} />}>
                <span class="spinner small" />
              </Show>
            </button>
          </Show>

          <button
            type="button"
            class="rail-btn"
            title="外观"
            aria-label="外观"
            onClick={() => props.onOpenSettings("appearance")}
          >
            <IconPrism size={18} />
          </button>

          <button
            type="button"
            class="rail-btn"
            title="设置"
            aria-label="设置"
            onClick={() => props.onOpenSettings()}
          >
            <IconGear size={18} />
          </button>
        </div>
      </nav>
    </div>
  );
}
