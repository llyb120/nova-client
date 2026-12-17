//! Narrow inventories by exact intersections, never by arbitrary file rank.
//! No filesystem scan, prompt classifier, persisted vocabulary or extra model.
use super::*;
use std::path::Path;

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|w| (5..=80).contains(&w.len()) && w.chars().any(char::is_alphabetic))
}

#[derive(Default)]
pub(super) struct Links(BTreeSet<String>);

impl Links {
    pub(super) fn remember(&mut self, text: &str) {
        for word in words(text) {
            if self.0.len() == 4096 {
                break;
            }
            if !self.0.contains(word) {
                self.0.insert(word.to_owned());
            }
        }
    }

    // A token must occur in an actual read, the pattern AND a numbered
    // result. Ambiguous occurrences can only resolve to a single file in
    // an already opened directory. Never expand an entire inventory.
    pub(super) fn focus(
        &self,
        pattern: &str,
        hits: &[(String, usize, String)],
        seen: &BTreeMap<String, Vec<(usize, usize)>>,
    ) -> BTreeSet<String> {
        let keys: BTreeSet<_> = words(pattern)
            .filter(|k| self.0.contains(*k))
            .take(64)
            .collect();
        let mut by_key: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for (path, _, body) in hits {
            for key in words(body).filter(|k| keys.contains(k)) {
                by_key.entry(key).or_default().insert(path);
            }
        }
        let mut files = BTreeSet::new();
        let parents: BTreeSet<_> = seen.keys().filter_map(|p| Path::new(p).parent()).collect();
        for paths in by_key.values() {
            let mut selected = paths.iter().copied().filter(|p| {
                paths.len() == 1
                    || Path::new(p)
                        .parent()
                        .is_some_and(|d| !d.as_os_str().is_empty() && parents.contains(d))
            });
            if let (Some(path), None) = (selected.next(), selected.next()) {
                files.insert(path.to_owned());
            }
        }
        files
    }
}
