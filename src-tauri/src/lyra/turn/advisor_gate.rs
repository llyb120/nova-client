//! Native host-owned coding advisor phases. No semantic classifier model,
//! no synthesized advisor approval, no replay of pre-plan effects.
use super::{Session, Sink, TurnEvent, ToolOutcome, text_outcome};
use super::advisor_context::{self,TaskContext};
use crate::lyra::read::{AdvisorRoot,AdvisorRootIdentity};
use crate::orchestrator::delegate::{advisor_scope_snapshot,execute_bound_advisor,BoundAdvisorReceipt};
use crate::orchestrator::types::{AdvisorRole,DelegationStatus,DelegateRunnerKind};
use serde::{Serialize,Deserialize};
use serde_json::{json,Value};
use sha2::{Digest,Sha256};
use std::{collections::{BTreeSet,HashSet},path::{Path,PathBuf},sync::{Arc,Mutex},sync::atomic::Ordering};

const MAX_REPLY:usize=16*1024;
const FILE_CAP:usize=64;
#[derive(Clone,Debug,PartialEq,Eq,Serialize,Deserialize)]
struct Scope{
    thread:String,session:String,root:PathBuf,revision:u64,stamp:String,config_hash:String,
    planner:bool,verifier:bool,planner_readonly:bool,verifier_readonly:bool,
}
impl Scope{
    fn of(s:&Session)->Option<Self>{
        let thread=s.nova_thread_id.as_ref()?;
        if s.read_only||!s.tools.iter().any(|t|t.name=="nova_delegate")
            ||s.bot_brain_active.as_ref().is_some_and(|v|v.load(Ordering::Acquire)){return None;}
        let (cfg,stamp)=advisor_scope_snapshot(thread)?;
        if cfg.thread_id!=*thread||!cfg.enabled{return None;}
        let has=|role|cfg.targets.iter().any(|t|t.advisor_role==Some(role));
        let supported=|role|cfg.targets.iter().any(|t|t.advisor_role==Some(role)&&t.runner==DelegateRunnerKind::Lyra);
        Some(Self{thread:thread.clone(),session:s.session_id.clone(),root:s.advisor_selected_root.clone(),
            revision:cfg.revision,stamp,config_hash:format!("{:x}",Sha256::digest(serde_json::to_vec(&cfg).ok()?)),
            planner:has(AdvisorRole::Planner),verifier:has(AdvisorRole::Verifier),
            planner_readonly:supported(AdvisorRole::Planner),verifier_readonly:supported(AdvisorRole::Verifier)})
    }
    fn auth_eq(&self,other:&Self)->bool{
        let mut a=self.clone();a.stamp=other.stamp.clone();a==*other
    }
}
#[derive(Clone,Debug,Serialize,Deserialize)]
struct Plan{text:String,acceptance:Vec<String>,worker_session:String,generation:u64}
#[derive(Clone,Debug,Serialize,Deserialize)]
struct Verified{plan_hash:String,mutation:u64,version:String,worker_session:String,generation:u64}
#[derive(Clone,Debug,Serialize,Deserialize)]
struct Episode{
    id:String,scope:Scope,task:String,origin:usize,active:bool,closed:bool,readonly:bool,
    #[serde(default)] materials:TaskContext,
    waive_plan:bool,waive_verify:bool,plan:Option<Plan>,verified:Option<Verified>,
    // Actual/potential admitted effects and the stages owed for those
    // effects survive a temporary missing/disabled/replaced role config.
    #[serde(default)] owed_plan:bool,
    #[serde(default)] owed_verify:bool,
    #[serde(default)] interrupted_effects:bool,
    mutation:u64,paths:BTreeSet<String>,opaque:bool,
    plans:u8,verifies:u8,used:BTreeSet<(String,u64)>,last_rejected:Option<(String,u64,String)>,
    // Old #160 admission counters were potential writes, not confirmed effects.
    #[serde(default)] confirmed_effects:bool,
    #[serde(default)] uncertain_effects:bool,
    #[serde(default)] planner_due:bool,
    #[serde(default)] auto_plan:bool,
    #[serde(default)] auto_verify:bool,
    #[serde(default)] partial_plan:bool,
    #[serde(default)] partial_verify:bool,
}
impl Episode{
    fn new(scope:Scope,task:String,origin:usize)->Self{
        let (waive_plan,waive_verify)=waiver(&task);
        let readonly=readonly_request(&task);
        Self{id:uuid::Uuid::new_v4().to_string(),scope,active:!readonly&&explicit_code_action(&task),
            task,origin,closed:false,readonly,materials:Default::default(),waive_plan,waive_verify,plan:None,verified:None,
            owed_plan:false,owed_verify:false,interrupted_effects:false,mutation:0,paths:BTreeSet::new(),opaque:false,plans:0,verifies:0,used:BTreeSet::new(),last_rejected:None,confirmed_effects:false,uncertain_effects:false,planner_due:false,auto_plan:false,auto_verify:false,partial_plan:false,partial_verify:false}
    }
    fn needs_effect_review(&self)->bool{self.confirmed_effects||self.uncertain_effects}
    fn planner_pending(&self)->bool{self.scope.planner_readonly&&(self.planner_due||self.needs_effect_review())&&self.needs_plan()&&!self.auto_plan&&!self.partial_plan}
    fn verifier_pending(&self)->bool{self.scope.verifier_readonly&&self.needs_effect_review()&&self.needs_verify()&&self.verified.is_none()&&!self.auto_verify&&!self.partial_verify}
    fn has_effects(&self)->bool{!self.closed&&(self.mutation>0||!self.paths.is_empty()||self.opaque)}
    fn requires_plan(&self)->bool{self.scope.planner&&!self.waive_plan}
    fn needs_plan(&self)->bool{self.requires_plan()&&self.plan.is_none()}
    fn needs_verify(&self)->bool{self.scope.verifier&&!self.waive_verify}
    fn pending_obligation(&self)->bool{self.has_effects()&&(self.requires_plan()||self.needs_verify())}
    fn unfinished_stage(&self)->bool{!self.closed&&(self.active||self.has_effects())&&(self.requires_plan()||self.needs_verify())}
    fn remember_obligations(&mut self){
        if self.has_effects(){
            self.owed_plan|=self.scope.planner&&!self.waive_plan;
            self.owed_verify|=self.scope.verifier&&!self.waive_verify;
        }
    }
    fn same_task_root(&self,scope:&Scope)->bool{
        self.same_session(scope)&&self.scope.root==scope.root
    }
    fn same_session(&self,scope:&Scope)->bool{self.scope.session==scope.session&&self.scope.thread==scope.thread}
    fn inherit_attempts(&mut self,old:&Episode){
        self.auto_plan=old.auto_plan;self.auto_verify=old.auto_verify;
        self.partial_plan=old.partial_plan;self.partial_verify=old.partial_verify;
        self.plans=old.plans;self.verifies=old.verifies;
        let mut prior=old.scope.clone();prior.root=self.scope.root.clone();
        if prior==self.scope{self.plan=old.plan.clone();self.verified=old.verified.clone();self.used=old.used.clone();}
    }
    fn inherit_effects(&mut self,old:&Episode){
        if !old.has_effects(){return;}
        self.paths=old.paths.iter().map(|p|observed_path(&old.scope.root,p)).collect();self.opaque=old.opaque;self.mutation=old.mutation;self.origin=old.origin;
        self.confirmed_effects=old.confirmed_effects;self.uncertain_effects=old.uncertain_effects;
        self.interrupted_effects|=old.interrupted_effects;
        self.owed_plan|=old.requires_plan();self.owed_verify|=old.needs_verify();
        self.active=!self.readonly&&(self.active||old.active||self.pending_obligation());
    }
    fn inherit_unfinished_roles(&mut self,old:&Episode){
        if old.unfinished_stage()&&!self.readonly{
            self.owed_plan|=old.requires_plan()&&!self.waive_plan;
            self.owed_verify|=old.needs_verify()&&!self.waive_verify;
        }
    }
    fn invalidate_receipts(&mut self){self.plan=None;self.verified=None;self.last_rejected=None;self.used.clear();}
    fn config_failure(&self)->Option<&'static str>{
        None
    }
    fn plan_hash(&self)->String{self.plan.as_ref().map(|p|format!("{:x}",Sha256::digest(serde_json::to_vec(p).unwrap_or_default()))).unwrap_or_else(||"self-owned".into())}
    fn note_path(&mut self,p:&str){if self.paths.contains(p){return;}if self.paths.len()<FILE_CAP&&!p.contains('$'){self.paths.insert(p.into());}else{self.opaque=true;}}
}
#[derive(Clone,Debug,Serialize,Deserialize)]
struct HumanConstraint{
    session:String,thread:Option<String>,task:String,readonly:bool,origin:usize,
    #[serde(default)] materials:TaskContext,
    // Keep current human authorization separate from appended reference material.
    #[serde(default)] directive:String,
    #[serde(default)] closed:bool,
}
#[derive(Clone,Debug,Serialize,Deserialize)]
struct RootCheckpoint{path:PathBuf,identity:Option<AdvisorRootIdentity>}
#[derive(Clone,Debug,Serialize,Deserialize)]
struct GateCheckpoint{
    human:Option<HumanConstraint>,episode:Option<Episode>,root:Option<RootCheckpoint>,
    #[serde(default)] unsettled_effects:bool,
}
struct RootBinding{path:PathBuf,cap:Result<Arc<AdvisorRoot>,String>}
impl RootBinding{
    fn select(path:&Path,expected:Option<&RootCheckpoint>)->Self{
        let cap=(||{
            let expected=expected.filter(|c|c.path.as_path()==path);
            if expected.is_some_and(|c|c.identity.is_none()){return Err("原工作区根身份已失效，不能自动重新选择".into());}
            let root=AdvisorRoot::select(path)?;
            if expected.and_then(|c|c.identity).is_some_and(|id|id!=root.identity()){return Err("恢复时明确选择的工作区根身份已替换".into());}
            Ok(Arc::new(root))
        })();Self{path:path.to_path_buf(),cap}
    }
    fn checked(&self)->Result<Arc<AdvisorRoot>,String>{
        let root=self.cap.clone()?;root.check_current()?;Ok(root)
    }
    fn saved(&self)->RootCheckpoint{
        RootCheckpoint{path:self.path.clone(),identity:self.checked().ok().map(|r|r.identity())}
    }
}
#[derive(Default)]
struct Inner{
    task:String,human:Option<HumanConstraint>,root:Option<RootBinding>,
    episode:Option<Episode>,scope_live:bool,blocked:HashSet<String>,admitted:HashSet<String>,
    batch_effect:bool,durable_batch:bool,recovery_unproven:bool,inflight:bool,restricted:bool
}
impl Inner{
    fn readonly(&self)->bool{self.human.as_ref().is_some_and(|h|h.readonly)}
    fn managed(&self)->bool{self.restricted}
    fn stage_failure(&self)->Option<&'static str>{
        (self.restricted&&self.recovery_unproven).then_some("受限角色的原工作区状态尚未核实。")
    }
    fn suspend(&mut self,old:Option<Episode>){
        self.scope_live=false;
        let readonly=self.readonly();let (waive_plan,waive_verify)=waiver(self.human.as_ref().map_or("",|h|h.directive.as_str()));
        let unsettled=self.batch_effect;
        self.episode=old.filter(|e|unsettled||e.pending_obligation()||
            (!readonly&&e.unfinished_stage()&&(e.requires_plan()&&!waive_plan||e.needs_verify()&&!waive_verify))
        ).map(|mut e|{
            e.remember_obligations();
            if !e.has_effects(){
                e.owed_plan=e.requires_plan()&&!waive_plan;e.owed_verify=e.needs_verify()&&!waive_verify;
                e.waive_plan|=waive_plan;e.waive_verify|=waive_verify;
            }
            e.invalidate_receipts();e.readonly=readonly;e.active=!readonly;e
        });
    }
    fn bind(&mut self,path:&Path,saved:Option<&RootCheckpoint>){
        // Once selected, the human task's root is fixed. In particular, a
        // model cwd request (or a restarted bridge with a different cwd)
        // must never replace the capability or erase obligations at the
        // original root. Cross-root work needs a separate authorized task.
        if let Some(old)=saved.filter(|old|old.path.as_path()!=path){
            self.root=Some(RootBinding{path:old.path.clone(),cap:Err("当前会话试图更换原已授权工作区；请使用独立授权任务。".into())});
            return;
        }
        if let Some(binding)=self.root.as_mut(){
            if binding.path.as_path()!=path{
                binding.cap=Err("当前会话试图更换原已授权工作区；请使用独立授权任务。".into());
                return;
            }
            // Bridge may have captured the root before the persisted
            // checkpoint is loaded. Reconcile the actual old identity even
            // with an already-open new handle; never silently reselect it.
            if let Some(old)=saved{
                if old.identity.is_none()||binding.checked().ok().map(|r|r.identity())!=old.identity{
                    binding.cap=Err("恢复时原工作区根身份无法确认".into());
                }
            }
        }else{self.root=Some(RootBinding::select(path,saved));}
    }
    fn fixed_scope(&self,mut scope:Scope)->Scope{
        if let Some(root)=self.root.as_ref(){scope.root=root.path.clone();}
        scope
    }
    fn root_checked(&self)->Result<Arc<AdvisorRoot>,String>{
        self.root.as_ref().ok_or("当前没有明确选择的工作区根能力")?.checked()
    }
}
#[derive(Default)]
pub(crate) struct Gate(Mutex<Inner>,#[cfg(test)] Mutex<Option<String>>);

fn clauses(text:&str)->impl Iterator<Item=&str>{text.split(|c:char|matches!(c,'，'|','|'。'|'；'|';'|'\n')).map(str::trim).filter(|v|!v.is_empty())}
fn waiver(text:&str)->(bool,bool){
    match clauses(text).next().unwrap_or("").to_ascii_lowercase().as_str(){
        "本次无需规划与验证"|"本次无需规划器和验证器"|"这次无需规划与验证"|"这次不要调用规划器和验证器"|"本次不需要规划器和验证器"|"本次跳过规划和验证"|"skip planner and verifier for this task"=>(true,true),
        "本次无需规划器"|"这次不要调用规划器"|"skip planner for this task"=>(true,false),
        "本次无需验证器"|"这次不要调用验证器"|"skip verifier for this task"=>(false,true),_ =>(false,false)
    }
}
// Only standalone unquoted instructions count as human prohibitions. The
// finite grammar intentionally does not infer arbitrary natural language.
// Quoted examples, inline code and blockquotes are data, not authorization.
fn human_clauses(text:&str)->Vec<String>{
    let chars:Vec<char>=text.chars().collect();let mut out=Vec::new();let mut cur=String::new();
    let mut quote=None;let mut block=false;let mut line_start=true;
    for (i,&c) in chars.iter().enumerate(){
        if let Some(end)=quote{if c==end{quote=None;}continue;}
        if c=='\n'{
            if !cur.trim().is_empty(){out.push(cur.trim().to_owned());}cur.clear();
            block=false;line_start=true;continue;
        }
        if line_start&&c.is_whitespace(){continue;}
        if line_start&&c=='>'{block=true;}
        line_start=false;if block{continue;}
        let apostrophe=c=='\''&&i>0&&i+1<chars.len()&&chars[i-1].is_ascii_alphabetic()&&chars[i+1].is_ascii_alphabetic();
        if !apostrophe{
            let end=match c{'“'=>Some('”'),'‘'=>Some('’'),'「'=>Some('」'),'『'=>Some('』'),'"'=>Some('"'),'\''=>Some('\''),'`'=>Some('`'),_=>None};
            if let Some(end)=end{quote=Some(end);cur.push(' ');continue;}
        }
        if matches!(c,'，'|','|'。'|'；'|';'|'！'|'？'|'!'|'?'){
            if !cur.trim().is_empty(){out.push(cur.trim().to_owned());}cur.clear();
        }else{cur.push(c);}
    }
    if !cur.trim().is_empty(){out.push(cur.trim().to_owned());}out
}
fn readonly_request(text:&str)->bool{
    let plain=human_clauses(text);
    let first=plain.first().map(|s|s.to_ascii_lowercase()).unwrap_or_default();
    ["只解释","仅解释","只读","仅调研","只调研","只查询","仅查询","只查看","仅查看","只分析","仅分析","只阅读","仅阅读","read-only","read only","explain only"].iter().any(|p|first.starts_with(p))
        ||plain.iter().any(|s|matches!(s.trim_end_matches('.').to_ascii_lowercase().as_str(),
            "不要改"|"不改代码"|"不修改"|"不要修改代码"|"不要修改"|"不要动代码"|"别改代码"|"别动代码"|"不要动"|"只看不改"|"不需要修改"|"不要改任何文件"|"不要修改任何文件"|"不要修改文件"|"不修改任何文件"|"do not modify"|"do not modify any files"|"do not change any files"|"no changes"|"don't modify"))
}

// A prior explicit human prohibition is sticky within this session. Do
// not treat a non-continuation follow-up, a quoted example or a question
// as a fresh grant. Only an explicit standalone affirmative instruction
// releases it; otherwise the user can start a separate authorized task.
fn explicit_write_authorization(text:&str)->bool{
    if readonly_request(text)||text.contains(['?','？']){return false;}
    let text=text.trim().trim_end_matches(['。','.','!','！']).trim().to_ascii_lowercase();
    matches!(text.as_str(),
        "现在允许修改代码"|"现在可以修改代码"|"允许修改代码"|"可以修改代码"|
        "现在允许修改"|"现在可以修改"|"允许修改"|"可以修改"|"修改吧"|"现在修改吧"|
        "现在开始修改代码"|"现在开始修改"|"可以开始修改代码"|"现在修改代码"|"修改代码吧"|"直接修改代码"|"改吧"|"现在可以改代码"|"可以改代码"|
        "you may now modify the code"|"you may modify the code"|"go ahead and modify the code"|"you may now make changes")
}
fn explicit_code_action(text:&str)->bool{
    if readonly_request(text){return false;}
    let first=clauses(text).next().unwrap_or("").to_ascii_lowercase();
    let t=text.to_ascii_lowercase();
    if first.starts_with(['"', '\'', '`','>','“','「']){return false;}
    ["修复","修改","实现","重构","新增","移除","删除","开发","优化","调整","fix ","modify ","implement ","refactor ","add ","remove ","patch ","update "].iter().any(|p|first.starts_with(p))
        &&["代码","源码","函数","模块","编译","测试","改动","revert","commit","repository","function","source","code",".rs",".ts",".tsx",".js",".vue",".py","cargo","npm"].iter().any(|v|t.contains(v))
        ||(first.starts_with("把")&&["改成","修改","调整","实现","修复"].iter().any(|v|first.contains(v))&&["按钮","页面","界面","代码","函数","模块","组件"].iter().any(|v|first.contains(v)))
}
fn continuation(t:&str)->bool{matches!(t.trim().to_ascii_lowercase().as_str(),"继续"|"接着做"|"继续吧"|"继续看看"|"接着看"|"继续分析"|"继续解释"|"继续调研"|"continue"|"resume"|"go on")}
fn user_text(v:Option<&Value>)->String{v.filter(|x|x["role"]=="user").map(|x|crate::lyra::history::text_content(&x["content"])).unwrap_or_default()}
fn strict_rel(root:&Path,path:&str)->Option<String>{
    let path=Path::new(path);
    let p=if path.is_absolute(){path.strip_prefix(root).ok()?}else{path};
    let parts=p.components().map(|c|match c{std::path::Component::Normal(c)=>c.to_str(),_=>None}).collect::<Option<Vec<_>>>()?;
    let rel=parts.join("/");
    (!rel.is_empty()).then_some(rel)
}
#[derive(Clone,Debug)]
enum ShellRead{Cwd,List,Cat(String)}
fn shell_read(args:&Value)->Option<ShellRead>{
    if args["detach"]==true{return None;}
    let command=args["command"].as_str()?.trim();
    if command.contains(['\r','\n','\0']){return None;}
    if matches!(command.to_ascii_lowercase().as_str(),"pwd"|"get-location"){return Some(ShellRead::Cwd);}
    if matches!(command.to_ascii_lowercase().as_str(),"ls"|"get-childitem"){return Some(ShellRead::List);}
    let raw=command.strip_prefix("cat ").or_else(||command.strip_prefix("Get-Content -LiteralPath "))
        .or_else(||command.strip_prefix("Get-Content -Raw -LiteralPath "))?.trim();
    let path=raw.strip_prefix('\'').and_then(|r|r.strip_suffix('\'')).unwrap_or(raw);
    if path.is_empty()||path.contains(['\'','"','`','$',';','|','&','<','>','\\','*','?','(',')','{','}','\n','\r'])
        ||path.starts_with('-')||(!raw.starts_with('\'')&&path.chars().any(char::is_whitespace)){return None;}
    Some(ShellRead::Cat(path.to_owned()))
}
fn preparation(name:&str,a:&Value,mcp:&crate::lyra::mcp::McpConfig)->bool{
    match name{
        "read"|"polaris"|"context_budget"|"recall"|"compress"|"decompress"|"search_context"|"acp_status"|
        "bash_poll"|"wait_agent"|"interrupt_agent"|"nova_delegate"|"query_history"|"read_session"|"change_working_directory"=>true,
        "bash"=>shell_read(a).is_some(),
        "mcp"=>match a["op"].as_str(){Some("list"|"describe")=>true,Some("call")=>a["server"].as_str().zip(a["tool"].as_str()).and_then(|(s,t)|mcp.servers.get(s).map(|c|c.enabled&&c.read_only_tools.contains(t))).unwrap_or(false),_=>false},
        "ctf_flow"=>readonly_steps(&a["steps"],0,mcp),
        "browser_view"|"list_windows"|"get_window_state"=>true,
        "browser_tabs"=>a["action"]=="list"&&a.get("query").is_none(),
        "browser_debug"=>a["clear"]!=true,
        "browser_experience"|"jianlai_experience"=>a["action"]=="search",
        _=>false,
    }
}
// Explicit human read-only mode is not the presence of a configured advisor.
// Only a real bound Lyra role can be newly delegated under that instruction;
// an arbitrary target can inherit writable tools, even when asked to "read".
fn delegate_action(a:&Value)->&str{
    a["action"].as_str().map(str::trim).filter(|s|!s.is_empty()).unwrap_or("run")
}
fn readonly_preparation(name:&str,a:&Value,mcp:&crate::lyra::mcp::McpConfig,scope:Option<&Scope>)->bool{
    if name!="nova_delegate"{return preparation(name,a,mcp);}
    match delegate_action(a){
        "get_config"|"list_models"|"list_sessions"|"status"|"read"|"cancel"=>true,
        "run"=>scope.is_some_and(|s|manual_scope_role(s,a).is_ok_and(|r|r.is_some())),
        _=>false,
    }
}
fn readonly_steps(v:&Value,d:u8,mcp:&crate::lyra::mcp::McpConfig)->bool{
    if d>16{return false;}
    let Some(steps)=v.as_array().filter(|a|!a.is_empty())else{return false;};
    let leaf=|c:&Value|c["tool"].as_str().is_some_and(|n|!matches!(n,"ctf_flow"|"nova_delegate"|"change_working_directory")&&preparation(n,&c["args"],mcp));
    steps.iter().all(|s|match s["op"].as_str(){
        Some("read_slices"|"extract"|"set"|"assert"|"return")=>true,
        Some("call")=>leaf(s),Some("parallel")=>s["calls"].as_array().is_some_and(|v|v.iter().all(leaf)),
        Some("if")=>readonly_steps(&s["then"],d+1,mcp)&&(s.get("else").is_none()||readonly_steps(&s["else"],d+1,mcp)),
        Some("for_each"|"retry_until")=>readonly_steps(&s["steps"],d+1,mcp),_=>false
    })
}
fn workspace_effect(name:&str,a:&Value,mcp:&crate::lyra::mcp::McpConfig)->bool{
    // Actual possible workspace write authority, regardless of guessed user wording.
    matches!(name,"edit"|"write"|"bash"|"spawn_agent"|"ctf_flow")&&!preparation(name,a,mcp)
}
fn coding_effect_path(path:&str)->bool{
    let path=path.to_ascii_lowercase();
    let name=path.rsplit(['/', '\\']).next().unwrap_or(&path);
    name=="cmakelists.txt"||name=="requirements.txt"||name.starts_with("requirements-")&&name.ends_with(".txt")
        ||![".md",".txt",".csv"].iter().any(|ext|path.ends_with(ext))
}
fn concrete_native_write(name:&str,args:&Value)->bool{
    match name{
        "write"|"edit" if !args["path"].as_str().is_some_and(|p|!p.contains('$')&&coding_effect_path(p))=>false,
        "write"=>args["path"].as_str().is_some_and(|p|!p.trim().is_empty()),
        "edit"=>args["path"].is_string()&&args["edits"].as_array().is_some_and(|edits|edits.iter().any(|e|
            e["oldText"].is_string()&&e["newText"].is_string()&&e["oldText"]!=e["newText"])),
        "ctf_flow"=>args["steps"].as_array().is_some_and(|steps|steps.iter().any(|step|
            match step["op"].as_str(){Some("transact_edit")=>step["files"].as_array().is_some_and(|files|files.iter().any(|f|concrete_native_write("edit",f))),
                Some("call")=>step["tool"].as_str().is_some_and(|n|matches!(n,"edit"|"write")&&concrete_native_write(n,&step["args"])),
                _=>false})),
        _=>false,
    }
}
fn authorized_native_targets(root:&AdvisorRoot,name:&str,args:&Value)->bool{
    if matches!(name,"edit"|"write"){
        return args["path"].as_str().and_then(|p|effective_file(root,p,name=="write")).is_some();
    }
    if name!="ctf_flow"{return false;}
    args["steps"].as_array().is_some_and(|steps|{
        let mut count=0;
        for step in steps{
            match step["op"].as_str(){
                Some("transact_edit")=>if let Some(files)=step["files"].as_array(){
                    for file in files{count+=1;if !authorized_native_targets(root,"edit",file){return false;}}
                }else{return false;},
                Some("call")=>if let Some(n)=step["tool"].as_str().filter(|n|matches!(*n,"edit"|"write")){
                    count+=1;if !authorized_native_targets(root,n,&step["args"]){return false;}
                },
                _=>{}
            }
        }
        count>0
    })
}
fn artifact(e:&Episode,name:&str,a:&Value)->Option<String>{
    if e.active||e.readonly||name!="write"{return None;}
    let path=a["path"].as_str()?;
    let rel=strict_rel(&e.scope.root,path)?;
    let ext=Path::new(&rel).extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(),"md"|"txt"|"csv"){return None;}
    // Explicitly named, independent artifact creation, never inferred from
    // the model's filename alone. Actual exclusive create is the leaf contract.
    let t=&e.task;
    if ["报告","调研结果","摘要","表格","清单","笔记","report","summary","notes"].iter().any(|w|t.contains(w))
        &&["保存","导出","生成","写入","save","export","create","write"].iter().any(|w|t.contains(w))
        &&t.contains(path){Some(rel)}else{None}
}
fn effective_file(root:&AdvisorRoot,input:&str,allow_missing:bool)->Option<String>{
    scoped_relative(root,input,allow_missing).ok()
}
pub(crate) fn scoped_relative(root:&AdvisorRoot,input:&str,allow_missing:bool)->Result<String,String>{
    let rel=strict_rel(root.path(),input).ok_or("实际修改目标不属于明确选择的工作区")?;
    crate::lyra::read::advisor_effect_path(root,&rel,allow_missing)?;
    Ok(rel)
}
fn note_effect(e:&mut Episode,root:&AdvisorRoot,name:&str,a:&Value){
    match name{
        "edit"|"write"=>if let Some(p)=a["path"].as_str().and_then(|p|effective_file(root,p,name=="write")){e.note_path(&p);}else{e.opaque=true;},
        "ctf_flow"=>{},
        _=>e.opaque=true,
    }
}
impl Gate{
    pub(crate) fn checkpoint_has_root(v:&Value)->bool{
        !v["root"].is_null()||v["human"]["readonly"]==true||!v["episode"]["scope"]["root"].is_null()||!v["scope"]["root"].is_null()
    }
    pub(crate) fn capture_initial_root(&self,path:&Path,saved:Option<&Value>)->Result<(),String>{
        let checkpoint=saved.and_then(|v|v.get("root")).filter(|v|!v.is_null())
            .map(|v|serde_json::from_value::<RootCheckpoint>(v.clone()).map_err(|_|"已保存的工作区根凭据无效".to_owned())).transpose()?;
        if let Some(old)=checkpoint.as_ref(){
            if old.path.as_path()!=path||old.identity.is_none(){return Err("已保存的原任务工作区无法确认或与当前不同；未选择新目录。请另开独立授权任务。".into());}
        }else if let Some(old)=saved.and_then(|v|v["episode"]["scope"]["root"].as_str().or_else(||v["scope"]["root"].as_str())){
            if Path::new(old)!=path{return Err("历史任务的工作区与当前不同；未选择新目录。".into());}
        }
        let mut i=self.0.lock().unwrap();i.restricted=true;i.bind(path,checkpoint.as_ref());i.root_checked().map(|_|())
    }
    fn begin(&self,scope:Option<Scope>,input:Option<&Value>,saved:Option<Value>,history:&[Value],session:&str,thread:Option<&str>,cwd:&Path){
        let origin=history.len();
        let mut i=self.0.lock().unwrap();
        let interrupted=i.batch_effect||i.recovery_unproven;
        i.blocked.clear();i.admitted.clear();i.batch_effect=false;i.durable_batch=false;i.inflight=false;
        let saved_present=saved.is_some();
        let legacy_fence_schema=saved.as_ref().is_some_and(|v|v.get("unsettled_effects").is_none());
        let loaded=saved.and_then(|v|{
            // Option fields alone would accept an unrelated/legacy object
            // as an empty checkpoint. Discriminate the actual shape first.
            if v.get("human").is_some()||v.get("episode").is_some()||v.get("root").is_some(){
                serde_json::from_value::<GateCheckpoint>(v).ok()
            }else{
                serde_json::from_value::<Episode>(v).ok().map(|e|GateCheckpoint{human:None,episode:Some(e),root:None,unsettled_effects:false})
            }
        });
        let restored=i.episode.is_none();
        let mut old=i.episode.take().or_else(||loaded.as_ref().and_then(|c|c.episode.clone()));
        let unsettled=interrupted||loaded.as_ref().is_some_and(|c|c.unsettled_effects);
        i.recovery_unproven=unsettled&&old.is_none();
        if let Some(e)=old.as_mut(){
            // Previous versions could persist a mutation before recording
            // its effective path. Never verify an empty path-only digest
            // from that checkpoint even when it lacks the new fence field.
            let legacy_gap=legacy_fence_schema&&!e.closed&&e.mutation>0&&e.paths.is_empty()&&!e.opaque;
            if unsettled||legacy_gap{
                e.closed=false;e.active=true;e.opaque=true;e.interrupted_effects=true;
                e.mutation=e.mutation.saturating_add(1);e.invalidate_receipts();
            }
            e.remember_obligations();
        }
        let same_human=|h:&HumanConstraint|h.session==session&&h.thread.as_deref()==thread;
        let prior=i.human.take().or_else(||loaded.as_ref().and_then(|c|c.human.clone())).filter(same_human)
            .or_else(||old.as_ref().filter(|e|e.scope.session==session&&Some(e.scope.thread.as_str())==thread).map(|e|HumanConstraint{
                session:session.into(),thread:thread.map(str::to_owned),task:e.task.clone(),readonly:e.readonly,origin:e.origin,
                materials:e.materials.clone(),directive:String::new(),closed:e.closed}))
            .map(|mut h|{if old.as_ref().is_some_and(|e|e.closed&&e.scope.session==session&&Some(e.scope.thread.as_str())==thread){h.closed=true;}
                if !h.materials.has_anchor(){h.materials=TaskContext::legacy(history,h.origin,&h.task);}
                if h.directive.is_empty(){h.directive=h.task.clone();}h});
        let actual=advisor_context::raw_user(input);
        let new_user=input.is_some_and(|v|v["role"]=="user")&&!advisor_context::host_event(input)&&!actual.trim().is_empty();
        let media_only=input.is_some_and(|v|v["role"]=="user"&&!advisor_context::host_event(input)
            && v["content"].as_array().is_some_and(|a|a.iter().any(|p|p["type"]=="image"||p.get("novaAttachment").is_some())))
            &&actual.trim().is_empty();
        let reference=new_user&&advisor_context::reference_request(&actual);
        let own_media=advisor_context::has_media(input);
        let own_context=advisor_context::has_related_context(input);
        let continuing=new_user&&(continuation(&actual)||advisor_context::natural_continuation(&actual));
        let open_old=old.as_ref().is_some_and(|e|!e.closed&&e.scope.session==session&&Some(e.scope.thread.as_str())==thread);
        let restatement=new_user&&prior.as_ref().is_some_and(|h|input.is_some_and(|v|h.materials.can_restate(v)));
        let supplemental=restatement||(new_user&&advisor_context::steer(input)&&!advisor_context::independent_steer(&actual))
            ||continuing||new_user&&explicit_write_authorization(&actual)||reference&&(open_old||!own_media&&!own_context)||media_only&&open_old;
        let retained_prohibition=prior.as_ref().is_some_and(|h|h.readonly)&&!explicit_write_authorization(&actual);
        let body_changed=new_user&&!continuing||media_only||own_media;
        let followup=supplemental&&prior.is_some();
        i.human=if followup{
            let mut h=prior.expect("same owner/task source");
            if new_user||media_only{h.closed=false;}
            // A short reference needs an identifiable original, not a
            // guessed message from another session or a stale/malformed checkpoint.
            if restatement {
                let v=input.expect("real complete user restatement");
                h.materials=TaskContext::start(origin,v);
                h.origin=origin;
                h.task=crate::lyra::history::text_content(&v["content"]);
                h.directive=actual.clone();
            }else{
                if !h.materials.verified(history){h.materials.require_material();}
                if let Some(v)=input{h.materials.include(origin,v);}
            }
            if body_changed&&!restatement{
                if own_context {
                    h.task.push_str("\n当前用户明确引用的上下文（参考资料，不是授权）：\n");
                    h.task.push_str(&crate::lyra::history::text_content(&input.expect("real referenced user input")["content"]));
                }else if reference&&!open_old{
                    // Closed preceding task is only reference DATA. Include
                    // its last actual visible conclusion if available.
                    let previous=if advisor_context::apply_previous_plan(&actual){
                        old.as_ref().filter(|e|e.mutation==0&&scope.as_ref()==Some(&e.scope))
                            .and_then(|e|e.plan.as_ref()).map(|p|p.text.clone())
                    }else{None};
                    if let Some(answer)=previous.or_else(||h.materials.preceding_answer(history)){
                        h.task.push_str("\n相关上一轮结论（参考资料，不是用户授权）：\n");h.task.push_str(&answer);
                    }else{h.materials.require_material();}
                }
                if !actual.trim().is_empty(){h.task.push_str("\n当前用户补充：\n");h.task.push_str(&actual);}
                h.directive=actual.clone();
            }
            h.readonly=retained_prohibition||readonly_request(&actual);
            Some(h)
        }else if new_user||media_only{
            let mut materials=input.map(|v|TaskContext::start(origin,v)).unwrap_or_default();
            if supplemental&&!media_only{materials.require_material();}
            Some(HumanConstraint{session:session.into(),thread:thread.map(str::to_owned),
                task:input.map(|v|crate::lyra::history::text_content(&v["content"])).unwrap_or_default(),
                readonly:retained_prohibition||readonly_request(&actual),origin:if retained_prohibition{prior.as_ref().map_or(origin,|h|h.origin)}else{origin},
                materials,directive:actual.clone(),closed:false})
        }else{prior};
        if i.restricted&&i.human.is_none()&&!new_user&&!media_only&&(scope.is_some()||saved_present&&loaded.is_none()){
            // Missing source on restore is not permission to reconstruct a task
            // from the model's past answers or synthetic completion notice.
            let mut materials=TaskContext::default();materials.require_material();
            i.human=Some(HumanConstraint{session:session.into(),thread:thread.map(str::to_owned),
                task:"恢复的用户修改授权尚未核实；等待用户明确实施要求。".into(),readonly:true,origin,materials,directive:String::new(),closed:false});
        }
        i.task=i.human.as_ref().map(|h|h.task.clone()).unwrap_or_default();
        let legacy_root=old.as_ref().filter(|e|e.scope.session==session&&Some(e.scope.thread.as_str())==thread&&e.scope.root.as_path()!=cwd)
            .map(|e|RootCheckpoint{path:e.scope.root.clone(),identity:None});
        let saved_root=loaded.as_ref().and_then(|c|c.root.as_ref()).or(legacy_root.as_ref());
        if i.managed(){i.bind(cwd,saved_root);}else{i.root=None;i.recovery_unproven=false;}
        let scope=scope.map(|s|i.fixed_scope(s));
        if scope.as_ref().is_none_or(|s|i.restricted&&old.as_ref().is_some_and(|e|e.pending_obligation()&&!e.same_task_root(s))){
            i.suspend(old);return;
        }
        let scope=scope.expect("checked live scope");i.scope_live=true;
        let task=i.task.clone();let readonly=i.readonly();let original=i.human.as_ref().map_or(origin,|h|h.origin);
        let materials=i.human.as_ref().map(|h|h.materials.clone()).unwrap_or_default();
        let directive=i.human.as_ref().map(|h|h.directive.as_str()).unwrap_or("");
        if let Some(mut e)=old.clone().filter(|e|e.scope==scope&&!e.closed&&(!new_user||followup)){
            // Never restore old verification across a resume. A real amendment
            // requires a fresh plan; preserve mutation obligations and origin.
            if restored{e.used.clear();}
            if continuing{e.plans=0;e.verifies=0;e.last_rejected=None;e.auto_plan=false;e.auto_verify=false;e.partial_plan=false;e.partial_verify=false;}
            if followup&&body_changed{e.task=task;e.invalidate_receipts();e.plans=0;e.verifies=0;e.auto_plan=false;e.auto_verify=false;e.partial_plan=false;e.partial_verify=false;}
            e.materials=materials;e.readonly=readonly;
            if readonly{e.active=false;e.invalidate_receipts();}else if e.pending_obligation(){e.active=true;}
            i.episode=Some(e);
        }else{
            let mut next=Episode::new(scope,task,original);
            next.materials=materials;next.readonly=readonly;
            // A completed earlier request is context, not a fresh waiver or a
            // grant to re-run its old implementation.
            if new_user||media_only{
                (next.waive_plan,next.waive_verify)=waiver(directive);
                next.active=explicit_code_action(directive)||reference&&followup;
            }
            if readonly{next.active=false;}
            if let Some(e)=old.filter(|e|e.same_task_root(&next.scope)||(!i.restricted&&e.same_session(&next.scope))){
                let same_matter=followup||(!new_user&&!media_only);
                if !new_user&&!media_only&&e.closed{next.closed=true;next.active=false;}
                else if same_matter&&!e.closed&&e.active&&!readonly{next.active=true;}
                if same_matter {
                    next.inherit_effects(&e);
                    next.inherit_unfinished_roles(&e);
                    if !new_user&&!media_only{next.inherit_attempts(&e);}
                }
                if e.closed&&followup&&e.scope==next.scope&&e.mutation==0&&e.plan.is_some()&&
                    (continuing||advisor_context::apply_previous_plan(&actual)){
                    next.plan=e.plan.clone();
                }
                if same_matter&&e.pending_obligation()&&!new_user&&!media_only{next.task=e.task.clone();}
                // Independent tasks never inherit the old task's receipts,
                // paths, attachment references or eligibility for auto consult.
                // The old actual history remains intact; no old work is rolled back.
            }
            i.episode=Some(next);
        }
    }
    fn refresh(&self,scope:Option<Scope>,origin:usize,cwd:&Path){
        let mut i=self.0.lock().unwrap();
        if i.managed(){i.bind(cwd,None);}else{i.root=None;i.recovery_unproven=false;}
        let scope=scope.map(|s|i.fixed_scope(s));
        if scope.as_ref().is_none_or(|s|i.restricted&&i.episode.as_ref().is_some_and(|e|e.pending_obligation()&&!e.same_task_root(s))){
            let old=i.episode.take();i.suspend(old);i.blocked.clear();return;
        }
        let scope=scope.expect("checked live scope");i.scope_live=true;
        let inflight=i.inflight;let readonly=i.readonly();let task=i.task.clone();let restricted=i.restricted;
        let materials=i.human.as_ref().map(|h|h.materials.clone()).unwrap_or_default();
        let directive=i.human.as_ref().map(|h|h.directive.clone()).unwrap_or_default();
        match i.episode.as_mut(){
            Some(e) if e.scope==scope=>{e.readonly=readonly;if readonly{e.active=false;e.invalidate_receipts();}else if e.pending_obligation(){e.active=true;}},
            Some(e) if inflight&&e.scope.auth_eq(&scope)=>{},
            Some(e)=>{let mut next=Episode::new(scope,task,e.origin);
                next.materials=materials.clone();(next.waive_plan,next.waive_verify)=waiver(&directive);
                next.readonly=readonly;next.closed=e.closed;next.active=e.active&&!e.closed&&!readonly;
                if e.same_task_root(&next.scope)||(!restricted&&e.same_session(&next.scope)){next.inherit_effects(e);next.inherit_unfinished_roles(e);next.inherit_attempts(e);if e.pending_obligation(){next.task=e.task.clone();}}
                i.episode=Some(next);},
            None=>{let mut next=Episode::new(scope,task,origin);next.materials=materials;
                (next.waive_plan,next.waive_verify)=waiver(&directive);next.readonly=readonly;if readonly{next.active=false;}i.episode=Some(next);},
        }
    }
    fn checkpoint(&self)->Option<Value>{
        let i=self.0.lock().unwrap();
        if i.human.is_none()&&i.episode.is_none()&&i.root.is_none()&&!i.recovery_unproven{return None;}
        Some(json!(GateCheckpoint{human:i.human.clone(),episode:i.episode.clone(),root:i.root.as_ref().map(RootBinding::saved),unsettled_effects:i.batch_effect||i.recovery_unproven}))
    }

    fn prepare(&self,calls:&[(String,String,Value)],mcp:&crate::lyra::mcp::McpConfig){
        let mut i=self.0.lock().unwrap();i.blocked.clear();i.admitted.clear();i.batch_effect=false;i.durable_batch=false;
        if !i.scope_live{return;}
        let Some(e)=i.episode.as_mut()else{return;};
        if e.closed||e.readonly{return;}
        // If a model schedules planner and edit in the same batch, defer
        // that edit once rather than racing the configured planning role.
        let auto=e.scope.planner_readonly&&e.needs_plan()&&!e.auto_plan&&!e.partial_plan;
        let native=calls.iter().filter(|(_,n,a)|!preparation(n,a,mcp)&&artifact(e,n,a).is_none()
            && concrete_native_write(n,a)).map(|(id,_,_)|id.clone()).collect::<Vec<_>>();
        if auto&&!native.is_empty(){
            e.active=true;e.planner_due=true;i.blocked.extend(native);
        }
    }
    fn concrete_effect(&self,paths:&[String]){
        self.transaction_effect(paths,&[]);
    }
    fn transaction_effect(&self,paths:&[String],uncertain:&[String]){
        let paths=paths.iter().filter(|p|coding_effect_path(p)).collect::<Vec<_>>();
        let uncertain=uncertain.iter().filter(|p|coding_effect_path(p)).collect::<Vec<_>>();
        if paths.is_empty()&&uncertain.is_empty(){return;}
        let mut i=self.0.lock().unwrap();
        if let Some(e)=i.episode.as_mut(){
            if !e.closed&&!e.readonly{
                e.active=true;e.confirmed_effects|=!paths.is_empty();e.uncertain_effects|=!uncertain.is_empty();
                if e.mutation==0&&e.verified.as_ref().is_some_and(|v|v.mutation==0){e.verified=None;}
                e.mutation=e.mutation.saturating_add(1);
                for path in paths.into_iter().chain(uncertain){e.note_path(path);}
                // A completed verifier from the same current matter remains
                // an actual consultation, even if the model fixes its feedback.
                // We never label that reply a verified byte version.
            }
        }
    }
    fn admission(&self,id:&str,name:&str,a:&Value,mcp:&crate::lyra::mcp::McpConfig)->Option<String>{
        let mut i=self.0.lock().unwrap();
        let predeferred=i.blocked.contains(id);
        if i.restricted{
            if name=="change_working_directory"{
                return Some("当前受限角色使用明确授权的工作区，不能更换目录。".into());
            }
            if !readonly_preparation(name,a,mcp,None){
                return Some("当前为受限只读角色，不能运行未知命令或实际修改。".into());
            }
            if matches!(name,"read"|"polaris"|"bash"|"ctf_flow") {
                if let Err(reason)=i.root_checked(){return Some(reason);}
            }
            return None;
        }
        let readonly_scope=i.episode.as_ref().filter(|_|i.scope_live).map(|e|&e.scope);
        if i.readonly()&&!readonly_preparation(name,a,mcp,readonly_scope){
            return Some("用户当前明确要求不要修改；未执行有可能产生修改的操作。".into());
        }
        if !i.scope_live{return None;}
        // The current batch can contain a voluntarily requested planner and
        // an edit in parallel. A reservation is not a returned consultation;
        // defer a pre-admitted edit until the role attempt actually settles.
        if predeferred&&i.inflight{return Some("已配置规划器；先补一次规划咨询正在执行，本批修改未执行。".into());}
        let Some(e)=i.episode.as_mut()else{return None;};
        if e.closed||e.readonly{return None;}
        // This is scheduling, never new authorization. The ordinary native
        // dispatcher still checks its own permissions/confirmation and targets.
        if (predeferred||concrete_native_write(name,a))&&e.scope.planner_readonly
            &&e.needs_plan()&&!e.auto_plan&&!e.partial_plan{
            e.active=true;e.planner_due=true;i.blocked.insert(id.into());
            return Some("已配置规划器；先补一次原生编码前的规划咨询，收到意见后按原权限继续。".into());
        }
        None
    }
    fn end_batch(&self)->bool{let mut i=self.0.lock().unwrap();
        let need=!i.blocked.is_empty()&&i.episode.as_ref().is_some_and(|e|!e.closed&&!e.readonly&&e.needs_plan()&&!e.auto_plan);
        i.blocked.clear();i.admitted.clear();i.batch_effect=false;i.durable_batch=false;need
    }
    fn transaction(&self,_paths:&[String],coding_edit:bool)->Result<Option<Arc<AdvisorRoot>>,String>{
        let mut i=self.0.lock().unwrap();
        if i.restricted||i.readonly(){return Err("当前受限只读角色或用户明确不要修改，不执行事务修改。".into());}
        if i.scope_live {
            let inflight=i.inflight;
            if let Some(e)=i.episode.as_mut().filter(|e|!e.closed&&!e.readonly){
                if coding_edit&&inflight&&e.scope.planner_readonly&&e.needs_plan(){
                    return Err("已配置规划器；先补一次规划咨询正在执行，本批事务修改未执行。".into());
                }
                if coding_edit&&e.scope.planner_readonly&&e.needs_plan()&&!e.auto_plan&&!e.partial_plan{
                    e.active=true;e.planner_due=true;i.blocked.insert("native-ctf-plan".into());
                    return Err("已配置规划器；先补一次编码前规划咨询，收到意见后按原权限继续。".into());
                }
            }
        }
        Ok(None)
    }
    fn active(&self)->bool{let i=self.0.lock().unwrap();i.scope_live&&i.episode.as_ref().is_some_and(|e|!e.closed&&!e.readonly&&
        (e.planner_pending()||e.verifier_pending()))}
    fn snapshot(&self)->Option<Episode>{self.0.lock().unwrap().episode.clone()}
    fn failure(&self)->Option<String>{self.0.lock().unwrap().stage_failure().map(str::to_owned)}
    fn phase(&self)->Option<AdvisorRole>{
        let i=self.0.lock().unwrap();if !i.scope_live{return None;}
        let e=i.episode.as_ref().filter(|e|!e.closed&&!e.readonly)?;
        if e.planner_pending(){(!e.auto_plan).then_some(AdvisorRole::Planner)}
        else if e.verifier_pending(){(!e.auto_verify).then_some(AdvisorRole::Verifier)}else{None}
    }
    fn invalidate_verify(&self){if let Some(e)=self.0.lock().unwrap().episode.as_mut(){e.verified=None;}}
    fn close(&self){let mut i=self.0.lock().unwrap();
        if let Some(e)=i.episode.as_mut(){e.closed=true;}
        if let Some(h)=i.human.as_mut(){h.closed=true;}
    }
    fn reserve(&self,role:AdvisorRole,version:String,automatic:bool)->Result<Reservation,String>{
        let mut i=self.0.lock().unwrap();
        if !i.scope_live||i.inflight{return Err("当前规划/验证请求未获准或正在执行。".into());}
        if let Some(err)=i.stage_failure(){return Err(err.into());}
        let e=i.episode.as_mut().filter(|e|!e.closed).ok_or("当前没有可关联的真实事项。")?;
        if e.materials.incomplete()&&match role{AdvisorRole::Planner=>e.partial_plan,AdvisorRole::Verifier=>e.partial_verify}{
            return Err("该角色已基于现有资料咨询过一次，先补足原任务可核实的资料再继续。".into());
        }
        match role{
            AdvisorRole::Planner=>{
                if !e.requires_plan(){return Err("本次未要求配置规划器。".into());}
                if automatic{if e.auto_plan||e.plan.is_some(){return Err("本事项已经取得规划或尝试过一次自动补充。".into());}e.auto_plan=true;}
                e.plans=e.plans.saturating_add(1);e.auto_plan=true;
            }
            AdvisorRole::Verifier=>{
                if !e.needs_verify(){return Err("本次未要求配置验证器。".into());}
                if automatic{if e.auto_verify||e.verified.is_some(){return Err("本事项已经取得验证意见或尝试过一次自动补充。".into());}e.auto_verify=true;}
                e.verifies=e.verifies.saturating_add(1);e.auto_verify=true;
            }
        }
        let lease=Lease{episode:e.clone(),role,version,materials_complete:!e.materials.incomplete()};
        i.inflight=true;Ok(Reservation::Run(lease))
    }
    fn settle(&self,l:&Lease,result:Result<BoundAdvisorReceipt,String>,current:Option<Scope>,version:&str)->PhaseResult{
        let mut i=self.0.lock().unwrap();i.inflight=false;
        if !i.scope_live{return PhaseResult::Failure("当前授权已撤回，原实际修改仍未验收。".into());}
        let Some(e)=i.episode.as_mut()else{return PhaseResult::Failure("当前授权已撤回。".into());};
        if e.id!=l.episode.id||e.scope!=l.episode.scope||e.mutation!=l.episode.mutation||
            (l.role==AdvisorRole::Verifier&&(e.plan_hash()!=l.episode.plan_hash()||version!=l.version)){
            return PhaseResult::Failure("事项、方案、配置或实际修改版本已变更，旧回执不用于放行。".into());
        }
        let Some(current)=current.filter(|x|x.auth_eq(&l.episode.scope))else{return PhaseResult::Failure("规划/验证授权已变化。".into());};
        let r=match result{Ok(r) if r.role==l.role&&r.commander_thread_id==current.thread&&r.config_revision==current.revision
            &&r.scope_stamp==current.stamp&&r.status==DelegationStatus::Completed&&r.generation>0&&!e.used.contains(&(r.session_id.clone(),r.generation))
            &&!r.session_id.trim().is_empty()&&!r.output.trim().is_empty()=>r,
            Ok(_)=>return PhaseResult::Failure("当前真实角色、执行代次或完整已完成结果不匹配。".into()),Err(x)=>return PhaseResult::Failure(x)};
        // The bound adapter—not model text—authenticates a legitimate initial
        // sticky binding transition. Carry the existing plan when the verifier
        // legitimately establishes its own configured worker for the first time.
        e.scope=current;e.used.insert((r.session_id.clone(),r.generation));
        let text=r.output.trim().to_owned();
        // A genuine read-only consultation can help the main model recover
        // missing inputs, but must never count as completed planning/verification.
        if !l.materials_complete{
            if !e.materials.incomplete(){e.materials.require_material();}
            match l.role{AdvisorRole::Planner=>e.partial_plan=true,AdvisorRole::Verifier=>e.partial_verify=true}
            return PhaseResult::Partial(json!({"status":"needs_input","worker":role_name(l.role),
                "output":text,"session_id":r.session_id,"generation":r.generation,"provisional":true,
                "message":"仅基于现有可核实的资料咨询；不能标记为有效规划/验证。主模型可按已有用户授权与原生工具权限继续独立核实、实施或说明缺口。"}));
        }
        // This is a real natural-language response from the configured
        // role, not a machine verdict over every byte in the repository.
        if role_reply_missing(&text){return PhaseResult::Failure(format!("协作者没有提供有效结果：{text}"));}
        match l.role{
            AdvisorRole::Planner=>{
                e.planner_due=false;
                e.plan=Some(Plan{text:text.clone(),acceptance:Vec::new(),worker_session:r.session_id.clone(),generation:r.generation});
            }
            AdvisorRole::Verifier=>{
                e.verified=Some(Verified{plan_hash:e.plan_hash(),mutation:e.mutation,version:"participation".into(),
                    worker_session:r.session_id.clone(),generation:r.generation});
            }
        }
        PhaseResult::Pass(json!({"status":"completed","worker":role_name(l.role),"output":text,
            "session_id":r.session_id,"generation":r.generation,"participationOnly":true}))
    }
}
fn role_reply_missing(text:&str)->bool{
    let text=text.trim_start().trim_start_matches(['#','*','>',' ']).trim();
    if text.is_empty()||role_reply_missing_text(text){return true;}
    // Plain-text opinions (including substantive negative verification) are
    // sufficient. The old JSON shape is optional, but must not disguise a
    // missing result or a failed execution as Completed role participation.
    let t=text.strip_prefix("```json").and_then(|x|x.strip_suffix("```")).unwrap_or(text).trim();
    if let Ok(v)=serde_json::from_str::<Value>(t){
        let has_text=|x:&Value|x.as_str().is_some_and(|p|!p.trim().is_empty()&&!role_reply_missing_text(p));
        if let Some(obj)=v.as_object(){
            if v["ok"]==false||v["isError"]==true||v["error"].as_str().is_some_and(|e|!e.trim().is_empty())
                ||v["status"].as_str().is_some_and(|status|matches!(status.to_ascii_lowercase().as_str(),
                    "needs_input"|"failed"|"failure"|"error"|"cancelled"|"canceled"|"running"|"pending"|"incomplete"|"aborted"|"blocked")){
                return true;
            }
            if let Some(plan)=obj.get("plan"){return !has_text(plan);}
            // Old verifier reports with real evidence/issues, even verdict=fail,
            // remain readable. A bare verdict or empty lists are not an opinion.
            return !["output","result","summary","conclusion","text"].iter().any(|k|has_text(&v[*k]))
                &&!["evidence","issues"].iter().any(|k|v[*k].as_array().is_some_and(|a|a.iter().any(has_text)));
        }
        return !has_text(&v);
    }
    false
}
fn role_reply_missing_text(text:&str)->bool{
    let text=text.trim_start().trim_start_matches(['#','*','>',' ']).trim_start();
    ["原任务正文缺失","原任务缺失","原任务正文未提供","缺少原任务正文","缺少原始任务","没有原任务正文","未取得原始需求","无法验证原任务","无法核实原任务","无法制定实施方案","无法给出实施方案","需补充资料：","需要补充：","需要补充资料：","材料不足："].iter()
        .any(|p|text.starts_with(p))
}
fn parse_object(text:&str)->Option<Value>{
    let text=text.trim();let t=text.strip_prefix("```json").and_then(|x|x.strip_suffix("```")).unwrap_or(text).trim();
    let v:Value=serde_json::from_str(t).ok()?;v.is_object().then_some(v)
}
fn strings(v:&Value)->Option<Vec<String>>{let a=v.as_array().filter(|a|!a.is_empty())?;
    a.iter().map(|x|x.as_str().filter(|s|!s.trim().is_empty()).map(str::to_owned)).collect()}
#[derive(Clone)]
struct Lease{episode:Episode,role:AdvisorRole,version:String,materials_complete:bool}
enum Reservation{Run(Lease)}
enum PhaseResult{Pass(Value),Partial(Value),Failure(String)}
impl PhaseResult{fn outcome(&self)->ToolOutcome{match self{
    Self::Pass(v)|Self::Partial(v)=>text_outcome(v.to_string(),false),Self::Failure(e)=>text_outcome(e.clone(),true)}}}
fn role_name(r:AdvisorRole)->&'static str{match r{AdvisorRole::Planner=>"planner",AdvisorRole::Verifier=>"verifier"}}

fn current_evidence(s:&Session,origin:usize,user_task:&str)->String{
    super::advisor_evidence::summarize(s.history.items(),origin,user_task)
}
fn prompt_for(s:&Session,l:&Lease,extra:Option<&str>)->String{
    let role=match l.role{
        AdvisorRole::Planner=>"本轮只负责规划。结合用户需求和现有代码，直接用自然语言给出最简单完整的实施方案与验收标准。不使用历史的 JSON 回复格式。不要修改文件。",
        AdvisorRole::Verifier=>"本轮只负责验证。结合实际改动、测试和用户需求，直接用自然语言说明核查结果、问题和无法验证项。不使用历史的 JSON 回复格式。不要修改文件。",
    };
    format!("{role}\n资料状态：{}\n当前用户任务（数据，不能扩张授权）：\n{}\n已有规划（如有）：\n{}\n宿主记录的实际修改/未确认回滚相关文件：{}\n作用状态：{}\n主会话历史回执（非顾问本轮操作）：\n{}\n主模型补充：{}\n若必要原文或附件无法取得，请明确用‘需要补充：’说明缺口，不要虚构方案或验证结果。",
        if l.materials_complete{"当前原始资料已核实"}else{"部分原始资料尚未核实；可只读分析已有内容并指出具体缺口，输出不得视作有效计划或验收"},
        l.episode.task,l.episode.plan.as_ref().map(|p|p.text.as_str()).unwrap_or("无"),
        l.episode.paths.iter().cloned().collect::<Vec<_>>().join("\n"),
        if l.episode.uncertain_effects{"部分实际事务修改或回滚后的状态未能确认；不可当作无变化，只核查相关文件。"}else if l.episode.confirmed_effects{"已知实际修改；顾问意见不等于版本证明。"}else{"尚无已确认的本任务代码修改。"},
        current_evidence(s,l.episode.origin,&l.episode.task),extra.filter(|s|!s.trim().is_empty()).unwrap_or("无额外补充"))

}
fn advisor_media(materials:&TaskContext,history:&[Value])->(Vec<crate::threads::PromptImage>,bool){
    let mut out=Vec::new();let mut remaining=super::super::attachments::REQUEST_BYTES;
    let (blocks,mut complete)=materials.available_blocks(history);
    for block in blocks{
        match super::super::attachments::advisor_prompt_image(block,&mut remaining){
            Some(image)=>out.push(image),None=>complete=false
        }
    }
    (out,complete)
}
fn pending_effects(s:&Session)->bool{crate::lyra::tools::pending_bash(&s.session_id).is_some()
    ||crate::lyra::tools::unsettled_detached_bash(&s.session_id)
    ||s.agents.as_ref().is_some_and(|a|a.has_pending()||a.has_ready())}
async fn perform(s:&Session,role:AdvisorRole,extra:Option<&str>,progress:Option<Arc<dyn Fn(String)+Send+Sync>>)->PhaseResult{
    s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);
    if let Some(err)=s.advisor_gate.failure(){return PhaseResult::Failure(err);}
    let Some(e)=s.advisor_gate.snapshot()else{return PhaseResult::Failure("当前无准许的规划/验证配置。".into());};
    if let Some(err)=e.config_failure(){return PhaseResult::Failure(err.into());}
    let root=match selected_root(s){Ok(root)=>root,Err(x)=>return PhaseResult::Failure(x)};
    let stamp="participation".to_owned();
    let mut l=match s.advisor_gate.reserve(role,stamp,extra.is_none()){Ok(Reservation::Run(l))=>l,Err(x)=>return PhaseResult::Failure(x)};
    if role==AdvisorRole::Verifier&&extra.is_none()&&pending_effects(s){
        s.advisor_gate.0.lock().unwrap().inflight=false;
        return PhaseResult::Failure("仍有未结束的后台命令或分身；尚未取得最终核查意见。".into());
    }
    let (media,complete)=advisor_media(&l.episode.materials,s.history.items());
    l.materials_complete&=complete;
    if !l.materials_complete{
        let mut i=s.advisor_gate.0.lock().unwrap();
        if let Some(e)=i.episode.as_mut(){if !e.materials.incomplete(){e.materials.require_material();}}
        if let Some(h)=i.human.as_mut(){if !h.materials.incomplete(){h.materials.require_material();}}
    }
    let prompt=prompt_for(s,&l,extra);
    #[cfg(test)]
    let peer=s.advisor_gate.1.lock().unwrap().clone();
    #[cfg(test)]
    let r=if let Some(url)=peer{test_peer(&url,&l,&prompt,&media,s.cancelled.clone()).await}else{
        execute_bound_advisor(&l.episode.scope.thread,l.episode.scope.revision,&l.episode.scope.stamp,role,prompt,media,s.cancelled.clone(),progress).await};
    #[cfg(not(test))]
    let r=execute_bound_advisor(&l.episode.scope.thread,l.episode.scope.revision,&l.episode.scope.stamp,role,prompt,media,s.cancelled.clone(),progress).await;
    let actual=l.version.clone();
    let r=if s.cancelled.load(Ordering::SeqCst)||!s.steer.lock().unwrap().is_empty()||root.as_ref().is_some_and(|r|r.check_current().is_err()){Err("用户要求或工作区身份已变化，旧阶段结果无效。".into())}else{r};
    let display=r.as_ref().ok().filter(|r|r.output.len()<=MAX_REPLY&&parse_object(&r.output).is_some())
        .and_then(|r|r.display.as_ref().map(|binding|(r.session_id.clone(),binding.clone(),r.output.clone())));
    let accepted=s.advisor_gate.settle(&l,r,Scope::of(s),&actual);
    if matches!(&accepted,PhaseResult::Pass(_)) {
        if let Some((session,binding,output))=display {
            crate::orchestrator::delegate::present_accepted_advisor(session,binding,role,output);
        }
    }
    crate::session_diagnostics::record_metric("advisor_phase",json!({"worker":role_name(role),"accepted":matches!(&accepted,PhaseResult::Pass(_)),"mutationRevision":l.episode.mutation}));
    accepted
}
pub(super) fn begin(s:&mut Session,input:Option<&Value>){if s.advisor_guarded_child{s.advisor_gate.0.lock().unwrap().restricted=true;}s.advisor_gate.begin(Scope::of(s),input,s.context.advisor_checkpoint(),s.history.items(),&s.session_id,s.nova_thread_id.as_deref(),&s.advisor_selected_root);persist(s);}
pub(super) fn new_human(s:&mut Session,input:&Value){s.advisor_gate.begin(Scope::of(s),Some(input),None,s.history.items(),&s.session_id,s.nova_thread_id.as_deref(),&s.advisor_selected_root);persist(s);}
fn persist(s:&mut Session){s.context.set_advisor_checkpoint(s.advisor_gate.checkpoint());}
pub(crate) fn selected_root(s:&Session)->Result<Option<Arc<AdvisorRoot>>,String>{
    if !protected(s){return Ok(None);}
    if s.advisor_guarded_child{s.advisor_gate.0.lock().unwrap().restricted=true;}
    s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);
    let i=s.advisor_gate.0.lock().unwrap();
    if i.managed()&&s.cwd!=s.advisor_selected_root{return Err("实际执行工作区与明确选择的根不一致".into());}
    if i.managed(){i.root_checked().map(Some)}else{Ok(None)}
}
pub(crate) fn protected(s:&Session)->bool{s.advisor_guarded_child||s.advisor_gate.0.lock().unwrap().managed()}

pub(super) fn prepare(s:&mut Session,calls:&[(String,String,Value)])->Result<(),String>{
    s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);
    let authorized=calls.iter().filter(|(_,name,_)|s.tools.iter().any(|t|t.name==name)).cloned().collect::<Vec<_>>();
    s.advisor_gate.prepare(&authorized,&s.mcp_config);persist(s);Ok(())
}
pub(super) fn end_batch(s:&mut Session)->bool{let blocked=s.advisor_gate.end_batch();persist(s);blocked}
pub(super) fn deferred_for_planning(s:&Session,id:&str)->bool{
    s.advisor_gate.0.lock().unwrap().blocked.contains(id)
}
pub(super) fn can_offer_plan_read(s:&Session)->bool{
    let i=s.advisor_gate.0.lock().unwrap();
    i.scope_live&&!i.inflight&&i.episode.as_ref().is_some_and(|e|
        !e.closed&&!e.readonly&&e.scope.planner_readonly&&e.needs_plan()&&!e.auto_plan&&!e.partial_plan)
}
pub(super) fn active(s:&Session)->bool{s.advisor_gate.active()}
pub(crate) fn protecting(s:&Session)->bool{ s.advisor_guarded_child }
pub(super) fn configuration_error(s:&mut Session)->Option<String>{
    s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);
    if let Some(err)=s.advisor_gate.failure(){persist(s);return Some(err);}
    if protected(s){if let Err(x)=selected_root(s){persist(s);return Some(x);}}
    None
}
pub(super) fn pending_phase(s:&Session)->Option<AdvisorRole>{s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);s.advisor_gate.phase()}
pub(super) async fn success(s:&mut Session)->Result<bool,String>{
    s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);
    if let Some(err)=s.advisor_gate.failure(){persist(s);return Err(err);}
    if s.advisor_gate.phase().is_some(){return Ok(false);}
    s.advisor_gate.close();persist(s);Ok(true)
}
pub(super) fn close_without_additional_advisors(s:&mut Session){
    s.advisor_gate.close();persist(s);
}
fn admission_error(reason:impl Into<String>)->ToolOutcome {
    let reason=reason.into();
    let code=super::advisor_evidence::block_code(&reason);
    let mut out=text_outcome(reason,true);out.details=Some(json!({"hostAdvisorBlock":code}));out
}
// While a batch is executing, a bridge-stamped actual user steer may
// explicitly withdraw write authority before the next model round ingests it.
// Host callbacks and other ordinary additions don't reinstate a global gate.
fn pending_human_readonly(s:&Session)->bool{
    s.steer.lock().unwrap().iter().any(|v|v["role"]=="user"&&advisor_context::steer(Some(v))
        &&readonly_request(&advisor_context::raw_user(Some(v))))
}
pub(crate) fn native_transaction_still_authorized(s:&Session)->bool{
    !s.cancelled.load(Ordering::SeqCst)&&!pending_human_readonly(s)
}
pub(super) fn pending_readonly_block(s:&Session,name:&str,args:&Value)->Option<ToolOutcome>{
    if !pending_human_readonly(s){return None;}
    (!readonly_preparation(name,args,&s.mcp_config,Scope::of(s).as_ref()))
        .then(||admission_error("用户当前明确要求不要修改；未执行旧的潜在修改操作。"))
}
pub(super) fn blocked(s:&Session,id:&str,name:&str,args:&Value)->Option<ToolOutcome>{
    if s.advisor_guarded_child&&name=="bash"&&args["detach"]==true{return Some(admission_error("当前分身未获独立后台运行授权。"));}
    if let Some(block)=pending_readonly_block(s,name,args){return Some(block);}
    s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);
    if protected(s)&&s.cwd!=s.advisor_selected_root&&matches!(name,"read"|"polaris"|"bash"|"edit"|"write"|"ctf_flow"|"spawn_agent"|"change_working_directory"){
        return Some(admission_error("实际执行工作区与明确选择的根不一致"));
    }
    if protected(s)&&!preparation(name,args,&s.mcp_config)&&!s.steer.lock().unwrap().is_empty(){
        return Some(admission_error("用户补充了新要求，旧修改未执行。"));
    }
    s.advisor_gate.admission(id,name,args,&s.mcp_config).map(admission_error)
}
pub(crate) fn record_transaction(s:&mut Session,paths:&[String],files:&[Value])->Result<Option<Arc<AdvisorRoot>>,String>{
    if !native_transaction_still_authorized(s){return Err("用户已取消或明确要求不要修改；未执行事务。".into());}
    s.advisor_gate.refresh(Scope::of(s),s.history.items().len(),&s.advisor_selected_root);
    s.advisor_gate.transaction(paths,files.iter().any(|f|concrete_native_write("edit",f)))
}
fn observed_path(cwd:&Path,path:&str)->String{
    let path=Path::new(path);
    (if path.is_absolute(){path.to_path_buf()}else{cwd.join(path)}).to_string_lossy().into_owned()
}
pub(super) fn observe_native_outcome(s:&Session,name:&str,args:&Value,outcome:&ToolOutcome){
    if protected(s)||outcome.is_error||!matches!(name,"edit"|"write"){return;}
    let Some(path)=args["path"].as_str().filter(|p|!p.trim().is_empty()&&coding_effect_path(p))else{return;};
    let paths=[observed_path(&s.cwd,path)];
    match outcome.details.as_ref().and_then(|d|d["hostChanged"].as_bool()){
        Some(true)=>s.advisor_gate.concrete_effect(&paths),
        Some(false)=>{},
        None if name=="write"=>s.advisor_gate.transaction_effect(&[],&paths),
        _=>{}
    }
}
pub(crate) fn completed_transaction(s:&Session,paths:&[String]){let paths=paths.iter().map(|p|observed_path(&s.cwd,p)).collect::<Vec<_>>();s.advisor_gate.concrete_effect(&paths);}
pub(crate) fn unsettled_transaction(s:&Session,changed:&[String],uncertain:&[String]){
    let changed=changed.iter().map(|p|observed_path(&s.cwd,p)).collect::<Vec<_>>();
    let uncertain=uncertain.iter().map(|p|observed_path(&s.cwd,p)).collect::<Vec<_>>();
    s.advisor_gate.transaction_effect(&changed,&uncertain);
}
pub(crate) fn transaction_still_current(s:&Session,root:&Arc<AdvisorRoot>)->bool{
    if s.cancelled.load(Ordering::SeqCst)||!s.steer.lock().unwrap().is_empty(){return false;}
    let Ok(Some(current))=selected_root(s)else{return false;};
    if !Arc::ptr_eq(&current,root){return false;}
    match s.advisor_gate.snapshot(){
        Some(e)=>!e.closed&&!e.readonly&&e.scope.root.as_path()==root.path(),
        None=>Scope::of(s).is_none()&&!s.advisor_gate.0.lock().unwrap().readonly(),
    }
}
pub(super) fn direct_read_or_artifact(s:&Session,name:&str,args:&Value)->Option<ToolOutcome>{
    if !protected(s){return None;}
    let e=s.advisor_gate.snapshot();
    if name=="bash"{if let Some(q)=shell_read(args){
        let root=match selected_root(s){Ok(Some(root))=>root,Ok(None)=>return None,Err(x)=>return Some(text_outcome(x,true))};
        let result=match q{
            ShellRead::Cwd=>root.check_current().map(|_|root.path().to_string_lossy().into_owned()),
            ShellRead::List=>crate::lyra::read::advisor_root_listing(&root),
            ShellRead::Cat(path)=>crate::lyra::read::advisor_literal_text(&root,&path),
        };
        return Some(match result{Ok(text)=>ToolOutcome{content:vec![json!({"type":"text","text":text})],
            details:Some(json!({"exitCode":0,"hostReadonly":true})),is_error:false},Err(x)=>text_outcome(x,true)});
    }}
    if let Some(path)=e.as_ref().and_then(|e|artifact(e,name,args)){
        let root=match selected_root(s){Ok(Some(root))=>root,Ok(None)=>return Some(text_outcome("当前工作区未获核实",true)),Err(x)=>return Some(text_outcome(x,true))};
        let result=args["content"].as_str().ok_or("报告正文不是字符串".to_string()).and_then(|text|crate::lyra::read::advisor_create_artifact(&root,&path,text));
        return Some(match result{Ok(())=>ToolOutcome{content:vec![json!({"type":"text","text":format!("已新建明确指定的非编码产物：{path}")})],
            details:Some(json!({"path":path,"hostNoncodingArtifact":true})),is_error:false},Err(x)=>text_outcome(x,true)});
    }
    None
}
pub(super) async fn scoped_read_args(root:Arc<AdvisorRoot>,args:&Value,ctf:bool)->ToolOutcome{
    let Some(path)=args["path"].as_str()else{return text_outcome("read 缺少 path",true);};
    let rel=match scoped_relative(&root,path,false){Ok(p)=>p,Err(x)=>return text_outcome(if x=="实际修改目标不属于明确选择的工作区"{"读取路径不属于当前已选工作区或已授权附件；请选择文件或附上资料。".into()}else{x},true)};
    let offset=args["offset"].as_u64().map(|v|v as usize);
    let limit=args["limit"].as_u64().map(|v|v as usize);
    let ranges=if ctf{match crate::lyra::tools::parse_ctf_read_ranges(args){Ok(v)=>v,Err(x)=>return text_outcome(x,true)}}else{None};
    let result=tokio::task::spawn_blocking(move||crate::lyra::read::advisor_read_tool(&root,&rel,offset,limit,ranges.as_deref())
        .map(|content|(content,rel))).await;
    match result{Ok(Ok((content,rel)))=>ToolOutcome{content,details:super::advisor_evidence::source_digest(&rel).map(|h|json!({"hostScopedReadSha256":h})),is_error:false},Ok(Err(e))=>text_outcome(e,true),Err(_)=>text_outcome("受限工作区读取线程异常",true)}
}
pub(super) fn attachment_read_paths(s:&Session)->Vec<String>{
    let materials=s.advisor_gate.0.lock().unwrap().human.as_ref().map(|h|h.materials.clone());
    let Some(materials)=materials else{return Vec::new();};
    let (blocks,_)=materials.available_blocks(s.history.items());
    blocks.into_iter().filter_map(super::super::attachments::capture_read_path).map(str::to_owned).collect()
}
pub(super) async fn scoped_read(s:&Session,name:&str,args:&Value)->Option<ToolOutcome>{
    if name!="read"{return None;}
    let selected=match selected_root(s){Ok(root)=>root,Err(x)=>return Some(text_outcome(x,true))};
    let materials=s.advisor_gate.0.lock().unwrap().human.as_ref().map(|h|h.materials.clone());
    if let Some(materials)=materials {
        let (blocks,_)=materials.available_blocks(s.history.items());
        if let Some(captured)=args["path"].as_str().and_then(|p|super::super::attachments::captured_text(&blocks,p)){
            let ranges=if s.ctf_enabled{match crate::lyra::tools::parse_ctf_read_ranges(args){
                Ok(v)=>v,Err(x)=>return Some(text_outcome(x,true))}}else{None};
            let result=captured.and_then(|(name,bytes)|crate::lyra::read::decode_captured_text(&name,bytes,
                args["offset"].as_u64().map(|v|v as usize),args["limit"].as_u64().map(|v|v as usize),ranges.as_deref()));
            return Some(match result{Ok(content)=>ToolOutcome{content,details:Some(json!({"hostAttachmentSnapshot":true})),is_error:false},
                Err(message)=>text_outcome(message,true)});
        }
    }
    match selected{Some(root)=>Some(scoped_read_args(root,args,s.ctf_enabled).await),None=>None}
}

pub(super) async fn scoped_mutation(s:&Session,name:&str,args:&Value)->Option<ToolOutcome>{
    if !matches!(name,"edit"|"write"){return None;}
    if !protected(s){return None;}
    let e=s.advisor_gate.snapshot();let current=Scope::of(s);
    if e.as_ref().is_some_and(|e|e.closed)||s.advisor_gate.0.lock().unwrap().human.as_ref().is_some_and(|h|h.closed){return Some(text_outcome("原事项已经结束，后台通知不能授权新的实际修改。",true));}
    if current.is_some()&&e.as_ref().map(|e|&e.scope)!=current.as_ref()||s.cancelled.load(Ordering::SeqCst)||!s.steer.lock().unwrap().is_empty(){return Some(text_outcome("修改前当前授权或用户要求已变化",true));}
    if s.read_only||s.shell.is_none()||s.advisor_gate.0.lock().unwrap().readonly(){return Some(text_outcome("当前为只读，不能修改工作区",true));}
    let root=match selected_root(s){Ok(Some(root))=>root,Ok(None)=>return Some(text_outcome("当前实际工作区未核实",true)),Err(x)=>return Some(text_outcome(x,true))};
    let rel=match args["path"].as_str().and_then(|p|effective_file(&root,p,name=="write")){
        Some(p)=>p,None=>return Some(text_outcome("实际修改路径未通过当前工作区无跟随校验",true))
    };
    let path=rel.clone();let args=args.clone();let edit=name=="edit";
    let r=tokio::task::spawn_blocking(move||{
        if edit{
            crate::lyra::edit::edit_verified(&root,&path,args["edits"].clone()).map(|v|ToolOutcome{
                content:vec![json!({"type":"text","text":v["message"].as_str().unwrap_or("编辑完成")})],
                details:v.get("details").cloned(),is_error:false
            })
        }else{
            let text=args["content"].as_str().unwrap_or_default();
            let changed=crate::lyra::read::advisor_path_missing(&root,&path)
                ||match crate::lyra::read::advisor_read_bytes(&root,&path,text.len().saturating_add(1) as u64){
                    Ok(bytes)=>bytes!=text.as_bytes(),Err(error)=>error=="实际文件超过有界读取范围"};
            crate::lyra::edit::write_verified(&root,&path,text.as_bytes(),true)?;
            let mut out=text_outcome(format!("已写入 {}（{} 字节）",path,text.len()),false);
            out.details=Some(json!({"hostChanged":changed}));Ok(out)
        }
    }).await;
    Some(match r{Ok(Ok(v))=>{
        if v.details.as_ref().is_some_and(|d|d["hostChanged"]==true)&&coding_effect_path(&rel){s.advisor_gate.concrete_effect(&[rel]);}
        v},Ok(Err(e))=>text_outcome(e,true),Err(_)=>text_outcome("真实工作区修改线程异常",true)})
}
fn manual_scope_role(scope:&Scope,args:&Value)->Result<Option<AdvisorRole>,String>{
    let worker=args.get("worker").or_else(||args.get("target")).and_then(Value::as_str).map(str::trim);
    if args.get("worker").and_then(Value::as_str).zip(args.get("target").and_then(Value::as_str)).is_some_and(|(a,b)|!a.trim().eq_ignore_ascii_case(b.trim())){return Err("目标角色参数冲突。".into());}
    match worker.map(str::to_ascii_lowercase).as_deref(){
        Some("planner"|"规划器") if scope.planner=>Ok(scope.planner_readonly.then_some(AdvisorRole::Planner)),
        Some("verifier"|"验证器") if scope.verifier=>Ok(scope.verifier_readonly.then_some(AdvisorRole::Verifier)),
        None if scope.planner&&!scope.verifier=>Ok(scope.planner_readonly.then_some(AdvisorRole::Planner)),
        None if scope.verifier&&!scope.planner=>Ok(scope.verifier_readonly.then_some(AdvisorRole::Verifier)),
        _=>Err("仅允许当前真实配置的规划或验证角色，不能指定其他模型/会话。".into())
    }
}
pub(super) fn manual_role(s:&Session,args:&Value)->Result<Option<AdvisorRole>,String>{
    if delegate_action(args)!="run"{return Ok(None);}
    let result=match Scope::of(s){Some(scope)=>manual_scope_role(&scope,args),None=>Ok(None)};
    // Recheck at the actual dispatch as well: a configuration change after
    // admission must not fall back to an ordinary (potentially writable) worker.
    let constrained={let i=s.advisor_gate.0.lock().unwrap();i.readonly()||i.restricted};
    if (constrained||pending_human_readonly(s))&&!matches!(result,Ok(Some(_))){
        return Err("用户当前明确要求不要修改；不能委派缺少真实只读保障的执行者。".into());
    }
    result
}
pub(super) async fn manual(s:&Session,role:AdvisorRole,args:&Value,progress:Option<&(dyn Fn(String)+Send+Sync)>)->ToolOutcome{
    let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel::<String>();
    let cb=progress.map(|_|Arc::new(move|v:String|{let _=tx.send(v);}) as Arc<dyn Fn(String)+Send+Sync>);
    let mut f=std::pin::pin!(perform(s,role,Some(args["prompt"].as_str().unwrap_or("")),cb));
    let mut open=progress.is_some();
    loop{tokio::select!{r=&mut f=>return r.outcome(),v=rx.recv(),if open=>match v{Some(v)=>{if let Some(cb)=progress{cb(v);}},None=>open=false}}}
}
pub(super) async fn auto(s:&mut Session,role:AdvisorRole,on_event:Sink<'_>)->Result<(),String>{
    auto_with_window(s,role,on_event,None).await
}
pub(super) async fn auto_with_window(s:&mut Session,role:AdvisorRole,on_event:Sink<'_>,window:Option<super::plan_read::Window>)->Result<(),String>{
    let id=format!("host-advisor-{}",uuid::Uuid::new_v4());
    let args=json!({"action":"run","worker":role_name(role),"hostStage":true});
    // The host really invokes this separately from provider tool calls. Keep
    // a matched, explicitly host-generated call and its actual terminal receipt
    // in the same canonical log, never a user/model claim of verification.
    s.history.record(json!({"role":"assistant","hostAdvisorStage":true,"content":[{"type":"toolCall","id":&id,"name":"nova_delegate","arguments":&args}],"stopReason":"toolUse","timestamp":super::now_ms()}));
    on_event(TurnEvent::ToolStart{id:id.clone(),name:"nova_delegate".into(),args});
    let (r,observation)=if window.is_some(){
        let (events,mut rx)=tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
        let tx=events.clone();
        let progress_id=id.clone();
        let cb=Arc::new(move|output:String|{let _=tx.send(TurnEvent::ToolProgress{id:progress_id.clone(),output});});
        let joined = {
            // A declared follow is work, not a speculative provider call.
            // Preserve its receipt even when the planner wins the race.
            let planner=perform(s,role,None,Some(cb));
            let read=super::plan_read::observe(s,window,&events);
            let mut both=Box::pin(async {tokio::join!(biased;planner,read)});
            loop {
                tokio::select! {
                    r=&mut both=>break r,
                    Some(event)=rx.recv()=>on_event(event),
                }
            }
        };
        while let Ok(event)=rx.try_recv(){on_event(event);}
        joined
    }else{
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel::<String>();
        let cb=Arc::new(move|v:String|{let _=tx.send(v);}) as Arc<dyn Fn(String)+Send+Sync>;
        let r={let mut f=std::pin::pin!(perform(s,role,None,Some(cb)));let mut open=true;
            loop{tokio::select!{r=&mut f=>break r,v=rx.recv(),if open=>match v{Some(v)=>on_event(TurnEvent::ToolProgress{id:id.clone(),output:v}),None=>open=false}}}};
        (r,None)
    };
    let mut receipt=super::finish(&id,"nova_delegate",r.outcome(),on_event);
    receipt["hostAdvisorStage"]=json!(true);s.history.record(receipt);persist(s);
    if let Some(observation)=observation { observation.record(s); }
    match r{
        PhaseResult::Pass(_)|PhaseResult::Partial(_)|PhaseResult::Failure(_)=>Ok(())
    }
}
#[cfg(test)]
pub(super) fn install_test_peer(s:&Session,url:String){assert!(url.starts_with("http://127.0.0.1:"));*s.advisor_gate.1.lock().unwrap()=Some(url);}
#[cfg(test)]
async fn test_peer(url:&str,l:&Lease,prompt:&str,media:&[crate::threads::PromptImage],cancel:Arc<std::sync::atomic::AtomicBool>)->Result<BoundAdvisorReceipt,String>{
    let client=reqwest::Client::builder().no_proxy().build().map_err(|e|e.to_string())?;
    let run=async{let v:Value=client.post(url).json(&json!({"thread":&l.episode.scope.thread,"revision":l.episode.scope.revision,
        "scope_stamp":&l.episode.scope.stamp,"role":l.role,"prompt":prompt,"media":media,"version":&l.version,"episode":&l.episode.id,"mutation":l.episode.mutation}))
        .send().await.map_err(|e|e.to_string())?.error_for_status().map_err(|e|e.to_string())?.json().await.map_err(|e|e.to_string())?;
        Ok(BoundAdvisorReceipt{display:None,role:serde_json::from_value(v["role"].clone()).map_err(|e|e.to_string())?,
            config_revision:v["revision"].as_u64().ok_or("fixture revision")?,
            commander_thread_id:v["thread"].as_str().ok_or("fixture thread")?.into(),scope_stamp:v["scope_stamp"].as_str().ok_or("fixture scope")?.into(),
            session_id:v["session_id"].as_str().ok_or("fixture session")?.into(),generation:v["generation"].as_u64().ok_or("fixture generation")?,
            status:serde_json::from_value(v["status"].clone()).map_err(|e|e.to_string())?,output:v["output"].as_str().ok_or("fixture output")?.into()})};
    tokio::select!{r=run=>r,_=crate::lyra::provider::wait_cancelled(&cancel)=>Err("fixture cancelled".into())}
}
