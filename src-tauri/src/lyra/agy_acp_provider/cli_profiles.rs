//! Read-only projection of the terminal account *index*. Never use credential
//! managers, list_and_sync, prepare_terminal_home, or the global active login.
use super::account::AccountConfig;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::Read, path::{Path,PathBuf}};
use uuid::Uuid;

pub(super) const PREFIX: &str = "cli_";
#[derive(Deserialize)]
struct Index { accounts: Vec<Row> }
#[derive(Deserialize)]
struct Row {
    id: String, #[serde(default)] label: String, #[serde(default)] email: String,
}
#[derive(Deserialize,Default)]
#[serde(rename_all="camelCase")]
struct Settings { #[serde(default)] antigravity_path: String }

fn read_json<T: serde::de::DeserializeOwned>(file:&Path) -> Result<Option<T>,String> {
    const MAX:u64 = 4*1024*1024;
    let meta = match fs::symlink_metadata(file) {
        Ok(m)=>m,
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        _=>return Err("无法读取本机反重力 CLI 设置".into()),
    };
    if !meta.is_file() || AccountConfig::is_link(&meta) || meta.len()>MAX {
        return Err("反重力 CLI 设置不是有效的本机文件".into());
    }
    let mut bytes=Vec::new();
    fs::File::open(file).and_then(|f| f.take(MAX+1).read_to_end(&mut bytes))
        .map_err(|_|"无法读取反重力 CLI 设置")?;
    if bytes.len() as u64>MAX {return Err("反重力 CLI 设置过大".into());}
    serde_json::from_slice(&bytes).map(Some).map_err(|_|"反重力 CLI 设置格式无效".into())
}

fn registry(root:&Path)->Result<BTreeMap<Uuid,Row>,String> {
    let mut result=BTreeMap::new();
    if let Some(index)=read_json::<Index>(&root.join("antigravity-accounts.json"))? {
        for row in index.accounts {
            if let Ok(id)=Uuid::parse_str(&row.id) {
                // Ambiguous registry identity is never a usable account.
                if result.insert(id,row).is_some(){ return Err("反重力 CLI 账号标识重复，请检查终端账号设置".into()); }
            }
        }
    }
    Ok(result)
}

pub(super) fn choices(root:&Path)->Result<Vec<Value>,String> {
    Ok(registry(root)?.into_iter().map(|(id,row)| {
        let label=if row.label.trim().is_empty(){row.email.trim()}else{row.label.trim()};
        let name=if label.is_empty(){format!("CLI 账号 {}",&id.to_string()[..8])}
            else{label.chars().filter(|c|!c.is_control()).take(100).collect()};
        json!({"id":format!("{PREFIX}{id}"),"name":name,"source":"cli"})
    }).collect())
}

#[derive(Clone, PartialEq,Eq)]
pub(super) struct Profile { pub home:PathBuf, pub email:String }
/// Choose a registered UUID, never a registry-provided arbitrary path or activeAccountId.
pub(super) fn resolve(root:&Path,raw:&str)->Result<Profile,String>{
    let id=Uuid::parse_str(raw).map_err(|_|"无效的反重力 CLI 账号")?;
    if raw!=id.to_string(){return Err("无效的反重力 CLI 账号".into());}
    let row=registry(root)?.remove(&id).ok_or("所选反重力 CLI 账号已移除，请重新选择。")?;
    let email=row.email.trim().to_ascii_lowercase();
    if !valid_email(&email){return Err("所选 CLI 账号缺少可核对的邮箱；请在反重力 CLI 账号设置中确认身份。".into());}
    let home=crate::antigravity::accounts::terminal_account_home(root,raw)?;
    Ok(Profile{home,email})
}

impl Profile {
    pub(super) fn ensure_ready(&self,root:&Path)->Result<(),String> {
        if cfg!(target_os="macos"){
            return Err("macOS 尚未验证复用 CLI 账号的钥匙串隔离；请使用 Provider 独立账号。".into());
        }
        let cli_dir=crate::antigravity::accounts::terminal_cli_dir(&self.home);
        for path in [root.join("terminal-agy-profiles"),self.home.clone(),self.home.join(".gemini"),cli_dir] {
            if !fs::symlink_metadata(path).is_ok_and(|m|m.is_dir()&&!AccountConfig::is_link(&m)){
                return Err("尚无安全的账号专用目录；请先在反重力终端打开一次所选账号，再回来检查登录状态。".into());
            }
        }
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            if !fs::metadata(&self.home).is_ok_and(|m|m.permissions().mode() & 0o077==0) {
                return Err("反重力 CLI 账号专用目录权限过宽，未启动。".into());
            }
        }
        Ok(())
    }
}

/// Never grant an imported Provider binary access to a saved terminal identity.
pub(super) fn binary(root:&Path)->Result<String,String>{
    let settings=read_json::<Settings>(&root.join("settings.json"))?.unwrap_or_default();
    let name=settings.antigravity_path.trim();
    let name=if name.is_empty(){"agy"}else{name};
    if name!="agy"&&!Path::new(name).is_absolute(){return Err("请在反重力 CLI 设置中指定官方可执行文件的绝对路径，或使用 agy。".into());}
    let path=crate::acp::resolve_program_on_path(name).filter(|p|p.is_absolute()).ok_or("未找到反重力 CLI，请检查终端的 CLI 路径。")?;
    #[cfg(windows)]
    if !path.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("exe")){
        return Err("CLI 账号仅允许反重力设置中的原生可执行文件。".into());
    }
    path.to_str().map(str::to_owned).ok_or_else(||"CLI 路径编码无效".into())
}

fn valid_email(email:&str)->bool{
    let Some((a,b))=email.split_once('@') else{return false};
    !a.is_empty() && !b.is_empty() && !b.contains('@') && email.len()<=254 &&
        email.bytes().all(|c|c.is_ascii_graphic()&&!matches!(c,b'<'|b'>'|b'"'|b'\\'))
}

/// A successful status exit without an explicit identity proves login only, not *whose* login.
/// Do not search for email substrings in diagnostics or echo raw CLI output.
pub(super) fn check_identity(expected:&str,output:&[u8])->Result<(),String>{
    let s=std::str::from_utf8(output).map_err(|_|"CLI 未报告可核对的账号身份。")?.trim().to_ascii_lowercase();
    let actual=["signed in as: ","signed in as ","logged in as: ","logged in as ","authenticated as: ","authenticated as ","email: "]
        .into_iter().find_map(|p|s.strip_prefix(p)).map(str::trim).filter(|v|valid_email(v));
    match actual{
        Some(v) if v.eq_ignore_ascii_case(expected)=>Ok(()),
        Some(_)=>Err("官方 CLI 返回的账号与所选账号不符，已停止；不会改用当前默认账号。".into()),
        None=>Err("此账号目录的 CLI 报告已登录，但没有返回可核对的邮箱；未调用模型。请在反重力终端选中同一账号核对登录；若此 CLI 版本仍不报告邮箱，可改用 Provider 独立账号。".into()),
    }
}
