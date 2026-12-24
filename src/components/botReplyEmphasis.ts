// Work summaries arrive as plain text with line breaks. Decorate only prose
// after Markdown has resolved links, code, tables and explicit emphasis.
const label = /^(?:(?<warning>限制|风险|注意|待确认|未验证|阻塞)|(?<error>失败|验证失败)|结论|结果|原因|依据|建议|下一步|验证|验证结果|测试结果)[：:]/;
const quantity = /(?<![\w.])[-+−]?\d+(?:,\d{3})*(?:\.\d+)?[ \t]?(?:[%％]|毫秒|秒|分钟|小时|倍|次|项|个|条|组|行|(?:ms|[KMGT]i?B)\b)/gi;

export function emphasizeBotReply(root: HTMLElement) {
  for (const block of root.querySelectorAll(":scope > p, :scope > :is(ol, ul) > li")) {
    for (const node of Array.from(block.childNodes)) {
      if (!(node instanceof Text)) continue;
      const text = node.data;
      const start = !node.previousSibling || node.previousSibling.nodeName === "BR";
      const heading = start && label.exec(text);
      if (!heading && !/\d/.test(text)) continue;

      const content = document.createDocumentFragment();
      let end = 0;
      const emphasize = (index: number, value: string, kind: string) => {
        const span = document.createElement("span");
        span.className = kind;
        span.textContent = value;
        content.append(text.slice(end, index), span);
        end = index + value.length;
      };
      if (heading) {
        const kind = heading.groups?.error ? " is-error" : heading.groups?.warning ? " is-warning" : "";
        emphasize(0, heading[0], "bot-prose-label" + kind);
      }
      for (const match of text.matchAll(quantity)) emphasize(match.index, match[0], "bot-quantity");
      if (end) {
        content.append(text.slice(end));
        node.replaceWith(content);
      }
    }
  }
}
