//! Only the named AGY child receives these settings. Never inherit the whole
//! environment, log proxy URLs, or treat a PAC script URL as an HTTP proxy.
use std::collections::BTreeMap;

pub(super) type Env = BTreeMap<String, String>;
const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

pub(super) fn valid(url: &str) -> bool {
    !url.bytes().any(|c| c.is_ascii_control() || c == b' ') && reqwest::Url::parse(url).is_ok_and(|u|
        matches!(u.scheme(), "http" | "https" | "socks5" | "socks5h" | "socks4")
        && u.host_str().is_some() && u.query().is_none() && u.fragment().is_none() && matches!(u.path(), "" | "/"))
}

fn pair(env: &mut Env, key: &str, value: &str) {
    env.insert(key.into(), value.into());
    env.insert(key.to_ascii_lowercase(), value.into());
}
fn bypass(env: &mut Env, list: &str) {
    let mut out = vec![];
    for entry in list.split(',').map(str::trim).chain(LOOPBACK) {
        if !entry.is_empty() && !out.contains(&entry) { out.push(entry); }
    }
    pair(env, "NO_PROXY", &out.join(","));
}
fn inherited(get: impl Fn(&str) -> Option<String>) -> Result<Env, String> {
    let read = |key: &str| get(key).filter(|s| !s.trim().is_empty())
        .or_else(|| get(&key.to_ascii_lowercase()).filter(|s| !s.trim().is_empty()));
    let mut env = Env::new();
    let all = read("ALL_PROXY");
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        if let Some(value) = read(key).or_else(|| all.clone()) {
            if !valid(value.trim()) { return Err("系统代理环境变量格式无效；请修正设置或选择手动配置。".into()); }
            pair(&mut env, key, value.trim());
        }
    }
    bypass(&mut env, &read("NO_PROXY").unwrap_or_default());
    Ok(env)
}

#[cfg(any(windows,test))]
fn windows(enable: bool, server: &str, exceptions: &str, auto: bool, fallback: impl FnOnce()->Result<Env,String>) -> Result<Env,String> {
    if auto { return Err("系统使用 PAC / 自动发现代理，AGY CLI 不支持按网址解析；请手动填写代理地址或明确选择直连。".into()); }
    if !enable { return fallback(); }
    if server.trim().is_empty() { return Err("Windows 已启用代理，但没有静态代理地址。请检查系统设置。".into()); }
    let mut env:Env = crate::antigravity::proxy::proxy_env(server, exceptions, String::new()).into_iter().collect();
    let socks = server.split(';').filter_map(|s|s.split_once('=')).find(|(proto,_)|proto.trim().eq_ignore_ascii_case("socks")).map(|(_,v)|v.trim());
    if let Some(v) = socks {
        let url = if v.contains("://") { v.to_owned() } else { format!("socks5://{v}") };
        if !valid(&url) { return Err("Windows SOCKS 代理格式无效。".into()); }
        pair(&mut env, "ALL_PROXY", &url);
        for key in ["HTTP_PROXY", "HTTPS_PROXY"] { if env.get(key).is_none_or(String::is_empty) { pair(&mut env, key, &url); } }
    }
    if !["HTTP_PROXY","HTTPS_PROXY"].iter().any(|k|env.get(*k).is_some_and(|v|!v.is_empty())) {
        return Err("Windows 未配置 AGY 可使用的 HTTP(S) 或 SOCKS 代理。".into());
    }
    for key in ["HTTP_PROXY","HTTPS_PROXY"] {
        if env.get(key).is_some_and(|v| !v.is_empty() && !valid(v)) {return Err("Windows 系统代理地址无效。".into());}
    }
    let list = env.remove("NO_PROXY").unwrap_or_default();
    bypass(&mut env, &list);
    Ok(env)
}

#[cfg(any(target_os="macos",test))]
fn mac_settings(text: &str, fallback: impl FnOnce()->Result<Env,String>) -> Result<Env,String> {
    let mut map=BTreeMap::new(); let mut exceptions=Vec::new(); let mut list=false;
    for l in text.lines().map(str::trim) {
        if l.starts_with("ExceptionsList : <array>") {list=true;continue;}
        if l=="}" {list=false;continue;}
        if let Some((k,v))=l.split_once(" : ") {
            if list&&k.bytes().all(|c|c.is_ascii_digit()){exceptions.push(v);}else{map.insert(k,v);}
        }
    }
    if ["ProxyAutoConfigEnable","ProxyAutoDiscoveryEnable"].iter().any(|k|map.get(k)==Some(&"1")) {
        return Err("系统使用 PAC / 自动发现代理，AGY CLI 不支持按网址解析；请手动填写代理地址或明确选择直连。".into());
    }
    let mut env=Env::new();
    for (proto,scheme) in [("SOCKS","socks5"),("HTTP","http"),("HTTPS","http")] {
        if map.get(format!("{proto}Enable").as_str())!=Some(&"1"){continue;}
        let host=map.get(format!("{proto}Proxy").as_str()).filter(|h|!h.is_empty()).ok_or("macOS 静态代理缺少主机")?;
        let port=map.get(format!("{proto}Port").as_str()).and_then(|s|s.parse::<u16>().ok()).filter(|n|*n>0).ok_or("macOS 静态代理端口无效")?;
        let host=if host.contains(':')&&!host.starts_with('['){format!("[{host}]")}else{host.to_string()};
        let url=format!("{scheme}://{host}:{port}");
        if !valid(&url){return Err("macOS 系统代理地址无效。".into());}
        if proto=="SOCKS" {for key in ["HTTP_PROXY","HTTPS_PROXY","ALL_PROXY"]{ pair(&mut env,key,&url); }}
        else{pair(&mut env,&format!("{proto}_PROXY"),&url);}
    }
    if env.is_empty(){return fallback();}
    bypass(&mut env,&exceptions.join(",")); Ok(env)
}

pub(super) fn system() -> Result<Env,String> {
    let fallback=|| inherited(|key|std::env::var(key).ok());
    #[cfg(windows)] {
        let (enabled,server,bypass,pac)=crate::path_env::windows_system_proxy();
        windows(enabled!=0,&server,&bypass,!pac.trim().is_empty() || crate::path_env::windows_agy_auto_detect(),fallback)
    }
    #[cfg(target_os="macos")] {
        use std::{io::Read, process::{Command,Stdio}, time::Duration};
        use wait_timeout::ChildExt;
        let mut child=Command::new("/usr/sbin/scutil").arg("--proxy").env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
            .map_err(|_|"无法读取 macOS 系统代理；请选择手动配置或直连。")?;
        match child.wait_timeout(Duration::from_secs(2)) {
            Ok(Some(s)) if s.success()=>{},
            _=>{let _=child.kill(); let _=child.wait(); return Err("读取 macOS 系统代理失败；请选择手动配置或直连。".into());}
        }
        let mut out=String::new();
        child.stdout.take().ok_or("无法读取 macOS 系统代理")?.take(65537).read_to_string(&mut out).map_err(|_|"无法读取 macOS 系统代理")?;
        if out.len()>65536{return Err("macOS 代理配置过大；请选择手动配置。".into());}
        mac_settings(&out,fallback)
    }
    #[cfg(not(any(windows,target_os="macos")))] { fallback() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn env_is_allowlisted_and_fills_go_protocols_and_loopback() {
        let env=inherited(|s|match s {"http_proxy"=>Some("http://localhost:3128".into()),"ALL_PROXY"=>Some("socks5://localhost:1080".into()),
            "NO_PROXY"=>Some("internal.test,localhost".into()),_=>None}).unwrap();
        assert_eq!(env["HTTP_PROXY"],"http://localhost:3128"); assert_eq!(env["https_proxy"],"socks5://localhost:1080");
        assert_eq!(env["NO_PROXY"],"internal.test,localhost,127.0.0.1,::1"); assert_eq!(env.len(),8);
        assert!(inherited(|s|(s=="HTTP_PROXY").then(||"https://proxy.invalid/?token=fixture".into())).is_err());
    }
    #[test] fn static_platform_settings_take_precedence_and_pac_is_never_direct() {
        let never=||panic!("native proxy must override ambient environment");
        let win=windows(true,"http=one:11;https=two:22","*.test;10.*",false,never).unwrap();
        assert_eq!(win["http_proxy"],"http://one:11");assert_eq!(win["HTTPS_PROXY"],"http://two:22");assert!(win["NO_PROXY"].contains("10.0.0.0/8"));
        let socks=windows(true,"socks=127.0.0.1:1080","",false,never).unwrap();assert_eq!(socks["https_proxy"],"socks5://127.0.0.1:1080");
        assert!(windows(false,"","",true,never).is_err());assert!(windows(true,"bad?token=fixture","",false,never).is_err());
        let mac=mac_settings("<dictionary> {\n HTTPSProxy : fe80::1\n HTTPSPort : 8888\n HTTPSEnable : 1\n ExceptionsList : <array> {\n   0 : example.test\n }\n}",never).unwrap();
        assert_eq!(mac["https_proxy"],"http://[fe80::1]:8888");assert!(mac["no_proxy"].contains("example.test"));
        assert!(mac_settings("ProxyAutoConfigEnable : 1",never).is_err());
        assert_eq!(windows(false,"","",false,||inherited(|_|None)).unwrap().len(),2);
    }
}
