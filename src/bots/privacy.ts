const secret = /-----BEGIN [^-]*PRIVATE KEY|\b(?:sk-|gh[pousr]_|github_pat_|AKIA|xox[baprs]-)[a-z0-9_-]{8,}|bearer\s+\S+|(?:api[_ -]?key|password|token|secret|密码|密钥|令牌)\s*(?:[:=：]|是|为)\s*\S+|:\/\/[^\s/]+:[^\s/]+@|\beyJ[\w-]+\.[\w-]+\.[\w-]+/i;
export const sensitive = (text: string) => secret.test(text);
export function stripDsml(text: string) {
  return text
    .replace(/<\s*[|｜][\s|｜]*DSML[\s|｜]*(?:function_calls|calls)\b[^>]*>[\s\S]*?(?:<\/\s*[|｜][\s|｜]*DSML[\s|｜]*(?:function_calls|calls)\s*>|$)/gi, "")
    .replace(/<\s*[|｜][\s|｜]*DSML[\s|｜]*invoke\b[^>]*>[\s\S]*?(?:<\/\s*[|｜][\s|｜]*DSML[\s|｜]*invoke\s*>|$)/gi, "");
}

export function publicText(text: string) {
  return stripDsml(text.replace(/<(think|thinking|reasoning)\b[^>]*>[\s\S]*?(?:<\/\1>|$)/gi, "")).trim();
}

// The user's own explicitly sent text is not a public/automatic context.
export const privateForAutomation = (text: string) => sensitive(text) || publicText(text) !== text.trim();

// Derive a separate metadata label only from the host's current authorized
// Bot work. Classify complete text before truncating; the worker prompt and
// the persisted user line must remain intact.
export function botWorkSessionTitle(input: string, workText: string, displayText?: string, hasImages = false) {
  const shown = displayText?.trim() || workText;
  if (privateForAutomation(input) || privateForAutomation(shown)) return "工作任务";
  const lines = shown.split(/\r?\n/);
  const first = (displayText?.trim() ? lines[0] : (lines[1] ?? lines[0])).trim();
  return Array.from(first).slice(0, 40).join("") || (hasImages ? "[图片]" : "新会话");
}
