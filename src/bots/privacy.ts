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
