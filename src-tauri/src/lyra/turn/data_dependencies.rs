//! Derive edges from native call inputs, never from message text. The DAG
//! contains positions in this response only. It confers no tool authority.
use super::{parse_step_ref_expr, tool_dependencies};
use serde_json::Value;

// A stable protocol reminder on the first eligible human turn. There is
// no inspection of the request, its keywords, filename or language.
const PROTOCOL: &str = r#"[CTF·工具规则] 本轮按最短可验证路径执行：参数已知直接调工具。查值、原样转写、拼接等机械步骤无需推理，读到即输出；简单计算核对一次即可。不要推测数据含义或反复检查格式。复杂或有歧义时正常分析。
要读 A 中指定字段指向的文件内容，首轮直接一次 read，例如 {"path":"a.ini","follow":"meta.file"}，无需先查 A。并列目标各发一次 read。只问字段值、限制读取范围或字段未知时只读 A。目标路径已知就直接读，不加 follow。只要求值时原样输出。"#;

pub(super) fn explain_once(s: &super::Session, input: &mut Value) {
    if !s.ctf_enabled
        || !s.tools.iter().any(|t| t.name == "read")
        || super::advisor_gate::protected(s)
        || input["role"] != "user"
        || super::advisor_context::host_event(Some(input))
        || input["hostAdvisorInput"]["attachmentsMissing"] == true
        || !matches!(input["content"].as_array().map(Vec::as_slice),Some([part]) if part["type"]=="text" && part.get("novaAttachment").is_none())
        || s.history.items().iter().rev().any(|msg| {
            msg["dynamicPromptAfter"]
                .as_str()
                .is_some_and(|tail| tail.ends_with(PROTOCOL))
        })
    {
        return;
    }
    let old = input["dynamicPromptAfter"].as_str().unwrap_or_default();
    input["dynamicPromptAfter"] = Value::String(if old.is_empty() {
        PROTOCOL.to_owned()
    } else {
        format!("{old}\n{PROTOCOL}")
    });
}

// Same scope for a compact read and an explicit $N.readValue edge.
// The final native batch must be known before any derived path is opened.
pub(super) fn allows_bound_read(
    s: &super::Session,
    calls: &[(String, String, Value)],
    complete: bool,
) -> bool {
    complete
        && s.ctf_enabled
        && !super::advisor_gate::protected(s)
        && matches!(super::advisor_gate::selected_root(s), Ok(None))
        && calls.iter().all(|(_, name, _)| name == "read")
        && s.tools.iter().any(|tool| tool.name == "read")
        && !s.cancelled.load(std::sync::atomic::Ordering::SeqCst)
        && s.steer.lock().unwrap().is_empty()
}

// Only a linear sequence is shorthand. Siblings remain independent calls,
// so a failure in one cannot consume another branch's proof.
fn selectors(input: &Value) -> Option<Vec<String>> {
    let steps = match input {
        Value::String(_) => std::slice::from_ref(input),
        Value::Array(items) if (1..=8).contains(&items.len()) => items.as_slice(),
        _ => return None,
    };
    steps
        .iter()
        .map(|step| {
            let field = step
                .as_str()
                .filter(|s| (1..=256).contains(&s.chars().count()))?;
            Some(match field {
                "." => "readValue".to_string(),
                f if f.starts_with('[') => format!("readValue{f}"),
                _ => format!("readValue.{field}"),
            })
        })
        .collect()
}

// Same native dispatch and scoped directory handle at every hop. Never
// substitute a path from rendered text, history or speculative results.
// The composite receipt does not attest another read of the source.
pub(super) async fn follow(
    s: &super::Session,
    id: &str,
    args: &Value,
    allowed: bool,
) -> super::ToolOutcome {
    use super::{call_tool, text_outcome};
    use crate::lyra::read::binding;
    use serde_json::json;
    let mut current = json!({"path":args["path"]});
    if !allowed
        || !args.as_object().is_some_and(|map| map.len() == 2)
        || !binding::source_candidate(&current)
        || super::value_contains_step_ref(args)
    {
        return text_outcome(
            "follow 仅支持完整的 CTF 纯读取批次，参数为源文件相对路径 path 和字段 follow",
            true,
        );
    }
    let Some(steps) = selectors(&args["follow"]) else {
        return text_outcome("follow 应为字段名或 1 到 8 个逐跳字段", true);
    };
    let (mut receipt, mut proof) =
        binding::capture(true, call_tool(s, id, "read", &current, None, &[])).await;
    if receipt.is_error {
        return receipt;
    }
    let mut trail = current["path"].to_string();
    for step in steps {
        let target = proof
            .filter(|p| {
                p.confirms(
                    &s.cwd,
                    current["path"].as_str().unwrap_or_default(),
                    &receipt.content,
                )
            })
            .and_then(|proof| proof.bind(&step));
        let Some(target) = target else {
            receipt.is_error = true;
            receipt.content.insert(
                0,
                json!({"type":"text","text":format!(
                "未能唯一确定受限目标，已停止。以下仅为 {} 的回执。",current["path"])}),
            );
            return receipt;
        };
        if !s.steer.lock().unwrap().is_empty() {
            return text_outcome("新指令已使 CTF 文件依赖失效", true);
        }
        let dest = json!({"path":target.target()});
        let (next, next_proof) =
            binding::with_target(target, call_tool(s, id, "read", &dest, None, &[])).await;
        if s.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return text_outcome(super::CANCELLED_TEXT, true);
        }
        if !s.steer.lock().unwrap().is_empty() {
            return text_outcome("新指令已使 CTF 文件依赖失效", true);
        }
        if next.is_error {
            // Keep the last verified source separate from the failed hop.
            // A scalar that was already the answer must not require re-reading.
            return text_outcome(
                format!(
                    "跟读 {} 失败：{}\n以下仅为已读取的 {} 原文\n{}",
                    dest["path"],
                    crate::lyra::history::text_content(&Value::Array(next.content)),
                    current["path"],
                    receipt.content[0]["text"].as_str().unwrap_or_default()
                ),
                true,
            );
        }
        current = dest;
        (receipt, proof) = (next, next_proof);
        trail.push_str(" → ");
        trail.push_str(&current["path"].to_string());
    }
    if let Some(text) = receipt.content.first_mut().and_then(|v| v.get_mut("text")) {
        if let Some(body) = text.as_str() {
            *text = Value::String(format!("[read {trail}] 最终文件内容\n{body}"));
        }
    }
    receipt
}

pub(super) fn dependencies(args: &Value, index: usize, ctf: bool) -> Result<Vec<usize>, String> {
    let mut edges = tool_dependencies(args, index)?;
    if !ctf {
        return Ok(edges);
    }
    let Some(fields) = args.as_object() else {
        return Ok(edges);
    };
    let declared = edges.len();
    let mut add = |source: usize| -> Result<(), String> {
        if source >= index {
            return Err("参数只能引用同批更早的调用；本项未执行".into());
        }
        if !edges.contains(&source) {
            if edges.len() >= 64 {
                return Err("调用依赖超过 64 项；本项未执行".into());
            }
            edges.push(source);
        }
        Ok(())
    };
    for (field, val) in fields {
        // Match interpolation's exclusions. Only values are expressions.
        match field.as_str() {
            "_after" | "_when" | "_final_if" | "_hostApprovedConfirmed" => continue,
            _ => visit(val, &mut add)?,
        }
    }
    // Preserve the last explicit predecessor used by an unqualified
    // _when. Never silently move its guard onto a newly inferred input.
    if edges.len() > declared {
        edges.rotate_left(declared);
    }
    Ok(edges)
}

fn visit(value: &Value, add: &mut impl FnMut(usize) -> Result<(), String>) -> Result<(), String> {
    match value {
        Value::Object(fields) => {
            for v in fields.values() {
                visit(v, add)?;
            }
        }
        Value::Array(items) => {
            for v in items {
                visit(v, add)?;
            }
        }
        Value::String(s) => {
            if let Some((index, _)) = parse_step_ref_expr(s) {
                return add(index);
            }
            let mut rest = s.as_str();
            while let Some((_, after)) = rest.split_once("${") {
                let Some((candidate, tail)) = after.split_once('}') else {
                    break;
                };
                let expr = format!("${{{candidate}}}");
                if let Some((index, _)) = parse_step_ref_expr(&expr) {
                    add(index)?;
                    rest = tail;
                } else {
                    rest = after;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn explicit_and_inferred_edges_are_merged_without_prose_or_metadata() {
        let args = json!({"_after":[2],"items":[{"a":"$1.field","b":"${2.other}${3.output}"}],
            "_bind":{"target":"$4.location"},"_final_if":{"reply":"$6.hidden"},"text":"use $6.name literally"});
        let mut edges = dependencies(&args, 5, true).unwrap();
        edges.sort_unstable();
        assert_eq!(edges, [0, 1, 2, 3]);
        assert_eq!(dependencies(&args, 5, false).unwrap(), [1]);
        assert!(dependencies(&json!({"value":"$2.foo"}), 1, true).is_err());
        assert!(dependencies(&json!({"_after":[0],"value":"$1.foo"}), 1, true).is_err());
        assert!(dependencies(&json!({"cmd":"echo ${HOME}"}), 0, true)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn two_reads_feed_a_single_write_using_the_native_interpolator() {
        use crate::lyra::{prompt, tools, turn};
        let dir = tempfile::tempdir().unwrap();
        for file in ["a", "b"] {
            std::fs::write(dir.path().join(file), file).unwrap();
        }
        let mut s = turn::tests::test_session(String::new(), dir.path().to_owned());
        s.shell = Some(prompt::detect_shell());
        s.ctf_enabled = true;
        s.read_only = false;
        s.tools.extend(tools::tool_set(false, false, false));
        let calls = [
            ("a".into(), "read".into(), json!({"path":"a"})),
            ("b".into(), "read".into(), json!({"path":"b"})),
            (
                "c".into(),
                "write".into(),
                json!({"path":"result","content":"${1.text}-${2.text}"}),
            ),
        ];
        let results = turn::run_tools(&mut s, &calls, &mut |_| {}).await;
        assert!(results.iter().all(|r| r["isError"] == false), "{results:?}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("result")).unwrap(),
            "1|a-1|b"
        );
    }
}
