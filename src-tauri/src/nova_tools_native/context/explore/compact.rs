//! Choose verbatim windows within the MCP byte limit, keeping the full range in the source map.
use super::*;

pub(super) struct Focus {
    terms: Vec<String>,
    plan: RetrievalPlan,
}

impl Focus {
    pub(super) fn new(task: &str) -> Self {
        static TERM: OnceLock<Regex> = OnceLock::new();
        let mut terms = TERM
            .get_or_init(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]{2,}").unwrap())
            .find_iter(task)
            .map(|m| m.as_str().to_ascii_lowercase())
            .filter(|t| !stop_word(t))
            .take(16)
            .collect::<Vec<_>>();
        let plan = retrieval_plan(task);
        for (enabled, words) in [
            (
                plan.errors || task.contains("降级"),
                &["error", "err(", "catch", "fallback", "reject"][..],
            ),
            (plan.config, &["config", "option", "setting"][..]),
            (plan.state, &["state", "cache", "session", "lock"][..]),
            (
                task.contains("思考") || task.contains("推理"),
                &["thinking", "reasoning", "effort"][..],
            ),
        ] {
            if enabled {
                terms.extend(words.iter().copied().map(String::from));
            }
        }
        terms.sort();
        terms.dedup();
        Self { terms, plan }
    }

    fn score(&self, line: &str) -> usize {
        let lower = line.to_ascii_lowercase();
        let mut score = self
            .terms
            .iter()
            .filter(|t| lower.contains(t.as_str()))
            .map(|t| t.len().min(24))
            .sum::<usize>();
        if self.plan.errors && lower.contains("return ") {
            score += 2;
        }
        if lower.trim_start().starts_with("//") {
            score /= 2;
        }
        score
    }

    /// In a long block keep its signature and up to two non-overlapping high-value sites.
    /// The focus line in each window must survive even when its neighbors do not fit.
    pub(super) fn windows(
        &self,
        lines: &[String],
        start: usize,
        end: usize,
        budget: usize,
        preferred: &[(usize, usize)],
    ) -> Vec<(usize, usize, usize)> {
        // A short, complete definition beats excerpts. Let bytes, not a fixed line cutoff,
        // decide whether even a 50- or 100-line function can be sent in full.
        if formatted_size(lines, start, end) <= budget {
            return vec![(start, end, start)];
        }
        let mut hits = (start + 1..=end)
            .filter_map(|n| {
                let score = self.score(&lines[n - 1]);
                (score > 0).then_some((score, n))
            })
            .collect::<Vec<_>>();
        hits.sort_by_key(|&(score, n)| (std::cmp::Reverse(score), n));
        // Merging a named definition with the selector's precise lines must not erase
        // that location. Reserve a window for each short selection before lexical hits.
        let mut centers = Vec::new();
        for &(lo, hi) in preferred {
            if lo < start || hi > end || hi - lo >= COMPACT_MAX_INLINE_BLOCK_LINES {
                continue;
            }
            let n = lo + (hi - lo) / 2;
            if centers.iter().all(|&c| n.abs_diff(c) > 16) {
                centers.push(n);
                if centers.len() == 2 {
                    break;
                }
            }
        }
        for (_, n) in hits {
            if centers.len() >= 2 {
                break;
            }
            if centers.iter().all(|&c| n.abs_diff(c) > 16) {
                centers.push(n);
            }
        }
        if centers.is_empty() {
            if end - start < COMPACT_MAX_INLINE_BLOCK_LINES {
                return vec![(start, end, start)];
            }
            return vec![(start, start + 25, start), (end - 17, end, end)];
        }
        centers.sort_unstable();
        let mut ranges = Vec::new();
        let head_end = (start + 6).min(centers[0].saturating_sub(7));
        if head_end >= start {
            ranges.push((start, head_end, start));
        }
        for n in centers {
            let lo = n.saturating_sub(6).max(start);
            ranges.push((lo, (n + 10).min(end), n));
        }
        ranges
    }
}

pub(super) fn formatted_size(lines: &[String], start: usize, end: usize) -> usize {
    (start..=end)
        .map(|n| n.ilog10() as usize + 3 + lines[n - 1].len())
        .sum()
}

pub(super) fn write_window(
    text: &mut String,
    file: &str,
    lines: &[String],
    (start, end, center): (usize, usize, usize),
    budget: usize,
) -> usize {
    let header = |a, b| format!("\n## {file}:{a}-{b}\n");
    let size = |n: usize| n.ilog10() as usize + 3 + lines[n - 1].len();
    let (mut lo, mut hi) = (center, center);
    let mut used = size(center);
    if used + header(lo, hi).len() > budget {
        return 0;
    }
    while lo > start || hi < end {
        let before = lo > start && used + size(lo - 1) + header(lo - 1, hi).len() <= budget;
        if before {
            lo -= 1;
            used += size(lo);
        }
        let after = hi < end && used + size(hi + 1) + header(lo, hi + 1).len() <= budget;
        if after {
            hi += 1;
            used += size(hi);
        }
        if !before && !after {
            break;
        }
    }
    text.push_str(&header(lo, hi));
    for n in lo..=hi {
        text.push_str(&format!("{n}|{}\n", lines[n - 1]));
    }
    hi - lo + 1
}
