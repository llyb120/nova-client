//! In-Session Delegation & Light Stages (`会话内指挥协作者`).
//!
//! Persists per-session delegation configs, reusable presets, and live activity history in
//! `<config_dir>/session-delegates.json`, and provides `nova_delegate` so commander sessions
//! (Antigravity CLI/ACP via MCP or Lyra via native tool) can drive other Nova model sessions
//! or existing threads directly and iterate on their results.

mod advisor_images;
mod advisors;
mod terminal_advisors;
#[cfg(all(test, unix))]
pub(crate) use terminal_advisors::run_on_pty;
pub mod delegate;
pub mod store;
pub mod types;

pub use delegate::{
    acp_clear_brief, acp_prompt_prefix_if_needed, acp_rollback_brief, cancel_mcp_delegate_request,
    cleanup_deleted_threads, execute_lyra_delegate, handle_mcp_delegate_call, lyra_tools_for,
    start, thread_context_token,
};
#[allow(unused_imports)]
pub use types::{
    DelegateBriefPayload, DelegatePreset, DelegatePresetInput, DelegateRunnerKind,
    DelegateSnapshot, DelegateStage, DelegateStageOwner, DelegateTarget, DelegateTargetMode,
    DelegationActivity, DelegationStatus, SessionDelegateConfig, SessionDelegateConfigInput,
    EV_DELEGATE_ACTIVITY, EV_DELEGATE_CHANGED,
};

use tauri::AppHandle;

// ---------- Tauri IPC Commands ----------

#[tauri::command]
pub fn delegate_snapshot(app: AppHandle) -> Result<DelegateSnapshot, String> {
    delegate::runtime(&app)?.snapshot()
}

#[tauri::command]
pub fn delegate_set_session_config(
    app: AppHandle,
    config: SessionDelegateConfigInput,
) -> Result<SessionDelegateConfig, String> {
    delegate::runtime(&app)?.set_session_config(config)
}

#[tauri::command]
pub fn delegate_clear_session_config(app: AppHandle, thread_id: String) -> Result<(), String> {
    delegate::runtime(&app)?.clear_session_config(&thread_id)
}

#[tauri::command]
pub fn delegate_save_preset(
    app: AppHandle,
    preset: DelegatePresetInput,
) -> Result<DelegatePreset, String> {
    delegate::runtime(&app)?.save_preset(preset)
}

#[tauri::command]
pub fn delegate_delete_preset(app: AppHandle, preset_id: String) -> Result<(), String> {
    delegate::runtime(&app)?.delete_preset(&preset_id)
}

#[tauri::command]
pub async fn delegate_cancel_activity(app: AppHandle, activity_id: String) -> Result<(), String> {
    let rt = delegate::runtime(&app)?;
    rt.cancel_activity(&activity_id).await
}

#[tauri::command]
pub fn delegate_build_brief(
    app: AppHandle,
    thread_id: String,
    last_sent_revision: Option<u64>,
) -> Result<Option<DelegateBriefPayload>, String> {
    Ok(delegate::runtime(&app)?.build_brief_payload(&thread_id, last_sent_revision))
}

#[tauri::command]
pub fn delegate_reset_target_session(
    app: AppHandle,
    commander_thread_id: String,
    target_alias: Option<String>,
) -> Result<(), String> {
    delegate::runtime(&app)?.reset_target_session(&commander_thread_id, target_alias.as_deref())
}

#[cfg(test)]
mod tests {
    use super::delegate::{
        build_brief_payload_for_config, build_callback_config_update_notice, build_commander_brief,
        build_compact_stage_reminder, build_target_role_prompt_block, effective_target_role_note,
        extract_model_choices_from_options, format_background_completion_callback,
        format_get_config_payload, format_running_next_action, fuzzy_resolve_model,
        has_self_planning_stage, is_retryable_callback_busy_error, lyra_delegate_tool_definition,
        parse_thread_context_token, remove_lyra_session_config, resolve_chain_root_id,
        resolve_commander_thread_id, resolve_run_wait_and_notify,
        should_block_disabled_lyra_delegate_call, should_block_unenabled_thread_delegate_call,
        sync_lyra_session_config, AcpBriefTracker, ModelChoice, DELEGATE_DISABLED_BLOCK_ERROR,
        DELEGATE_GET_CONFIG_DISABLED_MESSAGE, DELEGATE_REVOCATION_NOTICE,
    };
    use super::store::{
        clear_session_config_in_file, delete_preset_in_file, get_sticky_thread_in_file,
        list_sticky_threads_for_commander, load_file, prune_activities,
        prune_sticky_for_session_config_in_file, recover_stale_activities,
        remove_sticky_for_driven_thread_in_file, reset_sticky_threads_in_file, save_file,
        save_preset_in_file, set_session_config_in_file, set_sticky_thread_in_file, slugify_alias,
        sticky_thread_key, upsert_and_prune_activity, MAX_ACTIVITIES, SCHEMA_VERSION,
        STALE_ACTIVITY_ERROR,
    };
    use super::types::SessionDelegatesFile;
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::fs;

    fn sample_session_input(thread_id: &str) -> SessionDelegateConfigInput {
        SessionDelegateConfigInput {
            thread_id: thread_id.into(),
            enabled: true,
            targets: vec![DelegateTarget {
                advisor_role: None,
                terminal_menu_id: String::new(),
                terminal_account_id: String::new(),
                id: "t1".into(),
                alias: "GPT".into(),
                name: "GPT 编码助手".into(),
                mode: DelegateTargetMode::Model,
                runner: DelegateRunnerKind::Lyra,
                model: "local-codex/gpt-5.4".into(),
                reasoning_effort: "high".into(),
                agy_account_id: String::new(),
                target_thread_id: String::new(),
                role_note: "负责按接口编码并补齐单元测试".into(),
                reuse_session: true,
                auto_confirm: true,
            }],
            stages: vec![
                DelegateStage {
                    id: "s1".into(),
                    name: "方案拆解".into(),
                    owner: DelegateStageOwner::SelfSession,
                    target_alias: String::new(),
                    note: "明确边界与改动文件".into(),
                },
                DelegateStage {
                    id: "s2".into(),
                    name: "编码实现".into(),
                    owner: DelegateStageOwner::Target,
                    target_alias: "GPT".into(),
                    note: "交付可运行代码与测试".into(),
                },
                DelegateStage {
                    id: "s3".into(),
                    name: "验收与继续".into(),
                    owner: DelegateStageOwner::SelfSession,
                    target_alias: String::new(),
                    note: "不满意继续追问修改".into(),
                },
            ],
        }
    }

    #[test]
    fn agy_legacy_retirement_delegate_rejects_old_chat_and_keeps_terminal_choices() {
        use crate::settings::TerminalMenuMode;
        let mut file = SessionDelegatesFile::default();
        let mut old = sample_session_input("cmd-old");
        old.targets[0].runner = DelegateRunnerKind::AntigravityAcp;
        let legacy = serde_json::to_value(&old).unwrap();
        assert!(set_session_config_in_file(&mut file, old.clone(), 1000).is_err());
        assert!(file.sessions.is_empty());
        let decoded: SessionDelegateConfigInput = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
        old.enabled = false;
        assert!(!set_session_config_in_file(&mut file, old, 1001).unwrap().enabled);
        for (runner, mode) in [(DelegateRunnerKind::AntigravityCli, TerminalMenuMode::Antigravity),
            (DelegateRunnerKind::CodexCli, TerminalMenuMode::Codex), (DelegateRunnerKind::DevinCli, TerminalMenuMode::Devin)] {
            assert_eq!(runner.cli_mode(), Some(mode));
        }
        assert!(DelegateRunnerKind::AntigravityAcp.cli_mode().is_none());
        assert!(super::delegate::parse_delegate_agent_kind("agy").unwrap().ensure_not_retired_agy_chat().is_err());
        assert!(super::delegate::parse_delegate_agent_kind("lyra").unwrap().is_supported());
    }

    #[test]
    fn dto_serde_matches_contract_v2_camel_and_snake_case() {
        let input = sample_session_input("thread-main");
        let v = serde_json::to_value(&input).unwrap();
        assert_eq!(v["threadId"], "thread-main");
        assert_eq!(v["enabled"], true);
        assert_eq!(v["targets"][0]["mode"], "model");
        assert_eq!(v["targets"][0]["runner"], "lyra");
        assert_eq!(v["targets"][0]["reasoningEffort"], "high");
        assert_eq!(v["targets"][0]["agyAccountId"], "");
        assert_eq!(v["targets"][0]["targetThreadId"], "");
        assert_eq!(v["targets"][0]["roleNote"], "负责按接口编码并补齐单元测试");
        assert_eq!(v["targets"][0]["reuseSession"], true);
        assert_eq!(v["targets"][0]["autoConfirm"], true);
        assert_eq!(v["stages"][0]["owner"], "self");
        assert_eq!(v["stages"][1]["owner"], "target");
        assert_eq!(v["stages"][1]["targetAlias"], "GPT");

        let parsed: SessionDelegateConfigInput = serde_json::from_value(v).unwrap();
        assert_eq!(parsed.thread_id, "thread-main");
        assert_eq!(parsed.stages[0].owner, DelegateStageOwner::SelfSession);
        assert_eq!(parsed.stages[1].owner, DelegateStageOwner::Target);

        // Verify snake_case variants on remaining enums
        assert_eq!(
            serde_json::to_value(DelegateTargetMode::ExistingThread).unwrap(),
            json!("existing_thread")
        );
        assert_eq!(
            serde_json::to_value(DelegateRunnerKind::AntigravityAcp).unwrap(),
            json!("antigravity_acp")
        );
        assert_eq!(
            serde_json::to_value(DelegationStatus::Cancelled).unwrap(),
            json!("cancelled")
        );

        let activity = DelegationActivity {
            id: "act-1".into(),
            commander_thread_id: "cmd-1".into(),
            target_alias: "gpt".into(),
            target_name: "GPT".into(),
            agent_kind: "lyra".into(),
            model: "local-codex/gpt-5.4".into(),
            thread_id: "child-1".into(),
            status: DelegationStatus::Running,
            turns: 2,
            prompt_preview: "写单测".into(),
            output_preview: String::new(),
            error: None,
            started_at: 1000,
            updated_at: 2000,
            finished_at: None,
        };
        let av = serde_json::to_value(&activity).unwrap();
        assert_eq!(av["commanderThreadId"], "cmd-1");
        assert_eq!(av["targetAlias"], "gpt");
        assert_eq!(av["targetName"], "GPT");
        assert_eq!(av["agentKind"], "lyra");
        assert_eq!(av["threadId"], "child-1");
        assert_eq!(av["status"], "running");
        assert_eq!(av["turns"], 2);
        assert_eq!(av["promptPreview"], "写单测");
        assert_eq!(av["startedAt"], 1000);
        assert_eq!(av["updatedAt"], 2000);
        assert!(av["finishedAt"].is_null());
        let roundtrip: DelegationActivity = serde_json::from_value(av).unwrap();
        assert_eq!(roundtrip, activity);
    }

    #[test]
    fn store_validation_normalizes_aliases_and_rejects_self_targeting() {
        assert_eq!(slugify_alias("  GPT 5.4 / High "), "gpt-5.4-high");
        assert_eq!(slugify_alias("纯中文名字"), "");

        let mut file = SessionDelegatesFile::default();
        let now = 1_765_100_000_000i64;

        // 1. Self-targeting in existing_thread mode must be rejected.
        let bad_self = SessionDelegateConfigInput {
            thread_id: "thread-self".into(),
            enabled: true,
            targets: vec![DelegateTarget {
                mode: DelegateTargetMode::ExistingThread,
                target_thread_id: "thread-self".into(),
                ..Default::default()
            }],
            stages: Vec::new(),
        };
        assert!(set_session_config_in_file(&mut file, bad_self, now).is_err());

        // 2. Empty target_thread_id in enabled existing_thread mode must be rejected.
        let bad_empty_tid = SessionDelegateConfigInput {
            thread_id: "thread-main".into(),
            enabled: true,
            targets: vec![DelegateTarget {
                mode: DelegateTargetMode::ExistingThread,
                target_thread_id: "   ".into(),
                ..Default::default()
            }],
            stages: Vec::new(),
        };
        assert!(set_session_config_in_file(&mut file, bad_empty_tid, now).is_err());

        // 3. Unique lowercase alias auto-generation + deduplication + stage alias remapping.
        let input = SessionDelegateConfigInput {
            thread_id: "thread-main".into(),
            enabled: true,
            targets: vec![
                DelegateTarget {
                    alias: "GPT Coder".into(),
                    name: "GPT 编码".into(),
                    model: "local-codex/gpt-5.4".into(),
                    ..Default::default()
                },
                DelegateTarget {
                    alias: "gpt coder".into(), // duplicate after normalization -> gpt-coder-2
                    name: String::new(),
                    model: "local-codex/gpt-5.4".into(),
                    ..Default::default()
                },
                DelegateTarget {
                    alias: String::new(), // auto-derived from model slug -> gpt-5.4
                    name: String::new(),
                    model: "local-codex/gpt-5.4".into(),
                    ..Default::default()
                },
                DelegateTarget {
                    alias: String::new(), // Chinese-only name & empty model -> target-4
                    name: "评审专家".into(),
                    model: String::new(),
                    ..Default::default()
                },
            ],
            stages: vec![
                DelegateStage {
                    id: String::new(),
                    name: "编码".into(),
                    owner: DelegateStageOwner::Target,
                    target_alias: "GPT Coder".into(),
                    note: String::new(),
                },
                DelegateStage {
                    id: String::new(),
                    name: "默认目标步骤".into(),
                    owner: DelegateStageOwner::Target,
                    target_alias: String::new(), // auto-binds to primary alias
                    note: String::new(),
                },
            ],
        };
        let saved = set_session_config_in_file(&mut file, input, now).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.targets[0].alias, "gpt-coder");
        assert_eq!(saved.targets[1].alias, "gpt-coder-2");
        assert_eq!(saved.targets[2].alias, "gpt-5.4");
        assert_eq!(saved.targets[2].name, "gpt-5.4");
        assert_eq!(saved.targets[3].alias, "target-4");
        assert_eq!(saved.stages[0].target_alias, "gpt-coder");
        assert_eq!(saved.stages[1].target_alias, "gpt-coder");

        // Revision increments on subsequent update
        let saved2 =
            set_session_config_in_file(&mut file, sample_session_input("thread-main"), now + 10)
                .unwrap();
        assert_eq!(saved2.revision, 2);
        assert_eq!(saved2.targets[0].alias, "gpt");
        assert_eq!(saved2.stages[1].target_alias, "gpt");
    }

    #[test]
    fn store_persistence_recovery_and_pruning_roundtrip() {
        let dir =
            std::env::temp_dir().join(format!("nova-delegate-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("session-delegates.json");

        let mut file = load_file(&path).unwrap();
        assert_eq!(file.version, SCHEMA_VERSION);
        assert!(file.sessions.is_empty());

        let now = 1_765_100_000_000i64;
        set_session_config_in_file(&mut file, sample_session_input("cmd-1"), now).unwrap();

        let preset = save_preset_in_file(
            &mut file,
            DelegatePresetInput {
                id: None,
                name: "规划 → GPT 实现 → 验收".into(),
                description: "轻量三步闭环".into(),
                targets: sample_session_input("cmd-1").targets,
                stages: sample_session_input("cmd-1").stages,
            },
            now,
        )
        .unwrap();
        assert_eq!(file.presets.len(), 1);

        // Update preset in place
        let updated_preset = save_preset_in_file(
            &mut file,
            DelegatePresetInput {
                id: Some(preset.id.clone()),
                name: "规划 → GPT 编码 → 验收".into(),
                description: "已更新".into(),
                targets: sample_session_input("cmd-1").targets,
                stages: sample_session_input("cmd-1").stages,
            },
            now + 5_000,
        )
        .unwrap();
        assert_eq!(updated_preset.id, preset.id);
        assert_eq!(updated_preset.created_at, now);
        assert_eq!(updated_preset.updated_at, now + 5_000);
        assert_eq!(file.presets.len(), 1);

        let make_act = |id: &str, status: DelegationStatus, ts: i64| DelegationActivity {
            id: id.into(),
            commander_thread_id: "cmd-1".into(),
            target_alias: "gpt".into(),
            target_name: "GPT".into(),
            agent_kind: "lyra".into(),
            model: "local-codex/gpt-5.4".into(),
            thread_id: format!("child-{id}"),
            status,
            turns: 1,
            prompt_preview: "实现功能".into(),
            output_preview: String::new(),
            error: None,
            started_at: ts,
            updated_at: ts,
            finished_at: (!status.is_active()).then_some(ts + 100),
        };

        upsert_and_prune_activity(&mut file, make_act("a-run", DelegationStatus::Running, now));
        upsert_and_prune_activity(
            &mut file,
            make_act("a-done", DelegationStatus::Completed, now + 1),
        );

        save_file(&path, &file).unwrap();
        let mut reloaded = load_file(&path).unwrap();
        assert_eq!(reloaded.sessions.len(), 1);
        assert_eq!(reloaded.presets.len(), 1);
        assert_eq!(reloaded.activities.len(), 2);

        // Stale activity recovery on restart
        let recovered = recover_stale_activities(&mut reloaded, now + 10_000);
        assert_eq!(recovered.len(), 1);
        let a_run = reloaded
            .activities
            .iter()
            .find(|a| a.id == "a-run")
            .unwrap();
        assert_eq!(a_run.status, DelegationStatus::Failed);
        assert_eq!(a_run.error.as_deref(), Some(STALE_ACTIVITY_ERROR));
        assert_eq!(a_run.finished_at, Some(now + 10_000));
        let a_done = reloaded
            .activities
            .iter()
            .find(|a| a.id == "a-done")
            .unwrap();
        assert_eq!(a_done.status, DelegationStatus::Completed);

        // Bounded pruning preserves active (running) activities and caps finished ones at MAX_ACTIVITIES
        let mut many = Vec::new();
        for i in 0..(MAX_ACTIVITIES + 25) {
            many.push(make_act(
                &format!("done-{i}"),
                DelegationStatus::Completed,
                now + i as i64,
            ));
        }
        many.push(make_act("running-oldest", DelegationStatus::Running, 1));
        prune_activities(&mut many);
        assert_eq!(many.len(), MAX_ACTIVITIES + 1);
        assert!(many.iter().any(|a| a.id == "running-oldest"));
        // Newest finished activity kept, oldest finished pruned
        assert!(many
            .iter()
            .any(|a| a.id == format!("done-{}", MAX_ACTIVITIES + 24)));
        assert!(!many.iter().any(|a| a.id == "done-0"));

        // Clear session config & delete preset
        clear_session_config_in_file(&mut reloaded, "cmd-1");
        assert!(reloaded.sessions.is_empty());
        delete_preset_in_file(&mut reloaded, &preset.id).unwrap();
        assert!(reloaded.presets.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn thread_context_token_parsing_and_commander_resolution_precedence() {
        let tok = thread_context_token("tid-abc-123");
        assert_eq!(tok, "thread:tid-abc-123");
        assert_eq!(
            parse_thread_context_token(&tok).as_deref(),
            Some("tid-abc-123")
        );
        assert_eq!(parse_thread_context_token("thread:   "), None);
        assert_eq!(parse_thread_context_token("orch-legacy-token"), None);
        let pty = super::delegate::terminal_context_token("tid-abc-123", "pty-5");
        assert_eq!(resolve_commander_thread_id(&json!({}), Some(&pty), None).as_deref(), Some("tid-abc-123"));
        assert_eq!(parse_thread_context_token("pty::tid"), None);
        assert_eq!(parse_thread_context_token("pty:session:"), None);

        // 1. Explicit args["context_token"] overrides header & direct_thread_id
        assert_eq!(
            resolve_commander_thread_id(
                &json!({ "context_token": "thread:explicit-1" }),
                Some("thread:header-1"),
                Some("direct-1"),
            )
            .as_deref(),
            Some("explicit-1")
        );

        // 2. Explicit args["commander_thread_id"] works (both bare and prefixed)
        assert_eq!(
            resolve_commander_thread_id(
                &json!({ "commander_thread_id": "cmd-raw-2" }),
                Some("thread:header-1"),
                None,
            )
            .as_deref(),
            Some("cmd-raw-2")
        );

        // 3. Stale/invalid explicit context_token falls back cleanly to header token
        assert_eq!(
            resolve_commander_thread_id(
                &json!({ "context_token": "orch-stale" }),
                Some("thread:header-2"),
                None,
            )
            .as_deref(),
            Some("header-2")
        );

        // 4. Direct Lyra thread_id fallback
        assert_eq!(
            resolve_commander_thread_id(&json!({}), None, Some("lyra-tid-3")).as_deref(),
            Some("lyra-tid-3")
        );
    }

    #[test]
    fn lyra_tools_for_scopes_strictly_to_enabled_session_configs() {
        let tid = format!("lyra-cmd-{}", uuid::Uuid::new_v4());
        assert!(lyra_tools_for(&tid).0.is_empty());

        let mut file = SessionDelegatesFile::default();
        let cfg = set_session_config_in_file(&mut file, sample_session_input(&tid), 1000).unwrap();
        sync_lyra_session_config(&cfg);

        let (tools, note) = lyra_tools_for(&tid);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "nova_delegate");
        assert!(note.contains("gpt"));
        assert!(note.contains("方案拆解"));
        assert!(note.contains("[主模型/当前会话亲自负责 — 严禁委派给目标]"));
        assert!(note.contains("[驱动 gpt 执行]"));
        assert!(note.contains("续聊原会话"));
        assert!(!note.contains("会话内指挥配置已更新"));

        // Revision 2 triggers explicit config-update override banner in dynamic note
        let cfg_v2 = set_session_config_in_file(&mut file, sample_session_input(&tid), 1500).unwrap();
        assert_eq!(cfg_v2.revision, 2);
        sync_lyra_session_config(&cfg_v2);
        let (tools_v2, note_v2) = lyra_tools_for(&tid);
        assert_eq!(tools_v2.len(), 1);
        assert!(note_v2.contains("[会话内指挥配置已更新 · 第 2 版]"));

        // Verify opt-in gate, `new_session`, `wait_sec`, `background`, `notify_on_complete`, and stage rule in tool schema
        let tool_def = lyra_delegate_tool_definition();
        assert!(tool_def.description.starts_with(
            "【仅在当前 Nova 会话已开启「指挥会话」且收到 [会话内指挥协作者] 配置简报时才允许调用；未开启或收到 [会话内指挥模式已关闭] 时严禁调用或自由发挥，必须由当前会话独立完成】"
        ));
        assert!(tool_def.description.contains("owner=self"));
        assert!(tool_def.description.contains("严禁委派给目标模型代做"));
        assert_eq!(
            tool_def.parameters["properties"]["new_session"]["type"],
            json!("boolean")
        );
        assert_eq!(
            tool_def.parameters["properties"]["new_session"]["default"],
            json!(false)
        );
        assert_eq!(
            tool_def.parameters["properties"]["wait_sec"]["minimum"],
            json!(0)
        );
        assert_eq!(
            tool_def.parameters["properties"]["wait_sec"]["default"],
            json!(60)
        );
        assert_eq!(
            tool_def.parameters["properties"]["wait_sec"]["maximum"],
            json!(600)
        );
        assert_eq!(
            tool_def.parameters["properties"]["background"]["type"],
            json!("boolean")
        );
        assert_eq!(
            tool_def.parameters["properties"]["background"]["default"],
            json!(false)
        );
        assert_eq!(
            tool_def.parameters["properties"]["notify_on_complete"]["type"],
            json!("boolean")
        );

        // Disabling keeps the frozen tool definition (zero KV prefix-cache invalidation) and
        // emits a one-shot revocation note in dynamic_prompt.
        let tool_shape = |tools: &[crate::lyra::tools::Tool]| {
            json!(tools
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                }))
                .collect::<Vec<_>>())
            .to_string()
        };
        let enabled_shape = tool_shape(&tools);
        assert_eq!(tool_shape(&tools_v2), enabled_shape);

        let mut disabled = sample_session_input(&tid);
        disabled.enabled = false;
        let cfg_off = set_session_config_in_file(&mut file, disabled, 2000).unwrap();
        sync_lyra_session_config(&cfg_off);
        let (tools_off_1, note_off_1) = lyra_tools_for(&tid);
        assert_eq!(tools_off_1.len(), 1);
        assert_eq!(tool_shape(&tools_off_1), enabled_shape);
        assert!(note_off_1.contains("[会话内指挥模式已关闭]"));
        let (tools_off_2, note_off_2) = lyra_tools_for(&tid);
        assert_eq!(tools_off_2.len(), 1);
        assert_eq!(tool_shape(&tools_off_2), enabled_shape);
        assert!(note_off_2.is_empty());

        // Re-enabling keeps the exact same byte-identical tool definition and emits an update brief.
        let cfg_re = set_session_config_in_file(&mut file, sample_session_input(&tid), 3000).unwrap();
        assert_eq!(cfg_re.revision, 4);
        sync_lyra_session_config(&cfg_re);
        let (tools_re, note_re) = lyra_tools_for(&tid);
        assert_eq!(tools_re.len(), 1);
        assert_eq!(tool_shape(&tools_re), enabled_shape);
        assert!(note_re.contains("[会话内指挥配置已更新 · 第 4 版]"));

        remove_lyra_session_config(&tid);
        cleanup_deleted_threads(std::slice::from_ref(&tid));
    }

    #[test]
    fn lyra_tool_freeze_lifecycle_preserves_prefix_and_cleans_up_deleted_threads() {
        let tool_shape = |tools: &[crate::lyra::tools::Tool]| {
            json!(tools
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                }))
                .collect::<Vec<_>>())
            .to_string()
        };

        // 1. Never-enabled thread -> zero tools and empty note
        let never_tid = format!("lyra-never-{}", uuid::Uuid::new_v4());
        let (never_tools, never_note) = lyra_tools_for(&never_tid);
        assert!(never_tools.is_empty());
        assert!(never_note.is_empty());

        // 2. Enabled -> disabled (turn 1: frozen tool + revocation; turn 2: frozen tool + empty)
        //    -> re-enabled (byte-identical tool + update brief)
        let tid = format!("lyra-freeze-{}", uuid::Uuid::new_v4());
        let other_tid = format!("lyra-other-{}", uuid::Uuid::new_v4());
        let mut file = SessionDelegatesFile::default();

        let cfg_v1 = set_session_config_in_file(&mut file, sample_session_input(&tid), 1000).unwrap();
        sync_lyra_session_config(&cfg_v1);
        let other_cfg =
            set_session_config_in_file(&mut file, sample_session_input(&other_tid), 1000).unwrap();
        sync_lyra_session_config(&other_cfg);

        let (tools_on, note_on) = lyra_tools_for(&tid);
        assert_eq!(tools_on.len(), 1);
        assert_eq!(tools_on[0].name, "nova_delegate");
        assert!(!note_on.is_empty());
        let frozen_shape = tool_shape(&tools_on);

        // Freeze other_tid as well so we can verify cleanup is scoped to deleted IDs only
        let (other_tools_on, _) = lyra_tools_for(&other_tid);
        assert_eq!(tool_shape(&other_tools_on), frozen_shape);

        // Disable tid
        let mut off = sample_session_input(&tid);
        off.enabled = false;
        let cfg_off = set_session_config_in_file(&mut file, off, 2000).unwrap();
        sync_lyra_session_config(&cfg_off);

        let (tools_off_1, note_off_1) = lyra_tools_for(&tid);
        assert_eq!(tool_shape(&tools_off_1), frozen_shape);
        assert_eq!(note_off_1, format!("\n\n{DELEGATE_REVOCATION_NOTICE}"));

        let (tools_off_2, note_off_2) = lyra_tools_for(&tid);
        assert_eq!(tool_shape(&tools_off_2), frozen_shape);
        assert!(note_off_2.is_empty());

        // Re-enable tid (even after clearing config so revision resets to 1)
        clear_session_config_in_file(&mut file, &tid);
        remove_lyra_session_config(&tid);
        let cfg_re = set_session_config_in_file(&mut file, sample_session_input(&tid), 3000).unwrap();
        assert_eq!(cfg_re.revision, 1);
        sync_lyra_session_config(&cfg_re);
        let (tools_re, note_re) = lyra_tools_for(&tid);
        assert_eq!(tool_shape(&tools_re), frozen_shape);
        assert!(note_re.contains("[会话内指挥配置已更新 · 第 1 版]"));

        // 3. cleanup_deleted_threads removes frozen state & brief revision cleanly for tid only
        remove_lyra_session_config(&tid);
        cleanup_deleted_threads(std::slice::from_ref(&tid));
        let (after_cleanup_tools, after_cleanup_note) = lyra_tools_for(&tid);
        assert!(after_cleanup_tools.is_empty());
        assert!(after_cleanup_note.is_empty());
        // Unified gate still blocks any unenabled thread even after frozen state is cleared
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "run" })));

        // Unrelated frozen thread remains intact until its own cleanup
        remove_lyra_session_config(&other_tid);
        let (other_off_tools, other_off_note) = lyra_tools_for(&other_tid);
        assert_eq!(tool_shape(&other_off_tools), frozen_shape);
        assert!(other_off_note.contains("[会话内指挥模式已关闭]"));

        cleanup_deleted_threads(std::slice::from_ref(&other_tid));
    }

    #[test]
    fn unenabled_nova_thread_hard_blocks_delegate_actions_while_permitting_inspection_and_external_callers()
    {
        let mut file = SessionDelegatesFile::default();
        let active = HashMap::new();
        let blocked_actions = ["run", " run ", "", "   ", "list_models", "list_sessions"];
        let allowed_actions = ["get_config", "status", "read", "cancel", "close"];

        // 1. Nova thread with NO SessionDelegateConfig -> blocks run/empty/list_models/list_sessions
        for action in blocked_actions {
            assert!(
                should_block_unenabled_thread_delegate_call(Some("t-cli"), None, action),
                "expected Nova thread with no config to block action={action:?}"
            );
        }
        for action in allowed_actions {
            assert!(
                !should_block_unenabled_thread_delegate_call(Some("t-cli"), None, action),
                "expected Nova thread with no config to permit action={action:?}"
            );
        }
        let no_cfg_payload = format_get_config_payload(Some("t-cli"), None, &active);
        assert_eq!(no_cfg_payload["commander_thread_id"], json!("t-cli"));
        assert_eq!(no_cfg_payload["enabled"], json!(false));
        assert_eq!(no_cfg_payload["allowed"], json!(false));
        assert_eq!(
            no_cfg_payload["message"],
            json!(DELEGATE_GET_CONFIG_DISABLED_MESSAGE)
        );
        assert!(no_cfg_payload.get("brief").is_none());

        // 2. Nova thread with SessionDelegateConfig { enabled: false } -> same hard-block & get_config payload
        let mut disabled_input = sample_session_input("t-cli");
        disabled_input.enabled = false;
        let disabled_cfg = set_session_config_in_file(&mut file, disabled_input, 1000).unwrap();
        for action in blocked_actions {
            assert!(
                should_block_unenabled_thread_delegate_call(
                    Some("t-cli"),
                    Some(&disabled_cfg),
                    action
                ),
                "expected disabled Nova thread to block action={action:?}"
            );
        }
        for action in allowed_actions {
            assert!(
                !should_block_unenabled_thread_delegate_call(
                    Some("t-cli"),
                    Some(&disabled_cfg),
                    action
                ),
                "expected disabled Nova thread to permit action={action:?}"
            );
        }
        let disabled_payload =
            format_get_config_payload(Some("t-cli"), Some(&disabled_cfg), &active);
        assert_eq!(disabled_payload["commander_thread_id"], json!("t-cli"));
        assert_eq!(disabled_payload["enabled"], json!(false));
        assert_eq!(disabled_payload["allowed"], json!(false));
        assert_eq!(
            disabled_payload["message"],
            json!(DELEGATE_GET_CONFIG_DISABLED_MESSAGE)
        );
        assert_eq!(
            disabled_payload["stage_enforcement_rule"],
            json!(DELEGATE_GET_CONFIG_DISABLED_MESSAGE)
        );
        assert!(disabled_payload.get("brief").is_none());

        // 3. Enabled Nova thread (enabled: true) -> NOT blocked for any action
        let enabled_cfg =
            set_session_config_in_file(&mut file, sample_session_input("t-cli"), 2000).unwrap();
        for action in blocked_actions.into_iter().chain(allowed_actions) {
            assert!(
                !should_block_unenabled_thread_delegate_call(
                    Some("t-cli"),
                    Some(&enabled_cfg),
                    action
                ),
                "expected enabled Nova thread to allow action={action:?}"
            );
        }
        let enabled_payload =
            format_get_config_payload(Some("t-cli"), Some(&enabled_cfg), &active);
        assert_eq!(enabled_payload["enabled"], json!(true));
        assert_eq!(enabled_payload["allowed"], json!(true));
        assert!(enabled_payload.get("message").is_none());
        assert!(enabled_payload["brief"].is_string());

        // 4. External non-Nova MCP callers (commander_thread_id = None or empty) -> unaffected
        for caller in [None, Some(""), Some("   ")] {
            for action in blocked_actions.into_iter().chain(allowed_actions) {
                assert!(
                    !should_block_unenabled_thread_delegate_call(caller, None, action),
                    "expected external caller ({caller:?}) to remain unaffected for action={action:?}"
                );
            }
        }
        let ext_payload = format_get_config_payload(None, None, &active);
        assert_eq!(ext_payload["enabled"], json!(false));
        assert_eq!(ext_payload["allowed"], json!(true));
        assert!(ext_payload.get("message").is_none());
    }

    #[tokio::test]
    async fn disabled_frozen_lyra_thread_blocks_run_and_permits_read_only_or_cleanup_actions() {
        let tid = format!("lyra-guard-{}", uuid::Uuid::new_v4());
        let mut file = SessionDelegatesFile::default();

        // Never-enabled thread is also hard-blocked by the unified gate for run/empty/list_*
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "run" })));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({})));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_models" })));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_sessions" })));
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "get_config" })));

        // Enable & freeze via lyra_tools_for -> allowed while enabled
        let cfg = set_session_config_in_file(&mut file, sample_session_input(&tid), 1000).unwrap();
        sync_lyra_session_config(&cfg);
        assert_eq!(lyra_tools_for(&tid).0.len(), 1);
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "run" })));
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({})));
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_models" })));
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_sessions" })));

        // Disable config -> unified gate blocks "run", omitted/empty action, "list_models", "list_sessions"
        let mut off = sample_session_input(&tid);
        off.enabled = false;
        let cfg_off = set_session_config_in_file(&mut file, off, 2000).unwrap();
        sync_lyra_session_config(&cfg_off);

        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "run" })));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": " run " })));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({})));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "" })));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_models" })));
        assert!(should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_sessions" })));

        // Direct execute_lyra_delegate rejects immediately with the exact unified Chinese message
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        for blocked_args in [
            json!({ "action": "run", "prompt": "hi" }),
            json!({ "prompt": "hi" }),
            json!({ "action": "list_models" }),
            json!({ "action": "list_sessions" }),
        ] {
            let err = execute_lyra_delegate(
                &tid,
                blocked_args.clone(),
                cancelled.clone(),
                None,
            )
            .await
            .unwrap_err();
            assert_eq!(
                err, DELEGATE_DISABLED_BLOCK_ERROR,
                "unexpected error for args={blocked_args}"
            );
        }

        // Inspection & cleanup actions remain permitted
        for action in ["get_config", "status", "read", "cancel", "close"] {
            assert!(
                !should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": action })),
                "expected action={action} to remain permitted when disabled"
            );
        }

        // Re-enabling lifts the block immediately
        let cfg_re = set_session_config_in_file(&mut file, sample_session_input(&tid), 3000).unwrap();
        sync_lyra_session_config(&cfg_re);
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "run" })));
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({})));
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_models" })));
        assert!(!should_block_disabled_lyra_delegate_call(&tid, &json!({ "action": "list_sessions" })));

        remove_lyra_session_config(&tid);
        cleanup_deleted_threads(std::slice::from_ref(&tid));
    }

    #[test]
    fn build_commander_brief_renders_targets_existing_thread_and_stages() {
        let mut file = SessionDelegatesFile::default();
        let mut input = sample_session_input("cmd-brief");
        input.targets.push(DelegateTarget {
            id: "t2".into(),
            alias: "review-chat".into(),
            name: "审查会话".into(),
            mode: DelegateTargetMode::ExistingThread,
            target_thread_id: "existing-tid-99".into(),
            role_note: "专做代码评审".into(),
            ..Default::default()
        });
        let cfg = set_session_config_in_file(&mut file, input, 1000).unwrap();

        let mut active = HashMap::new();
        active.insert("gpt".to_string(), "sticky-gpt-42".to_string());

        let brief = build_commander_brief(&cfg, &active, false);
        assert!(!brief.contains("会话内指挥配置已更新"));
        assert!(brief.contains("[会话内指挥协作者]"));
        assert!(brief.contains("【强制阶段分工】"));
        assert!(brief.contains("1. [主模型/当前会话亲自负责 — 严禁委派给目标] 方案拆解 — 明确边界与改动文件"));
        assert!(brief.contains("2. [驱动 gpt 执行] 编码实现 — 交付可运行代码与测试"));
        assert!(brief.contains("3. [主模型/当前会话亲自负责 — 严禁委派给目标] 验收与继续 — 不满意继续追问修改"));
        assert!(brief.contains("硬性分工约束"));
        assert!(brief.contains("第 1 阶段「方案拆解」"));
        assert!(brief.contains("若目标角色说明与上述阶段分工存在冲突，一律以阶段分工为准。"));
        // Stage ownership block MUST appear before target list & tool call examples
        let stages_pos = brief.find("【强制阶段分工】").unwrap();
        let targets_pos = brief.find("可指挥目标：").unwrap();
        let usage_pos = brief.find("使用方式：").unwrap();
        assert!(stages_pos < targets_pos);
        assert!(targets_pos < usage_pos);

        assert!(brief.contains("`gpt`"));
        assert!(brief.contains("local-codex/gpt-5.4 (high)"));
        assert!(brief.contains("续聊原会话"));
        assert!(brief.contains("sticky-gpt-42"));
        assert!(brief.contains("不要重复开新会话"));
        assert!(brief.contains("已有会话 `existing-tid-99`"));
        assert!(brief.contains("nova_delegate(action=\"run\""));
        assert!(brief.contains("new_session=true"));
        assert!(brief.contains("wait_sec=60"));
        assert!(brief.contains("background=true"));
        assert!(brief.contains("action=\"status\""));

        // Update banner appears prominently when is_update == true
        let updated_brief = build_commander_brief(&cfg, &active, true);
        assert!(updated_brief.starts_with(
            "[会话内指挥配置已更新 · 第 1 版] 请立即以本条最新分工为准，完全覆盖此前对话中所有旧的阶段约定与协作方式。"
        ));

        // Conflicting "自主规划" role_note is neutralized when a SelfSession planning stage exists
        let mut conflict_input = sample_session_input("cmd-conflict");
        conflict_input.targets[0].role_note = "接收清晰提示词后自主规划并完成执行，返回明确结果。".into();
        let conflict_cfg = set_session_config_in_file(&mut file, conflict_input, 1500).unwrap();
        assert!(has_self_planning_stage(&conflict_cfg));
        let conflict_brief = build_commander_brief(&conflict_cfg, &HashMap::new(), true);
        assert!(!conflict_brief.contains("自主规划"));
        assert!(conflict_brief.contains("严格按主模型给出的方案与步骤执行"));

        // When planning is owned by Target (not SelfSession), "自主规划" is preserved
        let mut target_plan_input = sample_session_input("cmd-target-plan");
        target_plan_input.targets[0].role_note = "接收清晰提示词后自主规划并完成执行。".into();
        target_plan_input.stages = vec![
            DelegateStage {
                id: "s1".into(),
                name: "整理提示词".into(),
                owner: DelegateStageOwner::SelfSession,
                target_alias: String::new(),
                note: "提炼背景与验收标准".into(),
            },
            DelegateStage {
                id: "s2".into(),
                name: "执行任务".into(),
                owner: DelegateStageOwner::Target,
                target_alias: "gpt".into(),
                note: "交给目标会话自主规划并执行".into(),
            },
        ];
        let target_plan_cfg =
            set_session_config_in_file(&mut file, target_plan_input, 1800).unwrap();
        assert!(!has_self_planning_stage(&target_plan_cfg));
        assert_eq!(
            effective_target_role_note(&target_plan_cfg.targets[0], false),
            "接收清晰提示词后自主规划并完成执行。"
        );

        // Verify reuse_session == false target clearly states new session per delegation
        let mut fresh_input = sample_session_input("cmd-fresh");
        fresh_input.targets[0].reuse_session = false;
        let fresh_cfg = set_session_config_in_file(&mut file, fresh_input, 2000).unwrap();
        let fresh_brief = build_commander_brief(&fresh_cfg, &HashMap::new(), false);
        assert!(fresh_brief.contains("每次新建会话"));
    }

    #[test]
    fn build_brief_payload_implements_contract_dedup_update_and_revocation() {
        let mut file = SessionDelegatesFile::default();
        let active = HashMap::new();

        // 1. No config & never briefed -> None
        assert!(build_brief_payload_for_config(None, &active, None).is_none());
        assert!(build_brief_payload_for_config(None, &active, Some(0)).is_none());

        // 2. Initial enabled config (rev 1, last_sent = None) -> initial brief without update banner
        let cfg_v1 =
            set_session_config_in_file(&mut file, sample_session_input("cli-1"), 1000).unwrap();
        let p1 = build_brief_payload_for_config(Some(&cfg_v1), &active, None).unwrap();
        assert_eq!(p1.revision, 1);
        assert!(p1.enabled);
        assert_eq!(p1.brief.matches(crate::lyra::prompt::SIMPLE_CODE_RULES).count(), 1);
        assert!(!p1.brief.contains("会话内指挥配置已更新"));
        let p1_json = serde_json::to_value(&p1).unwrap();
        assert_eq!(p1_json["revision"], json!(1));
        assert_eq!(p1_json["enabled"], json!(true));
        assert!(p1_json["brief"].as_str().unwrap().contains("【强制阶段分工】"));

        // 3. Same revision -> None (dedup)
        assert!(build_brief_payload_for_config(Some(&cfg_v1), &active, Some(1)).is_none());

        // 4. Updated config (rev 2, last_sent = Some(1)) -> update brief with override banner
        let cfg_v2 =
            set_session_config_in_file(&mut file, sample_session_input("cli-1"), 2000).unwrap();
        assert_eq!(cfg_v2.revision, 2);
        let p2 = build_brief_payload_for_config(Some(&cfg_v2), &active, Some(1)).unwrap();
        assert_eq!(p2.revision, 2);
        assert!(p2.enabled);
        assert!(!p2.brief.contains(crate::lyra::prompt::SIMPLE_CODE_RULES));
        assert!(p2.brief.starts_with("[会话内指挥配置已更新 · 第 2 版]"));

        // Even when last_sent is None (fresh reload/tab), rev > 1 marks is_update = true
        let p2_reload = build_brief_payload_for_config(Some(&cfg_v2), &active, None).unwrap();
        assert!(p2_reload.brief.starts_with("[会话内指挥配置已更新 · 第 2 版]"));

        // 5. Disabled config after previously briefed -> one-shot revocation payload
        let mut off_input = sample_session_input("cli-1");
        off_input.enabled = false;
        let cfg_off = set_session_config_in_file(&mut file, off_input, 3000).unwrap();
        let revoked = build_brief_payload_for_config(Some(&cfg_off), &active, Some(2)).unwrap();
        assert_eq!(revoked.revision, 0);
        assert!(!revoked.enabled);
        assert_eq!(revoked.brief, DELEGATE_REVOCATION_NOTICE);

        // Disabled config when never briefed or already revoked -> None
        assert!(build_brief_payload_for_config(Some(&cfg_off), &active, None).is_none());
        assert!(build_brief_payload_for_config(Some(&cfg_off), &active, Some(0)).is_none());

        // Cleared config (None) after previously briefed -> one-shot revocation payload
        let cleared = build_brief_payload_for_config(None, &active, Some(2)).unwrap();
        assert_eq!(cleared.revision, 0);
        assert!(!cleared.enabled);
        assert_eq!(cleared.brief, DELEGATE_REVOCATION_NOTICE);
    }

    #[test]
    fn sticky_threads_persist_roundtrip_and_reset_cleanly() {
        let dir =
            std::env::temp_dir().join(format!("nova-sticky-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("session-delegates.json");
        let mut file = SessionDelegatesFile::default();

        assert_eq!(sticky_thread_key("cmd-1", "GPT"), "cmd-1::gpt");
        set_sticky_thread_in_file(&mut file, "cmd-1", "GPT", "child-gpt-1");
        set_sticky_thread_in_file(
            &mut file,
            "cmd-1",
            "local-codex/gpt-5.4",
            "child-standalone-1",
        );
        set_sticky_thread_in_file(&mut file, "cmd-2", "gpt", "child-other-2");

        save_file(&path, &file).unwrap();
        let mut reloaded = load_file(&path).unwrap();

        assert_eq!(
            get_sticky_thread_in_file(&reloaded, "cmd-1", "gpt").as_deref(),
            Some("child-gpt-1")
        );
        assert_eq!(
            get_sticky_thread_in_file(&reloaded, "cmd-1", "LOCAL-CODEX/GPT-5.4").as_deref(),
            Some("child-standalone-1")
        );
        let listed = list_sticky_threads_for_commander(&reloaded, "cmd-1");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed.get("gpt").map(String::as_str), Some("child-gpt-1"));

        // Switching target to reuse_session == false prunes only that target's sticky entry
        let mut cfg_input = sample_session_input("cmd-1");
        cfg_input.targets[0].reuse_session = false;
        let cfg = set_session_config_in_file(&mut reloaded, cfg_input, 1000).unwrap();
        prune_sticky_for_session_config_in_file(&mut reloaded, &cfg);
        assert!(get_sticky_thread_in_file(&reloaded, "cmd-1", "gpt").is_none());
        assert_eq!(
            get_sticky_thread_in_file(&reloaded, "cmd-1", "local-codex/gpt-5.4").as_deref(),
            Some("child-standalone-1")
        );

        // Reset specific target alias vs reset all for commander
        set_sticky_thread_in_file(&mut reloaded, "cmd-1", "gpt", "child-gpt-2");
        assert_eq!(reset_sticky_threads_in_file(&mut reloaded, "cmd-1", Some("GPT")), 1);
        assert!(get_sticky_thread_in_file(&reloaded, "cmd-1", "gpt").is_none());
        assert_eq!(reset_sticky_threads_in_file(&mut reloaded, "cmd-1", None), 1);
        assert!(list_sticky_threads_for_commander(&reloaded, "cmd-1").is_empty());
        // Other commander untouched
        assert_eq!(
            get_sticky_thread_in_file(&reloaded, "cmd-2", "gpt").as_deref(),
            Some("child-other-2")
        );

        // Removing by driven thread ID (action=close)
        assert_eq!(
            remove_sticky_for_driven_thread_in_file(&mut reloaded, "child-other-2"),
            1
        );
        assert!(reloaded.sticky_threads.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn acp_brief_tracker_handles_initial_update_rollback_clear_and_revocation() {
        let tracker = AcpBriefTracker::default();
        let mut file = SessionDelegatesFile::default();
        let active = HashMap::new();

        // Revision 1 enabled -> injects once with prev_rev = None, applied_rev = Some(1)
        let cfg_v1 =
            set_session_config_in_file(&mut file, sample_session_input("acp-1"), 1000).unwrap();
        let (prev1, applied1, brief1) = tracker
            .prefix_if_needed("acp-1", Some(&cfg_v1), &active)
            .unwrap();
        assert_eq!(prev1, None);
        assert_eq!(applied1, Some(1));
        assert!(brief1.contains("nova_delegate"));
        assert_eq!(brief1.matches(crate::lyra::prompt::SIMPLE_CODE_RULES).count(), 1);
        assert!(!brief1.contains("会话内指挥配置已更新"));

        // Same revision -> None (dedup)
        assert!(tracker
            .prefix_if_needed("acp-1", Some(&cfg_v1), &active)
            .is_none());

        // Edited config (revision 2) -> re-injects with update banner & prev_rev = Some(1), applied_rev = Some(2)
        let mut edited = sample_session_input("acp-1");
        edited.stages.clear();
        let cfg_v2 = set_session_config_in_file(&mut file, edited, 2000).unwrap();
        assert_eq!(cfg_v2.revision, 2);
        let (prev2, applied2, brief2) = tracker
            .prefix_if_needed("acp-1", Some(&cfg_v2), &active)
            .unwrap();
        assert_eq!(prev2, Some(1));
        assert_eq!(applied2, Some(2));
        assert!(brief2.starts_with("[会话内指挥配置已更新 · 第 2 版]"));
        assert!(!brief2.contains(crate::lyra::prompt::SIMPLE_CODE_RULES));
        assert!(tracker
            .prefix_if_needed("acp-1", Some(&cfg_v2), &active)
            .is_none());

        // Stale preempted Run 1 CAS rollback (expected_applied_rev = Some(1)) MUST NOT clobber Run 2's rev 2!
        tracker.rollback("acp-1", applied1, prev1);
        assert!(tracker
            .prefix_if_needed("acp-1", Some(&cfg_v2), &active)
            .is_none());

        // Matching CAS rollback after failed/cancelled Run 2 restores rev 1 so retry re-injects rev 2
        tracker.rollback("acp-1", applied2, prev2);
        let (prev2_retry, applied2_retry, brief2_retry) = tracker
            .prefix_if_needed("acp-1", Some(&cfg_v2), &active)
            .unwrap();
        assert_eq!(prev2_retry, Some(1));
        assert_eq!(applied2_retry, Some(2));
        assert!(brief2_retry.starts_with("[会话内指挥配置已更新 · 第 2 版]"));

        // clear_thread (new ACP session created/rebuilt) forces re-injection on next turn
        tracker.clear_thread("acp-1");
        let (prev_rebuilt, applied_rebuilt, brief_rebuilt) = tracker
            .prefix_if_needed("acp-1", Some(&cfg_v2), &active)
            .unwrap();
        assert_eq!(prev_rebuilt, None);
        assert_eq!(applied_rebuilt, Some(2));
        assert!(brief_rebuilt.contains("nova_delegate"));

        // Disabled (revision 3) -> emits one-shot revocation notice (applied_rev = None), then None
        let mut off = sample_session_input("acp-1");
        off.enabled = false;
        let cfg_v3 = set_session_config_in_file(&mut file, off, 3000).unwrap();
        let (prev_revoked, applied_revoked, revoked_msg) = tracker
            .prefix_if_needed("acp-1", Some(&cfg_v3), &active)
            .unwrap();
        assert_eq!(prev_revoked, Some(2));
        assert_eq!(applied_revoked, None);
        assert_eq!(revoked_msg, DELEGATE_REVOCATION_NOTICE);
        assert!(tracker
            .prefix_if_needed("acp-1", Some(&cfg_v3), &active)
            .is_none());

        // Matching CAS rollback on failed revocation turn re-delivers the revocation notice
        tracker.rollback("acp-1", applied_revoked, prev_revoked);
        let (prev_revoked_retry, applied_revoked_retry, revoked_retry) = tracker
            .prefix_if_needed("acp-1", Some(&cfg_v3), &active)
            .unwrap();
        assert_eq!(prev_revoked_retry, Some(2));
        assert_eq!(applied_revoked_retry, None);
        assert_eq!(revoked_retry, DELEGATE_REVOCATION_NOTICE);

        // Re-enabled (revision 4) -> injects cleanly with update banner
        let cfg_v4 =
            set_session_config_in_file(&mut file, sample_session_input("acp-1"), 4000).unwrap();
        let (prev4, applied4, brief4) = tracker
            .prefix_if_needed("acp-1", Some(&cfg_v4), &active)
            .unwrap();
        assert_eq!(prev4, None);
        assert_eq!(applied4, Some(4));
        assert!(brief4.starts_with("[会话内指挥配置已更新 · 第 4 版]"));

        // Stale revocation rollback (expected_applied_rev = None) MUST NOT clobber newer rev 4!
        tracker.rollback("acp-1", applied_revoked_retry, prev_revoked_retry);
        assert!(tracker
            .prefix_if_needed("acp-1", Some(&cfg_v4), &active)
            .is_none());
    }

    #[test]
    fn sticky_role_note_update_and_get_config_stage_enforcement_work() {
        // 1. Sticky role_note prompt composition across turns
        let first = build_target_role_prompt_block(
            "GPT",
            true,
            None,
            false,
            Some("接收清晰提示词后自主规划并完成执行。"),
            false,
        )
        .unwrap();
        assert!(first.starts_with("[角色说明 · GPT]"));
        assert!(first.contains("自主规划"));

        // Unchanged turn 2 -> None
        assert!(build_target_role_prompt_block(
            "GPT",
            false,
            Some("接收清晰提示词后自主规划并完成执行。"),
            false,
            Some("接收清晰提示词后自主规划并完成执行。"),
            false,
        )
        .is_none());

        // Turn 2 with role_note changed -> [协作分工已更新 · GPT]
        let updated_role = build_target_role_prompt_block(
            "GPT",
            false,
            Some("接收清晰提示词后自主规划并完成执行。"),
            false,
            Some("严格按主模型给出的方案与步骤落地编码实现，不要擅自重新规划。"),
            true,
        )
        .unwrap();
        assert!(updated_role.starts_with("[协作分工已更新 · GPT]"));
        assert!(updated_role.contains("不要擅自重新规划"));

        // Turn 2 where role_note stayed identical (non-conflicting) but self_planning switched false -> true
        let switched_planning = build_target_role_prompt_block(
            "GPT",
            false,
            Some("按要求编码并补齐测试"),
            false,
            Some("按要求编码并补齐测试"),
            true,
        )
        .unwrap();
        assert!(switched_planning.starts_with("[协作分工已更新 · GPT]"));
        assert!(switched_planning.contains("立即停止自主规划"));

        // 2. action_get_config exposes owner_label, stage_enforcement_rule & sanitizes conflicting role_note
        let mut file = SessionDelegatesFile::default();
        let mut cfg_input = sample_session_input("cmd-cfg");
        cfg_input.targets[0].role_note = "接收清晰提示词后自主规划并完成执行。".into();
        let cfg = set_session_config_in_file(&mut file, cfg_input, 1000).unwrap();
        let get_cfg = format_get_config_payload(Some("cmd-cfg"), Some(&cfg), &HashMap::new());
        assert_eq!(
            get_cfg["stages"][0]["owner_label"],
            json!("主模型（当前会话）亲自负责，严禁委派给目标")
        );
        assert_eq!(
            get_cfg["stages"][1]["owner_label"],
            json!("交给目标协作者执行")
        );
        let sanitized_role = get_cfg["targets"][0]["role_note"].as_str().unwrap();
        assert!(!sanitized_role.contains("自主规划"));
        assert!(sanitized_role.contains("不要自行重新规划"));
        let rule = get_cfg["stage_enforcement_rule"].as_str().unwrap();
        assert!(rule.contains("硬性分工约束"));
        assert!(rule.contains("第 1 阶段「方案拆解」"));
        assert!(rule.contains("一律以阶段分工为准"));

        // 3. Compact stage_reminder for action_run responses
        let reminder = build_compact_stage_reminder(&cfg).unwrap();
        assert!(reminder.contains("第 1 版"));
        assert!(reminder.contains("1.[主模型亲自负责]方案拆解"));
        assert!(reminder.contains("2.[驱动gpt执行]编码实现"));
        assert!(reminder.contains("严禁委派给目标"));

        // No SelfSession stages -> None
        let mut all_target = sample_session_input("cmd-all-target");
        all_target.stages = vec![DelegateStage {
            id: "s1".into(),
            name: "编码".into(),
            owner: DelegateStageOwner::Target,
            target_alias: "gpt".into(),
            note: String::new(),
        }];
        let all_target_cfg = set_session_config_in_file(&mut file, all_target, 2000).unwrap();
        assert!(build_compact_stage_reminder(&all_target_cfg).is_none());
    }

    #[test]
    fn fuzzy_model_resolution_matches_gpt_variants_and_exact_ids() {
        let options_json = json!({
            "configOptions": [{
                "id": "model",
                "options": [
                    { "value": "deepseek/deepseek-chat", "name": "DeepSeek / DeepSeek Chat" },
                    { "value": "openrouter/openai/gpt-5.4", "name": "OpenRouter / GPT-5.4" },
                    { "value": "local-codex/gpt-5.4", "name": "本地 Codex / GPT-5.4" },
                    { "value": "local-codex/gpt-5.4/variant/high", "name": "本地 Codex / GPT-5.4 · High" },
                    { "value": "local-claude-code/claude-sonnet-4-5", "name": "本地 Claude / Sonnet 4.5" }
                ]
            }]
        });
        let choices = extract_model_choices_from_options(&options_json);
        assert_eq!(choices.len(), 5);

        assert_eq!(fuzzy_resolve_model("", &choices).unwrap(), None);
        assert_eq!(
            fuzzy_resolve_model("deepseek/deepseek-chat", &choices).unwrap(),
            Some("deepseek/deepseek-chat".into())
        );
        assert_eq!(
            fuzzy_resolve_model("gpt-5.4", &choices).unwrap(),
            Some("local-codex/gpt-5.4".into())
        );
        assert_eq!(
            fuzzy_resolve_model("gpt", &choices).unwrap(),
            Some("local-codex/gpt-5.4".into())
        );
        assert_eq!(
            fuzzy_resolve_model("gpt-5.4 high", &choices).unwrap(),
            Some("local-codex/gpt-5.4/variant/high".into())
        );
        assert_eq!(
            fuzzy_resolve_model("custom/my-model", &choices).unwrap(),
            Some("custom/my-model".into())
        );
        assert!(fuzzy_resolve_model("nonexistent-xyz", &choices).is_err());

        // Empty cache passthrough
        let empty: Vec<ModelChoice> = Vec::new();
        assert_eq!(
            fuzzy_resolve_model("gpt-5.4", &empty).unwrap(),
            Some("gpt-5.4".into())
        );
    }

    #[test]
    fn resolve_run_wait_and_notify_handles_mcp_clamps_zero_and_background() {
        // Default: wait_sec=60, background=false, notify=false
        assert_eq!(resolve_run_wait_and_notify(&json!({}), 120), (60, false, false));
        assert_eq!(resolve_run_wait_and_notify(&json!({}), 600), (60, false, false));

        // MCP clamp at 120s vs native Lyra cap at 600s
        assert_eq!(
            resolve_run_wait_and_notify(&json!({ "wait_sec": 300 }), 120),
            (120, false, false)
        );
        assert_eq!(
            resolve_run_wait_and_notify(&json!({ "wait_sec": 300 }), 600),
            (300, false, false)
        );
        assert_eq!(
            resolve_run_wait_and_notify(&json!({ "wait_sec": 999 }), 600),
            (600, false, false)
        );

        // Explicit wait_sec=0 (instant async launch without auto-notify unless opted in)
        assert_eq!(
            resolve_run_wait_and_notify(&json!({ "wait_sec": 0 }), 120),
            (0, false, false)
        );
        assert_eq!(
            resolve_run_wait_and_notify(
                &json!({ "wait_sec": 45, "notify_on_complete": true }),
                120
            ),
            (45, false, true)
        );

        // background=true forces wait_sec=0 and defaults notify_on_complete=true
        assert_eq!(
            resolve_run_wait_and_notify(&json!({ "background": true, "wait_sec": 50 }), 120),
            (0, true, true)
        );
        assert_eq!(
            resolve_run_wait_and_notify(
                &json!({ "background": true, "notify_on_complete": false }),
                120
            ),
            (0, true, false)
        );
    }

    #[test]
    fn resolve_chain_root_id_walks_ancestors_and_guards_cycles_and_dangling_parents() {
        use crate::threads::{AgentKind, Thread};

        let mut root = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        root.id = "root".into();
        let mut stage1 = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        stage1.id = "stage-1".into();
        stage1.parent_thread_id = Some("root".into());
        let mut stage2 = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        stage2.id = "stage-2".into();
        stage2.parent_thread_id = Some("stage-1".into());

        // Dangling ancestor (deleted parent)
        let mut orphan = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        orphan.id = "orphan".into();
        orphan.parent_thread_id = Some("deleted-parent".into());

        // Cycle a <-> b
        let mut cyc_a = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        cyc_a.id = "cyc-a".into();
        cyc_a.parent_thread_id = Some("cyc-b".into());
        let mut cyc_b = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        cyc_b.id = "cyc-b".into();
        cyc_b.parent_thread_id = Some("cyc-a".into());

        let threads = vec![root, stage1, stage2, orphan, cyc_a, cyc_b];
        assert_eq!(resolve_chain_root_id(&threads, "root"), "root");
        assert_eq!(resolve_chain_root_id(&threads, "stage-1"), "root");
        assert_eq!(resolve_chain_root_id(&threads, "stage-2"), "root");
        assert_eq!(resolve_chain_root_id(&threads, "orphan"), "orphan");
        // Cycle guard terminates without looping infinitely
        let resolved_cycle = resolve_chain_root_id(&threads, "cyc-a");
        assert!(resolved_cycle == "cyc-a" || resolved_cycle == "cyc-b");
    }

    #[test]
    fn running_next_action_and_background_completion_callback_format_cleanly() {
        let sync_hint = format_running_next_action("sess-1", false);
        assert!(sync_hint.contains("action=\"status\""));
        assert!(sync_hint.contains("sess-1"));
        assert!(sync_hint.contains("wait_sec=60"));

        let bg_hint = format_running_next_action("sess-2", true);
        assert!(bg_hint.contains("自动回调"));
        assert!(bg_hint.contains("sess-2"));

        let ok_msg = format_background_completion_callback(
            "GPT 编码助手",
            "gpt",
            "sess-1",
            DelegationStatus::Completed,
            2,
            "全部测试通过",
            None,
            None,
        );
        assert!(ok_msg.contains("[后台委派已完成]"));
        assert!(ok_msg.contains("GPT 编码助手（gpt）"));
        assert!(ok_msg.contains("session_id：sess-1"));
        assert!(ok_msg.contains("completed"));
        assert!(ok_msg.contains("轮次：2"));
        assert!(ok_msg.contains("全部测试通过"));

        // Background callback includes updated stage-ownership notice if config changed while running
        let mut file = SessionDelegatesFile::default();
        let cfg_v1 =
            set_session_config_in_file(&mut file, sample_session_input("cmd-cb"), 1000).unwrap();
        assert!(
            build_callback_config_update_notice(1, Some(&cfg_v1), &HashMap::new()).is_none()
        );
        let cfg_v2 =
            set_session_config_in_file(&mut file, sample_session_input("cmd-cb"), 2000).unwrap();
        let cb_notice =
            build_callback_config_update_notice(1, Some(&cfg_v2), &HashMap::new()).unwrap();
        assert!(cb_notice.contains("指挥配置已在后台任务运行期间更新 · 第 2 版"));
        assert!(cb_notice.contains("硬性分工约束"));
        let cb_with_notice = format_background_completion_callback(
            "GPT 编码助手",
            "gpt",
            "sess-1",
            DelegationStatus::Completed,
            2,
            "全部测试通过",
            None,
            Some(&cb_notice),
        );
        assert!(cb_with_notice.contains("指挥配置已在后台任务运行期间更新 · 第 2 版"));

        // Background callback emits revocation notice if config was disabled/cleared while running
        let cb_revoked = build_callback_config_update_notice(2, None, &HashMap::new()).unwrap();
        assert_eq!(cb_revoked, DELEGATE_REVOCATION_NOTICE);

        let huge_output = "A".repeat(2500);
        let clipped_msg = format_background_completion_callback(
            "gpt",
            "gpt",
            "sess-big",
            DelegationStatus::Completed,
            1,
            &huge_output,
            None,
            None,
        );
        assert!(clipped_msg.contains("输出已截断"));
        assert!(clipped_msg.contains("action=\"read\", session_id=\"sess-big\""));

        let err_msg = format_background_completion_callback(
            "GPT",
            "gpt",
            "sess-err",
            DelegationStatus::Failed,
            1,
            "",
            Some("network error"),
            None,
        );
        assert!(err_msg.contains("failed"));
        assert!(err_msg.contains("错误：network error"));

        assert!(is_retryable_callback_busy_error(
            "Antigravity 当前轮次仍在运行，请等待结束后再发送"
        ));
        assert!(is_retryable_callback_busy_error("会话正在运行，请先停止"));
        assert!(!is_retryable_callback_busy_error("线程不存在"));
        assert!(!is_retryable_callback_busy_error("终端会话不支持发送 AI 消息"));
    }
}
