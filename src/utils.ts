import type { AgentKind, TerminalCliKind, TerminalMenuItem, TerminalMenuMode, ThreadMeta } from "./types";

/** agent 展示名；未迁移/未知标识原样显示，不能伪装成 Lyra。 */
export function agentLabel(kind: AgentKind): string {
  if (kind === "lyra") return "Lyra";
  if (kind === "antigravity") return "Antigravity";
  return `不支持的后端（${kind || "未指定"}）`;
}

/** agent 单字徽标（侧边栏紧凑展示）。 */
export function agentShort(kind: AgentKind): string {
  if (kind === "lyra") return "L";
  if (kind === "antigravity") return "A";
  return "?";
}

export type ThreadCliKind = TerminalCliKind | null;

/** 终端受管 CLI 的统一中文/品牌展示名。 */
export function terminalCliLabel(kind?: TerminalMenuMode | null): string {
  if (kind === "antigravity") return "反重力 CLI";
  if (kind === "devin") return "Devin CLI";
  if (kind === "codex") return "Codex CLI";
  return "终端";
}

type ThreadBadgeSource = Pick<
  ThreadMeta,
  "agentKind" | "terminalThread" | "terminalConfig" | "agyConversationId" | "devinSessionId" | "codexSessionId"
>;

/** 识别终端会话对应的 CLI 类型（反重力 CLI / Devin CLI / Codex CLI）；普通终端与非终端会话返回 null。 */
export function threadCliKind(
  t:
    | Pick<
        ThreadMeta,
        "terminalThread" | "terminalConfig" | "agyConversationId" | "devinSessionId" | "codexSessionId"
      >
    | null
    | undefined,
): ThreadCliKind {
  if (!t?.terminalThread) return null;
  if (t.terminalConfig?.mode === "antigravity" || !!t.terminalConfig?.agyAccountId || !!t.agyConversationId) {
    return "antigravity";
  }
  if (t.terminalConfig?.mode === "devin" || !!t.devinSessionId) {
    return "devin";
  }
  if (t.terminalConfig?.mode === "codex" || !!t.terminalConfig?.codexAccountId || !!t.codexSessionId) {
    return "codex";
  }
  return null;
}

/** 解析终端会话对应的自定义终端菜单项 ID（供从该终端会话点「新会话」时继承）。
 *  优先按持久化的 menuItemId 精确匹配；若菜单项已删除则返回 undefined；
 *  对早于 menuItemId 创建的历史终端会话按配置回退匹配现存菜单项。 */
export function resolveTerminalMenuId(
  meta: Pick<ThreadMeta, "terminalThread" | "terminalConfig" | "title"> | null | undefined,
  items: readonly TerminalMenuItem[] | null | undefined,
): string | undefined {
  if (!meta?.terminalThread || !meta.terminalConfig || !items?.length) return undefined;
  const menus = items.filter((item) => item.name.trim());
  if (menus.length === 0) return undefined;
  const cfg = meta.terminalConfig;
  const explicitId = cfg.menuItemId?.trim();
  if (explicitId) {
    return menus.find((item) => item.id === explicitId)?.id;
  }
  const mode = cfg.mode ?? "command";
  const byMode = menus.filter((item) => (item.mode ?? "command") === mode);
  if (byMode.length === 0) return undefined;
  const title = meta.title?.trim() ?? "";
  const pickPreferred = (candidates: TerminalMenuItem[]): string | undefined => {
    if (candidates.length === 0) return undefined;
    return (candidates.find((item) => item.name.trim() === title) ?? candidates[0]).id;
  };
  if (mode === "command") {
    const normCmd = (s?: string) => (s ?? "").replace(/\r\n/g, "\n");
    const normArgs = (a?: string[]) => (a ?? []).filter((x) => x.length > 0);
    const exact = byMode.filter((item) => {
      if (
        normCmd(item.command) !== normCmd(cfg.initCommand) ||
        (item.shell ?? "").trim() !== (cfg.shell ?? "").trim() ||
        Boolean(item.unlockRegion) !== Boolean(cfg.unlockRegion)
      ) {
        return false;
      }
      const a = normArgs(item.args);
      const b = normArgs(cfg.args);
      return a.length === b.length && a.every((v, i) => v === b[i]);
    });
    return pickPreferred(exact);
  }
  const cfgBypass = cfg.bypassPermissions !== false;
  const cfgModel = (cfg.model ?? "").trim();
  const cfgUnlock = mode === "antigravity" ? Boolean(cfg.unlockRegion) : false;
  const cfgAccount =
    mode === "antigravity" ? cfg.agyAccountId?.trim() || "" :
    mode === "codex" ? cfg.codexAccountId?.trim() || "" : "";
  const itemAccount = (item: TerminalMenuItem) =>
    mode === "antigravity" ? item.agyAccountId?.trim() || "" :
    mode === "codex" ? item.codexAccountId?.trim() || "" : "";
  const baseMatches = byMode.filter(
    (item) =>
      (item.bypassPermissions !== false) === cfgBypass &&
      (item.model ?? "").trim() === cfgModel &&
      (mode !== "antigravity" || Boolean(item.unlockRegion) === cfgUnlock),
  );
  if (cfgAccount) {
    const pinned = baseMatches.filter((item) => itemAccount(item) === cfgAccount);
    if (pinned.length > 0) return pickPreferred(pinned);
    const unpinned = baseMatches.filter((item) => !itemAccount(item));
    if (unpinned.length > 0) return pickPreferred(unpinned);
  } else if (baseMatches.length > 0) {
    const unpinned = baseMatches.filter((item) => !itemAccount(item));
    return pickPreferred(unpinned.length > 0 ? unpinned : baseMatches);
  }
  if (byMode.length === 1) return byMode[0].id;
  return byMode.find((item) => item.name.trim() === title)?.id;
}

/** 统一返回会话徽标的样式类、文案与 CLI 类型，供侧边栏/首页/搜索/设置复用。 */
export function threadBadgeInfo(t: ThreadBadgeSource): {
  cls: string;
  label: string;
  shortLabel: string;
  title: string;
  cliKind: ThreadCliKind;
} {
  if (t.terminalThread) {
    const cliKind = threadCliKind(t);
    if (cliKind === "antigravity") {
      return { cls: "antigravity-cli", label: "反重力 CLI", shortLabel: "反重力 CLI", title: "反重力 CLI", cliKind };
    }
    if (cliKind === "devin") {
      return { cls: "devin-cli", label: "Devin CLI", shortLabel: "Devin CLI", title: "Devin CLI", cliKind };
    }
    if (cliKind === "codex") {
      return { cls: "codex-cli", label: "Codex CLI", shortLabel: "Codex CLI", title: "Codex CLI", cliKind };
    }
    return { cls: "terminal", label: "终端", shortLabel: "终端", title: "终端会话", cliKind: null };
  }
  return {
    cls: t.agentKind,
    label: agentLabel(t.agentKind),
    shortLabel: agentShort(t.agentKind),
    title: t.agentKind === "antigravity" ? "Antigravity ACP" : agentLabel(t.agentKind),
    cliKind: null,
  };
}

// 剥离 ANSI 转义序列（颜色/光标控制等），终端输出在 GUI 里直接显示会变乱码
// eslint-disable-next-line no-control-regex
const ANSI_RE = /[\u001b\u009b][[\]()#;?]*(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-ORZcf-nqry=><]/g;
// ESC 字符在传输中丢失时残留的裸 SGR 序列，如 "[31;1m"
const BARE_SGR_RE = /\[[0-9;]{1,16}m/g;

export function stripAnsi(text: string): string {
  return text.replace(ANSI_RE, "").replace(BARE_SGR_RE, "");
}

/** 旧 ACP 记录可能只剩截断的图片编码；仅隐藏显示副本，不改会话原文。
 * ponytail: 旧记录已丢类型，按截断标记和长编码串识别；新记录由后端按图片类型清理。 */
export function toolDisplayText(text: string): string {
  return stripAnsi(text)
    .replace(/data:image\/[\w.+-]+;base64,[A-Za-z0-9+/=_-]+/g, "[图片编码已隐藏]")
    .replace(/^(\[输出过长[^\n]*\]\n)[A-Za-z0-9+/]{4096,}={0,2}/, "$1[已截断的图片编码已隐藏]")
    .trim();
}

/** 历史工具记录可能保留旧后端名或 MCP 前缀；统一还原为干净的原始工具名展示。 */
export function displayToolTitle(title: string): string {
  const branded = title.replace(/^(?:Alkaid|Vega)(\s*\/)/, "Lyra$1");
  return branded
    .replace(/^(?:(?:Run|Call|Calling)\s+)?mcp_nova_/, "")
    .replace(/^(?:(?:Run|Call|Calling)\s+)?mcp_[a-zA-Z0-9-]+_/, "");
}

// ─── 工具调用摘要展示（会话记录工具行使用） ───────────────────────────────────

/** 输入值紧凑展示：剥 ANSI、对象 JSON 化、压空白、限长 */
export function compactToolValue(value: unknown): string {
  if (value == null) return "";
  if (typeof value === "string") return stripAnsi(value).trim();
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  let text: string;
  try {
    text = JSON.stringify(value);
  } catch {
    text = String(value);
  }
  text = stripAnsi(text).replace(/\s+/g, " ").trim();
  return text.length > 180 ? `${text.slice(0, 180)}...` : text;
}

const SCRATCH_MARK = "Nova-scratch";

/** 是否为「不使用项目」的临时会话目录 */
export function isScratch(cwd: string): boolean {
  return cwd.includes(SCRATCH_MARK);
}

/** 临时会话的统一父目录（每个会话有独立子目录，侧边栏按父目录归为一组） */
export function scratchParent(cwd: string): string {
  const i = cwd.indexOf(SCRATCH_MARK);
  return i >= 0 ? cwd.slice(0, i + SCRATCH_MARK.length) : cwd;
}

/** 设置弹层打开时屏蔽聊天区的全局文件拖放，避免与 Skills 拖入冲突 */
let fileDropBlocked = false;
export function setFileDropBlocked(blocked: boolean) {
  fileDropBlocked = blocked;
}
export function isFileDropBlocked() {
  return fileDropBlocked;
}

/** Tauri 拖放坐标为物理像素；按最上层命中元素分流到文件面板，避免聊天附件重复接收。 */
export function workspaceFileDropTarget(position: { x: number; y: number }): Element | null {
  return document.elementFromPoint(position.x / window.devicePixelRatio, position.y / window.devicePixelRatio)?.closest('.workspace-panel') ?? null;
}

/** Tauri 拖放坐标命中可见 Bot 聊天区（含输入区，排除右侧事项栏），避免与主分屏输入框重复接收。 */
export function botFileDropTarget(position: { x: number; y: number }): Element | null {
  const hit = document.elementFromPoint(position.x / window.devicePixelRatio, position.y / window.devicePixelRatio);
  const chatCol = hit?.closest('.bot-chat-column') ?? null;
  if (!chatCol) return null;
  const panel = chatCol.closest('.bot-panel');
  if (!panel || panel.classList.contains('bot-collapsed')) return null;
  return chatCol;
}
