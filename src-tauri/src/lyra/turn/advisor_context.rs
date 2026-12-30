//! Host-owned task context. Model prose, tool results and generated control
//! messages are data, not a new human task or a grant to work on another one.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MAX_ATTACHMENT_TURNS: usize = 32;
const MAX_PRIOR_ANSWER_BYTES: usize = 16 * 1024;

pub(super) fn raw_user(input: Option<&Value>) -> String {
    input.filter(|v| v["role"] == "user")
        .map(|v| v["hostAdvisorInput"]["raw"].as_str().map(str::to_owned)
            .unwrap_or_else(|| super::super::history::text_content(&v["content"])))
        .unwrap_or_default()
}
pub(super) fn host_event(input: Option<&Value>) -> bool {
    input.is_some_and(|v| v["hostAdvisorInput"]["kind"] == "host")
}
pub(super) fn steer(input: Option<&Value>) -> bool {
    input.is_some_and(|v| v["hostAdvisorInput"]["kind"] == "steer")
}
pub(crate) fn stamp(input: &mut Value, raw: &str, kind: &str, attachments_missing: bool) {
    input["hostAdvisorInput"] = json!({"raw":raw,"kind":kind,"attachmentsMissing":attachments_missing});
}

fn normalized(text: &str) -> String {
    text.trim().trim_end_matches(['。','！','？','.','!','?']).trim().to_ascii_lowercase()
}
/// These are unambiguously dependent clauses, not all short messages.
pub(super) fn reference_request(text: &str) -> bool {
    matches!(normalized(text).as_str(),
        "修复这个"|"修一下这个"|"把这个修好"|"改一下这个"|"修改这个"|"改这个"|"优化这个"|
        "这个改下"|"这个修一下"|"这个改一下"|"这个也修复下"|"修复下"|"优化下"|
        "按这个修复"|"按这个改"|"按这个做"|"按方案做"|"照这个改"|"按刚才的方案做"|
        "fix this"|"fix it"|"implement this"|"do this"|"apply this")
}
pub(super) fn apply_previous_plan(text:&str)->bool{
    matches!(normalized(text).as_str(),"按方案做"|"按这个做"|"照这个改"|"按刚才的方案做"|"apply this"|"implement this")
}
pub(super) fn natural_continuation(text: &str) -> bool {
    let text = normalized(text);
    matches!(text.as_str(),"继续把原来的改动做完"|"继续完成原任务"|"继续完成这个任务"|"继续把原任务做完"|
        "接着做原来的任务"|"接着把原来的任务做完"|"继续之前的任务"|"继续原来的任务"|"继续刚才的工作"|
        "continue the original task"|"continue the previous task"|"finish the original task")
}
pub(super) fn independent_steer(text: &str) -> bool {
    let t = normalized(text);
    ["新任务：","新任务:","另一个任务：","另一个任务:","另开任务：","另开任务:","改做：","改做:",
        "new task:","different task:"].iter().any(|prefix|t.starts_with(prefix))
}

fn media_blocks(v: &Value) -> impl Iterator<Item=&Value> {
    v["content"].as_array().into_iter().flatten()
        .filter(|p| p["type"] == "image" || p.get("novaAttachment").is_some())
}
pub(super) fn has_media(input:Option<&Value>)->bool{
    input.is_some_and(|v|media_blocks(v).next().is_some())
}
pub(super) fn has_related_context(input:Option<&Value>)->bool{
    input.is_some_and(|v|v["hostAdvisorInput"]["relatedContext"]==true&&!host_event(Some(v))&&
        super::super::history::text_content(&v["content"])!=raw_user(Some(v)))
}
fn source_hash(v: &Value) -> String {
    let mut h=Sha256::new();
    let raw=raw_user(Some(v));
    h.update((raw.len() as u64).to_le_bytes());h.update(raw.as_bytes());
    // A trusted explicit stage reference can carry a separate, augmented
    // user text vector. Bind that vector too, not just the short instruction.
    if has_related_context(Some(v)){
        let content=super::super::history::text_content(&v["content"]);
        h.update((content.len() as u64).to_le_bytes());h.update(content.as_bytes());
    }
    if let Some(paths)=v["hostAdvisorInput"].get("missingPaths"){
        let bytes=serde_json::to_vec(paths).unwrap_or_default();
        h.update((bytes.len() as u64).to_le_bytes());h.update(bytes);
    }
    for block in media_blocks(v) {
        let bytes=serde_json::to_vec(block).unwrap_or_default();
        h.update((bytes.len() as u64).to_le_bytes());h.update(bytes);
    }
    format!("{:x}",h.finalize())
}
/// A user can explicitly restate the complete source, including supplied
/// attachments (or explicitly declaring that the old attachments are no
/// longer needed). Do not guess that any arbitrary extra image fills a gap.
pub(super) fn complete_restatement(text:&str)->bool{
    ["完整任务：","完整任务:","重新提供完整需求：","重新提供完整需求:","完整需求：","完整需求:","以本次完整材料为准：","以本次完整材料为准:",
        "replace with complete task:","complete task:"].iter().any(|p|normalized(text).strip_prefix(p).is_some_and(|rest|!rest.trim().is_empty()))
}
fn missing_attachments(v:&Value) -> bool {
    if v.get("hostAdvisorInput").is_some(){return v["hostAdvisorInput"]["attachmentsMissing"]==true;}
    v["content"].as_array().is_some_and(|a|a.iter().any(|p|
            p["type"]=="text"&&p.get("novaAttachment").is_none()&&p["text"].as_str()
                .is_some_and(|t|t.lines().any(|line|line.starts_with("Attached file: ")))))
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Source { pub(super) index:usize, digest:String }
impl Source {
    fn new(index:usize,input:&Value)->Self { Self{index,digest:source_hash(input)} }
    fn get<'a>(&self, history:&'a [Value])->Option<&'a Value> {
        history.get(self.index).filter(|m|m["role"]=="user"&&!host_event(Some(m))&&source_hash(m)==self.digest)
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct TaskContext {
    anchor: Option<Source>,
    #[serde(default)] media: Vec<Source>,
    #[serde(default)] context: Vec<Source>,
    #[serde(default)] missing: bool,
    #[serde(default)] pending_attachments: Vec<String>,
    #[serde(default)] unknown_missing: bool,
}
impl TaskContext {
    pub(super) fn start(index:usize, input:&Value)->Self {
        let mut c=Self{anchor:Some(Source::new(index,input)),media:Vec::new(),context:Vec::new(),missing:false,pending_attachments:Vec::new(),unknown_missing:false};
        c.include(index,input);c
    }
    pub(super) fn can_restate(&self,input:&Value)->bool{
        if missing_attachments(input)||!complete_restatement(&raw_user(Some(input))){return false;}
        // The user explicitly says this is the complete task/material. Treat
        // this as a new trusted anchor in the SAME matter, not an inferred
        // repair of unknown old media indices.
        true
    }
    pub(super) fn include(&mut self,index:usize,input:&Value) {
        // Older unchecked checkpoints remain unknown; do not guess that an
        // arbitrary new image replaces them. A host-recorded missing path can
        // be resolved by a later trusted selection of the same attachment.
        if self.missing&&self.pending_attachments.is_empty(){self.unknown_missing=true;}
        if missing_attachments(input){
            let paths=input["hostAdvisorInput"]["missingPaths"].as_array().filter(|a|!a.is_empty());
            if let Some(paths)=paths{
                for path in paths{
                    if let Some(path)=path.as_str().filter(|p|!p.trim().is_empty()){
                        if !self.pending_attachments.contains(&path.to_owned()){self.pending_attachments.push(path.to_owned());}
                    }else{self.unknown_missing=true;}
                }
            }else{self.unknown_missing=true;}
        }
        for block in media_blocks(input){
            if let Some(path)=super::super::attachments::capture_read_path(block){
                self.pending_attachments.retain(|p|!super::super::attachments::same_attachment_path(p,path));
            }
        }
        self.missing=self.unknown_missing||!self.pending_attachments.is_empty();
        if has_related_context(Some(input)){
            let source=Source::new(index,input);
            if !self.context.contains(&source){
                if self.context.len()==MAX_ATTACHMENT_TURNS{self.require_material();}
                else{self.context.push(source);}
            }
        }
        if media_blocks(input).next().is_some() {
            let source=Source::new(index,input);
            if !self.media.contains(&source) {
                if self.media.len()==MAX_ATTACHMENT_TURNS { self.require_material(); }
                else { self.media.push(source); }
            }
        }
    }
    /// Only reconstruct an old checkpoint if its exact user source still
    /// matches the saved task in THIS session, not the latest arbitrary row.
    pub(super) fn legacy(history:&[Value],origin:usize,task:&str)->Self {
        history.get(origin).filter(|v|v["role"]=="user"&&!host_event(Some(v))
            && !task.trim().is_empty() && super::super::history::text_content(&v["content"])==task)
            .map(|v|Self::start(origin,v)).unwrap_or_default()
    }
    pub(super) fn has_anchor(&self)->bool {self.anchor.is_some()}
    pub(super) fn verified(&self,history:&[Value])->bool {
        self.anchor.as_ref().is_some_and(|a|a.get(history).is_some())
            &&self.context.iter().all(|source|source.get(history).is_some())
            &&self.media.iter().all(|source|source.get(history).is_some())
    }
    pub(super) fn incomplete(&self)->bool {self.missing}
    pub(super) fn require_material(&mut self) {self.missing=true;self.unknown_missing=true;}
    /// A read-only consultation or exact attachment snapshot read can use
    /// individually verified current-matter sources even when others are absent.
    /// The bool separately records whether the complete original is established.
    pub(super) fn available_blocks<'a>(&self,history:&'a [Value])->(Vec<&'a Value>,bool){
        let mut complete=!self.missing&&self.verified(history);
        let mut blocks=Vec::new();let mut seen=std::collections::HashSet::new();
        for source in &self.media {
            let Some(row)=source.get(history)else{complete=false;continue;};
            for block in media_blocks(row){
                let digest=Sha256::digest(serde_json::to_vec(block).unwrap_or_default());
                if seen.insert(digest){blocks.push(block);}
            }
        }
        (blocks,complete)
    }
    pub(super) fn blocks<'a>(&self,history:&'a [Value])->Result<Vec<&'a Value>,String> {
        if self.missing {return Err("原任务的引用或附件不完整，请重新提供完整需求并附上全部必要资料（例如“完整需求：……”）。".into());}
        if self.anchor.is_some()&&!self.verified(history) {return Err("原任务正文来源已无法核对，请重新说明准确需求。".into());}
        let mut blocks=Vec::new();let mut seen=std::collections::HashSet::new();
        for source in &self.media {
            let row=source.get(history).ok_or("原任务的附件来源已无法核对，请重新附上资料。")?;
            for block in media_blocks(row){
                let digest=Sha256::digest(serde_json::to_vec(block).unwrap_or_default());
                if seen.insert(digest){blocks.push(block);}
            }
        }
        Ok(blocks)
    }
    /// Same original matter, only the latest preceding visible assistant
    /// conclusion. Never include thoughts, arbitrary tools or another task.
    pub(super) fn preceding_answer(&self,history:&[Value])->Option<String> {
        let anchor=self.anchor.as_ref()?;
        anchor.get(history)?;
        for m in history.get(anchor.index+1..)?.iter().rev() {
            if m["role"]=="user" && !host_event(Some(m)) {
                if super::super::history::text_content(&m["content"])==super::TURN_ABORTED_NOTE{continue;}
                // The stable anchor can have real supplements; their answer
                // is data belonging to the same matter, not an authorization.
                if raw_user(Some(m)).is_empty(){continue;}
                break;
            }
            if m["role"]!="assistant"||m["hostAdvisorStage"]==true
                || m["stopReason"]!="stop" && m["stopReason"]!="endTurn" && m["stopReason"]!="end_turn" {continue;}
            let answer=super::super::history::text_content(&m["content"]);
            if answer.is_empty(){continue;}
            if answer.len()<=MAX_PRIOR_ANSWER_BYTES {return Some(answer);}
            // An incomplete implicit reference is not resolved by silently clipping.
            return None;
        }
        None
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    fn input(raw:&str,kind:&str,media:Vec<Value>)->Value{
        let mut c=vec![json!({"type":"text","text":raw})];c.extend(media);
        let mut v=json!({"role":"user","content":c});stamp(&mut v,raw,kind,false);v
    }
    #[test]
    fn exact_same_matter_attachment_sources_survive_text_only_and_new_media(){
        let first=input("修改 sample.rs","user",vec![json!({"type":"image","mimeType":"image/png","data":"YWJj"})]);
        let supplement=input("不要改配置","steer",vec![]);
        let callback=input("后台通知","host",vec![]);
        let added=input("新图片","steer",vec![json!({"type":"image","mimeType":"image/png","data":"ZGVm"})]);
        let mut h=vec![first,supplement,callback,added];
        let mut source=TaskContext::start(0,&h[0]);source.include(1,&h[1]);source.include(3,&h[3]);
        assert_eq!(source.blocks(&h).unwrap().len(),2);
        let standalone=input("另一个任务","user",vec![]);h.push(standalone);
        assert!(TaskContext::start(4,&h[4]).blocks(&h).unwrap().is_empty());
        h[0]["content"][1]["data"]=json!("changed");
        assert!(source.blocks(&h).is_err(),"history identity mismatch must not read another attachment");
    }
    #[test]
    fn short_reference_reads_same_source_visible_answer_not_thoughts_or_tools(){
        let first=input("sample.rs 为何返回错误","user",vec![]);
        let answer=json!({"role":"assistant","stopReason":"stop","content":[
            {"type":"thinking","thinking":"PRIVATE_THOUGHT"},{"type":"text","text":"实际原因：value 返回了错误值"}]});
        let source=TaskContext::start(0,&first);
        let h=vec![first,answer,json!({"role":"toolResult","content":[{"type":"text","text":"UNRELATED_TOOL"}]})];
        assert_eq!(source.preceding_answer(&h).as_deref(),Some("实际原因：value 返回了错误值"));
        assert!(reference_request("修复这个"));assert!(!reference_request("修复 other.rs 的代码"));
        assert!(natural_continuation("继续把原来的改动做完"));
        assert!(independent_steer("另一个任务：修复其他文件"));
    }
    #[test]
    fn missing_snapshot_is_visible_and_only_exact_legacy_body_is_trusted(){
        let mut v=input("原需求","user",vec![]);
        v["hostAdvisorInput"]["attachmentsMissing"]=json!(true);
        let sources=TaskContext::start(0,&v);assert!(sources.blocks(&[v.clone()]).is_err());
        assert!(TaskContext::legacy(&[v.clone()],0,"原需求").verified(&[v.clone()]));
        assert!(!TaskContext::legacy(&[v.clone()],0,"其他需求").verified(&[v.clone()]));
        let mut context=input("修复这个","user",vec![]);
        context["content"][0]["text"]=json!("[Stage source] actual context\n修复这个");
        context["hostAdvisorInput"]["relatedContext"]=json!(true);
        assert!(has_related_context(Some(&context)));
        stamp(&mut context,"修复这个","host",false);assert!(!has_related_context(Some(&context)));
    }

    #[test]
    fn exact_explicit_context_is_bound_and_complete_restatement_recovers_missing_material(){
        let initial=input("修复这个","user",vec![]);
        let mut source=TaskContext::start(0,&initial);source.require_material();
        let extra=input("再补充一些细节","user",vec![]);
        assert!(!source.can_restate(&extra),"unknown gap cannot be guessed from a supplement");
        let replacement=input("完整需求：修改 sample.rs，使 value 返回9。","steer",vec![json!({"type":"image","mimeType":"image/png","data":"YWJj"})]);
        assert!(source.can_restate(&replacement));
        let mut resolved=TaskContext::start(1,&replacement);
        let mut related=input("补充","steer",vec![]);
        related["content"][0]["text"]=json!("可信本轮引用：必须保留原函数签名\n补充");
        related["hostAdvisorInput"]["relatedContext"]=json!(true);resolved.include(2,&related);
        let mut history=vec![initial,replacement,related];
        assert!(!resolved.incomplete());assert!(resolved.verified(&history));
        assert_eq!(resolved.blocks(&history).unwrap().len(),1);
        history[2]["content"][0]["text"]=json!("替换成不同上下文\n补充");
        assert!(!resolved.verified(&history));assert!(resolved.blocks(&history).is_err());
    }
}
