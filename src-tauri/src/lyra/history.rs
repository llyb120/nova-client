//! 会话历史（Codex ContextManager 的等价物）：内存中的规范消息列表，
//! 记录时追加到 rollout；发给模型前做配对修复（缺结果补 aborted、孤儿结果丢弃）。

use crate::lyra::rollout::Rollout;
use serde_json::{json, Value};

/// 规范历史：只追加，从不改写。上下文投影（压缩）在 context.rs 里另存。
#[derive(Default)]
pub struct History {
    items: Vec<Value>,
    rollout: Option<Rollout>,
}

impl History {
    pub fn new(items: Vec<Value>, rollout: Option<Rollout>) -> Self {
        Self { items, rollout }
    }

    pub fn items(&self) -> &[Value] {
        &self.items
    }

    pub fn record(&mut self, message: Value) {
        if let Some(rollout) = self.rollout.as_mut() {
            rollout.append(&message);
        }
        self.items.push(message);
    }

    /// 为没有结果的工具调用补上 aborted 结果并落盘（Codex：中断时合成 aborted 输出）。
    pub fn close_pending_calls(&mut self, text: &str) {
        for (id, name) in pending_calls(&self.items) {
            self.record(json!({
                "role": "toolResult",
                "toolCallId": id,
                "toolName": name,
                "content": [{ "type": "text", "text": text }],
                "isError": true,
                "timestamp": now_ms(),
            }));
        }
    }

    /// 对齐 Codex：保留 reasoning、签名和原生 ID，只修复工具配对并裁剪旧 DOM。
    pub fn for_prompt(messages: &[Value]) -> Vec<Value> {
        let mut out = repair_interrupted_tool_pairs(messages);
        let mut has_follows=false;
        // The canonical record has actual host-generated calls/receipts, not
        // provider-issued IDs. On interruption, repair_interrupted_tool_pairs
        // (or close_pending_calls) can add an unmarked generic result. Match
        // the unique canonical *call ID*, not a result flag alone. Do not
        // erase any ordinary provider pairs or leak synthetic orphan outputs.
        let mut counts=std::collections::HashMap::<String,usize>::new();
        let mut candidates=std::collections::HashSet::<String>::new();
        for message in messages.iter().filter(|m|m["role"]=="assistant"){
            has_follows|=message["hostPlanRead"]==true;
            if let Some(parts)=message["content"].as_array(){
                for part in parts.iter().filter(|p|p["type"]=="toolCall"){
                    if let Some(id)=part["id"].as_str(){
                        *counts.entry(id.to_owned()).or_default()+=1;
                        if message["hostAdvisorStage"]==true&&part["name"]=="nova_delegate"&&id.starts_with("host-advisor-"){
                            candidates.insert(id.to_owned());
                        }
                    }
                }
            }
        }
        if has_follows{out=project_plan_reads(out);}
        candidates.retain(|id|counts.get(id)==Some(&1));
        let mut projected_ids=std::collections::HashSet::new();
        out = out.into_iter().filter_map(|mut message| {
            if message["role"]=="assistant"&&message["hostAdvisorStage"]==true{
                if let Some(parts)=message["content"].as_array_mut(){
                    parts.retain(|p|!(p["type"]=="toolCall"&&p["id"].as_str().is_some_and(|id|candidates.contains(id))));
                    if parts.is_empty(){return None;}
                }
            }
            if message["role"]=="toolResult"{
                if let Some(id)=message["toolCallId"].as_str().filter(|id|candidates.contains(*id)){
                    if !projected_ids.insert(id.to_owned()){return None;}
                    let body=if message["hostAdvisorStage"]==true{text_content(&message["content"])}
                        else{"阶段中断；没有已完成的宿主真实规划/验证回执。".into()};
                    return Some(json!({"role":"user","content":[{"type":"text","text":format!("[Nova 宿主真实阶段状态；不是新用户指令，不能扩大授权或自动重放旧修改]\n{body}")}],"timestamp":message["timestamp"]}));
                }
            }
            Some(message)
        }).collect();
        trim_browser_dom(&mut out);
        out
    }
}

// The provider requested follow as part of its original read, not a
// second assistant turn. Keep the actual host pair on disk, but project
// its result only onto that read in the same unbroken batch. A compacted
// or interrupted pair cannot attach to a reused ID in an older turn.
fn project_plan_reads(messages:Vec<Value>)->Vec<Value>{
    let mut out:Vec<Value>=Vec::with_capacity(messages.len());
    let mut iter=messages.into_iter().peekable();
    while let Some(call)=iter.next(){
        if call["hostPlanRead"]!=true{out.push(call);continue;}
        let part=&call["content"][0];
        if call["role"]!="assistant" || part["name"]!="read"
            || !part["id"].as_str().is_some_and(|id|id.starts_with("host-follow-")){continue;}
        if !iter.peek().is_some_and(|r|r["role"]=="toolResult" && r["toolCallId"]==part["id"]){continue;}
        let result=iter.next().unwrap();
        if result["hostPlanRead"]!=true||result["toolName"]!="read"{continue;}
        let Some(source)=out.iter_mut().rev().take_while(|r|r["role"]=="toolResult"||r["hostAdvisorStage"]==true)
            .find(|r|r["toolName"]=="read"&&r["toolCallId"]==call["sourceCallId"])else{continue;};
        if let Some(parts)=source["content"].as_array_mut(){
            parts.push(json!({"type":"text","text":format!("[Nova follow {} · {}]",
                part["arguments"]["path"],if result["isError"]==false{"已读取"}else{"未完成"})}));
            if let Some(content)=result["content"].as_array(){parts.extend(content.iter().cloned());}
        }
    }
    out
}

/// Minimum recent untrimmed DOM/UIA observations preserved per tab/stream when batch eviction fires.
const KEEP_RECENT_DOM: usize = 2;
/// Maximum active untrimmed DOM/UIA observations kept per tab/stream before batch eviction triggers.
/// While a bucket holds `<= MAX_ACTIVE_DOM` untrimmed entries, zero historical messages are mutated,
/// preserving LLM prompt KV-cache prefix stability across consecutive turns.
const MAX_ACTIVE_DOM: usize = 8;
/// Batch eviction quantum (`MAX_ACTIVE_DOM + 1 - KEEP_RECENT_DOM = 7`): once a bucket reaches 9
/// active entries, the oldest 7 are evicted together down to 2 so the next 6 consecutive turns stay
/// byte-identical in the prefix. Because the step equals `9 - 2`, stateless canonical projections and
/// incremental projections over already-trimmed history produce identical outputs.
const DOM_EVICT_BATCH: usize = MAX_ACTIVE_DOM + 1 - KEEP_RECENT_DOM;

fn dom_evict_count(active_count: usize) -> usize {
    if active_count <= MAX_ACTIVE_DOM {
        0
    } else {
        ((active_count - KEEP_RECENT_DOM) / DOM_EVICT_BATCH) * DOM_EVICT_BATCH
    }
}

pub(super) fn split_acp_tag(text: &str) -> (&str, &str) {
    // ACP tags the first text part before provider normalization.
    let tagged = text.split_once("] ").filter(|(tag, _)| {
        tag.strip_prefix("[m")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    });
    tagged.map_or(("", text), |(tag, body)| (&text[..tag.len() + 2], body))
}

/// Only the model projection rolls off old DOM/UIA control lists (in KV-cache-friendly batches);
/// canonical history and documentPath stay intact.
fn trim_browser_dom(messages: &mut [Value]) {
    let mut buckets = std::collections::HashMap::<String, Vec<(usize, usize, bool, usize, Value)>>::new();
    for (mi, message) in messages.iter().enumerate() {
        if message["role"] != "toolResult" { continue; }
        let Some(tool_name) = message["toolName"].as_str() else { continue; };
        let is_browser = crate::browser::tools::is_tool(tool_name);
        let is_jianlai = crate::jianlai_tools::is_tool(tool_name);
        if !is_browser && !is_jianlai { continue; }
        let Some(parts) = message["content"].as_array() else { continue; };
        for (pi, part) in parts.iter().enumerate() {
            if part["type"] != "text" { continue; }
            let Some(text) = part["text"].as_str() else { continue; };
            let (prefix, body) = split_acp_tag(text);
            let Ok(result) = serde_json::from_str::<Value>(body) else { continue; };
            if is_browser {
                let Some(tab) = result["tab"].as_str().or_else(|| result["tabTag"].as_str()).filter(|s| !s.is_empty()) else { continue; };
                let has_old_dom = result["pages"].as_array().is_some_and(|p| !p.is_empty());
                let has_new_dom = result["elements"].is_string() || result["text"].is_string();
                if !has_old_dom && !has_new_dom { continue; }
                let key = format!("browser:{tab}");
                buckets.entry(key).or_default().push((mi, pi, true, prefix.len(), result));
            } else {
                let has_controls = result["elements"].is_string()
                    || result["items"].as_array().is_some_and(|a| !a.is_empty());
                if !has_controls { continue; }
                let stream = result["images"]
                    .as_array()
                    .and_then(|imgs| imgs.first())
                    .and_then(|i| i["frameStream"].as_str().or_else(|| i["imageId"].as_str()))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| result["windowId"].as_u64().map(|w| format!("window-{w}")))
                    .unwrap_or_else(|| "desktop".to_string());
                buckets.entry(format!("jianlai:{stream}")).or_default().push((mi, pi, false, prefix.len(), result));
            }
        }
    }

    for mut entries in buckets.into_values() {
        let evict = dom_evict_count(entries.len());
        if evict == 0 { continue; }
        for (mi, pi, is_browser, prefix_len, mut result) in entries.drain(..evict) {
            if is_browser {
                if let Some(obj) = result.as_object_mut() {
                    obj.remove("pages");
                    obj.remove("elements");
                    obj.remove("text");
                }
                result["domOmitted"] = json!("[DOM 已裁剪] 历史观察正文已省略。");
            } else {
                if let Some(obj) = result.as_object_mut() {
                    obj.remove("elements");
                    obj.remove("items");
                }
                result["elementsOmitted"] = json!("[控件清单已裁剪] 历史桌面控件列表已省略。");
            }
            let prefix = messages[mi]["content"][pi]["text"]
                .as_str()
                .and_then(|s| s.get(..prefix_len))
                .unwrap_or("");
            let updated = format!("{prefix}{result}");
            messages[mi]["content"][pi]["text"] = json!(updated);
            if let Some(details) = messages[mi]["details"].as_object_mut() {
                details.remove("pages");
                details.remove("elements");
                details.remove("items");
                details.remove("text");
            }
        }
    }
}

/// provider 尚未返回 usage 时的估算：ASCII 约 4 字符/token，非 ASCII 约 1 字符/token。
#[cfg(test)]
pub(crate) fn estimate_text_tokens(text: &str) -> u64 {
    crate::lyra::tokens::TokenCounter::default().count_text(text)
}

pub fn user_message(text: &str, images: &[Value]) -> Value {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    parts.extend(images.iter().cloned());
    json!({ "role": "user", "content": parts, "timestamp": now_ms() })
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 仍缺结果的工具调用（id, name），按出现顺序。
pub fn pending_calls(messages: &[Value]) -> Vec<(String, String)> {
    let results = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("toolResult"))
        .filter_map(|m| m.get("toolCallId").and_then(Value::as_str))
        .collect::<std::collections::HashSet<_>>();
    messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
        .flat_map(|m| m.get("content").and_then(Value::as_array).into_iter().flatten())
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("toolCall"))
        .filter_map(|p| {
            let id = p.get("id").and_then(Value::as_str)?;
            (!results.contains(id)).then(|| {
                (id.to_string(), p.get("name").and_then(Value::as_str).unwrap_or_default().to_string())
            })
        })
        .collect()
}

pub fn text_content(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.trim().to_string();
    }
    let Some(parts) = content.as_array() else {
        return String::new();
    };
    parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 中断轨迹不能删除活动 toolCall；为旧 checkpoint 中缺失的结果补一个明确的中断占位，
/// 使 provider 校验通过并让模型决定是否重跑。孤儿 toolResult 和空 assistant 安全丢弃。
pub fn repair_interrupted_tool_pairs(messages: &[Value]) -> Vec<Value> {
    let call_ids = messages
        .iter()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("assistant"))
        .flat_map(|message| {
            message
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("toolCall"))
        .filter_map(|part| part.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect::<std::collections::HashSet<_>>();
    let result_ids = messages
        .iter()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("toolResult"))
        .filter_map(|message| message.get("toolCallId").and_then(Value::as_str))
        .map(str::to_string)
        .collect::<std::collections::HashSet<_>>();
    let mut out = Vec::new();
    for message in messages {
        if message.get("role").and_then(Value::as_str) == Some("toolResult") {
            if message
                .get("toolCallId")
                .and_then(Value::as_str)
                .is_some_and(|id| call_ids.contains(id))
            {
                out.push(message.clone());
            }
            continue;
        }
        let content = message.get("content").and_then(Value::as_array);
        if message.get("role").and_then(Value::as_str) == Some("assistant")
            && content.is_some_and(|parts| parts.is_empty())
        {
            continue;
        }
        out.push(message.clone());
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        for part in content.into_iter().flatten() {
            if part.get("type").and_then(Value::as_str) != Some("toolCall") {
                continue;
            }
            let Some(id) = part.get("id").and_then(Value::as_str) else {
                continue;
            };
            if result_ids.contains(id) {
                continue;
            }
            out.push(json!({
                "role": "toolResult",
                "toolCallId": id,
                "toolName": part.get("name").and_then(Value::as_str).unwrap_or_default(),
                "content": [{ "type": "text", "text": "[interrupted tool call — no result was persisted; re-run if needed]" }],
                "isError": true,
            }));
        }
    }
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_keeps_two_dom_observations_per_tab_without_losing_action_results() {
        let observed = |tab: &str, id: &str| json!({"tabTag":tab,"snapshotId":id,"documentPath":format!("{id}.json"),
            "pages":[{"elements":format!("{id}.1 button Save"),"text":"old DOM","tables":[[1]]}],
            "status":"needs_review","reason":"partial input","completedActions":1,"value":{"count":7},
            "images":[{"imageId":id,"path":format!("{id}.webp"),"frameStream":format!("{tab}:viewport")} ]});
        let results = vec![
            ("chrome", observed("C1", "old-0")),
            ("chrome_inspect", observed("C2", "other-tab")),
            ("jianlai", observed("C1", "other-tool")),
            ("chrome_inspect", observed("C1", "old-1")),
            ("chrome_act", observed("C1", "old-2")),
            ("chrome_act", observed("C1", "old-3")),
            ("chrome_act", observed("C1", "old-4")),
            ("chrome_act", observed("C1", "old-5")),
            ("chrome_act", observed("C1", "old-6")),
            ("chrome_inspect", observed("C1", "middle")),
            ("chrome_evaluate", json!({"tabTag":"C1","status":"executed","value":"readback"})),
            ("chrome_act", observed("C1", "new")),
            ("chrome", json!({"pages":[{"text":"unbound"}]})),
            ("chrome", json!(["not an observation"])),
        ];
        let mut canonical = Vec::new();
        for (i, (tool, result)) in results.iter().enumerate() {
            canonical.push(json!({"role":"assistant","content":[{"type":"toolCall","id":i.to_string(),"name":tool,"arguments":{}}]}));
            canonical.push(json!({"role":"toolResult","toolCallId":i.to_string(),"toolName":tool,
                "content":[{"type":"text","text":result.to_string()}],"details":result}));
        }
        let before = canonical.clone();
        let projected = History::for_prompt(&canonical);
        assert_eq!(canonical, before);
        assert_eq!(projected.len(), canonical.len());
        // 9 active C1 observations exceed MAX_ACTIVE_DOM (8): oldest 7 (indices 0, 3..=8) batch-evict, leaving middle & new.
        let evicted_calls = [0usize, 3, 4, 5, 6, 7, 8];
        for &call_idx in &evicted_calls {
            let mi = call_idx * 2 + 1;
            let trimmed: Value = serde_json::from_str(projected[mi]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert!(trimmed.get("pages").is_none() && trimmed["domOmitted"].is_string(), "call {call_idx}");
            for key in ["tabTag","snapshotId","documentPath","status","reason","completedActions","value","images"] {
                assert_eq!(trimmed[key], results[call_idx].1[key], "call {call_idx} {key}");
            }
            assert!(projected[mi]["details"].get("pages").is_none(), "call {call_idx}");
            assert_eq!(projected[mi]["details"]["images"], canonical[mi]["details"]["images"]);
        }
        for call_idx in 0..results.len() {
            if evicted_calls.contains(&call_idx) { continue; }
            let mi = call_idx * 2 + 1;
            assert_eq!(projected[mi], canonical[mi], "other tabs/tools, latest two DOMs and script values stay intact (call {call_idx})");
        }
        assert_eq!(History::for_prompt(&projected), projected, "batch trim is idempotent");
        let old: Value = serde_json::from_str(projected[1]["content"][0]["text"].as_str().unwrap()).unwrap();
        let mut tagged = canonical.clone();
        for i in (1..tagged.len()).step_by(2) {
            tagged[i]["content"][0]["text"] = json!(format!("[m{i:05}] {}", tagged[i]["content"][0]["text"].as_str().unwrap()));
        }
        let tagged_view = History::for_prompt(&tagged);
        assert_eq!(tagged_view[1]["content"][0]["text"], format!("[m00001] {old}"));
        assert_eq!(tagged_view[19..], tagged[19..], "kept tail preserves ACP tags verbatim");
        // Corrupting 1 of the 9 C1 entries drops active count to 8 (<= MAX_ACTIVE_DOM), so 0 entries are mutated.
        let mut malformed = canonical.clone();
        malformed[1]["content"][0]["text"] = json!("not JSON");
        assert_eq!(History::for_prompt(&malformed), malformed);
    }

    #[test]
    fn prompt_batch_evicts_browser_dom_preserving_kv_cache_prefix() {
        assert_eq!(
            (0..=23).map(dom_evict_count).collect::<Vec<_>>(),
            vec![
                0, 0, 0, 0, 0, 0, 0, 0, 0, // 0..=8
                7, 7, 7, 7, 7, 7, 7,       // 9..=15
                14, 14, 14, 14, 14, 14, 14, // 16..=22
                21,                         // 23
            ]
        );
        let dom_obs = |tab: &str, turn: usize| json!({
            "ok": true,
            "tab": tab,
            "snapshotId": format!("{tab}-s{turn}"),
            "url": format!("https://example.test/{tab}/{turn}"),
            "elements": format!("[{turn}] button \"Item {turn}\" @(100,200)"),
            "text": format!("page text {turn}"),
            "images": [{"imageId": format!("img-{turn}"), "path": format!("{tab}-{turn}.jpg"), "frameStream": format!("{tab}:viewport")}]
        });
        let push_turn = |buf: &mut Vec<Value>, id: usize, tab: &str, turn: usize| {
            let r = dom_obs(tab, turn);
            buf.push(json!({"role":"assistant","content":[{"type":"toolCall","id":format!("c{id}"),"name":"browser_act","arguments":{}}]}));
            buf.push(json!({"role":"toolResult","toolCallId":format!("c{id}"),"toolName":"browser_act",
                "content":[{"type":"text","text":r.to_string()}],"details":r}));
        };
        let is_trimmed = |msg: &Value| -> bool {
            let v: Value = serde_json::from_str(msg["content"][0]["text"].as_str().unwrap()).unwrap();
            v.get("elements").is_none()
                && v.get("text").is_none()
                && v["domOmitted"].is_string()
                && msg["details"].get("elements").is_none()
                && msg["details"].get("text").is_none()
        };

        let mut canonical = Vec::new();
        let mut prev_projected = Vec::new();
        // Turns 1..=8: ZERO prefix mutations (byte-identical growing history).
        for t in 1..=8 {
            push_turn(&mut canonical, t, "T1", t);
            let projected = History::for_prompt(&canonical);
            assert_eq!(projected, canonical, "turn {t} must perform 0 mutations");
            assert_eq!(&projected[..prev_projected.len()], prev_projected.as_slice(), "turn {t} prefix mismatch");
            prev_projected = projected;
        }

        // Turn 9: single batch trim evicts oldest 7 (turns 1..=7) and keeps newest 2 (turns 8, 9).
        push_turn(&mut canonical, 9, "T1", 9);
        let proj_9 = History::for_prompt(&canonical);
        for t in 1..=7 {
            let mi = (t - 1) * 2 + 1;
            assert!(is_trimmed(&proj_9[mi]), "turn {t} should be trimmed on turn 9");
            let v: Value = serde_json::from_str(proj_9[mi]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(v["snapshotId"], format!("T1-s{t}"));
            assert_eq!(v["ok"], true);
            assert_eq!(proj_9[mi]["details"]["images"], canonical[mi]["details"]["images"]);
        }
        for t in 8..=9 {
            let mi = (t - 1) * 2 + 1;
            assert_eq!(proj_9[mi], canonical[mi], "turn {t} must remain untrimmed on turn 9");
        }

        // Interleave turns 10..=15 (covering 10..=14 and 15): ZERO further mutations on previously kept or trimmed messages,
        // both when projecting from canonical history AND when projecting incrementally over already-trimmed history.
        let mut prev_canonical_proj = proj_9.clone();
        let mut incremental = proj_9.clone();
        for t in 10..=15 {
            push_turn(&mut canonical, t, "T1", t);
            let projected = History::for_prompt(&canonical);
            assert_eq!(
                &projected[..prev_canonical_proj.len()],
                prev_canonical_proj.as_slice(),
                "turn {t} must not mutate any prefix message"
            );
            assert_eq!(projected[projected.len() - 1], canonical[canonical.len() - 1]);

            push_turn(&mut incremental, t, "T1", t);
            let inc_proj = History::for_prompt(&incremental);
            assert_eq!(inc_proj, incremental, "already-trimmed messages must not be double-counted at turn {t}");
            assert_eq!(inc_proj, projected, "incremental projection must match canonical at turn {t}");
            incremental = inc_proj;
            prev_canonical_proj = projected;
        }

        // Turn 16: second batch trim evicts turns 8..=14 (total 14 trimmed), keeps turns 15..=16,
        // and leaves previously evicted turns 1..=7 byte-identical.
        push_turn(&mut canonical, 16, "T1", 16);
        push_turn(&mut incremental, 16, "T1", 16);
        let proj_16 = History::for_prompt(&canonical);
        let inc_16 = History::for_prompt(&incremental);
        assert_eq!(inc_16, proj_16, "second batch eviction must match between canonical and incremental");
        assert_eq!(&proj_16[..14], &proj_9[..14], "turns 1..=7 stay byte-identical across second eviction");
        for t in 1..=14 {
            assert!(is_trimmed(&proj_16[(t - 1) * 2 + 1]), "turn {t} should be trimmed on turn 16");
        }
        for t in 15..=16 {
            let mi = (t - 1) * 2 + 1;
            assert_eq!(proj_16[mi], canonical[mi], "turn {t} must remain untrimmed on turn 16");
        }

        // Multi-tab isolation: T2 with 5 DOM turns stays untouched alongside evicted T1.
        let mut multi = canonical[..18].to_vec(); // 9 T1 turns
        for t in 1..=5 {
            push_turn(&mut multi, 100 + t, "T2", t);
        }
        let multi_proj = History::for_prompt(&multi);
        assert_eq!(&multi_proj[18..], &multi[18..], "T2 bucket below MAX_ACTIVE_DOM stays untouched");
    }

    #[test]
    fn prompt_rolls_off_stale_jianlai_control_lists_per_stream() {
        let obs = |stream: &str, id: &str| json!({
            "snapshotId": id,
            "status": "executed",
            "elements": format!("[1] Button \"{id}\" @(100,80)"),
            "items": [{"id": 1, "name": id}],
            "images": [{"imageId": stream, "frameStream": stream, "path": format!("{id}.jpg")}]
        });
        let mut results = vec![
            ("get_window_state", obs("cua:1:1", "s1")),
            ("get_window_state", obs("cua:1:2", "s2-other")),
            ("run_steps", obs("cua:1:1", "s2")),
            ("run_steps", obs("cua:1:1", "s3")),
        ];
        let build = |items: &[(&str, Value)]| {
            let mut canonical = Vec::new();
            for (i, (tool, r)) in items.iter().enumerate() {
                canonical.push(json!({"role":"assistant","content":[{"type":"toolCall","id":i.to_string(),"name":tool,"arguments":{}}]}));
                canonical.push(json!({"role":"toolResult","toolCallId":i.to_string(),"toolName":tool,
                    "content":[{"type":"text","text":r.to_string()}],"details":r}));
            }
            canonical
        };
        // <= MAX_ACTIVE_DOM (3 entries on monitor-1): 0 mutations.
        let under = build(&results);
        assert_eq!(History::for_prompt(&under), under);

        // Reach 9 entries on cua:1:1: oldest 7 batch-evict, newest 2 and cua:1:2 stay intact.
        for n in 4..=9 {
            results.push(("run_steps", obs("cua:1:1", &format!("s{n}"))));
        }
        let canonical = build(&results);
        let projected = History::for_prompt(&canonical);
        for &call_idx in &[0usize, 2, 3, 4, 5, 6, 7] {
            let mi = call_idx * 2 + 1;
            let trimmed: Value = serde_json::from_str(projected[mi]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert!(trimmed.get("elements").is_none() && trimmed.get("items").is_none() && trimmed["elementsOmitted"].is_string());
            assert!(projected[mi]["details"].get("elements").is_none() && projected[mi]["details"].get("items").is_none());
        }
        assert_eq!(projected[3], canonical[3], "other monitor stays intact");
        assert_eq!(projected[17], canonical[17], "second-newest monitor-1 stays intact");
        assert_eq!(projected[19], canonical[19], "newest monitor-1 stays intact");
    }

    #[test]
    fn prompt_unifies_jianlai_elements_only_and_wgc_window_stream_buckets() {
        let wgc_obs = |win_id: u64, sid: &str| json!({
            "snapshotId": sid,
            "windowId": win_id,
            "status": "executed",
            "elements": format!("[1] 按钮 \"{sid}\" @(324,313)"),
            "images": [{
                "imageId": format!("window-{win_id}"),
                "frameStream": format!("window-{win_id}"),
                "path": format!("{sid}.jpg")
            }]
        });
        let elements_only_obs = |win_id: u64, sid: &str| json!({
            "snapshotId": sid,
            "windowId": win_id,
            "status": "executed",
            "feedbackMode": "elements",
            "elements": format!("[1] 按钮 \"{sid}\" @(324,313)")
        });
        let build = |items: &[(&str, Value)]| {
            let mut canonical = Vec::new();
            for (i, (tool, r)) in items.iter().enumerate() {
                canonical.push(json!({"role":"assistant","content":[{"type":"toolCall","id":format!("jw{i}"),"name":tool,"arguments":{}}]}));
                canonical.push(json!({"role":"toolResult","toolCallId":format!("jw{i}"),"toolName":tool,
                    "content":[{"type":"text","text":r.to_string()}],"details":r}));
            }
            canonical
        };

        // 8 mixed turns (4 WGC + 4 feedback="elements") on windowId=920184 + 1 on windowId=777 -> 0 evictions yet!
        let mut seq = vec![
            ("get_window_state", wgc_obs(920184, "w1")),
            ("run_steps", elements_only_obs(920184, "w2")),
            ("get_window_state", elements_only_obs(777, "other-win")),
            ("run_steps", wgc_obs(920184, "w3")),
            ("run_steps", elements_only_obs(920184, "w4")),
            ("run_steps", wgc_obs(920184, "w5")),
            ("run_steps", elements_only_obs(920184, "w6")),
            ("run_steps", wgc_obs(920184, "w7")),
            ("run_steps", elements_only_obs(920184, "w8")),
        ];
        let under = build(&seq);
        assert_eq!(History::for_prompt(&under), under, "8 unified window-920184 observations must perform 0 mutations");

        // 9th observation on windowId=920184 triggers single stepped batch eviction of oldest 7!
        seq.push(("run_steps", elements_only_obs(920184, "w9")));
        let canonical = build(&seq);
        let projected = History::for_prompt(&canonical);
        for &call_idx in &[0usize, 1, 3, 4, 5, 6, 7] {
            let mi = call_idx * 2 + 1;
            let v: Value = serde_json::from_str(projected[mi]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert!(
                v.get("elements").is_none() && v["elementsOmitted"].is_string(),
                "call_idx={call_idx} should be evicted in unified jianlai:window-920184 bucket"
            );
        }
        assert_eq!(projected[5], canonical[5], "unrelated window-777 observation must stay untouched");
        assert_eq!(projected[17], canonical[17], "8th window-920184 observation stays untrimmed");
        assert_eq!(projected[19], canonical[19], "9th window-920184 observation stays untrimmed");
    }

    #[test]
    fn prompt_preserves_reasoning_and_native_ids_across_user_turns() {
        let mut messages = vec![
            user_message("read a", &[]),
            json!({ "role": "assistant", "content": [
                { "type": "thinking", "thinking": "reasoning", "thinkingSignature": "opaque",
                  "reasoningDetails": [{ "type": "reasoning.encrypted", "data": "encrypted" }] },
                { "type": "toolCall", "id": "call_1|fc_1", "name": "read", "arguments": { "path": "a" } }
            ] }),
            json!({ "role": "toolResult", "toolCallId": "call_1|fc_1", "content": [{ "type": "text", "text": "ok" }] }),
        ];
        let previous = History::for_prompt(&messages);
        messages.push(user_message("next turn", &[]));
        let prompt = History::for_prompt(&messages);
        assert_eq!(prompt, messages, "request normalization must not rewrite reasoning or native IDs");
        assert_eq!(&prompt[..previous.len()], previous, "a new user turn only appends to the previous prefix");
    }

    #[test]
    fn prompt_repairs_tool_pairs_without_rewriting_native_ids() {
        let messages = vec![
            json!({ "role": "assistant", "content": [
                { "type": "text", "text": "keep" },
                { "type": "toolCall", "id": "paired|fc_1", "name": "read", "arguments": {} },
                { "type": "toolCall", "id": "orphan|fc_2", "name": "read", "arguments": {} }
            ]}),
            json!({ "role": "toolResult", "toolCallId": "paired|fc_1", "content": [{ "type": "text", "text": "ok" }] }),
            json!({ "role": "toolResult", "toolCallId": "result-only", "content": [{ "type": "text", "text": "bad" }] }),
        ];
        let out = History::for_prompt(&messages);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], messages[0]);
        assert_eq!(out[1]["toolCallId"], "orphan|fc_2");
        assert_eq!(out[1]["isError"], true);
        assert_eq!(out[2], messages[1]);
        assert_eq!(History::for_prompt(&out), out, "repair is idempotent");
    }

    #[test]
    fn repairs_interrupted_missing_tool_result() {
        let messages = vec![json!({ "role": "assistant", "content": [
            { "type": "toolCall", "id": "call|fc", "name": "read", "arguments": {} }
        ]})];
        let out = repair_interrupted_tool_pairs(&messages);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1]["toolCallId"], "call|fc");
        assert_eq!(out[1]["isError"], true);
    }

    #[test]
    fn closes_pending_calls_once() {
        let mut history = History::new(
            vec![json!({ "role": "assistant", "content": [
                { "type": "toolCall", "id": "a", "name": "bash", "arguments": {} },
                { "type": "toolCall", "id": "b", "name": "read", "arguments": {} }
            ]}), json!({ "role": "toolResult", "toolCallId": "a", "content": [] })],
            None,
        );
        history.close_pending_calls("aborted");
        history.close_pending_calls("aborted");
        assert_eq!(history.items().len(), 3);
        assert_eq!(history.items()[2]["toolCallId"], "b");
    }
}
