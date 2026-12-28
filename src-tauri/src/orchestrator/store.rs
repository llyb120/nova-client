//! Versioned JSON persistence (`<config_dir>/session-delegates.json`), validation &
//! alias normalization, startup stale-activity recovery, and bounded history pruning.

use super::types::{
    DelegatePreset, DelegatePresetInput, DelegateStage, DelegateStageOwner, DelegateTarget,
    DelegateRunnerKind, DelegateTargetMode, DelegationActivity, DelegationStatus, SessionDelegateConfig,
    SessionDelegateConfigInput, SessionDelegatesFile,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

pub const SCHEMA_VERSION: u32 = 1;
pub const FILE_NAME: &str = "session-delegates.json";
pub const MAX_ACTIVITIES: usize = 100;
pub const MAX_TARGETS: usize = 12;
pub const MAX_STAGES: usize = 16;
pub const MAX_NAME_CHARS: usize = 100;
pub const MAX_ALIAS_CHARS: usize = 48;
pub const STALE_ACTIVITY_ERROR: &str = "应用重启导致委派中断";

pub fn load_file(path: &Path) -> Result<SessionDelegatesFile, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SessionDelegatesFile::default());
        }
        Err(error) => return Err(format!("无法读取会话指挥配置文件：{error}")),
    };
    let file: SessionDelegatesFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("会话指挥配置文件损坏，已保留原文件：{error}"))?;
    if file.version != SCHEMA_VERSION {
        return Err(format!(
            "会话指挥配置文件版本（{}）不受支持，未覆盖原文件",
            file.version
        ));
    }
    Ok(file)
}

pub fn save_file(path: &Path, file: &SessionDelegatesFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建会话指挥配置目录失败：{error}"))?;
    }
    let bytes = serde_json::to_vec_pretty(file)
        .map_err(|error| format!("序列化会话指挥配置失败：{error}"))?;
    crate::thread_storage::atomic_write(path, &bytes)
        .map_err(|error| format!("保存会话指挥配置失败：{error}"))
}

fn short_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &raw[..8])
}

fn short_model_slug(model: &str) -> &str {
    let base = model.trim().split("/variant/").next().unwrap_or(model.trim());
    base.rsplit('/').next().unwrap_or(base).trim()
}

/// Normalizes a raw string into a safe lowercase ASCII alias (`[a-z0-9._-]`).
pub fn slugify_alias(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if matches!(ch, '-' | '_' | '.') {
            if !out.is_empty() && !(ch == '-' && last_dash) {
                out.push(ch);
                last_dash = ch == '-';
            }
        } else if ch.is_whitespace() || matches!(ch, '/' | ':' | '\\') {
            if !out.is_empty() && !last_dash {
                out.push('-');
                last_dash = true;
            }
        }
        if out.len() >= MAX_ALIAS_CHARS {
            break;
        }
    }
    out.trim_matches(|c| matches!(c, '-' | '.' | '_')).to_string()
}

fn make_unique_alias(base: &str, used: &mut HashSet<String>) -> String {
    let seed = if base.is_empty() { "target" } else { base };
    if used.insert(seed.to_string()) {
        return seed.to_string();
    }
    for n in 2..=999usize {
        let suffix = format!("-{n}");
        let max_prefix = MAX_ALIAS_CHARS.saturating_sub(suffix.len());
        let prefix: String = seed.chars().take(max_prefix).collect();
        let candidate = format!("{}{}", prefix.trim_end_matches('-'), suffix);
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    let fallback = short_id("target");
    used.insert(fallback.clone());
    fallback
}

/// Validates and normalizes target list:
/// - Rejects self-targeting (`target_thread_id == commander_thread_id`) when `mode == existing_thread`
/// - Rejects empty `target_thread_id` when `mode == existing_thread` and `require_existing_thread_id` is true
/// - Normalizes / auto-generates unique lowercase aliases and returns a map of original lower alias/name -> normalized alias
pub fn validate_and_normalize_targets(
    targets: &mut [DelegateTarget],
    commander_thread_id: Option<&str>,
    require_existing_thread_id: bool,
) -> Result<HashMap<String, String>, String> {
    if targets.len() > MAX_TARGETS {
        return Err(format!("最多配置 {MAX_TARGETS} 个被指挥目标"));
    }
    if require_existing_thread_id && targets.iter().any(|t| t.runner == DelegateRunnerKind::AntigravityAcp) {
        return Err("旧 Antigravity ACP 委派配置已停用，请重新选择新 AGY provider 或终端 CLI".into());
    }

    super::advisors::normalize_targets(targets)?;
    let mut used_ids = HashSet::new();
    let mut used_aliases = HashSet::new();
    let mut alias_remap = HashMap::new();

    for (idx, target) in targets.iter_mut().enumerate() {
        target.id = target.id.trim().to_string();
        if target.id.is_empty() || !used_ids.insert(target.id.clone()) {
            target.id = short_id("target");
            used_ids.insert(target.id.clone());
        }

        let raw_alias = target.alias.trim().to_string();
        target.name = target.name.trim().to_string();
        target.model = target.model.trim().to_string();
        target.reasoning_effort = target.reasoning_effort.trim().to_string();
        target.agy_account_id = target.agy_account_id.trim().to_string();
        target.target_thread_id = target.target_thread_id.trim().to_string();
        target.role_note = target.role_note.replace("\r\n", "\n").trim().to_string();

        if target.mode == DelegateTargetMode::ExistingThread {
            if let Some(cmd_tid) = commander_thread_id.map(str::trim).filter(|s| !s.is_empty()) {
                if !target.target_thread_id.is_empty() && target.target_thread_id == cmd_tid {
                    return Err("不能将当前会话自身设为被指挥目标".into());
                }
            }
            if require_existing_thread_id && target.target_thread_id.is_empty() {
                return Err(format!("第 {} 个目标为「已有会话」模式，必须选择目标会话", idx + 1));
            }
        }

        let candidate_base = if !raw_alias.is_empty() {
            slugify_alias(&raw_alias)
        } else if !target.name.is_empty() {
            slugify_alias(&target.name)
        } else if target.mode == DelegateTargetMode::Model && !target.model.is_empty() {
            slugify_alias(short_model_slug(&target.model))
        } else if target.mode == DelegateTargetMode::ExistingThread {
            "session".to_string()
        } else {
            String::new()
        };

        let base = if candidate_base.is_empty() {
            format!("target-{}", idx + 1)
        } else {
            candidate_base
        };
        let normalized_alias = make_unique_alias(&base, &mut used_aliases);

        if !raw_alias.is_empty() {
            alias_remap
                .entry(raw_alias.to_ascii_lowercase())
                .or_insert_with(|| normalized_alias.clone());
        }
        if !target.name.is_empty() {
            alias_remap
                .entry(target.name.to_ascii_lowercase())
                .or_insert_with(|| normalized_alias.clone());
        }
        alias_remap.insert(normalized_alias.clone(), normalized_alias.clone());

        target.alias = normalized_alias;

        if target.name.is_empty() {
            target.name = if target.mode == DelegateTargetMode::Model && !target.model.is_empty() {
                short_model_slug(&target.model).to_string()
            } else {
                target.alias.clone()
            };
        }
        if target.name.chars().count() > MAX_NAME_CHARS {
            return Err(format!("目标名称最多 {MAX_NAME_CHARS} 字"));
        }
    }

    Ok(alias_remap)
}

pub fn validate_and_normalize_stages(
    stages: &mut [DelegateStage],
    targets: &[DelegateTarget],
    alias_remap: &HashMap<String, String>,
) -> Result<(), String> {
    if stages.len() > MAX_STAGES {
        return Err(format!("最多配置 {MAX_STAGES} 个参考阶段"));
    }

    let primary_alias = targets.first().map(|t| t.alias.as_str());
    let mut used_ids = HashSet::new();

    for (idx, stage) in stages.iter_mut().enumerate() {
        stage.id = stage.id.trim().to_string();
        if stage.id.is_empty() || !used_ids.insert(stage.id.clone()) {
            stage.id = short_id("stage");
            used_ids.insert(stage.id.clone());
        }
        stage.name = stage.name.trim().to_string();
        if stage.name.is_empty() {
            return Err(format!("第 {} 个阶段名称不能为空", idx + 1));
        }
        if stage.name.chars().count() > MAX_NAME_CHARS {
            return Err(format!("阶段「{}」名称最多 {MAX_NAME_CHARS} 字", stage.name));
        }
        stage.note = stage.note.replace("\r\n", "\n").trim().to_string();
        stage.target_alias = stage.target_alias.trim().to_string();

        match stage.owner {
            DelegateStageOwner::SelfSession => {
                stage.target_alias.clear();
            }
            DelegateStageOwner::Target => {
                if !stage.target_alias.is_empty() {
                    let lower = stage.target_alias.to_ascii_lowercase();
                    if let Some(mapped) = alias_remap.get(&lower) {
                        stage.target_alias = mapped.clone();
                    } else {
                        let slug = slugify_alias(&stage.target_alias);
                        if let Some(mapped) = alias_remap.get(&slug) {
                            stage.target_alias = mapped.clone();
                        } else if !slug.is_empty() {
                            stage.target_alias = slug;
                        }
                    }
                } else if let Some(primary) = primary_alias {
                    stage.target_alias = primary.to_string();
                }
            }
        }
    }

    Ok(())
}

pub fn set_session_config_in_file(
    file: &mut SessionDelegatesFile,
    mut input: SessionDelegateConfigInput,
    now_ms: i64,
) -> Result<SessionDelegateConfig, String> {
    input.thread_id = input.thread_id.trim().to_string();
    if input.thread_id.is_empty() {
        return Err("会话 ID 不能为空".into());
    }

    let alias_remap = validate_and_normalize_targets(
        &mut input.targets,
        Some(&input.thread_id),
        input.enabled,
    )?;
    validate_and_normalize_stages(&mut input.stages, &input.targets, &alias_remap)?;

    let prev_revision = file
        .sessions
        .get(&input.thread_id)
        .map(|cfg| cfg.revision)
        .unwrap_or(0);
    let next = SessionDelegateConfig {
        thread_id: input.thread_id.clone(),
        enabled: input.enabled,
        targets: input.targets,
        stages: input.stages,
        revision: prev_revision.saturating_add(1),
        updated_at: now_ms,
    };
    file.sessions.insert(input.thread_id, next.clone());
    Ok(next)
}

pub fn clear_session_config_in_file(file: &mut SessionDelegatesFile, thread_id: &str) {
    let tid = thread_id.trim();
    if !tid.is_empty() {
        file.sessions.remove(tid);
        reset_sticky_threads_in_file(file, tid, None);
    }
}

/// Builds the persisted `sticky_threads` map key: `"<commander_thread_id>::<alias_or_model>"`.
pub fn sticky_thread_key(commander_thread_id: &str, alias_or_model: &str) -> String {
    format!(
        "{}::{}",
        commander_thread_id.trim(),
        alias_or_model.trim().to_ascii_lowercase()
    )
}

pub fn get_sticky_thread_in_file(
    file: &SessionDelegatesFile,
    commander_thread_id: &str,
    alias_or_model: &str,
) -> Option<String> {
    let cmd = commander_thread_id.trim();
    let key_part = alias_or_model.trim();
    if cmd.is_empty() || key_part.is_empty() {
        return None;
    }
    file.sticky_threads
        .get(&sticky_thread_key(cmd, key_part))
        .cloned()
}

pub fn set_sticky_thread_in_file(
    file: &mut SessionDelegatesFile,
    commander_thread_id: &str,
    alias_or_model: &str,
    driven_thread_id: &str,
) {
    let cmd = commander_thread_id.trim();
    let key_part = alias_or_model.trim();
    let driven = driven_thread_id.trim();
    if cmd.is_empty() || key_part.is_empty() || driven.is_empty() {
        return;
    }
    file.sticky_threads
        .insert(sticky_thread_key(cmd, key_part), driven.to_string());
}

/// Clears sticky thread mapping(s) for `commander_thread_id`:
/// - When `target_alias` is `Some(alias)` (non-empty): removes only that target's sticky thread.
/// - When `target_alias` is `None` (or empty): removes all sticky threads owned by `commander_thread_id`.
pub fn reset_sticky_threads_in_file(
    file: &mut SessionDelegatesFile,
    commander_thread_id: &str,
    target_alias: Option<&str>,
) -> usize {
    let cmd = commander_thread_id.trim();
    if cmd.is_empty() {
        return 0;
    }
    let before = file.sticky_threads.len();
    if let Some(alias) = target_alias.map(str::trim).filter(|s| !s.is_empty()) {
        let key = file
            .sessions
            .get(cmd)
            .and_then(|cfg| cfg.targets.iter().find(|t| t.alias.eq_ignore_ascii_case(alias)))
            .map(DelegateTarget::session_key)
            .unwrap_or_else(|| alias.to_string());
        file.sticky_threads.remove(&sticky_thread_key(cmd, &key));
    } else {
        let prefix = format!("{cmd}::");
        file.sticky_threads.retain(|k, _| !k.starts_with(&prefix));
    }
    before.saturating_sub(file.sticky_threads.len())
}

/// Removes any sticky entries pointing to a closed/forgotten driven thread.
pub fn remove_sticky_for_driven_thread_in_file(
    file: &mut SessionDelegatesFile,
    driven_thread_id: &str,
) -> usize {
    let tid = driven_thread_id.trim();
    if tid.is_empty() {
        return 0;
    }
    let before = file.sticky_threads.len();
    file.sticky_threads.retain(|_, v| v != tid);
    before.saturating_sub(file.sticky_threads.len())
}

/// Drops sticky entries for targets in `config` that were explicitly switched away from
/// `mode == Model && reuse_session == true` (while preserving other targets and standalone keys).
pub fn prune_sticky_for_session_config_in_file(
    file: &mut SessionDelegatesFile,
    config: &SessionDelegateConfig,
) {
    let cmd = config.thread_id.trim();
    if cmd.is_empty() {
        return;
    }
    for target in &config.targets {
        if target.mode != DelegateTargetMode::Model || !target.reuse_session {
            file.sticky_threads
                .remove(&sticky_thread_key(cmd, &target.alias));
        }
    }
}

/// Collects all persisted `alias_or_model -> driven_thread_id` entries belonging to `commander_thread_id`.
pub fn list_sticky_threads_for_commander(
    file: &SessionDelegatesFile,
    commander_thread_id: &str,
) -> HashMap<String, String> {
    let cmd = commander_thread_id.trim();
    if cmd.is_empty() {
        return HashMap::new();
    }
    let prefix = format!("{cmd}::");
    file.sticky_threads
        .iter()
        .filter_map(|(k, v)| {
            k.strip_prefix(&prefix)
                .map(|alias_key| (alias_key.to_string(), v.clone()))
        })
        .collect()
}

pub fn save_preset_in_file(
    file: &mut SessionDelegatesFile,
    mut input: DelegatePresetInput,
    now_ms: i64,
) -> Result<DelegatePreset, String> {
    input.id = input
        .id
        .take()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    input.name = input.name.trim().to_string();
    if input.name.is_empty() {
        return Err("预设名称不能为空".into());
    }
    if input.name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("预设名称最多 {MAX_NAME_CHARS} 字"));
    }
    input.description = input.description.trim().to_string();

    let alias_remap = validate_and_normalize_targets(&mut input.targets, None, true)?;
    validate_and_normalize_stages(&mut input.stages, &input.targets, &alias_remap)?;

    if let Some(existing_id) = input.id.as_deref() {
        if let Some(existing) = file.presets.iter_mut().find(|p| p.id == existing_id) {
            existing.name = input.name;
            existing.description = input.description;
            existing.targets = input.targets;
            existing.stages = input.stages;
            existing.updated_at = now_ms;
            return Ok(existing.clone());
        }
    }

    let id = input.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let preset = DelegatePreset {
        id,
        name: input.name,
        description: input.description,
        targets: input.targets,
        stages: input.stages,
        created_at: now_ms,
        updated_at: now_ms,
    };
    file.presets.insert(0, preset.clone());
    Ok(preset)
}

pub fn delete_preset_in_file(file: &mut SessionDelegatesFile, preset_id: &str) -> Result<(), String> {
    let idx = file
        .presets
        .iter()
        .position(|p| p.id == preset_id)
        .ok_or_else(|| "预设不存在".to_string())?;
    file.presets.remove(idx);
    Ok(())
}

/// Inserts or updates an activity record and enforces `MAX_ACTIVITIES` cap on non-running
/// entries while keeping newest entries first and never pruning active (`running`) activities.
pub fn upsert_and_prune_activity(file: &mut SessionDelegatesFile, activity: DelegationActivity) {
    if let Some(existing) = file.activities.iter_mut().find(|a| a.id == activity.id) {
        *existing = activity;
    } else {
        file.activities.insert(0, activity);
    }
    prune_activities(&mut file.activities);
}

pub fn prune_activities(activities: &mut Vec<DelegationActivity>) {
    activities.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.started_at.cmp(&a.started_at))
    });
    let mut kept = Vec::with_capacity(activities.len().min(MAX_ACTIVITIES + 8));
    let mut inactive_count = 0usize;
    for act in activities.drain(..) {
        if act.status.is_active() {
            kept.push(act);
            continue;
        }
        if inactive_count >= MAX_ACTIVITIES {
            continue;
        }
        inactive_count += 1;
        kept.push(act);
    }
    *activities = kept;
}

/// Marks any activities stuck in `Running` from a previous app session as `Failed`.
pub fn recover_stale_activities(
    file: &mut SessionDelegatesFile,
    now_ms: i64,
) -> Vec<DelegationActivity> {
    let mut recovered = Vec::new();
    for act in &mut file.activities {
        if !act.status.is_active() {
            continue;
        }
        act.status = DelegationStatus::Failed;
        act.error = Some(STALE_ACTIVITY_ERROR.to_string());
        act.updated_at = now_ms;
        act.finished_at = Some(now_ms);
        recovered.push(act.clone());
    }
    recovered
}
