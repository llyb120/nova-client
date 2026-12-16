import { onSettled } from "solid-js";
import { api } from "./ipc";
import { ALL_AGENT_KINDS, state } from "./store";
import type { AgentKind, SessionShortcut, SessionShortcutAction } from "./types";

const MODIFIER_KEYS = new Set(["Control", "Shift", "Alt", "Meta", "OS"]);

export const TARGETLESS_SHORTCUT_ACTIONS: ReadonlySet<SessionShortcutAction> = new Set([
  "newSession",
  "openUnread",
  "closeTab",
  "reopenClosedTab",
  "nextTab",
  "prevTab",
  "openAllSessions",
  "openProjects",
]);

export type BrowserTabShortcutAction =
  | "newSession"
  | "closeTab"
  | "reopenClosedTab"
  | "nextTab"
  | "prevTab"
  | "openAllSessions"
  | "openProjects";

export const DEFAULT_BROWSER_SHORTCUT_HINTS: ReadonlyArray<{
  action: BrowserTabShortcutAction | "switchTab";
  keys: string;
  label: string;
}> = [
  { action: "newSession", keys: "Ctrl/Cmd + T", label: "新建会话" },
  { action: "closeTab", keys: "Ctrl/Cmd + W", label: "关闭当前标签" },
  { action: "reopenClosedTab", keys: "Ctrl/Cmd + Shift + T", label: "恢复最近关闭的标签" },
  { action: "nextTab", keys: "Ctrl/Cmd + Tab", label: "切换下一个标签" },
  { action: "prevTab", keys: "Ctrl/Cmd + Shift + Tab", label: "切换上一个标签" },
  { action: "openAllSessions", keys: "Ctrl/Cmd + K", label: "搜索与全部会话" },
  { action: "openProjects", keys: "Ctrl/Cmd + P", label: "快速搜索会话" },
  { action: "openAllSessions", keys: "Alt + Alt", label: "双击 Alt 全局搜索会话" },
  { action: "switchTab", keys: "Alt + 1 ~ 9", label: "切换前九个标签" },
];

/** 仅暂停页面内快捷键；普通弹窗不能禁用前台 Meteor。 */
let shortcutCaptureActive = false;
let shortcutRecordingActive = false;
const ALT_ALT_CROSS_SOURCE_DEDUPE_MS = 220;
let lastAltAltSource: "dom" | "native" | null = null;
let lastAltAltHandledAt = 0;

export function setShortcutCaptureActive(active: boolean) {
  shortcutCaptureActive = active;
}

export function isShortcutCaptureActive(): boolean {
  return shortcutCaptureActive || shortcutRecordingActive;
}

/** 仅对同一次双击 Alt 产生的跨来源重复事件（native Raw Input 与 DOM keyup）去重；同来源连续双击立即放行。 */
export function claimAltAltTrigger(source: "dom" | "native"): boolean {
  const now = typeof performance !== "undefined" ? performance.now() : Date.now();
  if (
    lastAltAltSource !== null &&
    lastAltAltSource !== source &&
    now - lastAltAltHandledAt < ALT_ALT_CROSS_SOURCE_DEDUPE_MS
  ) {
    lastAltAltSource = null;
    return false;
  }
  lastAltAltSource = source;
  lastAltAltHandledAt = now;
  return true;
}

/** 只有真正录制组合键时才暂停原生 Meteor；false 也用于页面重载后清除残留状态。 */
export function setShortcutRecordingActive(active: boolean) {
  if (active && shortcutRecordingActive) return;
  shortcutRecordingActive = active;
  if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
    void api.setMeteorShortcutRecording(active).catch((error) => console.error("Meteor shortcut capture", error));
  }
}

export function newSessionShortcutId(): string {
  return typeof globalThis.crypto?.randomUUID === "function"
    ? globalThis.crypto.randomUUID()
    : `sc-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export function withDefaultSessionShortcuts(
  shortcuts: SessionShortcut[],
): SessionShortcut[] {
  return [...shortcuts];
}

export function encodeModelTarget(agentKind: AgentKind, model: string): string {
  return `${agentKind}:${encodeURIComponent(model)}`;
}

/** 漫游目录：`roam:<token>:<folder>`，folder 经 encodeURIComponent。 */
export function encodeRoamTarget(peerToken: string, folder: string): string {
  return `roam:${encodeURIComponent(peerToken)}:${encodeURIComponent(folder)}`;
}

export function parseRoamTarget(
  target: string,
): { peerToken: string; folder: string } | null {
  if (!target.startsWith("roam:")) return null;
  const rest = target.slice("roam:".length);
  const i = rest.indexOf(":");
  if (i <= 0) return null;
  try {
    const peerToken = decodeURIComponent(rest.slice(0, i));
    const folder = decodeURIComponent(rest.slice(i + 1));
    if (!peerToken || !folder) return null;
    return { peerToken, folder };
  } catch {
    return null;
  }
}

export function parseModelTarget(
  target: string,
): { agentKind: AgentKind; model: string } | null {
  const i = target.indexOf(":");
  if (i <= 0) return null;
  const agentKind = target.slice(0, i) as AgentKind;
  if (!ALL_AGENT_KINDS.includes(agentKind)) return null;
  const raw = target.slice(i + 1);
  if (!raw) return null;
  try {
    return { agentKind, model: decodeURIComponent(raw) };
  } catch {
    return { agentKind, model: raw };
  }
}

/** 将 KeyboardEvent 规范为 Ctrl+Alt+Shift+Meta+Key；仅修饰键时返回 null。 */
export function formatShortcutKeys(event: KeyboardEvent): string | null {
  if (event.isComposing) return null;
  if (MODIFIER_KEYS.has(event.key)) return null;
  const parts: string[] = [];
  if (event.ctrlKey) parts.push("Ctrl");
  if (event.altKey) parts.push("Alt");
  if (event.shiftKey) parts.push("Shift");
  if (event.metaKey) parts.push("Meta");
  let label = event.key;
  if (label === " ") label = "Space";
  else if (label.length === 1) label = label.toUpperCase();
  parts.push(label);
  return parts.join("+");
}

export function shortcutHasModifier(keys: string): boolean {
  return /(?:^|\+)(Ctrl|Alt|Meta)(?:\+|$)/i.test(keys);
}

function normalizeShortcutKeys(keys: string): string {
  return keys.trim().toLowerCase();
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
}

function isTerminalTarget(target: EventTarget | null): boolean {
  return target instanceof HTMLElement && !!target.closest(".workspace-terminal");
}

export function findSessionShortcut(
  event: KeyboardEvent,
  shortcuts: SessionShortcut[],
): SessionShortcut | null {
  const formatted = formatShortcutKeys(event);
  if (!formatted) return null;
  const needle = normalizeShortcutKeys(formatted);
  return shortcuts.find((item) => normalizeShortcutKeys(item.keys) === needle) ?? null;
}

/** 在组件 setup 阶段调用：挂全局 capture keydown，按 allowedActions 执行回调。 */
export function mountSessionShortcuts(options: {
  allowedActions: readonly SessionShortcutAction[];
  onSelectProject?: (
    path: string,
    roam?: { peerToken: string; folder: string } | null,
  ) => void;
  onSelectModel?: (agentKind: AgentKind, model: string) => void;
  onNewSession?: () => void;
  /** 循环打开普通模式下有未读轮次的会话。 */
  onOpenUnread?: () => void;
  onInsertText?: (text: string, mayFocus: boolean) => boolean;
}): void {
  const allowed = new Set(options.allowedActions);
  const onKeyDown = (event: KeyboardEvent) => {
    if (shortcutCaptureActive || shortcutRecordingActive || event.defaultPrevented || event.isComposing || event.repeat) {
      return;
    }
    const shortcuts = state.settings?.sessionShortcuts ?? [];
    if (shortcuts.length === 0) return;
    const hit = findSessionShortcut(event, shortcuts);
    if (!hit?.keys) return;
    if (!allowed.has(hit.action)) return;
    if (
      isTerminalTarget(event.target) &&
      !["openUnread", "newSession"].includes(hit.action)
    ) {
      return;
    }
    if (!TARGETLESS_SHORTCUT_ACTIONS.has(hit.action) && !hit.target) {
      return;
    }
    if (
      hit.action !== "insertText" &&
      isEditableTarget(event.target) &&
      !shortcutHasModifier(hit.keys)
    ) {
      return;
    }

    if (hit.action === "insertText") {
      const mayFocus = !(isEditableTarget(event.target) && !shortcutHasModifier(hit.keys));
      const handled = options.onInsertText?.(hit.target, mayFocus) ?? false;
      if (!handled) return;
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (hit.action === "newSession") {
      event.preventDefault();
      event.stopPropagation();
      options.onNewSession?.();
      return;
    }
    if (hit.action === "openUnread") {
      event.preventDefault();
      event.stopPropagation();
      options.onOpenUnread?.();
      return;
    }
    if (hit.action === "selectProject") {
      event.preventDefault();
      event.stopPropagation();
      const roam = parseRoamTarget(hit.target);
      if (roam) {
        options.onSelectProject?.(roam.folder, roam);
        return;
      }
      options.onSelectProject?.(hit.target, null);
      return;
    }
    if (hit.action === "selectModel") {
      const parsed = parseModelTarget(hit.target);
      if (!parsed) return;
      event.preventDefault();
      event.stopPropagation();
      options.onSelectModel?.(parsed.agentKind, parsed.model);
    }
  };

  onSettled(() => {
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  });
}

/**
 * 浏览器风格默认标签页快捷键（支持设置页自定义覆盖）：
 * - Ctrl/Cmd + T: 新建会话
 * - Ctrl/Cmd + W: 关闭当前标签（终端内不抢占 Ctrl+W 删词）
 * - Ctrl/Cmd + Shift + T: 恢复最近关闭的标签
 * - Ctrl/Cmd + Tab / Ctrl/Cmd + Shift + Tab: 切换上/下一个标签
 * - Ctrl/Cmd + K / Alt + Alt: 打开或收起全部会话搜索窗口
 * - Ctrl/Cmd + Shift + P: 打开项目管理面板
 * - Alt + 1 ~ Alt + 9: 切换前九个标签
 */
const ALT_DOUBLE_TAP_WINDOW_MS = 400;
const ALT_TAP_MAX_HOLD_MS = 350;

export function mountBrowserTabShortcuts(handlers: {
  onNewSession: () => void;
  onCloseTab: () => void;
  onReopenClosedTab: () => void;
  onNextTab: () => void;
  onPrevTab: () => void;
  onOpenAllSessions: () => void;
  onOpenProjects: () => void;
  onSwitchTabIndex: (oneBasedIndex: number) => void;
}): void {
  const dispatchAction = (action: BrowserTabShortcutAction) => {
    switch (action) {
      case "newSession":
        handlers.onNewSession();
        return;
      case "closeTab":
        handlers.onCloseTab();
        return;
      case "reopenClosedTab":
        handlers.onReopenClosedTab();
        return;
      case "nextTab":
        handlers.onNextTab();
        return;
      case "prevTab":
        handlers.onPrevTab();
        return;
      case "openAllSessions":
        handlers.onOpenAllSessions();
        return;
      case "openProjects":
        handlers.onOpenProjects();
        return;
    }
  };

  const tabActions = new Set<SessionShortcutAction>([
    "closeTab",
    "reopenClosedTab",
    "nextTab",
    "prevTab",
    "openAllSessions",
    "openProjects",
  ]);

  let altDownAt = 0;
  let altSoloDown = false;
  let altSecondTapCandidate = false;
  let lastAltTapAt = 0;

  const resetAltTap = () => {
    altDownAt = 0;
    altSoloDown = false;
    altSecondTapCandidate = false;
    lastAltTapAt = 0;
  };

  const onKeyUp = (event: KeyboardEvent) => {
    if (event.key !== "Alt") {
      if (altSoloDown) resetAltTap();
      return;
    }
    if (
      !altSoloDown ||
      shortcutCaptureActive ||
      shortcutRecordingActive ||
      event.defaultPrevented ||
      event.isComposing ||
      event.ctrlKey ||
      event.metaKey ||
      event.shiftKey
    ) {
      resetAltTap();
      return;
    }
    const now = performance.now();
    const holdMs = now - altDownAt;
    const isSecondTap = altSecondTapCandidate;
    altDownAt = 0;
    altSoloDown = false;
    altSecondTapCandidate = false;
    if (holdMs > ALT_TAP_MAX_HOLD_MS) {
      lastAltTapAt = 0;
      return;
    }
    if (isSecondTap) {
      lastAltTapAt = 0;
      event.preventDefault();
      event.stopPropagation();
      if (claimAltAltTrigger("dom")) {
        handlers.onOpenAllSessions();
      }
      return;
    }
    // 阻止 Windows/WebView2 单击 Alt 弹起后进入隐藏菜单焦点的默认行为，避免吞掉第二次 Alt 或触发 blur。
    event.preventDefault();
    lastAltTapAt = now;
  };

  const onVisibilityChange = () => {
    if (document.hidden) resetAltTap();
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (shortcutCaptureActive || shortcutRecordingActive || event.isComposing) {
      resetAltTap();
      return;
    }

    if (event.key === "Alt") {
      if (
        event.repeat ||
        event.defaultPrevented ||
        event.ctrlKey ||
        event.metaKey ||
        event.shiftKey ||
        altSoloDown
      ) {
        resetAltTap();
        return;
      }
      const now = performance.now();
      altDownAt = now;
      altSoloDown = true;
      altSecondTapCandidate =
        lastAltTapAt > 0 && now - lastAltTapAt <= ALT_DOUBLE_TAP_WINDOW_MS;
      return;
    }

    // 任意其它按键都会打断单击/双击 Alt（如 Alt+1、Alt+Tab、Alt+V 等），防止误触发。
    resetAltTap();

    if (event.defaultPrevented) {
      return;
    }

    const customShortcuts = state.settings?.sessionShortcuts ?? [];
    const customHit = customShortcuts.length > 0 ? findSessionShortcut(event, customShortcuts) : null;
    if (customHit?.keys) {
      if (tabActions.has(customHit.action)) {
        if (isEditableTarget(event.target) && !shortcutHasModifier(customHit.keys)) return;
        if (isTerminalTarget(event.target) && customHit.action === "closeTab") return;
        event.preventDefault();
        event.stopPropagation();
        dispatchAction(customHit.action as BrowserTabShortcutAction);
      }
      // 如果用户已把此按键绑定给了其它自定义动作（如 selectModel / openUnread），不落回浏览器默认。
      return;
    }

    const primaryMod = (event.ctrlKey || event.metaKey) && !event.altKey;
    const inTerminal = isTerminalTarget(event.target);
    const hasCustomOverride = (action: SessionShortcutAction) =>
      customShortcuts.some((item) => item.action === action && item.keys.trim().length > 0);

    // Alt + 1 ~ Alt + 9：切换前九个标签
    if (event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) {
      let digit = 0;
      if (event.code >= "Digit1" && event.code <= "Digit9") {
        digit = Number(event.code.slice(5));
      } else if (event.key >= "1" && event.key <= "9") {
        digit = Number(event.key);
      }
      if (digit >= 1 && digit <= 9) {
        event.preventDefault();
        event.stopPropagation();
        handlers.onSwitchTabIndex(digit);
        return;
      }
    }

    if (!primaryMod) return;
    if (event.repeat && event.key !== "Tab") return;

    // Ctrl/Cmd + Tab / Ctrl/Cmd + Shift + Tab
    if (event.key === "Tab") {
      const action: BrowserTabShortcutAction = event.shiftKey ? "prevTab" : "nextTab";
      if (hasCustomOverride(action)) return;
      event.preventDefault();
      event.stopPropagation();
      dispatchAction(action);
      return;
    }

    const key = event.key.toLowerCase();

    // Ctrl/Cmd + Shift + T -> 恢复最近关闭的标签
    if (event.shiftKey && key === "t") {
      if (hasCustomOverride("reopenClosedTab")) return;
      event.preventDefault();
      event.stopPropagation();
      handlers.onReopenClosedTab();
      return;
    }

    // Ctrl/Cmd + Shift + P -> 兼容打开左侧项目与会话管理
    if (event.shiftKey && key === "p") {
      if (hasCustomOverride("openProjects")) return;
      event.preventDefault();
      event.stopPropagation();
      handlers.onOpenProjects();
      return;
    }

    if (event.shiftKey) return;

    // Ctrl/Cmd + P -> 直接打开左侧 Folder（项目与会话管理对话框），同时拦截浏览器打印弹窗
    if (key === "p") {
      if (hasCustomOverride("openProjects")) return;
      event.preventDefault();
      event.stopPropagation();
      handlers.onOpenProjects();
      return;
    }

    // Ctrl/Cmd + T -> 新建会话
    if (key === "t") {
      if (hasCustomOverride("newSession")) return;
      event.preventDefault();
      event.stopPropagation();
      handlers.onNewSession();
      return;
    }

    // Ctrl/Cmd + W -> 关闭当前标签（终端内保留 Ctrl+W 删词）
    if (key === "w") {
      if (inTerminal || hasCustomOverride("closeTab")) return;
      event.preventDefault();
      event.stopPropagation();
      handlers.onCloseTab();
      return;
    }

    // Ctrl/Cmd + K -> 打开全部会话
    if (key === "k") {
      if (hasCustomOverride("openAllSessions")) return;
      event.preventDefault();
      event.stopPropagation();
      handlers.onOpenAllSessions();
    }
  };

  onSettled(() => {
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keyup", onKeyUp, true);
    window.addEventListener("pointerdown", resetAltTap, true);
    window.addEventListener("blur", resetAltTap);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      resetAltTap();
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keyup", onKeyUp, true);
      window.removeEventListener("pointerdown", resetAltTap, true);
      window.removeEventListener("blur", resetAltTap);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  });
}
