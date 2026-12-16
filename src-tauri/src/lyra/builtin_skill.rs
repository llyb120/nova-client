//! Keep callable schemas stable. Append the detailed reference once to the
//! result batch which first needed it, never to the system prompt or tool list.
use super::{prompt, tools::Tool};
use serde_json::{Map, Value};

#[derive(Clone, Copy, PartialEq)]
enum Skill {
    Chrome,
    Cua,
}

impl Skill {
    fn id(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Cua => "cua",
        }
    }

    fn definitions(self) -> Vec<&'static Value> {
        match self {
            Self::Chrome => crate::browser::tools::definitions().iter().collect(),
            Self::Cua => crate::jianlai_tools::definitions(),
        }
    }

    fn rules(self, desktop: bool) -> String {
        match self {
            Self::Chrome => {
                let rules = crate::browser::tools::RULES;
                let scoped = if desktop {
                    format!("{rules}\n{}", prompt::CROSS_TOOL_HANDOFF_RULES)
                } else {
                    rules
                        .replace("（原生桌面对话框与应用用 Cua 桌面工具）", "")
                        .replace(
                            "（触发系统原生框时按 delta.handoff 切 get_window_state / list_windows）",
                            "",
                        )
                };
                format!("{scoped}\n{}", prompt::SCREENSHOT_RULES)
            }
            Self::Cua => format!(
                "{}\n{}",
                crate::jianlai_tools::RULES,
                crate::jianlai::COMPLETION_GUIDANCE
            ),
        }
    }
}

/// Only narrow large optional field sets. Always retain required keys, and
/// leave room for the advanced fields that the original validator accepts.
fn compact_object(schema: &mut Value, keep: &[&str]) {
    let Some(obj) = schema.as_object_mut() else { return };
    let required = obj.get("required").cloned().unwrap_or_default();
    let Some(fields) = obj.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    let before = fields.len();
    fields.retain(|k, field| {
        if !keep.is_empty()
            && !keep.contains(&k.as_str())
            && !required
                .as_array()
                .is_some_and(|keys| keys.iter().any(|key| key == k.as_str()))
        {
            return false;
        }
        if let Some(field) = field.as_object_mut() {
            field.remove("description");
        }
        true
    });
    if fields.len() < before {
        obj.remove("additionalProperties");
    }
}

pub(super) fn entry(def: &'static Value) -> Tool {
    let name = def["name"].as_str().expect("bundled tool name");
    let mut parameters = def["parameters"].clone();
    let experience = matches!(name, "browser_experience" | "jianlai_experience");
    compact_object(
        &mut parameters,
        if experience {
            &["routeId", "params", "snapshotId"]
        } else {
            &[]
        },
    );
    // Cua run_steps has its own native {tool, args, wait_for, expect, ...}
    // schema. Never infer a step format from an array named "steps".
    if name == "browser_act" {
        if let Some(step) = parameters.pointer_mut("/properties/steps/items") {
            compact_object(
                step,
                &[
                    "op", "id", "x", "y", "target", "text", "key", "clear", "submit", "dy", "dx",
                ],
            );
        }
    }
    let description = match name {
        "browser_act" => "浏览器批操作，每步用 op 和 id、target 或 x/y。自动等待稳定并返回最新视图。",
        "browser_experience" | "jianlai_experience" => {
            "按 scope 和 task 检索经验，保存脱敏步骤、回放或反馈。"
        }
        "get_window_state" => {
            "观察窗口，按 query 查控件，截图传 include_screenshot=true。保留 snapshot_id 和 capture_id。"
        }
        "run_steps" => {
            r#"批量桌面动作，传 pid、window_id、steps 和 observe={}。每步如 {"tool":"click","args":{"element_token":"s1:3"}}，遇错即停。"#
        }
        "run_script" => "在 Cua 沙箱中运行包含条件或循环的 JavaScript。限定目标并核对结果。",
        "cua_driver" => {
            r#"调用其他 Cua 原生工具。tool="list" 列举，tool="describe" 配 args={"name":"zoom"} 查定义。"#
        }
        _ => def["description"].as_str().expect("bundled tool description"),
    };
    Tool {
        name,
        description: description.into(),
        parameters,
    }
}

// Chrome still emits the legacy target for native dialogs, with a Cua
// suggestedCall. Do not infer handoffs from arbitrary page text.
fn desktop_handoff(result: &Value) -> bool {
    // Most browser calls have no handoff. Avoid re-parsing an entire DOM
    // observation (and cloning its details) on each such call.
    if result.pointer("/details/delta/handoff").is_none()
        && result.pointer("/details/handoff").is_none()
        && !result["content"].as_array().into_iter().flatten().any(|part| {
            part["text"]
                .as_str()
                .is_some_and(|text| text.contains("\"handoff\""))
        })
    {
        return false;
    }
    let payload = super::turn::extract_tool_payload(result);
    [&payload["delta"]["handoff"], &payload["handoff"]]
        .iter()
        .any(|handoff| {
            matches!(handoff["target"].as_str(), Some("jianlai" | "cua"))
                || (handoff["target"].is_null()
                    && matches!(
                        handoff["suggestedCall"]["tool"].as_str(),
                        Some("get_window_state" | "list_windows")
                    ))
        })
}

// The static declaration already carries types and constraints. Send only
// the omitted branches and descriptions. An extended runtime enum (e.g.
// experience.patch) must not be overwritten by an older base enum.
fn supplement(full: &Value, shown: &Value) -> Option<Value> {
    let mut extra = Map::new();
    for (key, value) in full.as_object()? {
        let part = match shown.get(key) {
            None => value.clone(),
            Some(other) if other == value => continue,
            Some(_) if key == "description" => value.clone(),
            Some(other) => match supplement(value, other) {
                Some(part) => part,
                None => continue,
            },
        };
        extra.insert(key.clone(), part);
    }
    (!extra.is_empty()).then_some(Value::Object(extra))
}

fn reference(skill: Skill, tools: &[Tool], desktop: bool) -> String {
    let mut extra = Map::new();
    for def in skill.definitions() {
        let Some(tool) = tools.iter().find(|t| def["name"] == t.name) else {
            continue;
        };
        let mut detail = Map::new();
        if tool.description != def["description"].as_str().unwrap_or_default() {
            detail.insert("description".into(), def["description"].clone());
        }
        if let Some(params) = supplement(&def["parameters"], &tool.parameters) {
            detail.insert("parameters".into(), params);
        }
        if !detail.is_empty() {
            extra.insert(tool.name.into(), Value::Object(detail));
        }
    }
    format!(
        "[Nova built-in skill: {}]\n{}\n以下仅补充当前工具表中省略的参数与说明。仅在用户授权内操作。\n{}",
        skill.id(),
        skill.rules(desktop),
        Value::Object(extra)
    )
}

/// Use the sent view for deduplication. After compaction evicts a snapshot,
/// the next call (including a validation error) can load the reference again.
pub(super) fn attach(tools: &[Tool], sent: &[Value], results: &mut [Value]) {
    let called = |r: &Value| {
        let name = r["toolName"].as_str()?;
        if r["details"]["skipped"] == true {
            return None;
        }
        tools.iter().find(|t| t.name == name).map(|t| t.name)
    };
    let chrome = |r: &Value| called(r).is_some_and(crate::browser::tools::is_tool);
    let browser_call = results.iter().any(chrome);
    let desktop_call = results
        .iter()
        .any(|r| called(r).is_some_and(crate::jianlai_tools::is_tool));
    if !browser_call && !desktop_call {
        return;
    }

    let desktop = tools.iter().any(|t| crate::jianlai_tools::is_cua(t.name));
    let seen = |skill: Skill| {
        sent.iter()
            .rev()
            .any(|m| m["role"] == "toolResult" && m["builtinSkillHints"][skill.id()].is_string())
    };
    let mut loaded = Map::new();
    let mut load = |skill: Skill| {
        loaded.insert(skill.id().into(), Value::String(reference(skill, tools, desktop)));
    };
    if browser_call && !seen(Skill::Chrome) {
        load(Skill::Chrome);
    }
    if desktop_call || desktop {
        if !seen(Skill::Cua) && (desktop_call || results.iter().any(|r| chrome(r) && desktop_handoff(r))) {
            load(Skill::Cua);
        }
    }
    if !loaded.is_empty() {
        results.last_mut().unwrap()["builtinSkillHints"] = Value::Object(loaded);
    }
}

/// Shared by token accounting and wire serialization. Keep the observation
/// itself untouched for structured parsing, image handling and dependency guards.
pub(super) fn references(message: &Value) -> impl Iterator<Item = &str> {
    message
        .get("builtinSkillHints")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.values())
        .filter_map(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyra::{tokens::TokenCounter, tools::tool_set};
    use serde_json::json;

    fn result(name: &str, payload: Value) -> Value {
        json!({"role":"toolResult","toolName":name,
            "content":[{"type":"text","text":payload.to_string()}]})
    }

    #[test]
    fn first_call_keeps_native_browser_and_cua_parameters() {
        let tools = tool_set(false, false, false);
        for (name, args) in [
            (
                "browser_tabs",
                json!({"action":"open","mode":"real","url":"https://example.org"}),
            ),
            (
                "browser_act",
                json!({"steps":[{"op":"click","id":1},{"op":"type","text":"test"}]}),
            ),
            ("list_windows", json!({"app":"Editor"})),
            (
                "get_window_state",
                json!({"pid":7,"window_id":8,"include_screenshot":true}),
            ),
            (
                "run_steps",
                json!({"pid":7,"window_id":8,"delivery_mode":"background","observe":{},
                "steps":[{"tool":"click","args":{"element_token":"s1:3"},"wait_for":{},"expect":[{}],"timeout_ms":500}]}),
            ),
            ("run_script", json!({"script":"return 1"})),
            ("cua_driver", json!({"tool":"describe","args":{"name":"zoom"}})),
            (
                "jianlai_experience",
                json!({"action":"search","scope":"Editor","task":"open"}),
            ),
        ] {
            let tool = tools.iter().find(|t| t.name == name).unwrap();
            assert_eq!(
                crate::automation_schema::check(&tool.parameters, &args, name).unwrap(),
                args
            );
        }
        let steps = |name| &tools.iter().find(|t| t.name == name).unwrap().parameters["properties"]["steps"];
        let full = crate::jianlai_tools::cua_definitions()
            .iter()
            .find(|def| def["name"] == "run_steps")
            .unwrap();
        assert_eq!(steps("run_steps"), &full["parameters"]["properties"]["steps"]);
        let browser = steps("browser_act");
        assert_eq!(browser["items"]["required"], json!(["op"]));
        assert!(browser["items"]["properties"].get("containerSelector").is_none());
        let advanced = json!({"steps":[{"op":"collect_list","containerSelector":".items"}]});
        crate::browser::tools::validate("browser_act", &advanced).unwrap();
        assert!(
            crate::browser::tools::validate("browser_act", &json!({"steps":[{"op":"click","bogus":0}]}))
                .is_err()
        );
    }

    #[test]
    fn deferred_fields_restore_every_original_schema_without_repeating_the_tool_table() {
        fn merge(base: &mut Value, patch: &Value) {
            if let (Some(base), Some(patch)) = (base.as_object_mut(), patch.as_object()) {
                for (key, value) in patch {
                    merge(base.entry(key).or_insert(Value::Null), value);
                }
            } else {
                *base = patch.clone();
            }
        }
        let tools = tool_set(false, false, false);
        for skill in [Skill::Chrome, Skill::Cua] {
            let text = reference(skill, &tools, true);
            let patch: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
            let mut compact = Vec::new();
            for def in skill.definitions() {
                let tool = tools.iter().find(|t| def["name"] == t.name).unwrap();
                let mut shown =
                    json!({"name":tool.name,"description":tool.description,"parameters":tool.parameters});
                compact.push(shown.clone());
                if let Some(extra) = patch.get(tool.name) {
                    merge(&mut shown, extra);
                }
                assert_eq!(&shown, def, "{}", tool.name);
            }
            let full = serde_json::to_vec(&skill.definitions()).unwrap().len();
            let cold = serde_json::to_vec(&compact).unwrap().len();
            assert!(cold < full && patch.to_string().len() < full);
        }
    }

    #[test]
    fn native_dialog_attaches_both_once_at_the_batch_end() {
        let tools = tool_set(false, false, false);
        for handoff in [
            json!({"target":"jianlai","suggestedCall":{"tool":"get_window_state","arguments":{"pid":7,"window_id":8}}}),
            json!({"target":"cua"}),
            json!({"suggestedCall":{"tool":"list_windows","arguments":{}}}),
        ] {
            let call = result("browser_act", json!({"delta":{"handoff":handoff}}));
            let other = result("read", json!({}));
            let mut batch = [call.clone(), other.clone()];
            let before = TokenCounter.count_messages(&batch);
            attach(&tools, std::slice::from_ref(&call), &mut batch);
            assert_eq!(batch[0], call);
            assert_eq!(batch[1]["content"], other["content"]);
            let snapshot = &batch[1]["builtinSkillHints"];
            assert!(snapshot["chrome"]
                .as_str()
                .unwrap()
                .contains(prompt::CROSS_TOOL_HANDOFF_RULES));
            assert!(snapshot["cua"]
                .as_str()
                .unwrap()
                .contains(crate::jianlai_tools::RULES));
            let added: u64 = references(&batch[1]).map(|s| TokenCounter.count_text(s)).sum();
            assert_eq!(
                TokenCounter.count_messages(&batch).tool_results,
                before.tool_results + added
            );
            let mut next = [call.clone()];
            attach(&tools, &batch, &mut next);
            assert_eq!(next[0], call);
            attach(&tools, &[], &mut next);
            assert_eq!(next[0]["builtinSkillHints"], *snapshot);
        }
    }

    #[test]
    fn handoff_after_chrome_activation_only_adds_cua() {
        let tools = tool_set(false, false, false);
        let mut initial = [result("browser_view", json!({"text":"handoff to jianlai"}))];
        attach(&tools, &[], &mut initial);
        assert!(initial[0]["builtinSkillHints"]["cua"].is_null());
        let mut next = [result("browser_act", json!({"handoff":{"target":"jianlai"}}))];
        attach(&tools, &initial, &mut next);
        assert!(next[0]["builtinSkillHints"]["chrome"].is_null());
        assert!(next[0]["builtinSkillHints"]["cua"].is_string());
    }

    #[test]
    fn details_handoff_and_legacy_rollouts_use_current_cua_contracts() {
        let tools = tool_set(false, false, false);
        let old = json!({"role":"toolResult","builtinSkillsAfter":{"chrome":"legacy browser","jianlai":"jianlai_act"}});
        assert_eq!(references(&old).count(), 0);
        let mut batch = [result("browser_act", json!({}))];
        batch[0]["details"] = json!({"delta":{"handoff":{"target":"jianlai"}}});
        attach(&tools, &[old], &mut batch);
        let refs: Vec<_> = references(&batch[0]).collect();
        assert_eq!(refs.len(), 2);
        assert!(refs.iter().all(|r| !r.contains("jianlai_act")));
    }

    #[test]
    fn disabled_and_skipped_tools_do_not_trigger_discovery() {
        let call = result("browser_act", json!({"delta":{"handoff":{"target":"jianlai"}}}));
        let mut batch = [call.clone()];
        attach(&tool_set(true, false, false), &[], &mut batch);
        assert_eq!(batch[0], call);
        let mut tools = tool_set(false, false, false);
        batch[0]["details"] = json!({"skipped":true});
        attach(&tools, &[], &mut batch);
        assert!(batch[0].get("builtinSkillHints").is_none());
        tools.retain(|t| crate::browser::tools::is_tool(t.name));
        batch[0] = call;
        attach(&tools, &[], &mut batch);
        let snapshot = &batch[0]["builtinSkillHints"];
        assert!(snapshot["chrome"]
            .as_str()
            .unwrap()
            .contains(prompt::SCREENSHOT_RULES));
        assert!(snapshot["cua"].is_null());
        assert!(!snapshot.to_string().contains("get_window_state"));
        let mut desktop = [result("list_windows", json!({}))];
        let tools: Vec<_> = tool_set(false, false, false)
            .into_iter()
            .filter(|t| crate::jianlai_tools::is_tool(t.name))
            .collect();
        attach(&tools, &[], &mut desktop);
        let reference = desktop[0]["builtinSkillHints"]["cua"].as_str().unwrap();
        assert!(reference.contains(crate::jianlai::COMPLETION_GUIDANCE));
        assert!(!reference.contains("browser_"));
    }
}
