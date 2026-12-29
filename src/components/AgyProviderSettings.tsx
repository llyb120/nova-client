import { createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { api } from "../ipc";
import { agyProviderOptions, connectionViewKey, validateAgyOptions, type AgyProxyMode, type ProviderDraft } from "../lyraConfig";
import { splitAgyProxy, withAgyProxyAuth } from "../agyProxyInput";

type Account = { id: string; name: string; source?: "cli" };
export function AgyProviderSettings(props: { provider: ProviderDraft; onChange: (fn: (p: ProviderDraft) => void) => void }) {
  const [accounts, setAccounts] = createSignal<Account[]>([]);
  const [listing, setListing] = createSignal(false), [checking, setChecking] = createSignal(false);
  const [notice, setNotice] = createSignal<{ key: string; ok?: boolean; error?: string } | null>(null);
  const [listError, setListError] = createSignal("");
  const [rejectedAddress, setRejectedAddress] = createSignal(false);
  const selected = () => props.provider.agyAccount;
  const row = () => accounts().find(a => a.id === selected());
  const legacy = () => !!selected() && !selected().startsWith("cli_");
  const label = () => props.provider.name.trim() || ("AGY · " + (row()?.name || (legacy() ? "原账号" : "待选账号")) + " (" + props.provider.id.trim() + ")");
  const key = () => connectionViewKey(props.provider);
  const current = () => notice()?.key === key() ? notice() : null;
  const proxy = () => splitAgyProxy(props.provider.agyProxy);
  let disposed = false, listGen = 0;
  onCleanup(() => { disposed = true; });
  const refresh = async () => {
    const gen = ++listGen;
    setListing(true); setListError(""); setNotice(null);
    try {
      const rows = await api.agyProviderAccounts();
      if (!disposed && gen === listGen) setAccounts(rows.filter(a => a.source === "cli" && a.id.startsWith("cli_")));
    } catch (e) {
      if (!disposed && gen === listGen) { setAccounts([]); setListError(String(e)); }
    } finally { if (!disposed && gen === listGen) setListing(false); }
  };
  onSettled(() => { void refresh(); });
  const check = async () => {
    if (checking() || !row()) return;
    const capture = key(), invalid = validateAgyOptions(props.provider);
    if (invalid) {setNotice({key:capture,error:invalid});return;}
    setChecking(true); setNotice(null);
    try {
      const ok = await api.agyProviderAuthStatus(agyProviderOptions(props.provider));
      if (!disposed && key() === capture) setNotice({key:capture,ok});
    } catch (e) {
      if (!disposed && key() === capture) setNotice({key:capture,error:String(e)});
    } finally { if (!disposed) setChecking(false); }
  };
  const changeAddress = (raw: string, field: HTMLInputElement) => {
    const parts = splitAgyProxy(raw);
    // Drop old credentials on destination changes, even if only the port changes.
    // Auth in a newly pasted URL is handled as a replacement and never rendered.
    setRejectedAddress(parts.invalid); setNotice(null);
    if (parts.invalid) {
      // Never persist the ambiguous raw text in a draft, a catalog call or
      // a plaintext field. Require an explicit corrected endpoint.
      field.value = "";
      props.onChange(p => {p.agyProxy = "";});
      return;
    }
    const newValue = parts.auth || parts.endpoint !== proxy().endpoint ? raw : props.provider.agyProxy;
    field.value = parts.endpoint;
    props.onChange(p => {p.agyProxy = newValue;});
  };
  return <section aria-label="AGY ACP 本机连接" class="lyra-fetch" style={{ display:"flex", "flex-direction":"column", "align-items":"stretch" }}>
    <div class="backend-fields">
      <label class="backend-field">
        <span class="field-label">反重力 CLI 账号</span>
        <select class="field-input" aria-label="AGY 账号" value={selected()} disabled={checking() || listing()} onChange={e => {
          const id=e.currentTarget.value;
          if(id!==selected() && accounts().some(a=>a.id===id)) {setNotice(null);props.onChange(p=>{p.agyAccount=id;p.agyBinary="";});}
        }}>
          <Show when={!row()}><option value={selected()} selected disabled>{legacy() ? "旧版账号（保留中）" : selected() ? "所选 CLI 账号待核对" : "请选择已保存的 CLI 账号"}</option></Show>
          <For each={accounts()}>{a=><option value={a.id} selected={a.id===selected()}>反重力 CLI · {a.name}</option>}</For>
        </select>
      </label>
      <label class="backend-field">
        <span class="field-label">代理</span>
        <select class="field-input" aria-label="AGY 代理模式" value={props.provider.agyProxyMode} disabled={checking()}
          onChange={e=>{const mode=e.currentTarget.value as AgyProxyMode;setRejectedAddress(false);setNotice(null);props.onChange(p=>{p.agyProxyMode=mode;p.agyProxy="";});}}>
          <option value="system" selected={props.provider.agyProxyMode==="system"}>使用系统代理</option>
          <option value="direct" selected={props.provider.agyProxyMode==="direct"}>直连（不使用代理）</option>
          <option value="manual" selected={props.provider.agyProxyMode==="manual"}>手动配置</option>
        </select>
      </label>
    </div>
    <Show when={props.provider.agyProxyMode==="manual"}>
      <div class="backend-fields">
        <label class="backend-field"><span class="field-label">代理地址</span>
          <input class="field-input" type="text" aria-label="AGY 代理地址" disabled={checking()} spellcheck={false} autocomplete="off" placeholder="如 socks5://127.0.0.1:1080" value={proxy().endpoint}
            onInput={e=>changeAddress(e.currentTarget.value,e.currentTarget)}
            onPaste={e=>{const raw=e.clipboardData?.getData("text");if(raw && /[@?#\\\r\n]/.test(raw)){e.preventDefault();changeAddress(raw,e.currentTarget);}}} />
        </label>
        <label class="backend-field"><span class="field-label">代理认证（可选）</span>
          <input class="field-input" type="password" aria-label="AGY 代理认证" autocomplete="off" placeholder="用户名:密码" value={proxy().auth} disabled={!/^\w+:\/\/.+/.test(proxy().endpoint) || checking()}
            onInput={e=>{const value=withAgyProxyAuth(proxy().endpoint,e.currentTarget.value);setNotice(null);props.onChange(p=>{p.agyProxy=value;});}} />
        </label>
      </div>
      <Show when={rejectedAddress() || proxy().invalid}><p class="field-hint lyra-error" role="alert">代理地址格式有误；请重新填写主机和端口，认证请分开填写或先将特殊字符进行 URL 编码。</p></Show>
    </Show>
    <Show when={props.provider.agyProxyMode==="system"}><p class="field-hint">优先使用 Windows / macOS 的静态代理；未配置时读取代理环境变量。Linux 使用代理环境变量。PAC / 自动发现请改为手动配置。</p></Show>
    <Show when={legacy()}><p class="field-hint">已保留旧版账号及登录数据，不会自动换号。请从列表明确选择 CLI 账号，保存后才会切换。</p></Show>
    <Show when={!listing() && !listError() && selected().startsWith("cli_") && !row()}><p class="field-hint lyra-error" role="alert">所选 CLI 账号已不在列表。原配置保留，请重新选择。</p></Show>
    <Show when={!listing() && !listError() && !accounts().length}><p class="field-hint">还没有可选账号。请先在设置 → 反重力 CLI 添加账号，再刷新。</p></Show>
    <p class="field-hint">模型列表显示：{label()}</p>
    <div style={{display:"flex",gap:"8px","flex-wrap":"wrap"}}>
      <button type="button" class="btn secondary" disabled={listing() || checking()} onClick={()=>void refresh()}>刷新账号</button>
      <button type="button" class="btn secondary" disabled={!row() || listing() || checking()} onClick={()=>void check()}>核对 CLI 账号</button>
    </div>
    <p class="field-hint" role="status" aria-live="polite">{checking() ? "正在核对所选账号…" : current()?.ok===true ? "官方 CLI 回报的邮箱与所选账号匹配，可获取模型。" :
      current()?.ok===false ? "官方 CLI 明确报告该账号没有登录。" : ""}</p>
    <Show when={current()?.error || listError()}><p class="field-hint lyra-error" role="alert">{current()?.error || listError()}</p></Show>
    <p class="field-hint">所选账号可以和当前终端不同。首次核对或获取模型时复用这个账号已保存的终端登录，不会切换默认账号或创建新账号。Windows / Linux 支持；macOS 暂不支持账号复用。</p>
  </section>;
}
