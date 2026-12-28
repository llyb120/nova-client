import { createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { api } from "../ipc";
import { agyProviderOptions, connectionViewKey, validateAgyOptions, type ProviderDraft } from "../lyraConfig";

type Account = { id: string; name: string; source?: "cli" };

/** Independent, local login. Nothing executes the CLI until the user explicitly
 * checks, logs in, or fetches models; editing/importing a path is not a launch. */
export function AgyProviderSettings(props: {
  provider: ProviderDraft;
  onChange: (fn: (provider: ProviderDraft) => void) => void;
  onLoginStarting: (account: string) => void;
  onLoggedIn: () => void;
}) {
  const [accounts, setAccounts] = createSignal<Account[]>([]);
  const [listing, setListing] = createSignal(false);
  const [busy, setBusy] = createSignal<"create" | "check" | "login" | null>(null);
  const [name, setName] = createSignal("");
  const [status, setStatus] = createSignal<{ key: string; ok: boolean } | null>(null);
  const [issue, setIssue] = createSignal<{ key: string; text: string } | null>(null);
  const [listError, setListError] = createSignal("");
  const selected = () => agyProviderOptions(props.provider).agyAccount;
  const linked = () => selected().startsWith("cli_");
  const selectedName = () => accounts().find(a => a.id === selected())?.name
    ?? (selected() === "default" ? "默认账号" : "未找到账号");
  const modelPickerName = () => props.provider.name.trim()
    || ("AGY · " + selectedName() + " (" + props.provider.id.trim() + ")");
  const key = () => connectionViewKey(props.provider);
  const currentStatus = () => status()?.key === key() ? status()?.ok : undefined;
  const currentIssue = () => issue()?.key === key() ? issue()?.text : undefined;
  let disposed = false;
  let listGen = 0;
  onCleanup(() => { disposed = true; });
  const refreshAccounts = async () => {
    const generation = ++listGen;
    setListing(true);
    setListError("");
    try {
      const rows = await api.agyProviderAccounts();
      if (!disposed && generation === listGen) {
        setAccounts(rows);
        const warning = rows.find(row => row.cliWarning)?.cliWarning;
        if (warning) setListError("独立账号仍可用；" + warning);
      }
    } catch (e) {
      if (!disposed && generation === listGen) setListError(String(e));
    } finally {
      if (!disposed && generation === listGen) setListing(false);
    }
  };
  onSettled(() => { void refreshAccounts(); });

  const create = async () => {
    if (busy() || !name().trim()) return;
    const capture = key();
    setBusy("create");
    setIssue(null);
    try {
      const account = await api.agyProviderCreateAccount(name().trim());
      if (disposed) return;
      setAccounts(rows => [...rows.filter(row => row.id !== account.id), account]);
      if (key() === capture) {
        props.onChange(p => { p.agyAccount = account.id; });
        setName("");
      }
      void refreshAccounts();
    } catch (e) {
      if (!disposed && key() === capture) setIssue({ key: capture, text: String(e) });
    } finally {
      if (!disposed) setBusy(null);
    }
  };

  const auth = async (operation: "check" | "login") => {
    if (busy()) return;
    const capture = key();
    const invalid = validateAgyOptions(props.provider);
    setIssue(null);
    if (invalid) { setIssue({ key: capture, text: invalid }); return; }
    const options = agyProviderOptions(props.provider);
    setBusy(operation);
    setStatus(null);
    const current = () => !disposed && key() === capture;
    try {
      if (operation === "login") {
        // Avoid stale same-account catalog observations, including sibling providers.
        props.onLoginStarting(options.agyAccount);
        await api.agyProviderLogin(options);
      }
      if (!current()) return;
      const ok = operation === "login" || await api.agyProviderAuthStatus(options);
      if (!current()) return;
      setStatus({ key: capture, ok });
      if (ok && operation === "login") props.onLoggedIn();
    } catch (e) {
      if (current()) setIssue({ key: capture, text: String(e) });
    } finally {
      if (!disposed) setBusy(null);
    }
  };

  return (
    <section aria-label="AGY ACP 本机连接" class="lyra-fetch"
      style={{ display: "flex", "flex-direction": "column", "align-items": "stretch" }}>
      <p class="field-hint">可选反重力 CLI 已保存的账号，也可使用 Provider 独立账号。选择只对这个 Provider 生效，不切换终端当前账号。</p>
      <div class="backend-fields">
        <label class="backend-field">
          <span class="field-label">AGY 账号</span>
          <select class="field-input" aria-label="AGY 账号" value={selected()} disabled={!!busy() || listing()}
            onChange={e => props.onChange(p => { p.agyAccount = e.currentTarget.value; if (p.agyAccount.startsWith("cli_")) p.agyBinary = ""; })}>
            <Show when={!accounts().some(a => a.id === selected())}>
              <option value={selected()} selected>{selected() === "default" ? "默认账号（待检查）" : "当前账号（未找到）"}</option>
            </Show>
            <For each={accounts()}>{a => <option value={a.id} selected={a.id === selected()}>{a.source === "cli" ? "反重力 CLI · " : ""}{a.name}</option>}</For>
          </select>
        </label>
        <label class="backend-field">
          <span class="field-label">HTTP(S) / SOCKS 代理</span>
          <input class="field-input" type="password" autocomplete="off" aria-label="AGY 代理" placeholder="留空直连，如 socks5://127.0.0.1:1080"
            disabled={!!busy()} value={props.provider.agyProxy} onInput={e => props.onChange(p => { p.agyProxy = e.currentTarget.value; })} />
        </label>
        <label class="backend-field">
          <span class="field-label">AGY CLI 路径</span>
          <input class="field-input" aria-label="AGY CLI 路径" autocomplete="off" placeholder={linked() ? "使用反重力 CLI 设置中的路径" : "留空使用系统 PATH 的 agy"}
            disabled={!!busy() || linked()} value={props.provider.agyBinary} onInput={e => props.onChange(p => { p.agyBinary = e.currentTarget.value; })} />
        </label>
      </div>
      <p class="field-hint">模型列表显示：{modelPickerName()}</p>
      <div class="backend-fields">
        <label class="backend-field">
          <span class="field-label">新增隔离账号</span>
          <input class="field-input" aria-label="AGY 新账号名称" placeholder="例如 工作账号" maxlength={80}
            value={name()} disabled={!!busy()} onInput={e => setName(e.currentTarget.value)} />
        </label>
        <div style={{ display: "flex", gap: "8px", "flex-wrap": "wrap", "align-items": "flex-end" }}>
          <button type="button" class="btn secondary" disabled={!!busy() || !name().trim()} onClick={() => void create()}>创建账号</button>
          <button type="button" class="btn secondary" disabled={!!busy() || listing()} onClick={() => void refreshAccounts()}>刷新账号</button>
        </div>
      </div>
      <div style={{ display: "flex", gap: "8px", "flex-wrap": "wrap" }}>
        <button type="button" class="btn secondary" disabled={!!busy()} onClick={() => void auth("check")}>{linked() ? "核对 CLI 账号" : "检查登录状态"}</button>
        <Show when={!linked()}><button type="button" class="btn secondary" disabled={!!busy()} onClick={() => void auth("login")}>{currentStatus() ? "重新登录" : "在本机浏览器登录"}</button></Show>
      </div>
      <p class="field-hint" role="status" aria-live="polite">
        {busy() === "login" ? "请在 AGY 官方浏览器页面完成当前账号登录…" : busy() === "check" ? "检查当前账号…" :
          busy() === "create" ? "创建隔离账号…" : currentStatus() === true ? (linked() ? "官方 CLI 回报的邮箱与所选账号匹配，可获取模型。" : "当前账号已认证，可获取模型。") :
          currentStatus() === false ? (linked() ? "所选 CLI 账号未登录，请在对应终端中登录。" : "当前账号未认证，请登录。") : "登录状态尚未检查。"}
      </p>
      <Show when={currentIssue() || listError()}><p role="alert" class="field-hint lyra-error">{currentIssue() || listError()}</p></Show>
      <p class="field-hint">{linked() ? "Windows / Linux 可尝试复用，macOS 暂不支持。首次使用前在终端打开一次这个账号。「核对 CLI 账号」仅检查所选账号，不调用模型；官方 CLI 未返回匹配邮箱时不连接、不切换默认账号，可改用 Provider 独立账号。" : "新建的独立账号需单独登录。"} 账号及代理在底部保存后生效。</p>
    </section>
  );
}
