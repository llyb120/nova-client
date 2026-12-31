import type { SessionLink } from "./types";
import type { BackgroundExit } from "./backgroundTasks";
import { invoke } from "@tauri-apps/api/core";
import type { AgyAskSubmissionItem } from "./agyTerminalPrompt";
import type { ExclusiveChatIdentity } from "./components/ExclusiveChatMark";
import type {
  AgentKind,
  AgySwarmState,
  AgyTerminalHandoffResult,
  AgyTurn,
  AgyUserPrompt,
  AntigravityAccountsExportResult,
  AntigravityAccountsImportResult,
  AntigravityAccountsSnapshot,
  AntigravityAccountSwitchOutcome,
  AntigravityQuotaSnapshot,
  AutomationMcpStatus,
  BranchList,
  CodexAccountsExportResult,
  CodexAccountsImportResult,
  CodexAccountsSnapshot,
  CodexAccountSwitchOutcome,
  CodexQuotaSnapshot,
  GlobalAgentInstructions,
  HeadlessBrowserView,
  HeadlessBrowserAction,
  PromptTrigger,
  IncomingShare,
  ModelOptions,
  Peer,
  ProjectEntry,
  PromptImage,
  RelayStatus,
  RevertChange,
  RevertResult,
  Settings,
  SkillInfo,
  SlashCommand,
  TerminalCliRuntimeState,
  Status,
  TerminalSessionConfig,
  TeamSkillDetail,
  TeamSkillFile,
  TeamSkillInfo,
  Thread,
  ThreadMeta,
  TimeMachinePrompt,
  TimeMachineRestoreResult,
  TimeMachineTimeline,
  TimeMachineTrainingDigest,
  StorageCategory,
  StorageCleanupResult,
  StorageOverview,
  UpdateInfo,
  UsageStats,
  WorktreeRecord,
} from "./types";
import type { Preset, AgyProviderOptions } from "./lyraConfig";
import type { WorkspaceLayoutPrefs } from "./workspaceLayout";
import type { ModelSelectionMigrationTarget, ModelSelectionMigrationResult } from "./modelSelectionMigration";

export type McpProbeStatus = "connected" | "disabled" | "error";

export interface McpProbeTool {
  name: string;
  description: string;
}

export interface McpProbeServerInfo {
  name: string;
  version?: string | null;
}

export interface McpServerProbeResult {
  name: string;
  status: McpProbeStatus;
  errorCode?: string | null;
  latencyMs: number;
  protocolVersion?: string | null;
  serverInfo?: McpProbeServerInfo | null;
  tools: McpProbeTool[];
  hasMoreTools: boolean;
  error?: string | null;
  checkedAt: number;
}

export function fileUriPath(uri: string) {
  const raw = uri.replace(/^file:\/\//, "");
  let path = raw;
  try { path = decodeURIComponent(raw); } catch { /* Legacy URIs may contain literal %. */ }
  return /^\/[A-Za-z]:\//.test(path) ? path.slice(1) : path;
}

// Reopening a thread or splitting a pane must not stack duplicate waits.
const backgroundWatches = new Map<string, Promise<BackgroundExit>>();
function backgroundRequest(command: "watch_background_task" | "cancel_background_task", threadId: string, jobId: number) {
  const key = JSON.stringify([command, threadId, jobId]);
  let pending = backgroundWatches.get(key);
  if (!pending) {
    pending = invoke<BackgroundExit>(command, { threadId, jobId })
      .finally(() => backgroundWatches.delete(key));
    backgroundWatches.set(key, pending);
  }
  return pending;
}

export const api = {
  vega: <T>(op: string, input: Record<string, unknown> = {}) => invoke<T>("vega_action", { op, input }),
  workspaceGitStatus: (threadId: string) =>
    invoke<{ repo: string; files: { path: string; oldPath: string | null; index: string; worktree: string }[] }>("workspace_git_status", { threadId }),
  workspaceGitDiff: (threadId: string, path: string, staged: boolean, fullContext = false) =>
    invoke<string>("workspace_git_diff", { threadId, path, staged, fullContext }),
  /** 图片变动的新旧两份内容（base64 data URI），用于直接看图对比。 */
  workspaceGitImage: (threadId: string, path: string, staged: boolean) =>
    invoke<{ before: string | null; after: string | null }>("workspace_git_image", { threadId, path, staged }),
  listWorkspaceDirectory: (threadId: string, path: string) =>
    invoke<{ entries: { name: string; path: string; directory: boolean }[]; truncated: boolean }>("list_workspace_directory", { threadId, path }),
  searchWorkspaceFiles: (threadId: string, query: string) =>
    invoke<{ entries: { name: string; path: string; directory: boolean }[]; truncated: boolean }>("search_workspace_files", { threadId, query }),
  previewWorkspaceFile: (threadId: string, path: string) =>
    invoke<{ path: string; kind: string; text: string | null; size: number; data: string | null; sheet?: string }>("preview_workspace_file", { threadId, path }),
  saveWorkspaceFile: (threadId: string, path: string, original: string, text: string) =>
    invoke<void>("save_workspace_file", { threadId, path, original, text }),
  imageCommandContext: (configured: boolean, images: PromptImage[] = []) => invoke<{ configPath: string; models: string[]; referenceImages: string[] }>("image_command_context", { configured, images }),
  listThreads: () => invoke<ThreadMeta[]>("list_threads"),
  usageStats: (days: number | null) => invoke<UsageStats>("usage_stats", { days }),
  priceSession: (model: string, parts: { input: number; output: number; cacheRead: number; cacheWrite: number }[]) =>
    invoke<number | null>("price_session", { model, parts }),
  searchThreads: (query: string) =>
    invoke<{ threadId: string; titleHit: boolean; hits: { itemId: number; snippet: string }[]; total: number }[]>("search_threads", { query }),
  loadThreads: () => invoke<[ThreadMeta[], Thread[]]>("load_threads"),
  getThread: (threadId: string) => invoke<Thread>("get_thread", { threadId }),
  exportThreadDiagnostics: (threadId: string, path: string) =>
    invoke<void>("export_thread_diagnostics", { threadId, path }),
  /** Starlink：诊断包以 base64 回传，由 A 机写自己的文件。 */
  exportThreadDiagnosticsBytes: (threadId: string) =>
    invoke<string>("export_thread_diagnostics_bytes", { threadId }),
  getThreadView: (threadId: string) => invoke<Thread>("get_thread_view", { threadId }),
  getThreadHistoryPage: (threadId: string, cursor: import("./types").HistoryCursor, direction?: "after") =>
    invoke<import("./types").ThreadHistoryPage>("get_thread_history_page", {threadId,...cursor,...(direction ? {direction} : {})}),
  getThreadHistoryAt: (threadId: string, itemId: number) =>
    invoke<import("./types").ThreadHistoryPage | null>("get_thread_history_at", {threadId,itemId}),
  getThreadItems: (threadId: string, itemIds: number[]) =>
    invoke<Thread["items"]>("get_thread_items", { threadId, itemIds }),
  inspectThreadContext: (threadId: string) =>
    invoke<{
      emptyReason?: string;
      memoryNote?: string;
      systemPrompt: string;
      prefix: { role: string; text: string }[];
      workspace: { role: string; text: string }[];
      projectMemory?: {
        enabled: boolean;
        projectKey: string;
        workspaceWindow: number;
        workspaceUsed: number;
        prefixTokens: number;
      };
    }>("inspect_thread_context", { threadId }),
  inspectProjectMemory: (threadId: string) =>
    invoke<{
      emptyReason?: string;
      projectKey?: string;
      updatedAt?: number;
      frozen: { role: string; text: string }[];
      shallow: { role: string; text: string }[];
      shallowEntries: { kind: string; text: string; path?: string; uses: number }[];
    }>("inspect_project_memory", { threadId }),
  createTimeMachineCheckpoint: (threadId: string) =>
    invoke<TimeMachineTimeline>("create_time_machine_checkpoint", { threadId }),
  getTimeMachineTimeline: (threadId: string) =>
    invoke<TimeMachineTimeline | null>("get_time_machine_timeline", { threadId }),
  getTimeMachineTrainingDigest: (threadId: string) =>
    invoke<TimeMachineTrainingDigest>("get_time_machine_training_digest", { threadId }),
  setTimeMachineCheckpointOutcome: (
    threadId: string,
    checkpointId: string,
    outcome: string | null,
  ) =>
    invoke<TimeMachineTimeline>("set_time_machine_checkpoint_outcome", {
      threadId,
      checkpointId,
      outcome,
    }),
  getTimeMachineCheckpointPreview: (threadId: string, checkpointId: string) =>
    invoke<Thread>("get_time_machine_checkpoint_preview", { threadId, checkpointId }),
  restoreTimeMachineCheckpoint: (threadId: string, checkpointId: string) =>
    invoke<TimeMachineRestoreResult>("restore_time_machine_checkpoint", { threadId, checkpointId }),
  deleteTimeMachineContext: (threadId: string, prompts: TimeMachinePrompt[]) =>
    invoke<TimeMachineRestoreResult>("delete_time_machine_context", { threadId, prompts }),
  listProjects: () => invoke<ProjectEntry[]>("list_projects"),
  removeProject: (cwd: string) => invoke<void>("remove_project", { cwd }),
  scratchDir: () => invoke<string>("scratch_dir"),
  chromeDependencyStatus: (quick?: boolean) =>
    invoke<{
      chromePath: string | null;
      connected: boolean;
      incognitoAllowed: boolean | null;
      installedVersion: string | null;
      bundledVersion: string | null;
      outdated: boolean;
      upgraded: string[];
      extensions: { browser: string; version: string | null; incognitoAllowed: boolean; outdated: boolean }[];
      extensionDir: string;
      extensionId: string;
    }>(
      "chrome_dependency_status",
      { quick },
    ),
  directoryExists: (path: string) => invoke<boolean>("directory_exists", { path }),
  clipboardFilePaths: () => invoke<string[]>("clipboard_file_paths"),
  clipboardImage: () => invoke<PromptImage | null>("clipboard_image"),
  checkUpdate: () => invoke<UpdateInfo>("check_update"),
  downloadStagedUpdate: () =>
    invoke<{ ready: boolean; hasUpdate?: boolean; version?: string }>("download_staged_update"),
  applyStagedUpdate: (openBotIds?: string[]) =>
    invoke<void>("apply_staged_update", openBotIds !== undefined ? { openBotIds } : undefined),
  reportActivity: (threadId: string | null, visibleThreadIds?: string[]) =>
    invoke<void>("report_activity", visibleThreadIds ? { threadId, visibleThreadIds } : { threadId }),
  showMainWindow: () => invoke<void>("show_main_window"),
  takeRestoreThread: () => invoke<string | null>("take_restore_thread"),
  takeRestoreBots: () => invoke<string[] | null>("take_restore_bots"),
  signaturePending: () => invoke<ExclusiveChatIdentity | null>("signature_pending"),
  reconnectAntigravityAccount: (login: boolean) => invoke<ModelOptions>("reconnect_antigravity_account", { login }),
  listAntigravityAccounts: () => invoke<AntigravityAccountsSnapshot>("list_antigravity_accounts"),
  getAntigravityQuota: (force = false, accountId?: string | null) =>
    invoke<AntigravityQuotaSnapshot>("get_antigravity_quota", {
      force,
      ...(accountId ? { accountId } : {}),
    }),
  switchAntigravityAccount: (accountId: string) =>
    invoke<AntigravityAccountSwitchOutcome>("switch_antigravity_account", { accountId }),
  loginAntigravityAccount: (targetAccountId?: string | null) =>
    invoke<AntigravityAccountSwitchOutcome>("login_antigravity_account", {
      targetAccountId: targetAccountId ?? null,
    }),
  syncAntigravityAccount: () =>
    invoke<AntigravityAccountSwitchOutcome>("sync_antigravity_account"),
  renameAntigravityAccount: (accountId: string, label: string) =>
    invoke<AntigravityAccountsSnapshot>("rename_antigravity_account", { accountId, label }),
  deleteAntigravityAccount: (accountId: string) =>
    invoke<AntigravityAccountsSnapshot>("delete_antigravity_account", { accountId }),
  exportAntigravityAccounts: (accountIds: string[], path: string) =>
    invoke<AntigravityAccountsExportResult>("export_antigravity_accounts", { accountIds, path }),
  importAntigravityAccounts: (path: string) =>
    invoke<AntigravityAccountsImportResult>("import_antigravity_accounts", { path }),
  /** Starlink：导出为 JSON 文本，由 A 机写成自己的文件。 */
  exportAntigravityAccountsContent: (accountIds: string[]) =>
    invoke<{ result: AntigravityAccountsExportResult; content: string }>("export_antigravity_accounts_content", { accountIds }),
  /** Starlink：从 JSON 文本导入（内容由 A 机从自己的文件读出）。 */
  importAntigravityAccountsContent: (content: string) =>
    invoke<AntigravityAccountsImportResult>("import_antigravity_accounts_content", { content }),
  listCodexAccounts: () => invoke<CodexAccountsSnapshot>("list_codex_accounts"),
  getCodexQuota: (force = false, accountId?: string | null) =>
    invoke<CodexQuotaSnapshot>("get_codex_quota", {
      force,
      ...(accountId ? { accountId } : {}),
    }),
  switchCodexAccount: (accountId: string) =>
    invoke<CodexAccountSwitchOutcome>("switch_codex_account", { accountId }),
  loginCodexAccount: (targetAccountId?: string | null) =>
    invoke<CodexAccountSwitchOutcome>("login_codex_account", {
      targetAccountId: targetAccountId ?? null,
    }),
  syncCodexAccount: () => invoke<CodexAccountSwitchOutcome>("sync_codex_account"),
  renameCodexAccount: (accountId: string, label: string) =>
    invoke<CodexAccountsSnapshot>("rename_codex_account", { accountId, label }),
  deleteCodexAccount: (accountId: string) =>
    invoke<CodexAccountsSnapshot>("delete_codex_account", { accountId }),
  exportCodexAccounts: (accountIds: string[], path: string) =>
    invoke<CodexAccountsExportResult>("export_codex_accounts", { accountIds, path }),
  importCodexAccounts: (path: string) =>
    invoke<CodexAccountsImportResult>("import_codex_accounts", { path }),
  /** Starlink：导出 Codex 账号为 JSON 文本，由 A 机写成自己的文件。 */
  exportCodexAccountsContent: (accountIds: string[]) =>
    invoke<{ result: CodexAccountsExportResult; content: string }>("export_codex_accounts_content", { accountIds }),
  /** Starlink：从 JSON 文本导入 Codex 账号。 */
  importCodexAccountsContent: (content: string) =>
    invoke<CodexAccountsImportResult>("import_codex_accounts_content", { content }),
  createThread: (
    cwd: string,
    agentKind: AgentKind,
    model: string | null,
    mode: string | null,
    reasoningEffort: string | null,
    ephemeral = false,
    worktree = false,
    worktreeBranch: string | null = null,
    worktreeBase: string | null = null,
    parentThreadId: string | null = null,
    botLink?: SessionLink,
    botBrain?: boolean,
  ) =>
    invoke<Thread>("create_thread", {
      cwd,
      agentKind,
      model,
      mode,
      reasoningEffort,
      ephemeral,
      worktree,
      worktreeBranch,
      worktreeBase,
      parentThreadId,
      ...(botLink ? { botLink } : {}),
      ...(botBrain ? { botBrain: true } : {}),
    }),
  createStageThread: (sourceThreadId: string, inheritSourceModel = false) =>
    invoke<Thread>("create_stage_thread", { sourceThreadId, inheritSourceModel }),
  createTerminalThread: (
    cwd: string,
    title?: string | null,
    terminalConfig?: TerminalSessionConfig | null,
    botLink?: SessionLink,
  ) =>
    invoke<Thread>("create_terminal_thread", {
      cwd,
      title: title ?? null,
      terminalConfig: terminalConfig ?? null,
      ...(botLink ? { botLink } : {}),
    }),
  getAgyTerminalPrompts: (threadId: string) =>
    invoke<AgyUserPrompt[]>("get_agy_terminal_prompts", { threadId }),
  getAgyTerminalTurns: (threadId: string) =>
    invoke<AgyTurn[]>("get_agy_terminal_turns", { threadId }),
  getAgyTerminalSwarm: (threadId: string) =>
    invoke<AgySwarmState | null>("get_agy_terminal_swarm", { threadId }),
  getTerminalCliPhase: (threadId: string, sessionId?: string) =>
    invoke<string | null>("get_terminal_cli_phase", { threadId, sessionId }),
  getTerminalCliState: (threadId: string, sessionId?: string) =>
    invoke<TerminalCliRuntimeState | null>("get_terminal_cli_state", { threadId, sessionId }),
  switchAgyTerminalModel: (threadId: string, sessionId: string, model: string) =>
    invoke<string>("switch_agy_terminal_model", { threadId, sessionId, model }),
  getDevinTerminalModels: (refresh = false) =>
    invoke<ModelOptions>("get_devin_terminal_models", { refresh }),
  getCodexTerminalModels: (refresh = false) =>
    invoke<ModelOptions>("get_codex_terminal_models", { refresh }),
  saveTerminalAttachments: (attachments: PromptImage[]) =>
    invoke<string[]>("save_terminal_attachments", { attachments }),
  pasteAgyTerminalImages: (id: string, paths: string[]) =>
    invoke<{ pastedPaths: string[]; fallbackPaths: string[] }>("terminal_paste_agy_images", {
      id,
      paths,
    }),
  handoffAgyTerminalThread: (
    sourceThreadId: string,
    targetAccountId: string,
    extraNote?: string | null,
  ) =>
    invoke<AgyTerminalHandoffResult>("handoff_agy_terminal_thread", {
      sourceThreadId,
      targetAccountId,
      extraNote: extraNote ?? null,
    }),
  handoffCodexTerminalThread: (
    sourceThreadId: string,
    targetAccountId: string,
    extraNote?: string | null,
  ) =>
    invoke<AgyTerminalHandoffResult>("handoff_codex_terminal_thread", {
      sourceThreadId,
      targetAccountId,
      extraNote: extraNote ?? null,
    }),
  submitCodexTerminalAsk: (
    threadId: string,
    askId: string,
    submissions: AgyAskSubmissionItem[],
  ) =>
    invoke<void>("submit_codex_terminal_ask", {
      threadId,
      askId,
      submissions,
    }),
  skipCodexTerminalAsk: (threadId: string, askId: string) =>
    invoke<void>("skip_codex_terminal_ask", {
      threadId,
      askId,
    }),
  deleteThread: (threadId: string) => invoke<void>("delete_thread", { threadId }),
  deleteThreads: (threadIds: string[]) => invoke<number>("delete_threads", { threadIds }),
  deleteProjectThreads: (threadIds: string[]) =>
    invoke<number>("delete_project_threads", { threadIds }),
  openInExplorer: (path: string) => invoke<void>("open_in_explorer", { path }),
  openInTerminal: (path: string) => invoke<void>("open_in_terminal", { path }),
  openUrl: (url: string) => invoke<void>("open_url", { url }),
  openInEditor: (threadId: string, path: string, line?: number) =>
    invoke<void>("open_in_editor", { threadId, path, line }),
  openFileDefault: (threadId: string, path: string) =>
    invoke<void>("open_file_default", { threadId, path }),
  /** 读取本地文件为内嵌（base64）附件。 */
  readLocalAttachment: (path: string) =>
    invoke<PromptImage>("read_local_attachment", { path }),
  revertFileChanges: (threadId: string, changes: RevertChange[]) =>
    invoke<RevertResult>("revert_file_changes", { threadId, changes }),
  setThreadModel: (threadId: string, model: string | null) =>
    invoke<void>("set_thread_model", { threadId, model }),
  setThreadAgent: (
    threadId: string,
    agentKind: AgentKind,
    model: string | null,
    mode: string | null = null,
    reasoningEffort: string | null = null,
  ) =>
    invoke<void>("set_thread_agent", {
      threadId,
      agentKind,
      model,
      mode,
      reasoningEffort,
    }),
  /** 自动迁移未完成的旧会话手动改绑到所选 Lyra 模型（保留历史）。 */
  bindThreadToLyra: (threadId: string, model: string) =>
    invoke<void>("bind_thread_to_lyra", { threadId, model }),
  setThreadMode: (threadId: string, mode: string | null) =>
    invoke<void>("set_thread_mode", { threadId, mode }),
  setThreadStarred: (threadId: string, starred: boolean) =>
    invoke<void>("set_thread_starred", { threadId, starred }),
  setThreadUnread: (threadId: string, unread: number) =>
    invoke<void>("set_thread_unread", { threadId, unread }),
  getModelOptions: (agentKind: AgentKind, refresh = false) =>
    invoke<ModelOptions | null>("get_model_options", { agentKind, refresh }),
  /** 设置页手动刷新 Lyra 本地配置：重读 config.jsonc 并后台重拉模型列表。 */
  refreshLyraConfig: () => invoke<void>("refresh_lyra_config"),
  /** 设置页图形化编辑 Lyra config.jsonc；保存后后端立即重载。 */
  getLyraConfig: () => invoke<Record<string, any>>("get_lyra_config"),
  getLyraCatalogs: (providers: Record<string, any>) =>
    invoke<Record<string, Record<string, any>>>("get_lyra_catalogs", { providers }),
  getLyraPresets: () => invoke<Preset[]>("get_lyra_presets"),
  fetchLyraModels: (id: string, provider: Record<string, any>) =>
    invoke<Record<string, any>>("fetch_lyra_models", { id, provider }),
  saveLyraConfig: (config: Record<string, any>) => invoke<void>("save_lyra_config", { config }),
  testLyraMcpServer: (name: string, server: Record<string, unknown>) =>
    invoke<McpServerProbeResult>("test_lyra_mcp_server", { name, server }),
  probeLyraMcpServers: (servers?: Record<string, unknown> | null) =>
    invoke<McpServerProbeResult[]>("probe_lyra_mcp_servers", { servers: servers ?? null }),
  /** 登录型预设：本机认证或 Nova 内登录是否可用。 */
  lyraLoginStatus: (preset: string) => invoke<{ ok: boolean; error?: string }>("lyra_login_status", { preset }),
  lyraLoginStart: (preset: string, site: string) => invoke<{ state: string; url: string }>("lyra_login_start", { preset, site }),
  lyraLoginPoll: (preset: string, site: string, loginState: string, pasted?: string) =>
    invoke<boolean>("lyra_login_poll", { preset, site, loginState, pasted: pasted || null }),
  /** 本机 AGY ACP 账号选择；CLI 账号只列身份元数据，不传凭据。 */
  agyProviderAccounts: () => invoke<{ id: string; name: string; source?: "cli"; cliWarning?: string }[]>("nova_agy_provider_accounts"),
  agyProviderAuthStatus: (options: AgyProviderOptions) => invoke<boolean>("nova_agy_provider_auth_status", { options }),
  getSlashCommands: (agentKind: AgentKind) =>
    invoke<SlashCommand[]>("get_slash_commands", { agentKind }),
  renameThread: (threadId: string, title: string) =>
    invoke<void>("rename_thread", { threadId, title }),
  forkThread: (threadId: string, title: string) =>
    invoke<Thread>("fork_thread", { threadId, title }),
  /** 为阶段会话按任务生成标题。 */
  generateThreadTitle: (threadId: string, prompt: string) =>
    invoke<void>("generate_thread_title", { threadId, prompt }),
  notifyFireDone: (threadId: string, success: boolean) =>
    invoke<void>("notify_fire_done", { threadId, success }),
  setPromptQueuePending: (threadId: string, pending: boolean) =>
    invoke<void>("set_prompt_queue_pending", { threadId, pending }),
  sendPrompt: (
    threadId: string,
    text: string,
    images: PromptImage[] = [],
    displayText?: string,
    hiddenContext?: string,
  ) =>
    invoke<void>("send_prompt", {
      threadId,
      text,
      images,
      ...(displayText ? { displayText } : {}),
      ...(hiddenContext ? { hiddenContext } : {}),
    }),
  truncateThread: (
    threadId: string,
    itemId: number,
    text?: string,
    images: PromptImage[] = [],
  ) => invoke<void>("truncate_thread", { threadId, itemId, text, images }),
  cancelTurn: (threadId: string, stopReason?: string | null, deleteWork = false) =>
    invoke<void>("cancel_turn", { threadId, stopReason: stopReason ?? null, deleteWork }),
  watchBackgroundTask: (threadId: string, jobId: number) =>
    backgroundRequest("watch_background_task", threadId, jobId),
  cancelBackgroundTask: (threadId: string, jobId: number) =>
    backgroundRequest("cancel_background_task", threadId, jobId),
  respondPermission: (requestKey: string, optionId: string) =>
    invoke<void>("respond_permission", { requestKey, optionId }),
  getSettings: () => invoke<Settings>("get_settings"),
  migrateModelSelections: (targets: ModelSelectionMigrationTarget[]) =>
    invoke<ModelSelectionMigrationResult[]>("migrate_model_selections", { targets }),
  openMeteor: () => invoke<void>("meteor_open"),
  setMeteorShortcutRecording: (active: boolean) => invoke<void>("meteor_set_shortcut_recording", { active }),
  getWindowLayout: () => invoke<{width: number; height: number; maximized: boolean; remember: boolean}>("get_window_layout"),
  setWindowLayout: (layout: {width?: number; height?: number; maximized?: boolean; remember?: boolean; reset?: boolean}) => invoke<void>("set_window_layout", layout),
  setSettings: (settings: Settings) => invoke<void>("set_settings", { settings }),
  /** 侧栏无头浏览器面板：只返回本会话自己开的标签 + 当前标签一帧画面；无头浏览器未启动时只报 running:false，不会自己拉起（只有 chrome 工具调用才启动）。 */
  headlessBrowserView: (threadId: string, tabTag: string | null) =>
    invoke<HeadlessBrowserView>("headless_browser_view", { threadId, tabTag }),
  /** 在真实 Chrome 打开该标签、回写无头登录态，并把当前会话的 AI 浏览器控制权切换到该有头标签。 */
  headlessBrowserOpen: (tabTag: string, threadId?: string, switchControl = true) =>
    invoke<{ opened: boolean; switched: boolean; browser: string; tabTag?: string | null; cookies: number; localStorage: number; warnings: string[] }>(
      "headless_browser_open",
      { tabTag, threadId: threadId ?? null, switchControl },
    ),
  /** 手动接管：把画布上的点击/拖拽/滚动/键盘/导航送进目标标签。 */
  headlessBrowserControl: (threadId: string, tabTag: string, action: HeadlessBrowserAction) =>
    invoke<Partial<HeadlessBrowserView> | null>("headless_browser_control", { threadId, tabTag, action }),
  /** 手动模式新建标签页（无头未启动时也一键启动）。 */
  headlessBrowserNewTab: (threadId: string, url?: string) =>
    invoke<{ tag: string; title: string; url: string; active: boolean; loading: boolean }>(
      "headless_browser_new_tab",
      { threadId, url: url ?? null },
    ),
  /** 关闭本会话自己的标签页。 */
  headlessBrowserCloseTab: (threadId: string, tabTag: string) =>
    invoke<void>("headless_browser_close_tab", { threadId, tabTag }),
  refreshEnvironmentVariables: () => invoke<number>("refresh_environment_variables"),
  getGlobalAgentInstructions: () =>
    invoke<GlobalAgentInstructions>("get_global_agent_instructions"),
  setGlobalAgentInstructions: (
    content: string,
    enabledAgentKinds: AgentKind[],
    triggers: PromptTrigger[],
  ) =>
    invoke<GlobalAgentInstructions>("set_global_agent_instructions", { content, enabledAgentKinds, triggers }),
  /** 后端可用性检测结果（agentKind → 是否可用）；空 map = 尚未检测完成 */
  getBackendAvailability: () =>
    invoke<Record<string, boolean>>("get_backend_availability"),
  restartAgents: () => invoke<void>("restart_agents"),
  getStatus: () => invoke<Status>("get_status"),
  getLogs: () => invoke<string[]>("get_logs"),

  // 团队分享 / 漫游
  getRelayStatus: () => invoke<RelayStatus>("get_relay_status"),
  verifyRelay: (server: string, token: string, groups: string) =>
    invoke<number>("verify_relay", { server, token, groups }),
  getRelayPeers: () => invoke<{ peers: Peer[] } | Peer[]>("get_relay_peers"),
  getRelayInbox: () => invoke<IncomingShare[]>("get_relay_inbox"),
  shareThread: (threadId: string, to: string) =>
    invoke<void>("share_thread", { threadId, to }),
  advancedShare: (
    threadId: string,
    to: string,
    prompt: string,
    agent: string | null,
    model: string | null,
  ) => invoke<Thread>("advanced_share", { threadId, to, prompt, agent, model }),
  acceptShare: (id: string, cwd: string, ephemeral = false) =>
    invoke<string>("accept_share", { id, cwd, ephemeral }),
  declineShare: (id: string) => invoke<void>("decline_share", { id }),
  listRoamingFolders: () => invoke<string[]>("list_roaming_folders"),
  isFolderRoaming: (cwd: string) => invoke<boolean>("is_folder_roaming", { cwd }),
  setFolderRoaming: (cwd: string, allowed: boolean) =>
    invoke<boolean>("set_folder_roaming", { cwd, allowed }),
  setRoamingFolders: (folders: string[]) =>
    invoke<string[]>("set_roaming_folders", { folders }),
  createRoamingThread: (
    peerToken: string,
    peerName: string,
    folder: string,
    agentKind: AgentKind,
    model: string | null,
    mode: string | null,
    firstPrompt: string | null,
    worktree = false,
    worktreeBranch: string | null = null,
    worktreeBase: string | null = null,
    botLink?: SessionLink,
  ) =>
    invoke<Thread>("create_roaming_thread", {
      peerToken,
      peerName,
      folder,
      agentKind,
      model,
      mode,
      firstPrompt,
      worktree,
      worktreeBranch,
      worktreeBase,
      ...(botLink ? { botLink } : {}),
    }),
  respondRoamRequest: (
    reqId: string,
    accept: boolean,
    changes: {
      prompt: string;
      folder: string;
      model: string;
      mode: string;
      worktree: boolean;
      worktreeBranch: string;
      worktreeBase: string;
      durationMinutes: number;
    },
  ) => invoke<void>("respond_roam_request", { reqId, accept, ...changes }),
  /** guest：召回漫游会话（host 自动把完整快照 Flow 回来，去收件箱选项目接收） */
  recallRoamingThread: (threadId: string) =>
    invoke<void>("recall_roaming_thread", { threadId }),
  requestPeerModels: (peerToken: string) =>
    invoke<void>("request_peer_models", { peerToken }),

  // worktree（独立工作目录执行）
  isGitRepo: (path: string) => invoke<boolean>("is_git_repo", { path }),
  listBranches: (path: string) => invoke<BranchList>("list_branches", { path }),
  requestPeerBranches: (peerToken: string, folder: string) =>
    invoke<void>("request_peer_branches", { peerToken, folder }),
  listWorktrees: () => invoke<WorktreeRecord[]>("list_worktrees"),
  removeWorktree: (id: string, deleteBranch: boolean) =>
    invoke<void>("remove_worktree", { id, deleteBranch }),
  /** 把 worktree 会话的分支合并到目标分支；返回 "merged" 或 "conflict"（冲突已交给该会话的 AI 解决） */
  mergeWorktreeThread: (threadId: string, targetBranch: string) =>
    invoke<"merged" | "conflict">("merge_worktree_thread", { threadId, targetBranch }),

  // Skills（集中管理 ~/.nova/skills，启动后端时软链接到各 agent 全局目录）
  listSkills: () => invoke<SkillInfo[]>("list_skills"),
  getSkillsDir: () => invoke<string>("get_skills_dir"),
  installSkill: (path: string) => invoke<SkillInfo>("install_skill", { path }),
  /** Starlink：A 机读出 zip 字节，实际安装发生在目标机。 */
  installSkillZipBytes: (fileName: string, dataBase64: string) =>
    invoke<SkillInfo>("install_skill_zip_bytes", { fileName, dataBase64 }),
  /** Starlink：把 A 机本地文件读成 base64 / 把 base64 写到 A 机本地文件。 */
  starlinkReadLocalFile: (path: string) =>
    invoke<{ name: string; dataBase64: string }>("starlink_read_local_file", { path }),
  starlinkWriteLocalFile: (path: string, dataBase64: string) =>
    invoke<void>("starlink_write_local_file", { path, dataBase64 }),
  /** 只更新界面偏好（主题/文件侧栏/收藏模型/无头），不跑设置校验也不重启后端。 */
  patchUiPreferences: (patch: {
    theme?: string;
    workspaceLayout?: WorkspaceLayoutPrefs;
    modelFavorites?: string[];
    headlessBrowserEnabled?: boolean;
  }) => invoke<Settings>("patch_ui_preferences", { patch }),
  removeSkill: (name: string) => invoke<void>("remove_skill", { name }),
  syncSkills: () => invoke<void>("sync_skills"),

  // 团队 Skills（中转站 /v2/skills；只在会话里 /team:<name> 显式启用）
  listTeamSkills: () => invoke<TeamSkillInfo[]>("list_team_skills"),
  syncTeamSkills: () => invoke<TeamSkillInfo[]>("sync_team_skills"),
  getTeamSkill: (name: string) => invoke<TeamSkillDetail>("get_team_skill", { name }),
  publishTeamSkill: (
    name: string,
    description: string,
    content: string,
    files: TeamSkillFile[] = [],
  ) => invoke<TeamSkillInfo>("publish_team_skill", { name, description, content, files }),
  publishTeamSkillPath: (path: string) =>
    invoke<TeamSkillInfo>("publish_team_skill_path", { path }),
  /** Starlink：A 机读出 zip 字节，实际上传发生在目标机。 */
  publishTeamSkillZipBytes: (fileName: string, dataBase64: string) =>
    invoke<TeamSkillInfo>("publish_team_skill_zip_bytes", { fileName, dataBase64 }),
  removeTeamSkill: (name: string) => invoke<void>("remove_team_skill", { name }),
  /** 把自己从当前会话的团队 skill 列表里移除（不动服务端缓存）。 */
  removeThreadTeamSkill: (threadId: string, name: string) =>
    invoke<string[]>("remove_thread_team_skill", { threadId, name }),
  getAutomationMcpStatus: () => invoke<AutomationMcpStatus>("get_automation_mcp_status"),
  regenerateAutomationMcpToken: () => invoke<AutomationMcpStatus>("regenerate_automation_mcp_token"),
  scanStorage: () => invoke<StorageOverview>("scan_storage"),
  cleanStorage: (categories: StorageCategory[], maxTrashedAt?: number | null) =>
    invoke<StorageCleanupResult>("clean_storage", {
      categories,
      ...(maxTrashedAt != null ? { maxTrashedAt } : {}),
    }),
};
