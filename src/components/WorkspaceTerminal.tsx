import { createEffect, createSignal, onSettled, Show, untrack } from "solid-js";
import { isMobileViewport, isTouchDevice } from "../responsive";
import { attachTerminal, closeTerminalTab, createTerminalTab, getTerminalGroup, sendTerminalKeySteps, setTerminalGroupFontSize, type TerminalTab } from "../terminalSessions";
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

export default function WorkspaceTerminal(props: {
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
    initCommand: props.initCommand,
    fontSize: props.fontSize,
    altScreen: props.altScreen,
  });
  const add = (allowResume = false, attachOnly = false) => {
    if (group.tabs().length > 0) return;
    try { setError(""); createTerminalTab(group, props.threadId ?? null, props.cwd, { ...tabOptions(), allowResume, attachOnly }); }
    catch (error) { setError(String(error)); }
  };
  const restart = () => {
    const current = active();
    if (current) {
      void closeTerminalTab(group, current)
        .then(() => {
          if (!group.tabs().length) add(true, current.mirror);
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
  onSettled(() => { if (!group.tabs().length) add(true); });
  return <section class="workspace-terminal" aria-label="交互式终端">
    <Show when={error() || active()?.error()}><p class="workspace-error" role="alert">{error() || active()?.error()}</p></Show>
    <Show keyed when={active()} fallback={<div class="workspace-empty"><button onClick={() => add(true)}>启动终端</button></div>}>
      {tab => <TerminalSurface tab={tab} autoFocus={props.autoFocus} freezeFit={props.freezeFit} />}
    </Show>
    <Show when={!props.hideStatus}>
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
