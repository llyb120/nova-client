import { confirm } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, flush, For, onCleanup, onSettled, Show } from "solid-js";
import { createStore, reconcile, snapshot } from "solid-js";
import { api, type McpServerProbeResult } from "../ipc";
import {
  APIS,
  configFromDraft,
  contextPreview,
  directoryFor,
  pairedModelId,
  editModelField,
  fieldOrigin,
  connectionViewKey,
  captureSavedEndpointObservations,
  savedEndpointCaps,
  type SavedEndpointObservations,
  createHttpMcpStarterDraft,
  createStdioMcpStarterDraft,
  draftFromConfig,
  hasVariants,
  importMcpServersFromJson,
  isLocalPreset,
  agyProviderOptions,
  isAgyProvider,
  validateAgyOptions,
  mcpDraftFromForm,
  mcpFormFromDraft,
  mcpServerDrafts,
  mcpServersFromDrafts,
  mcpServerSummary,
  modelDraft,
  outputPreview,
  parseContextTokens,
  parseMcpServer,
  providerDraft,
  serializeProvider,
  validate,
  validateMcpServerDraft,
  type Kv,
  type LyraDraft,
  type McpServerDraft,
  type McpServerFormState,
  type McpTransportKind,
  type ModelDraft,
  type Preset,
  type ProviderDraft,
} from "../lyraConfig";
import { effortRank } from "../modelEfforts";
import { AgyProviderSettings } from "./AgyProviderSettings";

const LOGIN_PRESETS = new Set(["codebuddy"]);
/** 可在 Nova 里网页登录的预设。 */
const WEB_LOGIN = LOGIN_PRESETS;

/** CodeBuddy 仅用 Nova 登录（国内站/国际站）；其它预设可复用本机登录。新添加且未登录时自动发起。 */
function LocalLogin(props: { preset: string; autoStart: boolean; onLoggedIn: () => void }) {
  const novaLoginOnly = () => props.preset === "codebuddy";
  const [status, setStatus] = createSignal<{ ok: boolean; error?: string } | null>(null);
  const [site, setSite] = createSignal("cn");
  const loginPreset = () => props.preset;
  const [waiting, setWaiting] = createSignal(false);
  const [error, setError] = createSignal("");
  let cancelled = false;
  onCleanup(() => (cancelled = true));
  const check = async () => {
    const preset = loginPreset();
    const next = await api.lyraLoginStatus(preset).catch((e) => ({ ok: false, error: String(e) }));
    if (preset === loginPreset()) setStatus(next);
    return next.ok;
  };
  const login = async () => {
    setError("");
    setWaiting(true);
    cancelled = false;
    try {
      const { state, url } = await api.lyraLoginStart(loginPreset(), site());
      await api.openUrl(url);
      // 与 CLI 一致：最多等 5 分钟。
      for (const end = Date.now() + 5 * 60_000; Date.now() < end && !cancelled; ) {
        await new Promise((r) => setTimeout(r, 1500));
        if (!cancelled && (await api.lyraLoginPoll(loginPreset(), site(), state))) {
          if (await check()) props.onLoggedIn();
          return;
        }
      }
      if (!cancelled) setError("登录超时，请重试");
    } catch (e) {
      setError(String(e));
    } finally {
      setWaiting(false);
    }
  };
  onSettled(() => {
    void check().then(ok => { if (!ok && props.autoStart && WEB_LOGIN.has(props.preset)) void login(); });
  });
  return (
    <div class="lyra-fetch">
      <span class="field-hint" role="status">
        {waiting()
          ? "已在浏览器打开登录页，完成登录后自动继续…"
          : status() === null ? "检查登录状态…"
          : status()!.ok ? (novaLoginOnly() ? "已认证，使用 Nova 原生直连，不读取本机 CLI 或桌面端。" : "已登录（优先使用本机 CLI 登录）。")
          : novaLoginOnly() ? "未登录：请用浏览器登录，无需安装 CLI 或桌面端。"
          : WEB_LOGIN.has(props.preset) ? "未登录：本机没有可用的 CLI 登录，可直接用浏览器登录。"
          : `未登录：${status()!.error ?? ""}`}
        <Show when={error()}><span class="lyra-error"> {error()}</span></Show>
      </span>
      <Show when={WEB_LOGIN.has(props.preset) && (novaLoginOnly() || !status()?.ok)}>
        <div style={{ display: "flex", gap: "8px" }}>
          <Show when={novaLoginOnly()}>
            <select class="field-input" aria-label="登录站点" value={site()} disabled={waiting()} onChange={(e) => {
              setSite(e.currentTarget.value);
              setStatus(null);
              setError("");
              void check();
            }}>
              <option value="cn">CodeBuddy 国内站</option>
              <option value="intl">CodeBuddy 国际站</option>
            </select>
          </Show>
          <Show when={waiting()} fallback={<button type="button" class="btn secondary" onClick={() => void login()}>{status()?.ok ? "重新登录" : "登录"}</button>}>
            <button type="button" class="btn secondary" onClick={() => (cancelled = true)}>取消</button>
          </Show>
        </div>
      </Show>
    </div>
  );
}

function KvEditor(props: {
  title: string;
  hint: string;
  rows: Kv[];
  keyPlaceholder: string;
  valuePlaceholder: string;
  onChange: (fn: (rows: Kv[]) => void) => void;
}) {
  return (
    <div class="field">
      <span class="field-label">{props.title}</span>
      <span class="field-hint">{props.hint}</span>
      <div class="session-shortcut-list">
        <For keyed={false} each={props.rows}>
          {(row, i) => (
            <div class="session-shortcut-row env-var-row">
              <input
                class="field-input"
                placeholder={props.keyPlaceholder}
                aria-label={`${props.title}名称`}
                value={row().key}
                onInput={(e) => props.onChange((rows) => (rows[i].key = e.currentTarget.value))}
              />
              <input
                class="field-input"
                placeholder={props.valuePlaceholder}
                aria-label={`${props.title}值`}
                value={row().value}
                onInput={(e) => props.onChange((rows) => (rows[i].value = e.currentTarget.value))}
              />
              <button type="button" class="btn secondary" onClick={() => props.onChange((rows) => rows.splice(i, 1))}>
                删除
              </button>
            </div>
          )}
        </For>
      </div>
      <button
        type="button"
        class="btn secondary"
        style={{ "align-self": "flex-start" }}
        onClick={() => props.onChange((rows) => rows.push({ key: "", value: "" }))}
      >
        添加
      </button>
    </div>
  );
}

type McpRowEntry = McpServerDraft & { _uid: number };

type McpCardProbeState =
  | { kind: "idle" }
  | { kind: "connecting" }
  | { kind: "stale"; previous?: McpServerProbeResult }
  | { kind: "result"; result: McpServerProbeResult };

const MCP_ERROR_CODE_LABELS: Record<string, string> = {
  config_invalid: "配置无效",
  env_missing: "缺少环境变量",
  spawn_failed: "启动失败",
  timeout: "连接超时",
  handshake_failed: "握手失败",
  http_error: "HTTP 错误",
  protocol_error: "协议不兼容",
  internal_error: "检测异常",
};

function effectiveMcpName(row: McpServerDraft): string {
  if (row.name.trim()) return row.name;
  try {
    return parseMcpServer(row.json).name ?? "";
  } catch {
    return "";
  }
}

function emptyMcpForm(name = ""): McpServerFormState {
  return {
    name,
    enabled: true,
    transport: "stdio",
    command: "",
    args: [],
    cwd: "",
    env: [],
    url: "",
    headers: [],
    useProxy: false,
    startupTimeoutMs: "",
    requestTimeoutMs: "",
    readOnlyTools: [],
    extraFields: {},
  };
}

function McpServerCard(props: {
  row: () => McpRowEntry;
  index: () => number;
  allRows: () => McpServerDraft[];
  probe: () => McpCardProbeState;
  initiallyOpen: boolean;
  onUpdateDraft: (next: McpServerDraft, options?: { preserveProbe?: boolean; resetDisabled?: boolean }) => void;
  onTest: () => void;
  onRemove: () => void;
}) {
  const initialRow = props.row();
  const initialForm = mcpFormFromDraft(initialRow);
  const [mode, setMode] = createSignal<"form" | "json">(initialForm ? "form" : "json");
  const [modeHint, setModeHint] = createSignal("");
  const [readOnlyInput, setReadOnlyInput] = createSignal("");
  const [form, setForm] = createStore<McpServerFormState>(initialForm ?? emptyMcpForm(initialRow.name));
  let lastSyncedJson = initialRow.json;
  let lastSyncedName = initialRow.name;

  createEffect(
    () => [props.row().name, props.row().json] as const,
    ([nextName, nextJson]) => {
      if (nextJson === lastSyncedJson && nextName === lastSyncedName) return;
      lastSyncedJson = nextJson;
      lastSyncedName = nextName;
      const nextForm = mcpFormFromDraft({ name: nextName, json: nextJson });
      if (nextForm) {
        setForm(reconcile(nextForm));
        setModeHint("");
      }
    },
  );

  const parsed = createMemo(() => {
    try {
      return parseMcpServer(props.row().json);
    } catch {
      return null;
    }
  });
  const summary = createMemo(() => mcpServerSummary(props.row()));
  const displayName = () => props.row().name.trim() || parsed()?.name || "未命名服务器";
  const enabled = () => summary().enabled;
  const cardError = createMemo(() => validateMcpServerDraft(props.row(), props.allRows(), props.index()));

  const readOnlySet = createMemo(() => {
    const server = parsed()?.server;
    const list = Array.isArray(server?.readOnlyTools)
      ? server.readOnlyTools.filter((tool: unknown): tool is string => typeof tool === "string")
      : [];
    return new Set(list);
  });

  const connectedResult = createMemo(() => {
    const state = props.probe();
    return state.kind === "result" && state.result.status === "connected" ? state.result : null;
  });

  const errorResult = createMemo(() => {
    const state = props.probe();
    return state.kind === "result" && state.result.status === "error" ? state.result : null;
  });

  const statusView = createMemo((): {
    tone: "connected" | "connecting" | "error" | "stale" | "disabled" | "idle";
    label: string;
    title: string;
  } => {
    const state = props.probe();
    if (state.kind === "connecting") {
      return { tone: "connecting", label: "连接中...", title: "正在握手并获取工具列表" };
    }
    if (state.kind === "result") {
      const res = state.result;
      if (res.status === "connected") {
        const ms = Math.max(0, Math.round(res.latencyMs));
        const info = res.serverInfo?.name
          ? `${res.serverInfo.name}${res.serverInfo.version ? ` v${res.serverInfo.version}` : ""}`
          : "MCP 服务器";
        return {
          tone: "connected",
          label: `已连接 · ${ms}ms`,
          title: `${info} · ${res.tools.length}${res.hasMoreTools ? "+" : ""} 个工具`,
        };
      }
      if (res.status === "error") {
        return { tone: "error", label: "连接失败", title: res.error || "连接失败" };
      }
      return { tone: "disabled", label: "已停用", title: "该服务器已停用，点击「测试连接」可单独验证" };
    }
    if (state.kind === "stale") {
      if (!enabled()) {
        return { tone: "disabled", label: "已停用", title: "该服务器已停用，点击「测试连接」可单独验证" };
      }
      return { tone: "stale", label: "配置已修改 · 点击测试", title: "配置已修改，点击「测试连接」验证最新设置" };
    }
    if (!enabled()) {
      return { tone: "disabled", label: "已停用", title: "该服务器已停用，点击「测试连接」可单独验证" };
    }
    return { tone: "idle", label: "未检测", title: "尚未检测连接状态" };
  });

  const editForm = (fn: (f: McpServerFormState) => void, options?: { preserveProbe?: boolean }) => {
    setForm(fn);
    const next = mcpDraftFromForm(snapshot(form));
    lastSyncedJson = next.json;
    lastSyncedName = next.name;
    props.onUpdateDraft(next, options);
  };

  const switchMode = (nextMode: "form" | "json") => {
    if (nextMode === mode()) return;
    if (nextMode === "form") {
      const parsedForm = mcpFormFromDraft(props.row());
      if (!parsedForm) {
        setModeHint("当前 JSON 无法解析为单个服务器对象，请先修正语法或结构后再切换到表单模式。");
        return;
      }
      setForm(reconcile(parsedForm));
      lastSyncedJson = props.row().json;
      lastSyncedName = props.row().name;
      setModeHint("");
      setMode("form");
    } else {
      setModeHint("");
      setMode("json");
    }
  };

  const switchTransport = (nextTransport: McpTransportKind) => {
    if (form.transport === nextTransport) return;
    editForm((f) => {
      f.transport = nextTransport;
    });
  };

  const toggleEnabled = () => {
    let value: { root: Record<string, any>; server: Record<string, any>; name?: string };
    try {
      value = parseMcpServer(props.row().json);
    } catch {
      return;
    }
    const nextEnabled = !enabled();
    value.server.enabled = nextEnabled;
    if (Object.hasOwn(value.server, "disabled")) value.server.disabled = !nextEnabled;
    props.onUpdateDraft(
      { name: props.row().name, json: JSON.stringify(value.root, null, 2) },
      { resetDisabled: !nextEnabled },
    );
  };

  const toggleReadOnlyTool = (toolName: string) => {
    const trimmed = toolName.trim();
    if (!trimmed) return;
    if (mode() === "form") {
      editForm(
        (f) => {
          const idx = f.readOnlyTools.indexOf(trimmed);
          if (idx >= 0) f.readOnlyTools.splice(idx, 1);
          else f.readOnlyTools.push(trimmed);
        },
        { preserveProbe: true },
      );
      return;
    }
    try {
      const value = parseMcpServer(props.row().json);
      const list: string[] = Array.isArray(value.server.readOnlyTools)
        ? value.server.readOnlyTools.filter((tool: unknown): tool is string => typeof tool === "string")
        : [];
      const idx = list.indexOf(trimmed);
      if (idx >= 0) list.splice(idx, 1);
      else list.push(trimmed);
      if (list.length > 0) value.server.readOnlyTools = list;
      else delete value.server.readOnlyTools;
      props.onUpdateDraft(
        { name: props.row().name, json: JSON.stringify(value.root, null, 2) },
        { preserveProbe: true },
      );
    } catch {
      // JSON 模式语法尚未合法时不强制修改。
    }
  };

  const addReadOnlyTool = () => {
    const tool = readOnlyInput().trim();
    if (!tool) return;
    if (!form.readOnlyTools.includes(tool)) {
      editForm((f) => {
        f.readOnlyTools.push(tool);
      }, { preserveProbe: true });
    }
    setReadOnlyInput("");
  };

  const extraKeys = () => Object.keys(form.extraFields);

  return (
    <details class="lyra-provider lyra-mcp-server" open={props.initiallyOpen}>
      <summary class="lyra-mcp-summary">
        <div class="lyra-mcp-head-main">
          <div class="lyra-mcp-head-top">
            <span class={`lyra-mcp-status ${statusView().tone}`} title={statusView().title}>
              <span class="lyra-mcp-dot" aria-hidden="true" />
              <span>{statusView().label}</span>
            </span>
            <strong class="lyra-mcp-name">{displayName()}</strong>
            <span class={`lyra-mcp-transport ${summary().transport}`}>
              {summary().transport === "http" ? "HTTP" : summary().transport === "stdio" ? "stdio" : "JSON"}
            </span>
            <Show when={connectedResult()}>
              {(res) => (
                <span class="lyra-count lyra-mcp-tool-count">
                  {res().tools.length}{res().hasMoreTools ? "+" : ""} 个工具
                </span>
              )}
            </Show>
          </div>
          <Show when={summary().endpoint}>
            <span class="lyra-mcp-endpoint" title={summary().endpoint}>{summary().endpoint}</span>
          </Show>
        </div>
        <div class="lyra-mcp-actions">
          <button
            type="button"
            class="btn secondary lyra-mcp-action-btn"
            disabled={props.probe().kind === "connecting"}
            aria-label={`测试连接 MCP 服务器 ${displayName()}`}
            onClick={(e) => {
              e.preventDefault();
              e.stopPropagation();
              props.onTest();
            }}
          >
            {props.probe().kind === "connecting" ? "测试中…" : "测试连接"}
          </button>
          <button
            type="button"
            class="btn secondary lyra-mcp-action-btn"
            disabled={!parsed()}
            aria-pressed={enabled() ? "true" : "false"}
            aria-label={`${enabled() ? "停用" : "启用"} MCP 服务器 ${displayName()}`}
            onClick={(e) => {
              e.preventDefault();
              e.stopPropagation();
              toggleEnabled();
            }}
          >
            {enabled() ? "已启用" : "已停用"}
          </button>
          <button
            type="button"
            class="link-btn lyra-del"
            aria-label={`删除 MCP 服务器 ${displayName()}`}
            onClick={(e) => {
              e.preventDefault();
              e.stopPropagation();
              props.onRemove();
            }}
          >
            删除
          </button>
        </div>
      </summary>
      <div class="lyra-provider-body lyra-mcp-body">
        <Show when={props.probe().kind === "connecting"}>
          <div class="lyra-mcp-probe-panel connecting" role="status">
            <span class="lyra-mcp-dot" aria-hidden="true" />
            <span>正在连接并获取可用工具列表…</span>
          </div>
        </Show>

        <Show when={props.probe().kind === "stale" && enabled()}>
          <div class="lyra-mcp-probe-panel stale" role="status">
            <span>配置已修改 · 点击测试以验证最新设置。</span>
            <button type="button" class="btn secondary lyra-mcp-inline-btn" onClick={() => props.onTest()}>
              立即测试
            </button>
          </div>
        </Show>

        <Show when={connectedResult()}>
          {(res) => (
            <div class="lyra-mcp-probe-panel connected">
              <div class="lyra-mcp-probe-meta">
                <span class="lyra-mcp-probe-title">
                  {res().serverInfo?.name
                    ? `${res().serverInfo!.name}${res().serverInfo!.version ? ` v${res().serverInfo!.version}` : ""}`
                    : "已连接"}
                </span>
                <Show when={res().protocolVersion}>
                  <span class="lyra-mcp-meta-chip">协议 {res().protocolVersion}</span>
                </Show>
                <span class="lyra-mcp-meta-chip">延迟 {Math.max(0, Math.round(res().latencyMs))}ms</span>
                <Show when={!enabled()}>
                  <span class="lyra-mcp-meta-chip muted">当前已停用（仅测试连通性）</span>
                </Show>
              </div>
              <Show
                when={res().tools.length > 0}
                fallback={<span class="field-hint">服务端已连接，但未返回任何可用工具。</span>}
              >
                <div class="lyra-mcp-tools-section">
                  <span class="field-hint">
                    可用工具（{res().tools.length}{res().hasMoreTools ? "+" : ""} 个）· 点击工具切换只读白名单
                  </span>
                  <div class="lyra-mcp-tools">
                    <For each={res().tools}>
                      {(tool) => {
                        const isReadOnly = () => readOnlySet().has(tool.name);
                        return (
                          <button
                            type="button"
                            class={{ "lyra-mcp-tool-chip": true, readonly: isReadOnly() }}
                            aria-pressed={isReadOnly() ? "true" : "false"}
                            title={tool.description ? `${tool.name}：${tool.description}` : tool.name}
                            onClick={() => toggleReadOnlyTool(tool.name)}
                          >
                            <span class="lyra-mcp-tool-name">{tool.name}</span>
                            <Show when={isReadOnly()}>
                              <span class="lyra-mcp-tool-ro">只读</span>
                            </Show>
                          </button>
                        );
                      }}
                    </For>
                  </div>
                  <Show when={res().hasMoreTools}>
                    <span class="field-hint">仅展示前 {res().tools.length} 个工具，服务端还有更多工具。</span>
                  </Show>
                </div>
              </Show>
            </div>
          )}
        </Show>

        <Show when={errorResult()}>
          {(res) => (
            <div class="lyra-mcp-probe-panel error" role="alert">
              <div class="lyra-mcp-probe-error-head">
                <div class="lyra-mcp-probe-meta">
                  <span class="lyra-mcp-probe-title">连接失败</span>
                  <Show when={res().errorCode}>
                    <span class="lyra-mcp-meta-chip error">
                      {MCP_ERROR_CODE_LABELS[res().errorCode!] ?? res().errorCode}
                    </span>
                  </Show>
                  <Show when={res().latencyMs > 0}>
                    <span class="lyra-mcp-meta-chip">{Math.round(res().latencyMs)}ms</span>
                  </Show>
                </div>
                <button type="button" class="btn secondary lyra-mcp-inline-btn" onClick={() => props.onTest()}>
                  重试连接
                </button>
              </div>
              <p class="lyra-mcp-probe-error-text">{res().error || "无法连接到 MCP 服务器，请检查配置后重试。"}</p>
            </div>
          )}
        </Show>

        <Show when={cardError()}>
          <div class="lyra-mcp-inline-error" role="alert">{cardError()}</div>
        </Show>

        <div class="lyra-mcp-mode-bar">
          <div class="lyra-mcp-seg" role="group" aria-label={`编辑模式 ${displayName()}`}>
            <button
              type="button"
              class={{ "lyra-mcp-seg-btn": true, active: mode() === "form" }}
              aria-pressed={mode() === "form" ? "true" : "false"}
              onClick={() => switchMode("form")}
            >
              表单模式
            </button>
            <button
              type="button"
              class={{ "lyra-mcp-seg-btn": true, active: mode() === "json" }}
              aria-pressed={mode() === "json" ? "true" : "false"}
              onClick={() => switchMode("json")}
            >
              JSON 模式
            </button>
          </div>
          <Show when={modeHint()}>
            <span class="field-hint lyra-error">{modeHint()}</span>
          </Show>
        </div>

        <Show when={mode() === "form"}>
          <div class="lyra-mcp-form">
            <div class="backend-fields">
              <label class="backend-field">
                <span class="field-label">服务器名称</span>
                <input
                  class="field-input"
                  aria-label={`服务器名称 ${props.index() + 1}`}
                  placeholder="如 filesystem、github"
                  value={form.name}
                  onInput={(e) => editForm((f) => { f.name = e.currentTarget.value; })}
                />
              </label>
              <div class="backend-field">
                <span class="field-label">传输方式</span>
                <div class="lyra-mcp-seg lyra-mcp-transport-seg" role="group" aria-label={`传输方式 ${displayName()}`}>
                  <button
                    type="button"
                    class={{ "lyra-mcp-seg-btn": true, active: form.transport === "stdio" }}
                    aria-pressed={form.transport === "stdio" ? "true" : "false"}
                    onClick={() => switchTransport("stdio")}
                  >
                    本地命令 (stdio)
                  </button>
                  <button
                    type="button"
                    class={{ "lyra-mcp-seg-btn": true, active: form.transport === "http" }}
                    aria-pressed={form.transport === "http" ? "true" : "false"}
                    onClick={() => switchTransport("http")}
                  >
                    远程服务 (HTTP)
                  </button>
                </div>
              </div>
            </div>

            <Show when={form.transport === "stdio"}>
              <label class="backend-field">
                <span class="field-label">启动命令 (command)</span>
                <input
                  class="field-input lyra-mcp-mono"
                  aria-label="启动命令 (command)"
                  placeholder="如 npx、uvx、node 或绝对可执行文件路径"
                  value={form.command}
                  onInput={(e) => editForm((f) => { f.command = e.currentTarget.value; })}
                />
              </label>

              <div class="field">
                <span class="field-label">命令参数 (args)</span>
                <span class="field-hint">每行一个参数，可直接包含空格，无需手动加引号。</span>
                <div class="lyra-mcp-args-list">
                  <For keyed={false} each={form.args}>
                    {(arg, ai) => (
                      <div class="lyra-mcp-arg-row">
                        <input
                          class="field-input lyra-mcp-mono"
                          aria-label={`命令参数 ${ai + 1}`}
                          placeholder="如 -y 或含空格的目录路径"
                          value={arg()}
                          onInput={(e) => editForm((f) => { f.args[ai] = e.currentTarget.value; })}
                        />
                        <button
                          type="button"
                          class="btn secondary lyra-mcp-arg-del"
                          aria-label={`删除参数 ${ai + 1}`}
                          onClick={() => editForm((f) => { f.args.splice(ai, 1); })}
                        >
                          ×
                        </button>
                      </div>
                    )}
                  </For>
                </div>
                <button
                  type="button"
                  class="btn secondary"
                  style={{ "align-self": "flex-start" }}
                  onClick={() => editForm((f) => { f.args.push(""); })}
                >
                  + 添加参数
                </button>
              </div>

              <label class="backend-field">
                <span class="field-label">工作目录 (cwd，可选)</span>
                <input
                  class="field-input lyra-mcp-mono"
                  aria-label="工作目录 (cwd)"
                  placeholder="绝对路径，留空默认使用会话初始目录"
                  value={form.cwd}
                  onInput={(e) => editForm((f) => { f.cwd = e.currentTarget.value; })}
                />
              </label>

              <KvEditor
                title="环境变量 (env)"
                hint="支持 {env:NAME} 引用宿主环境变量，避免明文写入密钥。"
                rows={form.env}
                keyPlaceholder="变量名，如 GITHUB_TOKEN"
                valuePlaceholder="值，如 {env:GITHUB_TOKEN}"
                onChange={(fn) => editForm((f) => fn(f.env))}
              />
            </Show>

            <Show when={form.transport === "http"}>
              <label class="backend-field">
                <span class="field-label">服务地址 (URL)</span>
                <input
                  class="field-input lyra-mcp-mono"
                  type="url"
                  aria-label="服务地址 (URL)"
                  placeholder="https://example.com/mcp"
                  value={form.url}
                  onInput={(e) => editForm((f) => { f.url = e.currentTarget.value; })}
                />
              </label>

              <KvEditor
                title="请求头 (headers)"
                hint="支持 {env:NAME} 引用环境变量，如 Bearer {env:MCP_TOKEN}；请勿覆盖 Host / Content-Type 等协议保留头。"
                rows={form.headers}
                keyPlaceholder="Header 名，如 Authorization"
                valuePlaceholder="值，如 Bearer {env:MCP_TOKEN}"
                onChange={(fn) => editForm((f) => fn(f.headers))}
              />

              <div class="field">
                <label class="backend-switch">
                  <input
                    type="checkbox"
                    aria-label="经过代理 (useProxy)"
                    checked={form.useProxy}
                    onChange={(e) => editForm((f) => { f.useProxy = e.currentTarget.checked; })}
                  />
                  <span>经过代理 (useProxy)</span>
                </label>
                <span class="field-hint">
                  默认不开启（直连并绕过系统与环境变量代理）；开启后跟随系统代理，并禁用长连接复用以兼容 xray 等代理。
                </span>
              </div>
            </Show>

            <details class="lyra-advanced lyra-mcp-advanced">
              <summary>
                高级选项
                <span class="field-hint">
                  超时与只读白名单 · {form.readOnlyTools.length} 个只读工具
                </span>
              </summary>
              <div class="lyra-detail-body">
                <div class="backend-fields">
                  <label class="backend-field">
                    <span class="field-label">启动超时 (ms)</span>
                    <input
                      class="field-input"
                      inputmode="numeric"
                      aria-label="启动超时 (ms)"
                      placeholder="默认 10000（1–600000）"
                      value={form.startupTimeoutMs}
                      onInput={(e) => editForm((f) => { f.startupTimeoutMs = e.currentTarget.value; })}
                    />
                  </label>
                  <label class="backend-field">
                    <span class="field-label">请求超时 (ms)</span>
                    <input
                      class="field-input"
                      inputmode="numeric"
                      aria-label="请求超时 (ms)"
                      placeholder="默认 30000（1–600000）"
                      value={form.requestTimeoutMs}
                      onInput={(e) => editForm((f) => { f.requestTimeoutMs = e.currentTarget.value; })}
                    />
                  </label>
                </div>

                <div class="field">
                  <span class="field-label">只读工具白名单 (readOnlyTools)</span>
                  <span class="field-hint">仅精确匹配的工具名允许只读调用；留空表示所有工具均需授权确认。</span>
                  <Show when={form.readOnlyTools.length > 0}>
                    <div class="lyra-mcp-readonly-tags">
                      <For each={form.readOnlyTools}>
                        {(tool) => (
                          <span class="lyra-mcp-readonly-tag">
                            <span>{tool}</span>
                            <button
                              type="button"
                              class="lyra-mcp-tag-del"
                              aria-label={`移除只读工具 ${tool}`}
                              onClick={() => toggleReadOnlyTool(tool)}
                            >
                              ×
                            </button>
                          </span>
                        )}
                      </For>
                    </div>
                  </Show>
                  <div class="lyra-mcp-readonly-add">
                    <input
                      class="field-input lyra-mcp-mono"
                      aria-label="添加只读工具名"
                      placeholder="输入精确工具名，如 read_file"
                      value={readOnlyInput()}
                      onInput={(e) => setReadOnlyInput(e.currentTarget.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          addReadOnlyTool();
                        }
                      }}
                    />
                    <button type="button" class="btn secondary" onClick={() => addReadOnlyTool()}>
                      添加
                    </button>
                  </div>
                  <Show when={connectedResult()?.tools.length}>
                    <div class="lyra-mcp-quick-pick">
                      <span class="field-hint">从已发现工具快速勾选：</span>
                      <div class="lyra-mcp-tools">
                        <For each={connectedResult()!.tools}>
                          {(tool) => {
                            const selected = () => form.readOnlyTools.includes(tool.name);
                            return (
                              <button
                                type="button"
                                class={{ "lyra-mcp-tool-chip": true, readonly: selected() }}
                                aria-pressed={selected() ? "true" : "false"}
                                title={tool.description || tool.name}
                                onClick={() => toggleReadOnlyTool(tool.name)}
                              >
                                <span class="lyra-mcp-tool-name">{tool.name}</span>
                                <Show when={selected()}>
                                  <span class="lyra-mcp-tool-ro">只读</span>
                                </Show>
                              </button>
                            );
                          }}
                        </For>
                      </div>
                    </div>
                  </Show>
                </div>

                <Show when={extraKeys().length > 0}>
                  <span class="field-hint">
                    已保留 {extraKeys().length} 个额外字段（{extraKeys().join(", ")}），保存时原样写回；如需修改可切至 JSON 模式。
                  </span>
                </Show>
              </div>
            </details>
          </div>
        </Show>

        <Show when={mode() === "json"}>
          <div class="lyra-mcp-json-editor">
            <label class="field">
              <span class="field-label">服务器名称</span>
              <input
                class="field-input"
                aria-label={`服务器名称 ${props.index() + 1}`}
                value={props.row().name}
                placeholder="可从 JSON 读取"
                onInput={(e) => props.onUpdateDraft({ name: e.currentTarget.value, json: props.row().json })}
              />
            </label>
            <label class="field">
              <span class="field-label">服务器 JSON</span>
              <textarea
                class="field-input lyra-mcp-json-input"
                rows={10}
                spellcheck={false}
                autocomplete="off"
                aria-label={`MCP 配置 JSON ${props.index() + 1}`}
                aria-invalid={cardError() ? "true" : "false"}
                value={props.row().json}
                onInput={(e) => props.onUpdateDraft({ name: props.row().name, json: e.currentTarget.value })}
              />
              <span class="field-hint">
                可粘贴单个服务器对象或单服务器 mcpServers 包装；批量导入多个服务器请使用顶部「导入 JSON」。
              </span>
            </label>
          </div>
        </Show>
      </div>
    </details>
  );
}

const HEADER_HINT = "支持 {env:NAME} 占位符；模型级同名头覆盖 Provider 级，值填 null 可删除继承的头。";
const FIELD_HINT =
  "写入 options，未知键原样透传到请求体顶层（如 tool_stream、thinking_budget），内置键如 temperature、topP、clearThinking 由 Lyra 消费。值按 JSON 解析（0.7、true、{...}），失败按字符串；要发送字符串 \"123\" 请带引号。";
const ACCOUNTING_HINT =
  '上下文用量以服务商返回的 usage 为准，只对之后新增的内容做本地估算。responsesContinuation 默认关闭；仅支持 previous_response_id 的 OpenAI Responses 服务可设置为 "auto"，同时需要 store=true。store=true 会让服务商保存响应，请先确认隐私策略；本地 Codex 订阅不适用。';

/** onSaver 注册给设置弹窗的统一「保存」：未加载或未修改时为空操作。 */
export function LyraConfigPanel(props: { section?: "providers" | "mcp" | "subagents"; onSaver: (save: () => Promise<void>) => void }) {
  const [draft, setDraft] = createStore<LyraDraft>({
    model: "",
    providers: [],
    mcpServers: "{}",
  });
  const [mcpRows, setMcpRows] = createStore<McpRowEntry[]>([]);
  const [probeByUid, setProbeByUid] = createStore<Record<number, McpCardProbeState>>({});
  const [probingAll, setProbingAll] = createSignal(false);
  const [probeNotice, setProbeNotice] = createSignal("");
  const [importOpen, setImportOpen] = createSignal(false);
  const [importText, setImportText] = createSignal("");
  const [importConflictMode, setImportConflictMode] = createSignal<"rename" | "overwrite">("rename");
  const [importNotice, setImportNotice] = createSignal("");

  let nextMcpUid = 1;
  const initiallyOpenMcpUids = new Set<number>();
  let probeAllGen = 0;
  const cardProbeGen = new Map<number, number>();
  let autoProbedLoadSeq = 0;
  let disposed = false;
  onCleanup(() => {
    disposed = true;
    probeAllGen++;
  });

  const bumpCardProbeGen = (uid: number): number => {
    const next = (cardProbeGen.get(uid) ?? 0) + 1;
    cardProbeGen.set(uid, next);
    return next;
  };

  const allocateMcpEntry = (d: McpServerDraft, openByDefault = false): McpRowEntry => {
    const _uid = nextMcpUid++;
    if (openByDefault) initiallyOpenMcpUids.add(_uid);
    return { name: d.name, json: d.json, _uid };
  };

  const mcpError = createMemo(() => {
    try {
      mcpServersFromDrafts(mcpRows);
      return "";
    } catch (e) {
      return e instanceof Error ? e.message : String(e);
    }
  });
  const [error, setError] = createSignal("");
  const [loaded, setLoaded] = createSignal(false);
  const [loadSeq, setLoadSeq] = createSignal(0);
  const [dirty, setDirty] = createSignal(false);
  const [presets, setPresets] = createSignal<Preset[]>([]);
  let raw: Record<string, any> = {};
  const [savedEndpoints, setSavedEndpoints] = createSignal<SavedEndpointObservations>(new Map());
  let root: HTMLElement | undefined;

  // Reload and post-save reads may finish out of order. Only the newest read
  // is allowed to replace the configuration and its endpoint observations.
  let configReadGen = 0;
  let draftRevision = 0;
  let viewRevision = 0;
  let writing: Promise<void> | undefined;
  const currentRead = (gen: number) => !disposed && configReadGen === gen;

  const load = async () => {
    const gen = ++configReadGen;
    const revision = viewRevision;
    const current = () => currentRead(gen) && viewRevision === revision;
    setError("");
    setProbeNotice("");
    setImportNotice("");
    probeAllGen++;
    cardProbeGen.clear();
    try {
      // A reload requested during a save must read after the write, but must
      // not wait on that save's optional post-write observation read.
      if (writing) await writing.catch(() => {});
      if (!current()) return;
      const readRaw = await api.getLyraConfig();
      if (!current()) return;
      const next = draftFromConfig(readRaw);
      const cached = await api.getLyraCatalogs(readRaw.provider ?? {}).catch(() => ({} as Record<string, any>));
      if (!current()) return;
      const observed = captureSavedEndpointObservations(next.providers);
      const nextFetched = Object.fromEntries(next.providers.filter(p => cached[p.id]).map(p =>
        [p.id, { key: connectionViewKey(p), models: cached[p.id] }]));
      initiallyOpenMcpUids.clear();
      const servers = mcpServerDrafts(readRaw.mcpServers).map((item, idx) => allocateMcpEntry(item, idx === 0));
      // Invalidate fetch responses issued for the previous configuration.
      generations.clear();
      flush(() => {
        raw = readRaw;
        setSavedEndpoints(observed);
        setFetched(reconcile(nextFetched));
        setDraft(reconcile(next));
        setMcpRows(reconcile(servers));
        setProbeByUid(reconcile({}));
        setLoaded(true);
        setLoadSeq((n) => n + 1);
        setDirty(next.providers.some((p) => p.preset !== (readRaw.provider?.[p.id]?.preset ?? "")));
      });
      return gen;
    } catch (e) {
      if (!current()) return;
      // 解析失败时不允许保存，避免用空配置覆盖手写文件。
      setLoaded(false);
      setError(`${String(e)}（请修正 config.jsonc 后重新加载）`);
    }
  };
  onSettled(() => {
    void load();
    api.getLyraPresets().then(setPresets, () => {});
  });

  const probeAllMcp = async (silent = false) => {
    const gen = ++probeAllGen;
    const rows = snapshot(mcpRows);
    if (rows.length === 0) return;
    setProbeNotice("");
    const validServers: Record<string, unknown> = {};
    const uidByName = new Map<string, number>();
    const jsonByUid = new Map<number, string>();
    const sentGenByUid = new Map<number, number>();
    const connectingUids: number[] = [];

    for (let i = 0; i < rows.length; i++) {
      const row = rows[i];
      jsonByUid.set(row._uid, row.json);
      const validationError = validateMcpServerDraft(row, rows, i);
      if (validationError) {
        if (!silent) {
          bumpCardProbeGen(row._uid);
          setProbeByUid((s) => {
            s[row._uid] = {
              kind: "result",
              result: {
                name: effectiveMcpName(row),
                status: "error",
                errorCode: "config_invalid",
                latencyMs: 0,
                tools: [],
                hasMoreTools: false,
                error: validationError,
                checkedAt: Date.now(),
              },
            };
          });
        }
        continue;
      }
      const parsed = parseMcpServer(row.json);
      const serverName = effectiveMcpName(row);
      if (!serverName || uidByName.has(serverName)) continue;
      validServers[serverName] = parsed.server;
      uidByName.set(serverName, row._uid);
      sentGenByUid.set(row._uid, bumpCardProbeGen(row._uid));
      const summary = mcpServerSummary(row);
      if (summary.enabled) {
        connectingUids.push(row._uid);
        setProbeByUid((s) => {
          s[row._uid] = { kind: "connecting" };
        });
      }
    }

    if (Object.keys(validServers).length === 0) return;
    setProbingAll(true);
    try {
      const results = await api.probeLyraMcpServers(validServers);
      if (disposed || gen !== probeAllGen) return;
      const currentRows = snapshot(mcpRows);
      const currentByUid = new Map(currentRows.map((r) => [r._uid, r]));
      const seenUids = new Set<number>();
      for (const res of results) {
        const uid = uidByName.get(res.name);
        if (uid === undefined) continue;
        seenUids.add(uid);
        if (cardProbeGen.get(uid) !== sentGenByUid.get(uid)) continue;
        const current = currentByUid.get(uid);
        if (!current) continue;
        if (current.json !== jsonByUid.get(uid)) {
          setProbeByUid((s) => {
            s[uid] = { kind: "stale", previous: res };
          });
        } else {
          setProbeByUid((s) => {
            s[uid] = { kind: "result", result: res };
          });
        }
      }
      for (const uid of connectingUids) {
        if (
          !seenUids.has(uid) &&
          cardProbeGen.get(uid) === sentGenByUid.get(uid) &&
          currentByUid.has(uid) &&
          probeByUid[uid]?.kind === "connecting"
        ) {
          setProbeByUid((s) => {
            s[uid] = { kind: "idle" };
          });
        }
      }
    } catch (e) {
      if (disposed || gen !== probeAllGen) return;
      const currentUids = new Set(snapshot(mcpRows).map((r) => r._uid));
      for (const uid of connectingUids) {
        if (
          cardProbeGen.get(uid) === sentGenByUid.get(uid) &&
          currentUids.has(uid) &&
          probeByUid[uid]?.kind === "connecting"
        ) {
          setProbeByUid((s) => {
            s[uid] = { kind: "idle" };
          });
        }
      }
      if (!silent) {
        setProbeNotice(`检测失败：${String(e)}`);
      }
    } finally {
      if (!disposed && gen === probeAllGen) {
        setProbingAll(false);
      }
    }
  };

  createEffect(
    () => [loaded(), loadSeq(), props.section === "mcp"] as const,
    ([isLoaded, seq, isMcp]) => {
      if (isLoaded && isMcp && seq > 0 && autoProbedLoadSeq !== seq) {
        autoProbedLoadSeq = seq;
        if (mcpRows.length > 0) {
          void probeAllMcp(true);
        }
      }
    },
  );

  const probeSingleMcp = async (uid: number) => {
    const allRows = snapshot(mcpRows);
    const idx = allRows.findIndex((r) => r._uid === uid);
    if (idx < 0) return;
    const row = allRows[idx];
    const gen = bumpCardProbeGen(uid);
    const validationError = validateMcpServerDraft(row, allRows, idx);
    if (validationError) {
      setProbeByUid((s) => {
        s[uid] = {
          kind: "result",
          result: {
            name: effectiveMcpName(row),
            status: "error",
            errorCode: "config_invalid",
            latencyMs: 0,
            tools: [],
            hasMoreTools: false,
            error: validationError,
            checkedAt: Date.now(),
          },
        };
      });
      return;
    }
    const parsed = parseMcpServer(row.json);
    const serverName = effectiveMcpName(row);
    const sentJson = row.json;
    setProbeByUid((s) => {
      s[uid] = { kind: "connecting" };
    });
    try {
      const result = await api.testLyraMcpServer(serverName, parsed.server);
      if (disposed || cardProbeGen.get(uid) !== gen) return;
      const current = mcpRows.find((r) => r._uid === uid);
      if (!current) return;
      if (current.json !== sentJson) {
        setProbeByUid((s) => {
          s[uid] = { kind: "stale", previous: result };
        });
      } else {
        setProbeByUid((s) => {
          s[uid] = { kind: "result", result };
        });
      }
    } catch (e) {
      if (disposed || cardProbeGen.get(uid) !== gen) return;
      if (!mcpRows.some((r) => r._uid === uid)) return;
      setProbeByUid((s) => {
        s[uid] = {
          kind: "result",
          result: {
            name: serverName,
            status: "error",
            errorCode: "internal_error",
            latencyMs: 0,
            tools: [],
            hasMoreTools: false,
            error: String(e),
            checkedAt: Date.now(),
          },
        };
      });
    }
  };

  const [reloadMsg, setReloadMsg] = createSignal("");
  // 手动改过 config.jsonc 后使用：重读文件（丢弃未保存的图形修改）并让后端重载。
  const reload = async () => {
    if (dirty() && !(await confirm("放弃未保存的修改并从文件重新加载？", { kind: "warning" }))) return;
    const gen = await load();
    if (gen === undefined || !currentRead(gen)) return;
    try {
      await api.refreshLyraConfig();
      if (!currentRead(gen)) return;
      setReloadMsg("已重载配置，模型列表刷新中…");
      setTimeout(() => { if (currentRead(gen)) setReloadMsg(""); }, 4000);
    } catch (e) {
      if (currentRead(gen)) setReloadMsg(`刷新失败：${String(e)}`);
    }
  };

  const markEdited = () => {
    draftRevision++;
    viewRevision++;
    setDirty(true);
  };
  const edit = (fn: (d: LyraDraft) => void) => {
    setDraft(fn);
    markEdited();
  };

  props.onSaver(async () => {
    // Serialize writes, not optional observation reads. Never acknowledge a
    // newer edit as saved just because a previous write finished.
    while (writing) await writing;
    if (disposed || !loaded() || !dirty()) return;
    const invalid = validate(draft.providers, presets());
    if (invalid) throw new Error(`Lyra 配置：${invalid}`);
    const mcpDrafts = snapshot(mcpRows).map(({ name, json }) => ({ name, json }));
    const config = configFromDraft(raw, { ...snapshot(draft), mcpServers: JSON.stringify(mcpServersFromDrafts(mcpDrafts)) });
    const gen = ++configReadGen;
    const revision = draftRevision;
    const write = api.saveLyraConfig(config);
    writing = write;
    try {
      await write;
    } finally {
      if (writing === write) writing = undefined;
    }
    if (disposed) return;
    // Actual writes are serialized, and reloads requested during a write wait
    // before reading. Invalidate observations of the pre-write config even if
    // a newer read is waiting or is later canceled by an input edit.
    setSavedEndpoints(new Map());
    if (draftRevision === revision) setDirty(false);
    if (!currentRead(gen)) return;
    raw = config;
    // Never promote the submitted draft to trusted endpoint observations.
    const persisted = await api.getLyraConfig().catch(() => undefined);
    if (currentRead(gen) && persisted) {
      try {
        const confirmed = captureSavedEndpointObservations(draftFromConfig(persisted).providers);
        raw = persisted;
        setSavedEndpoints(confirmed);
      } catch {
        // Save succeeded; unavailable observations remain unknown.
      }
    }
  });

  const editMcp = (fn: (rows: McpRowEntry[]) => void) => {
    setMcpRows(fn);
    markEdited();
  };

  const updateMcpRow = (
    uid: number,
    next: McpServerDraft,
    options?: { preserveProbe?: boolean; resetDisabled?: boolean },
  ) => {
    const idx = mcpRows.findIndex((r) => r._uid === uid);
    if (idx < 0) return;
    const prevJson = mcpRows[idx].json;
    const prevName = mcpRows[idx].name;
    const jsonChanged = next.json !== prevJson;
    const nameChanged = next.name !== prevName;
    if (jsonChanged || nameChanged) {
      editMcp((rows) => {
        const target = rows.find((r) => r._uid === uid);
        if (!target) return;
        target.name = next.name;
        target.json = next.json;
      });
    }
    if (options?.resetDisabled) {
      bumpCardProbeGen(uid);
      setProbeByUid((s) => {
        s[uid] = { kind: "idle" };
      });
      return;
    }
    if (jsonChanged && !options?.preserveProbe) {
      const currentProbe = probeByUid[uid];
      if (currentProbe?.kind === "result") {
        if (currentProbe.result.status === "disabled" || currentProbe.result.errorCode === "config_invalid") {
          setProbeByUid((s) => {
            s[uid] = { kind: "idle" };
          });
        } else {
          setProbeByUid((s) => {
            s[uid] = { kind: "stale", previous: currentProbe.result };
          });
        }
      }
    }
    if (nameChanged) {
      const allRows = snapshot(mcpRows);
      for (let i = 0; i < allRows.length; i++) {
        const item = allRows[i];
        const invalid = validateMcpServerDraft(item, allRows, i) !== null;
        const currentProbe = probeByUid[item._uid];
        if (invalid) {
          if (currentProbe && currentProbe.kind !== "idle") {
            bumpCardProbeGen(item._uid);
            setProbeByUid((s) => {
              s[item._uid] = { kind: "idle" };
            });
          }
        } else if (
          currentProbe?.kind === "result" &&
          currentProbe.result.status === "error" &&
          currentProbe.result.errorCode === "config_invalid"
        ) {
          setProbeByUid((s) => {
            s[item._uid] = { kind: "idle" };
          });
        }
      }
    }
  };

  const addMcpStarter = (kind: McpTransportKind) => {
    const existingNames = snapshot(mcpRows).map(effectiveMcpName).filter(Boolean);
    const starter = kind === "http" ? createHttpMcpStarterDraft(existingNames) : createStdioMcpStarterDraft(existingNames);
    const entry = allocateMcpEntry(starter, true);
    editMcp((rows) => void rows.unshift(entry));
    requestAnimationFrame(() => {
      const card = root?.querySelector<HTMLElement>(".lyra-mcp-server");
      card?.scrollIntoView({ block: "nearest", behavior: "smooth" });
      card?.querySelector<HTMLElement>(".lyra-mcp-body input")?.focus({ preventScroll: true });
    });
  };

  const removeMcp = async (uid: number) => {
    const idx = mcpRows.findIndex((r) => r._uid === uid);
    if (idx < 0) return;
    const row = mcpRows[idx];
    const label = effectiveMcpName(row) || "未命名服务器";
    if (await confirm(`删除 MCP「${label}」？`, { kind: "warning" })) {
      bumpCardProbeGen(uid);
      editMcp((rows) => {
        const currentIdx = rows.findIndex((r) => r._uid === uid);
        if (currentIdx >= 0) rows.splice(currentIdx, 1);
      });
      setProbeByUid((s) => {
        delete s[uid];
      });
    }
  };

  const mcpSummaryStats = createMemo(() => {
    let connected = 0;
    let connecting = 0;
    let errored = 0;
    let disabled = 0;
    let stale = 0;
    let idle = 0;
    for (const row of mcpRows) {
      const state = probeByUid[row._uid];
      const summary = mcpServerSummary(row);
      if (state?.kind === "connecting") connecting++;
      else if (state?.kind === "result") {
        if (state.result.status === "connected") connected++;
        else if (state.result.status === "error") errored++;
        else disabled++;
      } else if (state?.kind === "stale") {
        if (!summary.enabled) disabled++;
        else stale++;
      } else if (!summary.enabled) {
        disabled++;
      } else {
        idle++;
      }
    }
    return { total: mcpRows.length, connected, connecting, errored, disabled, stale, idle };
  });

  const importPreview = createMemo(() => {
    const text = importText().trim();
    if (!text) return { ok: false as const, empty: true, error: "" };
    try {
      const { drafts } = importMcpServersFromJson(text);
      const existingNames = new Set(mcpRows.map(effectiveMcpName).filter(Boolean));
      const reservedNames = new Set(existingNames);
      const strategy = importConflictMode();
      let newCount = 0;
      let overwriteCount = 0;
      let renamedCount = 0;
      const items = drafts.map((d) => {
        const sum = mcpServerSummary(d);
        if (existingNames.has(d.name)) {
          if (strategy === "overwrite") {
            overwriteCount++;
            return { action: "overwrite" as const, originalName: d.name, finalName: d.name, transport: sum.transport, draft: d };
          }
          let candidate = d.name;
          for (let n = 2; reservedNames.has(candidate); n++) candidate = `${d.name}-${n}`;
          reservedNames.add(candidate);
          newCount++;
          renamedCount++;
          return { action: "rename" as const, originalName: d.name, finalName: candidate, transport: sum.transport, draft: { name: candidate, json: d.json } };
        }
        reservedNames.add(d.name);
        newCount++;
        return { action: "add" as const, originalName: d.name, finalName: d.name, transport: sum.transport, draft: d };
      });
      if (mcpRows.length + newCount > 64) {
        return { ok: false as const, empty: false, error: "导入后服务器总数将超过 64 个上限。" };
      }
      return { ok: true as const, items, count: items.length, newCount, overwriteCount, renamedCount };
    } catch (e) {
      return { ok: false as const, empty: false, error: e instanceof Error ? e.message : String(e) };
    }
  });

  const validImportPreview = createMemo(() => {
    const p = importPreview();
    return p.ok ? p : null;
  });

  const applyImportMcp = () => {
    const preview = importPreview();
    if (!preview.ok) return;
    const toPrepend: McpRowEntry[] = [];
    const overwrittenUids: number[] = [];
    editMcp((rows) => {
      for (const item of preview.items) {
        if (item.action === "overwrite") {
          const idx = rows.findIndex((r) => effectiveMcpName(r) === item.finalName);
          if (idx >= 0) {
            rows[idx].name = item.draft.name;
            rows[idx].json = item.draft.json;
            overwrittenUids.push(rows[idx]._uid);
            continue;
          }
        }
        toPrepend.push(allocateMcpEntry(item.draft, true));
      }
      if (toPrepend.length > 0) {
        rows.unshift(...toPrepend);
      }
    });
    if (overwrittenUids.length > 0) {
      for (const uid of overwrittenUids) bumpCardProbeGen(uid);
      setProbeByUid((s) => {
        for (const uid of overwrittenUids) s[uid] = { kind: "idle" };
      });
    }
    setImportText("");
    setImportOpen(false);
    setImportNotice(`已导入 ${preview.count} 个 MCP 服务器（点击底部「保存」生效）`);
  };

  const [fetched, setFetched] = createStore<Record<string, { key?: string; busy?: boolean; error?: string; models?: Record<string, any> }>>({});
  const generations = new Map<string, number>();
  let fetchSerial = 0;
  const resultFor = (p: ProviderDraft) => {
    const result = fetched[p.id.trim()];
    return result?.key === connectionViewKey(p) ? result : undefined;
  };
  const invalidateAgyCatalogs = (account: string) => {
    viewRevision++;
    for (const p of draft.providers) {
      if (isAgyProvider(p) && agyProviderOptions(p).agyAccount === account) {
        const id = p.id.trim();
        generations.set(id, ++fetchSerial);
        setFetched(s => { delete s[id]; });
      }
    }
  };
  const fetchModels = async (p: ProviderDraft) => {
    const id = p.id.trim(), key = connectionViewKey(p);
    if (!id) return setFetched(s => { s[""] = { key, error: "请先填写 Provider ID" }; });
    if (isAgyProvider(p)) {
      const invalid = validateAgyOptions(p);
      if (invalid) return setFetched(s => { s[id] = { key, error: invalid }; });
    }
    viewRevision++;
    const gen = ++fetchSerial;
    generations.set(id, gen);
    const current = () => !disposed && generations.get(id) === gen && draft.providers.some(x => connectionViewKey(x) === key);
    setFetched(s => { s[id] = { ...(resultFor(p) ?? {}), key, busy: true, error: undefined }; });
    try {
      const models = await api.fetchLyraModels(id, serializeProvider({ ...snapshot(p), contextRules: [] }));
      if (current()) setFetched(s => { s[id] = { key, models }; });
    } catch (e) {
      if (current()) setFetched(s => { s[id] = { ...s[id], busy: false, error: String(e) }; });
    } finally {
      if (!disposed && generations.get(id) === gen && fetched[id]?.busy) setFetched(s => { s[id].busy = false; });
    }
  };

  const addProvider = (presetId: string) => {
    let id = presetId === "openai-compatible" ? "" : presetId;
    for (let n = 2; id && draft.providers.some((p) => p.id === id); n++) id = `${presetId}-${n}`;
    // 新项插到最前，紧跟「添加」按钮，服务商再多也不用翻到底。
    edit((d) => void d.providers.unshift(presetId === "manual" ? providerDraft("", { api: APIS[0] }) : providerDraft(id, { preset: presetId })));
    requestAnimationFrame(() => {
      const el = root?.querySelector<HTMLElement>(".lyra-provider");
      el?.scrollIntoView({ block: "nearest", behavior: "smooth" });
      el?.querySelector<HTMLElement>("input:not([type=checkbox])")?.focus({ preventScroll: true });
    });
  };

  const removeProvider = async (index: number) => {
    const p = draft.providers[index];
    if (await confirm(`删除 Provider「${p.name || p.id || "未命名"}」及其 ${p.models.length} 个模型？`, { kind: "warning" })) {
      edit((d) => void d.providers.splice(index, 1));
    }
  };

  return (
    <section class="lyra-config" ref={root}>
      <Show when={error()}>
        <span class="field-hint lyra-error" role="alert">{error()}</span>
      </Show>
      <Show when={loaded()}>
        <div class="lyra-pane" hidden={props.section === "mcp" || props.section === "subagents"}>
        <div class="lyra-section-head lyra-providers-head">
          <div class="lyra-heading">
            <h3>模型服务商 <span class="lyra-count">{draft.providers.length}</span></h3>
            <p class="field-hint">添加服务商并获取可用模型。</p>
          </div>
          <select
            class="field-input lyra-add-provider"
            aria-label="添加 Provider"
            onChange={(e) => {
              addProvider(e.currentTarget.value);
              e.currentTarget.value = "";
            }}
          >
            <option value="" selected>＋ 添加服务商</option>
            <For each={presets()}>{(x) => <option value={x.id}>{x.name}（{x.local ? "无需填 Key" : "填 Key 一键获取模型"}）</option>}</For>
            <option value="manual">手动配置</option>
          </select>
        </div>
        <Show when={!draft.providers.length}>
          <div class="lyra-empty">
            <span class="field-label">添加第一个模型服务商</span>
            <span class="field-hint">server support 使用团队中转和 token；AGY ACP 使用本机隔离账号；CodeBuddy 在 Nova 登录；本地 Codex / Claude Code 自动读取本机认证，其他预设填写 API Key。</span>
          </div>
        </Show>
        {/* For 按对象跟踪：头部插入时各项的展开状态不会错位。 */}
        <For each={draft.providers}>
          {(item, index) => {
            const p = () => item;
            const pi = index();
            const setP = (fn: (p: ProviderDraft) => void) => edit((d) => fn(d.providers[index()]));
            const preset = () => presets().find((x) => x.id === p().preset);
            const local = () => isLocalPreset(p().preset);
            const agy = () => isAgyProvider(p());
            const advancedInitiallyOpen = !p().id;
            const initiallyOpen = pi === 0 || !Object.hasOwn(raw.provider ?? {}, p().id);
            const setPreset = (id: string) =>
              setP((x) => {
                const wasAgy = isAgyProvider(x);
                x.preset = id;
                // 预设按模型自动识别；AGY 是独立且固定的本机协议。
                if (id === "agy-acp") x.api = "agy-acp";
                else if (id || wasAgy) x.api = "";
                if (id && !x.id.trim() && id !== "openai-compatible") x.id = id;
              });
            return (
              <details class="lyra-provider" open={initiallyOpen}>
                <summary>
                  <span class="lyra-provider-title">{p().name || p().id || preset()?.name || "未命名服务商"}</span>
                  <span class="lyra-provider-meta">{preset()?.name || "手动配置"}</span>
                  <span class="lyra-count">{resultFor(p())?.models || (!agy() && p().models.length)
                    ? `${new Set([...Object.keys(resultFor(p())?.models ?? {}), ...(!agy() ? p().models.map((m) => m.id) : [])]).size} 个模型`
                    : p().preset ? "自动获取模型" : "待添加模型"}</span>
                  <button
                    type="button"
                    class="link-btn lyra-del"
                    onClick={(e) => {
                      e.preventDefault();
                      void removeProvider(index());
                    }}
                  >
                    删除
                  </button>
                </summary>
                <div class="lyra-provider-body">
                  <h4>连接配置</h4>
                  <div class="backend-fields">
                    <label class="backend-field">
                      <span class="field-label" title="选择 Provider 自动获取模型；server support 使用团队 token，CodeBuddy 在 Nova 登录，其它本地预设沿用本机认证">类型</span>
                      <select class="field-input" disabled={agy()} onChange={(e) => setPreset(e.currentTarget.value)}>
                        <option value="" selected={!p().preset}>手动配置</option>
                        <Show when={p().preset && presets().length && !preset()}>
                          <option value={p().preset} selected>{p().preset}（不支持）</option>
                        </Show>
                        <For each={presets().filter(x => x.id !== "agy-acp" || agy())}>{(x) => <option value={x.id} selected={x.id === p().preset}>{x.name}</option>}</For>
                      </select>
                    </label>
                    <label class="backend-field">
                      <span class="field-label">显示名称</span>
                      <input class="field-input" placeholder={preset()?.name} value={p().name} onInput={(e) => setP((x) => (x.name = e.currentTarget.value))} />
                    </label>
                  </div>
                  <Show when={!agy()}>
                  <div class="backend-fields">
                    <Show when={p().preset !== "server-support"}><label class="backend-field">
                      <span class="field-label">Base URL</span>
                      <input class="field-input" type="url" placeholder={p().preset === "codebuddy" ? "留空使用登录站点" : local() ? "留空跟随本地配置" : preset()?.baseURL ? `留空使用 ${preset()!.baseURL}` : "https://api.openai.com/v1"} value={p().baseURL} onInput={(e) => setP((x) => (x.baseURL = e.currentTarget.value))} />
                    </label></Show>
                    <Show when={!local()}>
                      <label class="backend-field">
                        <span class="field-label">API Key</span>
                        <input class="field-input" type="text" autocomplete="off" placeholder="sk-… 或 {env:NAME}" value={p().apiKey} onInput={(e) => setP((x) => (x.apiKey = e.currentTarget.value))} />
                      </label>
                    </Show>
                  </div>
                  </Show>
                  <Show when={!local()}>
                    <div>
                      <label class="backend-switch"><input type="checkbox" checked={p().autoRoute} onChange={(e) => setP((x) => (x.autoRoute = e.currentTarget.checked))} /><span>自动选择最优线路</span></label>
                      <p class="field-hint">绕过系统代理，直连并自动优选就近边缘 IP；仅在该 provider 直连可用时有意义。</p>
                    </div>
                  </Show>

                  <Show when={agy()}>
                    <AgyProviderSettings provider={p()} onChange={setP} onLoginStarting={invalidateAgyCatalogs}
                      onLoggedIn={() => void fetchModels(p())} />
                  </Show>
                  <Show when={LOGIN_PRESETS.has(p().preset)}>
                    <LocalLogin
                      preset={p().preset}
                      autoStart={!Object.hasOwn(raw.provider ?? {}, p().id)}
                      onLoggedIn={() => void fetchModels(p())}
                    />
                  </Show>
                  <Show when={p().preset === "local-codex" || p().preset === "local-claude-code"}>
                    <p class="field-hint">优先使用 CLI 自定义 API，否则使用内置订阅反代；无需 Node 或独立 Agent。订阅连接使用 Lyra 代理。凭据过期时请到对应 CLI 刷新登录；不会静默将订阅凭据发送给第三方。</p>
                  </Show>

                  <section class="lyra-models">
                    <div class="lyra-section-head">
                      <h4>模型</h4>
                      <Show when={agy()} fallback={<button type="button" class="btn secondary" onClick={() => setP((x) => void x.models.push(modelDraft("", {})))}>添加模型</button>}>
                        <select class="field-input" aria-label="AGY 模型覆盖项" value="" disabled={!Object.keys(resultFor(p())?.models ?? {}).some(id => !p().models.some(m => m.id === id))}
                          onChange={e => { const id = e.currentTarget.value; if (id && resultFor(p())?.models?.[id] && !p().models.some(m => m.id === id)) setP(x => void x.models.push(modelDraft(id, {}))); e.currentTarget.value = ""; }}>
                          <option value="">设置模型覆盖项</option>
                          <For each={Object.keys(resultFor(p())?.models ?? {}).filter(id => !p().models.some(m => m.id === id))}>{id => <option value={id}>{id}</option>}</For>
                        </select>
                      </Show>
                    </div>
                    <Show when={preset() || p().models.some(m => m.id.trim())}>
                      {(() => {
                        const result = () => resultFor(p());
                        const names = createMemo(() => Object.keys(result()?.models ?? {}));
                        const overrides = createMemo(() => new Map(p().models.map(m => [m.id.trim(), m])));
                        const overrideName = (id: string) => {
                          const manual = overrides();
                          if (!manual.size) return;
                          const key = manual.has(id) ? id : pairedModelId(id, names(), [...manual.keys()]);
                          return key === undefined ? undefined : manual.get(key)?.name;
                        };
                        return (
                          <div class="lyra-fetch">
                            <span class="field-hint">{p().preset === "server-support" ? "使用已保存的团队中转地址和 token，无需填写 Key。" : p().preset === "codebuddy" ? "使用 Nova 登录并原生直连，无需 CLI 或 Key。" : agy() ? "从当前 AGY 账号的 ACP 目录直接获取模型，无需 Base URL 或 Key。" : local() ? "沿用本机认证，无需填写 Key。" : p().preset ? "填写 API Key 后获取可用模型。" : "按已配置的模型 ID 查询 models.dev。"}获取后自动更新；手动修改的字段单独保留。</span>
                            <button type="button" class="btn secondary" disabled={result()?.busy} onClick={() => void fetchModels(p())}>
                              {result()?.busy ? "获取中…" : "获取模型"}
                            </button>
                            <span class="field-hint" role="status" aria-live="polite">
                              {result()?.error
                                ? `获取失败：${result()!.error}`
                                : result()?.models
                                  ? `已获取 ${names().length} 个模型`
                                  : ""}
                            </span>
                            <Show when={names().length}>
                              <details class="lyra-model-catalog">
                                <summary>查看模型列表</summary>
                                <div class="lyra-model-names"><For each={Object.entries(result()?.models ?? {})}>{([id, model]) => (
                                  <span>{(agy() ? overrides().get(id)?.name : overrideName(id)) || model?.name || id}
                                    <small class="field-hint" style={{ display: "block" }}>{agy() ? "AGY ACP 原生目录" : "models.dev"}：上下文 {(agy() ? (model?.providerContextCap ?? model?.limit?.context) : model?.limit?.context)?.toLocaleString() ?? "未知"}{model?.catalogStaleFields?.context ? "（上次目录）" : ""} · 输出 {(agy() ? (model?.providerOutputCap ?? model?.limit?.output) : model?.limit?.output)?.toLocaleString() ?? "未知"}{model?.catalogStaleFields?.output ? "（上次目录）" : ""}</small>
                                    <small class="field-hint" style={{ display: "block" }}>生效上下文 {contextPreview(p(), id, model?.name, model?.limit?.context, model?.providerContextCap, model?.nativeSubscription, names(), savedEndpointCaps(p(), id, savedEndpoints()).context)}</small>
                                    <small class="field-hint" style={{ display: "block" }}>生效输出 {outputPreview(p(), id, model, names(), savedEndpointCaps(p(), id, savedEndpoints()).output)}</small>
                                  </span>
                                )}</For></div>
                              </details>
                            </Show>
                          </div>
                        );
                      })()}
                    </Show>
                    <For keyed={false} each={p().models}>
                      {(m, mi) => {
                        const setM = (fn: (m: ModelDraft) => void) => setP((x) => fn(x.models[mi]));
                        const found = () => directoryFor(p(), m().id.trim(), resultFor(p())?.models);
                        const savedCaps = () => savedEndpointCaps(p(), m().id.trim(), savedEndpoints());
                        const resetField = (field: "name" | "context" | "output") => (
                          <Show when={m()[field].trim()}>
                            <small class="field-hint">{fieldOrigin(m(), field) === "legacy" ? "旧配置，来源未知" : "手动设置"} · <button type="button" class="link-btn" onClick={() => setM(x => editModelField(x, field, ""))}>跟随目录</button></small>
                          </Show>
                        );
                        const initiallyOpen = !m().id;
                        return (
                          <details class="lyra-model" open={initiallyOpen}>
                            <summary>
                              <span class="lyra-provider-title">{m().name || found()?.name || m().id || "未命名模型"}</span>
                              <span class="field-hint">{agy() ? (found() ? "目录覆盖项" : "当前目录未提供，暂不生效") : "手动配置"}</span>
                              <button
                                type="button"
                                class="link-btn lyra-del"
                                onClick={(e) => {
                                  e.preventDefault();
                                  setP((x) => void x.models.splice(mi, 1));
                                }}
                              >
                                删除
                              </button>
                            </summary>
                            <div class="lyra-detail-body">
                              <div class="backend-fields">
                                <label class="backend-field">
                                  <span class="field-label">模型 ID</span>
                                  <input class="field-input" readonly={agy()} placeholder="如 gpt-5" value={m().id} onInput={(e) => setM((x) => (x.id = e.currentTarget.value))} />
                                </label>
                                <label class="backend-field">
                                  <span class="field-label">显示名称</span>
                                  <input class="field-input" placeholder={found()?.name || "留空跟随目录"} value={m().name} onInput={(e) => setM((x) => editModelField(x, "name", e.currentTarget.value))} />
                                  {resetField("name")}
                                </label>
                                <label class="backend-field">
                                  <span class="field-label">上下文窗口</span>
                                  <input class="field-input" aria-label="上下文窗口" inputmode="numeric" placeholder={String(found()?.limit?.context ?? "留空跟随目录")} value={m().context} onInput={(e) => setM((x) => editModelField(x, "context", e.currentTarget.value))} />
                                  <span class="field-hint">生效：{contextPreview(p(), m().id.trim(), m().name, found()?.limit?.context, found()?.providerContextCap, found()?.nativeSubscription, undefined, savedCaps().context)}</span>
                                  {resetField("context")}
                                </label>
                                <label class="backend-field">
                                  <span class="field-label">最大输出</span>
                                  <input class="field-input" aria-label="最大输出" inputmode="numeric" placeholder={String(found()?.limit?.output ?? "留空跟随目录")} value={m().output} onInput={(e) => setM((x) => editModelField(x, "output", e.currentTarget.value))} />
                                  <span class="field-hint">生效：{outputPreview(p(), m().id.trim(), found(), undefined, savedCaps().output)}</span>
                                  {resetField("output")}
                                </label>
                              </div>
                              <Show when={!agy()}>
                              <div class="backend-card-head">
                                <label>
                                  <input type="checkbox" checked={m().reasoning} onChange={(e) => setM((x) => (x.reasoning = e.currentTarget.checked))} /> 支持思考
                                </label>
                                <label>
                                  <input type="checkbox" checked={m().image} onChange={(e) => setM((x) => (x.image = e.currentTarget.checked))} /> 支持图片输入
                                </label>
                                <Show when={hasVariants(m().raw)}>
                                  <span class="field-hint">思考强度：{[...Object.keys(m().raw.variants)].sort((a, b) => effortRank(a) - effortRank(b)).join(" / ")}</span>
                                </Show>
                              </div>
                              </Show>
                              <Show when={!agy()}>
                              <details class="lyra-advanced">
                                <summary>高级参数<span class="field-hint">{m().headers.length + m().fields.length} 项自定义配置</span></summary>
                                <div class="lyra-detail-body">
                                  <KvEditor title="自定义请求头" hint="覆盖 Provider 级同名头。" rows={m().headers} keyPlaceholder="Header 名" valuePlaceholder="值" onChange={(fn) => setM((x) => fn(x.headers))} />
                                  <KvEditor title="自定义字段" hint={`覆盖 Provider 级同名字段。${ACCOUNTING_HINT}`} rows={m().fields} keyPlaceholder="字段名" valuePlaceholder="值" onChange={(fn) => setM((x) => fn(x.fields))} />
                                </div>
                              </details>
                              </Show>
                            </div>
                          </details>
                        );
                      }}
                    </For>
                  </section>
                  <details class="lyra-advanced" open={advancedInitiallyOpen || !p().preset}>
                    <summary>高级设置<span class="field-hint">ID、协议、上下文规则 · {p().contextRules.length} 条规则 · {p().headers.length + p().fields.length} 项自定义配置</span></summary>
                    <div class="lyra-detail-body">
                      <div class="backend-fields">
                        <label class="backend-field">
                          <span class="field-label">ID</span>
                          <input class="field-input" placeholder="如 openai" value={p().id} onInput={(e) => setP((x) => (x.id = e.currentTarget.value))} />
                        </label>
                        <Show when={!agy()}>
                        <label class="backend-field">
                          <span class="field-label">协议</span>
                          <select class="field-input" onChange={(e) => setP((x) => (x.api = e.currentTarget.value))}>
                            <Show when={p().raw.npm}>
                              <option value="" selected={!p().api}>按 npm 推导（{p().raw.npm}）</option>
                            </Show>
                            <Show when={!p().raw.npm && preset()}>
                              <option value="" selected={!p().api}>{local() ? "跟随本地配置" : "按模型自动识别"}</option>
                            </Show>
                            <Show when={!p().raw.npm && !preset()}>
                              <option value="" disabled selected={!p().api}>请选择</option>
                            </Show>
                            <Show when={p().api && !APIS.includes(p().api)}>
                              <option value={p().api} selected>{p().api}（不支持）</option>
                            </Show>
                            <For each={APIS}>{(a) => <option value={a} selected={a === p().api}>{a}</option>}</For>
                          </select>
                        </label>
                        </Show>
                        <label class="backend-field">
                          <span class="field-label" title="仅在模型选择器中保留 ID 或名称包含这些关键词的模型；多个用逗号分隔，不分大小写">模型关键词过滤</span>
                          <input class="field-input" placeholder="如 claude, gpt-5；留空不过滤" value={p().modelFilter} onInput={(e) => setP((x) => (x.modelFilter = e.currentTarget.value))} />
                        </label>
                      </div>
                      <section class="lyra-context-rules" aria-label="模型上下文规则">
                        <h4>模型上下文规则</h4>
                        <p class="field-hint">模型 ID 或显示名称包含关键词时生效，不分大小写；从上到下第一条命中生效。模型手填上下文优先于规则，规则优先于模型目录／默认值。仅影响当前 Provider 的 Nova 上下文预算，不改变服务端上限。</p>
                        <div class="lyra-context-rule-list">
                          <For keyed={false} each={p().contextRules}>{(rule, ri) => (
                            <div class="lyra-context-rule">
                              <label class="backend-field">
                                <span class="field-label">模型 ID 或名称包含</span>
                                <input class="field-input" aria-label={`上下文规则 ${ri + 1} 关键词`} placeholder="如 haiku" value={rule().keyword} onInput={(e) => setP((x) => (x.contextRules[ri].keyword = e.currentTarget.value))} />
                              </label>
                              <label class="backend-field">
                                <span class="field-label">上下文窗口</span>
                                <input class="field-input" aria-label={`上下文规则 ${ri + 1} 窗口`} placeholder="如 100k 或 100000" value={rule().context} aria-invalid={rule().context.trim() && parseContextTokens(rule().context) === null ? "true" : "false"} onInput={(e) => setP((x) => (x.contextRules[ri].context = e.currentTarget.value))} />
                              </label>
                              <div class="lyra-context-rule-footer">
                                <span class="field-hint">{parseContextTokens(rule().context)?.toLocaleString() ?? "请输入正整数或 k 单位"} {parseContextTokens(rule().context) === null ? "" : "tokens"}</span>
                                <div class="lyra-context-rule-actions">
                                <button type="button" class="btn secondary" aria-label={`上移上下文规则 ${ri + 1}`} disabled={ri === 0} onClick={() => setP((x) => { [x.contextRules[ri - 1], x.contextRules[ri]] = [x.contextRules[ri], x.contextRules[ri - 1]]; })}>上移</button>
                                <button type="button" class="btn secondary" aria-label={`下移上下文规则 ${ri + 1}`} disabled={ri === p().contextRules.length - 1} onClick={() => setP((x) => { [x.contextRules[ri], x.contextRules[ri + 1]] = [x.contextRules[ri + 1], x.contextRules[ri]]; })}>下移</button>
                                  <button type="button" class="btn secondary" aria-label={`删除上下文规则 ${ri + 1}`} onClick={() => setP((x) => void x.contextRules.splice(ri, 1))}>删除</button>
                                </div>
                              </div>
                            </div>
                          )}</For>
                        </div>
                        <button type="button" class="btn secondary" onClick={() => setP((x) => void x.contextRules.push({ keyword: "", context: "" }))}>添加规则</button>
                      </section>
                      <Show when={!agy()}>
                      <KvEditor title="自定义请求头" hint={HEADER_HINT} rows={p().headers} keyPlaceholder="Header 名，如 X-Api-Version" valuePlaceholder="值" onChange={(fn) => setP((x) => fn(x.headers))} />
                      <KvEditor title="自定义字段" hint={`${FIELD_HINT} ${ACCOUNTING_HINT}`} rows={p().fields} keyPlaceholder="字段名，如 temperature" valuePlaceholder="值，如 0.7" onChange={(fn) => setP((x) => fn(x.fields))} />
                      </Show>
                    </div>
                  </details>
                  <div class="lyra-provider-footer">
                    <span class="field-hint">修改后点击底部「保存」生效</span>
                  </div>
                </div>
              </details>
            );
          }}
        </For>
        </div>
        <div class="lyra-pane lyra-mcp" hidden={props.section !== "mcp"}>
          <div class="lyra-section-head lyra-mcp-head">
            <div class="lyra-heading">
              <h3>MCP 服务器 <span class="lyra-count">{mcpRows.length}</span></h3>
              <p class="lyra-mcp-overview-strip" role="status" aria-live="polite" aria-label="MCP 状态概览">
                <Show when={mcpSummaryStats().total > 0} fallback={<span>尚未配置 MCP 服务器</span>}>
                  <span>共 {mcpSummaryStats().total} 个</span>
                  <Show when={probingAll() || mcpSummaryStats().connecting > 0}>
                    <span class="lyra-mcp-sep">·</span>
                    <span class="lyra-mcp-stat connecting">检测中…</span>
                  </Show>
                  <Show when={mcpSummaryStats().connected > 0}>
                    <span class="lyra-mcp-sep">·</span>
                    <span class="lyra-mcp-stat connected">{mcpSummaryStats().connected} 已连接</span>
                  </Show>
                  <Show when={mcpSummaryStats().errored > 0}>
                    <span class="lyra-mcp-sep">·</span>
                    <span class="lyra-mcp-stat error">{mcpSummaryStats().errored} 连接失败</span>
                  </Show>
                  <Show when={mcpSummaryStats().stale > 0}>
                    <span class="lyra-mcp-sep">·</span>
                    <span class="lyra-mcp-stat stale">{mcpSummaryStats().stale} 已修改</span>
                  </Show>
                  <Show when={mcpSummaryStats().disabled > 0}>
                    <span class="lyra-mcp-sep">·</span>
                    <span class="lyra-mcp-stat disabled">{mcpSummaryStats().disabled} 已停用</span>
                  </Show>
                  <Show when={mcpSummaryStats().idle > 0 && !probingAll() && mcpSummaryStats().connecting === 0}>
                    <span class="lyra-mcp-sep">·</span>
                    <span class="lyra-mcp-stat idle">{mcpSummaryStats().idle} 未检测</span>
                  </Show>
                </Show>
              </p>
            </div>
            <div class="lyra-mcp-top-actions">
              <button
                type="button"
                class="btn secondary"
                disabled={probingAll() || mcpRows.length === 0}
                onClick={() => void probeAllMcp(false)}
              >
                {probingAll() ? "检测中…" : "检测全部"}
              </button>
              <button
                type="button"
                class="btn secondary"
                aria-expanded={importOpen() ? "true" : "false"}
                onClick={() => {
                  setImportOpen((v) => !v);
                  setImportNotice("");
                }}
              >
                导入 JSON
              </button>
              <button
                type="button"
                class="btn primary"
                onClick={() => addMcpStarter("stdio")}
              >
                + 添加 MCP 服务器
              </button>
            </div>
          </div>

          <p class="field-hint">
            仅启用信任的服务器。远程 HTTP 会明文传输请求和凭据；配置以明文保存，敏感值可用 {"{env:NAME}"} 引用环境变量，修改后点击底部「保存」生效。
          </p>

          <Show when={probeNotice()}>
            <div class="lyra-mcp-inline-error" role="alert">{probeNotice()}</div>
          </Show>
          <Show when={importNotice()}>
            <div class="lyra-mcp-import-notice" role="status">{importNotice()}</div>
          </Show>

          <Show when={importOpen()}>
            <section class="lyra-mcp-import-box" aria-label="导入 MCP JSON">
              <div class="lyra-section-head">
                <h4>导入 MCP 配置 JSON</h4>
                <button type="button" class="link-btn" onClick={() => setImportOpen(false)}>收起</button>
              </div>
              <span class="field-hint">
                支持直接粘贴标准 {"{ \"mcpServers\": { ... } }"}、多服务器映射对象，或单个服务器配置（command / url）。
              </span>
              <textarea
                class="field-input lyra-mcp-json-input"
                rows={6}
                spellcheck={false}
                autocomplete="off"
                aria-label="导入 MCP JSON 输入框"
                placeholder={'{\n  "mcpServers": {\n    "filesystem": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/workspace"] }\n  }\n}'}
                value={importText()}
                onInput={(e) => setImportText(e.currentTarget.value)}
              />
              <div class="lyra-mcp-import-controls">
                <div class="lyra-mcp-seg" role="group" aria-label="重名处理方式">
                  <button
                    type="button"
                    class={{ "lyra-mcp-seg-btn": true, active: importConflictMode() === "rename" }}
                    aria-pressed={importConflictMode() === "rename" ? "true" : "false"}
                    onClick={() => setImportConflictMode("rename")}
                  >
                    重名自动改名
                  </button>
                  <button
                    type="button"
                    class={{ "lyra-mcp-seg-btn": true, active: importConflictMode() === "overwrite" }}
                    aria-pressed={importConflictMode() === "overwrite" ? "true" : "false"}
                    onClick={() => setImportConflictMode("overwrite")}
                  >
                    覆盖同名配置
                  </button>
                </div>
                <div class="lyra-mcp-import-btns">
                  <button type="button" class="btn secondary" onClick={() => { setImportText(""); setImportOpen(false); }}>
                    取消
                  </button>
                  <button
                    type="button"
                    class="btn primary"
                    disabled={!importPreview().ok}
                    onClick={() => applyImportMcp()}
                  >
                    确认导入
                  </button>
                </div>
              </div>
              <Show when={!importPreview().ok && !importPreview().empty}>
                <span class="field-hint lyra-error" role="alert">{(importPreview() as { error: string }).error}</span>
              </Show>
              <Show when={validImportPreview()}>
                {(p) => (
                  <div class="lyra-mcp-import-preview" role="status" aria-label="导入预览">
                    <span>
                      将导入 {p().count} 个服务器
                      {p().overwriteCount > 0
                        ? `（覆盖 ${p().overwriteCount} 个同名${p().newCount > 0 ? `，新增 ${p().newCount} 个` : ""}）`
                        : p().renamedCount > 0
                          ? `（其中 ${p().renamedCount} 个重名将自动改名）`
                          : ""}
                      ：
                    </span>
                    <div class="lyra-mcp-import-tags">
                      <For each={p().items}>
                        {(item) => (
                          <span class="lyra-mcp-meta-chip">
                            {item.action === "rename" ? `${item.originalName} → ${item.finalName}` : item.finalName}
                            {" "}({item.transport === "http" ? "HTTP" : "stdio"})
                          </span>
                        )}
                      </For>
                    </div>
                  </div>
                )}
              </Show>
            </section>
          </Show>

          <Show when={mcpRows.length === 0}>
            <div class="lyra-empty lyra-mcp-empty">
              <span class="field-label">尚未配置 MCP 服务器</span>
              <span class="field-hint">连接本地命令（stdio）或远程 HTTP 服务，让 Lyra 调用文件系统、数据库、代码仓等外部工具。</span>
              <div class="lyra-mcp-empty-actions">
                <button type="button" class="btn primary" onClick={() => addMcpStarter("stdio")}>
                  添加本地命令 (stdio)
                </button>
                <button type="button" class="btn secondary" onClick={() => addMcpStarter("http")}>
                  添加远程服务 (HTTP)
                </button>
                <button type="button" class="btn secondary" onClick={() => setImportOpen(true)}>
                  导入 mcpServers JSON
                </button>
              </div>
            </div>
          </Show>

          <For each={mcpRows}>
            {(row, index) => (
              <McpServerCard
                row={() => row}
                index={index}
                allRows={() => mcpRows}
                probe={() => probeByUid[row._uid] ?? { kind: "idle" }}
                initiallyOpen={initiallyOpenMcpUids.has(row._uid)}
                onUpdateDraft={(next, options) => updateMcpRow(row._uid, next, options)}
                onTest={() => void probeSingleMcp(row._uid)}
                onRemove={() => void removeMcp(row._uid)}
              />
            )}
          </For>
          <span class="field-hint lyra-error lyra-mcp-global-status" role="status" aria-live="polite" aria-label="MCP 配置校验状态">{mcpError()}</span>
        </div>
      </Show>
      <details class="lyra-file-settings" open={!loaded()}>
        <summary>配置文件与重新加载</summary>
        <div class="lyra-detail-body">
          <span class="field-hint">配置文件：~/.nova/alkaid/config.jsonc。保存后立即重载；文件会转为标准 JSON，手写注释会丢失，首次覆盖前备份为 config.jsonc.bak。</span>
          <button type="button" class="btn secondary" onClick={() => void reload()}>从文件重新加载</button>
          <span class="field-hint" role="status" aria-live="polite">{reloadMsg()}</span>
        </div>
      </details>
    </section>
  );
}
