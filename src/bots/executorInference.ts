import type { BotBrainConfig, Task } from "./conversation.ts";
import type { Memory } from "./memory.ts";
import { publicText, sensitive } from "./privacy.ts";
import type { SessionProfile } from "../newSession";
import type { TerminalMenuItem, TerminalMenuMode } from "../types";

export type HistorySessionSummary = {
  id: string;
  title?: string;
  cwd?: string;
  agentKind?: string;
  model?: string | null;
  reasoningEffort?: string | null;
  updatedAt?: number;
  ephemeral?: boolean;
  subagent?: boolean;
  botBrain?: boolean;
  experienceThread?: boolean;
  employeeThread?: boolean;
  terminalThread?: boolean;
  terminalConfig?: {
    menuItemId?: string;
    mode?: TerminalMenuMode;
    model?: string;
  } | null;
  personalWork?: boolean;
};

export type ExecutorInferenceContext = {
  input: string;
  decisionCwd?: string;
  recentUserLines?: readonly string[];
  memory: readonly Memory[];
  sessions: readonly HistorySessionSummary[];
  projects: readonly string[];
  terminalMenuItems: readonly TerminalMenuItem[];
  availableModels: readonly { value: string; name?: string }[];
  defaultLyraModel?: string;
  lightweightModel?: string;
  simpleMode?: boolean;
  simpleTarget?: { agentKind: string; model: string };
  botBrain?: BotBrainConfig;
  legacyProfile?: SessionProfile;
  legacyWorker?: { agentKind: string; model: string; reasoningEffort?: string };
  legacyCwd?: string;
  now?: number;
};

export type InferredExecutor = {
  agentKind: "lyra" | "antigravity";
  model: string;
  reasoningEffort?: string;
  terminalMenuId?: string;
  simple?: boolean;
  reason: "simple_mode" | "context" | "memory" | "project_history" | "global_history" | "legacy" | "brain" | "default";
};

function normPath(raw?: string | null): string {
  const s = (raw ?? "").trim().replace(/[\\/]+$/, "");
  if (!s) return "";
  const unified = s.replace(/\\/g, "/");
  return /^[a-z]:/i.test(unified) ? unified.toLowerCase() : unified;
}

function isScratchLikePath(raw?: string | null): boolean {
  const p = normPath(raw);
  if (!p) return true;
  return /(?:^|\/)(?:\.?nova\/scratch|scratch|temp|tmp)(?:\/|$)/i.test(p);
}

function pathBasename(raw: string): string {
  const cleaned = raw.trim().replace(/[\\/]+$/, "");
  return cleaned.split(/[\\/]/).pop()?.toLowerCase() ?? "";
}

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function hasPathMention(text: string, candidate: string): boolean {
  const lower = text.toLowerCase();
  const norm = normPath(candidate);
  if (norm && lower.replace(/\\/g, "/").includes(norm)) return true;
  const base = pathBasename(candidate);
  if (!base || base.length < 2) return false;
  if (lower.includes(base)) return true;
  const tokens = base.split(/[-_.\s]+/).filter(tok => tok.length >= 3 && !/^(?:src|app|web|dev|pro|main|master|repo|code|test|client|server)$/.test(tok));
  return tokens.some(tok => {
    const re = new RegExp(`(?:^|[^a-z0-9])${escapeRegExp(tok)}(?:$|[^a-z0-9])`, "i");
    return re.test(lower);
  });
}

function extractExplicitDirPath(input: string): string | undefined {
  const win = input.match(/\b([a-zA-Z]:[\\/][^\s"'`「」“”‘’，,。；;！？?()（）]+)/);
  if (win?.[1]) {
    const p = win[1].replace(/[\\/,.;:!?。，；]+$/, "");
    if (!/\.[a-z0-9]{1,8}$/i.test(p)) return p;
  }
  const unix = input.match(/(?:^|[\s「“"'`])(\/(?:Users|home|workspace|work|opt|srv|var|mnt|Volumes|code|projects)\/[^\s"'`「」“”‘’，,。；;！？?()（）]+)/);
  if (unix?.[1]) {
    const p = unix[1].replace(/[/,.;:!?。，；]+$/, "");
    if (!/\.[a-z0-9]{1,8}$/i.test(p)) return p;
  }
  return undefined;
}

function activeMemory(memory: readonly Memory[], now: number): Memory[] {
  return memory
    .filter(m => m.expiresAt === undefined || m.expiresAt > now)
    .slice()
    .sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0));
}

function ordinarySessions(sessions: readonly HistorySessionSummary[]): HistorySessionSummary[] {
  return sessions
    .filter(s => !s.subagent && !s.botBrain && !s.experienceThread && !s.employeeThread)
    .slice()
    .sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0));
}

export function inferWorkCwd(ctx: ExecutorInferenceContext): string {
  const direct = ctx.decisionCwd?.trim();
  if (direct) return direct;

  const now = ctx.now ?? Date.now();
  const recentSessions = ordinarySessions(ctx.sessions);
  const nonScratchSessionCwds = recentSessions
    .filter(s => !s.ephemeral && s.cwd?.trim() && !isScratchLikePath(s.cwd))
    .map(s => s.cwd!.trim());
  const projectCwds = ctx.projects.map(p => p.trim()).filter(Boolean);
  const scratchSessionCwds = recentSessions
    .filter(s => s.cwd?.trim() && isScratchLikePath(s.cwd))
    .map(s => s.cwd!.trim());
  const candidates = [...new Set([...nonScratchSessionCwds, ...projectCwds, ...scratchSessionCwds])];

  // 1. Explicit project/path mention in current input or recent user messages.
  const contextTexts = [ctx.input, ...(ctx.recentUserLines ?? []).slice(-3).reverse()].filter(Boolean);
  for (const text of contextTexts) {
    for (const cwd of candidates) {
      if (hasPathMention(text, cwd)) return cwd;
    }
    const explicit = extractExplicitDirPath(text);
    if (explicit) return explicit;
  }

  // 2. Project path habits recorded in Bot memory.
  const memories = activeMemory(ctx.memory, now);
  const inputLower = ctx.input.toLowerCase();
  const memoryRanked = [
    ...memories.filter(m => m.scope && inputLower.includes(m.scope.toLowerCase())),
    ...memories.filter(m => !m.scope),
  ];
  const pathKeyRe = /项目|目录|路径|仓库|工作区|工程|cwd|repo|project|workspace|path/i;
  for (const m of memoryRanked) {
    if (!pathKeyRe.test(m.key) && !/[a-zA-Z]:[\\/]|\//.test(m.value)) continue;
    for (const cwd of candidates) {
      if (hasPathMention(m.value, cwd)) return cwd;
    }
    const explicit = extractExplicitDirPath(m.value);
    if (explicit) return explicit;
  }

  // 3. Most recently active non-scratch ordinary session, then recent project list.
  if (nonScratchSessionCwds.length) return nonScratchSessionCwds[0];
  if (projectCwds.length) return projectCwds[0];
  if (scratchSessionCwds.length) return scratchSessionCwds[0];

  // 4. Legacy fallback.
  return ctx.legacyProfile?.cwd?.trim() || ctx.legacyCwd?.trim() || "";
}

const EXECUTOR_CUE_BEFORE = /(?:^|[\s，,。；;：:！？!()（）])(?:请|帮我|给我|那就|直接|优先|默认|平时|习惯|一直|经常|统一|主要)?(?:用|使用|采用|选择|选|让|交给|派给|切到|切换(?:到|成)?|跑|走|改用|换成|via|with|using|prefer|use)\s*$/i;
const EXECUTOR_CUE_AFTER = /^\s*(?:来|去|帮我|处理|做|改|写|修|查|看|执行|开发|编码|排查|重构|分析|跑|写代码)/;
const MODEL_ID_SHAPE = /(?:gpt-\d|claude[- ]|deepseek[- ]|gemini[- ]|qwen[- ]?\d|o[134]-|kimi[- ]|glm[- ]|sonnet|opus|haiku|flash|codex[- ])/i;

function cliAliasesFor(preset: TerminalMenuItem): string[] {
  const out = new Set<string>();
  const name = preset.name.trim().toLowerCase();
  if (name.length >= 2) out.add(name);
  if (preset.mode === "codex") {
    out.add("codex");
    out.add("codex cli");
  } else if (preset.mode === "antigravity") {
    out.add("antigravity");
    out.add("agy");
    out.add("反重力");
  } else if (preset.mode === "devin") {
    out.add("devin");
    out.add("devin cli");
  }
  if (/claude/i.test(preset.name) || /claude/i.test(preset.command || "")) {
    out.add("claude code");
    out.add("claude-code");
  }
  return [...out].sort((a, b) => b.length - a.length);
}

function findTokenMatch(text: string, token: string): { index: number; length: number } | null {
  const lower = text.toLowerCase();
  const t = token.toLowerCase();
  if (!t) return null;
  const ascii = /^[a-z0-9._/-]+$/i.test(t);
  if (ascii) {
    const re = new RegExp(`(?:^|[^a-z0-9._/-])(${escapeRegExp(t)})(?:$|[^a-z0-9._/-])`, "i");
    const m = re.exec(lower);
    if (!m) return null;
    const offset = m[0].toLowerCase().indexOf(t);
    return { index: m.index + offset, length: t.length };
  }
  const idx = lower.indexOf(t);
  return idx >= 0 ? { index: idx, length: t.length } : null;
}

function matchCueOk(text: string, match: { index: number; length: number }): boolean {
  const before = text.slice(Math.max(0, match.index - 24), match.index);
  const after = text.slice(match.index + match.length, match.index + match.length + 18);
  return EXECUTOR_CUE_BEFORE.test(before) || EXECUTOR_CUE_AFTER.test(after);
}

function matchExecutorInText(
  text: string,
  cliPresets: readonly TerminalMenuItem[],
  availableModels: readonly { value: string; name?: string }[],
  requireCue: boolean,
  reason: InferredExecutor["reason"],
): InferredExecutor | undefined {
  if (!text.trim()) return undefined;

  // 1. Check active AI CLI presets first (Codex / Antigravity / Devin / Claude Code).
  for (const preset of cliPresets) {
    for (const alias of cliAliasesFor(preset)) {
      const m = findTokenMatch(text, alias);
      if (!m) continue;
      if (!requireCue || matchCueOk(text, m)) {
        return {
          agentKind: "lyra",
          model: preset.model || "",
          terminalMenuId: preset.id,
          reason,
        };
      }
    }
  }

  // 2. Check available Lyra models by exact value, display name, or trailing slug.
  const modelCandidates: { token: string; value: string; specific: boolean }[] = [];
  for (const opt of availableModels) {
    const value = opt.value?.trim();
    if (!value) continue;
    modelCandidates.push({ token: value, value, specific: true });
    if (opt.name?.trim() && opt.name.trim().length >= 3) {
      modelCandidates.push({ token: opt.name.trim(), value, specific: MODEL_ID_SHAPE.test(opt.name) });
    }
    const baseNoVariant = value.replace(/\/variant\/[^/]+$/i, "");
    const slug = baseNoVariant.split("/").pop()?.trim() ?? "";
    if (slug.length >= 4) {
      modelCandidates.push({ token: slug, value, specific: MODEL_ID_SHAPE.test(slug) });
    }
  }
  modelCandidates.sort((a, b) => b.token.length - a.token.length);

  for (const cand of modelCandidates) {
    const m = findTokenMatch(text, cand.token);
    if (!m) continue;
    if (!requireCue || matchCueOk(text, m) || cand.specific) {
      return {
        agentKind: "lyra",
        model: cand.value,
        reasoningEffort: "",
        terminalMenuId: undefined,
        reason,
      };
    }
  }

  return undefined;
}

function sessionToExecutor(
  session: HistorySessionSummary,
  cliPresets: readonly TerminalMenuItem[],
  availableModelSet: ReadonlySet<string>,
  reason: "project_history" | "global_history",
): { key: string; executor: InferredExecutor } | undefined {
  if (session.terminalThread) {
    const mode = session.terminalConfig?.mode;
    if (mode === "command") return undefined;
    const byId = session.terminalConfig?.menuItemId
      ? cliPresets.find(p => p.id === session.terminalConfig?.menuItemId)
      : undefined;
    if (session.terminalConfig?.menuItemId && !byId) return undefined;
    const compatible = cliPresets.filter(p => p.mode === mode);
    const preset = byId ?? (compatible.length === 1 ? compatible[0] : undefined);
    if (!preset) return undefined;
    return {
      key: `cli:${preset.id}`,
      executor: {
        agentKind: "lyra",
        model: preset.model || "",
        terminalMenuId: preset.id,
        reason,
      },
    };
  }

  const kind = session.agentKind;
  if (kind !== "lyra" && kind !== "antigravity") return undefined;
  const model = session.model?.trim() ?? "";
  if (!model) return undefined;
  const baseModel = model.replace(/\/variant\/[^/]+$/i, "");
  if (kind === "lyra" && availableModelSet.size > 0 && !availableModelSet.has(model) && !availableModelSet.has(baseModel)) {
    return undefined;
  }
  const effort = model.includes("/variant/") ? "" : (session.reasoningEffort?.trim() || "");
  return {
    key: `agent:${kind}:${model}:${effort}`,
    executor: {
      agentKind: kind,
      model,
      reasoningEffort: effort,
      terminalMenuId: undefined,
      reason,
    },
  };
}

function pickFromHistoryBucket(
  sessions: readonly HistorySessionSummary[],
  cliPresets: readonly TerminalMenuItem[],
  availableModelSet: ReadonlySet<string>,
  reason: "project_history" | "global_history",
): InferredExecutor | undefined {
  const scores = new Map<string, { score: number; executor: InferredExecutor }>();
  let rank = 0;
  for (const s of sessions) {
    if (rank >= 20) break;
    const mapped = sessionToExecutor(s, cliPresets, availableModelSet, reason);
    if (!mapped) continue;
    // A Bot must not teach itself that its own default is a user habit.
    const baseWeight = s.personalWork ? 0.1 : 1.0;
    const delta = baseWeight / (1 + rank * 0.45) + (rank === 0 ? 0.25 * baseWeight : 0);
    const prev = scores.get(mapped.key);
    if (prev) prev.score += delta;
    else scores.set(mapped.key, { score: delta, executor: mapped.executor });
    rank++;
  }
  let best: { score: number; executor: InferredExecutor } | undefined;
  for (const entry of scores.values()) {
    if (!best || entry.score > best.score) best = entry;
  }
  return best?.executor;
}

// Match the current instruction independently of memory and prior turns.
// For an ambiguous CLI family, prefer the preset the user uses in this project.
export function requestedExecutor(ctx: ExecutorInferenceContext, cwd = "") {
  if (ctx.simpleMode) return;
  const presets = ctx.terminalMenuItems.filter(m => m.name.trim() && m.mode && m.mode !== "command");
  const matches = presets.filter(p => matchExecutorInText(ctx.input, [p], [], true, "context"));
  if (matches.length > 1) {
    const named = matches.filter(p => findTokenMatch(ctx.input, p.name.trim()));
    if (named.length === 1) return matchExecutorInText(ctx.input, named, [], true, "context");
    const ids = new Set(matches.map(p => p.id));
    const history = ordinarySessions(ctx.sessions).filter(t => t.terminalThread && ids.has(t.terminalConfig?.menuItemId ?? ""));
    const project = history.filter(t => cwd && normPath(t.cwd) === normPath(cwd));
    const preferred = pickFromHistoryBucket(project.length ? project : history, matches, new Set(), "project_history");
    if (preferred) return { ...preferred, reason: "context" as const };
  }
  return matchExecutorInText(ctx.input, presets, ctx.availableModels, true, "context");
}

export function inferWorkExecutor(ctx: ExecutorInferenceContext, targetCwd = "", previous?: Task): InferredExecutor | undefined {
  if (ctx.simpleMode && ctx.simpleTarget?.model?.trim()) {
    return {
      agentKind: ctx.simpleTarget.agentKind === "antigravity" ? "antigravity" : "lyra",
      model: ctx.simpleTarget.model.trim(),
      simple: true,
      reason: "simple_mode",
    };
  }

  const now = ctx.now ?? Date.now();
  const cliPresets = ctx.terminalMenuItems.filter(m => m.name.trim() && m.mode && m.mode !== "command");
  const availableModelSet = new Set(ctx.availableModels.map(m => m.value).filter(Boolean));

  // An executor named in an unrelated previous message is not a preference.
  const requested = requestedExecutor(ctx, targetCwd);
  if (requested) return requested;
  if (previous) {
    const same = sessionToExecutor({
      id: previous.id, ...previous.target, terminalThread: !!previous.terminal,
      terminalConfig: { menuItemId: previous.menuId, mode: previous.terminal },
    }, cliPresets, availableModelSet, "project_history");
    if (same) return same.executor;
  }

  // 2. User habits recorded in Bot memory (project-scoped first, then global).
  const memories = activeMemory(ctx.memory, now);
  const cwdBase = targetCwd ? pathBasename(targetCwd) : "";
  const inputLower = ctx.input.toLowerCase();
  const execKeyRe = /执行器|模型|cli|工具|编码|开发|默认|习惯|派发|agent|model|executor|codex|claude|agy|antigravity/i;
  const scopedMemories = memories.filter(m =>
    m.scope && ((cwdBase && m.scope.toLowerCase().includes(cwdBase)) || inputLower.includes(m.scope.toLowerCase())),
  );
  const globalMemories = memories.filter(m => !m.scope);
  for (const m of [...scopedMemories, ...globalMemories]) {
    if (m.kind !== "preference" && m.kind !== "decision" && !execKeyRe.test(m.key)) continue;
    const matched = matchExecutorInText(`${m.key} ${m.value}`, cliPresets, ctx.availableModels, false, "memory");
    if (matched) return matched;
  }

  // 3. History session habits: project-matched sessions first, then global history.
  const recentSessions = ordinarySessions(ctx.sessions);
  const normTarget = normPath(targetCwd);
  if (normTarget) {
    const projectSessions = recentSessions.filter(s => normPath(s.cwd) === normTarget);
    const fromProject = pickFromHistoryBucket(projectSessions, cliPresets, availableModelSet, "project_history");
    if (fromProject) return fromProject;
  }
  const fromGlobal = pickFromHistoryBucket(recentSessions, cliPresets, availableModelSet, "global_history");
  if (fromGlobal) return fromGlobal;

  // 4. Legacy saved Bot profile / worker (keeps old bots & deterministic test fixtures working when history is empty).
  if (ctx.legacyProfile) {
    if (ctx.legacyProfile.terminalMenuId) {
      const preset = cliPresets.find(p => p.id === ctx.legacyProfile!.terminalMenuId);
      if (preset) {
        return { agentKind: "lyra", model: preset.model || "", terminalMenuId: preset.id, reason: "legacy" };
      }
    }
    const model = ctx.legacyProfile.model?.trim();
    if (model) {
      const kind = ctx.legacyProfile.agentKind === "antigravity" ? "antigravity" : "lyra";
      return {
        agentKind: kind,
        model,
        reasoningEffort: model.includes("/variant/") ? "" : (ctx.legacyProfile.reasoningEffort || ""),
        terminalMenuId: undefined,
        reason: "legacy",
      };
    }
  }
  if (ctx.legacyWorker?.model?.trim()) {
    const kind = ctx.legacyWorker.agentKind === "antigravity" ? "antigravity" : "lyra";
    const model = ctx.legacyWorker.model.trim();
    return {
      agentKind: kind,
      model,
      reasoningEffort: model.includes("/variant/") ? "" : (ctx.legacyWorker.reasoningEffort || ""),
      terminalMenuId: undefined,
      reason: "legacy",
    };
  }

  // 5. Bot's own configured brain.
  const brainProfile = ctx.botBrain?.profile;
  if (ctx.botBrain?.mode === "cli" && brainProfile?.terminalMenuId) {
    const preset = cliPresets.find(p => p.id === brainProfile.terminalMenuId);
    if (preset) {
      return { agentKind: "lyra", model: preset.model || "", terminalMenuId: preset.id, reason: "brain" };
    }
  }
  if (ctx.botBrain?.mode === "lyra" && brainProfile?.model?.trim()) {
    const model = brainProfile.model.trim();
    return {
      agentKind: "lyra",
      model,
      reasoningEffort: model.includes("/variant/") ? "" : (brainProfile.reasoningEffort || ""),
      terminalMenuId: undefined,
      reason: "brain",
    };
  }

  // 6. Nova default Lyra model -> lightweight scene model.
  if (ctx.defaultLyraModel?.trim()) {
    return { agentKind: "lyra", model: ctx.defaultLyraModel.trim(), terminalMenuId: undefined, reason: "default" };
  }
  if (ctx.lightweightModel?.trim()) {
    return { agentKind: "lyra", model: ctx.lightweightModel.trim(), terminalMenuId: undefined, reason: "default" };
  }
  return undefined;
}

export type ToolItemLike = {
  kind?: string;
  title?: string;
  status?: string;
  rawInput?: unknown;
  content?: unknown;
};

const MUTATING_SHELL_RE = /(?:^|[\s;&|])(?:rm|del|rmdir|rd|erase|mv|move|cp|copy|xcopy|robocopy|mkdir|md|touch|chmod|chown|kill|taskkill|stop-process|remove-item|set-content|add-content|out-file|new-item|rename-item|move-item|copy-item|clear-content|tee|sed\s+-i|perl\s+-i|git\s+(?:commit|push|reset|checkout|switch|rebase|merge|cherry-pick|clean|stash|pull|add|rm|apply|am|tag)|npm\s+(?:install|i|ci|uninstall|publish|run|exec)|pnpm\s+(?:install|i|add|remove|publish|run)|yarn\s+(?:add|remove|install|publish)|cargo\s+(?:publish|install|add|remove)|pip\s+(?:install|uninstall)|winget|choco|scoop|brew|apt|apt-get)\b|(?:\d?>>?|1>|2>)\s*[^\s&]|\|\s*tee\b/i;
const SAFE_OTHER_TOOL_RE = /(?:^|[\s/·-])(?:polaris\b|read|ls|list|find|glob|grep|search|recall|context_budget|search_context|acp_status|web_search|fetch|get_|list_|read_|find_|inspect_|load_skill)/i;

/** Recognize read-only preparation before an intentional delegation. */
export function isReadOnlyToolItem(item: ToolItemLike): boolean {
  const kind = (item.kind ?? "").toLowerCase();
  if (kind === "read" || kind === "search") return true;
  if (kind === "edit" || kind === "write" || kind === "bot_dispatch") return false;
  if (kind === "execute" || kind === "bash" || kind === "shell") {
    const rawCmd = item.rawInput && typeof item.rawInput === "object" && !Array.isArray(item.rawInput)
      ? String((item.rawInput as Record<string, unknown>).command ?? (item.rawInput as Record<string, unknown>).cmd ?? "")
      : typeof item.rawInput === "string"
        ? item.rawInput
        : "";
    const inspect = `${rawCmd} ${item.title ?? ""}`;
    return !MUTATING_SHELL_RE.test(inspect);
  }
  return SAFE_OTHER_TOOL_RE.test(item.title ?? "");
}

function toolContentSnippet(content: unknown): string {
  if (!Array.isArray(content)) return "";
  const parts: string[] = [];
  for (const entry of content) {
    if (!entry || typeof entry !== "object") continue;
    const obj = entry as Record<string, unknown>;
    const text = typeof obj.text === "string"
      ? obj.text
      : obj.content && typeof obj.content === "object" && typeof (obj.content as Record<string, unknown>).text === "string"
        ? (obj.content as Record<string, unknown>).text as string
        : "";
    if (text.trim()) parts.push(text.trim());
  }
  return parts.join("\n").trim();
}

/** Extract compact sanitized clues from completed read-only tools before cancelling & handing off, so the worker avoids redoing already-finished reads. */
export function extractReadOnlyClues(tools: readonly ToolItemLike[], maxChars = 1200): string {
  const lines: string[] = [];
  let used = 0;
  for (const t of tools) {
    if (!/^(completed|done)$/i.test(t.status ?? "") || !isReadOnlyToolItem(t)) continue;
    const title = publicText(t.title ?? "").trim().slice(0, 80);
    const body = publicText(toolContentSnippet(t.content)).replace(/\s+/g, " ").trim().slice(0, 260);
    if (!title && !body) continue;
    if (sensitive(title) || sensitive(body)) continue;
    const entry = body ? `- ${title || "已查线索"}: ${body}` : `- 已查：${title}`;
    if (used + entry.length + 1 > maxChars) break;
    lines.push(entry);
    used += entry.length + 1;
  }
  if (!lines.length) return "";
  return "[前置只读排查线索（仅供参考，请在此基础上继续完成完整回答）]\n" + lines.join("\n");
}
