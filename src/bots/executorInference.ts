import type { BotBrainConfig, Task } from "./conversation.ts";
import { agyAliases, agyKey, sameAgyLevel, type AgyChoice } from "../agyModel.ts";
import { isOperationDefault, isProjectRule, matchesOperation, type Memory } from "./memory.ts";
import { narrowsScope } from "./routing.ts";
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
  continuationScope?: string;
  recentUserLines?: readonly string[];
  memory: readonly Memory[];
  sessions: readonly HistorySessionSummary[];
  projects: readonly string[];
  terminalMenuItems: readonly TerminalMenuItem[];
  availableModels: readonly { value: string; name?: string }[];
  antigravityAccounts?: readonly AntigravityAccountSummary[];
  activeAntigravityAccountId?: string | null;
  antigravityModels?: readonly AgyChoice[];
  antigravityLevels?: readonly AgyChoice[];
  defaultLyraModel?: string;
  lightweightModel?: string;
  simpleMode?: boolean;
  simpleTarget?: { agentKind: string; model: string };
  botBrain?: BotBrainConfig;
  legacyProfile?: SessionProfile;
  legacyWorker?: { agentKind: string; model: string; reasoningEffort?: string };
  legacyCwd?: string;
  avoidAntigravity?: boolean;
  now?: number;
};

export type InferredExecutor = {
  agentKind: "lyra" | "antigravity";
  model: string;
  reasoningEffort?: string;
  terminalMenuId?: string;
  agyAccountId?: string;
  simple?: boolean;
  genericLyra?: boolean;
  reason: "simple_mode" | "context" | "memory" | "project_history" | "global_history" | "legacy" | "brain" | "default";
};

export type ExecutorAmbiguity = {
  kind:
    | "antigravity_preset"
    | "antigravity_account"
    | "antigravity_account_unbound"
    | "antigravity_missing"
    | "executor_unmatched";
  question: string;
  options: string[];
};

export function normPath(raw?: string | null): string {
  const s = (raw ?? "").trim().replace(/[\\/]+$/, "");
  if (!s) return "";
  const unified = s.replace(/\\/g, "/");
  return /^[a-z]:/i.test(unified) ? unified.toLowerCase() : unified;
}

export function isScratchLikePath(raw?: string | null): boolean {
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

// A durable project rule needs a stronger match than a fuzzy history hint.
// Prefer whole paths, then complete folder names, then unique project tokens.
export function namedProjects(input: string, candidates: readonly string[]) {
  const text = input.replace(/\\/g, "/").toLowerCase();
  const token = (name: string) => new RegExp("(?:^|[^a-z0-9_.-])" + escapeRegExp(name) + "(?:$|[^a-z0-9_.-])", "i").test(text);
  const paths = candidates.filter(p => normPath(p) && token(normPath(p)));
  // Never turn a different (or temporary) absolute path into a project
  // alias just because its last component resembles a registered folder.
  if (paths.length || /(?:^|[^a-z0-9_.-])(?:[a-z]:)?\/[a-z0-9_.-]/i.test(text)) return paths;
  const names = candidates.filter(p => pathBasename(p).length > 1 && token(pathBasename(p)));
  if (names.length) return names;
  return candidates.filter(p => pathBasename(p).split(/[-_.\s]+/).some(t =>
    t.length >= 3 && !/^(?:src|app|web|dev|pro|main|master|develop|repo|code|test|client|server)$/.test(t) && token(t)));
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
    .filter(m => !isOperationDefault(m) && !isProjectRule(m) && (m.expiresAt === undefined || m.expiresAt > now))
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
  const now = ctx.now ?? Date.now();
  const rules = ctx.memory.filter(m => isProjectRule(m) && (m.expiresAt === undefined || m.expiresAt > now));
  const named = rules.filter(m => /^[a-z0-9_-]+$/i.test(m.scope)
    ? new RegExp('(?:^|[^a-z0-9_-])' + escapeRegExp(m.scope) + '(?:$|[^a-z0-9_-])', "i").test(ctx.input)
    : ctx.input.toLowerCase().includes(m.scope.toLowerCase()));
  const matches = named.length ? named : rules.filter(m => m.scope === ctx.continuationScope);
  const paths = new Set(matches.map(m => normPath(m.value)));
  const corrected = paths.size === 1 && ctx.projects.find(p => paths.has(normPath(p)) && !isScratchLikePath(p));
  if (direct && !corrected) return direct;

  const recentSessions = ordinarySessions(ctx.sessions);
  const nonScratchSessionCwds = recentSessions
    .filter(s => !s.ephemeral && s.cwd?.trim() && !isScratchLikePath(s.cwd))
    .map(s => s.cwd!.trim());
  const projectCwds = ctx.projects.map(p => p.trim()).filter(Boolean);
  const scratchSessionCwds = recentSessions
    .filter(s => s.cwd?.trim() && isScratchLikePath(s.cwd))
    .map(s => s.cwd!.trim());
  const candidates = [...new Set([...nonScratchSessionCwds, ...projectCwds, ...scratchSessionCwds])];

  // The current user can override a learned route. A stale planner guess,
  // a prior turn or an unrelated recent session cannot override it.
  if (corrected) {
    const path = extractExplicitDirPath(ctx.input);
    if (path) return path;
    const mentioned = namedProjects(ctx.input, candidates);
    if (!mentioned.length) return corrected;
    if (direct && mentioned.some(p => normPath(p) === normPath(direct))) return direct;
    return mentioned[0];
  }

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

const EXECUTOR_NEGATION_BEFORE = /(?:(?:不是|并非|而非|没有)\s*|(?:^|[\s，,。；;：:！!()（）])无\s*|(?:不要|别|不用|不必|无需|没|非|勿|不)\s*(?:用|使用|采用|选择|选|让|交给|派给|切到|切换(?:到|成)?|改用|换成|换|走|跑))\s*$|(?<![a-z0-9_])(?:not|don't\s+use|do\s+not\s+use|avoid|without)\s+$/i;
const EXECUTOR_STRONG_CUE_BEFORE = /(?:使用|采用|改用|换成|切到|切换(?:到|成)?|交给|派给|就用|请用|帮我用|给我用|直接用|优先用|默认用|统一用|这次用|本次用|还是用|再用|先用|都用)\s*$/i;
const EXECUTOR_CUE_BEFORE = /(?:^|[\s，,。；;：:！？!()（）]|(?:请|帮我|给我|那就|那我|我|直接|优先|默认|平时|习惯|一直|经常|统一|主要|这次|本次|今天|以后|还是|就|先|再|都|全部|这个|那个|任务|项目|代码|问题|方面|这边|这里|账号|模型))\s*(?:用|选|让|换|走|跑)\s*$|(?<![a-z0-9_])(?:via|with|using|prefer|use)\s+$/i;
const EXECUTOR_CUE_AFTER = /^\s*(?:来|去|帮我|处理|做|改|写|修|查|看|执行|开发|编码|排查|重构|分析|跑|写代码)/;
const ACCOUNT_CUE_AFTER = /^\s*(?:账号|账户|号|来|去|帮我|处理|做|改|写|修|查|看|执行|开发|编码|排查|重构|分析|跑)/;
const MODEL_ID_SHAPE = /(?:gpt[- ]?\d|claude[- ]|deepseek[- ]|gemini[- ]|qwen[- ]?\d|o[134][- ]|kimi[- ]|glm[- ]|sonnet|opus|haiku|flash|codex[- ])/i;
const AGY_TOKENS = ["antigravity cli", "antigravity", "agy cli", "agy", "反重力cli", "反重力 cli", "反重力"] as const;
const EXPLICIT_LYRA_PHRASE = /lyra\s*(?:里|中)?(?:的)?\s*(?:普通|默认|原生|内置)?\s*模型|普通\s*lyra\s*模型/i;
const EXEC_MEMORY_KEY_RE = /执行器|模型|cli|工具|编码|开发|默认|习惯|派发|账号|预设|agent|model|executor|account|codex|claude|agy|antigravity/i;
const GENERIC_IGNORED_HINT = /^(?:默认|自动|系统默认|当前默认|随便|任意|auto|default|any|none|null)$/i;

function isExecutorPreferenceMemory(m: Memory): boolean {
  if (m.kind === "preference" || m.kind === "decision") return true;
  if (!m.kind && EXEC_MEMORY_KEY_RE.test(m.key)) return true;
  return false;
}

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

function isNegatedAt(text: string, index: number): boolean {
  const before = text.slice(Math.max(0, index - 24), index);
  return EXECUTOR_NEGATION_BEFORE.test(before);
}

function findAllTokenMatches(text: string, token: string): { index: number; length: number }[] {
  const lower = text.toLowerCase();
  const t = token.toLowerCase();
  if (!t) return [];
  const out: { index: number; length: number }[] = [];
  const ascii = /^[a-z0-9._/-]+$/i.test(t);
  if (ascii) {
    const re = new RegExp(`(?:^|[^a-z0-9._/-])(${escapeRegExp(t)})(?=$|[^a-z0-9._/-])`, "gi");
    let m: RegExpExecArray | null;
    while ((m = re.exec(lower)) !== null) {
      const offset = m[0].toLowerCase().indexOf(t);
      out.push({ index: m.index + offset, length: t.length });
    }
    return out;
  }
  const startsAscii = /^[a-z0-9]/i.test(t);
  let pos = 0;
  while (pos <= lower.length - t.length) {
    const idx = lower.indexOf(t, pos);
    if (idx < 0) break;
    if (!startsAscii || idx === 0 || !/[a-z0-9._/-]/i.test(lower[idx - 1])) {
      out.push({ index: idx, length: t.length });
    }
    pos = idx + t.length;
  }
  return out;
}

function findTokenMatch(text: string, token: string): { index: number; length: number } | null {
  return findAllTokenMatches(text, token)[0] ?? null;
}

function findAllFlexibleTokenMatches(text: string, token: string): { index: number; length: number }[] {
  const trimmed = token.trim();
  if (!trimmed) return [];
  const parts = trimmed.split(/[\s_-]+/).filter(Boolean);
  if (parts.length >= 2 && parts.every(p => /^[a-z0-9./]+$/i.test(p))) {
    const lower = text.toLowerCase();
    const pattern = parts.map(escapeRegExp).join("[\\s_-]+");
    const re = new RegExp(`(?:^|[^a-z0-9._/-])(${pattern})(?=$|[^a-z0-9._/-])`, "gi");
    const out: { index: number; length: number }[] = [];
    let m: RegExpExecArray | null;
    while ((m = re.exec(lower)) !== null) {
      const matched = m[1];
      const offset = m[0].length - matched.length;
      out.push({ index: m.index + offset, length: matched.length });
    }
    return out;
  }
  return findAllTokenMatches(text, trimmed);
}

function expandLyraModelShorthand(text: string): string {
  // Expand common compact shorthand only for Lyra model matching, e.g.:
  //   "dsv4.1f 1214" -> "deepseek v4.1 flash 1214"
  //   "ds-v4.1-flash" -> "deepseek -v4.1-flash" (matched by flexible [\s_-]+ separators)
  return text
    .replace(/(?<![a-z0-9])ds(?=[-\s_.]?v?\d)/gi, "deepseek ")
    .replace(/(?<=deepseek[\s_-]+v?\d+(?:\.\d+)?)f(?![a-z])/gi, " flash")
    .replace(/\s{2,}/g, " ");
}

function findPresetNameMatches(text: string, presetName: string): { index: number; length: number }[] {
  const trimmed = presetName.trim();
  if (trimmed.length < 2) return [];
  const direct = findAllTokenMatches(text, trimmed);
  if (direct.length) return direct;
  const compact = trimmed.replace(/\s+/g, "");
  if (compact !== trimmed && compact.length >= 2) {
    return findAllTokenMatches(text, compact);
  }
  return [];
}

function isBareReply(text: string): boolean {
  const trimmed = text.trim();
  return trimmed.length > 0 && trimmed.length <= 80 && !/[？?]/.test(trimmed) && !EXECUTOR_NEGATION_BEFORE.test(trimmed);
}

function matchCueOk(text: string, match: { index: number; length: number }, allowAccountAfter = false): boolean {
  if (isNegatedAt(text, match.index)) return false;
  const before = text.slice(Math.max(0, match.index - 24), match.index);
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
    const matches = findPresetNameMatches(text, preset.name);
    const ok = matches.some(m => !isNegatedAt(text, m.index) && (!requireCue || bareOk || matchCueOk(text, m, preset.mode === "antigravity")));
    if (ok) {
      hits.push({ preset, len: preset.name.trim().length });
    }
  }
  if (hits.length <= 1) return hits.map(h => h.preset);
  const maxLen = Math.max(...hits.map(h => h.len));
  return hits.filter(h => h.len === maxLen).map(h => h.preset);
}

type ParsedLyraModel = {
  value: string;
  name: string;
  baseNoVariant: string;
  providerSlug: string;
  providerName: string;
  slug: string;
  cleanName: string;
  variantSlug: string;
  variantName: string;
};

function parseLyraModel(opt: { value: string; name?: string }): ParsedLyraModel | null {
  const value = opt.value?.trim();
  if (!value) return null;
  const name = opt.name?.trim() ?? "";
  const variantMatch = value.match(/\/variant\/([^/]+)$/i);
  const variantSlug = variantMatch?.[1]?.trim() ?? "";
  const baseNoVariant = value.replace(/\/variant\/[^/]+$/i, "");
  const slashIdx = baseNoVariant.indexOf("/");
  const providerSlug = slashIdx > 0 ? baseNoVariant.slice(0, slashIdx).trim() : "";
  const slug = (slashIdx >= 0 ? baseNoVariant.slice(slashIdx + 1) : baseNoVariant).split("/").pop()?.trim() ?? "";

  let providerName = "";
  let restName = name;
  const nameSlash = restName.match(/^([^/]{1,40}?)\s+\/\s+(.+)$/);
  if (nameSlash) {
    providerName = nameSlash[1].trim();
    restName = nameSlash[2].trim();
  }
  let cleanName = restName;
  let variantName = "";
  const variantDot = restName.match(/^(.+?)\s*[·•]\s*([^·•]+)$/);
  if (variantDot) {
    cleanName = variantDot[1].trim();
    variantName = variantDot[2].trim();
  }
  return { value, name, baseNoVariant, providerSlug, providerName, slug, cleanName, variantSlug, variantName };
}

function variantPriorityScore(parsed: ParsedLyraModel): number {
  const v = (parsed.variantSlug || parsed.variantName).toLowerCase();
  if (!v) return 6;
  if (v === "high") return 5;
  if (v === "medium") return 4;
  if (v === "max") return 3;
  if (v === "xhigh") return 2;
  if (v === "low") return 1;
  return 0;
}

function textMentionsTokenPositive(text: string, token: string): boolean {
  const t = token.trim();
  if (t.length < 2) return false;
  return findAllFlexibleTokenMatches(text, t).some(m => !isNegatedAt(text, m.index));
}

function pickBestLyraModelMatch(
  candidates: readonly ParsedLyraModel[],
  text: string,
  ctx?: ExecutorInferenceContext,
  cwd = "",
): ParsedLyraModel {
  if (candidates.length === 1) return candidates[0];
  let pool = [...candidates];

  // 1. Narrow by explicit provider mention in text (e.g. "梦嘉", "opendesign", "codebuddy").
  const byProvider = pool.filter(p =>
    (p.providerSlug && textMentionsTokenPositive(text, p.providerSlug))
    || (p.providerName && textMentionsTokenPositive(text, p.providerName)),
  );
  if (byProvider.length > 0 && byProvider.length < pool.length) pool = byProvider;
  if (pool.length === 1) return pool[0];

  // 2. Narrow by explicit variant mention in text (e.g. "high", "low", "max", "epic", "legend").
  const byVariant = pool.filter(p =>
    (p.variantSlug && textMentionsTokenPositive(text, p.variantSlug))
    || (p.variantName && textMentionsTokenPositive(text, p.variantName)),
  );
  if (byVariant.length > 0 && byVariant.length < pool.length) pool = byVariant;
  if (pool.length === 1) return pool[0];

  // 3. Rank by recent non-terminal Lyra session habits (project first, then global):
  //    exact model value first, then provider + variant habit.
  if (ctx?.sessions?.length) {
    const lyraSessions = ordinarySessions(ctx.sessions).filter(
      s => !s.terminalThread && s.agentKind === "lyra" && !!s.model?.trim(),
    );
    const projectLyra = cwd
      ? lyraSessions.filter(s => normPath(s.cwd) === normPath(cwd))
      : [];
    const poolByVal = new Map(pool.map(p => [p.value.toLowerCase(), p]));
    const buckets = [projectLyra, lyraSessions];

    for (const bucket of buckets) {
      if (!bucket.length) continue;
      const exactPick = scoreRecentKeys(bucket, s => {
        const key = s.model?.trim().toLowerCase() ?? "";
        const hit = poolByVal.get(key);
        return hit ? { key, value: hit } : undefined;
      });
      if (exactPick.winner) return exactPick.winner;
    }

    // Provider habit from recent Lyra sessions (e.g. user mostly uses "梦嘉/...").
    const poolProviders = new Set(pool.map(p => p.providerSlug.toLowerCase()).filter(Boolean));
    if (poolProviders.size > 1) {
      for (const bucket of buckets) {
        if (!bucket.length) continue;
        const provPick = scoreRecentKeys(bucket, s => {
          const m = s.model?.trim() ?? "";
          const slash = m.indexOf("/");
          const prov = slash > 0 ? m.slice(0, slash).toLowerCase() : "";
          return prov && poolProviders.has(prov) ? { key: prov, value: prov } : undefined;
        });
        if (provPick.winner) {
          const narrowed = pool.filter(p => p.providerSlug.toLowerCase() === provPick.winner);
          if (narrowed.length > 0) {
            pool = narrowed;
            break;
          }
        }
      }
    }
    if (pool.length === 1) return pool[0];

    // Variant habit from recent Lyra sessions (e.g. "/variant/high").
    const poolVariants = new Set(pool.map(p => p.variantSlug.toLowerCase()).filter(Boolean));
    if (poolVariants.size > 1) {
      for (const bucket of buckets) {
        if (!bucket.length) continue;
        const varPick = scoreRecentKeys(bucket, s => {
          const vm = s.model?.trim().match(/\/variant\/([^/]+)$/i)?.[1]?.toLowerCase() ?? "";
          return vm && poolVariants.has(vm) ? { key: vm, value: vm } : undefined;
        });
        if (varPick.winner) {
          const narrowed = pool.filter(p => p.variantSlug.toLowerCase() === varPick.winner);
          if (narrowed.length > 0) {
            pool = narrowed;
            break;
          }
        }
      }
    }
    if (pool.length === 1) return pool[0];
  }

  // 4. Prefer configured defaultLyraModel if present in pool.
  const def = ctx?.defaultLyraModel?.trim().toLowerCase();
  if (def) {
    const defHit = pool.find(p => p.value.toLowerCase() === def);
    if (defHit) return defHit;
  }

  // 5. Prefer sensible default variant (base / high / medium / max over low / none / exotic).
  pool.sort((a, b) => variantPriorityScore(b) - variantPriorityScore(a));
  return pool[0];
}

function pickDefaultLyraExecutor(
  ctx: ExecutorInferenceContext | undefined,
  cwd: string,
  reason: InferredExecutor["reason"],
): InferredExecutor | undefined {
  if (!ctx) return undefined;
  const availableModelSet = new Set(ctx.availableModels.map(m => m.value).filter(Boolean));
  const lyraSessions = ordinarySessions(ctx.sessions).filter(
    s => !s.terminalThread && s.agentKind === "lyra" && !!s.model?.trim(),
  );
  const normTarget = normPath(cwd);
  if (normTarget) {
    const projectLyra = lyraSessions.filter(s => normPath(s.cwd) === normTarget);
    const fromProject = pickFromHistoryBucket(projectLyra, [], availableModelSet, "project_history");
    if (fromProject) return { ...fromProject, genericLyra: true, reason };
  }
  const fromGlobal = pickFromHistoryBucket(lyraSessions, [], availableModelSet, "global_history");
  if (fromGlobal) return { ...fromGlobal, genericLyra: true, reason };
  if (ctx.defaultLyraModel?.trim()) {
    return { agentKind: "lyra", model: ctx.defaultLyraModel.trim(), reasoningEffort: "", terminalMenuId: undefined, genericLyra: true, reason };
  }
  if (ctx.lightweightModel?.trim()) {
    return { agentKind: "lyra", model: ctx.lightweightModel.trim(), reasoningEffort: "", terminalMenuId: undefined, genericLyra: true, reason };
  }
  const firstModel = ctx.availableModels.find(m => m.value?.trim())?.value.trim();
  if (firstModel) {
    return { agentKind: "lyra", model: firstModel, reasoningEffort: "", terminalMenuId: undefined, genericLyra: true, reason };
  }
  return undefined;
}

function mentionsExplicitLyraGeneric(text: string, requireCue: boolean, allowBare: boolean): boolean {
  const phraseMatch = EXPLICIT_LYRA_PHRASE.exec(text);
  if (phraseMatch && !isNegatedAt(text, phraseMatch.index)) return true;
  const bareOk = allowBare && isBareReply(text);
  for (const m of findAllTokenMatches(text, "lyra")) {
    if (isNegatedAt(text, m.index)) continue;
    if (!requireCue || bareOk || matchCueOk(text, m)) return true;
  }
  return false;
}

function matchExecutorInText(
  text: string,
  cliPresets: readonly TerminalMenuItem[],
  availableModels: readonly { value: string; name?: string }[],
  requireCue: boolean,
  reason: InferredExecutor["reason"],
  allowBare = false,
  ctx?: ExecutorInferenceContext,
  cwd = "",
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
      const ok = findAllTokenMatches(text, alias).some(
        m => !isNegatedAt(text, m.index) && (!requireCue || bareOk || matchCueOk(text, m)),
      );
      if (ok) {
        return {
          agentKind: "lyra",
          model: preset.model || "",
          terminalMenuId: preset.id,
          reason,
        };
      }
    }
  }

  // 2. Check available Lyra models by exact value, full display name, base value (no variant),
  //    clean display name (provider/variant stripped), or trailing slug, with separator normalization
  //    (" " vs "-" vs "_") and compact shorthand expansion (e.g. "dsv4.1f 1214").
  const expanded = expandLyraModelShorthand(text);
  const expandedBareOk = allowBare && isBareReply(expanded);
  type ModelHit = { parsed: ParsedLyraModel; normLen: number; tier: number };
  const hits: ModelHit[] = [];

  for (const opt of availableModels) {
    const parsed = parseLyraModel(opt);
    if (!parsed) continue;
    const probes: { token: string; tier: number; flexible: boolean; specific: boolean }[] = [
      { token: parsed.value, tier: 4, flexible: false, specific: true },
    ];
    if (parsed.name.length >= 3) {
      probes.push({ token: parsed.name, tier: 4, flexible: false, specific: MODEL_ID_SHAPE.test(parsed.name) });
    }
    if (parsed.baseNoVariant && parsed.baseNoVariant !== parsed.value) {
      probes.push({ token: parsed.baseNoVariant, tier: 3, flexible: false, specific: true });
    }
    if (parsed.cleanName.length >= 3) {
      probes.push({ token: parsed.cleanName, tier: 2, flexible: true, specific: MODEL_ID_SHAPE.test(parsed.cleanName) });
    }
    if (parsed.slug.length >= 4) {
      probes.push({ token: parsed.slug, tier: 1, flexible: true, specific: MODEL_ID_SHAPE.test(parsed.slug) });
    }

    let bestForOpt: ModelHit | undefined;
    for (const probe of probes) {
      const searchText = probe.flexible ? expanded : text;
      const localBareOk = probe.flexible ? expandedBareOk : bareOk;
      const matches = probe.flexible
        ? findAllFlexibleTokenMatches(searchText, probe.token)
        : findAllTokenMatches(searchText, probe.token);
      const matched = matches.find(m =>
        !isNegatedAt(searchText, m.index)
        && (!requireCue || localBareOk || matchCueOk(searchText, m) || probe.specific),
      );
      if (!matched) continue;
      const normLen = probe.token.trim().replace(/[\s_-]+/g, " ").length;
      if (!bestForOpt || normLen > bestForOpt.normLen || (normLen === bestForOpt.normLen && probe.tier > bestForOpt.tier)) {
        bestForOpt = { parsed, normLen, tier: probe.tier };
      }
    }
    if (bestForOpt) hits.push(bestForOpt);
  }

  if (hits.length > 0) {
    const maxLen = Math.max(...hits.map(h => h.normLen));
    const longest = hits.filter(h => h.normLen === maxLen);
    const maxTier = Math.max(...longest.map(h => h.tier));
    const finalists = longest.filter(h => h.tier === maxTier).map(h => h.parsed);
    const winner = pickBestLyraModelMatch(finalists, expanded, ctx, cwd);
    return {
      agentKind: "lyra",
      model: winner.value,
      reasoningEffort: "",
      terminalMenuId: undefined,
      reason,
    };
  }

  // 3. Explicit generic Lyra request without naming a specific model (e.g. "用 lyra 的普通模型", "改用 lyra").
  if (availableModels.length > 0 && mentionsExplicitLyraGeneric(text, requireCue, allowBare)) {
    return pickDefaultLyraExecutor(ctx, cwd, reason);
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
  return accounts.filter(acc => accountTokens(acc).some(tok =>
    findAllTokenMatches(text, tok).some(
      m => !isNegatedAt(text, m.index) && (!requireCue || bareOk || matchCueOk(text, m, true)),
    ),
  ));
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
    if (findAllTokenMatches(text, cand.token).some(m => !isNegatedAt(text, m.index))) return cand.value;
  }
  return undefined;
}

export type AgyContinuation = { model: string; only: boolean } | { ambiguity: ExecutorAmbiguity; only: boolean };

// Resolve model aliases only inside an identified Antigravity session. A
// mention in a question, a different account or a new goal isn't a switch.
export function agyContinuation(ctx: ExecutorInferenceContext, task: Task, executorHint?: string): AgyContinuation | undefined {
  if (task.terminal !== "antigravity" || ctx.simpleMode) return;
  const text = ctx.input.trim();
  if (!text || /[？?]|新(?:开|任务|会话)|新建(?:任务|会话)|另(?:开|起)|为什么|为何|能否|能不能|对比|区别|比较|重跑|重做|从头|重启|restart/i.test(text)) return;
  const current = ctx.sessions.find(s => s.id === task.id)?.terminalConfig;
  const account = current?.agyAccountId || task.agyAccountId;
  const presets = ctx.terminalMenuItems.filter(p => p.mode === "antigravity");
  const named = findMatchingPresetsByName(text, presets, { requireCue: true, ignoreGenericAgy: true });
  if (named.some(p => p.id !== task.menuId && (!account || p.agyAccountId !== account)) ||
      findMatchingAccounts(text, ctx.antigravityAccounts ?? [], true).some(a => a.id !== account)) return;
  const levels = ctx.antigravityLevels ?? [];
  const catalog = new Map(ctx.antigravityModels?.map(m => [m.value, m]));
  if (!catalog.size) {
    for (const p of presets) {
      if (p.model && (!p.agyAccountId || p.agyAccountId === account)) catalog.set(p.model, { value: p.model });
    }
  }
  const modelId = current?.model || task.target.model;
  const active = { value: modelId, name: catalog.get(modelId)?.name || task.confirmed };
  const cue = /(?:切换(?:模型)?(?:到|成|为)?|切到|切回|换(?:模型)?(?:成|到|用|回|为)?|改用|改成|使用|用|switch to|use)\s*(?:模型)?\s*$/i;
  const lower = text.toLowerCase();
  const hits: { model: string; only: boolean; length: number; exact: boolean }[] = [];
  for (const [model, option] of catalog) {
    if (!model) continue;
    const tokens = agyAliases(option, levels);
    for (const preset of named) if (preset.model === model) tokens.add(preset.name);
    // A structured hint can disambiguate the intent of an unusual phrasing.
    // It cannot introduce a model that the user did not actually mention.
    const hinted = executorHint && [model, option.name].some(s => s && agyKey(s) === agyKey(executorHint));
    for (const token of tokens) {
      if (!lower.includes(token.toLowerCase())) continue;
      for (const m of findAllTokenMatches(text, token)) {
        const before = text.slice(0, m.index), after = text.slice(m.index + m.length);
        const lead = before.replace(cue, "").trim();
        if (/(?:不要|不用|别|禁止|不要再|不|don't|do not)$/i.test(lead)) continue;
        if (isNegatedAt(text, m.index) || (!hinted && !cue.test(before) && !/^\s*(?:继续|接着|续聊|continue\b)/i.test(after))) continue;
        // Do not treat the prefix of an unknown multi-word model as a match.
        if (!hinted && cue.test(before) && /^\s+(?!continue\b|to\b|and\b)[a-z0-9]/i.test(after)) continue;
        const only = /^(?:(?:请|帮我|那就|现在|这次|把模型|模型|直接|当前会话|原会话|please)\s*)*$/i.test(lead) &&
          /^\s*(?:模型)?(?:吧|就行)?[。！! ]*$/.test(after);
        hits.push({ model, only, length: token.length, exact: token === model });
      }
    }
  }
  if (!hits.length) return;
  const longest = Math.max(...hits.map(h => h.length));
  const best = hits.filter(h => h.length === longest);
  const exact = best.filter(h => h.exact);
  const choices = [...new Map((exact.length ? exact : best).map(h => [h.model, h])).values()];
  const aligned = sameAgyLevel(choices.map(h => catalog.get(h.model)!), active, levels);
  const choice = choices.length === 1 ? choices[0] : choices.find(h => h.model === aligned);
  if (choice) return { model: choice.model, only: choice.only };
  return { only: choices.every(c => c.only), ambiguity: {
    kind: "executor_unmatched", question: "在原会话里切换到哪个模型和强度？",
    options: choices.slice(0, 6).map(c => "切到 " + c.model),
  } };
}

function hasPositiveAntigravityMention(text: string, requireCue: boolean, allowBare = false): boolean {
  const bareOk = allowBare && isBareReply(text);
  for (const token of AGY_TOKENS) {
    for (const m of findAllTokenMatches(text, token)) {
      if (isNegatedAt(text, m.index)) continue;
      if (!requireCue || bareOk || matchCueOk(text, m)) return true;
    }
  }
  return false;
}

function mentionsAntigravityRequest(text: string, allowBare = false): boolean {
  return hasPositiveAntigravityMention(text, true, allowBare);
}

export function excludesAntigravity(text: string): boolean {
  if (!text.trim()) return false;
  let sawNegated = false;
  for (const token of AGY_TOKENS) {
    for (const m of findAllTokenMatches(text, token)) {
      if (isNegatedAt(text, m.index)) sawNegated = true;
      else if (matchCueOk(text, m)) return false;
    }
  }
  return sawNegated;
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
          if (!isExecutorPreferenceMemory(m)) continue;
          const text = `${m.key} ${m.value}`;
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
          if (!isExecutorPreferenceMemory(m)) continue;
          const text = `${m.key} ${m.value}`;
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
      if (!isExecutorPreferenceMemory(m)) continue;
      const text = `${m.key} ${m.value}`;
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

  const matches = presets.filter(p => matchExecutorInText(ctx.input, [p], [], true, "context", allowBare, ctx, cwd));
  if (matches.length > 1) {
    const named = findMatchingPresetsByName(ctx.input, matches, { requireCue: !allowBare, allowBare });
    if (named.length === 1) return { executor: matchExecutorInText(ctx.input, named, [], true, "context", allowBare, ctx, cwd) };
    const ids = new Set(matches.map(p => p.id));
    const history = ordinarySessions(ctx.sessions).filter(t => t.terminalThread && ids.has(t.terminalConfig?.menuItemId ?? ""));
    const project = history.filter(t => cwd && normPath(t.cwd) === normPath(cwd));
    const preferred = pickFromHistoryBucket(project.length ? project : history, matches, new Set(), "project_history");
    if (preferred) return { executor: { ...preferred, reason: "context" as const } };
  }
  return { executor: matchExecutorInText(ctx.input, presets, ctx.availableModels, true, "context", allowBare, ctx, cwd) };
}

function buildUnmatchedExecutorAmbiguity(
  ctx: ExecutorInferenceContext,
  hint: string,
  cwd = "",
): ExecutorAmbiguity {
  const options: string[] = [];
  const seen = new Set<string>();
  const addOption = (label: string) => {
    const clean = label.trim();
    if (!clean || seen.has(clean.toLowerCase()) || options.length >= 6) return;
    seen.add(clean.toLowerCase());
    options.push(clean);
  };

  // 1. Closest Lyra models by token overlap with expanded hint (deduplicated by base model).
  const queryTokens = expandLyraModelShorthand(hint)
    .toLowerCase()
    .split(/[^a-z0-9.\u4e00-\u9fff]+/)
    .filter(t => t.length >= 2 && !/^(?:lyra|cli|model|普通|模型|账号|预设|执行器)$/i.test(t));
  if (queryTokens.length > 0 && ctx.availableModels.length > 0) {
    const byBase = new Map<string, { score: number; parsed: ParsedLyraModel }>();
    for (const opt of ctx.availableModels) {
      const parsed = parseLyraModel(opt);
      if (!parsed) continue;
      const hay = `${parsed.value} ${parsed.name}`.toLowerCase();
      let score = 0;
      for (const tok of queryTokens) {
        if (hay.includes(tok)) score += tok.length >= 4 ? 3 : 2;
      }
      if (score <= 0) continue;
      const baseKey = parsed.baseNoVariant.toLowerCase();
      const prev = byBase.get(baseKey);
      if (!prev || score > prev.score || (score === prev.score && variantPriorityScore(parsed) > variantPriorityScore(prev.parsed))) {
        byBase.set(baseKey, { score, parsed });
      }
    }
    const ranked = [...byBase.values()]
      .sort((a, b) => b.score - a.score || variantPriorityScore(b.parsed) - variantPriorityScore(a.parsed))
      .slice(0, 3);
    for (const item of ranked) {
      addOption(`用 ${item.parsed.name || item.parsed.value}`);
    }
  }

  // 2. Habitual/default Lyra model.
  const defaultLyra = pickDefaultLyraExecutor(ctx, cwd, "default");
  if (defaultLyra?.model) {
    const opt = ctx.availableModels.find(m => m.value === defaultLyra.model);
    addOption(`用 ${opt?.name?.trim() || defaultLyra.model}`);
  }

  // 3. Available CLI presets (skip Antigravity presets if hint explicitly excludes Antigravity).
  const skipAgy = excludesAntigravity(hint);
  const accounts = ctx.antigravityAccounts ?? [];
  const presets = ctx.terminalMenuItems.filter(m => m.name.trim() && m.mode && m.mode !== "command");
  for (const preset of presets) {
    if (skipAgy && preset.mode === "antigravity") continue;
    addOption(preset.mode === "antigravity" ? formatAgyPresetOption(preset, accounts) : `用 ${preset.name.trim()}`);
  }

  return {
    kind: "executor_unmatched",
    question: `未在当前可用的 CLI 预设或 Lyra 模型中找到「${hint}」，为避免误切到其他执行器已暂停派发。这次要改用哪一个（或直接告诉我准确模型名）？`,
    options,
  };
}

export function resolveExecutorHint(
  ctx: ExecutorInferenceContext,
  hint: string,
  cwd = "",
): { executor?: InferredExecutor; ambiguity?: ExecutorAmbiguity } {
  const cleaned = hint.trim();
  if (!cleaned || GENERIC_IGNORED_HINT.test(cleaned) || ctx.simpleMode) return {};
  const resolved = resolveRequestedExecutor({ ...ctx, input: cleaned }, cwd, { allowBare: true });
  if (resolved.executor || resolved.ambiguity) return resolved;
  // Pure exclusion hints (e.g. "不要用反重力") should flow into resolveWorkExecutor with avoidAntigravity.
  if (excludesAntigravity(cleaned)) return {};
  return {
    ambiguity: buildUnmatchedExecutorAmbiguity(ctx, cleaned, cwd),
  };
}

export function requestedExecutor(ctx: ExecutorInferenceContext, cwd = "") {
  return resolveRequestedExecutor(ctx, cwd).executor;
}

// A different reasoning effort on the same model is not a second opinion.
// Keep the existing project/history ordering among eligible alternatives.
export function requestsDifferentModel(input: string) {
  const match = /(?:换(?:用|成)?(?:另)?(?:一?个|一种)|用另(?:一?个|一种)|换用别的|用其他|用不同的)\s*模型|\b(?:another|a different) model\b/i.exec(input);
  return !!match && !isNegatedAt(input, match.index) &&
    !/(?:不要|别|不用|不必|无需|勿|不|do not|don't)\s*$/i.test(input.slice(0, match.index));
}

export function resolveWorkExecutor(
  ctx: ExecutorInferenceContext,
  targetCwd = "",
  previous?: Task,
  executorHint?: string,
): { executor?: InferredExecutor; ambiguity?: ExecutorAmbiguity } {
  if (previous && requestsDifferentModel(ctx.input)) {
    const family = (id: string) => id.trim().toLowerCase().replace(/\/variant\/[^/]+$/, "").split("/").at(-1);
    const prior = [previous.target?.model, previous.confirmed].filter((v): v is string => !!v).map(family);
    const availableModels = ctx.availableModels.filter(m => m.value.trim() && !prior.includes(family(m.value)));
    const eligible = (model?: string) => availableModels.some(m => m.value === model) ? model : undefined;
    if (!ctx.simpleMode && prior.length && availableModels.length) {
      const executor = pickDefaultLyraExecutor({
        ...ctx, availableModels,
        defaultLyraModel: eligible(ctx.defaultLyraModel),
        lightweightModel: eligible(ctx.lightweightModel),
        sessions: ctx.sessions.filter(s => s.model && !prior.includes(family(s.model))),
      }, targetCwd, "context");
      if (executor) return { executor };
    }
    return { ambiguity: {
      kind: "executor_unmatched",
      question: ctx.simpleMode ? "简易模式的模型已固定，请先切换模式再指定其他模型。"
        : "无法自动确定与上次不同的模型。你希望这次用哪个？",
      options: ctx.simpleMode ? [] : availableModels.slice(0, 4).map(m => m.value),
    } };
  }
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
  const avoidAntigravity = !!ctx.avoidAntigravity || excludesAntigravity(ctx.input);
  const allCliPresets = ctx.terminalMenuItems.filter(m => m.name.trim() && m.mode && m.mode !== "command");
  const cliPresets = avoidAntigravity
    ? allCliPresets.filter(m => m.mode !== "antigravity")
    : allCliPresets;
  const agyPresets = avoidAntigravity ? [] : allCliPresets.filter(p => p.mode === "antigravity");
  const availableModelSet = new Set(ctx.availableModels.map(m => m.value).filter(Boolean));

  // 1. Explicit executor/preset/account request in current input always wins.
  const requested = resolveRequestedExecutor(ctx, targetCwd);
  if (requested.executor || requested.ambiguity) return requested;
  // A user-defined operation default outranks the brain's guess and the
  // previous session. Short retries inherit the subject, not its executor.
  const subject = previous && /^(?:继续|再查|再看|重跑|重试|重新跑|再试|再跑)(?:一下|一遍|一次|吧|呢)?[！!。 ]*$/.test(ctx.input)
    ? previous.matter?.title ?? previous.title : ctx.input;
  // Restricting an existing job to fewer items must not select a new executor.
  const rule = previous && narrowsScope(ctx.input) ? undefined : ctx.memory.filter(m => isOperationDefault(m) && (m.expiresAt === undefined || m.expiresAt > now)
    && matchesOperation(m.scope, subject)).sort((a,b) => b.updatedAt - a.updatedAt)[0];
  if (rule && !(avoidAntigravity && mentionsAntigravityRequest(rule.value, true))) {
    const chosen = resolveExecutorHint(ctx, rule.value, targetCwd);
    if (chosen.ambiguity) return chosen;
    if (chosen.executor) return { executor: { ...chosen.executor, reason: "memory" } };
  }
  if (executorHint) {
    const hinted = resolveExecutorHint(ctx, executorHint, targetCwd);
    if (hinted.executor || hinted.ambiguity) return hinted;
  }
  if (previous) {
    const prevIsAgy = previous.terminal === "antigravity" || previous.target?.agentKind === "antigravity";
    if (!avoidAntigravity || !prevIsAgy) {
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
  }

  // 2. User habits recorded in Bot memory (project-scoped first, then global).
  //    Only explicit preferences/decisions (never descriptive facts or negated mentions) can drive executor selection.
  const memories = activeMemory(ctx.memory, now);
  const cwdBase = targetCwd ? pathBasename(targetCwd) : "";
  const inputLower = ctx.input.toLowerCase();
  const scopedMemories = memories.filter(m =>
    m.scope && ((cwdBase && m.scope.toLowerCase().includes(cwdBase)) || inputLower.includes(m.scope.toLowerCase())),
  );
  const globalMemories = memories.filter(m => !m.scope);
  for (const m of [...scopedMemories, ...globalMemories]) {
    if (!isExecutorPreferenceMemory(m)) continue;
    const text = `${m.key} ${m.value}`;
    const mentionsAgyMemory =
      !avoidAntigravity
      && (
        hasPositiveAntigravityMention(text, false)
        || findMatchingPresetsByName(text, agyPresets).length > 0
        || findMatchingAccounts(text, ctx.antigravityAccounts ?? [], false).length > 0
      );
    if (mentionsAgyMemory && agyPresets.length > 0) {
      const agyResolved = resolveAntigravityRequest(ctx, targetCwd, agyPresets, {
        sourceText: text,
        reason: "memory",
        skipMemory: true,
      });
      if (agyResolved.executor || agyResolved.ambiguity) return agyResolved;
    }
    const matched = matchExecutorInText(text, cliPresets, ctx.availableModels, false, "memory", false, ctx, targetCwd);
    if (matched) return { executor: matched };
  }

  // 3. History session habits: project-matched sessions first, then global history.
  const recentSessions = ordinarySessions(ctx.sessions).filter(s =>
    !avoidAntigravity || (s.terminalConfig?.mode !== "antigravity" && s.agentKind !== "antigravity"),
  );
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
      if (!avoidAntigravity || kind !== "antigravity") {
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
  }
  if (ctx.legacyWorker?.model?.trim()) {
    const kind = ctx.legacyWorker.agentKind === "antigravity" ? "antigravity" : "lyra";
    const model = ctx.legacyWorker.model.trim();
    if (!avoidAntigravity || kind !== "antigravity") {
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

export function summarizeLyraModelsForPrompt(
  availableModels: readonly { value: string; name?: string }[],
  options?: {
    sessions?: readonly HistorySessionSummary[];
    favorites?: readonly string[];
    defaultModel?: string;
    lightweightModel?: string;
    limit?: number;
  },
): string[] {
  const limit = Math.max(1, options?.limit ?? 16);
  const parsedList = availableModels
    .map(parseLyraModel)
    .filter((p): p is ParsedLyraModel => !!p);
  if (!parsedList.length) return [];

  // Deduplicate effort variants by baseNoVariant, keeping the highest-priority variant.
  const bestByBase = new Map<string, ParsedLyraModel>();
  for (const p of parsedList) {
    const key = p.baseNoVariant.toLowerCase();
    const prev = bestByBase.get(key);
    if (!prev || variantPriorityScore(p) > variantPriorityScore(prev)) {
      bestByBase.set(key, p);
    }
  }

  const ordered: ParsedLyraModel[] = [];
  const seenBase = new Set<string>();
  const pushByValue = (rawVal?: string | null) => {
    const val = rawVal?.trim();
    if (!val || ordered.length >= limit) return;
    const base = val.replace(/\/variant\/[^/]+$/i, "").toLowerCase();
    if (seenBase.has(base)) return;
    const exact = parsedList.find(p => p.value.toLowerCase() === val.toLowerCase()) ?? bestByBase.get(base);
    if (!exact) return;
    seenBase.add(base);
    ordered.push(exact);
  };

  // 1. User favorites (lyra:<modelId>)
  for (const fav of options?.favorites ?? []) {
    if (fav.startsWith("lyra:")) pushByValue(fav.slice(5));
  }
  // 2. Recently used non-terminal Lyra sessions
  for (const s of ordinarySessions(options?.sessions ?? [])) {
    if (!s.terminalThread && s.agentKind === "lyra" && s.model) pushByValue(s.model);
  }
  // 3. Default & lightweight Lyra models
  pushByValue(options?.defaultModel);
  pushByValue(options?.lightweightModel);
  // 4. Fill remaining slots with remaining unique base models
  for (const p of bestByBase.values()) {
    if (ordered.length >= limit) break;
    const key = p.baseNoVariant.toLowerCase();
    if (seenBase.has(key)) continue;
    seenBase.add(key);
    ordered.push(p);
  }

  const lines: string[] = [];
  for (const p of ordered) {
    const label = publicText(p.providerName && p.cleanName ? `${p.providerName} / ${p.cleanName}` : (p.cleanName || p.name || p.baseNoVariant)).trim();
    const id = publicText(p.baseNoVariant).trim();
    if (!label || !id || sensitive(label) || sensitive(id)) continue;
    lines.push(label.toLowerCase() === id.toLowerCase() ? `- ${id}` : `- ${label} (${id})`);
  }
  return lines;
}

export type ToolItemLike = {
  kind?: string;
  title?: string;
  status?: string;
  rawInput?: unknown;
  rawOutput?: unknown;
  content?: unknown;
};

const NOVA_CONTROL_READ_ACTIONS = new Set([
  "settings_get",
  "skill_list",
  "skill_get",
  "team_skill_list",
  "team_skill_get",
]);

export function novaControlAction(item: Pick<ToolItemLike, "kind" | "title" | "rawInput">): string | undefined {
  const kind = (item.kind ?? "").toLowerCase();
  const isControl = kind === "nova_control" || /(?:^|[\s/·-])nova_control(?:\b|[\s·-]|$)/i.test(item.title ?? "");
  if (!isControl) return undefined;
  if (item.rawInput && typeof item.rawInput === "object" && !Array.isArray(item.rawInput)) {
    const act = (item.rawInput as Record<string, unknown>).action;
    return typeof act === "string" ? act.trim() : "";
  }
  return "";
}

export function isMutatingNovaControlItem(item: Pick<ToolItemLike, "kind" | "title" | "rawInput">): boolean {
  const act = novaControlAction(item);
  if (act === undefined) return false;
  return !NOVA_CONTROL_READ_ACTIONS.has(act);
}

export function novaControlPhaseLabel(tools: readonly ToolItemLike[]): string | undefined {
  const running = [...tools].reverse().find(
    t => novaControlAction(t) !== undefined && !/^(completed|failed|error|cancelled)$/i.test(t.status ?? ""),
  );
  const target = running ?? [...tools].reverse().find(t => novaControlAction(t) !== undefined);
  if (!target) return undefined;
  const act = novaControlAction(target) ?? "";
  if (act === "settings_get") return "正在查看 Nova 设置…";
  if (act === "settings_update") return "正在更新 Nova 设置…";
  if (act === "skill_list" || act === "skill_get" || act === "team_skill_list" || act === "team_skill_get") {
    return "正在查看 Skill…";
  }
  return "正在更新 Skill…";
}

const MUTATING_SHELL_RE = /(?:^|[\s;&|])(?:rm|del|rmdir|rd|erase|mv|move|cp|copy|xcopy|robocopy|mkdir|md|touch|chmod|chown|kill|taskkill|stop-process|remove-item|set-content|add-content|out-file|new-item|rename-item|move-item|copy-item|clear-content|tee|sed\s+-i|perl\s+-i|git\s+(?:commit|push|reset|checkout|switch|rebase|merge|cherry-pick|clean|stash|pull|add|rm|apply|am|tag)|npm\s+(?:install|i|ci|uninstall|publish|run|exec)|pnpm\s+(?:install|i|add|remove|publish|run)|yarn\s+(?:add|remove|install|publish)|cargo\s+(?:publish|install|add|remove)|pip\s+(?:install|uninstall)|winget|choco|scoop|brew|apt|apt-get)\b|(?:\d?>>?|1>|2>)\s*[^\s&]|\|\s*tee\b/i;
const SAFE_OTHER_TOOL_RE = /(?:^|[\s/·-])(?:polaris\b|read|ls|list|find|glob|grep|search|recall|context_budget|search_context|acp_status|web_search|fetch|get_|list_|read_|find_|inspect_|load_skill)/i;

/** Recognize read-only preparation before an intentional delegation. */
export function isReadOnlyToolItem(item: ToolItemLike): boolean {
  const controlAct = novaControlAction(item);
  if (controlAct !== undefined) {
    return NOVA_CONTROL_READ_ACTIONS.has(controlAct);
  }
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
