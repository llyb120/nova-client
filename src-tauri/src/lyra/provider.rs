//! OpenAI 兼容 provider：chat/completions 与 responses 两种协议的流式调用、
//! 消息互转、reasoning 参数、缓存优化注入（prompt_cache_key / service_tier /
//! prompt_cache_retention / 会话亲和头）。

use crate::http_stream::SseDecoder;
use crate::lyra::config::{Resolved, ResolvedModel};
use crate::lyra::prompt::{clamp_prompt_cache_key, clamp_tool_output_text};
use crate::lyra::tools::Tool;
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[path = "response_state.rs"]
mod response_state;
#[cfg(test)]
#[path = "response_state_tests.rs"]
mod response_state_tests;
#[cfg(test)]
#[path = "stream_recovery_tests.rs"]
mod stream_recovery_tests;

/// Optional integration hook for explicit session reset/close or cancellation between requests.
/// In-flight leases are invalidated too; history-prefix checks handle ordinary compaction.
pub(crate) fn reset_response_state(session_id: &str) {
    response_state::reset(Some(session_id));
    super::agy_acp_provider::reset(Some(session_id));
}

/// Read these from ResolvedModel.extra_options; never forward them to an upstream API.
/// supportsPreviousResponseId is a retired switch: ignored, but still stripped so old configs don't 400.
pub(super) fn client_only_option(key: &str) -> bool {
    matches!(
        key,
        "tokenizer" | "responsesContinuation" | "supportsPreviousResponseId" | "visualWireMode"
    )
}

fn native_transport_model(model: &ResolvedModel) -> ResolvedModel {
    let mut model = model.clone();
    model.extra_options.retain(|key, _| !client_only_option(key));
    model
}

#[derive(Debug)]
pub enum StreamEvent {
    /// 收到网络数据（包括 SSE 注释心跳），不代表已输出内容。
    Activity,
    /// 累计的服务商用量快照；中断时仍可记录已收到的部分。
    Usage(Value),
    /// Новый сетевой запрос во внутреннем повторе транспорта.
    RetryBoundary,
    /// 订阅端点可能把别名解析为真正发送的模型 ID。
    ActualModel(String),
    /// Authoritative context capacity reported by the actual native AGY CLI.
    ContextWindow(u64),
    /// A real ACK from a material-only prompt; not a reply or tool result.
    MaterialProgress { loaded:usize, total:usize },
    TextDelta(String),
    ThinkingDelta(String),
    /// 模型开始输出工具调用参数（早于 ToolCallDone），用于区分思考阶段与有效输出阶段。
    ToolCallStart,
    /// 工具参数已完整的解析通知，不触发执行；turn 只在本次模型输出结束后派发工具。
    ToolCallDone { id: String, name: String, arguments: Value },
}

#[derive(Debug, Default)]
pub struct StreamResult {
    pub content: Vec<Value>,
    pub usage: Value,
    pub stop_reason: String,
    pub error_message: Option<String>,
}

impl StreamResult {
    fn empty() -> Self {
        StreamResult {
            content: Vec::new(),
            usage: Value::Null,
            stop_reason: String::new(),
            error_message: None,
        }
    }
}

pub(crate) const REPETITIVE_OUTPUT_ERROR: &str = "检测到模型输出长段机械重复，已停止本轮；请切换模型或从异常输出前分叉后继续。";
// Require 8 KiB and at least 32 exact cycles; ordinary fences and short repeats should pass.
const REPETITION_WINDOW: usize = 8192;
const MAX_REPETITION_PERIOD: usize = REPETITION_WINDOW / 32;

#[derive(Default)]
struct RepetitionGuard {
    tail: Vec<u8>,
}

impl RepetitionGuard {
    fn push(&mut self, delta: &str) -> bool {
        for chunk in delta.as_bytes().chunks(REPETITION_WINDOW) {
            self.tail.extend_from_slice(chunk);
            if self.tail.len() < REPETITION_WINDOW { continue; }
            self.tail.drain(..self.tail.len() - REPETITION_WINDOW);
            // shortcut: exact loops up to 256 bytes only; extend if longer or near-repeated loops occur.
            if (1..=MAX_REPETITION_PERIOD).any(|period| self.tail[period..] == self.tail[..REPETITION_WINDOW - period]) {
                return true;
            }
        }
        false
    }
}

// PI Responses IDs contain call_id|item_id; other protocols forbid '|'.
// Use the entire ID to retain uniqueness, identically on calls and results.
fn replay_tool_id(id: &str) -> String {
    if !id.contains('|') {
        return id.to_string();
    }
    let normalized: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    if normalized.len() <= 40 {
        return normalized;
    }
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hash);
    format!("{}_{:016x}", &normalized[..23], hash.finish())
}

fn content_text_parts(content: &[Value]) -> String {
    content
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_result_text(message: &Value) -> String {
    let text = message
        .get("content")
        .and_then(Value::as_array)
        .map(|parts| content_text_parts(parts))
        .unwrap_or_default();
    clamp_tool_output_text(&text)
}

fn format_dims(metadata: &Value) -> Option<String> {
    let w = metadata.get("pixelWidth").and_then(Value::as_u64)?;
    let h = metadata.get("pixelHeight").and_then(Value::as_u64)?;
    Some(format!("{w}x{h}"))
}

fn is_zoom_crop(metadata: &Value) -> bool {
    metadata.get("region").is_some_and(|v| !v.is_null())
        || metadata.get("zoom").is_some_and(|v| !v.is_null())
        || metadata.get("crop").is_some_and(|v| !v.is_null())
        || metadata.get("cropped") == Some(&Value::Bool(true))
        || metadata
            .get("zoomNotice")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn zoom_crop_warning(metadata: &Value) -> Option<String> {
    if !is_zoom_crop(metadata) {
        return None;
    }
    if let Some(notice) = metadata
        .get("zoomNotice")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(notice.to_string());
    }
    let w = metadata.get("pixelWidth").and_then(Value::as_u64);
    let h = metadata.get("pixelHeight").and_then(Value::as_u64);
    match (w, h) {
        (Some(w), Some(h)) => Some(format!(
            "ZOOM CROP {w}x{h} — coordinates ONLY within 0..{w}, 0..{h} (NEVER use prior full-screen coordinates)"
        )),
        _ => Some("ZOOM CROP — coordinates ONLY within this cropped image (NEVER use prior full-screen coordinates)".into()),
    }
}

fn screenshot_caption(message: &Value, embeds: &[Embed]) -> String {
    let details = &message["details"];
    let mut zoom_warnings: Vec<String> = Vec::new();
    let images: Vec<Value> = detail_images(message).iter()
        .zip(embeds.iter().copied().chain(std::iter::repeat(Embed::Image)))
        .filter(|(_, embed)| *embed == Embed::Image)
        .map(|(image, _)| {
            if let Some(warn) = zoom_crop_warning(image) {
                if !zoom_warnings.contains(&warn) {
                    zoom_warnings.push(warn);
                }
            }
            let mut metadata = Map::new();
            for key in [
                "imageId",
                "x",
                "y",
                "monitorId",
                "pixelWidth",
                "pixelHeight",
                "frame",
                "region",
                "parentSnapshotId",
                "parentImageRect",
                "parentRect",
            ] {
                if let Some(value) = image.get(key).filter(|v| !v.is_null()) {
                    metadata.insert(key.into(), value.clone());
                }
            }
            Value::Object(metadata)
        }).collect();
    let call_id = message.get("toolCallId").and_then(Value::as_str).unwrap_or_default();
    let mut header = format!("Screenshots (call={call_id}");
    if let Some(snap) = details.get("snapshotId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        header.push_str(&format!(", snapshot={snap}"));
    }
    if let Some(space) = details.get("coordinateSpace").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        header.push_str(&format!(", {space}"));
    }
    header.push(')');
    let base = if images.is_empty() {
        format!("{header}. Direct image pixels; NEVER rescale.")
    } else {
        format!("{header}: {}. Direct image pixels; NEVER rescale.", Value::Array(images))
    };
    if zoom_warnings.is_empty() {
        base
    } else {
        format!("{base} {}", zoom_warnings.join(" | "))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Embed {
    /// Batch-evicted older frame-stream screenshot.
    Omit,
    /// Unchanged/duplicate frame reusing an already-embedded earlier image (no prefix mutation).
    UnchangedRef,
    /// Image file was missing/unreadable on disk; do not emit ghost UnchangedRef or misaligned caption.
    Missing,
    /// Historical slot stays 100% immutable text-only; active keyframes are delivered in trailing `EphemeralVisualWindow`.
    EphemeralTail,
    /// Actively embedded image.
    Image,
}

fn detail_images(message: &Value) -> &[Value] {
    message.pointer("/details/images").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Minimum distinct latest full screenshots preserved per (tool, frameStream) after a batch eviction
/// (used by inline bucketed history mode).
pub(super) const KEEP_FRAMES: usize = 2;
/// Latest distinct full screenshots preserved per active (tool, frameStream) inside the trailing
/// uncached `EphemeralVisualWindow` (`ephemeral_tail`). Keeping only the single latest frame per
/// active surface halves per-turn uncached vision prefill without touching historical KV prefixes.
pub(super) const EPHEMERAL_TAIL_KEEP_FRAMES: usize = 1;
/// Maximum number of tool turns an invalidated stream's keyframe remains in `ephemeral_tail`
/// (marked `[INVALIDATED SNAPSHOT — do not target directly]`) before being omitted completely.
const EPHEMERAL_TAIL_INVALIDATED_MAX_STALE_TURNS: usize = 2;
/// Batch eviction quantum: distinct frames accumulate up to `MAX_ACTIVE_FRAMES` (6) with zero
/// historical prefix mutation, then evict in batches of 4 to protect LLM Prompt KV Cache.
pub(super) const FRAME_EVICT_STEP: usize = 4;
pub(super) const MAX_ACTIVE_FRAMES: usize = KEEP_FRAMES + FRAME_EVICT_STEP;
/// Global hard ceiling on total active visual stream frames across all tabs/monitors in a single turn.
pub(super) const MAX_TOTAL_ACTIVE_FRAMES: usize = 10;

pub(super) fn frame_evict_count(distinct_count: usize) -> usize {
    if distinct_count <= MAX_ACTIVE_FRAMES {
        0
    } else {
        ((distinct_count - KEEP_FRAMES - 1) / FRAME_EVICT_STEP) * FRAME_EVICT_STEP
    }
}

/// Whether this model/request uses the Zero-Mutation `EphemeralVisualWindow` (`O1`):
/// historical visual `toolResult`s remain 100% immutable structured text forever, while `<=2` active
/// keyframes per surface (`<=10` total) are delivered in a trailing ephemeral window *after* cache breakpoints.
/// Automatically yields to `Bucketed` when stateful `openai-responses` `previous_response_id` (`store=true`) is active.
pub(super) fn is_ephemeral_visual_tail(model: &ResolvedModel) -> bool {
    if !model.supports_images {
        return false;
    }
    let stateful_responses = model.api == "openai-responses"
        && model.extra_options.get("responsesContinuation").and_then(Value::as_str) == Some("auto")
        && model.extra_options.get("store") == Some(&Value::Bool(true))
        && model.local_auth.is_none()
        && !model.extra_options.contains_key("previous_response_id");
    if stateful_responses {
        return false;
    }
    model
        .extra_options
        .get("visualWireMode")
        .and_then(Value::as_str)
        == Some("ephemeral_tail")
}

/// Canonical visual tool family for a `toolResult` message (`"chrome" | "jianlai" | "webview"`).
fn visual_tool_family(message: &Value) -> Option<&'static str> {
    if message["role"] != "toolResult" {
        return None;
    }
    let raw = message["toolName"].as_str()?;
    if crate::browser::tools::is_tool(raw) || raw == "chrome" {
        Some("chrome")
    } else if crate::jianlai_tools::is_tool(raw) || raw == "jianlai" {
        Some("jianlai")
    } else if raw == "webview" {
        Some("webview")
    } else {
        None
    }
}

/// Chrome/webview/剑来截图的 (toolName, frameStream)：流按工具隔离，缺少流标记或带 frame 的只读中间图不参与。
pub(super) fn frame_of<'a>(message: &'a Value, image: &'a Value) -> Option<(&'a str, &'a str)> {
    let tool = visual_tool_family(message)?;
    if image.get("frame").is_some() {
        return None;
    }
    Some((tool, image["frameStream"].as_str()?))
}

/// 分桶批淘汰 + 前向 `unchanged` 去重 + 多流全局 `MAX_TOTAL_ACTIVE_FRAMES` 上限：
/// - `unchanged=true` 或复用上一张活跃图路径时，保留历史旧图不动、新消息不重复嵌图（`UnchangedRef`），零前缀改写；
/// - 不同内容帧先累积到 `MAX_ACTIVE_FRAMES`（6 张）不改动前缀，超限时按 `FRAME_EVICT_STEP`（4 张）整批淘汰旧图；
/// - 多标签/多显示器并发超过 `MAX_TOTAL_ACTIVE_FRAMES`（10 张）时，按全局时间序淘汰最旧的非末帧（必要时淘汰最旧流）；
/// - 未分组图片（普通工具图片、局部截图、只读滚屏中间帧）始终留在原位。
pub(super) fn tool_image_embeds(messages: &[Value]) -> Vec<Vec<Embed>> {
    struct StreamEntry<'a> {
        mi: usize,
        ii: usize,
        path: &'a str,
    }
    let mut streams: HashMap<(&str, &str), Vec<StreamEntry<'_>>> = HashMap::new();
    let mut embeds: Vec<Vec<Embed>> = messages.iter().map(|m| vec![Embed::Image; detail_images(m).len()]).collect();
    for (mi, message) in messages.iter().enumerate() {
        for (ii, image) in detail_images(message).iter().enumerate() {
            let Some(frame) = frame_of(message, image) else { continue };
            let path = image["path"].as_str().unwrap_or_default();
            let marked_unchanged = image["unchanged"] == true;
            let entries = streams.entry(frame).or_default();
            let repeats_prior = !entries.is_empty()
                && (marked_unchanged || entries.last().is_some_and(|last| !path.is_empty() && last.path == path));
            if repeats_prior {
                embeds[mi][ii] = Embed::UnchangedRef;
            } else {
                entries.push(StreamEntry { mi, ii, path });
            }
        }
    }
    let mut active_stream_frames: Vec<(usize, usize, bool)> = Vec::new();
    for entries in streams.values() {
        let evict = frame_evict_count(entries.len());
        for entry in &entries[..evict] {
            embeds[entry.mi][entry.ii] = Embed::Omit;
        }
        let surviving = &entries[evict..];
        for (idx, entry) in surviving.iter().enumerate() {
            let is_latest_in_stream = idx + 1 == surviving.len();
            active_stream_frames.push((entry.mi, entry.ii, is_latest_in_stream));
        }
    }
    if active_stream_frames.len() > MAX_TOTAL_ACTIVE_FRAMES {
        active_stream_frames.sort_by_key(|&(mi, ii, _)| (mi, ii));
        let mut excess = active_stream_frames.len() - MAX_TOTAL_ACTIVE_FRAMES;
        // Pass 1: evict oldest non-latest frames across streams first so every active surface keeps >=1 frame.
        for &(mi, ii, is_latest) in &active_stream_frames {
            if excess == 0 {
                break;
            }
            if !is_latest {
                embeds[mi][ii] = Embed::Omit;
                excess -= 1;
            }
        }
        // Pass 2: if >10 distinct streams exist simultaneously, evict oldest streams to honor hard cap.
        for &(mi, ii, is_latest) in &active_stream_frames {
            if excess == 0 {
                break;
            }
            if is_latest && embeds[mi][ii] == Embed::Image {
                embeds[mi][ii] = Embed::Omit;
                excess -= 1;
            }
        }
    }
    embeds
}

/// Bounded in-memory LRU base64 cache for tool screenshot files, keyed by `(path, len, mtime_ns)`.
struct CachedImageB64 {
    mime: &'static str,
    b64: Arc<String>,
    bytes: usize,
}

#[derive(Default)]
struct ImageB64Cache {
    entries: std::collections::VecDeque<((std::path::PathBuf, u64, u128), CachedImageB64)>,
    total_bytes: usize,
}

const IMAGE_B64_CACHE_MAX_ENTRIES: usize = 32;
const IMAGE_B64_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

fn read_image_base64_cached(path: &str) -> Option<(&'static str, Arc<String>)> {
    static CACHE: OnceLock<Mutex<ImageB64Cache>> = OnceLock::new();
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = (std::path::PathBuf::from(path), meta.len(), mtime_ns);
    {
        let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cache.entries.iter().position(|(k, _)| *k == key) {
            let (k, item) = cache.entries.remove(pos).unwrap();
            let out = (item.mime, item.b64.clone());
            cache.entries.push_back((k, item));
            return Some(out);
        }
    }
    let data = std::fs::read(path).ok()?;
    let mime = crate::lyra::prompt::image_media_type(path).unwrap_or("image/png");
    let b64 = Arc::new(base64::engine::general_purpose::STANDARD.encode(data));
    let bytes = b64.len();
    if bytes <= IMAGE_B64_CACHE_MAX_BYTES / 2 {
        let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cache.entries.iter().position(|(k, _)| *k == key) {
            if let Some((_, old)) = cache.entries.remove(pos) {
                cache.total_bytes = cache.total_bytes.saturating_sub(old.bytes);
            }
        }
        while cache.entries.len() >= IMAGE_B64_CACHE_MAX_ENTRIES
            || cache.total_bytes + bytes > IMAGE_B64_CACHE_MAX_BYTES
        {
            let Some((_, evicted)) = cache.entries.pop_front() else { break };
            cache.total_bytes = cache.total_bytes.saturating_sub(evicted.bytes);
        }
        cache.total_bytes += bytes;
        cache.entries.push_back((key, CachedImageB64 { mime, b64: b64.clone(), bytes }));
    }
    Some((mime, b64))
}

/// 413 兜底时保留的带未分组图片的工具结果条数。
const RECENT_TOOL_IMAGES: usize = 3;

pub(crate) fn is_payload_too_large(error: &str) -> bool {
    use super::agy_acp_provider::{PROMPT_FRAME_LIMIT_ERROR, PROMPT_PAYLOAD_LIMIT_ERROR};
    if matches!(error, PROMPT_FRAME_LIMIT_ERROR | PROMPT_PAYLOAD_LIMIT_ERROR) {
        return true;
    }
    let message = error.to_lowercase();
    ["http 413", "payload too large", "request entity too large", "request_too_large"].iter().any(|f| message.contains(f))
}

/// Reconcile `tool_image_embeds` against actual disk availability so deleted screenshot files never
/// produce ghost `UnchangedRef` hints or caption-to-image index drift.
/// When `is_ephemeral_visual_tail(model)` (`O1`) is active, historical stream slots use deterministic,
/// history-invariant `EphemeralTail` / `UnchangedRef` / `Missing` markers (zero in-place eviction mutations!).
fn wire_image_embeds(messages: &[Value], model: &ResolvedModel) -> Vec<Vec<Embed>> {
    if is_ephemeral_visual_tail(model) {
        let mut embeds: Vec<Vec<Embed>> = messages
            .iter()
            .map(|m| vec![Embed::Image; detail_images(m).len()])
            .collect();
        let mut stream_has_prior: HashMap<(&str, &str), bool> = HashMap::new();
        for (mi, message) in messages.iter().enumerate() {
            for (ii, image) in detail_images(message).iter().enumerate() {
                let Some(frame) = frame_of(message, image) else {
                    // Loose non-stream images (`zoom` crops without `frameStream`, etc.) stay inline.
                    if let Some(p) = image["path"].as_str().filter(|s| !s.is_empty()) {
                        if !std::path::Path::new(p).is_file() {
                            embeds[mi][ii] = Embed::Missing;
                        }
                    }
                    continue;
                };
                let path = image["path"].as_str().filter(|s| !s.is_empty());
                let readable = path.is_some_and(|p| std::path::Path::new(p).is_file());
                let marked_unchanged = image["unchanged"] == true;
                let prior_ok = stream_has_prior.get(&frame) == Some(&true);
                if marked_unchanged && prior_ok {
                    embeds[mi][ii] = Embed::UnchangedRef;
                } else if readable {
                    embeds[mi][ii] = Embed::EphemeralTail;
                    stream_has_prior.insert(frame, true);
                } else if path.is_some() {
                    embeds[mi][ii] = Embed::Missing;
                } else {
                    embeds[mi][ii] = Embed::EphemeralTail;
                }
            }
        }
        return embeds;
    }

    let mut embeds = tool_image_embeds(messages);
    if !model.supports_images {
        return embeds;
    }
    let mut stream_loaded: HashMap<(&str, &str), bool> = HashMap::new();
    for (mi, message) in messages.iter().enumerate() {
        for (ii, image) in detail_images(message).iter().enumerate() {
            let path = image["path"].as_str().filter(|s| !s.is_empty());
            let frame = frame_of(message, image);
            match embeds[mi][ii] {
                Embed::Image => {
                    if let Some(p) = path {
                        let readable = std::path::Path::new(p).is_file();
                        if !readable {
                            embeds[mi][ii] = Embed::Missing;
                        }
                        if let Some(f) = frame {
                            stream_loaded.insert(f, readable);
                        }
                    } else if let Some(f) = frame {
                        stream_loaded.insert(f, true);
                    }
                }
                Embed::UnchangedRef => {
                    let prior_ok = frame.is_some_and(|f| stream_loaded.get(&f) == Some(&true));
                    if !prior_ok {
                        if let Some(p) = path {
                            if std::path::Path::new(p).is_file() {
                                embeds[mi][ii] = Embed::Image;
                                if let Some(f) = frame {
                                    stream_loaded.insert(f, true);
                                }
                            } else {
                                embeds[mi][ii] = Embed::Missing;
                            }
                        } else {
                            embeds[mi][ii] = Embed::Missing;
                        }
                    }
                }
                Embed::Omit | Embed::Missing | Embed::EphemeralTail => {}
            }
        }
    }
    embeds
}

/// Assigns each `toolResult` message a monotonic logical tool-turn index (`0..total_turns`).
/// Contiguous `toolResult` messages immediately following an `assistant` message with `>= 2`
/// `toolCall` blocks share one parallel batch index; consecutive `toolResult` messages without
/// a multi-call `assistant` header advance the turn counter individually.
fn assign_tool_turn_ids(messages: &[Value]) -> (Vec<Option<usize>>, usize) {
    let mut ids = vec![None; messages.len()];
    let mut next_turn = 0usize;
    let mut i = 0usize;
    while i < messages.len() {
        if messages[i]["role"] != "toolResult" {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < messages.len() && messages[i]["role"] == "toolResult" {
            i += 1;
        }
        let run_end = i;
        let is_parallel_assistant_batch = run_end - run_start > 1
            && run_start > 0
            && messages[run_start - 1]["role"] == "assistant"
            && messages[run_start - 1]["content"]
                .as_array()
                .is_some_and(|arr| {
                    arr.iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("toolCall"))
                        .count()
                        >= 2
                });
        if is_parallel_assistant_batch {
            for slot in &mut ids[run_start..run_end] {
                *slot = Some(next_turn);
            }
            next_turn += 1;
        } else {
            for slot in &mut ids[run_start..run_end] {
                *slot = Some(next_turn);
                next_turn += 1;
            }
        }
    }
    (ids, next_turn)
}

fn tool_result_text_contains_any(message: &Value, needles: &[&str]) -> bool {
    if let Some(s) = message.get("content").and_then(Value::as_str) {
        if needles.iter().any(|n| s.contains(n)) {
            return true;
        }
    }
    if let Some(arr) = message.get("content").and_then(Value::as_array) {
        for block in arr {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                if needles.iter().any(|n| t.contains(n)) {
                    return true;
                }
            }
        }
    }
    false
}

fn find_tool_call_args<'a>(messages: &'a [Value], result_mi: usize) -> Option<&'a Value> {
    let call_id = messages[result_mi]
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    for msg in messages[..result_mi].iter().rev() {
        if msg["role"] != "assistant" {
            continue;
        }
        if let Some(arr) = msg["content"].as_array() {
            for block in arr {
                if block.get("type").and_then(Value::as_str) == Some("toolCall")
                    && block.get("id").and_then(Value::as_str) == Some(call_id)
                {
                    return block.get("arguments");
                }
            }
        }
        break;
    }
    None
}

/// Returns `true` when `message` is a visual `toolResult` indicating the tool's prior snapshot was
/// invalidated (`observation_required`, explicit invalidation text, or `isError: true` on a
/// `view`/`activate` call).
fn is_snapshot_invalidating_tool_result(messages: &[Value], mi: usize) -> bool {
    let message = &messages[mi];
    if visual_tool_family(message).is_none() {
        return false;
    }
    if message.pointer("/details/errorCode").and_then(Value::as_str) == Some("observation_required")
        || message.pointer("/details/invalidationReason").and_then(Value::as_str).is_some()
    {
        return true;
    }
    if tool_result_text_contains_any(
        message,
        &["observation_required", "先前快照已失效", "快照在截图后被"],
    ) {
        return true;
    }
    let is_error = message.get("isError").and_then(Value::as_bool) == Some(true);
    if !is_error {
        return false;
    }
    let raw_tool = message["toolName"].as_str().unwrap_or_default();
    match raw_tool {
        "get_window_state" | "browser_view" => true,
        "cua_driver" => match find_tool_call_args(messages, mi) {
            Some(args) => matches!(
                args.get("tool").and_then(Value::as_str),
                Some("get_window_state" | "get_desktop_state" | "bring_to_front")
            ),
            None => true,
        },
        _ => false,
    }
}

/// Collect active visual stream keyframes (`<= EPHEMERAL_TAIL_KEEP_FRAMES` per `(tool, frameStream)`,
/// globally capped at `<= MAX_TOTAL_ACTIVE_FRAMES`) for the trailing `EphemeralVisualWindow` (`O1`).
///
/// Staleness & cross-tool suppression:
/// - Drops a `(tool, frameStream)` once a *different* visual tool family (`chrome` vs `jianlai` vs
///   `webview`) has produced a strictly newer image frame in a later tool turn.
/// - Tracks same-tool invalidations (`observation_required` or `isError: true` on `activate`/`view`)
///   strictly after a stream's latest frame: marks the frame `[INVALIDATED SNAPSHOT — do not target directly]`
///   while `<= 2` tool turns stale, and omits it completely once `> 2` tool turns stale.
/// - Tags any trailing keyframe whose `mi` is NOT in the immediately preceding `toolResult` batch with
///   an explicit `[HISTORICAL keyframe from earlier call — ...]` banner so models never mistake a
///   re-injected older image for a fresh screenshot after a failed or non-image call.
///
/// Returns `(header_caption, loaded_images)` entries in chronological order.
fn ephemeral_visual_window_items(messages: &[Value], model: &ResolvedModel) -> Vec<(String, Vec<Value>)> {
    if !is_ephemeral_visual_tail(model) {
        return Vec::new();
    }
    struct Cand<'a> {
        mi: usize,
        ii: usize,
        path: &'a str,
        last_seen_mi: usize,
        last_seen_turn: usize,
    }
    let (turn_ids, total_turns) = assign_tool_turn_ids(messages);
    let latest_batch_turn = messages
        .last()
        .is_some_and(|m| m["role"] == "toolResult")
        .then(|| total_turns.checked_sub(1))
        .flatten();

    let mut streams: HashMap<(&str, &str), Vec<Cand<'_>>> = HashMap::new();
    let mut latest_image_by_tool: HashMap<&str, (usize, usize)> = HashMap::new(); // tool -> (turn_id, mi)
    let mut latest_invalidation_by_tool: HashMap<&str, usize> = HashMap::new(); // tool -> mi
    let mut latest_mutation_no_image_by_tool: HashMap<&str, usize> = HashMap::new(); // tool -> mi

    for (mi, message) in messages.iter().enumerate() {
        let Some(turn_id) = turn_ids[mi] else { continue };
        let mut produced_valid_image = false;
        for (ii, image) in detail_images(message).iter().enumerate() {
            let Some(frame) = frame_of(message, image) else { continue };
            let marked_unchanged = image["unchanged"] == true;
            let path = image["path"].as_str().filter(|s| !s.is_empty());
            if marked_unchanged {
                if let Some(last) = streams.get_mut(&frame).and_then(|v| v.last_mut()) {
                    produced_valid_image = true;
                    latest_image_by_tool.insert(frame.0, (turn_id, mi));
                    last.last_seen_mi = mi;
                    last.last_seen_turn = turn_id;
                    continue;
                }
            }
            let Some(path) = path else { continue };
            if !std::path::Path::new(path).is_file() {
                continue;
            }
            produced_valid_image = true;
            latest_image_by_tool.insert(frame.0, (turn_id, mi));
            let entries = streams.entry(frame).or_default();
            let repeats_prior = entries.last().is_some_and(|last| last.path == path);
            if repeats_prior {
                if let Some(last) = entries.last_mut() {
                    last.last_seen_mi = mi;
                    last.last_seen_turn = turn_id;
                }
            } else {
                entries.push(Cand {
                    mi,
                    ii,
                    path,
                    last_seen_mi: mi,
                    last_seen_turn: turn_id,
                });
            }
        }
        if !produced_valid_image {
            if is_snapshot_invalidating_tool_result(messages, mi) {
                if let Some(tool) = visual_tool_family(message) {
                    latest_invalidation_by_tool.insert(tool, mi);
                }
            } else if message.get("isError").and_then(Value::as_bool) != Some(true)
                && message.pointer("/details/ok") != Some(&json!(false))
            {
                let raw_tool = message["toolName"].as_str().unwrap_or_default();
                if crate::jianlai_tools::is_cua(raw_tool)
                    && crate::jianlai_tools::is_mutating_cua(
                        raw_tool,
                        find_tool_call_args(messages, mi).unwrap_or(&Value::Null),
                    )
                {
                    if let Some(tool) = visual_tool_family(message) {
                        latest_mutation_no_image_by_tool.insert(tool, mi);
                    }
                }
            }
        }
    }

    struct Selected {
        mi: usize,
        ii: usize,
        is_latest: bool,
        invalidated: bool,
        confirmed_unchanged_in_latest_batch: bool,
    }

    // Keep `<= EPHEMERAL_TAIL_KEEP_FRAMES` (1) latest keyframe per active non-suppressed surface,
    // then enforce `MAX_TOTAL_ACTIVE_FRAMES` (10).
    let mut selected: Vec<Selected> = Vec::new();
    for (&(tool, _stream), entries) in &streams {
        let Some(newest) = entries.last() else { continue };
        // Rule (i): Suppress stale stream once a different visual tool produced a strictly newer
        // image frame in a later tool turn.
        let superseded_by_other_tool =
            latest_image_by_tool
                .iter()
                .any(|(&other_tool, &(other_turn, other_mi))| {
                    other_tool != tool
                        && other_turn > newest.last_seen_turn
                        && other_mi > newest.last_seen_mi
                });
        if superseded_by_other_tool {
            continue;
        }
        // Rule (ii): Check whether a strictly newer call to the same tool invalidated its snapshot.
        let invalidated = latest_invalidation_by_tool
            .get(tool)
            .is_some_and(|&inv_mi| inv_mi > newest.last_seen_mi);
        let stale_tool_turns = total_turns.saturating_sub(newest.last_seen_turn + 1);
        if invalidated && stale_tool_turns > EPHEMERAL_TAIL_INVALIDATED_MAX_STALE_TURNS {
            continue;
        }
        // Rule (iii): If a strictly newer mutating Cua action succeeded without returning a fresh
        // screenshot, omit the pre-action frame so the model never re-clicks a dismissed dialog.
        if latest_mutation_no_image_by_tool
            .get(tool)
            .is_some_and(|&mut_mi| mut_mi > newest.last_seen_mi)
        {
            continue;
        }
        let start = entries.len().saturating_sub(EPHEMERAL_TAIL_KEEP_FRAMES);
        let tail = &entries[start..];
        for (idx, c) in tail.iter().enumerate() {
            let confirmed_unchanged_in_latest_batch = !invalidated
                && c.last_seen_mi != c.mi
                && latest_batch_turn.is_some_and(|lt| c.last_seen_turn == lt);
            selected.push(Selected {
                mi: c.mi,
                ii: c.ii,
                is_latest: idx + 1 == tail.len(),
                invalidated,
                confirmed_unchanged_in_latest_batch,
            });
        }
    }
    if selected.is_empty() {
        return Vec::new();
    }
    selected.sort_by_key(|s| (s.mi, s.ii));
    if selected.len() > MAX_TOTAL_ACTIVE_FRAMES {
        let mut excess = selected.len() - MAX_TOTAL_ACTIVE_FRAMES;
        let mut drop_flags = vec![false; selected.len()];
        for (k, s) in selected.iter().enumerate() {
            if excess == 0 {
                break;
            }
            if !s.is_latest {
                drop_flags[k] = true;
                excess -= 1;
            }
        }
        for (k, s) in selected.iter().enumerate() {
            if excess == 0 {
                break;
            }
            if s.is_latest && !drop_flags[k] {
                drop_flags[k] = true;
                excess -= 1;
            }
        }
        let mut kept = Vec::with_capacity(MAX_TOTAL_ACTIVE_FRAMES);
        for (item, dropped) in selected.into_iter().zip(drop_flags) {
            if !dropped {
                kept.push(item);
            }
        }
        selected = kept;
    }

    let mut by_msg: std::collections::BTreeMap<usize, (Vec<usize>, bool, bool)> =
        std::collections::BTreeMap::new();
    for s in selected {
        let entry = by_msg.entry(s.mi).or_insert_with(|| (Vec::new(), false, true));
        entry.0.push(s.ii);
        entry.1 |= s.invalidated;
        entry.2 &= s.confirmed_unchanged_in_latest_batch;
    }

    let mut out = Vec::with_capacity(by_msg.len());
    for (mi, (active_iis, invalidated, confirmed_unchanged_in_latest_batch)) in by_msg {
        let message = &messages[mi];
        let imgs = detail_images(message);
        let mut mask = vec![Embed::Omit; imgs.len()];
        for &ii in &active_iis {
            if ii < mask.len() {
                mask[ii] = Embed::Image;
            }
        }
        let snapshot = message.pointer("/details/snapshotId").and_then(Value::as_str);
        let mut loaded = Vec::new();
        for &ii in &active_iis {
            if let Some(meta) = imgs.get(ii) {
                if let Some(path) = meta["path"].as_str() {
                    if let Some((mime, b64)) = read_image_base64_cached(path) {
                        loaded.push(json!({
                            "type": "image",
                            "mimeType": mime,
                            "data": b64.as_str(),
                            "caption": format_image_caption(Some(meta), snapshot, path),
                        }));
                    }
                }
            }
        }
        if !loaded.is_empty() {
            let base_header = screenshot_caption(message, &mask);
            let in_latest_batch = latest_batch_turn.is_some() && turn_ids[mi] == latest_batch_turn;
            let mut prefixes: Vec<&'static str> = Vec::with_capacity(2);
            if invalidated {
                prefixes.push("[INVALIDATED SNAPSHOT — do not target directly]");
            }
            if !in_latest_batch {
                if confirmed_unchanged_in_latest_batch {
                    prefixes.push("[HISTORICAL keyframe from earlier call — latest tool call confirmed screen unchanged]");
                } else {
                    prefixes.push("[HISTORICAL keyframe from earlier call — latest tool call returned no new image]");
                }
            }
            let header = if prefixes.is_empty() {
                base_header
            } else {
                format!("{} {base_header}", prefixes.join(" "))
            };
            out.push((header, loaded));
        }
    }
    out
}

/// 413 后改写上下文时使用（二阶段降级）：
/// - Stage 1：未分组图片只留最近 RECENT_TOOL_IMAGES 条带图工具结果，更早的换成路径说明；
/// - Stage 2：若无未分组旧图可省，则将各 `(tool, frameStream)` 活跃截图流按最旧优先削减至仅保留最新 1 帧，
///   彻底避免 `MAX_ACTIVE_FRAMES=6` 多流并存触发 HTTP 413 时兜底返回 `None`。
pub(crate) fn drop_old_tool_images(messages: &[Value]) -> Option<Vec<Value>> {
    let loose = |m: &Value, i: &Value| frame_of(m, i).is_none() && i["path"].is_string();
    let has_images = |m: &Value| m["role"] == "toolResult"
        && (m["content"].as_array().is_some_and(|parts| parts.iter().any(|p| p["type"] == "image"))
            || detail_images(m).iter().any(|i| loose(m, i))
            || m.pointer("/details/imagePath").and_then(Value::as_str).is_some());
    let old: Vec<usize> = messages.iter().enumerate().rev().filter(|(_, m)| has_images(m))
        .skip(RECENT_TOOL_IMAGES).map(|(i, _)| i).collect();
    if !old.is_empty() {
        let mut out = messages.to_vec();
        for i in old {
            let message = &out[i];
            let mut paths: Vec<String> = detail_images(message).iter().filter(|i| loose(message, i))
                .map(|i| format!("imageId={} path={}", i["imageId"], i["path"].as_str().unwrap_or_default())).collect();
            paths.extend(message.pointer("/details/imagePath").and_then(Value::as_str).map(|p| format!("path={p}")));
            let keep: Vec<bool> = detail_images(message).iter().map(|i| !loose(message, i)).collect();
            let message = &mut out[i];
            if let Some(images) = message.pointer_mut("/details/images").and_then(Value::as_array_mut) {
                for (image, keep) in images.iter_mut().zip(keep) {
                    if !keep { image.as_object_mut().map(|o| o.remove("path")); }
                }
            }
            message.pointer_mut("/details").and_then(Value::as_object_mut).map(|d| d.remove("imagePath"));
            let note = if paths.is_empty() {
                "[Earlier image omitted from context because the request was too large; rerun the tool if you need to see it again.]".to_string()
            } else {
                format!("[Earlier screenshot omitted from context because the request was too large: {}. Use read on the path if you need to look again; its imageId is stale, take a fresh screenshot before acting on coordinates.]", paths.join("; "))
            };
            if !message["content"].is_array() { message["content"] = json!([]); }
            let parts = message["content"].as_array_mut().unwrap();
            parts.retain(|p| p["type"] != "image");
            parts.push(json!({"type":"text","text":note}));
        }
        return Some(out);
    }

    // Stage 2: Trim active frame-stream screenshots down to the single latest active frame per stream.
    let embeds = tool_image_embeds(messages);
    let mut active_by_stream: HashMap<(&str, &str), Vec<(usize, usize)>> = HashMap::new();
    for (mi, message) in messages.iter().enumerate() {
        for (ii, image) in detail_images(message).iter().enumerate() {
            if embeds[mi][ii] != Embed::Image || !image["path"].is_string() {
                continue;
            }
            if let Some(frame) = frame_of(message, image) {
                active_by_stream.entry(frame).or_default().push((mi, ii));
            }
        }
    }
    let mut to_drop: HashMap<usize, Vec<usize>> = HashMap::new();
    for positions in active_by_stream.values() {
        if positions.len() > 1 {
            for &(mi, ii) in &positions[..positions.len() - 1] {
                to_drop.entry(mi).or_default().push(ii);
            }
        }
    }
    if to_drop.is_empty() {
        return None;
    }
    let mut out = messages.to_vec();
    for (mi, indices) in to_drop {
        let mut paths = Vec::new();
        for &ii in &indices {
            if let Some(img) = detail_images(&out[mi]).get(ii) {
                let id = img.get("imageId").and_then(Value::as_str).unwrap_or_default();
                let path = img.get("path").and_then(Value::as_str).unwrap_or_default();
                if !id.is_empty() {
                    paths.push(format!("imageId={id} path={path}"));
                } else {
                    paths.push(format!("path={path}"));
                }
            }
        }
        if let Some(images) = out[mi].pointer_mut("/details/images").and_then(Value::as_array_mut) {
            for &ii in &indices {
                if let Some(obj) = images.get_mut(ii).and_then(Value::as_object_mut) {
                    obj.remove("path");
                }
            }
        }
        let note = format!(
            "[Earlier screenshot omitted from context because the request was too large: {}. Use read on the path if you need to look again; its imageId is stale, take a fresh screenshot before acting on coordinates.]",
            paths.join("; ")
        );
        if !out[mi]["content"].is_array() {
            out[mi]["content"] = json!([]);
        }
        out[mi]["content"].as_array_mut().unwrap().push(json!({"type":"text","text":note}));
    }
    Some(out)
}

/// 工具结果文本与要内嵌的图片；分桶淘汰的旧图与未变化复用帧按紧凑单行标注。
fn tool_result_parts(message: &Value, model: &ResolvedModel, embeds: &[Embed]) -> (String, Vec<Value>) {
    let mut text = tool_result_text(message);
    if !model.supports_images && (message["content"].as_array().is_some_and(|parts|
        parts.iter().any(|part| matches!(part["type"].as_str(), Some("image" | "image_url"))))
        || !detail_images(message).is_empty()
        || message.pointer("/details/imagePath").is_some_and(Value::is_string)) {
        text.push_str("\n\n[历史图片已省略：当前模型不支持图片输入]");
    }
    if model.supports_images {
        let omitted: Vec<String> = detail_images(message).iter().zip(embeds)
            .filter(|(_, e)| **e == Embed::Omit)
            .filter_map(|(image, _)| image["path"].as_str().map(|path| {
                match image.get("imageId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(id) => format!("imageId={id} path={path}"),
                    None => format!("path={path}"),
                }
            }))
            .collect();
        if !omitted.is_empty() {
            text.push_str(&format!("\n\n[Earlier screenshot omitted: {}; stale, act only on the latest screenshot.]", omitted.join("; ")));
        }
        let unchanged: Vec<String> = detail_images(message).iter().zip(embeds)
            .filter(|(_, e)| **e == Embed::UnchangedRef)
            .map(|(image, _)| {
                match image.get("imageId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(id) => format!("imageId={id}"),
                    None => "same frame".into(),
                }
            })
            .collect();
        if !unchanged.is_empty() {
            text.push_str(&format!("\n\n[Screenshot unchanged, same pixels as previous image ({}); act with latest snapshotId.]", unchanged.join(", ")));
        }
        let missing: Vec<String> = detail_images(message).iter().zip(embeds)
            .filter(|(_, e)| **e == Embed::Missing)
            .map(|(image, _)| {
                match image.get("path").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(path) => format!("path={path}"),
                    None => "unavailable".into(),
                }
            })
            .collect();
        if !missing.is_empty() {
            text.push_str(&format!("\n\n[Earlier screenshot file unavailable on disk ({}); take a fresh screenshot before acting on coordinates.]", missing.join("; ")));
        }
        let deferred: Vec<String> = detail_images(message)
            .iter()
            .zip(embeds)
            .filter(|(_, e)| **e == Embed::EphemeralTail)
            .map(|(image, _)| {
                match image.get("imageId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(id) => format!("imageId={id}"),
                    None => "frame".into(),
                }
            })
            .collect();
        if !deferred.is_empty() {
            let snap = message
                .pointer("/details/snapshotId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if snap.is_empty() {
                text.push_str(&format!(
                    "\n\n[Visual frame recorded ({}); active keyframes delivered in trailing visual window.]",
                    deferred.join(", ")
                ));
            } else {
                text.push_str(&format!(
                    "\n\n[Visual frame recorded (snapshot={snap}, {}); active keyframes delivered in trailing visual window.]",
                    deferred.join(", ")
                ));
            }
        }
    }
    (text, tool_result_images(message, model, embeds))
}

fn format_image_caption(metadata: Option<&Value>, snapshot: Option<&str>, path: &str) -> String {
    let mut parts = Vec::new();
    let frame = metadata.and_then(|m| m.get("frame")).filter(|v| !v.is_null());
    if let Some(frame) = frame {
        parts.push(format!("READ-ONLY scroll frame={frame}"));
    } else if let Some(id) = metadata
        .and_then(|m| m.get("imageId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("imageId={id}"));
    } else {
        let name = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path);
        parts.push(format!("file={name}"));
    }
    if let Some(dims) = metadata.and_then(format_dims) {
        parts.push(dims);
    }
    if let Some(snap) = snapshot.filter(|s| !s.is_empty()) {
        parts.push(format!("snapshot={snap}"));
    }
    if let Some(mon) = metadata.and_then(|m| m.get("monitorId")).filter(|v| !v.is_null()) {
        parts.push(format!("monitor={mon}"));
    }
    let suffix = if frame.is_some() {
        " (read-only, do not target)".to_string()
    } else if let Some(warn) = metadata.and_then(zoom_crop_warning) {
        format!(" [{warn}]")
    } else {
        String::new()
    };
    format!("{}{suffix}", parts.join(" "))
}

fn tool_result_images(message: &Value, model: &ResolvedModel, embeds: &[Embed]) -> Vec<Value> {
    if !model.supports_images {
        return Vec::new();
    }
    let mut images: Vec<Value> = message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("image"))
        .cloned()
        .collect();
    let snapshot = message.pointer("/details/snapshotId").and_then(Value::as_str);
    let file = |path: &str, caption: String| -> Option<Value> {
        let (mime, b64) = read_image_base64_cached(path)?;
        Some(json!({
            "type": "image",
            "mimeType": mime,
            "data": b64.as_str(),
            "caption": caption,
        }))
    };
    let plans = embeds.iter().copied().chain(std::iter::repeat(Embed::Image));
    for (metadata, embed) in detail_images(message).iter().zip(plans) {
        let Some(path) = metadata["path"].as_str().filter(|_| embed == Embed::Image) else { continue };
        images.extend(file(path, format_image_caption(Some(metadata), snapshot, path)));
    }
    if let Some(path) = message.pointer("/details/imagePath").and_then(Value::as_str) {
        images.extend(file(path, format_image_caption(None, snapshot, path)));
    }
    images
}
// ---------- chat/completions ----------

// String-only tool outputs (Completions, CodeBuddy, Responses) keep the
// snapshot in the same call. Do not synthesize an extra user turn.
fn with_skill_references(mut text: String, message: &Value) -> String {
    for reference in super::builtin_skill::references(message) {
        text.push_str("\n\n");
        text.push_str(reference);
    }
    text
}

fn completions_messages(
    system_prompt: &str,
    messages: &[Value],
    model: &ResolvedModel,
) -> Vec<Value> {
    let mut attachment_budget = super::attachments::REQUEST_BYTES;
    let mut out = vec![json!({ "role": "system", "content": system_prompt })];
    // Merge screenshots from parallel tool results into a single `user` message (avoid consecutive user turns).
    let mut screenshot_parts: Vec<Value> = Vec::new();
    let flush_screenshots = |out: &mut Vec<Value>, parts: &mut Vec<Value>| {
        if !parts.is_empty() {
            out.push(json!({ "role": "user", "content": std::mem::take(parts) }));
        }
    };
    let embeds = wire_image_embeds(messages, model);
    for (index, message) in messages.iter().enumerate() {
        // 截图是额外的 user 消息，不能打断同一轮连续的 tool 回复。
        if message.get("role").and_then(Value::as_str) != Some("toolResult") {
            flush_screenshots(&mut out, &mut screenshot_parts);
        }
        match message.get("role").and_then(Value::as_str) {
            Some("user") => {
                let mut parts = Vec::new();
                if let Some(content) = message.get("content") {
                    if let Some(text) = content.as_str() {
                        parts.push(json!({ "type": "text", "text": text }));
                    } else if let Some(blocks) = content.as_array() {
                        for block in blocks {
                            match block.get("type").and_then(Value::as_str) {
                                Some("text") => parts.push(super::attachments::text_or_native(block, model, &mut attachment_budget, "openai-completions")),
                                Some("image") if model.supports_images => parts.push(json!({
                                    "type": "image_url",
                                    "image_url": { "url": format!("data:{};base64,{}",
                                        block.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                        block.get("data").and_then(Value::as_str).unwrap_or_default()) }
                                })),
                                Some("image") | Some("image_url") => parts.push(json!({
                                    "type": "text",
                                    "text": "[历史图片已省略：当前模型不支持图片输入]"
                                })),
                                _ => {}
                            }
                        }
                    }
                }
                out.push(json!({ "role": "user", "content": parts }));
            }
            Some("assistant") => {
                let content = message
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let text = content_text_parts(&content);
                let tool_calls: Vec<Value> = content
                    .iter()
                    .filter(|part| part.get("type").and_then(Value::as_str) == Some("toolCall"))
                    .map(|part| {
                        json!({
                            "id": replay_tool_id(part.get("id").and_then(Value::as_str).unwrap_or_default()),
                            "type": "function",
                            "function": {
                                "name": part.get("name").and_then(Value::as_str).unwrap_or_default(),
                                "arguments": serde_json::to_string(
                                    part.get("arguments").unwrap_or(&Value::Object(Map::new()))
                                ).unwrap_or_else(|_| "{}".into()),
                            }
                        })
                    })
                    .collect();
                // 思考字段不能替代正文或工具调用；中断后可能只留下思考块。
                if tool_calls.is_empty() && text.trim_start().is_empty() {
                    continue;
                }
                let mut item = Map::new();
                item.insert("role".into(), json!("assistant"));
                item.insert(
                    "content".into(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        json!(text)
                    },
                );
                let same_model = message["api"] == model.api && message["provider"] == model.provider
                    && message["model"] == model.id;
                // 任意 OpenAI 兼容端点原样返回的 reasoning_details（如 MiniMax / OpenRouter / 中转）
                // 都按同模型原样回传，避免多轮工具调用丢失思维链。
                let details: Vec<Value> = if same_model {
                    content.iter().filter_map(|b| b["reasoningDetails"].as_array())
                        .flatten().cloned().collect()
                } else { Vec::new() };
                if !details.is_empty() {
                    item.insert("reasoning_details".into(), json!(details));
                }
                if model.requires_reasoning_content && details.is_empty() {
                    let thinking: String = content
                        .iter()
                        .filter(|part| part.get("type").and_then(Value::as_str) == Some("thinking"))
                        .filter_map(|part| part.get("thinking").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .concat();
                    // 带 tool_calls 的历史必须显式回传 reasoning_content；异源或来源未知时
                    // 保留空字段，不能把其他模型的思考当作当前模型的推理轨迹。
                    if !thinking.is_empty() || !tool_calls.is_empty() {
                        item.insert("reasoning_content".into(), json!(if same_model { thinking } else { String::new() }));
                    }
                }
                if model.thinking_format.as_deref() == Some("volcengine") && same_model {
                    let encrypted: String = content.iter().filter_map(|b| b["encryptedContent"].as_str()).collect();
                    if !encrypted.is_empty() { item.insert("encrypted_content".into(), json!(encrypted)); }
                }
                if !tool_calls.is_empty() {
                    item.insert("tool_calls".into(), Value::Array(tool_calls));
                }
                out.push(Value::Object(item));
            }
            Some("toolResult") => {
                let (text, images) = tool_result_parts(message, model, &embeds[index]);
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": replay_tool_id(message.get("toolCallId").and_then(Value::as_str).unwrap_or_default()),
                    "content": with_skill_references(text, message),
                }));
                if !images.is_empty() {
                    let header = screenshot_caption(message, &embeds[index]);
                    if images.len() == 1 {
                        let image = &images[0];
                        let caption = match image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            Some(c) => format!("{header}\n{c}"),
                            None => header,
                        };
                        screenshot_parts.push(json!({ "type": "text", "text": caption }));
                        screenshot_parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{};base64,{}",
                                image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                image.get("data").and_then(Value::as_str).unwrap_or_default()) }
                        }));
                    } else {
                        screenshot_parts.push(json!({ "type": "text", "text": header }));
                        for image in images {
                            if let Some(c) = image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                screenshot_parts.push(json!({ "type": "text", "text": c }));
                            }
                            screenshot_parts.push(json!({
                                "type": "image_url",
                                "image_url": { "url": format!("data:{};base64,{}",
                                    image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                    image.get("data").and_then(Value::as_str).unwrap_or_default()) }
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    flush_screenshots(&mut out, &mut screenshot_parts);
    let tail_items = ephemeral_visual_window_items(messages, model);
    if !tail_items.is_empty() {
        let mut tail_parts = Vec::new();
        for (header, images) in tail_items {
            if images.len() == 1 {
                let image = &images[0];
                let caption = match image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(c) => format!("{header}\n{c}"),
                    None => header,
                };
                tail_parts.push(json!({ "type": "text", "text": caption }));
                tail_parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{};base64,{}",
                        image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                        image.get("data").and_then(Value::as_str).unwrap_or_default()) }
                }));
            } else {
                tail_parts.push(json!({ "type": "text", "text": header }));
                for image in images {
                    if let Some(c) = image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        tail_parts.push(json!({ "type": "text", "text": c }));
                    }
                    tail_parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{};base64,{}",
                            image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                            image.get("data").and_then(Value::as_str).unwrap_or_default()) }
                    }));
                }
            }
        }
        if out.last().and_then(|m| m["role"].as_str()) == Some("user") {
            let last_msg = out.last_mut().unwrap();
            if let Some(text) = last_msg["content"].as_str().map(str::to_string) {
                last_msg["content"] = json!([{ "type": "text", "text": text }]);
            }
            if let Some(content) = last_msg["content"].as_array_mut() {
                content.append(&mut tail_parts);
            }
        } else {
            out.push(json!({ "role": "user", "content": tail_parts }));
        }
    }
    out
}

fn apply_reasoning_completions(body: &mut Value, model: &ResolvedModel, level: Option<&str>) {
    if !model.reasoning {
        return;
    }
    let level = level.filter(|l| !matches!(*l, "off" | "none") || model.supports_thinking_toggle);
    let enabled = !matches!(level, Some("off" | "none"));
    match model.thinking_format.as_deref() {
        Some("deepseek" | "zai" | "moonshot" | "minimax" | "volcengine") => {
            if model.supports_thinking_toggle || model.thinking_format.as_deref() == Some("minimax") {
                let kind = if !enabled { "disabled" } else if model.thinking_format.as_deref() == Some("minimax") { "adaptive" } else { "enabled" };
                // 保留 thinking.keep / clear_thinking 等私有配置；显式档位才覆盖手写开关。
                if level.is_some() || body.pointer("/thinking/type").is_none() {
                    body["thinking"]["type"] = json!(kind);
                }
            }
        }
        // thinking_format 由用户在 options 显式指定，代表中转站接受的风格：
        // kimi → 只发 reasoning_effort；qwen → enable_thinking 且中转普遍同时收 effort，
        // 端点只认 thinking_budget 时配 supportsReasoningEffort: false 关掉。
        Some("qwen") => {
            if model.supports_thinking_toggle && (level.is_some() || body.get("enable_thinking").is_none()) {
                body["enable_thinking"] = json!(enabled);
            }
        }
        Some("openrouter") => {
            if level.is_some() || body.get("reasoning").is_none() {
                body["reasoning"]["enabled"] = json!(enabled);
            }
            if enabled && model.supports_reasoning_effort && body.pointer("/reasoning/max_tokens").is_none() {
                if let Some(level) = level { body["reasoning"]["effort"] = json!(level); }
            } else if !enabled {
                if let Some(reasoning) = body["reasoning"].as_object_mut() { reasoning.remove("effort"); reasoning.remove("max_tokens"); }
            }
        }
        _ => {}
    }
    if model.thinking_format.as_deref() != Some("openrouter") && model.supports_reasoning_effort {
        // 设了 thinking 方言的模型用各自的开关关（thinking.type / enable_thinking）；**没设方言的
        // 转发站**（如 OpenDesign）只有 OpenAI 的 `reasoning_effort` 能用，而它只认 `none` 不认
        // `off` —— 不换名的话“关思考”就等于什么都没发，模型会照样想。
        let plain = model.thinking_format.is_none();
        let effort = level.map(|level| if level == "off" && plain { "none" } else { level });
        if let Some(level) = effort.filter(|l| enabled || *l == "none") {
            body["reasoning_effort"] = json!(level);
        }
    }    // CommandCode's OpenAI-compatible gateway accepts `off` (rejects `none`) and does not
    // disable DeepSeek via its native thinking.type alone. Keep native providers unchanged.
    if !enabled && (model.command_code || reqwest::Url::parse(&model.base_url).ok()
        .is_some_and(|url| url.host_str() == Some("api.commandcode.ai"))) {
        body["reasoning_effort"] = json!("off");
    }
    // 与 thinking_format 无关：显式配置即下发 thinking.clear_thinking（Some(false) =
    // GLM Preserved Thinking）。已有 thinking 对象时合并，没有则新建。
    if let Some(clear) = model.clear_thinking.filter(|_| enabled) {
        if let Some(object) = body.as_object_mut() {
            let thinking = object
                .entry("thinking")
                .or_insert_with(|| json!({}))
                .as_object_mut();
            if let Some(thinking) = thinking {
                thinking.insert("clear_thinking".into(), json!(clear));
            }
        }
    }
}

/// The character heuristic can undercount code/JSON; budget the output cap conservatively.
const UNKNOWN_TOKENIZER_MARGIN: f64 = 1.25;

fn request_input_budget(value: &Value) -> u64 {
    // Count serialized wire content (including schemas/JSON escaping).
    let counter = super::tokens::TokenCounter;
    use super::tokens::IMAGE_TOKENS;
    fn remove_transport_payloads(value: &mut Value) -> u64 {
        match value {
            Value::Array(items) => items.iter_mut().map(remove_transport_payloads).sum(),
            Value::Object(fields) => {
                match fields.get("type").and_then(Value::as_str) {
                    Some("image" | "image_url" | "input_image") => {
                        for key in ["source", "image_url", "data"] { fields.remove(key); }
                        // Vision costs depend on resolution/tiling, not base64 bytes.
                        return IMAGE_TOKENS;
                    }
                    Some("input_file" | "file" | "document" | "input_audio" | "video_url") => {
                        for key in ["file_data", "file", "source", "input_audio", "video_url"] { fields.remove(key); }
                        // shortcut: decoded media cost is provider-dependent; never tokenize base64.
                        return IMAGE_TOKENS;
                    }
                    // Opaque replay bytes are not tokenizer text; readable reasoning is still counted.
                    // shortcut: hidden reasoning cost is unknown, use provider-native token counting when available.
                    Some("reasoning") => { fields.remove("encrypted_content"); }
                    Some("thinking") => { fields.remove("signature"); }
                    Some("redacted_thinking") => { fields.remove("data"); }
                    _ => {}
                }
                fields.values_mut().map(remove_transport_payloads).sum()
            }
            _ => 0,
        }
    }
    // Count top-level fields and array items separately so the whole body is never cloned at once.
    let pieces: Vec<&Value> = match value {
        // A bare content block (has "type") stays whole so image payloads are still recognized.
        Value::Object(fields) if !fields.contains_key("type") => fields.values()
            .flat_map(|v| match v { Value::Array(items) => items.iter().collect(), v => vec![v] }).collect(),
        v => vec![v],
    };
    let raw: u64 = pieces.into_iter().map(|piece| {
        let mut piece = piece.clone();
        let images = remove_transport_payloads(&mut piece);
        counter.count_json(&piece).saturating_add(images)
    }).sum();
    (raw as f64 * UNKNOWN_TOKENIZER_MARGIN).ceil() as u64
}

fn budget_output_tokens(body: &mut Value, model: &ResolvedModel, field: &str) {
    // 自定义请求参数可以缩小预算，但不能绕过已解析的模型上限。窗口为 0 仅表示未知。
    let requested = body[field].as_u64().unwrap_or(model.max_output_tokens).min(model.max_output_tokens);
    let available = if model.context_window == 0 { u64::MAX } else {
        model.context_window.saturating_sub(request_input_budget(body)).saturating_sub(8192)
    };
    body[field] = json!(requested.min(available).max(16));
}

fn ensure_output_budget(body: &Value, model: &ResolvedModel, field: &str) -> Result<(), String> {
    let requested = model.extra_options.get(field).and_then(Value::as_u64)
        .unwrap_or(model.max_output_tokens).min(model.max_output_tokens);
    // 尊重显式的小输出上限，只拦截被上下文挤占的预算；订阅端点可能不发送此字段。
    if let Some(available) = body[field].as_u64().filter(|n| *n < requested.clamp(16, 1024)) {
        return Err(format!("context_length_exceeded: 上下文挤占输出预算（仅剩 {available} tokens），需先释放上下文"));
    }
    Ok(())
}

/// 只调整恢复请求的副本，不改用户配置或成功工具往返后的思考档位。
pub(super) fn output_recovery_model(resolved: &Resolved) -> Option<Resolved> {
    let model = &resolved.model;
    if !model.reasoning || matches!(resolved.thinking_level.as_deref(), Some("off" | "none")) { return None; }
    let native_toggle = model.api == "anthropic-messages" || matches!(model.thinking_format.as_deref(),
        Some("deepseek" | "zai" | "moonshot" | "minimax" | "volcengine" | "qwen" | "openrouter"));
    let level = if model.supports_thinking_toggle && native_toggle {
        "off"
    } else if model.supports_reasoning_effort || model.api == "openai-responses"
        || (model.api == "anthropic-messages" && model.thinking_format.as_deref() != Some("minimax")) {
        if matches!(resolved.thinking_level.as_deref(), Some("low" | "minimal")) { return None; }
        "low"
    } else { return None; };
    Some(with_reduced_thinking(resolved, level))
}

pub(super) fn with_reduced_thinking(resolved: &Resolved, level: &str) -> Resolved {
    debug_assert!(matches!(level, "off" | "low"));
    let mut recovery = resolved.clone();
    recovery.thinking_level = Some(level.into());
    let options = &mut recovery.model.extra_options;
    if level == "off" {
        options.remove("reasoning_effort");
        options.remove("thinking_budget");
    } else {
        if options.contains_key("reasoning_effort") {
            options.insert("reasoning_effort".into(), json!("low"));
        }
        if let Some(n) = options.get("thinking_budget").and_then(Value::as_u64) {
            options.insert("thinking_budget".into(), json!(n.min(1024)));
        }
    }
    // 手写 budget/effort 也不能盖过恢复档位，其它厂商选项原样保留。
    for key in ["thinking", "reasoning", "output_config"] {
        if let Some(fields) = options.get_mut(key).and_then(Value::as_object_mut) {
            if level == "off" { fields.remove("effort"); }
            else {
                if fields.contains_key("effort") { fields.insert("effort".into(), json!("low")); }
                for budget in ["budget_tokens", "max_tokens"] {
                    if let Some(n) = fields.get(budget).and_then(Value::as_u64) {
                        fields.insert(budget.into(), json!(n.min(1024)));
                    }
                }
            }
        }
    }
    recovery
}

pub(super) fn completions_body(
    model: &ResolvedModel,
    system_prompt: &str,
    messages: &[Value],
    tools: &[Tool],
    level: Option<&str>,
    session_id: Option<&str>,
) -> Value {
    let tool_defs: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                    // Preserve optional arguments through gateways that convert to Responses.
                    "strict": false,
                }
            })
        })
        .collect();
    let mut body = json!({
        "model": model.id,
        "messages": completions_messages(system_prompt, messages, model),
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    body[model.max_tokens_field] = json!(model.max_output_tokens);
    if !tool_defs.is_empty() {
        body["tools"] = Value::Array(tool_defs);
    }
    // 用户在 options 里配置的非内置字段直接附加到请求体顶层（tool_stream 等）。
    if let Some(object) = body.as_object_mut() {
        for (key, value) in &model.extra_options {
            if key != "cacheRetention" && !client_only_option(key) {
                object.insert(key.clone(), value.clone());
            }
        }
    }
    apply_reasoning_completions(&mut body, model, level);
    if let Some(key) = session_id.and_then(clamp_prompt_cache_key) {
        body["prompt_cache_key"] = json!(key);
    }
    if model.supports_long_cache_retention {
        body["prompt_cache_retention"] = json!("24h");
    }
    if let Some(tier) = &model.service_tier {
        body["service_tier"] = json!(tier);
    }
    if let Some(temperature) = model.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = model.top_p {
        body["top_p"] = json!(top_p);
    }
    budget_output_tokens(&mut body, model, model.max_tokens_field);
    body
}

// ---------- responses ----------

fn responses_input(messages: &[Value], model: &ResolvedModel) -> Vec<Value> {
    let mut attachment_budget = super::attachments::REQUEST_BYTES;
    // With store=false (default; always for Codex) item ids are not persisted upstream and replaying
    // them fails with "not found"; encrypted_content and call_id carry the state instead.
    let stored = model.local_auth.as_deref() != Some("codex") && model.extra_options.get("store") == Some(&Value::Bool(true));
    let mut out = Vec::new();
    // Defer screenshot user message after consecutive function_call_output items and merge into one user message.
    let mut screenshot_parts: Vec<Value> = Vec::new();
    let flush_screenshots = |out: &mut Vec<Value>, parts: &mut Vec<Value>| {
        if !parts.is_empty() {
            out.push(json!({ "type": "message", "role": "user", "content": std::mem::take(parts) }));
        }
    };
    let embeds = wire_image_embeds(messages, model);
    for (index, message) in messages.iter().enumerate() {
        if message.get("role").and_then(Value::as_str) != Some("toolResult") {
            flush_screenshots(&mut out, &mut screenshot_parts);
        }
        match message.get("role").and_then(Value::as_str) {
            Some("user") => {
                let mut parts = Vec::new();
                if let Some(content) = message.get("content") {
                    if let Some(text) = content.as_str() {
                        parts.push(json!({ "type": "input_text", "text": text }));
                    } else if let Some(blocks) = content.as_array() {
                        for block in blocks {
                            match block.get("type").and_then(Value::as_str) {
                                Some("text") => parts.push(super::attachments::text_or_native(block, model, &mut attachment_budget, "openai-responses")),
                                Some("image") if model.supports_images => parts.push(json!({
                                    "type": "input_image",
                                    "image_url": format!("data:{};base64,{}",
                                        block.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                        block.get("data").and_then(Value::as_str).unwrap_or_default())
                                })),
                                Some("image") | Some("image_url") => parts.push(json!({
                                    "type": "input_text",
                                    "text": "[历史图片已省略：当前模型不支持图片输入]"
                                })),
                                _ => {}
                            }
                        }
                    }
                }
                if !parts.is_empty() {
                    out.push(json!({ "type": "message", "role": "user", "content": parts }));
                }
            }
            Some("assistant") => {
                let content = message
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let same_model = message.get("model").and_then(Value::as_str) == Some(model.id.as_str())
                    && message.get("provider").and_then(Value::as_str) == Some(model.provider.as_str())
                    && message.get("api").and_then(Value::as_str) == Some(model.api.as_str());
                for part in &content {
                    match part.get("type").and_then(Value::as_str) {
                        Some("thinking") if same_model => {
                            if let Some(item) = part.get("thinkingSignature").and_then(Value::as_str)
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .filter(|v| v["type"] == "reasoning") {
                                let mut item = item;
                                if !stored { item.as_object_mut().map(|o| o.remove("id")); }
                                out.push(item);
                            }
                        }
                        Some("text") => {
                            let mut item = json!({
                                "type": "message", "role": "assistant",
                                "content": [{ "type": "output_text", "text": part["text"], "annotations": [] }]
                            });
                            if same_model {
                                if let Some(signature) = part.get("textSignature").and_then(Value::as_str)
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                                    if let Some(id) = signature.get("id").and_then(Value::as_str).filter(|s| stored && !s.is_empty() && s.len() <= 64) {
                                        item["id"] = json!(id);
                                    }
                                    if let Some(phase) = signature.get("phase").filter(|p| *p == "commentary" || *p == "final_answer") {
                                        item["phase"] = phase.clone();
                                    }
                                }
                            }
                            out.push(item);
                        }
                        Some("toolCall") => {
                            let id = part.get("id").and_then(Value::as_str).unwrap_or_default();
                            let (call_id, item_id) = id.split_once('|').unwrap_or((id, ""));
                            let mut item = json!({
                                "type": "function_call", "call_id": call_id,
                                "name": part["name"],
                                "arguments": serde_json::to_string(part.get("arguments").unwrap_or(&Value::Null)).unwrap(),
                            });
                            if same_model && stored && !item_id.is_empty() {
                                item["id"] = json!(item_id);
                            }
                            out.push(item);
                        }
                        _ => {}
                    }
                }
            }
            Some("toolResult") => {
                let (text, images) = tool_result_parts(message, model, &embeds[index]);
                out.push(json!({
                    "type": "function_call_output",
                    "call_id": message.get("toolCallId").and_then(Value::as_str).unwrap_or_default().split('|').next().unwrap_or_default(),
                    "output": with_skill_references(text, message),
                }));
                if !images.is_empty() {
                    let header = screenshot_caption(message, &embeds[index]);
                    if images.len() == 1 {
                        let image = &images[0];
                        let caption = match image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            Some(c) => format!("{header}\n{c}"),
                            None => header,
                        };
                        screenshot_parts.push(json!({ "type": "input_text", "text": caption }));
                        screenshot_parts.push(json!({
                            "type": "input_image",
                            "image_url": format!("data:{};base64,{}",
                                image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                image.get("data").and_then(Value::as_str).unwrap_or_default())
                        }));
                    } else {
                        screenshot_parts.push(json!({ "type": "input_text", "text": header }));
                        for image in images {
                            if let Some(c) = image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                screenshot_parts.push(json!({ "type": "input_text", "text": c }));
                            }
                            screenshot_parts.push(json!({
                                "type": "input_image",
                                "image_url": format!("data:{};base64,{}",
                                    image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                    image.get("data").and_then(Value::as_str).unwrap_or_default())
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    flush_screenshots(&mut out, &mut screenshot_parts);
    let tail_items = ephemeral_visual_window_items(messages, model);
    if !tail_items.is_empty() {
        let mut tail_parts = Vec::new();
        for (header, images) in tail_items {
            if images.len() == 1 {
                let image = &images[0];
                let caption = match image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(c) => format!("{header}\n{c}"),
                    None => header,
                };
                tail_parts.push(json!({ "type": "input_text", "text": caption }));
                tail_parts.push(json!({
                    "type": "input_image",
                    "image_url": format!("data:{};base64,{}",
                        image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                        image.get("data").and_then(Value::as_str).unwrap_or_default())
                }));
            } else {
                tail_parts.push(json!({ "type": "input_text", "text": header }));
                for image in images {
                    if let Some(c) = image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        tail_parts.push(json!({ "type": "input_text", "text": c }));
                    }
                    tail_parts.push(json!({
                        "type": "input_image",
                        "image_url": format!("data:{};base64,{}",
                            image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                            image.get("data").and_then(Value::as_str).unwrap_or_default())
                    }));
                }
            }
        }
        if out.last().and_then(|m| m["role"].as_str()) == Some("user") {
            let last_msg = out.last_mut().unwrap();
            if let Some(text) = last_msg["content"].as_str().map(str::to_string) {
                last_msg["content"] = json!([{ "type": "input_text", "text": text }]);
            }
            if let Some(content) = last_msg["content"].as_array_mut() {
                content.append(&mut tail_parts);
            }
        } else {
            out.push(json!({ "type": "message", "role": "user", "content": tail_parts }));
        }
    }
    out
}

fn responses_body(
    model: &ResolvedModel,
    system_prompt: &str,
    messages: &[Value],
    tools: &[Tool],
    level: Option<&str>,
    session_id: Option<&str>,
) -> Value {
    let tool_defs: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
                "strict": false,
            })
        })
        .collect();
    let mut body = json!({
        "model": model.id,
        "instructions": system_prompt,
        "input": responses_input(messages, model),
        "store": false,
        "stream": true,
        "max_output_tokens": model.max_output_tokens.max(16),
    });
    if let Some(object) = body.as_object_mut() {
        object.extend(model.extra_options.iter()
            .filter(|(key, _)| key.as_str() != "cacheRetention" && !client_only_option(key))
            .map(|(key, value)| (key.clone(), value.clone())));
    }
    if !tool_defs.is_empty() {
        body["tools"] = Value::Array(tool_defs);
    }
    let level = level.filter(|l| !matches!(*l, "off" | "none") || model.supports_thinking_toggle);
    if model.reasoning && level != Some("off") {
        // OpenAI Responses 只有显式请求 summary 才会流式返回
        // response.reasoning_summary_text.delta；仅发送 effort 会有推理开销但前端无内容可展示。
        let mut reasoning = body["reasoning"].as_object().cloned().unwrap_or_default();
        reasoning.entry("summary").or_insert_with(|| json!("auto"));
        if let Some(level) = level {
            reasoning.insert("effort".into(), json!(level));
        }
        body["reasoning"] = Value::Object(reasoning);
        let mut include = body["include"].as_array().cloned().unwrap_or_default();
        if !include.iter().any(|v| v == "reasoning.encrypted_content") { include.push(json!("reasoning.encrypted_content")); }
        body["include"] = json!(include);
    }
    if let Some(key) = session_id.and_then(clamp_prompt_cache_key) {
        body["prompt_cache_key"] = json!(key);
    }
    if model.supports_long_cache_retention {
        body["prompt_cache_retention"] = json!("24h");
    }
    if let Some(tier) = &model.service_tier {
        body["service_tier"] = json!(tier);
    }
    if let Some(temperature) = model.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = model.top_p {
        body["top_p"] = json!(top_p);
    }
    // xAI Responses 将 Grok 输出预算限制为 128000，即使模型目录标称更高。
    if model.id.to_ascii_lowercase().contains("grok") {
        body["max_output_tokens"] = json!(body["max_output_tokens"].as_u64().unwrap_or(model.max_output_tokens).min(128_000));
    }
    budget_output_tokens(&mut body, model, "max_output_tokens");
    if model.local_auth.as_deref() == Some("codex") {
        // ChatGPT 的 Codex 接口不是付费 Responses API，不接受这些通用参数。
        for key in ["max_output_tokens", "temperature", "top_p", "prompt_cache_retention"] {
            body.as_object_mut().unwrap().remove(key);
        }
        body["store"] = json!(false);
        body["stream"] = json!(true);
        body["parallel_tool_calls"] = json!(true);
    }
    body
}

// ---------- HTTP + SSE ----------

// PI/OpenAI SDK 的请求可由 AbortSignal 打断；Lyra 使用 reqwest 时必须显式把取消和
// deadline 并入网络 future，否则代理接受连接后不发响应头/SSE 时会永久挂起。
const RESPONSE_HEADERS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
const SSE_IDLE_TIMEOUT: std::time::Duration = RESPONSE_HEADERS_TIMEOUT;
const CANCEL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

pub(super) async fn wait_cancelled(cancel: &Arc<AtomicBool>) {
    while !cancel.load(Ordering::SeqCst) {
        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
    }
}

pub(super) async fn send_request(
    request: reqwest::RequestBuilder,
    cancel: &Arc<AtomicBool>,
) -> Result<reqwest::Response, String> {
    tokio::select! {
        result = tokio::time::timeout(RESPONSE_HEADERS_TIMEOUT, request.send()) => {
            match result {
                Ok(result) => result.map_err(|e| format!("请求失败：{e}")),
                Err(_) => Err(format!(
                    "provider 响应头等待超过 {}s",
                    RESPONSE_HEADERS_TIMEOUT.as_secs()
                )),
            }
        }
        _ = wait_cancelled(cancel) => Err("provider 请求已取消".into()),
    }
}

/// opencode 网关（Console Go / Zen）要求带 x-opencode-session 才能高效路由，缺失直接
/// 400 MissingSessionID；会话 id 由客户端按会话生成，无需配置，且晚于自定义头下发。
fn apply_opencode_session_header(
    request: reqwest::RequestBuilder,
    model: &ResolvedModel,
    session_id: Option<&str>,
) -> reqwest::RequestBuilder {
    if model.thinking_format.as_deref() != Some("opencode") {
        return request;
    }
    match session_id {
        Some(session) => request.header("x-opencode-session", session),
        None => request,
    }
}

async fn post_stream(
    http: &reqwest::Client,
    url: &str,
    model: &ResolvedModel,
    api_key: &str,
    session_id: Option<&str>,
    body: Value,
    cancel: &Arc<AtomicBool>,
) -> Result<reqwest::Response, String> {
    let mut request = http
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .json(&body);
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }
    for (key, value) in &model.headers {
        if let Some(text) = value.as_str() {
            request = request.header(key.as_str(), text);
        }
    }
    request = apply_opencode_session_header(request, model, session_id);
    if model.session_affinity_headers {
        if let Some(session) = session_id {
            // openrouter 只发 x-session-id；其余发 session_id（openai 格式）
            // + x-client-request-id + x-session-affinity，提高代理层会话亲和/前缀缓存命中。
            if model.session_affinity_format == "openrouter" {
                request = request.header("x-session-id", session);
            } else {
                if model.session_affinity_format == "openai" {
                    request = request.header("session_id", session);
                }
                request = request
                    .header("x-client-request-id", session)
                    .header("x-session-affinity", session);
            }
        }
    }
    let response = send_request(request, cancel).await?;
    let status = response.status();
    if !status.is_success() {
        let mut raw=super::raw_provider::Capture::begin(model,api_key,session_id,"http_error",status.as_u16());
        raw.http_error();
        if model.api == "codebuddy" { return Err(format!("CodeBuddy upstream HTTP {}", status.as_u16())); }
        if let Some(source) = &model.local_auth { return Err(local_auth_error(source, status)); }
        let bytes = read_http_error_body(response,&mut raw).await;
        let text = String::from_utf8_lossy(&bytes);
        let message = text.trim();
        return Err(if message.is_empty() {
            format!("HTTP {status}")
        } else {
            format!(
                "HTTP {status}：{}",
                message.chars().take(500).collect::<String>()
            )
        });
    }
    Ok(response)
}

// Preserve the previous all-or-empty HTTP error display behavior. Tap
// every body chunk actually received, including a prefix before transport failure.
async fn read_http_error_body(mut response:reqwest::Response,raw:&mut super::raw_provider::Capture)->Vec<u8>{
    let mut bytes=Vec::new();
    loop{
        match response.chunk().await{
            Ok(Some(chunk))=>{raw.observe(&chunk);bytes.extend_from_slice(&chunk);}
            Ok(None)=>{raw.eof();return bytes;}
            Err(_)=>return Vec::new(),
        }
    }
}

enum SseProgress {
    Continue,
    // Completions 的 finish_reason 后仍可能有 usage；仅允许恢复随后的传输失败。
    Recoverable,
    Done,
}

/// 逐行读取 SSE；协议终止事件 / [DONE] 或取消时结束。返回是否被取消。
async fn read_sse(
    response: &mut reqwest::Response,
    cancel: &Arc<AtomicBool>,
    require_done: bool,
    raw: &mut super::raw_provider::Capture,
    mut on_data: impl FnMut(&str) -> Result<SseProgress, String>,
) -> Result<bool, String> {
    let mut decoder = SseDecoder::new();
    let mut total = 0;
    let mut recoverable = false;
    loop {
        let chunk = tokio::select! {
            result = tokio::time::timeout(SSE_IDLE_TIMEOUT, response.chunk()) => {
                match result {
                    Ok(Err(_)) | Err(_) if recoverable => return Ok(cancel.load(Ordering::SeqCst)),
                    Ok(result) => result.map_err(|e| format!("读取响应流失败：{e}"))?,
                    Err(_) => return Err(format!(
                        "provider SSE 连续 {}s 无数据",
                        SSE_IDLE_TIMEOUT.as_secs()
                    )),
                }
            }
            _ = wait_cancelled(cancel) => return Ok(true),
        };
        // Tap exactly the bytes received before SSE decoding. Do not drain
        // after a terminal event just for diagnostics.
        if let Some(bytes)=&chunk {raw.observe(bytes);}else{raw.eof();}
        // 空负载仅为内部网络活动通知；SSE 解码仍按原协议进行。
        if chunk.as_ref().is_some_and(|bytes| !bytes.is_empty()) {
            total += chunk.as_ref().unwrap().len();
            if require_done && total > 32 * 1024 * 1024 { return Err("CodeBuddy 响应超过 32 MiB".into()); }
            on_data("")?;
        }
        let (events, finished) = match chunk {
            Some(chunk) => (
                decoder
                    .push(&chunk)
                    .map_err(|e| format!("读取响应流失败：{e}"))?,
                false,
            ),
            None => (
                decoder
                    .finish()
                    .map_err(|e| format!("读取响应流失败：{e}"))?,
                true,
            ),
        };
        for data in events {
            if data == "[DONE]" {
                raw.terminal();
                return Ok(cancel.load(Ordering::SeqCst));
            }
            match on_data(&data)? {
                SseProgress::Done => {raw.terminal();return Ok(cancel.load(Ordering::SeqCst));},
                SseProgress::Recoverable => {raw.finish_candidate();recoverable = true;},
                SseProgress::Continue => { if !data.is_empty() { recoverable = false; } }
            }
        }
        if finished {
            if require_done { return Err("CodeBuddy 响应中断：缺少 [DONE]".into()); }
            return Ok(false);
        }
    }
}

pub(super) fn push_delta(
    result: &mut StreamResult,
    kind: &str,
    delta: &str,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) {
    if delta.is_empty() {
        return;
    }
    match kind {
        "thinking" => {
            // 合并到当前 thinking 块
            if !matches!(result.content.last(), Some(b) if b.get("type").and_then(Value::as_str) == Some("thinking"))
            {
                result
                    .content
                    .push(json!({ "type": "thinking", "thinking": "" }));
            }
            if let Some(block) = result.content.last_mut() {
                let current = block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                block["thinking"] = json!(format!("{current}{delta}"));
            }
            on_event(StreamEvent::ThinkingDelta(delta.to_string()));
        }
        _ => {
            if !matches!(result.content.last(), Some(b) if b.get("type").and_then(Value::as_str) == Some("text"))
            {
                result.content.push(json!({ "type": "text", "text": "" }));
            }
            if let Some(block) = result.content.last_mut() {
                let current = block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                block["text"] = json!(format!("{current}{delta}"));
            }
            on_event(StreamEvent::TextDelta(delta.to_string()));
        }
    }
}

#[derive(Default)]
struct ToolCallAccum {
    id: String,
    name: String,
    arguments: String,
    argument_deltas: String,
}

/// 只解开可证明的重复封装，不补全缺失字段或截断的 JSON。
pub(super) fn parse_native_tool_arguments(raw: &str) -> Option<Value> {
    fn object(value: Value) -> Option<Value> {
        match value {
            Value::Object(_) => Some(value),
            Value::String(encoded) => serde_json::from_str(&encoded).ok().filter(Value::is_object),
            _ => None,
        }
    }
    let mut values = serde_json::Deserializer::from_str(raw).into_iter::<Value>();
    let first = object(values.next()?.ok()?)?;
    let Some(second) = values.next() else { return Some(first); };
    if values.next().is_some() { return None; }
    let second = object(second.ok()?)?;
    (second == first).then_some(first)
}

// 快照兼容不能覆盖合法增量；两种合并都有效但结果不同时拒绝猜测。
fn parse_codebuddy_arguments(call: &ToolCallAccum) -> Option<Value> {
    match (parse_native_tool_arguments(&call.argument_deltas), parse_native_tool_arguments(&call.arguments)) {
        (Some(deltas), Some(snapshot)) if deltas != snapshot => None,
        (Some(arguments), _) | (_, Some(arguments)) => Some(arguments),
        _ => None,
    }
}

/// CodeBuddy 的 index 才是分片的稳定键；ID、完整名称/参数快照可能在后续帧重复。
fn merge_codebuddy_call(calls: &mut Vec<ToolCallAccum>, index: usize, call: &Value, tools: &[Value]) -> Result<(), String> {
    if index >= 4096 { return Err("provider tool index 无效".into()); }
    while calls.len() <= index { calls.push(ToolCallAccum::default()); }
    let accum = &mut calls[index];
    if accum.id.is_empty() {
        if let Some(id) = call.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) { accum.id = id.into(); }
    }
    if let Some(name) = call.pointer("/function/name").and_then(Value::as_str).filter(|name| !name.is_empty()) {
        let known = |name: &str| tools.iter().any(|tool| tool["function"]["name"] == name);
        if accum.name.is_empty() { accum.name = name.into(); }
        else if accum.name == name || (accum.name.starts_with(name) && known(&accum.name)) {}
        else if name.starts_with(&accum.name) && known(name) { accum.name = name.into(); }
        else if known(name) && !known(&accum.name) { accum.name = name.into(); }
        else if known(name) && known(&accum.name) { return Err("CodeBuddy 工具名称冲突，未执行工具".into()); }
        else { accum.name.push_str(name); }
    }
    match call.pointer("/function/arguments") {
        Some(Value::String(delta)) if !delta.is_empty() => {
            accum.argument_deltas.push_str(delta);
            if accum.arguments.is_empty() || delta.starts_with(&accum.arguments) { accum.arguments = delta.clone(); }
            else if accum.arguments != *delta { accum.arguments.push_str(delta); }
        }
        Some(value @ Value::Object(_)) => {
            if !accum.arguments.is_empty() && parse_codebuddy_arguments(accum).as_ref() != Some(value) {
                return Err("CodeBuddy 工具参数快照冲突，未执行工具".into());
            }
            accum.arguments = value.to_string();
            accum.argument_deltas = accum.arguments.clone();
        }
        None | Some(Value::Null) | Some(Value::String(_)) => {}
        _ => return Err("CodeBuddy 工具参数格式无效，未执行工具".into()),
    }
    Ok(())
}

fn codebuddy_arguments(call: &ToolCallAccum, tools: &[Value]) -> Result<Value, String> {
    let tool = tools.iter().find(|tool| tool["function"]["name"] == call.name)
        .ok_or("CodeBuddy 工具名称无效，未执行工具")?;
    if call.arguments.trim().is_empty() {
        if tool["function"]["parameters"]["required"].as_array().is_some_and(|required| !required.is_empty()) {
            return Err("CodeBuddy 工具参数缺失，未执行工具".into());
        }
        return Ok(json!({}));
    }
    parse_codebuddy_arguments(call).ok_or_else(|| "CodeBuddy 工具 JSON 参数无效，未执行工具".into())
}

pub(crate) fn completions_usage(usage: &Value) -> Value {
    let prompt = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_tokens = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64));
    let cached = cached_tokens.unwrap_or(0);
    let mut normalized = json!({
        "input": prompt.saturating_sub(cached),
        "output": completion,
        "cacheRead": cached,
        "cacheWrite": 0,
        "totalTokens": prompt + completion,
        "cacheUnknown": cached_tokens.is_none(),
        "usageIncomplete": usage.get("prompt_tokens").and_then(Value::as_u64).is_none()
            || usage.get("completion_tokens").and_then(Value::as_u64).is_none(),
    });
    if let Some(reasoning) = usage.pointer("/completion_tokens_details/reasoning_tokens").and_then(Value::as_u64) {
        normalized["reasoning"] = json!(reasoning);
    }
    normalized
}

pub(crate) fn responses_usage(usage: &Value) -> Value {
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_tokens = usage
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64);
    let cached = cached_tokens.unwrap_or(0);
    let written = usage.pointer("/input_tokens_details/cache_write_tokens")
        .and_then(Value::as_u64).unwrap_or(0);
    let mut normalized = json!({
        "input": input.saturating_sub(cached).saturating_sub(written),
        "output": output,
        "cacheRead": cached,
        "cacheWrite": written,
        "cacheUnknown": cached_tokens.is_none(),
        "usageIncomplete": usage.get("input_tokens").and_then(Value::as_u64).is_none()
            || usage.get("output_tokens").and_then(Value::as_u64).is_none(),
        "totalTokens": usage.get("total_tokens").and_then(Value::as_u64).unwrap_or(input + output),
    });
    if let Some(reasoning) = usage.pointer("/output_tokens_details/reasoning_tokens").and_then(Value::as_u64) {
        normalized["reasoning"] = json!(reasoning);
    }
    normalized
}

fn parse_dsml_attrs(raw: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let k_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
            i += 1;
        }
        if i == k_start {
            i += 1;
            continue;
        }
        let key = raw[k_start..i].to_string();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote == b'"' || quote == b'\'' {
            i += 1;
            let v_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            attrs.push((key, raw[v_start..i].to_string()));
            if i < bytes.len() {
                i += 1;
            }
        }
    }
    attrs
}

struct DsmlTag {
    start: usize,
    end: usize,
    closing: bool,
    name: String,
    attrs: Vec<(String, String)>,
}

fn scan_dsml_tags(text: &str) -> Vec<DsmlTag> {
    let mut tags = Vec::new();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find('<') {
        let start = pos + rel;
        let Some(end_rel) = text[start + 1..].find('>') else {
            break;
        };
        let end = start + 1 + end_rel + 1;
        let inner = &text[start + 1..end - 1];
        let mut rest = inner.trim_start();
        let closing = if let Some(after) = rest.strip_prefix('/') {
            rest = after.trim_start();
            true
        } else {
            false
        };
        let mut saw_left_pipe = false;
        while let Some(ch) = rest.chars().next() {
            if ch == '|' || ch == '｜' {
                saw_left_pipe = true;
                rest = &rest[ch.len_utf8()..];
            } else if ch.is_whitespace() {
                rest = &rest[ch.len_utf8()..];
            } else {
                break;
            }
        }
        if saw_left_pipe && rest.starts_with("DSML") {
            rest = &rest[4..];
            let mut saw_right_pipe = false;
            while let Some(ch) = rest.chars().next() {
                if ch == '|' || ch == '｜' {
                    saw_right_pipe = true;
                    rest = &rest[ch.len_utf8()..];
                } else if ch.is_whitespace() {
                    rest = &rest[ch.len_utf8()..];
                } else {
                    break;
                }
            }
            if saw_right_pipe {
                let name_end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                if name_end > 0 {
                    let name = rest[..name_end].to_ascii_lowercase();
                    let attrs = if closing {
                        Vec::new()
                    } else {
                        parse_dsml_attrs(&rest[name_end..])
                    };
                    tags.push(DsmlTag { start, end, closing, name, attrs });
                }
            }
        }
        pos = end;
    }
    tags
}

fn dsml_attr<'a>(tag: &'a DsmlTag, key: &str) -> Option<&'a str> {
    tag.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// 当上游（如 CodeBuddy / DeepSeek-V4.1）偶发未将 DSML 标签转为结构化 `tool_calls`
/// 而直接泄露到文本时，仅对已声明工具且参数完整的调用做安全恢复并清理原始标签。
fn recover_dsml_tool_calls(
    result: &mut StreamResult,
    calls: &mut Vec<ToolCallAccum>,
    supplied_tools: &[Value],
    finish_reason: &mut Option<String>,
    strict: bool,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) {
    if !calls.is_empty() || supplied_tools.is_empty() || finish_reason.as_deref() == Some("length") {
        return;
    }
    let mut recovered: Vec<ToolCallAccum> = Vec::new();
    let mut updated_parts: Vec<(usize, String)> = Vec::new();

    for (part_idx, part) in result.content.iter().enumerate() {
        if part.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = part.get("text").and_then(Value::as_str) else {
            continue;
        };
        if !text.contains("DSML") {
            continue;
        }
        let tags = scan_dsml_tags(text);
        if tags.is_empty() {
            continue;
        }
        let mut strip_spans: Vec<(usize, usize)> = Vec::new();
        let mut part_calls: Vec<ToolCallAccum> = Vec::new();
        let mut idx = 0;
        let mut valid_all = true;

        while idx < tags.len() {
            let tag = &tags[idx];
            if !tag.closing && matches!(tag.name.as_str(), "function_calls" | "calls") {
                let block_start = tag.start;
                let mut j = idx + 1;
                let mut block_end = None;
                let mut block_calls = Vec::new();
                while j < tags.len() {
                    if tags[j].closing && tags[j].name == tag.name {
                        block_end = Some(tags[j].end);
                        j += 1;
                        break;
                    }
                    if !tags[j].closing && tags[j].name == "invoke" {
                        if let Some((call, next_j)) = parse_dsml_invoke(text, &tags, j, supplied_tools, recovered.len() + part_calls.len() + block_calls.len()) {
                            block_calls.push(call);
                            j = next_j;
                            continue;
                        } else {
                            valid_all = false;
                            break;
                        }
                    }
                    j += 1;
                }
                if !valid_all || block_end.is_none() || block_calls.is_empty() {
                    valid_all = false;
                    break;
                }
                strip_spans.push((block_start, block_end.unwrap()));
                part_calls.extend(block_calls);
                idx = j;
                continue;
            }
            if !tag.closing && tag.name == "invoke" {
                let block_start = tag.start;
                if let Some((call, next_j)) = parse_dsml_invoke(text, &tags, idx, supplied_tools, recovered.len() + part_calls.len()) {
                    let block_end = tags[next_j - 1].end;
                    strip_spans.push((block_start, block_end));
                    part_calls.push(call);
                    idx = next_j;
                    continue;
                } else {
                    valid_all = false;
                    break;
                }
            }
            idx += 1;
        }

        if valid_all && !part_calls.is_empty() {
            let mut cleaned = String::with_capacity(text.len());
            let mut cursor = 0;
            for (s, e) in strip_spans {
                if s > cursor {
                    cleaned.push_str(&text[cursor..s]);
                }
                cursor = e;
            }
            if cursor < text.len() {
                cleaned.push_str(&text[cursor..]);
            }
            updated_parts.push((part_idx, cleaned.trim().to_string()));
            recovered.extend(part_calls);
        }
    }

    if recovered.is_empty() {
        return;
    }
    for (part_idx, cleaned) in updated_parts {
        if let Some(obj) = result.content[part_idx].as_object_mut() {
            obj.insert("text".into(), Value::String(cleaned));
        }
    }
    result.content.retain(|part| {
        !(part.get("type").and_then(Value::as_str) == Some("text")
            && part.get("text").and_then(Value::as_str).is_some_and(|s| s.is_empty()))
    });
    for call in &recovered {
        on_event(StreamEvent::ToolCallStart);
        if !strict {
            if let Ok(args) = serde_json::from_str::<Value>(&call.arguments) {
                on_event(StreamEvent::ToolCallDone {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: args,
                });
            }
        }
    }
    calls.extend(recovered);
    *finish_reason = Some("tool_calls".into());
}

fn parse_dsml_invoke(
    text: &str,
    tags: &[DsmlTag],
    start_idx: usize,
    supplied_tools: &[Value],
    call_seq: usize,
) -> Option<(ToolCallAccum, usize)> {
    let open = &tags[start_idx];
    let name = dsml_attr(open, "name")?.trim();
    let tool = supplied_tools
        .iter()
        .find(|t| t["function"]["name"].as_str() == Some(name))?;
    let props = tool["function"]["parameters"]["properties"].as_object();
    let mut args = serde_json::Map::new();
    let mut j = start_idx + 1;
    let mut closed = false;

    while j < tags.len() {
        if tags[j].closing && tags[j].name == "invoke" {
            closed = true;
            j += 1;
            break;
        }
        if !tags[j].closing && tags[j].name == "parameter" {
            let p_name = dsml_attr(&tags[j], "name")?.trim().to_string();
            let string_flag = dsml_attr(&tags[j], "string");
            let val_start = tags[j].end;
            let mut k = j + 1;
            while k < tags.len() && !(tags[k].closing && tags[k].name == "parameter") {
                k += 1;
            }
            if k >= tags.len() {
                return None;
            }
            let raw_val = &text[val_start..tags[k].start];
            let schema_type = props
                .and_then(|p| p.get(&p_name))
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str);
            let parsed_val = if string_flag == Some("false")
                || (string_flag != Some("true")
                    && matches!(schema_type, Some("integer" | "number" | "boolean" | "array" | "object")))
            {
                serde_json::from_str::<Value>(raw_val.trim())
                    .unwrap_or_else(|_| Value::String(raw_val.to_string()))
            } else {
                Value::String(raw_val.to_string())
            };
            args.insert(p_name, parsed_val);
            j = k + 1;
            continue;
        }
        j += 1;
    }
    if !closed {
        return None;
    }
    if let Some(required) = tool["function"]["parameters"]["required"].as_array() {
        for req in required.iter().filter_map(Value::as_str) {
            if !args.contains_key(req) {
                return None;
            }
        }
    }
    let serialized = Value::Object(args).to_string();
    Some((
        ToolCallAccum {
            id: format!("dsml-call-{call_seq}"),
            name: name.to_string(),
            arguments: serialized.clone(),
            argument_deltas: serialized,
            ..Default::default()
        },
        j,
    ))
}

// A new slot does not close every earlier argument stream. Emit only the
// contiguous complete prefix in native order; a later slot cannot be used
// as an early execution barrier while an earlier slot still has partial JSON.
fn emit_complete_tool_prefix(
    calls: &[ToolCallAccum],
    end: usize,
    emitted: &mut usize,
    supplied_tools: &[Value],
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) {
    while *emitted < end {
        let done = &calls[*emitted];
        if done.id.is_empty() || done.name.is_empty() {
            break;
        }
        let Ok(arguments) = serde_json::from_str::<Value>(&done.arguments) else {
            break;
        };
        let required = supplied_tools.iter()
            .find(|tool| tool.pointer("/function/name").and_then(Value::as_str) == Some(done.name.as_str()))
            .and_then(|tool| tool.pointer("/function/parameters/required").and_then(Value::as_array))
            .into_iter().flatten().filter_map(Value::as_str);
        if !crate::lyra::turn::native_arguments_ready(&done.name, &arguments, required) {
            break;
        }
        *emitted += 1;
        on_event(StreamEvent::ToolCallDone {
            id: done.id.clone(),
            name: done.name.clone(),
            arguments,
        });
    }
}

fn finalize_tool_calls(calls: Vec<ToolCallAccum>, result: &mut StreamResult) {
    for call in calls {
        if call.name.is_empty() {
            continue;
        }
        let arguments = serde_json::from_str(&call.arguments)
            .unwrap_or_else(|_| json!({ "__invalidJson": call.arguments }));
        result.content.push(json!({
            "type": "toolCall",
            "id": call.id,
            "name": call.name,
            "arguments": arguments,
        }));
    }
}

fn map_finish_reason(
    reason: Option<&str>,
    has_tool_calls: bool,
    has_content: bool,
) -> (String, Option<String>) {
    match reason {
        Some("tool_calls") => ("toolUse".into(), None),
        Some("stop") | None if has_tool_calls => ("toolUse".into(), None),
        Some("stop") | None => ("stop".into(), None),
        Some("length") | Some("max_tokens") => ("length".into(), None),
        // 未知 finish_reason（如网关返回的 "other"）：已产出内容时按 stop 收尾，
        // 空响应才报错并交给外层重试。
        Some(_) if has_tool_calls || has_content => (
            if has_tool_calls { "toolUse" } else { "stop" }.into(),
            None,
        ),
        Some(other) => (
            "error".into(),
            Some(format!("provider finish_reason: {other}")),
        ),
    }
}

fn completions_progress(strict: bool, reason: Option<&str>, calls: &[ToolCallAccum]) -> SseProgress {
    if !strict && matches!(reason, Some("stop" | "tool_calls"))
        && (reason != Some("tool_calls") || !calls.is_empty())
        && calls.iter().all(|call| !call.id.is_empty() && !call.name.is_empty()
            && serde_json::from_str::<Value>(&call.arguments).is_ok_and(|args| args.is_object())) {
        SseProgress::Recoverable
    } else {
        SseProgress::Continue
    }
}

pub(super) async fn stream_completions(
    http: &reqwest::Client,
    model: &ResolvedModel,
    api_key: &str,
    body: Value,
    session_id: Option<&str>,
    cancel: &Arc<AtomicBool>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<StreamResult, String> {
    let url = crate::lyra_complete::join_url(&model.base_url, "chat/completions");
    let strict = model.api == "codebuddy";
    let supplied_tools = body["tools"].as_array().cloned().unwrap_or_default();
    let mut response = post_stream(http, &url, model, api_key, session_id, body, cancel).await?;
    let mut raw=begin_raw_response(&response,model,api_key,session_id);
    if strict && !response.headers().get("content-type").and_then(|h| h.to_str().ok()).is_some_and(|h| h.starts_with("text/event-stream")) {
        return Err("CodeBuddy 响应不是 SSE".into());
    }
    let mut result = StreamResult::empty();
    let mut calls: Vec<ToolCallAccum> = Vec::new();
    // 上游 index → 槽位；index 不可信时靠它把无 id 的参数分片送回正确的调用。
    let mut slots: std::collections::HashMap<Option<u64>, usize> = std::collections::HashMap::new();
    let mut finish_reason: Option<String> = None;
    let mut emitted_tool_done: usize = 0;
    let mut reasoning_details = Vec::new();
    let cancelled = read_sse(&mut response, cancel, strict, &mut raw, |data| {
        if data.is_empty() { on_event(StreamEvent::Activity); return Ok(SseProgress::Continue); }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            if strict { return Err("CodeBuddy 流 JSON 无效".into()); }
            return Ok(SseProgress::Continue);
        };
        if let Some(actual) = value.get("model").and_then(Value::as_str) {
            on_event(StreamEvent::ActualModel(actual.to_string()));
        }
        if strict {
            if !value["error"].is_null() || value.get("code").is_some_and(|code| code != 0) {
                if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
                    on_event(StreamEvent::Usage(completions_usage(usage)));
                }
                return Err("CodeBuddy 返回上游流错误".into());
            }
            if value["choices"].as_array().is_some_and(|choices| choices.len() > 1 || choices.iter().any(|c| c.get("index").is_some_and(|i| i != 0))) {
                return Err("CodeBuddy choice index 无效".into());
            }
        }
        // 非流式回退：偶发代理把 stream 请求按整包 JSON 返回
        if value.get("choices").is_some()
            && value.pointer("/choices/0/delta").is_none()
            && value.pointer("/choices/0/message").is_some()
        {
            let message = &value["choices"][0]["message"];
            completion_reasoning(message, &mut result, &mut reasoning_details, on_event);
            if let Some(text) = message.get("content").and_then(Value::as_str) {
                push_delta(&mut result, "text", text, on_event);
            }
            if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
                if !tool_calls.is_empty() { on_event(StreamEvent::ToolCallStart); }
                for (index, call) in tool_calls.iter().enumerate() {
                    if strict { merge_codebuddy_call(&mut calls, index, call, &supplied_tools)?; continue; }
                    calls.push(ToolCallAccum {
                        id: call
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        name: call
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        arguments: call
                            .pointer("/function/arguments")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        ..Default::default()
                    });
                }
            }
            if let Some(usage) = value.get("usage") {
                result.usage = completions_usage(usage);
                on_event(StreamEvent::Usage(result.usage.clone()));
            }
            finish_reason = value
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            return Ok(completions_progress(strict, finish_reason.as_deref(), &calls));
        }
        if let Some(usage) = value.get("usage").filter(|u| u.is_object()) {
            result.usage = completions_usage(usage);
            on_event(StreamEvent::Usage(result.usage.clone()));
        }
        let delta = value.pointer("/choices/0/delta");
        if let Some(delta) = delta {
            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                push_delta(&mut result, "text", text, on_event);
            }
            completion_reasoning(delta, &mut result, &mut reasoning_details, on_event);
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in tool_calls {
                    let raw_index = call.get("index").and_then(Value::as_u64);
                    let index = raw_index.unwrap_or(0) as usize;
                    // Bound allocation for untrusted upstream tool indices across all compatible providers.
                    if index >= 4096 || (strict && raw_index.is_none()) { return Err("provider tool index 无效".into()); }
                    if strict {
                        let prev_len = calls.len();
                        merge_codebuddy_call(&mut calls, index, call, &supplied_tools)?;
                        if calls.len() > prev_len { on_event(StreamEvent::ToolCallStart); }
                        continue;
                    }
                    // 上游 index 不可信：会缺失、不归零，也会在一条响应里复用同一个 index。
                    // 有 id 时按 id 归槽（否则两个并行调用被拼成 "readbash"）；无 id 的参数分片沿用该 index 上次落到的槽位。
                    let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                    let slot = if id.is_empty() {
                        slots.get(&raw_index).copied().unwrap_or(index)
                    } else {
                        let slot = calls.iter().position(|c| c.id == id).unwrap_or(calls.len());
                        slots.insert(raw_index, slot);
                        slot
                    };
                    if slot >= calls.len() {
                        emit_complete_tool_prefix(&calls, calls.len(), &mut emitted_tool_done, &supplied_tools, on_event);
                        on_event(StreamEvent::ToolCallStart);
                    }
                    while calls.len() <= slot {
                        calls.push(ToolCallAccum::default());
                    }
                    let accum = &mut calls[slot];
                    if accum.id.is_empty() { accum.id.push_str(id); }
                    if accum.name.is_empty() {
                        if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                            accum.name.push_str(name);
                        }
                    }
                    if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str)
                    {
                        accum.arguments.push_str(args);
                    }
                    // A late fragment can complete a slot which was still
                    // incomplete when a newer slot began. Preserve ordering.
                    if slot + 1 < calls.len() {
                        emit_complete_tool_prefix(&calls, calls.len() - 1, &mut emitted_tool_done, &supplied_tools, on_event);
                    }
                }
            }
        }
        if let Some(reason) = value
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
        {
            if !reason.is_empty() {
                finish_reason = Some(reason.to_string());
                // Emit ToolCallDone for the trailing call as soon as finish_reason="tool_calls"
                // arrives (before trailing usage/[DONE] frames) so read-only calls can overlap.
                if !strict && reason == "tool_calls" {
                    emit_complete_tool_prefix(&calls, calls.len(), &mut emitted_tool_done, &supplied_tools, on_event);
                }
            }
        }
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
                .unwrap_or("provider stream error");
            return Err(format!("provider 错误：{message}"));
        }
        Ok(completions_progress(strict, finish_reason.as_deref(), &calls))
    })
    .await?;
    if !reasoning_details.is_empty() {
        result.content.push(json!({ "type": "thinking", "thinking": "", "reasoningDetails": reasoning_details }));
    }
    if cancelled {
        result.stop_reason = "aborted".into();
        raw.finish(&result.stop_reason,&result.content);
        return Ok(result);
    }
    raw.provider_finish(finish_reason.as_deref());
    recover_dsml_tool_calls(
        &mut result,
        &mut calls,
        &supplied_tools,
        &mut finish_reason,
        strict,
        on_event,
    );
    if strict {
        if !matches!(finish_reason.as_deref(), Some("stop" | "length" | "tool_calls")) {
            return Err("CodeBuddy 响应缺少有效结束状态".into());
        }
        if (finish_reason.as_deref() == Some("tool_calls") && calls.is_empty())
            || (finish_reason.as_deref() == Some("length") && !calls.is_empty()) {
            return Err("CodeBuddy 工具调用缺失或被截断，未执行工具".into());
        }
        let mut ids = std::collections::HashSet::new();
        for (index, call) in calls.iter_mut().enumerate() {
            let id = if call.id.is_empty() { format!("codebuddy-call-{index}") } else { call.id.clone() };
            if ids.insert(id.clone()) { call.id = id; }
            else {
                call.id = format!("{id}-{index}");
                if !ids.insert(call.id.clone()) { return Err("CodeBuddy 工具 ID 无法归一，未执行工具".into()); }
            }
            call.arguments = codebuddy_arguments(call, &supplied_tools)?.to_string();
        }
        for call in &calls {
            on_event(StreamEvent::ToolCallDone { id: call.id.clone(), name: call.name.clone(), arguments: serde_json::from_str(&call.arguments).unwrap() });
        }
    }
    let has_tool_calls = calls.iter().any(|call| !call.name.is_empty());
    let has_content = result.content.iter().any(|part| {
        matches!(
            part.get("type").and_then(Value::as_str),
            Some("text") | Some("thinking")
        )
    });
    finalize_tool_calls(calls, &mut result);
    let (stop, error) = map_finish_reason(finish_reason.as_deref(), has_tool_calls, has_content);
    result.stop_reason = stop;
    result.error_message = error;
    raw.finish(&result.stop_reason,&result.content);
    Ok(result)
}

// 同时覆盖 SSE 与代理的整包 JSON 回退，避免后者丢失工具调用所需的思考内容。
fn completion_reasoning(delta: &Value, result: &mut StreamResult, details: &mut Vec<Value>, on_event: &mut (dyn FnMut(StreamEvent) + Send)) {
    let text = ["reasoning_content", "reasoning", "reasoning_text"].iter().find_map(|field| delta[*field].as_str());
    if let Some(text) = text { push_delta(result, "thinking", text, on_event); }
    if let Some(encrypted) = delta["encrypted_content"].as_str().filter(|s| !s.is_empty()) {
        result.content.push(json!({ "type": "thinking", "thinking": "", "encryptedContent": encrypted }));
    }
    for part in delta["reasoning_details"].as_array().into_iter().flatten().filter(|p| p.is_object()) {
        if text.is_none() {
            if let Some(text) = part["text"].as_str().or_else(|| part["summary"].as_str()) {
                push_delta(result, "thinking", text, on_event);
            }
        }
        // ponytail: 思考块通常只有数个，线性合并；大量交错块时改成按 index/id 建索引。
        let existing = details.iter_mut().find(|old| old["type"] == part["type"] && old["format"] == part["format"]
            && ((part["index"].is_number() && old["index"] == part["index"])
                || (part["id"].is_string() && old["id"] == part["id"])));
        if let Some(old) = existing {
            for (key, value) in part.as_object().unwrap() {
                if matches!(key.as_str(), "text" | "summary" | "data" | "signature") && value.is_string() {
                    old[key] = json!(format!("{}{}", old[key].as_str().unwrap_or(""), value.as_str().unwrap()));
                } else if !value.is_null() { old[key] = value.clone(); }
            }
        } else { details.push(part.clone()); }
    }
}

// Manual previous_response_id remains a raw passthrough, never an automatic checkpoint.
// HTTP continuation requires stored responses; Codex subscription store=false is not this API.
async fn stream_responses(
    http: &reqwest::Client,
    model: &ResolvedModel,
    api_key: &str,
    body: Value,
    session_id: Option<&str>,
    cancel: &Arc<AtomicBool>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<StreamResult, String> {
    use response_state::{fingerprint, Checkpoint, Lease};
    let automatic = model.extra_options.get("responsesContinuation").and_then(Value::as_str) == Some("auto")
        && body["store"] == true && model.local_auth.is_none()
        && !model.extra_options.contains_key("previous_response_id")
        && body.get("previous_response_id").is_none()
        && body["input"].is_array() && session_id.is_some_and(|s| !s.is_empty());
    let mut lease = if automatic {
        // Hash actual request configuration and auth, never retain/log raw credentials.
        // Output budget and per-turn reasoning effort (`EffortGovernor` transitions) vary dynamically
        // without invalidating `previous_response_id` continuation on OpenAI Responses.
        let config: Map<String, Value> = body.as_object().unwrap().iter()
            .filter(|(key, _)| !matches!(key.as_str(), "input" | "max_output_tokens" | "reasoning"))
            .map(|(key, value)| (key.clone(), value.clone())).collect();
        let scope = fingerprint(&(&model.provider, &model.api, &model.id, &model.base_url,
            &model.headers, api_key, &model.extra_options, model.context_window,
            model.max_output_tokens, model.supports_images, model.session_affinity_headers,
            &model.session_affinity_format, config));
        Some(Lease::begin(session_id.unwrap(), scope))
    } else {
        response_state::reset(session_id);
        None
    };
    let mut request = body.clone();
    if let Some(state) = &lease {
        if let Some(prior) = state.checkpoint.as_ref().filter(|_| !state.disabled) {
            let input = body["input"].as_array().unwrap();
            if input.len() > prior.prefix_len && fingerprint(&&input[..prior.prefix_len]) == prior.prefix {
                request["previous_response_id"] = json!(prior.id);
                request["input"] = json!(input[prior.prefix_len..]);
            }
        }
    }
    let incremental = automatic && request.get("previous_response_id").is_some();
    let mut meta = ResponsesMeta::default();
    let mut outcome = stream_responses_once(http, model, api_key, request, session_id, cancel, on_event, &mut meta).await;
    let rejected = incremental && meta.reference_rejected;
    if rejected && !meta.generated && !cancel.load(Ordering::SeqCst) {
        // Exactly one full retry, before any generated output/tool can have escaped.
        on_event(StreamEvent::RetryBoundary);
        meta = ResponsesMeta::default();
        outcome = stream_responses_once(http, model, api_key, body.clone(), session_id, cancel, on_event, &mut meta).await;
    }
    if cancel.load(Ordering::SeqCst) {
        let mut aborted = StreamResult::empty();
        aborted.stop_reason = "aborted".into();
        outcome = Ok(aborted);
    }
    if let Some(state) = lease.take() {
        let disabled = state.disabled || rejected;
        let checkpoint = outcome.as_ref().ok().filter(|result| !disabled && meta.replayable
            && matches!(result.stop_reason.as_str(), "stop" | "toolUse") && result.error_message.is_none()
            && result.content.iter().any(|p| p["type"] == "toolCall" || p["text"].as_str().is_some_and(|s| !s.trim().is_empty())))
            .and_then(|result| meta.id.as_ref().map(|id| {
                let mut prefix = body["input"].as_array().unwrap().clone();
                // Compare with precisely the replay representation used by the next turn, not
                // raw server output (which contains status/annotations absent from history).
                prefix.extend(responses_input(&[json!({"role":"assistant", "content":result.content,
                    "model":model.id, "provider":model.provider, "api":model.api})], model));
                Checkpoint { id: id.clone(), prefix_len: prefix.len(), prefix: fingerprint(&prefix) }
            }));
        state.finish(checkpoint, disabled);
    }
    if let Ok(result) = &outcome {
        if result.stop_reason == "toolUse" {
            // Responses tools are committed only after a complete, validated stream. turn's
            // early-result reconciliation consumes these same IDs, so each tool runs once.
            for part in result.content.iter().filter(|p| p["type"] == "toolCall") {
                let full_id = part["id"].as_str().unwrap_or_default();
                let call_id = full_id.split('|').next().unwrap_or(full_id);
                if meta.speculative_emitted_call_ids.contains(call_id) {
                    continue;
                }
                on_event(StreamEvent::ToolCallDone { id: full_id.into(),
                    name: part["name"].as_str().unwrap().into(), arguments: part["arguments"].clone() });
            }
        }
    }
    if cancel.load(Ordering::SeqCst) {
        response_state::reset(session_id);
        let mut aborted = StreamResult::empty();
        aborted.stop_reason = "aborted".into();
        return Ok(aborted);
    }
    outcome
}

#[derive(Default)]
struct ResponsesMeta {
    id: Option<String>,
    generated: bool,
    reference_rejected: bool,
    replayable: bool,
    speculative_emitted_call_ids: std::collections::HashSet<String>,
}

fn response_reference_rejected(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("previous_response_id") || error.contains("response_not_found")
        || error.contains("previous_response_not_found")
}

async fn stream_responses_once(
    http: &reqwest::Client,
    model: &ResolvedModel,
    api_key: &str,
    body: Value,
    session_id: Option<&str>,
    cancel: &Arc<AtomicBool>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
    meta: &mut ResponsesMeta,
) -> Result<StreamResult, String> {
    let declared_tools: std::collections::HashSet<String> = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let url = crate::lyra_complete::join_url(&model.base_url, "responses");
    let mut response = post_stream(http, &url, model, api_key, session_id, body, cancel).await.map_err(|error| {
        meta.reference_rejected = ["HTTP 400", "HTTP 404", "HTTP 422"].iter().any(|s| error.starts_with(s))
            && response_reference_rejected(&error);
        error
    })?;
    let mut raw=begin_raw_response(&response,model,api_key,session_id);
    let mut result = StreamResult::empty();
    let mut calls: Vec<ToolCallAccum> = Vec::new();
    let mut call_indices = HashMap::new();
    let mut terminal = false;
    let mut provider_finish=None;
    let mut authoritative_output = false;
    let mut completed_items = std::collections::BTreeMap::new();
    let received = read_responses_data(&mut response, cancel, &mut raw, |data| {
        if data.is_empty() { on_event(StreamEvent::Activity); return Ok(SseProgress::Continue); }
        let value: Value = serde_json::from_str(data).map_err(|_| "provider stream error: invalid Responses JSON")?;
        if let Some(actual) = value.pointer("/response/model").or_else(|| value.get("model")).and_then(Value::as_str) {
            on_event(StreamEvent::ActualModel(actual.to_string()));
        }
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind.starts_with("response.output_") || kind.starts_with("response.function_call_")
            || kind.starts_with("response.reasoning") || matches!(kind, "response.text.delta" | "response.refusal.delta") {
            meta.generated = true;
        }
        match kind {
            "response.output_text.delta" | "response.text.delta" | "response.refusal.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    push_delta(&mut result, "text", delta, on_event);
                }
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning.delta" => {
                let delta = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .or_else(|| value.pointer("/delta/text").and_then(Value::as_str));
                if let Some(delta) = delta {
                    push_delta(&mut result, "thinking", delta, on_event);
                }
            }
            "response.output_item.added" => {
                let item = value.get("item").cloned().unwrap_or(Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    on_event(StreamEvent::ToolCallStart);
                    calls.push(ToolCallAccum {
                        id: item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .or_else(|| item.get("id").and_then(Value::as_str))
                            .unwrap_or_default()
                            .into(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        arguments: item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        ..Default::default()
                    });
                    call_indices.insert(value.get("output_index").and_then(Value::as_u64).unwrap_or(0), calls.len() - 1);
                }
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                if let Some(&index) = call_indices.get(&value.get("output_index").and_then(Value::as_u64).unwrap_or(0)) {
                    if let Some(delta) = value.get(if kind.ends_with(".done") { "arguments" } else { "delta" }).and_then(Value::as_str) {
                        if kind.ends_with(".done") {
                            calls[index].arguments = delta.to_string();
                        } else {
                            calls[index].arguments.push_str(delta);
                        }
                    }
                }
            }
            "response.reasoning_summary_part.done" => {
                push_delta(&mut result, "thinking", "\n\n", on_event);
            }
            "response.output_item.done" => {
                let item = value.get("item").cloned().unwrap_or(Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let full_id = match item.get("id").and_then(Value::as_str) {
                        Some(id) if id != call_id => format!("{call_id}|{id}"),
                        _ => call_id.to_string(),
                    };
                    let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                    let raw_args = item.get("arguments").and_then(Value::as_str).unwrap_or("{}");
                    // Safety guardrail (`B7`): mid-stream `ToolCallDone` is strictly restricted to
                    // declared `is_speculative_readonly` tools and reconciled against `response.completed`.
                    if !call_id.is_empty() && !name.is_empty() && declared_tools.contains(name) {
                        if let Ok(parsed_args) = serde_json::from_str::<Value>(raw_args) {
                            if parsed_args.is_object()
                                && parsed_args.get("__invalidJson").is_none()
                                && crate::lyra::turn::is_speculative_readonly(name, &parsed_args)
                                && meta.speculative_emitted_call_ids.insert(call_id.to_string())
                            {
                                on_event(StreamEvent::ToolCallDone {
                                    id: full_id,
                                    name: name.to_string(),
                                    arguments: parsed_args,
                                });
                            }
                        }
                    }
                }
                completed_items.insert(value.get("output_index").and_then(Value::as_u64).unwrap_or(0), item);
            }
            "response.completed" | "response.incomplete" => {
                provider_finish=Some(if kind=="response.completed"{"completed"}else{"incomplete"});
                terminal = true;
                if kind == "response.completed" {
                    if value.pointer("/response/status").and_then(Value::as_str).is_some_and(|s| s != "completed") {
                        return Err("provider stream error: inconsistent Responses terminal status".into());
                    }
                    meta.id = response_id(&value["response"]);
                }
                if let Some(output) = value.pointer("/response/output").and_then(Value::as_array) {
                    // Even [] is authoritative; never execute stale output_item.done calls.
                    authoritative_output = true;
                    meta.replayable = replayable_response_output(output);
                    completed_items = output.iter().cloned().enumerate().map(|(i, v)| (i as u64, v)).collect();
                }
                if value.pointer("/response/store") == Some(&Value::Bool(false)) { meta.id = None; }
                if let Some(usage) = value.pointer("/response/usage") {
                    result.usage = responses_usage(usage);
                    on_event(StreamEvent::Usage(result.usage.clone()));
                }
                if kind == "response.incomplete" {
                    result.stop_reason = "length".into();
                }
            }
            "response.failed" | "error" => {
                provider_finish=Some("failed");
                if let Some(usage) = value.pointer("/response/usage").filter(|usage| usage.is_object()) {
                    on_event(StreamEvent::Usage(responses_usage(usage)));
                }
                meta.reference_rejected = response_reference_rejected(&value.to_string());
                let message = value
                    .pointer("/response/error/message")
                    .or_else(|| value.pointer("/error/message"))
                    .or_else(|| value.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("provider stream error");
                return Err(format!("provider 错误：{message}"));
            }
            _ => {
                // 非流式整包回退
                if value.get("output").is_some() || value.get("output_text").is_some() {
                    terminal = true;
                    provider_finish=Some(match value["status"].as_str(){Some("completed")=>"completed",Some("incomplete")=>"incomplete",Some("failed")=>"failed",Some("cancelled")=>"cancelled",_=>"other"});
                    meta.generated = true;
                    if value["status"] == "completed" {
                        if value["store"] != false { meta.id = response_id(&value); }
                        meta.replayable = value["output"].as_array().is_some_and(|output| replayable_response_output(output));
                    } else if !matches!(value["status"].as_str(), Some("incomplete" | "failed" | "cancelled")) {
                        return Err("provider stream error: Responses object missing terminal status".into());
                    }
                    parse_responses_object(&value, &mut result, &mut calls);
                    if result.usage.is_object() { on_event(StreamEvent::Usage(result.usage.clone())); }
                }
            }
        }
        Ok(if terminal { SseProgress::Done } else { SseProgress::Continue })
    })
    .await;
    raw.provider_finish(provider_finish);
    let cancelled=received?;
    if cancelled || cancel.load(Ordering::SeqCst) {
        result.content.retain(|p| p["type"] != "toolCall");
        result.stop_reason = "aborted".into();
        raw.finish(&result.stop_reason,&result.content);
        return Ok(result);
    }
    if !terminal {
        return Err("provider stream error: Responses 流在终止事件之前结束".into());
    }
    if !authoritative_output && calls.len() > completed_items.values().filter(|item| item["type"] == "function_call").count() {
        return Err("provider stream error: Responses tool output missing completion".into());
    }
    if authoritative_output || !completed_items.is_empty() {
        result.content.clear();
        calls.clear();
        parse_responses_object(&json!({"output": completed_items.into_values().collect::<Vec<_>>()}), &mut result, &mut calls);
    }
    finalize_tool_calls(calls, &mut result);
    if matches!(result.stop_reason.as_str(), "length" | "error") {
        result.content.retain(|p| p["type"] != "toolCall");
    }
    let mut seen = HashMap::new();
    let mut unique = Vec::new();
    for part in result.content.drain(..) {
        if part["type"] == "toolCall" {
            let id = part["id"].as_str().filter(|s| !s.is_empty()).ok_or("Responses tool call missing ID")?;
            if !part["name"].as_str().is_some_and(|s| !s.is_empty()) || !part["arguments"].is_object()
                || part["arguments"].get("__invalidJson").is_some() {
                return Err("Responses tool call has invalid name or arguments".into());
            }
            let call_id = id.split('|').next().unwrap();
            if let Some(prior) = seen.insert(call_id.to_string(), part.clone()) {
                if prior != part { return Err("Responses tool call has conflicting duplicate ID".into()); }
                continue;
            }
        }
        unique.push(part);
    }
    result.content = unique;
    if result.stop_reason.is_empty() {
        result.stop_reason = if seen.is_empty() { "stop" } else { "toolUse" }.into();
    }
    raw.finish(&result.stop_reason,&result.content);
    Ok(result)
}

fn begin_raw_response(response:&reqwest::Response,model:&ResolvedModel,key:&str,session:Option<&str>) -> super::raw_provider::Capture {
    let kind=if response.headers().get("content-type").and_then(|h|h.to_str().ok())
        .is_some_and(|h|h.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")){"json"}else{"sse"};
    super::raw_provider::Capture::begin(model,key,session,kind,response.status().as_u16())
}

async fn read_responses_data(
    response: &mut reqwest::Response,
    cancel: &Arc<AtomicBool>,
    raw: &mut super::raw_provider::Capture,
    mut on_data: impl FnMut(&str) -> Result<SseProgress, String>,
) -> Result<bool, String> {
    if !response.headers().get("content-type").and_then(|h| h.to_str().ok())
        .is_some_and(|h| h.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")) {
        return read_sse(response, cancel, false, raw, on_data).await;
    }
    let mut bytes = Vec::new();
    loop {
        let chunk = tokio::select! {
            _ = wait_cancelled(cancel) => return Ok(true),
            chunk = tokio::time::timeout(SSE_IDLE_TIMEOUT, response.chunk()) =>
                chunk.map_err(|_| "provider Responses JSON timeout")?.map_err(|_| "provider Responses JSON read error")?,
        };
        let Some(chunk) = chunk else { raw.eof();break; };
        raw.observe(&chunk);
        on_data("")?;
        if bytes.len() + chunk.len() > 32 * 1024 * 1024 { return Err("provider Responses JSON exceeds 32 MiB".into()); }
        bytes.extend_from_slice(&chunk);
    }
    match on_data(std::str::from_utf8(&bytes).map_err(|_| "provider Responses JSON invalid UTF-8")?)? {
        SseProgress::Done=>raw.terminal(),
        SseProgress::Recoverable=>raw.finish_candidate(),
        SseProgress::Continue=>{},
    }
    Ok(cancel.load(Ordering::SeqCst))
}

fn replayable_response_output(output: &[Value]) -> bool {
    // Server-only output types (hosted tools, audio, etc.) are not preserved in Lyra history.
    // Do not attach hidden context that a later full replay could not reconstruct.
    output.iter().all(|item| match item["type"].as_str() {
        Some("reasoning" | "function_call") => true,
        Some("message") => item["content"].as_array().is_some_and(|parts| parts.iter().all(|p| p["type"] == "output_text" || p["type"] == "refusal")),
        _ => false,
    })
}

fn response_id(response: &Value) -> Option<String> {
    response["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 512).map(str::to_owned)
}

fn parse_responses_object(
    value: &Value,
    result: &mut StreamResult,
    _calls: &mut Vec<ToolCallAccum>,
) {
    let items: Vec<Value> = if let Some(output) = value.get("output").and_then(Value::as_array) {
        output.clone()
    } else {
        vec![value.clone()]
    };
    for item in items {
        match item.get("type").and_then(Value::as_str) {
            Some("reasoning") => {
                let text = item.get("summary").or_else(|| item.get("content"))
                    .and_then(Value::as_array).into_iter().flatten()
                    .filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n\n");
                result.content.push(json!({"type":"thinking", "thinking":text,
                    "thinkingSignature": serde_json::to_string(&item).unwrap()}));
            }
            Some("message") => {
                let text = item.get("content").and_then(Value::as_array).into_iter().flatten()
                    .filter_map(|p| p.get("text").or_else(|| p.get("refusal")).and_then(Value::as_str))
                    .collect::<Vec<_>>().join("");
                let mut signature = json!({"v":1, "id":item["id"]});
                if let Some(phase) = item.get("phase") {
                    signature["phase"] = phase.clone();
                }
                result.content.push(json!({"type":"text", "text":text,
                    "textSignature":serde_json::to_string(&signature).unwrap()}));
            }
            Some("function_call") => {
                let call_id = item.get("call_id").or_else(|| item.get("id")).and_then(Value::as_str).unwrap_or_default();
                let id = match item.get("id").and_then(Value::as_str) {
                    Some(id) if id != call_id => format!("{call_id}|{id}"),
                    _ => call_id.to_string(),
                };
                let arguments = item.get("arguments").and_then(Value::as_str).unwrap_or("{}");
                result.content.push(json!({"type":"toolCall", "id":id, "name":item["name"],
                    "arguments":serde_json::from_str::<Value>(arguments).unwrap_or_else(|_| json!({"__invalidJson":arguments}))}));
            }
            _ => {}
        }
    }
    if value.get("output").is_none() {
        if let Some(text) = value.get("output_text").and_then(Value::as_str) {
            result.content.push(json!({"type":"text", "text":text}));
        }
    }
    match value.get("status").and_then(Value::as_str) {
        Some("incomplete") => result.stop_reason = "length".into(),
        Some("failed" | "cancelled") => {
            result.stop_reason = "error".into();
            result.error_message = Some(value.pointer("/error/message").and_then(Value::as_str).unwrap_or("Responses request failed").into());
        }
        _ => {}
    }
    if let Some(usage) = value.get("usage") {
        result.usage = responses_usage(usage);
    }
}

/// 传输层瞬时错误（与 prompt::is_retryable_provider_error 互补），turn 循环据此重试。
pub(crate) fn is_retryable_stream_error(error: &str) -> bool {
    if super::prompt::is_non_retryable_provider_error(error)
        || super::prompt::is_context_window_error(error)
        || super::prompt::is_output_length_error(error)
    {
        return false;
    }
    let message = error.to_lowercase();
    [
        "error decoding response body",
        "读取响应流失败",
        "unexpected eof",
        "connection reset",
        "connection closed",
        "connection error",
        "broken pipe",
        "incomplete message",
        "stream error",
        "request failed",
        "请求失败",
        "timeout",
        "timed out",
        "响应头等待超过",
        // SSE 空闲由 bridge 做“无新用户消息的继续”重试，避免这里与外层叠加。
        "http 429",
        "too many requests",
        "rate limit",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "http 520",
        "http 521",
        "http 522",
        "http 523",
        "http 524",
        "http2",
        "http/2",
    ]
    .iter()
    .any(|fragment| message.contains(fragment))
}

async fn stream_chat_once(
    http: &reqwest::Client,
    model: &ResolvedModel,
    api_key: &str,
    thinking_level: Option<&str>,
    system_prompt: &str,
    messages: &[Value],
    tools: &[Tool],
    session_id: Option<&str>,
    // 仅 OpenAI 系协议（completions/responses）的有效缓存路由键；None = 用 session_id。
    cache_key: Option<&str>,
    cancel: &Arc<AtomicBool>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<StreamResult, String> {
    // 提示词增强档位只用于客户端，上游使用标准思考强度。
    let thinking_level = thinking_level.map(|level| super::config::boosted_effort(level).unwrap_or(level));
    if model.api == "agy-acp" {
        response_state::reset(session_id);
        return super::agy_acp_provider::stream(model, thinking_level, system_prompt, messages, tools, session_id, cancel, on_event).await;
    }
    // Switching a Lyra conversation to another provider closes its own AGY worker.
    super::agy_acp_provider::reset(session_id);

    if model.api != "openai-responses" { response_state::reset(session_id); }
    let (mut body, field) = match model.api.as_str() {
        "codebuddy" | "openai-completions" =>
            (completions_body(model, system_prompt, messages, tools, thinking_level, session_id), model.max_tokens_field),
        "openai-responses" => (responses_body(model, system_prompt, messages, tools, thinking_level, session_id), "max_output_tokens"),
        "anthropic-messages" => (anthropic_body(model, system_prompt, messages, tools, thinking_level), "max_tokens"),
        other => return Err(format!("Lyra 暂不支持协议 {other}")),
    };
    // OpenAI 系协议（含本地订阅转发）的缓存路由键可以和 session_id 解耦：
    // 分身 用自己的会话占用 response_state，但锁父会话的 prompt_cache_key。
    if let Some(key) = cache_key.and_then(clamp_prompt_cache_key) {
        if matches!(model.api.as_str(), "codebuddy" | "openai-completions" | "openai-responses") {
            body["prompt_cache_key"] = json!(key);
        }
    }
    ensure_output_budget(&body, model, field)?;
    match model.api.as_str() {
        "codebuddy" => super::codebuddy_provider::stream(&native_transport_model(model), api_key, body, session_id, cancel, on_event).await,
        "openai-completions" => stream_completions(http, model, api_key, body, session_id, cancel, on_event).await,
        "openai-responses" => stream_responses(http, model, api_key, body, session_id, cancel, on_event).await,
        "anthropic-messages" => {
            match stream_anthropic(http, model, api_key, body, session_id, cancel, on_event).await {
                // 签名绑定原会话前缀：工具列表/系统提示变化或分身 fork 后会被 400 拒绝。
                // 400 发生在流开始前，去掉签名（思考降级为文本）重发一次即可。
                // ponytail: 历史里的旧签名不改写，受影响会话每次请求多一次快速 400；需要时可按工具指纹预先剔除。
                Err(error) if error.contains("Invalid `signature`") => {
                    on_event(StreamEvent::RetryBoundary);
                    let body = anthropic_body(model, system_prompt, &unsigned_thinking(messages), tools, thinking_level);
                    stream_anthropic(http, model, api_key, body, session_id, cancel, on_event).await
                }
                outcome => outcome,
            }
        }
        other => Err(format!("Lyra 暂不支持协议 {other}")),
    }
}

/// Lyra 共享 HTTP 客户端：跟随系统代理（环境变量 / 平台代理设置），复用连接池。
pub(crate) fn http_client() -> reqwest::Client {
    cached_client(false)
}

/// 本地登录/订阅反代专用：同样跟随系统代理，但不跟随重定向。
pub(super) fn local_api_client() -> reqwest::Client {
    cached_client(true)
}

/// reqwest 只在建客户端时读一次系统代理，而用户会在运行中开关代理软件；
/// 因此按代理设置指纹缓存客户端，设置一变下一次请求就用新设置（旧客户端由在途请求自然回收）。
fn cached_client(local_login: bool) -> reqwest::Client {
    static CACHE: OnceLock<Mutex<[Option<(String, reqwest::Client)>; 2]>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new([None, None]))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let slot = &mut cache[usize::from(local_login)];
    let fingerprint = system_proxy_fingerprint();
    if let Some((cached, client)) = slot {
        if *cached == fingerprint {
            return client.clone();
        }
    }
    let client = build_client(local_login);
    *slot = Some((fingerprint, client.clone()));
    client
}

/// 影响 reqwest 系统代理判定的设置：环境变量 + 平台代理设置。
fn system_proxy_fingerprint() -> String {
    const ENV: [&str; 9] = [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy", "REQUEST_METHOD",
    ];
    let mut parts = ENV.map(|key| format!("{key}={:?}", std::env::var_os(key)));
    #[cfg(windows)]
    {
        parts[0].push_str(&format!("\n{:?}", crate::path_env::windows_system_proxy()));
    }
    #[cfg(target_os = "macos")]
    {
        // 复用 reqwest 的系统代理解析，覆盖 macOS 运行时修改的 HTTP/HTTPS 主机和端口。
        parts[0].push_str(&format!("\n{:?}", hyper_util::client::proxy::matcher::Matcher::from_system()));
    }
    parts.join("\n")
}

fn build_client(local_login: bool) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .pool_max_idle_per_host(4)
        .tcp_keepalive(std::time::Duration::from_secs(20));
    // Local login/subscription endpoints must never replay credentials after a redirect.
    if local_login { builder = builder.redirect(reqwest::redirect::Policy::none()); }
    builder.build().expect("Lyra HTTP client")
}

fn local_auth_error(source: &str, status: reqwest::StatusCode) -> String {
    let hint = if matches!(status.as_u16(), 401 | 403) { "；请在对应 CLI 检查登录及订阅权限后重试" } else { "" };
    format!("{source} 订阅反代 HTTP {}{hint}", status.as_u16())
}

fn local_auth_model(model: &ResolvedModel, headers: Map<String, Value>) -> Result<ResolvedModel, String> {
    let source = model.local_auth.as_deref().ok_or("缺少本地登录来源")?;
    if source == "claude-code" && matches!(model.id.strip_suffix("[1m]").unwrap_or(&model.id), "sonnet" | "opus" | "opusplan" | "haiku") {
        return Err("Claude Code 模型别名尚未解析；请在 Lyra 设置中获取模型列表后重试".into());
    }
    let mut model = model.clone();
    model.base_url = super::local_auth::endpoint(source)?.into();
    model.api = if source == "codex" { "openai-responses" } else { "anthropic-messages" }.into();
    // 认证只发往固定上游，不继承第三方路由、Host、Authorization 或模型覆盖的 headers。
    model.headers = headers;
    model.session_affinity_headers = source == "codex";
    model.session_affinity_format = "openai".into();
    model.supports_long_cache_retention = false;
    Ok(model)
}

/// Optional per-request routing. Ordinary callers use None; an explicit AGY
/// material-stage attempt is owned by the turn's bounded overflow recovery.
#[derive(Default)]
pub(crate) struct StreamChatOptions<'a> {
    /// OpenAI completions/responses cache routing key. None uses session_id.
    pub(crate) cache_key: Option<&'a str>,
    pub(super) allow_material_staging: bool,
}

/// 一次流式模型调用，不在此重试：重试统一由 turn 循环按退避处理。取消时返回 stop_reason = aborted。
pub async fn stream_chat(
    http: &reqwest::Client,
    model: &ResolvedModel,
    api_key: &str,
    thinking_level: Option<&str>,
    system_prompt: &str,
    messages: &[Value],
    tools: &[Tool],
    session_id: Option<&str>,
    options: Option<StreamChatOptions<'_>>,
    cancel: &Arc<AtomicBool>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<StreamResult, String> {
    let StreamChatOptions { cache_key, allow_material_staging } = options.unwrap_or_default();
    // Local subscription transports never participate in stored HTTP continuation.
    if model.local_auth.is_some() || cancel.load(Ordering::SeqCst) { response_state::reset(session_id); }
    // 每次调用读取 CLI 当前登录，工具往返和长会话不会持有已经被 CLI 轮换的 token。
    let local;
    let credentials;
    let (model, api_key) = if let Some(source) = &model.local_auth {
        let source = source.clone();
        credentials = tokio::select! {
            result = tokio::task::spawn_blocking(move || super::local_auth::credentials(&source, &super::config::process_env())) =>
                result.map_err(|_| "读取本地登录失败")??,
            _ = wait_cancelled(cancel) => { let mut result = StreamResult::empty(); result.stop_reason = "aborted".into(); return Ok(result); }
        };
        local = local_auth_model(model, credentials.headers)?;
        (&local, credentials.key.as_str())
    } else { (model, api_key) };
    // 订阅反代不跟随重定向；普通 API 使用调用方传入的客户端。
    let local_http;
    let http = if model.local_auth.is_some() {
        local_http = local_api_client();
        &local_http
    } else { http };
    let mut meter = (model.api != "agy-acp").then(||crate::usage::RequestMeter::new(model));
    let mut text_guard = RepetitionGuard::default();
    let mut thinking_guard = RepetitionGuard::default();
    let mut repetitive = false;
    let repetition = tokio::sync::Notify::new();
    let result = {
        let mut guarded = |event| {
            if let StreamEvent::Usage(usage) = &event { if let Some(m)=meter.as_mut(){m.observe(usage);} return; }
            if matches!(event, StreamEvent::RetryBoundary) { if meter.is_some(){meter=Some(crate::usage::RequestMeter::new(model));} return; }
            if let StreamEvent::ActualModel(id) = &event { if let Some(m)=meter.as_mut(){m.set_model(id);} return; }
            if repetitive { return; }
            repetitive = match &event {
                StreamEvent::TextDelta(delta) => text_guard.push(delta),
                StreamEvent::ThinkingDelta(delta) => thinking_guard.push(delta),
                _ => false,
            };
            if repetitive { repetition.notify_one(); } else { on_event(event); }
        };
        tokio::select! {
            biased;
            _ = repetition.notified() => Err(REPETITIVE_OUTPUT_ERROR.into()),
            result = async {
                if allow_material_staging && model.api=="agy-acp" {
                    response_state::reset(session_id);
                    let effort=thinking_level.map(|level|super::config::boosted_effort(level).unwrap_or(level));
                    super::agy_acp_provider::stream_staged(model,effort,system_prompt,messages,tools,session_id,cancel,&mut guarded).await
                }else{
                    stream_chat_once(http,model,api_key,thinking_level,system_prompt,messages,tools,session_id,cache_key,cancel,&mut guarded).await
                }
            } => result,
        }
    };
    if let (Ok(result),Some(m)) = (&result,meter.as_mut()) {
        m.complete(&result.usage, !matches!(result.stop_reason.as_str(), "aborted" | "error"));
    }
    // 同一网络块可能同时含重复输出和成功终态，不能让后者覆盖熔断。
    let result = if repetitive { Err(REPETITIVE_OUTPUT_ERROR.into()) } else { result };
    if result.as_ref().map_or(true, |result| matches!(result.stop_reason.as_str(), "aborted" | "error" | "length")) {
        response_state::reset(session_id);
    }
    match result {
        Err(_) if cancel.load(Ordering::SeqCst) => {
            let mut result = StreamResult::empty();
            result.stop_reason = "aborted".into();
            Ok(result)
        }
        Ok(mut result) => {
            // 三种协议共用出口：思考不是答复。交给 turn 有限重试，
            // 保留 usage 和原始内容，且不覆盖取消或 provider 的明确错误。
            if !matches!(result.stop_reason.as_str(), "aborted" | "error")
                && result.error_message.is_none()
                && !result.content.iter().any(|part| match part["type"].as_str() {
                    Some("text") => part["text"].as_str().is_some_and(|s| !s.trim().is_empty()),
                    Some("toolCall") => part["name"].as_str().is_some_and(|s| !s.trim().is_empty()),
                    _ => false,
                })
            {
                result.error_message = Some(format!(
                    "provider returned no actionable output: 模型未返回正文或工具调用（可能仅有思考内容，stop_reason={}）",
                    result.stop_reason
                ));
                result.stop_reason = "error".into();
                response_state::reset(session_id);
            }
            Ok(result)
        }
        outcome => outcome,
    }
}

// ---------- anthropic-messages ----------

/// 从 claude-opus-4-6 / claude-sonnet-4.6 / claude-5-fable / claude-3-5-sonnet 等 ID 取 (主, 次) 版本；
/// 日期后缀（claude-sonnet-4-20250514）不算次版本。
fn claude_version(id: &str) -> Option<(u32, u32)> {
    let id = id.to_ascii_lowercase();
    let rest = &id[id.find("claude")? + 6..];
    let mut parts = rest.split(['-', '.', '_']).filter(|p| !p.is_empty()).skip_while(|p| !p.as_bytes()[0].is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().and_then(|p| p.parse().ok()).filter(|m| *m < 100).unwrap_or(0);
    Some((major, minor))
}

fn anthropic_thinking_budget(level: Option<&str>, max_output_tokens: u64) -> Option<u64> {
    if max_output_tokens <= 1024 {
        return None;
    }
    let budget = match level.unwrap_or("medium") {
        "off" | "none" => return None,
        "minimal" => 1024,
        "low" => 4096,
        "medium" => 16384,
        "high" => 32768,
        "xhigh" | "max" => 65536,
        _ => 16384,
    };
    // Anthropic 要求 max_tokens > budget_tokens。
    let cap = max_output_tokens.saturating_sub(1024).max(1024).min(max_output_tokens - 1);
    Some(budget.min(cap))
}

/// 去掉 assistant 思考块的签名，让 anthropic_messages 按无签名路径降级回放。
fn unsigned_thinking(messages: &[Value]) -> Vec<Value> {
    let mut messages = messages.to_vec();
    for message in &mut messages {
        if message["role"] != "assistant" {
            continue;
        }
        for block in message.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(block) = block.as_object_mut().filter(|b| b.get("type").and_then(Value::as_str) == Some("thinking")) {
                block.remove("thinkingSignature");
            }
        }
    }
    messages
}

fn anthropic_messages(messages: &[Value], model: &ResolvedModel) -> Vec<Value> {
    let mut attachment_budget = super::attachments::REQUEST_BYTES;
    let mut out: Vec<Value> = Vec::new();
    let mut screenshots: Vec<Value> = Vec::new();
    let embeds = wire_image_embeds(messages, model);
    // 并行工具的 tool_result 必须连续排在同一条 user 消息开头，截图只能跟在全部结果之后。
    let flush = |out: &mut Vec<Value>, screenshots: &mut Vec<Value>| {
        if let Some(content) = out.last_mut().and_then(|m| m["content"].as_array_mut()) {
            content.append(screenshots);
        }
    };
    for (index, message) in messages.iter().enumerate() {
        if message.get("role").and_then(Value::as_str) != Some("toolResult") {
            flush(&mut out, &mut screenshots);
        }
        match message.get("role").and_then(Value::as_str) {
            Some("user") => {
                let mut parts = Vec::new();
                if let Some(content) = message.get("content") {
                    if let Some(text) = content.as_str() {
                        parts.push(json!({ "type": "text", "text": text }));
                    } else if let Some(blocks) = content.as_array() {
                        for block in blocks {
                            match block.get("type").and_then(Value::as_str) {
                                Some("text") => parts.push(super::attachments::text_or_native(block, model, &mut attachment_budget, "anthropic-messages")),
                                Some("image") if model.supports_images => parts.push(json!({
                                    "type": "image",
                                    "source": {
                                        "type": "base64",
                                        "media_type": block.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                        "data": block.get("data").and_then(Value::as_str).unwrap_or_default(),
                                    }
                                })),
                                Some("image" | "image_url") if !model.supports_images => parts.push(json!({
                                    "type": "text",
                                    "text": "[历史图片已省略：当前模型不支持图片输入]"
                                })),
                                _ => {}
                            }
                        }
                    }
                }
                if !parts.is_empty() {
                    out.push(json!({ "role": "user", "content": parts }));
                }
            }
            Some("assistant") => {
                let content = message
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut parts = Vec::new();
                for block in &content {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let text = block
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !text.is_empty() {
                                parts.push(json!({ "type": "text", "text": text }));
                            }
                        }
                        Some("toolCall") => parts.push(json!({
                            "type": "tool_use",
                            "id": replay_tool_id(block.get("id").and_then(Value::as_str).unwrap_or_default()),
                            "name": block.get("name").and_then(Value::as_str).unwrap_or_default(),
                            "input": block.get("arguments").cloned().unwrap_or_else(|| json!({})),
                        })),
                        Some("thinking") => {
                            let text = block["thinking"].as_str().unwrap_or_default();
                            let signature = block["thinkingSignature"].as_str().unwrap_or_default();
                            // 与 pi 一致：仅同模型的签名可回放；跨模型或中断的思考降级为文本。
                            let same_model = message["api"].as_str() == Some(model.api.as_str())
                                && message["provider"].as_str() == Some(model.provider.as_str())
                                && message["model"].as_str() == Some(model.id.as_str());
                            if same_model && !signature.trim().is_empty() {
                                parts.push(if block["redacted"] == true {
                                    json!({ "type": "redacted_thinking", "data": signature })
                                } else {
                                    json!({ "type": "thinking", "thinking": text, "signature": signature })
                                });
                            } else if same_model && model.thinking_format.as_deref() == Some("minimax") && block["redacted"] != true {
                                parts.push(json!({ "type": "thinking", "thinking": text }));
                            } else if block["redacted"] != true && !text.trim().is_empty() {
                                parts.push(json!({ "type": "text", "text": text }));
                            }
                        }
                        _ => {}
                    }
                }
                if !parts.is_empty() {
                    out.push(json!({ "role": "assistant", "content": parts }));
                }
            }
            Some("toolResult") => {
                let is_error = message.get("isError").and_then(Value::as_bool) == Some(true);
                let (text, images) = tool_result_parts(message, model, &embeds[index]);
                // Keep references inside the final paired result, before screenshots.
                // A separate user message would interrupt signed thinking continuation.
                let mut content = vec![json!({"type":"text", "text":text})];
                content.extend(super::builtin_skill::references(message)
                    .map(|reference| json!({"type":"text", "text":reference})));
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": replay_tool_id(message.get("toolCallId").and_then(Value::as_str).unwrap_or_default()),
                    "content": content,
                    "is_error": is_error,
                });
                match out.last_mut().and_then(|m| m["content"].as_array_mut()) {
                    Some(content) if index > 0 && messages[index - 1]["role"] == "toolResult" => content.push(block),
                    _ => out.push(json!({ "role": "user", "content": [block] })),
                }
                if !images.is_empty() {
                    let header = screenshot_caption(message, &embeds[index]);
                    if images.len() == 1 {
                        let image = &images[0];
                        let caption = match image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            Some(c) => format!("{header}\n{c}"),
                            None => header,
                        };
                        screenshots.push(json!({ "type": "text", "text": caption }));
                        screenshots.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                "data": image.get("data").and_then(Value::as_str).unwrap_or_default(),
                            }
                        }));
                    } else {
                        screenshots.push(json!({ "type": "text", "text": header }));
                        for image in images {
                            if let Some(c) = image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                screenshots.push(json!({ "type": "text", "text": c }));
                            }
                            screenshots.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                                    "data": image.get("data").and_then(Value::as_str).unwrap_or_default(),
                                }
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    flush(&mut out, &mut screenshots);
    let tail_items = ephemeral_visual_window_items(messages, model);
    if !tail_items.is_empty() {
        let mut tail_blocks = Vec::new();
        for (header, images) in tail_items {
            if images.len() == 1 {
                let image = &images[0];
                let caption = match image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(c) => format!("{header}\n{c}"),
                    None => header,
                };
                tail_blocks.push(json!({ "type": "text", "text": caption }));
                tail_blocks.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                        "data": image.get("data").and_then(Value::as_str).unwrap_or_default(),
                    }
                }));
            } else {
                tail_blocks.push(json!({ "type": "text", "text": header }));
                for image in images {
                    if let Some(c) = image.get("caption").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        tail_blocks.push(json!({ "type": "text", "text": c }));
                    }
                    tail_blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": image.get("mimeType").and_then(Value::as_str).unwrap_or("image/png"),
                            "data": image.get("data").and_then(Value::as_str).unwrap_or_default(),
                        }
                    }));
                }
            }
        }
        if out.last().and_then(|m| m["role"].as_str()) == Some("user") {
            let last_msg = out.last_mut().unwrap();
            if let Some(text) = last_msg["content"].as_str().map(str::to_string) {
                last_msg["content"] = json!([{ "type": "text", "text": text }]);
            }
            if let Some(content) = last_msg["content"].as_array_mut() {
                let prefix_len = content.len();
                content.append(&mut tail_blocks);
                last_msg["_ephemeralStart"] = json!(prefix_len);
            }
        } else {
            out.push(json!({
                "role": "user",
                "content": tail_blocks,
                "_ephemeralStart": 0,
            }));
        }
    }
    out
}

fn anthropic_body(
    model: &ResolvedModel,
    system_prompt: &str,
    messages: &[Value],
    tools: &[Tool],
    thinking_level: Option<&str>,
) -> Value {
    let mut body = json!({
        // `[1m]` 是 Claude Code 的本地写法：真实 ID 不带它，改用 context-1m beta 头开启。
        "model": model.id.strip_suffix("[1m]").unwrap_or(&model.id),
        "max_tokens": model.max_output_tokens,
        "messages": anthropic_messages(messages, model),
        "stream": true,
    });
    let mut ephemeral_starts: Vec<Option<usize>> = Vec::new();
    if let Some(msgs) = body["messages"].as_array_mut() {
        for m in msgs {
            let start = m
                .as_object_mut()
                .and_then(|o| o.remove("_ephemeralStart"))
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            ephemeral_starts.push(start);
        }
    }
    if !system_prompt.is_empty() {
        body["system"] = json!([{
            "type": "text",
            "text": system_prompt,
        }]);
    }
    if !tools.is_empty() {
        let tool_defs: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(tool_defs);
    }
    // 与其它协议一致，厂商参数透传；显式 thinking/output_config 不被默认值覆盖。
    for (key, value) in &model.extra_options {
        if !client_only_option(key) { body[key] = value.clone(); }
    }
    // cacheRetention 是客户端策略，不是 Anthropic 请求字段。
    let retention = body.as_object_mut().unwrap().remove("cacheRetention");
    // 自动启用：支持长缓存的端点默认 1h，其它端点安全降级为短缓存。
    let retention = retention.as_ref().and_then(Value::as_str).unwrap_or("long");
    if retention != "none" {
        let mut cache = json!({ "type": "ephemeral" });
        let official = reqwest::Url::parse(&model.base_url).ok()
            .is_some_and(|url| url.host_str() == Some("api.anthropic.com"));
        if retention == "long" && model.local_auth.is_none() && (official || model.supports_long_cache_retention) {
            cache["ttl"] = json!("1h");
        }
        // 用 get_mut：`body["tools"]` 的 IndexMut 会插入 null，无工具请求（如摘要）就被拒为 tools must be an array。
        if let Some(last) = body.get_mut("system").and_then(Value::as_array_mut).and_then(|blocks| blocks.last_mut()) {
            last["cache_control"] = cache.clone();
        }
        if let Some(last) = body.get_mut("tools").and_then(Value::as_array_mut).and_then(|tools| tools.last_mut()) {
            last["cache_control"] = cache.clone();
        }
        // 充分利用 Anthropic 4 断点预算：
        // 1) EphemeralVisualWindow 模式下将末条断点精确打在临时视觉尾部之前的最后一个不可变前缀块上；
        // 2) Bucketed 模式下若发生过截图批淘汰，将第 3 断点锚定在首个活跃帧之前的稳定 user 边界；
        // 3) 双 user 轮且末条超过 20 blocks 时额外锚定首条 user，防止超出 Anthropic 20-block 回溯窗。
        let bucket_evict_anchor_wire_user: Option<usize> = if !is_ephemeral_visual_tail(model) {
            let embeds = tool_image_embeds(messages);
            let any_evicted = embeds.iter().flatten().any(|e| *e == Embed::Omit);
            if any_evicted {
                let first_active_mi = embeds
                    .iter()
                    .position(|row| row.iter().any(|e| *e == Embed::Image));
                first_active_mi.map(|mi| {
                    // Count how many wire `user` messages precede `mi` in `anthropic_messages`.
                    let mut ucount = 0usize;
                    for idx in 0..mi {
                        let role = messages[idx]["role"].as_str();
                        if role == Some("user")
                            || (role == Some("toolResult")
                                && (idx == 0 || messages[idx - 1]["role"] != "toolResult"))
                        {
                            ucount += 1;
                        }
                    }
                    ucount.saturating_sub(1)
                })
            } else {
                None
            }
        } else {
            None
        };

        if let Some(msgs) = body["messages"].as_array_mut() {
            let user_indices: Vec<usize> = msgs
                .iter()
                .enumerate()
                .filter(|(_, m)| matches!(m["role"].as_str(), Some("user" | "system")))
                .map(|(i, _)| i)
                .collect();
            let mark_at = |msg: &mut Value, cache_val: &Value, eph_start: Option<usize>| {
                if let Some(text) = msg["content"].as_str() {
                    msg["content"] = json!([{ "type": "text", "text": text }]);
                }
                if let Some(blocks) = msg["content"].as_array_mut() {
                    let target = match eph_start {
                        Some(0) => None,
                        Some(k) if k <= blocks.len() => blocks.get_mut(k - 1),
                        _ => blocks.last_mut(),
                    };
                    if let Some(block) = target {
                        if matches!(block["type"].as_str(), Some("text" | "image" | "tool_result")) {
                            block["cache_control"] = cache_val.clone();
                        }
                    }
                }
            };
            if user_indices.len() >= 3 {
                let prev_user_pos = bucket_evict_anchor_wire_user
                    .filter(|&pos| pos + 1 < user_indices.len())
                    .unwrap_or(user_indices.len() - 2);
                let prev_idx = user_indices[prev_user_pos];
                let eph = ephemeral_starts.get(prev_idx).copied().flatten();
                mark_at(&mut msgs[prev_idx], &cache, eph);
            } else if user_indices.len() == 2 {
                let last_u = user_indices[1];
                let last_blocks = msgs[last_u]["content"].as_array().map_or(1, Vec::len);
                if last_blocks > 20 || ephemeral_starts.get(last_u).copied().flatten() == Some(0) {
                    let first_u = user_indices[0];
                    let eph = ephemeral_starts.get(first_u).copied().flatten();
                    mark_at(&mut msgs[first_u], &cache, eph);
                }
            }
            if let Some(&last_idx) = user_indices.last() {
                if last_idx == msgs.len() - 1 {
                    let eph = ephemeral_starts.get(last_idx).copied().flatten();
                    mark_at(&mut msgs[last_idx], &cache, eph);
                }
            }
        }
    }
    let thinking_level = thinking_level.filter(|l| !matches!(*l, "off" | "none") || model.supports_thinking_toggle);
    let minimax = model.thinking_format.as_deref() == Some("minimax");
    if matches!(thinking_level, Some("off" | "none")) {
        body["thinking"] = json!({ "type": "disabled" });
    } else if minimax && model.reasoning {
            if thinking_level.is_some() || body.pointer("/thinking/type").is_none() {
                body["thinking"]["type"] = json!("adaptive");
            }
        if model.supports_reasoning_effort {
            if let Some(level) = thinking_level { body["output_config"]["effort"] = json!(level); }
        }
    } else if model.reasoning && body.get("thinking").is_none() {
        // 无模型能力目录时按 ID 里的版本号判断：Claude 4.6 起为 adaptive thinking。
        let adaptive = model.thinking_format.as_deref() == Some("anthropic")
            || claude_version(&model.id).is_some_and(|v| v >= (4, 6));
        if adaptive {
            body["thinking"] = json!({ "type": "adaptive" });
        } else if let Some(budget) = anthropic_thinking_budget(thinking_level, body["max_tokens"].as_u64().unwrap()) {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
        }
    }
    if !minimax && body["thinking"]["type"] == "adaptive" && body.pointer("/output_config/effort").is_none() {
        let effort = if model.thinking_format.as_deref() == Some("anthropic") {
            thinking_level.unwrap_or("high")
        } else if claude_version(&model.id).is_some_and(|v| v >= (4, 7)) {
            // 4.7 起 low/medium/high/xhigh/max 各档独立，不能折叠。
            match thinking_level.unwrap_or("high") { "minimal" => "low", level => level }
        } else { match thinking_level.unwrap_or("high") {
            "minimal" | "low" => "low",
            "medium" => "medium",
            "max" | "xhigh" if model.id.contains("opus") => "max",
            _ => "high",
        } };
        body["output_config"]["effort"] = json!(effort);
    }
    let thinking = matches!(body["thinking"]["type"].as_str(), Some("enabled" | "adaptive"));
    if thinking && !minimax {
        // pi 默认请求可见摘要；保留用户显式的 omitted，不展示加密签名。
        if body["thinking"].get("display").is_none() {
            body["thinking"]["display"] = json!("summarized");
        }
        // Anthropic extended thinking 不兼容采样参数，不能照搬 OpenAI 参数。
        body.as_object_mut().unwrap().remove("temperature");
        body.as_object_mut().unwrap().remove("top_p");
        body.as_object_mut().unwrap().remove("top_k");
    } else {
        if let Some(temperature) = model.temperature {
            body["temperature"] = json!(temperature);
            body.as_object_mut().unwrap().remove("top_p");
        } else if let Some(top_p) = model.top_p {
            body["top_p"] = json!(top_p);
        }
    }
    // OpenAI 的 flex/priority 不是 Anthropic 合法值，不能跨协议照搬。
    if let Some(tier @ ("auto" | "standard_only")) = model.service_tier.as_deref() {
        body["service_tier"] = json!(tier);
    }
    budget_output_tokens(&mut body, model, "max_tokens");
    if body["thinking"]["type"] == "enabled" {
        let max = body["max_tokens"].as_u64().unwrap();
        if max <= 1024 {
            body.as_object_mut().unwrap().remove("thinking");
        } else if let Some(budget) = body["thinking"]["budget_tokens"].as_u64() {
            body["thinking"]["budget_tokens"] = json!(budget.max(1024).min(max - 1));
        }
    }
    body
}

fn anthropic_usage(usage: &Value, out: &mut Value) {
    let get = |key: &str| usage.get(key).and_then(Value::as_u64);
    if let Some(input) = get("input_tokens") {
        out["input"] = json!(input);
        if out.get("cacheRead").is_none() { out["cacheUnknown"] = json!(get("cache_read_input_tokens").is_none()); }
    }
    if let Some(output) = get("output_tokens") {
        out["output"] = json!(output);
    }
    if let Some(cache_read) = get("cache_read_input_tokens") {
        out["cacheRead"] = json!(cache_read);
        out["cacheUnknown"] = json!(false);
    }
    if let Some(cache_write) = get("cache_creation_input_tokens") {
        out["cacheWrite"] = json!(cache_write);
    }
    let total = ["input", "output", "cacheRead", "cacheWrite"]
        .iter()
        .map(|key| out.get(key).and_then(Value::as_u64).unwrap_or(0))
        .sum::<u64>();
    out["totalTokens"] = json!(total);
}

fn map_anthropic_stop(
    reason: Option<&str>,
    has_tool_calls: bool,
    has_content: bool,
) -> (String, Option<String>) {
    match reason {
        Some("tool_use") => ("toolUse".into(), None),
        Some("end_turn") | Some("stop_sequence") => ("stop".into(), None),
        Some("max_tokens") => ("length".into(), None),
        None if has_tool_calls => ("toolUse".into(), None),
        None => ("stop".into(), None),
        // 未知 stop_reason：已产出内容时按 stop/toolUse 收尾，空响应才报错重试。
        Some(_) if has_tool_calls || has_content => (
            if has_tool_calls { "toolUse" } else { "stop" }.into(),
            None,
        ),
        Some(other) => (
            "error".into(),
            Some(format!("provider stop_reason: {other}")),
        ),
    }
}

async fn stream_anthropic(
    http: &reqwest::Client,
    model: &ResolvedModel,
    api_key: &str,
    body: Value,
    session_id: Option<&str>,
    cancel: &Arc<AtomicBool>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<StreamResult, String> {
    // Anthropic 约定 baseURL 不含版本段时追加 /v1（与官方 SDK 一致）。
    let base = model.base_url.trim_end_matches('/');
    let url = if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    };
    let oauth = model.local_auth.as_deref() == Some("claude-code") || api_key.starts_with("sk-ant-oat");
    let thinking_enabled = body["thinking"]["type"] == "enabled";
    let mut request = http
        .post(&url)
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("anthropic-version", "2023-06-01")
        .json(&body);
    if !api_key.is_empty() {
        request = if oauth {
            request.bearer_auth(api_key)
        } else {
            request.header("x-api-key", api_key)
        };
    }
    // interleaved thinking / OAuth beta 头
    let mut betas: Vec<&str> = Vec::new();
    if thinking_enabled {
        betas.push("interleaved-thinking-2025-05-14");
    }
    if model.id.ends_with("[1m]") {
        betas.push("context-1m-2025-08-07");
    }
    if oauth {
        betas.push("oauth-2025-04-20");
    }
    for (key, value) in &model.headers {
        if let Some(text) = value.as_str() {
            if key.eq_ignore_ascii_case("anthropic-beta") {
                for beta in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if !betas.contains(&beta) { betas.push(beta); }
                }
            } else { request = request.header(key.as_str(), text); }
        }
    }
    if !betas.is_empty() { request = request.header("anthropic-beta", betas.join(",")); }
    request = apply_opencode_session_header(request, model, session_id);
    let mut response = send_request(request, cancel).await?;
    let status = response.status();
    let mut raw=begin_raw_response(&response,model,api_key,session_id);
    if !status.is_success() {
        raw.http_error();
        if let Some(source) = &model.local_auth { return Err(local_auth_error(source, status)); }
        let bytes = read_http_error_body(response,&mut raw).await;
        let text = String::from_utf8_lossy(&bytes);
        let message = text.trim();
        return Err(if message.is_empty() {
            format!("HTTP {status}")
        } else {
            format!(
                "HTTP {status}：{}",
                message.chars().take(500).collect::<String>()
            )
        });
    }

    let mut result = StreamResult::empty();
    // 按 content block 索引聚合 tool_use 入参
    let mut blocks: std::collections::HashMap<u64, (String, String, String)> =
        std::collections::HashMap::new();
    let mut content_indices: HashMap<u64, usize> = HashMap::new();
    let mut initial_inputs: HashMap<u64, Value> = HashMap::new();
    let mut stop_reason: Option<String> = None;
    let cancelled = read_sse(&mut response, cancel, false, &mut raw, |data| {
        if data.is_empty() { on_event(StreamEvent::Activity); return Ok(SseProgress::Continue); }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            return Ok(SseProgress::Continue);
        };
        match value.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(usage) = value.pointer("/message/usage") {
                    anthropic_usage(usage, &mut result.usage);
                    on_event(StreamEvent::Usage(result.usage.clone()));
                }
            }
            Some("content_block_start") => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = &value["content_block"];
                match block["type"].as_str() {
                    Some("text" | "thinking" | "redacted_thinking") => {
                        let redacted = block["type"] == "redacted_thinking";
                        let thinking = block["type"] != "text";
                        let field = if thinking { "thinking" } else { "text" };
                        let text = if redacted { "[Reasoning redacted]" } else {
                            block[field].as_str().unwrap_or_default()
                        };
                        let mut content = json!({ "type": field, field: text });
                        if thinking {
                            content["thinkingSignature"] = block[if redacted { "data" } else { "signature" }]
                                .as_str().unwrap_or_default().into();
                            if redacted { content["redacted"] = json!(true); }
                        }
                        content_indices.insert(index, result.content.len());
                        result.content.push(content);
                        if !text.is_empty() {
                            on_event(if thinking { StreamEvent::ThinkingDelta(text.into()) }
                                else { StreamEvent::TextDelta(text.into()) });
                        }
                    }
                    _ => {}
                }
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    on_event(StreamEvent::ToolCallStart);
                    initial_inputs.insert(index, block.get("input").cloned().unwrap_or_else(|| json!({})));
                    blocks.insert(
                        index,
                        (
                            block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            String::new(),
                        ),
                    );
                }
            }
            Some("content_block_delta") => {
                let delta = &value["delta"];
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta" | "thinking_delta" | "signature_delta") => {
                        let index = value["index"].as_u64().unwrap_or(0);
                        let (source, field) = match delta["type"].as_str() {
                            Some("thinking_delta") => ("thinking", "thinking"),
                            Some("signature_delta") => ("signature", "thinkingSignature"),
                            _ => ("text", "text"),
                        };
                        if let Some(text) = delta[source].as_str() {
                            if let Some(&position) = content_indices.get(&index) {
                                let block = &mut result.content[position];
                                let previous = block[field].as_str().unwrap_or_default();
                                block[field] = json!(format!("{previous}{text}"));
                                if field == "thinking" {
                                    on_event(StreamEvent::ThinkingDelta(text.into()));
                                } else if field == "text" {
                                    on_event(StreamEvent::TextDelta(text.into()));
                                }
                            }
                        }
                    }
                    Some("input_json_delta") => {
                        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            if let Some(entry) = blocks.get_mut(&index) {
                                entry.2.push_str(partial);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                if let Some((id, name, arguments)) = blocks.remove(&index) {
                    let args = if arguments.is_empty() {
                        initial_inputs.remove(&index).unwrap_or_else(|| json!({}))
                    } else {
                        serde_json::from_str(&arguments)
                            .unwrap_or_else(|_| json!({ "__invalidJson": arguments }))
                    };
                    on_event(StreamEvent::ToolCallDone { id: id.clone(), name: name.clone(), arguments: args.clone() });
                    result.content.push(json!({
                        "type": "toolCall",
                        "id": id,
                        "name": name,
                        "arguments": args,
                    }));
                }
            }
            Some("message_delta") => {
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    stop_reason = Some(reason.to_string());
                }
                if let Some(usage) = value.get("usage") {
                    anthropic_usage(usage, &mut result.usage);
                    on_event(StreamEvent::Usage(result.usage.clone()));
                }
            }
            Some("message_stop") => {
                if stop_reason.as_deref().is_none_or(str::is_empty) || !blocks.is_empty()
                    || result.content.iter().any(|part| part["type"] == "toolCall"
                        && (!part["id"].as_str().is_some_and(|s| !s.is_empty())
                            || !part["name"].as_str().is_some_and(|s| !s.is_empty())
                            || !part["arguments"].is_object() || part["arguments"].get("__invalidJson").is_some())) {
                    return Err("provider stream error: Anthropic 结束状态或工具调用不完整".into());
                }
                return Ok(SseProgress::Done);
            }
            Some("error") => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("provider stream error");
                return Err(format!("Anthropic 流错误：{message}"));
            }
            _ => {}
        }
        Ok(SseProgress::Continue)
    })
    .await?;

    if cancelled {
        result.stop_reason = "aborted".into();
        raw.finish(&result.stop_reason,&result.content);
        return Ok(result);
    }
    // 流意外结束时仍落盘未闭合的 tool_use
    let mut pending: Vec<_> = blocks.into_iter().collect();
    pending.sort_by_key(|(index, _)| *index);
    for (index, (id, name, arguments)) in pending {
        let args = if arguments.is_empty() {
            initial_inputs.remove(&index).unwrap_or_else(|| json!({}))
        } else {
            serde_json::from_str(&arguments).unwrap_or_else(|_| json!({ "__invalidJson": arguments }))
        };
        result.content.push(json!({
            "type": "toolCall",
            "id": id,
            "name": name,
            "arguments": args,
        }));
    }
    let has_tool_calls = result
        .content
        .iter()
        .any(|part| part.get("type").and_then(Value::as_str) == Some("toolCall"));
    let has_content = result
        .content
        .iter()
        .any(|part| part.get("type").and_then(Value::as_str) == Some("text"));
    raw.provider_finish(stop_reason.as_deref());
    let (stop, error) = map_anthropic_stop(stop_reason.as_deref(), has_tool_calls, has_content);
    result.stop_reason = stop;
    result.error_message = error;
    raw.finish(&result.stop_reason,&result.content);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyra::config::ResolvedModel;
    use serde_json::Map;

    #[test]
    fn codebuddy_preserves_argument_deltas_at_every_split_and_rejects_ambiguity() {
        let arguments = r#"{"meta":{"meta":"safe"},"path":"a"}"#;
        let expected: Value = serde_json::from_str(arguments).unwrap();
        let tools = [json!({"function":{"name":"read","parameters":{"type":"object"}}})];
        for first in 1..arguments.len() {
            for second in first + 1..arguments.len() {
                let mut calls = Vec::new();
                for part in [&arguments[..first], &arguments[first..second], &arguments[second..]] {
                    merge_codebuddy_call(&mut calls, 0, &json!({"function":{"name":"read","arguments":part}}), &tools).unwrap();
                }
                assert_eq!(codebuddy_arguments(&calls[0], &tools).unwrap(), expected, "splits: {first}, {second}");
            }
        }
        let ambiguous = ToolCallAccum { arguments: r#"{"path":"a"}"#.into(),
            argument_deltas: r#"{"path":"b"}"#.into(), ..Default::default() };
        assert!(parse_codebuddy_arguments(&ambiguous).is_none());
    }

    #[test]
    fn dsml_leaked_tool_calls_are_recovered_for_declared_tools_only() {
        let tools = [json!({
            "function": {
                "name": "read",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "limit": { "type": "integer" }
                    },
                    "required": ["path"]
                }
            }
        })];
        let leaked = "先读一下配置文件。\n< | | DSML | | calls>\n< | | DSML | | invoke name=\"read\">\n< | | DSML | | parameter name=\"path\" string=\"true\">D:\\code\\nova\\package.json</ | | DSML | | parameter>\n< | | DSML | | parameter name=\"limit\" string=\"false\">12</ | | DSML | | parameter>\n</ | | DSML | | invoke>\n</ | | DSML | | calls>";
        let mut result = StreamResult::empty();
        result.content.push(json!({ "type": "text", "text": leaked }));
        let mut calls = Vec::new();
        let mut reason = Some("stop".to_string());
        let mut emitted = Vec::new();
        recover_dsml_tool_calls(&mut result, &mut calls, &tools, &mut reason, false, &mut |ev| {
            if let StreamEvent::ToolCallDone { name, arguments, .. } = ev {
                emitted.push((name, arguments));
            }
        });
        assert_eq!(reason.as_deref(), Some("tool_calls"));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read");
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].1, json!({ "path": "D:\\code\\nova\\package.json", "limit": 12 }));
        assert_eq!(result.content[0]["text"], "先读一下配置文件。");

        // Undeclared tools must never be executed or stripped as calls.
        let mut bad = StreamResult::empty();
        bad.content.push(json!({
            "type": "text",
            "text": "<｜DSML｜function_calls><｜DSML｜invoke name=\"undeclared\"><｜DSML｜parameter name=\"x\" string=\"true\">1</｜DSML｜parameter></｜DSML｜invoke></｜DSML｜function_calls>"
        }));
        let mut bad_calls = Vec::new();
        let mut bad_reason = Some("stop".to_string());
        recover_dsml_tool_calls(&mut bad, &mut bad_calls, &tools, &mut bad_reason, true, &mut |_| {});
        assert!(bad_calls.is_empty());
        assert_eq!(bad_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn tool_payloads_preserve_optional_automation_arguments() {
        let schemas: Vec<(&str, Value)> = crate::browser::tools::definitions()
            .iter()
            .chain(crate::jianlai_tools::definitions())
            .map(|tool| {
                (
                    tool["name"].as_str().unwrap(),
                    json!({"description":tool["description"],"inputSchema":tool["parameters"]}),
                )
            })
            .collect();
        let tools = schemas.iter().map(|(name, schema)| Tool {
            name,
            description: schema["description"].as_str().unwrap().into(),
            parameters: schema["inputSchema"].clone(),
        }).collect::<Vec<_>>();
        let completions = completions_body(&test_model("openai-completions"), "", &[], &tools, Some("medium"), None);
        let responses = responses_body(&test_model("openai-responses"), "", &[], &tools, Some("medium"), None);
        for (index, (_, schema)) in schemas.iter().enumerate() {
            for definition in [&completions["tools"][index]["function"], &responses["tools"][index]] {
                assert_eq!(definition["strict"], false, "gateways must not make optional automation arguments required");
                assert_eq!(definition["parameters"], schema["inputSchema"]);
            }
        }
    }

    #[test]
    fn subscription_transport_pins_origin_and_keeps_native_payloads_separate() {
        let mut model = test_model("openai-responses");
        let ordinary = responses_body(&model, "instructions", &[], &[], None, None);
        assert!(ordinary.get("max_output_tokens").is_some());
        model.local_auth = Some("codex".into());
        model.base_url = "https://untrusted.example".into();
        model.headers.insert("Host".into(), json!("untrusted.example"));
        model.extra_options.insert("store".into(), json!(true));
        model.extra_options.insert("stream".into(), json!(false));
        let model = local_auth_model(&model, Map::from_iter([("chatgpt-account-id".into(), json!("account"))])).unwrap();
        assert_eq!(model.base_url, "https://chatgpt.com/backend-api/codex");
        assert!(model.headers.get("Host").is_none());
        let body = responses_body(&model, "instructions", &[], &[], Some("high"), Some("session"));
        for key in ["max_output_tokens", "temperature", "top_p", "prompt_cache_retention"] { assert!(body.get(key).is_none(), "{key}"); }
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["instructions"], "instructions");
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["prompt_cache_key"], "session");

        let mut claude = test_model("openai-completions");
        claude.local_auth = Some("claude-code".into());
        let claude = local_auth_model(&claude, Map::new()).unwrap();
        assert_eq!(claude.api, "anthropic-messages");
        assert_eq!(claude.base_url, "https://api.anthropic.com");
        let body = anthropic_body(&claude, "instructions", &[], &[], Some("none"));
        assert!(body["system"][0]["cache_control"].get("ttl").is_none());
        let mut alias = claude;
        alias.id = "sonnet[1m]".into();
        assert!(local_auth_model(&alias, Map::new()).unwrap_err().contains("获取模型"));
    }

    #[tokio::test]
    async fn subscription_http_preserves_beta_headers_and_redacts_errors_without_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (source, status) in [("codex", 302), ("claude-code", 401)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                loop {
                    let mut chunk = [0; 2048];
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&chunk[..n]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]).to_lowercase();
                        let length: usize = headers.lines().find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse().ok())).unwrap_or(0);
                        if request.len() >= end + 4 + length { break; }
                    }
                }
                let request = String::from_utf8(request).unwrap().to_lowercase();
                assert!(request.contains("authorization: bearer local-secret\r\n"));
                if source == "claude-code" {
                    assert!(!request.contains("x-api-key:"));
                    let beta = request.lines().find(|l| l.starts_with("anthropic-beta:")).unwrap();
                    for value in ["oauth-2025-04-20", "context-1m-2025-08-07", "interleaved-thinking-2025-05-14", "custom-beta"] { assert!(beta.contains(value)); }
                }
                let body = "do not leak local-secret";
                socket.write_all(format!("HTTP/1.1 {status} Error\r\nLocation: http://127.0.0.1:1/leak\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
            let mut model = test_model(if source == "codex" { "openai-responses" } else { "anthropic-messages" });
            model.local_auth = Some(source.into());
            model.base_url = format!("http://{address}");
            model.id = "claude-test[1m]".into();
            model.headers.insert("anthropic-beta".into(), json!("custom-beta,oauth-2025-04-20"));
            let cancel = Arc::new(AtomicBool::new(false));
            let client = local_api_client();
            let result = if source == "codex" {
                stream_responses(&client, &model, "local-secret", json!({}), None, &cancel, &mut |_| {}).await
            } else {
                stream_anthropic(&client, &model, "local-secret", json!({"thinking":{"type":"enabled"}}), None, &cancel, &mut |_| {}).await
            };
            let error = result.err().unwrap();
            assert!(error.contains(&format!("HTTP {status}")));
            assert!(!error.contains("local-secret"));
            server.await.unwrap();
        }
    }

    #[test]
    fn commandcode_off_uses_gateway_enum_without_changing_native_thinking() {
        let mut model = test_model("openai-completions");
        model.reasoning = true;
        model.supports_thinking_toggle = true;
        model.supports_reasoning_effort = true;
        model.thinking_format = Some("deepseek".into());
        model.base_url = "https://api.commandcode.ai/provider/v1".into();
        model.extra_options.insert("reasoning_effort".into(), json!("high"));
        for level in ["off", "none"] {
            let body = completions_body(&model, "test", &[], &[], Some(level), None);
            assert_eq!(body["thinking"]["type"], "disabled");
            assert_eq!(body["reasoning_effort"], "off");
        }
        let body = completions_body(&model, "test", &[], &[], Some("high"), None);
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["reasoning_effort"], "high", "user-selected thinking stays unchanged");
        model.extra_options.clear();
        for url in ["https://api.deepseek.com/v1", "https://api.commandcode.ai.example.test/v1"] {
            model.base_url = url.into();
            let body = completions_body(&model, "test", &[], &[], Some("off"), None);
            assert_eq!(body["thinking"]["type"], "disabled");
            assert!(body.get("reasoning_effort").is_none(), "do not send the gateway enum to other providers");
        }
        model.base_url = "https://relay.example/cc".into();
        model.command_code = true;
        assert_eq!(completions_body(&model, "test", &[], &[], Some("off"), None)["reasoning_effort"], "off");
    }

    #[tokio::test]
    async fn agy_context_canonical_provider_routing_preserves_cache_and_meter() {
        use crate::lyra::turn::tests::{capturing_server, text_reply};
        let (url, bodies) = capturing_server(vec![text_reply("Done"); 4]).await;
        let mut model = test_model("openai-completions");
        model.base_url = url;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let settled = Arc::new(std::sync::Mutex::new(Vec::<crate::usage::UsageBucket>::new()));
        let captured = settled.clone();
        tokio::time::timeout(std::time::Duration::from_secs(10),
            crate::usage::REQUEST_SETTLED.scope(Arc::new(move |r| captured.lock().unwrap().push(r)), async {
                for options in [
                    None,
                    Some(StreamChatOptions::default()),
                    Some(StreamChatOptions { cache_key: Some("parent-cache"), ..Default::default() }),
                    Some(StreamChatOptions { cache_key: Some("parent-cache"), allow_material_staging: true }),
                ] {
                    let result = stream_chat(&http, &model, "fixture-key", None, "sys", &[], &[],
                        Some("child-session"), options, &cancel, &mut |_| {}).await.unwrap();
                    assert_eq!(result.stop_reason, "stop");
                    assert_eq!(result.usage["input"], 10);
                    assert_eq!(result.usage["output"], 2);
                }
            })).await.expect("bounded loopback provider routing");
        let bodies = bodies.lock().unwrap();
        assert_eq!(bodies.len(), 4);
        let bodies = bodies.iter().map(|b| serde_json::from_str::<Value>(b).unwrap()).collect::<Vec<_>>();
        assert_eq!(bodies[0]["prompt_cache_key"], "child-session");
        assert_eq!(bodies[0], bodies[1], "explicit default options must not change the wire body");
        assert_eq!(bodies[2]["prompt_cache_key"], "parent-cache");
        assert_eq!(bodies[2], bodies[3], "only native AGY may enter material staging");
        let settled = settled.lock().unwrap();
        assert_eq!(settled.len(), 4);
        assert!(settled.iter().all(|r| r.input == 10 && r.output == 2 && r.total == 12));
    }

    #[tokio::test]
    async fn thinking_only_completion_is_retryable_without_masking_valid_output() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for (delta, finish, expected) in [
            (json!({"reasoning_content":"Still planning"}), json!("stop"), "error"),
            (json!({"reasoning_content":"Still planning"}), Value::Null, "error"),
            (json!({"reasoning_content":"Still planning"}), json!("other"), "error"),
            (json!({"reasoning_content":"Still planning"}), json!("length"), "error"),
            (json!({}), json!("stop"), "error"),
            (json!({"content":" \n\t"}), json!("stop"), "error"),
            (json!({"content":"Done"}), json!("stop"), "stop"),
            (json!({"reasoning_content":"Planning", "tool_calls":[{
                "index":0,"id":"call-1","function":{"name":"read","arguments":"{}"}
            }]}), json!("tool_calls"), "toolUse"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let chunk = json!({"choices":[{"delta":delta,"finish_reason":finish}],
                "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}});
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                let mut buf = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    head.extend_from_slice(&buf[..n]);
                }
                socket.write_all(format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                ).as_bytes()).await.unwrap();
            });
            let mut model = test_model("openai-completions");
            model.base_url = format!("http://{addr}/v1");
            let result = stream_chat(
                &reqwest::Client::builder().no_proxy().build().unwrap(),
                &model, "key", None, "sys", &[], &[], None, None,
                &Arc::new(AtomicBool::new(false)), &mut |_| {},
            ).await.unwrap();
            server.await.unwrap();
            assert_eq!(result.stop_reason, expected, "delta={delta}, finish={finish}");
            assert_eq!(result.usage["output"], 5);
            if expected == "error" {
                let error = result.error_message.unwrap();
                // length 单独降低思考预算；仅凭终止原因不能判断输入超限。
                let exhausted = finish == "length";
                assert_eq!(crate::lyra::prompt::is_retryable_provider_error(&error), !exhausted, "{error}");
                assert_eq!(crate::lyra::prompt::is_output_length_error(&error), exhausted, "{error}");
                assert!(!crate::lyra::prompt::is_context_window_error(&error), "{error}");
                assert!(!is_retryable_stream_error(&error), "retry only at turn level");
            } else {
                assert!(result.error_message.is_none());
            }
        }
    }

    #[test]
    fn screenshot_coordinates_stay_bound_in_all_provider_formats() {
        let message=json!({"role":"toolResult","toolCallId":"call-shot","content":[{"type":"image","mimeType":"image/png","data":"AA=="}],
            "details":{"snapshotId":"snap","images":[{"imageId":"snap-0","pixelWidth":1600,"pixelHeight":719}]}});
        let model=test_model("openai-completions");
        for output in [json!(completions_messages("",&[message.clone()],&model)),json!(responses_input(&[message.clone()],&model)),json!(anthropic_messages(&[message],&model))] {
            let text=output.to_string();
            for expected in ["snap-0","1600","719","NEVER rescale","call-shot"] { assert!(text.contains(expected),"{expected}: {text}"); }
        }
    }

    #[test]
    fn chrome_split_tools_share_image_history_with_legacy_calls() {
        let names = ["chrome", "chrome_inspect", "chrome_act", "chrome_screenshot", "browser_view", "browser_act", "browser_tabs"];
        let messages: Vec<_> = names.into_iter().enumerate().map(|(i,name)|
            json!({"role":"toolResult","toolName":name,"content":[],"details":{"images":[{"frameStream":"C1:viewport","path":format!("{i}.png")} ]}})).collect();
        // 7 distinct frames cross MAX_ACTIVE_FRAMES (6) -> batch-evict first 4, keep last 3.
        assert_eq!(
            tool_image_embeds(&messages),
            vec![
                vec![Embed::Omit], vec![Embed::Omit], vec![Embed::Omit], vec![Embed::Omit],
                vec![Embed::Image], vec![Embed::Image], vec![Embed::Image],
            ]
        );
        for message in &messages { assert_eq!(frame_of(message,&message["details"]["images"][0]),Some(("chrome","C1:viewport"))); }
    }

    #[test]
    fn jianlai_split_tools_share_per_monitor_history_and_keep_read_only_frames_out() {
        let message = |name: &str, path: &str, stream: &str| json!({"role":"toolResult","toolName":name,"content":[],
            "details":{"images":[{"frameStream":stream,"path":path}]}});
        let mut messages = vec![
            message("get_window_state","0","cua:1:10"),
            message("get_window_state","other","cua:1:20"),
            message("cua_driver","1","cua:1:10"),
            message("run_steps","2","cua:1:10"),
            message("run_steps","3","cua:1:10"),
            message("run_steps","4","cua:1:10"),
            message("run_steps","5","cua:1:10"),
            message("run_steps","6","cua:1:10"),
            message("chrome_inspect","chrome","cua:1:10"),
        ];
        // cua:1:10 has 7 distinct frames -> first 4 evicted (indices 0,2,3,4), last 3 kept (5,6,7);
        // cua:1:20 (index 1) and chrome (index 8) are independent streams.
        assert_eq!(
            tool_image_embeds(&messages),
            vec![
                vec![Embed::Omit], vec![Embed::Image], vec![Embed::Omit], vec![Embed::Omit],
                vec![Embed::Omit], vec![Embed::Image], vec![Embed::Image], vec![Embed::Image],
                vec![Embed::Image],
            ]
        );
        assert_eq!(frame_of(&messages[7],&messages[7]["details"]["images"][0]),Some(("jianlai","cua:1:10")));
        assert!(frame_of(&messages[7],&json!({"frame":0,"frameStream":"cua:1:10","path":"intermediate"})).is_none());
        assert!(frame_of(&messages[7],&json!({"path":"crop"})).is_none());
        // Stage 2 413 fallback trims multi-frame active streams (monitor-1 has 3 active frames) down to latest 1.
        let trimmed = drop_old_tool_images(&messages).expect("stage 2 413 fallback must trim multi-frame streams");
        assert!(trimmed[5]["details"]["images"][0].get("path").is_none());
        assert!(trimmed[6]["details"]["images"][0].get("path").is_none());
        assert_eq!(trimmed[7]["details"]["images"][0]["path"], "6", "latest frame of stream must survive");
        assert!(drop_old_tool_images(&trimmed).is_none(), "once each stream has <=1 active frame, no further trim");
        messages.truncate(2);
        assert!(drop_old_tool_images(&messages).is_none(), "single active frame per stream needs no trim");
    }

    #[test]
    fn screenshot_streams_bucket_evict_and_preserve_kv_prefix_across_six_steps_and_unchanged() {
        use Embed::*;
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..11).map(|i| {
            let path = dir.path().join(format!("{i}.png"));
            xcap::image::RgbaImage::from_pixel(2,1,xcap::image::Rgba([(i * 23) as u8,0,0,255])).save(&path).unwrap();
            path
        }).collect();
        let message = |tool: &str, id: &str, images: Value| json!({"role":"toolResult","toolName":tool,"toolCallId":id,
            "content":[{"type":"text","text":"ok"}],"details":{"snapshotId":id,"images":images}});
        let image = |stream: &str, path: usize| json!({"imageId":format!("{stream}-{path}"),"frameStream":stream,"path":paths[path],"pixelWidth":2,"pixelHeight":1});
        let model = test_model("openai-completions");

        // Steps 1..=6 (plus an unchanged step after step 3) must keep 100% identical prefix bytes.
        let mut history = Vec::new();
        let mut prev_wire_completions: Option<Vec<Value>> = None;
        let mut prev_wire_responses: Option<Vec<Value>> = None;
        let mut prev_wire_anthropic: Option<Vec<Value>> = None;
        for step in 0..6 {
            history.push(json!({"role":"assistant","content":[{"type":"toolCall","id":format!("c{step}"),"name":"browser_act","arguments":{}}]}));
            history.push(message("browser_act", &format!("c{step}"), json!([image("C1:viewport", step)])));
            if step == 2 {
                // Inject an unchanged frame reusing paths[2]: must NOT mutate step 2's historical message!
                history.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c2u","name":"browser_act","arguments":{}}]}));
                history.push(message("browser_act", "c2u", json!([{"imageId":"C1:viewport-2","frameStream":"C1:viewport","unchanged":true,"path":paths[2]}])));
            }
            let wc = completions_messages("sys", &history, &model);
            let wr = responses_input(&history, &model);
            let wa = anthropic_messages(&history, &model);
            if let Some(prev) = &prev_wire_completions {
                assert_eq!(&wc[..prev.len()], prev.as_slice(), "step {step} mutated completions KV prefix");
            }
            if let Some(prev) = &prev_wire_responses {
                assert_eq!(&wr[..prev.len()], prev.as_slice(), "step {step} mutated responses KV prefix");
            }
            if let Some(prev) = &prev_wire_anthropic {
                assert_eq!(&wa[..prev.len()], prev.as_slice(), "step {step} mutated anthropic KV prefix");
            }
            prev_wire_completions = Some(wc);
            prev_wire_responses = Some(wr);
            prev_wire_anthropic = Some(wa);
        }
        // Verify unchanged frame was marked UnchangedRef without touching the earlier embedded frame.
        let embeds6 = tool_image_embeds(&history);
        let unchanged_idx = history.iter().position(|m| m["toolCallId"] == "c2u").unwrap();
        let prior_idx = history.iter().position(|m| m["toolCallId"] == "c2").unwrap();
        assert_eq!(embeds6[prior_idx], vec![Image]);
        assert_eq!(embeds6[unchanged_idx], vec![UnchangedRef]);
        let (unchanged_text, unchanged_imgs) = tool_result_parts(&history[unchanged_idx], &model, &embeds6[unchanged_idx]);
        assert!(unchanged_imgs.is_empty(), "unchanged frame must not re-embed duplicate image");
        assert!(unchanged_text.contains("Screenshot unchanged"));

        // Step 7 triggers a single batch eviction of the first 4 distinct frames (0..4), keeping 4,5,6.
        history.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c6","name":"browser_act","arguments":{}}]}));
        history.push(message("browser_act", "c6", json!([image("C1:viewport", 6)])));
        let embeds7 = tool_image_embeds(&history);
        let c0 = history.iter().position(|m| m["toolCallId"] == "c0").unwrap();
        let c4 = history.iter().position(|m| m["toolCallId"] == "c4").unwrap();
        let c6 = history.iter().position(|m| m["toolCallId"] == "c6").unwrap();
        assert_eq!(embeds7[c0], vec![Omit]);
        assert_eq!(embeds7[c4], vec![Image]);
        assert_eq!(embeds7[c6], vec![Image]);
        let (omitted_text, omitted_imgs) = tool_result_parts(&history[c0], &model, &embeds7[c0]);
        assert!(omitted_imgs.is_empty() && omitted_text.contains("Earlier screenshot omitted") && omitted_text.contains("0.png"));

        // Steps 8, 9, 10 stay prefix-stable again (no eviction until step 11).
        let base7 = completions_messages("sys", &history, &model);
        for step in 7..10 {
            history.push(json!({"role":"assistant","content":[{"type":"toolCall","id":format!("c{step}"),"name":"browser_act","arguments":{}}]}));
            history.push(message("browser_act", &format!("c{step}"), json!([image("C1:viewport", step)])));
            let next = completions_messages("sys", &history, &model);
            assert_eq!(&next[..base7.len()], base7.as_slice(), "step {step} should not evict before next bucket boundary");
        }

        // Caption formatting must never emit `snapshotId=null` or `imageId=null, null×null`.
        let bare = json!({"role":"toolResult","toolCallId":"bare","content":[],"details":{"imagePath":paths[0]}});
        let bare_caption = screenshot_caption(&bare, &[]);
        let bare_imgs = tool_result_images(&bare, &model, &[]);
        assert!(!bare_caption.contains("null") && !bare_imgs[0]["caption"].as_str().unwrap().contains("null"),
            "caption={bare_caption}, img={:?}", bare_imgs[0]["caption"]);
        // Base64 LRU cache returns identical base64 on repeat calls.
        let first_read = read_image_base64_cached(paths[0].to_str().unwrap()).unwrap();
        let second_read = read_image_base64_cached(paths[0].to_str().unwrap()).unwrap();
        assert!(Arc::ptr_eq(&first_read.1, &second_read.1), "cached image must reuse Arc<String>");
    }
    #[test]
    fn grok_responses_output_is_capped_at_128000() {
        let mut model = test_model("openai-responses");
        model.id = "grok-4.5".into();
        model.context_window = 500_000;
        model.max_output_tokens = 500_000;
        assert_eq!(responses_body(&model, "sys", &[], &[], None, None)["max_output_tokens"], 128_000);
        model.extra_options.insert("max_output_tokens".into(), json!(500_000));
        assert_eq!(responses_body(&model, "sys", &[], &[], None, None)["max_output_tokens"], 128_000);
    }

    #[test]
    fn extra_request_fields_cannot_raise_the_resolved_output_limit() {
        for field in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
            let mut model = test_model("openai-completions");
            model.max_output_tokens = 512;
            model.extra_options.insert(field.into(), json!(128000));
            let mut body = json!({field: 128000});
            budget_output_tokens(&mut body, &model, field);
            assert_eq!(body[field], 512);
            assert!(ensure_output_budget(&body, &model, field).is_ok());
        }
    }

    #[test]
    fn output_budget_reserves_context_for_growing_tool_history() {
        let mut model = test_model("openai-completions");
        model.context_window = 262_144;
        model.max_output_tokens = 943_718;
        let messages = vec![json!({"role":"user", "content":"fn main() { println!(\"hello\"); }\n".repeat(8000)})];
        for (body, field) in [
            (completions_body(&model, "sys", &messages, &[], None, None), "max_completion_tokens"),
            (responses_body(&model, "sys", &messages, &[], None, None), "max_output_tokens"),
            (anthropic_body(&model, "sys", &messages, &[], Some("high")), "max_tokens"),
        ] {
            let output = body[field].as_u64().unwrap();
            assert!(output < model.max_output_tokens);
            assert!(output + request_input_budget(&body) < model.context_window);
        }
        // A long CJK chat with realistic word/line boundaries still gets its output budget.
        let mut kimi = test_model("openai-completions");
        kimi.context_window = 512_000;
        kimi.max_output_tokens = 65_536;
        let long = vec![json!({"role":"user", "content":"中文对话记录。\n".repeat(30_000)})];
        assert_eq!(completions_body(&kimi, "sys", &long, &[], None, None)["max_completion_tokens"], 65_536);
        model.max_output_tokens = 32_000;
        let short = completions_body(&model, "sys", &[], &[], None, None);
        assert_eq!(short["max_completion_tokens"], model.max_output_tokens);
        // Base64 bytes are not text tokens, and must not exhaust the window.
        assert!(request_input_budget(&json!({"type":"input_image", "image_url":"x".repeat(1_000_000)})) < 2 * super::super::tokens::IMAGE_TOKENS);
        // The heuristic gets a safety margin for the output cap.
        let body = json!({"messages": [{"role":"user","content":"fn main() { println!(\"hello\"); }\n".repeat(200)}]});
        let raw = super::super::tokens::TokenCounter.count_json(&body["messages"][0]);
        assert!(request_input_budget(&body) as f64 >= raw as f64 * UNKNOWN_TOKENIZER_MARGIN);
        model.context_window = 100;
        let small = anthropic_body(&model, "sys", &messages, &[], Some("high"));
        assert_eq!(small["max_tokens"], 16);
        assert!(small.get("thinking").is_none());
    }

    #[test]
    fn output_budget_excludes_opaque_replay_bytes_without_changing_the_wire_body() {
        let mut model = test_model("openai-responses");
        model.context_window = 32_000;
        model.max_output_tokens = 4096;
        let opaque = "opaque-replay-state".repeat(60_000);
        for block in [
            json!({"type":"reasoning","encrypted_content":opaque,"summary":[{"type":"summary_text","text":"visible reasoning"}]}),
            json!({"type":"thinking","thinking":"visible reasoning","signature":opaque}),
            json!({"type":"redacted_thinking","data":opaque}),
        ] {
            let mut body = json!({"input":[block],"max_output_tokens":4096});
            let original = body.clone();
            let estimate = request_input_budget(&body);
            assert!(estimate < 1000, "opaque transport bytes inflated the budget: {estimate}");
            assert_eq!(body, original);
            budget_output_tokens(&mut body, &model, "max_output_tokens");
            assert_eq!(body["max_output_tokens"], 4096);
            assert!(ensure_output_budget(&body, &model, "max_output_tokens").is_ok());
            assert_eq!(body["input"], original["input"], "replay state must remain byte-identical on the wire");
            body["input"][0]["text"] = json!("readable thinking ".repeat(4000));
            assert!(request_input_budget(&body) > estimate + 10_000, "readable reasoning still consumes context");
        }
        let user_text = json!({"messages":[{"role":"user","content":opaque}]});
        assert!(request_input_budget(&user_text) > 100_000, "ordinary text must not be exempted");
    }

    #[tokio::test]
    async fn output_budget_preflight_rejects_squeezed_requests_before_transport() {
        for (api, field) in [("openai-completions", "max_completion_tokens"), ("openai-responses", "max_output_tokens"),
            ("anthropic-messages", "max_tokens"), ("codebuddy", "max_completion_tokens")] {
            let mut model = test_model(api);
            model.base_url = "http://127.0.0.1:1".into();
            model.context_window = 100;
            let error = stream_chat_once(&reqwest::Client::new(), &model, "key", None, "sys", &[], &[], None, None,
                &Arc::new(AtomicBool::new(false)), &mut |_| {}).await.unwrap_err();
            assert!(crate::lyra::prompt::is_context_window_error(&error), "{api}: {error}");
            assert!(error.contains("输出预算"), "{api}: {error}");
            // 小额度是用户主动设置时不拒绝；窗口未知也不擅自压到 16。
            model.extra_options.insert(field.into(), json!(32));
            assert!(ensure_output_budget(&json!({field:32}), &model, field).is_ok());
            model.extra_options.clear();
            model.context_window = 0;
            let mut body = json!({field:model.max_output_tokens});
            budget_output_tokens(&mut body, &model, field);
            assert_eq!(body[field], model.max_output_tokens);
            assert!(ensure_output_budget(&body, &model, field).is_ok());
        }
        let mut model = test_model("openai-responses");
        model.local_auth = Some("codex".into());
        let body = responses_body(&model, "sys", &[], &[], None, None);
        assert!(body.get("max_output_tokens").is_none());
        assert!(ensure_output_budget(&body, &model, "max_output_tokens").is_ok());
    }

    #[test]
    fn output_recovery_respects_protocol_capabilities_and_preserves_configuration() {
        for (api, format, toggle, effort, expected) in [
            ("openai-completions", None, true, true, Some("low")),
            ("openai-responses", None, false, true, Some("low")),
            ("openai-completions", Some("deepseek"), true, false, Some("off")),
            ("openai-completions", Some("openrouter"), true, true, Some("off")),
            ("anthropic-messages", Some("anthropic"), true, true, Some("off")),
            ("anthropic-messages", Some("anthropic"), false, true, Some("low")),
            ("anthropic-messages", Some("minimax"), false, false, None),
            ("openai-completions", Some("moonshot"), false, false, None),
        ] {
            let mut model = test_model(api);
            model.thinking_format = format.map(str::to_string);
            model.supports_thinking_toggle = toggle;
            model.supports_reasoning_effort = effort;
            model.extra_options = serde_json::from_value(json!({"thinking":{"type":"enabled","budget_tokens":16000},
                "reasoning":{"effort":"high","max_tokens":16000},"output_config":{"effort":"high"},
                "reasoning_effort":"xhigh","thinking_budget":16000,"custom":"kept"})).unwrap();
            let resolved = Resolved { model, api_key: "key".into(), thinking_level: Some("high".into()) };
            let recovery = output_recovery_model(&resolved);
            assert_eq!(recovery.as_ref().and_then(|m| m.thinking_level.as_deref()), expected, "{api} {format:?}");
            if let Some(recovery) = recovery {
                let level = recovery.thinking_level.as_deref();
                let body = match api {
                    "anthropic-messages" => anthropic_body(&recovery.model, "sys", &[], &[], level),
                    "openai-responses" => responses_body(&recovery.model, "sys", &[], &[], level, None),
                    _ => completions_body(&recovery.model, "sys", &[], &[], level, None),
                };
                assert_eq!(body["custom"], "kept");
                assert_eq!(body.get("thinking_budget").and_then(Value::as_u64), if expected == Some("off") { None } else { Some(1024) });
                if expected == Some("off") {
                    if format == Some("openrouter") { assert_eq!(body["reasoning"]["enabled"], false); }
                    else { assert_eq!(body["thinking"]["type"], "disabled"); }
                } else if api == "anthropic-messages" {
                    assert_eq!(body["thinking"]["budget_tokens"], 1024);
                    assert_eq!(body["output_config"]["effort"], "low");
                } else if api == "openai-responses" { assert_eq!(body["reasoning"]["effort"], "low"); }
                else { assert_eq!(body["reasoning_effort"], "low"); }
            }
            assert_eq!(resolved.thinking_level.as_deref(), Some("high"));
            assert_eq!(resolved.model.extra_options["thinking"]["budget_tokens"], 16000);
            let mut disabled = resolved.clone();
            disabled.thinking_level = Some("off".into());
            assert!(output_recovery_model(&disabled).is_none());
        }
    }

    pub(super) fn test_model(api: &str) -> ResolvedModel {
        ResolvedModel {
            provider: "p".into(),
            command_code: false,
            local_auth: None,
            id: "m".into(),
            api: api.into(),
            base_url: "https://api.openai.com/v1".into(),
            headers: Map::new(),
            reasoning: true,
            thinking_format: None,
            max_tokens_field: "max_completion_tokens",
            context_window: 128_000,
            max_output_tokens: 32_000,
            service_tier: Some("flex".into()),
            temperature: Some(1.0),
            top_p: Some(0.95),
            supports_images: true,
            input_modalities: Vec::new(),
            requires_reasoning_content: false,
            session_affinity_headers: false,
            session_affinity_format: "openai".into(),
            supports_long_cache_retention: true,
            auto_route: false,
            supports_reasoning_effort: true,
            supports_thinking_toggle: true,
            clear_thinking: None,
            extra_options: Map::new(),
        }
    }

    #[test]
    fn lyra_http_follows_system_proxy() {
        const CHILD: &str = "NOVA_PROXY_POLICY_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let proxy = format!("http://{}", listener.local_addr().unwrap());
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "lyra::provider::tests::lyra_http_follows_system_proxy", "--nocapture"])
                .env(CHILD, "1")
                .env("HTTP_PROXY", &proxy).env("http_proxy", &proxy)
                .env_remove("NO_PROXY").env_remove("no_proxy")
                .spawn().unwrap();
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0; 4096];
            let count = stream.read(&mut buffer).unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            assert!(String::from_utf8_lossy(&buffer[..count]).starts_with("GET http://nova-proxy-test.invalid/system "));
            assert!(child.wait().unwrap().success());
            return;
        }
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let response = http_client().get("http://nova-proxy-test.invalid/system")
                .timeout(std::time::Duration::from_secs(3)).send().await.unwrap();
            assert_eq!(response.text().await.unwrap(), "ok");
        });
    }

    #[test]
    fn unknown_finish_reason_degrades_to_stop_when_content_exists() {
        assert_eq!(map_finish_reason(Some("other"), false, true).0, "stop");
        assert_eq!(map_finish_reason(Some("other"), true, true).0, "toolUse");
        let (stop, error) = map_finish_reason(Some("other"), false, false);
        assert_eq!(stop, "error");
        assert_eq!(error.as_deref(), Some("provider finish_reason: other"));
        assert_eq!(map_finish_reason(Some("stop"), false, false).0, "stop");
        assert_eq!(map_finish_reason(None, true, false).0, "toolUse");
    }

    #[test]
    fn transient_stream_decode_errors_are_retryable() {
        assert!(is_retryable_stream_error("Lyra provider HTTP 520 upstream temporarily unavailable"));
        assert!(is_retryable_stream_error(
            "读取响应流失败：error decoding response body"
        ));
        assert!(is_retryable_stream_error("HTTP 503 Service Unavailable"));
        assert!(is_retryable_stream_error("connection reset by peer"));
        assert!(
            !is_retryable_stream_error("provider SSE 连续 90s 无数据"),
            "SSE 空闲应交给外层 continuation 重试"
        );
        assert!(!is_retryable_stream_error("HTTP 401 Unauthorized"));
        assert!(!is_retryable_stream_error("HTTP 403 Forbidden"));
        assert!(!is_retryable_stream_error(
            "Lyra provider 请求失败：HTTP 404 Not Found：{\"error\":{\"code\":\"model_not_found\",\"message\":\"Upstream request failed\"}}"
        ));
        assert!(!is_retryable_stream_error(
            "Lyra provider 请求失败：HTTP 400 Bad Request：{\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Upstream request failed\"}}"
        ));
        assert!(!is_retryable_stream_error("provider 错误：invalid request"));
    }

    #[tokio::test]
    async fn opencode_format_sends_session_routing_header() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 4096];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = socket.read(&mut buf).await.unwrap();
                if read == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..read]);
            }
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: [DONE]\r\n\r\n")
                .await;
            String::from_utf8_lossy(&head).to_string()
        });
        let mut model = test_model("openai-completions");
        model.thinking_format = Some("opencode".into());
        let cancel = Arc::new(AtomicBool::new(false));
        let result = post_stream(
            &reqwest::Client::new(),
            &format!("http://{addr}/v1/chat/completions"),
            &model,
            "key",
            Some("lyra-abc-1"),
            json!({ "model": "m" }),
            &cancel,
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        let head = server.await.unwrap().to_lowercase();
        assert!(head.contains("x-opencode-session: lyra-abc-1"), "{head}");
    }

    #[test]
    fn completions_payload_injects_cache_fields() {
        let model = test_model("openai-completions");
        let body = completions_body(
            &model,
            "系统",
            &[json!({ "role": "user", "content": [{ "type": "text", "text": "你好" }] })],
            &[],
            Some("high"),
            Some("session-1"),
        );
        assert_eq!(body["prompt_cache_key"], "session-1");
        assert_eq!(body["prompt_cache_retention"], "24h");
        assert_eq!(body["service_tier"], "flex");
        assert_eq!(body["temperature"], 1.0);
        assert_eq!(body["top_p"], 0.95);
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"][0]["text"], "你好");
    }

    #[test]
    fn responses_payload_requests_reasoning_summary() {
        let model = test_model("openai-responses");
        let body = responses_body(
            &model,
            "系统",
            &[json!({ "role": "user", "content": [{ "type": "text", "text": "你好" }] })],
            &[],
            Some("high"),
            None,
        );
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["reasoning"]["summary"], "auto");
    }

    #[test]
    fn responses_payload_still_requests_summary_without_effort() {
        let model = test_model("openai-responses");
        let body = responses_body(&model, "系统", &[], &[], None, None);
        assert!(body["reasoning"].get("effort").is_none());
        assert_eq!(body["reasoning"]["summary"], "auto");
    }

    #[test]
    fn responses_payload_keeps_reasoning_off() {
        let model = test_model("openai-responses");
        let body = responses_body(&model, "系统", &[], &[], Some("off"), None);
        assert!(body.get("reasoning").is_none());
    }

    #[test]
    fn text_only_model_downgrades_legacy_images() {
        let messages = vec![json!({ "role": "user", "content": [
            { "type": "text", "text": "看图" },
            { "type": "image", "mimeType": "image/png", "data": "QUJD" },
            { "type": "image_url", "image_url": { "url": "data:image/png;base64,QUJD" } }
        ]})];
        let original = messages.clone();
        for api in ["openai-completions", "openai-responses", "anthropic-messages"] {
            let mut model = test_model(api);
            model.supports_images = false;
            let parts = match api {
                "openai-completions" => completions_messages("sys", &messages, &model)[1]["content"].clone(),
                "openai-responses" => responses_input(&messages, &model)[0]["content"].clone(),
                _ => anthropic_messages(&messages, &model)[0]["content"].clone(),
            };
            let kind = if api == "openai-responses" { "input_text" } else { "text" };
            assert_eq!(parts, json!([
                {"type":kind,"text":"看图"},
                {"type":kind,"text":"[历史图片已省略：当前模型不支持图片输入]"},
                {"type":kind,"text":"[历史图片已省略：当前模型不支持图片输入]"}
            ]), "{api}");
            // 切回视觉模型时，原始图片仍可发送。
            model.supports_images = true;
            let image_only = [json!({"role":"user","content":[messages[0]["content"][1]]})];
            let image = match api {
                "openai-completions" => completions_messages("", &image_only, &model)[1]["content"][0]["image_url"]["url"].clone(),
                "openai-responses" => responses_input(&image_only, &model)[0]["content"][0]["image_url"].clone(),
                _ => anthropic_messages(&image_only, &model)[0]["content"][0]["source"]["data"].clone(),
            };
            assert_eq!(image, if api == "anthropic-messages" { "QUJD" } else { "data:image/png;base64,QUJD" });
        }
        assert_eq!(messages, original);
    }

    #[test]
    fn text_only_tool_images_are_explicitly_omitted_in_all_protocols() {
        for (image, details) in [
            (json!({"type":"image","mimeType":"image/png","data":"QUJD"}), Value::Null),
            (json!({"type":"image_url","image_url":{"url":"data:image/png;base64,QUJD"}}), Value::Null),
            (Value::Null, json!({"images":[{"path":"screenshot.png","imageId":"shot"}]})),
            (Value::Null, json!({"imagePath":"screenshot.png"})),
            (Value::Null, Value::Null),
        ] {
            let has_image = !image.is_null() || !details.is_null();
            let mut message = json!({"role":"toolResult","toolCallId":"call-1","toolName":"read",
                "content":[{"type":"text","text":"tool text"}],"details":details});
            if !image.is_null() { message["content"].as_array_mut().unwrap().push(image); }
            let original = message.clone();
            let messages = std::slice::from_ref(&message);
            let expected = if has_image { "tool text\n\n[历史图片已省略：当前模型不支持图片输入]" } else { "tool text" };
            for api in ["openai-completions", "openai-responses", "anthropic-messages"] {
                let mut model = test_model(api);
                model.supports_images = false;
                match api {
                    "openai-completions" => {
                        let out = completions_messages("", messages, &model);
                        assert_eq!(&out[1..], &[json!({"role":"tool","tool_call_id":"call-1","content":expected})]);
                    }
                    "openai-responses" => assert_eq!(responses_input(messages, &model), vec![json!({
                        "type":"function_call_output","call_id":"call-1","output":expected})]),
                    _ => assert_eq!(anthropic_messages(messages, &model), vec![json!({"role":"user","content":[{
                        "type":"tool_result","tool_use_id":"call-1","content":[{"type":"text","text":expected}],"is_error":false}]})]),
                }
            }
            assert_eq!(message, original);
        }
    }

    #[test]
    fn completions_messages_skip_empty_assistants_without_changing_history() {
        for requires_reasoning in [false, true] {
            let mut model = test_model("openai-completions");
            model.requires_reasoning_content = requires_reasoning;
            let messages = vec![
                json!({"role":"user","content":"任务"}),
                json!({"role":"assistant"}),
                json!({"role":"assistant","content":null}),
                json!({"role":"assistant","content":[]}),
                json!({"role":"assistant","content":[{"type":"text","text":""},{"type":"text","text":""}]}),
                json!({"role":"assistant","content":[{"type":"text","text":" \n\t"}]}),
                json!({"role":"assistant","api":model.api,"provider":model.provider,"model":model.id,
                    "content":[{"type":"thinking","thinking":"中断的思考"}]}),
                json!({"role":"assistant","api":model.api,"provider":model.provider,"model":model.id,
                    "content":[{"type":"thinking","thinking":"先读文件"},{"type":"text","text":"  我来读一下  "}]}),
                json!({"role":"assistant","content":[{"type":"toolCall","id":"call-1","name":"read","arguments":{"path":"a.rs"}}]}),
                json!({"role":"toolResult","toolCallId":"call-1","content":[{"type":"text","text":"文件内容"}]}),
                json!({"role":"user","content":"继续"}),
            ];
            let original = messages.clone();
            let out = completions_messages("sys", &messages, &model);
            assert_eq!(out.len(), 6);
            assert_eq!(out[0], json!({"role":"system","content":"sys"}));
            assert_eq!(out[1], json!({"role":"user","content":[{"type":"text","text":"任务"}]}));
            assert_eq!(out[2]["content"], "  我来读一下  ");
            assert_eq!(out[3]["role"], "assistant");
            assert!(out[3]["content"].is_null());
            assert_eq!(out[3]["tool_calls"], json!([{"id":"call-1","type":"function",
                "function":{"name":"read","arguments":"{\"path\":\"a.rs\"}"}}]));
            assert_eq!(out[4], json!({"role":"tool","tool_call_id":"call-1","content":"文件内容"}));
            assert_eq!(out[5], json!({"role":"user","content":[{"type":"text","text":"继续"}]}));
            if requires_reasoning {
                assert_eq!(out[2]["reasoning_content"], "先读文件");
                assert_eq!(out[3]["reasoning_content"], "");
            } else {
                assert!(out[2].get("reasoning_content").is_none());
                assert!(out[3].get("reasoning_content").is_none());
            }
            assert_eq!(messages, original);
        }
    }

    #[test]
    fn completions_messages_convert_tool_flow() {
        let model = test_model("openai-completions");
        let messages = vec![
            json!({ "role": "user", "content": [{ "type": "text", "text": "任务" }] }),
            json!({ "role": "assistant", "content": [
                { "type": "text", "text": "我来读一下" },
                { "type": "toolCall", "id": "call-1", "name": "read", "arguments": { "path": "a.rs" } }
            ] }),
            json!({ "role": "toolResult", "toolCallId": "call-1", "toolName": "read",
                    "content": [{ "type": "text", "text": "文件内容" }] }),
        ];
        let out = completions_messages("sys", &messages, &model);
        assert_eq!(out[2]["role"], "assistant");
        assert_eq!(out[2]["tool_calls"][0]["id"], "call-1");
        assert_eq!(
            out[2]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a.rs\"}"
        );
        assert_eq!(out[3]["role"], "tool");
        assert_eq!(out[3]["content"], "文件内容");
    }

    #[test]
    fn anthropic_screenshots_follow_all_parallel_tool_results() {
        let model = test_model("anthropic-messages");
        let mut messages = vec![json!({ "role": "assistant", "content": [
            { "type": "toolCall", "id": "a", "name": "browser", "arguments": {} },
            { "type": "toolCall", "id": "b", "name": "read", "arguments": {} }
        ]})];
        messages.push(json!({ "role": "toolResult", "toolCallId": "a", "content": [
            { "type": "text", "text": "shot" }, { "type": "image", "mimeType": "image/png", "data": "QUJD" }
        ]}));
        messages.push(json!({ "role": "toolResult", "toolCallId": "b", "content": [{ "type": "text", "text": "ok" }] }));
        messages.push(json!({ "role": "user", "content": "继续" }));
        let out = anthropic_messages(&messages, &model);
        assert_eq!(out.len(), 3);
        let content = out[1]["content"].as_array().unwrap();
        assert_eq!(content[0]["tool_use_id"], "a");
        assert_eq!(content[1]["tool_use_id"], "b");
        assert_eq!(content.last().unwrap()["type"], "image");
        assert_eq!(out[2]["content"][0]["text"], "继续");
    }

    #[test]
    fn completions_screenshots_follow_all_parallel_tool_results() {
        let model = test_model("openai-completions");
        for image_index in 0..3 {
            for continued in [false, true] {
                let mut messages = vec![json!({ "role": "assistant", "content":
                    (0..3).map(|i| json!({
                        "type": "toolCall", "id": format!("call-{i}"),
                        "name": "browser", "arguments": {}
                    })).collect::<Vec<_>>()
                })];
                for i in 0..3 {
                    let mut content = vec![json!({ "type": "text", "text": format!("result-{i}") })];
                    if i == image_index {
                        content.push(json!({ "type": "image", "mimeType": "image/png", "data": "QUJD" }));
                    }
                    messages.push(json!({ "role": "toolResult", "toolCallId": format!("call-{i}"), "content": content }));
                }
                if continued {
                    messages.push(json!({ "role": "user", "content": "继续" }));
                }
                let out = completions_messages("sys", &messages, &model);
                for i in 0..3 {
                    assert_eq!(out[i + 2]["role"], "tool", "image={image_index}, continued={continued}");
                    assert_eq!(out[i + 2]["tool_call_id"], format!("call-{i}"));
                    assert_eq!(out[i + 2]["content"], format!("result-{i}"));
                }
                assert_eq!(out[5]["role"], "user");
                assert_eq!(out[5]["content"][1]["image_url"]["url"], "data:image/png;base64,QUJD");
                assert_eq!(out.len(), if continued { 7 } else { 6 });
                if continued {
                    assert_eq!(out[6]["content"][0]["text"], "继续");
                }
            }
        }
    }

    #[test]
    fn multimodal_tool_results_keep_browser_screenshots() {
        let model = test_model("openai-completions");
        let image_path = std::env::temp_dir().join(format!(
            "nova-browser-provider-test-{}.png",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&image_path, b"ABC").unwrap();
        let messages = vec![json!({
            "role": "toolResult", "toolCallId": "shot", "toolName": "browser",
            "content": [{ "type": "text", "text": "当前页面" }],
            "details": { "imagePath": image_path }
        })];
        let out = completions_messages("sys", &messages, &model);
        let _ = std::fs::remove_file(image_path);
        assert_eq!(out[1]["role"], "tool");
        assert_eq!(out[2]["content"][0]["type"], "text");
        assert_eq!(out[2]["content"][1]["type"], "image_url");
        assert_eq!(
            out[2]["content"][1]["image_url"]["url"],
            "data:image/png;base64,QUJD"
        );
    }

    #[test]
    fn responses_replays_pi_ids_and_options() {
        let mut model = test_model("openai-responses");
        model.max_output_tokens = 1;
        model.extra_options.insert("tool_choice".into(), json!("auto"));
        let messages = vec![
            json!({"role":"assistant", "model":"m", "provider":"p", "api":"openai-responses", "content":[
                {"type":"thinking", "thinkingSignature":"{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"opaque\",\"summary\":[]}"},
                {"type":"toolCall", "id":"call_1|fc_1", "name":"read", "arguments":{}}
            ]}),
            json!({"role":"toolResult", "toolCallId":"call_1|fc_1", "content":[]})
        ];
        let body = responses_body(&model, "sys", &messages, &[], None, None);
        assert_eq!(body["max_output_tokens"], 16);
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["input"][0]["encrypted_content"], "opaque");
        assert!(body["input"][1].get("id").is_none(), "store=false must not replay item ids");
        assert_eq!(body["input"][1]["call_id"], "call_1");
        assert_eq!(body["input"][1]["call_id"], body["input"][2]["call_id"]);
        model.id = "other".into();
        let input = responses_input(&messages, &model);
        assert_eq!(input[0]["type"], "function_call");
        assert!(input[0].get("id").is_none());
        let usage = responses_usage(&json!({"input_tokens":100,"output_tokens":10,
            "input_tokens_details":{"cached_tokens":60,"cache_write_tokens":20},
            "output_tokens_details":{"reasoning_tokens":5}}));
        assert_eq!(usage["input"], 20);
        assert_eq!(usage["cacheWrite"], 20);
        assert_eq!(usage["reasoning"], 5);
    }

    #[tokio::test]
    async fn raw_received_body_precedes_sse_and_json_decoding() {
        use std::io::{Read,Write};
        for (content_type,source) in [
            ("text/event-stream",": heartbeat\r\ndata: {\"marker\":\"你好🙂\"}\r\n\r\ndata: [DONE]\r\n\r\n"),
            ("application/json","{\"marker\":\"你好🙂\"}")
        ] {
            let temp=tempfile::tempdir().unwrap();
            let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address=listener.local_addr().unwrap();
            let server=std::thread::spawn(move||{
                let (mut socket,_)=listener.accept().unwrap();
                socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                socket.read(&mut [0;8192]).unwrap();
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",source.len()).unwrap();
                for chunk in source.as_bytes().chunks(3) {socket.write_all(chunk).unwrap();}
            });
            let mut response=reqwest::Client::builder().no_proxy().build().unwrap()
                .get(format!("http://{address}")).send().await.unwrap();
            let (mut capture,id)=crate::lyra::raw_provider::Capture::fixture(temp.path());
            let mut observed=Vec::new();
            read_responses_data(&mut response,&Arc::new(AtomicBool::new(false)),&mut capture,|data|{
                if !data.is_empty(){observed.push(serde_json::from_str::<Value>(data).unwrap());}
                Ok(SseProgress::Continue)
            }).await.unwrap();
            assert_eq!(observed,vec![json!({"marker":"你好🙂"})]);
            capture.finish("stop",&[json!({"type":"text","text":"你好🙂"})]);drop(capture);
            server.join().unwrap();
            let start=std::time::Instant::now();
            let actual=loop{
                if let Ok(value)=crate::lyra::raw_provider::read_exact(temp.path(),"lyra-raw-fixture",&id){break value;}
                assert!(start.elapsed()<std::time::Duration::from_secs(5),"raw diagnostic writer did not publish");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            };
            let raw=base64::engine::general_purpose::STANDARD.decode(actual["rawBase64"].as_str().unwrap()).unwrap();
            assert_eq!(raw,source.as_bytes(),"raw bytes must equal actual received body before parser");
            assert_eq!(actual["meta"]["textParts"],1);
            assert_eq!(actual["meta"]["formalTools"],0);
        }
    }

    async fn raw_fixture_record(root:&std::path::Path,id:&str)->Value{
        let start=std::time::Instant::now();
        loop{
            if let Ok(value)=crate::lyra::raw_provider::read_exact(root,"lyra-raw-fixture",id){return value;}
            assert!(start.elapsed()<std::time::Duration::from_secs(5),"raw writer fixture did not publish");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn raw_http_first_delta_and_final_precede_stalled_writer_release(){
        use std::io::{Read,Write};
        const FIRST:&str="data: {\"delta\":\"first\"}\r\n\r\n";
        const LAST:&str="data: {\"delta\":\" second\"}\r\n\r\ndata: [DONE]\r\n\r\n";
        let mut baseline=None;
        for enabled in [false,true]{
            let temp=tempfile::tempdir().unwrap();
            let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address=listener.local_addr().unwrap();
            let (continue_tx,continue_rx)=std::sync::mpsc::channel();
            let server=std::thread::spawn(move||{
                let (mut socket,_)=listener.accept().unwrap();
                socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                socket.read(&mut [0;8192]).unwrap();
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FIRST}",FIRST.len()+LAST.len()).unwrap();
                socket.flush().unwrap();
                continue_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                socket.write_all(LAST.as_bytes()).unwrap();
            });
            let mut response=reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{address}")).send().await.unwrap();
            let (mut capture,mut stalled)=if enabled{
                let (capture,id,latch)=crate::lyra::raw_provider::Capture::fixture_stalled(temp.path());
                (capture,Some((id,latch)))
            }else{(crate::lyra::raw_provider::Capture::disabled(),None)};
            let (first_tx,first_rx)=tokio::sync::oneshot::channel();
            let task=tokio::spawn(async move{
                let mut first_tx=Some(first_tx);
                let mut result=StreamResult::empty();
                let mut deltas=Vec::new();
                read_sse(&mut response,&Arc::new(AtomicBool::new(false)),false,&mut capture,|data|{
                    if !data.is_empty(){
                        let v:Value=serde_json::from_str(data).unwrap();
                        push_delta(&mut result,"text",v["delta"].as_str().unwrap(),&mut |event|{
                            if let StreamEvent::TextDelta(delta)=event{
                                if let Some(tx)=first_tx.take(){let _=tx.send(delta.clone());}
                                deltas.push(delta);
                            }
                        });
                    }
                    Ok(SseProgress::Continue)
                }).await.unwrap();
                capture.finish("stop",&result.content);drop(capture);
                (result.content,deltas)
            });
            // The HTTP server cannot emit the final chunk until a real parser
            // text-delta event is received; the writer is still blocked.
            let first=tokio::time::timeout(std::time::Duration::from_secs(5),first_rx).await.unwrap().unwrap();
            assert_eq!(first,"first");continue_tx.send(()).unwrap();
            let final_result=tokio::time::timeout(std::time::Duration::from_secs(5),task).await.unwrap().unwrap();
            assert_eq!(final_result.0,[json!({"type":"text","text":"first second"})]);
            assert_eq!(final_result.1,["first"," second"]);
            server.join().unwrap();
            if let Some((id,latch))=stalled.as_mut(){
                assert_eq!(baseline.as_ref(),Some(&final_result));
                assert!(!temp.path().join("alkaid/provider-raw-v1").exists(),"no file I/O before writer release");
                latch.saturate();latch.release();
                let record=raw_fixture_record(temp.path(),id).await;
                assert_eq!(base64::engine::general_purpose::STANDARD.decode(record["rawBase64"].as_str().unwrap()).unwrap(),format!("{FIRST}{LAST}").as_bytes());
                assert_eq!(record["meta"]["protocolTerminal"],true);assert_eq!(record["meta"]["formalTools"],0);
                assert_eq!(record["meta"]["loss"]["busy"],1);
            }else{baseline=Some(final_result);}
        }
    }

    #[tokio::test]
    async fn raw_recoverable_candidate_then_more_content_and_disconnect_is_partial(){
        use std::io::{Read,Write};
        const SOURCE:&str="data: {\"finish\":\"candidate\"}\n\ndata: {\"delta\":\"later\"}\n\n";
        let temp=tempfile::tempdir().unwrap();
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let address=listener.local_addr().unwrap();
        let (read_tx,read_rx)=std::sync::mpsc::channel();
        let server=std::thread::spawn(move||{
            let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            socket.read(&mut [0;8192]).unwrap();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{SOURCE}",SOURCE.len()+100).unwrap();
            socket.flush().unwrap();read_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        });
        let mut response=reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{address}")).send().await.unwrap();
        let (mut cap,id)=crate::lyra::raw_provider::Capture::fixture(temp.path());
        let mut later=false;
        assert!(read_sse(&mut response,&Arc::new(AtomicBool::new(false)),false,&mut cap,|data|{
            if data.contains("candidate"){Ok(SseProgress::Recoverable)}
            else{
                if data.contains("later"){later=true;read_tx.send(()).unwrap();}
                Ok(SseProgress::Continue)
            }
        }).await.is_err());
        assert!(later);drop(cap);server.join().unwrap();
        let record=raw_fixture_record(temp.path(),&id).await;
        assert_eq!(record["meta"]["providerFinishCandidateSeen"],true);
        assert_eq!(record["meta"]["protocolTerminal"],false);
        assert_eq!(record["meta"]["transportEof"],false);
        assert_eq!(record["meta"]["rawState"],"partial_observed");
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(record["rawBase64"].as_str().unwrap()).unwrap(),SOURCE.as_bytes());
    }

    #[tokio::test]
    async fn raw_http_decoded_credential_deltas_are_dropped_without_changing_real_text(){
        use std::io::{Read,Write};
        let known=vec![b"isolated-cookie-one".to_vec()];
        for sensitive in [true,false]{
            let (a,b,c,expected)=if sensitive{("isolated-","\\u0063ookie-","one","isolated-cookie-one")}
                else{("ordinary ","\\u0061nswer ","here","ordinary answer here")};
            let source=format!("data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{a}\"}}}}]}}\r\n\r\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{b}\"}}}}]}}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{c}\"}}}}]}}\n\ndata: [DONE]\n\n");
            let temp=tempfile::tempdir().unwrap();
            let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let address=listener.local_addr().unwrap();
            let body=source.clone();
            let server=std::thread::spawn(move||{
                let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                socket.read(&mut [0;8192]).unwrap();
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
                for part in body.as_bytes().chunks(7){socket.write_all(part).unwrap();}
            });
            let mut response=reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{address}")).send().await.unwrap();
            let (mut cap,id)=crate::lyra::raw_provider::Capture::fixture_secrets(temp.path(),"sse",200,known.clone());
            let mut result=StreamResult::empty();let mut parsed=String::new();
            read_sse(&mut response,&Arc::new(AtomicBool::new(false)),false,&mut cap,|data|{
                if !data.is_empty(){
                    let v:Value=serde_json::from_str(data).unwrap();
                    let text=v.pointer("/choices/0/delta/content").unwrap().as_str().unwrap();
                    push_delta(&mut result,"text",text,&mut |event|if let StreamEvent::TextDelta(delta)=event{parsed.push_str(&delta)});
                }
                Ok(SseProgress::Continue)
            }).await.unwrap();
            assert_eq!(parsed,expected);assert_eq!(result.content[0]["text"],expected);
            cap.finish("stop",&result.content);drop(cap);server.join().unwrap();
            let record=raw_fixture_record(temp.path(),&id).await;
            assert_eq!(record["meta"]["observedBytes"],source.len());assert_eq!(record["meta"]["protocolTerminal"],true);
            if sensitive{
                assert_eq!(record["meta"]["rawState"],"credential_like_response_discarded");
                assert!(record["rawBase64"].is_null());
                assert!(!std::fs::read_to_string(temp.path().join("alkaid/provider-raw-v1").join(format!("{id}.json"))).unwrap().contains(expected));
            }else{
                assert_eq!(record["meta"]["rawState"],"observed_protocol_terminal");
                assert_eq!(base64::engine::general_purpose::STANDARD.decode(record["rawBase64"].as_str().unwrap()).unwrap(),source.as_bytes());
            }
        }
    }

    #[tokio::test]
    async fn raw_http_error_prefix_survives_read_failure_without_changing_error_text(){
        use std::io::{Read,Write};
        const SOURCE:&str="{\"error\":\"fixture-error-body\"}";
        for complete in [true,false]{
            let temp=tempfile::tempdir().unwrap();
            let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let address=listener.local_addr().unwrap();
            let server=std::thread::spawn(move||{
                let (mut socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                socket.read(&mut [0;8192]).unwrap();
                write!(socket,"HTTP/1.1 503 Service Unavailable\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{SOURCE}\r\n",SOURCE.len()).unwrap();
                socket.flush().unwrap();
                if complete{socket.write_all(b"0\r\n\r\n").unwrap();}
                else{std::thread::sleep(std::time::Duration::from_millis(100));}
            });
            let response=reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{address}")).send().await.unwrap();
            assert_eq!(response.status().as_u16(),503);
            let (mut cap,id)=crate::lyra::raw_provider::Capture::fixture_status(temp.path(),"http_error",503);cap.http_error();
            let display=read_http_error_body(response,&mut cap).await;drop(cap);server.join().unwrap();
            assert_eq!(display,if complete{SOURCE.as_bytes()}else{b""});
            let record=raw_fixture_record(temp.path(),&id).await;
            assert_eq!(record["meta"]["httpStatus"],503);assert_eq!(record["meta"]["outcome"],"http_error");
            assert_eq!(record["meta"]["transportEof"],complete);
            assert_eq!(record["meta"]["rawState"],if complete{"observed_eof"}else{"partial_observed"});
            assert_eq!(base64::engine::general_purpose::STANDARD.decode(record["rawBase64"].as_str().unwrap()).unwrap(),SOURCE.as_bytes());
        }
    }

    #[tokio::test]
    async fn sse_comment_heartbeat_reports_activity() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            socket.read(&mut [0; 8192]).unwrap();
            let body = ": heartbeat\n\n";
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        let mut response = reqwest::Client::builder().no_proxy().build().unwrap()
            .get(format!("http://{address}")).send().await.unwrap();
        let mut activity = 0;
        read_sse(&mut response, &Arc::new(AtomicBool::new(false)), false, &mut crate::lyra::raw_provider::Capture::disabled(), |data| {
            assert!(data.is_empty(), "注释心跳不能变成模型内容");
            activity += 1;
            Ok(SseProgress::Continue)
        }).await.unwrap();
        server.join().unwrap();
        assert!(activity > 0);
    }

    #[tokio::test]
    async fn responses_stream_terminal_backfills_without_duplicates() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            let mut request = [0; 8192];
            socket.read(&mut request).unwrap();
            let events = vec![
                json!({"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","call_id":"a","id":"fc_a","name":"read","arguments":""}}),
                json!({"type":"response.output_item.added","output_index":3,"item":{"type":"function_call","call_id":"b","id":"fc_b","name":"bash","arguments":""}}),
                json!({"type":"response.function_call_arguments.delta","output_index":2,"delta":"{\"path\":\"a\"}"}),
                json!({"type":"response.function_call_arguments.done","output_index":3,"arguments":"{\"command\":\"pwd\"}"}),
                json!({"type":"response.output_text.delta","output_index":1,"delta":"Reading"}),
                json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"rs_1","summary":[]}}),
                json!({"type":"response.completed","response":{"status":"completed","output":[
                    {"type":"reasoning","id":"rs_1","encrypted_content":"secret","summary":[]},
                    {"type":"message","id":"msg_1","phase":"commentary","content":[{"type":"output_text","text":"Reading"}]},
                    {"type":"function_call","call_id":"a","id":"fc_a","name":"read","arguments":"{\"path\":\"a\"}"},
                    {"type":"function_call","call_id":"b","id":"fc_b","name":"bash","arguments":"{\"command\":\"pwd\"}"}
                ]}}),
            ];
            let body = events.iter().map(|e| format!("data: {e}\n\n")).collect::<String>();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        let mut model = test_model("openai-responses");
        model.base_url = format!("http://{address}");
        let result = stream_responses(&reqwest::Client::builder().no_proxy().build().unwrap(), &model, "", json!({}), None,
            &Arc::new(AtomicBool::new(false)), &mut |_| {}).await.unwrap();
        server.join().unwrap();
        assert_eq!(result.stop_reason, "toolUse");
        assert_eq!(result.content.len(), 4);
        assert_eq!(result.content[1]["text"], "Reading");
        assert_eq!(result.content[2]["id"], "a|fc_a");
        let signature: Value = serde_json::from_str(result.content[0]["thinkingSignature"].as_str().unwrap()).unwrap();
        assert_eq!(signature["encrypted_content"], "secret");
    }

    #[test]
    fn responses_signatures_roundtrip_in_order() {
        let model = test_model("openai-responses");
        let output = json!({"status":"completed", "output":[
            {"type":"reasoning", "id":"rs_1", "summary":[], "encrypted_content":"opaque"},
            {"type":"message", "id":"msg_1", "phase":"commentary", "content":[{"type":"output_text", "text":"Reading"}]},
            {"type":"function_call", "id":"fc_1", "call_id":"call_1", "name":"read", "arguments":"{}"},
            {"type":"message", "id":"msg_2", "phase":"final_answer", "content":[{"type":"refusal", "refusal":"No"}]}
        ]});
        let mut result = StreamResult::empty();
        parse_responses_object(&output, &mut result, &mut vec![]);
        assert_eq!(result.content[2]["id"], "call_1|fc_1");
        assert_eq!(result.content[3]["text"], "No");
        let messages = vec![json!({"role":"assistant", "model":"m", "provider":"p", "api":"openai-responses", "content":result.content}),
            json!({"role":"toolResult", "toolCallId":"call_1|fc_1", "content":[]})];
        let replay = responses_input(&messages, &model);
        // store=false: no item ids (upstream would 404), but encrypted reasoning and call_id survive.
        assert!(replay.iter().all(|item| item.get("id").is_none()));
        assert_eq!(replay[0]["encrypted_content"], "opaque");
        assert_eq!(replay[2]["call_id"], "call_1");
        let mut stored = model.clone();
        stored.extra_options.insert("store".into(), json!(true));
        let replay = responses_input(&messages, &stored);
        assert_eq!(replay[0], output["output"][0]);
        assert_eq!(replay[1]["phase"], "commentary");
        assert_eq!(replay[1]["id"], "msg_1");
        assert_eq!(replay[2]["id"], "fc_1");
        assert_eq!(replay[3]["phase"], "final_answer");
        let completions = completions_messages("sys", &messages, &model);
        assert_eq!(completions[1]["tool_calls"][0]["id"], completions[2]["tool_call_id"]);
        assert!(!completions[2]["tool_call_id"].as_str().unwrap().contains('|'));
        assert_ne!(replay_tool_id(&format!("{}|a", "c".repeat(100))), replay_tool_id(&format!("{}|b", "c".repeat(100))));
        assert_eq!(responses_body(&model, "sys", &[], &[], None, None)["include"], json!(["reasoning.encrypted_content"]));
    }

    #[test]
    fn responses_input_flattens_tool_calls() {
        let messages = vec![
            json!({ "role": "assistant", "content": [
                { "type": "thinking", "thinking": "想一下" },
                { "type": "text", "text": "读文件" },
                { "type": "toolCall", "id": "call-9", "name": "bash", "arguments": { "command": "ls" } }
            ] }),
            json!({ "role": "toolResult", "toolCallId": "call-9", "toolName": "bash",
                    "content": [{ "type": "text", "text": "ok" }] }),
        ];
        let model = test_model("openai-responses");
        let out = responses_input(&messages, &model);
        assert_eq!(out[0]["type"], "message");
        assert_eq!(out[0]["content"][0]["type"], "output_text");
        assert_eq!(out[1]["type"], "function_call");
        assert_eq!(out[1]["call_id"], "call-9");
        assert_eq!(out[2]["type"], "function_call_output");
    }

    #[test]
    fn missing_cache_and_partial_usage_are_marked_without_guessing() {
        let usage = completions_usage(&json!({"prompt_tokens": 100, "completion_tokens": 20,
            "completion_tokens_details": {"reasoning_tokens": 5}}));
        assert_eq!(usage["cacheUnknown"], true);
        assert_eq!(usage["reasoning"], 5);
        let missing = responses_usage(&json!({"input_tokens": 100}));
        assert_eq!(missing["cacheUnknown"], true);
        assert_eq!(missing["usageIncomplete"], true);
        assert!(missing.get("reasoning").is_none());
        let mut anthropic = json!({});
        anthropic_usage(&json!({"input_tokens": 100, "cache_read_input_tokens": 40}), &mut anthropic);
        anthropic_usage(&json!({"input_tokens": 100, "output_tokens": 5}), &mut anthropic);
        assert_eq!(anthropic["cacheUnknown"], false);
        assert_eq!(anthropic["cacheRead"], 40);
    }

    #[test]
    fn cache_read_ratio_is_independent_of_generated_output_for_each_protocol() {
        let ratio = |usage: &Value| crate::usage::input_cache_hit_rate(
            usage["input"].as_u64().unwrap(), usage["cacheRead"].as_u64().unwrap(),
            usage["cacheWrite"].as_u64().unwrap_or(0));
        let mut combined = json!({});
        for output in [1, 90_000] {
            let chat = completions_usage(&json!({
                "prompt_tokens":1000,"completion_tokens":output,
                "prompt_tokens_details":{"cached_tokens":600},
                "completion_tokens_details":{"cached_tokens":output,"reasoning_tokens":output}
            }));
            let responses = responses_usage(&json!({
                "input_tokens":1000,"output_tokens":output,
                "input_tokens_details":{"cached_tokens":600,"cache_write_tokens":100},
                "output_tokens_details":{"cached_tokens":output,"reasoning_tokens":output}
            }));
            let mut anthropic=json!({});
            anthropic_usage(&json!({"input_tokens":300,"cache_read_input_tokens":600,
                "cache_creation_input_tokens":100}), &mut anthropic);
            anthropic_usage(&json!({"output_tokens":output}), &mut anthropic);
            let compat = completions_usage(&json!({"prompt_tokens":1000,
                "completion_tokens":output,"prompt_cache_hit_tokens":600}));
            for (u, uncached, write) in [(&chat,400,0),(&responses,300,100),(&anthropic,300,100),(&compat,400,0)] {
                assert_eq!(u["input"],uncached);
                assert_eq!(u["cacheRead"],600);
                assert_eq!(u["cacheWrite"].as_u64().unwrap_or(0),write);
                assert_eq!(u["output"],output);
                assert_eq!(u["totalTokens"],1000+output);
                assert_eq!(ratio(u),0.6);
                crate::lyra::prompt::merge_usage(&mut combined,u,true);
            }
        }
        let short = completions_usage(&json!({"prompt_tokens":100,"completion_tokens":70_000,
            "prompt_tokens_details":{"cached_tokens":90}}));
        crate::lyra::prompt::merge_usage(&mut combined,&short,true);
        assert!((ratio(&combined)-4890.0/8100.0).abs()<1e-12);
        let no_detail=completions_usage(&json!({"prompt_tokens":1000,"completion_tokens":90000,
            "completion_tokens_details":{"cached_tokens":90000}}));
        assert_eq!(no_detail["cacheUnknown"],true);
        assert_eq!(ratio(&no_detail),0.0);
    }

    #[test]
    fn usage_splits_cached_tokens() {
        let usage = completions_usage(&json!({
            "prompt_tokens": 1000, "completion_tokens": 50,
            "prompt_tokens_details": { "cached_tokens": 800 }
        }));
        assert_eq!(usage["input"], 200);
        assert_eq!(usage["cacheRead"], 800);
        assert_eq!(usage["totalTokens"], 1050);
    }

    #[test]
    fn anthropic_body_converts_tool_flow_and_cache() {
        let mut model = test_model("anthropic-messages");
        model.supports_long_cache_retention = false;
        let tool = Tool {
            name: "read",
            description: "读文件".into(),
            parameters: json!({ "type": "object" }),
        };
        let messages = vec![
            json!({ "role": "user", "content": [
                { "type": "text", "text": "看这张图" },
                { "type": "image", "mimeType": "image/png", "data": "QUJD" }
            ] }),
            json!({ "role": "assistant", "content": [
                { "type": "thinking", "thinking": "想一下" },
                { "type": "text", "text": "读文件" },
                { "type": "toolCall", "id": "toolu-1", "name": "read", "arguments": { "path": "a.rs" } }
            ] }),
            json!({ "role": "toolResult", "toolCallId": "toolu-1", "toolName": "read",
                    "isError": false, "content": [{ "type": "text", "text": "内容" }] }),
        ];
        let body = anthropic_body(
            &model,
            "系统提示",
            &messages,
            std::slice::from_ref(&tool),
            Some("high"),
        );
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][0]["name"], "read");
        assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["thinking"]["budget_tokens"], 32768.min(32_000 - 1024));
        let out = &body["messages"];
        assert_eq!(out[0]["content"][1]["source"]["media_type"], "image/png");
        // 与 pi 一致：无签名思考降级文本，不丢失上下文。
        assert_eq!(out[1]["content"][0]["text"], "想一下");
        assert_eq!(out[1]["content"][1]["type"], "text");
        assert_eq!(out[1]["content"][2]["type"], "tool_use");
        assert_eq!(out[1]["content"][2]["input"]["path"], "a.rs");
        assert_eq!(out[2]["content"][0]["type"], "tool_result");
        assert_eq!(out[2]["content"][0]["tool_use_id"], "toolu-1");
        assert_eq!(out[2]["content"][0]["cache_control"], json!({"type":"ephemeral"}));
        assert!(out[0]["content"][1].get("cache_control").is_none());
    }

    #[test]
    fn anthropic_cache_retention_and_history_breakpoints() {
        let mut model = test_model("anthropic-messages");
        model.supports_long_cache_retention = false;
        let tools = [Tool { name: "read", description: "read".into(), parameters: json!({"type":"object"}) }];
        let messages = [json!({"role":"user","content":[
            {"type":"text","text":"question"},
            {"type":"image","mimeType":"image/png","data":"QUJD"}
        ]})];
        // 不需要额外配置：官方默认 1h，未知兼容端点默认短缓存。
        for (url, expected) in [
            ("https://api.anthropic.com/v1", json!({"type":"ephemeral","ttl":"1h"})),
            ("https://compatible.example/v1", json!({"type":"ephemeral"})),
        ] {
            model.base_url = url.into();
            let body = anthropic_body(&model, "system", &messages, &tools, None);
            assert_eq!(body["system"][0]["cache_control"], expected);
            assert_eq!(body["tools"][0]["cache_control"], expected);
            assert_eq!(body["messages"][0]["content"][1]["cache_control"], expected);
        }
        for (retention, supported, expected) in [
            ("none", false, Value::Null),
            ("short", true, json!({"type":"ephemeral"})),
            ("long", false, json!({"type":"ephemeral"})),
            ("long", true, json!({"type":"ephemeral","ttl":"1h"})),
        ] {
            model.supports_long_cache_retention = supported;
            model.extra_options.insert("cacheRetention".into(), json!(retention));
            let body = anthropic_body(&model, "system", &messages, &tools, None);
            assert!(body.get("cacheRetention").is_none());
            assert_eq!(body["system"][0]["cache_control"], expected);
            assert_eq!(body["tools"][0]["cache_control"], expected);
            assert_eq!(body["messages"][0]["content"][1]["cache_control"], expected);
            assert!(body["messages"][0]["content"][0].get("cache_control").is_none());
        }
        model.supports_long_cache_retention = false;
        for (url, long) in [("https://api.anthropic.com/v1", true),
            ("https://api.anthropic.com.example.org/v1", false)] {
            model.base_url = url.into();
            let body = anthropic_body(&model, "", &messages, &[], None);
            assert_eq!(body["messages"][0]["content"][1]["cache_control"].get("ttl").is_some(), long);
        }
        let assistant = [json!({"role":"assistant","content":[{"type":"text","text":"prefill"}]})];
        let body = anthropic_body(&model, "", &assistant, &[], None);
        assert!(body["messages"][0]["content"][0].get("cache_control").is_none());
        let empty = anthropic_body(&model, "", &[], &[], None);
        assert_eq!(empty["messages"], json!([]));
        assert!(empty.get("tools").is_none() && empty.get("system").is_none(), "无工具时不能发 tools: null");
        model.id = "claude-haiku-5-5[1m]".into();
        assert_eq!(anthropic_body(&model, "", &[], &[], None)["model"], "claude-haiku-5-5", "中转不认 [1m] 后缀");
        // provider 级配置在切换协议后也不能泄漏客户端字段。
        assert!(completions_body(&model, "", &[], &[], None, None).get("cacheRetention").is_none());
        assert!(responses_body(&model, "", &[], &[], None, None).get("cacheRetention").is_none());
    }

    #[test]
    fn zai_thinking_sends_clear_thinking() {
        let mut model = test_model("openai-completions");
        model.thinking_format = Some("zai".into());
        model.clear_thinking = Some(true);
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("high"));
        assert_eq!(body["thinking"], json!({ "type": "enabled", "clear_thinking": true }));
        // GLM-5.3 思考深度只认 reasoning_effort。
        assert_eq!(body["reasoning_effort"], json!("high"));

        // Some(false)：Preserved Thinking。
        model.clear_thinking = Some(false);
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("max"));
        assert_eq!(
            body["thinking"],
            json!({ "type": "enabled", "clear_thinking": false })
        );

        // None：交给端点默认值，不造多余字段。
        model.clear_thinking = None;
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("off"));
        assert_eq!(body["thinking"], json!({ "type": "disabled" }));
    }

    #[test]
    fn clear_thinking_applies_regardless_of_thinking_format() {
        // 无 thinking_format：只新建 thinking 对象带 clear_thinking，reasoning_effort 照旧。
        let mut model = test_model("openai-completions");
        model.clear_thinking = Some(true);
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("high"));
        assert_eq!(body["thinking"], json!({ "clear_thinking": true }));
        assert_eq!(body["reasoning_effort"], json!("high"));

        model.thinking_format = Some("qwen".into());
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("high"));
        assert_eq!(body["enable_thinking"], json!(true));
        assert_eq!(body["thinking"], json!({ "clear_thinking": true }));
    }

    #[test]
    fn qwen_and_kimi_styles_send_levels() {
        // qwen 中转：enable_thinking 之外默认也发档位，可显式关掉。
        let mut model = test_model("openai-completions");
        model.thinking_format = Some("qwen".into());
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("high"));
        assert_eq!(body["enable_thinking"], json!(true));
        assert_eq!(body["reasoning_effort"], json!("high"));

        model.supports_reasoning_effort = false;
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("high"));
        assert!(body.get("reasoning_effort").is_none());

        // kimi 风格：只发 reasoning_effort，不造 thinking / enable_thinking。
        model.thinking_format = Some("kimi".into());
        let mut body = json!({});
        apply_reasoning_completions(&mut body, &model, Some("max"));
        assert!(body.get("reasoning_effort").is_none());
        model.supports_reasoning_effort = true;
        apply_reasoning_completions(&mut body, &model, Some("max"));
        assert_eq!(body["reasoning_effort"], json!("max"));
        assert!(body.get("thinking").is_none());
        assert!(body.get("enable_thinking").is_none());
    }

    #[test]
    fn claude_versions_pick_adaptive_thinking_and_keep_xhigh() {
        for (id, version) in [("claude-opus-4-6", Some((4, 6))), ("claude-sonnet-4.6", Some((4, 6))), ("claude-opus-5-5", Some((5, 5))),
            ("claude-5-fable-low", Some((5, 0))), ("claude-3-5-sonnet-20241022", Some((3, 5))), ("claude-sonnet-4-20250514", Some((4, 0))),
            ("anthropic/claude-haiku-4-5", Some((4, 5))), ("gpt-5", None)] {
            assert_eq!(claude_version(id), version, "{id}");
        }
        let mut model = test_model("anthropic-messages");
        model.id = "claude-opus-5-5".into();
        let xhigh = anthropic_body(&model, "", &[], &[], Some("xhigh"));
        assert_eq!(xhigh["thinking"]["type"], "adaptive");
        assert_eq!(xhigh["output_config"]["effort"], "xhigh");
        assert_eq!(anthropic_body(&model, "", &[], &[], Some("max"))["output_config"]["effort"], "max");
        model.id = "claude-sonnet-4-5".into();
        assert_eq!(anthropic_body(&model, "", &[], &[], Some("high"))["thinking"]["type"], "enabled");
    }

    #[test]
    fn anthropic_thinking_budget_caps_below_max_tokens() {
        assert_eq!(anthropic_thinking_budget(Some("off"), 32_000), None);
        assert_eq!(
            anthropic_thinking_budget(Some("medium"), 32_000),
            Some(16384)
        );
        assert_eq!(anthropic_thinking_budget(Some("xhigh"), 8_000), Some(6_976));
        assert_eq!(anthropic_thinking_budget(None, 32_000), Some(16384));
    }

    #[test]
    fn private_thinking_parameters_preserve_options_and_mandatory_reasoning() {
        let mut model = test_model("openai-completions");
        model.thinking_format = Some("moonshot".into());
        model.supports_reasoning_effort = false;
        let mut body = json!({ "thinking": { "type": "enabled", "keep": "all" } });
        apply_reasoning_completions(&mut body, &model, Some("high"));
        assert_eq!(body["thinking"]["keep"], "all");
        assert!(body.get("reasoning_effort").is_none());
        model.supports_thinking_toggle = false;
        for format in ["moonshot", "kimi", "zai", "qwen", "openrouter", "minimax"] {
            model.thinking_format = Some(format.into());
            let mut body = json!({});
            apply_reasoning_completions(&mut body, &model, Some("off"));
            assert_ne!(body["thinking"]["type"], "disabled", "{format}");
            assert_ne!(body["enable_thinking"], false, "{format}");
            assert_ne!(body["reasoning"]["enabled"], false, "{format}");
            assert!(body.get("reasoning_effort").is_none(), "{format}");
        }
        model.supports_thinking_toggle = true;
        model.thinking_format = Some("qwen".into());
        let mut body = json!({"enable_thinking":false,"thinking_budget":2048});
        apply_reasoning_completions(&mut body, &model, None);
        assert_eq!(body["enable_thinking"], false);
        assert_eq!(body["thinking_budget"], 2048);
        model.thinking_format = Some("openrouter".into());
        model.supports_reasoning_effort = true;
        let mut body = json!({"reasoning":{"exclude":false,"context":"all_turns"}});
        apply_reasoning_completions(&mut body, &model, Some("high"));
        assert_eq!(body["reasoning"], json!({"enabled":true,"effort":"high","exclude":false,"context":"all_turns"}));
        assert!(body.get("reasoning_effort").is_none());
        apply_reasoning_completions(&mut body, &model, Some("none"));
        assert_eq!(body["reasoning"]["enabled"], false);
        assert!(body["reasoning"].get("effort").is_none());
    }

    #[test]
    fn unsigned_thinking_downgrades_signed_blocks_to_text() {
        let model = test_model("anthropic-messages");
        let messages = vec![json!({"role":"assistant","api":"anthropic-messages","provider":"p","model":"m","content":[
            {"type":"thinking","thinking":"想","thinkingSignature":"sig"},
            {"type":"thinking","thinking":"","thinkingSignature":"x","redacted":true},
            {"type":"text","text":"答"}]})];
        assert_eq!(anthropic_messages(&messages, &model)[0]["content"][0]["signature"], "sig");
        let replay = anthropic_messages(&unsigned_thinking(&messages), &model);
        assert_eq!(replay[0]["content"], json!([{"type":"text","text":"想"},{"type":"text","text":"答"}]));
    }

    #[test]
    fn minimax_anthropic_uses_adaptive_thinking_and_replays_unsigned_blocks() {
        let mut model = test_model("anthropic-messages");
        model.thinking_format = Some("minimax".into());
        model.supports_reasoning_effort = false;
        model.supports_thinking_toggle = false;
        let body = anthropic_body(&model, "", &[], &[], Some("off"));
        assert_eq!(body["thinking"], json!({"type":"adaptive"}));
        assert!(body.get("output_config").is_none());
        model.supports_reasoning_effort = true;
        assert_eq!(anthropic_body(&model, "", &[], &[], Some("xhigh"))["output_config"]["effort"], "xhigh");
        let message = json!({"role":"assistant","api":model.api,"provider":model.provider,"model":model.id,
            "content":[{"type":"thinking","thinking":"original"}]});
        assert_eq!(anthropic_messages(&[message], &model)[0]["content"][0], json!({"type":"thinking","thinking":"original"}));
    }

    #[test]
    fn completion_reasoning_roundtrips_text_and_openrouter_details() {
        let mut result = StreamResult::empty();
        let mut details = Vec::new();
        for delta in [
            json!({"reasoning":"part 1","reasoning_details":[{"type":"reasoning.text","index":0,"text":"part 1","signature":null}]}),
            json!({"reasoning":"part 2","reasoning_details":[{"type":"reasoning.text","index":0,"text":"part 2","signature":"sig"}]}),
            json!({"reasoning_details":[{"type":"reasoning.encrypted","index":1,"data":"encrypted"}]})
        ] { completion_reasoning(&delta, &mut result, &mut details, &mut |_| {}); }
        assert_eq!(result.content[0]["thinking"], "part 1part 2");
        assert_eq!(details, vec![json!({"type":"reasoning.text","index":0,"text":"part 1part 2","signature":"sig"}),
            json!({"type":"reasoning.encrypted","index":1,"data":"encrypted"})]);
        result.content.push(json!({"type":"thinking","thinking":"","reasoningDetails":details}));
        // 只有思考块的 assistant 会被当成空消息跳过，正文用来让它留下来。
        result.content.push(json!({"type":"text","text":"答"}));
        let mut model = test_model("openai-completions");
        model.thinking_format = Some("openrouter".into());
        let message = json!({"role":"assistant","api":model.api,"provider":model.provider,"model":model.id,"content":result.content});
        assert_eq!(completions_messages("", &[message.clone()], &model)[1]["reasoning_details"], json!(details));
        // 自定义 OpenAI 兼容网关（无 openrouter 方言，且如 MiniMax 默认开启 reasoning_content）
        // 同样原样回传同模型 reasoning_details，且不重复塞入 reasoning_content。
        model.thinking_format = None;
        model.requires_reasoning_content = true;
        let compat = completions_messages("", &[message.clone()], &model);
        assert_eq!(compat[1]["reasoning_details"], json!(details));
        assert!(compat[1].get("reasoning_content").is_none());
        model.id = "another-model".into();
        let foreign = completions_messages("", &[message], &model);
        assert!(foreign[1].get("reasoning_details").is_none());
        assert_eq!(foreign[1]["reasoning_content"], "");
        let mut result = StreamResult::empty();
        completion_reasoning(&json!({"reasoning_content":"original\ntext"}), &mut result, &mut Vec::new(), &mut |_| {});
        model.requires_reasoning_content = true;
        result.content.push(json!({"type":"thinking","thinking":"tail"}));
        result.content.push(json!({"type":"text","text":"答"}));
        let message = json!({"role":"assistant","api":model.api,"provider":model.provider,"model":model.id,"content":result.content});
        assert_eq!(completions_messages("", &[message], &model)[1]["reasoning_content"], "original\ntexttail");
    }

    #[test]
    fn completions_reasoning_content_is_scoped_to_source_model() {
        let mut model = test_model("openai-completions");
        model.requires_reasoning_content = true;
        let message = json!({"role":"assistant","api":model.api,"provider":model.provider,"model":model.id,"content":[
            {"type":"thinking","thinking":"private reasoning"},
            {"type":"text","text":"visible reply"},
            {"type":"toolCall","id":"call-1","name":"read","arguments":{"path":"a"}}
        ]});
        let original = message.clone();
        let mut expected = completions_messages("", std::slice::from_ref(&message), &model)[1].clone();
        assert_eq!(expected["reasoning_content"], "private reasoning");
        expected["reasoning_content"] = json!("");
        for key in ["api", "provider", "model"] {
            for replacement in [Some("other"), None] {
                let mut foreign = message.clone();
                match replacement {
                    Some(value) => { foreign[key] = json!(value); }
                    None => { foreign.as_object_mut().unwrap().remove(key); }
                }
                let before = foreign.clone();
                assert_eq!(completions_messages("", std::slice::from_ref(&foreign), &model)[1], expected, "{key}: {replacement:?}");
                assert_eq!(foreign, before);
            }
        }
        let mut no_thinking = message.clone();
        no_thinking["content"].as_array_mut().unwrap().remove(0);
        assert_eq!(completions_messages("", &[no_thinking], &model)[1], expected);
        let foreign_text = json!({"role":"assistant","content":[
            {"type":"thinking","thinking":"private reasoning"},{"type":"text","text":"visible reply"}]});
        assert_eq!(completions_messages("", &[foreign_text], &model)[1], json!({
            "role":"assistant","content":"visible reply","reasoning_content":""}));
        assert_eq!(message, original);
    }

    #[test]
    fn responses_private_options_and_volcengine_encrypted_content_survive() {
        let mut model = test_model("openai-responses");
        model.extra_options.insert("reasoning".into(), json!({"mode":"pro","context":"all_turns","summary":"detailed"}));
        model.extra_options.insert("include".into(), json!(["web_search_call.action.sources"]));
        let body = responses_body(&model, "", &[], &[], Some("high"), None);
        assert_eq!(body["reasoning"], json!({"mode":"pro","context":"all_turns","summary":"detailed","effort":"high"}));
        assert_eq!(body["include"], json!(["web_search_call.action.sources","reasoning.encrypted_content"]));
        model.api = "openai-completions".into();
        model.thinking_format = Some("volcengine".into());
        let mut result = StreamResult::empty();
        for part in ["opaque", "-data"] {
            completion_reasoning(&json!({"encrypted_content":part}), &mut result, &mut Vec::new(), &mut |_| {});
        }
        // 只有思考块的 assistant 会被当成空消息跳过，正文用来让它留下来。
        result.content.push(json!({"type":"text","text":"答"}));
        let message = json!({"role":"assistant","api":model.api,"provider":model.provider,"model":model.id,"content":result.content});
        assert_eq!(completions_messages("", &[message.clone()], &model)[1]["encrypted_content"], "opaque-data");
        model.id = "different".into();
        assert!(completions_messages("", &[message], &model)[1].get("encrypted_content").is_none());
        model.api = "anthropic-messages".into();
        model.thinking_format = Some("anthropic".into());
        let body = anthropic_body(&model, "", &[], &[], Some("xhigh"));
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["output_config"]["effort"], "xhigh");
        assert!(body["thinking"].get("budget_tokens").is_none());
    }

    #[test]
    fn anthropic_parameters_and_budget_boundaries() {
        let mut model = test_model("anthropic-messages");
        model.id = "claude-sonnet-4-6".into();
        model.service_tier = Some("standard_only".into());
        model.extra_options = serde_json::from_value(json!({
            "metadata": {"user_id":"test"}, "tool_choice":{"type":"auto"},
            "stop_sequences":["END"], "output_config":{"format":{"type":"json_schema"}},
            "temperature":0.5, "top_k":10
        })).unwrap();
        let body = anthropic_body(&model, "", &[], &[], Some("max"));
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["thinking"]["display"], "summarized");
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert_eq!(body["metadata"]["user_id"], "test");
        assert_eq!(body["tool_choice"]["type"], "auto");
        assert_eq!(body["stop_sequences"][0], "END");
        assert_eq!(body["service_tier"], "standard_only");
        assert!(body.get("temperature").is_none());
        assert!(body.get("top_p").is_none());
        assert!(body.get("top_k").is_none());
        let off = anthropic_body(&model, "", &[], &[], Some("off"));
        assert_eq!(off["thinking"]["type"], "disabled");
        assert_eq!(off["temperature"], 1.0);
        model.reasoning = false;
        model.extra_options.insert("thinking".into(), json!({"type":"adaptive","display":"summarized"}));
        model.extra_options.insert("output_config".into(), json!({"effort":"low"}));
        let explicit = anthropic_body(&model, "", &[], &[], None);
        assert_eq!(explicit["thinking"]["display"], "summarized");
        assert_eq!(explicit["output_config"]["effort"], "low");
        model.extra_options.insert("thinking".into(), json!({"type":"adaptive","display":"omitted"}));
        assert_eq!(anthropic_body(&model, "", &[], &[], None)["thinking"]["display"], "omitted");
        for max in [1025, 1500, 2048, 32000] {
            assert!(anthropic_thinking_budget(Some("high"), max).unwrap() < max);
        }
    }

    #[tokio::test]
    async fn anthropic_stream_thinking_signatures_and_tool_replay() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let events = vec![
            json!({"type":"message_start","message":{"usage":{"input_tokens":10}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"先想","signature":"a"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"一下"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"b"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"thinking","thinking":"","signature":"c"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"signature_delta","signature":"d"}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"redacted_thinking","data":"opaque"}}),
            json!({"type":"content_block_stop","index":2}),
            json!({"type":"content_block_start","index":3,"content_block":{"type":"text","text":"开始"}}),
            json!({"type":"content_block_delta","index":3,"delta":{"type":"text_delta","text":"读取"}}),
            json!({"type":"content_block_stop","index":3}),
            json!({"type":"content_block_start","index":4,"content_block":{"type":"tool_use","id":"toolu_1","name":"read","input":{"path":"a"}}}),
            json!({"type":"content_block_stop","index":4}),
            json!({"type":"content_block_start","index":5,"content_block":{"type":"tool_use","id":"toolu_2","name":"read","input":{}}}),
            json!({"type":"content_block_delta","index":5,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"b\"}"}}),
            json!({"type":"content_block_stop","index":5}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
            json!({"type":"message_stop"}),
        ];
        let payload: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length: usize = headers.lines().find_map(|line| {
                        line.to_ascii_lowercase().strip_prefix("content-length: ").and_then(|s| s.parse().ok())
                    }).unwrap();
                    if request.len() >= end + 4 + length { break; }
                }
            }
            socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}", payload.len()).as_bytes()).await.unwrap();
        });
        let mut model = test_model("anthropic-messages");
        model.base_url = format!("http://{addr}");
        let mut thinking = String::new();
        let mut text = String::new();
        let mut tool_starts = 0usize;
        let mut tool_args = Vec::new();
        let result = stream_chat(&reqwest::Client::builder().no_proxy().build().unwrap(),
            &model, "key", Some("high"), "", &[], &[], None, None,
            &Arc::new(AtomicBool::new(false)), &mut |event| match event {
                StreamEvent::ThinkingDelta(delta) => thinking.push_str(&delta),
                StreamEvent::TextDelta(delta) => text.push_str(&delta),
                StreamEvent::ToolCallStart => tool_starts += 1,
                StreamEvent::ToolCallDone { id, arguments, .. } => tool_args.push((id, arguments)),
                _ => {}
            }).await.unwrap();
        server.await.unwrap();
        assert_eq!(thinking, "先想一下[Reasoning redacted]");
        assert_eq!(text, "开始读取");
        assert_eq!(tool_starts, 2);
        assert_eq!(result.stop_reason, "toolUse");
        assert_eq!(result.usage["totalTokens"], 30);
        assert_eq!(result.content[0]["thinkingSignature"], "ab");
        assert_eq!(result.content[1]["thinkingSignature"], "cd");
        assert_eq!(result.content[4]["arguments"]["path"], "a");
        assert_eq!(result.content[5]["arguments"]["path"], "b");
        assert_eq!(tool_args, vec![("toolu_1".into(), json!({"path":"a"})), ("toolu_2".into(), json!({"path":"b"}))]);
        let message = json!({"role":"assistant", "api":model.api, "provider":model.provider,
            "model":model.id, "content":result.content});
        let replay = anthropic_messages(&[message.clone()], &model);
        assert_eq!(replay[0]["content"][0]["signature"], "ab");
        assert_eq!(replay[0]["content"][1]["signature"], "cd");
        assert_eq!(replay[0]["content"][2], json!({"type":"redacted_thinking","data":"opaque"}));
        model.id = "other".into();
        let cross_model = anthropic_messages(&[message], &model);
        assert_eq!(cross_model[0]["content"][0], json!({"type":"text","text":"先想一下"}));
        assert!(!cross_model[0]["content"].as_array().unwrap().iter().any(|b| b["type"] == "redacted_thinking"));
    }

    #[test]
    fn anthropic_stop_and_usage_mapping() {
        assert_eq!(map_anthropic_stop(Some("tool_use"), false, false).0, "toolUse");
        assert_eq!(map_anthropic_stop(Some("end_turn"), false, false).0, "stop");
        assert_eq!(map_anthropic_stop(Some("max_tokens"), false, false).0, "length");
        assert_eq!(map_anthropic_stop(None, true, false).0, "toolUse");
        // 未知 stop_reason：有内容时收尾，空响应才报错（可重试）。
        assert_eq!(map_anthropic_stop(Some("other"), false, true).0, "stop");
        assert_eq!(map_anthropic_stop(Some("other"), true, true).0, "toolUse");
        let (stop, error) = map_anthropic_stop(Some("refusal"), false, false);
        assert_eq!(stop, "error");
        assert_eq!(error.as_deref(), Some("provider stop_reason: refusal"));
        let mut usage = json!({});
        anthropic_usage(
            &json!({ "input_tokens": 100, "cache_read_input_tokens": 900, "cache_creation_input_tokens": 50 }),
            &mut usage,
        );
        anthropic_usage(&json!({ "output_tokens": 12 }), &mut usage);
        assert_eq!(usage["input"], 100);
        assert_eq!(usage["cacheRead"], 900);
        assert_eq!(usage["cacheWrite"], 50);
        assert_eq!(usage["output"], 12);
        assert_eq!(usage["totalTokens"], 1062);
    }

    #[test]
    fn zoom_caption_parallel_images_missing_files_and_anthropic_four_breakpoints() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("p1.png");
        let p2 = dir.path().join("p2.png");
        xcap::image::RgbaImage::from_pixel(2, 2, xcap::image::Rgba([10, 20, 30, 255])).save(&p1).unwrap();
        xcap::image::RgbaImage::from_pixel(2, 2, xcap::image::Rgba([40, 50, 60, 255])).save(&p2).unwrap();

        // 1. Zoom crop caption must include explicit coordinate bounds warning.
        let zoom_msg = json!({
            "role": "toolResult",
            "toolCallId": "z1",
            "toolName": "jianlai_view",
            "content": [{"type": "text", "text": "zoomed"}],
            "details": {
                "snapshotId": "snap-z",
                "images": [{
                    "imageId": "zoom-0",
                    "pixelWidth": 780,
                    "pixelHeight": 215,
                    "region": {"x": 100, "y": 200, "width": 780, "height": 215},
                    "path": p1
                }]
            }
        });
        let model = test_model("openai-completions");
        let comp_zoom = completions_messages("sys", &[zoom_msg.clone()], &model);
        let zoom_str = comp_zoom.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        assert!(
            zoom_str.contains("ZOOM CROP 780x215 — coordinates ONLY within 0..780, 0..215"),
            "missing zoom crop warning: {zoom_str}"
        );

        // 1b. Parent-safe `zoomNotice` & parent metadata (`parentSnapshotId`, `parentImageRect`, `parentRect`)
        //     must be preserved verbatim instead of being overwritten with legacy `NEVER use prior` text.
        let parent_safe_notice = "ZOOM CROP 780x215 (parentImageRect=[100,200,390,108] in 1399x822 parent snapshotId=\"snap-full\") — pass snapshotId=\"snap-zoom\" for 0..780, 0..215 zoom coords, or omit snapshotId to use 1399x822 full-view coords";
        let parent_zoom_msg = json!({
            "role": "toolResult",
            "toolCallId": "z2",
            "toolName": "jianlai_view",
            "content": [{"type": "text", "text": "zoomed with parent"}],
            "details": {
                "snapshotId": "snap-zoom",
                "images": [{
                    "imageId": "window-42-region-200-400-780-215",
                    "pixelWidth": 780,
                    "pixelHeight": 215,
                    "region": {"x": 200, "y": 400, "width": 780, "height": 215},
                    "parentSnapshotId": "snap-full",
                    "parentImageRect": [100, 200, 390, 108],
                    "parentRect": [200, 400, 780, 215],
                    "zoomNotice": parent_safe_notice,
                    "path": p1
                }]
            }
        });
        let comp_parent_zoom = completions_messages("sys", &[parent_zoom_msg], &model);
        let parent_zoom_text = comp_parent_zoom[2]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            parent_zoom_text.contains("pass snapshotId=\"snap-zoom\"")
                && parent_zoom_text.contains("omit snapshotId to use 1399x822 full-view coords"),
            "verbatim parent-safe zoomNotice must be preserved: {parent_zoom_text}"
        );
        assert!(
            !parent_zoom_text.contains("NEVER use prior full-screen coordinates"),
            "legacy warning must not clobber explicit zoomNotice: {parent_zoom_text}"
        );
        assert!(
            parent_zoom_text.contains("\"parentSnapshotId\":\"snap-full\"")
                && parent_zoom_text.contains("\"parentImageRect\":[100,200,390,108]")
                && parent_zoom_text.contains("\"parentRect\":[200,400,780,215]"),
            "parent metadata must be forwarded in screenshot caption: {parent_zoom_text}"
        );

        // 2. Parallel tool results with screenshots merge into ONE user message (completions & responses).
        let parallel = vec![
            json!({"role":"assistant","content":[
                {"type":"toolCall","id":"c1","name":"browser_view","arguments":{"tab":"H1"}},
                {"type":"toolCall","id":"c2","name":"browser_view","arguments":{"tab":"H2"}}
            ]}),
            json!({"role":"toolResult","toolCallId":"c1","toolName":"browser_view","content":[{"type":"text","text":"t1"}],
                "details":{"snapshotId":"s1","images":[{"imageId":"i1","frameStream":"H1:vp","path":p1,"pixelWidth":2,"pixelHeight":2}]}}),
            json!({"role":"toolResult","toolCallId":"c2","toolName":"browser_view","content":[{"type":"text","text":"t2"}],
                "details":{"snapshotId":"s2","images":[{"imageId":"i2","frameStream":"H2:vp","path":p2,"pixelWidth":2,"pixelHeight":2}]}}),
        ];
        let comp = completions_messages("sys", &parallel, &model);
        let roles: Vec<&str> = comp.iter().filter_map(|m| m["role"].as_str()).collect();
        assert_eq!(roles, ["system", "assistant", "tool", "tool", "user"], "parallel screenshots must merge into one user msg");
        let resp = responses_input(&parallel, &model);
        let types: Vec<&str> = resp.iter().filter_map(|m| m["type"].as_str()).collect();
        assert_eq!(
            types,
            ["function_call", "function_call", "function_call_output", "function_call_output", "message"],
            "responses_input must not interleave user screenshot messages between function_call_output items"
        );

        // 3. Missing disk file must not emit ghost UnchangedRef.
        let missing_path = dir.path().join("deleted.png");
        let ghost_hist = vec![
            json!({"role":"toolResult","toolCallId":"m1","toolName":"browser_act","content":[{"type":"text","text":"ok"}],
                "details":{"images":[{"imageId":"g1","frameStream":"H1:vp","path":missing_path}]}}),
            json!({"role":"toolResult","toolCallId":"m2","toolName":"browser_act","content":[{"type":"text","text":"ok"}],
                "details":{"images":[{"imageId":"g2","frameStream":"H1:vp","unchanged":true,"path":missing_path}]}}),
        ];
        let ghost_out = completions_messages("sys", &ghost_hist, &model);
        assert!(
            !ghost_out[2]["content"].as_str().unwrap_or_default().contains("Screenshot unchanged"),
            "missing disk file must not produce ghost UnchangedRef: {:?}", ghost_out[2]
        );
        assert!(ghost_out[2]["content"].as_str().unwrap_or_default().contains("unavailable on disk"));

        // 4. Anthropic 4th cache_control breakpoint activates on 3+ user messages.
        let mut amodel = test_model("anthropic-messages");
        amodel.supports_long_cache_retention = false;
        let tools = [Tool { name: "read", description: "read".into(), parameters: json!({"type":"object"}) }];
        let multi = vec![
            json!({"role":"user","content":"turn 1"}),
            json!({"role":"assistant","content":[{"type":"text","text":"ack 1"}]}),
            json!({"role":"user","content":"turn 2"}),
            json!({"role":"assistant","content":[{"type":"text","text":"ack 2"}]}),
            json!({"role":"user","content":"turn 3"}),
        ];
        let body = anthropic_body(&amodel, "sys", &multi, &tools, None);
        assert!(body["system"][0].get("cache_control").is_some());
        assert!(body["tools"][0].get("cache_control").is_some());
        assert!(body["messages"][0]["content"][0].get("cache_control").is_none());
        assert!(body["messages"][2]["content"][0].get("cache_control").is_some(), "penultimate user msg gets 4th breakpoint");
        assert!(body["messages"][4]["content"][0].get("cache_control").is_some(), "last user msg gets 3rd breakpoint");
    }

    #[tokio::test]
    async fn r3_ephemeral_visual_window_monotonic_kv_prefix_global_frame_cap_and_responses_speculative_guard() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 1. EphemeralVisualWindow (`O1`): 15 distinct visual steps have 100.0% byte-for-byte monotonic
        //    prefix immutability across Completions, Responses, and Anthropic (zero sawtooth evictions!).
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..20).map(|i| {
            let p = dir.path().join(format!("eph-{i}.png"));
            xcap::image::RgbaImage::from_pixel(2, 2, xcap::image::Rgba([(i * 11) as u8, 5, 9, 255])).save(&p).unwrap();
            p
        }).collect();

        let mut cmodel = test_model("openai-completions");
        cmodel.extra_options.insert("visualWireMode".into(), json!("ephemeral_tail"));
        let mut rmodel = test_model("openai-responses");
        rmodel.extra_options.insert("visualWireMode".into(), json!("ephemeral_tail"));
        let mut amodel = test_model("anthropic-messages");
        amodel.supports_long_cache_retention = false;
        amodel.extra_options.insert("visualWireMode".into(), json!("ephemeral_tail"));

        let mut history = vec![json!({"role":"user","content":"automate workflow"})];
        let mut prev_comp_prefix: Option<Vec<Value>> = None;
        let mut prev_resp_prefix: Option<Vec<Value>> = None;
        let mut prev_anth_prefix: Option<Vec<Value>> = None;

        for step in 0..15 {
            history.push(json!({"role":"assistant","content":[
                {"type":"toolCall","id":format!("v{step}"),"name":"browser_act","arguments":{"steps":[{"op":"click","id":1}]}}
            ]}));
            history.push(json!({
                "role": "toolResult",
                "toolCallId": format!("v{step}"),
                "toolName": "browser_act",
                "content": [{"type":"text","text":format!("step-{step}-done")}],
                "details": {
                    "snapshotId": format!("s{step}"),
                    "images": [{
                        "imageId": format!("vp-{step}"),
                        "frameStream": "T1:vp",
                        "path": paths[step],
                        "pixelWidth": 2,
                        "pixelHeight": 2
                    }]
                }
            }));
            let wc = completions_messages("sys", &history, &cmodel);
            let wr = responses_input(&history, &rmodel);
            let abody = anthropic_body(&amodel, "sys", &history, &[], None);
            assert!(!abody.to_string().contains("_ephemeralStart"));
            let wa = abody["messages"].as_array().unwrap();

            // Excluding the single trailing ephemeral visual message, prefix must be 100.0% immutable across all 15 steps!
            let wc_prefix = wc[..wc.len() - 1].to_vec();
            let wr_prefix = wr[..wr.len() - 1].to_vec();
            if let Some(prev) = &prev_comp_prefix {
                assert_eq!(&wc_prefix[..prev.len()], prev.as_slice(), "O1 completions prefix mutated at step {step}");
            }
            if let Some(prev) = &prev_resp_prefix {
                assert_eq!(&wr_prefix[..prev.len()], prev.as_slice(), "O1 responses prefix mutated at step {step}");
            }
            // Trailing ephemeral window carries at most EPHEMERAL_TAIL_KEEP_FRAMES (1) image for T1:vp.
            let tail_img_count = wc.last().unwrap()["content"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|b| b["type"] == "image_url")
                .count();
            assert_eq!(tail_img_count, EPHEMERAL_TAIL_KEEP_FRAMES);

            // Anthropic places `cache_control` on `tool_result` (block 0) BEFORE ephemeral images, never on ephemeral tail!
            let last_a_blocks = wa.last().unwrap()["content"].as_array().unwrap();
            assert_eq!(last_a_blocks[0]["type"], "tool_result");
            assert!(last_a_blocks[0].get("cache_control").is_some(), "Anthropic cache_control must anchor immutable tool_result block");
            assert!(last_a_blocks.last().unwrap().get("cache_control").is_none(), "ephemeral image block must stay past cache_control");
            if let Some(prev_a) = &prev_anth_prefix {
                for k in 0..prev_a.len() - 1 {
                    // Strip `cache_control` markers when comparing historical prefix content stability.
                    let mut left = wa[k].clone();
                    let mut right = prev_a[k].clone();
                    if let Some(arr) = left["content"].as_array_mut() { for b in arr { b.as_object_mut().map(|o| o.remove("cache_control")); } }
                    if let Some(arr) = right["content"].as_array_mut() { for b in arr { b.as_object_mut().map(|o| o.remove("cache_control")); } }
                    assert_eq!(left, right, "O1 anthropic historical message {k} mutated at step {step}");
                }
            }
            prev_comp_prefix = Some(wc_prefix);
            prev_resp_prefix = Some(wr_prefix);
            prev_anth_prefix = Some(wa.clone());
        }

        // 2. Global `MAX_TOTAL_ACTIVE_FRAMES = 10` caps 4 concurrent streams × 5 frames (= 20) down to 10.
        let mut multi_stream = Vec::new();
        for s_idx in 0..4 {
            for f_idx in 0..5 {
                multi_stream.push(json!({
                    "role": "toolResult",
                    "toolName": "browser_view",
                    "content": [],
                    "details": {
                        "images": [{
                            "frameStream": format!("tab-{s_idx}"),
                            "path": format!("{s_idx}-{f_idx}.png")
                        }]
                    }
                }));
            }
        }
        let multi_embeds = tool_image_embeds(&multi_stream);
        let total_active = multi_embeds.iter().flatten().filter(|&&e| e == Embed::Image).count();
        assert_eq!(total_active, MAX_TOTAL_ACTIVE_FRAMES);

        // 3. OpenAI `stream_responses`: `EffortGovernor` `reasoning.effort` changes preserve `previous_response_id`,
        //    and `response.output_item.done` emits mid-stream `ToolCallDone` ONLY for declared `is_speculative_readonly` tools!
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut reqs = Vec::new();
            let replies = [
                concat!(
                    "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_ro\",\"call_id\":\"call_ro\",\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}}\n\n",
                    "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_mut\",\"call_id\":\"call_mut\",\"name\":\"browser_act\",\"arguments\":\"{\\\"steps\\\":[{\\\"op\\\":\\\"click\\\",\\\"id\\\":1}]}\"}}\n\n",
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"trailing\"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_effort_1\",\"status\":\"completed\",\"output\":[",
                    "{\"type\":\"function_call\",\"id\":\"fc_ro\",\"call_id\":\"call_ro\",\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a.txt\\\"}\"},",
                    "{\"type\":\"function_call\",\"id\":\"fc_mut\",\"call_id\":\"call_mut\",\"name\":\"browser_act\",\"arguments\":\"{\\\"steps\\\":[{\\\"op\\\":\\\"click\\\",\\\"id\\\":1}]}\"}",
                    "]}}\n\n"
                ).to_string(),
                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_effort_2\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"m2\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}]}}\n\n".to_string(),
            ];
            for reply in replies {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                loop {
                    let mut chunk = [0u8; 4096];
                    let n = sock.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let hdr = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len: usize = hdr.lines().find_map(|l| l.strip_prefix("content-length:").map(|s| s.trim().parse().unwrap())).unwrap();
                        if buf.len() >= end + 4 + len {
                            reqs.push(serde_json::from_slice::<Value>(&buf[end + 4..end + 4 + len]).unwrap());
                            break;
                        }
                    }
                }
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                sock.write_all(http_resp.as_bytes()).await.unwrap();
            }
            reqs
        });

        let mut smodel = test_model("openai-responses");
        smodel.base_url = url;
        smodel.extra_options.insert("responsesContinuation".into(), json!("auto"));
        smodel.extra_options.insert("store".into(), json!(true));
        let decl_tools = vec![
            Tool { name: "read", description: "read".into(), parameters: json!({"type":"object"}) },
            Tool { name: "browser_act", description: "act".into(), parameters: json!({"type":"object"}) },
        ];
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut order = Vec::new();
        let mut msgs = vec![json!({"role":"user","content":"go"})];
        let r1 = stream_chat(
            &http, &smodel, "k", Some("high"), "sys", &msgs, &decl_tools, Some("sess-eff-spec"), None, &cancel,
            &mut |ev| match ev {
                StreamEvent::ToolCallDone { id, name, .. } => order.push(format!("tool:{name}:{id}")),
                StreamEvent::TextDelta(t) => order.push(format!("text:{t}")),
                _ => {}
            },
        ).await.unwrap();
        // `read` (`is_speculative_readonly`) fired BEFORE `text:trailing`, whereas side-effecting `browser_act` waited until `response.completed`!
        assert_eq!(order, ["tool:read:call_ro|fc_ro", "text:trailing", "tool:browser_act:call_mut|fc_mut"]);

        msgs.push(json!({"role":"assistant","model":smodel.id,"provider":smodel.provider,"api":smodel.api,"content":r1.content}));
        msgs.push(json!({"role":"toolResult","toolCallId":"call_ro|fc_ro","content":[{"type":"text","text":"file"}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"call_mut|fc_mut","content":[{"type":"text","text":"clicked"}]}));
        // Step down effort from "high" -> "low" (simulating `EffortGovernor`): `previous_response_id` MUST remain alive!
        stream_chat(
            &http, &smodel, "k", Some("low"), "sys", &msgs, &decl_tools, Some("sess-eff-spec"), None, &cancel, &mut |_| {},
        ).await.unwrap();
        let captured_reqs = server.await.unwrap();
        assert_eq!(captured_reqs[0]["reasoning"]["effort"], "high");
        assert_eq!(captured_reqs[1]["reasoning"]["effort"], "low");
        assert_eq!(captured_reqs[1]["previous_response_id"], "resp_effort_1", "EffortGovernor effort change must keep previous_response_id");

        // 4. Follow-up `user` turn after visual steps must merge `ephemeral_tail` into that trailing `user`
        //    message (never emitting two consecutive `role: "user"` messages on Completions / Responses / Anthropic).
        let mut followup = history.clone();
        followup.push(json!({"role":"assistant","content":[{"type":"text","text":"paused"}]}));
        followup.push(json!({"role":"user","content":"continue installing extension"}));
        let fc = completions_messages("sys", &followup, &cmodel);
        for pair in fc.windows(2) {
            assert!(
                !(pair[0]["role"] == "user" && pair[1]["role"] == "user"),
                "completions_messages must never emit consecutive user messages"
            );
        }
        let fr = responses_input(&followup, &rmodel);
        for pair in fr.windows(2) {
            assert!(
                !(pair[0]["role"] == "user" && pair[1]["role"] == "user"),
                "responses_input must never emit consecutive user messages"
            );
        }
    }

    #[test]
    fn ephemeral_tail_tags_historical_drops_cross_tool_handles_invalidation_and_keeps_1_frame() {
        let dir = tempfile::tempdir().unwrap();
        let make_img = |name: &str, r: u8| {
            let p = dir.path().join(name);
            xcap::image::RgbaImage::from_pixel(2, 2, xcap::image::Rgba([r, 20, 40, 255]))
                .save(&p)
                .unwrap();
            p.to_string_lossy().into_owned()
        };
        let jl_p1 = make_img("jl-1.png", 10);
        let jl_p2 = make_img("jl-2.png", 20);
        let br_p1 = make_img("br-1.png", 30);
        let br_p2 = make_img("br-2.png", 40);
        let br_tab2 = make_img("br-tab2.png", 50);

        let mut model = test_model("openai-completions");
        model
            .extra_options
            .insert("visualWireMode".into(), json!("ephemeral_tail"));

        // 1. Fresh Cua desktop image in the immediately preceding toolResult batch has NO historical banner.
        let mut msgs = vec![
            json!({"role":"user","content":"go"}),
            json!({"role":"assistant","content":[{"type":"toolCall","id":"c1","name":"get_window_state","arguments":{"pid":100,"window_id":65537}}]}),
            json!({"role":"toolResult","toolCallId":"c1","toolName":"get_window_state","content":[{"type":"text","text":"ok"}],
                "details":{"snapshotId":"s1","images":[{"imageId":"cua-1","frameStream":"cua:100:65537","path":jl_p1,"pixelWidth":2,"pixelHeight":2}]}}),
        ];
        let items = ephemeral_visual_window_items(&msgs, &model);
        assert_eq!(items.len(), 1);
        assert!(!items[0].0.contains("HISTORICAL"));
        assert!(!items[0].0.contains("INVALIDATED"));

        // 2. Non-visual bash call after Cua keeps the image with explicit [HISTORICAL ...] banner (not invalidated).
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c2","name":"bash","arguments":{"command":"echo hi"}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c2","toolName":"bash","content":[{"type":"text","text":"hi"}]}));
        let items = ephemeral_visual_window_items(&msgs, &model);
        assert_eq!(items.len(), 1);
        assert!(items[0].0.contains("[HISTORICAL keyframe from earlier call — latest tool call returned no new image]"));
        assert!(!items[0].0.contains("INVALIDATED"));

        // 3. Same-tool invalidation (`cua_driver(tool="bring_to_front")` isError: true) marks `[INVALIDATED SNAPSHOT]`
        //    while <= 2 tool turns stale (here 2 turns after c1: c2 bash, c3 bring_to_front-error).
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c3","name":"cua_driver","arguments":{"tool":"bring_to_front","args":{"pid":100,"window_id":67444}}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c3","toolName":"cua_driver","isError":true,"content":[{"type":"text","text":"panic"}]}));
        let items = ephemeral_visual_window_items(&msgs, &model);
        assert_eq!(items.len(), 1);
        assert!(items[0].0.contains("[INVALIDATED SNAPSHOT — do not target directly]"));
        assert!(items[0].0.contains("[HISTORICAL keyframe from earlier call — latest tool call returned no new image]"));

        // 4. On the 3rd tool turn after c1 (>2 turns stale) while invalidated, drop completely!
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c4","name":"run_steps","arguments":{"steps":[]}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c4","toolName":"run_steps","content":[{"type":"text","text":"observation_required"}],"details":{"errorCode":"observation_required"}}));
        let items = ephemeral_visual_window_items(&msgs, &model);
        assert!(items.is_empty(), "invalidated snapshot >2 tool turns stale must be omitted");

        // 5. A fresh get_window_state resets invalidation and keeps only EPHEMERAL_TAIL_KEEP_FRAMES (1) frame.
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c5","name":"get_window_state","arguments":{"pid":100,"window_id":65537}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c5","toolName":"get_window_state","content":[{"type":"text","text":"ok"}],
            "details":{"snapshotId":"s2","images":[{"imageId":"cua-2","frameStream":"cua:100:65537","path":jl_p2,"pixelWidth":2,"pixelHeight":2}]}}));
        let items = ephemeral_visual_window_items(&msgs, &model);
        assert_eq!(items.len(), 1);
        assert!(items[0].0.contains("snapshot=s2"));
        assert!(!items[0].0.contains("INVALIDATED"));
        assert!(!items[0].0.contains("HISTORICAL"));

        // 5b. A successful mutating Cua action (`run_steps` with no fresh image) omits the stale pre-action screenshot
        //     so models never re-click an already-dismissed dialog! A subsequent read-only `get_window_state` restores it.
        let mut post_act = msgs.clone();
        post_act.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c5b","name":"run_steps","arguments":{"steps":[{"tool":"click","args":{"x":10,"y":10}}]}}]}));
        post_act.push(json!({"role":"toolResult","toolCallId":"c5b","toolName":"run_steps","content":[{"type":"text","text":"{\"ok\":true,\"executed\":1}"}],"details":{"ok":true}}));
        assert!(
            ephemeral_visual_window_items(&post_act, &model).is_empty(),
            "stale pre-action Cua screenshot must be omitted after a successful mutating action with no fresh image"
        );
        // Read-only `list_windows` does NOT suppress the active screenshot.
        let mut after_ro = msgs.clone();
        after_ro.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c5r","name":"list_windows","arguments":{}}]}));
        after_ro.push(json!({"role":"toolResult","toolCallId":"c5r","toolName":"list_windows","content":[{"type":"text","text":"[]"}],"details":{"ok":true}}));
        assert_eq!(ephemeral_visual_window_items(&after_ro, &model).len(), 1);

        // 6. Switching to Chrome (`browser_view`) drops stale Cua `cua:100:65537` immediately,
        //    keeps only 1 latest frame for `C1:viewport`, and preserves sibling Chrome tab `C2:viewport`!
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c6","name":"browser_view","arguments":{}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c6","toolName":"browser_view","content":[{"type":"text","text":"ok"}],
            "details":{"snapshotId":"b1","images":[{"imageId":"vp-1","frameStream":"C1:viewport","path":br_p1,"pixelWidth":2,"pixelHeight":2}]}}));
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c7","name":"browser_view","arguments":{}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c7","toolName":"browser_view","content":[{"type":"text","text":"ok"}],
            "details":{"snapshotId":"b2","images":[{"imageId":"vp-2","frameStream":"C2:viewport","path":br_tab2,"pixelWidth":2,"pixelHeight":2}]}}));
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c8","name":"browser_act","arguments":{}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c8","toolName":"browser_act","content":[{"type":"text","text":"ok"}],
            "details":{"snapshotId":"b3","images":[{"imageId":"vp-3","frameStream":"C1:viewport","path":br_p2,"pixelWidth":2,"pixelHeight":2}]}}));
        let items = ephemeral_visual_window_items(&msgs, &model);
        assert_eq!(items.len(), 2, "must drop Cua desktop stream and keep 1 frame each for C2:viewport & C1:viewport");
        assert!(items.iter().all(|(h, _)| !h.contains("cua:100:65537")), "cross-tool Cua stream must be dropped");
        assert!(items.iter().all(|(h, _)| !h.contains("snapshot=b1")), "older C1:viewport frame must be dropped by EPHEMERAL_TAIL_KEEP_FRAMES=1");
        // C2:viewport (c7) is from an earlier turn -> tagged HISTORICAL; C1:viewport (c8) is fresh -> untagged.
        assert!(items[0].0.contains("snapshot=b2") && items[0].0.contains("HISTORICAL"));
        assert!(items[1].0.contains("snapshot=b3") && !items[1].0.contains("HISTORICAL"));

        // 7. Inline bucketed KEEP_FRAMES constant stays untouched at 2.
        assert_eq!(KEEP_FRAMES, 2);
        assert_eq!(EPHEMERAL_TAIL_KEEP_FRAMES, 1);

        // 8. `unchanged: true` in latest turn notes screen confirmed unchanged rather than silent drop
        //    (including when `path` is omitted on a stream with a prior readable keyframe).
        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c9","name":"browser_act","arguments":{}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c9","toolName":"browser_act","content":[{"type":"text","text":"unch"}],
            "details":{"snapshotId":"b4","images":[{"imageId":"vp-4","frameStream":"C1:viewport","path":br_p2,"unchanged":true,"pixelWidth":2,"pixelHeight":2}]}}));
        let items = ephemeral_visual_window_items(&msgs, &model);
        let c1 = items.iter().find(|(h, _)| h.contains("snapshot=b3")).unwrap();
        assert!(c1.0.contains("confirmed screen unchanged"));

        msgs.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"c10","name":"browser_act","arguments":{}}]}));
        msgs.push(json!({"role":"toolResult","toolCallId":"c10","toolName":"browser_act","content":[{"type":"text","text":"unch-nopath"}],
            "details":{"snapshotId":"b5","images":[{"imageId":"vp-5","frameStream":"C1:viewport","unchanged":true}]}}));
        let items = ephemeral_visual_window_items(&msgs, &model);
        let c1 = items.iter().find(|(h, _)| h.contains("snapshot=b3")).unwrap();
        assert!(c1.0.contains("confirmed screen unchanged"));

        // 9. Multi-stream message: only mark `confirmed screen unchanged` if ALL retained frames in that message were confirmed unchanged.
        let dual_msgs = vec![
            json!({"role":"assistant","content":[{"type":"toolCall","id":"d1","name":"get_window_state","arguments":{}}]}),
            json!({"role":"toolResult","toolCallId":"d1","toolName":"get_window_state","content":[{"type":"text","text":"ok"}],
                "details":{"snapshotId":"ds1","images":[
                    {"imageId":"m1","frameStream":"cua:1:1","path":jl_p1,"pixelWidth":2,"pixelHeight":2},
                    {"imageId":"m2","frameStream":"cua:1:2","path":jl_p2,"pixelWidth":2,"pixelHeight":2}
                ]}}),
            json!({"role":"assistant","content":[{"type":"toolCall","id":"d2","name":"get_window_state","arguments":{}}]}),
            json!({"role":"toolResult","toolCallId":"d2","toolName":"get_window_state","content":[{"type":"text","text":"ok"}],
                "details":{"snapshotId":"ds2","images":[
                    {"imageId":"m1b","frameStream":"cua:1:1","path":jl_p1,"unchanged":true,"pixelWidth":2,"pixelHeight":2}
                ]}}),
        ];
        let dual_items = ephemeral_visual_window_items(&dual_msgs, &model);
        assert_eq!(dual_items.len(), 1);
        assert!(
            dual_items[0].0.contains("latest tool call returned no new image"),
            "partial unchanged multi-monitor msg must not claim all screens unchanged: {}",
            dual_items[0].0
        );
    }
}
