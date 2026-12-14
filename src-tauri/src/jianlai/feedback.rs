//! Evidence from the current desktop observation. No page-specific selectors, input or replay.
use super::*;

fn is_header(role: &str) -> bool {
    matches!(
        role,
        "列标题" | "HeaderItem" | "columnheader" | "column header"
    )
}

fn is_cell(role: &str) -> bool {
    matches!(role, "项" | "数据项" | "DataItem" | "cell" | "gridcell")
}

fn is_apply(m: &SemanticMeta) -> bool {
    matches!(m.role.as_str(), "按钮" | "Button" | "button")
        && !m.in_overlay
        && matches!(
            m.name.trim().to_ascii_lowercase().as_str(),
            "apply" | "apply filters" | "confirm" | "查询" | "应用" | "应用筛选" | "确定" | "确认"
        )
}

fn filter_toolbar(m: &SemanticMeta) -> bool {
    matches!(
        m.role.as_str(),
        "按钮" | "Button" | "button" | "组" | "Group" | "group"
    ) && !m.in_overlay
        && filter_name(&m.name)
}

fn filter_name(name: &str) -> bool {
    name.contains("筛选")
        || name
            .to_ascii_lowercase()
            .split_whitespace()
            .any(|s| s == "filter" || s == "filters")
}

fn is_busy(role: &str, name: &str) -> bool {
    matches!(role, "进度栏" | "进度条" | "ProgressBar" | "progressbar")
        || (name.len() <= 64 && is_transient_loading_text(name))
}

fn controls(s: &Snapshot) -> impl Iterator<Item = (&ControlTarget, &SemanticMeta)> {
    s.controls
        .iter()
        .filter_map(|c| Some((c, c.semantic.as_ref()?)))
}

pub(super) fn has_busy_control(s: &Snapshot) -> bool {
    controls(s).any(|(_, m)| is_busy(&m.role, &m.name))
}

fn same_control(a: &SemanticMeta, b: &SemanticMeta) -> bool {
    !a.runtime_id.is_empty()
        && a.runtime_id == b.runtime_id
        && a.hwnd == b.hwnd
        && a.role == b.role
        && a.name == b.name
        && a.automation_id == b.automation_id
        && a.in_overlay == b.in_overlay
}

// Physical clicks have no semantic receipt. A checked state or column direction
// must change on the exact original control before we can omit the image.
pub(super) fn click_candidate(a: &Action) -> bool {
    a.action == "click"
        && a.id.is_some()
        && a.button.as_deref().unwrap_or("left") == "left"
        && a.semantic_target.as_ref().is_some_and(|m| {
            !m.runtime_id.is_empty()
                && !m.in_overlay
                && !m.disabled
                && (m.checked.is_some() || is_header(&m.role))
        })
}

pub(super) fn verified_click(a: &Action, after: &Snapshot) -> bool {
    if !click_candidate(a) {
        return false;
    }
    let before = a.semantic_target.as_ref().unwrap();
    let mut matched = controls(after).filter(|(_, m)| same_control(before, m));
    let Some((_, m)) = matched.next() else {
        return false;
    };
    matched.next().is_none()
        && !m.disabled
        && (matches!((before.checked, m.checked), (Some(x), Some(y)) if x != y)
            || (is_header(&m.role) && m.sort.is_some() && m.sort != before.sort))
}

/// Report only the order parameter, never expose the document's query string.
pub(super) fn document_order(s: &Snapshot) -> Option<&'static str> {
    let f = s.last_focused.as_ref()?;
    if f.editable || !matches!(f.role.as_str(), "文档" | "Document" | "document") {
        return None;
    }
    let url = reqwest::Url::parse(f.value.as_deref()?).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let mut params = url
        .query_pairs()
        .filter(|(k, _)| k.eq_ignore_ascii_case("order"));
    let dir = params.next()?.1;
    if params.next().is_some() {
        return None;
    }
    match dir.to_ascii_lowercase().as_str() {
        "asc" => Some("asc"),
        "desc" => Some("desc"),
        _ => None,
    }
}

// Require one rank column, ordered row labels aligned beneath it and at least
// one sibling data cell on each row. A numbered sidebar is not table evidence.
fn ranked_table(s: &Snapshot) -> Option<Value> {
    let headers: Vec<_> = controls(s)
        .filter(|(_, m)| is_header(&m.role) && !m.in_overlay)
        .collect();
    if headers.len() < 2 {
        return None;
    }
    let mut rank_headers = headers.iter().filter(|(_, m)| {
        let n = m.name.trim();
        n.starts_with('#') || n.starts_with("排名") || n.eq_ignore_ascii_case("rank") || n == "序号"
    });
    let &(header, hm) = rank_headers.next()?;
    if rank_headers.next().is_some()
        || headers.iter().any(|(c, m)| {
            c.image_id != header.image_id
                || m.hwnd != hm.hwnd
                || c.y.abs_diff(header.y) > header.rect[3].max(4) / 2
        })
    {
        return None;
    }
    let same_table = |c: &ControlTarget, m: &SemanticMeta| {
        !m.in_overlay && m.hwnd == hm.hwnd && c.image_id == header.image_id && c.y > header.y
    };
    let mut rows: Vec<_> = controls(s)
        .filter_map(|(c, m)| {
            if !same_table(c, m)
                || c.x.abs_diff(header.x) > header.rect[2] / 2
                || !(is_cell(&m.role)
                    || matches!(
                        m.role.as_str(),
                        "链接" | "Link" | "Hyperlink" | "link" | "行" | "row"
                    ))
            {
                return None;
            }
            let rank = m
                .name
                .split_whitespace()
                .next()?
                .trim_end_matches(['.', '、'])
                .parse::<usize>()
                .ok()?;
            Some((c, rank))
        })
        .collect();
    rows.sort_unstable_by_key(|(c, _)| c.y);
    let mut prefix = 0usize;
    let mut placeholders = false;
    for (row, rank) in rows {
        if rank != prefix + 1 {
            break;
        }
        let mut found = false;
        for (c, m) in controls(s).filter(|(c, m)| {
            same_table(c, m)
                && is_cell(&m.role)
                && c.y.abs_diff(row.y) <= (row.rect[3] / 3).max(3)
                && c.x.abs_diff(header.x) > header.rect[2] / 2
        }) {
            if !headers
                .iter()
                .any(|(h, _)| h.id != header.id && c.x.abs_diff(h.x) <= h.rect[2] / 2)
            {
                continue;
            }
            found = true;
            placeholders |= !m.name.trim().is_empty()
                && m.name
                    .split_whitespace()
                    .all(|n| matches!(n, "-" | "—" | "–" | "--"));
        }
        if !found {
            break;
        }
        prefix += 1;
    }
    if prefix == 0 {
        return None;
    }
    let mut table = json!({"visibleFromRankOne": prefix});
    if placeholders {
        table["placeholders"] = json!(true);
    }
    for (c, m) in &headers {
        if let Some(sort) = m.sort {
            table["sortedColumnId"] = json!(c.id);
            table["sort"] = json!(sort);
            break;
        }
    }
    Some(table)
}

// Text in a picker is only a search. Report the exact option's own checked
// state separately, without copying the search value or inferring a selection.
fn picker_selection(s: &Snapshot) -> Option<Value> {
    let f = s.last_focused.as_ref().filter(|f| f.editable)?;
    let query = f.value.as_deref()?.trim();
    if query.is_empty() || query == "***" || query.len() > 240 {
        return None;
    }
    let mut matches = controls(s).filter(|(_, m)| {
        m.checked.is_some()
            && matches!(
                m.role.as_str(),
                "复选框" | "单选按钮" | "CheckBox" | "RadioButton" | "checkbox" | "radio"
            )
            && m.name.trim().eq_ignore_ascii_case(query)
    });
    let (c, m) = matches.next()?;
    if matches.next().is_some() || m.disabled {
        return None;
    }
    let checked = m.checked?;
    Some(json!({"id":c.id,"checked":checked,"hint":if checked {
        "匹配项已勾选，勿重复点击。关闭浮层后核对筛选是否仍待应用。"
    } else {
        "搜索框已有文字，匹配项尚未勾选。先核对选择状态，再应用筛选。"
    }}))
}

pub(super) fn attach_observation(result: &mut Value, snap: Option<&Snapshot>) {
    let Some(s) = snap else { return };
    if s.background
        || result["status"] != "executed"
        || result["snapshotId"] != s.id
        || !result["observationError"].is_null()
        || result["foregroundChangedDuringCapture"] == true
        || !result["uiaWarning"].is_null()
        || s.controls.is_empty()
    {
        return;
    }
    if has_busy_control(s) {
        result["loadingHint"] = json!({"busy":true,"hint":"界面仍有加载标识，勿重复触发。"});
        return;
    }
    if !result["overlay"].is_null() {
        if matches!(
            result["overlay"]["kind"].as_str(),
            Some("popover" | "listbox" | "menu")
        ) {
            if let Some(selection) = picker_selection(s) {
                result["selectionHint"] = selection;
            }
        }
        return;
    }
    if controls(s).any(|(_, m)| filter_toolbar(m)) {
        let mut apply = controls(s).filter(|(_, m)| is_apply(m) && !m.disabled);
        if let Some((c, _)) = apply.next() {
            if apply.next().is_none() {
                result["loadingHint"] = json!({"applyControlId":c.id,"hint":"筛选区有可用的应用按钮。请核对选择是否已应用，勿直接引用旧结果。"});
            }
        }
    }
    if let Some(table) = ranked_table(s) {
        result["tableEvidence"] = table;
    }
}

pub(super) fn attach_action(
    result: &mut Value,
    actions: &[Action],
    prior_order: Option<&str>,
    after: Option<&Snapshot>,
) {
    let Some(s) = after else { return };
    if result["status"] != "executed"
        || result["snapshotId"] != s.id
        || s.background
        || result["foregroundChangedDuringCapture"] == true
        || !result["observationError"].is_null()
    {
        return;
    }
    if let Some(order) = document_order(s) {
        let possible_sort = actions.iter().any(|a| {
            a.action == "click"
                && ((a.id.is_none() && a.target.is_none() && a.x.is_some() && a.y.is_some())
                    || a.semantic_target
                        .as_ref()
                        .is_some_and(|m| is_header(&m.role)))
        });
        if possible_sort && prior_order == Some(order) && result["overlay"].is_null() {
            result["orderHint"] = json!({"documentOrder":order,"unchanged":true,
                "hint":"地址中的排序参数未变。如需排序，请核对表头方向，优先定位列标题。"});
        }
    }
    if let Some(id) = result["loadingHint"]["applyControlId"].as_u64() {
        if result["enabledActions"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| {
                r.as_str()
                    .is_some_and(|r| r.starts_with(&format!("[{id}] ")))
            })
        }) {
            result["loadingHint"]["needsApply"] = json!(true);
        }
    }
    let mut evidence = Vec::new();
    for a in actions
        .iter()
        .filter(|a| matches!(a.action.as_str(), "click" | "toggle" | "select"))
    {
        let Some(before) = a.semantic_target.as_ref() else {
            continue;
        };
        let mut matches = controls(s).filter(|(_, m)| same_control(before, m));
        let Some((c, m)) = matches.next() else {
            if before.checked.is_some() && a.id.is_some() {
                evidence.push(json!({"beforeId":a.id,"checked":null,"hint":"原选项已不可回读。核对当前筛选摘要，不能仅凭点击判断选中。"}));
            }
            continue;
        };
        if matches.next().is_some() {
            continue;
        }
        let mut r = json!({"beforeId":a.id,"currentId":c.id});
        if let Some(checked) = m.checked {
            r["checked"] = json!(checked);
        }
        if let Some(sort) = m.sort {
            r["sort"] = json!(sort);
        }
        if is_apply(m) {
            r["disabled"] = json!(m.disabled);
        }
        if r.as_object().unwrap().len() > 2 {
            evidence.push(r);
        }
    }
    if !evidence.is_empty() {
        result["controlReadback"] = json!(evidence);
    }
}

// Pure model waits may finish on a newly populated table or a report whose
// export button became available. Never shorten an ordinary timer on quiet pixels.
#[derive(Default, PartialEq, Eq, Debug)]
struct Readiness {
    filters: bool,
    export: bool,
    disabled_export: bool,
    headers: Vec<String>,
    cells: usize,
    cell_signature: u64,
    busy: bool,
}

impl Readiness {
    fn observe(&mut self, role: &str, name: &str, disabled: bool) {
        if is_header(role) {
            self.headers.push(name.to_owned());
        }
        if is_cell(role) && !name.trim().is_empty() {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (self.cell_signature, name).hash(&mut hash);
            self.cell_signature = hash.finish();
            self.cells += 1;
        }
        self.busy |= is_busy(role, name);
        if matches!(
            role,
            "按钮" | "Button" | "button" | "组" | "Group" | "group"
        ) {
            self.filters |= filter_name(name);
            if matches!(
                name.trim().to_ascii_lowercase().as_str(),
                "download" | "export" | "export data" | "下载" | "导出" | "导出数据"
            ) {
                self.export |= !disabled;
                self.disabled_export |= disabled;
            }
        }
    }

    fn ready_after(&self, old: &Self) -> bool {
        if self.busy {
            return false;
        }
        if old.headers.len() >= 2 {
            return old.cells == 0 && self.headers == old.headers && self.cells >= 2;
        }
        !old.export
            && self.export
            && !self.disabled_export
            && self.filters
            && ((old.filters && old.disabled_export) || old.busy)
    }
}

pub(super) fn wait_for_report(s: &Snapshot, budget: Duration) -> Result<Option<Value>> {
    let Some(fg) = s.foreground else {
        return Ok(None);
    };
    if s.invalidated.is_some()
        || s.background
        || s.overlay_rect.is_some()
        || s.controls.is_empty()
        || s.taken.elapsed() > Duration::from_secs(180)
        || s.window.is_some_and(|h| h != fg.0)
    {
        return Ok(None);
    }
    let mut before = Readiness::default();
    for (_, m) in controls(s).filter(|(_, m)| m.hwnd == fg.0 && !m.in_overlay) {
        before.observe(&m.role, &m.name, m.disabled);
    }
    if !(before.busy
        || (before.filters && before.disabled_export && !before.export)
        || (before.headers.len() >= 2 && before.cells == 0))
    {
        return Ok(None);
    }
    let start = Instant::now();
    let until = start + budget;
    let mut candidate = None;
    while until.saturating_duration_since(Instant::now()) >= Duration::from_millis(120) {
        if foreground().ok().flatten() != Some(fg) {
            break;
        }
        uia::invalidate_cache();
        let Ok(report) = uia::start_fast(fg.0, DEFAULT_FAST_UIA_MAX_ITEMS, None)
            .and_then(|p| p.wait_before(Some(until)))
        else {
            break;
        };
        if report.truncated || report.overlay.is_some() {
            break;
        }
        let mut now = Readiness::default();
        for item in report
            .items
            .iter()
            .filter(|m| !m.in_overlay && (m.owner_hwnd == 0 || m.owner_hwnd == fg.0))
        {
            now.observe(&item.role, &item.name, item.disabled);
        }
        if now.ready_after(&before)
            && candidate.as_ref() == Some(&now)
            && foreground().ok().flatten() == Some(fg)
        {
            return Ok(Some(
                json!({"condition": if before.headers.len() >= 2 {"rows_appeared"} else {"report_export_enabled"},
                "elapsedMs":start.elapsed().as_millis(),"budgetMs":budget.as_millis()}),
            ));
        }
        candidate = Some(now);
        sleep_cancellable(
            Duration::from_millis(250).min(until.saturating_duration_since(Instant::now())),
        )?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl(id: u32, role: &str, name: &str, x: i32, y: i32) -> ControlTarget {
        ControlTarget {
            id,
            image_id: "test".into(),
            x,
            y,
            screen_x: x,
            screen_y: y,
            target_pid: Some(1),
            rect: [0, 0, 140, 44],
            semantic: Some(SemanticMeta {
                hwnd: 7,
                runtime_id: vec![42, id as i32],
                role: role.into(),
                name: name.into(),
                automation_id: String::new(),
                patterns: 0,
                in_overlay: false,
                disabled: false,
                checked: None,
                sort: None,
                is_plain_button: false,
            }),
        }
    }

    fn snap(controls: Vec<ControlTarget>) -> Snapshot {
        Snapshot {
            id: "fresh".into(),
            owner: "report".into(),
            taken: Instant::now(),
            window: None,
            max_edge: 1600,
            foreground: Some((7, 1)),
            shots: vec![],
            invalidated: None,
            background: false,
            delivered: vec![],
            controls,
            overlay_outside: None,
            overlay_is_non_confirm_popover: false,
            overlay_rect: None,
            primary_scroll: None,
            raw_resize_cache: vec![],
            last_elements_sig: None,
            last_disabled_buttons: None,
            last_focused: None,
        }
    }

    #[test]
    fn automation_intervention_invalidates_even_nonpositional_input() {
        let mut s = snap(vec![]);
        let actions: Vec<Action> =
            serde_json::from_value(json!([{"action":"press","key":"Enter"}])).unwrap();
        for attempted in [false, true] {
            s.invalidated = Some(snapshot_invalidation("user_intervened", attempted).into());
            let (current, rebound) = bind_input_snapshot_for_actions(
                &mut None,
                Some(&s),
                "report",
                false,
                &actions,
                Some(7),
            );
            assert!(current.is_none() && !rebound);
            assert!(!s.invalidated.as_ref().unwrap().contains("动作已执行"));
        }
    }

    #[test]
    fn automation_click_readback_requires_unique_changed_identity() {
        let mut c = ctrl(93, "复选框", "Example", 1001, 384);
        c.semantic.as_mut().unwrap().checked = Some(false);
        let mut a: Action = serde_json::from_value(json!({"action":"click","id":93})).unwrap();
        a.semantic_target = c.semantic.clone();
        assert!(!verified_click(&a, &snap(vec![c.clone()])));
        c.id = 94;
        c.semantic.as_mut().unwrap().checked = Some(true);
        assert!(verified_click(&a, &snap(vec![c.clone()])));
        assert!(!verified_click(&a, &snap(vec![c.clone(), c.clone()])));
        let mut res = json!({"snapshotId":"fresh","status":"executed"});
        attach_action(&mut res, &[a.clone()], None, Some(&snap(vec![c.clone()])));
        assert_eq!(
            res["controlReadback"][0],
            json!({"beforeId":93,"currentId":94,"checked":true})
        );
        c.semantic.as_mut().unwrap().runtime_id = vec![9, 9];
        assert!(!verified_click(&a, &snap(vec![c])));
        let mut h = ctrl(1, "列标题", "Metric", 100, 120);
        h.semantic.as_mut().unwrap().sort = Some("ascending");
        a.semantic_target = h.semantic.clone();
        h.semantic.as_mut().unwrap().sort = Some("descending");
        assert!(verified_click(&a, &snap(vec![h])));
        a.semantic_target.as_mut().unwrap().in_overlay = true;
        assert!(!click_candidate(&a));
    }

    #[test]
    fn automation_filter_change_and_unchanged_order_stay_separate() {
        let mut s = snap(vec![
            ctrl(49, "按钮", "Filter by region", 200, 100),
            ctrl(53, "按钮", "Confirm", 320, 313),
        ]);
        let mut r = json!({"snapshotId":"fresh","status":"executed","enabledActions":["[53] 按钮 Confirm"]});
        attach_observation(&mut r, Some(&s));
        attach_action(&mut r, &[], None, Some(&s));
        assert_eq!(r["loadingHint"]["needsApply"], true);
        let a: Action = serde_json::from_value(json!({"action":"click","x":815,"y":397})).unwrap();
        s.last_focused = Some(uia::FocusedInfo {
            role: "文档".into(),
            name: String::new(),
            value: Some("https://example.invalid/table?order=desc&filter=private".into()),
            editable: false,
            is_top_level_window: false,
            runtime_id: vec![1],
        });
        s.controls[1].semantic.as_mut().unwrap().disabled = true;
        let mut clicked =
            json!({"snapshotId":"fresh","status":"executed","delta":{"changed":true}});
        attach_observation(&mut clicked, Some(&s));
        attach_action(&mut clicked, &[a], Some("desc"), Some(&s));
        assert_eq!(clicked["orderHint"]["documentOrder"], "desc");
        assert!(clicked["loadingHint"].is_null());
        assert!(!clicked.to_string().contains("private"));
    }

    #[test]
    fn automation_popover_search_is_not_selection_and_ambiguous_matches_are_ignored() {
        let mut s = snap(vec![ctrl(93, "复选框", "Example", 1001, 384)]);
        s.last_focused = Some(uia::FocusedInfo {
            role: "编辑".into(),
            name: "Search".into(),
            value: Some("Example".into()),
            editable: true,
            is_top_level_window: false,
            runtime_id: vec![77],
        });
        for checked in [false, true] {
            s.controls[0].semantic.as_mut().unwrap().checked = Some(checked);
            let mut r =
                json!({"snapshotId":"fresh","status":"executed","overlay":{"kind":"popover"}});
            attach_observation(&mut r, Some(&s));
            assert_eq!(r["selectionHint"]["checked"], checked);
            assert_eq!(r["selectionHint"]["id"], 93);
            assert!(!r.to_string().contains("Example"));
        }
        s.controls.push(s.controls[0].clone());
        assert!(picker_selection(&s).is_none());
    }

    #[test]
    fn automation_table_uses_consecutive_aligned_ranks_and_distinguishes_placeholders() {
        let mut s = snap(vec![
            ctrl(64, "列标题", "# Product", 467, 321),
            ctrl(65, "列标题", "Metric", 710, 321),
            ctrl(62, "按钮", "search", 1309, 241),
            ctrl(49, "按钮", "My Filter", 200, 163),
        ]);
        for n in 1..=6 {
            let y = 307 + 74 * n as i32;
            s.controls.push(ctrl(
                107 + 2 * n,
                "链接",
                &format!("{n} Product"),
                464,
                y + 1,
            ));
            s.controls.push(ctrl(65 + 5 * n, "项", "- -", 710, y));
        }
        let mut r = json!({"snapshotId":"fresh","status":"executed"});
        attach_observation(&mut r, Some(&s));
        assert!(r["loadingHint"].is_null());
        assert_eq!(
            r["tableEvidence"],
            json!({"visibleFromRankOne":6,"placeholders":true})
        );
        s.controls.retain(|c| c.id != 113);
        assert_eq!(ranked_table(&s).unwrap()["visibleFromRankOne"], 2);
        s.controls.retain(|c| c.id != 70);
        assert!(ranked_table(&s).is_none());
        s.controls.push(ctrl(71, "项", "0", 710, 381));
        s.controls.retain(|c| c.id != 75);
        assert!(ranked_table(&s).unwrap()["placeholders"].is_null());
        s.controls[0].image_id = "other".into();
        assert!(ranked_table(&s).is_none());
    }

    #[test]
    fn automation_wait_demands_new_results_not_just_elapsed_time() {
        let old = Readiness {
            headers: vec!["Rank".into(), "Metric".into()],
            ..Default::default()
        };
        let mut ready = Readiness {
            headers: old.headers.clone(),
            cells: 22,
            ..Default::default()
        };
        assert!(ready.ready_after(&old));
        assert!(!ready.ready_after(&ready));
        ready.headers.reverse();
        assert!(!ready.ready_after(&old));
        ready.headers.reverse();
        ready.busy = true;
        assert!(!ready.ready_after(&old));
        let mut loading = Readiness::default();
        loading.observe("按钮", "My Filter", false);
        loading.observe("按钮", "download", true);
        let mut new = Readiness::default();
        new.observe("按钮", "My Filter", false);
        new.observe("按钮", "download", false);
        assert!(new.ready_after(&loading));
        assert!(!new.ready_after(&Readiness::default()));
        new.observe("文本", "Loading...", false);
        assert!(!new.ready_after(&loading));
    }
}
