// No browser/GUI: compile the real Solid component for SSR, replacing only DOM/IPC collaborators.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { build, transform } from 'esbuild';
import { transformAsync } from '@babel/core';
import solid from '@solidjs/babel-plugin';

const result = await build({
  stdin: {
    contents: `export { HtmlTurn } from './src/components/HtmlTurn';
      export { state } from './src/store';
      export { rememberPromptDisplay } from './src/promptDisplay';
      export { renderToString } from '@solidjs/web';`,
    resolveDir: process.cwd(), loader: 'ts',
  },
  bundle: true, write: false, format: 'esm', platform: 'node', loader: { '.css': 'empty' },
  plugins: [{
    name: 'html-turn-headless-check',
    setup(build) {
      build.onResolve({ filter: /(?:^|\/)(store|ipc|Markdown|HtmlPromptText|FileContextMenu|ImageAttachmentStrip)$/ }, args => ({ path: args.path.split('/').at(-1), namespace: 'mock' }));
      build.onLoad({ filter: /.*/, namespace: 'mock' }, args => ({ loader: 'js', contents: {
        store: `export const state = { expanded: {}, currentId: 'thread', cwd: '/project' };
          export const isExpanded = (key, fallback = false) => state.expanded[key] ?? fallback;
          export const toggleExpanded = (key, value) => { state.expanded[key] = value ?? !state.expanded[key]; };
          export const editUserMessage = async () => {};`,
        ipc: `export const fileUriPath = uri => uri.startsWith('file://') ? uri.slice(7) : uri;`,
        Markdown: `export function Markdown(props) { return props.text; }`,
        HtmlPromptText: `export function HtmlPromptText(props) { return props.text; }`,
        FileContextMenu: `export const createFileContextMenu = () => ({ open() {}, Menu: () => '' });`,
        ImageAttachmentStrip: `export const attachmentPreviewSrc = image => image.uri ?? 'data:image/png;base64,' + image.data;
          export const takeWarmImage = () => undefined;
          export const ImageAttachmentStrip = () => '';
          export const createImageAttachments = () => ({ images: () => [], clear() {}, set() {}, remove() {}, onPaste() {}, pickFiles: async () => {} });`,
      }[args.path] }));
      build.onLoad({ filter: /\.tsx$/ }, async args => {
        const source = await readFile(args.path, 'utf8');
        const stripped = await transform(source, { loader: 'tsx', jsx: 'preserve', target: 'esnext' });
        const output = await transformAsync(stripped.code, { filename: args.path, configFile: false, babelrc: false, plugins: [[solid, { generate: 'ssr', hydratable: false }]] });
        return { contents: output.code, loader: 'js' };
      });
    },
  }],
});
const { HtmlTurn, state, rememberPromptDisplay, renderToString } = await import(`data:text/javascript;base64,${Buffer.from(result.outputFiles[0].text).toString('base64')}`);
const render = (group, expanded = {}, options = {}) => {
  state.expanded = expanded;
  // Solid 2 encodes static non-ASCII text as numeric entities; compare displayed text, not that encoding.
  return renderToString(() => HtmlTurn({ group, running: false, preview: false, threadId: 'thread', onReturnToCurrent() {}, ...options }))
    .replace(/&#(\d+);/g, (entity, code) => Number(code) > 127 ? String.fromCodePoint(Number(code)) : entity);
};
const user = { id: 1, type: 'user', text: 'hello', ts: 0 };
const thought = { id: 2, type: 'thought', text: 'private reasoning', ts: 0 };
const output = 'TOOL DETAIL\n' + 'many lines\n'.repeat(5000);
const tool = { id: 3, type: 'tool', ts: 0, toolCallId: 'call', kind: 'read', title: '\x1b[31mread result\x1b[0m', status: 'failed', locations: [{ path: '/project/file.ts', line: 12 }], content: [{ type: 'content', content: { type: 'text', text: output } }], rawOutput: { duration_ms: 1500 } };
const assistant = { id: 4, type: 'assistant', text: 'final answer', ts: 0 };
const turn = { id: 5, type: 'turn', ts: 0, durationMs: 2000, totalTokens: 1000, outputTokens: 40, actualModel: 'test model', stopReason: 'end' };
const group = { user, body: [thought, tool, assistant], turn };

let html = render(group);
assert.match(html, /data-item-id="1"/);
assert.match(html, /data-item-id="4"/);
assert.match(html, /data-item-id="5"/);
assert.match(html, /实际模型：test model/);
assert.match(html, /平均输出 20 tok\/s/);
assert.match(html, /aria-expanded="false"/);
assert.doesNotMatch(html, /private reasoning|TOOL DETAIL|data-item-id="[23]"/);

html = render(group, { 'turn-5': true });
assert.match(html, /读取文件 ×1（1 项失败）/);
assert.doesNotMatch(html, /TOOL DETAIL|data-item-id="[23]"/);
html = render(group, { 'turn-5': true, 'process-2': true });
assert.match(html, /data-item-id="2"/);
assert.match(html, /data-item-id="3"/);
assert.match(html, /data-status="failed"/);
assert.match(html, /aria-label="失败"/);
assert.match(html, /1\.50s/);
assert.doesNotMatch(html, /private reasoning|TOOL DETAIL|\x1b/);
html = render(group, { 'turn-5': true, 'process-2': true, 'thought-2': true, 'tool-3': true });
assert.match(html, /private reasoning/);
assert.match(html, /file.ts:12/);
assert(html.includes(output.trim()), 'open tool output retains all text, not only its visible 320px');
assert.match(html, /class="ht-tool-output" tabindex="0"/);

const live = { user, body: [thought, { ...tool, status: 'in_progress' }] };
html = render(live, {}, { running: true });
assert.match(html, /进行中/);
assert.match(html, /class="ht-live-preview"/);
assert.match(html, /class="ht-live-lines"/);
assert.doesNotMatch(html, /TOOL DETAIL|data-item-id="3"/);
html = render(live, { 'process-2': true }, { running: true });
assert.match(html, /TOOL DETAIL/);
assert.match(html, /aria-label="进行中"/);
assert.doesNotMatch(html, /aria-label="编辑消息"/);
assert.doesNotMatch(render(group, {}, { readOnly: true }), /aria-label="编辑消息"/);
assert.match(render(group, {}, { preview: true }), /aria-label="编辑消息"/);
const parallelGroup = { ...group, body: [thought, { ...tool, parallel: true }, assistant] };
assert.match(render(parallelGroup, { 'turn-5': true, 'process-2': true }), /class="ht-tool-parallel" title="与其他工具并行调度">并行/);
assert.doesNotMatch(render(group, { 'turn-5': true, 'process-2': true }), /ht-tool-parallel/, 'serial and older records stay unmarked');
assert.match(render({ ...live, body: [thought, { ...tool, status: 'in_progress', parallel: true }] }, { 'process-2': true }, { running: true }), /ht-tool-parallel/);

const longPrompt = 'a'.repeat(999) + '😀' + 'z'.repeat(5000);
html = render({ user: { ...user, text: longPrompt }, body: [] });
assert.match(html, /展开完整提示词/);
assert(html.includes('a'.repeat(999) + '…'));
assert(!html.includes('\uD83D…'), 'collapsed preview must not leave an unpaired surrogate');
assert(!html.includes('z'.repeat(1000)));
assert(render({ user: { ...user, text: longPrompt }, body: [] }, { 'user-text-1': true }).includes(longPrompt));
const rewritten = 'rewritten system prompt with a secret system suffix';
rememberPromptDisplay(rewritten, 'short prompt');
html = render({ user: { ...user, text: rewritten }, body: [] });
assert.match(html, /short prompt/);
assert.doesNotMatch(html, /secret system suffix/);
assert.match(render({ user: { ...user, text: rewritten }, body: [] }, { 'user-sys-1': true }), /secret system suffix/);
const historicCliBotPrompt = '用户本次任务（仅按原授权执行，保留所有审批）：\n看看今天nova和vega一共提交了多少行代码\n\n任务简报（由 Bot 基于前文讨论整理，仅供执行参考）：\n只读统计各仓库行数\n\n需要补充时仅回复「待补充：具体问题」。将日志和细节留在工作会话。末段用「结果：」说明交付。这段话会单独显示在 Bot 聊天里。';
html = render({ user: { ...user, text: historicCliBotPrompt }, body: [] }, {}, { readOnly: true });
assert.match(html, /看看今天nova和vega一共提交了多少行代码/);
assert.match(html, /该提示词经过系统修改，展开查看完整内容/);
assert.doesNotMatch(html, /任务简报（由 Bot 基于前文讨论整理/);
assert.match(render({ user: { ...user, text: historicCliBotPrompt }, body: [] }, { 'user-sys-1': true }, { readOnly: true }), /任务简报（由 Bot 基于前文讨论整理/);
assert.match(render({ user: { ...user, text: historicCliBotPrompt }, body: [] }, { 'user-sys-1': true }, { readOnly: true }), /收起系统修改内容/);
assert.match(render({ user: { ...user, text: '', images: [{ name: 'attached.png', mimeType: 'image/png', data: 'AA==' }] }, body: [] }), /alt="attached.png"/);
assert.doesNotMatch(render({ body: [{ ...assistant, text: ' None ' }, { ...thought, text: '' }] }), /ht-assistant|ht-thought|ht-process-fold/);
assert.match(render({ body: [{ id: 8, type: 'system', text: '<script>unsafe</script>', level: 'error', ts: 0 }] }), /&lt;script/);
assert.match(render({ body: [{ ...assistant, text: 'large markdown\n'.repeat(3000) }] }), /ht-large-markdown/);
assert.match(render({ body: [{ ...assistant, deferred: true }] }), /data-item-id="4"/);
assert.match(render({ body: [{ ...assistant, deferred: true }] }), /data-history-loading/);
assert.doesNotMatch(render({ body: [{ ...assistant, deferred: true }] }), /final answer/);
// Deferred tools/thoughts in a collapsed turn are not painted: render the turn instead of a placeholder.
const deferredProcess = { user, body: [{ ...thought, text: '', deferred: true }, { ...tool, content: [], deferred: true }, assistant], turn };
assert.doesNotMatch(render(deferredProcess), /data-history-loading/);
assert.match(render(deferredProcess), /final answer/);
assert.match(render(deferredProcess, { 'turn-5': true }), /data-history-loading/, 'an opened fold still waits for its bodies');
assert.match(render({ user, body: [tool, { ...assistant, text: '', deferred: true }], turn }), /data-history-loading/, 'a deferred answer is visible content');

const source = await readFile(new URL('../src/components/HtmlTurn.tsx', import.meta.url), 'utf8');
const css = await readFile(new URL('../src/components/HtmlTurn.css', import.meta.url), 'utf8');
assert.doesNotMatch(source, /<Show[^>]*\bkeyed\b/);
assert.match(source, /<For each=\{ids\(\)\}/, 'process rows key primitive IDs, never freshly allocated segment objects');
assert.match(css, /\.html-turn\s*\{[^}]*margin: 0;/);
assert.match(css, /\.ht-tool-output\s*\{[^}]*max-height: 320px;[^}]*overflow: auto;/);
assert.match(css, /content-visibility: auto;/);
assert.match(css, /\.ht-live-preview\s*\{[^}]*justify-content: flex-end;[^}]*max-height: 48px;[^}]*overflow: hidden;/);
assert.match(source, /<For keyed=\{false\} each=\{props.item.content\}/, 'streaming tool-content replacements keep scroll/focus');
assert.match(source, /<For keyed=\{false\} each=\{props.item.images\}/, 'attachment projections retain their image slots');
assert.match(source, /createHtmlPromptImage\(image\)/);
assert.match(source, /src=\{shown\(\)\.src\} width=\{shown\(\)\.width\} height=\{shown\(\)\.height\}/);
assert.match(source, /img\.currentSrc === shown\(\)\.src && img\.complete && !img\.naturalWidth/, 'ignore stale image errors');
assert.equal([...source.matchAll(/<Markdown[^>]*\bvirtual\b/g)].length, 2, 'assistant and thought Markdown both opt into virtual chunks');
assert.match(css, /\.ht-bubble-images img\s*\{[^}]*flex: none;/);
console.log('HtmlTurn headless checks passed (folding/search keys, lazy bodies, full output, images, preview/edit policy, stats, placeholders and large-message guards).');

// 展开状态不能随 live→done 切换丢失（否则流式结束或后续消息出现时展开被收起）
assert.match(render({ user, body: [thought, tool] }, { 'process-2': true }), /data-item-id="3"/);
assert.match(render(live, { 'process-2': true }, { running: true }), /TOOL DETAIL/);
// 运行中含 assistant/system 条目时 HtmlProcess 的 lines memo 不能对非 process 段抛错
assert.match(render({ user, body: [thought, assistant] }, {}, { running: true }), /final answer/);
// CLI 已回答提问卡片（beforeConclusion）必须渲染在折叠过程之后、本轮最终结论之前，待回答/尾部状态条（extra）在结论之后
const orderedHtml = render(group, {}, {
  beforeConclusion: '[ASK_BEFORE_CONCLUSION]',
  extra: '[EXTRA_AFTER_CONCLUSION]',
});
const foldPos = orderedHtml.indexOf('已处理');
const beforePos = orderedHtml.indexOf('[ASK_BEFORE_CONCLUSION]');
const answerPos = orderedHtml.indexOf('final answer');
const extraPos = orderedHtml.indexOf('[EXTRA_AFTER_CONCLUSION]');
assert(foldPos >= 0 && beforePos > foldPos && answerPos > beforePos && extraPos > answerPos,
  'beforeConclusion must render between process fold and conclusion so post-ask CLI replies stay visible at the bottom');

// 当轮次包含已回答提问切分点（preAskBodyCount）且仍在执行中时：提问前的工具汇总在卡片上方，提问后的实时工具进度与说明必须渲染在卡片下方
const preTool = { id: 21, type: 'tool', ts: 0, toolCallId: 'pre-1', kind: 'search', title: '搜索旧仓库', status: 'completed', locations: [], content: [] };
const postNote = { id: 22, type: 'assistant', text: '正在修改 Nova 客户端提示词折叠', ts: 0 };
const postLiveTool = { id: 23, type: 'tool', ts: 0, toolCallId: 'post-1', kind: 'read', title: '读取 workspace_terminal.rs', status: 'in_progress', locations: [{ path: 'src/workspace_terminal.rs' }], content: [] };
const livePostAskHtml = render(
  { user, body: [preTool, postNote, postLiveTool], preAskBodyCount: 1 },
  {},
  { running: true, latest: true, beforeConclusion: '[ANSWERED_ASK_CARD]', extra: '[LIVE_PENDING_STRIP]' },
);
const preSummaryPos = livePostAskHtml.indexOf('搜索文件与资料 ×1');
const askCardPos = livePostAskHtml.indexOf('[ANSWERED_ASK_CARD]');
const postNotePos = livePostAskHtml.indexOf('正在修改 Nova 客户端提示词折叠');
const postLiveToolPos = livePostAskHtml.indexOf('进行中 · 读取 workspace_terminal.rs');
const pendingStripPos = livePostAskHtml.indexOf('[LIVE_PENDING_STRIP]');
assert(
  preSummaryPos >= 0 &&
    askCardPos > preSummaryPos &&
    postNotePos > askCardPos &&
    postLiveToolPos > postNotePos &&
    pendingStripPos > postLiveToolPos,
  'post-ask notes and live tool progress must render below the answered ask card while CLI continues executing',
);
