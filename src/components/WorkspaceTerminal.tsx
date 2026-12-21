import { createEffect, createSignal, onCleanup, onSettled, Show, untrack } from "solid-js";
import { confirm } from "@tauri-apps/plugin-dialog";
import { state } from "../store";
import { holdTerminalPromptQueue } from "../terminalPromptQueue";
import { isStarlinkActive } from "../starlink/bridge";
import { canStartHistoryTerminal, savedCli, editHostTab, hostTabSession, hostWindowTabs, hostWindowTarget } from "../starlink/windowTabs";
import { isMobileViewport, isTouchDevice } from "../responsive";
import { attachTerminal, closeTerminalTab, createTerminalTab, ensureTerminalTabStarted, getTerminalGroup, sendTerminalKeySteps, setTerminalGroupFontSize, retryMirroredTerminal, type TerminalCliKind, type TerminalTab } from "../terminalSessions";
import "@xterm/xterm/css/xterm.css";
import "./WorkspaceTerminal.css";

function TerminalSurface(props: { tab: TerminalTab; autoFocus?: boolean; freezeFit?: boolean }) {
  let host!: HTMLDivElement;
  createEffect(
    () => [props.tab, !!props.freezeFit, props.autoFocus !== false] as const,
    ([tab, freezeFit, autoFocus]) => attachTerminal(tab, host, { autoFocus, freezeFit }),
  );
  return (
    <div
      ref={host}
      class="workspace-terminal-surface"
      role="tabpanel"
      aria-label={props.tab.title()}
      onMouseDown={(event) => {
        if (props.freezeFit) return;
        const target = event.target as HTMLElement | null;
        if (target === host) {
          event.preventDefault();
          props.tab.terminal.focus();
        }
      }}
      onContextMenu={(event) => {
        if (props.freezeFit) return;
        event.preventDefault();
        if (props.tab.terminal.hasSelection() && navigator.clipboard) {
          void navigator.clipboard
            .writeText(props.tab.terminal.getSelection())
            .then(() => props.tab.terminal.clearSelection())
            .catch((error) => props.tab.setError(String(error)));
        }
      }}
    />
  );
}
export type TerminalAgentTone = "idle" | "running" | "waiting" | "done" | "error";

function canStart(tab: TerminalTab) {
  return !!tab.threadId && !tab.disposed && tab.mirrorState() === "missing" && !!tab.target &&
    tab.target === hostWindowTarget() && canStartHistoryTerminal(tab.threadId);
}

// Standalone history has no authoritative window. It retains its explicit
// launch flow. A window-backed viewer never replaces its mirror with a creator.
export async function confirmRemoteStart(tab: TerminalTab, cli: boolean) {
  if (!canStart(tab)) return false;
  const ok = await confirm(cli
    ? "将在目标电脑上按此会话的原配置启动 CLI，并尝试恢复保存的会话。"
    : "将在目标电脑上启动新终端，并执行此会话配置的启动命令。", {
    title: cli ? "恢复 CLI 会话" : "启动新终端", kind: "warning", okLabel: "确认启动", cancelLabel: "取消",
  });
  return ok && canStart(tab);
}

export function RemoteTerminalNotice(props: { tab: TerminalTab; cli?: boolean; start: () => void }) {
  const [busy, setBusy] = createSignal(false);
  const [failure, setFailure] = createSignal("");
  let disposed = false;
  onCleanup(() => { disposed = true; });
  const recovery = () => {
    const { threadId, target } = props.tab;
    const snapshot = hostWindowTabs();
    if (!threadId || !target || target !== hostWindowTarget() || props.tab.disposed ||
        props.tab.mirrorState() !== "missing" || !snapshot?.canResumeTerminal || !hostTabSession()) return;
    const item = snapshot.tabs.find(t => t.threadId === threadId);
    const meta = state.threads.find(t => t.id === threadId);
    const cfg = meta?.terminalConfig;
    if (!item || !meta?.terminalThread || !cfg || meta.roamingRole === "guest" || meta.subagent) return;
    const mode = cfg.mode ?? "command";
    if (mode === "command") {
      if (props.cli || cfg.initCommand?.trim() || cfg.args?.length) return;
      return { snapshot, item, mode, binding: null };
    }
    const cli = savedCli(meta);
    if (props.cli && cli) return { snapshot, item, mode: cli.mode, binding: cli.binding };
  };
  const resume = async () => {
    const plan = recovery();
    if (busy() || !plan) return;
    setBusy(true);
    setFailure("");
    try {
      const ok = await confirm(props.cli
        ? "将在目标电脑上按原配置恢复这条 CLI 会话。已有进程将直接连接，不会重发之前的输入。"
        : "原 Shell 进程已退出。将在目标电脑上的同一标签启动新 Shell，不会重放之前的命令。", {
        title: props.cli ? "恢复目标机 CLI" : "启动目标机终端", kind: "warning",
        okLabel: "确认启动", cancelLabel: "取消",
      });
      if (!ok || disposed) return;
      const current = recovery();
      if (current?.snapshot !== plan.snapshot || current.mode !== plan.mode || current.binding !== plan.binding) {
        setFailure("目标标签或连接已变化，请重新确认");
        return;
      }
      const { rootId, threadId } = plan.item;
      if (props.cli) holdTerminalPromptQueue(threadId);
      await editHostTab(plan.snapshot, rootId, threadId, {
        kind: "resumeTerminal", mode: plan.mode, binding: plan.binding,
      });
      if (!disposed && props.tab.mirrorState() === "missing") retryMirroredTerminal(props.tab);
    } catch (error) {
      if (!disposed) setFailure(error instanceof Error ? error.message : String(error));
    } finally {
      if (!disposed) setBusy(false);
    }
  };
  const label = () => {
    if (failure()) return failure();
    if (busy()) return "正在请求目标机启动终端…";
    if (props.tab.mirrorState() === "ambiguous") return "无法确定对应的终端，请在目标电脑检查";
    if (props.tab.mirrorState() === "offline") return "暂时无法连接目标机终端";
    if (!recovery() && !canStart(props.tab)) {
      const snapshot = hostWindowTabs();
      if (!snapshot?.canResumeTerminal) return "目标机终端未运行，请在目标电脑启动后重连";
      if (!snapshot.tabs.some(t => t.threadId === props.tab.threadId)) return "目标机终端未运行，请先打开对应的目标标签";
      if (!props.cli) return "目标机终端未运行，自定义启动命令需在目标电脑确认";
      return "目标机终端未运行，缺少可续接的原会话或账号绑定。可查看历史，或在目标电脑确认后重连。";
    }
    return props.cli ? "目标机终端未运行，可查看会话记录" : "目标机终端未运行";
  };
  return <div class="remote-terminal-notice" role="status">
    <span>{label()}</span>
    <button type="button" class="btn secondary" disabled={busy()} title="仅连接已有进程，不启动终端"
      onClick={() => retryMirroredTerminal(props.tab)}>重连终端</button>
    <Show when={recovery()} fallback={
      <Show when={canStart(props.tab)}>
        <button type="button" class="btn secondary" onClick={props.start}>{props.cli ? "恢复 CLI 会话" : "启动新终端"}</button>
      </Show>
    }>
      <button type="button" class="btn primary" disabled={busy()} onClick={() => void resume()}>
        {props.cli ? "恢复目标机 CLI" : "启动目标机终端"}
      </button>
    </Show>
  </div>;
}

export default function WorkspaceTerminal(props: {
  cliKind?: TerminalCliKind | null;
  threadId?: string;
  cwd: string;
  initCommand?: string;
  altScreen?: boolean;
  autoFocus?: boolean;
  freezeFit?: boolean;
  hideStatus?: boolean;
  statusSummary?: string;
  agentStateLabel?: string;
  agentStateTone?: TerminalAgentTone;
  fontSize?: number;
}) {
  const group = untrack(() => getTerminalGroup(props.threadId ? `thread:${props.threadId}` : "home"));
  const [error, setError] = createSignal("");
  const active = () => group.tabs()[0];
  const showingAgentState = () => {
    const tab = active();
    return !!tab && tab.status() === "running" && !tab.error() && !!props.agentStateLabel;
  };
  const statusLabel = () => {
    const tab = active();
    if (!tab) return "无终端";
    const status = tab.status();
    if (status === "error") return tab.mirror ? "连接失败" : "启动失败";
    if (tab.error()) return "错误";
    if (status === "running" && props.agentStateLabel) return props.agentStateLabel;
    return { starting: "启动中", running: "运行中", exited: "已退出" }[status];
  };
  const tabOptions = () => ({
    expectedCli: props.cliKind,
    initCommand: props.initCommand,
    fontSize: props.fontSize,
    altScreen: props.altScreen,
  });
  const add = (allowResume = false, attachOnly = false, confirmedStart = false) => {
    if (group.peekTabs().some(tab => !tab.disposed)) return;
    try { setError(""); createTerminalTab(group, props.threadId ?? null, props.cwd, { ...tabOptions(), allowResume, attachOnly, confirmedStart }); }
    catch (error) { setError(String(error)); }
  };
  let disposed = false;
  onCleanup(() => {
    disposed = true;
    // 若视图在 createTerminalTab 之后、TerminalSurface 挂载之前就被切走，兜底 headless 启动 PTY。
    if (props.threadId && !isStarlinkActive() && !hostWindowTarget()) {
      const tab = group.peekTabs().find(item => !item.disposed);
      if (tab && !tab.disposed && !tab.ready) {
        void ensureTerminalTabStarted(tab).catch(() => {});
      }
    }
  });
  const startRemote = async () => {
    const tab = active();
    if (!tab || !await confirmRemoteStart(tab, false) || disposed || tab !== active() || tab.threadId !== props.threadId) return;
    await closeTerminalTab(group, tab);
    if (!disposed && tab.threadId === props.threadId && tab.target === hostWindowTarget()) add(true, false, true);
  };
  const restart = () => {
    const current = active();
    if (current) {
      void closeTerminalTab(group, current)
        .then(() => {
          if (!group.peekTabs().some(item => !item.disposed)) add(true, current.mirror);
        })
        .catch(error => setError(String(error)));
    } else {
      add(true);
    }
  };
  createEffect(() => props.fontSize, size => {
    if (typeof size === "number" && Number.isFinite(size)) untrack(() => setTerminalGroupFontSize(group, size));
  });
  createEffect(() => !!props.altScreen, enabled => {
    if (enabled) untrack(() => {
      for (const tab of group.tabs()) if (!tab.disposed && !tab.altScreen) tab.setAltScreen(true);
    });
  });
  const initSummary = () => {
    if (props.statusSummary) return props.statusSummary;
    const firstLine = (props.initCommand ?? "").split(/\r?\n/).map(line => line.trim()).find(Boolean) ?? "";
    if (!firstLine) return "终端配置可在设置中修改";
    return `默认命令：${firstLine.length > 28 ? `${firstLine.slice(0, 28)}…` : firstLine}`;
  };
  const sendQuickKey = (seq: string) => {
    const tab = active();
    if (!tab) return;
    // 原样写入单次按键。走提示词发送路径会自动追加回车并触发粘贴模式。
    if (tab.terminal.modes.applicationCursorKeysMode && seq.startsWith("\x1b[")) {
      seq = "\x1bO" + seq.slice(2);
    }
    void sendTerminalKeySteps(tab, [{ kind: "bytes", bytes: new TextEncoder().encode(seq) }]);
    tab.terminal.focus();
  };
  onSettled(() => { if (!group.peekTabs().some(item => !item.disposed)) add(true); });
  return <section class="workspace-terminal" aria-label="交互式终端">
    <Show when={error() || active()?.error()}><p class="workspace-error" role="alert">{error() || active()?.error()}</p></Show>
    <Show when={!props.hideStatus && active()?.mirrorState() && active()} keyed>
      {tab => <RemoteTerminalNotice tab={tab} start={() => void startRemote()} />}
    </Show>
    <Show keyed when={active()} fallback={<div class="workspace-empty"><button onClick={() => add(true)}>启动终端</button></div>}>
      {tab => <TerminalSurface tab={tab} autoFocus={props.autoFocus} freezeFit={props.freezeFit} />}
    </Show>
    <Show when={!props.hideStatus && !active()?.mirrorState()}>
      <div class="workspace-terminal-status">
        <span title={active()?.cwd || props.cwd}>{active()?.cwd || props.cwd || "默认目录"}</span>
        <span
          class={[
            "workspace-terminal-state",
            showingAgentState() && props.agentStateTone ? `tone-${props.agentStateTone}` : "",
          ]}
          role="status"
        >
          {statusLabel()}
        </span>
        <span title={props.statusSummary || props.initCommand?.trim() || "终端配置可在设置中修改"}>{initSummary()}</span>
        <span class="workspace-terminal-status-actions">
          <Show when={active()?.status() === "exited" || active()?.status() === "error"}>
            <button type="button" class="workspace-status-btn" aria-label={active()?.mirror ? "重连终端" : "重启终端"}
              title={active()?.mirror ? "重新连接目标机已有终端" : "重新启动当前终端"} onClick={restart}>
              {active()?.mirror ? "重连" : "重启"}
            </button>
          </Show>
          <button type="button" class="workspace-status-btn" aria-label="清空终端显示" disabled={!active()} onClick={() => { active()?.terminal.clear(); active()?.terminal.focus(); }}>清空</button>
        </span>
      </div>
    </Show>
    <Show when={(isMobileViewport() || isTouchDevice()) && active()?.status() === "running"}>
      <div class="terminal-mobile-keys" role="toolbar" aria-label="终端快捷按键">
        <button type="button" onClick={() => sendQuickKey("\x1b")}>Esc</button>
        <button type="button" onClick={() => sendQuickKey("\x03")}>Ctrl+C</button>
        <button type="button" onClick={() => sendQuickKey("\t")}>Tab</button>
        <button type="button" onClick={() => sendQuickKey("\x1b[A")} aria-label="上方向键">↑</button>
        <button type="button" onClick={() => sendQuickKey("\x1b[B")} aria-label="下方向键">↓</button>
        <button type="button" onClick={() => sendQuickKey("\x1b[D")} aria-label="左方向键">←</button>
        <button type="button" onClick={() => sendQuickKey("\x1b[C")} aria-label="右方向键">→</button>
        <button type="button" onClick={() => sendQuickKey("\r")}>Enter</button>
      </div>
    </Show>
  </section>;
}
