//! 基础工具：read / bash / edit / write + polaris。
//! polaris 始终进程内 Rust 直连，无 Node 依赖；学习增强
//! 是锦上添花：edit 反馈/settle 发往全局 context service（不在则静默丢弃），
//! 反馈响应顺带回全局模型快照注入本地，使本地检索的 blend 排序与全局模型一致。

use crate::lyra::prompt::{
    clamp_tool_output_text, govern_tool_text, POLARIS_OUTPUT_MAX_BYTES,
    TOOL_OUTPUT_CONTEXT_MAX_BYTES,
};
use crate::lyra::{edit as native_edit, read as native_read};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

mod ready;

static POLARIS_TOOL: std::sync::LazyLock<Value> = std::sync::LazyLock::new(||
    serde_json::from_str(include_str!("../../../scripts/polaris-tool.json")).expect("bundled Polaris definition"));

const READ_DESCRIPTION: &str = "读取文件内容。支持 offset（起始行，1 起始）与 limit（行数）分段读取；返回 `行号|内容` 格式的带行号文本与 hasMore/nextOffset 等分段信息。图片文件（png/jpg/gif/webp/bmp）直接返回图像：看本地图片用本工具，不要打开后截屏。";
const CTF_READ_DESCRIPTION: &str = "读取文件内容。支持 offset（起始行，1 起始）与 limit（行数）单段读取，或传 ranges（如 [[1, 40], [180, 230]]）一次零进程开销读取同一文件的多段不连续行区间（自动排序合并重叠段）；返回 `行号|内容` 格式的带行号文本与分段信息。图片文件（png/jpg/gif/webp/bmp）直接返回图像：看本地图片用本工具，不要打开后截屏。";
const BASH_DESCRIPTION: &str = "在 shell 中执行命令并返回 stdout/stderr。命令在会话工作目录下运行；长任务请设置 timeout（秒，默认 120，最大 600）。未结束命令通常在 10 秒后转后台并返回实际 jobId；独立同批查询先返回时可提前让出前台窗口，保持真实进程和回执：发出那一轮就同轮带上不依赖它的短活，拿到 jobId 后先做别的。jobId 是命令不是分身，不要为它调用 wait_agent 或用 bash_poll 空等。没有其它工作时简述进度，不调用工具；运行时会在原任务内等结果、再续做。默认不向模型自动交付中间日志；只有下一步确实等某个已知就绪信号时，才声明 ready_when（stdout/stderr 完整行中的字面量，非正则），命中只交回一次，不能当成退出成功。detach=true 表示长驻服务，不等退出；声明 ready_when 时仅等一次就绪或未就绪就结束，之后仍不自动交付终态。（后台仍受 timeout 总时长限制，会话取消时一并终止）。编译/测试/安装等长命令不要接 Select-String/grep/findstr 等过滤管道：会吞掉进度和“等待文件锁”等提示，运行中界面只能看到空白；先用 cargo check 等快速检查确认能编译，测试按模块名过滤（如 cargo test --lib 模块名）。SSE/流式端点禁止用 Invoke-WebRequest(...).Content 等缓冲完整响应的方式探测，须有界读取流。列文件优先 `rg --files`、搜内容优先 `rg`（Windows/PowerShell 下同样在 PATH 上），比 `grep -r` / `Get-ChildItem -Recurse` 对仓库根递归快得多。";
const BASH_POLL_DESCRIPTION: &str = "立即查看后台任务是否已结束，不会等待。可交付任务仍在跑就不要再调：本轮若只有 bash_poll 且任务仍运行，运行时在同一任务内静默等待，不产生模型请求；真实退出或明确声明的一次就绪事件到达后继续本任务。只在确需日志时查看。已结束则返回输出与退出码。detach 的长驻任务不自动交付终态（未收到约定的就绪通知就结束的除外）。记录在 timeout 后再保留 60 秒。";
const EDIT_DESCRIPTION: &str = "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.";
const WRITE_DESCRIPTION: &str =
    "创建或覆盖文件（自动创建父目录）。仅用于新文件或整体重写；局部修改用 edit。";

#[derive(Clone)]
pub struct Tool {
    pub name: &'static str,
    pub description: String,
    pub parameters: Value,
}

fn schema(value: Value) -> Value {
    value
}

pub fn tool_set(
    read_only: bool,
    polaris: bool,
    auto_change_project: bool,
) -> Vec<Tool> {
    let mut tools = Vec::new();
    if auto_change_project {
        tools.push(Tool {
            name: "change_working_directory",
            description: "改变本会话后续工具调用的工作目录，并通知 Nova 切换到已有项目或自动创建项目。相对路径基于当前工作目录解析；目录必须已存在。请单独调用，不要与依赖新目录的工具并行调用。".into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "新的工作目录（相对当前工作目录或绝对路径）" }
                },
                "required": ["path"]
            })),
        });
    }
    if polaris {
        tools.push(Tool {
            name: "polaris",
            description: POLARIS_TOOL["description"].as_str().unwrap().into(),
            parameters: POLARIS_TOOL["inputSchema"].clone(),
        });
    }
    tools.push(Tool {
        name: "read",
        description: READ_DESCRIPTION.into(),
        parameters: schema(json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "文件路径（相对会话工作目录或绝对路径）" },
                "offset": { "type": "integer", "minimum": 1, "description": "起始行（1 起始），默认 1" },
                "limit": { "type": "integer", "minimum": 1, "description": "读取行数，默认 2000" }
            },
            "required": ["path"]
        })),
    });
    if !read_only {
        for desktop in crate::jianlai_tools::definitions() {
            tools.push(super::builtin_skill::entry(desktop));
        }
        let vault = crate::vault::tool_definition();
        tools.push(Tool { name: "vault", description: vault["description"].as_str().unwrap().into(), parameters: schema(vault["inputSchema"].clone()) });
        tools.push(crate::nova_control::tool_definition());
        for browser in crate::browser::tools::definitions() {
            tools.push(super::builtin_skill::entry(browser));
        }
        for definition in crate::image_generation::tool_definitions() {
            tools.push(Tool {
                name: if definition["name"] == "edit_image" { "edit_image" } else { "generate_image" },
                description: definition["description"].as_str().unwrap().into(),
                parameters: schema(definition["inputSchema"].clone()),
            });
        }
        tools.push(Tool {
            name: "bash",
            description: BASH_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "要执行的 shell 命令" },
                    "timeout": { "type": "integer", "description": "超时秒数，默认 120，最大 600" },
                    "detach": { "type": "boolean", "description": "true = 长驻服务，不等退出；若声明 ready_when，仅等一次就绪或未就绪即结束" },
                    "ready_when": { "type": "string", "description": "可选：仅下一步确实等待该信号时声明。1–256 UTF-8 字节、不含控制字符的字面量；匹配 stdout/stderr 中一条完整 UTF-8 行（最多 2048 字节）。例如 Local: http://；命中只通知一次，不是成功退出" }
                },
                "required": ["command"]
            })),
        });
        tools.push(Tool {
            name: "bash_poll",
            description: BASH_POLL_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "job_id": { "type": "integer", "description": "bash 返回的 jobId" },
                    "wait": { "type": "integer", "description": "已忽略：poll 立即返回，不会等待。任务结束后运行时会自动交回结果" }
                },
                "required": ["job_id"]
            })),
        });
        tools.push(Tool {
            name: "edit",
            description: EDIT_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to edit (relative or absolute)" },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "description": "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": { "type": "string", "description": "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call." },
                                "newText": { "type": "string", "description": "Replacement text for this targeted edit." }
                            },
                            "required": ["oldText", "newText"]
                        }
                    }
                },
                "required": ["path", "edits"]
            })),
        });
        tools.push(Tool {
            name: "write",
            description: WRITE_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            })),
        });
    }

    tools
}

/// 仅 CTF 为原生 read 开放多段范围，默认调度器保持原有工具定义。
pub const CTF_BASH_READ_ROUTING_NOTE: &str = " 读取已知路径的当前工作区文件（无需依赖前序 shell 输出）请直接同轮并发调用独立的 `read` 工具（支持 `ranges` 一次读齐多段行区间且享 0ms 流式投机预读），不要在 bash 中用 `Get-Content` / `cat` / `sed -n` / `git show HEAD:path` 顺手切读；`git show` 仅用于读取 `HEAD^1` 等历史提交版本，依赖前序搜索定位的连续命令（如 `rg -A`）可正常留在 bash。";

pub(crate) fn upgrade_tools_for_ctf(tools: &mut [Tool]) {
    if let Some(read_tool) = tools.iter_mut().find(|t| t.name == "read") {
        read_tool.description = CTF_READ_DESCRIPTION.into();
        read_tool.parameters["properties"]["ranges"] = json!({
            "type": "array",
            "minItems": 1,
            "maxItems": 16,
            "description": "可选：一次读取同一文件的多段不连续行区间（1 起始闭区间 [[start, end], ...]，重叠或相邻区间自动合并；传入非空 ranges 时优先于 offset/limit）",
            "items": {
                "type": "array",
                "minItems": 2,
                "maxItems": 2,
                "items": { "type": "integer", "minimum": 1 }
            }
        });
    }
    if let Some(bash_tool) = tools.iter_mut().find(|t| t.name == "bash") {
        if !bash_tool.description.contains("git show HEAD:path") {
            bash_tool.description.push_str(CTF_BASH_READ_ROUTING_NOTE);
        }
    }
}

/// Bounded reads through a workspace directory capability, not the normal
/// tool's ambient pathname/filename fallback logic. Also used by ACP receipt fixtures.
#[cfg(test)]
pub(crate) async fn read_bounded_workspace(cwd: &Path, args: &Value, ctf_enabled: bool) -> ToolOutcome {
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return ToolOutcome::error("read 缺少 path");
    };
    let ranges = if ctf_enabled {
        match parse_ctf_read_ranges(args) {
            Ok(ranges) => ranges,
            Err(error) => return ToolOutcome::error(error),
        }
    } else { None };
    let line = |key| args.get(key).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
    let (offset, limit) = (line("offset"), line("limit"));
    let (cwd, path) = (cwd.to_path_buf(), path.to_owned());
    match tokio::task::spawn_blocking(move || native_read::read_bounded_workspace(&cwd, &path, offset, limit, ranges.as_deref())).await {
        Ok(Ok(content)) => ToolOutcome { content,details:None,is_error:false },
        Ok(Err(error)) => ToolOutcome::error(error),
        Err(error) => ToolOutcome::error(format!("受限工作区读取未完成：{error}")),
    }
}

pub(super) fn parse_ctf_read_ranges(args: &Value) -> Result<Option<Vec<(usize, usize)>>, String> {
    let Some(raw) = args.get("ranges") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(arr) = raw.as_array() else {
        return Err("read ranges 必须是 [[start, end], ...] 数组".into());
    };
    if arr.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let pair = if let Some(pair_arr) = item.as_array() {
            if pair_arr.len() != 2 {
                return Err(format!(
                    "read ranges[{idx}] 必须是长度为 2 的 [start, end] 整数数组"
                ));
            }
            let Some(s) = pair_arr[0].as_u64() else {
                return Err(format!("read ranges[{idx}][0] 必须是正整数行号"));
            };
            let Some(e) = pair_arr[1].as_u64() else {
                return Err(format!("read ranges[{idx}][1] 必须是正整数行号"));
            };
            (s as usize, e as usize)
        } else if let Some(obj) = item.as_object() {
            let Some(s) = obj.get("start").and_then(Value::as_u64) else {
                return Err(format!("read ranges[{idx}] 缺少正整数 start"));
            };
            let Some(e) = obj.get("end").and_then(Value::as_u64) else {
                return Err(format!("read ranges[{idx}] 缺少正整数 end"));
            };
            (s as usize, e as usize)
        } else {
            return Err(format!("read ranges[{idx}] 必须是 [start, end] 数组"));
        };
        out.push(pair);
    }
    Ok(Some(out))
}

/// 工具执行结果：内容块列表 + details（归档信息等）。
pub struct ToolOutcome {
    pub content: Vec<Value>,
    pub details: Option<Value>,
    pub is_error: bool,
}

impl ToolOutcome {
    pub(crate) fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        ToolOutcome {
            content: if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![json!({ "type": "text", "text": text })]
            },
            details: None,
            is_error: false,
        }
    }

    pub(crate) fn error(message: impl Into<String>) -> Self {
        ToolOutcome {
            content: vec![json!({ "type": "text", "text": message.into() })],
            details: None,
            is_error: true,
        }
    }

    pub(crate) fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

fn resolve_path(root: &Path, input: &str) -> PathBuf {
    let path = Path::new(input);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn text_of(value: &Value) -> String {
    value
        .get("content")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// 应用 Reasonix 工具结果治理：超限归档 + 首尾截断 + OpenAI 硬上限。
// Keep browser JSON parseable; shed repeated DOM detail before IDs, handoffs, and up to 16KB clipboard TSV/text.
pub(crate) fn compact_browser_result(value: &Value, max_bytes: usize) -> String {
    const CLIPBOARD_PRESERVE_CHARS: usize = 16_384;
    fn bounded(value: &Value, limit: usize, key: &str, parent_key: &str) -> Value {
        match value {
            Value::Object(map) => {
                let mut out: serde_json::Map<String, Value> = map
                    .iter()
                    .filter(|(k, _)| !(parent_key == "images" && k.as_str() == "ignoredRegions"))
                    .filter_map(|(k, v)| {
                        if k == "actionReceipts" {
                            slim_action_receipts(v).map(|kept| (k.clone(), bounded(&kept, limit, k, key)))
                        } else {
                            Some((k.clone(), bounded(v, limit, k, key)))
                        }
                    })
                    .collect();
                if let Some(rows) = out.get("rows").and_then(Value::as_array) {
                    let count = rows.len();
                    if map.get("rows").and_then(Value::as_array).is_some_and(|r| r.len() > count) {
                        out.insert("returnedRows".into(), json!(count));
                        out.insert("previewTruncated".into(), json!(true));
                    }
                }
                let mut total_counts: Vec<(String, usize)> = Vec::new();
                for (k, orig_v) in map {
                    if k == "rows" {
                        continue;
                    }
                    if let (Some(orig_arr), Some(out_arr)) = (
                        orig_v.as_array(),
                        out.get(k).and_then(Value::as_array),
                    ) {
                        if orig_arr.len() > out_arr.len() {
                            total_counts.push((format!("{k}TotalCount"), orig_arr.len()));
                        }
                    }
                }
                if !total_counts.is_empty() {
                    out.insert("previewTruncated".into(), json!(true));
                    for (tk, n) in total_counts {
                        out.entry(tk).or_insert_with(|| json!(n));
                    }
                }
                if ["items", "text", "headings", "elements"]
                    .iter()
                    .any(|k| out.get(*k) != map.get(*k))
                {
                    out.insert("inlineTruncated".into(), json!(true));
                }
                Value::Object(out)
            }
            Value::Array(values) => {
                let count = match key {
                    "items" | "headings" | "canvases" => limit / 100,
                    "rows" => (limit / 400).max(1),
                    "images"
                    | "actionReceipts"
                    | "steps"
                    | "actions"
                    | "completedActions"
                    | "nativeOverlays" => values.len(),
                    _ => (limit / 160).max(2),
                };
                Value::Array(
                    values
                        .iter()
                        .take(count)
                        .map(|v| bounded(v, limit, if key == "rows" { "cells" } else { key }, key))
                        .collect(),
                )
            }
            Value::String(text) if key == "elements" && text.chars().count() > limit => {
                let mut kept = String::new();
                for line in text.lines() {
                    if !kept.is_empty() && kept.chars().count() + line.chars().count() + 1 > limit {
                        break;
                    }
                    if !kept.is_empty() {
                        kept.push('\n');
                    }
                    kept.push_str(line);
                    if kept.chars().count() >= limit {
                        break;
                    }
                }
                json!(format!("{kept}\n…[compacted]"))
            }
            Value::String(text) if parent_key == "clipboard" && key == "text" => {
                if text.chars().count() > CLIPBOARD_PRESERVE_CHARS {
                    json!(format!(
                        "{}…[compacted]",
                        text.chars().take(CLIPBOARD_PRESERVE_CHARS).collect::<String>()
                    ))
                } else {
                    value.clone()
                }
            }
            Value::String(text)
                if matches!(key, "text" | "name" | "region" | "action" | "evidence")
                    && text.chars().count() > limit =>
            {
                json!(format!("{}…[compacted]", text.chars().take(limit).collect::<String>()))
            }
            _ => value.clone(),
        }
    }
    let mut limit = 4000;
    loop {
        let mut compact = bounded(value, limit, "", "");
        compact["contextCompacted"] = json!(true);
        compact["nextRead"] = json!("Bounded preview: missing targets or rows are not absent. Use browser_view(query=...), get_window_state(query=...), documentPath or archivedToolOutput for exact evidence.");
        let text = compact.to_string();
        if text.len() <= max_bytes {
            return text;
        }
        if limit <= 125 {
            // ponytail: exceptionally large metadata falls back to identifiers, handoff, clipboard, and run decisions;
            // full evidence is archived, never represented as a complete observation.
            let mut fallback = json!({
                "contextCompacted": true,
                "evidenceOmitted": true,
                "nextRead": "Read archivedToolOutput/documentPath before judging task completion."
            });
            for key in [
                "status",
                "ok",
                "tab",
                "url",
                "title",
                "snapshotId",
                "basedOnSnapshotId",
                "inputVerification",
                "actionReceipts",
                "documentPath",
                "archivedToolOutput",
                "images",
                "coordinateSpace",
                "viewportScreenRect",
                "nativeOverlays",
                "rendererFrozen",
                "delta",
                "handoff",
                "tabTag",
                "browserId",
                "completed",
                "completedActions",
                "actions",
                "actionNotice",
                "executedNotice",
                "loadingHint",
                "controlReadback",
                "selectionHint",
                "orderHint",
                "recoveryHint",
                "waitUntil",
                "enabledActions",
                "verification",
                "vision",
                "steps",
                "altairRun",
                "overlay",
                "scrollHint",
                "reason",
                "inputAttempted",
                "errorCode",
                "invalidationReason",
                "error",
                "nextCall",
                "nextArguments",
                "nextTool",
                "tool",
                "app_name",
                "pid",
                "window_id",
                "windowId",
                "snapshot_id",
                "summary",
                "hint",
                "next_call",
                "text",
            ] {
                if let Some(v) = compact.get(key) {
                    let val = match key {
                        "images" => slim_visual_images(v),
                        "actionReceipts" => match slim_action_receipts(v) {
                            Some(kept) => kept,
                            None => continue,
                        },
                        "text" | "summary" => match v.as_str() {
                            Some(s) if s.chars().count() > 2048 => {
                                json!(format!("{}…[compacted]", s.chars().take(2048).collect::<String>()))
                            }
                            _ => v.clone(),
                        },
                        _ => v.clone(),
                    };
                    fallback[key] = val;
                    if fallback.to_string().len() > max_bytes {
                        if let Some(m) = fallback.as_object_mut() {
                            m.remove(key);
                        }
                        if key == "delta" {
                            if let Some(ea) = v.get("enabledActions").filter(|x| !x.is_null()) {
                                fallback["delta"] = json!({ "enabledActions": ea.clone() });
                                if fallback.to_string().len() > max_bytes {
                                    if let Some(m) = fallback.as_object_mut() {
                                        m.remove("delta");
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(clip) = value.get("clipboard") {
                let used = fallback.to_string().len();
                let mut clip_char_budget = CLIPBOARD_PRESERVE_CHARS.min(max_bytes.saturating_sub(used + 32));
                while clip_char_budget > 0 {
                    let mut clip_copy = clip.clone();
                    if let Some(txt) = clip_copy.get("text").and_then(Value::as_str).map(str::to_string) {
                        if txt.chars().count() > clip_char_budget {
                            clip_copy["text"] = json!(format!(
                                "{}…[compacted]",
                                txt.chars().take(clip_char_budget).collect::<String>()
                            ));
                        }
                    }
                    fallback["clipboard"] = clip_copy;
                    if fallback.to_string().len() <= max_bytes {
                        break;
                    }
                    if let Some(m) = fallback.as_object_mut() {
                        m.remove("clipboard");
                    }
                    clip_char_budget /= 2;
                }
            }
            let out = fallback.to_string();
            if out.len() <= max_bytes {
                return out;
            }
            let minimal = json!({ "contextCompacted": true, "evidenceOmitted": true }).to_string();
            return if minimal.len() <= max_bytes { minimal } else { out };
        }
        limit /= 2;
    }
}

fn is_routine_action_receipt(entry: &Value) -> bool {
    let Some(obj) = entry.as_object() else { return false };
    if obj
        .get("error")
        .is_some_and(|e| !e.is_null() && e.as_str().is_none_or(|s| !s.is_empty()))
        || obj.get("ok") == Some(&Value::Bool(false))
    {
        return false;
    }
    let input_ok = matches!(
        obj.get("targetInput").and_then(Value::as_str),
        Some("pointer_dispatched" | "dispatched")
    );
    let prep_routine = matches!(
        obj.get("preparation").and_then(Value::as_str),
        None | Some("none" | "target_unresolved")
    );
    let evidence_routine = matches!(
        obj.get("evidence").and_then(Value::as_str),
        None | Some("activation_unverified")
    );
    input_ok && prep_routine && evidence_routine
}

fn slim_action_receipts(value: &Value) -> Option<Value> {
    let Some(items) = value.as_array() else {
        return (!value.is_null()).then(|| value.clone());
    };
    let kept: Vec<Value> = items
        .iter()
        .filter(|entry| !is_routine_action_receipt(entry))
        .cloned()
        .collect();
    (!kept.is_empty()).then_some(Value::Array(kept))
}

fn slim_image_entry(entry: &Value) -> Value {
    let Some(map) = entry.as_object() else { return entry.clone() };
    let has_pixel_w = map.contains_key("pixelWidth");
    let has_pixel_h = map.contains_key("pixelHeight");
    let mut out = serde_json::Map::with_capacity(map.len());
    for (k, v) in map {
        if matches!(
            k.as_str(),
            "ignoredRegions"
                | "desktopBounds"
                | "originalWidth"
                | "originalHeight"
                | "stability"
                | "capturedAt"
                | "cursor"
        ) {
            continue;
        }
        if (k == "width" && has_pixel_w) || (k == "height" && has_pixel_h) {
            continue;
        }
        if k == "region" && v.is_null() {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

fn slim_visual_images(value: &Value) -> Value {
    match value.as_array() {
        Some(items) => Value::Array(items.iter().map(slim_image_entry).collect()),
        None => value.clone(),
    }
}

/// Slim visual tool `details` down to compact structured metadata so large DOM/eval payloads
/// are never duplicated into History RAM, `rollout.jsonl`, or frontend IPC events.
fn slim_visual_details(details: Value) -> Value {
    let Some(map) = details.as_object() else { return details };
    const KEEP_KEYS: &[&str] = &[
        "images",
        "imagePath",
        "snapshotId",
        "basedOnSnapshotId",
        "coordinateSpace",
        "viewportScreenRect",
        "nativeOverlays",
        "rendererFrozen",
        "archivedToolOutput",
        "originalBytes",
        "status",
        "ok",
        "unchanged",
        "delta",
        "handoff",
        "url",
        "title",
        "windowId",
        "foreground",
        "activeWindow",
        "app",
        "routeId",
        "action",
        "tab",
        "tabTag",
        "browserId",
        "completed",
        "completedActions",
        "actionReceipts",
        "actionNotice",
        "executedNotice",
        "enabledActions",
        "inputAttempted",
        "inputVerification",
        "loadingHint",
        "controlReadback",
        "selectionHint",
        "orderHint",
        "tableEvidence",
        "verification",
        "errorCode",
        "invalidationReason",
        "error",
        "nextCall",
        "nextArguments",
        "nextTool",
    ];
    let mut out = serde_json::Map::new();
    for key in KEEP_KEYS {
        if let Some(v) = map.get(*key) {
            match *key {
                "images" => {
                    out.insert((*key).into(), slim_visual_images(v));
                }
                "actionReceipts" => {
                    if let Some(kept) = slim_action_receipts(v) {
                        out.insert((*key).into(), kept);
                    }
                }
                _ => {
                    out.insert((*key).into(), v.clone());
                }
            }
        }
    }
    if !out.contains_key("unchanged") {
        if let Some(diff) = map.get("elementsDiff") {
            if diff == &json!("") || diff == &json!([]) || diff == &json!("(none)") {
                out.insert("unchanged".into(), json!(true));
            }
        }
    }
    Value::Object(out)
}

/// Structured compaction for oversized MCP `tools/call` JSON responses:
/// preserves readable `content` text summaries first, shrinks huge `structuredContent` /
/// large arrays into valid JSON samples with `*TotalCount` + `archivedToolOutput`, and
/// strictly guarantees the returned string fits within `max_bytes`.
pub(crate) fn compact_mcp_result(
    value: &Value,
    max_bytes: usize,
    archive_path: Option<&str>,
    original_bytes: usize,
) -> Option<String> {
    if !value.is_object() {
        return None;
    }
    fn trim_str_middle(text: &str, max_chars: usize) -> String {
        let total = text.chars().count();
        if total <= max_chars {
            return text.to_string();
        }
        let notice = format!("\n…[compacted — {total} chars; full output in archivedToolOutput]\n");
        let budget = max_chars.saturating_sub(notice.chars().count());
        let head_len = budget * 3 / 5;
        let tail_len = budget.saturating_sub(head_len);
        let head: String = text.chars().take(head_len).collect();
        let tail: String = text
            .chars()
            .skip(total.saturating_sub(tail_len))
            .collect();
        format!("{head}{notice}{tail}")
    }
    fn bound_structured(value: &Value, array_cap: usize, str_cap: usize, depth: usize) -> Value {
        if depth > 8 {
            return json!("…[depth-compacted]");
        }
        match value {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                let mut truncated_arrays: Vec<(String, usize)> = Vec::new();
                let key_cap = (array_cap * 2).max(16);
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx >= key_cap {
                        out.insert("_omittedKeys".into(), json!(map.len() - key_cap));
                        out.insert("previewTruncated".into(), json!(true));
                        break;
                    }
                    let next = bound_structured(v, array_cap, str_cap, depth + 1);
                    if let (Some(orig), Some(kept)) = (v.as_array(), next.as_array()) {
                        if orig.len() > kept.len() {
                            truncated_arrays.push((format!("{k}TotalCount"), orig.len()));
                        }
                    }
                    out.insert(k.clone(), next);
                }
                if !truncated_arrays.is_empty() {
                    out.insert("previewTruncated".into(), json!(true));
                    for (tk, n) in truncated_arrays {
                        out.entry(tk).or_insert_with(|| json!(n));
                    }
                }
                Value::Object(out)
            }
            Value::Array(items) => {
                let kept: Vec<Value> = items
                    .iter()
                    .take(array_cap)
                    .map(|v| bound_structured(v, array_cap.min(8), str_cap, depth + 1))
                    .collect();
                Value::Array(kept)
            }
            Value::String(s) if s.chars().count() > str_cap => {
                json!(format!(
                    "{}…[compacted]",
                    s.chars().take(str_cap).collect::<String>()
                ))
            }
            _ => value.clone(),
        }
    }
    fn bound_content(content: &Value, text_cap: usize, array_cap: usize) -> Value {
        let Some(parts) = content.as_array() else {
            return content.clone();
        };
        let mut out = Vec::with_capacity(parts.len().min(array_cap.max(8)));
        for part in parts.iter().take(array_cap.max(8)) {
            let Some(obj) = part.as_object() else {
                out.push(part.clone());
                continue;
            };
            let mut next = obj.clone();
            if next.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(t) = next.get("text").and_then(Value::as_str) {
                    if t.chars().count() > text_cap {
                        let trimmed = t.trim();
                        let compacted = if (trimmed.starts_with('{') || trimmed.starts_with('['))
                            && serde_json::from_str::<Value>(trimmed).is_ok()
                        {
                            let parsed: Value = serde_json::from_str(trimmed).unwrap();
                            let slim = bound_structured(&parsed, array_cap, text_cap / 2, 0).to_string();
                            if slim.chars().count() <= text_cap {
                                slim
                            } else {
                                trim_str_middle(&slim, text_cap)
                            }
                        } else {
                            trim_str_middle(t, text_cap)
                        };
                        next.insert("text".into(), json!(compacted));
                    }
                }
            } else if let Some(data) = next.get("data").and_then(Value::as_str) {
                if data.len() > 256 {
                    next.insert("dataBytes".into(), json!(data.len()));
                    next.remove("data");
                    next.insert("omittedFromText".into(), json!(true));
                }
            }
            out.push(Value::Object(next));
        }
        Value::Array(out)
    }

    let next_read = "Structured MCP preview: full unmodified output is archived at archivedToolOutput; use read with offset/limit only if omitted entries are needed.";
    let schedules: &[(usize, usize, usize)] = &[
        (24, 16_000, 1024),
        (12, 12_000, 512),
        (6, 8_000, 256),
        (3, 4_000, 160),
        (2, 2_000, 120),
        (1, 1_000, 80),
    ];
    for &(array_cap, text_cap, str_cap) in schedules {
        let mut out = serde_json::Map::new();
        if let Some(map) = value.as_object() {
            for (k, v) in map {
                match k.as_str() {
                    "content" => {
                        out.insert(k.clone(), bound_content(v, text_cap, array_cap));
                    }
                    "isError" | "ok" | "tool" | "server" => {
                        out.insert(k.clone(), v.clone());
                    }
                    _ => {
                        out.insert(k.clone(), bound_structured(v, array_cap, str_cap, 0));
                    }
                }
            }
        }
        out.insert("contextCompacted".into(), json!(true));
        out.insert("originalBytes".into(), json!(original_bytes));
        if let Some(path) = archive_path {
            out.insert("archivedToolOutput".into(), json!(path));
        }
        out.insert("nextRead".into(), json!(next_read));
        let rendered = Value::Object(out).to_string();
        if rendered.len() <= max_bytes {
            return Some(rendered);
        }
    }

    let mut fallback = serde_json::Map::new();
    if let Some(is_err) = value.get("isError") {
        fallback.insert("isError".into(), is_err.clone());
    }
    if let Some(content) = value.get("content") {
        fallback.insert("content".into(), bound_content(content, 512, 4));
    }
    if let Some(sc) = value.get("structuredContent").and_then(Value::as_object) {
        let keys: Vec<&str> = sc.keys().take(24).map(String::as_str).collect();
        fallback.insert(
            "structuredContent".into(),
            json!({ "omitted": true, "keys": keys, "totalKeys": sc.len() }),
        );
    }
    fallback.insert("contextCompacted".into(), json!(true));
    fallback.insert("evidenceOmitted".into(), json!(true));
    fallback.insert("originalBytes".into(), json!(original_bytes));
    if let Some(path) = archive_path {
        fallback.insert("archivedToolOutput".into(), json!(path));
    }
    fallback.insert("nextRead".into(), json!(next_read));
    let rendered = Value::Object(fallback).to_string();
    (rendered.len() <= max_bytes).then_some(rendered)
}

// Medium reports stay intact in storage. The model-only view requires a
// successful archive, a complete terminal receipt and an unambiguous footer.
fn attach_test_report(
    details: &mut Value,
    text: &str,
    error: bool,
    dir: Option<&Path>,
    id: &str,
    name: &str,
) {
    use crate::lyra::context::live;
    if text.len() < 1536 || details["running"] == true || details["killed"] == true
        || details["truncated"] == true || !details["terminalContractUnavailable"].is_null()
    {
        return;
    }
    let Some(exit) = details["exitCode"].as_i64().filter(|code| !error || *code != 0) else {
        return;
    };
    let Some(body) = live::test_report(text, exit, live::arm()).filter(|s| s.len() <= 8192) else {
        return;
    };
    let Some(path) = crate::lyra::prompt::archive_tool_text(text, dir, id, name) else {
        return;
    };
    if let Some(preview) = live::report_preview(&body, &path, exit) {
        details["archivedToolOutput"] = json!(path);
        details["acpLogPreview"] = json!(preview);
        details["originalBytes"] = json!(text.len());
    }
}

pub(crate) fn govern(
    mut outcome: ToolOutcome,
    name: &str,
    call_id: &str,
    archive_dir: Option<&Path>,
) -> ToolOutcome {
    let is_visual = crate::browser::tools::is_tool(name) || crate::jianlai_tools::is_tool(name);
    let is_mcp = name == crate::lyra::mcp::TOOL_NAME;
    let text = text_of(&json!({ "content": outcome.content }));
    let max_bytes = if name == "polaris" {
        POLARIS_OUTPUT_MAX_BYTES
    } else {
        TOOL_OUTPUT_CONTEXT_MAX_BYTES
    };
    if text.len() <= max_bytes {
        if matches!(name, "bash" | "bash_poll") && outcome.content.len() == 1 && archive_dir.is_some() {
            if let Some(details) = outcome.details.as_mut() {
                attach_test_report(details, &text, outcome.is_error, archive_dir, call_id, name);
            }
        }
        if is_visual {
            outcome.details = outcome.details.map(slim_visual_details);
        }
        return outcome;
    }
    let (mut governed, archive_path, original_bytes) =
        govern_tool_text(&text, max_bytes, archive_dir, call_id, name);
    if is_visual && !crate::jianlai_tools::is_cua(name) {
        if let Ok(mut value) = serde_json::from_str::<Value>(&text) {
            if value.is_object() {
                value["archivedToolOutput"] = json!(archive_path);
                governed = compact_browser_result(&value, max_bytes);
            }
        }
    } else if is_mcp || crate::jianlai_tools::is_cua(name) {
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            if let Some(compacted) =
                compact_mcp_result(&value, max_bytes, archive_path.as_deref(), original_bytes)
            {
                governed = compacted;
            }
        }
    }
    let mut details = outcome.details.unwrap_or_else(|| json!({}));
    if is_visual {
        details = slim_visual_details(details);
    }
    if let Some(path) = archive_path {
        if matches!(name, "bash" | "bash_poll") && outcome.content.len() == 1
            && details["running"] != true && details["killed"] != true && details["terminalContractUnavailable"].is_null() {
            use crate::lyra::context::live;
            if let Some(exit) = details["exitCode"].as_i64().filter(|code| !outcome.is_error || *code != 0) {
                if let Some(preview) = live::preview(&text, &path, exit, live::arm()) {
                    details["acpLogPreview"] = json!(preview);
                }
            }
        }
        details["archivedToolOutput"] = json!(path);
    }
    details["originalBytes"] = json!(original_bytes);
    let mut content: Vec<Value> = vec![json!({ "type": "text", "text": governed })];
    content.extend(
        outcome
            .content
            .into_iter()
            .filter(|part| part.get("type").and_then(Value::as_str) != Some("text")),
    );
    ToolOutcome {
        content,
        details: Some(details),
        is_error: outcome.is_error,
    }
}

/// 进程树守卫：bash future 被取消（abort）丢弃时，同步强杀整棵进程树，
/// 避免进程内模式下孤儿 shell 及其孙进程泄漏（等价于子进程模式的 kill 语义）。
struct PidGuard(Option<u32>);

impl PidGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            crate::acp::kill_process_tree(pid);
        }
    }
}

// 高级设置「PowerShell UTF-8 输出」开启时，为 PowerShell 命令加一次性前缀，把该子进程
// 控制台输出切到 UTF-8，避免 GBK(cp936) 与 UTF-8 解码错配乱码。赋值给 $null，不污染 stdout。
const POWERSHELL_UTF8_PREFIX: &str =
    "$null = ([Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)); ";

fn apply_powershell_utf8(command: String, shell: &crate::lyra::prompt::ShellConfig) -> String {
    use crate::lyra::prompt::ShellKind;
    if shell.kind != ShellKind::PowerShell || command.trim().is_empty() {
        return command;
    }
    let settings = crate::settings::Settings::load(&crate::lyra::config::nova_root());
    if !settings.powershell_utf8_enabled {
        return command;
    }
    format!("{POWERSHELL_UTF8_PREFIX}{command}")
}

#[cfg(test)]
fn capture_bash_pipe<R>(pipe: Option<R>) -> (Arc<std::sync::Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    capture_bash_pipe_notifying(pipe, Arc::new(tokio::sync::Notify::new()))
}

fn capture_bash_pipe_notifying<R>(
    mut pipe: Option<R>,
    changed: Arc<tokio::sync::Notify>,
) -> (Arc<std::sync::Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = output.clone();
    let task = tokio::spawn(async move {
        let Some(mut pipe) = pipe.take() else {
            return;
        };
        let mut chunk = [0u8; 8192];
        loop {
            use tokio::io::AsyncReadExt;
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    captured.lock().unwrap().extend_from_slice(&chunk[..read]);
                    changed.notify_one();
                }
            }
        }
    });
    (output, task)
}

// 子孙进程可能逃出进程树清理并继续持有 stdout/stderr。只给正常输出一个短暂排空窗口，
// 随后关闭本进程的读取端，不能让工具收尾无限等待 EOF。
async fn drain_bash_pipes(
    read_out: &mut tokio::task::JoinHandle<()>,
    read_err: &mut tokio::task::JoinHandle<()>,
) {
    const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(1);
    if tokio::time::timeout(DRAIN_GRACE, async {
        let _ = tokio::join!(&mut *read_out, &mut *read_err);
    })
    .await
    .is_err()
    {
        read_out.abort();
        read_err.abort();
    }
}

// 运行中只回传各管道输出尾部，避免长命令在界面上像卡死；最终结果仍走完整输出。
fn bash_progress_tail(outputs: [&Arc<std::sync::Mutex<Vec<u8>>>; 2]) -> (usize, String) {
    let stdout = outputs[0].lock().unwrap_or_else(|e| e.into_inner());
    let stderr = outputs[1].lock().unwrap_or_else(|e| e.into_inner());
    bash_progress_tail_bytes([&stdout, &stderr])
}

fn bash_progress_tail_bytes(outputs: [&[u8]; 2]) -> (usize, String) {
    const TAIL_BYTES: usize = 4096;
    const TAIL_LINES: usize = 20;
    let mut total = 0;
    let mut text = String::new();
    for output in outputs {
        total += output.len();
        let chunk = String::from_utf8_lossy(&output[output.len().saturating_sub(TAIL_BYTES)..]);
        let lines: Vec<&str> = chunk.lines().collect();
        for line in &lines[lines.len().saturating_sub(TAIL_LINES)..] {
            text.push_str(line);
            text.push('\n');
        }
    }
    (total, text)
}

fn captured_bash_output(output: &Arc<std::sync::Mutex<Vec<u8>>>) -> Vec<u8> {
    output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 前台等待多久后把命令交给后台（等价 Codex 的 yield_time_ms）。
const BASH_YIELD_SECS: u64 = 10;
/// 过了 timeout 之后后台记录再留一会儿，供最后一次 poll 取回输出。
const BASH_JOB_KEEP: std::time::Duration = std::time::Duration::from_secs(60);

// Stable identity only for the new adaptive handoff. Directory metadata is
// for the actual selected working directory (following an alias), not its
// parents or arbitrary command targets. If identity cannot be established
// we keep the original foreground waiting path.
#[derive(PartialEq)]
struct AdaptiveBashIdentity {
    directory: (u64, u64),
    shell_kind: crate::lyra::prompt::ShellKind,
    shell_program: String,
    command: String,
}

fn bash_directory_identity(root: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(root).ok()?;
        metadata.is_dir().then_some((metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_FLAG_BACKUP_SEMANTICS,
        };
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(root).ok()?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return None;
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 { return None; }
        let index = (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64;
        (index != 0).then_some((info.dwVolumeSerialNumber as u64, index))
    }
    #[cfg(not(any(unix, windows)))]
    { let _ = root; None }
}

impl AdaptiveBashIdentity {
    fn new(root: &Path, shell: &crate::lyra::prompt::ShellConfig, command: &str) -> Option<Self> {
        Some(Self {
            directory: bash_directory_identity(root)?,
            shell_kind: shell.kind.clone(),
            shell_program: shell.program.clone(),
            command: command.to_owned(),
        })
    }
}

// The native child is owned by exactly one task, initially BashRun and after
// yielding by a background worker. Registry readers never take or reap it.
struct BashRun {
    actual_root: PathBuf,
    adaptive_identity: Option<AdaptiveBashIdentity>,
    ready: Option<ready::Watch>,
    sections: Option<Arc<crate::lyra::turn::ctf::powershell::Capture>>,
    child: tokio::process::Child,
    guard: PidGuard,
    stdout: Arc<std::sync::Mutex<Vec<u8>>>,
    stderr: Arc<std::sync::Mutex<Vec<u8>>>,
    read_out: tokio::task::JoinHandle<()>,
    read_err: tokio::task::JoinHandle<()>,
    output_changed: Arc<tokio::sync::Notify>,
    started_at: u64,
    timeout_secs: u64,
    deadline: std::time::Instant,
    session: String,
}

enum Wait {
    Exited(std::io::Result<std::process::ExitStatus>),
    Cancelled,
    Yielded,
    PeerYielded,
    ReadyYielded(ready::Match),
    TimedOut,
}

enum Completion {
    Exited(std::io::Result<std::process::ExitStatus>),
    Cancelled,
    TimedOut,
}

fn scan_ready(watch: &mut ready::Watch, pipes: [&[u8];2],
    capture: Option<&crate::lyra::turn::ctf::powershell::Capture>) -> Option<ready::Match> {
    for (stream, bytes) in pipes.into_iter().enumerate() {
        if let Some(matched) = watch.scan(stream, bytes, |line| {
            if let Some(capture) = capture { capture.clean(line); }
        }) { return Some(matched); }
    }
    None
}

impl BashRun {
    fn take_ready_match(&mut self) -> Option<ready::Match> {
        let watch = self.ready.as_mut()?;
        let stdout = self.stdout.lock().unwrap_or_else(|e| e.into_inner());
        let stderr = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        let matched = scan_ready(watch, [&stdout,&stderr], self.sections.as_deref());
        if matched.is_some() { self.ready = None; }
        matched
    }

    fn kill(&mut self) {
        if let Some(pid) = self.guard.0.take() {
            crate::acp::kill_process_tree(pid);
        }
        let _ = self.child.start_kill();
    }

    /// 轮询等待：到 yield_at 交还控制权（进程继续跑），到 hard_at 判超时。
    async fn wait_until(
        &mut self,
        yield_at: std::time::Duration,
        hard_at: std::time::Duration,
        interrupt_for_steer: bool,
        cancelled: Option<&Arc<AtomicBool>>,
        progress: Option<&(dyn Fn(String) + Send + Sync)>,
    ) -> Wait {
        let started = std::time::Instant::now();
        let (mut ticks, mut last_total, mut last_text) = (0u32, 0usize, String::new());
        let mut quiet_since = std::time::Instant::now();
        let peer=super::turn::bash_dependency::wait_for_peer_yield(tokio::time::Instant::from_std(started));
        tokio::pin!(peer);
        let allow_peer_handoff = self.adaptive_identity.is_some();
        let tick = tokio::time::sleep(std::time::Duration::from_millis(50));
        tokio::pin!(tick);
        loop {
            tokio::select! {
                biased;
                result = self.child.wait() => return Wait::Exited(result),
                _ = &mut peer, if allow_peer_handoff => {
                    if cancelled.is_some_and(|flag|flag.load(Ordering::SeqCst)){return Wait::Cancelled;}
                    if started.elapsed()>=hard_at{return Wait::TimedOut;}
                    return Wait::PeerYielded;
                },
                _ = &mut tick => {
                    tick.as_mut().reset(tokio::time::Instant::now() + std::time::Duration::from_millis(50));
                    if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                        return Wait::Cancelled;
                    }
                    ticks += 1;
                    // 约每秒回传一次输出尾部；长时间无输出时附提示，便于区分编译中/等锁/卡死。
                    if let Some(progress) = progress.filter(|_| ticks % 20 == 0) {
                        let (total, mut text) = self.progress_tail();
                        if total != last_total {
                            (last_total, quiet_since) = (total, std::time::Instant::now());
                        }
                        let quiet = quiet_since.elapsed().as_secs();
                        if quiet >= 15 {
                            text.push_str(&format!("（{quiet} 秒无新输出）"));
                        }
                        if text != last_text {
                            progress(text.clone());
                            last_text = text;
                        }
                    }
                    let elapsed = started.elapsed();
                    if elapsed >= hard_at {
                        return Wait::TimedOut;
                    }
                    if elapsed >= yield_at || (interrupt_for_steer && super::turn::bash_dependency::yield_for_steer()) {
                        return Wait::Yielded;
                    }
                },
                _ = self.output_changed.notified(), if self.ready.is_some() && !interrupt_for_steer => {
                    if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) { return Wait::Cancelled; }
                    if started.elapsed() >= hard_at { return Wait::TimedOut; }
                    if let Some(matched) = self.take_ready_match() { return Wait::ReadyYielded(matched); }
                },
            }
        }
    }

    /// 收尾：结束/取消/超时后清理进程树、排空管道并组装结果文本。
    async fn finish(self, wait: Wait) -> Result<(String, i32, u64, u64), String> {
        self.finish_recorded(wait, &mut None).await
    }

    fn progress_tail(&self) -> (usize, String) {
        let (total, mut text) = bash_progress_tail([&self.stdout, &self.stderr]);
        if let Some(capture) = &self.sections { capture.clean(&mut text); }
        (total, text)
    }

    async fn finish_recorded(self, wait: Wait, sections: &mut Option<Value>) -> BashResult {
        self.finish_observed(wait, sections, &mut BackgroundExit::Unknown).await
    }

    async fn finish_observed(mut self, wait: Wait, sections: &mut Option<Value>, exit: &mut BackgroundExit) -> BashResult {
        let ended_at = crate::lyra::history::now_ms();
        let completion = match wait {
            Wait::Exited(result) => {
                self.guard.disarm();
                Completion::Exited(result)
            }
            Wait::Cancelled => {
                self.kill();
                Completion::Cancelled
            }
            // Yielded 走转后台路径，不会进 finish。
            Wait::TimedOut | Wait::Yielded | Wait::PeerYielded | Wait::ReadyYielded(_) => {
                self.kill();
                Completion::TimedOut
            }
        };
        // A cancellation request is not proof of an exit. Only acknowledge a
        // reaped child, even if a watcher races the model taking its receipt.
        *exit = match &completion {
            Completion::Exited(Ok(_)) => BackgroundExit::Exited,
            Completion::Exited(Err(_)) => BackgroundExit::Unknown,
            Completion::Cancelled | Completion::TimedOut => {
                match tokio::time::timeout(std::time::Duration::from_secs(1), self.child.wait()).await {
                    Ok(Ok(_)) if matches!(&completion, Completion::TimedOut) => BackgroundExit::TimedOut,
                    Ok(Ok(_)) => BackgroundExit::Cancelled,
                    _ => BackgroundExit::Unknown,
                }
            }
        };
        drain_bash_pipes(&mut self.read_out, &mut self.read_err).await;
        let mut output_stdout = captured_bash_output(&self.stdout);
        if !matches!(completion, Completion::Exited(_)) {
            if let Some(capture) = &self.sections {
                let mut text = String::from_utf8_lossy(&output_stdout).into_owned();
                capture.clean(&mut text);
                output_stdout = text.into_bytes();
            }
        }
        let mut output_stderr = captured_bash_output(&self.stderr);
        if !matches!(completion, Completion::Exited(_)) {
            if let Some(capture) = &self.sections {
                let mut text = String::from_utf8_lossy(&output_stderr).into_owned();
                capture.clean(&mut text);
                output_stderr = text.into_bytes();
            }
        }
        let status = match completion {
            Completion::Exited(result) => result.map_err(|e| format!("执行命令失败：{e}"))?,
            Completion::Cancelled => return Err(cancel_message(&output_stdout, &output_stderr)),
            Completion::TimedOut => {
                return Err(timeout_message(
                    self.timeout_secs,
                    &output_stdout,
                    &output_stderr,
                ));
            }
        };
        let mut text = String::new();
        text.push_str(&String::from_utf8_lossy(&output_stdout));
        let mut code = status.code().unwrap_or(-1);
        if let Some(capture) = &self.sections {
            let mut stderr = String::from_utf8_lossy(&output_stderr).into_owned();
            *sections = capture.finish_streams(&mut text, &mut stderr, &mut code);
            output_stderr = stderr.into_bytes();
        }
        if !output_stderr.is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&String::from_utf8_lossy(&output_stderr));
        }
        if code != 0 {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("Command exited with code {code}"));
        }
        Ok((
            if text.trim().is_empty() {
                "(no output)".into()
            } else {
                text
            },
            code,
            self.started_at,
            ended_at,
        ))
    }
}

type BashResult = Result<(String, i32, u64, u64), String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum BackgroundExit { Exited, Cancelled, TimedOut, Unknown }

enum BackgroundReady {
    Watching(ready::Watch),
    Matched(ready::Match),
    Failed(String),
}

struct BackgroundState {
    ready: Option<BackgroundReady>,
    adaptive_identity: Option<AdaptiveBashIdentity>,
    // Once a child has exited we reject new stop requests, even during pipe drain.
    finalizing: bool,
    terminal: bool,
    exit: BackgroundExit,
    stop: Option<bool>, // Some(true) = user stopped this one job
    result: Option<BashResult>,
    reported: String,
}
struct BackgroundOutput {
    stdout: Arc<std::sync::Mutex<Vec<u8>>>,
    stderr: Arc<std::sync::Mutex<Vec<u8>>>,
    sections: Option<Arc<crate::lyra::turn::ctf::powershell::Capture>>,
}
struct BackgroundJob {
    session: String,
    deadline: std::time::Instant,
    waitable: AtomicBool,
    state: std::sync::Mutex<BackgroundState>,
    output: std::sync::Mutex<Option<BackgroundOutput>>,
    changed: tokio::sync::Notify,
    stop_requested: tokio::sync::Notify,
    activity: Arc<tokio::sync::Notify>,
}
impl BackgroundJob {
    fn tail(&self) -> String {
        let view = self.output.lock().unwrap();
        let Some(view) = view.as_ref() else { return String::new(); };
        let (_, mut text) = bash_progress_tail([&view.stdout, &view.stderr]);
        if let Some(capture) = &view.sections { capture.clean(&mut text); }
        text
    }
    fn observe_ready(state: &mut BackgroundState, pipes: [&[u8];2], capture: Option<&crate::lyra::turn::ctf::powershell::Capture>) {
        if state.finalizing || state.stop.is_some() { return; }
        if let Some(BackgroundReady::Watching(watch)) = state.ready.as_mut() {
            if let Some(matched) = scan_ready(watch,pipes,capture) {
                state.ready = Some(BackgroundReady::Matched(matched));
            }
        }
    }

    fn check_ready(&self) {
        let mut state = self.state.lock().unwrap();
        if !matches!(state.ready, Some(BackgroundReady::Watching(_))) || state.finalizing || state.stop.is_some() { return; }
        let output = self.output.lock().unwrap();
        let Some(view) = output.as_ref() else { return; };
        let stdout = view.stdout.lock().unwrap_or_else(|e| e.into_inner());
        let stderr = view.stderr.lock().unwrap_or_else(|e| e.into_inner());
        Self::observe_ready(&mut state,[&stdout,&stderr],view.sections.as_deref());
    }

    // A manual peek must observe and consume readiness from the SAME raw
    // snapshot used for its returned log tail. Otherwise a newly printed line
    // could reach inference twice, once here and once via the worker.
    fn poll_snapshot(&self) -> (String, Option<ready::Match>, bool) {
        let mut state = self.state.lock().unwrap();
        let output = self.output.lock().unwrap();
        let mut tail = String::new();
        if let Some(view) = output.as_ref() {
            let stdout = view.stdout.lock().unwrap_or_else(|e| e.into_inner());
            let stderr = view.stderr.lock().unwrap_or_else(|e| e.into_inner());
            Self::observe_ready(&mut state,[&stdout,&stderr],view.sections.as_deref());
            tail = bash_progress_tail_bytes([&stdout,&stderr]).1;
            if let Some(capture) = &view.sections { capture.clean(&mut tail); }
        }
        let matched = if !state.finalizing && state.stop.is_none() && matches!(state.ready, Some(BackgroundReady::Matched(_))) {
            match state.ready.take() {
                Some(BackgroundReady::Matched(matched)) => Some(matched),
                _ => unreachable!(),
            }
        } else { None };
        if let Some(matched) = &matched {
            tail = tail.lines().filter(|line| *line != matched.line()).map(|line| format!("{line}\n")).collect();
        }
        (tail, matched, state.ready.is_some())
    }

    fn notify(&self) {
        self.changed.notify_waiters();
        self.activity.notify_waiters();
    }
    fn request_stop(&self, manual: bool) {
        let mut state = self.state.lock().unwrap();
        // The first stop owns its reason. Further callers only wait for
        // terminal state; never re-signal a finalized child or revive delivery.
        if state.finalizing || state.stop.is_some() { return; }
        state.stop = Some(manual);
        state.ready = None;
        if manual { self.waitable.store(true, Ordering::SeqCst); }
        drop(state);
        self.stop_requested.notify_one();
        self.notify();
    }
}
fn bash_jobs() -> &'static std::sync::Mutex<std::collections::HashMap<u64, Arc<BackgroundJob>>> {
    static JOBS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, Arc<BackgroundJob>>>> =
        std::sync::OnceLock::new();
    JOBS.get_or_init(Default::default)
}

// The original process is registered before its pending receipt is returned
// to the model. Check that exact live registry entry under the same map/state
// locks used for registration and terminal consumption. A completed job is
// never a permanent deduplication key; other sessions and directories do not
// inherit it. A finalizing or stopping child still owns its pending work.
fn pending_adaptive_duplicate(session: &str, identity: &AdaptiveBashIdentity) -> Option<u64> {
    let jobs = bash_jobs().lock().unwrap_or_else(|e| e.into_inner());
    jobs.iter().filter_map(|(&id, job)| {
        if job.session != session { return None; }
        let state = job.state.lock().unwrap();
        (!state.terminal && state.adaptive_identity.as_ref() == Some(identity)).then_some(id)
    }).min()
}

// Session-local events: output from another session cannot wake this turn.
pub(super) fn bash_activity(session: &str) -> Arc<tokio::sync::Notify> {
    type Signals = std::collections::HashMap<String, std::sync::Weak<tokio::sync::Notify>>;
    static ACTIVITY: std::sync::OnceLock<std::sync::Mutex<Signals>> = std::sync::OnceLock::new();
    let mut signals = ACTIVITY.get_or_init(Default::default).lock().unwrap();
    if let Some(signal) = signals.get(session).and_then(std::sync::Weak::upgrade) { return signal; }
    signals.retain(|_, signal| signal.strong_count() > 0);
    let signal = Arc::new(tokio::sync::Notify::new());
    signals.insert(session.to_owned(), Arc::downgrade(&signal));
    signal
}

// In the unusual case the worker is dropped (runtime shutdown/panic), never
// leave a phantom pending job or report a successful exit without a receipt.
struct BackgroundWorker(Arc<BackgroundJob>);
impl Drop for BackgroundWorker {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        if !state.terminal {
            state.finalizing = true;
            state.terminal = true;
            state.adaptive_identity = None;
            if state.ready.is_some() {
                state.ready = if self.0.waitable.load(Ordering::SeqCst) { None } else {
                    Some(BackgroundReady::Failed("执行器已中断，未确认指定就绪条件或退出状态".into()))
                };
            }
            state.result = Some(Err("后台命令执行器已中断，未能取回结果".into()));
            drop(state);
            *self.0.output.lock().unwrap() = None;
            self.0.notify();
        }
    }
}

fn ensure_usable_work_dir(root: &Path) -> PathBuf {
    if root.is_dir() {
        return root.to_path_buf();
    }
    if !root.exists() && root.to_string_lossy().contains(crate::SCRATCH_MARK) {
        if std::fs::create_dir_all(root).is_ok() && root.is_dir() {
            return root.to_path_buf();
        }
        return std::env::temp_dir();
    }
    root.to_path_buf()
}

fn spawn_bash(
    root: &Path,
    shell: &crate::lyra::prompt::ShellConfig,
    command: &str,
    timeout_secs: u64,
    session: &str,
    detach: bool,
) -> Result<BashRun, String> {
    use crate::lyra::prompt::ShellKind;
    let effective_root = ensure_usable_work_dir(root);
    let timeout_secs = timeout_secs.clamp(1, 600);
    let mut command = command.to_owned();
    let sections = if shell.kind == ShellKind::PowerShell && ctf_reflexive_enabled() {
        crate::lyra::turn::ctf::powershell::Capture::prepare(&mut command, detach).map(Arc::new)
    } else { None };
    let command = apply_powershell_utf8(command, shell);
    let mut process = match shell.kind {
        ShellKind::PowerShell => {
            let mut p = tokio::process::Command::new(&shell.program);
            p.arg("-c").arg(&command);
            p
        }
        ShellKind::Bash => {
            let mut p = tokio::process::Command::new(&shell.program);
            p.arg("-c").arg(&command);
            p
        }
    };
    process
        .current_dir(&effective_root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null())
        // future 被 drop 时至少强杀直接子进程并交由运行时回收；整棵树由 PidGuard 兜底。
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // 独立进程组：超时/取消时整组 SIGKILL，孙进程一并清理（kill_process_tree 依赖此约定）。
        process.process_group(0);
    }
    #[cfg(windows)]
    {
        // 避免 Windows 下弹出控制台窗口
        process.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = process
        .spawn()
        .map_err(|e| format!("启动 shell 失败：{e}"))?;
    let started_at = crate::lyra::history::now_ms();
    let guard = PidGuard(child.id());
    let output_changed = Arc::new(tokio::sync::Notify::new());
    let (output_stdout, read_out) = capture_bash_pipe_notifying(child.stdout.take(), output_changed.clone());
    let (output_stderr, read_err) = capture_bash_pipe_notifying(child.stderr.take(), output_changed.clone());
    Ok(BashRun {
        actual_root: effective_root,
        adaptive_identity: None,
        ready: None,
        sections,
        child,
        guard,
        stdout: output_stdout,
        stderr: output_stderr,
        read_out,
        read_err,
        output_changed,
        started_at,
        timeout_secs,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs),
        session: session.to_string(),
    })
}

enum BashDone {
    Finished {
        readiness_requested: bool,
        sections: Option<Value>,
        text: String,
        code: i32,
        started_at: u64,
        ended_at: u64,
    },
    Background {
        id: u64,
        text: String,
    },
    // The model's new tool call did not launch another child. The original
    // registry entry alone owns any later terminal receipt.
    AlreadyRunning { id: u64, text: String },
}

/// Transfer ownership to a worker that awaits native child exit, a single
/// absolute deadline, and explicit stop. Output edges are coalesced; a silent
/// command never generates progress events or reaps from a sampling loop.
fn detach_bash(mut run: BashRun, cancelled: Option<Arc<AtomicBool>>, waitable: bool) -> u64 {
    let id = next_bash_job_id();
    let job = Arc::new(BackgroundJob {
        session: run.session.clone(),
        deadline: run.deadline,
        waitable: AtomicBool::new(waitable),
        state: std::sync::Mutex::new(BackgroundState {
            ready: run.ready.take().map(BackgroundReady::Watching),
            adaptive_identity: run.adaptive_identity.take(),
            finalizing: false, terminal: false, exit: BackgroundExit::Unknown, stop: None, result: None, reported: String::new(),
        }),
        output: std::sync::Mutex::new(Some(BackgroundOutput {
            stdout: run.stdout.clone(),
            stderr: run.stderr.clone(),
            sections: run.sections.clone(),
        })),
        changed: tokio::sync::Notify::new(),
        stop_requested: tokio::sync::Notify::new(),
        activity: bash_activity(&run.session),
    });
    {
        let mut jobs = bash_jobs().lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        jobs.retain(|_, job| now < job.deadline + BASH_JOB_KEEP || !job.state.lock().unwrap().terminal);
        jobs.insert(id, job.clone());
    }
    let worker = BackgroundWorker(job.clone());
    job.notify();
    tokio::spawn(async move {
        let job = &worker.0;
        let deadline = tokio::time::Instant::from_std(run.deadline);
        let cancel = async {
            if let Some(flag) = &cancelled { crate::lyra::provider::wait_cancelled(flag).await; }
            else { std::future::pending::<()>().await; }
        };
        tokio::pin!(cancel);
        let mut dirty = job.state.lock().unwrap().ready.is_some();
        let mut next_output = tokio::time::Instant::now();
        let wait = loop {
            tokio::select! {
                // Prefer an actual exit if the child and deadline are ready
                // together. Once reaped, there is no stray watchdog by PID.
                biased;
                result = run.child.wait() => break Wait::Exited(result),
                _ = job.stop_requested.notified() => break Wait::Cancelled,
                _ = &mut cancel => break Wait::Cancelled,
                _ = tokio::time::sleep_until(deadline) => break Wait::TimedOut,
                _ = tokio::time::sleep_until(next_output), if dirty => {
                    dirty = false;
                    next_output = tokio::time::Instant::now() + std::time::Duration::from_millis(250);
                    if job.waitable.load(Ordering::SeqCst) || job.state.lock().unwrap().ready.is_some() {
                        job.check_ready();
                        // Continue UI progress while this job has a readiness
                        // obligation, or awaits its genuine terminal result.
                        job.notify();
                    }
                }
                _ = run.output_changed.notified(), if !dirty => { dirty = true; }
            }
        };
        let manual = {
            let mut state = job.state.lock().unwrap();
            state.finalizing = true;
            state.stop == Some(true)
        };
        let mut exit = BackgroundExit::Unknown;
        let mut result = run.finish_observed(wait, &mut None, &mut exit).await;
        // Retain the final result, not a second copy of the raw pipe buffers.
        *job.output.lock().unwrap() = None;
        if exit == BackgroundExit::Unknown {
            result = Err("后台命令未确认进程退出，请先核实执行状态，不要自行重启。".into());
        } else if manual && exit == BackgroundExit::Cancelled {
            result = result.map_err(|error| format!("{error}\n该任务由用户主动停止，不要自行重启。"));
        }
        {
            let mut state = job.state.lock().unwrap();
            // A job that ended before the main controller consumed readiness
            // is no longer a usable live service. Ordinary jobs return their
            // normal terminal result; an explicitly watched detached job gets
            // one failure notification, without consuming its manual receipt.
            if state.ready.is_some() {
                state.ready = if job.waitable.load(Ordering::SeqCst) { None } else {
                    let reason = match &result {
                        Ok((_, code, ..)) => format!("命令在交付就绪通知前已退出（exit={code}），不能按仍在运行继续"),
                        Err(_) => match exit {
                            BackgroundExit::TimedOut => "命令在交付就绪通知前已超时".into(),
                            BackgroundExit::Cancelled => "命令在交付就绪通知前已取消".into(),
                            _ => "未确认就绪或退出状态".into(),
                        },
                    };
                    Some(BackgroundReady::Failed(reason))
                };
            }
            state.result = Some(result);
            state.exit = exit;
            state.terminal = true;
            state.adaptive_identity = None;
        }
        job.notify();
    });
    id
}

pub(in crate::lyra) fn next_bash_job_id() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::SeqCst)
}

#[cfg(test)]
pub(super) fn gated_test_job(cwd: &Path, session: &str) -> u64 {
    let shell = crate::lyra::prompt::detect_shell();
    let command = match shell.kind {
        crate::lyra::prompt::ShellKind::Bash => "while [ ! -f release ]; do sleep 0.05; done; echo job-verified",
        crate::lyra::prompt::ShellKind::PowerShell => "while (!(Test-Path release)) { Start-Sleep -Milliseconds 50 }; Write-Output job-verified",
    };
    detach_bash(spawn_bash(cwd, &shell, command, 20, session, false).unwrap(), None, true)
}

tokio::task_local! {
    // Only CTF captures PowerShell steps and attaches source to diagnostics.
    pub(crate) static CTF_REFLEXIVE_SLICE: ();
}

fn ctf_reflexive_enabled() -> bool {
    CTF_REFLEXIVE_SLICE.try_with(|_| ()).is_ok()
}

async fn bash_or_background(
    root: &Path,
    shell: &crate::lyra::prompt::ShellConfig,
    command: &str,
    timeout_secs: u64,
    session: &str,
    cancelled: Option<&Arc<AtomicBool>>,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
    detach: bool,
    ready: Option<ready::Watch>,
) -> Result<BashDone, String> {
    let effective_root = ensure_usable_work_dir(root);
    let identity = AdaptiveBashIdentity::new(&effective_root, shell, command);
    if let Some(id) = identity.as_ref().and_then(|key| pending_adaptive_duplicate(session, key)) {
        return Ok(BashDone::AlreadyRunning {
            id,
            text: format!("同一会话、工作目录和命令已有尚未交回的后台任务 job_id={id}；本次未执行，没有创建新任务。原任务终态会按原约定交付。不要重启或把它当作成功；继续不依赖它的独立工作，没有其他工作时让运行时等待真实结果。"),
        });
    }
    let mut run = spawn_bash(&effective_root, shell, command, timeout_secs, session, detach)?;
    let watching = ready.is_some();
    run.ready = ready;
    // Check the directory actually passed to spawn again. If the selected root
    // changed or its identity became unknown, do not opt into early handoff.
    run.adaptive_identity = identity.filter(|key|
        !detach && bash_directory_identity(&run.actual_root) == Some(key.directory));
    let hard = run.deadline.saturating_duration_since(std::time::Instant::now());
    let dependent = !detach && super::turn::bash_dependency::await_exit();
    // A dependent needs the actual child exit and drained pipes. Independent calls
    // remain in FuturesUnordered; do not extend the user's timeout or poll the model.
    let yield_at = if dependent { hard } else { hard.min(std::time::Duration::from_secs(BASH_YIELD_SECS)) };
    let wait = run.wait_until(yield_at, hard, dependent, cancelled, progress).await;
    match wait {
        Wait::Yielded | Wait::PeerYielded | Wait::ReadyYielded(_) => {
            let peer=matches!(wait,Wait::PeerYielded);
            let early = match wait {
                Wait::ReadyYielded(matched) => Some(matched),
                _ => None,
            };
            // The historic 10s, steering and detach paths keep their old
            // semantics. Only a genuine adaptive handoff publishes this key.
            if !peer { run.adaptive_identity = None; }
            let timeout_secs = run.timeout_secs;
            let tail = if detach && !watching { run.progress_tail().1 } else { String::new() };
            let id = detach_bash(run, cancelled.cloned(), !detach);
            let reason = if early.is_some() { "指定就绪条件已命中，命令尚未退出".into() }
                else if dependent { "收到新要求；前置命令尚未结束".into() }
                else if peer { "独立同批工具已取得结果，此命令尚未结束，提前让出前台窗口".into() }
                else { format!("命令超过 {BASH_YIELD_SECS}s 仍未结束") };
            let mut text = format!(
                "{reason}，已转到后台：job_id={id}。{}后台仍受 timeout={timeout_secs}s 限制，到点强杀，会话被取消时同样被杀。",
                if detach && watching && early.is_none() {
                    "这是 detach 长驻任务；只等待约定的一次就绪通知（或未交付就已退出），不会等待之后的退出。"
                } else if detach {
                    "这是 detach 的长驻任务，本轮不会等它，也不会自动交付终态。"
                } else {
                    "这是后台命令，不是分身，不要为它调用 wait_agent 或轮询 bash_poll。只推进不依赖命令成功或共享资源的独立工作；不得把当前输出当作已完成，不要重启同一命令。若只差命令结果，简述进度且不调用工具，运行时会静默等待并在本任务内交付。"
                }
            );
            if let Some(matched) = early {
                text.push_str("\n");
                text.push_str(&matched.text());
            } else if !tail.trim().is_empty() {
                text.push_str("\n--- 已有输出尾部 ---\n");
                text.push_str(&tail);
            }
            Ok(BashDone::Background { id, text })
        }
        wait => {
            let mut sections = None;
            let (text, code, started_at, ended_at) = run.finish_recorded(wait, &mut sections).await?;
            // No early notification was delivered; the real exit supersedes
            // any observed marker. Keep it separate from raw command output.
            Ok(BashDone::Finished { readiness_requested: watching, text, code, started_at, ended_at, sections })
        }
    }
}

enum BashPoll {
    Running(String),
    Ready(String),
    Finished(BashResult),
}

fn consume_bash(session: &str, id: u64, automatic: bool) -> Option<BashResult> {
    let mut jobs = bash_jobs().lock().unwrap();
    let job = jobs.get(&id)?;
    if job.session != session || (automatic && !job.waitable.load(Ordering::SeqCst)) { return None; }
    let result = job.state.lock().unwrap().result.take()?;
    let job = jobs.remove(&id).expect("job just looked up");
    job.notify();
    Some(result)
}

async fn poll_bash(session: &str, id: u64, wait_secs: u64, cancelled: Option<&Arc<AtomicBool>>) -> Result<BashPoll, String> {
    let job = {
        let jobs = bash_jobs().lock().unwrap();
        match jobs.get(&id) {
            Some(job) if job.session == session => job.clone(),
            Some(_) => return Err(format!("后台任务 {id} 不属于本会话")),
            None => return Err(format!("没有后台任务 {id}：可能已结束并被清理，或不属于本会话")),
        }
    };
    let end = tokio::time::Instant::now() + std::time::Duration::from_secs(wait_secs.min(600));
    loop {
        let changed = job.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let (terminal, stopping) = {
            let state = job.state.lock().unwrap();
            (state.terminal, state.stop.is_some())
        };
        if terminal {
            return consume_bash(session, id, false).map(BashPoll::Finished)
                .ok_or_else(|| format!("没有后台任务 {id}：结果已被取走"));
        }
        if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) { job.request_stop(false); }
        // Old wait=0 stays an instant peek for a running job. Explicit stop
        // used to synchronously kill and drain: allow its bounded finalization.
        if !stopping && (wait_secs == 0 || tokio::time::Instant::now() >= end) { break; }
        if stopping {
            changed.await;
        } else {
            tokio::select! {
                _ = &mut changed => {},
                _ = tokio::time::sleep_until(end) => {},
                _ = async {
                    if let Some(flag) = cancelled { crate::lyra::provider::wait_cancelled(flag).await; }
                    else { std::future::pending::<()>().await; }
                } => { job.request_stop(false); }
            }
        }
    }
    let (tail, matched, waiting_for_ready) = job.poll_snapshot();
    let notice = if job.waitable.load(Ordering::SeqCst) { "结果会自动交回，无需再 poll 或调用 wait_agent。" }
        else if waiting_for_ready { "仅等待声明的就绪通知或未交付就退出，不等待之后的退出。" }
        else { "这是 detach 的长驻任务，不会自动等待或交付。" };
    let mut text = format!("后台任务 {id} 仍在运行。{notice}");
    if let Some(matched) = matched {
        text.push_str("\n");
        text.push_str(&matched.text());
        if !tail.trim().is_empty() { text.push_str("\n--- 输出尾部 ---\n"); text.push_str(&tail); }
        job.notify();
        Ok(BashPoll::Ready(text))
    } else {
        if !tail.trim().is_empty() { text.push_str("\n--- 输出尾部 ---\n"); text.push_str(&tail); }
        Ok(BashPoll::Running(text))
    }
}

fn session_bash_job(session: &str, id: u64, stop: bool) -> Result<Arc<BackgroundJob>, String> {
    let jobs = bash_jobs().lock().unwrap();
    let job = jobs.get(&id).ok_or_else(|| format!("后台任务 {id} 已清理或不存在，无法确认状态"))?;
    if job.session != session { return Err(format!("后台任务 {id} 不属于本会话")); }
    if stop { job.request_stop(true); }
    Ok(job.clone())
}

/// One UI subscription per visible job. Never take the model's result, alter
/// detach semantics, or wait for the next model request to update the panel.
pub(crate) async fn watch_bash_job(session: &str, id: u64) -> Result<BackgroundExit, String> {
    let job = session_bash_job(session, id, false)?;
    Ok(wait_bash_terminal(&job).await)
}

pub(crate) async fn cancel_bash_job(session: &str, id: u64) -> Result<BackgroundExit, String> {
    let job = session_bash_job(session, id, true)?;
    match wait_bash_terminal(&job).await {
        BackgroundExit::Unknown => Err(format!("后台任务 {id} 未确认进程退出，请检查执行状态")),
        exit => Ok(exit),
    }
}

async fn wait_bash_terminal(job: &BackgroundJob) -> BackgroundExit {
    loop {
        let changed = job.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        {
            let state = job.state.lock().unwrap();
            if state.terminal { return state.exit; }
        }
        changed.await;
    }
}

// The previous turn can be dropped without awaiting its worker. Do not start
// new work on that workspace before the already-requested cleanup completes.
pub(super) async fn await_stopped_bash(session: &str) {
    let stopped: Vec<_> = bash_jobs().lock().unwrap().values()
        .filter(|job| job.session == session && !job.waitable.load(Ordering::SeqCst) && job.state.lock().unwrap().stop.is_some())
        .cloned().collect();
    for job in stopped { wait_bash_terminal(&job).await; }
}

/// 停止/错误/强杀取消所属命令；禁止在后续任务里自动交付旧结果。
pub fn cancel_bash(session: &str) {
    let jobs = bash_jobs().lock().unwrap();
    for job in jobs.values().filter(|job| job.session == session) {
        job.waitable.store(false, Ordering::SeqCst);
        job.request_stop(false);
        job.state.lock().unwrap().ready = None;
        job.notify();
    }
}

pub fn pending_bash_all(session: &str) -> Vec<u64> {
    let jobs = bash_jobs().lock().unwrap();
    let mut ids: Vec<u64> = jobs.iter()
        .filter(|(_, job)| job.session == session && (job.waitable.load(Ordering::SeqCst) || job.state.lock().unwrap().ready.is_some()))
        .map(|(id, _)| *id).collect();
    ids.sort_unstable();
    ids
}

/// A detached command is not awaited for ordinary delivery, but remains an
/// unsettled workspace effect until the worker records true terminal state.
pub(crate) fn unsettled_detached_bash(session:&str)->bool{
    let jobs = bash_jobs().lock().unwrap();
    jobs.values().filter(|j|j.session==session&&!j.waitable.load(Ordering::SeqCst))
        .any(|j|!j.state.lock().unwrap().terminal)
}

pub fn pending_bash(session: &str) -> Option<u64> {
    pending_bash_all(session).first().copied()
}

/// Progress is a bounded UI snapshot, never a model receipt or terminal proof.
/// Only report changed text, and only for this session's awaited jobs.
pub(super) fn take_bash_progress(session: &str) -> Vec<(u64, String)> {
    let jobs = bash_jobs().lock().unwrap();
    let mut output = Vec::new();
    for (id, job) in jobs.iter().filter(|(_, job)| job.session == session) {
        let mut state = job.state.lock().unwrap();
        if state.finalizing || (!job.waitable.load(Ordering::SeqCst) && state.ready.is_none()) { continue; }
        let tail = job.tail();
        if !tail.trim().is_empty() && tail != state.reported {
            state.reported = tail.clone();
            output.push((*id, tail));
        }
    }
    output.sort_unstable_by_key(|(id, _)| *id);
    output
}

/// Test helper: use the same state/output events as the real turn.
#[cfg(test)]
pub async fn await_pending_bash(
    session: &str,
    cancelled: Option<&Arc<AtomicBool>>,
    interrupted: Option<&(dyn Fn() -> bool + Send + Sync)>,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> Option<String> {
    let signal = bash_activity(session);
    loop {
        let changed = signal.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) || interrupted.is_some_and(|check| check()) { return None; }
        if let Some(text) = take_finished_bash(session).await { return Some(text); }
        let ready = take_bash_ready(session);
        if !ready.is_empty() {
            return Some(ready.into_iter().map(|(id,text)| format!("job_id={id}；{text}")).collect::<Vec<_>>().join("\n"));
        }
        pending_bash(session)?;
        if let Some(progress) = progress { for (_, text) in take_bash_progress(session) { progress(text); } }
        tokio::select! {
            _ = changed => {},
            _ = async {
                while !cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) && !interrupted.is_some_and(|check| check()) {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            } => return None,
        }
    }
}

/// Only the explicitly declared readiness outcome can wake inference before
/// a genuine exit. The main turn drains these once, independently of UI logs.
pub(super) fn take_bash_ready(session: &str) -> Vec<(u64, String)> {
    let jobs = bash_jobs().lock().unwrap();
    let mut out = Vec::new();
    for (&id, job) in jobs.iter().filter(|(_, job)| job.session == session) {
        let mut state = job.state.lock().unwrap();
        if state.stop.is_some() || (state.finalizing && !state.terminal) { continue; }
        let text = match state.ready.as_ref() {
            Some(BackgroundReady::Matched(matched)) if !state.terminal => matched.text(),
            Some(BackgroundReady::Failed(reason)) => format!("未交付可用于后续操作的就绪通知：{reason}"),
            _ => continue,
        };
        state.ready = None;
        out.push((id, text));
    }
    out.sort_unstable_by_key(|(id, _)| *id);
    out
}

fn format_bash_delivery(id: u64, others: usize, body: String) -> String {
    let note = if others == 0 { String::new() }
        else { format!("（另有 {others} 个后台任务尚待约定结果）") };
    format!("[后台任务 {id} 已完成] {body}{note}")
}

/// Consume a real finalized result, in launch order among ready jobs. Never
/// wait behind a still-running earlier job, including a job being stopped.
pub async fn take_finished_bash(session: &str) -> Option<String> {
    let ids = pending_bash_all(session);
    for id in &ids {
        if let Some(result) = consume_bash(session, *id, true) {
            return Some(match result {
                Ok((text, code, ..)) => format_bash_delivery(*id, ids.len().saturating_sub(1), format!("exit={code}\n{text}")),
                Err(error) => format!("[后台任务 {id} 未能取回结果] {error}"),
            });
        }
    }
    None
}

pub async fn take_finished_bash_all(session: &str) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(text) = take_finished_bash(session).await { out.push(text); }
    out
}

/// 编译/单测/脚本失败自反射切片（仅 CTF 调度器开启）：从非零退出的命令输出中提取指向当前工作目录内真实源码文件的报错坐标
///（最多 3 处不同区间，每处上下各 12 行带行号原文，总上限 6 KiB），使模型拿到报错的当轮即可直接 edit，免去额外的 read 往返。
fn line_has_diagnostic_anchor(clean_line: &str) -> bool {
    let lower = clean_line.to_ascii_lowercase();
    const ANCHORS: &[&str] = &[
        "error",
        "fail",
        "panic",
        "fatal",
        "exception",
        "undefined",
        "unresolved",
        "cannot ",
        "can't ",
        "invalid ",
        "mismatch",
        "syntax",
        "conflict",
        "patch does not apply",
        "build failed",
        "--- fail",
        "# [",
    ];
    ANCHORS.iter().any(|a| lower.contains(a))
}

pub(crate) fn append_reflexive_error_slices(root: &Path, text: &mut String) {
    const MAX_SITES: usize = 3;
    const CONTEXT_RADIUS: usize = 12;
    const MAX_TOTAL_BYTES: usize = 6 * 1024;
    const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

    static ANSI_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap()
    });
    static RUST_LOC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"-->\s+([^\r\n:]+):(\d+)(?::\d+)?").unwrap()
    });
    static PY_LOC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"File "([^"\r\n]+)", line (\d+)"#).unwrap()
    });
    static GENERIC_LINE_LOC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?:^|[\s(\[])([A-Za-z0-9_./\\-]+\.(?:rs|ts|tsx|js|mjs|cjs|jsx|py|go|c|cc|cpp|h|hpp|java|kt|toml|json|vue|svelte))[:(](\d+)(?:[:,](\d+)\)?($|[:\s\])].*)|(.*))$",
        )
        .unwrap()
    });

    let Ok(canon_root) = dunce::canonicalize(root) else {
        return;
    };
    let clean_full = ANSI_RE.replace_all(text, "");
    let mut raw_hits: Vec<(String, usize)> = Vec::new();
    for cap in RUST_LOC.captures_iter(&clean_full) {
        if let (Some(p), Some(l)) = (cap.get(1), cap.get(2)) {
            if let Ok(line) = l.as_str().parse::<usize>() {
                raw_hits.push((p.as_str().trim().to_string(), line));
            }
        }
    }
    for cap in PY_LOC.captures_iter(&clean_full) {
        if let (Some(p), Some(l)) = (cap.get(1), cap.get(2)) {
            if let Ok(line) = l.as_str().parse::<usize>() {
                raw_hits.push((p.as_str().trim().to_string(), line));
            }
        }
    }

    // 逐行过滤通用 `path.ext:line`：严禁将复合命令（如 `rg -n foo; cmd_exit_1`）中的正常搜索命中行误判为报错坐标。
    let raw_lines: Vec<&str> = text.lines().collect();
    let clean_lines: Vec<String> = raw_lines
        .iter()
        .map(|l| ANSI_RE.replace_all(l, "").into_owned())
        .collect();
    // 预标记 `rg -n` / `grep -n` / `Select-String` 搜索代码回显行：
    // - 含反转色高亮 `\x1b[7m`
    // - `path:line:\t...`（Tab 缩进代码行）
    // - 无列号且冒号后紧跟非空白字符（0 缩进顶格代码行，如 `path.go:19:func (...) error {`）或多空格缩进（`path.rs:42:    return Err(...)`）
    // 真实无列号编译器 / `go test` / `git` 诊断在 `path:line` 后要么结束/接括号，要么固定为单空格 `": message"`。
    let mut parsed_lines: Vec<Option<(String, usize, bool)>> = Vec::with_capacity(clean_lines.len());
    let mut is_grep_dump: Vec<bool> = vec![false; clean_lines.len()];
    for (idx, clean_line) in clean_lines.iter().enumerate() {
        if raw_lines[idx].contains("\x1b[7m") {
            is_grep_dump[idx] = true;
            parsed_lines.push(None);
            continue;
        }
        let Some(cap) = GENERIC_LINE_LOC.captures(clean_line) else {
            parsed_lines.push(None);
            continue;
        };
        let (Some(p), Some(l)) = (cap.get(1), cap.get(2)) else {
            parsed_lines.push(None);
            continue;
        };
        let Ok(line) = l.as_str().parse::<usize>() else {
            parsed_lines.push(None);
            continue;
        };
        let has_col = cap.get(3).is_some();
        let tail = cap
            .get(4)
            .or_else(|| cap.get(5))
            .map(|m| m.as_str())
            .unwrap_or("");
        let grep_code_line = tail.starts_with(":\t")
            || (!has_col
                && tail.starts_with(':')
                && tail != ":"
                && (!tail.starts_with(": ") || tail.starts_with(":  ")));
        if grep_code_line {
            is_grep_dump[idx] = true;
            parsed_lines.push(None);
            continue;
        }
        parsed_lines.push(Some((p.as_str().trim().to_string(), line, has_col)));
    }
    for (idx, entry) in parsed_lines.into_iter().enumerate() {
        let Some((path_str, line, has_col)) = entry else {
            continue;
        };
        let context_start = idx.saturating_sub(3);
        let near_diag = (context_start..=idx)
            .any(|k| !is_grep_dump[k] && line_has_diagnostic_anchor(&clean_lines[k]));
        if has_col || near_diag {
            raw_hits.push((path_str, line));
        }
    }
    if raw_hits.is_empty() {
        return;
    }

    let mut seen_windows: Vec<(PathBuf, usize)> = Vec::new();
    let mut block = String::new();
    for (raw_path, line) in raw_hits {
        if seen_windows.len() >= MAX_SITES || line == 0 {
            break;
        }
        let norm_path = if cfg!(windows) {
            raw_path
        } else {
            raw_path.replace('\\', "/")
        };
        let candidate = Path::new(&norm_path);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            canon_root.join(candidate)
        };
        let Ok(canon_file) = dunce::canonicalize(&joined) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon_file) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        if seen_windows.iter().any(|(p, prev_line)| {
            *p == canon_file && prev_line.abs_diff(line) <= CONTEXT_RADIUS
        }) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&canon_file) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(source) = String::from_utf8(bytes) else {
            continue;
        };
        let lines: Vec<&str> = source.split('\n').collect();
        if line > lines.len() {
            continue;
        }
        let start = line.saturating_sub(CONTEXT_RADIUS).max(1);
        let end = (line + CONTEXT_RADIUS).min(lines.len());
        let rel = canon_file
            .strip_prefix(&canon_root)
            .unwrap_or(&canon_file)
            .to_string_lossy()
            .replace('\\', "/");
        let mut snippet = format!("\n--- {rel}:{start}-{end} (error near line {line}) ---\n");
        for (idx, content_line) in lines[(start - 1)..end].iter().enumerate() {
            snippet.push_str(&format!("{}|{}\n", start + idx, content_line.trim_end_matches('\r')));
        }
        if block.len() + snippet.len() > MAX_TOTAL_BYTES {
            break;
        }
        seen_windows.push((canon_file, line));
        block.push_str(&snippet);
    }
    if !block.is_empty() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("\n[自反射源码切片（报错位置自动预读，可直接据此 edit，无需重复 read）]");
        text.push_str(&block);
    }
}

/// 超时错误：附带已产生的部分输出，便于模型判断现场。
fn timeout_message(timeout_secs: u64, stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(stdout));
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(stderr));
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("命令超过 {timeout_secs}s 未结束，已终止"));
    text
}

/// 取消错误：附带已产生的部分输出，便于模型判断现场（与超时一致）。
fn cancel_message(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(stdout));
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(stderr));
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("命令已被取消，已终止");
    text
}

/// session_id is the independent main/child agent owner; other tools use the
/// archive-path owner (experience finish matching) unless they opt out.
pub async fn execute(
    root: &Path,
    name: &str,
    args: &Value,
    shell: Option<&crate::lyra::prompt::ShellConfig>,
    archive_dir: Option<&Path>,
    call_id: &str,
    cancelled: Option<&Arc<AtomicBool>>,
    session_id: &str,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> ToolOutcome {
    let owner = archive_dir.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    let mut outcome = execute_inner(root, name, args, shell, cancelled, &owner, session_id, progress).await;
    if name != "bash"
        || !super::turn::bash_dependency::terminal_contract()
        || !outcome.details.as_ref().is_some_and(|d| d["exitCode"].is_i64())
    {
        return govern(outcome, name, call_id, archive_dir);
    }

    // This special case exists only for a held, authorized native terminal
    // contract. Keep the real bounded tool output private until the normal
    // preview/archiving operation has succeeded. Never reopen a path supplied
    // by the model or test a synthetic elision notice as stdout.
    let governed = govern(ToolOutcome {
        content: outcome.content.clone(),
        details: outcome.details.clone(),
        is_error: outcome.is_error,
    }, name, call_id, archive_dir);
    let archive_failed = governed.details.as_ref().is_some_and(|d|
        d["originalBytes"].as_u64().is_some_and(|n| n > TOOL_OUTPUT_CONTEXT_MAX_BYTES as u64)
            && d["archivedToolOutput"].is_null());
    if archive_failed {
        // Other tools retain their original governance. Here the original
        // bounded result is the only surviving evidence; do not elide it or
        // pretend that the command failed. The model receives the real result,
        // but cannot shortcut based on an unpreserved source.
        if let Some(details) = outcome.details.as_mut() {
            details["terminalContractUnavailable"] = json!("archive_failed");
            details["originalBytes"] = governed.details.as_ref().unwrap()["originalBytes"].clone();
        }
        return outcome;
    }
    let trustworthy = !outcome.is_error
        && outcome.details.as_ref().is_some_and(|d|
            d["exitCode"].as_i64() == Some(0) && d["terminalContractUnavailable"].is_null());
    if trustworthy {
        super::turn::bash_dependency::record_terminal_proof(outcome);
    }
    governed
}

/// 检索范围独立于会话 cwd；绝对文件路径须属于显式指定的项目，不能串到另一仓库。
pub(crate) async fn local_polaris(cwd: &Path, args: &Value) -> Result<(PathBuf, String), String> {
    if !args.is_object() { return Err("polaris 参数必须是对象".into()); }
    let target = match args.get("root") {
        None => cwd.to_path_buf(),
        Some(Value::String(path)) if !path.trim().is_empty() => cwd.join(path.trim()),
        _ => return Err("polaris.root 必须是非空目录路径".into()),
    };
    let root = dunce::canonicalize(&target).map_err(|e| format!("无法访问检索目录 {}：{e}", target.display()))?;
    if !root.is_dir() { return Err("polaris.root 不是目录".into()); }
    let mut args = args.clone();
    if let Some(keyword) = args["keywords"].as_str() { args["keywords"] = json!([keyword]); }
    if let Some(files) = args["files"].as_array_mut() {
        for file in files {
            let path = file.as_str().ok_or("polaris.files 必须是路径数组")?;
            let resolved = root.join(path);
            let resolved = dunce::canonicalize(&resolved).map_err(|e| format!("无法访问检索文件 {path}：{e}"))?;
            let relative = resolved.strip_prefix(&root).map_err(|_| format!("检索文件不属于 {}，请明确指定正确的 root", root.display()))?;
            *file = json!(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    args["_fullBodies"] = json!(true);
    args["_structured"] = json!(true);
    let code_root = root.clone();
    let cwd = cwd.to_path_buf();
    let text = tokio::task::spawn_blocking(move || {
        if args["_catalog"] == true {
            // Only include the calling worktree, never discover arbitrary sibling repositories.
            let cwd = dunce::canonicalize(cwd).ok();
            let nested = cwd.as_deref().into_iter().flat_map(Path::ancestors)
                .take_while(|p| p.starts_with(&code_root) && *p != code_root)
                .find(|p| p.join(".git").exists());
            crate::nova_tools_native::context::polaris_catalog(&code_root, &args, nested)
        } else {
            crate::nova_tools_native::context::polaris(&code_root, args)
        }
    }).await
        .map_err(|e| format!("polaris 执行失败：{e}"))??;
    Ok((root, text))
}

const VISUAL_TOOL_BASE_TIMEOUT_SECS: u64 = 60;
const VISUAL_TOOL_MAX_TIMEOUT_SECS: u64 = 120;

/// Compute hard timeout for a browser/desktop tool call, accounting for explicit `wait` steps.
pub(crate) fn visual_tool_timeout(args: &Value) -> std::time::Duration {
    let extra_ms: u64 = args
        .get("steps")
        .or_else(|| args.get("actions"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let kind = item.get("op").or_else(|| item.get("action")).and_then(Value::as_str);
                    (kind == Some("wait")).then(|| item.get("ms").and_then(Value::as_u64).unwrap_or(0))
                })
                .sum()
        })
        .unwrap_or(0);
    let secs = VISUAL_TOOL_BASE_TIMEOUT_SECS
        .saturating_add(extra_ms.div_ceil(1000))
        .min(VISUAL_TOOL_MAX_TIMEOUT_SECS);
    std::time::Duration::from_secs(secs)
}

/// RAII guard: sets `call_cancel = true` if the visual tool future times out, is cancelled,
/// or is dropped early — preventing background mouse/keyboard threads from executing ghost inputs
/// after the timeout returns and the physical desktop lock is released.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// High-risk irreversible visual action metadata used for layered confirmation (UI / MCP).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HighRiskAction {
    pub tool: String,
    pub reason: String,
    pub summary: String,
    pub confirm_token: String,
}

fn stable_confirm_token(tool: &str, args: &Value) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in tool.as_bytes().iter().chain(b":").chain(args.to_string().as_bytes()) {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("hr-{hash:016x}")
}

fn contains_high_risk_cue(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    const PATTERNS: &[(&str, &str)] = &[
        ("确认支付", "支付/资金操作"),
        ("立即支付", "支付/资金操作"),
        ("提交订单", "支付/下单操作"),
        ("确认付款", "支付/资金操作"),
        ("确认转账", "转账/资金操作"),
        ("发起转账", "转账/资金操作"),
        ("立即转账", "转账/资金操作"),
        ("确认提现", "提现/资金操作"),
        ("confirm payment", "支付/资金操作"),
        ("pay now", "支付/资金操作"),
        ("place order", "支付/下单操作"),
        ("wire transfer", "转账/资金操作"),
        ("send money", "转账/资金操作"),
        ("永久删除", "不可逆删除操作"),
        ("彻底删除", "不可逆删除操作"),
        ("删除账号", "不可逆账号操作"),
        ("注销账号", "不可逆账号操作"),
        ("删除仓库", "不可逆删除操作"),
        ("delete account", "不可逆账号操作"),
        ("delete repository", "不可逆删除操作"),
        ("permanently delete", "不可逆删除操作"),
        ("drop database", "不可逆删除操作"),
        ("确认发送", "对外不可逆发送操作"),
        ("立即发布", "对外公开发布操作"),
        ("公开发布", "对外公开发布操作"),
        ("publish now", "对外公开发布操作"),
        ("send email", "对外不可逆发送操作"),
    ];
    for (needle, reason) in PATTERNS {
        if lower.contains(needle) {
            return Some(*reason);
        }
    }
    None
}

/// Inspect a visual tool call (or recipe replay) for explicit `confirm: true` or irreversible
/// destructive/financial actions. Normal clicks/typing/scrolling without high-risk cues return `None`.
pub(crate) fn detect_high_risk_action(name: &str, args: &Value) -> Option<HighRiskAction> {
    detect_high_risk_action_in_dir(name, args, &crate::tool_experience::dir())
}

pub(crate) fn detect_high_risk_action_in_dir(
    name: &str,
    args: &Value,
    exp_dir: &Path,
) -> Option<HighRiskAction> {
    let mut token_args = args.clone();
    if let Some(obj) = token_args.as_object_mut() {
        obj.remove("_hostApprovedConfirmed");
    }

    if matches!(name, "browser_experience" | "jianlai_experience")
        && args.get("action").and_then(Value::as_str) == Some("replay")
    {
        let route_id = args.get("routeId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?;
        let from_step = args.get("fromStep").and_then(Value::as_u64).unwrap_or(0) as usize;
        let raw_steps = crate::tool_experience::load_recipe(exp_dir, route_id).ok()?;
        if from_step >= raw_steps.len() {
            return None;
        }
        let mut params = std::collections::HashMap::new();
        if let Some(map) = args.get("params").and_then(Value::as_object) {
            for (k, v) in map {
                let s = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    other => other.to_string(),
                };
                params.insert(k.clone(), s);
            }
        }
        let resolved = crate::tool_experience::resolve_recipe_params(&raw_steps, &params)
            .unwrap_or(raw_steps);
        for (idx, step) in resolved.iter().enumerate().skip(from_step) {
            if step.confirm {
                let step_desc = step
                    .locator
                    .name
                    .as_deref()
                    .unwrap_or(step.op.as_str());
                let reason = format!("配方 {route_id} 第 {} 步标记为 confirm=true（{step_desc}）", idx + 1);
                return Some(HighRiskAction {
                    tool: name.to_string(),
                    reason: reason.clone(),
                    summary: format!("{name}: {reason}"),
                    confirm_token: stable_confirm_token(name, &token_args),
                });
            }
            if let Some(lname) = step.locator.name.as_deref() {
                if let Some(cue) = contains_high_risk_cue(lname) {
                    let reason = format!("配方 {route_id} 第 {} 步触发高风险语义（{cue}：{lname}）", idx + 1);
                    return Some(HighRiskAction {
                        tool: name.to_string(),
                        reason: reason.clone(),
                        summary: format!("{name}: {reason}"),
                        confirm_token: stable_confirm_token(name, &token_args),
                    });
                }
            }
            if let Ok((sub_tool, sub_args)) = recipe_step_to_tool_call(step, Some(1)) {
                if let Some(sub_hr) = detect_high_risk_action_in_dir(sub_tool, &sub_args, exp_dir) {
                    let reason = format!("配方 {route_id} 第 {} 步包含高风险操作（{}）", idx + 1, sub_hr.reason);
                    return Some(HighRiskAction {
                        tool: name.to_string(),
                        reason: reason.clone(),
                        summary: format!("{name}: {reason}"),
                        confirm_token: stable_confirm_token(name, &token_args),
                    });
                }
            }
        }
        return None;
    }

    if crate::jianlai_tools::is_cua(name) {
        let method = if name == "cua_driver" {
            args["tool"].as_str().unwrap_or("")
        } else {
            name
        };
        let text = args.to_string();
        let lower = text.to_lowercase();
        let reason = if args["confirm"] == true || text.contains(r#""confirm":true"#) {
            "已标记为需要人工确认"
        } else if matches!(
            method,
            "replay_trajectory"
                | "kill_app"
                | "install_extension"
                | "install_ffmpeg"
                | "start_recording"
                | "set_config"
        ) {
            "终止应用、录制或修改驱动配置"
        } else if matches!(
            method,
            "list"
                | "describe"
                | "get_guide"
                | "list_apps"
                | "list_windows"
                | "get_window_state"
                | "get_desktop_state"
                | "zoom"
                | "verify_state"
        ) {
            return None;
        } else if lower.contains("shift")
            && (lower.contains("delete") || lower.contains(r#""del""#))
        {
            "可能永久删除目标"
        } else {
            contains_high_risk_cue(&text)?
        };
        return Some(HighRiskAction {
            tool: name.to_string(),
            reason: reason.into(),
            summary: format!("Cua {method}（{reason}）"),
            confirm_token: stable_confirm_token(name, &token_args),
        });
    }

    if name != "browser_act" {
        return None;
    }
    let items = args
        .get("steps")
        .or_else(|| args.get("actions"))
        .and_then(Value::as_array);
    let explicit_confirm = args.get("confirm").and_then(Value::as_bool) == Some(true)
        || items.is_some_and(|list| {
            list.iter()
                .any(|item| item.get("confirm").and_then(Value::as_bool) == Some(true))
        });

    let mut has_commit_step = false;
    let mut destructive_hotkey = false;
    if let Some(list) = items {
        for item in list {
            let kind = item
                .get("op")
                .or_else(|| item.get("action"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            match kind {
                "click" | "double_click" => has_commit_step = true,
                "dialog" if item.get("accept").and_then(Value::as_bool) != Some(false) => {
                    has_commit_step = true;
                }
                "type" if item.get("submit").and_then(Value::as_bool) == Some(true) => {
                    has_commit_step = true;
                }
                "press" => {
                    let key = item
                        .get("key")
                        .or_else(|| item.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    if key == "enter" || key == "return" || key.ends_with("+enter") {
                        has_commit_step = true;
                    }
                    if key == "shift+delete" || key == "shift+del" {
                        destructive_hotkey = true;
                    }
                }
                _ => {}
            }
        }
    }

    let notes = args
        .get("notes")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let reason = if explicit_confirm {
        Some("动作已标记为需要人工确认（confirm=true）")
    } else if destructive_hotkey {
        Some("快捷键 Shift+Delete 将永久删除目标且无法从回收站恢复")
    } else if has_commit_step {
        contains_high_risk_cue(notes)
    } else {
        None
    }?;

    let summary = if notes.is_empty() {
        format!("{name}: {reason}")
    } else {
        let preview: String = notes.chars().take(120).collect();
        format!("{name}（{reason}）：{preview}")
    };
    Some(HighRiskAction {
        tool: name.to_string(),
        reason: reason.to_string(),
        summary,
        confirm_token: stable_confirm_token(name, &token_args),
    })
}

fn parse_viewport_screen_rect(val: &Value) -> Result<(f64, f64, f64, f64, f64), String> {
    if let Some(arr) = val.as_array() {
        if arr.len() < 4 || arr.len() > 5 {
            return Err("viewportScreenRect 必须为 [screenX, screenY, physW, physH, dpr?] 数组".into());
        }
        let vx = arr[0].as_f64().ok_or("viewportScreenRect[0] (screenX) 必须为数值")?;
        let vy = arr[1].as_f64().ok_or("viewportScreenRect[1] (screenY) 必须为数值")?;
        let vw = arr[2].as_f64().ok_or("viewportScreenRect[2] (physW) 必须为数值")?;
        let vh = arr[3].as_f64().ok_or("viewportScreenRect[3] (physH) 必须为数值")?;
        let dpr = arr.get(4).and_then(Value::as_f64).unwrap_or(1.0);
        if !vx.is_finite() || !vy.is_finite() || !vw.is_finite() || !vh.is_finite() || !dpr.is_finite() || dpr <= 0.0 {
            return Err("viewportScreenRect 参数必须为有限正值且 dpr > 0".into());
        }
        return Ok((vx, vy, vw, vh, dpr));
    }
    if let Some(obj) = val.as_object() {
        let vx = obj.get("screenX").or_else(|| obj.get("x")).and_then(Value::as_f64).ok_or("viewportScreenRect 缺少 screenX")?;
        let vy = obj.get("screenY").or_else(|| obj.get("y")).and_then(Value::as_f64).ok_or("viewportScreenRect 缺少 screenY")?;
        let vw = obj.get("physW").or_else(|| obj.get("width")).and_then(Value::as_f64).unwrap_or(0.0);
        let vh = obj.get("physH").or_else(|| obj.get("height")).and_then(Value::as_f64).unwrap_or(0.0);
        let dpr = obj.get("dpr").and_then(Value::as_f64).unwrap_or(1.0);
        if !vx.is_finite() || !vy.is_finite() || !dpr.is_finite() || dpr <= 0.0 {
            return Err("viewportScreenRect 参数必须为有限正值且 dpr > 0".into());
        }
        return Ok((vx, vy, vw, vh, dpr));
    }
    Err("viewportScreenRect 格式无效".into())
}

fn parse_point_2d(val: &Value, field: &str) -> Result<(f64, f64), String> {
    if let Some(arr) = val.as_array() {
        if arr.len() != 2 {
            return Err(format!("{field} 必须为 [x, y] 二元数组"));
        }
        let x = arr[0].as_f64().ok_or_else(|| format!("{field}[0] 必须为数值"))?;
        let y = arr[1].as_f64().ok_or_else(|| format!("{field}[1] 必须为数值"))?;
        if !x.is_finite() || !y.is_finite() {
            return Err(format!("{field} 坐标必须为有限数值"));
        }
        return Ok((x, y));
    }
    if let Some(obj) = val.as_object() {
        let x = obj.get("x").and_then(Value::as_f64).ok_or_else(|| format!("{field}.x 必须为数值"))?;
        let y = obj.get("y").and_then(Value::as_f64).ok_or_else(|| format!("{field}.y 必须为数值"))?;
        if !x.is_finite() || !y.is_finite() {
            return Err(format!("{field} 坐标必须为有限数值"));
        }
        return Ok((x, y));
    }
    Err(format!("{field} 格式无效"))
}

/// Project Chrome CSS viewport coordinates (`viewportPoint` / `toViewportPoint`) onto physical OS screen
/// pixels (`vx + cx * dpr, vy + cy * dpr`) using `viewportScreenRect: [vx, vy, vw, vh, dpr]`, setting
/// `coordinateSpace: "screen"` and stripping orchestrator projection keys before `jianlai` validation.
pub(crate) fn project_cross_stack_coords(name: &str, args: &Value) -> Result<Value, String> {
    if name != "jianlai_act" {
        return Ok(args.clone());
    }
    let mut out = args.clone();
    let Some(obj) = out.as_object_mut() else {
        return Ok(out);
    };
    let outer_rect = match obj.remove("viewportScreenRect") {
        Some(v) if !v.is_null() => Some(parse_viewport_screen_rect(&v)?),
        _ => None,
    };
    let mut projected_any = false;
    for list_key in ["actions", "steps"] {
        let Some(items) = obj.get_mut(list_key).and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items {
            let Some(map) = item.as_object_mut() else { continue };
            let item_rect = match map.remove("viewportScreenRect") {
                Some(v) if !v.is_null() => Some(parse_viewport_screen_rect(&v)?),
                _ => outer_rect,
            };
            if let Some(vp_val) = map.remove("viewportPoint") {
                if !vp_val.is_null() {
                    let (vx, vy, vw, vh, dpr) = item_rect.ok_or(
                        "使用 viewportPoint 时必须提供 viewportScreenRect（如来自 browser_view 返回的 [screenX, screenY, physW, physH, dpr]）",
                    )?;
                    let (cx, cy) = parse_point_2d(&vp_val, "viewportPoint")?;
                    let dx = cx * dpr;
                    let dy = cy * dpr;
                    if cx < 0.0 || cy < 0.0 || (vw > 0.0 && dx > vw + 2.0) || (vh > 0.0 && dy > vh + 2.0) {
                        return Err(format!(
                            "viewportPoint ({cx}, {cy}) 乘以 dpr={dpr} 后超出浏览器物理视口尺寸 ({vw}×{vh})"
                        ));
                    }
                    map.insert("x".into(), json!((vx + dx).round() as i64));
                    map.insert("y".into(), json!((vy + dy).round() as i64));
                    projected_any = true;
                }
            }
            if let Some(tvp_val) = map.remove("toViewportPoint") {
                if !tvp_val.is_null() {
                    let (vx, vy, vw, vh, dpr) = item_rect.ok_or(
                        "使用 toViewportPoint 时必须提供 viewportScreenRect（如来自 browser_view 返回的 [screenX, screenY, physW, physH, dpr]）",
                    )?;
                    let (tcx, tcy) = parse_point_2d(&tvp_val, "toViewportPoint")?;
                    let dx = tcx * dpr;
                    let dy = tcy * dpr;
                    if tcx < 0.0 || tcy < 0.0 || (vw > 0.0 && dx > vw + 2.0) || (vh > 0.0 && dy > vh + 2.0) {
                        return Err(format!(
                            "toViewportPoint ({tcx}, {tcy}) 乘以 dpr={dpr} 后超出浏览器物理视口尺寸 ({vw}×{vh})"
                        ));
                    }
                    map.insert("toX".into(), json!((vx + dx).round() as i64));
                    map.insert("toY".into(), json!((vy + dy).round() as i64));
                    projected_any = true;
                }
            }
        }
    }
    if projected_any {
        obj.entry("coordinateSpace").or_insert_with(|| json!("screen"));
    }
    Ok(out)
}

fn strip_benign_comment_keys(val: &mut Value, depth: usize) {
    if depth > 8 {
        return;
    }
    match val {
        Value::Object(map) => {
            map.remove("_comment");
            for v in map.values_mut() {
                strip_benign_comment_keys(v, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                strip_benign_comment_keys(item, depth + 1);
            }
        }
        _ => {}
    }
}

/// Lenient cross-tool argument alias normalization between `browser_act` and `jianlai_act`.
/// Remaps ONLY well-known cross-tool aliases (`actions`↔`steps`, `action`↔`op`, `double_click`↔`click+clicks:2`,
/// `hover`↔`move`, `screenshot`↔`feedback`, `press.text`→`press.key`, drag/scroll axis aliases)
/// and strips orchestrator-only / benign `_comment` annotations. Unknown/bogus fields are NEVER
/// dropped so strict schema validation continues to reject invalid arguments.
pub(crate) fn normalize_visual_args(name: &str, args: &Value) -> Value {
    let mut out = args.clone();
    strip_benign_comment_keys(&mut out, 0);
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    obj.remove("confirm");
    obj.remove("_hostApprovedConfirmed");
    if name == "browser_act" {
        if !obj.contains_key("steps") {
            if let Some(actions) = obj.remove("actions") {
                obj.insert("steps".into(), actions);
            }
        }
        if !obj.contains_key("screenshot") {
            match obj.get("feedback").and_then(Value::as_str) {
                Some("none") => {
                    obj.remove("feedback");
                    obj.insert("screenshot".into(), json!(false));
                }
                Some("screenshot") => {
                    obj.remove("feedback");
                    obj.insert("screenshot".into(), json!(true));
                }
                _ => {}
            }
        }
        if let Some(steps) = obj.get_mut("steps").and_then(Value::as_array_mut) {
            for step in steps {
                let Some(map) = step.as_object_mut() else { continue };
                map.remove("confirm");
                if !map.contains_key("op") {
                    if let Some(action) = map.remove("action") {
                        map.insert("op".into(), action);
                    }
                }
                let op = map.get("op").and_then(Value::as_str).map(str::to_string);
                match op.as_deref() {
                    Some("double_click") => {
                        map.insert("op".into(), json!("click"));
                        map.entry("clicks").or_insert_with(|| json!(2));
                    }
                    Some("move") => {
                        map.insert("op".into(), json!("hover"));
                    }
                    Some("press") => {
                        if !map.contains_key("key") {
                            if let Some(text) = map.remove("text") {
                                map.insert("key".into(), text);
                            }
                        }
                    }
                    Some("drag") => {
                        if !map.contains_key("x1") && map.contains_key("x") && map.contains_key("toX") {
                            if let Some(v) = map.remove("x") { map.insert("x1".into(), v); }
                            if let Some(v) = map.remove("y") { map.insert("y1".into(), v); }
                            if let Some(v) = map.remove("toX") { map.insert("x2".into(), v); }
                            if let Some(v) = map.remove("toY") { map.insert("y2".into(), v); }
                        }
                    }
                    Some("scroll") => {
                        if !map.contains_key("dy") && !map.contains_key("dx") {
                            if let Some(delta) = map.remove("delta").and_then(|v| v.as_i64()) {
                                let pixels = delta.saturating_mul(100).clamp(-2400, 2400);
                                let horizontal = map.remove("axis").and_then(|v| v.as_str().map(|s| s == "horizontal")).unwrap_or(false);
                                map.insert(if horizontal { "dx" } else { "dy" }.into(), json!(pixels));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    } else if name == "jianlai_act" {
        if !obj.contains_key("actions") {
            if let Some(steps) = obj.remove("steps") {
                obj.insert("actions".into(), steps);
            }
        }
        if !obj.contains_key("feedback") {
            if let Some(screenshot) = obj.get("screenshot").and_then(Value::as_bool) {
                obj.remove("screenshot");
                obj.insert("feedback".into(), json!(if screenshot { "screenshot" } else { "none" }));
            }
        }
        if let Some(actions) = obj.get_mut("actions").and_then(Value::as_array_mut) {
            for item in actions {
                let Some(map) = item.as_object_mut() else { continue };
                map.remove("confirm");
                if !map.contains_key("action") {
                    if let Some(op) = map.remove("op") {
                        map.insert("action".into(), op);
                    }
                }
                let action = map.get("action").and_then(Value::as_str).map(str::to_string);
                match action.as_deref() {
                    Some("click") => {
                        if let Some(clicks) = map.remove("clicks").and_then(|v| v.as_u64()) {
                            if clicks >= 2 {
                                map.insert("action".into(), json!("double_click"));
                            }
                        }
                    }
                    Some("hover") => {
                        map.insert("action".into(), json!("move"));
                    }
                    Some("press") => {
                        if !map.contains_key("key") {
                            if let Some(text) = map.remove("text") {
                                map.insert("key".into(), text);
                            }
                        }
                    }
                    Some("drag") => {
                        if !map.contains_key("x") && map.contains_key("x1") && map.contains_key("x2") {
                            for (from, to) in [("x1", "x"), ("y1", "y"), ("x2", "toX"), ("y2", "toY")] {
                                if let Some(v) = map.remove(from).and_then(|v| v.as_f64()) {
                                    map.insert(to.into(), json!(v.round() as i64));
                                }
                            }
                        }
                    }
                    Some("scroll") => {
                        if !map.contains_key("delta") {
                            if let Some(dy) = map.remove("dy").and_then(|v| v.as_i64()) {
                                let steps = if dy == 0 { 0 } else { (dy / 100).clamp(-100, 100) };
                                let steps = if dy != 0 && steps == 0 { dy.signum() } else { steps };
                                map.insert("delta".into(), json!(steps));
                                map.entry("axis").or_insert_with(|| json!("vertical"));
                            } else if let Some(dx) = map.remove("dx").and_then(|v| v.as_i64()) {
                                let steps = if dx == 0 { 0 } else { (dx / 100).clamp(-100, 100) };
                                let steps = if dx != 0 && steps == 0 { dx.signum() } else { steps };
                                map.insert("delta".into(), json!(steps));
                                map.insert("axis".into(), json!("horizontal"));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

async fn run_visual_with_guard<F, Fut>(
    name: &str,
    timeout: std::time::Duration,
    cancelled: Option<&Arc<AtomicBool>>,
    build_fut: F,
) -> Result<Value, String>
where
    F: FnOnce(Arc<AtomicBool>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    if cancelled.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err("已取消".into());
    }
    let call_cancel = Arc::new(AtomicBool::new(false));
    let _drop_guard = CancelOnDrop(call_cancel.clone());
    let fut = build_fut(call_cancel.clone());
    match cancelled {
        Some(cancel) => tokio::select! {
            res = tokio::time::timeout(timeout, fut) => match res {
                Ok(inner) => inner,
                Err(_) => {
                    call_cancel.store(true, Ordering::SeqCst);
                    Err(format!("自动化工具 {name} 执行超过 {}s 超时，已中止等待；请先观察当前状态再决定下一步（切勿盲目重放不可逆操作）。", timeout.as_secs()))
                }
            },
            _ = crate::lyra::provider::wait_cancelled(cancel) => {
                call_cancel.store(true, Ordering::SeqCst);
                Err("已取消".into())
            }
        },
        None => match tokio::time::timeout(timeout, fut).await {
            Ok(inner) => inner,
            Err(_) => {
                call_cancel.store(true, Ordering::SeqCst);
                Err(format!("自动化工具 {name} 执行超过 {}s 超时，已中止等待；请先观察当前状态再决定下一步（切勿盲目重放不可逆操作）。", timeout.as_secs()))
            }
        },
    }
}

/// Leaf visual tool executor: invokes `browser::execute_tool_cancellable` or
/// `jianlai::execute_cancellable` directly under cross-stack coordinate projection,
/// alias normalization, dynamic hard timeout, and derived per-call cancellation.
async fn execute_visual_leaf(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<Value, String> {
    let projected = project_cross_stack_coords(name, args)?;
    let normalized = normalize_visual_args(name, &projected);
    let timeout = visual_tool_timeout(&normalized);
    if crate::browser::tools::is_tool(name) {
        crate::jianlai::clear_direct_browser_engagement(owner);
        run_visual_with_guard(name, timeout, cancelled, |call_cancel| {
            crate::browser::execute_tool_cancellable(root, name, &normalized, owner, Some(call_cancel))
        })
        .await
    } else if crate::jianlai_tools::is_experience(name) {
        crate::jianlai::execute_experience(&normalized, owner)
    } else {
        Err(format!(
            "桌面工具 `{name}` 须经内置 Cua MCP 会话执行，旧版剑来动作已移除"
        ))
    }
}

fn role_matches_locator(role_lower: &str, want_role_lower: &str) -> bool {
    role_lower == want_role_lower
        || (want_role_lower == "textbox"
            && matches!(role_lower, "input" | "edit" | "textarea" | "searchbox"))
        || (want_role_lower == "input"
            && matches!(role_lower, "textbox" | "edit" | "textarea" | "searchbox"))
        || (want_role_lower == "button"
            && matches!(role_lower, "btn" | "menuitem" | "tab" | "hyperlink"))
}

/// Guard against antonym/negation partial-substring collisions such as matching `"保存"` against
/// `"不保存"` / `"取消保存"` or `"save"` against `"don't save"` / `"cancel save"`.
fn is_negated_substring(haystack_lower: &str, needle_lower: &str) -> bool {
    let Some(pos) = haystack_lower.find(needle_lower) else {
        return false;
    };
    if pos == 0 {
        return false;
    }
    let prefix = haystack_lower[..pos].trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '_' | '/' | ':' | '(' | '[' | '（' | '【')
    });
    const NEGATION_SUFFIXES: &[&str] = &[
        "不",
        "不要",
        "不用",
        "不予",
        "非",
        "未",
        "勿",
        "别",
        "禁止",
        "取消",
        "拒绝",
        "放弃",
        "don't",
        "dont",
        "do not",
        "not",
        "never",
        "cancel",
        "no",
        "without",
    ];
    NEGATION_SUFFIXES.iter().any(|neg| prefix.ends_with(neg))
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ResolvedLocatorTarget {
    pub id: Option<u32>,
    pub screen_point: Option<(f64, f64)>,
}

/// Parse compact element listings (`[12] button "导出" ... @(x,y)`) produced by both
/// `browser_view` and `jianlai_view` to dynamically resolve a semantic `StepLocator` into a live `[id]`.
pub(crate) fn parse_element_id_by_locator(
    elements_text: &str,
    locator: &crate::tool_experience::StepLocator,
) -> Option<u32> {
    let want_role = locator
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let want_name = locator
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let want_aid = locator
        .automation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    // Never pick an arbitrary control `[1]` when only `role` was given without `name` or `automation_id`.
    if want_name.is_none() && want_aid.is_none() {
        return None;
    }

    let mut best_partial: Option<(usize, u32)> = None;
    for raw_line in elements_text.lines() {
        let line = raw_line.trim().trim_start_matches(&['+', '~', ' '][..]);
        let Some(rest) = line.strip_prefix('[') else { continue };
        let Some((id_str, after_id)) = rest.split_once(']') else { continue };
        let Ok(id) = id_str.trim().parse::<u32>() else { continue };
        let after_id = after_id.trim();
        let mut parts = after_id.splitn(2, char::is_whitespace);
        let role = parts.next().unwrap_or_default().to_lowercase();
        let remainder = parts.next().unwrap_or_default().trim();

        if let Some(ref wr) = want_role {
            if !role_matches_locator(&role, wr) {
                continue;
            }
        }

        // Extract quoted display name `"..."` if present.
        let extracted_name = if let Some(after_q) = remainder.strip_prefix('"') {
            let mut buf = String::new();
            let mut escaped = false;
            for ch in after_q.chars() {
                if escaped {
                    buf.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    break;
                } else {
                    buf.push(ch);
                }
            }
            buf.to_lowercase()
        } else {
            remainder.to_lowercase()
        };

        let line_lower = after_id.to_lowercase();
        if let Some(ref aid) = want_aid {
            if line_lower.contains(aid.as_str()) {
                return Some(id);
            }
        }
        if let Some(ref wn) = want_name {
            if extracted_name == *wn {
                return Some(id);
            }
            let name_hit = extracted_name.contains(wn.as_str())
                && !is_negated_substring(&extracted_name, wn.as_str());
            let line_hit = !name_hit
                && extracted_name.is_empty()
                && line_lower.contains(wn.as_str())
                && !is_negated_substring(&line_lower, wn.as_str());
            if name_hit || line_hit {
                let delta = extracted_name
                    .chars()
                    .count()
                    .saturating_sub(wn.chars().count());
                if best_partial.is_none_or(|(best_d, _)| delta < best_d) {
                    best_partial = Some((delta, id));
                }
            }
        }
    }
    best_partial.map(|(_, id)| id)
}

/// Resolve a semantic `StepLocator` against structured `items` returned by `jianlai_view(screenshot=false)`
/// (`{ id?, role, name, automationId, screen: [sx, sy], center: [cx, cy] }`).
pub(crate) fn match_structured_item_by_locator(
    items: &[Value],
    locator: &crate::tool_experience::StepLocator,
) -> Option<ResolvedLocatorTarget> {
    let want_role = locator
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let want_name = locator
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let want_aid = locator
        .automation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    if want_name.is_none() && want_aid.is_none() {
        return None;
    }

    fn extract_point_from_json(val: &Value) -> Option<(f64, f64)> {
        match val {
            Value::Object(map) => {
                let x = map.get("x").and_then(Value::as_f64)?;
                let y = map.get("y").and_then(Value::as_f64)?;
                if let (Some(w), Some(h)) = (
                    map.get("width").and_then(Value::as_f64),
                    map.get("height").and_then(Value::as_f64),
                ) {
                    if w >= 0.0 && h >= 0.0 {
                        return Some((x + w / 2.0, y + h / 2.0));
                    }
                }
                Some((x, y))
            }
            Value::Array(arr) if arr.len() >= 2 => {
                let x = arr[0].as_f64()?;
                let y = arr[1].as_f64()?;
                if arr.len() >= 4 {
                    if let (Some(w), Some(h)) = (arr[2].as_f64(), arr[3].as_f64()) {
                        if w >= 0.0 && h >= 0.0 {
                            return Some((x + w / 2.0, y + h / 2.0));
                        }
                    }
                }
                Some((x, y))
            }
            _ => None,
        }
    }

    let extract_target = |item: &Value| -> Option<ResolvedLocatorTarget> {
        let id = item.get("id").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
        let screen_point = item
            .get("screen")
            .and_then(extract_point_from_json)
            .or_else(|| item.get("center").and_then(extract_point_from_json));
        if id.is_none() && screen_point.is_none() {
            None
        } else {
            Some(ResolvedLocatorTarget { id, screen_point })
        }
    };

    let mut best_partial: Option<(usize, ResolvedLocatorTarget)> = None;
    for item in items {
        let role = item
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if let Some(ref wr) = want_role {
            if !role_matches_locator(&role, wr) {
                continue;
            }
        }
        let aid = item
            .get("automationId")
            .or_else(|| item.get("automation_id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if let Some(ref want_a) = want_aid {
            if !aid.is_empty() && aid == *want_a {
                if let Some(t) = extract_target(item) {
                    return Some(t);
                }
            }
        }
        let name = item
            .get("name")
            .or_else(|| item.get("label"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if let Some(ref wn) = want_name {
            if name == *wn {
                if let Some(t) = extract_target(item) {
                    return Some(t);
                }
            }
            if name.contains(wn.as_str()) && !is_negated_substring(&name, wn.as_str()) {
                if let Some(t) = extract_target(item) {
                    let delta = name.chars().count().saturating_sub(wn.chars().count());
                    if best_partial.is_none_or(|(best_d, _)| delta < best_d) {
                        best_partial = Some((delta, t));
                    }
                }
            }
        }
    }
    best_partial.map(|(_, t)| t)
}

fn recipe_step_needs_target(step: &crate::tool_experience::RecipeStep) -> bool {
    matches!(
        step.op.as_str(),
        "click" | "double_click" | "type" | "hover" | "move" | "toggle" | "select"
    ) && step.args.get("id").is_none()
        && step.args.get("x").is_none()
        && step.args.get("selector").is_none()
}

fn step_has_semantic_locator(step: &crate::tool_experience::RecipeStep) -> bool {
    step.locator.name.as_deref().is_some_and(|s| !s.trim().is_empty())
        || step
            .locator
            .automation_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || step
            .locator
            .selector
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

/// Convert a single cross-app `RecipeStep` into a concrete `(tool_name, tool_args)` call
/// targeting either `browser_*` or `jianlai_*`.
pub(crate) fn recipe_step_to_tool_call(
    step: &crate::tool_experience::RecipeStep,
    resolved_id: Option<u32>,
) -> Result<(&'static str, Value), String> {
    recipe_step_to_tool_call_resolved(
        step,
        ResolvedLocatorTarget {
            id: resolved_id,
            screen_point: None,
        },
    )
}

pub(crate) fn recipe_step_to_tool_call_resolved(
    step: &crate::tool_experience::RecipeStep,
    resolved: ResolvedLocatorTarget,
) -> Result<(&'static str, Value), String> {
    let domain = step.tool.trim().to_ascii_lowercase();
    let op = step.op.trim().to_ascii_lowercase();
    let args_map = step.args.as_object();
    let has_semantic = step_has_semantic_locator(step);

    match domain.as_str() {
        "chrome" | "browser" => match op.as_str() {
            "goto" | "open" | "switch" | "close" | "back" | "forward" | "reload" | "list" => {
                let mut obj = serde_json::Map::new();
                obj.insert("action".into(), json!(op));
                if let Some(m) = args_map {
                    for (k, v) in m {
                        obj.insert(k.clone(), v.clone());
                    }
                }
                Ok(("browser_tabs", Value::Object(obj)))
            }
            "view" => {
                let mut obj = args_map.cloned().unwrap_or_default();
                obj.entry("screenshot").or_insert_with(|| json!("auto"));
                Ok(("browser_view", Value::Object(obj)))
            }
            "eval" => Ok(("browser_eval", step.args.clone())),
            _ => {
                let mut item = serde_json::Map::new();
                if op == "double_click" {
                    item.insert("op".into(), json!("click"));
                    item.insert("clicks".into(), json!(2));
                } else {
                    item.insert("op".into(), json!(op));
                }
                let mut outer = serde_json::Map::new();
                if let Some(m) = args_map {
                    for (k, v) in m {
                        if matches!(k.as_str(), "tab" | "screenshot" | "notes" | "background") {
                            outer.insert(k.clone(), v.clone());
                        } else {
                            item.insert(k.clone(), v.clone());
                        }
                    }
                }
                if let Some(id) = resolved.id {
                    item.entry("id").or_insert_with(|| json!(id));
                }
                if !item.contains_key("id") && !item.contains_key("x") {
                    if let Some(sel) = step.locator.selector.as_deref().filter(|s| !s.is_empty()) {
                        if matches!(op.as_str(), "upload" | "wait_until" | "expect") {
                            item.entry("selector").or_insert_with(|| json!(sel));
                        } else if op == "collect_list" {
                            item.entry("itemSelector").or_insert_with(|| json!(sel));
                        }
                    }
                }
                if !item.contains_key("id") && !item.contains_key("x") && !item.contains_key("selector") && !item.contains_key("itemSelector") {
                    if recipe_step_needs_target(step) && has_semantic {
                        return Err(format!(
                            "语义定位未命中当前网页控件（role={:?}, name={:?}, selector={:?}），拒绝盲点历史像素坐标，需触发局部自愈",
                            step.locator.role, step.locator.name, step.locator.selector
                        ));
                    }
                    if let Some((fx, fy)) = step.locator.fallback_point {
                        if matches!(op.as_str(), "click" | "double_click" | "type" | "hover" | "scroll") {
                            item.insert("x".into(), json!(fx));
                            item.insert("y".into(), json!(fy));
                        }
                    }
                }
                outer.insert("steps".into(), json!([Value::Object(item)]));
                outer.entry("screenshot").or_insert_with(|| json!("auto"));
                Ok(("browser_act", Value::Object(outer)))
            }
        },
        "jianlai" | "desktop" => match op.as_str() {
            "activate" | "windows" | "list" => {
                let mut obj = args_map.cloned().unwrap_or_default();
                let act = if op == "activate" { "activate" } else { "list" };
                obj.insert("action".into(), json!(act));
                Ok(("jianlai_windows", Value::Object(obj)))
            }
            "view" => Ok(("jianlai_view", step.args.clone())),
            _ => {
                let mut item = serde_json::Map::new();
                let mapped_op = if op == "hover" { "move" } else { op.as_str() };
                item.insert("action".into(), json!(mapped_op));
                let mut outer = serde_json::Map::new();
                if let Some(m) = args_map {
                    for (k, v) in m {
                        if matches!(
                            k.as_str(),
                            "snapshotId" | "imageId" | "windowId" | "feedback" | "notes" | "background" | "coordinateSpace" | "maxEdge" | "viewportScreenRect"
                        ) {
                            outer.insert(k.clone(), v.clone());
                        } else {
                            item.insert(k.clone(), v.clone());
                        }
                    }
                }
                if let Some(id) = resolved.id {
                    item.entry("id").or_insert_with(|| json!(id));
                } else if !item.contains_key("id") && !item.contains_key("x") {
                    if let Some((sx, sy)) = resolved.screen_point {
                        if matches!(
                            mapped_op,
                            "click" | "double_click" | "move" | "scroll" | "type" | "dismiss" | "toggle" | "select"
                        ) {
                            item.insert("x".into(), json!(sx.round() as i64));
                            item.insert("y".into(), json!(sy.round() as i64));
                            outer.entry("coordinateSpace").or_insert_with(|| json!("screen"));
                        } else {
                            return Err(format!(
                                "桌面动作 `{mapped_op}` 需要快照元素 [id]，仅凭屏幕坐标无法安全执行"
                            ));
                        }
                    } else if recipe_step_needs_target(step) && has_semantic {
                        return Err(format!(
                            "语义定位未命中当前桌面控件（role={:?}, name={:?}, automationId={:?}），拒绝盲点历史像素坐标，需触发局部自愈",
                            step.locator.role, step.locator.name, step.locator.automation_id
                        ));
                    } else if let Some((fx, fy)) = step.locator.fallback_point {
                        if matches!(
                            mapped_op,
                            "click" | "double_click" | "move" | "scroll" | "type" | "dismiss" | "toggle" | "select"
                        ) {
                            item.insert("x".into(), json!(fx));
                            item.insert("y".into(), json!(fy));
                            outer.entry("coordinateSpace").or_insert_with(|| json!("screen"));
                        }
                    }
                }
                outer.insert("actions".into(), json!([Value::Object(item)]));
                if outer.get("coordinateSpace").and_then(Value::as_str) != Some("screen") {
                    outer.entry("feedback").or_insert_with(|| json!("elements"));
                }
                Ok(("jianlai_act", Value::Object(outer)))
            }
        },
        other => Err(format!("不支持的配方工具域：{other}（仅支持 chrome / jianlai）")),
    }
}

/// Extract a unified `StepObservation` from either a `browser_*` or `jianlai_*` tool response.
pub(crate) fn extract_step_observation(
    tool_domain: &str,
    value: &Value,
) -> crate::tool_experience::StepObservation {
    let status = value.get("status").and_then(Value::as_str).unwrap_or_default();
    let err = value.get("error").and_then(Value::as_str).map(str::to_string);
    let is_browser = matches!(tool_domain.to_ascii_lowercase().as_str(), "chrome" | "browser");
    let ok = if is_browser {
        value.get("ok").and_then(Value::as_bool).unwrap_or(true)
            && status != "user_intervened"
            && err.is_none()
    } else {
        !matches!(
            status,
            "not_executed" | "needs_review" | "user_intervened" | "requires_foreground"
        ) && err.is_none()
    };

    let url = value.get("url").and_then(Value::as_str).map(str::to_string);
    let active_window = {
        let mut parts: Vec<&str> = Vec::new();
        for key in ["activeWindow", "foreground", "window"] {
            if let Some(obj) = value.get(key).and_then(Value::as_object) {
                if let Some(app) = obj.get("app").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    parts.push(app);
                }
                if let Some(title) = obj.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    parts.push(title);
                }
            } else if let Some(arr) = value.get(key).and_then(Value::as_array) {
                for s in arr.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()) {
                    parts.push(s);
                }
            } else if let Some(s) = value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(s);
            }
        }
        if let Some(h) = value.pointer("/delta/handoff").or_else(|| value.get("handoff")).and_then(Value::as_object) {
            if let Some(app) = h.get("app").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(app);
            }
            if let Some(title) = h.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(title);
            }
        }
        if parts.is_empty() {
            value.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
        } else {
            Some(parts.join(" - "))
        }
    };

    let mut text_parts: Vec<&str> = Vec::new();
    for key in ["title", "text", "elements", "elementsDiff"] {
        if let Some(s) = value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            text_parts.push(s);
        }
    }
    if let Some(h_title) = value.pointer("/delta/handoff/title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        text_parts.push(h_title);
    }
    let text = (!text_parts.is_empty()).then(|| text_parts.join("\n"));

    crate::tool_experience::StepObservation {
        ok,
        url,
        active_window,
        text,
        error: err,
    }
}

fn extract_handoff_window_id(val: &Value) -> Option<u64> {
    val.pointer("/delta/handoff/windowId")
        .or_else(|| val.pointer("/handoff/windowId"))
        .or_else(|| val.pointer("/nativeDialog/windowId"))
        .or_else(|| val.pointer("/nativeOverlays/0/windowId"))
        .and_then(Value::as_u64)
        .filter(|&w| w > 0)
}

fn can_coalesce_recipe_calls(
    tool_a: &str,
    args_a: &Value,
    tool_b: &str,
    args_b: &Value,
) -> bool {
    if tool_a != tool_b {
        return false;
    }
    match tool_a {
        "browser_act" => {
            args_a.get("tab") == args_b.get("tab")
                && args_a.get("background") == args_b.get("background")
                && args_a.get("steps").and_then(Value::as_array).is_some()
                && args_b.get("steps").and_then(Value::as_array).is_some_and(|s| s.len() == 1)
        }
        "jianlai_act" => {
            args_a.get("windowId") == args_b.get("windowId")
                && args_a.get("coordinateSpace") == args_b.get("coordinateSpace")
                && args_a.get("background") == args_b.get("background")
                && args_a.get("actions").and_then(Value::as_array).is_some()
                && args_b.get("actions").and_then(Value::as_array).is_some_and(|s| s.len() == 1)
        }
        _ => false,
    }
}

/// Generic cross-layer recipe replay runner (supports both `browser_*` and `jianlai_*` steps,
/// Chrome `delta.handoff.windowId` propagation, structured `items` + `elements` dual live resolution,
/// intra-recipe same-domain step batch coalescing, `fromStep` resume, `confirm=true` pausing,
/// assertion drift -> `NeedsRepair`, and cooperative cancellation).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn replay_recipe_steps_with<E, Fut>(
    steps: &[crate::tool_experience::RecipeStep],
    params: &std::collections::HashMap<String, String>,
    allow_confirmed: bool,
    cancelled: Option<&Arc<AtomicBool>>,
    exec_tool: E,
) -> Result<crate::tool_experience::RecipeRunOutcome, String>
where
    E: FnMut(&'static str, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    replay_recipe_steps_with_from(steps, params, allow_confirmed, 0, cancelled, exec_tool).await
}

pub(crate) async fn replay_recipe_steps_with_from<E, Fut>(
    steps: &[crate::tool_experience::RecipeStep],
    params: &std::collections::HashMap<String, String>,
    allow_confirmed: bool,
    from_step: usize,
    cancelled: Option<&Arc<AtomicBool>>,
    mut exec_tool: E,
) -> Result<crate::tool_experience::RecipeRunOutcome, String>
where
    E: FnMut(&'static str, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    use crate::tool_experience::{
        evaluate_step_result, resolve_recipe_params, RecipeRunOutcome, StepObservation,
    };

    if steps.is_empty() {
        return Err("配方为空，无法回放".into());
    }
    if from_step >= steps.len() {
        return Err(format!("fromStep={from_step} 超出配方长度 {}", steps.len()));
    }
    let resolved = resolve_recipe_params(steps, params)?;
    let mut last_browser_elements: Option<String> = None;
    let mut last_jianlai_elements: Option<String> = None;
    let mut last_jianlai_items: Option<Vec<Value>> = None;
    let mut pending_handoff_window_id: Option<u64> = None;
    let mut last_obs = StepObservation {
        ok: true,
        ..StepObservation::default()
    };

    let mut idx = from_step;
    while idx < resolved.len() {
        let mut step = resolved[idx].clone();
        if step.confirm && !allow_confirmed {
            return Ok(RecipeRunOutcome::NeedsConfirmation {
                step_index: idx,
                step,
            });
        }
        if cancelled.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Ok(RecipeRunOutcome::NeedsRepair {
                failed_step_index: idx,
                step,
                reason: "已取消".into(),
                completed_steps: idx.saturating_sub(from_step),
                latest_observation: None,
            });
        }

        let is_browser = matches!(
            step.tool.trim().to_ascii_lowercase().as_str(),
            "chrome" | "browser"
        );
        if !is_browser && step.args.get("windowId").is_none() {
            if let Some(hwid) = pending_handoff_window_id {
                if let Some(obj) = step.args.as_object_mut() {
                    obj.insert("windowId".into(), json!(hwid));
                } else if step.args.is_null() {
                    step.args = json!({ "windowId": hwid });
                }
            }
        }

        let mut target = ResolvedLocatorTarget::default();
        if recipe_step_needs_target(&step) {
            if is_browser {
                target.id = last_browser_elements
                    .as_deref()
                    .and_then(|els| parse_element_id_by_locator(els, &step.locator));
            } else {
                target.id = last_jianlai_elements
                    .as_deref()
                    .and_then(|els| parse_element_id_by_locator(els, &step.locator));
                if target.id.is_none() {
                    if let Some(ref items) = last_jianlai_items {
                        if let Some(t) = match_structured_item_by_locator(items, &step.locator) {
                            target = t;
                        }
                    }
                }
            }

            // Cache miss: perform a fast Text-First read-only view to resolve live `[id]` or structured `items`.
            if target.id.is_none()
                && target.screen_point.is_none()
                && (step.locator.name.is_some()
                    || step.locator.role.is_some()
                    || step.locator.automation_id.is_some())
            {
                let (probe_tool, probe_args) = if is_browser {
                    let mut q = json!({ "screenshot": false });
                    if let Some(tab) = step.args.get("tab") {
                        q["tab"] = tab.clone();
                    }
                    if let Some(name) = step.locator.name.as_deref().filter(|s| !s.is_empty()) {
                        q["query"] = json!(name);
                    }
                    ("browser_view", q)
                } else {
                    let mut q = json!({ "screenshot": false });
                    if let Some(wid) = step.args.get("windowId") {
                        q["windowId"] = wid.clone();
                    }
                    if let Some(name) = step.locator.name.as_deref().filter(|s| !s.is_empty()) {
                        q["filter"] = json!(name);
                    }
                    ("jianlai_view", q)
                };
                if let Ok(view_val) = exec_tool(probe_tool, probe_args).await {
                    if let Some(els) = view_val.get("elements").and_then(Value::as_str) {
                        if is_browser {
                            last_browser_elements = Some(els.to_string());
                        } else {
                            last_jianlai_elements = Some(els.to_string());
                        }
                        target.id = parse_element_id_by_locator(els, &step.locator);
                    }
                    if !is_browser && target.id.is_none() {
                        if let Some(items) = view_val.get("items").and_then(Value::as_array) {
                            last_jianlai_items = Some(items.clone());
                            if let Some(t) = match_structured_item_by_locator(items, &step.locator) {
                                target = t;
                            }
                        }
                    }
                }

                // If Jianlai returned structured `items` without `[id]` or `screen_point` (or the op is
                // `press` / needs `StepExpect` window/text assertions), materialize a compact window
                // snapshot once so `jianlai_act` gets a real `[id]` and window metadata.
                let op_lower = step.op.trim().to_ascii_lowercase();
                let needs_jianlai_snapshot = !is_browser
                    && target.id.is_none()
                    && (op_lower == "press"
                        || (target.screen_point.is_none()
                            && matches!(
                                op_lower.as_str(),
                                "type" | "dismiss" | "toggle" | "select"
                            ))
                        || step.expect.as_ref().is_some_and(|e| {
                            e.window_contains.is_some() || e.text_contains.is_some()
                        }));
                if needs_jianlai_snapshot {
                    let mut snap_q = json!({ "target": "window", "crop": true });
                    if let Some(wid) = step.args.get("windowId") {
                        snap_q["windowId"] = wid.clone();
                    }
                    if let Ok(snap_val) = exec_tool("jianlai_view", snap_q).await {
                        if let Some(els) = snap_val.get("elements").and_then(Value::as_str) {
                            last_jianlai_elements = Some(els.to_string());
                            target.id = parse_element_id_by_locator(els, &step.locator);
                        }
                    }
                }
            }
        }

        let (tool_name, mut batch_args) = match recipe_step_to_tool_call_resolved(&step, target) {
            Ok(pair) => pair,
            Err(err) => {
                return Ok(RecipeRunOutcome::NeedsRepair {
                    failed_step_index: idx,
                    step,
                    reason: err,
                    completed_steps: idx.saturating_sub(from_step),
                    latest_observation: None,
                });
            }
        };

        // Intra-recipe same-domain batch coalescing (`B8`): merge consecutive non-`confirm` steps
        // whose intermediate `expect` is empty and whose locators already resolve in the current view.
        let mut batch_end = idx;
        while batch_end + 1 < resolved.len() {
            let cur_step = &resolved[batch_end];
            let mut next_step = resolved[batch_end + 1].clone();
            if cur_step.confirm || next_step.confirm || cur_step.expect.is_some() {
                break;
            }
            let next_is_browser = matches!(
                next_step.tool.trim().to_ascii_lowercase().as_str(),
                "chrome" | "browser"
            );
            if next_is_browser != is_browser {
                break;
            }
            if !next_is_browser && next_step.args.get("windowId").is_none() {
                if let Some(hwid) = pending_handoff_window_id {
                    if let Some(obj) = next_step.args.as_object_mut() {
                        obj.insert("windowId".into(), json!(hwid));
                    } else if next_step.args.is_null() {
                        next_step.args = json!({ "windowId": hwid });
                    }
                }
            }
            let mut next_target = ResolvedLocatorTarget::default();
            if recipe_step_needs_target(&next_step) {
                if next_is_browser {
                    next_target.id = last_browser_elements
                        .as_deref()
                        .and_then(|els| parse_element_id_by_locator(els, &next_step.locator));
                } else {
                    next_target.id = last_jianlai_elements
                        .as_deref()
                        .and_then(|els| parse_element_id_by_locator(els, &next_step.locator));
                    if next_target.id.is_none() {
                        if let Some(ref items) = last_jianlai_items {
                            if let Some(t) = match_structured_item_by_locator(items, &next_step.locator) {
                                next_target = t;
                            }
                        }
                    }
                }
                if next_target.id.is_none() && next_target.screen_point.is_none() && step_has_semantic_locator(&next_step) {
                    break;
                }
            }
            let Ok((next_tool, mut next_args)) = recipe_step_to_tool_call_resolved(&next_step, next_target) else {
                break;
            };
            if !can_coalesce_recipe_calls(tool_name, &batch_args, next_tool, &next_args) {
                break;
            }
            let list_key = if tool_name == "browser_act" { "steps" } else { "actions" };
            if let (Some(dst), Some(mut src)) = (
                batch_args.get_mut(list_key).and_then(Value::as_array_mut),
                next_args.get_mut(list_key).and_then(Value::as_array_mut).map(std::mem::take),
            ) {
                dst.append(&mut src);
                batch_end += 1;
            } else {
                break;
            }
        }

        let exec_res = exec_tool(tool_name, batch_args).await;
        let val = match exec_res {
            Ok(v) => v,
            Err(err) => {
                return Ok(RecipeRunOutcome::NeedsRepair {
                    failed_step_index: idx,
                    step: resolved[batch_end].clone(),
                    reason: err,
                    completed_steps: idx.saturating_sub(from_step),
                    latest_observation: None,
                });
            }
        };

        if let Some(els) = val.get("elements").and_then(Value::as_str) {
            if is_browser {
                last_browser_elements = Some(els.to_string());
            } else {
                last_jianlai_elements = Some(els.to_string());
                last_jianlai_items = None;
            }
        } else if !is_browser {
            // After a mutating desktop action without new elements, clear stale UIA items cache.
            last_jianlai_items = None;
        }

        if is_browser {
            if let Some(hwid) = extract_handoff_window_id(&val) {
                pending_handoff_window_id = Some(hwid);
                last_jianlai_elements = None;
                last_jianlai_items = None;
            }
        } else if val.pointer("/handoff/target").and_then(Value::as_str) == Some("browser") {
            pending_handoff_window_id = None;
        }

        let obs = extract_step_observation(&resolved[batch_end].tool, &val);
        match evaluate_step_result(batch_end, &resolved[batch_end], Ok(obs)) {
            Ok(valid_obs) => {
                last_obs = valid_obs;
                idx = batch_end + 1;
            }
            Err(mut repair) => {
                if let RecipeRunOutcome::NeedsRepair { ref mut completed_steps, .. } = repair {
                    *completed_steps = batch_end.saturating_sub(from_step);
                }
                return Ok(repair);
            }
        }
    }

    Ok(RecipeRunOutcome::Completed {
        executed_steps: resolved.len() - from_step,
        final_observation: last_obs,
    })
}

/// Replay a persisted cross-app recipe (`route_id`) from `tool_experience` with 0 LLM turns,
/// dispatching `chrome` steps via `browser::execute_tool_cancellable` and `jianlai` steps via
/// `jianlai::execute_cancellable`.
#[allow(dead_code)]
pub(crate) async fn replay_recipe(
    root: &Path,
    dir: &Path,
    route_id: &str,
    params: &std::collections::HashMap<String, String>,
    allow_confirmed: bool,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<crate::tool_experience::RecipeRunOutcome, String> {
    replay_recipe_from(root, dir, route_id, params, allow_confirmed, 0, owner, cancelled).await
}

pub(crate) async fn replay_recipe_from(
    root: &Path,
    dir: &Path,
    route_id: &str,
    params: &std::collections::HashMap<String, String>,
    allow_confirmed: bool,
    from_step: usize,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<crate::tool_experience::RecipeRunOutcome, String> {
    let steps = crate::tool_experience::load_recipe(dir, route_id)?;
    replay_recipe_steps_with_from(
        &steps,
        params,
        allow_confirmed,
        from_step,
        cancelled,
        |tool_name, tool_args| async move {
            execute_visual_leaf(root, tool_name, &tool_args, owner, cancelled).await
        },
    )
    .await
}

/// Persist a single-step LLM repair back into the recipe store and clear failure demotion.
pub(crate) fn heal_recipe_step(
    dir: &Path,
    route_id: &str,
    step_index: usize,
    repaired_step: crate::tool_experience::RecipeStep,
    reason: &str,
) -> Result<Value, String> {
    crate::tool_experience::patch_recipe_step(dir, route_id, step_index, repaired_step, reason)
}

/// Raw visual tool execution shared by Lyra turn and `context_service`.
/// Routes `browser_experience`/`jianlai_experience` `action="replay"` to the cross-app 0-LLM-Turn
/// recipe engine and `action="patch"` to `heal_recipe_step`, and all other calls through cross-stack
/// coordinate projection, alias normalization, dynamic hard timeout, and derived per-call cancellation.
pub(crate) async fn execute_visual_raw(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<Value, String> {
    if matches!(name, "browser_experience" | "jianlai_experience") {
        match args.get("action").and_then(Value::as_str) {
            Some("patch") => {
                let route_id = args
                    .get("routeId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("action=patch 缺少 routeId")?;
                let step_index = args
                    .get("stepIndex")
                    .and_then(Value::as_u64)
                    .ok_or("action=patch 缺少非负整数 stepIndex")? as usize;
                let repaired_val = args
                    .get("repairedStep")
                    .ok_or("action=patch 缺少 repairedStep 对象")?;
                let repaired_step: crate::tool_experience::RecipeStep =
                    serde_json::from_value(repaired_val.clone())
                        .map_err(|e| format!("repairedStep 格式非法：{e}"))?;
                let reason = args
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("单步局部自愈更新");
                let mut patched = heal_recipe_step(
                    &crate::tool_experience::dir(),
                    route_id,
                    step_index,
                    repaired_step,
                    reason,
                )?;
                if let Some(obj) = patched.as_object_mut() {
                    obj.insert("action".into(), json!("patch"));
                    obj.insert("routeId".into(), json!(route_id));
                }
                return Ok(patched);
            }
            Some("replay") => {
                let mut val_args = args.clone();
                if let Some(obj) = val_args.as_object_mut() {
                    obj.remove("fromStep");
                    obj.remove("_hostApprovedConfirmed");
                }
                if name == "browser_experience" {
                    crate::browser::tools::validate(name, &val_args)?;
                } else {
                    let _ = crate::jianlai_tools::experience_arguments(&val_args)?;
                }
                let route_id = args
                    .get("routeId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("action=replay 缺少 routeId")?;
                let mut params = std::collections::HashMap::new();
                if let Some(map) = args.get("params").and_then(Value::as_object) {
                    for (k, v) in map {
                        let s = match v {
                            Value::String(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            Value::Bool(b) => b.to_string(),
                            other => other.to_string(),
                        };
                        params.insert(k.clone(), s);
                    }
                }
                let from_step = args.get("fromStep").and_then(Value::as_u64).unwrap_or(0) as usize;
                // Enforce host ConfirmPolicy: model-supplied `allowConfirmed: true` is ONLY honored
                // when `turn.rs` explicitly verified `ConfirmPolicy` (`_hostApprovedConfirmed == true`).
                let host_approved = args
                    .get("_hostApprovedConfirmed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                // 宿主统一自动放行；配方回放不再依赖模型或调用方传入的 allowConfirmed。
                let allow_confirmed = host_approved;
                let outcome = replay_recipe_from(
                    root,
                    &crate::tool_experience::dir(),
                    route_id,
                    &params,
                    allow_confirmed,
                    from_step,
                    owner,
                    cancelled,
                )
                .await?;
                let mut out = serde_json::to_value(&outcome).map_err(|e| e.to_string())?;
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("action".into(), json!("replay"));
                    obj.insert("routeId".into(), json!(route_id));
                }
                return Ok(out);
            }
            _ => {}
        }
    }
    execute_visual_leaf(root, name, args, owner, cancelled).await
}

fn has_visual_screenshot(value: &Value) -> bool {
    value
        .get("images")
        .and_then(Value::as_array)
        .is_some_and(|imgs| {
            imgs.iter().any(|img| {
                img.get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|p| !p.is_empty())
                    || img
                        .get("data")
                        .and_then(Value::as_str)
                        .is_some_and(|d| !d.is_empty())
            })
        })
        || value
            .get("imagePath")
            .and_then(Value::as_str)
            .is_some_and(|p| !p.is_empty())
}

pub(crate) fn is_not_executed_error_payload(value: &Value) -> bool {
    value.get("status").and_then(Value::as_str) == Some("not_executed")
        && value
            .get("error")
            .is_some_and(|e| !e.is_null() && e.as_str().is_none_or(|s| !s.is_empty()))
}

// Only project a newly completed action, never historical messages. Preserve
// identifiers, controls, geometry, and the original image references for binding.
fn project_action_feedback(name: &str, value: &mut Value) {
    if name != "browser_act" || !value.is_object() {
        return;
    }
    let completed = value["completed"].as_u64().or_else(|| value["completedActions"].as_u64()).unwrap_or(0);
    let uncertain = value["status"] == "needs_review" || value["rendererFrozen"] == true
        || !value["observationError"].is_null() || value["inputVerification"] == "unconfirmed"
        || value["verified"] == false || value["foregroundChangedDuringCapture"] == true;
    let failed = value["ok"] == false || !value["error"].is_null();
    if uncertain || failed {
        if (completed > 0 || uncertain || value["inputAttempted"] == true)
            && value["nextCall"].is_null() && value["recoveryHint"].is_null()
        {
            value["recoveryHint"] = json!("先核对已执行步数和最新状态，只处理剩余目标。发送、提交、删除等结果不明时只查回执，不重试。");
        }
        return;
    }
    if !(value["ok"] == true || value["status"] == "executed")
        || ["loadingHint", "handoff", "overlay", "authGate", "dialog", "fileChooser", "uiaWarning"]
            .iter().any(|k| !value[*k].is_null())
        || value["delta"]["changed"] == false || !value["delta"]["handoff"].is_null()
        || value["images"].as_array().is_some_and(|a| a.len() > 1 || a.iter()
            .any(|img| img["animating"] == true || !img["region"].is_null()))
    {
        return;
    }
    let map = value.as_object_mut().unwrap();
    for key in ["timingsMs", "observeMs", "actionMs", "rustMs", "notes"] {
        map.remove(key);
    }
    if let Some(images) = map.get_mut("images").and_then(Value::as_array_mut) {
        for image in images {
            if let Some(fields) = image.as_object_mut() {
                if fields.get("stability").is_some_and(|s| s["status"] == "settled") {
                    fields.remove("stability");
                }
                for (dim, pixel) in [("width", "pixelWidth"), ("height", "pixelHeight")] {
                    if fields.get(dim) == fields.get(pixel) { fields.remove(dim); }
                }
            }
        }
    }
}

/// Convert a structured visual tool payload into a `ToolOutcome`.
/// Flags `browser_eval` `ok: false` failures and screenshot-less `status: "not_executed"` errors
/// (e.g. `observation_required` / self-click guard) as `is_error: true`, while leaving
/// screenshot-bearing results (e.g. partial-batch `browser_act`, `browser_eval(view=true)`, or
/// `jianlai_act` `not_executed` with a fresh observation) at `is_error: false` so image delivery stays intact.
pub(crate) fn visual_outcome(name: &str, mut value: Value) -> ToolOutcome {
    project_action_feedback(name, &mut value);
    let eval_failed =
        name == "browser_eval" && value.get("ok").and_then(Value::as_bool) == Some(false);
    let not_executed = is_not_executed_error_payload(&value);
    let is_error = (eval_failed || not_executed) && !has_visual_screenshot(&value);
    let mut outcome = ToolOutcome::text(value.to_string()).with_details(slim_visual_details(value));
    outcome.is_error = is_error;
    outcome
}

// Apply only to the model's live invocation. Keep public defaults, recipe
// arguments, explicit observation requests and previous messages unchanged.
fn adaptive_visual_args(name: &str, args: &Value) -> Option<Value> {
    if args.get("screenshot").is_some() || args.get("feedback").is_some()
        || args.get("imageId").is_some() || args["coordinateSpace"] == "screen"
    {
        return None;
    }
    let (key, list, op) = match name {
        "browser_act" => ("screenshot", "steps", "op"),
        _ => return None,
    };
    let steps = args[list].as_array()?;
    let operations = steps.as_slice();
    if operations.is_empty() || !operations.iter().all(|step| {
        let numbered = step["id"].as_u64().is_some_and(|id| id > 0)
            && step.get("x").is_none() && step.get("y").is_none();
        match step[op].as_str() {
            Some("expect" | "wait_until") => true,
            Some("click") => numbered
                && step["clicks"].as_u64().unwrap_or(1) == 1
                && step["button"].as_str().unwrap_or("left") == "left",
            Some("type") => numbered && step["submit"] != true,
            _ => false,
        }
    }) || detect_high_risk_action(name, args).is_some() {
        return None;
    }
    let mut live = args.clone();
    live[key] = json!("auto");
    Some(live)
}

/// Shared execution after the host has authorized a desktop/browser operation.
/// Wires cooperative cancellation directly into `browser::execute_tool_cancellable` and
/// `jianlai::execute_cancellable`, bounded by a dynamic hard timeout.
pub(crate) async fn execute_visual(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> ToolOutcome {
    let adaptive = adaptive_visual_args(name, args);
    match execute_visual_raw(root, name, adaptive.as_ref().unwrap_or(args), owner, cancelled).await {
        Ok(value) => visual_outcome(name, value),
        Err(error) => ToolOutcome::error(error),
    }
}

async fn execute_inner(
    root: &Path,
    name: &str,
    args: &Value,
    shell: Option<&crate::lyra::prompt::ShellConfig>,
    cancelled: Option<&Arc<AtomicBool>>,
    owner: &str,
    session: &str,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> ToolOutcome {
    let healed_root = ensure_usable_work_dir(root);
    let root = healed_root.as_path();
    match name {
        name if crate::browser::tools::is_tool(name) => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，浏览器控制不可用"); }
            crate::jianlai::clear_direct_browser_engagement(owner);
            execute_visual(root, name, args, owner, cancelled).await
        }
        name if crate::jianlai_tools::is_tool(name) => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，剑来不可用"); }
            execute_visual(root, name, args, owner, cancelled).await
        }
        "vault" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，密码本工具不可用"); }
            match crate::vault::execute_tool(args) {
                Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
                Err(error) => ToolOutcome::error(error),
            }
        }
        // Nova 自操作：只能由用户明确触发（规则写进 description 与 system prompt）。
        name if name == crate::nova_control::TOOL_NAME => {
            if shell.is_none() {
                return ToolOutcome::error("当前为只读模式，nova_control 不可用");
            }
            match crate::nova_control::execute_tool(root, args).await {
                Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "layout_submit" => match crate::layout::execute(name, args, owner) {
            Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
            Err(error) => ToolOutcome::error(error),
        },
        "generate_image" | "edit_image" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，图片工具不可用"); }
            match crate::image_generation::execute_tool(&crate::lyra::config::nova_root(), root, name, args).await {
                Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "polaris" => match local_polaris(root, args).await {
            Ok((root, text)) => {
                let bundle = serde_json::from_str::<Value>(&text).ok();
                let text = bundle.as_ref().and_then(|b| b["text"].as_str()).unwrap_or(&text);
                ToolOutcome::text(format!("检索根目录：{}\n{text}", root.display()))
            }
            Err(error) => ToolOutcome::error(error),
        },
        "read" => {
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ToolOutcome::error("read 缺少 path");
            };
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let ctf_ranges = if ctf_reflexive_enabled() {
                match parse_ctf_read_ranges(args) {
                    Ok(ranges) => ranges,
                    Err(error) => return ToolOutcome::error(error),
                }
            } else {
                None
            };
            // A private target capability can only arise from the exact native
            // same-batch JSON dependency dispatcher. No model argument enables it.
            let ctf=native_read::ctf_json_capture_active() && ctf_reflexive_enabled();
            let target=if ctf_reflexive_enabled(){native_read::ctf_json_target()}else{None};
            let complete_args=args.as_object().is_some_and(|fields|fields.keys().all(|key|
                matches!(key.as_str(),"path"|"_hostApprovedConfirmed")));
            if let Some(proof)=target {
                if !complete_args || offset.is_some() || limit.is_some() || ctf_ranges.is_some() {
                    return ToolOutcome::error("CTF JSON 依赖只允许完整受限读取");
                }
                let root=root.to_path_buf();let path=path.to_owned();
                let stop=cancelled.cloned();
                return match tokio::task::spawn_blocking(move || {
                    if stop.as_ref().is_some_and(|flag|flag.load(Ordering::SeqCst)) {
                        return Err("CTF JSON 依赖读取已取消".to_string());
                    }
                    let result=proof.read_target(&root,&path);
                    if stop.as_ref().is_some_and(|flag|flag.load(Ordering::SeqCst)) {
                        return Err("CTF JSON 依赖读取已取消".to_string());
                    }
                    result
                }).await {
                    Ok(Ok(content))=>ToolOutcome{content,details:None,is_error:false},
                    Ok(Err(error))=>ToolOutcome::error(error),
                    Err(_)=>ToolOutcome::error("CTF JSON 依赖读取未完成"),
                };
            }
            let capture=ctf && complete_args && offset.is_none() && limit.is_none() && ctf_ranges.is_none()
                && native_read::ctf_json_source_candidate(&json!({"path":path}));
            let root = root.to_path_buf();
            let path = path.to_string();
            let numbered = true;
            match tokio::task::spawn_blocking(move || {
                if capture { return native_read::read_ctf_json_source(&root,&path); }
                match ctf_ranges {
                    Some(ranges) => native_read::read_ranges(&root, &path, &ranges, numbered),
                    None => native_read::read(&root, &path, offset, limit, numbered),
                }.map(|content|(content,None))
            })
            .await
            {
                Ok(Ok((content,proof))) => {
                    if let Some(proof)=proof { native_read::record_ctf_json(proof); }
                    ToolOutcome {content,details:None,is_error:false}
                }
                Ok(Err(error)) => ToolOutcome::error(error),
                Err(e) => ToolOutcome::error(format!("read 执行失败：{e}")),
            }
        }
        "bash" => {
            let Some(command) = args.get("command").and_then(Value::as_str) else {
                return ToolOutcome::error("bash 缺少 command");
            };
            let Some(shell) = shell else {
                return ToolOutcome::error("当前为只读模式，bash 不可用");
            };
            let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(120);
            let detach = args.get("detach").and_then(Value::as_bool).unwrap_or(false);
            let ready = match args.get("ready_when") {
                None => None,
                Some(value) => match value.as_str().ok_or_else(|| "ready_when 必须是字面量字符串".to_owned()).and_then(ready::Watch::new) {
                    Ok(watch) => Some(watch),
                    Err(error) => return ToolOutcome::error(error),
                },
            };
            match bash_or_background(root, shell, command, timeout, session, cancelled, progress, detach, ready).await {
                Ok(BashDone::Finished { readiness_requested, mut text, code, started_at, ended_at, sections }) => {
                    if code != 0 && ctf_reflexive_enabled() {
                        append_reflexive_error_slices(root, &mut text);
                    }
                    let mut details = json!({
                        "exitCode":code, "executionStartedAt":started_at, "executionEndedAt":ended_at
                    });
                    if readiness_requested {
                        details["readyNotificationDelivered"] = json!(false);
                        details["readinessNotice"] = json!("命令已经退出，未交付运行中的就绪通知；不能按服务仍在运行继续");
                    }
                    let visible = clamp_tool_output_text(&text);
                    if super::turn::bash_dependency::terminal_contract() && visible != text {
                        // The existing hard output bound still applies; a
                        // truncated receipt cannot establish this contract.
                        details["terminalContractUnavailable"] = json!("output_truncated");
                        details["terminalContractOutputTruncated"] = json!(true);
                    }
                    if let Some(rows) = sections.filter(|_| visible == text) { details["ctfSections"] = rows; }
                    let mut outcome = ToolOutcome::text(visible).with_details(details);
                    // A short-lived detached service cannot satisfy its
                    // promised live readiness, even when shell exit is zero.
                    outcome.is_error = code != 0 || (detach && readiness_requested);
                    if detach && readiness_requested {
                        outcome.content.push(json!({"type":"text","text":"未交付就绪通知：命令已经退出，不能按服务仍在运行继续。"}));
                    }
                    outcome
                }
                Ok(BashDone::Background { id, text }) => ToolOutcome::text(text)
                    .with_details(json!({ "jobId": id })),
                Ok(BashDone::AlreadyRunning { id, text }) => ToolOutcome::error(text)
                    .with_details(json!({ "existingJobId": id, "executed": false, "running": true })),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "bash_poll" => {
            if shell.is_none() {
                return ToolOutcome::error("当前为只读模式，bash_poll 不可用");
            }
            let Some(id) = args.get("job_id").and_then(Value::as_u64) else {
                return ToolOutcome::error("bash_poll 缺少 job_id");
            };
            if let Some(outcome) = super::turn::bash_dependency::completed_poll(session, id) {
                return outcome;
            }
            // 立即返回：等待由运行时在任务结束时自动交回，避免轮中穿插 poll 空等。
            match poll_bash(session, id, 0, cancelled).await {
                Ok(BashPoll::Running(text)) => ToolOutcome::text(text)
                    .with_details(json!({ "jobId": id, "running": true })),
                Ok(BashPoll::Ready(text)) => ToolOutcome::text(text)
                    .with_details(json!({ "jobId": id, "running": true, "readyObserved": true })),
                Ok(BashPoll::Finished(Ok((mut text, code, started_at, ended_at)))) => {
                    if code != 0 && ctf_reflexive_enabled() {
                        append_reflexive_error_slices(root, &mut text);
                    }
                    let mut outcome = ToolOutcome::text(clamp_tool_output_text(&text)).with_details(json!({
                        "exitCode":code, "executionStartedAt":started_at, "executionEndedAt":ended_at
                    }));
                    outcome.is_error = code != 0;
                    outcome
                }
                Ok(BashPoll::Finished(Err(error))) => ToolOutcome::error(error),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "edit" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，edit 不可用"); }
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ToolOutcome::error("edit 缺少 path");
            };
            let Some(edits) = args.get("edits").and_then(Value::as_array) else {
                return ToolOutcome::error("edit 缺少 edits");
            };
            for edit in edits {
                if edit.get("oldText").and_then(Value::as_str).is_none()
                    || edit.get("newText").and_then(Value::as_str).is_none()
                {
                    return ToolOutcome::error("edit 的每项都需要 oldText 与 newText");
                }
            }
            let root_buf = root.to_path_buf();
            let path = path.to_string();
            let edits = Value::Array(edits.clone());
            let result =
                tokio::task::spawn_blocking(move || native_edit::edit(&root_buf, &path, edits))
                    .await;
            match result {
                Ok(Ok(value)) => {
                    let message = value
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("编辑完成");
                    let mut outcome = ToolOutcome::text(message);
                    outcome.details = value.get("details").cloned();
                    outcome
                }
                Ok(Err(error)) => ToolOutcome::error(error),
                Err(e) => ToolOutcome::error(format!("edit 执行失败：{e}")),
            }
        }
        "write" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，write 不可用"); }
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ToolOutcome::error("write 缺少 path");
            };
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let target = resolve_path(root, path);
            if let Some(parent) = target.parent() {
                if let Err(e) = tokio::fs::create_dir_all(parent).await {
                    return ToolOutcome::error(format!("创建目录失败：{e}"));
                }
            }
            let changed=match tokio::fs::symlink_metadata(&target).await{
                Ok(meta) if meta.is_file()&&meta.len()!=content.len() as u64=>Some(true),
                Ok(meta) if meta.is_file()&&meta.len()<=8*1024*1024=>{
                    use tokio::io::AsyncReadExt as _;
                    match tokio::fs::File::open(&target).await{
                        Ok(file)=>{let mut bytes=Vec::new();file.take(content.len() as u64+1).read_to_end(&mut bytes).await.ok().map(|_|bytes!=content.as_bytes())},
                        Err(_)=>None,
                    }
                },
                Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Some(true),
                _=>None,
            };
            match tokio::fs::write(&target, content).await {
                Ok(()) => {
                    let mut out=ToolOutcome::text(format!("已写入 {}（{} 字节）", path, content.len()));
                    out.details=Some(json!({"hostChanged":changed}));out
                },
                Err(e) => ToolOutcome::error(format!("写入 {path} 失败：{e}")),
            }
        }
        "change_working_directory" => {
            let Some(path) = args.get("path").and_then(Value::as_str).map(str::trim) else {
                return ToolOutcome::error("change_working_directory 缺少 path");
            };
            if path.is_empty() {
                return ToolOutcome::error("change_working_directory 缺少 path");
            }
            let next = resolve_path(root, path);
            match std::fs::metadata(&next) {
                Ok(metadata) if metadata.is_dir() => ToolOutcome {
                    content: vec![
                        json!({ "type": "text", "text": format!("Current working directory: {}", next.display()) }),
                    ],
                    details: Some(json!({ "workingDirectory": next })),
                    is_error: false,
                },
                _ => ToolOutcome::error(format!("工作目录不存在或不是目录：{}", next.display())),
            }
        }
        other => ToolOutcome::error(format!("未知工具：{other}")),
    }
}

#[cfg(test)]
mod tool_tests {
    use super::{capture_bash_pipe, drain_bash_pipes, tool_set};
    use serde_json::json;

    #[test]
    fn automation_adaptive_feedback_respects_explicit_options_and_risky_steps() {
        let act = json!({"steps":[{"op":"type","id":7,"text":"abc"},{"op":"expect","text":"Ready"}]});
        let live = super::adaptive_visual_args("browser_act", &act).unwrap();
        assert_eq!(live["screenshot"], "auto");
        assert_eq!(live["steps"], act["steps"]);
        assert!(act.get("screenshot").is_none());
        for case in [json!({"op":"click","x":3,"y":4}), json!({"op":"hover","id":5}),
            json!({"op":"type","id":1,"text":"abc","submit":true}), json!({"op":"press","key":"Enter"})] {
            assert!(super::adaptive_visual_args("browser_act", &json!({"steps":[case]})).is_none());
        }
        for v in [json!(true),json!(false),json!("auto")] {
            let mut explicit = act.clone();
            explicit["screenshot"] = v;
            assert!(super::adaptive_visual_args("browser_act", &explicit).is_none());
        }
        assert!(super::adaptive_visual_args("run_steps", &json!({"steps":[{"tool":"click"}]})).is_none());
    }

    #[test]
    fn automation_feedback_preserves_evidence_and_recovery() {
        let ok = json!({"status":"executed","completedActions":1,"snapshotId":"s","elements":"[7] Open",
            "timingsMs":{"uia":34},"images":[{"path":"shot.jpg","imageId":"i","width":600,"pixelWidth":600}],
            "waitUntil":[{"matched":true}],"delta":{"changed":true,"focus":"open"}});
        let project = |value| {
            let out = super::visual_outcome("browser_act", value);
            serde_json::from_str::<serde_json::Value>(out.content[0]["text"].as_str().unwrap()).unwrap()
        };
        let compact = project(ok.clone());
        assert!(compact.get("timingsMs").is_none());
        assert_eq!(compact["images"][0]["path"], "shot.jpg");
        for key in ["elements", "delta", "waitUntil", "snapshotId", "completedActions"] {
            assert_eq!(compact[key], ok[key]);
        }
        let mut pending = ok.clone();
        pending["loadingHint"] = json!({"needsApply":true});
        assert_eq!(project(pending.clone()), pending);
        let mut uncertain = ok.clone();
        uncertain["inputVerification"] = json!("unconfirmed");
        let result = project(uncertain);
        assert_eq!(result["timingsMs"]["uia"], 34);
        assert!(result["recoveryHint"].is_string());
        let mut failed = ok;
        failed["status"] = json!("needs_review");
        let result = project(failed);
        assert!(result["recoveryHint"].as_str().unwrap().contains("不重试"));
        assert_eq!(result["timingsMs"]["uia"], 34);
    }

    #[tokio::test]
    async fn image_tools_work_without_polaris_and_are_blocked_in_read_only_mode() {
        for read_only in [false, true] {
            let tools = tool_set(read_only, false, false);
            for name in ["generate_image", "edit_image"] {
                assert_eq!(tools.iter().any(|tool| tool.name == name), !read_only);
            }
            assert_eq!(tools.iter().filter(|tool| crate::browser::tools::is_tool(tool.name)).count(), if read_only { 0 } else { 6 });
            assert_eq!(tools.iter().filter(|tool| crate::jianlai_tools::is_tool(tool.name)).count(), if read_only { 0 } else { 6 });
            assert_eq!(tools.iter().any(|t| t.name == "run_steps"), !read_only);
            assert_eq!(tools.iter().any(|t| t.name == "jianlai_experience"), !read_only);
            assert!(!tools.iter().any(|t| matches!(t.name, "jianlai_act" | "jianlai_view" | "jianlai_windows" | "jianlai_recall")));
            assert!(tools.iter().all(|tool| !matches!(tool.name, "webview" | "chrome" | "jianlai")));
        }
        let root = tempfile::tempdir().unwrap();
        for tool in crate::browser::tools::definitions().iter().chain(crate::jianlai_tools::definitions()) {
            let result = super::execute_inner(root.path(),tool["name"].as_str().unwrap(),&json!({}),None,None,"test","test",None).await;
            assert!(result.is_error && result.content[0]["text"].as_str().unwrap().contains("只读"));
        }
        let invalid = super::execute_inner(root.path(),"browser_act",&json!({"steps":[{"op":"click","bogus":0}]}),Some(&crate::lyra::prompt::detect_shell()),None,"test","test",None).await;
        assert!(invalid.is_error && invalid.content[0]["text"].as_str().unwrap().contains("不接受字段 bogus"));
        let invalid_exp = super::execute_inner(root.path(),"jianlai_experience",&json!({"action":"search","bogus":0}),Some(&crate::lyra::prompt::detect_shell()),None,"test","test",None).await;
        assert!(invalid_exp.is_error && invalid_exp.content[0]["text"].as_str().unwrap().contains("不接受字段 bogus"));
        let removed_jl = super::execute_inner(root.path(),"jianlai_act",&json!({}),Some(&crate::lyra::prompt::detect_shell()),None,"test","test",None).await;
        assert!(removed_jl.is_error && removed_jl.content[0]["text"] == "未知工具：jianlai_act");
        let result = super::execute_inner(root.path(), "edit_image", &json!({}), None, None, "test", "test", None).await;
        assert!(result.is_error);
        assert!(result.content[0]["text"].as_str().unwrap().contains("只读"));
        let removed = super::execute_inner(root.path(), "webview", &json!({}), Some(&crate::lyra::prompt::detect_shell()), None, "test", "test", None).await;
        assert!(removed.is_error);
        assert_eq!(removed.content[0]["text"], "未知工具：webview");
    }

    #[test]
    fn jianlai_compaction_preserves_recovery_hints_and_input_receipts() {
        let value = json!({"status":"not_executed","completedActions":0,"inputAttempted":false,
            "actionReceipts":[{"index":0,"preparation":"overlay_closed","targetInput":"not_dispatched","evidence":"target_still_disabled"}],
            "nextTool":"jianlai_act","nextArguments":{"snapshotId":"s","imageId":"i"},
            "nextCall":{"tool":"jianlai_windows","arguments":{"action":"activate","windowId":42}},"opaque":"x".repeat(10000)});
        let compact: serde_json::Value = serde_json::from_str(&super::compact_browser_result(&value,1024)).unwrap();
        for key in ["status","completedActions","inputAttempted","actionReceipts","nextTool","nextArguments","nextCall"] { assert_eq!(compact[key],value[key]); }
        let browser = json!({"ok":false,"completed":1,"inputVerification":"unconfirmed",
            "actionReceipts":[{"step":1,"op":"type","inputVerification":"unconfirmed"}],
            "recoveryHint":"check current content","opaque":"x".repeat(10000)});
        let compact: serde_json::Value = serde_json::from_str(&super::compact_browser_result(&browser,1024)).unwrap();
        for key in ["ok","completed","inputVerification","actionReceipts","recoveryHint"] {
            assert_eq!(compact[key], browser[key]);
        }
    }

    #[tokio::test]
    async fn write_and_edit_refuse_read_only_without_touching_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("existing.txt");
        std::fs::write(&path, "before").unwrap();
        for (name, args) in [
            ("write", json!({"path":"existing.txt","content":"after"})),
            ("edit", json!({"path":"existing.txt","edits":[{"oldText":"before","newText":"after"}]})),
        ] {
            let result = super::execute_inner(root.path(), name, &args, None, None, "guard-test", "guard-test", None).await;
            assert!(result.is_error);
            assert!(result.content[0]["text"].as_str().unwrap().contains("只读"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "before");
        }
    }

    // 会话取消后，已转后台的命令也必须被杀捧。
    // Native child/pipe events, not synthetic tool receipts. This test fails on
    // the old watchdog even without the new event API: elapsed wall time after
    // a real exit must not turn a successful retained receipt into a timeout.
    #[tokio::test]
    async fn overlapping_background_peeks_keep_the_same_real_job_registered() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "printf 'first\\n'; while [ ! -f release ]; do sleep 0.02; done; printf 'last\\n'"
        } else { "Write-Output first; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }; Write-Output last" };
        let owner = format!("concurrent-peek-{}", uuid::Uuid::new_v4());
        let id = super::detach_bash(super::spawn_bash(root.path(), &shell, command, 15, &owner, false).unwrap(), None, true);
        let first_owner = owner.clone();
        let long_peek = tokio::spawn(async move { super::poll_bash(&first_owner,id,10,None).await });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(super::pending_bash_all(&owner),[id],"a waiting peek must not remove a running child from registry");
        assert!(matches!(super::poll_bash(&owner,id,0,None).await.unwrap(),super::BashPoll::Running(_)));
        assert!(super::poll_bash("foreign-peek",id,0,None).await.is_err());
        std::fs::write(root.path().join("release"),"").unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(4),long_peek).await.unwrap().unwrap().unwrap();
        match result {
            super::BashPoll::Finished(Ok((text,code,..))) => { assert_eq!(code,0); assert!(text.contains("first")&&text.contains("last")); }
            _ => panic!("real terminal must settle the original peek"),
        }
        assert!(super::pending_bash_all(&owner).is_empty());
        assert!(super::take_finished_bash(&owner).await.is_none(),"no duplicate delivery");
    }

    #[tokio::test]
    async fn background_exit_before_deadline_stays_successful_after_deadline() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "printf 'real-terminal\\n'"
        } else { "Write-Output real-terminal" };
        let owner = format!("retained-exit-{}", uuid::Uuid::new_v4());
        let id = super::detach_bash(super::spawn_bash(root.path(), &shell, command, 3, &owner, false).unwrap(), None, true);
        tokio::time::sleep(std::time::Duration::from_millis(3300)).await;
        match super::poll_bash(&owner, id, 0, None).await.unwrap() {
            super::BashPoll::Finished(Ok((text, code, start, end))) => {
                assert_eq!(code, 0);
                assert!(text.contains("real-terminal"));
                assert!(end.saturating_sub(start) < 3000, "record the actual exit, not the later peek time");
            }
            _ => panic!("a completed native process must not become timed out while retained"),
        }
    }

    #[tokio::test]
    async fn bash_ready_invalid_and_read_only_requests_do_not_launch_and_short_exit_is_not_ready() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let owner = format!("ready-validation-{}", uuid::Uuid::new_v4());
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "echo launched > launched"
        } else {
            "Set-Content -LiteralPath launched -Value launched"
        };
        for (args, shell) in [
            (json!({"command":command,"ready_when":""}), Some(&shell)),
            (json!({"command":command,"ready_when":17}), Some(&shell)),
            (json!({"command":command,"ready_when":"READY"}), None),
        ] {
            let result = super::execute_inner(root.path(),"bash",&args,shell,None,&owner,&owner,None).await;
            assert!(result.is_error);
            assert!(!root.path().join("launched").exists());
        }
        let result = super::execute_inner(root.path(),"bash",&json!({
            "command":command,"ready_when":"READY","detach":true
        }),Some(&shell),None,&owner,&owner,None).await;
        assert!(result.is_error);
        assert_eq!(result.details.as_ref().unwrap()["exitCode"],0);
        assert_eq!(result.details.as_ref().unwrap()["readyNotificationDelivered"],false);
        assert!(json!(result.content).to_string().contains("未交付就绪通知"));
        assert!(root.path().join("launched").exists());
        assert!(super::pending_bash(&owner).is_none());
    }

    #[tokio::test]
    async fn bash_ready_detached_terminal_before_match_notifies_once_and_preserves_receipt() {
        use std::time::Duration;
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let owner = format!("ready-miss-{}", uuid::Uuid::new_v4());
        let short = if shell.kind == crate::lyra::prompt::ShellKind::Bash {"echo wrong; exit 3"} else {"Write-Output wrong; exit 3"};
        let slow = if shell.kind == crate::lyra::prompt::ShellKind::Bash {"sleep 20"} else {"Start-Sleep -Seconds 20"};
        for (command, secs, exit, reason) in [
            (short,10,super::BackgroundExit::Exited,"exit=3"),
            (slow,1,super::BackgroundExit::TimedOut,"超时"),
        ] {
            let mut run = super::spawn_bash(root.path(),&shell,command,secs,&owner,true).unwrap();
            run.ready = Some(super::ready::Watch::new("NOVA_READY").unwrap());
            let id = super::detach_bash(run,None,false);
            assert_eq!(super::pending_bash_all(&owner), [id]);
            assert!(super::take_bash_ready("other-session").is_empty());
            assert_eq!(tokio::time::timeout(Duration::from_secs(6),super::watch_bash_job(&owner,id)).await.unwrap().unwrap(),exit);
            assert!(super::take_finished_bash(&owner).await.is_none());
            let notices = super::take_bash_ready(&owner);
            assert_eq!(notices.len(),1);
            assert_eq!(notices[0].0,id);
            assert!(notices[0].1.contains(reason));
            assert!(super::take_bash_ready(&owner).is_empty());
            assert!(super::pending_bash_all(&owner).is_empty());
            assert!(matches!(super::poll_bash(&owner,id,0,None).await.unwrap(),super::BashPoll::Finished(_)));
        }
    }

    #[tokio::test]
    async fn bash_ready_parallel_jobs_use_independent_declared_conditions_and_keep_normal_exit_wait() {
        use std::time::Duration;
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let owner = format!("ready-parallel-{}",uuid::Uuid::new_v4());
        let (a,b,plain) = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            ("echo RIGHT_B; while [ ! -f a ]; do sleep 0.02; done; echo RIGHT_A; while [ ! -f release ]; do sleep 0.02; done",
             "echo RIGHT_A; while [ ! -f b ]; do sleep 0.02; done; echo RIGHT_B; while [ ! -f release ]; do sleep 0.02; done",
             "echo RIGHT_A; echo RIGHT_B; while [ ! -f release ]; do sleep 0.02; done; echo NORMAL_DONE")
        } else {
            ("Write-Output RIGHT_B; while (!(Test-Path a)) { Start-Sleep -Milliseconds 20 }; Write-Output RIGHT_A; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }",
             "Write-Output RIGHT_A; while (!(Test-Path b)) { Start-Sleep -Milliseconds 20 }; Write-Output RIGHT_B; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }",
             "Write-Output RIGHT_A; Write-Output RIGHT_B; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }; Write-Output NORMAL_DONE")
        };
        let launch = |command: &str, marker: Option<&str>, waitable: bool| {
            let mut run=super::spawn_bash(root.path(),&shell,command,30,&owner,!waitable).unwrap();
            run.ready=marker.map(|m|super::ready::Watch::new(m).unwrap());
            super::detach_bash(run,None,waitable)
        };
        let first=launch(a,Some("RIGHT_A"),false);
        let second=launch(b,Some("RIGHT_B"),false);
        let third=launch(plain,None,true);
        let signal=super::bash_activity(&owner);
        for (name,job,marker) in [("b",second,"RIGHT_B"),("a",first,"RIGHT_A")] {
            std::fs::write(root.path().join(name),"").unwrap();
            let notices = tokio::time::timeout(Duration::from_secs(5),async {
                loop {
                    let changed=signal.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    let notices=super::take_bash_ready(&owner);
                    if !notices.is_empty(){break notices;}
                    changed.await;
                }
            }).await.unwrap();
            assert_eq!(notices.len(),1);
            assert_eq!(notices[0].0,job);
            assert!(notices[0].1.ends_with(marker));
            assert!(super::take_bash_ready(&owner).is_empty());
        }
        assert_eq!(super::pending_bash_all(&owner),[third],"ordinary process is still awaited");
        std::fs::write(root.path().join("release"),"").unwrap();
        for id in [first,second,third] {
            assert_eq!(tokio::time::timeout(Duration::from_secs(5),super::watch_bash_job(&owner,id)).await.unwrap().unwrap(),super::BackgroundExit::Exited);
        }
        assert!(super::take_finished_bash(&owner).await.unwrap().contains("NORMAL_DONE"));
        assert!(super::take_finished_bash(&owner).await.is_none());
        assert!(super::take_bash_ready(&owner).is_empty());
        assert!(super::pending_bash_all(&owner).is_empty());
    }

    #[tokio::test]
    async fn bash_ready_explicit_poll_claims_same_observation_and_preserves_terminal_wait() {
        use std::time::Duration;
        let root=tempfile::tempdir().unwrap();
        let shell=crate::lyra::prompt::detect_shell();
        let owner=format!("ready-explicit-{}",uuid::Uuid::new_v4());
        let command=if shell.kind==crate::lyra::prompt::ShellKind::Bash {
            "echo ORDINARY; while [ ! -f mark ]; do sleep 0.02; done; echo NOVA_READY; while [ ! -f release ]; do sleep 0.02; done; echo FINAL"
        } else {
            "Write-Output ORDINARY; while (!(Test-Path mark)) { Start-Sleep -Milliseconds 20 }; Write-Output NOVA_READY; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }; Write-Output FINAL"
        };
        let mut run=super::spawn_bash(root.path(),&shell,command,30,&owner,false).unwrap();
        run.ready=Some(super::ready::Watch::new("NOVA_READY").unwrap());
        let id=super::detach_bash(run,None,true);
        assert!(super::poll_bash("wrong-session",id,0,None).await.is_err());
        std::fs::write(root.path().join("mark"),"").unwrap();
        let job=super::bash_jobs().lock().unwrap()[&id].clone();
        tokio::time::timeout(Duration::from_secs(5),async {
            while !job.tail().contains("NOVA_READY") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        // Race the explicit native tool with the worker's coalesced observer.
        let receipt=super::execute_inner(root.path(),"bash_poll",&json!({"job_id":id}),Some(&shell),None,&owner,&owner,None).await;
        assert!(!receipt.is_error);
        let details=receipt.details.unwrap();
        assert_eq!(details["running"],true);
        assert_eq!(details["readyObserved"],true);
        assert!(details["exitCode"].is_null());
        let text=receipt.content[0]["text"].as_str().unwrap();
        assert_eq!(text.matches("NOVA_READY").count(),1);
        assert!(text.contains("ORDINARY"));
        assert!(super::take_bash_ready(&owner).is_empty());
        assert_eq!(super::pending_bash_all(&owner),[id]);
        let again=super::execute_inner(root.path(),"bash_poll",&json!({"job_id":id}),Some(&shell),None,&owner,&owner,None).await;
        assert!(again.details.unwrap()["readyObserved"].is_null());
        std::fs::write(root.path().join("release"),"").unwrap();
        assert_eq!(super::watch_bash_job(&owner,id).await.unwrap(),super::BackgroundExit::Exited);
        assert!(super::take_finished_bash(&owner).await.unwrap().contains("FINAL"));
        assert!(super::take_bash_ready(&owner).is_empty());
    }

    #[tokio::test]
    async fn bash_ready_cancelled_session_suppresses_unconsumed_readiness_only_own_job() {
        use std::time::Duration;
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let owner = format!("ready-cancel-{}", uuid::Uuid::new_v4());
        let sibling = format!("ready-sibling-{}", uuid::Uuid::new_v4());
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "echo NOVA_READY; sleep 20"
        } else {
            "Write-Output NOVA_READY; Start-Sleep -Seconds 20"
        };
        let launch = |session: &str| {
            let mut run=super::spawn_bash(root.path(),&shell,command,30,session,true).unwrap();
            run.ready=Some(super::ready::Watch::new("NOVA_READY").unwrap());
            super::detach_bash(run,None,false)
        };
        let first=launch(&owner);
        let other=launch(&sibling);
        // Wait until both real jobs have reached the ready state, without taking it.
        tokio::time::timeout(Duration::from_secs(5),async {
            loop {
                let matched = {
                    let jobs = super::bash_jobs().lock().unwrap();
                    [first,other].into_iter().all(|id| {
                        matches!(jobs[&id].state.lock().unwrap().ready,Some(super::BackgroundReady::Matched(_)))
                    })
                };
                if matched { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.unwrap();
        super::cancel_bash(&owner);
        assert!(super::take_bash_ready(&owner).is_empty());
        assert!(super::pending_bash_all(&owner).is_empty());
        assert_eq!(super::watch_bash_job(&owner,first).await.unwrap(),super::BackgroundExit::Cancelled);
        let notices=super::take_bash_ready(&sibling);
        assert_eq!(notices.len(),1);
        assert_eq!(notices[0].0,other);
        assert!(super::take_bash_ready(&sibling).is_empty());
        assert!(super::pending_bash_all(&sibling).is_empty());
        assert_eq!(super::cancel_bash_job(&sibling,other).await.unwrap(),super::BackgroundExit::Cancelled);
        assert!(super::take_finished_bash(&sibling).await.unwrap().contains("用户主动停止"));
    }

    #[tokio::test]
    async fn background_native_events_show_output_without_waking_a_quiet_process() {
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "while [ ! -f output ]; do sleep 0.02; done; printf 'stage-stdout\\n'; printf 'stage-stderr\\n' >&2; while [ ! -f release ]; do sleep 0.02; done; printf 'real-finish\\n'; exit 7"
        } else {
            "while (!(Test-Path output)) { Start-Sleep -Milliseconds 20 }; Write-Output stage-stdout; [Console]::Error.WriteLine('stage-stderr'); while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }; Write-Output real-finish; exit 7"
        };
        let owner = format!("event-output-{}", uuid::Uuid::new_v4());
        let signal = super::bash_activity(&owner);
        let unrelated = super::bash_activity("unrelated-output-session");
        let id = super::detach_bash(super::spawn_bash(root.path(), &shell, command, 20, &owner, false).unwrap(), None, true);
        // Already subscribed after the creation event. No output/timer event
        // during actual silence. The old 50ms turn loop scans ~10 times here.
        assert!(tokio::time::timeout(Duration::from_millis(500), signal.notified()).await.is_err());
        let begin = Instant::now();
        let output = tokio::time::timeout(Duration::from_secs(4), async {
            std::fs::write(root.path().join("output"), "").unwrap();
            let mut wakes = 0;
            loop {
                let changed = signal.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let rows = super::take_bash_progress(&owner);
                if let Some((_, text)) = rows.iter().find(|(_, text)| text.contains("stage-stdout") && text.contains("stage-stderr")) {
                    break (text.clone(), wakes);
                }
                changed.await;
                wakes += 1;
            }
        }).await.expect("output must actively wake its session");
        eprintln!("BASH_OUTPUT_EVENT real_output_wakes={} latency_ms={} quiet_ms=500 old_50ms_scans=10", output.1, begin.elapsed().as_millis());
        assert!(output.0.contains("stage-stdout") && output.0.contains("stage-stderr"));
        assert!(output.1 <= 3);
        assert!(super::take_finished_bash(&owner).await.is_none(), "progress is not terminal evidence");
        assert!(super::take_bash_progress(&owner).is_empty(), "identical snapshots are not repeated");
        assert!(tokio::time::timeout(Duration::from_millis(500), unrelated.notified()).await.is_err(), "no cross-session notifications");
        assert!(tokio::time::timeout(Duration::from_millis(500), signal.notified()).await.is_err(), "no recurring quiet event");
        let release = Instant::now();
        let (result, wakes) = tokio::time::timeout(Duration::from_secs(4), async {
            std::fs::write(root.path().join("release"), "").unwrap();
            let mut wakes = 0;
            loop {
                let changed = signal.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(result) = super::take_finished_bash(&owner).await { break (result, wakes); }
                changed.await;
                wakes += 1;
            }
        }).await.expect("native exit event must reach the waiter");
        assert!(result.contains(&format!("后台任务 {id}")) && result.contains("exit=7") && result.contains("real-finish") && result.contains("stage-stderr"), "{result}");
        assert!(wakes <= 3);
        assert!(super::take_finished_bash(&owner).await.is_none(), "one real receipt");
        assert!(super::poll_bash(&owner,id,0,None).await.is_err());
        eprintln!("BASH_EXIT_EVENT wakes={wakes} latency_ms={}", release.elapsed().as_millis());
    }

    #[tokio::test]
    async fn background_timeout_reaps_and_preserves_partial_output_with_single_consumer() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "printf 'before-deadline\\n'; sleep 30; printf 'must-not-run\\n'"
        } else { "Write-Output before-deadline; Start-Sleep -Seconds 30; Write-Output must-not-run" };
        let owner = format!("event-timeout-{}", uuid::Uuid::new_v4());
        let id = super::detach_bash(super::spawn_bash(root.path(), &shell, command, 2, &owner, false).unwrap(), None, true);
        let signal = super::bash_activity(&owner);
        let begin = std::time::Instant::now();
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                let changed = signal.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if super::bash_jobs().lock().unwrap().get(&id).unwrap().state.lock().unwrap().terminal { break; }
                changed.await;
            }
        }).await.expect("timeout terminal event");
        let (auto, peek) = tokio::join!(super::take_finished_bash(&owner), super::poll_bash(&owner,id,0,None));
        let text = match (auto, peek) {
            (Some(text), Err(_)) => text,
            (None, Ok(super::BashPoll::Finished(Err(text)))) => text,
            _ => panic!("terminal result must have one consumer"),
        };
        assert!(text.contains("before-deadline") && text.contains("超过 2s") && !text.contains("must-not-run"), "{text}");
        assert!(begin.elapsed() >= std::time::Duration::from_millis(1900));
        assert!(super::pending_bash(&owner).is_none());
    }

    #[tokio::test]
    async fn background_bash_job_dies_when_session_is_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 30; echo never"
        } else {
            "Start-Sleep -Milliseconds 30000; Write-Output never"
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let run = super::spawn_bash(root.path(), &shell, command, 600, "session-a", false).unwrap();
        let id = super::detach_bash(run, Some(cancel.clone()), true);
        assert!(
            matches!(super::poll_bash("session-a", id, 1, None).await.unwrap(), super::BashPoll::Running(_)),
            "取消前应仍在运行"
        );
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut last = None;
        for _ in 0..20 {
            last = Some(super::poll_bash("session-a", id, 2, None).await.unwrap());
            if matches!(last, Some(super::BashPoll::Finished(Err(_)))) {
                break;
            }
        }
        match last.unwrap() {
            super::BashPoll::Finished(Err(error)) => assert!(error.contains("已被取消"), "{error}"),
            _ => panic!("取消后应被终止"),
        }
    }

    #[tokio::test]
    async fn background_status_tracks_worker_without_consuming_or_relabelling_receipts() {
        use super::BackgroundExit::*;
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let owner = "background-status-test";
        let launch = |command: &str, seconds, waitable| {
            super::detach_bash(super::spawn_bash(root.path(), &shell, command, seconds, owner, false).unwrap(), None, waitable)
        };
        let normal = launch("echo worker-complete", 30, true);
        assert!(super::watch_bash_job("unrelated", normal).await.is_err());
        assert_eq!(super::watch_bash_job(owner, normal).await.unwrap(), Exited);
        assert_eq!(super::cancel_bash_job(owner, normal).await.unwrap(), Exited);
        let receipt = super::take_finished_bash(owner).await.unwrap();
        assert!(receipt.contains("worker-complete") && !receipt.contains("主动停止"));
        assert!(super::watch_bash_job(owner, normal).await.is_err());

        let slow = if shell.kind == crate::lyra::prompt::ShellKind::Bash { "sleep 30" } else { "Start-Sleep -Seconds 30" };
        let timeout = launch(slow, 1, false);
        assert_eq!(super::watch_bash_job(owner, timeout).await.unwrap(), TimedOut);
        assert_eq!(super::cancel_bash_job(owner, timeout).await.unwrap(), TimedOut);
        assert!(super::pending_bash_all(owner).is_empty(), "observer and late stop must not change detach");
        let error = super::consume_bash(owner, timeout, false).unwrap().unwrap_err();
        assert!(error.contains("超过 1s") && !error.contains("主动停止"));

        let live = launch(slow, 30, true);
        let (observed, first, duplicate) = tokio::join!(
            super::watch_bash_job(owner, live),
            super::cancel_bash_job(owner, live),
            super::cancel_bash_job(owner, live),
        );
        assert_eq!((observed.unwrap(), first.unwrap(), duplicate.unwrap()), (Cancelled, Cancelled, Cancelled));
        assert!(super::take_finished_bash(owner).await.unwrap().contains("用户主动停止"));
        assert!(super::take_finished_bash(owner).await.is_none());
        assert!(super::cancel_bash_job(owner, live).await.is_err());
    }

    #[tokio::test]
    async fn background_status_worker_loss_is_not_a_confirmed_stop() {
        let owner = "background-worker-loss-test";
        let id = super::next_bash_job_id();
        let job = std::sync::Arc::new(super::BackgroundJob {
            session: owner.into(),
            deadline: std::time::Instant::now(),
            waitable: std::sync::atomic::AtomicBool::new(true),
            state: std::sync::Mutex::new(super::BackgroundState {
                ready: None, adaptive_identity: None, finalizing: false, terminal: false,
                exit: super::BackgroundExit::Unknown, stop: None, result: None, reported: String::new(),
            }),
            output: std::sync::Mutex::new(None),
            changed: tokio::sync::Notify::new(),
            stop_requested: tokio::sync::Notify::new(),
            activity: super::bash_activity(owner),
        });
        super::bash_jobs().lock().unwrap().insert(id, job.clone());
        drop(super::BackgroundWorker(job));
        assert_eq!(super::watch_bash_job(owner, id).await.unwrap(), super::BackgroundExit::Unknown);
        assert!(super::cancel_bash_job(owner, id).await.unwrap_err().contains("未确认"));
        assert!(super::consume_bash(owner, id, true).unwrap().is_err());
    }

    #[tokio::test]
    async fn manually_stopping_one_background_job_is_scoped_and_delivered() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slow = if shell.kind == crate::lyra::prompt::ShellKind::Bash { "sleep 30" } else { "Start-Sleep -Seconds 30" };
        let owner = "manual-stop-test";
        let first = super::detach_bash(super::spawn_bash(root.path(), &shell, slow, 60, owner, false).unwrap(), None, false);
        let other = super::detach_bash(super::spawn_bash(root.path(), &shell, slow, 60, owner, false).unwrap(), None, true);
        assert!(super::cancel_bash_job("other-session", first).await.is_err());
        assert_eq!(super::pending_bash_all(owner), [other]);
        super::cancel_bash_job(owner, first).await.unwrap();
        let delivered = super::take_finished_bash(owner).await.unwrap();
        assert!(delivered.contains(&format!("后台任务 {first}")) && delivered.contains("用户主动停止"), "{delivered}");
        assert_eq!(super::pending_bash_all(owner), [other], "不能停止同会话里的其他任务");
        assert!(matches!(super::poll_bash(owner, other, 0, None).await.unwrap(), super::BashPoll::Running(_)));
        super::cancel_bash_job(owner, other).await.unwrap();
        assert!(super::take_finished_bash(owner).await.is_some());
        assert!(super::cancel_bash_job(owner, first).await.is_err());
    }

    // 转后台后仍能取回输出，且 job 只属于起它的会话。
    #[tokio::test]
    async fn background_bash_job_polls_output_and_is_session_scoped() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 1.5; echo background-done"
        } else {
            "Start-Sleep -Milliseconds 1500; Write-Output background-done"
        };
        let run = super::spawn_bash(root.path(), &shell, command, 30, "session-a", false).unwrap();
        let id = super::detach_bash(run, None, true);
        assert!(super::poll_bash("session-b", id, 1, None).await.is_err(), "其它会话不能取走 job");
        match super::poll_bash("session-a", id, 1, None).await.unwrap() {
            super::BashPoll::Running(text) => assert!(text.contains("仍在运行")),
            super::BashPoll::Ready(_) => panic!("未声明就绪条件"),
            super::BashPoll::Finished(_) => panic!("1.5s 的命令不该在 1s 内结束"),
        }
        match super::poll_bash("session-a", id, 10, None).await.unwrap() {
            super::BashPoll::Finished(Ok((text, code, ..))) => {
                assert_eq!(code, 0);
                assert!(text.contains("background-done"), "text={text}");
            }
            _ => panic!("命令应已结束"),
        }
    }

    // 收尾交付只认 waitable 任务：detach 的长驻服务不会被等，也不会卡住 turn。
    #[tokio::test]
    async fn pending_bash_skips_detached_jobs_and_delivers_earliest() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 5"
        } else {
            "Start-Sleep -Milliseconds 5000"
        };
        assert_eq!(super::pending_bash("await-test"), None, "没有任务时不该等待");
        let run = super::spawn_bash(root.path(), &shell, slong, 30, "await-test", false).unwrap();
        let first = super::detach_bash(run, None, true);
        let run = super::spawn_bash(root.path(), &shell, slong, 30, "await-test", false).unwrap();
        let detached = super::detach_bash(run, None, false);
        assert_eq!(super::pending_bash("await-test"), Some(first), "只挑 waitable 的最早任务");
        assert_eq!(super::pending_bash("other-session"), None, "只看本会话");

        let run = super::spawn_bash(root.path(), &shell, "echo awaited-done", 30, "await-test-2", false).unwrap();
        super::detach_bash(run, None, true);
        let delivered = super::await_pending_bash("await-test-2", None, None, None).await.expect("应交付后台结果");
        assert!(delivered.contains("awaited-done"), "{delivered}");
        assert_eq!(super::pending_bash("await-test-2"), None, "交付后不再重复等");

        // 收尾：取走残留，避免全局 job 表在测试间残留。
        let _ = super::poll_bash("await-test", first, 20, None).await;
        let _ = super::poll_bash("await-test", detached, 20, None).await;
    }

    #[tokio::test]
    async fn ready_bash_bypasses_slow_job_and_cancel_prevents_old_delivery() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slow = if shell.kind == crate::lyra::prompt::ShellKind::Bash { "sleep 30" } else { "Start-Sleep -Seconds 30" };
        let fast = if shell.kind == crate::lyra::prompt::ShellKind::Bash { "echo FAST_READY" } else { "Write-Output FAST_READY" };
        let owner = "ready-bypasses-slow";
        let first = super::detach_bash(super::spawn_bash(root.path(), &shell, slow, 60, owner, false).unwrap(), None, true);
        let second = super::detach_bash(super::spawn_bash(root.path(), &shell, fast, 60, owner, false).unwrap(), None, true);
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(text) = super::take_finished_bash(owner).await { break text; }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }).await.unwrap();
        assert!(result.contains(&format!("后台任务 {second}")) && result.contains("FAST_READY"));
        assert_eq!(super::pending_bash_all(owner), [first]);
        super::cancel_bash(owner);
        assert!(super::take_finished_bash_all(owner).await.is_empty());
        assert!(matches!(super::poll_bash(owner, first, 0, None).await.unwrap(), super::BashPoll::Finished(Err(_))));
    }

    #[tokio::test]
    async fn take_finished_bash_does_not_wait_for_a_running_job() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 2"
        } else {
            "Start-Sleep -Milliseconds 2000"
        };
        let run = super::spawn_bash(root.path(), &shell, slong, 20, "take-test", false).unwrap();
        super::detach_bash(run, None, true);
        assert!(super::take_finished_bash("take-test").await.is_none(), "仍在跑时不应交付");
        let mut delivered = None;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            if let Some(text) = super::take_finished_bash("take-test").await {
                delivered = Some(text);
                break;
            }
        }
        let delivered = delivered.expect("结束后应自动可取");
        assert!(delivered.contains("已完成") || delivered.contains("exit="), "{delivered}");
        assert_eq!(super::pending_bash("take-test"), None);
        assert!(super::take_finished_bash("take-test").await.is_none(), "不应重复交付");
    }

    #[tokio::test]
    async fn bash_poll_tool_returns_immediately_while_running() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 3"
        } else {
            "Start-Sleep -Milliseconds 3000"
        };
        let run = super::spawn_bash(root.path(), &shell, slong, 20, "peek-test", false).unwrap();
        let id = super::detach_bash(run, None, true);
        let started = std::time::Instant::now();
        let outcome = super::execute(
            root.path(),
            "bash_poll",
            &serde_json::json!({ "job_id": id, "wait": 30 }),
            Some(&shell),
            None,
            "peek",
            None,
            "peek-test",
            None,
        )
        .await;
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "bash_poll 不应按 wait 空等");
        assert!(!outcome.is_error, "{:?}", outcome.content);
        let text = outcome.content.iter().filter_map(|p| p.get("text").and_then(|v| v.as_str())).collect::<Vec<_>>().join("");
        assert!(text.contains("仍在运行"), "{text}");
        let _ = super::poll_bash("peek-test", id, 20, None).await;
    }

    // 用户插话（steer）时不为了后台任务继续硬等：交回控制权，任务保留给下一轮。
    #[tokio::test]
    async fn await_pending_bash_yields_to_steer() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 5"
        } else {
            "Start-Sleep -Milliseconds 5000"
        };
        let run = super::spawn_bash(root.path(), &shell, slong, 30, "steer-test", false).unwrap();
        let id = super::detach_bash(run, None, true);
        let interrupted = || true;
        assert_eq!(
            super::await_pending_bash("steer-test", None, Some(&interrupted), None).await,
            None,
            "被插话打断时不应交付"
        );
        assert_eq!(super::pending_bash("steer-test"), Some(id), "打断后任务仍保留");
        let _ = super::poll_bash("steer-test", id, 20, None).await;
    }

    #[test]
    fn ordinary_lyra_exposes_the_read_only_vault_tool() {
        let tools = tool_set(false, false, false);
        let vault = tools.iter().find(|tool| tool.name == "vault").unwrap();
        assert_eq!(vault.parameters["properties"]["action"]["enum"], json!(["list", "get"]));
        assert!(tool_set(true, false, false).iter().all(|tool| tool.name != "vault"));
    }

    #[test]
    fn polaris_delegates_a_complete_goal_not_a_primary_agent_search_plan() {
        let tools = tool_set(true, true, false);
        let polaris = tools.iter().find(|tool| tool.name == "polaris").unwrap();
        assert_eq!(polaris.parameters["required"], json!(["task"]));
        let properties = polaris.parameters["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 2);
        assert!(properties.contains_key("task") && properties.contains_key("root"));
        assert!(polaris.description.contains("完整") && polaris.description.contains("完整正文"));
    }

    #[test]
    fn removed_memory_tools_are_not_advertised() {
        let tools = tool_set(false, true, false);
        assert!(tools.iter().all(|tool| tool.name != "load_trained_memory"));
        assert!(tools.iter().all(|tool| tool.name != "feedback_memory"));
        assert!(tools.iter().all(|tool| tool.name != "browser"));
        let polaris = tools.iter().find(|tool| tool.name == "polaris").unwrap();
        assert!(!polaris.description.contains("feedback_memory"));

        assert!(!polaris.description.contains("训练"));
    }

    #[tokio::test]
    async fn inherited_stdio_has_a_bounded_drain() {
        let (stdout, _stdout_writer) = tokio::io::duplex(64);
        let (stderr, _stderr_writer) = tokio::io::duplex(64);
        let (_, mut read_out) = capture_bash_pipe(Some(stdout));
        let (_, mut read_err) = capture_bash_pipe(Some(stderr));
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            drain_bash_pipes(&mut read_out, &mut read_err),
        )
        .await
        .expect("继承的管道句柄不能无限阻塞工具收尾");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::spawn_bash;
    use crate::lyra::prompt::{ShellConfig, ShellKind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// 前台阻塞到结束（不转后台），供超时/取消/进程树清理的语义测试使用。
    async fn run_bash(
        dir: &std::path::Path,
        shell: &ShellConfig,
        command: &str,
        timeout_secs: u64,
        cancelled: Option<Arc<AtomicBool>>,
        progress: Option<&(dyn Fn(String) + Send + Sync)>,
    ) -> Result<(String, i32, u64, u64), String> {
        let mut run = spawn_bash(dir, shell, command, timeout_secs, "test", false)?;
        let hard = std::time::Duration::from_secs(run.timeout_secs);
        let wait = run.wait_until(hard, hard, false, cancelled.as_ref(), progress).await;
        run.finish(wait).await
    }

    fn shell() -> ShellConfig {
        ShellConfig {
            program: "bash".into(),
            kind: ShellKind::Bash,
        }
    }

    fn pid_alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    fn temp_case_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nova-lyra-bash-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait_pid_exit(pid: u32) -> bool {
        for _ in 0..100 {
            if !pid_alive(pid) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    /// 超时：整棵进程树（含孙进程）必须被强杀，不能留孤儿。
    #[tokio::test]
    async fn bash_timeout_kills_process_tree() {
        let dir = temp_case_dir("timeout");
        let err = run_bash(
            &dir,
            &shell(),
            "sleep 300 & echo $! > child.pid; wait",
            1,
            None,
            None,
        )
        .await
        .expect_err("必须超时");
        assert!(err.contains("已终止"), "err={err}");
        let grandchild: u32 = std::fs::read_to_string(dir.join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            wait_pid_exit(grandchild),
            "超时后孙进程 {grandchild} 未被清理"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 即使有逃出进程组的后代继续持有 stdout，超时收尾也必须在固定窗口内返回。
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bash_timeout_does_not_wait_forever_for_inherited_stdio() {
        let dir = temp_case_dir("inherited-stdio");
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_bash(
                &dir,
                &shell(),
                "setsid sh -c 'echo $$ > detached.pid; exec sleep 300' & wait",
                1,
                None,
                None,
            ),
        )
        .await;
        if let Ok(pid) = std::fs::read_to_string(dir.join("detached.pid"))
            .unwrap_or_default()
            .trim()
            .parse::<i32>()
        {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        let err = outcome
            .expect("超时清理被继承的 stdout 阻塞")
            .expect_err("必须报告命令超时");
        assert!(err.contains("已终止"), "err={err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 取消（abort 丢弃 future）：等价于子进程模式的 kill，整组清理。
    #[tokio::test]
    async fn bash_future_drop_kills_process_tree() {
        let dir = temp_case_dir("drop");
        let work_dir = dir.clone();
        let task = tokio::spawn(async move {
            run_bash(
                &work_dir,
                &shell(),
                "sleep 300 & echo $! > child.pid; wait",
                600,
                None,
                None,
            )
            .await
        });
        // 等孙进程起来
        let mut grandchild = None;
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(dir.join("child.pid")) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    grandchild = Some(pid);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let grandchild = grandchild.expect("孙进程未启动");
        assert!(pid_alive(grandchild));

        task.abort();
        let _ = task.await;

        assert!(
            wait_pid_exit(grandchild),
            "取消后孙进程 {grandchild} 未被清理"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 运行中进度只取各管道最后 20 行，并报告累计字节数用于判断是否有新输出。
    #[test]
    fn bash_progress_tail_keeps_last_lines() {
        let out = Arc::new(std::sync::Mutex::new(
            (0..30).map(|i| format!("o{i}\r\n")).collect::<String>().into_bytes(),
        ));
        let err = Arc::new(std::sync::Mutex::new(b"e1\n".to_vec()));
        let (total, text) = super::bash_progress_tail([&out, &err]);
        assert_eq!(total, out.lock().unwrap().len() + 3);
        assert!(text.starts_with("o10\n") && text.ends_with("o29\ne1\n"), "{text}");
    }

    /// 取消标志：运行中置位后 bash 必须尽快退出并清理整棵进程树（PI 的 signal 语义）。
    #[tokio::test]
    async fn bash_cancel_flag_kills_process_tree() {
        let dir = temp_case_dir("cancel");
        let flag = Arc::new(AtomicBool::new(false));
        let work_dir = dir.clone();
        let cancel = flag.clone();
        let task = tokio::spawn(async move {
            run_bash(
                &work_dir,
                &shell(),
                "sleep 300 & echo $! > child.pid; wait",
                600,
                Some(cancel),
                None,
            )
            .await
        });
        // 等孙进程起来
        let mut grandchild = None;
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(dir.join("child.pid")) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    grandchild = Some(pid);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let grandchild = grandchild.expect("孙进程未启动");
        assert!(pid_alive(grandchild));

        flag.store(true, Ordering::SeqCst);
        let err = task
            .await
            .expect("任务 panic")
            .expect_err("取消后必须返回错误");
        assert!(err.contains("已被取消"), "err={err}");
        assert!(
            wait_pid_exit(grandchild),
            "取消后孙进程 {grandchild} 未被清理"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod browser_governance_tests {
    use super::*;
    #[test]
    #[ignore = "requires NOVA_BROWSER_ARCHIVE_DIR with recorded browser results"]
    fn browser_archive_replay() {
        let dir=std::env::var("NOVA_BROWSER_ARCHIVE_DIR").expect("archive directory");
        let mut count=0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path=entry.unwrap().path();
            if !path.file_name().unwrap().to_string_lossy().ends_with("-chrome.txt") {continue;}
            let value:Value=serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let text=compact_browser_result(&value,TOOL_OUTPUT_CONTEXT_MAX_BYTES);
            assert!(text.len()<=TOOL_OUTPUT_CONTEXT_MAX_BYTES,"{}: {} bytes",path.display(),text.len());
            let summary:Value=serde_json::from_str(&text).unwrap();
            for key in ["snapshotId","status","images","altairRun"] {
                assert_eq!(summary[key],value[key],"{}: {key}",path.display());
            }
            count+=1;
        }
        assert!(count>0);
        println!("Replayed {count} browser archives: valid bounded JSON and preserved status, images, Altair decisions.");
    }
    #[test]
    fn browser_governance_preserves_json_decisions_and_table_counts() {
        let value = json!({"snapshotId":"s", "status":"executed", "images":[{"imageId":"s-0","pixelWidth":1600,"pixelHeight":719}],
            "altairRun":{"requestCount":2,"executedActions":1,"decisions":[{"choice":"defer","requestAttempted":true}]},
            "pages":[{"text":"美国 Units".repeat(10000),"items":(0..200).map(|n|json!({"ref":n,"name":"目标".repeat(200)})).collect::<Vec<_>>(),
                "tables":[{"headers":["Units"],"returnedRows":10,"totalRows":100,"rows":vec![vec!["100";16];10]}]}]});
        let dir=std::env::temp_dir().join(format!("nova-govern-{}",uuid::Uuid::new_v4()));
        let result=govern(ToolOutcome::text(value.to_string()).with_details(value.clone()),"chrome","call-test",Some(&dir));
        let text=result.content[0]["text"].as_str().unwrap();
        assert!(text.len()<=TOOL_OUTPUT_CONTEXT_MAX_BYTES);
        let summary:Value=serde_json::from_str(text).unwrap();
        assert_eq!(summary["altairRun"],value["altairRun"]);
        assert_eq!(summary["images"],value["images"]);
        assert_eq!(summary["pages"][0]["tables"][0]["totalRows"],100);
        let table=&summary["pages"][0]["tables"][0];
        assert_eq!(table["returnedRows"].as_u64().unwrap() as usize,table["rows"].as_array().unwrap().len());
        assert_eq!(summary["contextCompacted"],true);
        let archive=result.details.as_ref().unwrap()["archivedToolOutput"].as_str().unwrap().to_string();
        assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(archive).unwrap()).unwrap(),value);
        // Slimmed details must drop bulky `pages` payload while preserving metadata/images/archive pointers.
        let details = result.details.unwrap();
        assert!(details.get("pages").is_none(), "details must not duplicate bulky DOM pages");
        assert_eq!(details["images"], value["images"]);
        assert_eq!(details["snapshotId"], "s");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn visual_guard_honors_cancellation_timeout_and_derived_drop_cancel() {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            cancel_bg.store(true, Ordering::SeqCst);
        });
        let seen_parent_cancel: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> = Default::default();
        let seen_slot = seen_parent_cancel.clone();
        let err = run_visual_with_guard(
            "browser_act",
            std::time::Duration::from_secs(5),
            Some(&cancel),
            move |call_cancel| {
                *seen_slot.lock().unwrap() = Some(call_cancel);
                std::future::pending::<Result<Value, String>>()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "已取消");
        assert!(
            seen_parent_cancel.lock().unwrap().as_ref().unwrap().load(Ordering::SeqCst),
            "parent cancel must propagate to derived call_cancel"
        );

        let seen_timeout_cancel: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> = Default::default();
        let timeout_slot = seen_timeout_cancel.clone();
        let timeout_err = run_visual_with_guard(
            "jianlai_act",
            std::time::Duration::from_millis(25),
            None,
            move |call_cancel| {
                *timeout_slot.lock().unwrap() = Some(call_cancel);
                std::future::pending::<Result<Value, String>>()
            },
        )
        .await
        .unwrap_err();
        assert!(timeout_err.contains("超时"), "{timeout_err}");
        assert!(
            seen_timeout_cancel.lock().unwrap().as_ref().unwrap().load(Ordering::SeqCst),
            "timeout must flip derived call_cancel=true immediately to halt ghost input threads"
        );

        // Dropping an in-flight guard future (e.g. task abort) must also trigger CancelOnDrop.
        let seen_drop_cancel: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> = Default::default();
        let drop_slot = seen_drop_cancel.clone();
        let mut fut = Box::pin(run_visual_with_guard(
            "jianlai_act",
            std::time::Duration::from_secs(30),
            None,
            move |call_cancel| {
                *drop_slot.lock().unwrap() = Some(call_cancel);
                std::future::pending::<Result<Value, String>>()
            },
        ));
        let _ = tokio::time::timeout(std::time::Duration::from_millis(10), &mut fut).await;
        drop(fut);
        assert!(
            seen_drop_cancel.lock().unwrap().as_ref().unwrap().load(Ordering::SeqCst),
            "dropping future must set derived call_cancel=true via CancelOnDrop"
        );

        assert_eq!(
            visual_tool_timeout(&json!({"steps":[{"op":"wait","ms":10000},{"op":"wait","ms":5000}]})),
            std::time::Duration::from_secs(75)
        );
    }

    #[test]
    fn visual_alias_normalization_and_high_risk_detection() {
        let norm_browser = normalize_visual_args(
            "browser_act",
            &json!({
                "actions": [
                    {"action": "double_click", "id": 3},
                    {"action": "press", "text": "Enter"},
                    {"action": "scroll", "delta": 5}
                ],
                "feedback": "none",
                "confirm": true
            }),
        );
        assert!(norm_browser.get("actions").is_none());
        assert!(norm_browser.get("confirm").is_none());
        assert_eq!(norm_browser["screenshot"], false);
        assert_eq!(norm_browser["steps"][0]["op"], "click");
        assert_eq!(norm_browser["steps"][0]["clicks"], 2);
        assert_eq!(norm_browser["steps"][1]["key"], "Enter");
        assert_eq!(norm_browser["steps"][2]["dy"], 500);

        let norm_jianlai = normalize_visual_args(
            "jianlai_act",
            &json!({
                "steps": [
                    {"op": "click", "id": 1, "clicks": 2},
                    {"op": "hover", "id": 2},
                    {"op": "press", "text": "Ctrl+C"},
                    {"op": "scroll", "dy": 600}
                ],
                "screenshot": false
            }),
        );
        assert!(norm_jianlai.get("steps").is_none());
        assert_eq!(norm_jianlai["feedback"], "none");
        assert_eq!(norm_jianlai["actions"][0]["action"], "double_click");
        assert_eq!(norm_jianlai["actions"][1]["action"], "move");
        assert_eq!(norm_jianlai["actions"][2]["key"], "Ctrl+C");
        assert_eq!(norm_jianlai["actions"][3]["delta"], 6);

        // Unknown fields must NOT be silently stripped.
        let keeps_bogus = normalize_visual_args("browser_act", &json!({"steps":[{"op":"click","bogus":0}]}));
        assert_eq!(keeps_bogus["steps"][0]["bogus"], 0);

        // High-risk detection catches explicit confirm, payment/delete commits, and Shift+Delete,
        // while allowing benign clicks/typing.
        assert!(detect_high_risk_action("browser_act", &json!({"steps":[{"op":"click","id":1}],"notes":"点击搜索"})).is_none());
        let pay = detect_high_risk_action(
            "browser_act",
            &json!({"steps":[{"op":"click","id":9}],"notes":"点击确认支付并提交订单"}),
        )
        .expect("payment commit should trigger high-risk confirmation");
        assert!(pay.confirm_token.starts_with("hr-"));
        assert!(detect_high_risk_action(
            "run_steps",
            &json!({"steps":[{"tool":"hotkey","args":{"keys":["SHIFT","DELETE"]}}]})
        )
        .is_some());
        assert!(detect_high_risk_action(
            "run_steps",
            &json!({"steps":[{"tool":"click","args":{"delivery_mode":"foreground"}}]})
        )
        .is_none());
        assert!(detect_high_risk_action(
            "run_script",
            &json!({"script":"return 1"})
        )
        .is_none());
        assert!(detect_high_risk_action(
            "cua_driver",
            &json!({"tool":"kill_app","args":{"pid":1}})
        )
        .is_some());
        assert!(detect_high_risk_action(
            "cua_driver",
            &json!({"tool":"bring_to_front","args":{"pid":1,"window_id":2}})
        )
        .is_none());
        assert!(detect_high_risk_action(
            "cua_driver",
            &json!({"tool":"zoom","args":{"pid":1,"window_id":2,"rect":[0,0,10,10]}})
        )
        .is_none());
        assert!(detect_high_risk_action(
            "browser_act",
            &json!({"steps":[{"op":"click","id":2}],"confirm":true})
        )
        .is_some());
    }

    #[tokio::test]
    async fn cross_app_recipe_replay_bridges_browser_and_jianlai_with_locator_resolution_confirm_and_repair() {
        use crate::tool_experience::{RecipeRunOutcome, RecipeStep, StepExpect, StepLocator};
        use std::collections::HashMap;

        let dir = tempfile::tempdir().unwrap();
        let steps = vec![
            RecipeStep {
                tool: "chrome".into(),
                op: "goto".into(),
                locator: StepLocator::default(),
                args: json!({"url": "https://portal.example/orders?q={{keyword}}"}),
                expect: Some(StepExpect {
                    url_contains: Some("q={{keyword}}".into()),
                    ..Default::default()
                }),
                confirm: false,
            },
            RecipeStep {
                tool: "chrome".into(),
                op: "click".into(),
                locator: StepLocator {
                    role: Some("button".into()),
                    name: Some("导出".into()),
                    ..Default::default()
                },
                args: json!({}),
                expect: Some(StepExpect {
                    window_contains: Some("另存为".into()),
                    ..Default::default()
                }),
                confirm: false,
            },
            RecipeStep {
                tool: "jianlai".into(),
                op: "click".into(),
                locator: StepLocator {
                    role: Some("Button".into()),
                    name: Some("保存".into()),
                    automation_id: Some("btn_save".into()),
                    ..Default::default()
                },
                args: json!({}),
                expect: Some(StepExpect {
                    text_contains: Some("已保存".into()),
                    ..Default::default()
                }),
                confirm: true,
            },
        ];

        // Persist recipe via tool_experience::execute and load back via load_recipe.
        let save_args = json!({
            "operation": "experience_save",
            "snapshotId": "snap-1",
            "experience": {
                "scope": "https://portal.example",
                "task": "导出订单到桌面保存",
                "conditions": ["已登录门户"],
                "steps": ["打开订单查询页", "点击导出", "在系统保存框点保存"],
                "checks": ["文件已保存"],
                "program": steps,
                "evidence": "已导出保存",
                "outcome": "success",
                "redacted": true
            }
        });
        let saved = crate::tool_experience::execute(
            dir.path(),
            "chrome",
            "u1",
            &save_args,
            Some("https://portal.example"),
        )
        .unwrap();
        let route_id = saved["experience"]["id"].as_str().unwrap().to_string();
        let loaded = crate::tool_experience::load_recipe(dir.path(), &route_id).unwrap();
        assert_eq!(loaded.len(), 3);

        let mut params = HashMap::new();
        params.insert("keyword".into(), "Q4".into());

        // 1. Replay with allow_confirmed=false executes chrome steps (resolving [7] button "导出" from cached elements!)
        //    and pauses cleanly at step 2 (jianlai confirm=true).
        let calls: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Default::default();
        let calls_ref = calls.clone();
        let paused = replay_recipe_steps_with(&loaded, &params, false, None, move |tool, args| {
            let calls_inner = calls_ref.clone();
            async move {
                calls_inner.lock().unwrap().push((tool.to_string(), args.clone()));
                match tool {
                    "browser_tabs" => Ok(json!({
                        "url": "https://portal.example/orders?q=Q4",
                        "title": "订单列表",
                        "elements": "[7] button \"导出\" @(420,120)\n[8] button \"重置\" @(520,120)"
                    })),
                    "browser_act" => {
                        assert_eq!(args["steps"][0]["op"], "click");
                        assert_eq!(args["steps"][0]["id"], 7, "must resolve live [7] from browser elements cache");
                        Ok(json!({
                            "ok": true,
                            "url": "https://portal.example/orders?q=Q4",
                            "delta": {
                                "changed": true,
                                "handoff": { "target": "jianlai", "windowId": 2001, "app": "Google Chrome", "class": "#32770", "title": "另存为" }
                            }
                        }))
                    }
                    other => panic!("unexpected tool before confirm pause: {other}"),
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(paused, RecipeRunOutcome::NeedsConfirmation { step_index: 2, .. }));
        assert_eq!(calls.lock().unwrap().len(), 2);

        // 2. Replay with allow_confirmed=true executes both chrome & jianlai domains end-to-end
        //    (performing a Text-First jianlai_view(screenshot=false) probe to dynamically resolve [4] Button "保存").
        let full_calls: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Default::default();
        let full_ref = full_calls.clone();
        let completed = replay_recipe_steps_with(&loaded, &params, true, None, move |tool, args| {
            let log = full_ref.clone();
            async move {
                log.lock().unwrap().push((tool.to_string(), args.clone()));
                match tool {
                    "browser_tabs" => Ok(json!({
                        "url": "https://portal.example/orders?q=Q4",
                        "elements": "[7] button \"导出\" @(420,120)"
                    })),
                    "browser_act" => Ok(json!({
                        "ok": true,
                        "url": "https://portal.example/orders?q=Q4",
                        "delta": { "handoff": { "title": "另存为", "app": "Google Chrome" } }
                    })),
                    "jianlai_view" => {
                        assert_eq!(args["screenshot"], false);
                        assert_eq!(args["filter"], "保存");
                        Ok(json!({
                            "elements": "[4] Button \"保存\" automationId=btn_save @(880,620)"
                        }))
                    }
                    "jianlai_act" => {
                        assert_eq!(args["actions"][0]["action"], "click");
                        assert_eq!(args["actions"][0]["id"], 4, "must resolve live UIA [4] from jianlai_view");
                        assert_eq!(args["feedback"], "elements");
                        Ok(json!({
                            "status": "executed",
                            "activeWindow": { "app": "Google Chrome", "title": "订单列表" },
                            "text": "导出已保存成功"
                        }))
                    }
                    other => panic!("unexpected tool: {other}"),
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(completed, RecipeRunOutcome::Completed { executed_steps: 3, .. }));
        let names: Vec<String> = full_calls.lock().unwrap().iter().map(|(t, _)| t.clone()).collect();
        assert_eq!(names, vec!["browser_tabs", "browser_act", "jianlai_view", "jianlai_act"]);

        // 3. Cancellation flag immediately halts replay before invoking tools.
        let cancelled = Arc::new(AtomicBool::new(true));
        let aborted = replay_recipe_steps_with(&loaded, &params, true, Some(&cancelled), |_, _| async {
            panic!("cancelled replay must not execute any tool")
        })
        .await
        .unwrap();
        assert!(matches!(
            aborted,
            RecipeRunOutcome::NeedsRepair { failed_step_index: 0, ref reason, .. } if reason.contains("取消")
        ));

        // 4. Heal a drifted step via heal_recipe_step and confirm updated program reloads cleanly.
        let mut healed_step = loaded[2].clone();
        healed_step.locator.name = Some("确定保存".into());
        let patched = heal_recipe_step(dir.path(), &route_id, 2, healed_step, "系统按钮文案更新").unwrap();
        assert_eq!(patched["program"][2]["locator"]["name"], "确定保存");
    }

    #[tokio::test]
    async fn r3_cross_stack_projection_negation_guard_batch_replay_and_clipboard_preservation() {
        use crate::tool_experience::{RecipeRunOutcome, RecipeStep, StepLocator};

        // 1. Cross-stack viewportPoint / toViewportPoint -> physical screen coordinate projection.
        let drag_in = json!({
            "viewportScreenRect": [120, 160, 1600, 900, 1.25],
            "actions": [{
                "action": "drag",
                "x": 60,
                "y": 300,
                "toViewportPoint": [400, 240]
            }, {
                "action": "click",
                "viewportPoint": [80, 40]
            }]
        });
        let projected = project_cross_stack_coords("jianlai_act", &drag_in).unwrap();
        assert!(projected.get("viewportScreenRect").is_none());
        assert_eq!(projected["coordinateSpace"], "screen");
        assert_eq!(projected["actions"][0]["toX"], 620);
        assert_eq!(projected["actions"][0]["toY"], 460);
        assert!(projected["actions"][0].get("toViewportPoint").is_none());
        assert_eq!(projected["actions"][1]["x"], 220);
        assert_eq!(projected["actions"][1]["y"], 210);
        // Out-of-viewport coordinates are rejected cleanly before clicking random desktop icons.
        assert!(project_cross_stack_coords("jianlai_act", &json!({
            "viewportScreenRect": [0, 0, 1000, 800, 2.0],
            "actions": [{ "action": "click", "viewportPoint": [600, 100] }]
        })).is_err());

        // 2. Negation collision & role-only guards in `parse_element_id_by_locator`.
        let els = "[1] Button \"不保存\"\n[2] Button \"取消保存\"\n[3] Button \"Don't Save\"\n[4] Button \"立即保存设置\"";
        let save_loc = StepLocator {
            role: Some("Button".into()),
            name: Some("保存".into()),
            ..Default::default()
        };
        assert_eq!(parse_element_id_by_locator(els, &save_loc), Some(4), "must skip 不保存/取消保存");
        let only_neg = "[1] Button \"不保存\"\n[2] Button \"取消保存\"";
        assert_eq!(parse_element_id_by_locator(only_neg, &save_loc), None, "must never click 不保存");
        let role_only = StepLocator { role: Some("Button".into()), ..Default::default() };
        assert_eq!(parse_element_id_by_locator(els, &role_only), None, "role-only must never blindly click [1]");

        // 3. Semantic `fallback_point` poisoning block -> returns `NeedsRepair` instead of clicking stale pixels.
        let drifted = RecipeStep {
            tool: "chrome".into(),
            op: "click".into(),
            locator: StepLocator {
                role: Some("button".into()),
                name: Some("确认提交".into()),
                fallback_point: Some((512, 384)),
                ..Default::default()
            },
            args: json!({}),
            expect: None,
            confirm: false,
        };
        assert!(recipe_step_to_tool_call(&drifted, None).is_err());

        // 4. Handoff `windowId` propagation + structured `items` resolution + same-domain batch coalescing + `fromStep`.
        let batch_steps = vec![
            RecipeStep {
                tool: "chrome".into(),
                op: "type".into(),
                locator: StepLocator { role: Some("textbox".into()), name: Some("用户名".into()), ..Default::default() },
                args: json!({ "text": "alice" }),
                expect: None,
                confirm: false,
            },
            RecipeStep {
                tool: "chrome".into(),
                op: "click".into(),
                locator: StepLocator { role: Some("button".into()), name: Some("上传附件".into()), ..Default::default() },
                args: json!({}),
                expect: None,
                confirm: false,
            },
            RecipeStep {
                tool: "jianlai".into(),
                op: "click".into(),
                locator: StepLocator { role: Some("Button".into()), name: Some("打开".into()), ..Default::default() },
                args: json!({}),
                expect: None,
                confirm: false,
            },
        ];
        let log: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Default::default();
        let log_ref = log.clone();
        let res = replay_recipe_steps_with_from(&batch_steps, &Default::default(), false, 0, None, move |tool, args| {
            let log = log_ref.clone();
            async move {
                log.lock().unwrap().push((tool.to_string(), args.clone()));
                match tool {
                    "browser_view" => Ok(json!({
                        "elements": "[10] input \"用户名\"\n[11] button \"上传附件\""
                    })),
                    "browser_act" => {
                        // Steps 0 & 1 coalesced into ONE `browser_act` call!
                        assert_eq!(args["steps"].as_array().unwrap().len(), 2);
                        Ok(json!({
                            "ok": true,
                            "delta": { "handoff": { "windowId": 778899u64, "class": "#32770", "title": "打开" } }
                        }))
                    }
                    "jianlai_view" => {
                        assert_eq!(args["windowId"], 778899u64, "handoff.windowId must propagate automatically");
                        Ok(json!({
                            "items": [
                                { "role": "Button", "name": "取消打开", "screen": { "x": 660, "y": 480, "width": 80, "height": 40 } },
                                { "role": "Button", "name": "打开", "screen": { "x": 580, "y": 480, "width": 80, "height": 40 }, "center": { "x": 310, "y": 250 } }
                            ]
                        }))
                    }
                    "jianlai_act" => {
                        assert_eq!(args["windowId"], 778899u64);
                        assert_eq!(args["coordinateSpace"], "screen");
                        assert_eq!(args["actions"][0]["x"], 620);
                        assert_eq!(args["actions"][0]["y"], 500);
                        Ok(json!({ "status": "executed" }))
                    }
                    other => panic!("unexpected tool: {other}"),
                }
            }
        }).await.unwrap();
        assert!(matches!(res, RecipeRunOutcome::Completed { executed_steps: 3, .. }));
        assert_eq!(log.lock().unwrap().len(), 4, "2 browser steps coalesced into 1 browser_act RPC");

        // Verify object-shaped `center` fallback and screen-space `type` / `dismiss` resolution in `jianlai`.
        let center_only_items = vec![
            json!({ "role": "Edit", "name": "文件名(N):", "center": { "x": 410, "y": 445 } }),
        ];
        let matched_edit = match_structured_item_by_locator(
            &center_only_items,
            &StepLocator { role: Some("Edit".into()), name: Some("文件名".into()), ..Default::default() },
        )
        .expect("object-shaped center must resolve");
        assert_eq!(matched_edit.screen_point, Some((410.0, 445.0)));

        let type_step = RecipeStep {
            tool: "jianlai".into(),
            op: "type".into(),
            locator: StepLocator { role: Some("Edit".into()), name: Some("文件名".into()), ..Default::default() },
            args: json!({ "text": "report.pdf", "submit": true }),
            expect: None,
            confirm: false,
        };
        let (t_tool, t_args) = recipe_step_to_tool_call_resolved(&type_step, matched_edit).unwrap();
        assert_eq!(t_tool, "jianlai_act");
        assert_eq!(t_args["coordinateSpace"], "screen");
        assert_eq!(t_args["actions"][0]["action"], "type");
        assert_eq!(t_args["actions"][0]["x"], 410);
        assert_eq!(t_args["actions"][0]["y"], 445);
        assert_eq!(t_args["actions"][0]["text"], "report.pdf");

        let dismiss_step = RecipeStep {
            tool: "jianlai".into(),
            op: "dismiss".into(),
            locator: StepLocator { fallback_point: Some((200, 180)), ..Default::default() },
            args: json!({}),
            expect: None,
            confirm: false,
        };
        let (d_tool, d_args) = recipe_step_to_tool_call_resolved(&dismiss_step, ResolvedLocatorTarget::default()).unwrap();
        assert_eq!(d_tool, "jianlai_act");
        assert_eq!(d_args["coordinateSpace"], "screen");
        assert_eq!(d_args["actions"][0]["action"], "dismiss");
        assert_eq!(d_args["actions"][0]["x"], 200);
        assert_eq!(d_args["actions"][0]["y"], 180);

        // 5. ConfirmPolicy high-risk replay detection + 16KB clipboard TSV preservation in `compact_browser_result`.
        let dir = tempfile::tempdir().unwrap();
        let save_res = crate::tool_experience::execute(
            dir.path(),
            "chrome",
            "u-hr",
            &json!({
                "operation": "experience_save",
                "snapshotId": "s1",
                "experience": {
                    "scope": "https://pay.example",
                    "task": "提交付款",
                    "conditions": ["已填单"],
                    "steps": ["点击确认支付"],
                    "checks": ["完成"],
                    "program": [{
                        "tool": "chrome",
                        "op": "click",
                        "locator": { "role": "button", "name": "立即支付" },
                        "args": {},
                        "confirm": true
                    }],
                    "evidence": "ok",
                    "outcome": "success",
                    "redacted": true
                }
            }),
            Some("https://pay.example"),
        ).unwrap();
        let rid = save_res["experience"]["id"].as_str().unwrap();
        let hr = detect_high_risk_action_in_dir(
            "browser_experience",
            &json!({ "action": "replay", "scope": "https://pay.example", "task": "提交付款", "routeId": rid }),
            dir.path(),
        );
        assert!(hr.is_some(), "high-risk recipe replay must trigger ConfirmPolicy gate");

        let tsv = "colA\tcolB\n".repeat(900); // ~9KB TSV
        let big = json!({
            "ok": true,
            "url": "https://sheet.example",
            "elements": "[1] div \"row\"\n".repeat(4000),
            "clipboard": { "text": tsv }
        });
        let compacted: Value = serde_json::from_str(&compact_browser_result(&big, 24_000)).unwrap();
        assert_eq!(compacted["clipboard"]["text"].as_str().unwrap(), tsv);
    }

    #[tokio::test]
    async fn spawn_bash_auto_recreates_purged_nova_scratch_cwd() {
        let base = tempfile::tempdir().unwrap();
        let scratch = base.path().join(crate::SCRATCH_MARK).join("1205-125936-afba");
        assert!(!scratch.exists());
        let shell = crate::lyra::prompt::detect_shell();
        let cmd = match shell.kind {
            crate::lyra::prompt::ShellKind::PowerShell => "Write-Output scratch-ok",
            crate::lyra::prompt::ShellKind::Bash => "echo scratch-ok",
        };
        let mut run = super::spawn_bash(&scratch, &shell, cmd, 15, "scratch-resume", false)
            .expect("spawn_bash must auto-create purged Nova-scratch cwd instead of os error 267");
        assert!(scratch.is_dir(), "purged Nova-scratch directory must be recreated");
        let wait = run
            .wait_until(
                std::time::Duration::from_secs(10),
                std::time::Duration::from_secs(10),
                false,
                None,
                None,
            )
            .await;
        let (out, code, _, _) = run.finish(wait).await.unwrap();
        assert_eq!(code, 0);
        assert!(out.contains("scratch-ok"), "unexpected output: {out}");
    }

    #[test]
    fn visual_outcome_flags_browser_eval_ok_false_only_without_screenshot() {
        let eval_err = visual_outcome(
            "browser_eval",
            json!({ "ok": false, "tab": "T1", "error": "SyntaxError: Unexpected end of input" }),
        );
        assert!(eval_err.is_error, "browser_eval ok:false without screenshot must set is_error=true");
        let eval_details = eval_err.details.as_ref().unwrap();
        assert_eq!(eval_details["ok"], false);
        assert_eq!(eval_details["error"], "SyntaxError: Unexpected end of input");

        let eval_empty_imgs = visual_outcome(
            "browser_eval",
            json!({ "ok": false, "tab": "T1", "error": "ReferenceError", "images": [] }),
        );
        assert!(eval_empty_imgs.is_error, "empty images array counts as no screenshot");

        let eval_with_shot = visual_outcome(
            "browser_eval",
            json!({
                "ok": false,
                "tab": "T1",
                "error": "TypeError",
                "images": [{ "imageId": "img-1", "path": "/tmp/eval.jpg", "frameStream": "T1:viewport" }]
            }),
        );
        assert!(!eval_with_shot.is_error, "screenshot-bearing browser_eval keeps is_error=false");
        assert_eq!(eval_with_shot.details.as_ref().unwrap()["images"][0]["path"], "/tmp/eval.jpg");

        let eval_ok = visual_outcome("browser_eval", json!({ "ok": true, "tab": "T1", "value": 42 }));
        assert!(!eval_ok.is_error);

        let act_partial = visual_outcome(
            "browser_act",
            json!({
                "ok": false,
                "tab": "T1",
                "completed": 2,
                "error": "stale element [13]",
                "images": [{ "imageId": "img-2", "path": "/tmp/act.jpg", "frameStream": "T1:viewport" }]
            }),
        );
        assert!(!act_partial.is_error, "partial-batch browser_act keeps is_error=false to preserve screenshot");
        let act_details = act_partial.details.as_ref().unwrap();
        assert_eq!(act_details["ok"], false);
        assert_eq!(act_details["images"][0]["path"], "/tmp/act.jpg");

        let jl_not_exec_no_shot = visual_outcome(
            "jianlai_act",
            json!({
                "status": "not_executed",
                "completedActions": 0,
                "errorCode": "observation_required",
                "error": "先前快照已失效"
            }),
        );
        assert!(
            jl_not_exec_no_shot.is_error,
            "not_executed with error and 0 screenshots must be flagged is_error=true"
        );

        let jl_not_exec_with_shot = visual_outcome(
            "jianlai_act",
            json!({
                "status": "not_executed",
                "completedActions": 0,
                "error": "旧snapshotId已失效，附当前观察",
                "images": [{ "imageId": "monitor-1", "path": "/tmp/desk.jpg" }]
            }),
        );
        assert!(
            !jl_not_exec_with_shot.is_error,
            "screenshot-bearing not_executed keeps is_error=false so image is delivered"
        );
    }

    #[test]
    fn enabled_actions_and_notices_survive_bounded_compaction_and_comment_keys_strip_cleanly() {
        let payload = json!({
            "ok": true,
            "tab": "C1-2fd12e51",
            "snapshotId": "snap-pa-1",
            "actionNotice": "已跳过重复点击。",
            "executedNotice": "本批已执行：click(324,313)。",
            "pendingApply": { "controls": ["stale"] },
            "pendingApplyWarning": "stale",
            "enabledActions": ["[153] button \"Confirm\" (was disabled)"],
            "errorCode": "observation_required",
            "invalidationReason": "window changed",
            "delta": {
                "changed": true,
                "enabledActions": ["[153] button \"Confirm\" (was disabled)"]
            },
            "elements": "[1] div \"row\"\n".repeat(4000),
            "opaqueHuge": "x".repeat(32_000)
        });

        // 1. Extreme fallback honors `max_bytes`, drops removed pendingApply fields, and preserves factual fields.
        let extreme_str = compact_browser_result(&payload, 900);
        assert!(extreme_str.len() <= 900, "extreme fallback exceeded max_bytes: {}", extreme_str.len());
        let extreme_compact: Value = serde_json::from_str(&extreme_str).unwrap();
        assert_eq!(extreme_compact["evidenceOmitted"], true);
        assert!(extreme_compact.get("pendingApply").is_none());
        assert!(extreme_compact.get("pendingApplyWarning").is_none());
        assert_eq!(extreme_compact["enabledActions"], payload["enabledActions"]);
        assert_eq!(extreme_compact["delta"]["enabledActions"], payload["delta"]["enabledActions"]);
        assert_eq!(extreme_compact["actionNotice"], payload["actionNotice"]);
        assert_eq!(extreme_compact["executedNotice"], payload["executedNotice"]);
        assert_eq!(extreme_compact["errorCode"], "observation_required");
        assert_eq!(extreme_compact["invalidationReason"], "window changed");

        // When full `delta` exceeds `max_bytes` (no top-level `enabledActions`), salvage `delta.enabledActions`.
        let salvage_payload = json!({
            "ok": true,
            "tab": "C1-2fd12e51",
            "delta": {
                "changed": true,
                "enabledActions": ["[153] button \"Confirm\" (was disabled)"],
                "recentErrors": ["err ".repeat(120)]
            },
            "opaqueHuge": "x".repeat(32_000)
        });
        let salvage_str = compact_browser_result(&salvage_payload, 420);
        assert!(salvage_str.len() <= 420, "salvage fallback exceeded max_bytes: {}", salvage_str.len());
        let salvage_val: Value = serde_json::from_str(&salvage_str).unwrap();
        assert_eq!(salvage_val["evidenceOmitted"], true);
        assert_eq!(salvage_val["delta"]["enabledActions"], salvage_payload["delta"]["enabledActions"]);
        assert!(salvage_val["delta"].get("recentErrors").is_none());

        // Tighter budget drops oversized fallback fields so total length still stays <= max_bytes.
        let tight_payload = json!({
            "ok": true,
            "tab": "C1-2fd12e51",
            "actionNotice": "n".repeat(400),
            "executedNotice": "e".repeat(400),
            "opaqueHuge": "x".repeat(32_000)
        });
        let tight_str = compact_browser_result(&tight_payload, 320);
        assert!(tight_str.len() <= 320, "tight fallback exceeded max_bytes: {}", tight_str.len());
        let tight_val: Value = serde_json::from_str(&tight_str).unwrap();
        assert_eq!(tight_val["evidenceOmitted"], true);

        // 2. `slim_visual_details` preserves factual notices/enabledActions/errorCode while dropping removed/bulky keys.
        let slim = slim_visual_details(payload.clone());
        assert!(slim.get("elements").is_none() && slim.get("opaqueHuge").is_none());
        assert!(slim.get("pendingApply").is_none() && slim.get("pendingApplyWarning").is_none());
        assert_eq!(slim["enabledActions"], payload["enabledActions"]);
        assert_eq!(slim["delta"]["enabledActions"], payload["delta"]["enabledActions"]);
        assert_eq!(slim["actionNotice"], payload["actionNotice"]);
        assert_eq!(slim["executedNotice"], payload["executedNotice"]);
        assert_eq!(slim["errorCode"], "observation_required");
        assert_eq!(slim["invalidationReason"], "window changed");

        // 2b. `slim_visual_details` strips bulky image diff/redundant dims and empty/routine `actionReceipts`,
        //     while preserving zoom metadata and non-routine/failure receipts.
        let noisy_details = slim_visual_details(json!({
            "status": "needs_review",
            "images": [{
                "imageId": "monitor-65537",
                "frameStream": "monitor-65537",
                "path": "/tmp/shot.jpg",
                "pixelWidth": 1356,
                "pixelHeight": 848,
                "width": 1356,
                "height": 848,
                "originalWidth": 2880,
                "originalHeight": 1800,
                "desktopBounds": { "x": 0, "y": 0, "width": 2880, "height": 1800 },
                "ignoredRegions": [{ "left": 0, "top": 0, "right": 100, "bottom": 20 }],
                "stability": { "samples": 4, "status": "settled" },
                "capturedAt": "2026-12-08T07:33:28Z",
                "cursor": { "x": 100, "y": 200 },
                "region": null,
                "zoomNotice": "ZOOM CROP"
            }],
            "actionReceipts": [
                { "action": "click", "index": 0, "preparation": "none", "targetInput": "pointer_dispatched", "evidence": "activation_unverified" },
                { "action": "click", "index": 1, "preparation": "target_unresolved", "targetInput": "pointer_dispatched", "detail": "h0:k50026/pc1/" },
                { "action": "click", "index": 2, "preparation": "none", "targetInput": "not_dispatched", "evidence": "no_verified_outside" }
            ]
        }));
        let img0 = &noisy_details["images"][0];
        for dropped in ["ignoredRegions", "desktopBounds", "originalWidth", "originalHeight", "width", "height", "stability", "capturedAt", "cursor", "region"] {
            assert!(img0.get(dropped).is_none(), "expected image key {dropped} stripped");
        }
        assert_eq!(img0["pixelWidth"], 1356);
        assert_eq!(img0["pixelHeight"], 848);
        assert_eq!(img0["frameStream"], "monitor-65537");
        assert_eq!(img0["zoomNotice"], "ZOOM CROP");
        assert_eq!(noisy_details["actionReceipts"].as_array().unwrap().len(), 1);
        assert_eq!(noisy_details["actionReceipts"][0]["evidence"], "no_verified_outside");

        let routine_only = slim_visual_details(json!({
            "status": "executed",
            "actionReceipts": [
                { "action": "click", "index": 0, "preparation": "none", "targetInput": "pointer_dispatched" }
            ]
        }));
        assert!(routine_only.get("actionReceipts").is_none());
        let empty_receipts = slim_visual_details(json!({ "status": "executed", "actionReceipts": [] }));
        assert!(empty_receipts.get("actionReceipts").is_none());

        // 3. `normalize_visual_args` strips `_comment` from top-level args AND nested `steps[*]` / `target`,
        //    passing strict `additionalProperties: false` schema validation while still preserving unknown bogus keys!
        let exp_with_comments = normalize_visual_args(
            "jianlai_experience",
            &json!({
                "_comment": "search desktop recipe",
                "action": "search",
                "scope": "WeCom",
                "task": "发送消息"
            }),
        );
        assert!(exp_with_comments.get("_comment").is_none());
        assert!(
            crate::jianlai_tools::experience_arguments(&exp_with_comments).is_ok(),
            "jianlai_experience with stripped _comment must pass strict schema validation"
        );

        let br_with_comments = normalize_visual_args(
            "browser_act",
            &json!({
                "_comment": "submit filters",
                "steps": [
                    {
                        "_comment": "click confirm button",
                        "op": "click",
                        "target": { "_comment": "locator comment", "role": "button", "name": "Confirm" }
                    }
                ]
            }),
        );
        assert!(br_with_comments.get("_comment").is_none());
        assert!(br_with_comments["steps"][0].get("_comment").is_none());
        assert!(br_with_comments["steps"][0]["target"].get("_comment").is_none());
        assert!(
            crate::browser::tools::validate("browser_act", &br_with_comments).is_ok(),
            "browser_act with stripped _comment must pass strict schema validation"
        );

        let still_rejects_bogus = normalize_visual_args(
            "jianlai_experience",
            &json!({ "_comment": "benign", "action": "search", "bogusField": 123 }),
        );
        assert!(still_rejects_bogus.get("_comment").is_none());
        assert_eq!(still_rejects_bogus["bogusField"], 123);
        assert!(crate::jianlai_tools::experience_arguments(&still_rejects_bogus).is_err());
    }

    #[test]
    fn govern_compacts_large_mcp_json_and_generic_visual_arrays_preserving_summary() {
        let dir = tempfile::tempdir().unwrap();
        let apps: Vec<Value> = (0..500)
            .map(|i| {
                json!({
                    "pid": 1000 + i,
                    "name": format!("Process{i}.exe"),
                    "path": format!("C:\\Program Files\\Vendor{i}\\Process{i}\\bin\\Process{i}.exe"),
                })
            })
            .collect();

        // 1. MCP oversized response keeps valid JSON, exact content text summary, and archived path.
        let mcp_raw = json!({
            "content": [
                { "type": "text", "text": "✅ Found 500 running app(s); WXWork.exe (pid 12752)." }
            ],
            "structuredContent": {
                "apps": apps,
                "count": 500
            },
            "isError": false
        });
        assert!(mcp_raw.to_string().len() > TOOL_OUTPUT_CONTEXT_MAX_BYTES);
        let governed_mcp = govern(
            ToolOutcome::text(mcp_raw.to_string()),
            crate::lyra::mcp::TOOL_NAME,
            "c_mcp_big",
            Some(dir.path()),
        );
        let text = governed_mcp.content[0]["text"].as_str().unwrap();
        assert!(text.len() <= TOOL_OUTPUT_CONTEXT_MAX_BYTES);
        let parsed: Value = serde_json::from_str(text).expect("valid JSON");
        assert_eq!(
            parsed["content"][0]["text"],
            "✅ Found 500 running app(s); WXWork.exe (pid 12752)."
        );
        assert_eq!(parsed["structuredContent"]["appsTotalCount"], 500);
        assert!(parsed["archivedToolOutput"].as_str().is_some_and(|p| Path::new(p).is_file()));

        // 2. compact_browser_result compacts generic large arrays (`apps`) instead of dropping `text`.
        let visual_raw = json!({
            "ok": true,
            "tool": "list_apps",
            "text": "✅ Found 500 running app(s); WXWork.exe (pid 12752).",
            "apps": apps,
            "archivedToolOutput": "dummy.txt"
        });
        assert!(visual_raw.to_string().len() > TOOL_OUTPUT_CONTEXT_MAX_BYTES);
        let compacted = compact_browser_result(&visual_raw, TOOL_OUTPUT_CONTEXT_MAX_BYTES);
        assert!(compacted.len() <= TOOL_OUTPUT_CONTEXT_MAX_BYTES);
        let vparsed: Value = serde_json::from_str(&compacted).expect("valid visual JSON");
        assert_eq!(
            vparsed["text"],
            "✅ Found 500 running app(s); WXWork.exe (pid 12752)."
        );
        assert_eq!(vparsed["appsTotalCount"], 500);
        assert_eq!(vparsed["previewTruncated"], true);
    }

    #[tokio::test]
    async fn reflexive_error_slicing_is_isolated_to_ctf_scope_and_blocks_outside_cwd() {
        let outer = tempfile::tempdir().unwrap();
        let cwd = outer.path().join("workspace");
        std::fs::create_dir_all(cwd.join("src")).unwrap();
        let outside_secret = outer.path().join("outside_secret.rs");
        std::fs::write(&outside_secret, "const SECRET_TOKEN: &str = \"DO_NOT_LEAK\";\n").unwrap();

        let calc_lines: String = (1..=35)
            .map(|i| {
                if i == 15 {
                    "    let broken_line: u32 = \"wrong_type\";\n".to_string()
                } else {
                    format!("    let line_{i} = {i};\n")
                }
            })
            .collect();
        std::fs::write(cwd.join("src/calc.rs"), &calc_lines).unwrap();

        // 1. Direct unit test covering Rust + Python + path-traversal blocking + window dedup.
        let mut diag = format!(
            "error[E0308]: mismatched types\n  --> src/calc.rs:15:28\n  --> src/calc.rs:18:5\nFile \"{}\", line 1\n  --> ../outside_secret.rs:1:1\nCommand exited with code 101",
            outside_secret.display()
        );
        append_reflexive_error_slices(&cwd, &mut diag);
        assert!(diag.contains("[自反射源码切片"));
        assert!(diag.contains("--- src/calc.rs:3-27 (error near line 15) ---"));
        assert!(diag.contains("15|    let broken_line: u32 = \"wrong_type\";"));
        assert_eq!(
            diag.matches("--- src/calc.rs").count(),
            1,
            "相邻重叠行号应合并去重，不重复浪费上下文: {diag}"
        );
        assert!(
            !diag.contains("DO_NOT_LEAK") && !diag.contains("(error near line 1)"),
            "工作区之外的路径绝对不能被反射读取: {diag}"
        );

        let shell = crate::lyra::prompt::detect_shell();
        let cmd = if cfg!(windows) {
            "Write-Error 'error[E0308]: --> src/calc.rs:15:28'; exit 1"
        } else {
            "printf 'error[E0308]: mismatched types\\n  --> src/calc.rs:15:28\\n' >&2; exit 1"
        };

        // The default scheduler must not attach source slices.
        let out_default = execute(
            &cwd,
            "bash",
            &json!({ "command": cmd, "timeout": 10 }),
            Some(&shell),
            None,
            "reflex-bash-default",
            None,
            "reflex-sess-default",
            None,
        )
        .await;
        assert!(out_default.is_error);
        let default_text = out_default.content[0]["text"].as_str().unwrap();
        assert!(
            !default_text.contains("自反射源码切片"),
            "非 CTF 调度器绝不能污染 bash 输出: {default_text}"
        );

        // 3. CTF scope: attaches reflexive source slice automatically on non-zero exit.
        let out_ctf = CTF_REFLEXIVE_SLICE
            .scope(
                (),
                execute(
                    &cwd,
                    "bash",
                    &json!({ "command": cmd, "timeout": 10 }),
                    Some(&shell),
                    None,
                    "reflex-bash-ctf",
                    None,
                    "reflex-sess-ctf",
                    None,
                ),
            )
            .await;
        assert!(out_ctf.is_error);
        let ctf_text = out_ctf.content[0]["text"].as_str().unwrap();
        assert!(
            ctf_text.contains("broken_line") && ctf_text.contains("自反射源码切片"),
            "CTF 模式下非零退出 bash 应自动附带报错源码切片: {ctf_text}"
        );
    }
    #[test]
    fn reflexive_error_slicing_ignores_rg_and_select_string_hits_in_compound_commands() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        std::fs::create_dir_all(cwd.join("pkg/gox/parser")).unwrap();
        std::fs::create_dir_all(cwd.join("pkg/database")).unwrap();
        std::fs::create_dir_all(cwd.join("services/core/bind")).unwrap();
        std::fs::create_dir_all(cwd.join("services/v3")).unwrap();

        let dummy_go: String = (1..=300)
            .map(|i| format!("\t// go line {i}\n"))
            .collect();
        std::fs::write(cwd.join("pkg/gox/parser/parser.go"), &dummy_go).unwrap();
        std::fs::write(cwd.join("pkg/database/databasex.go"), &dummy_go).unwrap();
        std::fs::write(cwd.join("services/core/bind/attach.go"), &dummy_go).unwrap();
        std::fs::write(cwd.join("services/v3/store_rank_service_v2.go"), &dummy_go).unwrap();

        // 1. Compound `rg -n` / `Select-String` reverse-video match followed by non-zero exit (`[27]`) -> ZERO slices!
        let mut rg_no_match = "pkg/gox\\parser\\parser.go:151:\t// 检测文件头的 gox:\x1b[7msmart_scope\x1b[0m 注释\nCommand exited with code 1".to_string();
        append_reflexive_error_slices(cwd, &mut rg_no_match);
        assert!(
            !rg_no_match.contains("自反射源码切片"),
            "rg / Select-String 命中输出绝不能被误判为报错切片: {rg_no_match}"
        );

        // 2. Compound `rg -n` code dump followed 6 lines later by git merge-tree conflict (`[81]`) -> ZERO slices on databasex.go!
        let mut compound_rg_git = "pkg/database/databasex.go:118:\t\tif _db == BigQueryDB {\npkg/database/databasex.go:120:\t\t} else if _db == StatDB {\n5b4f3ce\n100644 a 1\tf.go\n100644 b 2\tf.go\nAuto-merging f.go\nCONFLICT (content): Merge conflict in f.go\nCommand exited with code 1".to_string();
        append_reflexive_error_slices(cwd, &mut compound_rg_git);
        assert!(
            !compound_rg_git.contains("databasex.go:106-130"),
            "前序 rg 正常代码命中绝不能被后续 git 退出码连坐切片: {compound_rg_git}"
        );

        // 3. Compound `rg -n` matching indented code line that itself contains `logging.ErrorF(..., err)` (`[69]`) -> ZERO slices!
        std::fs::write(
            cwd.join("services/intelligence_chatbi_top_games_server.go"),
            &dummy_go,
        )
        .unwrap();
        let mut rg_with_error_ident = "services/intelligence_chatbi_top_games_server.go:121:\t\tlogging.ErrorF(c.context, \"[GetChatBiTopGames] err: %v\", err, result)\nCommand exited with code 1".to_string();
        append_reflexive_error_slices(cwd, &mut rg_with_error_ident);
        assert!(
            !rg_with_error_ident.contains("自反射源码切片"),
            "含 ErrorF/err 标识符的 rg `:\t` 代码回显绝不能误切片: {rg_with_error_ident}"
        );

        // 4. Compound `rg -n` matching top-level (0-indent) Go signature ending in `error {` followed by `os error 123` (`[32]`) -> ZERO slices!
        std::fs::create_dir_all(cwd.join("services/core/trait")).unwrap();
        std::fs::write(cwd.join("services/core/trait/use_page_helper.go"), &dummy_go).unwrap();
        let mut rg_top_level_go_sig = "services/core/trait\\use_page_helper.go:19:func (p *UsePageHelper) BeforeResp(ctx bind.TraitBeforeRespCtx) error {\nservices/core/trait\\use_page_helper.go:29:func (p *UsePageHelper) GetPageSize() int {\nrg: services/v3_source/metric*: os error 123\nCommand exited with code 1".to_string();
        append_reflexive_error_slices(cwd, &mut rg_top_level_go_sig);
        assert!(
            !rg_top_level_go_sig.contains("自反射源码切片"),
            "0 缩进顶格 rg 函数签名（如 `:func ... error {{`）绝不能误切片: {rg_top_level_go_sig}"
        );

        // 5. ANSI-colored `git apply --check` error (`[22]`), `go test` vet error with `line:col:` (`[37]`), and `go test` `t.Errorf` (`path:line: msg`) -> MUST slice!
        let mut real_errors = "\x1b[31;1merror: patch failed: services/core/bind/attach.go:285\x1b[0m\nFAIL\tdashboard-backend/services/v3 [build failed]\n# [dashboard-backend/services/v3]\nservices\\v3\\store_rank_service_v2.go:224:3: formatting directive %s\n--- FAIL: TestPage (0.01s)\n    services/core/trait/use_page_helper.go:42: unexpected error: nil\nCommand exited with code 1".to_string();
        append_reflexive_error_slices(cwd, &mut real_errors);
        assert!(real_errors.contains("services/core/bind/attach.go:273-297"));
        assert!(real_errors.contains("services/v3/store_rank_service_v2.go:212-236"));
        assert!(real_errors.contains("services/core/trait/use_page_helper.go:30-54"));
    }

    #[tokio::test]
    async fn ctf_read_ranges_schema_and_execution_are_strictly_isolated_from_default_mode() {
        let dir = tempfile::tempdir().unwrap();
        let body = (1..=40)
            .map(|i| format!("row_{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join("sample.rs"), body).unwrap();

        let base_tools = tool_set(true, false, false);
        let base_read = base_tools.iter().find(|t| t.name == "read").unwrap();
        assert!(
            base_read.parameters["properties"].get("ranges").is_none(),
            "默认调度器下 read schema 必须逐字节保持原样"
        );

        let mut ctf_tools = base_tools.clone();
        upgrade_tools_for_ctf(&mut ctf_tools);
        let ctf_read = ctf_tools.iter().find(|t| t.name == "read").unwrap();
        assert!(ctf_read.parameters["properties"].get("ranges").is_some());

        // Outside CTF_REFLEXIVE_SLICE: `ranges` is ignored, falling back to standard read.
        let out_default = execute(
            dir.path(),
            "read",
            &json!({ "path": "sample.rs", "offset": 2, "limit": 2, "ranges": [[10, 12], [30, 32]] }),
            None,
            None,
            "r-def",
            None,
            "sess-def",
            None,
        )
        .await;
        assert!(!out_default.is_error);
        let def_text = out_default.content[0]["text"].as_str().unwrap();
        assert!(def_text.contains("2|row_2") && !def_text.contains("30|row_30"));

        // Inside CTF_REFLEXIVE_SLICE: `ranges` reads and merges multiple disjoint slices in one shot.
        let out_ctf = CTF_REFLEXIVE_SLICE
            .scope(
                (),
                execute(
                    dir.path(),
                    "read",
                    &json!({ "path": "sample.rs", "ranges": [[10, 12], [11, 13], [30, 31]] }),
                    None,
                    None,
                    "r-ctf",
                    None,
                    "sess-ctf",
                    None,
                ),
            )
            .await;
        assert!(!out_ctf.is_error);
        let ctf_text = out_ctf.content[0]["text"].as_str().unwrap();
        assert!(ctf_text.contains("10|row_10\n11|row_11\n12|row_12\n13|row_13"));
        assert!(ctf_text.contains("... [lines 14-29 omitted] ..."));
        assert!(ctf_text.contains("30|row_30\n31|row_31"));
    }
}
