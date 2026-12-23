import type { AgyAskBlock, AgyAskQuestion, AgyBackgroundTask, AgySwarmMember, AgySwarmState, AgyTurn } from "./types";

const SPLIT_RATIO_KEY = "nova:agy-split-ratio";
export const DEFAULT_AGY_SPLIT_RATIO = 2 / 3;

export interface OptimisticAgyTurn {
  id: number;
  prompt: string;
  images?: string[];
  timestamp: number;
  baseTurnCount: number;
}

/** 过滤掉已被真实轮次覆盖的乐观轮次。 */
export function reconcileOptimisticTurns(
  realTurns: AgyTurn[],
  optimistic: OptimisticAgyTurn[],
): OptimisticAgyTurn[] {
  if (optimistic.length === 0) return optimistic;
  return optimistic.filter((item) => realTurns.length < item.baseTurnCount + 1);
}

/** 将真实轮次与未落盘的乐观用户输入合并，供世界线即时渲染。 */
export function mergeAgyTurnsWithOptimistic(
  realTurns: AgyTurn[],
  optimistic: OptimisticAgyTurn[],
): AgyTurn[] {
  const pending = reconcileOptimisticTurns(realTurns, optimistic);
  if (pending.length === 0) return realTurns;
  return [
    ...realTurns,
    ...pending.map((item, i) => ({
      index: realTurns.length + i + 1,
      prompt: item.prompt,
      images: item.images ?? [],
      promptTimestamp: item.timestamp,
      response: null,
      responseTimestamp: null,
      model: null,
      responses: [],
      asks: [],
    })),
  ];
}

export const DEFAULT_AGY_IMAGE_ONLY_PROMPT = "请查看图片";

export interface TerminalSendAttachments {
  nativeImagePaths: string[];
  fallbackPaths: string[];
}

const AGY_NATIVE_IMAGE_EXTS = new Set([
  "png",
  "jpg",
  "jpeg",
  "gif",
  "webp",
  "bmp",
  "tif",
  "tiff",
  "svg",
]);

/** 判断本地文件路径是否属于反重力 CLI（`agy`）原生支持的图片格式。 */
export function isAgyNativeImagePath(path: string): boolean {
  const trimmed = path.trim();
  if (!trimmed || /[\0\r\n\x1b]/.test(trimmed)) return false;
  const slash = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  const base = slash >= 0 ? trimmed.slice(slash + 1) : trimmed;
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot >= base.length - 1) return false;
  return AGY_NATIVE_IMAGE_EXTS.has(base.slice(dot + 1).toLowerCase());
}

/** 将落盘后的附件路径拆分为反重力 CLI 原生图片路径与普通回退路径（保序去重）。 */
export function partitionAgyAttachmentPaths(paths: string[]): TerminalSendAttachments {
  const nativeImagePaths: string[] = [];
  const fallbackPaths: string[] = [];
  const seen = new Set<string>();
  for (const raw of paths) {
    const path = raw.trim();
    if (!path || seen.has(path)) continue;
    seen.add(path);
    if (isAgyNativeImagePath(path)) {
      nativeImagePaths.push(path);
    } else {
      fallbackPaths.push(path);
    }
  }
  return { nativeImagePaths, fallbackPaths };
}

/**
 * 原生图片粘贴完成后组装写入 `agy` 输入框的文本：
 * - 若有回退路径或非图片附件，沿用 `formatTerminalPromptWithPaths`；
 * - 若仅发送原生图片且需要立即提交，自动补最短占位提示 `请查看图片`（避免 `agy` 空输入框按 Enter 不提交）。
 */
export function formatAgyPromptAfterImagePaste(
  text: string,
  pastedImageCount: number,
  fallbackPaths: string[],
  submit: boolean,
): string {
  if (fallbackPaths.length > 0) {
    return formatTerminalPromptWithPaths(text, fallbackPaths);
  }
  const trimmed = text.replace(/\r\n/g, "\n").trim();
  if (trimmed) return trimmed;
  if (pastedImageCount > 0 && submit) return DEFAULT_AGY_IMAGE_ONLY_PROMPT;
  return "";
}

export const TERMINAL_ATTACHMENT_SEPARATOR = "\n\n附件文件：\n";

/** 将用户输入与附件路径合成为适合终端 CLI 的多行提示词。 */
export function formatTerminalPromptWithPaths(text: string, paths: string[]): string {
  const trimmed = text.replace(/\r\n/g, "\n").trim();
  const uniquePaths: string[] = [];
  for (const raw of paths) {
    const path = raw.trim();
    if (path && !uniquePaths.includes(path)) {
      uniquePaths.push(path);
    }
  }
  if (uniquePaths.length === 0) return trimmed;
  const lines = uniquePaths.map((p) => `- ${/\s/.test(p) ? `"${p}"` : p}`);
  if (!trimmed) {
    return `请查看以下附件文件：\n${lines.join("\n")}`;
  }
  return `${trimmed}${TERMINAL_ATTACHMENT_SEPARATOR}${lines.join("\n")}`;
}

export function clampAgySplitRatio(ratio: number): number {
  if (!Number.isFinite(ratio)) return DEFAULT_AGY_SPLIT_RATIO;
  return Math.min(0.72, Math.max(0.25, ratio));
}

export function loadAgySplitRatio(): number {
  try {
    if (typeof localStorage === "undefined") return DEFAULT_AGY_SPLIT_RATIO;
    const raw = localStorage.getItem(SPLIT_RATIO_KEY);
    if (!raw) return DEFAULT_AGY_SPLIT_RATIO;
    return clampAgySplitRatio(Number.parseFloat(raw));
  } catch {
    return DEFAULT_AGY_SPLIT_RATIO;
  }
}

export function saveAgySplitRatio(ratio: number): void {
  try {
    if (typeof localStorage === "undefined") return;
    localStorage.setItem(SPLIT_RATIO_KEY, clampAgySplitRatio(ratio).toFixed(4));
  } catch {
    // 忽略隐私模式或禁用存储场景
  }
}

/** 清洗写入终端 CLI 输入框的纯文本：统一换行为 `\n`，剥离 `\x1b`/NUL/其他 C0 控制符（保留 `\n` 与 `\t`）及 DEL，避免转义/控制字节吞字或清行。 */
export function sanitizeTerminalPromptText(text: string): string {
  return text
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "\n")
    .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g, "");
}

/**
 * 将多行文本编码为适合 Windows ConPTY / 非 bracketed-paste TUI 的字节分块：
 * 每行文本按 UTF-8 字符安全切分，行与行之间输出独立的 2 字节软换行块 `ESC + CR`
 * （`[0x1b, 0x0d]`，与终端键盘 Shift+Enter 的单次写入完全一致），避免中途提前回车提交。
 */
export function encodeSoftMultilineTerminalChunks(
  text: string,
  maxChunkBytes = 32768,
): Uint8Array[] {
  const normalized = sanitizeTerminalPromptText(text);
  if (!normalized) return [];
  const limit = Math.max(4, Math.floor(maxChunkBytes));
  const encoder = new TextEncoder();
  const chunks: Uint8Array[] = [];

  const pushLine = (line: string) => {
    if (!line) return;
    let buf: number[] = [];
    for (const ch of line) {
      const encoded = encoder.encode(ch);
      if (buf.length + encoded.length > limit && buf.length > 0) {
        chunks.push(Uint8Array.from(buf));
        buf = [];
      }
      for (let i = 0; i < encoded.length; i++) {
        buf.push(encoded[i]);
      }
    }
    if (buf.length > 0) {
      chunks.push(Uint8Array.from(buf));
    }
  };

  const lines = normalized.split("\n");
  for (let i = 0; i < lines.length; i++) {
    if (i > 0) {
      chunks.push(new Uint8Array([0x1b, 0x0d]));
    }
    pushLine(lines[i]);
  }
  return chunks;
}

export const TERMINAL_ESC_GUARD_MS = 160;
export const TERMINAL_RESIZE_GUARD_MS = 120;
export const TERMINAL_CONTROL_REPLY_GUARD_MS = 45;

export interface TerminalWriteGuardContext {
  now: number;
  lastCancelAt?: number;
  lastResizeAt?: number;
  lastControlReplyAt?: number;
}

/** 计算向 PTY 写入用户输入前需等待的安全保护延迟（避开 Esc 合并、ConPTY resize 重绘及终端控制应答）。 */
export function computeTerminalWriteGuardDelayMs(ctx: TerminalWriteGuardContext): number {
  const escWait =
    ctx.lastCancelAt && ctx.lastCancelAt > 0
      ? Math.max(0, ctx.lastCancelAt + TERMINAL_ESC_GUARD_MS - ctx.now)
      : 0;
  const resizeWait =
    ctx.lastResizeAt && ctx.lastResizeAt > 0
      ? Math.max(0, ctx.lastResizeAt + TERMINAL_RESIZE_GUARD_MS - ctx.now)
      : 0;
  const replyWait =
    ctx.lastControlReplyAt && ctx.lastControlReplyAt > 0
      ? Math.max(0, ctx.lastControlReplyAt + TERMINAL_CONTROL_REPLY_GUARD_MS - ctx.now)
      : 0;
  return Math.max(escWait, resizeWait, replyWait);
}

export type TerminalOutboundKind = "bareEsc" | "controlReply" | "controlKey" | "userText";

/** 区分终端上行字节流属于裸 Esc、终端自动应答序列、控制键还是用户可见输入。 */
export function classifyTerminalOutboundBytes(data: Uint8Array): TerminalOutboundKind {
  if (data.length === 0) return "controlKey";
  if (data.length === 1) {
    const b = data[0];
    if (b === 0x1b) return "bareEsc";
    if (b < 0x20 || b === 0x7f) return "controlKey";
    return "userText";
  }
  if (data[0] === 0x1b) {
    if (data[1] === 0x5b && data.length >= 3) {
      const tail = data[data.length - 1];
      if (tail === 0x49 || tail === 0x4f || tail === 0x52 || tail === 0x63) {
        return "controlReply";
      }
    }
    if (data[1] === 0x5d) {
      return "controlReply";
    }
    return "controlKey";
  }
  return "userText";
}

/**
 * 判定一段按键字节是否为终端自动应答/焦点回报（而非用户输入）。
 * 多前端共享同一个 PTY 时，只有主视图可以回答这些查询：次视图的应答会作为
 * 裸 ESC / 控制序列注入目标机 CLI 的 stdin，被打断成一次 Esc 取消。
 */
export function isTerminalAutoReplyBytes(data: Uint8Array): boolean {
  if (data.length < 2 || data[0] !== 0x1b) return false;
  // OSC / DCS 应答（含颜色查询回报、DECRQSS 等）。
  if (data[1] === 0x5d || data[1] === 0x50) return true;
  if (data[1] !== 0x5b || data.length < 3) return false;
  const end = data.length - 1;
  const isDigits = (from: number, to: number) => {
    if (from >= to) return false;
    for (let i = from; i < to; i += 1) if (data[i] < 0x30 || data[i] > 0x39) return false;
    return true;
  };
  const isNumberList = (from: number, to: number, needSemicolon: boolean) => {
    if (from >= to) return false;
    let semicolons = 0;
    for (let i = from; i < to; i += 1) {
      const byte = data[i];
      if (byte === 0x3b) {
        semicolons += 1;
        continue;
      }
      if (byte < 0x30 || byte > 0x39) return false;
    }
    return !needSemicolon || semicolons > 0;
  };
  // `?` / `>` 私有前缀 + 数字参数列表
  const privateNumberList = (from: number, to: number, needSemicolon: boolean) => {
    const start = from < to && (data[from] === 0x3f || data[from] === 0x3e) ? from + 1 : from;
    return isNumberList(start, to, needSemicolon);
  };
  switch (data[end]) {
    // 焦点回报必须恰好是 ESC [ I / ESC [ O
    case 0x49:
    case 0x4f:
      return data.length === 3;
    // CPR：ESC [ <row> ; <col> R
    case 0x52:
      return isNumberList(2, end, true);
    // DSR：ESC [ <digits> n
    case 0x6e:
      return isDigits(2, end);
    // DA1/DA2：ESC [ (?|>) <params> c（裸 ESC [ c 是查询，不算应答）
    case 0x63:
      return privateNumberList(2, end, false);
    // 窗口尺寸回报：ESC [ <n> ; <m> t
    case 0x74:
      return isNumberList(2, end, true);
    // DECRPM：ESC [ ? <params> $ y
    case 0x79:
      return data[end - 1] === 0x24 && privateNumberList(2, end - 1, false);
    // Kitty 键盘查询应答必以 `?` 开头；用户按键是 ESC [ <keycode> ; <mods> u
    case 0x75:
      return data[2] === 0x3f && isNumberList(3, end, false);
    default:
      return false;
  }
}

/** 按 Unicode 码点比对已发送文本与落盘首轮输入，判定是否仅丢失了第一个字符。 */
export function detectDroppedFirstChar(sentPrompt: string, actualPrompt: string): boolean {
  const sentNorm = sentPrompt.replace(/\r\n/g, "\n").replace(/\r/g, "\n").trim();
  const actualNorm = actualPrompt.replace(/\r\n/g, "\n").replace(/\r/g, "\n").trim();
  if (!sentNorm || !actualNorm || actualNorm === sentNorm) return false;
  const chars = Array.from(sentNorm);
  if (chars.length < 2) return false;
  return actualNorm === chars.slice(1).join("");
}

export interface AgyAskSubmissionItem {
  selectedIndices: number[];
  customText: string;
  skipped?: boolean;
}

export type TerminalKeyStep =
  | { kind: "bytes"; bytes: Uint8Array; delayAfterMs?: number }
  | { kind: "text"; text: string; delayAfterMs?: number };

const KEY_UP = new Uint8Array([0x1b, 0x5b, 0x41]);
const KEY_DOWN = new Uint8Array([0x1b, 0x5b, 0x42]);
const KEY_ENTER = new Uint8Array([0x0d]);
const KEY_ESC = new Uint8Array([0x1b]);
const KEY_SPACE = new Uint8Array([0x20]);

function digitBytes(oneBased: number): Uint8Array {
  return new Uint8Array([0x30 + oneBased]);
}

function pushMoveSteps(steps: TerminalKeyStep[], from: number, to: number): void {
  const delta = to - from;
  if (delta === 0) return;
  const bytes = delta > 0 ? KEY_DOWN : KEY_UP;
  const count = Math.abs(delta);
  for (let i = 0; i < count; i++) {
    steps.push({ kind: "bytes", bytes, delayAfterMs: 25 });
  }
}

/** 跳过尾部无内容空轮次，在最新有效轮次尚无更晚最终文本结论时返回其待回答提问块。 */
export function findActivePendingAgyAsk(turns: AgyTurn[]): AgyAskBlock | null {
  if (turns.length === 0) return null;
  let candidate: AgyTurn | null = null;
  for (let i = turns.length - 1; i >= 0; i--) {
    const turn = turns[i];
    if (!turn) continue;
    const hasPrompt = !!turn.prompt?.trim() || (turn.images?.length ?? 0) > 0;
    const hasAsks = (turn.asks?.length ?? 0) > 0;
    const hasResponses = (turn.responses?.length ?? 0) > 0 || !!turn.response;
    const hasTasks = (turn.backgroundTasks?.length ?? 0) > 0;
    if (hasPrompt || hasAsks || hasResponses || hasTasks) {
      candidate = turn;
      break;
    }
  }
  if (!candidate) return null;
  const asks = candidate.asks ?? [];
  let pending: AgyAskBlock | null = null;
  for (let i = asks.length - 1; i >= 0; i--) {
    if (asks[i]?.status === "pending") {
      pending = asks[i];
      break;
    }
  }
  if (!pending) return null;
  const responses = candidate.responses ?? [];
  if (responses.length > 0) {
    return responses.some((r) => r.stepIndex > pending!.stepIndex) ? null : pending;
  }
  return candidate.response ? null : pending;
}

/** 为全部问题生成逐题按 Esc 跳过的终端按键序列（间隔 > 50ms 以避开 BubbleTea ESC 序列合并）。 */
export function buildAgyAskSkipSteps(questionCount: number): TerminalKeyStep[] {
  const count = Math.max(0, Math.floor(questionCount));
  return Array.from({ length: count }, () => ({
    kind: "bytes" as const,
    bytes: KEY_ESC,
    delayAfterMs: 90,
  }));
}

/** Devin CLI 运行中按两次 Esc 中断（`Cancel agent (esc twice)`），间隔 > 50ms 避开 ConPTY/crossterm 序列合并。 */
export function buildDevinCancelSteps(): TerminalKeyStep[] {
  return [
    { kind: "bytes", bytes: KEY_ESC, delayAfterMs: 95 },
    { kind: "bytes", bytes: KEY_ESC },
  ];
}

/** 根据 `agy` TUI `AskQuestionModel` 的状态机将结构化回答编码为有序 PTY 键位步骤。 */
export function buildAgyAskKeySteps(
  questions: Pick<AgyAskQuestion, "options" | "isMultiSelect">[],
  submissions: AgyAskSubmissionItem[],
): TerminalKeyStep[] {
  const steps: TerminalKeyStep[] = [];
  for (let qi = 0; qi < questions.length; qi++) {
    const q = questions[qi];
    const sub = submissions[qi];
    const optionCount = q.options.length;
    const validSelected: number[] = [];
    for (const idx of sub?.selectedIndices ?? []) {
      if (Number.isInteger(idx) && idx >= 0 && idx < optionCount && !validSelected.includes(idx)) {
        validSelected.push(idx);
      }
    }
    const custom = (sub?.customText ?? "").replace(/\r\n/g, "\n").replace(/\r/g, "\n").trim();

    if (sub?.skipped || (validSelected.length === 0 && !custom)) {
      steps.push({ kind: "bytes", bytes: KEY_ESC, delayAfterMs: 90 });
      continue;
    }

    if (!q.isMultiSelect) {
      if (validSelected.length > 0) {
        const idx = validSelected[0];
        if (idx < 9) {
          steps.push({ kind: "bytes", bytes: digitBytes(idx + 1), delayAfterMs: 85 });
        } else {
          pushMoveSteps(steps, 0, idx);
          steps.push({ kind: "bytes", bytes: KEY_ENTER, delayAfterMs: 85 });
        }
      } else {
        if (optionCount < 9) {
          steps.push({ kind: "bytes", bytes: digitBytes(optionCount + 1), delayAfterMs: 150 });
        } else {
          pushMoveSteps(steps, 0, optionCount);
          steps.push({ kind: "bytes", bytes: KEY_ENTER, delayAfterMs: 150 });
        }
        steps.push({ kind: "text", text: custom, delayAfterMs: 100 });
        steps.push({ kind: "bytes", bytes: KEY_ENTER, delayAfterMs: 150 });
      }
      continue;
    }

    const sorted = [...validSelected].sort((a, b) => a - b);
    let cursor = 0;
    for (const idx of sorted) {
      if (idx < 9) {
        steps.push({ kind: "bytes", bytes: digitBytes(idx + 1), delayAfterMs: 45 });
      } else {
        pushMoveSteps(steps, cursor, idx);
        steps.push({ kind: "bytes", bytes: KEY_SPACE, delayAfterMs: 45 });
      }
      cursor = idx;
    }
    if (custom) {
      if (optionCount < 9) {
        steps.push({ kind: "bytes", bytes: digitBytes(optionCount + 1), delayAfterMs: 150 });
      } else {
        pushMoveSteps(steps, cursor, optionCount);
        steps.push({ kind: "bytes", bytes: KEY_ENTER, delayAfterMs: 150 });
      }
      steps.push({ kind: "text", text: custom, delayAfterMs: 100 });
      steps.push({ kind: "bytes", bytes: KEY_ENTER, delayAfterMs: 150 });
    } else {
      steps.push({ kind: "bytes", bytes: KEY_ENTER, delayAfterMs: 90 });
    }
  }
  return steps;
}

export interface DerivedAgyBackgroundTask {
  id: string;
  shortId: string;
  command: string;
  running: boolean;
  startedAt: number | null;
  status: "running" | "completed" | "cancelled" | "failed";
}

function normalizeAgyBackgroundStatus(
  raw: string | null | undefined,
  running: boolean,
): DerivedAgyBackgroundTask["status"] {
  if (running) return "running";
  if (raw === "cancelled" || raw === "canceled") return "cancelled";
  if (raw === "failed" || raw === "error") return "failed";
  return "completed";
}

function isAgyOneShotTimerCommand(command: string): boolean {
  const trimmed = command.trim();
  return /^timer:/i.test(trimmed) && trimmed.slice(6).trim().length > 0;
}

/**
 * 汇总 Antigravity CLI 会话当前需要展示的后台任务（参考 Nova 原生后台任务面板规则）：
 * - 任何仍在运行中的后台任务即使跨轮次也会保持显示；
 * - 仅在会话运行中或仍有运行中后台任务时，附带展示最近一轮已结束的后台任务供展开查看；
 * - 若终端已退出或实时状态快照明确汇报 `taskCount === 0`，自动收敛掉残留的运行中状态；
 * - 若实时 `liveTaskCount` 小于 transcript 中标记为运行中的任务数，优先结算已过期的一次性计时器与最旧任务；
 * - 若实时状态快照汇报的运行中任务数大于 transcript 已落盘数（例如 Ctrl+B 刚转入后台），
 *   补充占位条目，确保面板与终端底部状态栏同步可见。
 */
export function deriveAgyBackgroundTasks(
  turns: readonly AgyTurn[],
  options: {
    running: boolean;
    terminalReady: boolean;
    liveTaskCount?: number | null;
  },
): DerivedAgyBackgroundTask[] {
  const byId = new Map<string, { task: DerivedAgyBackgroundTask; turnIndex: number }>();
  const lastTurnIdx = turns.length - 1;
  const forceSettled = !options.terminalReady || options.liveTaskCount === 0;

  for (let i = 0; i < turns.length; i += 1) {
    const list: readonly AgyBackgroundTask[] = turns[i]?.backgroundTasks ?? [];
    for (const raw of list) {
      if (!raw?.id) continue;
      const isRunning = !forceSettled && !!raw.running;
      const shortId = (raw.shortId || raw.id.split("/").pop() || raw.id).trim();
      const startedAt =
        typeof raw.startedAt === "number" && Number.isFinite(raw.startedAt) && raw.startedAt > 0
          ? raw.startedAt
          : null;
      byId.set(raw.id, {
        turnIndex: i,
        task: {
          id: raw.id,
          shortId,
          command: (raw.command ?? "").trim(),
          running: isRunning,
          startedAt,
          status: normalizeAgyBackgroundStatus(raw.status, isRunning),
        },
      });
    }
  }

  let runningEntries: { task: DerivedAgyBackgroundTask; turnIndex: number }[] = [];
  const latestTurnFinished: DerivedAgyBackgroundTask[] = [];
  for (const entry of byId.values()) {
    if (entry.task.running) {
      runningEntries.push(entry);
    } else if (entry.turnIndex === lastTurnIdx) {
      latestTurnFinished.push(entry.task);
    }
  }

  const liveCount =
    options.terminalReady && typeof options.liveTaskCount === "number" && options.liveTaskCount > 0
      ? Math.floor(options.liveTaskCount)
      : 0;
  if (liveCount > 0 && runningEntries.length > liveCount) {
    const excess = runningEntries.length - liveCount;
    const settledIds = new Set(
      runningEntries
        .map((entry, order) => ({
          entry,
          order,
          isTimer: isAgyOneShotTimerCommand(entry.task.command),
          startedAt: entry.task.startedAt ?? 0,
        }))
        .sort(
          (a, b) =>
            Number(b.isTimer) - Number(a.isTimer) ||
            a.startedAt - b.startedAt ||
            a.entry.turnIndex - b.entry.turnIndex ||
            a.order - b.order,
        )
        .slice(0, excess)
        .map((x) => x.entry.task.id),
    );
    const kept: { task: DerivedAgyBackgroundTask; turnIndex: number }[] = [];
    for (const entry of runningEntries) {
      if (settledIds.has(entry.task.id)) {
        entry.task.running = false;
        entry.task.status = "completed";
        if (entry.turnIndex === lastTurnIdx) {
          latestTurnFinished.push(entry.task);
        }
      } else {
        kept.push(entry);
      }
    }
    runningEntries = kept;
  }

  const runningTasks = runningEntries.map((entry) => entry.task);
  if (liveCount > runningTasks.length) {
    const missing = liveCount - runningTasks.length;
    for (let i = 0; i < missing; i += 1) {
      const idx = i + 1;
      runningTasks.push({
        id: `live-bg-${idx}`,
        shortId: missing === 1 ? "后台" : `后台${idx}`,
        command: "后台任务运行中（点击管理在终端打开 /tasks）",
        running: true,
        startedAt: null,
        status: "running",
      });
    }
  }

  const showFinished = options.running || runningTasks.length > 0;
  const merged = showFinished ? [...runningTasks, ...latestTurnFinished] : [];
  return merged.sort(
    (a, b) =>
      Number(b.running) - Number(a.running) ||
      (a.startedAt ?? Number.MAX_SAFE_INTEGER) - (b.startedAt ?? Number.MAX_SAFE_INTEGER) ||
      a.id.localeCompare(b.id),
  );
}

/** 与后端 threads::CLI_TURN_ITEM_STRIDE 保持一致，用于 CLI 终端会话搜索命中定位。 */
export const CLI_TURN_ITEM_STRIDE = 100_000;

export function cliTurnUserItemId(turnIndex: number): number {
  return turnIndex * CLI_TURN_ITEM_STRIDE;
}

export function cliTurnResponseItemId(turnIndex: number, responseIndex: number): number {
  const safeIdx = Math.min(Math.max(0, Math.floor(responseIndex)), CLI_TURN_ITEM_STRIDE - 2);
  return turnIndex * CLI_TURN_ITEM_STRIDE + 1 + safeIdx;
}

export function parseCliTurnItemId(
  itemId: number,
):
  | { turnIndex: number; kind: "user" }
  | { turnIndex: number; kind: "response"; responseIndex: number }
  | null {
  if (!Number.isSafeInteger(itemId) || itemId < CLI_TURN_ITEM_STRIDE) return null;
  const turnIndex = Math.floor(itemId / CLI_TURN_ITEM_STRIDE);
  const offset = itemId % CLI_TURN_ITEM_STRIDE;
  if (offset === 0) return { turnIndex, kind: "user" };
  return { turnIndex, kind: "response", responseIndex: offset - 1 };
}

/**
 * Windows ConPTY（尤其是 Windows 10 inbox conhost）会吞掉 `\x1b[?1049h` 与 `\x1b[?1000h` 鼠标追踪，
 * 导致 altscreen 下的 agy 无法收到原生 SGR 滚轮事件。此时将滚轮累计换算为 agy 的半页翻页快捷键
 * `Shift+Up` (`\x1b[1;2A`) / `Shift+Down` (`\x1b[1;2B`)。
 */
export const ALT_SCREEN_WHEEL_STEP_PX = 80;
export const ALT_SCREEN_WHEEL_IDLE_MS = 250;
export const ALT_SCREEN_WHEEL_MAX_BURST = 3;
export const ALT_SCREEN_SCROLL_UP_BYTES = new Uint8Array([0x1b, 0x5b, 0x31, 0x3b, 0x32, 0x41]);
export const ALT_SCREEN_SCROLL_DOWN_BYTES = new Uint8Array([0x1b, 0x5b, 0x31, 0x3b, 0x32, 0x42]);
/** 反重力 CLI 蜂群看板切换快捷键：Alt+S（ESC + 's'）。 */
export const AGY_SWARM_BOARD_SHORTCUT_BYTES = new Uint8Array([0x1b, 0x73]);

const AGY_SWARM_SUBCOMMANDS = new Set([
  "board",
  "status",
  "dismiss",
  "kill",
  "help",
  "models",
  "model",
  "title",
]);

const AGY_UI_SLASH_COMMANDS = new Set([
  "/model",
  "/models",
  "/agents",
  "/artifact",
  "/diff",
  "/config",
  "/changelog",
  "/clear",
  "/tasks",
  "/help",
  "/exit",
  "/quit",
  "/compact",
  "/status",
  "/resume",
  "/settings",
  "/mcp",
  "/login",
  "/logout",
  "/cost",
  "/usage",
  "/theme",
  "/vim",
  "/copy",
  // Devin CLI 常见控制类斜杠命令（带参数时同样属于界面/会话控制，不启动模型对话轮次）
  "/shortcuts",
  "/billing",
  "/context",
  "/session-stats",
  "/workspace",
  "/add-dir",
  "/undo-add-dir",
  "/remove-dir",
  "/rename",
  "/share",
  "/bug",
  "/new",
  "/cloud",
]);

/**
 * 判断输入是否为纯 CLI 控制类斜杠命令（不产生对话轮次、不应进入提示词队列或乐观气泡）：
 * `/model`、`/tasks`、`/swarm board` 等返回 true；
 * 携带实际任务内容的技能调用（如 `/swarm 排查性能`、`/plan 重构方案`）返回 false。
 */
export function isAgySlashUiCommand(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/")) return false;
  const parts = trimmed.split(/\s+/);
  const cmd = parts[0]?.toLowerCase() ?? "";
  const rest = parts.slice(1);
  if (cmd === "/swarm") {
    if (rest.length === 0) return true;
    return AGY_SWARM_SUBCOMMANDS.has(rest[0].toLowerCase());
  }
  if (rest.length === 0) return true;
  return AGY_UI_SLASH_COMMANDS.has(cmd);
}

export interface DerivedAgySwarmDisplay {
  title: string;
  goalLine: string | null;
  postCount: number;
  activeWorkers: number;
  waitingWorkers: number;
  totalWorkers: number;
  workers: AgySwarmMember[];
  auxMembers: AgySwarmMember[];
  latestPost: AgySwarmState["latestPost"];
}

/** 将磁盘蜂群快照与实时终端状态收敛为展示模型，避免退出或全部完成后残留运行中状态。 */
export function deriveAgySwarmDisplay(
  swarm: AgySwarmState | null | undefined,
  options: {
    terminalReady: boolean;
    liveSubagentCount?: number | null;
  },
): DerivedAgySwarmDisplay | null {
  if (!swarm) return null;
  const forceSettled = !options.terminalReady || options.liveSubagentCount === 0;
  const workers: AgySwarmMember[] = [];
  const auxMembers: AgySwarmMember[] = [];
  for (const member of swarm.members ?? []) {
    if (member.role === "coordinator") continue;
    let state = member.state;
    if (!options.terminalReady && (state === "working" || state === "waiting")) {
      state = "stopped";
    } else if (forceSettled && state === "working") {
      state = "waiting";
    }
    const normalized: AgySwarmMember = { ...member, state };
    if (member.isAux) auxMembers.push(normalized);
    else workers.push(normalized);
  }
  const activeFromMembers = workers.filter((m) => m.state === "working").length;
  const liveCount =
    options.terminalReady && typeof options.liveSubagentCount === "number" && options.liveSubagentCount > 0
      ? Math.floor(options.liveSubagentCount)
      : 0;
  const activeWorkers = forceSettled ? 0 : Math.max(activeFromMembers, liveCount);
  const waitingWorkers = workers.filter((m) => m.state === "waiting").length;
  const totalWorkers = workers.filter((m) => m.state !== "killed").length;
  const title = (swarm.title || swarm.goalTitle || "蜂群协作").trim();
  const goalLine = (swarm.goalLine || (swarm.title && swarm.goalTitle && swarm.goalTitle !== swarm.title ? swarm.goalTitle : null)) ?? null;
  return {
    title,
    goalLine,
    postCount: Math.max(0, Math.floor(swarm.postCount || 0)),
    activeWorkers,
    waitingWorkers,
    totalWorkers,
    workers,
    auxMembers,
    latestPost: swarm.latestPost ?? null,
  };
}

export interface AltScreenWheelState {
  accumPx: number;
  lastAt: number;
}

export function consumeAltScreenWheelDelta(
  state: AltScreenWheelState,
  event: { deltaY: number; deltaMode?: number; now: number },
): number {
  const { deltaY, deltaMode = 0, now } = event;
  if (!Number.isFinite(deltaY) || deltaY === 0) return 0;
  const deltaPx = deltaMode === 1 ? deltaY * 32 : deltaMode === 2 ? deltaY * 320 : deltaY;
  if (now - state.lastAt > ALT_SCREEN_WHEEL_IDLE_MS || state.accumPx * deltaPx < 0) {
    state.accumPx = 0;
  }
  state.lastAt = now;
  state.accumPx += deltaPx;
  const rawSteps = Math.trunc(state.accumPx / ALT_SCREEN_WHEEL_STEP_PX);
  if (rawSteps === 0) return 0;
  const clamped = Math.max(-ALT_SCREEN_WHEEL_MAX_BURST, Math.min(ALT_SCREEN_WHEEL_MAX_BURST, rawSteps));
  if (clamped !== rawSteps) {
    state.accumPx = 0;
  } else {
    state.accumPx -= clamped * ALT_SCREEN_WHEEL_STEP_PX;
  }
  return clamped;
}
