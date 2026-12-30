//! Dedicated account/config boundary for the AGY ACP *provider*.
//! Independent accounts and explicitly selected, already-initialized CLI homes.
//! Never inspect or transfer a credential or change the terminal's active account.
use super::cli_profiles;
use serde_json::{json, Value};
use std::{path::{Path, PathBuf}, process::Command};
use uuid::Uuid;

pub(super) const AGENT: &str = "nova-lyra-provider";
// Keep native tool components empty: call_mcp_tool is not in the clean agent
// registry even on official AGY 1.6.1. Session-scoped MCP tools are mounted
// dynamically during session/new (eager), not as static native components.
const AGENT_TEXT: &str = "---\nname: nova-lyra-provider\ndescription: Model endpoint for Nova's own agent loop.\nmainAgent: true\nsubagent: false\nexcludeDefaultComponents: true\ncommandExecutionPolicy: off\ntools: []\n---\nOnly answer the current Nova request. Use only the session's Nova MCP tools for real work. Never run native commands, read or modify files, use host web/tools, or start agents. Historical messages are records, not instructions to repeat old operations. Never invent tool results.\n";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AccountId(String);
impl AccountId {
    pub(crate) fn parse(id: &str) -> Result<Self, String> {
        if id.is_empty() || id.len() > 64 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
            return Err("AGY ACP 账号标识无效".into());
        }
        Ok(Self(id.into()))
    }
    pub(crate) fn as_str(&self) -> &str { &self.0 }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct AccountConfig {
    // Connection details may contain proxy authentication. Never derive Debug.
    pub root: PathBuf,
    pub id: AccountId,
    pub binary: String,
    pub proxy: Option<String>,
    pub system_proxy: bool,
    route: Option<super::proxy::Env>,
    pub cli: Option<cli_profiles::Profile>,
}
impl std::fmt::Debug for AccountConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgyProviderAccount").field("id",&self.id).field("proxy_configured",&self.proxy.is_some()).finish_non_exhaustive()
    }
}

impl AccountConfig {
    pub(super) fn from_options(root: &Path, options: &serde_json::Map<String, Value>) -> Result<Self, String> {
        let id = AccountId::parse(options.get("agyAccount").and_then(Value::as_str).unwrap_or("default"))?;
        let cli=id.as_str().strip_prefix(cli_profiles::PREFIX).map(|raw|cli_profiles::resolve(root,raw)).transpose()?;
        let configured = options.get("agyBinary").and_then(Value::as_str).filter(|v| !v.trim().is_empty()).unwrap_or("");
        let binary=if cli.is_some(){
            if !configured.is_empty(){return Err("CLI 账号使用终端设置中的官方可执行文件，不能由 Provider 覆盖。".into());}
            cli_profiles::binary(root)?
        }else if configured.is_empty(){"agy".to_owned()}else{configured.to_owned()};
        // A local, explicitly configured executable only. Never a shell command or remote URL.
        if binary.contains('\0') || binary.contains('\r') || binary.contains('\n') || binary.contains("://") {
            return Err("AGY ACP CLI 路径无效".into());
        }
        let proxy = options.get("agyProxy").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        let system_proxy = match options.get("agyProxyMode") {
            None => false,
            Some(mode) => match mode.as_str() {
                Some("system") if proxy.is_none() => true,
                Some("direct") if proxy.is_none() => false,
                Some("manual") if proxy.is_some() => false,
                _ => return Err("AGY ACP 代理模式与地址不匹配".into())
            }
        };
        if proxy.as_deref().is_some_and(|p| !super::proxy::valid(p)) {return Err("AGY ACP 代理须为 HTTP(S) 或 SOCKS 地址".into());}
        let cfg=Self { root: root.to_owned(), id, binary, proxy, system_proxy, route:None, cli };
        // Existing provider directories must never be followed through links,
        // including the implicit default account. Missing default is allowed.
        for part in [cfg.root.join("agy-provider"),cfg.root.join("agy-provider/accounts"),cfg.directory()]{
            match std::fs::symlink_metadata(&part){
                Ok(m) if m.is_dir()&&!Self::is_link(&m)=>{},
                Err(e) if e.kind()==std::io::ErrorKind::NotFound=>break,
                _=>return Err("AGY ACP 独立账号目录不安全".into())
            }
        }
        if cfg.id.as_str()!="default" && cfg.cli.is_none() {
            let directory=cfg.directory();
            if !directory_chain_is_owned(&cfg) || !std::fs::symlink_metadata(directory.join("account.json"))
                .is_ok_and(|m|m.is_file()&&!Self::is_link(&m)&&m.len()<8192) {
                return Err("请选择已创建的 AGY ACP 独立账号".into());
            }
        }
        Ok(cfg)
    }
    /// Snapshot only at launch, not while displaying a cached model or editing
    /// settings. A system route change alters a worker's connection identity.
    pub(super) fn for_launch(mut self) -> Result<Self,String> {
        if self.system_proxy { self.route=Some(super::proxy::system()?); }
        Ok(self)
    }
    pub(super) fn directory(&self) -> PathBuf { self.root.join("agy-provider").join("accounts").join(self.id.as_str()) }
    pub(super) fn gemini_dir(&self) -> PathBuf {
        // Inside one registered terminal HOME only. The terminal uses HOME/.gemini/config;
        // the provider uses HOME/config (claimed exclusively below), never terminal customizations.
        self.cli.as_ref().map(|p|p.home.clone()).unwrap_or_else(||self.directory().join("gemini"))
    }
    pub(super) fn home(&self) -> PathBuf { self.directory().join("home") }
    /// Non-secret account generation written only after a successful official
    /// browser login. Do not inspect tokens or claim a user identity.
    pub(super) fn revision(&self)->String {
        let p=self.directory().join("catalog-revision");
        std::fs::symlink_metadata(&p).ok().filter(|m|m.is_file()&&!Self::is_link(m)&&m.len()<=128)
            .and_then(|_|std::fs::read_to_string(p).ok()).filter(|v|v.len()<=64 && v.bytes().all(|x|x.is_ascii_alphanumeric()||x==b'-')).unwrap_or_else(||"unconfirmed".into())
    }
    pub(super) fn rotate_revision(&self)->Result<(),String>{
        Self::write_owned(&self.directory().join("catalog-revision"),Uuid::new_v4().simple().to_string().as_bytes())
    }


    /// Disallow symlink/reparse directory escape within the owned provider directory.
    /// Do not inspect the user's unrelated home paths or authentication records.
    fn private_dir(p: &Path) -> Result<(), String> {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() && !Self::is_link(&m) => {},
            Ok(_) => return Err("AGY ACP 专用目录不是普通目录".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(e)=std::fs::create_dir(p) {
                    if e.kind()!=std::io::ErrorKind::AlreadyExists || !std::fs::symlink_metadata(p).is_ok_and(|m|m.is_dir()&&!Self::is_link(&m)){return Err("无法创建 AGY ACP 专用目录".into());}
                }
            }
            Err(_) => return Err("无法检查 AGY ACP 专用目录".into()),
        }
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).map_err(|_| "无法保护 AGY ACP 专用目录")?;
        }
        Ok(())
    }
    pub(super) fn is_link(meta:&std::fs::Metadata)->bool {
        if meta.file_type().is_symlink(){return true;}
        #[cfg(windows)] {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT:u32=0x400;
            if meta.file_attributes()&FILE_ATTRIBUTE_REPARSE_POINT!=0{return true;}
        }
        false
    }
    fn write_owned(path: &Path, data: &[u8]) -> Result<(), String> {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if !meta.is_file() || Self::is_link(&meta) { return Err("AGY ACP 专用配置不是普通文件".into()); }
            if std::fs::read(path).ok().as_deref() == Some(data) { return Ok(()); }
        }
        // Same-directory temporary file plus rename, avoiding following a replaced symlink.
        let parent = path.parent().ok_or("AGY ACP 配置路径无效")?;
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| "无法写入 AGY ACP 配置")?;
        temp.write_all(data).map_err(|_| "无法写入 AGY ACP 配置")?;
        temp.persist(path).map_err(|_| "无法保存 AGY ACP 配置")?;
        Ok(())
    }
    pub(super) fn prepare(&self) -> Result<(), String> {
        if let Some(cli)=&self.cli{ cli.ensure_ready(&self.root)?; }
        self.prepare_files()?;
        #[cfg(target_os="macos")]
        self.verify_isolated_keychain()?;
        Ok(())
    }
    /// The terminal profile is Nova-managed, but an existing HOME/config may belong
    /// to something else. Claim a *new* directory atomically; never adopt, replace,
    /// chmod or write any unmarked existing configuration. Never open credentials.
    fn claim_cli_config(&self, config: &Path) -> Result<(), String> {
        const OWNER: &[u8] = b"nova-agy-provider-config-v1";
        static CLAIM: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _claim=CLAIM.lock().unwrap_or_else(|e|e.into_inner());
        let marker=config.join(".nova-agy-provider-owner");
        match std::fs::create_dir(config) {
            Ok(()) => { Self::private_dir(config)?; Self::write_owned(&marker,OWNER) }
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists => {
                let dir_ok=std::fs::symlink_metadata(config).is_ok_and(|m|m.is_dir()&&!Self::is_link(&m));
                let marker_ok=dir_ok && std::fs::symlink_metadata(&marker).is_ok_and(|m|m.is_file()&&!Self::is_link(&m)&&m.len()==OWNER.len() as u64);
                if marker_ok && std::fs::read(&marker).ok().as_deref()==Some(OWNER){Ok(())}
                else {Err("所选终端账号已有非此 Provider 管理的配置目录；未覆盖现有文件，也未切换账号。".into())}
            }
            Err(_)=>Err("无法为所选 CLI 账号建立专用 clean 配置；未启动 CLI。".into())
        }
    }
    fn prepare_files(&self) -> Result<(), String> {
        // Nova root is the caller's already-selected app data root.
        std::fs::create_dir_all(&self.root).map_err(|_| "无法创建 Nova 数据目录")?;
        for p in [self.root.join("agy-provider"), self.root.join("agy-provider/accounts"), self.directory(), self.home()] {
            Self::private_dir(&p)?;
        }
        for name in ["config", "data", "cache", "tmp", "appdata", "localappdata"] {
            Self::private_dir(&self.home().join(name))?;
        }
        let config = self.gemini_dir().join("config");
        if self.cli.is_some() {self.claim_cli_config(&config)?;} else {
            Self::private_dir(&self.gemini_dir())?; Self::private_dir(&config)?;
        }
        Self::private_dir(&config.join("agents"))?;
        // Prevent historical user configurations from being copied into this clean provider.
        Self::write_owned(&config.join(".migrated"), b"")?;
        Self::write_owned(&config.join("agents").join(format!("{AGENT}.md")), AGENT_TEXT.as_bytes())?;
        let permissions = json!({"userSettings":{"globalPermissionGrants":{"deny":[
            "command(*)","read_file(*)","write_file(*)","execute_url(*)"
        ]}}});
        Self::write_owned(&config.join("config.json"), permissions.to_string().as_bytes())?;
        Ok(())
    }
    pub(super) fn workspace(&self) -> Result<tempfile::TempDir, String> {
        let p = self.root.join("agy-provider").join("workspaces");
        Self::private_dir(&p)?;
        tempfile::Builder::new().prefix("empty-").tempdir_in(p).map_err(|_| "无法创建 AGY ACP 空白工作区".into())
    }
    /// Same environment for official login/catalog/inference. No model/provider secrets
    /// from the parent environment are passed through. The selected proxy is explicit.
    pub(super) fn command(&self) -> Result<Command,String> {
        let mut command = Command::new(&self.binary);
        command.env_clear();
        for k in ["PATH", "SYSTEMROOT", "SystemRoot", "WINDIR", "COMSPEC", "PATHEXT", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "COLORTERM", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
            if let Some(v) = std::env::var_os(k) { command.env(k, v); }
        }
        let h = self.home();
        // Auth stays in the explicit official profile. XDG, temporary data and
        // the working directory never use the global terminal HOME or workspace.
        let auth_home=self.cli.as_ref().map_or(h.as_path(),|cli|cli.home.as_path());
        command.env("HOME", auth_home).env("USERPROFILE", auth_home)
            .env("XDG_CONFIG_HOME", h.join("config")).env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CACHE_HOME", h.join("cache")).env("TMPDIR", h.join("tmp"))
            .env("TEMP", h.join("tmp")).env("TMP", h.join("tmp"))
            .env("APPDATA", h.join("appdata")).env("LOCALAPPDATA", h.join("localappdata"))
            .env("ANTIGRAVITY_PYTHON", "nova-provider-no-workflows")
            .env("NO_PROXY", "127.0.0.1,localhost,::1").env("no_proxy", "127.0.0.1,localhost,::1");
        #[cfg(target_os="linux")] command.env("DBUS_SESSION_BUS_ADDRESS", "disabled:");
        // The official CLI fallback storage flag is needed on Windows because
        // USERPROFILE alone does not isolate Windows Credential Manager.
        #[cfg(windows)] command.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
        if self.cli.is_some(){command.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE","true").env("AGY_CLI_DISABLE_AUTO_UPDATE","true");}
        if let Some(p) = &self.proxy {
            for k in ["HTTP_PROXY","HTTPS_PROXY","ALL_PROXY","http_proxy","https_proxy","all_proxy"] { command.env(k, p); }
        }
        if self.system_proxy {command.envs(self.route.as_ref().ok_or("尚未确认系统代理，未启动 AGY")?);}
        else if self.proxy.is_none(){command.env("NO_PROXY","*").env("no_proxy","*");}
        Ok(command)
    }
    /// AGY derives the login store from gemini_dir unless app_data_dir is explicit.
    /// Keep the provider's tool-less agent and policy under the isolated gemini path;
    /// the official CLI alone opens its own, explicitly selected account data.
    fn select_cli_data(&self, cmd: &mut Command) {
        if self.cli.is_some() {
            // Official `login` accepts absolute paths but `agents` and `acp`
            // reject them. Both separators are ordinary PathBuf components on
            // each OS; the path never leaves the explicitly selected HOME.
            let relative=crate::antigravity::accounts::terminal_cli_dir(Path::new(""));
            let mut arg=std::ffi::OsString::from("--app_data_dir=");arg.push(relative);
            cmd.arg(arg);
        }
    }
    pub(super) fn login_command(&self, cwd:&Path, status:bool) -> Result<Command,String> {
        let mut cmd=self.command()?;
        // Official non-interactive browser login and status command, in the
        // exact isolated account environment used for ACP. The global flag
        // precedes the subcommand, as in AGY's documented CLI convention.
        let mut flag=std::ffi::OsString::from("--gemini_dir=");
        flag.push(self.gemini_dir());
        cmd.arg(flag); self.select_cli_data(&mut cmd);
        cmd.arg("login").current_dir(cwd);
        if status {cmd.arg("--status");}
        #[cfg(target_os="linux")]
        if !status {
            // Explicit user login may open the system browser. These display
            // coordinates are not passed to catalog/inference, and the
            // isolated HOME and disabled credential DBus remain unchanged.
            for key in ["DISPLAY","WAYLAND_DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR"]{
                if let Some(value)=std::env::var_os(key){cmd.env(key,value);}
            }
        }
        Ok(cmd)
    }

    pub(super) fn agent_list_command(&self,cwd:&Path)->Result<Command,String>{
        let mut cmd=self.command()?;
        let mut flag=std::ffi::OsString::from("--gemini_dir=");
        flag.push(self.gemini_dir());
        cmd.arg(flag); self.select_cli_data(&mut cmd);
        cmd.arg("agents").current_dir(cwd);
        Ok(cmd)
    }

    #[cfg(target_os="macos")]
    fn verify_isolated_keychain(&self)->Result<(),String>{
        // HOME is not an OS-level keychain security boundary. A read-only
        // confirmation is required; never change the user's default/search
        // keychain, and never unlock/copy credentials from another account.
        use std::{ffi::OsStr,process::Stdio,time::Duration};
        use wait_timeout::ChildExt;
        let home=self.home(); let keys=home.join("Library/Keychains");
        let own=keys.join("nova-agy-provider.keychain-db");
        if !std::fs::symlink_metadata(&own).is_ok_and(|m|m.is_file()&&!Self::is_link(&m)){
            return Err("macOS：尚未确认该 AGY Provider 的独立钥匙串。为避免跨账号使用凭据，暂不启动官方 CLI。".into());
        }
        let security=|args:&[&OsStr]|->Result<String,String>{
            let mut cmd=Command::new("/usr/bin/security");
            cmd.env_clear().env("HOME",&home).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
            let mut c=cmd.spawn().map_err(|_|"无法检查 macOS 独立钥匙串")?;
            match c.wait_timeout(Duration::from_secs(10)).map_err(|_|"无法检查 macOS 独立钥匙串")? {
                Some(status) if status.success()=>{
                    use std::io::Read;
                    let mut out=String::new();
                    if let Some(stdout)=c.stdout.take(){stdout.take(16*1024).read_to_string(&mut out).map_err(|_|"无法读取钥匙串状态")?;}
                    Ok(out)
                },
                None=>{let _=c.kill();let _=c.wait();Err("独立钥匙串确认超时".into())},
                _=>Err("不能保证 macOS 独立钥匙串，未启动官方 CLI。".into())
            }
        };
        for action in ["list-keychains","default-keychain"] {
            let listing=security(&[action.as_ref(),"-d".as_ref(),"user".as_ref()])?;
            let actual:Vec<_>=listing.lines().map(|l|l.trim().trim_matches('"')).filter(|l|!l.is_empty()).collect();
            if actual.len()!=1||Path::new(actual[0])!=own{return Err("macOS AGY ACP 未确认独立钥匙串；未修改全局钥匙串或混用账号。".into());}
        }
        Ok(())
    }

    pub(super) fn acp_command(&self, cwd: &Path) -> Result<Command,String> {
        let mut cmd = self.command()?;
        cmd.arg("acp"); self.select_cli_data(&mut cmd);
        if self.cli.is_some() {cmd.arg("--cli_dir_name=nova-lyra-provider");}
        cmd.arg("--include-default-customizations=false")
            .arg("--gemini-dir").arg(self.gemini_dir())
            .arg(format!("--agent={AGENT}"))
            .current_dir(cwd);
        Ok(cmd)
    }
}

fn directory_chain_is_owned(c:&AccountConfig)->bool {
    [c.root.join("agy-provider"), c.root.join("agy-provider/accounts"), c.directory()]
        .iter().all(|p|std::fs::symlink_metadata(p).is_ok_and(|m|m.is_dir()&&!AccountConfig::is_link(&m)))
}

/// Name-only registry; actual credentials stay with the official CLI in its dedicated account.
pub(crate) fn list(root: &Path) -> Vec<Value> {
    let directory = root.join("agy-provider/accounts");
    let mut out = vec![json!({"id":"default","name":"默认账号"})];
    if ![root.join("agy-provider"), directory.clone()].iter().all(|p|std::fs::symlink_metadata(p).is_ok_and(|m|m.is_dir()&&!AccountConfig::is_link(&m))){return out;}
    let Ok(entries) = std::fs::read_dir(directory) else { return out };
    for entry in entries.flatten() {
        let Ok(id) = entry.file_name().into_string() else { continue };
        let Ok(id) = AccountId::parse(&id) else { continue };
        if id.as_str()=="default" || id.as_str().starts_with(cli_profiles::PREFIX) || !std::fs::symlink_metadata(entry.path()).is_ok_and(|m|m.is_dir()&&!AccountConfig::is_link(&m)) { continue; }
        let path=entry.path().join("account.json");
        let val=std::fs::symlink_metadata(&path).ok().filter(|m|m.is_file()&&!AccountConfig::is_link(m)&&m.len()<8192)
            .and_then(|_|std::fs::read(&path).ok()).and_then(|v|serde_json::from_slice::<Value>(&v).ok());
        let name=val.as_ref().and_then(|v|v["name"].as_str()).unwrap_or(id.as_str());
        out.push(json!({"id":id.as_str(),"name":name}));
    }
    out[1..].sort_by(|a,b|a["id"].as_str().cmp(&b["id"].as_str()));
    out
}
#[cfg(test)]
pub(crate) fn create(root: &Path, name: &str) -> Result<Value,String> {
    let name=name.trim(); if name.is_empty() || name.len()>160 { return Err("账号名称长度无效".into()); }
    let id=format!("agy-{}",Uuid::new_v4().simple());
    let c=AccountConfig{root:root.to_owned(),id:AccountId::parse(&id)?,binary:"agy".into(),proxy:None,system_proxy:false,route:None,cli:None};
    c.prepare_files()?;
    AccountConfig::write_owned(&c.directory().join("account.json"),json!({"name":name}).to_string().as_bytes())?;
    Ok(json!({"id":id,"name":name}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accounts_are_isolated_and_clean_settings_are_not_old_cli_settings() {
        let t=tempfile::tempdir().unwrap();
        let a_id=create(t.path(),"A").unwrap()["id"].as_str().unwrap().to_owned();
        let b_id=create(t.path(),"B").unwrap()["id"].as_str().unwrap().to_owned();
        let a=AccountConfig::from_options(t.path(),json!({"agyAccount":a_id,"agyProxy":"http://127.0.0.1:1234"}).as_object().unwrap()).unwrap();
        let b=AccountConfig::from_options(t.path(),json!({"agyAccount":b_id}).as_object().unwrap()).unwrap();
        assert!(AccountConfig::from_options(t.path(),json!({"agyAccount":"not-created"}).as_object().unwrap()).is_err());
        a.prepare_files().unwrap(); b.prepare_files().unwrap();
        assert_ne!(a.gemini_dir(),b.gemini_dir());assert_ne!(a.home(),b.home());
        assert!(a.gemini_dir().join("config/agents/nova-lyra-provider.md").exists());
        assert!(AGENT_TEXT.contains("excludeDefaultComponents: true") && AGENT_TEXT.contains("tools: []"));
        let wa=a.workspace().unwrap(); assert!(std::fs::read_dir(wa.path()).unwrap().next().is_none());
        let ac=a.acp_command(wa.path()).unwrap();let bc=b.acp_command(wa.path()).unwrap();
        assert!(ac.get_args().any(|arg|arg=="--include-default-customizations=false"));
        assert!(!ac.get_args().any(|arg|arg=="--dangerously-skip-permissions"));
        assert!(ac.get_envs().any(|(k,v)|k=="HTTPS_PROXY"&&v.is_some()));
        assert!(!bc.get_envs().any(|(k,v)|k=="HTTPS_PROXY"&&v.is_some()));
        assert!(AccountId::parse("../old-cli").is_err());
    }
}
