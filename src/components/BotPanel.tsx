import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { enabledAgentKinds, ensureModelOptions, refreshThreads, state } from "../store";
import { newBrowserUuid as uuid } from "../browserUuid";
import { Portal } from "@solidjs/web";
import { HomeView } from "./HomeView";
import type { SessionInput, SessionProfile } from "../newSession";
import { activateTab } from "../sessionTabsStore";
import { memoryKinds, type Kind, type Memory } from "../bots/memory";

import {
  available, botId, bots, cancel, change, collapsed, createBot, current, directory, localBots, notifyError, panel, removeBot,
  clearRestoredApprovals, restoreApproval, saveBot, select, send, sessionProfile, setBotId, setCollapsed, setPanel, watchBots, watchRemote,
} from "../bots/runtime";
import { ask, clearViewer, loaded, drafts, loadOlder, notice, olderTasks, outdatedHost, remoteSession, unreadLines, waiting } from "../bots/viewer";
import { matching, type memoryPage, type View } from "../bots/exchange";
import { active, phases, selectedTask, sensitive, type Task } from "../bots/conversation";
import { IconChat, IconPlus, IconSend, IconX } from "./icons";
import { PermissionCard } from "./PermissionCard";
import "./BotPanel.css";

export function BotRail() {
  const attention = () => bots().some(b => b.tasks.some(t =>
    t.phase === "waiting" || (t.attention && t.attention !== "已排队") || state.permissions.some(p => p.threadId === t.id)));
  return <Show when={available()} fallback={
    <Show when={outdatedHost()}>
      <button class="rail-btn" aria-label="个人 Bot" title="目标机版本较旧"
        onClick={() => notifyError("请升级目标机 Nova，再从版本提示另开网页创建 Bot。")}><IconChat size={18} /></button>
    </Show>
  }>
    <div class="sidebar-rail-group bot-rail">
      <button class={["rail-btn", { active: panel() }]} aria-label="个人 Bot" title="个人 Bot"
        onClick={() => select(botId() || bots()[0]?.id || "")}>
        <IconChat size={18} />
        <Show when={attention()}><span class="sidebar-rail-dot" /></Show>
      </button>
      <For each={bots().slice(0, 5)}>{bot =>
        <button class={["rail-btn", { active: panel() && botId() === bot.id }]} title={bot.name}
          aria-label={"选择 " + bot.name} onClick={() => select(bot.id)}>{Array.from(bot.name)[0]}</button>
      }</For>
    </div>
  </Show>;
}

// This label follows live Settings. The native Host resolves and checks
// the actual selection independently before each request.
function currentScene() {
  if (state.settings?.simpleMode) return state.modelOptions.lyra?.serverSceneModels?.lightweight || "由中转站管理";
  return state.settings?.lyraEnabled && state.settings.sceneModels?.lightweight?.find(
    t => t.agentKind === "lyra" && t.model?.trim())?.model || "待配置";
}

function SessionChoice(props: {
  label: string;
  profile: SessionProfile;
  input?: SessionInput;
  change: (profile: SessionProfile, input: SessionInput) => void;
}) {
  const [open, setOpen] = createSignal(false);
  const name = () => {
    const id = props.profile.terminalMenuId;
    if (id === undefined) return props.profile.model || "配置工作会话";
    return state.settings?.terminalMenuItems.find(m => m.id === id)?.name || "终端已移除";
  };
  return <>
    <button class="bot-session-choice" aria-label={props.label} title={props.label + " · " + name()} onClick={() => setOpen(true)}>
      {props.label} · {name()}{props.input?.images.length ? " · 附件 " + props.input.images.length : ""}
    </button>
    <Show when={open()}>
      <Portal>
        <div class="session-profile-overlay" role="dialog" aria-label={props.label} onKeyDown={e => e.stopPropagation()}>
          <HomeView editor={{
            profile: props.profile, input: props.input, close: () => setOpen(false),
            save: (profile, input) => { props.change(profile, input); setOpen(false); },
          }} />
        </div>
      </Portal>
    </Show>
  </>;
}

function Settings(props: { bot?: View; close: () => void }) {
  const id = props.bot?.id, revision = props.bot?.revision;
  const [name, setName] = createSignal(props.bot?.name ?? "");
  // An empty desktop may receive its first Bot from a paired phone.
  // Show it immediately unless this window is filling in a different name.
  createEffect(() => !id && !botId() && !name().trim() && directory()[0]?.id,
    first => { if (first) select(first); });
  const request = uuid();
  const session = remoteSession();
  const [profile, setProfile] = createSignal<SessionProfile>();
  const [auto, setAuto] = createSignal(props.bot?.remember ?? true);
  const [confirm, setConfirm] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const ready = () => !!name().trim();
  const close = () => {
    if (!botId() && directory().length) select(directory()[0].id);
    props.close();
  };
  const save = async () => {
    if (saving() || !ready() || session !== remoteSession()) return;
    setSaving(true);
    try {
      if (id) await saveBot({ name: name().trim(), remember: auto(), profile: profile() }, id, revision!);
      else await createBot(name().trim(), request);
      props.close();
    } catch (e) { notifyError(e); } finally { setSaving(false); }
  };
  return <div class="bot-form">
    <h3>{id ? "管理 Bot" : "创建个人 Bot"}</h3>
    <label>名称<input aria-label="Bot 名称" maxlength={30} value={name()} onInput={e => setName(e.currentTarget.value)} /></label>
    <Show when={props.bot}>{bot => <>
      <SessionChoice label="默认新建会话" profile={profile() ?? sessionProfile(bot())} change={p => setProfile(p)} />
      <label class="bot-check"><input type="checkbox" checked={auto()} onChange={e => setAuto(e.currentTarget.checked)} />记住我明确给出的称呼、语言和偏好</label>
    </>}</Show>
    <p>对话使用{localBots() ? "本机" : "目标机"}的轻量化场景模型。聊天和记忆保存在该设备，相关记忆会随对话发送给模型。</p>
    <Show when={!id}><p>默认记住你明确给出的称呼、语言和偏好，可在管理中关闭。需要执行工作时再配置会话。</p></Show>
    <div class="bot-row">
      <button class="bot-primary" disabled={saving() || !ready()} onClick={() => void save()}>{id ? "保存" : "创建"}</button>
      <Show when={directory().length}><button onClick={close}>返回</button></Show>
      <Show when={id}><button onClick={() => setConfirm(true)}>删除 Bot</button></Show>
    </div>
    <Show when={confirm()}>
      <p>永久删除此 Bot 的聊天、记忆和工作列表，保留 Nova 工作会话。</p>
      <div class="bot-row">
        <button onClick={() => void removeBot(id!, revision!).then(props.close).catch(notifyError)}>确认删除</button>
        <button onClick={() => setConfirm(false)}>取消</button>
      </div>
    </Show>
  </div>;
}

function MemoryPanel(props: { bot: View; close: () => void }) {
  const owner = props.bot.id;
  const [key, setKey] = createSignal("");
  const [value, setValue] = createSignal("");
  const [scope, setScope] = createSignal("");
  const [kind, setKind] = createSignal<Kind>("fact");
  const [until, setUntil] = createSignal("");
  const [editing, setEditing] = createSignal<Memory>();
  const [filter, setFilter] = createSignal("");
  const [limit, setLimit] = createSignal(20);
  const [now, setNow] = createSignal(Date.now());
  const timer = window.setInterval(() => setNow(Date.now()), 30000);
  onCleanup(() => clearInterval(timer));
  const [offset, setOffset] = createSignal(0);
  const [page, setPage] = createSignal<ReturnType<typeof memoryPage>>();
  createEffect(() => localBots() ? null : [props.bot.revision, filter(), offset(), now()] as const, query => {
    if (!query) return;
    const [revision, search, from] = query;
    let active = true;
    const delay = window.setTimeout(() => {
      void ask<ReturnType<typeof memoryPage>>({kind: "memory", id: owner, revision, search, offset: from})
        .then(result => { if (active) setPage(result); })
        .catch(e => { if (active) notifyError(e); });
    }, search ? 180 : 0);
    return () => { active = false; clearTimeout(delay); setPage(undefined); };
  });
  const matches = () => localBots()
    ? matching(bots().find(b => b.id === owner)!, filter(), now()) : page()?.items ?? [];
  const reset = () => { setKey(""); setValue(""); setKind("fact"); setScope(""); setUntil(""); setEditing(undefined); };
  const localTime = (time: number) => new Date(time - new Date(time).getTimezoneOffset() * 60000).toISOString().slice(0, 16);
  const load = (m: Memory) => {
    setKey(m.key); setValue(m.value); setKind(m.kind); setScope(m.scope); setEditing(m);
    setUntil(m.expiresAt ? localTime(m.expiresAt) : "");
  };
  const save = () => {
    const k = key(), v = value();
    const options = {
      kind: kind(), scope: scope(), expiresAt: until() ? new Date(until()).getTime() : undefined,
      expectedVersion: editing()?.version,
    };
    void change(owner, {kind: "remember", key: k, value: v, options}).then(reset).catch(notifyError);
  };
  return <div class="bot-form">
    <div class="bot-row"><h3>私人记忆</h3><button onClick={props.close}>返回聊天</button></div>
    <p>仅供此 Bot 按需回忆，不会授权执行。可直接说「记住 时区：上海」或「忘记 时区」。更正和删除不改写已发送的聊天。</p>
    <div class="bot-row">
      <select aria-label="记忆类型" value={kind()} onChange={e => setKind(e.currentTarget.value as Kind)}>
        <For each={Object.keys(memoryKinds) as Kind[]}>{k => <option selected={kind() === k} value={k}>{memoryKinds[k]}</option>}</For>
      </select>
      <input aria-label="记忆范围" placeholder="范围（可选）" disabled={!!editing()} value={scope()} maxlength={32} onInput={e => setScope(e.currentTarget.value)} />
    </div>
    <input placeholder="记忆主题" aria-label="记忆主题" disabled={!!editing()} value={key()} maxlength={32} onInput={e => setKey(e.currentTarget.value)} />
    <textarea aria-label="记忆内容" placeholder="内容" value={value()} maxlength={180} onInput={e => setValue(e.currentTarget.value)} />
    <label>到期时间（留空长期保留）<input aria-label="记忆到期时间" type="datetime-local" value={until()} onInput={e => setUntil(e.currentTarget.value)} /></label>
    <div class="bot-row"><button class="bot-primary" disabled={!key() || !value()} onClick={save}>保存记忆</button>
      <button onClick={reset}>{editing() ? "取消编辑" : "清空"}</button></div>
    <input aria-label="查找记忆" placeholder="搜索主题、内容、范围或类型" value={filter()} onInput={e => { setFilter(e.currentTarget.value); setLimit(20); setOffset(0); }} />
    <For each={matches().slice(0, limit())} fallback={<p>没有匹配的记忆</p>}>{m =>
      <section>
        <small>{memoryKinds[m.kind]} · {m.scope || "通用"}{m.expiresAt ? " · 到期 " + new Date(m.expiresAt).toLocaleString() : ""}</small>
        <div><strong>{m.key}</strong></div><p>{m.value}</p>
        <small>{m.updatedAt ? new Date(m.updatedAt).toLocaleString() : "旧版记录"}</small>
        <div class="bot-row">
          <small title={props.bot.lines.find(l => l.id === m.source)?.text}>{m.source === "manual" ? "手动维护" : "来自你的消息"}</small>
          <button onClick={() => load(m)}>编辑</button>
          <button onClick={() => { void change(owner, {kind: "forget", key: m.key, scope: m.scope, version: m.version}).then(reset).catch(notifyError); }}>删除</button>
        </div>
      </section>
    }</For>
    <Show when={offset()}><button onClick={() => setOffset(n => n - 20)}>上一页</button></Show>
    <Show when={page()?.more}><button onClick={() => setOffset(n => n + 20)}>下一页</button></Show>
    <Show when={matches().length > limit()}><button onClick={() => setLimit(n => n + 20)}>显示更多</button></Show>
  </div>;
}

const requestedModel = (t: Task) => [t.sessionName, t.target.model || (t.terminal ? "终端默认" : ""), t.target.reasoningEffort].filter(Boolean).join(" · ");
const scrollPositions = new Map<string, number>();
function Conversation(props: { bot: View }) {
  const id = props.bot.id;
  const draftKey = "nova.bot.draft." + id;
  const requestKey = "nova.bot.request." + id;
  const desktop = localBots();
  const session = remoteSession();
  let requestId = (desktop ? localStorage.getItem(requestKey) : drafts.get(id)?.request) ?? uuid();
  // A reload can race the response after the request was already committed.
  if (props.bot.lines.some(l => l.id === requestId)) {
    if (desktop) {
      localStorage.removeItem(draftKey);
      localStorage.removeItem(requestKey);
    } else drafts.delete(id);
    requestId = uuid();
  }
  const [draft, setDraft] = createSignal((desktop ? localStorage.getItem(draftKey) : drafts.get(id)?.text) ?? "");
  const [override, setOverride] = createSignal<SessionProfile>();
  const [attachments, setAttachments] = createSignal<SessionInput["images"]>([]);
  const [submitting, setSubmitting] = createSignal(false);
  const [sendError, setSendError] = createSignal("");
  const update = (v: string) => {
    if (draft() !== v) requestId = uuid();
    setDraft(v);
    if (!desktop) {
      if (!session || session !== remoteSession()) return;
      if (v && !sensitive(v)) drafts.set(id, { request: requestId, text: v });
      else drafts.delete(id);
      return;
    }
    if (v) localStorage.setItem(requestKey, requestId);
    else localStorage.removeItem(requestKey);
    if (v && !sensitive(v)) localStorage.setItem(draftKey, v);
    else localStorage.removeItem(draftKey);
  };
  const workDraft = () => {
    if (draft() || !props.bot.lines.at(-1)?.configureWork) return draft();
    const original = props.bot.lines.at(-2);
    return original?.role === "user" ? original.text : "";
  };
  const submit = async () => {
    const input = draft(), model = override(), key = requestId;
    if (submitting() || props.bot.pending || !input.trim()) return;
    setSubmitting(true);
    setSendError("");
    try {
      if (await send(id, input, model, key, attachments())) {
        if (requestId === key && draft() === input && session === remoteSession()) update("");
        if (override() === model) { setOverride(undefined); setAttachments([]); }
      }
    } catch (e) {
      if (session === remoteSession()) setSendError(e instanceof Error ? e.message : String(e));
    } finally { setSubmitting(false); }
  };
  const choose = async (task: Task, open = true) => {
    if (props.bot.selected !== task.id) await change(id, {kind: "select", task: task.id});
    if (waiting().includes(task.id)) await restoreApproval(id, task.id);
    if (!open || !task.linked || !available() || session !== remoteSession()) return;
    if (!state.threads.some(t => t.id === task.id)) await refreshThreads();
    if (!state.threads.some(t => t.id === task.id)) throw Error("工作会话不存在或已被清理");
    if (session !== remoteSession() || !available()) return;
    await activateTab(task.id, { exactThread: true });
    if (matchMedia("(max-width: 1119px)").matches) setCollapsed(true);
  };
  let history!: HTMLDivElement;
  let stick = !scrollPositions.has(id);
  onSettled(() => { history.scrollTop = scrollPositions.get(id) ?? history.scrollHeight; });
  onCleanup(() => { if (stick) scrollPositions.delete(id); else scrollPositions.set(id, history.scrollTop); });
  createEffect(() => props.bot.lines.length, () => {
    if (stick) requestAnimationFrame(() => { if (history?.isConnected && stick) history.scrollTop = history.scrollHeight; });
  });
  const [visible, setVisible] = createSignal(80);
  const older = async () => {
    const before = history.scrollHeight;
    if (unreadLines() && visible() >= props.bot.lines.length) await loadOlder("history");
    setVisible(n => n + 80);
    requestAnimationFrame(() => { history.scrollTop += history.scrollHeight - before; });
  };
  const requests = () => state.permissions.filter(p => props.bot.tasks.some(t => t.id === p.threadId && active(t)));
  return <>
    <Show when={props.bot.tasks.length > 0}>
      <details class="bot-tasks" open>
        <summary>工作 · {props.bot.tasks.length}</summary>
        <For each={[...props.bot.tasks].reverse()}>{task =>
          <div class={["bot-row", { "bot-selected": task.id === props.bot.selected }]}>
            <button class="bot-work" title={task.title + "\n请求 · " + requestedModel(task) + "\n执行器确认 · " + (task.confirmed || "尚未确认")} onClick={() => void choose(task).catch(notifyError)}>{task.title}</button>
            <small>{waiting().includes(task.id) || requests().some(p => p.threadId === task.id) ? "待确认" : task.attention || phases[task.phase]}</small>
            <Show when={task.phase === "running" || task.phase === "waiting"}>
              <button onClick={() => void cancel(id, task.id).catch(notifyError)}>取消</button>
            </Show>
          </div>
        }</For>
        <Show when={olderTasks()}><button onClick={() => void loadOlder("tasks").catch(notifyError)}>更早的工作</button></Show>
      </details>
    </Show>
    <div class="bot-history" role="log" ref={history} onScroll={() => {
      if (history.clientHeight) stick = history.scrollHeight - history.scrollTop - history.clientHeight < 36;
    }}>
      <Show when={!props.bot.lines.length}>
        <div class="bot-empty"><IconChat size={24} /><h3>和 {props.bot.name} 聊聊</h3><p>讨论和提问留在这里。需要动手时，直接告诉我交付目标，我会另开工作会话。</p></div>
      </Show>
      <Show when={props.bot.lines.length > visible() || unreadLines()}><button onClick={() => void older().catch(notifyError)}>显示更早的消息</button></Show>
      <For each={props.bot.lines.slice(-visible())}>{l =>
        <article class={"bot-" + l.role} title={l.chatModel ? "该轮轻量化模型 · " + l.chatModel : undefined}>
          {l.text}
          <Show when={props.bot.tasks.find(t => t.id === l.task && t.linked)}>{task =>
            <button class="bot-link" onClick={() => void choose(task()).catch(notifyError)}>打开工作会话 ↗</button>
          }</Show>
        </article>
      }</For>
      <Show when={props.bot.pending}><small>正在回复…</small></Show>
    </div>
    <div class="bot-requests">
      <For each={props.bot.tasks.filter(t => t.linked && waiting().includes(t.id) && !requests().some(p => p.threadId === t.id))}>{t =>
        <button onClick={() => void choose(t).catch(notifyError)}>去工作会话审批 ↗</button>
      }</For>
      <For each={requests()}>{p =>
        <Show when={p.questions?.length} fallback={<button disabled={!props.bot.tasks.find(t => t.id === p.threadId)?.linked} onClick={() => void choose(props.bot.tasks.find(t => t.id === p.threadId)!).catch(notifyError)}>去工作会话审批 ↗</button>}>
          <PermissionCard req={p} />
        </Show>
      }</For>
    </div>
    <div class="bot-composer">
      <Show when={sendError()}><small class="bot-model" role="alert">{sendError()}</small></Show>
      <Show when={selectedTask(props.bot)}>{t =>
        <div class="bot-row"><small>当前工作 · {t().title}</small>
          <button onClick={() => void change(id, {kind: "select"}).catch(notifyError)}>取消选中</button></div>
      }</Show>
      <Show when={selectedTask(props.bot)}>{t =>
        <small class="bot-model">请求 · {requestedModel(t())}　执行器确认 · {t().confirmed || "尚未确认"}</small>
      }</Show>
      <textarea aria-label="Bot 消息" value={draft()} rows={3} maxlength={12000} placeholder="给 Bot 发消息…"
        onInput={e => update(e.currentTarget.value)}
        onKeyDown={e => {
          if (e.key === "Enter" && !e.isComposing && !e.shiftKey) {
            e.preventDefault(); e.stopPropagation();
            if (!e.repeat) void submit();
          }
        }} />
      <div class="bot-row">
        <SessionChoice label="本次新建会话" profile={override() ?? sessionProfile(props.bot)}
          input={{ text: workDraft(), images: attachments() }}
          change={(p, input) => { setOverride(p); update(input.text); setAttachments(input.images); }} />
        <Show when={override()}><button aria-label="恢复默认会话配置" onClick={() => { setOverride(undefined); setAttachments([]); }}>重置</button></Show>
        <button class="bot-primary" aria-label="发送给 Bot" disabled={!draft().trim() || submitting() || !!props.bot.pending} onClick={() => void submit()}><IconSend size={15} /></button>
      </div>
    </div>
  </>;
}

export function BotPanel() {
  const [view, setView] = createSignal<"chat" | "new" | "settings" | "memory">("chat");
  const owner = createMemo(localBots);
  const sessionId = createMemo(remoteSession);
  createEffect(owner, local => local ? watchBots() : undefined);
  createEffect(sessionId, session => {
    if (!session) return;
    const clear = () => {
      setPanel(false); setBotId(""); clearViewer(true); clearRestoredApprovals(); scrollPositions.clear();
    };
    window.addEventListener("pagehide", clear);
    return () => {
      window.removeEventListener("pagehide", clear);
      if (panel()) notifyError("Bot 连接已结束，请重新连接目标机后打开 Bot 并核对列表。");
      clear();
    };
  });
  createEffect(() => panel() && sessionId(), active => active ? watchRemote() : undefined);
  createEffect(() => [botId(), panel()] as const, () => { setView("chat"); });
  createEffect(() => panel() && available() ? enabledAgentKinds() : [], kinds => {
    for (const k of kinds) void ensureModelOptions(k);
  });
  return <Show when={available() && panel()}>
    <aside class={["bot-panel", { "bot-collapsed": collapsed() }]} aria-label="个人 Bot 聊天">
      <header class="bot-row">
        <select aria-label="选择 Bot" value={botId()} onChange={e => select(e.currentTarget.value)}>
          <For each={directory()}>{bot => <option value={bot.id} selected={bot.id === botId()}>{bot.name}</option>}</For>
        </select>
        <button aria-label="创建 Bot" title="创建 Bot" onClick={() => setView("new")}><IconPlus size={16} /></button>
        <button class="bot-back" onClick={() => setCollapsed(true)}>工作区</button>
        <button title="退出 Bot 模式" aria-label="退出 Bot 模式" onClick={() => setPanel(false)}><IconX size={16} /></button>
      </header>
      <Show when={notice()}><p role="alert">{notice()}</p></Show>
      <Show when={current()?.id} keyed fallback={
        <Show when={localBots() || (loaded() && !botId() && !directory().length && !notice())} fallback={<p>正在读取目标机 Bot…</p>}>
          <Settings close={() => setView("chat")} />
        </Show>
      }>
        {id => <>
          <div class="bot-row bot-nav">
            <button onClick={() => setView("chat")}>聊天</button>
            <button onClick={() => setView("memory")}>记忆</button>
            <button onClick={() => setView("settings")}>管理</button>
            <small title={"当前轻量化场景 · " + currentScene()}>轻量化 · {currentScene()}</small>
          </div>
          <Show when={view() === "new"}><Settings close={() => setView("chat")} /></Show>
          <Show when={view() === "settings"}><Settings bot={current()} close={() => setView("chat")} /></Show>
          <Show when={view() === "memory"}><MemoryPanel bot={current()!} close={() => setView("chat")} /></Show>
          <div class="bot-conversation" hidden={view() !== "chat"} data-bot={id}><Conversation bot={current()!} /></div>
        </>}
      </Show>
    </aside>
  </Show>;
}
