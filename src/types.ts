
/** IPC 保留原始后端标识供迁移错误定位；执行前必须通过 isSupportedAgentKind。 */
export type AgentKind = string;

/** 可执行后端的固定展示顺序；未知/已移除后端不能回退到其它后端。 */
export const ALL_AGENT_KINDS: AgentKind[] = ["lyra"];
export const isSupportedAgentKind = (kind: unknown): kind is "lyra" => kind === "lyra";

export interface SlashCommand {
  name: string;
  description?: string;
  kind?: string;
  input?: string;
}

export interface ModelTarget {
  agentKind: AgentKind;
  /** 空 = 该后端默认模型 */
  model: string;
}

/** 预设场景：每个场景一个有序模型列表，按顺序取第一个可用的，失效时切换下一个。 */
export type SceneKey = "lightweight" | "computer";
export type SceneModels = Record<SceneKey, ModelTarget[]> & { readonly coding?: ModelTarget[] };
export const SCENES: { key: SceneKey; label: string; hint: string }[] = [
  { key: "lightweight", label: "轻量化", hint: "个人 Bot 对话默认值、标题、摘要、上下文压缩、/stage、Meteor" },
  { key: "computer", label: "剑来", hint: "操作桌面应用与浏览器" },
];
export const scenesReady = (scenes?: Partial<SceneModels>) =>
  SCENES.every(({ key }) => scenes?.[key]?.some((target) => isSupportedAgentKind(target.agentKind)));

/** worktree 执行信息：会话在为某 git 仓库创建的独立 worktree（分支 + 工作目录）中运行 */
export interface Worktree {
  repo: string;
  path: string;
  branch: string;
}

/** 终端内受管 CLI 类型：反重力 CLI、Devin CLI 或 Codex CLI。 */
export type TerminalCliKind = "antigravity" | "devin" | "codex";

/** 自定义终端菜单模式：自定义命令、Antigravity CLI、Devin CLI 或 Codex CLI。 */
export type TerminalMenuMode = "command" | TerminalCliKind;

/** 终端会话专属启动配置（由自定义终端菜单项写入）。 */
export interface TerminalSessionConfig {
  /** 来源终端菜单项 ID（设置页自定义终端菜单），用于从此会话点「新会话」时继承同一终端项。 */
  menuItemId?: string;
  mode?: TerminalMenuMode;
  bypassPermissions?: boolean;
  model?: string;
  agyAccountId?: string;
  codexAccountId?: string;
  /** 解除地区限制：该菜单项启动的 agy（直启或自定义命令里的 agy）改用补丁副本。 */
  unlockRegion?: boolean;
  initCommand: string;
  shell: string;
  args: string[];
}

/** 设置页配置的侧边栏右键自定义终端菜单项。 */
export interface TerminalMenuItem {
  id: string;
  name: string;
  mode?: TerminalMenuMode;
  bypassPermissions?: boolean;
  model?: string;
  agyAccountId?: string;
  codexAccountId?: string;
  /** 解除地区限制：该菜单项启动的 agy（直启或自定义命令里的 agy）改用补丁副本。 */
  unlockRegion?: boolean;
  command: string;
  shell: string;
  args: string[];
}

/** Antigravity CLI 终端会话的用户输入记录（用于右侧世界线展示）。 */
export interface AgyUserPrompt {
  index: number;
  text: string;
  timestamp: number;
}

/** Antigravity CLI 终端会话的结构化轮次（用户输入 + AI 最终结论）。 */
export type AgyAskStatus = "pending" | "answered" | "cancelled";

export interface AgyAskQuestion {
  question: string;
  options: string[];
  isMultiSelect: boolean;
  answers?: string[];
  skipped?: boolean;
}

export interface AgyAskBlock {
  id: string;
  stepIndex: number;
  preamble?: string | null;
  questions: AgyAskQuestion[];
  status: AgyAskStatus;
  rawAnswer?: string | null;
  timestamp?: number | null;
}

export interface AgyTurnResponse {
  stepIndex: number;
  text: string;
  timestamp?: number | null;
  model?: string | null;
}

export interface AgyBackgroundTask {
  id: string;
  shortId: string;
  command: string;
  running: boolean;
  startedAt?: number | null;
  status?: string | null;
}

export type AgySwarmMemberState = "working" | "waiting" | "stopped" | "killed";

export interface AgySwarmMember {
  name: string;
  role: string;
  state: AgySwarmMemberState | string;
  isAux: boolean;
  task?: string | null;
  model?: string | null;
  lastPostSeq?: number | null;
  lastPostTime?: string | null;
}

export interface AgySwarmPostPreview {
  seq: number;
  agent: string;
  time: string;
  kind?: string | null;
  summary: string;
}

export interface AgySwarmState {
  title?: string | null;
  goalTitle?: string | null;
  goalLine?: string | null;
  postCount: number;
  activeWorkers: number;
  totalWorkers: number;
  members: AgySwarmMember[];
  latestPost?: AgySwarmPostPreview | null;
}

export interface TerminalCliRuntimeState {
  phase?: string | null;
  taskCount?: number | null;
  subagentCount?: number | null;
  coordinatorBusy: boolean;
  hasSwarm: boolean;
  modelLabel?: string | null;
  turnCancelled?: boolean;
}

export interface AgyProcessLocation {
  path: string;
  line?: number | null;
}

export interface AgyProcessItem {
  id: string;
  stepIndex: number;
  itemType: "thought" | "tool" | "note" | string;
  kind?: string | null;
  title: string;
  status?: "in_progress" | "completed" | "failed" | string | null;
  locations?: AgyProcessLocation[];
  inputPreview?: string | null;
  outputPreview?: string | null;
  timestamp?: number | null;
  durationMs?: number | null;
}

export interface AgyTurn {
  index: number;
  prompt: string;
  images?: string[];
  promptTimestamp: number;
  response?: string | null;
  responseTimestamp?: number | null;
  model?: string | null;
  responses?: AgyTurnResponse[];
  asks?: AgyAskBlock[];
  backgroundTasks?: AgyBackgroundTask[];
  processItems?: AgyProcessItem[];
  inputTokens?: number | null;
  outputTokens?: number | null;
  cacheReadTokens?: number | null;
}

export interface AgyTerminalHandoffResult {
  thread: Thread;
  handoffPath: string;
  prompt: string;
  turnCount: number;
  artifactCount: number;
}

/** 项目选择器里的一条最近项目；worktree 非空表示该目录是某次会话创建的 git worktree */
export interface ProjectEntry {
  path: string;
  worktree?: { repo: string; branch: string } | null;
}

export interface ThreadMeta {
  id: string;
  title: string;
  cwd: string;
  agentKind: AgentKind;
  model?: string | null;
  createdAt: number;
  updatedAt: number;
  running: boolean;
  /** 临时会话：程序关闭时自动删除 */
  ephemeral?: boolean;
  /** 用户星标：在所在项目内置顶 */
  starred: boolean;
  /** 尚未回看的收尾轮次数（随会话落盘，重启后仍能恢复未读点） */
  unreadTurns: number;
  /** 漫游角色：host = 我替别人执行；guest = 在别人机器上执行、本机只接收 */
  roamingRole?: string | null;
  /** 漫游对端展示名 */
  roamingPeerName?: string | null;
  /** 非空：该会话在独立 git worktree 中执行 */
  worktree?: Worktree | null;
  /** 兼容旧版本训练记录，仅用于保持历史隔离。 */
  experienceThread?: boolean;
  /** 隐藏后台会话及兼容旧版隐藏记录：不进普通列表。 */
  employeeThread?: boolean;
  /** 由主会话调度的子 Agent 执行记录，仅供查看。 */
  subagent?: boolean;
  /** 终端会话：聊天页面直接展示交互式终端。 */
  terminalThread?: boolean;
  /** 终端会话专属启动配置。 */
  terminalConfig?: TerminalSessionConfig | null;
  /** 终端中绑定的 Antigravity CLI 会话 ID。 */
  agyConversationId?: string | null;
  /** 终端中绑定的 Devin CLI 会话 ID。 */
  devinSessionId?: string | null;
  /** 终端中绑定的 Codex CLI 会话 ID（UUID）。 */
  codexSessionId?: string | null;
  /** 会话树父节点：预检会话后的开发子会话会指向预检会话 */
  parentThreadId?: string | null;
  /** 旧场景标记，仅显式桌面场景仍生效。 */
  autoScene?: string | null;
  personalWork?: boolean;
  /** Dedicated backing session for a Personal Bot brain (e.g. CLI session). */
  botBrain?: boolean;
  /** 普通 /stage 引用的源会话。 */
  stageSourceThreadId?: string | null;
  /** 由日程表定时任务自动启动的会话关联字段 */
  scheduledTaskId?: string | null;
  scheduledTaskName?: string | null;
  /** 本会话通过 /team:<name> 显式追加的团队 skill */
  teamSkills?: string[];
}

/** 团队 Skill 的辅助文件（相对路径 + 文本或 base64）。 */
export interface TeamSkillFile {
  path: string;
  content?: string | null;
  contentBase64?: string | null;
}

/** 中转站团队 Skill 列表项（缓存落在 <configDir>/team-skills/，绝不进 system prompt）。 */
export interface TeamSkillInfo {
  name: string;
  description: string;
  author: string;
  authorName: string;
  updatedAt: number;
  digest: string;
  fileCount: number;
  localPath: string;
}

/** 团队 Skill 详情（SKILL.md 正文 + 辅助文件）。 */
export interface TeamSkillDetail {
  name: string;
  description: string;
  content: string;
  files: TeamSkillFile[];
  author: string;
  authorName: string;
  updatedAt: number;
  digest: string;
}

/** 用户随 prompt 带上的附件。图片可带 base64，普通文件走 file:// resource_link。 */
export interface TimeMachinePrompt {
  id: number;
  text: string;
}

export interface TimeMachineCheckpoint {
  id: string;
  parentId?: string | null;
  sourceThreadId: string;
  title: string;
  createdAt: number;
  changedFiles: number;
  automatic: boolean;
  prompts: TimeMachinePrompt[];
  /** 用户对该分支结局的标记："success" / "failure"，未标记时缺省。 */
  outcome?: string | null;
}

/** 世界线「时光笔记」材料：分支树摘要文件路径 + skills 安装目录。 */
export interface TimeMachineTrainingDigest {
  digestPath: string;
  skillsDir: string;
}

export interface TimeMachineTimeline {
  id: string;
  rootThreadId: string;
  currentCheckpointId?: string | null;
  checkpoints: TimeMachineCheckpoint[];
}

export interface TimeMachineRestoreResult {
  threadId: string;
  timeline: TimeMachineTimeline;
}

export interface PromptImage {
  name: string;
  mimeType: string;
  data?: string;
  uri?: string;
  size?: number;
}

export interface UserItem {
  type: "user";
  id: number;
  text: string;
  ts: number;
  images?: PromptImage[];
}

/** Host-origin display metadata only; never a tool call, result, or model message. */
export interface PrintedToolPresentation {
  version: 1 | 2;
  suffixStartUtf16: number;
  sourceUtf16Len: number;
  sourceSha256: string;
  recoveryRequested: boolean;
  endUtf16?: number;
  recordCount?: number;
  thinking?: boolean;
}

export interface AssistantItem {
  type: "assistant";
  id: number;
  text: string;
  ts: number;
  printedTool?: PrintedToolPresentation;
}

export interface ThoughtItem {
  type: "thought";
  id: number;
  text: string;
  ts: number;
}

export interface ToolItem {
  type: "tool";
  id: number;
  ts: number;
  toolCallId: string;
  title: string;
  kind: string;
  status: string;
  /** 与其他工具并行调度过；旧记录不带此字段。 */
  parallel?: boolean;
  content: ToolContent[];
  locations: { path?: string; line?: number }[];
  rawInput?: unknown;
  rawOutput?: unknown;
}

export interface SystemItem {
  type: "system";
  id: number;
  text: string;
  level: string;
  ts: number;
}

interface RequestPricing {
  /** 按实际请求累加的模型估价；旧轮次可能没有此字段。 */
  costUsd?: number;
  unpricedTokens?: number;
  unknownRequests?: number;
}

/** 轮次结束标记：耗时 + token 用量 */
export interface TurnItem extends RequestPricing {
  /** Host-certified display reference, never a directive or an execution receipt. */
  advisorReply?: {role: "planner" | "verifier"; itemIds: number[]; sourceSha256: string; turnInstanceId: string};
  /** Host-generated identity of this terminal occurrence; legacy rows may omit it. */
  turnInstanceId?: string;
  type: "turn";
  id: number;
  ts: number;
  durationMs: number;
  totalTokens?: number | null;
  inputTokens?: number | null;
  /** 最后一次模型请求实际携带的上下文；不同于本轮多次请求的累计输入。 */
  contextTokens?: number | null;
  outputTokens?: number | null;
  /** 后端支持时提供缓存读取/写入 token 明细 */
  cacheReadTokens?: number | null;
  cacheWriteTokens?: number | null;
  /** Auto 模式在本轮实际使用的模型及推理档位 */
  actualModel?: string | null;
  stopReason: string;
}

export type Item = (UserItem | AssistantItem | ThoughtItem | ToolItem | SystemItem | TurnItem) & { deferred?: boolean };

export type ToolContent =
  | { type: "content"; content: { type: string; text?: string; [k: string]: unknown } }
  | { type: "diff"; path: string; oldText?: string | null; newText: string }
  | { type: string; [k: string]: unknown };

export interface PlanEntry {
  content: string;
  priority?: string;
  status: string;
}

export interface HistoryCursor { before: number; revision: string }
export interface ThreadHistoryPage {
  items: Item[];
  historyBefore?: HistoryCursor | null;
  historyAfter?: HistoryCursor | null;
  historyRevision?: string;
}
export interface Thread {
  id: string;
  title: string;
  cwd: string;
  agentKind: AgentKind;
  model?: string | null;
  mode?: string | null;
  reasoningEffort?: string | null;
  ephemeral?: boolean;
  starred?: boolean;
  roamingRole?: string | null;
  roamingPeer?: string | null;
  roamingPeerName?: string | null;
  roamingRemoteId?: string | null;
  /** 非空：该会话在独立 git worktree 中执行（cwd 已指向该 worktree 工作目录） */
  worktree?: Worktree | null;
  /** 兼容旧版本训练记录，仅用于保持历史隔离。 */
  experienceThread?: boolean;
  /** 隐藏后台会话及兼容旧版隐藏记录：不进普通列表。 */
  employeeThread?: boolean;
  /** 由主会话调度的子 Agent 执行记录，仅供查看。 */
  subagent?: boolean;
  /** 终端会话：聊天页面直接展示交互式终端。 */
  terminalThread?: boolean;
  /** 终端会话专属启动配置。 */
  terminalConfig?: TerminalSessionConfig | null;
  /** 终端中绑定的 Antigravity CLI 会话 ID。 */
  agyConversationId?: string | null;
  /** 终端中绑定的 Devin CLI 会话 ID。 */
  devinSessionId?: string | null;
  /** 终端中绑定的 Codex CLI 会话 ID（UUID）。 */
  codexSessionId?: string | null;
  /** 会话树父节点：预检会话后的开发子会话会指向预检会话 */
  parentThreadId?: string | null;
  /** Stage 会话动态引用的源会话。 */
  stageSourceThreadId?: string | null;
  /** 本会话通过 /team:<name> 显式追加的团队 skill（仅本会话生效） */
  teamSkills?: string[];
  createdAt: number;
  updatedAt: number;
  items: Item[];
  /** Display-only history envelope; full-thread APIs do not send this. */
  historyBefore?: HistoryCursor | null;
  historyAfter?: HistoryCursor | null;
  historyRevision?: string;
  plan?: PlanEntry[] | null;
}

export interface ModelChoice {
  value: string;
  name: string;
  /** 选项描述；本地 CodeBuddy provider 可在此下发费用（积分倍率），如 "x0.79 credits" */
  description?: string;
  /** 模型能力与默认思考强度等元数据。 */
  _meta?: Record<string, unknown>;
}

export interface ModeChoice {
  id: string;
  name: string;
}

/** 后端返回的可用模型与会话模式（configOptions） */
export interface ModelOptions {
  configOptions:
    | {
        id: string;
        name?: string;
        currentValue?: string;
        options?: { value: string; name: string; description?: string; _meta?: Record<string, unknown> }[];
      }[]
    | null;
  modes: {
    currentModeId?: string;
    availableModes?: { id: string; name: string }[];
  } | null;
  /** 后端还没拿到真实列表时给的占位；拿到之前不要当作已加载缓存住。 */
  pending?: boolean;
  /** 服务端 /v2/provider 明确指定的简易模式场景模型（简易模式开启时自动同步）。 */
  serverSceneModels?: {
    lightweight: string;
    coding?: string;
    computer: string;
  } | null;
}

export interface PermissionOption {
  optionId: string;
  name: string;
  kind: string;
}

export interface QuestionInfo {
  header: string;
  question: string;
  options: Array<{ label: string; description: string }>;
  multiple?: boolean;
  custom?: boolean;
}

export interface PermissionRequest {
  threadId: string;
  agentKind?: AgentKind;
  requestKey: string;
  toolCall: {
    title?: string;
    kind?: string;
    rawInput?: unknown;
    content?: ToolContent[];
    [k: string]: unknown;
  } | null;
  options: PermissionOption[];
  questions?: QuestionInfo[];
}

export type SessionShortcutAction =
  | "selectProject"
  | "selectModel"
  | "newSession"
  /** 优先未读；无未读时循环打开进行中的会话；无 target。可注册为全局快捷键（最小化也生效）。 */
  | "openUnread"
  | "insertText"
  | "closeTab"
  | "reopenClosedTab"
  | "nextTab"
  | "prevTab"
  | "openAllSessions"
  | "openProjects";

/** 会话快捷键：一键切到指定项目或模型、快速新会话、插入文本。 */
export interface SessionShortcut {
  id: string;
  /** 规范化按键，如 Ctrl+1 / Alt+P。 */
  keys: string;
  action: SessionShortcutAction;
  /** 本地项目路径、roam 编码、agentKind:model，或 insertText 的插入内容；newSession / openUnread 可为空。 */
  target: string;
}

/** 从当前会话进入新会话页时暂存的目录/模型，供 HomeView 继承。 */
export interface SessionLink { botId: string; requestId: string; allowSubagents?: boolean; safeTitle?: string }

export interface PendingNewSessionSeed {
  cwd: string;
  agentKind: AgentKind;
  model: string;
  mode: string;
  reasoningEffort: string;
  roam: { peerToken: string; folder: string } | null;
  /** 源会话在临时目录里：新会话另建一个临时目录，不继承源目录。 */
  freshScratch: boolean;
  /** 快捷键触发时，聊天记录中选中的引用文本。 */
  quote: string;
  /** 若源会话由自定义终端菜单启动，继承该菜单项 ID（不存在或已删除时为空）。 */
  terminalMenuId?: string;
}

/** 文件侧栏全局偏好：不含按会话记的 open。 */
export interface WorkspaceLayoutPrefs {
  /** 侧栏宽度比例（0–0.7）；null = 自动（默认 480 px）。 */
  widthRatio: number | null;
  minimap: boolean;
  softWrap: boolean;
  mode: "layout" | "files" | "artifacts" | "git" | "browser" | "context" | "memory";
}

export interface Settings {
  claudePath: string;
  /** Devin CLI 可执行文件名或绝对路径（默认 devin），用于终端「Devin CLI」模式与模型列表读取。 */
  devinPath: string;
  /** 空 = 自动查找 Windows 默认安装目录；支持安装目录、WorkBuddy.exe（仅定位内置 CLI）或内置 CodeBuddy CLI 路径。 */
  workbuddyPath: string;
  codexPath: string;
  /** Codex CLI 可执行文件名或绝对路径（默认 `codex`），用于终端「Codex CLI」模式与账号/用量管理。 */
  codexCliPath?: string;
  /** Windows shell 启动 shim（保存后重启应用生效） */
  windowsShellShimEnabled: boolean;
  /** PowerShell 输出按 UTF-8 捕获，避免 GBK 与 UTF-8 解码错配乱码；默认开启。 */
  powershellUtf8Enabled: boolean;
  /** 是否允许 Lyra 自动切换当前项目和工具工作目录；默认开启。 */
  autoChangeProjectEnabled: boolean;
  /** Lyra 循环内推理预算：连续低价值长思考自动降档，出错/收尾回原档；默认关闭。 */
  effortGovernorEnabled: boolean;
  /** Lyra 工具调度器。缺省使用原生工具并发与依赖图。 */
  lyraScheduler?: "default" | "ctf";
  /** 穿越世界线时间线时是否还原 checkpoint 中的工作目录文件 */
  checkpointEnabled: boolean;
  /** 代码上下文检索模式：无 / FastContext。 */
  contextRetrievalMode: "none" | "fast";
  /** Lyra 上下文压缩：模型主动压缩（acp，默认）/ 旧的自动摘要折叠。 */
  contextCompaction: "acp" | "legacy";
  /** 项目记忆固定关闭；保留字段以兼容旧配置。 */
  projectMemoryEnabled: boolean;
  defaultMode: string;
  /** 场景模型：轻量化 / 编码 / 剑来 */
  sceneModels: SceneModels;
  /** 打开文件用的编辑器命令（cursor / code / zed 等） */
  editor: string;
  /** 内嵌终端程序，空为系统默认 shell。 */
  terminalShell: string;
  /** 每项是一个独立的启动参数。 */
  terminalArgs: string[];
  /** 进入终端会话时默认自动执行的命令（留空仅打开 shell）。 */
  terminalInitCommand: string;
  /** 终端字号（px）。 */
  terminalFontSize: number;
  /** 侧边栏右键自定义终端菜单项。 */
  terminalMenuItems: TerminalMenuItem[];
  /** 界面皮肤（标识见 src/themes.ts，空值从前端偏好迁移） */
  theme: string;
  /** 简易模式（面向普通用户）：隐藏模型与项目选择器（统一临时项目与服务端模型）、按时间展示会话。 */
  simpleMode: boolean;
  /** 会话历史展示方式（按项目 / 按时间） */
  historyDisplayMode: "project" | "time";
  /** 团队/漫游中转服务地址（空 = 关闭团队/漫游） */
  relayServer: string;
  /** 团队/漫游身份 token（永久，用以区分每个人） */
  relayToken: string;
  /** 归属的群组（逗号/空格分隔，可多个）；只有相同群组的人能互相看到（空 = 默认群组） */
  relayGroups: string;
  /** 是否启用团队 Skills（通过中转站按群组同步；仅在 /team:<name> 显式使用时生效） */
  teamSkillsEnabled?: boolean;
  /** 允许其他 Nova 通过 Starlink 连接本机（默认关闭）。 */
  starlinkHostEnabled?: boolean;
  /** 最近一次用过的 Starlink 中转地址（空 = 回退 relayServer）。 */
  starlinkServer?: string;
  /** 仅供旧设置无损往返，不影响新会话。 */
  autoMode?: boolean;
  /** 外观 → 文件侧栏的全局偏好；旧版配置可能没有。 */
  workspaceLayout?: WorkspaceLayoutPrefs | null;
  /** 新建会话模型选择器中收藏的模型，键格式为 `<agentKind>:<modelId>` */
  modelFavorites: string[];
  /** 会话快捷键：按键一键切换项目或模型 */
  sessionShortcuts: SessionShortcut[];
  /** Meteor 屏幕标注入口；dev 实例运行时非 dev 实例自动停用 */
  meteorEnabled: boolean;
  /** 系统全局组合键（必须带修饰键）；空表示不设置 */
  meteorShortcut: string;
  /** Meteor 提交时附加最近剪贴板；默认关闭 */
  meteorClipboard?: boolean;
  /** Meteor 星移（StartShift）全局组合键，默认 Alt+V；空值关闭 */
  meteorPasteShortcut?: string;
  /** 剑谱录制开关的全局组合键，默认 Alt+R；空值关闭 */
  jianpuShortcut?: string;
  /** 各模型后端是否启用（关闭后不在新建/切换会话的后端列表里出现） */
  lyraEnabled: boolean;
  /** Google Antigravity CLI（`agy acp`）后端开关 */
  antigravityEnabled: boolean;
  /** Antigravity CLI 可执行文件名或绝对路径（默认 `agy`） */
  antigravityPath: string;
  /** worktree 工作目录根（空 = 应用数据目录下 worktrees/） */
  worktreeDir: string;
  /** 更新通道：正式版或开发版。 */
  updateChannel: "release" | "develop";
  /** 是否自动清理长期未更新的会话 */
  sessionAutoCleanupEnabled: boolean;
  /** 自动清理会话的保留时长（小时） */
  sessionAutoCleanupHours: number;
  /** 标题栏入口，默认关闭；在「设置 → 高级」打开。 */
  knowledgeGraphEnabled: boolean;
  /** 命中这些关键字的模型才附带并行子 agent 工具（spawn_agents）；空 = 全不启用。 */
  subagentModelKeywords: string[];
  /** 无头浏览器开关：开启后 chrome 工具改用带本机登录态与 Nova 扩展的无头 Chrome。 */
  headlessBrowserEnabled: boolean;
  /** 用户自定义追加的环境变量（覆盖同名用户变量），注入 agent 进程。 */
  customEnvVars: Record<string, string>;
  /** 允许受信任的外部 MCP 客户端启动普通 Lyra 会话。 */
  automationMcpSessionsEnabled: boolean;
  showAutomationMcpSessions: boolean;
  /** 本地 Streamable HTTP MCP 监听端口（默认 24680）。 */
  automationMcpPort: number;
  /** 本地 HTTP MCP Bearer 鉴权令牌。 */
  automationMcpToken: string;
}

export interface AutomationMcpStatus {
  enabled: boolean;
  running: boolean;
  port: number;
  url: string;
  token: string;
  executablePath: string;
  error?: string | null;
}

/** 单个已保存的 Antigravity CLI（`agy`）账号元数据（不含敏感令牌）。 */
export interface AntigravityAccount {
  id: string;
  email: string;
  label: string;
  authMethod: string;
  appDataDir: string;
  tierName?: string | null;
  tierId?: string | null;
  addedAt: number;
  lastUsedAt: number;
}

/** 后端推送/返回的 Antigravity 多账号状态快照。 */
export interface AntigravityAccountsSnapshot {
  accounts: AntigravityAccount[];
  activeAccountId: string | null;
  currentEmail: string | null;
  currentAuthMethod: string | null;
  credentialSupported: boolean;
  canInteractiveLogin: boolean;
}

/** 切换、登录或同步 Antigravity 账号后的结果。 */
export interface AntigravityAccountSwitchOutcome {
  snapshot: AntigravityAccountsSnapshot;
  options: ModelOptions | null;
  warning: string | null;
}

/** 批量导出 Antigravity 账号的结果。 */
export interface AntigravityAccountsExportResult {
  exportedCount: number;
  skippedCount: number;
  warnings: string[];
  path: string;
}

/** 批量导入 Antigravity 账号的结果。 */
export interface AntigravityAccountsImportResult {
  snapshot: AntigravityAccountsSnapshot;
  importedCount: number;
  updatedCount: number;
  skippedCount: number;
  warnings: string[];
  activeUpdated: boolean;
}

/** 单个 Antigravity 配额时间窗口桶（如 5h 限额、周限额）。 */
export interface AntigravityQuotaBucket {
  id: string;
  name: string;
  window: string;
  remainingFraction: number;
  remainingPercent: number;
  resetTime?: number | null;
  description?: string | null;
}

/** 单个模型家族配额分组（如 Gemini Models、Claude and GPT models）。 */
export interface AntigravityQuotaGroup {
  name: string;
  description?: string | null;
  buckets: AntigravityQuotaBucket[];
}

/** 当前 Antigravity 账号的配额快照。 */
export interface AntigravityQuotaSnapshot {
  accountId?: string | null;
  fetchedAt: number;
  description?: string | null;
  groups: AntigravityQuotaGroup[];
}

/** 单个已保存的 Codex CLI（`codex`）账号元数据（不含敏感令牌）。 */
export interface CodexAccount {
  id: string;
  email: string;
  label: string;
  authMethod: string;
  planType?: string | null;
  chatgptAccountId?: string | null;
  profileDir: string;
  addedAt: number;
  lastUsedAt: number;
}

/** 后端推送/返回的 Codex 多账号状态快照。 */
export interface CodexAccountsSnapshot {
  accounts: CodexAccount[];
  activeAccountId: string | null;
  currentEmail: string | null;
  currentAuthMethod: string | null;
  canInteractiveLogin: boolean;
}

/** 切换、登录或同步 Codex 账号后的结果。 */
export interface CodexAccountSwitchOutcome {
  snapshot: CodexAccountsSnapshot;
  warning?: string | null;
}

/** 批量导出 Codex 账号的结果。 */
export interface CodexAccountsExportResult {
  exportedCount: number;
  skippedCount: number;
  warnings: string[];
  path: string;
}

/** 批量导入 Codex 账号的结果。 */
export interface CodexAccountsImportResult {
  snapshot: CodexAccountsSnapshot;
  importedCount: number;
  updatedCount: number;
  skippedCount: number;
  warnings: string[];
  activeUpdated: boolean;
}

/** 当前 Codex 账号的配额快照（复用 5h / 周限额分组结构，额外携带订阅档位 planType）。 */
export interface CodexQuotaSnapshot {
  accountId?: string | null;
  fetchedAt: number;
  description?: string | null;
  planType?: string | null;
  groups: AntigravityQuotaGroup[];
}

/** 侧栏无头浏览器面板的一帧：标签列表 + 当前标签画面。 */
export interface HeadlessBrowserView {
  enabled: boolean;
  running?: boolean;
  connected?: boolean;
  /** 启动失败或标签读取失败的原因（面板继续轮询）。 */
  error?: string | null;
  /** 本帧截图失败的原因。 */
  imageError?: string | null;
  /** 登录态同步告警（如真实 Chrome 未连扩展）。 */
  notice?: string | null;
  tabs?: { tag: string; title: string; url: string; active: boolean; loading: boolean }[];
  tabTag?: string | null;
  title?: string | null;
  url?: string | null;
  loading?: boolean | null;
  /** data:image/jpeg;base64 的一帧画面。 */
  image?: string | null;
  /** 目标标签的视口宽高（CSS px）：手动点击的坐标换算基准。 */
  viewportWidth?: number;
  viewportHeight?: number;
  /** 当前焦点是否在输入控件上（含同源 iframe 的浅层探测）。 */
  editable?: boolean;
}

/** 侧栏手动操作（与 Rust `ManualBrowserAction` 一一对应）。 */
export type HeadlessBrowserAction =
  | { action: "click"; x: number; y: number; button?: "left" | "right" | "middle"; clickCount?: number }
  | { action: "pointer"; phase: "down" | "move" | "up"; x: number; y: number }
  | { action: "scroll"; x: number; y: number; deltaX?: number; deltaY: number }
  | { action: "type"; text: string }
  | { action: "press"; key: string }
  | { action: "goto"; url: string }
  | { action: "back" }
  | { action: "forward" }
  | { action: "reload" };

export interface AgentInstructionTarget {
  agentKind: AgentKind;
  label: string;
  path: string;
  status: "inactive" | "pending" | "merged" | "managed" | "conflict" | "error";
  detail: string;
  enabled: boolean;
}

export interface GlobalAgentInstructions {
  content: string;
  path: string;
  targets: AgentInstructionTarget[];
  triggers: PromptTrigger[];
}

/** 提示词触发器：满足 when 时由 Agent 读取 prompt 正文（渐进披露） */
export interface PromptTrigger {
  when: string;
  prompt: string;
}

/** 集中管理的 skill（~/.nova/skills） */
export interface SkillInfo {
  name: string;
  description: string;
  path: string;
}
/** worktree「基于分支」下拉的数据：当前分支 + 本地分支列表 */
export interface BranchList {
  current: string;
  branches: string[];
}

/** 一条已创建的 worktree 记录（设置里的 Worktree 面板手动管理用） */
export interface WorktreeRecord {
  id: string;
  repo: string;
  path: string;
  branch: string;
  threadId?: string | null;
  roaming: boolean;
  /** 分支是否由 Nova 新建；false = 直接检出的用户已有分支，移除时不提供「删分支」 */
  ownedBranch: boolean;
  createdAt: number;
}

/** 团队/漫游：一个允许漫游的目录 */
export interface RoamingFolder {
  path: string;
  name: string;
}

/** 漫游：对端（host）回传的可选模型/模式列表，按其已启用的后端归档。
 *  漫游在对方机器上执行，本机的模型对方不一定有，所以选择器用这份数据。 */
export interface PeerModels {
  /** 对端已启用的后端（按固定展示顺序） */
  backends: AgentKind[];
  /** 各后端的模型/模式选项（缺失的后端为 undefined） */
  options: Partial<Record<AgentKind, ModelOptions | null>>;
}

/** 团队/漫游：在线名单里的一个人 */
export interface Peer {
  token: string;
  name: string;
  online: boolean;
  /** 客户端版本；旧客户端或旧中转站可能未上报。 */
  version?: string;
  /** 中转站返回的归属群组；旧服务端可能缺省。 */
  groups?: string[];
  folders: RoamingFolder[];
  lastSeen: number;
}

/** 中转站连接状态 */
export interface RelayStatus {
  enabled: boolean;
  connected: boolean;
}

/** host 侧：收到的一条待确认漫游请求 */
export interface IncomingRoamRequest {
  reqId: string;
  from: string;
  fromName: string;
  folder: string;
  folderName: string;
  agentKind: AgentKind;
  /** 该目录在本机是否已存在；不存在时允许后会自动创建 */
  folderExists?: boolean;
  /** 发起人随请求带来的首条提示词（审批展示用，便于判断要执行什么） */
  prompt?: string | null;
  /** 对方要求在 worktree 中执行（host 侧确认框据此提示） */
  worktree?: boolean;
  worktreeBranch?: string | null;
  worktreeBase?: string | null;
  model?: string | null;
  mode?: string | null;
  /** 已有会话授权过期后的单轮续期审批。 */
  continuation?: boolean;
}

/** 收到的一条分享 */
export interface IncomingShare {
  id: string;
  from: string;
  fromName: string;
  title: string;
  agentKind: AgentKind;
  items: Item[];
  plan?: PlanEntry[] | null;
  /** 漫游召回自动回传的快照（收件箱标注「召回」并自动弹出） */
  recall?: boolean;
  ts: number;
}

/** 撤销一个文件的改动（回滚到本轮编辑前） */
export interface RevertChange {
  path: string;
  /** null 表示文件原本不存在，撤销 = 删除 */
  oldText: string | null;
  /** 期望的当前内容，用于冲突检测 */
  newText: string;
}

export interface RevertResult {
  reverted: string[];
  conflicts: string[];
  errors: string[];
}

export interface Status {
  connected: boolean;
  agent: { name?: string; title?: string; version?: string } | null;
}

/** 仅展示发布时已经登记的中文摘要，非完整源代码差异清单。 */
export interface UpdateVersionNotes {
  version: string;
  fromVersion?: string;
  rangeComplete: boolean;
  missingPrs: number;
  unknownCommits: number;
  omittedPrs: number;
  summaries: string[];
  sameSource: boolean;
}

export interface UpdateReleaseNotes {
  coversInstalledVersion: boolean;
  entries: UpdateVersionNotes[];
}

/** 更新检查结果 */
export interface UpdateInfo {
  channel?: string;
  current: string;
  latest?: string;
  hasUpdate: boolean;
  /** 是否已静默下载好、可直接重启更新 */
  staged?: boolean;
  /** 实际下载字节大小（增量更新时为补丁大小，否则为完整包大小） */
  size?: number | null;
  downloadUrl?: string;
  /** 完整安装包（.zip）字节大小 */
  fullSize?: number | null;
  /** 匹配的增量补丁（.patch）字节大小；非增量更新时为空 */
  deltaSize?: number | null;
  /** 是否命中增量补丁更新 */
  isDelta?: boolean;
  /** 可选中文更新说明；旧后端或旧发布版本可能不存在 */
  releaseNotes?: UpdateReleaseNotes;
}

export type UpdateProgressPhase =
  | "downloading"
  | "extracting"
  | "patching"
  | "verifying"
  | "ready"
  | "error"
  | "staged"
  | "applying"
  | "restarting";

/** 更新下载/安装进度（update:progress 事件） */
export interface UpdateProgress {
  phase: UpdateProgressPhase;
  downloaded: number;
  total: number | null;
  version: string;
  message?: string;
  /** 当前是否处于增量补丁流程；完整包下载或自动回退后为 false */
  isDelta?: boolean;
}

/** 轮次进行中的实时累计用量（未落库；Turn 落定后由 TurnItem 接管展示） */
export interface LiveUsage extends RequestPricing {
  totalTokens?: number | null;
  inputTokens?: number | null;
  /** 最后一次模型请求实际携带的上下文；不同于当前轮次累计输入。 */
  contextTokens?: number | null;
  outputTokens?: number | null;
  /** 当前模型请求的服务端真实输出速率；仅在 usage 上报时更新。 */
  outputTokensPerSec?: number | null;
  cacheReadTokens?: number | null;
  cacheWriteTokens?: number | null;
}

/** 设置页「用量统计」的一组累计值；input 只算未命中缓存的新增输入，缓存另计。 */
export interface UsageBucket {
  turns: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  total: number;
  /** 记忆消息本身在各次请求里的估算量；旧口径保留。 */
  memory: number;
  /** 记忆消息本身的估算缓存命中量；旧数据沿用旧口径。 */
  memoryCacheRead: number;
  /** 系统提示、工具定义与项目记忆组成的固定前缀，仅累计新口径。 */
  memoryPrefixTokens: number;
  memoryPrefixCacheRead: number;
  /** 已匹配价格的估算美元金额；未定价和缺失用量另计。 */
  costUsd: number;
  unpricedTokens: number;
  unknownRequests: number;
}

/** 按天或按模型分组的用量，name 与 bucket 字段平铺在同一层。 */
export type UsageGroup = UsageBucket & { name: string };

/** 全部会话的 token 用量：总量 + 按天 + 按模型，都按同一个时间窗汇总、按模型总量倒序。 */
export interface UsageStats {
  total: UsageBucket;
  days: UsageGroup[];
  models: UsageGroup[];
  legacyPricingPending: boolean;
}

export type StorageGroupId =
  | "terminalProfiles"
  | "browserAndAutomation"
  | "worktrees"
  | "sessionsAndHistory"
  | "configSkillsAndMemory"
  | "tempAndOther";

export interface StorageSubGroup {
  id: string;
  bytes: number;
}

export interface StorageGroup {
  id: StorageGroupId;
  bytes: number;
  breakdown?: StorageSubGroup[];
  openPath?: string | null;
  worktreeCount?: number | null;
  unlinkedWorktreeCount?: number | null;
}

export type StorageCategory =
  | "headlessBrowserCache"
  | "terminalLogs"
  | "agyRuntimeCache"
  | "staleAutomationDrivers"
  | "staleAgyPatchedBinaries"
  | "orphanSessionDerived"
  | "expiredScreenshots"
  | "expiredCodeIndex"
  | "modelOptionsCache"
  | "agyOrphanConversations"
  | "browserComponentCache"
  | "activeCodeIndex"
  | "currentAgyPatchedBinary"
  | "emptySessionTrash"
  | "staleStagedUpdates";

export type StorageBlockedReason =
  | "browserInUse"
  | "terminalInUse"
  | "sessionRunning"
  | "updateInProgress"
  | "indexIncomplete";

export interface StorageCategoryStats {
  id: StorageCategory;
  cleanableBytes: number;
  fileCount: number;
  itemCount?: number | null;
  blockedBytes: number;
  blockedReason?: StorageBlockedReason | null;
}

export interface StorageOverview {
  totalBytes: number;
  dataDirPath: string;
  scratchDirPath?: string | null;
  downloadsDirPath?: string | null;
  groups: StorageGroup[];
  categories: StorageCategoryStats[];
  scannedAt: number;
  incomplete: boolean;
}

export interface StorageCategoryResult {
  id: StorageCategory;
  removedBytes: number;
  removedFiles: number;
  skippedFiles: number;
  failedFiles: number;
  blockedReason?: StorageBlockedReason | null;
  error?: string | null;
}

export interface StorageCleanupResult {
  removedBytes: number;
  removedFiles: number;
  skippedFiles: number;
  failedFiles: number;
  categories: StorageCategoryResult[];
}

export type UpdateOp =
  | { t: "upsert"; item: Item; presentationOnly?: true }
  | { t: "remove"; itemId: number }
  | { t: "delta"; itemId: number; text: string }
  | { t: "plan"; plan: PlanEntry[] }
  | { t: "proposed_plan"; text: string | null }
  | { t: "mode"; mode: string }
  | { t: "usage"; usage: LiveUsage };

export interface TurnEvent {
  threadId: string;
  running: boolean;
  stopReason?: string | null;
}
