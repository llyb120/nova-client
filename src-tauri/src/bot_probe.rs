//! Typed one-shot Bot capabilities. An unrecognized or unauthorized operation
//! never falls through to an executor. A time/size limit is not a permission.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

const ENTRY_CAP: usize = 96;
const BYTE_CAP: usize = 8192;
const DEADLINE: Duration = Duration::from_millis(1500);
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "text", rename_all = "camelCase")]
pub enum Probe {
    Answer(String),
    Delegate,
    Blocked(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathArgs {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

// These fields describe the authorized work, never a target thread ID to mutate.
// The host verifies `matter_id` against this Bot before choosing a session.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchArgs {
    action: String,
    #[serde(default)]
    compound_parts: Option<Vec<CompoundPartArgs>>,
    #[serde(default)]
    matter_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    step_title: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    reply: Option<String>,
    #[serde(default)]
    delivery: Option<String>,
    #[serde(default)]
    context: Vec<String>,
    #[serde(default)]
    acceptance: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    executor_hint: Option<String>,
    #[serde(default)]
    wait_for: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompoundPartArgs {
    recipient: String,
    operation: String,
    source: String,
    authorization: String,
    #[serde(default)]
    verb: Option<String>,
    #[serde(default)]
    object: Option<String>,
}

impl CompoundPartArgs {
    fn valid(&self) -> bool {
        let nonempty = |s: &str, max: usize| !s.trim().is_empty() && s.chars().count() <= max;
        nonempty(&self.recipient, 120)
            && nonempty(&self.source, 1400)
            && matches!(self.operation.as_str(), "start" | "continue")
            && matches!(self.authorization.as_str(), "now" | "condition" | "later" | "discussion" | "denied" | "unclear")
            && self.verb.as_ref().is_none_or(|s| nonempty(s, 80))
            && self.object.as_ref().is_none_or(|s| nonempty(s, 180))
            && (self.authorization != "now" || (self.verb.is_some() && self.object.is_some()))
    }
}

impl DispatchArgs {
    fn valid(&self) -> bool {
        matches!(self.action.as_str(), "start" | "continue")
            && self.compound_parts.as_ref().is_none_or(|parts| parts.len() == 2
                && parts.iter().all(CompoundPartArgs::valid)
                && parts[0].recipient != parts[1].recipient)
            && self.matter_id.as_ref().is_none_or(|s| s.chars().count() <= 120)
            && self.title.as_ref().is_none_or(|s| s.chars().count() <= 80)
            && self.step_title.as_ref().is_none_or(|s| s.chars().count() <= 80)
            && self.prompt.as_ref().is_none_or(|s| s.chars().count() <= 3200)
            && self.reply.as_ref().is_none_or(|s| s.chars().count() <= 600)
            && self.delivery.as_deref().is_none_or(|d| matches!(d, "answer" | "report"))
            && self.context.len() <= 6 && self.acceptance.len() <= 3
            && self.context.iter().chain(&self.acceptance)
                .all(|s| !s.trim().is_empty() && s.chars().count() <= 240)
            && self.cwd.as_ref().is_none_or(|s| s.chars().count() <= 260)
            && self.executor_hint.as_ref().is_none_or(|s| s.chars().count() <= 80)
            && self.wait_for.len() <= 6
            && self.wait_for.iter().all(|s| !s.trim().is_empty() && s.chars().count() <= 120)
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Read,
    Directory,
    FileInfo,
    GitHead,
    Delegate,
}
const CAPABILITIES: &[Kind] = &[
    Kind::Read,
    Kind::Directory,
    Kind::FileInfo,
    Kind::GitHead,
    Kind::Delegate,
];

pub enum Operation {
    Read(ReadArgs),
    Directory(PathArgs),
    FileInfo(PathArgs),
    GitHead,
    Delegate,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Directory => "list_directory",
            Self::FileInfo => "file_info",
            Self::GitHead => "git_head",
            Self::Delegate => "delegate_work",
        }
    }
    fn description(self) -> &'static str {
        match self {
            Self::Read => "快查：读项目内一个小文本文件；可指定起始行和行数。不读图片、二进制或远程文件。",
            Self::Directory => "快查：列项目内一个目录的一级内容，不递归。",
            Self::FileInfo => "快查：查项目内一个路径的类型、文件大小、修改时间；不读正文。",
            Self::GitHead => "快查：查当前项目根的 Git 分支名或分离的 HEAD。不是 git status，不扫描文件，不启动 Git。",
            Self::Delegate => "单独调用，异步交给工作会话获取项目新证据或执行用户要求的项目工作。Nova 客户端自身设置、场景模型（轻量化 / 剑来）与个人/团队 Skill 由 nova_control 直接处理，不要调用 delegate_work。已有结论、进度、历史追问优先查记录，要求复查才重新执行。同一目标填 continue + matter_id，独立目标填 start。等待前置任务时填 wait_for。提供 title、step_title、自包含的 prompt 和自然简短的 reply。只读调查用 delivery=\"answer\"。",
        }
    }
    fn schema(self) -> Value {
        match self {
            Self::Read => {
                json!({"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false})
            }
            Self::Directory | Self::FileInfo => {
                json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false})
            }
            Self::Delegate => {
                json!({"type":"object","properties":{
                    "action":{"type":"string","enum":["start","continue"],"description":"独立需求用 start。同一目标的补充、纠正范围、复查、推进、换执行器或回答追问用 continue 并带上 matter_id。已取消事项仅在用户重述原要求或明确重试时续办。"},
                    "matter_id":{"type":"string","maxLength":120,"description":"归入【当前事项列表】中已有同一目标事项时填入对应 matterId，新建事项留空。"},
                    "title":{"type":"string","maxLength":80,"description":"简洁的事项总标题（不超过28字，如「排查 Vega 规划、验证与中断」；新建事项必填，续办可沿用原事项标题）。"},
                    "step_title":{"type":"string","maxLength":80,"description":"本次派发这一步的简洁标题（不超过28字，如「定位预审与重复复核」），用于右侧任务链进度节点。"},
                    "prompt":{"type":"string","maxLength":3200,"description":"工作会话的完整任务说明，包括原目标、最新补充、背景路径与约束、验收标准。"},
                    "reply":{"type":"string","maxLength":600,"description":"用一两句话确认要交付什么和关键范围。用户刚纠正过的地方要明确回应，省略寒暄和执行步骤。"},
                    "delivery":{"type":"string","enum":["report","answer"],"description":"默认 report，概括改动、实际影响、验证和限制。只读调查用 answer，聊天保留结论、关键数字和依据，明细留在工作会话。"},
                    "cwd":{"type":"string","maxLength":260,"description":"目标项目绝对路径（从已知项目目录、历史会话或关联事项获取）"},
                    "executor_hint":{"type":"string","maxLength":80,"description":"仅当用户明确指定由某执行器/CLI预设名/账号/Lyra普通模型（如 Codex、119 N哥、aj、llyb119、DeepSeek V4.1 Flash 1214 或完整 model ID）执行工作任务时填写；务必保留用户指定的具体预设名、账号名或模型名，不要泛化成「反重力」。若用户是要求修改 Nova 自身的场景模型，模型名是传给 nova_control 的设置值，不是工作执行器，不得派单。"},
                    "compound_parts":{"type":"array","minItems":2,"maxItems":2,"description":"仅用于【混合事项授权核对】的两项候选。每项必须复制宿主原文 source 与 recipient/operation；只有明确即时授权且对象自包含才填 now 并复制字面 frame。审批、条件、延期、仅讨论、保持不变、引用/假设、未知对象必须分类暂缓。不得自创目标或改写原文，宿主另行核查。","items":{"type":"object","properties":{
                        "recipient":{"type":"string","minLength":1,"maxLength":120},
                        "operation":{"type":"string","enum":["start","continue"]},
                        "source":{"type":"string","minLength":1,"maxLength":1400},
                        "authorization":{"type":"string","enum":["now","condition","later","discussion","denied","unclear"]},
                        "verb":{"type":"string","minLength":1,"maxLength":80},
                        "object":{"type":"string","minLength":1,"maxLength":180}
                    },"required":["recipient","operation","source","authorization"],"additionalProperties":false}},
                    "wait_for":{"type":"array","maxItems":6,"items":{"type":"string","minLength":1,"maxLength":120},"description":"当用户要求「等某任务/前置步骤完成后再做这件事」时，填入前置事项的 matterId 或 latestTaskId（来自【当前事项列表】）。填写后系统会登记为等待步骤、不中止前置任务，并在所有前置任务成功完成后自动启动并带入前置结果。"}
                },"required":["action"],"additionalProperties":false})
            }
            Self::GitHead => {
                json!({"type":"object","properties":{},"additionalProperties":false})
            }
        }
    }
    fn decode(self, args: Value) -> Result<Operation, serde_json::Error> {
        let op = match self {
            Self::Read => Operation::Read(serde_json::from_value(args)?),
            Self::Directory => Operation::Directory(serde_json::from_value(args)?),
            Self::FileInfo => Operation::FileInfo(serde_json::from_value(args)?),
            Self::GitHead => {
                let _: NoArgs = serde_json::from_value(args)?;
                Operation::GitHead
            }
            Self::Delegate => {
                let args: DispatchArgs = serde_json::from_value(args)?;
                if !args.valid() {
                    return Err(serde::de::Error::custom("invalid dispatch fields"));
                }
                Operation::Delegate
            }
        };
        Ok(op)
    }
}

pub fn definitions() -> impl Iterator<Item = (&'static str, &'static str, Value)> {
    CAPABILITIES
        .iter()
        .map(|&kind| (kind.name(), kind.description(), kind.schema()))
}

/// Bot brain has dispatch, read-only history/session query, ask_user, and explicit Nova self-control (`nova_control`) permissions.
/// All real project workspace/code/command work is always delegated to a fresh independent session.
pub fn brain_tools() -> Vec<crate::lyra::tools::Tool> {
    use crate::lyra::tools::Tool;
    vec![
        Tool {
            name: Kind::Delegate.name(),
            description: Kind::Delegate.description().into(),
            parameters: Kind::Delegate.schema(),
        },
        Tool {
            name: "query_history",
            description: "只读查询 Nova 历史会话（按关键词搜索，或 query=\"\" 查看最近会话）。返回匹配会话的 session_id、标题、目录、状态与摘要片段。".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "maxLength": 120, "description": "搜索关键词；留空字符串返回最近会话。" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 12, "description": "最多返回条数，默认 6。" }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "read_session",
            description: "只读读取某个历史会话或工作会话的公开对话要点（不含私密推理与原始大日志），用于回答用户对具体历史会话或任务细节的追问。".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "minLength": 1, "maxLength": 120, "description": "要查看的会话 ID（来自 query_history 或当前事项列表的 latestSessionId）。" }
                },
                "required": ["session_id"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "ask_user",
            description: "仅当缺少会影响执行方向的关键决定时单独调用，提出一个简短清晰的问题，尽量提供 2-4 个可直接点击的选项。如果问题属于某个已有事项，带上 matter_id。不要询问密码或密钥。".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string", "minLength": 1, "maxLength": 360 },
                    "options": { "type": "array", "maxItems": 6, "items": { "type": "string", "minLength": 1, "maxLength": 100 } },
                    "title": { "type": "string", "maxLength": 80 },
                    "matter_id": { "type": "string", "maxLength": 120, "description": "可选：若问题归属某个已有事项，填入对应 matterId。" }
                },
                "required": ["question"],
                "additionalProperties": false
            }),
        },
        crate::nova_control::tool_definition(),
    ]
}

#[cfg(test)]
pub fn delegate_tool() -> crate::lyra::tools::Tool {
    crate::lyra::tools::Tool {
        name: Kind::Delegate.name(),
        description: Kind::Delegate.description().into(),
        parameters: Kind::Delegate.schema(),
    }
}

pub fn is_read_query(name: &str) -> bool {
    matches!(name, "query_history" | "read_session")
}

pub fn is_handoff_action(name: &str) -> bool {
    matches!(name, "delegate_work" | "ask_user")
}

pub fn validate_query(name: &str, args: &Value) -> Result<(), &'static str> {
    let Some(obj) = args.as_object() else { return Err("需要结构化参数"); };
    match name {
        "query_history"
            if obj.keys().all(|k| matches!(k.as_str(), "query" | "limit"))
                && args["query"].as_str().is_some_and(|q| q.chars().count() <= 120)
                && obj.get("limit").is_none_or(|v| v.as_u64().is_some_and(|n| (1..=12).contains(&n))) => Ok(()),
        "read_session"
            if obj.len() == 1
                && args["session_id"].as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 120) => Ok(()),
        _ => Err("请核对查询参数，不要添加未声明字段。"),
    }
}

pub fn validate_action(name: &str, args: &Value) -> Result<(), &'static str> {
    let Some(obj) = args.as_object() else { return Err("需要结构化参数"); };
    match name {
        "delegate_work" => validate_delegate(args),
        "ask_user"
            if obj.keys().all(|k| matches!(k.as_str(), "question" | "options" | "title" | "matter_id"))
                && args["question"].as_str().is_some_and(|q| !q.trim().is_empty() && q.chars().count() <= 360)
                && obj.get("title").is_none_or(|v| v.as_str().is_some_and(|s| s.chars().count() <= 80))
                && obj.get("matter_id").is_none_or(|v| v.as_str().is_some_and(|s| s.chars().count() <= 120))
                && obj.get("options").is_none_or(|v| v.as_array().is_some_and(|a| a.len() <= 6 &&
                    a.iter().all(|o| o.as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 100)))) => Ok(()),
        _ => Err("请核对派单或提问的参数，不要添加其他指令。"),
    }
}

pub fn validate_delegate(args: &Value) -> Result<(), &'static str> {
    if !args.is_object() {
        return Err("delegate_work 参数必须是 JSON 对象，且包含 action（\"start\" 或 \"continue\"）。");
    }
    Kind::Delegate
        .decode(args.clone())
        .map(|_| ())
        .map_err(|_| {
            "delegate_work 参数无效：action 必须为 \"start\" 或 \"continue\"，字段需在允许范围内且不接受未声明字段。"
        })
}

pub fn operation(name: &str, args: &Value) -> Result<Operation, &'static str> {
    const INVALID: &str = "当前 Bot 快查不支持这个工具或参数，未执行、未派发。";
    let kind = CAPABILITIES
        .iter()
        .copied()
        .find(|k| k.name() == name)
        .ok_or(INVALID)?;
    // serde unit-like empty structs may accept other JSON shapes; only objects
    // are ever valid tool arguments.
    if !args.is_object() {
        return Err(INVALID);
    }
    let op = kind.decode(args.clone()).map_err(|_| INVALID)?;
    if matches!(&op, Operation::Read(args) if args.offset == Some(0) || args.limit == Some(0)) {
        return Err(INVALID);
    }
    Ok(op)
}

fn blocked(e: io::Error) -> Probe {
    Probe::Blocked(
        match e.kind() {
            io::ErrorKind::PermissionDenied => "目标机拒绝访问，未尝试其他权限。",
            io::ErrorKind::NotFound => "目标机上找不到这个路径。",
            _ => "目标机无法读取该路径。",
        }
        .into(),
    )
}

fn directory(path: &Path, only: &str, authorized: &AtomicBool) -> Probe {
    let entries = match fs::read_dir(path) {
        Ok(it) => it,
        Err(e) => return blocked(e),
    };
    authorized.store(true, Ordering::Release);
    let mut rows = Vec::new();
    let mut size = 0;
    for (i, entry) in entries.enumerate() {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => return blocked(e),
        };
        if i == ENTRY_CAP {
            return Probe::Delegate;
        }
        let ty = match entry.file_type() {
            Ok(t) => t,
            Err(e) => return blocked(e),
        };
        if only == "dirs" && !ty.is_dir() || only == "files" && !ty.is_file() {
            continue;
        }
        let label = if ty.is_dir() {
            "目录"
        } else if ty.is_file() {
            "文件"
        } else {
            "其他"
        };
        let name: String = entry
            .file_name()
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_control() { '�' } else { c })
            .collect();
        let row = format!("[{label}] {name}");
        size += row.len() + 1;
        if size > BYTE_CAP {
            return Probe::Delegate;
        }
        rows.push(row);
    }
    rows.sort_unstable();
    Probe::Answer(if rows.is_empty() {
        "目录为空。".into()
    } else {
        rows.join("\n")
    })
}

fn read_regular(
    path: &Path,
    cap: usize,
    authorized: &AtomicBool,
) -> Result<(Vec<u8>, bool), Probe> {
    // Inspect before open to avoid special devices and FIFOs. A Unix nonblocking
    // open closes the FIFO replacement race; verify the opened handle too.
    match fs::metadata(path) {
        Ok(m) if m.is_file() => (),
        Ok(_) => return Err(Probe::Blocked("不是普通文件，未读取。".into())),
        Err(e) => return Err(blocked(e)),
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = opts.open(path).map_err(blocked)?;
    if !file.metadata().map_err(blocked)?.is_file() {
        return Err(Probe::Blocked("不是普通文件，未读取。".into()));
    }
    authorized.store(true, Ordering::Release);
    let mut data = Vec::new();
    file.take(cap as u64 + 1)
        .read_to_end(&mut data)
        .map_err(blocked)?;
    let complete = data.len() <= cap;
    data.truncate(cap);
    if data.contains(&0) {
        return Err(Probe::Delegate);
    }
    Ok((data, complete))
}

fn read_text(path: &Path, args: ReadArgs, authorized: &AtomicBool) -> Probe {
    let (mut data, complete) = match read_regular(path, BYTE_CAP, authorized) {
        Ok(out) => out,
        Err(e) => return e,
    };
    if !complete {
        let Some(end) = data.iter().rposition(|&b| b == b'\n') else {
            return Probe::Delegate;
        };
        data.truncate(end + 1);
    }
    let Ok(text) = std::str::from_utf8(&data) else {
        return Probe::Delegate;
    };
    if args.offset.is_none() && args.limit.is_none() {
        return if complete {
            Probe::Answer(text.to_owned())
        } else {
            Probe::Delegate
        };
    }
    let offset = args.offset.unwrap_or(1);
    let limit = args.limit.unwrap_or(usize::MAX);
    let mut lines = text.lines().enumerate().skip(offset - 1);
    let requested = lines
        .by_ref()
        .take(limit)
        .map(|(i, line)| format!("{}|{line}", i + 1))
        .collect::<Vec<_>>();
    if requested.len() < limit && !complete {
        return Probe::Delegate;
    }
    if requested.is_empty() {
        return Probe::Blocked("目标文件没有所请求的行。".into());
    }
    let mut output = requested.join("\n");
    if !complete || lines.next().is_some() {
        output.push_str("\n[仅显示请求的行，文件还有其他内容]");
    }
    if output.len() > BYTE_CAP {
        return Probe::Delegate;
    }
    Probe::Answer(output)
}

fn file_info(path: &Path, authorized: &AtomicBool) -> Probe {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return blocked(e),
    };
    authorized.store(true, Ordering::Release);
    let kind = if meta.is_dir() {
        "directory"
    } else if meta.is_file() {
        "file"
    } else {
        "other"
    };
    let last_modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    Probe::Answer(json!({"kind":kind,"bytes":meta.is_file().then(||meta.len()),"modifiedUnixSeconds":last_modified}).to_string())
}

async fn bounded_with(
    slots: &'static tokio::sync::Semaphore,
    budget: Duration,
    f: impl FnOnce(&AtomicBool) -> Probe + Send + 'static,
) -> Probe {
    let Ok(permit) = slots.try_acquire() else {
        return Probe::Blocked("目标机快查正忙，尚未确认访问权限，没有转交。".into());
    };
    let authorized = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&authorized);
    // Blocking disk I/O may outlive the deadline. Hold its slot until it actually exits
    // and never emit a result from it later. A timed-out permission/path check is not a handoff.
    let job = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f(&observed)
    });
    match tokio::time::timeout(budget, job).await {
        Ok(Ok(out)) => out,
        Ok(Err(_)) => Probe::Blocked("快查已中断。".into()),
        Err(_) if authorized.load(Ordering::Acquire) => Probe::Delegate,
        Err(_) => Probe::Blocked("目标机没有及时确认读取权限，未读取或转交。".into()),
    }
}

// Validate user/model syntax before canonicalizing; in particular C:foo and
// alternate data streams are not regular current-workspace filenames on Windows.
fn ordinary_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\0') {
        return false;
    }
    let normalized = path.replace('\\', "/");
    if normalized.starts_with("//") || normalized.split('/').any(|part| part == "..") {
        return false;
    }
    if !cfg!(windows) {
        return true;
    }
    windows_path_syntax(&normalized)
}

fn windows_path_syntax(path: &str) -> bool {
    let b = path.as_bytes();
    let tail = if b.len() >= 2 && b[1] == b':' {
        if !b[0].is_ascii_alphabetic() || b.get(2) != Some(&b'/') {
            return false;
        }
        &path[3..]
    } else {
        if path.starts_with('/') {
            return false;
        }
        path
    };
    !tail.contains(':')
        && !tail.split('/').any(|part| {
            let base = part
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
            ) || base
                .strip_prefix("COM")
                .or_else(|| base.strip_prefix("LPT"))
                .is_some_and(|n| {
                    matches!(
                        n,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
        })
}

#[cfg(windows)]
fn local_drive(drive: u8) -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let root = [
        drive.to_ascii_uppercase() as u16,
        b':' as u16,
        b'\\' as u16,
        0,
    ];
    // SAFETY: root is a live NUL-terminated UTF-16 absolute volume root.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

// Check path scope before doing real work. Relative, absolute in-project, and
// ordinary files in symlinked workspaces use the same canonical check.
pub const OUT_OF_SCOPE: &str = "快查只允许读取当前工作目录中的本地路径。";

fn lexical_scope(root: &Path, path: &str) -> bool {
    let candidate = Path::new(path);
    path.len() <= 2048
        && ordinary_path(path)
        && !candidate.components().any(|c| c == Component::ParentDir)
        && (!candidate.is_absolute() || candidate.starts_with(root))
}

fn scoped(root: &Path, path: &str) -> Result<PathBuf, Probe> {
    let outside = || Probe::Blocked(OUT_OF_SCOPE.into());
    if !lexical_scope(root, path) {
        return Err(outside());
    }
    let requested = Path::new(path);
    let root = fs::canonicalize(root).map_err(blocked)?;
    #[cfg(windows)]
    match root.components().next() {
        Some(Component::Prefix(prefix))
            if match prefix.kind() {
                std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) => {
                    local_drive(letter)
                }
                _ => false,
            } =>
        {
            ()
        }
        _ => return Err(outside()),
    }
    // Resolve using the originally scoped root so an absolute requested path uses
    // its original notation (e.g. a project reached by a symlink).
    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };
    let full = fs::canonicalize(candidate).map_err(blocked)?;
    if !full.starts_with(root) {
        return Err(outside());
    }
    Ok(full)
}

fn git_head(root: &Path, authorized: &AtomicBool) -> Probe {
    // Never invoke git or honor hooks, filters, environment, gitdir pointers,
    // external worktree config, or a repository's instructions.
    let git = match scoped(root, ".git") {
        Ok(p) => p,
        Err(e) => return e,
    };
    match fs::symlink_metadata(&git) {
        Ok(meta) if !meta.is_dir() => {
            return Probe::Blocked("快查不能通过 Git 工作树的外部路径读取 HEAD。".into())
        }
        Err(e) => return blocked(e),
        _ => (),
    }
    let head = match scoped(root, ".git/HEAD") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let (bytes, complete) = match read_regular(&head, 512, authorized) {
        Ok(out) => out,
        Err(e) => return e,
    };
    if !complete {
        return Probe::Blocked("Git HEAD 内容不是标准引用。".into());
    }
    let Ok(value) = std::str::from_utf8(&bytes) else {
        return Probe::Blocked("Git HEAD 不是文本。".into());
    };
    let value = value.trim();
    if let Some(branch) = value
        .strip_prefix("ref: refs/heads/")
        .filter(|b| !b.is_empty() && !b.chars().any(|c| c.is_control() || c.is_whitespace()))
    {
        Probe::Answer(json!({"branch":branch,"detached":false}).to_string())
    } else if matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Probe::Answer(json!({"head":value,"detached":true}).to_string())
    } else {
        Probe::Blocked("Git HEAD 内容不是标准分支引用或提交号。".into())
    }
}

pub async fn execute(root: PathBuf, op: Operation) -> Probe {
    if matches!(op, Operation::Delegate) {
        return Probe::Delegate;
    }
    bounded_with(&SLOTS, DEADLINE, move |authorized| match op {
        Operation::GitHead => git_head(&root, authorized),
        Operation::Read(args) => match scoped(&root, &args.path) {
            Ok(path) => read_text(&path, args, authorized),
            Err(e) => e,
        },
        Operation::Directory(args) => match scoped(&root, &args.path) {
            Ok(path) => directory(&path, "all", authorized),
            Err(e) => e,
        },
        Operation::FileInfo(args) => match scoped(&root, &args.path) {
            Ok(path) => file_info(&path, authorized),
            Err(e) => e,
        },
        Operation::Delegate => unreachable!("handled before disk queue"),
    })
    .await
}

// Deliberately separate grant, not a model-exposed capability: a local
// volume root is readable only when the user directly asks to list that root.
pub async fn explicit_drive_root(drive: String, only: String) -> Result<Probe, String> {
    if drive.len() != 1
        || !drive.as_bytes()[0].is_ascii_alphabetic()
        || !matches!(only.as_str(), "all" | "dirs" | "files")
    {
        return Err("无效的盘符或列表类型。".into());
    }
    #[cfg(windows)]
    return Ok(bounded_with(&SLOTS, DEADLINE, move |authorized| {
        if !local_drive(drive.as_bytes()[0]) {
            return Probe::Blocked("不是可快查的本地盘符，未读取。".into());
        }
        directory(
            &PathBuf::from(format!(r"{}:\", drive.to_ascii_uppercase())),
            &only,
            authorized,
        )
    })
    .await);
    #[cfg(not(windows))]
    Ok(Probe::Blocked(
        "当前目标机不是 Windows，没有这个盘符。".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn brain_tools_are_strictly_dispatch_query_ask_and_nova_control() {
        let names = brain_tools().into_iter().map(|t| t.name).collect::<Vec<_>>();
        assert_eq!(
            names,
            vec!["delegate_work", "query_history", "read_session", "ask_user", "nova_control"]
        );
        assert!(validate_action("ask_user", &json!({"question":"格式？","options":["CSV","JSON"],"matter_id":"m-1"})).is_ok());
        assert!(validate_action("ask_user", &json!({"question":"  "})).is_err());
        assert!(validate_query("query_history", &json!({"query":"配置","limit":5})).is_ok());
        assert!(validate_query("query_history", &json!({"query":"","threadId":"other"})).is_err());
        assert!(validate_query("read_session", &json!({"session_id":"abc-123"})).is_ok());
        assert!(validate_query("read_session", &json!({"session_id":"  "})).is_err());
        assert!(validate_action("delegate_work", &json!({
            "action": "continue",
            "matter_id": "m-1",
            "title": "排查 Vega 规划与中断",
            "step_title": "定位重复复核",
            "prompt": "检查复核逻辑并修复",
            "reply": "好的，我开个新会话查一下复核逻辑。",
            "delivery": "report",
            "wait_for": ["m-1"]
        })).is_ok());
        assert!(validate_action("delegate_work", &json!({
            "action": "start",
            "wait_for": ["   "]
        })).is_err());
        assert!(validate_action("bash", &json!({"command":"echo"})).is_err());
    }

    #[test]
    fn mixed_dispatch_requires_two_distinct_typed_parts_with_immediate_frames() {
        let good = json!({
            "action":"continue",
            "compound_parts":[
                {"recipient":"m1","operation":"continue","source":"继续日报表","authorization":"now","verb":"resume","object":"日报表"},
                {"recipient":"new","operation":"start","source":"整理月报须经团队批准方可启动","authorization":"condition"}
            ]
        });
        assert!(validate_delegate(&good).is_ok());
        assert!(validate_delegate(&json!({"action":"start"})).is_ok()); // ordinary legacy action
        let mut bad = good.clone(); bad["compound_parts"][1]["recipient"] = json!("m1");
        assert!(validate_delegate(&bad).is_err());
        let mut bad = good.clone(); bad["compound_parts"][1]["authorization"] = json!("now");
        assert!(validate_delegate(&bad).is_err()); // no verb/object proof
        let mut bad = good.clone(); bad["compound_parts"][1]["unknown"] = json!(true);
        assert!(validate_delegate(&bad).is_err());
        let mut bad = good.clone(); bad["compound_parts"][1]["authorization"] = json!("maybe");
        assert!(validate_delegate(&bad).is_err());
        let mut bad = good.clone(); bad["compound_parts"] = json!([]);
        assert!(validate_delegate(&bad).is_err());
        let schema=Kind::Delegate.schema();
        assert_eq!(schema["properties"]["compound_parts"]["items"]["additionalProperties"],json!(false));
    }

    #[test]
    fn schemas_only_allow_typed_operations() {
        let advertised = definitions().map(|(name, _, _)| name).collect::<Vec<_>>();
        for (name, input) in [
            ("read", json!({"path":"README","offset":2,"limit":3})),
            ("list_directory", json!({"path":"."})),
            ("file_info", json!({"path":"README"})),
            ("git_head", json!({})),
            ("delegate_work", json!({"action":"start","delivery":"answer"})),
            ("delegate_work", json!({"action":"continue","context":["config/app.json"],"acceptance":["单测通过"]})),
        ] {
            assert!(advertised.contains(&name));
            assert!(operation(name, &input).is_ok());
        }
        for (name, input) in [
            ("bash", json!({"command":"git status"})),
            ("file_info", json!({"path":".","unsafe":true})),
            ("read", json!({"path":"README","offset":0})),
            ("git_head", json!({"path":"anything"})),
            ("delegate_work", json!([])),
            ("delegate_work", json!({})),
            ("delegate_work", json!({"action":"start","delivery":"unknown"})),
            ("delegate_work", json!({"action":"shell"})),
            ("delegate_work", json!({"action":"start","threadId":"untrusted"})),
            ("delegate_work", json!({"action":"start","context":["t".repeat(241)]})),
        ] {
            assert!(operation(name, &input).is_err());
        }
    }
    #[test]
    fn windows_device_aliases_are_not_workspace_files() {
        for path in [
            "D:foo",
            "//server/share",
            "//?/D:/",
            "file:stream",
            "D:/d/NUL.txt",
            "com1",
            "d/LPT².txt",
            "/absolute",
        ] {
            assert!(!windows_path_syntax(path), "{path}");
        }
        assert!(windows_path_syntax("D:/work/normal.txt"));
    }

    #[tokio::test]
    async fn explicit_drive_grant_cannot_name_a_file_device_or_share() {
        for drive in ["D:foo", "//server/share", "C:", "ab"] {
            assert!(explicit_drive_root(drive.into(), "all".into())
                .await
                .is_err());
        }
        #[cfg(not(windows))]
        assert!(matches!(
            explicit_drive_root("D".into(), "all".into()).await,
            Ok(Probe::Blocked(_))
        ));
    }

    #[tokio::test]
    async fn only_authorized_slow_io_can_handoff_and_saturation_never_bypasses_scope() {
        static ALLOWED: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        static UNKNOWN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let budget = Duration::from_millis(200);
        let (allowed, unknown) = tokio::join!(
            bounded_with(&ALLOWED, budget, |ok| {
                ok.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(650));
                Probe::Answer("late".into())
            }),
            bounded_with(&UNKNOWN, budget, |_| {
                std::thread::sleep(Duration::from_millis(650));
                Probe::Blocked("late denied".into())
            }),
        );
        assert_eq!(allowed, Probe::Delegate);
        assert!(matches!(unknown, Probe::Blocked(_)));
        assert!(matches!(
            bounded_with(&ALLOWED, DEADLINE, |_| panic!("saturated")).await,
            Probe::Blocked(_)
        ));
    }

    #[tokio::test]
    async fn real_fs_receipts_for_text_metadata_and_git_without_shell() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().to_path_buf();
        fs::write(cwd.join("a"), "abc\nline two\nthird").unwrap();
        fs::write(
            cwd.join("large"),
            ["first\nsecond\n", &"x".repeat(30_000)].concat(),
        )
        .unwrap();
        fs::create_dir(cwd.join(".git")).unwrap();
        fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/feature/quick\n").unwrap();
        let run = |name, args| execute(cwd.clone(), operation(name, &args).unwrap());
        assert_eq!(
            run("read", json!({"path":"a"})).await,
            Probe::Answer("abc\nline two\nthird".into())
        );
        assert_eq!(
            run("read", json!({"path":"large","limit":2})).await,
            Probe::Answer("1|first\n2|second\n[仅显示请求的行，文件还有其他内容]".into())
        );
        assert_eq!(run("read", json!({"path":"large"})).await, Probe::Delegate);
        assert!(
            matches!(run("file_info",json!({"path":"a"})).await, Probe::Answer(s) if serde_json::from_str::<Value>(&s).unwrap()["bytes"] == 18)
        );
        assert_eq!(
            run("git_head", json!({})).await,
            Probe::Answer(r#"{"branch":"feature/quick","detached":false}"#.into())
        );
        assert!(
            matches!(run("list_directory",json!({"path":"."})).await, Probe::Answer(s) if s.contains("[文件] a"))
        );
        assert!(matches!(
            run("file_info", json!({"path":"../gone"})).await,
            Probe::Blocked(_)
        ));
        assert!(matches!(
            run("read", json!({"path":"missing"})).await,
            Probe::Blocked(_)
        ));
        for i in 0..ENTRY_CAP {
            fs::write(cwd.join(i.to_string()), "").unwrap();
        }
        assert_eq!(
            run("list_directory", json!({"path":"."})).await,
            Probe::Delegate
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinks_do_not_expand_scope() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), "never returned").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        for (name, args) in [
            ("read", json!({"path":"link/secret"})),
            ("file_info", json!({"path":"link/secret"})),
            ("list_directory", json!({"path":"link"})),
        ] {
            assert!(matches!(
                execute(root.path().into(), operation(name, &args).unwrap()).await,
                Probe::Blocked(_)
            ));
        }
    }
}
