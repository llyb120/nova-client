/** token 前缀对应的会话背景身份，按声明顺序匹配。 */
const EXCLUSIVE_MARK_BY_TOKEN_PREFIX: ReadonlyArray<readonly [string, string]> = [
  ["you.bin", "000"],
  ["bin.ge", "000"],
  ["yao.mengjia", "001"],
  ["chen.lv", "002"],
  ["zheng.hanliang", "003"],
  ["nie.youlin", "004"],
  ["ma.chunyu", "005"],
];

export interface ExclusiveChatIdentity {
  username: string;
  number: string;
}

export function exclusiveIdentityForToken(token: string): ExclusiveChatIdentity | undefined {
  const normalized = token.trim();
  const lower = normalized.toLocaleLowerCase("en-US");
  const match = EXCLUSIVE_MARK_BY_TOKEN_PREFIX.find(([prefix]) => lower.startsWith(prefix));
  // 身份匹配无视大小写；签名文字保留具体 token 中的实际大小写。
  return match
    ? { username: normalized.slice(0, match[0].length), number: match[1] }
    : undefined;
}

export function exclusiveNumberForToken(token: string): string | undefined {
  return exclusiveIdentityForToken(token)?.number;
}
