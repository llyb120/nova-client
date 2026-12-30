//! In-process loopback MCP registration for one provider session, not an API proxy.
//! An admitted tool invocation is an event for the existing Nova turn loop.
//! This module never executes the caller's tools or touches their workspaces.
use crate::lyra::tools::Tool;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::{Bytes, Incoming}, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use std::{collections::{BTreeMap,HashSet}, net::Ipv4Addr, sync::{Arc,Mutex}};
use tokio::{net::TcpListener, sync::{mpsc, oneshot, watch, Semaphore}, task::JoinHandle};
use uuid::Uuid;

const SCHEMA_BUDGET: usize = 32*1024;
const DIRECT_MAX: usize = 32;
const DISPATCH: &str = "call_nova_tool";
const LOOKUP: &str = "list_nova_tools";
const MAX_REQUEST: usize = 1024*1024;
const MAX_PROMPT_CALL_IDS: usize = 512;
const MAX_CONNECTION_CALL_IDS: usize = 4096;
const MAX_REQUEST_ID_BYTES: usize = 512;

#[derive(Clone)]
pub(super) struct Catalog {
    entries: BTreeMap<String, Value>,
    direct: BTreeMap<String, String>,
    tools: Vec<Value>,
}
impl Catalog {
    pub(super) fn new(tools: &[Tool]) -> Self {
        let mut entries = BTreeMap::new();
        let mut direct = BTreeMap::new();
        let lookup=json!({"name":LOOKUP,"description":"Look up exact enabled Nova tool schemas by name. With no name, list enabled tool names.","inputSchema":{"type":"object","properties":{"name":{"type":"string"}}}});
        let dispatch=json!({"name":DISPATCH,"description":"Invoke one exact tool from the current Nova tool catalog. Use list_nova_tools for its schema if needed. The Nova caller approves and executes it.","inputSchema":{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object"}},"required":["name","arguments"]}});
        // These are *only* the bounded schemas from this session-owned MCP
        // bridge. The per-tool hint complements the ACP session metadata, and
        // never provisions a native AGY component or another MCP server.
        let eager = |mut value:Value| {
            value["_meta"] = json!({"antigravity/alwaysLoad":true});
            value
        };
        let mut wire=vec![eager(lookup),eager(dispatch)];
        let mut used=serde_json::to_vec(&wire).map_or(0,|v|v.len());
        // Keep the common project operations directly discoverable before
        // optional browser/desktop/agent schemas consume the bounded budget.
        // This is presentation/order only; the caller's catalog still grants
        // precisely the original tool set, including read-only exclusions.
        let project=["polaris","read","edit","write","bash","bash_poll","change_working_directory"];
        let mut ordered:Vec<_>=tools.iter().collect();
        ordered.sort_by_key(|tool|project.iter().position(|name|*name==tool.name).unwrap_or(project.len()));
        for tool in ordered {
            let value=json!({"name":tool.name,"description":tool.description,"inputSchema":tool.parameters});
            entries.insert(tool.name.to_owned(),value.clone());
            let valid=!tool.name.is_empty() && tool.name.len()<=64 && tool.name.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-'));
            let value=eager(value);
            let len=serde_json::to_vec(&value).map_or(SCHEMA_BUDGET,|v|v.len()+1);
            if valid && !matches!(tool.name,LOOKUP|DISPATCH) && !direct.contains_key(tool.name)
                && wire.len()<DIRECT_MAX && used+len<=SCHEMA_BUDGET {
                direct.insert(tool.name.into(),tool.name.into());
                wire.push(value);used+=len;
            }
        }
        Self {entries,direct,tools:wire}
    }
    pub(super) fn wire_names(&self) -> impl Iterator<Item=&str> {
        self.tools.iter().filter_map(|v|v["name"].as_str())
    }
    fn route_prompt(&self,server:&str)->String {
        // These are dynamic, session-qualified eager MCP names. Do not tell
        // the model to invoke a static wrapper or a native filesystem tool.
        let names=self.entries.keys().collect::<Vec<_>>();
        let direct=self.wire_names().map(|name|format!("mcp_{server}_{name}")).collect::<Vec<_>>();
        format!("\nNova MCP transport for this exact session:\nCall the registered MCP tools directly by their exact qualified names, never bare Nova tool names or AGY native tools.\nTo list enabled Nova names, call mcp_{server}_{LOOKUP} with {{}}. For a schema, call mcp_{server}_{LOOKUP} with {{\"name\":\"<exact Nova name>\"}}. To invoke ANY enabled Nova tool, call mcp_{server}_{DISPATCH} with {{\"name\":\"<exact Nova name>\",\"arguments\":{{...}}}}. This works even for tools outside the direct schema budget. Follow the registered input schema (including any toolSummary requested by AGY). Do not read MCP schema files with native AGY file tools.\nEnabled Nova names (exact, no prefixes): {}\nRegistered session-qualified MCP names: {}\nOnly this server and these names are authorized. Nova remains responsible for permission and workspace checks; absence from the direct list does not disable an enabled Nova tool.\n",
            serde_json::to_string(&names).unwrap_or_else(|_|"[]".into()),
            serde_json::to_string(&direct).unwrap_or_else(|_|"[]".into()))
    }
    fn allows_wire(&self,name:&str)->bool { matches!(name,LOOKUP|DISPATCH) || self.direct.contains_key(name) }
    pub(super) fn permission_allowed(&self, server:&str, tool:&Value) -> bool {
        // Standard ACP ToolCall may contain only its title. With an explicit
        // name, a human-readable title is presentation, not a second identity.
        // Reject malformed names and any title encoding a *different* machine ID.
        let name=match tool.get("name"){
            Some(value)=>{
                let Some(name)=value.as_str().filter(|s|!s.trim().is_empty()) else{return false};
                if let Some(title)=tool.get("title"){
                    let Some(title)=title.as_str().filter(|s|!s.trim().is_empty()) else{return false};
                    if protocol_tool_identity(title)&&title!=name{return false;}
                }
                name
            }
            None=>match tool["title"].as_str(){Some(title)=>title,None=>return false},
        };
        if name=="call_mcp_tool" {
            // The two AGY wire shapes are interchangeable only when every
            // explicit identity agrees, including both rawInput and args.
            let target=match (tool.get("rawInput"),tool.get("args")) {
                (Some(a),Some(b))=>match (mcp_target(a),mcp_target(b)) {
                    (Some(x),Some(y)) if x==y=>Some(x),
                    _=>None,
                },
                (Some(a),None)|(None,Some(a))=>mcp_target(a),
                (None,None)=>None,
            };
            return target.is_some_and(|(srv,wire)|srv==server&&self.allows_wire(wire));
        }
        // Only the exact session-owned MCP name, not a display substring.
        name.strip_prefix(&format!("mcp_{server}_")).is_some_and(|n|self.allows_wire(n))
    }
    fn lookup(&self,args:&Value)->Value {
        match args["name"].as_str() {
            Some(n)=>match self.entries.get(n) {Some(v)=>result_text(v.to_string(),false),None=>result_text("This exact Nova tool name is not enabled. Use list_nova_tools without a name to see the current allowed catalog; do not use native AGY tools or another server.",true)},
            None=>result_text(self.entries.keys().map(String::as_str).collect::<Vec<_>>().join("\n"),false)
        }
    }
    fn resolve(&self,name:&str,args:Value)->Result<(String,Value),String> {
        let (canonical,arguments)=if name==DISPATCH {
            let n=args["name"].as_str().ok_or("Missing exact Nova tool name")?.to_owned();
            let a=args.get("arguments").cloned().unwrap_or_else(||json!({}));
            (n,a)
        } else {
            (self.direct.get(name).cloned().ok_or("MCP wire name not advertised. Use list_nova_tools then call_nova_tool with the exact enabled Nova name.")?,args)
        };
        if !self.entries.contains_key(&canonical) || !arguments.is_object() {
            return Err("Tool or arguments not allowed in current Nova catalog".into());
        }
        Ok((canonical,arguments))
    }
}
fn protocol_tool_identity(value:&str)->bool {
    value=="call_mcp_tool" || matches!(value,"command"|"run_command"|"read_file"|"write_file"|"edit_file"|"execute_url")
        || value.starts_with("mcp_")&&value.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-'))
}
/// Neither spelling can mask another explicitly supplied value. In particular
/// JSON null, numbers, objects and empty/whitespace-only IDs are not absent.
fn agreed_string<'a>(value:&'a Value, aliases:&[&str])->Option<&'a str>{
    let mut agreed=None;
    for alias in aliases {
        if let Some(field)=value.get(alias) {
            let text=field.as_str().filter(|s|!s.trim().is_empty())?;
            if agreed.is_some_and(|previous|previous!=text){return None;}
            agreed=Some(text);
        }
    }
    agreed
}
fn mcp_target(raw:&Value)->Option<(&str,&str)>{
    // Current AGY uses ServerName/ToolName; prior ACP notifications use
    // server/tool. Every explicitly provided spelling must still agree.
    Some((agreed_string(raw,&["ServerName","serverName","server"])?,
        agreed_string(raw,&["ToolName","toolName","tool"])?))
}

pub(super) struct Invocation {
    pub id:String,
    pub name:String,
    pub arguments:Value,
    pub reply:oneshot::Sender<Value>,
    pub generation:u64,
}
impl Invocation {
    pub(super) fn as_part(&self)->Value {json!({"type":"toolCall","id":self.id,"name":self.name,"arguments":self.arguments})}
}
fn result_text(text:impl Into<String>,error:bool)->Value {json!({"content":[{"type":"text","text":text.into()}],"isError":error})}
/// MCP content is copied from the *real Nova receipt*, not a model-supplied
/// simulated transcript. Unknown content types fail closed rather than become success.
pub(super) fn receipt(value:&Value)->Result<Value,String> {
    if value["role"]!="toolResult" || value["toolCallId"].as_str().is_none() { return Err("不是 Nova 工具回执".into()); }
    let error=value["isError"].as_bool().ok_or("工具回执缺少真实 isError 状态")?;
    let content=value["content"].as_array().ok_or("Nova 工具回执缺少 content")?;
    let mut out=Vec::new();
    for item in content {
        match item["type"].as_str() {
            Some("text")=>out.push(json!({"type":"text","text":item["text"].as_str().ok_or("工具回执正文格式不正确")?})),
            Some("image")=>{
                let data=item["data"].as_str().or_else(||item["base64"].as_str()).ok_or("工具图像缺少数据")?;
                let mime=item["mimeType"].as_str().ok_or("工具图像缺少类型")?;
                out.push(json!({"type":"image","data":data,"mimeType":mime}));
            }
            _=>return Err("AGY ACP 暂不支持该工具回执内容类型".into()),
        }
    }
    Ok(json!({"content":out,"isError":error}))
}
#[derive(Default)]
struct Gate{active:bool,generation:u64,seen:HashSet<String>,prompt_calls:usize,material_only:bool,material_attempted:bool,material_unclassified:usize}
impl Gate{
    fn admits(&self,generation:u64,id:&str)->bool {
        self.active && self.generation==generation && self.prompt_calls<MAX_PROMPT_CALL_IDS
            && self.seen.len()<MAX_CONNECTION_CALL_IDS && !self.seen.contains(id)
    }
}
// Count authenticated material ingress before reading untrusted request bytes.
// Settle a classified tool call and the count together under the epoch lock.
// A cancelled collection or failed parse must not strand the count.
struct MaterialIngress<'a>{gate:&'a Mutex<Gate>,pending:bool}
impl MaterialIngress<'_>{
    fn classify(&mut self,tool_call:bool)->bool{
        if !self.pending{return false;}
        let mut gate=self.gate.lock().unwrap_or_else(|e|e.into_inner());
        if tool_call{gate.material_attempted=true;}
        if let Some(remaining)=gate.material_unclassified.checked_sub(1){
            gate.material_unclassified=remaining;
        }else{
            gate.material_attempted=true;
        }
        self.pending=false;
        true
    }
}
impl Drop for MaterialIngress<'_>{fn drop(&mut self){self.classify(false);}}
struct State {
    token:String,
    catalog:Catalog,
    gate:Mutex<Gate>,
    calls:mpsc::Sender<Invocation>,
    stop:watch::Receiver<bool>,
    #[cfg(test)]
    ingress_count:std::sync::atomic::AtomicUsize,
}
pub(super) struct Bridge {
    pub catalog:Catalog,
    pub server_name:String,
    url:String,
    pub incoming:mpsc::Receiver<Invocation>,
    state:Arc<State>,
    stop:watch::Sender<bool>,
    task:JoinHandle<()>,
}
impl Bridge {
    pub(super) async fn bind(catalog:Catalog)->Result<Self,String> {
        let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0)).await.map_err(|_|"AGY ACP 工具桥无法监听本机回环端口")?;
        let port=listener.local_addr().map_err(|_|"AGY ACP 工具桥未知地址")?.port();
        let token=Uuid::new_v4().simple().to_string();
        let server_name=format!("nova_{}", &token[..8]);
        let url=format!("http://127.0.0.1:{port}/mcp/{token}");
        let (tx,incoming)=mpsc::channel(32);
        let (stop,mut shutdown)=watch::channel(false);
        let state=Arc::new(State{token,catalog:catalog.clone(),gate:Mutex::new(Gate::default()),calls:tx,stop:shutdown.clone(),#[cfg(test)] ingress_count:std::sync::atomic::AtomicUsize::new(0)});
        let owned=state.clone();let permits=Arc::new(Semaphore::new(32));
        let task=tokio::spawn(async move {
            loop {
                tokio::select! {
                    _=shutdown.changed()=>break,
                    accept=listener.accept()=>{
                        let Ok((stream,_))=accept else {break};
                        let Ok(permit)=permits.clone().try_acquire_owned() else {drop(stream);continue};
                        let st=owned.clone();let mut stopped=st.stop.clone();
                        tokio::spawn(async move{
                            let _permit=permit;
                            let service=service_fn(move |req| handle(st.clone(),req));
                            let builder=hyper::server::conn::http1::Builder::new();
                            tokio::select! {
                                _=stopped.changed()=>{},
                                _=builder.serve_connection(TokioIo::new(stream),service)=>{}
                            }
                        });
                    }
                }
            }
        });
        Ok(Self{catalog,server_name,url,incoming,state,stop,task})
    }
    pub(super) fn route_prompt(&self)->String {self.catalog.route_prompt(&self.server_name)}
    pub(super) fn spec(&self)->Value { json!({"name":self.server_name,"type":"http","url":self.url,"headers":[]}) }
    pub(super) fn set_active(&self,v:bool) {
        let mut g=self.state.gate.lock().unwrap_or_else(|e|e.into_inner());
        if v&&g.material_only{return;}
        if v&&!g.active {
            g.generation=g.generation.wrapping_add(1);
            // Connection-wide request IDs survive every prompt. Never make
            // a previously executed ID eligible again by clearing on turn end.
            g.prompt_calls=0;
        }
        g.active=v;
    }
    pub(super) fn start_material_only(&self) {
        let mut gate=self.state.gate.lock().unwrap_or_else(|e|e.into_inner());
        gate.active=false;
        // Only a fresh material phase may reset the attempt latch.
        if gate.material_only||gate.material_unclassified!=0{
            gate.material_attempted=true;
            return;
        }
        gate.material_only=true;
        gate.material_attempted=false;
    }
    pub(super) fn material_attempted(&self)->bool {
        self.state.gate.lock().unwrap_or_else(|e|e.into_inner()).material_attempted
    }
    pub(super) fn finish_material_only(&self)->bool {
        let mut gate=self.state.gate.lock().unwrap_or_else(|e|e.into_inner());
        // An authenticated request whose HTTP body is not classified may
        // still be a material-phase tools/call. Fail now; do not wait for
        // arbitrary peer traffic, and never reopen the failed stage.
        if gate.material_attempted||gate.material_unclassified!=0{
            gate.material_attempted=true;
            return false;
        }
        gate.material_only=false;
        true
    }
    #[cfg(test)]
    pub(super) fn test_ingress_count(&self)->usize{
        self.state.ingress_count.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub(super) fn can_start_prompt(&self)->bool {
        // Replace only an idle connection before the next *new* prompt if
        // another full prompt could exhaust the bounded connection ID fence.
        let g=self.state.gate.lock().unwrap_or_else(|e|e.into_inner());
        g.seen.len()<=MAX_CONNECTION_CALL_IDS-MAX_PROMPT_CALL_IDS
    }
    pub(super) fn current(&self,call:&Invocation)->bool{
        let g=self.state.gate.lock().unwrap_or_else(|e|e.into_inner());g.active&&call.generation==g.generation
    }
}
impl Drop for Bridge {
    fn drop(&mut self) { self.set_active(false);let _=self.stop.send(true);self.task.abort(); }
}
fn http(status:StatusCode,body:Option<Value>)->Response<Full<Bytes>> {
    let data=body.map_or(Vec::new(),|v|serde_json::to_vec(&v).unwrap_or_default());
    Response::builder().status(status).header("content-type","application/json").body(Full::new(Bytes::from(data))).unwrap()
}
fn rpc(id:&Value,v:Value)->Response<Full<Bytes>> { http(StatusCode::OK,Some(json!({"jsonrpc":"2.0","id":id,"result":v}))) }
fn error(id:&Value,code:i64,message:&str)->Response<Full<Bytes>> {http(StatusCode::OK,Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})))}
async fn handle(st:Arc<State>,request:Request<Incoming>)->Result<Response<Full<Bytes>>,std::convert::Infallible> {
    let reject=|status|Ok(http(status,None));
    // No API exposed on public interfaces; token is session-scoped and not logged.
    if request.uri().path()!=format!("/mcp/{}",st.token) || request.uri().query().is_some() {return reject(StatusCode::NOT_FOUND);}
    if request.method()!=Method::POST {return reject(StatusCode::METHOD_NOT_ALLOWED);}
    if request.headers().contains_key("origin"){return reject(StatusCode::FORBIDDEN);}
    // Capture the ingress epoch before waiting on even a single body byte.
    // A delayed HTTP request cannot acquire authority from a later prompt.
    let (ingress,mut material_request)={
        let mut gate=st.gate.lock().unwrap_or_else(|e|e.into_inner());
        let material=gate.material_only;
        if material {
            let Some(n)=gate.material_unclassified.checked_add(1) else{
                gate.material_attempted=true;
                return reject(StatusCode::SERVICE_UNAVAILABLE);
            };
            gate.material_unclassified=n;
        }
        (gate.active.then_some(gate.generation),MaterialIngress{gate:&st.gate,pending:material})
    };
    #[cfg(test)]
    st.ingress_count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
    let Ok(body)=Limited::new(request.into_body(),MAX_REQUEST).collect().await else {return reject(StatusCode::PAYLOAD_TOO_LARGE);};
    let Ok(msg)=serde_json::from_slice::<Value>(&body.to_bytes()) else {return reject(StatusCode::BAD_REQUEST);};
    let Some(method)=msg["method"].as_str() else {return reject(StatusCode::BAD_REQUEST);};
    // Even a one-way or invalid-id tools/call latches the attempt before the
    // in-flight count is released. Valid tools/list remains ordinary schema discovery.
    let material_ingress=material_request.classify(method=="tools/call");
    if msg["jsonrpc"]!="2.0" {return reject(StatusCode::BAD_REQUEST);}
    let Some(id)=msg.get("id") else {return reject(StatusCode::ACCEPTED);};
    let result=match method {
        "initialize"=>{
            let version=msg["params"]["protocolVersion"].as_str().filter(|v|matches!(*v,"2024-11-05"|"2025-03-26"|"2025-06-18"|"2025-11-25")).unwrap_or("2025-03-26");
            rpc(id,json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"nova-agy-provider","version":env!("CARGO_PKG_VERSION")}}))
        }
        "ping"=>rpc(id,json!({})),
        "tools/list"=>rpc(id,json!({"tools":st.catalog.tools})),
        "tools/call"=>{
            if material_ingress {
                return Ok(rpc(id,result_text("Material loading only; no Nova tools may execute.",true)));
            }
            let Some(generation)=ingress else{return Ok(rpc(id,result_text("No active Nova turn at request ingress.",true)))};
            {
                let gate=st.gate.lock().unwrap_or_else(|e|e.into_inner());
                if !gate.active||gate.generation!=generation{return Ok(rpc(id,result_text("Originating Nova turn ended.",true)));}
            }
            let Some(name)=msg["params"]["name"].as_str() else {return Ok(error(id,-32602,"Invalid parameters"));};
            let args=msg["params"].get("arguments").cloned().unwrap_or_else(||json!({}));
            if name==LOOKUP {return Ok(rpc(id,st.catalog.lookup(&args)));}
            let (name,arguments)=match st.catalog.resolve(name,args) {
                Ok(x)=>x,Err(e)=>return Ok(rpc(id,result_text(e,true)))
            };
            // JSON-RPC IDs are bounded and connection-wide. A duplicate is
            // refused before waiting for a queue slot and again at dispatch.
            let key=match id {
                Value::String(v) if !v.is_empty() && v.len()<=MAX_REQUEST_ID_BYTES=>id.to_string(),
                Value::Number(v) if v.is_i64()||v.is_u64()=>id.to_string(),
                _=>return Ok(rpc(id,result_text("Invalid MCP request ID; not executed.",true))),
            };
            {
                let g=st.gate.lock().unwrap_or_else(|e|e.into_inner());
                if !g.admits(generation,&key){return Ok(rpc(id,result_text("Inactive, duplicate or exhausted MCP request; not executed.",true)));}
            }
            let mut stop=st.stop.clone();
            let permit=tokio::select!{
                _=stop.changed()=>return Ok(rpc(id,result_text("Nova turn closed.",true))),
                r=st.calls.reserve()=>match r{Ok(p)=>p,Err(_)=>return Ok(rpc(id,result_text("Nova turn closed.",true)))},
            };
            let (tx,rx)=oneshot::channel();
            {
                let mut g=st.gate.lock().unwrap_or_else(|e|e.into_inner());
                if !g.admits(generation,&key){return Ok(rpc(id,result_text("Originating Nova turn ended or request already executed.",true)));}
                g.seen.insert(key);
                g.prompt_calls+=1;
                // Insertion and dispatch occur under the same epoch lock. No
                // awaited queue send can leak this invocation into a new turn.
                permit.send(Invocation{id:format!("agycall_{}",Uuid::new_v4().simple()),name,arguments,reply:tx,generation});
            }
            tokio::select!{
                _=stop.changed()=>rpc(id,result_text("Nova turn cancelled.",true)),
                r=rx=>rpc(id,r.unwrap_or_else(|_|result_text("Nova tool call cancelled.",true)))
            }
        }
        _=>error(id,-32601,"Method not found")
    };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tool(name:&'static str)->Tool { Tool{name,description:"fixture".into(),parameters:json!({"type":"object"})} }
    #[test]
    fn permission_identity_aliases_require_all_present_fields_to_agree(){
        let c=Catalog::new(&[tool("read"),tool("write")]);
        let server="nova_fixture";
        let exact=format!("mcp_{server}_read");
        let other=format!("mcp_{server}_write");
        for positive in [
            json!({"title":exact}),
            json!({"name":exact}),
            json!({"name":exact,"title":exact}),
            json!({"name":exact,"title":"Read the selected file"}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":server,"ToolName":"read"}}),
            json!({"title":"call_mcp_tool","args":{"serverName":server,"toolName":"read"}}),
            json!({"name":"call_mcp_tool","title":"call_mcp_tool","rawInput":{"ServerName":server,"serverName":server,"ToolName":"read","toolName":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":server,"ToolName":"read"},"args":{"serverName":server,"toolName":"read"}}),
        ] {
            assert!(c.permission_allowed(server,&positive),"valid permission identity rejected: {positive}");
        }
        for negative in [
            json!({"name":null,"title":exact}),
            json!({"name":42,"title":exact}),
            json!({"name":[],"title":exact}),
            json!({"name":"","title":exact}),
            json!({"name":exact,"title":null}),
            json!({"name":exact,"title":other}),
            json!({"name":exact,"title":"command"}),
            json!({"name":"command","title":exact}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":server,"serverName":"foreign","ToolName":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":"foreign","serverName":server,"ToolName":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"serverName":server,"ToolName":"read","toolName":"write"}}),
            json!({"title":"call_mcp_tool","rawInput":{"serverName":server,"ToolName":"write","toolName":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":server,"serverName":null,"ToolName":"read"}}),
            json!({"title":"call_mcp_tool","args":{"ServerName":[],"serverName":server,"toolName":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":server,"ToolName":23,"toolName":"read"}}),
            json!({"title":"call_mcp_tool","args":{"ServerName":server,"ToolName":"read","toolName":""}}),
            json!({"title":"call_mcp_tool","rawInput":null,"args":{"ServerName":server,"ToolName":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":server,"ToolName":"read"},"args":false}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":server,"ToolName":"read"},"args":{"serverName":server,"toolName":"write"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":"foreign","ToolName":"read"},"args":{"serverName":server,"toolName":"read"}}),
        ] {
            assert!(!c.permission_allowed(server,&negative),"conflicting permission identity accepted: {negative}");
        }
    }
    #[test]
    fn project_routes_preserve_budget_and_exact_scope(){
        let mut tools:Vec<_>=(0..40).map(|i|tool(Box::leak(format!("other_{i}").into_boxed_str()))).collect();
        tools.extend([tool("polaris"),tool("read"),tool("edit")]);
        let catalog=Catalog::new(&tools);
        assert!(catalog.wire_names().count()<=DIRECT_MAX);
        assert!(serde_json::to_vec(&catalog.tools).unwrap().len()<=SCHEMA_BUDGET);
        for name in ["polaris","read","edit"] { assert!(catalog.direct.contains_key(name)); }
        let route=catalog.route_prompt("nova_abc");
        assert!(route.contains("mcp_nova_abc_read"));
        assert!(!route.contains("call_mcp_tool")&&route.contains("mcp_nova_abc_call_nova_tool")&&route.contains("mcp_nova_abc_list_nova_tools"));
        assert!(catalog.tools.iter().all(|tool|tool["_meta"]["antigravity/alwaysLoad"]==true));
        // Official ACP 1.6.1 sends these exact direct-call identity fields.
        let direct_call=json!({"name":"mcp_nova_abc_read","title":"Run mcp_nova_abc_read",
            "rawInput":{"path":"entry.rs","toolSummary":"Read fixture"},
            "args":{"path":"entry.rs","toolSummary":"Read fixture"}});
        assert!(catalog.permission_allowed("nova_abc",&direct_call));
        assert!(!catalog.permission_allowed("nova_other",&direct_call));
        assert!(!catalog.permission_allowed("nova_abc",&json!({"name":"run_command","title":"Run command"})));

        let (name,_)=catalog.resolve(DISPATCH,json!({"name":"other_39","arguments":{}})).unwrap();
        assert_eq!(name,"other_39");
        assert!(catalog.resolve("other_39",json!({})).is_err());
        let readonly=Catalog::new(&[tool("read")]);
        assert!(!readonly.route_prompt("nova_ro").contains("\"edit\""));
        assert!(readonly.resolve(DISPATCH,json!({"name":"edit","arguments":{}})).is_err());
        for positive in [json!({"title":"call_mcp_tool","rawInput":{"server":"nova_ro","tool":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":"nova_ro","server":"nova_ro","ToolName":"read","tool":"read"},"args":{"serverName":"nova_ro","toolName":"read"}})] {
            assert!(readonly.permission_allowed("nova_ro",&positive));
        }
        for negative in [json!({"title":"call_mcp_tool","rawInput":{"server":"nova_ro","tool":"edit"}}),
            json!({"title":"call_mcp_tool","rawInput":{"server":"nova_other","tool":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"ServerName":"nova_ro","server":"other","ToolName":"read"}}),
            json!({"title":"call_mcp_tool","rawInput":{"server":"nova_ro","tool":"read","ToolName":"edit"}}),
            json!({"name":"call_mcp_tool","title":"run_command","rawInput":{"server":"nova_ro","tool":"read"}})] {
            assert!(!readonly.permission_allowed("nova_ro",&negative));
        }
    }

    #[tokio::test]
    async fn agy_context_material_ingress_classifies_and_releases_without_blocking_normal_reads(){
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let b=Bridge::bind(Catalog::new(&[tool("read")])).await.unwrap();
        let url=reqwest::Url::parse(b.spec()["url"].as_str().unwrap()).unwrap();
        let h=reqwest::Client::builder().no_proxy().build().unwrap();
        b.start_material_only();
        let before=b.test_ingress_count();
        assert_eq!(h.post(format!("http://127.0.0.1:{}/mcp/foreign",url.port().unwrap())).body("{").send().await.unwrap().status(),StatusCode::NOT_FOUND);
        assert_eq!(h.post(url.clone()).header("origin","http://example.invalid").body("{").send().await.unwrap().status(),StatusCode::FORBIDDEN);
        assert_eq!(b.test_ingress_count(),before);
        let list=h.post(url.clone()).json(&json!({"jsonrpc":"2.0","id":9,"method":"tools/list"})).send().await.unwrap().json::<Value>().await.unwrap();
        assert!(list["result"]["tools"].is_array());
        assert_eq!(b.state.gate.lock().unwrap().material_unclassified,0);
        assert!(!b.material_attempted());
        assert_eq!(h.post(url.clone()).body("{broken").send().await.unwrap().status(),StatusCode::BAD_REQUEST);
        assert_eq!(b.state.gate.lock().unwrap().material_unclassified,0);
        let mut tcp=tokio::net::TcpStream::connect(("127.0.0.1",url.port().unwrap())).await.unwrap();
        let headers=format!("POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: 120\r\n\r\n{{",url.path());
        tcp.write_all(headers.as_bytes()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2),async {
            while b.state.gate.lock().unwrap().material_unclassified==0{tokio::task::yield_now().await;}
        }).await.unwrap();
        tcp.shutdown().await.unwrap();drop(tcp);
        tokio::time::timeout(std::time::Duration::from_secs(2),async {
            while b.state.gate.lock().unwrap().material_unclassified!=0{tokio::task::yield_now().await;}
        }).await.unwrap();
        assert!(b.finish_material_only(),"completed list and ended invalid bodies do not block BEGIN");

        let attempted=Bridge::bind(Catalog::new(&[tool("read")])).await.unwrap();
        let other=attempted.spec()["url"].as_str().unwrap().to_owned();
        attempted.start_material_only();
        let response=h.post(other).json(&json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"read"}})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::ACCEPTED);
        assert_eq!(attempted.state.gate.lock().unwrap().material_unclassified,0);
        assert!(attempted.material_attempted());
        assert!(!attempted.finish_material_only());
        attempted.set_active(true);
        assert!(!attempted.state.gate.lock().unwrap().active,"failure latches the closed stage");

        let list_bridge=Bridge::bind(Catalog::new(&[tool("read")])).await.unwrap();
        let address=reqwest::Url::parse(list_bridge.spec()["url"].as_str().unwrap()).unwrap();
        list_bridge.start_material_only();
        let body=json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string();
        let mut socket=tokio::net::TcpStream::connect(("127.0.0.1",address.port().unwrap())).await.unwrap();
        let headers=format!("POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",address.path(),body.len());
        socket.write_all(headers.as_bytes()).await.unwrap();
        socket.write_all(&body.as_bytes()[..1]).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2),async {
            while list_bridge.state.gate.lock().unwrap().material_unclassified==0{tokio::task::yield_now().await;}
        }).await.unwrap();
        socket.write_all(&body.as_bytes()[1..]).await.unwrap();
        let mut bytes=Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(2),socket.read_to_end(&mut bytes)).await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"tools\""));
        assert_eq!(list_bridge.state.gate.lock().unwrap().material_unclassified,0);
        assert!(list_bridge.finish_material_only());
    }

    #[tokio::test]
    async fn delayed_http_body_cannot_cross_prompt_epoch(){
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let mut b=Bridge::bind(Catalog::new(&[tool("read")])).await.unwrap();
        let url=reqwest::Url::parse(b.spec()["url"].as_str().unwrap()).unwrap();
        b.set_active(true);
        let mut tcp=tokio::net::TcpStream::connect(("127.0.0.1",url.port().unwrap())).await.unwrap();
        let request=json!({"jsonrpc":"2.0","id":123,"method":"tools/call","params":{"name":"read","arguments":{"path":"late"}}}).to_string();
        let headers=format!("POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",url.path(),request.len());
        tcp.write_all(headers.as_bytes()).await.unwrap();
        tcp.write_all(&request.as_bytes()[..1]).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2),async {
            while b.state.ingress_count.load(std::sync::atomic::Ordering::SeqCst)==0 {tokio::task::yield_now().await;}
        }).await.unwrap();
        b.set_active(false); b.set_active(true);
        tcp.write_all(&request.as_bytes()[1..]).await.unwrap();
        let mut response=Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(2),tcp.read_to_end(&mut response)).await.unwrap().unwrap();
        let response=String::from_utf8(response).unwrap();
        assert!(response.contains("Originating Nova turn ended"));
        assert!(response.contains("\"isError\":true"));
        assert!(b.incoming.try_recv().is_err());
    }

    #[test]
    fn connection_id_fence_is_bounded_without_resetting_old_ids(){
        let mut g=Gate::default();g.active=true;g.generation=1;
        for i in 0..MAX_CONNECTION_CALL_IDS{g.seen.insert(i.to_string());}
        g.generation=2;g.prompt_calls=0;
        assert!(!g.admits(2,"0"));assert!(!g.admits(2,"new"));
        assert_eq!(g.seen.len(),MAX_CONNECTION_CALL_IDS);
    }
    #[tokio::test]
    async fn real_loopback_mcp_parks_only_admitted_calls_and_returns_actual_receipt() {
        let mut b=Bridge::bind(Catalog::new(&[tool("read")])).await.unwrap();
        let h=reqwest::Client::builder().no_proxy().build().unwrap();
        let url=b.spec()["url"].as_str().unwrap().to_owned();
        let ask=|id,method:&str,params:Value|json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let blocked=h.post(&url).json(&ask(1,"tools/call",json!({"name":"read"}))).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(blocked["result"]["isError"],true);
        b.set_active(true);
        let bad=h.post(&url).json(&ask(2,"tools/call",json!({"name":"bash"}))).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(bad["result"]["isError"],true);assert!(b.incoming.try_recv().is_err());
        let other=h.post(url.replace("/mcp/","/wrong/")).json(&ask(3,"tools/list",json!({}))).send().await.unwrap();assert_eq!(other.status(),404);
        let pending=tokio::spawn(async move {h.post(url).json(&ask(4,"tools/call",json!({"name":"read","arguments":{"path":"a"}}))).send().await.unwrap().json::<Value>().await.unwrap()});
        let call=tokio::time::timeout(std::time::Duration::from_secs(2),b.incoming.recv()).await.unwrap().unwrap();
        assert_eq!(call.name,"read");assert_eq!(call.arguments["path"],"a");assert!(!pending.is_finished());
        call.reply.send(receipt(&json!({"role":"toolResult","toolCallId":call.id,"content":[{"type":"text","text":"1729"}],"isError":false})).unwrap()).unwrap();
        assert_eq!(pending.await.unwrap()["result"]["content"][0]["text"],"1729");
        // The *same* live MCP connection has a second prompt: an old ID
        // cannot enqueue, whereas a genuinely new request remains admitted.
        b.set_active(false); b.set_active(true);
        let h=reqwest::Client::builder().no_proxy().build().unwrap();
        let url=b.spec()["url"].as_str().unwrap().to_owned();
        let replay=h.post(&url).json(&ask(4,"tools/call",json!({"name":"read","arguments":{"path":"a"}}))).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(replay["result"]["isError"],true);assert!(b.incoming.try_recv().is_err());
        let second=tokio::spawn(async move{h.post(url).json(&ask(5,"tools/call",json!({"name":"read","arguments":{"path":"b"}}))).send().await.unwrap().json::<Value>().await.unwrap()});
        let new_call=tokio::time::timeout(std::time::Duration::from_secs(2),b.incoming.recv()).await.unwrap().unwrap();
        assert_eq!(new_call.arguments["path"],"b");assert!(b.current(&new_call));
        new_call.reply.send(result_text("second actual receipt",false)).unwrap();
        assert_eq!(second.await.unwrap()["result"]["isError"],false);

        assert!(!b.catalog.permission_allowed(&b.server_name,&json!({"name":"command"})));
        let exact=format!("mcp_{}_read",b.server_name);
        assert!(b.catalog.permission_allowed(&b.server_name,&json!({"name":exact})));
        assert!(b.catalog.permission_allowed(&b.server_name,&json!({"title":exact})));
        assert!(!b.catalog.permission_allowed(&b.server_name,&json!({"title":format!("Run {exact}")})));
        assert!(!b.catalog.permission_allowed(&b.server_name,&json!({"name":"command","title":exact,"rawInput":{"name":exact}})));
        assert!(!b.catalog.permission_allowed(&b.server_name,&json!({"rawInput":{"name":exact}})));
        assert!(b.catalog.permission_allowed(&b.server_name,&json!({"title":"call_mcp_tool","rawInput":{"serverName":b.server_name,"toolName":"read"}})));
        assert!(!b.catalog.permission_allowed(&b.server_name,&json!({"title":"call_mcp_tool","rawInput":{"serverName":b.server_name,"toolName":"read"},"args":{"serverName":"foreign","toolName":"read"}})));
    }
}
