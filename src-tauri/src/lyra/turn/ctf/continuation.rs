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

// Preserve the original receipt for UI, provenance and dependent calls.
// Disambiguate the display delimiter from any literal occurrences in the body.
// Never copy untrusted document text into scheduler instructions.
pub(in crate::lyra::turn) fn mark_line_boundary(
    s: &Session,
    args: &Value,
    proof: &crate::lyra::read::binding::ReadProof,
    receipt: &mut Value,
) {
    let Some(path) = args["path"].as_str() else {
        return;
    };
    let Some(parts) = receipt["content"].as_array() else {
        return;
    };
    let [part] = parts.as_slice() else { return };
    // Cheap structural filter before matching the evidence a second time.
    let Some(first) = part["text"].as_str().and_then(|text| text.lines().next()) else {
        return;
    };
    let Some((_, body)) = super::projection::numbered(first) else {
        return;
    };
    if !body.contains('|') || receipt["isError"] != false {
        return;
    }
    let Some(raw) = proof.verified_body(&s.cwd, path, parts) else {
        return;
    };
    if raw.lines().count() == 1 && raw.lines().next() == Some(body) {
        let boundary = if body.starts_with('|') {
            "原文以竖线开头，行首连续的竖线只去掉第一个。"
        } else {
            "其后是原文，保留其中的竖线和所有字符。"
        };
        receipt["builtinSkillHints"]["ctf_line_boundary"] =
            json!(format!("仅最左侧的行号和第一个竖线是工具标注。{boundary}"));
    }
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
