//! A managed CLI advisor owns a normal Nova terminal thread. Only the configured
//! menu can launch it; no PTY identifier or shell command comes from a model.
use super::types::{DelegateRunnerKind, DelegateTarget};
use crate::{
    remote::remote_terminal_ask,
    settings::{TerminalMenuItem, TerminalMenuMode},
    threads::{PromptImage, TerminalSessionConfig, Thread},
    workspace_terminal::{self as terminal, AgyAgentPhase, AgyTurn},
    AppState,
};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tokio::time::sleep;

impl DelegateRunnerKind {
    pub(super) fn cli_mode(self) -> Option<TerminalMenuMode> {
        match self {
            Self::CodexCli => Some(TerminalMenuMode::Codex),
            Self::AntigravityCli => Some(TerminalMenuMode::Antigravity),
            Self::DevinCli => Some(TerminalMenuMode::Devin),
            Self::Lyra | Self::AntigravityAcp => None,
        }
    }
}

impl DelegateTarget {
    pub(super) fn display_model(&self) -> String {
        if self.runner.cli_mode().is_none() {
            return self.model.clone();
        }
        if self.model.is_empty() {
            self.runner.as_str().to_owned()
        } else {
            format!("{} / {}", self.runner.as_str(), self.model)
        }
    }

    pub(super) fn cli_config(
        &self,
        menus: &[TerminalMenuItem],
    ) -> Result<TerminalSessionConfig, String> {
        let mode = self.runner.cli_mode().ok_or("请选择终端 CLI")?;
        let item = menus
            .iter()
            .find(|item| item.id == self.terminal_menu_id && !item.name.trim().is_empty())
            .ok_or("终端 CLI 菜单已移除，请重新配置规划器或验证器")?;
        let account = match mode {
            TerminalMenuMode::Codex => item.codex_account_id.as_deref(),
            TerminalMenuMode::Antigravity => item.agy_account_id.as_deref(),
            _ => None,
        }
        .map(str::trim)
        .filter(|s| !s.is_empty());
        if self.advisor_role.is_none()
            || item.mode != mode
            || item.model.trim() != self.model
            || account.unwrap_or_default() != self.terminal_account_id
        {
            return Err("终端菜单的 CLI、模型或账号已变更，请重新确认指挥配置".into());
        }
        Ok(TerminalSessionConfig {
            menu_item_id: Some(item.id.clone()),
            mode,
            model: self.model.clone(),
            codex_account_id: account
                .filter(|_| mode == TerminalMenuMode::Codex)
                .map(str::to_owned),
            agy_account_id: account
                .filter(|_| mode == TerminalMenuMode::Antigravity)
                .map(str::to_owned),
            unlock_region: mode == TerminalMenuMode::Antigravity && item.unlock_region,
            // Only the validated Antigravity terminal preset controls command approval.
            bypass_permissions: mode == TerminalMenuMode::Antigravity && item.bypass_permissions,
            ..Default::default()
        })
    }
}

pub(super) fn managed_child(thread: &Thread) -> bool {
    thread.terminal_thread
        && thread.parent_thread_id.is_some()
        && thread
            .terminal_config
            .as_ref()
            .is_some_and(|cfg| !cfg.mode.is_command() && cfg.menu_item_id.is_some())
}

pub(super) fn matches_session(thread: &Thread, cfg: &TerminalSessionConfig) -> bool {
    managed_child(thread)
        && thread.terminal_config.as_ref().is_some_and(|saved| {
            // An unspecified account is pinned to the original account on first launch.
            saved.mode == cfg.mode
                && saved.model == cfg.model
                // Agy permissions are a launch option, not part of conversation identity.
                && (cfg.mode == TerminalMenuMode::Antigravity || !saved.bypass_permissions)
                && cfg
                    .agy_account_id
                    .as_ref()
                    .is_none_or(|id| saved.agy_account_id.as_ref() == Some(id))
                && cfg
                    .codex_account_id
                    .as_ref()
                    .is_none_or(|id| saved.codex_account_id.as_ref() == Some(id))
        })
}

/// Called under the terminal creation lock. Keep the pinned account and native
/// conversation ID when upgrading an existing advisor or changing its preset.
pub(super) fn sync_permissions(
    thread: &mut Thread,
    cfg: &TerminalSessionConfig,
    live: bool,
) -> Result<bool, String> {
    if !matches_session(thread, cfg) {
        return Err("终端会话与当前规划器或验证器的配置不符".into());
    }
    let saved = thread.terminal_config.as_mut().unwrap();
    if saved.bypass_permissions == cfg.bypass_permissions {
        return Ok(false);
    }
    if live {
        return Err("反重力 CLI 的 Bypass 权限模式已变更，请在当前任务结束后重启 Nova，再从原指挥会话继续。".into());
    }
    saved.bypass_permissions = cfg.bypass_permissions;
    Ok(true)
}

const PREFIX: &str = "[Nova 委派 ";
const TICK: Duration = Duration::from_millis(250);

fn is_advisor_turn(turn: &AgyTurn) -> bool {
    turn.prompt_after_images().starts_with(PREFIX)
}

pub(super) fn history(state: &AppState, tid: &str) -> Vec<AgyTurn> {
    terminal::agy_turns_for_thread(state, tid)
        .into_iter()
        .filter(is_advisor_turn)
        .collect()
}

fn tagged_prompt(prompt: &str) -> (String, String) {
    let tag = format!("{PREFIX}{}]", uuid::Uuid::new_v4());
    // Keep text out of the terminal's command/key handling, including paste terminators.
    let clean: String = prompt
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    let payload = format!("{tag}\n{clean}");
    (tag, payload)
}

fn prepare_image_paths(mut images: Vec<PromptImage>) -> Result<Vec<String>, String> {
    // When both representations exist, use the actual upload, as Lyra/ACP do.
    for image in &mut images {
        if image.data.as_ref().is_some_and(|s| !s.is_empty()) {
            image.uri = None;
        } else {
            image.data = None;
        }
    }
    let count = images.len();
    let paths = terminal::save_remote_terminal_attachments(images)?;
    if paths.len() != count
        || paths
            .iter()
            .any(|p| p.chars().any(char::is_control) || !std::path::Path::new(p).is_file())
    {
        return Err("无法读取本轮截图，请重新附加图片后再委派".into());
    }
    Ok(paths)
}

pub(super) async fn run(
    app: &AppHandle,
    tid: &str,
    mode: TerminalMenuMode,
    prompt: &str,
    images: Vec<PromptImage>,
    cancelled: impl Fn() -> bool,
) -> Result<String, String> {
    if cancelled() {
        return Err("已取消终端委派".into());
    }
    terminal::ensure_advisor_pty(app, tid).await?;
    run_on_pty(
        &app.state::<AppState>().terminals,
        tid,
        mode,
        prompt,
        images,
        cancelled,
    )
    .await
}

pub(crate) async fn run_on_pty(
    manager: &terminal::TerminalManager,
    tid: &str,
    mode: TerminalMenuMode,
    prompt: &str,
    images: Vec<PromptImage>,
    cancelled: impl Fn() -> bool,
) -> Result<String, String> {
    use AgyAgentPhase::{Error, Idle};
    let started = Instant::now();
    let (pty, session) = loop {
        if cancelled() {
            return Err("已取消终端委派".into());
        }
        if !manager.has_live_session_for_thread(tid) {
            return Err("终端 CLI 已退出，请打开子会话检查启动配置".into());
        }
        if let Some(target) = manager.idle_callback_pty(tid, None) {
            break target;
        }
        if manager.thread_phase(tid) == Some(Error) || started.elapsed().as_secs() >= 45 {
            return Err("终端 CLI 未就绪，请打开子会话检查登录或项目授权".into());
        }
        sleep(TICK).await;
    };
    let paths = if images.is_empty() {
        Vec::new()
    } else {
        tauri::async_runtime::spawn_blocking(move || prepare_image_paths(images))
            .await
            .map_err(|err| err.to_string())??
    };
    // Let the interactive input widget finish mounting after the first idle event.
    sleep(Duration::from_millis(320)).await;
    let (tag, payload) = tagged_prompt(prompt);
    let reply = session.watch_reply(tag);
    if !remote_terminal_ask::write_callback_to_pty(
        manager,
        tid,
        &pty,
        &session,
        &payload,
        &paths,
        || !cancelled(),
    )
    .await?
    {
        return Err("终端 CLI 正忙或已退出，任务未发送".into());
    }

    let sent = Instant::now();
    let mut idle_since = None;
    let mut saw_running = false;
    loop {
        sleep(TICK).await;
        if session.is_closed() {
            return Err("终端 CLI 在返回结果前退出".into());
        }
        if cancelled() {
            let escapes = if mode == TerminalMenuMode::Devin {
                2
            } else {
                1
            };
            let _ = remote_terminal_ask::send_cancel_to_live_thread(manager, tid, escapes).await;
            return Err("已取消终端委派".into());
        }
        match manager.thread_phase(tid) {
            Some(Error) => return Err("终端 CLI 执行出错，请检查子会话".into()),
            Some(phase) if phase.is_running() => {
                saw_running = true;
                idle_since = None;
                continue;
            }
            Some(Idle) if manager.pty_is_idle(&pty) => {}
            _ if sent.elapsed().as_secs() < 45 => continue,
            _ => return Err("无法读取终端 CLI 的执行状态".into()),
        }
        let idle = idle_since.get_or_insert_with(Instant::now).elapsed();
        if idle < TICK {
            continue;
        }
        // Reply and idle notifications may arrive in either order.
        if let Some(answer) = reply.take() {
            return Ok(answer);
        }
        if idle.as_secs() >= if saw_running { 12 } else { 45 } {
            return Err("终端 CLI 未返回本轮回复，请检查子会话中的登录、权限或交互提示".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::{advisors, store, types::*};
    use serde_json::json;

    #[test]
    fn terminal_aliases_share_a_saved_binding_only_for_matching_cli_account_and_model() {
        let mut file = SessionDelegatesFile::default();
        let view = |id: &str, role: &str| {
            json!({
                "runner":"codex_cli", "terminalMenuId":id, "terminalAccountId":"a",
                "advisorRole":role, "model":"strong", "reuseSession":false,
            })
        };
        let input = serde_json::from_value(json!({
            "threadId":"main","enabled":true, "stages":[],
            "targets":[view("one","planner"), view("two","verifier")]
        }))
        .unwrap();
        let cfg = store::set_session_config_in_file(&mut file, input, 1).unwrap();
        assert!(cfg.shared_advisor_session());
        let key = cfg.targets[0].session_key();
        store::set_sticky_thread_in_file(&mut file, "main", &key, "pty-thread");
        let json = serde_json::to_string(&file).unwrap();
        let mut loaded: SessionDelegatesFile = serde_json::from_str(&json).unwrap();
        let mut verifier = loaded.sessions["main"].targets[1].clone();
        let lookup = |t: &DelegateTarget| {
            store::get_sticky_thread_in_file(&loaded, "main", &t.session_key())
        };
        assert_eq!(lookup(&verifier).as_deref(), Some("pty-thread"));
        assert!(verifier.reuse_session && !verifier.auto_confirm);
        verifier.terminal_account_id = "b".into();
        assert_eq!(lookup(&verifier), None);
        verifier.terminal_account_id = "a".into();
        verifier.model = "other".into();
        assert_eq!(lookup(&verifier), None);
        verifier.model = "strong".into();
        verifier.runner = DelegateRunnerKind::DevinCli;
        assert_eq!(lookup(&verifier), None);
        assert_eq!(
            store::reset_sticky_threads_in_file(&mut loaded, "main", Some("verifier")),
            1
        );
        assert_eq!(
            store::get_sticky_thread_in_file(&loaded, "main", &key),
            None
        );
    }

    #[test]
    fn cli_defaults_work_but_commands_and_changed_presets_cannot_replace_an_advisor() {
        for (runner, mode) in [
            (DelegateRunnerKind::CodexCli, TerminalMenuMode::Codex),
            (
                DelegateRunnerKind::AntigravityCli,
                TerminalMenuMode::Antigravity,
            ),
            (DelegateRunnerKind::DevinCli, TerminalMenuMode::Devin),
        ] {
            let mut target = DelegateTarget {
                runner,
                advisor_role: Some(AdvisorRole::Verifier),
                terminal_menu_id: "menu".into(),
                ..Default::default()
            };
            advisors::normalize_targets(std::slice::from_mut(&mut target)).unwrap();
            let mut menu = TerminalMenuItem {
                id: "menu".into(),
                name: "My CLI".into(),
                mode,
                command: "ignored".into(),
                shell: "ignored".into(),
                args: vec!["ignored".into()],
                bypass_permissions: true,
                ..Default::default()
            };
            let config = target.cli_config(&[menu.clone()]).unwrap();
            assert_eq!(config.mode, mode);
            assert_eq!(
                config.bypass_permissions,
                mode == TerminalMenuMode::Antigravity
            );
            assert!(
                config.init_command.is_empty() && config.args.is_empty() && config.shell.is_empty()
            );
            let mut thread = Thread::new(
                ".".into(),
                crate::threads::AgentKind::Lyra,
                None,
                None,
                None,
                false,
            );
            thread.terminal_thread = true;
            thread.terminal_config = Some(config.clone());
            assert!(!matches_session(&thread, &config));
            thread.parent_thread_id = Some("main".into());
            assert!(matches_session(&thread, &config));
            assert!(target.cli_config(&[]).is_err());
            menu.model = "other".into();
            assert!(target.cli_config(&[menu.clone()]).is_err());
            menu.model.clear();
            menu.mode = TerminalMenuMode::Command;
            assert!(target.cli_config(&[menu]).is_err());
            target.advisor_role = None;
            assert!(advisors::normalize_targets(&mut [target]).is_err());
        }
    }

    #[test]
    fn agy_advisors_follow_the_menu_on_resume_without_forking_or_reusing_stale_permissions() {
        let mut menu = TerminalMenuItem {
            id: "agy".into(),
            name: "反重力 CLI".into(),
            mode: TerminalMenuMode::Antigravity,
            model: "strong".into(),
            bypass_permissions: true,
            ..Default::default()
        };
        let mut target = DelegateTarget {
            runner: DelegateRunnerKind::AntigravityCli,
            advisor_role: Some(AdvisorRole::Planner),
            terminal_menu_id: menu.id.clone(),
            model: menu.model.clone(),
            ..Default::default()
        };
        let planner = target.cli_config(std::slice::from_ref(&menu)).unwrap();
        assert!(planner.bypass_permissions);
        let mut thread = Thread::new(
            ".".into(),
            crate::threads::AgentKind::Lyra,
            None,
            None,
            None,
            false,
        );
        thread.parent_thread_id = Some("main".into());
        thread.terminal_thread = true;
        thread.agy_conversation_id = Some("original".into());
        thread.terminal_config = Some(TerminalSessionConfig {
            agy_account_id: Some("pinned".into()),
            bypass_permissions: false,
            ..planner.clone()
        });
        assert!(matches_session(&thread, &planner));
        assert!(sync_permissions(&mut thread, &planner, false).unwrap());
        assert!(!sync_permissions(&mut thread, &planner, true).unwrap());

        target.advisor_role = Some(AdvisorRole::Verifier);
        let verifier = target.cli_config(std::slice::from_ref(&menu)).unwrap();
        assert!(!sync_permissions(&mut thread, &verifier, true).unwrap());
        menu.bypass_permissions = false;
        let restricted = target.cli_config(&[menu]).unwrap();
        assert!(!restricted.bypass_permissions);
        assert!(sync_permissions(&mut thread, &restricted, true).is_err());
        assert!(thread.terminal_config.as_ref().unwrap().bypass_permissions);
        assert!(sync_permissions(&mut thread, &restricted, false).unwrap());
        let saved = thread.terminal_config.as_ref().unwrap();
        assert!(!saved.bypass_permissions);
        assert_eq!(saved.agy_account_id.as_deref(), Some("pinned"));
        assert_eq!(thread.agy_conversation_id.as_deref(), Some("original"));
    }

    #[test]
    fn clipboard_images_keep_order_and_distinct_bytes_even_with_the_same_name() {
        let inputs = serde_json::from_value(json!([
            {"name":"粘贴的图片","mimeType":"image/png","data":"YWJj"},
            {"name":"粘贴的图片","mimeType":"image/png","data":"ZGVm"}
        ]))
        .unwrap();
        let paths = prepare_image_paths(inputs).unwrap();
        assert_eq!(paths.len(), 2);
        assert_ne!(paths[0], paths[1]);
        for (path, bytes) in paths.iter().zip([b"abc", b"def"]) {
            assert!(terminal::is_agy_native_image_path(path));
            assert_eq!(std::fs::read(path).unwrap(), bytes.as_slice());
            std::fs::remove_file(path).unwrap();
            std::fs::remove_dir(std::path::Path::new(path).parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn each_prompt_is_tagged_and_control_bytes_cannot_reach_the_pty() {
        let input = "/clear\r\n验证\x1b[201~\x03";
        let (tag, text) = tagged_prompt(input);
        assert!(text.starts_with(&tag));
        assert!(!text.contains(['\x1b', '\x03', '\r']));
        assert_ne!(tag, tagged_prompt(input).0);
    }
}
