import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { confirm, message, open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import * as QRCode from "qrcode";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show, snapshot, untrack } from "solid-js";
import { api } from "../ipc";
import { isMobileViewport } from "../responsive";
import { isWebStarlinkMode, pairingEntry, privateStarlinkHttp } from "../starlink/env";
import { connectStarlink, disconnectStarlink, isStarlinkActive, refreshStarlinkStatus, getStarlinkPairingCode, setStarlinkHostEnabled, starlinkStatus } from "../starlink/bridge";
import { ThemeGallery } from "./ThemePicker";
import AppearanceLayoutSettings from './AppearanceLayoutSettings';
import {
  ALL_AGENT_KINDS,
  checkAndStageUpdate,
  deleteAntigravityAccount,
  deleteCodexAccount,
  deleteThreads,
  enabledAgentKinds,
  ensureModelOptions,
  exportAntigravityAccounts,
  exportCodexAccounts,
  importAntigravityAccounts,
  importCodexAccounts,
  chromeExtStatus,
  installChromeExtensionWithJianlai,
  openChromeExtensionQuickGuide,
  loginAntigravityAccount,
  loginCodexAccount,
  modelChoices,
  refreshAntigravityAccounts,
  refreshCodexAccounts,
  refreshRelayStatus,
  renameAntigravityAccount,
  renameCodexAccount,
  setState,
  state,
  switchAntigravityAccount,
  switchCodexAccount,
  syncAntigravityAccount,
  syncCodexAccount,
} from "../store";
import { isScratch, setFileDropBlocked, threadBadgeInfo } from "../utils";
import { groupedModelOptions, ModelPicker } from "./ConfigSelects";
import {
  IconAntigravityCli,
  IconCheck,
  IconCodexCli,
  IconDevinCli,
  IconDownload,
  IconPencil,
  IconPlus,
  IconRefresh,
  IconTerminal,
  IconTrash,
  IconUpload,
  IconX,
} from "./icons";
import UsageStatsPanel from "./UsageStatsPanel";
import { LyraConfigPanel } from "./LyraConfigPanel";
import { ProjectPicker } from "./ProjectPicker";
import VaultPop from "./VaultPop";
import {
  DEFAULT_BROWSER_SHORTCUT_HINTS,
  TARGETLESS_SHORTCUT_ACTIONS,
  encodeModelTarget,
  encodeRoamTarget,
  formatShortcutKeys,
  newSessionShortcutId,
  parseModelTarget,
  parseRoamTarget,
  setShortcutRecordingActive,
} from "../sessionShortcuts";
import type {
  AgentInstructionTarget,
  GlobalAgentInstructions,
  PromptTrigger,
  AgentKind,
  Peer,
  SessionShortcut,
  SessionShortcutAction,
  Settings,
  SkillInfo,
  TeamSkillFile,
  TeamSkillInfo,
  TerminalMenuItem,
  TerminalMenuMode,
  WorktreeRecord,
} from "../types";
import { SCENES, scenesReady, type SceneKey, type SceneModels } from "../types";

function threadGroupName(cwd: string): string {
  if (isScratch(cwd)) return "临时会话";
  return cwd.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || cwd;
}

function projectPathKey(path: string): string {
  return path.replace(/\\/g, "/").toLowerCase();
}

function resolveShortcutRoam(target: string): { peer: Peer; folder: string } | null {
  const parsed = parseRoamTarget(target);
  if (!parsed) return null;
  const peer = state.peers.find((item) => item.token === parsed.peerToken);
  return {
    peer:
      peer ??
      ({
        token: parsed.peerToken,
        name: "队友",
        online: false,
        folders: [],
        lastSeen: 0,
      } satisfies Peer),
    folder: parsed.folder,
  };
}

const DEFAULT_RELAY_SERVER = "";
const RELAY_SERVER_PLACEHOLDER = "http://127.0.0.1:8320";

/** 点击后按下组合键录制快捷键。 */
function ShortcutKeyCapture(props: {
  value: string;
  onChange: (keys: string) => void;
}) {
  const [recording, setRecording] = createSignal(false);
  let listener: ((event: KeyboardEvent) => void) | null = null;

  const stopRecording = () => {
    if (!listener) return;
    window.removeEventListener("keydown", listener, true);
    window.removeEventListener("blur", stopRecording);
    listener = null;
    setShortcutRecordingActive(false);
    setRecording(false);
  };

  const startRecording = () => {
    stopRecording();
    setShortcutRecordingActive(true);
    setRecording(true);
    listener = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape") {
        stopRecording();
        return;
      }
      const keys = formatShortcutKeys(event);
      if (!keys) return;
      props.onChange(keys);
      stopRecording();
    };
    window.addEventListener("keydown", listener, true);
    window.addEventListener("blur", stopRecording);
  };

  onCleanup(() => stopRecording());

  return (
    <button
      type="button"
      class={{
        "btn secondary session-shortcut-keys": true,
        recording: recording(),
      }}
      onClick={() => {
        if (recording()) stopRecording();
        else startRecording();
      }}
      onBlur={stopRecording}
      aria-label="录制快捷键"
      title={recording() ? "按下组合键，Esc 取消" : "点击后按下组合键"}
    >
      {recording() ? "按下按键…" : props.value || "录制按键"}
    </button>
  );
}

export type SettingsTab =
  | "general"
  | "vault"
  | "scenes"
  | "meteor"
  | "jianlai"
  | "advanced"
  | "lyra"
  | "mcp"
  | "subagents"
  | "backends"
  | "instructions"
  | "appearance"
  | "team"
  | "starlink"
  | "worktree"
  | "skills"
  | "env"
  | "about"
  | "usage";

// 左侧导航按用途分组，同类设置挨在一起；group 为空的项单独成段（如「关于」）。
const TABS: { id: SettingsTab; name: string; group: string }[] = [
  // 从常用到少用：先配模型，再是日常偏好和工具，高级项沉底。
  { id: "lyra", name: "Lyra", group: "模型与 Agent" },
  { id: "scenes", name: "场景模型", group: "模型与 Agent" },
  { id: "general", name: "通用", group: "常规" },
  { id: "appearance", name: "外观", group: "常规" },
  { id: "vault", name: "密码本", group: "常规" },
  { id: "meteor", name: "Meteor", group: "工具与协作" },
  { id: "jianlai", name: "剑来", group: "工具与协作" },
  { id: "worktree", name: "Worktree", group: "工具与协作" },
  { id: "team", name: "团队", group: "工具与协作" },
  { id: "starlink", name: "Starlink", group: "工具与协作" },
  { id: "advanced", name: "高级选项", group: "高级" },
  { id: "env", name: "环境变量", group: "高级" },
  { id: "usage", name: "用量统计", group: "" },
  { id: "about", name: "关于", group: "" },
];

// Lyra 相关页并入左侧「Lyra」，在右侧用页签切换。
const LYRA_TABS: { id: SettingsTab; name: string }[] = [
  { id: "lyra", name: "模型服务" },
  { id: "mcp", name: "MCP" },
  { id: "skills", name: "Skills" },
  { id: "subagents", name: "分身" },
  { id: "instructions", name: "Agent 配置" },
  { id: "backends", name: "模型后端" },
];
const navTab = (id: SettingsTab): SettingsTab => (LYRA_TABS.some((t) => t.id === id) ? "lyra" : id);

// 首次运行引导：第 1 步配置后端（含 Lyra），第 2 步配置场景模型。
const ONBOARDING_STEPS: { title: string; tabs: SettingsTab[] }[] = [
  { title: "配置 Lyra", tabs: ["lyra", "team"] },
  { title: "配置场景模型", tabs: ["scenes"] },
];

export function SettingsModal(props: { onClose: () => void; initialTab?: SettingsTab; onEnterSimpleMode?: () => void; onboarding?: boolean; onBackToModeChoice?: () => void }) {
  const s = untrack(() => snapshot(state.settings));
  const [step, setStep] = createSignal(0);
  const [chromeDep, setChromeDep] = createSignal<Awaited<ReturnType<typeof api.chromeDependencyStatus>> | null>(null);
  const [chromeDepBusy, setChromeDepBusy] = createSignal(false);
  const checkChromeDep = async () => {
    setChromeDepBusy(true);
    try {
      setChromeDep(await api.chromeDependencyStatus());
    } catch (error) {
      void message(`检测失败：${String(error)}`, { kind: "error" });
    } finally {
      setChromeDepBusy(false);
    }
  };
  const installChromeDep = async () => {
    setChromeDepBusy(true);
    try {
      // 检测放进会话由 AI 执行：这里只快速释放扩展并取静态信息，立即开会话。
      await installChromeExtensionWithJianlai(await api.chromeDependencyStatus(true));
      props.onClose();
    } catch (error) {
      void message(`启动安装会话失败：${String(error)}`, { kind: "error" });
    } finally {
      setChromeDepBusy(false);
    }
  };
  const openChromeDepQuick = async () => {
    setChromeDepBusy(true);
    try {
      const dep = await api.chromeDependencyStatus(true);
      setChromeDep(dep);
      await openChromeExtensionQuickGuide(dep);
    } catch (error) {
      void message(`打开扩展目录失败：${String(error)}`, { kind: "error" });
    } finally {
      setChromeDepBusy(false);
    }
  };
  createEffect(chromeExtStatus, (live) => {
    if (!live) return;
    setChromeDep((prev) => prev ? {
      ...prev,
      connected: live.connected,
      incognitoAllowed: live.connected ? (live.incognitoAllowed ?? prev.incognitoAllowed) : null,
      installedVersion: live.connected ? (live.installedVersion ?? prev.installedVersion) : null,
      bundledVersion: live.bundledVersion ?? prev.bundledVersion,
      outdated: live.connected ? (live.outdated ?? prev.outdated) : false,
    } : prev);
  });
  const modelsLocked = () => !!state.settings?.simpleMode;
  const allowedTab = (id: SettingsTab) => !modelsLocked() || !["lyra", "scenes"].includes(navTab(id));
  const visibleTabs = () => TABS.filter(t => allowedTab(t.id) && (!props.onboarding || ONBOARDING_STEPS[step()].tabs.includes(t.id)));
  const [selectedTab, setTab] = createSignal<SettingsTab>(untrack(() => props.onboarding ? "lyra" : props.initialTab ?? "general"));
  const tab = () => allowedTab(selectedTab()) ? selectedTab() : "general";
  let settingsBody!: HTMLDivElement;
  // 分类共用一个滚动容器，不能把上一个长页面的阅读位置带到新页面。
  createEffect(() => isMobileViewport() && tab(), current => {
    if (!current) return;
    settingsBody.scrollTo(0, 0);
    settingsBody.parentElement?.querySelector(".settings-tab.active")
      ?.scrollIntoView({ block: "nearest", inline: "nearest" });
  });
  const [terminalShell, setTerminalShell] = createSignal(s?.terminalShell ?? "");
  const [terminalArgs, setTerminalArgs] = createSignal((s?.terminalArgs ?? []).join("\n"));
  const [terminalInitCommand, setTerminalInitCommand] = createSignal(s?.terminalInitCommand ?? "");
  const [terminalFontSize, setTerminalFontSize] = createSignal(s?.terminalFontSize ?? 13);
  type DraftTerminalMenuItem = {
    id: string;
    name: string;
    mode: TerminalMenuMode;
    bypassPermissions: boolean;
    model: string;
    agyAccountId: string;
    codexAccountId: string;
    unlockRegion: boolean;
    command: string;
    shell: string;
    argsText: string;
  };
  const [terminalMenuItems, setTerminalMenuItems] = createSignal<DraftTerminalMenuItem[]>(
    (s?.terminalMenuItems ?? []).map((item) => ({
      id: item.id || newSessionShortcutId(),
      name: item.name ?? "",
      mode:
        item.mode === "antigravity"
          ? "antigravity"
          : item.mode === "devin"
            ? "devin"
            : item.mode === "codex"
              ? "codex"
              : "command",
      bypassPermissions: item.bypassPermissions !== false,
      model: item.model ?? "",
      agyAccountId: item.agyAccountId ?? "",
      codexAccountId: item.codexAccountId ?? "",
      unlockRegion: item.unlockRegion === true,
      command: item.command ?? "",
      shell: item.shell ?? "",
      argsText: (item.args ?? []).join("\n"),
    })),
  );
  const [devinPath, setDevinPath] = createSignal(s?.devinPath ?? "devin");
  const devinPathNeedsSave = () => (devinPath().trim() || "devin") !== (s?.devinPath?.trim() || "devin");
  const [codexCliPath, setCodexCliPath] = createSignal(s?.codexCliPath ?? "codex");
  const codexCliPathNeedsSave = () =>
    (codexCliPath().trim() || "codex") !== (s?.codexCliPath?.trim() || "codex");
  const [workbuddyPath, setWorkbuddyPath] = createSignal(s?.workbuddyPath ?? "");
  const [windowsShellShimEnabled, setWindowsShellShimEnabled] = createSignal(
    s?.windowsShellShimEnabled ?? false,
  );
  const [powershellUtf8Enabled, setPowershellUtf8Enabled] = createSignal(
    s?.powershellUtf8Enabled ?? true,
  );
  const [autoChangeProjectEnabled, setAutoChangeProjectEnabled] = createSignal(
    s?.autoChangeProjectEnabled !== false,
  );
  const [ponytailEnabled, setPonytailEnabled] = createSignal(s?.ponytailEnabled ?? true);
  const [lyraScheduler, setLyraScheduler] = createSignal<"default" | "flow" | "ctf">(
    s?.lyraScheduler === "ctf"
      ? "ctf"
      : s?.lyraScheduler === "flow"
        ? "flow"
        : s?.lyraScheduler === "default"
          ? "default"
          : s?.flowSchedulerEnabled
            ? "flow"
            : "default",
  );
  const [effortGovernorEnabled, setEffortGovernorEnabled] = createSignal(s?.effortGovernorEnabled ?? false);
  const [ponytailLevel, setPonytailLevel] = createSignal<"lite" | "full" | "ultra">(
    s?.ponytailLevel === "lite" ? "lite" : s?.ponytailLevel === "ultra" ? "ultra" : "full",
  );
  const [checkpointEnabled, setCheckpointEnabled] = createSignal(
    s?.checkpointEnabled ?? false,
  );
  const [contextRetrievalMode, setContextRetrievalMode] = createSignal<"none" | "fast">(
    s?.contextRetrievalMode === "fast" ? "fast" : "none",
  );
  const [contextCompaction, setContextCompaction] = createSignal<"acp" | "legacy">(
    s?.contextCompaction === "legacy" ? "legacy" : "acp",
  );

  const [sessionShortcuts, setSessionShortcuts] = createSignal<SessionShortcut[]>(
    (s?.sessionShortcuts ?? []).map((item) => ({ ...item })),
  );
  const [meteorEnabled, setMeteorEnabled] = createSignal(s?.meteorEnabled ?? true);
  const [meteorShortcut, setMeteorShortcut] = createSignal(s?.meteorShortcut === "Alt+Alt" ? "" : s?.meteorShortcut ?? "");
  const [meteorClipboard, setMeteorClipboard] = createSignal(s?.meteorClipboard ?? false);
  const [meteorPasteShortcut, setMeteorPasteShortcut] = createSignal(s?.meteorPasteShortcut ?? "Alt+V");
  const [jianpuShortcut, setJianpuShortcut] = createSignal(s?.jianpuShortcut ?? "Alt+R");
  const [tryingMeteor, setTryingMeteor] = createSignal(false);
  const [customEnvVars, setCustomEnvVars] = createSignal<{ name: string; value: string }[]>(
    Object.entries(s?.customEnvVars ?? {}).map(([name, value]) => ({ name, value })),
  );
  const [lyraEnabled, setLyraEnabled] = createSignal(s?.lyraEnabled !== false);
  const [subagentKeywords, setSubagentKeywords] = createSignal(
    (s?.subagentModelKeywords ?? []).join("\n"),
  );
  const [antigravityPath, setAntigravityPath] = createSignal(s?.antigravityPath ?? "agy");
  const [antigravityRefreshing, setAntigravityRefreshing] = createSignal(false);
  const [antigravityRefreshError, setAntigravityRefreshError] = createSignal("");
  const antigravityPathNeedsSave = () => (antigravityPath().trim() || "agy") !== (s?.antigravityPath?.trim() || "agy");
  const accountBusy = () => state.antigravityAccountBusy;
  const antigravityAccountSnap = () => state.antigravityAccounts;
  const antigravityAccounts = createMemo(() => antigravityAccountSnap()?.accounts ?? []);
  const canInteractiveAgyLogin = () =>
    antigravityAccountSnap()?.canInteractiveLogin ?? /Windows/i.test(navigator.userAgent);
  const [accountMessage, setAccountMessage] = createSignal("");
  const [accountMessageError, setAccountMessageError] = createSignal(false);
  const [editingAccountId, setEditingAccountId] = createSignal<string | null>(null);
  const [editingAccountLabel, setEditingAccountLabel] = createSignal("");
  const [exportSelectMode, setExportSelectMode] = createSignal(false);
  const [selectedExportIds, setSelectedExportIds] = createSignal<string[]>([]);
  const [accountTransferBusy, setAccountTransferBusy] = createSignal(false);
  const accountOpBusy = () => accountBusy() || accountTransferBusy();
  const validSelectedExportIds = createMemo(() => {
    const ids = new Set(antigravityAccounts().map((acc) => acc.id));
    return selectedExportIds().filter((id) => ids.has(id));
  });
  const allExportSelected = createMemo(() => {
    const accs = antigravityAccounts();
    if (accs.length === 0) return false;
    const selected = new Set(validSelectedExportIds());
    return accs.every((acc) => selected.has(acc.id));
  });

  const handleEnterExportMode = () => {
    if (accountOpBusy() || antigravityAccounts().length === 0) return;
    setEditingAccountId(null);
    setSelectedExportIds(antigravityAccounts().map((acc) => acc.id));
    setExportSelectMode(true);
    setAccountMessageError(false);
    setAccountMessage("请勾选要导出的 Antigravity 账号，点击「导出所选」保存文件。");
  };

  const toggleExportAccount = (accountId: string) => {
    setSelectedExportIds((prev) =>
      prev.includes(accountId)
        ? prev.filter((id) => id !== accountId)
        : [...prev, accountId],
    );
  };

  const toggleSelectAllExport = () => {
    if (allExportSelected()) {
      setSelectedExportIds([]);
    } else {
      setSelectedExportIds(antigravityAccounts().map((acc) => acc.id));
    }
  };

  const handleExportSelectedAgyAccounts = async () => {
    const ids = validSelectedExportIds();
    if (accountOpBusy() || ids.length === 0) return;
    setAccountTransferBusy(true);
    try {
      const day = new Date().toISOString().slice(0, 10);
      const path = await saveDialog({
        title: "导出 Antigravity 账号（包含登录凭据，请妥善保管）",
        defaultPath: `nova-antigravity-accounts-${day}.json`,
        filters: [{ name: "JSON 账号文件", extensions: ["json"] }],
      });
      if (!path) return;
      const res = await exportAntigravityAccounts(ids, path);
      setExportSelectMode(false);
      setAccountMessageError(false);
      const skipNote = res.skippedCount > 0 ? `，跳过 ${res.skippedCount} 个` : "";
      const warnNote = res.warnings.length > 0 ? `（${res.warnings[0]}）` : "";
      setAccountMessage(
        `已导出 ${res.exportedCount} 个账号${skipNote}至 ${res.path}。文件含登录凭据，请妥善保管，可在另一台 Nova 导入${warnNote}。`,
      );
    } catch (error) {
      setAccountMessageError(true);
      setAccountMessage(String(error));
    } finally {
      setAccountTransferBusy(false);
    }
  };

  const handleImportAgyAccounts = async () => {
    if (accountOpBusy()) return;
    setAccountTransferBusy(true);
    try {
      const selected = await openDialog({
        title: "导入 Antigravity 账号",
        multiple: false,
        directory: false,
        filters: [{ name: "JSON 账号文件", extensions: ["json"] }],
      });
      const path = Array.isArray(selected) ? selected[0] : selected;
      if (!path) return;
      setAccountMessageError(false);
      setAccountMessage("正在导入 Antigravity 账号凭据…");
      const res = await importAntigravityAccounts(path);
      setExportSelectMode(false);
      const parts: string[] = [];
      if (res.importedCount > 0) parts.push(`新增 ${res.importedCount} 个`);
      if (res.updatedCount > 0) parts.push(`更新 ${res.updatedCount} 个`);
      if (res.skippedCount > 0) parts.push(`跳过 ${res.skippedCount} 个`);
      const summary = parts.join("、") || "已处理";
      const activeNote = res.snapshot.activeAccountId
        ? res.activeUpdated
          ? "；已同步刷新当前活跃账号凭据"
          : ""
        : "；可在列表中点击「切换」启用导入的账号";
      const warnNote = res.warnings.length > 0 ? `（${res.warnings[0]}）` : "";
      setAccountMessageError(false);
      setAccountMessage(`导入完成：${summary}${activeNote}${warnNote}。`);
    } catch (error) {
      setAccountMessageError(true);
      setAccountMessage(String(error));
    } finally {
      setAccountTransferBusy(false);
    }
  };

  const handleSwitchAgyAccount = async (accountId: string, name: string) => {
    if (accountBusy()) return;
    setAccountMessageError(false);
    setAccountMessage(`正在切换到「${name}」并重新探测模型…`);
    try {
      const outcome = await switchAntigravityAccount(accountId);
      if (outcome.warning) {
        setAccountMessageError(true);
        setAccountMessage(outcome.warning);
      } else {
        setAccountMessageError(false);
        setAccountMessage(`已切换到「${name}」。回到会话即可继续使用。`);
      }
    } catch (error) {
      setAccountMessageError(true);
      setAccountMessage(String(error));
    }
  };

  const handleLoginAgyAccount = async (targetAccountId?: string) => {
    if (accountBusy()) return;
    setAccountMessageError(false);
    setAccountMessage("请在弹出的 agy 登录窗口选择目标 Google 账号并完成授权…");
    try {
      const outcome = await loginAntigravityAccount(targetAccountId);
      if (outcome.warning) {
        setAccountMessageError(true);
        setAccountMessage(outcome.warning);
      } else {
        const cur = outcome.snapshot.accounts.find((a) => a.id === outcome.snapshot.activeAccountId);
        setAccountMessageError(false);
        setAccountMessage(
          cur
            ? `已登录并切换到「${cur.label || cur.email}」。`
            : "已登录新账号并重新连接。",
        );
      }
    } catch (error) {
      setAccountMessageError(true);
      setAccountMessage(String(error));
    }
  };

  const handleSyncAgyAccount = async () => {
    if (accountBusy()) return;
    setAccountMessageError(false);
    setAccountMessage("正在同步本机 agy 当前登录并重新连接…");
    try {
      const outcome = await syncAntigravityAccount();
      if (outcome.warning) {
        setAccountMessageError(true);
        setAccountMessage(outcome.warning);
      } else {
        const cur = outcome.snapshot.accounts.find((a) => a.id === outcome.snapshot.activeAccountId);
        setAccountMessageError(false);
        setAccountMessage(
          cur
            ? `已同步当前登录「${cur.label || cur.email}」。`
            : "已使用本机当前登录重新连接。",
        );
      }
    } catch (error) {
      setAccountMessageError(true);
      setAccountMessage(String(error));
    }
  };

  const commitRenameAgyAccount = async (accountId: string) => {
    const label = editingAccountLabel().trim();
    if (!label) {
      setEditingAccountId(null);
      return;
    }
    try {
      await renameAntigravityAccount(accountId, label);
      setEditingAccountId(null);
      setAccountMessageError(false);
      setAccountMessage(`已更新账号名称为「${label}」。`);
    } catch (error) {
      setAccountMessageError(true);
      setAccountMessage(String(error));
    }
  };

  const handleDeleteAgyAccount = async (accountId: string, name: string) => {
    if (accountBusy()) return;
    try {
      await deleteAntigravityAccount(accountId);
      if (editingAccountId() === accountId) setEditingAccountId(null);
      setAccountMessageError(false);
      setAccountMessage(`已从列表移除账号「${name}」。`);
    } catch (error) {
      setAccountMessageError(true);
      setAccountMessage(String(error));
    }
  };

  const antigravityModels = createMemo(() => modelChoices("antigravity"));
  const antigravityGroupedModels = createMemo(() => groupedModelOptions("antigravity"));
  const refreshAntigravityModels = async () => {
    if (antigravityRefreshing()) return;
    setAntigravityRefreshing(true);
    setAntigravityRefreshError("");
    try {
      const opts = await api.getModelOptions("antigravity", true);
      if (opts) {
        setState((st) => {
          st.modelOptions.antigravity = { pending: false, ...opts };
        });
      }
    } catch (error) {
      setAntigravityRefreshError(String(error));
    } finally {
      setAntigravityRefreshing(false);
    }
  };
  const [devinModelList, setDevinModelList] = createSignal<{ value: string; name: string; group: string }[]>([]);
  const [devinRefreshing, setDevinRefreshing] = createSignal(false);
  const [devinRefreshError, setDevinRefreshError] = createSignal("");
  const devinGroupedModels = createMemo(() => {
    const order: string[] = [];
    const map = new Map<string, { value: string; label: string }[]>();
    for (const opt of devinModelList()) {
      const g = opt.group || "其他";
      if (!map.has(g)) {
        map.set(g, []);
        order.push(g);
      }
      map.get(g)!.push({ value: opt.value, label: opt.name });
    }
    return order.map((group) => ({ group, items: map.get(group)! }));
  });
  const loadDevinModels = async (force = false) => {
    if (devinRefreshing()) return;
    if (!force && devinModelList().length > 0) return;
    setDevinRefreshing(true);
    setDevinRefreshError("");
    try {
      const opts = await api.getDevinTerminalModels(force);
      const raw = opts?.configOptions?.[0]?.options ?? [];
      setDevinModelList(
        raw
          .filter((item) => item?.value)
          .map((item) => ({
            value: item.value,
            name: item.name || item.value,
            group: typeof item._meta?.group === "string" && item._meta.group.trim()
              ? item._meta.group.trim()
              : "其他",
          })),
      );
    } catch (error) {
      setDevinRefreshError(String(error));
    } finally {
      setDevinRefreshing(false);
    }
  };
  const codexAccountBusy = () => state.codexAccountBusy;
  const codexAccountSnap = () => state.codexAccounts;
  const codexAccounts = createMemo(() => codexAccountSnap()?.accounts ?? []);
  const canInteractiveCodexLogin = () => codexAccountSnap()?.canInteractiveLogin ?? true;
  const [codexAccountMessage, setCodexAccountMessage] = createSignal("");
  const [codexAccountMessageError, setCodexAccountMessageError] = createSignal(false);
  const [editingCodexAccountId, setEditingCodexAccountId] = createSignal<string | null>(null);
  const [editingCodexAccountLabel, setEditingCodexAccountLabel] = createSignal("");
  const [codexExportSelectMode, setCodexExportSelectMode] = createSignal(false);
  const [selectedCodexExportIds, setSelectedCodexExportIds] = createSignal<string[]>([]);
  const [codexAccountTransferBusy, setCodexAccountTransferBusy] = createSignal(false);
  const codexAccountOpBusy = () => codexAccountBusy() || codexAccountTransferBusy();
  const validSelectedCodexExportIds = createMemo(() => {
    const ids = new Set(codexAccounts().map((acc) => acc.id));
    return selectedCodexExportIds().filter((id) => ids.has(id));
  });
  const allCodexExportSelected = createMemo(() => {
    const accs = codexAccounts();
    if (accs.length === 0) return false;
    const selected = new Set(validSelectedCodexExportIds());
    return accs.every((acc) => selected.has(acc.id));
  });
  const handleEnterCodexExportMode = () => {
    if (codexAccountOpBusy() || codexAccounts().length === 0) return;
    setEditingCodexAccountId(null);
    setSelectedCodexExportIds(codexAccounts().map((acc) => acc.id));
    setCodexExportSelectMode(true);
    setCodexAccountMessageError(false);
    setCodexAccountMessage("请勾选要导出的 Codex 账号，点击「导出所选」保存文件。");
  };
  const toggleCodexExportAccount = (accountId: string) => {
    setSelectedCodexExportIds((prev) =>
      prev.includes(accountId) ? prev.filter((id) => id !== accountId) : [...prev, accountId],
    );
  };
  const toggleSelectAllCodexExport = () => {
    if (allCodexExportSelected()) {
      setSelectedCodexExportIds([]);
    } else {
      setSelectedCodexExportIds(codexAccounts().map((acc) => acc.id));
    }
  };
  const handleExportSelectedCodexAccounts = async () => {
    const ids = validSelectedCodexExportIds();
    if (codexAccountOpBusy() || ids.length === 0) return;
    setCodexAccountTransferBusy(true);
    try {
      const day = new Date().toISOString().slice(0, 10);
      const path = await saveDialog({
        title: "导出 Codex 账号（包含登录凭据，请妥善保管）",
        defaultPath: `nova-codex-accounts-${day}.json`,
        filters: [{ name: "JSON 账号文件", extensions: ["json"] }],
      });
      if (!path) return;
      const res = await exportCodexAccounts(ids, path);
      setCodexExportSelectMode(false);
      setCodexAccountMessageError(false);
      const skipNote = res.skippedCount > 0 ? `，跳过 ${res.skippedCount} 个` : "";
      const warnNote = res.warnings.length > 0 ? `（${res.warnings[0]}）` : "";
      setCodexAccountMessage(
        `已导出 ${res.exportedCount} 个账号${skipNote}至 ${res.path}。文件含登录凭据，请妥善保管，可在另一台 Nova 导入${warnNote}。`,
      );
    } catch (error) {
      setCodexAccountMessageError(true);
      setCodexAccountMessage(String(error));
    } finally {
      setCodexAccountTransferBusy(false);
    }
  };
  const handleImportCodexAccounts = async () => {
    if (codexAccountOpBusy()) return;
    setCodexAccountTransferBusy(true);
    try {
      const selected = await openDialog({
        title: "导入 Codex 账号",
        multiple: false,
        directory: false,
        filters: [{ name: "JSON 账号文件", extensions: ["json"] }],
      });
      const path = Array.isArray(selected) ? selected[0] : selected;
      if (!path) return;
      setCodexAccountMessageError(false);
      setCodexAccountMessage("正在导入 Codex 账号凭据…");
      const res = await importCodexAccounts(path);
      setCodexExportSelectMode(false);
      const parts: string[] = [];
      if (res.importedCount > 0) parts.push(`新增 ${res.importedCount} 个`);
      if (res.updatedCount > 0) parts.push(`更新 ${res.updatedCount} 个`);
      if (res.skippedCount > 0) parts.push(`跳过 ${res.skippedCount} 个`);
      const summary = parts.join("、") || "已处理";
      const activeNote = res.snapshot.activeAccountId
        ? res.activeUpdated
          ? "；已同步刷新当前活跃账号凭据"
          : ""
        : "；可在列表中点击「切换」启用导入的账号";
      const warnNote = res.warnings.length > 0 ? `（${res.warnings[0]}）` : "";
      setCodexAccountMessageError(false);
      setCodexAccountMessage(`导入完成：${summary}${activeNote}${warnNote}。`);
    } catch (error) {
      setCodexAccountMessageError(true);
      setCodexAccountMessage(String(error));
    } finally {
      setCodexAccountTransferBusy(false);
    }
  };
  const handleSwitchCodexAccount = async (accountId: string, name: string) => {
    if (codexAccountBusy()) return;
    setCodexAccountMessageError(false);
    setCodexAccountMessage(`正在切换到「${name}」…`);
    try {
      const outcome = await switchCodexAccount(accountId);
      if (outcome.warning) {
        setCodexAccountMessageError(true);
        setCodexAccountMessage(outcome.warning);
      } else {
        setCodexAccountMessageError(false);
        setCodexAccountMessage(`已切换到「${name}」。新开的 Codex 终端或默认登录均已更新。`);
      }
    } catch (error) {
      setCodexAccountMessageError(true);
      setCodexAccountMessage(String(error));
    }
  };
  const handleLoginCodexAccount = async (targetAccountId?: string) => {
    if (codexAccountBusy()) return;
    setCodexAccountMessageError(false);
    setCodexAccountMessage("请在浏览器或弹出的 Codex 登录窗口完成 ChatGPT 授权…");
    try {
      const outcome = await loginCodexAccount(targetAccountId);
      if (outcome.warning) {
        setCodexAccountMessageError(true);
        setCodexAccountMessage(outcome.warning);
      } else {
        const cur = outcome.snapshot.accounts.find((a) => a.id === outcome.snapshot.activeAccountId);
        setCodexAccountMessageError(false);
        setCodexAccountMessage(
          cur ? `已登录并切换到「${cur.label || cur.email}」。` : "已登录新 Codex 账号。",
        );
      }
    } catch (error) {
      setCodexAccountMessageError(true);
      setCodexAccountMessage(String(error));
    }
  };
  const handleSyncCodexAccount = async () => {
    if (codexAccountBusy()) return;
    setCodexAccountMessageError(false);
    setCodexAccountMessage("正在同步本机 ~/.codex 当前登录…");
    try {
      const outcome = await syncCodexAccount();
      if (outcome.warning) {
        setCodexAccountMessageError(true);
        setCodexAccountMessage(outcome.warning);
      } else {
        const cur = outcome.snapshot.accounts.find((a) => a.id === outcome.snapshot.activeAccountId);
        setCodexAccountMessageError(false);
        setCodexAccountMessage(
          cur ? `已同步当前登录「${cur.label || cur.email}」。` : "已同步本机 Codex 登录。",
        );
      }
    } catch (error) {
      setCodexAccountMessageError(true);
      setCodexAccountMessage(String(error));
    }
  };
  const commitRenameCodexAccount = async (accountId: string) => {
    const label = editingCodexAccountLabel().trim();
    if (!label) {
      setEditingCodexAccountId(null);
      return;
    }
    try {
      await renameCodexAccount(accountId, label);
      setEditingCodexAccountId(null);
      setCodexAccountMessageError(false);
      setCodexAccountMessage(`已更新 Codex 账号名称为「${label}」。`);
    } catch (error) {
      setCodexAccountMessageError(true);
      setCodexAccountMessage(String(error));
    }
  };
  const handleDeleteCodexAccount = async (accountId: string, name: string) => {
    if (codexAccountBusy()) return;
    try {
      await deleteCodexAccount(accountId);
      if (editingCodexAccountId() === accountId) setEditingCodexAccountId(null);
      setCodexAccountMessageError(false);
      setCodexAccountMessage(`已从列表移除 Codex 账号「${name}」。`);
    } catch (error) {
      setCodexAccountMessageError(true);
      setCodexAccountMessage(String(error));
    }
  };
  const [codexModelList, setCodexModelList] = createSignal<{ value: string; name: string; group: string }[]>([]);
  const [codexRefreshing, setCodexRefreshing] = createSignal(false);
  const [codexRefreshError, setCodexRefreshError] = createSignal("");
  const codexGroupedModels = createMemo(() => {
    const order: string[] = [];
    const map = new Map<string, { value: string; label: string }[]>();
    for (const opt of codexModelList()) {
      const g = opt.group || "OpenAI";
      if (!map.has(g)) {
        map.set(g, []);
        order.push(g);
      }
      map.get(g)!.push({ value: opt.value, label: opt.name });
    }
    return order.map((group) => ({ group, items: map.get(group)! }));
  });
  const loadCodexModels = async (force = false) => {
    if (untrack(codexRefreshing)) return;
    if (!force && untrack(codexModelList).length > 0) return;
    setCodexRefreshing(true);
    setCodexRefreshError("");
    try {
      const opts = await api.getCodexTerminalModels(force);
      const raw = opts?.configOptions?.[0]?.options ?? [];
      setCodexModelList(
        raw
          .filter((item) => item?.value)
          .map((item) => ({
            value: item.value,
            name: item.name || item.value,
            group: typeof item._meta?.group === "string" && item._meta.group.trim()
              ? item._meta.group.trim()
              : "OpenAI",
          })),
      );
    } catch (error) {
      setCodexRefreshError(String(error));
    } finally {
      setCodexRefreshing(false);
    }
  };
  createEffect(
    () => tab() === "backends",
    (inBackends) => {
      if (inBackends) {
        void refreshAntigravityAccounts();
        void refreshCodexAccounts();
      } else {
        setExportSelectMode(false);
        setCodexExportSelectMode(false);
      }
    },
  );
  createEffect(
    () => tab() === "general" && terminalMenuItems().some((item) => item.mode === "antigravity"),
    (shouldLoad) => {
      if (shouldLoad) {
        void refreshAntigravityAccounts();
        void ensureModelOptions("antigravity");
      }
    },
  );
  createEffect(
    () => tab() === "general" && terminalMenuItems().some((item) => item.mode === "devin"),
    (shouldLoad) => {
      if (shouldLoad) {
        void loadDevinModels(false);
      }
    },
  );
  createEffect(
    () => tab() === "general" && terminalMenuItems().some((item) => item.mode === "codex"),
    (shouldLoad) => {
      if (shouldLoad) {
        void refreshCodexAccounts();
        void loadCodexModels(false);
      }
    },
  );
  // 新会话默认固定 Build；Plan 仅由 /plan 启动，不再提供设置项。
  const [sceneModels, setSceneModels] = createSignal<SceneModels>(
    Object.fromEntries(SCENES.map(({ key }) => [key, (s?.sceneModels?.[key] ?? []).map((t) => ({ ...t }))])) as SceneModels,
  );
  const [editor, setEditor] = createSignal(s?.editor ?? "code");
  const [sessionAutoCleanupEnabled, setSessionAutoCleanupEnabled] = createSignal(
    s?.sessionAutoCleanupEnabled ?? false,
  );
  const [sessionAutoCleanupHours, setSessionAutoCleanupHours] = createSignal(
    s?.sessionAutoCleanupHours ?? 24 * 30,
  );
  const [knowledgeGraphEnabled, setKnowledgeGraphEnabled] = createSignal(s?.knowledgeGraphEnabled ?? false);
  const [simpleMode, setSimpleMode] = createSignal(s?.simpleMode === true);
  const [historyDisplayMode, setHistoryDisplayMode] = createSignal<"project" | "time">(
    s?.historyDisplayMode === "time" ? "time" : "project",
  );
  // server 留空回退默认地址；这里也预填，避免误存成空导致团队/漫游被静默关闭
  const [relayServer, setRelayServer] = createSignal(s?.relayServer || DEFAULT_RELAY_SERVER);
  const [relayToken, setRelayToken] = createSignal(s?.relayToken ?? "");
  const [relayGroups, setRelayGroups] = createSignal(s?.relayGroups ?? "");
  // 团队 Skills：缓存落在 <configDir>/team-skills/，只有 /team:<name> 显式使用才对会话生效。
  const [teamSkillsEnabled, setTeamSkillsEnabled] = createSignal(s?.teamSkillsEnabled ?? true);
  const [teamSkillList, setTeamSkillList] = createSignal<TeamSkillInfo[]>([]);
  const [teamSkillBusy, setTeamSkillBusy] = createSignal(false);
  const [teamSkillMsg, setTeamSkillMsg] = createSignal("");
  const [teamSkillDraft, setTeamSkillDraft] = createSignal<{
    name: string;
    description: string;
    content: string;
    /** 新建可改名；编辑已有 skill 锁定名称，避免改出重复条目 */
    isNew: boolean;
    /** 辅助文件原样回传，发布时不会被清空 */
    files: TeamSkillFile[];
  } | null>(null);
  const [automationMcpEnabled, setAutomationMcpEnabled] = createSignal(
    s?.automationMcpSessionsEnabled ?? false,
  );
  const [showAutomationMcpSessions, setShowAutomationMcpSessions] = createSignal(s?.showAutomationMcpSessions ?? false);
  const [automationMcpPort, setAutomationMcpPort] = createSignal(
    s?.automationMcpPort ?? 24680,
  );
  const [automationMcpToken, setAutomationMcpToken] = createSignal(
    s?.automationMcpToken ?? "",
  );
  const [automationMcpStatus, setAutomationMcpStatus] = createSignal<{
    enabled: boolean;
    running: boolean;
    port: number;
    url: string;
    token: string;
    executablePath: string;
    error?: string | null;
  } | null>(null);
  const [automationMcpMsg, setAutomationMcpMsg] = createSignal("");
  const refreshAutomationMcpStatus = async () => {
    try {
      const next = await api.getAutomationMcpStatus();
      setAutomationMcpStatus(next);
      if (next.token) setAutomationMcpToken(next.token);
    } catch { /* ignore */ }
  };
  const resetAutomationMcpToken = async () => {
    try {
      const next = await api.regenerateAutomationMcpToken();
      setAutomationMcpStatus(next);
      setAutomationMcpToken(next.token);
      setAutomationMcpMsg("已生成新的 Bearer Token");
    } catch (err) {
      setAutomationMcpMsg(`重置 Token 失败：${String(err)}`);
    }
  };
  const copyAutomationConfig = async (kind: "stdio" | "http") => {
    const status = automationMcpStatus();
    const exe = status?.executablePath || "Nova.exe";
    const portNum = Math.min(65535, Math.max(0, Math.floor(Number(automationMcpPort()) || 0)));
    const url = status?.running ? status.url : `http://127.0.0.1:${portNum || 24680}/mcp`;
    const token = automationMcpToken().trim() || status?.token || "<保存后自动生成>";
    const snippet = kind === "stdio"
      ? JSON.stringify({
          mcpServers: {
            "nova-automation": {
              command: exe,
              args: ["--mcp-automation"],
            },
          },
        }, null, 2)
      : JSON.stringify({
          mcpServers: {
            "nova-automation": {
              url,
              headers: {
                Authorization: `Bearer ${token}`,
              },
            },
          },
        }, null, 2);
    try {
      await navigator.clipboard.writeText(snippet);
      setAutomationMcpMsg(kind === "stdio" ? "已复制 stdio MCP 配置" : "已复制 Streamable HTTP 配置");
    } catch (err) {
      setAutomationMcpMsg(`复制失败：${String(err)}`);
    }
  };
  const [remoteQr, setRemoteQr] = createSignal<{ url: string; dataUrl: string; code: string } | null>(null);
  const [roamingFolders, setRoamingFolders] = createSignal<string[]>(state.roamingFolders);
  const [roamingFoldersLoading, setRoamingFoldersLoading] = createSignal(false);
  // 用户增删改过行：此后漫游目录只以用户操作为准，不再被外部事件覆盖。
  const [roamingFoldersDirty, setRoamingFoldersDirty] = createSignal(false);
  // 「添加一行」式共享模型选择器的草稿状态：选完即加入列表并复位为空。
  const [globalInstructions, setGlobalInstructions] = createSignal("");
  const [globalInstructionsPath, setGlobalInstructionsPath] = createSignal("");
  const [globalInstructionTargets, setGlobalInstructionTargets] = createSignal<
    AgentInstructionTarget[]
  >([]);
  const [globalInstructionsLoading, setGlobalInstructionsLoading] = createSignal(false);
  const [globalInstructionsBusy, setGlobalInstructionsBusy] = createSignal(false);
  const [globalInstructionsDirty, setGlobalInstructionsDirty] = createSignal(false);
  const [globalInstructionsMsg, setGlobalInstructionsMsg] = createSignal("");
  const [promptTriggers, setPromptTriggers] = createSignal<PromptTrigger[]>([]);
  const editPromptTrigger = (index: number, patch: Partial<PromptTrigger> | null) => {
    setPromptTriggers((list) =>
      patch ? list.map((item, i) => (i === index ? { ...item, ...patch } : item)) : list.filter((_, i) => i !== index),
    );
    setGlobalInstructionsDirty(true);
    setGlobalInstructionsMsg("");
  };
  const [verifying, setVerifying] = createSignal(false);
  const [verifyMsg, setVerifyMsg] = createSignal("");

  // Starlink：连接目标机（A 侧）+ 本机服务开关（B 侧）。全部走本机 starlink_* 命令，
  // 因此在已连接 B 的情况下也能稳定控制自己。
  const [slServer, setSlServer] = createSignal(
    // 已连目标机时优先带出当前实际用的地址，而不是目标机的 relayServer。
    starlinkStatus().server || starlinkStatus().localStarlinkServer || starlinkStatus().localRelayServer || relayServer(),
  );
  const [slToken, setSlToken] = createSignal("");
  const [slShowToken, setSlShowToken] = createSignal(false);
  const [slBusy, setSlBusy] = createSignal(false);
  const [slError, setSlError] = createSignal("");
  const [slNotice, setSlNotice] = createSignal("");
  const doStarlinkConnect = async () => {
    const server = slServer().trim();
    const token = slToken().trim();
    if (!server) { setSlError("请先填写 Starlink 中转站地址。"); return; }
    if (!token) { setSlError("请先填写目标机的 Starlink 配对码。"); return; }
    setSlBusy(true);
    setSlError("");
    setSlNotice("正在验证并连接目标机…");
    try {
      await connectStarlink(server, token);
    } catch (error) {
      setSlNotice("");
      setSlError(String(error));
    } finally {
      setSlBusy(false);
    }
  };
  const doStarlinkDisconnect = async () => {
    setSlBusy(true);
    setSlError("");
    try {
      await disconnectStarlink();
    } catch (error) {
      setSlNotice("");
      setSlError(String(error));
      setSlBusy(false);
    }
  };
  const toggleHostEnabled = async (enabled: boolean) => {
    setSlError("");
    try {
      await setStarlinkHostEnabled(enabled);
    } catch (error) {
      setSlError(String(error));
    }
  };
  const [showLogs, setShowLogs] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [restarting, setRestarting] = createSignal(false);
  const [restartMsg, setRestartMsg] = createSignal("");
  const [environmentRefreshing, setEnvironmentRefreshing] = createSignal(false);
  const [environmentRefreshMsg, setEnvironmentRefreshMsg] = createSignal("");
  const [environmentRefreshFailed, setEnvironmentRefreshFailed] = createSignal(false);

  const restartAgents = async () => {
    setRestarting(true);
    setRestartMsg("");
    try {
      await api.restartAgents();
      setRestartMsg("已重启所有 agent 进程");
      setTimeout(() => setRestartMsg(""), 4000);
    } catch (e) {
      setRestartMsg(`重启失败：${String(e)}`);
    } finally {
      setRestarting(false);
    }
  };

  const refreshEnvironmentVariables = async () => {
    setEnvironmentRefreshing(true);
    setEnvironmentRefreshMsg("");
    setEnvironmentRefreshFailed(false);
    try {
      const count = await api.refreshEnvironmentVariables();
      setEnvironmentRefreshMsg(`已刷新 ${count} 个环境变量`);
    } catch (e) {
      setEnvironmentRefreshFailed(true);
      setEnvironmentRefreshMsg(`刷新失败：${String(e)}`);
    } finally {
      setEnvironmentRefreshing(false);
    }
  };

  const sceneAgentKinds = createMemo<AgentKind[]>(() =>
    ALL_AGENT_KINDS.filter((kind) => (kind === "lyra" ? lyraEnabled() : false)),
  );

  const sceneRowKinds = (_kind: AgentKind): AgentKind[] => sceneAgentKinds();
  const editScene = (key: SceneKey, edit: (list: SceneModels[SceneKey]) => SceneModels[SceneKey]) =>
    setSceneModels((current) => ({ ...current, [key]: edit(current[key]) }));
  const moveSceneModel = (key: SceneKey, index: number, delta: number) =>
    editScene(key, (list) => {
      const next = [...list];
      const target = index + delta;
      if (target < 0 || target >= next.length) return list;
      [next[index], next[target]] = [next[target], next[index]];
      return next;
    });
  const updateSessionShortcut = (
    index: number,
    patch: Partial<Pick<SessionShortcut, "keys" | "action" | "target">>,
  ) => {
    setSessionShortcuts((current) =>
      current.map((item, itemIndex) => (itemIndex === index ? { ...item, ...patch } : item)),
    );
  };
  const addSessionShortcut = () => {
    setSessionShortcuts((current) => [
      ...current,
      {
        id: newSessionShortcutId(),
        keys: "",
        action: modelsLocked() ? "newSession" : "selectModel",
        target: "",
      },
    ]);
  };
  const removeSessionShortcut = (index: number) => {
    setSessionShortcuts((current) => current.filter((_, itemIndex) => itemIndex !== index));
  };
  const addTerminalMenuItem = () => {
    setTerminalMenuItems((current) => [
      ...current,
      {
        id: newSessionShortcutId(),
        name: "",
        mode: "command",
        bypassPermissions: true,
        model: "",
        agyAccountId: "",
        codexAccountId: "",
        unlockRegion: false,
        command: "",
        shell: "",
        argsText: "",
      },
    ]);
  };
  const addAntigravityMenuItem = () => {
    setTerminalMenuItems((current) => [
      ...current,
      {
        id: newSessionShortcutId(),
        name: "Antigravity",
        mode: "antigravity",
        bypassPermissions: true,
        model: "",
        agyAccountId: "",
        codexAccountId: "",
        unlockRegion: false,
        command: "",
        shell: "",
        argsText: "",
      },
    ]);
  };
  const addDevinMenuItem = () => {
    setTerminalMenuItems((current) => [
      ...current,
      {
        id: newSessionShortcutId(),
        name: "Devin",
        mode: "devin",
        bypassPermissions: true,
        model: "",
        agyAccountId: "",
        codexAccountId: "",
        unlockRegion: false,
        command: "",
        shell: "",
        argsText: "",
      },
    ]);
  };
  const addCodexMenuItem = () => {
    setTerminalMenuItems((current) => [
      ...current,
      {
        id: newSessionShortcutId(),
        name: "Codex",
        mode: "codex",
        bypassPermissions: true,
        model: "",
        agyAccountId: "",
        codexAccountId: "",
        unlockRegion: false,
        command: "",
        shell: "",
        argsText: "",
      },
    ]);
  };
  const updateTerminalMenuItem = (
    index: number,
    patch: Partial<DraftTerminalMenuItem>,
  ) => {
    setTerminalMenuItems((current) =>
      current.map((item, itemIndex) => (itemIndex === index ? { ...item, ...patch } : item)),
    );
  };
  const moveTerminalMenuItem = (index: number, delta: number) => {
    setTerminalMenuItems((current) => {
      const target = index + delta;
      if (target < 0 || target >= current.length) return current;
      const next = [...current];
      [next[index], next[target]] = [next[target], next[index]];
      return next;
    });
  };
  const removeTerminalMenuItem = (index: number) => {
    setTerminalMenuItems((current) => current.filter((_, itemIndex) => itemIndex !== index));
  };
  const draftTerminalMenuItems = (): TerminalMenuItem[] =>
    terminalMenuItems()
      .map((item): TerminalMenuItem => {
        const isAgy = item.mode === "antigravity";
        const isDevin = item.mode === "devin";
        const isCodex = item.mode === "codex";
        const isCli = isAgy || isDevin || isCodex;
        return {
          id: item.id || newSessionShortcutId(),
          name: item.name.trim(),
          mode: isAgy ? "antigravity" : isDevin ? "devin" : isCodex ? "codex" : "command",
          bypassPermissions: item.bypassPermissions,
          model: isCli ? item.model.trim() : "",
          agyAccountId: isAgy && item.agyAccountId ? item.agyAccountId : undefined,
          codexAccountId: isCodex && item.codexAccountId ? item.codexAccountId : undefined,
          unlockRegion: !isDevin && !isCodex && item.unlockRegion ? true : undefined,
          command: isCli ? "" : item.command.replace(/\r\n/g, "\n").trimEnd(),
          shell: isCli ? "" : item.shell.trim(),
          args: isCli ? [] : item.argsText.split(/\r?\n/).filter((arg) => arg.length > 0),
        };
      })
      .filter((item) => item.name.length > 0);
  const VALID_SHORTCUT_ACTIONS: ReadonlySet<SessionShortcutAction> = new Set([
    "selectProject",
    "selectModel",
    "newSession",
    "openUnread",
    "insertText",
    "closeTab",
    "reopenClosedTab",
    "nextTab",
    "prevTab",
    "openAllSessions",
    "openProjects",
  ]);
  const normalizeShortcutAction = (action: string): SessionShortcutAction =>
    VALID_SHORTCUT_ACTIONS.has(action as SessionShortcutAction)
      ? (action as SessionShortcutAction)
      : "selectModel";

  const draftSessionShortcuts = (): SessionShortcut[] =>
    sessionShortcuts()
      .map((item): SessionShortcut => ({
        id: item.id || newSessionShortcutId(),
        keys: item.keys.trim(),
        action: normalizeShortcutAction(item.action),
        target: item.target.trim(),
      }))
      .filter((item) => {
        if (!item.keys) return false;
        if (TARGETLESS_SHORTCUT_ACTIONS.has(item.action)) return true;
        return item.target.length > 0;
      });

  let roamingFoldersLoaded = false;
  const loadRoamingFolders = async () => {
    if (roamingFoldersLoaded || roamingFoldersLoading()) return;
    setRoamingFoldersLoading(true);
    try {
      const folders = await api.listRoamingFolders();
      setRoamingFolders(folders);
      roamingFoldersLoaded = true;
    } finally {
      setRoamingFoldersLoading(false);
    }
  };
  const addRoamingFolder = (path: string) => {
    if (!path) return;
    setRoamingFoldersDirty(true);
    setRoamingFolders((current) => {
      const key = projectPathKey(path);
      return current.some((folder) => projectPathKey(folder) === key) ? current : [...current, path];
    });
  };
  const replaceRoamingFolder = (oldPath: string, newPath: string) => {
    if (!newPath) return;
    const oldKey = projectPathKey(oldPath);
    const newKey = projectPathKey(newPath);
    if (oldKey === newKey) return;
    setRoamingFoldersDirty(true);
    setRoamingFolders((current) => {
      if (current.some((folder) => projectPathKey(folder) === newKey)) {
        // 目标已在列表中：移除旧行避免重复
        return current.filter((folder) => projectPathKey(folder) !== oldKey);
      }
      return current.map((folder) => (projectPathKey(folder) === oldKey ? newPath : folder));
    });
  };
  const removeRoamingFolderAt = (index: number) => {
    setRoamingFoldersDirty(true);
    setRoamingFolders((current) => current.filter((_, i) => i !== index));
  };
  /** 本地项目全部已共享时隐藏添加入口，避免重复选择无反馈 */
  const allProjectsShared = createMemo(
    () =>
      state.projects.length > 0 &&
      state.projects.every((project) =>
        roamingFolders().some((folder) => projectPathKey(folder) === projectPathKey(project.path)),
      ),
  );

  let globalInstructionsLoaded = false;
  const loadGlobalInstructions = async () => {
    if (globalInstructionsLoaded || globalInstructionsLoading()) return;
    setGlobalInstructionsLoading(true);
    setGlobalInstructionsMsg("");
    try {
      const config = await api.getGlobalAgentInstructions();
      setGlobalInstructions(config.content);
      setGlobalInstructionsPath(config.path);
      setGlobalInstructionTargets(config.targets);
      setPromptTriggers(config.triggers);
      setGlobalInstructionsDirty(false);
      globalInstructionsLoaded = true;
    } catch (error) {
      setGlobalInstructionsMsg(`加载失败：${String(error)}`);
    } finally {
      setGlobalInstructionsLoading(false);
    }
  };
  const syncGlobalInstructions = async () => {
    setGlobalInstructionsBusy(true);
    setGlobalInstructionsMsg("");
    try {
      const enabledAgentKinds = globalInstructionTargets()
        .filter((target) => target.enabled)
        .map((target) => target.agentKind);
      const config = await api.setGlobalAgentInstructions(
        globalInstructions(),
        enabledAgentKinds,
        promptTriggers(),
      );
      setGlobalInstructions(config.content);
      setGlobalInstructionsPath(config.path);
      setGlobalInstructionTargets(config.targets);
      setPromptTriggers(config.triggers);
      setGlobalInstructionsDirty(false);
      const conflicts = config.targets.filter(
        (target) => target.status === "conflict" || target.status === "error",
      ).length;
      setGlobalInstructionsMsg(
        conflicts > 0
          ? `已同步，其余 ${conflicts} 个冲突入口未覆盖，请检查下方状态。`
          : "已同步到启用的后端；正在运行的 Agent 重启后读取新配置。",
      );
      return config;
    } finally {
      setGlobalInstructionsBusy(false);
    }
  };


  const verifyRelay = async () => {
    setVerifying(true);
    setVerifyMsg("");
    try {
      const online = await api.verifyRelay(
        relayServer().trim(),
        relayToken().trim(),
        relayGroups().trim(),
      );
      setVerifyMsg(`连接正常 ✓ 本群组在线 ${online} 人`);
    } catch (e) {
      setVerifyMsg(`✗ ${String(e)}`);
    } finally {
      setVerifying(false);
    }
  };

  // 版本与更新
  const [version, setVersion] = createSignal("");
  const [checking, setChecking] = createSignal(false);
  const [checkResult, setCheckResult] = createSignal("");
  const [updateChannel, setUpdateChannel] = createSignal<Settings["updateChannel"]>(
    s?.updateChannel ?? "release",
  );
  onSettled(() => { void getVersion().then(setVersion); });
  const changeUpdateChannel = (channel: Settings["updateChannel"]) => {
    if (channel === updateChannel()) return;
    // 这里只修改设置草稿；取消弹窗不会切换通道，也不会触发下载。
    setUpdateChannel(channel);
    setCheckResult("");
  };
  const checkNow = async () => {
    setChecking(true);
    setCheckResult("");
    try {
      setCheckResult(await checkAndStageUpdate());
    } catch (e) {
      setCheckResult(String(e));
    } finally {
      setChecking(false);
    }
  };

  const draftSettings = (): Settings => ({
    // 保留本地 provider 连接参数；独立 ACP/app-server 设置不再暴露。
    claudePath: state.settings?.claudePath ?? s?.claudePath ?? "claude-agent-acp",
    devinPath: devinPath().trim() || "devin",
    workbuddyPath: workbuddyPath().trim(),
    codexPath: state.settings?.codexPath ?? s?.codexPath ?? "codex",
    codexCliPath: codexCliPath().trim() || "codex",
    windowsShellShimEnabled: windowsShellShimEnabled(),
    powershellUtf8Enabled: powershellUtf8Enabled(),
    autoChangeProjectEnabled: autoChangeProjectEnabled(),
    ponytailEnabled: ponytailEnabled(),
    flowSchedulerEnabled: lyraScheduler() === "flow",
    lyraScheduler: lyraScheduler(),
    effortGovernorEnabled: effortGovernorEnabled(),
    ponytailLevel: ponytailLevel(),
    checkpointEnabled: checkpointEnabled(),
    // 新会话页的开关，设置页不编辑，只保留原值。
    // 这些字段弹窗里不直接编辑：读实时值，避免旧快照把另一处的改动回滚。
    headlessBrowserEnabled: state.settings?.headlessBrowserEnabled ?? false,
    autoMode: state.settings?.autoMode ?? false,
    contextRetrievalMode: contextRetrievalMode(),
    contextCompaction: contextCompaction(),
    projectMemoryEnabled: false,

    defaultMode: "build",
    sceneModels: modelsLocked() && state.settings ? snapshot(state.settings.sceneModels) : sceneModels(),
    editor: editor().trim() || "code",
    terminalShell: terminalShell().trim(),
    terminalArgs: terminalArgs().split(/\r?\n/).filter(arg => arg.length > 0),
    terminalInitCommand: terminalInitCommand().trim(),
    terminalFontSize: Math.min(24, Math.max(10, Math.round(terminalFontSize() || 13))),
    terminalMenuItems: draftTerminalMenuItems(),
    theme: state.theme,
    relayServer: relayServer().trim(),
    relayToken: relayToken().trim(),
    relayGroups: relayGroups().trim(),
    teamSkillsEnabled: teamSkillsEnabled(),
    // Starlink 开关/地址由独立命令即时落盘，设置页只是展示：
    // 激活时保留磁盘原值（否则保存会回滚目标机的配置），否则取本机 host 的实时状态。
    starlinkHostEnabled: starlinkStatus().active ? (s?.starlinkHostEnabled ?? false) : starlinkStatus().host.enabled,
    starlinkServer: starlinkStatus().active ? (s?.starlinkServer ?? "") : starlinkStatus().localStarlinkServer,
    automationMcpSessionsEnabled: automationMcpEnabled(),
    showAutomationMcpSessions: showAutomationMcpSessions(),
    automationMcpPort: Math.min(65535, Math.max(0, Math.floor(Number(automationMcpPort()) || 0))),
    automationMcpToken: automationMcpToken().trim(),
    modelFavorites: state.settings?.modelFavorites ? snapshot(state.settings.modelFavorites) : [],
    workspaceLayout: state.settings?.workspaceLayout ? snapshot(state.settings.workspaceLayout) : undefined,
    sessionShortcuts: draftSessionShortcuts(),
    meteorEnabled: meteorEnabled(),
    meteorShortcut: meteorShortcut().trim(),
    meteorClipboard: meteorClipboard(),
    meteorPasteShortcut: meteorPasteShortcut().trim(),
    jianpuShortcut: jianpuShortcut().trim(),
    lyraEnabled: lyraEnabled(),
    subagentModelKeywords: subagentKeywords()
      .split(/\r?\n/)
      .map((keyword) => keyword.trim())
      .filter((keyword) => keyword.length > 0),
    antigravityEnabled: false,
    antigravityPath: antigravityPath().trim() || "agy",
    worktreeDir: worktreeDir().trim(),
    updateChannel: updateChannel(),
    sessionAutoCleanupEnabled: sessionAutoCleanupEnabled(),
    sessionAutoCleanupHours: Math.max(1, Math.floor(sessionAutoCleanupHours() || 24 * 30)),
    knowledgeGraphEnabled: knowledgeGraphEnabled(),
    simpleMode: simpleMode(),
    historyDisplayMode: historyDisplayMode(),
    customEnvVars: Object.fromEntries(
      customEnvVars()
        .map((item) => [item.name.trim(), item.value] as const)
        .filter(([name]) => name.length > 0),
    ),
  });

  createEffect(tab, selected => {
    if (selected !== "team") return;
    void loadRoamingFolders();
    void refreshAutomationMcpStatus();
  });

  // 切到 Starlink 页时拉一次最新状态：本机接入数/错误可能在别处已经变了。
  createEffect(tab, selected => {
    if (selected === "starlink") void refreshStarlinkStatus();
  });

  createEffect(tab, selected => {
    if (selected === "instructions") void loadGlobalInstructions();
  });

  // 弹窗开着时，其他窗口/另一台机器可能改了这些清单：按页签静默刷新，
  // 但绝不覆盖用户正在编辑的草稿（*Dirty 为真时跳过）。
  onSettled(() => {
    let disposed = false;
    const unlistens: Array<() => void> = [];
    const track = (promise: Promise<() => void>) =>
      void promise.then((off) => { if (disposed) off(); else unlistens.push(off); }).catch(() => {});
    track(listen("skills:changed", () => {
      if (tab() === "skills") void refreshSkills();
    }));
    track(listen("worktrees:changed", () => {
      if (tab() === "worktree") void refreshWorktrees();
    }));
    track(listen("team-skills:changed", () => {
      if (tab() === "team") void refreshTeamSkills();
    }));
    track(listen<GlobalAgentInstructions>("instructions:changed", (event) => {
      // 用户有未保存的修改时不覆盖。
      if (!globalInstructionsLoaded || globalInstructionsDirty()) return;
      const config = event.payload;
      if (!config || typeof config !== "object") return;
      setGlobalInstructions(config.content);
      setGlobalInstructionsPath(config.path);
      setGlobalInstructionTargets(config.targets);
      setPromptTriggers(config.triggers);
    }));
    track(listen<string[]>("roaming:changed", (event) => {
      // 用户增删改过行就不覆盖，否则会丢掉刚编辑的内容。
      if (!Array.isArray(event.payload) || roamingFoldersDirty()) return;
      setRoamingFolders(event.payload);
    }));
    return () => {
      disposed = true;
      for (const off of unlistens) off();
    };
  });

  // 远端重置 Automation MCP token 时，输入框要跟着变（否则保存会写回旧 token）。
  createEffect(() => state.settings?.automationMcpToken, (token) => {
    if (typeof token === "string" && token !== automationMcpToken()) {
      setAutomationMcpToken(token);
      void refreshAutomationMcpStatus();
    }
  });

  // 会话批量管理
  const [managing, setManaging] = createSignal(false);
  const [sel, setSel] = createSignal<Record<string, boolean>>({});
  const [deleting, setDeleting] = createSignal(false);
  const deletable = createMemo(() => state.threads.filter((t) => !state.running[t.id]));
  const selectedIds = createMemo(() =>
    deletable()
      .filter((t) => sel()[t.id])
      .map((t) => t.id),
  );
  const allSelected = createMemo(
    () => deletable().length > 0 && deletable().every((t) => sel()[t.id]),
  );
  const toggleAll = () => {
    const on = !allSelected();
    const next: Record<string, boolean> = {};
    if (on) for (const t of deletable()) next[t.id] = true;
    setSel(next);
  };
  const removeSelected = async () => {
    const ids = selectedIds();
    if (ids.length === 0) return;
    const ok = await confirm(`删除选中的 ${ids.length} 个会话？聊天记录将一并删除。`, {
      title: "批量删除会话",
      kind: "warning",
    });
    if (!ok) return;
    setDeleting(true);
    try {
      await deleteThreads(ids);
      setSel({});
    } finally {
      setDeleting(false);
    }
  };

  // worktree 管理
  const [worktreeDir, setWorktreeDir] = createSignal(s?.worktreeDir ?? "");
  // skills 管理（集中存放 ~/.nova/skills）
  const [skillsDir, setSkillsDir] = createSignal("");
  const [skills, setSkills] = createSignal<SkillInfo[]>([]);
  const [skillsLoading, setSkillsLoading] = createSignal(false);
  const [skillsBusy, setSkillsBusy] = createSignal(false);
  const [skillsDragging, setSkillsDragging] = createSignal(false);
  const [skillsMsg, setSkillsMsg] = createSignal("");
  const [worktrees, setWorktrees] = createSignal<WorktreeRecord[]>([]);
  const [wtLoading, setWtLoading] = createSignal(false);
  const [wtDelBranch, setWtDelBranch] = createSignal<Record<string, boolean>>({});
  const refreshWorktrees = async () => {
    setWtLoading(true);
    try {
      setWorktrees(await api.listWorktrees());
    } finally {
      setWtLoading(false);
    }
  };
  // 进入 Worktree 页时拉取一次列表
  createEffect(tab, selected => {
    if (selected === "worktree") void refreshWorktrees();
  });
  const pickWorktreeDir = async () => {
    const dir = await openDialog({ directory: true, title: "选择 worktree 根目录" });
    if (typeof dir === "string" && dir) setWorktreeDir(dir);
  };
  const removeWt = async (w: WorktreeRecord) => {
    // 直接检出用户已有分支的 worktree 没有「删分支」可言（后端也会强制忽略）
    const del = !!wtDelBranch()[w.id] && w.ownedBranch !== false;
    const ok = await confirm(
      del
        ? `移除 worktree「${w.branch}」并删除该分支？分支上未合并/未推送的提交会一并丢失，属于该目录的会话历史也会一起删除。`
        : `移除 worktree「${w.branch}」的工作目录？分支保留，未提交的改动会丢弃，属于该目录的会话历史也会一起删除。`,
      { title: "移除 worktree", kind: "warning" },
    );
    if (!ok) return;
    try {
      await api.removeWorktree(w.id, del);
    } catch (e) {
      await message(String(e), { kind: "error" });
    } finally {
      await refreshWorktrees();
    }
  };

  const refreshSkills = async () => {
    setSkillsLoading(true);
    try {
      const [dir, list] = await Promise.all([api.getSkillsDir(), api.listSkills()]);
      setSkillsDir(dir);
      setSkills(list);
    } catch (e) {
      setSkillsMsg(`加载失败：${String(e)}`);
    } finally {
      setSkillsLoading(false);
    }
  };
  createEffect(tab, selected => {
    if (selected === "skills") void refreshSkills();
  });

  const installSkillPaths = async (paths: string[], source: "local" | "remote" = "local") => {
    if (paths.length === 0) return;
    setSkillsBusy(true);
    setSkillsMsg("");
    const okNames: string[] = [];
    const errors: string[] = [];
    for (const path of paths) {
      try {
        const info = await installSkillFromPath(path, source);
        okNames.push(info.name);
      } catch (e) {
        errors.push(`${path.split(/[\\/]/).pop()}: ${String(e)}`);
      }
    }
    await refreshSkills();
    setSkillsBusy(false);
    if (okNames.length > 0) {
      setSkillsMsg(`已安装：${okNames.join("、")}（已同步到各后端）`);
    }
    if (errors.length > 0) {
      setSkillsMsg((prev) => (prev ? `${prev}；` : "") + errors.join("；"));
    }
  };

  /**
   * Starlink 下 zip 在 A 机、安装在 B 机：先读本机字节再让目标机安装。
   * 文件夹只能在目标机上：路径来自 RemoteDirPickerModal 时（source="remote"）直接交给目标机安装。
   */
  const installSkillFromPath = async (path: string, source: "local" | "remote"): Promise<SkillInfo> => {
    if (!isStarlinkActive() || source === "remote") return api.installSkill(path);
    if (!/\.zip$/i.test(path)) {
      throw new Error("Starlink 模式下不支持直接拖入本机文件夹，请打包为 .zip 拖入或点击「选择文件夹…」选择目标机目录");
    }
    const file = await api.starlinkReadLocalFile(path);
    return api.installSkillZipBytes(file.name, file.dataBase64);
  };

  const pickSkillZip = async () => {
    const selected = await openDialog({
      multiple: true,
      title: "选择 skill zip 或文件夹",
      filters: [{ name: "Skill 包", extensions: ["zip"] }],
    });
    const paths = Array.isArray(selected) ? selected : selected ? [selected] : [];
    await installSkillPaths(paths.filter((p): p is string => typeof p === "string"));
  };

  const pickSkillFolder = async () => {
    const dir = await openDialog({ directory: true, title: "选择 skill 文件夹（含 SKILL.md）" });
    // Starlink 下这个目录是 RemoteDirPickerModal 选出来的目标机路径，不能再当本机文件夹校验。
    if (typeof dir === "string" && dir) await installSkillPaths([dir], "remote");
  };

  const removeSkillItem = async (sk: SkillInfo) => {
    const ok = await confirm(`删除 skill「${sk.name}」？各后端中的对应快捷方式也会移除。`, {
      title: "删除 skill",
      kind: "warning",
    });
    if (!ok) return;
    setSkillsBusy(true);
    try {
      await api.removeSkill(sk.name);
      setSkillsMsg(`已删除：${sk.name}`);
      await refreshSkills();
    } catch (e) {
      await message(String(e), { kind: "error" });
    } finally {
      setSkillsBusy(false);
    }
  };

  const openSkillsDir = async () => {
    const dir = skillsDir() || (await api.getSkillsDir());
    if (!dir) return;
    try {
      await api.openInExplorer(dir);
    } catch (e) {
      await message(String(e), { kind: "error" });
    }
  };

  const resyncSkills = async () => {
    setSkillsBusy(true);
    try {
      await api.syncSkills();
      setSkillsMsg("已重新同步到各后端全局 skills 目录");
    } catch (e) {
      setSkillsMsg(`同步失败：${String(e)}`);
    } finally {
      setSkillsBusy(false);
    }
  };

  // ===== 团队 Skills =====
  const refreshTeamSkills = async () => {
    setTeamSkillBusy(true);
    try {
      setTeamSkillList(await api.listTeamSkills());
    } catch (e) {
      setTeamSkillMsg(`加载团队 Skill 失败：${String(e)}`);
    } finally {
      setTeamSkillBusy(false);
    }
  };
  createEffect(tab, (selected) => {
    if (selected === "team") void refreshTeamSkills();
  });
  const syncTeamSkillList = async () => {
    setTeamSkillBusy(true);
    setTeamSkillMsg("");
    try {
      const list = await api.syncTeamSkills();
      setTeamSkillList(list);
      setTeamSkillMsg(`已同步：${list.length} 个团队 Skill`);
    } catch (e) {
      setTeamSkillMsg(`同步失败：${String(e)}`);
    } finally {
      setTeamSkillBusy(false);
    }
  };
  const editTeamSkill = async (name: string) => {
    setTeamSkillBusy(true);
    setTeamSkillMsg("");
    try {
      const detail = await api.getTeamSkill(name);
      setTeamSkillDraft({
        name: detail.name,
        description: detail.description,
        content: detail.content,
        isNew: false,
        files: detail.files ?? [],
      });
    } catch (e) {
      setTeamSkillMsg(`读取失败：${String(e)}`);
    } finally {
      setTeamSkillBusy(false);
    }
  };
  const saveTeamSkill = async () => {
    const draft = teamSkillDraft();
    if (!draft) return;
    if (!draft.name.trim()) {
      setTeamSkillMsg("请填写技能名称（字母/数字/点/下划线/中划线）");
      return;
    }
    if (!draft.content.trim()) {
      setTeamSkillMsg("请填写 SKILL.md 正文");
      return;
    }
    setTeamSkillBusy(true);
    setTeamSkillMsg("");
    try {
      const info = await api.publishTeamSkill(
        draft.name.trim(),
        draft.description.trim(),
        draft.content,
        draft.files,
      );
      setTeamSkillMsg(`已保存：/team:${info.name}（在会话里输入才会生效）`);
      setTeamSkillDraft(null);
      await refreshTeamSkills();
    } catch (e) {
      setTeamSkillMsg(`保存失败：${String(e)}`);
    } finally {
      setTeamSkillBusy(false);
    }
  };
  const removeTeamSkillItem = async (skill: TeamSkillInfo) => {
    const ok = await confirm(
      `删除团队 Skill「${skill.name}」？同群组的所有人都会失去它，已经在用的会话也会失效。`,
      { title: "删除团队 Skill", kind: "warning" },
    );
    if (!ok) return;
    setTeamSkillBusy(true);
    try {
      await api.removeTeamSkill(skill.name);
      setTeamSkillMsg(`已删除：${skill.name}`);
      await refreshTeamSkills();
    } catch (e) {
      await message(String(e), { kind: "error" });
    } finally {
      setTeamSkillBusy(false);
    }
  };
  /** zip/文件夹统一走 publishPath；Starlink 下 zip 在 A 机，要先读本机字节再交给目标机。 */
  const publishTeamSkillFromLocal = async (path: string, isZip: boolean) => {
    setTeamSkillBusy(true);
    setTeamSkillMsg("");
    try {
      const info = isZip && isStarlinkActive()
        ? await api.starlinkReadLocalFile(path).then((file) => api.publishTeamSkillZipBytes(file.name, file.dataBase64))
        : await api.publishTeamSkillPath(path);
      setTeamSkillMsg(`已上传：/team:${info.name}（在会话里输入才会生效）`);
      await refreshTeamSkills();
    } catch (e) {
      setTeamSkillMsg(`上传失败：${String(e)}`);
    } finally {
      setTeamSkillBusy(false);
    }
  };
  const pickTeamSkillZip = async () => {
    const selected = await openDialog({
      multiple: false,
      title: "选择团队 Skill 压缩包（含 SKILL.md）",
      filters: [{ name: "Skill 包", extensions: ["zip"] }],
    });
    if (typeof selected === "string" && selected) await publishTeamSkillFromLocal(selected, true);
  };
  const pickTeamSkillFolder = async () => {
    const dir = await openDialog({ directory: true, title: "选择团队 Skill 文件夹（含 SKILL.md）" });
    if (typeof dir === "string" && dir) await publishTeamSkillFromLocal(dir, false);
  };

  // 设置弹层打开期间屏蔽聊天区拖放；Skills 页接管 zip/文件夹拖入
  onSettled(() => {
    setFileDropBlocked(true);
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    try {
      void getCurrentWebview()
        .onDragDropEvent((event) => {
          if (tab() !== "skills") {
            if (event.payload.type === "drop" || event.payload.type === "leave") {
              setSkillsDragging(false);
            }
            return;
          }
          if (event.payload.type === "enter" || event.payload.type === "over") {
            setSkillsDragging(true);
          } else if (event.payload.type === "drop") {
            setSkillsDragging(false);
            void installSkillPaths(event.payload.paths);
          } else {
            setSkillsDragging(false);
          }
        })
        .then((fn) => {
          if (cancelled) fn();
          else unlisten = fn;
        })
        .catch(() => setSkillsDragging(false));
    } catch {
      setSkillsDragging(false);
    }
    return () => {
      cancelled = true;
      unlisten?.();
      setFileDropBlocked(false);
    };
  });

  let saveLyraConfig: (() => Promise<void>) | undefined;
  // afterSave 仅供引导第 1 步使用：先落盘后端与 Lyra 配置（此时场景尚未配置），让模型列表加载出来。
  const save = async (afterSave?: () => void) => {
    if (!modelsLocked() && !afterSave && !scenesReady(sceneModels())) {
      setTab("scenes");
      await message("请为每个场景至少配置一个模型后再保存。", { title: "场景模型未配置", kind: "error" });
      return;
    }
    const draftedShortcuts = draftSessionShortcuts();
    const jianpuKeys = jianpuShortcut().trim().toLowerCase();
    if (jianpuKeys && [meteorEnabled() ? meteorShortcut() : "", meteorEnabled() ? meteorPasteShortcut() : "", ...draftedShortcuts.map((item) => item.keys)]
      .some((keys) => keys.trim().toLowerCase() === jianpuKeys)) {
      setTab("meteor");
      await message("剑谱快捷键与 Meteor、星移或会话快捷键冲突，请修改后再保存。", { title: "保存设置失败", kind: "error" });
      return;
    }
    if (meteorEnabled()) {
      const keys = meteorShortcut().trim().toLowerCase();
      const pasteKeys = meteorPasteShortcut().trim().toLowerCase();
      const sessionKeys = draftedShortcuts.map((item) => item.keys.trim().toLowerCase());
      const error = sessionKeys.includes(keys) && keys
          ? "Meteor 快捷键与会话快捷键冲突，请修改后再保存。"
          : pasteKeys && (pasteKeys === keys || sessionKeys.includes(pasteKeys))
            ? "星移快捷键与 Meteor 或会话快捷键冲突，请修改后再保存。" : "";
      if (error) {
        setTab("meteor");
        await message(error, { title: "保存设置失败", kind: "error" });
        return;
      }
    }
    const keyCounts = new Map<string, number>();
    for (const item of draftedShortcuts) {
      const key = item.keys.toLowerCase();
      keyCounts.set(key, (keyCounts.get(key) ?? 0) + 1);
    }
    if ([...keyCounts.values()].some((count) => count > 1)) {
      await message("会话快捷键存在重复按键，请修改后再保存。", {
        title: "保存设置失败",
        kind: "error",
      });
      return;
    }
    if (
      terminalMenuItems().some(
        (item) =>
          !item.name.trim() &&
          (item.mode === "antigravity" || item.command.trim() || item.shell.trim() || item.argsText.trim()),
      )
    ) {
      setTab("general");
      await message("自定义终端菜单项的名称不能为空，请补充名称或删除该项。", {
        title: "保存设置失败",
        kind: "error",
      });
      return;
    }
    setSaving(true);
    const settings = draftSettings();
    settings.relayToken = relayToken().trim();
    const updateChannelChanged =
      settings.updateChannel !== (state.settings?.updateChannel ?? "release");
    const shellShimChanged =
      settings.windowsShellShimEnabled !== (state.settings?.windowsShellShimEnabled ?? false);
    try {
      // 先写 Lyra 配置：校验失败时整体中止，不会只保存一半。
      if (!modelsLocked()) await saveLyraConfig?.();
      await api.setSettings(settings);
      // 首次启用外部 MCP 时后端会自动签发随机 Token，同步拉回最新状态与令牌。
      const latestStatus = await api.getAutomationMcpStatus().catch(() => null);
      if (latestStatus) {
        setAutomationMcpStatus(latestStatus);
        if (latestStatus.token) {
          setAutomationMcpToken(latestStatus.token);
          settings.automationMcpToken = latestStatus.token;
        }
      }
      // 后端不再推送连接状态；Lyra 开关即连接状态（与 get_status 的 agent_enabled 一致）。
      setState(s => { s.settings = settings; s.connected = settings.lyraEnabled !== false; });
      // 只有设置成功持久化后才确认通道切换；检查与下载在后台进行，不阻塞保存或关闭弹窗。
      if (updateChannelChanged) {
        void checkAndStageUpdate().catch((error) =>
          console.error("Background update after channel switch failed", error),
        );
      }
      if (roamingFoldersLoaded) {
        const folders = await api.setRoamingFolders(roamingFolders());
        setRoamingFolders(folders);
        setRoamingFoldersDirty(false);
        setState(s => { s.roamingFolders = folders; });
      }
      if (globalInstructionsLoaded && globalInstructionsDirty()) {
        await syncGlobalInstructions();
      }
      // 中转站配置可能变化，稍后刷新连接状态
      setTimeout(() => void refreshRelayStatus(), 800);
      if (shellShimChanged) {
        await message("Windows 启动 shim 设置已保存，重启 Nova 后生效。", {
          title: "需要重启 Nova",
          kind: "info",
        });
      }
      (afterSave ?? props.onClose)();
    } catch (error) {
      await message(String(error), { title: "保存设置失败", kind: "error" });
    } finally {
      setSaving(false);
    }
  };

  const [pairingBusy, setPairingBusy] = createSignal(false);
  const [pairingCopied, setPairingCopied] = createSignal(false);
  const copyPairing = async (code: string) => {
    try {
      await navigator.clipboard.writeText(code);
      setPairingCopied(true);
    } catch {
      await message("请选中配对码手动复制。", { title: "无法使用剪贴板", kind: "info" });
    }
  };
  const savePublicLauncher = async () => {
    if (isWebStarlinkMode() || starlinkStatus().active) return;
    try {
      const path = await saveDialog({ defaultPath: "Starlink.html", filters: [{ name: "HTML", extensions: ["html"] }] });
      if (!path) return;
      const { default: html } = await import("../starlink/Starlink.html?raw");
      const bytes = new TextEncoder().encode(html);
      const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
      const checksum = Array.from(digest, byte => byte.toString(16).padStart(2, "0")).join("");
      await invoke("starlink_write_local_file", { path, dataBase64: btoa(String.fromCharCode(...bytes)) });
      await message("请通过可信渠道传输此文件。打开前用可信工具计算文件的 SHA-256，与本机显示的值核对。\n\n" + checksum,
        { title: "已保存公网浏览器入口", kind: "info" });
    } catch (error) {
      await message(String(error), { title: "保存浏览器入口失败", kind: "error" });
    }
  };

  const openStarlinkQr = async (regenerate = false) => {
    // 只使用已保存的本机配置。禁止把目标机的 token 与本机中转地址拼在一起。
    const status = starlinkStatus();
    if (pairingBusy() || status.active || !status.host.connected || !status.host.enabled) return;
    setPairingBusy(true);
    try {
      if (regenerate && !await confirm("所有已接入的设备会断开，旧二维码和配对码将失效。继续吗？", {
        title: "重新生成配对码", kind: "warning",
      })) return;
      const server = new URL(status.localRelayServer);
      if ((server.protocol !== "https:" && !privateStarlinkHttp(server)) || server.username || server.password) {
        throw new Error("扫码页仅支持私网、本机或 HTTPS 地址。公网 HTTP 请保存浏览器入口。");
      }
      const token = await getStarlinkPairingCode(regenerate);
      setPairingCopied(false);
      if (regenerate) setRemoteQr(null);
      server.pathname = server.pathname.replace(/\/+$/, "") + "/starlink/";
      server.search = "";
      // URL 片段不会发往 HTTP 日志，登录页消费后立即移除。
      const url = server.href.split("#")[0];
      const dataUrl = await QRCode.toDataURL(url + "#token=" + encodeURIComponent(token), {
        width: 280, margin: 3, errorCorrectionLevel: "M",
      });
      setRemoteQr({ url, dataUrl, code: token });
    } catch (error) {
      await message(String(error), { title: "无法生成 Starlink 二维码", kind: "error" });
    } finally {
      setPairingBusy(false);
    }
  };


  return (
    <div class="modal-backdrop">
      <div class="modal settings-modal">
        <div class="modal-head">
          <span>
            {props.onboarding
              ? `欢迎使用 Nova · 第 ${step() + 1}/${ONBOARDING_STEPS.length} 步：${ONBOARDING_STEPS[step()].title}`
              : "设置"}
          </span>
          <Show when={!props.onboarding}>
            <button class="icon-btn" aria-label="关闭设置" onClick={props.onClose}>
              <IconX size={16} />
            </button>
          </Show>
        </div>

        <nav class="settings-tabs" aria-label="设置分类">
          <For each={visibleTabs()}>
            {(t, i) => (
              <>
                <Show when={i() === 0 || visibleTabs()[i() - 1].group !== t.group}>
                  <div class={["settings-tab-group", { gap: !t.group }]}>{t.group}</div>
                </Show>
                <button
                  type="button"
                  class={{ "settings-tab": true, active: navTab(tab()) === t.id }}
                  aria-current={navTab(tab()) === t.id ? "page" : undefined}
                  onClick={() => setTab(t.id)}
                >
                  {t.name}
                </button>
              </>
            )}
          </For>
        </nav>

        <div class="modal-body" ref={settingsBody}>
          <Show when={props.onboarding}>
            <p class="settings-group-desc">
              {step() === 0
                ? "在 Lyra 中添加模型服务商。本地 Codex / Claude Code 优先使用 CLI 自定义 API，否则使用内置订阅反代，无需 Node 或独立 Agent。需要团队协作 / 漫游 / server 支持时，在「团队」中填写中转站地址和身份 token（可跳过）。点「下一步」会保存配置并加载模型。"
                : "为每个场景选择至少一个模型。后端刚启动时模型列表可能需要稍等；仍没有可选模型时请返回上一步检查后端配置。以后可在「设置」中修改。"}
            </p>
          </Show>
          <Show when={!props.onboarding && navTab(tab()) === "lyra"}>
            <div class="theme-seg lyra-tabs" role="tablist" aria-label="Lyra 设置">
              <For each={LYRA_TABS}>
                {(t) => (
                  <button
                    type="button"
                    role="tab"
                    aria-selected={tab() === t.id ? "true" : "false"}
                    class={{ "theme-seg-btn": true, active: tab() === t.id }}
                    onClick={() => setTab(t.id)}
                  >
                    {t.name}
                  </button>
                )}
              </For>
            </div>
          </Show>
          <Show when={tab() === "jianlai"}>
            <section class="settings-group">
              <h3 class="settings-group-title">剑来 · Chrome 依赖</h3>
              <p class="settings-group-desc">
                browser_* 工具操作真实 Chrome 时需要本机安装 Google Chrome 并加载 Nova 自带的 Chrome 扩展。自动安装会使用「电脑操作」场景模型在临时目录开启新会话，由剑来操作 Chrome 完成安装并开启无痕模式。
              </p>
              <div class="field">
                <div style={{ display: "flex", gap: "8px", "flex-wrap": "wrap" }}>
                  <button type="button" class="btn secondary" disabled={chromeDepBusy()} onClick={() => void checkChromeDep()}>检测 Chrome 依赖</button>
                  <button type="button" class="btn secondary" disabled={chromeDepBusy()} onClick={() => void openChromeDepQuick()}>复制路径并打开扩展目录</button>
                  <button type="button" class="btn primary" disabled={chromeDepBusy() || chromeDep()?.chromePath === null} onClick={() => void installChromeDep()}>用剑来自动安装</button>
                </div>
                <Show when={chromeDep()}>
                  {(dep) => (
                    <span class="field-hint">
                      Chrome：{dep().chromePath ?? "未找到，请先安装 Google Chrome"}
                      <br />
                      Nova Chrome 扩展：{dep().connected ? "已连接" : "未连接"}
                      {dep().connected ? `（${dep().incognitoAllowed ? "已允许无痕" : "未允许无痕"}，版本 ${dep().installedVersion ?? "旧版"}${dep().outdated ? `，有新版 ${dep().bundledVersion}，点「用剑来自动安装」更新` : ""}${dep().upgraded.length ? `，已直接升级：${dep().upgraded.join("、")}` : ""}）` : ""}
                      <br />
                      扩展目录：{dep().extensionDir}
                    </span>
                  )}
                </Show>
              </div>
            </section>
          </Show>
          <Show when={tab() === "meteor"}>
            <section class="settings-group">
              <h3 class="settings-group-title">Meteor · 屏幕上的操作助手</h3>
              <p class="settings-group-desc">
                触发后立即显示实时透明标注层，可跨屏添加多个点或框选区域，并分别填写操作要求；输入后直接点击另一处即可自动新增标注。一次提交后 Nova 会在后台新建临时目录会话，桌面应用使用剑来，Chrome 网页使用 chrome，Nova 原生浏览器使用 webview；不切换当前会话。
              </p>
              <div class="field">
                <span class="field-label">启用 Meteor</span>
                <label class="backend-switch">
                  <input type="checkbox" checked={meteorEnabled()} onChange={(e) => setMeteorEnabled(e.currentTarget.checked)} />
                  <span>启用全局触发</span>
                </label>
                <span class="field-hint">同一台电脑运行 dev 实例时，非 dev 实例的 Meteor 自动停用，避免争抢快捷键；dev 退出后恢复。</span>
              </div>
              <div class="field">
                <span class="field-label">全局快捷键</span>
                <div style={{ display: "flex", gap: "8px", "flex-wrap": "wrap" }}>
                  <ShortcutKeyCapture value={meteorShortcut() || "未设置"} onChange={setMeteorShortcut} />
                  <button type="button" class="btn secondary" onClick={() => setMeteorShortcut("")}>清除</button>
                </div>
                <span class="field-hint">目前支持 Windows。默认不设置；点击上方按钮可录制组合键（需包含 Ctrl、Alt、Shift 或 Win，以系统全局快捷键注册），Esc 取消录制。若组合键已被其他程序占用会提示注册失败，请换一个。</span>
              </div>
              <div class="field">
                <span class="field-label">星移（StartShift）快捷键</span>
                <div style={{ display: "flex", gap: "8px", "flex-wrap": "wrap" }}>
                  <ShortcutKeyCapture value={meteorPasteShortcut() || "已关闭"} onChange={setMeteorPasteShortcut} />
                  <button type="button" class="btn secondary" onClick={() => setMeteorPasteShortcut("Alt+V")}>恢复 Alt+V</button>
                  <button type="button" class="btn secondary" onClick={() => setMeteorPasteShortcut("")}>关闭</button>
                </div>
                <span class="field-hint">按下后弹出要求输入框，由剑来把剪贴板内容按要求粘贴到当前焦点处；不填要求则自动推断。需为带修饰键的组合键，且不能与 Meteor 或会话快捷键相同。</span>
              </div>
              <div class="field">
                <span class="field-label">剑谱录制快捷键</span>
                <div style={{ display: "flex", gap: "8px", "flex-wrap": "wrap" }}>
                  <ShortcutKeyCapture value={jianpuShortcut() || "已关闭"} onChange={setJianpuShortcut} />
                  <button type="button" class="btn secondary" onClick={() => setJianpuShortcut("Alt+R")}>恢复 Alt+R</button>
                  <button type="button" class="btn secondary" onClick={() => setJianpuShortcut("")}>关闭</button>
                </div>
                <span class="field-hint">目前支持 Windows。按一次开始录制你的桌面操作（暖金边框 + 带录制圆点的箭头指针），再按一次停止。注册为全局快捷键后，其他程序自己的同名快捷键（如 Word 的 Alt+R）会被占用。录制的打字内容按原文保存在本机。</span>
              </div>
              <div class="field">
                <span class="field-label">最近剪贴板</span>
                <label class="backend-switch">
                  <input type="checkbox" checked={meteorClipboard()} onChange={(e) => setMeteorClipboard(e.currentTarget.checked)} />
                  <span>提交时附加最近的剪贴板</span>
                </label>
                <span class="field-hint">默认关闭。开启后把触发时剪贴板里的文字、图片或文件路径作为参考一并提交，仅取当前一条，不记录历史；关闭时不读取剪贴板。</span>
              </div>
              <p class="settings-group-desc">
                提交时截取所有屏幕并提供完整截图，标注仅提示大致位置，不会裁掉周边或未标注屏幕。目标明确时直接执行，不因未指定逐字措辞或操作步骤而重复询问；只要求草稿时不会发送。请避免在敏感内容可见（或开启剪贴板附加且敏感内容位于剪贴板）时使用。
              </p>
              <button type="button" class="btn secondary" disabled={tryingMeteor()} onClick={async () => {
                setTryingMeteor(true);
                try { await api.openMeteor(); }
                catch (error) { await message(String(error), { title: "Meteor", kind: "error" }); }
                finally { setTryingMeteor(false); }
              }}>{tryingMeteor() ? "正在打开标注层…" : "试用已保存配置"}</button>
              <span class="field-hint">更改快捷键后，请先保存设置再试用；执行模型使用「场景模型 → 轻量化」。</span>
            </section>
          </Show>
          <Show when={tab() === "scenes"}>
            <section class="settings-group">
              <h3 class="settings-group-title">场景模型</h3>
              <p class="settings-group-desc">
                每个场景按顺序使用第一个可用的模型，失效时自动切换到下一个。自动模式以轻量化模型开局，在同一会话内按需临时切换编码或剑来模型，工作完成后自动切回原模型，不另开场景会话。轻量化场景还用于标题、摘要、上下文压缩、/stage 和 Meteor。每个场景至少配置一个模型。
              </p>
              <For each={SCENES}>
                {(scene) => (
                  <div class="field">
                    <span class="field-label">{scene.label}</span>
                    <span class="field-hint">{scene.hint}</span>
                    <div class="share-list">
                      <For keyed={false} each={sceneModels()[scene.key]}>
                        {(target, index) => (
                          <div class="share-row stage-model-row">
                            <span style={{ width: "28px", "flex-shrink": 0 }}>{index + 1}</span>
                            <ModelPicker
                              agentKind={target().agentKind}
                              agentKinds={sceneRowKinds(target().agentKind)}
                              model={target().model}
                              onPickModel={(agentKind, model) =>
                                editScene(scene.key, (list) => list.map((t, i) => (i === index ? { agentKind, model } : t)))
                              }
                              title={`${scene.label}模型 ${index + 1}`}
                              portal
                            />
                            <button type="button" class="icon-btn" title="上移" aria-label="上移" disabled={index === 0}
                              onClick={() => moveSceneModel(scene.key, index, -1)}>↑</button>
                            <button type="button" class="icon-btn share-row-remove" title="移除该模型" aria-label="移除该模型"
                              onClick={() => editScene(scene.key, (list) => list.filter((_, i) => i !== index))}>
                              <IconX size={14} />
                            </button>
                          </div>
                        )}
                      </For>
                      <Show when={sceneModels()[scene.key].length === 0}>
                        <div class="share-empty">尚未配置，至少需要一个模型。</div>
                      </Show>
                      <Show when={sceneAgentKinds().length > 0}>
                        <div class="share-row share-row-add stage-model-row">
                          <span style={{ width: "28px", "flex-shrink": 0 }}>{sceneModels()[scene.key].length + 1}</span>
                          <ModelPicker
                            agentKind={sceneAgentKinds()[0]}
                            agentKinds={sceneAgentKinds()}
                            model=""
                            allowDefault
                            defaultLabel="选择并添加模型"
                            onPickModel={(agentKind, model) => {
                              if (model) editScene(scene.key, (list) => [...list, { agentKind, model }]);
                            }}
                            title={`添加${scene.label}模型`}
                            portal
                          />
                          <span class="share-row-plus" title="选择模型后自动加入列表">
                            <IconPlus size={13} />
                          </span>
                        </div>
                      </Show>
                    </div>
                  </div>
                )}
              </For>
            </section>
          </Show>
          {/* ===== 通用 ===== */}
          <Show when={tab() === "general"}>
            <section class="settings-group">
              <h3 class="settings-group-title">会话</h3>
              <div class="field">
                <span class="field-label">简易模式</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={simpleMode()}
                    onChange={(e) => {
                      if (e.currentTarget.checked && !modelsLocked() && props.onEnterSimpleMode) props.onEnterSimpleMode();
                      else setSimpleMode(e.currentTarget.checked);
                    }}
                  />
                  <span>开启简易模式（面向普通用户）</span>
                </label>
                <span class="field-hint">
                  开启后将隐藏模型与项目选择器（统一使用服务端模型与临时项目），并按时间展示会话列表。
                </span>
              </div>

              <label class="field">
                <span class="field-label">会话历史展示方式</span>
                <select
                  class="field-input"
                  value={historyDisplayMode()}
                  disabled={simpleMode()}
                  onChange={(e) =>
                    setHistoryDisplayMode(e.currentTarget.value === "time" ? "time" : "project")
                  }
                >
                  <option value="project">按项目</option>
                  <option value="time">按时间</option>
                </select>
                <span class="field-hint">
                  {simpleMode()
                    ? "当前已开启简易模式，会话历史始终按时间展示。"
                    : "按时间会将普通会话按最近更新时间排列，并标出项目和模型。"}
                </span>
              </label>

              <label class="field">
                <span class="field-label">编辑器命令</span>
                <input
                  class="field-input"
                  value={editor()}
                  onInput={(e) => setEditor(e.currentTarget.value)}
                  placeholder="code"
                />
                <span class="field-hint">
                  点击文件路径时用它打开，如 cursor / code / zed / windsurf（需在
                  PATH 中）。正式项目会连同项目目录一起打开，临时会话只打开文件。
                </span>
              </label>

              <div class="field">
                <span class="field-label">自动清理过期会话</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={sessionAutoCleanupEnabled()}
                    onChange={(e) => setSessionAutoCleanupEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  启用后会在启动时及之后每小时检查一次，运行中的会话不会被清理。
                </span>
              </div>

              <label class="field">
                <span class="field-label">会话保留时间（小时）</span>
                <input
                  class="field-input"
                  type="number"
                  min="1"
                  step="1"
                  value={sessionAutoCleanupHours()}
                  onInput={(e) => setSessionAutoCleanupHours(Number(e.currentTarget.value))}
                />
                <span class="field-hint">
                  仅清理普通会话；超时后先移入回收站，保留同样时长才彻底删除。周六、周日不计入保留时长，但仍会执行清理检查。
                </span>
              </label>

              <div class="session-shortcut-config">
                <div class="session-shortcut-head">
                  <div class="session-shortcut-copy">
                    <div class="field-label">会话与标签页快捷键</div>
                    <div class="field-hint">
                      内置 Chrome 风格默认标签快捷键，也可以在下方添加条目覆盖任意默认组合键。「快速新会话」「打开未读消息」会注册为全局快捷键，程序最小化或失焦时也能触发。
                    </div>
                  </div>
                  <button
                    type="button"
                    class="btn secondary session-shortcut-add"
                    onClick={addSessionShortcut}
                  >
                    添加
                  </button>
                </div>
                <div class="session-shortcut-defaults" aria-label="默认标签页快捷键">
                  <For each={DEFAULT_BROWSER_SHORTCUT_HINTS}>
                    {(hint) => (
                      <div class="session-shortcut-default-chip">
                        <kbd>{hint.keys}</kbd>
                        <span>{hint.label}</span>
                      </div>
                    )}
                  </For>
                </div>
                <Show
                  when={sessionShortcuts().length > 0}
                  fallback={<div class="session-shortcut-empty">暂无快捷键，点击右上角添加。</div>}
                >
                  <div class="session-shortcut-list">
                    <div class="session-shortcut-cols" aria-hidden="true">
                      <span>按键</span>
                      <span>动作</span>
                      <span>目标</span>
                      <span />
                    </div>
                    <For keyed={false} each={sessionShortcuts()}>
                      {(item, index) => {
                        const modelTarget = () =>
                          item().action === "selectModel" ? parseModelTarget(item().target) : null;
                        const roamTarget = () =>
                          item().action === "selectProject" ? resolveShortcutRoam(item().target) : null;
                        return (
                          <Show when={!modelsLocked() || item().action !== "selectModel"}><div class="session-shortcut-row">
                            <ShortcutKeyCapture
                              value={item().keys}
                              onChange={(keys) => updateSessionShortcut(index, { keys })}
                            />
                            <select
                              class="field-input session-shortcut-action"
                              value={item().action}
                              onChange={(event) => {
                                const nextAction = normalizeShortcutAction(event.currentTarget.value);
                                updateSessionShortcut(index, {
                                  action: nextAction,
                                  target: "",
                                });
                              }}
                              aria-label="快捷键动作"
                            >
                              <Show when={!modelsLocked()}><option value="selectModel">选择模型</option></Show>
                              <option value="selectProject">选择项目</option>
                              <option value="newSession">快速新会话</option>
                              <option value="openUnread">未读 / 进行中会话</option>
                              <option value="closeTab">关闭当前标签</option>
                              <option value="reopenClosedTab">恢复最近关闭的标签</option>
                              <option value="nextTab">切换下一个标签</option>
                              <option value="prevTab">切换上一个标签</option>
                              <option value="openAllSessions">打开全部会话</option>
                              <option value="openProjects">打开项目管理</option>
                              <option value="insertText">快捷输入</option>
                            </select>
                            <div class="session-shortcut-target">
                              <Show
                                when={TARGETLESS_SHORTCUT_ACTIONS.has(item().action)}
                                fallback={
                                  <Show
                                    when={item().action === "insertText"}
                                    fallback={
                                      <Show
                                        when={item().action === "selectProject"}
                                        fallback={
                                          <ModelPicker
                                            agentKind={modelTarget()?.agentKind ?? (enabledAgentKinds()[0] ?? "lyra")}
                                            agentKinds={enabledAgentKinds()}
                                            model={modelTarget()?.model ?? ""}
                                            onPickModel={(agentKind, model) =>
                                              updateSessionShortcut(index, {
                                                target: encodeModelTarget(agentKind, model),
                                              })
                                            }
                                            title="快捷键目标模型"
                                            portal
                                          />
                                        }
                                      >
                                        <ProjectPicker
                                          value={roamTarget() ? "" : item().target}
                                          roam={roamTarget()}
                                          onChange={(path) => updateSessionShortcut(index, { target: path })}
                                          onPickRoaming={(peer, folder) =>
                                            updateSessionShortcut(index, {
                                              target: encodeRoamTarget(peer.token, folder),
                                            })
                                          }
                                          portal
                                        />
                                      </Show>
                                    }
                                  >
                                    <input
                                      class="field-input"
                                      type="text"
                                      value={item().target}
                                      placeholder="要插入的文本"
                                      onInput={(event) =>
                                        updateSessionShortcut(index, { target: event.currentTarget.value })
                                      }
                                      aria-label="快捷输入内容"
                                    />
                                  </Show>
                                }
                              >
                                <div class="session-shortcut-target-none">
                                  {item().action === "openUnread"
                                    ? "优先未读；无未读时循环切换进行中的会话"
                                    : item().action === "newSession"
                                      ? "任意页 · 继承当前目录与模型（覆盖默认 Ctrl/Cmd+T）"
                                      : item().action === "closeTab"
                                        ? "仅关闭当前标签视图，后台任务继续运行（默认 Ctrl/Cmd+W）"
                                        : item().action === "reopenClosedTab"
                                          ? "恢复最近关闭的会话标签（默认 Ctrl/Cmd+Shift+T）"
                                          : item().action === "nextTab"
                                            ? "切换到右侧下一个已打开标签（默认 Ctrl/Cmd+Tab）"
                                            : item().action === "prevTab"
                                              ? "切换到左侧上一个已打开标签（默认 Ctrl/Cmd+Shift+Tab）"
                                              : item().action === "openAllSessions"
                                                ? "打开全部会话管理器与全文搜索（默认 Ctrl/Cmd+K / 全局 Alt+Alt）"
                                                : "打开左侧项目管理面板（默认 Ctrl/Cmd+Shift+P）"}
                                </div>
                              </Show>
                            </div>
                            <button
                              type="button"
                              class="icon-btn session-shortcut-remove"
                              onClick={() => removeSessionShortcut(index)}
                              aria-label="删除会话快捷键"
                              title="删除"
                            >
                              <IconX size={14} />
                            </button>
                          </div></Show>
                        );
                      }}
                    </For>
                  </div>
                </Show>
              </div>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">终端会话</h3>
              <div class="terminal-menu-config">
                <div class="session-shortcut-head">
                  <div class="session-shortcut-copy">
                    <div class="field-label">自定义终端菜单</div>
                    <div class="field-hint">
                      在侧边栏右键菜单的「新终端」下方追加快捷入口。可选「反重力 CLI」、「Devin CLI」、「Codex CLI」（自带系统代理、Bypass 模式与世界线/标题/恢复联动）或自定义命令。
                    </div>
                  </div>
                  <div class="terminal-menu-head-actions">
                    <button
                      type="button"
                      class="btn secondary session-shortcut-add"
                      onClick={addAntigravityMenuItem}
                    >
                      + 反重力 CLI
                    </button>
                    <button
                      type="button"
                      class="btn secondary session-shortcut-add"
                      onClick={addDevinMenuItem}
                    >
                      + Devin CLI
                    </button>
                    <button
                      type="button"
                      class="btn secondary session-shortcut-add"
                      onClick={addCodexMenuItem}
                    >
                      + Codex CLI
                    </button>
                    <button
                      type="button"
                      class="btn secondary session-shortcut-add"
                      onClick={addTerminalMenuItem}
                    >
                      添加菜单
                    </button>
                  </div>
                </div>
                <Show
                  when={terminalMenuItems().length > 0}
                  fallback={
                    <div class="session-shortcut-empty">
                      暂无自定义终端菜单，点击右上角添加「反重力 CLI」、「Devin CLI」、「Codex CLI」或自定义终端命令（如 Claude Code、开发服务等）。
                    </div>
                  }
                >
                  <div class="terminal-menu-list">
                    <For keyed={false} each={terminalMenuItems()}>
                      {(item, index) => (
                        <div class="terminal-menu-card">
                          <div class="terminal-menu-card-head">
                            <input
                              class="field-input"
                              type="text"
                              value={item().name}
                              placeholder={
                                item().mode === "antigravity"
                                  ? "菜单名称，如 Antigravity"
                                  : item().mode === "devin"
                                    ? "菜单名称，如 Devin"
                                    : item().mode === "codex"
                                      ? "菜单名称，如 Codex"
                                      : "菜单名称，如 Claude Code"
                              }
                              aria-label="自定义终端菜单名称"
                              onInput={(e) =>
                                updateTerminalMenuItem(index, { name: e.currentTarget.value })
                              }
                            />
                            <div class="terminal-menu-card-actions">
                              <button
                                type="button"
                                class="icon-btn"
                                title="上移"
                                aria-label="上移菜单"
                                disabled={index === 0}
                                onClick={() => moveTerminalMenuItem(index, -1)}
                              >
                                ↑
                              </button>
                              <button
                                type="button"
                                class="icon-btn"
                                title="下移"
                                aria-label="下移菜单"
                                disabled={index === terminalMenuItems().length - 1}
                                onClick={() => moveTerminalMenuItem(index, 1)}
                              >
                                ↓
                              </button>
                              <button
                                type="button"
                                class="icon-btn session-shortcut-remove"
                                title="删除菜单"
                                aria-label="删除自定义终端菜单"
                                onClick={() => removeTerminalMenuItem(index)}
                              >
                                <IconX size={14} />
                              </button>
                            </div>
                          </div>
                          <div class="terminal-menu-mode-row" role="group" aria-label="终端菜单启动方式">
                            <button
                              type="button"
                              class={["terminal-menu-mode-btn", { active: item().mode === "command" }]}
                              aria-pressed={item().mode === "command" ? "true" : "false"}
                              onClick={() => updateTerminalMenuItem(index, { mode: "command" })}
                            >
                              <IconTerminal size={12} />
                              <span>自定义命令</span>
                            </button>
                            <button
                              type="button"
                              class={["terminal-menu-mode-btn antigravity-cli", { active: item().mode === "antigravity" }]}
                              aria-pressed={item().mode === "antigravity" ? "true" : "false"}
                              onClick={() =>
                                updateTerminalMenuItem(index, {
                                  mode: "antigravity",
                                  name:
                                    !item().name.trim() ||
                                    item().name.trim() === "Devin" ||
                                    item().name.trim() === "Codex"
                                      ? "Antigravity"
                                      : item().name,
                                })
                              }
                            >
                              <IconAntigravityCli size={12} class="cli-icon antigravity-cli" />
                              <span>反重力 CLI</span>
                            </button>
                            <button
                              type="button"
                              class={["terminal-menu-mode-btn devin-cli", { active: item().mode === "devin" }]}
                              aria-pressed={item().mode === "devin" ? "true" : "false"}
                              onClick={() =>
                                updateTerminalMenuItem(index, {
                                  mode: "devin",
                                  name:
                                    !item().name.trim() ||
                                    item().name.trim() === "Antigravity" ||
                                    item().name.trim() === "Codex"
                                      ? "Devin"
                                      : item().name,
                                })
                              }
                            >
                              <IconDevinCli size={12} class="cli-icon devin-cli" />
                              <span>Devin CLI</span>
                            </button>
                            <button
                              type="button"
                              class={["terminal-menu-mode-btn codex-cli", { active: item().mode === "codex" }]}
                              aria-pressed={item().mode === "codex" ? "true" : "false"}
                              onClick={() =>
                                updateTerminalMenuItem(index, {
                                  mode: "codex",
                                  name:
                                    !item().name.trim() ||
                                    item().name.trim() === "Antigravity" ||
                                    item().name.trim() === "Devin"
                                      ? "Codex"
                                      : item().name,
                                })
                              }
                            >
                              <IconCodexCli size={12} class="cli-icon codex-cli" />
                              <span>Codex CLI</span>
                            </button>
                          </div>
                          <Show
                            when={item().mode === "antigravity"}
                            fallback={
                              <Show
                                when={item().mode === "devin"}
                                fallback={
                                  <Show
                                    when={item().mode === "codex"}
                                    fallback={
                                      <>
                                        <textarea
                                          class="field-input"
                                          rows={2}
                                          value={item().command}
                                          placeholder="进入后执行的命令，如 claude、codex 或 npm run dev（留空仅打开 shell）"
                                          aria-label="自定义终端执行命令"
                                          onInput={(e) =>
                                            updateTerminalMenuItem(index, { command: e.currentTarget.value })
                                          }
                                        />
                                        <details class="terminal-menu-advanced">
                                          <summary>自定义 Shell 与启动参数（可选，留空沿用默认 Shell）</summary>
                                          <div class="terminal-menu-advanced-body">
                                            <input
                                              class="field-input"
                                              type="text"
                                              value={item().shell}
                                              placeholder="Shell 程序或路径（留空沿用默认 Shell）"
                                              aria-label="自定义终端 Shell"
                                              onInput={(e) =>
                                                updateTerminalMenuItem(index, { shell: e.currentTarget.value })
                                              }
                                            />
                                            <textarea
                                              class="field-input"
                                              rows={2}
                                              value={item().argsText}
                                              placeholder="启动参数（每行一个，留空按上方规则处理）"
                                              aria-label="自定义终端启动参数"
                                              onInput={(e) =>
                                                updateTerminalMenuItem(index, { argsText: e.currentTarget.value })
                                              }
                                            />
                                          </div>
                                        </details>
                                      </>
                                    }
                                  >
                                    <div class="terminal-menu-agy-box">
                                      <label class="terminal-menu-agy-toggle">
                                        <input
                                          type="checkbox"
                                          checked={item().bypassPermissions}
                                          onChange={(e) =>
                                            updateTerminalMenuItem(index, {
                                              bypassPermissions: e.currentTarget.checked,
                                            })
                                          }
                                        />
                                        <span>Bypass 权限模式（--dangerously-bypass-approvals-and-sandbox）</span>
                                      </label>
                                      <label class="terminal-menu-agy-model">
                                        <span class="terminal-menu-agy-model-label">登录账号</span>
                                        <select
                                          class="field-input"
                                          aria-label="Codex CLI 登录账号"
                                          onChange={(e) =>
                                            updateTerminalMenuItem(index, { codexAccountId: e.currentTarget.value })
                                          }
                                        >
                                          <option value="" selected={!item().codexAccountId}>使用当前登录的账号</option>
                                          <Show when={item().codexAccountId && !codexAccounts().some((acc) => acc.id === item().codexAccountId)}>
                                            <option value={item().codexAccountId} selected>所选账号不可用</option>
                                          </Show>
                                          <For each={codexAccounts()}>
                                            {(acc) => (
                                              <option value={acc.id} selected={acc.id === item().codexAccountId}>
                                                {[
                                                  acc.label,
                                                  acc.email !== acc.label ? acc.email : "",
                                                  acc.planType ?? "",
                                                ]
                                                  .filter(Boolean)
                                                  .join(" · ") || "Codex 账号"}
                                              </option>
                                            )}
                                          </For>
                                        </select>
                                        <span class="field-hint">新终端固定使用选定或创建时登录的独立 CODEX_HOME，重开或切号互不串号。</span>
                                      </label>
                                      <div class="terminal-menu-agy-model">
                                        <span class="terminal-menu-agy-model-label">
                                          启动模型（--model）
                                          <Show when={codexModelList().length > 0}>
                                            <span class="backend-model-count">（{codexModelList().length} 个可用模型）</span>
                                          </Show>
                                        </span>
                                        <div class="terminal-menu-agy-model-row">
                                          <select
                                            class="field-input"
                                            aria-label="Codex CLI 启动模型"
                                            onChange={(e) =>
                                              updateTerminalMenuItem(index, {
                                                model: e.currentTarget.value,
                                              })
                                            }
                                          >
                                            <option value="" selected={!item().model}>跟随 codex 默认模型</option>
                                            <Show when={item().model && !codexModelList().some((m) => m.value === item().model)}>
                                              <option value={item().model} selected>{item().model}</option>
                                            </Show>
                                            <For each={codexGroupedModels()}>
                                              {(group) => (
                                                <optgroup label={group.group}>
                                                  <For each={group.items}>
                                                    {(opt) => (
                                                      <option value={opt.value} selected={opt.value === item().model}>
                                                        {opt.label}
                                                      </option>
                                                    )}
                                                  </For>
                                                </optgroup>
                                              )}
                                            </For>
                                          </select>
                                          <button
                                            type="button"
                                            class="btn secondary small"
                                            disabled={codexRefreshing() || codexCliPathNeedsSave()}
                                            onClick={() => void loadCodexModels(true)}
                                          >
                                            {codexRefreshing() ? "探测中…" : "刷新模型"}
                                          </button>
                                        </div>
                                        <Show when={codexRefreshError()}>
                                          <span role="status" class="field-hint">
                                            拉取失败：{codexRefreshError()}
                                          </span>
                                        </Show>
                                      </div>
                                      <div class="field-hint">
                                        直接启动 Codex CLI（路径与账号管理见「模型后端」），自动适配系统代理、对话世界线、交互提问卡片与重进自动恢复。
                                      </div>
                                    </div>
                                  </Show>
                                }
                              >
                                <div class="terminal-menu-agy-box">
                                  <label class="terminal-menu-agy-toggle">
                                    <input
                                      type="checkbox"
                                      checked={item().bypassPermissions}
                                      onChange={(e) =>
                                        updateTerminalMenuItem(index, {
                                          bypassPermissions: e.currentTarget.checked,
                                        })
                                      }
                                    />
                                    <span>Bypass 权限模式（--permission-mode dangerous）</span>
                                  </label>
                                  <div class="terminal-menu-agy-model">
                                    <span class="terminal-menu-agy-model-label">
                                      启动模型（--model）
                                      <Show when={devinModelList().length > 0}>
                                        <span class="backend-model-count">（{devinModelList().length} 个可用模型）</span>
                                      </Show>
                                    </span>
                                    <div class="terminal-menu-agy-model-row">
                                      <select
                                        class="field-input"
                                        aria-label="Devin CLI 启动模型"
                                        value={item().model}
                                        onChange={(e) =>
                                          updateTerminalMenuItem(index, {
                                            model: e.currentTarget.value,
                                          })
                                        }
                                      >
                                        <option value="">跟随 devin 默认模型</option>
                                        <Show when={item().model && !devinModelList().some((m) => m.value === item().model)}>
                                          <option value={item().model}>{item().model}</option>
                                        </Show>
                                        <For each={devinGroupedModels()}>
                                          {(group) => (
                                            <optgroup label={group.group}>
                                              <For each={group.items}>
                                                {(opt) => <option value={opt.value}>{opt.label}</option>}
                                              </For>
                                            </optgroup>
                                          )}
                                        </For>
                                      </select>
                                      <button
                                        type="button"
                                        class="btn secondary small"
                                        disabled={devinRefreshing() || devinPathNeedsSave()}
                                        onClick={() => void loadDevinModels(true)}
                                      >
                                        {devinRefreshing() ? "探测中…" : "刷新模型"}
                                      </button>
                                    </div>
                                    <Show when={devinRefreshError()}>
                                      <span role="status" class="field-hint">
                                        拉取失败：{devinRefreshError()}
                                      </span>
                                    </Show>
                                  </div>
                                  <div class="field-hint">
                                    直接启动 Devin CLI（路径配置见「模型后端」），自动适配系统代理，并接入对话世界线、标题同步与重进自动恢复。
                                  </div>
                                </div>
                              </Show>
                            }
                          >
                            <div class="terminal-menu-agy-box">
                              <label class="terminal-menu-agy-toggle">
                                <input
                                  type="checkbox"
                                  checked={item().bypassPermissions}
                                  onChange={(e) =>
                                    updateTerminalMenuItem(index, {
                                      bypassPermissions: e.currentTarget.checked,
                                    })
                                  }
                                />
                                <span>Bypass 权限模式（--dangerously-skip-permissions）</span>
                              </label>
                              <label class="terminal-menu-agy-model">
                                <span class="terminal-menu-agy-model-label">登录账号</span>
                                <select
                                  class="field-input"
                                  aria-label="反重力 CLI 登录账号"
                                  onChange={(e) =>
                                    updateTerminalMenuItem(index, { agyAccountId: e.currentTarget.value })
                                  }
                                >
                                  <option value="" selected={!item().agyAccountId}>使用当前登录的账号</option>
                                  <Show when={item().agyAccountId && !antigravityAccounts().some((acc) => acc.id === item().agyAccountId)}>
                                    <option value={item().agyAccountId} selected>所选账号不可用</option>
                                  </Show>
                                  <For each={antigravityAccounts()}>
                                    {(acc) => (
                                      <option value={acc.id} selected={acc.id === item().agyAccountId}>
                                        {[acc.label, acc.email !== acc.label ? acc.email : ""].filter(Boolean).join(" · ") || "Antigravity 账号"}
                                      </option>
                                    )}
                                  </For>
                                </select>
                                <span class="field-hint">新终端固定使用选定或创建时登录的账号，重开不会跟随切号。凭据按账号保存在本机（需 agy 1.5.18 或更高版本）。</span>
                              </label>
                              <div class="terminal-menu-agy-model">
                                <span class="terminal-menu-agy-model-label">
                                  启动模型（--model）
                                  <Show when={antigravityModels().length > 0}>
                                    <span class="backend-model-count">（{antigravityModels().length} 个可用模型）</span>
                                  </Show>
                                </span>
                                <div class="terminal-menu-agy-model-row">
                                  <select
                                    class="field-input"
                                    aria-label="反重力 CLI 启动模型"
                                    onChange={(e) =>
                                      updateTerminalMenuItem(index, {
                                        model: e.currentTarget.value,
                                      })
                                    }
                                  >
                                    {/* 异步刷新会替换选项，选中状态要随选项一起恢复。 */}
                                    <option value="" selected={!item().model}>跟随 agy 默认模型</option>
                                    <Show when={item().model && !antigravityModels().some((m) => m.value === item().model)}>
                                      <option value={item().model} selected>{item().model}</option>
                                    </Show>
                                    <For each={antigravityGroupedModels()}>
                                      {(group) => (
                                        <optgroup label={group.group}>
                                          <For each={group.items}>
                                            {(opt) => <option value={opt.value} selected={opt.value === item().model}>{opt.label}</option>}
                                          </For>
                                        </optgroup>
                                      )}
                                    </For>
                                  </select>
                                  <button
                                    type="button"
                                    class="btn secondary small"
                                    disabled={antigravityRefreshing() || antigravityPathNeedsSave()}
                                    onClick={() => void refreshAntigravityModels()}
                                  >
                                    {antigravityRefreshing() ? "探测中…" : "刷新模型"}
                                  </button>
                                </div>
                                <Show when={antigravityRefreshError()}>
                                  <span role="status" class="field-hint">
                                    拉取失败：{antigravityRefreshError()}
                                  </span>
                                </Show>
                              </div>
                              <div class="field-hint">
                                直接启动 Antigravity CLI（路径与账号切换见「Lyra → 模型后端」），自动适配系统代理，并接入首句标题同步与重进自动恢复。
                              </div>
                            </div>
                          </Show>
                          <Show when={item().mode !== "devin" && item().mode !== "codex"}>
                            <div class="terminal-menu-agy-box">
                              <label class="terminal-menu-agy-toggle">
                                <input
                                  type="checkbox"
                                  checked={item().unlockRegion}
                                  onChange={(e) =>
                                    updateTerminalMenuItem(index, {
                                      unlockRegion: e.currentTarget.checked,
                                    })
                                  }
                                />
                                <span>解除地区限制（仅此菜单项）</span>
                              </label>
                              <Show when={item().unlockRegion}>
                                <span class="field-hint">
                                  该菜单项启动的 agy 改用 `~/.nova/agy-unlocked/` 下的补丁副本：直启模式直接执行副本；自定义命令里的 `agy`（含绝对路径）也改用副本。保存后需重新从该菜单项启动终端生效。仅绕客户端本地校验，服务端按账号状态与 IP 的拦截仍需可用账号与合格代理。
                                </span>
                              </Show>
                            </div>
                          </Show>
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
              </div>
              <label class="field">
                <span class="field-label">默认 Shell</span>
                <input class="field-input" value={terminalShell()} onInput={e => setTerminalShell(e.currentTarget.value)} placeholder="系统默认（pwsh.exe / cmd.exe / /bin/bash 等）" />
                <span class="field-hint">填写 shell 程序或绝对路径，不含参数或外层引号；留空使用系统默认。修改配置仅影响新打开的终端标签。</span>
              </label>
              <label class="field">
                <span class="field-label">Shell 启动参数（每行一个）</span>
                <textarea class="field-input" rows={3} value={terminalArgs()} onInput={e => setTerminalArgs(e.currentTarget.value)} placeholder="例如 -NoLogo 或 -l" />
                <span class="field-hint">每行原样作为一个参数，带空格的路径无需引号。配置的是 PowerShell、CMD、Bash、Zsh 等 shell，不是外部终端窗口程序。</span>
              </label>
              <label class="field">
                <span class="field-label">进入终端默认执行命令</span>
                <textarea
                  class="field-input"
                  rows={3}
                  value={terminalInitCommand()}
                  onInput={e => setTerminalInitCommand(e.currentTarget.value)}
                  placeholder="例如 claude、codex、agy 或 npm run dev（留空则仅打开 shell）"
                />
                <span class="field-hint">每次新建终端标签页并在 shell 就绪后自动输入并回车执行；支持多行，留空则不自动执行命令。</span>
              </label>
              <label class="field">
                <span class="field-label">终端字号</span>
                <input
                  class="field-input"
                  type="number"
                  min="10"
                  max="24"
                  step="1"
                  value={terminalFontSize()}
                  onInput={e => setTerminalFontSize(Number(e.currentTarget.value))}
                />
                <span class="field-hint">调整内嵌终端显示字号（10–24 px，默认 13）。</span>
              </label>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">环境变量</h3>
              <div class="field">
                <span class="field-label">刷新 Windows 环境变量</span>
                <button
                  type="button"
                  class="btn secondary"
                  style={{ "align-self": "flex-start" }}
                  disabled={environmentRefreshing()}
                  onClick={() => void refreshEnvironmentVariables()}
                >
                  {environmentRefreshing() ? "刷新中…" : "刷新环境变量"}
                </button>
                <Show when={environmentRefreshMsg()}>
                  <span class={`relay-verify ${environmentRefreshFailed() ? "bad" : "ok"}`}>
                    {environmentRefreshMsg()}
                  </span>
                </Show>
                <span class="field-hint">
                  从 Windows 注册表重新读取系统和当前用户环境变量，并覆盖 Nova
                  启动时继承的同名变量。之后新启动的 agent 进程会使用新值。
                </span>
              </div>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">更新</h3>
              <div class="field">
                <span class="field-label">自动升级</span>
                <span class="field-hint">
                  新版本会在后台自动下载好，并在空闲时间（没有任何会话或任务在运行）弹窗提示你选择是否现在更新，不会强制静默重启。
                </span>
              </div>
            </section>
          </Show>

          {/* ===== 密码本 ===== */}
          <Show when={tab() === "vault"}>
            <VaultPop />
          </Show>

          {/* ===== 高级 ===== */}
          <Show when={tab() === "advanced"}>
            <section class="settings-group">
              <h3 class="settings-group-title">Lyra 调度</h3>
              <label class="field">
                <span class="field-label">调度器</span>
                <select
                  class="field-input"
                  value={lyraScheduler()}
                  onChange={(e) => {
                    const next = e.currentTarget.value;
                    setLyraScheduler(next === "ctf" ? "ctf" : next === "flow" ? "flow" : "default");
                  }}
                >
                  <option value="default">默认调度器（原生工具并发 + 依赖图）</option>
                  <option value="flow">Flow 调度器（QuickJS 连续流）</option>
                  <option value="ctf">编译态事务流（CTF 微内核）</option>
                </select>
                <span class="field-hint">
                  {lyraScheduler() === "ctf"
                    ? "启用编译态事务流（CTF）：开放单轮跨工具事务微内核 ctf_flow（瞬态内存、副作用账本与多文件原子编辑回滚）、报错源码自反射切片、_final_if 条件终态提交、冲突感知投机池 2.0、MCP 单轮自描述及 Worktree 物理隔离自愈分身。保存后从下一条请求生效。"
                    : lyraScheduler() === "flow"
                      ? "开启后，Lyra 和分身通过 Flow 调用工具，连续执行已确定的步骤，集中处理需要判断的问题。出错时不会切回旧版。保存后从下一条请求生效。"
                      : "使用默认原生工具列表、同轮独立工具并发与 _after/_when/_bind 依赖调度。保存后从下一条请求生效。"}
                </span>
              </label>
            </section>
            <section class="settings-group">
              <h3 class="settings-group-title">知识图谱</h3>
              <label class="backend-switch">
                <input type="checkbox" checked={knowledgeGraphEnabled()} onChange={(e) => setKnowledgeGraphEnabled(e.currentTarget.checked)} />
                <span>显示知识图谱</span>
              </label>
              <p class="field-hint">默认关闭。开启后在标题栏显示入口，以向四周展开的操作树查看已记录的路径、下一步分支和可完成的目标。</p>
            </section>
            <section class="settings-group">
              <h3 class="settings-group-title">上下文机制</h3>
              <label class="field">
                <span class="field-label">代码上下文检索</span>
                <select
                  class="field-input"
                  value={contextRetrievalMode()}
                  onChange={(e) =>
                    setContextRetrievalMode(e.currentTarget.value === "none" ? "none" : "fast")
                  }
                >
                  <option value="none">无</option>
                  <option value="fast">polaris</option>
                </select>
                <span class="field-hint">
                  默认关闭。开启后可在本地直接查找明确的单个符号定义。一般任务由轻量模型筛选本地候选，必要时并行补查一次，再合并返回源码。支持 root 指定其它项目，不改变会话目录。
                </span>
              </label>
              <label class="field">
                <span class="field-label">Lyra 上下文压缩</span>
                <select
                  class="field-input"
                  value={contextCompaction()}
                  onChange={(e) =>
                    setContextCompaction(e.currentTarget.value === "legacy" ? "legacy" : "acp")
                  }
                >
                  <option value="acp">ACP 主动压缩（默认）</option>
                  <option value="legacy">旧版自动摘要折叠</option>
                </select>
                <span class="field-hint">
                  ACP：模型自己决定何时、压缩哪一段并撰写摘要，可还原，临近上限时自动截断兜底。旧版：达到阈值后由系统自动折叠。只对新开始的会话生效。
                </span>
              </label>
              <div class="field">
                <span class="field-label">项目记忆</span>
                <label class="backend-switch">
                  <input type="checkbox" checked={false} disabled />
                  <span>已关闭</span>
                </label>
                <span class="field-hint">
                  当前版本不允许开启项目记忆。已有会话也不再加载或整理记忆，已保存的记忆不会删除。
                </span>
              </div>

            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">Agent 行为</h3>
              <div class="field">
                <span class="field-label">自动更换项目</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={autoChangeProjectEnabled()}
                    onChange={(e) => setAutoChangeProjectEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  默认开启，支持 Lyra。切换后会更新会话目录及所属项目。关闭后不提供目录切换工具。
                </span>
              </div>
              <div class="field">
                <span class="field-label">ponytail 极简模式</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={ponytailEnabled()}
                    onChange={(e) => setPonytailEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  默认开启。让 Lyra 以“懒惰资深工程师”方式工作，完成最小但完整的变更。保存后对新会话生效。
                </span>
              </div>
              <label class="field">
                <span class="field-label">ponytail 强度</span>
                <select
                  class="field-input"
                  value={ponytailLevel()}
                  disabled={!ponytailEnabled()}
                  onChange={(e) =>
                    setPonytailLevel(
                      e.currentTarget.value === "lite" ? "lite" : e.currentTarget.value === "ultra" ? "ultra" : "full",
                    )
                  }
                >
                  <option value="lite">lite：先给出更小方案</option>
                  <option value="full">full：最小完整实现（默认）</option>
                  <option value="ultra">ultra：同时质疑不必要需求</option>
                </select>
              </label>
              <div class="field">
                <span class="field-label">循环内推理预算</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={effortGovernorEnabled()}
                    onChange={(e) => setEffortGovernorEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  默认关闭。开启后，连续几轮只调工具、不解释却思考很久时自动降一档思考强度；出错、截断、收尾或收到新指令立刻回到原档。上下文压缩不影响它。保存后对新会话生效。
                </span>
              </div>
              <div class="field">
                <span class="field-label">PowerShell UTF-8 输出</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={powershellUtf8Enabled()}
                    onChange={(e) => setPowershellUtf8Enabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  默认开启。Windows 下 Lyra 的 bash 工具按 UTF-8 捕获 PowerShell 输出，修复中文等字符出现「?」或乱码的问题。保存后对新会话生效。
                </span>
              </div>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">世界线</h3>
              <div class="field">
                <span class="field-label">启用 Checkpoint</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={checkpointEnabled()}
                    onChange={(e) => setCheckpointEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  开启后，从其他时间线继续对话时会把工作目录文件还原到对应时间点。默认关闭；关闭时只切换会话历史，不修改当前文件。
                </span>
              </div>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">Windows 启动</h3>
              <div class="field">
                <span class="field-label">Windows shell 启动 shim</span>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={windowsShellShimEnabled()}
                    onChange={(e) => setWindowsShellShimEnabled(e.currentTarget.checked)}
                  />
                  <span>启用</span>
                </label>
                <span class="field-hint">
                  为 agent 子进程的 cmd、PowerShell 和 pwsh 使用无窗口 shim，减少控制台闪现。默认关闭；保存后重启 Nova 生效。
                </span>
              </div>
            </section>
          </Show>

          {/* ===== Lyra（常驻挂载，切换 tab 不丢草稿） ===== */}
          <Show when={!modelsLocked()}><div class="settings-tab-pane lyra-settings" hidden={tab() !== "lyra" && tab() !== "mcp" && tab() !== "subagents"}>
            <div class="lyra-overview" hidden={tab() !== "lyra"}>
              <div class="lyra-section-head">
                <div class="lyra-heading">
                  <h3>Lyra</h3>
                  <p class="field-hint">连接模型服务，使用本机 Skills 开始工作。</p>
                </div>
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    checked={lyraEnabled()}
                    disabled={lyraEnabled()}
                    onChange={(e) => setLyraEnabled(e.currentTarget.checked)}
                  />
                  <span>启用 Lyra</span>
                </label>
              </div>
            </div>

            <details class="lyra-advanced" hidden={tab() !== "lyra"}>
              <summary>本地 provider 连接设置</summary>
              <div class="lyra-detail-body">
                <p class="field-hint">以下设置仅用于 Lyra 的本地 provider，不会启用独立后端。需先在对应产品中登录，再在下方添加 provider。</p>
                <label class="field">
                  <span class="field-label">WorkBuddy 路径</span>
                  <input class="field-input" value={workbuddyPath()} onInput={(e) => setWorkbuddyPath(e.currentTarget.value)} placeholder="留空自动查找 WorkBuddy" />
                  <span class="field-hint">支持安装目录、WorkBuddy.exe 或内置 CLI 路径；用于定位本地 provider 登录和连接信息。</span>
                </label>
              </div>
            </details>
            <Show when={tab() === "subagents"}>
              <div class="field">
                <span class="field-label">并行分身</span>
                <span class="field-hint">
                  非只读会话都带 spawn_agent / interrupt_agent / wait_agent 及其只读 Stage；工具不随档位或关键字出现或消失（否则切档会打断前缀缓存）。
                  Legend（DeepSeek Flash）默认可用分身；其它模型只有 id 命中下面关键字才开放，未命中时调用会直接失败。同档的 Epic 不因此开放。
                  开放后均使用同一派发策略：只有独立工作并行收益明显时才派，只用最少够用的分身；Legend 不再强制拆分或连续开新一波。
                  同时最多 6 个，分身不能再生分身。
                </span>
              </div>
              <label class="field">
                <span class="field-label">模型关键字</span>
                <textarea
                  class="field-input"
                  rows={5}
                  value={subagentKeywords()}
                  onInput={(event) => setSubagentKeywords(event.currentTarget.value)}
                  placeholder={"gpt-5* *codex"}
                />
                <span class="field-hint">
                  每行一条规则，不同行之间任一命中即可；同一行写多个词（空格分隔）时，模型 id 必须同时命中这些词。
                  `*` 是通配（任意字符），例如 gpt-5* *codex 只命中同时带 gpt-5 开头和 codex 的模型，deepseek-*-pro 只命中该段位。
                  留空 = 只有 Legend 档位能派（默认）。分身工具对所有会话常驻（这样切档才不会打断前缀缓存），这里决定的是本模型是否真的开放；未开放时调用会直接失败。保存后对新消息生效。
                </span>
              </label>
            </Show>
            <LyraConfigPanel
              section={tab() === "mcp" ? "mcp" : tab() === "subagents" ? "subagents" : "providers"}
              onSaver={(fn) => (saveLyraConfig = fn)}
            />
          </div></Show>

          {/* ===== 模型后端 ===== */}
          <Show when={tab() === "backends"}>
            <section class="settings-group">
              <h3 class="settings-group-title">
                <IconAntigravityCli size={15} class="cli-icon antigravity-cli" />
                <span>Antigravity CLI</span>
                <Show
                  when={state.backendAvailability.antigravity !== undefined}
                  fallback={<span class="backend-status-badge pending">检测中</span>}
                >
                  <span
                    class={`backend-status-badge ${state.backendAvailability.antigravity ? "ok" : "missing"}`}
                    title={
                      state.backendAvailability.antigravity
                        ? "已在本机检测到可用的 Antigravity CLI"
                        : "未在 PATH 或配置路径中检测到 agy"
                    }
                  >
                    {state.backendAvailability.antigravity ? "CLI 已安装" : "未检测到 agy"}
                  </span>
                </Show>
              </h3>
              <label class="field">
                <span class="field-label">Antigravity CLI 路径</span>
                <input
                  class="field-input"
                  value={antigravityPath()}
                  onInput={(e) => setAntigravityPath(e.currentTarget.value)}
                  placeholder="agy"
                />
                <span class="field-hint">
                  用于终端「反重力 CLI」启动及账号/用量管理；默认 `agy`（从 PATH 查找），也可填写可执行文件绝对路径。
                  <Show when={state.backendAvailability.antigravity === false}>
                    {" "}当前 PATH 中未检测到 CLI，请先安装 `agy` 或填写可执行文件路径。
                  </Show>
                </span>
              </label>
              <div class="field">
                <span class="field-label">
                  Google 账号与一键切换
                  <Show when={antigravityAccounts().length > 0}>
                    <span class="backend-model-count">（已保存 {antigravityAccounts().length} 个账号）</span>
                  </Show>
                </span>
                <span class="field-hint">
                  可保存多个 Google 账号并在设置页一键切换本机 `agy` CLI 登录，供终端反重力 CLI 与用量查询使用。
                  <Show when={antigravityPathNeedsSave()}>
                    {" "}请先保存修改后的 CLI 路径，再切换或登录账号。
                  </Show>
                </span>
                <div class="agy-accounts-card">
                  <Show when={exportSelectMode() && antigravityAccounts().length > 0}>
                    <div class="agy-accounts-select-bar">
                      <label class="agy-account-select-all">
                        <input
                          type="checkbox"
                          checked={allExportSelected()}
                          disabled={accountOpBusy()}
                          onChange={() => toggleSelectAllExport()}
                        />
                        <span>全选</span>
                        <span class="agy-account-select-count">
                          已选 {validSelectedExportIds().length} / {antigravityAccounts().length}
                        </span>
                      </label>
                      <div class="agy-accounts-select-actions">
                        <button
                          type="button"
                          class="btn primary small"
                          disabled={accountOpBusy() || validSelectedExportIds().length === 0}
                          onClick={() => void handleExportSelectedAgyAccounts()}
                        >
                          <IconDownload size={12} />
                          <span>导出所选 ({validSelectedExportIds().length})</span>
                        </button>
                        <button
                          type="button"
                          class="btn secondary small"
                          disabled={accountTransferBusy()}
                          onClick={() => setExportSelectMode(false)}
                        >
                          取消
                        </button>
                      </div>
                    </div>
                  </Show>
                  <Show
                    when={antigravityAccounts().length > 0}
                    fallback={
                      <div class="agy-accounts-empty">
                        尚未保存任何 Antigravity 账号。点击下方按钮登录新账号，或同步当前终端已登录的 `agy` 账号。
                      </div>
                    }
                  >
                    <For each={antigravityAccounts()}>
                      {(acc) => {
                        const isActive = () => antigravityAccountSnap()?.activeAccountId === acc.id;
                        const isEditing = () => editingAccountId() === acc.id;
                        const isSelectedForExport = () =>
                          exportSelectMode() && validSelectedExportIds().includes(acc.id);
                        const displayName = () => acc.label || acc.email || "Antigravity 账号";
                        return (
                          <div
                            class={[
                              "agy-account-row",
                              {
                                active: isActive(),
                                selectable: exportSelectMode(),
                                selected: isSelectedForExport(),
                              },
                            ]}
                            onClick={() => {
                              if (exportSelectMode() && !accountOpBusy()) {
                                toggleExportAccount(acc.id);
                              }
                            }}
                          >
                            <Show when={exportSelectMode()}>
                              <input
                                type="checkbox"
                                class="agy-account-checkbox"
                                aria-label={`选择导出 ${displayName()}`}
                                checked={isSelectedForExport()}
                                disabled={accountOpBusy()}
                                onClick={(e) => e.stopPropagation()}
                                onChange={() => toggleExportAccount(acc.id)}
                              />
                            </Show>
                            <div class="agy-account-row-main">
                              <Show
                                when={isEditing()}
                                fallback={
                                  <div class="agy-account-row-title">
                                    <span class="agy-account-row-name">{displayName()}</span>
                                    <Show when={isActive()}>
                                      <span class="agy-account-active-badge">
                                        <IconCheck size={11} />
                                        当前使用
                                      </span>
                                    </Show>
                                    <Show when={acc.tierName}>
                                      <span class="agy-account-tier-chip">{acc.tierName}</span>
                                    </Show>
                                  </div>
                                }
                              >
                                <div class="agy-account-rename-row">
                                  <input
                                    class="field-input agy-account-rename-input"
                                    value={editingAccountLabel()}
                                    maxlength={48}
                                    placeholder="输入账号备注名称"
                                    onInput={(e) => setEditingAccountLabel(e.currentTarget.value)}
                                    onKeyDown={(e) => {
                                      if (e.key === "Enter") {
                                        e.preventDefault();
                                        void commitRenameAgyAccount(acc.id);
                                      } else if (e.key === "Escape") {
                                        e.preventDefault();
                                        setEditingAccountId(null);
                                      }
                                    }}
                                  />
                                  <button
                                    type="button"
                                    class="btn secondary small"
                                    onClick={() => void commitRenameAgyAccount(acc.id)}
                                  >
                                    保存
                                  </button>
                                  <button
                                    type="button"
                                    class="btn secondary small"
                                    onClick={() => setEditingAccountId(null)}
                                  >
                                    取消
                                  </button>
                                </div>
                              </Show>
                              <div
                                class="agy-account-row-meta"
                                title={acc.appDataDir ? `独立数据目录：~/.gemini/${acc.appDataDir}` : undefined}
                              >
                                <span>{acc.email || acc.authMethod || "已保存凭据"}</span>
                                <Show when={acc.appDataDir}>
                                  <span> · {acc.appDataDir}</span>
                                </Show>
                              </div>
                            </div>
                            <Show when={!exportSelectMode()}>
                              <div class="agy-account-row-actions">
                                <Show when={!isActive()}>
                                  <button
                                    type="button"
                                    class="btn secondary small agy-account-switch-btn"
                                    disabled={accountOpBusy() || antigravityRefreshing() || antigravityPathNeedsSave()}
                                    onClick={() => void handleSwitchAgyAccount(acc.id, displayName())}
                                  >
                                    切换
                                  </button>
                                </Show>
                                <Show when={canInteractiveAgyLogin()}>
                                  <button
                                    type="button"
                                    class="btn secondary small"
                                    title="使用 agy 登录窗口重新授权此账号"
                                    disabled={accountOpBusy() || antigravityRefreshing() || antigravityPathNeedsSave()}
                                    onClick={() => void handleLoginAgyAccount(acc.id)}
                                  >
                                    重新登录
                                  </button>
                                </Show>
                                <button
                                  type="button"
                                  class="icon-btn agy-account-mini-btn"
                                  title="修改账号备注名"
                                  disabled={accountOpBusy()}
                                  onClick={() => {
                                    setEditingAccountId(acc.id);
                                    setEditingAccountLabel(acc.label || acc.email || "");
                                  }}
                                >
                                  <IconPencil size={13} />
                                </button>
                                <button
                                  type="button"
                                  class="icon-btn agy-account-mini-btn danger"
                                  title="从 Nova 移除此账号"
                                  disabled={accountOpBusy()}
                                  onClick={() => void handleDeleteAgyAccount(acc.id, displayName())}
                                >
                                  <IconTrash size={13} />
                                </button>
                              </div>
                            </Show>
                          </div>
                        );
                      }}
                    </For>
                  </Show>
                </div>
                <div class="backend-model-row agy-account-toolbar">
                  <Show when={canInteractiveAgyLogin()}>
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={accountOpBusy() || antigravityRefreshing() || antigravityPathNeedsSave()}
                      onClick={() => void handleLoginAgyAccount()}
                    >
                      <IconPlus size={12} />
                      <span>登录新账号…</span>
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="btn secondary small"
                    disabled={accountOpBusy() || antigravityRefreshing() || antigravityPathNeedsSave()}
                    onClick={() => void handleSyncAgyAccount()}
                  >
                    <IconRefresh size={12} />
                    <span>同步终端登录</span>
                  </button>
                  <Show when={!exportSelectMode()}>
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={
                        accountOpBusy() ||
                        antigravityAccounts().length === 0 ||
                        antigravityAccountSnap()?.credentialSupported === false
                      }
                      onClick={handleEnterExportMode}
                    >
                      <IconDownload size={12} />
                      <span>导出账号</span>
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="btn secondary small"
                    disabled={
                      accountOpBusy() ||
                      antigravityAccountSnap()?.credentialSupported === false
                    }
                    onClick={() => void handleImportAgyAccounts()}
                  >
                    <IconUpload size={12} />
                    <span>导入账号</span>
                  </button>
                </div>
                <Show when={accountMessage()}>
                  <span role="status" class={`field-hint agy-account-feedback ${accountMessageError() ? "error" : "ok"}`}>
                    {accountMessage()}
                  </span>
                </Show>
              </div>
            </section>
            <section class="settings-group">
              <h3 class="settings-group-title">
                <IconDevinCli size={15} class="cli-icon devin-cli" />
                <span>Devin CLI</span>
                <Show
                  when={state.backendAvailability.devin !== undefined}
                  fallback={<span class="backend-status-badge pending">检测中</span>}
                >
                  <span
                    class={`backend-status-badge ${state.backendAvailability.devin ? "ok" : "missing"}`}
                    title={
                      state.backendAvailability.devin
                        ? "已在本机检测到可用的 Devin CLI"
                        : "未在 PATH 或配置路径中检测到 devin"
                    }
                  >
                    {state.backendAvailability.devin ? "CLI 已安装" : "未检测到 devin"}
                  </span>
                </Show>
              </h3>
              <label class="field">
                <span class="field-label">Devin CLI 路径</span>
                <input
                  class="field-input"
                  value={devinPath()}
                  onInput={(e) => setDevinPath(e.currentTarget.value)}
                  placeholder="devin"
                />
                <span class="field-hint">
                  用于终端「Devin CLI」启动及模型列表读取；默认 `devin`（从 PATH 查找），也可填写可执行文件绝对路径。
                  <Show when={state.backendAvailability.devin === false}>
                    {" "}当前 PATH 中未检测到 CLI，请先安装 `devin` 或填写可执行文件路径。
                  </Show>
                </span>
              </label>
            </section>
            <section class="settings-group">
              <h3 class="settings-group-title">
                <IconCodexCli size={15} class="cli-icon codex-cli" />
                <span>Codex CLI</span>
                <Show
                  when={state.backendAvailability.codex !== undefined}
                  fallback={<span class="backend-status-badge pending">检测中</span>}
                >
                  <span
                    class={`backend-status-badge ${state.backendAvailability.codex ? "ok" : "missing"}`}
                    title={
                      state.backendAvailability.codex
                        ? "已在本机检测到可用的 Codex CLI"
                        : "未在 PATH 或配置路径中检测到 codex"
                    }
                  >
                    {state.backendAvailability.codex ? "CLI 已安装" : "未检测到 codex"}
                  </span>
                </Show>
              </h3>
              <label class="field">
                <span class="field-label">Codex CLI 路径</span>
                <input
                  class="field-input"
                  value={codexCliPath()}
                  onInput={(e) => setCodexCliPath(e.currentTarget.value)}
                  placeholder="codex"
                />
                <span class="field-hint">
                  用于终端「Codex CLI」启动、模型探测与账号/用量管理；默认 `codex`（从 PATH 查找），也可填写可执行文件绝对路径。
                  <Show when={state.backendAvailability.codex === false}>
                    {" "}当前 PATH 中未检测到 CLI，请先安装 `@openai/codex` 或填写可执行文件路径。
                  </Show>
                </span>
              </label>
              <div class="field">
                <span class="field-label">
                  Codex 账号与一键切换
                  <Show when={codexAccounts().length > 0}>
                    <span class="backend-model-count">（已保存 {codexAccounts().length} 个账号）</span>
                  </Show>
                </span>
                <span class="field-hint">
                  可保存多个 ChatGPT / Codex 账号并在设置页一键切换本机 `~/.codex` 登录；终端会话按账号隔离独立 `CODEX_HOME`，支持顶栏实时配额与换号接力。
                  <Show when={codexCliPathNeedsSave()}>
                    {" "}请先保存修改后的 CLI 路径，再登录账号。
                  </Show>
                </span>
                <div class="agy-accounts-card">
                  <Show when={codexExportSelectMode() && codexAccounts().length > 0}>
                    <div class="agy-accounts-select-bar">
                      <label class="agy-account-select-all">
                        <input
                          type="checkbox"
                          checked={allCodexExportSelected()}
                          disabled={codexAccountOpBusy()}
                          onChange={() => toggleSelectAllCodexExport()}
                        />
                        <span>全选</span>
                        <span class="agy-account-select-count">
                          已选 {validSelectedCodexExportIds().length} / {codexAccounts().length}
                        </span>
                      </label>
                      <div class="agy-accounts-select-actions">
                        <button
                          type="button"
                          class="btn primary small"
                          disabled={codexAccountOpBusy() || validSelectedCodexExportIds().length === 0}
                          onClick={() => void handleExportSelectedCodexAccounts()}
                        >
                          <IconDownload size={12} />
                          <span>导出所选 ({validSelectedCodexExportIds().length})</span>
                        </button>
                        <button
                          type="button"
                          class="btn secondary small"
                          disabled={codexAccountTransferBusy()}
                          onClick={() => setCodexExportSelectMode(false)}
                        >
                          取消
                        </button>
                      </div>
                    </div>
                  </Show>
                  <Show
                    when={codexAccounts().length > 0}
                    fallback={
                      <div class="agy-accounts-empty">
                        尚未保存任何 Codex 账号。点击下方按钮登录新账号，或同步当前终端 `~/.codex` 已登录的账号。
                      </div>
                    }
                  >
                    <For each={codexAccounts()}>
                      {(acc) => {
                        const isActive = () => codexAccountSnap()?.activeAccountId === acc.id;
                        const isEditing = () => editingCodexAccountId() === acc.id;
                        const isSelectedForExport = () =>
                          codexExportSelectMode() && validSelectedCodexExportIds().includes(acc.id);
                        const displayName = () => acc.label || acc.email || "Codex 账号";
                        return (
                          <div
                            class={[
                              "agy-account-row",
                              {
                                active: isActive(),
                                selectable: codexExportSelectMode(),
                                selected: isSelectedForExport(),
                              },
                            ]}
                            onClick={() => {
                              if (codexExportSelectMode() && !codexAccountOpBusy()) {
                                toggleCodexExportAccount(acc.id);
                              }
                            }}
                          >
                            <Show when={codexExportSelectMode()}>
                              <input
                                type="checkbox"
                                class="agy-account-checkbox"
                                aria-label={`选择导出 ${displayName()}`}
                                checked={isSelectedForExport()}
                                disabled={codexAccountOpBusy()}
                                onClick={(e) => e.stopPropagation()}
                                onChange={() => toggleCodexExportAccount(acc.id)}
                              />
                            </Show>
                            <div class="agy-account-row-main">
                              <Show
                                when={isEditing()}
                                fallback={
                                  <div class="agy-account-row-title">
                                    <span class="agy-account-row-name">{displayName()}</span>
                                    <Show when={isActive()}>
                                      <span class="agy-account-active-badge">
                                        <IconCheck size={11} />
                                        当前使用
                                      </span>
                                    </Show>
                                    <Show when={acc.planType}>
                                      <span class="agy-account-tier-chip">{acc.planType}</span>
                                    </Show>
                                  </div>
                                }
                              >
                                <div class="agy-account-rename-row">
                                  <input
                                    class="field-input agy-account-rename-input"
                                    value={editingCodexAccountLabel()}
                                    maxlength={48}
                                    placeholder="输入账号备注名称"
                                    onInput={(e) => setEditingCodexAccountLabel(e.currentTarget.value)}
                                    onKeyDown={(e) => {
                                      if (e.key === "Enter") {
                                        e.preventDefault();
                                        void commitRenameCodexAccount(acc.id);
                                      } else if (e.key === "Escape") {
                                        e.preventDefault();
                                        setEditingCodexAccountId(null);
                                      }
                                    }}
                                  />
                                  <button
                                    type="button"
                                    class="btn secondary small"
                                    onClick={() => void commitRenameCodexAccount(acc.id)}
                                  >
                                    保存
                                  </button>
                                  <button
                                    type="button"
                                    class="btn secondary small"
                                    onClick={() => setEditingCodexAccountId(null)}
                                  >
                                    取消
                                  </button>
                                </div>
                              </Show>
                              <div
                                class="agy-account-row-meta"
                                title={acc.profileDir ? `独立 CODEX_HOME：~/.nova/terminal-codex-profiles/${acc.profileDir}` : undefined}
                              >
                                <span>{acc.email || acc.authMethod || "已保存凭据"}</span>
                                <Show when={acc.profileDir}>
                                  <span> · {acc.profileDir.slice(0, 8)}</span>
                                </Show>
                              </div>
                            </div>
                            <Show when={!codexExportSelectMode()}>
                              <div class="agy-account-row-actions">
                                <Show when={!isActive()}>
                                  <button
                                    type="button"
                                    class="btn secondary small agy-account-switch-btn"
                                    disabled={codexAccountOpBusy() || codexRefreshing()}
                                    onClick={() => void handleSwitchCodexAccount(acc.id, displayName())}
                                  >
                                    切换
                                  </button>
                                </Show>
                                <Show when={canInteractiveCodexLogin()}>
                                  <button
                                    type="button"
                                    class="btn secondary small"
                                    title="在隔离环境中重新授权此 Codex 账号"
                                    disabled={codexAccountOpBusy() || codexRefreshing() || codexCliPathNeedsSave()}
                                    onClick={() => void handleLoginCodexAccount(acc.id)}
                                  >
                                    重新登录
                                  </button>
                                </Show>
                                <button
                                  type="button"
                                  class="icon-btn agy-account-mini-btn"
                                  title="修改账号备注名"
                                  disabled={codexAccountOpBusy()}
                                  onClick={() => {
                                    setEditingCodexAccountId(acc.id);
                                    setEditingCodexAccountLabel(acc.label || acc.email || "");
                                  }}
                                >
                                  <IconPencil size={13} />
                                </button>
                                <button
                                  type="button"
                                  class="icon-btn agy-account-mini-btn danger"
                                  title="从 Nova 移除此账号"
                                  disabled={codexAccountOpBusy()}
                                  onClick={() => void handleDeleteCodexAccount(acc.id, displayName())}
                                >
                                  <IconTrash size={13} />
                                </button>
                              </div>
                            </Show>
                          </div>
                        );
                      }}
                    </For>
                  </Show>
                </div>
                <div class="backend-model-row agy-account-toolbar">
                  <Show when={canInteractiveCodexLogin()}>
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={codexAccountOpBusy() || codexRefreshing() || codexCliPathNeedsSave()}
                      onClick={() => void handleLoginCodexAccount()}
                    >
                      <IconPlus size={12} />
                      <span>登录新账号…</span>
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="btn secondary small"
                    disabled={codexAccountOpBusy() || codexRefreshing()}
                    onClick={() => void handleSyncCodexAccount()}
                  >
                    <IconRefresh size={12} />
                    <span>同步终端登录</span>
                  </button>
                  <Show when={!codexExportSelectMode()}>
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={codexAccountOpBusy() || codexAccounts().length === 0}
                      onClick={handleEnterCodexExportMode}
                    >
                      <IconDownload size={12} />
                      <span>导出账号</span>
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="btn secondary small"
                    disabled={codexAccountOpBusy()}
                    onClick={() => void handleImportCodexAccounts()}
                  >
                    <IconUpload size={12} />
                    <span>导入账号</span>
                  </button>
                </div>
                <Show when={codexAccountMessage()}>
                  <span
                    role="status"
                    class={`field-hint agy-account-feedback ${codexAccountMessageError() ? "error" : "ok"}`}
                  >
                    {codexAccountMessage()}
                  </span>
                </Show>
              </div>
            </section>
            <p class="field-hint">Claude Code 通过 Lyra 本地 provider 使用；Codex CLI 既可在终端「Codex CLI」模式直启，也可通过 Lyra 本地 provider 使用；历史会话由启动迁移接入，无法映射的模型不会自动替换。</p>
            <div class="field">
              <button
                class="btn secondary"
                style={{ "align-self": "flex-start" }}
                disabled={restarting()}
                onClick={() => void restartAgents()}
              >
                {restarting() ? "重启中…" : "重启所有 agent 进程"}
              </button>
              <Show when={restartMsg()}>
                <span class={`relay-verify ${restartMsg().startsWith("重启失败") ? "bad" : "ok"}`}>
                  {restartMsg()}
                </span>
              </Show>
              <p class="field-hint">
                任务卡死（如后端网络重试不止）时使用：所有运行中的轮次会立即结束，会话上下文下次发消息时自动恢复。
              </p>
            </div>
          </Show>

          {/* ===== Agent 全局配置 ===== */}
          <Show when={tab() === "instructions"}>
            <div class="field">
              <span class="field-label">集中配置</span>
              <input
                class="field-input"
                value={globalInstructionsPath()}
                readonly
                title={globalInstructionsPath()}
                placeholder={globalInstructionsLoading() ? "加载中…" : "~/.nova/global-agent-instructions.md"}
              />
              <span class="field-hint">
                只维护这一份内容；Nova 会按已启用后端的原生规则入口分别适配。已有真实配置文件会保留原内容，只更新 Nova 托管区块。
              </span>
            </div>
            <label class="field">
              <span class="field-label">全局指令</span>
              <textarea
                class="field-input global-agent-instructions"
                value={globalInstructions()}
                disabled={globalInstructionsLoading()}
                onInput={(event) => {
                  setGlobalInstructions(event.currentTarget.value);
                  setGlobalInstructionsDirty(true);
                  setGlobalInstructionsMsg("");
                }}
                placeholder="例如：始终使用中文；修改代码后执行聚焦测试；不要覆盖用户已有改动……"
              />
              <div class="global-agent-actions">
                <button
                  type="button"
                  class="btn secondary"
                  disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                  onClick={() => void syncGlobalInstructions().catch((error) => setGlobalInstructionsMsg(`同步失败：${String(error)}`))}
                >
                  {globalInstructionsBusy() ? "同步中…" : "保存并同步"}
                </button>
                <Show when={globalInstructionsMsg()}>
                  <span
                    class={`relay-verify ${globalInstructionsMsg().includes("失败") ? "bad" : "ok"}`}
                  >
                    {globalInstructionsMsg()}
                  </span>
                </Show>
              </div>
              <span class="field-hint">
                清空后同步会移除 Nova 创建的托管文件/区块，不会删除各后端原有的其它配置。正在运行的 Agent 需重启后读取新内容。
              </span>
            </label>

            <div class="field">
              <span class="field-label">提示词触发器</span>
              <span class="field-hint">
                类似 skill 的渐进披露：各后端只预载「触发条件」和正文文件路径，条件命中时 Agent 再读取并遵循对应提示词。随「保存并同步」一起写入。
              </span>
              <For keyed={false} each={promptTriggers()}>
                {(trigger, index) => (
                  <div class="wt-row">
                    <div class="wt-row-main">
                      <input
                        class="field-input"
                        value={trigger().when}
                        aria-label={`触发器 ${index + 1} 的触发条件`}
                        placeholder="触发条件，例如：用户要求写周报或总结本周工作时"
                        disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                        onInput={(event) => editPromptTrigger(index, { when: event.currentTarget.value })}
                      />
                      <button
                        type="button"
                        class="btn secondary"
                        disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                        onClick={() => editPromptTrigger(index, null)}
                      >
                        删除
                      </button>
                    </div>
                    <textarea
                      class="field-input"
                      rows={4}
                      value={trigger().prompt}
                      aria-label={`触发器 ${index + 1} 的提示词`}
                      placeholder="命中后加载的提示词……"
                      disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                      onInput={(event) => editPromptTrigger(index, { prompt: event.currentTarget.value })}
                    />
                  </div>
                )}
              </For>
              <div class="global-agent-actions">
                <button
                  type="button"
                  class="btn secondary"
                  disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                  onClick={() => {
                    setPromptTriggers((list) => [...list, { when: "", prompt: "" }]);
                    setGlobalInstructionsDirty(true);
                  }}
                >
                  添加触发器
                </button>
                <button
                  type="button"
                  class="btn secondary"
                  disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                  onClick={() => void syncGlobalInstructions().catch((error) => setGlobalInstructionsMsg(`同步失败：${String(error)}`))}
                >
                  {globalInstructionsBusy() ? "同步中…" : "保存并同步"}
                </button>
              </div>
            </div>

            <div class="field">
              <span class="field-label">后端适配状态</span>
              <Show
                when={globalInstructionTargets().length > 0}
                fallback={<div class="sel-empty">{globalInstructionsLoading() ? "加载中…" : "暂无状态"}</div>}
              >
                <div class="wt-list">
                  <For each={globalInstructionTargets()}>
                    {(target) => (
                      <div class="wt-row">
                        <div class="wt-row-main">
                          <label class="agent-config-toggle">
                            <input
                              type="checkbox"
                              checked={target.enabled}
                              disabled={globalInstructionsLoading() || globalInstructionsBusy()}
                              onChange={(event) => {
                                const enabled = event.currentTarget.checked;
                                setGlobalInstructionTargets((targets) =>
                                  targets.map((item) =>
                                    item.agentKind === target.agentKind
                                      ? { ...item, enabled, status: "inactive", detail: enabled ? "待同步" : "已取消适配" }
                                      : item,
                                  ),
                                );
                                setGlobalInstructionsDirty(true);
                                setGlobalInstructionsMsg("");
                              }}
                            />
                            <span class={`agent-badge ${target.agentKind}`}>{target.label}</span>
                          </label>
                          <span class={`agent-config-status ${target.status}`}>{target.detail}</span>
                        </div>
                        <div class="wt-row-sub">
                          <span class="wt-path" title={target.path}>
                            {target.path}
                          </span>
                        </div>
                      </div>
                    )}
                  </For>
                </div>
              </Show>
            </div>
          </Show>

          {/* ===== 外观 ===== */}
          <Show when={tab() === "appearance"}>
            <ThemeGallery />
            <AppearanceLayoutSettings />
          </Show>

          {/* ===== 团队 ===== */}
          <Show when={tab() === "team"}>
            {/* Starlink 激活时这里的字段改的是目标机配置，先说清楚再让人动手。 */}
            <Show when={starlinkStatus().active}>
              <p class="starlink-note">
                当前正在操作 {starlinkStatus().hostName || "目标机"}：下面的团队配置读写的是<b>目标机</b>。切换目标机或断开请到「设置 → Starlink」。
              </p>
            </Show>
            <div class="field">
              <span class="field-label">
                团队 / 漫游中转站
                <Show when={state.settings?.relayToken}>
                  <span class={`relay-state ${state.relay.connected ? "on" : "off"}`}>
                    {state.relay.connected ? "已连接" : "未连接"}
                  </span>
                </Show>
              </span>
              <input
                class="field-input"
                value={relayServer()}
                onInput={(e) => setRelayServer(e.currentTarget.value)}
                placeholder={RELAY_SERVER_PLACEHOLDER}
              />
              <span class="field-hint">中转服务地址，一般用默认即可（留空也会回退到默认）。</span>
            </div>

            <label class="field">
              <span class="field-label">身份 token</span>
              <div class="relay-token-row">
                <input
                  class="field-input"
                  value={relayToken()}
                  onInput={(e) => setRelayToken(e.currentTarget.value)}
                  placeholder="填写服务端配置的 token"
                />
                <button
                  class="btn secondary small"
                  disabled={verifying() || !relayToken().trim()}
                  onClick={() => void verifyRelay()}
                >
                  {verifying() ? "验证中…" : "验证"}
                </button>
              </div>
              <span class="field-hint">
                填写服务端为你配置的身份 token，客户端不会修改或自动生成。<b>填了 token 即开启团队/漫游，清空 token 即关闭。</b>
              </span>
              <Show when={verifyMsg()}>
                <span class={`relay-verify ${verifyMsg().startsWith("✗") ? "bad" : "ok"}`}>
                  {verifyMsg()}
                </span>
              </Show>
            </label>

            <label class="field">
              <span class="field-label">群组</span>
              <input
                class="field-input"
                value={relayGroups()}
                onInput={(e) => setRelayGroups(e.currentTarget.value)}
                placeholder="如：backend, infra（逗号或空格分隔，可多个）"
              />
              <span class="field-hint">
                只有<b>相同群组</b>的人才能在在线名单里看到彼此、互相分享/漫游；一个人可归属多个群组。<b>留空 = 默认群组</b>（与其他同样未配置群组的人互相可见）。
              </span>
            </label>

            {/* 团队 Skills：只缓存到 team-skills/，只有 /team:<name> 显式使用时才对当前会话生效 */}
            <div class="field">
              <div class="remote-control-row">
                <label class="remote-control-toggle">
                  <input
                    type="checkbox"
                    checked={teamSkillsEnabled()}
                    onChange={(event) => setTeamSkillsEnabled(event.currentTarget.checked)}
                  />
                  <span>启用团队 Skills（通过中转站按群组同步）</span>
                </label>
              </div>
              <span class="field-hint">
                团队 Skill 不会自动生效；仅在会话中输入 /team:&lt;名称&gt; 显式使用时，才会追加到当前会话的 Skill 列表。
                也可在对话中直接让 Nova「整理并保存为团队 skill」。
              </span>
            </div>

            <Show
              when={teamSkillsEnabled() && !!relayToken().trim() && !!relayServer().trim()}
              fallback={
                <div class="field">
                  <span class="field-hint">
                    填写并保存中转站地址与身份 token 后，才能新建、上传与同步团队 Skill。
                  </span>
                </div>
              }
            >
              <div class="field team-skills">
                <div class="team-skills-head">
                  <span class="field-label">团队 Skills（共 {teamSkillList().length} 个）</span>
                  <div class="team-skills-actions">
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={teamSkillBusy()}
                      onClick={() => setTeamSkillDraft({ name: "", description: "", content: "", isNew: true, files: [] })}
                    >
                      新建 Skill
                    </button>
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={teamSkillBusy()}
                      onClick={() => void pickTeamSkillZip()}
                    >
                      上传 zip…
                    </button>
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={teamSkillBusy()}
                      onClick={() => void pickTeamSkillFolder()}
                    >
                      选择文件夹…
                    </button>
                    <button
                      type="button"
                      class="btn secondary small"
                      disabled={teamSkillBusy()}
                      onClick={() => void syncTeamSkillList()}
                    >
                      <IconRefresh size={12} />
                      同步刷新
                    </button>
                  </div>
                </div>

                <Show when={teamSkillMsg()}>
                  <div class="field-hint">{teamSkillMsg()}</div>
                </Show>

                <Show when={teamSkillDraft()}>
                  {(draft) => (
                    <div class="team-skill-editor">
                      <label class="field">
                        <span class="field-label">名称</span>
                        <input
                          class="field-input"
                          value={draft().name}
                          readonly={!draft().isNew}
                          placeholder="如：release-notes（字母/数字/点/下划线/中划线）"
                          onInput={(event) => {
                            if (!draft().isNew) return;
                            setTeamSkillDraft({ ...draft(), name: event.currentTarget.value });
                          }}
                        />
                        <Show when={!draft().isNew}>
                          <span class="field-hint">
                            已有团队 Skill 不能改名（那会变成另一个 skill）；只修改描述正文与辅助文件。
                          </span>
                        </Show>
                      </label>
                      <label class="field">
                        <span class="field-label">描述</span>
                        <input
                          class="field-input"
                          value={draft().description}
                          placeholder="一句话说明这个技能解决什么问题"
                          onInput={(event) => setTeamSkillDraft({ ...draft(), description: event.currentTarget.value })}
                        />
                      </label>
                      <label class="field">
                        <span class="field-label">SKILL.md 正文</span>
                        <textarea
                          class="field-input team-skill-content"
                          rows={8}
                          value={draft().content}
                          placeholder="---\nname: release-notes\ndescription: 整理发布说明\n---\n\n1. 读取 git log…"
                          onInput={(event) => setTeamSkillDraft({ ...draft(), content: event.currentTarget.value })}
                        />
                        <span class="field-hint">
                          可带或不带 YAML frontmatter；改描述会以输入框为准覆写 frontmatter。
                          <Show when={!draft().isNew && draft().files.length > 0}>
                            {" "}辅助文件（{draft().files.length} 个）原样保留。
                          </Show>
                        </span>
                      </label>
                      <div class="team-skills-actions">
                        <button
                          type="button"
                          class="btn primary small"
                          disabled={teamSkillBusy()}
                          onClick={() => void saveTeamSkill()}
                        >
                          保存
                        </button>
                        <button
                          type="button"
                          class="btn secondary small"
                          onClick={() => setTeamSkillDraft(null)}
                        >
                          取消
                        </button>
                      </div>
                    </div>
                  )}
                </Show>

                <Show
                  when={teamSkillList().length > 0}
                  fallback={
                    <div class="sel-empty">
                      {teamSkillBusy()
                        ? "加载中…"
                        : "还没有团队 Skill。新建或上传后，同群组成员在会话里输入 /team:<名称> 即可使用。"}
                    </div>
                  }
                >
                  <div class="wt-list">
                    <For each={teamSkillList()}>
                      {(skill) => (
                        <div class="wt-row">
                          <div class="wt-row-main">
                            <span class="wt-branch" title={skill.name}>
                              /team:{skill.name}
                            </span>
                          </div>
                          <div class="wt-row-sub">
                            <span class="wt-path" title={skill.description || skill.localPath}>
                              {skill.description || "团队 skill"}
                              <Show when={skill.authorName}> · {skill.authorName}</Show>
                            </span>
                            <button
                              class="btn secondary small"
                              disabled={teamSkillBusy()}
                              onClick={() => void editTeamSkill(skill.name)}
                            >
                              编辑
                            </button>
                            <button
                              class="btn danger small"
                              disabled={teamSkillBusy()}
                              onClick={() => void removeTeamSkillItem(skill)}
                            >
                              删除
                            </button>
                          </div>
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
              </div>
            </Show>


            <div class="field">
              <div class="remote-control-row">
                <label class="remote-control-toggle">
                  <input
                    type="checkbox"
                    checked={automationMcpEnabled()}
                    onChange={(event) => {
                      setAutomationMcpEnabled(event.currentTarget.checked);
                      setAutomationMcpMsg("");
                    }}
                  />
                  <span>启用外部 MCP 自动化服务</span>
                </label>
                <label>
                  <input type="checkbox" checked={showAutomationMcpSessions()} onChange={(e) => setShowAutomationMcpSessions(e.currentTarget.checked)} />
                  <span>在会话列表和搜索中显示 MCP 会话</span>
                </label>
                <Show when={automationMcpStatus()}>
                  {(st) => (
                    <span class="field-hint" style={{ margin: 0 }}>
                      {st().running ? `运行中 · ${st().url}` : st().enabled ? "未启动" : "已关闭"}
                    </span>
                  )}
                </Show>
              </div>
              <div class="remote-control-row" style={{ "margin-top": "8px", "flex-wrap": "wrap", gap: "8px" }}>
                <label style={{ display: "inline-flex", "align-items": "center", gap: "6px" }}>
                  <span class="field-hint" style={{ margin: 0 }}>HTTP 端口</span>
                  <input
                    class="field-input"
                    type="number"
                    min={0}
                    max={65535}
                    style={{ width: "100px" }}
                    value={automationMcpPort()}
                    onInput={(e) => setAutomationMcpPort(Number(e.currentTarget.value))}
                  />
                </label>
                <input
                  class="field-input"
                  type="text"
                  readonly
                  style={{ flex: "1 1 220px", "font-family": "monospace" }}
                  value={automationMcpToken() || "开启并保存后自动生成 Bearer Token"}
                />
                <button
                  type="button"
                  class="btn secondary small"
                  onClick={() => void resetAutomationMcpToken()}
                >
                  重置 Token
                </button>
              </div>
              <div class="remote-control-row" style={{ "margin-top": "8px", gap: "8px", "flex-wrap": "wrap" }}>
                <button
                  type="button"
                  class="btn secondary small"
                  onClick={() => void copyAutomationConfig("stdio")}
                >
                  复制 stdio 配置
                </button>
                <button
                  type="button"
                  class="btn secondary small"
                  onClick={() => void copyAutomationConfig("http")}
                >
                  复制 HTTP 配置
                </button>
                <Show when={automationMcpMsg()}>
                  <span class="field-hint" style={{ margin: 0 }}>{automationMcpMsg()}</span>
                </Show>
              </div>
              <Show when={automationMcpStatus()?.error}>
                {(err) => (
                  <span class="field-hint" style={{ color: "var(--red, #e06c75)" }}>
                    服务错误：{err()}
                  </span>
                )}
              </Show>
              <span class="field-hint">
                仅向受信任的客户端开放：<code>nova_automation</code> 创建的会话与普通 Lyra 会话权限相同，可以读写文件和执行命令。隐藏不影响执行或通过 <code>session_id</code> 续聊。历史记录遵循 Nova 的会话自动清理设置。支持 stdio（<code>Nova --mcp-automation</code>）与 Streamable HTTP。
              </span>
            </div>

            <div class="field">
              <span class="field-label">允许漫游的项目</span>
              <span class="field-hint">
                每次添加一行，只能选择你自己的本地项目；未列入的目录不会展示给队友，也不会接受漫游请求。每次请求仍需你在本机确认。
              </span>
              <Show
                when={!roamingFoldersLoading()}
                fallback={<div class="sel-empty">加载中…</div>}
              >
                <Show
                  when={state.projects.length > 0}
                  fallback={<div class="sel-empty">当前没有可共享的本地项目。</div>}
                >
                  <div class="share-list">
                    <For keyed={false} each={roamingFolders()}>
                      {(folder, index) => (
                        <div class="share-row" title={folder()}>
                          <ProjectPicker
                            value={folder()}
                            onChange={(path) => replaceRoamingFolder(folder(), path)}
                            ownOnly
                            portal
                          />
                          <button
                            type="button"
                            class="icon-btn share-row-remove"
                            title="移除该项目"
                            aria-label="移除该项目"
                            onClick={() => removeRoamingFolderAt(index)}
                          >
                            <IconX size={14} />
                          </button>
                        </div>
                      )}
                    </For>
                    <Show when={roamingFolders().length === 0}>
                      <div class="share-empty">尚未共享任何项目，用下方选择器添加一行。</div>
                    </Show>
                    <Show when={!allProjectsShared()}>
                      <div class="share-row share-row-add">
                        <ProjectPicker
                          value=""
                          onChange={(path) => addRoamingFolder(path)}
                          ownOnly
                          portal
                        />
                        <span class="share-row-plus" title="选择项目后自动加入列表">
                          <IconPlus size={13} />
                        </span>
                      </div>
                    </Show>
                  </div>
                </Show>
              </Show>
            </div>
          </Show>

          {/* ===== Starlink ===== */}
          <Show when={tab() === "starlink"}>
            <section class="settings-group">
              <h3 class="settings-group-title">连接目标机</h3>
              <Show when={!isWebStarlinkMode()}>
                <p class="settings-group-desc">
                  用本机前端操作另一台 Nova：填对方机器的 Starlink 配对码，验证通过后整个界面（会话、文件、终端、设置）都改为操作对方后端。断开后回到本机。
                </p>
              </Show>
              <Show when={starlinkStatus().active}>
                <div class="starlink-card on">
                  <div class="starlink-card-head">
                    <span class="starlink-card-title">
                      <span class={`starlink-dot ${starlinkStatus().state}`} aria-hidden="true" /> Starlink · {starlinkStatus().hostName || "目标机"}
                    </span>
                    <Show when={isWebStarlinkMode() && pairingEntry(window.location.href)}>
                      <button type="button" class="btn secondary small"
                        onClick={() => window.location.assign(pairingEntry(window.location.href)!)}>切换目标机</button>
                    </Show>
                    <button type="button" class="btn danger small" disabled={slBusy()} onClick={() => void doStarlinkDisconnect()}>
                      {slBusy() ? "断开中…" : isWebStarlinkMode() ? "断开连接" : "断开并返回本机"}
                    </button>
                  </div>
                  <span class="starlink-card-sub">
                    目标版本：{starlinkStatus().hostVersion || "未知"}
                    <br />
                    中转站：{starlinkStatus().server}
                    <br />
                    连接状态：{starlinkStatus().state === "connected" ? "已连接" : starlinkStatus().state === "reconnecting" ? "重连中" : starlinkStatus().state}
                    <Show when={starlinkStatus().lastError}>
                      <span class="starlink-error">（{starlinkStatus().lastError}）</span>
                    </Show>
                  </span>
                </div>
              </Show>

              <Show when={!isWebStarlinkMode()}>
                <div class="field">
                  <span class="field-label">中转站地址</span>
                  <input
                    class="field-input"
                    value={slServer()}
                    onInput={(e) => setSlServer(e.currentTarget.value)}
                    placeholder={starlinkStatus().localRelayServer || RELAY_SERVER_PLACEHOLDER}
                    disabled={slBusy()}
                  />
                  <span class="field-hint">默认与「团队」里的中转站一致；目标机在另一个中转站时才需要改。</span>
                </div>

                <label class="field">
                  <span class="field-label">目标机配对码</span>
                  <div class="relay-token-row">
                    <input
                      class="field-input"
                      type={slShowToken() ? "text" : "password"}
                      value={slToken()}
                      onInput={(e) => setSlToken(e.currentTarget.value)}
                      onKeyDown={(e) => { if (e.key === "Enter") void doStarlinkConnect(); }}
                      placeholder="目标机「Starlink → 手机扫码接入」中的配对码"
                      disabled={slBusy()}
                      autocomplete="off"
                    />
                    <button type="button" class="btn secondary small" onClick={() => setSlShowToken(!slShowToken())}>
                      {slShowToken() ? "隐藏" : "显示"}
                    </button>
                  </div>
                  <span class="field-hint">
                    对方需要在「Starlink」里开启本机服务，并已配置可用的团队 token；两端必须连同一个中转站。
                  </span>
                </label>

                <div class="starlink-inline">
                  <button type="button" class="btn primary" disabled={slBusy() || !slToken().trim()} onClick={() => void doStarlinkConnect()}>
                    {slBusy() ? "验证中…" : starlinkStatus().active ? "切换连接" : "验证并连接"}
                  </button>
                  <Show when={slNotice()}><span class="field-hint" style={{ margin: 0 }}>{slNotice()}</span></Show>
                </div>
              </Show>
              <Show when={slError()}><p class="starlink-error">{slError()}</p></Show>
            </section>

            <Show when={!isWebStarlinkMode()}>
              <section class="settings-group">
                <h3 class="settings-group-title">本机 Starlink 服务</h3>
                <p class="settings-group-desc">
                  关闭时也暂停团队在线、分享和漫游同步。开启后，持有配对码的人就能用自己的 Nova 前端操作<b>这台</b>电脑的 Nova（会话、文件、终端、模型都在这台机器上跑）。
                </p>
                <div class="starlink-card">
                  <div class="starlink-card-head">
                    <label class="backend-switch">
                      <input
                        type="checkbox"
                        checked={starlinkStatus().host.enabled}
                        onChange={(e) => void toggleHostEnabled(e.currentTarget.checked)}
                      />
                      <span>允许其他 Nova 或手机浏览器通过 Starlink 连接本机</span>
                    </label>
                    <span class="starlink-card-sub">
                      {(() => {
                        const host = starlinkStatus().host;
                        if (!host.enabled) return "未开启";
                        if (!host.hasToken) return "未配置团队 token";
                        if (host.lastError) return `错误：${host.lastError}`;
                        if (host.connected) return host.clients > 0 ? `已就绪 · ${host.clients} 台接入` : "已就绪 · 等待连接";
                        return "正在连接中转站…";
                      })()}
                    </span>
                  </div>
                  <span class="starlink-card-sub">
                    本机中转站：{starlinkStatus().localRelayServer || "未配置"}
                    <br />
                    开关即时保存并立即生效，不需重启；关闭会断掉现有接入。
                  </span>
                  <Show when={!starlinkStatus().active}>
                    <div>
                      <button type="button" class="btn secondary small"
                        disabled={!starlinkStatus().host.connected || !starlinkStatus().host.enabled}
                        onClick={() => void openStarlinkQr()}>手机扫码接入</button>
                      <button type="button" class="btn secondary small" onClick={savePublicLauncher}>保存公网浏览器入口</button>
                      <p class="field-hint">公网 HTTP 需在中转站启用独立加密入口。将 Starlink.html 安全传到手机，在浏览器打开本地文件，填写公网地址和「手机扫码接入」中的配对码。请勿在公网网页中输入配对码。</p>
                      <p class="field-hint">手机和另一台 Nova 共用长期配对码。关闭服务会断开连接，重新生成配对码可撤销全部配对。</p>
                    </div>
                  </Show>
                </div>
              </section>
            </Show>
          </Show>

          {/* ===== Worktree ===== */}
          <Show when={tab() === "worktree"}>
            <div class="field">
              <span class="field-label">worktree 根目录</span>
              <div class="wt-dir-row">
                <input
                  class="field-input"
                  value={worktreeDir()}
                  onInput={(e) => setWorktreeDir(e.currentTarget.value)}
                  placeholder="留空 = 应用数据目录下的 worktrees/"
                />
                <button class="btn secondary" onClick={() => void pickWorktreeDir()}>
                  浏览…
                </button>
              </div>
              <span class="field-hint">
                会话开启「在 worktree 中执行」时，在此目录下为其创建独立工作目录（每个 worktree 一个子文件夹）。改动仅对之后新建的 worktree 生效。
              </span>
            </div>

            <div class="field">
              <span class="field-label">
                已创建的 worktree（共 {worktrees().length} 个）
                <button
                  class="link-btn"
                  style={{ "margin-left": "8px" }}
                  onClick={() => void refreshWorktrees()}
                >
                  刷新
                </button>
              </span>
              <span class="field-hint">
                这些工作目录不随会话删除而自动清理，在此手动移除。移除只影响该 worktree，不动主工作区。
              </span>
              <Show
                when={worktrees().length > 0}
                fallback={
                  <div class="sel-empty">{wtLoading() ? "加载中…" : "暂无 worktree"}</div>
                }
              >
                <div class="wt-list">
                  <For each={worktrees()}>
                    {(w) => {
                      const linked = () => state.threads.find((t) => t.id === w.threadId);
                      return (
                        <div class="wt-row">
                          <div class="wt-row-main">
                            <span class="wt-branch" title={w.branch}>
                              ⎇ {w.branch}
                            </span>
                            <span class="wt-repo" title={w.repo}>
                              {threadGroupName(w.repo)}
                            </span>
                            <Show when={w.roaming}>
                              <span class="wt-tag">漫游</span>
                            </Show>
                          </div>
                          <div class="wt-row-sub">
                            <span class="wt-path" title={w.path}>
                              {w.path}
                            </span>
                            <Show
                              when={linked()}
                              fallback={<span class="wt-linked dim">无关联会话</span>}
                            >
                              <span class="wt-linked" title={linked()!.title}>
                                {linked()!.title}
                              </span>
                            </Show>
                          </div>
                          <div class="wt-row-actions">
                            <Show
                              when={w.ownedBranch !== false}
                              fallback={
                                <span class="wt-delbranch dim" title="该 worktree 直接检出的是已有分支，移除时不会删除分支">
                                  已有分支
                                </span>
                              }
                            >
                              <label class="wt-delbranch">
                                <input
                                  type="checkbox"
                                  checked={!!wtDelBranch()[w.id]}
                                  onChange={(e) =>
                                    setWtDelBranch({
                                      ...wtDelBranch(),
                                      [w.id]: e.currentTarget.checked,
                                    })
                                  }
                                />
                                同时删分支
                              </label>
                            </Show>
                            <button class="btn danger small" onClick={() => void removeWt(w)}>
                              移除
                            </button>
                          </div>
                        </div>
                      );
                    }}
                  </For>
                </div>
              </Show>
            </div>
          </Show>

          {/* ===== Skills ===== */}
          <Show when={tab() === "skills"}>
            <div class="field">
              <span class="field-label">集中目录</span>
              <div class="wt-dir-row">
                <input class="field-input" value={skillsDir()} readonly title={skillsDir()} />
                <button class="btn secondary" onClick={() => void openSkillsDir()}>
                  打开
                </button>
                <button class="btn secondary" disabled={skillsBusy()} onClick={() => void resyncSkills()}>
                  同步
                </button>
              </div>
              <span class="field-hint">
                Skill 统一放在 <code>~/.nova/skills</code>。启动各后端时会以软链接（macOS/Linux）或目录联接（Windows）同步到
                各后端的全局 skills 目录，不拷贝文件。
              </span>
            </div>

            <div
              class={{
                "skills-drop": true,
                "is-dragging": skillsDragging(),
                busy: skillsBusy(),
              }}
            >
              <div class="skills-drop-title">拖入 zip 或 skill 文件夹</div>
              <div class="skills-drop-hint">也可使用下方按钮选择。每个 skill 需包含 SKILL.md。</div>
              <div class="skills-drop-actions">
                <button class="btn secondary" disabled={skillsBusy()} onClick={() => void pickSkillZip()}>
                  上传 zip…
                </button>
                <button class="btn secondary" disabled={skillsBusy()} onClick={() => void pickSkillFolder()}>
                  选择文件夹…
                </button>
                <button class="link-btn" disabled={skillsLoading()} onClick={() => void refreshSkills()}>
                  刷新
                </button>
              </div>
            </div>

            <Show when={skillsMsg()}>
              <div class="field-hint">{skillsMsg()}</div>
            </Show>

            <div class="field">
              <span class="field-label">已安装（共 {skills().length} 个）</span>
              <Show
                when={skills().length > 0}
                fallback={
                  <div class="sel-empty">{skillsLoading() ? "加载中…" : "暂无 skill，拖入或上传开始管理"}</div>
                }
              >
                <div class="wt-list">
                  <For each={skills()}>
                    {(sk) => (
                      <div class="wt-row">
                        <div class="wt-row-main">
                          <span class="wt-branch" title={sk.name}>
                            {sk.name}
                          </span>
                        </div>
                        <div class="wt-row-sub">
                          <span class="wt-path" title={sk.description || sk.path}>
                            {sk.description || sk.path}
                          </span>
                          <button
                            class="btn danger small"
                            disabled={skillsBusy()}
                            onClick={() => void removeSkillItem(sk)}
                          >
                            删除
                          </button>
                        </div>
                      </div>
                    )}
                  </For>
                </div>
              </Show>
            </div>
          </Show>

          {/* ===== 环境变量 ===== */}
          <Show when={tab() === "env"}>
            <section class="settings-group">
              <h3 class="settings-group-title">自定义环境变量</h3>
              <div class="field">
                <span class="field-hint">
                  追加到所有 agent 子进程的环境变量，同名时覆盖用户环境变量。
                </span>
                <div class="session-shortcut-list">
                  {/* Index 按索引追踪：输入时仅更新对应值，不重建行 DOM，避免输入框失焦。 */}
                  <For keyed={false} each={customEnvVars()}>
                    {(item, index) => (
                      <div class="session-shortcut-row env-var-row">
                        <input
                          class="field-input"
                          style={{ flex: "1" }}
                          placeholder="变量名，如 MY_API_KEY"
                          value={item().name}
                          onInput={(e) =>
                            setCustomEnvVars((list) =>
                              list.map((entry, i) =>
                                i === index ? { ...entry, name: e.currentTarget.value } : entry,
                              ),
                            )
                          }
                        />
                        <input
                          class="field-input"
                          style={{ flex: "2" }}
                          placeholder="变量值"
                          value={item().value}
                          onInput={(e) =>
                            setCustomEnvVars((list) =>
                              list.map((entry, i) =>
                                i === index ? { ...entry, value: e.currentTarget.value } : entry,
                              ),
                            )
                          }
                        />
                        <button
                          type="button"
                          class="btn secondary"
                          onClick={() =>
                            setCustomEnvVars((list) => list.filter((_, i) => i !== index))
                          }
                        >
                          删除
                        </button>
                      </div>
                    )}
                  </For>
                </div>
                <button
                  type="button"
                  class="btn secondary"
                  style={{ "align-self": "flex-start" }}
                  onClick={() => setCustomEnvVars((list) => [...list, { name: "", value: "" }])}
                >
                  添加变量
                </button>
              </div>
            </section>

            <section class="settings-group">
              <h3 class="settings-group-title">系统环境变量</h3>
              <div class="field">
                <span class="field-label">刷新 Windows 环境变量</span>
                <button
                  type="button"
                  class="btn secondary"
                  style={{ "align-self": "flex-start" }}
                  disabled={environmentRefreshing()}
                  onClick={() => void refreshEnvironmentVariables()}
                >
                  {environmentRefreshing() ? "刷新中…" : "刷新环境变量"}
                </button>
                <Show when={environmentRefreshMsg()}>
                  <span class={`relay-verify ${environmentRefreshFailed() ? "bad" : "ok"}`}>
                    {environmentRefreshMsg()}
                  </span>
                </Show>
                <span class="field-hint">
                  从 Windows 注册表重新读取系统和当前用户环境变量，并覆盖 Nova
                  启动时继承的同名变量。之后新启动的 agent 进程会使用新值。
                </span>
              </div>
            </section>
          </Show>

          {/* ===== 用量统计 ===== */}
          <Show when={tab() === "usage"}>
            <UsageStatsPanel />
          </Show>

          {/* ===== 关于 ===== */}
          <Show when={tab() === "about"}>
            <div class="field">
              <span class="field-label">版本</span>
              <div class="version-row">
                <span>Nova v{version() || "…"}</span>
                <button class="link-btn" disabled={checking()} onClick={() => void checkNow()}>
                  {checking() ? "检查中…" : "检查更新"}
                </button>
                <Show when={checkResult()}>
                  <span class="field-hint">{checkResult()}</span>
                </Show>
              </div>
            </div>

            <div class="field update-channel-field">
              <span class="field-label">更新通道</span>
              <div class="update-channel-card">
                <div class="update-channel-status">
                  <span class={`update-channel-dot ${updateChannel()}`} aria-hidden="true" />
                  <div>
                    <strong>{updateChannel() === "release" ? "正式版通道" : "开发版通道"}</strong>
                    <span>{updateChannel() === "release" ? "稳定更新，适合日常使用" : "跟随 develop 分支的最新构建，可能不稳定"}</span>
                  </div>
                </div>
                <div class="seg-control update-channel-control" role="radiogroup" aria-label="更新通道">
                  <button
                    type="button"
                    role="radio"
                    aria-checked={updateChannel() === "release" ? "true" : "false"}
                    class={{ active: updateChannel() === "release" }}
                    disabled={checking()}
                    onClick={() => void changeUpdateChannel("release")}
                  >
                    <span>Release</span>
                    <small>正式版</small>
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={updateChannel() === "develop" ? "true" : "false"}
                    class={{ active: updateChannel() === "develop" }}
                    disabled={checking()}
                    onClick={() => void changeUpdateChannel("develop")}
                  >
                    <span>Develop</span>
                    <small>开发版</small>
                  </button>
                </div>
              </div>
              <span class="field-hint">保存设置后会立即检查并下载目标通道的最新版，版本号较低时也会切换。</span>
            </div>

            <div class="field">
              <span class="field-label">会话管理（共 {state.threads.length} 个）</span>
              <button
                class="btn secondary"
                style={{ "align-self": "flex-start" }}
                onClick={() => setManaging(!managing())}
              >
                {managing() ? "收起" : "批量管理会话"}
              </button>
              <Show when={managing()}>
                <div>
                  <div class="tm-toolbar">
                    <label>
                      <input type="checkbox" checked={allSelected()} onChange={toggleAll} />
                      全选
                    </label>
                    <span>已选 {selectedIds().length} 个</span>
                    <span class="tm-spacer" />
                    <button
                      class="btn danger small"
                      disabled={selectedIds().length === 0 || deleting()}
                      onClick={() => void removeSelected()}
                    >
                      {deleting() ? "删除中…" : "删除选中"}
                    </button>
                  </div>
                  <div class="tm-list">
                    <For each={state.threads}>
                      {(t) => {
                        const running = () => !!state.running[t.id];
                        const badge = () => threadBadgeInfo(t);
                        return (
                          <label class={`tm-row ${running() ? "disabled" : ""}`}>
                            <input
                              type="checkbox"
                              disabled={running()}
                              checked={!!sel()[t.id]}
                              onChange={(e) =>
                                setSel({ ...sel(), [t.id]: e.currentTarget.checked })
                              }
                            />
                            <span class="tm-title" title={t.title}>
                              {t.title}
                            </span>
                            <span class={`thread-agent ${badge().cls}`} title={badge().title}>
                              <Show when={t.terminalThread}>
                                <Show
                                  when={badge().cliKind === "antigravity"}
                                  fallback={
                                    <Show when={badge().cliKind === "devin"} fallback={<IconTerminal size={11} />}>
                                      <IconDevinCli size={11} />
                                    </Show>
                                  }
                                >
                                  <IconAntigravityCli size={11} />
                                </Show>
                              </Show>
                              <span>{badge().label}</span>
                            </span>
                            <span class="tm-meta" title={t.cwd}>
                              {threadGroupName(t.cwd)}
                            </span>
                            <Show when={running()}>
                              <span class="tm-running">运行中</span>
                            </Show>
                          </label>
                        );
                      }}
                    </For>
                    <Show when={state.threads.length === 0}>
                      <div class="sel-empty">暂无会话</div>
                    </Show>
                  </div>
                </div>
              </Show>
            </div>

            <div class="field">
              <button class="link-btn" onClick={() => setShowLogs(!showLogs())}>
                {showLogs() ? "隐藏 agent 日志" : `查看 agent 日志（${state.logs.length}）`}
              </button>
              <Show when={showLogs()}>
                <pre class="log-view">
                  <For each={state.logs.slice(-200)}>{(line) => <div>{line}</div>}</For>
                </pre>
              </Show>
            </div>
          </Show>
        </div>

        <div class="modal-foot">
          <Show
            when={props.onboarding}
            fallback={
              <>
                <button class="btn secondary" onClick={props.onClose}>
                  取消
                </button>
                <button class="btn primary" disabled={saving()} onClick={() => void save()}>
                  {saving() ? "保存中…" : "保存"}
                </button>
              </>
            }
          >
            <Show
              when={step() > 0}
              fallback={
                <>
                  <Show when={props.onBackToModeChoice}>
                    <button type="button" class="btn secondary" disabled={saving()} onClick={() => props.onBackToModeChoice?.()}>
                      返回模式选择
                    </button>
                  </Show>
                  <button class="btn primary" disabled={saving()} onClick={() => void save(() => { setStep(1); setTab("scenes"); })}>
                    {saving() ? "保存中…" : "下一步"}
                  </button>
                </>
              }
            >
              <button class="btn secondary" disabled={saving()} onClick={() => { setStep(0); setTab("lyra"); }}>
                上一步
              </button>
              <button class="btn primary" disabled={saving()} onClick={() => void save()}>
                {saving() ? "保存中…" : "完成"}
              </button>
            </Show>
          </Show>
        </div>
      </div>

      <Show when={remoteQr()}>
        {(qr) => (
          <div class="modal-backdrop remote-qr-backdrop" onClick={() => setRemoteQr(null)}>
            <div class="modal remote-qr-modal" onClick={(event) => event.stopPropagation()}>
              <div class="modal-head">
                <span>Starlink 配对</span>
                <button class="icon-btn" onClick={() => setRemoteQr(null)}>
                  <IconX size={16} />
                </button>
              </div>
              <div class="modal-body remote-qr-body">
                <img src={qr().dataUrl} alt="Starlink 手机接入二维码" />
                <span class="field-hint">手机扫码，或在另一台 Nova 的 Starlink 中输入下方长期配对码。请勿分享二维码或配对码。</span>
                <code class="remote-qr-url">{qr().url}</code>
                <Show when={qr().url.startsWith("http://")}>
                  <span class="field-hint">HTTP 未加密，仅限可信局域网或已连接的加密私网。请确认服务端已启用私网模式。</span>
                </Show>
                <code class="remote-qr-url pairing-code" aria-label="长期配对码">{qr().code}</code>
                <div class="pairing-actions">
                  <button type="button" class="btn primary small" disabled={pairingBusy()}
                    onClick={() => void copyPairing(qr().code)}>{pairingCopied() ? "已复制" : "复制配对码"}</button>
                  <button type="button" class="btn secondary small"
                    disabled={pairingBusy() || !starlinkStatus().host.connected || !starlinkStatus().host.enabled}
                    onClick={() => void openStarlinkQr(true)}>重新生成</button>
                </div>
              </div>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}
