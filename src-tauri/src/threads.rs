use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use crate::history_native::{self,Cold,Inventory,Source};
use nova_history_store::{self as history_db,Cursor,Page};



pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 自动清理只累计本地时间周一至周五的时长，周六、周日暂停计时。
pub fn session_cleanup_is_expired(timestamp: i64, now: i64, hours: u32) -> bool {
    use chrono::{Datelike, TimeZone};

    let timeout_ms = i64::from(hours.max(1)).saturating_mul(60 * 60 * 1000);
    let Some(start) = chrono::Local.timestamp_millis_opt(timestamp).single() else {
        return timestamp < now.saturating_sub(timeout_ms);
    };
    let Some(end) = chrono::Local.timestamp_millis_opt(now).single() else {
        return timestamp < now.saturating_sub(timeout_ms);
    };
    let mut cursor = start.naive_local();
    let end = end.naive_local();
    let mut elapsed_ms = 0i64;

    while cursor < end {
        let next_midnight = cursor
            .date()
            .succ_opt()
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .unwrap_or(end);
        let segment_end = end.min(next_midnight);
        if !matches!(
            cursor.weekday(),
            chrono::Weekday::Sat | chrono::Weekday::Sun
        ) {
            elapsed_ms = elapsed_ms.saturating_add((segment_end - cursor).num_milliseconds());
        }
        cursor = segment_end;
    }

    elapsed_ms > timeout_ms
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AgentKind {
    Lyra,
    /// 已退休的旧 AGY ACP 普通聊天；保留原序列化标识和历史，不自动改绑。
    Antigravity,
    /// 一次性迁移的来源标识，不可用于执行。
    Legacy(String),
    /// 未知或缺失的后端标识，不可用于执行。
    Unsupported,
}

impl Serialize for AgentKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

fn legacy_devin() -> AgentKind {
    AgentKind::Legacy("devin".into())
}

impl Default for AgentKind {
    fn default() -> Self {
        // 缺失标识不能静默改由 Lyra 执行。
        AgentKind::Unsupported
    }
}

/// 已知退休来源保留到迁移完成；执行入口仍须使用 from_str 或显式检查 Lyra。
impl<'de> Deserialize<'de> for AgentKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?.trim().to_ascii_lowercase();
        Ok(match raw.as_str() {
            "lyra" | "alkaid" => AgentKind::Lyra,
            "antigravity" => AgentKind::Antigravity,
            "claude" | "claudecode" | "codex" | "codexplus" | "devin" | "codebuddy" | "codebuddyplus"
            | "workbuddy" | "opencode" | "opencodeplus" => AgentKind::Legacy(raw),
            _ => AgentKind::Unsupported,
        })
    }
}

impl AgentKind {
    pub fn as_str(&self) -> &str {
        match self {
            AgentKind::Lyra => "lyra",
            AgentKind::Antigravity => "antigravity",
            AgentKind::Legacy(source) => source,
            AgentKind::Unsupported => "unsupported",
        }
    }

    /// 是否为当前可执行的普通聊天后端；旧 AGY ACP 标识仅供本地历史展示。
    /// 独立终端 CLI 使用 TerminalSessionConfig，新 AGY provider 走 Lyra，不受影响。
    pub fn is_supported(&self) -> bool {
        matches!(self, AgentKind::Lyra)
    }

    pub fn is_retired_agy_chat(&self) -> bool {
        matches!(self, AgentKind::Antigravity)
    }

    pub fn ensure_not_retired_agy_chat(&self) -> Result<(), String> {
        if self.is_retired_agy_chat() {
            return Err("旧 Antigravity ACP 会话仅供查阅；请新建会话并选择新 AGY provider".into());
        }
        Ok(())
    }

    /// 从字符串解析后端标识（大小写不敏感）；未知后端返回 None。
    pub fn from_str(s: &str) -> Option<AgentKind> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lyra" | "alkaid" => Some(AgentKind::Lyra),
            "antigravity" => Some(AgentKind::Antigravity),
            _ => None,
        }
    }

    /// 展示用名称（注入接力上下文 / 系统提示用）
    pub fn label(&self) -> &'static str {
        match self {
            AgentKind::Lyra => "Lyra",
            AgentKind::Antigravity => "Antigravity",
            AgentKind::Legacy(_) => "待迁移后端",
            AgentKind::Unsupported => "不支持的后端",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub tool_call_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default = "default_status")]
    pub status: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parallel: bool,
    #[serde(default)]
    pub content: Vec<Value>,
    #[serde(default)]
    pub locations: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
}

fn default_kind() -> String {
    "other".into()
}
fn default_status() -> String {
    "pending".into()
}

fn raw_value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(values) => {
            let parts: Vec<String> = values.iter().filter_map(raw_value_text).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Object(object) => object
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| object.get("content").and_then(raw_value_text)),
        _ => None,
    }
}

fn same_output_text(value: &Value, display: &str) -> bool {
    raw_value_text(value).is_some_and(|text| text.trim() == display.trim())
}

/// 去掉 rawOutput 中已经完整存在于展示 content 的文本，同时保留 exitCode、details 等
/// 结构化元数据。这样会话文件不会为同一份命令/MCP 输出保存两遍。
fn strip_duplicate_raw_output(value: Value, display: &str) -> Option<Value> {
    match value {
        Value::String(text) => (text.trim() != display.trim()).then_some(Value::String(text)),
        Value::Array(values) => {
            if same_output_text(&Value::Array(values.clone()), display) {
                return None;
            }
            let kept: Vec<Value> = values
                .into_iter()
                .filter_map(|value| strip_duplicate_raw_output(value, display))
                .collect();
            (!kept.is_empty()).then_some(Value::Array(kept))
        }
        Value::Object(mut object) => {
            let text_block = object.get("text").and_then(Value::as_str).is_some()
                && object
                    .keys()
                    .all(|key| matches!(key.as_str(), "type" | "text" | "mimeType" | "mime_type"));
            if text_block && same_output_text(&Value::Object(object.clone()), display) {
                return None;
            }
            let keys: Vec<String> = object.keys().cloned().collect();
            for key in keys {
                let Some(child) = object.remove(&key) else {
                    continue;
                };
                let output_field = matches!(
                    key.as_str(),
                    "content" | "text" | "output" | "aggregatedOutput" | "aggregated_output"
                );
                if output_field && same_output_text(&child, display) {
                    continue;
                }
                if let Some(child) = strip_duplicate_raw_output(child, display) {
                    object.insert(key, child);
                }
            }
            (!object.is_empty()).then_some(Value::Object(object))
        }
        other => Some(other),
    }
}

fn deduplicate_tool_output(call: &mut ToolCall) {
    let display = tool_output_text(&call.content);
    if display.trim().is_empty() {
        return;
    }
    if let Some(raw_output) = call.raw_output.take() {
        call.raw_output = strip_duplicate_raw_output(raw_output, &display);
    }
}

/// 工具详情展示上限。后端的 read 结果可能携带整块大文件文本甚至
/// 图片 base64，不经截断就进 ToolCall 会让前端详情渲染、画布布局签名和会话落盘全部卡死。
pub(crate) const TOOL_OUTPUT_LIMIT: usize = 64 * 1024;

/// 超长文本保留尾部（与 acp.rs 的截断策略一致）。
fn limit_display_text(text: &str) -> String {
    // 先清除显示副本中的图片编码，再截尾；否则 JSON 的说明和路径全被挤掉。
    static IMAGE_DATA: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let text = IMAGE_DATA
        .get_or_init(|| {
            regex::Regex::new(r"data:image/[A-Za-z0-9.+-]+;base64,[A-Za-z0-9+/=_-]+").unwrap()
        })
        .replace_all(text, "[base64 图片数据已省略]");
    if text.len() <= TOOL_OUTPUT_LIMIT {
        return text.to_string();
    }
    let mut start = text.len().saturating_sub(TOOL_OUTPUT_LIMIT);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!(
        "[输出过长，已省略前面内容，仅保留最后 {}KB]\n{}",
        TOOL_OUTPUT_LIMIT / 1024,
        &text[start..]
    )
}

/// 递归压缩工具输入/输出：字符串限长；图片 base64 对详情展示无意义，整体换成占位说明。
pub(crate) fn compact_tool_value(value: &Value) -> Value {
    match value {
        Value::String(s) => {
            // ACP 还会把 MCP 图片块序列化进 text，先保留 JSON 结构中的有效元数据。
            if s.trim_start().starts_with('{') || s.trim_start().starts_with('[') {
                if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                    // Unwrap nested ACP/MCP JSON before limiting any strings. Limiting the
                    // serialized envelope loses status/snapshot/path fields and can leave only base64.
                    return Value::String(compact_tool_value(&parsed).to_string());
                }
            }
            Value::String(limit_display_text(s))
        }
        Value::Array(items) => Value::Array(items.iter().map(compact_tool_value).collect()),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image") {
                if let Some(data) = map.get("data").and_then(Value::as_str) {
                    let mut out = map.clone();
                    out.insert(
                        "data".into(),
                        serde_json::json!(format!(
                            "[base64 图片数据已省略，共 {} 字符]",
                            data.len()
                        )),
                    );
                    return Value::Object(out);
                }
            }
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), compact_tool_value(v));
            }
            Value::Object(out)
        }
        _ => value.clone(),
    }
}

pub(crate) fn compact_tool_values(values: &[Value]) -> Vec<Value> {
    values.iter().map(compact_tool_value).collect()
}

#[test]
fn tool_images_are_compacted_before_text_is_truncated() {
    let encoded = "A".repeat(TOOL_OUTPUT_LIMIT * 2);
    let result = serde_json::json!([
        {"type":"text", "text":"动作未执行，请重新截图", "path":"C:/shots/a.png"},
        {"type":"image_url", "imageUrl":{"url":format!("data:image/png;base64,{encoded}")}},
        {"type":"image", "data":encoded, "mimeType":"image/png"}
    ]);
    for input in [result.clone(), Value::String(result.to_string())] {
        let output = compact_tool_value(&input).to_string();
        assert!(output.len() < 1024);
        assert!(output.contains("动作未执行，请重新截图"));
        assert!(output.contains("C:/shots/a.png"));
        assert!(output.contains("图片数据已省略"));
        assert!(!output.contains("AAAA"));
    }
    let nested = serde_json::json!({"content":[{"type":"text","text":result.to_string()}],
        "status":"needs_review","snapshotId":"new","documentPath":"C:/shots/new.json"});
    let output = compact_tool_value(&Value::String(nested.to_string())).to_string();
    assert!(output.contains("needs_review") && output.contains("new.json"));
    assert!(output.contains("动作未执行") && !output.contains("AAAA"));
    assert!(output.len() < 2048);
    let unicode = compact_tool_value(&Value::String("界".repeat(TOOL_OUTPUT_LIMIT)));
    assert!(unicode.as_str().unwrap().ends_with('界'));
    assert!(unicode.as_str().unwrap().len() < TOOL_OUTPUT_LIMIT + 128);
}

fn deduplicate_thread_outputs(thread: &mut Thread) {
    for item in &mut thread.items {
        if let Item::Tool { call, .. } = item {
            deduplicate_tool_output(call);
        }
    }
}

/// 用户随 prompt 带上的附件。图片可带 base64，普通文件走 file:// resource_link。
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PromptImage {
    #[serde(default)]
    pub name: String,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// 单个附件最大内嵌字节数（base64 前）。超过则不跨机器传输，避免撑爆中转。
pub const MAX_EMBED_BYTES: u64 = 25 * 1024 * 1024;

/// 把仅有本地 uri、尚无 base64 内容的附件读成 data（用于漫游/分享跨机器传输）。
/// 读到内容后清掉 uri：对端的本地路径无意义，由对端按 data 重建临时文件。
/// 约定：有 uri = 本机直接可读；只有 data = 跨机器、需落临时文件。
pub fn embed_attachment_data(images: &mut [PromptImage]) {
    use base64::Engine;
    for img in images.iter_mut() {
        if img.data.is_some() {
            // 已内嵌：清掉本机 uri，避免对端误用
            img.uri = None;
            continue;
        }
        let Some(uri) = img.uri.clone() else {
            continue;
        };
        let Some(path) = file_uri_to_local_path(&uri) else {
            continue;
        };
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.len() > MAX_EMBED_BYTES {
            continue;
        }
        if let Ok(bytes) = fs::read(&path) {
            img.size = Some(meta.len());
            img.data = Some(base64::engine::general_purpose::STANDARD.encode(&bytes));
            img.uri = None;
        }
    }
}

/// 把带 data 的附件落到本机临时文件，保留原始文件名，返回本机绝对路径。
/// 跨机器（漫游/分享）收到的附件用它在本机重建文件，供 agent 读取。
pub fn save_attachment_to_temp(img: &PromptImage) -> Option<String> {
    use base64::Engine;
    let data = img.data.as_ref()?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .ok()?;
    let dir = std::env::temp_dir()
        .join("Nova-attachments")
        .join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&dir).ok()?;
    let name = sanitize_filename(&img.name);
    let path = dir.join(name);
    fs::write(&path, bytes).ok()?;
    Some(path.to_string_lossy().to_string())
}

fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned: String = base
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    if cleaned.is_empty() {
        "attachment.bin".into()
    } else {
        cleaned
    }
}

/// 给一组会话条目里的用户附件内嵌内容（用于分享跨机器传输）。
pub fn embed_items_attachments(items: &mut [Item]) {
    for it in items.iter_mut() {
        if let Item::User { images, .. } = it {
            embed_attachment_data(images);
        }
    }
}

/// 解析 file:// uri 为本机绝对路径。
pub fn file_uri_to_local_path(uri: &str) -> Option<String> {
    let raw = uri.strip_prefix("file://")?;
    let decoded = percent_decode(raw);
    #[cfg(windows)]
    {
        Some(decoded.trim_start_matches('/').replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        Some(decoded)
    }
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    out.push(value);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Optional host-only display metadata. This is never a tool result or a
/// canonical model message. Keep the immutable original assistant text.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PrintedToolPresentation {
    pub version: u8,
    pub suffix_start_utf16: usize,
    pub source_utf16_len: usize,
    pub source_sha256: String,
    pub recovery_requested: bool,
    // v2 attests a bounded leading envelope rather than a single final row.
    // Legacy v1 serialization is unchanged and remains readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_utf16:Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_count:Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking:Option<bool>,
}

impl PrintedToolPresentation {
    /// Called only by a typed runtime recovery event, not by a prose scan in
    /// the UI. The complete streamed source must match that event exactly.
    pub(crate) fn verified_suffix(text: &str, recovery_requested: bool) -> Option<Self> {
        use sha2::{Digest, Sha256};
        let end = text.trim_end().len();
        let start = text.get(..end)?.rfind('\n')? + 1;
        let record = text.get(start..end)?;
        if record.len() > 8192 || !record.starts_with("[Called tool ") ||
            !record.ends_with(']') || record.contains(['\r', '\n'])
        { return None; }
        Some(Self {
            version: 1,
            suffix_start_utf16: text[..start].encode_utf16().count(),
            source_utf16_len: text.encode_utf16().count(),
            source_sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
            recovery_requested,end_utf16:None,record_count:None,thinking:None,
        })
    }

    pub(crate) fn verified_envelope(text:&str,start:usize,end:usize,records:usize,thinking:bool,recovery_requested:bool)->Option<Self>{
        use sha2::{Digest,Sha256};
        if start!=0||end==0||end>text.len()||end>64*1024||records>16||(!thinking&&records<2){return None;}
        let envelope=text.get(start..end)?;
        if thinking {
            if !envelope.starts_with("<thinking>")||!envelope.contains("</thinking>"){return None;}
        }else if !envelope.starts_with("[Called tool "){return None;}
        if records>0&&(end!=text.len()||!envelope.trim_end().ends_with(']')){return None;}
        if recovery_requested&&end!=text.len(){return None;}
        Some(Self{version:2,suffix_start_utf16:0,source_utf16_len:text.encode_utf16().count(),
            source_sha256:format!("{:x}",Sha256::digest(text.as_bytes())),recovery_requested,
            end_utf16:Some(envelope.encode_utf16().count()),record_count:Some(records),thinking:Some(thinking)})
    }

    pub(crate) fn matches_source(&self, text: &str) -> bool {
        if self.version==1{return Self::verified_suffix(text,self.recovery_requested).as_ref()==Some(self);}
        if self.version!=2{return false;}
        let (Some(end),Some(records),Some(thinking))=(self.end_utf16,self.record_count,self.thinking)else{return false;};
        Self::utf16_boundary(text,end).and_then(|p|Self::verified_envelope(text,self.suffix_start_utf16,p,records,thinking,self.recovery_requested)).as_ref()==Some(self)
    }
    fn utf16_boundary(text:&str,end:usize)->Option<usize>{
        let mut units=0usize;
        for (i,c) in text.char_indices(){
            if units==end{return Some(i);}
            units+=c.len_utf16();
        }
        (units==end).then_some(text.len())
    }
    pub(crate) fn visible_suffix<'a>(&self,text:&'a str)->Option<&'a str>{
        if self.version!=2||self.record_count!=Some(0)||self.thinking!=Some(true)||self.recovery_requested{return None;}
        text.get(Self::utf16_boundary(text,self.end_utf16?)?..)
    }
}

fn deserialize_printed_tool<'de, D: serde::Deserializer<'de>>(d: D)
    -> Result<Option<PrintedToolPresentation>, D::Error>
{
    Ok(Option::<Value>::deserialize(d)?.and_then(|value| {
        serde_json::from_value::<PrintedToolPresentation>(value).ok().filter(|m| matches!(m.version,1|2))
    }))
}

/// Display only. The native gate attaches this to an exact completed worker turn after
/// accepting the bound receipt. Never inferred from a title, prompt or model-supplied JSON.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AdvisorReplyPresentation {
    pub role: crate::orchestrator::types::AdvisorRole,
    pub item_ids: Vec<u64>,
    pub source_sha256: String,
    pub turn_instance_id: String,
}
fn deserialize_advisor_reply<'de,D:serde::Deserializer<'de>>(d:D)->Result<Option<AdvisorReplyPresentation>,D::Error>{
    Ok(Option::<Value>::deserialize(d)?.and_then(|v|serde_json::from_value(v).ok()))
}

/// Presentation events are metadata patches, not transcript upserts. Desktop,
/// roaming and replay must all reject late updates to an ID reused after editing.
pub(crate) fn attach_advisor_presentation(existing: &mut Item, incoming: &Item) -> bool {
    let Item::Turn { id, ts, stop_reason, turn_instance_id: Some(instance), advisor_reply: Some(marker), .. } = incoming else { return false; };
    if instance.is_empty() || marker.turn_instance_id != *instance || stop_reason != "end_turn" { return false; }
    let Item::Turn { id: current_id, ts: current_ts, stop_reason: current_stop, turn_instance_id: Some(current_instance), advisor_reply, .. } = existing else { return false; };
    if *current_id != *id || *current_ts != *ts || *current_instance != *instance || current_stop != "end_turn"
        || advisor_reply.as_ref() == Some(marker) { return false; }
    *advisor_reply = Some(marker.clone());
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Item {
    User {
        id: u64,
        text: String,
        ts: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<PromptImage>,
    },
    Assistant {
        id: u64,
        text: String,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_printed_tool")]
        printed_tool: Option<PrintedToolPresentation>,
    },
    Thought {
        id: u64,
        text: String,
        ts: i64,
    },
    Tool {
        id: u64,
        ts: i64,
        #[serde(flatten)]
        call: ToolCall,
    },
    System {
        id: u64,
        text: String,
        level: String,
        ts: i64,
    },
    /// 轮次结束标记：耗时 + token 用量，前端据此折叠过程并展示用量
    Turn {
        id: u64,
        ts: i64,
        duration_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        total_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        /// 最后一次模型请求实际携带的上下文；input_tokens 是整轮多次请求的累计输入。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        /// 缓存 token 仅在后端提供明细时出现；不支持的后端保持 None。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_read_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_write_tokens: Option<u64>,
        /// 本轮请求里项目记忆前缀占的 token（含缓存命中的部分）；未启用时为 None。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory_cache_read: Option<u64>,
        /// 系统提示、工具定义与项目记忆组成的完整固定前缀；旧轮次缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory_prefix_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory_prefix_cache_read: Option<u64>,
        /// Opaque historical archive data only. Never set by a new turn or used
        /// for scheduling, accounting, display, or model requests.
        #[serde(default, rename = "interleaved", skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_retired_interleaved")]
        retired_interleaved: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_advisor_reply")]
        advisor_reply: Option<AdvisorReplyPresentation>,
        /// Stable identity of this occurrence, even when an edited history reuses item IDs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_instance_id: Option<String>,
        /// 按本轮实际请求逐笔累加的估算；缺省表示旧轮次没有逐请求价格。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unpriced_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unknown_requests: Option<u64>,
        /// 新轮次的 token 已在实际请求结束或中断时入账，不能再按轮重复累计。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        request_accounted: bool,
        stop_reason: String,
    },
}

// Missing stays None; an explicitly stored legacy value (including null) is
// preserved as opaque JSON when a full history snapshot is rewritten.
fn deserialize_retired_interleaved<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where D: serde::Deserializer<'de> {
    Value::deserialize(deserializer).map(Some)
}

impl Item {
    pub fn id(&self) -> u64 {
        match self {
            Item::User { id, .. }
            | Item::Assistant { id, .. }
            | Item::Thought { id, .. }
            | Item::Tool { id, .. }
            | Item::System { id, .. }
            | Item::Turn { id, .. } => *id,
        }
    }
}

/// worktree 执行信息：会话在为某 git 仓库创建的独立 worktree（独立分支 + 工作目录）中运行，
/// 不干扰主工作区正在进行的任务。本地会话的 path 即 thread.cwd；漫游 guest 侧 path 为空
/// （真实工作目录在 host），仅用于展示「这是 worktree 会话」。
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    /// 源 git 仓库根目录
    pub repo: String,
    /// worktree 工作目录（漫游 guest 侧为空）
    #[serde(default)]
    pub path: String,
    /// 为该 worktree 新建的分支名
    pub branch: String,
}

fn default_bypass_permissions() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

pub fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalSessionConfig {
    /// 来源终端菜单项 ID（设置页自定义终端菜单），用于从此终端会话点「新会话」时继承同一终端项。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "crate::settings::TerminalMenuMode::is_command")]
    pub mode: crate::settings::TerminalMenuMode,
    #[serde(default = "default_bypass_permissions", skip_serializing_if = "is_true")]
    pub bypass_permissions: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_account_id: Option<String>,
    /// 解除地区限制：该菜单项启动的 agy（直启或自定义命令里的 agy）改用补丁副本（原二进制不改动）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub unlock_region: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub init_command: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shell: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl Default for TerminalSessionConfig {
    fn default() -> Self {
        Self {
            menu_item_id: None,
            mode: crate::settings::TerminalMenuMode::Command,
            bypass_permissions: true,
            model: String::new(),
            agy_account_id: None,
            codex_account_id: None,
            unlock_region: false,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub cwd: String,
    /// 早期会话文件缺省 agentKind 时实际是 Devin，需进入迁移而不是被跳过。
    #[serde(default = "legacy_devin")]
    pub agent_kind: AgentKind,
    #[serde(default)]
    pub acp_session_id: Option<String>,
    /// `acp_session_id` 所属的 Antigravity 账号 ID（切号后避免拿旧账号的 sessionId 跨号恢复）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_account_id: Option<String>,
    /// 会话使用的模型（None = 后端默认）
    #[serde(default)]
    pub model: Option<String>,
    /// 会话模式：build / plan。
    #[serde(default)]
    pub mode: Option<String>,
    /// 思考强度（None = 模型配置默认）。
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// 一次性迁移输入：旧 Auto 路由实际选中的模型，成功迁移后清除。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_routed_model: Option<String>,
    /// 一次性迁移输入：上述模型对应的旧选项，不再参与运行时路由。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_route_selection: Option<String>,
    /// 上下文接力：fork、编辑或恢复后，下一条消息发送时把历史
    /// 注入新会话的输入，随后清除。None = 无待接力的上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_from: Option<AgentKind>,
    /// 临时会话：程序关闭时自动删除，不跨重启持久化
    #[serde(default)]
    pub ephemeral: bool,
    /// 用户星标：在所在项目内置顶，并豁免自动清理与项目一键删除。
    #[serde(default)]
    pub starred: bool,
    /// 尚未回看的收尾轮次数。只在内存里计数的话，重启会把后台完成的未读点抹掉，
    /// 因此随会话文件落盘，由前端在计数变化时写回。
    #[serde(default)]
    pub unread_turns: u32,
    /// 本会话通过 /team:<name> 显式追加的团队 skill 名称列表（仅当前会话生效，不会自动带入其他会话）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team_skills: Vec<String>,
    /// 漫游角色：None = 本地会话；Some("host") = 我替别人在本机执行；
    /// Some("guest") = 我在别人机器上执行、本机只接收展示
    #[serde(default)]
    pub roaming_role: Option<String>,
    /// 漫游对端的 token（host 记录 guest，guest 记录 host）
    #[serde(default)]
    pub roaming_peer: Option<String>,
    /// 漫游对端的展示名
    #[serde(default)]
    pub roaming_peer_name: Option<String>,
    /// 漫游对端的线程 id（guest 记录 host 侧线程 id，用于发送/取消路由）
    #[serde(default)]
    pub roaming_remote_id: Option<String>,
    /// 非 None：本会话在独立 git worktree 中执行（cwd 已指向该 worktree 工作目录）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// 旧版本训练记录标记：仅为保持本地隔离而兼容，不再创建此类会话。
    #[serde(default)]
    pub experience_thread: bool,
    /// 隐藏后台会话标记（兼容旧版数字员工会话）：不进普通会话列表与远程同步。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub employee_thread: bool,
    /// 由主会话调度的子 Agent 执行记录；前端仅供查看。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
    /// 终端会话：聊天主区域直接展示交互式终端，不走 AI 对话。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_thread: bool,
    /// 终端会话专属启动配置（来自自定义终端菜单项）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_config: Option<TerminalSessionConfig>,
    /// 终端中当前绑定的 Antigravity CLI 会话 ID（供进入时 --resume 恢复）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_conversation_id: Option<String>,
    /// 终端中当前绑定的 Devin CLI 会话 ID（slug，供进入时 --resume 恢复）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devin_session_id: Option<String>,
    /// 终端中当前绑定的 Codex CLI 会话 UUID（供进入时 `resume <uuid>` 恢复与读取原生 rollout）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_session_id: Option<String>,
    /// Codex CLI 原生 rollout JSONL 路径提示（加速离线读取，不持久化对话正文）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_rollout_path: Option<String>,
    /// 用户手动重命名过标题时锁定，避免被自动提取的首条提示词/摘要覆盖。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_locked: bool,
    /// 会话树父节点：用于关联 Fire 和 Stage 会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    /// Stage 会话引用的源会话。每次发送前都会从源会话最新时间线重建上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_source_thread_id: Option<String>,
    /// Vega 验收 Stage 只保留父子关系，不自动读入源会话历史。
    #[serde(default, skip_serializing_if = "is_false")]
    pub vega_verification: bool,
    /// 自动模式会话的场景 key；None = 普通会话，场景切换与失效切换不生效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_scene: Option<String>,
    /// Local dispatch receipts only. No Bot memory or conversation is part of the work prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_work: Option<crate::personal_bot::Binding>,
    /// Dedicated backing session for a Personal Bot brain (e.g. CLI session). Hidden from ordinary lists.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bot_brain: bool,
    /// MCP 会话来源及任务类型（chrome / desktop / both）；不决定 Lyra 工具权限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_scope: Option<String>,
    /// 由日程定时任务触发的会话：关联的任务 ID 与名称（供侧栏徽标与溯源展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_task_name: Option<String>,
    /// 仅供下一次 prompt 隐式注入，不持久化到会话文件或前端快照。
    #[serde(skip)]
    pub pending_stage_context: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub plan: Option<Value>,
}

#[test]
fn subagent_metadata_defaults_and_roundtrips() {
    let thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
    assert!(!thread.subagent);
    let mut value = serde_json::to_value(&thread).unwrap();
    assert!(value.get("subagent").is_none());
    assert!(value.get("terminalThread").is_none());
    assert!(value.get("terminalConfig").is_none());
    assert!(value.get("agyConversationId").is_none());
    assert!(value.get("titleLocked").is_none());
    assert!(!serde_json::from_value::<Thread>(value.clone()).unwrap().subagent);
    assert!(!serde_json::from_value::<Thread>(value.clone()).unwrap().terminal_thread);
    assert!(serde_json::from_value::<Thread>(value.clone()).unwrap().terminal_config.is_none());
    assert!(serde_json::from_value::<Thread>(value.clone()).unwrap().agy_conversation_id.is_none());
    assert!(!serde_json::from_value::<Thread>(value.clone()).unwrap().title_locked);
    value["subagent"] = true.into();
    value["terminalThread"] = true.into();
    value["terminalConfig"] = serde_json::json!({"initCommand":"claude","shell":"pwsh.exe","args":["-NoLogo"]});
    value["agyConversationId"] = "f26dd82c-b1a5-4bb0-9d1f-5e655ebda1fa".into();
    value["titleLocked"] = true.into();
    value["parentThreadId"] = "main".into();
    let child: Thread = serde_json::from_value(value).unwrap();
    assert!(child.subagent);
    assert!(child.terminal_thread);
    assert!(child.title_locked);
    assert_eq!(child.agy_conversation_id.as_deref(), Some("f26dd82c-b1a5-4bb0-9d1f-5e655ebda1fa"));
    assert_eq!(
        child.terminal_config,
        Some(TerminalSessionConfig {
            init_command: "claude".into(),
            shell: "pwsh.exe".into(),
            args: vec!["-NoLogo".into()],
            ..Default::default()
        })
    );
    assert_eq!(child.parent_thread_id.as_deref(), Some("main"));
    assert!(child.stage_source_thread_id.is_none());
    let round_trip = serde_json::to_value(child).unwrap();
    assert_eq!(round_trip["subagent"], true);
    assert_eq!(round_trip["terminalThread"], true);
    assert_eq!(round_trip["terminalConfig"]["initCommand"], "claude");
    assert!(round_trip["terminalConfig"].get("menuItemId").is_none());
    assert!(round_trip["terminalConfig"].get("mode").is_none());
    assert!(round_trip["terminalConfig"].get("bypassPermissions").is_none());
    assert!(round_trip["terminalConfig"].get("model").is_none());
    assert!(round_trip["terminalConfig"].get("agyAccountId").is_none());
    assert_eq!(round_trip["agyConversationId"], "f26dd82c-b1a5-4bb0-9d1f-5e655ebda1fa");
    assert_eq!(round_trip["titleLocked"], true);

    let account_id = "ee99a531-5154-4d14-a7b1-f99ce54ae455";
    let agy_cfg: TerminalSessionConfig = serde_json::from_value(serde_json::json!({
        "menuItemId": "menu-agy-1",
        "mode": "antigravity", "bypassPermissions": false, "model": "gemini-4-neon-high",
        "agyAccountId": account_id,
    }))
    .unwrap();
    assert_eq!(agy_cfg.menu_item_id.as_deref(), Some("menu-agy-1"));
    assert_eq!(agy_cfg.agy_account_id.as_deref(), Some(account_id));
    assert_eq!(serde_json::to_value(&agy_cfg).unwrap()["agyAccountId"], account_id);
    assert_eq!(agy_cfg.mode, crate::settings::TerminalMenuMode::Antigravity);
    assert!(!agy_cfg.bypass_permissions);
    assert_eq!(agy_cfg.model, "gemini-4-neon-high");
    let agy_round_trip = serde_json::to_value(&agy_cfg).unwrap();
    assert_eq!(agy_round_trip["menuItemId"], "menu-agy-1");
    assert_eq!(agy_round_trip["mode"], "antigravity");
    assert_eq!(agy_round_trip["bypassPermissions"], false);
    assert_eq!(agy_round_trip["model"], "gemini-4-neon-high");

    let devin_cfg: TerminalSessionConfig = serde_json::from_value(serde_json::json!({
        "mode": "devin", "bypassPermissions": false, "model": "swe-2-1-max",
    }))
    .unwrap();
    assert_eq!(devin_cfg.mode, crate::settings::TerminalMenuMode::Devin);
    assert!(!devin_cfg.bypass_permissions);
    assert_eq!(devin_cfg.model, "swe-2-1-max");
    let devin_round_trip = serde_json::to_value(&devin_cfg).unwrap();
    assert_eq!(devin_round_trip["mode"], "devin");
    assert_eq!(devin_round_trip["bypassPermissions"], false);
    assert_eq!(devin_round_trip["model"], "swe-2-1-max");

    let mut devin_thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
    assert!(serde_json::to_value(&devin_thread).unwrap().get("devinSessionId").is_none());
    devin_thread.devin_session_id = Some("stirring-girdle".into());
    let devin_thread_json = serde_json::to_value(&devin_thread).unwrap();
    assert_eq!(devin_thread_json["devinSessionId"], "stirring-girdle");
    assert_eq!(
        serde_json::from_value::<Thread>(devin_thread_json).unwrap().devin_session_id.as_deref(),
        Some("stirring-girdle")
    );
}

impl Thread {
    pub fn visible_in_history(&self, show_mcp: bool) -> bool {
        !self.bot_brain && (show_mcp || self.automation_scope.is_none())
    }

    pub fn new(
        cwd: String,
        agent_kind: AgentKind,
        model: Option<String>,
        mode: Option<String>,
        reasoning_effort: Option<String>,
        ephemeral: bool,
    ) -> Self {
        let now = now_ms();
        let cwd = plain_path(&cwd);
        Thread {
            id: uuid::Uuid::new_v4().to_string(),
            title: "新会话".into(),
            cwd,
            agent_kind,
            acp_session_id: None,
            acp_account_id: None,
            model,
            mode,
            reasoning_effort,
            auto_routed_model: None,
            auto_route_selection: None,
            handoff_from: None,
            ephemeral,
            starred: false,
            unread_turns: 0,
            team_skills: Vec::new(),
            roaming_role: None,
            roaming_peer: None,
            roaming_peer_name: None,
            roaming_remote_id: None,
            worktree: None,
            experience_thread: false,
            employee_thread: false,
            subagent: false,
            terminal_thread: false,
            terminal_config: None,
            agy_conversation_id: None,
            devin_session_id: None,
            codex_session_id: None,
            codex_rollout_path: None,
            title_locked: false,
            parent_thread_id: None,
            stage_source_thread_id: None,
            vega_verification: false,
            auto_scene: None,
            bot_work: None,
            bot_brain: false,
            automation_scope: None,
            scheduled_task_id: None,
            scheduled_task_name: None,
            pending_stage_context: None,
            created_at: now,
            updated_at: now,
            items: Vec::new(),
            plan: None,
        }
    }

    /// 调用方须先成功持久化 provider 配置，将思考档位编码进模型 selector，再迁移并保存线程。
    /// 只处理 Legacy，重复调用不会清除已迁移 Lyra 会话的新 session。
    pub fn migrate_to_lyra(&mut self, model: Option<String>) -> bool {
        if !matches!(&self.agent_kind, AgentKind::Legacy(_)) {
            return false;
        }
        self.agent_kind = AgentKind::Lyra;
        self.model = model;
        self.reasoning_effort = None;
        self.acp_session_id = None;
        self.acp_account_id = None;
        self.auto_routed_model = None;
        self.auto_route_selection = None;
        self.handoff_from = (!self.items.is_empty()).then_some(AgentKind::Lyra);
        true
    }

    /// 是否为漫游 guest 会话（本机只接收展示，真正执行在对端）
    pub fn is_roaming_guest(&self) -> bool {
        self.roaming_role.as_deref() == Some("guest")
    }

    /// 把团队 skill 追加到本会话（去重）；返回是否新增。
    pub fn append_team_skill(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.team_skills.iter().any(|item| item == name) {
            return false;
        }
        self.team_skills.push(name.to_string());
        true
    }

    /// 从本会话移出某条已追加的团队 skill；返回是否真的移除。
    pub fn remove_team_skill(&mut self, name: &str) -> bool {
        let before = self.team_skills.len();
        self.team_skills.retain(|item| item != name.trim());
        self.team_skills.len() != before
    }

    pub fn next_item_id(&self) -> u64 {
        self.items.iter().map(|i| i.id()).max().unwrap_or(0) + 1
    }

    /// guest 漫游会话本地乐观插入的条目 id 专用高位区间。host 转发来的条目 id 是
    /// 从 1 递增的小数，二者分处不同区间，永不冲突——避免 host 的 upsert/delta 误改
    /// guest 本地的用户消息（表现为「提示词消失 / 块归属错乱 / thinking 串行」）。
    pub fn next_local_item_id(&self) -> u64 {
        const BASE: u64 = 1_000_000_000;
        self.items
            .iter()
            .map(|i| i.id())
            .filter(|id| *id >= BASE)
            .max()
            .unwrap_or(BASE - 1)
            + 1
    }

    pub fn push_user(&mut self, text: String, images: Vec<PromptImage>) -> Item {
        let item = Item::User {
            id: self.next_item_id(),
            text,
            ts: now_ms(),
            images,
        };
        self.items.push(item.clone());
        self.unread_turns = 0;
        self.updated_at = now_ms();
        item
    }

    /// guest 漫游会话专用：本地乐观落用户消息，id 取高位区间避免与 host 条目冲突
    pub fn push_user_local(&mut self, text: String, images: Vec<PromptImage>) -> Item {
        let item = Item::User {
            id: self.next_local_item_id(),
            text,
            ts: now_ms(),
            images,
        };
        self.items.push(item.clone());
        self.unread_turns = 0;
        self.updated_at = now_ms();
        item
    }

    pub fn push_system(&mut self, text: String, level: &str) -> Item {
        let item = Item::System {
            id: self.next_item_id(),
            text,
            level: level.into(),
            ts: now_ms(),
        };
        self.items.push(item.clone());
        self.updated_at = now_ms();
        item
    }

    /// guest 漫游会话专用：本地系统提示用高位 id，避免被 host 转发条目覆盖
    pub fn push_system_local(&mut self, text: String, level: &str) -> Item {
        let item = Item::System {
            id: self.next_local_item_id(),
            text,
            level: level.into(),
            ts: now_ms(),
        };
        self.items.push(item.clone());
        self.updated_at = now_ms();
        item
    }

    pub fn push_turn(
        &mut self,
        duration_ms: u64,
        usage: Option<&Value>,
        stop_reason: &str,
        request_accounted: bool,
    ) -> Item {
        let g = |keys: &[&str]| {
            usage.and_then(|u| {
                keys.iter()
                    .find_map(|key| u.get(*key).and_then(Value::as_u64))
            })
        };
        let item = Item::Turn {
            id: self.next_item_id(),
            ts: now_ms(),
            duration_ms,
            total_tokens: g(&["totalTokens", "total_tokens"]),
            input_tokens: g(&["inputTokens", "input_tokens"]),
            context_tokens: g(&["contextTokens", "context_tokens"]),
            output_tokens: g(&["outputTokens", "output_tokens"]),
            cache_read_tokens: g(&[
                "cacheReadTokens",
                "cachedInputTokens",
                "cached_input_tokens",
                "cache_read_input_tokens",
            ]),
            cache_write_tokens: g(&["cacheWriteTokens", "cache_creation_input_tokens"]),
            memory_tokens: g(&["memoryTokens", "memory_tokens"]),
            memory_cache_read: g(&["memoryCacheRead", "memory_cache_read"]),
            memory_prefix_tokens: g(&["memoryPrefixTokens", "memory_prefix_tokens"]),
            memory_prefix_cache_read: g(&["memoryPrefixCacheRead", "memory_prefix_cache_read"]),
            retired_interleaved: None,
            advisor_reply: None,
            turn_instance_id: Some(uuid::Uuid::new_v4().to_string()),
            cost_usd: usage.and_then(|u| u["costUsd"].as_f64()).filter(|value| value.is_finite() && *value >= 0.0),
            unpriced_tokens: g(&["unpricedTokens"]),
            unknown_requests: g(&["unknownRequests"]),
            request_accounted,
            stop_reason: stop_reason.into(),
        };
        self.items.push(item.clone());
        self.updated_at = now_ms();
        item
    }

    /// 取出并清除「上下文接力」标记，渲染出注入给新 agent 的历史上下文。
    /// 无标记或无可用历史时返回 None。
    pub fn take_handoff_context(&mut self, to_label: &str) -> Option<String> {
        let from = self.handoff_from.take()?;
        render_handoff_context(&self.items, self.plan.as_ref(), from.label(), to_label)
    }

    /// 当前 prompt 需要额外注入的上下文：跨 Agent 接力时拼接原有会话历史，以及 Stage 引用。
    pub fn take_prompt_context(&mut self, to_label: &str) -> Option<String> {
        let handoff = self.take_handoff_context(to_label);
        let stage = self.pending_stage_context.take();
        [handoff, stage]
            .into_iter()
            .flatten()
            .reduce(|left, right| format!("{left}\n\n{right}"))
    }
}

fn format_stage_context_turns(turns: Vec<(String, String)>) -> String {
    let body = turns
        .into_iter()
        .enumerate()
        .map(|(index, (prompt, conclusion))| {
            let conclusion = if conclusion.is_empty() {
                "（本轮尚无结论）"
            } else {
                &conclusion
            };
            format!(
                "第 {} 轮\n提示词：{}\n结论：{}",
                index + 1,
                prompt,
                conclusion
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    format!(
        "[Stage 引用上下文]\n你正在一个引用会话中工作。以下内容来自源会话的最新时间线；每次发送消息时都会重新注入，请以最新版本为准。\n\n{}",
        if body.is_empty() { "（源会话暂无对话）" } else { &body }
    )
}

/// 给 Stage 会话提供源会话的轻量引用：只保留每轮用户提示词和该轮最后一段助手结论。
pub fn render_stage_context(source: &Thread) -> String {
    let mut turns: Vec<(String, String)> = Vec::new();
    let mut prompt: Option<String> = None;
    let mut conclusion = String::new();
    for item in &source.items {
        match item {
            Item::User { text, .. } => {
                if let Some(previous) = prompt.take() {
                    turns.push((previous, conclusion.trim().to_string()));
                }
                prompt = Some(text.trim().to_string());
                conclusion.clear();
            }
            Item::Assistant { text, .. } if prompt.is_some() && !text.trim().is_empty() => {
                conclusion = text.trim().to_string();
            }
            _ => {}
        }
    }
    if let Some(previous) = prompt {
        turns.push((previous, conclusion.trim().to_string()));
    }
    format_stage_context_turns(turns)
}

/// 给 CLI 终端源会话（反重力 CLI / Devin CLI）构建与 `render_stage_context` 一致的轻量引用上下文。
pub(crate) fn render_cli_stage_context(turns: &[crate::workspace_terminal::AgyTurn]) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for turn in turns {
        let prompt = turn.prompt.trim().to_string();
        let conclusion = turn
            .responses
            .iter()
            .rev()
            .map(|resp| resp.text.trim())
            .find(|text| !text.is_empty())
            .or_else(|| {
                turn.response
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            })
            .unwrap_or("")
            .to_string();
        if prompt.is_empty() && conclusion.is_empty() {
            continue;
        }
        pairs.push((prompt, conclusion));
    }
    format_stage_context_turns(pairs)
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub item_id: u64,
    pub snippet: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSearch {
    pub thread_id: String,
    pub title_hit: bool,
    /// 前 `max_hits` 条命中消息的摘要（每条消息取首个命中位置）
    pub hits: Vec<SearchHit>,
    /// 命中的消息总数
    pub total: usize,
}

/// CLI 终端会话（如反重力 CLI、Devin CLI）搜索命中 item_id 编码步长：
/// 用户输入为 `turn_index * CLI_TURN_ITEM_STRIDE`，第 `r_idx` 段回复为 `+ 1 + r_idx`。
pub const CLI_TURN_ITEM_STRIDE: u64 = 100_000;

pub fn cli_turn_user_item_id(turn_index: usize) -> u64 {
    (turn_index as u64).saturating_mul(CLI_TURN_ITEM_STRIDE)
}

pub fn cli_turn_response_item_id(turn_index: usize, response_index: usize) -> u64 {
    cli_turn_user_item_id(turn_index)
        .saturating_add(1)
        .saturating_add((response_index as u64).min(CLI_TURN_ITEM_STRIDE - 2))
}

pub fn search_thread_entries<'a>(
    thread_id: &str,
    title: &str,
    entries: impl IntoIterator<Item = (u64, &'a str)>,
    query: &str,
    max_hits: usize,
) -> Option<ThreadSearch> {
    // 逐字符折叠大小写，保证与原文字符一一对应，便于截取摘要。
    let fold = |s: &str| -> Vec<char> {
        s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
    };
    let needle = fold(query.trim());
    if needle.is_empty() {
        return None;
    }
    let find = |text: &str| -> Option<String> {
        let hay = fold(text);
        let at = hay.windows(needle.len()).position(|w| w == needle.as_slice())?;
        let chars: Vec<char> = text.chars().collect();
        let start = at.saturating_sub(30);
        let end = (at + needle.len() + 60).min(chars.len());
        let body = chars[start..end].iter().collect::<String>();
        let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
        Some(format!(
            "{}{body}{}",
            if start > 0 { "…" } else { "" },
            if end < chars.len() { "…" } else { "" }
        ))
    };
    let title_hit = find(title).is_some();
    let mut hits = Vec::new();
    let mut total = 0;
    for (item_id, text) in entries {
        let Some(snippet) = find(text) else { continue };
        total += 1;
        if hits.len() < max_hits {
            hits.push(SearchHit { item_id, snippet });
        }
    }
    (title_hit || total > 0).then(|| ThreadSearch {
        thread_id: thread_id.to_string(),
        title_hit,
        hits,
        total,
    })
}

/// 会话搜索：只匹配标题、用户输入和助手正文（含中间分段结论），不含思考与工具。
pub fn search_thread(thread: &Thread, query: &str, max_hits: usize) -> Option<ThreadSearch> {
    let entries = thread.items.iter().filter_map(|item| match item {
        Item::User { id, text, .. } | Item::Assistant { id, text, .. } => Some((*id, text.as_str())),
        _ => None,
    });
    search_thread_entries(&thread.id, &thread.title, entries, query, max_hits)
}

/// CLI 终端会话搜索（反重力 CLI / Devin CLI 等）：匹配标题、用户输入和助手分段/最终结论。
pub fn search_cli_thread(
    thread: &Thread,
    turns: &[crate::workspace_terminal::AgyTurn],
    query: &str,
    max_hits: usize,
) -> Option<ThreadSearch> {
    let mut entries: Vec<(u64, &str)> = Vec::new();
    for turn in turns {
        if !turn.prompt.is_empty() {
            entries.push((cli_turn_user_item_id(turn.index), turn.prompt.as_str()));
        }
        if !turn.responses.is_empty() {
            for (r_idx, resp) in turn.responses.iter().enumerate() {
                if !resp.text.is_empty() {
                    entries.push((cli_turn_response_item_id(turn.index, r_idx), resp.text.as_str()));
                }
            }
        } else if let Some(resp) = turn.response.as_deref() {
            if !resp.is_empty() {
                entries.push((cli_turn_response_item_id(turn.index, 0), resp));
            }
        }
    }
    search_thread_entries(&thread.id, &thread.title, entries, query, max_hits)
}

#[test]
fn search_snippet_skips_thoughts_and_tools() {
    let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
    thread.title = "Deploy Plan".into();
    thread.push_user("帮我看看 nginx 配置".into(), Vec::new());
    thread.items.push(Item::Thought { id: 90, text: "secret-thought".into(), ts: 0 });
    thread.items.push(Item::Assistant { printed_tool: None, id: 91, text: "中间结论：端口是 8080".into(), ts: 0 });
    thread.items.push(Item::Assistant { printed_tool: None, id: 92, text: "最终结论：nginx 已重启".into(), ts: 0 });
    let snippets = |q: &str| search_thread(&thread, q, 5).map(|r| (r.title_hit, r.total, r.hits.into_iter().map(|h| (h.item_id, h.snippet)).collect::<Vec<_>>()));
    assert_eq!(snippets("deploy"), Some((true, 0, vec![])));
    let user_id = thread.items[0].id();
    assert_eq!(snippets("NGINX"), Some((false, 2, vec![(user_id, "帮我看看 nginx 配置".into()), (92, "最终结论：nginx 已重启".into())])));
    assert_eq!(snippets("8080"), Some((false, 1, vec![(91, "中间结论：端口是 8080".into())])));
    assert_eq!(search_thread(&thread, "nginx", 1).map(|r| (r.total, r.hits.len())), Some((2, 1)));
    assert!(snippets("secret").is_none());
    assert!(snippets("  ").is_none());
}

#[test]
fn render_cli_stage_context_handles_empty_single_and_multi_turn_fallbacks() {
    use crate::workspace_terminal::{AgyTurn, AgyTurnResponse};

    // 1. Empty turns -> same placeholder as `render_stage_context`
    let empty = render_cli_stage_context(&[]);
    assert!(empty.contains("[Stage 引用上下文]"));
    assert!(empty.contains("（源会话暂无对话）"));

    // Blank trailing placeholder turn is skipped
    let blank_only = render_cli_stage_context(&[AgyTurn {
        index: 1,
        prompt: "   ".into(),
        images: Vec::new(),
        prompt_timestamp: 10,
        response: Some("  ".into()),
        response_timestamp: None,
        model: None,
        responses: Vec::new(),
        asks: Vec::new(),
        background_tasks: Vec::new(),
        ..Default::default()
    }]);
    assert!(blank_only.contains("（源会话暂无对话）"));

    // 2. Single turn without response yet -> renders `（本轮尚无结论）`
    let single = render_cli_stage_context(&[AgyTurn {
        index: 1,
        prompt: "  先排查端口冲突  ".into(),
        images: Vec::new(),
        prompt_timestamp: 100,
        response: None,
        response_timestamp: None,
        model: None,
        responses: Vec::new(),
        asks: Vec::new(),
        background_tasks: Vec::new(),
        ..Default::default()
    }]);
    assert!(single.contains("第 1 轮\n提示词：先排查端口冲突\n结论：（本轮尚无结论）"));

    // 3. Multi-turn: prefers latest non-empty `responses` entry, falls back to `response`
    let multi = render_cli_stage_context(&[
        AgyTurn {
            index: 1,
            prompt: "排查 MCP 超时".into(),
            images: Vec::new(),
            prompt_timestamp: 100,
            response: Some("旧字段不应覆盖非空 responses".into()),
            response_timestamp: Some(130),
            model: Some("gemini".into()),
            responses: vec![
                AgyTurnResponse {
                    step_index: 2,
                    text: "中间过程：发现 180s 限制".into(),
                    timestamp: Some(110),
                    model: None,
                },
                AgyTurnResponse {
                    step_index: 5,
                    text: "最终结论：已切后台异步回调".into(),
                    timestamp: Some(125),
                    model: None,
                },
                AgyTurnResponse {
                    step_index: 6,
                    text: "   \n  ".into(),
                    timestamp: Some(128),
                    model: None,
                },
            ],
            asks: Vec::new(),
            background_tasks: Vec::new(),
            ..Default::default()
        },
        AgyTurn {
            index: 2,
            prompt: "继续验证单测".into(),
            images: Vec::new(),
            prompt_timestamp: 200,
            response: Some("单测全部通过".into()),
            response_timestamp: Some(220),
            model: None,
            responses: Vec::new(),
            asks: Vec::new(),
            background_tasks: Vec::new(),
            ..Default::default()
        },
    ]);
    assert!(multi.contains("第 1 轮\n提示词：排查 MCP 超时\n结论：最终结论：已切后台异步回调"));
    assert!(multi.contains("第 2 轮\n提示词：继续验证单测\n结论：单测全部通过"));
    assert!(!multi.contains("旧字段不应覆盖非空 responses"));
    assert!(!multi.contains("中间过程：发现 180s 限制"));
}

#[test]
fn search_cli_thread_matches_title_prompts_and_segmented_responses() {
    use crate::workspace_terminal::{AgyTurn, AgyTurnResponse};

    let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
    thread.terminal_thread = true;
    thread.title = "Antigravity CLI 排查".into();
    let turns = vec![
        AgyTurn {
            index: 1,
            prompt: "帮我检查 Redis 连接池超时".into(),
            images: Vec::new(),
            prompt_timestamp: 100,
            response: Some("最终结论：Redis 超时已修复".into()),
            response_timestamp: Some(120),
            model: Some("gemini-4".into()),
            responses: vec![
                AgyTurnResponse {
                    step_index: 3,
                    text: "中间结论：连接池上限太小".into(),
                    timestamp: Some(110),
                    model: Some("gemini-4".into()),
                },
                AgyTurnResponse {
                    step_index: 6,
                    text: "最终结论：Redis 超时已修复".into(),
                    timestamp: Some(120),
                    model: Some("gemini-4".into()),
                },
            ],
            asks: Vec::new(),
            background_tasks: Vec::new(),
            ..Default::default()
        },
        AgyTurn {
            index: 2,
            prompt: "顺便看下日志".into(),
            images: Vec::new(),
            prompt_timestamp: 200,
            response: Some("fallback response: redis ok".into()),
            response_timestamp: Some(210),
            model: None,
            responses: Vec::new(),
            asks: Vec::new(),
            background_tasks: Vec::new(),
            ..Default::default()
        },
    ];

    let title_only = search_cli_thread(&thread, &turns, "antigravity", 5).unwrap();
    assert!(title_only.title_hit);
    assert_eq!(title_only.total, 0);
    assert!(title_only.hits.is_empty());

    let redis = search_cli_thread(&thread, &turns, "REDIS", 5).unwrap();
    assert!(!redis.title_hit);
    assert_eq!(redis.total, 3);
    assert_eq!(
        redis.hits.iter().map(|h| h.item_id).collect::<Vec<_>>(),
        vec![
            cli_turn_user_item_id(1),
            cli_turn_response_item_id(1, 1),
            cli_turn_response_item_id(2, 0),
        ]
    );

    let mid = search_cli_thread(&thread, &turns, "连接池上限", 5).unwrap();
    assert_eq!(mid.total, 1);
    assert_eq!(mid.hits[0].item_id, cli_turn_response_item_id(1, 0));

    let capped = search_cli_thread(&thread, &turns, "redis", 2).unwrap();
    assert_eq!(capped.total, 3);
    assert_eq!(capped.hits.len(), 2);

    assert!(search_cli_thread(&thread, &turns, "  ", 5).is_none());
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ThreadMeta {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub agent_kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub running: bool,
    #[serde(default)]
    pub ephemeral: bool,
    pub starred: bool,
    /// 未读轮次数：前端据此在重启后恢复未读点。
    #[serde(default)]
    pub unread_turns: u32,
    /// 本会话显式启用的团队 skill（前端标签条与会话切换时同步）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roaming_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roaming_peer_name: Option<String>,
    /// 非 None：该会话在独立 git worktree 中执行（前端据此显示分支标记）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// 兼容旧版本训练记录，避免混入普通历史。
    #[serde(default)]
    pub experience_thread: bool,
    /// 隐藏后台会话标记（兼容旧版数字员工会话）：不进普通会话列表与远程同步。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub employee_thread: bool,
    /// 由主会话调度的子 Agent 执行记录；前端仅供查看。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
    /// 终端会话：聊天主区域直接展示交互式终端，不走 AI 对话。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_thread: bool,
    /// 终端会话专属启动配置（来自自定义终端菜单项）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_config: Option<TerminalSessionConfig>,
    /// 终端中当前绑定的 Antigravity CLI 会话 ID（供进入时 --resume 恢复）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_conversation_id: Option<String>,
    /// 终端中当前绑定的 Devin CLI 会话 ID（slug，供进入时 --resume 恢复）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devin_session_id: Option<String>,
    /// 终端中当前绑定的 Codex CLI 会话 UUID（供进入时 `resume <uuid>` 恢复）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_session_id: Option<String>,
    /// 会话树父节点：用于关联 Fire 和 Stage 会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    /// /stage 引用的源会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_source_thread_id: Option<String>,
    /// 自动模式标记随会话列表返回，供界面区分普通会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_scene: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub personal_work: bool,
    /// 由日程定时任务触发的会话标识（供侧栏显示「定时」徽标）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_task_name: Option<String>,
}

fn plain_path(path: &str) -> String {
    crate::lyra::runtime::display_working_directory(std::path::Path::new(path))
}

/// 最近项目列表（独立持久化，删除会话后仍保留）
#[derive(Serialize, Deserialize, Default)]
struct ProjectsFile {
    projects: Vec<String>,
}

pub struct ProjectStore {
    path: PathBuf,
    pub projects: Vec<String>,
}

impl ProjectStore {
    pub fn load(dir: &PathBuf) -> Self {
        let path = dir.join("projects.json");
        let projects = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<ProjectsFile>(&s).ok())
            .map(|f| f.projects)
            .unwrap_or_default()
            .iter()
            .map(|p| plain_path(p))
            .collect();
        ProjectStore { path, projects }
    }

    pub fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = ProjectsFile {
            projects: self.projects.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&file) {
            let _ = fs::write(&self.path, json);
        }
    }

    /// 把项目移到最前（不存在则插入），保留最多 20 条
    pub fn touch(&mut self, cwd: &str) {
        let key = crate::project_path_key(cwd);
        self.projects.retain(|p| crate::project_path_key(p) != key);
        self.projects.insert(0, plain_path(cwd));
        self.projects.truncate(20);
        self.save();
    }

    pub fn remove(&mut self, cwd: &str) {
        let key = crate::project_path_key(cwd);
        self.projects.retain(|p| crate::project_path_key(p) != key);
        self.save();
    }
}

/// 「允许漫游」的本地目录列表（其他漫游用户可在这些目录上新建会话、在本机执行）
#[derive(Serialize, Deserialize, Default)]
struct RoamingFile {
    folders: Vec<String>,
}

pub struct RoamingStore {
    path: PathBuf,
    pub folders: Vec<String>,
}

impl RoamingStore {
    pub fn load(dir: &PathBuf) -> Self {
        let path = dir.join("roaming.json");
        let folders = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<RoamingFile>(&s).ok())
            .map(|f| f.folders)
            .unwrap_or_default()
            .iter()
            .map(|p| plain_path(p))
            .collect();
        RoamingStore { path, folders }
    }

    pub fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = RoamingFile {
            folders: self.folders.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&file) {
            let _ = fs::write(&self.path, json);
        }
    }

    pub fn is_allowed(&self, cwd: &str) -> bool {
        self.folders.iter().any(|f| f == cwd)
    }

    /// 切换某目录的漫游开关，返回切换后的状态（true = 现在允许）
    pub fn toggle(&mut self, cwd: &str) -> bool {
        if self.is_allowed(cwd) {
            self.folders.retain(|f| f != cwd);
            self.save();
            false
        } else {
            self.folders.push(cwd.to_string());
            self.save();
            true
        }
    }

    pub fn set(&mut self, cwd: &str, allowed: bool) {
        let has = self.is_allowed(cwd);
        if allowed && !has {
            self.folders.push(cwd.to_string());
            self.save();
        } else if !allowed && has {
            self.folders.retain(|f| f != cwd);
            self.save();
        }
    }
}

/// 一条已创建的 worktree 记录。独立持久化（worktrees.json）：会话删除后记录仍保留，
/// 由设置里的 Worktree 面板手动清理，避免误删用户未合并的改动。
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRecord {
    pub id: String,
    /// 源 git 仓库根目录
    pub repo: String,
    /// worktree 工作目录
    pub path: String,
    /// 分支名
    pub branch: String,
    /// 关联的会话 id（会话被删后置为悬空记录，仍可在面板里清理）
    #[serde(default)]
    pub thread_id: Option<String>,
    /// 是否为漫游 host 侧代建
    #[serde(default)]
    pub roaming: bool,
    /// 分支是否由 Nova 新建（-b）；false = 直接检出用户已有分支，移除 worktree 时不删分支。
    /// 旧记录缺省 true（历史上一律新建分支）。
    #[serde(default = "default_true")]
    pub owned_branch: bool,
    pub created_at: i64,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Default)]
struct WorktreeFile {
    worktrees: Vec<WorktreeRecord>,
}

pub struct WorktreeStore {
    path: PathBuf,
    pub worktrees: Vec<WorktreeRecord>,
}

impl WorktreeStore {
    pub fn load(dir: &PathBuf) -> Self {
        let path = dir.join("worktrees.json");
        let worktrees = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<WorktreeFile>(&s).ok())
            .map(|f| f.worktrees)
            .unwrap_or_default();
        WorktreeStore { path, worktrees }
    }

    pub fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = WorktreeFile {
            worktrees: self.worktrees.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&file) {
            let _ = fs::write(&self.path, json);
        }
    }

    pub fn add(&mut self, rec: WorktreeRecord) {
        self.worktrees.push(rec);
        self.save();
    }

    pub fn get(&self, id: &str) -> Option<&WorktreeRecord> {
        self.worktrees.iter().find(|w| w.id == id)
    }

    pub fn remove(&mut self, id: &str) -> Option<WorktreeRecord> {
        let pos = self.worktrees.iter().position(|w| w.id == id)?;
        let rec = self.worktrees.remove(pos);
        self.save();
        Some(rec)
    }

    pub fn list(&self) -> Vec<WorktreeRecord> {
        self.worktrees.clone()
    }
}

#[derive(Serialize, Deserialize, Default)]
struct StoreFile {
    threads: Vec<Thread>,
}

#[derive(Serialize, Deserialize, Default)]
struct ThreadTrashFile {
    entries: Vec<TrashedThread>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TrashedThread {
    pub thread: Thread,
    pub trashed_at: i64,
}

/// 自动清理会话的延迟删除回收站。回收站独立落在 `thread-trash.json`，不参与正常会话列表。
pub struct ThreadTrashStore {
    path: PathBuf,
    entries: Vec<TrashedThread>,
}

impl ThreadTrashStore {
    pub fn load(dir: &PathBuf) -> Self {
        let path = dir.join("thread-trash.json");
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|json| serde_json::from_str::<ThreadTrashFile>(&json).ok())
            .map(|file| file.entries)
            .unwrap_or_default();
        Self { path, entries }
    }

    fn save(&self) -> Result<(), String> {
        let json = serde_json::to_string(&ThreadTrashFile {
            entries: self.entries.clone(),
        })
        .map_err(|error| error.to_string())?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|error| error.to_string())?;
        fs::rename(tmp, &self.path).map_err(|error| error.to_string())
    }

    /// 先持久化到回收站，再允许调用方从正常会话存储移除，优先保证不会直接丢失会话。
    pub fn move_to_trash(&mut self, threads: Vec<Thread>, trashed_at: i64) -> Result<(), String> {
        let len = self.entries.len();
        self.entries.extend(
            threads
                .into_iter()
                .map(|thread| TrashedThread { thread, trashed_at }),
        );
        if let Err(error) = self.save() {
            self.entries.truncate(len);
            return Err(error);
        }
        Ok(())
    }

    pub fn session_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|entry| entry.thread.acp_session_id.clone())
            .collect()
    }

    /// 回收站中的会话 id：延迟删除期间这些会话的关联数据（世界线、scratch 目录）要保留。
    pub fn thread_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.thread.id.clone())
            .collect()
    }

    /// 回收站文件在磁盘上是否完整可读（文件不存在视为空且完整；读取或 JSON 解析失败视为不完整）。
    pub fn is_disk_file_intact(&self) -> bool {
        if !self.path.exists() {
            return true;
        }
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|json| serde_json::from_str::<ThreadTrashFile>(&json).ok())
            .is_some()
    }

    pub fn file_path(&self) -> &Path {
        &self.path
    }

    pub fn entries_meta(&self) -> Vec<(String, i64)> {
        self.entries
            .iter()
            .map(|entry| (entry.thread.id.clone(), entry.trashed_at))
            .collect()
    }

    pub fn entries_iter_threads(&self) -> impl Iterator<Item = &Thread> {
        self.entries.iter().map(|entry| &entry.thread)
    }

    /// 定向永久删除确认范围内的回收站会话：先持久化更新后的回收站文件，失败时原样回滚。
    pub fn purge_confirmed(
        &mut self,
        max_trashed_at: Option<i64>,
        protected_ids: &HashSet<String>,
    ) -> Result<Vec<Thread>, String> {
        let (purged, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|entry| {
                !protected_ids.contains(&entry.thread.id)
                    && max_trashed_at.map_or(true, |limit| entry.trashed_at <= limit)
            });
        if purged.is_empty() {
            self.entries = kept;
            return Ok(Vec::new());
        }
        self.entries = kept;
        if let Err(error) = self.save() {
            self.entries.extend(purged);
            self.entries.sort_by_key(|e| e.trashed_at);
            return Err(format!("写入会话回收站失败：{error}"));
        }
        Ok(purged.into_iter().map(|entry| entry.thread).collect())
    }

    /// 回收站内停留满同一个保留周期后才彻底清除，返回需要一并删除工作目录的会话。
    pub fn purge_expired(&mut self, now: i64, hours: u32) -> Vec<Thread> {
        let (expired, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|entry| session_cleanup_is_expired(entry.trashed_at, now, hours));
        self.entries = kept;
        if self.save().is_err() {
            self.entries.extend(expired);
            return Vec::new();
        }
        expired.into_iter().map(|entry| entry.thread).collect()
    }
}

#[derive(Default)]
struct DirtyThreads {
    all: bool,
    ids: HashSet<String>,
    first:HashMap<String,usize>,
}

/// 一次后台持久化的不可变会话快照。快照在 ThreadStore 锁内只做必要 clone，
/// JSON 序列化与文件 IO 均在锁外的 blocking worker 完成。
enum HistoryWindow { Before(Option<Cursor>), After(Cursor), Around(u64) }

struct HistoryRuntime {
    root: PathBuf,
    cold: HashMap<String,Cold>,
    committed_ids: Arc<Mutex<HashSet<String>>>,
    inventory: Option<Inventory>,
    damaged_files: usize,
    live_paging: Mutex<HashMap<String,String>>,
    _profile_lock: Arc<history_native::ProfileLock>,
}

struct SqlitePersist {
    root:PathBuf,
    committed_ids:Arc<Mutex<HashSet<String>>>,
    visible_ids:HashSet<String>,
    starts:HashMap<String,usize>,
    // A captured snapshot may write on a blocking worker after the store goes away.
    _profile_lock: Arc<history_native::ProfileLock>,
}

pub struct ThreadPersistSnapshot {
    writer: Arc<Mutex<u64>>,
    revision: u64,
    dir: PathBuf,
    threads: Vec<Thread>,
    requested_ids: HashSet<String>,
    full: bool,
    sqlite:Option<SqlitePersist>,
}

pub struct ThreadStore {
    writer: Arc<Mutex<u64>>,
    revision: std::sync::atomic::AtomicU64,
    dir: PathBuf,
    pub threads: Vec<Thread>,
    /// 待落盘会话。普通会话更新只登记对应 id；结构变化（迁移/删除）登记 full。
    dirty: Arc<Mutex<DirtyThreads>>,
    /// 唤醒后台 flusher（notify_one 在无等待者时会存一个 permit，不丢通知）
    save_notify: Arc<Notify>,
    history:Option<HistoryRuntime>,
}

const THREAD_ARTIFACT_SUFFIXES: [&str; 3] = [".parts", ".json.previous", ".json.backup"];

/// 删除会话索引 `<id>.json` 同名的分块目录与备份。
fn remove_thread_artifacts(index: &Path) {
    let base = index.with_extension("");
    for suffix in THREAD_ARTIFACT_SUFFIXES {
        let path = PathBuf::from(format!("{}{suffix}", base.display()));
        let result = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
        match result {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("[threads] 清理会话残留 {} 失败：{error}", path.display())
            }
            _ => {}
        }
    }
}

/// 没有存活索引的分块/备份永远不会被读取（已删除会话不得复活），只在启动时无并发写入时回收。
fn sweep_orphan_thread_artifacts(dir: &Path) {
    for path in fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
        let Some(name) = path.file_name().and_then(OsStr::to_str) else { continue };
        let Some(base) = THREAD_ARTIFACT_SUFFIXES.iter().find_map(|suffix| name.strip_suffix(suffix)) else { continue };
        let index = dir.join(format!("{base}.json"));
        if !base.is_empty() && !index.exists() {
            remove_thread_artifacts(&index);
        }
    }
}

impl ThreadStore {
    pub(crate) fn load_runtime(data_dir:PathBuf)->Result<Self,String>{
        let history_native::OpenHistory{lock,mut rows,cold,inventory}=history_native::open(&data_dir)?;
        let known=rows.iter().map(|t|t.id.clone()).collect();
        for t in &mut rows{normalize_history_paths(t);}
        let damaged_files = inventory.damaged_count();
        let mut store=Self{
            dir:data_dir.join("threads"),threads:rows,writer:Arc::new(Mutex::new(0)),
            revision:std::sync::atomic::AtomicU64::new(0),dirty:Arc::new(Mutex::new(DirtyThreads::default())),
            save_notify:Arc::new(Notify::new()),history:Some(HistoryRuntime{
                _profile_lock:lock,root:data_dir,cold,committed_ids:Arc::new(Mutex::new(known)),
                inventory:Some(inventory),damaged_files,live_paging:Mutex::new(HashMap::new()),
            }),
        };
        if !store.purge_ephemeral().is_empty(){store.save();}
        Ok(store)
    }

    pub(crate) fn take_history_inventory(&mut self)->Option<(PathBuf,Inventory)>{
        let h=self.history.as_mut()?;h.inventory.take().map(|work|(h.root.clone(),work))
    }
    pub(crate) fn promote_history(&mut self,rows:Vec<Thread>){
        let Some(h)=self.history.as_mut() else{return;};
        for mut shell in rows{
            let Some(cold)=h.cold.get_mut(&shell.id) else{continue;};
            if let Some(row)=self.threads.iter_mut().find(|t|t.id==shell.id){
                normalize_history_paths(&mut shell);*row=shell;cold.source=Source::Db;
                let _=cold.cached.take();
            }
        }
    }
    pub(crate) fn get_metadata(&self,id:&str)->Option<&Thread>{
        self.threads.iter().find(|row|row.id==id)
    }
    pub(crate) fn owned_metadata(&mut self,id:&str)->Option<Thread>{
        let row=self.threads.iter_mut().find(|t|t.id==id)?;
        let items=std::mem::take(&mut row.items);let meta=row.clone();row.items=items;Some(meta)
    }
    pub(crate) fn history_page(&self,id:&str,before:Option<Cursor>)->Result<Option<Page>,String>{
        self.history_window(id,HistoryWindow::Before(before))
    }
    pub(crate) fn history_page_after(&self,id:&str,after:Cursor)->Result<Option<Page>,String>{
        self.history_window(id,HistoryWindow::After(after))
    }
    pub(crate) fn history_at(&self,id:&str,item:u64)->Result<Option<Page>,String>{
        self.history_window(id,HistoryWindow::Around(item))
    }
    fn history_window(&self,id:&str,window:HistoryWindow)->Result<Option<Page>,String>{
        let anchor=matches!(window,HistoryWindow::Around(_));
        let Some(meta)=self.get_metadata(id).filter(|t|!t.bot_brain) else{
            return if anchor{Ok(None)}else{Err("会话不存在".into())};
        };
        let Some(h)=self.history.as_ref() else{return Ok(None);};
        if let Some(cold)=h.cold.get(id){
            let db=history_db::open(&h.root).map_err(history_native::e)?;
            let result=match window{
                HistoryWindow::Before(c)=>history_db::page(&db,id,c,history_db::PAGE),
                HistoryWindow::After(c)=>history_db::page_after(&db,id,c,history_db::PAGE),
                HistoryWindow::Around(item)=>history_db::around(&db,id,item,history_db::PAGE),
            }.map_err(history_native::e)?;
            if result.is_some()||anchor||!matches!(cold.source,Source::Db){return Ok(result);}
            return Err("会话数据库记录缺失；未使用旧记录覆盖".into());
        }
        let mut epochs=h.live_paging.lock().map_err(history_native::e)?;
        let revision=epochs.entry(id.to_owned()).or_insert_with(||format!("live-{}",uuid::Uuid::new_v4())).clone();
        let count=meta.items.len();
        let valid=|cursor:Cursor|->Result<usize,String>{
            if cursor.revision!=revision||cursor.before<0||cursor.before as usize>count{
                Err(history_db::STALE.into())
            }else{Ok(cursor.before as usize)}
        };
        let (start,end)=match window{
            HistoryWindow::Before(c)=>{let end=c.map(valid).transpose()?.unwrap_or(count);(end.saturating_sub(history_db::PAGE),end)},
            HistoryWindow::After(c)=>{let start=valid(c)?;(start,start.saturating_add(history_db::PAGE).min(count))},
            HistoryWindow::Around(item)=>{
                let ordinal=history_db::open(&h.root).ok()
                    .and_then(|db|history_db::anchor_ordinal(&db,id,item).ok().flatten())
                    .and_then(|seq|usize::try_from(seq).ok())
                    .filter(|&seq|meta.items.get(seq).is_some_and(|row|row.id()==item));
                let Some(seq)=ordinal.or_else(||meta.items.iter().position(|row|row.id()==item)) else{return Ok(None);};
                let (start,end)=history_db::anchor_window(count as i64,seq as i64,history_db::PAGE as i64);
                (start as usize,end as usize)
            }
        };
        let items=meta.items[start..end].iter().map(|item|{
            let v=serde_json::to_value(item).map_err(history_native::e)?;
            Ok(history_db::summary(&v).unwrap_or(v))
        }).collect::<Result<Vec<_>,String>>()?;
        Ok(Some(Page{items,history_before:(start>0).then(||Cursor{before:start as i64,revision:revision.clone()}),
            history_after:(end<count).then(||Cursor{before:end as i64,revision:revision.clone()}),history_revision:revision}))
    }
    pub(crate) fn history_items(&self,id:&str,ids:&[u64])->Result<Vec<Item>,String>{
        if !self.get_metadata(id).is_some_and(|row|!row.bot_brain){return Err("会话不存在".into());}
        if let Some(h)=self.history.as_ref(){
            if let Some(cold)=h.cold.get(id){
                let db=history_db::open(&h.root).map_err(history_native::e)?;
                if matches!(cold.source,Source::Db)||history_db::has_record(&db,id).map_err(history_native::e)?{
                    return history_db::raw(&db,id,ids).map_err(history_native::e)?.into_iter()
                        .map(serde_json::from_value).collect::<Result<_,_>>().map_err(history_native::e);
                }
            }
        }
        let row=self.get(id).ok_or("无法读取会话记录")?;
        let ids=ids.iter().copied().collect::<HashSet<_>>();
        Ok(row.items.iter().filter(|item|ids.contains(&item.id())).cloned().collect())
    }
    pub(crate) fn indexed_candidates(&self,query:&str)->Option<HashSet<String>>{
        let h=self.history.as_ref()?;
        let db=history_db::open(&h.root).ok()?;
        if !history_db::complete(&db).ok()?{return None;}
        let mut ids=history_db::search_candidates(&db,query).ok()?.into_iter().collect::<HashSet<_>>();
        ids.extend(self.threads.iter().filter(|t|!t.bot_brain&&!h.cold.contains_key(&t.id)).map(|t|t.id.clone()));
        Some(ids)
    }
    pub(crate) fn history_search(&self,id:&str,query:&str,max_hits:usize)->Option<ThreadSearch>{
        let meta=self.get_metadata(id).filter(|t|!t.bot_brain)?;
        if let Some(h)=self.history.as_ref(){
            if h.cold.contains_key(id){
                if let Ok(db)=history_db::open(&h.root){
                    if let Ok(Some(hit))=history_db::search_rows(&db,id,query,max_hits){
                        let mut result=search_thread_entries(id,&meta.title,hit.matched.iter().map(|(n,s)|(*n,s.as_str())),query,max_hits)?;
                        result.total=hit.total;return Some(result);
                    }
                }
            }
        }
        self.get(id).and_then(|row|search_thread(row,query,max_hits))
    }
    pub(crate) fn user_followups(&self, id: &str, expected: &str, limit: usize) -> Option<Vec<(String, i64)>> {
        if expected.trim().is_empty() {
            return None;
        }
        if let Some(h) = &self.history {
            if h.cold.get(id).is_some_and(|c| matches!(c.source, Source::Db)) {
                let db = history_db::open(&h.root).ok()?;
                return history_db::user_followups(&db, id, expected, limit).ok();
            }
        }
        let items = &self.get(id)?.items;
        let anchor = items.iter().rposition(|item| {
            matches!(item, Item::User { text, .. } if text.trim() == expected.trim())
        })?;
        Some(items[anchor + 1..].iter().filter_map(|item| match item {
            Item::User { text, ts, .. } => Some((text.clone(), *ts)),
            _ => None,
        }).take(limit).collect())
    }
    pub(crate) fn usage_thread(&self,id:&str)->Option<Thread>{
        let current=self.get_metadata(id)?;
        if let Some(h)=self.history.as_ref(){
            if let Some(cold)=h.cold.get(id){
                if let Ok(db)=history_db::open(&h.root){
                    if let Ok(Some(turns))=history_db::turns(&db,id){
                        let mut row=current.clone();
                        row.items=turns.into_iter().map(serde_json::from_value).collect::<Result<_,_>>().ok()?;
                        return Some(row);
                    }
                }
                return history_native::read_full(&h.root,id,&cold.source).ok();
            }
        }
        let mut row=current.clone();row.items.retain(|i|matches!(i,Item::Turn{..}));Some(row)
    }

    pub fn load(data_dir: PathBuf) -> Self {
        let dir = data_dir.join("threads");
        let legacy_path = data_dir.join("threads.json");
        let mut legacy = false;
        let mut legacy_blocked = false;
        let mut threads = Self::load_split_threads(&dir);
        if legacy_path.exists() {
            match fs::read_to_string(&legacy_path)
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    serde_json::from_str::<StoreFile>(&text).map_err(|e| e.to_string())
                }) {
                Ok(file) => {
                    legacy = true;
                    // A partially completed migration may already have newer per-thread commits.
                    for thread in file.threads {
                        if !threads.iter().any(|existing| existing.id == thread.id) {
                            if dir.join(Self::thread_file_name(&thread.id)).exists() {
                                // An unreadable/newer-format live file is not permission to overwrite it.
                                legacy_blocked = true;
                                eprintln!(
                                    "[threads] 保留旧集合及无法读取的同名会话：{}",
                                    thread.id
                                );
                                continue;
                            }
                            threads.push(thread);
                        }
                    }
                }
                Err(error) => eprintln!("[threads] 无法读取旧会话，保留原文件：{error}"),
            }
        }
        // 旧版本用 std canonicalize 存下了 \\?\ 前缀路径，cmd/资源管理器等不接受，加载时一次性修正。
        let mut fixed_ids = Vec::new();
        for thread in &mut threads {
            let mut paths = vec![&mut thread.cwd];
            if let Some(worktree) = thread.worktree.as_mut() {
                paths.extend([&mut worktree.repo, &mut worktree.path]);
            }
            let mut fixed = false;
            for path in paths {
                let plain = plain_path(path);
                if plain != *path {
                    *path = plain;
                    fixed = true;
                }
            }
            if fixed {
                fixed_ids.push(thread.id.clone());
            }
        }
        let mut store = ThreadStore {
            dir,
            threads,
            writer: Arc::new(Mutex::new(0)),
            revision: std::sync::atomic::AtomicU64::new(0),
            dirty: Arc::new(Mutex::new(DirtyThreads::default())),
            save_notify: Arc::new(Notify::new()),
            history:None,
        };
        // Migrate one conversation at a time, without cloning the entire historical store.
        let mut migrated = !legacy_blocked;
        let mut retry_ids = Vec::new();
        for thread in &mut store.threads {
            let path = store.dir.join(Self::thread_file_name(&thread.id));
            if legacy || !crate::thread_storage::is_chunked(&path) {
                if let Err(error) = crate::thread_storage::write(&path, thread) {
                    eprintln!("[threads] 会话迁移失败，保留原数据：{error}");
                    migrated = false;
                    retry_ids.push(thread.id.clone());
                }
            }
        }
        for id in retry_ids.into_iter().chain(fixed_ids) {
            store.save_thread(&id);
        }
        if legacy && migrated {
            let backup = if legacy_path.with_extension("json.backup").exists() {
                legacy_path.with_extension(format!("json.backup-{}", uuid::Uuid::new_v4()))
            } else {
                legacy_path.with_extension("json.backup")
            };
            if let Err(error) = fs::rename(&legacy_path, backup) {
                eprintln!("[threads] 旧会话备份失败：{error}");
            }
        }
        // 启动时没有并发写入：回收旧版本删除会话后遗留的分块/备份。刚加载的会话条目都是内嵌数据，
        // 还没有引用 thread-assets，此时回收长期未更新的展示缓存是安全的（查看时会按需重建）。
        sweep_orphan_thread_artifacts(&store.dir);
        if let Some(root) = store.dir.parent() {
            crate::sweep_expired_entries(&root.join("thread-assets"), now_ms(), 24 * 7);
        }
        // 上次进程未正常退出时残留的临时会话，启动时一并清掉
        if !store.purge_ephemeral().is_empty() {
            store.save();
        }
        store
    }

    fn load_split_threads(dir: &Path) -> Vec<Thread> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut threads: Vec<Thread> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension() != Some(OsStr::new("json")) {
                    return None;
                }
                match crate::thread_storage::read(&path) {
                    Ok(mut thread) => {
                        deduplicate_thread_outputs(&mut thread);
                        Some(thread)
                    }
                    Err(error) => {
                        eprintln!("[threads] 保留无法读取的会话 {}: {error}", path.display());
                        None
                    }
                }
            })
            .collect();
        threads.sort_by_key(|thread| thread.created_at);
        threads
    }

    /// 是否存在未能加载进内存的损坏旧历史文件（存在时禁止基于内存集合推断孤儿数据）。
    pub(crate) fn has_unreadable_history(&self) -> bool {
        if self.history.as_ref().is_some_and(|h| h.damaged_files > 0) {
            return true;
        }
        self.indexed_ids()
            .into_iter()
            .any(|id| self.get_metadata(&id).is_none())
    }

    /// 磁盘上存在的会话索引 id（含无法读入内存的），供衍生数据对账时保守保留。
    pub fn indexed_ids(&self) -> HashSet<String> {
        if let Some(h)=self.history.as_ref(){
            if history_db::open(&h.root).ok().and_then(|db|history_db::complete(&db).ok()).unwrap_or(false){
                return self.threads.iter().map(|t|t.id.clone()).collect();
            }
        }
        fs::read_dir(&self.dir).into_iter().flatten().flatten()
            .filter_map(|entry| entry.file_name().to_str()?.strip_suffix(".json").map(str::to_owned))
            .collect()
    }

    pub(crate) fn thread_file_name(id: &str) -> String {
        if !id.is_empty()
            && id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            return format!("{id}.json");
        }
        let encoded = id
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!("encoded-{encoded}.json")
    }

    /// 删除所有临时会话，返回被删掉的会话（调用方负责清理其工作目录等）
    pub fn purge_ephemeral(&mut self) -> Vec<Thread> {
        let (ephemeral, kept): (Vec<Thread>, Vec<Thread>) = std::mem::take(&mut self.threads)
            .into_iter()
            .partition(|t| t.ephemeral);
        self.threads = kept;
        ephemeral
    }

    /// 请求全量持久化（异步节流）。用于会话集合发生结构变化的路径，例如删除。
    /// 普通单会话更新应调用 save_thread，避免一个工具事件重写全部历史。
    pub fn save(&self){
        let mut dirty=self.dirty.lock().unwrap();
        dirty.all=true;dirty.ids.clear();dirty.first.clear();drop(dirty);
        if let Some(h)=self.history.as_ref(){h.live_paging.lock().unwrap().clear();}
        self.save_notify.notify_one();
    }

    pub fn save_thread(&self,id:&str){self.save_thread_from(id,0);}
    /// An audited append/replace knows the first changed ordinal and never clones the old prefix.
    pub(crate) fn save_thread_from(&self,id:&str,first:usize){
        if id.is_empty(){self.save();return;}
        let mut dirty=self.dirty.lock().unwrap();
        if !dirty.all{
            dirty.ids.insert(id.to_owned());
            dirty.first.entry(id.to_owned()).and_modify(|n|*n=(*n).min(first)).or_insert(first);
        }
        drop(dirty);
        if let Some(h)=self.history.as_ref(){
            let last=self.get_metadata(id).map_or(0,|t|t.items.len().saturating_sub(1));
            if first==0||first<last{h.live_paging.lock().unwrap().remove(id);}
        }
        self.save_notify.notify_one();
    }
    pub(crate) fn save_thread_meta(&self,id:&str){self.save_thread_from(id,usize::MAX);}

    pub fn take_persist_snapshot(&mut self)->Option<ThreadPersistSnapshot>{
        let (full,requested_ids,first)={
            let mut dirty=self.dirty.lock().unwrap();
            if !dirty.all&&dirty.ids.is_empty(){return None;}
            (std::mem::take(&mut dirty.all),std::mem::take(&mut dirty.ids),std::mem::take(&mut dirty.first))
        };
        let mut sqlite=self.history.as_ref().map(|h|SqlitePersist{
            root:h.root.clone(),committed_ids:h.committed_ids.clone(),starts:HashMap::new(),
            _profile_lock:h._profile_lock.clone(),
            visible_ids:self.threads.iter().filter(|t|full||requested_ids.contains(&t.id)).map(|t|t.id.clone()).collect()
        });
        let mut threads=Vec::new();
        for row in self.threads.iter_mut().filter(|t|full||requested_ids.contains(&t.id)){
            if self.history.as_ref().is_some_and(|h|h.cold.contains_key(&row.id)){continue;}
            if let Some(sql)=sqlite.as_mut(){
                let from=if full{0}else{first.get(&row.id).copied().unwrap_or(0).min(row.items.len())};
                sql.starts.insert(row.id.clone(),from);
                let items=std::mem::take(&mut row.items);
                let mut delta=row.clone();delta.items=items[from..].to_vec();row.items=items;threads.push(delta);
            }else{threads.push(row.clone());}
        }
        Some(ThreadPersistSnapshot{
            writer:self.writer.clone(),revision:self.revision.fetch_add(1,std::sync::atomic::Ordering::Relaxed)+1,
            dir:self.dir.clone(),threads,requested_ids,full,sqlite,
        })
    }

    /// 写盘失败时把快照对应的脏标记放回队列；期间新增的脏标记会一并保留。
    pub fn retry_persist_snapshot(&self, snapshot: &ThreadPersistSnapshot) {
        let mut dirty = self.dirty.lock().unwrap();
        if snapshot.full {
            dirty.all = true;
            dirty.ids.clear();
            dirty.first.clear();
        } else if !dirty.all {
            dirty.ids.extend(snapshot.requested_ids.iter().cloned());
            for id in &snapshot.requested_ids {dirty.first.insert(id.clone(),0);}
        }
        drop(dirty);
        self.save_notify.notify_one();
    }

    /// 后台 flusher 用：save() 的唤醒器句柄
    pub fn save_notify_handle(&self) -> Arc<Notify> {
        self.save_notify.clone()
    }

    /// Single writer plus monotonically increasing snapshots prevents a background save
    /// from overwriting the newer synchronous exit/update snapshot.
    pub fn write_persist_snapshot(snapshot: &mut ThreadPersistSnapshot) -> Result<(), String> {
        let mut committed = snapshot.writer.lock().map_err(|e| e.to_string())?;
        if snapshot.revision <= *committed {
            return Ok(());
        }
        if let Some(sql)=snapshot.sqlite.as_ref(){
            let mut db=history_db::open(&sql.root).map_err(history_native::e)?;
            let tx=db.transaction_with_behavior(history_db::TransactionBehavior::Immediate).map_err(history_native::e)?;
            let mut known=sql.committed_ids.lock().map_err(history_native::e)?;
            let deleted=known.iter().filter(|id|!sql.visible_ids.contains(*id)&&(snapshot.full||snapshot.requested_ids.contains(*id)))
                .cloned().collect::<Vec<_>>();
            for id in &deleted{history_db::delete(&tx,id).map_err(history_native::e)?;}
            for row in &mut snapshot.threads{
                let value=history_native::value_with_items(&sql.root,row)?;
                history_db::put_suffix(&tx,&value,sql.starts[&row.id]).map_err(history_native::e)?;
            }
            tx.commit().map_err(history_native::e)?;
            for id in &deleted{known.remove(id);}
            known.extend(snapshot.threads.iter().map(|t|t.id.clone()));
            *committed=snapshot.revision;
            return Ok(());
        }
        fs::create_dir_all(&snapshot.dir).map_err(|e| e.to_string())?;
        let mut expected = HashSet::new();
        for thread in &mut snapshot.threads {
            deduplicate_thread_outputs(thread);
            let path = snapshot.dir.join(Self::thread_file_name(&thread.id));
            crate::thread_storage::write(&path, thread)?;
            expected.insert(path);
        }
        let candidates: Vec<PathBuf> = if snapshot.full {
            fs::read_dir(&snapshot.dir)
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension() == Some(OsStr::new("json")))
                .collect()
        } else {
            snapshot
                .requested_ids
                .iter()
                .map(|id| snapshot.dir.join(Self::thread_file_name(id)))
                .collect()
        };
        for path in candidates {
            // Never delete an unreadable historical file that failed to enter the in-memory store.
            if !expected.contains(&path)
                && path.exists()
                && crate::thread_storage::read(&path).is_ok()
            {
                fs::remove_file(&path).map_err(|e| e.to_string())?;
                // The absent live index is the tombstone: read() never recovers without it and the
                // trash keeps a self-contained snapshot, so the chunks and backups are garbage now.
                remove_thread_artifacts(&path);
            }
        }
        *committed = snapshot.revision;
        Ok(())
    }

    /// Caller has the store lock. A synchronous incremental snapshot can overtake an
    /// older disjoint snapshot already captured by the background writer. Its global
    /// monotonic revision would then discard those older changes (including deletes).
    /// Only in that case capture the entire authoritative live set and outstanding deletions.
    pub(crate) fn flush_pending_now(&mut self) -> Result<(), String> {
        let captured = self.revision.load(std::sync::atomic::Ordering::Relaxed);
        let committed = *self.writer.lock().map_err(|e| e.to_string())?;
        if captured != committed { self.save(); }
        if let Some(mut snapshot) = self.take_persist_snapshot() {
            if let Err(error) = Self::write_persist_snapshot(&mut snapshot) {
                self.retry_persist_snapshot(&snapshot);
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn save_now(&mut self) {
        self.save();
        if let Some(mut snapshot) = self.take_persist_snapshot() {
            if let Err(error) = Self::write_persist_snapshot(&mut snapshot) {
                eprintln!("[threads] 保存会话失败：{error}");
                self.retry_persist_snapshot(&snapshot);
            }
        }
    }

    pub fn get(&self,id:&str)->Option<&Thread>{
        let meta=self.get_metadata(id)?;
        if let Some(h)=self.history.as_ref(){
            if let Some(cold)=h.cold.get(id){
                if let Some(row)=cold.cached.get(){return Some(row);}
                return match history_native::read_full(&h.root,id,&cold.source){
                    Ok(mut row)=>{normalize_history_paths(&mut row);Some(cold.cached.get_or_init(||row))},
                    Err(err)=>{eprintln!("[threads] 会话历史不可读，未写入空记录：{err}");None},
                };
            }
        }
        Some(meta)
    }
    pub fn get_mut(&mut self,id:&str)->Option<&mut Thread>{
        let pos=self.threads.iter().position(|row|row.id==id)?;
        if self.history.as_ref().is_some_and(|h|h.cold.contains_key(id)){
            let full=self.get(id)?.clone();
            let h=self.history.as_mut()?;
            let seed=h.cold.get(id).is_some_and(|c|!matches!(c.source,Source::Db))&&
                !history_db::open(&h.root).ok().and_then(|db|history_db::has_record(&db,id).ok()).unwrap_or(false);
            h.cold.remove(id);self.threads[pos]=full;
            if seed{self.save_thread(id);}
        }
        Some(&mut self.threads[pos])
    }

    /// 复制当前节点所在的整条 Stage 树；只登记副本，不触碰源会话及其运行时。
    pub fn fork_thread(&mut self, thread_id: &str, title: &str) -> Result<Thread, String> {
        let title = title.trim();
        if title.is_empty() {
            return Err("标题不能为空".into());
        }
        let by_id: HashMap<&str, &Thread> = self.threads.iter().map(|t| (t.id.as_str(), t)).collect();
        let mut root = *by_id.get(thread_id).ok_or("会话不存在")?;
        let mut ancestors = HashSet::from([root.id.as_str()]);
        while let Some(parent) = root.parent_thread_id.as_deref().and_then(|id| by_id.get(id)) {
            if !ancestors.insert(parent.id.as_str()) {
                return Err("会话 Stage 关系存在循环，无法 fork".into());
            }
            root = parent;
        }
        let mut children: HashMap<&str, Vec<&Thread>> = HashMap::new();
        for thread in &self.threads {
            if let Some(parent) = thread.parent_thread_id.as_deref() {
                children.entry(parent).or_default().push(thread);
            }
        }
        let mut sources = vec![root];
        let mut seen = HashSet::from([root.id.as_str()]);
        let mut index = 0;
        while index < sources.len() {
            for child in children.get(sources[index].id.as_str()).into_iter().flatten() {
                if seen.insert(child.id.as_str()) {
                    sources.push(child);
                }
            }
            index += 1;
        }
        // 远端路由绑定旧 thread id，不能让副本借用原会话的执行通道。
        if sources.iter().any(|t| t.roaming_role.is_some()) {
            return Err("包含漫游的会话暂不支持 fork，请先召回为本地会话".into());
        }
        if sources.iter().any(|t| t.terminal_thread) {
            return Err("终端会话不支持 Fork".into());
        }
        let ids: HashMap<&str, String> = sources.iter()
            .map(|t| (t.id.as_str(), uuid::Uuid::new_v4().to_string())).collect();
        if sources.iter().any(|t| t.stage_source_thread_id.as_deref().is_some_and(|id| !ids.contains_key(id))) {
            return Err("Stage 引用了会话树外的源会话，无法安全 fork".into());
        }
        sources.sort_by_key(|t| t.created_at);
        let now = now_ms();
        let copies: Vec<Thread> = sources.iter().enumerate().map(|(index, source)| {
            let mut copy = self.get(&source.id).ok_or("源会话不可读，未创建副本")?.clone();
            copy.id = ids[source.id.as_str()].clone();
            copy.parent_thread_id = source.parent_thread_id.as_deref().and_then(|id| ids.get(id)).cloned();
            copy.stage_source_thread_id = source.stage_source_thread_id.as_deref().and_then(|id| ids.get(id)).cloned();
            if source.id == root.id {
                copy.title = title.to_string();
            }
            // 不复用 session：下一次发送走现有历史接力，不能写入源 session。
            copy.bot_work = None;
            copy.acp_session_id = None;
            copy.acp_account_id = None;
            copy.pending_stage_context = None;
            copy.handoff_from = (!copy.items.is_empty()).then(|| copy.agent_kind.clone());
            copy.unread_turns = 0;
            copy.ephemeral = false;
            copy.employee_thread = false;
            copy.experience_thread = false;
            copy.terminal_thread = false;
            copy.terminal_config = None;
            copy.agy_conversation_id = None;
            copy.devin_session_id = None;
            copy.codex_session_id = None;
            copy.codex_rollout_path = None;
            copy.title_locked = false;
            copy.created_at = now + index as i64;
            copy.updated_at = copy.created_at;
            Ok(copy)
        }).collect::<Result<_,&str>>()?;
        let selected = copies.iter().find(|t| t.id == ids[thread_id]).unwrap().clone();
        for copy in copies {
            self.save_thread(&copy.id);
            self.threads.push(copy);
        }
        Ok(selected)
    }

    /// 持有 store/trash 锁时清理，避免 fork 或 Stage 仍引用的共享 scratch 目录被删除。
    pub fn cleanup_unused_scratch_dirs(&self, removed: &[Thread], trash: &ThreadTrashStore) {
        for thread in removed {
            let path = PathBuf::from(crate::project_path_key(&thread.cwd));
            if thread.cwd.contains(crate::SCRATCH_MARK)
                && !self.threads.iter().chain(trash.entries.iter().map(|entry| &entry.thread))
                    .any(|retained| {
                        let retained = PathBuf::from(crate::project_path_key(&retained.cwd));
                        retained.starts_with(&path) || path.starts_with(retained)
                    })
            {
                let _ = fs::remove_dir_all(&thread.cwd);
            }
        }
    }

    pub fn thread_by_session_mut(&mut self, session_id: &str) -> Option<&mut Thread> {
        let id=self.threads.iter().find(|t|t.acp_session_id.as_deref()==Some(session_id))?.id.clone();
        self.get_mut(&id)
    }
}

fn normalize_history_paths(thread:&mut Thread){
    thread.cwd=plain_path(&thread.cwd);
    if let Some(w)=thread.worktree.as_mut(){w.repo=plain_path(&w.repo);w.path=plain_path(&w.path);}
}

// ===== 上下文接力：把已有会话历史渲染成注入给新 agent 的上下文 =====

const HANDOFF_USER_MAX: usize = 4000;
const HANDOFF_ASSISTANT_MAX: usize = 6000;
const HANDOFF_TOOL_OUTPUT_MAX: usize = 800;
const HANDOFF_TOTAL_BUDGET: usize = 48000;
const HANDOFF_FULL_TURNS: usize = 10;
const HANDOFF_CONTEXT_THRESHOLD: usize = HANDOFF_TOTAL_BUDGET * 4 / 5;

/// 跨 agent 切换时，把按时间排列的会话条目 + 计划进度渲染成一段上下文文本，
/// 供新 agent 接续。无可用内容时返回 None。
pub fn render_handoff_context(
    items: &[Item],
    plan: Option<&Value>,
    from_label: &str,
    to_label: &str,
) -> Option<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut slim_blocks: Vec<String> = Vec::new();
    let mut turn_users: Vec<String> = Vec::new();
    let mut turn_conclusion: Option<String> = None;
    let mut completed_turns = 0;
    // Everything after the last normally completed turn is an unfinished native trajectory.
    // Under the handoff budget it takes priority over old completed history, so a cancelled
    // turn keeps its assistant/tool state instead of looking like a new conversation.
    let unfinished_item_start = items
        .iter()
        .rposition(|item| {
            matches!(
                item,
                Item::Turn { stop_reason, .. }
                    if matches!(stop_reason.as_str(), "end_turn" | "max_turn_requests")
            )
        })
        .map_or(0, |index| index + 1);
    let mut unfinished_block_start = None;
    for (index, it) in items.iter().enumerate() {
        if index == unfinished_item_start {
            unfinished_block_start = Some(blocks.len());
            // Any prompts not closed by a successful Turn marker belong to the native unfinished
            // trajectory and must not also appear in completed slim memory.
            turn_users.clear();
            turn_conclusion = None;
        }
        match it {
            Item::User { text, images, .. } => {
                let mut t = truncate_middle(text.trim(), HANDOFF_USER_MAX);
                if !images.is_empty() {
                    t.push_str(&format!("（另附 {} 个文件/图片）", images.len()));
                }
                if !t.trim().is_empty() {
                    let block = format!("用户：\n{t}");
                    blocks.push(block.clone());
                    turn_users.push(block);
                }
            }
            Item::Thought { text, .. } if index >= unfinished_item_start => {
                let t = truncate_middle(text.trim(), HANDOFF_ASSISTANT_MAX);
                if !t.trim().is_empty() {
                    blocks.push(format!("{from_label} 推理：\n{t}"));
                }
            }
            Item::Assistant { text, .. } => {
                let t = truncate_middle(text.trim(), HANDOFF_ASSISTANT_MAX);
                if !t.trim().is_empty() {
                    let block = format!("{from_label}：\n{t}");
                    blocks.push(block.clone());
                    turn_conclusion = Some(block);
                }
            }
            Item::Tool { call, .. } => {
                blocks.push(render_handoff_tool(call));
            }
            Item::System { text, level, .. } if level == "error" => {
                let t = truncate_middle(text.trim(), 600);
                if !t.trim().is_empty() {
                    blocks.push(format!("系统错误：{t}"));
                }
            }
            Item::Turn { stop_reason, .. }
                if matches!(stop_reason.as_str(), "end_turn" | "max_turn_requests") =>
            {
                slim_blocks.append(&mut turn_users);
                if let Some(conclusion) = turn_conclusion.take() {
                    slim_blocks.push(conclusion);
                }
                completed_turns += 1;
            }
            _ => {}
        }
    }
    let plan_text = render_handoff_plan(plan);
    if blocks.is_empty() && plan_text.is_empty() {
        return None;
    }
    let native_chars = blocks.iter().map(String::len).sum::<usize>();
    let use_full_context =
        completed_turns < HANDOFF_FULL_TURNS && native_chars < HANDOFF_CONTEXT_THRESHOLD;
    let body = if use_full_context {
        clip_blocks_to_budget(
            &blocks,
            HANDOFF_TOTAL_BUDGET,
            unfinished_block_start.filter(|start| *start < blocks.len()),
        )
    } else {
        // Stage one keeps completed prompts and conclusions but drops their tool trajectory.
        // Unfinished work remains native. Stage two only clips old compact turns after this
        // prompt/conclusion representation reaches the same 80% capacity threshold.
        let slim_completed_count = slim_blocks.len();
        slim_blocks.extend(
            blocks
                .iter()
                .skip(unfinished_block_start.unwrap_or(blocks.len()))
                .cloned(),
        );
        let slim_chars = slim_blocks.iter().map(String::len).sum::<usize>();
        let budget = if slim_chars >= HANDOFF_CONTEXT_THRESHOLD {
            HANDOFF_CONTEXT_THRESHOLD
        } else {
            HANDOFF_TOTAL_BUDGET
        };
        clip_blocks_to_budget(
            &slim_blocks,
            budget,
            (slim_completed_count < slim_blocks.len()).then_some(slim_completed_count),
        )
    };
    let mut out = String::new();
    out.push_str(&format!(
        "［上下文接力］本会话此前由 {from_label} 处理，现在改由你（{to_label}）接手。\
下面是按时间顺序的对话与操作记录，请通读后在此基础上继续完成用户的任务：不要重复已经做过的工作；\
涉及的文件请以工作目录中的当前实际内容为准，必要时用读取工具确认。\n\n"
    ));
    out.push_str("========== 历史记录开始 ==========\n");
    out.push_str(&body);
    out.push_str("\n========== 历史记录结束 ==========");
    out.push_str(&plan_text);
    out.push_str("\n\n以上为历史背景，请据此理解上下文，并回应用户接下来的消息。");
    Some(out)
}

fn render_handoff_plan(plan: Option<&Value>) -> String {
    let Some(arr) = plan.and_then(|p| p.as_array()) else {
        return String::new();
    };
    let mut lines: Vec<String> = Vec::new();
    for e in arr {
        let content = e["content"].as_str().unwrap_or("").trim();
        if content.is_empty() {
            continue;
        }
        let mark = match e["status"].as_str().unwrap_or("pending") {
            "completed" => "[完成]",
            "in_progress" => "[进行中]",
            "interrupted" | "cancelled" => "[已中断]",
            _ => "[待办]",
        };
        lines.push(format!("{mark} {content}"));
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("\n\n【此前的计划进度】\n{}", lines.join("\n"))
    }
}

fn render_handoff_tool(call: &ToolCall) -> String {
    let title = if call.title.trim().is_empty() {
        call.kind.as_str()
    } else {
        call.title.trim()
    };
    let mut s = format!("[工具] {title}");
    let status = match call.status.as_str() {
        "completed" => "完成",
        "failed" => "失败",
        "in_progress" => "进行中",
        "pending" => "待执行",
        _ => "",
    };
    if !status.is_empty() {
        s.push_str(&format!("（{status}）"));
    }
    let paths: Vec<String> = call
        .locations
        .iter()
        .filter_map(|l| l["path"].as_str().map(|p| p.to_string()))
        .collect();
    if !paths.is_empty() {
        s.push_str(&format!("\n  涉及文件：{}", paths.join("、")));
    }
    let out = tool_output_text(&call.content);
    let out = out.trim();
    if !out.is_empty() {
        s.push_str(&format!(
            "\n  输出：{}",
            truncate_middle(out, HANDOFF_TOOL_OUTPUT_MAX)
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_artifacts_without_a_live_index_are_swept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("live.json"), "{}").unwrap();
        for name in ["live.parts", "gone.parts"] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("object"), "x").unwrap();
        }
        for name in ["live.json.previous", "gone.json.previous", "gone.json.backup", ".parts"] {
            fs::write(root.join(name), "x").unwrap();
        }
        sweep_orphan_thread_artifacts(root);
        let mut left: Vec<_> = fs::read_dir(root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, [".parts", "live.json", "live.json.previous", "live.parts"]);
    }

    fn temp_thread_store_dir() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nova-thread-store-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sending_prompts_clears_and_persists_unread_turns() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThreadStore::load(dir.path().to_path_buf());
        for local in [false, true] {
            let mut thread = Thread::new("project".into(), AgentKind::Lyra, None, None, None, false);
            thread.unread_turns = 3;
            if local {
                thread.push_user_local(String::new(), vec![PromptImage {
                    name: "image.png".into(), mime_type: "image/png".into(),
                    data: Some("YWJj".into()), uri: None, size: Some(3),
                }]);
            } else {
                thread.push_user("follow-up".into(), Vec::new());
            }
            assert_eq!(thread.unread_turns, 0);
            store.threads.push(thread);
        }
        store.save_now();
        let reloaded = ThreadStore::load(dir.path().to_path_buf());
        assert_eq!(reloaded.threads.len(), 2);
        assert!(reloaded.threads.iter().all(|thread| thread.unread_turns == 0));
    }

    #[test]
    fn retired_experiment_history_survives_full_legacy_and_sqlite_saves() {
        use serde_json::json;
        for sqlite in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let mut row = Thread::new(root.to_string_lossy().into_owned(), AgentKind::Lyra, None, None, None, false);
            let id = row.id.clone();
            row.push_user("previous task".into(), vec![]);
            let old = row.push_turn(1500, Some(&json!({"inputTokens":20,"outputTokens":3,"totalTokens":23})), "end_turn", true);
            let old_id = old.id();
            let null_id = row.push_turn(100, None, "end_turn", false).id();
            // Seed an actual legacy aggregate with pre-retirement bytes, without
            // allowing the new constructor to manufacture any experiment stats.
            let mut legacy = serde_json::to_value(&row).unwrap();
            let stats = json!({"resumes":1,"hits":2,"predictions":3,"legacyAdditional":{"exact":[true,"opaque",null,527]}});
            legacy["items"][1]["interleaved"] = stats.clone();
            legacy["items"][2]["interleaved"] = Value::Null;
            let expected_old = legacy["items"][1].clone();
            let expected_null = legacy["items"][2].clone();
            fs::write(root.join("threads.json"), serde_json::to_vec(&json!({"threads":[legacy]})).unwrap()).unwrap();
            let mut store = if sqlite {
                let mut store = ThreadStore::load_runtime(root.to_path_buf()).unwrap();
                let (at, inventory) = store.take_history_inventory().unwrap();
                store.promote_history(inventory.run(&at).unwrap());
                store
            } else { ThreadStore::load(root.to_path_buf()) };
            let row = store.get_mut(&id).unwrap();
            assert_eq!(serde_json::to_value(&row.items[1]).unwrap(), expected_old);
            assert_eq!(serde_json::to_value(&row.items[2]).unwrap(), expected_null);
            // Even a supplied stale stats object cannot produce a new archive field.
            let fresh = row.push_turn(200, Some(&json!({"inputTokens":6,"outputTokens":4,"totalTokens":10,"interleaved":stats})), "end_turn", true);
            let new_id = fresh.id();
            let expected_new = serde_json::to_value(&fresh).unwrap();
            assert!(expected_new.get("interleaved").is_none());
            row.title = "updated".into();
            store.save_now(); // real full authoritative snapshot, not only a suffix append
            drop(store);

            let expected = vec![expected_old, expected_null, expected_new];
            let from_disk: Vec<Value> = if sqlite {
                let db = history_db::open(root).unwrap();
                assert!(history_db::has_record(&db, &id).unwrap());
                history_db::turns(&db, &id).unwrap().unwrap()
            } else {
                let path = root.join("threads").join(ThreadStore::thread_file_name(&id));
                assert!(crate::thread_storage::is_chunked(&path));
                let restored = crate::thread_storage::read(&path).unwrap();
                restored.items.iter().filter(|item| matches!(item, Item::Turn { .. }))
                    .map(|item| serde_json::to_value(item).unwrap()).collect()
            };
            assert_eq!(from_disk, expected, "full persisted history (sqlite={sqlite})");
            let reopened = if sqlite { ThreadStore::load_runtime(root.to_path_buf()).unwrap() }
                else { ThreadStore::load(root.to_path_buf()) };
            let raw = reopened.history_items(&id, &[old_id, null_id, new_id]).unwrap();
            assert_eq!(raw.iter().map(|item| serde_json::to_value(item).unwrap()).collect::<Vec<_>>(), expected);
            assert_eq!(reopened.get(&id).unwrap().title, "updated");
        }
    }

    #[test]
    fn fork_thread_copies_entire_stage_tree_without_changing_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThreadStore::load(dir.path().to_path_buf());
        let mut root = Thread::new("project".into(), AgentKind::Lyra, Some("model".into()), Some("plan".into()), None, true);
        root.title = "original".into();
        root.acp_session_id = Some("original-provider".into());
        root.pending_stage_context = Some("stale context".into());
        root.plan = Some(serde_json::json!([{ "step": "test", "status": "pending" }]));
        for i in 0..140 {
            root.push_user(format!("history {i}"), vec![PromptImage {
                name: "attachment".into(), mime_type: "image/png".into(), data: Some("YWJj".into()), uri: None, size: Some(3),
            }]);
        }
        root.unread_turns = 3;
        let mut stage = root.clone();
        stage.id = "stage".into();
        stage.title = "stage title".into();
        stage.parent_thread_id = Some(root.id.clone());
        stage.stage_source_thread_id = Some(root.id.clone());
        let mut sibling = stage.clone();
        sibling.id = "sibling".into();
        let mut child = stage.clone();
        child.id = "child".into();
        child.parent_thread_id = Some(stage.id.clone());
        child.stage_source_thread_id = Some(stage.id.clone());
        child.subagent = true;
        let unrelated = Thread::new("other".into(), AgentKind::Lyra, None, None, None, false);
        store.threads = vec![root, stage, sibling, child, unrelated];
        store.save_now();
        let originals = serde_json::to_value(&store.threads).unwrap();
        let original_paths: Vec<_> = store.threads.iter().map(|t| dir.path().join("threads").join(ThreadStore::thread_file_name(&t.id))).collect();
        let original_bytes: Vec<_> = original_paths.iter().map(|path| fs::read(path).unwrap()).collect();

        let selected = store.fork_thread("stage", "  independent fork  ").unwrap();
        assert_eq!(store.threads.len(), 9);
        assert_eq!(serde_json::to_value(&store.threads[..5]).unwrap(), originals);
        let copies = &store.threads[5..];
        let root_copy = copies.iter().find(|t| t.parent_thread_id.is_none()).unwrap();
        assert_eq!(root_copy.title, "independent fork");
        assert_eq!(selected.title, "stage title");
        assert_eq!(selected.parent_thread_id.as_deref(), Some(root_copy.id.as_str()));
        assert_eq!(selected.stage_source_thread_id, selected.parent_thread_id);
        let child_copy = copies.iter().find(|t| t.subagent).unwrap();
        assert_eq!(child_copy.parent_thread_id.as_deref(), Some(selected.id.as_str()));
        assert_eq!(child_copy.stage_source_thread_id, child_copy.parent_thread_id);
        for copy in copies {
            assert!(!store.threads[..5].iter().any(|t| t.id == copy.id));
            assert!(copy.acp_session_id.is_none());
            assert!(copy.pending_stage_context.is_none() && copy.handoff_from == Some(AgentKind::Lyra));
            assert!(!copy.ephemeral && copy.unread_turns == 0);
            assert_eq!(copy.cwd, "project");
            assert_eq!(copy.model.as_deref(), Some("model"));
            assert_eq!(copy.mode.as_deref(), Some("plan"));
            assert_eq!(copy.plan, store.threads[0].plan);
            assert_eq!(serde_json::to_value(&copy.items).unwrap(), originals[0]["items"]);
        }
        let mut snapshot = store.take_persist_snapshot().unwrap();
        assert!(!snapshot.full);
        assert_eq!(snapshot.threads.len(), 4);
        ThreadStore::write_persist_snapshot(&mut snapshot).unwrap();
        for (path, bytes) in original_paths.iter().zip(original_bytes) {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        let reloaded = ThreadStore::load(dir.path().to_path_buf());
        assert_eq!(reloaded.get(&selected.id).unwrap().items.len(), 140);
        let fork = store.get_mut(&selected.id).unwrap();
        assert!(fork.take_prompt_context("Lyra").unwrap().contains("history 139"));
        fork.title = "renamed fork".into();
        fork.items.clear();
        store.threads.truncate(5);
        assert_eq!(serde_json::to_value(&store.threads).unwrap(), originals);
        assert_eq!(store.get("stage").unwrap().pending_stage_context.as_deref(), Some("stale context"));
    }

    #[test]
    fn fork_thread_rejects_invalid_or_shared_remote_routes_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThreadStore::load(dir.path().to_path_buf());
        let source = Thread::new("project".into(), AgentKind::Lyra, None, None, None, false);
        let id = source.id.clone();
        store.threads.push(source.clone());
        assert!(store.fork_thread(&id, "  ").is_err());
        assert!(store.fork_thread("missing", "fork").is_err());
        for case in 0..3 {
            let mut invalid = source.clone();
            match case {
                0 => invalid.roaming_role = Some("guest".into()),
                1 => invalid.parent_thread_id = Some(id.clone()),
                _ => invalid.stage_source_thread_id = Some("outside-tree".into()),
            }
            store.threads = vec![invalid];
            let before = serde_json::to_value(&store.threads).unwrap();
            assert!(store.fork_thread(&id, "fork").is_err());
            assert_eq!(serde_json::to_value(&store.threads).unwrap(), before);
            assert!(store.take_persist_snapshot().is_none());
        }
    }

    #[test]
    fn fork_thread_scratch_cleanup_keeps_live_and_trashed_copies() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join(crate::SCRATCH_MARK).join("shared");
        fs::create_dir_all(&scratch).unwrap();
        fs::write(scratch.join("keep.txt"), "keep").unwrap();
        let mut store = ThreadStore::load(dir.path().to_path_buf());
        let mut trash = ThreadTrashStore::load(&dir.path().to_path_buf());
        let source = Thread::new(scratch.to_string_lossy().into_owned(), AgentKind::Lyra, None, None, None, true);
        store.threads.push(source.clone());
        let fork = store.fork_thread(&source.id, "fork").unwrap();
        // 退出时删临时源会话，不能连带清掉持久副本的工作目录。
        let removed = store.purge_ephemeral();
        store.cleanup_unused_scratch_dirs(&removed, &trash);
        assert!(scratch.join("keep.txt").exists());
        // 副本切到原工作区子目录后删除，父目录中的源会话也必须受到保护。
        let nested = scratch.join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("keep.txt"), "keep").unwrap();
        let mut nested_fork = fork.clone();
        nested_fork.cwd = nested.to_string_lossy().into_owned();
        store.threads = vec![source.clone()];
        store.cleanup_unused_scratch_dirs(&[nested_fork], &trash);
        assert!(nested.join("keep.txt").exists());
        store.cleanup_unused_scratch_dirs(&[fork.clone()], &trash);
        assert!(scratch.join("keep.txt").exists());
        trash.move_to_trash(vec![source], now_ms()).unwrap();
        store.threads.clear();
        store.cleanup_unused_scratch_dirs(&[fork.clone()], &trash);
        assert!(scratch.join("keep.txt").exists());
        trash.entries.clear();
        store.cleanup_unused_scratch_dirs(&[fork], &trash);
        assert!(!scratch.exists());
    }

    #[test]
    fn only_lyra_is_an_executable_agent_kind() {
        for raw in ["lyra", " LYRA ", "alkaid"] {
            assert_eq!(AgentKind::from_str(raw), Some(AgentKind::Lyra));
            assert!(AgentKind::Lyra.is_supported());
            assert_eq!(serde_json::from_value::<AgentKind>(serde_json::json!(raw)).unwrap(), AgentKind::Lyra);
        }
        assert_eq!(serde_json::to_value(AgentKind::Lyra).unwrap(), "lyra");
        for raw in ["antigravity", " ANTIGRAVITY "] {
            assert_eq!(AgentKind::from_str(raw), Some(AgentKind::Antigravity));
            assert_eq!(serde_json::from_value::<AgentKind>(serde_json::json!(raw)).unwrap(), AgentKind::Antigravity);
        }
        assert_eq!(serde_json::to_value(AgentKind::Antigravity).unwrap(), "antigravity");
        assert_eq!(AgentKind::Antigravity.label(), "Antigravity");
        assert!(!AgentKind::Antigravity.is_supported());
        for raw in ["", "unknown-backend", "unsupported"] {
            assert_eq!(AgentKind::from_str(raw), None);
            let kind: AgentKind = serde_json::from_value(serde_json::json!(raw)).unwrap();
            assert_eq!(kind, AgentKind::Unsupported);
            assert_eq!(kind.as_str(), "unsupported");
            assert_eq!(kind.label(), "不支持的后端");
        }
    }

    #[test]
    fn agy_legacy_retirement_archive_and_terminal_boundaries() {
        for owner in [None, Some("old-account".to_string())] {
            let mut thread = Thread::new(".".into(), AgentKind::Antigravity, Some("old-native-model".into()), None, Some("high".into()), false);
            thread.acp_session_id = Some("old-remote-cid".into());
            thread.acp_account_id = owner;
            thread.push_user("saved original transcript".into(), Vec::new());
            let raw = serde_json::to_value(&thread).unwrap();
            let mut archive: Thread = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(archive.agent_kind, AgentKind::Antigravity);
            assert!(archive.agent_kind.ensure_not_retired_agy_chat().is_err());
            assert!(!archive.agent_kind.is_supported());
            assert!(crate::backend_migration::bind_thread(&mut archive, "new-provider/model").is_err());
            assert!(!archive.migrate_to_lyra(Some("new-provider/model".into())));
            assert_eq!(serde_json::to_value(&archive).unwrap(), raw);
        }
        let mut terminal = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        terminal.terminal_thread = true;
        terminal.terminal_config = Some(TerminalSessionConfig { mode: crate::settings::TerminalMenuMode::Antigravity,
            agy_account_id: Some("terminal-account".into()), ..Default::default() });
        terminal.agy_conversation_id = Some("terminal-cid".into());
        let json = serde_json::to_value(&terminal).unwrap();
        let terminal: Thread = serde_json::from_value(json.clone()).unwrap();
        assert!(terminal.agent_kind.is_supported());
        assert!(terminal.agent_kind.ensure_not_retired_agy_chat().is_ok());
        assert_eq!(serde_json::to_value(&terminal).unwrap(), json);
        assert_eq!(terminal.terminal_config.unwrap().agy_account_id.as_deref(), Some("terminal-account"));
        assert_eq!(terminal.agy_conversation_id.as_deref(), Some("terminal-cid"));
        assert!(AgentKind::Lyra.ensure_not_retired_agy_chat().is_ok());
    }

    #[test]
    fn legacy_agent_sources_roundtrip_without_becoming_executable() {
        for source in ["claude", "claudecode", "codex", "codexplus", "devin", "codebuddy", "codebuddyplus", "workbuddy", "opencode", "opencodeplus"] {
            let raw = format!(" {} ", source.to_uppercase());
            let kind: AgentKind = serde_json::from_value(serde_json::json!(raw)).unwrap();
            assert_eq!(kind, AgentKind::Legacy(source.into()));
            assert_eq!(kind.as_str(), source);
            assert_eq!(kind.label(), "待迁移后端");
            assert_eq!(serde_json::to_value(&kind).unwrap(), source);
            assert_eq!(AgentKind::from_str(&raw), None);
        }
    }

    #[test]
    fn migration_preserves_inputs_until_commit_and_seeds_history_once() {
        let mut source = Thread::new("project".into(), AgentKind::Legacy("codex".into()), Some("auto".into()), Some("plan".into()), Some("high".into()), false);
        source.auto_routed_model = Some("original-model:high".into());
        source.auto_route_selection = Some("auto".into());
        source.acp_session_id = Some("old-session".into());
        source.push_user("保留这段上下文".into(), Vec::new());
        source.plan = Some(serde_json::json!([{ "content": "待完成工作", "status": "pending" }]));
        source.updated_at = 12_345;
        let raw = serde_json::to_value(&source).unwrap();
        let mut thread: Thread = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(serde_json::to_value(&thread).unwrap(), raw);

        assert!(thread.migrate_to_lyra(Some("local-provider/original-model:high".into())));
        assert_eq!(thread.agent_kind, AgentKind::Lyra);
        assert_eq!(thread.model.as_deref(), Some("local-provider/original-model:high"));
        assert!(thread.reasoning_effort.is_none());
        assert_eq!(thread.created_at, source.created_at);
        assert_eq!(thread.updated_at, source.updated_at);
        assert_eq!(thread.mode, source.mode);
        assert_eq!(thread.plan, source.plan);
        assert_eq!(serde_json::to_value(&thread.items).unwrap(), raw["items"]);
        assert!(thread.acp_session_id.is_none());
        assert!(thread.auto_routed_model.is_none() && thread.auto_route_selection.is_none());
        let migrated = serde_json::to_value(&thread).unwrap();
        assert!(migrated.get("autoRoutedModel").is_none());
        assert!(migrated.get("autoRouteSelection").is_none());
        assert!(thread.take_prompt_context("Lyra").unwrap().contains("保留这段上下文"));
        assert!(thread.take_prompt_context("Lyra").is_none());

        thread.acp_session_id = Some("lyra-session".into());
        let before = serde_json::to_value(&thread).unwrap();
        assert!(!thread.migrate_to_lyra(None));
        assert_eq!(serde_json::to_value(&thread).unwrap(), before);
        let mut unsupported = Thread::new("project".into(), AgentKind::Unsupported, None, None, None, false);
        assert!(!unsupported.migrate_to_lyra(None));
    }

    #[test]
    fn legacy_threads_json_is_migrated_to_one_file_per_thread() {
        let data_dir = temp_thread_store_dir();
        let mut first = Thread::new(
            "/tmp/project-a".into(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        first.title = "First".into();
        let mut second = Thread::new(
            "/tmp/project-b".into(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        second.title = "Second".into();
        let ids = [first.id.clone(), second.id.clone()];
        fs::write(
            data_dir.join("threads.json"),
            serde_json::to_string(&StoreFile {
                threads: vec![first, second],
            })
            .unwrap(),
        )
        .unwrap();

        let store = ThreadStore::load(data_dir.clone());

        assert_eq!(store.threads.len(), 2);
        assert!(!data_dir.join("threads.json").exists());
        assert!(data_dir.join("threads.json.backup").exists());
        for id in &ids {
            assert!(data_dir
                .join("threads")
                .join(ThreadStore::thread_file_name(id))
                .exists());
        }
        let reloaded = ThreadStore::load(data_dir.clone());
        assert_eq!(reloaded.threads.len(), 2);
        assert!(ids.iter().all(|id| reloaded.get(id).is_some()));

        fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn incremental_snapshot_writes_only_dirty_thread_and_keeps_later_updates() {
        let data_dir = temp_thread_store_dir();
        let mut store = ThreadStore::load(data_dir.clone());
        let mut first = Thread::new(
            "/tmp/project-a".into(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        first.title = "First".into();
        let first_id = first.id.clone();
        let mut second = Thread::new(
            "/tmp/project-b".into(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        second.title = "Second".into();
        let second_id = second.id.clone();
        store.threads = vec![first, second];
        store.save_now();

        let second_path = data_dir
            .join("threads")
            .join(ThreadStore::thread_file_name(&second_id));
        let second_before = fs::read_to_string(&second_path).unwrap();
        store.get_mut(&first_id).unwrap().title = "First v1".into();
        store.save_thread(&first_id);
        let mut first_snapshot = store.take_persist_snapshot().unwrap();
        assert!(!first_snapshot.full);
        assert_eq!(first_snapshot.threads.len(), 1);

        // 旧快照写盘期间到达的新更新必须保留为下一批，而不是被 take 清掉。
        store.get_mut(&first_id).unwrap().title = "First v2".into();
        store.save_thread(&first_id);
        ThreadStore::write_persist_snapshot(&mut first_snapshot).unwrap();
        let mut second_snapshot = store.take_persist_snapshot().unwrap();
        ThreadStore::write_persist_snapshot(&mut second_snapshot).unwrap();

        assert_eq!(fs::read_to_string(&second_path).unwrap(), second_before);
        let reloaded = ThreadStore::load(data_dir.clone());
        assert_eq!(reloaded.get(&first_id).unwrap().title, "First v2");
        assert_eq!(reloaded.get(&second_id).unwrap().title, "Second");
        fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn split_thread_store_removes_deleted_thread_files() {
        let data_dir = temp_thread_store_dir();
        let mut store = ThreadStore::load(data_dir.clone());
        let first = Thread::new(
            "/tmp/project-a".into(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        let first_id = first.id.clone();
        let second = Thread::new(
            "/tmp/project-b".into(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        let second_id = second.id.clone();
        store.threads = vec![first, second];
        store.save_now();

        let threads_dir = data_dir.join("threads");
        assert!(threads_dir
            .join(ThreadStore::thread_file_name(&first_id))
            .exists());
        assert!(threads_dir
            .join(ThreadStore::thread_file_name(&second_id))
            .exists());

        store.threads.retain(|thread| thread.id != first_id);
        store.save_now();

        assert!(!threads_dir
            .join(ThreadStore::thread_file_name(&first_id))
            .exists());
        assert!(threads_dir
            .join(ThreadStore::thread_file_name(&second_id))
            .exists());
        fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn duplicate_tool_output_is_removed_from_raw_output() {
        let repeated = "same tool output";
        let mut call = ToolCall {
            tool_call_id: "call-1".into(),
            parallel: false,
            title: "read_files".into(),
            kind: "read".into(),
            status: "completed".into(),
            content: vec![serde_json::json!({
                "type": "content",
                "content": { "type": "text", "text": repeated }
            })],
            locations: Vec::new(),
            raw_input: None,
            raw_output: Some(serde_json::json!({
                "content": [{ "type": "text", "text": repeated }],
                "details": { "count": 3 }
            })),
        };

        deduplicate_tool_output(&mut call);

        assert_eq!(
            call.raw_output,
            Some(serde_json::json!({ "details": { "count": 3 } }))
        );
        let serialized = serde_json::to_string(&call).unwrap();
        assert_eq!(serialized.matches(repeated).count(), 1);
    }

    #[test]
    fn duplicate_command_output_keeps_structured_metadata() {
        let mut call = ToolCall {
            tool_call_id: "call-2".into(),
            parallel: false,
            title: "cargo check".into(),
            kind: "execute".into(),
            status: "completed".into(),
            content: vec![serde_json::json!({
                "type": "content",
                "content": { "type": "text", "text": "Finished" }
            })],
            locations: Vec::new(),
            raw_input: None,
            raw_output: Some(serde_json::json!({
                "aggregatedOutput": "Finished",
                "exitCode": 0
            })),
        };

        deduplicate_tool_output(&mut call);

        assert_eq!(call.raw_output, Some(serde_json::json!({ "exitCode": 0 })));
    }

    #[test]
    fn distinct_raw_output_is_preserved() {
        let mut call = ToolCall {
            tool_call_id: "call-3".into(),
            parallel: false,
            title: "tool".into(),
            kind: "other".into(),
            status: "completed".into(),
            content: vec![serde_json::json!({
                "type": "content",
                "content": { "type": "text", "text": "preview" }
            })],
            locations: Vec::new(),
            raw_input: None,
            raw_output: Some(serde_json::json!({ "result": "different detail" })),
        };

        deduplicate_tool_output(&mut call);

        assert_eq!(
            call.raw_output,
            Some(serde_json::json!({ "result": "different detail" }))
        );
    }

    #[test]
    fn handoff_uses_two_stage_context_compaction() {
        let mut items = Vec::new();
        for index in 1..=10 {
            items.push(Item::User {
                id: index * 4,
                text: format!("提示 {index}"),
                ts: now_ms(),
                images: Vec::new(),
            });
            items.push(Item::Tool {
                id: index * 4 + 1,
                ts: now_ms(),
                call: ToolCall {
                    tool_call_id: format!("tool-{index}"),
                    parallel: false,
                    title: "read".into(),
                    kind: "read".into(),
                    status: "completed".into(),
                    content: vec![serde_json::json!({ "type": "content", "text": "工具轨迹" })],
                    locations: Vec::new(),
                    raw_input: None,
                    raw_output: None,
                },
            });
            items.push(Item::Assistant {
                printed_tool: None,
                id: index * 4 + 2,
                text: format!("结论 {index}"),
                ts: now_ms(),
            });
            items.push(Item::Turn {
                id: index * 4 + 3,
                ts: now_ms(),
                duration_ms: 1,
                total_tokens: None,
                input_tokens: None,
                context_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                memory_tokens: None,
                memory_cache_read: None,
                memory_prefix_tokens: None,
                memory_prefix_cache_read: None,
                retired_interleaved: None,
                advisor_reply: None,
                turn_instance_id: None,
                cost_usd: None,
                unpriced_tokens: None,
                unknown_requests: None,
                request_accounted: false,
                stop_reason: "end_turn".into(),
            });
        }

        let context = render_handoff_context(&items, None, "Lyra", "Lyra").unwrap();

        assert!(context.contains("提示 1"));
        assert!(context.contains("结论 10"));
        assert!(!context.contains("工具轨迹"));
    }

    #[test]
    fn handoff_keeps_reasoning_from_an_interrupted_turn() {
        let items = vec![
            Item::User {
                id: 1,
                text: "检查并修复问题".into(),
                ts: now_ms(),
                images: Vec::new(),
            },
            Item::Thought {
                id: 2,
                text: "需要先读取配置文件".into(),
                ts: now_ms(),
            },
            Item::Tool {
                id: 3,
                ts: now_ms(),
                call: ToolCall {
                    tool_call_id: "read-1".into(),
                    parallel: false,
                    title: "read".into(),
                    kind: "read".into(),
                    status: "completed".into(),
                    content: vec![serde_json::json!({ "type": "content", "content": "关键配置" })],
                    locations: Vec::new(),
                    raw_input: Some(serde_json::json!({ "path": "config.json" })),
                    raw_output: None,
                },
            },
        ];

        let context = render_handoff_context(&items, None, "Lyra", "Lyra").unwrap();

        assert!(context.contains("Lyra 推理：\n需要先读取配置文件"));
        assert!(context.contains("检查并修复问题"));
        assert!(context.contains("read"));
    }

    #[test]
    fn handoff_budget_prioritizes_an_interrupted_tool_trajectory() {
        let old = "旧轮已完成".repeat(HANDOFF_TOTAL_BUDGET);
        let blocks = vec![
            format!("用户：\n{old}"),
            "旧轮结论".into(),
            "用户：\n请继续未完成任务".into(),
            "[工具] read（完成）\n  输出：关键文件内容".into(),
        ];

        let context = clip_blocks_to_budget(&blocks, 120, Some(2));

        assert!(!context.contains("旧轮已完成"));
        assert!(context.contains("请继续未完成任务"));
        assert!(context.contains("[工具] read"));
        assert!(context.contains("关键文件内容"));
    }

    #[test]
    fn edited_lyra_prompt_replays_retained_history_once() {
        let mut thread = Thread::new(
            "D:/project".into(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        thread.push_user("先定位问题".into(), Vec::new());
        thread.items.push(Item::Assistant {
            printed_tool: None,
            id: thread.next_item_id(),
            text: "问题位于会话恢复逻辑。".into(),
            ts: now_ms(),
        });
        thread.handoff_from = Some(AgentKind::Lyra);

        let context = thread
            .take_prompt_context("Lyra")
            .expect("重编辑后应把截断点前的历史交给新的 Lyra 会话");

        assert!(context.contains("用户：\n先定位问题"));
        assert!(context.contains("Lyra：\n问题位于会话恢复逻辑。"));
        assert!(thread.take_prompt_context("Lyra").is_none());

        thread.items.clear();
        thread.handoff_from = None;
        assert!(thread.take_prompt_context("Lyra").is_none());
    }

    #[test]
    fn missing_backend_is_legacy_devin_not_lyra() {
        let thread = Thread::new(String::new(), AgentKind::Lyra, None, None, None, false);
        let mut value = serde_json::to_value(thread).unwrap();
        value.as_object_mut().unwrap().remove("agentKind");
        let restored: Thread = serde_json::from_value(value).unwrap();
        assert_eq!(restored.agent_kind, AgentKind::Legacy("devin".into()));
    }

    #[test]
    fn thread_defaults_optional_persistence_fields() {
        let thread = Thread::new(String::new(), AgentKind::Lyra, None, None, None, false);
        let mut value = serde_json::to_value(thread).expect("线程应可序列化");
        let object = value.as_object_mut().expect("线程应序列化为对象");
        object.remove("starred");
        object.remove("unreadTurns");

        let restored: Thread = serde_json::from_value(value).expect("旧线程应可反序列化");
        assert!(!restored.starred);
        assert_eq!(restored.unread_turns, 0);
    }
}

/// 按字符数从中间截断，保留首尾，避免单条过长撑爆预算
fn tool_output_text(content: &[Value]) -> String {
    let mut parts = Vec::new();
    for item in content {
        match item["type"].as_str() {
            Some("content") => {
                if let Some(text) = item["content"]["text"].as_str() {
                    if !text.trim().is_empty() {
                        parts.push(text.to_string());
                    }
                }
            }
            Some("diff") => {
                if let Some(path) = item["path"].as_str() {
                    parts.push(format!("（修改文件：{path}）"));
                }
            }
            _ => {}
        }
    }
    parts.join("\n")
}

fn truncate_middle(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        return s.to_string();
    }
    let head = max * 2 / 3;
    let tail = max.saturating_sub(head);
    let omitted = chars.len() - head - tail;
    let mut out: String = chars[..head].iter().collect();
    out.push_str(&format!("\n…〔省略 {omitted} 字〕…\n"));
    out.extend(chars[chars.len() - tail..].iter());
    out
}

/// 控制总长度：通常保留首条需求和最近记录；若尾部是未完成轮次，则优先完整保留该轮的
/// 用户、assistant 与工具块，剩余预算才用于更早历史。
fn clip_blocks_to_budget(
    blocks: &[String],
    budget: usize,
    protected_tail_start: Option<usize>,
) -> String {
    let sep = 2usize; // "\n\n"
    let total: usize = blocks.iter().map(|block| block.chars().count() + sep).sum();
    if total <= budget {
        return blocks.join("\n\n");
    }

    let protected_start = protected_tail_start.unwrap_or(blocks.len());
    let protected_cost: usize = blocks[protected_start..]
        .iter()
        .map(|block| block.chars().count() + sep)
        .sum();
    if protected_start < blocks.len() && protected_cost <= budget {
        let mut used = protected_cost;
        let mut prefix = Vec::new();
        for block in blocks[..protected_start].iter().rev() {
            let cost = block.chars().count() + sep;
            if used + cost > budget {
                continue;
            }
            used += cost;
            prefix.push(block.clone());
        }
        prefix.reverse();
        let omitted = protected_start.saturating_sub(prefix.len());
        if omitted > 0 {
            prefix.insert(
                0,
                format!("…〔为保留未完成轮次，省略更早 {omitted} 条记录〕…"),
            );
        }
        prefix.extend_from_slice(&blocks[protected_start..]);
        return prefix.join("\n\n");
    }

    let first = blocks.first().cloned().unwrap_or_default();
    let mut used = first.chars().count() + sep;
    let mut tail = Vec::new();
    for block in blocks.iter().skip(1).rev() {
        let cost = block.chars().count() + sep;
        if used + cost > budget {
            continue;
        }
        used += cost;
        tail.push(block.clone());
    }
    tail.reverse();
    let omitted = blocks.len().saturating_sub(1).saturating_sub(tail.len());
    let mut parts = vec![first];
    if omitted > 0 {
        parts.push(format!("…〔为控制长度，省略中间 {omitted} 条记录〕…"));
    }
    parts.extend(tail);
    parts.join("\n\n")
}

#[cfg(test)]
#[test]
fn native_100k_append_captures_only_the_new_item(){
    let root=tempfile::tempdir().unwrap();
    let mut store=ThreadStore::load_runtime(root.path().to_path_buf()).unwrap();
    let mut thread=Thread::new("/synthetic".into(),AgentKind::Lyra,None,None,None,false);
    let id=thread.id.clone();
    thread.items=(1..=100_000).map(|id|Item::Assistant{ printed_tool: None,id,ts:id as i64,text:"真实历史".repeat(30)}).collect();
    store.threads.push(thread);store.save_thread(&id);
    ThreadStore::write_persist_snapshot(&mut store.take_persist_snapshot().unwrap()).unwrap();
    let conn=history_db::open(root.path()).unwrap();
    conn.execute_batch("CREATE TABLE writes(k TEXT); CREATE TRIGGER report_insert AFTER INSERT ON events BEGIN INSERT INTO writes VALUES('insert'); END; CREATE TRIGGER report_update AFTER UPDATE ON events BEGIN INSERT INTO writes VALUES('update'); END;").unwrap();
    let thread=store.get_mut(&id).unwrap();let start=thread.items.len();
    thread.push_user("只新增一条".into(),vec![]);store.save_thread_from(&id,start);
    let t=std::time::Instant::now();let mut snapshot=store.take_persist_snapshot().unwrap();let capture=t.elapsed();
    assert_eq!(snapshot.threads[0].items.len(),1);
    assert_eq!(snapshot.sqlite.as_ref().unwrap().starts[&id],100_000);
    let t=std::time::Instant::now();ThreadStore::write_persist_snapshot(&mut snapshot).unwrap();
    assert_eq!(conn.query_row("SELECT count(*) FROM writes",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert_eq!(conn.query_row("SELECT k FROM writes",[],|r|r.get::<_,String>(0)).unwrap(),"insert");
    eprintln!("native 100k live append: capture_us={} transaction_us={} one insert, no prior rewrites",capture.as_micros(),t.elapsed().as_micros());
}


#[cfg(test)]
#[test]
fn printed_tool_protocol_envelope_survives_sqlite_history_without_making_a_new_message(){
    let root=tempfile::tempdir().unwrap();
    let source="<thinking>fixture hidden raw</thinking>\nNatural answer.";
    let end=source.find("</thinking>").unwrap()+"</thinking>".len();
    let marker=PrintedToolPresentation::verified_envelope(source,0,end,0,true,false).unwrap();
    let mut store=ThreadStore::load_runtime(root.path().to_path_buf()).unwrap();
    let mut thread=Thread::new(root.path().to_string_lossy().into_owned(),AgentKind::Lyra,None,None,None,false);
    let id=thread.id.clone();thread.push_user("fixture".into(),vec![]);
    let item_id=thread.next_item_id();
    let plain=Item::Assistant{id:item_id,ts:1,text:source.into(),printed_tool:None};
    thread.items.push(plain);
    let before=crate::relay::build_transcript(&thread.items);
    let handoff=render_handoff_context(&thread.items,None,"Lyra","Other");
    let annotated=Item::Assistant{id:item_id,ts:1,text:source.into(),printed_tool:Some(marker)};
    thread.items[1]=annotated.clone();
    assert_eq!(crate::relay::build_transcript(&thread.items),before);
    assert_eq!(render_handoff_context(&thread.items,None,"Lyra","Other"),handoff);
    store.threads.push(thread);store.save_thread(&id);
    ThreadStore::write_persist_snapshot(&mut store.take_persist_snapshot().unwrap()).unwrap();
    drop(store);
    let reloaded=ThreadStore::load_runtime(root.path().to_path_buf()).unwrap();
    let raw=reloaded.history_items(&id,&[item_id]).unwrap();assert_eq!(raw.len(),1);
    assert_eq!(serde_json::to_value(&raw[0]).unwrap(),serde_json::to_value(&annotated).unwrap());
    let Item::Assistant{text,printed_tool:Some(restored),..}=&raw[0]else{panic!("v2 marker missing after real SQLite reload")};
    assert_eq!(text,source);assert!(restored.matches_source(source));
}

#[test]
fn printed_tool_assistant_display_metadata_survives_sqlite_page_and_legacy_decode_without_context_change() {
    let root = tempfile::tempdir().unwrap();
    let source = "真实 A 已核实。😀\n接下来读取 B：\n[Called tool read with {\"path\":\"b.txt\"}]\n";
    let marker = PrintedToolPresentation::verified_suffix(source,true).unwrap();
    let mut store = ThreadStore::load_runtime(root.path().to_path_buf()).unwrap();
    let mut thread = Thread::new(root.path().to_string_lossy().into_owned(), AgentKind::Lyra, None, None, None, false);
    let id = thread.id.clone();
    thread.push_user("继续实际核实任务。".into(),vec![]);
    let item_id = thread.next_item_id();
    let plain = Item::Assistant { id:item_id, ts:1, text:source.into(), printed_tool:None };
    thread.items.push(plain.clone());
    let handoff_before = render_handoff_context(&thread.items,None,"Lyra","Other");
    let transcript_before = crate::relay::build_transcript(&thread.items);
    store.threads.push(thread);
    store.save_thread(&id);
    ThreadStore::write_persist_snapshot(&mut store.take_persist_snapshot().unwrap()).unwrap();

    let annotated = Item::Assistant { id:item_id, ts:1, text:source.into(), printed_tool:Some(marker.clone()) };
    let thread = store.get_mut(&id).unwrap();
    assert_eq!(thread.items.len(),2);
    thread.items[1] = annotated.clone();
    assert_eq!(render_handoff_context(&thread.items,None,"Lyra","Other"),handoff_before);
    assert_eq!(crate::relay::build_transcript(&thread.items),transcript_before);
    store.save_thread_from(&id,1);
    ThreadStore::write_persist_snapshot(&mut store.take_persist_snapshot().unwrap()).unwrap();

    let serialized = serde_json::to_value(&annotated).unwrap();
    assert_eq!(serialized["text"],source);
    assert!(serialized["printedTool"].is_object());
    // A legacy reader that knows only the existing assistant fields decodes
    // the same original row and ignores the optional presentation property.
    #[derive(Deserialize)]
    struct LegacyAssistant { id:u64, text:String, ts:i64 }
    let legacy:LegacyAssistant = serde_json::from_value(serialized.clone()).unwrap();
    assert_eq!((legacy.id,legacy.text.as_str(),legacy.ts),(item_id,source,1));
    let mut corrupt = serialized.clone();
    corrupt["printedTool"] = serde_json::json!({"version":99,"invalid":true});
    let decoded:Item = serde_json::from_value(corrupt).unwrap();
    assert!(serde_json::to_value(decoded).unwrap().get("printedTool").is_none());
    assert!(serde_json::to_value(&plain).unwrap().get("printedTool").is_none());

    drop(store);
    let reloaded = ThreadStore::load_runtime(root.path().to_path_buf()).unwrap();
    let page = reloaded.history_page(&id,None).unwrap().unwrap();
    let row = page.items.iter().find(|r|r["id"].as_u64() == Some(item_id)).unwrap();
    assert_eq!(row,&serialized);
    let raw = reloaded.history_items(&id,&[item_id]).unwrap();
    assert_eq!(raw.len(),1);
    assert_eq!(serde_json::to_value(&raw[0]).unwrap(),serialized);
    let Item::Assistant { text, printed_tool:Some(restored), .. } = &raw[0] else { panic!("display metadata missing after real SQLite reload") };
    assert!(restored.matches_source(text));
    assert_eq!(text,source);
}
