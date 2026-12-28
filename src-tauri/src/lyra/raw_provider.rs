//! Short-lived, optically exact provider *response bodies*, never requests.
//! Bounded producer; only the background writer performs disk I/O. The
//! normal history/export never includes this private diagnostic directory.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap, fs::{self, File, OpenOptions}, io::{self, Read, Write},
    path::{Path, PathBuf}, sync::{atomic::{AtomicU64, AtomicUsize, Ordering}, mpsc, Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RESPONSE_MAX: usize = 1024 * 1024;
const STORE_MAX: u64 = 64 * 1024 * 1024;
const SESSION_MAX: u64 = 8 * 1024 * 1024;
const RECORD_MAX: u64 = 2 * 1024 * 1024;
const ENTRY_MAX: usize = 256;
const SESSION_ENTRIES: usize = 32;
const INFLIGHT_MAX: usize = 8;
const SESSION_INFLIGHT: usize = 2;
const TTL_MS: u64 = 24 * 60 * 60 * 1000;
const CLEAN_INTERVAL: Duration = Duration::from_secs(60);

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
fn safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.contains("://")
      && s.bytes().all(|x| x.is_ascii_alphanumeric() || b"_.-/:".contains(&x))
}
fn is_uuid(s: &str) -> bool { uuid::Uuid::parse_str(s).is_ok_and(|u| u.to_string() == s) }
fn private_name() -> String { uuid::Uuid::new_v4().to_string() }

pub(crate) struct TurnScope { id: String, ordinal: AtomicU64 }
impl TurnScope {
    pub(crate) fn new() -> Self { Self { id: private_name(), ordinal: AtomicU64::new(0) } }
}
tokio::task_local! { pub(crate) static TURN: TurnScope; }

#[derive(Default)]
struct Counters {
    busy: AtomicU64, dropped: AtomicU64, failed: AtomicU64, sensitive: AtomicU64,
}
impl Counters {
    fn snapshot(&self) -> Loss {
        Loss { busy: self.busy.load(Ordering::Relaxed), dropped: self.dropped.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed), sensitive: self.sensitive.load(Ordering::Relaxed) }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all="camelCase")]
struct Loss { busy:u64, dropped:u64, failed:u64, sensitive:u64 }
#[derive(Default)]
struct Budget {
    global: Arc<AtomicUsize>, sessions: Mutex<HashMap<String, Arc<AtomicUsize>>>,
}
struct Permit { global: Arc<AtomicUsize>, session: Arc<AtomicUsize> }
impl Drop for Permit {
    fn drop(&mut self) { self.global.fetch_sub(1, Ordering::Relaxed); self.session.fetch_sub(1, Ordering::Relaxed); }
}
impl Budget {
    fn try_permit(&self, session: &str) -> Option<Permit> {
        let mut map = self.sessions.try_lock().ok()?;
        map.retain(|_, v| v.load(Ordering::Relaxed) > 0);
        if self.global.load(Ordering::Relaxed) >= INFLIGHT_MAX {return None;}
        let count = map.entry(session.into()).or_default().clone();
        if count.load(Ordering::Relaxed) >= SESSION_INFLIGHT { return None; }
        self.global.fetch_add(1, Ordering::Relaxed);
        count.fetch_add(1, Ordering::Relaxed);
        Some(Permit { global:self.global.clone(), session:count })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
struct Metadata {
    request_id:String, session_id:String, turn_id:String, attempt:u64,
    provider:String, model:String, api:String, response_kind:String, http_status:u16,
    started_at_ms:u64, finished_at_ms:u64, observed_bytes:u64, stored_bytes:u64,
    protocol_terminal:bool, #[serde(default)] provider_finish_candidate_seen:bool,
    transport_eof:bool, overflow:bool, outcome:String,
    provider_finish_reason:Option<String>, stop_reason:Option<String>, text_parts:Option<u64>, thinking_parts:Option<u64>, formal_tools:Option<u64>,
    source_sha256:Option<String>, raw_state:String, loss:Loss,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
struct DiskRecord { meta:Metadata, raw_base64:Option<String> }

// Known credential values are ephemeral only, used to reject the entire exact
// raw body if it echoes them. They are never serialized or logged.
struct Record { meta:Metadata, raw:Vec<u8>, known_secrets:Vec<Vec<u8>>, _permit:Permit }
struct Pipe {
    tx:mpsc::SyncSender<Record>, budget:Budget, counters:Arc<Counters>,
    sessions_root:PathBuf,
}
static PIPE:OnceLock<Arc<Pipe>> = OnceLock::new();

pub(crate) fn start(nova_root:&Path) {
    // Nonblocking start; startup/TTL pruning occurs only in writer.
    PIPE.get_or_init(|| {
        let data=nova_root.join("alkaid");
        Pipe::spawn(data.join("provider-raw-v1"),data.join("sessions"))
    });
}
impl Pipe {
    fn spawn(root:PathBuf,sessions_root:PathBuf) -> Arc<Self> {
        let (tx,rx)=mpsc::sync_channel(INFLIGHT_MAX);
        let counters=Arc::new(Counters::default());
        let wr=root.clone(); let wc=counters.clone();
        let _=std::thread::Builder::new().name("nova-provider-raw-writer".into())
            .spawn(move|| writer_loop(wr,rx,wc));
        Arc::new(Self{tx,budget:Budget::default(),counters,sessions_root})
    }
    fn begin(self:&Arc<Self>,session_id:&str,turn_id:String,attempt:u64,
        provider:&str,model:&str,api:&str,kind:&str,status:u16,secrets:Vec<Vec<u8>>) -> Capture {
        let oversized=secrets.len()>32 || secrets.iter().any(|s|s.len()>8192);
        if ![provider,model,api,kind].iter().all(|s|safe_id(s)&&!secret_like(s.as_bytes(),&[])) {
            self.counters.dropped.fetch_add(1,Ordering::Relaxed);return Capture::disabled();
        }
        // Provider/model IDs are configurable strings, not inherently safe.
        // On an incomplete screen or an echoed credential, preserve only
        // correlation and standardized protocol kind, never the unsafe ID/body.
        // These are complete configured identifiers, not truncated stream
        // fragments. A shared prefix (e.g. provider "fixture" and key
        // "fixture-key") is not an echoed credential; a full match still
        // redacts the identifier and drops the entire response body.
        let sensitive_metadata=oversized || [provider,model,api].iter().any(|s|known_secret_match(s.as_bytes(),&secrets,false));
        if sensitive_metadata {self.counters.sensitive.fetch_add(1,Ordering::Relaxed);}
        let Some(permit)=self.budget.try_permit(session_id) else {
            self.counters.busy.fetch_add(1,Ordering::Relaxed);return Capture::disabled();
        };
        let meta=Metadata {
            request_id:private_name(),session_id:session_id.into(),turn_id,attempt,
            provider:if sensitive_metadata{"redacted"}else{provider}.into(),
            model:if sensitive_metadata{"redacted"}else{model}.into(),
            api:if sensitive_metadata{"redacted"}else{api}.into(),response_kind:kind.into(),http_status:status,
            started_at_ms:now(),finished_at_ms:0,observed_bytes:0,stored_bytes:0,protocol_terminal:false,
            provider_finish_candidate_seen:false,transport_eof:false,overflow:false,
            outcome:"parser_or_transport_incomplete".into(),provider_finish_reason:None,stop_reason:None,
            text_parts:None,thinking_parts:None,formal_tools:None,source_sha256:None,
            raw_state:if oversized{"credential_screen_unavailable"}else if sensitive_metadata{"credential_like_metadata_discarded"}else{"captured"}.into(),loss:Loss::default(),
        };
        Capture{pipe:Some(self.clone()),record:Some(Record{meta,raw:Vec::new(),
            known_secrets:if sensitive_metadata {Vec::new()}else{secrets},_permit:permit})}
    }
}

pub(super) struct Capture { pipe:Option<Arc<Pipe>>, record:Option<Record> }
impl Capture {
    pub(super) fn disabled() -> Self { Self {pipe:None,record:None} }
    #[cfg(test)]
    pub(super) fn fixture(root:&Path)->(Self,String){Self::fixture_status(root,"fixture",200)}
    #[cfg(test)]
    pub(super) fn fixture_status(root:&Path,kind:&str,status:u16)->(Self,String){
        Self::fixture_secrets(root,kind,status,Vec::new())
    }
    #[cfg(test)]
    pub(super) fn fixture_secrets(root:&Path,kind:&str,status:u16,secrets:Vec<Vec<u8>>)->(Self,String){
        let pipe=Pipe::spawn(root.join("alkaid/provider-raw-v1"),root.join("alkaid/sessions"));
        let c=pipe.begin("lyra-raw-fixture",private_name(),1,"fixture","fixture-model","openai-responses",kind,status,secrets);
        let id=c.record.as_ref().unwrap().meta.request_id.clone();(c,id)
    }
    #[cfg(test)]
    pub(super) fn fixture_stalled(root:&Path)->(Self,String,WriterLatch){
        let (tx,rx)=mpsc::sync_channel(INFLIGHT_MAX);
        let (release,wait)=mpsc::channel();
        let counters=Arc::new(Counters::default());let wc=counters.clone();
        let wr=root.join("alkaid/provider-raw-v1");
        let thread=std::thread::spawn(move||{let _=wait.recv();writer_loop(wr,rx,wc);});
        let pipe=Arc::new(Pipe{tx,budget:Budget::default(),counters,sessions_root:root.join("alkaid/sessions")});
        let c=pipe.begin("lyra-raw-fixture",private_name(),1,"fixture","fixture-model","openai-responses","fixture",200,Vec::new());
        let id=c.record.as_ref().unwrap().meta.request_id.clone();
        (c,id,WriterLatch{release:Some(release),pipe:Some(pipe),thread:Some(thread)})
    }
    /// Only sessions that already belong to the currently selected local Nova
    /// data root. Borrowed quota / agent roots do not leak into this store.
    pub(super) fn begin(model:&super::config::ResolvedModel,key:&str,session:Option<&str>,kind:&str,status:u16) -> Self {
        let Some(session)=session.filter(|s|crate::valid_lyra_session_id(s)) else{return Self::disabled();};
        let Some(pipe)=PIPE.get() else{return Self::disabled();};
        let owned=crate::session_diagnostics::SESSION.try_with(|scope|scope.as_ref()
            .is_some_and(|(root,id)|root==&pipe.sessions_root && id==session)).unwrap_or(false);
        if !owned{return Self::disabled();}
        let Ok((turn,attempt))=TURN.try_with(|t|(t.id.clone(),t.ordinal.fetch_add(1,Ordering::Relaxed)+1)) else{return Self::disabled();};
        // Screen every configured custom header (unknown credential names
        // are common), individual cookie values and the authorization token,
        // without retaining the request, header names, URL or credential values.
        let secrets=credential_values(key,model.headers.iter().filter_map(|(name,value)|value.as_str().map(|v|(name.as_str(),v))))
            .unwrap_or_else(||vec![Vec::new();33]);
        pipe.begin(session,turn,attempt,&model.provider,&model.id,&model.api,kind,status,secrets)
    }
    pub(super) fn observe(&mut self, bytes:&[u8]) {
        let Some(r)=self.record.as_mut() else{return;};
        r.meta.observed_bytes=r.meta.observed_bytes.saturating_add(bytes.len() as u64);
        if r.meta.raw_state!="captured"{return;}
        let room=RESPONSE_MAX.saturating_sub(r.raw.len());
        let n=room.min(bytes.len());
        if n>0 {
            if r.raw.try_reserve(n).is_err(){r.raw.clear();r.meta.raw_state="allocation_failed".into();return;}
            r.raw.extend_from_slice(&bytes[..n]);
        }
        if n<bytes.len(){r.meta.overflow=true;r.raw.clear();r.meta.raw_state="overflow_discarded".into();}
    }
    pub(super) fn terminal(&mut self){if let Some(r)=self.record.as_mut(){r.meta.protocol_terminal=true;}}
    // A finish-reason candidate may be followed by usage or more content.
    // It is not a hard terminal event and never upgrades partial capture.
    pub(super) fn finish_candidate(&mut self){if let Some(r)=self.record.as_mut(){r.meta.provider_finish_candidate_seen=true;}}
    pub(super) fn eof(&mut self){if let Some(r)=self.record.as_mut(){r.meta.transport_eof=true;}}
    pub(super) fn provider_finish(&mut self,reason:Option<&str>){if let Some(r)=self.record.as_mut(){r.meta.provider_finish_reason=reason.map(|v|match v{"stop"|"length"|"max_tokens"|"tool_calls"|"end_turn"|"tool_use"|"stop_sequence"|"completed"|"incomplete"|"failed"|"cancelled"|"refusal"=>v,_=>"other"}.into());}}
    pub(super) fn finish(&mut self, stop:&str,parts:&[Value]){
        if let Some(r)=self.record.as_mut(){
            r.meta.stop_reason=Some(match stop{"stop"|"toolUse"|"length"|"error"|"aborted"=>stop,_=>"other"}.into());
            r.meta.outcome=if stop=="aborted"{"cancelled"}else{"parser_returned"}.into();
            let mut counts=[0u64;3];for p in parts{match p["type"].as_str(){Some("text")=>counts[0]+=1,Some("thinking")=>counts[1]+=1,Some("toolCall")=>counts[2]+=1,_=>{}}}
            r.meta.text_parts=Some(counts[0]);r.meta.thinking_parts=Some(counts[1]);r.meta.formal_tools=Some(counts[2]);
        }
    }
    pub(super) fn http_error(&mut self){if let Some(r)=self.record.as_mut(){r.meta.outcome="http_error".into();}}
}
impl Drop for Capture{
    fn drop(&mut self){
        let (Some(pipe),Some(mut r))=(&self.pipe,self.record.take())else{return;};
        r.meta.finished_at_ms=now();
        // Try-send only; even if the writer is stalled, no task is delayed.
        if pipe.tx.try_send(r).is_err(){pipe.counters.dropped.fetch_add(1,Ordering::Relaxed);}
    }
}

#[cfg(test)]
pub(super) struct WriterLatch {
    release:Option<mpsc::Sender<()>>,pipe:Option<Arc<Pipe>>,thread:Option<std::thread::JoinHandle<()>>,
}
#[cfg(test)]
impl WriterLatch {
    pub(super) fn saturate(&self){
        let pipe=self.pipe.as_ref().unwrap();
        // One real HTTP capture is already queued. Fill all remaining slots.
        for i in 0..INFLIGHT_MAX-1{
            let mut cap=pipe.begin(&format!("lyra-fixture-{i}"),private_name(),1,"fixture","fixture-model","openai-responses","fixture",200,Vec::new());
            assert!(cap.record.is_some());cap.observe(b"queued");drop(cap);
        }
        let dropped=pipe.begin("lyra-fixture-overflow",private_name(),1,"fixture","fixture-model","openai-responses","fixture",200,Vec::new());
        assert!(dropped.record.is_none());assert_eq!(pipe.counters.snapshot().busy,1);
    }
    pub(super) fn release(&mut self){
        if let Some(sender)=self.release.take(){let _=sender.send(());}
    }
}
#[cfg(test)]
impl Drop for WriterLatch{
    fn drop(&mut self){self.release();drop(self.pipe.take());if let Some(t)=self.thread.take(){let _=t.join();}}
}

fn has_bytes(haystack:&[u8],needle:&[u8])->bool {
    !needle.is_empty() && needle.len()<=haystack.len() && haystack.windows(needle.len()).any(|v|v==needle)
}
fn credential_values<'a>(key:&str,headers:impl IntoIterator<Item=(&'a str,&'a str)>)->Option<Vec<Vec<u8>>>{
    let mut values:Vec<Vec<u8>>=Vec::new();
    let mut add=|value:&str|->Option<()>{
        if value.is_empty(){return Some(());}
        if value.len()>8192{return None;}
        if values.iter().any(|v|v==value.as_bytes()){return Some(());}
        if values.len()>=32{return None;}
        values.push(value.as_bytes().to_vec());Some(())
    };
    add(key)?;
    for (i,(name,value)) in headers.into_iter().enumerate(){
        if i>=32{return None;}
        add(value)?;
        let name=name.to_ascii_lowercase();
        if name.contains("auth") {
            if let Some((_,token))=value.split_once(char::is_whitespace){add(token.trim())?;}
        }
        if name.contains("cookie"){
            for pair in value.split(';'){
                if let Some((_,v))=pair.split_once('='){
                    let v=v.trim();add(v)?;add(v.trim_matches('"'))?;
                }
            }
        }
    }
    Some(values)
}
fn known_secret(raw:&[u8],known:&[Vec<u8>])->bool{known_secret_match(raw,known,true)}
fn known_secret_match(raw:&[u8],known:&[Vec<u8>],partial_end:bool)->bool{
    known.iter().any(|v|{
        let matches=|candidate:&[u8]| has_bytes(raw,candidate)
            ||partial_end&&(4..=candidate.len().min(raw.len())).any(|n|raw.ends_with(&candidate[..n]));
        if matches(v){return true;}
        // JSON string escaping may change the actual wire representation.
        std::str::from_utf8(v).ok().and_then(|s|serde_json::to_string(s).ok())
            .is_some_and(|s|matches(&s.as_bytes()[1..s.len()-1]))
    })
}
fn secret_like(raw:&[u8], known:&[Vec<u8>])->bool{
    if known_secret(raw,known){return true;}
    // Conservative whole-record rejection for credential-shaped text,
    // including escaped JSON. Cannot guarantee detection of unknown secrets;
    // all remaining raw data stays private and expires after 24 hours.
    let lower=raw.iter().map(u8::to_ascii_lowercase).collect::<Vec<_>>();
    [b"authorization".as_slice(),b"bearer ",b"basic ",b"api_key",b"apikey",b"api-key",
     b"access_token",b"refresh_token",b"client_secret",b"private key",b"password",b"set-cookie",b"sk-",b"akia"].iter().any(|v|has_bytes(&lower,v))
}
/// Writer-only screening of decoded JSON/SSE strings. A credential may be
/// split across several valid delta events and never occur contiguously in
/// the stored wire bytes. Group by field name across events (intentionally
/// conservative even across different logical choices), plus a combined
/// content/argument stream for provider alias changes. Nothing decoded is
/// persisted. Malformed/opaque data is unavailable when known credentials
/// cannot be screened, and the exact raw body is always dropped on a match.
fn decoded_secret_like(raw:&[u8],kind:&str,known:&[Vec<u8>])->Option<bool>{
    if known.is_empty(){return Some(false);}
    struct Screen{
        fields:HashMap<String,Vec<u8>>,logical:HashMap<String,Vec<u8>>,payload:Vec<u8>,total:usize,matched:bool,
    }
    impl Screen{
        fn append(map:&mut HashMap<String,Vec<u8>>,key:String,text:&str,max:usize)->Option<()>{
            if !map.contains_key(&key)&&map.len()>=max{return None;}
            map.entry(key).or_default().extend_from_slice(text.as_bytes());Some(())
        }
        fn event(&mut self,value:&Value,known:&[Vec<u8>])->Option<()>{
            // Anthropic index and Responses output/content index + item ID
            // identify parallel streams that may interleave on the wire.
            let mut scope=String::new();
            for key in ["index","output_index","content_index"]{
                if let Some(n)=value[key].as_u64(){scope.push_str(&format!("/{key}:{n}"));}
            }
            if let Some(id)=value["item_id"].as_str(){
                if id.len()>128{return None;}
                scope.push_str(&format!("/item:{}:{id}",id.len()));
            }
            self.visit(value,"","",&scope,0,known)
        }
        fn visit(&mut self,value:&Value,key:&str,path:&str,scope:&str,depth:usize,known:&[Vec<u8>])->Option<()>{
            if depth>128||key.len()>256||path.len()>1024{return None;}
            match value{
                Value::String(s)=>{
                    self.total=self.total.checked_add(s.len())?;
                    if self.total>RESPONSE_MAX{return None;}
                    Self::append(&mut self.fields,key.to_owned(),s,256)?;
                    // Full path with explicit choice/tool indices, and the
                    // same logical leaf independent of envelope aliases.
                    Self::append(&mut self.logical,format!("p{scope}{path}"),s,512)?;
                    Self::append(&mut self.logical,format!("k{scope}/{key}"),s,512)?;
                    if matches!(key,"content"|"text"|"delta"|"reasoning"|"reasoning_content"|"thinking"|
                        "arguments"|"partial_json"|"refusal"|"output_text"|"summary"|"value"|"message"){
                        self.payload.extend_from_slice(s.as_bytes());
                    }
                }
                Value::Array(a)=>{
                    for (i,v) in a.iter().enumerate(){
                        // OpenAI sends sparse tool/choice arrays; array position
                        // alone is not identity when index is present.
                        let index=v["index"].as_u64().unwrap_or(i as u64);
                        self.visit(v,key,&format!("{path}/[{index}]"),scope,depth+1,known)?;
                    }
                }
                Value::Object(o)=>{
                    if o.get("encoding").and_then(Value::as_str).is_some_and(|v|
                        !matches!(v.to_ascii_lowercase().as_str(),"utf8"|"utf-8"|"text"|"plain"|"json")){return None;}
                    for (name,v) in o{
                        self.matched|=known_secret_match(name.as_bytes(),known,false);
                        self.visit(v,name,&format!("{path}/{}:{name}",name.len()),scope,depth+1,known)?;
                    }
                }
                _=>{}
            }
            Some(())
        }
        fn contains(&self,known:&[Vec<u8>])->bool{
            self.matched||known_secret(&self.payload,known)||self.fields.values().any(|v|known_secret(v,known))
                ||self.logical.values().any(|v|known_secret(v,known))
        }
    }
    if raw.is_empty(){return Some(false);}
    let mut screen=Screen{fields:HashMap::new(),logical:HashMap::new(),payload:Vec::new(),total:0,matched:false};
    let text=std::str::from_utf8(raw).ok()?;
    let text=text.trim_start();
    if kind=="json"||text.starts_with('{')||text.starts_with('[')||text.starts_with('"'){
        let value=serde_json::from_slice::<Value>(raw).ok()?;
        screen.event(&value,known)?;
    }else{
        // Use the same SSE decoder as the real provider, but only in the
        // background writer, against bytes already observed.
        // Do not silently skip arbitrary non-SSE material. It cannot be
        // treated as parseable known-credential-safe diagnostic text.
        if text.lines().any(|line|!line.is_empty()&&!line.starts_with(':')&&line!="data"
            && !["data:","event:","id:","retry:"].iter().any(|p|line.starts_with(p))){return None;}
        let mut decoder=crate::http_stream::SseDecoder::new();
        let mut events=decoder.push(raw).ok()?;
        events.extend(decoder.finish().ok()?);
        if events.is_empty(){
            // Empty body/heartbeat is a harmless complete SSE envelope;
            // arbitrary non-SSE bytes are not a verified credential screen.
            return text.lines().all(|line|line.is_empty()||line.starts_with(':')
                ||line.starts_with("event:")||line.starts_with("id:")||line.starts_with("retry:")).then_some(false);
        }
        for event in events{
            if event=="[DONE]"||event.is_empty(){continue;}
            let value=serde_json::from_str::<Value>(&event).ok()?;
            screen.event(&value,known)?;
        }
    }
    Some(screen.contains(known))
}
fn is_link(m:&fs::Metadata)->bool{
    if m.file_type().is_symlink(){return true;}
    #[cfg(windows)] {use std::os::windows::fs::MetadataExt; if m.file_attributes()&0x400!=0{return true;}}
    false
}
fn private_folder(root:&Path)->io::Result<()>{
    // Root is a fixed child of the already selected app data root.
    let parent=root.parent().ok_or_else(||io::Error::other("no parent"))?;
    fs::create_dir_all(parent)?;
    let pm=fs::symlink_metadata(parent)?;
    if !pm.is_dir()||is_link(&pm){return Err(io::Error::other("unsafe app data directory"));}
    match fs::symlink_metadata(root){
        Ok(m) if m.is_dir()&&!is_link(&m)=>{},
        Ok(_)=>return Err(io::Error::other("unsafe raw directory")),
        Err(e) if e.kind()==io::ErrorKind::NotFound=>{fs::create_dir(root)?;},
        Err(e)=>return Err(e),
    }
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root,fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)] windows_private_folder(root)?;
    Ok(())
}

#[cfg(windows)]
fn windows_user_sid()->io::Result<String> {
    use std::{ffi::c_void, ptr};
    use windows_sys::Win32::{Foundation::{CloseHandle,HANDLE,LocalFree}, Security::{
        GetTokenInformation,TokenUser,TOKEN_QUERY,TOKEN_USER,Authorization::ConvertSidToStringSidW},
        System::Threading::{GetCurrentProcess,OpenProcessToken}};
    unsafe {
        let mut token:HANDLE=ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(),TOKEN_QUERY,&mut token)==0{return Err(io::Error::last_os_error());}
        struct Token(HANDLE); impl Drop for Token{fn drop(&mut self){unsafe{CloseHandle(self.0);}}}
        let _token=Token(token);
        let mut len=0u32; GetTokenInformation(token,TokenUser,ptr::null_mut(),0,&mut len);
        if len==0||len>65536{return Err(io::Error::other("invalid token user"));}
        let mut buffer=vec![0usize;(len as usize+std::mem::size_of::<usize>()-1)/std::mem::size_of::<usize>()];
        if GetTokenInformation(token,TokenUser,buffer.as_mut_ptr().cast(),len,&mut len)==0{return Err(io::Error::last_os_error());}
        let user=&*(buffer.as_ptr() as *const TOKEN_USER);
        let mut sid=ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid,&mut sid)==0{return Err(io::Error::last_os_error());}
        struct Local(*mut c_void);impl Drop for Local{fn drop(&mut self){unsafe{LocalFree(self.0);}}}
        let _sid=Local(sid.cast());
        let mut n=0;while n<256&&*sid.add(n)!=0{n+=1;}
        if n==256{return Err(io::Error::other("invalid SID"));}
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(sid,n)))
    }
}
#[cfg(windows)]
fn windows_private_folder(path:&Path)->io::Result<()> {
    // Protected inheritable DACL: actual process user + SYSTEM only. This
    // operates exclusively on the new diagnostics directory, never its parent.
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{Foundation::LocalFree,Security::{SetFileSecurityW,
        DACL_SECURITY_INFORMATION,PROTECTED_DACL_SECURITY_INFORMATION,
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW,SDDL_REVISION_1}}};
    let who=windows_user_sid()?;
    unsafe {
        struct Local(*mut c_void);impl Drop for Local{fn drop(&mut self){unsafe{LocalFree(self.0);}}}
        let sddl=format!("D:P(A;OICI;FA;;;{who})(A;OICI;FA;;;SY)");
        let sddl:Vec<u16>=sddl.encode_utf16().chain(Some(0)).collect();
        let mut sd=ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(),SDDL_REVISION_1,&mut sd,ptr::null_mut())==0{return Err(io::Error::last_os_error());}
        let _sd=Local(sd.cast());
        let path:Vec<u16>=path.as_os_str().encode_wide().chain(Some(0)).collect();
        if SetFileSecurityW(path.as_ptr(),DACL_SECURITY_INFORMATION|PROTECTED_DACL_SECURITY_INFORMATION,sd)==0{return Err(io::Error::last_os_error());}
        Ok(())
    }
}

fn safe_read(path:&Path,limit:u64)->io::Result<Vec<u8>>{
    let mut opt=OpenOptions::new();opt.read(true);
    #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;opt.custom_flags(libc::O_NOFOLLOW);}
    #[cfg(windows)] {use std::os::windows::fs::OpenOptionsExt;opt.custom_flags(0x00200000);}
    let f=opt.open(path)?;let m=f.metadata()?;
    if !m.is_file()||is_link(&m)||m.len()>limit{return Err(io::Error::other("unsafe raw file"));}
    let mut data=Vec::new();f.take(limit+1).read_to_end(&mut data)?;
    if data.len() as u64>limit{return Err(io::Error::other("raw file too large"));}
    Ok(data)
}
fn write_private(path:&Path,data:&[u8])->io::Result<()>{
    let mut opt=OpenOptions::new(); opt.write(true).create_new(true);
    #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;opt.mode(0o600);}
    let temporary=path.with_extension("tmp");let mut f=opt.open(&temporary)?;
    if let Err(e)=f.write_all(data).and_then(|_|f.sync_all()){drop(f);let _=fs::remove_file(&temporary);return Err(e);}
    drop(f);
    if let Err(e)=fs::rename(&temporary,path){let _=fs::remove_file(&temporary);return Err(e);}
    Ok(())
}
struct Entry {path:PathBuf,session:String,at:u64,size:u64}
struct WriterStore {root:PathBuf,entries:Vec<Entry>,_lease:File}
impl WriterStore{
    fn open(root:&Path)->io::Result<Self>{
        private_folder(root)?;
        let lock=root.join(".writer-lock");
        let mut opt=OpenOptions::new();opt.read(true).write(true).create(true);
        #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;opt.mode(0o600).custom_flags(libc::O_NOFOLLOW);}
        #[cfg(windows)] {use std::os::windows::fs::OpenOptionsExt;opt.custom_flags(0x00200000);}
        let f=opt.open(lock)?;
        if is_link(&f.metadata()?)||!f.metadata()?.is_file(){return Err(io::Error::other("invalid raw lock"));}
        f.try_lock().map_err(|_|io::Error::other("raw store busy"))?;
        let mut s=Self{root:root.to_owned(),entries:Vec::new(),_lease:f};
        for entry in fs::read_dir(root)?.flatten(){
            let path=entry.path();let Some(name)=path.file_name().and_then(|v|v.to_str())else{continue;};
            if name.strip_suffix(".tmp").is_some_and(is_uuid){if fs::symlink_metadata(&path).is_ok_and(|m|m.is_file()&&!is_link(&m)){let _=fs::remove_file(&path);}continue;}
            let Some(id)=name.strip_suffix(".json")else{continue;};
            if !is_uuid(id){continue;}
            let Ok(m)=fs::symlink_metadata(&path)else{continue;};
            if !m.is_file()||is_link(&m){continue;}
            let disk=safe_read(&path,RECORD_MAX).ok().and_then(|v|serde_json::from_slice::<DiskRecord>(&v).ok());
            if let Some(d)=disk.filter(|d|d.meta.request_id==id&&safe_id(&d.meta.session_id)) {
                s.entries.push(Entry{path,session:d.meta.session_id,at:d.meta.started_at_ms,size:m.len()});
                if s.entries.len()>ENTRY_MAX*2&&!s.prune(now(),None,0){return Err(io::Error::other("raw retention cleanup failed"));}
            }else{let _=fs::remove_file(path);}
        }
        if !s.prune(now(),None,0){return Err(io::Error::other("raw retention cleanup failed"));}
        Ok(s)
    }
    fn remove_at(&mut self,i:usize)->bool{
        match fs::remove_file(&self.entries[i].path){
            Ok(())=>{self.entries.remove(i);true},
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{self.entries.remove(i);true},
            Err(_)=>false
        }
    }
    fn prune(&mut self,at:u64,session:Option<&str>,extra:u64)->bool{
        self.entries.sort_by_key(|e|e.at);
        let mut i=0;while i<self.entries.len(){
            if at.saturating_sub(self.entries[i].at)>=TTL_MS {
                if self.remove_at(i){continue;}else{return false;}
            }i+=1;
        }
        let adding=usize::from(session.is_some());
        while self.entries.iter().map(|e|e.size).sum::<u64>().saturating_add(extra)>STORE_MAX||self.entries.len()+adding>ENTRY_MAX{
            if self.entries.is_empty()||!self.remove_at(0){return false;}
        }
        if let Some(session)=session {
            while self.entries.iter().filter(|e|e.session==session).map(|e|e.size).sum::<u64>().saturating_add(extra)>SESSION_MAX
                || self.entries.iter().filter(|e|e.session==session).count()+1>SESSION_ENTRIES{
                let Some(i)=self.entries.iter().position(|e|e.session==session)else{return false;};
                if !self.remove_at(i){return false;}
            }
        }
        true
    }
    fn put(&mut self,mut rec:Record,counters:&Counters)->io::Result<()>{
        if now().saturating_sub(rec.meta.started_at_ms)>=TTL_MS{return Ok(());}
        let raw=if rec.meta.raw_state=="captured"{
            let screen=if secret_like(&rec.raw,&rec.known_secrets){Some(true)}
                else{decoded_secret_like(&rec.raw,&rec.meta.response_kind,&rec.known_secrets)};
            if screen==Some(true){
                rec.meta.raw_state="credential_like_response_discarded".into();counters.sensitive.fetch_add(1,Ordering::Relaxed);None
            }else if screen.is_none(){
                rec.meta.raw_state="credential_screen_unavailable".into();counters.sensitive.fetch_add(1,Ordering::Relaxed);None
            }else{
            rec.meta.stored_bytes=rec.raw.len() as u64;
            rec.meta.source_sha256=Some(format!("{:x}",Sha256::digest(&rec.raw)));
            rec.meta.raw_state=if rec.meta.transport_eof{"observed_eof"}else if rec.meta.protocol_terminal{"observed_protocol_terminal"}else{"partial_observed"}.into();
            Some(STANDARD.encode(&rec.raw))
            }
        }else{None};
        rec.meta.loss=counters.snapshot();
        let at=rec.meta.started_at_ms;let session=rec.meta.session_id.clone();let id=rec.meta.request_id.clone();
        let data=serde_json::to_vec(&DiskRecord{meta:rec.meta,raw_base64:raw}).map_err(io::Error::other)?;
        if data.len() as u64>RECORD_MAX||!self.prune(now(),Some(&session),data.len() as u64){return Err(io::Error::other("raw quota"));}
        let path=self.root.join(format!("{id}.json"));
        write_private(&path,&data)?;
        self.entries.push(Entry{path,session,at,size:data.len() as u64});
        Ok(())
    }
}
fn writer_loop(root:PathBuf,rx:mpsc::Receiver<Record>,counters:Arc<Counters>){
    let mut store=WriterStore::open(&root).ok();
    loop{
        match rx.recv_timeout(CLEAN_INTERVAL){
            Ok(rec)=>{
                if store.is_none(){store=WriterStore::open(&root).ok();}
                let ok=store.as_mut().is_some_and(|s|s.put(rec,&counters).is_ok());
                if !ok{counters.failed.fetch_add(1,Ordering::Relaxed);}
            }
            Err(mpsc::RecvTimeoutError::Timeout)=>{
                if store.is_none(){store=WriterStore::open(&root).ok();}
                if let Some(s)=store.as_mut(){s.prune(now(),None,0);}
            }
            Err(mpsc::RecvTimeoutError::Disconnected)=>break,
        }
    }
}

// Explicit exact-session diagnostic read only, not called by ordinary
// transcript/project export. Caller must authorize the local thread.
pub(crate) fn read_exact(nova_root:&Path,session:&str,request:&str)->Result<Value,String>{
    if !crate::valid_lyra_session_id(session)||!is_uuid(request){return Err("Invalid raw response identity".into());}
    let root=nova_root.join("alkaid/provider-raw-v1");
    let m=fs::symlink_metadata(&root).map_err(|_|"Recent raw response unavailable")?;
    if !m.is_dir()||is_link(&m){return Err("Recent raw response unavailable".into());}
    let data=safe_read(&root.join(format!("{request}.json")),RECORD_MAX).map_err(|_|"Recent raw response unavailable")?;
    let row:DiskRecord=serde_json::from_slice(&data).map_err(|_|"Recent raw response unavailable")?;
    if row.meta.session_id!=session||row.meta.request_id!=request||now().saturating_sub(row.meta.started_at_ms)>=TTL_MS{return Err("Recent raw response unavailable".into());}
    if let Some(encoded)=&row.raw_base64{
        let body=STANDARD.decode(encoded).map_err(|_|"Recent raw response unavailable")?;
        if body.len() as u64!=row.meta.stored_bytes||row.meta.source_sha256.as_deref()!=Some(&format!("{:x}",Sha256::digest(&body))){return Err("Recent raw response integrity check failed".into());}
    }
    serde_json::to_value(row).map_err(|_|"Recent raw response unavailable".into())
}
pub(crate) fn list_exact(nova_root:&Path,session:&str)->Result<Value,String>{
    if !crate::valid_lyra_session_id(session){return Err("Invalid raw response identity".into());}
    let root=nova_root.join("alkaid/provider-raw-v1");
    let Some(meta)=fs::symlink_metadata(&root).ok() else{return Ok(serde_json::json!({"responses":[]}));};
    if !meta.is_dir()||is_link(&meta){return Err("Recent raw responses unavailable".into());}
    let mut rows=Vec::new();
    for e in fs::read_dir(root).map_err(|_|"Recent raw responses unavailable")?.flatten().take(ENTRY_MAX+1){
        let p=e.path();let Some(n)=p.file_name().and_then(|s|s.to_str()).and_then(|s|s.strip_suffix(".json"))else{continue;};
        if !is_uuid(n){continue;}
        let Some(d)=safe_read(&p,RECORD_MAX).ok().and_then(|v|serde_json::from_slice::<DiskRecord>(&v).ok())else{continue;};
        if d.meta.session_id==session&&d.meta.request_id==n&&now().saturating_sub(d.meta.started_at_ms)<TTL_MS{rows.push(d.meta);}
    }
    rows.sort_by_key(|m|std::cmp::Reverse(m.started_at_ms));rows.truncate(SESSION_ENTRIES);
    let loss=PIPE.get().map(|p|p.counters.snapshot()).unwrap_or_default();
    Ok(serde_json::json!({"responses":rows,"processLoss":loss}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(root:&Path)->Arc<Pipe>{
        Pipe::spawn(root.join("alkaid/provider-raw-v1"),root.join("alkaid/sessions"))
    }
    fn begin(pipe:&Arc<Pipe>,sid:&str)->Capture{
        pipe.begin(sid,private_name(),1,"fixture","fixture-model","openai-completions","sse",200,Vec::new())
    }
    fn wait_record(root:&Path,sid:&str,id:&str)->Value{
        let start=std::time::Instant::now();
        loop{
            if let Ok(v)=read_exact(root,sid,id){return v;}
            assert!(start.elapsed()<Duration::from_secs(5),"writer did not publish fixture");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    fn raw_exact_fragmented_utf8_crlf_and_separate_parser_shape(){
        let temp=tempfile::tempdir().unwrap();let pipe=fixture(temp.path());
        let mut cap=begin(&pipe,"lyra-fixture-a");
        let id=cap.record.as_ref().unwrap().meta.request_id.clone();
        let source=": ping\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"你好🙂\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n".as_bytes();
        for part in source.chunks(3){cap.observe(part);}
        cap.terminal();cap.finish("stop",&[serde_json::json!({"type":"text","text":"你好🙂"})]);drop(cap);
        let value=wait_record(temp.path(),"lyra-fixture-a",&id);
        assert_eq!(STANDARD.decode(value["rawBase64"].as_str().unwrap()).unwrap(),source);
        assert_eq!(value["meta"]["observedBytes"],source.len());
        assert_eq!(value["meta"]["storedBytes"],source.len());
        assert_eq!(value["meta"]["formalTools"],0);
        assert_eq!(value["meta"]["textParts"],1);
        assert_eq!(value["meta"]["protocolTerminal"],true);
        assert_eq!(value["meta"]["transportEof"],false);
        assert_eq!(value["meta"]["rawState"],"observed_protocol_terminal");
        assert!(read_exact(temp.path(),"lyra-fixture-b",&id).is_err());
        assert!(read_exact(temp.path(),"lyra-fixture-a","../outside").is_err());
        assert_eq!(list_exact(temp.path(),"lyra-fixture-b").unwrap()["responses"].as_array().unwrap().len(),0);
        assert!(list_exact(temp.path(),"lyra-fixture-a").unwrap()["responses"][0].get("rawBase64").is_none());
    }
    #[test]
    fn raw_overflow_partial_and_echoed_secret_never_misrepresented(){
        let tmp=tempfile::tempdir().unwrap();let pipe=fixture(tmp.path());
        let mut cap=begin(&pipe,"lyra-fixture-a");
        let id=cap.record.as_ref().unwrap().meta.request_id.clone();
        cap.observe(&vec![b'x';RESPONSE_MAX]);cap.observe(b"tail");drop(cap);
        let r=wait_record(tmp.path(),"lyra-fixture-a",&id);
        assert_eq!(r["meta"]["rawState"],"overflow_discarded");assert_eq!(r["meta"]["observedBytes"],RESPONSE_MAX+4);
        assert_eq!(r["meta"]["storedBytes"],0);assert!(r["rawBase64"].is_null());assert!(r["meta"]["formalTools"].is_null());
        let mut cap=pipe.begin("lyra-fixture-a",private_name(),2,"fixture","model","openai-completions","sse",200,vec![b"synthetic-sensitive-value".to_vec()]);
        let id=cap.record.as_ref().unwrap().meta.request_id.clone();
        cap.observe(b"prefix synthetic-sensitive-");cap.observe(b"value suffix");cap.eof();drop(cap);
        let r=wait_record(tmp.path(),"lyra-fixture-a",&id);
        assert_eq!(r["meta"]["rawState"],"credential_like_response_discarded");
        assert!(r["rawBase64"].is_null());assert!(!r.to_string().contains("synthetic-sensitive-value"));
        assert!(secret_like(br#"data: {"text":"escaped \\"api_key\\": \\"fixture\\""}"#,&[]));
    }
    #[test]
    fn raw_individual_header_credentials_and_metadata_never_persist(){
        let tmp=tempfile::tempdir().unwrap();let pipe=fixture(tmp.path());
        let values=credential_values("fixture-key",[
            ("Authorization","Bearer isolated-scheme-token"),
            ("Cookie","first=isolated-cookie-one; second=\"isolated-cookie-two\""),
            ("X-Unusual-Header","isolated-custom-credential"),
            ("X-Test-Other","fixture-\"quoted\"-value")
        ]).unwrap();
        // Complete metadata sharing only a key prefix is not the secret.
        // Partial response tails must retain the stronger safety decision.
        assert!(!known_secret_match(b"fixture",&values,false));
        assert!(known_secret(b"fixture",&values));
        assert!(known_secret_match(b"isolated-scheme-token",&values,false));
        for needle in ["isolated-scheme-token","isolated-cookie-one","isolated-cookie-two","isolated-custom-credential","fixture-\\\"quoted\\\"-value"]{
            let mut cap=pipe.begin("lyra-fixture-a",private_name(),1,"fixture","model","openai-completions","sse",200,values.clone());
            let id=cap.record.as_ref().unwrap().meta.request_id.clone();
            cap.observe(format!("data: {{\"text\":\"{needle}\"}}\n").as_bytes());cap.eof();drop(cap);
            let r=wait_record(tmp.path(),"lyra-fixture-a",&id);
            assert_eq!(r["meta"]["rawState"],"credential_like_response_discarded");
            assert!(r["rawBase64"].is_null());
            let disk=fs::read_to_string(tmp.path().join("alkaid/provider-raw-v1").join(format!("{id}.json"))).unwrap();
            assert!(!disk.contains(needle));
        }
        let mut cap=pipe.begin("lyra-fixture-a",private_name(),1,"fixture","isolated-scheme-token","openai-completions","sse",200,values);
        let id=cap.record.as_ref().unwrap().meta.request_id.clone();cap.observe(b"harmless");drop(cap);
        let r=wait_record(tmp.path(),"lyra-fixture-a",&id);
        assert_eq!(r["meta"]["rawState"],"credential_like_metadata_discarded");
        assert_eq!(r["meta"]["model"],"redacted");
        assert!(r["rawBase64"].is_null());assert!(!r.to_string().contains("isolated-scheme-token"));
        let oversized="x".repeat(8193);
        assert!(credential_values("fixture-key",[("X-Test", oversized.as_str())]).is_none());
    }
    #[test]
    fn raw_fragmented_decoded_credentials_and_unparseable_bodies_fail_closed(){
        let known=vec![b"isolated-cookie-one".to_vec()];
        let raw=b"data: {\"choices\":[{\"delta\":{\"content\":\"isolated-\"}}]}\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"\\u0063ookie-\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\ndata: [DONE]\n\n";
        assert!(!secret_like(raw,&known));
        assert_eq!(decoded_secret_like(raw,"sse",&known),Some(true));
        let aliases=b"data: {\"delta\":\"isolated-\"}\n\ndata: {\"text\":\"cookie-one\"}\n\n";
        assert_eq!(decoded_secret_like(aliases,"sse",&known),Some(true));
        let interleaved=b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"isolated-\"}}]}\n\ndata: {\"choices\":[{\"index\":1,\"delta\":{\"content\":\"unrelated\"}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"cookie-one\"}}]}\n\n";
        assert_eq!(decoded_secret_like(interleaved,"sse",&known),Some(true));
        let indexed=b"data: {\"index\":0,\"delta\":{\"text\":\"isolated-\"}}\n\ndata: {\"index\":1,\"delta\":{\"text\":\"unrelated\"}}\n\ndata: {\"index\":0,\"delta\":{\"text\":\"cookie-one\"}}\n\n";
        assert_eq!(decoded_secret_like(indexed,"sse",&known),Some(true));
        let json=b"{\"content\":[{\"text\":\"isolated-\"},{\"text\":\"cookie-one\"}]}";
        assert_eq!(decoded_secret_like(json,"json",&known),Some(true));
        let clean=b"data: {\"delta\":{\"content\":\"clean \"}}\n\ndata: {\"delta\":{\"content\":\"answer\"}}\n\ndata: [DONE]\n\n";
        assert_eq!(decoded_secret_like(clean,"sse",&known),Some(false));
        assert_eq!(decoded_secret_like(b"data: {\"delta\":\"unfinished","sse",&known),None);
        assert_eq!(decoded_secret_like(b"data: {\"encoding\":\"gzip\",\"data\":\"opaque\"}\n\n","sse",&known),None);
        assert_eq!(decoded_secret_like(b"{\"encoding\":\"base64\",\"data\":\"opaque\"}","json",&known),None);
        let tmp=tempfile::tempdir().unwrap();let pipe=fixture(tmp.path());
        for (source,state) in [(raw.as_slice(),"credential_like_response_discarded"),
            (clean.as_slice(),"observed_protocol_terminal"),(b"data: {\"delta\":\"unfinished".as_slice(),"credential_screen_unavailable")]{
            let mut cap=pipe.begin("lyra-fixture-a",private_name(),1,"fixture","model","openai-completions","sse",200,known.clone());
            let id=cap.record.as_ref().unwrap().meta.request_id.clone();cap.observe(source);
            if source==clean{cap.terminal();}drop(cap);
            let r=wait_record(tmp.path(),"lyra-fixture-a",&id);
            assert_eq!(r["meta"]["rawState"],state);assert_eq!(r["meta"]["observedBytes"],source.len());
            if source==clean{assert_eq!(STANDARD.decode(r["rawBase64"].as_str().unwrap()).unwrap(),source);}
            else{assert!(r["rawBase64"].is_null());}
        }
    }
    #[test]
    fn raw_stalled_writer_does_not_block_or_expand_queue(){
        let tmp=tempfile::tempdir().unwrap();
        let (tx,rx)=mpsc::sync_channel(1);
        let pipe=Arc::new(Pipe{tx,budget:Budget::default(),counters:Arc::new(Counters::default()),
            sessions_root:tmp.path().into()});
        let start=std::time::Instant::now();
        // Receiver deliberately does nothing throughout producer loop.
        for i in 0..100{let mut cap=begin(&pipe,&format!("lyra-fixture-{i}"));cap.observe(b"small");drop(cap);}
        assert!(start.elapsed()<Duration::from_millis(1000),"producer stalled behind writer");
        assert_eq!(pipe.counters.snapshot().dropped,99);
        assert_eq!(pipe.budget.global.load(Ordering::Relaxed),1);
        let saved=rx.try_recv().unwrap();
        assert_eq!(saved.raw,b"small");
        assert!(rx.try_recv().is_err());drop(saved);
        assert_eq!(pipe.budget.global.load(Ordering::Relaxed),0);
        let a=begin(&pipe,"lyra-fixture-a");let b=begin(&pipe,"lyra-fixture-a");let c=begin(&pipe,"lyra-fixture-a");
        assert!(a.record.is_some()&&b.record.is_some()&&c.record.is_none());
        assert_eq!(pipe.counters.snapshot().busy,1);
    }
    #[cfg(windows)]
    #[test]
    fn raw_private_windows_acl_contains_only_process_user_and_system(){
        use std::{ffi::c_void,os::windows::ffi::OsStrExt,ptr};
        use windows_sys::Win32::{Foundation::LocalFree,Security::{GetFileSecurityW,GetSecurityDescriptorDacl,
            GetSecurityDescriptorControl,GetAce,ACCESS_ALLOWED_ACE,ACL,SE_DACL_PROTECTED,DACL_SECURITY_INFORMATION,
            Authorization::ConvertSidToStringSidW}};
        let tmp=tempfile::tempdir().unwrap();let pipe=fixture(tmp.path());
        let mut cap=begin(&pipe,"lyra-fixture-a");
        let id=cap.record.as_ref().unwrap().meta.request_id.clone();cap.observe(b"fixture-private-body");drop(cap);
        wait_record(tmp.path(),"lyra-fixture-a",&id);
        let root=tmp.path().join("alkaid/provider-raw-v1");
        let expected_user=windows_user_sid().unwrap();
        for (path,is_root) in [(root.clone(),true),(root.join(format!("{id}.json")),false)] {
            let path:Vec<u16>=path.as_os_str().encode_wide().chain(Some(0)).collect();
            unsafe{
                let mut size=0;
                GetFileSecurityW(path.as_ptr(),DACL_SECURITY_INFORMATION,ptr::null_mut(),0,&mut size);
                assert!(size>0&&size<=65536);
                let mut buffer=vec![0usize;(size as usize+std::mem::size_of::<usize>()-1)/std::mem::size_of::<usize>()];
                let sd=buffer.as_mut_ptr().cast::<c_void>();
                assert_ne!(GetFileSecurityW(path.as_ptr(),DACL_SECURITY_INFORMATION,sd,size,&mut size),0);
                let mut present=0;let mut defaulted=0;let mut acl:*mut ACL=ptr::null_mut();
                assert_ne!(GetSecurityDescriptorDacl(sd,&mut present,&mut acl,&mut defaulted),0);
                assert_ne!(present,0);assert!(!acl.is_null());assert_eq!((*acl).AceCount,2);
                let mut control=0;let mut revision=0;
                assert_ne!(GetSecurityDescriptorControl(sd,&mut control,&mut revision),0);
                if is_root{assert_ne!(control&SE_DACL_PROTECTED,0);}
                let mut users=Vec::new();
                for i in 0..(*acl).AceCount{
                    let mut ace=ptr::null_mut();
                    assert_ne!(GetAce(acl,i as u32,&mut ace),0);
                    let ace=&*(ace as *const ACCESS_ALLOWED_ACE);
                    assert_eq!(ace.Header.AceType,0);assert_eq!(ace.Mask,0x1f01ff);
                    let mut sid=ptr::null_mut();
                    assert_ne!(ConvertSidToStringSidW((&ace.SidStart as *const u32).cast_mut().cast(),&mut sid),0);
                    let mut n=0;while n<256&&*sid.add(n)!=0{n+=1;}
                    assert!(n<256);users.push(String::from_utf16_lossy(std::slice::from_raw_parts(sid,n)));
                    LocalFree(sid.cast());
                }
                users.sort();let mut expected=vec![expected_user.clone(),"S-1-5-18".into()];expected.sort();
                assert_eq!(users,expected);
            }
        }
    }
    #[test]
    fn raw_ttl_quota_restart_and_file_lease(){
        let tmp=tempfile::tempdir().unwrap();let root=tmp.path().join("alkaid/provider-raw-v1");
        let (tx,_rx)=mpsc::sync_channel(1);
        let pipe=Arc::new(Pipe{tx,budget:Budget::default(),counters:Arc::new(Counters::default()),
            sessions_root:tmp.path().into()});
        let mut store=WriterStore::open(&root).unwrap();
        assert!(WriterStore::open(&root).is_err(),"another process cannot bypass total limits");
        let mut aged=begin(&pipe,"lyra-fixture-a");let mut rec=aged.record.take().unwrap();
        rec.meta.started_at_ms=now().saturating_sub(TTL_MS+1);
        let id=rec.meta.request_id.clone();drop(aged);
        store.put(rec,&pipe.counters).unwrap();
        assert!(!root.join(format!("{id}.json")).exists());
        for _ in 0..8{let mut cap=begin(&pipe,"lyra-fixture-a");cap.observe(&vec![b'x';RESPONSE_MAX]);
            store.put(cap.record.take().unwrap(),&pipe.counters).unwrap();}
        assert!(store.entries.iter().map(|e|e.size).sum::<u64>()<=SESSION_MAX);
        assert!(store.entries.len()<8);
        let entries=store.entries.len();drop(store);
        let mut restored=WriterStore::open(&root).unwrap();
        assert_eq!(restored.entries.len(),entries);
        assert!(restored.prune(now()+TTL_MS+1,None,0));
        assert!(restored.entries.is_empty());
    }
}
