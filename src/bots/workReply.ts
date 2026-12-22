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

function shortWarning(line: string) {
  if (line.length <= 140) return line;
  const parts = line.split(/(?<=[。！？])\s*|(?<=\.)\s+|[；;]\s*/).map(s => s.trim()).filter(Boolean);
  const qualification = parts.findLast(s => s.length <= 130 && /无法|不能|未|不确定|未知|缺少|尚无|不包含|仅限/.test(s));
  if (qualification) return warning.test(qualification) ? qualification : "限制：" + qualification;
  return parts[0].length <= 140 ? parts[0] : "限制条件较多，请查看工作会话中的完整说明。";
}

type ReplyMode = "query" | "delivery";

const hasAnswer = (s: string) => headline.test(s) && !!s.replace(headline, "");
const directAnswer = /^(?:答复|答案|answer)\s*[:：]\s*\S/i;

function queryAnswer(block: string[]) {
  const first = block[0];
  // Some workers answer in ordinary prose without a heading.
  const plain = !/^[#|]|[:：]/.test(first) && /[。！？.!?]$/.test(first);
  if (!directAnswer.test(first) && !plain) return;
  const stop = block.findIndex((s, i) => i > 0 &&
    (hasAnswer(s) || /^(?:[|#]|(?:明细|详情)[：:])/.test(s)));
  const answer = block.slice(0, stop < 0 ? block.length : stop).join("\n").replace(headline, "");
  if (answer.length <= 360) return answer;
}

export function workReply(body: string, mode: ReplyMode = "delivery") {
  const clean = body.replace(/(?:\x60{3}|~~~)[\s\S]*?(?:\x60{3}|~~~|$)/g, "")
    .replace(/\*\*/g, "")
    .replace(/^(?:#{1,6}[ \t]+)?(结论|结果|答案|答复|摘要|总结|answer|summary|result)[：:]?[ \t]*\r?\n[ \t]*(?:\r?\n[ \t]*)?(?=[^\s|#])/gim, "$1：");
  const query = mode === "query";
  let section = clean.trim();
  const blocks = section.split(/\r?\n\s*\r?\n/);
  if (query) {
    // Keep the user-facing answer together. Later diagnostics may have their
    // own results, totals and limitations unrelated to the user's question.
    const first = blocks.find(b => directAnswer.test(b.trim())) ?? blocks[0];
    const answer = queryAnswer(first.split(/\r?\n/).map(s => s.trim()));
    if (answer) return { result: answer };
    if (hasAnswer(first)) {
      // Older reports may put the only total in an adjacent table.
      const table = first === blocks[0] && blocks[1]?.trimStart().startsWith("|") ? blocks[1] : "";
      section = first + "\n" + table;
    }
  } else {
    // A final handoff can follow one or more failed attempts in the report.
    const last = blocks.findLastIndex(b => /^(?:#{1,6}\s+)?(?:结果|失败|result)\s*[:：]\s*\S/i.test(b.trim()));
    if (last > 0) section = blocks.slice(last).join("\n");
  }
  const lines = section.split(/\r?\n/)
    .map(s => s.trim().replace(/^(?:#{1,6}|[-*])\s+/, "")).filter(Boolean);
  const prose = lines.filter(s => !s.startsWith("|"));
  const lead = (query ? prose.find(hasAnswer) : prose.findLast(hasAnswer))?.replace(headline, "");
  const total = prose.find(s => /^(?:合计|共计|总计|总共|total)/i.test(s) && /\d/.test(s));
  const rows = lines.filter(s => s.startsWith("|") && !/^\|[\s:|-]+$/.test(s))
    .map(s => s.slice(1).replace(/\|$/, "").split("|").map(c => c.trim()));
  const sum = rows.find(row => /^(?:总计|合计|共计|total)$/i.test(row[0]));
  const aggregate = total || sum?.map((c, i) => i && rows[0][i] ? rows[0][i] + " " + c : c).join(" ");
  const table = rows.length > 1 && rows.length <= 3 ? rows.slice(1).map(r => r.join(" ")).join("，") : "";
  const first = prose.find(s => !/[：:]$/.test(s) && !verification.test(s) && !/^(?:明细|详情|报告|执行过程|详细结果)$/.test(s));
  const main = lead || aggregate || first || table || "明细已整理在工作会话中。";
  const points = prose.filter(s => detail.test(s)).map(s => s.replace(/^要点\s*[:：]\s*/, ""));
  if (aggregate && !/\d/.test(main)) points.unshift(aggregate);
  const key = [...new Set(points)].find(s => s && !main.includes(s));
  const risk = prose.findLast(s => warning.test(s) && !main.includes(s));
  const checks = prose.findLast(s => verification.test(s) && s.replace(verification, ""))?.replace(verification, "");
  const failure = prose.findLast(s => /^失败[：:]/.test(s))?.replace(/^失败[：:]\s*/, "");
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

export function workSummary(body: string, mode: ReplyMode = "delivery") {
  const { result, verification, risk } = workReply(body, mode);
  return replyText(result, verification, risk);
}
