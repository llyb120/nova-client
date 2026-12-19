import { createEffect, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { enabledAgentKinds, ensureModelOptions, modelChoices, refreshThreads, state } from "../store";
import { newBrowserUuid as uuid } from "../browserUuid";
import { acpVariants } from "../modelEfforts";
import { activateTab } from "../sessionTabsStore";
import { memoryKinds, type Kind, type Memory } from "../bots/memory";
import type { WorkTarget } from "../bots/conversation";
import {
  botId, bots, cancel, collapsed, current, edit, localBots, notifyError, panel, removeBot,
  saveBot, select, send, setCollapsed, setPanel, watchBots,
} from "../bots/runtime";
import { active, forget, phases, remember, selectedTask, sensitive, type Bot, type Task } from "../bots/conversation";
import { IconChat, IconPlus, IconSend, IconX } from "./icons";
import { PermissionCard } from "./PermissionCard";
import "./BotPanel.css";

export function BotRail() {
  const attention = () => bots().some(b => b.tasks.some(t =>
    t.phase === "waiting" || state.permissions.some(p => p.threadId === t.id)));
  return <Show when={localBots()}>
    <div class="sidebar-rail-group bot-rail">
      <button class={["rail-btn", { active: panel() }]} aria-label="个人 Bot" title="个人 Bot"
        onClick={() => select(current()?.id ?? bots()[0]?.id ?? "")}>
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

const encode = (target: WorkTarget) => target.agentKind + ":" + target.model;
const decode = (value: string): WorkTarget => {
  const [agentKind, ...model] = value.split(":");
  const id = model.join(":");
  const reasoningEffort = agentKind === "antigravity" ? acpVariants(modelChoices(agentKind)).get(id)?.[1] : undefined;
  return { agentKind, model: id, reasoningEffort };
};
const managed = () => state.settings?.simpleMode ? state.modelOptions.lyra?.serverSceneModels?.lightweight : undefined;
const light = () => managed() ?? state.settings?.sceneModels?.lightweight?.find(t => t.agentKind === "lyra")?.model ?? "";

function availableModels(chat = false) {
  return enabledAgentKinds().filter(k => !chat || k === "lyra").flatMap(agentKind =>
    modelChoices(agentKind).filter(c => !!c.value && c._meta?.["nova.ai/botUnavailable"] !== true &&
      (!state.settings?.simpleMode || (agentKind === "lyra" && c.value === managed())))
      .map(c => ({ id: chat ? c.value : encode({ agentKind, model: c.value }), name: agentKind + " · " + c.name })));
}

function ModelSelect(props: { label: string; value: string; change: (v: string) => void; chat?: boolean; placeholder: string }) {
  const options = () => availableModels(props.chat);
  return <select aria-label={props.label} title={props.label} value={props.value} onChange={e => props.change(e.currentTarget.value)}>
    <option value="">{props.placeholder}</option>
    <Show when={props.value && !options().some(o => o.id === props.value)}>
      <option value={props.value} selected disabled>{props.value}（配置不可用）</option>
    </Show>
    <For each={options()}>{o => <option selected={o.id === props.value} value={o.id}>{o.name}</option>}</For>
  </select>;
}

function Settings(props: { bot?: Bot; close: () => void }) {
  const id = props.bot?.id;
  const [name, setName] = createSignal(props.bot?.name ?? "");
  const [model, setModel] = createSignal(props.bot?.model ?? light());
  const [worker, setWorker] = createSignal(props.bot ? encode(props.bot.worker) : (managed() ? "lyra:" + managed() : ""));
  const [cwd, setCwd] = createSignal(props.bot?.cwd ?? "");
  const [auto, setAuto] = createSignal(props.bot?.remember ?? true);
  const [confirm, setConfirm] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const ready = () => name().trim() && availableModels(true).some(o => o.id === model()) &&
    availableModels().some(o => o.id === worker());
  const save = async () => {
    if (saving() || !ready()) return;
    setSaving(true);
    try {
      await saveBot({ name: name().trim(), model: model(), worker: decode(worker()), cwd: cwd(), remember: auto() }, id);
      props.close();
    } catch (e) { notifyError(e); } finally { setSaving(false); }
  };
  return <div class="bot-form">
    <h3>{id ? "管理 Bot" : "创建个人 Bot"}</h3>
    <label>名称<input aria-label="Bot 名称" maxlength={30} value={name()} onInput={e => setName(e.currentTarget.value)} /></label>
    <label>常驻对话 · 建议轻量长上下文
      <ModelSelect label="常驻对话模型" chat value={model()} change={setModel} placeholder="选择对话模型" />
    </label>
    <label>默认工作模型
      <ModelSelect label="默认工作模型" value={worker()} change={setWorker} placeholder="选择工作模型" />
    </label>
    <label>新工作的目录
      <select value={cwd()} aria-label="工作目录" onChange={e => setCwd(e.currentTarget.value)}>
        <option value="">独立临时目录</option>
        <For each={[...new Set([...state.projects.map(p => p.path), cwd()].filter(Boolean))]}>{path =>
          <option selected={path === cwd()} value={path}>{path}</option>
        }</For>
      </select>
    </label>
    <label class="bot-check"><input type="checkbox" checked={auto()} onChange={e => setAuto(e.currentTarget.checked)} />记住我明确给出的称呼、语言和偏好</label>
    <p>聊天和记忆保存在本机。相关记忆会随对话发送给所选模型。明确要求执行时，Bot 将当前消息交给独立工作会话。关闭 Nova 后工作可能中断。</p>
    <div class="bot-row">
      <button class="bot-primary" disabled={saving() || !ready()} onClick={() => void save()}>{id ? "保存" : "创建"}</button>
      <Show when={bots().length}><button onClick={props.close}>返回</button></Show>
      <Show when={id}><button onClick={() => setConfirm(true)}>删除 Bot</button></Show>
    </div>
    <Show when={confirm()}>
      <p>永久删除此 Bot 的聊天、记忆和工作列表，保留 Nova 工作会话。</p>
      <div class="bot-row">
        <button onClick={() => void removeBot(id!).then(props.close).catch(notifyError)}>确认删除</button>
        <button onClick={() => setConfirm(false)}>取消</button>
      </div>
    </Show>
  </div>;
}

function MemoryPanel(props: { bot: Bot; close: () => void }) {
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
  const matches = () => {
    const q = filter().trim().toLowerCase();
    return props.bot.memory.filter(m => (!m.expiresAt || m.expiresAt > now()) &&
      [m.key, m.value, m.scope, memoryKinds[m.kind]].some(s => s.toLowerCase().includes(q)))
      .sort((a, b) => b.version - a.version);
  };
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
    void edit(owner, b => {
      remember(b, k, v, "manual", options);
    }).then(reset).catch(notifyError);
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
    <input aria-label="查找记忆" placeholder="搜索主题、内容、范围或类型" value={filter()} onInput={e => { setFilter(e.currentTarget.value); setLimit(20); }} />
    <For each={matches().slice(0, limit())} fallback={<p>没有匹配的记忆</p>}>{m =>
      <section>
        <small>{memoryKinds[m.kind]} · {m.scope || "通用"}{m.expiresAt ? " · 到期 " + new Date(m.expiresAt).toLocaleString() : ""}</small>
        <div><strong>{m.key}</strong></div><p>{m.value}</p>
        <small>{m.updatedAt ? new Date(m.updatedAt).toLocaleString() : "旧版记录"}</small>
        <div class="bot-row">
          <small title={props.bot.lines.find(l => l.id === m.source)?.text}>{m.source === "manual" ? "手动维护" : "来自你的消息"}</small>
          <button onClick={() => load(m)}>编辑</button>
          <button onClick={() => { void edit(owner, b => forget(b, m.key, m.scope, m.version)).then(reset).catch(notifyError); }}>删除</button>
        </div>
      </section>
    }</For>
    <Show when={matches().length > limit()}><button onClick={() => setLimit(n => n + 20)}>显示更多</button></Show>
  </div>;
}

const requestedModel = (t: Task) => [t.target.model, t.target.reasoningEffort].filter(Boolean).join(" · ");
const scrollPositions = new Map<string, number>();
function Conversation(props: { bot: Bot }) {
  const id = props.bot.id;
  const draftKey = "nova.bot.draft." + id;
  const requestKey = "nova.bot.request." + id;
  let requestId = localStorage.getItem(requestKey) ?? uuid();
  // A reload can race the response after the request was already committed.
  if (props.bot.lines.some(l => l.id === requestId)) {
    localStorage.removeItem(draftKey);
    localStorage.removeItem(requestKey);
    requestId = uuid();
  }
  const [draft, setDraft] = createSignal(localStorage.getItem(draftKey) ?? "");
  const [override, setOverride] = createSignal("");
  const [submitting, setSubmitting] = createSignal(false);
  const update = (v: string) => {
    if (draft() !== v) requestId = uuid();
    setDraft(v);
    if (v) localStorage.setItem(requestKey, requestId);
    else localStorage.removeItem(requestKey);
    if (v && !sensitive(v)) localStorage.setItem(draftKey, v);
    else localStorage.removeItem(draftKey);
  };
  const submit = async () => {
    const input = draft(), model = override(), key = requestId;
    if (submitting() || props.bot.pending || !input.trim()) return;
    setSubmitting(true);
    try {
      if (await send(id, input, model ? decode(model) : undefined, key)) {
        if (localStorage.getItem(requestKey) === key && draft() === input) update("");
        if (override() === model) setOverride("");
      }
    } catch (e) { notifyError(e); } finally { setSubmitting(false); }
  };
  const choose = async (task: Task, open = true) => {
    await edit(id, b => { b.selected = task.id; });
    if (!open || !task.linked || !localBots()) return;
    if (!state.threads.some(t => t.id === task.id)) await refreshThreads();
    if (!state.threads.some(t => t.id === task.id)) throw Error("工作会话不存在或已被清理");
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
  const older = () => {
    const before = history.scrollHeight;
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
            <button class="bot-work" title={task.title + "\n请求 · " + task.target.agentKind + " / " + requestedModel(task) + "\n执行器确认 · " + (task.confirmed || "尚未确认")} onClick={() => void choose(task).catch(notifyError)}>{task.title}</button>
            <small>{requests().some(p => p.threadId === task.id) ? "待确认" : phases[task.phase]}</small>
            <Show when={task.phase === "running" || task.phase === "waiting"}>
              <button onClick={() => void cancel(id, task.id).catch(notifyError)}>取消</button>
            </Show>
          </div>
        }</For>
      </details>
    </Show>
    <div class="bot-history" role="log" ref={history} onScroll={() => {
      if (history.clientHeight) stick = history.scrollHeight - history.scrollTop - history.clientHeight < 36;
    }}>
      <Show when={!props.bot.lines.length}>
        <div class="bot-empty"><IconChat size={24} /><h3>和 {props.bot.name} 聊聊</h3><p>讨论和提问留在这里。需要动手时，直接告诉我交付目标，我会另开工作会话。</p></div>
      </Show>
      <Show when={props.bot.lines.length > visible()}><button onClick={older}>显示更早的消息</button></Show>
      <For each={props.bot.lines.slice(-visible())}>{l =>
        <article class={"bot-" + l.role}>
          {l.text}
          <Show when={props.bot.tasks.find(t => t.id === l.task && t.linked)}>{task =>
            <button class="bot-link" onClick={() => void choose(task()).catch(notifyError)}>打开工作会话 ↗</button>
          }</Show>
        </article>
      }</For>
      <Show when={props.bot.pending}><small>正在回复…</small></Show>
    </div>
    <div class="bot-requests">
      <For each={requests()}>{p =>
        <Show when={p.questions?.length} fallback={<button onClick={() => void choose(props.bot.tasks.find(t => t.id === p.threadId)!).catch(notifyError)}>去工作会话审批 ↗</button>}>
          <PermissionCard req={p} />
        </Show>
      }</For>
    </div>
    <div class="bot-composer">
      <Show when={selectedTask(props.bot)}>{t =>
        <div class="bot-row"><small>当前工作 · {t().title}</small>
          <button onClick={() => void edit(id, b => { delete b.selected; }).catch(notifyError)}>取消选中</button></div>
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
        <ModelSelect label="本次新工作模型" value={override()} change={setOverride} placeholder={"新工作 · " + props.bot.worker.model} />
        <button class="bot-primary" aria-label="发送给 Bot" disabled={!draft().trim() || submitting() || !!props.bot.pending} onClick={() => void submit()}><IconSend size={15} /></button>
      </div>
    </div>
  </>;
}

export function BotPanel() {
  const [view, setView] = createSignal<"chat" | "new" | "settings" | "memory">("chat");
  createEffect(localBots, local => local ? watchBots() : undefined);
  createEffect(() => [botId(), panel()] as const, () => { setView("chat"); });
  createEffect(() => panel() && localBots() ? enabledAgentKinds() : [], kinds => {
    for (const k of kinds) void ensureModelOptions(k);
  });
  return <Show when={localBots() && panel()}>
    <aside class={["bot-panel", { "bot-collapsed": collapsed() }]} aria-label="个人 Bot 聊天">
      <header class="bot-row">
        <select aria-label="选择 Bot" value={botId()} onChange={e => select(e.currentTarget.value)}>
          <For each={bots()}>{bot => <option value={bot.id} selected={bot.id === botId()}>{bot.name}</option>}</For>
        </select>
        <button aria-label="创建 Bot" title="创建 Bot" onClick={() => setView("new")}><IconPlus size={16} /></button>
        <button class="bot-back" onClick={() => setCollapsed(true)}>工作区</button>
        <button title="退出 Bot 模式" aria-label="退出 Bot 模式" onClick={() => setPanel(false)}><IconX size={16} /></button>
      </header>
      <Show when={current()?.id} keyed fallback={<Settings close={() => setView("chat")} />}>
        {id => <>
          <div class="bot-row bot-nav">
            <button onClick={() => setView("chat")}>聊天</button>
            <button onClick={() => setView("memory")}>记忆</button>
            <button onClick={() => setView("settings")}>管理</button>
            <small title={current()!.model}>{current()!.model}</small>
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
