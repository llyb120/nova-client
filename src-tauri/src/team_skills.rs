//! 团队 Skills：经中转站 `/v2/skills` 按群组同步，缓存只落在 `<config_dir>/team-skills/`。
//!
//! 硬性隔离：
//! - 绝不写入 `<config_dir>/skills/`、`alkaid/skills/` 或 `~/.agents/skills/`；
//! - 绝不由 `lyra::prompt::load_skills` 载入 system prompt；
//! - 只有会话显式 `/team:<name>` 才追加到 `Thread.team_skills`，再由 dynamic_prompt 生效，
//!   因此其他会话（含新建会话）完全不受影响。

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

pub const EV_TEAM_SKILLS_CHANGED: &str = "team-skills:changed";

/// 单个 `SKILL.md` 上限
pub(crate) const MAX_SKILL_MD_BYTES: usize = 512 * 1024;
/// 单个 skill 的文件数上限（含 SKILL.md）
pub(crate) const MAX_SKILL_FILES: usize = 100;
/// 单个 skill 解码后的总字节上限
pub(crate) const MAX_SKILL_TOTAL_BYTES: usize = 20 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TeamSkillFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TeamSkillInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub author_name: String,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default)]
    pub local_path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TeamSkillDetail {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub files: Vec<TeamSkillFile>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub author_name: String,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub digest: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct TeamSkillIndex {
    #[serde(default)]
    pub scope_key: String,
    #[serde(default)]
    pub skills: Vec<TeamSkillInfo>,
    #[serde(default)]
    pub synced_at: i64,
}

fn root_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("team-skills")
}

fn items_dir(config_dir: &Path) -> PathBuf {
    root_dir(config_dir).join("items")
}

fn index_path(config_dir: &Path) -> PathBuf {
    root_dir(config_dir).join("index.json")
}

fn read_index(config_dir: &Path) -> TeamSkillIndex {
    std::fs::read_to_string(index_path(config_dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_index(config_dir: &Path, index: &TeamSkillIndex) {
    let _ = std::fs::create_dir_all(root_dir(config_dir));
    if let Ok(raw) = serde_json::to_string_pretty(index) {
        let _ = std::fs::write(index_path(config_dir), raw);
    }
}

/// 作用域键：规范化后的中转地址 + 群组。中转站或群组一变，旧缓存立即不可见。
pub fn scope_key(server: &str, groups: &str) -> String {
    format!(
        "{}|{}",
        crate::relay::resolve_relay_server(server),
        crate::relay::normalize_groups_csv(groups)
    )
}

fn app_require_scope(app: &AppHandle) -> Result<(PathBuf, String), String> {
    let state = app.state::<crate::AppState>();
    let config_dir = state.config_dir.clone();
    let settings = state.settings.lock().unwrap();
    if !settings.team_skills_enabled {
        return Err("团队 Skills 已在「设置 → 团队」关闭".into());
    }
    if settings.relay_token.trim().is_empty() {
        return Err("尚未配置中转站身份 Token（设置 → 团队）".into());
    }
    if crate::relay::resolve_relay_server(&settings.relay_server).is_empty() {
        return Err("尚未配置中转站地址（设置 → 团队）".into());
    }
    Ok((
        config_dir,
        scope_key(&settings.relay_server, &settings.relay_groups),
    ))
}

fn relay_of(app: &AppHandle) -> std::sync::Arc<crate::relay::RelayManager> {
    app.state::<crate::AppState>().relay.clone()
}

// ===== 校验与规范化（纯函数，便于单测） =====

/// 团队 skill 名称：只允许 `[A-Za-z0-9._-]`，空格转 `-`，去首尾 `.`/`-`，长度 1..=64。
pub fn validate_skill_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("skill 名称不能为空".into());
    }
    let mut out = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if ch == ' ' {
            out.push('-');
        } else {
            return Err(format!("skill 名称只能包含字母、数字、点、下划线和中划线：{trimmed}"));
        }
    }
    let out = out.trim_matches('.').trim_matches('-').to_string();
    if out.is_empty() || out == "." || out == ".." {
        return Err("无效的 skill 名称".into());
    }
    if out.chars().count() > 64 {
        return Err("skill 名称过长（上限 64 个字符）".into());
    }
    Ok(out)
}

/// 辅助文件路径：统一正斜杠，拒绝绝对路径、盘符、`..`、NUL 与空段。
pub fn validate_relative_path(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err("文件路径不能为空".into());
    }
    if normalized.contains('\0') {
        return Err(format!("文件路径包含非法字符：{raw}"));
    }
    let bytes = normalized.as_bytes();
    if bytes[0] == b'/' {
        return Err(format!("文件路径必须是相对路径：{raw}"));
    }
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(format!("文件路径必须是相对路径：{raw}"));
    }
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!("文件路径不能包含空段或 ..：{raw}"));
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

/// 规范化 `SKILL.md`：缺 frontmatter 自动补齐；已有 frontmatter 时按入参覆写/补齐 description。
/// 入参 `description` 非空则用户意图优先（编辑器改了描述必须真的生效）；
/// 仅当入参为空时才保留 frontmatter 原值。
/// 返回 `(规范化后的正文, 生效的 description)`。
pub fn normalize_skill_markdown(name: &str, description: &str, content: &str) -> (String, String) {
    let body = content.replace("\r\n", "\n");
    let trimmed = body.trim_start();
    let wanted = description.trim();
    let mut head = String::new();
    head.push_str("---\n");
    head.push_str(&format!("name: {name}\n"));
    if !wanted.is_empty() {
        head.push_str(&format!("description: {wanted}\n"));
    }
    head.push_str("---\n\n");
    let body_of = |content: &str| {
        let mut out = content.to_string();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out
    };
    if !trimmed.starts_with("---") {
        let rest = body_of(trimmed.trim_end());
        return (format!("{head}{rest}"), wanted.to_string());
    }
    let existing = crate::skills::frontmatter_value(trimmed, "description").unwrap_or_default();
    if wanted.is_empty() {
        return (trimmed.to_string(), existing);
    }
    let mut lines: Vec<String> = trimmed.split('\n').map(str::to_string).collect();
    let close = lines
        .iter()
        .skip(1)
        .position(|line| line.trim() == "---")
        .map(|index| index + 1);
    let Some(close) = close else {
        // frontmatter 没有收尾行：当成普通正文补齐。
        let rest = body_of(trimmed.trim_end());
        return (format!("{head}{rest}"), wanted.to_string());
    };
    if existing == wanted {
        return (trimmed.to_string(), existing);
    }
    let target = lines[1..close]
        .iter()
        .position(|line| line.trim_start().starts_with("description:"))
        .map(|offset| offset + 1);
    match target {
        Some(index) => lines[index] = format!("description: {wanted}"),
        None => lines.insert(close, format!("description: {wanted}")),
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    (out, wanted.to_string())
}

fn file_payload_bytes(file: &TeamSkillFile) -> usize {
    if let Some(text) = file.content.as_ref() {
        return text.len();
    }
    file.content_base64
        .as_ref()
        .map(|raw| raw.trim().len() / 4 * 3)
        .unwrap_or(0)
}

/// 组装规范详情：校验名称/文件路径，合并 `SKILL.md` 与辅助文件（去重、绝不重复写 SKILL.md），
/// 并校验体积与数量上限。
pub fn build_detail_from_content(
    name: &str,
    description: &str,
    content: &str,
    extra_files: Vec<TeamSkillFile>,
) -> Result<TeamSkillDetail, String> {
    let name = validate_skill_name(name)?;
    if content.trim().is_empty() {
        return Err("SKILL.md 正文不能为空".into());
    }
    let (content, description) = normalize_skill_markdown(&name, description, content);
    if content.len() > MAX_SKILL_MD_BYTES {
        return Err("SKILL.md 超过 512 KiB 上限".into());
    }
    let mut seen: HashMap<String, ()> = HashMap::new();
    seen.insert("skill.md".into(), ());
    let mut total = content.len();
    let mut files = Vec::new();
    for file in extra_files {
        let path = validate_relative_path(&file.path)?;
        if seen.insert(path.to_ascii_lowercase(), ()).is_some() {
            continue;
        }
        total += file_payload_bytes(&file);
        files.push(TeamSkillFile { path, ..file });
    }
    if files.len() + 1 > MAX_SKILL_FILES {
        return Err(format!("单个团队 skill 最多 {MAX_SKILL_FILES} 个文件"));
    }
    if total > MAX_SKILL_TOTAL_BYTES {
        return Err("团队 skill 解码后超过 20 MiB 上限".into());
    }
    Ok(TeamSkillDetail {
        name,
        description,
        content,
        files,
        author: String::new(),
        author_name: String::new(),
        updated_at: crate::threads::now_ms(),
        digest: String::new(),
    })
}

/// 目录 → 详情（递归查找 `SKILL.md`）。
pub fn read_skill_path_to_detail(path: &Path) -> Result<TeamSkillDetail, String> {
    if !path.exists() {
        return Err(format!("路径不存在：{}", path.display()));
    }
    if path.is_file() {
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ext != "zip" {
            return Err("仅支持包含 SKILL.md 的目录或 .zip 压缩包".into());
        }
        let bytes = std::fs::read(path).map_err(|error| format!("读取压缩包失败：{error}"))?;
        return read_skill_zip_bytes_to_detail(&bytes);
    }
    let skill_md = if path.join("SKILL.md").is_file() {
        path.join("SKILL.md")
    } else {
        crate::skills::find_skill_md(path, 4).ok_or_else(|| "目录中没有 SKILL.md".to_string())?
    };
    let root = skill_md
        .parent()
        .ok_or_else(|| "SKILL.md 路径异常".to_string())?
        .to_path_buf();
    let (meta_name, description) = crate::skills::read_skill_meta(&skill_md);
    let content =
        std::fs::read_to_string(&skill_md).map_err(|error| format!("读取 SKILL.md 失败：{error}"))?;
    let folder = root
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let name = if meta_name.trim().is_empty() {
        folder
    } else {
        meta_name
    };
    let files = crate::skills::collect_skill_files(&root)?
        .into_iter()
        .map(|(path, content, content_base64)| TeamSkillFile {
            path,
            content,
            content_base64,
        })
        .collect();
    build_detail_from_content(&name, &description, &content, files)
}

/// zip → 详情：安全解压（拒绝绝对路径与 `..`），取最浅的 `SKILL.md` 作为根。
pub fn read_skill_zip_bytes_to_detail(bytes: &[u8]) -> Result<TeamSkillDetail, String> {
    if bytes.is_empty() {
        return Err("团队 skill 压缩包为空".into());
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("zip 损坏：{error}"))?;
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("读取 zip 条目失败：{error}"))?;
        if entry.is_dir() {
            continue;
        }
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| format!("zip 含非法路径：{:?}", entry.name()))?
            .to_path_buf();
        let rel = enclosed.to_string_lossy().replace('\\', "/");
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|error| format!("读取 zip 条目失败：{error}"))?;
        total += data.len();
        if total > MAX_SKILL_TOTAL_BYTES {
            return Err("团队 skill 压缩包解码后超过 20 MiB 上限".into());
        }
        entries.push((rel, data));
    }
    let md = entries
        .iter()
        .enumerate()
        .filter(|(_, (path, _))| {
            path.eq_ignore_ascii_case("SKILL.md") || path.to_ascii_lowercase().ends_with("/skill.md")
        })
        .min_by_key(|(_, (path, _))| path.matches('/').count())
        .map(|(index, _)| index)
        .ok_or_else(|| "zip 中未找到 SKILL.md".to_string())?;
    let md_path = entries[md].0.clone();
    let prefix = match md_path.rfind('/') {
        Some(at) => md_path[..=at].to_string(),
        None => String::new(),
    };
    let content = String::from_utf8(entries[md].1.clone())
        .map_err(|_| "SKILL.md 不是 UTF-8 文本".to_string())?;
    let description = crate::skills::frontmatter_value(&content, "description").unwrap_or_default();
    let folder = prefix
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    let meta_name = crate::skills::frontmatter_value(&content, "name")
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(folder);
    let mut files = Vec::new();
    for (path, data) in entries {
        if path == md_path || !path.starts_with(&prefix) {
            continue;
        }
        let rel = path[prefix.len()..].to_string();
        if rel.is_empty() {
            continue;
        }
        match String::from_utf8(data) {
            Ok(text) => files.push(TeamSkillFile {
                path: rel,
                content: Some(text),
                content_base64: None,
            }),
            Err(error) => files.push(TeamSkillFile {
                path: rel,
                content: None,
                content_base64: Some(
                    base64::engine::general_purpose::STANDARD.encode(error.into_bytes()),
                ),
            }),
        }
    }
    build_detail_from_content(&meta_name, &description, &content, files)
}

/// 落盘到 `team-skills/items/<name>/`：先写临时目录再整体替换，写一半崩溃不会留下半截 skill。
pub fn materialize_skill(config_dir: &Path, detail: &TeamSkillDetail) -> Result<PathBuf, String> {
    let name = validate_skill_name(&detail.name)?;
    let dest = items_dir(config_dir).join(&name);
    let staging = root_dir(config_dir).join(format!(".staging-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_dir_all(&staging);
    let result = (|| -> Result<(), String> {
        std::fs::create_dir_all(&staging)
            .map_err(|error| format!("创建团队 skill 目录失败：{error}"))?;
        std::fs::write(staging.join("SKILL.md"), detail.content.as_bytes())
            .map_err(|error| format!("写入 SKILL.md 失败：{error}"))?;
        for file in &detail.files {
            let rel = validate_relative_path(&file.path)?;
            if rel.eq_ignore_ascii_case("SKILL.md") {
                continue;
            }
            let mut target = staging.clone();
            for part in rel.split('/') {
                target.push(part);
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("创建目录失败：{error}"))?;
            }
            let bytes = match (file.content.as_ref(), file.content_base64.as_ref()) {
                (Some(text), _) => text.as_bytes().to_vec(),
                (None, Some(raw)) => base64::engine::general_purpose::STANDARD
                    .decode(raw.trim())
                    .map_err(|error| format!("{rel} 的 base64 解码失败：{error}"))?,
                (None, None) => Vec::new(),
            };
            std::fs::write(&target, bytes).map_err(|error| format!("写入 {rel} 失败：{error}"))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    if dest.exists() {
        let _ = std::fs::remove_dir_all(&dest);
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = std::fs::rename(&staging, &dest) {
        // 跨盘/被占用时退回逐文件复制。
        let copied = copy_dir(&staging, &dest);
        let _ = std::fs::remove_dir_all(&staging);
        copied.map_err(|copy| format!("落盘团队 skill 失败：{error} / {copy}"))?;
    }
    Ok(dest.join("SKILL.md"))
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)?.flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn info_for_detail(detail: &TeamSkillDetail, local_path: &Path) -> TeamSkillInfo {
    TeamSkillInfo {
        name: detail.name.clone(),
        description: detail.description.clone(),
        author: detail.author.clone(),
        author_name: detail.author_name.clone(),
        updated_at: detail.updated_at,
        digest: detail.digest.clone(),
        file_count: detail.files.len() + 1,
        local_path: local_path.to_string_lossy().to_string(),
    }
}

// ===== 本地查询 =====

/// 当前作用域下已落盘的团队 Skill；作用域不匹配或为 None 时返回空。
pub fn load_cached_skills(config_dir: &Path, scope: Option<&str>) -> Vec<TeamSkillInfo> {
    let Some(scope) = scope else {
        return Vec::new();
    };
    let index = read_index(config_dir);
    if index.scope_key != scope {
        return Vec::new();
    }
    index
        .skills
        .into_iter()
        .filter_map(|mut info| {
            let dir = items_dir(config_dir).join(&info.name);
            if !dir.join("SKILL.md").is_file() {
                return None;
            }
            info.local_path = dir.to_string_lossy().to_string();
            Some(info)
        })
        .collect()
}

/// 已缓存列表（未启用/未配置中转站时为空）：供 command 与 nova_control 回退使用。
pub fn cached_skills(config_dir: &Path, settings: &crate::settings::Settings) -> Vec<TeamSkillInfo> {
    if !team_skills_ready(settings) {
        return Vec::new();
    }
    let scope = scope_key(&settings.relay_server, &settings.relay_groups);
    load_cached_skills(config_dir, Some(&scope))
}

pub fn cached_skills_for_app(app: &AppHandle) -> Vec<TeamSkillInfo> {
    let state = app.state::<crate::AppState>();
    let config_dir = state.config_dir.clone();
    let skills = cached_skills(&config_dir, &state.settings.lock().unwrap());
    skills
}

fn team_skills_ready(settings: &crate::settings::Settings) -> bool {
    settings.team_skills_enabled
        && !settings.relay_token.trim().is_empty()
        && !crate::relay::resolve_relay_server(&settings.relay_server).is_empty()
}

/// 斜杠候选：只有显式 `/team:<name>` 才可用，因此这里只做「可用列表」，不触发任何追加。
pub fn list_team_skill_commands(
    config_dir: &Path,
    settings: &crate::settings::Settings,
) -> Vec<Value> {
    cached_skills(config_dir, settings)
        .into_iter()
        .map(|skill| {
            let description = if skill.description.trim().is_empty() {
                "团队 skill".to_string()
            } else {
                skill.description
            };
            json!({
                "name": format!("team:{}", skill.name),
                "description": description,
                "kind": "团队 skill",
                "input": format!("/team:{} ", skill.name),
            })
        })
        .collect()
}

// ===== 与中转站联动 =====

fn reset_items(config_dir: &Path) {
    let _ = std::fs::remove_dir_all(items_dir(config_dir));
}

/// 本地命中要求：索引作用域一致 + 索引里有该 name + SKILL.md 存在。
/// 否则换中转站/换群组后、下次同步完成前会误用旧群组残留缓存。
fn cached_skill_path(config_dir: &Path, scope: &str, name: &str) -> Option<PathBuf> {
    let index = read_index(config_dir);
    if index.scope_key != scope || !index.skills.iter().any(|item| item.name == name) {
        return None;
    }
    let skill_md = items_dir(config_dir).join(name).join("SKILL.md");
    skill_md.is_file().then_some(skill_md)
}

fn upsert_index_entry(config_dir: &Path, scope: &str, info: &TeamSkillInfo) {
    let mut index = read_index(config_dir);
    if index.scope_key != scope {
        index = TeamSkillIndex {
            scope_key: scope.to_string(),
            skills: Vec::new(),
            synced_at: 0,
        };
        // 作用域变了：旧群组的目录一律不可见，连盘一起清掉（保留本次刚写入的条目）。
        if let Ok(entries) = std::fs::read_dir(items_dir(config_dir)) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy() != info.name {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
    }
    index.skills.retain(|item| item.name != info.name);
    index.skills.push(info.clone());
    index.skills.sort_by(|a, b| a.name.cmp(&b.name));
    index.scope_key = scope.to_string();
    index.synced_at = crate::threads::now_ms();
    write_index(config_dir, &index);
}

fn remove_index_entry(config_dir: &Path, scope: &str, name: &str) {
    let mut index = read_index(config_dir);
    if index.scope_key != scope {
        return;
    }
    index.skills.retain(|item| item.name != name);
    index.synced_at = crate::threads::now_ms();
    write_index(config_dir, &index);
}

/// 主动同步：拉远端列表，按 digest/updatedAt/本地缺失判断增量落盘，清理远端已删除的旧目录。
pub async fn sync_from_relay(app: &AppHandle) -> Result<Vec<TeamSkillInfo>, String> {
    let (config_dir, scope) = app_require_scope(app)?;
    let relay = relay_of(app);
    let (remote, inline) = relay.team_skills_list().await?;
    let index = read_index(&config_dir);
    let scope_changed = index.scope_key != scope;
    if scope_changed {
        reset_items(&config_dir);
    }
    let mut local: HashMap<String, TeamSkillInfo> = if scope_changed {
        HashMap::new()
    } else {
        index
            .skills
            .into_iter()
            .map(|item| (item.name.clone(), item))
            .collect()
    };
    let mut next: Vec<TeamSkillInfo> = Vec::new();
    for remote_info in remote {
        let Ok(name) = validate_skill_name(&remote_info.name) else {
            continue;
        };
        let dir = items_dir(&config_dir).join(&name);
        let stale = local
            .get(&name)
            .is_none_or(|old| old.digest != remote_info.digest || old.updated_at != remote_info.updated_at)
            || !dir.join("SKILL.md").is_file();
        if stale {
            let detail = match inline.iter().find(|item| item.name == remote_info.name || item.name == name) {
                Some(detail) => Ok(detail.clone()),
                None => relay.team_skill_get(&name).await,
            };
            match detail.and_then(|detail| materialize_skill(&config_dir, &detail)) {
                Ok(_) => {}
                Err(error) => eprintln!("[team-skills] 同步 {name} 失败：{error}"),
            }
        }
        local.remove(&name);
        next.push(TeamSkillInfo {
            name: name.clone(),
            local_path: dir.to_string_lossy().to_string(),
            ..remote_info
        });
    }
    for stale_name in local.into_keys() {
        let _ = std::fs::remove_dir_all(items_dir(&config_dir).join(stale_name));
    }
    // items/ 下残留（远端删除且索引里也没有）一并清掉。
    if let Ok(entries) = std::fs::read_dir(items_dir(&config_dir)) {
        for entry in entries.flatten() {
            let folder = entry.file_name().to_string_lossy().to_string();
            if !next.iter().any(|item| item.name == folder) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    write_index(
        &config_dir,
        &TeamSkillIndex {
            scope_key: scope,
            skills: next.clone(),
            synced_at: crate::threads::now_ms(),
        },
    );
    let _ = app.emit(EV_TEAM_SKILLS_CHANGED, json!({}));
    Ok(next)
}

static LAST_QUIET_ERROR: Mutex<String> = Mutex::new(String::new());

/// 后台静默同步：未启用/未配置时直接跳过；404 或网络错误只记日志，不打扰用户。
pub fn sync_from_relay_quiet(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if app_require_scope(&app).is_err() {
            return;
        }
        let Err(error) = sync_from_relay(&app).await else {
            let mut last = LAST_QUIET_ERROR.lock().unwrap();
            last.clear();
            return;
        };
        let mut last = LAST_QUIET_ERROR.lock().unwrap();
        if *last != error {
            eprintln!("[team-skills] 后台同步跳过：{error}");
            *last = error;
        }
    });
}

fn read_cached_detail(
    config_dir: &Path,
    scope: &str,
    name: &str,
) -> Result<TeamSkillDetail, String> {
    let name = validate_skill_name(name)?;
    let dir = items_dir(config_dir).join(&name);
    let skill_md = dir.join("SKILL.md");
    if !skill_md.is_file() {
        return Err(format!("本地没有团队 skill「{name}」的缓存，且未能从中转站获取"));
    }
    let content =
        std::fs::read_to_string(&skill_md).map_err(|error| format!("读取 SKILL.md 失败：{error}"))?;
    let info = load_cached_skills(config_dir, Some(scope))
        .into_iter()
        .find(|item| item.name == name);
    let files = crate::skills::collect_skill_files(&dir)?
        .into_iter()
        .map(|(path, content, content_base64)| TeamSkillFile {
            path,
            content,
            content_base64,
        })
        .collect();
    Ok(TeamSkillDetail {
        name: name.clone(),
        description: info
            .as_ref()
            .map(|item| item.description.clone())
            .unwrap_or_else(|| {
                crate::skills::frontmatter_value(&content, "description").unwrap_or_default()
            }),
        content,
        files,
        author: info.as_ref().map(|item| item.author.clone()).unwrap_or_default(),
        author_name: info
            .as_ref()
            .map(|item| item.author_name.clone())
            .unwrap_or_default(),
        updated_at: info.as_ref().map(|item| item.updated_at).unwrap_or(0),
        digest: info.map(|item| item.digest).unwrap_or_default(),
    })
}

fn prompt_skill(skill_md: &Path, name: &str) -> Result<crate::lyra::prompt::Skill, String> {
    let text = std::fs::read_to_string(skill_md)
        .map_err(|error| format!("读取团队 skill 失败：{error}"))?;
    Ok(crate::lyra::prompt::Skill {
        name: name.to_string(),
        description: crate::skills::frontmatter_value(&text, "description").unwrap_or_default(),
        path: skill_md.to_path_buf(),
    })
}

/// 详情：优先从中转站拉最新并刷新本地落盘，网络失败时回退本地缓存。
pub async fn get_skill_detail(app: &AppHandle, name: &str) -> Result<TeamSkillDetail, String> {
    let (config_dir, scope) = app_require_scope(app)?;
    let name = validate_skill_name(name)?;
    let relay = relay_of(app);
    let remote = relay.team_skill_get(&name).await;
    let Ok(mut detail) = remote else {
        return read_cached_detail(&config_dir, &scope, &name);
    };
    detail.name = name.clone();
    if detail.description.trim().is_empty() {
        detail.description =
            crate::skills::frontmatter_value(&detail.content, "description").unwrap_or_default();
    }
    materialize_skill(&config_dir, &detail)?;
    let dir = items_dir(&config_dir).join(&name);
    upsert_index_entry(&config_dir, &scope, &info_for_detail(&detail, &dir));
    let _ = app.emit(EV_TEAM_SKILLS_CHANGED, json!({}));
    Ok(detail)
}

/// `/team:<name>` 显式触发：确保本地已落盘并返回可供 prompt 使用的 Skill。
pub async fn ensure_local_skill(
    app: &AppHandle,
    name: &str,
) -> Result<crate::lyra::prompt::Skill, String> {
    let (config_dir, scope) = app_require_scope(app)?;
    let name = validate_skill_name(name)?;
    let dir = items_dir(&config_dir).join(&name);
    if let Some(skill_md) = cached_skill_path(&config_dir, &scope, &name) {
        return prompt_skill(&skill_md, &name);
    }
    let relay = relay_of(app);
    let mut detail = relay
        .team_skill_get(&name)
        .await
        .map_err(|error| format!("无法启用 /team:{name}：{error}"))?;
    detail.name = name.clone();
    if detail.description.trim().is_empty() {
        detail.description =
            crate::skills::frontmatter_value(&detail.content, "description").unwrap_or_default();
    }
    let path = materialize_skill(&config_dir, &detail)?;
    upsert_index_entry(&config_dir, &scope, &info_for_detail(&detail, &dir));
    let _ = app.emit(EV_TEAM_SKILLS_CHANGED, json!({}));
    prompt_skill(&path, &name)
}

/// 会话已追加的团队 skill：本地缺失时按需拉取一次，已删除/无法解析的优雅跳过。
pub async fn resolve_session_skills(
    app: &AppHandle,
    names: &[String],
) -> Vec<crate::lyra::prompt::Skill> {
    let mut skills = Vec::new();
    if names.is_empty() {
        return skills;
    }
    let Ok((config_dir, scope)) = app_require_scope(app) else {
        return skills;
    };
    for raw in names {
        let Ok(name) = validate_skill_name(raw) else {
            continue;
        };
        if let Some(skill_md) = cached_skill_path(&config_dir, &scope, &name) {
            if let Ok(skill) = prompt_skill(&skill_md, &name) {
                skills.push(skill);
            }
            continue;
        }
        if let Ok(skill) = ensure_local_skill(app, &name).await {
            skills.push(skill);
        }
    }
    skills
}

async fn publish_detail(app: &AppHandle, detail: TeamSkillDetail) -> Result<TeamSkillInfo, String> {
    let (config_dir, scope) = app_require_scope(app)?;
    let relay = relay_of(app);
    let mut info = relay.team_skill_publish(&detail).await?;
    let materialized = materialize_skill(&config_dir, &detail)?;
    let dir = materialized
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| items_dir(&config_dir).join(&detail.name));
    info.name = detail.name.clone();
    if info.description.trim().is_empty() {
        info.description = detail.description.clone();
    }
    if info.file_count == 0 {
        info.file_count = detail.files.len() + 1;
    }
    info.local_path = dir.to_string_lossy().to_string();
    upsert_index_entry(&config_dir, &scope, &info);
    let _ = app.emit(EV_TEAM_SKILLS_CHANGED, json!({}));
    Ok(info)
}

pub async fn publish_skill(
    app: &AppHandle,
    name: &str,
    description: &str,
    content: &str,
    files: Vec<TeamSkillFile>,
) -> Result<TeamSkillInfo, String> {
    let detail = build_detail_from_content(name, description, content, files)?;
    publish_detail(app, detail).await
}

pub async fn publish_skill_from_path(
    app: &AppHandle,
    path: &Path,
) -> Result<TeamSkillInfo, String> {
    let detail = read_skill_path_to_detail(path)?;
    publish_detail(app, detail).await
}

pub async fn publish_skill_from_zip_bytes(
    app: &AppHandle,
    bytes: &[u8],
) -> Result<TeamSkillInfo, String> {
    let detail = read_skill_zip_bytes_to_detail(bytes)?;
    publish_detail(app, detail).await
}

pub async fn remove_skill(app: &AppHandle, name: &str) -> Result<(), String> {
    let (config_dir, scope) = app_require_scope(app)?;
    let name = validate_skill_name(name)?;
    let relay = relay_of(app);
    relay.team_skill_remove(&name).await?;
    let _ = std::fs::remove_dir_all(items_dir(&config_dir).join(&name));
    remove_index_entry(&config_dir, &scope, &name);
    let _ = app.emit(EV_TEAM_SKILLS_CHANGED, json!({}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn settings_with_relay(token: &str, groups: &str) -> crate::settings::Settings {
        let mut settings = crate::settings::Settings::default();
        // DEFAULT_RELAY_SERVER 为空 = 必须显式填地址，所以测试里显式给一个。
        settings.relay_server = "https://relay.example".into();
        settings.relay_token = token.into();
        settings.relay_groups = groups.into();
        settings
    }

    fn detail(name: &str, body: &str) -> TeamSkillDetail {
        build_detail_from_content(name, "演示技能", body, Vec::new()).unwrap()
    }

    #[test]
    fn skill_names_are_normalized_and_strictly_validated() {
        assert_eq!(validate_skill_name(" Review Code ").unwrap(), "Review-Code");
        assert_eq!(validate_skill_name("a.b-c_d").unwrap(), "a.b-c_d");
        assert_eq!(validate_skill_name("..hidden..").unwrap(), "hidden");
        assert!(validate_skill_name("").is_err());
        assert!(validate_skill_name("..").is_err());
        assert!(validate_skill_name("a/b").is_err());
        assert!(validate_skill_name(&"x".repeat(65)).is_err());
    }

    #[test]
    fn relative_paths_reject_traversal_and_absolute_forms() {
        assert_eq!(validate_relative_path("scripts\\run.ps1").unwrap(), "scripts/run.ps1");
        assert_eq!(validate_relative_path("a/b/c.md").unwrap(), "a/b/c.md");
        for bad in ["", "/etc/passwd", "C:\\x", "a/../../b", "a//b", "./a", "..\\win"] {
            assert!(validate_relative_path(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn markdown_gains_frontmatter_and_description_when_missing() {
        let (content, description) = normalize_skill_markdown("demo", "演示", "正文");
        assert!(content.starts_with("---\nname: demo\ndescription: 演示\n---\n\n正文"));
        assert_eq!(description, "演示");

        let (content, description) =
            normalize_skill_markdown("demo", "补齐", "---\nname: demo\n---\n\n正文\n");
        assert_eq!(description, "补齐");
        assert!(content.contains("description: 补齐"));

        let (content, description) =
            normalize_skill_markdown("demo", "改后的描述", "---\nname: demo\ndescription: 已有\n---\n");
        // 用户在编辑器里改了描述：必须真的覆写 frontmatter，而不是被旧值默默盖掉。
        assert_eq!(description, "改后的描述");
        assert!(content.contains("description: 改后的描述"));
        assert!(!content.contains("description: 已有"));

        let (content, description) =
            normalize_skill_markdown("demo", "", "---\nname: demo\ndescription: 已有\n---\n");
        // 入参没给描述：保留 frontmatter 原值，一个字也不改。
        assert_eq!(description, "已有");
        assert_eq!(content, "---\nname: demo\ndescription: 已有\n---\n");
    }

    #[test]
    fn cached_skill_path_requires_the_matching_scope() {
        let dir = tempfile::tempdir().unwrap();
        let detail = detail("demo", "正文");
        let skill_md = materialize_skill(dir.path(), &detail).unwrap();
        let scope_a = scope_key("https://relay.example", "alpha");
        upsert_index_entry(
            dir.path(),
            &scope_a,
            &info_for_detail(&detail, skill_md.parent().unwrap()),
        );
        assert!(cached_skill_path(dir.path(), &scope_a, "demo").is_some());
        // 换群组后、下次同步完成前：旧群组残留缓存绝不能被 /team:<name> 命中。
        let scope_b = scope_key("https://relay.example", "beta");
        assert!(cached_skill_path(dir.path(), &scope_b, "demo").is_none());
        // 索引里没有的名字不算命中（即使磁盘上恰好有同名目录）。
        assert!(cached_skill_path(dir.path(), &scope_a, "other").is_none());
    }

    #[test]
    fn switching_scope_clears_other_groups_files_on_upsert() {
        let dir = tempfile::tempdir().unwrap();
        let scope_a = scope_key("https://relay.example", "alpha");
        let scope_b = scope_key("https://relay.example", "beta");
        let stale = detail("old-group", "旧群组");
        let stale_md = materialize_skill(dir.path(), &stale).unwrap();
        upsert_index_entry(
            dir.path(),
            &scope_a,
            &info_for_detail(&stale, stale_md.parent().unwrap()),
        );

        let fresh = detail("demo", "新群组");
        let fresh_md = materialize_skill(dir.path(), &fresh).unwrap();
        upsert_index_entry(
            dir.path(),
            &scope_b,
            &info_for_detail(&fresh, fresh_md.parent().unwrap()),
        );

        // 作用域切换后只留本次写入的条目，旧群组目录不再混盘。
        assert!(!items_dir(dir.path()).join("old-group").exists());
        assert!(items_dir(dir.path()).join("demo").join("SKILL.md").is_file());
        let index = read_index(dir.path());
        assert_eq!(index.scope_key, scope_b);
        assert_eq!(index.skills.len(), 1);
        assert!(load_cached_skills(dir.path(), Some(&scope_a)).is_empty());
    }

    #[test]
    fn detail_merges_files_without_duplicating_skill_md() {
        let files = vec![
            TeamSkillFile { path: "SKILL.md".into(), content: Some("x".into()), content_base64: None },
            TeamSkillFile { path: "docs/a.md".into(), content: Some("a".into()), content_base64: None },
            TeamSkillFile { path: "docs/a.md".into(), content: Some("dup".into()), content_base64: None },
        ];
        let detail = build_detail_from_content("demo", "演示", "正文", files).unwrap();
        assert_eq!(detail.files.len(), 1);
        assert_eq!(detail.files[0].path, "docs/a.md");
        assert_eq!(detail.files[0].content.as_deref(), Some("a"));
        assert!(build_detail_from_content("demo", "", "   ", Vec::new()).is_err());
    }

    #[test]
    fn zip_detail_uses_shallowest_skill_md() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("demo/SKILL.md", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all("---\nname: demo\ndescription: 压缩包技能\n---\n正文\n".as_bytes())
            .unwrap();
        zip.start_file("demo/scripts/run.ps1", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"Write-Host hi").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let detail = read_skill_zip_bytes_to_detail(&bytes).unwrap();
        assert_eq!(detail.name, "demo");
        assert_eq!(detail.description, "压缩包技能");
        assert_eq!(detail.files.len(), 1);
        assert_eq!(detail.files[0].path, "scripts/run.ps1");
    }

    #[test]
    fn materialized_skills_live_outside_personal_skills_and_are_scope_bound() {
        let dir = tempfile::tempdir().unwrap();
        let detail = detail("demo", "正文");
        let skill_md = materialize_skill(dir.path(), &detail).unwrap();
        assert!(skill_md.is_file());
        assert!(skill_md.starts_with(dir.path().join("team-skills")));
        // 绝不写个人 skills 目录：提示词加载器看不到团队 skill。
        assert!(!dir.path().join("skills").join("demo").exists());

        let scope = scope_key("https://relay.example", "alpha");
        upsert_index_entry(dir.path(), &scope, &info_for_detail(&detail, skill_md.parent().unwrap()));
        assert_eq!(load_cached_skills(dir.path(), Some(&scope)).len(), 1);
        assert!(load_cached_skills(dir.path(), None).is_empty());
        assert!(load_cached_skills(dir.path(), Some(&scope_key("https://relay.example", "beta"))).is_empty());
    }

    #[test]
    fn slash_commands_require_enabled_team_and_relay_token() {
        let dir = tempfile::tempdir().unwrap();
        let detail = detail("deploy", "部署");
        let skill_md = materialize_skill(dir.path(), &detail).unwrap();
        let mut settings = settings_with_relay("alice/token", "alpha");
        let scope = scope_key(&settings.relay_server, &settings.relay_groups);
        upsert_index_entry(dir.path(), &scope, &info_for_detail(&detail, skill_md.parent().unwrap()));

        let commands = list_team_skill_commands(dir.path(), &settings);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0]["name"], "team:deploy");
        assert_eq!(commands[0]["input"], "/team:deploy ");
        assert_eq!(commands[0]["kind"], "团队 skill");

        settings.team_skills_enabled = false;
        assert!(list_team_skill_commands(dir.path(), &settings).is_empty());
        settings.team_skills_enabled = true;
        settings.relay_token.clear();
        assert!(list_team_skill_commands(dir.path(), &settings).is_empty());
    }

    #[test]
    fn cached_list_hides_entries_whose_local_files_are_gone() {
        let dir = tempfile::tempdir().unwrap();
        let detail = detail("demo", "正文");
        let scope = scope_key("https://relay.example", "");
        let skill_md = materialize_skill(dir.path(), &detail).unwrap();
        upsert_index_entry(dir.path(), &scope, &info_for_detail(&detail, skill_md.parent().unwrap()));
        assert_eq!(load_cached_skills(dir.path(), Some(&scope)).len(), 1);
        std::fs::remove_dir_all(skill_md.parent().unwrap()).unwrap();
        assert!(load_cached_skills(dir.path(), Some(&scope)).is_empty());
    }
}
