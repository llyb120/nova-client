//! 本地配置加载：~/.nova/alkaid/config.jsonc（JSONC），
//! 并解析其中的 {env:NAME} 占位符。

use crate::lyra_complete::{
    detect_max_tokens_field, detect_thinking_format, load_config, model_api, resolve_env_string,
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// GUI 进程内运行时的数据根（启动时由 AppState 注入一次）；
/// stdio 子进程模式不设置，走 NOVA_DATA_DIR 环境变量。
static NOVA_ROOT_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn set_nova_root(dir: PathBuf) {
    let _ = NOVA_ROOT_OVERRIDE.set(dir);
}

/// Nova 数据根目录：进程内注入优先，其次 NOVA_DATA_DIR，最后 ~/.nova。
pub fn nova_root() -> PathBuf {
    if let Some(dir) = NOVA_ROOT_OVERRIDE.get() {
        return dir.clone();
    }
    if let Ok(dir) = std::env::var("NOVA_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".nova")
}

/// 一次 Lyra 运行的数据根：主运行时为全局 nova_root()，借用额度运行时为隔离根目录
/// （凭证仅是该目录下的 alkaid/config.jsonc，进程内直接按根加载，无需子进程环境隔离）。
#[derive(Debug, Clone)]
pub struct Roots(PathBuf, bool);

impl Roots {
    pub fn global() -> Self {
        Roots(nova_root(), false)
    }

    pub fn borrowed(root: PathBuf) -> Self {
        Roots(root, true)
    }

    pub(crate) fn is_borrowed(&self) -> bool { self.1 }

    pub fn nova(&self) -> &Path {
        &self.0
    }

    pub fn data(&self) -> PathBuf {
        self.0.join("alkaid")
    }

    pub fn sessions(&self) -> PathBuf {
        self.data().join("sessions")
    }

    pub fn skills(&self) -> PathBuf {
        self.data().join("skills")
    }

    /// 从当前数据根加载本地 Lyra 配置。服务端同步已停用，保留参数仅兼容桥协议。
    pub fn load_config(&self, _server_config: Option<Value>) -> Result<Value, String> {
        let mut config = load_config(&self.0)?;
        if self.is_borrowed() {
            // Borrowed quota data can never name the host's local AGY account, even
            // if a supplied path coincides with the global root. Keep the provider
            // marker so explicit selections fail rather than route elsewhere.
            if let Some(providers) = config["provider"].as_object_mut() {
                for provider in providers.values_mut().filter(|p| is_agy_provider(p)) {
                    provider["models"] = json!({});
                }
            }
        }
        Ok(config)
    }
}

pub fn process_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedModel {
    pub provider: String,
    pub command_code: bool,
    /// 本地订阅反代来源；不是密钥，不允许通过模型 options 改写目标地址。
    pub local_auth: Option<String>,
    pub id: String,
    pub api: String,
    pub base_url: String,
    pub headers: Map<String, Value>,
    pub reasoning: bool,
    pub thinking_format: Option<String>,
    pub max_tokens_field: &'static str,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub service_tier: Option<String>,
    /// 采样/推理开关等可选参数统一写在 options（model 覆盖 provider）；非内置键
    /// 原样透传进请求体顶层。采样参数按 variant > model.options > provider.options。
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    /// 当前模型是否声明支持图片输入；旧会话中的图片对 text-only 模型应降级为占位文本。
    pub supports_images: bool,
    pub input_modalities: Vec<String>,
    /// deepseek 等要求 assistant 消息回传 reasoning_content。
    pub requires_reasoning_content: bool,
    /// 非官方 OpenAI 兼容代理默认发送会话亲和头，提高前缀缓存命中。
    pub session_affinity_headers: bool,
    pub session_affinity_format: String,
    /// 官方 OpenAI 或显式开启时支持 24h 长缓存保持。
    pub supports_long_cache_retention: bool,
    /// 该 provider 绕开系统代理直连，并按实测选一条边缘 IP（`options.autoRoute`）。
    pub auto_route: bool,
    /// 控制思考强度的协议字段。deepseek/zai 发 thinking.type；GLM-5.2+ / deepseek 同时发
    /// reasoning_effort。端点不支持时可用 options.supportsReasoningEffort 关掉。
    pub supports_reasoning_effort: bool,
    /// 强制思考模型不能发送 disabled / none（标题与补全请求也必须遵守）。
    pub supports_thinking_toggle: bool,
    /// 是否下发 thinking.clear_thinking（控制服务端是否抹掉历史 reasoning_content）。
    /// None 表示不下发、由端点默认值决定（GLM 标准端点默认 true=清除）；
    /// Some(false) 开启 Preserved Thinking，需同时回传 reasoning_content。
    pub clear_thinking: Option<bool>,
    /// options 里非内置键原样透传进请求体顶层（model.options 覆盖 provider.options），
    /// 厂商特有字段（tool_stream、thinking_budget、preserve_thinking 等）无需逐个接线。
    pub extra_options: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub model: ResolvedModel,
    pub api_key: String,
    pub thinking_level: Option<String>,
}

fn variant_label(variant: &str) -> String {
    match variant {
        "none" => "None".into(),
        "minimal" => "Minimal".into(),
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "XHigh".into(),
        "max" => "Max".into(),
        "niu-m" => "Epic".into(),
        "legend" => "Legend".into(),
        other => other.into(),
    }
}

pub(super) fn is_deepseek_flash(model_id: &str) -> bool {
    let id = model_id.to_ascii_lowercase();
    id.contains("deepseek") && id.contains("flash")
}

pub(super) fn boosted_effort(level: &str) -> Option<&'static str> {
    match level {
        // 牛N/L/H 已并入 Epic/Legend，旧会话保存的档位仍按原强度发送。
        "niu-n" => Some("none"),
        "niu-l" => Some("low"),
        "niu-h" => Some("high"),
        "niu-m" | "legend" | "niubi" => Some("max"), // niubi 是更早的档位名。
        _ => None,
    }
}

pub(super) fn is_model_config(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.is_empty()
        || [
            "name",
            "reasoning",
            "modalities",
            "limit",
            "fieldSources",
            "providerOutputCap",
            "providerContextCap",
            "options",
            "variants",
            "api",
        ]
        .iter()
        .any(|key| object.contains_key(*key))
}

fn collect_model_entries<'a>(
    models: &'a Map<String, Value>,
    prefix: &str,
    out: &mut Vec<(String, &'a Value)>,
) {
    for (id, value) in models {
        let id = if prefix.is_empty() {
            id.clone()
        } else {
            format!("{prefix}/{id}")
        };
        if is_model_config(value) {
            out.push((id, value));
        } else if let Some(children) = value.as_object() {
            collect_model_entries(children, &id, out);
        }
    }
}

fn model_entries(provider: &Value) -> Vec<(String, &Value)> {
    let mut out = Vec::new();
    if let Some(models) = provider.get("models").and_then(Value::as_object) {
        collect_model_entries(models, "", &mut out);
    }
    out
}

fn model_by_id<'a>(provider: &'a Value, model_id: &str) -> Option<&'a Value> {
    let models = provider.get("models")?;
    if let Some(model) = models.get(model_id).filter(|value| is_model_config(value)) {
        return Some(model);
    }
    let model = model_id
        .split('/')
        .try_fold(models, |current, segment| current.get(segment))?;
    is_model_config(model).then_some(model)
}

/// provider.modelFilter：关键词（不分大小写、子串匹配、任一命中即保留）；仅影响选择器展示，已选模型照常可用。
fn model_filter(provider: &Value) -> Vec<String> {
    provider.get("modelFilter").and_then(Value::as_array).into_iter().flatten()
        .filter_map(Value::as_str).map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty()).collect()
}

pub(crate) fn validate_context_rules(config: &Value) -> Result<(), String> {
    let Some(providers) = config.get("provider").and_then(Value::as_object) else { return Ok(()) };
    for (id, provider) in providers {
        let Some(rules) = provider.get("contextRules") else { continue };
        let rules = rules.as_array().ok_or_else(|| format!("Provider {id} 的 contextRules 必须是数组"))?;
        for (index, rule) in rules.iter().enumerate() {
            if !rule.as_object().is_some_and(|r| r.keys().all(|key| matches!(key.as_str(), "keyword" | "context")))
                || !rule["keyword"].as_str().is_some_and(|s| !s.trim().is_empty())
                || !rule["context"].as_u64().is_some_and(|n| n > 0 && n <= 9_007_199_254_740_991)
            {
                return Err(format!("Provider {id} 的上下文规则 {} 须只包含非空 keyword 和正整数 context（tokens）", index + 1));
            }
        }
    }
    Ok(())
}

/// 只改运行时展开的模型，不写回目录缓存；手填上下文始终优先。
pub(super) fn apply_context_rules(provider: &mut Value, explicit: &Map<String, Value>) {
    let Some(rules) = provider.get("contextRules").and_then(Value::as_array).filter(|r| !r.is_empty()).cloned() else { return };
    let explicit = json!({ "models": explicit });
    fn apply(models: &mut Value, prefix: &str, explicit: &Value, rules: &[Value]) {
        let Some(models) = models.as_object_mut() else { return };
        for (id, model) in models {
            let id = if prefix.is_empty() { id.clone() } else { format!("{prefix}/{id}") };
            if !is_model_config(model) {
                apply(model, &id, explicit, rules);
                continue;
            }
            if model_by_id(explicit, &id).and_then(|m| m.pointer("/limit/context")).and_then(Value::as_u64).is_some_and(|n| n > 0) {
                continue;
            }
            let id = id.to_lowercase();
            let name = model["name"].as_str().unwrap_or("").to_lowercase();
            if let Some(rule) = rules.iter().find(|rule| rule["keyword"].as_str().is_some_and(|word| {
                let word = word.trim().to_lowercase();
                !word.is_empty() && (id.contains(&word) || name.contains(&word))
            })) {
                if !model["limit"].is_object() { model["limit"] = json!({}); }
                model["limit"]["context"] = rule["context"].clone();
            }
        }
    }
    if let Some(models) = provider.get_mut("models") { apply(models, "", &explicit, &rules); }
}

// Named presets may have arbitrary names. Standard effort labels, however,
// promise that exact level to a Bot and must agree with the resolved wire option.
pub(crate) fn bot_effort_matches(variant: &str, level: Option<&str>, supports_effort: bool) -> bool {
    match variant {
        "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" => {
            supports_effort && level == Some(variant)
        }
        "none" | "off" => matches!(level, Some("none" | "off")),
        _ => true,
    }
}

fn effort_rank(effort: &str) -> usize {
    super::backend_migration::EFFORTS
        .iter()
        .position(|&e| e == effort)
        .unwrap_or(super::backend_migration::EFFORTS.len())
}

fn strip_known_vendor_prefix(id: &str) -> &str {
    let Some((prefix, rest)) = id.split_once('/') else {
        return id;
    };
    if rest.is_empty() {
        return id;
    }
    if matches!(
        prefix.to_ascii_lowercase().as_str(),
        "openai"
            | "anthropic"
            | "deepseek"
            | "deepseek-ai"
            | "google"
            | "xai"
            | "x-ai"
            | "zhipuai"
            | "zai"
            | "z-ai"
            | "thudm"
            | "moonshotai"
            | "moonshotai-cn"
            | "moonshot"
            | "kimi"
            | "alibaba"
            | "alibaba-cn"
            | "qwen"
            | "minimax"
            | "minimax-cn"
            | "minimaxai"
    ) {
        rest
    } else {
        id
    }
}

fn is_dated_or_latest_id(id: &str) -> bool {
    super::presets::strip_date_snapshot_suffix(id).is_some()
        || (id.len() > 7 && id[id.len() - 7..].eq_ignore_ascii_case("-latest"))
}

fn canonical_provider_model_key(id: &str) -> String {
    let stripped = strip_known_vendor_prefix(id);
    let base = if stripped.len() > 7 && stripped[stripped.len() - 7..].eq_ignore_ascii_case("-latest") {
        &stripped[..stripped.len() - 7]
    } else {
        super::presets::strip_date_snapshot_suffix(stripped).unwrap_or(stripped)
    };
    base.chars()
        .map(|c| match c {
            '_' | '.' => '-',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

fn norm_model_display_name(name: &str) -> String {
    name.to_lowercase()
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn explicit_human_name<'a>(id: &str, model: &'a Value) -> Option<&'a str> {
    model
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(id))
}

fn merge_duplicate_model_value(winner: &mut Value, other: &Value, prefer_other: bool, same_id:bool) {
    let (Some(win_obj), Some(other_obj)) = (winner.as_object_mut(), other.as_object()) else {
        return;
    };
    for (key, val) in other_obj {
        if !same_id && matches!(key.as_str(),"limit"|"providerOutputCap"|"providerContextCap") { continue; }
        match win_obj.get_mut(key) {
            None => {
                win_obj.insert(key.clone(), val.clone());
            }
            Some(existing) => {
                if let (Some(dst), Some(src)) = (existing.as_object_mut(), val.as_object()) {
                    for (sub_k, sub_v) in src {
                        if prefer_other || !dst.contains_key(sub_k) {
                            dst.insert(sub_k.clone(), sub_v.clone());
                        }
                    }
                } else if prefer_other {
                    *existing = val.clone();
                }
            }
        }
    }
}

fn deduped_model_entries(
    provider_id: &str,
    provider: &Value,
    selected_base: Option<&str>,
) -> Vec<(String, Value)> {
    // 1. 先合并完全相同 ID（如同时存在嵌套树与平铺键）的条目，后写覆盖前写并补齐缺失字段。
    let mut exact: Vec<(String, Value)> = Vec::new();
    for (id, val) in model_entries(provider) {
        if let Some((_, existing)) = exact.iter_mut().find(|(eid, _)| eid == &id) {
            merge_duplicate_model_value(existing, val, true, true);
        } else {
            exact.push((id, val.clone()));
        }
    }

    if is_agy_provider(provider) { return exact; }
    let entry_score = |id: &str, model: &Value| -> (bool, bool, bool, bool, bool, bool, usize, u64) {
        let full = format!("{provider_id}/{id}");
        let is_selected = selected_base.is_some_and(|sel| sel == full);
        let not_local_alias = model.get("localModel").is_none();
        let has_human_name = explicit_human_name(id, model).is_some();
        let is_undated = !is_dated_or_latest_id(id);
        let is_unprefixed = !id.contains('/');
        let variant_count = model
            .get("variants")
            .and_then(Value::as_object)
            .map_or(0, Map::len);
        let output_limit = model
            .pointer("/limit/output")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        (
            is_selected,
            model["explicitModel"]==true,
            not_local_alias,
            has_human_name,
            is_undated,
            is_unprefixed,
            variant_count,
            output_limit,
        )
    };

    let are_same_provider_duplicates = |id_a: &str, model_a: &Value, id_b: &str, model_b: &Value| -> bool {
        if matches!(id_a, "codebuddy" | "workbuddy") || matches!(id_b, "codebuddy" | "workbuddy") {
            return false;
        }
        if id_a.eq_ignore_ascii_case(id_b) {
            return true;
        }
        let ctx_a = model_a.pointer("/limit/context").and_then(Value::as_u64).unwrap_or(200_000);
        let ctx_b = model_b.pointer("/limit/context").and_then(Value::as_u64).unwrap_or(200_000);
        let disp_a = norm_model_display_name(model_a.get("name").and_then(Value::as_str).unwrap_or(id_a));
        let disp_b = norm_model_display_name(model_b.get("name").and_then(Value::as_str).unwrap_or(id_b));
        if (model_a.get("localModel").and_then(Value::as_str) == Some(id_b)
            || model_b.get("localModel").and_then(Value::as_str) == Some(id_a))
            && ctx_a == ctx_b
            && disp_a == disp_b
        {
            return true;
        }
        if canonical_provider_model_key(id_a) != canonical_provider_model_key(id_b) {
            return false;
        }
        match (explicit_human_name(id_a, model_a), explicit_human_name(id_b, model_b)) {
            (Some(na), Some(nb)) => norm_model_display_name(na) == norm_model_display_name(nb),
            (Some(_), None) | (None, Some(_)) => is_dated_or_latest_id(id_a) != is_dated_or_latest_id(id_b),
            (None, None) => false,
        }
    };

    // 2. 合并同一 provider 下的滚动别名与日期快照/厂商前缀别名（如 deepseek-v4.1-flash 与 deepseek-v4.1-flash-1214）。
    let mut out: Vec<(String, Value)> = Vec::new();
    for (id, model) in exact {
        if let Some((existing_id, existing_model)) = out
            .iter_mut()
            .find(|(eid, emodel)| are_same_provider_duplicates(eid, emodel, &id, &model))
        {
            if entry_score(&id, &model) > entry_score(existing_id, existing_model) {
                let mut next = model;
                merge_duplicate_model_value(&mut next, existing_model, false, false);
                *existing_id = id;
                *existing_model = next;
            } else {
                merge_duplicate_model_value(existing_model, &model, false, false);
            }
        } else {
            out.push((id, model));
        }
    }
    // 3. 同一 provider 下 `-paid` 付费规格与基础规格同名时（含旧缓存），补齐 ` (Paid)` 区分而非合并删除。
    let base_names: std::collections::HashMap<String, String> = out
        .iter()
        .filter_map(|(id, m)| {
            m.get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(|n| (id.to_ascii_lowercase(), n.to_string()))
        })
        .collect();
    for (id, model) in &mut out {
        let Some(base_id) = id.strip_suffix("-paid") else { continue };
        let Some(base_name) = base_names.get(&base_id.to_ascii_lowercase()) else { continue };
        let paid_name = model.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
        if !paid_name.is_empty()
            && paid_name.eq_ignore_ascii_case(base_name)
            && !paid_name.to_ascii_lowercase().contains("paid")
        {
            model["name"] = json!(format!("{paid_name} (Paid)"));
        }
    }
    out
}

/// 模型选择器枚举，与 alkaidModelOptions 输出保持一致。
fn effective_capacity(model: &Value, field: &str, cap_key: &str, fallback: u64) -> u64 {
    // The expanded limit is the field's explicit override, rule or directory
    // value. The same model/connection's observed endpoint cap is the fallback
    // for a missing field, as well as the upper bound on any known value.
    let cap = super::presets::output_tokens(&model[cap_key]);
    super::presets::output_tokens(&model["limit"][field])
        .or(cap).unwrap_or(fallback).min(cap.unwrap_or(u64::MAX))
}

pub fn model_options(config: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(providers) = config.get("provider").and_then(Value::as_object) else {
        return out;
    };
    let selected_base = config
        .get("model")
        .and_then(Value::as_str)
        .map(|s| s.split_once("/variant/").map_or(s, |(base, _)| base));
    let mut seen_values = std::collections::HashSet::new();
    for (provider_id, provider) in providers {
        let agy = is_agy_provider(provider);
        let filter = model_filter(provider);
        for (model_id, model) in deduped_model_entries(provider_id, provider, selected_base) {
            if !filter.is_empty() && !filter.iter().any(|k| model_id.to_lowercase().contains(k) || model.get("name").and_then(Value::as_str).is_some_and(|n| n.to_lowercase().contains(k))) {
                continue;
            }
            let model_name = model
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(&model_id);
            let value = format!("{provider_id}/{model_id}");
            let provider_name = provider.get("name").and_then(Value::as_str).unwrap_or(provider_id);
            let name = format!("{provider_name} / {model_name}");
            let supports_images = model
                .pointer("/modalities/input")
                .and_then(Value::as_array)
                .map(|input| input.iter().any(|v| v.as_str() == Some("image")))
                .unwrap_or(false);
            let context_window = effective_capacity(&model, "context", "providerContextCap", 200_000);
            let meta = json!({
                "codex.ai/supportsImages": supports_images,
                "contextWindow": context_window,
                // Display components only. Names may contain either UI separator; native IDs remain opaque.
                "nova.ai/pickerProvider": provider_name,
                "nova.ai/pickerModel": model_name,
                "nova.ai/nativeAcp": agy,
                "nova.ai/defaultReasoningEffort": model.pointer("/options/reasoningEffort")
                    .or_else(|| provider.pointer("/options/reasoningEffort"))
                    .and_then(Value::as_str).unwrap_or(""),
            });
            let mut variants: Vec<(&String, &Value)> = model
                .get("variants")
                .and_then(Value::as_object)
                .map(|v| v.iter().collect())
                .unwrap_or_default();
            variants.sort_by(|(a, _), (b, _)| effort_rank(a).cmp(&effort_rank(b)).then_with(|| a.cmp(b)));
            if variants.is_empty() {
                if seen_values.insert(if agy { value.clone() } else { value.to_ascii_lowercase() }) {
                    out.push(json!({ "value": value, "name": name, "_meta": meta }));
                }
            } else {
                let mut seen_efforts = std::collections::HashSet::new();
                for (variant, variant_config) in variants {
                    if !agy && is_deepseek_flash(&model_id) && boosted_effort(variant).is_some() { continue; }
                    if !seen_efforts.insert(variant.to_ascii_lowercase()) { continue; }
                    let label = variant_config
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| variant_label(variant));
                    let mut meta = meta.clone();
                    let level = variant_config.get("reasoningEffort").and_then(Value::as_str)
                        .or_else(|| meta["nova.ai/defaultReasoningEffort"].as_str());
                    let supported = compat_flag(&model, provider, "supportsReasoningEffort").unwrap_or(true);
                    if !bot_effort_matches(variant, level, supported) {
                        meta["nova.ai/botUnavailable"] = json!(true);
                    }
                    let option_value = format!("{value}/variant/{variant}");
                    if seen_values.insert(if agy { option_value.clone() } else { option_value.to_ascii_lowercase() }) {
                        out.push(json!({
                            "value": option_value,
                            "name": format!("{name} · {label}"),
                            "_meta": meta,
                        }));
                    }
                }
            }
            // Epic / Legend = max 档 + 牛提示词（Legend 另外无条件开放并行分身），只在能落到 max 的 DeepSeek Flash 上出现。
            if !agy && is_deepseek_flash(&model_id) {
                for variant in ["niu-m", "legend"] {
                    let option_value = format!("{value}/variant/{variant}");
                    if seen_values.insert(option_value.to_ascii_lowercase()) {
                        out.push(json!({
                            "value": option_value,
                            "name": format!("{name} · {}", variant_label(variant)),
                            "_meta": meta,
                        }));
                    }
                }
            }
        }
    }
    out
}

pub fn default_model(config: &Value) -> Result<String, String> {
    let options = model_options(config);
    let has = |value: &str| {
        options
            .iter()
            .any(|option| option.get("value").and_then(Value::as_str) == Some(value))
    };
    let mut selection = config
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(current) = selection.clone() {
        if !has(&current) {
            // An explicitly selected native account/model must not silently route work to an
            // unrelated HTTP provider if its catalog is unavailable or changes after sign-in.
            let native = current.split_once('/').and_then(|(id, _)| config["provider"].get(id)).is_some_and(is_agy_provider);
            if native { return Err("当前 AGY ACP 模型不可用，请检查选中的账号、获取模型并重新选择。".into()); }
            // 兼容旧配置：model 无 variant 后缀时按 options.reasoningEffort 补全。
            let (provider_id, model_id) = current.split_once('/').unwrap_or((&current, ""));
            let effort = config
                .get("provider")
                .and_then(|providers| providers.get(provider_id))
                .and_then(|provider| model_by_id(provider, model_id))
                .and_then(|model| model.pointer("/options/reasoningEffort"))
                .and_then(Value::as_str);
            selection = effort
                .map(|effort| format!("{current}/variant/{effort}"))
                .filter(|candidate| has(candidate))
                // 自动获取的模型新增档位后仍选同一模型，避免退回整个列表的第一个；有开启思考的档位时不默认落到 none。
                .or_else(|| {
                    let prefix = format!("{current}/variant/");
                    options
                        .iter()
                        .filter_map(|option| option.get("value").and_then(Value::as_str))
                        .filter(|value| value.starts_with(&prefix))
                        .find(|value| !value.ends_with("/variant/none"))
                        .or_else(|| {
                            options
                                .iter()
                                .filter_map(|option| option.get("value").and_then(Value::as_str))
                                .find(|value| value.starts_with(&prefix))
                        })
                        .map(str::to_string)
                });
        }
    }
    let selection = selection
        .or_else(|| {
            options
                .first()
                .and_then(|option| option.get("value").and_then(Value::as_str))
                .map(str::to_string)
        })
        .ok_or_else(|| "Lyra 配置没有可用模型".to_string())?;
    Ok(selection)
}

/// Agy ACP is an explicit local provider; never infer it from a model alias.
pub(crate) fn is_agy_provider(provider: &Value) -> bool {
    provider["preset"] == "agy-acp" || provider["api"] == "agy-acp"
}

/// Native connection options are owned by the provider, never by a model/variant.
/// Exact types are checked before any catalog/worker operation, with no HTTP fallback.
pub(crate) fn agy_provider_options(provider: &Value) -> Result<Value, String> {
    if !is_agy_provider(provider)
        || ["preset", "api"].iter().any(|key| provider.get(*key)
            .is_some_and(|v| !matches!(v.as_str(), Some("" | "agy-acp")))) {
        return Err("AGY ACP Provider 的接入类型和协议必须一致".into());
    }
    let options = provider.get("options");
    if options.is_some_and(|v| !v.is_object()) { return Err("AGY ACP 连接选项必须为对象".into()); }
    let mut native = Map::new();
    for key in ["agyAccount", "agyProxyMode", "agyProxy", "agyBinary"] {
        if let Some(value) = options.and_then(|opts| opts.get(key)) {
            let value = value.as_str().ok_or("AGY ACP 连接选项必须为字符串")?.trim();
            if key == "agyProxyMode" && !matches!(value,"system"|"direct"|"manual"){return Err("AGY ACP 代理模式无效".into());}
            if key == "agyAccount" {
                if value.is_empty() || value.len() > 64 || !value.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
                    return Err("AGY ACP 账号标识无效".into());
                }
            }
            if !value.is_empty() { native.insert(key.into(), json!(value)); }
        }
    }
    native.entry("agyAccount").or_insert_with(|| json!("default"));
    Ok(Value::Object(native))
}

pub(crate) fn validate_agy_providers(config: &Value, root: &Path) -> Result<(), String> {
    for provider in config["provider"].as_object().into_iter().flat_map(|p| p.values()) {
        if !is_agy_provider(provider) { continue; }
        let options = agy_provider_options(provider)?;
        if super::agy_acp_provider::catalog_identity(root, &options).is_none() {
            return Err("AGY ACP 账号或连接配置无效".into());
        }
    }
    Ok(())
}

/// options 中被解析器消费、不应透传到请求体的内置键。
const RESERVED_OPTION_KEYS: &[&str] = &[
    "model",
    "baseURL",
    "baseUrl",
    "apiKey",
    "headers",
    "temperature",
    "top_p",
    "topP",
    "reasoningEffort",
    "serviceTier",
    "service_tier",
    "thinkingFormat",
    "thinking_format",
    "maxTokensField",
    "sendSessionAffinityHeaders",
    "requiresReasoningContentOnAssistantMessages",
    "supportsLongCacheRetention",
    "supportsReasoningEffort",
    "supportsThinkingToggle",
    "clearThinking",
    // 只影响我们怎么连（绕代理 / 钉边缘 IP），不是上游参数。
    "autoRoute",
    // 已废弃：Lyra 跟随系统代理；旧配置里的 proxy 忽略且不透传进请求体。
    "proxy",
    "agyAccount", "agyProxyMode", "agyProxy", "agyBinary",
    // 请求体的 tools 字段由实际启用的工具列表计算得出；放行会在无工具请求（如 Altair）时
    // 把 body["tools"] 覆盖成非数组值，被网关拒绝（"tools must be an array"）。
    "tools",
];

/// 解析自定义请求头：model.options.headers 逐键覆盖 provider.options.headers。
/// 值支持 {env:NAME} 占位符；数字/布尔按其字面文本发送；null 表示删除继承来的同名头。
pub fn resolve_headers(
    model: &Value,
    provider: &Value,
    env: &HashMap<String, String>,
) -> Result<Map<String, Value>, String> {
    let mut headers = Map::new();
    for scope in [
        provider.pointer("/options/headers"),
        model.pointer("/options/headers"),
    ]
    .into_iter()
    .flatten()
    {
        let Some(object) = scope.as_object() else {
            continue;
        };
        for (key, value) in object {
            match value {
                Value::Null => {
                    headers.remove(key);
                }
                Value::String(text) => {
                    headers.insert(key.clone(), json!(resolve_env_string(text, env)?));
                }
                Value::Bool(flag) => {
                    headers.insert(key.clone(), json!(flag.to_string()));
                }
                Value::Number(number) => {
                    headers.insert(key.clone(), json!(number.to_string()));
                }
                _ => {}
            }
        }
    }
    Ok(headers)
}

fn compat_flag(model: &Value, provider: &Value, key: &str) -> Option<bool> {
    // 只有 options 一处入口：model.options 覆盖 provider.options。
    [
        model.pointer(&format!("/options/{key}")),
        provider.pointer(&format!("/options/{key}")),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_bool)
}

/// 解析 provider/model[/variant/x] 选择，返回可直接发请求的目标模型。
pub fn resolve_model(
    config: &Value,
    selection: Option<&str>,
    env: &HashMap<String, String>,
) -> Result<Resolved, String> {
    let owned;
    let selection = match selection {
        Some(value) if value.contains('/') => value,
        Some(value) if !value.trim().is_empty() => {
            return Err("Lyra model 必须是 provider/model 格式".into());
        }
        _ => {
            owned = default_model(config)?;
            &owned
        }
    };
    let marker = "/variant/";
    let (base_selection, variant) = selection
        .rsplit_once(marker)
        .map(|(base, variant)| (base, Some(variant)))
        .unwrap_or((selection, None));
    let (provider_id, model_id) = base_selection
        .split_once('/')
        .ok_or_else(|| "Lyra model 必须是 provider/model 格式".to_string())?;
    if model_id.is_empty() {
        return Err("Lyra model 必须是 provider/model 格式".into());
    }
    let provider = config
        .get("provider")
        .and_then(|providers| providers.get(provider_id))
        .ok_or_else(|| format!("Lyra provider 不存在：{provider_id}"))?;
    let model = model_by_id(provider, model_id)
        .ok_or_else(|| format!("Lyra model 不存在：{base_selection}"))?;
    let agy = is_agy_provider(provider);
    let boosted = !agy && variant.and_then(boosted_effort).is_some() && is_deepseek_flash(model_id);
    if let Some(variant) = variant.filter(|_| !boosted) {
        if model
            .get("variants")
            .and_then(|variants| variants.get(variant))
            .is_none()
        {
            return Err(format!("Lyra model 不支持思考强度：{selection}"));
        }
    }
    let options = provider
        .get("options")
        .cloned()
        .unwrap_or_else(|| json!({}));
    // 模型可指定自己的 baseURL（团队中转按号池路径分流），覆盖 provider 的。
    let base_url = if agy { String::new() } else { resolve_env_string(
        model
            .pointer("/options/baseURL")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .or_else(|| options.get("baseURL").or_else(|| options.get("baseUrl")).and_then(Value::as_str))
            .unwrap_or_default(),
        env,
    )? };
    if !agy && base_url.is_empty() {
        return Err(format!("Lyra provider 缺少 options.baseURL：{provider_id}"));
    }
    let api_key = if agy { String::new() } else { resolve_env_string(
        options
            .get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        env,
    )? };
    let api = model_api(model, provider)?;
    if !matches!(
        api.as_str(),
        "openai-completions" | "openai-responses" | "anthropic-messages" | "codebuddy" | "agy-acp"
    ) {
        return Err(format!(
            "Lyra 暂不支持协议 {api}（仅 openai-completions / openai-responses / anthropic-messages / codebuddy / agy-acp）"
        ));
    }
    let variant_options = variant
        .and_then(|name| {
            model.get("variants").and_then(|variants| variants.get(if boosted { boosted_effort(name).unwrap() } else { name }))
        })
        .cloned()
        .unwrap_or(Value::Null);
    let service_tier = variant_options
        .get("serviceTier")
        .or_else(|| variant_options.get("service_tier"))
        .or_else(|| model.pointer("/options/serviceTier"))
        .or_else(|| model.pointer("/options/service_tier"))
        .or_else(|| provider.pointer("/options/serviceTier"))
        .or_else(|| provider.pointer("/options/service_tier"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty());
    // 采样参数：variant > model.options > provider.options，camel/snake 均可。
    fn sampling_number(
        variant_options: &Value,
        model: &Value,
        provider: &Value,
        camel: &str,
        snake: &str,
    ) -> Option<f64> {
        variant_options
            .get(camel)
            .or_else(|| variant_options.get(snake))
            .or_else(|| model.pointer(&format!("/options/{camel}")))
            .or_else(|| model.pointer(&format!("/options/{snake}")))
            .or_else(|| provider.pointer(&format!("/options/{camel}")))
            .or_else(|| provider.pointer(&format!("/options/{snake}")))
            .and_then(Value::as_f64)
    }
    let temperature = sampling_number(
        &variant_options,
        model,
        provider,
        "temperature",
        "temperature",
    );
    let top_p = sampling_number(&variant_options, model, provider, "topP", "top_p");
    let thinking_level = if boosted {
        variant.map(str::to_string)
    } else {
        variant_options.get("reasoningEffort").and_then(Value::as_str).map(str::to_string)
            .or_else(|| model.pointer("/options/reasoningEffort").or_else(|| provider.pointer("/options/reasoningEffort"))
                .and_then(Value::as_str).map(str::to_string))
    };
    let reasoning = boosted || model
        .get("reasoning")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            model
                .get("variants")
                .and_then(Value::as_object)
                .map(|variants| !variants.is_empty())
                .unwrap_or(false)
        });
    let headers = if agy { Map::new() } else { resolve_headers(model, provider, env)? };
    let url_lower = base_url.to_lowercase();
    let official_openai = url_lower.contains("api.openai.com");
    // 默认不注入会话亲和 header；仅 provider/model 显式声明时发送。
    // 自建 OpenAI 兼容代理可能错误地把这些 header 固定到失效上游，形成半开 SSE。
    let session_affinity_headers =
        compat_flag(model, provider, "sendSessionAffinityHeaders").unwrap_or(false);
    let id_lower = model_id.to_lowercase();
    let requires_reasoning_content = compat_flag(
        model,
        provider,
        "requiresReasoningContentOnAssistantMessages",
    )
    .unwrap_or(id_lower.contains("deepseek") || id_lower.contains("minimax"));
    let supports_long_cache_retention =
        compat_flag(model, provider, "supportsLongCacheRetention").unwrap_or(official_openai);
    let auto_route = !agy && compat_flag(model, provider, "autoRoute").unwrap_or(false);
    let thinking_format = detect_thinking_format(provider_id, &base_url, model, provider);
    // deepseek / zai 在 thinking.type 之外同时发 reasoning_effort 控制思考深度
    // （GLM-5.2+ 已支持，可用 options.supportsReasoningEffort 显式关闭）。
    let supports_reasoning_effort =
        compat_flag(model, provider, "supportsReasoningEffort").unwrap_or(true);
    // 三态：不下发（沿用端点默认）/ 强制清除 / 强制保留（Preserved Thinking）。
    // GLM 标准端点默认清除、Coding Plan 端点默认保留，因此默认保持沉默交给端点。
    let clear_thinking = compat_flag(model, provider, "clearThinking");
    // options 里的非内置键原样透传进请求体顶层（厂商特有字段如 tool_stream、
    // thinking_budget、preserve_thinking 无需逐个接线）；model.options 覆盖 provider.options。
    let mut extra_options = Map::new();
    for scope in [
        Some(&options),
        model.get("options"),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(object) = scope.as_object() {
            for (key, value) in object {
                if !RESERVED_OPTION_KEYS.contains(&key.as_str()) {
                    extra_options.insert(key.clone(), value.clone());
                }
            }
        }
    }
    if agy {
        extra_options = agy_provider_options(provider)?.as_object().cloned().unwrap_or_default();
        // Preserve a configured model context ceiling when the actual CLI
        // subsequently reports its model window. This internal key is not a
        // connection option, never sent to another provider.
        if let Some(limit)=super::presets::output_tokens(&model["limit"]["context"]) {
            extra_options.insert("novaAgyContextBudget".into(),json!(limit));
        }
    }
    // clear_thinking 清除先前轮次，不免除当前工具调用链的 reasoning_content 回传要求。
    let requires_reasoning_content = requires_reasoning_content || clear_thinking == Some(false);
    let relay_preset = model["relayPreset"].as_str().or_else(|| provider["relayPreset"].as_str());
    Ok(Resolved {
        model: ResolvedModel {
            provider: provider_id.to_string(),
            command_code: matches!(provider["preset"].as_str(), Some("commandcode"))
                || (provider["preset"] == "server-support"
                    && matches!(relay_preset, None | Some("" | "commandcode"))),
            local_auth: if agy { None } else { provider["localAuth"].as_str().map(str::to_string) },
            id: if agy { model_id.to_string() } else if provider["localAuth"] == "claude-code" {
                model["localModel"].as_str().unwrap_or(model_id).to_string()
            } else {
                model["relayModel"].as_str().unwrap_or(model_id).to_string()
            },
            api,
            thinking_format,
            max_tokens_field: detect_max_tokens_field(&base_url, model, provider),
            base_url,
            headers,
            reasoning,
            context_window: effective_capacity(model, "context", "providerContextCap", 200_000),
            max_output_tokens: effective_capacity(model, "output", "providerOutputCap", 32_000),
            service_tier,
            temperature,
            top_p,
            input_modalities: model.pointer("/modalities/input").and_then(Value::as_array)
                .into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
            supports_images: model
                .pointer("/modalities/input")
                .and_then(Value::as_array)
                .is_some_and(|input| input.iter().any(|value| value.as_str() == Some("image"))),
            requires_reasoning_content,
            session_affinity_headers,
            session_affinity_format: if url_lower.contains("openrouter") {
                "openrouter".into()
            } else {
                "openai".into()
            },
            supports_long_cache_retention,
            auto_route,
            supports_reasoning_effort,
            supports_thinking_toggle: compat_flag(model, provider, "supportsThinkingToggle").unwrap_or(true),
            clear_thinking,
            extra_options,
        },
        api_key,
        thinking_level,
    })
}

/// 把配置中的 {env:NAME} 占位符解析为字面量。
pub fn resolve_config_env(value: &Value, env: &HashMap<String, String>) -> Result<Value, String> {
    match value {
        Value::String(text) => Ok(json!(resolve_env_string(text, env)?)),
        Value::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|item| resolve_config_env(item, env))
                .collect::<Result<Vec<_>, _>>()?,
        )),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, item) in map {
                out.insert(key.clone(), resolve_config_env(item, env)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_openai_proxy_defaults_match_legacy_pi() {
        let config = json!({
            "provider": {
                "custom": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": { "baseURL": "http://127.0.0.1:8317/v1", "apiKey": "key" },
                    "models": {
                        "gpt": {
                            "reasoning": true,
                            "variants": { "medium": { "reasoningEffort": "medium" } }
                        }
                    }
                }
            }
        });
        let resolved =
            resolve_model(&config, Some("custom/gpt/variant/medium"), &HashMap::new()).unwrap();
        assert_eq!(resolved.model.max_tokens_field, "max_completion_tokens");
        assert!(!resolved.model.session_affinity_headers);
    }

    #[test]
    fn sampling_params_resolve_variant_over_model_over_provider() {
        let config = json!({
            "provider": {
                "custom": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": {
                        "baseURL": "http://127.0.0.1:8317/v1",
                        "apiKey": "key",
                        "temperature": 1,
                        "top_p": 0.9
                    },
                    "models": {
                        "gpt": {
                            "options": { "topP": 0.95 },
                            "variants": {
                                "medium": { "reasoningEffort": "medium", "temperature": 0.2 }
                            }
                        }
                    }
                }
            }
        });
        let base = resolve_model(&config, Some("custom/gpt"), &HashMap::new()).unwrap();
        assert_eq!(base.model.temperature, Some(1.0));
        assert_eq!(base.model.top_p, Some(0.95));
        let variant =
            resolve_model(&config, Some("custom/gpt/variant/medium"), &HashMap::new()).unwrap();
        assert_eq!(variant.model.temperature, Some(0.2));
        assert_eq!(variant.model.top_p, Some(0.95));
    }

    #[test]
    fn epic_and_legend_variants_are_only_added_for_deepseek_flash_and_preserve_max() {
        for provider_id in ["custom", "deepseek"] {
            for (id, eligible) in [
                ("deepseek-v4-flash", true), ("vendor/DEEPSEEK-V4-FLASH-fast", true),
                ("deepseek-v4-pro", false), ("deepseek-chat", false), ("gemini-flash", false), ("gpt-4.1", false),
            ] {
                let base = format!("{provider_id}/{id}");
                let mut config = json!({"model":base,"provider":{}});
                config["provider"][provider_id] = json!({
                    "api":"openai-completions",
                    "options":{"baseURL":"https://relay.example/v1","apiKey":"key"},
                    "models":{(id):{"name":"Test Model","options":{"reasoningEffort":"max"},"variants":{
                        "high":{"reasoningEffort":"high"}, "max":{"reasoningEffort":"max","temperature":0.4}
                    }}}
                });
                let selection = format!("{base}/variant/niubi");
                let options = model_options(&config);
                let boosts: Vec<_> = options.iter().filter(|option| option["value"] == selection).collect();
                assert!(boosts.is_empty(), "legacy mode must not appear: {base}");
                for (variant, label) in [("niu-m", "Epic"), ("legend", "Legend")] {
                    let choice = format!("{base}/variant/{variant}");
                    assert_eq!(options.iter().filter(|o| o["value"] == choice && o["name"].as_str().unwrap().ends_with(&format!(" · {label}"))).count(), usize::from(eligible));
                }
                let choice = format!("{base}/variant/niu-m");
                let resolved = resolve_model(&config, Some(&choice), &HashMap::new());
                if eligible { assert_eq!(resolved.unwrap().thinking_level.as_deref(), Some("niu-m")); }
                else { assert!(resolved.is_err()); }
                assert_eq!(default_model(&config).unwrap(), format!("{base}/variant/max"));
                let max = resolve_model(&config, Some(&format!("{base}/variant/max")), &HashMap::new()).unwrap();
                assert_eq!(max.thinking_level.as_deref(), Some("max"));
                let boost = resolve_model(&config, Some(&selection), &HashMap::new());
                if eligible {
                    let boost = boost.unwrap();
                    assert_eq!(boost.thinking_level.as_deref(), Some("niubi"));
                    assert_eq!(boost.model, max.model);
                    assert_eq!(boost.model.temperature, Some(0.4));
                } else {
                    assert!(boost.unwrap_err().contains("不支持思考强度"));
                }
                let legend = resolve_model(&config, Some(&format!("{base}/variant/legend")), &HashMap::new());
                if eligible {
                    let legend = legend.unwrap();
                    assert_eq!(legend.thinking_level.as_deref(), Some("legend"));
                    assert_eq!(legend.model, max.model, "Legend 与 Epic 同档，只换标签");
                } else {
                    assert!(legend.unwrap_err().contains("不支持思考强度"));
                }
            }
        }
        let config = json!({"model":"p/deepseek-flash","provider":{"p":{
            "api":"openai-completions","options":{"baseURL":"https://relay.example/v1"}, "models":{"deepseek-flash":{}}
        }}});
        assert_eq!(default_model(&config).unwrap(), "p/deepseek-flash");
        let boost = resolve_model(&config, Some("p/deepseek-flash/variant/niu-m"), &HashMap::new()).unwrap();
        assert_eq!(boost.thinking_level.as_deref(), Some("niu-m"));
        assert!(boost.model.reasoning);
    }

    #[test]
    fn model_ids_with_slashes_are_listed_and_resolved() {
        let config = json!({
            "model": "custom/qwen/qwen3.8-flash",
            "provider": {
                "custom": {
                    "name": "Command Code GOAT",
                    "npm": "@ai-sdk/openai-compatible",
                    "options": { "baseURL": "http://127.0.0.1:8317/v1", "apiKey": "key", "reasoningEffort": "high" },
                    "models": {
                        "qwen": {
                            "qwen3.8-flash": {
                                "name": "Qwen/Qwen 3.8 Flash",
                                "options": { "reasoningEffort": "max" },
                                "variants": {
                                    "high": { "reasoningEffort": "high" },
                                    "max": { "reasoningEffort": "max" }
                                }
                            }
                        }
                    }
                }
            }
        });

        assert_eq!(
            default_model(&config).unwrap(),
            "custom/qwen/qwen3.8-flash/variant/max"
        );
        assert!(model_options(&config).iter().any(|option| {
            option.get("value").and_then(Value::as_str)
                == Some("custom/qwen/qwen3.8-flash/variant/max")
                && option.get("name").and_then(Value::as_str)
                    == Some("Command Code GOAT / Qwen/Qwen 3.8 Flash · Max")
        }));
        let resolved = resolve_model(&config, None, &HashMap::new()).unwrap();
        assert_eq!(resolved.model.id, "qwen/qwen3.8-flash");
        assert_eq!(resolved.thinking_level.as_deref(), Some("max"));
        assert!(model_options(&config).iter().all(|option| {
            option["_meta"]["nova.ai/defaultReasoningEffort"] == "max"
        }));
        let mut inherited = config.clone();
        inherited["provider"]["custom"]["models"]["qwen"]["qwen3.8-flash"]["options"] = json!({});
        assert!(model_options(&inherited).iter().all(|option| {
            option["_meta"]["nova.ai/defaultReasoningEffort"] == "high"
        }));
        inherited["provider"]["custom"]["options"].as_object_mut().unwrap().remove("reasoningEffort");
        assert!(model_options(&inherited).iter().all(|option| {
            option["_meta"]["nova.ai/defaultReasoningEffort"] == ""
        }));
    }

    #[test]
    fn effective_remote_capacity_is_independent_and_selector_matches_resolution() {
        for (row, context, output) in [
            (json!({"providerContextCap":1048000,"providerOutputCap":64000}),1048000,64000),
            (json!({"limit":{"context":1048576,"output":1048576},"providerContextCap":1048000,"providerOutputCap":32000}),1048000,32000),
            (json!({"limit":{"context":64000},"providerContextCap":1048000,"providerOutputCap":64000}),64000,64000),
            (json!({"limit":{"output":16000},"providerContextCap":1048000,"providerOutputCap":64000}),1048000,16000),
            (json!({"limit":{"context":0,"output":-1},"providerContextCap":"1048000","providerOutputCap":"64000"}),1048000,64000),
            (json!({"providerContextCap":12000}),12000,32000),
            (json!({"providerOutputCap":16000}),200000,16000),
            (json!({"providerContextCap":9007199254740992_u64,"providerOutputCap":1.5}),200000,32000),
            (json!({}),200000,32000),
        ] {
            let cfg = json!({"provider":{"remote":{"api":"openai-completions",
                "options":{"baseURL":"https://example.invalid/v1"},"models":{"m":row}}}});
            let resolved = resolve_model(&cfg,Some("remote/m"),&Default::default()).unwrap();
            assert_eq!(resolved.model.context_window,context);
            assert_eq!(resolved.model.max_output_tokens,output);
            assert_eq!(model_options(&cfg)[0]["_meta"]["contextWindow"],context);
        }
    }

    #[test]
    fn context_rules_validate_before_loading_or_saving() {
        for rules in [
            json!(null), json!({}), json!("haiku"), json!([null]), json!([{}]),
            json!([{ "keyword": " ", "context": 100000 }]),
            json!([{ "keyword": 1, "context": 100000 }]),
            json!([{ "keyword": "haiku", "context": "100k" }]),
            json!([{ "keyword": "haiku", "context": 0 }]),
            json!([{ "keyword": "haiku", "context": -1 }]),
            json!([{ "keyword": "haiku", "context": 1.5 }]),
            json!([{ "keyword": "haiku", "context": 9_007_199_254_740_992_u64 }]),
            json!([{ "keyword": "haiku", "context": 100000, "unknown": true }]),
        ] {
            assert!(validate_context_rules(&json!({ "provider": { "p": { "contextRules": rules } } })).is_err());
        }
        for rules in [json!([]), json!([{ "keyword": " HAIKU ", "context": 100000 }]), json!([{ "keyword": "x", "context": 1 }])] {
            assert!(validate_context_rules(&json!({ "provider": { "p": { "contextRules": rules } } })).is_ok());
        }
        assert!(validate_context_rules(&json!({ "provider": { "p": {} } })).is_ok());
    }

    #[test]
    fn model_filter_keeps_matching_models_case_insensitively() {
        let mut config = json!({ "provider": { "p": {
            "options": { "baseURL": "http://x" },
            "models": { "GPT-5": {}, "claude-opus": { "name": "Opus" }, "gemini": {} }
        } } });
        let values = |c: &Value| model_options(c).iter().map(|o| o["value"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(values(&config).len(), 3);
        config["provider"]["p"]["modelFilter"] = json!(["gpt", " OPUS ", ""]);
        let mut kept = values(&config);
        kept.sort();
        assert_eq!(kept, ["p/GPT-5", "p/claude-opus"]);
        config["provider"]["p"]["modelFilter"] = json!([]);
        assert_eq!(values(&config).len(), 3);
    }

    #[test]
    fn explicit_proxy_compat_overrides_pi_defaults() {
        let config = json!({
            "provider": {
                "custom": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": {
                        "baseURL": "http://127.0.0.1:8317/v1",
                        "apiKey": "key",
                        "maxTokensField": "max_tokens",
                        "sendSessionAffinityHeaders": true,
                        "clearThinking": true
                    },
                    "models": { "gpt": {} }
                }
            }
        });
        let resolved = resolve_model(&config, Some("custom/gpt"), &HashMap::new()).unwrap();
        assert_eq!(resolved.model.max_tokens_field, "max_tokens");
        assert!(resolved.model.session_affinity_headers);
        assert_eq!(resolved.model.clear_thinking, Some(true));
    }

    #[test]
    fn legacy_proxy_option_is_ignored_and_not_forwarded() {
        let config = json!({
            "provider": {
                "custom": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": { "baseURL": "http://127.0.0.1:8317/v1", "apiKey": "key", "proxy": "http://127.0.0.1:10808" },
                    "models": { "m": { "options": { "proxy": "{env:UNSET_LYRA_TEST_PROXY}" } } }
                }
            }
        });
        let resolved = resolve_model(&config, Some("custom/m"), &HashMap::new()).unwrap();
        assert!(!resolved.model.extra_options.contains_key("proxy"));
    }

    #[test]
    fn custom_headers_merge_model_over_provider() {
        let config = json!({
            "provider": {
                "custom": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": {
                        "baseURL": "http://127.0.0.1:8317/v1",
                        "apiKey": "key",
                        "headers": {
                            "x-opencode-session": "{env:LYRA_TEST_SESSION}",
                            "x-shared": "provider",
                            "x-dropped": "gone"
                        }
                    },
                    "models": {
                        "inherit": {},
                        "gpt": {
                            "options": {
                                "headers": {
                                    "x-shared": "model",
                                    "x-dropped": null,
                                    "x-flag": true
                                }
                            }
                        }
                    }
                }
            }
        });
        let env = HashMap::from([("LYRA_TEST_SESSION".to_string(), "sess-1".to_string())]);
        // 模型未配置时继承 provider 级请求头，且 {env:NAME} 占位符被解析。
        let inherit = resolve_model(&config, Some("custom/inherit"), &env).unwrap();
        assert_eq!(inherit.model.headers["x-opencode-session"], "sess-1");
        assert_eq!(inherit.model.headers["x-shared"], "provider");
        // 模型级逐键覆盖；null 删除继承的头；布尔按字面文本发送。
        let gpt = resolve_model(&config, Some("custom/gpt"), &env).unwrap();
        assert_eq!(gpt.model.headers["x-opencode-session"], "sess-1");
        assert_eq!(gpt.model.headers["x-shared"], "model");
        assert_eq!(gpt.model.headers["x-flag"], "true");
        assert!(!gpt.model.headers.contains_key("x-dropped"));
        // headers 是内置键，不透传进请求体。
        assert!(!gpt.model.extra_options.contains_key("headers"));
    }

    #[test]
    fn unknown_options_pass_through_but_reserved_keys_are_consumed() {
        let config = json!({
            "provider": {
                "custom": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": {
                        "baseURL": "https://api.z.ai/api/paas/v4",
                        "apiKey": "key",
                        "tool_stream": true,
                        "thinking_format": "deepseek",
                        "tools": "auto",
                        "autoRoute": true
                    },
                    "models": {
                        "glm": {
                            "options": { "thinking_budget": 2048, "clearThinking": false }
                        }
                    }
                }
            }
        });
        let resolved = resolve_model(&config, Some("custom/glm"), &HashMap::new()).unwrap();
        // 未知键透传；model.options 覆盖 provider.options。
        assert_eq!(resolved.model.extra_options["tool_stream"], json!(true));
        assert_eq!(resolved.model.extra_options["thinking_budget"], json!(2048));
        // 内置键被消费，不会重复下发；snake 风格的 thinking_format 同样生效。
        assert!(!resolved.model.extra_options.contains_key("clearThinking"));
        assert!(!resolved.model.extra_options.contains_key("thinking_format"));
        // tools 由实际工具列表计算,不允许 options 透传覆盖请求体顶层的 tools 字段。
        assert!(!resolved.model.extra_options.contains_key("tools"));
        // autoRoute 只决定我们怎么连（绕代理/钉边缘 IP），同样不能漏进请求体。
        assert_eq!(resolved.model.auto_route, true);
        assert!(!resolved.model.extra_options.contains_key("autoRoute"));
        assert_eq!(resolved.model.thinking_format.as_deref(), Some("deepseek"));
        assert_eq!(resolved.model.clear_thinking, Some(false));
    }

    #[test]
    fn minimax_defaults_to_replaying_reasoning_content_unless_disabled() {
        let config = json!({
            "provider": {
                "relay": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": { "baseURL": "https://relay.example/v1", "apiKey": "key" },
                    "models": {
                        "minimax-m4": {},
                        "minimax-m4-plain": { "options": { "requiresReasoningContentOnAssistantMessages": false } }
                    }
                }
            }
        });
        assert!(resolve_model(&config, Some("relay/minimax-m4"), &HashMap::new()).unwrap().model.requires_reasoning_content);
        assert!(!resolve_model(&config, Some("relay/minimax-m4-plain"), &HashMap::new()).unwrap().model.requires_reasoning_content);
    }
}

#[cfg(test)]
mod agy_provider_config_tests {
    use super::*;

    #[test]
    fn native_account_and_model_exactly_bound_no_http_fallback() {
        let mut cfg=json!({"model":"native/model-one","provider":{
            "native":{"preset":"agy-acp","api":"agy-acp","options":{"agyAccount":"account_a","agyProxy":"socks5://127.0.0.1:1080","agyBinary":"agy","baseURL":"{env:ABSENT}","apiKey":"{env:ABSENT}","headers":{"X-Test":"{env:ABSENT}"}},
                "models":{"model-one":{"name":"One","api":"agy-acp","relayModel":"other","providerContextCap":64000,"providerOutputCap":8192,
                    "options":{"agyAccount":"account_b","agyProxy":"other","baseURL":"{env:ABSENT}","autoRoute":true,"headers":{"X-Other":"{env:ABSENT}"}}}}},
            "http":{"api":"openai-completions","options":{"baseURL":"https://example.invalid","agyAccount":"should-not-leak","agyProxy":"should-not-leak","agyBinary":"should-not-leak","temperature":0.5},
                "models":{"model-one":{"name":"HTTP","options":{"agyAccount":"also-not-transmitted","custom":7}}}}
        }});
        let native=resolve_model(&cfg,None,&HashMap::new()).unwrap();
        assert_eq!(native.model.api,"agy-acp");
        assert_eq!(native.model.id,"model-one");
        assert!(native.model.base_url.is_empty() && native.api_key.is_empty() && native.model.headers.is_empty() && !native.model.auto_route);
        assert_eq!(native.model.extra_options,json!({"agyAccount":"account_a","agyProxy":"socks5://127.0.0.1:1080","agyBinary":"agy"}).as_object().unwrap().clone());
        assert_eq!(native.model.context_window,64000);
        assert_eq!(native.model.max_output_tokens,8192);
        let http=resolve_model(&cfg,Some("http/model-one"),&HashMap::new()).unwrap();
        assert_eq!(http.model.extra_options,json!({"custom":7}).as_object().unwrap().clone());
        cfg["provider"]["native"]["models"]["model-one"]["api"]=json!("openai-responses");
        assert!(resolve_model(&cfg,Some("native/model-one"),&HashMap::new()).is_err());
        cfg["provider"]["http"]["models"]["model-one"]["api"]=json!("agy-acp");
        assert!(resolve_model(&cfg,Some("http/model-one"),&HashMap::new()).is_err());
        cfg["provider"]["native"]["models"]=json!({});
        assert!(default_model(&cfg).is_err(),"native selection must not silently become HTTP");
        assert!(agy_provider_options(&json!({"preset":"agy-acp","api":"openai-responses"})).is_err());
        assert!(agy_provider_options(&json!({"api":"agy-acp","options":{"agyAccount":42}})).is_err());
        assert!(agy_provider_options(&json!({"api":"agy-acp","options":{"agyAccount":"../other"}})).is_err());
    }

    #[test]
    fn agy_context_explicit_config_ceiling_is_kept_for_actual_cli_window() {
        let cfg=json!({"model":"native/m","provider":{"native":{"api":"agy-acp","models":{
            "m":{"name":"Actual model","limit":{"context":64000}},
            "n":{"name":"Unknown context"}
        }}}});
        let m=resolve_model(&cfg,None,&HashMap::new()).unwrap();
        assert_eq!(m.model.context_window,64000);
        assert_eq!(m.model.extra_options["novaAgyContextBudget"],64000);
        let n=resolve_model(&cfg,Some("native/n"),&HashMap::new()).unwrap();
        assert_eq!(n.model.context_window,200_000);
        assert!(n.model.extra_options.get("novaAgyContextBudget").is_none(),"runtime CLI metadata can replace a guessed fallback, not an explicit user limit");
        assert!(agy_provider_options(&cfg["provider"]["native"]).unwrap().get("novaAgyContextBudget").is_none());
    }

    #[test]
    fn actual_native_model_ids_not_inferred_or_boosted() {
        let cfg=json!({"model":"native/Gemini","provider":{"native":{"api":"agy-acp","name":"AGY · demo (one)","models":{
            "Gemini":{"name":"Gemini","api":"agy-acp"},
            "gemini":{"name":"Gemini","api":"agy-acp"},
            "deepseek-flash":{"name":"Native label","api":"agy-acp"}
        }}}});
        let options=model_options(&cfg);
        let values:Vec<_>=options.iter().filter_map(|row|row["value"].as_str()).collect();
        assert!(values.contains(&"native/Gemini") && values.contains(&"native/gemini") && values.contains(&"native/deepseek-flash"));
        assert_eq!(values.len(),3);
        let gemini = options.iter().find(|o| o["value"] == "native/Gemini").unwrap();
        assert_eq!(gemini["name"], "AGY · demo (one) / Gemini");
        assert_eq!(gemini["_meta"]["nova.ai/pickerProvider"], "AGY · demo (one)");
        assert_eq!(gemini["_meta"]["nova.ai/pickerModel"], "Gemini");
        assert_eq!(gemini["_meta"]["nova.ai/nativeAcp"], true);
        assert!(resolve_model(&cfg,Some("native/deepseek-flash/variant/legend"),&Default::default()).is_err());
    }
}
