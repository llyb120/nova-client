//! Advisory checkpoints are part of a NEW tool reply only. A signature is
//! a measure of overlap, never a substitute for executing or checking a tool.
use super::*;
use std::collections::{hash_map::DefaultHasher, HashSet};
use std::hash::{Hash, Hasher};

#[derive(Default)]
pub(super) struct Progress {
    seen: HashSet<u64>,
    rounds: usize,
    heavy: usize,
    tokens: u64,
    failed: usize,
    skipped: usize,
    last: usize,
    notices: usize,
    glob_hint: bool,
}

fn signature(line: &str) -> u64 {
    let mut state = DefaultHasher::new();
    line.hash(&mut state);
    state.finish()
}

impl Progress {
    pub(super) fn record(&mut self, s: &Session, calls: &[Call], results: &mut [Value]) {
        if s.max_tool_rounds.is_some()
            || s.cancelled.load(Ordering::SeqCst)
            || !s.steer.lock().unwrap().is_empty()
            || calls.len() != results.len()
            || calls.iter().any(|(id, _, _)| id.starts_with("learn_"))
        {
            return;
        }
        if calls
            .iter()
            .any(|(_, name, _)| !matches!(name.as_str(), "read" | "bash" | "polaris"))
        {
            *self = Self::default();
            return;
        }
        let Some(msg) = s
            .history
            .items()
            .last()
            .filter(|m| m["role"] == "assistant" && m["novaLearn"] != true)
        else {
            return;
        };
        let output = msg["usage"]["output"].as_u64().unwrap_or_default();
        self.rounds += 1;
        self.tokens = self.tokens.saturating_add(output);
        self.heavy += usize::from(output >= 2048);
        let mut current = HashSet::new();
        let mut hint = false;
        let mut pending = false;
        for ((_, name, args), r) in calls.iter().zip(results.iter()) {
            if r["details"]["flowSkipped"] == true {
                self.skipped += 1;
                continue;
            }
            if r["details"]["jobId"].is_number() && r["details"]["exitCode"].is_null() {
                pending = true;
                continue;
            }
            if !tool_succeeded(name, r) {
                self.failed += 1;
            }
            let body = text_content(&r["content"]);
            if !self.glob_hint
                && name == "bash"
                && r["isError"] == true
                && body.contains("os error 123")
                && args["command"]
                    .as_str()
                    .is_some_and(|c| c.contains("rg ") && c.contains('*'))
                && s.shell
                    .as_ref()
                    .is_some_and(|sh| sh.kind == crate::lyra::prompt::ShellKind::PowerShell)
            {
                hint = true;
            }
            // Distinct nontrivial lines. No commands, paths or output in metrics.
            for line in body
                .lines()
                .map(str::trim)
                .filter(|l| (18..=600).contains(&l.len()))
                .take(512)
            {
                if current.len() >= 2048 {
                    break;
                }
                current.insert(signature(line));
            }
        }
        let repeated = current.intersection(&self.seen).count();
        let room = 16384usize.saturating_sub(self.seen.len());
        self.seen.extend(current.iter().copied().take(room));
        if pending
            || tools::pending_bash(&s.session_id).is_some()
            || s.agents
                .as_ref()
                .is_some_and(|a| a.has_pending() || a.has_ready())
        {
            return;
        }
        let Some(parts) = results.last_mut().and_then(|v| v["content"].as_array_mut()) else {
            return;
        };
        if hint {
            self.glob_hint = true;
            parts.push(json!({"type":"text","text":"[Flow] Windows 路径错误 123。若 rg 使用了通配符路径，可传目录并用 -g 指定文件模式。只需补查失败的范围。"}));
        }
        let overlap = repeated >= 3 && repeated * 2 >= current.len();
        let costly = self.heavy >= 2 && self.tokens >= 16_384;
        if self.notices >= 2 || self.rounds - self.last < 6 || !(overlap || costly) {
            return;
        }
        self.last = self.rounds;
        self.notices += 1;
        let mut note = format!(
            "[Flow] 已连续执行 {} 轮工具，失败 {} 项，跳过 {} 项。",
            self.rounds, self.failed, self.skipped
        );
        if overlap {
            note.push_str(&format!(
                "本批抽取的 {} 行中有 {} 行与之前相同。",
                current.len(),
                repeated
            ));
        }
        note.push_str("证据足够就交付。若还有会改变结论的缺口，同轮只补这些证据。区分当前现象与已证实的原因，标明未验证项，不要跳过必要验证。");
        parts.push(json!({"type":"text","text":note}));
        monitor::metric(
            "flow_checkpoint",
            json!({"round":self.rounds,"lines":current.len(),"repeated":repeated,
            "output":self.tokens,"failed":self.failed,"skipped":self.skipped,"costly":costly}),
        );
        self.tokens = 0;
        self.heavy = 0;
    }
}
