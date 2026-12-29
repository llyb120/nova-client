import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { enabledAgentKinds, ensureModelOptions, modelChoices, refreshThreads, showToast, state } from "../store";
import { newBrowserUuid as uuid } from "../browserUuid";
import { Markdown } from "./Markdown";
import { seriesForTheme } from "../themes";
import { teamFor, teams } from "./shinjuku/teams";
import type { SessionInput, SessionProfile } from "../newSession";
import { activateTab } from "../sessionTabsStore";
import { resolveUserScrollStick } from "../scrollStick";
import { memoryKinds, type Kind, type Memory } from "../bots/memory";

import {
  available, botId, bots, cancelQueuedTask, change, closeBotPane, collapsed, createBot, prepareBotCreate, cancelBotCreate, creatingPane, directory,
  focusBot, getBotLive, getBotView, lastUsedBot, lastUsedBotId, localBots, localDirectoryReady, storedUserLine,
  localUnread, loadLocalHistory, markFollowUp, mattersOpen, notifyError, openBotIds, openCreateBotPane, panel, reconcileLastUsedBotWithDirectory,
  rehydrateLastUsedBotId, rehydrateMattersOpen, removeBot, clearRestoredApprovals, respondBotApproval, restoreApproval, saveBot, select,
  send, setBotId, setCollapsed, setCreatingPane, setMattersOpen, setPanel, stopBotTurn, sync, toggleBotPane, watchBots, watchRemote,
} from "../bots/runtime";
import { MobileChatSheet } from "./MobileChatSheet";
import { PermissionCard } from "./PermissionCard";
import {
  ask, clearViewer, detail, indexNotice, loaded, drafts, loadOlder, notice, olderTasks, outdatedHost,
  pairedBotTarget, readyToWrite, refreshDirectory, retainedTarget, retainTarget, suspendViewer,
  remoteIndexSession, remoteSession, unreadLines, waiting, remoteCreateSupported, legacyBotCreate,
} from "../bots/viewer";
import { isMobileViewport, mobileNavOpen } from "../responsive";
import { useMobileDismiss } from "../starlink/mobileHistory";
import { matching, type memoryPage, type View } from "../bots/exchange";
import {
  active, followUpReasonLabels, latestMatterTask, matterActivityTime, missingRecord, normalizeFollowUps, phases, queued, sensitive, taskActivityTime, taskMatter, unfinished, workMatters, workStatusLabel,
  type AskForm, type BotBrainConfig, type BrainMode, type ChatLine, type MatterFollowUp, type ReplyTarget, type Task,
} from "../bots/conversation";
import { formatMatterFullTime, formatMatterTime, formatTimelineTime, matterDateBucket } from "../bots/matterTime";
import { createImageAttachments, ImageAttachmentStrip } from "./ImageAttachmentStrip";
import {
  IconAlertCircle, IconChat, IconCheck, IconChevronLeft, IconClock, IconFolder, IconPanelRight, IconPlus, IconSend, IconStop, IconX,
} from "./icons";
import "./BotPanel.css";
import "./BotThemes.css";

// Ephemeral in-memory image preview cache (never persisted to SQLite).
const sentImagePreviews = new Map<string, string[]>();

function botNeedsAttention(id: string) {
  const b = getBotView(id);
  if (!b) return false;
  if (b.brainThreadId && (waiting().includes(b.brainThreadId) || state.permissions.some(p => p.threadId === b.brainThreadId))) {
    return true;
  }
  if (openQuestions(b).length > 0) return true;
  return b.tasks.some(t =>
    (t.phase === "waiting" && !t.answeredBy && !t.questionSkipped)
    || (t.attention && t.attention !== "已排队")
    || waiting().includes(t.id)
    || state.permissions.some(p => p.threadId === t.id));
}

function botHasRunning(id: string) {
  const b = getBotView(id);
  return !!b?.pending || !!b?.inbox?.length || !!b?.tasks.some(unfinished);
}

export function MobileBotSwitch() {
  const [switcherOpen, setSwitcherOpen] = createSignal(false);
  const current = createMemo(() => available() ? lastUsedBot() : undefined);
  const inBotPanel = () => available() && panel() && !collapsed();
  createEffect(
    () => [isMobileViewport(), available() || outdatedHost()] as const,
    ([mobile, enabled]) => {
      if (!mobile || !enabled) setSwitcherOpen(false);
    },
  );
  const hasAttention = () => {
    if (!available()) return false;
    const target = current();
    if (target) return botNeedsAttention(target.id);
    return localBots()
      ? bots().some(b => botNeedsAttention(b.id))
      : (waiting().length > 0 || (!!detail() && botNeedsAttention(detail()!.id)));
  };
  const hasRunning = () => {
    if (!available()) return false;
    const target = current();
    return target ? !botNeedsAttention(target.id) && botHasRunning(target.id) : false;
  };
  const activeSelectedId = () => (!creatingPane() && openBotIds()[0]) || "";
  const statusSuffix = () => (hasAttention() ? " · 需要关注" : hasRunning() ? " · 运行中" : "");
  const buttonLabel = () => {
    if (!available()) return "打开个人 Bot";
    const target = current();
    if (inBotPanel()) return target ? `切换 Bot（当前：${target.name}${statusSuffix()}）` : "切换 Bot";
    return target ? `进入最近 Bot：${target.name}${statusSuffix()}` : "打开个人 Bot";
  };
  let pressTimer: number | undefined;
  let clearLongPressTimer: number | undefined;
  let longPressed = false;
  let pressStartX = 0;
  let pressStartY = 0;
  const cancelPressTimer = () => {
    if (pressTimer !== undefined) {
      window.clearTimeout(pressTimer);
      pressTimer = undefined;
    }
  };
  const finishPress = () => {
    cancelPressTimer();
    if (longPressed) {
      window.clearTimeout(clearLongPressTimer);
      clearLongPressTimer = window.setTimeout(() => {
        longPressed = false;
      }, 400);
    }
  };
  onCleanup(() => {
    cancelPressTimer();
    window.clearTimeout(clearLongPressTimer);
  });
  const handlePointerDown = (e: PointerEvent) => {
    window.clearTimeout(clearLongPressTimer);
    longPressed = false;
    cancelPressTimer();
    if (e.pointerType === "mouse") return;
    pressStartX = e.clientX;
    pressStartY = e.clientY;
    pressTimer = window.setTimeout(() => {
      pressTimer = undefined;
      longPressed = true;
      showToast(buttonLabel(), 2200);
    }, 480);
  };
  const handlePointerMove = (e: PointerEvent) => {
    if (pressTimer !== undefined && Math.hypot(e.clientX - pressStartX, e.clientY - pressStartY) > 10) {
      cancelPressTimer();
    }
  };
  const handleContextMenu = (e: MouseEvent) => {
    if (longPressed || pressTimer !== undefined) {
      cancelPressTimer();
      e.preventDefault();
      if (!longPressed) {
        longPressed = true;
        showToast(buttonLabel(), 2200);
      }
    }
  };
  const handleClick = () => {
    if (longPressed) {
      window.clearTimeout(clearLongPressTimer);
      longPressed = false;
      return;
    }
    if (!available()) {
      if (outdatedHost()) notifyError("请升级目标机 Nova，再从版本提示另开网页创建 Bot。");
      return;
    }
    if (inBotPanel()) {
      if (remoteIndexSession()) void refreshDirectory();
      setSwitcherOpen(true);
      return;
    }
    const target = current();
    if (remoteIndexSession()) void refreshDirectory();
    if (target) {
      select(target.id);
    } else if (collapsed() && openBotIds().length) {
      setCollapsed(false);
    } else {
      select(lastUsedBotId() || botId() || "");
    }
  };

  return (
    <Show when={available() || outdatedHost()}>
      <button
        type="button"
        class={["mobile-bot-btn", { "is-active": inBotPanel() }]}
        aria-label={buttonLabel()}
        aria-haspopup={inBotPanel() ? "dialog" : undefined}
        aria-expanded={inBotPanel() ? (switcherOpen() ? "true" : "false") : undefined}
        title={buttonLabel()}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={finishPress}
        onPointerCancel={finishPress}
        onContextMenu={handleContextMenu}
        onClick={handleClick}
      >
        <span class={["mobile-bot-avatar", { "is-empty": !current() }]} aria-hidden="true">
          <Show when={current()} fallback={<IconChat size={15} />}>
            {target => <>{Array.from(target().name.trim())[0] || "B"}</>}
          </Show>
          <Show when={hasAttention()}>
            <span class="mobile-bot-dot is-attention" aria-hidden="true" />
          </Show>
          <Show when={!hasAttention() && hasRunning()}>
            <span class="mobile-bot-dot is-running" aria-hidden="true" />
          </Show>
        </span>
      </button>

      <Show when={switcherOpen()}>
        <MobileChatSheet title="切换 Bot" onClose={() => setSwitcherOpen(false)}>
          <div class="mobile-bot-sheet" role="group" aria-label="Bot 切换列表">
            <For each={directory()} fallback={
              <p class="mobile-tab-note">当前还没有已创建的个人 Bot。</p>
            }>{item => {
              const isCurrent = () => activeSelectedId() === item.id;
              const needsAttention = () => botNeedsAttention(item.id);
              const running = () => !needsAttention() && botHasRunning(item.id);
              return (
                <button
                  type="button"
                  class={["mobile-bot-option", { active: isCurrent() }]}
                  aria-current={isCurrent() ? "true" : undefined}
                  onClick={() => {
                    setSwitcherOpen(false);
                    select(item.id);
                  }}
                >
                  <span class="mobile-bot-avatar" aria-hidden="true">
                    {Array.from(item.name)[0] || "B"}
                    <Show when={needsAttention()}>
                      <span class="mobile-bot-dot is-attention" aria-hidden="true" />
                    </Show>
                    <Show when={running()}>
                      <span class="mobile-bot-dot is-running" aria-hidden="true" />
                    </Show>
                  </span>
                  <span class="mobile-bot-option-body">
                    <strong>{item.name}</strong>
                    <small>
                      {needsAttention()
                        ? "需要关注"
                        : running()
                          ? "运行中"
                          : isCurrent()
                            ? "当前使用"
                            : "点击进入会话"}
                    </small>
                  </span>
                  <Show when={isCurrent()}>
                    <IconCheck size={16} />
                  </Show>
                </button>
              );
            }}</For>

            <div class="mobile-bot-sheet-actions">
              <button
                type="button"
                class="mobile-bot-option is-action"
                onClick={() => {
                  setSwitcherOpen(false);
                  openCreateBotPane();
                }}
              >
                <span class="mobile-bot-avatar is-empty" aria-hidden="true"><IconPlus size={15} /></span>
                <span class="mobile-bot-option-body">
                  <strong>创建个人 Bot</strong>
                  <small>新建一个独立记忆与任务链的个人 Bot</small>
                </span>
              </button>
              <Show when={indexNotice()}>
                <button
                  type="button"
                  class="mobile-bot-option is-action"
                  onClick={() => void refreshDirectory()}
                >
                  <span class="mobile-bot-avatar is-empty" aria-hidden="true">↻</span>
                  <span class="mobile-bot-option-body">
                    <strong>重新读取 Bot 列表</strong>
                    <small>{indexNotice()}</small>
                  </span>
                </button>
              </Show>
              <Show when={inBotPanel()}>
                <button
                  type="button"
                  class="mobile-bot-option is-action"
                  onClick={() => {
                    setSwitcherOpen(false);
                    setPanel(false);
                  }}
                >
                  <span class="mobile-bot-avatar is-empty" aria-hidden="true"><IconChevronLeft size={15} /></span>
                  <span class="mobile-bot-option-body">
                    <strong>返回会话视图</strong>
                    <small>收起 Bot 面板回到当前页面</small>
                  </span>
                </button>
              </Show>
            </div>
          </div>
        </MobileChatSheet>
      </Show>
    </Show>
  );
}

export function BotRail() {
  const attention = () => localBots()
    ? bots().some(b => botNeedsAttention(b.id))
    : (waiting().length > 0 || (!!detail() && botNeedsAttention(detail()!.id)));
  createEffect(mobileNavOpen, open => { if (open) void refreshDirectory(); });
  return <Show when={available()} fallback={
    <Show when={outdatedHost()}>
      <button class="rail-btn" aria-label="个人 Bot" title="目标机版本较旧"
        onClick={() => notifyError("请升级目标机 Nova，再从版本提示另开网页创建 Bot。")}><IconChat size={18} /></button>
    </Show>
  }>
    <div class="sidebar-rail-divider bot-rail-divider" aria-hidden="true" />
    <div class="sidebar-rail-group bot-rail" role="group" aria-label="Bot 快捷入口">
      <Show when={!directory().length && (localBots() ? localDirectoryReady() : loaded() || !remoteIndexSession())}>
        <button class={["rail-btn", { active: panel() && !collapsed() }]} aria-label="个人 Bot" title="个人 Bot"
          onClick={() => {
            if (collapsed()) { setCollapsed(false); return; }
            select(botId() || directory()[0]?.id || "");
          }}>
          <IconChat size={18} />
          <Show when={attention()}><span class="sidebar-rail-dot" /></Show>
        </button>
      </Show>
      <For each={directory()}>{bot =>
        <button
          class={["rail-btn", "bot-rail-avatar", { active: openBotIds().includes(bot.id) && !collapsed() }]}
          title={bot.name + (openBotIds().includes(bot.id) ? "（点击关闭分屏）" : "（点击打开分屏）")}
          aria-label={"选择 " + bot.name}
          data-mobile-label={bot.name}
          onClick={() => toggleBotPane(bot.id)}
        >
          <span class="bot-rail-glyph" aria-hidden="true">{Array.from(bot.name)[0]}</span>
          <Show when={botNeedsAttention(bot.id)}>
            <span class="sidebar-rail-dot" aria-hidden="true" />
          </Show>
          <Show when={!botNeedsAttention(bot.id) && botHasRunning(bot.id)}>
            <span class="bot-rail-running-dot" aria-hidden="true" />
          </Show>
        </button>
      }</For>
      <Show when={directory().length}>
        <button type="button" class="rail-btn" aria-label="新建个人 Bot" title="新建个人 Bot" onClick={openCreateBotPane}><IconPlus size={16} /></button>
      </Show>
      <Show when={indexNotice()}>
        <button type="button" class="rail-btn" title={indexNotice()} aria-label="重读 Bot 列表"
          onClick={e => { e.stopPropagation(); void refreshDirectory(); }}>
          <span class="bot-rail-glyph" aria-hidden="true">↻</span>
        </button>
      </Show>
    </div>
  </Show>;
}

function currentScene() {
  if (state.settings?.simpleMode) return state.modelOptions.lyra?.serverSceneModels?.lightweight || "由中转站管理";
  return state.settings?.lyraEnabled && state.settings.sceneModels?.lightweight?.find(
    t => t.agentKind === "lyra" && t.model?.trim())?.model || "待配置";
}

function shortModelName(raw: string) {
  const s = raw.trim();
  if (!s) return "";
  const noVariant = s.replace(/\/variant\/([^/]+)$/i, (_, v) => ` · ${v}`);
  const slash = noVariant.lastIndexOf("/");
  return slash >= 0 ? noVariant.slice(slash + 1) : noVariant;
}

function brainSummary(bot?: View) {
  const b = bot?.brain;
  if (b?.mode === "lyra" && b.profile?.model?.trim()) {
    return b.profile.reasoningEffort ? `${b.profile.model} · ${b.profile.reasoningEffort}` : b.profile.model;
  }
  return `轻量化 · ${currentScene()}`;
}

function brainBadgeLabel(bot?: View) {
  const b = bot?.brain;
  if (b?.mode === "lyra" && b.profile?.model?.trim()) {
    const name = shortModelName(b.profile.model);
    return b.profile.reasoningEffort && !b.profile.model.includes("/variant/")
      ? `${name} · ${b.profile.reasoningEffort}`
      : name;
  }
  return shortModelName(currentScene()) || "轻量化";
}

function lyraModelOptions() {
  return modelChoices("lyra", state.modelOptions.lyra).map(m => ({ value: m.value, label: m.name || m.value }));
}

/* ==========================================================================
   Inline Icons (Dot-inspired crisp minimal iconography)
   ========================================================================== */
// One half of the profile ornament. Mirror it around the Bot, never behind text.
function ornament() {
  const theme = state.theme;
  if (theme === "ink-dark") return "M1 30 20 20 34 24 51 8 70 16 84 12 96 25 M16 20h8m-4-4v8M47 8h8m-4-4v8M80 12h8m-4-4v8M66 31h5m-2.5-2.5v5";
  if (theme === "ink-light") return "M3 24H96M14 20v8m10-6v4m10-4v4m10-4v4m10-6v8m24-18v28M68 24a10 10 0 1 0 20 0 10 10 0 1 0-20 0";
  if (theme === "fate-kiritsugu") return "M4 21H64l8-10m-53 16h53l8-10m-2 14 10-14m-4 14 10-14";
  switch (seriesForTheme(theme).id) {
    case "steins": return "M1 14h30l10 10h55M2 19h28l10 10h35l6-6M1 24h28l10 10h18M58 34a2 2 0 1 0 4 0 2 2 0 1 0-4 0M48 19h29l6-6h11M57 14h17";
    case "fate": return "M1 24h55l12-6 12 6-12 6-12-6M80 24h18M16 20h34l18-5 18 5h10M68 12l3 12-3 12-3-12zM35 28h14";
    case "shinjuku": return "M4 27h32l9-10-4 6h18L81 6 68 21l28-3M15 31h42l-4 6 18-11h21";
    case "conan": return "M1 24h57l12-9 13 9-13 9-12-9M83 24h14M64 20h13l-7 13zM30 18h21m-11 12h11";
    case "xuandi":
    case "zhaolie": return "M1 26h51c9 0 9-11 2-11-6 0-7 7-2 7h18c1-13 18-13 18-2h9M22 30h54c8 0 8-10 1-10-4 0-5 6 0 6h20";
    case "natsume": return "M2 22q25 15 54 0t42 0M30 28q-8-11-16-9 3 10 16 9ZM65 18q1-12 16-12-4 10-16 12ZM51 24q8 12 20 8-6-9-20-8Z";
    default: return "M0 22Q27 7 52 23T99 22M0 26Q27 11 52 27T99 26M0 30Q27 15 52 31T99 30";
  }
}

const Ornament = () => (
  <svg class="bot-ornament" viewBox="0 0 100 48" fill="none" stroke="currentColor" stroke-linejoin="round">
    <path d={ornament()} />
  </svg>
);

const DotMascot = () => (
  <div class="bot-mascot" aria-hidden="true">
    <Ornament />
    <svg class="bot-face" width="50" height="50" viewBox="0 0 48 48" fill="none">
      <rect x="8" y="13" width="32" height="25" rx="10" fill="currentColor" fill-opacity="0.12" stroke="currentColor" stroke-width="2.2" />
      <path d="M24 6v7" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" />
      <circle cx="24" cy="5.5" r="2.6" fill="currentColor" />
      <circle cx="18.5" cy="24.5" r="2.5" fill="currentColor" />
      <circle cx="29.5" cy="24.5" r="2.5" fill="currentColor" />
      <path d="M19.5 31c1.3 1.4 3 2 4.5 2s3.2-.6 4.5-2" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
    </svg>
    <Ornament />
  </div>
);

const FilterLinesIcon = () => (
  <svg width={17} height={17} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true">
    <path d="M4 6h16M7 12h10M10 18h4" />
  </svg>
);

const MattersListIcon = () => (
  <svg width={18} height={18} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" aria-hidden="true">
    <circle cx="5.5" cy="7" r="2.2" />
    <circle cx="5.5" cy="17" r="2.2" />
    <path d="M11.5 7h8.5M11.5 17h8.5" />
  </svg>
);

const ReplyIcon = () => (
  <svg width={14} height={14} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="M9 17 4 12l5-5" />
    <path d="M20 18v-2a4 4 0 0 0-4-4H4" />
  </svg>
);

const CopyIcon = () => (
  <svg width={12.5} height={12.5} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <rect x="9" y="9" width="13" height="13" rx="2" ry="2" />
    <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
  </svg>
);

const CheckIcon = () => (
  <svg width={12.5} height={12.5} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="M20 6 9 17l-5-5" />
  </svg>
);

const ExternalArrowIcon = () => (
  <svg width={13} height={13} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="M7 17 17 7M9 7h8v8" />
  </svg>
);

const FollowUpFlagIcon = (props: { size?: number }) => (
  <svg width={props.size ?? 14} height={props.size ?? 14} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="M5 3v18" />
    <path d="M5 4h12l-2.6 4.5L17 13H5" />
  </svg>
);

/* ==========================================================================
   Settings Panel (fits cleanly inside Dot right sidebar OR create-Bot pane)
   ========================================================================== */
function Settings(props: { bot?: View; close: () => void; embedded?: boolean }) {
  const id = props.bot?.id, revision = props.bot?.revision;
  const [name, setName] = createSignal(props.bot?.name ?? "");
  createEffect(() => !id && !botId() && !name().trim() && directory()[0]?.id,
    first => { if (first) select(first); });
  const targetScope = pairedBotTarget();
  const [request, setRequest] = createSignal<string>();
  const [preparing, setPreparing] = createSignal(false);
  const [grantError, setGrantError] = createSignal("");
  let grantSession: string|undefined, lastPrefetch: string|undefined, grantVersion=0, closed=false, submitted=false, created=false;
  const currentTarget=()=>targetScope===pairedBotTarget();
  const canPrepare=()=>localBots()||remoteCreateSupported();
  const releaseGrant=()=>{
    const ticket=request();
    if(ticket && currentTarget() && (localBots()||remoteCreateSupported()&&grantSession===remoteSession()))
      void cancelBotCreate(ticket).catch(()=>{});
    setRequest(undefined);
  };
  const prepareGrant=async()=>{
    if(id||closed||!currentTarget())return;
    const session=remoteSession();
    if(!localBots()&&!session)return;
    if(!canPrepare()){setGrantError(legacyBotCreate);return;}
    const version=++grantVersion;
    releaseGrant();setPreparing(true);setGrantError("");submitted=false;
    try{
      const ticket=await prepareBotCreate();
      if(closed||version!==grantVersion||!currentTarget()||(!localBots()&&session!==remoteSession())){
        if(currentTarget()&&(localBots()||session===remoteSession()))void cancelBotCreate(ticket).catch(()=>{});
        return;
      }
      grantSession=session;setRequest(ticket);
    }catch(e){
      if(!closed&&version===grantVersion)setGrantError(String(e));
    }finally{
      if(version===grantVersion)setPreparing(false);
    }
  };
  createEffect(()=>[pairedBotTarget(),remoteSession(),canPrepare()] as const,([target,session,supported])=>{
    if(id||closed)return;
    if(target!==targetScope){
      grantVersion++;setPreparing(false);setRequest(undefined);
      setGrantError("\u76ee\u6807\u5df2\u53d8\u5316\uff0c\u8bf7\u91cd\u65b0\u6253\u5f00\u65b0\u5efa\u8868\u5355");
      return;
    }
    if(session&&!supported){
      // Existing read/write operations on an old Host still work. Only
      // creation requires the negotiated grant contract.
      grantVersion++;setPreparing(false);
      if(!submitted){setRequest(undefined);lastPrefetch=undefined;}
      setGrantError(legacyBotCreate);
      return;
    }
    if(supported&&submitted&&grantError()===legacyBotCreate)setGrantError("");
    // Before a user submits, reconnecting may safely prefetch a new grant.
    // After submit, preserve the original ID: an ACK may have been lost.
    const key=localBots()?"local":session;
    if(!submitted&&key&&lastPrefetch!==key){
      lastPrefetch=key;
      void prepareGrant();
    }
  });
  onCleanup(()=>{closed=true;grantVersion++;if(!created)releaseGrant();});
  const [auto, setAuto] = createSignal(props.bot?.remember ?? true);
  const [allowSubagents, setAllowSubagents] = createSignal(props.bot?.allowSubagents === true);
  const initialBrain = props.bot?.brain;
  const [brainMode, setBrainMode] = createSignal<BrainMode>(initialBrain?.mode === "lyra" ? "lyra" : "lightweight");
  const [brainModel, setBrainModel] = createSignal(initialBrain?.profile?.model ?? "");
  const [brainEffort, setBrainEffort] = createSignal(initialBrain?.profile?.reasoningEffort ?? "");
  const [confirm, setConfirm] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [savedTip, setSavedTip] = createSignal(false);
  const buildBrain = (): BotBrainConfig => {
    const mode = brainMode();
    if (mode === "lyra") {
      return {
        mode: "lyra",
        profile: {
          cwd: "", freshScratch: true, roam: null, quote: "", agentKind: "lyra",
          model: brainModel().trim(), mode: state.settings?.defaultMode ?? "build",
          reasoningEffort: brainEffort().trim(),
        },
      };
    }
    return { mode: "lightweight" };
  };
  const ready = () => {
    if (!name().trim()) return false;
    if (!id && (!request() || preparing() || !currentTarget() || !canPrepare())) return false;
    if (id && brainMode() === "lyra" && !brainModel().trim()) return false;
    return true;
  };
  const close = () => {
    if (!botId() && directory().length) select(directory()[0].id);
    props.close();
  };
  const save = async () => {
    if (saving() || !ready() || targetScope !== pairedBotTarget()) return;
    setSaving(true);
    try {
      if (id) {
        await saveBot({ name: name().trim(), remember: auto(), allowSubagents: allowSubagents(), brain: buildBrain() }, id, revision!);
        setSavedTip(true);
        window.setTimeout(() => setSavedTip(false), 1800);
        if (!props.embedded) props.close();
      } else {
        const ticket=request();
        if(!ticket)return;
        submitted=true;
        await createBot(name().trim(), ticket);
        created=true;
        props.close();
      }
    } catch (e) {
      // Only a definitive native expiry/rejection authorizes requesting a
      // new creation ID. A transport timeout is retried with the old ID.
      if(!id && String(e).includes("\u521b\u5efa\u7533\u8bf7\u5df2\u5931\u6548")){
        setRequest(undefined);setGrantError(String(e));
      }
      notifyError(e);
    } finally { setSaving(false); }
  };
  return <div class={["bot-form", { "is-embedded": props.embedded }]}>
    <Show when={!props.embedded}>
      <h3>{id ? "管理 Bot" : "创建个人 Bot"}</h3>
    </Show>
    <div class="bot-card-group">
      <label>名称<input aria-label="Bot 名称" maxlength={30} value={name()} onInput={e => setName(e.currentTarget.value)} /></label>
      <Show when={props.bot}>
        <label class="bot-check"><input type="checkbox" checked={auto()} onChange={e => setAuto(e.currentTarget.checked)} />记住我的称呼、偏好与长期背景</label>
        <label class="bot-check"><input type="checkbox" checked={allowSubagents()} onChange={e => setAllowSubagents(e.currentTarget.checked)} />允许派发的工作会话开启分身（默认关闭）</label>
      </Show>
    </div>
    <Show when={props.bot}>
      <div class="bot-card-group">
        <div class="bot-section-title">对话大脑</div>
        <div class="bot-segmented bot-segmented-2" role="radiogroup" aria-label="Bot 对话大脑模式">
          <button type="button" class={{ active: brainMode() === "lightweight" }} onClick={() => setBrainMode("lightweight")}>默认轻量化</button>
          <button type="button" class={{ active: brainMode() === "lyra" }} onClick={() => setBrainMode("lyra")}>指定模型</button>
        </div>
        <Show when={brainMode() === "lightweight"}>
          <p class="bot-hint">使用{localBots() ? "本机" : "目标机"}轻量化场景模型（{currentScene()}）。Bot 可直接查看和修改授权的 Nova 设置、管理 Skill；项目代码、命令等工作均在新开会话执行。</p>
        </Show>
        <Show when={brainMode() === "lyra"}>
          <label>选择模型
            <Show when={lyraModelOptions().length} fallback={
              <input aria-label="自定义模型名称" placeholder="例如 claude-sonnet-4-6 / gpt-5.4" value={brainModel()} onInput={e => setBrainModel(e.currentTarget.value)} />
            }>
              <select aria-label="Bot 对话模型" value={brainModel()} onChange={e => setBrainModel(e.currentTarget.value)}>
                <option value="">请选择模型…</option>
                <For each={lyraModelOptions()}>{opt => <option value={opt.value}>{opt.label}</option>}</For>
              </select>
            </Show>
          </label>
          <label>推理强度（可选）
            <select aria-label="推理强度" value={brainEffort()} onChange={e => setBrainEffort(e.currentTarget.value)}>
              <option value="">默认</option>
              <option value="low">低（更快）</option>
              <option value="medium">中</option>
              <option value="high">高（更深）</option>
            </select>
          </label>
        </Show>
      </div>
    </Show>
    <Show when={!id}><p class="bot-hint">创建后可在右侧「自定义」中切换对话模型。任务在工作会话中执行，补充要求会优先追加到原会话。</p></Show>
    <Show when={!id && preparing()}><p class="bot-hint">{"\u6b63\u5728\u51c6\u5907\u65b0\u5efa..."}</p></Show>
    <Show when={!id && grantError()}>
      <p class="bot-hint">{grantError()}</p>
      <Show when={currentTarget() && canPrepare()}><button type="button" disabled={preparing()} onClick={()=>void prepareGrant()}>{"\u91cd\u8bd5\u51c6\u5907"}</button></Show>
    </Show>
    <div class="bot-row bot-form-actions">
      <button class="bot-primary" disabled={saving() || !ready()} onClick={() => void save()}>{savedTip() ? "已保存 ✓" : (id ? "保存" : "创建")}</button>
      <Show when={!props.embedded && directory().length}><button onClick={close}>返回</button></Show>
      <Show when={id}><button class="bot-danger-btn" onClick={() => setConfirm(true)}>删除</button></Show>
    </div>
    <Show when={confirm()}>
      <div class="bot-confirm-box">
        <p>永久删除此 Bot 的聊天、记忆和事项列表，保留已创建的 Nova 工作会话。</p>
        <div class="bot-row">
          <button class="bot-danger-btn" onClick={() => void removeBot(id!, revision!).then(props.close).catch(notifyError)}>确认删除</button>
          <button onClick={() => setConfirm(false)}>取消</button>
        </div>
      </div>
    </Show>
  </div>;
}

/* ==========================================================================
   Memory Panel (compact & live inside Dot right sidebar)
   ========================================================================== */
function MemoryPanel(props: { bot: View }) {
  const owner = props.bot.id;
  const [key, setKey] = createSignal("");
  const [value, setValue] = createSignal("");
  const [scope, setScope] = createSignal("");
  const [kind, setKind] = createSignal<Kind>("fact");
  const [until, setUntil] = createSignal("");
  const [editing, setEditing] = createSignal<Memory>();
  const [composerOpen, setComposerOpen] = createSignal(false);
  const [filter, setFilter] = createSignal("");
  const [limit, setLimit] = createSignal(20);
  const [now, setNow] = createSignal(Date.now());
  const timer = window.setInterval(() => setNow(Date.now()), 30000);
  onCleanup(() => clearInterval(timer));
  const [offset, setOffset] = createSignal(0);
  const [page, setPage] = createSignal<ReturnType<typeof memoryPage>>();
  createEffect(() => localBots() ? null : [props.bot.revision, filter(), offset(), now()] as const, query => {
    if (!query) return;
    const [revision, search, from] = query;
    let activeReq = true;
    const delay = window.setTimeout(() => {
      void ask<ReturnType<typeof memoryPage>>({ kind: "memory", id: owner, revision, search, offset: from })
        .then(result => { if (activeReq) setPage(result); })
        .catch(e => { if (activeReq) notifyError(e); });
    }, search ? 180 : 0);
    return () => { activeReq = false; clearTimeout(delay); setPage(undefined); };
  });
  const matches = () => localBots()
    ? matching(bots().find(b => b.id === owner)!, filter(), now()) : page()?.items ?? [];
  const reset = () => { setKey(""); setValue(""); setKind("fact"); setScope(""); setUntil(""); setEditing(undefined); setComposerOpen(false); };
  const localTime = (time: number) => new Date(time - new Date(time).getTimezoneOffset() * 60000).toISOString().slice(0, 16);
  const load = (m: Memory) => {
    setKey(m.key); setValue(m.value); setKind(m.kind); setScope(m.scope); setEditing(m);
    setUntil(m.expiresAt ? localTime(m.expiresAt) : "");
    setComposerOpen(true);
  };
  const save = () => {
    const k = key(), v = value();
    const options = {
      kind: kind(), scope: scope(), expiresAt: until() ? new Date(until()).getTime() : undefined,
      expectedVersion: editing()?.version,
    };
    void change(owner, { kind: "remember", key: k, value: v, options }).then(reset).catch(notifyError);
  };
  return <div class="bot-form bot-memory-view is-embedded">
    <div class="bot-row bot-memory-bar">
      <input class="bot-memory-search" aria-label="查找记忆" placeholder="搜索记忆…" value={filter()} onInput={e => { setFilter(e.currentTarget.value); setLimit(20); setOffset(0); }} />
      <button type="button" class="bot-primary bot-compact-btn" onClick={() => { if (composerOpen() && !editing()) setComposerOpen(false); else { setEditing(undefined); setComposerOpen(true); } }}>
        {composerOpen() && !editing() ? "收起" : "+ 添加"}
      </button>
    </div>
    <Show when={composerOpen() || !!editing()}>
      <div class="bot-card-group">
        <div class="bot-row">
          <select aria-label="记忆类型" value={kind()} onChange={e => setKind(e.currentTarget.value as Kind)}>
            <For each={Object.keys(memoryKinds) as Kind[]}>{k => <option selected={kind() === k} value={k}>{memoryKinds[k]}</option>}</For>
          </select>
          <input aria-label="记忆范围" placeholder="范围（留空通用）" disabled={!!editing()} value={scope()} maxlength={32} onInput={e => setScope(e.currentTarget.value)} />
        </div>
        <input placeholder="记忆主题（如：常用工具、回复风格）" aria-label="记忆主题" disabled={!!editing()} value={key()} maxlength={32} onInput={e => setKey(e.currentTarget.value)} />
        <textarea aria-label="记忆内容" placeholder="记忆内容" value={value()} maxlength={360} onInput={e => setValue(e.currentTarget.value)} />
        <label>到期时间（留空长期保留）<input aria-label="记忆到期时间" type="datetime-local" value={until()} onInput={e => setUntil(e.currentTarget.value)} /></label>
        <div class="bot-row">
          <button class="bot-primary" disabled={!key() || !value()} onClick={save}>{editing() ? "更新" : "保存"}</button>
          <button type="button" onClick={reset}>取消</button>
        </div>
      </div>
    </Show>
    <div class="bot-memory-list">
      <For each={matches().slice(0, limit())} fallback={
        <div class="bot-sidebar-empty">
          <strong>暂无相关记忆</strong>
          <p>聊天中会自动沉淀你的习惯，也可说「记住 时区：上海」。</p>
        </div>
      }>{m =>
        <section class="bot-memory-card">
          <div class="bot-row bot-memory-meta">
            <span class="bot-phase-pill">{memoryKinds[m.kind]}</span>
            <span class="bot-memory-scope">{m.scope || "通用"}</span>
            <Show when={m.expiresAt}><small>到期 {new Date(m.expiresAt!).toLocaleDateString()}</small></Show>
          </div>
          <div class="bot-memory-key"><strong>{m.key}</strong></div>
          <p>{m.value}</p>
          <div class="bot-row bot-memory-foot">
            <small title={props.bot.lines.find(l => l.id === m.source)?.text}>{m.source === "manual" ? "手动" : m.source?.startsWith("work:") ? "工作会话纠正" : "对话学习"}</small>
            <button onClick={() => load(m)}>编辑</button>
            <button onClick={() => { void change(owner, { kind: "forget", key: m.key, scope: m.scope, version: m.version }).then(reset).catch(notifyError); }}>删除</button>
          </div>
        </section>
      }</For>
    </div>
    <div class="bot-row bot-memory-pager">
      <Show when={offset()}><button onClick={() => setOffset(n => n - 20)}>上一页</button></Show>
      <Show when={page()?.more}><button onClick={() => setOffset(n => n + 20)}>下一页</button></Show>
      <Show when={matches().length > limit()}><button onClick={() => setLimit(n => n + 20)}>显示更多</button></Show>
    </div>
  </div>;
}

/* ==========================================================================
   Structured Ask User Card
   ========================================================================== */
function AskFormCard(props: {
  form: AskForm;
  disabled?: boolean;
  alreadySubmitted?: boolean;
  alreadySkipped?: boolean;
  onSubmit: (summaryText: string) => Promise<void>;
  onSkip?: () => Promise<void>;
}) {
  const initialValues = () => {
    const init: Record<string, string> = {};
    for (const f of props.form.fields) {
      if (f.defaultValue !== undefined) init[f.id] = f.defaultValue;
      else if ((f.kind === "select" || f.kind === "radio") && f.options?.length) init[f.id] = f.options[0].value;
      else init[f.id] = "";
    }
    return init;
  };
  const [values, setValues] = createSignal<Record<string, string>>(initialValues());
  const [customValues, setCustomValues] = createSignal<Record<string, string>>({});
  const [checkedMap, setCheckedMap] = createSignal<Record<string, string[]>>({});
  const [submitted, setSubmitted] = createSignal(false);
  const [submitting, setSubmitting] = createSignal(false);
  const [skipped, setSkipped] = createSignal(false);
  const [skipping, setSkipping] = createSignal(false);
  const [reopened, setReopened] = createSignal(false);
  const isSubmitted = () => submitted() || !!props.alreadySubmitted;
  const isSkipped = () => !isSubmitted() && (skipped() || !!props.alreadySkipped);
  const isLocked = () => isSubmitted() || (isSkipped() && !reopened());
  const isBusy = () => submitting() || skipping() || !!props.disabled;

  const setField = (id: string, val: string) => setValues(prev => ({ ...prev, [id]: val }));
  const toggleCheck = (id: string, val: string) => {
    setCheckedMap(prev => {
      const list = prev[id] ?? [];
      const next = list.includes(val) ? list.filter(x => x !== val) : [...list, val];
      return { ...prev, [id]: next };
    });
  };

  const canSubmit = () => {
    if (isLocked() || isBusy()) return false;
    for (const f of props.form.fields) {
      if (!f.required) continue;
      if (f.kind === "checkbox") {
        if (!(checkedMap()[f.id]?.length)) return false;
      } else {
        const raw = values()[f.id] ?? "";
        const val = raw === "__custom__" ? (customValues()[f.id] ?? "").trim() : raw.trim();
        if (!val) return false;
      }
    }
    return true;
  };

  const handleSkip = async () => {
    if (!props.onSkip || isLocked() || isBusy()) return;
    setSkipping(true);
    try {
      await props.onSkip();
      setSkipped(true);
      setReopened(false);
    } catch (err) {
      notifyError(err);
    } finally {
      setSkipping(false);
    }
  };

  const handleSubmit = async (e: Event) => {
    e.preventDefault();
    if (!canSubmit()) return;
    const lines: string[] = [];
    for (const f of props.form.fields) {
      if (f.kind === "checkbox") {
        const picked = checkedMap()[f.id] ?? [];
        if (picked.length) lines.push(`- ${f.label}：${picked.join("、")}`);
      } else {
        const raw = values()[f.id] ?? "";
        const val = raw === "__custom__" ? (customValues()[f.id] ?? "").trim() : raw.trim();
        if (val) lines.push(`- ${f.label}：${val}`);
      }
    }
    if (!lines.length) return;
    const header = props.form.title ? `已补充「${props.form.title}」：` : "已补充以下信息：";
    setSubmitting(true);
    try {
      await props.onSubmit(props.form.fields.length === 1 && props.form.fields[0].id === "answer"
        ? lines[0].replace(/^- [^：]+：/, "") : `${header}\n${lines.join("\n")}`);
      setSubmitted(true);
      setReopened(false);
    } catch (err) {
      notifyError(err);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <form class="bot-ask-form" onSubmit={e => void handleSubmit(e)}>
      <Show when={props.form.title}><div class="bot-ask-form-title">{props.form.title}</div></Show>
      <For each={props.form.fields}>{field =>
        <div class="bot-ask-field">
          <Show when={props.form.fields.length > 1 || field.id !== "answer"}>
            <label class="bot-ask-label">
              {field.label}
              <Show when={field.required}><span class="bot-ask-req">*</span></Show>
            </label>
          </Show>
          <Show when={field.kind === "text"}>
            <input
              type="text"
              disabled={isLocked() || isBusy()}
              placeholder={field.placeholder || `请输入${field.label}`}
              value={values()[field.id] ?? ""}
              onInput={e => setField(field.id, e.currentTarget.value)}
            />
          </Show>
          <Show when={field.kind === "select"}>
            <select
              disabled={isLocked() || isBusy()}
              value={values()[field.id] ?? ""}
              onChange={e => setField(field.id, e.currentTarget.value)}
            >
              <For each={field.options ?? []}>{opt =>
                <option value={opt.value}>{opt.label}</option>
              }</For>
              <option value="__custom__">自定义输入…</option>
            </select>
            <Show when={values()[field.id] === "__custom__"}>
              <input
                type="text"
                disabled={isLocked() || isBusy()}
                placeholder={field.placeholder || `输入自定义${field.label}`}
                value={customValues()[field.id] ?? ""}
                onInput={e => setCustomValues(prev => ({ ...prev, [field.id]: e.currentTarget.value }))}
              />
            </Show>
          </Show>
          <Show when={field.kind === "radio"}>
            <div class="bot-ask-chips">
              <For each={field.options ?? []}>{opt =>
                <button
                  type="button"
                  disabled={isLocked() || isBusy()}
                  class={["bot-ask-chip", { selected: values()[field.id] === opt.value }]}
                  onClick={() => setField(field.id, opt.value)}
                >{opt.label}</button>
              }</For>
              <button type="button" class={["bot-ask-chip", { selected: values()[field.id] === "__custom__" }]}
                disabled={isLocked() || isBusy()} onClick={() => setField(field.id, "__custom__")}>其他</button>
            </div>
            <Show when={values()[field.id] === "__custom__"}>
              <input type="text" placeholder="输入回答…" disabled={isLocked() || isBusy()}
                value={customValues()[field.id] ?? ""}
                onInput={e => setCustomValues(prev => ({ ...prev, [field.id]: e.currentTarget.value }))} />
            </Show>
          </Show>
          <Show when={field.kind === "checkbox"}>
            <div class="bot-ask-chips">
              <For each={field.options ?? []}>{opt =>
                <button
                  type="button"
                  disabled={isLocked() || isBusy()}
                  class={["bot-ask-chip", { selected: (checkedMap()[field.id] ?? []).includes(opt.value) }]}
                  onClick={() => toggleCheck(field.id, opt.value)}
                >{opt.label}</button>
              }</For>
            </div>
          </Show>
        </div>
      }</For>
      <div class="bot-row bot-ask-actions">
        <Show when={!isSubmitted()} fallback={<small class="bot-ask-done">✓ 已回复</small>}>
          <Show
            when={!isSkipped() || reopened()}
            fallback={
              <>
                <small class="bot-ask-skipped">已跳过</small>
                <button
                  type="button"
                  class="bot-ask-secondary"
                  disabled={isBusy()}
                  onClick={() => setReopened(true)}
                >补充回答</button>
              </>
            }
          >
            <Show when={isSkipped() && reopened()}>
              <button
                type="button"
                class="bot-ask-secondary"
                disabled={isBusy()}
                onClick={() => setReopened(false)}
              >取消补充</button>
            </Show>
            <Show when={!isSkipped() && props.onSkip}>
              <button
                type="button"
                class="bot-ask-secondary"
                disabled={isBusy()}
                onClick={() => void handleSkip()}
              >{skipping() ? "跳过中…" : "跳过"}</button>
            </Show>
            <button type="submit" class="bot-primary" disabled={!canSubmit()}>
              {submitting() ? "发送中…" : (props.form.submitLabel || "发送回答")}
            </button>
          </Show>
        </Show>
      </div>
    </form>
  );
}

/* ==========================================================================
   Shared Formatting & Helpers
   ========================================================================== */
const plainSnippet = (text: string) => text
  .replace(/```[\s\S]*?```/g, " ")
  .replace(/`([^`]+)`/g, "$1")
  .replace(/\*\*([^*]+)\*\*/g, "$1")
  .replace(/\*([^*]+)\*/g, "$1")
  .replace(/^#{1,6}\s+/gm, "")
  .replace(/\s+/g, " ")
  .trim();

const requestedModel = (t: Task) => [t.sessionName, shortModelName(t.target.model || (t.terminal ? "终端默认" : "")), t.target.reasoningEffort].filter(Boolean).join(" · ");
const scrollPositions = new Map<string, number>();

const replyLabel = (target: ReplyTarget, botName: string) => target.kind === "message"
  ? `回复${target.role === "user" ? "我" : botName} · ${target.snippet}`
  : target.kind === "session" ? `参考会话 · ${target.title}` : `回复事项 · ${target.title}`;

async function openBotTask(bot: View, task: Task, targetScope: string | undefined, desktop: boolean, open = true) {
  const session = remoteSession();
  if (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(bot.id))) return;
  if (bot.selected !== task.id) await change(bot.id, { kind: "select", task: task.id });
  if (waiting().includes(task.id)) await restoreApproval(bot.id, task.id);
  if (!open || !task.linked || !available() || session !== remoteSession()) return;
  if (!state.threads.some(t => t.id === task.id)) await refreshThreads();
  if (!state.threads.some(t => t.id === task.id)) throw Error("工作会话不存在或已被清理");
  if (session !== remoteSession() || !available()) return;
  await activateTab(task.id, { exactThread: true });
  if (matchMedia("(max-width: 720px)").matches || isMobileViewport()) setCollapsed(true);
}

function pendingMessages(bot: View) {
  const current = bot.pending && bot.lines.find(l => l.id === bot.pending && l.role === "user");
  return [...(current ? [current] : []), ...(bot.inbox ?? [])];
}

function isAskReplied(bot: View, lineId: string) {
  return bot.lines.some(m => m.role === "user" && m.replyTo?.kind === "message" && m.replyTo.id === lineId)
    || !!bot.inbox?.some(m => m.replyTo?.kind === "message" && m.replyTo.id === lineId);
}

function isAskSkipped(bot: View, line: ChatLine) {
  return !!(line.askForm?.skipped || bot.skippedAsks?.includes(line.id));
}

function openQuestions(bot: View) {
  const replied = new Set([...bot.lines, ...(bot.inbox ?? [])].map(l => l.replyTo?.id));
  const skipped = new Set(bot.skippedAsks);
  return bot.lines.filter(l => l.askForm && !l.askForm.skipped && !skipped.has(l.id) && !replied.has(l.id) && !l.task);
}

function standaloneOpenQuestions(bot: View) {
  return openQuestions(bot)
    .filter(q => !q.topicTask || !bot.tasks.some(t => t.id === q.topicTask))
    .slice()
    .reverse()
    .sort((a, b) => (b.at ?? 0) - (a.at ?? 0));
}

function standaloneFollowUps(bot: View): MatterFollowUp[] {
  const clean = normalizeFollowUps(bot.followUps, bot.tasks);
  if (!clean.length) return [];
  const openAskIds = new Set(openQuestions(bot).map(q => q.id));
  const pendingIds = new Set([
    ...(bot.pending ? [bot.pending] : []),
    ...(bot.inbox ?? []).map(m => m.id),
  ]);
  return clean
    .filter(f => !pendingIds.has(f.request) && !(f.question && openAskIds.has(f.question)))
    .sort((a, b) => b.at - a.at);
}

const missingResultText = "还没收到本轮结果。请打开工作会话核对，未重复执行。";
function taskSummaryText(task: Task): string {
  if (task.unconfirmedInput && active(task)) return task.phase === "starting"
    ? "正在核对原工作会话，尚未确认交付。"
    : "原工作会话仍在运行，交付归属待核对。";
  if (task.phase === "syncing") return "正在核对本轮工作记录，未重复执行。";
  if (task.phase === "queued") {
    const deps = task.waitForTitles?.filter(Boolean);
    return deps?.length ? `等待「${deps.join("、")}」完成后自动开始` : "等待前置步骤完成后自动开始";
  }
  if (task.question) return plainSnippet(task.question);
  if (task.lastReceipt?.result) return plainSnippet(task.lastReceipt.result);
  if (task.attention) return plainSnippet(task.attention);
  const latestUpdate = task.updates?.findLast(u => u.at >= task.started && u.stage !== "dispatch" && u.text?.trim());
  if (latestUpdate) {
    if (missingRecord(latestUpdate.stage, latestUpdate.text)) return missingResultText;
    const cleaned = plainSnippet(latestUpdate.text.replace(/^[^\n]+ · [^\n]+\n/, ""));
    if (cleaned && cleaned !== task.title && cleaned !== task.stepTitle) return cleaned;
  }
  if (active(task)) {
    const exec = requestedModel(task);
    return exec ? `正在由 ${exec} 处理…` : "正在独立工作会话中处理…";
  }
  return phases[task.phase];
}

type MatterStatusKind =
  | "running"
  | "queued"
  | "attention"
  | "followup"
  | "skipped"
  | "done"
  | "cancelled"
  | "error"
  | "corrected";

function workNotice(l: ChatLine, task?: Task, skipped = false) {
  // A corrected notice may have paged out of the writable tail. Project the
  // replacement from this dispatch only, without adding a duplicate message.
  const latest = task?.updates?.at(-1);
  if (task?.phase === "corrected" && latest?.stage === "corrected" && (l.at ?? task.started) >= task.started &&
      missingRecord(l.workUpdate, l.text)) {
    return { kind: "corrected", label: phases.corrected, title: task.title, body: latest.text.slice(latest.text.indexOf("\n") + 1) };
  }
  // Use the receipt's phase, not the latest phase of a reused session.
  const stage = l.workUpdate ?? (task?.background && task.lastReceipt?.phase === "failed" &&
    task.lastReceipt.result === l.text ? "failed" : undefined);
  if (!stage || stage === "dispatch" || !["waiting", "failed", "interrupted", "corrected", "cancelled", "done"].includes(stage)) return;
  const label = phases[stage];
  const head = l.text.split("\n", 1)[0];
  const suffix = " · " + label;
  const title = head.endsWith(suffix) && l.text.length > head.length ? head.slice(0, -suffix.length) : "";
  if (stage === "waiting" && skipped) {
    return { kind: "skipped", label: "已跳过", title, body: title ? l.text.slice(head.length + 1) : l.text };
  }
  const kind = stage === "failed" || stage === "interrupted" ? "error" : stage === "waiting" ? "attention" : stage;
  if (missingRecord(stage, l.text)) return { kind, label: "结果待核对", title, body: missingResultText };
  return { kind, label: stage === "done" ? "已完成" : label, title, body: title ? l.text.slice(head.length + 1) : l.text };
}

function resolveMatterStatus(bot: View, tasks: Task[]): { label: string; kind: MatterStatusKind; task?: Task } {
  const hasOpenAsk = openQuestions(bot).some(q => tasks.some(t => t.id === q.topicTask));
  const hasPermission = tasks.some(t => t.approval || waiting().includes(t.id) || state.permissions.some(p => p.threadId === t.id));
  const hasUnansweredWaiting = tasks.some(t => t.phase === "waiting" && !t.answeredBy && !t.questionSkipped);
  if (hasOpenAsk || hasPermission || hasUnansweredWaiting) {
    return { label: "需要关注", kind: "attention" };
  }
  if (tasks.some(active)) {
    return { label: tasks.some(t => active(t) && t.unconfirmedInput) ? "进行中 · 结果待核对" : "进行中", kind: "running" };
  }
  if (tasks.at(-1)?.phase === "syncing") return { label: phases.syncing, kind: "queued" };
  if (tasks.some(queued)) {
    return { label: "等待前置", kind: "queued" };
  }
  const latest = latestMatterTask(tasks);
  if (latest.phase === "waiting" && latest.questionSkipped && !latest.answeredBy) {
    return {
      label: workStatusLabel(latest),
      kind: latest.followUpDismissed ? "skipped" : "followup",
      task: latest,
    };
  }
  if (latest.phase === "corrected") return { label: phases.corrected, kind: "corrected" };
  if (latest.phase === "failed" || latest.phase === "interrupted") {
    return { label: workStatusLabel(latest), kind: "error" };
  }
  if (latest.phase === "cancelled") {
    return { label: "已取消", kind: "cancelled" };
  }
  return { label: "已完成", kind: "done" };
}

/* ==========================================================================
   Dot-style Right Sidebar (ALWAYS on the right of the Bot chat window)
   - Overview mode: Bot Avatar + Name + 活动/记忆/自定义 + Date-grouped matters
   - Detail mode: Task Chain Timeline matching Dot's progress view
   ========================================================================== */
function DotRightSidebar(props: {
  bot: View;
  open: boolean;
  narrow: boolean;
  overlay?: boolean;
  tab: "activity" | "memory" | "settings";
  onTabChange: (t: "activity" | "memory" | "settings") => void;
  selectedMatterId: string;
  onSelectMatter: (id: string) => void;
  onToggleOpen: () => void;
  onReply: (target: ReplyTarget) => void;
  memoryCount: number;
  width?: number;
}) {
  const desktop = localBots();
  const targetScope = pairedBotTarget();
  const [filterOpen, setFilterOpen] = createSignal(false);
  const [filter, setFilter] = createSignal<"all" | "active" | "waiting" | "done">("all");
  const [search, setSearch] = createSignal("");
  const [showEarlier, setShowEarlier] = createSignal(false);

  const threadUpdatedAt = createMemo(() => {
    const map = new Map<string, number>();
    if (!desktop && targetScope !== pairedBotTarget()) return map;
    for (const thread of state.threads) {
      if (thread.updatedAt > 0) map.set(thread.id, thread.updatedAt);
    }
    return map;
  });
  const activityContext = createMemo(() => ({
    matterNotes: props.bot.matterNotes,
    lines: props.bot.lines,
    threadUpdatedAt: threadUpdatedAt(),
  }));

  const matters = createMemo(() => workMatters(props.bot.tasks, activityContext()));
  const incoming = createMemo(() => pendingMessages(props.bot));
  const standaloneQuestions = createMemo(() => standaloneOpenQuestions(props.bot));
  const allFollowUps = createMemo(() => standaloneFollowUps(props.bot));
  const hasAttention = createMemo(() =>
    openQuestions(props.bot).length > 0
    || matters().some(m => resolveMatterStatus(props.bot, m.tasks).kind === "attention"),
  );

  // Reset timeline collapse when switching matters.
  createEffect(() => props.selectedMatterId, () => { setShowEarlier(false); });

  const focusMatter = createMemo(() => {
    const id = props.selectedMatterId;
    if (!id) return undefined;
    return matters().find(m => m.id === id || m.tasks.some(t => t.id === id));
  });

  const filteredFollowUps = createMemo(() => {
    if (filter() === "active" || filter() === "done") return [];
    const q = search().trim().toLowerCase();
    return allFollowUps().filter(item => {
      if (!q) return true;
      const reasonText = followUpReasonLabels[item.reason] || "";
      return `${item.title} ${reasonText} 关注 待跟进`.toLowerCase().includes(q);
    });
  });

  const filteredMatters = createMemo(() => {
    const q = search().trim().toLowerCase();
    return matters().filter(m => {
      const st = resolveMatterStatus(props.bot, m.tasks);
      if (filter() === "active" && st.kind !== "running" && st.kind !== "queued") return false;
      if (filter() === "waiting" && !["attention", "followup", "error", "corrected"].includes(st.kind)) return false;
      if (filter() === "done" && st.kind !== "done") return false;
      if (q) {
        const hay = [
          m.title,
          st.label,
          st.kind === "followup" ? "关注 待跟进" : "",
          ...m.tasks.map(t => `${t.stepTitle || ""} ${t.title} ${t.lastReceipt?.result || ""}`),
        ].join(" ").toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  });

  const groupedMatters = createMemo(() => {
    const ctx = activityContext();
    const buckets: { label: "今天" | "昨天" | "更早"; items: { matter: ReturnType<typeof matters>[number]; latestAt: number }[] }[] = [
      { label: "今天", items: [] },
      { label: "昨天", items: [] },
      { label: "更早", items: [] },
    ];
    for (const matter of filteredMatters()) {
      const latestAt = matterActivityTime(matter, ctx);
      const label = matterDateBucket(latestAt);
      buckets.find(b => b.label === label)!.items.push({ matter, latestAt });
    }
    return buckets
      .filter(b => b.items.length > 0)
      .map(b => ({
        label: b.label,
        items: b.items.sort((a, bItem) => bItem.latestAt - a.latestAt),
      }));
  });

  const openTask = (task: Task) => void openBotTask(props.bot, task, targetScope, desktop).catch(notifyError);

  const renderMatterDetail = (matter: () => ReturnType<typeof matters>[number]) => {
    const status = createMemo(() => resolveMatterStatus(props.bot, matter().tasks));
    const orderedSteps = createMemo(() => matter().tasks.slice().sort((a, b) => a.started - b.started));
    const firstStep = () => orderedSteps()[0];
    const latestStep = () => latestMatterTask(orderedSteps(), threadUpdatedAt());
    const latestLinkedStep = () => [...orderedSteps()].reverse().find(s => s.linked);
    const latestTs = () => matterActivityTime(matter(), activityContext());
    const latestSummary = () => taskSummaryText(latestStep());
    const matterPermissions = createMemo(() =>
      state.permissions.filter(p => matter().tasks.some(t => t.id === p.threadId)),
    );
    const matterQuestions = createMemo(() =>
      openQuestions(props.bot).filter(q => matter().tasks.some(t => t.id === q.topicTask)),
    );
    const visibleSteps = createMemo(() => {
      const steps = orderedSteps();
      if (showEarlier() || steps.length <= 5) return steps;
      return steps.slice(-4);
    });
    const hiddenCount = () => orderedSteps().length - visibleSteps().length;

    return (
      <>
        <div class="bot-tracker-tools is-detail">
          <button
            type="button"
            class="bot-circle-tool-btn"
            aria-label="返回活动列表"
            title="返回活动列表"
            onClick={() => props.onSelectMatter("")}
          ><IconChevronLeft size={16} /></button>
          <div class="bot-tracker-tools-right">
            <button
              type="button"
              class="bot-tool-btn"
              aria-label="回复任务"
              title="向此事项补充要求"
              onClick={() => props.onReply({
                kind: "task",
                id: latestStep().id,
                title: matter().title,
                phase: latestStep().phase,
              })}
            ><ReplyIcon /></button>
            <Show when={latestLinkedStep()}>{linked =>
              <button
                type="button"
                class="bot-tool-btn"
                aria-label="打开最新工作会话"
                title="打开最新工作会话"
                onClick={() => openTask(linked())}
              ><ExternalArrowIcon /></button>
            }</Show>
            <button
              type="button"
              class="bot-tool-btn is-pill-accent"
              aria-label="全部事项"
              title="全部事项"
              onClick={() => props.onSelectMatter("")}
            ><MattersListIcon /></button>
            <Show when={props.overlay}>
              <button
                type="button"
                class="bot-tool-btn"
                aria-label={props.narrow ? "返回聊天" : "收起事项栏"}
                aria-expanded={props.open ? "true" : "false"}
                title={props.narrow ? "返回聊天" : "收起右侧栏"}
                onClick={props.onToggleOpen}
              ><IconX size={15} /></button>
            </Show>
          </div>
        </div>

        <div class="bot-tracker-scroll">
          <header class="bot-tracker-goal">
            <h3>{matter().title}</h3>
            <div class="bot-goal-status-row">
              <Show when={status().kind === "followup"}>
                <span class="bot-followup-badge"><FollowUpFlagIcon size={11} />关注</span>
              </Show>
              <span class={["bot-goal-status", "is-" + status().kind]}>{status().label}</span>
            </div>
            <Show when={latestSummary()}>
              <p class="bot-goal-summary">
                <Show when={latestTs() > 0}>
                  <span class="bot-goal-time" title={formatMatterFullTime(latestTs())}>{formatMatterTime(latestTs())}</span>
                  {" "}
                </Show>
                {latestSummary().slice(0, 260)}
              </p>
            </Show>
          </header>

          <Show when={status().kind === "followup" && status().task}>{followTask =>
            <div class="bot-matter-attention-box is-followup-box">
              <div class="bot-followup-detail-copy">
                <span class="bot-attention-tag">关注 · 尚未完结</span>
                <strong>此前跳过了待补充问题，事项暂未继续推进。</strong>
              </div>
              <div class="bot-followup-actions">
                <button
                  type="button"
                  class="bot-followup-act is-primary"
                  onClick={() => props.onReply({
                    kind: "task",
                    id: followTask().id,
                    title: matter().title,
                    phase: followTask().phase,
                  })}
                >继续跟进</button>
                <button
                  type="button"
                  class="bot-followup-act"
                  onClick={() => void change(props.bot.id, { kind: "dismiss_followup", task: followTask().id }).catch(notifyError)}
                >不再关注</button>
              </div>
            </div>
          }</Show>

          <Show when={matterPermissions().length > 0}>
            <div class="bot-matter-attention-box">
              <For each={matterPermissions()} keyed={p => p.requestKey}>{p =>
                <div class="bot-matter-perm-item">
                  <strong>需要审批 · {p().toolCall?.title || "执行操作"}</strong>
                  <div class="bot-row bot-approval-actions">
                    <For each={p().options} keyed={opt => opt.optionId}>{opt =>
                      <button
                        type="button"
                        class={["bot-approval-btn", opt().kind.startsWith("allow") ? "allow" : opt().kind.startsWith("reject") ? "reject" : ""]}
                        onClick={() => void respondBotApproval(props.bot.id, p().requestKey, opt().optionId).catch(notifyError)}
                      >{opt().name}</button>
                    }</For>
                  </div>
                </div>
              }</For>
            </div>
          </Show>

          <Show when={matterQuestions().length > 0}>
            <div class="bot-matter-attention-box">
              <For each={matterQuestions()} keyed={q => q.id}>{q =>
                <button
                  type="button"
                  class="bot-matter-ask-cta"
                  onClick={() => props.onReply({
                    kind: "message", id: q().id, role: q().role, snippet: q().text.slice(0, 100), task: q().topicTask,
                  })}
                >
                  <span class="bot-attention-tag">需要关注</span>
                  <strong>{q().text}</strong>
                  <small>点击在左侧回复 →</small>
                </button>
              }</For>
            </div>
          </Show>

          <div class="bot-track-caption">进度</div>
          <ol class="bot-track-events">
            {/* Origin milestone matching Dot's solid-black checkmark node */}
            <li class="is-origin">
              <span class="bot-track-marker"><IconCheck size={10} /></span>
              <div class="bot-track-node-head">
                <strong>任务已发起</strong>
              </div>
              <time datetime={new Date(firstStep().started).toISOString()}>
                {formatTimelineTime(firstStep().started)}
              </time>
              <Show when={hiddenCount() > 0}>
                <button
                  type="button"
                  class="bot-reveal-events"
                  onClick={() => setShowEarlier(true)}
                >显示更早的更新（{hiddenCount()}）</button>
              </Show>
            </li>

            {/* One crisp milestone per dispatched or waiting step in the task chain */}
            <For each={visibleSteps()} keyed={step => `${step.id}:${step.started}`}>{step => {
              const isRunning = () => active(step());
              const isQueued = () => queued(step());
              const isSkippedStep = () => step().phase === "waiting" && !!step().questionSkipped && !step().answeredBy;
              const showClock = () => isQueued() || step().phase === "syncing" || step().phase === "corrected" || isSkippedStep();
              const isAttention = () =>
                (step().phase === "waiting" && !step().answeredBy && !step().questionSkipped)
                || !!step().approval
                || waiting().includes(step().id)
                || state.permissions.some(p => p.threadId === step().id);
              const isError = () => step().phase === "failed" || step().phase === "interrupted";
              const isCancelled = () => step().phase === "cancelled";
              const stepHeading = () => {
                const s = step();
                const raw = (s.stepTitle || s.title || "").trim();
                if (raw && raw !== matter().title) return raw;
                if (orderedSteps().length === 1) return isRunning() ? "正在独立会话中执行" : workStatusLabel(s);
                return raw || workStatusLabel(s);
              };
              const detailText = () => {
                const text = taskSummaryText(step());
                return text && text !== stepHeading() ? text.slice(0, 260) : "";
              };
              const stepTime = () => {
                const s = step();
                return Math.max(
                  taskActivityTime(s),
                  s.linked ? (threadUpdatedAt().get(s.id) ?? 0) : 0,
                );
              };
              return (
                <li
                  class={{
                    "is-current": isRunning(),
                    "is-queued": isQueued() || step().phase === "syncing" || step().phase === "corrected",
                    "is-followup": !isRunning() && !isQueued() && isSkippedStep() && !step().followUpDismissed,
                    "is-skipped": !isRunning() && !isQueued() && isSkippedStep() && !!step().followUpDismissed,
                    "is-attention": !isRunning() && !isQueued() && isAttention(),
                    "is-error": !isRunning() && !isQueued() && isError(),
                    "is-cancelled": !isRunning() && !isQueued() && isCancelled(),
                  }}
                >
                  <span class="bot-track-marker">
                    <Show when={showClock()}>
                      <IconClock size={10} />
                    </Show>
                    <Show when={!isRunning() && !showClock() && !isError() && !isAttention() && !isCancelled()}>
                      <IconCheck size={10} />
                    </Show>
                    <Show when={!isRunning() && !isQueued() && isCancelled()}>
                      <IconX size={9} />
                    </Show>
                  </span>
                  <div class="bot-track-node-head">
                    <strong>{stepHeading()}</strong>
                  </div>
                  <Show when={detailText()}>
                    <p>{detailText()}</p>
                  </Show>
                  <div class="bot-track-node-foot">
                    <time datetime={new Date(stepTime()).toISOString()}>
                      {formatTimelineTime(stepTime())}
                    </time>
                    <Show when={requestedModel(step())}>
                      <span class="bot-track-model-tag">{requestedModel(step())}</span>
                    </Show>
                    <Show when={isQueued()}>
                      <button
                        type="button"
                        class="bot-cancel-wait"
                        onClick={() => void cancelQueuedTask(props.bot.id, step().id).catch(notifyError)}
                      >取消等待</button>
                    </Show>
                    <Show when={step().linked}>
                      <button
                        type="button"
                        class="bot-open-work"
                        onClick={() => openTask(step())}
                      >打开工作会话 ↗</button>
                    </Show>
                  </div>
                </li>
              );
            }}</For>
          </ol>
        </div>
      </>
    );
  };

  return (
    <aside
      class={["bot-tracker", { "is-open": props.open, "is-collapsed": !props.open }]}
      style={props.width ? { "--bot-sidebar-width": `${props.width}px` } : undefined}
      aria-label="工作事项"
    >
      <Show
        when={props.tab === "activity" && focusMatter()}
        fallback={
          <>
            {/* Dot Screenshot 1 top utility row */}
            <div class="bot-tracker-tools">
              <Show when={props.tab === "activity"} fallback={<span />}>
                <button
                  type="button"
                  class={["bot-tool-btn", { active: filterOpen() || filter() !== "all" || !!search().trim() }]}
                  aria-label="筛选事项"
                  title="筛选事项"
                  aria-pressed={filterOpen() ? "true" : "false"}
                  onClick={() => setFilterOpen(v => !v)}
                ><FilterLinesIcon /></button>
              </Show>
              <button
                type="button"
                class="bot-tool-btn is-pill-accent"
                aria-label={props.narrow ? "返回聊天" : "收起事项栏"}
                aria-expanded={props.open ? "true" : "false"}
                title={props.narrow ? "返回聊天" : "收起右侧栏"}
                onClick={props.onToggleOpen}
              ><MattersListIcon /></button>
            </div>

            <div class="bot-tracker-scroll">
              {/* Centered Dot Bot Profile Header */}
              <div class="bot-profile-head">
                <DotMascot />
                <h2 class="bot-profile-name">{props.bot.name}</h2>
                <div class="bot-profile-tabs" role="tablist" aria-label="右侧视图">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={props.tab === "activity" ? "true" : "false"}
                    class={{ active: props.tab === "activity" }}
                    onClick={() => props.onTabChange("activity")}
                  >
                    <span>活动</span>
                    <Show when={hasAttention()}><span class="bot-tab-dot is-attention" aria-hidden="true" /></Show>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={props.tab === "memory" ? "true" : "false"}
                    class={{ active: props.tab === "memory" }}
                    onClick={() => props.onTabChange("memory")}
                  >
                    <span>记忆</span>
                    <Show when={props.memoryCount > 0}><span class="bot-tab-count">{props.memoryCount}</span></Show>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={props.tab === "settings" ? "true" : "false"}
                    class={{ active: props.tab === "settings" }}
                    onClick={() => props.onTabChange("settings")}
                  >
                    <span>自定义</span>
                  </button>
                </div>
              </div>

              {/* Tab 1: 活动 (Matters List grouped by date, matching Dot Screenshot 1) */}
              <Show when={props.tab === "activity"}>
                <Show when={filterOpen()}>
                  <div class="bot-filter-drawer">
                    <div class="bot-segmented bot-matters-filters" role="group" aria-label="筛选事项">
                      <For each={["all", "active", "waiting", "done"] as const}>{f =>
                        <button
                          type="button"
                          class={{ active: filter() === f }}
                          onClick={() => setFilter(f)}
                        >{{ all: "全部", active: "进行中", waiting: "需要关注", done: "已完成" }[f]}</button>
                      }</For>
                    </div>
                    <input
                      class="bot-matter-search"
                      aria-label="搜索事项"
                      placeholder="搜索事项标题或进展…"
                      value={search()}
                      onInput={e => setSearch(e.currentTarget.value)}
                    />
                  </div>
                </Show>

                {/* Active incoming / queued Bot turns */}
                <Show when={incoming().length > 0}>
                  <section class="bot-incoming" aria-label="已收到的消息">
                    <For each={incoming()} keyed={item => item.id}>{item =>
                      <div class="bot-incoming-card">
                        <div class="bot-incoming-body">
                          <strong>{item().text}</strong>
                          <small>{item().id === props.bot.pending ? getBotLive(props.bot.id)?.phase || "已收到，正在处理" : "已收到，等待处理"}</small>
                        </div>
                        <Show when={item().id === props.bot.pending}>
                          <button type="button" aria-label="停止处理当前消息" onClick={() => void stopBotTurn(props.bot.id).catch(notifyError)}>停止</button>
                        </Show>
                      </div>
                    }</For>
                  </section>
                </Show>

                {/* Standalone unanswered ask_user questions */}
                <Show when={standaloneQuestions().length > 0}>
                  <div class="bot-date-group">
                    <div class="bot-date-heading">待你确认</div>
                    <For each={standaloneQuestions()} keyed={q => q.id}>{q =>
                      <button
                        type="button"
                        class="bot-matter-row bot-track-row is-standalone-ask"
                        data-work-status="attention"
                        onClick={() => props.onReply({
                          kind: "message", id: q().id, role: q().role, snippet: q().text.slice(0, 100), task: q().topicTask,
                        })}
                      >
                        <span class="bot-matter-thumb is-attention" aria-hidden="true">!</span>
                        <div class="bot-matter-info">
                          <div class="bot-matter-top">
                            <strong class="bot-matter-title">{q().text}</strong>
                            <Show when={q().at}>{at =>
                              <Show when={formatMatterTime(at())}>{label =>
                                <time
                                  class="bot-matter-time"
                                  datetime={new Date(at()).toISOString()}
                                  title={formatMatterFullTime(at())}
                                >{label()}</time>
                              }</Show>
                            }</Show>
                          </div>
                          <div class="bot-matter-sub">
                            <span class="bot-matter-status is-attention">需要关注</span>
                            {" · "}点击在聊天中回复
                          </div>
                        </div>
                      </button>
                    }</For>
                  </div>
                </Show>

                {/* Unfollowed appeals ("用户曾经说过但没有下文的事") */}
                <Show when={filteredFollowUps().length > 0}>
                  <section class="bot-date-group" aria-label="待跟进事项">
                    <div class="bot-date-heading">
                      <span>待跟进</span>
                      <span class="bot-date-count">{filteredFollowUps().length}</span>
                    </div>
                    <For each={filteredFollowUps()} keyed={item => item.request}>{item => {
                      const reasonLabel = () => followUpReasonLabels[item().reason];
                      const timeText = () => formatMatterTime(item().at);
                      const fullTimeText = () => formatMatterFullTime(item().at);
                      const replyToOrigin = () => props.onReply({
                        kind: "message",
                        id: item().request,
                        role: "user",
                        snippet: item().title.slice(0, 100),
                      });
                      return (
                        <div
                          class="bot-matter-row bot-track-row is-followup-item"
                          data-followup-id={item().request}
                          data-work-status="followup"
                          onClick={e => {
                            if (e.target instanceof Element && e.target.closest("button")) return;
                            replyToOrigin();
                          }}
                        >
                          <span class="bot-matter-thumb is-followup" aria-hidden="true">
                            <FollowUpFlagIcon size={16} />
                          </span>
                          <div class="bot-matter-info">
                            <div class="bot-matter-top">
                              <strong class="bot-matter-title">{item().title}</strong>
                              <Show when={timeText()}>
                                <time
                                  class="bot-matter-time"
                                  datetime={new Date(item().at).toISOString()}
                                  title={fullTimeText()}
                                >{timeText()}</time>
                              </Show>
                            </div>
                            <div class="bot-matter-sub">
                              <span class="bot-followup-badge"><FollowUpFlagIcon size={10.5} />关注</span>
                              {" "}
                              <span class="bot-matter-status is-followup">{reasonLabel()}</span>
                            </div>
                            <div class="bot-followup-actions">
                              <button
                                type="button"
                                class="bot-followup-act is-primary"
                                onClick={replyToOrigin}
                              >继续跟进</button>
                              <button
                                type="button"
                                class="bot-followup-act"
                                onClick={() => void change(props.bot.id, { kind: "dismiss_followup", request: item().request }).catch(notifyError)}
                              >不再关注</button>
                            </div>
                          </div>
                        </div>
                      );
                    }}</For>
                  </section>
                </Show>

                {/* Date-grouped Matters List (今天 / 昨天 / 更早) */}
                <For each={groupedMatters()} keyed={group => group.label} fallback={
                  <Show when={incoming().length === 0 && standaloneQuestions().length === 0 && filteredFollowUps().length === 0}>
                    <div class="bot-sidebar-empty">
                      <strong>{matters().length > 0 || allFollowUps().length > 0 ? "没有匹配的事项" : "暂无事项"}</strong>
                      <p>{matters().length > 0 || allFollowUps().length > 0 ? "试试切换筛选条件或清空搜索词。" : `在左侧和 ${props.bot.name} 沟通，所有需要执行的工作都会自动派单并按需求归类到这里。`}</p>
                    </div>
                  </Show>
                }>{group =>
                  <section class="bot-date-group">
                    <div class="bot-date-heading">{group().label}</div>
                    <For each={group().items} keyed={item => item.matter.id}>{item => {
                      const matter = () => item().matter;
                      const latestAt = () => item().latestAt;
                      const st = () => resolveMatterStatus(props.bot, matter().tasks);
                      const latest = () => latestMatterTask(matter().tasks, threadUpdatedAt());
                      const summary = () => taskSummaryText(latest());
                      const timeText = () => formatMatterTime(latestAt());
                      const fullTimeText = () => formatMatterFullTime(latestAt());
                      return (
                        <button
                          type="button"
                          class="bot-matter-row bot-track-row"
                          data-matter-id={matter().id}
                          data-work-status={st().kind}
                          onClick={() => props.onSelectMatter(matter().id)}
                        >
                          <span class={["bot-matter-thumb", "is-" + st().kind]} aria-hidden="true">
                            <Show when={st().kind === "running"}><span class="bot-thumb-spinner" /></Show>
                            <Show when={st().kind === "queued" || st().kind === "skipped"}><IconClock size={15} /></Show>
                            <Show when={st().kind === "followup"}><FollowUpFlagIcon size={16} /></Show>
                            <Show when={st().kind === "attention" || st().kind === "error"}><IconAlertCircle size={21} /></Show>
                            <Show when={st().kind === "corrected"}><IconFolder size={18} /></Show>
                            <Show when={st().kind === "done"}><IconCheck size={14} /></Show>
                            <Show when={st().kind === "cancelled"}><IconX size={13} /></Show>
                            <Show when={matter().tasks.length > 1}>
                              <span class="bot-thumb-count">{matter().tasks.length}</span>
                            </Show>
                          </span>
                          <div class="bot-matter-info">
                            <div class="bot-matter-top">
                              <strong class="bot-matter-title">{matter().title}</strong>
                              <Show when={timeText()}>
                                <time
                                  class="bot-matter-time"
                                  datetime={new Date(latestAt()).toISOString()}
                                  title={fullTimeText()}
                                >{timeText()}</time>
                              </Show>
                            </div>
                            <div class="bot-matter-sub">
                              <Show when={st().kind === "followup"}>
                                <span class="bot-followup-badge"><FollowUpFlagIcon size={10.5} />关注</span>
                                {" "}
                              </Show>
                              <span class={["bot-matter-status", "is-" + st().kind]}>{st().label}</span>
                              <Show when={summary()}>
                                {" · "}{summary().slice(0, 120)}
                              </Show>
                            </div>
                          </div>
                        </button>
                      );
                    }}</For>
                  </section>
                }</For>

                <Show when={olderTasks() > 0}>
                  <button type="button" class="bot-load-more" onClick={() => void loadOlder("tasks").catch(notifyError)}>更早的工作</button>
                </Show>
              </Show>

              {/* Tab 2: 记忆 */}
              <Show when={props.tab === "memory"}>
                <MemoryPanel bot={props.bot} />
              </Show>

              {/* Tab 3: 自定义 */}
              <Show when={props.tab === "settings"}>
                <Settings bot={props.bot} close={() => props.onTabChange("activity")} embedded />
              </Show>
            </div>
          </>
        }
      >
        {renderMatterDetail}
      </Show>
    </aside>
  );
}

/* ==========================================================================
   Bot Conversation Pane (Left Column — Dot-inspired Clean Chat)
   ========================================================================== */
function Conversation(props: {
  bot: View;
  pendingReply?: ReplyTarget;
  onReplyConsumed?: () => void;
  onFocusMatter: (matterId: string) => void;
}) {
  const id = props.bot.id;
  const draftKey = "nova.bot.draft." + id;
  const requestKey = "nova.bot.request." + id;
  const desktop = localBots();
  const targetScope = pairedBotTarget();
  let requestId = (desktop ? localStorage.getItem(requestKey) : drafts.get(id)?.request) ?? uuid();
  if (props.bot.lines.some(l => l.id === requestId) || props.bot.inbox?.some(q => q.id === requestId)) {
    if (desktop) {
      localStorage.removeItem(draftKey);
      localStorage.removeItem(requestKey);
    } else drafts.delete(id);
    requestId = uuid();
  }
  const [draft, setDraft] = createSignal((desktop ? localStorage.getItem(draftKey) : drafts.get(id)?.text) ?? "");
  const [override, setOverride] = createSignal<SessionProfile>();
  const [submitting, setSubmitting] = createSignal(false);
  let composerWrapRef: HTMLDivElement | undefined;
  const attach = createImageAttachments({
    enableFileDrop: true,
    inlineFileDrop: true,
    nativeClipboardFallback: true,
    dropTarget: () => composerWrapRef?.closest(".bot-chat-column") ?? composerWrapRef,
    busyMessage: () => submitting() ? "正在发送消息，请稍后再添加附件" : null,
  });
  const attachments = attach.images, setAttachments = attach.set;
  const [replyMenu, setReplyMenu] = createSignal("");
  const [sent, setSent] = createSignal<{ key: string; text: string; files: SessionInput["images"]; model?: SessionProfile; target?: ReplyTarget }[]>([]);
  const [replyTo, setReplyTo] = createSignal<ReplyTarget | undefined>(undefined);
  const [stopping, setStopping] = createSignal(false);
  const [sendError, setSendError] = createSignal("");
  const [copiedId, setCopiedId] = createSignal("");
  let copyTimer: number | undefined;
  onCleanup(() => window.clearTimeout(copyTimer));
  const copyMessage = (lineId: string, text: string) => {
    void navigator.clipboard?.writeText(text).then(() => {
      setCopiedId(lineId);
      window.clearTimeout(copyTimer);
      copyTimer = window.setTimeout(() => {
        if (copiedId() === lineId) setCopiedId("");
      }, 1600);
    }).catch(() => {});
  };
  const live = () => getBotLive(id);
  const [scrolledUp, setScrolledUp] = createSignal(false);
  let composerInput: HTMLTextAreaElement | undefined;
  const resizeComposer = () => {
    const el = composerInput;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = Math.min(160, Math.max(34, el.scrollHeight)) + "px";
  };
  createEffect(draft, () => { queueMicrotask(resizeComposer); });
  const update = (v: string) => {
    if (draft() !== v) requestId = uuid();
    setDraft(v);
    if (!desktop) {
      if (!targetScope || targetScope !== pairedBotTarget()) return;
      if (v && !sensitive(v)) drafts.set(id, { request: requestId, text: v });
      else drafts.delete(id);
      return;
    }
    if (v) localStorage.setItem(requestKey, requestId);
    else localStorage.removeItem(requestKey);
    if (v && !sensitive(v)) localStorage.setItem(draftKey, v);
    else localStorage.removeItem(draftKey);
  };
  const restoredRequest = requestId, restoredText = draft();
  if (desktop && restoredText) void storedUserLine(id, restoredRequest).then(committed => {
    if (committed && requestId === restoredRequest && draft() === restoredText) update("");
  }).catch(() => {});
  const pickReply = (target: ReplyTarget) => {
    setReplyMenu("");
    setReplyTo(target);
    composerInput?.focus();
  };
  createEffect(() => props.pendingReply, target => {
    if (!target) return;
    pickReply(target);
    props.onReplyConsumed?.();
  });
  const submit = async () => {
    const session = remoteSession();
    if (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(id))) return;
    const input = draft(), model = override(), key = requestId, target = replyTo(), files = attachments();
    if (attach.reading()) {
      showToast("附件读取中，请稍候再发送");
      return;
    }
    if (submitting() || (!input.trim() && !files.length)) return;
    setSubmitting(true);
    setSendError("");
    let cleared = false;
    const handleAccepted = () => {
      if (cleared) return;
      cleared = true;
      stick = true;
      if (files.length) {
        const imageUrls = files
          .filter(f => f.mimeType?.startsWith("image/") && f.data)
          .map(f => `data:${f.mimeType};base64,${f.data}`);
        if (imageUrls.length) sentImagePreviews.set(key, imageUrls);
        setSent(prev => [...prev, { key, text: input, model, files, target }]);
      }
      if (requestId === key && draft() === input && session === remoteSession()) update("");
      if (attachments() === files) setAttachments([]);
      if (override() === model) setOverride(undefined);
      if (replyTo() === target) setReplyTo(undefined);
      requestAnimationFrame(() => scrollToBottom(true));
    };
    try {
      if (await send(id, input.trim() || "请在工作会话中处理这些附件。", model, key, files, target, handleAccepted)) {
        handleAccepted();
      }
    } catch (e) {
      if (session === remoteSession() && !cleared) setSendError(e instanceof Error ? e.message : String(e));
    } finally { setSubmitting(false); }
  };
  const routeChoiceResolution = (lineId: string) => {
    const idx = props.bot.lines.findIndex(m => m.id === lineId);
    if (idx < 0) return { answered: false, chosenId: "" };
    const laterUser = props.bot.lines.slice(idx + 1).find(m => m.role === "user");
    if (!laterUser) return { answered: false, chosenId: "" };
    const chosenId = laterUser.replyTo && laterUser.replyTo.kind !== "message" ? laterUser.replyTo.id : "";
    return { answered: true, chosenId };
  };
  const chooseRouteOption = async (
    choice: NonNullable<View["lines"][number]["routeChoices"]>,
    target: ReplyTarget,
  ) => {
    const session = remoteSession();
    if (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(id))) return;
    const origIdx = props.bot.lines.findIndex(m => m.id === choice.request && m.role === "user");
    const original = origIdx >= 0 ? props.bot.lines[origIdx] : undefined;
    const files = attachments();
    if (choice.hasAttachments && !files.length) {
      if (!draft() && original) update(original.text);
      setSendError("如需包含原附件，请重新添加后发送。");
      pickReply(target);
      return;
    }
    if (submitting()) return;
    const typed = draft().trim();
    const text = typed || original?.text?.trim();
    if (!text) {
      pickReply(target);
      return;
    }
    const model = override();
    const key = uuid();
    setSubmitting(true);
    setSendError("");
    let cleared = false;
    const handleAccepted = () => {
      if (cleared) return;
      cleared = true;
      stick = true;
      if (files.length) setSent(prev => [...prev, { key, text, model, files, target }]);
      if (typed && draft().trim() === typed && session === remoteSession()) update("");
      if (attachments() === files) setAttachments([]);
      if (override() === model) setOverride(undefined);
      setReplyTo(undefined);
      requestAnimationFrame(() => scrollToBottom(true));
    };
    try {
      if (await send(id, text, model, key, files, target, handleAccepted)) {
        handleAccepted();
      }
    } catch (e) {
      if (session === remoteSession() && !cleared) setSendError(e instanceof Error ? e.message : String(e));
    } finally { setSubmitting(false); }
  };
  createEffect(() => {
    if (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(id))) return;
    return sent().flatMap(info => {
      const turn = props.bot.lines.find(l => l.id === info.key);
      if (!turn || props.bot.pending === info.key ||
        (!turn.filesForwarded && props.bot.tasks.some(t => t.request === info.key && (t.phase === "starting" || t.phase === "queued")))) return [];
      return [{ info, forwarded: !!turn.filesForwarded }];
    });
  }, settled => {
    if (!settled?.length) return;
    setSent(prev => prev.filter(item => !settled.some(s => s.info.key === item.key)));
    for (const { info, forwarded } of settled) {
      if (forwarded) continue;
      if (!draft() && !attachments().length && !replyTo()) {
        update(info.text); setAttachments(info.files); setOverride(info.model); setReplyTo(info.target);
        setSendError("附件仍在草稿中，尚未确认交给工作会话。");
      } else setSendError("上一条消息的附件未确认送达，请核对后重新添加。");
    }
  });
  const choose = (task: Task, open = true) => openBotTask(props.bot, task, targetScope, desktop, open);
  let history!: HTMLDivElement;
  let historyInner!: HTMLDivElement;
  let stick = !scrollPositions.has(id);
  let lastScrollTop = 0;
  let lastScrollHeight = 0;
  let lastClientHeight = 0;
  let expectedScrollTop: number | undefined;
  let bottomTop = -1;
  let bottomScrollHeight = -1;
  let bottomClientHeight = -1;
  // Opening a work tab can shrink the chat from full stage to a narrow
  // column. Anchor a message (or the actual link inside a long message)
  // rather than a pixel count in the old layout. Keep stable keyed rows so
  // selection updates never tear down DOM nodes or clamp scrollTop.
  type ReadingAnchor = { line: string; offset: number; width: number; link?: string };
  let reading: ReadingAnchor | undefined;
  let clickedAnchor: ReadingAnchor | undefined;
  const captureAnchor = (link?: HTMLElement): ReadingAnchor | undefined => {
    if (!history?.clientHeight) return;
    const top = history.getBoundingClientRect().top;
    let row = link?.closest<HTMLElement>("[data-line-id]");
    if (!row) {
      // History may contain many prepended pages. Locate the first visible
      // row without scanning the entire transcript on each scroll event.
      const children = historyInner.children;
      let lo = 0, hi = children.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        if (children[mid].getBoundingClientRect().bottom <= top) lo = mid + 1;
        else hi = mid;
      }
      row = children[lo] as HTMLElement | undefined;
    }
    const line = row?.dataset.lineId;
    if (!line || !row) return;
    return {
      line, width: history.clientWidth, offset: (link ?? row).getBoundingClientRect().top - top,
      link: link?.dataset.openThread,
    };
  };
  const rememberReading = (link?: HTMLElement) => {
    reading = undefined;
    clickedAnchor = undefined;
    if (!history?.clientHeight) return;
    if (stick) {
      if (link) clickedAnchor = captureAnchor(link);
      return;
    }
    reading = captureAnchor(link);
  };
  const restoreReading = () => {
    if (!reading || !history.clientHeight) return;
    // Compositor wheel scrolling can advance scrollTop before onScroll runs.
    // When width did not reflow, never pull an active user scroll back to the old anchor.
    if (history.clientWidth === reading.width && Math.abs(history.scrollTop - lastScrollTop) > 0.5) {
      lastScrollTop = history.scrollTop;
      lastScrollHeight = history.scrollHeight;
      lastClientHeight = history.clientHeight;
      rememberReading();
      return;
    }
    const row = historyInner.querySelector<HTMLElement>(`[data-line-id="${CSS.escape(reading.line)}"]`);
    if (!row) return rememberReading();
    const target = reading.link ? row.querySelector(`[data-open-thread="${CSS.escape(reading.link)}"]`) ?? row : row;
    const delta = target.getBoundingClientRect().top - history.getBoundingClientRect().top - reading.offset;
    if (Math.abs(delta) > 0.5) {
      const before = history.scrollTop;
      history.scrollTop += delta;
      if (history.scrollTop !== before) expectedScrollTop = history.scrollTop;
    }
    lastScrollTop = history.scrollTop;
    lastScrollHeight = history.scrollHeight;
    lastClientHeight = history.clientHeight;
    reading.width = history.clientWidth;
  };
  const scrollToBottom = (force = false) => {
    if (!history?.isConnected || pageBusy()) return;
    if (!force && !stick) return;
    const sh = history.scrollHeight;
    const ch = history.clientHeight;
    const max = Math.max(0, sh - ch);
    if (force) {
      stick = true;
      reading = undefined;
      clickedAnchor = undefined;
      setScrolledUp(false);
    }
    if (max <= 0) {
      bottomTop = 0;
      bottomScrollHeight = sh;
      bottomClientHeight = ch;
      lastScrollTop = history.scrollTop;
      lastScrollHeight = sh;
      lastClientHeight = ch;
      return;
    }
    if (bottomTop >= 0 && Math.abs(history.scrollTop - bottomTop) <= 0.01 && sh === bottomScrollHeight && ch === bottomClientHeight) {
      lastScrollTop = history.scrollTop;
      lastScrollHeight = sh;
      lastClientHeight = ch;
      return;
    }
    if (!force && max - history.scrollTop <= 2) {
      lastScrollTop = history.scrollTop;
      lastScrollHeight = sh;
      lastClientHeight = ch;
      return;
    }
    const before = history.scrollTop;
    if (before < sh) history.scrollTop = sh;
    const after = history.scrollTop;
    bottomTop = after;
    bottomScrollHeight = sh;
    bottomClientHeight = ch;
    lastScrollHeight = sh;
    lastClientHeight = ch;
    if (after !== before) expectedScrollTop = after;
    lastScrollTop = after;
  };
  onSettled(() => {
    const saved = scrollPositions.get(id);
    if (saved !== undefined && !stick) {
      const before = history.scrollTop;
      history.scrollTop = saved;
      if (history.scrollTop !== before) expectedScrollTop = history.scrollTop;
      lastScrollTop = history.scrollTop;
      lastScrollHeight = history.scrollHeight;
      lastClientHeight = history.clientHeight;
      rememberReading();
    } else {
      scrollToBottom(true);
    }
    const onWheel = (e: WheelEvent) => {
      if (e.deltaY < 0 && stick) {
        stick = false;
        clickedAnchor = undefined;
        if (!reading) reading = captureAnchor();
      }
    };
    history.addEventListener("wheel", onWheel, { passive: true });
    const ro = new ResizeObserver(() => {
      if (pageBusy()) return;
      const sh = history.scrollHeight;
      const ch = history.clientHeight;
      if (stick) {
        const pending = clickedAnchor;
        if (pending && history.clientWidth !== pending.width) {
          clickedAnchor = undefined;
          const row = historyInner.querySelector<HTMLElement>(`[data-line-id="${CSS.escape(pending.line)}"]`);
          const target = row && (pending.link ? row.querySelector<HTMLElement>(`[data-open-thread="${CSS.escape(pending.link)}"]`) ?? row : row);
          if (sh !== lastScrollHeight || ch !== lastClientHeight) {
            bottomTop = -1;
            scrollToBottom(true);
          }
          if (target) {
            const hr = history.getBoundingClientRect();
            const tr = target.getBoundingClientRect();
            if (tr.top < hr.top + 8 || tr.bottom > hr.bottom - 8) {
              stick = false;
              reading = pending;
              restoreReading();
              const max = Math.max(0, history.scrollHeight - history.clientHeight);
              setScrolledUp(max - history.scrollTop >= 120);
            }
          }
          return;
        }
        if (sh !== lastScrollHeight || ch !== lastClientHeight) {
          bottomTop = -1;
          scrollToBottom(true);
        }
      } else {
        restoreReading();
      }
    });
    if (historyInner) ro.observe(historyInner);
    ro.observe(history);
    return () => {
      history.removeEventListener("wheel", onWheel);
      ro.disconnect();
    };
  });
  onCleanup(() => { if (stick) scrollPositions.delete(id); else scrollPositions.set(id, history.scrollTop); });
  const pageSize = 24;
  const [fromId, setFromId] = createSignal("");
  const [pageBusy, setPageBusy] = createSignal(false);
  const startAt = createMemo(() => {
    const lines = props.bot.lines;
    const anchor = fromId(), found = anchor ? lines.findIndex(l => l.id === anchor) : -1;
    return found >= 0 ? found : Math.max(0, lines.length - pageSize);
  });
  const rows = createMemo(() => props.bot.lines.slice(startAt()));
  const moreLines = () => !!(startAt() || (desktop ? localUnread(id) : unreadLines()));
  createEffect(
    () => [props.bot.lines.length, props.bot.lines.at(-1)?.id, props.bot.pending, props.bot.inbox?.length, live()?.preview?.length, live()?.phase, live()?.tools?.length] as const,
    (next, prev) => {
      if (prev === undefined || next.every((v, i) => v === prev[i])) return;
      if (stick) requestAnimationFrame(() => scrollToBottom());
    },
  );
  const older = async () => {
    if (pageBusy() || !moreLines() || !history) return;
    setPageBusy(true);
    stick = false;
    const first = rows()[0]?.id;
    const anchor = () => Array.from(history.querySelectorAll<HTMLElement>("[data-line-id]")).find(n => n.dataset.lineId === first);
    const top = anchor()?.getBoundingClientRect().top;
    try {
      if (first) setFromId(first);
      if (startAt() < pageSize) {
        if (desktop && localUnread(id)) await loadLocalHistory(id);
        else if (!desktop && unreadLines()) await loadOlder("history");
      }
      const ix = props.bot.lines.findIndex(l => l.id === first);
      const next = props.bot.lines[Math.max(0, ix - pageSize)]?.id;
      if (next) setFromId(next);
      await new Promise<void>(resolve => requestAnimationFrame(() => {
        const after = anchor()?.getBoundingClientRect().top;
        if (history.isConnected && top !== undefined && after !== undefined) {
          history.scrollTop += after - top;
          expectedScrollTop = lastScrollTop = history.scrollTop;
          lastScrollHeight = history.scrollHeight;
          lastClientHeight = history.clientHeight;
        }
        resolve();
      }));
    } finally {
      setPageBusy(false);
      if (history.isConnected) rememberReading();
    }
  };
  const requests = () => state.permissions.filter(p =>
    props.bot.tasks.some(t => t.id === p.threadId && active(t))
    || (props.bot.brainThreadId && p.threadId === props.bot.brainThreadId));
  createEffect(
    () => {
      const brainId = props.bot.brainThreadId;
      return !desktop && readyToWrite(id) && brainId && waiting().includes(brainId) && !state.permissions.some(p => p.threadId === brainId) ? brainId : "";
    },
    brainId => {
      if (brainId) void restoreApproval(id, brainId).catch(() => {});
    },
  );
  const applySuggestion = (text: string) => {
    update(text);
    composerInput?.focus();
  };

  return <>
    <div class="bot-history" role="log" ref={history} onScroll={() => {
      if (!history.clientHeight || pageBusy()) return;
      const top = history.scrollTop;
      const sh = history.scrollHeight;
      const ch = history.clientHeight;
      const max = Math.max(0, sh - ch);
      // A restoration is not a gesture to resume following or load a page.
      // Browsers can clamp scrollTop before ResizeObserver runs when
      // widening the chat. Keep the old anchor through that scroll event.
      if (!stick && reading && reading.width !== history.clientWidth) return;
      const unchanged = Math.abs(top - lastScrollTop) <= 0.01;
      const clamped =
        (expectedScrollTop !== undefined && top < expectedScrollTop && max - top <= 2)
        || (stick && (sh < lastScrollHeight || ch > lastClientHeight) && top < lastScrollTop && max - top <= 2);
      const user = !unchanged && !clamped && (expectedScrollTop === undefined || Math.abs(top - expectedScrollTop) > 1);
      expectedScrollTop = undefined;
      if (!user) {
        lastScrollTop = top;
        lastScrollHeight = sh;
        lastClientHeight = ch;
        return;
      }
      const gap = max - top;
      stick = resolveUserScrollStick(lastScrollTop, top, max);
      if (stick || gap < 48) {
        setScrolledUp(false);
      } else if (top < lastScrollTop - 0.5 || gap >= 120) {
        setScrolledUp(true);
      }
      lastScrollTop = top;
      lastScrollHeight = sh;
      lastClientHeight = ch;
      rememberReading();
      if (!stick && !fromId() && rows().length) setFromId(rows()[0].id);
      if (top < 12 && !stick && moreLines()) void older().catch(notifyError);
    }}>
      <div class="bot-history-inner" ref={historyInner}>
        <Show when={!props.bot.lines.length}>
          <div class="bot-empty">
            <DotMascot />
            <h3>和 {props.bot.name} 聊聊</h3>
            <p>随时沟通想法、查询历史会话，或把需要处理的工作直接交给我派单并跟踪任务链。</p>
            <div class="bot-empty-suggestions">
              <button type="button" onClick={() => applySuggestion("帮我查一下最近的相关历史会话")}>查历史会话</button>
              <button type="button" onClick={() => applySuggestion("我们先随便聊聊一个新想法")}>聊聊想法</button>
              <button type="button" onClick={() => applySuggestion("帮我排查并处理：")}>派发新事项</button>
            </div>
          </div>
        </Show>
        <Show when={moreLines()}><button class="bot-load-more" onClick={() => void older().catch(notifyError)}>显示更早的消息</button></Show>
        <For each={rows()} keyed={l => l.id}>{(l, idx) => {
          const prevSameRole = () => idx() > 0 && rows()[idx() - 1]?.role === l().role;
          const linkedTask = createMemo(() => {
            const tid = l().task;
            return tid ? props.bot.tasks.find(t => t.id === tid) : undefined;
          });
          // Consecutive updates for one session share the last row's controls.
          const footerTask = () => {
            const cur = l();
            const next = rows()[idx() + 1];
            if (cur.workUpdate && next?.role === "assistant" && next.task === cur.task) return;
            return linkedTask();
          };
          const lineReplied = () => !!linkedTask()?.answeredBy || isAskReplied(props.bot, l().id);
          const lineSkipped = () => !lineReplied() && isAskSkipped(props.bot, l());
          const notice = createMemo(() => workNotice(l(), linkedTask(), lineSkipped()), {
            equals: (a, b) =>
              a === b || (!!a && !!b && a.kind === b.kind && a.label === b.label && a.title === b.title && a.body === b.body),
          });
          const noticeTitle = () => {
            const title = notice()?.title, task = footerTask();
            return task && taskMatter(task).title === title ? "" : title;
          };
          const previews = () => sentImagePreviews.get(l().id) ?? [];
          return (
            <div
              class={[
                "bot-msg-row",
                "bot-msg-row-" + l().role,
                {
                  "is-grouped": prevSameRole(),
                  "bot-show-actions": replyMenu() === l().id,
                  "is-latest-assistant": l().role === "assistant" && idx() === rows().length - 1,
                },
              ]}
              data-line-id={l().id}
            >
              <Show when={l().role === "user"}>
                {(() => {
                  const isFollowed = () => !!props.bot.followUps?.some(f => f.request === l().id);
                  const canToggleFollowUp = () => {
                    const cur = l();
                    if (isFollowed()) return true;
                    if (cur.preference || props.bot.pending === cur.id) return false;
                    if (props.bot.tasks.some(t => t.request === cur.id || t.priorRequests?.includes(cur.id))) return false;
                    return !sensitive(cur.text) && !!cur.text.trim();
                  };
                  return (
                    <div class="bot-user-stack">
                      <Show when={previews().length > 0}>
                        <div class="bot-user-images">
                          <For each={previews()}>{src =>
                            <img class="bot-user-image" src={src} alt="上传图片" />
                          }</For>
                        </div>
                      </Show>
                      <div class="bot-user-bubble-line">
                        <div class={["bot-user-actions", { "has-followed": isFollowed() }]}>
                          <Show when={canToggleFollowUp()}>
                            <button
                              type="button"
                              class={["bot-msg-action", "bot-followup-toggle", { "is-followed": isFollowed() }]}
                              aria-label={isFollowed() ? "取消关注" : "标为关注"}
                              aria-pressed={isFollowed() ? "true" : "false"}
                              title={isFollowed() ? "已标为关注（点击取消关注）" : "标为关注（放入事项待跟进）"}
                              onClick={() => {
                                const cur = l();
                                if (isFollowed()) {
                                  void change(id, { kind: "dismiss_followup", request: cur.id }).catch(notifyError);
                                } else {
                                  void markFollowUp(id, cur.id).catch(notifyError);
                                }
                              }}
                            ><FollowUpFlagIcon size={13} /></button>
                          </Show>
                          <button
                            type="button"
                            class="bot-msg-action bot-reply-btn"
                            aria-label="回复"
                            title="引用回复此消息"
                            onClick={() => {
                              const cur = l();
                              pickReply({ kind: "message", id: cur.id, role: cur.role, snippet: cur.text.slice(0, 120), task: cur.task ?? cur.topicTask });
                            }}
                          ><ReplyIcon /></button>
                        </div>
                        <article
                          tabindex={0}
                          onKeyDown={e => { if (e.target !== e.currentTarget) return; if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setReplyMenu(l().id); } if (e.key === "Escape") setReplyMenu(""); }}
                          class={["bot-user", { "bot-show-actions": replyMenu() === l().id }]}
                          onContextMenu={e => { if (window.getSelection()?.toString()) return; e.preventDefault(); setReplyMenu(l().id); }}
                          onClick={e => { if (e.target instanceof Element && !e.target.closest("button, input, select, textarea, label") && !window.getSelection()?.toString()) setReplyMenu(replyMenu() === l().id ? "" : l().id); }}
                        >
                          <Show when={l().replyTo}>{ref =>
                            <div class="bot-quote-ref">
                              {ref().kind === "message" && props.bot.lines.find(m => m.id === ref().id)?.askForm
                                ? props.bot.lines.find(m => m.id === ref().id)?.text : replyLabel(ref(), props.bot.name)}
                            </div>
                          }</Show>
                          <div class="bot-msg-body">{l().text}</div>
                          <Show when={!!l().attachmentCount && previews().length === 0}>
                            <div class="bot-attach-pill">📎 {l().attachmentCount} 个附件</div>
                          </Show>
                        </article>
                      </div>
                    </div>
                  );
                })()}
              </Show>

              <Show when={l().role === "assistant"}>
                <div class="bot-assistant-bubble-line">
                  <article
                    tabindex={0}
                    onKeyDown={e => { if (e.target !== e.currentTarget) return; if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setReplyMenu(l().id); } if (e.key === "Escape") setReplyMenu(""); }}
                    class={["bot-assistant", {
                      "bot-show-actions": replyMenu() === l().id,
                      "bot-work-update": !!l().workUpdate,
                      "bot-dispatch": l().workUpdate === "dispatch",
                    }]}
                    data-work-status={notice()?.kind}
                    onContextMenu={e => { if (window.getSelection()?.toString()) return; e.preventDefault(); setReplyMenu(l().id); }}
                    onClick={e => { if (e.target instanceof Element && !e.target.closest("button, input, select, textarea, label") && !window.getSelection()?.toString()) setReplyMenu(replyMenu() === l().id ? "" : l().id); }}
                  >
                    <Show when={l().replyTo}>{ref =>
                      <div class="bot-quote-ref">
                        {ref().kind === "message" && props.bot.lines.find(m => m.id === ref().id)?.askForm
                          ? props.bot.lines.find(m => m.id === ref().id)?.text : replyLabel(ref(), props.bot.name)}
                      </div>
                    }</Show>
                    <Show when={l().workUpdate === "dispatch"}><IconClock size={14} class="bot-dispatch-icon" /></Show>
                    <Show when={notice()}>{n =>
                      <div class="bot-notice-heading">
                        <span class="bot-notice-badge">
                          <Show when={n().kind === "attention" || n().kind === "error"}><IconAlertCircle size={15} /></Show>
                          <Show when={n().kind === "corrected"}><IconFolder size={15} /></Show>
                          <Show when={n().kind === "done"}><IconCheck size={14} /></Show>
                          <Show when={n().kind === "cancelled"}><IconX size={13} /></Show>
                          {n().label}
                        </span>
                        <Show when={noticeTitle()}>{title => <strong>{title()}</strong>}</Show>
                      </div>
                    }</Show>
                    <div class="bot-msg-body"><Markdown text={notice()?.body ?? l().text} botReply /></div>
                    <Show when={!!l().retryRequest && props.bot.lines.find(item => item.id === l().retryRequest && item.role === "user")}>{original =>
                      <div class="bot-msg-footer">
                        <button class="bot-link" disabled={!!draft() || !!replyTo() || submitting()}
                          onClick={() => {
                            update(original().text);
                            setReplyTo(original().replyTo);
                            composerInput?.focus();
                          }}>重新填入原消息</button>
                      </div>
                    }</Show>
                    <Show when={l().routeChoices}>{choice => {
                      const st = () => routeChoiceResolution(l().id);
                      const busyNow = () => submitting() || (!desktop && !readyToWrite(id));
                      return (
                        <div class="bot-route-options" aria-label="选择要追加的工作">
                          <For each={choice().candidates} keyed={target => target.id}>{target =>
                            <button
                              type="button"
                              class={{ "is-chosen": st().chosenId === target().id }}
                              disabled={st().answered || busyNow()}
                              onClick={() => void chooseRouteOption(choice(), target())}
                            >{target().title}</button>
                          }</For>
                        </div>
                      );
                    }}</Show>
                    <For each={l().historyMatches} keyed={match => match.id}>{match =>
                      <button type="button" class="bot-history-hit" data-open-thread={match().id} onClick={e => {
                        rememberReading(e.currentTarget);
                        void activateTab(match().id, { exactThread: true })
                          .then(() => {
                            if (matchMedia("(max-width: 720px)").matches || isMobileViewport()) setCollapsed(true);
                          })
                          .catch(notifyError);
                      }}>
                        <strong>{match().title} ↗</strong>
                        <Show when={match().snippet}><small>{match().snippet}</small></Show>
                      </button>
                    }</For>
                    <Show when={l().askForm}>{form =>
                      <AskFormCard
                        form={form()}
                        disabled={submitting() || (!desktop && !readyToWrite(id))}
                        alreadySubmitted={lineReplied()}
                        alreadySkipped={isAskSkipped(props.bot, l())}
                        onSkip={async () => {
                          const cur = l();
                          await change(id, { kind: "skip_ask", line: cur.id, ...(cur.task ? { task: cur.task } : {}) });
                        }}
                        onSubmit={async text => {
                          const cur = l();
                          if (!await send(id, text, undefined, uuid(), [], {
                            kind: "message",
                            id: cur.id,
                            role: cur.role,
                            snippet: cur.text.slice(0, 100),
                            task: cur.task ?? cur.topicTask,
                          }, () => {})) throw Error("本次回答未发送，请重试。");
                        }}
                      />
                    }</Show>
                  </article>
                  <div class="bot-msg-actions">
                    <button
                      type="button"
                      class="bot-msg-action bot-reply-btn"
                      aria-label="回复"
                      title="引用回复此消息"
                      onClick={() => {
                        const cur = l();
                        pickReply({ kind: "message", id: cur.id, role: cur.role, snippet: cur.text.slice(0, 120), task: cur.task ?? cur.topicTask });
                      }}
                    ><ReplyIcon /></button>
                    <button
                      type="button"
                      class={["bot-msg-action", { "is-copied": copiedId() === l().id }]}
                      aria-label="复制"
                      title={copiedId() === l().id ? "已复制" : "复制消息内容"}
                      onClick={() => copyMessage(l().id, l().text)}
                    >
                      <Show when={copiedId() === l().id} fallback={<CopyIcon />}>
                        <CheckIcon />
                      </Show>
                    </button>
                  </div>
                </div>
                <Show when={footerTask()}>{task =>
                  <div class="bot-msg-links">
                    <button
                      type="button"
                      class="bot-matter-chip"
                      title="在右侧查看任务链进度"
                      onClick={() => props.onFocusMatter(taskMatter(task()).id)}
                    >
                      <IconFolder size={13} />
                      <span>{taskMatter(task()).title}</span>
                    </button>
                    <Show when={queued(task())}>
                      <span class="bot-wait-pill">等待前置</span>
                      <button
                        type="button"
                        class="bot-cancel-wait"
                        onClick={() => void cancelQueuedTask(id, task().id).catch(notifyError)}
                      >取消等待</button>
                    </Show>
                    <Show when={task().linked}>
                      <button type="button" class="bot-link" data-open-thread={task().id} onClick={e => {
                        rememberReading(e.currentTarget);
                        void choose(task()).catch(notifyError);
                      }}>打开工作会话 ↗</button>
                    </Show>
                  </div>
                }</Show>
              </Show>
            </div>
          );
        }}</For>
        <For each={props.bot.inbox ?? []} keyed={item => item.id}>{item =>
          <article class="bot-user bot-enqueued" data-line-id={item().id}>
            <div class="bot-msg-body">{item().text}</div><small>已收到</small>
          </article>
        }</For>
        <Show when={props.bot.pending || live()?.phase}>
          <Show when={live()?.preview}>
            <article class="bot-assistant bot-live-stream" aria-live="polite">
              <div class="bot-msg-body"><Markdown text={live()!.preview!} botReply /></div>
            </article>
          </Show>
          <div class="bot-pending-pill" aria-live="polite">
            <span class="bot-pulse-dot" />
            <span>{live()?.phase || "已收到，正在处理…"}</span>
          </div>
        </Show>
      </div>
    </div>

    <Show when={requests().length > 0 || props.bot.tasks.some(t => t.linked && waiting().includes(t.id) && !requests().some(p => p.threadId === t.id))}>
      <div class="bot-requests-wrap">
        <div class="bot-requests">
          <For each={requests()} keyed={p => p.requestKey}>{p =>
            <div class="bot-inline-approval">
              <Show when={!p().questions} fallback={<PermissionCard req={p()} />}>
                <div class="bot-approval-head">
                  <strong>需要确认 · {p().toolCall?.title || "执行操作"}</strong>
                  <Show when={props.bot.tasks.find(t => t.id === p().threadId && t.linked)}>{task =>
                    <button type="button" class="bot-inline-action" onClick={() => {
                      if (!stick && !reading) rememberReading();
                      void choose(task()).catch(notifyError);
                    }}>查看会话 ↗</button>
                  }</Show>
                </div>
                <Show when={p().toolCall?.rawInput}>{raw =>
                  <pre class="bot-approval-preview">{typeof raw() === "string" ? (raw() as string) : JSON.stringify(raw()).slice(0, 220)}</pre>
                }</Show>
                <div class="bot-row bot-approval-actions">
                  <For each={p().options} keyed={opt => opt.optionId}>{opt =>
                    <button
                      type="button"
                      class={["bot-approval-btn", opt().kind.startsWith("allow") ? "allow" : opt().kind.startsWith("reject") ? "reject" : ""]}
                      onClick={() => void respondBotApproval(id, p().requestKey, opt().optionId).catch(notifyError)}
                    >{opt().name}</button>
                  }</For>
                </div>
              </Show>
            </div>
          }</For>
          <For each={props.bot.tasks.filter(t => t.linked && waiting().includes(t.id) && !requests().some(p => p.threadId === t.id))} keyed={t => t.id}>{t =>
            <div class="bot-inline-approval bot-inline-approval-compact">
              <span>「{t().title}」正在等待你的确认</span>
              <button type="button" class="bot-primary" onClick={() => {
                if (!stick && !reading) rememberReading();
                void choose(t()).catch(notifyError);
              }}>加载审批 ↗</button>
            </div>
          }</For>
        </div>
      </div>
    </Show>

    <div class="bot-composer-wrap" ref={composerWrapRef}>
      <Show when={scrolledUp()}>
        <button type="button" class="bot-scroll-bottom" onClick={() => scrollToBottom(true)} aria-label="回到底部">↓ 回到最新</button>
      </Show>
      <div
        class={["bot-composer", { "is-dragging": attach.dragging() }]}
        onDragEnter={attach.onDragEnter}
        onDragOver={attach.onDragOver}
        onDragLeave={attach.onDragLeave}
        onDrop={attach.onDrop}
      >
        <Show when={attach.dragging()}>
          <div class="bot-drop-hint" aria-hidden="true">放开以添加附件</div>
        </Show>
        <Show when={sendError()}><small class="bot-model bot-send-error" role="alert">{sendError()}</small></Show>
        <Show when={replyTo()}>{target =>
          <div class="bot-reply-banner">
            <ReplyIcon />
            <span>{replyLabel(target(), props.bot.name)}</span>
            <button type="button" aria-label="取消回复引用" title="取消引用 (Esc)" onClick={() => setReplyTo(undefined)}><IconX size={12} /></button>
          </div>
        }</Show>
        <ImageAttachmentStrip images={attachments()} onRemove={attach.remove} />
        <div class="bot-row bot-composer-bar">
          <button type="button" class="bot-icon-btn bot-attach-btn" aria-label="添加附件" title="添加图片或文件" onClick={() => void attach.pickFiles().catch(notifyError)}><IconPlus size={20} /></button>
          <textarea
            ref={composerInput}
            aria-label="Bot 消息"
            value={draft()}
            rows={1}
            maxlength={12000}
            placeholder="发送消息"
            onPaste={attach.onPaste}
            onInput={e => update(e.currentTarget.value)}
            onKeyDown={e => {
              if (e.key === "Escape" && replyTo()) {
                e.preventDefault();
                setReplyTo(undefined);
                return;
              }
              if (e.key === "Enter" && !e.isComposing && !e.shiftKey) {
                e.preventDefault(); e.stopPropagation();
                if (!e.repeat) void submit();
              }
            }}
          />
          <Show when={props.bot.pending}>
            <button
              type="button"
              class="bot-stop-btn"
              aria-label="停止回复"
              title="停止回复"
              disabled={(!desktop && !readyToWrite(id)) || stopping()}
              onClick={() => {
                if (stopping()) return;
                setStopping(true);
                void stopBotTurn(id).catch(notifyError).finally(() => setStopping(false));
              }}
            ><IconStop size={11} /></button>
          </Show>
          <button
            class="composer-btn send bot-send-btn"
            aria-label="发送给 Bot"
            title="发送"
            disabled={(!desktop && !readyToWrite(id)) || (!draft().trim() && !attachments().length) || submitting() || attach.reading()}
            onClick={() => void submit()}
          ><IconSend size={16} /></button>
        </div>
      </div>
    </div>
  </>;
}

export const MIN_BOT_CHAT_WIDTH = 380;
const DEFAULT_SPLIT_WIDTH = 640;
const MIN_SPLIT_WIDTH = 384;
const MAX_SPLIT_WIDTH = 1080;
const MIN_SIDEBAR_WIDTH = 232;
const MAX_SIDEBAR_WIDTH = 460;
const SIDEBAR_RESIZER_WIDTH = 4;
export const MIN_INLINE_MATTERS_PANE_WIDTH =
  MIN_BOT_CHAT_WIDTH + MIN_SIDEBAR_WIDTH + SIDEBAR_RESIZER_WIDTH;

function estimatePaneInnerWidth(fullStage: boolean, savedPaneWidth: number | null): number {
  if (typeof window === "undefined") return DEFAULT_SPLIT_WIDTH;
  const vw = window.innerWidth;
  if (vw <= 720 || document.documentElement.hasAttribute("data-mobile")) return vw;
  if (fullStage) return Math.max(0, vw - 52);
  const desired = savedPaneWidth ?? Math.min(740, Math.max(580, Math.round(vw * 0.48)));
  const hostMax = Math.min(MAX_SPLIT_WIDTH, Math.round(vw * 0.82), vw - 300);
  return Math.max(MIN_BOT_CHAT_WIDTH, Math.min(desired, Math.max(MIN_SPLIT_WIDTH, hostMax)) - 1);
}

function readSavedWidth(key: string, min: number, max: number): number | null {
  try {
    const raw = localStorage.getItem(key);
    const n = raw ? Number(raw) : NaN;
    return Number.isFinite(n) && n >= min && n <= max ? n : null;
  } catch {
    return null;
  }
}

function RemoteReadError() {
  return <Show when={notice()}>
    <div class="bot-read-error" role="alert">
      <span>{notice()}</span>
      <button type="button" onClick={() => void sync()}>重试</button>
    </div>
  </Show>;
}

/* ==========================================================================
   Individual Bot Pane: Left = Chat Window, Right = Collapsible Dot Matters Sidebar
   ========================================================================== */
function BotPane(props: { id: string; single: boolean; fullStage: boolean }) {
  let paneRef: HTMLElement | undefined;
  const [rightTab, setRightTab] = createSignal<"activity" | "memory" | "settings">("activity");
  const [selectedMatterId, setSelectedMatterId] = createSignal("");
  const [mobileDrawerOpen, setMobileDrawerOpen] = createSignal(false);
  const [pendingReply, setPendingReply] = createSignal<ReplyTarget | undefined>(undefined);
  const widthKey = () => "nova.bot.paneWidth." + props.id;
  const sidebarKey = () => "nova.bot.sidebarWidth." + props.id;
  const [paneWidth, setPaneWidth] = createSignal<number | null>(readSavedWidth(widthKey(), MIN_SPLIT_WIDTH, MAX_SPLIT_WIDTH));
  const [sidebarWidth, setSidebarWidth] = createSignal<number | null>(readSavedWidth(sidebarKey(), MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH));
  const [compactPane, setCompactPane] = createSignal(
    estimatePaneInnerWidth(props.fullStage, paneWidth()) < MIN_INLINE_MATTERS_PANE_WIDTH,
  );
  const syncPaneCompact = () => {
    const measured = paneRef?.isConnected && paneRef.clientWidth > 0
      ? paneRef.clientWidth
      : estimatePaneInnerWidth(props.fullStage, paneWidth());
    setCompactPane(measured < MIN_INLINE_MATTERS_PANE_WIDTH);
  };

  const bot = () => getBotView(props.id);
  // Scope the model palette to this pane. No scene, canvas or playback is needed.
  const team = createMemo(() => {
    if (state.theme !== "shinjuku") return;
    const brain = bot()?.brain;
    const model = (brain?.mode === "lyra" && brain.profile?.model?.trim()) || currentScene();
    const label = modelChoices("lyra", state.modelOptions.lyra).find(m => m.value === model)?.name;
    return teamFor(model, label, "lyra") ?? teams[0];
  });
  const displayName = () => bot()?.name || directory().find(d => d.id === props.id)?.name || "Bot";
  const matterCount = createMemo(() => {
    const b = bot();
    return b
      ? workMatters(b.tasks).length
        + pendingMessages(b).length
        + standaloneOpenQuestions(b).length
        + standaloneFollowUps(b).length
      : 0;
  });
  const memoryCount = createMemo(() => {
    const b = localBots() && bots().find(row => row.id === props.id);
    if (!b) return 0;
    const now = Date.now();
    return b.memory.filter(m => !m.expiresAt || m.expiresAt > now).length;
  });
  const hasWaitingMatter = createMemo(() => {
    const b = bot();
    if (!b) return false;
    return openQuestions(b).length > 0 || workMatters(b.tasks).some(m => resolveMatterStatus(b, m.tasks).kind === "attention");
  });

  createEffect(() => props.id, () => {
    setRightTab("activity");
    setSelectedMatterId("");
    setMobileDrawerOpen(false);
    setPendingReply(undefined);
    const nextW = readSavedWidth(widthKey(), MIN_SPLIT_WIDTH, MAX_SPLIT_WIDTH);
    setPaneWidth(nextW);
    setSidebarWidth(readSavedWidth(sidebarKey(), MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH));
    setCompactPane(estimatePaneInnerWidth(props.fullStage, nextW) < MIN_INLINE_MATTERS_PANE_WIDTH);
  });

  createEffect(
    () => [props.fullStage, paneWidth(), collapsed()] as const,
    () => { syncPaneCompact(); },
  );

  onSettled(() => {
    syncPaneCompact();
    if (!paneRef) return;
    const ro = new ResizeObserver(() => syncPaneCompact());
    ro.observe(paneRef);
    return () => ro.disconnect();
  });

  const mql = matchMedia("(max-width: 720px)");
  const checkNarrow = () => {
    setNarrow(mql.matches || window.innerWidth <= 720 || document.documentElement.hasAttribute("data-mobile"));
    syncPaneCompact();
  };
  const [narrow, setNarrow] = createSignal(mql.matches || window.innerWidth <= 720 || document.documentElement.hasAttribute("data-mobile"));
  mql.addEventListener("change", checkNarrow);
  window.addEventListener("resize", checkNarrow);
  onCleanup(() => {
    mql.removeEventListener("change", checkNarrow);
    window.removeEventListener("resize", checkNarrow);
  });

  const overlayTracker = () => narrow() || compactPane();
  const desktopOverlay = () => !narrow() && compactPane();
  const sidebarOpen = () => narrow() ? mobileDrawerOpen() : mattersOpen();
  useMobileDismiss(() => narrow() && mobileDrawerOpen(), () => setMobileDrawerOpen(false), "content");
  useMobileDismiss(() => narrow() && mobileDrawerOpen() && !!selectedMatterId(), () => setSelectedMatterId(""), "content");
  const toggleSidebar = () => {
    if (narrow()) setMobileDrawerOpen(v => !v);
    else setMattersOpen(v => !v);
  };
  const openRightTab = (tab: "activity" | "memory" | "settings", matterId?: string) => {
    setRightTab(tab);
    if (matterId !== undefined) setSelectedMatterId(matterId);
    if (narrow()) setMobileDrawerOpen(true);
    else setMattersOpen(true);
  };

  const startResize = (e: PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const startX = e.clientX;
    const target = (e.currentTarget as HTMLElement).parentElement;
    const startW = target ? target.getBoundingClientRect().width : (paneWidth() ?? DEFAULT_SPLIT_WIDTH);
    const onMove = (ev: PointerEvent) => {
      const maxAllowedPane = Math.max(
        MIN_SPLIT_WIDTH,
        Math.min(MAX_SPLIT_WIDTH, Math.round(window.innerWidth * 0.82), window.innerWidth - 300),
      );
      const next = Math.max(MIN_SPLIT_WIDTH, Math.min(maxAllowedPane, Math.round(startW + ev.clientX - startX)));
      setPaneWidth(next);
    };
    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      const w = paneWidth();
      if (w) try { localStorage.setItem(widthKey(), String(w)); } catch {}
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const startSidebarResize = (e: PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const startX = e.clientX;
    const aside = (e.currentTarget as HTMLElement).nextElementSibling as HTMLElement | null;
    const startW = aside ? aside.getBoundingClientRect().width : (sidebarWidth() ?? 340);
    const onMove = (ev: PointerEvent) => {
      const bodyW = paneRef?.clientWidth || estimatePaneInnerWidth(props.fullStage, paneWidth());
      const maxAllowedSidebar = Math.min(
        MAX_SIDEBAR_WIDTH,
        Math.max(MIN_SIDEBAR_WIDTH, bodyW - MIN_BOT_CHAT_WIDTH - SIDEBAR_RESIZER_WIDTH),
      );
      const next = Math.max(MIN_SIDEBAR_WIDTH, Math.min(maxAllowedSidebar, Math.round(startW - (ev.clientX - startX))));
      setSidebarWidth(next);
    };
    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      const w = sidebarWidth();
      if (w) try { localStorage.setItem(sidebarKey(), String(w)); } catch {}
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const paneHeader = () => (
    <header class="bot-row bot-header">
      <div class="bot-header-identity">
        <span class="bot-avatar" aria-hidden="true">{Array.from(displayName())[0] || "B"}</span>
        <strong class="bot-header-name" title={displayName()}>{displayName()}</strong>
        <Show when={bot()}>
          <button
            type="button"
            class="bot-brain-badge"
            title={"当前对话大脑 · " + brainSummary(bot()) + "（点击在右侧切换）"}
            onClick={() => openRightTab("settings")}
          >{brainBadgeLabel(bot())}</button>
        </Show>
      </div>
      <div class="bot-mobile-switcher">
        <select aria-label="选择 Bot" value={props.id} onChange={e => {
          const nextId = e.currentTarget.value;
          if (nextId && nextId !== props.id) {
            if (localBots()) {
              closeBotPane(props.id);
              select(nextId);
            } else {
              select(nextId);
            }
          }
        }}>
          <For each={directory()}>{item => <option value={item.id} selected={item.id === props.id}>{item.name}</option>}</For>
        </select>
        <button type="button" class="bot-icon-btn" aria-label="创建 Bot" title="创建 Bot" onClick={() => openCreateBotPane()}><IconPlus size={15} /></button>
      </div>
      <div class="bot-header-actions">
        <Show when={bot()}>
          <button
            type="button"
            class={["bot-matters-trigger", { active: sidebarOpen(), "is-collapsed-desktop": !mattersOpen(), "is-open-desktop": !overlayTracker() && mattersOpen() }]}
            aria-label="事项"
            aria-expanded={sidebarOpen() ? "true" : "false"}
            title={sidebarOpen() ? "收起右侧事项栏" : "展开右侧事项栏"}
            onClick={() => {
              if (narrow()) {
                setRightTab("activity");
                setMobileDrawerOpen(v => !v);
              } else {
                setMattersOpen(v => !v);
              }
            }}
          >
            <IconPanelRight size={15} />
            <span class="bot-matters-trigger-label">事项</span>
            <Show when={matterCount() > 0}>
              <span class={["bot-nav-badge", { "is-waiting": hasWaitingMatter() }]}><span>{matterCount()}</span></span>
            </Show>
          </button>
          <button
            type="button"
            class="bot-mobile-mem-btn"
            onClick={() => openRightTab("memory", "")}
          >记忆</button>
        </Show>
        <button type="button" class="bot-back" onClick={() => setCollapsed(true)}>工作区</button>
        <button
          type="button"
          class="bot-icon-btn"
          title={props.single ? "退出 Bot 模式" : "关闭此 Bot 分屏"}
          aria-label={props.single ? "退出 Bot 模式" : `关闭 ${bot()?.name || "Bot"} 分屏`}
          onClick={() => closeBotPane(props.id)}
        ><IconX size={15} /></button>
      </div>
    </header>
  );

  return (
    <aside
      ref={paneRef}
      class={["bot-panel", { "bot-collapsed": collapsed(), "bot-focused": botId() === props.id, "is-full-stage": props.fullStage, "is-tracker-overlay": desktopOverlay() }]}
      style={{
        width: !props.fullStage && paneWidth() ? `${paneWidth()}px` : undefined,
        "--accent": team()?.tone,
        "--sj-deep": team()?.deep,
      }}
      aria-label={bot() ? `${bot()!.name} Bot 分屏` : "个人 Bot 聊天"}
      data-bot-pane={props.id}
      onPointerDown={() => focusBot(props.id)}
      onKeyDown={e => {
        if (e.key === "Escape" && !e.isComposing && !e.defaultPrevented && overlayTracker() && sidebarOpen()) {
          e.preventDefault();
          e.stopPropagation();
          toggleSidebar();
        }
      }}
    >
      <Show when={bot()?.id} keyed fallback={
        <>
          {paneHeader()}
          <RemoteReadError />
          <Show when={!notice()}><p class="bot-loading">正在读取目标机 Bot…</p></Show>
        </>
      }>
        {id => (
          <div class="bot-body">
            {/* LEFT COLUMN: Clean Dot-style Bot Chat Window */}
            <div class="bot-chat-column">
              {paneHeader()}
              <RemoteReadError />
              <Show when={bot() && !localBots() && !readyToWrite(props.id) && !notice()}>
                <small class="bot-reconnect-hint" role="status">正在重新连接目标机，草稿已保留。</small>
              </Show>
              <div class="bot-conversation" data-bot={id}>
                <Conversation
                  bot={bot()!}
                  pendingReply={pendingReply()}
                  onReplyConsumed={() => setPendingReply(undefined)}
                  onFocusMatter={matterId => openRightTab("activity", matterId)}
                />
              </div>
            </div>

            {/* Subtle resizable divider between Chat and Right Matters Sidebar (inline side-by-side mode only) */}
            <Show when={sidebarOpen() && !overlayTracker()}>
              <div
                class="bot-sidebar-resizer"
                title="拖动调整事项栏宽度（双击重置）"
                onPointerDown={startSidebarResize}
                onDblClick={() => {
                  setSidebarWidth(null);
                  try { localStorage.removeItem(sidebarKey()); } catch {}
                }}
              />
            </Show>

            <Show when={overlayTracker() && sidebarOpen()}>
              <div
                class="bot-tracker-scrim"
                aria-hidden="true"
                onClick={toggleSidebar}
              />
            </Show>

            {/* RIGHT COLUMN: Collapsible Dot Matters & Task Chain Sidebar */}
            <DotRightSidebar
              bot={bot()!}
              open={sidebarOpen()}
              narrow={narrow()}
              overlay={overlayTracker()}
              tab={rightTab()}
              onTabChange={t => {
                setRightTab(t);
                if (t !== "activity") setSelectedMatterId("");
              }}
              selectedMatterId={selectedMatterId()}
              onSelectMatter={setSelectedMatterId}
              onToggleOpen={toggleSidebar}
              onReply={target => {
                setPendingReply(target);
                if (narrow()) setMobileDrawerOpen(false);
                else if (compactPane()) setMattersOpen(false);
              }}
              memoryCount={memoryCount()}
              width={!overlayTracker() ? (sidebarWidth() ?? undefined) : undefined}
            />
          </div>
        )}
      </Show>

      <Show when={!props.fullStage}>
        <div
          class="bot-split-resizer"
          title="拖动调整 Bot 分屏宽度（双击重置）"
          onPointerDown={startResize}
          onDblClick={() => {
            setPaneWidth(null);
            try { localStorage.removeItem(widthKey()); } catch {}
          }}
        />
      </Show>
    </aside>
  );
}

export function BotPanel(props: { fullStage?: boolean }) {
  const owner = createMemo(localBots);
  const sessionId = createMemo(remoteSession);
  useMobileDismiss(() => available() && panel() && !collapsed(), () => setPanel(false), "content");
  createEffect(owner, local => {
    rehydrateLastUsedBotId();
    rehydrateMattersOpen();
    return local ? watchBots() : undefined;
  });
  const leaveTarget = () => {
    retainTarget(undefined); setPanel(false, { persist: false }); setBotId(""); clearViewer(true);
    clearRestoredApprovals(); scrollPositions.clear();
    rehydrateLastUsedBotId();
  };
  createEffect(() => [pairedBotTarget(), sessionId(), outdatedHost()] as const, ([target, session, outdated]) => {
    const old = retainedTarget();
    if (old && (old !== target || outdated)) leaveTarget();
    if (session) {
      retainTarget(target);
      rehydrateLastUsedBotId();
    }
  });
  createEffect(
    () => [localBots() ? localDirectoryReady() : loaded(), directory()] as const,
    () => reconcileLastUsedBotWithDirectory(),
  );
  createEffect(sessionId, session => session ? () => { suspendViewer(); clearRestoredApprovals(); } : undefined);
  let wake: number | undefined;
  const resume = () => {
    if (wake !== undefined || !retainedTarget() || document.hidden) return;
    wake = window.setTimeout(() => {
      wake = undefined;
      if (!sessionId() || document.hidden) return;
      void refreshDirectory();
      if (panel() && (!remoteIndexSession() || openBotIds().length)) void sync();
    }, 0);
  };
  const visibility = () => {
    if (document.hidden && retainedTarget()) { suspendViewer(); clearRestoredApprovals(); }
    else resume();
  };
  const hide = (e: PageTransitionEvent) => {
    if (!retainedTarget()) return;
    if (e.persisted) { suspendViewer(); clearRestoredApprovals(); }
    else leaveTarget();
  };
  window.addEventListener("pagehide", hide);
  window.addEventListener("pageshow", resume);
  document.addEventListener("visibilitychange", visibility);
  onCleanup(() => {
    window.removeEventListener("pagehide", hide);
    window.removeEventListener("pageshow", resume);
    document.removeEventListener("visibilitychange", visibility);
    window.clearTimeout(wake);
    if (retainedTarget()) leaveTarget();
  });
  const readingSession = createMemo(() =>
    (remoteIndexSession() ? openBotIds().length > 0 : panel()) ? sessionId() : undefined);
  const loadingIndex = () => !!remoteIndexSession() && !loaded();
  createEffect(readingSession, activeSession => activeSession ? watchRemote() : undefined);
  createEffect(createMemo(remoteIndexSession), session => {
    if (!session) return;
    let stopped = false;
    let timer: number;
    const poll = async () => {
      await refreshDirectory();
      if (!stopped) timer = window.setTimeout(poll, document.hidden ? 15000 : 5000);
    };
    void poll();
    return () => { stopped = true; clearTimeout(timer); };
  });
  createEffect(() => panel() && available() ? enabledAgentKinds() : [], kinds => {
    for (const k of kinds) void ensureModelOptions(k);
  });
  const totalPanes = () => openBotIds().length + (creatingPane() ? 1 : 0);
  const fullStage = () => !!props.fullStage;
  return <Show when={available() && panel()}>
    <div class={["bot-panels-host", { "bot-collapsed": collapsed(), "bot-full-stage": fullStage() }]}>
      <For each={openBotIds()}>{id => <BotPane id={id} single={totalPanes() === 1} fullStage={fullStage()} />}</For>
      <Show when={creatingPane()}>
        <aside class={["bot-panel", "bot-panel-create", { "bot-collapsed": collapsed(), "is-full-stage": fullStage() }]} aria-label="创建个人 Bot">
          <header class="bot-row bot-header">
            <div class="bot-header-identity">
              <span class="bot-avatar is-create" aria-hidden="true"><IconPlus size={13} /></span>
              <strong class="bot-header-name">{localBots() || loaded() ? "新建个人 Bot" : "个人 Bot"}</strong>
            </div>
            <div class="bot-header-actions">
              <button type="button" class="bot-back" onClick={() => setCollapsed(true)}>工作区</button>
              <button
                type="button"
                class="bot-icon-btn"
                title="关闭"
                aria-label={totalPanes() === 1 ? "退出 Bot 模式" : "关闭新建面板"}
                onClick={() => setCreatingPane(false)}
              ><IconX size={15} /></button>
            </div>
          </header>
          <RemoteReadError />
          <Show when={loadingIndex() && indexNotice()}>
            <div class="bot-read-error" role="alert">
              <span>{indexNotice()}</span>
              <button type="button" onClick={() => void refreshDirectory()}>重试</button>
            </div>
          </Show>
          <Show when={localBots() || loaded()} fallback={
            <Show when={!notice() && !(loadingIndex() && indexNotice())}><p class="bot-loading">正在读取目标机 Bot…</p></Show>
          }>
            <Settings close={() => setCreatingPane(false)} />
          </Show>
        </aside>
      </Show>
    </div>
  </Show>;
}
