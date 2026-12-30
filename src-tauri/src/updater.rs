//! 自更新：从 GitHub Releases 检查最新版本。
//!
//! 流程：后台静默下载暂存；桌面端由用户确认后 `apply_staged`，无头模式空闲时直接应用。
//!
//! Release 资产约定：
//! - Windows：`nova-{version}.zip`（内含 `Nova.exe`）
//! - macOS：`nova-macos-{aarch64|x86_64}-{version}.zip`（内含 `Nova`）
//! - Linux：`nova-linux-{aarch64|x86_64}-{version}.zip`（内含 `Nova`）
//!
//! 仓库：`option_env!("NOVA_GH_REPO")` 或下方默认 `llyb120/nova-client`。
//!
//! Release 布局：Windows 使用主 tag（`v*` / `dev-v*`）；Linux/macOS 迟到产物发布到独立 tag
//! （`linux-v*` / `linux-dev-v*` / `macos-v*` / `macos-dev-v*`），已发布的不可变主 Release 不再追加。

mod release_notes;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, Size};
use tokio::time::Duration;

const APPLY_UPDATE_ARG: &str = "--nova-apply-update";
#[cfg(windows)]
const RESTART_PARENT_PID: &str = "NOVA_RESTART_PARENT_PID";
/// `update-manifest.json` 最大允许体积（2 MiB），防止异常响应耗尽内存。
const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;
/// 增量更新失败自动回退完整包时推送给前端的提示文案。
const FALLBACK_PROGRESS_MESSAGE: &str = "增量更新失败，已自动回退到完整包下载";
/// 后台定时下载与手动检查共用同一套临时文件，必须串行，避免进度交叉和暂存包互相覆盖。
static UPDATE_OPERATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// 最近一次在线检查发现的最新版。用于阻止已下载的中间版本在最新版下载完成前被应用。
static LATEST_DISCOVERED_VERSION: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);
/// 按 `(repo, channel, release_id)` 缓存已拉取的 `update-manifest.json`，避免 10 分钟轮询重复下载。
static MANIFEST_CACHE: LazyLock<ManifestCache> = LazyLock::new(ManifestCache::new);
/// 按 `(path, len, modified)` 缓存本地可执行文件 SHA-256，避免周期性检查重复读取 ~60MB 二进制。
static LOCAL_EXE_HASH_CACHE: LazyLock<LocalExeHashCache> = LazyLock::new(LocalExeHashCache::new);

/// 更新检查结果（与前端 `src/types.ts` `UpdateInfo` 契约对齐）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub channel: String,
    pub current: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    pub has_update: bool,
    pub staged: bool,
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    pub full_size: Option<u64>,
    pub delta_size: Option<u64>,
    pub is_delta: bool,
    /// 可选的中文用户更新说明；旧客户端忽略，缺失不影响更新。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<release_notes::ReleaseNotesView>,
}

/// 更新下载/校验/安装进度（`update:progress` 事件载荷，与前端 `UpdateProgress` 对齐）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_delta: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ManifestCacheKey {
    repo: String,
    channel: String,
    release_id: String,
}

#[derive(Clone)]
struct CachedManifest {
    manifest: nova_delta::UpdateManifest,
    notes: Option<release_notes::History>,
}

#[derive(Clone, Default)]
struct ManifestCache {
    inner: Arc<Mutex<HashMap<ManifestCacheKey, Option<CachedManifest>>>>,
}

impl ManifestCache {
    fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &ManifestCacheKey) -> Option<Option<CachedManifest>> {
        self.inner.lock().ok()?.get(key).cloned()
    }

    fn insert(&self, key: ManifestCacheKey, value: Option<CachedManifest>) {
        if let Ok(mut map) = self.inner.lock() {
            if map.len() >= 32 && !map.contains_key(&key) {
                map.clear();
            }
            map.insert(key, value);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LocalExeHashKey {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone, Default)]
struct LocalExeHashCache {
    inner: Arc<Mutex<HashMap<LocalExeHashKey, String>>>,
}

impl LocalExeHashCache {
    fn new() -> Self {
        Self::default()
    }

    fn get_or_compute_sync(&self, exe_path: &Path) -> Result<String, String> {
        let meta = std::fs::metadata(exe_path)
            .map_err(|e| format!("读取本地可执行文件元数据失败:{e}"))?;
        let key = LocalExeHashKey {
            path: exe_path.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok(),
        };
        if let Ok(map) = self.inner.lock() {
            if let Some(hash) = map.get(&key) {
                return Ok(hash.clone());
            }
        }
        let hash = nova_delta::sha256_file(exe_path)
            .map_err(|e| format!("计算本地可执行文件 SHA-256 失败:{e}"))?;
        if let Ok(mut map) = self.inner.lock() {
            if map.len() >= 16 && !map.contains_key(&key) {
                map.clear();
            }
            map.insert(key, hash.clone());
        }
        Ok(hash)
    }

    async fn get_or_compute(&self, exe_path: PathBuf) -> Result<String, String> {
        let cache = self.clone();
        tokio::task::spawn_blocking(move || cache.get_or_compute_sync(&exe_path))
            .await
            .map_err(|e| format!("计算本地可执行文件校验和任务失败:{e}"))?
    }
}

#[derive(Debug, Clone)]
struct ResolvedAsset {
    name: String,
    url: String,
    size: Option<u64>,
}

#[derive(Debug, Clone)]
struct ResolvedDeltaPlan {
    meta: nova_delta::DeltaAsset,
    download_url: String,
}

#[derive(Debug, Clone)]
struct ResolvedFullPlan {
    asset_name: String,
    download_url: String,
    size: Option<u64>,
    manifest_meta: Option<nova_delta::FullAsset>,
}

#[derive(Debug, Clone)]
struct UpdatePlan {
    info: UpdateInfo,
    full: Option<ResolvedFullPlan>,
    delta: Option<ResolvedDeltaPlan>,
}

#[derive(Debug, Clone)]
struct StageOutcome {
    staged_exe: PathBuf,
    used_delta: bool,
    downloaded: u64,
    total: Option<u64>,
    #[cfg_attr(not(test), allow(dead_code))]
    fallback_reason: Option<String>,
}

fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.1} KB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn is_safe_asset_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed == name
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains("..")
        && !trimmed
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '?' | '#' | '%') || c.is_control() || c.is_whitespace())
}

fn resolve_release_asset(release: &Value, asset_name: &str) -> Option<ResolvedAsset> {
    if let Some(assets) = release["assets"].as_array() {
        for asset in assets {
            let name = asset["name"].as_str().unwrap_or_default();
            if name.eq_ignore_ascii_case(asset_name) {
                let url = asset["url"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| asset["browser_download_url"].as_str().filter(|s| !s.is_empty()));
                if let Some(url) = url {
                    return Some(ResolvedAsset {
                        name: name.to_string(),
                        url: url.to_string(),
                        size: asset["size"].as_u64(),
                    });
                }
            }
        }
    }
    if is_safe_asset_name(asset_name) {
        if let Some(base) = release["_fallback_download_base"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            return Some(ResolvedAsset {
                name: asset_name.to_string(),
                url: format!("{}/{asset_name}", base.trim_end_matches('/')),
                size: None,
            });
        }
    }
    None
}

/// GitHub 仓库 owner/repo。编译时可设 NOVA_GH_REPO 覆盖。
fn github_repo() -> &'static str {
    option_env!("NOVA_GH_REPO").unwrap_or("llyb120/nova-client")
}

fn github_api_latest_for(channel: &str, platform: &str) -> String {
    if channel != "release" || !platform.is_empty() {
        // 各通道各保留 10 个发布；平台 Release 与主 Release 共用列表，拉取 100 条避免被挤掉。
        format!(
            "https://api.github.com/repos/{}/releases?per_page=100",
            github_repo()
        )
    } else {
        format!(
            "https://api.github.com/repos/{}/releases/latest",
            github_repo()
        )
    }
}

fn github_api_latest(channel: &str) -> String {
    github_api_latest_for(channel, platform_release_prefix())
}

const INSTALLED_CHANNEL_FILE: &str = "update-installed-channel";

fn normalize_update_channel(channel: &str) -> &'static str {
    if channel.trim() == "develop" {
        "develop"
    } else {
        "release"
    }
}

fn selected_update_channel(app: &AppHandle) -> String {
    crate::settings::Settings::load(&crate::nova_data_dir(app)).update_channel
}

fn compiled_update_channel() -> Option<&'static str> {
    option_env!("NOVA_BUILD_CHANNEL")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_update_channel)
}

fn read_installed_channel_at(data_dir: &Path) -> Option<&'static str> {
    let raw = std::fs::read_to_string(data_dir.join(INSTALLED_CHANNEL_FILE)).ok()?;
    match raw.trim() {
        "develop" => Some("develop"),
        "release" => Some("release"),
        _ => None,
    }
}

fn write_installed_channel_at(data_dir: &Path, channel: &str) {
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(
        data_dir.join(INSTALLED_CHANNEL_FILE),
        normalize_update_channel(channel),
    );
}

fn ensure_installed_channel_at(data_dir: &Path, fallback_channel: &str) -> &'static str {
    if let Some(existing) = read_installed_channel_at(data_dir) {
        return existing;
    }
    let initial =
        compiled_update_channel().unwrap_or_else(|| normalize_update_channel(fallback_channel));
    write_installed_channel_at(data_dir, initial);
    initial
}

fn persist_installed_channel_from_marker(marker_path: &Path) {
    let Some(data_dir) = marker_path.parent() else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(marker_path) else {
        return;
    };
    let Ok(marker) = serde_json::from_str::<StagedMarker>(&text) else {
        return;
    };
    write_installed_channel_at(data_dir, &marker.channel);
}

/// 判断目标通道的 `latest` 是否应当作为待升级版本：
/// - 通道中立构建（`release` 与 `develop` 共用版本号并直接复用同一套产物）在同版本号时绝不重复下载安装；
/// - 用户在设置中切换通道（`target != installed`）且目标通道最新版与当前版本不同号时，允许跨通道升级或降级；
/// - 未切换通道时严格要求 `latest > current`，防止缓存/分页延迟导致意外回退。
fn should_update_for_channel(
    target_channel: &str,
    installed_channel: &str,
    compiled_channel: Option<&str>,
    latest: &str,
    current: &str,
) -> bool {
    let target = normalize_update_channel(target_channel);
    let installed = normalize_update_channel(installed_channel);
    let same_version = match (parse_ver(latest), parse_ver(current)) {
        (Some(l), Some(c)) => l == c,
        _ => latest.trim() == current.trim(),
    };
    if same_version {
        return compiled_channel.is_some_and(|cc| cc != target && installed != target);
    }
    let channel_switch = target != installed || compiled_channel.is_some_and(|cc| cc != target);
    if channel_switch {
        return true;
    }
    match (parse_ver(latest), parse_ver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => latest.trim() != current.trim(),
    }
}

/// 当前平台专属 Release tag 前缀；Windows 沿用主 Release（空前缀）。
fn platform_release_prefix() -> &'static str {
    if update_channel().starts_with("nova-linux-") {
        "linux-"
    } else if update_channel().starts_with("nova-macos-") {
        "macos-"
    } else {
        ""
    }
}

/// 解析同渠道 tag 为 `(所属平台前缀, 版本号)`；空前缀为主 Release（兼容历史统一发布）。
fn parse_release_tag(tag: &str, channel: &str) -> Option<(&'static str, String)> {
    let channel_prefix = if channel == "develop" { "dev-v" } else { "v" };
    let tag = tag.trim();
    let platform = ["linux-", "macos-", ""]
        .into_iter()
        .find(|prefix| tag.starts_with(*prefix))?;
    let version = tag.strip_prefix(platform)?.strip_prefix(channel_prefix)?;
    (!version.is_empty()).then_some((platform, version.to_string()))
}

fn parse_release_version(release: &Value) -> Option<String> {
    let tag = release["tag_name"].as_str()?.trim();
    ["release", "develop"]
        .into_iter()
        .find_map(|channel| parse_release_tag(tag, channel).map(|(_, version)| version))
}

fn prerelease_matches_channel(release: &Value, channel: &str) -> bool {
    let is_prerelease = release["prerelease"].as_bool().unwrap_or(false);
    let is_draft = release["draft"].as_bool().unwrap_or(false);
    !is_draft && is_prerelease == (channel == "develop")
}

fn select_release_for_platform(
    value: Value,
    channel: &str,
    platform: &str,
    asset_prefix: &str,
) -> Option<Value> {
    if channel != "develop" && channel != "release" {
        return None;
    }
    let candidates: Vec<&Value> = match &value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![&value],
        _ => Vec::new(),
    };
    let mut best: Option<(&Value, (u64, u64, u64), u8)> = None;
    for release in candidates {
        if !prerelease_matches_channel(release, channel) {
            continue;
        }
        let Some(tag) = release["tag_name"].as_str() else {
            continue;
        };
        let Some((owner, version)) = parse_release_tag(tag, channel) else {
            continue;
        };
        // 主 Release 只收 Windows；Linux/macOS 收自己的平台 Release，并兼容旧统一 Release。
        if !(owner == platform || (owner.is_empty() && !platform.is_empty())) {
            continue;
        }
        let Some(ver) = parse_ver(&version) else {
            continue;
        };
        let want = format!("{asset_prefix}-{version}.zip");
        if resolve_release_asset(release, &want).is_none() {
            continue;
        }
        // 同版本优先平台专属 Release，其次才是历史统一 Release。
        let rank = u8::from(owner == platform && !platform.is_empty());
        let better = match best {
            None => true,
            Some((_, best_ver, best_rank)) => (ver, rank) > (best_ver, best_rank),
        };
        if better {
            best = Some((release, ver, rank));
        }
    }
    best.map(|(release, _, _)| release.clone())
}

fn select_release(value: Value, channel: &str) -> Option<Value> {
    select_release_for_platform(value, channel, platform_release_prefix(), update_channel())
}

fn release_version(release: &Value) -> String {
    parse_release_version(release).unwrap_or_default()
}

fn asset_name_for(version: &str) -> String {
    format!("{}-{version}.zip", update_channel())
}

/// 自更新主通道标识。
/// - Windows 继续用 `nova`（兼容存量客户端）
/// - macOS/Linux 使用带平台与架构的通道，避免跨平台误下更新包
fn update_channel() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "nova-macos-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "nova-macos-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "nova-linux-aarch64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "nova-linux-x86_64"
    }
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "aarch64", target_arch = "x86_64"))
    ))]
    {
        "nova-linux-unsupported"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        "nova"
    }
}

fn compiled_app_version() -> String {
    serde_json::from_str::<Value>(include_str!("../tauri.conf.json"))
        .ok()
        .and_then(|value| value["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// Pure CLI updater used by `Nova server update`; it never initializes Tauri, GTK, or Xvfb.
pub fn run_server_update(check_only: bool) -> Result<(), String> {
    let runtime = tokio::runtime::Runtime::new().map_err(|error| error.to_string())?;
    runtime.block_on(run_server_update_async(check_only))
}

async fn run_server_update_async(check_only: bool) -> Result<(), String> {
    let current = compiled_app_version();
    let user_agent = format!("Nova/{current}");
    let target = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok());

    let (release, _) = fetch_update_release(
        "release",
        Some(&user_agent),
        Some(Duration::from_secs(30)),
    )
    .await
    .map_err(|error| format!("检查更新失败：{error}"))?;
    let release = release.ok_or("没有找到最新 Release")?;
    let latest_raw = release_version(&release);
    if latest_raw.is_empty() {
        return Err("最新 Release 没有有效版本号".into());
    }

    let plan = plan_update_for_release(
        Some(&release),
        github_repo(),
        "release",
        &current,
        |latest, cur| {
            matches!(
                (parse_ver(latest), parse_ver(cur)),
                (Some(latest), Some(cur)) if latest > cur
            )
        },
        |_, _| false,
        target.as_deref(),
        Some(&user_agent),
        &MANIFEST_CACHE,
        &LOCAL_EXE_HASH_CACHE,
        false,
    )
    .await;

    let latest = plan
        .info
        .latest
        .clone()
        .unwrap_or(latest_raw);
    println!("当前版本：{current}");
    println!("最新版本：{latest}");
    if plan.full.is_none() {
        return Err(format!(
            "Release 中没有当前平台更新包：{}",
            asset_name_for(&latest)
        ));
    }
    if !plan.info.has_update {
        println!("已是最新版本。");
        return Ok(());
    }

    match (plan.info.is_delta, plan.info.delta_size, plan.info.full_size) {
        (true, Some(delta_size), Some(full_size)) if full_size > delta_size => {
            let saved = (((full_size - delta_size) * 100) / full_size).min(99);
            println!(
                "更新方式：增量补丁（{}，完整包 {}，节省 {}%）",
                format_bytes(delta_size),
                format_bytes(full_size),
                saved
            );
        }
        (true, Some(delta_size), _) => {
            println!("更新方式：增量补丁（{}）", format_bytes(delta_size));
        }
        (_, _, Some(full_size)) => {
            println!("更新方式：完整安装包（{}）", format_bytes(full_size));
        }
        _ => {
            println!("更新方式：完整安装包");
        }
    }

    if check_only {
        println!("发现可用更新。运行 `Nova server update` 安装。");
        return Ok(());
    }

    let target = target.ok_or("无法确定当前 Nova 可执行文件")?;
    ensure_install_dir_writable(&target)?;

    let stage_dir = std::env::temp_dir().join(format!(
        "nova-server-update-{}-{}",
        latest,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&stage_dir);
    let staged_exe_name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(current_exe_name);
    let file_prefix = format!("{}-server-{}", update_channel(), std::process::id());
    let delta_asset_name = plan.delta.as_ref().map(|d| d.meta.asset.clone());
    let full_asset_name = plan
        .full
        .as_ref()
        .map(|f| f.asset_name.clone())
        .unwrap_or_else(|| asset_name_for(&latest));

    let mut last_phase: Option<(String, Option<bool>)> = None;
    let outcome = stage_update_plan(
        &plan,
        Some(&target),
        &std::env::temp_dir(),
        &stage_dir,
        &file_prefix,
        &staged_exe_name,
        Some(&user_agent),
        |progress| {
            let key = (progress.phase.clone(), progress.is_delta);
            if last_phase.as_ref() == Some(&key) {
                return;
            }
            last_phase = Some(key);
            match (progress.phase.as_str(), progress.is_delta) {
                ("downloading", Some(true)) => {
                    let name = delta_asset_name.as_deref().unwrap_or("delta.patch");
                    if let Some(total) = progress.total {
                        println!("正在下载增量补丁 {name}（{}）...", format_bytes(total));
                    } else {
                        println!("正在下载增量补丁 {name}...");
                    }
                }
                ("downloading", Some(false)) => {
                    if let Some(total) = progress.total {
                        println!(
                            "正在下载完整包 {full_asset_name}（{}）...",
                            format_bytes(total)
                        );
                    } else {
                        println!("正在下载完整包 {full_asset_name}...");
                    }
                }
                ("patching", _) => println!("正在应用增量补丁..."),
                ("extracting", _) => println!("正在解压更新包..."),
                ("verifying", _) => println!("正在校验文件完整性..."),
                _ => {}
            }
        },
    )
    .await;

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&stage_dir);
            return Err(error);
        }
    };

    let backup = target.with_file_name(format!(
        "{}.old",
        target
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
    ));
    remove_file_if_exists(&backup);
    if let Err(error) = std::fs::rename(&target, &backup) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(format!("备份当前版本失败：{error}"));
    }
    if let Err(error) = std::fs::copy(&outcome.staged_exe, &target) {
        let _ = std::fs::rename(&backup, &target);
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(format!("安装新版本失败：{error}"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&target)
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(permissions.mode() | 0o755);
        std::fs::set_permissions(&target, permissions).map_err(|error| error.to_string())?;
    }
    let _ = std::fs::remove_dir_all(&stage_dir);
    let mode = if outcome.used_delta {
        "增量更新"
    } else {
        "完整包"
    };
    println!("已通过{mode}更新至 {latest}：{}", target.display());
    println!("旧版本备份：{}", backup.display());
    println!("请重新启动 Nova Server。");
    Ok(())
}

pub const EV_PROGRESS: &str = "update:progress";
/// 新版本已暂存就绪、可重启更新。后端定时器检测到并下载暂存后发出，前端据此显示左上角角标。
/// 载荷与 `check` 返回一致（current/latest/size/staged 等）。
pub const EV_AVAILABLE: &str = "update:available";
/// 新版本已下载好，且当前空闲（没有任务在跑）→ 主动弹窗让用户选择是否现在更新。
/// 与 EV_AVAILABLE 载荷一致；前端据此弹出更新对话框（每个版本每次运行只弹一次）。
pub const EV_PROMPT: &str = "update:prompt";

/// 暂存的更新信息（写到 app_data_dir/update-staged.json）
#[derive(Serialize, Deserialize, Clone)]
struct StagedMarker {
    version: String,
    #[serde(default = "default_release_channel")]
    channel: String,
    dir: String,
}

fn default_release_channel() -> String {
    "release".into()
}

/// 升级重启前窗口的完整状态：位置（含多屏的全局坐标）、大小、最大化/最小化、
/// 可见性与是否前台。重启后据此把窗口还原成「更新前的样子」，做到无感升级。
#[derive(Serialize, Deserialize, Clone)]
struct WindowState {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    #[serde(default)]
    maximized: bool,
    #[serde(default)]
    minimized: bool,
    #[serde(default = "default_true")]
    visible: bool,
    #[serde(default = "default_true")]
    focused: bool,
}

fn default_true() -> bool {
    true
}

impl WindowState {
    /// 最小化的窗口在 Windows 上位置会是 -32000 之类的哨兵值，此时坐标不可信，
    /// 只还原最小化状态、不套用坐标（避免把窗口丢到屏幕外）。
    fn geometry_valid(&self) -> bool {
        self.width > 0 && self.height > 0 && self.x > -30000 && self.y > -30000
    }
}

/// 升级重启后用来恢复「重启前状态」的标记（app_data_dir/update-restore.json）。
/// 替换 exe 前写入：前端先消费 `thread_id` 与 `bot_ids` 恢复会话和 Bot 面板，页面稳定后后端再消费 `window` 显示窗口。
#[derive(Serialize, Deserialize, Clone, Default)]
struct RestoreMarker {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bot_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window: Option<WindowState>,
}

impl RestoreMarker {
    fn has_pending(&self) -> bool {
        self.thread_id.is_some() || self.bot_ids.is_some() || self.window.is_some()
    }
}

/// 串行化 `update-restore.json` 的读写摘除，避免启动阶段并发消费多个字段时互相覆盖。
static RESTORE_MARKER_LOCK: Mutex<()> = Mutex::new(());

fn parse_ver(s: &str) -> Option<(u64, u64, u64)> {
    let mut it = s.trim().trim_start_matches('v').split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().unwrap_or("0").parse().ok()?;
    let c = it.next().unwrap_or("0").parse().ok()?;
    Some((a, b, c))
}

fn remember_latest_discovered(version: &str) {
    if let Ok(mut latest) = LATEST_DISCOVERED_VERSION.write() {
        *latest = Some(version.to_string());
    }
}

fn latest_discovered_version() -> Option<String> {
    LATEST_DISCOVERED_VERSION
        .read()
        .ok()
        .and_then(|latest| latest.clone())
}

fn staged_is_latest_discovered(staged: &str, latest: Option<&str>) -> bool {
    latest.map(|version| version == staged).unwrap_or(true)
}

fn marker_path(app: &AppHandle) -> Option<PathBuf> {
    Some(crate::nova_data_dir(app).join("update-staged.json"))
}

pub(crate) fn compiled_channel_name() -> &'static str {
    update_channel()
}

pub(crate) fn read_staged_dir_readonly(data_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(data_dir.join("update-staged.json")).ok()?;
    let marker: StagedMarker = serde_json::from_str(&text).ok()?;
    let trimmed = marker.dir.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

pub(crate) fn is_update_operation_in_progress() -> bool {
    UPDATE_OPERATION_LOCK.try_lock().is_err()
}

pub(crate) fn try_lock_update_operation() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    UPDATE_OPERATION_LOCK.try_lock().ok()
}

fn read_marker(app: &AppHandle) -> Option<StagedMarker> {
    let path = marker_path(app)?;
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_marker(app: &AppHandle, marker: &StagedMarker) {
    if let Some(path) = marker_path(app) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(marker) {
            let _ = std::fs::write(path, json);
        }
    }
}

fn remove_file_if_exists(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(windows)]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[cfg(windows)]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(windows)]
fn expected_pe_machine() -> Option<u16> {
    #[cfg(target_arch = "x86_64")]
    {
        Some(0x8664)
    }
    #[cfg(target_arch = "x86")]
    {
        Some(0x014c)
    }
    #[cfg(target_arch = "aarch64")]
    {
        Some(0xaa64)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")))]
    {
        None
    }
}

#[cfg(windows)]
fn pe_machine_name(machine: u16) -> &'static str {
    match machine {
        0x014c => "x86",
        0x8664 => "x64",
        0xaa64 => "arm64",
        _ => "unknown",
    }
}

#[cfg(windows)]
fn validate_pe_image(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 0x40 {
        return Err("文件太小".into());
    }
    if bytes.get(0..2) != Some(b"MZ") {
        return Err("缺少 MZ 文件头".into());
    }
    let pe_offset = read_u32(bytes, 0x3c).ok_or("缺少 PE 偏移")? as usize;
    let coff_end = pe_offset.checked_add(24).ok_or("PE 头偏移溢出")?;
    if coff_end > bytes.len() {
        return Err("PE 头不完整".into());
    }
    if bytes.get(pe_offset..pe_offset + 4) != Some(b"PE\0\0") {
        return Err("缺少 PE 文件头".into());
    }

    let machine = read_u16(bytes, pe_offset + 4).ok_or("缺少架构字段")?;
    if let Some(expected) = expected_pe_machine() {
        if machine != expected {
            return Err(format!(
                "架构不匹配，包内是 {}，当前需要 {}",
                pe_machine_name(machine),
                pe_machine_name(expected)
            ));
        }
    }

    let section_count = read_u16(bytes, pe_offset + 6).ok_or("缺少节数量")? as usize;
    if section_count == 0 {
        return Err("没有 PE 节".into());
    }
    let optional_header_size = read_u16(bytes, pe_offset + 20).ok_or("缺少可选头长度")? as usize;
    let optional_header_start = pe_offset + 24;
    let optional_header_end = optional_header_start
        .checked_add(optional_header_size)
        .ok_or("可选头长度溢出")?;
    if optional_header_end > bytes.len() {
        return Err("可选头不完整".into());
    }
    let magic = read_u16(bytes, optional_header_start).ok_or("缺少可选头标记")?;
    if magic != 0x010b && magic != 0x020b {
        return Err("可选头标记无效".into());
    }

    let section_table_end = optional_header_end
        .checked_add(section_count.checked_mul(40).ok_or("节表长度溢出")?)
        .ok_or("节表长度溢出")?;
    if section_table_end > bytes.len() {
        return Err("节表不完整".into());
    }

    for i in 0..section_count {
        let offset = optional_header_end + i * 40;
        let raw_size = read_u32(bytes, offset + 16).ok_or("缺少节大小")? as usize;
        let raw_ptr = read_u32(bytes, offset + 20).ok_or("缺少节偏移")? as usize;
        if raw_size == 0 {
            continue;
        }
        let raw_end = raw_ptr.checked_add(raw_size).ok_or("节范围溢出")?;
        if raw_ptr == 0 || raw_end > bytes.len() {
            return Err(format!(
                "文件被截断，需要至少 {} 字节，实际 {} 字节",
                raw_end,
                bytes.len()
            ));
        }
    }

    Ok(())
}

/// Mach-O CPU types we accept for the current build.
#[cfg(target_os = "macos")]
fn expected_mach_o_cputype() -> Option<u32> {
    #[cfg(target_arch = "aarch64")]
    {
        Some(0x0100_000c) // CPU_TYPE_ARM64
    }
    #[cfg(target_arch = "x86_64")]
    {
        Some(0x0100_0007) // CPU_TYPE_X86_64
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn validate_mach_o_image(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 8 {
        return Err("文件太小".into());
    }
    let magic = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    // MH_MAGIC_64 / MH_CIGAM_64 / FAT_MAGIC / FAT_CIGAM
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const MH_CIGAM_64: u32 = 0xcffa_edfe;
    const FAT_MAGIC: u32 = 0xcafe_babe;
    const FAT_CIGAM: u32 = 0xbeba_feca;
    const MH_MAGIC: u32 = 0xfeed_face;
    const MH_CIGAM: u32 = 0xcefa_edfe;

    let is_fat = magic == FAT_MAGIC || magic == FAT_CIGAM;
    let is_thin = matches!(magic, MH_MAGIC_64 | MH_CIGAM_64 | MH_MAGIC | MH_CIGAM);
    if !is_fat && !is_thin {
        return Err("缺少 Mach-O 文件头".into());
    }

    if is_thin {
        if bytes.len() < 12 {
            return Err("Mach-O 头不完整".into());
        }
        let cputype = if magic == MH_CIGAM_64 || magic == MH_CIGAM {
            u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]])
        } else {
            u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]])
        };
        if let Some(expected) = expected_mach_o_cputype() {
            if cputype != expected {
                return Err(format!(
                    "架构不匹配，包内 cputype=0x{cputype:x}，当前需要 0x{expected:x}"
                ));
            }
        }
    }
    // Universal binary：至少确认是合法 fat header，具体切片由内核按本机 arch 选择
    Ok(())
}

fn validate_staged_exe(path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取新版文件失败:{e}"))?;
    #[cfg(windows)]
    {
        validate_pe_image(&bytes).map_err(|e| format!("更新包里的可执行文件无效:{e}"))
    }
    #[cfg(target_os = "macos")]
    {
        validate_mach_o_image(&bytes).map_err(|e| format!("更新包里的可执行文件无效:{e}"))
    }
    #[cfg(target_os = "linux")]
    {
        #[cfg(target_arch = "x86_64")]
        let expected_machine = 62;
        #[cfg(target_arch = "aarch64")]
        let expected_machine = 183;
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        return Err("当前 Linux 架构暂不支持自动更新".into());
        validate_elf_image(&bytes, expected_machine)
            .map_err(|e| format!("更新包里的可执行文件无效:{e}"))
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
    {
        if bytes.is_empty() {
            return Err("更新包里的可执行文件无效:文件为空".into());
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", test))]
fn validate_elf_image(bytes: &[u8], expected_machine: u16) -> Result<(), String> {
    if bytes.len() < 20 || bytes.get(..4) != Some(b"\x7fELF") {
        return Err("缺少 ELF 文件头".into());
    }
    if !matches!(bytes[4], 1 | 2) {
        return Err("ELF 位数标记无效".into());
    }
    let machine = match bytes[5] {
        1 => u16::from_le_bytes([bytes[18], bytes[19]]),
        2 => u16::from_be_bytes([bytes[18], bytes[19]]),
        _ => return Err("ELF 字节序标记无效".into()),
    };
    if machine != expected_machine {
        return Err(format!(
            "ELF 架构不匹配:machine={machine}, expected={expected_machine}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod cli_update_tests {
    use super::*;

    #[test]
    fn validates_elf_header_and_architecture() {
        let mut bytes = vec![0u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
        assert!(validate_elf_image(&bytes, 62).is_ok());
        assert!(validate_elf_image(&bytes, 183).is_err());
        bytes[0] = 0;
        assert!(validate_elf_image(&bytes, 62).is_err());
    }
}

fn restore_path(app: &AppHandle) -> Option<PathBuf> {
    Some(crate::nova_data_dir(app).join("update-restore.json"))
}

fn normalize_restore_bot_ids(bot_ids: Option<Vec<String>>) -> Option<Vec<String>> {
    bot_ids.map(|ids| {
        let mut seen = std::collections::HashSet::new();
        ids.into_iter()
            .filter(|id| !id.is_empty() && seen.insert(id.clone()))
            .collect()
    })
}

fn write_restore_at(path: &Path, marker: &RestoreMarker) {
    let _guard = RESTORE_MARKER_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(marker) {
        let _ = std::fs::write(path, json);
    }
}

fn write_restore(app: &AppHandle, marker: &RestoreMarker) {
    let Some(path) = restore_path(app) else {
        return;
    };
    write_restore_at(&path, marker);
}

/// 抓取当前主窗口状态（替换 exe 前调用），用于重启后原样还原。
fn capture_window_state(app: &AppHandle) -> Option<WindowState> {
    let win = main_window(app)?;
    let minimized = win.is_minimized().unwrap_or(false);
    let maximized = win.is_maximized().unwrap_or(false);
    let visible = win.is_visible().unwrap_or(true);
    let focused = win.is_focused().unwrap_or(false);
    let (x, y) = win.outer_position().map(|p| (p.x, p.y)).unwrap_or((0, 0));
    let (width, height) = win
        .inner_size()
        .map(|s| (s.width, s.height))
        .unwrap_or((0, 0));
    Some(WindowState {
        x,
        y,
        width,
        height,
        maximized,
        minimized,
        visible,
        focused,
    })
}

/// 记录升级重启前的状态（当前会话 + 已打开的本机 Bot + 窗口）。thread_id 为 None 表示当时停在主页。
pub fn write_restore_state(
    app: &AppHandle,
    thread_id: Option<&str>,
    bot_ids: Option<Vec<String>>,
) {
    write_restore(
        app,
        &RestoreMarker {
            thread_id: thread_id.map(|s| s.to_string()),
            bot_ids: normalize_restore_bot_ids(bot_ids),
            window: capture_window_state(app),
        },
    );
}

fn take_restore_field_at<T>(
    path: &Path,
    take: impl FnOnce(&mut RestoreMarker) -> Option<T>,
) -> Option<T> {
    let _guard = RESTORE_MARKER_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let text = std::fs::read_to_string(path).ok()?;
    let mut marker: RestoreMarker = serde_json::from_str(&text).ok()?;
    let value = take(&mut marker);
    if marker.has_pending() {
        if let Ok(json) = serde_json::to_string_pretty(&marker) {
            let _ = std::fs::write(path, json);
        }
    } else {
        let _ = std::fs::remove_file(path);
    }
    value
}

fn take_restore_field<T>(
    app: &AppHandle,
    take: impl FnOnce(&mut RestoreMarker) -> Option<T>,
) -> Option<T> {
    let path = restore_path(app)?;
    take_restore_field_at(&path, take)
}

/// 读取并摘除「待恢复会话」字段，保留其余状态供页面稳定后再恢复。
/// 仅升级重启会写入该标记，普通启动读到 None。
pub fn take_restore_thread(app: &AppHandle) -> Option<String> {
    take_restore_field(app, |marker| marker.thread_id.take())
}

/// 读取并摘除「待恢复 Bot 面板」字段。
/// 仅桌面端升级重启会写入该标记（`Some([])` 表示更新前已明确关闭，`Some([..])` 表示打开）；普通启动读到 None。
pub fn take_restore_bots(app: &AppHandle) -> Option<Vec<String>> {
    take_restore_field(app, |marker| marker.bot_ids.take())
}

/// 取主窗口（label 固定为 "main"；兜底取任意一个窗口，避免 label 变化导致取不到）。
fn main_window(app: &AppHandle) -> Option<tauri::Window> {
    app.get_window("main")
        .or_else(|| app.windows().into_values().next())
}

/// 读取窗口恢复状态并从标记里摘除（保留其余字段供前端后续恢复）。
fn take_restore_window(app: &AppHandle) -> Option<WindowState> {
    take_restore_field(app, |marker| marker.window.take())
}

/// 配置里的最小窗口尺寸，换算成当前窗口所在屏的物理像素。存档比它还小说明被写坏过，不能拿来还原。
fn min_inner_size(win: &tauri::Window) -> (i32, i32) {
    let scale = win.scale_factor().unwrap_or(1.0);
    let config = win.app_handle().config().app.windows.first();
    let physical = |value: Option<f64>, fallback: f64| (value.unwrap_or(fallback) * scale).round() as i32;
    (physical(config.and_then(|config| config.min_width), 960.0), physical(config.and_then(|config| config.min_height), 600.0))
}

fn apply_window_state(win: &tauri::Window, ws: &WindowState) {
    let (min_width, min_height) = min_inner_size(win);
    // 先还原几何：最大化优先，否则按保存的全局坐标+大小（全局坐标天然支持多屏）
    if ws.maximized {
        let _ = win.maximize();
    } else if ws.geometry_valid() && ws.width as i32 >= min_width && ws.height as i32 >= min_height {
        let _ = win.set_position(Position::Physical(PhysicalPosition { x: ws.x, y: ws.y }));
        let _ = win.set_size(Size::Physical(PhysicalSize {
            width: ws.width,
            height: ws.height,
        }));
    }
    // 再还原前后台。升级后如果保持完全隐藏，用户看到的就是“程序没重启”；
    // 所以不可见状态改为后台显示，最小化仍按最小化还原。
    if !ws.visible {
        let _ = win.show();
        return;
    }
    if ws.minimized {
        let _ = win.show();
        let _ = win.minimize();
    } else if ws.focused {
        let _ = win.show();
        let _ = win.set_focus();
    } else {
        // 升级前在后台（可见但非前台）：显示但不抢占焦点，避免打断用户当前操作
        let _ = win.show();
    }
}

/// 启动早期调用：升级重启则把窗口还原成更新前的样子；普通启动则正常显示并聚焦。
/// 窗口在配置里以 visible:false 创建，统一由这里决定如何呈现，避免升级重启时的闪烁/抢焦点。
pub fn restore_window_on_launch(app: &AppHandle) {
    let data_dir = crate::nova_data_dir(app);
    let selected_channel = crate::settings::Settings::load(&data_dir).update_channel;
    let _ = ensure_installed_channel_at(&data_dir, &selected_channel);
    let Some(win) = main_window(app) else {
        return;
    };
    let remember = std::fs::read_to_string(data_dir.join("window-layout-enabled")).ok().as_deref() != Some("false");
    REMEMBER_WINDOW_LAYOUT.store(remember, std::sync::atomic::Ordering::SeqCst);
    match take_restore_window(app) {
        Some(ws) => apply_window_state(&win, &ws),
        None => {
            #[cfg(windows)]
            if restore_window_layout(&win) {
                WINDOW_LAYOUT_READY.store(true, std::sync::atomic::Ordering::SeqCst);
                return;
            }
            let _ = win.show();
            let _ = win.set_focus();
        }
    }
    #[cfg(windows)]
    WINDOW_LAYOUT_READY.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(windows)]
static WINDOW_LAYOUT_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
static WINDOW_LAYOUT_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(windows)]
static WINDOW_LAYOUT_SAVE_SCHEDULED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REMEMBER_WINDOW_LAYOUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

// Windows 的 normalPosition 在最大化/最小化期间仍保留还原后的尺寸，避免保存成整屏大小。
#[cfg(windows)]
#[derive(Serialize, Deserialize)]
struct SavedWindowPlacement {
    flags: u32,
    show_cmd: u32,
    normal_position: [i32; 4],
}

#[cfg(windows)]
impl SavedWindowPlacement {
    /// 最小化不能交给 SetWindowPlacement：tao 并不知道窗口被最小化，随后 `show()` 按它自己的样式
    /// 重刷（SetWindowLong 清掉 WS_MINIMIZE 却不改矩形 + SWP_NOSIZE），窗口就停在最小化时的图标
    /// 矩形上——大约 100x50 的一小块。所以最小化一律还原成最小化前的形态：
    /// `WPF_RESTORETOMAXIMIZED` 说明最小化前是最大化。
    fn shown(self) -> Self {
        if self.show_cmd != 2 {
            return self;
        }
        Self { show_cmd: if self.flags & 2 != 0 { 3 } else { 1 }, flags: self.flags & !2, ..self }
    }

    /// 存档的正常矩形小于最小窗口尺寸，说明被写坏过。
    fn large_enough(&self, min: (i32, i32)) -> bool {
        let [left, top, right, bottom] = self.normal_position;
        right - left >= min.0 && bottom - top >= min.1
    }

    fn native(&self) -> Option<windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT> {
        use windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT;
        let [left, top, right, bottom] = self.normal_position;
        if right <= left || bottom <= top || !matches!(self.show_cmd, 1 | 2 | 3) { return None; }
        let mut placement: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
        placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        placement.flags = self.flags;
        placement.showCmd = self.show_cmd;
        placement.rcNormalPosition = windows_sys::Win32::Foundation::RECT { left, top, right, bottom };
        Some(placement)
    }
}

#[cfg(windows)]
fn restore_window_layout(win: &tauri::Window) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPlacement;
    let path = crate::nova_data_dir(win.app_handle()).join("window-layout.json");
    if !REMEMBER_WINDOW_LAYOUT.load(std::sync::atomic::Ordering::SeqCst) { return false; }
    let saved = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<SavedWindowPlacement>(&bytes).ok());
    let Some(saved) = saved.map(SavedWindowPlacement::shown) else { return false; };
    // 极小尺寸的存档（最小化还原留下的图标矩形）弃用并删掉，回到窗口自己的默认尺寸。
    if !saved.large_enough(min_inner_size(win)) { let _ = std::fs::remove_file(&path); return false; }
    let Some(placement) = saved.native() else { return false; };
    let Ok(hwnd) = win.hwnd() else { return false; };
    // SetWindowPlacement 负责最大化还原尺寸、工作区坐标及屏幕变化后的可见位置。
    if unsafe { SetWindowPlacement(hwnd.0 as _, &placement) } == 0 { return false; }
    // SetWindowPlacement 只在原生层显示了窗口，tao 仍记着「隐藏」；不同步的话，第一次最大化/最小化时
    // tao 按自己的状态重刷样式会把窗口连同任务栏图标一起藏掉。SW_SHOW 不改变最大化/最小化状态。
    let _ = win.show();
    if saved.show_cmd != 2 { let _ = win.set_focus(); }
    true
}

#[cfg(windows)]
fn save_window_layout(app: &AppHandle) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT};
    let Some(win) = main_window(app) else { return; };
    let Ok(hwnd) = win.hwnd() else { return; };
    let mut placement: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    if unsafe { GetWindowPlacement(hwnd.0 as _, &mut placement) } == 0 { return; }
    let rect = placement.rcNormalPosition;
    let saved = SavedWindowPlacement { flags: placement.flags, show_cmd: placement.showCmd, normal_position: [rect.left, rect.top, rect.right, rect.bottom] };
    // 拿不到可信的正常矩形就不写，免得下次启动还原成极小窗口；旧存档还能用。
    if !saved.large_enough(min_inner_size(&win)) { return; }
    let Ok(bytes) = serde_json::to_vec(&saved) else { return; };
    let dir = crate::nova_data_dir(app);
    let _ = std::fs::create_dir_all(&dir);
    let temp = dir.join("window-layout.json.tmp");
    if std::fs::write(&temp, bytes).is_ok() { let _ = std::fs::rename(temp, dir.join("window-layout.json")); }
}

#[cfg(windows)]
pub fn remember_window_layout(app: &AppHandle, flush: bool) {
    use std::sync::atomic::Ordering;
    if !WINDOW_LAYOUT_READY.load(Ordering::SeqCst) || !REMEMBER_WINDOW_LAYOUT.load(Ordering::SeqCst) { return; }
    let revision = WINDOW_LAYOUT_REVISION.fetch_add(1, Ordering::SeqCst) + 1;
    if flush {
        WINDOW_LAYOUT_SAVE_SCHEDULED.store(false, Ordering::SeqCst);
        save_window_layout(app);
        return;
    }
    if WINDOW_LAYOUT_SAVE_SCHEDULED.swap(true, Ordering::SeqCst) { return; }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut settled_revision = revision;
        loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let latest = WINDOW_LAYOUT_REVISION.load(Ordering::SeqCst);
            if latest != settled_revision {
                settled_revision = latest;
                continue;
            }
            WINDOW_LAYOUT_SAVE_SCHEDULED.store(false, Ordering::SeqCst);
            let capture = app.clone();
            let _ = app.run_on_main_thread(move || {
                if WINDOW_LAYOUT_REVISION.load(Ordering::SeqCst) == settled_revision && REMEMBER_WINDOW_LAYOUT.load(Ordering::SeqCst) { save_window_layout(&capture); }
            });
            break;
        }
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowLayoutSettings {
    width: f64,
    height: f64,
    maximized: bool,
    remember: bool,
}

#[tauri::command]
pub fn get_window_layout(app: AppHandle) -> Result<WindowLayoutSettings, String> {
    let win = main_window(&app).ok_or("主窗口不可用")?;
    let scale = win.scale_factor().map_err(|e| e.to_string())?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(scale);
    Ok(WindowLayoutSettings { width: size.width.round(), height: size.height.round(), maximized: win.is_maximized().unwrap_or(false), remember: REMEMBER_WINDOW_LAYOUT.load(std::sync::atomic::Ordering::SeqCst) })
}

#[tauri::command]
pub fn set_window_layout(app: AppHandle, width: Option<f64>, height: Option<f64>, maximized: Option<bool>, remember: Option<bool>, reset: Option<bool>) -> Result<(), String> {
    if width.is_some_and(|v| !v.is_finite() || !(960.0..=16384.0).contains(&v)) || height.is_some_and(|v| !v.is_finite() || !(600.0..=16384.0).contains(&v)) {
        return Err("窗口宽度至少 960，高度至少 600，且不能超过 16384".into());
    }
    let win = main_window(&app).ok_or("主窗口不可用")?;
    let reset = reset.unwrap_or(false);
    if reset || width.is_some() || height.is_some() || maximized == Some(false) {
        win.unminimize().map_err(|e| e.to_string())?;
        win.unmaximize().map_err(|e| e.to_string())?;
    }
    if reset || width.is_some() || height.is_some() {
        let defaults = &app.config().app.windows[0];
        let current = get_window_layout(app.clone())?;
        win.set_size(Size::Logical(tauri::LogicalSize { width: if reset { defaults.width } else { width.unwrap_or(current.width) }, height: if reset { defaults.height } else { height.unwrap_or(current.height) } })).map_err(|e| e.to_string())?;
    }
    if reset { win.center().map_err(|e| e.to_string())?; }
    else if maximized == Some(true) { win.maximize().map_err(|e| e.to_string())?; }
    if let Some(remember) = if reset { Some(true) } else { remember } {
        let dir = crate::nova_data_dir(&app);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("window-layout-enabled"), remember.to_string()).map_err(|e| e.to_string())?;
        REMEMBER_WINDOW_LAYOUT.store(remember, std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(windows)]
    remember_window_layout(&app, false);
    Ok(())
}

#[cfg(all(test, windows))]
mod window_layout_tests {
    use super::*;

    #[test]
    fn persisted_placement_keeps_restore_bounds_and_window_mode() {
        for show_cmd in [1, 2, 3] {
            let saved = SavedWindowPlacement { flags: 2, show_cmd, normal_position: [-1600, 80, -320, 900] };
            let bytes = serde_json::to_vec(&saved).unwrap();
            let restored: SavedWindowPlacement = serde_json::from_slice(&bytes).unwrap();
            let native = restored.native().unwrap();
            assert_eq!(native.showCmd, show_cmd);
            assert_eq!(native.flags, 2);
            assert_eq!(native.rcNormalPosition.left, -1600);
            assert_eq!(native.rcNormalPosition.right - native.rcNormalPosition.left, 1280);
            assert_eq!(native.rcNormalPosition.bottom - native.rcNormalPosition.top, 820);
        }
        assert!(SavedWindowPlacement { flags: 0, show_cmd: 0, normal_position: [0, 0, 1280, 820] }.native().is_none());
        assert!(SavedWindowPlacement { flags: 0, show_cmd: 1, normal_position: [0, 0, 0, 820] }.native().is_none());
    }

    #[test]
    fn a_minimized_placement_restores_to_the_previous_mode() {
        let minimized = |flags| SavedWindowPlacement { flags, show_cmd: 2, normal_position: [2103, 67, 3367, 915] };
        assert_eq!(minimized(0).shown().show_cmd, 1);
        assert_eq!(minimized(2).shown().show_cmd, 3);
        assert_eq!(minimized(2).shown().flags, 0);
        assert_eq!(SavedWindowPlacement { show_cmd: 3, ..minimized(0) }.shown().show_cmd, 3);
    }

    #[test]
    fn an_icon_sized_placement_is_rejected() {
        let icon = SavedWindowPlacement { flags: 0, show_cmd: 1, normal_position: [0, 0, 100, 50] };
        assert!(!icon.large_enough((960, 600)));
        assert!(SavedWindowPlacement { normal_position: [2103, 67, 3367, 915], ..icon }.large_enough((960, 600)));
    }
}

/// 已暂存且仍然有效（目录里有可执行文件）的更新版本
fn valid_staged(app: &AppHandle) -> Option<StagedMarker> {
    let marker = read_marker(app)?;
    let exe_name = current_exe_name();
    let dir = Path::new(&marker.dir);
    let exe = find_exe(dir, &exe_name)?;
    match validate_staged_exe(&exe) {
        Ok(()) => Some(marker),
        Err(_) => {
            if let Some(path) = marker_path(app) {
                remove_file_if_exists(&path);
            }
            let _ = std::fs::remove_dir_all(dir);
            None
        }
    }
}

/// 本地判断：是否已下载好「比当前版本更新」的暂存版本（不联网，供静默升级判定用）。
/// 返回该版本号；无暂存或暂存不比当前新时返回 None。
pub fn staged_upgrade_version(app: &AppHandle) -> Option<String> {
    let marker = valid_staged(app)?;
    let current = app.package_info().version.to_string();
    let latest = latest_discovered_version();
    let data_dir = crate::nova_data_dir(app);
    let target_channel = crate::settings::Settings::load(&data_dir).update_channel;
    let installed_channel = ensure_installed_channel_at(&data_dir, &target_channel);
    if marker.channel == target_channel
        && staged_is_latest_discovered(&marker.version, latest.as_deref())
        && should_update_for_channel(
            &target_channel,
            installed_channel,
            compiled_update_channel(),
            &marker.version,
            &current,
        )
    {
        Some(marker.version)
    } else {
        None
    }
}

fn current_exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
        .unwrap_or_else(|| {
            #[cfg(windows)]
            {
                "Nova.exe".into()
            }
            #[cfg(not(windows))]
            {
                "Nova".into()
            }
        })
}

/// 更新检查/下载专用 HTTP 客户端：走系统代理（Windows 注册表 / macOS 网络偏好 /
/// 环境变量 HTTP(S)_PROXY，与浏览器「使用系统代理」一致）。
fn update_http_client(
    user_agent: Option<&str>,
    request_timeout: Option<Duration>,
    use_proxy: bool,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // GitHub asset API returns 403 without User-Agent; downloads call this with None.
        .user_agent(user_agent.unwrap_or("Nova"));
    if !use_proxy {
        builder = builder.no_proxy();
    }
    if let Some(t) = request_timeout {
        builder = builder.timeout(t);
    }
    builder.build().map_err(|e| e.to_string())
}

fn update_proxy_configured(url: &str) -> bool {
    let Ok(uri) = url.parse() else { return false };
    hyper_util::client::proxy::matcher::Matcher::from_system()
        .intercept(&uri)
        .is_some()
}

fn should_retry_update_without_proxy(status: reqwest::StatusCode, proxy_configured: bool) -> bool {
    status == reqwest::StatusCode::FORBIDDEN && proxy_configured
}

fn is_loopback_url(url: &str) -> bool {
    url.parse::<reqwest::Url>()
        .ok()
        .and_then(|parsed| {
            parsed.host_str().map(|host| {
                host.eq_ignore_ascii_case("localhost")
                    || host == "127.0.0.1"
                    || host == "::1"
                    || host == "[::1]"
            })
        })
        .unwrap_or(false)
}

async fn send_update_get(
    url: &str,
    accept: &str,
    user_agent: Option<&str>,
    request_timeout: Option<Duration>,
) -> Result<(reqwest::Response, reqwest::Client), String> {
    let use_proxy = !is_loopback_url(url);
    let proxy_configured = use_proxy && update_proxy_configured(url);
    let mut client = update_http_client(user_agent, request_timeout, use_proxy)?;
    let mut response = client
        .get(url)
        .header("Accept", accept)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if should_retry_update_without_proxy(response.status(), proxy_configured) {
        client = update_http_client(user_agent, request_timeout, false)?;
        response = client
            .get(url)
            .header("Accept", accept)
            .send()
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok((response, client))
}

async fn request_update_release(
    url: &str,
    user_agent: Option<&str>,
    request_timeout: Option<Duration>,
) -> Result<(reqwest::Response, reqwest::Client), String> {
    send_update_get(url, "application/vnd.github+json", user_agent, request_timeout).await
}

fn release_tags_from_feed_for(feed: &str, channel: &str, platform: &str) -> Vec<String> {
    let mut ranked: Vec<((u64, u64, u64), u8, String)> = Vec::new();
    for entry in feed.split("<entry>").skip(1) {
        let Some(tag) = entry
            .split_once("<id>")
            .and_then(|(_, rest)| rest.split_once("</id>"))
            .map(|(id, _)| id.trim())
            .and_then(|id| id.split_once("Repository/"))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(_, tag)| tag.trim().to_string())
        else {
            continue;
        };
        let Some((owner, version)) = parse_release_tag(&tag, channel) else {
            continue;
        };
        if !(owner == platform || (owner.is_empty() && !platform.is_empty())) {
            continue;
        }
        let Some(ver) = parse_ver(&version) else {
            continue;
        };
        // 平台专属 Release 同版本优先于旧统一 Release。
        let rank = u8::from(owner == platform && !platform.is_empty());
        ranked.push((ver, rank, tag));
    }
    ranked.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    ranked.into_iter().map(|(_, _, tag)| tag).collect()
}

fn release_tag_from_feed_for(feed: &str, channel: &str, platform: &str) -> Option<String> {
    release_tags_from_feed_for(feed, channel, platform).into_iter().next()
}

fn release_tag_from_feed(feed: &str, channel: &str) -> Option<String> {
    release_tag_from_feed_for(feed, channel, platform_release_prefix())
}



fn release_from_tag_with_base_for(
    base_url: &str,
    repo: &str,
    tag: &str,
    channel: &str,
    platform: &str,
    asset_prefix: &str,
) -> Option<Value> {
    let tag = tag.trim();
    let (owner, version) = parse_release_tag(tag, channel)?;
    // 与候选筛选一致：主 Release 仅供 Windows；Linux/macOS 只收本平台 tag 或旧统一 tag。
    if !(owner == platform || (owner.is_empty() && !platform.is_empty())) {
        return None;
    }
    let base = base_url.trim_end_matches('/');
    let download_base = format!("{base}/{repo}/releases/download/{tag}");
    let zip_asset = format!("{asset_prefix}-{version}.zip");
    let manifest_asset = nova_delta::MANIFEST_ASSET_NAME;
    Some(json!({
        "tag_name": tag,
        "prerelease": channel != "release",
        "draft": false,
        "_fallback_download_base": download_base,
        "assets": [
            {
                "name": zip_asset,
                "browser_download_url": format!("{download_base}/{zip_asset}")
            },
            {
                "name": manifest_asset,
                "browser_download_url": format!("{download_base}/{manifest_asset}")
            }
        ]
    }))
}

fn release_from_tag_with_base(
    base_url: &str,
    repo: &str,
    tag: &str,
    channel: &str,
) -> Option<Value> {
    release_from_tag_with_base_for(
        base_url,
        repo,
        tag,
        channel,
        platform_release_prefix(),
        update_channel(),
    )
}

fn release_from_tag(tag: &str, channel: &str) -> Option<Value> {
    release_from_tag_with_base("https://github.com", github_repo(), tag, channel)
}

/// Atom 只列 tag 不列资产；探测当前架构 ZIP 是否存在，404/410 时继续尝试下一候选。
async fn release_asset_available(
    client: &reqwest::Client,
    url: &str,
) -> Result<bool, String> {
    let classify = |status: reqwest::StatusCode| match status {
        reqwest::StatusCode::OK | reqwest::StatusCode::PARTIAL_CONTENT => Some(true),
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE => Some(false),
        _ => None,
    };
    let response = client
        .head(url)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if let Some(found) = classify(response.status()) {
        return Ok(found);
    }
    let response = client
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    match classify(response.status()) {
        Some(found) => Ok(found),
        None => Err(format!("备用更新源 HTTP {}", response.status())),
    }
}

/// GitHub REST API 的匿名额度按出口 IP 共享；额度耗尽返回 403 时改走不计该额度的
/// Releases 网页/Atom，并探测当前架构更新包确实存在后再采用。
async fn github_web_release(
    client: &reqwest::Client,
    channel: &str,
) -> Result<Option<Value>, String> {
    let platform = platform_release_prefix();
    if channel != "release" || !platform.is_empty() {
        let response = client
            .get(format!(
                "https://github.com/{}/releases.atom",
                github_repo()
            ))
            .header("Accept", "application/atom+xml")
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("备用更新源 HTTP {}", response.status()));
        }
        let body = response.text().await.map_err(|error| error.to_string())?;
        for tag in release_tags_from_feed_for(&body, channel, platform) {
            let Some(release) = release_from_tag(&tag, channel) else {
                continue;
            };
            let version = release_version(&release);
            let Some(zip) = resolve_release_asset(&release, &asset_name_for(&version)) else {
                continue;
            };
            if release_asset_available(client, &zip.url).await? {
                return Ok(Some(release));
            }
        }
        return Ok(None);
    }
    let response = client
        .get(format!(
            "https://github.com/{}/releases/latest",
            github_repo()
        ))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("备用更新源 HTTP {}", response.status()));
    }
    let tag = response
        .url()
        .path()
        .split_once("/releases/tag/")
        .map(|(_, tag)| tag.to_string());
    Ok(tag.and_then(|tag| release_from_tag(&tag, channel)))
}

const MAX_RELEASE_PAGES: usize = 5;

fn response_next_link(response: &reqwest::Response) -> Option<String> {
    let link = response.headers().get(reqwest::header::LINK)?.to_str().ok()?;
    link.split(',').find_map(|part| {
        let (url, rest) = part.split_once(';')?;
        rest.contains("rel=\"next\"")
            .then(|| url.trim().trim_start_matches('<').trim_end_matches('>').to_string())
    })
}

async fn fetch_update_release(
    channel: &str,
    user_agent: Option<&str>,
    request_timeout: Option<Duration>,
) -> Result<(Option<Value>, reqwest::Client), String> {
    let url = github_api_latest(channel);
    let (response, client) = request_update_release(&url, user_agent, request_timeout).await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok((None, client));
    }
    if response.status() == reqwest::StatusCode::FORBIDDEN {
        return Ok((github_web_release(&client, channel).await?, client));
    }
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let mut next_url = response_next_link(&response);
    let raw: Value = response
        .json()
        .await
        .map_err(|error| format!("更新信息解析失败:{error}"))?;
    let mut candidates = match raw {
        Value::Array(items) => items,
        other => vec![other],
    };
    let mut pages_fetched = 1;
    // 平台 Release 与主 Release 共用列表接口，有限翻页收集候选后统一选最高可用版本。
    while let Some(next) = next_url.take() {
        if pages_fetched >= MAX_RELEASE_PAGES {
            break;
        }
        let Ok((resp, _)) = request_update_release(&next, user_agent, request_timeout).await else {
            // 后续页失败时保留已收集候选；若一页都没有可用版本，返回明确错误避免误报“无更新”。
            if select_release(Value::Array(candidates.clone()), channel).is_none() {
                return Err(format!("更新源分页请求失败:{next}"));
            }
            break;
        };
        if !resp.status().is_success() {
            if select_release(Value::Array(candidates.clone()), channel).is_none() {
                return Err(format!("更新源分页返回 HTTP {}", resp.status()));
            }
            break;
        }
        next_url = response_next_link(&resp);
        let Ok(Value::Array(mut page)) = resp.json::<Value>().await else {
            if select_release(Value::Array(candidates.clone()), channel).is_none() {
                return Err("更新源分页响应解析失败".to_string());
            }
            break;
        };
        candidates.append(&mut page);
        pages_fetched += 1;
    }
    Ok((select_release(Value::Array(candidates), channel), client))
}

fn manifest_cache_key(repo: &str, channel: &str, release: &Value, latest: &str) -> ManifestCacheKey {
    let release_id = release["tag_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(latest)
        .to_string();
    ManifestCacheKey { repo: repo.to_string(), channel: channel.to_string(), release_id }
}

async fn fetch_manifest_cached(
    cache: &ManifestCache,
    repo: &str,
    channel: &str,
    release: &Value,
    latest: &str,
    user_agent: Option<&str>,
) -> Option<CachedManifest> {
    let key = manifest_cache_key(repo, channel, release, latest);
    if let Some(cached) = cache.get(&key) {
        return cached;
    }

    let Some(manifest_asset) = resolve_release_asset(release, nova_delta::MANIFEST_ASSET_NAME)
    else {
        cache.insert(key, None);
        return None;
    };

    let (mut response, _) = match send_update_get(
        &manifest_asset.url,
        "application/octet-stream",
        user_agent,
        Some(Duration::from_secs(15)),
    )
    .await
    {
        Ok(res) => res,
        Err(error) => {
            eprintln!("[updater] 获取 update-manifest.json 失败，回退完整包：{error}");
            return None;
        }
    };

    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
        cache.insert(key, None);
        return None;
    }
    if !status.is_success() {
        eprintln!("[updater] 获取 update-manifest.json 返回 HTTP {status}，回退完整包");
        return None;
    }

    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len().saturating_add(chunk.len()) > MAX_MANIFEST_BYTES {
                    eprintln!("[updater] update-manifest.json 体积超过上限，忽略并回退完整包");
                    cache.insert(key, None);
                    return None;
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(error) => {
                eprintln!("[updater] 读取 update-manifest.json 中断，回退完整包：{error}");
                return None;
            }
        }
    }

    let manifest = match serde_json::from_slice::<nova_delta::UpdateManifest>(&bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("[updater] 解析 update-manifest.json 失败，回退完整包：{error}");
            cache.insert(key, None);
            return None;
        }
    };

    if manifest.schema_version != nova_delta::SCHEMA_VERSION {
        eprintln!(
            "[updater] 不支持的 update-manifest.json schemaVersion={}，回退完整包",
            manifest.schema_version
        );
        cache.insert(key, None);
        return None;
    }

    // Optional notes are parsed separately, only after the original installer
    // manifest has passed its existing validation. A bad note field can
    // never turn a usable full/delta manifest into a failure.
    let notes = release_notes::from_manifest(&bytes, channel, latest);
    let cached = CachedManifest { manifest, notes };
    cache.insert(key, Some(cached.clone()));
    Some(cached)
}

#[allow(clippy::too_many_arguments)]
async fn plan_update_for_release<FHas, FStaged>(
    release: Option<&Value>,
    repo: &str,
    channel: &str,
    current: &str,
    compute_has_update: FHas,
    is_already_staged: FStaged,
    current_exe: Option<&Path>,
    user_agent: Option<&str>,
    manifest_cache: &ManifestCache,
    exe_hash_cache: &LocalExeHashCache,
    record_discovered: bool,
) -> UpdatePlan
where
    FHas: FnOnce(&str, &str) -> bool,
    FStaged: FnOnce(&str, &str) -> bool,
{
    let empty_plan = |latest: Option<String>| UpdatePlan {
        info: UpdateInfo {
            channel: channel.to_string(),
            current: current.to_string(),
            latest,
            has_update: false,
            staged: false,
            size: None,
            download_url: None,
            full_size: None,
            delta_size: None,
            is_delta: false,
            release_notes: None,
        },
        full: None,
        delta: None,
    };

    let Some(release) = release else {
        return empty_plan(None);
    };
    let latest = release_version(release);
    if latest.is_empty() {
        return empty_plan(None);
    }

    let want = asset_name_for(&latest);
    let Some(full_asset) = resolve_release_asset(release, &want) else {
        return empty_plan(Some(latest));
    };
    if record_discovered {
        // 仅在确认该版本已提供本平台更新包后才记录发现版本，避免 Windows 先发版、
        // macOS/Linux 尚在异步追加的窗口期内把本机已暂存的可用更新包误判过期。
        remember_latest_discovered(&latest);
    }

    let has_update = compute_has_update(&latest, current);
    let staged = has_update && is_already_staged(&latest, channel);
    // Normal REST release metadata already carries the optional history.
    // Staged checks preserve their existing no-manifest-network behavior.
    let mut history = if has_update {
        release["body"].as_str().and_then(|body| release_notes::from_body(body, channel, &latest))
    } else { None };
    if staged {
        if let Some(notes) = manifest_cache.get(&manifest_cache_key(repo, channel, release, &latest))
            .flatten().and_then(|cached| cached.notes) {
            history = Some(notes);
        }
    }

    let mut full_manifest_meta: Option<nova_delta::FullAsset> = None;
    let mut full_zip_size = full_asset.size;
    let mut resolved_delta: Option<ResolvedDeltaPlan> = None;

    // 仅在存在可用更新且尚未暂存时拉取/查询 manifest 并匹配本地二进制 SHA-256。
    if has_update && !staged {
        let manifest =
            fetch_manifest_cached(manifest_cache, repo, channel, release, &latest, user_agent)
                .await;
        let platform_key = nova_delta::current_platform_key();
        let asset_prefix = update_channel();
        if let Some(cached) = manifest.as_ref() {
            // Canonical manifest metadata is preferred; release body also
            // handles already staged/restored updates without another request.
            if let Some(notes) = cached.notes.as_ref() { history = Some(notes.clone()); }
            let manifest = &cached.manifest;
            if let Some(platform) =
                nova_delta::select_platform(manifest, platform_key, Some(asset_prefix))
            {
                full_manifest_meta = Some(platform.full.clone());
                if full_zip_size.is_none() && platform.full.size > 0 {
                    full_zip_size = Some(platform.full.size);
                }
                if !platform.deltas.is_empty() {
                    if let Some(exe_path) = current_exe {
                        match exe_hash_cache.get_or_compute(exe_path.to_path_buf()).await {
                            Ok(local_sha256) => {
                                if let Some(delta) = nova_delta::select_delta(
                                    manifest,
                                    platform_key,
                                    Some(asset_prefix),
                                    &local_sha256,
                                ) {
                                    if let Some(delta_asset) =
                                        resolve_release_asset(release, &delta.asset)
                                    {
                                        resolved_delta = Some(ResolvedDeltaPlan {
                                            meta: delta.clone(),
                                            download_url: delta_asset.url,
                                        });
                                    }
                                }
                            }
                            Err(error) => {
                                eprintln!(
                                    "[updater] 计算本地可执行文件 SHA-256 失败，跳过增量更新：{error}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    let (is_delta, delta_size, effective_size, effective_url) = match &resolved_delta {
        Some(delta) => (
            true,
            Some(delta.meta.size),
            Some(delta.meta.size),
            delta.download_url.clone(),
        ),
        None => (false, None, full_zip_size, full_asset.url.clone()),
    };

    let release_notes = history.as_ref().and_then(|notes| release_notes::view(notes, current, &latest));
    UpdatePlan {
        info: UpdateInfo {
            channel: channel.to_string(),
            current: current.to_string(),
            latest: Some(latest),
            has_update,
            staged,
            size: effective_size,
            download_url: Some(effective_url),
            full_size: full_zip_size,
            delta_size,
            is_delta,
            release_notes,
        },
        full: Some(ResolvedFullPlan {
            asset_name: full_asset.name,
            download_url: full_asset.url,
            size: full_zip_size,
            manifest_meta: full_manifest_meta,
        }),
        delta: resolved_delta,
    }
}

async fn resolve_desktop_update_plan(app: &AppHandle) -> Result<UpdatePlan, String> {
    let current = app.package_info().version.to_string();
    let channel = selected_update_channel(app);
    let user_agent = format!("Nova/{current}");
    let (release, _) = fetch_update_release(
        &channel,
        Some(&user_agent),
        Some(Duration::from_secs(15)),
    )
    .await
    .map_err(|e| format!("检查更新失败:{e}"))?;
    let current_exe = std::env::current_exe().ok();
    let data_dir = crate::nova_data_dir(app);
    let installed_channel = ensure_installed_channel_at(&data_dir, &channel);
    let compiled_channel = compiled_update_channel();
    let plan = plan_update_for_release(
        release.as_ref(),
        github_repo(),
        &channel,
        &current,
        |latest, cur| {
            let has_update = should_update_for_channel(
                &channel,
                installed_channel,
                compiled_channel,
                latest,
                cur,
            );
            if !has_update
                && normalize_update_channel(&channel) != installed_channel
                && compiled_channel.is_none()
            {
                write_installed_channel_at(&data_dir, &channel);
            }
            has_update
        },
        |latest, chan| {
            valid_staged(app)
                .map(|m| m.version == latest && m.channel == chan)
                .unwrap_or(false)
        },
        current_exe.as_deref(),
        Some(&user_agent),
        &MANIFEST_CACHE,
        &LOCAL_EXE_HASH_CACHE,
        true,
    )
    .await;
    Ok(plan)
}

/// 查询最新版本并与当前版本比较（GitHub Releases）
pub async fn check(app: &AppHandle) -> Result<Value, String> {
    let plan = resolve_desktop_update_plan(app).await?;
    serde_json::to_value(plan.info).map_err(|e| format!("序列化更新信息失败:{e}"))
}

/// 在解压目录中找新版可执行文件（优先同名；Windows 回退任意 .exe，Unix 回退名为 Nova 的文件）
fn find_exe(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut fallback = None;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let fname = p.file_name().map(|f| f.to_string_lossy().to_string());
            let Some(fname) = fname else { continue };
            if fname.eq_ignore_ascii_case(name) {
                return Some(p);
            }
            #[cfg(windows)]
            if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
                fallback.get_or_insert(p);
            }
            #[cfg(not(windows))]
            if fname.eq_ignore_ascii_case("Nova") || fname.eq_ignore_ascii_case("nova") {
                fallback.get_or_insert(p);
            }
        }
    }
    fallback
}

/// 把解压目录里 exe 之外的文件也拷到安装目录(尽力而为,失败忽略)
fn copy_extras(from: &Path, to: &Path, skip: &Path) {
    let mut stack = vec![from.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p == skip {
                continue;
            }
            let Ok(rel) = p.strip_prefix(from) else {
                continue;
            };
            let dest = to.join(rel);
            if p.is_dir() {
                let _ = std::fs::create_dir_all(&dest);
                stack.push(p);
            } else {
                let _ = std::fs::copy(&p, &dest);
            }
        }
    }
}

fn ensure_install_dir_writable(target: &Path) -> Result<(), String> {
    let dir = target.parent().ok_or("安装目录不可用")?;
    let probe = dir.join(format!(
        ".nova-update-write-test-{}.tmp",
        std::process::id()
    ));
    std::fs::write(&probe, b"ok")
        .map_err(|e| format!("安装目录无写入权限，请用管理员权限运行后再更新:{e}"))?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

fn arg_value(args: &[String], key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    let mut i = 0;
    while i < args.len() {
        if args[i] == key {
            return args.get(i + 1).cloned();
        }
        if let Some(value) = args[i].strip_prefix(&prefix) {
            return Some(value.to_string());
        }
        i += 1;
    }
    None
}

fn restore_old_exe(target: &Path, old: &Path) {
    remove_file_if_exists(target);
    let _ = std::fs::rename(old, target);
}

fn spawn_installed_app(target: &Path) -> Result<(), String> {
    let install_dir = target.parent().ok_or("target has no parent")?;
    let mut cmd = Command::new(target);
    // 更新 helper 继承当前进程的 NOVA_HEADLESS 与 Server 配置环境。重启时仍需显式带上
    // `server`，让新进程重新创建自己的 Xvfb，并继续以无头模式运行，而不是误启桌面端。
    if crate::server::is_headless() {
        cmd.arg("server");
    }
    cmd.current_dir(install_dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
        // 新实例先等 helper 退出，再清理 .old 并进入正常启动流程。
        cmd.env(RESTART_PARENT_PID, std::process::id().to_string());
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("启动版本失败:{e}"))
}

fn restart_after_failed_update(args: &[String]) -> Result<(), String> {
    let target = PathBuf::from(arg_value(args, "--target").ok_or("missing --target")?);
    if !target.exists() {
        let old = PathBuf::from(arg_value(args, "--old").ok_or("missing --old")?);
        if old.exists() {
            std::fs::rename(&old, &target).map_err(|e| format!("恢复旧版本失败:{e}"))?;
        }
    }
    spawn_installed_app(&target)
}

fn apply_update_from_helper_args(args: &[String]) -> Result<(), String> {
    let target = PathBuf::from(arg_value(args, "--target").ok_or("missing --target")?);
    let source = PathBuf::from(arg_value(args, "--source").ok_or("missing --source")?);
    let stage_dir = PathBuf::from(arg_value(args, "--stage-dir").ok_or("missing --stage-dir")?);
    let marker = PathBuf::from(arg_value(args, "--marker").ok_or("missing --marker")?);
    let old = PathBuf::from(arg_value(args, "--old").ok_or("missing --old")?);
    let error_log = PathBuf::from(arg_value(args, "--error-log").ok_or("missing --error-log")?);
    let install_dir = target.parent().ok_or("target has no parent")?.to_path_buf();
    let source_len = std::fs::metadata(&source)
        .map_err(|e| format!("读取新版文件失败:{e}"))?
        .len();

    if !target.exists() && old.exists() {
        std::fs::rename(&old, &target).map_err(|e| format!("恢复旧版本失败:{e}"))?;
    }
    remove_file_if_exists(&old);

    let started = std::time::Instant::now();
    loop {
        match std::fs::rename(&target, &old) {
            Ok(()) => break,
            Err(e) => {
                if started.elapsed() >= Duration::from_secs(120) {
                    return Err(format!("等待旧版本退出失败:{e}"));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }

    match std::fs::copy(&source, &target) {
        Ok(written) if written == source_len => {}
        Ok(written) => {
            restore_old_exe(&target, &old);
            return Err(format!("新版文件写入不完整:{written}/{source_len}"));
        }
        Err(e) => {
            restore_old_exe(&target, &old);
            return Err(format!("写入新版本失败:{e}"));
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&target) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = std::fs::set_permissions(&target, perms);
        }
    }

    let target_len = match std::fs::metadata(&target) {
        Ok(meta) => meta.len(),
        Err(e) => {
            restore_old_exe(&target, &old);
            return Err(format!("校验新版本失败:{e}"));
        }
    };
    if target_len != source_len {
        restore_old_exe(&target, &old);
        return Err(format!("新版文件校验失败:{target_len}/{source_len}"));
    }

    copy_extras(&stage_dir, &install_dir, &source);

    if let Err(e) = spawn_installed_app(&target) {
        restore_old_exe(&target, &old);
        return Err(e);
    }

    persist_installed_channel_from_marker(&marker);
    remove_file_if_exists(&marker);
    remove_file_if_exists(&error_log);
    let _ = std::fs::remove_dir_all(&stage_dir);
    Ok(())
}

/// 新版 exe 被旧版当作更新助手启动时，执行替换并退出，不进入 GUI。
pub fn maybe_run_apply_helper() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some(APPLY_UPDATE_ARG) {
        return false;
    }
    if let Err(e) = apply_update_from_helper_args(&args[2..]) {
        let mut detail = e;
        if let Err(restart_error) = restart_after_failed_update(&args[2..]) {
            detail.push_str(&format!("\n恢复启动旧版本也失败:{restart_error}"));
        }
        if let Some(path) = arg_value(&args[2..], "--error-log") {
            let _ = std::fs::write(path, detail);
        }
        std::process::exit(1);
    }
    true
}

fn spawn_update_helper(
    helper_exe: &Path,
    current_exe: &Path,
    extract_dir: &Path,
    marker_path: &Path,
    old_path: &Path,
    error_log: &Path,
) -> Result<(), String> {
    remove_file_if_exists(error_log);
    let mut cmd = Command::new(helper_exe);
    cmd.arg(APPLY_UPDATE_ARG)
        .arg("--target")
        .arg(current_exe)
        .arg("--source")
        .arg(helper_exe)
        .arg("--stage-dir")
        .arg(extract_dir)
        .arg("--marker")
        .arg(marker_path)
        .arg("--old")
        .arg(old_path)
        .arg("--error-log")
        .arg(error_log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("启动更新助手失败:{e}"))
}

fn ensure_executable_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[allow(clippy::too_many_arguments)]
async fn stream_download_to_file<F>(
    url: &str,
    dest_path: &Path,
    expected_size: Option<u64>,
    version: &str,
    is_delta: bool,
    message: Option<&str>,
    user_agent: Option<&str>,
    emit: &mut F,
) -> Result<(u64, Option<u64>), String>
where
    F: FnMut(UpdateProgress),
{
    // 下载走系统代理；有代理时 GitHub 可能对代理出口返回 403，此时绕开代理重试。
    let (mut resp, _) = send_update_get(url, "application/octet-stream", user_agent, None)
        .await
        .map_err(|e| format!("下载失败:{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载失败:HTTP {}", resp.status()));
    }
    let total = resp
        .content_length()
        .or(expected_size)
        .filter(|&size| size > 0);
    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建临时目录失败:{e}"))?;
        }
    }
    let file =
        std::fs::File::create(dest_path).map_err(|e| format!("创建临时文件失败:{e}"))?;
    let mut writer = std::io::BufWriter::new(file);
    let mut downloaded = 0u64;
    let mut last = std::time::Instant::now();
    emit(UpdateProgress {
        phase: "downloading".into(),
        downloaded: 0,
        total,
        version: version.to_string(),
        message: message.map(str::to_string),
        is_delta: Some(is_delta),
    });

    let stream_result: Result<(), String> = async {
        while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载中断:{e}"))? {
            writer
                .write_all(&chunk)
                .map_err(|e| format!("写入失败:{e}"))?;
            downloaded += chunk.len() as u64;
            if last.elapsed().as_millis() >= 80 {
                emit(UpdateProgress {
                    phase: "downloading".into(),
                    downloaded,
                    total,
                    version: version.to_string(),
                    message: message.map(str::to_string),
                    is_delta: Some(is_delta),
                });
                last = std::time::Instant::now();
            }
        }
        writer.flush().map_err(|e| format!("刷新写入失败:{e}"))?;
        Ok(())
    }
    .await;
    drop(writer);

    if let Err(err) = stream_result {
        remove_file_if_exists(dest_path);
        return Err(err);
    }

    let final_total = total.map(|t| t.max(downloaded));
    emit(UpdateProgress {
        phase: "downloading".into(),
        downloaded,
        total: final_total,
        version: version.to_string(),
        message: message.map(str::to_string),
        is_delta: Some(is_delta),
    });
    Ok((downloaded, final_total))
}

#[allow(clippy::too_many_arguments)]
async fn try_stage_delta<F>(
    current_exe: &Path,
    delta: &ResolvedDeltaPlan,
    tmp_patch: &Path,
    extract_dir: &Path,
    staged_exe_name: &str,
    version: &str,
    user_agent: Option<&str>,
    emit: &mut F,
) -> Result<StageOutcome, String>
where
    F: FnMut(UpdateProgress),
{
    let (downloaded, total) = stream_download_to_file(
        &delta.download_url,
        tmp_patch,
        Some(delta.meta.size),
        version,
        true,
        None,
        user_agent,
        emit,
    )
    .await?;

    let _ = std::fs::remove_dir_all(extract_dir);
    std::fs::create_dir_all(extract_dir).map_err(|e| format!("创建暂存目录失败:{e}"))?;
    let staged_exe_path = extract_dir.join(staged_exe_name);

    emit(UpdateProgress {
        phase: "patching".into(),
        downloaded,
        total,
        version: version.to_string(),
        message: None,
        is_delta: Some(true),
    });
    {
        let old_path = current_exe.to_path_buf();
        let patch_path = tmp_patch.to_path_buf();
        let out_path = staged_exe_path.clone();
        let expected_patch_sha = delta.meta.sha256.clone();
        let expected_to_sha = delta.meta.to_sha256.clone();
        let expected_to_size = delta.meta.to_size;
        tokio::task::spawn_blocking(move || {
            nova_delta::apply_patch(
                &old_path,
                &patch_path,
                &out_path,
                Some(&expected_patch_sha),
                Some(&expected_to_sha),
                Some(expected_to_size),
            )
            .map_err(|e| format!("应用增量补丁失败:{e}"))
        })
        .await
        .map_err(|e| format!("增量补丁任务异常:{e}"))??;
    }

    emit(UpdateProgress {
        phase: "verifying".into(),
        downloaded,
        total,
        version: version.to_string(),
        message: None,
        is_delta: Some(true),
    });
    {
        let verify_path = staged_exe_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            validate_staged_exe(&verify_path)?;
            ensure_executable_permissions(&verify_path);
            Ok(())
        })
        .await
        .map_err(|e| format!("校验增量产物任务异常:{e}"))??;
    }

    remove_file_if_exists(tmp_patch);
    Ok(StageOutcome {
        staged_exe: staged_exe_path,
        used_delta: true,
        downloaded,
        total,
        fallback_reason: None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn stage_full_zip<F>(
    full: &ResolvedFullPlan,
    tmp_zip: &Path,
    extract_dir: &Path,
    staged_exe_name: &str,
    version: &str,
    fallback_reason: Option<String>,
    fallback_message: Option<&str>,
    user_agent: Option<&str>,
    emit: &mut F,
) -> Result<StageOutcome, String>
where
    F: FnMut(UpdateProgress),
{
    let (downloaded, total) = stream_download_to_file(
        &full.download_url,
        tmp_zip,
        full.size,
        version,
        false,
        fallback_message,
        user_agent,
        emit,
    )
    .await?;

    if let Some(meta) = full.manifest_meta.clone() {
        emit(UpdateProgress {
            phase: "verifying".into(),
            downloaded,
            total,
            version: version.to_string(),
            message: None,
            is_delta: Some(false),
        });
        let zip_path = tmp_zip.to_path_buf();
        let verify_zip = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let actual_sha = nova_delta::sha256_file(&zip_path)
                .map_err(|e| format!("计算更新包 SHA-256 失败:{e}"))?;
            if !nova_delta::hashes_equal(&actual_sha, &meta.sha256) {
                return Err(format!(
                    "完整更新包 SHA-256 校验失败：期望 {}，实际 {}",
                    meta.sha256, actual_sha
                ));
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("校验更新包任务异常:{e}"))?;
        if let Err(err) = verify_zip {
            remove_file_if_exists(tmp_zip);
            return Err(err);
        }
    }

    emit(UpdateProgress {
        phase: "extracting".into(),
        downloaded,
        total,
        version: version.to_string(),
        message: None,
        is_delta: Some(false),
    });
    let _ = std::fs::remove_dir_all(extract_dir);
    if let Err(err) = std::fs::create_dir_all(extract_dir) {
        remove_file_if_exists(tmp_zip);
        return Err(err.to_string());
    }
    let extract_result = {
        let zip_path = tmp_zip.to_path_buf();
        let dir = extract_dir.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let f = std::fs::File::open(&zip_path).map_err(|e| e.to_string())?;
            let mut archive = zip::ZipArchive::new(f).map_err(|e| format!("zip 损坏:{e}"))?;
            archive.extract(&dir).map_err(|e| format!("解压失败:{e}"))
        })
        .await
        .map_err(|e| format!("解压任务异常:{e}"))?
    };
    remove_file_if_exists(tmp_zip);
    if let Err(err) = extract_result {
        let _ = std::fs::remove_dir_all(extract_dir);
        return Err(err);
    }

    emit(UpdateProgress {
        phase: "verifying".into(),
        downloaded,
        total,
        version: version.to_string(),
        message: None,
        is_delta: Some(false),
    });
    let Some(staged_exe) = find_exe(extract_dir, staged_exe_name) else {
        let _ = std::fs::remove_dir_all(extract_dir);
        return Err("安装包里没有可执行文件，更新中止".into());
    };
    let verify_exe_result = {
        let verify_exe = staged_exe.clone();
        let full_meta = full.manifest_meta.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            if let Some(meta) = full_meta {
                if meta.exe_size > 0 {
                    let actual_size = std::fs::metadata(&verify_exe)
                        .map_err(|e| format!("读取新版可执行文件大小失败:{e}"))?
                        .len();
                    if actual_size != meta.exe_size {
                        return Err(format!(
                            "新版可执行文件大小不匹配：期望 {} 字节，实际 {} 字节",
                            meta.exe_size, actual_size
                        ));
                    }
                }
                let actual_exe_sha = nova_delta::sha256_file(&verify_exe)
                    .map_err(|e| format!("计算新版可执行文件 SHA-256 失败:{e}"))?;
                if !nova_delta::hashes_equal(&actual_exe_sha, &meta.exe_sha256) {
                    return Err(format!(
                        "新版可执行文件 SHA-256 校验失败：期望 {}，实际 {}",
                        meta.exe_sha256, actual_exe_sha
                    ));
                }
            }
            validate_staged_exe(&verify_exe).map_err(|e| format!("{e}，更新中止"))?;
            ensure_executable_permissions(&verify_exe);
            Ok(())
        })
        .await
        .map_err(|e| format!("校验新版文件任务异常:{e}"))?
    };
    if let Err(err) = verify_exe_result {
        let _ = std::fs::remove_dir_all(extract_dir);
        return Err(err);
    }

    Ok(StageOutcome {
        staged_exe,
        used_delta: false,
        downloaded,
        total,
        fallback_reason,
    })
}

#[allow(clippy::too_many_arguments)]
async fn stage_update_plan<F>(
    plan: &UpdatePlan,
    current_exe: Option<&Path>,
    tmp_dir: &Path,
    extract_dir: &Path,
    file_prefix: &str,
    staged_exe_name: &str,
    user_agent: Option<&str>,
    mut emit: F,
) -> Result<StageOutcome, String>
where
    F: FnMut(UpdateProgress),
{
    let latest = plan
        .info
        .latest
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少目标版本号".to_string())?;
    let full = plan
        .full
        .as_ref()
        .ok_or_else(|| "缺少完整安装包下载地址".to_string())?;

    let tmp_patch = tmp_dir.join(format!("{file_prefix}-update-{latest}.patch"));
    let tmp_zip = tmp_dir.join(format!("{file_prefix}-update-{latest}.zip"));

    if let (Some(delta), Some(exe_path)) = (&plan.delta, current_exe) {
        match try_stage_delta(
            exe_path,
            delta,
            &tmp_patch,
            extract_dir,
            staged_exe_name,
            latest,
            user_agent,
            &mut emit,
        )
        .await
        {
            Ok(outcome) => return Ok(outcome),
            Err(delta_err) => {
                remove_file_if_exists(&tmp_patch);
                let _ = std::fs::remove_dir_all(extract_dir);
                eprintln!("[updater] 增量更新失败（{delta_err}），已自动回退到完整包下载");
                emit(UpdateProgress {
                    phase: "downloading".into(),
                    downloaded: 0,
                    total: full.size,
                    version: latest.to_string(),
                    message: Some(FALLBACK_PROGRESS_MESSAGE.into()),
                    is_delta: Some(false),
                });
                return stage_full_zip(
                    full,
                    &tmp_zip,
                    extract_dir,
                    staged_exe_name,
                    latest,
                    Some(delta_err),
                    Some(FALLBACK_PROGRESS_MESSAGE),
                    user_agent,
                    &mut emit,
                )
                .await;
            }
        }
    }

    stage_full_zip(
        full,
        &tmp_zip,
        extract_dir,
        staged_exe_name,
        latest,
        None,
        None,
        user_agent,
        &mut emit,
    )
    .await
}

/// 静默下载并暂存最新版本到暂存目录（优先增量补丁，失败自动回退完整包；不替换、不重启）。
/// 已暂存过同版本则直接返回，避免重复下载。
pub async fn download_and_stage(app: AppHandle) -> Result<Value, String> {
    let _operation = UPDATE_OPERATION_LOCK.lock().await;
    let plan = resolve_desktop_update_plan(&app).await?;
    if !plan.info.has_update {
        return Ok(json!({ "ready": false, "hasUpdate": false }));
    }
    let latest = plan
        .info
        .latest
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少目标版本号".to_string())?;
    let selected_channel = plan.info.channel.clone();

    // 已暂存好同通道同版本：跳过下载，直接就绪。
    if plan.info.staged {
        return Ok(json!({ "ready": true, "version": latest }));
    }
    if let Some(marker) = valid_staged(&app) {
        if marker.version == latest && marker.channel == selected_channel {
            return Ok(json!({ "ready": true, "version": latest }));
        }
    }

    let channel = update_channel();
    let extract_dir = std::env::temp_dir()
        .join(format!("{channel}-update-staged"))
        .join(&latest);
    let current_exe = std::env::current_exe().ok();
    let staged_exe_name = current_exe
        .as_deref()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(current_exe_name);
    let user_agent = format!("Nova/{}", plan.info.current);

    let stage_result = stage_update_plan(
        &plan,
        current_exe.as_deref(),
        &std::env::temp_dir(),
        &extract_dir,
        channel,
        &staged_exe_name,
        Some(&user_agent),
        |progress| {
            let _ = app.emit(EV_PROGRESS, progress);
        },
    )
    .await;

    let outcome = match stage_result {
        Ok(outcome) => outcome,
        Err(err) => {
            let _ = app.emit(
                EV_PROGRESS,
                UpdateProgress {
                    phase: "error".into(),
                    downloaded: 0,
                    total: None,
                    version: latest,
                    message: Some(err.clone()),
                    is_delta: Some(false),
                },
            );
            return Err(err);
        }
    };

    write_marker(
        &app,
        &StagedMarker {
            version: latest.clone(),
            channel: selected_channel,
            dir: extract_dir.to_string_lossy().to_string(),
        },
    );
    let ready_total = outcome
        .total
        .map(|t| t.max(outcome.downloaded))
        .or_else(|| Some(outcome.downloaded.max(1)));
    let _ = app.emit(
        EV_PROGRESS,
        UpdateProgress {
            phase: "ready".into(),
            downloaded: outcome.downloaded,
            total: ready_total,
            version: latest.clone(),
            message: None,
            is_delta: Some(outcome.used_delta),
        },
    );
    Ok(json!({
        "ready": true,
        "version": latest,
        "isDelta": outcome.used_delta,
    }))
}

#[cfg(unix)]
fn install_headless_in_place(
    current_exe: &Path,
    new_exe: &Path,
    extract_dir: &Path,
    marker_file: &Path,
    error_log: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let exe_name = current_exe
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .ok_or("当前可执行文件名不可用")?;
    let old = current_exe.with_file_name(format!("{exe_name}.old"));
    let source_len = std::fs::metadata(new_exe)
        .map_err(|error| format!("读取新版文件失败:{error}"))?
        .len();

    remove_file_if_exists(&old);
    std::fs::rename(current_exe, &old).map_err(|error| format!("备份当前版本失败:{error}"))?;
    let install_result = (|| -> Result<(), String> {
        let written = std::fs::copy(new_exe, current_exe)
            .map_err(|error| format!("写入新版本失败:{error}"))?;
        if written != source_len {
            return Err(format!("新版文件写入不完整:{written}/{source_len}"));
        }
        let mut permissions = std::fs::metadata(current_exe)
            .map_err(|error| format!("读取新版权限失败:{error}"))?
            .permissions();
        permissions.set_mode(permissions.mode() | 0o755);
        std::fs::set_permissions(current_exe, permissions)
            .map_err(|error| format!("设置新版执行权限失败:{error}"))?;
        copy_extras(
            extract_dir,
            current_exe.parent().ok_or("安装目录不可用")?,
            new_exe,
        );
        Ok(())
    })();
    if let Err(error) = install_result {
        restore_old_exe(current_exe, &old);
        return Err(error);
    }

    persist_installed_channel_from_marker(marker_file);
    remove_file_if_exists(marker_file);
    remove_file_if_exists(error_log);
    let _ = std::fs::remove_dir_all(extract_dir);
    Ok(())
}

/// 应用已暂存的更新：替换 exe 并重启。
pub async fn apply_staged(app: AppHandle, open_bot_ids: Option<Vec<String>>) -> Result<(), String> {
    let _operation = UPDATE_OPERATION_LOCK.lock().await;
    let marker = valid_staged(&app).ok_or("没有已下载好的更新")?;
    if let Some(latest) = latest_discovered_version() {
        if !staged_is_latest_discovered(&marker.version, Some(&latest)) {
            return Err(format!(
                "已发现更新版本 {latest}，将跳过已下载的中间版本 {}，请等待最新版下载完成",
                marker.version
            ));
        }
    }
    let extract_dir = PathBuf::from(&marker.dir);
    let marker_file = marker_path(&app).ok_or("更新标记路径不可用")?;
    let error_log = crate::nova_data_dir(&app).join("update-error.log");

    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_name = current_exe
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(current_exe_name);
    let new_exe = find_exe(&extract_dir, &exe_name).ok_or("暂存目录里没有可执行文件")?;
    validate_staged_exe(&new_exe)?;
    ensure_install_dir_writable(&current_exe)?;

    let _ = app.emit(
        EV_PROGRESS,
        UpdateProgress {
            phase: "applying".into(),
            downloaded: 1,
            total: Some(1),
            version: marker.version.clone(),
            message: None,
            is_delta: None,
        },
    );

    // 起新实例前，先杀掉本进程拉起的所有后端进程树（ACP agents/Codex 及其 node/shell 后代）。
    // 否则静默/手动升级重启后，旧后端及其 spawn 的 shell 会变孤儿残留——多次自动升级会越堆越多，
    // 塞满 shell 通道。虽然随后的 app.exit(0) 也会触发 Exit 清理，但那时新实例已启动、时序靠后，
    // 这里提前同步清干净更稳妥。
    if let Some(state) = app.try_state::<crate::AppState>() {
        crate::shutdown_agent_processes(&state).await;
        // 会话持久化已改为后台节流、每会话独立落盘：新实例马上要读取会话目录，
        // 这里先把可能还没 flush 的脏数据同步写盘，避免升级丢最近几百毫秒的记录
        state.store.lock().unwrap().save_now();
    }

    // Linux/Unix 无头服务可在进程仍运行时替换磁盘上的自身文件。先完成安装再退出，避免
    // systemd 在 helper 尚未替换完时清理同一 cgroup。systemd 环境用非零码兼容
    // Restart=on-failure/always；直接从终端启动时则自行拉起新的 `Nova server`。
    #[cfg(unix)]
    if crate::server::is_headless() {
        install_headless_in_place(
            &current_exe,
            &new_exe,
            &extract_dir,
            &marker_file,
            &error_log,
        )?;
        let managed_by_systemd = std::env::var_os("INVOCATION_ID").is_some();
        if !managed_by_systemd {
            spawn_installed_app(&current_exe)?;
        }
        let _ = app.emit(
            EV_PROGRESS,
            UpdateProgress {
                phase: "restarting".into(),
                downloaded: 1,
                total: Some(1),
                version: marker.version.clone(),
                message: None,
                is_delta: None,
            },
        );
        let code = if managed_by_systemd { 75 } else { 0 };
        app.exit(code);
        std::process::exit(code);
    }

    // 桌面端（以及非 Unix 平台）让暂存目录里的新版先进入 helper 模式。旧进程退出并
    // 释放文件锁后，helper 再完成替换、校验和正式重启。
    let old = current_exe.with_file_name(format!("{exe_name}.old"));
    spawn_update_helper(
        &new_exe,
        &current_exe,
        &extract_dir,
        &marker_file,
        &old,
        &error_log,
    )?;

    // helper 已成功启动，再记录会话、已打开的本机 Bot 和窗口状态。前置校验失败时不留下假的升级恢复标记。
    let active = app
        .try_state::<crate::AppState>()
        .map(|state| state.active_thread.lock().unwrap().clone())
        .unwrap_or(None);
    write_restore_state(&app, active.as_deref(), open_bot_ids);

    let _ = app.emit(
        EV_PROGRESS,
        UpdateProgress {
            phase: "restarting".into(),
            downloaded: 1,
            total: Some(1),
            version: marker.version.clone(),
            message: None,
            is_delta: None,
        },
    );
    app.exit(0);
    std::process::exit(0);
}

/// 启动时清理上次更新留下的旧版本文件
pub fn cleanup_old() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".old") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        asset_name_for, github_api_latest_for, github_repo, normalize_restore_bot_ids,
        release_from_tag, release_from_tag_with_base, release_from_tag_with_base_for,
        release_tag_from_feed_for, release_tags_from_feed_for, release_version,
        select_release_for_platform, should_retry_update_without_proxy,
        staged_is_latest_discovered, take_restore_field_at, write_restore_at, RestoreMarker,
        WindowState,
    };
    use reqwest::StatusCode;

    #[test]
    fn release_feed_selects_the_requested_channel() {
        let feed = r#"
            <entry><id>tag:github.com,2008:Repository/1/dev-v1.2.5</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/v1.2.3</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/pre-v1.2.4</id></entry>
        "#;
        // Windows (legacy feed test): main channel tags only.
        assert_eq!(
            release_tag_from_feed_for(feed, "release", "").as_deref(),
            Some("v1.2.3")
        );
        assert_eq!(
            release_tag_from_feed_for(feed, "develop", "").as_deref(),
            Some("dev-v1.2.5")
        );
        assert!(release_tag_from_feed_for("", "develop", "").is_none());

        // Linux/macOS: platform tags win; legacy unified tags remain compatible.
        let platform_feed = r#"
            <entry><id>tag:github.com,2008:Repository/1/v1.2.10</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/linux-v1.2.5</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/linux-v1.2.10</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/macos-v1.3.0</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/linux-dev-v1.4.0</id></entry>
        "#;
        // 同版本平台专属 tag 优先于旧统一 tag；更高版本的平台 tag 胜出。
        assert_eq!(
            release_tag_from_feed_for(platform_feed, "release", "linux-").as_deref(),
            Some("linux-v1.2.10")
        );
        assert_eq!(
            release_tag_from_feed_for(platform_feed, "release", "macos-").as_deref(),
            Some("macos-v1.3.0")
        );
        assert_eq!(
            release_tag_from_feed_for(platform_feed, "develop", "linux-").as_deref(),
            Some("linux-dev-v1.4.0")
        );
        let legacy_only = r#"
            <entry><id>tag:github.com,2008:Repository/1/v1.1.0</id></entry>
        "#;
        assert_eq!(
            release_tag_from_feed_for(legacy_only, "release", "linux-").as_deref(),
            Some("v1.1.0")
        );
        // Atom fallback 遍历顺序：数值版本降序，同版本平台专属 tag 在前，旧统一 tag 在后。
        let both = r#"
            <entry><id>tag:github.com,2008:Repository/1/v1.2.4</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/macos-v1.2.4</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/v1.2.6</id></entry>
            <entry><id>tag:github.com,2008:Repository/1/linux-v1.2.5</id></entry>
        "#;
        assert_eq!(
            release_tags_from_feed_for(both, "release", "macos-"),
            vec!["v1.2.6", "macos-v1.2.4", "v1.2.4"]
        );
    }

    #[test]
    fn update_channels_select_releases_and_resolve_assets() {
        let releases = serde_json::json!([
            {"tag_name": "dev-v1.2.6", "prerelease": true, "draft": true},
            {"tag_name": "dev-v1.2.6", "prerelease": false},
            {"tag_name": "pre-v1.2.4", "prerelease": true},
            {"tag_name": "v1.2.3", "prerelease": false,
             "assets": [
                 {"name": "nova-1.2.3.zip", "url": "https://example/nova-1.2.3.zip"},
                 {"name": "nova-linux-x86_64-1.2.3.zip", "url": "https://example/nova-linux-x86_64-1.2.3.zip"}]},
            {"tag_name": "dev-v1.2.5", "prerelease": true,
             "assets": [
                 {"name": "nova-1.2.5.zip", "url": "https://example/nova-1.2.5.zip"},
                 {"name": "nova-macos-aarch64-1.2.5.zip", "url": "https://example/nova-macos-aarch64-1.2.5.zip"}]},
            {"tag_name": "dev-v1.2.4", "prerelease": true}
        ]);
        for (channel, tag, version, platform, asset_prefix, api_suffix) in [
            ("release", "v1.2.3", "1.2.3", "", "nova", "/releases/latest"),
            ("develop", "dev-v1.2.5", "1.2.5", "", "nova", "/releases?per_page=100"),
            ("release", "v1.2.3", "1.2.3", "linux-", "nova-linux-x86_64", "/releases?per_page=100"),
            ("develop", "dev-v1.2.5", "1.2.5", "macos-", "nova-macos-aarch64", "/releases?per_page=100"),
        ] {
            let release = select_release_for_platform(releases.clone(), channel, platform, asset_prefix).unwrap();
            assert_eq!(release["tag_name"], tag);
            assert_eq!(release_version(&release), version);
            assert!(github_api_latest_for(channel, platform).ends_with(api_suffix));
            let fallback = release_from_tag_with_base_for(
                "https://github.com", github_repo(), tag, channel, platform, asset_prefix,
            ).unwrap();
            let asset = format!("{asset_prefix}-{version}.zip");
            assert_eq!(fallback["assets"][0]["name"], asset);
            assert_eq!(fallback["prerelease"], channel != "release");
            assert!(fallback["assets"][0]["browser_download_url"]
                .as_str()
                .unwrap()
                .ends_with(&format!("/{tag}/{asset}")));
        }
        assert!(select_release_for_platform(serde_json::json!([]), "develop", "", "nova").is_none());
        assert!(select_release_for_platform(serde_json::json!([releases[2]]), "develop", "", "nova").is_none());
        assert!(select_release_for_platform(serde_json::json!([releases[1]]), "develop", "", "nova").is_none());
        // 主 Release 的 Windows 资产不能被 Linux 客户端误选，平台 Release 也不能被 Windows 选中。
        let win_only = serde_json::json!([{"tag_name": "v1.2.3", "prerelease": false,
            "assets": [{"name": "nova-1.2.3.zip", "url": "https://example/nova-1.2.3.zip"}]}]);
        assert!(select_release_for_platform(
            win_only, "release", "linux-", "nova-linux-x86_64"
        ).is_none());
        let linux_only = serde_json::json!([{"tag_name": "linux-v1.2.3", "prerelease": false,
            "assets": [{"name": "nova-linux-x86_64-1.2.3.zip", "url": "https://example/linux.zip"}]}]);
        assert!(select_release_for_platform(
            linux_only, "release", "", "nova"
        ).is_none());
        assert!(select_release_for_platform(
            serde_json::json!([{"tag_name": "v1.2.3", "prerelease": false,
                "assets": [{"name": "nova-macos-aarch64-1.2.3.zip", "url": "https://example/mac.zip"}]}]),
            "release", "macos-", "nova-macos-aarch64"
        ).is_some());
    }

    #[test]
    fn platform_releases_pick_highest_available_version_and_prefer_dedicated_tag() {
        let list = serde_json::json!([
            {"tag_name": "v1.2.7", "prerelease": false, "draft": false,
             "assets": [{"name": "nova-1.2.7.zip", "url": "https://example/nova-1.2.7.zip"}]},
            {"tag_name": "macos-v1.2.6", "prerelease": false, "draft": false,
             "assets": [{"name": "nova-macos-aarch64-1.2.6.zip", "url": "https://example/macos-v1.2.6.zip"}]},
            {"tag_name": "v1.2.6", "prerelease": false, "draft": false,
             "assets": [{"name": "nova-macos-x86_64-1.2.6.zip", "url": "https://example/v1.2.6.zip"}]},
            {"tag_name": "macos-v1.2.5", "prerelease": false, "draft": false,
             "assets": [
                 {"name": "nova-macos-aarch64-1.2.5.zip", "url": "https://example/a.zip"},
                 {"name": "nova-macos-x86_64-1.2.5.zip", "url": "https://example/b.zip"}]},
            // Same version dedicated wins over legacy unified tag.
            {"tag_name": "v1.2.4", "prerelease": false, "draft": false,
             "assets": [{"name": "nova-macos-aarch64-1.2.4.zip", "url": "https://example/v1.2.4.zip"}]},
            {"tag_name": "macos-v1.2.4", "prerelease": false, "draft": false,
             "assets": [{"name": "nova-macos-aarch64-1.2.4.zip", "url": "https://example/macos-v1.2.4.zip"}]},
            // Draft platform release is ignored.
            {"tag_name": "macos-v9.9.9", "prerelease": false, "draft": true,
             "assets": [{"name": "nova-macos-aarch64-9.9.9.zip", "url": "https://example/draft.zip"}]},
            // Wrong channel is ignored.
            {"tag_name": "macos-dev-v9.9.8", "prerelease": true, "draft": false,
             "assets": [{"name": "nova-macos-aarch64-9.9.8.zip", "url": "https://example/wrong-channel.zip"}]},
            // Wrong platform prefix is ignored for arm64.
            {"tag_name": "linux-v9.9.7", "prerelease": false, "draft": false,
             "assets": [{"name": "nova-macos-aarch64-9.9.7.zip", "url": "https://example/wrong-platform.zip"}]}
        ]);
        let pick = |platform: &str, prefix: &str| {
            select_release_for_platform(list.clone(), "release", platform, prefix).unwrap()
        };
        assert_eq!(pick("", "nova")["tag_name"], "v1.2.7");
        assert_eq!(pick("macos-", "nova-macos-aarch64")["tag_name"], "macos-v1.2.6");
        let legacy = pick("macos-", "nova-macos-x86_64");
        assert_eq!(legacy["tag_name"], "v1.2.6");
        assert_eq!(release_version(&legacy), "1.2.6");
        let arm_124 = serde_json::json!([list[4].clone(), list[5].clone()]);
        assert_eq!(
            select_release_for_platform(arm_124, "release", "macos-", "nova-macos-aarch64").unwrap()["tag_name"],
            "macos-v1.2.4"
        );
        // Only lower/equal versions available: caller-side comparison decides whether to upgrade.
        let only_old = serde_json::json!([{"tag_name": "macos-v1.2.5", "prerelease": false,
            "assets": [{"name": "nova-macos-aarch64-1.2.5.zip", "url": "https://example/old.zip"}]}]);
        assert_eq!(
            select_release_for_platform(only_old, "release", "macos-", "nova-macos-aarch64").unwrap()["tag_name"],
            "macos-v1.2.5"
        );
    }

    #[test]
    fn release_from_tag_rejects_wrong_platform_and_channel_tags() {
        let linux = release_from_tag_with_base_for(
            "https://github.com", github_repo(), "linux-v1.2.3", "release", "linux-", "nova-linux-x86_64",
        ).unwrap();
        assert_eq!(linux["assets"][0]["name"], "nova-linux-x86_64-1.2.3.zip");
        assert!(linux["assets"][0]["browser_download_url"]
            .as_str().unwrap().ends_with("/linux-v1.2.3/nova-linux-x86_64-1.2.3.zip"));
        // 主 Release 的 tag 仍可被 Linux 用作旧统一发布兼容，但文件名必须是本平台 ZIP。
        let legacy = release_from_tag_with_base_for(
            "https://github.com", github_repo(), "v1.2.3", "release", "macos-", "nova-macos-aarch64",
        ).unwrap();
        assert_eq!(legacy["assets"][0]["name"], "nova-macos-aarch64-1.2.3.zip");
        assert!(legacy["assets"][0]["browser_download_url"]
            .as_str().unwrap().ends_with("/v1.2.3/nova-macos-aarch64-1.2.3.zip"));
        // 跨平台 tag 与跨渠道 tag 均拒绝。
        assert!(release_from_tag_with_base_for(
            "https://github.com", github_repo(), "linux-v1.2.3", "release", "macos-", "nova-macos-aarch64",
        ).is_none());
        assert!(release_from_tag_with_base_for(
            "https://github.com", github_repo(), "linux-v1.2.3", "develop", "linux-", "nova-linux-x86_64",
        ).is_none());
        assert!(release_from_tag_with_base_for(
            "https://github.com", github_repo(), "linux-v1.2.3", "release", "", "nova",
        ).is_none());
    }

    #[test]
    fn downloaded_intermediate_version_is_ignored_after_latest_is_discovered() {
        assert!(staged_is_latest_discovered("1.2.0", None));
        assert!(staged_is_latest_discovered("1.3.0", Some("1.3.0")));
        assert!(!staged_is_latest_discovered("1.2.0", Some("1.3.0")));
    }

    #[test]
    fn update_check_retries_only_proxy_forbidden_response_without_proxy() {
        assert!(should_retry_update_without_proxy(
            StatusCode::FORBIDDEN,
            true
        ));
        assert!(!should_retry_update_without_proxy(
            StatusCode::FORBIDDEN,
            false
        ));
        assert!(!should_retry_update_without_proxy(
            StatusCode::BAD_GATEWAY,
            true
        ));
    }

    use super::{
        fetch_manifest_cached, is_safe_asset_name, plan_update_for_release,
        resolve_release_asset, stage_update_plan, update_channel,
        validate_staged_exe, LocalExeHashCache, ManifestCache, UpdateInfo, UpdateProgress,
        FALLBACK_PROGRESS_MESSAGE,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::io::Write as _;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct MockHttpServer {
        base_url: String,
        requests: Arc<Mutex<Vec<(String, Option<String>)>>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl MockHttpServer {
        async fn start(routes: HashMap<String, (u16, Vec<u8>)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let routes = Arc::new(routes);
            let requests = Arc::new(Mutex::new(Vec::new()));
            let requests_clone = Arc::clone(&requests);
            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let routes = Arc::clone(&routes);
                    let requests = Arc::clone(&requests_clone);
                    tokio::spawn(async move {
                        let mut buf = Vec::with_capacity(1024);
                        let mut tmp = [0u8; 1024];
                        loop {
                            match socket.read(&mut tmp).await {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&tmp[..n]);
                                    if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16384
                                    {
                                        break;
                                    }
                                }
                                Err(_) => return,
                            }
                        }
                        let req_text = String::from_utf8_lossy(&buf);
                        let mut lines = req_text.split("\r\n");
                        let request_line = lines.next().unwrap_or_default();
                        let path = request_line
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .to_string();
                        let accept = lines.find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("accept")
                                .then(|| v.trim().to_string())
                        });
                        requests.lock().unwrap().push((path.clone(), accept));

                        let (status, body) = routes
                            .get(&path)
                            .cloned()
                            .unwrap_or_else(|| (404, b"not found".to_vec()));
                        let reason = match status {
                            200 => "OK",
                            404 => "Not Found",
                            500 => "Internal Server Error",
                            _ => "Status",
                        };
                        let header = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = socket.write_all(header.as_bytes()).await;
                        let _ = socket.write_all(&body).await;
                        let _ = socket.shutdown().await;
                    });
                }
            });
            Self {
                base_url: format!("http://{addr}"),
                requests,
                handle,
            }
        }

        fn recorded_paths(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|(path, _)| path.clone())
                .collect()
        }

        fn recorded_requests(&self) -> Vec<(String, Option<String>)> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for MockHttpServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    fn test_exe_name() -> &'static str {
        #[cfg(windows)]
        {
            "Nova.exe"
        }
        #[cfg(not(windows))]
        {
            "Nova"
        }
    }

    fn make_valid_test_exe(payload: &[u8]) -> Vec<u8> {
        #[cfg(windows)]
        {
            let pe_offset = 0x80usize;
            let opt_size = 0x70usize;
            let raw_ptr = 0x200usize;
            let raw_size = payload.len().max(64);
            let mut bytes = vec![0u8; raw_ptr + raw_size];
            bytes[0..2].copy_from_slice(b"MZ");
            bytes[0x3c..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());
            bytes[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
            let machine = super::expected_pe_machine().unwrap_or(0x8664);
            bytes[pe_offset + 4..pe_offset + 6].copy_from_slice(&machine.to_le_bytes());
            bytes[pe_offset + 6..pe_offset + 8].copy_from_slice(&1u16.to_le_bytes());
            bytes[pe_offset + 20..pe_offset + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());
            let opt_start = pe_offset + 24;
            bytes[opt_start..opt_start + 2].copy_from_slice(&0x020bu16.to_le_bytes());
            let sec_start = opt_start + opt_size;
            bytes[sec_start..sec_start + 5].copy_from_slice(b".text");
            bytes[sec_start + 16..sec_start + 20]
                .copy_from_slice(&(payload.len() as u32).to_le_bytes());
            bytes[sec_start + 20..sec_start + 24]
                .copy_from_slice(&(raw_ptr as u32).to_le_bytes());
            bytes[raw_ptr..raw_ptr + payload.len()].copy_from_slice(payload);
            bytes
        }
        #[cfg(target_os = "macos")]
        {
            let mut bytes = vec![0u8; 64 + payload.len()];
            bytes[0..4].copy_from_slice(&0xfeed_facfu32.to_ne_bytes());
            let cputype = super::expected_mach_o_cputype().unwrap_or(0x0100_000c);
            bytes[4..8].copy_from_slice(&cputype.to_le_bytes());
            bytes[64..64 + payload.len()].copy_from_slice(payload);
            bytes
        }
        #[cfg(target_os = "linux")]
        {
            let mut bytes = vec![0u8; 64 + payload.len()];
            bytes[0..4].copy_from_slice(b"\x7fELF");
            bytes[4] = 2;
            bytes[5] = 1;
            #[cfg(target_arch = "aarch64")]
            let machine: u16 = 183;
            #[cfg(not(target_arch = "aarch64"))]
            let machine: u16 = 62;
            bytes[18..20].copy_from_slice(&machine.to_le_bytes());
            bytes[64..64 + payload.len()].copy_from_slice(payload);
            bytes
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
        {
            let mut bytes = b"NOVA_TEST_BIN".to_vec();
            bytes.extend_from_slice(payload);
            bytes
        }
    }

    fn make_synthetic_payload(size: usize, seed: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(size);
        let mut state = seed;
        for i in 0..size {
            if (i % 512) < 64 {
                out.push(((i / 512) ^ (i % 64)) as u8);
            } else {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                out.push((state >> 32) as u8);
            }
        }
        out
    }

    fn make_zip_bytes(exe_name: &str, exe_bytes: &[u8]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file(exe_name, options).unwrap();
            writer.write_all(exe_bytes).unwrap();
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    struct DeltaTestFixture {
        _tmp: tempfile::TempDir,
        old_exe_path: std::path::PathBuf,
        new_exe_bytes: Vec<u8>,
        zip_name: String,
        zip_bytes: Vec<u8>,
        patch_name: String,
        patch_bytes: Vec<u8>,
        manifest: nova_delta::UpdateManifest,
        manifest_bytes: Vec<u8>,
    }

    fn build_delta_fixture(from_ver: &str, to_ver: &str) -> DeltaTestFixture {
        let tmp = tempfile::tempdir().unwrap();
        let old_payload = make_synthetic_payload(64 * 1024, 0x1122_3344_5566_7788);
        let mut new_payload = old_payload.clone();
        // Apply localized edits so the binary changes cleanly while remaining diff-friendly.
        for (i, byte) in new_payload[4096..4224].iter_mut().enumerate() {
            *byte = byte.wrapping_add((i as u8).wrapping_mul(3).wrapping_add(1));
        }
        new_payload.extend_from_slice(b"NOVA_V2_INCREMENTAL_UPDATE_TRAILER");

        let old_exe_bytes = make_valid_test_exe(&old_payload);
        let new_exe_bytes = make_valid_test_exe(&new_payload);

        let old_exe_path = tmp.path().join(test_exe_name());
        let new_exe_path = tmp.path().join(format!("new-{}", test_exe_name()));
        let patch_path = tmp.path().join("delta.patch");
        std::fs::write(&old_exe_path, &old_exe_bytes).unwrap();
        std::fs::write(&new_exe_path, &new_exe_bytes).unwrap();
        validate_staged_exe(&old_exe_path).expect("old synthetic exe must pass validation");
        validate_staged_exe(&new_exe_path).expect("new synthetic exe must pass validation");

        let summary = nova_delta::create_patch(&old_exe_path, &new_exe_path, &patch_path).unwrap();
        let patch_bytes = std::fs::read(&patch_path).unwrap();
        let zip_name = asset_name_for(to_ver);
        let zip_bytes = make_zip_bytes(test_exe_name(), &new_exe_bytes);
        let zip_sha = nova_delta::sha256_bytes(&zip_bytes);
        let patch_name = format!("{}-delta-{from_ver}-to-{to_ver}.patch", update_channel());

        let mut platforms = BTreeMap::new();
        platforms.insert(
            nova_delta::current_platform_key().to_string(),
            nova_delta::PlatformUpdate {
                asset_prefix: update_channel().to_string(),
                exe_name: test_exe_name().to_string(),
                full: nova_delta::FullAsset {
                    asset: zip_name.clone(),
                    size: zip_bytes.len() as u64,
                    sha256: zip_sha,
                    exe_size: new_exe_bytes.len() as u64,
                    exe_sha256: summary.to_sha256.clone(),
                },
                deltas: vec![nova_delta::DeltaAsset {
                    from_version: from_ver.to_string(),
                    from_sha256: summary.from_sha256,
                    to_sha256: summary.to_sha256,
                    to_size: summary.to_size,
                    asset: patch_name.clone(),
                    size: summary.patch_size,
                    sha256: summary.patch_sha256,
                }],
            },
        );

        let manifest = nova_delta::UpdateManifest {
            schema_version: nova_delta::SCHEMA_VERSION,
            version: to_ver.to_string(),
            channel: "release".to_string(),
            algorithm: nova_delta::ALGORITHM_BSDIFF40.to_string(),
            platforms,
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

        DeltaTestFixture {
            _tmp: tmp,
            old_exe_path,
            new_exe_bytes,
            zip_name,
            zip_bytes,
            patch_name,
            patch_bytes,
            manifest,
            manifest_bytes,
        }
    }

    fn make_api_release_json(
        base_url: &str,
        tag: &str,
        zip_name: &str,
        zip_size: u64,
        patch_name: Option<(&str, u64)>,
        include_manifest: bool,
    ) -> serde_json::Value {
        let mut assets = vec![serde_json::json!({
            "name": zip_name,
            "size": zip_size,
            "url": format!("{base_url}/api/assets/{zip_name}"),
            "browser_download_url": format!("{base_url}/browser/{zip_name}")
        })];
        if include_manifest {
            assets.push(serde_json::json!({
                "name": nova_delta::MANIFEST_ASSET_NAME,
                "url": format!("{base_url}/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
                "browser_download_url": format!("{base_url}/browser/{}", nova_delta::MANIFEST_ASSET_NAME)
            }));
        }
        if let Some((pname, psize)) = patch_name {
            assets.push(serde_json::json!({
                "name": pname,
                "size": psize,
                "url": format!("{base_url}/api/assets/{pname}"),
                "browser_download_url": format!("{base_url}/browser/{pname}")
            }));
        }
        serde_json::json!({
            "tag_name": tag,
            "prerelease": false,
            "draft": false,
            "assets": assets
        })
    }

    #[test]
    fn update_info_and_progress_serialize_camel_case_contract() {
        let info = UpdateInfo {
            channel: "release".into(),
            current: "1.0.0".into(),
            latest: Some("1.0.1".into()),
            has_update: true,
            staged: false,
            size: Some(123_456),
            download_url: Some("https://example.test/patch".into()),
            full_size: Some(60_000_000),
            delta_size: Some(123_456),
            is_delta: true,
            release_notes: None,
        };
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["channel"], "release");
        assert_eq!(v["current"], "1.0.0");
        assert_eq!(v["latest"], "1.0.1");
        assert_eq!(v["hasUpdate"], true);
        assert_eq!(v["staged"], false);
        assert_eq!(v["size"], 123_456);
        assert_eq!(v["downloadUrl"], "https://example.test/patch");
        assert_eq!(v["fullSize"], 60_000_000);
        assert_eq!(v["deltaSize"], 123_456);
        assert_eq!(v["isDelta"], true);

        let progress = UpdateProgress {
            phase: "patching".into(),
            downloaded: 123_456,
            total: Some(123_456),
            version: "1.0.1".into(),
            message: Some("hint".into()),
            is_delta: Some(true),
        };
        let pv = serde_json::to_value(&progress).unwrap();
        assert_eq!(pv["phase"], "patching");
        assert_eq!(pv["downloaded"], 123_456);
        assert_eq!(pv["total"], 123_456);
        assert_eq!(pv["version"], "1.0.1");
        assert_eq!(pv["message"], "hint");
        assert_eq!(pv["isDelta"], true);

        let minimal = UpdateProgress {
            phase: "applying".into(),
            downloaded: 1,
            total: Some(1),
            version: "1.0.1".into(),
            message: None,
            is_delta: None,
        };
        let mv = serde_json::to_value(&minimal).unwrap();
        assert!(mv.get("message").is_none());
        assert!(mv.get("isDelta").is_none());
    }

    #[test]
    fn fallback_release_from_tag_resolves_manifest_and_delta_urls() {
        for (channel, tag, version) in [
            ("release", "v1.2.3", "1.2.3"),
            ("develop", "dev-v1.2.5", "1.2.5"),
        ] {
            let fallback = release_from_tag(tag, channel).unwrap();
            let zip = resolve_release_asset(&fallback, &asset_name_for(version)).unwrap();
            assert!(zip.url.ends_with(&format!("/releases/download/{tag}/{}", asset_name_for(version))));

            let manifest =
                resolve_release_asset(&fallback, nova_delta::MANIFEST_ASSET_NAME).unwrap();
            assert!(manifest
                .url
                .ends_with(&format!("/releases/download/{tag}/update-manifest.json")));

            let patch_name = format!("{}-delta-1.2.2-to-{version}.patch", update_channel());
            let patch = resolve_release_asset(&fallback, &patch_name).unwrap();
            assert!(patch
                .url
                .ends_with(&format!("/releases/download/{tag}/{patch_name}")));

            // Unsafe asset names must never synthesize URLs.
            assert!(!is_safe_asset_name("../evil.patch"));
            assert!(resolve_release_asset(&fallback, "../evil.patch").is_none());
            assert!(resolve_release_asset(&fallback, "sub/dir.patch").is_none());
            assert!(resolve_release_asset(&fallback, "evil.patch?token=1").is_none());
        }

        // Standard API release prefers `url` over `browser_download_url` and never synthesizes unlisted assets.
        let api_release = serde_json::json!({
            "tag_name": "v2.0.0",
            "assets": [{
                "name": "update-manifest.json",
                "url": "https://api.github.com/repos/a/b/releases/assets/42",
                "browser_download_url": "https://github.com/a/b/releases/download/v2.0.0/update-manifest.json",
                "size": 1024
            }]
        });
        let manifest = resolve_release_asset(&api_release, "update-manifest.json").unwrap();
        assert_eq!(
            manifest.url,
            "https://api.github.com/repos/a/b/releases/assets/42"
        );
        assert_eq!(manifest.size, Some(1024));
        assert!(resolve_release_asset(&api_release, "unlisted.patch").is_none());
    }

    #[tokio::test]
    async fn release_notes_actual_update_plan_optional_and_offline_staged() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let fx = build_delta_fixture("1.0.0", "1.0.1");
        let notes = serde_json::json!({"schemaVersion":1,"channel":"release","version":"1.0.1","sourceSha":"b".repeat(40),
            "entries":[{"version":"1.0.1","sourceSha":"b".repeat(40),"fromVersion":"1.0.0","fromSha":"a".repeat(40),
                "rangeComplete":true,"missingPrs":1,"unknownCommits":0,"omittedPrs":0,
                "summaries":[{"pr":42,"lines":["修复更新界面"]}]}]});
        let body = format!("## 更新日志\n<!-- nova-release-notes-v1:{} -->", STANDARD.encode(serde_json::to_vec(&notes).unwrap()));
        for valid in [true, false] {
            let mut manifest = serde_json::to_value(&fx.manifest).unwrap();
            manifest["releaseNotes"] = if valid { notes.clone() } else { serde_json::json!({"wrong": true}) };
            let mut routes = HashMap::new();
            routes.insert(format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
                (200, serde_json::to_vec(&manifest).unwrap()));
            let server = MockHttpServer::start(routes).await;
            let mut release = make_api_release_json(&server.base_url, "v1.0.1", &fx.zip_name,
                fx.zip_bytes.len() as u64, Some((&fx.patch_name, fx.patch_bytes.len() as u64)), true);
            let mc = ManifestCache::new();
            let ec = LocalExeHashCache::new();
            let plan = plan_update_for_release(Some(&release), "test/release-notes", "release", "1.0.0",
                |latest, cur| latest != cur, |_, _| false, Some(&fx.old_exe_path), None, &mc, &ec, false).await;
            assert!(plan.info.has_update && plan.info.is_delta);
            assert_eq!(plan.info.delta_size, Some(fx.patch_bytes.len() as u64));
            assert_eq!(plan.info.release_notes.is_some(), valid);
            if valid {
                let view = plan.info.release_notes.unwrap();
                assert!(view.covers_installed_version);
                assert_eq!(view.entries[0].summaries, ["修复更新界面"]);
                assert_eq!(view.entries[0].missing_prs, 1);
            }
            assert_eq!(server.recorded_requests().len(), 1);
            // An already-staged client gets the same notes from existing release
            // metadata, without downloads or a warm manifest cache.
            release["body"] = serde_json::json!(body);
            let staged = plan_update_for_release(Some(&release), "test/release-notes", "release", "1.0.0",
                |latest, cur| latest != cur, |_, _| true, None, None, &ManifestCache::new(), &ec, false).await;
            assert!(staged.info.staged);
            assert_eq!(staged.info.release_notes.unwrap().entries[0].summaries, ["修复更新界面"]);
            assert_eq!(server.recorded_requests().len(), 1);
        }
    }

    #[tokio::test]
    async fn delta_happy_path_fetches_manifest_and_patch_only_and_produces_byte_identical_exe() {
        let fx = build_delta_fixture("1.0.0", "1.0.1");
        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
            (200, fx.manifest_bytes.clone()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.patch_name),
            (200, fx.patch_bytes.clone()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.zip_name),
            (200, fx.zip_bytes.clone()),
        );
        let server = MockHttpServer::start(routes).await;
        let release = make_api_release_json(
            &server.base_url,
            "v1.0.1",
            &fx.zip_name,
            fx.zip_bytes.len() as u64,
            Some((&fx.patch_name, fx.patch_bytes.len() as u64)),
            true,
        );

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();
        let plan = plan_update_for_release(
            Some(&release),
            "test/happy",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            Some("Nova-Test/1.0.0"),
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;

        assert!(plan.info.has_update);
        assert!(plan.info.is_delta);
        assert_eq!(plan.info.delta_size, Some(fx.patch_bytes.len() as u64));
        assert_eq!(plan.info.full_size, Some(fx.zip_bytes.len() as u64));
        assert_eq!(plan.info.size, Some(fx.patch_bytes.len() as u64));
        assert!(plan.delta.is_some());

        let work = tempfile::tempdir().unwrap();
        let extract_dir = work.path().join("staged");
        let mut events = Vec::new();
        let outcome = stage_update_plan(
            &plan,
            Some(&fx.old_exe_path),
            work.path(),
            &extract_dir,
            "test-happy",
            test_exe_name(),
            Some("Nova-Test/1.0.0"),
            |ev| events.push(ev),
        )
        .await
        .expect("delta staging should succeed");

        assert!(outcome.used_delta);
        assert!(outcome.fallback_reason.is_none());
        let produced = std::fs::read(&outcome.staged_exe).unwrap();
        assert_eq!(produced, fx.new_exe_bytes);
        validate_staged_exe(&outcome.staged_exe).unwrap();
        assert!(!work
            .path()
            .join("test-happy-update-1.0.1.patch")
            .exists());

        // Verify phases emitted with isDelta = Some(true).
        assert!(events
            .iter()
            .any(|e| e.phase == "downloading" && e.is_delta == Some(true)));
        assert!(events
            .iter()
            .any(|e| e.phase == "patching" && e.is_delta == Some(true)));
        assert!(events
            .iter()
            .any(|e| e.phase == "verifying" && e.is_delta == Some(true)));
        assert!(events.iter().all(|e| e.is_delta == Some(true)));

        // Verify ONLY manifest and .patch were requested (full .zip MUST NOT be requested)
        // and that Accept: application/octet-stream was sent.
        let reqs = server.recorded_requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0].0,
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME)
        );
        assert_eq!(reqs[0].1.as_deref(), Some("application/octet-stream"));
        assert_eq!(reqs[1].0, format!("/api/assets/{}", fx.patch_name));
        assert_eq!(reqs[1].1.as_deref(), Some("application/octet-stream"));
        assert!(!reqs.iter().any(|(p, _)| p.ends_with(&fx.zip_name)));
    }

    #[tokio::test]
    async fn corrupted_patch_automatically_falls_back_to_full_zip_and_succeeds() {
        let fx = build_delta_fixture("1.0.0", "1.0.2");
        let mut corrupt_patch = fx.patch_bytes.clone();
        if let Some(last) = corrupt_patch.last_mut() {
            *last ^= 0xff;
        }
        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
            (200, fx.manifest_bytes.clone()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.patch_name),
            (200, corrupt_patch),
        );
        routes.insert(
            format!("/api/assets/{}", fx.zip_name),
            (200, fx.zip_bytes.clone()),
        );
        let server = MockHttpServer::start(routes).await;
        let release = make_api_release_json(
            &server.base_url,
            "v1.0.2",
            &fx.zip_name,
            fx.zip_bytes.len() as u64,
            Some((&fx.patch_name, fx.patch_bytes.len() as u64)),
            true,
        );

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();
        let plan = plan_update_for_release(
            Some(&release),
            "test/corrupt-patch",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            Some("Nova-Test/1.0.0"),
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(plan.info.is_delta);

        let work = tempfile::tempdir().unwrap();
        let extract_dir = work.path().join("staged");
        let mut events = Vec::new();
        let outcome = stage_update_plan(
            &plan,
            Some(&fx.old_exe_path),
            work.path(),
            &extract_dir,
            "test-fallback",
            test_exe_name(),
            Some("Nova-Test/1.0.0"),
            |ev| events.push(ev),
        )
        .await
        .expect("fallback to full zip should succeed");

        assert!(!outcome.used_delta);
        assert!(outcome.fallback_reason.is_some());
        assert_eq!(std::fs::read(&outcome.staged_exe).unwrap(), fx.new_exe_bytes);
        assert!(!work
            .path()
            .join("test-fallback-update-1.0.2.patch")
            .exists());
        assert!(!work
            .path()
            .join("test-fallback-update-1.0.2.zip")
            .exists());

        // Verify fallback progress reset event was emitted.
        assert!(events.iter().any(|e| {
            e.phase == "downloading"
                && e.is_delta == Some(false)
                && e.downloaded == 0
                && e.total == Some(fx.zip_bytes.len() as u64)
                && e.message.as_deref() == Some(FALLBACK_PROGRESS_MESSAGE)
        }));
        assert!(events
            .iter()
            .any(|e| e.phase == "extracting" && e.is_delta == Some(false)));
        assert!(events
            .iter()
            .any(|e| e.phase == "verifying" && e.is_delta == Some(false)));

        let paths = server.recorded_paths();
        assert!(paths.contains(&format!("/api/assets/{}", fx.patch_name)));
        assert!(paths.contains(&format!("/api/assets/{}", fx.zip_name)));
    }

    #[tokio::test]
    async fn invalid_patched_exe_header_triggers_automatic_fallback_to_full_zip() {
        let fx = build_delta_fixture("1.0.0", "1.0.20");
        // Create a valid BSDIFF40 patch whose target is NOT a valid platform executable header.
        let bad_target = fx._tmp.path().join("not_an_exe.bin");
        let bad_patch_path = fx._tmp.path().join("bad_exe.patch");
        std::fs::write(&bad_target, b"NOT_A_VALID_EXECUTABLE_BINARY_IMAGE").unwrap();
        let bad_summary =
            nova_delta::create_patch(&fx.old_exe_path, &bad_target, &bad_patch_path).unwrap();
        let bad_patch_bytes = std::fs::read(&bad_patch_path).unwrap();

        let mut bad_manifest = fx.manifest.clone();
        let platform = bad_manifest
            .platforms
            .get_mut(nova_delta::current_platform_key())
            .unwrap();
        platform.deltas[0].sha256 = bad_summary.patch_sha256;
        platform.deltas[0].to_sha256 = bad_summary.to_sha256;
        platform.deltas[0].to_size = bad_summary.to_size;
        platform.deltas[0].size = bad_summary.patch_size;
        let bad_manifest_bytes = serde_json::to_vec(&bad_manifest).unwrap();

        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
            (200, bad_manifest_bytes),
        );
        routes.insert(
            format!("/api/assets/{}", fx.patch_name),
            (200, bad_patch_bytes.clone()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.zip_name),
            (200, fx.zip_bytes.clone()),
        );
        let server = MockHttpServer::start(routes).await;
        let release = make_api_release_json(
            &server.base_url,
            "v1.0.20",
            &fx.zip_name,
            fx.zip_bytes.len() as u64,
            Some((&fx.patch_name, bad_patch_bytes.len() as u64)),
            true,
        );

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();
        let plan = plan_update_for_release(
            Some(&release),
            "test/bad-exe-header",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(plan.info.is_delta);

        let work = tempfile::tempdir().unwrap();
        let extract_dir = work.path().join("staged");
        let outcome = stage_update_plan(
            &plan,
            Some(&fx.old_exe_path),
            work.path(),
            &extract_dir,
            "test-bad-header",
            test_exe_name(),
            None,
            |_| {},
        )
        .await
        .expect("structural exe check failure in delta must fall back to full zip");

        assert!(!outcome.used_delta);
        assert!(outcome.fallback_reason.is_some());
        assert_eq!(std::fs::read(&outcome.staged_exe).unwrap(), fx.new_exe_bytes);
    }

    #[tokio::test]
    async fn missing_manifest_404_seamlessly_downloads_and_stages_full_zip() {
        let fx = build_delta_fixture("1.0.0", "1.0.3");
        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
            (404, Vec::new()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.zip_name),
            (200, fx.zip_bytes.clone()),
        );
        let server = MockHttpServer::start(routes).await;
        let release = make_api_release_json(
            &server.base_url,
            "v1.0.3",
            &fx.zip_name,
            fx.zip_bytes.len() as u64,
            None,
            true,
        );

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();
        let plan = plan_update_for_release(
            Some(&release),
            "test/missing-manifest",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;

        assert!(plan.info.has_update);
        assert!(!plan.info.is_delta);
        assert_eq!(plan.info.delta_size, None);
        assert_eq!(plan.info.full_size, Some(fx.zip_bytes.len() as u64));
        assert_eq!(plan.info.size, Some(fx.zip_bytes.len() as u64));

        // Second check for same release hits cached None (still only 1 manifest request).
        let plan2 = plan_update_for_release(
            Some(&release),
            "test/missing-manifest",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(!plan2.info.is_delta);
        assert_eq!(server.recorded_paths().len(), 1);

        let work = tempfile::tempdir().unwrap();
        let extract_dir = work.path().join("staged");
        let outcome = stage_update_plan(
            &plan,
            Some(&fx.old_exe_path),
            work.path(),
            &extract_dir,
            "test-404",
            test_exe_name(),
            None,
            |_| {},
        )
        .await
        .expect("full zip staging without manifest should succeed");

        assert!(!outcome.used_delta);
        assert_eq!(std::fs::read(&outcome.staged_exe).unwrap(), fx.new_exe_bytes);
    }

    #[tokio::test]
    async fn local_exe_sha256_mismatch_skips_delta_and_downloads_full_zip() {
        let fx = build_delta_fixture("1.0.0", "1.0.4");
        let different_exe_path = fx._tmp.path().join("different.exe");
        let different_exe = make_valid_test_exe(&make_synthetic_payload(4096, 0x9999_8888));
        std::fs::write(&different_exe_path, &different_exe).unwrap();

        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
            (200, fx.manifest_bytes.clone()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.patch_name),
            (200, fx.patch_bytes.clone()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.zip_name),
            (200, fx.zip_bytes.clone()),
        );
        let server = MockHttpServer::start(routes).await;
        let release = make_api_release_json(
            &server.base_url,
            "v1.0.4",
            &fx.zip_name,
            fx.zip_bytes.len() as u64,
            Some((&fx.patch_name, fx.patch_bytes.len() as u64)),
            true,
        );

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();
        let plan = plan_update_for_release(
            Some(&release),
            "test/hash-mismatch",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&different_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;

        assert!(plan.info.has_update);
        assert!(!plan.info.is_delta);
        assert_eq!(plan.info.delta_size, None);
        assert_eq!(plan.info.size, Some(fx.zip_bytes.len() as u64));

        let work = tempfile::tempdir().unwrap();
        let extract_dir = work.path().join("staged");
        let outcome = stage_update_plan(
            &plan,
            Some(&different_exe_path),
            work.path(),
            &extract_dir,
            "test-mismatch",
            test_exe_name(),
            None,
            |_| {},
        )
        .await
        .expect("full zip download should succeed");

        assert!(!outcome.used_delta);
        assert_eq!(std::fs::read(&outcome.staged_exe).unwrap(), fx.new_exe_bytes);
        let paths = server.recorded_paths();
        assert!(!paths.iter().any(|p| p.ends_with(&fx.patch_name)));
        assert!(paths.iter().any(|p| p.ends_with(&fx.zip_name)));
    }

    #[tokio::test]
    async fn manifest_present_with_corrupted_full_zip_fails_cleanly_without_staging() {
        let fx = build_delta_fixture("1.0.0", "1.0.5");
        let different_exe_path = fx._tmp.path().join("other.exe");
        std::fs::write(
            &different_exe_path,
            make_valid_test_exe(&make_synthetic_payload(2048, 0xabcd)),
        )
        .unwrap();

        let mut corrupt_zip = fx.zip_bytes.clone();
        if let Some(last) = corrupt_zip.last_mut() {
            *last ^= 0x55;
        }
        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
            (200, fx.manifest_bytes.clone()),
        );
        routes.insert(
            format!("/api/assets/{}", fx.zip_name),
            (200, corrupt_zip),
        );
        let server = MockHttpServer::start(routes).await;
        let release = make_api_release_json(
            &server.base_url,
            "v1.0.5",
            &fx.zip_name,
            fx.zip_bytes.len() as u64,
            None,
            true,
        );

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();
        let plan = plan_update_for_release(
            Some(&release),
            "test/corrupt-zip",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&different_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(!plan.info.is_delta);
        assert!(plan.full.as_ref().unwrap().manifest_meta.is_some());

        let work = tempfile::tempdir().unwrap();
        let extract_dir = work.path().join("staged");
        let err = stage_update_plan(
            &plan,
            Some(&different_exe_path),
            work.path(),
            &extract_dir,
            "test-corrupt-zip",
            test_exe_name(),
            None,
            |_| {},
        )
        .await
        .expect_err("corrupted full zip must fail SHA-256 verification");

        assert!(err.contains("SHA-256"), "unexpected error: {err}");
        assert!(!work
            .path()
            .join("test-corrupt-zip-update-1.0.5.zip")
            .exists());
        assert!(!extract_dir.exists());
    }

    #[tokio::test]
    async fn manifest_cache_hits_and_skips_fetch_when_staged_or_up_to_date() {
        let fx = build_delta_fixture("1.0.0", "1.0.6");
        let mut routes = HashMap::new();
        routes.insert(
            format!("/api/assets/{}", nova_delta::MANIFEST_ASSET_NAME),
            (200, fx.manifest_bytes.clone()),
        );
        let server = MockHttpServer::start(routes).await;
        let release_v6 = make_api_release_json(
            &server.base_url,
            "v1.0.6",
            &fx.zip_name,
            fx.zip_bytes.len() as u64,
            Some((&fx.patch_name, fx.patch_bytes.len() as u64)),
            true,
        );

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();

        // 1. Up to date (has_update = false): must NOT fetch manifest.
        let p0 = plan_update_for_release(
            Some(&release_v6),
            "test/cache",
            "release",
            "1.0.6",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(!p0.info.has_update);
        assert_eq!(server.recorded_paths().len(), 0);

        // 2. Update available but already staged: must NOT fetch manifest.
        let p1 = plan_update_for_release(
            Some(&release_v6),
            "test/cache",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| true,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(p1.info.has_update && p1.info.staged);
        assert_eq!(server.recorded_paths().len(), 0);

        // 3. First real unstaged check: fetches manifest once.
        let p2 = plan_update_for_release(
            Some(&release_v6),
            "test/cache",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(p2.info.is_delta);
        assert_eq!(server.recorded_paths().len(), 1);

        // 4. Subsequent 10-minute poll for same release: hits memory cache (0 new HTTP calls).
        let p3 = plan_update_for_release(
            Some(&release_v6),
            "test/cache",
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;
        assert!(p3.info.is_delta);
        assert_eq!(server.recorded_paths().len(), 1);

        // 5. New release tag fetches again.
        let release_v7 = make_api_release_json(
            &server.base_url,
            "v1.0.7",
            &asset_name_for("1.0.7"),
            fx.zip_bytes.len() as u64,
            Some((&fx.patch_name, fx.patch_bytes.len() as u64)),
            true,
        );
        let _ = fetch_manifest_cached(
            &manifest_cache,
            "test/cache",
            "release",
            &release_v7,
            "1.0.7",
            None,
        )
        .await;
        assert_eq!(server.recorded_paths().len(), 2);
    }

    #[tokio::test]
    async fn invalid_or_unsupported_manifest_falls_back_to_none_and_caches() {
        let mut routes = HashMap::new();
        routes.insert("/api/assets/bad-json".to_string(), (200, b"{not json".to_vec()));
        routes.insert(
            "/api/assets/v99".to_string(),
            (
                200,
                serde_json::to_vec(&serde_json::json!({
                    "schemaVersion": 99,
                    "version": "1.0.8",
                    "channel": "release",
                    "algorithm": "bsdiff40",
                    "platforms": {}
                }))
                .unwrap(),
            ),
        );
        let server = MockHttpServer::start(routes).await;
        let cache = ManifestCache::new();

        let bad_release = serde_json::json!({
            "tag_name": "v1.0.8-bad",
            "assets": [{
                "name": "update-manifest.json",
                "url": format!("{}/api/assets/bad-json", server.base_url)
            }]
        });
        assert!(
            fetch_manifest_cached(&cache, "test/invalid", "release", &bad_release, "1.0.8", None)
                .await
                .is_none()
        );
        assert!(
            fetch_manifest_cached(&cache, "test/invalid", "release", &bad_release, "1.0.8", None)
                .await
                .is_none()
        );
        assert_eq!(server.recorded_paths().len(), 1);

        let v99_release = serde_json::json!({
            "tag_name": "v1.0.8-v99",
            "assets": [{
                "name": "update-manifest.json",
                "url": format!("{}/api/assets/v99", server.base_url)
            }]
        });
        assert!(
            fetch_manifest_cached(&cache, "test/invalid", "release", &v99_release, "1.0.8", None)
                .await
                .is_none()
        );
        assert!(
            fetch_manifest_cached(&cache, "test/invalid", "release", &v99_release, "1.0.8", None)
                .await
                .is_none()
        );
        assert_eq!(server.recorded_paths().len(), 2);
    }

    #[tokio::test]
    async fn fallback_403_end_to_end_delta_resolves_deterministic_urls() {
        let fx = build_delta_fixture("1.0.0", "2.0.0");
        let repo = "owner/nova-test";
        let tag = "v2.0.0";
        let mut routes = HashMap::new();
        routes.insert(
            format!("/{repo}/releases/download/{tag}/{}", nova_delta::MANIFEST_ASSET_NAME),
            (200, fx.manifest_bytes.clone()),
        );
        routes.insert(
            format!("/{repo}/releases/download/{tag}/{}", fx.patch_name),
            (200, fx.patch_bytes.clone()),
        );
        routes.insert(
            format!("/{repo}/releases/download/{tag}/{}", fx.zip_name),
            (200, fx.zip_bytes.clone()),
        );
        let server = MockHttpServer::start(routes).await;
        let fallback_release =
            release_from_tag_with_base(&server.base_url, repo, tag, "release").unwrap();

        let manifest_cache = ManifestCache::new();
        let exe_cache = LocalExeHashCache::new();
        let plan = plan_update_for_release(
            Some(&fallback_release),
            repo,
            "release",
            "1.0.0",
            |latest, cur| latest != cur,
            |_, _| false,
            Some(&fx.old_exe_path),
            None,
            &manifest_cache,
            &exe_cache,
            false,
        )
        .await;

        assert!(plan.info.is_delta);
        assert_eq!(plan.info.delta_size, Some(fx.patch_bytes.len() as u64));
        // Even under 403 fallback (where synthetic release has no zip size), fullSize comes from manifest!
        assert_eq!(plan.info.full_size, Some(fx.zip_bytes.len() as u64));

        let work = tempfile::tempdir().unwrap();
        let extract_dir = work.path().join("staged");
        let outcome = stage_update_plan(
            &plan,
            Some(&fx.old_exe_path),
            work.path(),
            &extract_dir,
            "test-403-e2e",
            test_exe_name(),
            None,
            |_| {},
        )
        .await
        .expect("403 fallback delta update should succeed");

        assert!(outcome.used_delta);
        assert_eq!(std::fs::read(&outcome.staged_exe).unwrap(), fx.new_exe_bytes);
        let paths = server.recorded_paths();
        assert_eq!(
            paths,
            vec![
                format!("/{repo}/releases/download/{tag}/{}", nova_delta::MANIFEST_ASSET_NAME),
                format!("/{repo}/releases/download/{tag}/{}", fx.patch_name),
            ]
        );
    }

    #[tokio::test]
    async fn local_exe_hash_cache_reuses_entry_and_updates_when_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.bin");
        std::fs::write(&file, b"hello-v1").unwrap();

        let cache = LocalExeHashCache::new();
        let h1 = cache.get_or_compute(file.clone()).await.unwrap();
        assert_eq!(h1, nova_delta::sha256_bytes(b"hello-v1"));
        let h2 = cache.get_or_compute(file.clone()).await.unwrap();
        assert_eq!(h2, h1);

        // Changing length changes cache key and computes fresh SHA-256.
        std::fs::write(&file, b"hello-v2-longer").unwrap();
        let h3 = cache.get_or_compute(file.clone()).await.unwrap();
        assert_eq!(h3, nova_delta::sha256_bytes(b"hello-v2-longer"));
        assert_ne!(h3, h1);
    }

    #[test]
    fn restore_marker_preserves_and_consumes_bot_ids_independently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restore.json");
        let marker = RestoreMarker {
            thread_id: Some("thread-1".into()),
            bot_ids: normalize_restore_bot_ids(Some(vec![
                "bot-a".into(),
                "".into(),
                "bot-a".into(),
                "bot-b".into(),
            ])),
            window: Some(WindowState {
                x: 100,
                y: 80,
                width: 1280,
                height: 800,
                maximized: false,
                minimized: false,
                visible: true,
                focused: true,
            }),
        };
        write_restore_at(&path, &marker);

        assert_eq!(
            take_restore_field_at(&path, |m| m.bot_ids.take()),
            Some(vec!["bot-a".to_string(), "bot-b".to_string()])
        );
        assert!(path.exists(), "file remains while thread_id and window are pending");
        assert_eq!(take_restore_field_at(&path, |m| m.bot_ids.take()), None);

        assert_eq!(
            take_restore_field_at(&path, |m| m.thread_id.take()),
            Some("thread-1".to_string())
        );
        assert!(path.exists(), "file remains while window is pending");

        assert!(take_restore_field_at(&path, |m| m.window.take()).is_some());
        assert!(!path.exists(), "file is removed once all fields are consumed");
    }

    #[test]
    fn restore_marker_distinguishes_explicit_closed_bots_from_legacy_missing_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restore.json");

        // Explicitly closed before update -> Some(vec![]) so startup overrides stale localStorage.
        write_restore_at(
            &path,
            &RestoreMarker {
                thread_id: None,
                bot_ids: normalize_restore_bot_ids(Some(vec![])),
                window: None,
            },
        );
        assert_eq!(
            take_restore_field_at(&path, |m| m.bot_ids.take()),
            Some(Vec::<String>::new())
        );
        assert!(!path.exists());

        // Legacy update-restore.json written before bot_ids existed -> None (falls back to localStorage).
        std::fs::write(&path, r#"{"thread_id":"legacy-thread"}"#).unwrap();
        assert_eq!(take_restore_field_at(&path, |m| m.bot_ids.take()), None);
        assert_eq!(
            take_restore_field_at(&path, |m| m.thread_id.take()),
            Some("legacy-thread".to_string())
        );
        assert!(!path.exists());
    }

    #[test]
    fn shared_version_promoted_builds_never_loop_and_preserve_channel_switch_downgrade() {
        use super::{
            ensure_installed_channel_at, persist_installed_channel_from_marker,
            read_installed_channel_at, should_update_for_channel, StagedMarker,
        };

        // 1. Channel-neutral promoted build (compiled_channel = None):
        // Same version on release or develop must NEVER trigger an infinite self-update loop.
        assert!(!should_update_for_channel(
            "release", "release", None, "0.1.954", "0.1.954"
        ));
        assert!(!should_update_for_channel(
            "release", "develop", None, "0.1.954", "0.1.954"
        ));
        assert!(!should_update_for_channel(
            "develop", "release", None, "0.1.954", "0.1.954"
        ));

        // 2. Normal monotonic upgrade on the same channel works; stale lower version on same channel is ignored.
        assert!(should_update_for_channel(
            "release", "release", None, "0.1.955", "0.1.954"
        ));
        assert!(!should_update_for_channel(
            "release", "release", None, "0.1.824", "0.1.954"
        ));

        // 3. Explicit channel switch in Settings (`target != installed`) allows both downgrade and upgrade.
        assert!(should_update_for_channel(
            "release", "develop", None, "0.1.954", "0.1.960"
        ));
        assert!(should_update_for_channel(
            "develop", "release", None, "0.1.960", "0.1.954"
        ));

        // 4. Installed channel tracking persists cleanly from startup and staged update application.
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_installed_channel_at(dir.path()), None);
        assert_eq!(ensure_installed_channel_at(dir.path(), "develop"), "develop");
        assert_eq!(ensure_installed_channel_at(dir.path(), "release"), "develop");

        let marker_path = dir.path().join("update-staged.json");
        std::fs::write(
            &marker_path,
            serde_json::to_string(&StagedMarker {
                version: "0.1.954".into(),
                channel: "release".into(),
                dir: dir.path().join("staged").to_string_lossy().to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        persist_installed_channel_from_marker(&marker_path);
        assert_eq!(read_installed_channel_at(dir.path()), Some("release"));
    }
}
