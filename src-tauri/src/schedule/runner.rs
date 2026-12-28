//! Background scheduler runtime, misfire/concurrency planner, worktree-safe session
//! launcher, and `acp::EV_TURN` completion tracker.

use super::{
    cron,
    store::{
        self, create_task_in_file, delete_task_in_file, load_file, recover_stale_runs, save_file,
        should_skip_concurrent, toggle_task_in_file, update_task_in_file, upsert_and_prune_run,
        ScheduleFile,
    },
    MisfirePolicy, ScheduleOccurrence, ScheduleRule, ScheduleRunRecord, ScheduleRunStatus,
    ScheduleRunTrigger, ScheduleTaskInput, ScheduledTask, EV_SCHEDULE_CHANGED,
    EV_SCHEDULE_RUN_UPDATED,
};
use crate::settings::Scene;
use crate::threads::{now_ms, AgentKind, Item};
use crate::AppState;
use chrono::{Local, LocalResult, TimeZone};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, EventId, Listener, Manager};
use tokio::sync::{mpsc, Notify, Semaphore};

/// Grace period for normal on-time firing before a due trigger is treated as a misfire.
pub const MISFIRE_GRACE_MS: i64 = 60_000;
/// Maximum age of a missed trigger eligible for `catch_up_once`.
pub const CATCH_UP_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// Maximum sleep interval in the scheduler loop so OS sleep/wake & clock jumps are caught promptly.
const MAX_TICK_SLEEP_MS: u64 = 15_000;
const MIN_TICK_SLEEP_MS: u64 = 200;
/// Timeout waiting for asynchronous `git worktree add` to complete before aborting launch.
const WORKTREE_READY_TIMEOUT_SECS: u64 = 120;
/// Maximum number of scheduled tasks launching concurrently at the same tick.
const MAX_CONCURRENT_LAUNCHES: usize = 5;
/// Threshold after which a tracked running thread that is no longer running and lacks a Turn
/// item is considered orphaned/stalled.
const STALLED_RUN_MS: i64 = 60_000;

struct ActiveRunTrack {
    run_id: String,
    task_id: String,
    task_name: String,
    started_at: i64,
}

pub struct ScheduleRuntime {
    path: PathBuf,
    data: Mutex<ScheduleFile>,
    wake: Notify,
    active_threads: Mutex<HashMap<String, ActiveRunTrack>>,
    launch_permits: Arc<Semaphore>,
}

impl ScheduleRuntime {
    fn update<T>(
        &self,
        change: impl FnOnce(&mut ScheduleFile) -> Result<T, String>,
    ) -> Result<T, String> {
        self.update_if_dirty(|file| change(file).map(|out| (out, true)))
    }

    fn update_if_dirty<T>(
        &self,
        change: impl FnOnce(&mut ScheduleFile) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        let mut guard = self.data.lock().map_err(|e| e.to_string())?;
        let mut next = guard.clone();
        let (output, dirty) = change(&mut next)?;
        if dirty {
            save_file(&self.path, &next)?;
            *guard = next;
        }
        Ok(output)
    }

    fn read<T>(&self, reader: impl FnOnce(&ScheduleFile) -> T) -> Result<T, String> {
        let guard = self.data.lock().map_err(|e| e.to_string())?;
        Ok(reader(&guard))
    }
}

fn emit_changed(app: &AppHandle) {
    let _ = app.emit(EV_SCHEDULE_CHANGED, json!({}));
}

fn emit_run_updated(app: &AppHandle, record: &ScheduleRunRecord) {
    let _ = app.emit(EV_SCHEDULE_RUN_UPDATED, record);
}

fn runtime(app: &AppHandle) -> Result<Arc<ScheduleRuntime>, String> {
    static INIT: Mutex<()> = Mutex::new(());
    let _init = INIT.lock().map_err(|e| e.to_string())?;
    if let Some(rt) = app.try_state::<Arc<ScheduleRuntime>>() {
        return Ok(rt.inner().clone());
    }

    let path = app.state::<AppState>().config_dir.join("schedules.json");
    let mut file = load_file(&path)?;
    let now = now_ms();
    let recovered = recover_stale_runs(&mut file, now);
    if !recovered.is_empty() {
        save_file(&path, &file)?;
    }

    let rt = Arc::new(ScheduleRuntime {
        path,
        data: Mutex::new(file),
        wake: Notify::new(),
        active_threads: Mutex::new(HashMap::new()),
        launch_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_LAUNCHES)),
    });
    app.manage(rt.clone());

    register_turn_listener(app, rt.clone());
    let (bg_app, bg_rt) = (app.clone(), rt.clone());
    tauri::async_runtime::spawn(async move {
        scheduler_loop(bg_app, bg_rt).await;
    });

    Ok(rt)
}

pub fn start(app: &AppHandle) -> Result<(), String> {
    runtime(app).map(|_| ())
}

// ---------- Command Handlers ----------

pub fn list_tasks(app: &AppHandle) -> Result<Vec<ScheduledTask>, String> {
    let rt = runtime(app)?;
    rt.read(|file| {
        file.tasks
            .iter()
            .cloned()
            .map(ScheduledTask::with_live_dir_valid)
            .collect()
    })
}

pub fn create_task(app: &AppHandle, input: ScheduleTaskInput) -> Result<ScheduledTask, String> {
    let rt = runtime(app)?;
    let task = rt.update(|file| create_task_in_file(file, input, now_ms()))?;
    emit_changed(app);
    rt.wake.notify_one();
    Ok(task)
}

pub fn update_task(
    app: &AppHandle,
    id: &str,
    input: ScheduleTaskInput,
) -> Result<ScheduledTask, String> {
    let rt = runtime(app)?;
    let task = rt.update(|file| update_task_in_file(file, id, input, now_ms()))?;
    emit_changed(app);
    rt.wake.notify_one();
    Ok(task)
}

pub fn delete_task(app: &AppHandle, id: &str) -> Result<(), String> {
    let rt = runtime(app)?;
    rt.update(|file| delete_task_in_file(file, id))?;
    emit_changed(app);
    rt.wake.notify_one();
    Ok(())
}

pub fn toggle_task(app: &AppHandle, id: &str, enabled: bool) -> Result<ScheduledTask, String> {
    let rt = runtime(app)?;
    let task = rt.update(|file| toggle_task_in_file(file, id, enabled, now_ms()))?;
    emit_changed(app);
    rt.wake.notify_one();
    Ok(task)
}

pub fn list_runs(
    app: &AppHandle,
    task_id: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<ScheduleRunRecord>, String> {
    let rt = runtime(app)?;
    let max = limit.unwrap_or(100).clamp(1, store::MAX_GLOBAL_RUNS);
    rt.read(|file| {
        file.runs
            .iter()
            .filter(|r| task_id.is_none_or(|id| r.task_id == id))
            .take(max)
            .cloned()
            .collect()
    })
}

pub fn occurrences(
    app: &AppHandle,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<ScheduleOccurrence>, String> {
    let rt = runtime(app)?;
    rt.read(|file| cron::occurrences_in_range(&file.tasks, &file.runs, from_ms, to_ms))
}

pub async fn run_now(app: &AppHandle, id: &str) -> Result<ScheduleRunRecord, String> {
    let rt = runtime(app)?;
    let now = now_ms();
    let (task, record, should_launch) =
        rt.update(|file| begin_run_in_file(file, id, now, ScheduleRunTrigger::Manual, now))?;

    emit_run_updated(app, &record);
    emit_changed(app);

    if !should_launch {
        return Ok(record);
    }

    if task.session.worktree {
        // Worktree creation can be slow on large git repos; launch in background and return
        // `Launching` immediately while pushing `Running` / `Failed` via `EV_SCHEDULE_RUN_UPDATED`.
        let (app2, rt2, task2, rec2) = (app.clone(), rt.clone(), task, record.clone());
        tauri::async_runtime::spawn(async move {
            let _permit = rt2.launch_permits.clone().acquire_owned().await.ok();
            let _ = execute_launch(&app2, &rt2, task2, rec2).await;
        });
        return Ok(record);
    }

    let _permit = rt.launch_permits.clone().acquire_owned().await.ok();
    Ok(execute_launch(app, &rt, task, record).await)
}

// ---------- Pure Planning Logic (Deterministic & Unit-Testable) ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedTrigger {
    pub task_id: String,
    pub scheduled_for: i64,
    pub trigger: ScheduleRunTrigger,
}

/// Scans enabled tasks against `now_ms`, applying misfire rules (`> 60s` overdue) or due
/// triggers (`<= 60s` overdue), advancing `next_run_at` (and auto-disabling `Once` tasks),
/// and recording any skipped misfires directly into `file.runs`.
/// Returns `(triggers, skipped_records, dirty)` so idle ticks avoid disk writes.
pub fn plan_due_and_misfires(
    file: &mut ScheduleFile,
    now: i64,
) -> (Vec<PlannedTrigger>, Vec<ScheduleRunRecord>, bool) {
    let mut triggers = Vec::new();
    let mut skipped_records = Vec::new();
    let mut dirty = false;

    for task in &mut file.tasks {
        if !task.enabled {
            continue;
        }
        let Some(due) = task.next_run_at else {
            let next = cron::next_run_after(&task.schedule, now, task.created_at);
            if next != task.next_run_at {
                task.next_run_at = next;
                dirty = true;
            }
            if next.is_none() && matches!(task.schedule, ScheduleRule::Once { .. }) {
                task.enabled = false;
                task.updated_at = now;
                dirty = true;
            }
            continue;
        };

        if due > now {
            continue;
        }

        dirty = true;

        // Advance schedule immediately so a crash or slow launch never loops on the same slot.
        if matches!(task.schedule, ScheduleRule::Once { .. }) {
            task.enabled = false;
            task.next_run_at = None;
            task.updated_at = now;
        } else {
            task.next_run_at = cron::next_run_after(&task.schedule, now, task.created_at);
        }

        let overdue = now.saturating_sub(due);
        if overdue > MISFIRE_GRACE_MS {
            match task.misfire_policy {
                MisfirePolicy::Skip => {
                    let record = make_skipped_record(
                        task,
                        due,
                        now,
                        ScheduleRunTrigger::Scheduled,
                        format!("调度迟到 {} 秒，已按漏跑策略跳过", overdue / 1000),
                    );
                    task.last_run_at = Some(now);
                    task.last_run_status = Some(ScheduleRunStatus::Skipped);
                    skipped_records.push(record);
                }
                MisfirePolicy::CatchUpOnce => {
                    if overdue <= CATCH_UP_WINDOW_MS {
                        triggers.push(PlannedTrigger {
                            task_id: task.id.clone(),
                            scheduled_for: due,
                            trigger: ScheduleRunTrigger::CatchUp,
                        });
                    } else {
                        let record = make_skipped_record(
                            task,
                            due,
                            now,
                            ScheduleRunTrigger::Scheduled,
                            "漏跑已超过 24 小时补跑窗口，已跳过".into(),
                        );
                        task.last_run_at = Some(now);
                        task.last_run_status = Some(ScheduleRunStatus::Skipped);
                        skipped_records.push(record);
                    }
                }
            }
        } else {
            triggers.push(PlannedTrigger {
                task_id: task.id.clone(),
                scheduled_for: due,
                trigger: ScheduleRunTrigger::Scheduled,
            });
        }
    }

    for rec in &skipped_records {
        upsert_and_prune_run(file, rec.clone());
    }

    (triggers, skipped_records, dirty)
}

/// Checks concurrency policy and creates either a `Skipped` or `Launching` run record.
/// Returns `(task, record, should_launch)`.
pub fn begin_run_in_file(
    file: &mut ScheduleFile,
    task_id: &str,
    scheduled_for: i64,
    trigger: ScheduleRunTrigger,
    now: i64,
) -> Result<(ScheduledTask, ScheduleRunRecord, bool), String> {
    let task = file
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .cloned()
        .ok_or_else(|| "定时任务不存在".to_string())?;

    if should_skip_concurrent(file, &task) {
        let record = make_skipped_record(
            &task,
            scheduled_for,
            now,
            trigger,
            "上一次执行尚未结束，已跳过".into(),
        );
        if let Some(t) = file.tasks.iter_mut().find(|t| t.id == task_id) {
            t.last_run_at = Some(now);
            t.last_run_status = Some(ScheduleRunStatus::Skipped);
        }
        upsert_and_prune_run(file, record.clone());
        return Ok((task, record, false));
    }

    let record = ScheduleRunRecord {
        id: uuid::Uuid::new_v4().to_string(),
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        scheduled_for,
        started_at: now,
        finished_at: None,
        trigger,
        status: ScheduleRunStatus::Launching,
        thread_id: None,
        error: None,
        skip_reason: None,
    };
    if let Some(t) = file.tasks.iter_mut().find(|t| t.id == task_id) {
        t.last_run_at = Some(now);
        t.last_run_status = Some(ScheduleRunStatus::Launching);
    }
    upsert_and_prune_run(file, record.clone());
    Ok((task, record, true))
}

fn make_skipped_record(
    task: &ScheduledTask,
    scheduled_for: i64,
    now: i64,
    trigger: ScheduleRunTrigger,
    reason: String,
) -> ScheduleRunRecord {
    ScheduleRunRecord {
        id: uuid::Uuid::new_v4().to_string(),
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        scheduled_for,
        started_at: now,
        finished_at: Some(now),
        trigger,
        status: ScheduleRunStatus::Skipped,
        thread_id: None,
        error: None,
        skip_reason: Some(reason),
    }
}

/// Generates a clean, collision-free git branch name `sched/<slug>-<YYYYMMDD-HHmm>-<run6>`
/// for worktree runs so concurrent launches in the same minute never race on identical refs.
pub fn format_worktree_branch(
    task_name: &str,
    task_id: &str,
    run_id: &str,
    started_at_ms: i64,
) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in task_name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let slug = if slug.is_empty() {
        let short_id: String = task_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect();
        format!("task-{}", if short_id.is_empty() { "run" } else { &short_id })
    } else {
        slug
    };

    let stamp = match Local.timestamp_millis_opt(started_at_ms) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => {
            dt.format("%Y%m%d-%H%M").to_string()
        }
        LocalResult::None => "now".into(),
    };
    let suffix: String = run_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .take(6)
        .collect();
    let suffix = if suffix.is_empty() {
        uuid::Uuid::new_v4().simple().to_string()[..6].to_string()
    } else {
        suffix
    };
    format!("sched/{slug}-{stamp}-{suffix}")
}

fn next_sleep_duration(file: &ScheduleFile, now: i64) -> Duration {
    let soonest = file
        .tasks
        .iter()
        .filter(|t| t.enabled)
        .filter_map(|t| t.next_run_at)
        .min();

    let wait_ms = match soonest {
        Some(next) if next <= now => MIN_TICK_SLEEP_MS,
        Some(next) => (next - now).clamp(MIN_TICK_SLEEP_MS as i64, MAX_TICK_SLEEP_MS as i64) as u64,
        None => MAX_TICK_SLEEP_MS,
    };
    Duration::from_millis(wait_ms)
}

// ---------- Background Loop & Execution ----------

async fn scheduler_loop(app: AppHandle, rt: Arc<ScheduleRuntime>) {
    // Allow startup wiring to finish briefly before launching any catch-up sessions.
    tokio::time::sleep(Duration::from_millis(800)).await;

    loop {
        let now = now_ms();
        reconcile_orphaned_runs(&app, &rt, now);

        let plan_result = rt.update_if_dirty(|file| {
            let (triggers, skipped, dirty) = plan_due_and_misfires(file, now);
            Ok(((triggers, skipped), dirty))
        });
        match plan_result {
            Ok((triggers, skipped)) => {
                if !skipped.is_empty() {
                    for rec in &skipped {
                        emit_run_updated(&app, rec);
                    }
                    emit_changed(&app);
                }
                for trigger in triggers {
                    spawn_planned_trigger(&app, &rt, trigger);
                }
            }
            Err(error) => {
                eprintln!("[schedule] 调度轮询保存失败：{error}");
            }
        }

        let sleep_dur = rt
            .read(|file| next_sleep_duration(file, now_ms()))
            .unwrap_or_else(|_| Duration::from_millis(MAX_TICK_SLEEP_MS));

        tokio::select! {
            _ = rt.wake.notified() => {},
            _ = tokio::time::sleep(sleep_dur) => {},
        }
    }
}

fn spawn_planned_trigger(app: &AppHandle, rt: &Arc<ScheduleRuntime>, trigger: PlannedTrigger) {
    let now = now_ms();
    let prep = rt.update(|file| {
        begin_run_in_file(file, &trigger.task_id, trigger.scheduled_for, trigger.trigger, now)
    });
    let (task, record, should_launch) = match prep {
        Ok(v) => v,
        Err(error) => {
            eprintln!("[schedule] 准备执行任务 {} 失败：{error}", trigger.task_id);
            return;
        }
    };
    emit_run_updated(app, &record);
    emit_changed(app);

    if !should_launch {
        return;
    }

    let (app2, rt2) = (app.clone(), rt.clone());
    tauri::async_runtime::spawn(async move {
        let _permit = rt2.launch_permits.clone().acquire_owned().await.ok();
        let _ = execute_launch(&app2, &rt2, task, record).await;
    });
}

struct WorktreeListenerGuard {
    app: AppHandle,
    ids: Vec<EventId>,
}

impl Drop for WorktreeListenerGuard {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            self.app.unlisten(id);
        }
    }
}

async fn execute_launch(
    app: &AppHandle,
    rt: &Arc<ScheduleRuntime>,
    task: ScheduledTask,
    record: ScheduleRunRecord,
) -> ScheduleRunRecord {
    // 1. Pre-flight directory check: never silently fall back to scratch dir.
    if !Path::new(&task.cwd).is_dir() {
        return finish_run(
            app,
            rt,
            &record.id,
            &task.id,
            &task.name,
            None,
            ScheduleRunStatus::Failed,
            Some(format!("目标目录不存在或无法访问：{}", task.cwd)),
        );
    }

    // 2. Pre-flight backend availability check (scheduled tasks always launch directly
    //    with the selected model in `build` mode; never `plan` or auto-scene routing).
    let state = app.state::<AppState>();
    if AgentKind::from_str(&task.session.agent_kind).is_some_and(|kind| kind.is_retired_agy_chat()) {
        return finish_run(app, rt, &record.id, &task.id, &task.name, None,
            ScheduleRunStatus::Failed, Some("旧 Antigravity ACP 已停用，请修改该日程的模型".into()));
    }
    let simple_mode = state.settings.lock().unwrap().simple_mode;
    let (resolved_kind, resolved_model, resolved_effort) = if simple_mode {
        match state.scene_model(Scene::Lightweight) {
            Ok((kind, model)) => (kind, (!model.is_empty()).then_some(model), None),
            Err(error) => {
                return finish_run(
                    app,
                    rt,
                    &record.id,
                    &task.id,
                    &task.name,
                    None,
                    ScheduleRunStatus::Failed,
                    Some(error),
                );
            }
        }
    } else {
        let Some(kind) = AgentKind::from_str(&task.session.agent_kind) else {
            return finish_run(
                app,
                rt,
                &record.id,
                &task.id,
                &task.name,
                None,
                ScheduleRunStatus::Failed,
                Some(format!("不支持的后端：{}", task.session.agent_kind)),
            );
        };
        if !state.agent_enabled(&kind) {
            return finish_run(
                app,
                rt,
                &record.id,
                &task.id,
                &task.name,
                None,
                ScheduleRunStatus::Failed,
                Some(format!("后端「{}」未启用，请在设置中开启", kind.label())),
            );
        }
        (
            kind,
            task.session.model.clone().filter(|m| !m.trim().is_empty()),
            task.session
                .reasoning_effort
                .clone()
                .filter(|r| !r.trim().is_empty()),
        )
    };

    // 3. Worktree preparation: validate repo, disambiguate branch name, attach listeners BEFORE
    //    `create_thread` so an instant `acp:worktree-ready` event can never race past us.
    let mut worktree_branch: Option<String> = None;
    let mut worktree_rx: Option<mpsc::UnboundedReceiver<(String, Result<(), String>)>> = None;
    let mut _wt_guard: Option<WorktreeListenerGuard> = None;

    if task.session.worktree {
        if !crate::gitwt::is_repo(&task.cwd) {
            return finish_run(
                app,
                rt,
                &record.id,
                &task.id,
                &task.name,
                None,
                ScheduleRunStatus::Failed,
                Some(format!("不是 git 仓库，无法创建 worktree：{}", task.cwd)),
            );
        }
        let mut branch =
            format_worktree_branch(&task.name, &task.id, &record.id, record.started_at);
        if let Ok(repo) = crate::gitwt::project_root(&task.cwd) {
            if crate::gitwt::branch_conflict(&repo, &branch).is_some() {
                let extra = &uuid::Uuid::new_v4().simple().to_string()[..4];
                branch = format!("{branch}-{extra}");
            }
        }
        worktree_branch = Some(branch);

        let (tx, rx) = mpsc::unbounded_channel();
        let tx_ready = tx.clone();
        let id_ready = app.listen("acp:worktree-ready", move |event| {
            if let Ok(v) = serde_json::from_str::<Value>(event.payload()) {
                if let Some(tid) = v["threadId"].as_str() {
                    let _ = tx_ready.send((tid.to_string(), Ok(())));
                }
            }
        });
        let id_failed = app.listen("acp:worktree-failed", move |event| {
            if let Ok(v) = serde_json::from_str::<Value>(event.payload()) {
                if let Some(tid) = v["threadId"].as_str() {
                    let msg = v["error"]
                        .as_str()
                        .unwrap_or("创建 git worktree 失败")
                        .to_string();
                    let _ = tx.send((tid.to_string(), Err(msg)));
                }
            }
        });
        worktree_rx = Some(rx);
        _wt_guard = Some(WorktreeListenerGuard {
            app: app.clone(),
            ids: vec![id_ready, id_failed],
        });
    }

    // 4. Create the standard Nova AI session in target `cwd` (always `build`, no auto-scene).
    let created = crate::create_thread(
        app.clone(),
        app.state(),
        task.cwd.clone(),
        Some(resolved_kind),
        resolved_model,
        Some("build".to_string()),
        resolved_effort,
        Some(task.session.ephemeral),
        Some(task.session.worktree),
        worktree_branch,
        if task.session.worktree {
            task.session
                .worktree_base
                .clone()
                .filter(|b| !b.trim().is_empty())
        } else {
            None
        },
        None,
        None,
        None,
        None,
    )
    .await;

    let thread = match created {
        Ok(thread) => thread,
        Err(error) => {
            return finish_run(
                app,
                rt,
                &record.id,
                &task.id,
                &task.name,
                None,
                ScheduleRunStatus::Failed,
                Some(error),
            );
        }
    };

    let thread_id = thread.id.clone();

    // Tag the thread with `[定时] <name>`, locked title, and scheduled task metadata.
    {
        let state = app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        if let Some(t) = store.get_mut(&thread_id) {
            t.title = format!("[定时] {}", task.name);
            t.title_locked = true;
            t.scheduled_task_id = Some(task.id.clone());
            t.scheduled_task_name = Some(task.name.clone());
            store.save_thread(&thread_id);
        }
    }
    let _ = app.emit(crate::acp::EV_THREADS, json!({}));

    // 5. If `git worktree add` is running asynchronously, wait for readiness before dispatching
    //    so the prompt never lands in the source repository by mistake.
    let pending_worktree = thread
        .worktree
        .as_ref()
        .is_some_and(|wt| wt.path != thread.cwd);
    if pending_worktree {
        if let Some(mut rx) = worktree_rx.take() {
            let wt_result = wait_for_worktree_ready(app, &thread_id, &mut rx).await;
            drop(_wt_guard.take());
            if let Err(error) = wt_result {
                return finish_run(
                    app,
                    rt,
                    &record.id,
                    &task.id,
                    &task.name,
                    Some(thread_id),
                    ScheduleRunStatus::Failed,
                    Some(error),
                );
            }
        }
    } else {
        drop(_wt_guard.take());
    }

    // 6. Register thread tracking BEFORE `dispatch_prompt` so even an instantaneous turn end
    //    cannot race ahead of registration.
    if let Ok(mut active) = rt.active_threads.lock() {
        active.insert(
            thread_id.clone(),
            ActiveRunTrack {
                run_id: record.id.clone(),
                task_id: task.id.clone(),
                task_name: task.name.clone(),
                started_at: record.started_at,
            },
        );
    }

    let running_record = rt
        .update(|file| {
            let mut updated = record.clone();
            updated.status = ScheduleRunStatus::Running;
            updated.thread_id = Some(thread_id.clone());
            if let Some(t) = file.tasks.iter_mut().find(|t| t.id == task.id) {
                t.last_run_status = Some(ScheduleRunStatus::Running);
                t.last_thread_id = Some(thread_id.clone());
            }
            upsert_and_prune_run(file, updated.clone());
            Ok(updated)
        })
        .unwrap_or_else(|_| ScheduleRunRecord {
            status: ScheduleRunStatus::Running,
            thread_id: Some(thread_id.clone()),
            ..record.clone()
        });

    emit_run_updated(app, &running_record);
    emit_changed(app);

    // 7. Dispatch the prompt into the newly created session.
    if let Err(error) =
        crate::dispatch_prompt(app, thread_id.clone(), task.prompt.clone(), Vec::new())
    {
        if let Ok(mut active) = rt.active_threads.lock() {
            active.remove(&thread_id);
        }
        return finish_run(
            app,
            rt,
            &record.id,
            &task.id,
            &task.name,
            Some(thread_id),
            ScheduleRunStatus::Failed,
            Some(format!("发送定时任务提示词失败：{error}")),
        );
    }

    running_record
}

async fn wait_for_worktree_ready(
    app: &AppHandle,
    thread_id: &str,
    rx: &mut mpsc::UnboundedReceiver<(String, Result<(), String>)>,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WORKTREE_READY_TIMEOUT_SECS);
    loop {
        // Check store state in case the background thread already finished synchronously.
        {
            let state = app.state::<AppState>();
            let store = state.store.lock().unwrap();
            match store.get(thread_id) {
                None => return Err("会话已被删除，取消 worktree 执行".into()),
                Some(t) => match &t.worktree {
                    Some(wt) if wt.path == t.cwd => return Ok(()),
                    None => return Err("创建 git worktree 失败".into()),
                    _ => {}
                },
            }
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "等待 git worktree 就绪超时（>{WORKTREE_READY_TIMEOUT_SECS}s）"
            ));
        }

        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Some((tid, outcome)) if tid == thread_id => return outcome,
                    Some(_) => continue,
                    None => return Err("worktree 监听通道异常关闭".into()),
                }
            }
            _ = tokio::time::sleep(remaining.min(Duration::from_secs(2))) => {}
        }
    }
}

fn finish_run(
    app: &AppHandle,
    rt: &Arc<ScheduleRuntime>,
    run_id: &str,
    task_id: &str,
    task_name: &str,
    thread_id: Option<String>,
    status: ScheduleRunStatus,
    error: Option<String>,
) -> ScheduleRunRecord {
    let finished_at = now_ms();
    let updated = rt
        .update(|file| {
            let mut rec = file
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .cloned()
                .unwrap_or_else(|| ScheduleRunRecord {
                    id: run_id.to_string(),
                    task_id: task_id.to_string(),
                    task_name: task_name.to_string(),
                    scheduled_for: finished_at,
                    started_at: finished_at,
                    finished_at: Some(finished_at),
                    trigger: ScheduleRunTrigger::Scheduled,
                    status,
                    thread_id: thread_id.clone(),
                    error: error.clone(),
                    skip_reason: None,
                });
            rec.status = status;
            rec.finished_at = Some(finished_at);
            if thread_id.is_some() {
                rec.thread_id = thread_id.clone();
            }
            rec.error = error.clone();

            if let Some(task) = file.tasks.iter_mut().find(|t| t.id == task_id) {
                // Only update task's summary status if this run is still its latest run.
                let is_latest = task.last_run_at.is_none_or(|ts| rec.started_at >= ts);
                if is_latest {
                    task.last_run_at = Some(rec.started_at);
                    task.last_run_status = Some(status);
                    if rec.thread_id.is_some() {
                        task.last_thread_id = rec.thread_id.clone();
                    }
                }
            }
            upsert_and_prune_run(file, rec.clone());
            Ok(rec)
        })
        .unwrap_or_else(|_| ScheduleRunRecord {
            id: run_id.to_string(),
            task_id: task_id.to_string(),
            task_name: task_name.to_string(),
            scheduled_for: finished_at,
            started_at: finished_at,
            finished_at: Some(finished_at),
            trigger: ScheduleRunTrigger::Scheduled,
            status,
            thread_id: thread_id.clone(),
            error: error.clone(),
            skip_reason: None,
        });

    emit_run_updated(app, &updated);
    emit_changed(app);
    notify_run_outcome(app, &updated);
    emit_bot_routine_report(app, rt, &updated);
    updated
}

fn emit_bot_routine_report(app: &AppHandle, rt: &ScheduleRuntime, record: &ScheduleRunRecord) {
    let meta = {
        let Ok(file) = rt.data.lock() else { return };
        file.tasks
            .iter()
            .find(|t| t.id == record.task_id)
            .and_then(|t| t.bot_id.clone().map(|bot_id| (bot_id, t.notify_policy, t.draft_only)))
    };
    let Some((bot_id, notify_policy, draft_only)) = meta else { return };
    let is_issue = matches!(record.status, ScheduleRunStatus::Failed);
    if notify_policy == super::ScheduleNotifyPolicy::OnlyOnIssue && !is_issue {
        return;
    }
    let summary = record.thread_id.as_deref().and_then(|tid| {
        let state = app.try_state::<crate::AppState>()?;
        let store = state.store.lock().ok()?;
        let thread = store.get(tid)?;
        thread.items.iter().rev().find_map(|item| match item {
            crate::Item::Assistant { text, .. } if !text.trim().is_empty() => {
                Some(text.chars().take(600).collect::<String>())
            }
            _ => None,
        })
    });
    let _ = app.emit(
        super::EV_BOT_ROUTINE_REPORT,
        bot_routine_report_payload(record, &bot_id, draft_only, summary),
    );
}

fn bot_routine_report_payload(
    record: &ScheduleRunRecord,
    bot_id: &str,
    draft_only: bool,
    summary: Option<String>,
) -> serde_json::Value {
    json!({
        "botId": bot_id,
        "taskId": record.task_id,
        "taskName": record.task_name,
        "runId": record.id,
        "status": record.status,
        "threadId": record.thread_id,
        "error": record.error,
        "summary": summary,
        "draftOnly": draft_only,
    })
}

fn notify_run_outcome(app: &AppHandle, record: &ScheduleRunRecord) {
    if crate::server::is_headless() {
        return;
    }
    match record.status {
        ScheduleRunStatus::Failed => {
            let title = format!("定时任务失败 · {}", record.task_name);
            let body = record
                .error
                .as_deref()
                .unwrap_or("会话执行异常结束");
            if let Some(tid) = record.thread_id.as_deref() {
                crate::sys_notify::notify_thread_done_unfiltered(
                    app,
                    tid,
                    &title,
                    body,
                    crate::acp::EV_NOTIFY_OPEN,
                );
            } else {
                crate::sys_notify::show(app, &title, body, true, None);
            }
        }
        ScheduleRunStatus::Succeeded => {
            if let Some(tid) = record.thread_id.as_deref() {
                let title = format!("定时任务完成 · {}", record.task_name);
                crate::sys_notify::notify_thread_done(
                    app,
                    tid,
                    &title,
                    "点击查看会话结果",
                    crate::acp::EV_NOTIFY_OPEN,
                );
            }
        }
        _ => {}
    }
}

fn register_turn_listener(app: &AppHandle, rt: Arc<ScheduleRuntime>) {
    let handle = app.clone();
    app.listen(crate::acp::EV_TURN, move |event| {
        let Ok(payload) = serde_json::from_str::<Value>(event.payload()) else {
            return;
        };
        if payload["running"].as_bool().unwrap_or(false) {
            return;
        }
        let Some(tid) = payload["threadId"].as_str().map(str::to_owned) else {
            return;
        };
        let track = {
            let Ok(mut active) = rt.active_threads.lock() else {
                return;
            };
            active.remove(&tid)
        };
        let Some(track) = track else {
            return;
        };

        let stop_reason = payload["stopReason"].as_str().map(str::to_owned);
        let (status, error) = evaluate_turn_outcome(&handle, &tid, stop_reason.as_deref());
        finish_run(
            &handle,
            &rt,
            &track.run_id,
            &track.task_id,
            &track.task_name,
            Some(tid),
            status,
            error,
        );
    });
}

fn evaluate_turn_outcome(
    app: &AppHandle,
    thread_id: &str,
    stop_reason: Option<&str>,
) -> (ScheduleRunStatus, Option<String>) {
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap();
    let items = store
        .get(thread_id)
        .map(|thread| thread.items.as_slice())
        .unwrap_or(&[]);
    evaluate_turn_outcome_from_items(items, stop_reason)
}

/// Reconciles active tracked runs if their underlying thread was deleted or stopped without
/// emitting `EV_TURN`.
fn reconcile_orphaned_runs(app: &AppHandle, rt: &Arc<ScheduleRuntime>, now: i64) {
    let candidates: Vec<(String, String, String, String, i64)> = {
        let Ok(active) = rt.active_threads.lock() else {
            return;
        };
        active
            .iter()
            .map(|(tid, track)| {
                (
                    tid.clone(),
                    track.run_id.clone(),
                    track.task_id.clone(),
                    track.task_name.clone(),
                    track.started_at,
                )
            })
            .collect()
    };

    if candidates.is_empty() {
        return;
    }

    let state = app.state::<AppState>();
    for (tid, run_id, task_id, task_name, started_at) in candidates {
        let outcome = {
            let store = state.store.lock().unwrap();
            match store.get(&tid) {
                None => Some((
                    ScheduleRunStatus::Failed,
                    Some("关联会话已被删除".to_string()),
                )),
                Some(thread) => {
                    let running = crate::is_running(&state, thread);
                    let turn_stop = thread.items.iter().rev().find_map(|i| match i {
                        Item::Turn { stop_reason, .. } => Some(stop_reason.clone()),
                        _ => None,
                    });
                    if let Some(stop) = turn_stop {
                        if !running {
                            Some(evaluate_turn_outcome_from_items(&thread.items, Some(&stop)))
                        } else {
                            None
                        }
                    } else if !running && now.saturating_sub(started_at) >= STALLED_RUN_MS {
                        Some((
                            ScheduleRunStatus::Failed,
                            Some("会话未正常结束，请打开会话查看".to_string()),
                        ))
                    } else {
                        None
                    }
                }
            }
        };

        if let Some((status, error)) = outcome {
            let removed = rt
                .active_threads
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&tid))
                .is_some();
            if removed {
                finish_run(app, rt, &run_id, &task_id, &task_name, Some(tid), status, error);
            }
        }
    }
}

fn evaluate_turn_outcome_from_items(
    items: &[Item],
    stop_reason: Option<&str>,
) -> (ScheduleRunStatus, Option<String>) {
    let last_user = items.iter().rposition(|i| matches!(i, Item::User { .. }));
    let turn_items = &items[last_user.map_or(0, |i| i + 1)..];
    let error_item = turn_items.iter().rev().find_map(|item| match item {
        Item::System { text, level, .. } if level == "error" => {
            Some(text.chars().take(320).collect::<String>())
        }
        _ => None,
    });
    let failed_stop = matches!(
        stop_reason,
        Some("error" | "aborted" | "cancelled" | "canceled" | "force_cancelled")
    );
    if error_item.is_some() || failed_stop {
        let message = error_item.unwrap_or_else(|| match stop_reason {
            Some("cancelled" | "canceled" | "aborted" | "force_cancelled") => {
                "会话执行已被取消或中断".into()
            }
            _ => "会话执行出错".into(),
        });
        (ScheduleRunStatus::Failed, Some(message))
    } else {
        (ScheduleRunStatus::Succeeded, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{ConcurrencyPolicy, ScheduleColor, ScheduleSessionConfig};

    fn make_task(
        id: &str,
        rule: ScheduleRule,
        next_run_at: Option<i64>,
        misfire_policy: MisfirePolicy,
        concurrency_policy: ConcurrencyPolicy,
    ) -> ScheduledTask {
        ScheduledTask {
            id: id.into(),
            name: format!("Task {id}"),
            color: ScheduleColor::Accent,
            enabled: true,
            cwd: ".".into(),
            prompt: "ping".into(),
            schedule: rule,
            session: ScheduleSessionConfig::default(),
            misfire_policy,
            concurrency_policy,
            bot_id: None,
            notify_policy: crate::schedule::ScheduleNotifyPolicy::Always,
            draft_only: false,
            created_at: 1_765_000_000_000,
            updated_at: 1_765_000_000_000,
            next_run_at,
            last_run_at: None,
            last_run_status: None,
            last_thread_id: None,
            dir_valid: true,
        }
    }

    #[test]
    fn routine_report_uses_the_persisted_run_identity_and_preserves_outcome() {
        let mut record = ScheduleRunRecord {
            id: "run-one".into(),
            task_id: "routine".into(),
            task_name: "Routine".into(),
            scheduled_for: 1,
            started_at: 1,
            finished_at: Some(2),
            trigger: ScheduleRunTrigger::Scheduled,
            status: ScheduleRunStatus::Succeeded,
            thread_id: Some("thread".into()),
            error: None,
            skip_reason: None,
        };
        let first = bot_routine_report_payload(&record, "bot-a", true, Some("same".into()));
        assert_eq!(first, json!({
            "botId": "bot-a", "taskId": "routine", "taskName": "Routine",
            "runId": "run-one", "status": "succeeded", "threadId": "thread",
            "error": null, "summary": "same", "draftOnly": true,
        }));
        assert_eq!(
            first,
            bot_routine_report_payload(&record, "bot-a", true, Some("same".into()))
        );
        record.id = "run-two".into();
        let next = bot_routine_report_payload(&record, "bot-a", true, Some("same".into()));
        assert_eq!(next["runId"], "run-two");
        assert_ne!(first["runId"], next["runId"]);
        record.status = ScheduleRunStatus::Failed;
        record.error = Some("failed".into());
        let failed = bot_routine_report_payload(&record, "bot-b", false, None);
        assert_eq!(failed["botId"], "bot-b");
        assert_eq!(failed["runId"], "run-two");
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["error"], "failed");
        assert!(failed["summary"].is_null());
        assert_eq!(failed["draftOnly"], false);
    }

    #[test]
    fn misfire_skip_logs_single_skipped_record_and_advances_schedule() {
        let now = 1_765_100_000_000i64;
        let missed = now - 10 * 60_000; // 10 min ago (> 60s grace)
        let mut file = ScheduleFile {
            version: store::SCHEMA_VERSION,
            tasks: vec![make_task(
                "t-skip",
                ScheduleRule::Interval {
                    every_minutes: 30,
                    anchor_at: Some(missed),
                },
                Some(missed),
                MisfirePolicy::Skip,
                ConcurrencyPolicy::Skip,
            )],
            runs: vec![],
        };

        let (triggers, skipped, dirty) = plan_due_and_misfires(&mut file, now);
        assert!(dirty);
        assert!(triggers.is_empty());
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].status, ScheduleRunStatus::Skipped);
        assert!(skipped[0]
            .skip_reason
            .as_deref()
            .unwrap()
            .contains("已按漏跑策略跳过"));
        assert!(file.tasks[0].next_run_at.unwrap() > now);
        assert_eq!(file.runs.len(), 1);
    }

    #[test]
    fn misfire_catch_up_once_fires_within_24h_and_skips_beyond_24h() {
        let now = 1_765_200_000_000i64;
        let missed_2h = now - 2 * 60 * 60_000;
        let missed_30h = now - 30 * 60 * 60_000;

        let mut file = ScheduleFile {
            version: store::SCHEMA_VERSION,
            tasks: vec![
                make_task(
                    "t-catchup",
                    ScheduleRule::Interval {
                        every_minutes: 60,
                        anchor_at: Some(missed_2h),
                    },
                    Some(missed_2h),
                    MisfirePolicy::CatchUpOnce,
                    ConcurrencyPolicy::Skip,
                ),
                make_task(
                    "t-too-old",
                    ScheduleRule::Interval {
                        every_minutes: 60,
                        anchor_at: Some(missed_30h),
                    },
                    Some(missed_30h),
                    MisfirePolicy::CatchUpOnce,
                    ConcurrencyPolicy::Skip,
                ),
            ],
            runs: vec![],
        };

        let (triggers, skipped, dirty) = plan_due_and_misfires(&mut file, now);
        assert!(dirty);
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].task_id, "t-catchup");
        assert_eq!(triggers[0].trigger, ScheduleRunTrigger::CatchUp);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].task_id, "t-too-old");
        assert!(skipped[0]
            .skip_reason
            .as_deref()
            .unwrap()
            .contains("24 小时"));
        assert!(file.tasks[0].next_run_at.unwrap() > now);
        assert!(file.tasks[1].next_run_at.unwrap() > now);
    }

    #[test]
    fn once_task_auto_disables_after_firing_or_expiring() {
        let now = 1_765_300_000_000i64;
        let due_just_now = now - 5_000;
        let expired = now - 120_000;
        let mut file = ScheduleFile {
            version: store::SCHEMA_VERSION,
            tasks: vec![
                make_task(
                    "once-due",
                    ScheduleRule::Once {
                        run_at: due_just_now,
                    },
                    Some(due_just_now),
                    MisfirePolicy::Skip,
                    ConcurrencyPolicy::Skip,
                ),
                make_task(
                    "once-expired",
                    ScheduleRule::Once { run_at: expired },
                    Some(expired),
                    MisfirePolicy::Skip,
                    ConcurrencyPolicy::Skip,
                ),
            ],
            runs: vec![],
        };

        let (triggers, skipped, dirty) = plan_due_and_misfires(&mut file, now);
        assert!(dirty);
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].task_id, "once-due");
        assert_eq!(triggers[0].trigger, ScheduleRunTrigger::Scheduled);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].task_id, "once-expired");
        assert!(!file.tasks[0].enabled && file.tasks[0].next_run_at.is_none());
        assert!(!file.tasks[1].enabled && file.tasks[1].next_run_at.is_none());
    }

    #[test]
    fn concurrency_policy_skips_or_allows_parallel_runs() {
        let now = 1_765_400_000_000i64;
        let mut file = ScheduleFile {
            version: store::SCHEMA_VERSION,
            tasks: vec![
                make_task(
                    "t-skip",
                    ScheduleRule::Daily {
                        hour: 9,
                        minute: 0,
                        weekdays_only: false,
                    },
                    None,
                    MisfirePolicy::Skip,
                    ConcurrencyPolicy::Skip,
                ),
                make_task(
                    "t-parallel",
                    ScheduleRule::Daily {
                        hour: 9,
                        minute: 0,
                        weekdays_only: false,
                    },
                    None,
                    MisfirePolicy::Skip,
                    ConcurrencyPolicy::AllowParallel,
                ),
            ],
            runs: vec![],
        };

        // First launch starts cleanly.
        let (_, r1, launch1) =
            begin_run_in_file(&mut file, "t-skip", now, ScheduleRunTrigger::Scheduled, now)
                .unwrap();
        assert!(launch1);
        assert_eq!(r1.status, ScheduleRunStatus::Launching);

        // Second launch while active is skipped under `Skip` policy.
        let (_, r2, launch2) = begin_run_in_file(
            &mut file,
            "t-skip",
            now + 1000,
            ScheduleRunTrigger::Scheduled,
            now + 1000,
        )
        .unwrap();
        assert!(!launch2);
        assert_eq!(r2.status, ScheduleRunStatus::Skipped);
        assert!(r2.skip_reason.as_deref().unwrap().contains("尚未结束"));

        // `AllowParallel` permits overlapping launches.
        let (_, _, p1) = begin_run_in_file(
            &mut file,
            "t-parallel",
            now,
            ScheduleRunTrigger::Scheduled,
            now,
        )
        .unwrap();
        let (_, _, p2) = begin_run_in_file(
            &mut file,
            "t-parallel",
            now + 1000,
            ScheduleRunTrigger::Scheduled,
            now + 1000,
        )
        .unwrap();
        assert!(p1 && p2);
    }

    #[test]
    fn idle_planner_tick_reports_not_dirty_and_skips_disk_writes() {
        let now = 1_765_100_000_000i64;
        let future = now + 60 * 60_000;
        let mut file = ScheduleFile {
            version: store::SCHEMA_VERSION,
            tasks: vec![make_task(
                "t-future",
                ScheduleRule::Interval {
                    every_minutes: 60,
                    anchor_at: Some(future),
                },
                Some(future),
                MisfirePolicy::Skip,
                ConcurrencyPolicy::Skip,
            )],
            runs: vec![],
        };

        let (triggers, skipped, dirty) = plan_due_and_misfires(&mut file, now);
        assert!(!dirty);
        assert!(triggers.is_empty());
        assert!(skipped.is_empty());
        assert_eq!(file.tasks[0].next_run_at, Some(future));

        // Verify `update_if_dirty` performs zero filesystem writes when `dirty == false`.
        let dir = std::env::temp_dir().join(format!("nova-sched-nodirty-{}", uuid::Uuid::new_v4()));
        let path = dir.join("schedules.json");
        let rt = ScheduleRuntime {
            path: path.clone(),
            data: Mutex::new(file),
            wake: Notify::new(),
            active_threads: Mutex::new(HashMap::new()),
            launch_permits: Arc::new(Semaphore::new(1)),
        };
        let (t2, s2) = rt
            .update_if_dirty(|f| {
                let (t, s, d) = plan_due_and_misfires(f, now);
                Ok(((t, s), d))
            })
            .unwrap();
        assert!(t2.is_empty() && s2.is_empty());
        assert!(!path.exists(), "idle tick must not touch schedules.json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktree_branch_formatting_produces_unique_valid_git_names_within_same_minute() {
        let ts = 1_765_100_000_000i64;
        let b1 = format_worktree_branch("Daily Smoke Test!", "abc12345", "run-111111", ts);
        let b2 = format_worktree_branch("Daily Smoke Test!", "abc12345", "run-222222", ts);
        assert!(b1.starts_with("sched/daily-smoke-test-"));
        assert_ne!(b1, b2);
        assert!(crate::gitwt::valid_branch(&b1));
        assert!(crate::gitwt::valid_branch(&b2));

        let chinese = format_worktree_branch("每日晨检任务", "a1b2c3d4-e5f6", "deadbeef-9999", ts);
        assert!(chinese.starts_with("sched/task-a1b2c3d4-"));
        assert!(chinese.ends_with("-deadbe"));
        assert!(crate::gitwt::valid_branch(&chinese));
    }

    #[test]
    fn turn_outcome_detects_force_cancelled_and_error_items() {
        let (s1, e1) = evaluate_turn_outcome_from_items(&[], Some("force_cancelled"));
        assert_eq!(s1, ScheduleRunStatus::Failed);
        assert!(e1.as_deref().unwrap().contains("取消"));

        let (s2, e2) = evaluate_turn_outcome_from_items(&[], Some("end_turn"));
        assert_eq!(s2, ScheduleRunStatus::Succeeded);
        assert!(e2.is_none());

        let items = vec![Item::System {
            id: 2,
            text: "model error".into(),
            level: "error".into(),
            ts: 0,
        }];
        let (s3, e3) = evaluate_turn_outcome_from_items(&items, Some("end_turn"));
        assert_eq!(s3, ScheduleRunStatus::Failed);
        assert_eq!(e3.as_deref(), Some("model error"));
    }
}
