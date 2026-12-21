import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { enabledAgentKinds, ensureModelOptions, modelChoices, refreshThreads, state } from "../store";
import { newBrowserUuid as uuid } from "../browserUuid";
import { Markdown } from "./Markdown";
import type { SessionInput, SessionProfile } from "../newSession";
import { activateTab } from "../sessionTabsStore";
import { memoryKinds, type Kind, type Memory } from "../bots/memory";

import {
  available, botId, bots, change, closeBotPane, collapsed, createBot, creatingPane, directory, getBotLive, getBotView,
  localBots, localDirectoryReady, storedUserLine, localUnread, loadLocalHistory, notifyError, openBotIds, openCreateBotPane, panel, removeBot,
  clearRestoredApprovals, respondBotApproval, restoreApproval, saveBot, select, send, setBotId, setCollapsed,
  setCreatingPane, setPanel, stopBotTurn, sync, toggleBotPane, watchBots, watchRemote,
} from "../bots/runtime";
import { PermissionCard } from "./PermissionCard";
import { ask, clearViewer, detail, indexNotice, loaded, drafts, loadOlder, notice, olderTasks, outdatedHost, pairedBotTarget, readyToWrite, refreshDirectory, retainedTarget, retainTarget, suspendViewer, remoteIndexSession, remoteSession, unreadLines, waiting } from "../bots/viewer";
import { mobileNavOpen } from "../responsive";
import { matching, type memoryPage, type View } from "../bots/exchange";
import { active, phases, sensitive, workMatters, type AskForm, type BotBrainConfig, type BrainMode, type ReplyTarget, type Task } from "../bots/conversation";
import { createImageAttachments, ImageAttachmentStrip } from "./ImageAttachmentStrip";
import { IconChat, IconPaperclip, IconPlus, IconSend, IconStop, IconX } from "./icons";
import "./BotPanel.css";

function botNeedsAttention(id: string) {
  const b = getBotView(id);
  if (!b) return false;
  if (b.brainThreadId && (waiting().includes(b.brainThreadId) || state.permissions.some(p => p.threadId === b.brainThreadId))) {
    return true;
  }
  return b.tasks.some(t =>
    t.phase === "waiting"
    || (t.attention && t.attention !== "已排队")
    || waiting().includes(t.id)
    || state.permissions.some(p => p.threadId === t.id));
}

function botHasRunning(id: string) {
  const b = getBotView(id);
  return !!b?.tasks.some(active);
}

export function BotRail() {
  const attention = () => localBots()
    ? bots().some(b => botNeedsAttention(b.id))
    : (waiting().length > 0 || (!!detail() && botNeedsAttention(detail()!.id)));
  // The desktop rail is always on screen; on a phone refresh when its
  // hamburger drawer opens rather than waiting for the background interval.
  createEffect(mobileNavOpen, open => { if (open) void refreshDirectory(); });
  return <Show when={available()} fallback={
    <Show when={outdatedHost()}>
      <button class="rail-btn" aria-label="个人 Bot" title="目标机版本较旧"
        onClick={() => notifyError("请升级目标机 Nova，再从版本提示另开网页创建 Bot。")}><IconChat size={18} /></button>
    </Show>
  }>
    <div class="sidebar-rail-divider bot-rail-divider" aria-hidden="true" />
    <div class="sidebar-rail-group bot-rail" role="group" aria-label="Bot 快捷入口">
      <Show when={!directory().length && (localBots() ? localDirectoryReady() : loaded() || !remoteIndexSession())}>
      <button class={["rail-btn", { active: panel() && !collapsed() }]} aria-label="个人 Bot" title="个人 Bot"
        onClick={() => {
          if (collapsed()) { setCollapsed(false); return; }
          select(botId() || directory()[0]?.id || "");
        }}>
        <IconChat size={18} />
        <Show when={attention()}><span class="sidebar-rail-dot" /></Show>
      </button>
      </Show>
      <For each={directory()}>{bot =>
        <button
          class={["rail-btn", "bot-rail-avatar", { active: openBotIds().includes(bot.id) && !collapsed() }]}
          title={bot.name + (openBotIds().includes(bot.id) ? "（点击关闭分屏）" : "（点击打开分屏）")}
          aria-label={"选择 " + bot.name}
          onClick={() => toggleBotPane(bot.id)}
        >
          <span>{Array.from(bot.name)[0]}</span>
          <Show when={botNeedsAttention(bot.id)}>
            <span class="sidebar-rail-dot" />
          </Show>
          <Show when={!botNeedsAttention(bot.id) && botHasRunning(bot.id)}>
            <span class="bot-rail-running-dot" />
          </Show>
        </button>
      }</For>
      <Show when={directory().length}>
        <button type="button" class="rail-btn" aria-label="新建个人 Bot" title="新建个人 Bot" onClick={openCreateBotPane}><IconPlus size={16} /></button>
      </Show>
      <Show when={indexNotice()}>
        <button type="button" class="rail-btn" title={indexNotice()} aria-label="重读 Bot 列表"
          onClick={e => { e.stopPropagation(); void refreshDirectory(); }}>↻</button>
      </Show>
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

function shortModelName(raw: string) {
  const s = raw.trim();
  if (!s) return "";
  const noVariant = s.replace(/\/variant\/([^/]+)$/i, (_, v) => ` · ${v}`);
  const slash = noVariant.lastIndexOf("/");
  return slash >= 0 ? noVariant.slice(slash + 1) : noVariant;
}

function brainSummary(bot?: View) {
  const b = bot?.brain;
  if (b?.mode === "cli") {
    const preset = state.settings?.terminalMenuItems.find(m => m.id === b.profile?.terminalMenuId);
    return `CLI · ${preset?.name || "终端"}`;
  }
  if (b?.mode === "lyra" && b.profile?.model?.trim()) {
    return b.profile.reasoningEffort ? `${b.profile.model} · ${b.profile.reasoningEffort}` : b.profile.model;
  }
  return `轻量化 · ${currentScene()}`;
}

function brainBadgeLabel(bot?: View) {
  const b = bot?.brain;
  if (b?.mode === "cli") {
    const preset = state.settings?.terminalMenuItems.find(m => m.id === b.profile?.terminalMenuId);
    return preset?.name || "CLI";
  }
  if (b?.mode === "lyra" && b.profile?.model?.trim()) {
    const name = shortModelName(b.profile.model);
    return b.profile.reasoningEffort && !b.profile.model.includes("/variant/")
      ? `${name} · ${b.profile.reasoningEffort}`
      : name;
  }
  return shortModelName(currentScene()) || "轻量化";
}

function cliBrainPresets() {
  return (state.settings?.terminalMenuItems ?? []).filter(m => m.name.trim() && m.mode && m.mode !== "command");
}

function lyraModelOptions() {
  return modelChoices("lyra", state.modelOptions.lyra).map(m => ({ value: m.value, label: m.name || m.value }));
}

function Settings(props: { bot?: View; close: () => void }) {
  const id = props.bot?.id, revision = props.bot?.revision;
  const [name, setName] = createSignal(props.bot?.name ?? "");
  // An empty desktop may receive its first Bot from a paired phone.
  // Show it immediately unless this window is filling in a different name.
  createEffect(() => !id && !botId() && !name().trim() && directory()[0]?.id,
    first => { if (first) select(first); });
  const request = uuid();
  const targetScope = pairedBotTarget();
  const [auto, setAuto] = createSignal(props.bot?.remember ?? true);
  const initialBrain = props.bot?.brain;
  const [brainMode, setBrainMode] = createSignal<BrainMode>(initialBrain?.mode ?? "lightweight");
  const [brainModel, setBrainModel] = createSignal(initialBrain?.profile?.model ?? "");
  const [brainEffort, setBrainEffort] = createSignal(initialBrain?.profile?.reasoningEffort ?? "");
  const [brainCliId, setBrainCliId] = createSignal(initialBrain?.profile?.terminalMenuId ?? "");
  const [brainCwd, setBrainCwd] = createSignal(initialBrain?.profile?.cwd ?? "");
  const [brainDirectWrite, setBrainDirectWrite] = createSignal(!!initialBrain?.allowDirectWrite);
  const [confirm, setConfirm] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const buildBrain = (): BotBrainConfig => {
    const mode = brainMode();
    if (mode === "lyra") {
      return {
        mode: "lyra",
        profile: {
          cwd: "", freshScratch: true, roam: null, quote: "", agentKind: "lyra",
          model: brainModel().trim(), mode: state.settings?.defaultMode ?? "build",
          reasoningEffort: brainEffort().trim(),
        },
      };
    }
    if (mode === "cli") {
      return {
        mode: "cli",
        profile: {
          cwd: brainCwd().trim(), freshScratch: !brainCwd().trim(), roam: null,
          terminalMenuId: brainCliId(), quote: "", agentKind: "lyra",
          model: "", mode: state.settings?.defaultMode ?? "build", reasoningEffort: "",
        },
        allowDirectWrite: brainDirectWrite(),
      };
    }
    return { mode: "lightweight" };
  };
  const ready = () => {
    if (!name().trim()) return false;
    if (id && brainMode() === "lyra" && !brainModel().trim()) return false;
    if (id && brainMode() === "cli" && !brainCliId()) return false;
    return true;
  };
  const close = () => {
    if (!botId() && directory().length) select(directory()[0].id);
    props.close();
  };
  const save = async () => {
    if (saving() || !ready() || targetScope !== pairedBotTarget()) return;
    setSaving(true);
    try {
      if (id) await saveBot({ name: name().trim(), remember: auto(), brain: buildBrain() }, id, revision!);
      else await createBot(name().trim(), request);
      props.close();
    } catch (e) { notifyError(e); } finally { setSaving(false); }
  };
  return <div class="bot-form">
    <h3>{id ? "管理 Bot" : "创建个人 Bot"}</h3>
    <div class="bot-card-group">
      <label>名称<input aria-label="Bot 名称" maxlength={30} value={name()} onInput={e => setName(e.currentTarget.value)} /></label>
      <Show when={props.bot}>{bot => <>
        <label class="bot-check"><input type="checkbox" checked={auto()} onChange={e => setAuto(e.currentTarget.checked)} />记住我明确给出的称呼、语言和偏好（并自动沉淀长期背景）</label>
      </>}</Show>
    </div>
    <Show when={props.bot}>{bot => <>
      <div class="bot-card-group">
        <div class="bot-section-title">对话大脑（模型 / CLI 会话）</div>
        <div class="bot-segmented" role="radiogroup" aria-label="Bot 对话大脑模式">
          <button type="button" class={{ active: brainMode() === "lightweight" }} onClick={() => setBrainMode("lightweight")}>默认轻量化</button>
          <button type="button" class={{ active: brainMode() === "lyra" }} onClick={() => setBrainMode("lyra")}>指定模型</button>
          <button type="button" class={{ active: brainMode() === "cli" }} onClick={() => setBrainMode("cli")}>CLI 会话</button>
        </div>
        <Show when={brainMode() === "lightweight"}>
          <p>使用{localBots() ? "本机" : "目标机"}轻量化场景模型（当前：{currentScene()}），复用 Nova 原生 Lyra 引擎与工具链。</p>
        </Show>
        <Show when={brainMode() === "lyra"}>
          <label>选择模型
            <Show when={lyraModelOptions().length} fallback={
              <input aria-label="自定义模型名称" placeholder="例如 claude-sonnet-4-6 / gpt-5.4" value={brainModel()} onInput={e => setBrainModel(e.currentTarget.value)} />
            }>
              <select aria-label="Bot 对话模型" value={brainModel()} onChange={e => setBrainModel(e.currentTarget.value)}>
                <option value="">请选择模型…</option>
                <For each={lyraModelOptions()}>{opt => <option value={opt.value}>{opt.label}</option>}</For>
              </select>
            </Show>
          </label>
          <label>推理强度（可选）
            <select aria-label="推理强度" value={brainEffort()} onChange={e => setBrainEffort(e.currentTarget.value)}>
              <option value="">默认</option>
              <option value="low">低（更快）</option>
              <option value="medium">中</option>
              <option value="high">高（更深）</option>
            </select>
          </label>
        </Show>
        <Show when={brainMode() === "cli"}>
          <label>AI CLI 终端预设（Codex / Claude Code / Antigravity）
            <select aria-label="CLI 大脑预设" value={brainCliId()} onChange={e => setBrainCliId(e.currentTarget.value)}>
              <option value="">请选择 AI CLI 预设…</option>
              <For each={cliBrainPresets()}>{preset =>
                <option value={preset.id}>{preset.name} ({preset.mode})</option>
              }</For>
            </select>
          </label>
          <Show when={!cliBrainPresets().length}>
            <p>暂未找到可用的 AI CLI 预设，请先在「设置 → 终端菜单」添加 Codex / Claude Code / Antigravity。</p>
          </Show>
          <label>工作目录（可选，留空沿用默认会话目录）
            <input aria-label="CLI 大脑工作目录" placeholder="留空自动选择" value={brainCwd()} onInput={e => setBrainCwd(e.currentTarget.value)} />
          </label>
          <label class="bot-check"><input type="checkbox" checked={brainDirectWrite()} onChange={e => setBrainDirectWrite(e.currentTarget.checked)} />允许 CLI 大脑直接在本会话修改项目文件</label>
          <Show when={bot().brainThreadId}>
            <div class="bot-row">
              <small>已绑定底层 CLI 会话</small>
              <button type="button" onClick={() => void activateTab(bot().brainThreadId!, { exactThread: true }).catch(notifyError)}>查看底层会话 ↗</button>
            </div>
          </Show>
        </Show>
      </div>
    </>}</Show>
    <Show when={!id}><p>创建后可随时在「管理」中为该 Bot 切换强模型或绑定 AI CLI 会话作为大脑。</p></Show>
    <div class="bot-row">
      <button class="bot-primary" disabled={saving() || !ready()} onClick={() => void save()}>{id ? "保存" : "创建"}</button>
      <Show when={directory().length}><button onClick={close}>返回</button></Show>
      <Show when={id}><button class="bot-danger-btn" onClick={() => setConfirm(true)}>删除 Bot</button></Show>
    </div>
    <Show when={confirm()}>
      <div class="bot-confirm-box">
        <p>永久删除此 Bot 的聊天、记忆和工作列表，保留 Nova 工作会话。</p>
        <div class="bot-row">
          <button class="bot-danger-btn" onClick={() => void removeBot(id!, revision!).then(props.close).catch(notifyError)}>确认删除</button>
          <button onClick={() => setConfirm(false)}>取消</button>
        </div>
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
  const [composerOpen, setComposerOpen] = createSignal(false);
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
  const reset = () => { setKey(""); setValue(""); setKind("fact"); setScope(""); setUntil(""); setEditing(undefined); setComposerOpen(false); };
  const localTime = (time: number) => new Date(time - new Date(time).getTimezoneOffset() * 60000).toISOString().slice(0, 16);
  const load = (m: Memory) => {
    setKey(m.key); setValue(m.value); setKind(m.kind); setScope(m.scope); setEditing(m);
    setUntil(m.expiresAt ? localTime(m.expiresAt) : "");
    setComposerOpen(true);
  };
  const save = () => {
    const k = key(), v = value();
    const options = {
      kind: kind(), scope: scope(), expiresAt: until() ? new Date(until()).getTime() : undefined,
      expectedVersion: editing()?.version,
    };
    void change(owner, {kind: "remember", key: k, value: v, options}).then(reset).catch(notifyError);
  };
  return <div class="bot-form bot-memory-view">
    <div class="bot-row bot-form-head">
      <div class="bot-row bot-matters-head-title">
        <h3>私人记忆</h3>
        <Show when={matches().length > 0}><span class="bot-tasks-count"><span>{matches().length}</span></span></Show>
      </div>
      <div class="bot-row">
        <button type="button" class="bot-primary" onClick={() => { if (composerOpen() && !editing()) setComposerOpen(false); else { setEditing(undefined); setComposerOpen(true); } }}>
          {composerOpen() && !editing() ? "收起" : "+ 添加记忆"}
        </button>
        <button type="button" onClick={props.close}>返回聊天</button>
      </div>
    </div>
    <p>对话中会自动沉淀你的习惯与长期背景，也可直接说「记住 时区：上海」或「忘记 时区」。</p>
    <Show when={composerOpen() || !!editing()}>
      <div class="bot-card-group">
        <div class="bot-row">
          <select aria-label="记忆类型" value={kind()} onChange={e => setKind(e.currentTarget.value as Kind)}>
            <For each={Object.keys(memoryKinds) as Kind[]}>{k => <option selected={kind() === k} value={k}>{memoryKinds[k]}</option>}</For>
          </select>
          <input aria-label="记忆范围" placeholder="范围（留空为通用）" disabled={!!editing()} value={scope()} maxlength={32} onInput={e => setScope(e.currentTarget.value)} />
        </div>
        <input placeholder="记忆主题（如：常用工具、回复风格）" aria-label="记忆主题" disabled={!!editing()} value={key()} maxlength={32} onInput={e => setKey(e.currentTarget.value)} />
        <textarea aria-label="记忆内容" placeholder="记忆内容" value={value()} maxlength={360} onInput={e => setValue(e.currentTarget.value)} />
        <label>到期时间（留空长期保留）<input aria-label="记忆到期时间" type="datetime-local" value={until()} onInput={e => setUntil(e.currentTarget.value)} /></label>
        <div class="bot-row">
          <button class="bot-primary" disabled={!key() || !value()} onClick={save}>{editing() ? "更新记忆" : "保存记忆"}</button>
          <button type="button" onClick={reset}>取消</button>
        </div>
      </div>
    </Show>
    <input class="bot-memory-search" aria-label="查找记忆" placeholder="搜索主题、内容、范围或类型" value={filter()} onInput={e => { setFilter(e.currentTarget.value); setLimit(20); setOffset(0); }} />
    <div class="bot-memory-list">
      <For each={matches().slice(0, limit())} fallback={<p class="bot-empty-filter">没有匹配的记忆</p>}>{m =>
        <section class="bot-memory-card">
          <div class="bot-row bot-memory-meta">
            <span class="bot-phase-pill">{memoryKinds[m.kind]}</span>
            <span class="bot-memory-scope">{m.scope || "通用"}</span>
            <Show when={m.expiresAt}><small>到期 {new Date(m.expiresAt!).toLocaleString()}</small></Show>
          </div>
          <div class="bot-memory-key"><strong>{m.key}</strong></div>
          <p>{m.value}</p>
          <div class="bot-row bot-memory-foot">
            <small title={props.bot.lines.find(l => l.id === m.source)?.text}>{m.source === "manual" ? "手动维护" : "来自你的消息"} · {m.updatedAt ? new Date(m.updatedAt).toLocaleString() : "旧版记录"}</small>
            <button onClick={() => load(m)}>编辑</button>
            <button onClick={() => { void change(owner, {kind: "forget", key: m.key, scope: m.scope, version: m.version}).then(reset).catch(notifyError); }}>删除</button>
          </div>
        </section>
      }</For>
    </div>
    <div class="bot-row bot-memory-pager">
      <Show when={offset()}><button onClick={() => setOffset(n => n - 20)}>上一页</button></Show>
      <Show when={page()?.more}><button onClick={() => setOffset(n => n + 20)}>下一页</button></Show>
      <Show when={matches().length > limit()}><button onClick={() => setLimit(n => n + 20)}>显示更多</button></Show>
    </div>
  </div>;
}

function AskFormCard(props: {
  form: AskForm;
  disabled?: boolean;
  alreadySubmitted?: boolean;
  onSubmit: (summaryText: string) => Promise<void>;
}) {
  const initialValues = () => {
    const init: Record<string, string> = {};
    for (const f of props.form.fields) {
      if (f.defaultValue !== undefined) init[f.id] = f.defaultValue;
      else if ((f.kind === "select" || f.kind === "radio") && f.options?.length) init[f.id] = f.options[0].value;
      else init[f.id] = "";
    }
    return init;
  };
  const [values, setValues] = createSignal<Record<string, string>>(initialValues());
  const [customValues, setCustomValues] = createSignal<Record<string, string>>({});
  const [checkedMap, setCheckedMap] = createSignal<Record<string, string[]>>({});
  const [submitted, setSubmitted] = createSignal(false);
  const [submitting, setSubmitting] = createSignal(false);
  const isSubmitted = () => submitted() || !!props.alreadySubmitted;

  const setField = (id: string, val: string) => setValues(prev => ({ ...prev, [id]: val }));
  const toggleCheck = (id: string, val: string) => {
    setCheckedMap(prev => {
      const list = prev[id] ?? [];
      const next = list.includes(val) ? list.filter(x => x !== val) : [...list, val];
      return { ...prev, [id]: next };
    });
  };

  const canSubmit = () => {
    if (isSubmitted() || submitting() || props.disabled) return false;
    for (const f of props.form.fields) {
      if (!f.required) continue;
      if (f.kind === "checkbox") {
        if (!(checkedMap()[f.id]?.length)) return false;
      } else {
        const raw = values()[f.id] ?? "";
        const val = raw === "__custom__" ? (customValues()[f.id] ?? "").trim() : raw.trim();
        if (!val) return false;
      }
    }
    return true;
  };

  const handleSubmit = async (e: Event) => {
    e.preventDefault();
    if (!canSubmit()) return;
    const lines: string[] = [];
    for (const f of props.form.fields) {
      if (f.kind === "checkbox") {
        const picked = checkedMap()[f.id] ?? [];
        if (picked.length) lines.push(`- ${f.label}：${picked.join("、")}`);
      } else {
        const raw = values()[f.id] ?? "";
        const val = raw === "__custom__" ? (customValues()[f.id] ?? "").trim() : raw.trim();
        if (val) lines.push(`- ${f.label}：${val}`);
      }
    }
    if (!lines.length) return;
    const header = props.form.title ? `已补充「${props.form.title}」：` : "已补充以下信息：";
    setSubmitting(true);
    try {
      await props.onSubmit(`${header}\n${lines.join("\n")}`);
      setSubmitted(true);
    } catch (err) {
      notifyError(err);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <form class="bot-ask-form" onSubmit={e => void handleSubmit(e)}>
      <Show when={props.form.title}><div class="bot-ask-form-title">{props.form.title}</div></Show>
      <For each={props.form.fields}>{field =>
        <div class="bot-ask-field">
          <label class="bot-ask-label">
            {field.label}
            <Show when={field.required}><span class="bot-ask-req">*</span></Show>
          </label>
          <Show when={field.kind === "text"}>
            <input
              type="text"
              disabled={isSubmitted() || props.disabled}
              placeholder={field.placeholder || `请输入${field.label}`}
              value={values()[field.id] ?? ""}
              onInput={e => setField(field.id, e.currentTarget.value)}
            />
          </Show>
          <Show when={field.kind === "select"}>
            <select
              disabled={isSubmitted() || props.disabled}
              value={values()[field.id] ?? ""}
              onChange={e => setField(field.id, e.currentTarget.value)}
            >
              <For each={field.options ?? []}>{opt =>
                <option value={opt.value}>{opt.label}</option>
              }</For>
              <option value="__custom__">自定义输入…</option>
            </select>
            <Show when={values()[field.id] === "__custom__"}>
              <input
                type="text"
                disabled={isSubmitted() || props.disabled}
                placeholder={field.placeholder || `输入自定义${field.label}`}
                value={customValues()[field.id] ?? ""}
                onInput={e => setCustomValues(prev => ({ ...prev, [field.id]: e.currentTarget.value }))}
              />
            </Show>
          </Show>
          <Show when={field.kind === "radio"}>
            <div class="bot-ask-chips">
              <For each={field.options ?? []}>{opt =>
                <button
                  type="button"
                  disabled={isSubmitted() || props.disabled}
                  class={["bot-ask-chip", { selected: values()[field.id] === opt.value }]}
                  onClick={() => setField(field.id, opt.value)}
                >{opt.label}</button>
              }</For>
            </div>
          </Show>
          <Show when={field.kind === "checkbox"}>
            <div class="bot-ask-chips">
              <For each={field.options ?? []}>{opt =>
                <button
                  type="button"
                  disabled={isSubmitted() || props.disabled}
                  class={["bot-ask-chip", { selected: (checkedMap()[field.id] ?? []).includes(opt.value) }]}
                  onClick={() => toggleCheck(field.id, opt.value)}
                >{opt.label}</button>
              }</For>
            </div>
          </Show>
        </div>
      }</For>
      <div class="bot-row bot-ask-actions">
        <Show when={!isSubmitted()} fallback={<small>已提交回复</small>}>
          <button type="submit" class="bot-primary" disabled={!canSubmit()}>
            {submitting() ? "提交中…" : (props.form.submitLabel || "确认并发送")}
          </button>
        </Show>
      </div>
    </form>
  );
}

const ReplyIcon = () => (
  <svg width={13} height={13} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="M9 17 4 12l5-5" />
    <path d="M20 18v-2a4 4 0 0 0-4-4H4" />
  </svg>
);

const CopyIcon = () => (
  <svg width={12.5} height={12.5} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <rect x="9" y="9" width="13" height="13" rx="2" ry="2" />
    <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
  </svg>
);

const CheckIcon = () => (
  <svg width={12.5} height={12.5} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="M20 6 9 17l-5-5" />
  </svg>
);

const plainSnippet = (text: string) => text
  .replace(/```[\s\S]*?```/g, " ")
  .replace(/`([^`]+)`/g, "$1")
  .replace(/\*\*([^*]+)\*\*/g, "$1")
  .replace(/\*([^*]+)\*/g, "$1")
  .replace(/^#{1,6}\s+/gm, "")
  .replace(/\s+/g, " ")
  .trim();

const requestedModel = (t: Task) => [t.sessionName, t.target.model || (t.terminal ? "终端默认" : ""), t.target.reasoningEffort].filter(Boolean).join(" · ");
const scrollPositions = new Map<string, number>();
const replyLabel = (target: ReplyTarget, botName: string) => target.kind === "message"
  ? `回复${target.role === "user" ? "我" : botName} · ${target.snippet}`
  : target.kind === "session" ? `追加到会话 · ${target.title}` : `回复任务 · ${target.title}`;

async function openBotTask(bot: View, task: Task, targetScope: string | undefined, desktop: boolean, open = true) {
  const session = remoteSession();
  if (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(bot.id))) return;
  if (bot.selected !== task.id) await change(bot.id, { kind: "select", task: task.id });
  if (waiting().includes(task.id)) await restoreApproval(bot.id, task.id);
  if (!open || !task.linked || !available() || session !== remoteSession()) return;
  if (!state.threads.some(t => t.id === task.id)) await refreshThreads();
  if (!state.threads.some(t => t.id === task.id)) throw Error("工作会话不存在或已被清理");
  if (session !== remoteSession() || !available()) return;
  await activateTab(task.id, { exactThread: true });
  if (matchMedia("(max-width: 720px)").matches) setCollapsed(true);
}

function MattersPanel(props: { bot: View; close: () => void; onReply: (target: ReplyTarget) => void }) {
  const desktop = localBots();
  const targetScope = pairedBotTarget();
  const [filter, setFilter] = createSignal<"all" | "active" | "waiting" | "done">("all");
  const matters = createMemo(() => workMatters(props.bot.tasks));
  const requests = () => state.permissions.filter(p =>
    props.bot.tasks.some(t => t.id === p.threadId && active(t))
    || (props.bot.brainThreadId && p.threadId === props.bot.brainThreadId));
  const isWaitingTask = (task: Task) =>
    task.phase === "waiting" || waiting().includes(task.id) || requests().some(p => p.threadId === task.id);
  const filteredMatters = createMemo(() => {
    const f = filter();
    if (f === "all") return matters();
    return matters().filter(m => {
      const hasWait = m.tasks.some(isWaitingTask);
      const hasActive = m.tasks.some(active);
      if (f === "waiting") return hasWait;
      if (f === "active") return hasActive && !hasWait;
      return !hasActive && !hasWait;
    });
  });
  const receipts = createMemo(() => {
    const byTask = new Map<string, string[]>();
    for (const message of props.bot.lines) {
      if (!message.task || !message.workUpdate) continue;
      const updates = byTask.get(message.task) ?? [];
      const summary = message.text.replace(/^[^\n]+ · [^\n]+\n/, "").split("\n")[0].slice(0, 140);
      if (summary && updates.at(-1) !== summary) updates.push(summary);
      byTask.set(message.task, updates.slice(-3));
    }
    return byTask;
  });
  const matterNoteOf = (matterId: string) => props.bot.matterNotes?.[matterId];
  return (
    <div class="bot-form bot-matters-view">
      <div class="bot-row bot-form-head">
        <div class="bot-row bot-matters-head-title">
          <h3>事项</h3>
          <Show when={matters().length > 0}><span class="bot-tasks-count"><span>{matters().length}</span></span></Show>
        </div>
        <button type="button" onClick={props.close}>返回聊天</button>
      </div>
      <Show when={props.bot.tasks.length > 0} fallback={
        <div class="bot-matters-empty">
          <p>暂无派发的工作事项</p>
          <small>在聊天中让 {props.bot.name} 另开工作会话或跟进任务后，会集中展示在这里。</small>
        </div>
      }>
        <div class="bot-segmented bot-matters-filters" role="group" aria-label="筛选事项">
          <button type="button" class={{ active: filter() === "all" }} onClick={() => setFilter("all")}>全部</button>
          <button type="button" class={{ active: filter() === "active" }} onClick={() => setFilter("active")}>进行中</button>
          <button type="button" class={{ active: filter() === "waiting" }} onClick={() => setFilter("waiting")}>待拍板</button>
          <button type="button" class={{ active: filter() === "done" }} onClick={() => setFilter("done")}>已完成</button>
        </div>
        <div class="bot-matters-list">
          <For each={filteredMatters()} fallback={<p class="bot-empty-filter">当前筛选下暂无事项</p>}>{matter => (
            <section class="bot-matter-card" aria-label={matter.title}>
              <Show when={matter.tasks.length > 1 || matter.title !== matter.tasks[0]?.title}>
                <h4>{matter.title}</h4>
              </Show>
              <For each={[...matter.tasks].reverse()}>{task => (
                <div class={["bot-row", "bot-matter-step", { "bot-selected": task.id === props.bot.selected }]}>
                  <span class={["bot-status-dot", "is-" + (isWaitingTask(task) ? "waiting" : task.phase)]} aria-hidden="true" />
                  <button
                    type="button"
                    class="bot-work"
                    title={task.title + "\n请求 · " + requestedModel(task) + "\n执行器确认 · " + (task.confirmed || "尚未确认")}
                    onClick={() => void openBotTask(props.bot, task, targetScope, desktop).catch(notifyError)}
                  >
                    <Show when={task.chain}><span class="bot-chain-badge">旧步骤 {task.chain!.step}/{task.chain!.total}</span></Show>
                    {task.title}
                  </button>
                  <span class={["bot-phase-pill", "is-" + (isWaitingTask(task) ? "waiting" : task.phase)]}>
                    {isWaitingTask(task) ? "待拍板" : task.attention || phases[task.phase]}
                  </span>
                  <button
                    type="button"
                    class="bot-inline-action bot-inline-reply-btn"
                    aria-label="回复"
                    title="针对此任务回复"
                    onClick={() => props.onReply({ kind: "task", id: task.id, title: task.title, phase: task.phase })}
                  ><ReplyIcon /></button>
                  <Show when={receipts().get(task.id)?.length}>
                    <details class="bot-milestones">
                      <summary>进度记录</summary>
                      <ol><For each={receipts().get(task.id)}>{summary => <li>{summary}</li>}</For></ol>
                    </details>
                  </Show>
                </div>
              )}</For>
              <Show when={matterNoteOf(matter.id)}>{note => (
                <div class="bot-matter-note" title={plainSnippet(note().summary)}>
                  <span class="bot-matter-note-text">{plainSnippet(note().summary)}</span>
                  <Show when={note().nextStep}><small>下一步：{plainSnippet(note().nextStep!)}</small></Show>
                </div>
              )}</Show>
            </section>
          )}</For>
        </div>
        <Show when={olderTasks()}>
          <button type="button" class="bot-load-more" onClick={() => void loadOlder("tasks").catch(notifyError)}>更早的工作</button>
        </Show>
      </Show>
    </div>
  );
}

function Conversation(props: { bot: View; pendingReply?: ReplyTarget; onReplyConsumed?: () => void }) {
  const id = props.bot.id;
  const draftKey = "nova.bot.draft." + id;
  const requestKey = "nova.bot.request." + id;
  const desktop = localBots();
  const targetScope = pairedBotTarget();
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
  const attach = createImageAttachments();
  const attachments = attach.images, setAttachments = attach.set;
  const [replyMenu, setReplyMenu] = createSignal("");
  const [sent, setSent] = createSignal<{key: string; text: string; files: SessionInput["images"]; model?: SessionProfile; target?: ReplyTarget}>();
  const [replyTo, setReplyTo] = createSignal<ReplyTarget | undefined>(undefined);
  const [submitting, setSubmitting] = createSignal(false);
  const [stopping, setStopping] = createSignal(false);
  const [sendError, setSendError] = createSignal("");
  const [copiedId, setCopiedId] = createSignal("");
  let copyTimer: number | undefined;
  onCleanup(() => window.clearTimeout(copyTimer));
  const copyMessage = (lineId: string, text: string) => {
    void navigator.clipboard?.writeText(text).then(() => {
      setCopiedId(lineId);
      window.clearTimeout(copyTimer);
      copyTimer = window.setTimeout(() => {
        if (copiedId() === lineId) setCopiedId("");
      }, 1600);
    }).catch(() => {});
  };
  const live = () => getBotLive(id);
  const [scrolledUp, setScrolledUp] = createSignal(false);
  let composerInput: HTMLTextAreaElement | undefined;
  const resizeComposer = () => {
    const el = composerInput;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = Math.min(160, Math.max(36, el.scrollHeight)) + "px";
  };
  createEffect(draft, () => { queueMicrotask(resizeComposer); });
  const update = (v: string) => {
    if (draft() !== v) requestId = uuid();
    setDraft(v);
    if (!desktop) {
      if (!targetScope || targetScope !== pairedBotTarget()) return;
      if (v && !sensitive(v)) drafts.set(id, { request: requestId, text: v });
      else drafts.delete(id);
      return;
    }
    if (v) localStorage.setItem(requestKey, requestId);
    else localStorage.removeItem(requestKey);
    if (v && !sensitive(v)) localStorage.setItem(draftKey, v);
    else localStorage.removeItem(draftKey);
  };
  // An ACK-lost draft can predate the 32 loaded lines. Never resend it or
  // clear a draft the user has since edited while this host lookup is pending.
  const restoredRequest=requestId, restoredText=draft();
  if(desktop && restoredText) void storedUserLine(id,restoredRequest).then(committed=>{
    if(committed && requestId===restoredRequest && draft()===restoredText) update("");
  }).catch(()=>{/* a storage error must not erase the draft */});
  const pickReply = (target: ReplyTarget) => {
    setReplyMenu("");
    setReplyTo(target);
    composerInput?.focus();
  };
  createEffect(() => props.pendingReply, target => {
    if (!target) return;
    pickReply(target);
    props.onReplyConsumed?.();
  });
  const submit = async () => {
    const session = remoteSession();
    if (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(id))) return;
    const input = draft(), model = override(), key = requestId, target = replyTo(), files = attachments();
    if (submitting() || sent() || props.bot.pending || (!input.trim() && !files.length)) return;
    setSubmitting(true);
    setSendError("");
    let cleared = false;
    const handleAccepted = () => {
      if (cleared) return;
      cleared = true;
      stick = true;
      if (files.length) {
        setSent({ key, text: input, model, files, target });
      } else {
        if (requestId === key && draft() === input && session === remoteSession()) update("");
        if (override() === model) { setOverride(undefined); setAttachments([]); }
        if (replyTo() === target) setReplyTo(undefined);
      }
      requestAnimationFrame(() => scrollToBottom(true));
    };
    try {
      if (await send(id, input.trim() || "请在工作会话中处理这些附件。", model, key, files, target, handleAccepted)) {
        handleAccepted();
      }
    } catch (e) {
      if (session === remoteSession() && !cleared) setSendError(e instanceof Error ? e.message : String(e));
    } finally { setSubmitting(false); }
  };
  const routeChoiceResolution = (lineId: string) => {
    const idx = props.bot.lines.findIndex(m => m.id === lineId);
    if (idx < 0) return { answered: false, chosenId: "" };
    const laterUser = props.bot.lines.slice(idx + 1).find(m => m.role === "user");
    if (!laterUser) return { answered: false, chosenId: "" };
    const chosenId = laterUser.replyTo && laterUser.replyTo.kind !== "message" ? laterUser.replyTo.id : "";
    return { answered: true, chosenId };
  };
  const chooseRouteOption = async (
    choice: NonNullable<View["lines"][number]["routeChoices"]>,
    target: ReplyTarget,
  ) => {
    const session = remoteSession();
    if (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(id))) return;
    const origIdx = props.bot.lines.findIndex(m => m.id === choice.request && m.role === "user");
    const original = origIdx >= 0 ? props.bot.lines[origIdx] : undefined;
    const files = attachments();
    if (choice.hasAttachments && !files.length) {
      if (!draft() && original) update(original.text);
      setSendError("如需包含原附件，请重新添加后发送。");
      pickReply(target);
      return;
    }
    if (submitting() || sent() || props.bot.pending) return;
    const typed = draft().trim();
    const text = typed || original?.text?.trim();
    if (!text) {
      pickReply(target);
      return;
    }
    const model = override();
    const key = uuid();
    setSubmitting(true);
    setSendError("");
    let cleared = false;
    const handleAccepted = () => {
      if (cleared) return;
      cleared = true;
      stick = true;
      if (files.length) {
        setSent({ key, text, model, files, target });
      } else {
        if (typed && draft().trim() === typed && session === remoteSession()) update("");
        if (override() === model) setOverride(undefined);
        setReplyTo(undefined);
      }
      requestAnimationFrame(() => scrollToBottom(true));
    };
    try {
      if (await send(id, text, model, key, files, target, handleAccepted)) {
        handleAccepted();
      }
    } catch (e) {
      if (session === remoteSession() && !cleared) setSendError(e instanceof Error ? e.message : String(e));
    } finally {
      setSubmitting(false);
    }
  };
  // A remote acknowledgement only means that the Host saved the message.
  // Drop the attachment draft only after the work session acknowledges handoff.
  createEffect(() => {
    const info = sent();
    if (!info || (!desktop && (targetScope !== pairedBotTarget() || !readyToWrite(id)))) return;
    const turn = props.bot.lines.find(l => l.id === info.key);
    if (!turn || props.bot.pending === info.key) return;
    if (!turn.filesForwarded && props.bot.tasks.some(t => t.request === info.key && t.phase === "starting")) return;
    return { info, forwarded: !!turn.filesForwarded };
  }, result => {
    if (!result) return;
    const {info, forwarded} = result;
    setSent(undefined);
    if (!forwarded) {
      requestId = uuid();
      if (draft()) update(draft());
      setSendError("附件仍在草稿中，尚未确认交给工作会话。");
      return;
    }
    if (requestId === info.key && draft() === info.text && attachments() === info.files) {
      update(""); setAttachments([]); if (override() === info.model) setOverride(undefined);
      if (replyTo() === info.target) setReplyTo(undefined);
    }
  });
  const choose = (task: Task, open = true) => openBotTask(props.bot, task, targetScope, desktop, open);
  let history!: HTMLDivElement;
  let historyInner!: HTMLDivElement;
  let stick = !scrollPositions.has(id);
  let lastScrollTop = 0;
  const scrollToBottom = (force = false) => {
    if (!history?.isConnected || pageBusy()) return;
    if (!force && !stick) return;
    history.scrollTop = history.scrollHeight;
    lastScrollTop = history.scrollTop;
    if (force) {
      stick = true;
      setScrolledUp(false);
    }
  };
  onSettled(() => {
    const saved = scrollPositions.get(id);
    if (saved !== undefined && !stick) {
      history.scrollTop = saved;
      lastScrollTop = history.scrollTop;
    } else {
      scrollToBottom(true);
    }
    const ro = new ResizeObserver(() => {
      if (stick && !pageBusy()) scrollToBottom();
    });
    if (historyInner) ro.observe(historyInner);
    ro.observe(history);
    return () => ro.disconnect();
  });
  onCleanup(() => { if (stick) scrollPositions.delete(id); else scrollPositions.set(id, history.scrollTop); });
  const pageSize = 24;
  const [fromId, setFromId] = createSignal("");
  const [pageBusy, setPageBusy] = createSignal(false);
  const startAt = createMemo(() => {
    const lines = props.bot.lines;
    const anchor = fromId(), found = anchor ? lines.findIndex(l => l.id === anchor) : -1;
    return found >= 0 ? found : Math.max(0, lines.length - pageSize);
  });
  const rows = createMemo(() => props.bot.lines.slice(startAt()));
  const moreLines = () => !!(startAt() || (desktop ? localUnread(id) : unreadLines()));
  createEffect(
    () => [props.bot.lines.length, props.bot.lines.at(-1)?.id, props.bot.pending, live()?.preview?.length, live()?.phase, live()?.tools?.length] as const,
    () => {
      if (stick) requestAnimationFrame(() => scrollToBottom());
    },
  );
  const older = async () => {
    if (pageBusy() || !moreLines() || !history) return;
    setPageBusy(true);
    stick = false;
    const first = rows()[0]?.id;
    const anchor = () => Array.from(history.querySelectorAll<HTMLElement>("[data-line-id]")).find(n => n.dataset.lineId === first);
    const top = anchor()?.getBoundingClientRect().top;
    try {
      if (first) setFromId(first);
      if (startAt() < pageSize) {
        if (desktop && localUnread(id)) await loadLocalHistory(id);
        else if (!desktop && unreadLines()) await loadOlder("history");
      }
      const ix = props.bot.lines.findIndex(l => l.id === first);
      const next = props.bot.lines[Math.max(0, ix - pageSize)]?.id;
      if (next) setFromId(next);
      await new Promise<void>(resolve => requestAnimationFrame(() => {
        const after = anchor()?.getBoundingClientRect().top;
        if (history.isConnected && top !== undefined && after !== undefined) history.scrollTop += after - top;
        resolve();
      }));
    } finally { setPageBusy(false); }
  };
  const requests = () => state.permissions.filter(p =>
    props.bot.tasks.some(t => t.id === p.threadId && active(t))
    || (props.bot.brainThreadId && p.threadId === props.bot.brainThreadId));
  createEffect(
    () => {
      const brainId = props.bot.brainThreadId;
      return !desktop && readyToWrite(id) && brainId && waiting().includes(brainId) && !state.permissions.some(p => p.threadId === brainId) ? brainId : "";
    },
    brainId => {
      if (brainId) void restoreApproval(id, brainId).catch(() => {});
    },
  );
  const applySuggestion = (text: string) => {
    update(text);
    composerInput?.focus();
  };
  return <>
    <div class="bot-history" role="log" ref={history} onScroll={() => {
      if (!history.clientHeight || pageBusy()) return;
      const top = history.scrollTop;
      const gap = history.scrollHeight - top - history.clientHeight;
      if (gap < 48) {
        stick = true;
        setScrolledUp(false);
      } else if (top < lastScrollTop - 2) {
        stick = false;
        setScrolledUp(true);
      } else if (gap >= 120) {
        setScrolledUp(true);
      }
      lastScrollTop = top;
      if (!stick && !fromId() && rows().length) setFromId(rows()[0].id);
      if (top < 12 && !stick && moreLines()) void older().catch(notifyError);
    }}>
      <div class="bot-history-inner" ref={historyInner}>
        <Show when={!props.bot.lines.length}>
          <div class="bot-empty">
            <div class="bot-empty-avatar" aria-hidden="true">{Array.from(props.bot.name)[0] || "B"}</div>
            <h3>和 {props.bot.name} 聊聊</h3>
            <p>随时讨论想法、记录长期偏好，或直接把事情派发到独立工作会话执行。</p>
            <div class="bot-empty-suggestions">
              <button type="button" onClick={() => applySuggestion("帮我整理一下今天要做的事情")}>整理待办</button>
              <button type="button" onClick={() => applySuggestion("我们先随便聊聊一个新想法")}>聊聊想法</button>
              <button type="button" onClick={() => applySuggestion("请开一个新的工作会话帮我处理：")}>派发任务</button>
            </div>
          </div>
        </Show>
        <Show when={moreLines()}><button class="bot-load-more" onClick={() => void older().catch(notifyError)}>显示更早的消息</button></Show>
      <For each={rows()}>{(l, idx) =>
        <div
          class={["bot-msg-row", "bot-msg-row-" + l.role, { "bot-show-actions": replyMenu() === l.id, "is-latest-assistant": l.role === "assistant" && idx() === rows().length - 1 }]}
          data-line-id={l.id}
        >
          <Show when={l.role === "user"}>
            <div class="bot-user-actions">
              <button
                type="button"
                class="bot-msg-action bot-reply-btn"
                aria-label="回复"
                title="引用回复此消息"
                onClick={() => pickReply({ kind: "message", id: l.id, role: l.role, snippet: l.text.slice(0, 120), task: l.task ?? l.topicTask })}
              ><ReplyIcon /></button>
            </div>
          </Show>
          <article tabindex={0}
            onKeyDown={e => { if (e.target !== e.currentTarget) return; if (e.key === "Enter" || e.key === " ") {e.preventDefault(); setReplyMenu(l.id);} if (e.key === "Escape") setReplyMenu(""); }} class={["bot-" + l.role, {"bot-show-actions": replyMenu() === l.id, "bot-work-update": !!l.workUpdate}]}
            onContextMenu={e => { if (window.getSelection()?.toString()) return; e.preventDefault(); setReplyMenu(l.id); }}
            onClick={e => { if (e.target instanceof Element && !e.target.closest("button, input, select, textarea, label") && !window.getSelection()?.toString()) setReplyMenu(replyMenu() === l.id ? "" : l.id); }}>
            <Show when={l.replyTo}>{ref =>
              <div class="bot-quote-ref">
                {replyLabel(ref(), props.bot.name)}
              </div>
            }</Show>
            <div class="bot-msg-body">
              <Show when={l.role !== "user"} fallback={l.text}>
                <Markdown text={l.text} />
              </Show>
            </div>
            <Show when={l.routeChoices}>{choice => {
              const state = () => routeChoiceResolution(l.id);
              const busyNow = () => submitting() || !!sent() || !!props.bot.pending || (!desktop && !readyToWrite(id));
              return (
                <div class="bot-route-options" aria-label="选择要追加的工作">
                  <For each={choice().candidates}>{target =>
                    <button
                      type="button"
                      class={{ "is-chosen": state().chosenId === target.id }}
                      disabled={state().answered || busyNow()}
                      onClick={() => void chooseRouteOption(choice(), target)}
                    >{target.title}</button>
                  }</For>
                </div>
              );
            }}</Show>
            <Show when={l.askForm}>{form =>
              <AskFormCard
                form={form()}
                disabled={!!props.bot.pending}
                alreadySubmitted={props.bot.lines.some(m => m.role === "user" && m.replyTo?.kind === "message" && m.replyTo.id === l.id)}
                onSubmit={async text => {
                  if (!await send(id, text, undefined, uuid(), [], {
                    kind: "message",
                    id: l.id,
                    role: l.role,
                    snippet: l.text.slice(0, 100),
                    task: l.task,
                  })) throw Error("上一条还在处理中，请稍后再提交。");
                }}
              />
            }</Show>
            <Show when={l.role === "assistant"}>
              <div class="bot-msg-toolbar">
                <Show when={props.bot.tasks.find(t => t.id === l.task && t.linked)}>{task =>
                  <button type="button" class="bot-link" onClick={() => void choose(task()).catch(notifyError)}>打开工作会话 ↗</button>
                }</Show>
                <div class="bot-msg-actions">
                  <button
                    type="button"
                    class="bot-msg-action bot-reply-btn"
                    aria-label="回复"
                    title="引用回复此消息"
                    onClick={() => pickReply({ kind: "message", id: l.id, role: l.role, snippet: l.text.slice(0, 120), task: l.task ?? l.topicTask })}
                  ><ReplyIcon /><span>回复</span></button>
                  <button
                    type="button"
                    class={["bot-msg-action", { "is-copied": copiedId() === l.id }]}
                    aria-label="复制"
                    title="复制消息内容"
                    onClick={() => copyMessage(l.id, l.text)}
                  >
                    <Show when={copiedId() === l.id} fallback={<><CopyIcon /><span>复制</span></>}>
                      <CheckIcon /><span>已复制</span>
                    </Show>
                  </button>
                </div>
              </div>
            </Show>
          </article>
        </div>
      }</For>
      <Show when={props.bot.pending}>
        <Show when={live()?.preview}>
          <article class="bot-assistant bot-live-stream" aria-live="polite">
            <div class="bot-msg-body"><Markdown text={live()!.preview!} /></div>
          </article>
        </Show>
        <div class="bot-pending-pill" aria-live="polite">
          <span class="bot-pulse-dot" />
          <span>{live()?.phase || "正在思考与回复…"}</span>
        </div>
        </Show>
      </div>
    </div>
    <Show when={requests().length > 0 || props.bot.tasks.some(t => t.linked && waiting().includes(t.id) && !requests().some(p => p.threadId === t.id))}>
      <div class="bot-requests-wrap">
        <div class="bot-requests">
          <For each={requests()}>{p =>
            <div class="bot-inline-approval">
              <Show when={!p.questions} fallback={<PermissionCard req={p} />}>
                <div class="bot-approval-head">
                  <strong>需要确认 · {p.toolCall?.title || "执行操作"}</strong>
                  <Show when={props.bot.tasks.find(t => t.id === p.threadId && t.linked)}>{task =>
                    <button type="button" class="bot-inline-action" onClick={() => void choose(task()).catch(notifyError)}>查看会话 ↗</button>
                  }</Show>
                </div>
                <Show when={p.toolCall?.rawInput}>
                  <pre class="bot-approval-preview">{typeof p.toolCall?.rawInput === "string" ? p.toolCall.rawInput : JSON.stringify(p.toolCall?.rawInput).slice(0, 220)}</pre>
                </Show>
                <div class="bot-row bot-approval-actions">
                  <For each={p.options}>{opt =>
                    <button
                      type="button"
                      class={["bot-approval-btn", opt.kind.startsWith("allow") ? "allow" : opt.kind.startsWith("reject") ? "reject" : ""]}
                      onClick={() => void respondBotApproval(id, p.requestKey, opt.optionId).catch(notifyError)}
                    >{opt.name}</button>
                  }</For>
                </div>
              </Show>
            </div>
          }</For>
          <For each={props.bot.tasks.filter(t => t.linked && waiting().includes(t.id) && !requests().some(p => p.threadId === t.id))}>{t =>
            <div class="bot-inline-approval bot-inline-approval-compact">
              <span>「{t.title}」正在等待你的确认</span>
              <button type="button" class="bot-primary" onClick={() => void choose(t).catch(notifyError)}>加载审批 ↗</button>
            </div>
          }</For>
        </div>
      </div>
    </Show>
    <div class="bot-composer-wrap">
      <Show when={scrolledUp()}>
        <button type="button" class="bot-scroll-bottom" onClick={() => scrollToBottom(true)} aria-label="回到底部">↓ 回到最新</button>
      </Show>
      <div class="bot-composer">
        <Show when={sendError()}><small class="bot-model bot-send-error" role="alert">{sendError()}</small></Show>
        <Show when={replyTo()}>{target =>
          <div class="bot-reply-banner">
            <ReplyIcon />
            <span>{replyLabel(target(), props.bot.name)}</span>
            <button type="button" aria-label="取消回复引用" title="取消引用 (Esc)" onClick={() => setReplyTo(undefined)}><IconX size={12} /></button>
          </div>
        }</Show>
        <ImageAttachmentStrip images={attachments()} onRemove={attach.remove} />
        <textarea ref={composerInput} aria-label="Bot 消息" value={draft()} rows={1} maxlength={12000} placeholder={`给 ${props.bot.name} 发消息…`}
          onPaste={attach.onPaste} onInput={e => update(e.currentTarget.value)}
          onKeyDown={e => {
            if (e.key === "Escape" && replyTo()) {
              e.preventDefault();
              setReplyTo(undefined);
              return;
            }
            if (e.key === "Enter" && !e.isComposing && !e.shiftKey) {
              e.preventDefault(); e.stopPropagation();
              if (!e.repeat) void submit();
            }
          }} />
        <div class="bot-row bot-composer-bar">
          <button type="button" class="bot-icon-btn" aria-label="添加附件" title="添加图片或文件" onClick={() => void attach.pickFiles().catch(notifyError)}><IconPaperclip size={16} /></button>
          <span class="bot-composer-hint">Enter 发送 · Shift+Enter 换行</span>
          <Show when={props.bot.pending} fallback={
            <button class="bot-primary bot-send-btn" aria-label="发送给 Bot" title="发送" disabled={(!desktop && !readyToWrite(id)) || (!draft().trim() && !attachments().length) || submitting() || !!sent() || !!props.bot.pending} onClick={() => void submit()}><IconSend size={15} /></button>
          }>
            <button
              type="button"
              class="bot-stop-btn"
              aria-label="停止回复"
              disabled={(!desktop && !readyToWrite(id)) || stopping()}
              onClick={() => {
                if (stopping()) return;
                setStopping(true);
                void stopBotTurn(id).catch(notifyError).finally(() => setStopping(false));
              }}
            ><IconStop size={11} />{stopping() ? "停止中…" : "停止"}</button>
          </Show>
        </div>
      </div>
    </div>
  </>;
}

const DEFAULT_PANE_WIDTH = 368;
const MIN_PANE_WIDTH = 280;
const MAX_PANE_WIDTH = 640;

function readSavedWidth(key: string): number | null {
  try {
    const raw = localStorage.getItem(key);
    const n = raw ? Number(raw) : NaN;
    return Number.isFinite(n) && n >= MIN_PANE_WIDTH && n <= MAX_PANE_WIDTH ? n : null;
  } catch {
    return null;
  }
}

function RemoteReadError() {
  return <Show when={notice()}>
    <div class="bot-read-error" role="alert">
      <span>{notice()}</span>
      <button type="button" onClick={() => void sync()}>重试</button>
    </div>
  </Show>;
}

function BotPane(props: { id: string; single: boolean; fullStage: boolean }) {
  const [view, setView] = createSignal<"chat" | "matters" | "settings" | "memory">("chat");
  const [pendingReply, setPendingReply] = createSignal<ReplyTarget | undefined>(undefined);
  const widthKey = () => "nova.bot.paneWidth." + props.id;
  const [paneWidth, setPaneWidth] = createSignal<number | null>(readSavedWidth(widthKey()));
  const bot = () => getBotView(props.id);
  const displayName = () => bot()?.name || directory().find(d => d.id === props.id)?.name || "Bot";
  const matterCount = createMemo(() => {
    const b = bot();
    return b ? workMatters(b.tasks).length : 0;
  });
  const memoryCount = createMemo(() => {
    const b = bot();
    if (!b) return 0;
    const now = Date.now();
    return b.memory.filter(m => !m.expiresAt || m.expiresAt > now).length;
  });
  const hasWaitingMatter = createMemo(() => {
    const b = bot();
    if (!b) return false;
    return b.tasks.some(t =>
      t.phase === "waiting"
      || waiting().includes(t.id)
      || state.permissions.some(p => p.threadId === t.id));
  });

  createEffect(() => props.id, () => {
    setView("chat");
    setPendingReply(undefined);
    setPaneWidth(readSavedWidth(widthKey()));
  });

  const startResize = (e: PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const startX = e.clientX;
    const target = (e.currentTarget as HTMLElement).parentElement;
    const startW = target ? target.getBoundingClientRect().width : (paneWidth() ?? DEFAULT_PANE_WIDTH);
    const onMove = (ev: PointerEvent) => {
      const next = Math.max(MIN_PANE_WIDTH, Math.min(MAX_PANE_WIDTH, Math.round(startW + ev.clientX - startX)));
      setPaneWidth(next);
    };
    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      const w = paneWidth();
      if (w) try { localStorage.setItem(widthKey(), String(w)); } catch {}
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const navTabs = () => (
    <div class="bot-nav-tabs" role="group" aria-label="Bot 视图">
      <button type="button" aria-pressed={view() === "chat" ? "true" : "false"} class={{ active: view() === "chat" }} onClick={() => setView("chat")}>
        <span class="bot-nav-label">聊天</span>
      </button>
      <button type="button" aria-pressed={view() === "matters" ? "true" : "false"} class={{ active: view() === "matters" }} onClick={() => setView("matters")}>
        <span class="bot-nav-label">事项</span>
        <Show when={matterCount() > 0}>
          <span class={["bot-nav-badge", { "is-waiting": hasWaitingMatter() }]} aria-hidden="true"><span>{matterCount()}</span></span>
        </Show>
      </button>
      <button type="button" aria-pressed={view() === "memory" ? "true" : "false"} class={{ active: view() === "memory" }} onClick={() => setView("memory")}>
        <span class="bot-nav-label">记忆</span>
        <Show when={memoryCount() > 0}>
          <span class="bot-nav-badge" aria-hidden="true"><span>{memoryCount()}</span></span>
        </Show>
      </button>
      <button type="button" aria-pressed={view() === "settings" ? "true" : "false"} class={{ active: view() === "settings" }} onClick={() => setView("settings")}>
        <span class="bot-nav-label">管理</span>
      </button>
    </div>
  );

  return (
    <aside
      class={["bot-panel", { "bot-collapsed": collapsed(), "bot-focused": botId() === props.id, "is-full-stage": props.fullStage }]}
      style={!props.fullStage && paneWidth() ? { width: `${paneWidth()}px` } : undefined}
      aria-label={bot() ? `${bot()!.name} Bot 分屏` : "个人 Bot 聊天"}
      data-bot-pane={props.id}
      onPointerDown={() => setBotId(props.id)}
    >
      <header class="bot-row bot-header">
        <div class="bot-header-identity">
          <span class="bot-avatar" aria-hidden="true">{Array.from(displayName())[0] || "B"}</span>
          <strong class="bot-header-name" title={displayName()}>{displayName()}</strong>
          <Show when={bot()}>
            <button
              type="button"
              class="bot-brain-badge"
              title={"当前对话大脑 · " + brainSummary(bot()) + "（点击切换）"}
              onClick={() => setView(v => v === "settings" ? "chat" : "settings")}
            >{brainBadgeLabel(bot())}</button>
          </Show>
        </div>
        <div class="bot-mobile-switcher">
          <select aria-label="选择 Bot" value={props.id} onChange={e => {
            const nextId = e.currentTarget.value;
            if (nextId && nextId !== props.id) {
              if (localBots()) {
                closeBotPane(props.id);
                select(nextId);
              } else {
                select(nextId);
              }
            }
          }}>
            <For each={directory()}>{item => <option value={item.id} selected={item.id === props.id}>{item.name}</option>}</For>
          </select>
          <button type="button" class="bot-icon-btn" aria-label="创建 Bot" title="创建 Bot" onClick={() => openCreateBotPane()}><IconPlus size={15} /></button>
        </div>
        <Show when={props.fullStage && bot()}>
          <div class="bot-header-nav">{navTabs()}</div>
        </Show>
        <div class="bot-header-actions">
          <button type="button" class="bot-back" onClick={() => setCollapsed(true)}>工作区</button>
          <button
            type="button"
            class="bot-icon-btn"
            title={props.single ? "退出 Bot 模式" : "关闭此 Bot 分屏"}
            aria-label={props.single ? "退出 Bot 模式" : `关闭 ${bot()?.name || "Bot"} 分屏`}
            onClick={() => closeBotPane(props.id)}
          ><IconX size={15} /></button>
        </div>
      </header>
      <RemoteReadError />
      <Show when={bot() && !localBots() && !readyToWrite(props.id) && !notice()}>
        <small class="bot-reconnect-hint" role="status">正在重新连接目标机，草稿已保留。</small>
      </Show>
      <Show when={bot()?.id} keyed fallback={<Show when={!notice()}><p class="bot-loading">正在读取目标机 Bot…</p></Show>}>
        {id => <>
          <div class={["bot-row", "bot-nav", { "bot-nav-mobile-only": props.fullStage }]}>
            {navTabs()}
          </div>
          <Show when={view() === "matters"}>
            <MattersPanel
              bot={bot()!}
              close={() => setView("chat")}
              onReply={target => { setPendingReply(target); setView("chat"); }}
            />
          </Show>
          <Show when={view() === "settings"}><Settings bot={bot()} close={() => setView("chat")} /></Show>
          <Show when={view() === "memory"}><MemoryPanel bot={bot()!} close={() => setView("chat")} /></Show>
          <div class="bot-conversation" hidden={view() !== "chat"} data-bot={id}>
            <Conversation
              bot={bot()!}
              pendingReply={pendingReply()}
              onReplyConsumed={() => setPendingReply(undefined)}
            />
          </div>
        </>}
      </Show>
      <Show when={!props.fullStage}>
        <div
          class="bot-split-resizer"
          title="拖动调整 Bot 分屏宽度（双击重置）"
          onPointerDown={startResize}
          onDblClick={() => {
            setPaneWidth(null);
            try { localStorage.removeItem(widthKey()); } catch {}
          }}
        />
      </Show>
    </aside>
  );
}

export function BotPanel(props: { fullStage?: boolean }) {
  const owner = createMemo(localBots);
  const sessionId = createMemo(remoteSession);
  createEffect(owner, local => local ? watchBots() : undefined);
  const leaveTarget = () => {
    retainTarget(undefined); setPanel(false); setBotId(""); clearViewer(true);
    clearRestoredApprovals(); scrollPositions.clear();
  };
  createEffect(() => [pairedBotTarget(), sessionId(), outdatedHost()] as const, ([target, session, outdated]) => {
    const old = retainedTarget();
    if (old && (old !== target || outdated)) leaveTarget();
    if (session) retainTarget(target);
  });
  // Token rotation revokes RPC authority even if the view stays mounted.
  createEffect(sessionId, session => session ? () => { suspendViewer(); clearRestoredApprovals(); } : undefined);
  let wake: number | undefined;
  const resume = () => {
    if (wake !== undefined || !retainedTarget() || document.hidden) return;
    wake = window.setTimeout(() => {
      wake = undefined;
      if (!sessionId() || document.hidden) return;
      void refreshDirectory();
      if (panel() && (!remoteIndexSession() || openBotIds().length)) void sync();
    }, 0);
  };
  const visibility = () => {
    if (document.hidden && retainedTarget()) { suspendViewer(); clearRestoredApprovals(); }
    else resume();
  };
  const hide = (e: PageTransitionEvent) => {
    if (!retainedTarget()) return;
    if (e.persisted) { suspendViewer(); clearRestoredApprovals(); }
    else leaveTarget();
  };
  window.addEventListener("pagehide", hide);
  window.addEventListener("pageshow", resume);
  document.addEventListener("visibilitychange", visibility);
  onCleanup(() => {
    window.removeEventListener("pagehide", hide);
    window.removeEventListener("pageshow", resume);
    document.removeEventListener("visibilitychange", visibility);
    window.clearTimeout(wake);
    if (retainedTarget()) leaveTarget();
  });
  const readingSession = createMemo(() =>
    (remoteIndexSession() ? openBotIds().length > 0 : panel()) ? sessionId() : undefined);
  const loadingIndex = () => !!remoteIndexSession() && !loaded();
  createEffect(readingSession, active => active ? watchRemote() : undefined);
  createEffect(createMemo(remoteIndexSession), session => {
    if (!session) return;
    let stopped = false;
    let timer: number;
    // Only names and IDs are read while no Bot is open. A content
    // subscription is still limited to the selected pane above.
    const poll = async () => {
      await refreshDirectory();
      if (!stopped) timer = window.setTimeout(poll, document.hidden ? 15000 : 5000);
    };
    void poll();
    return () => { stopped = true; clearTimeout(timer); };
  });
  createEffect(() => panel() && available() ? enabledAgentKinds() : [], kinds => {
    for (const k of kinds) void ensureModelOptions(k);
  });
  const totalPanes = () => openBotIds().length + (creatingPane() ? 1 : 0);
  const fullStage = () => !!props.fullStage;
  return <Show when={available() && panel()}>
    <div class={["bot-panels-host", { "bot-collapsed": collapsed(), "bot-full-stage": fullStage() }]}>
      <For each={openBotIds()}>{id => <BotPane id={id} single={totalPanes() === 1} fullStage={fullStage()} />}</For>
      <Show when={creatingPane()}>
        <aside class={["bot-panel", "bot-panel-create", { "bot-collapsed": collapsed(), "is-full-stage": fullStage() }]} aria-label="创建个人 Bot">
          <header class="bot-row bot-header">
            <div class="bot-header-identity">
              <span class="bot-avatar is-create" aria-hidden="true"><IconPlus size={13} /></span>
              <strong class="bot-header-name">{localBots() || loaded() ? "新建个人 Bot" : "个人 Bot"}</strong>
            </div>
            <div class="bot-header-actions">
              <button type="button" class="bot-back" onClick={() => setCollapsed(true)}>工作区</button>
              <button
                type="button"
                class="bot-icon-btn"
                title="关闭"
                aria-label={totalPanes() === 1 ? "退出 Bot 模式" : "关闭新建面板"}
                onClick={() => setCreatingPane(false)}
              ><IconX size={15} /></button>
            </div>
          </header>
          <RemoteReadError />
          <Show when={loadingIndex() && indexNotice()}>
            <div class="bot-read-error" role="alert">
              <span>{indexNotice()}</span>
              <button type="button" onClick={() => void refreshDirectory()}>重试</button>
            </div>
          </Show>
          <Show when={localBots() || loaded()} fallback={
            <Show when={!notice() && !(loadingIndex() && indexNotice())}><p class="bot-loading">正在读取目标机 Bot…</p></Show>
          }>
            <Settings close={() => setCreatingPane(false)} />
          </Show>
        </aside>
      </Show>
    </div>
  </Show>;
}
