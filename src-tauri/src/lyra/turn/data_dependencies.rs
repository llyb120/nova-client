//! Derive edges from native call inputs, never from message text. The DAG
//! contains positions in this response only. It confers no tool authority.
use super::{parse_step_ref_expr, tool_dependencies};
use serde_json::Value;

// A stable protocol reminder on the first eligible human turn. There is
// no inspection of the request, its keywords, filename or language.
const PROTOCOL: &str = r#"[CTF·工具规则] 参数已知直接调工具，未知分支等回执。查值、原样转写、拼接等机械步骤无需推理，读到即按指定格式输出。只要值就只给值，分隔符照写，不额外加空格或说明。简单计算核对一次即可，不反复推演已知结论。复杂或有歧义时正常分析。
要读 A 中指定字段指向的目标文件，首轮直接一次 read，无需先查 A。例：{"path":"a.ini","follow":"meta.file","reply_verbatim":true}。follow 填字段名，A 本身只写了文件名时填 "."。只在原样交付跟读目标的单行值时加 reply_verbatim。并列字段用 follow_all，逐跳用 follow_chain。只拼接单行原值时在最后一个 read 或 follow_all 用 reply_join 指定分隔符（可为空串）。只问源值、限制范围或字段未知时只读 A。"#;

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

// A condition describes an upstream result, not the consuming tool.
// Keep the complete schema for open-ended producers and mutable tool sets.
// Runtime validation is always performed by evaluate_when_guard_with_evidence.
pub(super) fn guard_schema(tools: &[super::Tool]) -> Value {
    use serde_json::json;
    let open = tools
        .iter()
        .any(|t| t.name == crate::lyra::mcp::TOOL_NAME || t.name == "switch_scene");
    let mut fields = json!({
        "ok":{"type":"boolean"},
        "from":{"type":"integer","minimum":1},
        "changed":{"type":"boolean"},
        "textContains":{"type":"string"},
        "notTextContains":{"type":"string"}
    });
    if open || tools.iter().any(|t| super::screen_tool(t.name)) {
        fields["handoff"] = json!({"type":["boolean","string"]});
        fields["urlContains"] = json!({"type":"string"});
        fields["windowContains"] = json!({"type":"string"});
        fields["hasClipboard"] = json!({"type":"boolean"});
    }
    if open
        || tools
            .iter()
            .any(|t| matches!(t.name, "bash" | "bash_input" | "bash_poll"))
    {
        fields["exitCode"] = json!({"type":"integer"});
        fields["stdoutContains"] = json!({"type":"string"});
    }
    json!({"type":"object","properties":fields,"additionalProperties":false})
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

// Use the same predicate at speculation, dispatch and history projection.
pub(in crate::lyra::turn) fn has_follow(args: &Value) -> bool {
    ["follow", "follow_all", "follow_chain"]
        .iter()
        .any(|k| args.get(*k).is_some())
}

// Preserve the original meaning of follow arrays in recorded calls. New
// schemas have distinct names so we never have to guess from file contents.
fn follow_fields(args: &Value) -> Option<(bool, Vec<String>)> {
    if let Some(input) = args.get("follow") {
        return Some((false, selectors(input)?));
    }
    let all = args.get("follow_all").is_some();
    let input = &args[if all { "follow_all" } else { "follow_chain" }];
    input.as_array()?;
    Some((all, selectors(input)?))
}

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

fn interrupted(s: &super::Session) -> Option<super::ToolOutcome> {
    if s.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
        return Some(super::text_outcome(super::CANCELLED_TEXT, true));
    }
    if !s.steer.lock().unwrap().is_empty() {
        return Some(super::text_outcome("新指令已使 CTF 文件依赖失效", true));
    }
    None
}

// A fork resolves every selector against the same attested source. Native
// reads overlap within the batch budget, while receipts retain input order.
// A failed sibling cannot substitute its output for another sibling's input.
async fn follow_all(
    s: &super::Session,
    id: &str,
    args: &Value,
    proof: &crate::lyra::read::binding::ReadProof,
    steps: Vec<String>,
    width: usize,
    join: Option<&str>,
    presentation: &mut super::ctf::continuation::ReadPresentation,
) -> super::ToolOutcome {
    use crate::lyra::read::binding;
    use futures_util::{stream, StreamExt};
    use serde_json::json;
    let reads = steps
        .into_iter()
        .enumerate()
        .map(|(n, selector)| async move {
            if let Some(stop) = interrupted(s) {
                return (stop, None);
            }
            let field = &args["follow_all"][n];
            let Some(target) = proof.bind(&selector) else {
                return (
                    super::text_outcome(format!("[{field}] 未能唯一确定受限目标"), true),
                    None,
                );
            };
            let dest = json!({"path":target.target()});
            let target_path = target.target().to_owned();
            let part_id = format!("{id}-{}", n + 1);
            let (result, target_proof) = binding::with_target(
                target,
                super::call_tool(s, &part_id, "read", &dest, None, &[]),
            )
            .await;
            if !result.is_error {
                if let Some(body) = target_proof
                    .as_ref()
                    .and_then(|p| p.verified_body(&s.cwd, dest["path"].as_str()?, &result.content))
                {
                    // A literal "1|..." on a fresh line is indistinguishable
                    // from a display prefix. Quote the entire value so embedded
                    // newlines, labels and separators remain data.
                    let scalar = join
                        .and_then(|_| super::ctf::continuation::checked_line(&target_path, body));
                    return (
                        super::text_outcome(
                            format!(
                            "[read {field} → {}] 原文字符串（含文件行尾，取行值时不含行尾）= {}",
                            dest["path"], json!(body)
                        ),
                            false,
                        ),
                        scalar,
                    );
                }
            }
            let label = if result.is_error { "失败" } else { "内容" };
            let text = crate::lyra::history::text_content(&Value::Array(result.content));
            (
                super::text_outcome(
                    format!("[read {field} → {}] {label}\n{text}", dest["path"]),
                    result.is_error,
                ),
                None,
            )
        });
    let mut parts = stream::iter(reads)
        .buffered(width)
        .collect::<Vec<_>>()
        .await;
    if let Some(stop) = interrupted(s) {
        return stop;
    }
    let mut out = super::ToolOutcome {
        content: Vec::new(),
        details: None,
        is_error: false,
    };
    let answer = join.and_then(|sep| {
        super::ctf::continuation::join_values(parts.iter_mut().map(|(_, value)| value.take()), sep)
    });
    for (part, _) in parts {
        out.is_error |= part.is_error;
        out.content.extend(part.content);
    }
    let before = answer.as_ref().map(|_| out.content.clone());
    let receipt = crate::lyra::tools::govern(out, "read", id, s.archive_dir.as_deref());
    if !receipt.is_error && before.as_ref() == Some(&receipt.content) {
        presentation.answer = answer;
    }
    receipt
}

// Same native dispatch and scoped directory handle at every hop. Never
// substitute a path from rendered text, history or speculative results.
// The composite receipt does not attest another read of the source.
pub(super) async fn follow(
    s: &super::Session,
    id: &str,
    args: &Value,
    width: usize,
    want_body: bool,
    join: Option<&str>,
    presentation: &mut super::ctf::continuation::ReadPresentation,
) -> super::ToolOutcome {
    use super::{call_tool, text_outcome};
    use crate::lyra::read::binding;
    use serde_json::json;
    let mut current = json!({"path":args["path"]});
    if width == 0
        || !args.as_object().is_some_and(|map| map.len() == 2)
        || !binding::source_candidate(&current)
        || super::value_contains_step_ref(args)
    {
        return text_outcome(
            "follow 仅支持完整的 CTF 纯读取批次，仅传 path 和一种跟读参数",
            true,
        );
    }
    let Some((all, steps)) = follow_fields(args) else {
        return text_outcome(
            "单项传 follow，并列传 follow_all，逐跳传 follow_chain，列表限 1 到 8 项",
            true,
        );
    };
    let (mut receipt, mut proof) =
        binding::capture(true, call_tool(s, id, "read", &current, None, &[])).await;
    if receipt.is_error {
        return receipt;
    }
    if all {
        let Some(source) = proof.as_ref().filter(|p| {
            p.confirms(
                &s.cwd,
                current["path"].as_str().unwrap_or_default(),
                &receipt.content,
            )
        }) else {
            receipt.is_error = true;
            receipt.content.insert(
                0,
                json!({"type":"text","text":"无完整来源证据，未跟读。以下仅为源文件回执。"}),
            );
            return receipt;
        };
        return follow_all(s, id, args, source, steps, width, join, presentation).await;
    }
    let mut trail = current["path"].to_string();
    for step in steps {
        let target = proof
            .as_ref()
            .filter(|p| {
                p.confirms(
                    &s.cwd,
                    current["path"].as_str().unwrap_or_default(),
                    &receipt.content,
                )
            })
            .and_then(|proof| proof.bind(&step));
        let Some(target) = target else {
            presentation.boundary = super::ctf::continuation::line_boundary(
                s,
                &current,
                proof.as_ref(),
                &receipt.content,
            );
            receipt.is_error = true;
            receipt.content.insert(
                0,
                json!({"type":"text","text":format!(
                "未能唯一确定受限目标，已停止。以下仅为 {} 的回执。",current["path"])}),
            );
            return receipt;
        };
        if let Some(stop) = interrupted(s) {
            return stop;
        }
        let dest = json!({"path":target.target()});
        let (next, next_proof) =
            binding::with_target(target, call_tool(s, id, "read", &dest, None, &[])).await;
        if let Some(stop) = interrupted(s) {
            return stop;
        }
        if next.is_error {
            presentation.boundary = super::ctf::continuation::line_boundary(
                s,
                &current,
                proof.as_ref(),
                &receipt.content,
            );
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
    if want_body {
        presentation.answer = super::ctf::continuation::scalar(
            s,
            current["path"].as_str().unwrap_or_default(),
            &receipt,
            proof.as_ref(),
        );
    }
    if presentation.answer.is_none() {
        presentation.boundary =
            super::ctf::continuation::line_boundary(s, &current, proof.as_ref(), &receipt.content);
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
    // A qualified condition is itself a consumer even when it reads no
    // value into the tool arguments. Never override an explicit order.
    if declared == 0 {
        if let Some(n) = args.pointer("/_when/from").and_then(Value::as_u64) {
            let source = usize::try_from(n)
                .ok()
                .and_then(|n| n.checked_sub(1))
                .ok_or("_when.from 必须指向同批更早的调用")?;
            add(source)?;
        }
    }
    for (field, val) in fields {
        // Match interpolation's exclusions. Only values are expressions.
        match field.as_str() {
            "_after" | "_when" | "_final_if" | "_hostApprovedConfirmed" => continue,
            _ => visit(val, &mut add)?,
        }
    }
    // Object iteration order must never choose which of several
    // inferred results controls an unqualified condition.
    if declared == 0
        && edges.len() > 1
        && args["_when"].is_object()
        && args.pointer("/_when/from").is_none()
    {
        return Err("多个上游结果，请用 _when.from 指明条件来源".into());
    }
    // Preserve the last explicit predecessor used by an unqualified
    // _when. Never silently move its guard onto a newly inferred input.
    if edges.len() > declared {
        edges.rotate_left(declared);
    }
    Ok(edges)
}

// Edge discovery and substitution must recognize exactly the same spans.
// Quotes, shell variables and tool payloads are not evaluated recursively.
pub(super) fn inline_references(input: &str) -> impl Iterator<Item = (usize, &str, usize)> {
    let mut cursor = 0;
    std::iter::from_fn(move || loop {
        let start = cursor + input[cursor..].find("${")?;
        cursor = start + 2;
        let end = cursor + input[cursor..].find('}')? + 1;
        let expr = &input[start..end];
        if let Some((index, _)) = parse_step_ref_expr(expr) {
            cursor = end;
            return Some((start, expr, index));
        }
    })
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
            for (_, _, index) in inline_references(s) {
                add(index)?;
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

    #[test]
    fn arbitrary_tool_inputs_join_typed_values_text_and_conditions() {
        use crate::lyra::turn::{resolve_chained_call_for, ChainedCallGate};
        use std::sync::atomic::AtomicBool;
        let args = json!({
            "parts":[{"key":"$1.rows[1].key","tokens":"$1.rows[0].tokens"}],
            "message":"${2.text} (${1.rows.1.key}) ${HOME}",
            "_bind":{"payload":"$1.rows[0]"},
            "_when":{"from":3,"ok":true}
        });
        // Different producers, no file names, no parsed JSON in text.
        let calls = vec![
            ("a".to_owned(), "lookup".to_owned(), json!({})),
            ("b".into(), "preview".into(), json!({})),
            ("c".into(), "check".into(), json!({})),
            ("d".into(), "unrelated".into(), json!({})),
            ("e".into(), "consume".into(), args.clone()),
        ];
        let deps: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(i, c)| dependencies(&c.2, i, true))
            .collect();
        let mut inputs = deps[4].clone().unwrap();
        inputs.sort_unstable();
        assert_eq!(inputs, [0, 1, 2]);
        let mut results = vec![
            Some(json!({"details":{"rows":[{"tokens":[1,2]},{"key":7}]}})),
            Some(json!({"content":[{"type":"text","text":"plain ${4.name}"}]})),
            Some(json!({"details":{"ok":true}})),
            Some(json!({"isError":true})),
            None,
        ];
        let gate = |r: &[Option<Value>]| {
            resolve_chained_call_for(4, &calls, &deps, r, &AtomicBool::new(false), true)
        };
        let ChainedCallGate::Ready(out) = gate(&results) else {
            panic!("ready inputs should join")
        };
        assert_eq!(
            out,
            json!({"parts":[{"key":7,"tokens":[1,2]}],"message":"plain ${4.name} (7) ${HOME}","payload":{"tokens":[1,2]}})
        );
        results[2] = Some(json!({"details":{"ok":false}}));
        assert!(matches!(gate(&results), ChainedCallGate::Skipped(_)));
        results[0] = Some(json!({"isError":true}));
        assert!(matches!(gate(&results), ChainedCallGate::HardBlocked(_)));
    }

    #[test]
    fn inferred_conditions_are_scoped_unambiguous_and_cannot_widen_explicit_guards() {
        let args = json!({"_when":{"from":1,"ok":true}});
        assert_eq!(dependencies(&args, 2, true).unwrap(), [0]);
        assert!(dependencies(&args, 2, false).unwrap().is_empty());
        assert!(dependencies(&args, 0, true).is_err());
        assert!(dependencies(&json!({"_when":{"from":0,"ok":true}}), 2, true).is_err());
        assert!(dependencies(&json!({"a":["$1.a","$2.b"],"_when":{"ok":true}}), 2, true).is_err());
        assert_eq!(
            dependencies(
                &json!({"_after":[1],"value":"$2.a","_when":{"ok":true}}),
                2,
                true
            )
            .unwrap(),
            [1, 0]
        );
        let deps =
            dependencies(&json!({"_after":[2],"_when":{"from":1,"ok":true}}), 2, true).unwrap();
        assert_eq!(deps, [1]);
        assert!(crate::lyra::turn::evaluate_when_guard_for(
            &json!({"from":1,"ok":true}),
            &deps,
            &[None, None],
            true
        )
        .is_err());
        assert!(crate::lyra::turn::evaluate_when_guard_for(
            &json!({"from":1}),
            &[0],
            &[Some(json!({}))],
            true
        )
        .is_err());
    }

    #[test]
    fn typed_indices_are_strict_and_literal_result_keys_win() {
        use crate::lyra::turn::interpolate_step_bindings_for;
        let results = [Some(
            json!({"details":{"values":[[11]],"ids":[3],"ids[0]":91}}),
        )];
        let apply =
            |arg: &str, ctf| interpolate_step_bindings_for(&json!({"in":arg}), &results, 1, ctf);
        assert_eq!(apply("$1.values[0][0]", true).unwrap()["in"], 11);
        assert_eq!(apply("$1.ids[0]", true).unwrap()["in"], 91);
        assert!(apply("$1.values[0][0]", false).is_err());
        for key in [
            "$1.values[-1]",
            "$1.values[0]x",
            "$1.values[2]",
            "$1.values[]",
            "$1.values[*]",
            "$1.values[0",
            "$1.readValue[0]",
        ] {
            assert!(apply(key, true).is_err(), "{key}");
        }
    }

    #[tokio::test]
    async fn conditional_shell_steps_skip_only_the_dependent_branch() {
        use crate::lyra::{prompt, tools, turn};
        let d = tempfile::tempdir().unwrap();
        let mut s = turn::tests::test_session(String::new(), d.path().to_owned());
        s.shell = Some(prompt::detect_shell());
        s.ctf_enabled = true;
        s.read_only = false;
        s.tools.extend(tools::tool_set(false, false, false));
        let calls = [
            ("a".into(), "bash".into(), json!({"command":"echo FIRST"})),
            ("b".into(), "bash".into(), json!({"command":"echo SECOND"})),
            (
                "c".into(),
                "write".into(),
                json!({"path":"bad","content":"x","_when":{"from":1,"exitCode":7}}),
            ),
            (
                "d".into(),
                "write".into(),
                json!({"path":"good","content":"${1.exitCode}-${2.exitCode}","_when":{"from":1,"exitCode":0}}),
            ),
        ];
        let out = turn::run_tools(&mut s, &calls, &mut |_| {}).await;
        assert!(!d.path().join("bad").exists(), "{out:?}");
        assert!(out[2]["details"]["skipped"] == true, "{out:?}");
        assert_eq!(
            std::fs::read_to_string(d.path().join("good"))
                .ok()
                .as_deref(),
            Some("0-0"),
            "{out:?}"
        );
    }

    #[test]
    fn guard_schema_tracks_producers_without_rewriting_tool_specific_contracts() {
        use super::super::Tool;
        let tool = |name: &'static str| Tool {
            name,
            description: String::new(),
            parameters: json!({}),
        };
        for (names, screen, shell) in [
            (vec![tool("read")], false, false),
            (vec![tool("bash_poll")], false, true),
            (vec![tool("browser_view")], true, false),
            (vec![tool(crate::lyra::mcp::TOOL_NAME)], true, true),
            (vec![tool("switch_scene")], true, true),
        ] {
            let schema = guard_schema(&names);
            let props = &schema["properties"];
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(props["from"]["minimum"], 1);
            assert_eq!(props["textContains"]["type"], "string");
            assert_eq!(props.get("handoff").is_some(), screen);
            assert_eq!(props.get("windowContains").is_some(), screen);
            assert_eq!(props.get("exitCode").is_some(), shell);
            assert_eq!(props.get("stdoutContains").is_some(), shell);
        }
    }
}
