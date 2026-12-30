import { For, Match, Show, Switch, createEffect, createMemo, createSignal, onCleanup } from "solid-js";
import type { JSX } from "@solidjs/web";
import { fileUriPath } from "../ipc";
import { createHtmlPromptImage } from "../createHtmlPromptImage";
import { backgroundDeliveryNotice, processLiveLines, processSegments, processSummary, splitTurnBody } from "../processDisplay";
import type { ProcessSegment } from "../processDisplay";
import { isMobileViewport } from "../responsive";
import { promptDisplayOf } from "../promptDisplay";
import { printedToolProjection, streamingPrintedToolPrefix, thoughtPrintedProjection } from "../printedToolPresentation";
import { editUserMessage, isExpanded, state, toggleExpanded } from "../store";
import type { Item, ToolContent, ToolItem, UserItem } from "../types";
import { displayToolTitle, stripAnsi, toolDisplayText } from "../utils";
import { emptyRipgrepPresentation, ripgrepEmptyLabel } from "../rgSearchPresentation";
import { openWorkspaceFile } from "../workspaceLinks";
import { createFileContextMenu } from "./FileContextMenu";
import { createImageAttachments, ImageAttachmentStrip } from "./ImageAttachmentStrip";
import { advisorReplyProjection, type AdvisorCard } from "../advisorReplyPresentation";
import { Markdown } from "./Markdown";
import { HtmlPromptText } from "./HtmlPromptText";
import type { Group } from "./TurnGroup";
import { fmtDuration, fmtTokens, turnAvgTokensPerSec, turnTokenTitle } from "./TurnGroup";
import { IconCheck, IconChevron, IconCopy, IconFile, IconPaperclip, IconPencil, IconRefresh, toolIcon } from "./icons";
import "./HtmlTurn.css";

type HtmlTurnProps = {
  group: Group;
  running: boolean;
  latest?: boolean;
  readOnly?: boolean;
  preview: boolean;
  threadId: string | null;
  onBrowseDetail?: () => void;
  onReturnToCurrent: () => void;
  loadItems?: (ids: number[]) => Promise<void>;
  onHistoryLoadSettled?: () => void;
  beforeConclusion?: JSX.Element;
  extra?: JSX.Element;
};
type DetailProps = {
  threadId?: string | null;
  onBrowseDetail?: () => void;
  onFileMenu: (event: MouseEvent, path: string) => void;
};

/** One measured group; its parent owns width, outer scrolling and windowing. */
export function HtmlTurn(props: HtmlTurnProps) {
  const fileMenu = createFileContextMenu();
  const hasAskSplit = () => typeof props.group.preAskBodyCount === "number";
  const body = createMemo(() => splitTurnBody(props.group.body, !!props.group.turn));
  const preSplit = createMemo(() =>
    hasAskSplit()
      ? splitTurnBody(props.group.body.slice(0, props.group.preAskBodyCount!), true)
      : { process: [] as Item[], conclusion: [] as Item[] },
  );
  const postSplit = createMemo(() =>
    hasAskSplit()
      ? splitTurnBody(props.group.body.slice(props.group.preAskBodyCount!), !!props.group.turn)
      : body(),
  );
  const advisor = createMemo(() => advisorReplyProjection(props.group.turn, postSplit().conclusion));
  const active = () => props.running && !props.group.turn;
  // Use the original ordered body, not its filtered display segments. A
  // same-response thinking/usage update must not expose the suspect tail;
  // the host's explicit answer boundary, genuine tool or next assistant
  // closes that response. Finished/cancelled/reloaded history is never held.
  const pendingAssistantId = createMemo(() => {
    if (!active() || !props.latest) return;
    for (let i = props.group.body.length - 1; i >= 0; i--) {
      const item = props.group.body[i];
      if (item.type === "assistant") return item.id;
      if (item.type === "tool" || item.type === "system" && item.level === "answer-boundary") return;
    }
  });

  const turnKey = () => `turn-${props.group.turn?.id ?? props.group.user?.id ?? body().process[0]?.id ?? 0}`;
  const turnOpen = () => isExpanded(turnKey(), body().process.some(item =>
    isExpanded(item.type === "tool" ? `tool-${item.id}` : item.type === "thought" ? `thought-${item.id}` : String(item.id), false, props.threadId)), props.threadId);
  const foldedTurn = () => !!props.group.turn && body().process.length > 0;
  const deferredIds = createMemo(
    () => props.group.body.filter(item => item.deferred).map(item => item.id),
    { equals: (a, b) => a.length === b.length && a.every((id, index) => id === b[index]) },
  );
  // Deferred tools/thoughts inside a collapsed turn are never painted: show the turn and hydrate them silently,
  // instead of swapping the whole turn for a placeholder (a visible flash when switching sessions).
  // Deferred answers/system text are dropped by splitTurnBody, so they still need the placeholder.
  const deferredHidden = () => foldedTurn() && !turnOpen()
    && props.group.body.every(item => !item.deferred || item.type === "tool" || item.type === "thought");
  const deferredKey = createMemo(() => `${props.threadId ?? ""}:${deferredIds().join(",")}`);
  const [loadError, setLoadError] = createSignal("");
  const [loading, setLoading] = createSignal(false);
  let loadGeneration = 0;
  onCleanup(() => { loadGeneration++; });
  const load = async () => {
    const ids = deferredIds();
    if (!props.loadItems || !ids.length) return;
    const generation = ++loadGeneration;
    setLoadError("");
    setLoading(true);
    try { await props.loadItems(ids); }
    catch (error) { if (generation === loadGeneration) setLoadError(String(error)); }
    finally {
      if (generation === loadGeneration) {
        setLoading(false);
        props.onHistoryLoadSettled?.();
      }
    }
  };
  createEffect(deferredKey, (key, previous) => {
    if (key === previous) return;
    void load();
  });
  // 只在已经过 splitTurnBody 过滤的展示项上判断，不从原始事件或工具内容提取摘要。
  const turnLabel = () => {
    const turn = props.group.turn;
    if (!turn) return "";
    const rate = turnAvgTokensPerSec(turn);
    const label = isMobileViewport() && body().process.some(item => item.type === "thought") ? "思考过程 · 已处理" : "已处理";
    return [label, fmtDuration(turn.durationMs), turn.totalTokens ? `· ${fmtTokens(turn.totalTokens)} tokens` : "",
      rate != null ? `· 平均输出 ${fmtTokens(rate)} tok/s` : ""].filter(Boolean).join(" ");
  };

  return <section class="html-turn" aria-label="对话轮次">
    <Show when={!deferredIds().length || deferredHidden()} fallback={
      <div class="ht-history" data-history-loading aria-busy={loading() ? "true" : "false"}>
        <For each={deferredIds()}>{id => <span data-item-id={id} />}</For>
        <button type="button" disabled={loading() || !props.loadItems} onClick={() => void load()}>
          {loadError() ? "历史内容加载失败，点击重试" : "正在加载历史内容…（点击重试）"}
        </button>
        <Show when={loadError()}><span role="alert">{loadError()}</span></Show>
      </div>
    }>
      {/* Boolean Show, not keyed by group/user objects: streaming replacements must not destroy an editor. */}
      <Show when={!!props.group.user}>
        <HtmlUser item={props.group.user!} running={props.running} readOnly={props.readOnly}
          threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={fileMenu.open} />
      </Show>
      <Show when={!!props.group.turn}>
        <span class="ht-turn-marker" data-item-id={props.group.turn!.id} />
      </Show>
      <Show when={!!props.group.turn?.actualModel}>
        <div class="ht-model">实际模型：{props.group.turn!.actualModel}</div>
      </Show>
      <Show when={foldedTurn()}>
        <button type="button" class="ht-fold ht-turn-fold" title={turnTokenTitle(props.group.turn)} aria-expanded={turnOpen() ? "true" : "false"}
          onClick={() => { props.onBrowseDetail?.(); toggleExpanded(turnKey(), !turnOpen(), props.threadId); }}>
          <span>{turnLabel()}</span><IconChevron size={12} open={turnOpen()} />
        </button>
      </Show>
      {/* A closed finished process mounts no item/Markdown/tool bodies. */}
      <Show when={!hasAskSplit() && (!foldedTurn() || turnOpen())}>
        <div class={{ "ht-turn-process": foldedTurn() }}>
          <Show when={isMobileViewport() && props.latest && active() && props.group.user && !body().process.length}>
            <div class="ht-thinking" role="status">处理中…</div>
          </Show>
          <HtmlProcess items={body().process} live={active()} pendingAssistantId={pendingAssistantId()} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={fileMenu.open} />
        </div>
      </Show>
      <Show when={hasAskSplit() && (!foldedTurn() || turnOpen()) && preSplit().process.length > 0}>
        <div class={{ "ht-turn-process": foldedTurn() }}>
          <HtmlProcess items={preSplit().process} live={false} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={fileMenu.open} />
        </div>
      </Show>
      <Show when={hasAskSplit() && preSplit().conclusion.length > 0}>
        <HtmlItems items={preSplit().conclusion} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={fileMenu.open} />
      </Show>
      {props.beforeConclusion}
      <Show
        when={
          hasAskSplit() &&
          (!foldedTurn() || turnOpen() || postSplit().conclusion.length === 0) &&
          (postSplit().process.length > 0 || (isMobileViewport() && props.latest && active() && !!props.group.user))
        }
      >
        <div class={{ "ht-turn-process": foldedTurn() && postSplit().conclusion.length > 0 }}>
          <Show when={isMobileViewport() && props.latest && active() && props.group.user && !postSplit().process.length}>
            <div class="ht-thinking" role="status">处理中…</div>
          </Show>
          <HtmlProcess items={postSplit().process} live={active()} pendingAssistantId={pendingAssistantId()} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={fileMenu.open} />
        </div>
      </Show>
      <HtmlItems items={postSplit().conclusion} advisor={advisor()} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={fileMenu.open} />
      {props.extra}
    </Show>
    <fileMenu.Menu />
  </section>;
}

function HtmlUser(props: DetailProps & { item: UserItem; running: boolean; readOnly?: boolean; threadId: string | null }) {
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal("");
  const [sending, setSending] = createSignal(false);
  const [error, setError] = createSignal("");
  const [copied, setCopied] = createSignal(false);
  const attachments = createImageAttachments();
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => clearTimeout(copyTimer));
  createEffect(() => `${props.threadId}:${props.item.id}`, (_, previous) => {
    if (previous === undefined) return;
    setEditing(false); setDraft(""); setError(""); setCopied(false); clearTimeout(copyTimer); attachments.clear();
  });
  const sysKey = () => `user-sys-${props.item.id}`;
  const textKey = () => `user-text-${props.item.id}`;
  const typed = createMemo(() => promptDisplayOf(props.item.text));
  const source = () => typed() !== undefined && !isExpanded(sysKey(), false, props.threadId) ? typed()! : props.item.text;
  const long = () => source().length > 4000;
  const text = () => long() && !isExpanded(textKey(), false, props.threadId) ? source().slice(0, 1000).replace(/[\uD800-\uDBFF]$/, "") + "…" : source();
  const canEdit = () => !props.running && !props.readOnly && !!props.threadId;
  const delivery = () => backgroundDeliveryNotice(props.item.text);
  const beginEdit = () => {
    props.onBrowseDetail?.();
    setDraft(props.item.text); attachments.set(props.item.images ?? []); setError(""); setEditing(true);
  };
  const send = async (original = false) => {
    if (!canEdit() || sending() || props.threadId !== state.currentId) return;
    const text = original ? props.item.text : draft().trim();
    const images = original ? props.item.images ?? [] : attachments.images();
    if (!text.trim() && !images.length) return;
    setSending(true); setError("");
    try { await editUserMessage(props.item.id, text, images); setEditing(false); }
    catch (error) { setError(String(error)); }
    finally { setSending(false); }
  };
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(props.item.text);
      setCopied(true); clearTimeout(copyTimer); copyTimer = setTimeout(() => setCopied(false), 1200);
    } catch (error) { setError(String(error)); }
  };
  return <Show when={delivery()} fallback={
    <div class="ht-user" data-item-id={props.item.id}>
    <Show when={editing()} fallback={
      <div class="ht-user-display">
        <div class="ht-user-column">
          <div class="ht-bubble-wrap">
            <div class="ht-user-actions">
              <button type="button" title="复制完整提示词" aria-label="复制完整提示词" class={{ copied: copied() }} onClick={() => void copy()}>
                <Show when={copied()} fallback={<IconCopy size={13} />}><IconCheck size={13} /></Show>
              </button>
              <Show when={canEdit()}>
                <button type="button" title="原样重发此消息" aria-label="原样重发此消息" disabled={sending()} onClick={() => void send(true)}><IconRefresh size={13} /></button>
                <button type="button" title="编辑消息" aria-label="编辑消息" disabled={sending()} onClick={beginEdit}><IconPencil size={13} /></button>
              </Show>
            </div>
            <div class="ht-user-bubble">
              <Show when={!!props.item.images?.length}>
                <For each={[props.item.id]}>{() => <div class="ht-bubble-images"><For keyed={false} each={props.item.images}>{image => {
                  const path = () => image().uri ? fileUriPath(image().uri!) : "";
                  const name = () => image().name || "图片附件";
                  return <Show when={image().mimeType.startsWith("image/")} fallback={
                    <button type="button" class="ht-attachment" disabled={!path()} onClick={() => openWorkspaceFile(path(), undefined, props.threadId ?? undefined)}
                      onContextMenu={e => { if (path()) props.onFileMenu(e, path()); }}><IconFile size={14} />{image().name}</button>
                  }>{isImage => {
                    // Stable positional img: persisted URI commits only after decode, with its natural size.
                    const shown = createHtmlPromptImage(image);
                    const [failed, setFailed] = createSignal<ReturnType<typeof shown>>();
                    const broken = () => failed() === shown();
                    const label = () => broken() ? `${name()}（图片无法加载）` : name();
                    return <img src={shown().src} width={shown().width} height={shown().height} alt={label()}
                      title={broken() ? `${label()}${path() ? "，点击打开原图" : ""}` : path() ? "点击打开原图" : name()}
                      loading="lazy" draggable={false} onLoad={e => { if (e.currentTarget.naturalWidth > 0) setFailed(undefined); }}
                      onError={e => {
                        const img = e.currentTarget;
                        if (img.currentSrc === shown().src && img.complete && !img.naturalWidth) setFailed(shown());
                      }}
                      class={{ "ht-clickable": !!path(), "ht-image-broken": broken() }} role={path() ? "button" : undefined} tabindex={path() ? 0 : undefined}
                      onClick={() => { if (path()) openWorkspaceFile(path(), undefined, props.threadId ?? undefined); }}
                      onKeyDown={e => { if (path() && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); openWorkspaceFile(path(), undefined, props.threadId ?? undefined); } }}
                      onContextMenu={e => { if (path()) props.onFileMenu(e, path()); }} />;
                  }}</Show>;
                }}</For></div>}</For>
              </Show>
              <HtmlPromptText text={text()} />
            </div>
          </div>
          <Show when={typed() !== undefined}>
            <button type="button" class="ht-fold ht-user-fold" aria-expanded={isExpanded(sysKey(), false, props.threadId) ? "true" : "false"}
              onClick={() => { props.onBrowseDetail?.(); toggleExpanded(sysKey(), undefined, props.threadId); }}>
              <span>{isExpanded(sysKey(), false, props.threadId) ? "收起系统修改内容" : "该提示词经过系统修改，展开查看完整内容"}</span><IconChevron size={12} open={isExpanded(sysKey(), false, props.threadId)} />
            </button>
          </Show>
          <Show when={long()}>
            <div class="ht-long-prompt">
              <button type="button" class="ht-fold ht-user-fold" aria-expanded={isExpanded(textKey(), false, props.threadId) ? "true" : "false"}
                onClick={() => { props.onBrowseDetail?.(); toggleExpanded(textKey(), undefined, props.threadId); }}>
                <span>{isExpanded(textKey(), false, props.threadId) ? "收起长提示词" : `展开完整提示词（${fmtTokens(source().length)} 字符）`}</span><IconChevron size={12} open={isExpanded(textKey(), false, props.threadId)} />
              </button>
              <button type="button" class="ht-copy-prompt" title="复制完整提示词" aria-label="复制完整提示词" onClick={() => void copy()}>
                <Show when={copied()} fallback={<IconCopy size={13} />}><IconCheck size={13} /></Show>
              </button>
            </div>
          </Show>
        </div>
      </div>
    }>
      <div class="ht-editor" data-editing>
        <ImageAttachmentStrip images={attachments.images()} onRemove={attachments.remove} />
        <textarea aria-label="编辑消息" value={draft()} rows={Math.min(9, Math.max(2, draft().split("\n").length))}
          disabled={sending()} onPaste={attachments.onPaste} onInput={e => setDraft(e.currentTarget.value)}
          onKeyDown={e => {
            if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); void send(); }
            if (e.key === "Escape" && !sending()) setEditing(false);
          }}
          ref={el => queueMicrotask(() => { if (el.isConnected) { el.focus(); el.setSelectionRange(el.value.length, el.value.length); } })} />
        <div class="ht-editor-actions">
          <button type="button" title="添加附件" aria-label="添加附件" disabled={sending()}
            onClick={() => void attachments.pickFiles().catch(error => setError(String(error)))}><IconPaperclip size={16} /></button>
          <span>发送后将从此处重新开始会话</span>
          <button type="button" class="btn secondary small" disabled={sending()} onClick={() => setEditing(false)}>取消</button>
          <button type="button" class="btn primary small" disabled={sending() || !canEdit() || (!draft().trim() && !attachments.images().length)} onClick={() => void send()}>发送</button>
        </div>
      </div>
    </Show>
    <Show when={error()}><div class="ht-error" role="alert">{error()}</div></Show>
  </div>
  }>{notice => <div class="ht-system" data-level="background" data-item-id={props.item.id}>{notice()}</div>}</Show>;
}

// Only two wrapped lines are visible. Drop old text in blocks so wrapping stays
// stable between appends. The title and the expanded thought keep the full text.
function previewTail(line: string): string {
  const block = 512;
  let start = (Math.floor(line.length / block) - 2) * block;
  if (start <= 0) return line;
  if (/[\uDC00-\uDFFF]/.test(line[start])) start--;
  return line.slice(start);
}

function HtmlProcess(props: DetailProps & { items: Item[]; live: boolean; pendingAssistantId?: number }) {
  // Key by primitive IDs, not processSegments' freshly allocated objects. New deltas retain DOM/focus/scroll.
  const segments = createMemo(() => new Map(processSegments(props.items).map(segment => [segment.id, segment])));
  const ids = createMemo(() => [...segments().keys()]);
  return <For each={ids()}>{id => {
    const segment = () => segments().get(id);
    const items = () => {
      const current = segment();
      return current?.type === "process" ? current.items : undefined;
    };
    const live = () => props.live && id === ids().at(-1);
    const mobileThought = () => isMobileViewport() && items()?.some(item => item.type === "thought");
    const key = () => `process-${id}`;
    const expanded = () => isExpanded(key(), false, props.threadId);
    const lines = createMemo(() => {
      const current = items();
      if (!current) return [];
      if (live()) return processLiveLines(current);
      if (mobileThought() && current.every(item => item.type === "thought")) return ["思考过程"];
      return [(mobileThought() ? "思考过程 · " : "") + processSummary(current)];
    });
    return <Show when={segment()?.type === "process"} fallback={
      <Show when={segment()?.type === "item"}>
        <HtmlItem item={(segment() as Extract<ProcessSegment, { type: "item" }>).item} active={props.live && id === props.items.at(-1)?.id}
          holdPrintedTail={id === props.pendingAssistantId} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={props.onFileMenu} />
      </Show>
    }>
      <div class="ht-process-segment">
        <button type="button" class="ht-fold ht-process-fold" aria-expanded={expanded() ? "true" : "false"}
          onClick={() => { props.onBrowseDetail?.(); toggleExpanded(key(), undefined, props.threadId); }}>
          <Show when={live() && !(mobileThought() && expanded())} fallback={
            <span class="ht-process-line"><span title={lines()[0]}>{live() ? "思考过程" : lines()[0]}</span><IconChevron size={12} open={expanded()} /></span>
          }>
            <Show when={mobileThought()}><span class="ht-progress-label">思考过程</span></Show>
            {/* At most two source lines suffice: wrap natively, bottom-align and clip to the last two visual lines.
                Keep the chevron out of line measurement, like Canvas's width-40 text + trailing icon. */}
            <span class="ht-live-preview" title={lines().join("\n")}>
              <span class="ht-live-lines"><For keyed={false} each={lines()}>{(line, index) => <span class="ht-live-line">{previewTail(line())}
                <Show when={index === lines().length - 1}><span class="ht-live-chevron"><IconChevron size={12} open={expanded()} /></span></Show>
              </span>}</For></span>
            </span>
          </Show>
        </button>
        <Show when={expanded()}>
          <div class="ht-process-items"><HtmlItems items={items() ?? []} live={live()} autoOpenThought={mobileThought()} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={props.onFileMenu} /></div>
        </Show>
      </div>
    </Show>;
  }}</For>;
}

function AdvisorReply(props: {card: AdvisorCard}) {
  return <section class="ht-assistant ht-advisor-reply" data-item-id={props.card.ids[0]}>
    <strong>{props.card.title}</strong>
    <Show when={props.card.lead}>{lead => <p>{lead()}</p>}</Show>
    <For each={props.card.sections}>{part => <div><strong>{part.title}</strong>
      <ul><For each={part.lines}>{line => <li>{line}</li>}</For></ul></div>}</For>
    <details><summary>原始 JSON</summary><pre>{props.card.raw}</pre></details>
  </section>;
}
function HtmlItems(props: DetailProps & { advisor?: AdvisorCard; items: Item[]; live?: boolean; autoOpenThought?: boolean }) {
  // Key by ID, with a separate accessor per row: a streaming sibling must not invalidate every tool icon.
  return <For each={props.items} keyed={item => item.id}>{item => <Show when={props.advisor?.ids.includes(item().id)}
    fallback={<HtmlItem item={item()}
    active={!!props.live && item().type === "thought" && item().id === props.items.at(-1)?.id}
    autoOpenThought={props.autoOpenThought}
    threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={props.onFileMenu} />}>
    <Show when={props.advisor && props.advisor.ids[0]===item().id && props.advisor}>{card => <AdvisorReply card={card()} />}</Show>
  </Show>}</For>;
}

function systemNoticeKind(item: Item, text: string): "quota" | "notice" | undefined {
  if (item.type !== "system") return undefined;
  const lower = text.toLowerCase();
  if (
    lower.includes("usage limit") ||
    lower.includes("resource_exhausted") ||
    lower.includes("credits balance") ||
    lower.includes("quota") ||
    text.includes("配额")
  ) {
    return "quota";
  }
  if (text.trimStart().startsWith("⚠") || text.includes("通告")) {
    return "notice";
  }
  return undefined;
}

function HtmlItem(props: DetailProps & { item: Item; active: boolean; autoOpenThought?: boolean; holdPrintedTail?: boolean }) {
  const text = () => "text" in props.item ? props.item.text : "";
  const noticeKind = () => systemNoticeKind(props.item, text());
  const printed = createMemo(() => printedToolProjection(props.item));
  const pendingPrinted = createMemo(() => props.holdPrintedTail
    ? streamingPrintedToolPrefix(props.item) : undefined);
  const assistantText = () => printed()?.prefix ?? pendingPrinted() ?? text();

  const printedKey = () => `printed-tool-${props.item.id}`;
  const printedOpen = () => isExpanded(printedKey(), false, props.threadId);
  const thoughtKey = () => `thought-${props.item.id}`;
  const thoughtOpen = () => isExpanded(thoughtKey(), !!props.autoOpenThought && props.active, props.threadId);
  const printedThought = createMemo(() => thoughtPrintedProjection(props.item, props.active));
  const printedThoughtKey = () => `printed-thought-${props.item.id}`;
  const printedThoughtOpen = () => isExpanded(printedThoughtKey(), false, props.threadId);
  return <Switch>
    <Match when={props.item.type === "assistant" && !!text().trim() && text().trim() !== "None"}>
      <div class={["ht-assistant", { "ht-large-markdown": text().length > 32_768 }]} data-item-id={props.item.id}>
        <Markdown text={assistantText()} markFiles live={props.active && !printed()} virtual />
        <Show when={pendingPrinted() !== undefined && !printed()}>
          <span class="ht-printed-tool-pending" role="status">整理回复中…</span>
        </Show>
        <Show when={printed()}>
          {projection => <>
            <div class="ht-printed-tool">
              <button type="button" class="ht-fold ht-printed-tool-toggle" aria-expanded={printedOpen() ? "true" : "false"}
                onClick={() => { props.onBrowseDetail?.(); toggleExpanded(printedKey(), !printedOpen(), props.threadId); }}>
                <IconChevron size={12} open={printedOpen()} />
                <span>{projection().recordCount === 0 && projection().thinking ? "上游思考格式 · 原文"
                  : projection().recordCount ? projection().recordCount + " 条模型打印的调用文本 · 未执行"
                    : "模型生成的调用文字 · 未执行"}</span>
                <Show when={projection().recoveryRequested}><small>已请求恢复</small></Show>
                <span class="ht-printed-tool-action">{printedOpen() ? "收起原文" : "查看原文"}</span>
              </button>
              <Show when={printedOpen()}><pre class="ht-printed-tool-raw">{projection().raw}</pre></Show>
            </div>
          </>}
        </Show>
      </div>
    </Match>
    <Match when={props.item.type === "thought" && !!text().trim() && text().trim() !== "None"}>
      <div class="ht-thought" data-item-id={props.item.id}>
        <Show when={text() !== "思考中…"} fallback={<div class="ht-thinking" role="status">● 思考中…</div>}>
          <button type="button" class="ht-fold ht-thought-fold" aria-expanded={thoughtOpen() ? "true" : "false"}
            onClick={() => { props.onBrowseDetail?.(); toggleExpanded(thoughtKey(), !thoughtOpen(), props.threadId); }}>
            <IconChevron size={12} open={thoughtOpen()} /><span>思考过程</span>
          </button>
          <Show when={thoughtOpen()}>
            <div class={["ht-thought-body", { "ht-large-markdown": text().length > 32_768 }]}>
              <Markdown text={printedThought()?.visible ?? text()} markFiles live={props.active} virtual />
              <Show when={!!printedThought()?.count}>
                <div class="ht-printed-thought ht-printed-tool">
                  <button type="button" class="ht-fold ht-printed-tool-toggle"
                    aria-expanded={printedThoughtOpen() ? "true" : "false"}
                    onClick={() => { props.onBrowseDetail?.(); toggleExpanded(printedThoughtKey(), !printedThoughtOpen(), props.threadId); }}>
                    <IconChevron size={12} open={printedThoughtOpen()} />
                    <span>{printedThought()?.count ?? 0} 条模型调用文字 · 非执行记录</span>
                    <span class="ht-printed-tool-action">{printedThoughtOpen() ? "收起原文" : "查看原文"}</span>
                  </button>
                  <Show when={printedThoughtOpen()}><pre class="ht-printed-tool-raw">{printedThought()?.raw ?? ""}</pre></Show>
                </div>
              </Show>
              <Show when={printedThought()?.pending && !printedThought()?.visible.trim() && !printedThought()?.count}>
                <span class="ht-printed-tool-pending" role="status">思考中…</span>
              </Show>
            </div>
          </Show>
        </Show>
      </div>
    </Match>
    <Match when={props.item.type === "tool"}>
      <HtmlTool item={props.item as ToolItem} active={props.active} threadId={props.threadId} onBrowseDetail={props.onBrowseDetail} onFileMenu={props.onFileMenu} />
    </Match>
    <Match when={props.item.type === "system" && text().startsWith("模型切换：")}>
      <div class="ht-model-switch" data-item-id={props.item.id} title={text()}>↪ {text().split(" → ").at(-1)!.split("/").at(-1)}</div>
    </Match>
    <Match when={props.item.type === "system"}>
      <div class="ht-system-space" data-item-id={props.item.id}>
        <div
          class="ht-system"
          data-level={props.item.type === "system" ? props.item.level : ""}
          data-kind={noticeKind()}
        >
          <Show when={noticeKind() === "quota"}>
            <span class="ht-system-badge ht-system-badge-quota">配额受限</span>
          </Show>
          <Show when={noticeKind() === "notice"}>
            <span class="ht-system-badge ht-system-badge-notice">运行通告</span>
          </Show>
          <span>{text()}</span>
        </div>
      </div>
    </Match>
  </Switch>;
}

function rawPreview(value: unknown): string {
  if (value == null) return "";
  try { return stripAnsi(typeof value === "string" ? value : JSON.stringify(value, null, 2)).trim().slice(0, 300); }
  catch { return ""; }
}

function contentText(content: ToolContent): string {
  if (content.type !== "content") return "";
  const inner = content.content as { type?: string; text?: string } | undefined;
  return inner?.type === "text" && typeof inner.text === "string" ? toolDisplayText(inner.text) : "";
}

function HtmlTool(props: DetailProps & { item: ToolItem; active: boolean }) {
  const busy = () => props.item.status === "pending" || props.item.status === "in_progress";
  const key = () => `tool-${props.item.id}`;
  const open = () => isExpanded(key(), props.active || busy(), props.threadId);
  const hasBody = () => !!(props.item.content.length || props.item.locations.length || props.item.rawInput !== undefined || props.item.rawOutput !== undefined);
  const title = () => displayToolTitle(stripAnsi(props.item.title || props.item.kind));
  const emptySearch = createMemo(() => emptyRipgrepPresentation(props.item));
  const [now, setNow] = createSignal(Date.now());
  createEffect(busy, active => {
    if (!active) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 100);
    return () => clearInterval(timer);
  });
  const duration = () => {
    const output = props.item.rawOutput;
    const value = output && typeof output === "object" ? (output as Record<string, unknown>).durationMs ?? (output as Record<string, unknown>).duration_ms : undefined;
    const fixed = typeof value === "number" && Number.isFinite(value) && value >= 0;
    const ms = fixed ? value : busy() ? Math.max(0, now() - props.item.ts) : undefined;
    if (ms === undefined || (!fixed && ms < 1000)) return "";
    return ms < 1000 ? `${Math.round(ms)}ms` : ms < 60_000 ? `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)}s` : fmtDuration(ms);
  };
  return <div class="ht-tool" data-item-id={props.item.id} data-status={props.item.status} data-search-empty={emptySearch()}>
    <button type="button" class="ht-tool-line" aria-expanded={hasBody() ? (open() ? "true" : "false") : undefined} aria-disabled={!hasBody() ? "true" : "false"}
      title={title()} onClick={() => { if (hasBody()) { props.onBrowseDetail?.(); toggleExpanded(key(), !open(), props.threadId); } }}>
      <span class="ht-tool-icon">{toolIcon(props.item.kind)}</span>
      <Show when={props.item.parallel}><span class="ht-tool-parallel" title="与其他工具并行调度">并行</span></Show>
      <span class="ht-tool-title">{title()}</span>
      <Show when={busy() || duration()}><span class={["ht-tool-duration", { busy: busy() }]}>{duration()}</span></Show>
      <Show when={busy()}><span class="ht-spinner" role="status" aria-label="进行中" /></Show>
      <Show when={emptySearch()}>{kind => <span class="ht-search-empty" title="rg 返回退出码 1：没有匹配结果；原始回执保留">{ripgrepEmptyLabel(kind())}</span>}</Show>
      <Show when={props.item.status === "failed" && !emptySearch()}><span class="ht-failed" role="img" aria-label="失败" /></Show>
      <Show when={hasBody()}><IconChevron size={12} open={open()} /></Show>
    </button>
    <Show when={hasBody() && open()}>
      <div class="ht-tool-body">
        <Show when={props.item.locations.some(loc => !!loc.path)}>
          <div class="ht-locations"><For each={props.item.locations}>{loc => <Show when={!!loc.path}>
            <button type="button" class="ht-location" title={`在侧栏中打开 ${loc.path}`}
              onClick={() => openWorkspaceFile(loc.path!, loc.line, props.threadId ?? undefined)} onContextMenu={e => props.onFileMenu(e, loc.path!)}>
              {loc.path!.split(/[\\/]/).pop()}{loc.line != null ? `:${loc.line}` : ""}
            </button>
          </Show>}</For></div>
        </Show>
        <For keyed={false} each={props.item.content}>{content => {
          // Content has no IDs; keep its positional DOM/scroll when streaming replaces a content object.
          const diff = () => content() as { path: string; oldText?: string | null; newText: string };
          const text = createMemo(() => contentText(content()));
          const pathLabel = () => {
            const path = String(diff().path).replace(/\\/g, "/");
            const rawCwd =
              props.threadId && props.threadId !== state.currentId
                ? (state.threads?.find((t) => t.id === props.threadId)?.cwd ?? state.cwd)
                : state.cwd;
            const cwd = rawCwd?.replace(/\\/g, "/").replace(/\/$/, "");
            return cwd && path.toLowerCase().startsWith(cwd.toLowerCase() + "/") ? path.slice(cwd.length + 1) : String(diff().path);
          };
          return <Switch>
            <Match when={content().type === "diff"}>
              <div class="ht-diff">
                <button type="button" class="ht-diff-path" title={`在侧栏中打开 ${diff().path}`}
                  onClick={() => openWorkspaceFile(diff().path, undefined, props.threadId ?? undefined)} onContextMenu={e => props.onFileMenu(e, diff().path)}>{pathLabel()}</button>
                <pre class="ht-tool-output" tabindex={0}>{(diff().oldText ?? "").slice(0, 200) + "\n→\n" + diff().newText.slice(0, 200)}</pre>
              </div>
            </Match>
            <Match when={!!text()}><pre class="ht-tool-output" tabindex={0}>{text()}</pre></Match>
          </Switch>;
        }}</For>
        <Show when={!props.item.locations.some(loc => !!loc.path) && !props.item.content.some(content => content.type === "diff" || !!contentText(content))}>
          <Show when={rawPreview(props.item.rawInput) || rawPreview(props.item.rawOutput)}>{preview =>
            <pre class="ht-tool-output ht-raw-output" tabindex={0}>{preview()}</pre>
          }</Show>
        </Show>
      </div>
    </Show>
  </div>;
}
