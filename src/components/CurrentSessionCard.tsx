import { message } from "@tauri-apps/plugin-dialog";
import { createMemo, createSignal, For, Show } from "solid-js";
import { api } from "../ipc";
import {
  activeTabRootId,
  activateTab,
  closeRailPanel,
  currentSessionBridge,
  isTabPinned,
  projectColor,
  projectKeyForThread,
  projectShortName,
  stopThreadTask,
  threadChainStatus,
  togglePinTab,
  visibleThreadsList,
} from "../sessionTabsStore";
import { refreshThreads, setState, showToast, state } from "../store";
import type { ThreadMeta } from "../types";
import { threadBadgeInfo } from "../utils";
import {
  IconBroadcast,
  IconChevron,
  IconCopy,
  IconDownload,
  IconFolder,
  IconGitBranch,
  IconPanelRight,
  IconPencil,
  IconPin,
  IconRefresh,
  IconShare,
  IconStar,
  IconStop,
  IconStopwatch,
  IconTerminal,
  ThreadKindIcon,
} from "./icons";

function stageLabel(thread: ThreadMeta, rootId: string): string {
  if (thread.id === rootId) return "主会话";
  if (thread.subagent) return thread.title.replace(/^\[(?:Agent|分身)\]\s*/, "").trim() || "分身";
  const fireJudge = thread.title.match(/^\[Fire\]\s*判断\s+(\d+)/);
  if (fireJudge) return `判断 ${fireJudge[1]}`;
  const fireStage = thread.title.match(/^\[Fire\]\s*阶段\s+(\d+)/);
  if (fireStage) return `阶段 ${fireStage[1]}`;
  return thread.title.replace(/^\[(?:Stage|Fire)\]\s*/, "").trim() || "阶段";
}

/** 左侧临时面板内的「当前会话卡片」：集中展示项目路径、分支、CLI/模型、世界线数量及聊天/终端专属操作。 */
export function CurrentSessionCard() {
  const [collapsed, setCollapsed] = createSignal(false);
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal("");

  const visible = createMemo(() => visibleThreadsList(state.threads));
  const currentThread = createMemo(() =>
    state.currentId ? visible().find((t) => t.id === state.currentId) ?? null : null,
  );
  const rootId = createMemo(() => activeTabRootId());
  const rootThread = createMemo(() =>
    rootId() ? visible().find((t) => t.id === rootId()) ?? currentThread() : currentThread(),
  );
  const bridge = () => currentSessionBridge();
  const status = createMemo(() => (rootId() ? threadChainStatus(rootId()!) : null));

  const projectKey = createMemo(() => {
    const t = rootThread();
    return t ? projectKeyForThread(visible(), t) : "";
  });
  const badge = createMemo(() => {
    const t = currentThread();
    return t ? threadBadgeInfo(t) : null;
  });
  const workingDir = () => state.cwd || currentThread()?.worktree?.path || currentThread()?.cwd || "";
  const isGuestRoam = () => currentThread()?.roamingRole === "guest";
  const pinned = () => (rootId() ? isTabPinned(rootId()!) : false);

  const startRename = () => {
    const t = currentThread();
    if (!t || t.subagent) return;
    setDraft(state.title || t.title || "");
    setEditing(true);
  };

  const commitRename = async () => {
    const t = currentThread();
    const next = draft().trim();
    setEditing(false);
    if (!t || !next || next === (state.title || t.title)) return;
    try {
      await api.renameThread(t.id, next);
      setState((s) => {
        if (s.currentId === t.id) s.title = next;
        const item = s.threads.find((x) => x.id === t.id);
        if (item) item.title = next;
      });
    } catch (err) {
      void message(String(err), { kind: "error" });
    }
  };

  const toggleStar = async () => {
    const t = currentThread();
    if (!t || t.roamingRole) return;
    const starred = !t.starred;
    setState((s) => {
      const item = s.threads.find((x) => x.id === t.id);
      if (item) item.starred = starred;
    });
    try {
      await api.setThreadStarred(t.id, starred);
      void refreshThreads();
    } catch (err) {
      setState((s) => {
        const item = s.threads.find((x) => x.id === t.id);
        if (item) item.starred = !starred;
      });
      void message(String(err), { kind: "error" });
    }
  };

  return (
    <Show when={currentThread()}>
      {(thread) => (
        <section class={["current-session-card", { collapsed: collapsed() }]} aria-label="当前会话信息">
          <div class="csc-head">
            <button
              type="button"
              class="csc-collapse-btn"
              title={collapsed() ? "展开当前会话详情" : "收起当前会话详情"}
              onClick={() => setCollapsed((v) => !v)}
            >
              <IconChevron size={12} open={!collapsed()} />
              <span class="csc-eyebrow">当前会话</span>
            </button>
            <div class="csc-head-actions">
              <Show when={!thread().subagent}>
                <button
                  type="button"
                  class="csc-mini-btn"
                  title="重命名当前会话"
                  onClick={startRename}
                >
                  <IconPencil size={12} />
                </button>
              </Show>
              <Show when={rootId()}>
                <button
                  type="button"
                  class={["csc-mini-btn", { active: pinned() }]}
                  title={pinned() ? "取消固定标签" : "固定标签"}
                  onClick={() => togglePinTab(rootId()!)}
                >
                  <IconPin size={12} filled={pinned()} />
                </button>
              </Show>
              <Show when={!thread().roamingRole}>
                <button
                  type="button"
                  class={["csc-mini-btn", { active: !!thread().starred }]}
                  title={thread().starred ? "取消星标" : "加星标"}
                  onClick={() => void toggleStar()}
                >
                  <IconStar size={12} filled={!!thread().starred} />
                </button>
              </Show>
            </div>
          </div>

          <div class="csc-title-row">
            <ThreadKindIcon thread={thread()} size={15} class="csc-kind-icon" />
            <Show
              when={!editing()}
              fallback={
                <input
                  class="csc-title-input"
                  value={draft()}
                  onInput={(e) => setDraft(e.currentTarget.value)}
                  onBlur={() => void commitRename()}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void commitRename();
                    if (e.key === "Escape") setEditing(false);
                  }}
                  ref={(el) => queueMicrotask(() => { el.focus(); el.select(); })}
                />
              }
            >
              <span class="csc-title" onDblClick={startRename} title={state.title || thread().title}>
                {state.title || thread().title || "未命名会话"}
              </span>
            </Show>
          </div>

          <Show when={!collapsed()}>
            <div class="csc-meta-grid">
              <div class="csc-meta-row" title={workingDir()}>
                <span class="csc-meta-dot" style={{ background: projectColor(projectKey()) }} />
                <span class="csc-meta-proj">{projectShortName(projectKey())}</span>
                <span class="csc-meta-path">{workingDir()}</span>
              </div>
              <div class="csc-pills">
                <Show when={badge()}>
                  {(b) => <span class="csc-pill kind">{bridge()?.cliLabel || b().label}</span>}
                </Show>
                <Show when={bridge()?.modelLabel || (!thread().terminalThread && (state.model || thread().model))}>
                  <span class="csc-pill model" title="当前模型">
                    {bridge()?.modelLabel || state.model || thread().model}
                  </span>
                </Show>
                <Show when={thread().worktree?.branch}>
                  <span class="csc-pill branch" title={`worktree 分支：${thread().worktree!.branch}`}>
                    <IconGitBranch size={10} />
                    {thread().worktree!.branch}
                  </span>
                </Show>
                <Show when={bridge()?.kind === "chat" && (bridge()?.worldlineCount ?? 0) > 0}>
                  <span class="csc-pill worldline">时间线 {bridge()!.worldlineCount}</span>
                </Show>
                <Show when={bridge()?.tokensLabel}>
                  <span class="csc-pill tokens">{bridge()!.tokensLabel}</span>
                </Show>
                <Show when={thread().roamingRole}>
                  <span class="csc-pill roam">
                    <IconBroadcast size={10} />
                    {thread().roamingRole === "guest"
                      ? `漫游 @${thread().roamingPeerName ?? "队友"}`
                      : `代执行 · ${thread().roamingPeerName ?? "队友"}`}
                  </span>
                </Show>
              </div>
            </div>

            {/* 关联 Stage / 子 Agent 快速切换 */}
            <Show when={(status()?.members.length ?? 0) > 1}>
              <div class="csc-stages">
                <span class="csc-stages-label">阶段与分身</span>
                <div class="csc-stages-list">
                  <For each={status()!.members}>
                    {(member) => (
                      <button
                        type="button"
                        class={[
                          "csc-stage-chip",
                          {
                            active: state.currentId === member.id,
                            running: !!state.running[member.id],
                            subagent: !!member.subagent,
                          },
                        ]}
                        title={member.title}
                        onClick={() => void activateTab(member.id, { exactThread: true })}
                      >
                        <span>{stageLabel(member, rootId()!)}</span>
                        <Show when={(state.unreadTurns[member.id] ?? 0) > 0 && state.currentId !== member.id}>
                          <span class="csc-stage-unread">{state.unreadTurns[member.id]}</span>
                        </Show>
                      </button>
                    )}
                  </For>
                </div>
              </div>
            </Show>

            {/* 聊天与终端专属快捷操作 */}
            <div class="csc-actions">
              <Show when={status()?.running}>
                <button
                  type="button"
                  class="csc-action-btn danger"
                  title="停止当前任务"
                  onClick={() => {
                    if (bridge()?.stopTask) bridge()!.stopTask!();
                    else void stopThreadTask(thread().id);
                  }}
                >
                  <IconStop size={12} />
                  停止任务
                </button>
              </Show>

              <Show when={bridge()?.kind === "chat" && bridge()?.canWorldline && bridge()?.toggleWorldline}>
                <button
                  type="button"
                  class={["csc-action-btn", { active: !!bridge()?.worldlineOpen }]}
                  title={bridge()?.worldlineOpen ? "收起分支时间线" : "打开分支时间线"}
                  onClick={() => {
                    bridge()!.toggleWorldline!();
                    closeRailPanel();
                  }}
                >
                  <IconStopwatch size={12} />
                  {bridge()?.worldlineOpen ? "收起时间线" : "分支时间线"}
                </button>
              </Show>

              <Show when={bridge()?.canResumeCli && bridge()?.resumeCliSession}>
                <button
                  type="button"
                  class="csc-action-btn"
                  title="重新拉起并恢复当前 CLI 会话"
                  onClick={() => {
                    bridge()!.resumeCliSession!();
                    closeRailPanel();
                  }}
                >
                  <IconRefresh size={12} />
                  CLI 恢复
                </button>
              </Show>

              <Show when={workingDir() && !isGuestRoam()}>
                <button
                  type="button"
                  class="csc-action-btn"
                  title="在外部终端中打开当前目录"
                  onClick={() => void api.openInTerminal(workingDir()).catch((e) => showToast(String(e)))}
                >
                  <IconTerminal size={12} />
                  外部终端
                </button>
                <button
                  type="button"
                  class="csc-action-btn"
                  title="在资源管理器中打开当前目录"
                  onClick={() => void api.openInExplorer(workingDir()).catch((e) => showToast(String(e)))}
                >
                  <IconFolder size={12} />
                  资源管理器
                </button>
              </Show>

              <Show when={bridge()?.canToggleWorkspace && bridge()?.toggleWorkspace}>
                <button
                  type="button"
                  class={["csc-action-btn", { active: !!bridge()?.workspaceOpen }]}
                  title={bridge()?.workspaceOpen ? "收起右侧工作区栏" : "打开右侧工作区栏"}
                  onClick={() => {
                    bridge()!.toggleWorkspace!();
                    closeRailPanel();
                  }}
                >
                  <IconPanelRight size={12} />
                  {bridge()?.workspaceOpen ? "收起侧栏" : "文件/产物"}
                </button>
              </Show>

              <Show when={bridge()?.canFork && bridge()?.forkSession}>
                <button
                  type="button"
                  class="csc-action-btn"
                  title="Fork 整条会话"
                  onClick={() => {
                    closeRailPanel();
                    bridge()!.forkSession!();
                  }}
                >
                  <IconCopy size={12} />
                  Fork
                </button>
              </Show>

              <Show when={bridge()?.exportSession}>
                <button
                  type="button"
                  class="csc-action-btn"
                  disabled={bridge()?.exportBusy}
                  title="导出会话 ZIP"
                  onClick={() => bridge()!.exportSession!()}
                >
                  <IconDownload size={12} />
                  {bridge()?.exportBusy ? "导出中…" : "导出"}
                </button>
              </Show>

              <Show when={bridge()?.canShare && bridge()?.openShare}>
                <button
                  type="button"
                  class="csc-action-btn"
                  title="线索与 Flow 分享"
                  onClick={() => {
                    closeRailPanel();
                    bridge()!.openShare!();
                  }}
                >
                  <IconShare size={12} />
                  Flow
                </button>
              </Show>
            </div>
          </Show>
        </section>
      )}
    </Show>
  );
}
