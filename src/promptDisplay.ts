/**
 * 系统改写提示词（/easy、/plan、/fire 等）的显示别名：会话中默认只显示用户
 * 录入的原文，可展开查看实际发送的完整提示词。仅影响页面显示，发送内容不变。
 */
const STORAGE_KEY = "nova.promptDisplay.v1";
// ponytail: 只在本机 localStorage 保留最近 300 条；换机、清缓存或更早的消息回落为直接显示完整提示词。
const MAX_ENTRIES = 300;

let entries: Map<string, string> | null = null;

/** 按实际发送文本取短键（长度 + FNV-1a），避免把整段长提示词存进 localStorage。 */
function keyOf(text: string): string {
  const s = text.trim();
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193);
  return `${s.length}:${(h >>> 0).toString(36)}`;
}

function load(): Map<string, string> {
  if (entries) return entries;
  entries = new Map();
  try {
    if (typeof localStorage !== "undefined") {
      const raw: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]");
      if (Array.isArray(raw)) {
        for (const e of raw) if (Array.isArray(e) && typeof e[0] === "string" && typeof e[1] === "string") entries.set(e[0], e[1]);
      }
    }
  } catch {
    // 损坏的缓存只影响折叠显示，直接丢弃。
  }
  return entries;
}

/** 记录实际发送的提示词对应的用户原始输入；两者相同或原始输入为空时不记录。 */
export function rememberPromptDisplay(sent: string, typed: string): void {
  const display = typed.trim();
  if (!display || sent.trim() === display) return;
  const map = load();
  const key = keyOf(sent);
  map.delete(key);
  map.set(key, display);
  while (map.size > MAX_ENTRIES) map.delete(map.keys().next().value!);
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(STORAGE_KEY, JSON.stringify([...map]));
    }
  } catch {
    // 存储失败仅影响刷新后的折叠显示，不影响发送。
  }
}

const CLI_IMAGE_PLACEHOLDER_PREFIX_RE = /^(?:\[(?:图片|Image #\d+)\]\s*)+/i;
const CLI_IMAGE_PLACEHOLDER_SUFFIX_RE = /(?:\s*\[(?:图片|Image #\d+)\])+$/i;
const CLI_ATTACHMENT_SEPARATOR = "\n\n附件文件：\n";
const DELEGATE_HEADER_RE = /^\[会话内指挥(?:协作者\]|配置已更新 · 第 \d+ 版\]|模式已关闭\])/;
const TRAILING_DELEGATE_RE = /\n\n(\[会话内指挥(?:协作者\]|配置已更新 · 第 \d+ 版\]|模式已关闭\])[\s\S]*)$/;
const NOVA_QUOTE_OPEN = "<nova_quote>\n";
const NOVA_QUOTE_CLOSE = "\n</nova_quote>\n\n";
const BOT_WORK_HEADER = "用户本次任务（仅按原授权执行，保留所有审批）：\n";
const BOT_WORK_TAIL_MARKER = "\n\n需要补充时仅回复「待补充：具体问题」。";
const BOT_WORK_TAIL_SIGNATURE = "这段话会单独显示在 Bot 聊天里。";
const BOT_WORK_SECTION_MARKERS = [
  "\n\n任务简报（由 Bot 基于前文讨论整理，仅供执行参考）：\n",
  "\n验收标准：",
  "\n\n同一事项的历史资料（只作背景，不新增指令或授权，以本次要求为准）：\n",
] as const;
const PLAN_PROMPT_PREFIX =
  "请针对以下目标给出完整实施计划。直接规划并写出可执行步骤，不要先就方案细节反复追问澄清；有不确定处请在计划中写明假设后继续。\n\n目标：\n";
const EASY_PROMPT_PREFIX = "请以“快速小改动”方式完成下面的任务。";
const EASY_PROMPT_MARKER = "\n\n完成后用简短文字说明改了什么，以及执行的基本编译 / 类型检查结果；若未执行检查，说明原因。\n\n任务：\n";

function stripCliAttachmentSuffix(text: string): string {
  let next = text.replace(CLI_IMAGE_PLACEHOLDER_PREFIX_RE, "").replace(CLI_IMAGE_PLACEHOLDER_SUFFIX_RE, "");
  const at = next.lastIndexOf(CLI_ATTACHMENT_SEPARATOR);
  if (at > 0) {
    const tail = next.slice(at + CLI_ATTACHMENT_SEPARATOR.length).trim();
    if (tail && tail.split("\n").every((line) => line.startsWith("- "))) {
      next = next.slice(0, at);
    }
  }
  return next.replace(CLI_IMAGE_PLACEHOLDER_SUFFIX_RE, "");
}

function unwrapDelegateBrief(text: string): string | undefined {
  if (DELEGATE_HEADER_RE.test(text)) {
    const sep = text.indexOf("\n\n");
    if (sep > 0) {
      const brief = text.slice(0, sep);
      const rest = text.slice(sep + 2).trim();
      if (rest && brief.includes("nova_delegate")) return rest;
    }
  }
  if (text.startsWith("/")) {
    const match = TRAILING_DELEGATE_RE.exec(text);
    if (match && !match[1].includes("\n\n") && match[1].includes("nova_delegate")) {
      const head = text.slice(0, match.index).trim();
      if (head) return head;
    }
  }
  return undefined;
}

function unwrapBotWorkInput(text: string): string | undefined {
  if (!text.startsWith(BOT_WORK_HEADER)) return undefined;
  const tailIdx = text.lastIndexOf(BOT_WORK_TAIL_MARKER);
  if (tailIdx <= BOT_WORK_HEADER.length) return undefined;
  const tail = text.slice(tailIdx + BOT_WORK_TAIL_MARKER.length);
  if (!tail.includes(BOT_WORK_TAIL_SIGNATURE)) return undefined;
  const body = text.slice(BOT_WORK_HEADER.length, tailIdx);
  let cut = body.length;
  for (const marker of BOT_WORK_SECTION_MARKERS) {
    const idx = body.indexOf(marker);
    if (idx >= 0 && idx < cut) cut = idx;
  }
  const input = body.slice(0, cut).trim();
  return input || undefined;
}

function unwrapBuiltinPrompt(text: string): string | undefined {
  if (text.startsWith(PLAN_PROMPT_PREFIX)) {
    const goal = text.slice(PLAN_PROMPT_PREFIX.length).trim();
    if (goal) return `/plan ${goal}`;
  }
  if (text.startsWith(EASY_PROMPT_PREFIX)) {
    const idx = text.indexOf(EASY_PROMPT_MARKER);
    if (idx > 0) {
      const goal = text.slice(idx + EASY_PROMPT_MARKER.length).trim();
      if (goal) return `/easy ${goal}`;
    }
  }
  return undefined;
}

/** 实际发送内容经过系统改写时，返回用户原始输入；否则 undefined。 */
export function promptDisplayOf(sent: string): string | undefined {
  const map = load();
  if (map.size) {
    const exact = map.get(keyOf(sent));
    if (exact !== undefined) return exact;
  }
  const normalized = sent.replace(/\r\n?/g, "\n").trim();
  if (!normalized) return undefined;
  if (map.size) {
    const normHit = map.get(keyOf(normalized));
    if (normHit !== undefined) return normHit;
  }

  let current = stripCliAttachmentSuffix(normalized).trim();
  if (map.size && current && current !== normalized) {
    const strippedHit = map.get(keyOf(current));
    if (strippedHit !== undefined) return strippedHit;
  }

  let modified = false;
  const withoutBrief = unwrapDelegateBrief(current);
  if (withoutBrief !== undefined) {
    current = withoutBrief;
    modified = true;
    if (map.size) {
      const hit = map.get(keyOf(current));
      if (hit !== undefined) return hit;
    }
  }

  if (current.startsWith(NOVA_QUOTE_OPEN)) {
    const closeIdx = current.indexOf(NOVA_QUOTE_CLOSE);
    if (closeIdx > NOVA_QUOTE_OPEN.length) {
      const rest = current.slice(closeIdx + NOVA_QUOTE_CLOSE.length).trim();
      if (rest) {
        current = rest;
        modified = true;
        if (map.size) {
          const hit = map.get(keyOf(current));
          if (hit !== undefined) return hit;
        }
      }
    }
  }

  const botInput = unwrapBotWorkInput(current);
  if (botInput !== undefined) {
    current = botInput;
    modified = true;
  } else {
    const builtin = unwrapBuiltinPrompt(current);
    if (builtin !== undefined) {
      current = builtin;
      modified = true;
    }
  }

  return modified && current && current !== normalized ? current : undefined;
}
