//! Bounded handoff for a coding advisor. Never forward model-supplied paths,
//! stdout/stderr, raw tool arguments, opaque call IDs or arbitrary error text.
use serde_json::Value;
use sha2::{Digest,Sha256};

pub(super) fn block_code(host_reason: &str) -> &'static str {
    // Called only on the host's admission refusal, never classify stdout as a gate error.
    if host_reason.starts_with("尚无当前已完成的真实规划") { "needs_plan" }
    else if host_reason.starts_with("已配置规划器；先补一次") { "deferred_advisor_once" }
    else if host_reason.starts_with("当前用户明确只读") || host_reason.starts_with("用户当前明确要求不要修改") { "read_only" }
    else if host_reason.starts_with("实际执行工作区与明确选择的根不一致")
        || host_reason.starts_with("当前工作区根身份不可核实") { "workspace_unverified" }
    else if host_reason.starts_with("用户补充了新要求") { "superseded" }
    else if host_reason.starts_with("当前任务使用固定的已授权工作区") { "fixed_root" }
    else if host_reason.contains("分离后台命令不得启动") || host_reason.starts_with("父事项需验证，分身不能启动") { "detached" }
    else { "not_admitted" }
}
fn block_label(code: Option<&str>) -> Option<&'static str> {
    Some(match code? {
        "needs_plan"=>"须先取得规划；此操作未执行", "deferred_advisor_once"=>"先补一次规划咨询；此操作未执行", "read_only"=>"用户要求只读；此操作未执行",
        "workspace_unverified"=>"不能核实已授权工作区；此操作未执行", "fixed_root"=>"不能切换本事项的工作区",
        "superseded"=>"用户补充了新要求；旧操作未执行", "detached"=>"验证未结束；不能脱离运行",
        "not_admitted"=>"宿主未准许此操作", _=>return None,
    })
}
/// No raw path crosses a new boundary. A digest of a successful capability-backed
/// read can be resolved only against safe literal names *already in the user task*.
fn filename_char(c:char)->bool {c.is_alphanumeric() || matches!(c,'/'|'_'|'-'|'.')}
pub(super) fn source_digest(path:&str)->Option<String> {
    if path.is_empty() || path.len()>240 || path.starts_with('/')
        || !path.split('/').all(|p|!p.is_empty() && p!="." && p!=".." && p.chars().all(filename_char)) { return None; }
    let lower=path.to_ascii_lowercase();
    if ["secret","token","credential","passwd","password","private",".env","api_key","api-key","id_rsa"]
        .iter().any(|s|lower.contains(s)) {return None;}
    Some(format!("{:x}",Sha256::digest(path.as_bytes())))
}
fn known_sources(user_task:&str)->Vec<(String,&str)> {
    let mut end=user_task.len().min(16*1024);while !user_task.is_char_boundary(end){end-=1;}
    user_task[..end].split(|c|!filename_char(c)).filter(|p|p.contains('.')||p.contains('/'))
        .filter_map(|p|source_digest(p).map(|digest|(digest,p))).take(48).collect()
}
pub(super) fn summarize(history: &[Value], origin: usize, user_task: &str) -> String {
    let mut out=String::new();let mut known=None;
    for (i,m) in history.get(origin..).unwrap_or_default().iter().enumerate().rev().take(60).rev() {
        if m["role"]!="toolResult" {continue;}
        let name=m["toolName"].as_str().unwrap_or("");
        if !matches!(name,"read"|"polaris"|"edit"|"write"|"bash"|"bash_poll"|"ctf_flow") {continue;}
        let details=&m["details"];
        let exit=details["exitCode"].as_i64();
        let label=match m["isError"].as_bool(){
            Some(true)=>block_label(details["hostAdvisorBlock"].as_str()).unwrap_or(
                if exit.is_some() { "工具返回错误" } else { "工具返回错误，未记录可安全转交的原因" }),
            Some(false)=>"工具返回成功（不代表已验证任务）",
            None=>"记录未标明成功或失败",
        };
        let code=exit.map(|c|format!("；退出码 {c}")).unwrap_or_default();
        let source=(name=="read" && m["isError"]==false).then(||details["hostScopedReadSha256"].as_str())
            .flatten().and_then(|hash|known.get_or_insert_with(||known_sources(user_task)).iter().find(|(d,_)|d==hash))
            .map(|(_,p)|format!("；已读 {p}")).unwrap_or_default();
        let line=format!("主会话本事项记录 #{} · {name}：{label}{code}{source}\n",i+1);
        if out.len()+line.len()>12*1024 {break;}
        out.push_str(&line);
    }
    if out.is_empty() {out.push_str("本事项尚无可转交的工具回执。");}
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn scoped_failures_not_sensitive_stdout_or_unvalidated_paths() {
        let private="SYNTHETIC_PRIVATE_CANARY";
        let events=vec![
            json!({"role":"toolResult","toolName":"bash","isError":true,"details":{"exitCode":91}}),
            json!({"role":"assistant","content":[{"type":"toolCall","name":"read","arguments":{"path":private}}]}),
            json!({"role":"toolResult","toolName":"bash","isError":true,"content":[{"text":private}],"details":{"hostAdvisorBlock":"needs_plan"}}),
            json!({"role":"toolResult","toolName":"polaris","isError":true,"details":{"exitCode":private,"hostAdvisorBlock":private}}),
            json!({"role":"toolResult","toolName":"bash","isError":true,"details":{"exitCode":2}})];
        let s=summarize(&events,1,"");
        assert!(s.contains("#2 · bash：须先取得规划")&&s.contains("#3 · polaris：工具返回错误，未记录")&&s.contains("退出码 2"));
        assert!(!s.contains(private)&&!s.contains("91")&&!s.contains("null"));
        assert!(summarize(&events,events.len(),"").contains("尚无"));
        for (path,requested,expected) in [("src/entry.rs","请改 src/entry.rs",true),("src/entry.rs","请改入口",false),
            ("../entry.rs","../entry.rs",false),(".env/main.key",".env/main.key",false)] {
            let rows=vec![json!({"role":"toolResult","toolName":"read","isError":false,"details":{"hostScopedReadSha256":source_digest(path)}})];
            assert_eq!(summarize(&rows,0,requested).contains("；已读 "),expected);
        }
        assert_eq!(block_code("尚无当前已完成的真实规划；此调用未执行。"),"needs_plan");
    }
}
