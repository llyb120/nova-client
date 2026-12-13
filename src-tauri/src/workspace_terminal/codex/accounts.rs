//! Codex CLI 多账号管理、隔离 `CODEX_HOME` 与一键切换（参考 `antigravity/accounts.rs`）。
//!
//! 设计原则：
//! - `~/.nova/codex-accounts.json` 仅保存非敏感元数据（邮箱、备注、套餐档位、指纹、时间戳），绝不存令牌；
//! - 每个账号拥有独立的 `CODEX_HOME`：`~/.nova/terminal-codex-profiles/<account_id>/`，
//!   隔离各自的 `auth.json`、`sessions/`、`history.jsonl` 与 SQLite 状态库，互不串号；
//! - 切换全局活跃账号前自动回写 `~/.codex/auth.json` 中被 Codex 刷新过的新 OAuth 令牌，避免掉线；
//! - 新增登录在临时隔离 `CODEX_HOME` 中运行 `codex login`，取消或失败不会破坏用户当前 `~/.codex/auth.json`。

use base64::{
    engine::general_purpose::{STANDARD as B64_STANDARD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter};
use uuid::Uuid;

use super::quota::CodexQuotaSnapshot;

const ACCOUNTS_FILE_NAME: &str = "codex-accounts.json";
const PROFILES_DIR_NAME: &str = "terminal-codex-profiles";
const EXPORT_BUNDLE_FORMAT: &str = "nova-codex-accounts";
const EXPORT_BUNDLE_VERSION: u32 = 1;
const MAX_LABEL_CHARS: usize = 48;
const MAX_AUTH_FILE_BYTES: u64 = 1024 * 1024;
const MAX_IMPORT_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXPORT_ACCOUNTS: usize = 200;
const QUOTA_CACHE_TTL_MS: i64 = 60_000;

/// 返回默认 Codex 配置目录（优先 `CODEX_HOME`，回退 `~/.codex`）。
pub(crate) fn default_codex_home() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(custom));
    }
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty());
    home.map(|h| PathBuf::from(h).join(".codex"))
}

/// 返回指定账号的独立隔离 `CODEX_HOME` 路径（`~/.nova/terminal-codex-profiles/<account_id>`）。
pub(crate) fn terminal_account_home(data_dir: &Path, account_id: &str) -> Result<PathBuf, String> {
    let id = Uuid::parse_str(account_id.trim()).map_err(|_| "无效的 Codex 账号标识")?;
    Ok(data_dir.join(PROFILES_DIR_NAME).join(id.to_string()))
}

/// 根据线程绑定的 `codex_account_id` 解析对应的 `CODEX_HOME`（未绑定时回退默认 `~/.codex`）。
pub(crate) fn resolve_codex_home_for_account(
    data_dir: &Path,
    account_id: Option<&str>,
) -> Option<PathBuf> {
    if let Some(id) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(profile) = terminal_account_home(data_dir, id) {
            return Some(profile);
        }
    }
    default_codex_home()
}

/// 对外暴露的单个 Codex 账号元数据（不含敏感令牌）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccount {
    pub id: String,
    pub email: String,
    pub label: String,
    pub auth_method: String,
    pub plan_type: Option<String>,
    pub chatgpt_account_id: Option<String>,
    pub profile_dir: String,
    pub added_at: i64,
    pub last_used_at: i64,
}

/// 推给前端的完整 Codex 账号状态快照。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountsSnapshot {
    pub accounts: Vec<CodexAccount>,
    pub active_account_id: Option<String>,
    pub current_email: Option<String>,
    pub current_auth_method: Option<String>,
    pub can_interactive_login: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountSwitchOutcome {
    pub snapshot: CodexAccountsSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountsExportResult {
    pub exported_count: usize,
    pub skipped_count: usize,
    pub warnings: Vec<String>,
    pub path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountsImportResult {
    pub snapshot: CodexAccountsSnapshot,
    pub imported_count: usize,
    pub updated_count: usize,
    pub skipped_count: usize,
    pub warnings: Vec<String>,
    pub active_updated: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountsContent {
    pub result: CodexAccountsExportResult,
    pub content: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct ExportedCodexAccountEntry {
    #[serde(default)]
    email: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    auth_method: String,
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    chatgpt_account_id: Option<String>,
    auth_json_b64: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct CodexAccountExportBundle {
    format: String,
    version: u32,
    #[serde(default)]
    exported_at: i64,
    accounts: Vec<ExportedCodexAccountEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct StoredCodexAccount {
    id: String,
    email: String,
    label: String,
    #[serde(default)]
    auth_method: String,
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    chatgpt_account_id: Option<String>,
    #[serde(default)]
    fingerprint: String,
    #[serde(default)]
    added_at: i64,
    #[serde(default)]
    last_used_at: i64,
}

impl StoredCodexAccount {
    fn to_public(&self) -> CodexAccount {
        CodexAccount {
            id: self.id.clone(),
            email: self.email.clone(),
            label: self.label.clone(),
            auth_method: self.auth_method.clone(),
            plan_type: self.plan_type.clone(),
            chatgpt_account_id: self.chatgpt_account_id.clone(),
            profile_dir: format!("{PROFILES_DIR_NAME}/{}", &self.id[..self.id.len().min(8)]),
            added_at: self.added_at,
            last_used_at: self.last_used_at,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct StoredCodexAccountsFile {
    #[serde(default)]
    active_account_id: Option<String>,
    #[serde(default)]
    accounts: Vec<StoredCodexAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedAuthMeta {
    pub email: String,
    pub auth_method: String,
    pub plan_type: Option<String>,
    pub chatgpt_account_id: Option<String>,
    pub fingerprint: String,
}

fn non_empty_str<'a>(val: &'a Value) -> Option<&'a str> {
    val.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn decode_jwt_payload(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() || payload.is_empty() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn mask_api_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.len() <= 10 {
        return "API Key".to_string();
    }
    let prefix: String = trimmed.chars().take(5).collect();
    let suffix: String = trimmed
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{prefix}...{suffix}")
}

/// 从 Codex `auth.json` 字节中提取账号元数据（绝不暴露令牌或完整 API Key）。
pub(crate) fn parse_codex_auth_bytes(bytes: &[u8]) -> Result<ParsedAuthMeta, String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_AUTH_FILE_BYTES {
        return Err("Codex 登录凭据文件为空或过大".into());
    }
    let val: Value = serde_json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| "Codex auth.json 不是有效的 JSON 对象".to_string())?;

    if let Some(api_key) = non_empty_str(&val["OPENAI_API_KEY"]) {
        let masked = mask_api_key(api_key);
        let fp = sha256_hex(&format!("apikey:{api_key}"));
        return Ok(ParsedAuthMeta {
            email: masked,
            auth_method: "apikey".to_string(),
            plan_type: Some("API Key".to_string()),
            chatgpt_account_id: None,
            fingerprint: fp,
        });
    }

    let tokens = &val["tokens"];
    let access_token = non_empty_str(&tokens["access_token"]);
    let id_token = non_empty_str(&tokens["id_token"]);
    if access_token.is_none() && id_token.is_none() {
        return Err("Codex auth.json 未包含有效的登录令牌或 API Key".into());
    }

    let id_claims = id_token.and_then(decode_jwt_payload).unwrap_or(Value::Null);
    let access_claims = access_token
        .and_then(decode_jwt_payload)
        .unwrap_or(Value::Null);

    let id_auth = &id_claims["https://api.openai.com/auth"];
    let access_auth = &access_claims["https://api.openai.com/auth"];
    let access_profile = &access_claims["https://api.openai.com/profile"];

    let email = non_empty_str(&id_claims["email"])
        .or_else(|| non_empty_str(&access_profile["email"]))
        .or_else(|| non_empty_str(&access_claims["email"]))
        .unwrap_or("")
        .to_string();

    let chatgpt_account_id = non_empty_str(&tokens["account_id"])
        .or_else(|| non_empty_str(&access_auth["chatgpt_account_id"]))
        .or_else(|| non_empty_str(&id_auth["chatgpt_account_id"]))
        .map(str::to_string);

    let plan_type = non_empty_str(&access_auth["chatgpt_plan_type"])
        .or_else(|| non_empty_str(&id_auth["chatgpt_plan_type"]))
        .map(format_plan_type);

    let auth_method = non_empty_str(&val["auth_mode"])
        .unwrap_or("chatgpt")
        .to_string();

    let fp_seed = match (chatgpt_account_id.as_deref(), email.as_str()) {
        (Some(acc), em) if !em.is_empty() => format!("chatgpt:{acc}:{}", em.to_ascii_lowercase()),
        (Some(acc), _) => format!("chatgpt:{acc}"),
        (None, em) if !em.is_empty() => format!("chatgpt-email:{}", em.to_ascii_lowercase()),
        _ => format!(
            "chatgpt-token:{}",
            access_token.or(id_token).unwrap_or_default()
        ),
    };

    Ok(ParsedAuthMeta {
        email,
        auth_method,
        plan_type,
        chatgpt_account_id,
        fingerprint: sha256_hex(&fp_seed),
    })
}

pub(crate) fn format_plan_type(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "plus" => "Plus".into(),
        "pro" => "Pro".into(),
        "prolite" => "Pro Lite".into(),
        "promax" => "Pro Max".into(),
        "team" => "Team".into(),
        "business" | "self_serve_business_prolite" | "self_serve_business_usage_based" => {
            "Business".into()
        }
        "enterprise" | "ent26" | "enterprise_cbp_automation" | "enterprise_cbp_usage_based" => {
            "Enterprise".into()
        }
        "edu" | "edu_plus" | "edu_pro" => "Edu".into(),
        "free" => "Free".into(),
        "go" => "Go".into(),
        other => other.to_string(),
    }
}

fn read_auth_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("读取 Codex 登录文件失败：{e}")),
    };
    if !meta.is_file() || meta.len() > MAX_AUTH_FILE_BYTES {
        return Err("Codex 登录文件无效或过大".into());
    }
    std::fs::read(path)
        .map(Some)
        .map_err(|e| format!("读取 Codex 登录文件失败：{e}"))
}

fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
    }
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = opts
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all()));
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写入凭据文件失败：{err}"));
    }
    if let Err(_rename_err) = std::fs::rename(&tmp, path) {
        // Windows 目标已存在时 rename 可能失败，回退直接覆盖写
        let fallback = opts
            .open(path)
            .and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all()));
        let _ = std::fs::remove_file(&tmp);
        fallback.map_err(|e| format!("保存凭据文件失败：{e}"))?;
    }
    Ok(())
}

/// 将基础 `~/.codex/config.toml` 同步到隔离 profile，并确保凭据存储模式为 `file`（避免跨账号共享系统 keyring）。
fn sync_profile_base_files(profile_home: &Path, base_codex_home: Option<&Path>) -> Result<(), String> {
    std::fs::create_dir_all(profile_home).map_err(|e| format!("创建 Codex 账号目录失败：{e}"))?;
    let Some(base) = base_codex_home.filter(|b| b.is_dir() && *b != profile_home) else {
        return Ok(());
    };

    // 1. 同步 config.toml（当目标不存在或用户修改了全局 config.toml 且更新时）
    let base_cfg = base.join("config.toml");
    let dst_cfg = profile_home.join("config.toml");
    let should_sync_cfg = if base_cfg.is_file() {
        match (
            std::fs::metadata(&base_cfg).and_then(|m| m.modified()),
            std::fs::metadata(&dst_cfg).and_then(|m| m.modified()),
        ) {
            (Ok(src_t), Ok(dst_t)) => src_t > dst_t,
            (Ok(_), Err(_)) => true,
            _ => false,
        }
    } else {
        false
    };
    if should_sync_cfg {
        if let Ok(raw) = std::fs::read_to_string(&base_cfg) {
            let rewritten = ensure_file_credential_store_in_toml(&raw);
            let _ = std::fs::write(&dst_cfg, rewritten);
        }
    }

    // 2. 预热 models_cache.json（若 profile 尚无缓存）
    let base_models = base.join("models_cache.json");
    let dst_models = profile_home.join("models_cache.json");
    if base_models.is_file() && !dst_models.is_file() {
        let _ = std::fs::copy(&base_models, &dst_models);
    }

    // 3. 同步用户全局 AGENTS.md（若 profile 尚无）
    let base_agents = base.join("AGENTS.md");
    let dst_agents = profile_home.join("AGENTS.md");
    if base_agents.is_file() && !dst_agents.is_file() {
        let _ = std::fs::copy(&base_agents, &dst_agents);
    }

    Ok(())
}

pub(crate) fn ensure_file_credential_store_in_toml(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut found = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("cli_auth_credentials_store")
            && trimmed
                .strip_prefix("cli_auth_credentials_store")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        {
            lines.push("cli_auth_credentials_store = \"file\"".to_string());
            found = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if !found {
        lines.insert(0, "cli_auth_credentials_store = \"file\"".to_string());
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn sanitize_label(label: &str) -> String {
    label
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Codex 终端多账号、实时配额缓存与模型列表缓存管理器。
pub struct CodexAccountManager {
    config_dir: PathBuf,
    base_codex_home_override: Option<PathBuf>,
    store_lock: Mutex<()>,
    quota_cache: Mutex<HashMap<String, CodexQuotaSnapshot>>,
    models_cache: Mutex<Option<Value>>,
}

impl CodexAccountManager {
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            config_dir,
            base_codex_home_override: None,
            store_lock: Mutex::new(()),
            quota_cache: Mutex::new(HashMap::new()),
            models_cache: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn new_with_base(config_dir: PathBuf, base_codex_home: PathBuf) -> Self {
        Self {
            config_dir,
            base_codex_home_override: Some(base_codex_home),
            store_lock: Mutex::new(()),
            quota_cache: Mutex::new(HashMap::new()),
            models_cache: Mutex::new(None),
        }
    }

    pub(crate) fn base_codex_home(&self) -> Option<PathBuf> {
        self.base_codex_home_override
            .clone()
            .or_else(default_codex_home)
    }

    fn accounts_file_path(&self) -> PathBuf {
        self.config_dir.join(ACCOUNTS_FILE_NAME)
    }

    fn load_store(&self) -> StoredCodexAccountsFile {
        let path = self.accounts_file_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return StoredCodexAccountsFile::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn save_store(&self, file: &StoredCodexAccountsFile) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(file).map_err(|e| e.to_string())?;
        write_private_file_atomic(&self.accounts_file_path(), &bytes)
    }

    fn read_base_auth(&self) -> Result<Option<(Vec<u8>, ParsedAuthMeta)>, String> {
        let Some(base) = self.base_codex_home() else {
            return Ok(None);
        };
        let Some(bytes) = read_auth_file(&base.join("auth.json"))? else {
            return Ok(None);
        };
        let meta = parse_codex_auth_bytes(&bytes)?;
        Ok(Some((bytes, meta)))
    }

    fn build_snapshot(&self, store: &StoredCodexAccountsFile) -> CodexAccountsSnapshot {
        let live_meta = self.read_base_auth().ok().flatten().map(|(_, m)| m);
        let active_id = live_meta
            .as_ref()
            .and_then(|meta| {
                store
                    .accounts
                    .iter()
                    .find(|acc| acc.fingerprint == meta.fingerprint)
                    .map(|acc| acc.id.clone())
            })
            .or_else(|| {
                store
                    .active_account_id
                    .as_ref()
                    .filter(|id| store.accounts.iter().any(|a| &a.id == *id))
                    .cloned()
            });
        CodexAccountsSnapshot {
            accounts: store
                .accounts
                .iter()
                .map(StoredCodexAccount::to_public)
                .collect(),
            active_account_id: active_id,
            current_email: live_meta.as_ref().map(|m| m.email.clone()).filter(|s| !s.is_empty()),
            current_auth_method: live_meta.map(|m| m.auth_method),
            can_interactive_login: true,
        }
    }

    pub fn list_accounts(&self) -> Result<CodexAccountsSnapshot, String> {
        let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
        let store = self.load_store();
        Ok(self.build_snapshot(&store))
    }

    /// 同步本机 `~/.codex/auth.json` 到已保存账号列表，并确保独立 profile 落盘。
    pub fn sync_active_account(&self, app: Option<&AppHandle>) -> Result<CodexAccountSwitchOutcome, String> {
        let snapshot = {
            let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
            let Some((bytes, meta)) = self.read_base_auth()? else {
                return Err("未在本机检测到 Codex 登录凭据（~/.codex/auth.json），请先登录 Codex CLI".into());
            };
            let mut store = self.load_store();
            let account_id = self.upsert_account_locked(&mut store, &bytes, &meta, None, None)?;
            store.active_account_id = Some(account_id);
            self.save_store(&store)?;
            self.build_snapshot(&store)
        };
        if let Some(app) = app {
            let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snapshot);
        }
        Ok(CodexAccountSwitchOutcome {
            snapshot,
            warning: None,
        })
    }

    fn upsert_account_locked(
        &self,
        store: &mut StoredCodexAccountsFile,
        auth_bytes: &[u8],
        meta: &ParsedAuthMeta,
        target_account_id: Option<&str>,
        preferred_label: Option<&str>,
    ) -> Result<String, String> {
        let now = crate::threads::now_ms();
        let existing_idx = target_account_id
            .and_then(|tid| store.accounts.iter().position(|a| a.id == tid))
            .or_else(|| {
                store
                    .accounts
                    .iter()
                    .position(|a| !meta.fingerprint.is_empty() && a.fingerprint == meta.fingerprint)
            });

        let account_id = if let Some(idx) = existing_idx {
            let acc = &mut store.accounts[idx];
            if !meta.email.is_empty() {
                acc.email = meta.email.clone();
            }
            if let Some(label) = preferred_label.map(sanitize_label).filter(|s| !s.is_empty()) {
                acc.label = label;
            } else if acc.label.trim().is_empty() {
                acc.label = if !meta.email.is_empty() {
                    meta.email.clone()
                } else {
                    "Codex 账号".into()
                };
            }
            acc.auth_method = meta.auth_method.clone();
            if meta.plan_type.is_some() {
                acc.plan_type = meta.plan_type.clone();
            }
            if meta.chatgpt_account_id.is_some() {
                acc.chatgpt_account_id = meta.chatgpt_account_id.clone();
            }
            acc.fingerprint = meta.fingerprint.clone();
            acc.last_used_at = now;
            acc.id.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            let default_label = preferred_label
                .map(sanitize_label)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if !meta.email.is_empty() {
                        meta.email.clone()
                    } else {
                        format!("Codex 账号 {}", store.accounts.len() + 1)
                    }
                });
            store.accounts.push(StoredCodexAccount {
                id: id.clone(),
                email: meta.email.clone(),
                label: default_label,
                auth_method: meta.auth_method.clone(),
                plan_type: meta.plan_type.clone(),
                chatgpt_account_id: meta.chatgpt_account_id.clone(),
                fingerprint: meta.fingerprint.clone(),
                added_at: now,
                last_used_at: now,
            });
            id
        };

        let profile_home = terminal_account_home(&self.config_dir, &account_id)?;
        sync_profile_base_files(&profile_home, self.base_codex_home().as_deref())?;
        write_private_file_atomic(&profile_home.join("auth.json"), auth_bytes)?;
        Ok(account_id)
    }

    /// 切换全局活跃 Codex 账号（将目标账号凭据写入 `~/.codex/auth.json`，切换前先回写原活跃账号的新令牌）。
    pub fn switch_account(
        &self,
        account_id: &str,
        app: Option<&AppHandle>,
    ) -> Result<CodexAccountSwitchOutcome, String> {
        let snapshot = {
            let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut store = self.load_store();
            let target_idx = store
                .accounts
                .iter()
                .position(|a| a.id == account_id)
                .ok_or_else(|| "目标 Codex 账号不存在".to_string())?;
            let target_profile = terminal_account_home(&self.config_dir, account_id)?;
            let target_bytes = read_auth_file(&target_profile.join("auth.json"))?
                .ok_or_else(|| "该 Codex 账号缺少已保存凭据，请重新登录".to_string())?;
            let target_meta = parse_codex_auth_bytes(&target_bytes)?;

            // 回写当前 ~/.codex/auth.json 到之前活跃的账号 profile，避免丢失 Codex 刚刷新的 token。
            if let Ok(Some((cur_bytes, cur_meta))) = self.read_base_auth() {
                if let Some(prev) = store
                    .accounts
                    .iter()
                    .find(|a| a.fingerprint == cur_meta.fingerprint && a.id != account_id)
                    .or_else(|| {
                        store
                            .active_account_id
                            .as_deref()
                            .filter(|pid| *pid != account_id)
                            .and_then(|pid| store.accounts.iter().find(|a| a.id == pid))
                    })
                {
                    if let Ok(prev_home) = terminal_account_home(&self.config_dir, &prev.id) {
                        let _ = write_private_file_atomic(&prev_home.join("auth.json"), &cur_bytes);
                    }
                }
            }

            let base_home = self
                .base_codex_home()
                .ok_or_else(|| "无法确定本机 ~/.codex 目录".to_string())?;
            write_private_file_atomic(&base_home.join("auth.json"), &target_bytes)?;

            let acc = &mut store.accounts[target_idx];
            if !target_meta.email.is_empty() {
                acc.email = target_meta.email;
            }
            if target_meta.plan_type.is_some() {
                acc.plan_type = target_meta.plan_type;
            }
            acc.last_used_at = crate::threads::now_ms();
            store.active_account_id = Some(account_id.to_string());
            self.save_store(&store)?;
            self.build_snapshot(&store)
        };

        // 切号后清空活跃配额缓存
        self.invalidate_quota_cache(None);
        if let Some(app) = app {
            let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snapshot);
            let _ = app.emit(crate::acp::EV_CODEX_QUOTA, Value::Null);
        }
        Ok(CodexAccountSwitchOutcome {
            snapshot,
            warning: None,
        })
    }

    /// 在隔离临时 `CODEX_HOME` 中运行 `codex login`，成功后再入库并切换为当前活跃账号。
    pub async fn login_account(
        &self,
        program: PathBuf,
        target_account_id: Option<String>,
        app: Option<AppHandle>,
    ) -> Result<CodexAccountSwitchOutcome, String> {
        let staging_dir = self
            .config_dir
            .join(PROFILES_DIR_NAME)
            .join(format!(".login-{}", Uuid::new_v4()));
        sync_profile_base_files(&staging_dir, self.base_codex_home().as_deref())?;

        let mut cmd = tokio::process::Command::new(&program);
        cmd.arg("login")
            .env("CODEX_HOME", &staging_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        super::apply_codex_tokio_proxy_env(&mut cmd);

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(format!("启动 codex login 失败：{err}"));
            }
        };
        if let Some(pid) = child.id() {
            crate::acp::assign_pid_to_agent_job(pid);
        }
        let output = match tokio::time::timeout(
            std::time::Duration::from_secs(300),
            child.wait_with_output(),
        )
        .await
        {
            Ok(Ok(out)) => out,
            Ok(Err(err)) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(format!("等待 codex login 结束失败：{err}"));
            }
            Err(_) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err("Codex 登录超时（5 分钟内未完成授权），已取消".into());
            }
        };

        if !output.status.success() {
            let _ = std::fs::remove_dir_all(&staging_dir);
            let detail = String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("登录已取消或失败")
                .trim()
                .to_string();
            return Err(format!("Codex 登录未完成：{detail}"));
        }

        let auth_bytes = match read_auth_file(&staging_dir.join("auth.json")) {
            Ok(Some(b)) => b,
            Ok(None) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err("Codex 登录未生成 auth.json，请确认已完成浏览器授权".into());
            }
            Err(err) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(err);
            }
        };
        let meta = match parse_codex_auth_bytes(&auth_bytes) {
            Ok(m) => m,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(err);
            }
        };
        let _ = std::fs::remove_dir_all(&staging_dir);

        let snapshot = {
            let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut store = self.load_store();
            let account_id = self.upsert_account_locked(
                &mut store,
                &auth_bytes,
                &meta,
                target_account_id.as_deref(),
                None,
            )?;
            if let Some(base_home) = self.base_codex_home() {
                let _ = write_private_file_atomic(&base_home.join("auth.json"), &auth_bytes);
            }
            store.active_account_id = Some(account_id);
            self.save_store(&store)?;
            self.build_snapshot(&store)
        };

        self.invalidate_quota_cache(None);
        if let Some(ref app) = app {
            let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snapshot);
            let _ = app.emit(crate::acp::EV_CODEX_QUOTA, Value::Null);
        }
        Ok(CodexAccountSwitchOutcome {
            snapshot,
            warning: None,
        })
    }

    pub fn rename_account(
        &self,
        account_id: &str,
        label: &str,
        app: Option<&AppHandle>,
    ) -> Result<CodexAccountsSnapshot, String> {
        let clean = sanitize_label(label);
        if clean.is_empty() {
            return Err("账号备注名不能为空".into());
        }
        let snapshot = {
            let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut store = self.load_store();
            let acc = store
                .accounts
                .iter_mut()
                .find(|a| a.id == account_id)
                .ok_or_else(|| "Codex 账号不存在".to_string())?;
            acc.label = clean;
            self.save_store(&store)?;
            self.build_snapshot(&store)
        };
        if let Some(app) = app {
            let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snapshot);
        }
        Ok(snapshot)
    }

    pub fn delete_account(
        &self,
        account_id: &str,
        app: Option<&AppHandle>,
    ) -> Result<CodexAccountsSnapshot, String> {
        let snapshot = {
            let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut store = self.load_store();
            let prev_len = store.accounts.len();
            store.accounts.retain(|a| a.id != account_id);
            if store.accounts.len() == prev_len {
                return Err("Codex 账号不存在".into());
            }
            if store.active_account_id.as_deref() == Some(account_id) {
                store.active_account_id = None;
            }
            self.save_store(&store)?;
            if let Ok(profile_home) = terminal_account_home(&self.config_dir, account_id) {
                let _ = std::fs::remove_dir_all(&profile_home);
            }
            self.build_snapshot(&store)
        };
        self.invalidate_quota_cache(Some(account_id));
        if let Some(app) = app {
            let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snapshot);
        }
        Ok(snapshot)
    }

    pub fn export_accounts_content(
        &self,
        account_ids: &[String],
    ) -> Result<(CodexAccountsExportResult, String), String> {
        let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
        let store = self.load_store();
        let wanted: HashSet<&str> = account_ids.iter().map(String::as_str).collect();
        let targets: Vec<&StoredCodexAccount> = if wanted.is_empty() {
            store.accounts.iter().collect()
        } else {
            store
                .accounts
                .iter()
                .filter(|a| wanted.contains(a.id.as_str()))
                .collect()
        };
        if targets.is_empty() {
            return Err("未找到可导出的 Codex 账号".into());
        }
        if targets.len() > MAX_EXPORT_ACCOUNTS {
            return Err(format!("单次最多导出 {MAX_EXPORT_ACCOUNTS} 个账号"));
        }

        let mut entries = Vec::new();
        let mut skipped = 0usize;
        let mut warnings = Vec::new();
        for acc in targets {
            let Ok(profile_home) = terminal_account_home(&self.config_dir, &acc.id) else {
                skipped += 1;
                continue;
            };
            match read_auth_file(&profile_home.join("auth.json")) {
                Ok(Some(bytes)) => {
                    entries.push(ExportedCodexAccountEntry {
                        email: acc.email.clone(),
                        label: acc.label.clone(),
                        auth_method: acc.auth_method.clone(),
                        plan_type: acc.plan_type.clone(),
                        chatgpt_account_id: acc.chatgpt_account_id.clone(),
                        auth_json_b64: B64_STANDARD.encode(&bytes),
                    });
                }
                _ => {
                    skipped += 1;
                    warnings.push(format!("已跳过缺少凭据的账号：{}", acc.label));
                }
            }
        }
        if entries.is_empty() {
            return Err("所选 Codex 账号均缺少有效凭据，无法导出".into());
        }

        let bundle = CodexAccountExportBundle {
            format: EXPORT_BUNDLE_FORMAT.into(),
            version: EXPORT_BUNDLE_VERSION,
            exported_at: crate::threads::now_ms(),
            accounts: entries,
        };
        let content = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
        let result = CodexAccountsExportResult {
            exported_count: bundle.accounts.len(),
            skipped_count: skipped,
            warnings,
            path: String::new(),
        };
        Ok((result, content))
    }

    pub fn export_accounts(
        &self,
        account_ids: &[String],
        path: &Path,
    ) -> Result<CodexAccountsExportResult, String> {
        let (mut result, content) = self.export_accounts_content(account_ids)?;
        write_private_file_atomic(path, content.as_bytes())?;
        result.path = path.to_string_lossy().into_owned();
        Ok(result)
    }

    pub fn import_accounts_content(
        &self,
        content: &str,
        app: Option<&AppHandle>,
    ) -> Result<CodexAccountsImportResult, String> {
        if content.len() > MAX_IMPORT_FILE_BYTES {
            return Err("导入文件过大（上限 4 MB）".into());
        }
        let bundle: CodexAccountExportBundle = serde_json::from_str(content)
            .map_err(|_| "导入文件不是有效的 Codex 账号备份 JSON".to_string())?;
        if bundle.format != EXPORT_BUNDLE_FORMAT || bundle.version != EXPORT_BUNDLE_VERSION {
            return Err("不支持的 Codex 账号导入格式或版本".into());
        }
        if bundle.accounts.is_empty() {
            return Err("导入文件中不包含任何账号".into());
        }

        let mut imported_count = 0usize;
        let mut updated_count = 0usize;
        let mut skipped_count = 0usize;
        let mut warnings = Vec::new();
        let mut active_updated = false;

        let snapshot = {
            let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut store = self.load_store();
            let active_id_before = store.active_account_id.clone();

            for entry in &bundle.accounts {
                let Ok(bytes) = B64_STANDARD.decode(entry.auth_json_b64.trim()) else {
                    skipped_count += 1;
                    warnings.push(format!("跳过无效编码账号：{}", entry.label));
                    continue;
                };
                let Ok(mut meta) = parse_codex_auth_bytes(&bytes) else {
                    skipped_count += 1;
                    warnings.push(format!("跳过无效凭据账号：{}", entry.label));
                    continue;
                };
                if meta.email.is_empty() && !entry.email.trim().is_empty() {
                    meta.email = entry.email.trim().to_string();
                }
                if meta.plan_type.is_none() && entry.plan_type.is_some() {
                    meta.plan_type = entry.plan_type.clone();
                }
                let existed = store
                    .accounts
                    .iter()
                    .any(|a| !meta.fingerprint.is_empty() && a.fingerprint == meta.fingerprint);
                match self.upsert_account_locked(
                    &mut store,
                    &bytes,
                    &meta,
                    None,
                    (!entry.label.trim().is_empty()).then_some(entry.label.as_str()),
                ) {
                    Ok(id) => {
                        if existed {
                            updated_count += 1;
                        } else {
                            imported_count += 1;
                        }
                        if active_id_before.as_deref() == Some(id.as_str()) {
                            if let Some(base) = self.base_codex_home() {
                                let _ = write_private_file_atomic(&base.join("auth.json"), &bytes);
                                active_updated = true;
                            }
                        }
                    }
                    Err(err) => {
                        skipped_count += 1;
                        warnings.push(format!("导入失败（{}）：{err}", entry.label));
                    }
                }
            }
            self.save_store(&store)?;
            self.build_snapshot(&store)
        };

        if active_updated {
            self.invalidate_quota_cache(None);
        }
        if let Some(app) = app {
            let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snapshot);
            if active_updated {
                let _ = app.emit(crate::acp::EV_CODEX_QUOTA, Value::Null);
            }
        }
        Ok(CodexAccountsImportResult {
            snapshot,
            imported_count,
            updated_count,
            skipped_count,
            warnings,
            active_updated,
        })
    }

    pub fn import_accounts(
        &self,
        path: &Path,
        app: Option<&AppHandle>,
    ) -> Result<CodexAccountsImportResult, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("无法读取导入文件：{e}"))?;
        if meta.len() as usize > MAX_IMPORT_FILE_BYTES {
            return Err("导入文件过大（上限 4 MB）".into());
        }
        let content =
            std::fs::read_to_string(path).map_err(|e| format!("读取导入文件失败：{e}"))?;
        self.import_accounts_content(&content, app)
    }

    /// 尝试解析当前用于新建终端的默认账号 ID：若已有活跃/匹配账号直接返回；
    /// 若本机已有 `~/.codex/auth.json` 但尚未入库，则自动同步入库以隔离该终端会话。
    /// 若本机完全未登录，返回 `Ok(None)`（允许直启默认 `~/.codex` 并在终端中完成首次登录）。
    pub fn resolve_or_sync_current_terminal_account(
        &self,
        app: Option<&AppHandle>,
    ) -> Result<Option<String>, String> {
        let (result, synced_snapshot) = {
            let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut store = self.load_store();
            if let Ok(Some((bytes, meta))) = self.read_base_auth() {
                if let Some(existing) = store
                    .accounts
                    .iter()
                    .find(|a| a.fingerprint == meta.fingerprint)
                {
                    let id = existing.id.clone();
                    // 同步最新刷新过的 auth.json 到对应 profile
                    if let Ok(profile) = terminal_account_home(&self.config_dir, &id) {
                        let _ = sync_profile_base_files(&profile, self.base_codex_home().as_deref());
                        let _ = write_private_file_atomic(&profile.join("auth.json"), &bytes);
                    }
                    (Some(id), None)
                } else {
                    let id = self.upsert_account_locked(&mut store, &bytes, &meta, None, None)?;
                    store.active_account_id = Some(id.clone());
                    self.save_store(&store)?;
                    let snap = self.build_snapshot(&store);
                    (Some(id), Some(snap))
                }
            } else if let Some(active_id) = store
                .active_account_id
                .clone()
                .filter(|id| store.accounts.iter().any(|a| &a.id == id))
            {
                (Some(active_id), None)
            } else {
                (None, None)
            }
        };
        if let (Some(app), Some(snap)) = (app, synced_snapshot) {
            let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snap);
        }
        Ok(result)
    }

    /// 准备指定账号的独立 `CODEX_HOME` 目录（校验账号与凭据存在，并同步基础配置）。
    pub fn prepare_terminal_account_home(&self, account_id: &str) -> Result<PathBuf, String> {
        let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
        let store = self.load_store();
        let acc = store
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .ok_or_else(|| "所选 Codex 账号不存在或已被删除".to_string())?;
        let profile = terminal_account_home(&self.config_dir, account_id)?;
        sync_profile_base_files(&profile, self.base_codex_home().as_deref())?;
        let auth_path = profile.join("auth.json");
        if !auth_path.is_file() {
            // 若当前全局 auth.json 正好是此账号，补齐一份
            if let Ok(Some((bytes, meta))) = self.read_base_auth() {
                if meta.fingerprint == acc.fingerprint {
                    write_private_file_atomic(&auth_path, &bytes)?;
                }
            }
        }
        if !auth_path.is_file() {
            return Err(format!("Codex 账号「{}」缺少凭据，请在设置中重新登录", acc.label));
        }
        Ok(profile)
    }

    // ===== 配额快照缓存与实时注入 =====

    fn quota_cache_key(account_id: Option<&str>) -> String {
        account_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("__active__")
            .to_string()
    }

    pub fn cached_quota(&self, account_id: Option<&str>, now_ms: i64) -> Option<CodexQuotaSnapshot> {
        let key = Self::quota_cache_key(account_id);
        let cache = self.quota_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(&key)
            .filter(|snap| now_ms.saturating_sub(snap.fetched_at) < QUOTA_CACHE_TTL_MS)
            .cloned()
    }

    pub fn invalidate_quota_cache(&self, account_id: Option<&str>) {
        let mut cache = self.quota_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
            cache.remove(id);
        } else {
            cache.remove("__active__");
        }
    }

    /// 写入实时或查询到的配额快照，同步更新账号 `plan_type`（若有变化）并广播 `EV_CODEX_QUOTA`。
    pub fn ingest_quota_snapshot(&self, snapshot: CodexQuotaSnapshot, app: Option<&AppHandle>) {
        let key = Self::quota_cache_key(snapshot.account_id.as_deref());
        {
            let mut cache = self.quota_cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(key, snapshot.clone());
            if snapshot.account_id.is_none() {
                cache.insert("__active__".into(), snapshot.clone());
            }
        }
        // 若配额接口带回最新套餐类型，顺手同步账号元数据
        if let (Some(acc_id), Some(plan)) = (
            snapshot.account_id.as_deref(),
            snapshot.plan_type.as_deref().filter(|s| !s.is_empty()),
        ) {
            let formatted = format_plan_type(plan);
            let mut updated_snap = None;
            {
                let _guard = self.store_lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut store = self.load_store();
                if let Some(acc) = store.accounts.iter_mut().find(|a| a.id == acc_id) {
                    if acc.plan_type.as_deref() != Some(formatted.as_str()) {
                        acc.plan_type = Some(formatted);
                        let _ = self.save_store(&store);
                        updated_snap = Some(self.build_snapshot(&store));
                    }
                }
            }
            if let (Some(app), Some(snap)) = (app, updated_snap) {
                let _ = app.emit(crate::acp::EV_CODEX_ACCOUNTS, &snap);
            }
        }
        if let Some(app) = app {
            let _ = app.emit(crate::acp::EV_CODEX_QUOTA, &snapshot);
        }
    }

    pub fn cached_models(&self) -> Option<Value> {
        self.models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_cached_models(&self, value: Value) {
        *self.models_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
    }
}
