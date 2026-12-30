import type { ToolItem } from "./types";

type SearchEmpty = "files" | "content";

export function ripgrepEmptyLabel(kind: SearchEmpty): string {
  return kind === "files" ? "未找到匹配文件" : "未找到匹配内容";
}

const simpleFlags = new Set([
  "--files", "--files-with-matches", "--files-without-match", "--line-number",
  "--column", "--with-filename", "--no-filename", "--fixed-strings",
  "--ignore-case", "--smart-case", "--case-sensitive", "--word-regexp",
  "--line-regexp", "--invert-match", "--count", "--count-matches",
  "--hidden", "--no-ignore", "--no-ignore-vcs", "--no-ignore-parent",
  "--no-ignore-global", "--no-ignore-dot", "--no-config",
  "--follow", "--no-heading", "--heading", "--no-line-number",
  "--glob-case-insensitive",
]);
const valueFlags = new Set([
  "-g", "--glob", "--iglob", "-t", "--type", "-T", "--type-not",
  "-e", "--regexp", "-m", "--max-count", "-j", "--threads",
  "-A", "--after-context", "-B", "--before-context", "-C", "--context",
  "--max-depth", "--max-filesize", "--color", "--sort", "--sortr", "--encoding",
]);

// A deliberately conservative common subset of Bash and PowerShell syntax.
// The original full command, not its shortened label, is authoritative here.
// No pipes, redirection, control flow, interpolation, unquoted glob expansion,
// attached quotes, unknown flags or quiet/exit-code predicates. This is only
// presentation: it never changes the command, receipt, isError or exit code.
function standaloneRipgrep(command: string): SearchEmpty | undefined {
  if (command.length > 4096 || /[\u0000-\u0008\u000a-\u001f\u007f\u2018\u2019\u201c\u201d\u2028\u2029]/u.test(command)) return;
  const words: string[] = [];
  let rest = command.trim();
  while (rest) {
    const quote = rest[0];
    let word: string;
    if (quote === "'" || quote === '"') {
      const end = rest.indexOf(quote, 1);
      if (end < 0 || (end + 1 < rest.length && !/^[ \t]/.test(rest.slice(end + 1)))) return;
      word = rest.slice(1, end);
      // Unlike single quotes, both shells interpolate double-quoted values.
      // An escaped closing quote has ambiguous shell boundaries; leave it red.
      if (quote === '"' && (/[$`]/.test(word) || word.endsWith("\\"))) return;
      rest = rest.slice(end + 1).trimStart();
    } else {
      const token = /^[\p{L}\p{N}_./:\\=+-]+(?=$|[ \t])/u.exec(rest);
      if (!token || token[0].endsWith("\\")) return;
      word = token[0];
      rest = rest.slice(word.length).trimStart();
    }
    words.push(word);
  }
  if (words[0] !== "rg" && words[0] !== "rg.exe") return;
  // An executable name quoted by itself is fine as data, but PowerShell
  // treats a quoted leading string as an expression, not a command.
  if (!/^rg(?:\.exe)?[ \t]/.test(command.trim())) return;
  let files = false, pattern = false, positional = false;
  for (let i = 1; i < words.length; i++) {
    const word = words[i];
    if (positional || !word.startsWith("-") || word === "-") {
      pattern = true;
      continue;
    }
    if (word === "--") {
      positional = true;
      continue;
    }
    if (simpleFlags.has(word)) {
      if (["--files", "--files-with-matches", "--files-without-match"].includes(word)) files = true;
      continue;
    }
    if (/^-[uinwFSsHclvLx]+$/.test(word)) {
      if (word.includes("l")) files = true;
      continue;
    }
    const attachedCount = /^-m([0-9]+)$/.exec(word);
    const eq = word.indexOf("=");
    const flag = attachedCount ? "-m" : eq > 0 ? word.slice(0, eq) : word;
    if (!valueFlags.has(flag)) return;
    const value = attachedCount ? attachedCount[1] : eq > 0 ? word.slice(eq + 1) : words[++i];
    // An option-looking separate value is ambiguous; use --flag=value or
    // the ordinary positional -- separator instead.
    if (value === undefined || !value || (eq < 0 && value.startsWith("-"))) return;
    // ripgrep intentionally emits nothing and may exit 1 with a zero
    // match limit even when the input actually contains the pattern.
    if ((flag === "-m" || flag === "--max-count") && !/^[0-9]*[1-9][0-9]*$/.test(value)) return;
    if (flag === "-e" || flag === "--regexp") pattern = true;
  }
  return files ? "files" : pattern ? "content" : undefined;
}

function object(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === "object" && !Array.isArray(value)
    ? value as Record<string, unknown> : undefined;
}

export function emptyRipgrepPresentation(item: ToolItem): SearchEmpty | undefined {
  if (item.kind !== "execute" || item.status !== "failed") return;
  const input = object(item.rawInput);
  const output = object(item.rawOutput);
  if (typeof input?.command !== "string" || !output || item.title !== input.command) return;
  // Native command_execution receipts keep these fields even after history
  // deduplication. Do not infer an exit code from arbitrary output prose.
  if (output.isError !== true || output.exitCode !== 1
      || typeof output.executionStartedAt !== "number" || !Number.isFinite(output.executionStartedAt)
      || typeof output.executionEndedAt !== "number" || !Number.isFinite(output.executionEndedAt)
      || output.executionStartedAt < 0 || output.executionEndedAt < output.executionStartedAt) return;
  // Native command_execution produces only these fields. In particular,
  // additional diagnostics, partial/truncated output, or a poll receipt
  // cannot be treated as a confirmed empty query.
  if (!Object.keys(output).every(key => [
    "exitCode", "executionStartedAt", "executionEndedAt", "durationMs", "duration_ms",
    "isError", "ctfSections",
  ].includes(key))) return;
  if (!Object.keys(input).every(key => ["command", "timeout"].includes(key))) return;
  // Native shell output appends exactly this line after combining stdout and
  // stderr; any additional character (including warnings or truncation)
  // prevents classification. Never strip ANSI/whitespace before the check.
  if (item.content.length !== 1 || item.locations.length !== 0) return;
  const block = item.content[0];
  if (block.type !== "content") return;
  const content = object(block.content);
  if (content?.type !== "text" || content.text !== "Command exited with code 1") return;
  // A single PowerShell CTF section can independently confirm no stdout or
  // stderr bytes; a split/malformed section is not this standalone query.
  if (output.ctfSections !== undefined) {
    const rows = output.ctfSections;
    if (!Array.isArray(rows) || rows.length !== 1
        || JSON.stringify(rows[0]) !== "[0,1,0,0]") return;
  }
  return standaloneRipgrep(input.command);
}
