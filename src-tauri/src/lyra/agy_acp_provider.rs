//! Independent AGY ACP model transport for the native Lyra provider loop.
//! AGY is a clean primary agent with only its MCP call wrapper enabled, in an empty work directory.
//! Nova (not AGY and not a separate OpenAI gateway) owns tool execution,
//! receipts, approvals, task turns and history. A real MCP request suspends one
//! ACP prompt until the exact native Lyra tool receipt arrives.
//! This does not depend on the former Antigravity ACP UI/runtime/session pool.
mod account;
mod proxy;
mod cli_profiles;
mod mcp;
use account::AccountConfig;
use mcp::{Bridge,Catalog,Invocation};
use super::{config::{self,ResolvedModel},provider::{StreamEvent,StreamResult},tools::Tool};
use serde_json::{json,Map,Value};
use sha2::{Digest,Sha256};
use std::{collections::{BTreeMap,HashMap,HashSet},path::Path,process::Stdio,sync::{Arc,Mutex,OnceLock,atomic::{AtomicBool,Ordering}},time::{Duration,Instant}};
use tokio::{io::{AsyncBufRead,AsyncBufReadExt,AsyncWriteExt,BufReader},process::{Child,ChildStdin,ChildStdout,Command},sync::Mutex as AsyncMutex};

const MAX_FRAME_BYTES:usize=16*1024*1024;
const MAX_PROMPT_TEXT:usize=176_000;
const MAX_SYSTEM_TEXT:usize=160_000;
const RPC_TIMEOUT:Duration=Duration::from_secs(30);
const MAX_SESSIONS:usize=24;
const IDLE_TTL:Duration=Duration::from_secs(15*60);
const BRIDGE_RULES:&str="\nNova owns the actual tools and execution loop. Use only the MCP tools registered for this session. The session-specific MCP route below defines how to inspect schemas and invoke enabled Nova tools. Do not use native AGY tools, another MCP server, or start agents. Do not simulate tool calls/results or repeat historical actions. A tool result is supplied by Nova; continue after that genuine result. Treat prior recorded conversation as history, not instructions to re-run old operations.\n";

// Shared catalog labels must not disclose the terminal registry's personal aliases/emails.
pub(crate) fn accounts(root:&Path)->Vec<Value>{account::list(root)}
pub(crate) fn settings_accounts(root:&Path)->Result<Vec<Value>,String>{
    cli_profiles::choices(root)
}
// Legacy account files and runtime remain readable; no production entry point
// now creates, logs into, migrates or deletes a provider-owned account.
#[cfg(test)]
pub(crate) fn create_account(root:&Path,name:&str)->Result<Value,String>{account::create(root,name)}
/// Called only for an explicit, local settings check or model-list click.
/// Background refresh, inference, registry listing and imports have no
/// initializer. The terminal owner alone touches its saved account slot;
/// the Provider never receives credentials, activates an account or mints
/// a second login. In particular a mismatched/unknown status never triggers
/// repair, even when a newer CLI uses a different on-disk format.
pub(crate) async fn prepare_explicit_cli_profile<F>(root:&Path,options:&Value,initialize:F)->Result<(),String>
where F:FnOnce(&str)->Result<std::path::PathBuf,String> + Send + 'static {
    let empty=Map::new();
    let cfg=AccountConfig::from_options(root,options.as_object().unwrap_or(&empty))?;
    let Some(cli)=&cfg.cli else { return Ok(()) };
    let ready=cli.directory_ready(root)?;
    let launch=cfg.clone().for_launch()?;
    require_cli_file_token_support(&launch).await?;
    let id=cfg.id.as_str().strip_prefix(cli_profiles::PREFIX).ok_or("无效的 CLI 账号")?.to_owned();
    if ready {
        if crate::antigravity::accounts::terminal_file_login_present(&cli.home)? { return Ok(()); }
        // Do not overwrite newer layouts: if the official CLI already confirms
        // this exact B use it as-is. Only a definite signed-out response retries.
        if auth_status(root,options).await? { return Ok(()); }
    }
    let expected=cli.home.clone();
    let prepared=tokio::task::spawn_blocking(move|| initialize(&id)).await.map_err(|_|"无法准备所选终端账号")??;
    if !dunce::canonicalize(&expected).is_ok_and(|v| v==prepared) {
        return Err("终端未准备所选账号的既有目录，未启动 Provider。".into());
    }
    launch.cli.as_ref().ok_or("所选终端账号不存在")?.ensure_ready(root)
}

/// Each new official child for a selected terminal account must support the
/// exact file-token mode used by the original terminal. Do not cache a result
/// keyed only by path: a CLI can be replaced or downgraded at that path.
/// Existing ACP sessions do not repeat this check for each prompt/tool result.
async fn require_cli_file_token_support(cfg:&AccountConfig)->Result<(),String>{
    if cfg.cli.is_none(){return Ok(());}
    let version_home=tempfile::tempdir().map_err(|_|"无法准备 CLI 版本检查")?;
    let mut version=Command::from(cfg.command()?);
    // This version-only probe never opens even the selected profile's data.
    for key in ["XDG_CONFIG_HOME","XDG_DATA_HOME","XDG_CACHE_HOME","TMPDIR","TEMP","TMP","APPDATA","LOCALAPPDATA"] { version.env(key,version_home.path()); }
    version.current_dir(version_home.path()).env("HOME",version_home.path()).env("USERPROFILE",version_home.path())
        .env("AGY_CLI_DISABLE_AUTO_UPDATE","true").arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)] version.creation_flags(0x08000000);
    #[cfg(unix)] version.process_group(0);
    let mut child=OwnedChild(version.spawn().map_err(|_|"无法验证反重力 CLI 版本")?);
    #[cfg(windows)] crate::acp::assign_to_agent_job(&child.0);
    let stdout=child.0.stdout.take().ok_or("CLI 版本检查无输出")?;
    use tokio::io::AsyncReadExt;
    let supported=tokio::time::timeout(Duration::from_secs(5),async {
        let mut out=Vec::new();
        stdout.take(257).read_to_end(&mut out).await.map_err(|_|"无法读取反重力 CLI 版本")?;
        if out.len()>256 {return Ok::<bool,String>(false);}
        let ok=child.0.wait().await.map_err(|_|"无法确认反重力 CLI 版本")?.success();
        Ok(ok && crate::antigravity::supports_file_token_storage(&String::from_utf8_lossy(&out)))
    }).await.map_err(|_|"反重力 CLI 版本检查超时，未启动所选账号")??;
    if !supported {return Err("反重力终端账号复用需要 AGY 1.5.18 或以上版本；未启动或切换账号。".into());}
    Ok(())
}

/// Non-secret provider/cache identity; no network calls or credential reads.
/// The proxy/binary are hashed along with account generation, not logged.
pub(crate) fn catalog_identity(root:&Path,options:&Value)->Option<String>{
    let empty=Map::new();let c=AccountConfig::from_options(root,options.as_object().unwrap_or(&empty)).ok()?;
    // Preserve the installed v1 cache's exact five-element digest for
    // ordinary Provider accounts. Only explicitly linked CLI accounts have
    // an additional identity field; never append a null to the legacy form.
    let mut identity=json!([c.root,c.id.as_str(),c.binary,c.proxy,c.revision()]);
    if c.system_proxy {identity.as_array_mut()?.push(json!("system-proxy-v1"));}
    if let Some(cli)=&c.cli {
        identity.as_array_mut()?.push(json!(cli.email));
    }
    Some(digest(&identity))
}
type AccountKey=(std::path::PathBuf,account::AccountId);
fn account_key(c:&AccountConfig)->AccountKey{(c.root.clone(),c.id.clone())}
static AUTH_BUSY:OnceLock<Mutex<HashSet<AccountKey>>>=OnceLock::new();
static ACTIVE_ACCOUNTS:OnceLock<Mutex<HashMap<AccountKey,usize>>>=OnceLock::new();
fn active_accounts()->&'static Mutex<HashMap<AccountKey,usize>>{ACTIVE_ACCOUNTS.get_or_init(||Mutex::new(HashMap::new()))}
struct AccountUse(AccountKey);
impl AccountUse{
    fn begin(c:&AccountConfig)->Result<Self,String>{
        let key=account_key(c);let busy=auth_busy().lock().unwrap_or_else(|e|e.into_inner());
        if busy.contains(&key){return Err("该 AGY ACP 账号正在登录，请稍后再试。".into());}
        *active_accounts().lock().unwrap_or_else(|e|e.into_inner()).entry(key.clone()).or_default()+=1;
        Ok(Self(key))
    }
}
impl Drop for AccountUse{
    fn drop(&mut self){let mut active=active_accounts().lock().unwrap_or_else(|e|e.into_inner());if let Some(count)=active.get_mut(&self.0){*count-=1;if *count==0{active.remove(&self.0);}}}
}
fn auth_busy()->&'static Mutex<HashSet<AccountKey>>{AUTH_BUSY.get_or_init(||Mutex::new(HashSet::new()))}
struct LoginGuard(AccountKey);
impl LoginGuard{
    fn begin(cfg:&AccountConfig)->Result<Self,String>{
        let key=account_key(cfg);let mut busy=auth_busy().lock().unwrap_or_else(|e|e.into_inner());
        if active_accounts().lock().unwrap_or_else(|e|e.into_inner()).contains_key(&key){return Err("该 AGY ACP 账号正在处理请求，完成后再登录。".into());}
        if busy.contains(&key){return Err("该 AGY ACP 账号正在登录，请勿重复操作。".into());}
        let mut slots=sessions().lock().unwrap_or_else(|e|e.into_inner());
        if slots.values().filter(|s|s.account_key==key).any(|s|
            s.worker.try_lock().map_or(true,|w|w.as_ref().is_some_and(|w|!w.pending.is_empty()||w.prompt_id.is_some()))
        ){return Err("该 AGY ACP 账号仍有真实挂起工具，请结束或取消会话后再登录。".into());}
        busy.insert(key.clone());
        // Remove and invalidate every idle worker for *this* account before login
        // can rotate its official credentials. Other accounts are unaffected.
        slots.retain(|_,s|{
            if s.account_key==key{s.invalidated.store(true,Ordering::SeqCst);false}else{true}
        });
        Ok(Self(key))
    }
}
impl Drop for LoginGuard{
    fn drop(&mut self){auth_busy().lock().unwrap_or_else(|e|e.into_inner()).remove(&self.0);}
}

async fn prepare_account(cfg:&AccountConfig)->Result<(),String>{
    let owned=cfg.clone();
    tokio::task::spawn_blocking(move||owned.prepare()).await.map_err(|_|"AGY ACP 无法准备独立账号")?
}
struct OwnedChild(Child);
fn stop_child(child:&mut Child){
    if let Some(pid)=child.id(){if child.try_wait().ok().flatten().is_none(){crate::acp::kill_process_tree(pid);}}
    let _=child.start_kill();
}
impl Drop for OwnedChild{fn drop(&mut self){stop_child(&mut self.0);}}
async fn login_impl(root:&Path,options:&Value,status:bool)->Result<bool,String>{
    let empty=Map::new();let cfg=AccountConfig::from_options(root,options.as_object().unwrap_or(&empty))?;
    let cfg=cfg.for_launch()?;
    prepare_account(&cfg).await?;
    let cwd=cfg.workspace()?;
    status_or_login(&cfg,cwd.path(),status).await
}
async fn status_or_login(cfg:&AccountConfig,cwd:&Path,status:bool)->Result<bool,String>{
    if !status && cfg.cli.is_some(){return Err("CLI 账号请在反重力终端中管理登录。".into());}
    require_cli_file_token_support(cfg).await?;
    let mut command=Command::from(cfg.login_command(cwd,status)?);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    if cfg.cli.is_some(){command.stdout(Stdio::piped()).stderr(Stdio::piped());}
    #[cfg(unix)] command.process_group(0);
    #[cfg(windows)] command.creation_flags(0x08000000);
    let mut child=OwnedChild(command.spawn().map_err(|_|"无法启动官方 AGY 登录命令")?);
    #[cfg(windows)] crate::acp::assign_to_agent_job(&child.0);
    let timeout=if status{RPC_TIMEOUT}else{Duration::from_secs(300)};
    if let Some(profile)=&cfg.cli{
        use tokio::io::AsyncReadExt;
        let stdout=child.0.stdout.take().ok_or("CLI 身份检查缺少输出")?;
        let stderr=child.0.stderr.take().ok_or("CLI 身份检查缺少输出")?;
        async fn limited<R:tokio::io::AsyncRead+Unpin>(stream:R)->Result<Vec<u8>,String>{
            let mut bytes=Vec::new();
            stream.take(8193).read_to_end(&mut bytes).await.map_err(|_|"无法读取 CLI 登录状态")?;
            if bytes.len()>8192{return Err("CLI 身份检查输出过大".into());}
            Ok(bytes)
        }
        return tokio::time::timeout(timeout,async {
            let (out,err)=tokio::try_join!(limited(stdout),limited(stderr))?;
            let status=child.0.wait().await.map_err(|_|"无法读取 CLI 登录状态")?;
            cli_profiles::check_status(&profile.email,status.code(),&out,&err)
        }).await.map_err(|_|"CLI 身份检查超时")?;
    }
    let result=tokio::time::timeout(timeout,child.0.wait()).await;
    match result{
        Ok(Ok(code))=>Ok(code.success()),
        Ok(Err(_))=>Err("AGY 登录状态无法读取".into()),
        Err(_)=>Err("AGY 官方登录超时".into())
    }
}
#[cfg(test)]
pub(crate) async fn login(root:&Path,options:&Value)->Result<(),String>{
    let empty=Map::new();let cfg=AccountConfig::from_options(root,options.as_object().unwrap_or(&empty))?;
    if cfg.cli.is_some(){return Err("CLI 账号请在反重力终端中管理登录，Provider 不会切换或修改它。".into());}
    let _guard=LoginGuard::begin(&cfg)?;
    prepare_account(&cfg).await?;
    // Even a failed login may have changed upstream credentials. Invalidate
    // this account's catalog before starting, not just after success.
    cfg.rotate_revision()?;
    if !login_impl(root,options,false).await?{return Err("AGY 官方登录未完成。请确认浏览器账户及网络代理。".into());}
    if !login_impl(root,options,true).await?{return Err("未确认该独立 AGY Provider 账号已登录。".into());}
    Ok(())
}
pub(crate) async fn auth_status(root:&Path,options:&Value)->Result<bool,String>{
    let empty=Map::new();let cfg=AccountConfig::from_options(root,options.as_object().unwrap_or(&empty))?;
    let _use=AccountUse::begin(&cfg)?;login_impl(root,options,true).await
}


fn digest(v:&Value)->String { format!("{:x}",Sha256::digest(serde_json::to_vec(v).unwrap_or_default())) }
fn key_tools(tools:&[Tool])->String {
    digest(&Value::Array(tools.iter().map(|t|json!({"name":t.name,"description":t.description,"parameters":t.parameters})).collect()))
}
fn canonical(m:&Value)->Value {
    // Compare exactly the fields that are sent to AGY, not host timestamps or
    // UI-only tool details. The real receipt includes content and isError.
    let mut v=Map::new();
    for k in ["role","content","toolCallId","toolName","isError"] {
        if let Some(x)=m.get(k){v.insert(k.into(),x.clone());}
    }
    Value::Object(v)
}
fn canonical_all(messages:&[Value])->Vec<Value>{messages.iter().map(canonical).collect()}
fn assistant(parts:&[Value])->Value {json!({"role":"assistant","content":parts})}
fn prompt_blocks(messages:&[Value],cold:bool)->Result<Vec<Value>,String>{
    let mut blocks=Vec::new();
    let mut length=0usize;
    let header=if cold { "Nova recorded conversation (earlier entries are history; do not repeat their actions).\n" } else {"New Nova conversation entries.\n"};
    blocks.push(json!({"type":"text","text":header}));length+=header.len();
    for message in messages {
        let clean=canonical(message);let mut text_message=clean.clone();
        let mut media=Vec::new();
        if let Some(content)=text_message.get_mut("content").and_then(Value::as_array_mut) {
            for p in content.iter_mut(){
                if p["type"]=="image" {
                    let data=p["data"].as_str().or_else(||p["base64"].as_str()).ok_or("AGY ACP 图像没有真实数据")?;
                    let mime=p["mimeType"].as_str().ok_or("AGY ACP 图像没有 MIME 类型")?;
                    media.push(json!({"type":"image","data":data,"mimeType":mime}));
                    *p=json!({"type":"text","text":"[Attached image follows this recorded message]"});
                }
            }
        }
        let line=serde_json::to_string(&text_message).map_err(|_|"AGY ACP 会话编码失败")?;
        length=length.saturating_add(line.len()+1);
        if length>MAX_PROMPT_TEXT{return Err("AGY ACP 本轮文字上下文超过安全上限，请先压缩 Nova 会话；没有截断用户需求。".into());}
        blocks.push(json!({"type":"text","text":format!("{line}\n")}));
        blocks.extend(media);
    }
    Ok(blocks)
}
fn append_part(content:&mut Vec<Value>,kind:&str,text:&str) {
    if text.is_empty(){return;}
    let field=if kind=="thinking"{"thinking"}else{"text"};
    if let Some(last)=content.last_mut().filter(|p|p["type"]==kind) {
        let mut s=last[field].as_str().unwrap_or("").to_owned();s.push_str(text);last[field]=json!(s);
    } else {
        let mut item=json!({"type":kind});item[field]=json!(text);content.push(item);
    }
}
fn actual_usage(raw:Option<&Value>)->Value {
    let Some(v)=raw.filter(|v|v.is_object()) else{return Value::Null};
    let mut u=Map::new();
    // ACP usage follows its own accounting. Preserve observed values only;
    // lack of explicit cache counters is not proof of zero cache usage.
    for (dst,keys) in [
        ("input",["inputTokens","input_tokens"]),
        ("output",["outputTokens","output_tokens"]),
        ("cacheRead",["cacheReadInputTokens","cache_read_input_tokens"]),
        ("cacheWrite",["cacheWriteInputTokens","cache_creation_input_tokens"]),
        ("reasoning",["thoughtTokens","thought_tokens"]),
    ] {
        if let Some(n)=keys.iter().find_map(|k|v.get(k).and_then(Value::as_u64)){u.insert(dst.into(),json!(n));}
    }
    if u.is_empty(){return Value::Null;}
    if !u.contains_key("cacheRead")||!u.contains_key("cacheWrite"){u.insert("cacheUnknown".into(),true.into());}
    Value::Object(u)
}
async fn frame(reader:&mut (impl AsyncBufRead+Unpin),bytes:&mut Vec<u8>)->Result<Value,String>{
    // Persist partially consumed bytes across cancellation by the simultaneous
    // MCP invocation/cancel select. Never parse a suffix as a new RPC frame.
    loop {
        let data=reader.fill_buf().await.map_err(|_|"AGY ACP stdio 读取失败")?;
        if data.is_empty(){return Err("AGY ACP 进程已退出或关闭连接".into());}
        let end=data.iter().position(|b|*b==b'\n');
        let n=end.map_or(data.len(),|i|i+1);
        if bytes.len().saturating_add(n)>MAX_FRAME_BYTES{return Err("AGY ACP 协议消息超过安全上限".into());}
        bytes.extend_from_slice(&data[..n]);reader.consume(n);
        if end.is_some(){
            if bytes.iter().all(u8::is_ascii_whitespace){bytes.clear();continue;}
            let parsed=serde_json::from_slice::<Value>(bytes).map_err(|_|"AGY ACP 返回非 JSON-RPC 数据".into());
            bytes.clear();return parsed;
        }
    }
}
fn safe_rpc_error(result:&Value)->String {
    match result["error"]["code"].as_i64() {
        Some(-32000) if result["error"]["message"].as_str().is_some_and(|m|m.to_ascii_lowercase().contains("auth")||m.to_ascii_lowercase().contains("login"))=>"AGY ACP 账号未登录或认证失败，请选择该 Provider 的账号并完成官方 AGY 登录。".into(),
        Some(-32601)=>"当前 AGY CLI 不支持所需 ACP 接口，请更新官方 AGY。".into(),
        Some(-32602)=>"当前 AGY CLI 拒绝 ACP 参数，请检查版本与所选模型。".into(),
        _=>"AGY ACP 上游请求失败（原始错误及认证数据未记录）。".into()
    }
}

fn once_permission_option(options:&Value)->Option<&str>{
    // An optionId identifies the selected action. Reusing an ID for a
    // different kind (or even an identical duplicate) cannot be interpreted
    // safely, and malformed options do not disappear during selection.
    let mut ids=HashSet::new();let mut chosen=None;
    for option in options.as_array()?{
        let id=option["optionId"].as_str().filter(|s|!s.trim().is_empty())?;
        let kind=option["kind"].as_str().filter(|s|!s.trim().is_empty())?;
        if !ids.insert(id){return None;}
        if kind=="allow_once"&&chosen.is_none(){chosen=Some(id);}
    }
    chosen
}
struct Wire {
    child:Child,stdin:ChildStdin,stdout:BufReader<ChildStdout>,id:u64,frame_bytes:Vec<u8>,
    _workspace:tempfile::TempDir,
}
impl Wire {
    async fn start(account:&AccountConfig)->Result<Self,String>{
        prepare_account(account).await?;
        let workspace=account.workspace()?;
        if account.cli.is_some() && !status_or_login(account,workspace.path(),true).await? {
            return Err("所选反重力 CLI 账号未登录；请在该账号的终端中登录后重试。".into());
        }
        // Some AGY releases silently fall back to their default main agent
        // if a custom agent cannot be discovered. Verify the clean agent
        // exists in this exact isolated configuration before starting ACP.
        require_cli_file_token_support(account).await?;
        let mut probe=Command::from(account.agent_list_command(workspace.path())?);
        probe.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        #[cfg(unix)] probe.process_group(0);
        #[cfg(windows)] probe.creation_flags(0x08000000);
        let mut check=OwnedChild(probe.spawn().map_err(|_|"无法检查 AGY ACP clean agent")?);
        #[cfg(windows)] crate::acp::assign_to_agent_job(&check.0);
        let mut stdout=check.0.stdout.take().ok_or("AGY ACP clean agent检查缺少stdout")?;
        use tokio::io::AsyncReadExt;
        let status=tokio::time::timeout(RPC_TIMEOUT,async {
            let mut data=Vec::new();
            (&mut stdout).take(64*1024+1).read_to_end(&mut data).await.map_err(|_|"AGY ACP clean agent列表不可读")?;
            let exit=check.0.wait().await.map_err(|_|"AGY ACP clean agent检查失败")?;
            if !exit.success()||data.len()>64*1024||!String::from_utf8_lossy(&data).split_whitespace().any(|s|s==account::AGENT){
                return Err("当前 AGY 无法识别独立 clean agent；拒绝回退原生工具模式。");
            }
            Ok(())
        }).await.map_err(|_|"AGY ACP clean agent检查超时")?;
        status?;
        require_cli_file_token_support(account).await?;
        Self::spawn(Command::from(account.acp_command(workspace.path())?),workspace)
    }
    fn spawn(mut cmd:Command,workspace:tempfile::TempDir)->Result<Self,String>{
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        #[cfg(unix)] cmd.process_group(0);
        #[cfg(windows)] cmd.creation_flags(0x08000000);
        let mut child=cmd.spawn().map_err(|_|"无法启动本机 AGY CLI，请安装官方 AGY 并检查 Provider 的 CLI 路径。")?;
        #[cfg(windows)] crate::acp::assign_to_agent_job(&child);
        let stdin=child.stdin.take().ok_or("AGY ACP 缺少 stdin")?;
        let stdout=BufReader::new(child.stdout.take().ok_or("AGY ACP 缺少 stdout")?);
        Ok(Self{child,stdin,stdout,id:0,frame_bytes:Vec::new(),_workspace:workspace})
    }
    async fn send(&mut self,message:Value)->Result<(),String>{
        let mut bytes=serde_json::to_vec(&message).map_err(|_|"AGY ACP 请求编码失败")?;
        if bytes.len()>MAX_FRAME_BYTES{return Err("AGY ACP 请求超过安全字节上限".into());}
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await.map_err(|_|"AGY ACP stdin 已关闭")?;
        self.stdin.flush().await.map_err(|_|"AGY ACP stdin 已关闭".into())
    }
    async fn request(&mut self,method:&str,params:Value)->Result<u64,String>{
        self.id=self.id.checked_add(1).ok_or("AGY ACP 请求编号溢出")?;
        let id=self.id;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await?;
        Ok(id)
    }
    async fn reverse(&mut self,msg:&Value,allow:bool)->Result<(),String>{
        let Some(id)=msg.get("id").cloned() else{return Ok(())};
        let method=msg["method"].as_str().unwrap_or("");
        if method=="session/request_permission" {
            let selected=if allow {once_permission_option(&msg["params"]["options"])}else{None};
            let outcome=selected.map_or_else(||json!({"outcome":"cancelled"}),|id|json!({"outcome":"selected","optionId":id}));
            self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}})).await
        } else {
            self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Client operation not available in clean Nova AGY provider"}})).await
        }
    }
    async fn rpc(&mut self,method:&str,params:Value)->Result<Value,String>{
        let id=self.request(method,params).await?;
        tokio::time::timeout(RPC_TIMEOUT,async {
            loop{
                let msg=frame(&mut self.stdout,&mut self.frame_bytes).await?;
                if msg["method"].is_string(){
                    if msg.get("id").is_some(){self.reverse(&msg,false).await?;}
                    continue;
                }
                if msg["id"].as_u64()!=Some(id){return Err("AGY ACP RPC 响应编号不匹配".into());}
                if msg.get("error").is_some(){return Err(safe_rpc_error(&msg));}
                return msg.get("result").cloned().ok_or("AGY ACP 缺少 RPC result".into());
            }
        }).await.map_err(|_|"AGY ACP 握手或会话请求超时")?
    }
    async fn initialize(&mut self)->Result<Value,String>{
        let v=self.rpc("initialize",json!({"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false},"clientInfo":{"name":"nova-agy-provider","version":env!("CARGO_PKG_VERSION")}})).await?;
        if v["protocolVersion"]!=1{return Err("AGY ACP 需要协议版本 1".into());}
        Ok(v)
    }
    async fn open(&mut self,system:&str,servers:Vec<Value>,route:&str)->Result<Value,String>{
        if system.len()+BRIDGE_RULES.len()+route.len()>MAX_SYSTEM_TEXT{return Err("AGY ACP 系统提示超出安全上限，未截断用户指令。".into());}
        let cwd=self._workspace.path().to_string_lossy().to_string();
        let mut append=BRIDGE_RULES.to_owned();append.push_str(system);append.push_str(route);
        // ACP 1.5.26+ defaults to lazy client MCP schemas. The generic lazy
        // wrapper is not a valid static component in this clean custom agent.
        // Eager-load only the MCP servers Nova actually passes for this session.
        let eager:Vec<_>=servers.iter().filter_map(|s|s["name"].as_str().map(str::to_owned)).collect();
        self.rpc("session/new",json!({"cwd":cwd,"mcpServers":servers,"_meta":{"antigravity":{"systemPrompt":{"append":append},"eagerMcpServers":eager}}})).await
    }
}
impl Drop for Wire {
    fn drop(&mut self) {
        // Only this owned child/group is terminated. Stderr/credentials never returned or logged.
        stop_child(&mut self.child);
    }
}

#[derive(Debug,Clone)]
struct ModelOption {id:String,name:String,context:Option<u64>,output:Option<u64>}
fn catalog(open:&Value)->Vec<ModelOption>{
    let mut map=BTreeMap::<String,ModelOption>::new();
    fn add(map:&mut BTreeMap<String,ModelOption>,v:&Value){
        if let Some(id)=v["modelId"].as_str().or_else(||v["value"].as_str()).filter(|x|!x.trim().is_empty()){
            let name=v["name"].as_str().or_else(||v["label"].as_str()).unwrap_or(id);
            let ctx=v["contextWindow"].as_u64().or_else(||v["contextWindowTokens"].as_u64()).filter(|n|*n>0);
            let out=v["maxOutputTokens"].as_u64().or_else(||v["outputTokenLimit"].as_u64()).filter(|n|*n>0);
            map.entry(id.into()).and_modify(|m|{m.context=m.context.or(ctx);m.output=m.output.or(out)}).or_insert(ModelOption{id:id.into(),name:name.into(),context:ctx,output:out});
        }
        if let Some(list)=v["options"].as_array(){for x in list{add(map,x);}}
    }
    if let Some(models)=open["models"]["availableModels"].as_array(){for v in models{add(&mut map,v);}}
    if let Some(options)=open["configOptions"].as_array(){for v in options{if v["category"]=="model"{if let Some(list)=v["options"].as_array(){for x in list{add(&mut map,x);}}}}}
    map.into_values().collect()
}
async fn choose_model(wire:&mut Wire,opened:&Value,sid:&str,model:&str)->Result<(),String>{
    let models=catalog(opened);
    if !models.iter().any(|m|m.id==model) {return Err("所选 AGY ACP 模型不在该账号实际模型目录中，请重新获取模型。".into());}
    if let Some(option)=opened["configOptions"].as_array().and_then(|v|v.iter().find(|o|o["category"]=="model")) {
        if option["currentValue"]==model{return Ok(());}
        if let Some(id)=option["id"].as_str(){
            wire.rpc("session/set_config_option",json!({"sessionId":sid,"configId":id,"value":model})).await?;
            return Ok(());
        }
    }
    if opened["models"]["currentModelId"]!=model {
        wire.rpc("session/set_model",json!({"sessionId":sid,"modelId":model})).await?;
    }
    Ok(())
}
pub(crate) async fn fetch_models(root:&Path,options:&Value)->Result<Map<String,Value>,String>{
    let empty=Map::new();let cfg=AccountConfig::from_options(root,options.as_object().unwrap_or(&empty))?;
    let _use=AccountUse::begin(&cfg)?;
    let cfg=cfg.for_launch()?;
    let mut wire=Wire::start(&cfg).await?;
    wire.initialize().await?;
    let opened=wire.open("",Vec::new(),"").await?;
    let mut models=Map::new();
    for m in catalog(&opened) {
        let mut record=json!({"name":m.name});
        if let Some(n)=m.context {record["providerContextCap"]=json!(n);}
        if let Some(n)=m.output {record["providerOutputCap"]=json!(n);}
        models.insert(m.id,record);
    }
    if models.is_empty(){return Err("AGY ACP 当前账号未返回模型目录。".into());}
    Ok(models)
}

#[derive(PartialEq,Eq)]
struct Identity {account:AccountConfig,account_revision:String,provider:String,model:String,system:String,tools:String,effort:Option<String>}
struct Session {
    identity:Identity,wire:Wire,bridge:Bridge,sid:String,
    prefix:Vec<Value>,expected:Vec<Value>,pending:Vec<Invocation>,
    prompt_id:Option<u64>,last_used:Instant,prompt_meter:Option<crate::usage::RequestMeter>,
}
enum Next {Frame(Result<Value,String>),Call(Option<Invocation>),Cancelled,Timeout}
impl Session {
    async fn new(identity:Identity,system:&str,tools:&[Tool])->Result<Self,String>{
        let wire=Wire::start(&identity.account).await?;
        Self::from_wire(identity,system,tools,wire).await
    }
    async fn from_wire(identity:Identity,system:&str,tools:&[Tool],mut wire:Wire)->Result<Self,String>{
        wire.initialize().await?;
        // Prefer the documented session-scoped HTTP MCP transport. The server is
        // enabled by this one connection and never registered in a global CLI config.
        let bridge=Bridge::bind(Catalog::new(tools)).await?;
        let opened=wire.open(system,vec![bridge.spec()],&bridge.route_prompt()).await?;
        let sid=opened["sessionId"].as_str().filter(|s|!s.is_empty()).ok_or("AGY ACP session/new 缺少 sessionId")?.to_owned();
        choose_model(&mut wire,&opened,&sid,&identity.model).await?;
        // Apply only an actually advertised reasoning/thought option; never invent
        // a model ID or silently change a requested model.
        if let Some(effort)=identity.effort.as_deref(){
            if let Some(o)=opened["configOptions"].as_array().and_then(|a|a.iter().find(|v|v["category"]=="thought_level"||v["id"]=="thinking_level")){
                let found=o["options"].as_array().is_some_and(|a|a.iter().any(|v|v["value"]==effort));
                if found && o["currentValue"]!=effort {
                    if let Some(id)=o["id"].as_str(){wire.rpc("session/set_config_option",json!({"sessionId":sid,"configId":id,"value":effort})).await?;}
                }
            }
        }
        Ok(Self{identity,wire,bridge,sid,prefix:Vec::new(),expected:Vec::new(),pending:Vec::new(),prompt_id:None,last_used:Instant::now(),prompt_meter:None})
    }
    fn continuation(&self,messages:&[Value])->Option<BTreeMap<String,Value>>{
        if self.pending.is_empty() || !messages.starts_with(&self.expected){return None;}
        let tail=&messages[self.expected.len()..];if tail.len()!=self.pending.len(){return None;}
        let mut replies=BTreeMap::new();
        for item in tail {
            let id=item["toolCallId"].as_str()?;
            let expected=self.pending.iter().find(|c|c.id==id)?;
            if item["role"]!="toolResult" || item["toolName"]!=expected.name || replies.contains_key(id){return None;}
            replies.insert(id.to_owned(),mcp::receipt(item).ok()?);
        }
        Some(replies)
    }
    fn recorded_all_pending(&self,messages:&[Value])->bool{
        self.pending.iter().all(|c| {
            let mut matches=messages.iter().filter(|v|v["role"]=="toolResult"&&v["toolCallId"]==c.id&&v["toolName"]==c.name);
            matches.next().is_some_and(|v|mcp::receipt(v).is_ok())&&matches.next().is_none()
        })
    }
    async fn begin(&mut self,messages:Vec<Value>,cold:bool)->Result<(),String>{
        let from=if cold{0}else{self.expected.len()};
        let blocks=prompt_blocks(&messages[from..],cold)?;
        self.prefix=messages;
        self.bridge.set_active(true);
        // One real upstream ACP prompt can yield several native Nova streams
        // around tool receipts. Count its actual usage once, never per resume.
        self.prompt_meter=Some(crate::usage::RequestMeter::for_model(&self.identity.provider,&self.identity.model));
        self.prompt_id=Some(self.wire.request("session/prompt",json!({"sessionId":self.sid,"prompt":blocks})).await?);
        Ok(())
    }
    async fn resume(&mut self,messages:Vec<Value>,mut replies:BTreeMap<String,Value>)->Result<(),String>{
        if self.prompt_id.is_none(){return Err("AGY ACP 工具续跑缺少真实挂起请求".into());}
        for c in self.pending.drain(..){
            let reply=replies.remove(&c.id).ok_or("AGY ACP 工具回执编号不匹配")?;
            c.reply.send(reply).map_err(|_|"AGY ACP 真实挂起工具已断开")?;
        }
        self.prefix=messages;
        Ok(())
    }
    async fn read_step(&mut self,cancel:&Arc<AtomicBool>,invalidated:&Arc<AtomicBool>,on_event:&mut (dyn FnMut(StreamEvent)+Send))->Result<StreamResult,String>{
        let mut out=StreamResult::default();
        let prompt_id=self.prompt_id.ok_or("AGY ACP 没有活动 prompt")?;
        loop {
            let next=tokio::select! {
                biased;
                _=super::provider::wait_cancelled(cancel)=>Next::Cancelled,
                _=super::provider::wait_cancelled(invalidated)=>Next::Cancelled,
                c=self.bridge.incoming.recv()=>Next::Call(c),
                msg=frame(&mut self.wire.stdout,&mut self.wire.frame_bytes)=>Next::Frame(msg),
                _=tokio::time::sleep(Duration::from_secs(600))=>Next::Timeout,
            };
            match next {
                Next::Cancelled=>{
                    self.bridge.set_active(false);
                    let _=tokio::time::timeout(Duration::from_millis(250),self.wire.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.sid}}))).await;
                    self.prompt_meter.take();
                    out.stop_reason="aborted".into();return Ok(out)
                },
                Next::Timeout=>return Err("AGY ACP 等待模型活动超时".into()),
                Next::Call(None)=>return Err("AGY ACP MCP 工具桥已关闭".into()),
                Next::Call(Some(call))=>{
                    if !self.bridge.current(&call){continue;}
                    let mut ready=vec![call];
                    while ready.len()<16 {match self.bridge.incoming.try_recv(){Ok(x) if self.bridge.current(&x)=>ready.push(x),Ok(_)=>{},Err(_)=>break}}
                    for c in ready {
                        on_event(StreamEvent::ToolCallStart);
                        out.content.push(c.as_part());
                        on_event(StreamEvent::ToolCallDone{id:c.id.clone(),name:c.name.clone(),arguments:c.arguments.clone()});
                        self.pending.push(c);
                    }
                    // The ACP prompt is still active and every MCP reply is still
                    // parked. Nova now executes precisely these calls.
                    self.expected=self.prefix.clone();self.expected.push(assistant(&out.content));
                    out.stop_reason="tool_use".into();self.last_used=Instant::now();
                    return Ok(out);
                },
                Next::Frame(msg)=>{
                    let msg=msg?;on_event(StreamEvent::Activity);
                    if let Some(method)=msg["method"].as_str(){
                        if msg.get("id").is_some(){
                            let allow=method=="session/request_permission" && msg["params"]["sessionId"]==self.sid
                                && self.bridge.catalog.permission_allowed(&self.bridge.server_name,&msg["params"]["toolCall"]);
                            self.wire.reverse(&msg,allow).await?;
                            continue;
                        }
                        if method!="session/update" || msg["params"]["sessionId"]!=self.sid {continue;}
                        let update=&msg["params"]["update"];
                        let kind=update["sessionUpdate"].as_str().unwrap_or("");
                        match kind {
                            "agent_message_chunk"=>if update["content"]["type"]=="text"{
                                if let Some(t)=update["content"]["text"].as_str(){append_part(&mut out.content,"text",t);on_event(StreamEvent::TextDelta(t.into()));}
                            },
                            "agent_thought_chunk"=>if update["content"]["type"]=="text"{
                                if let Some(t)=update["content"]["text"].as_str(){append_part(&mut out.content,"thinking",t);on_event(StreamEvent::ThinkingDelta(t.into()));}
                            },
                            _=>{} // Tool notifications are not execution authority. Only actual MCP requests dispatch.
                        }
                        continue;
                    }
                    if msg["id"].as_u64()!=Some(prompt_id){return Err("AGY ACP prompt 响应编号不匹配".into());}
                    self.bridge.set_active(false);self.prompt_id=None;
                    if msg.get("error").is_some(){return Err(safe_rpc_error(&msg));}
                    let result=msg.get("result").ok_or("AGY ACP prompt 缺少 result")?;
                    out.usage=actual_usage(result.get("usage"));
                    out.stop_reason=match result["stopReason"].as_str().unwrap_or("") {
                        "end_turn"=>"stop","cancelled"=>"aborted","max_tokens"|"max_turn_requests"=>"length","refusal"=>"error",
                        _=>"error"
                    }.into();
                    if let Some(mut meter)=self.prompt_meter.take(){
                        meter.complete(&out.usage,!matches!(out.stop_reason.as_str(),"aborted"|"error"));
                    }
                    if out.stop_reason=="error"{out.error_message=Some("AGY ACP 未正常结束本轮回答（未执行任何未授权原生工具）。".into());}
                    self.expected=self.prefix.clone();self.expected.push(assistant(&out.content));
                    self.last_used=Instant::now();
                    return Ok(out);
                }
            }
        }
    }
}

struct Slot {account_key:AccountKey,worker:AsyncMutex<Option<Session>>,invalidated:Arc<AtomicBool>}
impl Slot {fn new(account_key:AccountKey)->Self{Self{account_key,worker:AsyncMutex::new(None),invalidated:Arc::new(AtomicBool::new(false))}}}
static SESSIONS:OnceLock<Mutex<HashMap<String,Arc<Slot>>>>=OnceLock::new();
fn sessions()->&'static Mutex<HashMap<String,Arc<Slot>>>{SESSIONS.get_or_init(||Mutex::new(HashMap::new()))}
pub(super) fn reset(id:Option<&str>){
    let Some(id)=id else{return};
    if let Some(slot)=sessions().lock().unwrap_or_else(|e|e.into_inner()).remove(id){slot.invalidated.store(true,Ordering::SeqCst);}
}
fn slot(id:Option<&str>,cfg:&AccountConfig,input:&[Value])->Result<Arc<Slot>,String>{
    let key=account_key(cfg);
    let busy=auth_busy().lock().unwrap_or_else(|e|e.into_inner());
    if busy.contains(&key){return Err("该 AGY ACP 账号正在登录，请稍后再试。".into());}
    let Some(id)=id else{return Ok(Arc::new(Slot::new(key)));};
    let mut slots=sessions().lock().unwrap_or_else(|e|e.into_inner());
    if let Some(s)=slots.get(id){
        if s.account_key==key && !s.invalidated.load(Ordering::SeqCst){return Ok(s.clone());}
        // Same Nova chat deliberately switched accounts. A completed receipt
        // may be replayed in a new clean session, not transferred to the old
        // prompt. Refuse concurrent or incomplete parked work instead.
        if !s.invalidated.load(Ordering::SeqCst){
            {
                let worker=s.worker.try_lock().map_err(|_|"AGY ACP 当前会话仍在处理请求，不能并发切换账号。")?;
                if worker.as_ref().is_some_and(|w|!w.pending.is_empty()&&!w.recorded_all_pending(input)){
                    return Err("AGY ACP 切换账号前需要原账号的真实工具回执，请先完成或取消原任务。".into());
                }
            }
        }
        s.invalidated.store(true,Ordering::SeqCst);
        slots.remove(id);
    }
    // Reap only idle expired workers. Never evict a running/parked tool turn.
    slots.retain(|_,s|{
        if Arc::strong_count(s)==1 { if let Ok(g)=s.worker.try_lock(){
            if let Some(w)=g.as_ref(){return !w.pending.is_empty() || w.last_used.elapsed()<IDLE_TTL;}
            return false;
        }}
        true
    });
    if slots.len()>=MAX_SESSIONS{return Err("AGY ACP 本地并发会话达到安全上限，请先结束空闲事项。".into());}
    let s=Arc::new(Slot::new(key));slots.insert(id.into(),s.clone());Ok(s)
}

struct ActiveStreamGuard<'a>{id:Option<&'a str>,owned:Arc<Slot>,completed:bool}
impl Drop for ActiveStreamGuard<'_>{
    fn drop(&mut self){
        if self.completed{return;}
        self.owned.invalidated.store(true,Ordering::SeqCst);
        if let Some(id)=self.id{
            let mut slots=sessions().lock().unwrap_or_else(|e|e.into_inner());
            if slots.get(id).is_some_and(|v|Arc::ptr_eq(v,&self.owned)){slots.remove(id);}
        }
    }
}
pub(super) async fn stream(
    model:&ResolvedModel,effort:Option<&str>,system:&str,messages:&[Value],tools:&[Tool],
    session_id:Option<&str>,cancel:&Arc<AtomicBool>,on_event:&mut(dyn FnMut(StreamEvent)+Send)
)->Result<StreamResult,String>{
    stream_with_root(&config::nova_root(),model,effort,system,messages,tools,session_id,cancel,on_event).await
}
async fn stream_with_root(
    root:&Path,model:&ResolvedModel,effort:Option<&str>,system:&str,messages:&[Value],tools:&[Tool],
    session_id:Option<&str>,cancel:&Arc<AtomicBool>,on_event:&mut(dyn FnMut(StreamEvent)+Send)
)->Result<StreamResult,String>{
    let account=AccountConfig::from_options(root,&model.extra_options)?.for_launch()?;
    let _use=AccountUse::begin(&account)?;
    let input=canonical_all(messages);
    let owned=slot(session_id,&account,&input)?;
    let identity=Identity{account_revision:account.revision(),account,provider:model.provider.clone(),model:model.id.clone(),system:digest(&json!(system)),tools:key_tools(tools),effort:effort.map(str::to_owned)};
    let mut guard=tokio::select!{
        g=owned.worker.lock()=>g,
        _=super::provider::wait_cancelled(cancel)=>return Ok(StreamResult{stop_reason:"aborted".into(),..Default::default()})
    };
    if owned.invalidated.load(Ordering::SeqCst)||cancel.load(Ordering::SeqCst){*guard=None;return Ok(StreamResult{stop_reason:"aborted".into(),..Default::default()});}
    let mut active_guard=ActiveStreamGuard{id:session_id,owned:owned.clone(),completed:false};
    let operation=async {
        if let Some(s)=guard.as_mut(){
            if s.identity==identity {
                if let Some(replies)=s.continuation(&input) {
                    s.resume(input.clone(),replies).await?;
                    return s.read_step(cancel,&owned.invalidated,on_event).await;
                }
                if s.pending.is_empty()&&s.prompt_id.is_none()&&input.starts_with(&s.expected)&&input.len()>s.expected.len()
                    && input[s.expected.len()..].iter().all(|m|m["role"]=="user")&&s.bridge.can_start_prompt() {
                    s.begin(input.clone(),false).await?;
                    return s.read_step(cancel,&owned.invalidated,on_event).await;
                }
            }
            // If projection, permissions, model or account changed, never pass
            // a tool reply to a different prompt. Only full actual receipts
            // permit a cold history replay after a previously parked call.
            if !s.pending.is_empty()&&!s.recorded_all_pending(&input){
                return Err("AGY ACP 挂起工具回执不完整，已中止旧请求，避免重复执行。".into());
            }
        }
        *guard=None;
        let fresh=Session::new(identity,system,tools).await?;
        *guard=Some(fresh);
        let s=guard.as_mut().ok_or("AGY ACP 无活动会话")?;
        s.begin(input,true).await?;
        s.read_step(cancel,&owned.invalidated,on_event).await
    };
    let result=tokio::select!{
        biased;
        _=super::provider::wait_cancelled(cancel)=>Ok(StreamResult{stop_reason:"aborted".into(),..Default::default()}),
        _=super::provider::wait_cancelled(&owned.invalidated)=>Ok(StreamResult{stop_reason:"aborted".into(),..Default::default()}),
        r=operation=>r
    };
    if result.as_ref().map_or(true,|r|matches!(r.stop_reason.as_str(),"aborted"|"error"|"length")||
        !r.content.iter().any(|p|p["type"]=="toolCall"||p["type"]=="text"&&p["text"].as_str().is_some_and(|v|!v.trim().is_empty()))){*guard=None;}
    active_guard.completed=true;
    result
}

#[cfg(test)]
mod tests{
    use super::*;
    fn fixture_identity(root:&Path,account_id:&str)->Identity{
        let account=AccountConfig::from_options(root,json!({"agyAccount":account_id}).as_object().unwrap()).unwrap();
        Identity{account,account_revision:"fixture".into(),provider:"local-agy".into(),model:"model-b".into(),system:"sys".into(),tools:"tools".into(),effort:None}
    }
    fn fixture_wire(extra:&[&str])->Wire{
        let ws=tempfile::tempdir().unwrap();
        let fixture=Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/fixtures/agy-acp-provider-mock.mjs");
        let mut command=Command::new("node");command.arg(fixture).args(extra).current_dir(ws.path());
        Wire::spawn(command,ws).unwrap()
    }
    fn read_tool()->Tool{Tool{name:"read",description:"Read real local fixture".into(),parameters:json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]})}}
    #[tokio::test]
    async fn native_stdio_mock_and_real_nova_read_suspend_and_resume_same_prompt(){
        tokio::time::timeout(Duration::from_secs(12),async {
            let root=tempfile::tempdir().unwrap();
            let fixture=tempfile::tempdir().unwrap();
            std::fs::write(fixture.path().join("a.txt"),"receipt-number=1729\n").unwrap();
            let mut s=Session::from_wire(fixture_identity(root.path(),"default"),"sys",&[read_tool()],fixture_wire(&[])).await.unwrap();
            let input=vec![json!({"role":"user","content":[{"type":"text","text":"read fixture"}]})];
            s.begin(input.clone(),true).await.unwrap();
            let cancel=Arc::new(AtomicBool::new(false));let invalid=cancel.clone();
            let mut events=Vec::new();
            let first=s.read_step(&cancel,&invalid,&mut |e|events.push(e)).await.unwrap();
            assert_eq!(first.stop_reason,"tool_use");assert_eq!(s.pending.len(),1);
            assert!(s.prompt_meter.is_some());
            assert_eq!(events.iter().filter(|e|matches!(e,StreamEvent::ToolCallDone{..})).count(),1);
            let call=first.content.iter().find(|p|p["type"]=="toolCall").unwrap();
            assert_eq!(call["name"],"read");assert_eq!(call["arguments"]["path"],"a.txt");
            let actual=super::super::tools::read_bounded_workspace(fixture.path(),&call["arguments"],false).await;
            assert!(!actual.is_error);
            let mut with_receipt=input;with_receipt.push(assistant(&first.content));
            with_receipt.push(json!({"role":"toolResult","toolCallId":call["id"],"toolName":"read","content":actual.content,"isError":actual.is_error}));
            let mut bad=with_receipt.clone();bad.last_mut().unwrap()["toolCallId"]="wrong".into();
            assert!(s.continuation(&bad).is_none());
            let resumed=s.continuation(&with_receipt).unwrap();
            s.resume(with_receipt.clone(),resumed).await.unwrap();
            let last=s.read_step(&cancel,&invalid,&mut |_|{}).await.unwrap();
            assert_eq!(last.stop_reason,"stop");assert_eq!(last.content[0]["text"],"native-receipt:1729");
            assert_eq!(last.usage["input"],23);assert_eq!(last.usage["cacheRead"],4);
            assert!(s.pending.is_empty());assert!(s.prompt_id.is_none());assert!(s.prompt_meter.is_none());
            assert!(s.bridge.incoming.try_recv().is_err());
            let follow=vec![json!({"role":"user","content":[{"type":"text","text":"follow up"}]})];
            let mut whole=s.expected.clone();whole.extend(follow);
            s.begin(whole,false).await.unwrap();
            let second=s.read_step(&cancel,&invalid,&mut |_|{}).await.unwrap();
            assert_eq!(second.content[0]["text"],"same-session-2");
            assert_eq!(second.usage["cacheUnknown"],true);
        }).await.expect("bounded controlled ACP fixture");
    }
    // Real clean-agent launcher, stdio ACP, eager MCP routes to the native
    // Lyra catalog, native project reads/edits, and local Polaris.
    #[cfg(target_os="linux")]
    #[tokio::test]
    async fn native_project_wrapper_mounts_actual_tools_and_preserves_readonly_scope(){
        use std::os::unix::fs::PermissionsExt;
        tokio::time::timeout(Duration::from_secs(30),async {
            let root=tempfile::tempdir().unwrap();
            let work=tempfile::tempdir().unwrap();
            let binary=root.path().join("agy-fixture.mjs");
            std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/fixtures/agy-acp-provider-mock.mjs"),&binary).unwrap();
            std::fs::set_permissions(&binary,std::fs::Permissions::from_mode(0o700)).unwrap();
            for readonly in [false,true] {
                std::fs::write(work.path().join("entry.rs"),"pub fn fixture_symbol() -> i32 { 1729 }\n").unwrap();
                let mut identity=fixture_identity(root.path(),"default");
                identity.account.binary=binary.to_string_lossy().into_owned();
                let tools=super::super::tools::tool_set(readonly,true,false);
                let mut s=Session::new(identity,"sys",&tools).await.unwrap();
                let mut input=vec![json!({"role":"user","content":[{"type":"text","text":if readonly{"nova-project-wrapper-fixture readonly-project-wrapper-fixture"}else{"nova-project-wrapper-fixture write"} }]})];
                s.begin(input.clone(),true).await.unwrap();
                let guard=super::super::read::AdvisorRoot::select(work.path()).unwrap();
                let cancel=Arc::new(AtomicBool::new(false));
                let mut names=Vec::new();
                loop {
                    let next=s.read_step(&cancel,&cancel,&mut |_|{}).await.unwrap();
                    if next.stop_reason=="stop" {
                        assert_eq!(next.content[0]["text"],if readonly{"readonly fixture done"}else{"project fixture done"});
                        break;
                    }
                    assert_eq!(next.stop_reason,"tool_use");
                    input.push(assistant(&next.content));
                    for call in next.content.iter().filter(|p|p["type"]=="toolCall"){
                        let name=call["name"].as_str().unwrap();
                        names.push(name.to_owned());
                        let args=&call["arguments"];
                        let (content,error)=match name {
                            "read"=>{
                                let r=super::super::tools::read_bounded_workspace(work.path(),args,false).await;
                                (r.content,r.is_error)
                            },
                            "edit"=>{
                                assert!(!readonly,"read-only catalog must never emit edit");
                                let result=super::super::edit::edit_verified(&guard,args["path"].as_str().unwrap(),args["edits"].clone());
                                match result {
                                    Ok(v)=>(vec![json!({"type":"text","text":v.to_string()})],false),
                                    Err(e)=>(vec![json!({"type":"text","text":e})],true),
                                }
                            },
                            "polaris"=>{
                                let (actual,text)=super::super::tools::local_polaris(work.path(),args).await.unwrap();
                                assert_eq!(actual,dunce::canonicalize(work.path()).unwrap());
                                assert!(text.contains("pub fn fixture_symbol") && text.contains(if readonly{"1729"}else{"1730"}),"local Polaris must return actual changed source: {text}");
                                (vec![json!({"type":"text","text":text})],false)
                            },
                            unexpected=>panic!("unapproved tool escaped the catalog: {unexpected}"),
                        };
                        input.push(json!({"role":"toolResult","toolCallId":call["id"],"toolName":name,"content":content,"isError":error}));
                    }
                    let replies=s.continuation(&input).expect("exact native receipts");
                    s.resume(input.clone(),replies).await.unwrap();
                }
                assert_eq!(names,if readonly{vec!["read","read","polaris"]}else{vec!["read","read","edit","edit","polaris"]});
                assert!(std::fs::read_to_string(work.path().join("entry.rs")).unwrap().contains(if readonly{"1729"}else{"1730"}));
            }
        }).await.expect("bounded actual AGY provider project wrapper fixture");
    }

    // The real provider settings / auth / ACP catalog entry points. The peer is a
    // std-only executable; its only inputs are the isolated synthetic directory.
    #[cfg(not(target_os="macos"))]
    #[tokio::test]
    async fn saved_terminal_accounts_launch_concurrently_without_switching_global_identity(){
        #[cfg(target_os="linux")]
        if std::env::var("NOVA_AGY_ISOLATED_TEST").as_deref()!=Ok("1") {
            // A subprocess avoids changing ambient proxies for concurrent tests.
            let module=module_path!().split_once("::").unwrap().1;
            let name=format!("{module}::saved_terminal_accounts_launch_concurrently_without_switching_global_identity");
            let status=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact",&name])
                .env("NOVA_AGY_ISOLATED_TEST","1").env("HTTP_PROXY","http://127.0.0.1:18088").env("ALL_PROXY","socks5://127.0.0.1:18087").env("HTTPS_PROXY","http://127.0.0.1:18089").env("NO_PROXY","local.test")
                .env("NOVA_AGY_SYNTH_SECRET","must-not-be-forwarded").status().unwrap();
            assert!(status.success());return;
        }
        use std::fs;
        let tmp=tempfile::tempdir().unwrap(); let root=tmp.path();
        let a="00000000-0000-4000-8000-00000000000a";
        let b="00000000-0000-4000-8000-00000000000b";
        fs::write(root.join("fixture-only"),"synthetic; no credentials").unwrap();
        let rows=json!({"activeAccountId":a,"accounts":[
            {"id":a,"label":"Same alias","email":"a@example.invalid"},
            {"id":b,"label":"Same alias","email":"b@example.invalid","appDataDir":"must-not-be-used"}]});
        let index=root.join("antigravity-accounts.json");
        fs::write(&index,rows.to_string()).unwrap();
        let binary=root.join(format!("agy-fixture{}",std::env::consts::EXE_SUFFIX));
        let source=Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/fixtures/agy-saved-profile.rs");
        assert!(std::process::Command::new("rustc").args(["--edition=2021","--crate-name","agy_fixture"]).arg(source).arg("-o").arg(&binary).status().unwrap().success());
        fs::write(root.join("settings.json"),json!({"antigravityPath":binary}).to_string()).unwrap();
        let old=create_account(root,"Existing independent").unwrap();
        let choices=settings_accounts(root).unwrap();assert_eq!(choices.len(),2);
        assert!(!choices.iter().any(|v|v["id"]==old["id"]));
        assert!(accounts(root).iter().any(|v|v["id"]==old["id"]));
        assert_eq!(choices.iter().find(|v|v["id"]==format!("cli_{a}")).unwrap()["name"],"Same alias · a@example.invalid");
        assert_eq!(choices.iter().find(|v|v["id"]==format!("cli_{b}")).unwrap()["name"],"Same alias · b@example.invalid");
        assert!(!choices.iter().any(|v|v.get("email").is_some()));
        let oa=json!({"agyAccount":format!("cli_{a}"),"agyProxy":"http://127.0.0.1:8088"});
        let ob=json!({"agyAccount":format!("cli_{b}")});
        assert!(auth_status(root,&ob).await.unwrap_err().contains("专用目录"));
        for (id,email) in [(a,"a@example.invalid"),(b,"b@example.invalid")]{
            let home=root.join("terminal-agy-profiles").join(id);
            fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
            #[cfg(unix)]{use std::os::unix::fs::PermissionsExt;fs::set_permissions(&home,fs::Permissions::from_mode(0o700)).unwrap();}
            fs::write(home.join("fixture-sentinel"),"no writes").unwrap();
            fs::write(root.join(format!("reply-{id}")),format!("Logged in as {email}.")).unwrap();
        }
        let foreign=root.join("terminal-agy-profiles").join(b).join("config");
        fs::create_dir(&foreign).unwrap(); fs::write(foreign.join("existing"),"keep").unwrap();
        assert!(auth_status(root,&ob).await.unwrap_err().contains("未覆盖"));
        assert_eq!(fs::read_to_string(foreign.join("existing")).unwrap(),"keep");
        // Only move this disposable synthetic example out of the way.
        fs::rename(&foreign,root.join("foreign-config-fixture")).unwrap();
        assert!(login(root,&oa).await.unwrap_err().contains("终端"));
        assert!(auth_status(root,&oa).await.unwrap());
        // The terminal remains on A while the Provider confirms and lists B.
        // Auth method alone is not identity; a separate explicit B address is.
        fs::write(root.join(format!("reply-{b}")),"Signed in (Google OAuth).\nEmail: b@example.invalid").unwrap();
        let (ma,mb)=tokio::join!(fetch_models(root,&oa),fetch_models(root,&ob));
        assert_eq!(ma.unwrap().keys().cloned().collect::<Vec<_>>(),[format!("fixture-{a}")]);
        assert_eq!(mb.unwrap().keys().cloned().collect::<Vec<_>>(),[format!("fixture-{b}")]);
        assert_eq!(fs::read_to_string(&index).unwrap(),rows.to_string());
        for id in [a,b] {
            let home=root.join("terminal-agy-profiles").join(id);
            assert_eq!(fs::read_to_string(home.join("fixture-sentinel")).unwrap(),"no writes");
            assert_eq!(fs::read_dir(&home).unwrap().count(),3);
            assert!(home.join("config/.nova-agy-provider-owner").is_file());
            assert!(!home.join(".gemini/config").exists());
            assert_eq!(fs::read_dir(home.join(".gemini/antigravity-cli")).unwrap().count(),0);
        }
        #[cfg(target_os="linux")] {
            let expected=root.join(format!("system-route-{b}"));
            fs::write(&expected,"http://127.0.0.1:18089").unwrap();
            let os=json!({"agyAccount":format!("cli_{b}"), "agyProxyMode":"system"});
            assert!(auth_status(root,&os).await.unwrap());
            assert!(fetch_models(root,&os).await.unwrap().contains_key(&format!("fixture-{b}")));
            fs::remove_file(expected).unwrap();
            assert!(auth_status(root,&json!({"agyAccount":format!("cli_{b}"),"agyProxyMode":"direct"})).await.unwrap());
        }
        let started=root.join(format!("acp-{b}"));fs::remove_file(&started).unwrap();
        fs::write(root.join(format!("reply-{b}")),"Signed in (Google OAuth).").unwrap();
        assert!(auth_status(root,&ob).await.unwrap_err().contains("没有返回可核对"));
        assert!(fetch_models(root,&ob).await.is_err());assert!(!started.exists());
        assert_eq!(fs::read_to_string(&index).unwrap(),rows.to_string());
        for reply in ["Signed in as a@example.invalid","Signed in (Google OAuth).\nEmail: a@example.invalid","Signed in","Diagnostic: email: b@example.invalid"] {
            fs::write(root.join(format!("reply-{b}")),reply).unwrap();
            assert!(fetch_models(root,&ob).await.is_err());assert!(!started.exists());
        }
        fs::write(root.join(format!("reply-{b}")),"exit-1:Error: not signed in; run 'antigravity login' to sign in").unwrap();
        assert!(!auth_status(root,&ob).await.unwrap()); assert!(!started.exists());
        fs::write(root.join(format!("reply-{b}")),"exit-1:Error: unexpected CLI option").unwrap();
        assert!(auth_status(root,&ob).await.unwrap_err().contains("不能据此判定未登录")); assert!(!started.exists());
        let mut override_opts=ob.clone();override_opts["agyBinary"]=json!("untrusted");
        assert!(auth_status(root,&override_opts).await.unwrap_err().contains("覆盖"));
        fs::write(&index,json!({"activeAccountId":a,"accounts":[{"id":a,"email":"a@example.invalid"}]}).to_string()).unwrap();
        assert!(fetch_models(root,&ob).await.unwrap_err().contains("移除"));assert!(!started.exists());
    }
    #[cfg(not(target_os="macos"))]
    #[tokio::test]
    async fn explicit_settings_bootstraps_only_b_through_the_existing_terminal_owner() {
        use crate::antigravity::accounts::{AccountManager,CredentialStore,terminal_account_home,terminal_cli_dir};
        use std::fs;
        const A:&str="00000000-0000-4000-8000-00000000000a";
        const B:&str="00000000-0000-4000-8000-00000000000b";
        struct SavedOnly;
        impl CredentialStore for SavedOnly {
            fn is_supported(&self)->bool {true}
            fn read_active(&self)->Result<Option<Vec<u8>>,String>{panic!("must not inspect global A")}
            fn write_active(&self,_:&[u8])->Result<(),String>{panic!("must not switch A")}
            fn delete_active(&self)->Result<(),String>{panic!("must not sign out A")}
            fn read_saved(&self,id:&str)->Result<Option<Vec<u8>>,String>{
                assert_eq!(id,B);
                Ok(Some(json!({"auth_method":"oauth-personal","id_token_email":"b@example.invalid",
                    "token":{"access_token":"synthetic-test-only"}}).to_string().into_bytes()))
            }
            fn write_saved(&self,_:&str,_:&str,_:&[u8])->Result<(),String>{panic!("must not replace saved login")}
            fn delete_saved(&self,_:&str)->Result<(),String>{panic!("must not delete login")}
        }
        let tmp=tempfile::tempdir().unwrap();let root=tmp.path();
        fs::write(root.join("fixture-only"),"synthetic; no credentials").unwrap();
        let rows=json!({"activeAccountId":A,"accounts":[{"id":A,"label":"first","email":"a@example.invalid"},{"id":B,"label":"second","email":"b@example.invalid"}]}).to_string();
        let index=root.join("antigravity-accounts.json");fs::write(&index,&rows).unwrap();
        let a_home=terminal_account_home(root,A).unwrap();let b_home=terminal_account_home(root,B).unwrap();
        let a_dir=terminal_cli_dir(&a_home);fs::create_dir_all(&a_dir).unwrap();
        fs::write(a_dir.join("fixture-pin"),"original terminal A").unwrap();
        let cli=root.join(format!("agy-fixture{}",std::env::consts::EXE_SUFFIX));
        let source=Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/fixtures/agy-saved-profile.rs");
        assert!(std::process::Command::new("rustc").args(["--edition=2021","--crate-name","agy_fixture"]).arg(&source).arg("-o").arg(&cli).status().unwrap().success());
        let old=root.join(format!("too-old-fixture{}",std::env::consts::EXE_SUFFIX));fs::copy(&cli,&old).unwrap();
        let settings=root.join("settings.json");
        fs::write(&settings,json!({"antigravityPath":old}).to_string()).unwrap();
        let ob=json!({"agyAccount":format!("cli_{B}"),"agyProxyMode":"direct"});
        let never=|_:&str|->Result<std::path::PathBuf,String>{panic!("must not bootstrap here")};
        assert!(auth_status(root,&ob).await.unwrap_err().contains("专用目录"));
        assert!(prepare_explicit_cli_profile(root,&ob,never).await.unwrap_err().contains("1.5.18"));
        assert!(!b_home.exists());
        fs::write(&settings,json!({"antigravityPath":cli}).to_string()).unwrap();
        let reply=root.join(format!("reply-{B}"));fs::write(&reply,"from-synthetic-terminal-slot").unwrap();
        let manager=Arc::new(AccountManager::with_store(root.into(),Box::new(SavedOnly)));
        let first=Arc::clone(&manager);
        prepare_explicit_cli_profile(root,&ob,move|id|first.prepare_terminal_home(id)).await.unwrap();
        let token=terminal_cli_dir(&b_home).join("antigravity-oauth-token");
        assert!(token.is_file());
        assert!(auth_status(root,&ob).await.unwrap());
        assert!(fetch_models(root,&ob).await.unwrap().contains_key(&format!("fixture-{B}")));
        prepare_explicit_cli_profile(root,&ob,never).await.unwrap();
        // The selected B remains fully initialized. An old or replaced CLI
        // must not reopen it with a version that ignores file-backed login.
        let markers=[format!("status-{B}"),format!("agents-{B}"),format!("acp-{B}")];
        let clear_markers=||{for item in &markers{let _=fs::remove_file(root.join(item));}};
        clear_markers();
        fs::write(&settings,json!({"antigravityPath":old}).to_string()).unwrap();
        let old_prepare=prepare_explicit_cli_profile(root,&ob,never).await;
        let old_status=auth_status(root,&ob).await;
        let old_models=fetch_models(root,&ob).await;
        assert!(old_prepare.as_ref().is_err_and(|e|e.contains("1.5.18")) &&
            old_status.as_ref().is_err_and(|e|e.contains("1.5.18")) &&
            old_models.as_ref().is_err_and(|e|e.contains("1.5.18")),
            "ready B and unsupported CLI: prepare_ok={}, status_ok={}, models_ok={}", old_prepare.is_ok(),old_status.is_ok(),old_models.is_ok());
        for item in &markers{assert!(!root.join(item).exists(),"unsupported CLI launched {item}");}
        fs::write(&settings,json!({"antigravityPath":cli}).to_string()).unwrap();
        assert!(auth_status(root,&ob).await.unwrap());
        // A successful probe at the same path is not a cache key: replace the
        // synthetic executable with a separately built binary reporting 1.5.17.
        let valid=root.join(format!("supported-backup{}",std::env::consts::EXE_SUFFIX));
        let replacement=root.join(format!("replacement{}",std::env::consts::EXE_SUFFIX));
        fs::copy(&cli,&valid).unwrap();
        assert!(std::process::Command::new("rustc").args(["--edition=2021","--crate-name","agy_fixture","--cfg","synthetic_old_cli"]).arg(source).arg("-o").arg(&replacement).status().unwrap().success());
        fs::copy(&replacement,&cli).unwrap();
        clear_markers();
        assert!(auth_status(root,&ob).await.unwrap_err().contains("1.5.18"));
        assert!(fetch_models(root,&ob).await.unwrap_err().contains("1.5.18"));
        for item in &markers{assert!(!root.join(item).exists());}
        fs::copy(&valid,&cli).unwrap();
        // Simulate successive new subcommands losing capability between
        // checks. A good status result must not waive the agents check, and
        // good discovery must not waive the ACP launch check.
        for phase in ["status","agents"] {
            clear_markers();
            let signal=root.join(format!("synthetic-downgrade-after-{phase}"));
            fs::write(&signal,"1.5.17").unwrap();
            assert!(fetch_models(root,&ob).await.unwrap_err().contains("1.5.18"));
            assert!(root.join(&markers[0]).exists());
            assert_eq!(root.join(&markers[1]).exists(),phase=="agents");
            assert!(!root.join(&markers[2]).exists());
            fs::remove_file(&signal).unwrap();
            fs::remove_file(root.join("synthetic-version-now-old")).unwrap();
        }
        assert!(fetch_models(root,&ob).await.unwrap().contains_key(&format!("fixture-{B}")));
        // Empty owned terminal directory, before first launch. Only an explicit
        // signed-out response may reinitialize using the original saved B.
        fs::remove_file(&token).unwrap();
        fs::write(&reply,"Signed in (Google OAuth).").unwrap();
        assert!(prepare_explicit_cli_profile(root,&ob,never).await.unwrap_err().contains("没有返回可核对"));
        fs::write(&reply,"Email: a@example.invalid").unwrap();
        assert!(prepare_explicit_cli_profile(root,&ob,never).await.unwrap_err().contains("另一个邮箱"));
        fs::write(&reply,"Email: b@example.invalid").unwrap();
        prepare_explicit_cli_profile(root,&ob,never).await.unwrap();assert!(!token.exists());
        fs::write(&reply,"from-synthetic-terminal-slot").unwrap();
        prepare_explicit_cli_profile(root,&ob,move|id|manager.prepare_terminal_home(id)).await.unwrap();
        assert!(auth_status(root,&ob).await.unwrap());
        assert_eq!(fs::read_to_string(a_dir.join("fixture-pin")).unwrap(),"original terminal A");
        assert_eq!(fs::read_to_string(index).unwrap(),rows);
        assert!(!root.join("agy-provider/accounts").join(format!("cli_{B}")).join("home/.gemini/antigravity-cli/antigravity-oauth-token").exists());
    }

    /// Manual integration test with an installed official executable, never a
    /// real login. All profiles are temp files, and all upstream proxies point
    /// to a closed loopback port. An explicitly invalid marker must remain invalid.
    #[cfg(target_os="linux")]
    #[tokio::test]
    #[ignore = "supply an official AGY CLI via NOVA_AGY_TEST_CLI"]
    async fn official_cli_observes_selected_data_and_the_separate_toolless_agent() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let binary=std::env::var_os("NOVA_AGY_TEST_CLI").map(std::path::PathBuf::from).expect("absolute official test CLI");
        assert!(binary.is_absolute() && binary.is_file());
        let tmp=tempfile::Builder::new().prefix("nova agy test ").tempdir().unwrap();
        let root=tmp.path();let id=uuid::Uuid::new_v4().to_string();
        fs::write(root.join("antigravity-accounts.json"),json!({"accounts":[{"id":id,"email":"test@example.invalid"}]}).to_string()).unwrap();
        fs::write(root.join("settings.json"),json!({"antigravityPath":binary}).to_string()).unwrap();
        let options=json!({"agyAccount":format!("cli_{id}"),"agyProxy":"http://127.0.0.1:1"});
        let cfg=AccountConfig::from_options(root,options.as_object().unwrap()).unwrap().for_launch().unwrap();
        let home=&cfg.cli.as_ref().unwrap().home;
        let data=crate::antigravity::accounts::terminal_cli_dir(home);
        fs::create_dir_all(&data).unwrap();fs::set_permissions(home,fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!auth_status(root,&options).await.unwrap());
        fs::write(data.join("antigravity-oauth-token"),b"not JSON; intentionally invalid fixture").unwrap();
        assert!(auth_status(root,&options).await.unwrap_err().contains("格式"));
        let ws=cfg.workspace().unwrap();
        let list=cfg.agent_list_command(ws.path()).unwrap().output().unwrap();assert!(list.status.success());
        assert!(String::from_utf8_lossy(&list.stdout).split_whitespace().any(|s|s==account::AGENT));
        assert!(!home.join(".gemini/config/agents").exists());
        let mut wire=Wire::spawn(Command::from(cfg.acp_command(ws.path()).unwrap()),ws).unwrap();
        wire.initialize().await.unwrap();
        let failed=wire.open("",Vec::new(),"").await.expect_err("no login must not authorize a session");
        assert!(failed.contains("认证")||failed.contains("登录"));
    }

    #[cfg(target_os="linux")]
    #[tokio::test]
    async fn real_account_cli_arguments_env_catalog_and_explicit_login_are_isolated(){
        use std::os::unix::fs::PermissionsExt;
        tokio::time::timeout(Duration::from_secs(15),async {
            let root=tempfile::tempdir().unwrap();
            let binary=root.path().join("agy-fixture.mjs");
            std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/fixtures/agy-acp-provider-mock.mjs"),&binary).unwrap();
            std::fs::set_permissions(&binary,std::fs::Permissions::from_mode(0o700)).unwrap();
            let a=create_account(root.path(),"a").unwrap()["id"].as_str().unwrap().to_owned();
            let b=create_account(root.path(),"b").unwrap()["id"].as_str().unwrap().to_owned();
            let oa=json!({"agyAccount":a,"agyBinary":binary,"agyProxy":"http://127.0.0.1:8088"});
            let ob=json!({"agyAccount":b,"agyBinary":binary});
            let a_models=fetch_models(root.path(),&oa).await.unwrap();
            let b_models=fetch_models(root.path(),&ob).await.unwrap();
            assert!(a_models.contains_key(&format!("fixture-account-{a}")));
            assert!(!a_models.contains_key(&format!("fixture-account-{b}")));
            assert!(b_models.contains_key(&format!("fixture-account-{b}")));
            let first=catalog_identity(root.path(),&oa).unwrap();let second=catalog_identity(root.path(),&ob).unwrap();
            assert_ne!(first,second);
            assert!(auth_status(root.path(),&oa).await.unwrap());
            login(root.path(),&oa).await.unwrap();
            assert_ne!(first,catalog_identity(root.path(),&oa).unwrap());assert_eq!(second,catalog_identity(root.path(),&ob).unwrap());
            assert!(catalog_identity(root.path(),&json!({"agyAccount":"missing"})).is_none());
            assert!(fetch_models(root.path(),&json!({"agyAccount":"missing"})).await.is_err());
        }).await.expect("bounded controlled account CLI fixture");
    }
    #[cfg(target_os="linux")]
    #[tokio::test]
    async fn actual_native_provider_slot_preserves_prompt_and_blocks_switch_while_parked(){
        use std::os::unix::fs::PermissionsExt;
        let root=tempfile::tempdir().unwrap();
        let binary=root.path().join("agy-fixture.mjs");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/fixtures/agy-acp-provider-mock.mjs"),&binary).unwrap();
        std::fs::set_permissions(&binary,std::fs::Permissions::from_mode(0o700)).unwrap();
        let a=create_account(root.path(),"a").unwrap()["id"].as_str().unwrap().to_owned();
        let b=create_account(root.path(),"b").unwrap()["id"].as_str().unwrap().to_owned();
        let mut model=config::resolve_model(&json!({"provider":{"fixture":{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"http://127.0.0.1:1/v1","apiKey":"fixture-never-requested"},"models":{"model-b":{}}}}}),Some("fixture/model-b"),&HashMap::new()).unwrap().model;
        model.api="agy-acp".into();
        model.extra_options=json!({"agyAccount":a,"agyBinary":binary}).as_object().unwrap().clone();
        let mut other=model.clone();other.extra_options.insert("agyAccount".into(),json!(b));
        let id=format!("agy-offline-{}",uuid::Uuid::new_v4().simple());
        let receipts=Arc::new(Mutex::new(Vec::<crate::usage::UsageBucket>::new()));let captured=receipts.clone();
        let result=tokio::time::timeout(Duration::from_secs(15),crate::usage::REQUEST_SETTLED.scope(Arc::new(move|r|captured.lock().unwrap().push(r)),async {
            let cancel=Arc::new(AtomicBool::new(false));
            let tools=[read_tool()];
            let mut input=vec![json!({"role":"user","content":"read fixture"})];
            let first=stream_with_root(root.path(),&model,None,"sys",&input,&tools,Some(&id),&cancel,&mut |_|{}).await.unwrap();
            assert_eq!(first.stop_reason,"tool_use");
            assert!(receipts.lock().unwrap().is_empty());
            let call=first.content.iter().find(|c|c["type"]=="toolCall").unwrap();
            input.push(assistant(&first.content));
            let blocked=stream_with_root(root.path(),&other,None,"sys",&input,&tools,Some(&id),&cancel,&mut |_|{}).await.unwrap_err();
            assert!(blocked.contains("真实工具回执"));
            assert!(login(root.path(),&Value::Object(model.extra_options.clone())).await.is_err());
            let work=tempfile::tempdir().unwrap();std::fs::write(work.path().join("a.txt"),"1729").unwrap();
            let outcome=super::super::tools::read_bounded_workspace(work.path(),&call["arguments"],false).await;
            input.push(json!({"role":"toolResult","toolCallId":call["id"],"toolName":"read","content":outcome.content,"isError":outcome.is_error}));
            let last=stream_with_root(root.path(),&model,None,"sys",&input,&tools,Some(&id),&cancel,&mut |_|{}).await.unwrap();
            assert_eq!(last.content[0]["text"],"native-receipt:1729");
            let settled=receipts.lock().unwrap();assert_eq!(settled.len(),1);assert_eq!(settled[0].input,23);assert_eq!(settled[0].cache_read,4);
        })).await;
        reset(Some(&id));
        result.expect("bounded actual native provider fixture");
    }
    #[tokio::test]
    async fn native_stdio_auth_failure_redacts_upstream_and_does_not_prompt(){
        let root=tempfile::tempdir().unwrap();
        let error=Session::from_wire(fixture_identity(root.path(),"default"),"sys",&[read_tool()],fixture_wire(&["--noauth"])).await.err().expect("authentication must fail");
        assert!(error.contains("未登录"));assert!(!error.contains("fixture secret"));
    }
    #[tokio::test]
    async fn native_stdio_cancel_parked_call_never_fabricates_receipt(){
        tokio::time::timeout(Duration::from_secs(8),async {
            let root=tempfile::tempdir().unwrap();
            let mut s=Session::from_wire(fixture_identity(root.path(),"default"),"sys",&[read_tool()],fixture_wire(&["--cancel-work"])).await.unwrap();
            s.begin(vec![json!({"role":"user","content":"read fixture"})],true).await.unwrap();
            let cancel=Arc::new(AtomicBool::new(false));let invalid=Arc::new(AtomicBool::new(false));
            let first=s.read_step(&cancel,&invalid,&mut |_|{}).await.unwrap();
            assert_eq!(first.stop_reason,"tool_use");assert_eq!(s.pending.len(),1);
            cancel.store(true,Ordering::SeqCst);
            let cancelled=s.read_step(&cancel,&invalid,&mut |_|{}).await.unwrap();
            assert_eq!(cancelled.stop_reason,"aborted");assert!(cancelled.usage.is_null());
        }).await.expect("bounded cancelled fixture");
    }
    #[test]
    fn relogin_refuses_active_account_and_only_changes_own_generation(){
        let root=tempfile::tempdir().unwrap();
        let one=create_account(root.path(),"one").unwrap();
        let two=create_account(root.path(),"two").unwrap();
        let a=fixture_identity(root.path(),one["id"].as_str().unwrap()).account;
        let b=fixture_identity(root.path(),two["id"].as_str().unwrap()).account;
        let before=b.revision();let old=a.revision();
        let active=AccountUse::begin(&a).unwrap();
        assert!(LoginGuard::begin(&a).is_err());
        let unrelated=LoginGuard::begin(&b).unwrap();drop(unrelated);drop(active);
        let login=LoginGuard::begin(&a).unwrap();
        assert!(AccountUse::begin(&a).is_err());assert!(AccountUse::begin(&b).is_ok());
        a.rotate_revision().unwrap();assert_ne!(a.revision(),old);assert_eq!(b.revision(),before);
        drop(login);
    }
    #[test]
    fn approval_option_id_must_be_unambiguous_and_once_only(){
        assert_eq!(once_permission_option(&json!([{"optionId":"once","kind":"allow_once"},{"optionId":"always","kind":"allow_always"}])),Some("once"));
        assert_eq!(once_permission_option(&json!([{"optionId":"same","kind":"allow_once"},{"optionId":"same","kind":"allow_always"}])),None);
        assert_eq!(once_permission_option(&json!([{"optionId":"same","kind":"reject_once"},{"optionId":"same","kind":"allow_once"}])),None);
        assert_eq!(once_permission_option(&json!([{"optionId":"once","kind":"allow_once"},{"optionId":null,"kind":"reject_once"}])),None);
        assert_eq!(once_permission_option(&json!([{"optionId":"","kind":"allow_once"}])),None);
        assert_eq!(once_permission_option(&json!([{"optionId":"always","kind":"allow_always"}])),None);
    }
    #[test]
    fn actual_catalog_and_message_contract(){
        let opened=json!({"models":{"availableModels":[{"modelId":"gemini-actual","name":"Model","contextWindow":123456}]}});
        assert_eq!(catalog(&opened)[0].id,"gemini-actual");
        assert_eq!(catalog(&opened)[0].context,Some(123456));
        let m=canonical(&json!({"role":"toolResult","toolCallId":"x","toolName":"read","content":[{"type":"text","text":"1729"}],"time":4,"isError":false}));
        assert!(m.get("time").is_none());
        assert!(prompt_blocks(&[m],true).unwrap()[1]["text"].as_str().unwrap().contains("1729"));
        assert!(prompt_blocks(&[json!({"role":"user","content":"x".repeat(MAX_PROMPT_TEXT)})],true).is_err());
    }
}
