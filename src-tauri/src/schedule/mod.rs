//! Vega-style background task scheduler (`<config_dir>/schedules.json`).
//!
//! Runs inside the Rust Tauri `tokio` runtime (covering both desktop GUI and headless
//! `Nova server` mode), evaluates structured recurrence & 5-field cron rules in local time,
//! creates standard Nova AI sessions in target directories, dispatches prompts, and tracks
//! turn completion via `acp::EV_TURN`.

pub mod cron;
pub mod runner;
pub mod store;

use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::path::Path;
use tauri::AppHandle;

pub const EV_SCHEDULE_CHANGED: &str = "schedule:changed";
pub const EV_SCHEDULE_RUN_UPDATED: &str = "schedule:run_updated";
pub const EV_BOT_ROUTINE_REPORT: &str = "bot:routine-report";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum ScheduleNotifyPolicy {
    #[default]
    Always,
    OnlyOnIssue,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleColor {
    #[default]
    Accent,
    Cyan,
    Green,
    Violet,
    Amber,
    Tea,
}

/// Day-of-month specifier for monthly schedules: either integer `1..=31` or `"last"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonthDay {
    Day(u32),
    Last,
}

impl Serialize for MonthDay {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            MonthDay::Day(d) => serializer.serialize_u32(*d),
            MonthDay::Last => serializer.serialize_str("last"),
        }
    }
}

impl<'de> Deserialize<'de> for MonthDay {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MonthDayVisitor;

        impl<'de> de::Visitor<'de> for MonthDayVisitor {
            type Value = MonthDay;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an integer 1..=31 or the string \"last\"")
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                u32::try_from(value)
                    .map(MonthDay::Day)
                    .map_err(|_| E::custom("dayOfMonth out of range"))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                if value < 0 {
                    return Err(E::custom("dayOfMonth must be positive"));
                }
                u32::try_from(value)
                    .map(MonthDay::Day)
                    .map_err(|_| E::custom("dayOfMonth out of range"))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                let trimmed = value.trim();
                if trimmed.eq_ignore_ascii_case("last") {
                    return Ok(MonthDay::Last);
                }
                Err(E::custom(format!(
                    "invalid dayOfMonth string: {trimmed} (expected \"last\")"
                )))
            }
        }

        deserializer.deserialize_any(MonthDayVisitor)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleRule {
    #[serde(rename_all = "camelCase")]
    Once { run_at: i64 },
    #[serde(rename_all = "camelCase")]
    Interval {
        every_minutes: u32,
        #[serde(default)]
        anchor_at: Option<i64>,
    },
    #[serde(rename_all = "camelCase")]
    Daily {
        hour: u32,
        minute: u32,
        #[serde(default)]
        weekdays_only: bool,
    },
    #[serde(rename_all = "camelCase")]
    Weekly {
        days_of_week: Vec<u32>,
        hour: u32,
        minute: u32,
    },
    #[serde(rename_all = "camelCase")]
    Monthly {
        day_of_month: MonthDay,
        hour: u32,
        minute: u32,
    },
    #[serde(rename_all = "camelCase")]
    Cron { expression: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ScheduleSessionConfig {
    pub auto_mode: bool,
    pub agent_kind: String,
    pub model: Option<String>,
    pub mode: String,
    pub reasoning_effort: Option<String>,
    pub worktree: bool,
    pub worktree_base: Option<String>,
    pub ephemeral: bool,
}

impl Default for ScheduleSessionConfig {
    fn default() -> Self {
        Self {
            auto_mode: false,
            agent_kind: "lyra".into(),
            model: None,
            mode: "build".into(),
            reasoning_effort: None,
            worktree: false,
            worktree_base: None,
            ephemeral: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MisfirePolicy {
    #[default]
    Skip,
    CatchUpOnce,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConcurrencyPolicy {
    #[default]
    Skip,
    AllowParallel,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    Launching,
    Running,
    Succeeded,
    Failed,
    Skipped,
}

impl ScheduleRunStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Launching | Self::Running)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunTrigger {
    Scheduled,
    Manual,
    CatchUp,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleTaskInput {
    pub name: String,
    #[serde(default)]
    pub color: ScheduleColor,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub cwd: String,
    pub prompt: String,
    pub schedule: ScheduleRule,
    #[serde(default)]
    pub session: ScheduleSessionConfig,
    #[serde(default)]
    pub misfire_policy: Option<MisfirePolicy>,
    #[serde(default)]
    pub concurrency_policy: ConcurrencyPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub notify_policy: ScheduleNotifyPolicy,
    #[serde(default)]
    pub draft_only: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTask {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub color: ScheduleColor,
    pub enabled: bool,
    pub cwd: String,
    pub prompt: String,
    pub schedule: ScheduleRule,
    #[serde(default)]
    pub session: ScheduleSessionConfig,
    #[serde(default)]
    pub misfire_policy: MisfirePolicy,
    #[serde(default)]
    pub concurrency_policy: ConcurrencyPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub notify_policy: ScheduleNotifyPolicy,
    #[serde(default)]
    pub draft_only: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_run_status: Option<ScheduleRunStatus>,
    pub last_thread_id: Option<String>,
    #[serde(default)]
    pub dir_valid: bool,
}

impl ScheduledTask {
    /// Computes live filesystem validity of `cwd` before returning to the frontend.
    pub fn with_live_dir_valid(mut self) -> Self {
        self.dir_valid = !self.cwd.trim().is_empty() && Path::new(&self.cwd).is_dir();
        self
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRunRecord {
    pub id: String,
    pub task_id: String,
    pub task_name: String,
    pub scheduled_for: i64,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub trigger: ScheduleRunTrigger,
    pub status: ScheduleRunStatus,
    pub thread_id: Option<String>,
    pub error: Option<String>,
    pub skip_reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleOccurrence {
    pub task_id: String,
    pub at: i64,
    pub run: Option<ScheduleRunRecord>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePreviewResult {
    pub ok: bool,
    pub next_runs: Vec<i64>,
    pub human_text: String,
    pub error: Option<String>,
}

/// Application startup hook: initializes persistent schedule store, recovers stale
/// runs, subscribes to `acp::EV_TURN`, and spawns the background scheduler loop.
pub fn start(app: &AppHandle) {
    if let Err(error) = runner::start(app) {
        eprintln!("[schedule] 启动定时调度器失败：{error}");
    }
}

// ---------- Tauri IPC Commands ----------

#[tauri::command]
pub fn schedule_list(app: AppHandle) -> Result<Vec<ScheduledTask>, String> {
    runner::list_tasks(&app)
}

#[tauri::command]
pub fn schedule_create(app: AppHandle, input: ScheduleTaskInput) -> Result<ScheduledTask, String> {
    runner::create_task(&app, input)
}

#[tauri::command]
pub fn schedule_update(
    app: AppHandle,
    id: String,
    input: ScheduleTaskInput,
) -> Result<ScheduledTask, String> {
    runner::update_task(&app, &id, input)
}

#[tauri::command]
pub fn schedule_delete(app: AppHandle, id: String) -> Result<(), String> {
    runner::delete_task(&app, &id)
}

#[tauri::command]
pub fn schedule_toggle(
    app: AppHandle,
    id: String,
    enabled: bool,
) -> Result<ScheduledTask, String> {
    runner::toggle_task(&app, &id, enabled)
}

#[tauri::command]
pub async fn schedule_run_now(app: AppHandle, id: String) -> Result<ScheduleRunRecord, String> {
    runner::run_now(&app, &id).await
}

#[tauri::command]
pub fn schedule_list_runs(
    app: AppHandle,
    task_id: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<ScheduleRunRecord>, String> {
    runner::list_runs(&app, task_id.as_deref(), limit)
}

#[tauri::command]
pub fn schedule_occurrences(
    app: AppHandle,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<ScheduleOccurrence>, String> {
    runner::occurrences(&app, from_ms, to_ms)
}

#[tauri::command]
pub fn schedule_preview_next(
    schedule: ScheduleRule,
    count: Option<usize>,
) -> SchedulePreviewResult {
    cron::preview_next(&schedule, count.unwrap_or(3), crate::threads::now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schedule_rule_serde_roundtrips_all_six_variants_in_camel_case() {
        let cases: Vec<(ScheduleRule, serde_json::Value)> = vec![
            (
                ScheduleRule::Once {
                    run_at: 1_765_100_000_000,
                },
                json!({ "kind": "once", "runAt": 1_765_100_000_000i64 }),
            ),
            (
                ScheduleRule::Interval {
                    every_minutes: 30,
                    anchor_at: Some(1_765_100_000_000),
                },
                json!({ "kind": "interval", "everyMinutes": 30, "anchorAt": 1_765_100_000_000i64 }),
            ),
            (
                ScheduleRule::Daily {
                    hour: 9,
                    minute: 15,
                    weekdays_only: true,
                },
                json!({ "kind": "daily", "hour": 9, "minute": 15, "weekdaysOnly": true }),
            ),
            (
                ScheduleRule::Weekly {
                    days_of_week: vec![1, 3, 5],
                    hour: 10,
                    minute: 0,
                },
                json!({ "kind": "weekly", "daysOfWeek": [1, 3, 5], "hour": 10, "minute": 0 }),
            ),
            (
                ScheduleRule::Monthly {
                    day_of_month: MonthDay::Day(31),
                    hour: 8,
                    minute: 30,
                },
                json!({ "kind": "monthly", "dayOfMonth": 31, "hour": 8, "minute": 30 }),
            ),
            (
                ScheduleRule::Monthly {
                    day_of_month: MonthDay::Last,
                    hour: 23,
                    minute: 45,
                },
                json!({ "kind": "monthly", "dayOfMonth": "last", "hour": 23, "minute": 45 }),
            ),
            (
                ScheduleRule::Cron {
                    expression: "0 9 * * 1-5".into(),
                },
                json!({ "kind": "cron", "expression": "0 9 * * 1-5" }),
            ),
        ];

        for (rule, expected_json) in cases {
            let serialized = serde_json::to_value(&rule).unwrap();
            assert_eq!(serialized, expected_json);
            let deserialized: ScheduleRule = serde_json::from_value(serialized).unwrap();
            assert_eq!(deserialized, rule);
        }
    }

    #[test]
    fn month_day_rejects_invalid_strings_and_negatives() {
        assert!(serde_json::from_value::<MonthDay>(json!("first")).is_err());
        assert!(serde_json::from_value::<MonthDay>(json!(-1)).is_err());
        assert_eq!(
            serde_json::from_value::<MonthDay>(json!("last")).unwrap(),
            MonthDay::Last
        );
        assert_eq!(
            serde_json::from_value::<MonthDay>(json!(15)).unwrap(),
            MonthDay::Day(15)
        );
    }

    #[test]
    fn task_input_and_record_dtos_match_contract_json_keys() {
        let raw_input = json!({
            "name": "每日晨检",
            "color": "cyan",
            "enabled": true,
            "cwd": "D:/code/demo",
            "prompt": "运行测试并汇总结果",
            "schedule": { "kind": "daily", "hour": 9, "minute": 0 },
            "session": { "agentKind": "lyra" },
            "misfirePolicy": "catch_up_once",
            "concurrencyPolicy": "allow_parallel"
        });
        let input: ScheduleTaskInput = serde_json::from_value(raw_input).unwrap();
        assert_eq!(input.color, ScheduleColor::Cyan);
        assert_eq!(input.misfire_policy, Some(MisfirePolicy::CatchUpOnce));
        assert_eq!(input.concurrency_policy, ConcurrencyPolicy::AllowParallel);
        assert_eq!(input.session.mode, "build");
        assert!(!input.session.auto_mode);
        assert!(!input.session.worktree);

        let record = ScheduleRunRecord {
            id: "r1".into(),
            task_id: "t1".into(),
            task_name: "每日晨检".into(),
            scheduled_for: 1000,
            started_at: 1001,
            finished_at: None,
            trigger: ScheduleRunTrigger::CatchUp,
            status: ScheduleRunStatus::Launching,
            thread_id: None,
            error: None,
            skip_reason: None,
        };
        let v = serde_json::to_value(&record).unwrap();
        assert_eq!(v["taskId"], "t1");
        assert_eq!(v["taskName"], "每日晨检");
        assert_eq!(v["scheduledFor"], 1000);
        assert_eq!(v["startedAt"], 1001);
        assert!(v["finishedAt"].is_null());
        assert_eq!(v["trigger"], "catch_up");
        assert_eq!(v["status"], "launching");
        assert!(v["threadId"].is_null());
        assert!(v["error"].is_null());
        assert!(v["skipReason"].is_null());
    }
}
