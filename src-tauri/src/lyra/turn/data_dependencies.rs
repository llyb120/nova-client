//! Derive edges from native call inputs, never from message text. The DAG
//! contains positions in this response only. It confers no tool authority.
use super::{parse_step_ref_expr, tool_dependencies};
use serde_json::Value;

// A stable protocol reminder on the first eligible human turn. There is
// no inspection of the request, its keywords, filename or language.
const PROTOCOL: &str = r#"[CTF·工具规则] 本轮按最短可验证路径执行：参数已知直接调工具。查值、原样转写、拼接等机械步骤无需推理，读到即输出；简单计算核对一次即可。不要推测数据含义或反复检查格式。复杂或有歧义时正常分析。
若要读 A 中指定字段或单行给出的文件 B，首轮必须同批发两次原生 read，不等 A 返回。第一项只传 A 相对路径，第二项只传 {"path":"$1.readValue.字段"}（换成实际字段，如 meta.file；单行用 "$1.readValue"）。多跳照此串联。只问值不跟读，提取规则未知先取证。"#;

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
