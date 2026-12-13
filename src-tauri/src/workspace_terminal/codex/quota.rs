//! Codex CLI 实时配额（5h / 周限额）解析、按账号查询及可用模型目录读取。

use crate::antigravity::core::quota::{AntigravityQuotaBucket, AntigravityQuotaGroup};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::{timeout, Duration};

use super::accounts::format_plan_type;

/// 当前 Codex 账号的配额快照（与 `AntigravityQuotaSnapshot` 字段对齐，额外携带 `planType`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexQuotaSnapshot {
    pub account_id: Option<String>,
    pub fetched_at: i64,
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    pub groups: Vec<AntigravityQuotaGroup>,
}

fn format_window_label(mins: u64, is_secondary: bool) -> (&'static str, String) {
    if mins == 300 || (!is_secondary && mins > 0 && mins <= 360) {
        ("5h", "5h 限额".into())
    } else if mins == 10080 || (is_secondary && mins >= 1440) {
        ("weekly", "周限额".into())
    } else if mins >= 1440 {
        let days = mins / 1440;
        ("weekly", format!("{days} 天限额"))
    } else if mins >= 60 {
        let hours = mins / 60;
        ("5h", format!("{hours}h 限额"))
    } else if mins > 0 {
        ("5h", format!("{mins}m 限额"))
    } else if is_secondary {
        ("weekly", "周限额".into())
    } else {
        ("5h", "5h 限额".into())
    }
}

fn parse_rate_limit_bucket(
    limit_id: &str,
    raw: &Value,
    is_secondary: bool,
) -> Option<AntigravityQuotaBucket> {
    let obj = raw.as_object()?;
    let used = obj.get("usedPercent").and_then(Value::as_f64)?;
    if !used.is_finite() {
        return None;
    }
    let remaining_pct_f = (100.0 - used).clamp(0.0, 100.0);
    let remaining_fraction = (remaining_pct_f / 100.0).clamp(0.0, 1.0);
    let remaining_percent = remaining_pct_f.round().clamp(0.0, 100.0) as u8;
    let mins = obj
        .get("windowDurationMins")
        .and_then(Value::as_u64)
        .unwrap_or(if is_secondary { 10080 } else { 300 });
    let (window, name) = format_window_label(mins, is_secondary);
    let reset_time = obj
        .get("resetsAt")
        .and_then(Value::as_i64)
        .filter(|&ts| ts > 0)
        .map(|ts| if ts < 10_000_000_000 { ts.saturating_mul(1000) } else { ts });
    Some(AntigravityQuotaBucket {
        id: format!("{limit_id}-{window}"),
        name,
        window: window.to_string(),
        remaining_fraction,
        remaining_percent,
        reset_time,
        description: None,
    })
}

fn parse_single_rate_limit_group(
    fallback_id: &str,
    entry: &Value,
) -> Option<(AntigravityQuotaGroup, Option<String>)> {
    let obj = entry.as_object()?;
    let limit_id = obj
        .get("limitId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id);
    let name = obj
        .get("limitName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if limit_id.eq_ignore_ascii_case("codex") {
                "Codex".to_string()
            } else {
                limit_id.to_string()
            }
        });
    let mut buckets = Vec::new();
    if let Some(b) = parse_rate_limit_bucket(limit_id, &entry["primary"], false) {
        buckets.push(b);
    }
    if let Some(b) = parse_rate_limit_bucket(limit_id, &entry["secondary"], true) {
        buckets.push(b);
    }
    if buckets.is_empty() {
        return None;
    }

    let mut desc_parts = Vec::new();
    if let Some(slug) = obj
        .get("normalModelSlug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        desc_parts.push(slug.to_string());
    }
    if let Some(credits) = obj.get("credits").and_then(Value::as_object) {
        if credits.get("unlimited").and_then(Value::as_bool) == Some(true) {
            desc_parts.push("Unlimited Credits".into());
        } else if credits.get("hasCredits").and_then(Value::as_bool) == Some(true) {
            if let Some(bal) = credits
                .get("balance")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "0")
            {
                desc_parts.push(format!("Credits: {bal}"));
            }
        }
    }
    let plan = obj
        .get("planType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(format_plan_type);

    Some((
        AntigravityQuotaGroup {
            name,
            description: (!desc_parts.is_empty()).then(|| desc_parts.join(" · ")),
            buckets,
        },
        plan,
    ))
}

/// 解析 `account/rateLimits/read` 响应或 `account/rateLimits/updated` 通知负载。
pub(crate) fn parse_codex_rate_limits(
    payload: &Value,
    account_id: Option<String>,
    fetched_at: i64,
) -> Option<CodexQuotaSnapshot> {
    let mut groups: Vec<AntigravityQuotaGroup> = Vec::new();
    let mut plan_type: Option<String> = None;

    if let Some(by_id) = payload["rateLimitsByLimitId"].as_object() {
        // 优先把 "codex" 主限额放第一位
        if let Some(main) = by_id.get("codex") {
            if let Some((group, plan)) = parse_single_rate_limit_group("codex", main) {
                if plan_type.is_none() {
                    plan_type = plan;
                }
                groups.push(group);
            }
        }
        let mut keys: Vec<&String> = by_id.keys().filter(|k| k.as_str() != "codex").collect();
        keys.sort();
        for key in keys {
            if let Some((group, plan)) = parse_single_rate_limit_group(key, &by_id[key]) {
                if plan_type.is_none() {
                    plan_type = plan;
                }
                groups.push(group);
            }
        }
    }

    if groups.is_empty() {
        let root = if payload["rateLimits"].is_object() {
            &payload["rateLimits"]
        } else {
            payload
        };
        if let Some((group, plan)) = parse_single_rate_limit_group("codex", root) {
            plan_type = plan;
            groups.push(group);
        }
    }

    if groups.is_empty() {
        return None;
    }

    let description = plan_type
        .as_deref()
        .map(|p| format!("ChatGPT {p} 套餐限额"));

    Some(CodexQuotaSnapshot {
        account_id,
        fetched_at,
        description,
        plan_type,
        groups,
    })
}

/// 通过一次性 `codex app-server` 进程执行单个 JSON-RPC 查询（带超时与无窗口标志）。
async fn run_codex_app_server_rpc(
    program: &Path,
    codex_home: Option<&Path>,
    method: &str,
    params: Value,
    timeout_secs: u64,
) -> Result<Value, String> {
    let mut cmd = Command::new(program);
    cmd.arg("app-server")
        .arg("-c")
        .arg("check_for_update_on_startup=false")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(home) = codex_home {
        cmd.env("CODEX_HOME", home);
    }
    super::apply_codex_tokio_proxy_env(&mut cmd);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 Codex app-server 失败：{e}"))?;
    if let Some(pid) = child.id() {
        crate::acp::assign_pid_to_agent_job(pid);
    }
    let mut stdin = child.stdin.take().ok_or("app-server 缺少标准输入")?;
    let stdout = child.stdout.take().ok_or("app-server 缺少标准输出")?;
    let mut lines = BufReader::new(stdout).lines();

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": { "name": "nova", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": {}
        }
    });
    let init_line = format!("{init_req}\n");
    stdin
        .write_all(init_line.as_bytes())
        .await
        .map_err(|e| format!("发送 initialize 失败：{e}"))?;
    stdin.flush().await.map_err(|e| e.to_string())?;

    let target_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params
    });
    let target_method = method.to_string();

    let fut = async {
        let mut sent_target = false;
        while let Some(line) = lines
            .next_line()
            .await
            .map_err(|e| format!("读取 app-server 输出失败：{e}"))?
        {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if msg.get("id") == Some(&json!(1)) && !sent_target {
                if let Some(err) = msg.get("error") {
                    let detail = err["message"].as_str().unwrap_or("初始化失败");
                    return Err(format!("Codex 初始化失败：{detail}"));
                }
                let notif = json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} });
                stdin
                    .write_all(format!("{notif}\n{target_req}\n").as_bytes())
                    .await
                    .map_err(|e| format!("发送 {target_method} 失败：{e}"))?;
                stdin.flush().await.map_err(|e| e.to_string())?;
                sent_target = true;
            } else if msg.get("id") == Some(&json!(2)) {
                if let Some(err) = msg.get("error") {
                    let detail = err["message"].as_str().unwrap_or("请求失败");
                    return Err(format!("Codex {target_method} 失败：{detail}"));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        }
        Err(format!("Codex app-server 在返回 {target_method} 前已退出"))
    };

    let result = timeout(Duration::from_secs(timeout_secs), fut)
        .await
        .map_err(|_| format!("查询 Codex {method} 超时"))?;
    let _ = child.kill().await;
    result
}

/// 实时拉取指定 `codex_home` 的配额快照（`account/rateLimits/read`）。
pub(crate) async fn fetch_codex_quota(
    program: &Path,
    codex_home: Option<&Path>,
    account_id: Option<String>,
) -> Result<CodexQuotaSnapshot, String> {
    let result = run_codex_app_server_rpc(
        program,
        codex_home,
        "account/rateLimits/read",
        json!({}),
        15,
    )
    .await?;
    let now_ms = crate::threads::now_ms();
    parse_codex_rate_limits(&result, account_id, now_ms)
        .ok_or_else(|| "当前 Codex 账号未返回配额信息（API Key 登录或无订阅限额）".into())
}

/// 将 Codex 模型数组转换为 Nova `ModelOptions` 结构。
pub(crate) fn format_codex_model_options(models: &[Value]) -> Option<Value> {
    let mut items: Vec<(i64, Value)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in models {
        let slug = item["slug"]
            .as_str()
            .or_else(|| item["model"].as_str())
            .or_else(|| item["id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(slug) = slug else {
            continue;
        };
        if item["hidden"].as_bool() == Some(true)
            || item["visibility"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case("hide") || v.eq_ignore_ascii_case("none"))
        {
            continue;
        }
        if !seen.insert(slug.to_string()) {
            continue;
        }
        let name = item["display_name"]
            .as_str()
            .or_else(|| item["displayName"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(slug);
        let desc = item["description"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let priority = item["priority"].as_i64().unwrap_or(1000);
        let mut opt = json!({
            "value": slug,
            "name": name,
        });
        if let Some(d) = desc {
            opt["description"] = json!(d);
        }
        items.push((priority, opt));
    }
    if items.is_empty() {
        return None;
    }
    items.sort_by_key(|(prio, _)| *prio);
    let options: Vec<Value> = items.into_iter().map(|(_, opt)| opt).collect();
    let current = options[0]["value"].as_str().unwrap_or_default().to_string();
    Some(json!({
        "configOptions": [{
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": current,
            "options": options,
        }]
    }))
}

/// 零进程启动：直接从 `$CODEX_HOME/models_cache.json` 读取已缓存的 Codex 模型目录。
pub(crate) fn read_codex_models_from_cache(codex_home: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(codex_home.join("models_cache.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let models = val["models"].as_array()?;
    format_codex_model_options(models)
}

/// 刷新 Codex 可用模型目录（通过 `codex app-server` `model/list`）。
pub(crate) async fn fetch_codex_models_live(
    program: &Path,
    codex_home: Option<&Path>,
) -> Result<Value, String> {
    let result = run_codex_app_server_rpc(
        program,
        codex_home,
        "model/list",
        json!({ "limit": 100 }),
        15,
    )
    .await?;
    let arr = result["data"]
        .as_array()
        .or_else(|| result["models"].as_array())
        .ok_or_else(|| "Codex model/list 返回格式无效".to_string())?;
    format_codex_model_options(arr).ok_or_else(|| "未查询到可用的 Codex 模型".into())
}
