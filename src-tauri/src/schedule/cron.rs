//! Recurrence, 5-field cron parsing, local-time evaluation, previewing, and calendar
//! occurrence projection.

use super::{
    MonthDay, ScheduleOccurrence, SchedulePreviewResult, ScheduleRule, ScheduleRunRecord,
    ScheduleRunTrigger, ScheduledTask,
};
use chrono::{DateTime, Datelike, Local, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use std::collections::{BTreeSet, HashMap};

/// Upper bound on projected calendar occurrences per task per range query so high-frequency
/// schedules (e.g., every 1 minute across a 6-week month grid) never OOM.
pub const MAX_OCCURRENCES_PER_TASK: usize = 500;

/// Maximum interval allowed (365 days in minutes) to prevent arithmetic overflow.
const MAX_INTERVAL_MINUTES: u32 = 525_600;

/// Run-to-slot proximity tolerance when matching historical/active runs to projected slots.
const RUN_MATCH_WINDOW_MS: i64 = 60_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronSpec {
    pub minutes: BTreeSet<u32>, // 0..=59
    pub hours: BTreeSet<u32>,   // 0..=23
    pub doms: BTreeSet<u32>,    // 1..=31
    pub months: BTreeSet<u32>,  // 1..=12
    pub dows: BTreeSet<u32>,    // 0..=6 (0 = Sunday, 1 = Monday .. 6 = Saturday)
    pub dom_restricted: bool,
    pub dow_restricted: bool,
}

impl CronSpec {
    pub fn parse(expression: &str) -> Result<Self, String> {
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err("Cron 表达式必须为 5 段：分 时 日 月 周（例如 0 9 * * 1-5）".into());
        }
        let (minutes, _) = parse_field(fields[0], 0, 59, "分钟", false, None)?;
        let (hours, _) = parse_field(fields[1], 0, 23, "小时", false, None)?;
        let (doms, dom_restricted) = parse_field(fields[2], 1, 31, "日期", false, None)?;
        let (months, _) = parse_field(fields[3], 1, 12, "月份", false, Some(parse_month_name))?;
        let (dows, dow_restricted) =
            parse_field(fields[4], 0, 7, "星期", true, Some(parse_dow_name))?;

        Ok(Self {
            minutes,
            hours,
            doms,
            months,
            dows,
            dom_restricted,
            dow_restricted,
        })
    }

    pub fn matches_day(&self, date: NaiveDate) -> bool {
        let dom_match = self.doms.contains(&date.day());
        let dow = date.weekday().num_days_from_sunday();
        let dow_match = self.dows.contains(&dow);
        if self.dom_restricted && self.dow_restricted {
            // Standard Vixie cron semantics: when both DOM and DOW are restricted, either matches.
            dom_match || dow_match
        } else {
            dom_match && dow_match
        }
    }

    pub fn next_after(&self, after_ms: i64) -> Option<i64> {
        let after_local = local_from_millis(after_ms)?;
        // Advance strictly past `after_ms` to the next whole minute boundary in local wall time.
        let base_minute = after_local
            .date_naive()
            .and_hms_opt(after_local.hour(), after_local.minute(), 0)?;
        let mut cur = base_minute + chrono::Duration::minutes(1);
        let max_year = cur.year() + 4;

        while cur.year() <= max_year {
            let month = cur.month();
            if !self.months.contains(&month) {
                if let Some(&next_m) = self.months.range((month + 1)..).next() {
                    cur = NaiveDate::from_ymd_opt(cur.year(), next_m, 1)?.and_hms_opt(0, 0, 0)?;
                } else {
                    let first_m = *self.months.iter().next()?;
                    cur =
                        NaiveDate::from_ymd_opt(cur.year() + 1, first_m, 1)?.and_hms_opt(0, 0, 0)?;
                }
                continue;
            }

            if !self.matches_day(cur.date()) {
                cur = cur.date().succ_opt()?.and_hms_opt(0, 0, 0)?;
                continue;
            }

            let hour = cur.hour();
            if !self.hours.contains(&hour) {
                if let Some(&next_h) = self.hours.range((hour + 1)..).next() {
                    cur = cur.date().and_hms_opt(next_h, 0, 0)?;
                } else {
                    cur = cur.date().succ_opt()?.and_hms_opt(0, 0, 0)?;
                }
                continue;
            }

            let minute = cur.minute();
            if !self.minutes.contains(&minute) {
                if let Some(&next_min) = self.minutes.range((minute + 1)..).next() {
                    cur = cur.date().and_hms_opt(hour, next_min, 0)?;
                } else {
                    cur = cur.date().and_hms_opt(hour, 0, 0)? + chrono::Duration::hours(1);
                }
                continue;
            }

            let dt = resolve_local_datetime(cur)?;
            let ts = dt.timestamp_millis();
            if ts > after_ms {
                return Some(ts);
            }
            cur += chrono::Duration::minutes(1);
        }
        None
    }
}

fn parse_month_name(token: &str) -> Option<u32> {
    match token.to_ascii_uppercase().as_str() {
        "JAN" => Some(1),
        "FEB" => Some(2),
        "MAR" => Some(3),
        "APR" => Some(4),
        "MAY" => Some(5),
        "JUN" => Some(6),
        "JUL" => Some(7),
        "AUG" => Some(8),
        "SEP" => Some(9),
        "OCT" => Some(10),
        "NOV" => Some(11),
        "DEC" => Some(12),
        _ => None,
    }
}

fn parse_dow_name(token: &str) -> Option<u32> {
    match token.to_ascii_uppercase().as_str() {
        "SUN" => Some(0),
        "MON" => Some(1),
        "TUE" => Some(2),
        "WED" => Some(3),
        "THU" => Some(4),
        "FRI" => Some(5),
        "SAT" => Some(6),
        _ => None,
    }
}

fn parse_atom(
    token: &str,
    min: u32,
    max: u32,
    label: &str,
    name_parser: Option<fn(&str) -> Option<u32>>,
) -> Result<u32, String> {
    let val = if let Ok(n) = token.parse::<u32>() {
        n
    } else if let Some(n) = name_parser.and_then(|f| f(token)) {
        n
    } else {
        return Err(format!("Cron {label}字段包含无效值「{token}」"));
    };
    if val < min || val > max {
        return Err(format!(
            "Cron {label}字段值 {val} 超出允许范围（{min}–{max}）"
        ));
    }
    Ok(val)
}

fn parse_field(
    raw: &str,
    min: u32,
    max: u32,
    label: &str,
    wrap_seven_to_zero: bool,
    name_parser: Option<fn(&str) -> Option<u32>>,
) -> Result<(BTreeSet<u32>, bool), String> {
    if raw.is_empty() {
        return Err(format!("Cron {label}字段不能为空"));
    }
    let restricted = raw != "*" && raw != "*/1";
    let mut values = BTreeSet::new();

    for part in raw.split(',') {
        if part.is_empty() {
            return Err(format!("Cron {label}字段存在空列表项"));
        }
        let mut step_split = part.split('/');
        let base = step_split.next().unwrap_or("");
        let step_str = step_split.next();
        if step_split.next().is_some() {
            return Err(format!("Cron {label}字段步长语法错误：「{part}」"));
        }
        let step: u32 = match step_str {
            Some(s) => {
                let parsed = s
                    .parse::<u32>()
                    .map_err(|_| format!("Cron {label}字段步长无效：「{s}」"))?;
                if parsed == 0 {
                    return Err(format!("Cron {label}字段步长必须大于 0"));
                }
                parsed
            }
            None => 1,
        };

        let (start, end) = if base == "*" {
            // For DOW, `*` means 0..=6 (not 7, which duplicates 0).
            let effective_max = if wrap_seven_to_zero { 6 } else { max };
            (min, effective_max)
        } else if let Some((a_str, b_str)) = base.split_once('-') {
            let a = parse_atom(a_str, min, max, label, name_parser)?;
            let b = parse_atom(b_str, min, max, label, name_parser)?;
            if a > b {
                return Err(format!(
                    "Cron {label}字段范围起点大于终点：「{base}」"
                ));
            }
            (a, b)
        } else {
            let a = parse_atom(base, min, max, label, name_parser)?;
            if step_str.is_some() {
                let effective_max = if wrap_seven_to_zero && a < 7 { 6 } else { max };
                (a, effective_max)
            } else {
                (a, a)
            }
        };

        let mut v = start;
        while v <= end {
            values.insert(if wrap_seven_to_zero && v == 7 { 0 } else { v });
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }

    if values.is_empty() {
        return Err(format!("Cron {label}字段未匹配任何有效值"));
    }
    Ok((values, restricted))
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

fn local_from_millis(ms: i64) -> Option<DateTime<Local>> {
    match Local.timestamp_millis_opt(ms) {
        LocalResult::Single(dt) => Some(dt),
        LocalResult::Ambiguous(dt, _) => Some(dt),
        LocalResult::None => None,
    }
}

/// Resolves a local wall-clock `NaiveDateTime` across DST transitions:
/// - Single: exact local time.
/// - Ambiguous (fall-back): earliest occurrence (prevents double-firing).
/// - None (spring-forward gap): shifts forward minute-by-minute to first valid local instant.
pub fn resolve_local_datetime(naive: NaiveDateTime) -> Option<DateTime<Local>> {
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Some(dt),
        LocalResult::Ambiguous(earliest, _) => Some(earliest),
        LocalResult::None => {
            for offset in 1..=180 {
                let shifted = naive + chrono::Duration::minutes(offset);
                match Local.from_local_datetime(&shifted) {
                    LocalResult::Single(dt) => return Some(dt),
                    LocalResult::Ambiguous(earliest, _) => return Some(earliest),
                    LocalResult::None => continue,
                }
            }
            None
        }
    }
}

pub fn validate_rule(rule: &ScheduleRule) -> Result<(), String> {
    match rule {
        ScheduleRule::Once { run_at } => {
            if *run_at <= 0 || local_from_millis(*run_at).is_none() {
                return Err("单次执行时间无效".into());
            }
            Ok(())
        }
        ScheduleRule::Interval { every_minutes, .. } => {
            if *every_minutes < 1 || *every_minutes > MAX_INTERVAL_MINUTES {
                return Err(format!("间隔分钟数须在 1–{MAX_INTERVAL_MINUTES} 之间"));
            }
            Ok(())
        }
        ScheduleRule::Daily { hour, minute, .. } => validate_hm(*hour, *minute),
        ScheduleRule::Weekly {
            days_of_week,
            hour,
            minute,
        } => {
            validate_hm(*hour, *minute)?;
            if days_of_week.is_empty() {
                return Err("请至少选择一天（周一至周日）".into());
            }
            if days_of_week.iter().any(|&d| !(1..=7).contains(&d)) {
                return Err("星期值必须在 1（周一）至 7（周日）之间".into());
            }
            Ok(())
        }
        ScheduleRule::Monthly {
            day_of_month,
            hour,
            minute,
        } => {
            validate_hm(*hour, *minute)?;
            if let MonthDay::Day(d) = day_of_month {
                if !(1..=31).contains(d) {
                    return Err("每月日期必须在 1–31 之间，或选择月末最后一天".into());
                }
            }
            Ok(())
        }
        ScheduleRule::Cron { expression } => {
            let spec = CronSpec::parse(expression.trim())?;
            if spec.next_after(crate::threads::now_ms()).is_none() {
                return Err("该 Cron 表达式在未来 4 年内没有匹配的触发时间".into());
            }
            Ok(())
        }
    }
}

fn validate_hm(hour: u32, minute: u32) -> Result<(), String> {
    if hour > 23 {
        return Err("小时必须在 0–23 之间".into());
    }
    if minute > 59 {
        return Err("分钟必须在 0–59 之间".into());
    }
    Ok(())
}

/// Computes the next UTC epoch ms strictly greater than `after_ms`.
/// `fallback_anchor_ms` anchors `Interval` schedules whose `anchor_at` is `None`.
pub fn next_run_after(rule: &ScheduleRule, after_ms: i64, fallback_anchor_ms: i64) -> Option<i64> {
    match rule {
        ScheduleRule::Once { run_at } => (*run_at > after_ms).then_some(*run_at),
        ScheduleRule::Interval {
            every_minutes,
            anchor_at,
        } => {
            if *every_minutes < 1 || *every_minutes > MAX_INTERVAL_MINUTES {
                return None;
            }
            let step_ms = i64::from(*every_minutes).checked_mul(60_000)?;
            let anchor = anchor_at.unwrap_or(fallback_anchor_ms);
            if anchor > after_ms {
                return Some(anchor);
            }
            let elapsed = after_ms.checked_sub(anchor)?;
            let steps = (elapsed / step_ms).checked_add(1)?;
            anchor.checked_add(steps.checked_mul(step_ms)?)
        }
        ScheduleRule::Daily {
            hour,
            minute,
            weekdays_only,
        } => {
            if validate_hm(*hour, *minute).is_err() {
                return None;
            }
            let after_local = local_from_millis(after_ms)?;
            let mut date = after_local.date_naive();
            for _ in 0..14 {
                let weekday_ok = !*weekdays_only
                    || !matches!(date.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun);
                if weekday_ok {
                    if let Some(naive) = date.and_hms_opt(*hour, *minute, 0) {
                        if let Some(dt) = resolve_local_datetime(naive) {
                            let ts = dt.timestamp_millis();
                            if ts > after_ms {
                                return Some(ts);
                            }
                        }
                    }
                }
                date = date.succ_opt()?;
            }
            None
        }
        ScheduleRule::Weekly {
            days_of_week,
            hour,
            minute,
        } => {
            if validate_hm(*hour, *minute).is_err() || days_of_week.is_empty() {
                return None;
            }
            let days: BTreeSet<u32> = days_of_week
                .iter()
                .copied()
                .filter(|d| (1..=7).contains(d))
                .collect();
            if days.is_empty() {
                return None;
            }
            let after_local = local_from_millis(after_ms)?;
            let mut date = after_local.date_naive();
            for _ in 0..14 {
                if days.contains(&date.weekday().number_from_monday()) {
                    if let Some(naive) = date.and_hms_opt(*hour, *minute, 0) {
                        if let Some(dt) = resolve_local_datetime(naive) {
                            let ts = dt.timestamp_millis();
                            if ts > after_ms {
                                return Some(ts);
                            }
                        }
                    }
                }
                date = date.succ_opt()?;
            }
            None
        }
        ScheduleRule::Monthly {
            day_of_month,
            hour,
            minute,
        } => {
            if validate_hm(*hour, *minute).is_err() {
                return None;
            }
            if let MonthDay::Day(d) = day_of_month {
                if !(1..=31).contains(d) {
                    return None;
                }
            }
            let after_local = local_from_millis(after_ms)?;
            let base_year = after_local.year();
            let base_month0 = after_local.month0() as i32;
            for offset in 0..24 {
                let total = base_month0 + offset;
                let year = base_year + total.div_euclid(12);
                let month = (total.rem_euclid(12) + 1) as u32;
                let last = days_in_month(year, month);
                let day = match day_of_month {
                    MonthDay::Last => last,
                    MonthDay::Day(d) => (*d).min(last),
                };
                if let Some(naive) =
                    NaiveDate::from_ymd_opt(year, month, day).and_then(|d| d.and_hms_opt(*hour, *minute, 0))
                {
                    if let Some(dt) = resolve_local_datetime(naive) {
                        let ts = dt.timestamp_millis();
                        if ts > after_ms {
                            return Some(ts);
                        }
                    }
                }
            }
            None
        }
        ScheduleRule::Cron { expression } => {
            let spec = CronSpec::parse(expression.trim()).ok()?;
            spec.next_after(after_ms)
        }
    }
}

pub fn human_summary(rule: &ScheduleRule) -> String {
    match rule {
        ScheduleRule::Once { run_at } => match local_from_millis(*run_at) {
            Some(dt) => format!("单次 · {}", dt.format("%Y-%m-%d %H:%M")),
            None => "单次".into(),
        },
        ScheduleRule::Interval { every_minutes, .. } => {
            if *every_minutes >= 60 && *every_minutes % 60 == 0 {
                format!("每 {} 小时", every_minutes / 60)
            } else {
                format!("每 {every_minutes} 分钟")
            }
        }
        ScheduleRule::Daily {
            hour,
            minute,
            weekdays_only,
        } => {
            if *weekdays_only {
                format!("工作日每天 {:02}:{:02}", hour, minute)
            } else {
                format!("每天 {:02}:{:02}", hour, minute)
            }
        }
        ScheduleRule::Weekly {
            days_of_week,
            hour,
            minute,
        } => {
            let mut sorted: Vec<u32> = days_of_week
                .iter()
                .copied()
                .filter(|d| (1..=7).contains(d))
                .collect();
            sorted.sort_unstable();
            sorted.dedup();
            let labels: Vec<&'static str> = sorted
                .into_iter()
                .map(|d| match d {
                    1 => "周一",
                    2 => "周二",
                    3 => "周三",
                    4 => "周四",
                    5 => "周五",
                    6 => "周六",
                    _ => "周日",
                })
                .collect();
            format!("每周 {} {:02}:{:02}", labels.join("、"), hour, minute)
        }
        ScheduleRule::Monthly {
            day_of_month,
            hour,
            minute,
        } => match day_of_month {
            MonthDay::Last => format!("每月最后一天 {:02}:{:02}", hour, minute),
            MonthDay::Day(d) => format!("每月 {} 日 {:02}:{:02}", d, hour, minute),
        },
        ScheduleRule::Cron { expression } => format!("Cron · {}", expression.trim()),
    }
}

pub fn preview_next(rule: &ScheduleRule, count: usize, now_ms: i64) -> SchedulePreviewResult {
    if let Err(error) = validate_rule(rule) {
        return SchedulePreviewResult {
            ok: false,
            next_runs: Vec::new(),
            human_text: String::new(),
            error: Some(error),
        };
    }

    let limit = count.clamp(1, 20);
    let mut next_runs = Vec::with_capacity(limit);
    let mut cursor = now_ms;
    for _ in 0..limit {
        let Some(next) = next_run_after(rule, cursor, now_ms) else {
            break;
        };
        next_runs.push(next);
        cursor = next;
    }

    if next_runs.is_empty() {
        let error = match rule {
            ScheduleRule::Once { .. } => "所选时间已早于当前时间，请选择未来时间".to_string(),
            _ => "未计算出未来的触发时间".to_string(),
        };
        return SchedulePreviewResult {
            ok: false,
            next_runs,
            human_text: human_summary(rule),
            error: Some(error),
        };
    }

    SchedulePreviewResult {
        ok: true,
        next_runs,
        human_text: human_summary(rule),
        error: None,
    }
}

/// Projects calendar occurrences for all tasks (including paused tasks so the UI "显示已暂停"
/// toggle can display them) over half-open `[from_ms, to_ms)`, attaching matched historical/active
/// runs and preserving unmatched runs (such as manual "立即运行" executions) within the range.
pub fn occurrences_in_range(
    tasks: &[ScheduledTask],
    runs: &[ScheduleRunRecord],
    from_ms: i64,
    to_ms: i64,
) -> Vec<ScheduleOccurrence> {
    if to_ms <= from_ms {
        return Vec::new();
    }

    let mut runs_by_task: HashMap<&str, Vec<&ScheduleRunRecord>> = HashMap::new();
    for run in runs {
        let effective_at = run_effective_time(run);
        if effective_at >= from_ms.saturating_sub(RUN_MATCH_WINDOW_MS)
            && effective_at <= to_ms.saturating_add(RUN_MATCH_WINDOW_MS)
        {
            runs_by_task.entry(&run.task_id).or_default().push(run);
        }
    }

    let mut result = Vec::new();
    let task_ids: BTreeSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();

    for task in tasks {
        let task_runs = runs_by_task
            .get(task.id.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut used = vec![false; task_runs.len()];

        let mut projected = Vec::new();
        let mut cursor = from_ms.saturating_sub(1);
        for _ in 0..MAX_OCCURRENCES_PER_TASK {
            let Some(at) = next_run_after(&task.schedule, cursor, task.created_at) else {
                break;
            };
            if at >= to_ms {
                break;
            }
            projected.push(at);
            cursor = at;
        }

        for at in projected {
            // Prefer exact non-manual match, then closest non-manual within RUN_MATCH_WINDOW_MS.
            let matched_idx = task_runs
                .iter()
                .enumerate()
                .filter(|(idx, run)| {
                    !used[*idx]
                        && run.trigger != ScheduleRunTrigger::Manual
                        && (run.scheduled_for - at).abs() <= RUN_MATCH_WINDOW_MS
                })
                .min_by_key(|(_, run)| (run.scheduled_for - at).abs())
                .map(|(idx, _)| idx);

            let run = matched_idx.map(|idx| {
                used[idx] = true;
                task_runs[idx].clone()
            });
            result.push(ScheduleOccurrence {
                task_id: task.id.clone(),
                at,
                run,
            });
        }

        // Preserve manual runs or historical runs whose schedule slot moved/changed.
        for (idx, run) in task_runs.iter().enumerate() {
            if used[idx] {
                continue;
            }
            let at = run_effective_time(run);
            if at >= from_ms && at < to_ms {
                result.push(ScheduleOccurrence {
                    task_id: task.id.clone(),
                    at,
                    run: Some((*run).clone()),
                });
            }
        }
    }

    // Ignore orphan runs for deleted tasks? Only show runs belonging to active task list
    // in calendar occurrences (`schedule_list_runs` exposes global history including deleted tasks).
    let _ = task_ids;

    result.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.task_id.cmp(&b.task_id)));
    result
}

fn run_effective_time(run: &ScheduleRunRecord) -> i64 {
    if run.trigger == ScheduleRunTrigger::Manual {
        run.started_at
    } else {
        run.scheduled_for
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{
        ConcurrencyPolicy, MisfirePolicy, ScheduleColor, ScheduleRunStatus, ScheduleSessionConfig,
    };

    fn local_ms(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        resolve_local_datetime(
            NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(h, min, 0)
                .unwrap(),
        )
        .unwrap()
        .timestamp_millis()
    }

    fn dummy_task(id: &str, rule: ScheduleRule, created_at: i64) -> ScheduledTask {
        ScheduledTask {
            id: id.into(),
            name: format!("Task {id}"),
            color: ScheduleColor::Accent,
            enabled: true,
            cwd: ".".into(),
            prompt: "hello".into(),
            schedule: rule,
            session: ScheduleSessionConfig::default(),
            misfire_policy: MisfirePolicy::Skip,
            concurrency_policy: ConcurrencyPolicy::Skip,
            bot_id: None,
            notify_policy: crate::schedule::ScheduleNotifyPolicy::Always,
            draft_only: false,
            created_at,
            updated_at: created_at,
            next_run_at: None,
            last_run_at: None,
            last_run_status: None,
            last_thread_id: None,
            dir_valid: true,
        }
    }

    #[test]
    fn cron_parser_handles_wildcards_steps_ranges_lists_and_sunday_0_and_7() {
        let spec = CronSpec::parse("*/15 9-17 1,15 * 0,7").unwrap();
        assert_eq!(spec.minutes, BTreeSet::from([0, 15, 30, 45]));
        assert_eq!(spec.hours, (9..=17).collect());
        assert_eq!(spec.doms, BTreeSet::from([1, 15]));
        assert_eq!(spec.months, (1..=12).collect());
        assert_eq!(spec.dows, BTreeSet::from([0]));
        assert!(spec.dom_restricted);
        assert!(spec.dow_restricted);

        // Vixie OR semantics: when both dom and dow are restricted, either day 15 (even if Tuesday)
        // OR Sunday (even if day 6) matches.
        let tuesday_dec_15_2026 = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let sunday_dec_6_2026 = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
        let wednesday_dec_9_2026 = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        assert!(spec.matches_day(tuesday_dec_15_2026));
        assert!(spec.matches_day(sunday_dec_6_2026));
        assert!(!spec.matches_day(wednesday_dec_9_2026));

        // When only DOW is restricted, DOM is `*` -> only Sunday matches.
        let sun_only = CronSpec::parse("0 9 * * 7").unwrap();
        assert!(!sun_only.dom_restricted && sun_only.dow_restricted);
        assert!(sun_only.matches_day(sunday_dec_6_2026));
        assert!(!sun_only.matches_day(tuesday_dec_15_2026));
    }

    #[test]
    fn cron_parser_rejects_malformed_expressions() {
        assert!(CronSpec::parse("0 9 * *").is_err());
        assert!(CronSpec::parse("60 9 * * *").is_err());
        assert!(CronSpec::parse("0 24 * * *").is_err());
        assert!(CronSpec::parse("0 9 0 * *").is_err());
        assert!(CronSpec::parse("0 9 * 13 *").is_err());
        assert!(CronSpec::parse("0 9 * * 8").is_err());
        assert!(CronSpec::parse("*/0 * * * *").is_err());
        assert!(CronSpec::parse("10-5 * * * *").is_err());
        // Impossible calendar date (Feb 31):
        let impossible = ScheduleRule::Cron {
            expression: "0 9 31 2 *".into(),
        };
        assert!(validate_rule(&impossible).is_err());
    }

    #[test]
    fn daily_weekdays_only_skips_weekend() {
        // 2026-12-04 is Friday.
        let friday_after_9 = local_ms(2026, 12, 4, 9, 0);
        let rule = ScheduleRule::Daily {
            hour: 9,
            minute: 0,
            weekdays_only: true,
        };
        let next = next_run_after(&rule, friday_after_9, friday_after_9).unwrap();
        assert_eq!(next, local_ms(2026, 12, 7, 9, 0)); // Monday
    }

    #[test]
    fn weekly_picks_next_selected_day() {
        // 2026-12-07 is Monday.
        let mon_10 = local_ms(2026, 12, 7, 10, 0);
        let rule = ScheduleRule::Weekly {
            days_of_week: vec![1, 3, 5],
            hour: 10,
            minute: 0,
        };
        assert_eq!(
            next_run_after(&rule, mon_10, mon_10).unwrap(),
            local_ms(2026, 12, 9, 10, 0) // Wednesday
        );
    }

    #[test]
    fn monthly_day_31_clamps_to_month_end_and_last_tracks_february_leap_year() {
        // After 2027-01-31 09:00 -> Feb 2027 has 28 days.
        let jan31 = local_ms(2027, 1, 31, 9, 0);
        let day31 = ScheduleRule::Monthly {
            day_of_month: MonthDay::Day(31),
            hour: 9,
            minute: 0,
        };
        let feb = next_run_after(&day31, jan31, jan31).unwrap();
        assert_eq!(feb, local_ms(2027, 2, 28, 9, 0));
        let mar = next_run_after(&day31, feb, jan31).unwrap();
        assert_eq!(mar, local_ms(2027, 3, 31, 9, 0));

        // Leap year 2028 Feb has 29 days.
        let jan31_2028 = local_ms(2028, 1, 31, 9, 0);
        let last = ScheduleRule::Monthly {
            day_of_month: MonthDay::Last,
            hour: 18,
            minute: 30,
        };
        assert_eq!(
            next_run_after(&last, jan31_2028, jan31_2028).unwrap(),
            local_ms(2028, 1, 31, 18, 30)
        );
        let after_jan_last = local_ms(2028, 1, 31, 18, 30);
        assert_eq!(
            next_run_after(&last, after_jan_last, after_jan_last).unwrap(),
            local_ms(2028, 2, 29, 18, 30)
        );
    }

    #[test]
    fn interval_rule_aligns_to_anchor_and_occurrences_cap_high_frequency_tasks() {
        let anchor = local_ms(2026, 12, 7, 8, 0);
        let rule = ScheduleRule::Interval {
            every_minutes: 1,
            anchor_at: Some(anchor),
        };
        assert_eq!(
            next_run_after(&rule, anchor + 30_000, anchor).unwrap(),
            anchor + 60_000
        );

        let task = dummy_task("fast", rule, anchor);
        let one_week_ms = 7 * 24 * 60 * 60 * 1000i64;
        let occs = occurrences_in_range(&[task], &[], anchor, anchor + one_week_ms);
        assert_eq!(occs.len(), MAX_OCCURRENCES_PER_TASK);
    }

    #[test]
    fn occurrences_match_scheduled_runs_and_keep_manual_runs() {
        let t0 = local_ms(2026, 12, 7, 0, 0);
        let t1 = local_ms(2026, 12, 10, 0, 0);
        let task = dummy_task(
            "daily-9",
            ScheduleRule::Daily {
                hour: 9,
                minute: 0,
                weekdays_only: false,
            },
            t0,
        );
        let day1_9am = local_ms(2026, 12, 7, 9, 0);
        let manual_at = local_ms(2026, 12, 8, 14, 22);
        let runs = vec![
            ScheduleRunRecord {
                id: "run-sched".into(),
                task_id: "daily-9".into(),
                task_name: task.name.clone(),
                scheduled_for: day1_9am,
                started_at: day1_9am + 500,
                finished_at: Some(day1_9am + 5_000),
                trigger: ScheduleRunTrigger::Scheduled,
                status: ScheduleRunStatus::Succeeded,
                thread_id: Some("thr-1".into()),
                error: None,
                skip_reason: None,
            },
            ScheduleRunRecord {
                id: "run-manual".into(),
                task_id: "daily-9".into(),
                task_name: task.name.clone(),
                scheduled_for: manual_at,
                started_at: manual_at,
                finished_at: Some(manual_at + 2_000),
                trigger: ScheduleRunTrigger::Manual,
                status: ScheduleRunStatus::Succeeded,
                thread_id: Some("thr-2".into()),
                error: None,
                skip_reason: None,
            },
        ];

        let occs = occurrences_in_range(&[task], &runs, t0, t1);
        // 3 daily slots (Dec 7, 8, 9 at 09:00) + 1 manual run (Dec 8 at 14:22) = 4
        assert_eq!(occs.len(), 4);
        let matched = occs.iter().find(|o| o.at == day1_9am).unwrap();
        assert_eq!(matched.run.as_ref().unwrap().id, "run-sched");
        let manual = occs.iter().find(|o| o.at == manual_at).unwrap();
        assert_eq!(manual.run.as_ref().unwrap().id, "run-manual");
    }

    #[test]
    fn preview_next_returns_requested_count_and_chinese_summary() {
        let now = local_ms(2026, 12, 7, 8, 0);
        let res = preview_next(
            &ScheduleRule::Cron {
                expression: "0 9 * * 1-5".into(),
            },
            3,
            now,
        );
        assert!(res.ok);
        assert!(res.error.is_none());
        assert_eq!(res.next_runs.len(), 3);
        assert_eq!(res.next_runs[0], local_ms(2026, 12, 7, 9, 0));
        assert_eq!(res.next_runs[1], local_ms(2026, 12, 8, 9, 0));
        assert_eq!(res.next_runs[2], local_ms(2026, 12, 9, 9, 0));
        assert!(res.human_text.contains("0 9 * * 1-5"));
    }

    #[test]
    fn occurrences_use_half_open_range_so_next_day_midnight_does_not_leak() {
        let day1_midnight = local_ms(2026, 12, 7, 0, 0);
        let day2_midnight = local_ms(2026, 12, 8, 0, 0);
        let task = dummy_task(
            "midnight-job",
            ScheduleRule::Daily {
                hour: 0,
                minute: 0,
                weekdays_only: false,
            },
            day1_midnight - 60_000,
        );
        let manual_next_midnight = ScheduleRunRecord {
            id: "run-next-midnight".into(),
            task_id: "midnight-job".into(),
            task_name: task.name.clone(),
            scheduled_for: day2_midnight,
            started_at: day2_midnight,
            finished_at: Some(day2_midnight + 1_000),
            trigger: ScheduleRunTrigger::Manual,
            status: ScheduleRunStatus::Succeeded,
            thread_id: Some("thr-next".into()),
            error: None,
            skip_reason: None,
        };

        let occs = occurrences_in_range(&[task], &[manual_next_midnight], day1_midnight, day2_midnight);
        assert_eq!(occs.len(), 1);
        assert_eq!(occs[0].at, day1_midnight);
        assert!(occurrences_in_range(&[], &[], day1_midnight, day1_midnight).is_empty());
    }
}
