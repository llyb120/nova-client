//! 设置 · 存储空间管理：扫描 Nova 本地数据与临时目录分布，按严格白名单和引用完整性安全释放空间。

use crate::threads::{now_ms, session_cleanup_is_expired, AgentKind, Thread};
use crate::{AppState, SessionCleanupGuard, SCRATCH_MARK};
use nova_history_store::rusqlite::{self, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use tauri::{AppHandle, Manager};

const DAY_HOURS: u32 = 24;
const WEEK_HOURS: u32 = 24 * 7;
const EMPTY_TRASH_JSON_BYTES: u64 = 14; // `{"entries":[]}`

/// 顶层存储分布分组：各组互斥，合计等于 `StorageOverview.total_bytes`。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum StorageGroupId {
    TerminalProfiles,
    BrowserAndAutomation,
    Worktrees,
    SessionsAndHistory,
    ConfigSkillsAndMemory,
    TempAndOther,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageSubGroup {
    pub id: String,
    pub bytes: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageGroup {
    pub id: StorageGroupId,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breakdown: Vec<StorageSubGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlinked_worktree_count: Option<usize>,
}

/// 后端严格枚举的可清理类别：前端仅能提交枚举集合，绝不接收任意路径或通配符。
/// 所有类别的候选文件集合两两互斥，勾选任意组合时总预计释放量直接相加不重复统计。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum StorageCategory {
    // ===== 推荐清理（默认勾选） =====
    HeadlessBrowserCache,
    TerminalLogs,
    AgyRuntimeCache,
    StaleAutomationDrivers,
    StaleAgyPatchedBinaries,
    OrphanSessionDerived,
    ExpiredScreenshots,
    ExpiredCodeIndex,
    ModelOptionsCache,
    // ===== 深度清理（默认不勾选） =====
    AgyOrphanConversations,
    BrowserComponentCache,
    ActiveCodeIndex,
    CurrentAgyPatchedBinary,
    EmptySessionTrash,
    StaleStagedUpdates,
}

impl StorageCategory {
    pub const ALL: [StorageCategory; 15] = [
        Self::HeadlessBrowserCache,
        Self::TerminalLogs,
        Self::AgyRuntimeCache,
        Self::StaleAutomationDrivers,
        Self::StaleAgyPatchedBinaries,
        Self::OrphanSessionDerived,
        Self::ExpiredScreenshots,
        Self::ExpiredCodeIndex,
        Self::ModelOptionsCache,
        Self::AgyOrphanConversations,
        Self::BrowserComponentCache,
        Self::ActiveCodeIndex,
        Self::CurrentAgyPatchedBinary,
        Self::EmptySessionTrash,
        Self::StaleStagedUpdates,
    ];
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum StorageBlockedReason {
    BrowserInUse,
    TerminalInUse,
    SessionRunning,
    UpdateInProgress,
    IndexIncomplete,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageCategoryStats {
    pub id: StorageCategory,
    pub cleanable_bytes: u64,
    pub file_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_count: Option<usize>,
    pub blocked_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<StorageBlockedReason>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageOverview {
    pub total_bytes: u64,
    pub data_dir_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scratch_dir_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloads_dir_path: Option<String>,
    pub groups: Vec<StorageGroup>,
    pub categories: Vec<StorageCategoryStats>,
    pub scanned_at: i64,
    pub incomplete: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageCategoryResult {
    pub id: StorageCategory,
    pub removed_bytes: u64,
    pub removed_files: u64,
    pub skipped_files: u64,
    pub failed_files: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<StorageBlockedReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageCleanupResult {
    pub removed_bytes: u64,
    pub removed_files: u64,
    pub skipped_files: u64,
    pub failed_files: u64,
    pub categories: Vec<StorageCategoryResult>,
}

#[derive(Clone, Debug)]
pub(crate) struct WorktreeSnapshot {
    pub repo: String,
    pub path: String,
    pub thread_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct StorageRuntimeContext {
    pub data_dir: PathBuf,
    pub scratch_root: PathBuf,
    pub update_staged_root: PathBuf,
    pub current_staged_update_dir: Option<PathBuf>,
    pub current_cua_driver_dir: String,
    pub current_agy_patched_dir: Option<String>,
    pub worktrees: Vec<WorktreeSnapshot>,
    pub retained_thread_ids: HashSet<String>,
    pub live_lyra_session_ids: HashSet<String>,
    pub trashed_lyra_session_ids: HashSet<String>,
    pub retained_agy_conversation_ids: HashSet<String>,
    pub trashed_threads_count: usize,
    pub trash_file_bytes: u64,
    pub reference_index_complete: bool,
    pub browser_in_use: bool,
    pub terminal_in_use: bool,
    pub active_terminal_session_ids: HashSet<String>,
    pub any_session_running: bool,
    pub update_in_progress: bool,
    pub now_ms: i64,
}

impl StorageRuntimeContext {
    fn retained_lyra_sessions(&self) -> HashSet<String> {
        self.live_lyra_session_ids
            .iter()
            .chain(self.trashed_lyra_session_ids.iter())
            .cloned()
            .collect()
    }
}

#[derive(Clone, Copy, Default)]
struct TreeStats {
    bytes: u64,
    files: u64,
}

impl TreeStats {
    fn add(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.files = self.files.saturating_add(other.files);
    }
}

#[derive(Clone, Copy, Default)]
struct DeleteOutcome {
    removed_bytes: u64,
    removed_files: u64,
    skipped_files: u64,
    failed_files: u64,
}

impl DeleteOutcome {
    fn add(&mut self, other: Self) {
        self.removed_bytes = self.removed_bytes.saturating_add(other.removed_bytes);
        self.removed_files = self.removed_files.saturating_add(other.removed_files);
        self.skipped_files = self.skipped_files.saturating_add(other.skipped_files);
        self.failed_files = self.failed_files.saturating_add(other.failed_files);
    }
}

// ===== 路径安全与链接/重解析点隔离 =====

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn is_safe_single_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains('\0')
}

fn is_canonical_uuid(s: &str) -> bool {
    if s.len() != 36 {
        return false;
    }
    for (idx, b) in s.bytes().enumerate() {
        match idx {
            8 | 13 | 18 | 23 => {
                if b != b'-' {
                    return false;
                }
            }
            _ => {
                if !b.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn path_within(root: &Path, candidate: &Path) -> bool {
    let r = normalize_path_key(root);
    let c = normalize_path_key(candidate);
    if r.is_empty() {
        return false;
    }
    c == r || c.strip_prefix(&r).is_some_and(|rest| rest.starts_with('/'))
}

/// 校验 `target` 位于 `trusted_root` 内部，不含 `..`，且从 `trusted_root` 到 `target` 的每一级均不是符号链接或 Windows junction。
fn validate_ancestor_chain(trusted_root: &Path, target: &Path) -> bool {
    if !trusted_root.is_absolute() || !target.is_absolute() {
        return false;
    }
    if target.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let Ok(rel) = target.strip_prefix(trusted_root) else {
        return false;
    };
    let Ok(root_meta) = fs::symlink_metadata(trusted_root) else {
        return false;
    };
    if is_reparse_or_symlink(&root_meta) || !root_meta.is_dir() {
        return false;
    }
    let mut cur = trusted_root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            return false;
        };
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) {
                    return false;
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    true
}

fn meta_modified_ms(meta: &fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
}

fn meta_is_expired(meta: &fs::Metadata, now: i64, hours: u32) -> bool {
    meta_modified_ms(meta).is_some_and(|ms| session_cleanup_is_expired(ms, now, hours))
}

fn entry_is_expired_shallow(trusted_root: &Path, path: &Path, now: i64, hours: u32) -> bool {
    if !validate_ancestor_chain(trusted_root, path) {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) || !meta_is_expired(&meta, now, hours) {
        return false;
    }
    if meta.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let Ok(child_meta) = entry.metadata() else {
                return false;
            };
            if is_reparse_or_symlink(&child_meta) || !meta_is_expired(&child_meta, now, hours) {
                return false;
            }
        }
    }
    true
}

/// 递归只读统计单个文件或目录的逻辑字节数与普通文件数；绝不跟随任何 symlink 或 Windows junction。
fn measure_path_safe(trusted_root: &Path, target: &Path, incomplete: &mut bool) -> TreeStats {
    if !validate_ancestor_chain(trusted_root, target) {
        return TreeStats::default();
    }
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return TreeStats::default(),
        Err(_) => {
            *incomplete = true;
            return TreeStats::default();
        }
    };
    if is_reparse_or_symlink(&meta) {
        return TreeStats::default();
    }
    if meta.is_file() {
        return TreeStats {
            bytes: meta.len(),
            files: 1,
        };
    }
    if !meta.is_dir() {
        return TreeStats::default();
    }
    let mut total = TreeStats::default();
    let mut stack = vec![target.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                *incomplete = true;
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    *incomplete = true;
                    continue;
                }
            };
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => {
                    *incomplete = true;
                    continue;
                }
            };
            if ft.is_symlink() {
                continue;
            }
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(_) => {
                    *incomplete = true;
                    continue;
                }
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_file() {
                total.bytes = total.bytes.saturating_add(meta.len());
                total.files = total.files.saturating_add(1);
            } else if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    total
}

fn is_file_locked_error(err: &std::io::Error) -> bool {
    if matches!(err.kind(), ErrorKind::PermissionDenied) {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33), ERROR_ACCESS_DENIED (5)
        if matches!(err.raw_os_error(), Some(5 | 32 | 33)) {
            return true;
        }
    }
    false
}

/// 安全自底向上删除目标文件或目录树：逐项校验 `symlink_metadata`，绝不调用 `remove_dir_all` 跨链接越界。
/// `remove_root_dir` 为 false 时保留 `target` 顶层空目录本身（如保留 `cache/` 目录外壳或连外壳一并移除均可）。
fn delete_path_safe(trusted_root: &Path, target: &Path, remove_root_dir: bool) -> DeleteOutcome {
    if !validate_ancestor_chain(trusted_root, target) {
        return DeleteOutcome::default();
    }
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return DeleteOutcome::default(),
        Err(err) => {
            return if is_file_locked_error(&err) {
                DeleteOutcome {
                    skipped_files: 1,
                    ..Default::default()
                }
            } else {
                DeleteOutcome {
                    failed_files: 1,
                    ..Default::default()
                }
            };
        }
    };
    if is_reparse_or_symlink(&meta) {
        return DeleteOutcome {
            skipped_files: 1,
            ..Default::default()
        };
    }
    if meta.is_file() {
        let len = meta.len();
        return match fs::remove_file(target) {
            Ok(()) => DeleteOutcome {
                removed_bytes: len,
                removed_files: 1,
                ..Default::default()
            },
            Err(err) if err.kind() == ErrorKind::NotFound => DeleteOutcome::default(),
            Err(err) if is_file_locked_error(&err) => DeleteOutcome {
                skipped_files: 1,
                ..Default::default()
            },
            Err(_) => DeleteOutcome {
                failed_files: 1,
                ..Default::default()
            },
        };
    }
    if !meta.is_dir() {
        return DeleteOutcome::default();
    }

    let mut outcome = DeleteOutcome::default();
    delete_dir_recursive_inner(target, remove_root_dir, &mut outcome);
    outcome
}

fn delete_dir_recursive_inner(dir: &Path, remove_self: bool, outcome: &mut DeleteOutcome) {
    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(err) if err.kind() == ErrorKind::NotFound => return,
        Err(err) => {
            if is_file_locked_error(&err) {
                outcome.skipped_files = outcome.skipped_files.saturating_add(1);
            } else {
                outcome.failed_files = outcome.failed_files.saturating_add(1);
            }
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            outcome.failed_files = outcome.failed_files.saturating_add(1);
            continue;
        };
        let child_path = entry.path();
        let meta = match fs::symlink_metadata(&child_path) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => {
                if is_file_locked_error(&err) {
                    outcome.skipped_files = outcome.skipped_files.saturating_add(1);
                } else {
                    outcome.failed_files = outcome.failed_files.saturating_add(1);
                }
                continue;
            }
        };
        if is_reparse_or_symlink(&meta) {
            outcome.skipped_files = outcome.skipped_files.saturating_add(1);
            continue;
        }
        if meta.is_file() {
            let len = meta.len();
            match fs::remove_file(&child_path) {
                Ok(()) => {
                    outcome.removed_bytes = outcome.removed_bytes.saturating_add(len);
                    outcome.removed_files = outcome.removed_files.saturating_add(1);
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) if is_file_locked_error(&err) => {
                    outcome.skipped_files = outcome.skipped_files.saturating_add(1);
                }
                Err(_) => {
                    outcome.failed_files = outcome.failed_files.saturating_add(1);
                }
            }
        } else if meta.is_dir() {
            delete_dir_recursive_inner(&child_path, true, outcome);
        }
    }
    if remove_self {
        let _ = fs::remove_dir(dir);
    }
}

// ===== 白名单候选规则（扫描与清理严格共用） =====

const HEADLESS_BROWSER_CACHE_REL_DIRS: &[&[&str]] = &[
    &["Default", "Cache"],
    &["Default", "Code Cache"],
    &["Default", "GPUCache"],
    &["Default", "DawnCache"],
    &["Default", "DawnWebGPUCache"],
    &["GrShaderCache"],
    &["ShaderCache"],
    &["GraphiteDawnCache"],
    &["Crashpad", "reports"],
];

const HEADLESS_BROWSER_COMPONENT_REL_DIRS: &[&[&str]] = &[
    &["component_crx_cache"],
    &["optimization_guide_model_store"],
    &["screen_ai"],
    &["WasmTtsEngine"],
];

fn headless_cache_targets(data_dir: &Path, rel_list: &[&[&str]]) -> Vec<PathBuf> {
    let base = data_dir.join("headless-browser");
    if !validate_ancestor_chain(data_dir, &base) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for rel in rel_list {
        let mut p = base.clone();
        for seg in *rel {
            p.push(seg);
        }
        if validate_ancestor_chain(data_dir, &p) && p.exists() {
            out.push(p);
        }
    }
    out
}

fn terminal_log_file_matches_active(name: &str, active_ids: &HashSet<String>) -> bool {
    active_ids.iter().any(|id| {
        !id.is_empty()
            && (name == id
                || name
                    .strip_prefix(id.as_str())
                    .is_some_and(|rest| rest.starts_with('.')))
    })
}

fn collect_terminal_log_candidates(
    data_dir: &Path,
    active_ids: &HashSet<String>,
    now_ms: i64,
    incomplete: &mut bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir_name in [
        "terminal-agy-logs",
        "terminal-devin-logs",
        "antigravity-logs",
        "terminal-agy-handoffs",
    ] {
        let dir = data_dir.join(dir_name);
        if !validate_ancestor_chain(data_dir, &dir) {
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                *incomplete = true;
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                *incomplete = true;
                continue;
            };
            let path = entry.path();
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if terminal_log_file_matches_active(name, active_ids) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if is_reparse_or_symlink(&meta) || !meta.is_file() {
                continue;
            }
            if meta_is_expired(&meta, now_ms, WEEK_HOURS) {
                out.push(path);
            }
        }
    }
    out
}

fn list_profile_dirs(data_dir: &Path, root_name: &str, incomplete: &mut bool) -> Vec<PathBuf> {
    let root = data_dir.join(root_name);
    if !validate_ancestor_chain(data_dir, &root) {
        return Vec::new();
    }
    let entries = match fs::read_dir(&root) {
        Ok(it) => it,
        Err(err) if err.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            *incomplete = true;
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            *incomplete = true;
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_safe_single_component(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !is_reparse_or_symlink(&meta) && meta.is_dir() {
            out.push(entry.path());
        }
    }
    out
}

/// 各 AGY profile 内部明确可重建的运行缓存与超过 7 天的诊断日志（绝不触碰 token、settings、installation_id、brain、conversations）。
fn collect_agy_runtime_cache_candidates(
    data_dir: &Path,
    now_ms: i64,
    incomplete: &mut bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for profile in list_profile_dirs(data_dir, "terminal-agy-profiles", incomplete) {
        let dot_cache = profile.join(".cache");
        if validate_ancestor_chain(data_dir, &dot_cache) && dot_cache.exists() {
            out.push(dot_cache);
        }
        let cli_dir = profile.join(".gemini").join("antigravity-cli");
        if !validate_ancestor_chain(data_dir, &cli_dir) || !cli_dir.is_dir() {
            continue;
        }
        for sub in ["cache", "crashes"] {
            let dir = cli_dir.join(sub);
            if validate_ancestor_chain(data_dir, &dir) && dir.exists() {
                out.push(dir);
            }
        }
        let log_dir = cli_dir.join("log");
        if validate_ancestor_chain(data_dir, &log_dir) {
            if let Ok(entries) = fs::read_dir(&log_dir) {
                for entry in entries.flatten() {
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if !is_reparse_or_symlink(&meta)
                        && meta.is_file()
                        && meta_is_expired(&meta, now_ms, WEEK_HOURS)
                    {
                        out.push(entry.path());
                    }
                }
            }
        }
    }
    out
}

fn extract_ascii_uuids(bytes: &[u8], out: &mut Vec<String>) {
    if bytes.len() < 36 {
        return;
    }
    let limit = bytes.len() - 36;
    let mut i = 0;
    while i <= limit {
        if bytes[i + 8] == b'-'
            && bytes[i + 13] == b'-'
            && bytes[i + 18] == b'-'
            && bytes[i + 23] == b'-'
        {
            if let Ok(slice) = std::str::from_utf8(&bytes[i..i + 36]) {
                if is_canonical_uuid(slice) {
                    out.push(slice.to_ascii_lowercase());
                    i += 36;
                    continue;
                }
            }
        }
        i += 1;
    }
}

struct AgyOrphanScan {
    candidates: Vec<PathBuf>,
    orphan_conversation_count: usize,
    blocked_bytes: u64,
    blocked_by_incomplete_index: bool,
}

/// 严格按 `conversation_summaries.db`（含 `conversation_parents` / `group_id` / `winning_conversation_id` / `not_fully_idle`）
/// 与保留会话 `transcript*.jsonl` / `swarm/members.json` 的双向传递闭包识别确定失效的 AGY 会话数据。
/// 任一索引缺失或读取失败时，该 profile 整体保守跳过，绝不回退为按时间猜测。
fn collect_agy_orphan_conversations(
    data_dir: &Path,
    retained_roots: &HashSet<String>,
    now_ms: i64,
    incomplete: &mut bool,
) -> AgyOrphanScan {
    let mut result = AgyOrphanScan {
        candidates: Vec::new(),
        orphan_conversation_count: 0,
        blocked_bytes: 0,
        blocked_by_incomplete_index: false,
    };

    for profile in list_profile_dirs(data_dir, "terminal-agy-profiles", incomplete) {
        let cli_dir = profile.join(".gemini").join("antigravity-cli");
        if !validate_ancestor_chain(data_dir, &cli_dir) || !cli_dir.is_dir() {
            continue;
        }
        let brain_root = cli_dir.join("brain");
        let conv_root = cli_dir.join("conversations");

        // 收集磁盘上按标准 UUID 命名的会话条目
        let mut disk_paths_by_cid: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut recent_cids: HashSet<String> = HashSet::new();

        if validate_ancestor_chain(data_dir, &brain_root) {
            if let Ok(entries) = fs::read_dir(&brain_root) {
                for entry in entries.flatten() {
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    if !is_canonical_uuid(&name) {
                        continue;
                    }
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                        continue;
                    }
                    let cid = name.to_ascii_lowercase();
                    let p = entry.path();
                    if !meta_is_expired(&meta, now_ms, DAY_HOURS)
                        || !transcript_logs_expired(data_dir, &p, now_ms, DAY_HOURS)
                    {
                        recent_cids.insert(cid.clone());
                    }
                    disk_paths_by_cid.entry(cid).or_default().push(p);
                }
            }
        }

        if validate_ancestor_chain(data_dir, &conv_root) {
            if let Ok(entries) = fs::read_dir(&conv_root) {
                for entry in entries.flatten() {
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    let raw_uuid = name
                        .strip_suffix(".db")
                        .or_else(|| name.strip_suffix(".db-wal"))
                        .or_else(|| name.strip_suffix(".db-shm"));
                    let Some(uuid_part) = raw_uuid.filter(|u| is_canonical_uuid(u)) else {
                        continue;
                    };
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if is_reparse_or_symlink(&meta) || !meta.is_file() {
                        continue;
                    }
                    let cid = uuid_part.to_ascii_lowercase();
                    if !meta_is_expired(&meta, now_ms, DAY_HOURS) {
                        recent_cids.insert(cid.clone());
                    }
                    disk_paths_by_cid.entry(cid).or_default().push(entry.path());
                }
            }
        }

        if disk_paths_by_cid.is_empty() {
            continue;
        }

        let profile_disk_bytes = || -> u64 {
            let mut b = 0u64;
            let mut inc = false;
            for paths in disk_paths_by_cid.values() {
                for p in paths {
                    b = b.saturating_add(measure_path_safe(data_dir, p, &mut inc).bytes);
                }
            }
            b
        };

        let summaries_db = cli_dir.join("conversation_summaries.db");
        if !validate_ancestor_chain(data_dir, &summaries_db) || !summaries_db.is_file() {
            result.blocked_bytes = result.blocked_bytes.saturating_add(profile_disk_bytes());
            result.blocked_by_incomplete_index = true;
            continue;
        }

        let parsed_graph = read_agy_summary_graph(&summaries_db);
        let Ok(graph) = parsed_graph else {
            result.blocked_bytes = result.blocked_bytes.saturating_add(profile_disk_bytes());
            result.blocked_by_incomplete_index = true;
            continue;
        };

        let mut protected: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        let enqueue = |cid: String,
                       protected: &mut HashSet<String>,
                       queue: &mut VecDeque<String>| {
            if !cid.is_empty() && protected.insert(cid.clone()) {
                queue.push_back(cid);
            }
        };

        for root_cid in retained_roots {
            enqueue(root_cid.to_ascii_lowercase(), &mut protected, &mut queue);
        }
        for busy_cid in &graph.active_or_non_idle {
            enqueue(busy_cid.clone(), &mut protected, &mut queue);
        }
        for recent_cid in recent_cids {
            enqueue(recent_cid, &mut protected, &mut queue);
        }
        // 未出现在 conversation_summaries.db 中的磁盘 UUID 无法确认父子链，一律保护。
        for cid in disk_paths_by_cid.keys() {
            if !graph.known_ids.contains(cid) {
                enqueue(cid.clone(), &mut protected, &mut queue);
            }
        }

        let mut transcript_io_failed = false;
        while let Some(cid) = queue.pop_front() {
            if let Some(neighbors) = graph.adjacency.get(&cid) {
                for next in neighbors {
                    enqueue(next.clone(), &mut protected, &mut queue);
                }
            }
            let brain_dir = brain_root.join(&cid);
            if validate_ancestor_chain(data_dir, &brain_dir) && brain_dir.is_dir() {
                match read_referenced_uuids_from_brain(data_dir, &brain_dir) {
                    Ok(referenced) => {
                        for ref_cid in referenced {
                            if disk_paths_by_cid.contains_key(&ref_cid)
                                || graph.known_ids.contains(&ref_cid)
                            {
                                enqueue(ref_cid, &mut protected, &mut queue);
                            }
                        }
                    }
                    Err(()) => {
                        transcript_io_failed = true;
                        break;
                    }
                }
            }
        }

        if transcript_io_failed {
            result.blocked_bytes = result.blocked_bytes.saturating_add(profile_disk_bytes());
            result.blocked_by_incomplete_index = true;
            continue;
        }

        for (cid, paths) in disk_paths_by_cid {
            if protected.contains(&cid) {
                continue;
            }
            result.orphan_conversation_count = result.orphan_conversation_count.saturating_add(1);
            result.candidates.extend(paths);
        }
    }

    result
}

fn transcript_logs_expired(data_dir: &Path, brain_dir: &Path, now_ms: i64, hours: u32) -> bool {
    let logs_dir = brain_dir.join(".system_generated").join("logs");
    if !validate_ancestor_chain(data_dir, &logs_dir) {
        return false;
    }
    for name in ["transcript_full.jsonl", "transcript.jsonl"] {
        let p = logs_dir.join(name);
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if is_reparse_or_symlink(&meta) || !meta_is_expired(&meta, now_ms, hours) {
                return false;
            }
        }
    }
    true
}

struct AgySummaryGraph {
    known_ids: HashSet<String>,
    adjacency: HashMap<String, HashSet<String>>,
    active_or_non_idle: HashSet<String>,
}

fn add_undirected_edge(adj: &mut HashMap<String, HashSet<String>>, a: &str, b: &str) {
    if a.is_empty() || b.is_empty() || a == b {
        return;
    }
    adj.entry(a.to_string()).or_default().insert(b.to_string());
    adj.entry(b.to_string()).or_default().insert(a.to_string());
}

fn read_agy_summary_graph(db_path: &Path) -> Result<AgySummaryGraph, String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    conn.busy_timeout(std::time::Duration::from_millis(800))
        .map_err(|e| e.to_string())?;

    let mut known_ids = HashSet::new();
    let mut adjacency: HashMap<String, HashSet<String>> = HashMap::new();
    let mut active_or_non_idle = HashSet::new();
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();

    {
        let mut stmt = conn
            .prepare(
                "SELECT conversation_id, parent_conversation_id, winning_conversation_id, group_id, not_fully_idle \
                 FROM conversation_summaries",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let cid = row
                .get::<_, Option<String>>(0)
                .map_err(|e| e.to_string())?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if cid.is_empty() {
                continue;
            }
            let parent = row
                .get::<_, Option<String>>(1)
                .map_err(|e| e.to_string())?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let winning = row
                .get::<_, Option<String>>(2)
                .map_err(|e| e.to_string())?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let group_id = row
                .get::<_, Option<String>>(3)
                .map_err(|e| e.to_string())?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let not_idle = match row.get_ref(4).map_err(|e| e.to_string())? {
                rusqlite::types::ValueRef::Integer(v) => v != 0,
                rusqlite::types::ValueRef::Real(v) => v != 0.0,
                rusqlite::types::ValueRef::Text(bytes) => {
                    let s = std::str::from_utf8(bytes).unwrap_or("").trim();
                    !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false")
                }
                _ => false,
            };

            known_ids.insert(cid.clone());
            add_undirected_edge(&mut adjacency, &cid, &parent);
            add_undirected_edge(&mut adjacency, &cid, &winning);
            if !group_id.is_empty() {
                groups.entry(group_id).or_default().push(cid.clone());
            }
            if not_idle {
                active_or_non_idle.insert(cid);
            }
        }
    }

    for members in groups.values() {
        if let Some(first) = members.first() {
            for other in members.iter().skip(1) {
                add_undirected_edge(&mut adjacency, first, other);
            }
        }
    }

    let has_parents_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='conversation_parents')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if has_parents_table {
        let mut stmt = conn
            .prepare("SELECT conversation_id, parent_id FROM conversation_parents")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let cid = row
                .get::<_, Option<String>>(0)
                .map_err(|e| e.to_string())?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let pid = row
                .get::<_, Option<String>>(1)
                .map_err(|e| e.to_string())?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            add_undirected_edge(&mut adjacency, &cid, &pid);
        }
    }

    Ok(AgySummaryGraph {
        known_ids,
        adjacency,
        active_or_non_idle,
    })
}

fn read_referenced_uuids_from_brain(
    data_dir: &Path,
    brain_dir: &Path,
) -> Result<Vec<String>, ()> {
    let sys_dir = brain_dir.join(".system_generated");
    let candidates = [
        sys_dir.join("logs").join("transcript_full.jsonl"),
        sys_dir.join("logs").join("transcript.jsonl"),
        sys_dir.join("swarm").join("members.json"),
        sys_dir.join("swarm").join("swarm.json"),
    ];
    let mut found = Vec::new();
    for file in candidates {
        if !validate_ancestor_chain(data_dir, &file) {
            return Err(());
        }
        let meta = match fs::symlink_metadata(&file) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(()),
        };
        if is_reparse_or_symlink(&meta) {
            return Err(());
        }
        if !meta.is_file() {
            continue;
        }
        let bytes = fs::read(&file).map_err(|_| ())?;
        extract_ascii_uuids(&bytes, &mut found);
    }
    Ok(found)
}

fn collect_stale_driver_candidates(
    data_dir: &Path,
    current_driver_dir: &str,
    incomplete: &mut bool,
) -> Vec<PathBuf> {
    let drivers = data_dir.join("drivers");
    if !validate_ancestor_chain(data_dir, &drivers) {
        return Vec::new();
    }
    let entries = match fs::read_dir(&drivers) {
        Ok(it) => it,
        Err(err) if err.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            *incomplete = true;
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            *incomplete = true;
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with("cua-") || name == current_driver_dir {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !is_reparse_or_symlink(&meta) && meta.is_dir() {
            out.push(entry.path());
        }
    }
    out
}

/// 返回 `(旧版补丁目录, 当前版本补丁目录)`，两者严格互斥。
/// 若本机无法解析当前配置的 `agy` 指纹，则全部归入第二项（深度清理），推荐清理不会误删未知当前版本。
fn collect_agy_patched_binary_candidates(
    data_dir: &Path,
    current_patched_dir: Option<&str>,
    incomplete: &mut bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let root = data_dir.join("agy-unlocked");
    if !validate_ancestor_chain(data_dir, &root) {
        return (Vec::new(), Vec::new());
    }
    let entries = match fs::read_dir(&root) {
        Ok(it) => it,
        Err(err) if err.kind() == ErrorKind::NotFound => return (Vec::new(), Vec::new()),
        Err(_) => {
            *incomplete = true;
            return (Vec::new(), Vec::new());
        }
    };
    let mut stale = Vec::new();
    let mut current_or_unknown = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            *incomplete = true;
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with("agy-") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if is_reparse_or_symlink(&meta) || !meta.is_dir() {
            continue;
        }
        match current_patched_dir {
            Some(cur) if name != cur => stale.push(entry.path()),
            _ => current_or_unknown.push(entry.path()),
        }
    }
    (stale, current_or_unknown)
}

fn collect_orphan_session_derived_candidates(
    data_dir: &Path,
    retained_lyra_sessions: &HashSet<String>,
    retained_threads: &HashSet<String>,
    now_ms: i64,
    incomplete: &mut bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();

    let sessions_root = data_dir.join("alkaid").join("sessions");
    if validate_ancestor_chain(data_dir, &sessions_root) {
        match fs::read_dir(&sessions_root) {
            Ok(entries) => {
                for entry in entries {
                    let Ok(entry) = entry else {
                        *incomplete = true;
                        continue;
                    };
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if is_reparse_or_symlink(&meta) || !meta.is_file() {
                        continue;
                    }
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    let Some(sid) = crate::lyra_session_file_id(&name) else {
                        continue;
                    };
                    if !retained_lyra_sessions.contains(sid)
                        && meta_is_expired(&meta, now_ms, DAY_HOURS)
                    {
                        out.push(entry.path());
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => *incomplete = true,
        }
    }

    for rel in [
        &["alkaid", "tool-results"][..],
        &["tool-results"][..],
        &["runtime", "tool-results"][..],
    ] {
        let mut root = data_dir.to_path_buf();
        for seg in rel {
            root.push(seg);
        }
        if !validate_ancestor_chain(data_dir, &root) {
            continue;
        }
        match fs::read_dir(&root) {
            Ok(entries) => {
                for entry in entries {
                    let Ok(entry) = entry else {
                        *incomplete = true;
                        continue;
                    };
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                        continue;
                    }
                    let Some(id) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    if !crate::valid_lyra_session_id(&id) {
                        continue;
                    }
                    if retained_lyra_sessions.contains(&id) || retained_threads.contains(&id) {
                        continue;
                    }
                    let p = entry.path();
                    if entry_is_expired_shallow(data_dir, &p, now_ms, DAY_HOURS) {
                        out.push(p);
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => *incomplete = true,
        }
    }

    // 旧版 runtime/devin-mcp 超过 7 天的遗留目录
    let devin_mcp = data_dir.join("runtime").join("devin-mcp");
    if validate_ancestor_chain(data_dir, &devin_mcp) {
        if let Ok(entries) = fs::read_dir(&devin_mcp) {
            for entry in entries.flatten() {
                let p = entry.path();
                if entry_is_expired_shallow(data_dir, &p, now_ms, WEEK_HOURS) {
                    out.push(p);
                }
            }
        }
    }

    out
}

/// 仅统计只被回收站会话引用（不在活跃会话中）的 Lyra 衍生文件，与 `OrphanSessionDerived` 严格互斥。
fn collect_trashed_only_lyra_files(
    data_dir: &Path,
    live_lyra_sessions: &HashSet<String>,
    trashed_lyra_sessions: &HashSet<String>,
) -> Vec<PathBuf> {
    let trashed_only: HashSet<&str> = trashed_lyra_sessions
        .iter()
        .map(String::as_str)
        .filter(|id| crate::valid_lyra_session_id(id) && !live_lyra_sessions.contains(*id))
        .collect();
    if trashed_only.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let sessions_root = data_dir.join("alkaid").join("sessions");
    if validate_ancestor_chain(data_dir, &sessions_root) {
        for id in &trashed_only {
            for suffix in [
                ".json",
                ".slim.json",
                ".pending.json",
                ".pending.pending.tmp",
                ".jsonl",
                ".context.json",
                ".context.json.tmp",
                ".errors.jsonl",
            ] {
                let p = sessions_root.join(format!("{id}{suffix}"));
                if validate_ancestor_chain(data_dir, &p)
                    && fs::symlink_metadata(&p)
                        .is_ok_and(|m| !is_reparse_or_symlink(&m) && m.is_file())
                {
                    out.push(p);
                }
            }
        }
    }
    let tool_results_root = data_dir.join("alkaid").join("tool-results");
    if validate_ancestor_chain(data_dir, &tool_results_root) {
        for id in &trashed_only {
            let p = tool_results_root.join(id);
            if validate_ancestor_chain(data_dir, &p)
                && fs::symlink_metadata(&p)
                    .is_ok_and(|m| !is_reparse_or_symlink(&m) && m.is_dir())
            {
                out.push(p);
            }
        }
    }
    out
}

fn collect_expired_screenshot_candidates(
    data_dir: &Path,
    now_ms: i64,
    incomplete: &mut bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for name in ["browser-shots", "desktop-shots"] {
        let dir = data_dir.join(name);
        if !validate_ancestor_chain(data_dir, &dir) {
            continue;
        }
        match fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    let Ok(entry) = entry else {
                        *incomplete = true;
                        continue;
                    };
                    let p = entry.path();
                    if entry_is_expired_shallow(data_dir, &p, now_ms, WEEK_HOURS) {
                        out.push(p);
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => *incomplete = true,
        }
    }
    out
}

/// 返回 `(超过 7 天的过期代码索引, 7 天内的活跃代码索引)`，两者严格互斥。
fn collect_code_index_candidates(
    data_dir: &Path,
    now_ms: i64,
    incomplete: &mut bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut expired = Vec::new();
    let mut active = Vec::new();
    for name in ["codemap-v3-native", "codemap"] {
        let dir = data_dir.join(name);
        if !validate_ancestor_chain(data_dir, &dir) {
            continue;
        }
        match fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    let Ok(entry) = entry else {
                        *incomplete = true;
                        continue;
                    };
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if is_reparse_or_symlink(&meta) {
                        continue;
                    }
                    let p = entry.path();
                    if entry_is_expired_shallow(data_dir, &p, now_ms, WEEK_HOURS) {
                        expired.push(p);
                    } else {
                        active.push(p);
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => *incomplete = true,
        }
    }
    (expired, active)
}

fn collect_model_options_cache_candidates(
    data_dir: &Path,
    incomplete: &mut bool,
) -> Vec<PathBuf> {
    let dir = data_dir.join("model-options");
    if !validate_ancestor_chain(data_dir, &dir) {
        return Vec::new();
    }
    let entries = match fs::read_dir(&dir) {
        Ok(it) => it,
        Err(err) if err.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            *incomplete = true;
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            *incomplete = true;
            continue;
        };
        let path = entry.path();
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !is_reparse_or_symlink(&meta) && meta.is_file() {
            out.push(path);
        }
    }
    out
}

fn collect_stale_staged_update_candidates(
    update_staged_root: &Path,
    current_staged_dir: Option<&Path>,
    incomplete: &mut bool,
) -> Vec<PathBuf> {
    if !update_staged_root.is_absolute() {
        return Vec::new();
    }
    let Ok(root_meta) = fs::symlink_metadata(update_staged_root) else {
        return Vec::new();
    };
    if is_reparse_or_symlink(&root_meta) || !root_meta.is_dir() {
        return Vec::new();
    }
    let keep_key = current_staged_dir.map(normalize_path_key);
    let entries = match fs::read_dir(update_staged_root) {
        Ok(it) => it,
        Err(err) if err.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            *incomplete = true;
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            *incomplete = true;
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let path = entry.path();
        if keep_key
            .as_deref()
            .is_some_and(|keep| normalize_path_key(&path) == keep)
        {
            continue;
        }
        out.push(path);
    }
    out
}

fn parallel_map_bounded<T, R, F>(items: Vec<T>, max_workers: usize, f: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync,
{
    let len = items.len();
    if len <= 1 || max_workers <= 1 {
        return items.into_iter().map(f).collect();
    }
    let workers = len.min(max_workers);
    let queue = std::sync::Mutex::new(items.into_iter().enumerate());
    let results: std::sync::Mutex<Vec<(usize, R)>> =
        std::sync::Mutex::new(Vec::with_capacity(len));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let next = queue.lock().unwrap().next();
                let Some((idx, item)) = next else {
                    break;
                };
                let out = f(item);
                results.lock().unwrap().push((idx, out));
            });
        }
    });
    let mut collected = results.into_inner().unwrap();
    collected.sort_by_key(|(idx, _)| *idx);
    collected.into_iter().map(|(_, r)| r).collect()
}

fn sum_candidates_cached(
    trusted_root: &Path,
    paths: &[PathBuf],
    cache: &HashMap<PathBuf, TreeStats>,
    incomplete: &mut bool,
) -> TreeStats {
    let mut total = TreeStats::default();
    for path in paths {
        if let Some(&cached) = cache.get(path) {
            total.add(cached);
        } else {
            total.add(measure_path_safe(trusted_root, path, incomplete));
        }
    }
    total
}

// ===== 完整存储分布扫描 =====

pub(crate) fn scan_with_context(ctx: &StorageRuntimeContext) -> StorageOverview {
    let mut incomplete = false;
    let data_dir = &ctx.data_dir;
    let mut premeasured: HashMap<PathBuf, TreeStats> = HashMap::new();

    let mut terminal_total = 0u64;
    let mut terminal_conv_brain = 0u64;
    let mut terminal_logs_cache = 0u64;
    let mut terminal_config_auth = 0u64;

    let mut browser_total = 0u64;
    let mut browser_cache_models = 0u64;
    let mut browser_user_data = 0u64;
    let mut browser_drivers_downloads = 0u64;

    let mut worktrees_bytes = 0u64;
    let mut sessions_history_bytes = 0u64;
    let mut config_skills_memory_bytes = 0u64;
    let mut temp_and_other_bytes = 0u64;

    // 1. 单次枚举 data_dir 顶层条目，并对大目录使用有界并发统计（同时缓存子树体积避免分类阶段二次遍历）
    if let Ok(root_meta) = fs::symlink_metadata(data_dir) {
        if !is_reparse_or_symlink(&root_meta) && root_meta.is_dir() {
            match fs::read_dir(data_dir) {
                Ok(entries) => {
                    let mut top_dirs: Vec<(String, PathBuf)> = Vec::new();
                    for entry in entries {
                        let Ok(entry) = entry else {
                            incomplete = true;
                            continue;
                        };
                        let Ok(meta) = entry.metadata() else {
                            incomplete = true;
                            continue;
                        };
                        if is_reparse_or_symlink(&meta) {
                            continue;
                        }
                        let path = entry.path();
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if meta.is_file() {
                            let sz = meta.len();
                            match name.as_str() {
                                "threads.json" | "thread-trash.json" | "session-history.lock" => {
                                    sessions_history_bytes =
                                        sessions_history_bytes.saturating_add(sz);
                                }
                                _ => {
                                    config_skills_memory_bytes =
                                        config_skills_memory_bytes.saturating_add(sz);
                                }
                            }
                        } else if meta.is_dir() {
                            top_dirs.push((name, path));
                        }
                    }

                    enum TopDirStat {
                        AgyProfiles(u64, u64, u64, u64, HashMap<PathBuf, TreeStats>, bool),
                        CodexProfiles(u64, u64, u64, bool),
                        HeadlessBrowser(u64, u64, u64, HashMap<PathBuf, TreeStats>, bool),
                        Alkaid(u64, u64, bool),
                        Runtime(u64, u64, bool),
                        Plain(String, u64, bool),
                    }

                    let dir_results = parallel_map_bounded(top_dirs, 4, |(name, path)| {
                        let mut local_inc = false;
                        match name.as_str() {
                            "terminal-agy-profiles" => {
                                let (tot, cb, lc, ca, map) = measure_agy_profiles_breakdown(
                                    data_dir,
                                    &path,
                                    &mut local_inc,
                                );
                                TopDirStat::AgyProfiles(tot, cb, lc, ca, map, local_inc)
                            }
                            "terminal-codex-profiles" => {
                                let (tot, cb, ca) = measure_codex_profiles_breakdown(
                                    data_dir,
                                    &path,
                                    &mut local_inc,
                                );
                                TopDirStat::CodexProfiles(tot, cb, ca, local_inc)
                            }
                            "headless-browser" => {
                                let (tot, cm, ud, map) = measure_headless_browser_breakdown(
                                    data_dir,
                                    &path,
                                    &mut local_inc,
                                );
                                TopDirStat::HeadlessBrowser(tot, cm, ud, map, local_inc)
                            }
                            "alkaid" => {
                                let (s, c) = measure_alkaid_split(data_dir, &path, &mut local_inc);
                                TopDirStat::Alkaid(s, c, local_inc)
                            }
                            "runtime" => {
                                let (tr, ot) =
                                    measure_runtime_split(data_dir, &path, &mut local_inc);
                                TopDirStat::Runtime(tr, ot, local_inc)
                            }
                            _ => {
                                let sz =
                                    measure_path_safe(data_dir, &path, &mut local_inc).bytes;
                                TopDirStat::Plain(name, sz, local_inc)
                            }
                        }
                    });

                    for item in dir_results {
                        match item {
                            TopDirStat::AgyProfiles(tot, cb, lc, ca, map, inc) => {
                                incomplete |= inc;
                                terminal_total = terminal_total.saturating_add(tot);
                                terminal_conv_brain = terminal_conv_brain.saturating_add(cb);
                                terminal_logs_cache = terminal_logs_cache.saturating_add(lc);
                                terminal_config_auth = terminal_config_auth.saturating_add(ca);
                                premeasured.extend(map);
                            }
                            TopDirStat::CodexProfiles(tot, cb, ca, inc) => {
                                incomplete |= inc;
                                terminal_total = terminal_total.saturating_add(tot);
                                terminal_conv_brain = terminal_conv_brain.saturating_add(cb);
                                terminal_config_auth = terminal_config_auth.saturating_add(ca);
                            }
                            TopDirStat::HeadlessBrowser(tot, cm, ud, map, inc) => {
                                incomplete |= inc;
                                browser_total = browser_total.saturating_add(tot);
                                browser_cache_models = browser_cache_models.saturating_add(cm);
                                browser_user_data = browser_user_data.saturating_add(ud);
                                premeasured.extend(map);
                            }
                            TopDirStat::Alkaid(sess_part, cfg_part, inc) => {
                                incomplete |= inc;
                                sessions_history_bytes =
                                    sessions_history_bytes.saturating_add(sess_part);
                                config_skills_memory_bytes =
                                    config_skills_memory_bytes.saturating_add(cfg_part);
                            }
                            TopDirStat::Runtime(tr_part, other_part, inc) => {
                                incomplete |= inc;
                                sessions_history_bytes =
                                    sessions_history_bytes.saturating_add(tr_part);
                                temp_and_other_bytes =
                                    temp_and_other_bytes.saturating_add(other_part);
                            }
                            TopDirStat::Plain(name, sz, inc) => {
                                incomplete |= inc;
                                match name.as_str() {
                                    "terminal-agy-logs"
                                    | "terminal-devin-logs"
                                    | "terminal-agy-handoffs"
                                    | "antigravity-logs"
                                    | "agy-unlocked" => {
                                        terminal_total = terminal_total.saturating_add(sz);
                                        terminal_logs_cache =
                                            terminal_logs_cache.saturating_add(sz);
                                    }
                                    "native-browser-profile" => {
                                        browser_total = browser_total.saturating_add(sz);
                                        browser_user_data = browser_user_data.saturating_add(sz);
                                    }
                                    "drivers"
                                    | "headless-downloads"
                                    | "browser-shots"
                                    | "desktop-shots"
                                    | "chrome-extension" => {
                                        browser_total = browser_total.saturating_add(sz);
                                        browser_drivers_downloads =
                                            browser_drivers_downloads.saturating_add(sz);
                                    }
                                    "worktrees" => {
                                        worktrees_bytes = worktrees_bytes.saturating_add(sz);
                                    }
                                    "session-history" | "threads" | "thread-assets"
                                    | "time-machine" | "tool-results" => {
                                        sessions_history_bytes =
                                            sessions_history_bytes.saturating_add(sz);
                                    }
                                    "skills"
                                    | "personal-bots"
                                    | "capsules"
                                    | "capsule-attachments"
                                    | "codemap"
                                    | "codemap-v3-native"
                                    | "model-options" => {
                                        config_skills_memory_bytes =
                                            config_skills_memory_bytes.saturating_add(sz);
                                    }
                                    _ => {
                                        temp_and_other_bytes =
                                            temp_and_other_bytes.saturating_add(sz);
                                    }
                                }
                            }
                        }
                    }
                }
                Err(_) => incomplete = true,
            }
        }
    }

    // 2. 自定义外部目录下的独立 Worktree（排除位于 data_dir 内或直接复用主仓库本身的路径，且按前缀去重）
    let mut external_wt_roots: Vec<PathBuf> = ctx
        .worktrees
        .iter()
        .filter_map(|w| {
            let wt_path = PathBuf::from(w.path.trim());
            let repo_path = PathBuf::from(w.repo.trim());
            if !wt_path.is_absolute()
                || path_within(data_dir, &wt_path)
                || normalize_path_key(&wt_path) == normalize_path_key(&repo_path)
            {
                return None;
            }
            Some(wt_path)
        })
        .collect();
    external_wt_roots.sort_by_key(|p| normalize_path_key(p).len());
    let mut accepted_wt_roots: Vec<PathBuf> = Vec::new();
    for wt_path in external_wt_roots {
        if accepted_wt_roots.iter().any(|r| path_within(r, &wt_path)) {
            continue;
        }
        worktrees_bytes = worktrees_bytes
            .saturating_add(measure_path_safe(&wt_path, &wt_path, &mut incomplete).bytes);
        accepted_wt_roots.push(wt_path);
    }

    // 3. 系统临时目录下明确归属 Nova 的两个子目录（避免与 data_dir 重合时重复计数）
    for owned_temp in [&ctx.scratch_root, &ctx.update_staged_root] {
        if owned_temp.is_absolute() && !path_within(data_dir, owned_temp) {
            temp_and_other_bytes = temp_and_other_bytes
                .saturating_add(measure_path_safe(owned_temp, owned_temp, &mut incomplete).bytes);
        }
    }

    let unlinked_wt_count = ctx.reference_index_complete.then(|| {
        ctx.worktrees
            .iter()
            .filter(|w| {
                w.thread_id
                    .as_deref()
                    .map_or(true, |tid| !ctx.retained_thread_ids.contains(tid))
            })
            .count()
    });

    let downloads_dir = data_dir.join("headless-downloads");
    let downloads_dir_path = (validate_ancestor_chain(data_dir, &downloads_dir)
        && downloads_dir.is_dir())
    .then(|| downloads_dir.to_string_lossy().into_owned());

    let scratch_dir_path = (ctx.scratch_root.is_absolute()
        && fs::symlink_metadata(&ctx.scratch_root)
            .is_ok_and(|m| !is_reparse_or_symlink(&m) && m.is_dir()))
    .then(|| ctx.scratch_root.to_string_lossy().into_owned());

    let groups = vec![
        StorageGroup {
            id: StorageGroupId::TerminalProfiles,
            bytes: terminal_total,
            breakdown: vec![
                StorageSubGroup {
                    id: "conversationsAndBrain".into(),
                    bytes: terminal_conv_brain,
                },
                StorageSubGroup {
                    id: "logsAndCache".into(),
                    bytes: terminal_logs_cache,
                },
                StorageSubGroup {
                    id: "configAndAuth".into(),
                    bytes: terminal_config_auth,
                },
            ],
            open_path: None,
            worktree_count: None,
            unlinked_worktree_count: None,
        },
        StorageGroup {
            id: StorageGroupId::BrowserAndAutomation,
            bytes: browser_total,
            breakdown: vec![
                StorageSubGroup {
                    id: "cacheAndModels".into(),
                    bytes: browser_cache_models,
                },
                StorageSubGroup {
                    id: "userDataAndProfiles".into(),
                    bytes: browser_user_data,
                },
                StorageSubGroup {
                    id: "driversAndDownloads".into(),
                    bytes: browser_drivers_downloads,
                },
            ],
            open_path: downloads_dir_path.clone(),
            worktree_count: None,
            unlinked_worktree_count: None,
        },
        StorageGroup {
            id: StorageGroupId::Worktrees,
            bytes: worktrees_bytes,
            breakdown: Vec::new(),
            open_path: None,
            worktree_count: Some(ctx.worktrees.len()),
            unlinked_worktree_count: unlinked_wt_count,
        },
        StorageGroup {
            id: StorageGroupId::SessionsAndHistory,
            bytes: sessions_history_bytes,
            breakdown: Vec::new(),
            open_path: None,
            worktree_count: None,
            unlinked_worktree_count: None,
        },
        StorageGroup {
            id: StorageGroupId::ConfigSkillsAndMemory,
            bytes: config_skills_memory_bytes,
            breakdown: Vec::new(),
            open_path: None,
            worktree_count: None,
            unlinked_worktree_count: None,
        },
        StorageGroup {
            id: StorageGroupId::TempAndOther,
            bytes: temp_and_other_bytes,
            breakdown: Vec::new(),
            open_path: scratch_dir_path.clone(),
            worktree_count: None,
            unlinked_worktree_count: None,
        },
    ];

    let total_bytes = groups
        .iter()
        .fold(0u64, |acc, g| acc.saturating_add(g.bytes));

    // 4. 计算各清理类别的可释放空间（与清理逻辑严格共用同一候选集合，且两两互斥）
    let mut categories = Vec::with_capacity(StorageCategory::ALL.len());

    // (1) 内置浏览器缓存
    let browser_cache_paths = headless_cache_targets(data_dir, HEADLESS_BROWSER_CACHE_REL_DIRS);
    let browser_cache_stats =
        sum_candidates_cached(data_dir, &browser_cache_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::HeadlessBrowserCache,
        browser_cache_stats,
        None,
        ctx.browser_in_use.then_some(StorageBlockedReason::BrowserInUse),
    ));

    // (2) 终端与后端运行日志
    let term_log_paths = collect_terminal_log_candidates(
        data_dir,
        &ctx.active_terminal_session_ids,
        ctx.now_ms,
        &mut incomplete,
    );
    let term_log_stats =
        sum_candidates_cached(data_dir, &term_log_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::TerminalLogs,
        term_log_stats,
        None,
        None,
    ));

    // (3) AGY 运行缓存与过期日志
    let agy_cache_paths = collect_agy_runtime_cache_candidates(data_dir, ctx.now_ms, &mut incomplete);
    let agy_cache_stats =
        sum_candidates_cached(data_dir, &agy_cache_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::AgyRuntimeCache,
        agy_cache_stats,
        None,
        ctx.terminal_in_use.then_some(StorageBlockedReason::TerminalInUse),
    ));

    // (4) 旧版自动化驱动
    let stale_driver_paths =
        collect_stale_driver_candidates(data_dir, &ctx.current_cua_driver_dir, &mut incomplete);
    let stale_driver_stats =
        sum_candidates_cached(data_dir, &stale_driver_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::StaleAutomationDrivers,
        stale_driver_stats,
        None,
        ctx.any_session_running
            .then_some(StorageBlockedReason::SessionRunning),
    ));

    // (5) & (13) AGY 补丁二进制缓存（旧版 vs 当前版，严格互斥）
    let (stale_patched_paths, current_patched_paths) = collect_agy_patched_binary_candidates(
        data_dir,
        ctx.current_agy_patched_dir.as_deref(),
        &mut incomplete,
    );
    let stale_patched_stats =
        sum_candidates_cached(data_dir, &stale_patched_paths, &premeasured, &mut incomplete);
    let current_patched_stats =
        sum_candidates_cached(data_dir, &current_patched_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::StaleAgyPatchedBinaries,
        stale_patched_stats,
        None,
        ctx.terminal_in_use.then_some(StorageBlockedReason::TerminalInUse),
    ));

    // (6) 孤儿会话衍生数据
    let retained_lyra = ctx.retained_lyra_sessions();
    if ctx.reference_index_complete {
        let orphan_paths = collect_orphan_session_derived_candidates(
            data_dir,
            &retained_lyra,
            &ctx.retained_thread_ids,
            ctx.now_ms,
            &mut incomplete,
        );
        let orphan_stats =
            sum_candidates_cached(data_dir, &orphan_paths, &premeasured, &mut incomplete);
        categories.push(make_category_stats(
            StorageCategory::OrphanSessionDerived,
            orphan_stats,
            None,
            None,
        ));
    } else {
        categories.push(StorageCategoryStats {
            id: StorageCategory::OrphanSessionDerived,
            cleanable_bytes: 0,
            file_count: 0,
            item_count: None,
            blocked_bytes: 0,
            blocked_reason: Some(StorageBlockedReason::IndexIncomplete),
        });
    }

    // (7) 过期自动化截图
    let shot_paths = collect_expired_screenshot_candidates(data_dir, ctx.now_ms, &mut incomplete);
    let shot_stats = sum_candidates_cached(data_dir, &shot_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::ExpiredScreenshots,
        shot_stats,
        None,
        None,
    ));

    // (8) & (12) 代码索引缓存（超过 7 天 vs 7 天内，严格互斥）
    let (expired_idx_paths, active_idx_paths) =
        collect_code_index_candidates(data_dir, ctx.now_ms, &mut incomplete);
    let expired_idx_stats =
        sum_candidates_cached(data_dir, &expired_idx_paths, &premeasured, &mut incomplete);
    let active_idx_stats =
        sum_candidates_cached(data_dir, &active_idx_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::ExpiredCodeIndex,
        expired_idx_stats,
        None,
        None,
    ));

    // (9) 模型列表探测缓存
    let model_cache_paths = collect_model_options_cache_candidates(data_dir, &mut incomplete);
    let model_cache_stats =
        sum_candidates_cached(data_dir, &model_cache_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::ModelOptionsCache,
        model_cache_stats,
        None,
        None,
    ));

    // (10) 深度清理：已确认失效的 AGY 终端历史数据
    if !ctx.reference_index_complete {
        categories.push(StorageCategoryStats {
            id: StorageCategory::AgyOrphanConversations,
            cleanable_bytes: 0,
            file_count: 0,
            item_count: None,
            blocked_bytes: terminal_conv_brain,
            blocked_reason: Some(StorageBlockedReason::IndexIncomplete),
        });
    } else {
        let agy_scan = collect_agy_orphan_conversations(
            data_dir,
            &ctx.retained_agy_conversation_ids,
            ctx.now_ms,
            &mut incomplete,
        );
        let agy_orphan_stats =
            sum_candidates_cached(data_dir, &agy_scan.candidates, &premeasured, &mut incomplete);
        if ctx.terminal_in_use {
            categories.push(StorageCategoryStats {
                id: StorageCategory::AgyOrphanConversations,
                cleanable_bytes: 0,
                file_count: 0,
                item_count: Some(agy_scan.orphan_conversation_count),
                blocked_bytes: agy_orphan_stats
                    .bytes
                    .saturating_add(agy_scan.blocked_bytes),
                blocked_reason: Some(StorageBlockedReason::TerminalInUse),
            });
        } else {
            let reason = (agy_orphan_stats.bytes == 0 && agy_scan.blocked_by_incomplete_index)
                .then_some(StorageBlockedReason::IndexIncomplete);
            categories.push(StorageCategoryStats {
                id: StorageCategory::AgyOrphanConversations,
                cleanable_bytes: agy_orphan_stats.bytes,
                file_count: agy_orphan_stats.files,
                item_count: Some(agy_scan.orphan_conversation_count),
                blocked_bytes: agy_scan.blocked_bytes,
                blocked_reason: reason,
            });
        }
    }

    // (11) 深度清理：浏览器组件与本地模型缓存
    let browser_comp_paths =
        headless_cache_targets(data_dir, HEADLESS_BROWSER_COMPONENT_REL_DIRS);
    let browser_comp_stats =
        sum_candidates_cached(data_dir, &browser_comp_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::BrowserComponentCache,
        browser_comp_stats,
        None,
        ctx.browser_in_use.then_some(StorageBlockedReason::BrowserInUse),
    ));

    // (12) 深度清理：近期代码索引缓存
    categories.push(make_category_stats(
        StorageCategory::ActiveCodeIndex,
        active_idx_stats,
        None,
        ctx.any_session_running
            .then_some(StorageBlockedReason::SessionRunning),
    ));

    // (13) 深度清理：当前 AGY 补丁二进制缓存
    categories.push(make_category_stats(
        StorageCategory::CurrentAgyPatchedBinary,
        current_patched_stats,
        None,
        ctx.terminal_in_use.then_some(StorageBlockedReason::TerminalInUse),
    ));

    // (14) 深度清理：清空会话回收站
    if !ctx.reference_index_complete {
        categories.push(StorageCategoryStats {
            id: StorageCategory::EmptySessionTrash,
            cleanable_bytes: 0,
            file_count: 0,
            item_count: None,
            blocked_bytes: ctx.trash_file_bytes,
            blocked_reason: Some(StorageBlockedReason::IndexIncomplete),
        });
    } else if ctx.trashed_threads_count == 0 {
        categories.push(StorageCategoryStats {
            id: StorageCategory::EmptySessionTrash,
            cleanable_bytes: 0,
            file_count: 0,
            item_count: Some(0),
            blocked_bytes: 0,
            blocked_reason: None,
        });
    } else {
        let trashed_only_paths = collect_trashed_only_lyra_files(
            data_dir,
            &ctx.live_lyra_session_ids,
            &ctx.trashed_lyra_session_ids,
        );
        let trashed_lyra_stats =
            sum_candidates_cached(data_dir, &trashed_only_paths, &premeasured, &mut incomplete);
        let trash_json_reclaim = ctx.trash_file_bytes.saturating_sub(EMPTY_TRASH_JSON_BYTES);
        categories.push(StorageCategoryStats {
            id: StorageCategory::EmptySessionTrash,
            cleanable_bytes: trash_json_reclaim.saturating_add(trashed_lyra_stats.bytes),
            file_count: trashed_lyra_stats.files.saturating_add(1),
            item_count: Some(ctx.trashed_threads_count),
            blocked_bytes: 0,
            blocked_reason: None,
        });
    }

    // (15) 深度清理：历史升级暂存包
    let staged_paths = collect_stale_staged_update_candidates(
        &ctx.update_staged_root,
        ctx.current_staged_update_dir.as_deref(),
        &mut incomplete,
    );
    let staged_stats =
        sum_candidates_cached(&ctx.update_staged_root, &staged_paths, &premeasured, &mut incomplete);
    categories.push(make_category_stats(
        StorageCategory::StaleStagedUpdates,
        staged_stats,
        None,
        ctx.update_in_progress
            .then_some(StorageBlockedReason::UpdateInProgress),
    ));

    StorageOverview {
        total_bytes,
        data_dir_path: data_dir.to_string_lossy().into_owned(),
        scratch_dir_path,
        downloads_dir_path,
        groups,
        categories,
        scanned_at: ctx.now_ms,
        incomplete,
    }
}

fn make_category_stats(
    id: StorageCategory,
    stats: TreeStats,
    item_count: Option<usize>,
    blocked_reason: Option<StorageBlockedReason>,
) -> StorageCategoryStats {
    if let Some(reason) = blocked_reason {
        StorageCategoryStats {
            id,
            cleanable_bytes: 0,
            file_count: 0,
            item_count,
            blocked_bytes: stats.bytes,
            blocked_reason: Some(reason),
        }
    } else {
        StorageCategoryStats {
            id,
            cleanable_bytes: stats.bytes,
            file_count: stats.files,
            item_count,
            blocked_bytes: 0,
            blocked_reason: None,
        }
    }
}

fn measure_agy_profiles_breakdown(
    data_dir: &Path,
    profiles_root: &Path,
    incomplete: &mut bool,
) -> (u64, u64, u64, u64, HashMap<PathBuf, TreeStats>) {
    let mut cache_map: HashMap<PathBuf, TreeStats> = HashMap::new();
    if !validate_ancestor_chain(data_dir, profiles_root) {
        return (0, 0, 0, 0, cache_map);
    }
    let mut conv_brain = 0u64;
    let mut logs_cache = 0u64;
    let mut config_auth = 0u64;

    let Ok(entries) = fs::read_dir(profiles_root) else {
        return (0, 0, 0, 0, cache_map);
    };
    let mut profile_dirs: Vec<PathBuf> = Vec::new();
    for p_entry in entries.flatten() {
        let Ok(p_meta) = p_entry.metadata() else {
            continue;
        };
        if is_reparse_or_symlink(&p_meta) {
            continue;
        }
        if p_meta.is_file() {
            config_auth = config_auth.saturating_add(p_meta.len());
        } else if p_meta.is_dir() {
            profile_dirs.push(p_entry.path());
        }
    }

    let profile_results = parallel_map_bounded(profile_dirs, 4, |profile| {
        let mut p_conv_brain = 0u64;
        let mut p_logs_cache = 0u64;
        let mut p_config_auth = 0u64;
        let mut p_inc = false;
        let mut p_map: HashMap<PathBuf, TreeStats> = HashMap::new();

        let Ok(top_entries) = fs::read_dir(&profile) else {
            return (0, 0, 0, p_map, true);
        };
        for top in top_entries.flatten() {
            let Ok(t_meta) = top.metadata() else {
                continue;
            };
            if is_reparse_or_symlink(&t_meta) {
                continue;
            }
            let t_name = top.file_name().to_string_lossy().into_owned();
            let t_path = top.path();
            if t_meta.is_file() {
                p_config_auth = p_config_auth.saturating_add(t_meta.len());
            } else if t_meta.is_dir() {
                if t_name == ".cache" {
                    let st = measure_path_safe(data_dir, &t_path, &mut p_inc);
                    p_logs_cache = p_logs_cache.saturating_add(st.bytes);
                    p_map.insert(t_path, st);
                } else if t_name == ".gemini" {
                    let cli_dir = t_path.join("antigravity-cli");
                    if validate_ancestor_chain(data_dir, &cli_dir) && cli_dir.is_dir() {
                        if let Ok(gem_entries) = fs::read_dir(&t_path) {
                            for ge in gem_entries.flatten() {
                                if ge.file_name() == OsStr::new("antigravity-cli") {
                                    continue;
                                }
                                p_config_auth = p_config_auth.saturating_add(
                                    measure_path_safe(data_dir, &ge.path(), &mut p_inc).bytes,
                                );
                            }
                        }
                        if let Ok(cli_entries) = fs::read_dir(&cli_dir) {
                            for ce in cli_entries.flatten() {
                                let Ok(c_meta) = ce.metadata() else {
                                    continue;
                                };
                                if is_reparse_or_symlink(&c_meta) {
                                    continue;
                                }
                                let c_name = ce.file_name().to_string_lossy().into_owned();
                                let c_path = ce.path();
                                if c_meta.is_file() {
                                    let sz = c_meta.len();
                                    if c_name == "cli.log" {
                                        p_logs_cache = p_logs_cache.saturating_add(sz);
                                    } else {
                                        p_config_auth = p_config_auth.saturating_add(sz);
                                    }
                                    continue;
                                }
                                match c_name.as_str() {
                                    "brain" => {
                                        // 按子会话目录逐个统计并缓存，后续孤儿计算 O(1) 复用，无需再扫 7 万小文件
                                        if let Ok(b_entries) = fs::read_dir(&c_path) {
                                            let mut b_dirs = Vec::new();
                                            for be in b_entries.flatten() {
                                                let Ok(bm) = be.metadata() else { continue };
                                                if is_reparse_or_symlink(&bm) {
                                                    continue;
                                                }
                                                if bm.is_file() {
                                                    p_conv_brain =
                                                        p_conv_brain.saturating_add(bm.len());
                                                } else if bm.is_dir() {
                                                    b_dirs.push(be.path());
                                                }
                                            }
                                            let measured =
                                                parallel_map_bounded(b_dirs, 4, |b_dir| {
                                                    let mut bi = false;
                                                    let st =
                                                        measure_path_safe(data_dir, &b_dir, &mut bi);
                                                    (b_dir, st, bi)
                                                });
                                            for (b_dir, st, bi) in measured {
                                                p_inc |= bi;
                                                p_conv_brain =
                                                    p_conv_brain.saturating_add(st.bytes);
                                                p_map.insert(b_dir, st);
                                            }
                                        }
                                    }
                                    "conversations" => {
                                        if let Ok(cv_entries) = fs::read_dir(&c_path) {
                                            for cve in cv_entries.flatten() {
                                                let Ok(cvm) = cve.metadata() else { continue };
                                                if is_reparse_or_symlink(&cvm) {
                                                    continue;
                                                }
                                                let cv_path = cve.path();
                                                let st = if cvm.is_file() {
                                                    TreeStats {
                                                        bytes: cvm.len(),
                                                        files: 1,
                                                    }
                                                } else {
                                                    measure_path_safe(
                                                        data_dir, &cv_path, &mut p_inc,
                                                    )
                                                };
                                                p_conv_brain =
                                                    p_conv_brain.saturating_add(st.bytes);
                                                p_map.insert(cv_path, st);
                                            }
                                        }
                                    }
                                    "cache" | "crashes" | "log" => {
                                        let st = measure_path_safe(data_dir, &c_path, &mut p_inc);
                                        p_logs_cache = p_logs_cache.saturating_add(st.bytes);
                                        p_map.insert(c_path, st);
                                    }
                                    _ => {
                                        let st = measure_path_safe(data_dir, &c_path, &mut p_inc);
                                        p_config_auth = p_config_auth.saturating_add(st.bytes);
                                    }
                                }
                            }
                        }
                    } else {
                        p_config_auth = p_config_auth
                            .saturating_add(measure_path_safe(data_dir, &t_path, &mut p_inc).bytes);
                    }
                } else {
                    p_config_auth = p_config_auth
                        .saturating_add(measure_path_safe(data_dir, &t_path, &mut p_inc).bytes);
                }
            }
        }
        (p_conv_brain, p_logs_cache, p_config_auth, p_map, p_inc)
    });

    for (cb, lc, ca, map, inc) in profile_results {
        *incomplete |= inc;
        conv_brain = conv_brain.saturating_add(cb);
        logs_cache = logs_cache.saturating_add(lc);
        config_auth = config_auth.saturating_add(ca);
        cache_map.extend(map);
    }

    let total = conv_brain
        .saturating_add(logs_cache)
        .saturating_add(config_auth);
    (total, conv_brain, logs_cache, config_auth, cache_map)
}

fn measure_codex_profiles_breakdown(
    data_dir: &Path,
    profiles_root: &Path,
    incomplete: &mut bool,
) -> (u64, u64, u64) {
    if !validate_ancestor_chain(data_dir, profiles_root) {
        return (0, 0, 0);
    }
    let mut sessions_bytes = 0u64;
    let mut config_bytes = 0u64;
    let Ok(profiles) = fs::read_dir(profiles_root) else {
        return (0, 0, 0);
    };
    for p_entry in profiles.flatten() {
        let Ok(p_meta) = p_entry.metadata() else {
            continue;
        };
        if is_reparse_or_symlink(&p_meta) {
            continue;
        }
        if p_meta.is_file() {
            config_bytes = config_bytes.saturating_add(p_meta.len());
            continue;
        }
        if !p_meta.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(p_entry.path()) {
            for entry in entries.flatten() {
                let sz = measure_path_safe(data_dir, &entry.path(), incomplete).bytes;
                if entry.file_name() == OsStr::new("sessions") {
                    sessions_bytes = sessions_bytes.saturating_add(sz);
                } else {
                    config_bytes = config_bytes.saturating_add(sz);
                }
            }
        }
    }
    (
        sessions_bytes.saturating_add(config_bytes),
        sessions_bytes,
        config_bytes,
    )
}

fn measure_headless_browser_breakdown(
    data_dir: &Path,
    browser_root: &Path,
    incomplete: &mut bool,
) -> (u64, u64, u64, HashMap<PathBuf, TreeStats>) {
    let mut cache_map: HashMap<PathBuf, TreeStats> = HashMap::new();
    let total = measure_path_safe(data_dir, browser_root, incomplete).bytes;
    let mut cache_and_models = 0u64;
    for p in headless_cache_targets(data_dir, HEADLESS_BROWSER_CACHE_REL_DIRS) {
        let st = measure_path_safe(data_dir, &p, incomplete);
        cache_and_models = cache_and_models.saturating_add(st.bytes);
        cache_map.insert(p, st);
    }
    for p in headless_cache_targets(data_dir, HEADLESS_BROWSER_COMPONENT_REL_DIRS) {
        let st = measure_path_safe(data_dir, &p, incomplete);
        cache_and_models = cache_and_models.saturating_add(st.bytes);
        cache_map.insert(p, st);
    }
    let user_data = total.saturating_sub(cache_and_models);
    (total, cache_and_models, user_data, cache_map)
}

fn measure_alkaid_split(
    data_dir: &Path,
    alkaid_root: &Path,
    incomplete: &mut bool,
) -> (u64, u64) {
    let mut sessions_part = 0u64;
    let mut config_part = 0u64;
    let Ok(entries) = fs::read_dir(alkaid_root) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let sz = measure_path_safe(data_dir, &entry.path(), incomplete).bytes;
        let name = entry.file_name();
        if name == OsStr::new("sessions") || name == OsStr::new("tool-results") {
            sessions_part = sessions_part.saturating_add(sz);
        } else {
            config_part = config_part.saturating_add(sz);
        }
    }
    (sessions_part, config_part)
}

fn measure_runtime_split(
    data_dir: &Path,
    runtime_root: &Path,
    incomplete: &mut bool,
) -> (u64, u64) {
    let mut tool_results_part = 0u64;
    let mut other_part = 0u64;
    let Ok(entries) = fs::read_dir(runtime_root) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let sz = measure_path_safe(data_dir, &entry.path(), incomplete).bytes;
        if entry.file_name() == OsStr::new("tool-results") {
            tool_results_part = tool_results_part.saturating_add(sz);
        } else {
            other_part = other_part.saturating_add(sz);
        }
    }
    (tool_results_part, other_part)
}

// ===== 纯文件系统类别清理（测试与生产命令共用） =====

pub(crate) fn clean_filesystem_category_with_context(
    ctx: &StorageRuntimeContext,
    category: StorageCategory,
) -> StorageCategoryResult {
    let data_dir = &ctx.data_dir;
    let mut incomplete = false;

    let blocked = |reason: StorageBlockedReason| StorageCategoryResult {
        id: category,
        removed_bytes: 0,
        removed_files: 0,
        skipped_files: 0,
        failed_files: 0,
        blocked_reason: Some(reason),
        error: None,
    };

    let (trusted_root, candidates, remove_root_dir): (&Path, Vec<PathBuf>, bool) = match category {
        StorageCategory::HeadlessBrowserCache => {
            if ctx.browser_in_use {
                return blocked(StorageBlockedReason::BrowserInUse);
            }
            (
                data_dir.as_path(),
                headless_cache_targets(data_dir, HEADLESS_BROWSER_CACHE_REL_DIRS),
                true,
            )
        }
        StorageCategory::BrowserComponentCache => {
            if ctx.browser_in_use {
                return blocked(StorageBlockedReason::BrowserInUse);
            }
            (
                data_dir.as_path(),
                headless_cache_targets(data_dir, HEADLESS_BROWSER_COMPONENT_REL_DIRS),
                true,
            )
        }
        StorageCategory::TerminalLogs => (
            data_dir.as_path(),
            collect_terminal_log_candidates(
                data_dir,
                &ctx.active_terminal_session_ids,
                ctx.now_ms,
                &mut incomplete,
            ),
            true,
        ),
        StorageCategory::AgyRuntimeCache => {
            if ctx.terminal_in_use {
                return blocked(StorageBlockedReason::TerminalInUse);
            }
            (
                data_dir.as_path(),
                collect_agy_runtime_cache_candidates(data_dir, ctx.now_ms, &mut incomplete),
                true,
            )
        }
        StorageCategory::StaleAutomationDrivers => {
            if ctx.any_session_running {
                return blocked(StorageBlockedReason::SessionRunning);
            }
            (
                data_dir.as_path(),
                collect_stale_driver_candidates(
                    data_dir,
                    &ctx.current_cua_driver_dir,
                    &mut incomplete,
                ),
                true,
            )
        }
        StorageCategory::StaleAgyPatchedBinaries => {
            if ctx.terminal_in_use {
                return blocked(StorageBlockedReason::TerminalInUse);
            }
            let (stale, _) = collect_agy_patched_binary_candidates(
                data_dir,
                ctx.current_agy_patched_dir.as_deref(),
                &mut incomplete,
            );
            (data_dir.as_path(), stale, true)
        }
        StorageCategory::CurrentAgyPatchedBinary => {
            if ctx.terminal_in_use {
                return blocked(StorageBlockedReason::TerminalInUse);
            }
            let (_, current) = collect_agy_patched_binary_candidates(
                data_dir,
                ctx.current_agy_patched_dir.as_deref(),
                &mut incomplete,
            );
            (data_dir.as_path(), current, true)
        }
        StorageCategory::OrphanSessionDerived => {
            if !ctx.reference_index_complete {
                return blocked(StorageBlockedReason::IndexIncomplete);
            }
            let retained_lyra = ctx.retained_lyra_sessions();
            (
                data_dir.as_path(),
                collect_orphan_session_derived_candidates(
                    data_dir,
                    &retained_lyra,
                    &ctx.retained_thread_ids,
                    ctx.now_ms,
                    &mut incomplete,
                ),
                true,
            )
        }
        StorageCategory::ExpiredScreenshots => (
            data_dir.as_path(),
            collect_expired_screenshot_candidates(data_dir, ctx.now_ms, &mut incomplete),
            true,
        ),
        StorageCategory::ExpiredCodeIndex => {
            let (expired, _) = collect_code_index_candidates(data_dir, ctx.now_ms, &mut incomplete);
            (data_dir.as_path(), expired, true)
        }
        StorageCategory::ActiveCodeIndex => {
            if ctx.any_session_running {
                return blocked(StorageBlockedReason::SessionRunning);
            }
            let (_, active) = collect_code_index_candidates(data_dir, ctx.now_ms, &mut incomplete);
            (data_dir.as_path(), active, true)
        }
        StorageCategory::ModelOptionsCache => (
            data_dir.as_path(),
            collect_model_options_cache_candidates(data_dir, &mut incomplete),
            true,
        ),
        StorageCategory::AgyOrphanConversations => {
            if !ctx.reference_index_complete {
                return blocked(StorageBlockedReason::IndexIncomplete);
            }
            if ctx.terminal_in_use {
                return blocked(StorageBlockedReason::TerminalInUse);
            }
            let scan = collect_agy_orphan_conversations(
                data_dir,
                &ctx.retained_agy_conversation_ids,
                ctx.now_ms,
                &mut incomplete,
            );
            if scan.candidates.is_empty() && scan.blocked_by_incomplete_index {
                return blocked(StorageBlockedReason::IndexIncomplete);
            }
            (data_dir.as_path(), scan.candidates, true)
        }
        StorageCategory::StaleStagedUpdates => {
            if ctx.update_in_progress {
                return blocked(StorageBlockedReason::UpdateInProgress);
            }
            let staged = collect_stale_staged_update_candidates(
                &ctx.update_staged_root,
                ctx.current_staged_update_dir.as_deref(),
                &mut incomplete,
            );
            (ctx.update_staged_root.as_path(), staged, true)
        }
        StorageCategory::EmptySessionTrash => {
            return StorageCategoryResult {
                id: category,
                removed_bytes: 0,
                removed_files: 0,
                skipped_files: 0,
                failed_files: 0,
                blocked_reason: None,
                error: Some("会话回收站需通过状态存储执行清理".into()),
            };
        }
    };

    let mut outcome = DeleteOutcome::default();
    for candidate in candidates {
        outcome.add(delete_path_safe(trusted_root, &candidate, remove_root_dir));
    }

    StorageCategoryResult {
        id: category,
        removed_bytes: outcome.removed_bytes,
        removed_files: outcome.removed_files,
        skipped_files: outcome.skipped_files,
        failed_files: outcome.failed_files,
        blocked_reason: None,
        error: None,
    }
}

// ===== 运行时快照构造与 Tauri 命令 =====

fn capture_runtime_context(app: &AppHandle) -> StorageRuntimeContext {
    let state = app.state::<AppState>();
    let data_dir = state.config_dir.clone();
    let now = now_ms();

    let agy_configured = state
        .settings
        .lock()
        .unwrap()
        .antigravity_path
        .clone();

    let worktrees: Vec<WorktreeSnapshot> = state
        .worktrees
        .lock()
        .unwrap()
        .list()
        .into_iter()
        .map(|w| WorktreeSnapshot {
            repo: w.repo,
            path: w.path,
            thread_id: w.thread_id,
        })
        .collect();

    let (
        retained_thread_ids,
        live_lyra_session_ids,
        trashed_lyra_session_ids,
        retained_agy_conversation_ids,
        trashed_threads_count,
        trash_file_bytes,
        reference_index_complete,
    ) = {
        let store = state.store.lock().unwrap();
        let trash = state.thread_trash.lock().unwrap();

        let trash_intact = trash.is_disk_file_intact();
        let history_intact = !store.has_unreadable_history();
        let index_complete = trash_intact && history_intact;

        let trash_bytes = fs::symlink_metadata(trash.file_path())
            .ok()
            .filter(|m| !is_reparse_or_symlink(m) && m.is_file())
            .map(|m| m.len())
            .unwrap_or(0);

        let mut threads_set: HashSet<String> = store
            .threads
            .iter()
            .map(|t| t.id.clone())
            .chain(trash.thread_ids())
            .chain(store.indexed_ids())
            .collect();

        let live_lyra: HashSet<String> = store
            .threads
            .iter()
            .filter_map(|t| t.acp_session_id.clone())
            .collect();
        let trashed_lyra: HashSet<String> = trash.session_ids().into_iter().collect();

        let agy_cids: HashSet<String> = store
            .threads
            .iter()
            .chain(trash.entries_iter_threads())
            .filter_map(|t| t.agy_conversation_id.as_deref())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let trash_meta = trash.entries_meta();
        let trash_count = trash_meta.len();
        for (tid, _) in trash_meta {
            threads_set.insert(tid);
        }

        (
            threads_set,
            live_lyra,
            trashed_lyra,
            agy_cids,
            trash_count,
            trash_bytes,
            index_complete,
        )
    };

    let (active_terminal_session_ids, terminal_in_use) = app
        .try_state::<crate::workspace_terminal::TerminalManager>()
        .map(|mgr| mgr.active_terminal_snapshot())
        .unwrap_or_default();

    let browser_in_use = crate::browser::cdp_direct::is_headless_in_use(app);
    let any_running = crate::any_session_running(&state);
    let update_in_progress = crate::updater::is_update_operation_in_progress();

    let temp_dir = std::env::temp_dir();
    let compiled_channel = crate::updater::compiled_channel_name();
    let update_staged_root = temp_dir.join(format!("{compiled_channel}-update-staged"));
    let scratch_root = temp_dir.join(SCRATCH_MARK);
    let current_staged_update_dir = crate::updater::read_staged_dir_readonly(&data_dir);
    let current_cua_driver_dir = crate::lyra::mcp::current_cua_driver_dir_name();
    let current_agy_patched_dir =
        crate::antigravity::unlock::current_patched_dir_name(&agy_configured);

    StorageRuntimeContext {
        data_dir,
        scratch_root,
        update_staged_root,
        current_staged_update_dir,
        current_cua_driver_dir,
        current_agy_patched_dir,
        worktrees,
        retained_thread_ids,
        live_lyra_session_ids,
        trashed_lyra_session_ids,
        retained_agy_conversation_ids,
        trashed_threads_count,
        trash_file_bytes,
        reference_index_complete,
        browser_in_use,
        terminal_in_use,
        active_terminal_session_ids,
        any_session_running: any_running,
        update_in_progress,
        now_ms: now,
    }
}

fn empty_session_trash_with_app(
    app: &AppHandle,
    max_trashed_at: Option<i64>,
) -> StorageCategoryResult {
    let state = app.state::<AppState>();
    let data_dir = state.config_dir.clone();

    let (purged, retained_sessions, before_trash_bytes, after_trash_bytes) = {
        let store = state.store.lock().unwrap();
        let mut trash = state.thread_trash.lock().unwrap();
        if !trash.is_disk_file_intact() || store.has_unreadable_history() {
            return StorageCategoryResult {
                id: StorageCategory::EmptySessionTrash,
                removed_bytes: 0,
                removed_files: 0,
                skipped_files: 0,
                failed_files: 0,
                blocked_reason: Some(StorageBlockedReason::IndexIncomplete),
                error: None,
            };
        }
        let protected_ids: HashSet<String> = store
            .threads
            .iter()
            .map(|t| t.id.clone())
            .chain(store.indexed_ids())
            .collect();
        let before_bytes = fs::symlink_metadata(trash.file_path())
            .ok()
            .map(|m| m.len())
            .unwrap_or(0);
        let purged = match trash.purge_confirmed(max_trashed_at, &protected_ids) {
            Ok(list) => list,
            Err(err) => {
                return StorageCategoryResult {
                    id: StorageCategory::EmptySessionTrash,
                    removed_bytes: 0,
                    removed_files: 0,
                    skipped_files: 0,
                    failed_files: 1,
                    blocked_reason: None,
                    error: Some(err),
                };
            }
        };
        let after_bytes = fs::symlink_metadata(trash.file_path())
            .ok()
            .map(|m| m.len())
            .unwrap_or(0);
        let retained_sessions: HashSet<String> = store
            .threads
            .iter()
            .filter_map(|t| t.acp_session_id.clone())
            .chain(trash.session_ids())
            .collect();
        (purged, retained_sessions, before_bytes, after_bytes)
    };

    if purged.is_empty() {
        return StorageCategoryResult {
            id: StorageCategory::EmptySessionTrash,
            removed_bytes: 0,
            removed_files: 0,
            skipped_files: 0,
            failed_files: 0,
            blocked_reason: None,
            error: None,
        };
    }

    let mut removed_bytes = before_trash_bytes.saturating_sub(after_trash_bytes);
    let mut removed_files = u64::from(removed_bytes > 0);
    let mut skipped_files = 0u64;
    let mut failed_files = 0u64;

    // 1. 清理不再被任何存活/剩余回收站会话引用的 Lyra session 文件与工具结果
    let outcome = delete_purged_lyra_session_files(&data_dir, &purged, &retained_sessions);
    removed_bytes = removed_bytes.saturating_add(outcome.removed_bytes);
    removed_files = removed_files.saturating_add(outcome.removed_files);
    skipped_files = skipped_files.saturating_add(outcome.skipped_files);
    failed_files = failed_files.saturating_add(outcome.failed_files);

    // 2. 世界线定向 GC（复用 time_machine::remove_threads_data，保护仍被 fork 会话共享的 timeline 和 blob）
    let tm_dir = data_dir.join("time-machine");
    let mut inc = false;
    let tm_before = measure_path_safe(&data_dir, &tm_dir, &mut inc);
    let purged_ids: HashSet<String> = purged.iter().map(|t| t.id.clone()).collect();
    crate::time_machine::remove_threads_data(&data_dir, &purged_ids);
    let tm_after = measure_path_safe(&data_dir, &tm_dir, &mut inc);
    removed_bytes = removed_bytes.saturating_add(tm_before.bytes.saturating_sub(tm_after.bytes));
    removed_files = removed_files.saturating_add(tm_before.files.saturating_sub(tm_after.files));

    // 3. 安全回收不再被任何存活/剩余回收站会话共享的 Nova-scratch 目录
    let scratch_root = std::env::temp_dir().join(SCRATCH_MARK);
    let scratch_candidates: Vec<PathBuf> = {
        let store = state.store.lock().unwrap();
        let trash = state.thread_trash.lock().unwrap();
        let retained_cwds: Vec<PathBuf> = store
            .threads
            .iter()
            .chain(trash.entries_iter_threads())
            .map(|t| PathBuf::from(crate::project_path_key(&t.cwd)))
            .collect();
        purged
            .iter()
            .filter_map(|thread| {
                if !thread.cwd.contains(SCRATCH_MARK) {
                    return None;
                }
                let raw_cwd = PathBuf::from(&thread.cwd);
                if !path_within(&scratch_root, &raw_cwd)
                    || normalize_path_key(&raw_cwd) == normalize_path_key(&scratch_root)
                {
                    return None;
                }
                let key = PathBuf::from(crate::project_path_key(&thread.cwd));
                let shared = retained_cwds
                    .iter()
                    .any(|r| r.starts_with(&key) || key.starts_with(r));
                (!shared).then_some(raw_cwd)
            })
            .collect()
    };
    for scratch_dir in scratch_candidates {
        let out = delete_path_safe(&scratch_root, &scratch_dir, true);
        removed_bytes = removed_bytes.saturating_add(out.removed_bytes);
        removed_files = removed_files.saturating_add(out.removed_files);
        skipped_files = skipped_files.saturating_add(out.skipped_files);
        failed_files = failed_files.saturating_add(out.failed_files);
    }

    StorageCategoryResult {
        id: StorageCategory::EmptySessionTrash,
        removed_bytes,
        removed_files,
        skipped_files,
        failed_files,
        blocked_reason: None,
        error: None,
    }
}

fn delete_purged_lyra_session_files(
    data_dir: &Path,
    removed: &[Thread],
    retained_session_ids: &HashSet<String>,
) -> DeleteOutcome {
    let session_root = data_dir.join("alkaid").join("sessions");
    let tool_results_root = data_dir.join("alkaid").join("tool-results");
    let session_ids: HashSet<&str> = removed
        .iter()
        .filter(|thread| thread.agent_kind == AgentKind::Lyra)
        .filter_map(|thread| thread.acp_session_id.as_deref())
        .filter(|id| crate::valid_lyra_session_id(id) && !retained_session_ids.contains(*id))
        .collect();
    let mut outcome = DeleteOutcome::default();
    for id in session_ids {
        for suffix in [
            ".json",
            ".slim.json",
            ".pending.json",
            ".pending.pending.tmp",
            ".jsonl",
            ".context.json",
            ".context.json.tmp",
            ".errors.jsonl",
        ] {
            let path = session_root.join(format!("{id}{suffix}"));
            outcome.add(delete_path_safe(data_dir, &path, true));
        }
        let tool_dir = tool_results_root.join(id);
        outcome.add(delete_path_safe(data_dir, &tool_dir, true));
    }
    outcome
}

#[tauri::command]
pub async fn scan_storage(app: AppHandle) -> Result<StorageOverview, String> {
    let ctx = capture_runtime_context(&app);
    tauri::async_runtime::spawn_blocking(move || scan_with_context(&ctx))
        .await
        .map_err(|e| format!("存储空间扫描任务中断：{e}"))
}

#[tauri::command]
pub async fn clean_storage(
    app: AppHandle,
    categories: Vec<StorageCategory>,
    max_trashed_at: Option<i64>,
) -> Result<StorageCleanupResult, String> {
    let mut unique = Vec::with_capacity(categories.len());
    let mut seen = HashSet::with_capacity(categories.len());
    for cat in categories {
        if seen.insert(cat) {
            unique.push(cat);
        }
    }
    if unique.is_empty() {
        return Ok(StorageCleanupResult::default());
    }

    let _cleanup_guard = SessionCleanupGuard::try_acquire()
        .ok_or_else(|| "后台正在执行存储或会话清理，请稍候再试".to_string())?;

    let mut results_by_cat: HashMap<StorageCategory, StorageCategoryResult> = HashMap::new();

    // 1. 浏览器缓存类别：在与无头浏览器启动互斥的锁内执行
    let browser_cats: Vec<StorageCategory> = unique
        .iter()
        .copied()
        .filter(|c| {
            matches!(
                c,
                StorageCategory::HeadlessBrowserCache | StorageCategory::BrowserComponentCache
            )
        })
        .collect();
    if !browser_cats.is_empty() {
        let base_ctx = capture_runtime_context(&app);
        let cats_for_task = browser_cats.clone();
        match crate::browser::cdp_direct::with_idle_headless_profile_lock(&app, move |_profile| {
            let mut unlocked_ctx = base_ctx;
            unlocked_ctx.browser_in_use = false;
            cats_for_task
                .into_iter()
                .map(|c| (c, clean_filesystem_category_with_context(&unlocked_ctx, c)))
                .collect::<Vec<_>>()
        })
        .await
        {
            Ok(done) => {
                for (c, r) in done {
                    results_by_cat.insert(c, r);
                }
            }
            Err(()) => {
                for c in browser_cats {
                    results_by_cat.insert(
                        c,
                        StorageCategoryResult {
                            id: c,
                            removed_bytes: 0,
                            removed_files: 0,
                            skipped_files: 0,
                            failed_files: 0,
                            blocked_reason: Some(StorageBlockedReason::BrowserInUse),
                            error: None,
                        },
                    );
                }
            }
        }
    }

    // 2. 终端与 AGY 相关类别：持有 TerminalManager 维护写锁防止与终端启动竞态
    let terminal_cats: Vec<StorageCategory> = unique
        .iter()
        .copied()
        .filter(|c| {
            matches!(
                c,
                StorageCategory::TerminalLogs
                    | StorageCategory::AgyRuntimeCache
                    | StorageCategory::StaleAgyPatchedBinaries
                    | StorageCategory::CurrentAgyPatchedBinary
                    | StorageCategory::AgyOrphanConversations
            )
        })
        .collect();
    if !terminal_cats.is_empty() {
        let lock_opt = app
            .try_state::<crate::workspace_terminal::TerminalManager>()
            .and_then(|mgr| mgr.try_lock_storage_maintenance());
        match lock_opt {
            Some((guard, active_ids, any_live)) => {
                let mut ctx = capture_runtime_context(&app);
                ctx.active_terminal_session_ids = active_ids;
                ctx.terminal_in_use = any_live;
                let cats_for_task = terminal_cats.clone();
                let done = tauri::async_runtime::spawn_blocking(move || {
                    let _keep_guard = guard;
                    cats_for_task
                        .into_iter()
                        .map(|c| (c, clean_filesystem_category_with_context(&ctx, c)))
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|e| format!("终端存储清理任务中断：{e}"))?;
                for (c, r) in done {
                    results_by_cat.insert(c, r);
                }
            }
            None => {
                for c in terminal_cats {
                    results_by_cat.insert(
                        c,
                        StorageCategoryResult {
                            id: c,
                            removed_bytes: 0,
                            removed_files: 0,
                            skipped_files: 0,
                            failed_files: 0,
                            blocked_reason: Some(StorageBlockedReason::TerminalInUse),
                            error: None,
                        },
                    );
                }
            }
        }
    }

    // 3. 升级暂存包：持有 UPDATE_OPERATION_LOCK 防止与后台下载/解压冲突
    if unique.contains(&StorageCategory::StaleStagedUpdates) {
        if let Some(update_guard) = crate::updater::try_lock_update_operation() {
            let mut ctx = capture_runtime_context(&app);
            ctx.update_in_progress = false;
            ctx.current_staged_update_dir = crate::updater::read_staged_dir_readonly(&ctx.data_dir);
            let res = tauri::async_runtime::spawn_blocking(move || {
                clean_filesystem_category_with_context(&ctx, StorageCategory::StaleStagedUpdates)
            })
            .await
            .map_err(|e| format!("升级包清理任务中断：{e}"))?;
            drop(update_guard);
            results_by_cat.insert(StorageCategory::StaleStagedUpdates, res);
        } else {
            results_by_cat.insert(
                StorageCategory::StaleStagedUpdates,
                StorageCategoryResult {
                    id: StorageCategory::StaleStagedUpdates,
                    removed_bytes: 0,
                    removed_files: 0,
                    skipped_files: 0,
                    failed_files: 0,
                    blocked_reason: Some(StorageBlockedReason::UpdateInProgress),
                    error: None,
                },
            );
        }
    }

    // 4. 先处理回收站清空（释放引用后再跑孤儿对账更彻底）
    if unique.contains(&StorageCategory::EmptySessionTrash) {
        let app_handle = app.clone();
        let res = tauri::async_runtime::spawn_blocking(move || {
            empty_session_trash_with_app(&app_handle, max_trashed_at)
        })
        .await
        .map_err(|e| format!("清空回收站任务中断：{e}"))?;
        results_by_cat.insert(StorageCategory::EmptySessionTrash, res);
    }

    // 5. 其余文件系统类别
    let remaining_cats: Vec<StorageCategory> = unique
        .iter()
        .copied()
        .filter(|c| !results_by_cat.contains_key(c))
        .collect();
    if !remaining_cats.is_empty() {
        let ctx = capture_runtime_context(&app);
        let done = tauri::async_runtime::spawn_blocking(move || {
            remaining_cats
                .into_iter()
                .map(|c| (c, clean_filesystem_category_with_context(&ctx, c)))
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| format!("存储清理任务中断：{e}"))?;
        for (c, r) in done {
            results_by_cat.insert(c, r);
        }
    }

    let mut summary = StorageCleanupResult::default();
    for cat in unique {
        if let Some(res) = results_by_cat.remove(&cat) {
            summary.removed_bytes = summary.removed_bytes.saturating_add(res.removed_bytes);
            summary.removed_files = summary.removed_files.saturating_add(res.removed_files);
            summary.skipped_files = summary.skipped_files.saturating_add(res.skipped_files);
            summary.failed_files = summary.failed_files.saturating_add(res.failed_files);
            summary.categories.push(res);
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{ThreadStore, ThreadTrashStore};

    // 固定在周三，确保向前偏移 2 天 / 10 天均跨越足够的工作日小时数。
    const TEST_NOW_MS: i64 = 1_766_570_400_000; // 2025-12-24 10:00:00 UTC

    fn set_age_days(path: &Path, days_ago: i64) {
        let secs = u64::try_from((TEST_NOW_MS / 1000) - days_ago * 86_400).unwrap();
        let target_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .unwrap()
                .set_modified(target_time)
                .unwrap();
        }
        #[cfg(unix)]
        {
            if path.is_file() {
                fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(target_time)
                    .unwrap();
            } else {
                use std::os::unix::ffi::OsStrExt;
                let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                let ts = libc::timespec {
                    tv_sec: secs as libc::time_t,
                    tv_nsec: 0,
                };
                let times = [ts, ts];
                assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), 0) }, 0);
            }
        }
    }

    fn write_aged(path: &Path, content: &[u8], days_ago: i64) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
        set_age_days(path, days_ago);
    }

    fn base_ctx(data_dir: &Path, temp_root: &Path) -> StorageRuntimeContext {
        let scratch_root = temp_root.join(SCRATCH_MARK);
        let update_staged_root = temp_root.join("release-update-staged");
        fs::create_dir_all(data_dir).unwrap();
        fs::create_dir_all(&scratch_root).unwrap();
        fs::create_dir_all(&update_staged_root).unwrap();
        StorageRuntimeContext {
            data_dir: data_dir.to_path_buf(),
            scratch_root,
            update_staged_root,
            current_staged_update_dir: None,
            current_cua_driver_dir: "cua-0.75.4-current-x86_64".into(),
            current_agy_patched_dir: Some("agy-1000-200".into()),
            worktrees: Vec::new(),
            retained_thread_ids: HashSet::new(),
            live_lyra_session_ids: HashSet::new(),
            trashed_lyra_session_ids: HashSet::new(),
            retained_agy_conversation_ids: HashSet::new(),
            trashed_threads_count: 0,
            trash_file_bytes: 0,
            reference_index_complete: true,
            browser_in_use: false,
            terminal_in_use: false,
            active_terminal_session_ids: HashSet::new(),
            any_session_running: false,
            update_in_progress: false,
            now_ms: TEST_NOW_MS,
        }
    }

    fn init_agy_summaries_db(db_path: &Path, rows: &[(&str, &str, &str, i64)], parents: &[(&str, &str)]) {
        if let Some(p) = db_path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        let conn = Connection::open(db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                winning_conversation_id TEXT NOT NULL DEFAULT '',
                group_id TEXT NOT NULL DEFAULT '',
                not_fully_idle NUMERIC NOT NULL DEFAULT 0
            );
            CREATE TABLE conversation_parents (
                conversation_id TEXT PRIMARY KEY,
                parent_id TEXT NOT NULL
            ) WITHOUT ROWID;",
        )
        .unwrap();
        for (cid, parent, group, not_idle) in rows {
            conn.execute(
                "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id, group_id, not_fully_idle) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![cid, parent, group, not_idle],
            )
            .unwrap();
        }
        for (cid, pid) in parents {
            conn.execute(
                "INSERT INTO conversation_parents (conversation_id, parent_id) VALUES (?1, ?2)",
                rusqlite::params![cid, pid],
            )
            .unwrap();
        }
    }

    #[test]
    fn storage_category_rejects_unknown_names_and_paths() {
        for invalid in [
            r#"["../etc/passwd"]"#,
            r#"["C:\\Users\\test\\.nova"]"#,
            r#"["unknownCategory"]"#,
            r#"["threads"]"#,
            r#"["threadAssets"]"#,
        ] {
            assert!(
                serde_json::from_str::<Vec<StorageCategory>>(invalid).is_err(),
                "应当拒绝非法清理类别输入: {invalid}"
            );
        }
    }

    #[test]
    fn browser_cache_cleanup_preserves_cookies_and_site_storage_and_respects_in_use_guard() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nova");
        let tmp = dir.path().join("tmp");
        let mut ctx = base_ctx(&data, &tmp);

        let hb = data.join("headless-browser");
        write_aged(&hb.join("Default").join("Cache").join("f_001"), &[1u8; 4096], 15);
        write_aged(&hb.join("Default").join("Code Cache").join("js_01"), &[2u8; 2048], 15);
        write_aged(&hb.join("GrShaderCache").join("shader.bin"), &[3u8; 1024], 15);
        write_aged(&hb.join("component_crx_cache").join("ext.crx"), &[4u8; 8192], 15);

        let cookie_sentinel = b"COOKIE-AUTH-SENTINEL";
        let ls_sentinel = b"LOCAL-STORAGE-SENTINEL";
        let idb_sentinel = b"INDEXED-DB-SENTINEL";
        let native_sentinel = b"NATIVE-BROWSER-SENTINEL";
        write_aged(&hb.join("Default").join("Network").join("Cookies"), cookie_sentinel, 30);
        write_aged(&hb.join("Default").join("Local Storage").join("leveldb").join("001.ldb"), ls_sentinel, 30);
        write_aged(&hb.join("Default").join("IndexedDB").join("site.db"), idb_sentinel, 30);
        write_aged(&hb.join("Local State"), b"{\"os_crypt\":{}}", 30);
        write_aged(&data.join("native-browser-profile").join("Cookies"), native_sentinel, 30);

        // 浏览器使用中：扫描显示阻塞且清理跳过
        ctx.browser_in_use = true;
        let blocked_overview = scan_with_context(&ctx);
        let cache_stat = blocked_overview
            .categories
            .iter()
            .find(|c| c.id == StorageCategory::HeadlessBrowserCache)
            .unwrap();
        assert_eq!(cache_stat.cleanable_bytes, 0);
        assert_eq!(cache_stat.blocked_bytes, 4096 + 2048 + 1024);
        assert_eq!(cache_stat.blocked_reason, Some(StorageBlockedReason::BrowserInUse));
        let blocked_clean =
            clean_filesystem_category_with_context(&ctx, StorageCategory::HeadlessBrowserCache);
        assert_eq!(blocked_clean.removed_bytes, 0);
        assert_eq!(blocked_clean.blocked_reason, Some(StorageBlockedReason::BrowserInUse));
        assert!(hb.join("Default").join("Cache").join("f_001").exists());

        // 浏览器闲置：仅删除白名单缓存，保留全部用户站点数据与组件缓存（未选组件缓存）
        ctx.browser_in_use = false;
        let res =
            clean_filesystem_category_with_context(&ctx, StorageCategory::HeadlessBrowserCache);
        assert_eq!(res.removed_bytes, 4096 + 2048 + 1024);
        assert_eq!(res.removed_files, 3);
        assert!(!hb.join("Default").join("Cache").join("f_001").exists());
        assert!(hb.join("component_crx_cache").join("ext.crx").exists());
        assert_eq!(
            fs::read(hb.join("Default").join("Network").join("Cookies")).unwrap(),
            cookie_sentinel
        );
        assert_eq!(
            fs::read(hb.join("Default").join("Local Storage").join("leveldb").join("001.ldb")).unwrap(),
            ls_sentinel
        );
        assert_eq!(
            fs::read(hb.join("Default").join("IndexedDB").join("site.db")).unwrap(),
            idb_sentinel
        );
        assert_eq!(
            fs::read(data.join("native-browser-profile").join("Cookies")).unwrap(),
            native_sentinel
        );

        // 连续第二次执行幂等返回 0
        let second =
            clean_filesystem_category_with_context(&ctx, StorageCategory::HeadlessBrowserCache);
        assert_eq!(second.removed_bytes, 0);
        assert_eq!(second.removed_files, 0);
    }

    #[test]
    fn agy_profile_preserves_tokens_configs_and_subagent_chains_even_for_unlisted_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nova");
        let tmp = dir.path().join("tmp");
        let mut ctx = base_ctx(&data, &tmp);

        // 模拟一个已不在 antigravity-accounts.json 中的旧账号 profile
        let cli_dir = data
            .join("terminal-agy-profiles")
            .join("removed-account-id")
            .join(".gemini")
            .join("antigravity-cli");

        let token_sentinel = b"OAUTH-REFRESH-TOKEN-SECRET";
        let settings_sentinel = b"{\"theme\":\"dark\"}";
        let install_sentinel = b"install-uuid-123";
        write_aged(&cli_dir.join("antigravity-oauth-token"), token_sentinel, 60);
        write_aged(&cli_dir.join("settings.json"), settings_sentinel, 60);
        write_aged(&cli_dir.join("installation_id"), install_sentinel, 60);
        write_aged(&cli_dir.join("custom_unknown.dat"), b"KEEP-UNKNOWN", 60);

        // 缓存与日志（7天前 vs 今天）
        write_aged(&cli_dir.join("cache").join("c1.bin"), &[9u8; 500], 20);
        write_aged(&cli_dir.join("crashes").join("dump.dmp"), &[9u8; 300], 20);
        write_aged(&cli_dir.join("log").join("old.log"), &[9u8; 400], 20);
        write_aged(&cli_dir.join("log").join("fresh.log"), &[9u8; 250], 0);

        // 5 类会话：
        // 1) 存活主会话 parent_cid
        // 2) 通过 conversation_summaries.parent_conversation_id 关联的子代理 sub_db_cid
        // 3) 仅在 parent transcript_full.jsonl 中出现的子代理 sub_transcript_cid
        // 4) 未写入 summaries 表的未知磁盘会话 unlisted_cid（保守保留）
        // 5) 已确认孤儿且超过 24h 的失效会话 orphan_cid
        let parent_cid = "11111111-1111-4111-8111-111111111111";
        let sub_db_cid = "22222222-2222-4222-8222-222222222222";
        let sub_transcript_cid = "33333333-3333-4333-8333-333333333333";
        let unlisted_cid = "44444444-4444-4444-8444-444444444444";
        let orphan_cid = "55555555-5555-4555-8555-555555555555";

        ctx.retained_agy_conversation_ids.insert(parent_cid.into());

        init_agy_summaries_db(
            &cli_dir.join("conversation_summaries.db"),
            &[
                (parent_cid, "", "", 0),
                (sub_db_cid, parent_cid, "", 0),
                (sub_transcript_cid, "", "", 0),
                (orphan_cid, "", "", 0),
            ],
            &[],
        );

        for cid in [parent_cid, sub_db_cid, sub_transcript_cid, unlisted_cid, orphan_cid] {
            let conv_db = cli_dir.join("conversations").join(format!("{cid}.db"));
            write_aged(&conv_db, &[7u8; 1000], 15);
            let logs = cli_dir
                .join("brain")
                .join(cid)
                .join(".system_generated")
                .join("logs");
            let body = if cid == parent_cid {
                format!(
                    "{{\"tool\":\"invoke_subagent\",\"result\":\"conversation://{sub_transcript_cid}\"}}\n"
                )
            } else {
                "{\"step\":1}\n".to_string()
            };
            write_aged(&logs.join("transcript_full.jsonl"), body.as_bytes(), 15);
            set_age_days(&cli_dir.join("brain").join(cid), 15);
        }

        // 先测推荐缓存清理：不动任何 brain / conversations / token
        let cache_res =
            clean_filesystem_category_with_context(&ctx, StorageCategory::AgyRuntimeCache);
        assert_eq!(cache_res.removed_bytes, 500 + 300 + 400);
        assert!(cli_dir.join("log").join("fresh.log").exists(), "近期日志应保留");
        assert!(cli_dir.join("conversations").join(format!("{orphan_cid}.db")).exists());

        // 终端运行中：深度清理必须跳过
        ctx.terminal_in_use = true;
        let blocked_agy =
            clean_filesystem_category_with_context(&ctx, StorageCategory::AgyOrphanConversations);
        assert_eq!(blocked_agy.removed_bytes, 0);
        assert_eq!(blocked_agy.blocked_reason, Some(StorageBlockedReason::TerminalInUse));
        assert!(cli_dir.join("conversations").join(format!("{orphan_cid}.db")).exists());

        // 终端空闲：仅删除确认孤儿 orphan_cid，其余 4 个会话与全部凭据文件原封不动
        ctx.terminal_in_use = false;
        let orphan_res =
            clean_filesystem_category_with_context(&ctx, StorageCategory::AgyOrphanConversations);
        assert!(orphan_res.removed_bytes > 1000);
        assert!(!cli_dir.join("conversations").join(format!("{orphan_cid}.db")).exists());
        assert!(!cli_dir.join("brain").join(orphan_cid).exists());

        for kept_cid in [parent_cid, sub_db_cid, sub_transcript_cid, unlisted_cid] {
            assert!(
                cli_dir.join("conversations").join(format!("{kept_cid}.db")).exists(),
                "会话 {kept_cid} 的数据库必须保留"
            );
            assert!(
                cli_dir.join("brain").join(kept_cid).exists(),
                "会话 {kept_cid} 的 brain 目录必须保留"
            );
        }
        assert_eq!(fs::read(cli_dir.join("antigravity-oauth-token")).unwrap(), token_sentinel);
        assert_eq!(fs::read(cli_dir.join("settings.json")).unwrap(), settings_sentinel);
        assert_eq!(fs::read(cli_dir.join("installation_id")).unwrap(), install_sentinel);
        assert_eq!(fs::read(cli_dir.join("custom_unknown.dat")).unwrap(), b"KEEP-UNKNOWN");
    }

    #[test]
    fn corrupt_summaries_or_incomplete_index_fails_closed_without_deleting_history() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nova");
        let tmp = dir.path().join("tmp");
        let mut ctx = base_ctx(&data, &tmp);

        let cli_dir = data
            .join("terminal-agy-profiles")
            .join("acc-corrupt")
            .join(".gemini")
            .join("antigravity-cli");
        let cid = "66666666-6666-4666-8666-666666666666";
        write_aged(
            &cli_dir.join("conversations").join(format!("{cid}.db")),
            &[5u8; 2048],
            20,
        );
        // 写入损坏的 summaries db
        write_aged(&cli_dir.join("conversation_summaries.db"), b"not-a-sqlite-file", 20);

        let overview = scan_with_context(&ctx);
        let agy_cat = overview
            .categories
            .iter()
            .find(|c| c.id == StorageCategory::AgyOrphanConversations)
            .unwrap();
        assert_eq!(agy_cat.cleanable_bytes, 0);
        assert_eq!(agy_cat.blocked_reason, Some(StorageBlockedReason::IndexIncomplete));

        let clean_res =
            clean_filesystem_category_with_context(&ctx, StorageCategory::AgyOrphanConversations);
        assert_eq!(clean_res.removed_bytes, 0);
        assert!(cli_dir.join("conversations").join(format!("{cid}.db")).exists());

        // 回收站或历史索引不完整时，孤儿 Lyra session 也必须拒绝清理
        write_aged(
            &data.join("alkaid").join("sessions").join("lyra-orphan-1.json"),
            b"{}",
            20,
        );
        ctx.reference_index_complete = false;
        let lyra_res =
            clean_filesystem_category_with_context(&ctx, StorageCategory::OrphanSessionDerived);
        assert_eq!(lyra_res.removed_bytes, 0);
        assert_eq!(lyra_res.blocked_reason, Some(StorageBlockedReason::IndexIncomplete));
        assert!(data.join("alkaid").join("sessions").join("lyra-orphan-1.json").exists());
    }

    #[test]
    fn drivers_patches_lyra_sessions_and_protected_core_data_obey_exact_contracts() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nova");
        let tmp = dir.path().join("tmp");
        let mut ctx = base_ctx(&data, &tmp);

        // 驱动：当前版本、旧版本、未知目录并存
        write_aged(&data.join("drivers").join("cua-0.75.4-current-x86_64").join("cua.exe"), &[1; 1000], 30);
        write_aged(&data.join("drivers").join("cua-0.74.0-old-x86_64").join("cua.exe"), &[2; 900], 30);
        write_aged(&data.join("drivers").join("custom-driver").join("keep.bin"), &[3; 800], 30);

        // AGY 补丁副本：当前指纹、旧指纹、未知目录并存
        write_aged(&data.join("agy-unlocked").join("agy-1000-200").join("agy.exe"), &[4; 1500], 30);
        write_aged(&data.join("agy-unlocked").join("agy-900-100").join("agy.exe"), &[5; 1400], 30);
        write_aged(&data.join("agy-unlocked").join("notes").join("readme.txt"), &[6; 100], 30);

        // Lyra session：存活、回收站、刚创建未满24h、确认过期孤儿
        ctx.live_lyra_session_ids.insert("sess_live".into());
        ctx.trashed_lyra_session_ids.insert("sess_trashed".into());
        write_aged(&data.join("alkaid").join("sessions").join("sess_live.json"), &[1; 300], 20);
        write_aged(&data.join("alkaid").join("sessions").join("sess_trashed.json"), &[2; 300], 20);
        write_aged(&data.join("alkaid").join("sessions").join("sess_fresh.json"), &[3; 300], 0);
        write_aged(&data.join("alkaid").join("sessions").join("sess_orphan.json"), &[4; 640], 10);
        write_aged(&data.join("alkaid").join("tool-results").join("sess_orphan").join("out.txt"), &[5; 360], 10);
        set_age_days(&data.join("alkaid").join("tool-results").join("sess_orphan"), 10);

        // 核心受保护数据哨兵：threads/, threads.json, session-history/, thread-assets/, vault.json, skills/, project-memory/
        let sentinels: &[(&[&str], &[u8])] = &[
            (&["threads", "t1.json"], b"THREAD-JSON-SENTINEL"),
            (&["threads", "t1.parts", "chunk0"], b"THREAD-CHUNK-SENTINEL"),
            (&["threads.json"], b"LEGACY-AGGREGATE-SENTINEL"),
            (&["session-history", "history.sqlite"], b"SQLITE-HISTORY-SENTINEL"),
            (&["thread-assets", "ab12cd.png"], b"ASSET-IMAGE-SENTINEL"),
            (&["vault.json"], b"VAULT-SECRET-SENTINEL"),
            (&["settings.json.before-backend-migration"], b"BACKUP-CONFIG-SENTINEL"),
            (&["skills", "my-skill", "SKILL.md"], b"PERSONAL-SKILL-SENTINEL"),
            (&["alkaid", "project-memory", "mem.json"], b"PROJECT-MEMORY-SENTINEL"),
        ];
        for (rel, content) in sentinels {
            let mut p = data.clone();
            for s in *rel {
                p.push(s);
            }
            write_aged(&p, content, 60);
        }

        // 扫描只读性与分类互斥性验证：没有任何文件被修改，且总占用等于各互斥分组之和
        let overview_before = scan_with_context(&ctx);
        let group_sum: u64 = overview_before.groups.iter().map(|g| g.bytes).sum();
        assert_eq!(overview_before.total_bytes, group_sum, "各顶层分组必须互斥且合计等于总占用");

        // 执行全部非回收站文件系统类别清理
        for cat in StorageCategory::ALL {
            if cat == StorageCategory::EmptySessionTrash {
                continue;
            }
            if cat == StorageCategory::CurrentAgyPatchedBinary {
                // 先不执行深度补丁清理，验证推荐清理保留当前指纹版本
                continue;
            }
            clean_filesystem_category_with_context(&ctx, cat);
        }

        assert!(data.join("drivers").join("cua-0.75.4-current-x86_64").join("cua.exe").exists());
        assert!(!data.join("drivers").join("cua-0.74.0-old-x86_64").exists());
        assert!(data.join("drivers").join("custom-driver").join("keep.bin").exists());

        assert!(data.join("agy-unlocked").join("agy-1000-200").join("agy.exe").exists());
        assert!(!data.join("agy-unlocked").join("agy-900-100").exists());
        assert!(data.join("agy-unlocked").join("notes").join("readme.txt").exists());

        assert!(data.join("alkaid").join("sessions").join("sess_live.json").exists());
        assert!(data.join("alkaid").join("sessions").join("sess_trashed.json").exists());
        assert!(data.join("alkaid").join("sessions").join("sess_fresh.json").exists());
        assert!(!data.join("alkaid").join("sessions").join("sess_orphan.json").exists());
        assert!(!data.join("alkaid").join("tool-results").join("sess_orphan").exists());

        // 逐一校验所有受保护核心文件存在且内容一字不差
        for (rel, expected) in sentinels {
            let mut p = data.clone();
            for s in *rel {
                p.push(s);
            }
            assert_eq!(
                fs::read(&p).unwrap().as_slice(),
                *expected,
                "受保护文件必须原样保留: {}",
                p.display()
            );
        }
    }

    #[test]
    fn symlink_and_windows_junction_inside_whitelisted_cache_never_escape_to_external_repo() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nova");
        let tmp = dir.path().join("tmp");
        let external_repo = dir.path().join("user-precious-repo");
        fs::create_dir_all(&external_repo).unwrap();
        let external_file = external_repo.join("main.rs");
        let sentinel = b"fn precious_user_work() {}";
        write_aged(&external_file, sentinel, 30);

        let ctx = base_ctx(&data, &tmp);
        let cache_dir = data.join("headless-browser").join("Default").join("Cache");
        fs::create_dir_all(&cache_dir).unwrap();
        write_aged(&cache_dir.join("real_cache.bin"), &[8u8; 512], 20);

        let link_inside_cache = cache_dir.join("escaped_link");
        #[cfg(windows)]
        {
            // Windows 下使用 cmd mklink /J 创建真实目录联接（无需管理员权限，正是 skills 同步使用的类型）
            let status = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &link_inside_cache.to_string_lossy(),
                    &external_repo.to_string_lossy(),
                ])
                .output()
                .unwrap();
            assert!(status.status.success(), "测试构造 junction 失败");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&external_repo, &link_inside_cache).unwrap();
        }

        // 扫描不得把外部仓库算进缓存大小
        let overview = scan_with_context(&ctx);
        let browser_cat = overview
            .categories
            .iter()
            .find(|c| c.id == StorageCategory::HeadlessBrowserCache)
            .unwrap();
        assert_eq!(browser_cat.cleanable_bytes, 512);

        // 清理只删真实缓存文件，跳过 junction/symlink，外部仓库毫发无损
        let clean =
            clean_filesystem_category_with_context(&ctx, StorageCategory::HeadlessBrowserCache);
        assert_eq!(clean.removed_bytes, 512);
        assert!(clean.skipped_files >= 1);
        assert_eq!(fs::read(&external_file).unwrap(), sentinel);
    }

    #[test]
    fn trash_purge_respects_timestamp_cutoff_and_rolls_back_on_save_failure() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_path_buf();
        let mut trash = ThreadTrashStore::load(&data);

        let mut t1 = Thread::new(
            dir.path().to_string_lossy().into_owned(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        t1.id = "t-old".into();
        t1.title = "旧回收会话".into();
        let mut t2 = Thread::new(
            dir.path().to_string_lossy().into_owned(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        t2.id = "t-new".into();
        t2.title = "确认后刚进回收站的会话".into();
        trash.move_to_trash(vec![t1], 1000).unwrap();
        trash.move_to_trash(vec![t2], 2000).unwrap();

        // 仅清理 <= 1500 的确认范围，保留 2000 的新条目
        let purged = trash.purge_confirmed(Some(1500), &HashSet::new()).unwrap();
        assert_eq!(purged.len(), 1);
        assert_eq!(purged[0].id, "t-old");
        assert_eq!(trash.thread_ids(), vec!["t-new".to_string()]);

        // 模拟持久化失败（将 thread-trash.json.tmp 预先占为非空目录导致写入失败）：内存条目必须完整回滚
        let blocking_tmp = data.join("thread-trash.json.tmp");
        fs::create_dir_all(blocking_tmp.join("nested")).unwrap();
        let err = trash.purge_confirmed(None, &HashSet::new());
        assert!(err.is_err(), "落盘失败应返回错误而非静默吞掉");
        assert_eq!(
            trash.thread_ids(),
            vec!["t-new".to_string()],
            "落盘失败时回收站条目必须回滚保留"
        );

        // 也顺便验证共享 scratch 目录保护
        let shared_scratch = dir.path().join(SCRATCH_MARK).join("shared-dir");
        fs::create_dir_all(&shared_scratch).unwrap();
        fs::write(shared_scratch.join("work.txt"), b"keep").unwrap();
        let mut store = ThreadStore::load_runtime(data.join("store-sub")).unwrap();
        let mut live_fork = Thread::new(
            shared_scratch.to_string_lossy().into_owned(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        live_fork.id = "fork-live".into();
        let mut removed_orig = Thread::new(
            shared_scratch.to_string_lossy().into_owned(),
            AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        removed_orig.id = "orig-removed".into();
        store.threads.push(live_fork);
        let empty_trash = ThreadTrashStore::load(&data.join("store-sub"));
        store.cleanup_unused_scratch_dirs(&[removed_orig], &empty_trash);
        assert!(
            shared_scratch.join("work.txt").exists(),
            "仍被存活 fork 会话共享的 scratch 目录不得删除"
        );
    }

    #[test]
    fn staged_updates_and_split_tiers_preserve_current_marker_and_never_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("nova");
        let tmp = dir.path().join("tmp");
        let mut ctx = base_ctx(&data, &tmp);

        // 升级包：当前暂存版本 vs 旧暂存版本
        let current_upd = ctx.update_staged_root.join("0.1.820");
        let stale_upd = ctx.update_staged_root.join("0.1.818");
        write_aged(&current_upd.join("Nova.exe"), &[7u8; 4000], 2);
        write_aged(&stale_upd.join("Nova.exe"), &[6u8; 3000], 20);
        ctx.current_staged_update_dir = Some(current_upd.clone());

        // 代码索引：过期 >7d vs 近期 <=7d
        let old_idx = data.join("codemap-v3-native").join("old-proj");
        let new_idx = data.join("codemap-v3-native").join("new-proj");
        write_aged(&old_idx.join("index.bin"), &[1u8; 1200], 20);
        set_age_days(&old_idx, 20);
        write_aged(&new_idx.join("index.bin"), &[2u8; 800], 1);

        let ov = scan_with_context(&ctx);
        let find_cat = |id: StorageCategory| ov.categories.iter().find(|c| c.id == id).unwrap();
        assert_eq!(find_cat(StorageCategory::StaleStagedUpdates).cleanable_bytes, 3000);
        assert_eq!(find_cat(StorageCategory::ExpiredCodeIndex).cleanable_bytes, 1200);
        assert_eq!(find_cat(StorageCategory::ActiveCodeIndex).cleanable_bytes, 800);

        // 更新下载进行中时阻塞清理
        ctx.update_in_progress = true;
        let blocked =
            clean_filesystem_category_with_context(&ctx, StorageCategory::StaleStagedUpdates);
        assert_eq!(blocked.removed_bytes, 0);
        assert_eq!(blocked.blocked_reason, Some(StorageBlockedReason::UpdateInProgress));
        assert!(stale_upd.join("Nova.exe").exists());

        // 更新空闲后仅删除旧版本升级包，保留当前有效待安装版本
        ctx.update_in_progress = false;
        let cleaned =
            clean_filesystem_category_with_context(&ctx, StorageCategory::StaleStagedUpdates);
        assert_eq!(cleaned.removed_bytes, 3000);
        assert!(!stale_upd.exists());
        assert!(current_upd.join("Nova.exe").exists());
    }

    #[test]
    #[ignore]
    fn readonly_benchmark_on_env_data_dir() {
        let Some(target) = std::env::var_os("NOVA_BENCH_DATA_DIR") else {
            return;
        };
        let data_dir = PathBuf::from(target);
        assert!(data_dir.is_dir(), "NOVA_BENCH_DATA_DIR 必须指向已存在的目录");
        let tmp = tempfile::tempdir().unwrap();
        let mut ctx = base_ctx(&data_dir, tmp.path());
        ctx.now_ms = now_ms();
        ctx.current_cua_driver_dir = crate::lyra::mcp::current_cua_driver_dir_name();
        ctx.current_agy_patched_dir = crate::antigravity::unlock::current_patched_dir_name("agy");

        // 若存在真实历史库与回收站，只读提取保留的 AGY 会话 ID 验证孤儿识别准确性
        let hist_db = data_dir.join("session-history").join("history.sqlite");
        if hist_db.is_file() {
            if let Ok(conn) = Connection::open_with_flags(&hist_db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
                if let Ok(mut stmt) = conn.prepare("SELECT id, metadata FROM sessions") {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(r)) = rows.next() {
                            if let Ok(id) = r.get::<_, String>(0) {
                                ctx.retained_thread_ids.insert(id);
                            }
                            if let Ok(meta_str) = r.get::<_, String>(1) {
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&meta_str) {
                                    if let Some(sid) = v.get("acpSessionId").and_then(|x| x.as_str()) {
                                        ctx.live_lyra_session_ids.insert(sid.to_string());
                                    }
                                    if let Some(cid) = v.get("agyConversationId").and_then(|x| x.as_str()) {
                                        ctx.retained_agy_conversation_ids.insert(cid.to_ascii_lowercase());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let started = std::time::Instant::now();
        let overview = scan_with_context(&ctx);
        let elapsed = started.elapsed();

        let sum_groups: u64 = overview.groups.iter().map(|g| g.bytes).sum();
        assert_eq!(overview.total_bytes, sum_groups);
        println!(
            "[storage-bench] elapsed={:.2?} total_mb={:.2} incomplete={}",
            elapsed,
            overview.total_bytes as f64 / (1024.0 * 1024.0),
            overview.incomplete
        );
        for g in &overview.groups {
            println!(
                "  group {:?}: {:.2} MB",
                g.id,
                g.bytes as f64 / (1024.0 * 1024.0)
            );
        }
        for c in &overview.categories {
            if c.cleanable_bytes > 0 || c.blocked_bytes > 0 {
                println!(
                    "  cat {:?}: cleanable={:.2} MB (files={}, items={:?}) blocked={:.2} MB ({:?})",
                    c.id,
                    c.cleanable_bytes as f64 / (1024.0 * 1024.0),
                    c.file_count,
                    c.item_count,
                    c.blocked_bytes as f64 / (1024.0 * 1024.0),
                    c.blocked_reason
                );
            }
        }
    }
}
