import { useMobileDismiss } from "../starlink/mobileHistory";
import { FateHome, Shinjuku } from "./ThemeScenes";
import { effectsReady } from "../themeEffects";
import { isWebStarlinkMode } from "../starlink/env";
import { message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, deep, For, Loading, onCleanup, onSettled, Show, untrack } from "solid-js";

import { api } from "../ipc";
import { latestFireStage } from "../threadDisplay";
import { rememberPromptDraft, takePromptDraft, saveSessionDraft, takeSessionDraft } from "../promptDraft";
import {
  promptHistory,
  rememberPromptHistory,
  type PromptHistoryItem,
} from "../promptHistory";
import {
  createRoamingThread,
  createTerminalThread,
  createThread,
  createThreadOptimistic,
  sceneModel,
  enabledAgentKinds,
  ensureModelOptions,
  ensurePeerBranches,
  ensurePeerModels,
  lastUsed,
  peerBranchKey,
  modelChoices,
  openThread,
  refreshSlashCommands,
  resolveAvailableModel,
  roamingPeers,
  sendPromptTo,
  setHeadlessBrowserEnabled,
  setAutoMode,
  state,
  takePendingNewSessionSeed,
  assertBuiltinPrompt,
} from "../store";
import { takeNewSessionDelegateDraft, ensureDelegateSnapshot } from "../orchestrator";
import { mountSessionShortcuts } from "../sessionShortcuts";
import { isPasteFilePathsShortcut, resolveClipboardFilePaths } from "../pasteFilePaths";
import { isSupportedAgentKind, type AgentKind, type Peer } from "../types";
import { resolveSimpleModeTarget } from "../simpleMode";
import { agentLabel, isScratch, threadBadgeInfo } from "../utils";
import { SteinsArt, SteinsIntro } from "./SteinsHome";
import { HomeThemePicker } from "./ThemePicker";
import { StarAtlasIntro, StarAtlasView } from "./StarAtlas";
import { getThemeMeta, isFateTheme, isSteinsTheme, isConanTheme, isGujianTheme, isNanyuanTheme, isNyankoTheme, isZhaolieTheme } from "../themes";
import { ModelPicker, stepModelEffort } from "./ConfigSelects";
import { AntigravityAccountPicker } from "./AntigravityAccountPicker";
import { AntigravityQuotaBadge } from "./AntigravityQuotaBadge";
import { CodexQuotaBadge } from "./CodexQuotaBadge";
import { isTouchDevice } from "../responsive";
import {
  IconAntigravity,
  IconClue,
  IconFile,
  IconFolder,
  IconLogo,
  IconLyra,
  IconPaperclip,
  IconSend,
  IconTerminalKind,
  IconX,
} from "./icons";
import { createImageAttachments, ImageAttachmentStrip } from "./ImageAttachmentStrip";
import { watchAltWheel } from "../modelEfforts";
import { createNoteFlow } from "./NoteFlow";
import { ProjectPicker } from "./ProjectPicker";
import { SessionDelegateBar } from "./SessionDelegateBar";
import { fitSlashMenuHeight } from "./slashMenuLayout";
import { getSlashSuggestions, type SlashSuggestion } from "./slashSuggestions";
import { resizeTextareaWithoutCollapse } from "../textareaAutoResize";
import { TypewriterText } from "./TypewriterText";


const LAST_NEW_THREAD_PROJECT_KEY = "fd:lastNewThreadProject";
const AUTO_MODE_KEY = "fd:newThreadAutoMode";

/** 开关图标：斜切轨道 + 语义小图标；开启态由 `input:checked ~` 在 CSS 里换色并推动滑块 */
function SwitchGlyph(props: { mark: "auto" | "browser" }) {
  return (
    <>
      <svg class="switch-glyph" width="22" height="13" viewBox="0 0 22 13" aria-hidden="true">
        <g transform="skewX(-13)">
          <rect class="switch-track" x="3.4" y="1" width="17.5" height="11" rx="1.2" />
          <rect class="switch-thumb" x="4.4" y="2.6" width="5" height="7.8" rx="0.8" />
        </g>
      </svg>
      <Show
        when={props.mark === "auto"}
        fallback={
          <svg class="switch-mark" width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
            <rect x="1.6" y="2.4" width="8.8" height="7.2" rx="1" />
            <path d="M1.6 5.2h8.8" />
          </svg>
        }
      >
        <svg class="switch-mark" width="12" height="12" viewBox="0 0 12 12" fill="currentColor" aria-hidden="true">
          <path d="M7.4 1.2 2.4 7h3.3l-1.4 3.8L9.6 4.6H6.3z" />
        </svg>
      </Show>
    </>
  );
}

/** codex 风格草稿首页：输入任务 + 选择项目/模型/模式，回车即开干 */
export function HomeView() {
  const sessionSeed = untrack(takePendingNewSessionSeed);
  const initialDraft = takeSessionDraft(null);
  const [text, setText] = createSignal(initialDraft?.text ?? "");
  const [quote, setQuote] = createSignal(sessionSeed?.quote ?? "");
  const [cursor, setCursor] = createSignal(0);
  const [slashStart, setSlashStart] = createSignal<number | null>(null);
  const [activeSlashIndex, setActiveSlashIndex] = createSignal(0);
  const attach = createImageAttachments({ enableFileDrop: true });
  onSettled(() => { attach.set(initialDraft?.images ?? []); });
  const noteFlow = createNoteFlow();
  const [cwd, setCwd] = createSignal(
    sessionSeed && !sessionSeed.roam ? sessionSeed.cwd : "",
  );
  const [agentKind, setAgentKind] = createSignal<AgentKind>(
    sessionSeed?.agentKind ?? lastUsed.agentKind(),
  );
  // 默认沿用上一次使用的模型；模式固定 Build（Plan 仅由 /plan 启动）。
  const [model, setModel] = createSignal(sessionSeed?.model ?? lastUsed.model(untrack(agentKind)));
  const [mode, setMode] = createSignal("build");
  const [busy, setBusy] = createSignal(false);
  const [terminalMenuId, setTerminalMenuId] = createSignal<string | undefined>(
    sessionSeed && !sessionSeed.roam ? sessionSeed.terminalMenuId : undefined,
  );
  const simpleMode = () => !!state.settings?.simpleMode;
  // 自动模式：按提示词自动选择项目目录与场景模型；场景模型配置只在此模式下用于新会话。
  // 真相源是 settings.json（跨机同步）；settings 未就绪时先用本机缓存避免首帧闪烁。
  const auto = () => state.settings ? Boolean(state.settings.autoMode) : localStorage.getItem(AUTO_MODE_KEY) === "1";
  const toggleAuto = (on: boolean) => {
    if (on) setTerminalMenuId(undefined);
    setAutoMode(on);
  };
  const [roam, setRoam] = createSignal<{ peer: Peer; folder: string } | null>(null);
  const terminalTargetId = () => !simpleMode() && !auto() && !roam() ? terminalMenuId() : undefined;
  const terminalMenus = createMemo(() => (state.settings?.terminalMenuItems ?? []).filter((item) => item.name.trim()));
  const terminalPreset = () => terminalMenus().find((item) => item.id === terminalTargetId());
  const effectiveRoaming = () => !simpleMode() && !auto() && !!roam();
  const supportsSessionDelegate = () =>
    !effectiveRoaming() &&
    (terminalTargetId() === undefined ||
      terminalPreset()?.mode === "antigravity" ||
      terminalPreset()?.mode === "codex");
  // worktree：在独立 git worktree（分支 + 工作目录）中执行，不干扰主工作区正在进行的任务。
  // 通过 Alt+Enter 或工具条按钮弹窗填分支名后创建（不占用输入行空间）。
  const [cwdIsRepo, setCwdIsRepo] = createSignal(false);
  const [showWorktreeDialog, setShowWorktreeDialog] = createSignal(false);
  const [wtBranchDraft, setWtBranchDraft] = createSignal("");
  // 「基于分支」可搜索下拉：branchQuery 既是搜索词也是最终 base 值（空=对应仓库当前 HEAD）
  const [branchList, setBranchList] = createSignal<{ current: string; branches: string[] } | null>(
    null,
  );
  const [branchQuery, setBranchQuery] = createSignal("");
  const [branchOpen, setBranchOpen] = createSignal(false);
  // 仅当用户真正键入时才按关键字过滤；预填/选中的分支名不应把列表过滤到只剩自己
  const [branchFiltering, setBranchFiltering] = createSignal(false);
  let wtBranchRef: HTMLInputElement | undefined;
  // 漫游首次同步时优先保留从当前会话继承的模型。
  let preferSeedModelOnRoamSync = !!sessionSeed?.roam && !!sessionSeed.model;
  let lastRoamModelSyncKey = "";
  let scratchLoading = false;
  let submittingPrompt = false;
  let disposed = false;
  let textareaRef: HTMLTextAreaElement | undefined;
  let slashMenuRef: HTMLDivElement | undefined;
  let historyMenuRef: HTMLDivElement | undefined;

  onSettled(() => {
    // 后端指挥快照可能晚于首次渲染到达；加载完成后由 SessionDelegateBar 的响应式 config 自动刷新继承草稿。
    void ensureDelegateSnapshot();
  });

  const resizeState = { measuredLength: 0 };
  const resizeInput = (force = false) => {
    if (!textareaRef) return;
    resizeTextareaWithoutCollapse(textareaRef, resizeState, { force, maxHeight: 220 });
  };

  createEffect(text, () => queueMicrotask(() => resizeInput()));

  const updateSlashState = (el = textareaRef, allowOpen = false) => {
    if (!el) return;
    const value = el.value;
    const pos = el.selectionStart ?? value.length;
    setCursor(pos);
    if (slashStart() === null && !allowOpen) {
      setSlashStart(null);
      return;
    }
    const prefix = value.slice(0, pos);
    const start = Math.max(prefix.lastIndexOf(" "), prefix.lastIndexOf("\n"), prefix.lastIndexOf("\t")) + 1;
    const token = prefix.slice(start);
    setSlashStart(token.startsWith("/") ? start : null);
  };

  const slashQuery = createMemo(() => {
    if (terminalTargetId() !== undefined) return null;
    const start = slashStart();
    if (start === null) return null;
    return text().slice(start + 1, cursor()).toLowerCase();
  });

  const slashSuggestions = createMemo(() => {
    const query = slashQuery();
    if (query === null) return [];
    return getSlashSuggestions(agentKind(), state.slashCommands[agentKind()], query);
  });
  const [historyOpen, setHistoryOpen] = createSignal(false);
  useMobileDismiss(() => slashQuery() !== null, () => setSlashStart(null), "content");
  useMobileDismiss(historyOpen, () => setHistoryOpen(false), "content");
  const [activeHistoryIndex, setActiveHistoryIndex] = createSignal(0);

  createEffect(() => [promptHistory().length, activeHistoryIndex(), historyOpen()] as const, ([count, index, open]) => {
    if (index >= count) setActiveHistoryIndex(Math.max(0, count - 1));
    if (count === 0 && open) setHistoryOpen(false);
  });

  createEffect(activeHistoryIndex, () => {
    historyMenuRef
      ?.querySelector(".prompt-history-item.active")
      ?.scrollIntoView({ block: "nearest" });
  });

  // 首页历史菜单与 slash 菜单一样向上展开，并限制在输入框上方的空间内。
  createEffect(() => {
    if (!historyOpen()) return false;
    void promptHistory().length;
    return true;
  }, open => {
    if (!open) return;
    const sync = () => fitSlashMenuHeight(historyMenuRef, { maxHeight: 300 });
    const frame = requestAnimationFrame(sync);
    const host = textareaRef?.closest(".composer, .home-composer");
    const ro = host instanceof HTMLElement ? new ResizeObserver(sync) : undefined;
    if (host instanceof HTMLElement) ro?.observe(host);
    window.addEventListener("resize", sync);
    return () => {
      cancelAnimationFrame(frame);
      ro?.disconnect();
      window.removeEventListener("resize", sync);
    };
  });

  createEffect(() => [slashSuggestions().length, activeSlashIndex()] as const, ([count, index]) => {
    if (index >= count) setActiveSlashIndex(Math.max(0, count - 1));
  });

  createEffect(activeSlashIndex, () => {
    slashMenuRef
      ?.querySelector(".slash-item.active")
      ?.scrollIntoView({ block: "nearest" });
  });

  // Slash menu opens upward; clamp height to space above the composer.
  createEffect(() => {
    if (slashQuery() === null) return false;
    void slashSuggestions().length;
    return true;
  }, open => {
    if (!open) return;
    const sync = () => fitSlashMenuHeight(slashMenuRef);
    const frame = requestAnimationFrame(sync);
    const host = textareaRef?.closest(".composer, .home-composer");
    const ro = host instanceof HTMLElement ? new ResizeObserver(sync) : undefined;
    if (host instanceof HTMLElement) ro?.observe(host);
    window.addEventListener("resize", sync);
    return () => {
      cancelAnimationFrame(frame);
      ro?.disconnect();
      window.removeEventListener("resize", sync);
    };
  });

  const pickModel = (v: string) => {
    setModel(v);
    lastUsed.setModel(agentKind(), v);
  };
  const pickModelAgent = (next: AgentKind) => {
    if (next === agentKind()) return;
    const nextModel = resolveAvailableModel(next, lastUsed.model(next));
    setAgentKind(next);
    setModel(nextModel);
    setMode("build");
    if (!usesPeerModels()) {
      void ensureModelOptions(next);
      void refreshSlashCommands(next);
    }
  };
  // 模型选择一次性提交「后端 + 模型」：跨后端时切后端，同后端时仅换模型
  const pickModelCombined = (next: AgentKind, m: string) => {
    setTerminalMenuId(undefined);
    if (next === agentKind()) {
      pickModel(m);
      return;
    }
    setAgentKind(next);
    setMode("build");
    if (!usesPeerModels()) {
      void ensureModelOptions(next);
      void refreshSlashCommands(next);
    }
    setModel(m);
  };

  // ===== 漫游：用对端（host）的模型列表，而不是本机的（本机模型对方可能没有）=====
  const roaming = () => !!roam();
  const usesPeerModels = () => roaming();
  createEffect(() => !auto() && !roaming() && terminalTargetId() === undefined && !showWorktreeDialog() && state.settings?.antigravityEnabled && agentKind() === "antigravity" ? cwd() : "", dir => {
    if (!dir) return;
    const timer = window.setTimeout(() => void api.warmAntigravityDraft(dir).catch(() => {}), 250);
    return () => window.clearTimeout(timer);
  });
  const roamPeerToken = () => roam()?.peer.token ?? null;
  const peerModels = () => {
    const t = roamPeerToken();
    return t ? state.peerModels[t] : undefined;
  };
  // 对端模型列表就绪（非漫游恒真）；未就绪时选择器显示「加载对方模型…」
  const peerReady = () => !usesPeerModels() || !!peerModels();
  // ConfigSelects 的后端列表：漫游用对端已启用的后端，否则本机已启用的
  const configAgentKinds = () =>
    usesPeerModels() ? (peerModels()?.backends ?? []).filter(isSupportedAgentKind) : enabledAgentKinds();
  // 模型选项来源：漫游取对端列表（缺失返回 null → 空列表），否则用本机全局
  const peerModelSource = (k: AgentKind) => peerModels()?.options[k] ?? null;
  // 新会话页：按住 Alt 滚动滚轮按档调所选模型的思考强度。
  onSettled(() => watchAltWheel(delta => {
    if (simpleMode() || terminalTargetId() !== undefined) return;
    const source = usesPeerModels() ? peerModelSource(agentKind()) : undefined;
    const current = model() || resolveAvailableModel(agentKind(), "", source);
    const next = stepModelEffort(agentKind(), current, delta, source);
    if (next) pickModel(next);
  }));
  // 空值才落到可用项；已有选择即使模型列表尚未就绪也保留。
  createEffect(() => {
    if (usesPeerModels()) return;
    const choices = modelChoices(agentKind());
    if (choices.length === 0) return;
    const current = model();
    const resolved = resolveAvailableModel(agentKind(), current);
    return resolved !== current ? resolved : undefined;
  }, resolved => { if (resolved !== undefined) setModel(resolved); });

  // 漫游：拉取对端模型；到达后采用对端当前模型，并把后端/模式收敛到可用项。
  // 只在切换对端或对端配置确实变化时同步，避免覆盖用户随后在选择器里的手动选择。
  createEffect(() => {
    const t = roamPeerToken();
    const pm = t ? state.peerModels[t] : undefined;
    return { t, pm: pm ? deep(pm) : undefined, kind: agentKind(), selected: model() };
  }, ({ t, pm, kind, selected }) => {
    if (!t) {
      lastRoamModelSyncKey = "";
      return;
    }
    ensurePeerModels(t);
    if (!pm || !isSupportedAgentKind(kind)) return;
    const backends = pm.backends.filter(isSupportedAgentKind);
    const backend = backends.find((candidate) => candidate === kind) ?? backends[0];
    if (!backend) return;
    if (backend !== kind) setAgentKind(backend);

    const source = pm.options[backend] ?? null;
    const models = modelChoices(backend, source);
    const syncKey = `${t}\n${JSON.stringify(pm)}`;
    if (syncKey !== lastRoamModelSyncKey) {
      lastRoamModelSyncKey = syncKey;
      const remoteModel = source?.configOptions?.find((option) => option.id === "model")
        ?.currentValue;
      let nextModel = models.find((item) => item.value)?.value ?? models[0]?.value ?? "";
      if (
        preferSeedModelOnRoamSync &&
        selected &&
        models.some((item) => item.value === selected)
      ) {
        nextModel = selected;
        preferSeedModelOnRoamSync = false;
      } else if (remoteModel && models.some((item) => item.value === remoteModel)) {
        nextModel = remoteModel;
      }
      setModel(nextModel);
    } else if (!models.some((item) => item.value === selected)) {
      setModel(models.find((item) => item.value)?.value ?? models[0]?.value ?? "");
    }
    setMode("build");
  });

  // 只加载当前后端；其他后端在用户打开模型选择器时按需加载。
  createEffect(() => usesPeerModels() ? null : agentKind(), kind => {
    if (kind) void ensureModelOptions(kind);
  });

  // worktree 是否可用：漫游（对方仓库交给 host 校验）或本地当前目录是 git 仓库
  const worktreeAvailable = () => roaming() || cwdIsRepo();

  // 本地会话：判断当前目录是否 git 仓库（决定 worktree 开关可用性）。
  // 漫游目录在对方机器上，无法本地判断，统一按可用处理、交由 host 校验。
  createEffect(() => [cwd(), usesPeerModels()] as const, ([dir, peer]) => {
    if (peer || !dir) {
      setCwdIsRepo(false);
      return;
    }
    let stale = false;
    void api.isGitRepo(dir).then((ok) => {
      if (!stale) setCwdIsRepo(ok);
    });
    return () => { stale = true; };
  });

  const selectProject = (p: string) => {
    setRoam(null); // 选了本地项目就退出漫游
    setCwd(p);
    if (isScratch(p)) localStorage.removeItem(LAST_NEW_THREAD_PROJECT_KEY);
    else localStorage.setItem(LAST_NEW_THREAD_PROJECT_KEY, p);
  };

  const insertShortcutText = (snippet: string, mayFocus: boolean): boolean => {
    if (!textareaRef) return false;
    const focused = document.activeElement === textareaRef;
    // 焦点不在输入框：允许全局触发时先聚焦并追加到末尾；否则忽略（如其它输入框里的无修饰键输入）。
    if (!focused && !mayFocus) return false;
    const start = focused ? (textareaRef.selectionStart ?? text().length) : text().length;
    const end = focused ? (textareaRef.selectionEnd ?? start) : text().length;
    const next = `${text().slice(0, start)}${snippet}${text().slice(end)}`;
    const nextCursor = start + snippet.length;
    setText(next);
    setCursor(nextCursor);
    queueMicrotask(() => {
      if (!textareaRef) return;
      textareaRef.focus();
      textareaRef.setSelectionRange(nextCursor, nextCursor);
      updateSlashState(textareaRef, true);
      resizeInput();
    });
    return true;
  };

  mountSessionShortcuts({
    allowedActions: ["selectProject", "selectModel", "insertText"],
    onInsertText: insertShortcutText,
    onSelectProject: (path, roam) => {
      if (simpleMode()) return;
      if (roam) {
        const peer = state.peers.find((item) => item.token === roam.peerToken);
        if (!peer?.online) {
          void message(`队友不在线，无法漫游：${peer?.name ?? "未知队友"}`, { kind: "error" });
          return;
        }
        if (!peer.folders.some((folder) => folder.path === roam.folder)) {
          void message(`对方未共享该目录：${roam.folder}`, { kind: "error" });
          return;
        }
        setTerminalMenuId(undefined);
        setRoam({ peer, folder: roam.folder });
        ensurePeerModels(peer.token, true);
        return;
      }
      void (async () => {
        try {
          if (!(await api.directoryExists(path))) {
            void message(`项目目录不存在：${path}`, { kind: "error" });
            return;
          }
        } catch {
          // 目录校验不可用时仍尝试切换。
        }
        selectProject(path);
      })();
    },
    onSelectModel: (next, m) => {
      if (simpleMode()) return;
      pickModelCombined(next, m);
    },
  });

  const ensureScratchProject = () => {
    if (cwd() || scratchLoading) return;
    scratchLoading = true;
    void api.scratchDir().then((dir) => {
      if (!cwd()) selectProject(dir);
    }).finally(() => {
      scratchLoading = false;
    });
  };

  const restoreLastProject = async () => {
    const remembered = localStorage.getItem(LAST_NEW_THREAD_PROJECT_KEY)?.trim();
    if (remembered) {
      try {
        if (await api.directoryExists(remembered)) {
          selectProject(remembered);
          return;
        }
      } catch {
        // 目录校验不可用时按“不存在”处理，避免新会话卡在无效路径。
      }
      localStorage.removeItem(LAST_NEW_THREAD_PROJECT_KEY);
    }
    ensureScratchProject();
  };

  onSettled(() => {
    if (simpleMode()) return;
    if (!sessionSeed) {
      void restoreLastProject();
      return;
    }
    if (sessionSeed.roam) {
      const peer = state.peers.find((item) => item.token === sessionSeed.roam!.peerToken);
      if (
        peer?.online &&
        peer.folders.some((folder) => folder.path === sessionSeed.roam!.folder)
      ) {
        setRoam({ peer, folder: sessionSeed.roam.folder });
        ensurePeerModels(peer.token, true);
        return;
      }
      void restoreLastProject();
      return;
    }
    if (sessionSeed.freshScratch) {
      // 源会话在临时目录里：不复用它的目录，直接开一个新的临时目录。
      ensureScratchProject();
      return;
    }
    if (sessionSeed.cwd) selectProject(sessionSeed.cwd);
    else void restoreLastProject();
  });
  // 快捷键/侧栏「新会话」后聚焦首页输入框（含已在首页、组件未重挂载的情况）。
  createEffect(() => state.homeComposerFocusAt, at => {
    if (at <= 0) return;
    const seed = untrack(takePendingNewSessionSeed);
    if (seed && !seed.roam && seed.cwd) {
      setRoam(null);
      setCwd(seed.cwd);
    }
    if (seed && !seed.roam && seed.terminalMenuId !== undefined) {
      setTerminalMenuId(seed.terminalMenuId);
      setSlashStart(null);
    }
    if (seed?.quote) setQuote(seed.quote);
    queueMicrotask(() => textareaRef?.focus());
  });
  onCleanup(() => {
    disposed = true;
    if (!submittingPrompt) {
      saveSessionDraft(null, text(), attach.images());
      rememberPromptDraft(text(), attach.images());
    }
  });

  const onInput = (e: InputEvent) => {
    const el = e.currentTarget as HTMLTextAreaElement;
    const typedSlash = e.inputType === "insertText" && e.data === "/";
    const trackingSlash = slashStart() !== null;
    setText(el.value);
    if (historyOpen()) setHistoryOpen(false);
    noteFlow.bump();
    if (typedSlash && terminalTargetId() === undefined) void refreshSlashCommands(agentKind());
    updateSlashState(el, typedSlash || trackingSlash);
  };

  const composerPlaceholder = () => {
    if (isTouchDevice()) {
      if (auto()) return "描述任务，自动选择项目与模型";
      if (!simpleMode() && !cwd() && !roam()) return "先选择一个项目目录…";
      if (terminalTargetId() !== undefined) return "输入内容，点发送打开终端";
      const target = roam();
      return target ? `描述任务，将在 ${target.peer.name} 的机器上执行` : "描述任务，回车换行";
    }
    if (simpleMode()) return "描述任务，Enter 发送 · Shift+Enter 换行";
    if (auto()) return "描述任务，自动选择项目与模型（Enter 发送 · Ctrl+Enter 临时会话）";
    if (terminalTargetId() !== undefined) return cwd()
      ? `输入内容，Enter 打开${terminalPreset()?.name.trim() || "终端"}，Shift+Enter 换行`
      : "先选择打开终端的项目目录…";
    const wt = worktreeAvailable() ? " · Alt+Enter 在 worktree 执行" : "";
    const target = roam();
    if (target) return `描述任务，将在 ${target.peer.name} 的机器上执行（Enter 发送${wt}）`;
    if (cwd()) return `描述任务，Enter 发送 · Ctrl+Enter 临时会话${wt}`;
    return "先选择一个项目目录…";
  };

  const submit = async (
    opts: { ephemeral?: boolean; worktree?: boolean; branch?: string; base?: string } = {},
  ) => {
    const rawText = text();
    const t = rawText.trim();
    const quoted = quote().trim();
    const prompt = quoted ? `<nova_quote>\n${quoted}\n</nova_quote>\n\n${t}` : t;
    const images = attach.images();
    const terminalId = terminalTargetId();
    const simple = simpleMode();
    const autoMode = !simple && auto();
    const target = simple || autoMode ? null : roam();
    if (
      (!t && images.length === 0) ||
      busy() ||
      (!cwd() && !target && !autoMode && !simple) ||
      (!simple && !peerReady()) ||
      (!simple && usesPeerModels() && configAgentKinds().length === 0)
    ) return;
    const wtOn = terminalId === undefined && !simple && !autoMode && opts.worktree === true && worktreeAvailable();
    const branch = opts.branch?.trim() ?? "";
    const base = wtOn ? opts.base?.trim() ?? "" : "";
    if (wtOn && !branch && !base) return; // 新分支名与基于分支至少填一个（留空分支名 = 直接用所选分支）
    submittingPrompt = true;
    rememberPromptHistory(t, images);
    setBusy(true);
    try {
      if (terminalId !== undefined) {
        const preset = terminalPreset();
        if (!preset) throw new Error("所选终端菜单已移除，请重新选择");
        const delegateDraft =
          preset.mode === "antigravity" || preset.mode === "codex"
            ? takeNewSessionDelegateDraft()
            : null;
        await createTerminalThread(
          cwd(),
          preset,
          { text: quoted ? prompt : rawText, images },
          delegateDraft,
        );
      } else if (simple) {
        const targetModel = resolveSimpleModeTarget(state.modelOptions.lyra?.serverSceneModels);
        const scratch = await api.scratchDir();
        const delegateDraft = takeNewSessionDelegateDraft();
        createThreadOptimistic(
          scratch,
          targetModel.agentKind,
          targetModel.model,
          "build",
          "",
          prompt,
          images,
          opts.ephemeral ?? false,
          "",
          delegateDraft,
        );
      } else if (!autoMode && !isSupportedAgentKind(agentKind())) {
        throw new Error("此后端已移除，请先选择其他后端后再发送");
      } else if (autoMode) {
        // 直接以轻量化场景模型开局：由它判断是否把整块工作按场景转交，并选择项目目录。
        const { agentKind: autoKind, model: autoModel } = sceneModel("lightweight");
        const scratch = await api.scratchDir();
        const delegateDraft = takeNewSessionDelegateDraft();
        createThreadOptimistic(
          scratch,
          autoKind,
          autoModel,
          mode(),
          "",
          prompt,
          images,
          opts.ephemeral ?? false,
          "lightweight",
          delegateDraft,
        );
      } else if (target) {
        const roamingId = await createRoamingThread(
          target.peer,
          target.folder,
          agentKind(),
          model(),
          mode(),
          prompt,
          wtOn,
          branch,
          base,
        );
        await sendPromptTo(roamingId, prompt, images);
      } else if (wtOn) {
        // 先校验 /fire，避免建完 worktree 才因语法错误失败。
        assertBuiltinPrompt(t, images);
        const delegateDraft = takeNewSessionDelegateDraft();
        await createThread(
          cwd(),
          agentKind(),
          model(),
          mode(),
          "",
          opts.ephemeral ?? false,
          true,
          branch,
          base,
          { text: prompt, images },
          delegateDraft,
        );
      } else {
        const ephemeral = opts.ephemeral ?? false;
        // 乐观进入聊天页：消息立即上屏，后台建会话并补发，失败回退。
        if (!ephemeral) lastUsed.setModel(agentKind(), model());
        const delegateDraft = takeNewSessionDelegateDraft();
        createThreadOptimistic(
          cwd(),
          agentKind(),
          model(),
          mode(),
          "",
          prompt,
          images,
          ephemeral,
          "",
          delegateDraft,
        );
      }
      setText("");
      setQuote("");
      setSlashStart(null);
      setRoam(null);
      attach.clear();
      resizeState.measuredLength = 0;
      if (textareaRef) textareaRef.style.height = "";
      submittingPrompt = false;
    } catch (error) {
      submittingPrompt = false;
      if (disposed && terminalId !== undefined) rememberPromptDraft(rawText, images);
      await message(String(error), { kind: "error" });
    } finally {
      setBusy(false);
    }
  };

  // 「基于分支」下拉：按搜索词过滤 + 标出当前分支
  const branchCurrent = () => branchList()?.current ?? "";
  const filteredBranches = () => {
    const list = branchList()?.branches ?? [];
    if (!branchFiltering()) return list; // 未主动搜索：展示全部分支
    const q = branchQuery().trim().toLowerCase();
    if (!q) return list;
    return list.filter((b) => b.toLowerCase().includes(q));
  };

  // 漫游：对方分支列表异步回传后填充（未手动改过搜索框时预填对方当前分支）
  createEffect(() => {
    if (!showWorktreeDialog() || !roaming()) return;
    const target = roam();
    return target ? state.peerBranches[peerBranchKey(target.peer.token, target.folder)] : undefined;
  }, data => {
    if (data) {
      setBranchList(data);
      if (!branchQuery().trim()) setBranchQuery(data.current || "");
    }
  });

  // worktree 弹窗：Alt+Enter 触发，填「新分支名 + 基于分支」后创建 worktree 会话
  const openWorktreeDialog = () => {
    if (!worktreeAvailable()) {
      void message(
        roaming() ? "漫游目标不可用。" : "当前目录不是 git 仓库，无法在 worktree 中执行。",
        { kind: "info" },
      );
      return;
    }
    if (!text().trim() && attach.images().length === 0) {
      void message("请先在输入框描述任务，再用 worktree 执行。", { kind: "info" });
      return;
    }
    setWtBranchDraft("");
    setBranchQuery("");
    setBranchOpen(false);
    setBranchFiltering(false);
    setBranchList(null);
    setShowWorktreeDialog(true);
    queueMicrotask(() => wtBranchRef?.focus());
    // 加载「基于分支」候选：本地直接列，漫游向对方请求
    const target = roam();
    if (roaming() && target) {
      const cached = state.peerBranches[peerBranchKey(target.peer.token, target.folder)];
      if (cached) {
        setBranchList(cached);
        setBranchQuery(cached.current || "");
      }
      ensurePeerBranches(target.peer.token, target.folder);
    } else {
      const dir = cwd();
      void api
        .listBranches(dir)
        .then((data) => {
          if (!showWorktreeDialog()) return;
          setBranchList(data);
          if (!branchQuery().trim()) setBranchQuery(data.current || "");
        })
        .catch(() => {});
    }
  };
  const confirmWorktree = () => {
    const branch = wtBranchDraft().trim();
    const base = branchQuery().trim();
    // 新分支名可留空 = 不建新分支，直接把「基于分支」所选分支检出到 worktree
    if ((!branch && !base) || busy()) return;
    setShowWorktreeDialog(false);
    // 预检失败要让用户看到（典型：留空分支名但所选分支已被主工作区检出）
    void submit({ worktree: true, branch, base }).catch(
      (e) => void message(String(e), { kind: "error" }),
    );
  };

  const insertSlashSuggestion = (item: SlashSuggestion) => {
    const start = slashStart();
    if (start === null) return;
    const pos = cursor();
    const insert = item.insertText.endsWith(" ") ? item.insertText : `${item.insertText} `;
    const next = `${text().slice(0, start)}${insert}${text().slice(pos)}`;
    const nextCursor = start + insert.length;
    setText(next);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const insertHistoryItem = (item: PromptHistoryItem) => {
    const nextCursor = item.text.length;
    setText(item.text);
    attach.set(item.images ?? []);
    setHistoryOpen(false);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const restoreDraft = () => {
    const draft = takePromptDraft();
    if (!draft) return false;
    const nextCursor = draft.text.length;
    setText(draft.text);
    attach.set(draft.images);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
    return true;
  };

  let pasteAsPaths = false;
  let pastePathsSeq = 0;
  const insertClipboardFilePaths = (data?: DataTransfer | null) => {
    const seq = ++pastePathsSeq;
    void resolveClipboardFilePaths(data).then((paths) => {
      if (seq !== pastePathsSeq || paths.length === 0) return;
      insertShortcutText(paths.join("\n"), true);
    });
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (isPasteFilePathsShortcut(e)) {
      e.preventDefault();
      e.stopPropagation();
      pasteAsPaths = true;
      insertClipboardFilePaths();
      queueMicrotask(() => {
        pasteAsPaths = false;
      });
      return;
    }
    const suggestions = slashSuggestions();
    const history = promptHistory();
    if (historyOpen() && history.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveHistoryIndex((i) => (i + 1) % history.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveHistoryIndex((i) => (i - 1 + history.length) % history.length);
        return;
      }
      if (
        e.key === "Tab" ||
        (e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.isComposing)
      ) {
        e.preventDefault();
        insertHistoryItem(history[activeHistoryIndex()] ?? history[0]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setHistoryOpen(false);
        return;
      }
    }
    if (slashQuery() !== null && suggestions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i + 1) % suggestions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i - 1 + suggestions.length) % suggestions.length);
        return;
      }
      if (
        e.key === "Tab" ||
        (e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.isComposing)
      ) {
        e.preventDefault();
        insertSlashSuggestion(suggestions[activeSlashIndex()] ?? suggestions[0]);
        return;
      }
    }
    if (e.key === "Escape" && slashQuery() !== null) {
      e.preventDefault();
      setSlashStart(null);
      return;
    }

    if (e.key === "ArrowUp" && !text().trim() && attach.images().length === 0 && history.length > 0) {
      e.preventDefault();
      setSlashStart(null);
      setActiveHistoryIndex(0);
      setHistoryOpen(true);
      return;
    }
    if (
      e.key === "ArrowDown" &&
      !text().trim() &&
      attach.images().length === 0 &&
      restoreDraft()
    ) {
      e.preventDefault();
      return;
    }
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      if (isTouchDevice() && !e.ctrlKey && !e.metaKey) return;
      e.preventDefault();
      // Alt+Enter：在 git worktree 中执行（弹窗填分支名）
      if (e.altKey && !simpleMode()) {
        if (terminalTargetId() === undefined) openWorktreeDialog();
        return;
      }
      // Ctrl/Cmd+Enter：创建临时会话，程序关闭时自动删除
      void submit({ ephemeral: e.ctrlKey || e.metaKey });
    }
  };

  // 旧版本训练记录继续隔离，不进入首页最近会话。
  const recent = createMemo(() =>
    state.threads.filter((t) => !t.experienceThread && !t.employeeThread).slice(0, 6),
  );

  return (
    <main class="home">
      <Show when={state.theme === "ink-dark"}><StarAtlasView /></Show>
      <Show when={effectsReady() && isSteinsTheme(state.theme)}><SteinsArt /></Show>
      <Show when={effectsReady() && isFateTheme(state.theme)}><Loading><FateHome hasRecent={recent().length > 0} /></Loading></Show>
      <div class="home-center">
        <Show when={effectsReady() && state.theme === "shinjuku"}>
          <Loading><Shinjuku
            agentKind={terminalPreset()?.mode ?? agentKind()}
            model={terminalPreset()?.model ?? model()}
            peer={effectiveRoaming() ? roamPeerToken() : undefined}
            automatic={auto()}
          /></Loading>
        </Show>
        <Show when={state.theme === "ink-dark"}><StarAtlasIntro /></Show>
        <Show when={state.theme !== "ink-dark" && !isFateTheme(state.theme) && state.theme !== "shinjuku"}>
        <header class="home-intro">
          <Show when={!isSteinsTheme(state.theme)} fallback={<SteinsIntro />}>
            <div class="home-theme-row">
              <div class="home-eyebrow">
                <IconLogo size={24} class="home-logo" />
                <span>NOVA WORKSPACE</span>
                <span class="home-eyebrow-sep" aria-hidden="true" />
                <span class="home-eyebrow-mode">
                  {getThemeMeta(state.theme).eyebrow}
                </span>
              </div>
              <HomeThemePicker />
            </div>
            <h1 class="home-title">
              <Show
                when={isZhaolieTheme(state.theme)}
                fallback={
                  state.theme === "kid-dark"
                    ? "月下の奇術師。"
                    : state.theme === "haibara-light"
                      ? "雪霁初晴，微光可栖。"
                      : state.theme === "nyanko-light"
                        ? "此间温柔，皆可相守。"
                        : state.theme === "nyanko-dark"
                          ? "契约既立，护君周全。"
                          : isNanyuanTheme(state.theme)
                            ? "杜南明月，遗爱长存。"
                            : isGujianTheme(state.theme)
                              ? "微时故剑，不以新易。"
                              : "让想法，从这里开始。"
                }
              >
                <span class="home-title-zhaolie-a">其德昭昭，</span>
                <span class="home-title-zhaolie-b">其志烈烈。</span>
              </Show>
            </h1>
            <Show
              when={isConanTheme(state.theme)}
              fallback={
                <Show
                  when={isNyankoTheme(state.theme)}
                  fallback={
                    <Show
                      when={isZhaolieTheme(state.theme)}
                      fallback={
                        <Show
                          when={isNanyuanTheme(state.theme)}
                          fallback={
                            <Show
                              when={isGujianTheme(state.theme)}
                              fallback={
                                <p class="home-description">
                                  {simpleMode()
                                    ? "描述任务，和 Nova 一起把想法变成现实。"
                                    : "选择项目，描述任务，和 Nova 一起把想法变成现实。"}
                                </p>
                              }
                            >
                              <p class="home-description home-description-gujian">
                                「上乃诏求微时故剑，大臣知指，白立许婕妤为皇后。」
                                <span class="home-description-cite">——《汉书·外戚传》</span>
                              </p>
                            </Show>
                          }
                        >
                          <p class="home-description home-description-gujian">
                            「葬杜南，是为杜陵南园。」宣帝痛悼微时发妻许平君，追谥恭哀，终身不负。
                            <span class="home-description-cite">——《汉书·外戚传》</span>
                          </p>
                        </Show>
                      }
                    >
                      <p class="home-description home-description-gujian">
                        「先主之弘毅宽厚，知人待士，盖有高祖之风，英雄之器焉。」
                        <span class="home-description-cite">——《三国志·先主传》</span>
                      </p>
                    </Show>
                  }
                >
                  <Show
                    when={state.theme === "nyanko-dark"}
                    fallback={
                      <p class="home-description home-description-gujian">
                        「只要有想见的人，就不再是孤身一人。」
                        <span class="home-description-cite">——《夏目友人帐》</span>
                      </p>
                    }
                  >
                    <p class="home-description home-description-gujian">
                      「名字一旦写上，便是一生羁绊。待你百年之后，友人帐归我。」
                      <span class="home-description-cite">——斑 ·《夏目友人帐》</span>
                    </p>
                  </Show>
                </Show>
              }
            >
              <Show
                when={state.theme === "kid-dark"}
                fallback={
                  <p class="home-description home-description-gujian">
                    「花朵是脆弱而短暂的，即使为了抵挡风雨而用围栏围住，它也会因渴望阳光而枯萎。」
                    <span class="home-description-cite">——灰原哀 ·《名侦探柯南》</span>
                  </p>
                }
              >
                <p class="home-description home-description-gujian">
                  「怪盗は鮮やかに獲物を盗み出す創造的な芸術家だ。」
                  <span class="home-description-cite">——怪盗キッド ·《名探偵コナン》</span>
                </p>
              </Show>
            </Show>
          </Show>
        </header>
        </Show>

        <div class="home-composer-shell">
          <div
            class={["home-composer", { "is-dragging": attach.dragging() }]}
          >
          <noteFlow.Notes />
          <ImageAttachmentStrip images={attach.images()} onRemove={attach.remove} />
          <Show when={quote()}>
            <div class="clue-context-chip" title={quote()}>
              <IconClue size={13} />
              <span class="clue-context-label">会话引用</span>
              <span class="clue-context-separator" aria-hidden="true" />
              <span class="clue-context-title">{quote()}</span>
              <button
                type="button"
                aria-label="移除会话引用"
                title="移除会话引用"
                onClick={() => setQuote("")}
              >
                <IconX size={12} />
              </button>
            </div>
          </Show>
          <Show when={slashQuery() !== null}>
            <div ref={slashMenuRef} class="slash-menu">
              <div class="slash-menu-head">
                {agentLabel(agentKind())} commands
              </div>
              <Show
                when={slashSuggestions().length > 0}
                fallback={<div class="slash-empty">暂无可用项</div>}
              >
                <For each={slashSuggestions()}>
                  {(item, index) => (
                    <button
                      type="button"
                      class={{ "slash-item": true, active: index() === activeSlashIndex() }}
                      onMouseEnter={() => setActiveSlashIndex(index())}
                      onMouseDown={(e) => {
                        e.preventDefault();
                        insertSlashSuggestion(item);
                      }}
                    >
                      <span class="slash-title">{item.title}</span>
                      <span class="slash-detail">{item.detail}</span>
                      <span class="slash-kind">{item.kind}</span>
                    </button>
                  )}
                </For>
              </Show>
            </div>
          </Show>
          <Show when={historyOpen()}>
            <div ref={historyMenuRef} class="slash-menu prompt-history-menu">
              <div class="slash-menu-head">历史输入</div>
              <For each={promptHistory()}>
                {(item, index) => (
                  <button
                    type="button"
                    class={{ "prompt-history-item": true, active: index() === activeHistoryIndex() }}
                    onMouseEnter={() => setActiveHistoryIndex(index())}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      insertHistoryItem(item);
                    }}
                  >
                    <span class="prompt-history-text">{item.text}</span>
                    <Show when={item.images.length > 0}>
                      <span class="prompt-history-attach" title={`${item.images.length} 个附件`}>
                        <IconFile size={12} />
                        {item.images.length}
                      </span>
                    </Show>
                  </button>
                )}
              </For>
            </div>
          </Show>
          <div class="composer-input-wrap">
            <textarea
              ref={textareaRef}
              class="composer-input"
              placeholder={composerPlaceholder()}
              rows={3}
              value={text()}
              readonly={busy() && terminalTargetId() !== undefined}
              onInput={onInput}
              onKeyDown={onKeyDown}
              onClick={(e) => updateSlashState(e.currentTarget)}
              onKeyUp={(e) => updateSlashState(e.currentTarget)}
              onPaste={(event) => {
                const asPaths = pasteAsPaths;
                pasteAsPaths = false;
                if (asPaths) {
                  event.preventDefault();
                  insertClipboardFilePaths(event.clipboardData);
                  return;
                }
                attach.onPaste(event);
              }}
            />
          </div>
          <div class="composer-bar">
            <Show when={!simpleMode()}>
              <label class="pill composer-auto" title="以轻量化模型开局，按需把编码或剑来工作交给对应场景模型（设置 → 场景模型）">
                <input type="checkbox" role="switch" aria-label="自动模式" checked={auto()} onChange={(e) => toggleAuto(e.currentTarget.checked)} />
                <SwitchGlyph mark="auto" />
              </label>
            </Show>
            <label
              class="pill composer-auto"
              title="智能双引擎浏览器：开启后同时支持真实 Chrome 已有标签与后台无头预览（无头画面可一键「切到有头」打开真实 Chrome 并切换 AI 控制）；关闭则为纯有头模式，不启动无头进程"
            >
              <input
                type="checkbox"
                role="switch"
                aria-label="无头浏览器（双引擎智能模式）"
                checked={!!state.settings?.headlessBrowserEnabled}
                onChange={(e) => setHeadlessBrowserEnabled(e.currentTarget.checked)}
              />
              <SwitchGlyph mark="browser" />
            </label>
            <Show when={!auto() && !simpleMode()}>
            <ProjectPicker
              value={cwd()}
              onChange={selectProject}
              /* 小窗口下 pill 靠右，绝对定位的下拉会顶穿右边界；portal 模式按可用空间算 left/top。 */
              portal
              roam={roam()}
              onPickRoaming={(peer, folder) => {
                setTerminalMenuId(undefined);
                setRoam({ peer, folder });
                // 用户明确选择队友时强制刷新，不能继续依赖可能已过期的预加载缓存。
                ensurePeerModels(peer.token, true);
              }}
            />
            <Show
              when={peerReady()}
              fallback={<span class="pill roam-models-loading">模型：加载对方模型…</span>}
            >
              <ModelPicker
                agentKind={agentKind()}
                agentKinds={configAgentKinds()}
                model={model()}
                modelSource={usesPeerModels() ? peerModelSource : undefined}
                onPickModel={pickModelCombined}
                terminalMenus={usesPeerModels() ? undefined : {
                  items: terminalMenus(),
                  selectedId: terminalTargetId(),
                  onPick: (id) => {
                    setTerminalMenuId(id);
                    setSlashStart(null);
                    queueMicrotask(() => textareaRef?.focus());
                  },
                }}
                anchorTo=".home-composer"
                disabled={busy()}
                favorites
              />
              <Show when={terminalTargetId() === undefined && !usesPeerModels() && agentKind() === "antigravity" && state.settings?.antigravityEnabled}>
                <AntigravityAccountPicker />
                <AntigravityQuotaBadge model={model()} />
              </Show>
              <Show when={!usesPeerModels() && terminalPreset()?.mode === "antigravity"}>
                <AntigravityQuotaBadge
                  model={terminalPreset()?.model?.trim() || ""}
                  accountId={terminalPreset()?.agyAccountId}
                />
              </Show>
              <Show when={!usesPeerModels() && terminalPreset()?.mode === "codex"}>
                <CodexQuotaBadge accountId={terminalPreset()?.codexAccountId} />
              </Show>
            </Show>
            </Show>
            <div class="composer-actions">
              <Show when={supportsSessionDelegate()}>
                <SessionDelegateBar draftMode />
              </Show>
              <Show when={isWebStarlinkMode()}>
                <button
                  type="button"
                  class="composer-btn attach"
                  onClick={() => void attach.pickFiles()}
                  title="添加图片或文件附件"
                  aria-label="添加附件"
                >
                  <IconPaperclip size={15} />
                </button>
              </Show>
              <button
                class="composer-btn send"
                disabled={
                  (!text().trim() && attach.images().length === 0) ||
                  (!cwd() && !roam() && !auto() && !simpleMode()) ||
                  busy() ||
                  (!simpleMode() && !peerReady()) ||
                  (!simpleMode() && usesPeerModels() && configAgentKinds().length === 0)
                }
                onClick={(e) => void submit({ ephemeral: e.ctrlKey || e.metaKey })}
                title={terminalTargetId() !== undefined ? "打开终端（Enter）" : "发送（Enter）· Ctrl+Enter 临时会话"}
              >
                <IconSend size={16} />
              </button>
            </div>
          </div>
          </div>
        </div>

        <Show when={recent().length > 0}>
          <div class="recent">
            <div class="recent-label">
              <span>最近会话</span>
              <span class="recent-count">{recent().length}</span>
            </div>
            <div class="recent-grid">
            <For each={recent()}>
              {(t) => {
                const badge = () => threadBadgeInfo(t);
                return (
                <button
                  class="recent-item"
                  onClick={() =>
                    void openThread(
                      // 与侧栏同口径：任务链运行中时直达当前进行到的阶段，而不是回到根会话。
                      latestFireStage(
                        state.threads,
                        t,
                        (id) => !!state.running[id],
                        (id) => state.unreadTurns[id] ?? 0,
                        "running",
                      )?.id ?? t.id,
                    )
                  }
                >
                  <div class="recent-item-top">
                    <TypewriterText
                      class="recent-title"
                      text={t.title}
                      title={t.title}
                      animate={state.titleTyping[t.id]}
                    />
                    <Show when={!simpleMode()}>
                      <Show when={t.autoScene && !t.employeeThread}>
                        <span class="agent-badge auto-mode-badge" title="自动模式会话：可按任务切换场景模型，失败时切换备用模型">自动</span>
                      </Show>
                      <span class={`agent-badge ${badge().cls}`} title={badge().title}>
                        <Show
                          when={t.terminalThread}
                          fallback={
                            <Show when={t.agentKind === "lyra"} fallback={<Show when={t.agentKind === "antigravity"}><IconAntigravity size={11} /></Show>}>
                              <IconLyra size={11} />
                            </Show>
                          }
                        >
                          <IconTerminalKind kind={badge().cliKind} size={11} />
                        </Show>
                        <span>{badge().label}</span>
                      </span>
                    </Show>
                  </div>
                  <Show when={!simpleMode()}>
                    <div class="recent-item-sub">
                      <IconFolder size={12} />
                      <span class="recent-cwd">
                        {t.worktree ? `${t.worktree.repo} ⎇ ${t.worktree.branch}` : t.cwd}
                      </span>
                    </div>
                  </Show>
                </button>
                );
              }}
            </For>
            </div>
          </div>
        </Show>
      </div>

      <Show when={showWorktreeDialog()}>
        <div class="modal-backdrop" onClick={() => setShowWorktreeDialog(false)}>
          <div class="modal wt-dialog" onClick={(e) => e.stopPropagation()}>
            <div class="modal-head">
              <span>在 worktree 中执行</span>
              <button class="icon-btn" onClick={() => setShowWorktreeDialog(false)}>
                <IconX size={16} />
              </button>
            </div>
            <div class="modal-body">
              <p class="field-hint">
                填写新分支名会基于所选分支创建独立工作目录；留空则直接使用所选分支。
                {!roaming() && "当前目录已在所选分支时，直接在当前目录执行，不创建 worktree。"}
              </p>
              <label class="field">
                <span class="field-label">新分支名（可留空）</span>
                <input
                  ref={wtBranchRef}
                  class="field-input"
                  placeholder="如 feature/login；留空 = 直接用下面所选分支"
                  value={wtBranchDraft()}
                  spellcheck={false}
                  onInput={(e) => setWtBranchDraft(e.currentTarget.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      confirmWorktree();
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      setShowWorktreeDialog(false);
                    }
                  }}
                />
              </label>
              <label class="field">
                <span class="field-label">基于分支</span>
                <div class="wt-combo">
                  <input
                    class="field-input"
                    placeholder="默认当前分支 · 可搜索/手填"
                    value={branchQuery()}
                    spellcheck={false}
                    onInput={(e) => {
                      setBranchQuery(e.currentTarget.value);
                      setBranchFiltering(true);
                      setBranchOpen(true);
                    }}
                    onFocus={() => setBranchOpen(true)}
                    onBlur={() => window.setTimeout(() => setBranchOpen(false), 120)}
                    onKeyDown={(e) => {
                      if (e.key === "Escape") {
                        e.preventDefault();
                        setBranchOpen(false);
                      }
                    }}
                  />
                  <Show when={branchOpen() && filteredBranches().length > 0}>
                    <div class="wt-combo-list">
                      <For each={filteredBranches()}>
                        {(b) => (
                          <button
                            type="button"
                            class={["wt-combo-item", { active: b === branchQuery().trim() }]}
                            onMouseDown={(e) => {
                              e.preventDefault();
                              setBranchQuery(b);
                              setBranchFiltering(false);
                              setBranchOpen(false);
                              wtBranchRef?.focus();
                            }}
                          >
                            <span class="wt-combo-name">{b}</span>
                            <Show when={b === branchCurrent()}>
                              <span class="wt-combo-cur">当前</span>
                            </Show>
                          </button>
                        )}
                      </For>
                    </div>
                  </Show>
                </div>
              </label>
            </div>
            <div class="modal-foot">
              <button class="btn secondary" onClick={() => setShowWorktreeDialog(false)}>
                取消
              </button>
              <button
                class="btn primary"
                disabled={(!wtBranchDraft().trim() && !branchQuery().trim()) || busy()}
                onClick={confirmWorktree}
              >
                {wtBranchDraft().trim() ? "创建并执行" : "在所选分支执行"}
              </button>
            </div>
          </div>
        </div>
      </Show>
    </main>
  );
}
