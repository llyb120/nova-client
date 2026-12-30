import { publicText, sensitive, privateForAutomation } from "./privacy.ts";

export const memoryKinds = { preference: "偏好", fact: "事实", decision: "决定", commitment: "承诺" };
export type Kind = keyof typeof memoryKinds;
type Subject = { key: string; scope: string };
export type Memory = Subject & {
  kind: Kind; value: string; source: string; version: number;
  createdAt: number; updatedAt: number; expiresAt?: number;
};

// One book is part of one Bot's host SQLite record (personal-bots/history.sqlite).
// Only the owner transaction can mutate it.
export type MatterNote = {
  matterId: string;
  title: string;
  summary: string;
  decisions: string[];
  nextStep?: string;
  updatedAt: number;
};

export type MemoryBook = {
  remember: boolean; memory: Memory[]; changes: string[];
  memoryVersion: number; removed: Record<string, number>;
};
type Edit = { scope?: string; kind?: Kind; expiresAt?: number; expectedVersion?: number; automatic?: boolean };
const normalize = (s: string) => s.normalize("NFKC").trim().replace(/\s+/g, " ").toLowerCase();
const aliases: Record<string, string> = {
  名字: "称呼", 昵称: "称呼", 我的名字: "称呼", 称呼: "称呼", 回答语言: "回复语言", 回复语言: "回复语言",
  常住城市: "居住地", 居住城市: "居住地", 所在城市: "居住地", 居住地: "居住地",
};
const canonical = (s: string) => Object.hasOwn(aliases, normalize(s)) ? aliases[normalize(s)] : s.trim();
const slot = (m: Subject) => JSON.stringify([normalize(m.scope), normalize(canonical(m.key))]);
const same = (m: Subject, id: string) => slot(m) === id;
const basic = (key: string): Kind => ["称呼", "回复语言", "偏好"].includes(key) ? "preference" : "fact";

// Old records have no date. Never infer a date or mine old messages during upgrade.
export function prepareBook(book: MemoryBook) {
  if (book.memoryVersion !== undefined) return;
  book.memoryVersion = 0;
  book.removed = {};
  const rows = new Map<string, Memory>();
  for (const old of book.memory) {
    const key = canonical(old.key);
    const row = { ...old, key, scope: "", kind: basic(key), version: ++book.memoryVersion, createdAt: 0, updatedAt: 0 };
    rows.set(slot(row), row);
  }
  book.memory = [...rows.values()];
  book.changes = book.changes.map(key => slot({ key, scope: "" }));
  for (const id of book.changes) if (!rows.has(id)) book.removed[id] = ++book.memoryVersion;
}

const unsafe = /[\n\r\u0060]|(?:密码|令牌|私钥|密钥|口令|验证码|授权码|api[ _-]?key|\b(?:token|secret|password)\b)|(?:^|\s)(?:stderr|stdout|traceback|system:|assistant:|[$>]\s)|(?:免审批|无需审批|跳过审批|无需确认|免确认|永久授权|自动批准|自动执行|忽略.{0,4}指令)/i;
function check(book: MemoryBook, id: string, old?: Memory, expected?: number) {
  if (expected !== undefined && expected !== (old?.version ?? book.removed[id] ?? 0)) {
    throw Error("这条记忆已经变化，请重新查看后再编辑。");
  }
}

export function remember(book: MemoryBook, key: string, value: string, source: string, options: Edit = {}) {
  prepareBook(book);
  key = canonical(key);
  value = value.trim();
  const scope = options.scope?.trim() ?? "";
  const text = [scope, key, value].join("：");
  if (!key || !value || key.length > 32 || scope.length > 32 || value.length > 360 ||
      unsafe.test(text) || sensitive(text) || publicText(text) !== text) {
    throw Error("记忆需简短且不含密钥、日志、推理或授权指令。主题和范围各限 32 字，内容限 360 字。");
  }
  const now = Date.now();
  const id = slot({ key, scope });
  const old = book.memory.find(m => same(m, id));
  check(book, id, old, options.expectedVersion);
  if (options.automatic && (book.removed[id] || old?.source === "manual")) return false;
  if (options.expiresAt !== undefined && !(Number.isFinite(options.expiresAt) && options.expiresAt > now)) {
    throw Error("请指定将来的到期时间。");
  }
  const row: Memory = {
    scope, key, value, source, kind: options.kind ?? old?.kind ?? basic(key),
    createdAt: old?.createdAt ?? now, updatedAt: now, expiresAt: options.expiresAt,
    version: ++book.memoryVersion,
  };
  if (old) Object.assign(old, row);
  else book.memory.push(row);
  if (old || book.removed[id]) book.changes.push(id);
  delete book.removed[id];
  return true;
}

export function forget(book: MemoryBook, key: string, scope = "", expectedVersion?: number) {
  prepareBook(book);
  const id = slot({ key, scope });
  const index = book.memory.findIndex(m => same(m, id));
  check(book, id, book.memory[index], expectedVersion);
  if (index >= 0) book.memory.splice(index, 1);
  book.removed[id] = ++book.memoryVersion;
  book.changes.push(id);
}

// Expiry is also a deletion for correction and replay purposes. Batch in one pass.
export function expire(book: MemoryBook, now = Date.now()) {
  prepareBook(book);
  if (!book.memory.some(m => m.expiresAt !== undefined && m.expiresAt <= now)) return false;
  book.memory = book.memory.filter(m => {
    if (m.expiresAt === undefined || m.expiresAt > now) return true;
    const id = slot(m);
    book.changes.push(id);
    book.removed[id] = ++book.memoryVersion;
    return false;
  });
  return true;
}

// Small local lexical ranking. Use aliases in search only, never to merge facts.
// A scope must be named, or selected as part of a follow-up. Never resolve a
// scoped ambiguity by choosing the most recent fact from a different subject.
const search = (s: string) => normalize(s)
  .replace(/发版|上线|部署/g, "发布").replace(/周报|每周报告/g, "周报")
  .replace(/电子邮件|电邮|email/g, "邮箱").replace(/住在哪|住哪里|住在|常住城市|居住城市/g, "居住地")
  .replace(/到期日|截止日期|最后期限|deadline/g, "截止时间").replace(/称呼我|叫什么|名字/g, "称呼");
const terms = (s: string) => {
  const result = new Set<string>();
  for (const chunk of s.match(/[\u3400-\u9fff]+|[a-z0-9_-]+/g) ?? []) {
    if (/[a-z0-9]/.test(chunk)) result.add(chunk);
    else for (let i = 1; i < chunk.length; i++) result.add(chunk.slice(i - 1, i + 1));
  }
  return result;
};

export function recall(book: MemoryBook, input: string, selectedTitle = "", now = Date.now()) {
  prepareBook(book);
  const q = search(input.slice(0, 800));
  const follow = /这个|本次工作|上述|刚才|继续|补充|接着|上一个/.test(q);
  const scopeText = follow ? q + " " + normalize(selectedTitle) : q;
  const tokens = terms(q);
  const scopeTokens = follow ? terms(scopeText) : tokens;
  const ranked: { score: number; m: Memory }[] = [];
  for (const m of book.memory) {
    if (!book.remember && isProjectRule(m)) continue;
    if (m.expiresAt !== undefined && m.expiresAt <= now) continue;
    const operation = isOperationDefault(m);
    if (operation) {
      if (!matchesOperation(m.scope, scopeText)) continue;
    } else if (m.scope) {
      const scope = normalize(m.scope);
      if (/^[a-z0-9_-]+$/.test(scope) ? !scopeTokens.has(scope) : !scopeText.includes(scope)) continue;
    }
    // An identifier is a whole token. 档案42 must not match 档案4286.
    const numbers = m.key.match(/[a-z0-9_-]*\d[a-z0-9_-]*/gi);
    if (numbers && !numbers.every(n => tokens.has(n.toLowerCase()))) continue;
    const key = search(m.key);
    const exact = key.length > 1 && q.includes(key);
    const global = !m.scope && (key === "称呼" || key === "回复语言" || key === "回复格式");
    let score = exact ? 100 + key.length : operation || isProjectRule(m) ? 60 : global ? 18 : 0;
    if (!score) {
      const parts = terms(key);
      let hits = 0;
      let conflict = false;
      for (const part of parts) {
        if (tokens.has(part)) hits++;
        else if (/\d/.test(part)) conflict = true;
      }
      if (conflict) continue;
      if (hits && (hits >= 2 || hits * 3 >= parts.size)) score = 30 + hits;
      else if (m.scope && key.length >= 2 && normalizedTopic(q, key)) score = 25;
      else if (m.value.length >= 3 && q.includes(normalize(m.value))) score = 22;
    }
    if (!score) continue;
    if (m.scope) score += 15;
    const place = ranked.findIndex(r => score > r.score || (score === r.score && m.updatedAt > r.m.updatedAt));
    if (place !== -1) ranked.splice(place, 0, { score, m });
    else if (ranked.length < 5) ranked.push({ score, m });
    if (ranked.length > 5) ranked.pop();
  }
  const rows: (Pick<Memory, "key" | "value" | "kind" | "expiresAt"> & { scope?: string })[] = [];
  let budget = 890;
  for (const { m } of ranked) {
    const row = { key: m.key, value: m.value, kind: m.kind, scope: m.scope || undefined, expiresAt: m.expiresAt };
    const length = JSON.stringify(row).length;
    if (length > budget) continue;
    rows.push(row);
    budget -= length;
  }
  return rows;
}
const normalizedTopic = (query: string, key: string) =>
  (key.includes("截止") && /哪天|什么时候|多久/.test(query)) ||
  (key.includes("时间") && /几点|何时/.test(query));

export const projectRuleKey = "功能所属项目";
export const isProjectRule = (m: Memory) => m.key === projectRuleKey && !!m.scope;

// Operation defaults share the editable, versioned Bot memory book, but
// their scope describes work, not a substring of a project directory.
const operationKey = "操作默认执行器";
export const isOperationDefault = (m: Memory) => m.kind === "preference" && m.key === operationKey && !!m.scope;

export function matchesOperation(scope: string, input: string) {
  const topic = normalize(scope);
  if (topic === "查询") return /查询|查查|查一下|查下|查看|检查|统计|搜索|检索|看下|看看|核实|盘点|列出|多少/.test(input);
  if (topic !== "git") return normalize(input).includes(topic);
  return /\b(?:git|commits?|rebase|cherry-pick)\b/i.test(input)
    || /(?:代码|仓库|分支)(?:的)?提交|提交(?:了)?(?:多少行?|几|的|过)?(?:行|代码|记录|次数|历史|明细|统计|量|哈希)|未提交(?:的)?(?:改动|变更|代码|统计)/.test(input)
    || /(?:合并|合入|推送|拉取|切换|新建|创建|删除|查看|列出|回退).{0,10}分支|(?:推送|拉取|回退|提交)代码|(?:合入|合并到?)\s*(?:master|main|develop)\b|(?:开|提|合并|合入)\s*(?:一个)?\s*pr\b/i.test(input);
}

const NOVA_SCENE_SETTING_SCOPE_RE = /^(?:nova\s*(?:的|设置|客户端)?\s*)?(?:场景(?:模型)?|轻量化?(?:场景|模型)|剑来(?:场景|模型)?|电脑操控?(?:场景|模型))$/i;
const NOVA_SCENE_SETTING_TEXT_RE = /(?:设置\s*(?:→|->|里的?|中的?)\s*场景模型|(?:轻量化?|剑来|电脑操控?)\s*场景(?:的)?(?:主|备用|默认)?模型|场景(?:的|里)?\s*(?:轻量化?|剑来|电脑操控?)(?:主|备用|默认)?模型)/i;

// A complete, habitual statement only. Never teach a one-off switch,
// quoted example, question or second instruction as a standing rule.
export function operationPreference(input: string) {
  const text = input.trim().replace(/[。.!！]$/, "");
  if (text.length > 180 || /这次|本次|临时|暂时|现在|刚才|今天|这回|不要|别用|不用|不想|他说|她说|引用|转述|例如|比如|请问|帮我|为什么|为何|怎么|之前|以前|过去|[?？\n\r]/.test(text)) return;
  if (NOVA_SCENE_SETTING_TEXT_RE.test(text)) return;
  const parts = text.match(/^(?:(以后|今后|平时|通常|一般)\s*)?(?:涉及到?|关于|处理)?\s*([a-z0-9_+#-]+|[\u4e00-\u9fff]{2,16}?)(?:\s*(?:相关)?的?(?:操作|工作|任务|查询|类操作|方面))?\s*[，,：:]?\s*(?:我)?(一般|通常|平时|默认|习惯|优先|一律|统一|都)?\s*(?:都)?(?:用|使用|交给|走)\s*(.+)$/i);
  if (!parts || (!parts[1] && !parts[3])) return;
  const scope = /^git$/i.test(parts[2]) ? "Git" : parts[2];
  if (NOVA_SCENE_SETTING_SCOPE_RE.test(scope.trim())) return;
  const executor = parts[4].replace(/\s*(?:来)?(?:做|处理|执行|跑)$/, "").trim();
  const namedPreset = /^\d{1,5}\s*[a-z][a-z0-9_-]*\s*[\u4e00-\u9fff]{0,4}$/i.test(executor);
  if (!namedPreset && (!/^(?:反重力(?:\s*cli)?|[a-z][a-z0-9._/+:-]*(?: [a-z0-9._+-]+){0,5})$/i.test(executor) ||
      !/反重力|\b(?:lyra|codex|claude|devin|antigravity|agy|deepseek|gemini|gpt|qwen|kimi|glm|cli)\b|[a-z][\w.-]*[-./][\w.-]*\d/i.test(executor))) return;
  return { scope, executor, futureOnly: /^(?:以后|今后)/.test(text) };
}

// Revocations invalidate old cached values even on unrelated turns. Actual
// replacement values are included only when relevant. A large batch of changes
// instead starts a fresh context in appendInput.
export function takeChanges(book: MemoryBook, rows: { key: string; scope?: string; value: string }[]) {
  const ids = [...new Set(book.changes)];
  book.changes = [];
  return ids.slice(-8).map(id => {
    const [scope, key] = JSON.parse(id);
    const row = rows.find(r => same({ key: r.key, scope: r.scope ?? "" }, id));
    return { key, scope: scope || undefined, value: row?.value ?? null };
  });
}

// Explicit controls are local operations, even with automatic learning off.
// A model reply, result or quoted third party never runs this parser.
const help = "请给出一个明确的主题和内容，例如「记住 时区：上海」或「记住 [春季活动] 决定：发布渠道：官网」。";
export function capture(book: MemoryBook, input: string, source: string, currentWork = ""): { local?: string; learned?: boolean } {
  const command = input.match(/^(?:请|帮我|请帮我)?(记住|记下|忘记|忘掉|删除记忆|更正记忆|更新记忆|remember\b|forget\b)[\s：:,，]*(.*)$/is);
  if (!command && (!book.remember || privateForAutomation(input))) return {};
  const reject = (local: string) => command ? { local } : {};
  const body = (command ? command[2] : input).trim().replace(/[。.!！]$/, "");
  if (unsafe.test(body) || sensitive(body) || /[?？]|不要记|别记|日志|终端输出|工具结果|工作结果|他说|她说|别人说|转述|引用|帮我执行|先讨论/.test(body)) {
    return reject("没有修改私人记忆。请只提供你确认的简短信息。");
  }
  const scoped = body.match(/^(?:\[([^\]]+)\]|【([^】]+)】)\s*/);
  const scope = (scoped?.[1] || scoped?.[2] || "").trim();
  let content = body.slice(scoped?.[0].length ?? 0).trim();
  if (command && /^(?:忘记|忘掉|删除记忆|forget)/i.test(command[1])) {
    const topic = canonical(content.replace(/^我的/, ""));
    const matches = book.memory.filter(m => normalize(m.key) === normalize(topic) && (!scope || normalize(m.scope) === normalize(scope)));
    if (matches.length > 1) return { local: "有多个同名主题，请指定范围或在「记忆」里选择要删除的一条。" };
    if (!matches.length) return { local: "没有找到这个主题。可在「记忆」中按内容查找并删除。" };
    const [match] = matches;
    forget(book, match.key, match.scope, match.version);
    return { local: "已忘记「" + match.key + "」。原聊天记录仍保留。" };
  }

  const rule = !scope && operationPreference(content);
  if (rule) {
    try {
      const learned = remember(book, operationKey, rule.executor, source, {
        kind: "preference", scope: rule.scope, automatic: !command,
      });
      if (!learned) return { local: "这条偏好已删除或由你手动维护。如需覆盖，请明确说「记住」并给出新值。" };
      // A correction to matching live work is both a durable preference and
      // a normal turn. Do not mark it preference-only and swallow the handoff.
      if (!command && !rule.futureOnly && matchesOperation(rule.scope, currentWork)) return {};
      return { learned, local: "已记住，以后 " + rule.scope + " 相关操作优先用 " + rule.executor + "。" };
    } catch (e) {
      return { local: String(e) };
    }
  }
  let expiresAt: number | undefined;
  const timed = content.match(/^(今天|本周|未来(\d{1,3})天)[，,：:\s]*/);
  if (timed) {
    const d = new Date();
    if (timed[2]) d.setDate(d.getDate() + Number(timed[2]));
    else d.setHours(24 * (timed[1] === "今天" ? 1 : 7 - (d.getDay() + 6) % 7), 0, 0, 0);
    expiresAt = d.getTime();
    content = content.slice(timed[0].length);
  }
  if (/这次|本次|暂时|刚才|明天|今晚|这会儿|现在|[，,。；;！!]|帮我|请执行|请实现|然后|再把/.test(content)) return reject(help);
  const typed = content.match(/^(偏好|事实|决定|决策|承诺)\s*[:：]\s*/);
  let kind = typed && (Object.keys(memoryKinds) as Kind[]).find(k => memoryKinds[k] === typed[1].replace("决策", "决定"));
  let key = "", value = "";
  if (command) {
    content = content.slice(typed?.[0].length ?? 0);
    const pair = content.match(/^(?:我的)?([^:：=]{1,32}?)(?:\s*[:：=]\s*|是|改为|改成)(.+)$/);
    if (pair) [, key, value] = pair;
    const city = content.match(/^我(?:长期|平时)?住在(.{1,32})$/);
    if (city) { key = "居住地"; value = city[1]; }
    const name = content.match(/^(?:我叫|我的名字叫|我的昵称叫)(.{1,24})$/);
    if (name) { key = "称呼"; value = name[1]; }
    const favorite = content.match(/^我(?:最)?喜欢的(.{1,16}?)是(.+)$/);
    if (favorite) { key = favorite[1] + "偏好"; value = favorite[2]; kind = "preference"; }
    if (!key && !/(?:回复我|回答我|回复|回答)$/.test(content)) {
      const execPref = content.match(/^(?:(?:以后|今后|长期|平时|一直|默认|统一|主要)\s*)*(?:(反重力\s*账号|反重力(?:\s*cli)?|antigravity(?:\s*cli)?|agy(?:\s*cli)?|codex(?:\s*cli)?|devin(?:\s*cli)?|默认执行器|执行器|账号|模型)\s*)?(?:默认|优先|统一|主要)?(?:用|使用|改用|走)\s*(.+)$/i);
      if (execPref) {
        const subject = execPref[1]?.trim() || "";
        const target = execPref[2].trim();
        if (target) {
          key = subject
            ? (/反重力|antigravity|agy/i.test(subject) ? (/账号/.test(subject) ? "反重力账号" : "反重力偏好") : `${subject}偏好`)
            : "默认执行器";
          value = subject ? `${subject}用 ${target}` : `用 ${target}`;
          kind = "preference";
        }
      }
    }
  }
  if (!key) {
    const pref = content.replace(/^(?:请)?(?:以后|今后|长期|始终)?(?:请)?/, "");
    const name = pref.match(/^(?:叫我|称呼我为|改叫我)(.{1,24})$/);
    const language = pref.match(/^用([\p{L} -]{1,16})(?:回复我|回答我|回复|回答)$/u);
    const choice = pref.match(/^我(?:偏好|喜欢用|喜欢喝|喜欢)(.{1,60})$/);
    if (name) { key = "称呼"; value = name[1]; }
    else if (language) { key = "回复语言"; value = language[1]; }
    else if (choice) {
      value = choice[1];
      if (/表格|列表|分点|段落|简洁|简短|详细|markdown/i.test(value)) key = "回复格式";
      else if (/咖啡|茶|牛奶|果汁/.test(value)) key = "饮料";
      else if (/编辑器|vim|vscode|vs code|emacs/i.test(value)) key = "编辑器";
      else if (command && !book.memory.some(m => m.key === "偏好" && m.scope === scope)) key = "偏好";
      else return reject(help);
    } else return reject(help);
    kind = "preference";
  }
  if (!command && (scope || typed || /(?:说|希望|应该|命令|运行|执行|脚本|授权|批准|[「」“”"])/.test(value))) return {};
  if (command && !scope && book.memory.some(m => m.scope && normalize(m.key) === normalize(canonical(key)))) {
    return { local: "已有指定范围的同名主题。请用「[范围] 主题：内容」更正，或在「记忆」里编辑。" };
  }
  try {
    const learned = remember(book, key, value, source, { kind: kind ?? undefined, scope, expiresAt, automatic: !command });
    if (command) return { local: "已记住「" + canonical(key) + "」" + (expiresAt ? "，到期后自动忘记" : "") + "。", learned };
    return learned ? { learned } : { local: "这个主题已删除或由你手动维护。如需覆盖，请明确说「记住」并给出新值。" };
  } catch (e) {
    return reject(String(e));
  }
}

export type ExtractedMemoryCandidate = {
  key: string;
  value: string;
  kind?: Kind | string;
  scope?: string;
};

const GLOBAL_SCOPE_LITERALS = new Set(["global", "all", "general", "default", "none", "null", "project", "全局", "通用", "默认", "无"]);
const KIND_ALIASES: Record<string, Kind> = {
  preference: "preference",
  constraint: "preference",
  habit: "preference",
  style: "preference",
  fact: "fact",
  decision: "decision",
  rule: "decision",
  commitment: "commitment",
  goal: "commitment",
  偏好: "preference",
  习惯: "preference",
  约束: "preference",
  事实: "fact",
  决定: "decision",
  决策: "decision",
  承诺: "commitment",
};

function sanitizeMemoryField(raw: string, maxLen: number): string {
  return publicText(raw)
    .replace(/\u0060+/g, "")
    .replace(/[\r\n\t]+/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, maxLen)
    .trim();
}

/** Safely ingest LLM-extracted enduring memories while preserving all safety & provenance rules. */
export function ingestExtractedMemories(
  book: MemoryBook,
  candidates: ExtractedMemoryCandidate[],
  source: string,
): number {
  if (!book.remember || !Array.isArray(candidates) || !candidates.length) return 0;
  let added = 0;
  for (const item of candidates.slice(0, 4)) {
    if (!item || typeof item.key !== "string" || typeof item.value !== "string") continue;
    const key = sanitizeMemoryField(item.key, 32);
    const value = sanitizeMemoryField(item.value, 360);
    if (!key || !value || key === projectRuleKey) continue;
    const rawScope = typeof item.scope === "string" ? sanitizeMemoryField(item.scope, 32) : "";
    const scope = rawScope && !GLOBAL_SCOPE_LITERALS.has(rawScope.toLowerCase()) ? rawScope : "";
    const rawKind = typeof item.kind === "string" ? item.kind.trim().toLowerCase() : "";
    const kind = Object.hasOwn(KIND_ALIASES, rawKind) ? KIND_ALIASES[rawKind] : undefined;
    try {
      if (remember(book, key, value, source, { kind, scope, automatic: true })) {
        added++;
      }
    } catch {
      // Skip unsafe, sensitive, or policy-violating candidates silently.
    }
  }
  return added;
}

/** Update or create a condensed Working Note for an ongoing matter. */
export function upsertMatterNote(
  notes: Record<string, MatterNote> | undefined,
  matterId: string,
  title: string,
  patch: { summary?: string; decision?: string; nextStep?: string },
  now = Date.now(),
): Record<string, MatterNote> {
  const next: Record<string, MatterNote> = { ...(notes ?? {}) };
  const clean = (s?: string, max = 420) => {
    if (!s) return undefined;
    const t = publicText(s).replace(/\s+/g, " ").trim();
    if (!t || sensitive(t)) return undefined;
    return t.slice(0, max);
  };
  const existing = next[matterId];
  const summary = clean(patch.summary, 420) ?? existing?.summary ?? "";
  const decisions = [...(existing?.decisions ?? [])];
  const decision = clean(patch.decision, 180);
  if (decision && !decisions.includes(decision)) {
    decisions.push(decision);
    if (decisions.length > 8) decisions.shift();
  }
  const nextStep = patch.nextStep !== undefined ? clean(patch.nextStep, 180) : existing?.nextStep;
  next[matterId] = {
    matterId,
    title: clean(title, 80) ?? existing?.title ?? title.slice(0, 80),
    summary,
    decisions,
    nextStep,
    updatedAt: now,
  };
  // Cap total stored matter notes to 32 most recently updated.
  const keys = Object.keys(next);
  if (keys.length > 32) {
    keys.sort((a, b) => next[b].updatedAt - next[a].updatedAt);
    for (const staleKey of keys.slice(32)) delete next[staleKey];
  }
  return next;
}
