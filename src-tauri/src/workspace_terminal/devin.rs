//! Devin CLI 终端模式使用的模型目录加载器（复用本机 `devin models list` 与内置快照）。
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

const LIMIT: usize = 32 * 1024 * 1024;
const SNAPSHOT: &str = include_str!("devin_models.json");

#[derive(Clone)]
struct Catalog {
    families: Vec<Value>,
    loaded: Instant,
}

async fn cli(binary: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let program = crate::acp::resolve_program_on_path(if binary.trim().is_empty() {
        "devin"
    } else {
        binary
    })
    .ok_or("未找到 Devin CLI，请检查 Devin 路径设置")?;
    let mut command = tokio::process::Command::new(program);
    command.envs(crate::path_env::DEVIN_DIRECT_ENV);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = command.spawn().map_err(|_| "无法启动 Devin CLI")?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .ok_or("无法读取 Devin CLI 输出")?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "无法读取 Devin CLI 输出")?;
        if bytes.len() > LIMIT {
            return Err("Devin CLI 输出超过 32 MiB".into());
        }
        if !child
            .wait()
            .await
            .map_err(|_| "无法等待 Devin CLI")?
            .success()
        {
            return Err("无法读取 Devin 模型目录，请检查 CLI 登录和直连网络".into());
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| "读取 Devin 模型目录超时")?
}

fn snapshot() -> Catalog {
    let parsed: Value = serde_json::from_str(SNAPSHOT).expect("bundled Devin catalog");
    Catalog {
        families: parsed["families"].as_array().cloned().unwrap_or_default(),
        loaded: Instant::now(),
    }
}

async fn cli_catalog(binary: &str) -> Result<Catalog, String> {
    let parsed: Value = serde_json::from_slice(&cli(binary, &["models", "list", "--format", "json"]).await?)
        .map_err(|_| "Devin 模型目录不是有效 JSON")?;
    let families: Vec<Value> = parsed["families"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("Devin 模型目录缺少 families")?
        .iter()
        .filter(|family| family["slug"] != "fusion")
        .cloned()
        .collect();
    Ok(Catalog {
        families,
        loaded: Instant::now(),
    })
}

async fn catalog(binary: &str, force: bool) -> Catalog {
    static CACHE: OnceLock<Mutex<HashMap<String, Catalog>>> = OnceLock::new();
    let key = binary.to_string();
    let cache = CACHE.get_or_init(Default::default);
    if !force {
        if let Some(cached) = cache
            .lock()
            .unwrap()
            .get(&key)
            .filter(|c| c.loaded.elapsed() < Duration::from_secs(60))
        {
            return cached.clone();
        }
    }
    let result = match cli_catalog(binary).await {
        Ok(result) => result,
        Err(error) => {
            eprintln!("[terminal] Devin CLI 不可用，使用内置模型目录：{error}");
            snapshot()
        }
    };
    cache.lock().unwrap().insert(key, result.clone());
    result
}

fn catalog_to_options(catalog: &Catalog) -> Value {
    let mut options = Vec::new();
    for family in &catalog.families {
        let group = family["family_label"]
            .as_str()
            .or_else(|| family["slug"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("其他");
        let Some(variants) = family["variants"].as_array() else {
            continue;
        };
        for variant in variants {
            let Some(uid) = variant["model_uid"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let label = variant["label"].as_str().unwrap_or(uid);
            let description = variant["cost_summary"]
                .as_str()
                .or_else(|| variant["cost_tier"].as_str())
                .or_else(|| variant["description"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut item = json!({
                "value": uid,
                "name": label,
                "_meta": { "group": group },
            });
            if let Some(desc) = description {
                item["description"] = json!(desc);
            }
            options.push(item);
        }
    }
    json!({
        "configOptions": [{
            "id": "model",
            "name": "Model",
            "currentValue": "",
            "options": options,
        }],
        "modes": Value::Null,
    })
}

/// 终端 Devin CLI 模式使用的模型列表（复用本机 CLI 目录与内置快照，保留 Adaptive 与分组信息）。
pub(crate) async fn terminal_model_options(devin_path: &str, force: bool) -> Result<Value, String> {
    let binary = devin_path.trim();
    let binary = if binary.is_empty() { "devin" } else { binary };
    let catalog = catalog(binary, force).await;
    Ok(catalog_to_options(&catalog))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_snapshot_builds_terminal_model_options() {
        let opts = catalog_to_options(&snapshot());
        let list = opts["configOptions"][0]["options"].as_array().unwrap();
        assert!(!list.is_empty());
        assert!(list.iter().any(|item| item["value"] == "adaptive"));
        assert!(list.iter().all(|item| item["_meta"]["group"].as_str().is_some_and(|g| !g.is_empty())));
    }
}
