//! Optional release-note metadata. It is never an installation prerequisite.
//! Only the designated, plain author-written Chinese PR summaries are shown.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const MAX_HISTORY: usize = 64 * 1024;
const MAX_ENTRIES: usize = 64;
const MAX_PRS: usize = 32;
const MAX_LINES: usize = 4;
const MAX_LINE: usize = 140;
const MAX_RANGE: u32 = 256;
const MARKER: &str = "<!-- nova-release-notes-v1:";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct History {
    schema_version: u32,
    channel: String,
    version: String,
    source_sha: String,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    version: String,
    source_sha: String,
    from_version: Option<String>,
    from_sha: Option<String>,
    range_complete: bool,
    missing_prs: u32,
    unknown_commits: u32,
    omitted_prs: u32,
    summaries: Vec<Summary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Summary {
    pr: u64,
    lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseNotesView {
    pub covers_installed_version: bool,
    pub entries: Vec<VersionNotes>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionNotes {
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_version: Option<String>,
    pub range_complete: bool,
    pub missing_prs: u32,
    pub unknown_commits: u32,
    pub omitted_prs: u32,
    pub summaries: Vec<String>,
    pub same_source: bool,
}

fn version(s: &str) -> Option<(u64, u64, u64)> {
    let mut parts = s.split('.');
    let mut part = || {
        let text = parts.next()?;
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) { return None; }
        let value = text.parse::<u64>().ok()?;
        (value <= 9_007_199_254_740_991).then_some(value)
    };
    let result = (part()?, part()?, part()?);
    if parts.next().is_some() { None } else { Some(result) }
}

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn safe_line(s: &str) -> bool {
    let count = s.chars().count();
    let lower = s.to_ascii_lowercase();
    count > 0 && count <= MAX_LINE && s.trim() == s
        && s.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
        && !s.chars().any(|c| c.is_control() || matches!(c, '@' | '<' | '>'))
        && !["http://", "https://", "www.", "```", "]("].iter().any(|bad| lower.contains(*bad))
}

impl History {
    fn valid(&self, channel: &str, latest: &str) -> bool {
        if self.schema_version != 1 || self.channel != channel || self.version != latest
            || !matches!(channel, "develop" | "release") || version(latest).is_none()
            || !valid_sha(&self.source_sha) || self.entries.is_empty() || self.entries.len() > MAX_ENTRIES {
            return false;
        }
        let mut seen = HashSet::new();
        let mut previous: Option<&Entry> = None;
        for entry in &self.entries {
            let Some(v) = version(&entry.version) else { return false; };
            if !valid_sha(&entry.source_sha) || entry.missing_prs > MAX_RANGE
                || entry.unknown_commits > MAX_RANGE || entry.omitted_prs > MAX_RANGE
                || entry.summaries.len() > MAX_PRS {
                return false;
            }
            match (&entry.from_version, &entry.from_sha) {
                (Some(fv), Some(fs)) => {
                    if !version(fv).is_some_and(|n| n < v) || !valid_sha(fs) { return false; }
                }
                (None, None) if !entry.range_complete => {}
                _ => return false,
            }
            if let Some(prior) = previous {
                if entry.from_version.as_deref() != Some(prior.version.as_str())
                    || entry.from_sha.as_deref() != Some(prior.source_sha.as_str()) {
                    return false;
                }
            }
            for summary in &entry.summaries {
                if summary.pr == 0 || summary.pr > 9_007_199_254_740_991 || !seen.insert(summary.pr)
                    || summary.lines.is_empty() || summary.lines.len() > MAX_LINES
                    || !summary.lines.iter().all(|line| safe_line(line)) {
                    return false;
                }
            }
            previous = Some(entry);
        }
        previous.is_some_and(|entry| entry.version == latest && entry.source_sha == self.source_sha)
    }
}

fn parse_history(bytes: &[u8], channel: &str, latest: &str) -> Option<History> {
    if bytes.len() > MAX_HISTORY { return None; }
    let parsed: History = serde_json::from_slice(bytes).ok()?;
    parsed.valid(channel, latest).then_some(parsed)
}

/// Release body marker from the canonical manifest, available in normal REST
/// metadata without another request (also when an update is already staged).
pub(super) fn from_body(body: &str, channel: &str, latest: &str) -> Option<History> {
    if body.len() > MAX_HISTORY * 2 { return None; }
    let (_, tail) = body.split_once(MARKER)?;
    let (encoded, rest) = tail.split_once(" -->")?;
    if rest.contains(MARKER) || encoded.len() > MAX_HISTORY * 4 / 3 + 4 { return None; }
    let bytes = STANDARD.decode(encoded).ok()?;
    parse_history(&bytes, channel, latest)
}

/// Parse notes independently of the existing installer manifest. Malformed
/// optional data never rejects a valid delta/full package description.
pub(super) fn from_manifest(bytes: &[u8], channel: &str, latest: &str) -> Option<History> {
    let parsed: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if parsed["version"] != latest || parsed["channel"] != channel { return None; }
    let notes = parsed.get("releaseNotes")?;
    let data = serde_json::to_vec(notes).ok()?;
    parse_history(&data, channel, latest)
}

pub(super) fn view(history: &History, current: &str, latest: &str) -> Option<ReleaseNotesView> {
    let installed = version(current)?;
    let target = version(latest)?;
    if installed >= target { return None; }
    let entries = history.entries.iter()
        .filter(|entry| version(&entry.version).is_some_and(|v| v > installed && v <= target))
        .map(|entry| VersionNotes {
            version: entry.version.clone(),
            from_version: entry.from_version.clone(),
            range_complete: entry.range_complete,
            missing_prs: entry.missing_prs,
            unknown_commits: entry.unknown_commits,
            omitted_prs: entry.omitted_prs,
            summaries: entry.summaries.iter().flat_map(|s| s.lines.iter().cloned()).collect(),
            same_source: entry.from_sha.as_deref() == Some(entry.source_sha.as_str()),
        })
        .collect::<Vec<_>>();
    if entries.is_empty() { return None; }
    let covers_installed_version = entries.first().and_then(|e| e.from_version.as_deref()) == Some(current);
    Some(ReleaseNotesView { covers_installed_version, entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> serde_json::Value {
        let a = "a".repeat(40); let b = "b".repeat(40); let c = "c".repeat(40);
        json!({"schemaVersion":1,"channel":"develop","version":"0.1.103","sourceSha":c,
            "entries":[
                {"version":"0.1.101","sourceSha":b,"fromVersion":"0.1.100","fromSha":a,
                 "rangeComplete":true,"missingPrs":1,"unknownCommits":0,"omittedPrs":0,
                 "summaries":[{"pr":1,"lines":["修复更新卡片显示"]}]},
                {"version":"0.1.103","sourceSha":c,"fromVersion":"0.1.101","fromSha":b,
                 "rangeComplete":false,"missingPrs":0,"unknownCommits":2,"omittedPrs":0,
                 "summaries":[{"pr":2,"lines":["改善后台任务进度展示"]}]}
            ]})
    }

    #[test]
    fn release_notes_body_and_manifest_same_history_and_scope() {
        let notes = fixture();
        let encoded = STANDARD.encode(serde_json::to_vec(&notes).unwrap());
        let body = format!("仅显示中文\n<!-- {MARKER}{encoded} -->");
        let history = from_body(&body,"develop","0.1.103").unwrap();
        let manifest = json!({"version":"0.1.103","channel":"develop","releaseNotes":notes});
        assert_eq!(from_manifest(&serde_json::to_vec(&manifest).unwrap(),"develop","0.1.103"),Some(history.clone()));
        let whole = view(&history,"0.1.100","0.1.103").unwrap();
        assert!(whole.covers_installed_version);
        assert_eq!(whole.entries.len(),2);
        assert_eq!(whole.entries[0].missing_prs,1);
        assert!(!whole.entries[1].range_complete);
        let one = view(&history,"0.1.101","0.1.103").unwrap();
        assert!(one.covers_installed_version);
        assert_eq!(one.entries[0].summaries,["改善后台任务进度展示"]);
        assert!(!view(&history,"0.1.102","0.1.103").unwrap().covers_installed_version);
        assert!(!view(&history,"0.1.99","0.1.103").unwrap().covers_installed_version);
        assert!(from_body(&body,"release","0.1.103").is_none());
        assert!(from_body(&body,"develop","0.1.104").is_none());
    }

    #[test]
    fn release_notes_bad_or_legacy_data_is_optional() {
        let mut notes = fixture();
        notes["entries"][1]["summaries"][0]["lines"][0] = json!("raw commit abc123");
        let manifest = json!({"version":"0.1.103","channel":"develop","releaseNotes":notes});
        assert!(from_manifest(&serde_json::to_vec(&manifest).unwrap(),"develop","0.1.103").is_none());
        assert!(from_manifest(br#"{"version":"0.1.103","channel":"develop"}"#,"develop","0.1.103").is_none());
        assert!(from_body("## Changes\nRaw commit logs", "develop","0.1.103").is_none());
        let mut gap = fixture();
        gap["entries"][1]["fromVersion"] = json!("0.1.102");
        assert!(parse_history(&serde_json::to_vec(&gap).unwrap(),"develop","0.1.103").is_none());
        let mut dup = fixture();
        dup["entries"][1]["summaries"][0]["pr"] = json!(1);
        assert!(parse_history(&serde_json::to_vec(&dup).unwrap(),"develop","0.1.103").is_none());
    }
}
