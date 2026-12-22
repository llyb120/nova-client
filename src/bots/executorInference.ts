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
    agyAccountId?: string;
  } | null;
  personalWork?: boolean;
};

export type AntigravityAccountSummary = {
  id: string;
  label?: string;
  email?: string;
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
  antigravityAccounts?: readonly AntigravityAccountSummary[];
  activeAntigravityAccountId?: string | null;
  antigravityModels?: readonly { value: string; name?: string }[];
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
  agyAccountId?: string;
  simple?: boolean;
  reason: "simple_mode" | "context" | "memory" | "project_history" | "global_history" | "legacy" | "brain" | "default";
};

export type ExecutorAmbiguity = {
  kind: "antigravity_preset" | "antigravity_account" | "antigravity_account_unbound" | "antigravity_missing";
  question: string;
  options: string[];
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

const EXECUTOR_NEGATION_BEFORE = /(?:不要|别|不用|不必|无需|没|非|勿|不)\s*(?:用|使用|采用|选择|选|让|交给|派给|切到|切换(?:到|成)?|改用|换成|换|走|跑)\s*$/i;
const EXECUTOR_STRONG_CUE_BEFORE = /(?:使用|采用|改用|换成|切到|切换(?:到|成)?|交给|派给|就用|请用|帮我用|给我用|直接用|优先用|默认用|统一用|这次用|本次用|还是用|再用|先用|都用)\s*$/i;
const EXECUTOR_CUE_BEFORE = /(?:^|[\s，,。；;：:！？!()（）]|(?:请|帮我|给我|那就|那我|我|直接|优先|默认|平时|习惯|一直|经常|统一|主要|这次|本次|今天|以后|还是|就|先|再|都|全部|这个|那个|任务|项目|代码|问题|方面|这边|这里|账号|模型))\s*(?:用|选|让|换|走|跑)\s*$|(?<![a-z0-9_])(?:via|with|using|prefer|use)\s+$/i;
const EXECUTOR_CUE_AFTER = /^\s*(?:来|去|帮我|处理|做|改|写|修|查|看|执行|开发|编码|排查|重构|分析|跑|写代码)/;
const ACCOUNT_CUE_AFTER = /^\s*(?:账号|账户|号|来|去|帮我|处理|做|改|写|修|查|看|执行|开发|编码|排查|重构|分析|跑)/;
const MODEL_ID_SHAPE = /(?:gpt-\d|claude[- ]|deepseek[- ]|gemini[- ]|qwen[- ]?\d|o[134]-|kimi[- ]|glm[- ]|sonnet|opus|haiku|flash|codex[- ])/i;

function cliModeAliasesFor(preset: TerminalMenuItem): string[] {
  const out = new Set<string>();
  if (preset.mode === "codex") {
    out.add("codex");
    out.add("codex cli");
  } else if (preset.mode === "antigravity") {
    out.add("antigravity cli");
    out.add("antigravity");
    out.add("agy cli");
    out.add("agy");
    out.add("反重力cli");
    out.add("反重力 cli");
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

function findPresetNameMatch(text: string, presetName: string): { index: number; length: number } | null {
  const trimmed = presetName.trim();
  if (trimmed.length < 2) return null;
  const direct = findTokenMatch(text, trimmed);
  if (direct) return direct;
  const compact = trimmed.replace(/\s+/g, "");
  if (compact !== trimmed && compact.length >= 2) {
    return findTokenMatch(text, compact);
  }
  return null;
}

function isBareReply(text: string): boolean {
  const trimmed = text.trim();
  return trimmed.length > 0 && trimmed.length <= 80 && !/[？?]/.test(trimmed) && !EXECUTOR_NEGATION_BEFORE.test(trimmed);
}

function matchCueOk(text: string, match: { index: number; length: number }, allowAccountAfter = false): boolean {
  const before = text.slice(Math.max(0, match.index - 24), match.index);
  if (EXECUTOR_NEGATION_BEFORE.test(before)) return false;
  const after = text.slice(match.index + match.length, match.index + match.length + 18);
  return EXECUTOR_STRONG_CUE_BEFORE.test(before)
    || EXECUTOR_CUE_BEFORE.test(before)
    || EXECUTOR_CUE_AFTER.test(after)
    || (allowAccountAfter && ACCOUNT_CUE_AFTER.test(after));
}

const GENERIC_AGY_NAMES = new Set(["反重力", "反重力cli", "antigravity", "antigravitycli", "agy", "agycli"]);

function isGenericAgyName(name: string): boolean {
  return GENERIC_AGY_NAMES.has(name.trim().toLowerCase().replace(/\s+/g, ""));
}

function findMatchingPresetsByName(
  text: string,
  presets: readonly TerminalMenuItem[],
  options?: { requireCue?: boolean; allowBare?: boolean; ignoreGenericAgy?: boolean },
): TerminalMenuItem[] {
  if (!text.trim() || !presets.length) return [];
  const requireCue = options?.requireCue ?? false;
  const bareOk = !!options?.allowBare && isBareReply(text);
  const ignoreGenericAgy = !!options?.ignoreGenericAgy;
  const hits: { preset: TerminalMenuItem; len: number }[] = [];
  for (const preset of presets) {
    if (ignoreGenericAgy && preset.mode === "antigravity" && isGenericAgyName(preset.name)) continue;
    const m = findPresetNameMatch(text, preset.name);
    if (!m) continue;
    if (!requireCue || bareOk || matchCueOk(text, m, preset.mode === "antigravity")) {
      hits.push({ preset, len: preset.name.trim().length });
    }
  }
  if (hits.length <= 1) return hits.map(h => h.preset);
  const maxLen = Math.max(...hits.map(h => h.len));
  return hits.filter(h => h.len === maxLen).map(h => h.preset);
}

function matchExecutorInText(
  text: string,
  cliPresets: readonly TerminalMenuItem[],
  availableModels: readonly { value: string; name?: string }[],
  requireCue: boolean,
  reason: InferredExecutor["reason"],
  allowBare = false,
): InferredExecutor | undefined {
  if (!text.trim()) return undefined;
  const bareOk = allowBare && isBareReply(text);

  // 1a. Check exact/compacted preset names across ALL CLI presets first (longest name wins),
  //     so a generic mode alias on presets[0] can never hijack a named preset later in the list.
  const namedPresets = findMatchingPresetsByName(text, cliPresets, { requireCue, allowBare });
  if (namedPresets.length === 1) {
    const preset = namedPresets[0];
    return {
      agentKind: "lyra",
      model: preset.model || "",
      terminalMenuId: preset.id,
      reason,
    };
  }

  // 1b. Check generic AI CLI mode aliases (Codex / Antigravity / Devin / Claude Code).
  for (const preset of cliPresets) {
    for (const alias of cliModeAliasesFor(preset)) {
      const m = findTokenMatch(text, alias);
      if (!m) continue;
      if (!requireCue || bareOk || matchCueOk(text, m)) {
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
      key: `cli:${preset.id}:${preset.mode === "antigravity" ? (session.terminalConfig?.agyAccountId || preset.agyAccountId || "") : ""}:${preset.mode === "antigravity" ? (session.terminalConfig?.model?.trim() || preset.model?.trim() || "") : ""}`,
      executor: {
        agentKind: "lyra",
        model: (preset.model?.trim() || session.terminalConfig?.model?.trim() || ""),
        terminalMenuId: preset.id,
        ...(preset.mode === "antigravity" && !preset.agyAccountId && session.terminalConfig?.agyAccountId
          ? { agyAccountId: session.terminalConfig.agyAccountId }
          : {}),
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

function accountDisplayName(acc: AntigravityAccountSummary): string {
  const label = acc.label?.trim();
  const email = acc.email?.trim();
  if (label && email && label !== email) return `${label} (${email})`;
  return label || email || acc.id;
}

function accountTokens(acc: AntigravityAccountSummary): string[] {
  const out = new Set<string>();
  const label = acc.label?.trim();
  const email = acc.email?.trim();
  if (label && label.length >= 2) out.add(label);
  if (email && email.length >= 3) {
    out.add(email);
    const local = email.split("@")[0]?.trim();
    if (local && local.length >= 3) out.add(local);
  }
  return [...out].sort((a, b) => b.length - a.length);
}

function findMatchingAccounts(
  text: string,
  accounts: readonly AntigravityAccountSummary[],
  requireCue = false,
  allowBare = false,
): AntigravityAccountSummary[] {
  if (!text.trim() || !accounts.length) return [];
  const bareOk = allowBare && isBareReply(text);
  return accounts.filter(acc => accountTokens(acc).some(tok => {
    const m = findTokenMatch(text, tok);
    if (!m) return false;
    return !requireCue || bareOk || matchCueOk(text, m, true);
  }));
}

function findMatchingAgyModel(text: string, models: readonly { value: string; name?: string }[]): string | undefined {
  if (!text.trim()) return undefined;
  const candidates: { token: string; value: string }[] = [];
  for (const opt of models) {
    const value = opt.value?.trim();
    if (!value) continue;
    candidates.push({ token: value, value });
    if (opt.name?.trim() && opt.name.trim().length >= 3) {
      candidates.push({ token: opt.name.trim(), value });
    }
    const slug = value.split("/").pop()?.trim() ?? "";
    if (slug.length >= 4) candidates.push({ token: slug, value });
  }
  candidates.sort((a, b) => b.token.length - a.token.length);
  for (const cand of candidates) {
    if (findTokenMatch(text, cand.token)) return cand.value;
  }
  return undefined;
}

function mentionsAntigravityRequest(text: string, allowBare = false): boolean {
  const bareOk = allowBare && isBareReply(text);
  for (const token of ["antigravity cli", "antigravity", "agy cli", "agy", "反重力cli", "反重力 cli", "反重力"]) {
    const m = findTokenMatch(text, token);
    if (m && (bareOk || matchCueOk(text, m))) return true;
  }
  return false;
}

function formatAgyPresetOption(preset: TerminalMenuItem, accounts: readonly AntigravityAccountSummary[]): string {
  const acc = preset.agyAccountId ? accounts.find(a => a.id === preset.agyAccountId) : undefined;
  const accLabel = acc ? (acc.label?.trim() || acc.email?.trim() || "") : "";
  const model = preset.model?.trim() || "";
  const extra: string[] = [];
  const nameLower = preset.name.toLowerCase();
  if (accLabel && !nameLower.includes(accLabel.toLowerCase())) extra.push(accLabel);
  if (model && !nameLower.includes(model.toLowerCase())) extra.push(model);
  const label = extra.length ? `${preset.name}（${extra.join(" · ")}）` : preset.name;
  return /反重力|antigravity|agy/i.test(preset.name) ? `用 ${label}` : `用反重力 · ${label}`;
}

function scoreRecentKeys<T>(
  sessions: readonly HistorySessionSummary[],
  keyFn: (s: HistorySessionSummary) => { key: string; value: T } | undefined,
): { winner?: T; clear: boolean } {
  const scores = new Map<string, { score: number; value: T; topManual: boolean }>();
  let rank = 0;
  let firstManualKey: string | undefined;
  for (const s of sessions) {
    if (rank >= 20) break;
    const mapped = keyFn(s);
    if (!mapped) continue;
    const isManual = !s.personalWork;
    if (isManual && firstManualKey === undefined) firstManualKey = mapped.key;
    const baseWeight = isManual ? 1.0 : 0.1;
    const delta = baseWeight / (1 + rank * 0.45) + (rank === 0 ? 0.25 * baseWeight : 0);
    const prev = scores.get(mapped.key);
    if (prev) {
      prev.score += delta;
      if (mapped.key === firstManualKey) prev.topManual = true;
    } else {
      scores.set(mapped.key, { score: delta, value: mapped.value, topManual: mapped.key === firstManualKey });
    }
    rank++;
  }
  const ranked = [...scores.entries()].sort((a, b) => b[1].score - a[1].score);
  if (!ranked.length) return { clear: false };
  if (ranked.length === 1) return { winner: ranked[0][1].value, clear: true };
  const [topKey, top] = ranked[0];
  const [, second] = ranked[1];
  const clear = top.score >= second.score * 1.25 || (topKey === firstManualKey && top.score >= second.score);
  return { winner: top.value, clear };
}

type ResolveAntigravityOptions = {
  sourceText?: string;
  reason?: InferredExecutor["reason"];
  skipMemory?: boolean;
};

function unboundAccountAmbiguity(
  account: AntigravityAccountSummary,
  agyPresets: readonly TerminalMenuItem[],
  accounts: readonly AntigravityAccountSummary[],
): ExecutorAmbiguity {
  return {
    kind: "antigravity_account_unbound",
    question: `已识别到你想用反重力账号「${accountDisplayName(account)}」，但当前终端菜单中没有绑定该账号的预设，也没有「使用当前登录的账号」的通用反重力预设。请先在「设置 → 终端菜单」添加对应预设，或这次改用以下已有预设：`,
    options: agyPresets.slice(0, 6).map(p => formatAgyPresetOption(p, accounts)),
  };
}

function resolveAntigravityRequest(
  ctx: ExecutorInferenceContext,
  cwd: string,
  agyPresets: readonly TerminalMenuItem[],
  options?: ResolveAntigravityOptions,
): { executor?: InferredExecutor; ambiguity?: ExecutorAmbiguity } {
  const sourceText = options?.sourceText ?? ctx.input;
  const reason: InferredExecutor["reason"] = options?.reason ?? "context";
  const skipMemory = !!options?.skipMemory;
  const accounts = ctx.antigravityAccounts ?? [];
  const agyModels = ctx.antigravityModels ?? [];
  const now = ctx.now ?? Date.now();
  const memories = activeMemory(ctx.memory, now);
  const cwdBase = cwd ? pathBasename(cwd) : "";
  const inputLower = ctx.input.toLowerCase();
  const rankedMemories = [
    ...memories.filter(m => m.scope && ((cwdBase && m.scope.toLowerCase().includes(cwdBase)) || inputLower.includes(m.scope.toLowerCase()))),
    ...memories.filter(m => !m.scope),
  ];
  const agySessions = ordinarySessions(ctx.sessions).filter(
    t => t.terminalThread && t.terminalConfig?.mode === "antigravity",
  );
  const projectAgySessions = cwd
    ? agySessions.filter(t => normPath(t.cwd) === normPath(cwd))
    : [];

  if (agyPresets.length === 0) {
    return {
      ambiguity: {
        kind: "antigravity_missing",
        question: "当前还没有配置「反重力 CLI」终端预设。请先在「设置 → 终端菜单」添加反重力 CLI（可指定账号与模型），或告诉我改用其他执行器？",
        options: [],
      },
    };
  }

  // Resolve preferred account/model helper for a flexible preset (blank account or blank model).
  const enrichPreset = (
    preset: TerminalMenuItem,
    forcedAccount?: AntigravityAccountSummary,
    forcedModel?: string,
  ): { executor?: InferredExecutor; ambiguity?: ExecutorAmbiguity } => {
    const pinnedAccountId = preset.agyAccountId?.trim() || undefined;
    if (forcedAccount && pinnedAccountId && pinnedAccountId !== forcedAccount.id) {
      return { ambiguity: unboundAccountAmbiguity(forcedAccount, agyPresets, accounts) };
    }
    let resolvedAccountId = pinnedAccountId || forcedAccount?.id || undefined;
    let resolvedModel = preset.model?.trim() || forcedModel?.trim() || "";

    if (!resolvedAccountId) {
      // 1. Explicit account mention in source text
      const mentioned = findMatchingAccounts(sourceText, accounts);
      if (mentioned.length === 1) {
        resolvedAccountId = mentioned[0].id;
      } else if (!skipMemory) {
        // 2. Account preference in Bot memory
        for (const m of rankedMemories) {
          const text = `${m.key} ${m.value}`;
          if (m.kind !== "preference" && m.kind !== "decision" && !/反重力|antigravity|agy|账号|account|执行器/i.test(text)) continue;
          const memMatch = findMatchingAccounts(text, accounts);
          if (memMatch.length === 1) {
            resolvedAccountId = memMatch[0].id;
            break;
          }
        }
      }
      // 3. Recent Antigravity session habit (project first, then global)
      if (!resolvedAccountId && accounts.length > 0) {
        const validIds = new Set(accounts.map(a => a.id));
        const pickAccount = (bucket: readonly HistorySessionSummary[]) =>
          scoreRecentKeys(bucket, s => {
            const aid = s.terminalConfig?.agyAccountId?.trim();
            return aid && validIds.has(aid) ? { key: aid, value: aid } : undefined;
          });
        const fromProject = pickAccount(projectAgySessions);
        if (fromProject.winner && fromProject.clear) {
          resolvedAccountId = fromProject.winner;
        } else {
          const fromGlobal = pickAccount(agySessions);
          if (fromGlobal.winner && fromGlobal.clear) {
            resolvedAccountId = fromGlobal.winner;
          }
        }
      }
      // 4. Configured active Antigravity account as clean fallback when no history exists
      if (!resolvedAccountId && ctx.activeAntigravityAccountId?.trim()) {
        const activeId = ctx.activeAntigravityAccountId.trim();
        if (accounts.some(a => a.id === activeId)) {
          resolvedAccountId = activeId;
        }
      }
      // 5. If multiple accounts exist and no clear recent habit or mention -> ask user!
      if (!resolvedAccountId && accounts.length > 1) {
        return {
          ambiguity: {
            kind: "antigravity_account",
            question: "检测到多个反重力账号，近期没有明确的默认使用习惯。这次要用哪个账号（也可以顺便指定模型）？",
            options: accounts.slice(0, 6).map(acc => `用反重力（${accountDisplayName(acc)}）`),
          },
        };
      }
      if (!resolvedAccountId && accounts.length === 1) {
        resolvedAccountId = accounts[0].id;
      }
    }

    if (!resolvedModel) {
      // 1. Explicit model mention in source text
      const mentionedModel = findMatchingAgyModel(sourceText, agyModels);
      if (mentionedModel) {
        resolvedModel = mentionedModel;
      } else if (!skipMemory) {
        // 2. Model preference in Bot memory
        for (const m of rankedMemories) {
          const text = `${m.key} ${m.value}`;
          if (m.kind !== "preference" && m.kind !== "decision" && !/反重力|antigravity|agy|模型|model|执行器/i.test(text)) continue;
          const memModel = findMatchingAgyModel(text, agyModels);
          if (memModel) {
            resolvedModel = memModel;
            break;
          }
        }
      }
      // 3. Recent Antigravity session model habit (same account + project -> project -> same account -> global)
      if (!resolvedModel) {
        const buckets = [
          resolvedAccountId ? projectAgySessions.filter(s => s.terminalConfig?.agyAccountId === resolvedAccountId) : [],
          projectAgySessions,
          resolvedAccountId ? agySessions.filter(s => s.terminalConfig?.agyAccountId === resolvedAccountId) : [],
          agySessions,
        ];
        for (const bucket of buckets) {
          if (!bucket.length) continue;
          const picked = scoreRecentKeys(bucket, s => {
            const m = s.terminalConfig?.model?.trim();
            return m ? { key: m.toLowerCase(), value: m } : undefined;
          });
          if (picked.winner) {
            resolvedModel = picked.winner;
            break;
          }
        }
      }
    }

    return {
      executor: {
        agentKind: "lyra",
        model: resolvedModel,
        terminalMenuId: preset.id,
        ...(resolvedAccountId && !pinnedAccountId ? { agyAccountId: resolvedAccountId } : {}),
        reason,
      },
    };
  };

  let candidates = [...agyPresets];
  let forcedAccount: AntigravityAccountSummary | undefined;
  let forcedModel: string | undefined;

  // 1. Match explicit preset name (ignoring generic aliases like "反重力"/"Antigravity"),
  //    account label/email, or model in source text.
  const byName = findMatchingPresetsByName(sourceText, candidates, { ignoreGenericAgy: true });
  if (byName.length > 0) candidates = byName;

  const mentionedAccounts = findMatchingAccounts(sourceText, accounts);
  if (mentionedAccounts.length === 1) {
    const targetAcc = mentionedAccounts[0];
    forcedAccount = targetAcc;
    const pinnedMatch = candidates.filter(p => p.agyAccountId?.trim() === targetAcc.id);
    if (pinnedMatch.length > 0) {
      candidates = pinnedMatch;
    } else {
      const flexibleMatch = candidates.filter(p => !p.agyAccountId?.trim());
      if (flexibleMatch.length > 0) {
        candidates = flexibleMatch;
      } else {
        // Explicit account has no matching pinned preset and no flexible preset:
        // never silently launch a different account!
        return { ambiguity: unboundAccountAmbiguity(targetAcc, agyPresets, accounts) };
      }
    }
  } else if (mentionedAccounts.length > 1) {
    const accIds = new Set(mentionedAccounts.map(a => a.id));
    const pinnedMatch = candidates.filter(p => p.agyAccountId?.trim() && accIds.has(p.agyAccountId.trim()));
    if (pinnedMatch.length > 0) candidates = pinnedMatch;
  }

  const mentionedModel = findMatchingAgyModel(sourceText, [
    ...agyModels,
    ...candidates.filter(p => p.model?.trim()).map(p => ({ value: p.model!.trim() })),
  ]);
  if (mentionedModel) {
    forcedModel = mentionedModel;
    const byModel = candidates.filter(p => p.model?.trim().toLowerCase() === mentionedModel.toLowerCase());
    if (byModel.length > 0) {
      candidates = byModel;
    } else {
      const flexModel = candidates.filter(p => !p.model?.trim());
      if (flexModel.length > 0) candidates = flexModel;
    }
  }

  if (candidates.length === 1) {
    return enrichPreset(candidates[0], forcedAccount, forcedModel);
  }

  // 2. Check Bot memory for an explicit preset / account / model preference.
  if (!skipMemory) {
    for (const m of rankedMemories) {
      const text = `${m.key} ${m.value}`;
      if (m.kind !== "preference" && m.kind !== "decision" && !/反重力|antigravity|agy|执行器|账号|模型/i.test(text)) continue;
      let narrowed = false;
      const memByName = findMatchingPresetsByName(text, candidates, { ignoreGenericAgy: true });
      if (memByName.length > 0) {
        candidates = memByName;
        narrowed = true;
      }
      const memAccs = findMatchingAccounts(text, accounts);
      if (!forcedAccount && memAccs.length === 1) {
        const memAcc = memAccs[0];
        const memPinned = candidates.filter(p => p.agyAccountId?.trim() === memAcc.id);
        if (memPinned.length > 0) {
          candidates = memPinned;
          forcedAccount = memAcc;
          narrowed = true;
        } else {
          const memFlex = candidates.filter(p => !p.agyAccountId?.trim());
          if (memFlex.length > 0) {
            candidates = memFlex;
            forcedAccount = memAcc;
            narrowed = true;
          } else {
            return { ambiguity: unboundAccountAmbiguity(memAcc, agyPresets, accounts) };
          }
        }
      } else if (!forcedAccount && memAccs.length > 1) {
        const accIds = new Set(memAccs.map(a => a.id));
        const memPinned = candidates.filter(p => p.agyAccountId?.trim() && accIds.has(p.agyAccountId.trim()));
        if (memPinned.length > 0) {
          candidates = memPinned;
          narrowed = true;
        }
      }
      const memModel = !forcedModel
        ? findMatchingAgyModel(text, [
          ...agyModels,
          ...candidates.filter(p => p.model?.trim()).map(p => ({ value: p.model!.trim() })),
        ])
        : undefined;
      if (memModel) {
        forcedModel = memModel;
        const memByModel = candidates.filter(p => p.model?.trim().toLowerCase() === memModel.toLowerCase());
        if (memByModel.length > 0) {
          candidates = memByModel;
          narrowed = true;
        } else {
          const memFlexModel = candidates.filter(p => !p.model?.trim());
          if (memFlexModel.length > 0) {
            candidates = memFlexModel;
            narrowed = true;
          }
        }
      }
      if (candidates.length === 1) return enrichPreset(candidates[0], forcedAccount, forcedModel);
      if (narrowed) break;
    }
  }

  // 3. Match recent Antigravity session habits (project first, then global), matching by
  //    menuItemId OR (agyAccountId + model) OR unique agyAccountId.
  const matchSessionToCandidate = (s: HistorySessionSummary): { key: string; value: TerminalMenuItem } | undefined => {
    const cfg = s.terminalConfig;
    if (!cfg) return undefined;
    if (cfg.menuItemId) {
      const exact = candidates.find(p => p.id === cfg.menuItemId);
      if (exact) return { key: exact.id, value: exact };
    }
    const sid = cfg.agyAccountId?.trim();
    const smodel = cfg.model?.trim().toLowerCase() || "";
    if (sid) {
      const byAccModel = smodel
        ? candidates.filter(p => p.agyAccountId === sid && (p.model?.trim().toLowerCase() || "") === smodel)
        : [];
      if (byAccModel.length === 1) return { key: byAccModel[0].id, value: byAccModel[0] };
      const byAcc = candidates.filter(p => p.agyAccountId === sid);
      if (byAcc.length === 1) return { key: byAcc[0].id, value: byAcc[0] };
    }
    if (smodel) {
      const byModel = candidates.filter(p => (p.model?.trim().toLowerCase() || "") === smodel);
      if (byModel.length === 1) return { key: byModel[0].id, value: byModel[0] };
    }
    return undefined;
  };

  const fromProject = scoreRecentKeys(projectAgySessions, matchSessionToCandidate);
  if (fromProject.winner && fromProject.clear) return enrichPreset(fromProject.winner, forcedAccount, forcedModel);

  const fromGlobal = scoreRecentKeys(agySessions, matchSessionToCandidate);
  if (fromGlobal.winner && fromGlobal.clear) return enrichPreset(fromGlobal.winner, forcedAccount, forcedModel);

  // 4. Still ambiguous -> ask user instead of blindly picking candidates[0]!
  return {
    ambiguity: {
      kind: "antigravity_preset",
      question: forcedAccount
        ? `账号「${accountDisplayName(forcedAccount)}」对应多个反重力 CLI 配置（不同模型），这次要用哪一个？`
        : "检测到多个反重力 CLI 配置（不同账号/模型），近期没有明确的默认习惯。这次要用哪一个？",
      options: candidates.slice(0, 6).map(p => formatAgyPresetOption(p, accounts)),
    },
  };
}

// Match the current instruction independently of memory and prior turns.
// For Antigravity CLI (which can vary across accounts & models), follows recent habits
// and returns an explicit `ambiguity` prompt when multiple choices have no clear habit.
export function resolveRequestedExecutor(
  ctx: ExecutorInferenceContext,
  cwd = "",
  options?: { allowBare?: boolean },
): { executor?: InferredExecutor; ambiguity?: ExecutorAmbiguity } {
  if (ctx.simpleMode) return {};
  const allowBare = !!options?.allowBare;
  const presets = ctx.terminalMenuItems.filter(m => m.name.trim() && m.mode && m.mode !== "command");
  const agyPresets = presets.filter(p => p.mode === "antigravity");

  // Handle explicit Antigravity CLI requests, Antigravity preset names (e.g. "用 119 N哥", "用 aj"),
  // and direct Antigravity account mentions (e.g. "用 llyb119", "用 bin045454 账号").
  const namedAgy = findMatchingPresetsByName(ctx.input, agyPresets, { requireCue: !allowBare, allowBare });
  const mentionedAgyAccounts = findMatchingAccounts(ctx.input, ctx.antigravityAccounts ?? [], !allowBare, allowBare);
  if (mentionsAntigravityRequest(ctx.input, allowBare) || namedAgy.length > 0 || mentionedAgyAccounts.length > 0) {
    return resolveAntigravityRequest(ctx, cwd, agyPresets);
  }

  const matches = presets.filter(p => matchExecutorInText(ctx.input, [p], [], true, "context", allowBare));
  if (matches.length > 1) {
    const named = findMatchingPresetsByName(ctx.input, matches, { requireCue: !allowBare, allowBare });
    if (named.length === 1) return { executor: matchExecutorInText(ctx.input, named, [], true, "context", allowBare) };
    const ids = new Set(matches.map(p => p.id));
    const history = ordinarySessions(ctx.sessions).filter(t => t.terminalThread && ids.has(t.terminalConfig?.menuItemId ?? ""));
    const project = history.filter(t => cwd && normPath(t.cwd) === normPath(cwd));
    const preferred = pickFromHistoryBucket(project.length ? project : history, matches, new Set(), "project_history");
    if (preferred) return { executor: { ...preferred, reason: "context" as const } };
  }
  return { executor: matchExecutorInText(ctx.input, presets, ctx.availableModels, true, "context", allowBare) };
}

export function requestedExecutor(ctx: ExecutorInferenceContext, cwd = "") {
  return resolveRequestedExecutor(ctx, cwd).executor;
}

export function resolveWorkExecutor(
  ctx: ExecutorInferenceContext,
  targetCwd = "",
  previous?: Task,
): { executor?: InferredExecutor; ambiguity?: ExecutorAmbiguity } {
  if (ctx.simpleMode && ctx.simpleTarget?.model?.trim()) {
    return {
      executor: {
        agentKind: ctx.simpleTarget.agentKind === "antigravity" ? "antigravity" : "lyra",
        model: ctx.simpleTarget.model.trim(),
        simple: true,
        reason: "simple_mode",
      },
    };
  }

  const now = ctx.now ?? Date.now();
  const cliPresets = ctx.terminalMenuItems.filter(m => m.name.trim() && m.mode && m.mode !== "command");
  const agyPresets = cliPresets.filter(p => p.mode === "antigravity");
  const availableModelSet = new Set(ctx.availableModels.map(m => m.value).filter(Boolean));

  // 1. Explicit executor/preset/account request in current input always wins.
  const requested = resolveRequestedExecutor(ctx, targetCwd);
  if (requested.executor || requested.ambiguity) return requested;
  if (previous) {
    const prevSession = ctx.sessions.find(s => s.id === previous.id);
    const same = sessionToExecutor({
      id: previous.id,
      ...previous.target,
      terminalThread: !!previous.terminal,
      terminalConfig: {
        menuItemId: previous.menuId ?? prevSession?.terminalConfig?.menuItemId,
        mode: previous.terminal ?? prevSession?.terminalConfig?.mode,
        model: previous.target.model?.trim() || prevSession?.terminalConfig?.model?.trim() || "",
        agyAccountId: previous.agyAccountId?.trim() || prevSession?.terminalConfig?.agyAccountId?.trim() || undefined,
      },
    }, cliPresets, availableModelSet, "project_history");
    if (same) return { executor: same.executor };
  }

  // 2. User habits recorded in Bot memory (project-scoped first, then global).
  const memories = activeMemory(ctx.memory, now);
  const cwdBase = targetCwd ? pathBasename(targetCwd) : "";
  const inputLower = ctx.input.toLowerCase();
  const execKeyRe = /执行器|模型|cli|工具|编码|开发|默认|习惯|派发|账号|预设|agent|model|executor|account|codex|claude|agy|antigravity/i;
  const scopedMemories = memories.filter(m =>
    m.scope && ((cwdBase && m.scope.toLowerCase().includes(cwdBase)) || inputLower.includes(m.scope.toLowerCase())),
  );
  const globalMemories = memories.filter(m => !m.scope);
  for (const m of [...scopedMemories, ...globalMemories]) {
    if (m.kind !== "preference" && m.kind !== "decision" && !execKeyRe.test(m.key)) continue;
    const text = `${m.key} ${m.value}`;
    const mentionsAgyMemory =
      /(?:反重力|antigravity|agy)/i.test(text)
      || findMatchingPresetsByName(text, agyPresets).length > 0
      || findMatchingAccounts(text, ctx.antigravityAccounts ?? [], false).length > 0;
    if (mentionsAgyMemory && agyPresets.length > 0) {
      const agyResolved = resolveAntigravityRequest(ctx, targetCwd, agyPresets, {
        sourceText: text,
        reason: "memory",
        skipMemory: true,
      });
      if (agyResolved.executor || agyResolved.ambiguity) return agyResolved;
    }
    const matched = matchExecutorInText(text, cliPresets, ctx.availableModels, false, "memory");
    if (matched) return { executor: matched };
  }

  // 3. History session habits: project-matched sessions first, then global history.
  const recentSessions = ordinarySessions(ctx.sessions);
  const normTarget = normPath(targetCwd);
  if (normTarget) {
    const projectSessions = recentSessions.filter(s => normPath(s.cwd) === normTarget);
    const fromProject = pickFromHistoryBucket(projectSessions, cliPresets, availableModelSet, "project_history");
    if (fromProject) return { executor: fromProject };
  }
  const fromGlobal = pickFromHistoryBucket(recentSessions, cliPresets, availableModelSet, "global_history");
  if (fromGlobal) return { executor: fromGlobal };

  // 4. Legacy saved Bot profile / worker (keeps old bots & deterministic test fixtures working when history is empty).
  if (ctx.legacyProfile) {
    if (ctx.legacyProfile.terminalMenuId) {
      const preset = cliPresets.find(p => p.id === ctx.legacyProfile!.terminalMenuId);
      if (preset) {
        return {
          executor: {
            agentKind: "lyra",
            model: preset.model?.trim() || ctx.legacyProfile.model?.trim() || "",
            terminalMenuId: preset.id,
            ...(preset.mode === "antigravity" && !preset.agyAccountId?.trim() && ctx.legacyProfile.agyAccountId?.trim()
              ? { agyAccountId: ctx.legacyProfile.agyAccountId.trim() }
              : {}),
            reason: "legacy",
          },
        };
      }
    }
    const model = ctx.legacyProfile.model?.trim();
    if (model) {
      const kind = ctx.legacyProfile.agentKind === "antigravity" ? "antigravity" : "lyra";
      return {
        executor: {
          agentKind: kind,
          model,
          reasoningEffort: model.includes("/variant/") ? "" : (ctx.legacyProfile.reasoningEffort || ""),
          terminalMenuId: undefined,
          reason: "legacy",
        },
      };
    }
  }
  if (ctx.legacyWorker?.model?.trim()) {
    const kind = ctx.legacyWorker.agentKind === "antigravity" ? "antigravity" : "lyra";
    const model = ctx.legacyWorker.model.trim();
    return {
      executor: {
        agentKind: kind,
        model,
        reasoningEffort: model.includes("/variant/") ? "" : (ctx.legacyWorker.reasoningEffort || ""),
        terminalMenuId: undefined,
        reason: "legacy",
      },
    };
  }

  // 5. Bot's own configured brain.
  const brainProfile = ctx.botBrain?.profile;
  if (ctx.botBrain?.mode === "cli" && brainProfile?.terminalMenuId) {
    const preset = cliPresets.find(p => p.id === brainProfile.terminalMenuId);
    if (preset) {
      return { executor: { agentKind: "lyra", model: preset.model || "", terminalMenuId: preset.id, reason: "brain" } };
    }
  }
  if (ctx.botBrain?.mode === "lyra" && brainProfile?.model?.trim()) {
    const model = brainProfile.model.trim();
    return {
      executor: {
        agentKind: "lyra",
        model,
        reasoningEffort: model.includes("/variant/") ? "" : (brainProfile.reasoningEffort || ""),
        terminalMenuId: undefined,
        reason: "brain",
      },
    };
  }

  // 6. Nova default Lyra model -> lightweight scene model.
  if (ctx.defaultLyraModel?.trim()) {
    return { executor: { agentKind: "lyra", model: ctx.defaultLyraModel.trim(), terminalMenuId: undefined, reason: "default" } };
  }
  if (ctx.lightweightModel?.trim()) {
    return { executor: { agentKind: "lyra", model: ctx.lightweightModel.trim(), terminalMenuId: undefined, reason: "default" } };
  }
  return {};
}

export function inferWorkExecutor(ctx: ExecutorInferenceContext, targetCwd = "", previous?: Task): InferredExecutor | undefined {
  return resolveWorkExecutor(ctx, targetCwd, previous).executor;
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
  if (kind === "read" || kind === "search" || kind === "bot_history" || kind === "bot_read_session") return true;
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
