//! Read-only projection of the terminal account *index*. Never use credential
//! managers, list_and_sync, or the global active login. The local settings command
//! alone can ask the terminal owner to initialize an explicitly selected UUID.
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
    // This list is used only in the local provider settings (never the
    // shared catalog). The terminal settings already display account email.
    // Keep ordinary aliases unchanged; expose a discriminator only if needed.
    let rows:Vec<_>=registry(root)?.into_iter().map(|(id,row)| {
        let label=if row.label.trim().is_empty(){row.email.trim()}else{row.label.trim()};
        let name=if label.is_empty(){format!("CLI 账号 {}",&id.to_string()[..8])}
            else{label.chars().filter(|c|!c.is_control()).take(100).collect()};
        let email=row.email.trim().to_ascii_lowercase();
        (id.to_string(), name, valid_email(&email).then_some(email))
    }).collect();
    let mut used:std::collections::BTreeSet<_>=rows.iter().map(|(_,name,_)|name.clone()).collect();
    let mut names=BTreeMap::<String,usize>::new();
    let mut identities=BTreeMap::<(String,Option<String>),usize>::new();
    for (_,name,email) in &rows {
        *names.entry(name.clone()).or_default()+=1;
        *identities.entry((name.clone(),email.clone())).or_default()+=1;
    }
    Ok(rows.iter().map(|(id,name,email)| {
        let mut display=name.clone();
        if names[name]>1 {
            if let Some(email)=email.as_deref().filter(|_|identities[&(name.clone(),email.clone())]==1) {
                let candidate=format!("{name} · {email}");
                if used.insert(candidate.clone()) {display=candidate;}
            }
            if display==*name {
                // Use the shortest uniquely identifying prefix, at least 8
                // chars (the terminal already shows the first eight). Even
                // imported UUIDs with the same first eight stay distinct.
                let stem=email.as_deref().map_or_else(||name.clone(),|mail|format!("{name} · {mail}"));
                let width=(8..=id.len()).find(|n|!rows.iter().any(|(other,_,_)|other!=id && other.starts_with(&id[..*n]))).unwrap_or(id.len());
                let mut candidate=format!("{stem} · ID {}",&id[..width]);
                while !used.insert(candidate.clone()) {candidate.push('·');}
                display=candidate;
            }
        }
        json!({"id":format!("{PREFIX}{id}"),"name":display,"source":"cli"})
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
    pub(super) fn directory_ready(&self,root:&Path)->Result<bool,String> {
        if cfg!(target_os="macos"){
            return Err("macOS 暂不能安全核对所选 CLI 账号的钥匙串；未启动 CLI。".into());
        }
        let cli_dir=crate::antigravity::accounts::terminal_cli_dir(&self.home);
        for path in [root.join("terminal-agy-profiles"),self.home.clone(),self.home.join(".gemini"),cli_dir] {
            match fs::symlink_metadata(path) {
                Ok(m) if m.is_dir() && !AccountConfig::is_link(&m) => {},
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => return Ok(false),
                _ => return Err("账号专用目录不安全，未启动 CLI，也未更改现有登录。".into()),
            }
        }
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            if !fs::metadata(&self.home).is_ok_and(|m|m.permissions().mode() & 0o077==0) {
                return Err("反重力 CLI 账号专用目录权限过宽，未启动。".into());
            }
        }
        Ok(true)
    }
    pub(super) fn ensure_ready(&self,root:&Path)->Result<(),String> {
        if self.directory_ready(root)? { Ok(()) } else {
            Err("尚无账号专用目录；请在本机 Provider 设置中选中该账号并点击「核对 CLI 账号」或「获取模型」，不需要切换终端默认账号。".into())
        }
    }
}

/// Never grant an imported Provider binary access to a saved terminal identity.
pub(super) fn binary(root:&Path)->Result<String,String>{
    let settings=read_json::<Settings>(&root.join("settings.json"))?.unwrap_or_default();
    let name=settings.antigravity_path.trim();
    let name=if name.is_empty(){"agy"}else{name};
    if name!="agy"&&!Path::new(name).is_absolute(){return Err("请在反重力 CLI 设置中指定官方可执行文件的绝对路径，或使用 agy。".into());}
    let path=crate::acp::resolve_program_on_path(name).filter(|p|p.is_absolute()).ok_or("未找到反重力 CLI，请检查终端的 CLI 路径。")?;
    // Resolve a PATH alias/symlink just once, so status, agents, ACP and their
    // preflights all execute the same native path.
    let path=dunce::canonicalize(&path).map_err(|_|"无法确认反重力 CLI 可执行文件")?;
    if !path.is_file(){return Err("反重力 CLI 不是有效的可执行文件".into());}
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

// Keep the existing local registry compatibility. In CLI output, where prose
// is possible, do not misreport malformed fields as a verified other mailbox.
fn status_mailbox(value: &str) -> bool {
    if !valid_email(value) { return false; }
    let (local, domain) = value.split_once('@').expect("valid_email requires @");
    !local.starts_with('.') && !local.ends_with('.') && !local.contains("..") &&
        local.bytes().all(|c| c.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&c)) &&
        domain.split('.').all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-') &&
            label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
}

/// A successful status exit without an explicit identity proves login only, not *whose* login.
/// Do not search for email substrings in diagnostics or echo raw CLI output.
pub(super) fn check_status(expected: &str, code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Result<bool, String> {
    let read = |bytes| std::str::from_utf8(bytes).map(str::trim).map_err(|_| "官方 CLI 登录状态输出无法识别。");
    let (out, err) = (read(stdout)?, read(stderr)?);
    let lines: Vec<_> = out.lines().chain(err.lines()).map(str::trim).filter(|s| !s.is_empty()).collect();
    if code != Some(0) {
        if code == Some(1) && lines.len() == 1 {
            let line = lines[0].trim_start_matches("Error: ").trim();
            if ["not signed in; run 'antigravity login' to sign in", "not signed in; run 'agy login' to sign in", "not signed in"]
                .iter().any(|s| line.eq_ignore_ascii_case(s)) { return Ok(false); }
            let diagnostic=line.to_ascii_lowercase();
            if diagnostic.starts_with("not signed in (unrecognized saved credential format)") || diagnostic.starts_with("failed to load saved credentials: failed to unmarshal token:") {
                return Err("官方 CLI 找到了所选账号的登录数据，但无法识别其格式。请核对终端与 Nova 使用的 CLI 版本；未切换账号。".into());
            }
        }
        return Err("官方 CLI 身份检查没有完成，不能据此判定未登录。请检查所选账号、CLI 路径及代理。".into());
    }
    // A method ("Google OAuth") describes how the CLI signed in, not whom.
    // Treat only a standalone mailbox in an identity field as evidence.
    // Never use a display label, a substring from diagnostics, or exit 0 alone.
    let mut matched = false;
    let mut unresolved_identity = false;
    for line in lines {
        let line = line.to_ascii_lowercase();
        let line = line.trim_end_matches('.');
        let identified = ["signed in as: ", "signed in as ", "logged in as: ", "logged in as ",
            "authenticated as: ", "authenticated as ", "email: "].iter().find_map(|p| line.strip_prefix(p));
        let candidate = if let Some(field) = identified {
            // Some clients include the auth method after a clearly labeled
            // address. Do not strip arbitrary trailing words or another address.
            field.strip_suffix(" (google oauth)").unwrap_or(field)
        } else if let Some(detail) = line.strip_prefix("signed in (").and_then(|s| s.strip_suffix(')')) {
            if detail == "google oauth" { continue; }
            detail
        } else { continue };
        let candidate = candidate.trim();
        if !status_mailbox(candidate) {
            unresolved_identity = true;
        } else if !candidate.eq_ignore_ascii_case(expected) {
            return Err("官方 CLI 明确返回了另一个邮箱，已停止；不会切换或改用终端默认账号。".into());
        } else {
            matched = true;
        }
    }
    if matched && !unresolved_identity { Ok(true) } else {
        Err("官方 CLI 报告已登录，但没有返回可核对的邮箱；这不代表账号错误。未调用模型，不需要切换终端默认账号。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::{check_status, choices};
    #[test]
    fn duplicate_menu_labels_use_known_identity_and_distinct_ids_without_changing_unique_labels() {
        use serde_json::json;
        let root=tempfile::tempdir().unwrap();
        let ids=[
            "00000000-0000-4000-8000-00000000000a",
            "00000000-0000-4000-8000-00000000000b",
            "00000000-0000-4000-8000-00000000000c",
            "00000000-0000-4000-8000-00000000000d",
            "00000000-0000-4000-8000-00000000000e",
            "00000000-0000-4000-8000-00000000000f",
            "00000000-0000-4000-8000-000000000010",
        ];
        let rows=json!({"accounts":[
            {"id":ids[0],"label":"Duplicate","email":"one@example.invalid"},
            {"id":ids[1],"label":"Duplicate","email":"two@example.invalid"},
            {"id":ids[2],"label":"Duplicate","email":"same@example.invalid"},
            {"id":ids[3],"label":"Duplicate","email":"same@example.invalid"},
            {"id":ids[4],"label":"Duplicate","email":"malformed"},
            {"id":ids[5],"label":"Ordinary","email":"hidden@example.invalid"},
            {"id":ids[6],"label":"Duplicate · one@example.invalid"}
        ]});
        std::fs::write(root.path().join("antigravity-accounts.json"),rows.to_string()).unwrap();
        let choices=choices(root.path()).unwrap();
        let name=|i:usize|choices.iter().find(|row|row["id"]==format!("cli_{}",ids[i])).unwrap()["name"].as_str().unwrap();
        assert_eq!(name(1),"Duplicate · two@example.invalid");
        assert_eq!(name(5),"Ordinary");
        assert_eq!(name(6),"Duplicate · one@example.invalid");
        assert!(name(0).contains(ids[0]));assert!(name(2).contains(ids[2]));assert!(name(3).contains(ids[3]));
        assert!(name(4).contains(ids[4])&&!name(4).contains("malformed"));
        assert_eq!(choices.iter().map(|row|row["name"].as_str().unwrap()).collect::<std::collections::BTreeSet<_>>().len(),ids.len());
        assert!(choices.iter().all(|row|row.get("email").is_none()));
    }

    #[test]
    fn login_method_is_not_a_mailbox_or_proof_of_the_current_default() {
        let email = "chosen+account@example.invalid";
        let check = |out: &[u8], err: &[u8]| check_status(email, Some(0), out, err);
        assert!(check(b"Signed in (Google OAuth).", b"").unwrap_err().contains("没有返回可核对"));
        assert!(check(b"Signed in (Google OAuth).", b"Email: Chosen+Account@Example.invalid").unwrap());
        assert!(check(b"Logged in as chosen+account@example.invalid (Google OAuth).", b"").unwrap());
        for other in [b"Email: other@example.invalid".as_slice(), b"Email: chosen@example.invalid"] {
            assert!(check(b"Signed in (Google OAuth).", other).unwrap_err().contains("另一个邮箱"));
            assert!(check(b"Email: chosen+account@example.invalid", other).unwrap_err().contains("另一个邮箱"));
        }
        // An exact address in unrelated stderr, or an unparseable/ambiguous
        // identity mixed with the right address, must never authorize a session.
        for v in ["Signed in as: chosen+account@example.invalid, OTHER",
                  "Email: chosen+account@example.invalid (unknown)",
                  "Signed in (bad@domain..invalid)", "Email: not an address"] {
            assert!(check(v.as_bytes(), b"Email: chosen+account@example.invalid").is_err());
        }
        assert!(check(b"Signed in (Google OAuth).", b"Diagnostic: chosen+account@example.invalid").is_err());
    }

    #[test]
    fn disambiguates_official_status_without_echoing_diagnostics() {
        let email = "sample@example.invalid";
        assert_eq!(check_status(email, Some(0), b"", b"Logged in as Sample@example.invalid.").unwrap(), true);
        assert!(check_status(email, Some(0), b"Signed in (sample@example.invalid).", b"").unwrap());
        assert!(check_status(email, Some(0), b"Email: sample@example.invalid", b"Email: other@example.invalid").is_err());
        assert!(check_status(email, Some(0), b"Diagnostic: email: sample@example.invalid", b"").is_err());
        assert!(!check_status(email, Some(1), b"", b"Error: not signed in; run 'antigravity login' to sign in").unwrap());
        assert!(check_status(email, Some(1), b"", b"Error: not signed in (unrecognized saved credential format); run 'antigravity login' to sign in").unwrap_err().contains("格式"));
        assert!(!check_status(email, Some(1), b"", b"failed: synthetic private detail").unwrap_err().contains("synthetic"));
        assert!(check_status(email, Some(7), b"", b"").is_err());
    }
}
