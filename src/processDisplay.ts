import type { Item, ThoughtItem, ToolItem } from "./types";
import { thoughtPrintedProjection } from "./printedToolPresentation.ts";
import { emptyRipgrepPresentation, ripgrepEmptyLabel } from "./rgSearchPresentation.ts";

type ProcessItem = ThoughtItem | ToolItem;

// 后台交付的状态行。level 是契约；「等待后台任务」只覆盖改 level 之前存下的记录。
function isBackgroundStatus(item: Item): boolean {
  return item.type === "system" && (item.level === "background" || item.level === "background-progress" || item.text.startsWith("等待后台任务"));
}

/** 旧记录把后台交付存成了用户消息。返回状态行就不要再当成用户提示词；正文只给模型。 */
export function backgroundDeliveryNotice(text: string): string | undefined {
  if (!text.startsWith("[后台命令交付]\n")) return undefined;
  const line = text.split("\n").find(part => part.startsWith("[后台任务"))?.trim() ?? "";
  return line.replace(/^\[/, "").replace("] ", " · ") || "后台任务已结束";
}

/** 分身派发或 wait_agent 会等外部结果：交回前后的回答都属于本轮答复。
 *  title 形如 「Lyra / spawn_agent」；只认工具名位置，避免文件路径里碰巧带同名而误判。 */
function waitingTool(item: Item): boolean {
  if (item.type !== "tool") return false;
  return item.title.includes("/ spawn_agent") || item.title.includes("/ wait_agent");
}

function memoryTool(item: ToolItem): "read" | "write" | null {
  if (item.status !== "completed") return null;
  // Only explicit memory tools / known memory files; never infer from prose or shell commands.
  const name = item.title.trim().toLowerCase();
  if (/^(?:mcp__\w+__)?(?:write_memory|save_memory|update_memory|memory_write|memory_update)$/.test(name)) return "write";
  const input = item.rawInput && typeof item.rawInput === "object" ? item.rawInput as Record<string, unknown> : {};
  const paths = [...(item.locations ?? []).map(l => l.path), ...["path", "file_path", "filePath", "filename"].map(k => input[k])]
    .filter((p): p is string => typeof p === "string" && !!p.trim());
  const isMemoryPath = (path: string) => {
    const p = path.replace(/\\/g, "/").toLowerCase();
    return /(?:^|\/)memory\.md$/.test(p) || /(?:^|\/)\.(?:codebuddy|claude)\/(?:[^/]+\/)*memor(?:y|ies)\//.test(p);
  };
  if (!paths.length || !paths.every(isMemoryPath)) return null;
  if (["edit", "write"].includes(item.kind)) return "write";
  return item.kind === "read" ? "read" : null;
}

/** 后台任务与等待状态在输入框上方的卡片里显示，会话记录不再逐行插播。 */
function taskStatusLine(item: Item): boolean {
  return isBackgroundStatus(item) || (item.type === "system" && item.level === "task-wait");
}

/** Preserve the usual final-block folding, except for a short acknowledgement after memory maintenance. */
export function splitTurnBody(body: Item[], finished: boolean): { process: Item[]; conclusion: Item[] } {
  const { process, conclusion } = foldTurnBody(body, finished);
  // 折叠仍按状态行判断（等过外部结果的答复不能折进过程区），只是不再把它渲染出来。
  return {
    process: process.filter(item => !taskStatusLine(item)),
    conclusion: conclusion.filter(item => !taskStatusLine(item)),
  };
}

function foldTurnBody(body: Item[], finished: boolean): { process: Item[]; conclusion: Item[] } {
  // 兼容旧记录：首个执行模型只是基线，不是切换；后续不同模型才展示，不修改存储记录。
  let previousModel = "";
  body = body.flatMap(item => {
    if (item.type !== "system" || !item.text.startsWith("本段执行模型：")) return [item];
    const model = item.text.slice("本段执行模型：".length).trim();
    if (!model) return [];
    const from = previousModel;
    previousModel = model;
    return from && from !== model ? [{ ...item, text: `模型切换：${from} → ${model}` }] : [];
  });
  // 空思考与空/None 回复不渲染，却会切断过程折叠，导致连续工具被拆成多行“调用工具 ×1”。
  body = body.filter(item => (item.type !== "thought" && item.type !== "assistant") || !["", "None"].includes(item.text.trim()));
  // 新记录用运行时边界固定答复归属；旧记录继续走下面的兼容启发式。
  const answers = new Set<Item>();
  let previous: Item | undefined;
  let explicit = false;
  for (const item of body) {
    if (item.type === "system" && item.level === "answer-boundary") {
      explicit = true;
      if (previous?.type === "assistant") answers.add(previous);
    } else if (item.type === "assistant") previous = item;
    else if (item.type === "tool") previous = undefined;
  }
  body = body.filter(item => item.type !== "system" || (item.level !== "answer-boundary"
    && (item.level !== "task-wait" || !!item.text)));
  if (!finished) return { process: body, conclusion: [] };
  if (explicit) return {
    process: body.filter(item => !answers.has(item) && !(item.type === "system" && ["error", "warn"].includes(item.level))),
    conclusion: body.filter(item => answers.has(item) || (item.type === "system" && ["error", "warn"].includes(item.level))),
  };
  const isText = (item: Item) => item.type === "assistant" || item.type === "system";
  const last = body.findLastIndex(isText);
  if (last < 0) return { process: body, conclusion: [] };
  let first = last;
  while (first > 0 && isText(body[first - 1])) first--;
  const selected = new Set(body.slice(first, last + 1));
  const tail = body.slice(first, last + 1);
  const shortAck = tail.every(it => it.type === "assistant") && tail.map(it => "text" in it ? it.text : "").join("\n").length <= 400;
  // ponytail: a conservative 400-character acknowledgement ceiling; use explicit provider metadata if available later.
  if (body.slice(last + 1).every(it => it.type === "thought" || (it.type === "tool" && memoryTool(it)))) {
    // 分身结果只写进模型历史，界面上没有新的状态行。派发或后台状态在更早的位置时，其后已经写给用户的结论不能因为交回后又思考一次就折进过程区。
    let seenWait = false;
    const afterWait = body.map(item => {
      const before = seenWait;
      if (isBackgroundStatus(item) || waitingTool(item)) seenWait = true;
      return before;
    });
    let start = first;
    let wrote = false;
    let delivered = false;
    while (start > 0) {
      const item = body[start - 1];
      // 跨过状态行、思考和分身调用：等外部结果之前的回复已经写给用户，不能跟着折进过程区。
      if (item.type === "thought" || isBackgroundStatus(item) || waitingTool(item)) {
        delivered ||= isBackgroundStatus(item) || waitingTool(item);
        start--;
        continue;
      }
      const kind = item.type === "tool" ? memoryTool(item) : null;
      if (kind) {
        wrote ||= kind === "write";
        start--;
        continue;
      }
      if ((delivered || afterWait[start - 1]) && isText(item) && !isBackgroundStatus(item)) {
        while (start > 0 && isText(body[start - 1]) && !isBackgroundStatus(body[start - 1])) selected.add(body[--start]);
        delivered = false;
        continue;
      }
      break;
    }
    // 交付后的短确认不是新结论；而等待过外部结果（后台任务、分身）时，交回前后的回答都要给用户看到。
    if (delivered || (wrote && shortAck)) {
      while (start > 0 && isText(body[start - 1]) && !isBackgroundStatus(body[start - 1])) selected.add(body[--start]);
    }
  }
  if ([...selected].some(item => item.type === "assistant")) {
    for (const item of [...selected]) if (isBackgroundStatus(item)) selected.delete(item);
  }
  return { process: body.filter(it => !selected.has(it)), conclusion: body.filter(it => selected.has(it)) };
}
export type ProcessSegment = { type: "process"; id: number; items: ProcessItem[] } | { type: "item"; id: number; item: Item };

export function processSegments(items: Item[]): ProcessSegment[] {
  const segments: ProcessSegment[] = [];
  for (const item of items) {
    // 与 pi 一致：签名仍留在原生会话中，历史空思考不生成折叠行。
    if (item.type === "thought" && !item.text.trim()) continue;
    const last = segments.at(-1);
    if (item.type === "thought" || item.type === "tool") {
      if (last?.type === "process") last.items.push(item);
      else segments.push({ type: "process", id: item.id, items: [item] });
    } else segments.push({ type: "item", id: item.id, item });
  }
  return segments;
}

const ACTION_LABEL: Record<string, string> = { read: "读取文件", edit: "修改文件", delete: "删除文件", search: "搜索文件与资料", execute: "执行命令", think: "分析思路", fetch: "获取资料" };

/**
 * 工具折叠行应该告诉用户“影响了什么”，而不是只报工具调用次数。
 * 路径可能来自位置标记，也可能只存在于 diff 内容里。只取最后两级，
 * 避免把机器上的绝对路径占满聊天宽度；完整路径仍保留在展开详情里。
 */
function shortTargetPath(path: string): string {
  const normalized = path.replace(/\\/g, "/").replace(/\/+$/, "");
  const parts = normalized.split("/").filter(Boolean);
  const short = parts.slice(-2).join("/") || normalized;
  return short.length > 48 ? `…${short.slice(-47)}` : short;
}

function toolTargets(tool: ToolItem): string[] {
  const paths = [
    ...(tool.locations ?? []).map(location => location.path),
    ...(tool.content ?? []).flatMap(content => content.type === "diff" ? [content.path] : []),
  ];
  return [...new Set(paths
    .filter((path): path is string => typeof path === "string" && !!path.trim())
    .map(shortTargetPath)
    .filter(Boolean))];
}

function processTargets(items: ProcessItem[]): string[] {
  const targets = items.flatMap(item => item.type === "tool" ? toolTargets(item) : []);
  return [...new Set(targets)];
}

/** 折叠行摘要：同类动作带上次数（执行命令 ×3），否则不同段只报类目、看不出做了多少 */
export function processSummary(items: ProcessItem[]): string {
  const tools = items.filter((item): item is ToolItem => item.type === "tool");
  const counts = new Map<string, number>();
  for (const tool of tools) {
    const label = ACTION_LABEL[tool.kind] ?? "调用工具";
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
  const actions = [...counts].map(([label, n]) => `${label} ×${n}`);
  const empty = tools.flatMap(tool => {
    const kind = emptyRipgrepPresentation(tool);
    return kind ? [kind] : [];
  });
  const failed = tools.filter(item => item.status === "failed").length - empty.length;
  const targetList = processTargets(items);
  const targets = targetList.length
    ? ` · ${targetList.slice(0, 2).join("、")}${targetList.length > 2 ? ` 等 ${targetList.length} 个目标` : ""}`
    : "";
  const outcomes = [
    ...(failed ? [`${failed} 项失败`] : []),
    ...(empty.length ? [empty.length === 1 ? ripgrepEmptyLabel(empty[0]) : `${empty.length} 项无匹配`] : []),
  ];
  return (actions.join("、") || "分析思路") + (outcomes.length ? `（${outcomes.join("、")}）` : "") + targets;
}

export function processLiveLines(items: ProcessItem[], wrap?: (text: string) => string[]): string[] {
  let lines: string[] = [];
  for (let i = items.length - 1; i >= 0 && lines.length < 2; i--) {
    const item = items[i];
    const empty = item.type === "tool" ? emptyRipgrepPresentation(item) : undefined;
    const status = item.type === "tool"
      ? empty ? ripgrepEmptyLabel(empty) : item.status === "failed" ? "失败" : item.status === "completed" ? "已完成" : "进行中"
      : "";
    const target = item.type === "tool" ? toolTargets(item)[0] : undefined;
    const title = item.type === "tool" ? (item.title || item.kind).replace(/\s+/g, " ").trim() : "";
    const thought = item.type === "thought" ? thoughtPrintedProjection(item, i === items.length - 1) : undefined;
    const text = item.type === "thought"
      ? (thought?.visible ?? item.text).trimEnd() || (thought?.count ? "模型打印的调用文字 · 非执行记录" : "思考中…")
      : `${status} · ${title}${target && !title.includes(target) ? ` · ${target}` : ""}`;
    if (wrap) {
      lines = [...wrap(text).filter(line => line.trim()).slice(-(2 - lines.length)), ...lines];
      continue;
    }
    // The HTML preview wraps natively. Read from the end instead of splitting the
    // whole accumulated thought into temporary strings on every stream update.
    for (let end = text.length; end > 0 && lines.length < 2;) {
      const start = text.lastIndexOf("\n", end - 1) + 1;
      const line = text.slice(start, end);
      if (line.trim()) lines.unshift(line);
      end = start - 1;
    }
  }
  return lines;
}

/** 本轮使用的模型（取最近的切换标记目标，遇到上一轮的收尾项即停）；无切换返回空串。 */
export function liveModel(items: Item[]): string {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i];
    // 轮中追加的 steer 也是 user 项，不能当作本轮起点；只在上一轮的 turn 收尾项处截止（末尾本轮自己的 turn 项除外）。
    if (item.type === "turn" && i < items.length - 1) return "";
    if (item.type !== "system") continue;
    // 循环内推理预算降档：模型没变、只是强度降了，尾巴括号里是本轮生效的模型串。
    if (item.text.startsWith("思考强度：")) {
      const applied = item.text.match(/（(.+)）$/)?.[1]?.trim();
      if (applied) return applied;
    }
    if (item.text.startsWith("模型切换：")) return item.text.split("→").at(-1)!.trim();
    if (item.text.startsWith("本段执行模型：")) return item.text.slice("本段执行模型：".length).trim();
  }
  return "";
}
