import {
  CLI_TURN_ITEM_STRIDE,
  cliTurnResponseItemId,
  cliTurnUserItemId,
} from "./agyTerminalPrompt";
import type { Group } from "./components/TurnGroup";
import type { AgyAgentPhase } from "./components/TerminalAgyConversation";
import type {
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

/**
 * 将托管 CLI（反重力 / Codex / Devin）的结构化轮次与实时过程步骤，
 * 1:1 投影为 Nova 正常聊天页（HtmlTranscript / HtmlTurn）消费的标准 Group[]。
 */
export function cliTurnsToGroups(
  turns: AgyTurn[],
  options: CliTurnsAdapterOptions,
): Group[] {
  const total = turns.length;
  return turns.map((turn, idx) => {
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

    const body: Item[] = [];
    const processItems = turn.processItems ?? [];
    for (let pIdx = 0; pIdx < processItems.length; pIdx++) {
      const mapped = processItemToTranscriptItem(
        turn.index,
        pIdx,
        processItems[pIdx],
        turn.promptTimestamp || 0,
        turnClosed,
      );
      if (mapped) body.push(mapped);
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
      body.push(assistant);
    }

    if (turnActive && body.length === 0 && !hasPendingAsk) {
      const thinking: ThoughtItem = {
        type: "thought",
        id: turn.index * CLI_TURN_ITEM_STRIDE + PROCESS_ITEM_OFFSET + 49_995,
        text: "思考中…",
        ts: turn.promptTimestamp || Date.now(),
      };
      body.push(thinking);
    }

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

    return {
      user,
      body,
      turn: turnMarker,
    };
  });
}
