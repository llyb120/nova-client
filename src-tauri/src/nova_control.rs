//! Nova 自操作工具：管理团队 Skill（中转站 `/v2/skills`）与个人 Skill（`~/.nova/skills`）。
//!
//! 硬性约束：**只能由用户明确触发**。工具 description 与 system prompt 规则双重声明，
//! 模型不得在普通问答/排错/编码任务里自发创建、修改或删除 Nova 配置与 Skill。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::{AppHandle, Emitter};

pub const TOOL_NAME: &str = "nova_control";

static APP: OnceLock<AppHandle> = OnceLock::new();

pub fn init(app: AppHandle) {
    let _ = APP.set(app);
}

fn app() -> Result<&'static AppHandle, String> {
    APP.get().ok_or_else(|| "Nova 运行时尚未就绪".to_string())
}

pub const PROMPT_RULE: &str = "Nova 自操作工具（nova_control）：仅当用户在当前指令中明确要求操作 Nova 自身功能（例如「把这个整理下，保存为团队 skill」「存成个人 skill」「查看/删除团队 skill」等）时才可调用；严禁在普通问答、排错或编码任务中主动创建、修改或删除 Nova 配置与 Skill。";

const ACTIONS: [&str; 8] = [
    "team_skill_list",
    "team_skill_get",
    "team_skill_save",
    "team_skill_delete",
    "skill_list",
    "skill_get",
    "skill_save",
    "skill_delete",
];

pub fn tool_definition() -> crate::lyra::tools::Tool {
    crate::lyra::tools::Tool {
        name: TOOL_NAME,
        description: "操作 Nova 客户端自身功能（当前支持管理团队 Skill 与个人 Skill，后续可继续扩展 action）。\
团队 Skill 经中转站按群组同步，只在会话里用 /team:<name> 显式启用；个人 Skill 落在本机 ~/.nova/skills 并同步到各后端。\
【硬性约束】只能由用户在当前指令中明确触发（如「把这个整理下，保存为团队 skill」「存成个人 skill」「查看/删除团队 skill」），严禁自发调用。\
保存前先把材料整理成规范的 SKILL.md（含 YAML frontmatter 的 name 与 description），再调用本工具。"
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ACTIONS,
                    "description": "要执行的操作：团队 Skill 用 team_skill_*，个人 Skill 用 skill_*"
                },
                "name": { "type": "string", "description": "skill 名称（字母/数字/点/下划线/中划线，空格转中划线，最长 64）" },
                "description": { "type": "string", "description": "简短说明；写进 SKILL.md 的 frontmatter" },
                "content": { "type": "string", "description": "SKILL.md 正文（可带或不带 YAML frontmatter）" },
                "files": {
                    "type": "array",
                    "description": "可选辅助文件（相对 skill 目录，不能含 ..，不要重复写 SKILL.md）",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "description": "相对路径，如 scripts/run.ps1" },
                            "content": { "type": "string", "description": "文件内容（UTF-8 文本）" }
                        },
                        "required": ["path", "content"],
                        "additionalProperties": false
                    }
                },
                "sourcePath": { "type": "string", "description": "可选：本地目录或 .zip 路径（相对会话 cwd 或绝对路径），直接导入为 skill" }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
    }
}

fn action_name(args: &Value) -> Result<&str, String> {
    args.get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|action| !action.is_empty())
        .ok_or_else(|| format!("nova_control 需要 action（可选：{}）", ACTIONS.join(" / ")))
}

fn require_name(args: &Value) -> Result<String, String> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or("nova_control 需要 name（skill 名称）")?;
    crate::team_skills::validate_skill_name(name)
}

fn require_content(args: &Value) -> Result<&str, String> {
    args.get("content")
        .and_then(Value::as_str)
        .filter(|content| !content.trim().is_empty())
        .ok_or_else(|| "保存 skill 需要 content（整理好的 SKILL.md 正文）".to_string())
}

fn source_path(args: &Value, cwd: &Path) -> Option<PathBuf> {
    let raw = args.get("sourcePath").and_then(Value::as_str)?.trim();
    if raw.is_empty() {
        return None;
    }
    let path = Path::new(raw);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    })
}

fn parse_files(args: &Value) -> Result<Vec<crate::team_skills::TeamSkillFile>, String> {
    let Some(items) = args.get("files") else {
        return Ok(Vec::new());
    };
    let items = items
        .as_array()
        .ok_or_else(|| "files 必须是 [{ path, content }] 数组".to_string())?;
    let mut files = Vec::new();
    for item in items {
        let path = item
            .get("path")
            .and_then(Value::as_str)
            .ok_or("files 每项都需要 path")?;
        let content = item
            .get("content")
            .and_then(Value::as_str)
            .ok_or("files 每项都需要 content")?;
        files.push(crate::team_skills::TeamSkillFile {
            path: path.to_string(),
            content: Some(content.to_string()),
            content_base64: None,
        });
    }
    Ok(files)
}

fn parse_personal_files(args: &Value) -> Result<Vec<(String, String)>, String> {
    Ok(parse_files(args)?
        .into_iter()
        .filter_map(|file| Some((file.path, file.content?)))
        .collect())
}

pub async fn execute_tool(cwd: &Path, args: &Value) -> Result<Value, String> {
    match action_name(args)? {
        action @ ("team_skill_list" | "team_skill_get" | "team_skill_save" | "team_skill_delete") => {
            execute_team_skill_action(app()?, cwd, action, args).await
        }
        action @ ("skill_list" | "skill_get" | "skill_save" | "skill_delete") => {
            let value =
                execute_personal_skill_action(&crate::lyra::config::nova_root(), cwd, args)?;
            if matches!(action, "skill_save" | "skill_delete") {
                if let Ok(app) = app() {
                    let _ = app.emit("skills:changed", json!({}));
                }
            }
            Ok(value)
        }
        other => Err(format!("未知的 nova_control action：{other}")),
    }
}

async fn execute_team_skill_action(
    app: &AppHandle,
    cwd: &Path,
    action: &str,
    args: &Value,
) -> Result<Value, String> {
    match action {
        "team_skill_list" => match crate::team_skills::sync_from_relay(app).await {
            Ok(skills) => Ok(json!({ "ok": true, "scope": "team", "skills": skills })),
            // 中转站不可用时仍返回本地缓存，让「看一下有哪些团队 skill」这种请求可用。
            Err(error) => Ok(json!({
                "ok": true,
                "scope": "team",
                "skills": crate::team_skills::cached_skills_for_app(app),
                "warning": format!("未能从中转站同步，已返回本地缓存：{error}"),
            })),
        },
        "team_skill_get" => {
            let name = require_name(args)?;
            let detail = crate::team_skills::get_skill_detail(app, &name).await?;
            Ok(json!({
                "ok": true,
                "scope": "team",
                "skill": detail,
                "slashCommand": format!("/team:{}", detail.name),
            }))
        }
        "team_skill_save" => {
            let info = match source_path(args, cwd) {
                Some(path) => crate::team_skills::publish_skill_from_path(app, &path).await?,
                None => {
                    let name = require_name(args)?;
                    let description = args
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    crate::team_skills::publish_skill(
                        app,
                        &name,
                        description,
                        require_content(args)?,
                        parse_files(args)?,
                    )
                    .await?
                }
            };
            Ok(json!({
                "ok": true,
                "scope": "team",
                "name": info.name,
                "description": info.description,
                "slashCommand": format!("/team:{}", info.name),
                "localPath": info.local_path,
                "message": format!(
                    "已保存团队 skill「{}」并同步到中转站；它不会自动生效，在会话里输入 /team:{} 才会追加到当前会话。",
                    info.name, info.name
                ),
            }))
        }
        "team_skill_delete" => {
            let name = require_name(args)?;
            crate::team_skills::remove_skill(app, &name).await?;
            Ok(json!({ "ok": true, "scope": "team", "name": name, "deleted": true }))
        }
        other => Err(format!("未知的 nova_control action：{other}")),
    }
}

/// 个人 Skill 动作：不依赖 `AppHandle`，便于单测。
pub fn execute_personal_skill_action(
    config_dir: &Path,
    cwd: &Path,
    args: &Value,
) -> Result<Value, String> {
    match action_name(args)? {
        "skill_list" => Ok(json!({
            "ok": true,
            "scope": "personal",
            "skills": crate::skills::list_skills(config_dir),
        })),
        "skill_get" => {
            let name = require_name(args)?;
            let detail = crate::skills::get_skill_detail(config_dir, &name)?;
            Ok(json!({
                "ok": true,
                "scope": "personal",
                "skill": detail,
                "slashCommand": format!("/skill:{name}"),
            }))
        }
        "skill_save" => {
            let info = match source_path(args, cwd) {
                Some(path) => crate::skills::install_skill_path(config_dir, &path)?,
                None => {
                    let name = require_name(args)?;
                    let description = args
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    crate::skills::save_skill_content(
                        config_dir,
                        &name,
                        description,
                        require_content(args)?,
                        &parse_personal_files(args)?,
                    )?
                }
            };
            Ok(json!({
                "ok": true,
                "scope": "personal",
                "name": info.name,
                "description": info.description,
                "path": info.path,
                "slashCommand": format!("/skill:{}", info.name),
                "message": format!("已保存个人 skill「{}」并同步到各后端全局 skills 目录。", info.name),
            }))
        }
        "skill_delete" => {
            let name = require_name(args)?;
            crate::skills::remove_skill(config_dir, &name)?;
            Ok(json!({ "ok": true, "scope": "personal", "name": name, "deleted": true }))
        }
        other => Err(format!("未知的 nova_control action：{other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_definition_declares_actions_and_forbids_spontaneous_use() {
        let tool = tool_definition();
        assert_eq!(tool.name, "nova_control");
        assert_eq!(tool.parameters["required"], json!(["action"]));
        assert_eq!(tool.parameters["additionalProperties"], false);
        let actions = tool.parameters["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert_eq!(actions.len(), ACTIONS.len());
        assert!(tool.description.contains("严禁自发调用"));
        assert!(PROMPT_RULE.contains("严禁") && PROMPT_RULE.contains("nova_control"));
        assert!(tool.parameters["properties"]["files"]["items"]["additionalProperties"] == false);
    }

    #[test]
    fn personal_skill_actions_round_trip_through_the_shared_skills_dir() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();

        let saved = execute_personal_skill_action(
            &config,
            &cwd,
            &json!({
                "action": "skill_save",
                "name": "review code",
                "description": "代码审查",
                "content": "审查要点：先看边界条件。",
                "files": [{ "path": "scripts/run.ps1", "content": "Write-Host hi" }],
            }),
        )
        .unwrap();
        assert_eq!(saved["name"], "review-code");
        assert_eq!(saved["slashCommand"], "/skill:review-code");
        assert!(config.join("skills").join("review-code").join("SKILL.md").is_file());
        assert!(config
            .join("skills")
            .join("review-code")
            .join("scripts")
            .join("run.ps1")
            .is_file());

        let listed = execute_personal_skill_action(&config, &cwd, &json!({ "action": "skill_list" }))
            .unwrap();
        assert_eq!(listed["skills"].as_array().unwrap().len(), 1);

        let detail = execute_personal_skill_action(
            &config,
            &cwd,
            &json!({ "action": "skill_get", "name": "review-code" }),
        )
        .unwrap();
        assert_eq!(detail["skill"]["description"], "代码审查");
        assert!(detail["skill"]["content"]
            .as_str()
            .unwrap()
            .contains("description: 代码审查"));
        assert_eq!(detail["skill"]["files"].as_array().unwrap().len(), 1);

        execute_personal_skill_action(
            &config,
            &cwd,
            &json!({ "action": "skill_delete", "name": "review-code" }),
        )
        .unwrap();
        assert!(!config.join("skills").join("review-code").exists());
    }

    #[test]
    fn personal_skill_save_rejects_path_traversal_in_extra_files() {
        let dir = tempfile::tempdir().unwrap();
        let error = execute_personal_skill_action(
            dir.path(),
            dir.path(),
            &json!({
                "action": "skill_save",
                "name": "demo",
                "content": "正文",
                "files": [{ "path": "../escape.md", "content": "x" }],
            }),
        )
        .unwrap_err();
        assert!(error.contains(".."), "{error}");
        assert!(!dir.path().join("escape.md").exists());
    }

    #[test]
    fn unknown_action_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let error = execute_personal_skill_action(dir.path(), dir.path(), &json!({ "action": "nope" }))
            .unwrap_err();
        assert!(error.contains("nope"), "{error}");
    }
}
