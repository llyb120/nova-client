import DOMPurify from "dompurify";
import { emphasizeBotReply } from "./botReplyEmphasis";
import { Marked, Tokenizer } from "marked";
import { message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, onCleanup, Show, untrack } from "solid-js";
import { LONG_MARKDOWN_THRESHOLD, type MarkdownChunk } from "../markdownChunks";
import { LongMarkdown } from "./LongMarkdown";
import { api } from "../ipc";
import { linkedFile, openWorkspaceFile } from "../workspaceLinks";
import { state } from "../store";
import { localImagePath, transcriptImageSrc } from "../transcriptImage";
import { advanceStreamText, shouldSyncStream, STREAM_PREBUFFER_MS } from "../streamReveal";
import { createFileContextMenu } from "./FileContextMenu";

const escape = (value: string) => value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const marked = new Marked({ gfm: true, breaks: true });
const CJK_CHAR_RE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u;
// CJK 紧贴带标点的粗体时放宽边界；仅调整分隔符判断，不改动原文或代码。
marked.use({
  tokenizer: {
    emStrong(src, maskedSrc, prevChar) {
      if (!src.startsWith("**") || !CJK_CHAR_RE.test(prevChar ?? "")) return false;
      return Tokenizer.prototype.emStrong.call(this, src, maskedSrc, "") ?? false;
    },
  },
  hooks: {
    emStrongMask(src) {
      return src.replace(
        /(?![*_\\])[\p{P}\p{S}](?=\*{2,}[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}])/gu,
        (char) => "a".repeat(char.length),
      );
    },
  },
});
function fileButton(file: NonNullable<ReturnType<typeof linkedFile>>, labelHtml: string) {
  return `<button type="button" class="md-file-ref" data-path="${escape(file.path)}"${file.line ? ` data-line="${file.line}"` : ""} title="${escape(`打开文件 ${file.path}${file.line ? `:${file.line}` : ""}`)}">${FILE_SVG}<span>${labelHtml}</span></button>`;
}

marked.use({ renderer: {
  html({ text }) {
    // Devin ATIF uses a self-closing ref_file element, not a Markdown link.
    const ref = /^\s*<ref_file\s+file=(?:"([^"<>]+)"|'([^'<>]+)')\s*\/>\s*$/.exec(text);
    if (!ref) return false;
    const href = ref[1] ?? ref[2];
    const file = linkedFile(href);
    return file ? fileButton(file, escape(file.path.split(/[\\/]/).pop() || file.path)) : escape(href);
  },
  link({ href, tokens }) {
    const file = linkedFile(href);
    if (!file) return false;
    // DOMPurify drops file:, drive-letter and `a.ts:12` hrefs; keep local links as file buttons before sanitizing.
    return fileButton(file, this.parser.parseInline(tokens));
  },
  image({ href, text }) {
    const src = transcriptImageSrc(href);
    if (!src) return escape(text);
    const path = localImagePath(href);
    return `<img src="${escape(src)}" alt="${escape(text || "生成图片")}"${path ? ` data-image-path="${escape(path)}" title="点击打开原图"` : ""} style="display:block;max-width:100%;max-height:360px;object-fit:contain" />`;
  },
} });

// 流式输出时 props.text 持续增长，若每个 delta 都重新 parse 整段 Markdown 并替换
// 整棵 innerHTML，长消息会明显卡顿（开销随长度增长）。三层优化：
// 1. 匀速出字：delta 是一坨一坨到达的（网络/后端合批），直接显示会「一顿一顿蹦字」。
//    这里先短暂预缓冲，再由 rAF 按帧间隔、积压量和速度上下限平滑消化。
// 2. 增量渲染：把「离流式尾部足够远、结构上安全」的前缀固化成稳定 DOM（不再重新 parse/重建），
//    每次只重渲染活跃尾部——长消息的单次渲染成本从 O(全文) 降为 O(尾部)。
// 3. 渲染频率由 requestAnimationFrame 限制，无需额外节流。


/** 尾部至少积累这么多字符才尝试固化一段前缀（小消息不走增量路径） */
const STABLE_MIN_CHUNK = 1200;
/** 永远保留在活跃尾部的字符数：正在生成的结构（表格/列表/代码块）随时会变，不能固化 */
const TAIL_KEEP = 600;

/** 行首是「延续性结构」（列表/引用/表格/缩进代码）——不能在其前后切分，
 *  否则会打断跨段结构（如 loose list 的连续性、有序列表编号、多行引用） */
const CONTINUATION_LINE = /^(\s{4,}|\s{0,3}([-*+]\s|\d{1,9}[.)]\s|>|\|))/;

function fenceCount(s: string): number {
  const m = s.match(/^\s{0,3}(```|~~~)/gm);
  return m ? m.length : 0;
}

function lastNonEmptyLine(s: string): string {
  let end = s.length;
  while (end > 0) {
    const start = s.lastIndexOf("\n", end - 1) + 1;
    const line = s.slice(start, end);
    if (line.trim() !== "") return line;
    end = start - 1;
  }
  return "";
}

function firstNonEmptyLine(s: string): string {
  let start = 0;
  while (start < s.length) {
    let end = s.indexOf("\n", start);
    if (end === -1) end = s.length;
    const line = s.slice(start, end);
    if (line.trim() !== "") return line;
    start = end + 1;
  }
  return "";
}

/**
 * 在 tail 中找一个安全的固化切分点，返回可固化的前缀长度（0 = 本次不固化）。
 * 切分点选在段落边界（\n\n）上，且保证拆开渲染与整体渲染视觉等价：
 * - 代码围栏在前缀内成对闭合（不把代码块拦腰切断）
 * - 边界两侧都不是列表/引用/表格/缩进代码行
 * - 末尾 TAIL_KEEP 字符不固化（流式生成中的部分随时会变）
 */
function findStableCut(tail: string): number {
  if (tail.length < STABLE_MIN_CHUNK + TAIL_KEEP) return 0;
  let idx = tail.lastIndexOf("\n\n", tail.length - TAIL_KEEP);
  // 只考察离尾部最近的几个边界：都不安全（如身处超长代码块中）就等下轮再试，
  // 避免每次渲染都把整段 tail 的边界扫一遍（退化为 O(n²)）
  for (let attempts = 0; idx > 0 && attempts < 8; attempts++) {
    const cut = idx + 2;
    const prefix = tail.slice(0, cut);
    if (
      fenceCount(prefix) % 2 === 0 &&
      !CONTINUATION_LINE.test(lastNonEmptyLine(prefix)) &&
      !CONTINUATION_LINE.test(firstNonEmptyLine(tail.slice(cut)))
    ) {
      return cut;
    }
    idx = tail.lastIndexOf("\n\n", idx - 1);
  }
  return 0;
}

const COPY_SVG =
  '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>';
const CHECK_SVG =
  '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>';
const FILE_SVG =
  '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/></svg>';
const FILE_EXTENSIONS =
  "7z|avif|avi|bat|bmp|c|cc|cfg|cmd|conf|cpp|cs|css|csv|docx?|env|fig|gif|gitattributes|gitignore|gitmodules|go|gz|h|hpp|html?|ico|ini|java|jpe?g|js|json|jsx|lock|log|md|mjs|mov|mp3|mp4|pdf|php|png|pptx?|ps1|psd|py|rar|rb|rs|scss|sh|sql|svg|tar|toml|ts|tsx|txt|vue|wav|webm|webp|xlsx?|xml|ya?ml|zip";
export const FILE_REFERENCE_RE = new RegExp(
  String.raw`(?:[A-Za-z]:[\\/]|(?:\.{1,2})?[\\/])?[^\s<>"'\x60()[\]{}，。；：！？、]+(?:[\\/][^\s<>"'\x60()[\]{}，。；：！？、]+)*\.(?:${FILE_EXTENSIONS})(?::\d+)?(?![\w./\\:-])`,
  "gi",
);
export const WHOLE_FILE_REFERENCE_RE = new RegExp(String.raw`\.(?:${FILE_EXTENSIONS})(?::\d+)?$`, "i");
const FILE_REFERENCE_CANDIDATE_RE = new RegExp(String.raw`\.(?:${FILE_EXTENSIONS})(?::\d+)?`, "i");
export const IMAGE_FILE_RE = /\.(?:avif|bmp|gif|ico|jpe?g|png|svg|webp)$/i;

/** 给所有代码块包一层容器并附上复制按钮（点击事件走容器委托） */
function withCopyButtons(html: string): string {
  return html
    .replace(/<pre>/g, `<div class="codeblock"><button class="code-copy" title="复制">${COPY_SVG}</button><pre>`)
    .replace(/<\/pre>/g, "</pre></div>");
}

function withTableWrappers(html: string): string {
  return html
    .replace(/<table>/g, '<div class="md-table-wrap"><table>')
    .replace(/<\/table>/g, "</table></div>");
}

function fileReference(pathWithLine: string): HTMLButtonElement {
  const lineMatch = pathWithLine.match(/:(\d+)$/);
  const path = lineMatch ? pathWithLine.slice(0, -lineMatch[0].length) : pathWithLine;
  const button = document.createElement("button");
  button.type = "button";
  button.className = "md-file-ref";
  button.dataset.path = path;
  if (lineMatch) button.dataset.line = lineMatch[1];
  button.title = IMAGE_FILE_RE.test(path) ? `打开图片 ${path}` : `打开文件 ${pathWithLine}`;
  button.innerHTML = `${FILE_SVG}<span></span>`;
  button.querySelector("span")!.textContent = pathWithLine;
  return button;
}

function withFileReferences(html: string): string {
  const template = document.createElement("template");
  template.innerHTML = html;

  // Link labels are already file buttons; replacing their code with the bare name would lose the link's directory.
  for (const code of template.content.querySelectorAll("code:not(pre code):not(a code):not(button code)")) {
    const path = code.textContent?.trim();
    if (path && WHOLE_FILE_REFERENCE_RE.test(path)) code.replaceWith(fileReference(path));
  }
  for (const link of template.content.querySelectorAll<HTMLAnchorElement>("a[href]")) {
    const href = link.getAttribute("href") ?? "";
    if (/^(?:https?:|mailto:|#)/i.test(href)) continue;
    const file = linkedFile(href);
    if (file && WHOLE_FILE_REFERENCE_RE.test(file.path)) link.replaceWith(fileReference(file.path + (file.line ? `:${file.line}` : "")));
  }

  const walker = document.createTreeWalker(template.content, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  while (walker.nextNode()) {
    const node = walker.currentNode as Text;
    if (!node.parentElement?.closest("pre, code, a, button, svg")) nodes.push(node);
  }
  for (const node of nodes) {
    const text = node.data;
    FILE_REFERENCE_RE.lastIndex = 0;
    if (!FILE_REFERENCE_RE.test(text)) continue;
    FILE_REFERENCE_RE.lastIndex = 0;
    const fragment = document.createDocumentFragment();
    let end = 0;
    for (const match of text.matchAll(FILE_REFERENCE_RE)) {
      fragment.append(text.slice(end, match.index), fileReference(match[0]));
      end = match.index + match[0].length;
    }
    fragment.append(text.slice(end));
    node.replaceWith(fragment);
  }
  return template.innerHTML;
}

function renderMarkdown(src: string, markFiles: boolean, chunk?: MarkdownChunk, botReply = false): string {
  if (!src) return "";
  const parsed = withCopyButtons(chunk ? marked.parser(chunk.tokens) : marked.parse(src, { async: false }) as string);
  const markup = botReply ? withTableWrappers(parsed) : parsed;
  let html: string;
  if (botReply && /[：:\d]/.test(src)) {
    const body = DOMPurify.sanitize(markup, { RETURN_DOM: true }) as HTMLBodyElement;
    emphasizeBotReply(body);
    html = body.innerHTML;
  } else {
    html = DOMPurify.sanitize(markup);
  }
  // 大多数回答没有文件路径，先用源文本做廉价预检，避免无意义地构建 template 并遍历整棵 DOM。
  return markFiles && FILE_REFERENCE_CANDIDATE_RE.test(src) ? withFileReferences(html) : html;
}

// 虚拟列表会反复卸载/挂载历史消息。缓存净化后的 HTML，避免每次滚回去都重新执行
// marked + DOMPurify；按 JS 字符串约 2 bytes/字符限制在约 8 MiB，远小于常驻 DOM 的成本。
const MARKDOWN_CACHE_LIMIT = 8 * 1024 * 1024;
const markdownCache = new Map<string, { html: string; size: number }>();
let markdownCacheSize = 0;

function cachedRenderMarkdown(src: string, markFiles: boolean, botReply = false): string {
  if (!src) return "";
  const key = `${markFiles ? "1" : "0"}:${botReply ? "1" : "0"}:${src}`;
  const cached = markdownCache.get(key);
  if (cached) {
    markdownCache.delete(key);
    markdownCache.set(key, cached);
    return cached.html;
  }
  const html = renderMarkdown(src, markFiles, undefined, botReply);
  const size = (key.length + html.length) * 2;
  // 单条超大消息不应挤掉整个历史缓存。
  if (size > MARKDOWN_CACHE_LIMIT / 2) return html;
  markdownCache.set(key, { html, size });
  markdownCacheSize += size;
  while (markdownCacheSize > MARKDOWN_CACHE_LIMIT) {
    const oldest = markdownCache.entries().next().value as
      | [string, { html: string; size: number }]
      | undefined;
    if (!oldest) break;
    markdownCache.delete(oldest[0]);
    markdownCacheSize -= oldest[1].size;
  }
  return html;
}

export function Markdown(props: { text: string; markFiles?: boolean; live?: boolean; virtual?: boolean; botReply?: boolean }) {
  const fileMenu = createFileContextMenu();
  // 组件挂载时的内容属于已有快照（包括切换到仍在运行的会话），直接显示；
  // 只有同一实例后续收到的追加 delta 才进入预缓冲动画。
  const [shown, setShown] = createSignal(untrack(() => props.text));
  const windowed = createMemo(() => !!props.virtual && shown().length > LONG_MARKDOWN_THRESHOLD);
  let revealRaf = 0;
  let lastTickAt = performance.now();
  let burstStartedAt = 0;
  let remainder = 0;

  const stopTick = () => {
    if (revealRaf) {
      cancelAnimationFrame(revealRaf);
      revealRaf = 0;
    }
    burstStartedAt = 0;
    remainder = 0;
  };

  const tick = (now: number) => {
    revealRaf = 0;
    const target = props.text;
    const cur = untrack(shown);
    const age = now - burstStartedAt;
    // Use the latest target, including deltas that arrived during the prebuffer.
    if (shouldSyncStream(target.length - cur.length, age)) {
      stopTick();
      setShown(target);
      return;
    }
    if (age < STREAM_PREBUFFER_MS) {
      revealRaf = requestAnimationFrame(tick);
      return;
    }
    const next = advanceStreamText(cur, target, now - lastTickAt, remainder);
    lastTickAt = now;
    remainder = next.remainder;
    if (next.text !== cur) setShown(next.text);
    if (next.text.length < target.length) revealRaf = requestAnimationFrame(tick);
  };

  const startTick = () => {
    if (revealRaf) return;
    const now = performance.now();
    burstStartedAt = now;
    lastTickAt = now + STREAM_PREBUFFER_MS;
    remainder = 0;
    revealRaf = requestAnimationFrame(tick);
  };

  createEffect(() => [props.text, props.live] as const, ([target, live]) => {
    const cur = untrack(shown);
    if (!live || !target.startsWith(cur)) {
      // 历史消息、流结束、编辑或重同步均立即同步，不残留预缓冲动画。
      stopTick();
      if (target !== cur) setShown(target);
      return;
    }
    // 每段新突发先积累约 100ms；持续流式时已有 rAF 不会重复等待。
    if (target.length > cur.length) startTick();
  });

  // 轮次结束时 live 变 false：不能再等 shown 追平 target 才补尾渲染
  //（tail effect 只订阅 shown，shown 追平时 tail 未必重跑），必须立即
  // 用完整文本走非流式路径补齐尾部。shown 同步与补尾必须原子完成，
  // 否则中间帧会读到未追平的 shown 切片。
  createEffect(() => [props.text, props.live, windowed(), props.markFiles, props.botReply] as const, ([target, live, virtual, markFiles, botReply]) => {
    if (live || virtual) return;
    const cur = untrack(shown);
    if (!target.startsWith(cur) || target !== cur) {
      stopTick();
      if (target !== cur) setShown(target);
      const tail = target.slice(stableSrc.length);
      setTailHtml(cachedRenderMarkdown(tail, !!markFiles, !!botReply));
    }
  });

  onCleanup(stopTick);

  // 增量渲染状态：stableSrc 为已固化的源文本前缀，其 DOM 只追加、从不重建；尾部每次重渲染
  let stableSrc = "";
  let stableRef: HTMLDivElement | undefined;
  const [tailHtml, setTailHtml] = createSignal("");

  createEffect(() => [windowed(), shown(), props.live, props.markFiles, props.botReply] as const, ([virtual, full, live, markFiles, botReply]) => {
    if (virtual) { stableSrc = ""; return; }
    if (!full.startsWith(stableSrc)) {
      // 非纯追加更新（编辑消息 / 漫游重同步 / 组件被复用切换内容）：重置增量状态全量重渲
      stableSrc = "";
      if (stableRef) stableRef.innerHTML = "";
    }
    let tail = full.slice(stableSrc.length);
    const cut = findStableCut(tail);
    if (cut > 0 && stableRef) {
      const chunk = tail.slice(0, cut);
      stableSrc += chunk;
      // 稳定前缀只处理一次，可以在固化时完成较重的文件引用标记。
      stableRef.insertAdjacentHTML("beforeend", cachedRenderMarkdown(chunk, !!markFiles, !!botReply));
      tail = tail.slice(cut);
    }
    // 流式尾部每 33ms 更新：此时跳过 template/TreeWalker 扫描，结束后 effect 会自动补齐。
    setTailHtml(
      live
        ? renderMarkdown(tail, false, undefined, !!botReply)
        : cachedRenderMarkdown(tail, !!markFiles, !!botReply),
    );
  });

  const onContextMenu = (e: MouseEvent) => {
    const target = e.target as HTMLElement;
    const path = target.closest<HTMLImageElement>("img[data-image-path]")?.dataset.imagePath
      ?? target.closest<HTMLButtonElement>(".md-file-ref")?.dataset.path
      ?? linkedFile(target.closest<HTMLAnchorElement>("a[href]")?.getAttribute("href") ?? "")?.path;
    if (path) fileMenu.open(e, path);
  };

  const onClick = (e: MouseEvent) => {
    const target = e.target as HTMLElement;
    const paneThreadId = target.closest<HTMLElement>("[data-pane-thread-id]")?.dataset.paneThreadId || state.currentId || undefined;
    const imagePath = target.closest<HTMLImageElement>("img[data-image-path]")?.dataset.imagePath;
    if (imagePath && paneThreadId) {
      openWorkspaceFile(imagePath, undefined, paneThreadId);
      return;
    }
    const btn = target.closest<HTMLButtonElement>(".code-copy");
    if (btn) {
      const pre = btn.parentElement?.querySelector("pre");
      if (!pre) return;
      void navigator.clipboard.writeText(pre.innerText);
      btn.innerHTML = CHECK_SVG;
      btn.classList.add("copied");
      setTimeout(() => {
        btn.innerHTML = COPY_SVG;
        btn.classList.remove("copied");
      }, 1200);
      return;
    }

    const link = target.closest<HTMLAnchorElement>("a[href]");
    const href = link?.getAttribute("href");
    if (href && /^https?:\/\//i.test(href)) {
      e.preventDefault();
      void api.openUrl(href).catch((err) => console.error("open url failed", err));
      return;
    }

    if (href) {
      const file = linkedFile(href);
      if (file) { e.preventDefault(); openWorkspaceFile(file.path, file.line, paneThreadId); return; }
    }

    const file = target.closest<HTMLButtonElement>(".md-file-ref");
    const path = file?.dataset.path;
    if (!path || !paneThreadId) return;
    openWorkspaceFile(path, file.dataset.line ? Number(file.dataset.line) : undefined, paneThreadId);
  };

  // md-seg 为 display:contents（不产生盒子），布局与单容器完全一致。
  // 稳定段直接经 insertAdjacentHTML 追加 DOM（已渲染的节点从不重建），尾部走响应式重渲。
  return (
    <>
      <div class="markdown" onClick={onClick} onContextMenu={onContextMenu}>
        <Show when={windowed()} fallback={<>
          <div class="md-seg" ref={stableRef} />
          <div class="md-seg" innerHTML={tailHtml()} />
        </>}>
          <LongMarkdown text={shown()} live={props.live} markFiles={props.markFiles} marked={marked}
            render={(chunk, markFiles) => renderMarkdown(chunk.source, markFiles, chunk, !!props.botReply)} />
        </Show>
      </div>
      <fileMenu.Menu />
    </>
  );
}
