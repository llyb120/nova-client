//! Planner and verifier are roles within a model conversation. Ordinary workers
//! keep their independent, alias-based bindings (even if named "planner").
use super::types::{
    AdvisorRole, DelegateRunnerKind, DelegateTarget, DelegateTargetMode, SessionDelegateConfig,
};

impl AdvisorRole {
    fn alias(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Verifier => "verifier",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Planner => "规划器",
            Self::Verifier => "验证器",
        }
    }

    pub(super) fn instructions(self) -> &'static str {
        match self {
            Self::Planner => "本轮只负责规划。结合需求和现有代码，给出满足当前需求的最简单完整实现方案，说明可直接复用或修改的位置、关键机制、风险和验收标准。区分真实输入边界与已验证的内部契约。新增抽象、兼容分支或兜底时，说明具体需求或现有调用依据。只把确有必要的设计限制写成验收约束。追问时基于已有方案修订。由主模型实现，请勿修改文件。",
            Self::Verifier => "本轮只负责验证。对照最新需求、当前方案和验收标准，独立检查实际改动与测试证据。只按明确约束核对复用、抽象和容错边界，接受满足约束的等价实现。不要因个人风格否决实现，也不要为假想风险要求额外封装或兜底。区分已通过、未通过和无法验证的项，给出问题位置、依据和复验建议。由主模型修复，请勿修改文件。",
        }
    }
}

pub(super) fn normalize_targets(targets: &mut [DelegateTarget]) -> Result<(), String> {
    for target in targets.iter() {
        if target.runner.cli_mode().is_some() {
            if target.advisor_role.is_none() || target.terminal_menu_id.trim().is_empty() {
                return Err("终端 CLI 只能由规划器或验证器通过终端菜单选择".into());
            }
        } else if !target.terminal_menu_id.is_empty() {
            return Err("请选择有效的终端 CLI".into());
        }
    }
    if !targets.iter().any(|t| t.advisor_role.is_some()) {
        return Ok(());
    }
    let mut seen = Vec::new();
    for target in targets {
        let role = target
            .advisor_role
            .ok_or("规划与验证模式不能混用普通协作者")?;
        if seen.contains(&role) {
            return Err(format!("只能配置一个{}", role.name()));
        }
        if target.mode != DelegateTargetMode::Model
            || (target.runner.cli_mode().is_none() && target.model.trim().is_empty())
        {
            return Err(format!("请为{}选择模型", role.name()));
        }
        seen.push(role);
        target.alias = role.alias().into();
        target.name = role.name().into();
        target.role_note = role.instructions().into();
        target.target_thread_id.clear();
        target.reuse_session = true;
        target.auto_confirm = true;
    }
    Ok(())
}

impl DelegateTarget {
    pub(super) fn session_key(&self) -> String {
        if self.advisor_role.is_none() {
            return self.alias.to_ascii_lowercase();
        }
        // A reasoning effort is a per-turn choice, not a different model.
        let raw = self.model.trim();
        let (base, account) = match self.runner {
            DelegateRunnerKind::CodexCli
            | DelegateRunnerKind::AntigravityCli
            | DelegateRunnerKind::DevinCli => (None, self.terminal_account_id.trim()),
            DelegateRunnerKind::Lyra => (
                raw.rsplit_once("/variant/")
                    .filter(|(_, effort)| !effort.is_empty() && !effort.contains('/')),
                "",
            ),
            DelegateRunnerKind::AntigravityAcp => {
                // Native ACP IDs also use "-high". Only split when the picker
                // confirmed the corresponding effort in the model's display name.
                let split = raw.rsplit_once(':').or_else(|| {
                    raw.rsplit_once('-')
                        .filter(|(_, effort)| *effort == self.reasoning_effort)
                });
                (
                    split.filter(|(_, effort)| {
                        crate::lyra::backend_migration::EFFORTS.contains(effort)
                    }),
                    self.agy_account_id.trim(),
                )
            }
        };
        let model = base.map_or(raw, |(id, _)| id);
        format!(
            "advisor:{}:{}:{}:{}",
            self.runner.as_str(),
            account.len(),
            account,
            model
        )
        .to_ascii_lowercase()
    }
}

impl SessionDelegateConfig {
    pub(super) fn uses_advisors(&self) -> bool {
        self.targets
            .first()
            .is_some_and(|t| t.advisor_role.is_some())
    }

    pub(super) fn shared_advisor_session(&self) -> bool {
        matches!(self.targets.as_slice(), [a, b] if a.advisor_role.is_some() && a.session_key() == b.session_key())
    }

    pub(super) fn advisor_rule(&self) -> String {
        let has = |role| self.targets.iter().any(|t| t.advisor_role == Some(role));
        let plan = if has(AdvisorRole::Planner) {
            "先用 worker=\"planner\" 将需求、约束和必要上下文交给规划器，取得最简单完整的实现方案与验收标准后再实现。需要调整方案时以“修订当前方案”开始说明真实变化；已有当前有效方案无需重复规划。"
        } else {
            "由你自行规划。"
        };
        let verify = if self.shared_advisor_session() {
            "实现后用 worker=\"verifier\" 在规划会话中提交改动位置、测试证据和需求变化，请它按最新方案独立核查。发现问题由你修复，再交给验证器复验。"
        } else if has(AdvisorRole::Verifier) {
            "实现后用 worker=\"verifier\" 提交需求、方案、改动位置与测试结果，请验证器独立核查。发现问题由你修复，再交给验证器复验。"
        } else {
            "由你自行验证。"
        };
        format!("真实代码实施及可能修改工作区的命令受宿主规划/验证门禁；普通只读查询无需调用规划器或验证器。只读任务不能被模型自行升级为实施。{plan}本轮用户附带的图片由 Nova 随委派转交，同一会话可沿用已收到的图片。你是主模型，必须亲自实现、运行测试和修复，禁止把实现委派出去。{verify}根据实际证据汇报结果，说明未验证项。")
    }
}

/// Keep routing under the user's control, even when a model copies the session
/// ID from a previous role or requests a fresh conversation.
pub(super) fn prepare_run(
    args: &mut serde_json::Value,
    config: &SessionDelegateConfig,
) -> Result<(), String> {
    let worker = args
        .get("worker")
        .or_else(|| args.get("target"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target = match worker {
        Some(alias) => config
            .targets
            .iter()
            .find(|t| t.alias.eq_ignore_ascii_case(alias) || t.name == alias),
        None if config.targets.len() == 1 => config.targets.first(),
        None => None,
    }
    .ok_or_else(|| {
        format!(
            "请指定本轮角色 worker，已配置：{}",
            config
                .targets
                .iter()
                .map(|t| t.alias.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let fields = args.as_object_mut().ok_or("指挥参数必须为对象")?;
    for key in [
        "session_id",
        "thread_id",
        "new_session",
        "model",
        "agent_kind",
        "reasoning_effort",
        "auto_confirm",
        "system_prompt",
    ] {
        fields.remove(key);
    }
    fields.insert("worker".into(), target.alias.clone().into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::delegate::{
        build_commander_brief, build_target_role_prompt_block, effective_target_role_note,
        format_get_config_payload,
    };
    use crate::orchestrator::store::{
        get_sticky_thread_in_file, list_sticky_threads_for_commander, load_file,
        reset_sticky_threads_in_file, save_file, set_session_config_in_file,
        set_sticky_thread_in_file,
    };
    use crate::orchestrator::types::SessionDelegatesFile;
    use serde_json::{json, Value};

    fn configure(file: &mut SessionDelegatesFile, verifier: &str) -> SessionDelegateConfig {
        let input = serde_json::from_value(json!({
            "threadId": "main", "enabled": true,
            "targets": [
                {"advisorRole":"planner", "model":"local/strong", "reuseSession":false},
                {"advisorRole":"verifier", "model":verifier}
            ],
            "stages": [
                {"name":"规划", "owner":"target", "targetAlias":"planner"},
                {"name":"实现与测试", "owner":"self"},
                {"name":"验证", "owner":"target", "targetAlias":"verifier"}
            ]
        }))
        .unwrap();
        set_session_config_in_file(file, input, 1).unwrap()
    }

    #[test]
    fn roles_are_explicit_and_cannot_be_redirected_by_tool_arguments() {
        let cfg = configure(
            &mut SessionDelegatesFile::default(),
            "local/strong/variant/high",
        );
        let planner = &cfg.targets[0];
        assert!(planner.reuse_session && planner.auto_confirm);
        assert_eq!(planner.session_key(), cfg.targets[1].session_key());
        let ordinary = DelegateTarget {
            alias: "planner".into(),
            model: planner.model.clone(),
            ..Default::default()
        };
        assert_eq!(ordinary.session_key(), "planner");
        assert_ne!(ordinary.session_key(), planner.session_key());
        assert!(normalize_targets(&mut [planner.clone(), ordinary]).is_err());
        assert!(normalize_targets(&mut [planner.clone(), planner.clone()]).is_err());
        assert!(prepare_run(&mut json!({"worker":"other"}), &cfg).is_err());
        assert!(prepare_run(&mut json!({}), &cfg).is_err());
        let mut args = json!({"worker":"verifier","model":"wrong","session_id":"other",
            "new_session":true,"auto_confirm":true,"prompt":"check","wait_sec":10});
        prepare_run(&mut args, &cfg).unwrap();
        assert_eq!(
            args,
            json!({"worker":"verifier","prompt":"check","wait_sec":10})
        );
        let brief = build_commander_brief(&cfg, &Default::default(), false);
        assert!(brief.contains("worker=\"planner\"") && brief.contains("worker=\"verifier\""));
        assert!(brief.contains("必须亲自实现"));
        assert!(!brief.contains("必须先由你自己亲自调研"));
    }

    #[test]
    fn saved_advisors_use_current_instructions_without_rewriting_custom_workers() {
        let mut cfg = configure(&mut SessionDelegatesFile::default(), "local/strong");
        for target in &mut cfg.targets {
            target.role_note = "旧版说明".into();
        }
        let planner = effective_target_role_note(&cfg.targets[0], false);
        let verifier = effective_target_role_note(&cfg.targets[1], false);
        assert!(planner.contains("最简单完整实现方案") && planner.contains("现有调用依据"));
        assert!(verifier.contains("当前方案") && verifier.contains("接受满足约束的等价实现"));
        cfg.targets[0].advisor_role = None;
        assert_eq!(effective_target_role_note(&cfg.targets[0], false), "旧版说明");
    }

    #[test]
    fn bindings_follow_model_and_commander_and_shared_reset_clears_both_roles() {
        let mut file = SessionDelegatesFile::default();
        let cfg = configure(&mut file, "local/review");
        let planner = cfg.targets[0].session_key();
        let reviewer = cfg.targets[1].session_key();
        assert_ne!(planner, reviewer);
        set_sticky_thread_in_file(&mut file, "main", &planner, "p");
        set_sticky_thread_in_file(&mut file, "main", &reviewer, "v");
        set_sticky_thread_in_file(&mut file, "other", &planner, "other-p");
        let ids = |cfg: &SessionDelegateConfig, file: &SessionDelegatesFile| {
            let active = list_sticky_threads_for_commander(file, "main");
            let payload = format_get_config_payload(Some("main"), Some(cfg), &active);
            let targets = &payload["targets"];
            json!([targets[0]["session_id"], targets[1]["session_id"]])
        };
        assert_eq!(ids(&cfg, &file), json!(["p", "v"]));
        let shared = configure(&mut file, "local/strong");
        assert_eq!(ids(&shared, &file), json!(["p", "p"]));
        assert_eq!(
            reset_sticky_threads_in_file(&mut file, "main", Some("verifier")),
            1
        );
        assert_eq!(ids(&shared, &file), json!([null, null]));
        assert_eq!(
            get_sticky_thread_in_file(&file, "other", &planner).as_deref(),
            Some("other-p")
        );
        let mut acp = cfg.targets[0].clone();
        acp.runner = DelegateRunnerKind::AntigravityAcp;
        assert_ne!(acp.session_key(), planner);
        let high = DelegateTarget {
            model: format!("{}:high", acp.model),
            ..acp.clone()
        };
        assert_eq!(high.session_key(), acp.session_key());
        let mut native = DelegateTarget {
            model: format!("{}-high", acp.model),
            ..acp.clone()
        };
        assert_ne!(native.session_key(), acp.session_key());
        native.reasoning_effort = "high".into();
        assert_eq!(native.session_key(), acp.session_key());
        let other_account = DelegateTarget {
            agy_account_id: "account-2".into(),
            ..acp.clone()
        };
        assert_ne!(acp.session_key(), other_account.session_key());
    }

    #[tokio::test]
    async fn lyra_verifier_receives_planner_history_after_binding_reload() {
        use crate::lyra::turn::tests::{capturing_server, text_reply};
        use crate::orchestrator::advisor_images::AdvisorImages;
        use crate::threads::{AgentKind, Thread};
        let (url, bodies) = capturing_server(vec![
            text_reply("plan-token"),
            text_reply("revised-plan"),
            text_reply("review-token"),
            text_reply("recheck"),
        ])
        .await;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join("alkaid")).unwrap();
        let config = json!({"model":"local/strong","provider":{"local":{
            "api":"openai-completions","options":{"baseURL":url,"apiKey":"test"},
            "models":{"strong":{"name":"Strong","modalities":{"input":["text","image"]}}}}}});
        std::fs::write(root.join("alkaid/config.jsonc"), config.to_string()).unwrap();
        let path = root.join("session-delegates.json");
        let mut file = SessionDelegatesFile::default();
        let cfg = configure(&mut file, "local/strong");
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut commander = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        let screenshots = [0, 255]
            .into_iter()
            .map(|color| {
                let file = root.join(format!("shot-{color}.png"));
                image::RgbImage::from_pixel(2, 2, image::Rgb([0, color, 0]))
                    .save(&file)
                    .unwrap();
                crate::read_local_attachment(file.to_string_lossy().into_owned()).unwrap()
            })
            .collect();
        commander.push_user("对比截图".into(), screenshots);
        let mut delivered = None;
        let turns = [0, 0, 1, 1];
        for (i, role) in turns.into_iter().enumerate() {
            let target = &cfg.targets[role];
            let key = target.session_key();
            let previous = get_sticky_thread_in_file(&file, "main", &key);
            assert_eq!(previous.is_some(), i > 0);
            let role_block = build_target_role_prompt_block(
                &target.name,
                i == 0,
                i.checked_sub(1)
                    .map(|n| cfg.targets[turns[n]].role_note.as_str()),
                false,
                Some(&target.role_note),
                false,
            );
            let prompt = format!("{}\nrequest-{i}", role_block.unwrap_or_default());
            let (turn, images) =
                AdvisorImages::for_delivery(AdvisorImages::from_items(&commander.items), delivered);
            let parts = crate::lyra::runtime::prompt_parts(&prompt, &images);
            let request = json!({"action":"prompt","cwd":root,"model":target.model,"mode":"plan",
                "sessionId":previous, "parts":parts});
            let mut session = crate::lyra::spawn_prompt(
                Some(http.clone()),
                request,
                false,
                Some(root.to_owned()),
                None,
            );
            let mut id = None;
            while let Some(line) = session.events.recv().await {
                let event: Value = serde_json::from_str(&line).unwrap();
                if event["type"] == "ready" {
                    id = event["sessionId"].as_str().map(str::to_owned);
                }
            }
            let id = id.expect("Lyra session");
            delivered = turn.or(delivered);
            if let Some(previous) = previous {
                assert_eq!(id, previous);
            }
            set_sticky_thread_in_file(&mut file, "main", &key, &id);
            save_file(&path, &file).unwrap();
            file = load_file(&path).unwrap();
        }
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 4);
        for request in requests.iter() {
            assert_eq!(request.matches("data:image/png;base64,").count(), 2);
        }
        assert!(requests[1].contains("plan-token"));
        assert!(requests[2].contains("revised-plan"));
        assert!(requests[2].contains("本轮只负责规划"));
        assert!(requests[2].contains("本轮只负责验证"));
        assert!(requests[3].contains("review-token"));
        assert!(requests[3].contains("plan-token"));
    }
}
