//! Shared DTOs, enums, and event constants for In-Session Delegation & Light Stages.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const EV_DELEGATE_CHANGED: &str = "delegate:changed";
pub const EV_DELEGATE_ACTIVITY: &str = "delegate:activity";

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DelegateTargetMode {
    #[default]
    Model,
    ExistingThread,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DelegateRunnerKind {
    #[default]
    Lyra,
    AntigravityAcp,
    CodexCli,
    AntigravityCli,
    DevinCli,
}

impl DelegateRunnerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lyra => "lyra",
            Self::AntigravityAcp => "antigravity_acp",
            Self::CodexCli => "codex_cli",
            Self::AntigravityCli => "antigravity_cli",
            Self::DevinCli => "devin_cli",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DelegateStageOwner {
    #[default]
    #[serde(rename = "self")]
    SelfSession,
    Target,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DelegationStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl DelegationStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdvisorRole {
    Planner,
    Verifier,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegateTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advisor_role: Option<AdvisorRole>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub terminal_menu_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub terminal_account_id: String,
    pub id: String,
    pub alias: String,
    pub name: String,
    pub mode: DelegateTargetMode,
    pub runner: DelegateRunnerKind,
    pub model: String,
    pub reasoning_effort: String,
    pub agy_account_id: String,
    pub target_thread_id: String,
    pub role_note: String,
    #[serde(default = "default_true")]
    pub reuse_session: bool,
    pub auto_confirm: bool,
}

impl Default for DelegateTarget {
    fn default() -> Self {
        Self {
            advisor_role: None,
            terminal_menu_id: String::new(),
            terminal_account_id: String::new(),
            id: String::new(),
            alias: String::new(),
            name: String::new(),
            mode: DelegateTargetMode::Model,
            runner: DelegateRunnerKind::Lyra,
            model: String::new(),
            reasoning_effort: String::new(),
            agy_account_id: String::new(),
            target_thread_id: String::new(),
            role_note: String::new(),
            reuse_session: true,
            auto_confirm: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegateStage {
    pub id: String,
    pub name: String,
    pub owner: DelegateStageOwner,
    pub target_alias: String,
    pub note: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionDelegateConfig {
    pub thread_id: String,
    pub enabled: bool,
    pub targets: Vec<DelegateTarget>,
    pub stages: Vec<DelegateStage>,
    pub revision: u64,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionDelegateConfigInput {
    pub thread_id: String,
    pub enabled: bool,
    pub targets: Vec<DelegateTarget>,
    pub stages: Vec<DelegateStage>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegatePreset {
    pub id: String,
    pub name: String,
    pub description: String,
    pub targets: Vec<DelegateTarget>,
    pub stages: Vec<DelegateStage>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct DelegatePresetInput {
    pub id: Option<String>,
    pub name: String,
    pub description: String,
    pub targets: Vec<DelegateTarget>,
    pub stages: Vec<DelegateStage>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DelegationActivity {
    pub id: String,
    #[serde(default)]
    pub commander_thread_id: String,
    pub target_alias: String,
    pub target_name: String,
    pub agent_kind: String,
    pub model: String,
    pub thread_id: String,
    pub status: DelegationStatus,
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub prompt_preview: String,
    #[serde(default)]
    pub output_preview: String,
    #[serde(default)]
    pub error: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct DelegateSnapshot {
    pub sessions: HashMap<String, SessionDelegateConfig>,
    pub presets: Vec<DelegatePreset>,
    pub activities: Vec<DelegationActivity>,
    #[serde(default)]
    pub sticky_threads: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DelegateBriefPayload {
    pub revision: u64,
    pub enabled: bool,
    pub brief: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionDelegatesFile {
    pub version: u32,
    #[serde(default)]
    pub sessions: HashMap<String, SessionDelegateConfig>,
    #[serde(default)]
    pub presets: Vec<DelegatePreset>,
    #[serde(default)]
    pub activities: Vec<DelegationActivity>,
    #[serde(default)]
    pub sticky_threads: HashMap<String, String>,
}

impl Default for SessionDelegatesFile {
    fn default() -> Self {
        Self {
            version: super::store::SCHEMA_VERSION,
            sessions: HashMap::new(),
            presets: Vec::new(),
            activities: Vec::new(),
            sticky_threads: HashMap::new(),
        }
    }
}
