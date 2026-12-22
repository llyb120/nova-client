// Keep the worker's wording and numbers. The worker owns the full report;
// chat needs the outcome, its significance, the evidence and any limitation.
const headline = /^(?:结论|答案|答复|结果|摘要|总结|answer|summary|result)\s*[:：]\s*/i;
const detail = /^(?:要点|影响|用法|变化|范围|依据|原因|关键数字|对比|下一步|建议|说明)\s*[:：]\s*/;
const warning = /^(?:风险|限制|阻塞|未核实|未验证|未完成|注意|待确认|缺失|验证失败|例外|不确定性)[：:，\s]/;
const verification = /^(?:验证(?:结果)?|测试结果|verification)\s*[:：]\s*/i;

function concise(text: string, max: number) {
  if (text.length <= max) return text;
  const start = text.slice(0, max - 1);
  const end = start.search(/[。！？!?](?=[^。！？!?]*$)/);
  if (end > 0) return start.slice(0, end + 1);
  const split = start.search(/[，,、；;](?=[^，,、；;]*$)/);
  return (split > 0 ? start.slice(0, split) : start).trimEnd() + "…";
}

function checkText(text: string) {
  if (text.length <= 150) return text;
  // Legacy receipts may enumerate every test command before the verdict.
  // Retain a late failure or qualification, even after a very long list.
  const clauses = text.split(/[；;，,、]/).map(s => s.trim()).filter(Boolean);
  const findings = [...new Set(clauses.filter(s => /通过|未|失败|跳过|报错|超时|无法|passed|failed|skipped/i.test(s)))];
  if (findings.length) {
    const all = findings.join("，");
    if (all.length <= 150) return all;
    const negative = findings.filter(s => /未|失败|跳过|报错|超时|无法|不通过|failed|skipped/i.test(s)).join("，");
    if (negative && negative.length <= 150) return negative;
  }
  return text.slice(0, 64).trimEnd() + "…" + text.slice(-85).trimStart();
}

type ReplyContext = { question: string; query: boolean };

// The question selects evidence. Never copy a proposed date or commit from it.
function asksWhenIntroduced(question: string) {
  return /(?:何时|什么时候|啥时候|什么时间|哪天|哪一天|几号)[^，。？\n]{0,22}(?:引入|首次出现|引进)/.test(question)
    || /(?:引入|首次出现)(?:的)?(?:时间|日期|是哪天|是在?什么时候)|when\b.{0,60}\bintroduced\b/i.test(question);
}

const date = /\d{4}\s*年|\d{1,2}\s*月|\b\d{4}[-/.]\d{1,2}[-/.]\d{1,2}\b|今天|昨天|前天|上周|上个月/;
const change = /\b[a-f0-9]{7,40}\b|\bv?\d+\.\d+\.\d+\b|(?:PR|提交|版本)\s*#?\d+/i;
const origin = /引入|引进|首次出现|第一次出现|开始出现|引发回归|introduced/i;
const boundary = /最早(?:可|能|查|找到|记录|版本|在)|最迟|至少|至迟|已经?存在|已经?出现|就有|(?:起|开始)[，, ]*(?:就|已|未|没有|不再)|as early as/i;
const unknown = /无法|不能|不足以|未能|尚未|不确定|不清楚|不明确|未知|未确定|未找到|没有证据|难以/;
const branchEntry = /合入|并入|进入.{0,12}(?:分支|release)|合并到|merged into/i;

function statements(line: string) {
  return line.split(/(?<=[。！？])\s*|(?<=\.)\s+|[；;]\s*/).flatMap(part =>
    part.length <= 140 ? [part] : part.split(/[，,]\s*(?=(?:因此|所以)?(?:无法|不能|尚未|不确定|未能))/)
  ).map(s => s.trim().replace(/^(?:因此|所以)(?=无法|不能)/, "")).filter(Boolean);
}

function shortWarning(line: string) {
  if (line.length <= 140) return line;
  const parts = statements(line);
  const qualification = parts.findLast(s => s.length <= 130 && /无法|不能|未|不确定|未知|缺少|尚无|不包含|仅限/.test(s));
  if (qualification) return warning.test(qualification) ? qualification : "限制：" + qualification;
  return parts[0].length <= 140 ? parts[0] : "限制条件较多，请查看工作会话中的完整说明。";
}

// Some workers return a technical explanation above a timeline, or put the
// only useful evidence inside a long caveat. Extract whole statements, keeping
// attribution and uncertainty. A fix or deployment is not evidence of onset.
function introductionReply(prose: string[], rows: string[][], lead?: string, risk?: string) {
  const facts = [...prose, ...rows.map(row => row.join(" "))]
    .flatMap(s => statements(s.replace(headline, "").replace(/^(?:限制|要点|依据|说明|时间线|注意)[：:]\s*/, "")))
    .filter(s => s.length <= 180 && !/[?？…]$/.test(s));
  const evidence = (s: string) => date.test(s) || change.test(s);
  const unsure = facts.find(s => unknown.test(s) && (origin.test(s) || /准确时间|具体时间/.test(s)));
  const direct = facts.find(s => date.test(s) && !unknown.test(s) && !boundary.test(s) &&
    (origin.test(s) || (lead?.startsWith(s) && !branchEntry.test(s) && !/修复|修好|上线|发布|fixed/i.test(s))));
  const earliest = facts.find(s => boundary.test(s) && evidence(s) && !/修复|修好/.test(s));
  const commit = facts.find(s => origin.test(s) && change.test(s) && !unknown.test(s) && !date.test(s));
  const branch = facts.find(s => branchEntry.test(s) && evidence(s) && !/修复|修好/.test(s));
  const main = unsure || direct || "现有记录还不能确认这个问题的引入时间。";
  let result = main;
  for (const s of [earliest, commit, branch]) {
    if (s && !result.includes(s) && result.length + s.length < 300) result += "\n" + s;
  }
  // If the limit supplied the answer, retain any separate reason for the
  // uncertainty (e.g. missing earlier history) without repeating the answer.
  const rest = risk && statements(risk.replace(/^(?:限制|注意)[：:]\s*/, ""))
    .filter(s => !result.includes(s) && s.length <= 130).join(" ");
  return { result, risk: rest ? shortWarning(warning.test(rest) ? rest : "限制：" + rest) : undefined };
}

export function workReply(body: string, context?: ReplyContext) {
  const clean = body.replace(/(?:\x60{3}|~~~)[\s\S]*?(?:\x60{3}|~~~|$)/g, "")
    .replace(/\*\*/g, "")
    .replace(/^(?:#{1,6}[ \t]+)?(结论|结果|答案|答复|摘要|总结|answer|summary|result)[：:]?[ \t]*\r?\n[ \t]*(?=[^\s|#])/gim, "$1：");
  const normalize = (s: string) => s.trim().replace(/^(?:#{1,6}|[-*])\s+/, "");
  const lines = clean.split(/\r?\n/).map(normalize).filter(Boolean);
  const prose = lines.filter(s => !s.startsWith("|"));
  // The first paragraph is the user-facing answer for a query. Avoid
  // collecting additional labels from examples and logs after the break.
  const block = clean.trim().split(/\r?\n\s*\r?\n/, 1)[0].split(/\r?\n/).map(normalize);
  const hasAnswer = (s: string) => headline.test(s) && !!s.replace(headline, "");
  const summary = context?.query && block.some(hasAnswer) ? block : prose;
  const lead = (context?.query ? summary.find(hasAnswer) : summary.findLast(hasAnswer))?.replace(headline, "");
  const total = prose.find(s => /^(?:合计|共计|总计|总共|total)/i.test(s) && /\d/.test(s));
  const rows = lines.filter(s => s.startsWith("|") && !/^\|[\s:|-]+$/.test(s))
    .map(s => s.slice(1).replace(/\|$/, "").split("|").map(c => c.trim()));
  const sum = rows.find(row => /^(?:总计|合计|共计|total)$/i.test(row[0]));
  const aggregate = total || sum?.map((c, i) => i && rows[0][i] ? rows[0][i] + " " + c : c).join(" ");
  const table = rows.length > 1 && rows.length <= 3 ? rows.slice(1).map(r => r.join(" ")).join("，") : "";
  const first = prose.find(s => !/[：:]$/.test(s) && !verification.test(s) && !/^(?:明细|详情|报告|执行过程|详细结果)$/.test(s));
  const main = lead || aggregate || first || table || "明细已整理在工作会话中。";
  const points = summary.filter(s => detail.test(s)).map(s => s.replace(/^要点\s*[:：]\s*/, ""));
  const wantsTotal = /多少|总[计共]|合计|统计|how many|how much/i.test(context?.question ?? "");
  if (aggregate && !/\d/.test(main) && (summary === prose || wantsTotal)) points.unshift(aggregate);
  const key = [...new Set(points)].find(s => s && !main.includes(s));
  const relevantRisk = (s: string) => warning.test(s) && !main.includes(s);
  const risk = summary.findLast(relevantRisk) ?? prose.findLast(relevantRisk);
  const checks = summary.findLast(s => verification.test(s) && s.replace(verification, ""))?.replace(verification, "");
  const failure = summary.findLast(s => /^失败[：:]/.test(s))?.replace(/^失败[：:]\s*/, "");
  if (context && !failure && asksWhenIntroduced(context.question)) {
    return { ...introductionReply(prose, rows, lead, risk), verification: checks && checkText(checks), failure };
  }
  return {
    result: [concise(main, 220), key && concise(key, 130)].filter(Boolean).join("\n"),
    verification: checks && checkText(checks),
    risk: risk && shortWarning(risk),
    failure: failure && concise(failure, 220),
  };
}

export function replyText(result: string, check?: string, risk?: string) {
  return [result, check && check !== "未报告" && !result.includes(check) ? "验证：" + check : "", risk]
    .filter(Boolean).join("\n");
}

export function workSummary(body: string, context?: ReplyContext) {
  const { result, verification, risk } = workReply(body, context);
  return replyText(result, verification, risk);
}
