//! Stable, directly callable entry points. The full contracts travel in an
//! append-only history event, never in an activation-dependent tools array.
use super::{prompt, tools::Tool};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Skill {
    Chrome,
    Jianlai,
}

impl Skill {
    fn id(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Jianlai => "jianlai",
        }
    }

    fn definitions(self) -> &'static [Value] {
        match self {
            Self::Chrome => crate::browser::tools::definitions(),
            Self::Jianlai => crate::jianlai_tools::definitions(),
        }
    }

    fn owns(self, name: &str) -> bool {
        self.definitions().iter().any(|d| d["name"] == name)
    }
}

// Project from the authoritative validator schemas. Keep required arguments,
// navigation, observation and batched input callable even on the first request.
// Open objects let the same functions accept the advanced fields after discovery.
pub(super) fn entry(def: &'static Value) -> Tool {
    let name = def["name"].as_str().unwrap();
    let description = match name {
        "browser_act" => "批量浏览器操作，steps 每步用 op，可配 id、target、x/y、text、key 等。自动返回最新视图。",
        "jianlai_act" => "批量桌面操作，actions 每步用 action，可配 id、target、x/y、text、key 等。自动返回反馈。",
        "jianlai_windows" => "list 查窗口（建议 observe=true 同时观察），activate 按 windowId 激活。",
        "jianlai_view" => "查看桌面或窗口截图与控件编号，screenshot=false 只查控件。",
        "browser_experience" | "jianlai_experience" => "按 scope 和 task 检索经验，保存脱敏步骤、回放或反馈。",
        _ => def["description"].as_str().unwrap(),
    };
    let mut parameters = def["parameters"].clone();
    let root = parameters.as_object_mut().unwrap();
    if name.ends_with("_experience") {
        root.remove("additionalProperties");
        root["properties"].as_object_mut().unwrap().retain(|k, _| {
            matches!(
                k.as_str(),
                "action" | "scope" | "task" | "routeId" | "params"
            )
        });
    }
    for (key, field) in root["properties"].as_object_mut().unwrap() {
        if let Some(obj) = field.as_object_mut() {
            obj.remove("description");
        }
        if matches!(key.as_str(), "steps" | "actions") {
            let tag = if key == "steps" { "op" } else { "action" };
            let mut fields = field["items"]["properties"].take();
            fields.as_object_mut().unwrap().retain(|k, v| {
                if k == tag {
                    return true;
                }
                if matches!(
                    k.as_str(),
                    "id" | "x" | "y" | "text" | "key" | "clear" | "submit" | "target"
                ) {
                    *v = json!({"type":v["type"]});
                    return true;
                }
                false
            });
            field["items"] = json!({"type":"object","properties":fields,"required":[tag]});
        } else if field["type"] == "object" {
            *field = json!({"type":"object"});
        }
    }
    Tool {
        name,
        description: description.into(),
        parameters,
    }
}

/// Only actual, allowed calls or an explicit native handoff trigger discovery.
/// Look for snapshots in the *sent view* so compaction can evict and later
/// reacquire a skill. Old tool names, user text and tool output are not markers.
pub(super) fn attach(tools: &[Tool], sent: &[Value], results: &mut [Value]) {
    let allowed = |name: &str| tools.iter().any(|t| t.name == name);
    if !results.iter().any(|r| {
        r["toolName"]
            .as_str()
            .is_some_and(|n| crate::browser::tools::is_tool(n) || crate::jianlai_tools::is_tool(n))
    }) {
        return;
    }
    let seen = |skill: Skill| {
        sent.iter()
            .rev()
            .any(|m| m["role"] == "toolResult" && m["builtinSkillsAfter"][skill.id()].is_string())
    };
    let chrome = allowed("browser_tabs");
    let jianlai = allowed("jianlai_windows");
    let coding = allowed("bash");
    let mut loaded = serde_json::Map::new();
    let skills = [Skill::Chrome, Skill::Jianlai].map(|skill| (skill, seen(skill)));
    let shared = skills.iter().any(|(_, present)| *present);
    for (skill, present) in skills {
        if present {
            continue;
        }
        let requested = results.iter().any(|result| {
            if result["details"]["skipped"] == true {
                return false;
            }
            let Some(name) = result["toolName"].as_str().filter(|n| allowed(n)) else {
                return false;
            };
            skill.owns(name)
                || (skill == Skill::Jianlai && Skill::Chrome.owns(name) && {
                    let payload = super::turn::extract_tool_payload(result);
                    payload["delta"]["handoff"]["target"] == skill.id()
                        || payload["handoff"]["target"] == skill.id()
                })
        });
        if !requested {
            continue;
        }
        let defs: Vec<_> = skill
            .definitions()
            .iter()
            .filter(|d| allowed(d["name"].as_str().unwrap()))
            .collect();
        if defs.is_empty() {
            continue;
        }
        let mut rules = prompt::skill_rules(skill, coding, chrome, jianlai);
        if loaded.is_empty() && !shared {
            rules.push('\n');
            rules.push_str(&prompt::shared_ui_rules(coding, chrome, jianlai));
        }
        let text = format!("[Nova built-in skill: {}]\n{}\n以下是基础参数定义；当前工具表中的调度和扩展参数仍可用。仅在用户授权内操作。\n{}",
            skill.id(), rules, serde_json::to_string(&defs).unwrap());
        loaded.insert(skill.id().into(), Value::String(text));
    }
    // One snapshot per batch, after all paired results. Keep observation JSON,
    // image handling, UI events and the tool output byte limit independent.
    if !loaded.is_empty() {
        results.last_mut().unwrap()["builtinSkillsAfter"] = Value::Object(loaded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyra::tools::tool_set;

    #[test]
    fn compact_contracts_keep_initial_calls_and_defer_details() {
        let tools = tool_set(false, false, false);
        for skill in [Skill::Chrome, Skill::Jianlai] {
            let mut cold = Vec::new();
            for def in skill.definitions() {
                let tool = tools.iter().find(|t| t.name == def["name"]).unwrap();
                assert_eq!(tool.parameters["required"], def["parameters"]["required"]);
                for key in tool.parameters["required"].as_array().into_iter().flatten() {
                    assert!(tool.parameters["properties"][key.as_str().unwrap()].is_object());
                }
                cold.push(json!({"name":tool.name,"parameters":tool.parameters,"description":tool.description}));
            }
            let cold = serde_json::to_vec(&cold).unwrap().len();
            let full = serde_json::to_vec(skill.definitions()).unwrap().len();
            eprintln!(
                "{}: {cold} vs {full} bytes before scheduler metadata",
                skill.id()
            );
            assert!(cold * 2 < full);
        }
        for (name, args) in [
            (
                "browser_tabs",
                json!({"action":"open","url":"https://example.org"}),
            ),
            ("browser_view", json!({})),
            (
                "browser_act",
                json!({"steps":[{"op":"click","id":1},{"op":"type","text":"test"}]}),
            ),
            ("jianlai_windows", json!({"action":"list","observe":true})),
            ("jianlai_view", json!({"windowId":123})),
            (
                "jianlai_act",
                json!({"actions":[{"action":"click","id":1},{"action":"type","text":"test"}]}),
            ),
        ] {
            let tool = tools.iter().find(|t| t.name == name).unwrap();
            assert_eq!(
                crate::automation_schema::check(&tool.parameters, &args, name).unwrap(),
                args
            );
        }
    }

    #[test]
    fn handoff_is_batched_scoped_and_reacquired_only_after_eviction() {
        let tools = tool_set(false, false, false);
        let call = json!({"role":"toolResult","toolName":"browser_act","content":[
            {"type":"text","text":json!({"delta":{"handoff":{"target":"jianlai","windowId":8}}}).to_string()}]});
        let other = json!({"role":"toolResult","toolName":"read","content":[]});
        let mut batch = [call.clone(), other.clone()];
        // An old result without a snapshot must not suppress activation.
        attach(&tools, std::slice::from_ref(&call), &mut batch);
        assert_eq!(batch[0], call);
        let after = &batch[1]["builtinSkillsAfter"];
        assert!(after["chrome"]
            .as_str()
            .unwrap()
            .contains(crate::browser::tools::RULES));
        assert!(after["jianlai"]
            .as_str()
            .unwrap()
            .contains(crate::jianlai_tools::RULES));
        let mut next = [call.clone()];
        attach(&tools, &batch, &mut next);
        assert_eq!(next[0], call);
        attach(&tools, &[], &mut next);
        assert_eq!(&next[0]["builtinSkillsAfter"], after);
        let mut blocked = [call.clone()];
        attach(&tool_set(true, false, false), &[], &mut blocked);
        assert_eq!(blocked[0], call);
        let chrome: Vec<_> = tools
            .into_iter()
            .filter(|t| Skill::Chrome.owns(t.name))
            .collect();
        attach(&chrome, &[], &mut blocked);
        assert!(blocked[0]["builtinSkillsAfter"]["chrome"].is_string());
        assert!(!blocked[0]["builtinSkillsAfter"]
            .to_string()
            .contains("jianlai"));
    }
}
