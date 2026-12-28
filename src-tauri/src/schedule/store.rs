//! Versioned JSON persistence (`<config_dir>/schedules.json`), validation,
//! crash recovery for stale runs, and history pruning.

use super::{
    cron, ConcurrencyPolicy, ScheduleRule, ScheduleRunRecord, ScheduleRunStatus,
    ScheduleTaskInput, ScheduledTask,
};
use crate::threads::AgentKind;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_PROMPT_CHARS: usize = 32_000;
pub const MAX_GLOBAL_RUNS: usize = 200;
pub const MAX_RUNS_PER_TASK: usize = 50;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleFile {
    pub version: u32,
    #[serde(default)]
    pub tasks: Vec<ScheduledTask>,
    #[serde(default)]
    pub runs: Vec<ScheduleRunRecord>,
}

impl Default for ScheduleFile {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            tasks: Vec::new(),
            runs: Vec::new(),
        }
    }
}

pub fn load_file(path: &Path) -> Result<ScheduleFile, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ScheduleFile::default());
        }
        Err(error) => return Err(format!("无法读取日程配置文件：{error}")),
    };
    let mut file: ScheduleFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("日程配置文件损坏，已保留原文件：{error}"))?;
    if file.version != SCHEMA_VERSION {
        return Err(format!(
            "日程配置文件版本（{}）不受支持，未覆盖原文件",
            file.version
        ));
    }
    for task in &mut file.tasks {
        task.session.auto_mode = false;
        task.session.mode = "build".into();
    }
    Ok(file)
}

pub fn save_file(path: &Path, file: &ScheduleFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建日程目录失败：{error}"))?;
    }
    let bytes =
        serde_json::to_vec_pretty(file).map_err(|error| format!("序列化日程配置失败：{error}"))?;
    crate::thread_storage::atomic_write(path, &bytes)
        .map_err(|error| format!("保存日程配置失败：{error}"))
}

pub fn validate_and_normalize_input(
    mut input: ScheduleTaskInput,
) -> Result<ScheduleTaskInput, String> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() {
        return Err("任务名称不能为空".into());
    }
    if input.name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("任务名称最多 {MAX_NAME_CHARS} 字"));
    }

    input.cwd = input.cwd.trim().to_string();
    if input.cwd.is_empty() {
        return Err("请选择目标工作目录".into());
    }

    input.prompt = input.prompt.trim().to_string();
    if input.prompt.is_empty() {
        return Err("提示词内容不能为空".into());
    }
    if input.prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!("提示词内容最多 {MAX_PROMPT_CHARS} 字"));
    }

    // Normalize session configuration: scheduled sessions always execute directly
    // with the selected model in `build` mode (never `plan` or auto-scene routing).
    input.session.auto_mode = false;
    let raw_agent = input.session.agent_kind.trim().to_ascii_lowercase();
    let agent = if raw_agent.is_empty() {
        AgentKind::Lyra
    } else {
        AgentKind::from_str(&raw_agent)
            .filter(AgentKind::is_supported)
            .ok_or_else(|| format!("不支持的后端「{}」，请选择 Lyra", input.session.agent_kind))?
    };
    input.session.agent_kind = agent.as_str().to_string();
    input.session.mode = "build".into();

    input.session.model = input
        .session
        .model
        .take()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    input.session.reasoning_effort = input
        .session
        .reasoning_effort
        .take()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    input.session.worktree_base = input
        .session
        .worktree_base
        .take()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Normalize rule details before validation.
    match &mut input.schedule {
        ScheduleRule::Cron { expression } => {
            *expression = expression.trim().to_string();
        }
        ScheduleRule::Weekly { days_of_week, .. } => {
            days_of_week.sort_unstable();
            days_of_week.dedup();
        }
        _ => {}
    }

    cron::validate_rule(&input.schedule)?;
    Ok(input)
}

pub fn create_task_in_file(
    file: &mut ScheduleFile,
    input: ScheduleTaskInput,
    now_ms: i64,
) -> Result<ScheduledTask, String> {
    let input = validate_and_normalize_input(input)?;
    let next_run_at = if input.enabled {
        let next = cron::next_run_after(&input.schedule, now_ms, now_ms);
        if next.is_none() && matches!(input.schedule, ScheduleRule::Once { .. }) {
            return Err("单次执行时间必须晚于当前时间".into());
        }
        next
    } else {
        None
    };

    let task = ScheduledTask {
        id: uuid::Uuid::new_v4().to_string(),
        name: input.name,
        color: input.color,
        enabled: input.enabled,
        cwd: input.cwd,
        prompt: input.prompt,
        schedule: input.schedule,
        session: input.session,
        misfire_policy: input.misfire_policy.unwrap_or_default(),
        concurrency_policy: input.concurrency_policy,
        bot_id: input.bot_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        notify_policy: input.notify_policy,
        draft_only: input.draft_only,
        created_at: now_ms,
        updated_at: now_ms,
        next_run_at,
        last_run_at: None,
        last_run_status: None,
        last_thread_id: None,
        dir_valid: false,
    };

    file.tasks.push(task.clone());
    Ok(task.with_live_dir_valid())
}

pub fn update_task_in_file(
    file: &mut ScheduleFile,
    id: &str,
    input: ScheduleTaskInput,
    now_ms: i64,
) -> Result<ScheduledTask, String> {
    let input = validate_and_normalize_input(input)?;
    let task = file
        .tasks
        .iter_mut()
        .find(|t| t.id == id)
        .ok_or_else(|| "定时任务不存在".to_string())?;

    let next_run_at = if input.enabled && task.enabled && input.schedule == task.schedule && task.next_run_at.is_some() {
        // Keep a pending slot for the scheduler, even if it became due during editing.
        task.next_run_at
    } else if input.enabled {
        let next = cron::next_run_after(&input.schedule, now_ms, task.created_at);
        if next.is_none() && matches!(input.schedule, ScheduleRule::Once { .. }) {
            return Err("单次执行时间必须晚于当前时间".into());
        }
        next
    } else {
        None
    };

    task.name = input.name;
    task.color = input.color;
    task.enabled = input.enabled;
    task.cwd = input.cwd;
    task.prompt = input.prompt;
    task.schedule = input.schedule;
    task.session = input.session;
    if let Some(policy) = input.misfire_policy {
        task.misfire_policy = policy;
    }
    task.concurrency_policy = input.concurrency_policy;
    task.bot_id = input.bot_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    task.notify_policy = input.notify_policy;
    task.draft_only = input.draft_only;
    task.updated_at = now_ms;
    task.next_run_at = next_run_at;

    Ok(task.clone().with_live_dir_valid())
}

pub fn toggle_task_in_file(
    file: &mut ScheduleFile,
    id: &str,
    enabled: bool,
    now_ms: i64,
) -> Result<ScheduledTask, String> {
    let task = file
        .tasks
        .iter_mut()
        .find(|t| t.id == id)
        .ok_or_else(|| "定时任务不存在".to_string())?;

    if enabled {
        let next = cron::next_run_after(&task.schedule, now_ms, task.created_at);
        if next.is_none() && matches!(task.schedule, ScheduleRule::Once { .. }) {
            return Err("该单次任务时间已过，请先编辑修改执行时间再启用".into());
        }
        task.enabled = true;
        task.next_run_at = next;
    } else {
        task.enabled = false;
        task.next_run_at = None;
    }
    task.updated_at = now_ms;

    Ok(task.clone().with_live_dir_valid())
}

pub fn delete_task_in_file(file: &mut ScheduleFile, id: &str) -> Result<(), String> {
    let idx = file
        .tasks
        .iter()
        .position(|t| t.id == id)
        .ok_or_else(|| "定时任务不存在".to_string())?;
    file.tasks.remove(idx);
    Ok(())
}

/// Marks any runs stuck in `Launching` or `Running` from a prior app session as `Failed`.
pub fn recover_stale_runs(file: &mut ScheduleFile, now_ms: i64) -> Vec<ScheduleRunRecord> {
    let mut recovered = Vec::new();
    for run in &mut file.runs {
        if run.status.is_active() {
            run.status = ScheduleRunStatus::Failed;
            run.finished_at = Some(now_ms);
            run.error = Some("应用重启，上次执行已中断".into());
            recovered.push(run.clone());
        }
    }
    for task in &mut file.tasks {
        if task.last_run_status.is_some_and(ScheduleRunStatus::is_active) {
            task.last_run_status = Some(ScheduleRunStatus::Failed);
        }
    }
    recovered
}

/// Inserts or updates a run record and enforces per-task (50) and global (200) retention caps,
/// keeping newest runs first and never dropping active (`Launching`/`Running`) records.
pub fn upsert_and_prune_run(file: &mut ScheduleFile, record: ScheduleRunRecord) {
    if let Some(existing) = file.runs.iter_mut().find(|r| r.id == record.id) {
        *existing = record;
    } else {
        file.runs.insert(0, record);
    }
    prune_runs(&mut file.runs);
}

pub fn prune_runs(runs: &mut Vec<ScheduleRunRecord>) {
    runs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    let mut per_task: HashMap<String, usize> = HashMap::new();
    let mut kept = Vec::with_capacity(runs.len().min(MAX_GLOBAL_RUNS));
    let mut inactive_total = 0usize;

    for run in runs.drain(..) {
        if run.status.is_active() {
            kept.push(run);
            continue;
        }
        let task_count = per_task.entry(run.task_id.clone()).or_insert(0);
        if *task_count >= MAX_RUNS_PER_TASK || kept.len() >= MAX_GLOBAL_RUNS && inactive_total >= MAX_GLOBAL_RUNS {
            continue;
        }
        if kept.len() >= MAX_GLOBAL_RUNS {
            continue;
        }
        *task_count += 1;
        inactive_total += 1;
        kept.push(run);
    }

    *runs = kept;
}

pub fn has_active_run(file: &ScheduleFile, task_id: &str) -> bool {
    file.runs
        .iter()
        .any(|r| r.task_id == task_id && r.status.is_active())
}

pub fn should_skip_concurrent(file: &ScheduleFile, task: &ScheduledTask) -> bool {
    task.concurrency_policy == ConcurrencyPolicy::Skip && has_active_run(file, &task.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{
        MisfirePolicy, ScheduleColor, ScheduleRunTrigger, ScheduleSessionConfig,
    };

    fn sample_input(cwd: &str, rule: ScheduleRule) -> ScheduleTaskInput {
        ScheduleTaskInput {
            name: "每日代码巡检".into(),
            color: ScheduleColor::Green,
            enabled: true,
            cwd: cwd.into(),
            prompt: "检查未提交变更并运行单元测试".into(),
            schedule: rule,
            session: ScheduleSessionConfig::default(),
            misfire_policy: Some(MisfirePolicy::Skip),
            concurrency_policy: ConcurrencyPolicy::Skip,
            bot_id: None,
            notify_policy: crate::schedule::ScheduleNotifyPolicy::Always,
            draft_only: false,
        }
    }

    #[test]
    fn edit_without_policy_keeps_catch_up_and_pending_slot() {
        let mut file = ScheduleFile::default();
        let due = 1_765_000_000_000i64;
        let mut input = sample_input(".", ScheduleRule::Once { run_at: due });
        input.misfire_policy = Some(MisfirePolicy::CatchUpOnce);
        let task = create_task_in_file(&mut file, input.clone(), due - 1).unwrap();
        let mut payload = serde_json::to_value(input).unwrap();
        payload.as_object_mut().unwrap().remove("misfirePolicy");
        let now = due + 90_000;
        update_task_in_file(&mut file, &task.id, serde_json::from_value(payload).unwrap(), now).unwrap();
        let (triggers, skipped, _) = super::super::runner::plan_due_and_misfires(&mut file, now);
        assert!(skipped.is_empty());
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].scheduled_for, due);
        assert_eq!(triggers[0].trigger, ScheduleRunTrigger::CatchUp);
    }

    #[test]
    fn persistence_roundtrip_and_atomic_write() {
        let dir = std::env::temp_dir().join(format!("nova-sched-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("schedules.json");

        // Missing file loads default cleanly.
        let mut file = load_file(&path).unwrap();
        assert_eq!(file.version, SCHEMA_VERSION);
        assert!(file.tasks.is_empty());

        let now = 1_765_000_000_000i64;
        let created = create_task_in_file(
            &mut file,
            sample_input(
                &dir.to_string_lossy(),
                ScheduleRule::Daily {
                    hour: 9,
                    minute: 30,
                    weekdays_only: false,
                },
            ),
            now,
        )
        .unwrap();
        assert!(created.next_run_at.is_some());

        save_file(&path, &file).unwrap();
        let reloaded = load_file(&path).unwrap();
        assert_eq!(reloaded.tasks.len(), 1);
        assert_eq!(reloaded.tasks[0].id, created.id);
        assert_eq!(reloaded.tasks[0].name, "每日代码巡检");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_run_recovery_marks_launching_and_running_as_failed() {
        let mut file = ScheduleFile::default();
        let now = 1_765_000_000_000i64;
        let task = create_task_in_file(
            &mut file,
            sample_input(
                ".",
                ScheduleRule::Interval {
                    every_minutes: 30,
                    anchor_at: None,
                },
            ),
            now,
        )
        .unwrap();
        file.tasks[0].last_run_status = Some(ScheduleRunStatus::Running);

        file.runs.push(ScheduleRunRecord {
            id: "r-running".into(),
            task_id: task.id.clone(),
            task_name: task.name.clone(),
            scheduled_for: now - 10_000,
            started_at: now - 10_000,
            finished_at: None,
            trigger: ScheduleRunTrigger::Scheduled,
            status: ScheduleRunStatus::Running,
            thread_id: Some("thr-1".into()),
            error: None,
            skip_reason: None,
        });
        file.runs.push(ScheduleRunRecord {
            id: "r-launching".into(),
            task_id: task.id.clone(),
            task_name: task.name.clone(),
            scheduled_for: now - 5_000,
            started_at: now - 5_000,
            finished_at: None,
            trigger: ScheduleRunTrigger::Manual,
            status: ScheduleRunStatus::Launching,
            thread_id: None,
            error: None,
            skip_reason: None,
        });
        file.runs.push(ScheduleRunRecord {
            id: "r-done".into(),
            task_id: task.id.clone(),
            task_name: task.name.clone(),
            scheduled_for: now - 60_000,
            started_at: now - 60_000,
            finished_at: Some(now - 50_000),
            trigger: ScheduleRunTrigger::Scheduled,
            status: ScheduleRunStatus::Succeeded,
            thread_id: Some("thr-0".into()),
            error: None,
            skip_reason: None,
        });

        let recovered = recover_stale_runs(&mut file, now);
        assert_eq!(recovered.len(), 2);
        assert_eq!(file.runs[0].status, ScheduleRunStatus::Failed);
        assert_eq!(file.runs[0].finished_at, Some(now));
        assert!(file.runs[0].error.as_deref().unwrap().contains("应用重启"));
        assert_eq!(file.runs[1].status, ScheduleRunStatus::Failed);
        assert_eq!(file.runs[2].status, ScheduleRunStatus::Succeeded);
        assert_eq!(file.tasks[0].last_run_status, Some(ScheduleRunStatus::Failed));
    }

    #[test]
    fn pruning_enforces_per_task_and_global_limits_while_keeping_active_runs() {
        let mut runs = Vec::new();
        for i in 0..80i64 {
            runs.push(ScheduleRunRecord {
                id: format!("t1-{i}"),
                task_id: "t1".into(),
                task_name: "T1".into(),
                scheduled_for: i * 1000,
                started_at: i * 1000,
                finished_at: Some(i * 1000 + 500),
                trigger: ScheduleRunTrigger::Scheduled,
                status: ScheduleRunStatus::Succeeded,
                thread_id: None,
                error: None,
                skip_reason: None,
            });
        }
        for t in 2..=7 {
            for i in 0..45i64 {
                runs.push(ScheduleRunRecord {
                    id: format!("t{t}-{i}"),
                    task_id: format!("t{t}"),
                    task_name: format!("T{t}"),
                    scheduled_for: i * 1000 + t as i64,
                    started_at: i * 1000 + t as i64,
                    finished_at: Some(i * 1000 + 500),
                    trigger: ScheduleRunTrigger::Scheduled,
                    status: ScheduleRunStatus::Succeeded,
                    thread_id: None,
                    error: None,
                    skip_reason: None,
                });
            }
        }
        // Add an older active run that must not be pruned.
        runs.push(ScheduleRunRecord {
            id: "active-old".into(),
            task_id: "t1".into(),
            task_name: "T1".into(),
            scheduled_for: 1,
            started_at: 1,
            finished_at: None,
            trigger: ScheduleRunTrigger::Scheduled,
            status: ScheduleRunStatus::Running,
            thread_id: Some("thr-active".into()),
            error: None,
            skip_reason: None,
        });

        prune_runs(&mut runs);
        let t1_inactive = runs
            .iter()
            .filter(|r| r.task_id == "t1" && !r.status.is_active())
            .count();
        assert!(t1_inactive <= MAX_RUNS_PER_TASK);
        assert!(runs.len() <= MAX_GLOBAL_RUNS + 1);
        assert!(runs.iter().any(|r| r.id == "active-old"));
    }

    #[test]
    fn validation_rejects_past_enabled_once_task_and_bad_inputs() {
        let now = 1_765_000_000_000i64;
        let mut file = ScheduleFile::default();
        assert!(create_task_in_file(
            &mut file,
            sample_input(".", ScheduleRule::Once { run_at: now - 1000 }),
            now
        )
        .is_err());

        // Paused past once-task is allowed, toggling it on without updating time fails.
        let mut paused = sample_input(".", ScheduleRule::Once { run_at: now - 1000 });
        paused.enabled = false;
        let task = create_task_in_file(&mut file, paused, now).unwrap();
        assert!(toggle_task_in_file(&mut file, &task.id, true, now).is_err());
    }

    #[test]
    fn agy_legacy_retirement_schedule_normalization_preserves_old_selection() {
        let now = 1_765_000_000_000i64;
        let mut input = sample_input(
            ".",
            ScheduleRule::Daily {
                hour: 9,
                minute: 0,
                weekdays_only: false,
            },
        );
        input.session.auto_mode = true;
        input.session.mode = "plan".into();
        input.session.agent_kind = "antigravity".into();
        input.session.model = Some("  gemini-2.5-pro  ".into());
        input.session.reasoning_effort = Some(" high ".into());

        assert!(validate_and_normalize_input(input.clone()).unwrap_err().contains("不支持的后端"));
        input.session.agent_kind = "lyra".into();
        let normalized = validate_and_normalize_input(input.clone()).unwrap();
        assert!(!normalized.session.auto_mode);
        assert_eq!(normalized.session.mode, "build");
        assert_eq!(normalized.session.agent_kind, "lyra");
        assert_eq!(normalized.session.model.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(normalized.session.reasoning_effort.as_deref(), Some("high"));

        // Verify legacy persisted JSON containing `autoMode: true` and `mode: "plan"`
        // still deserializes cleanly and coerces on load.
        let dir = std::env::temp_dir().join(format!("nova-sched-legacy-{}", uuid::Uuid::new_v4()));
        let path = dir.join("schedules.json");
        let mut file = ScheduleFile::default();
        let mut task = create_task_in_file(&mut file, input, now).unwrap();
        task.session.auto_mode = true;
        task.session.mode = "plan".into();
        task.session.agent_kind = "antigravity".into(); // persisted old task; not a valid new input
        file.tasks[0] = task;
        save_file(&path, &file).unwrap();

        let reloaded = load_file(&path).unwrap();
        assert!(!reloaded.tasks[0].session.auto_mode);
        assert_eq!(reloaded.tasks[0].session.mode, "build");
        assert_eq!(reloaded.tasks[0].session.agent_kind, "antigravity");
        let _ = fs::remove_dir_all(&dir);
    }
}
