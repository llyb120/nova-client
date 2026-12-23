import {
  CLI_TURN_ITEM_STRIDE,
  cliTurnResponseItemId,
  cliTurnUserItemId,
} from "./agyTerminalPrompt";
import type { Group } from "./components/TurnGroup";
import type { AgyAgentPhase } from "./components/TerminalAgyConversation";
import type {
  AgyAskBlock,
  AgyProcessItem,
  AgyTurn,
  AssistantItem,
  Item,
  PromptImage,
  ThoughtItem,
  ToolContent,
  ToolItem,
  TurnItem,
  UserItem,
} from "./types";

const PROCESS_ITEM_OFFSET = 50_000;
const TURN_MARKER_OFFSET = 99_999;

function guessImageMime(path: string): string {
  const ext = path.split(".").pop()?.toLowerCase() ?? "";
  switch (ext) {
    case "png":
      return "image/png";
    case "jpg":
    case "jpeg":
    case "jfif":
      return "image/jpeg";
    case "gif":
      return "image/gif";
    case "webp":
      return "image/webp";
    case "bmp":
      return "image/bmp";
    case "svg":
      return "image/svg+xml";
    case "avif":
      return "image/avif";
    case "tif":
    case "tiff":
      return "image/tiff";
    default:
      return "application/octet-stream";
  }
}

function localPathToFileUri(path: string): string {
  const normalized = path.replace(/\\/g, "/");
  if (normalized.startsWith("file://")) return normalized;
  const encoded = normalized
    .split("/")
    .map((seg, idx) => (idx === 0 && /^[A-Za-z]:$/.test(seg) ? seg : encodeURIComponent(seg)))
    .join("/");
  return /^[A-Za-z]:\//.test(normalized)
    ? `file:///${encoded}`
    : `file://${encoded.startsWith("/") ? encoded : `/${encoded}`}`;
}

function imagePathsToPromptImages(paths?: string[]): PromptImage[] | undefined {
  if (!paths || paths.length === 0) return undefined;
  return paths.map((p) => {
    const base = p.split(/[\\/]/).pop() || "附件";
    return {
      name: base,
      mimeType: guessImageMime(p),
      uri: localPathToFileUri(p),
    };
  });
}

function processItemToTranscriptItem(
  turnIndex: number,
  procIdx: number,
  proc: AgyProcessItem,
  fallbackTs: number,
  turnClosed: boolean,
): Item | null {
  const id = turnIndex * CLI_TURN_ITEM_STRIDE + PROCESS_ITEM_OFFSET + Math.min(procIdx, 49_990);
  const ts = proc.timestamp || fallbackTs;
  if (proc.itemType === "thought") {
    const text = (proc.title ?? "").trim();
    if (!text) return null;
    const thought: ThoughtItem = {
      type: "thought",
      id,
      text,
      ts,
    };
    return thought;
  }
  if (proc.itemType === "note") {
    const text = (proc.title ?? "").trim();
    if (!text) return null;
    const note: AssistantItem = {
      type: "assistant",
      id,
      text,
      ts,
    };
    return note;
  }
  if (proc.itemType === "tool") {
    const content: ToolContent[] = [];
    if (proc.outputPreview && proc.outputPreview.trim()) {
      content.push({
        type: "content",
        content: { type: "text", text: proc.outputPreview },
      });
    }
    const rawStatus = proc.status || "completed";
    const status = turnClosed && rawStatus === "in_progress" ? "completed" : rawStatus;
    const rawOutput =
      typeof proc.durationMs === "number" && Number.isFinite(proc.durationMs)
        ? { durationMs: proc.durationMs }
        : undefined;
    const tool: ToolItem = {
      type: "tool",
      id,
      ts,
      toolCallId: proc.id,
      title: proc.title || "工具调用",
      kind: proc.kind || "other",
      status,
      content,
      locations: (proc.locations ?? []).map((loc) => ({
        path: loc.path,
        line: loc.line ?? undefined,
      })),
      rawInput: proc.inputPreview || undefined,
      rawOutput,
    };
    return tool;
  }
  return null;
}

export interface CliTurnsAdapterOptions {
  running: boolean;
  phase?: AgyAgentPhase | null;
}

function sameImages(a?: PromptImage[], b?: PromptImage[]): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].name !== b[i].name || a[i].mimeType !== b[i].mimeType || a[i].uri !== b[i].uri) {
      return false;
    }
  }
  return true;
}

function sameUserItem(a?: UserItem, b?: UserItem): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.id === b.id && a.text === b.text && a.ts === b.ts && sameImages(a.images, b.images);
}

function sameToolContent(a: ToolContent[], b: ToolContent[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const ca = a[i], cb = b[i];
    if (ca.type !== cb.type) return false;
    if (ca.type === "content" && cb.type === "content") {
      const ta = (ca.content as { text?: string } | undefined)?.text;
      const tb = (cb.content as { text?: string } | undefined)?.text;
      if (ta !== tb) return false;
    }
  }
  return true;
}

function sameToolLocations(a: ToolItem["locations"], b: ToolItem["locations"]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].path !== b[i].path || a[i].line !== b[i].line) return false;
  }
  return true;
}

function sameBodyItem(a: Item, b: Item): boolean {
  if (a === b) return true;
  if (a.type !== b.type || a.id !== b.id || a.ts !== b.ts) return false;
  if (a.type === "thought" && b.type === "thought") return a.text === b.text;
  if (a.type === "assistant" && b.type === "assistant") return a.text === b.text;
  if (a.type === "tool" && b.type === "tool") {
    const durA = (a.rawOutput as { durationMs?: number } | undefined)?.durationMs;
    const durB = (b.rawOutput as { durationMs?: number } | undefined)?.durationMs;
    return (
      a.toolCallId === b.toolCallId &&
      a.title === b.title &&
      a.kind === b.kind &&
      a.status === b.status &&
      a.rawInput === b.rawInput &&
      durA === durB &&
      sameToolLocations(a.locations, b.locations) &&
      sameToolContent(a.content, b.content)
    );
  }
  return false;
}

function sameTurnItem(a?: TurnItem, b?: TurnItem): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.id === b.id &&
    a.ts === b.ts &&
    a.durationMs === b.durationMs &&
    a.inputTokens === b.inputTokens &&
    a.outputTokens === b.outputTokens &&
    a.cacheReadTokens === b.cacheReadTokens &&
    a.totalTokens === b.totalTokens &&
    a.actualModel === b.actualModel &&
    a.stopReason === b.stopReason
  );
}

function sameCliGroup(a: Group | undefined, b: Group): boolean {
  if (!a) return false;
  if (
    a.preAskBodyCount !== b.preAskBodyCount ||
    !sameUserItem(a.user, b.user) ||
    !sameTurnItem(a.turn, b.turn) ||
    a.body.length !== b.body.length
  ) {
    return false;
  }
  for (let i = 0; i < a.body.length; i++) {
    if (!sameBodyItem(a.body[i], b.body[i])) return false;
  }
  return true;
}

/**
 * 将托管 CLI（反重力 / Codex / Devin）的结构化轮次与实时过程步骤，
 * 1:1 投影为 Nova 正常聊天页（HtmlTranscript / HtmlTurn）消费的标准 Group[]。
 *
 * 传入上一次的 `prev` 时，对未变化的轮次严格复用旧 Group 引用（与普通聊天页 `groupItems`
 * 一致），防止阶段切换或尾轮增量更新把所有屏外轮次的已测高度重置回 240px 估算值导致滚动条跳动。
 */
export function cliTurnsToGroups(
  turns: AgyTurn[],
  options: CliTurnsAdapterOptions,
  prev: Group[] = [],
): Group[] {
  const total = turns.length;
  let allReused = prev.length === total;
  const result = turns.map((turn, idx) => {
    const prevGroup = prev[idx];
    const isLast = idx === total - 1;
    const hasPendingAsk = (turn.asks ?? []).some((a) => a.status === "pending");
    const turnActive = isLast && (options.running || hasPendingAsk);
    const turnClosed = !turnActive;

    const user: UserItem = {
      type: "user",
      id: cliTurnUserItemId(turn.index),
      text: turn.prompt,
      ts: turn.promptTimestamp || 0,
      images: imagePathsToPromptImages(turn.images),
    };

    const { beforeConclusion } = partitionCliTurnAsks(turn);
    const lastBeforeAskStep =
      beforeConclusion.length > 0
        ? beforeConclusion.reduce((max, a) => (a.stepIndex > max ? a.stepIndex : max), -Infinity)
        : null;

    const preAskItems: Item[] = [];
    const postAskItems: Item[] = [];
    const processItems = turn.processItems ?? [];
    for (let pIdx = 0; pIdx < processItems.length; pIdx++) {
      const proc = processItems[pIdx];
      const mapped = processItemToTranscriptItem(
        turn.index,
        pIdx,
        proc,
        turn.promptTimestamp || 0,
        turnClosed,
      );
      if (!mapped) continue;
      if (lastBeforeAskStep !== null && (proc.stepIndex ?? 0) <= lastBeforeAskStep) {
        preAskItems.push(mapped);
      } else {
        postAskItems.push(mapped);
      }
    }

    const turnResponses =
      (turn.responses?.length ?? 0) > 0
        ? turn.responses!
        : turn.response
          ? [
              {
                stepIndex: 0,
                text: turn.response,
                timestamp: turn.responseTimestamp,
                model: turn.model,
              },
            ]
          : [];

    for (let rIdx = 0; rIdx < turnResponses.length; rIdx++) {
      const resp = turnResponses[rIdx];
      if (!resp.text?.trim()) continue;
      const assistant: AssistantItem = {
        type: "assistant",
        id: cliTurnResponseItemId(turn.index, rIdx),
        text: resp.text,
        ts: resp.timestamp || turn.responseTimestamp || turn.promptTimestamp || 0,
      };
      const respStep = resp.stepIndex > 0 ? resp.stepIndex : Infinity;
      if (lastBeforeAskStep !== null && respStep <= lastBeforeAskStep) {
        preAskItems.push(assistant);
      } else {
        postAskItems.push(assistant);
      }
    }

    if (turnActive && postAskItems.length === 0 && !hasPendingAsk) {
      const placeholderId = turn.index * CLI_TURN_ITEM_STRIDE + PROCESS_ITEM_OFFSET + 49_995;
      const prevTail = prevGroup?.body.at(-1);
      const prevPlaceholder = prevTail?.id === placeholderId ? prevTail : undefined;
      const thinking: ThoughtItem = {
        type: "thought",
        id: placeholderId,
        text: "思考中…",
        ts: turn.promptTimestamp || prevPlaceholder?.ts || Date.now(),
      };
      postAskItems.push(thinking);
    }

    const body: Item[] =
      lastBeforeAskStep !== null ? [...preAskItems, ...postAskItems] : postAskItems;
    const preAskBodyCount = lastBeforeAskStep !== null ? preAskItems.length : undefined;

    let turnMarker: TurnItem | undefined;
    if (turnClosed && (body.length > 0 || turn.responseTimestamp)) {
      const startTs = turn.promptTimestamp || 0;
      const endTs =
        turn.responseTimestamp ||
        turnResponses.at(-1)?.timestamp ||
        processItems.at(-1)?.timestamp ||
        startTs;
      const durationMs = startTs > 0 && endTs >= startTs ? endTs - startTs : 0;
      const inputTokens = turn.inputTokens ?? null;
      const outputTokens = turn.outputTokens ?? null;
      const cacheReadTokens = turn.cacheReadTokens ?? null;
      const totalTokens =
        inputTokens != null || outputTokens != null || cacheReadTokens != null
          ? (inputTokens ?? 0) + (outputTokens ?? 0) + (cacheReadTokens ?? 0)
          : null;
      turnMarker = {
        type: "turn",
        id: turn.index * CLI_TURN_ITEM_STRIDE + TURN_MARKER_OFFSET,
        ts: endTs,
        durationMs,
        inputTokens: inputTokens != null ? inputTokens + (cacheReadTokens ?? 0) : null,
        outputTokens,
        cacheReadTokens,
        totalTokens,
        actualModel: turn.model ?? turnResponses.at(-1)?.model ?? null,
        stopReason: isLast && options.phase === "error" ? "error" : "end_turn",
      };
    }

    const built: Group = {
      user,
      body,
      turn: turnMarker,
      ...(preAskBodyCount !== undefined ? { preAskBodyCount } : {}),
    };
    if (prevGroup && sameCliGroup(prevGroup, built)) {
      return prevGroup;
    }
    allReused = false;
    return built;
  });
  return allReused ? prev : result;
}

/**
 * 按时间序切分同一轮内的 `ask_question` 卡片：
 * - 已完成（已回答 / 已取消）且不晚于本轮最新回复步骤的卡片归入 `beforeConclusion`，
 *   保证用户作答后 CLI 继续生成的结论始终展示在提问卡片下方，避免被卡片遮挡在底部之上；
 * - 仍待回答（`pending`）或晚于最后一条回复步骤触发的卡片归入 `afterConclusion`，固定在轮次最底部。
 */
export function partitionCliTurnAsks(
  turn: Pick<AgyTurn, "asks" | "responses" | "response"> | undefined,
): {
  beforeConclusion: AgyAskBlock[];
  afterConclusion: AgyAskBlock[];
} {
  const asks = turn?.asks ?? [];
  if (asks.length === 0) {
    return { beforeConclusion: [], afterConclusion: [] };
  }
  const nonEmptyResponses = (turn?.responses ?? []).filter((r) => !!r.text?.trim());
  const maxResponseStep =
    nonEmptyResponses.length > 0
      ? nonEmptyResponses.reduce((max, r) => (r.stepIndex > max ? r.stepIndex : max), -Infinity)
      : turn?.response?.trim()
        ? Infinity
        : null;
  const beforeConclusion: AgyAskBlock[] = [];
  const afterConclusion: AgyAskBlock[] = [];
  for (const ask of asks) {
    if (
      ask.status !== "pending" &&
      (maxResponseStep === null || ask.stepIndex <= maxResponseStep)
    ) {
      beforeConclusion.push(ask);
    } else {
      afterConclusion.push(ask);
    }
  }
  return { beforeConclusion, afterConclusion };
}
