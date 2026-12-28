//! Provider boundary classification for accidental printed protocol. This
//! never produces ToolCall or executable arguments. Parsed JSON is used
//! solely for shape/duplicate checking; canonical provider text stays exact.
use serde_json::Value;
use super::tools::Tool;
const PREFIX:&str="[Called tool ";
const OPEN:&str="<thinking>";
const CLOSE:&str="</thinking>";
const MAX_RECORD:usize=8192;
const MAX_GROUP:usize=64*1024;
const MAX_RECORDS:usize=16;

#[derive(Clone,Debug)]
pub(crate) struct Record {pub name:String,pub args:Value}
#[derive(Clone,Debug)]
pub(crate) struct Observation {pub source:String,pub start:usize,pub end:usize,pub records:Vec<Record>,pub thinking:bool,pub needs_correction:bool}

/// Bounded lookahead at provider boundary. Ordinary output is immediately
/// delivered. Only a potential leading transport envelope can be held;
/// malformed or oversized material is released unmodified.
pub(super) struct Gate {held:String,enabled:bool,released_thought:Option<String>,eligible:bool,saw_text:bool}
impl Gate{
    pub(super) fn new(enabled:bool)->Self{Self{held:String::new(),enabled,released_thought:None,eligible:enabled,saw_text:false}}
    pub(super) fn push(&mut self,delta:String)->String{
        self.saw_text|=!delta.is_empty();
        if !self.enabled{return delta;}
        if self.held.len().saturating_add(delta.len())>MAX_GROUP{
            self.enabled=false;let mut out=std::mem::take(&mut self.held);out.push_str(&delta);return out;
        }
        self.held.push_str(&delta);
        let h=&self.held;
        if let Some(end)=leading_thinking(h){
            if literal_thinking_wrapper(h,end){
                self.enabled=false;return std::mem::take(&mut self.held);
            }
            let remainder=&h[end..];
            let candidate=remainder.trim_start_matches(['\r','\n']);
            // Once a complete plausible wrapper is followed by clearly
            // ordinary answer text, stream just that text immediately.
            // Keep only the bounded raw prefix for exact final attestation
            // or restoration on interruption. Do not hold a normal answer
            // of arbitrary duration behind the upstream formatting.
            if !candidate.trim().is_empty()&&!candidate.starts_with(PREFIX)&&!PREFIX.starts_with(candidate)
                && !candidate.starts_with(OPEN)&&!OPEN.starts_with(candidate){
                let prefix=h[..end].to_owned();let visible=remainder.to_owned();
                self.released_thought=Some(prefix);self.held.clear();self.enabled=false;
                return visible;
            }
        }
        let potential=PREFIX.starts_with(h)||OPEN.starts_with(h)||h.starts_with(OPEN)
            || (h.starts_with(PREFIX)&&possible_records(h));
        if potential{String::new()}else{self.enabled=false;std::mem::take(&mut self.held)}
    }
    pub(super) fn take(&mut self)->String{self.enabled=false;std::mem::take(&mut self.held)}
    pub(super) fn take_released_thought(&mut self)->Option<String>{self.released_thought.take()}
    pub(super) fn final_only(&self)->bool{self.eligible&&!self.saw_text}
}
fn possible_records(s:&str)->bool{
    let mut records=0;
    for line in s.split_inclusive('\n'){
        let done=line.ends_with('\n');
        let line=line.trim_end();
        if line.is_empty(){continue;}
        if line.len()>MAX_RECORD{return false;}
        if done{
            if parse_line(line).is_none(){return false;}
            records+=1;if records>MAX_RECORDS{return false;}
        }else if !possible_line(line){return false;}
    }
    true
}
fn possible_line(line:&str)->bool{
    if PREFIX.starts_with(line){return true;}
    let Some(payload)=line.strip_prefix(PREFIX)else{return false;};
    let Some((name,raw))=payload.split_once(' ')else{
        return ["read","bash","mcp"].iter().any(|n|n.starts_with(payload));
    };
    if !matches!(name,"read"|"bash"|"mcp"){return false;}
    let raw=raw.trim_start();
    if "with ".starts_with(raw){return true;}
    let raw=raw.strip_prefix("with ").unwrap_or(raw);
    let raw=raw.trim_start();
    if raw.is_empty(){return true;}
    if !raw.starts_with('{'){return false;}
    let mut values=serde_json::Deserializer::from_str(raw).into_iter::<Value>();
    match values.next(){
        Some(Ok(value))=>value.is_object()&&matches!(raw[values.byte_offset()..].trim_start(),""|"]"),
        Some(Err(error))=>error.is_eof(),
        None=>true,
    }
}
fn parse_line(line:&str)->Option<Record>{
    if line.len()>MAX_RECORD||line.contains(['\r','\n']){return None;}
    let payload=line.strip_prefix(PREFIX)?.strip_suffix(']')?;
    let (name,raw)=payload.split_once(' ')?;
    if name.is_empty()||name.len()>128||!name.bytes().all(|x|x.is_ascii_alphanumeric()||b"_:-.".contains(&x)){return None;}
    let raw=raw.trim_start();let raw=raw.strip_prefix("with ").unwrap_or(raw);
    let args=serde_json::from_str::<Value>(raw).ok()?;
    if !args.is_object(){return None;}
    Some(Record{name:name.into(),args})
}
fn nonempty(v:&Value)->bool{v.as_str().is_some_and(|s|!s.trim().is_empty())}
fn valid(record:&Record,tools:&[Tool])->bool{
    let Some(tool)=tools.iter().find(|t|t.name==record.name)else{return false;};
    let Some(args)=record.args.as_object()else{return false;};
    let Some(properties)=tool.parameters["properties"].as_object()else{return false;};
    if args.keys().any(|k|!properties.contains_key(k)){return false;}
    if tool.parameters["required"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|k|!args.contains_key(k)){return false;}
    let a=&record.args;
    match record.name.as_str(){
        "read"=>nonempty(&a["path"])
            && ["offset","limit"].iter().all(|k|args.get(*k).is_none_or(|v|v.as_u64().is_some_and(|n|n>0)))
            && args.get("ranges").is_none_or(|v|v.as_array().is_some_and(|v|!v.is_empty()&&v.len()<=16&&v.iter().all(|p|p.as_array().is_some_and(|x|x.len()==2&&x[0].as_u64().is_some_and(|n|n>0)&&x[1].as_u64().is_some_and(|n|n>0))))),
        "bash"=>nonempty(&a["command"])&&args.get("timeout").is_none_or(|v|v.as_u64().is_some_and(|n|(1..=600).contains(&n)))
            && args.get("detach").is_none_or(|v|v.as_bool()==Some(false)),
        "mcp"=>match a["op"].as_str(){
            Some("list")=>args.keys().all(|k|matches!(k.as_str(),"op"|"server"|"cursor"|"query"|"limit"))
                && ["server","cursor","query"].iter().all(|k|args.get(*k).is_none_or(|v|v.is_string()))
                && args.get("limit").is_none_or(|v|v.as_u64().is_some_and(|n|(1..=50).contains(&n))),
            Some("describe")=>args.keys().all(|k|matches!(k.as_str(),"op"|"server"|"tool"))&&nonempty(&a["server"])&&nonempty(&a["tool"]),
            Some("call")=>args.keys().all(|k|matches!(k.as_str(),"op"|"server"|"tool"|"arguments"|"auto_describe"|"schema_revision"))
                && nonempty(&a["server"])&&nonempty(&a["tool"])&&args.get("arguments").is_none_or(Value::is_object)
                && args.get("auto_describe").is_none_or(Value::is_boolean)
                && args.get("schema_revision").is_none_or(|v|v.as_str().is_some_and(|s|!s.is_empty()&&s.len()<=64)),
            _=>false,
        },
        _=>false,
    }
}

/// Exact balanced leading wrapper, bounded nesting. These are textual
/// upstream formatting rather than signed native reasoning.
fn leading_thinking(s:&str)->Option<usize>{
    if !s.starts_with(OPEN){return None;}
    let mut offset=OPEN.len();let mut depth=1;
    while offset<s.len(){
        let tail=&s[offset..];let a=tail.find(OPEN);let b=tail.find(CLOSE);
        match(a,b){
            (Some(i),Some(j)) if i<j=>{depth+=1;if depth>8{return None;}offset+=i+OPEN.len();}
            (_,Some(j))=>{depth-=1;offset+=j+CLOSE.len();if depth==0{return Some(offset);}}
            _=>return None,
        }
    }
    None
}
fn literal_thinking_wrapper(source:&str,end:usize)->bool{
    let inner=&source[OPEN.len()..end-CLOSE.len()];
    inner.lines().any(|line|{
        let l=line.trim_start();
        l.as_bytes().starts_with(&[96;3])||l.starts_with("~~~")||l.starts_with('>')||l.starts_with("<pre")||l.starts_with("<code")
    })
}
/// The host separately verifies user intent, actual receipts, cancellation,
/// and the existing recovery budget. Bare single records stay ambiguous
/// unless corroborated by a complete leading transport thinking envelope.
pub(super) fn classify(source:&str,tools:&[Tool],formal:bool)->Option<Observation>{
    if source.is_empty(){return None;}
    let think_end=leading_thinking(source);
    if source.starts_with(OPEN)&&think_end.is_none(){return None;}
    if think_end.map_or(source.len()>MAX_GROUP,|end|end>MAX_GROUP||literal_thinking_wrapper(source,end)){return None;}
    // Do not discard indentation on a putative protocol record: that would
    // convert an ordinary quoted/indented code example to an envelope.
    let tail=source.get(think_end.unwrap_or(0)..)?.trim_end().trim_start_matches(['\r','\n']);
    let mut records=Vec::new();
    if tail.starts_with(PREFIX){
        if source.len()>MAX_GROUP{return None;}
        for line in tail.lines().filter(|l|!l.trim().is_empty()){
            let record=parse_line(line.trim_end())?;
            if !valid(&record,tools){return None;}
            records.push(record);if records.len()>MAX_RECORDS{return None;}
        }
        if records.len()<2&&think_end.is_none(){return None;}
        return Some(Observation{source:source.into(),start:0,end:source.len(),records,thinking:think_end.is_some(),needs_correction:!formal});
    }
    let mut end=think_end?;
    if tail.is_empty(){
        // A text-only thinking reply may end with whitespace. The complete
        // observed envelope includes it, so the same exact marker can
        // monotonically acknowledge the corrective request.
        if source.len()>MAX_GROUP{return None;}
        end=source.len();
    }
    Some(Observation{source:source.into(),start:0,end,records,thinking:true,needs_correction:!formal&&tail.is_empty()})
}
/// Final canonical response must contain exactly the same original streamed
/// source. No reconstruction from provider prose or mismatched SSE.
pub(super) fn final_observation(source:&str,parts:&[Value],tools:&[Tool])->Option<Observation>{
    let mut texts=parts.iter().filter(|p|p["type"]=="text").filter_map(|p|p["text"].as_str());
    if texts.next()!=Some(source)||texts.next().is_some(){return None;}
    classify(source,tools,parts.iter().any(|p|p["type"]=="toolCall"))
}
/// Some providers send only authoritative terminal JSON, without a text
/// delta. Inspect its single actual canonical text part, not fabricated
/// arguments or reconstructed fragments; only the same narrow classifier
/// may produce a projection/repair decision.
pub(super) fn final_unstreamed(parts:&[Value],tools:&[Tool])->Option<Observation>{
    let mut texts=parts.iter().filter(|p|p["type"]=="text").filter_map(|p|p["text"].as_str());
    let source=texts.next()?;
    if texts.next().is_some(){return None;}
    classify(source,tools,parts.iter().any(|p|p["type"]=="toolCall"))
}
/// The bridge separately checks that every visible streamed suffix exactly
/// matches the final canonical text before replacing the provisional row.
pub(super) fn final_released_thought(prefix:&str,parts:&[Value],tools:&[Tool])->Option<Observation>{
    let mut texts=parts.iter().filter(|p|p["type"]=="text").filter_map(|p|p["text"].as_str());
    let source=texts.next()?;
    if texts.next().is_some()||!source.starts_with(prefix){return None;}
    let o=classify(source,tools,parts.iter().any(|p|p["type"]=="toolCall"))?;
    (o.thinking&&o.records.is_empty()&&!o.needs_correction&&o.end==prefix.len()).then_some(o)
}

#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::json;
    fn tools()->Vec<Tool>{
        [
            ("read",json!({"properties":{"path":{},"offset":{},"limit":{},"ranges":{}},"required":["path"]})),
            ("bash",json!({"properties":{"command":{},"timeout":{},"detach":{}},"required":["command"]})),
            ("mcp",json!({"properties":{"op":{},"server":{},"tool":{},"arguments":{},"auto_describe":{},"schema_revision":{},"cursor":{},"query":{},"limit":{}},"required":["op"]})),
        ].into_iter().map(|(name,parameters)|Tool{name,description:String::new(),parameters}).collect()
    }
    const GROUP:&str=concat!(
        "[Called tool read with {\"path\":\"a.txt\"}]\n",
        "[Called tool read with {\"path\":\"b.txt\",\"offset\":1}]\n",
        "[Called tool read with {\"path\":\"c.txt\"}]\n",
        "[Called tool mcp with {\"op\":\"describe\",\"server\":\"fixture\",\"tool\":\"lookup\"}]\n",
        "[Called tool mcp with {\"op\":\"call\",\"server\":\"fixture\",\"tool\":\"lookup\",\"arguments\":{}}]\n",
        "[Called tool bash with {\"command\":\"echo synthetic\"}]"
    );
    #[test]
    fn six_record_envelope_is_held_across_every_prefix_and_not_a_tool_dispatch(){
        let mut gate=Gate::new(true);
        for c in GROUP.chars(){assert!(gate.push(c.to_string()).is_empty());}
        assert_eq!(gate.take(),GROUP);
        let parts=[json!({"type":"text","text":GROUP})];
        let observation=final_observation(GROUP,&parts,&tools()).unwrap();
        assert_eq!(observation.records.len(),6);assert!(observation.needs_correction);
        assert_eq!(observation.source,GROUP);assert_eq!((observation.start,observation.end),(0,GROUP.len()));
        let with_formal=[parts[0].clone(),json!({"type":"toolCall","id":"actual","name":"read","arguments":{"path":"a.txt"}})];
        assert!(!final_observation(GROUP,&with_formal,&tools()).unwrap().needs_correction);
        assert!(final_observation("changed",&parts,&tools()).is_none());
        assert!(Gate::new(true).final_only());assert!(!Gate::new(false).final_only());
        assert_eq!(final_unstreamed(&parts,&tools()).unwrap().records.len(),6);
        assert!(final_observation(GROUP,&[parts[0].clone(),json!({"type":"text","text":"later"})],&tools()).is_none());
    }
    #[test]
    fn gate_releases_ordinary_inline_examples_invalid_shapes_and_bounds(){
        for text in [
            "Ordinary answer", "Example: [Called tool read with {\"path\":\"a.txt\"}]",
            "[Called tool read with {\"path\":\"a.txt\"}] ordinary suffix",
            "[Called tool read with {\"path\":\"a.txt\"}]\nnot a protocol record",
            "[Called tool unknown with {\"x\":1}]",
        ]{
            let mut gate=Gate::new(true);let visible=gate.push(text.into());
            assert_eq!(visible,text);assert!(gate.take().is_empty());
        }
        for text in [
            "[Called tool read with {\"path\":\"a.txt\"}]",
            "[Called tool read with {\"path\":\"a.txt\"}]\n[Called tool bash with {\"command\":\"echo x\",\"detach\":true}]",
            "[Called tool read with {\"path\":\"a.txt\"}]\n[Called tool mcp with {\"op\":\"call\",\"server\":\"a\",\"tool\":\"b\",\"arguments\":null}]",
            "[Called tool read with {\"path\":\"a.txt\"}]\n [Called tool read with {\"path\":\"b.txt\"}]",
            "<thinking>unclosed thought",
            "<thinking>\n> literal quote\n</thinking>",
        ]{assert!(classify(text,&tools(),false).is_none(),"{text}");}
        let mut gate=Gate::new(true);let prefix="[Called tool read with {\"path\":\"";
        assert!(gate.push(prefix.into()).is_empty());
        let big="x".repeat(MAX_GROUP);
        assert_eq!(gate.push(big.clone()),format!("{prefix}{big}"));
        assert!(gate.take().is_empty());
        let mut disabled=Gate::new(false);assert_eq!(disabled.push(GROUP.into()),GROUP);
    }
    #[test]
    fn balanced_nested_textual_thought_preserves_answer_and_raw_source(){
        let raw="<thinking>outer <thinking>inner</thinking> done</thinking>";
        let answer=format!("{raw}\nFinal response.");
        let mut gate=Gate::new(true);
        assert!(gate.push(raw.into()).is_empty());
        assert!(gate.push("\n".into()).is_empty());
        assert_eq!(gate.push("F".into()),"\nF");
        assert_eq!(gate.push("inal response.".into()),"inal response.");
        assert!(gate.take().is_empty());assert_eq!(gate.take_released_thought().as_deref(),Some(raw));
        let parts=[json!({"type":"text","text":answer})];
        assert!(final_released_thought(raw,&parts,&tools()).is_some());
        assert!(final_released_thought("wrong prefix",&parts,&tools()).is_none());
        let o=classify(&answer,&tools(),false).unwrap();
        assert!(o.thinking&&!o.needs_correction);assert_eq!(o.end,raw.len());assert_eq!(&o.source[o.end..],"\nFinal response.");
        assert!(classify(raw,&tools(),false).unwrap().needs_correction);
        let trailing=format!("{raw}\n \r\n");
        let only=classify(&trailing,&tools(),false).unwrap();assert!(only.needs_correction);assert_eq!(only.end,trailing.len());
        assert!(!classify(raw,&tools(),true).unwrap().needs_correction);
        let combined=format!("{raw}\n{GROUP}");
        let o=classify(&combined,&tools(),false).unwrap();assert!(o.thinking&&o.needs_correction);assert_eq!(o.records.len(),6);
        let quoted=format!("{raw}\n    [Called tool read with {{\"path\":\"a.txt\"}}]");
        let o=classify(&quoted,&tools(),false).unwrap();assert_eq!(o.records.len(),0);assert!(!o.needs_correction);
    }
}
