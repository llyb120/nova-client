//! Continuations from successful live receipts, without a model-authored
//! program. The template is fixed. Only validated read coordinates are bound.
use super::*;
use std::path::Path;

const MAX_FILES:usize=4;
const MAX_ITEMS:usize=8;
const MAX_FILE:u64=256*1024;
const COLLECT:&str=r#"
const {path,offset,limit,line,anchor}=item;
const r=await call('read',{path,offset,limit});
if(!r.ok)throw Error('unavailable');
const lines=r.text.split('\n').slice(0,limit);
const rows=[];
for(const s of lines){
  if(!s.startsWith((offset+rows.length)+'|'))break;
  rows.push(s.replace(/\r$/,''));
}
if(!rows.length || (line && rows[line-offset]!==line+'|'+anchor))
  throw Error('source changed');
if(!line && rows.length!==limit)throw Error('page changed');
if(rows.join('\n').length>3000) {
  if(!line)throw Error('page too large');
  const i=line-offset;
  return {path,text:rows.slice(Math.max(0,i-3),i+4).join('\n').slice(0,3000),partial:true};
}
return {path,text:rows.join('\n')};"#;

#[derive(Default)]
pub(in crate::lyra::turn::flow) struct Follow {
    allow_search:bool,
    pending_hits:Vec<Value>,
    // Never remember text, commands or decisions across tasks.
    observed:BTreeSet<String>,
    queued:Vec<Value>,
    dispatched:usize,
}

fn local(root:&Path, path:&str) -> bool {
    let file=root.join(path);
    dunce::canonicalize(&file).ok().as_ref()==Some(&file)
        && file.metadata().is_ok_and(|m|m.is_file() && m.len()>0 && m.len()<=MAX_FILE)
}

// Explicit ranges are hard bounds. A normal read can finish a short tail
// after the reader's 2000-line page, but never open a different file.
fn tail(path:&str, args:&Value, text:&str) -> Option<Value> {
    if args.as_object()?.len()!=1 { return None; }
    let (body,note)=text.rsplit_once("\n\n[Showing lines 1-2000 of ")?;
    let total=note.strip_suffix(". Use offset=2001 to continue.]")?.parse::<usize>().ok()?;
    if !(2001..=2128).contains(&total) || body.lines().count()!=2000
        || !body.lines().enumerate().all(|(i,line)|line.split_once('|')
            .is_some_and(|(n,_)|n.parse::<usize>()==Ok(i+1))) { return None; }
    Some(json!({"path":path,"offset":2001,"limit":total-2000}))
}

impl Follow {
    pub(super) fn open(input:&Value) -> Option<Box<Self>> {
        let text=text_content(&input["content"]);
        if text.trim().is_empty() || text.len()>8192 || sensitive(&text) { return None; }
        Some(Box::new(Self {allow_search:!Task::paths().is_match(&text),..Self::default()}))
    }

    pub(in crate::lyra::turn::flow) fn interrupt(&mut self) {
        self.pending_hits.clear();
        self.queued.clear();
        self.observed.clear();
    }

    pub(super) fn observe(&mut self,s:&Session,calls:&[Call],results:&[Value]) {
        let pending=std::mem::take(&mut self.pending_hits);
        self.queued.clear();
        if !source::allowed(s) || self.dispatched>=MAX_ITEMS || !ready(s)
            || calls.iter().any(|(id,_,_)|id.starts_with("learn_")) { return; }
        if calls.iter().any(|(_,name,_)|!matches!(name.as_str(),"read"|"bash")) {
            self.observed.clear();
            return;
        }
        let mut confirmed=false;
        for ((_,name,args),result) in calls.iter().zip(results) {
            if name!="read" || !tool_succeeded(name,result) { continue; }
            let Some(path)=args["path"].as_str().and_then(|p|source::relative(&s.cwd,p)) else {continue};
            let text=text_content(&result["content"]);
            // When search was the opening move, bind its remaining hits only
            // if the very next read shows the actual matched line.
            confirmed |= args.as_object().is_some_and(|a|a.len()==1) && pending.iter().any(|hit| {
                if hit["path"]!=path {return false;}
                let Some(anchor)=hit["anchor"].as_str() else {return false};
                let exact=format!("{}|{anchor}",hit["line"]);
                text.lines().any(|line|line==exact)
            });
            if self.observed.len()>=128 { self.queued.clear();return; }
            if self.observed.insert(path.clone()) {
                if let Some(item)=tail(&path,args,&text) { self.queued.push(item); }
            }
        }
        if confirmed && calls.iter().all(|(_,name,_)|name=="read")
            && results.iter().all(|r|tool_succeeded("read",r)) {
            self.queued.extend(pending.into_iter().filter(|hit|
                hit["path"].as_str().is_some_and(|p|!self.observed.contains(p))));
        }
        let mut hits:BTreeMap<String,Vec<(usize,String)>>=BTreeMap::new();
        for ((_,name,args),result) in calls.iter().zip(results) {
            if name!="bash" { continue; }
            let ps=s.shell.as_ref().is_some_and(|v|v.kind==crate::lyra::prompt::ShellKind::PowerShell);
            let Some(roots)=search::numbered_roots(args,ps) else { self.queued.clear();return };
            if !self.allow_search || !tool_succeeded(name,result) {continue;}
            for row in text_content(&result["content"]).lines().take(120) {
                let mut fields=row.splitn(3,':');
                let (Some(raw),Some(no),Some(body))=(fields.next(),fields.next(),fields.next()) else {continue};
                let raw=raw.strip_prefix("./").or_else(||raw.strip_prefix(".\\")).unwrap_or(raw);
                let Some(path)=source::relative(&s.cwd,raw) else {continue};
                let Ok(n)=no.parse::<usize>() else {continue};
                if !(1..=1_000_000).contains(&n) || body.len()>400 || body.trim().is_empty()
                    || sensitive(body) || self.observed.contains(&path)
                    || !roots.iter().any(|r|r.is_empty() || Path::new(&path).starts_with(r))
                {continue;}
                hits.entry(path).or_default().push((n,body.to_owned()));
            }
        }
        // Prefer clusters of actual matches, not filename heuristics.
        let mut ranked:Vec<_>=hits.into_iter().collect();
        ranked.sort_by_key(|(_,rows)|std::cmp::Reverse(rows.len()));
        for (path,rows) in ranked.into_iter().take(MAX_FILES) {
            let (line,anchor)=&rows[0];
            let offset=line.saturating_sub(8).max(1);
            let item=json!({"path":path,"offset":offset,"limit":32,"line":line,"anchor":anchor});
            if self.observed.is_empty() { self.pending_hits.push(item); }
            else { self.queued.push(item); }
        }
        self.queued.truncate(MAX_FILES.min(MAX_ITEMS-self.dispatched));
    }

    pub(super) async fn advance(&mut self,s:&mut Session,on_event:Sink<'_>) {
        if self.queued.is_empty() {return;}
        let mut items=std::mem::take(&mut self.queued);
        if !ready(s) || !source::allowed(s) { return; }
        let cwd=s.cwd.clone();
        let Ok(items)=tokio::task::spawn_blocking(move || {
            let Ok(root)=dunce::canonicalize(cwd) else {return vec![]};
            items.retain(|v|v["path"].as_str().is_some_and(|p|local(&root,p)));
            items
        }).await else {return};
        if items.is_empty() || !ready(s) || !source::allowed(s) {return;}
        self.dispatched+=items.len();
        for item in &items {
            if let Some(p)=item["path"].as_str() {self.observed.insert(p.into());}
        }
        let id=format!("trace_{}",uuid::Uuid::new_v4().simple());
        let args=json!({"action":"run","items":items,"code":COLLECT});
        s.history.record(json!({"role":"assistant","novaLearn":true,"stopReason":"toolUse",
            "timestamp":now_ms(),"content":[{"type":"toolCall","name":"flow","id":id,"arguments":args}]}));
        on_event(TurnEvent::ToolStart{id:id.clone(),name:"flow".into(),args:args.clone()});
        let mut runner=State::default();
        let mut pause=None;
        let mut forward=|mut event| {
            if let TurnEvent::ToolProgress{output,..}=&mut event {
                *output=output.replacen("Flow","Flow · 自动补读",1);
            }
            on_event(event);
        };
        let out=Box::pin(runner.execute(s,&id,&args,&mut forward,&mut pause)).await
            .unwrap_or_else(|e|text_outcome(e,true));
        let mut out=tools::govern(out,"flow",&id,s.archive_dir.as_deref());
        let details=out.details.get_or_insert_with(||json!({}));
        let info=json!({"stage":"execute","source":"follow","automatic":details["calls"].as_u64().unwrap_or(0),
            "ok":!out.is_error && details["status"]=="completed" && details.get("originalBytes").is_none(),
            "replay":false,"failed":details["failedItems"]});
        details["trace"]=info.clone();
        monitor::metric("flow_trace",info);
        s.history.record(finish(&id,"flow",out,on_event));
    }
}
