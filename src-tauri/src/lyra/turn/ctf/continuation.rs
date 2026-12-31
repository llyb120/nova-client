//! Turn-local observations, never a cache of executable results. Every call
//! still runs and returns its real receipt, including an explicit re-check.
use super::{Call, Session};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

const WINDOW: usize = 24;

#[derive(Default)]
pub(in crate::lyra::turn) struct Observations {
    recent: VecDeque<([u8; 32], [u8; 32])>,
    notified: bool,
}

impl Observations {
    pub(in crate::lyra::turn) fn observe(
        &mut self,
        s: &Session,
        calls: &[Call],
        results: &mut [Value],
    ) {
        if self.notified || calls.is_empty() || calls.len() != results.len() {
            return;
        }
        // Compare only complete observations with identical literal inputs.
        // A $N in another batch has a different meaning. Never suppress
        // effects, treat matching status as evidence, or paste old text.
        let mut previous = Vec::new();
        for ((id, name, args), r) in calls.iter().zip(results.iter()) {
            let readonly = super::super::is_readonly_context_tool(name)
                || super::super::is_speculative_readonly_for(name, args, true)
                || (name == crate::lyra::mcp::TOOL_NAME
                    && super::super::multiline::known_readonly_mcp(&s.mcp_config, args));
            if !readonly
                || r["toolCallId"].as_str() != Some(id)
                || r["toolName"].as_str() != Some(name)
                || !super::tool_succeeded(name, r)
                || r["details"]["skipped"] == true
                || super::super::value_contains_step_ref(args)
                || args.get("_final_if").is_some()
                || args.get("_after").is_some()
                || args.get("_when").is_some()
                || args.get("_bind").is_some()
            {
                self.recent.clear();
                return;
            }
            let Some([part]) = r["content"].as_array().map(Vec::as_slice) else {
                self.recent.clear();
                return;
            };
            let Some(text) = part["text"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 16384)
            else {
                self.recent.clear();
                return;
            };
            if part["type"] != "text" {
                self.recent.clear();
                return;
            }
            let input: [u8; 32] = Sha256::digest(serde_json::to_vec(&(name, args)).unwrap()).into();
            let output: [u8; 32] =
                Sha256::digest(serde_json::to_vec(&(text, &r["details"])).unwrap()).into();
            previous.push((input, output));
        }
        // Only compare against earlier batches. When a value changes, the
        // old value can no longer justify an unchanged observation.
        let repeated = previous.iter().all(|(input, output)| {
            self.recent
                .iter()
                .rev()
                .find(|(key, _)| key == input)
                .is_some_and(|(_, v)| v == output)
        });
        self.recent.extend(previous);
        while self.recent.len() > WINDOW {
            self.recent.pop_front();
        }
        if repeated {
            self.notified = true;
            results.last_mut().unwrap()["builtinSkillHints"]["ctf_observation"] =
                json!("相同参数已重新执行，本批返回的文本与上次一致。沿用仍然成立的结论，只处理剩余缺口或按要求交付。");
        }
    }
}

// Only carry presentation data out of a composite read. A target proof
// must never become a capability for the original source path.
#[derive(Default)]
pub(in crate::lyra::turn) struct ReadPresentation {
    pub(in crate::lyra::turn) answer: Option<String>,
    pub(in crate::lyra::turn) boundary: Option<&'static str>,
}

// Check the native receipt before adding a trail or a failure label. Never
// infer document boundaries from the combined (possibly untrusted) text.
pub(in crate::lyra::turn) fn line_boundary(
    s: &Session,
    args: &Value,
    proof: Option<&crate::lyra::read::binding::ReadProof>,
    parts: &[Value],
) -> Option<&'static str> {
    let [part] = parts else { return None };
    let first = part["text"].as_str()?.lines().next()?;
    let (_, body) = super::projection::numbered(first)?;
    if !body.contains('|') {
        return None;
    }
    let raw = proof?.verified_body(&s.cwd, args["path"].as_str()?, parts)?;
    let mut lines = raw.lines();
    if lines.next() != Some(body) || lines.next().is_some() {
        return None;
    }
    Some(if body.starts_with('|') {
        "仅最左侧的行号和第一个竖线是工具标注。原文以竖线开头，行首连续的竖线只去掉第一个。"
    } else {
        "仅最左侧的行号和第一个竖线是工具标注。其后是原文，保留其中的竖线和所有字符。"
    })
}

// Normalize only the dispatch copy after the whole native batch is known.
// History keeps the provider's actual calls. The shorthand cannot give a
// partial read, mixed batch or ambiguous pair of contracts final authority.
pub(in crate::lyra::turn) fn expand_verbatim(calls: &mut [Call]) {
    let single = calls.len() == 1;
    for (_, name, args) in calls {
        if name != "read" {
            continue;
        }
        let Some(obj) = args.as_object_mut() else {
            continue;
        };
        let Some(flag) = obj.remove("reply_verbatim") else {
            continue;
        };
        if flag != true {
            continue;
        }
        // A model can emit both spellings of the same contract. Only
        // coalesce exact equivalents. Never discard an extra condition
        // and then let the less restrictive shorthand decide the reply.
        let explicit = obj.remove("_final_if");
        if !single || explicit.as_ref().is_some_and(|v| !is_body_contract(v)) {
            continue;
        }
        // A successful source read only certifies the source. Do not
        // mistake an intermediate reference for the user's requested value.
        // Only the final hop may supply the verified, unformatted body.
        if obj.len() == 2
            && obj.get("path").and_then(Value::as_str).is_some()
            && (obj.contains_key("follow") || obj.contains_key("follow_chain"))
        {
            obj.insert(
                "_final_if".into(),
                json!({"when":{"ok":true},"reply":"$1.readBody"}),
            );
        }
    }
}

fn is_body_contract(contract: &Value) -> bool {
    contract.as_object().is_some_and(|m| m.len() == 2)
        && contract.get("when") == Some(&json!({"ok":true}))
        && contract
            .get("reply")
            .and_then(Value::as_str)
            .is_some_and(|v| matches!(v, "$1.readBody" | "${1.readBody}"))
}

// An explicitly requested value can be the final answer. The read adapter
// supplies a verified scalar privately, never a new argument capability or
// a new field in model-visible history.
pub(in crate::lyra::turn) fn asks_for_body(calls: &[Call]) -> bool {
    let [(_, name, args)] = calls else {
        return false;
    };
    name == "read"
        && args.get("_final_if").is_some_and(is_body_contract)
        && args.as_object().is_some_and(|m| {
            m.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "path" | "follow" | "follow_chain" | "_final_if"
                )
            })
        })
}

pub(in crate::lyra::turn) fn scalar(
    s: &Session,
    path: &str,
    result: &crate::lyra::tools::ToolOutcome,
    proof: Option<&crate::lyra::read::binding::ReadProof>,
) -> Option<String> {
    if result.is_error || super::sensitive(path) {
        return None;
    }
    let raw = proof?.verified_body(&s.cwd, path, &result.content)?;
    checked_line(path, raw)
}

pub(in crate::lyra::turn) fn checked_line(path: &str, raw: &str) -> Option<String> {
    if super::sensitive(path) {
        return None;
    }
    let line = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    // No interpretation, formatting, truncation or recursive interpolation.
    // Send prose, ambiguous content and potentially sensitive data back
    // through the normal model path.
    if line.is_empty()
        || line.len() > 256
        || super::sensitive(line)
        || !line
            .chars()
            .all(|c| c.is_alphanumeric() || "._-+|".contains(c))
    {
        return None;
    }
    Some(line.to_owned())
}

// Dispatch-only request. No tool text is interpreted as a request to answer.
// Invalid combinations cannot silently fall through to a different finalizer.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::lyra::turn) enum ReadJoin {
    None,
    Reject,
    Files(String),
    Fields(String),
}

impl ReadJoin {
    pub(in crate::lyra::turn) fn take(calls: &mut [Call]) -> Self {
        let mut found = None;
        let mut conflict = false;
        for (i, (_, name, args)) in calls.iter_mut().enumerate() {
            if name == "read" {
                if let Some(v) = args.as_object_mut().and_then(|m| m.remove("reply_join")) {
                    conflict |= found.replace((i, v)).is_some();
                }
            }
        }
        let Some((index, value)) = found else {
            return Self::None;
        };
        let Some(sep) = value.as_str() else {
            return Self::Reject;
        };
        if conflict
            || index + 1 != calls.len()
            || calls.len() > 8
            || sep.len() > 8
            || !sep.chars().all(|c| " ,;:|/+-_，、；：".contains(c))
            || calls.iter().enumerate().any(|(i, (id, name, args))| {
                name != "read"
                    || id.is_empty()
                    || calls[..i].iter().any(|c| c.0 == *id)
                    || super::super::value_contains_step_ref(args)
                    || args["path"].as_str().is_none_or(super::sensitive)
            })
        {
            return Self::Reject;
        }
        if let [(_, _, args)] = calls {
            if args.as_object().is_some_and(|m| m.len() == 2)
                && args["follow_all"]
                    .as_array()
                    .is_some_and(|a| (2..=8).contains(&a.len()))
                && crate::lyra::read::binding::source_candidate(&json!({"path":args["path"]}))
            {
                return Self::Fields(sep.to_owned());
            }
        } else if calls
            .iter()
            .all(|c| crate::lyra::read::binding::source_candidate(&c.2))
        {
            return Self::Files(sep.to_owned());
        }
        Self::Reject
    }
}

// Keep the private wire recorder's credential-prefix checks local to
// direct joins. Check both the individual values and the combined output:
// a prefix may be split between files or created by a separator.
fn credential_prefix(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    // Do not treat ordinary labels like "task-123" as credentials.
    ["sk-", "akia"].iter().any(|prefix| {
        lower
            .match_indices(prefix)
            .any(|(i, _)| i == 0 || !lower.as_bytes()[i - 1].is_ascii_alphanumeric())
    })
}

// Join verified native scalars in declared order, never in completion order.
// Even separately innocuous fragments can form a sensitive value together.
pub(in crate::lyra::turn) fn join_values(
    parts: impl Iterator<Item = Option<String>>,
    sep: &str,
) -> Option<String> {
    let parts = parts.collect::<Option<Vec<_>>>()?;
    if !(2..=8).contains(&parts.len()) || parts.iter().any(|p| credential_prefix(p)) {
        return None;
    }
    let answer = parts.join(sep);
    (answer.len() <= 1024 && !super::sensitive(&answer) && !credential_prefix(&answer))
        .then_some(answer)
}

pub(in crate::lyra::turn) fn join_files(
    s: &Session,
    calls: &[Call],
    receipts: &[Value],
    proofs: &[Option<crate::lyra::read::binding::ReadProof>],
    sep: &str,
) -> Option<String> {
    if calls.len() != receipts.len() || receipts.len() != proofs.len() {
        return None;
    }
    join_values(
        calls
            .iter()
            .zip(receipts)
            .zip(proofs)
            .map(|((call, r), p)| {
                let path = call.2["path"].as_str()?;
                let raw = p
                    .as_ref()?
                    .verified_body(&s.cwd, path, r["content"].as_array()?)?;
                checked_line(path, raw)
            }),
        sep,
    )
}
