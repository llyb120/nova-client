//! Optional edit context. The original selector and pack always go first.
//! These short callers are evidence, not edit targets or permissions.
use super::*;
use candidates::FocusRange;

const MAX_EXTRA: usize = 2048;
const MAX_CALLERS: usize = 3;
const MAX_CHECKS: usize = 6;
const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;
const HEADING: &str = "\n## 额外调用方（仅供核对，非修改清单）\n联动修改可复用已有 ctf_flow transact_edit，files 项可选 expectedSha256 对应快照；不必手输或向用户索取。过期重新检索。\n";

pub(crate) struct EditLink {
    pub(super) caller: FocusRange,
    pub(super) target: FocusRange,
}

pub(super) fn requested_callers<'a>(
    links: &'a [EditLink],
    primary: &HashMap<String, Vec<(usize, usize)>>,
) -> Vec<&'a EditLink> {
    links
        .iter()
        .filter(|edge| {
            let (file, start, end) = &edge.target;
            // Never expand an inferred dependency or a narrow selection recursively.
            primary
                .get(file)
                .is_some_and(|spans| spans.iter().any(|(lo, hi)| lo <= start && hi >= end))
        })
        .collect()
}

impl Workspace {
    // Cache only for this one delivery. No new paths or extra model requests.
    // Both ends must still match the same normalized lines seen by Polaris.
    fn current_edit_snapshot(&self, file: &str) -> Option<(Arc<Vec<String>>, String)> {
        if !self.allowed.contains(file) || self.normalize_input_path(file).ok()? != file {
            return None;
        }
        let cached = self.file_cache.lock().ok()?.get(file)?.clone()?;
        if cached.iter().map(|l| l.len() + 1).sum::<usize>() > MAX_SNAPSHOT_BYTES {
            return None;
        }
        let bytes = self.source_bytes(file).ok()?;
        let live = std::str::from_utf8(&bytes).ok()?;
        if !live.lines().eq(cached.iter().map(String::as_str)) {
            return None;
        }
        Some((cached, format!("{:x}", Sha256::digest(&bytes))))
    }

    pub(super) fn append_edit_context(
        &self,
        result: &mut Assembled,
        delivered: &[(String, Vec<(usize, usize)>)],
        links: &[&EditLink],
    ) {
        if self.scoped.is_some() {
            return;
        }
        let mut left = MAX_EXTRA.min(MAX_ASSEMBLED_BYTES.saturating_sub(result.text.len()));
        let mut checked = HashMap::new();
        let mut added: Vec<&FocusRange> = Vec::new();
        let mut hashes = HashSet::<String>::new();
        for link in links {
            if added.len() == MAX_CALLERS || left <= HEADING.len() {
                break;
            }
            let (file, start, end) = &link.caller;
            let (source, first, last) = &link.target;
            if *start == 0
                || end < start
                || end - start >= 24
                || !delivered.iter().any(|(f, ranges)| {
                    f == source && ranges.iter().any(|(a, b)| a <= first && b >= last)
                })
            {
                continue;
            }
            // No overlap with any delivered range, including previews and helpers.
            if delivered
                .iter()
                .any(|(f, ranges)| f == file && ranges.iter().any(|(a, b)| a <= end && b >= start))
                || added
                    .iter()
                    .any(|(f, a, b)| f == file && a <= end && b >= start)
            {
                continue;
            }
            for path in [source, file] {
                if checked.len() < MAX_CHECKS {
                    checked
                        .entry(path)
                        .or_insert_with(|| self.current_edit_snapshot(path));
                }
            }
            let Some(Some((_, target_hash))) = checked.get(source) else {
                continue;
            };
            let Some(Some((lines, caller_hash))) = checked.get(file) else {
                continue;
            };
            let Some(span) = lines.get(start - 1..*end) else {
                continue;
            };
            if block_size(file, lines, *start, *end) > left {
                continue;
            }
            let heading = if added.is_empty() { HEADING } else { "" };
            let path = self.root.join(file);
            let mut body = format!(
                "{heading}\n## {}:{start}-{end}\n{}\n",
                path.display(),
                span.join("\n")
            );
            for (index, (rel, hash)) in [(source, target_hash), (file, caller_hash)]
                .into_iter()
                .enumerate()
            {
                if !hashes.contains(rel) && !(index == 1 && source == file) {
                    body.push_str(&format!(
                        "{} SHA256={}\n",
                        self.root.join(rel).display(),
                        hash
                    ));
                }
            }
            if body.len() > left {
                continue;
            }
            left -= body.len();
            hashes.extend([source.clone(), file.clone()]);
            result.text.push_str(&body);
            if !delivered.iter().any(|(f, _)| f == file) && !added.iter().any(|(f, _, _)| f == file)
            {
                result.file_count += 1;
            }
            result.block_count += 1;
            added.push(&link.caller);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        for (file, text) in [
            ("delivery.py", "def deliver():\n    return 42\n".into()),
            (
                "app.py",
                format!(
                    "from .delivery import deliver as ship\n{}def checkout():\n    return ship()\n",
                    "# padding\n".repeat(400)
                ),
            ),
            (
                "other.py",
                "def unrelated(obj):\n    return obj.deliver()\n".into(),
            ),
            ("test_double.py", "def deliver():\n    return -1\n".into()),
        ] {
            fs::write(dir.path().join(file), text).unwrap();
        }
        let ws = Workspace::open(
            dir.path(),
            None,
            &[
                "app.py".into(),
                "delivery.py".into(),
                "other.py".into(),
                "test_double.py".into(),
            ],
        )
        .unwrap();
        (dir, ws)
    }
    fn pick(file: &str, name: &str) -> Selection {
        Selection {
            file: file.into(),
            symbols: vec![name.into()],
            ..Default::default()
        }
    }
    const TASK: &str = "调整配送方式并同步接入处";
    fn compare(ws: &Workspace, task: &str, sel: &[Selection]) -> (String, String) {
        let a = ws.briefing(task, &[]);
        let b = ws.edit_briefing(task, &[]);
        assert_eq!(a.text, b.text);
        let base = ws.assemble_focused(sel, &[], &a.evidence).unwrap().text;
        let pilot = ws
            .assemble_for_edit(sel, &[], &b.evidence, &b.edit_links)
            .unwrap()
            .text;
        assert!(pilot.starts_with(&base));
        assert!(pilot.len() <= base.len() + MAX_EXTRA);
        (base, pilot)
    }
    #[test]
    fn forge_only_missing_alias_caller() {
        let (dir, ws) = fixture();
        let target = pick("delivery.py", "deliver");
        let (base, pilot) = compare(&ws, TASK, std::slice::from_ref(&target));
        assert!(!base.contains("return ship()"));
        assert!(pilot.contains("return ship()"), "{pilot}");
        assert!(!pilot.contains("obj.deliver()") && !pilot.contains("return -1"));
        let cost = |offset, limit| {
            crate::lyra::read::read(dir.path(), "app.py", offset, limit, false).unwrap()[0]["text"]
                .as_str()
                .unwrap()
                .len()
        };
        println!(
            "fixed selector: baseline={} pilot={} narrow_read={} file_read={}",
            base.len(),
            pilot.len(),
            cost(Some(402), Some(2)),
            cost(None, None)
        );
        for task in [TASK, "更新配送方式及调用链"] {
            let (base, pilot) = compare(&ws, task, &[target.clone(), pick("app.py", "checkout")]);
            assert_eq!(pilot, base);
        }
    }
    #[test]
    fn forge_skip_stale_endpoints() {
        for changed in ["app.py", "delivery.py"] {
            let (dir, ws) = fixture();
            let b = ws.edit_briefing(TASK, &[]);
            assert!(!b.edit_links.is_empty());
            fs::write(dir.path().join(changed), "# newer\n").unwrap();
            let result = ws.assemble_for_edit(
                &[pick("delivery.py", "deliver")],
                &[],
                &b.evidence,
                &b.edit_links,
            );
            if let Ok(result) = result {
                assert!(!result.text.contains(HEADING));
            }
        }
    }
    #[test]
    fn forge_respects_room_and_primary() {
        let (_dir, ws) = fixture();
        let b = ws.edit_briefing(TASK, &[]);
        assert!(!b.edit_links.is_empty());
        assert!(requested_callers(
            &b.edit_links,
            &HashMap::from([("delivery.py".into(), vec![(1, 1)])])
        )
        .is_empty());
        let sel = pick("delivery.py", "deliver");
        let mut result = ws.assemble_focused(&[sel], &[], &b.evidence).unwrap();
        result.text = "a".repeat(MAX_ASSEMBLED_BYTES - 4);
        ws.append_edit_context(
            &mut result,
            &[("delivery.py".into(), vec![(1, 2)])],
            &b.edit_links.iter().collect::<Vec<_>>(),
        );
        assert_eq!(result.text.len(), MAX_ASSEMBLED_BYTES - 4);
    }

    #[test]
    fn forge_skips_scoped_delivery_and_caps_growth() {
        let (dir, _) = fixture();
        let cap = Arc::new(crate::lyra::read::AdvisorRoot::select(dir.path()).unwrap());
        let files = ["app.py".into(), "delivery.py".into()];
        let ws = Workspace::open_scoped(cap, None, &files).unwrap();
        assert!(ws.edit_briefing(TASK, &[]).edit_links.is_empty());

        let mut src = "from .delivery import deliver as ship\n".to_string();
        for n in 0..8 {
            src.push_str(&format!("def entry_{n}():\n    return ship()\n"));
        }
        fs::write(dir.path().join("app.py"), src).unwrap();
        let ws = Workspace::open(dir.path(), None, &files).unwrap();
        let (base, pilot) = compare(&ws, TASK, &[pick("delivery.py", "deliver")]);
        assert_eq!(
            pilot[base.len()..].matches("return ship()").count(),
            MAX_CALLERS
        );
    }

    #[test]
    fn forge_no_expansion_for_ambiguous_or_long_callers() {
        for src in [
            "def checkout():\n    return ship()\ndef checkout():\n    return ship()\n".into(),
            format!(
                "def checkout():\n{}    return ship()\n",
                "    do_work()\n".repeat(25)
            ),
            format!(
                "def checkout():\n    #{}\n    return ship()\n",
                "中".repeat(750)
            ),
        ] {
            let (dir, _) = fixture();
            fs::write(
                dir.path().join("app.py"),
                format!("from .delivery import deliver as ship\n{src}"),
            )
            .unwrap();
            let ws = Workspace::open(dir.path(), None, &[]).unwrap();
            let (base, pilot) = compare(
                &ws,
                "调整 delivery.py 配送方式并同步 app.py 接入处",
                &[pick("delivery.py", "deliver")],
            );
            assert_eq!(base, pilot);
        }
    }
}
