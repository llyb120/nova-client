const secret = /-----BEGIN [^-]*PRIVATE KEY|\b(?:sk-|gh[pousr]_|github_pat_|AKIA|xox[baprs]-)[a-z0-9_-]{8,}|bearer\s+\S+|(?:api[_ -]?key|password|token|secret|密码|密钥|令牌)\s*(?:[:=：]|是|为)\s*\S+|:\/\/[^\s/]+:[^\s/]+@|\beyJ[\w-]+\.[\w-]+\.[\w-]+/i;
export const sensitive = (text: string) => secret.test(text);
export function publicText(text: string) {
  const clean = text.replace(/<(think|thinking|reasoning)\b[^>]*>[\s\S]*?(?:<\/\1>|$)/gi, "").trim();
  return sensitive(clean) ? "内容可能包含密钥，已隐藏。" : clean;
}
