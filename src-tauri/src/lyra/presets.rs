//! 自适应 provider：config.jsonc 里只写 `"preset"` 与 apiKey，Base URL、模型列表与
//! 每个模型的协议自动获得。模型列表拉取后缓存到 alkaid/models-cache.json，
//! load_config 时合并进 provider.models（手写的同名模型覆盖缓存），下游解析无需感知。

use serde_json::{json, Map, Value};
use super::config::{is_agy_provider, agy_provider_options};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[path = "local_provider.rs"]
mod local_provider;

/// 订阅凭据只进入官方请求；不能沿用调用方可能跟随重定向的通用客户端。
fn local_models_request(http: &reqwest::Client, provider: &Value, env: &std::collections::HashMap<String, String>) -> Result<reqwest::RequestBuilder, String> {
    let source = provider["localAuth"].as_str();
    let base = match source {
        Some(source) => super::local_auth::endpoint(source)?,
        None => provider["options"]["baseURL"].as_str().unwrap_or(""),
    }.trim_end_matches('/');
    let url = reqwest::Url::parse(base).map_err(|_| "本地 API 的 Base URL 无效")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("本地 API 的 Base URL 必须使用 HTTP 或 HTTPS".into());
    }
    let local_http;
    let http = if source.is_some() {
        local_http = super::provider::local_api_client();
        &local_http
    } else { http };
    let auth = source.map(|source| super::local_auth::credentials(source, env)).transpose()?;
    let anthropic = source.map_or(provider["api"] == "anthropic-messages", |s| s == "claude-code");
    let models_url = if anthropic && !base.ends_with("/v1") { format!("{base}/v1/models") } else { format!("{base}/models") };
    let mut request = http.get(models_url).timeout(Duration::from_secs(30));
    if source == Some("codex") {
        // ponytail: Codex 目录按 CLI 版本返回；上游变更契约时同步升级此版本及离线样例。
        request = request.query(&[("client_version", "0.134.0")]);
    }
    let key = auth.as_ref().map(|a| a.key.as_str()).unwrap_or_else(|| provider["options"]["apiKey"].as_str().unwrap_or(""));
    if !key.is_empty() {
        request = if anthropic && auth.is_none() { request.header("x-api-key", key) } else { request.bearer_auth(key) };
    }
    if anthropic { request = request.header("anthropic-version", "2023-06-01"); }
    let headers = auth.as_ref().map(|a| &a.headers).or_else(|| provider["options"]["headers"].as_object());
    if let Some(headers) = headers {
        for (name, value) in headers {
            if value.is_null() { continue; }
            let value = value.as_str().ok_or("本地 API 请求头必须是字符串")?;
            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| "本地 API 请求头名称无效")?;
            let value = reqwest::header::HeaderValue::from_str(value).map_err(|_| "本地 API 请求头值无效")?;
            request = request.header(name, value);
        }
    }
    Ok(request)
}

async fn local_model_pages(request: reqwest::RequestBuilder, codex: bool) -> Result<Value, String> {
    let mut entries = Vec::new();
    let mut cursors = std::collections::HashSet::new();
    let mut cursor = None;
    let mut remaining_bytes = 16_usize * 1024 * 1024;
    let mut pages = 0;
    loop {
        if pages == 1000 { return Err("模型列表超过 1000 页上限".into()); }
        pages += 1;
        let mut page = request.try_clone().ok_or("无法复制模型列表请求")?;
        if let Some(cursor) = &cursor { page = page.query(&[("after_id", cursor)]); }
        let mut response = page.send().await.map_err(|_| "无法连接本地配置的模型 API")?;
        // error_for_status 不拒绝 3xx；禁止把重定向或错误正文当目录，也不回显可能含凭据的 URL/正文。
        if !response.status().is_success() { return Err(format!("模型 API 返回 {}", response.status())); }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "无法读取模型 API 响应")? {
            // 按解压后的实际字节累计，不能信任 Content-Length，也不能先 json()/bytes() 全量分配。
            remaining_bytes = remaining_bytes.checked_sub(chunk.len()).ok_or("模型列表累计响应超过 16 MiB 上限")?;
            body.extend_from_slice(&chunk);
        }
        let page: Value = serde_json::from_slice(&body).map_err(|_| "模型 API 返回的 JSON 无效")?;
        if codex {
            for model in page["models"].as_array().ok_or("模型 API 缺少 models 列表")? {
                if model["visibility"] == "hide" { continue; }
                let mut entry = json!({ "id": model["slug"], "name": model["display_name"],
                    "context_length": model["context_window"], "architecture": { "input_modalities": model["input_modalities"] } });
                if let Some(cap) = live_output_limit(model) {
                    entry["max_output_tokens"] = json!(cap);
                }
                if let Some(levels) = model["supported_reasoning_levels"].as_array() {
                    let efforts: Vec<&str> = levels.iter().filter_map(|level| level["effort"].as_str()).filter(|s| !s.trim().is_empty()).collect();
                    entry["reasoning"] = json!(!efforts.is_empty());
                    entry["reasoning_options"] = if efforts.is_empty() { json!([]) } else { json!([{ "type": "effort", "values": efforts }]) };
                }
                entries.push(entry);
            }
            break;
        }
        entries.extend(page["data"].as_array().ok_or("模型 API 缺少 data 列表")?.iter().cloned().map(|mut entry| {
            if entry["name"].is_null() && entry["display_name"].is_string() { entry["name"] = entry["display_name"].clone(); }
            entry
        }));
        if page["has_more"] != true { break; }
        let next = page["last_id"].as_str().filter(|id| !id.is_empty()).ok_or("模型列表分页缺少 last_id")?;
        if !cursors.insert(next.to_string()) { return Err("模型列表分页游标重复".to_string()); }
        cursor = Some(next.to_string());
    }
    Ok(json!({ "data": entries }))
}

async fn fetch_local_models(http: &reqwest::Client, mut provider: Value, catalog: &mut Option<Value>, env: &std::collections::HashMap<String, String>) -> Result<Map<String, Value>, String> {
    // 凭据读取是文件 IO/macOS 钥匙串（最长约 5s），不能阻塞 async 运行时。
    let request = {
        let (http, provider, env) = (http.clone(), provider.clone(), env.clone());
        tokio::task::spawn_blocking(move || local_models_request(&http, &provider, &env)).await
            .map_err(|_| "读取本地登录失败")??
    };
    let (list, meta) = tokio::join!(local_model_pages(request, provider["localAuth"] == "codex"), async {
        if catalog.is_none() { models_dev_directory(http).await.ok() } else { None }
    });
    if let Some(meta) = meta { *catalog = Some(meta); }
    // The cache is the directory, not a copy of settings. The import command still
    // preserves manual CLI fields; expand re-applies saved overrides after reading this cache.
    for row in provider["models"].as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
        if let Some(m) = row.as_object_mut() {
            for key in ["name","limit","providerOutputCap","providerContextCap","fieldSources"] { m.remove(key); }
        }
    }
    // 失败交给统一刷新流程保留旧缓存，不能把完整列表缩回本地选中的一个模型。
    Ok(convert_local(provider, "", &list?, catalog.as_ref())?["provider"]["models"].as_object().unwrap().clone())
}

fn claude_alias_family(id: &str) -> Option<&'static str> {
    match id.strip_suffix("[1m]").unwrap_or(id) {
        "sonnet" => Some("sonnet"),
        "opus" | "opusplan" => Some("opus"),
        "haiku" => Some("haiku"),
        _ => None,
    }
}

fn convert_local(mut provider: Value, selected: &str, list: &Value, catalog: Option<&Value>) -> Result<Value, String> {
    let explicit = provider["models"].as_object().cloned().unwrap_or_default();
    let claude = provider["localAuth"] == "claude-code";
    let mut entries = list["data"].as_array().cloned().unwrap_or_default();
    for id in explicit.keys() {
        // CLI alias 不是 API 模型 ID；只能由成功拉取的真实目录生成映射。
        if claude && claude_alias_family(id).is_some() { continue; }
        if !entries.iter().any(|entry| entry["id"] == id.as_str()) { entries.push(json!({ "id": id })); }
    }
    let url=provider["options"]["baseURL"].as_str().unwrap_or("");
    let preset_id = provider_for_endpoint(catalog, url).or_else(|| PRESETS.iter()
        .find(|p| !p.base_url.is_empty() && url.trim_end_matches('/') == p.base_url).map(|p| p.id)).unwrap_or("");
    let mut models = convert(&json!({ "data": entries }), None, catalog, preset_id);
    for (id, model) in &mut models {
        if model["reasoning"] == true {
            configure_reasoning(model, id, provider["api"].as_str().unwrap_or(DEFAULT_API), preset_id,
                entries.iter().find(|entry| entry["id"] == id.as_str())
                    .and_then(|entry| entry["reasoning_options"].as_array())
                    .or_else(|| reasoning_catalog_model(catalog, id).and_then(|info| info["reasoning_options"].as_array())));
        }
    }
    let mut explicit = explicit;
    if claude {
        for (alias, local) in &mut explicit {
            let Some(family) = claude_alias_family(alias) else { continue };
            // /v1/models 的 created_at 决定新旧，不能从版本号/日期后缀猜测未发布的模型。
            let latest = entries.iter().filter_map(|entry| {
                let id = entry["id"].as_str()?;
                if !id.starts_with("claude-") || !id.split('-').any(|part| part == family) || !models.contains_key(id) { return None; }
                let created = chrono::DateTime::parse_from_rfc3339(entry["created_at"].as_str()?).ok()?;
                Some((created, id))
            }).max_by_key(|(created, _)| *created);
            if let Some((_, id)) = latest {
                let mut model = models[id].clone();
                model["localModel"] = json!(format!("{id}{}", if alias.ends_with("[1m]") { "[1m]" } else { "" }));
                if alias.ends_with("[1m]") {
                    // Claude CLI's 1M selection is a specific native transport contract,
                    // not proof of the base model's output limit for this variant.
                    let exact = format!("{id}[1m]");
                    if let Some(obj) = model.as_object_mut() {
                        obj.remove("limit");
                        obj.remove("providerOutputCap");
                        if let Some(limit) = catalog_limits(catalog.and_then(|c| c["anthropic"]["models"].as_object()), catalog, &exact) {
                            obj.insert("limit".into(), limit);
                        }
                    }
                    model["providerContextCap"] = json!(1_000_000);
                }
                models.insert(alias.clone(), model);
            }
            // 旧缓存或手写 localModel 不能覆盖本次目录产生的映射。
            if let Some(local) = local.as_object_mut() { local.remove("localModel"); }
        }
        explicit.retain(|id, _| claude_alias_family(id).is_none() || models.contains_key(id));
    }
    merge_local_models(&mut models, &explicit);
    if models.is_empty() {
        return Err("本地配置未指定模型，且 API 未返回可用模型；请在本地设置中指定完整模型 ID 后重试".into());
    }
    // 本地 CLI 明确选择了协议，所有导入模型沿用该协议。
    for model in models.values_mut() { model.as_object_mut().unwrap().remove("api"); }
    provider["models"] = json!(models);
    let config = json!({ "model": format!("local/{selected}"), "provider": { "local": provider } });
    let model = super::config::default_model(&config)?;
    Ok(json!({ "provider": config["provider"]["local"], "model": model.strip_prefix("local/").unwrap() }))
}

fn merge_local_models(models: &mut Map<String, Value>, explicit: &Map<String, Value>) {
    for (id, local) in explicit {
        let model = models.entry(id.clone()).or_insert_with(|| json!({}));
        for (field, value) in local.as_object().into_iter().flatten() {
            if matches!(field.as_str(),"providerOutputCap"|"providerContextCap") && model.get(field).and_then(output_tokens).is_some() { continue; }
            if let Some(values) = value.as_object() {
                let mut merged = model[field].as_object().cloned().unwrap_or_default();
                merged.extend(values.clone());
                model[field] = json!(merged);
            } else { model[field] = value.clone(); }
        }
    }
}

struct Preset {
    id: &'static str,
    name: &'static str,
    base_url: &'static str,
    /// id 同时是 models.dev 的 provider id：多数厂商的 /models 不带协议、上下文与思考能力，靠它补齐。
    models_dev: bool,
}

const fn preset(id: &'static str, name: &'static str, base_url: &'static str, models_dev: bool) -> Preset {
    Preset { id, name, base_url, models_dev }
}

/// Base URL 取自 models.dev 各 provider 的 api 字段，离线时也能直接用。
const PRESETS: &[Preset] = &[
    preset("server-support", "server support", "", false),
    preset("local-codex", "本地 Codex", "", false),
    preset("local-claude-code", "本地 Claude Code", "", false),
    preset("agy-acp", "AGY · 本地 ACP", "", false),
    preset("codebuddy", "CodeBuddy", "", false),
    preset("commandcode", "Command Code", "https://api.commandcode.ai/provider/v1", false),
    preset("opendesign", "OpenDesign", "https://amr-link.open-design.ai/v1", false),
    preset("opencode", "OpenCode Zen", "https://opencode.ai/zen/v1", true),
    preset("opencode-go", "OpenCode Go", "https://opencode.ai/zen/go/v1", true),
    preset("deepseek", "DeepSeek", "https://api.deepseek.com", true),
    preset("zhipuai", "智谱 GLM", "https://open.bigmodel.cn/api/paas/v4", true),
    preset("zhipuai-coding-plan", "智谱 GLM Coding Plan", "https://open.bigmodel.cn/api/coding/paas/v4", true),
    preset("zai", "Z.AI", "https://api.z.ai/api/paas/v4", true),
    preset("zai-coding-plan", "Z.AI Coding Plan", "https://api.z.ai/api/coding/paas/v4", true),
    preset("moonshotai-cn", "Kimi（Moonshot）", "https://api.moonshot.cn/v1", true),
    preset("moonshotai", "Kimi（Moonshot 国际）", "https://api.moonshot.ai/v1", true),
    preset("kimi-code-plan-cn", "Kimi For Coding", "https://api.kimi.com/coding/v1", true),
    preset("alibaba-cn", "阿里云百炼", "https://dashscope.aliyuncs.com/compatible-mode/v1", true),
    preset("alibaba-coding-plan-cn", "阿里云百炼 Coding Plan", "https://coding.dashscope.aliyuncs.com/v1", true),
    preset("alibaba", "阿里云百炼（国际）", "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", true),
    preset("tencent-coding-plan", "腾讯云 Coding Plan", "https://api.lkeap.cloud.tencent.com/coding/v3", true),
    preset("tencent-token-plan", "腾讯云 Token Plan", "https://api.lkeap.cloud.tencent.com/plan/v3", true),
    preset("tencent-tokenhub", "腾讯 TokenHub", "https://tokenhub.tencentmaas.com/v1", true),
    preset("volcengine", "火山方舟", "https://ark.cn-beijing.volces.com/api/v3", true),
    preset("volcengine-coding-plan", "火山方舟 Coding Plan", "https://ark.cn-beijing.volces.com/api/coding/v3", true),
    preset("minimax-cn", "MiniMax", "https://api.minimax.cn/anthropic/v1", true),
    preset("siliconflow-cn", "硅基流动", "https://api.siliconflow.cn/v1", true),
    preset("openrouter", "OpenRouter", "https://openrouter.ai/api/v1", true),
    preset("openai-compatible", "OpenAI 兼容", "", false),
];

/// 设置页的预设下拉：[{ id, name, baseURL }]。
pub(crate) fn list() -> Value {
    PRESETS.iter().map(|p| json!({ "id": p.id, "name": p.name, "baseURL": p.base_url, "local": local_source(p.id).is_some() || p.id == "agy-acp" })).collect()
}

/// 登录型预设当前是否可用；CodeBuddy 仅用 Nova 登录，其它预设可复用 CLI。
pub(crate) fn login_status(preset: &str, nova_root: &Path) -> Result<(), String> {
    let source = local_source(preset).ok_or("该服务商不需要登录")?;
    resolve_local(&json!({}), source, &super::config::process_env(), nova_root).map(|_| ())
}

/// 网页登录第一步：返回 { state, url }。
pub(crate) async fn login_start(preset: &str, site: &str) -> Result<Value, String> {
    match preset {
        "codebuddy" => super::codebuddy_provider::login_start(site).await,
        _ => Err("该服务商暂不支持在 Nova 里登录".into()),
    }
}

/// 网页登录轮询：完成并保存后返回 true。
pub(crate) async fn login_poll(preset: &str, site: &str, state: &str, _pasted: Option<&str>, nova_root: &Path) -> Result<bool, String> {
    match preset {
        "codebuddy" => super::codebuddy_provider::login_poll(nova_root, site, state).await,
        _ => Err("该服务商暂不支持在 Nova 里登录".into()),
    }
}

fn local_source(preset: &str) -> Option<&str> {
    match preset {
        "server-support" => Some("server-support"),
        "local-codex" => Some("codex"),
        "local-claude-code" => Some("claude-code"),
        "codebuddy" => Some("codebuddy"),
        _ => None,
    }
}

fn resolve_local(provider: &Value, source: &str, env: &std::collections::HashMap<String, String>, nova_root: &Path) -> Result<Value, String> {
    let mut local = if source == "server-support" {
        let settings = crate::settings::Settings::load(&nova_root.to_path_buf());
        let server = crate::relay::resolve_relay_server(&settings.relay_server);
        let token = settings.relay_token.trim();
        if server.is_empty() || token.is_empty() {
            return Err("请先在团队设置中保存中转地址和团队 token".into());
        }
        let url = reqwest::Url::parse(&server).map_err(|_| "团队中转地址无效")?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || url.query().is_some() || url.fragment().is_some() {
            return Err("团队中转地址必须是 HTTP(S) 地址，不能包含查询参数或片段".into());
        }
        json!({ "name": "server support", "api": DEFAULT_API,
            "relayServer": server, "options": { "baseURL": format!("{server}/cc"), "apiKey": token }, "models": {} })
    } else if source == "codebuddy" {
        super::codebuddy_provider::load(nova_root, env)?
    } else {
        local_provider::load(source, env)?.0
    };
    let subscription = local["localAuth"].is_string();
    let mut options = local["options"].as_object().cloned().unwrap_or_default();
    let mut headers = options.get("headers").and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(explicit) = provider["options"].as_object() {
        // Key 始终跟随本地认证；订阅的官方地址/请求头也只能来自 load。
        options.extend(explicit.iter().filter(|(key, _)| key.as_str() != "apiKey"
            && !(subscription && matches!(key.as_str(), "baseURL" | "baseUrl" | "headers"))).map(|(k, v)| (k.clone(), v.clone())));
        if !subscription {
            if let Some(explicit) = explicit.get("headers").and_then(Value::as_object) { headers.extend(explicit.clone()); }
        }
    }
    options.insert("headers".into(), json!(headers));
    let models = local["models"].clone();
    if let Some(explicit) = provider.as_object() {
        // localAuth 必须由本次 load 决定；切回自定义 API 时丢弃旧标记，不能带着订阅 token 直连。
        local.as_object_mut().unwrap().extend(explicit.iter().filter(|(key, _)| key.as_str() != "localAuth"
            && !(subscription && key.as_str() == "api")).map(|(k, v)| (k.clone(), v.clone())));
    }
    local["options"] = json!(options);
    local["models"] = json!(models);
    if local["localAuth"] == "claude-code" {
        // 手写 alias 也需要目录映射，但不导入其它旧缓存模型作为显式模型。
        if let Some(explicit) = provider["models"].as_object() {
            let aliases = explicit.iter().filter(|(id, _)| claude_alias_family(id).is_some()).map(|(id, model)| (id.clone(), model.clone())).collect();
            merge_local_models(local["models"].as_object_mut().unwrap(), &aliases);
        }
        for model in local["models"].as_object_mut().unwrap().values_mut() {
            if let Some(model) = model.as_object_mut() { model.remove("localModel"); }
        }
    }
    if source == "codebuddy" { local["api"] = json!(source); }
    super::config::resolve_config_env(&local, env)
}

const CACHE_TTL_SECS: u64 = 6 * 3600;
const DEFAULT_API: &str = "openai-completions";

fn preset_of(provider: &Value) -> Option<&'static Preset> {
    let id = if is_agy_provider(provider) { "agy-acp" } else { provider.get("preset")?.as_str()? };
    let id = if id == "workbuddy" { "codebuddy" } else { id };
    PRESETS.iter().find(|preset| preset.id == id)
}

pub(crate) fn cache_path(nova_root: &Path) -> PathBuf {
    nova_root.join("alkaid").join("models-cache.json")
}

fn read_cache(nova_root: &Path) -> Value {
    std::fs::read_to_string(cache_path(nova_root))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

// Account-scoped data is never looked up by display name/model id alone.
// No credentials are serialized into the cache. Decode env placeholders on use.
fn connection_key(provider: &Value) -> String {
    if is_agy_provider(provider) {
        let options = agy_provider_options(provider).ok();
        return fingerprint(&["agy-acp-v1", &options.map(|o| o.to_string()).unwrap_or_else(|| "invalid".into())]);
    }
    let preset = preset_of(provider);
    let opt = &provider["options"];
    let env = super::config::process_env();
    let val = |s: &str| crate::lyra_complete::resolve_env_string(s, &env).unwrap_or_default();
    let url = opt["baseURL"].as_str().or_else(|| opt["baseUrl"].as_str()).filter(|s| !s.is_empty())
        .or_else(|| preset.map(|p| p.base_url)).unwrap_or("");
    let mut headers = Map::new();
    for (k, v) in opt["headers"].as_object().into_iter().flatten() {
        headers.insert(k.to_lowercase(), v.as_str().map(|v| json!(val(v))).unwrap_or_else(|| v.clone()));
    }
    let url=val(url);
    let endpoint=normalized_endpoint(&url).unwrap_or(url);
    fingerprint(&["catalog-v21", preset.map_or("", |p| p.id),
        provider["api"].as_str().unwrap_or(DEFAULT_API), &endpoint, &val(opt["apiKey"].as_str().unwrap_or("")),
        &json!(headers).to_string(), if opt["autoRoute"] == true { "route" } else { "" }])
}

pub(crate) fn saved_config(root: &Path) -> Result<Value, String> {
    let path = root.join("alkaid/config.jsonc");
    match std::fs::read_to_string(path) {
        Ok(text) => crate::lyra_complete::parse_jsonc(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({ "provider": {} })),
        Err(e) => Err(format!("读取配置失败：{e}")),
    }
}

// A transient catalog outage must not replace this exact connection's last
// models.dev observation with a provider budget. Successful catalog misses are authoritative.
fn same_resolved_route(new: &Value, old: &Value) -> bool {
    ["localModel", "relayModel", "relayPath", "relayPreset", "relayApi"].iter().all(|k| new[*k] == old[*k])
        && new["api"].as_str().zip(old["api"].as_str()).is_none_or(|(n,o)| n==o)
        && ["/options/baseURL","/options/baseUrl","/options/headers","/options/apiKey"].iter()
            .all(|k| new.pointer(k) == old.pointer(k))
}
fn has_private_model_route(row:&Value)->bool {
    row.pointer("/options/baseURL").and_then(Value::as_str).is_some_and(|v| !v.is_empty())
        || row.pointer("/options/baseUrl").and_then(Value::as_str).is_some_and(|v| !v.is_empty())
        || row.pointer("/options/headers").and_then(Value::as_object).is_some_and(|v| !v.is_empty())
}


fn retain_omitted_hard_caps(models: &mut Map<String, Value>, previous: &Value) {
    if !previous["connection"].is_string() { return; }
    for (id, m) in models {
        let Some(prior) = previous["models"].get(id).filter(|p| same_resolved_route(m, p)) else { continue };
        for key in ["providerOutputCap", "providerContextCap"] {
            if output_tokens(&m[key]).is_none() {
                if let Some(n) = output_tokens(&prior[key]) { m[key] = json!(n); }
            }
        }
    }
}

fn model_selection(p: &Value) -> Vec<String> {
    flatten_model_map(&p["models"]).into_iter().map(|(id,row)| {
        fingerprint(&[&id,&row["localModel"].to_string(),&row["relayModel"].to_string(),
            &row["relayPath"].to_string(),&row["relayPreset"].to_string(),&row["relayApi"].to_string(),
            &row["api"].to_string(),&row["options"]["baseURL"].to_string(),&row["options"]["baseUrl"].to_string(),
            &row["options"]["headers"].to_string(),&row["options"]["apiKey"].to_string()])
    }).collect()
}

fn retain_directory_on_outage(models: &mut Map<String, Value>, previous: &Value, providers_missing: bool) {
    if !previous["connection"].is_string() { return; }
    for (id, m) in models {
        if let Some(limit) = previous["models"].get(id).filter(|p| same_resolved_route(m,p)).and_then(|m| m.get("limit")).filter(|l| l.is_object()) {
            for key in ["context", "output"] {
                if let Some(n) = output_tokens(&limit[key]) {
                    if providers_missing || output_tokens(&m["limit"][key]).is_none() {
                        m["limit"][key]=json!(n); m["catalogStaleFields"][key]=json!(true);
                        m["catalogStale"] = json!(true);
                    }
                }
            }
        }
    }
}

// Local/relay connections also depend on credentials outside config.jsonc.
// Compute identities only; never refresh or write a credential here.
fn cache_scope(root: &Path, p: &Value) -> Option<String> {
    let base = connection_key(p);
    if is_agy_provider(p) {
        let native = agy_provider_options(p).ok()?;
        let account = super::agy_acp_provider::catalog_identity(root, &native)?;
        return Some(fingerprint(&[&base, &account]));
    }
    match preset_of(p).and_then(|p| local_source(p.id)) {
        None => Some(base),
        Some("server-support") => {
            let s = crate::settings::Settings::load(&root.to_path_buf());
            let server = crate::relay::resolve_relay_server(&s.relay_server);
            (!server.is_empty() && !s.relay_token.trim().is_empty()).then(|| fingerprint(&[&base, &server, s.relay_token.trim()]))
        }
        Some("codebuddy") => {
            let env = super::config::process_env();
            let endpoint = env.get("NOVA_CODEBUDDY_ENDPOINT").map(String::as_str).unwrap_or("");
            if let Some(key) = env.get("CODEBUDDY_AUTH_TOKEN").or(env.get("CODEBUDDY_API_KEY")).filter(|s| !s.trim().is_empty()) {
                return Some(fingerprint(&[&base, endpoint, key]));
            }
            let session = ["codebuddy-login.json", "workbuddy-login.json"].into_iter()
                .find_map(|name| std::fs::read_to_string(root.join(name)).ok())?;
            Some(fingerprint(&[&base, endpoint, &session]))
        }
        Some(source) => {
            let env = super::config::process_env();
            let (native, _) = local_provider::load(source, &env).ok()?;
            let login = if native["localAuth"].is_string() { local_auth_fingerprint(source, &env).ok()? } else { String::new() };
            Some(fingerprint(&[&base, &connection_key(&native), &login]))
        }
    }
}

pub(crate) fn preserve_saved_caps_on_save(root: &Path, config: &mut Value) -> Result<(),String> {
    let previous=saved_config(root)?;
    let Some(providers)=config["provider"].as_object_mut() else { return Ok(()) };
    for (id,new) in providers {
        let prior=previous["provider"].get(id).filter(|p| connection_key(p)==connection_key(new));
        let prior_rows=prior.filter(|p| !is_agy_provider(p)).map(|p| flatten_model_map(&p["models"])).unwrap_or_default();
        fn scrub(node:&mut Value,prefix:&str,old:&Map<String,Value>) {
            let Some(rows)=node.as_object_mut() else { return };
            for (id,row) in rows {
                let key=if prefix.is_empty() { id.to_string() } else { format!("{prefix}/{id}") };
                if !super::config::is_model_config(row) { scrub(row,&key,old);continue; }
                let trusted=old.get(&key).filter(|m| same_resolved_route(row,m) && row["api"]==m["api"]);
                let Some(m)=row.as_object_mut() else {continue};
                for field in ["providerOutputCap","providerContextCap"] {
                    m.remove(field);
                    if let Some(v)=trusted.and_then(|m| output_tokens(&m[field])) { m.insert(field.into(),json!(v)); }
                }
            }
        }
        if let Some(models)=new.get_mut("models") { scrub(models,"",&prior_rows); }
    }
    Ok(())
}
fn scoped_cache(mut cache: Value, config: &Value, root: &Path) -> Value {
    if let Some(entries) = cache.as_object_mut() {
        entries.retain(|id, entry| config["provider"].get(id).is_some_and(|p| {
            entry["connection"].as_str().is_some_and(|key| cache_scope(root, p).as_deref() == Some(key))
        }));
    }
    cache
}

pub(crate) fn saved_catalogs(root: &Path, expected_providers: &Value) -> Result<Value, String> {
    let saved = saved_config(root)?;
    let saved_providers = &saved["provider"];
    let cache = scoped_cache(read_cache(root), &saved, root);
    Ok(Value::Object(cache.as_object().into_iter().flatten()
        .filter(|(id, e)| e["connection"].is_string() && expected_providers.get(*id)
            .zip(saved_providers.get(*id)).is_some_and(|(expected, current)| connection_key(expected) == connection_key(current)))
        .filter_map(|(id, e)| e.get("models").map(|m| (id.clone(), m.clone()))).collect()))
}

/// 剥离模型 ID 末尾的日期快照后缀（-YYYY-MM-DD / -YYYYMMDD / -YYMMDD / -MMDD）。
pub(super) fn strip_date_snapshot_suffix(id: &str) -> Option<&str> {
    let bytes = id.as_bytes();
    let len = bytes.len();
    let valid_mmdd = |mm: &[u8], dd: &[u8]| -> bool {
        if mm.len() != 2 || dd.len() != 2 || !mm.iter().all(u8::is_ascii_digit) || !dd.iter().all(u8::is_ascii_digit) {
            return false;
        }
        let m = (mm[0] - b'0') * 10 + (mm[1] - b'0');
        let d = (dd[0] - b'0') * 10 + (dd[1] - b'0');
        (1..=12).contains(&m) && (1..=31).contains(&d)
    };
    let valid_yyyy = |yyyy: &[u8]| -> bool {
        yyyy.len() == 4 && yyyy[0] == b'2' && yyyy[1] == b'0' && yyyy[2..].iter().all(u8::is_ascii_digit)
    };
    if len > 11 {
        let cut = len - 11;
        let tail = &bytes[cut..];
        if tail[0] == b'-' && tail[5] == b'-' && tail[8] == b'-'
            && valid_yyyy(&tail[1..5]) && valid_mmdd(&tail[6..8], &tail[9..11])
        {
            return Some(&id[..cut]);
        }
    }
    if len > 9 {
        let cut = len - 9;
        let tail = &bytes[cut..];
        if tail[0] == b'-' && valid_yyyy(&tail[1..5]) && valid_mmdd(&tail[5..7], &tail[7..9]) {
            return Some(&id[..cut]);
        }
    }
    if len > 7 {
        let cut = len - 7;
        let tail = &bytes[cut..];
        if tail[0] == b'-' && tail[1..3].iter().all(u8::is_ascii_digit) {
            let yy = (tail[1] - b'0') * 10 + (tail[2] - b'0');
            if (20..=39).contains(&yy) && valid_mmdd(&tail[3..5], &tail[5..7]) {
                return Some(&id[..cut]);
            }
        }
    }
    if len > 5 {
        let cut = len - 5;
        let tail = &bytes[cut..];
        if tail[0] == b'-' && valid_mmdd(&tail[1..3], &tail[3..5]) {
            return Some(&id[..cut]);
        }
    }
    None
}

/// 将可能是嵌套树结构的 `provider.models` 拍平为叶子模型表；同路径同时存在嵌套与平铺项时按后写/平铺优先合并字段。
pub(super) fn flatten_model_map(node: &Value) -> Map<String, Value> {
    fn walk(node: &Value, prefix: &str, out: &mut Map<String, Value>) {
        let Some(map) = node.as_object() else { return };
        for (key, value) in map {
            let full_id = if prefix.is_empty() { key.clone() } else { format!("{prefix}/{key}") };
            if super::config::is_model_config(value) {
                if let (Some(existing), Some(incoming)) = (out.get_mut(&full_id).and_then(Value::as_object_mut), value.as_object()) {
                    for (field, val) in incoming {
                        if let (Some( dst), Some(src)) = (existing.get_mut(field).and_then(Value::as_object_mut), val.as_object()) {
                            dst.extend(src.clone());
                        } else {
                            existing.insert(field.clone(), val.clone());
                        }
                    }
                } else {
                    out.insert(full_id, value.clone());
                }
            } else {
                walk(value, &full_id, out);
            }
        }
    }
    let mut out = Map::new();
    walk(node, "", &mut out);
    out
}

fn apply_cached_limits(own: &mut Map<String, Value>, cached: &Map<String, Value>) {
    for field in ["providerOutputCap", "providerContextCap"] {
        if let Some(cap) = cached.get(field).and_then(output_tokens) { own.insert(field.into(), json!(cap)); }
    }
    for field in ["context", "output"] {
        let explicit = own.get("limit").and_then(|l| l.get(field)).and_then(output_tokens);
        if explicit.is_none() {
            if let Some(n) = cached.get("limit").and_then(|l| l.get(field)).and_then(output_tokens) {
                let limit = own.entry("limit").or_insert_with(|| json!({}));
                if let Some(limit) = limit.as_object_mut() { limit.insert(field.into(), json!(n)); }
            }
        }
    }
}

// A cached exact denial is capability information too. Renaming an observed SKU
// must not resurrect its denied effort menu in a later expansion.
fn backfill_cached_reasoning_denial(own: &mut Map<String, Value>, cached: &Map<String, Value>) {
    if own.get("variants").and_then(Value::as_object).is_some_and(|v| !v.is_empty()) { return; }
    if cached.get("reasoning") == Some(&Value::Bool(false)) {
        own.entry("reasoning").or_insert(json!(false));
    }
    if cached.get("options").and_then(|v| v.get("supportsReasoningEffort")) == Some(&Value::Bool(false)) {
        let options = own.entry("options").or_insert_with(|| json!({}));
        if let Some(map) = options.as_object_mut() {
            map.entry("supportsReasoningEffort").or_insert(json!(false));
        }
    }
}

fn backfill_cached_model_fields(exp_obj: &mut Map<String, Value>, cached: &Map<String, Value>) {
    for inherited_key in ["api", "modalities", "name"] {
        if !exp_obj.contains_key(inherited_key) {
            if let Some(val) = cached.get(inherited_key) {
                exp_obj.insert(inherited_key.into(), val.clone());
            }
        }
    }
    backfill_cached_reasoning_denial(exp_obj, cached);
    let cached_has_variants = cached.get("variants").and_then(Value::as_object).is_some_and(|v| !v.is_empty());
    let exp_has_variants = exp_obj.get("variants").and_then(Value::as_object).is_some_and(|v| !v.is_empty());
    let reasoning_disabled = exp_obj.get("reasoning") == Some(&json!(false))
        || exp_obj.get("options").and_then(|o| o.get("supportsReasoningEffort")) == Some(&json!(false));
    if cached_has_variants && !exp_has_variants && !reasoning_disabled {
        if let Some(v) = cached.get("variants") {
            exp_obj.insert("variants".into(), v.clone());
        }
        if !exp_obj.contains_key("reasoning") {
            if let Some(r) = cached.get("reasoning") {
                exp_obj.insert("reasoning".into(), r.clone());
            }
        }
        if let Some(cached_opts) = cached.get("options").and_then(Value::as_object) {
            let mut opts = cached_opts.clone();
            if let Some(exp_opts) = exp_obj.get("options").and_then(Value::as_object) {
                opts.extend(exp_opts.clone());
            }
            exp_obj.insert("options".into(), Value::Object(opts));
        }
    }
}

fn clear_auto_fields(model: &mut Value) {
    let Some(obj) = model.as_object_mut() else { return };
    let Some(fields) = obj.get("fieldSources").and_then(Value::as_object).cloned() else { return };
    if fields.get("name").and_then(Value::as_str) == Some("auto") { obj.remove("name"); }
    if let Some(limit) = obj.get_mut("limit").and_then(Value::as_object_mut) {
        for k in ["context", "output"] { if fields.get(k).and_then(Value::as_str) == Some("auto") { limit.remove(k); } }
    }
}

/// 合并预设缓存与显式模型：手写字段始终优先覆盖缓存（保留自定义显示名、限额、选项），
/// 同时消除嵌套/平铺或仅大小写不同的重复键，并在手写条目未显式禁用思考或自定义 variants 时补齐缓存能力。
fn merge_preset_models(models: &mut Map<String, Value>, explicit: &Map<String, Value>) {
    for (id, exp) in explicit {
        let matched_cache_key = if models.contains_key(id) { Some(id.clone()) } else {
            let mut matches = models.keys().filter(|k| k.eq_ignore_ascii_case(id));
            let key = matches.next().filter(|k| !explicit.contains_key(*k)).cloned();
            if matches.next().is_none() && explicit.keys().filter(|k| k.eq_ignore_ascii_case(id)).count() == 1 { key } else { None }
        };
        let mut merged = exp.clone();
        if matched_cache_key.as_ref().is_some_and(|k| k!=id) && exp["name"].as_str().is_some_and(|n| !n.trim().is_empty()) {
            merged["explicitModel"] = json!(true);
        }
        if let (Some(cache_key), Some(exp_obj)) = (&matched_cache_key, merged.as_object_mut()) {
            if let Some(cached) = models.get(cache_key).and_then(Value::as_object) {
                backfill_cached_model_fields(exp_obj, cached);
                if cache_key == id && !has_private_model_route(exp) { apply_cached_limits(exp_obj,cached); }
            }
        }
        models.insert(id.clone(), merged);
    }
}

fn enrich_non_preset_tree(node: &mut Value, prefix: &str, cached: Option<&Map<String, Value>>) {
    let Some(map) = node.as_object_mut() else { return };
    for (key, value) in map.iter_mut() {
        let full_id = if prefix.is_empty() { key.clone() } else { format!("{prefix}/{key}") };
        if !super::config::is_model_config(value) {
            enrich_non_preset_tree(value, &full_id, cached);
            continue;
        }
        clear_auto_fields(value);
        let cached_entry = cached.and_then(|c| {
            exact_key(c, &full_id)
                .and_then(Value::as_object)
        });
        if let Some(cached_entry) = cached_entry {
            let private_route=has_private_model_route(value);
            if let Some(obj) = value.as_object_mut() {
                // 自定义 provider 也会缓存 models.dev，手填值仍优先，且不借用原厂协议。
                if cached.and_then(|c| c.get(&full_id)).is_some() && !private_route { apply_cached_limits(obj,cached_entry); }
                if let Some(name) = cached_entry.get("name") { obj.entry("name").or_insert_with(|| name.clone()); }
                backfill_cached_reasoning_denial(obj, cached_entry);
                let cached_has_variants = cached_entry.get("variants").and_then(Value::as_object).is_some_and(|v| !v.is_empty());
                let exp_has_variants = obj.get("variants").and_then(Value::as_object).is_some_and(|v| !v.is_empty());
                let reasoning_disabled = obj.get("reasoning") == Some(&json!(false))
                    || obj.get("options").and_then(|o| o.get("supportsReasoningEffort")) == Some(&json!(false));
                if cached_has_variants && !exp_has_variants && !reasoning_disabled {
                    if let Some(v) = cached_entry.get("variants") {
                        obj.insert("variants".into(), v.clone());
                    }
                    if !obj.contains_key("reasoning") {
                        if let Some(r) = cached_entry.get("reasoning") {
                            obj.insert("reasoning".into(), r.clone());
                        }
                    }
                    if let Some(cached_opts) = cached_entry.get("options").and_then(Value::as_object) {
                        let mut opts = cached_opts.clone();
                        if let Some(exp_opts) = obj.get("options").and_then(Value::as_object) {
                            opts.extend(exp_opts.clone());
                        }
                        obj.insert("options".into(), Value::Object(opts));
                    }
                }
            }
        }
        enrich_single_builtin_capability(&full_id, value, true, false);
    }
}

fn collect_leaf_model_ids(node: &Value, prefix: &str, out: &mut Vec<String>) {
    let Some(map) = node.as_object() else { return };
    for (key, value) in map {
        let full_id = if prefix.is_empty() { key.clone() } else { format!("{prefix}/{key}") };
        if super::config::is_model_config(value) {
            out.push(full_id);
        } else {
            collect_leaf_model_ids(value, &full_id, out);
        }
    }
}

/// Retain only the actual AGY directory IDs. A manual row can change the local
/// display/budget, but cannot invent capability, change transport, or impersonate another account.
fn native_agy_models(models: &mut Map<String, Value>, explicit: &mut Map<String, Value>) {
    explicit.retain(|id, _| models.contains_key(id));
    for row in explicit.values_mut() {
        if let Some(row) = row.as_object_mut() {
            row.retain(|key, _| matches!(key.as_str(), "name" | "limit" | "fieldSources"));
        }
    }
    // Start from the native row itself so a display-name/budget override cannot lose
    // ACP-reported modalities, thinking flags, variants, capabilities or hard caps.
    for (id, row) in explicit.iter() {
        let Some(model) = models.get_mut(id).and_then(Value::as_object_mut) else { continue };
        if let Some(name) = row["name"].as_str().filter(|name| !name.trim().is_empty()) {
            model.insert("name".into(), json!(name));
        }
        for key in ["context", "output"] {
            if let Some(n) = output_tokens(&row["limit"][key]) {
                let limit = model.entry("limit").or_insert_with(|| json!({}));
                if !limit.is_object() { *limit = json!({}); }
                limit[key] = json!(n);
            }
        }
        if row["fieldSources"].is_object() { model.insert("fieldSources".into(), row["fieldSources"].clone()); }
    }
    for model in models.values_mut() {
        model["api"] = json!("agy-acp");
        model["nativeSubscription"] = json!(true);
    }
}

/// 补齐预设 provider 的默认值并合并缓存的模型（同步，供 load_config 调用）。
pub(crate) fn expand(config: &mut Value, nova_root: &Path) {
    let cache = scoped_cache(read_cache(nova_root), config, nova_root);
    let Some(providers) = config.get_mut("provider").and_then(Value::as_object_mut) else {
        return;
    };
    // Retired subscription configs must not fall through to the generic HTTP transport.
    providers.retain(|_, provider| {
        !matches!(provider["preset"].as_str(), Some("antigravity" | "devin"))
            && !matches!(provider["api"].as_str(), Some("antigravity" | "devin"))
    });
    let env = super::config::process_env();
    let mut native_account_names: Option<std::collections::HashMap<String, String>> = None;
    for (id, provider) in providers.iter_mut() {
        let mut explicit = flatten_model_map(&provider["models"]);
        for model in explicit.values_mut() { clear_auto_fields(model); }
        let Some(preset) = preset_of(provider) else {
            let cached = cache.get(id.as_str()).and_then(|entry| entry.get("models")).and_then(Value::as_object);
            if let Some(models_val) = provider.get_mut("models") {
                enrich_non_preset_tree(models_val, "", cached);
            }
            super::config::apply_context_rules(provider, &explicit);
            continue;
        };
        if preset.id == "agy-acp" {
            let Ok(options) = agy_provider_options(provider) else {
                provider["models"] = json!({});
                continue;
            };
            let mut models = cache[id.as_str()]["models"].as_object().cloned().unwrap_or_default();
            native_agy_models(&mut models, &mut explicit);
            let Some(object) = provider.as_object_mut() else { continue };
            if !object.get("name").and_then(Value::as_str).is_some_and(|name| !name.trim().is_empty()) {
                // A model picker must distinguish two unnamed AGY providers even
                // if their account nicknames match. Read only dedicated public labels,
                // once per expansion, not credentials or local profile paths.
                let labels = native_account_names.get_or_insert_with(|| {
                    super::agy_acp_provider::accounts(nova_root).into_iter().filter_map(|account| {
                        Some((account["id"].as_str()?.to_owned(), account["name"].as_str()?.to_owned()))
                    }).collect()
                });
                let account_id = options["agyAccount"].as_str().unwrap_or("default");
                let name = labels.get(account_id).map(String::as_str).unwrap_or_else(|| {
                    if account_id.starts_with("cli_") {"反重力 CLI 账号"} else {"未找到账号"}
                });
                object.insert("name".into(), json!(format!("AGY · {name} ({id})")));
            }
            for key in ["npm", "localAuth", "relayServer", "relayModel", "relayPath", "relayPreset", "relayApi"] { object.remove(key); }
            object.insert("preset".into(), json!("agy-acp"));
            object.insert("api".into(), json!("agy-acp"));
            object.insert("options".into(), options);
            object.insert("models".into(), Value::Object(models));
            super::config::apply_context_rules(provider, &explicit);
            continue;
        }
        if let Some(source) = local_source(preset.id) {
            match resolve_local(provider, source, &env, nova_root) {
                Ok(mut local) => {
                    let cached_models = cache[id.as_str()]["models"].as_object().cloned().unwrap_or_default();
                    let mut models = cached_models.clone();
                    let mut imported = local["models"].as_object().unwrap().clone();
                    for entry in imported.values_mut() { clear_auto_fields(entry); }
                    merge_local_models(&mut models, &imported);
                    if local["localAuth"] == "claude-code" {
                        let mut explicit = explicit.clone();
                        for (id, model) in &mut explicit {
                            if claude_alias_family(id).is_some() {
                                if let Some(model) = model.as_object_mut() { model.remove("localModel"); }
                            }
                        }
                        merge_local_models(&mut models, &explicit);
                        // 未获取目录的 alias 保留选择，但没有 localModel；stream 必须拒绝而非发送 alias。
                    } else {
                        // 迁移项只声明原模型/档位；不能用这个稀疏定义抹掉目录中的模态和限额。
                        merge_local_models(&mut models, &explicit);
                    }
                    if matches!(source, "codex" | "claude-code") {
                        for (mid, entry) in models.iter_mut() {
                            if !cached_models.contains_key(mid) {
                                enrich_single_builtin_capability(mid, entry, true, true);
                            }
                        }
                    }
                    // 团队中转路径/预设由服务端 /v2/provider 告知（旧服务端无该接口时沿用 /cc）。
                    if let Some(server) = local["relayServer"].as_str().map(str::to_string) {
                        if let Some(path) = cache[id.as_str()]["relayPath"].as_str().filter(|p| !p.trim().is_empty()) {
                            local["options"]["baseURL"] = json!(format!("{server}{path}"));
                        }
                        if let Some(preset_name) = cache[id.as_str()]["relayPreset"].as_str().filter(|p| !p.trim().is_empty()) {
                            local["relayPreset"] = json!(preset_name);
                        }
                        if let Some(api_name) = cache[id.as_str()]["relayApi"].as_str().filter(|a| !a.trim().is_empty()) {
                            local["api"] = json!(api_name);
                        }
                        for model in models.values_mut() {
                            if let Some(path) = model["relayPath"].as_str() {
                                model["options"]["baseURL"] = json!(format!("{server}{path}"));
                            }
                        }
                    }
                    local["models"] = json!(models);
                    super::config::apply_context_rules(&mut local, &explicit);
                    *provider = local;
                }
                Err(error) => {
                    eprintln!("[lyra] {id}：{error}");
                    provider["models"] = json!({});
                }
            }
            continue;
        }
        let Some(object) = provider.as_object_mut() else { continue };
        object.entry("name").or_insert_with(|| json!(preset.name));
        object.entry("api").or_insert_with(|| json!(DEFAULT_API));
        let options = object.entry("options").or_insert_with(|| json!({}));
        if !preset.base_url.is_empty()
            && options.get("baseURL").or_else(|| options.get("baseUrl")).and_then(Value::as_str).unwrap_or("").is_empty()
        {
            options["baseURL"] = json!(preset.base_url);
        }
        let mut models = cache.get(id.as_str()).and_then(|entry| entry.get("models")).and_then(Value::as_object).cloned().unwrap_or_default();
        merge_preset_models(&mut models, &explicit);
        for (mid, entry) in models.iter_mut() {
            if explicit.contains_key(mid) {
                enrich_single_builtin_capability(mid, entry, true, false);
            }
        }
        if preset.id == "opendesign" {
            align_opendesign_eco(&mut models);
        }
        object.insert("models".into(), Value::Object(models));
        super::config::apply_context_rules(provider, &explicit);
    }
}

/// OpenDesign 的 eco（及 eco-1214 等日期快照）是同族 `deepseek-v4.1-flash` 的廉价后端，上游目录却没给它任何能力
/// （连 name 都空，也没有图片模态）。继承基础能力，保留 Eco 自己的限额和用户配置。
fn align_opendesign_eco(models: &mut Map<String, Value>) {
    const BASE: &str = "deepseek-v4.1-flash";
    let eco_keys: Vec<String> = models
        .keys()
        .filter(|k| {
            k.eq_ignore_ascii_case("deepseek-v4.1-flash-eco")
                || strip_date_snapshot_suffix(k)
                    .is_some_and(|b| b.eq_ignore_ascii_case("deepseek-v4.1-flash-eco"))
        })
        .cloned()
        .collect();
    for key in eco_keys {
        let dated = strip_date_snapshot_suffix(&key).map(|prefix| format!("{BASE}{}", &key[prefix.len()..]));
        let closest = dated.as_deref().and_then(|id| models.get(id)).or_else(|| models.get(BASE)).or_else(|| {
            let mut candidates = models.iter().filter(|(id, _)| strip_date_snapshot_suffix(id) == Some(BASE));
            let (_, base) = candidates.next()?;
            candidates.next().is_none().then_some(base)
        });
        let Some(base) = closest.cloned() else { continue };
        let Some(eco) = models.get_mut(&key) else { continue };
        let name = match eco.get("name").and_then(Value::as_str) {
            Some(name) if !name.trim().is_empty() && !name.eq_ignore_ascii_case(&key) => name.to_string(),
            _ => "DeepSeek V4.1 Flash Eco".to_string(),
        };
        // Legacy DeepSeek display metadata may be absent in persisted caches. Capability-only:
        // a sibling's API, base URL, headers, caps and arbitrary variant/config options are its own.
        if eco.get("modalities").is_none() && base.get("modalities").is_some() {
            eco["modalities"] = base["modalities"].clone();
        }
        if eco["reasoning"] != false && eco.pointer("/options/supportsReasoningEffort") != Some(&Value::Bool(false))
            && eco.get("variants").is_none() && !has_private_model_route(eco) && !has_private_model_route(&base) {
            let variants: Map<_, _> = base["variants"].as_object().into_iter().flatten()
                .filter(|(k, v)| v["reasoningEffort"].as_str() == Some(k.as_str()))
                .map(|(k, _)| (k.clone(), json!({"reasoningEffort": k}))).collect();
            if !variants.is_empty() && base["reasoning"] != false {
                eco["reasoning"] = json!(true);
                eco["variants"] = json!(variants);
                for flag in ["supportsReasoningEffort","supportsThinkingToggle","requiresReasoningContentOnAssistantMessages"] {
                    if eco["options"].get(flag).is_none() && base["options"][flag].is_boolean() {
                        eco["options"][flag] = base["options"][flag].clone();
                    }
                }
            }
        }
        eco["name"] = json!(name);
    }
}

fn fingerprint(parts: &[&str]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

fn local_auth_fingerprint(source: &str, env: &std::collections::HashMap<String, String>) -> Result<String, String> {
    let auth = super::local_auth::credentials(source, env)?;
    // 仅哈希进入缓存指纹；账号 routing headers 或登录 token 变化都必须使 TTL 失效。
    Ok(fingerprint(&[&auth.key, &json!(auth.headers).to_string()]))
}

/// 拉取过期（超过 TTL 或 Base URL/Key 变化）的预设 provider 模型列表并写回缓存，失败保留旧缓存。
/// force（设置页「获取模型」）无视 TTL 立即拉取，并把失败原因返回给调用方；返回缓存是否有更新。
pub(crate) async fn refresh(http: &reqwest::Client, nova_root: &Path, config: &Value, force: bool) -> Result<bool, String> {
    refresh_inner(http, nova_root, config, force, true, None).await.map(|(changed, _)| changed)
}

pub(crate) async fn fetch_for_settings(http: &reqwest::Client, root: &Path, id: &str, draft: &Value) -> Result<(bool, Value), String> {
    fetch_for_settings_with_catalog(http, root, id, draft, None).await
}

async fn fetch_for_settings_with_catalog(http: &reqwest::Client, root: &Path, id: &str, draft: &Value, catalog: Option<Value>) -> Result<(bool, Value), String> {
    let saved = saved_config(root)?;
    // Same connection: fetch the saved provider, never persist unsaved manual IDs or other fields.
    // New/changed connection: still permit a preview, but never commit it on behalf of the saved one.
    let provider = saved["provider"].get(id).filter(|p| connection_key(p) == connection_key(draft));
    let config = json!({ "provider": { id: provider.unwrap_or(draft) } });
    let (changed, result) = refresh_inner(http, root, &config, true, provider.is_some(), catalog).await?;
    Ok((changed, result[id]["models"].clone()))
}

async fn refresh_inner(http: &reqwest::Client, nova_root: &Path, config: &Value, force: bool,
    persist: bool, mut models_dev: Option<Value>) -> Result<(bool, Value), String> {
    let Some(providers) = config.get("provider").and_then(Value::as_object) else { return Ok((false, json!({}))) };
    let started = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let env = super::config::process_env();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut cache = scoped_cache(read_cache(nova_root), config, nova_root);
    // Remember what was fetched, not whichever external account happens to exist at commit time.
    let launch_scopes: std::collections::HashMap<_, _> = providers.iter()
        .filter_map(|(id, p)| cache_scope(nova_root, p).map(|scope| (id.as_str(), scope))).collect();
    let mut updated = Vec::new();
    let mut changed = false;
    let mut errors = Vec::new();
    for (id, provider) in providers {
        if matches!(provider["preset"].as_str(), Some("antigravity" | "devin"))
            || matches!(provider["api"].as_str(), Some("antigravity" | "devin")) { continue; }
        if is_agy_provider(provider) {
            let native = match agy_provider_options(provider) {
                Ok(options) => options,
                Err(error) => { if force { errors.push(format!("{id}：{error}")); } continue; }
            };
            let Some(scope) = launch_scopes.get(id.as_str()) else {
                if force { errors.push(format!("{id}：AGY ACP 账号或连接配置无效")); }
                continue;
            };
            let print = fingerprint(&["agy-native-v1", scope]);
            if !force && cache_fresh(&cache[id.as_str()], &print, now) { continue; }
            match super::agy_acp_provider::fetch_models(nova_root, &native).await {
                Ok(mut models) => {
                    // Check generation even for unsaved preview; a login racing the list cannot
                    // make old-account observations visible in the changed account's draft.
                    if cache_scope(nova_root, provider).as_ref() != Some(scope) {
                        if force { errors.push(format!("{id}：AGY ACP 账号认证发生变化，请重新获取。")); }
                        continue;
                    }
                    native_agy_models(&mut models, &mut Map::new());
                    cache[id.as_str()] = json!({ "fingerprint": print, "fetchedAt": now, "models": models, "noCatalog": false, "providersMissing": false });
                    updated.push(id.clone());
                    changed = true;
                }
                Err(error) => {
                    if force { errors.push(format!("{id}：{error}")); }
                    else { eprintln!("[lyra] AGY ACP 模型目录刷新失败"); }
                }
            }
            continue;
        }
        let Some(preset) = preset_of(provider) else {
            if matches!(provider["preset"].as_str(), Some("antigravity" | "devin"))
                || matches!(provider["api"].as_str(), Some("antigravity" | "devin"))
            {
                continue;
            }
            let mut leaf_ids = Vec::new();
            if let Some(models_val) = provider.get("models") {
                collect_leaf_model_ids(models_val, "", &mut leaf_ids);
            }
            if leaf_ids.is_empty() {
                continue;
            }
            let api_str = provider["api"].as_str().unwrap_or(DEFAULT_API);
            let models_sig = leaf_ids.join(",");
            let print = fingerprint(&["22", "manual", api_str, &models_sig]);
            if !force && cache_fresh(&cache[id.as_str()], &print, now) {
                continue;
            }
            if models_dev.is_none() {
                if let Ok(meta) = models_dev_directory(http).await {
                    models_dev = Some(meta);
                }
            }
            let no_catalog = incomplete_directory(models_dev.as_ref());
            let data: Vec<Value> = leaf_ids.iter().map(|mid| json!({ "id": mid })).collect();
            let base = provider["options"]["baseURL"].as_str().or(provider["options"]["baseUrl"].as_str()).unwrap_or("");
            let base = crate::lyra_complete::resolve_env_string(base,&env).unwrap_or_default();
            let owner = provider_for_endpoint(models_dev.as_ref(), &base).unwrap_or("");
            let mut models = convert(&json!({ "data": data }), None, models_dev.as_ref(), owner);
            if api_str != DEFAULT_API {
                for (mid, model) in &mut models {
                    if model["reasoning"] == true {
                        configure_reasoning(
                            model,
                            mid,
                            api_str,
                            "",
                            reasoning_catalog_model(models_dev.as_ref(), mid)
                                .and_then(|info| info["reasoning_options"].as_array()),
                        );
                        if model.pointer("/options/supportsThinkingToggle") == Some(&json!(false)) {
                            if let Some(vars) = model.get_mut("variants").and_then(Value::as_object_mut) {
                                vars.remove("none");
                            }
                        }
                    }
                }
            }
            cache[id.as_str()] = json!({ "fingerprint": print, "fetchedAt": now, "models": models,
                "noCatalog": no_catalog, "providersMissing": models_dev.as_ref().is_none_or(|c| c[PARTIAL]=="providers") });
            updated.push(id.clone());
            changed = true;
            continue;
        };
        let local;
        let provider = if let Some(source) = local_source(preset.id) {
            local = match resolve_local(provider, source, &env, nova_root) {
                Ok(local) => local,
                Err(error) => {
                    if force { errors.push(format!("{id}：{error}")); }
                    else { eprintln!("[lyra] {id}：{error}"); }
                    continue;
                }
            };
            &local
        } else { provider };
        let option = |key: &str| {
            provider.pointer(&format!("/options/{key}")).and_then(Value::as_str).unwrap_or("")
        };
        let base_url = crate::lyra_complete::resolve_env_string(
            Some(option("baseURL")).filter(|s| !s.is_empty()).unwrap_or(option("baseUrl")),
            &env,
        )
        .unwrap_or_default();
        let base_url = if base_url.is_empty() { preset.base_url.to_string() } else { base_url };
        let api_key = crate::lyra_complete::resolve_env_string(option("apiKey"), &env).unwrap_or_default();
        // 转换规则升级：旧缓存缺少模型私有参数，不能继续沿用六小时。
        let headers = provider["options"]["headers"].to_string();
        let local_models = if local_source(preset.id).is_some() { provider["models"].to_string() } else { String::new() };
        let auth_print = if let Some(source) = provider["localAuth"].as_str() {
            let (source, env) = (source.to_string(), env.clone());
            match tokio::task::spawn_blocking(move || local_auth_fingerprint(&source, &env)).await
                .unwrap_or_else(|_| Err("读取本地登录失败".into())) {
                Ok(print) => print,
                Err(error) => {
                    if force { errors.push(format!("{id}：{error}")); }
                    else { eprintln!("[lyra] {id}：{error}"); }
                    continue; // 登录失效仍保留旧目录，但不能以 TTL 新鲜为由跳过认证检查。
                }
            }
        } else { String::new() };
        let mut team_provider_info: Option<Option<Value>> = None;
        let team_provider_sig = if preset.id == "server-support" {
            let server = provider["relayServer"].as_str().unwrap_or("");
            match get_json_opt_404(http, &format!("{server}/v2/provider"), &api_key).await {
                Ok(info) => {
                    let sig = info.as_ref().map(Value::to_string).unwrap_or_default();
                    team_provider_info = Some(info);
                    sig
                }
                Err(error) => {
                    if force { errors.push(format!("{id}：{error}")); }
                    else { eprintln!("[lyra] {id}：{error}"); }
                    continue;
                }
            }
        } else { String::new() };
        // 刷新旧的输出上限（包含 server-support 中转的 OpenDesign）。
        let explicit_models_sig = if local_source(preset.id).is_none() { provider["models"].to_string() } else { String::new() };
        let print = fingerprint(&["22", preset.id, &base_url, &api_key, &headers, &local_models, &explicit_models_sig,
            provider["api"].as_str().unwrap_or(""), provider["localAuth"].as_str().unwrap_or(""), &auth_print, &team_provider_sig]);
        if !force && cache_fresh(&cache[id.as_str()], &print, now) {
            continue;
        }
        let mut team_meta: Option<(String, String, String)> = None;
        let result = if preset.id == "codebuddy" {
            let result = super::codebuddy_provider::models(&provider["options"], force).await;
            if result.is_ok() && models_dev.is_none() {
                models_dev = models_dev_directory(http).await.ok();
            }
            result.map(|mut models| {
                for (id, m) in &mut models {
                    if let Some(obj) = m.as_object_mut() {
                        obj.remove("limit");
                        if let Some(limit) = catalog_limits(models_dev.as_ref().and_then(|c| c["codebuddy"]["models"].as_object()), models_dev.as_ref(), id) {
                            obj.insert("limit".into(), limit);
                        }
                    }
                }
                models
            })
        } else if preset.id == "server-support" {
            match fetch_team_models(
                http,
                preset,
                provider["relayServer"].as_str().unwrap_or(""),
                &api_key,
                team_provider_info.flatten(),
                &mut models_dev,
            ).await {
                Ok(team) => {
                    team_meta = Some((team.relay_path, team.relay_preset, team.relay_api));
                    Ok(team.models)
                }
                Err(error) => Err(error),
            }
        } else if local_source(preset.id).is_some() {
            fetch_local_models(http, provider.clone(), &mut models_dev, &env).await
        } else {
            match super::config::resolve_headers(&Value::Null, provider, &env) {
                Ok(headers) => fetch_models_with_headers(http, preset, &base_url, &api_key, &mut models_dev, &headers, false).await,
                Err(err) => Err(err),
            }
        };
        match result {
            Ok(models) => {
                let no_catalog = incomplete_directory(models_dev.as_ref());
                let mut models = models;
                if provider["localAuth"].is_string() {
                    for model in models.values_mut() { model["nativeSubscription"] = json!(true); }
                }
                if local_source(preset.id).is_none() {
                    let mut extra_ids = Vec::new();
                    if let Some(models_val) = provider.get("models") {
                        collect_leaf_model_ids(models_val, "", &mut extra_ids);
                    }
                    let missing: Vec<Value> = extra_ids
                        .into_iter()
                        .filter(|mid| !models.contains_key(mid))
                        .map(|mid| json!({ "id": mid }))
                        .collect();
                    if !missing.is_empty() {
                        let actual=actual_catalog_provider(models_dev.as_ref(),preset,&base_url);
                        let meta = models_dev.as_ref().and_then(|all| all.get(actual));
                        let extra = convert_with_capacity(&json!({ "data": missing }), meta, models_dev.as_ref(), preset.id,actual);
                        for (mid, entry) in extra {
                            models.entry(mid).or_insert(entry);
                        }
                    }
                }
                // 目录没拉到时，降级结果不能抹掉之前缓存里的能力（思考强度等）；按同名模型沿用，短 TTL 后重试。
                if no_catalog && cache[id.as_str()]["noCatalog"] != true {
                    for (name, model) in models.iter_mut() {
                        if let Some(old) = cache[id.as_str()]["models"].get(name) {
                            for field in ["modalities", "reasoning", "options", "variants"] {
                                if field != "modalities" && (model["reasoning"] == false
                                    || model.pointer("/options/supportsReasoningEffort") == Some(&Value::Bool(false))) { continue; }
                                if model.get(field).is_none() && old.get(field).is_some() { model[field] = old[field].clone(); }
                            }
                        }
                    }
                }
                let mut entry = json!({ "fingerprint": print, "fetchedAt": now, "models": models,
                    "noCatalog": no_catalog, "providersMissing": models_dev.as_ref().is_none_or(|c| c[PARTIAL]=="providers") });
                if let Some((relay_path, relay_preset, relay_api)) = team_meta {
                    entry["relayPath"] = json!(relay_path);
                    if !relay_preset.is_empty() {
                        entry["relayPreset"] = json!(relay_preset);
                    }
                    if !relay_api.is_empty() {
                        entry["relayApi"] = json!(relay_api);
                    }
                }
                cache[id.as_str()] = entry;
                updated.push(id.clone());
                changed = true;
            }
            Err(error) if force => errors.push(format!("{id}：{error}")),
            Err(error) => eprintln!("[lyra] 拉取 {id} 模型列表失败：{error}"),
        }
    }
    if !errors.is_empty() && updated.is_empty() { return Err(errors.join("；")); }
    if !persist { changed = false; }
    if changed {
        static COMMIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = COMMIT.lock().map_err(|_| "模型目录写入被中断")?;
        let dir = nova_root.join("alkaid");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let file_lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(dir.join("models-cache.lock")).map_err(|e| e.to_string())?;
        file_lock.lock().map_err(|e| e.to_string())?;
        let saved = saved_config(nova_root)?;
        let mut merged = read_cache(nova_root);
        changed = false;
        for id in updated {
            let Some(key) = launch_scopes.get(id.as_str()).map(String::as_str) else { continue };
            let current = saved["provider"].get(&id);
            if current.and_then(|p| cache_scope(nova_root, p)).as_deref() != Some(key)
                || current.is_none_or(|p| model_selection(p) != model_selection(&providers[&id])) {
                if force { errors.push(format!("{id}：获取期间已保存的接入或模型选择发生变化，请重新获取。")); }
                continue;
            }
            if merged[&id]["started"].as_u64().unwrap_or(0) > started {
                if merged[&id]["connection"] == key { cache[&id] = merged[&id].clone(); }
                continue;
            }
            let previous=merged[&id]["connection"].as_str()==Some(key)
                && ["relayPath","relayPreset","relayApi"].iter().all(|f| merged[&id][*f]==cache[&id][*f]);
            let no_catalog=cache[&id]["noCatalog"]==true;
            let providers_missing=cache[&id]["providersMissing"]==true;
            if let Some(rows) = cache[&id]["models"].as_object_mut() {
                let native = is_agy_provider(current.unwrap());
                if previous && !native {
                    retain_omitted_hard_caps(rows, &merged[&id]);
                    if no_catalog { retain_directory_on_outage(rows,&merged[&id],providers_missing); }
                }
                // Cold-cache migration trusts only the same persisted provider and exact model.
                let saved_provider=current.unwrap();
                if !native && preset_of(saved_provider).and_then(|p| local_source(p.id)).is_none() {
                    let saved_rows=flatten_model_map(&saved_provider["models"]);
                    retain_omitted_hard_caps(rows,&json!({"connection":key,"models":saved_rows}));
                }
            }
            cache[&id]["connection"] = json!(key);
            cache[&id]["started"] = json!(started);
            merged[&id] = cache[&id].clone();
            changed = true;
        }
        if changed {
            use std::io::Write;
            let path = cache_path(nova_root);
            let dir = path.parent().unwrap();
            let write = || -> std::io::Result<()> {
                std::fs::create_dir_all(dir)?;
                let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
                tmp.write_all(merged.to_string().as_bytes())?;
                tmp.persist(&path)?;
                Ok(())
            };
            write().map_err(|e| format!("写入模型目录失败：{e}"))?;
        }
    }
    if errors.is_empty() { Ok((changed, cache)) } else { Err(errors.join("；")) }
}

const NO_CATALOG_CACHE_TTL_SECS: u64 = 5 * 60;

// api.json describes a provider SKU; models.json is the independent original lab catalog.
const LAB_INDEX: &str = "/nova/labs";
const PARTIAL: &str = "/nova/partial";
fn directory_entries(providers: Option<Value>, labs: Option<Value>) -> Result<Value,String> {
    let providers = providers.filter(|v| v.as_object().is_some_and(|m| m.values().any(|p| p["models"].is_object())));
    let raw_labs = labs.as_ref().and_then(Value::as_object);
    let mut exact = Map::new();
    let mut lookup = Map::new();
    for (id, row) in raw_labs.into_iter().flatten() {
        let Some((owner,slug))=id.split_once('/') else { continue };
        if owner.is_empty() || slug.is_empty() || slug.contains('/') || row["id"].as_str()!=Some(id) { continue; }
        // Even entries with no limits take part in collision detection.
        exact.insert(id.clone(), row["limit"].clone());
        for candidate in [id.as_str(), slug] {
            let key=candidate.to_ascii_lowercase();
            if lookup.contains_key(&key) { lookup.insert(key,Value::Null); }
            else { lookup.insert(key,json!(id)); }
        }
    }
    let no_providers=providers.is_none(); let no_labs=exact.is_empty();
    if no_providers && no_labs { return Err("models.dev 两份目录均不可用".into()); }
    let mut out=providers.unwrap_or_else(|| json!({}));
    out[LAB_INDEX]=json!({"exact":exact,"lookup":lookup});
    if no_providers || no_labs { out[PARTIAL]=json!(if no_providers {"providers"} else {"labs"}); }
    Ok(out)
}
async fn models_dev_directory(http: &reqwest::Client) -> Result<Value,String> {
    let (p,l)=tokio::join!(get_json(http,"https://models.dev/api.json",""),get_json(http,"https://models.dev/models.json",""));
    directory_entries(p.ok(),l.ok())
}
fn incomplete_directory(c: Option<&Value>) -> bool { c.is_none_or(|v| v[PARTIAL].is_string()) }
fn lab_limit<'a>(catalog: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    let idx=&catalog?[LAB_INDEX];
    if let Some(m)=idx["exact"].get(id) { return Some(m); }
    if let Some((owner, slug)) = id.split_once('/') {
        if owner.is_empty() || slug.is_empty() || slug.contains('/') { return None; }
        // Some live lists qualify an exact model slug with the lab's alias or
        // display name (e.g. Moonshot). Resolve only recognized lab aliases,
        // never the slug of an unrelated owner or a different model variant.
        let owner = owner.to_ascii_lowercase();
        let author = if owner == "moonshot ai" { "moonshotai" } else { owner.as_str() };
        let aliases = author_provider_aliases(author);
        let mut matched = None;
        for lab in std::iter::once(owner.as_str())
            .chain(aliases.iter().copied().filter(|alias| *alias != owner.as_str())) {
            let key = format!("{lab}/{slug}").to_ascii_lowercase();
            let Some(row) = idx["lookup"].get(key) else { continue; };
            // A case-fold collision in the qualified lab index is ambiguous,
            // even when only one of the alternatives reports capacities.
            let candidate = row.as_str()?;
            if candidate.split_once('/').is_none_or(|(_, model_slug)| model_slug != slug) { continue; }
            let limit = idx["exact"].get(candidate)?;
            if matched.replace(limit).is_some() { return None; }
        }
        return matched;
    }
    let key=idx["lookup"].get(id.to_ascii_lowercase())?.as_str()?;
    if key.split_once('/').is_none_or(|(_,slug)| slug != id) { return None; }
    idx["exact"].get(key)
}

fn cache_fresh(entry: &Value, print: &str, now: u64) -> bool {
    let ttl = if entry["noCatalog"] == true { NO_CATALOG_CACHE_TTL_SECS } else { CACHE_TTL_SECS };
    entry["fingerprint"] == print && now.saturating_sub(entry["fetchedAt"].as_u64().unwrap_or(0)) < ttl
}

async fn get_json(http: &reqwest::Client, url: &str, api_key: &str) -> Result<Value, String> {
    let mut request = http.get(url).timeout(Duration::from_secs(30));
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }
    read_json(request, url).await
}

async fn read_json(request: reqwest::RequestBuilder, url: &str) -> Result<Value, String> {
    let response = request.send().await.map_err(|e| format!("{url}：{e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url} 返回 {status}"));
    }
    response.json().await.map_err(|e| format!("{url}：{e}"))
}

async fn get_json_opt_404(http: &reqwest::Client, url: &str, api_key: &str) -> Result<Option<Value>, String> {
    let mut request = http.get(url).timeout(Duration::from_secs(30));
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }
    let response = request.send().await.map_err(|e| format!("{url}：{e}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(format!("{url} 返回 {status}"));
    }
    response.json().await.map(Some).map_err(|e| format!("{url}：{e}"))
}

struct TeamModels {
    models: Map<String, Value>,
    relay_path: String,
    relay_preset: String,
    relay_api: String,
}

fn normalize_relay_path(raw: &str, default_path: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        default_path.to_string()
    } else if trimmed.starts_with('/') {
        trimmed.trim_end_matches('/').to_string()
    } else {
        format!("/{}", trimmed.trim_end_matches('/'))
    }
}

fn split_model_variant_spec(spec: &str) -> (&str, Option<&str>) {
    match spec.trim().rsplit_once("/variant/") {
        Some((base, variant)) if !base.trim().is_empty() && !variant.trim().is_empty() => (base.trim(), Some(variant.trim())),
        _ => (spec.trim(), None),
    }
}

fn find_relay_model_key<'a>(
    models: &'a Map<String, Value>,
    base_spec: &str,
    single_prefix: Option<&str>,
) -> Option<&'a String> {
    if let Some((key, _)) = models.iter().find(|(id, _)| id.eq_ignore_ascii_case(base_spec)) {
        return Some(key);
    }
    if let Some(prefix) = single_prefix.map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((head, tail)) = base_spec.split_once('/') {
            if head.eq_ignore_ascii_case(prefix) && !tail.is_empty() {
                if let Some((key, _)) = models.iter().find(|(id, _)| id.eq_ignore_ascii_case(tail)) {
                    return Some(key);
                }
            }
        }
    }
    models.iter().find_map(|(key, model)| {
        model["relayModel"]
            .as_str()
            .is_some_and(|raw| raw.eq_ignore_ascii_case(base_spec))
            .then_some(key)
    })
}

fn validate_model_variant(model_id: &str, model: &Value, variant: &str) -> bool {
    if model.get("variants").and_then(|v| v.get(variant)).is_some() {
        return true;
    }
    let effective_id = model["relayModel"].as_str().unwrap_or(model_id);
    super::config::is_deepseek_flash(effective_id) && super::config::boosted_effort(variant).is_some()
}

fn apply_server_specified_model(
    models: &mut Map<String, Value>,
    spec: &str,
    single_prefix: Option<&str>,
    flag_key: &str,
    variant_key: &str,
) -> Result<(), String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(());
    }
    let (base, variant) = split_model_variant_spec(spec);
    let key = find_relay_model_key(models, base, single_prefix)
        .cloned()
        .ok_or_else(|| format!("服务端指定的模型不存在：{spec}"))?;
    let model = models.get_mut(&key).unwrap();
    if let Some(variant) = variant {
        if !validate_model_variant(&key, model, variant) {
            return Err(format!("服务端指定的模型档位不支持：{spec}"));
        }
        model[variant_key] = json!(variant);
    }
    model[flag_key] = json!(true);
    Ok(())
}

fn apply_team_scene_routes(models: &mut Map<String, Value>, info: &Value, prefix: Option<&str>) -> Result<(), String> {
    // Pick discoverable metadata even if the primary disappeared from its upstream catalog.
    if let Some(chain) = info["modelCandidates"].as_array() {
        let variant = chain.first().and_then(Value::as_str).and_then(|s| split_model_variant_spec(s).1);
        let id = chain.iter().filter_map(Value::as_str).find_map(|spec| {
            let id = find_relay_model_key(models, split_model_variant_spec(spec).0, prefix)?;
            variant.is_none_or(|v| validate_model_variant(id, &models[id], v)).then(|| id.clone())
        }).ok_or("服务端 model 没有可用的候选模型")?;
        let model = models.get_mut(&id).unwrap();
        // Older relays advertise candidates but mount only the individual provider paths.
        if let Some(path) = info["modelRoute"].as_str().filter(|p| p.starts_with('/') && !p.starts_with("//")) {
            model["relayPath"] = json!(path);
        }
        model["serverModel"] = json!(true);
        if let Some(v) = variant { model["serverModelVariant"] = json!(v); }
    } else if let Some(spec) = info["model"].as_str() {
        apply_server_specified_model(models, spec, prefix, "serverModel", "serverModelVariant")?;
    }
    Ok(())
}

/// 团队中转仅做透传转发，不下发模型能力配置：
/// 先请求服务端 /v2/provider 获取中转路径、对应的 Nova preset（支持单/多 provider）以及服务端明确指定的模型，
/// 再复用对应 preset 的自适应模型列表与能力解析；仅当旧服务端返回 404 无此接口时回退 /cc。
async fn fetch_team_models(
    http: &reqwest::Client,
    preset: &Preset,
    server: &str,
    api_key: &str,
    info: Option<Value>,
    models_dev: &mut Option<Value>,
) -> Result<TeamModels, String> {
    if let Some(info) = info {
        let mut out = Map::new();
        let mut relay_path = normalize_relay_path(info["path"].as_str().unwrap_or(""), "/relay");
        let mut relay_preset = info["preset"].as_str().map(str::trim).unwrap_or("").to_string();
        let mut relay_api = info["api"].as_str().map(str::trim).unwrap_or("").to_string();
        let single_prefix = info["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| (!relay_preset.is_empty()).then_some(relay_preset.as_str()))
            .map(str::to_string);

        let provider_entries = info["providers"].as_array().filter(|list| !list.is_empty());
        if let Some(entries) = provider_entries {
            let multi = entries.len() > 1;
            let mut last_error = None;
            for (idx, entry) in entries.iter().enumerate() {
                let entry_id = entry["id"].as_str().map(str::trim).unwrap_or("");
                let entry_path = normalize_relay_path(entry["path"].as_str().unwrap_or(""), "/relay");
                let entry_preset = entry["preset"].as_str().map(str::trim).unwrap_or("");
                let entry_api = entry["api"].as_str().map(str::trim).unwrap_or("");
                if idx == 0 && !multi {
                    relay_path = entry_path.clone();
                    relay_preset = entry_preset.to_string();
                    relay_api = entry_api.to_string();
                }
                let target_preset = PRESETS.iter().find(|p| p.id == entry_preset).unwrap_or(preset);
                match fetch_models(http, target_preset, &format!("{server}{entry_path}"), api_key, models_dev).await {
                    Ok(models) => {
                        for (id, mut model) in models {
                            let full_id = if multi && !entry_id.is_empty() {
                                model["relayModel"] = json!(id);
                                format!("{entry_id}/{id}")
                            } else {
                                id
                            };
                            model["relayPath"] = json!(entry_path);
                            if !entry_preset.is_empty() {
                                model["relayPreset"] = json!(entry_preset);
                            }
                            if !entry_api.is_empty() && model.get("api").is_none() {
                                model["api"] = json!(entry_api);
                            }
                            out.entry(full_id).or_insert(model);
                        }
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            if multi {
                // 多 provider 时顶层不写单条 preset/api，避免 expand() 中首条污染其它 provider 默认协议。
                relay_preset.clear();
                relay_api.clear();
            }
            if out.is_empty() {
                return Err(last_error.unwrap_or_else(|| "服务端未返回可用模型".into()));
            }
            if let Some(error) = last_error {
                eprintln!("[lyra] 部分中转 provider 模型拉取失败：{error}");
            }
        } else {
            let target_preset = PRESETS.iter().find(|p| p.id == relay_preset).unwrap_or(preset);
            out = fetch_models(http, target_preset, &format!("{server}{relay_path}"), api_key, models_dev).await?;
        }

        let prefix_ref = if provider_entries.is_some_and(|e| e.len() > 1) {
            None
        } else {
            single_prefix.as_deref()
        };
        apply_team_scene_routes(&mut out, &info, prefix_ref)?;

        return Ok(TeamModels {
            models: out,
            relay_path,
            relay_preset,
            relay_api,
        });
    }
    let models = fetch_models(http, preset, &format!("{server}/cc"), api_key, models_dev).await?;
    Ok(TeamModels {
        models,
        relay_path: "/cc".into(),
        relay_preset: "commandcode".into(),
        relay_api: String::new(),
    })
}

fn resolve_server_scene_option(provider_id: &str, model_id: &str, model: &Value, explicit_variant: Option<&str>) -> String {
    let prefix = format!("{provider_id}/{model_id}");
    if let Some(v) = explicit_variant.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("{prefix}/variant/{v}");
    }
    let Some(variants) = model.get("variants").and_then(Value::as_object).filter(|m| !m.is_empty()) else {
        return prefix;
    };
    if let Some(default_effort) = model.pointer("/options/reasoningEffort").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if variants.contains_key(default_effort) {
            return format!("{prefix}/variant/{default_effort}");
        }
    }
    for preferred in ["medium", "high", "niu-m"] {
        if variants.contains_key(preferred) {
            return format!("{prefix}/variant/{preferred}");
        }
    }
    if let Some(first) = variants.keys().find(|k| k.as_str() != "none").or_else(|| variants.keys().next()) {
        return format!("{prefix}/variant/{first}");
    }
    prefix
}

/// 若服务端 /v2/provider 明确指定了简易模式模型（serverModel / serverCoding / serverComputer），
/// 返回解析后的三场景模型值供客户端简易模式自动同步。
pub(crate) fn server_scene_models(config: &Value) -> Option<Value> {
    let providers = config.get("provider")?.as_object()?;
    let (provider_id, provider) = providers
        .iter()
        .find(|(_, value)| value.get("preset").and_then(Value::as_str) == Some("server-support"))?;
    let models = provider.get("models")?.as_object()?;

    let (id, model) = models.iter().find(|(_, m)| m["serverModel"] == true)?;
    let selected = resolve_server_scene_option(provider_id, id, model, model["serverModelVariant"].as_str());
    Some(json!({"lightweight": selected, "coding": selected, "computer": selected}))
}

fn normalized_endpoint(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(),"http"|"https") || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || url.query().is_some() || url.fragment().is_some() { return None; }
    Some(url.as_str().trim_end_matches('/').to_string())
}

fn actual_catalog_provider<'a>(catalog: Option<&'a Value>, preset: &Preset, endpoint: &str) -> &'a str {
    if let Some(provider)=provider_for_endpoint(catalog,endpoint) { return provider; }
    if !preset.base_url.is_empty() && normalized_endpoint(endpoint)==normalized_endpoint(preset.base_url)
        && catalog.and_then(|c| c[preset.id]["api"].as_str()).is_none_or(|url| normalized_endpoint(url)==normalized_endpoint(endpoint)) {
        return preset.id;
    }
    ""
}

fn provider_for_endpoint<'a>(catalog: Option<&'a Value>, base_url: &str) -> Option<&'a str> {
    let target = normalized_endpoint(base_url)?;
    let mut hits = catalog?.as_object()?.iter().filter(|(_, v)| v["api"].as_str()
        .and_then(normalized_endpoint).as_deref() == Some(target.as_str()));
    let (id, _) = hits.next()?;
    hits.next().is_none().then_some(id.as_str())
}

async fn fetch_models(
    http: &reqwest::Client,
    preset: &Preset,
    base_url: &str,
    api_key: &str,
    models_dev: &mut Option<Value>,
) -> Result<Map<String, Value>, String> {
    fetch_models_with_headers(http, preset, base_url, api_key, models_dev, &Map::new(), true).await
}

async fn fetch_models_with_headers(http: &reqwest::Client, preset: &Preset, base_url: &str, api_key: &str,
    models_dev: &mut Option<Value>, headers: &Map<String, Value>, authenticated_relay: bool) -> Result<Map<String, Value>, String> {
    if base_url.is_empty() {
        return Err("缺少 Base URL".into());
    }
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let list = if headers.is_empty() { get_json(http, &url, api_key).await } else {
        let mut req = super::provider::local_api_client().get(&url).timeout(Duration::from_secs(30));
        if !api_key.is_empty() && !headers.keys().any(|k| k.eq_ignore_ascii_case("authorization")) {
            req = req.bearer_auth(api_key);
        }
        for (k, v) in headers {
            if let Some(v) = v.as_str() { req = req.header(k.as_str(), v); }
        }
        read_json(req, &url).await
    };
    if models_dev.is_none() {
        match models_dev_directory(http).await {
            Ok(meta) => *models_dev = Some(meta),
            Err(error) if preset.models_dev && list.is_err() => return Err(error),
            // 兼容端点以自己的 /models 为准，补充能力信息失败不能使列表不可用。
            Err(error) => eprintln!("[lyra] 模型能力信息暂不可用：{error}"),
        }
    }
    // Authenticated relay descriptors explicitly identify one upstream route; ordinary
    // provider capacities must be chosen using the actual normalized endpoint instead.
    let catalog_id = if authenticated_relay && preset.id != "server-support" { preset.id }
        else { actual_catalog_provider(models_dev.as_ref(),preset,base_url) };
    let meta = models_dev.as_ref().and_then(|all| all.get(catalog_id));
    let fallback = preset.models_dev && (!catalog_id.is_empty() && meta.is_some());
    let list = match list {
        Ok(list) => list,
        Err(error) if fallback => { eprintln!("[lyra] {}：{error}，改用已匹配的 models.dev 模型列表",preset.id);Value::Null },
        Err(error)=>return Err(error),
    };
    Ok(convert_with_capacity(&list, meta, models_dev.as_ref(), preset.id, catalog_id))
}

const BUILTIN_CAPABILITIES_RAW: &str = include_str!("builtin_model_capabilities.json");

fn builtin_model_capabilities() -> &'static Map<String, Value> {
    static TABLE: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let parsed: Value = serde_json::from_str(BUILTIN_CAPABILITIES_RAW).expect("valid builtin_model_capabilities.json");
        parsed
            .as_object()
            .expect("builtin_model_capabilities object")
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect()
    })
}

fn enrich_single_builtin_capability(id: &str, model: &mut Value, reasoning_only: bool, merge_existing_variants: bool) {
    let base_id = variant_base(id).unwrap_or(id);
    let bare = base_id.rsplit('/').next().unwrap_or(base_id).to_ascii_lowercase();
    if bare.is_empty() {
        return;
    }
    let Some(builtin) = builtin_model_capabilities().get(&bare) else {
        return;
    };
    let Some(obj) = model.as_object_mut() else {
        return;
    };
    if !reasoning_only {
        if !obj.contains_key("modalities") {
            if let Some(mods) = builtin.get("modalities") {
                obj.insert("modalities".into(), mods.clone());
            }
        }
    }
    let reasoning_disabled = obj.get("reasoning") == Some(&json!(false))
        || obj.get("options").and_then(|o| o.get("supportsReasoningEffort")) == Some(&json!(false));
    if reasoning_disabled {
        return;
    }
    if !obj.contains_key("reasoning") {
        if let Some(r) = builtin.get("reasoning").filter(|v| v.as_bool() == Some(true) || !reasoning_only) {
            obj.insert("reasoning".into(), r.clone());
        }
    }
    if let Some(bvars) = builtin.get("variants").and_then(Value::as_object).filter(|v| !v.is_empty()) {
        let has_variants = obj.get("variants").and_then(Value::as_object).is_some_and(|v| !v.is_empty());
        if !has_variants {
            obj.insert("variants".into(), Value::Object(bvars.clone()));
        } else if merge_existing_variants {
            let mut merged = bvars.clone();
            if let Some(existing) = obj.get("variants").and_then(Value::as_object) {
                merged.extend(existing.clone());
            }
            obj.insert("variants".into(), Value::Object(merged));
        }
    }
    if let Some(bopts) = builtin.get("options").and_then(Value::as_object) {
        let mut opts = bopts.clone();
        if let Some(existing) = obj.get("options").and_then(Value::as_object) {
            opts.extend(existing.clone());
        }
        obj.insert("options".into(), Value::Object(opts));
    }
    if obj.get("reasoning") == Some(&json!(true))
        && obj.get("variants").and_then(Value::as_object).is_some_and(|v| !v.is_empty())
        && obj.get("options").and_then(|o| o.get("supportsReasoningEffort")).is_none()
    {
        let mut opts = obj.get("options").and_then(Value::as_object).cloned().unwrap_or_default();
        opts.insert("supportsReasoningEffort".into(), json!(true));
        obj.insert("options".into(), Value::Object(opts));
    }
}

fn author_provider_aliases(author: &str) -> &'static [&'static str] {
    match author {
        "openai" => &["openai"],
        "anthropic" => &["anthropic"],
        "deepseek" | "deepseek-ai" => &["deepseek"],
        "google" => &["google"],
        "xai" | "x-ai" => &["xai"],
        "zhipuai" | "zai" | "z-ai" | "thudm" => &["zhipuai", "zai"],
        "moonshotai" | "moonshotai-cn" | "moonshot" | "kimi" => &["moonshotai", "moonshotai-cn"],
        "alibaba" | "alibaba-cn" | "qwen" => &["alibaba", "alibaba-cn"],
        "minimax" | "minimax-cn" | "minimaxai" => &["minimax", "minimax-cn"],
        _ => &[],
    }
}

fn is_first_party_provider(provider: &str) -> bool {
    matches!(
        provider.to_ascii_lowercase().as_str(),
        "openai" | "anthropic" | "deepseek" | "google" | "xai"
            | "zhipuai" | "zai" | "moonshotai" | "moonshotai-cn"
            | "alibaba" | "alibaba-cn" | "minimax" | "minimax-cn"
    )
}

enum OwnerCatalogLookup<'a> {
    Hit(&'a Value),
    Ambiguous,
    Miss,
}

fn present_model_name(entry: &Value) -> Option<&str> {
    entry["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| entry["display_name"].as_str().filter(|s| !s.trim().is_empty()))
}

fn find_owner_catalog_model<'a>(
    catalog: &'a Map<String, Value>,
    owner: &str,
    ckey: &str,
    canonical: Option<&str>,
) -> OwnerCatalogLookup<'a> {
    let owner_lower = owner.to_ascii_lowercase();
    let aliases = author_provider_aliases(&owner_lower);
    let candidates: Vec<&str> = if aliases.is_empty() { vec![owner_lower.as_str()] } else { aliases.to_vec() };
    let provider_models = |provider_key: &str| -> Option<&'a Map<String, Value>> {
        catalog
            .get(provider_key)
            .or_else(|| catalog.iter().find(|(k, _)| k.eq_ignore_ascii_case(provider_key)).map(|(_, v)| v))
            .and_then(|info| info["models"].as_object())
    };
    if !ckey.is_empty() {
        let mut deprecated_exact = None;
        for provider_key in &candidates {
            let Some(models) = provider_models(provider_key) else { continue };
            let exact = models
                .get(ckey)
                .or_else(|| models.iter().find(|(k, _)| k.eq_ignore_ascii_case(ckey)).map(|(_, m)| m));
            if let Some(exact) = exact {
                if exact["status"].as_str() != Some("deprecated") {
                    return OwnerCatalogLookup::Hit(exact);
                }
                if deprecated_exact.is_none() {
                    deprecated_exact = Some(exact);
                }
            }
        }
        if let Some(exact) = deprecated_exact {
            return OwnerCatalogLookup::Hit(exact);
        }
    }
    if let Some(canon) = canonical.map(str::trim).filter(|s| !s.is_empty()) {
        let mut seen_ptrs = std::collections::HashSet::new();
        let mut matches: Vec<(usize, String, &'a Value)> = Vec::new();
        for (idx, provider_key) in candidates.iter().enumerate() {
            let Some(models) = provider_models(provider_key) else { continue };
            if !seen_ptrs.insert(std::ptr::from_ref(models)) {
                continue;
            }
            for (k, m) in models {
                if m["canonical_model_id"]
                    .as_str()
                    .is_some_and(|c| c.trim().eq_ignore_ascii_case(canon))
                {
                    matches.push((idx, k.to_ascii_lowercase(), m));
                }
            }
        }
        if !matches.is_empty() {
            let active: Vec<(usize, String, &'a Value)> = matches
                .iter()
                .filter(|(_, _, m)| m["status"].as_str() != Some("deprecated"))
                .cloned()
                .collect();
            let pool = if active.is_empty() { &matches } else { &active };
            let distinct_keys: std::collections::HashSet<&str> =
                pool.iter().map(|(_, k, _)| k.as_str()).collect();
            let distinct_providers: std::collections::HashSet<usize> =
                pool.iter().map(|(idx, _, _)| *idx).collect();
            let same_mirror_key = distinct_keys.len() == 1 && distinct_providers.len() == pool.len();
            return if pool.len() == 1 || same_mirror_key {
                OwnerCatalogLookup::Hit(pool[0].2)
            } else {
                OwnerCatalogLookup::Ambiguous
            };
        }
    }
    OwnerCatalogLookup::Miss
}

/// 中转站模型名可能带厂商前缀；按完整 ID / canonical ID 匹配，优先原厂能力，同时保留精确 ID 对应名称。
fn catalog_model_with_name<'a>(
    catalog: Option<&'a Value>,
    id: &str,
) -> Option<(&'a Value, Option<&'a str>)> {
    let catalog = catalog?.as_object()?;
    let target = id.trim();
    if target.is_empty() {
        return None;
    }
    let mut best: Option<((u8, u8, u8), &'a Value, Option<&'a str>)> = None;
    let mut fallback_exact: Option<((u8, u8), &'a str)> = None;

    fn record_exact_name<'a>(
        fallback_exact: &mut Option<((u8, u8), &'a str)>,
        rank: u8,
        candidate: &'a Value,
        exact_name: Option<&'a str>,
    ) {
        let Some(name) = exact_name else { return };
        let has_opts = candidate["reasoning_options"].as_array().is_some_and(|a| !a.is_empty());
        let score = (rank, u8::from(!has_opts));
        if fallback_exact.is_none_or(|(best_score, _)| score < best_score) {
            *fallback_exact = Some((score, name));
        }
    }

    fn consider<'a>(
        best: &mut Option<((u8, u8, u8), &'a Value, Option<&'a str>)>,
        rank: u8,
        candidate: &'a Value,
        exact_name: Option<&'a str>,
    ) {
        let has_opts = candidate["reasoning_options"].as_array().is_some_and(|a| !a.is_empty());
        let score = (rank, u8::from(!has_opts), u8::from(exact_name.is_none()));
        if best.is_none_or(|(best_score, _, _)| score < best_score) {
            *best = Some((score, candidate, exact_name));
        }
    }

    for (provider, info) in catalog {
        let Some(models) = info["models"].as_object() else { continue };
        for (key, model) in models {
            let qualified = format!("{provider}/{key}");
            let canonical = model["canonical_model_id"].as_str().unwrap_or("").trim();
            if target.eq_ignore_ascii_case(&qualified) {
                let own_name = present_model_name(model);
                record_exact_name(&mut fallback_exact, 0, model, own_name);
                consider(&mut best, 0, model, own_name);
            } else if target.eq_ignore_ascii_case(key) {
                let own_name = present_model_name(model);
                if let Some((owner, ckey)) = canonical.split_once('/') {
                    let owner_lower = owner.to_ascii_lowercase();
                    let aliases = author_provider_aliases(&owner_lower);
                    let native = if aliases.is_empty() {
                        owner.eq_ignore_ascii_case(provider)
                    } else {
                        aliases.iter().any(|a| a.eq_ignore_ascii_case(provider))
                    };
                    if native {
                        record_exact_name(&mut fallback_exact, 1, model, own_name);
                        consider(&mut best, 1, model, own_name);
                    } else {
                        // 原厂条目可能省略 canonical_model_id 或使用短键（如 deepseek-flash）；顺着 canonical 指回唯一原厂条目借用能力，保留精确 ID 自身名称。
                        let origin = match find_owner_catalog_model(catalog, owner, ckey, Some(canonical)) {
                            OwnerCatalogLookup::Hit(origin) => Some(origin),
                            _ => None,
                        };
                        let rank = if origin.is_some() { 1 } else { 2 };
                        let resolved = origin.unwrap_or(model);
                        record_exact_name(&mut fallback_exact, rank, resolved, own_name);
                        consider(&mut best, rank, resolved, own_name);
                    }
                } else {
                    let rank = if is_first_party_provider(provider) { 1 } else { 2 };
                    record_exact_name(&mut fallback_exact, rank, model, own_name);
                    consider(&mut best, rank, model, own_name);
                }
            } else if !canonical.is_empty() && target.eq_ignore_ascii_case(canonical) {
                if let Some((owner, ckey)) = canonical.split_once('/') {
                    let owner_lower = owner.to_ascii_lowercase();
                    let aliases = author_provider_aliases(&owner_lower);
                    let native = if aliases.is_empty() {
                        owner.eq_ignore_ascii_case(provider)
                    } else {
                        aliases.iter().any(|a| a.eq_ignore_ascii_case(provider))
                    };
                    match find_owner_catalog_model(catalog, owner, ckey, Some(canonical)) {
                        OwnerCatalogLookup::Hit(origin) => consider(&mut best, 1, origin, None),
                        OwnerCatalogLookup::Miss
                            if !native && model["status"].as_str() != Some("deprecated") =>
                        {
                            consider(&mut best, 2, model, None);
                        }
                        _ => {}
                    }
                } else if model["status"].as_str() != Some("deprecated") {
                    consider(
                        &mut best,
                        if is_first_party_provider(provider) { 1 } else { 2 },
                        model,
                        None,
                    );
                }
            }
        }
    }

    if best.is_none_or(|((rank, _, _), _, _)| rank > 1) {
        if let Some((prefix, rest)) = target.split_once('/') {
            let prefix_lower = prefix.to_ascii_lowercase();
            let aliases = author_provider_aliases(&prefix_lower);
            if !aliases.is_empty() && !rest.is_empty() {
                let canon = format!("{}/{rest}", aliases[0]);
                if let OwnerCatalogLookup::Hit(direct) =
                    find_owner_catalog_model(catalog, &prefix_lower, rest, Some(&canon))
                {
                    consider(&mut best, 1, direct, None);
                }
            }
        }
    }

    let (_, best_model, best_exact_name) = best?;
    let resolved_name = best_exact_name
        .or_else(|| fallback_exact.map(|(_, name)| name))
        .or_else(|| present_model_name(best_model));
    Some((best_model, resolved_name))
}

fn catalog_model<'a>(catalog: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    catalog_model_with_name(catalog, id).map(|(model, _)| model)
}

// Only known packaging suffixes may inherit. Do not use fuzzy display-name matching,
// and never rewrite the actual SKU sent to the provider.
fn eco_base_id(id: &str) -> Option<&str> {
    let rolling = strip_date_snapshot_suffix(id).unwrap_or(id);
    let boundary = rolling.len().checked_sub(4)?;
    let suffix = rolling.get(boundary..)?;
    (suffix.eq_ignore_ascii_case("-eco") && boundary > 0).then(|| &rolling[..boundary])
}

// Aliases identify the original laboratory, not the intermediate gateway. A gateway's
// own unknown owned_by string is neutral; explicit and contradictory lab claims are not.
fn original_lab(owner: &str) -> Option<&'static str> {
    author_provider_aliases(&owner.trim().to_ascii_lowercase()).first().copied()
}

fn eco_model_family(id: &str) -> String {
    let slug = id.rsplit('/').next().unwrap_or(id);
    eco_base_id(slug).unwrap_or_else(|| strip_date_snapshot_suffix(slug).unwrap_or(slug)).to_ascii_lowercase()
}

#[derive(Debug)]
struct EcoIdentity {
    lab: Option<&'static str>,
    family: String,
}

fn eco_identity(id: &str, rows: &[&Value]) -> Option<EcoIdentity> {
    let mut lab = None;
    let mut family = None;
    let mut bind_lab = |owner: &str| -> Option<()> {
        if let Some(candidate) = original_lab(owner) {
            if lab.is_some_and(|previous| previous != candidate) { return None; }
            lab = Some(candidate);
        }
        Some(())
    };
    if let Some((owner, _)) = id.split_once('/') { bind_lab(owner)?; }
    for row in rows {
        if let Some(owner) = row["owned_by"].as_str() { bind_lab(owner)?; }
        if let Some(canonical) = row["canonical_model_id"].as_str().filter(|v| !v.trim().is_empty()) {
            if let Some((owner, _)) = canonical.split_once('/') { bind_lab(owner)?; }
            let candidate = eco_model_family(canonical);
            if family.as_ref().is_some_and(|previous| previous != &candidate) { return None; }
            family = Some(candidate);
        }
    }
    Some(EcoIdentity { lab, family: family.unwrap_or_else(|| eco_model_family(id)) })
}

impl EcoIdentity {
    fn compatible_with(&self, other: &Self) -> bool {
        self.family == other.family && self.lab.zip(other.lab).is_none_or(|(a,b)| a == b)
    }
}

// A base offered only by an unrelated reseller is not evidence for this endpoint.
// Scope a qualified ID (or an explicit lab owner) strictly; for a bare ID require a unique lab.
fn origin_capabilities_with_lab<'a>(catalog: Option<&'a Value>, id: &str, owner: Option<&str>) -> Option<(&'a Value, &'static str)> {
    let catalog = catalog?.as_object()?;
    if let Some((owner, slug)) = id.split_once('/').or_else(|| owner
        .filter(|s| !author_provider_aliases(&s.to_ascii_lowercase()).is_empty()).map(|s| (s, id))) {
        let family = original_lab(owner)?;
        return match find_owner_catalog_model(catalog, owner, slug, None) {
            OwnerCatalogLookup::Hit(row) if eco_identity(id, &[row]).is_some_and(|origin| origin.lab.is_none_or(|lab| lab == family)) => Some((row, family)),
            _ => None,
        };
    }
    let mut origin = None;
    for (key, provider) in catalog.iter().filter(|(key, _)| is_first_party_provider(key)) {
        if provider["models"].as_object().and_then(|m| exact_key(m, id)).is_some() {
            let family = *author_provider_aliases(&key.to_ascii_lowercase()).first()?;
            if origin.is_some_and(|existing| existing != family) { return None; }
            origin = Some(family);
        }
    }
    let family = origin?;
    match find_owner_catalog_model(catalog, family, id, None) {
        OwnerCatalogLookup::Hit(row) if eco_identity(id, &[row]).is_some_and(|origin| origin.lab.is_none_or(|lab| lab == family)) => Some((row, family)),
        _ => None,
    }
}

fn origin_capabilities<'a>(catalog: Option<&'a Value>, id: &str, owner: Option<&str>) -> Option<&'a Value> {
    origin_capabilities_with_lab(catalog, id, owner).map(|(row, _)| row)
}

/// 计费/速度/上下文变体对应的原模型 ID。
fn variant_base(id: &str) -> Option<&str> {
    ["[1m]", "-1m", "-fast", "-paid", ":free"].iter().find_map(|s| id.strip_suffix(s))
}

pub(super) fn output_tokens(value: &Value) -> Option<u64> {
    let tokens = value.as_u64().or_else(|| {
        let text = value.as_str()?.trim();
        if !text.bytes().all(|c| c.is_ascii_digit()) { return None; }
        text.parse().ok()
    })?;
    (1..=9_007_199_254_740_991).contains(&tokens).then_some(tokens)
}

// 只有当前端点明确返回的最大值才是硬上限。output_budget 是建议预算。
fn live_output_limit(entry: &Value) -> Option<u64> {
    [&entry["top_provider"]["max_completion_tokens"], &entry["max_output_tokens"],
        &entry["max_completion_tokens"], &entry["maxOutputTokens"], &entry["limit"]["output"]]
        .into_iter().filter_map(output_tokens).min()
}

// Limits are provider-scoped facts. Use the provider's exact model first; only an
// explicit canonical binding or an unambiguous origin may supply a missing field.
// Capability fallbacks below deliberately do not participate in this lookup.
fn exact_key<'a>(map: &'a Map<String, Value>, id: &str) -> Option<&'a Value> {
    if let Some(value) = map.get(id) { return Some(value); }
    let mut hits = map.iter().filter(|(key, _)| key.eq_ignore_ascii_case(id));
    let (_, value) = hits.next()?;
    hits.next().is_none().then_some(value)
}

fn catalog_limits(known: Option<&Map<String, Value>>, catalog: Option<&Value>, id: &str) -> Option<Value> {
    catalog_limits_for(known, catalog, id, &Value::Null)
}
fn catalog_limits_for(known: Option<&Map<String, Value>>, catalog: Option<&Value>, id: &str, live: &Value) -> Option<Value> {
    if known.is_some_and(|m| !m.contains_key(id) && m.keys().filter(|k| k.eq_ignore_ascii_case(id)).count() > 1) {
        return None;
    }
    let own = known.and_then(|models| models.get(id));
    let canonical = own.and_then(|m| m["canonical_model_id"].as_str())
        .or_else(|| live["canonical_model_id"].as_str()).unwrap_or(id);
    let qualified;
    let candidate=if !canonical.contains('/') {
        if let Some(owner)=live["owned_by"].as_str().map(str::trim).filter(|s| !s.is_empty() && !s.contains('/')) {
            qualified=format!("{owner}/{canonical}"); &qualified
        } else { canonical }
    } else { canonical };
    let origin = lab_limit(catalog, candidate);
    let mut limit = Map::new();
    for key in ["context", "output"] {
        if let Some(v) = own.and_then(|m| output_tokens(&m["limit"][key]))
            .or_else(|| origin.and_then(|limit| output_tokens(&limit[key]))) {
            limit.insert(key.into(), json!(v));
        }
    }
    (!limit.is_empty()).then_some(Value::Object(limit))
}

// 目录里只借用基础模型的推理能力；同列表里的原模型由 convert 末尾整体补齐。
fn reasoning_catalog_model<'a>(catalog: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    if let Some(base) = eco_base_id(id) {
        return origin_capabilities(catalog, id, None)
            .filter(|v| v["reasoning"].as_bool().is_some() || v["reasoning_options"].is_array())
            .or_else(|| origin_capabilities(catalog, base, None));
    }
    catalog_model(catalog, id).or_else(|| catalog_model(catalog, variant_base(id)?))
}

/// models.dev 的 npm 包名 → Lyra 协议；Google 原生协议不支持，返回 None。
fn npm_api(npm: &str) -> Option<&'static str> {
    match npm {
        "@ai-sdk/anthropic" => Some("anthropic-messages"),
        "@ai-sdk/openai" => Some("openai-responses"),
        npm if npm.contains("google") => None,
        _ => Some(DEFAULT_API),
    }
}

/// /models 列表 + 可选 models.dev provider 条目 → Lyra models 配置。
/// 账号列表决定可用性，models.dev 补齐缺失能力。
fn convert(list: &Value, meta: Option<&Value>, catalog: Option<&Value>, preset_id: &str) -> Map<String, Value> {
    convert_with_capacity(list,meta,catalog,preset_id,preset_id)
}
fn convert_with_capacity(list: &Value, meta: Option<&Value>, catalog: Option<&Value>, preset_id: &str, capacity_provider: &str) -> Map<String, Value> {
    let meta = meta.or_else(|| catalog.and_then(|all| all.get(capacity_provider)));
    let known = meta.and_then(|m| m["models"].as_object());
    let provider_npm = meta.and_then(|m| m["npm"].as_str()).unwrap_or("");
    let null = Value::Null;
    let mut entries: Vec<(&str, &Value)> = list["data"].as_array().into_iter().flatten()
        .filter_map(|entry| entry["id"].as_str().filter(|id| !id.is_empty()).map(|id| (id, entry)))
        .collect();
    // 成功返回的列表（包括空列表）是可用性依据；目录只能补能力，不能补回无权限模型。
    if !list["data"].is_array() {
        if let Some(known) = known {
            entries = known.iter().filter(|(_, info)| info["status"] != "deprecated").map(|(id, _)| (id.as_str(), &null)).collect();
        }
    }
    let mut out = Map::new();
    let live_by_id: std::collections::HashMap<_, _> = entries.iter().copied().collect();
    let mut skip_reasoning_ids = std::collections::HashSet::new();
    for (id, entry) in entries {
        // ponytail: jev-* 是 /systemone 决策模型而非对话模型，按前缀排除；上游加新的非对话模型时再扩充。
        if id.starts_with("jev-") {
            continue;
        }
        let provider_info = known.and_then(|m| exact_key(m, id));
        let (info, catalog_name) = match provider_info {
            Some(info) => (Some(info), present_model_name(info)),
            None => match catalog_model_with_name(catalog, id) {
                Some((info, name)) => (Some(info), name),
                None => (None, None),
            },
        };
        // Lyra 是 agent，不支持工具调用的模型（深度研究、数学等）选了也用不了。
        let tool_call = entry["supported_parameters"].as_array().map(|p| p.iter().any(|v| v == "tools"))
            // OpenDesign 可能只列推理参数；没列 tools 表示未知，而不是明确不支持。
            .filter(|has_tools| *has_tools || preset_id != "opendesign")
            .or_else(|| info.and_then(|i| i["tool_call"].as_bool())).unwrap_or(true);
        if !tool_call {
            continue;
        }
        // Command Code 在 supported_endpoints 声明协议，两者都支持时优先 chat/completions。
        let api = match entry["supported_endpoints"].as_array() {
            Some(endpoints) => {
                let has = |path: &str| endpoints.iter().any(|e| e.as_str() == Some(path));
                let responses_tools_only = matches!(id.rsplit('/').next(), Some("gpt-6-astra" | "gpt-6.1-sol"));
                if has("/responses") && responses_tools_only {
                    Some("openai-responses")
                } else if has("/chat/completions") && !responses_tools_only {
                    Some(DEFAULT_API)
                } else if has("/responses") {
                    Some("openai-responses")
                } else if has("/messages") {
                    Some("anthropic-messages")
                } else {
                    None
                }
            }
            // 跨 provider 只补能力，不继承原厂协议（如兼容端点上的 Claude / Gemini）。
            None => npm_api(provider_info.and_then(|i| i.pointer("/provider/npm")).and_then(Value::as_str).unwrap_or(provider_npm)),
        };
        let Some(api) = api else { continue };
        let mut model = json!({});
        if api != DEFAULT_API {
            model["api"] = json!(api);
        }
        if let Some(name) = present_model_name(entry).or(catalog_name) {
            model["name"] = json!(name);
        }
        // The model directory and the actual endpoint are two different sources.
        if let Some(limit) = catalog_limits_for(known, catalog, id, entry) { model["limit"] = limit; }
        if let Some(cap) = live_output_limit(entry) { model["providerOutputCap"] = json!(cap); }
        let context_cap = output_tokens(&entry["context_length"]).into_iter()
            .chain((preset_id == "opendesign").then(|| output_tokens(&entry["metadata"]["context_limit"])).flatten()).min();
        if let Some(cap) = context_cap { model["providerContextCap"] = json!(cap); }
        let has_image = |v: Option<&Value>| v.and_then(Value::as_array)
            .is_some_and(|input| input.iter().any(|v| v.as_str() == Some("image")));
        // 空数组或 null 不能短路目录补齐；OpenDesign 的 /models 常给支持视觉的模型默认填 ["text"]，
        // 须用 models.dev 补齐图片模态，纯文本模型仍保持无 image。
        let live_modalities = entry.pointer("/architecture/input_modalities")
            .and_then(Value::as_array).filter(|input| !input.is_empty());
        let image = match live_modalities {
            Some(input) if preset_id != "opendesign" => input.iter().any(|v| v.as_str() == Some("image")),
            Some(input) => input.iter().any(|v| v.as_str() == Some("image"))
                || has_image(info.and_then(|i| i.pointer("/modalities/input"))),
            None => has_image(info.and_then(|i| i.pointer("/modalities/input"))),
        };
        let declared = live_modalities.or_else(|| info.and_then(|i| i.pointer("/modalities/input")).and_then(Value::as_array));
        let mut input = vec!["text"];
        if image { input.push("image"); }
        for kind in ["audio", "video", "file", "pdf"] {
            if declared.is_some_and(|items| items.iter().any(|item| item == kind)) { input.push(kind); }
        }
        if input.len() > 1 { model["modalities"] = json!({ "input": input }); }
        let eco = eco_base_id(id);
        let mut contradictory_sibling = false;
        let mut sources = vec![entry];
        if let Some(base) = eco {
            let exact_rows: Vec<_> = std::iter::once(entry).chain(provider_info).collect();
            if let Some(mut identity) = eco_identity(id, &exact_rows) {
                sources.extend(provider_info);
                if let Some((row, lab)) = origin_capabilities_with_lab(catalog, id, identity.lab) {
                    if eco_identity(id,&[row]).is_some_and(|origin| identity.compatible_with(&origin)) {
                        identity.lab = Some(lab);
                        sources.push(row);
                    }
                }
                let canonical = entry["canonical_model_id"].as_str()
                    .or_else(|| provider_info.and_then(|row| row["canonical_model_id"].as_str()));
                if let Some(target) = canonical.filter(|s| *s != id && s.contains('/')) {
                    if let Some((row, lab)) = origin_capabilities_with_lab(catalog, target, identity.lab) {
                        if eco_identity(target, &[row]).is_some_and(|origin| identity.compatible_with(&origin)) {
                            identity.lab = Some(lab);
                            sources.push(row);
                        }
                    }
                }
                // Same-date base first, then a rolling base. Never borrow an arbitrary dated sibling.
                let dated = strip_date_snapshot_suffix(id).map(|rolling| format!("{base}{}", &id[rolling.len()..]));
                let mut inherited_lab = identity.lab;
                for candidate in dated.as_deref().into_iter().chain(std::iter::once(base)) {
                    let base_live = live_by_id.get(candidate).copied();
                    let base_known = known.and_then(|m| exact_key(m, candidate));
                    let base_rows: Vec<_> = base_live.into_iter().chain(base_known).collect();
                    if let Some(base_identity) = eco_identity(candidate, &base_rows).filter(|base|
                        identity.compatible_with(base) && inherited_lab.zip(base.lab).is_none_or(|(a,b)| a == b)) {
                        inherited_lab = inherited_lab.or(base_identity.lab);
                        sources.extend(base_rows);
                    } else if !base_rows.is_empty() {
                        contradictory_sibling = true;
                    }
                    // A conflicting sibling must not mask a separately identified official source.
                    if identity.family == eco_model_family(candidate) {
                        if let Some((row, lab)) = origin_capabilities_with_lab(catalog, candidate, inherited_lab) {
                            if eco_identity(candidate,&[row]).is_some_and(|origin| identity.compatible_with(&origin)) {
                                inherited_lab = Some(lab);
                                sources.push(row);
                            }
                        }
                    }
                }
            } else {
                contradictory_sibling = true;
            }
        } else {
            sources.extend(info.or_else(|| reasoning_catalog_model(catalog, id)));
        }
        // A negative declaration forms a boundary: weaker sources cannot restore denied fields.
        let allowed = || sources.iter().copied().take_while(|row| row["reasoning"] != false);
        let reasoning_declared = sources.iter().find_map(|row| row["reasoning"].as_bool()
            .or_else(|| row["reasoning_options"].as_array().filter(|v| !v.is_empty()).map(|_| true)));
        if let Some(info) = allowed().find(|row| row["interleaved"].is_object()) {
            // DeepSeek、GLM、Kimi 等要求多轮里回传 reasoning_content，否则报错或丢思维链。
            if info.pointer("/interleaved/field") == Some(&json!("reasoning_content")) {
                model["options"] = json!({ "requiresReasoningContentOnAssistantMessages": true });
            }
        }
        // /models 显式声明优先，缺失时才补目录信息；兼容 provider 也走同一条路径。
        let reasoning_options = allowed().find_map(|row| row["reasoning_options"].as_array());
        let efforts = reasoning_options.into_iter().flatten()
            .find(|o| o["type"] == "effort")
            .and_then(|o| o["values"].as_array());
        // OpenRouter 的 /models 使用 reasoning 对象，而非 models.dev 的 reasoning_options。
        let router_reasoning = entry["reasoning"].as_object().filter(|_| preset_id == "openrouter");
        let router_efforts = json!(["max", "xhigh", "high", "medium", "low", "minimal", "none"]);
        let efforts = if let Some(reasoning) = router_reasoning {
            reasoning.get("supported_efforts").and_then(|v| if v.is_null() { router_efforts.as_array() } else { v.as_array() })
        } else { efforts };
        let mut variants: Map<String, Value> = efforts.into_iter().flatten()
            .filter_map(Value::as_str).filter(|e| !e.trim().is_empty())
            .filter(|e| *e != "none" || router_reasoning.is_none_or(|r| r.get("mandatory") != Some(&json!(true))))
            .map(|e| (e.to_string(), json!({ "reasoningEffort": e })))
            .collect();
        let reasoning = entry["reasoning"].as_bool()
            .or(router_reasoning.map(|_| true))
            .or(entry["reasoning_options"].as_array().filter(|o| !o.is_empty()).map(|_| true))
            .or(reasoning_declared)
            .unwrap_or(!variants.is_empty());
        if !reasoning && reasoning_declared == Some(false) {
            skip_reasoning_ids.insert(id.to_string());
            // Retain the negative on decorated rows through subsequent cache/expand passes.
            if eco.is_some() || variant_base(id).is_some() { model["reasoning"] = json!(false); }
        }
        if eco.is_some() && reasoning_options.is_some() && !reasoning {
            model["options"]["supportsReasoningEffort"] = json!(false);
        }
        if reasoning {
            model["reasoning"] = json!(true);
            configure_reasoning(&mut model, id, api, preset_id, reasoning_options);
            if let Some(reasoning) = router_reasoning {
                model["options"]["supportsThinkingToggle"] = json!(reasoning.get("mandatory") != Some(&json!(true)));
                model["options"]["supportsReasoningEffort"] = json!(efforts.is_some());
                if let Some(default) = reasoning.get("default_effort").and_then(Value::as_str).filter(|e| variants.contains_key(*e)) {
                    model["options"]["reasoningEffort"] = json!(default);
                }
            }
            if model.pointer("/options/supportsThinkingToggle") == Some(&json!(false)) { variants.remove("none"); }
            if model.pointer("/options/supportsReasoningEffort") == Some(&json!(false)) { variants.clear(); }
            if !variants.is_empty() {
                model["variants"] = Value::Object(variants);
            }
        }
        if eco.is_some() && model.get("variants").is_none()
            && (reasoning_options.is_some() || contradictory_sibling) {
            model["options"]["supportsReasoningEffort"] = json!(false);
        }
        out.insert(id.to_string(), model);
    }
    // Sibling variants may share capabilities, never limits or endpoint constraints.
    let ids: Vec<String> = out.keys().cloned().collect();
    for id in ids {
        let Some(base) = variant_base(&id).and_then(|b| out.get(b)).cloned() else { continue };
        let model = out.get_mut(&id).unwrap();
        for field in ["modalities", "reasoning", "options", "variants"] {
            if field != "modalities" && (skip_reasoning_ids.contains(&id)
                || model.pointer("/options/supportsReasoningEffort") == Some(&Value::Bool(false))) { continue; }
            if model.get(field).is_none() {
                if let Some(value) = base.get(field) { model[field] = value.clone(); }
            }
        }
    }
    if preset_id == "opendesign" { align_opendesign_eco(&mut out); }
    if preset_id != "codebuddy" {
        for (id, model) in out.iter_mut() {
            if !skip_reasoning_ids.contains(id) {
                enrich_single_builtin_capability(id, model, false, false);
            }
        }
    }
    out
}

// 厂商参数取决于接入端点，不能把原厂私有字段复制到未知兼容网关。
// 官方文档及未覆盖的端点见 docs/lyra-provider-models.md。
fn configure_reasoning(model: &mut Value, id: &str, api: &str, preset_id: &str, capabilities: Option<&Vec<Value>>) {
    let id = id.to_ascii_lowercase();
    let id = id.strip_suffix("[1m]").or_else(|| id.strip_suffix("-1m")).unwrap_or(&id);
    let format = if api == "anthropic-messages" && id.contains("claude")
        && capabilities.is_some_and(|c| c.iter().any(|c| c["type"] == "effort")
            && (!c.iter().any(|c| c["type"] == "budget_tokens")
                || id.ends_with("opus-4-6") || id.ends_with("sonnet-4-6")
                || id.ends_with("opus-4.6") || id.ends_with("sonnet-4.6"))) {
        Some("anthropic")
    } else { match preset_id {
        "deepseek" => Some("deepseek"),
        "zai" | "zai-coding-plan" | "zhipuai" | "zhipuai-coding-plan" => Some("zai"),
        "moonshotai" | "moonshotai-cn" | "kimi-code-plan-cn" => Some(if id.starts_with("kimi-k2") { "moonshot" } else { "kimi" }),
        "alibaba" | "alibaba-cn" | "alibaba-coding-plan-cn" if id.starts_with("qwen") || id.starts_with("qwq") => Some("qwen"),
        "siliconflow-cn" if matches!(id.rsplit('/').next().unwrap_or(""),
            "qwen3-8b" | "qwen3-14b" | "qwen3-32b" | "qwen3-30b-a3b" | "qwen3-235b-a22b"
            | "hunyuan-a13b-instruct" | "glm-5v-turbo" | "glm-4.6v" | "glm-4.5v"
            | "deepseek-v3.1" | "deepseek-v3.1-terminus" | "deepseek-v3.2-exp" | "deepseek-v3.2") => Some("qwen"),
        "minimax-cn" => Some("minimax"),
        "volcengine" | "volcengine-coding-plan" => Some("volcengine"),
        "openrouter" => Some("openrouter"),
        _ => None,
    } };
    let mut options = model["options"].as_object().cloned().unwrap_or_default();
    if let Some(format) = format {
        options.insert("thinkingFormat".into(), json!(format));
        if !matches!(format, "openrouter" | "volcengine") { options.insert("maxTokensField".into(), json!("max_tokens")); }
    }
    if let Some(capabilities) = capabilities {
        let effort = capabilities.iter().any(|c| c["type"] == "effort");
        let toggle = capabilities.iter().any(|c| c["type"] == "toggle"
            || (api == "anthropic-messages" && c["type"] == "budget_tokens")
            || c["values"].as_array().is_some_and(|v| v.iter().any(|v| v == "none")));
        options.insert("supportsReasoningEffort".into(), json!(effort));
        options.insert("supportsThinkingToggle".into(), json!(toggle));
        if format == Some("anthropic") {
            let default = if id.ends_with("opus-5-5") || id.ends_with("opus-5.5")
                || id.ends_with("haiku-5-5") || id.ends_with("haiku-5.5") { "medium" } else { "high" };
            if capabilities.iter().any(|c| c["type"] == "effort" && c["values"].as_array().is_some_and(|v| v.iter().any(|v| v == default))) {
                options.insert("reasoningEffort".into(), json!(default));
            }
        }
    }
    if matches!(format, Some("deepseek" | "zai" | "moonshot" | "kimi" | "volcengine")) {
        options.insert("requiresReasoningContentOnAssistantMessages".into(), json!(true));
    }
    if format == Some("zai") && id.starts_with("glm-5.3") {
        options.insert("supportsThinkingToggle".into(), json!(false));
    }
    if preset_id == "siliconflow-cn" && id.rsplit('/').next() == Some("deepseek-v3.1") {
        // SiliconFlow 此版本的工具调用仅支持非思考模式。
        options.insert("enable_thinking".into(), json!(false));
        options.insert("supportsThinkingToggle".into(), json!(false));
        options.insert("supportsReasoningEffort".into(), json!(false));
    }
    // K2.x 不接受 reasoning_effort；K3 不接受 K2.x 的 thinking 参数。
    if matches!(format, Some("moonshot")) {
        options.insert("supportsReasoningEffort".into(), json!(false));
        options.insert("supportsThinkingToggle".into(), json!(matches!(id, "kimi-k2.5" | "kimi-k2.6")));
    }
    if format == Some("kimi") { options.insert("supportsThinkingToggle".into(), json!(false)); }
    if matches!(format, Some("moonshot" | "kimi")) {
        // 固定采样值随思考模式变化，交给服务端默认；模型级 null 屏蔽 provider 的全局值。
        options.insert("temperature".into(), Value::Null);
        options.insert("top_p".into(), Value::Null);
        options.insert("topP".into(), Value::Null);
    }
    if format == Some("minimax") {
        let effort = capabilities.is_some_and(|c| c.iter().any(|c| c["type"] == "effort"))
            || id == "minimax-m3.1-flash-preview"
            || id.starts_with("minimax-m4");
        let toggle = id == "minimax-m3"
            || capabilities.is_some_and(|c| c.iter().any(|c| c["type"] == "toggle"));
        options.insert("supportsThinkingToggle".into(), json!(toggle));
        options.insert("supportsReasoningEffort".into(), json!(effort));
    }
    if !options.is_empty() { model["options"] = json!(options); }
}

/// load_config 缓存键的一部分：config.jsonc 与模型缓存任一变化都要重新解析。
pub(crate) fn cache_mtime(nova_root: &Path) -> Option<SystemTime> {
    std::fs::metadata(cache_path(nova_root)).ok().and_then(|m| m.modified().ok())
}

#[cfg(test)]
mod tests {
    fn bind_fixture(root: &std::path::Path, config: &Value) {
        let mut cache = read_cache(root);
        for (id, entry) in cache.as_object_mut().unwrap() {
            if let Some(p) = config["provider"].get(id) { entry["connection"] = json!(cache_scope(root, p)); }
        }
        if cache_path(root).exists() { std::fs::write(cache_path(root), cache.to_string()).unwrap(); }
    }

    use super::*;

    fn subscription_env(source: &str, root: &Path) -> std::collections::HashMap<String, String> {
        let variable = if source == "codex" {
            use base64::Engine as _;
            let expires = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 3600;
            let token = format!("e30.{}.subscription-secret", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json!({"exp":expires}).to_string()));
            std::fs::write(root.join("auth.json"), json!({"tokens": {
                "access_token": token, "account_id": "private-account"
            }}).to_string()).unwrap();
            "CODEX_HOME"
        } else {
            std::fs::write(root.join("settings.json"), json!({"env": {
                "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat-subscription-secret"
            }}).to_string()).unwrap();
            "CLAUDE_CONFIG_DIR"
        };
        std::collections::HashMap::from([(variable.into(), root.to_string_lossy().into_owned())])
    }

    #[test]
    fn subscription_merge_pins_transport_and_drops_stale_auth_for_direct_apis() {
        for source in ["codex", "claude-code"] {
            let dir = tempfile::tempdir().unwrap();
            let cli = dir.path().join("cli");
            std::fs::create_dir(&cli).unwrap();
            let env = subscription_env(source, &cli);
            let mut raw = json!({"preset":format!("local-{source}"),"localAuth":"untrusted","api":"openai-completions",
                "options":{"baseURL":"https://untrusted.invalid","baseUrl":"https://alias.invalid", "apiKey":"stale-key",
                    "headers":{"Authorization":"Bearer stale-key","Host":"untrusted.invalid"},"temperature":0.5},
                "models":{"sonnet":{"localModel":"untrusted-model","options":{"reasoningEffort":"high"}}}});
            {
                let local = resolve_local(&raw, source, &env, dir.path()).unwrap();
                assert_eq!(local["localAuth"], source);
                assert_eq!(local["api"], if source == "codex" { "openai-responses" } else { "anthropic-messages" });
                assert_eq!(local["options"]["baseURL"], super::super::local_auth::endpoint(source).unwrap());
                assert!(local["options"]["baseUrl"].is_null());
                assert_eq!(local["options"]["apiKey"], "");
                assert_eq!(local["options"]["headers"], json!({}));
                assert_eq!(local["options"]["temperature"], 0.5);
                assert!(local["options"]["proxy"].is_null(), "Lyra 跟随系统代理，不再固化代理");
                assert!(local["models"]["sonnet"]["localModel"].is_null());
                assert!(!local.to_string().contains("subscription-secret"));
            }
            if source == "codex" {
                std::fs::write(cli.join("config.toml"), "[model_providers.openai]\nbase_url='http://127.0.0.1:1234/v1'\n").unwrap();
            } else {
                std::fs::write(cli.join("settings.json"), r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:1234","ANTHROPIC_API_KEY":"direct-key"}}"#).unwrap();
            }
            raw["localAuth"] = json!(source);
            let direct = resolve_local(&raw, source, &env, dir.path()).unwrap();
            assert!(direct.get("localAuth").is_none(), "切换到直连不得保留订阅标记");
            assert_eq!(direct["api"], "openai-completions");
            assert_eq!(direct["options"]["baseURL"], "https://untrusted.invalid");
            assert_eq!(direct["options"]["headers"]["Host"], "untrusted.invalid");
            assert_ne!(direct["options"]["apiKey"], "stale-key");
        }
    }

    // 先构造生产请求并核对官方 pin，然后仅在测试中改为 loopback；保留生产客户端的代理/redirect 策略。
    fn mock_subscription_request(provider: &Value, env: &std::collections::HashMap<String, String>, address: std::net::SocketAddr) -> reqwest::RequestBuilder {
        let mut untrusted = provider.clone();
        untrusted["api"] = json!("openai-completions");
        untrusted["options"]["baseURL"] = json!("https://untrusted.invalid");
        untrusted["options"]["apiKey"] = json!("stale-key");
        untrusted["options"]["headers"] = json!({"Host":"untrusted.invalid","Authorization":"Bearer stale-key"});
        let (client, request) = local_models_request(&reqwest::Client::new(), &untrusted, env).unwrap().build_split();
        let mut request = request.unwrap();
        let expected = if provider["localAuth"] == "codex" { "https://chatgpt.com/backend-api/codex/models?client_version=0.134.0" }
            else { "https://api.anthropic.com/v1/models" };
        assert_eq!(request.url().as_str(), expected);
        let mut url = reqwest::Url::parse(&format!("http://{address}")).unwrap();
        url.set_path(request.url().path());
        url.set_query(request.url().query());
        *request.url_mut() = url;
        reqwest::RequestBuilder::from_parts(client, request)
    }

    #[tokio::test]
    async fn subscription_catalogs_use_bearer_headers_pagination_and_never_leak_or_redirect() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for source in ["codex", "claude-code"] {
            let dir = tempfile::tempdir().unwrap();
            let env = subscription_env(source, dir.path());
            let provider = resolve_local(&json!({}), source, &env, dir.path()).unwrap();
            let credentials = super::super::local_auth::credentials(source, &env).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let codex = source == "codex";
            let server = tokio::spawn(async move {
                let pages = if codex { vec![json!({"models":[
                    {"slug":"gpt-test","display_name":"GPT Test","context_window":272000,
                        "supported_reasoning_levels":[{"effort":"low"},{"effort":"xhigh"}],"input_modalities":["text","image"],"visibility":"list"},
                    {"slug":"no-thinking","supported_reasoning_levels":[],"visibility":"list"},
                    {"slug":"hidden","visibility":"hide"}
                ]})] } else { vec![
                    json!({"data":[{"id":"claude-sonnet-new","display_name":"Sonnet New","created_at":"2026-01-01T00:00:00Z"}],"has_more":true,"last_id":"claude-sonnet-new"}),
                    json!({"data":[{"id":"claude-sonnet-old","display_name":"Sonnet Old","created_at":"2025-01-01T00:00:00Z"}],"has_more":false})
                ] };
                for page in 0..pages.len() + 3 {
                    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
                    let mut request = Vec::new();
                    let mut buf = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut buf).await.unwrap();
                        assert!(n > 0);
                        request.extend_from_slice(&buf[..n]);
                    }
                    let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                    let path = if codex { "/backend-api/codex/models?client_version=0.134.0" }
                        else if page == 1 { "/v1/models?after_id=claude-sonnet-new" } else { "/v1/models" };
                    assert!(request.starts_with(&format!("get {path} ")), "unexpected request: {}", request.lines().next().unwrap());
                    assert_eq!(request.matches(&format!("authorization: bearer {}\r\n", credentials.key.to_ascii_lowercase())).count(), 1);
                    assert!(!request.contains("x-api-key:") && !request.contains("stale-key") && !request.contains("untrusted.invalid"));
                    for (name, value) in &credentials.headers {
                        assert!(request.contains(&format!("{}: {}\r\n", name.to_ascii_lowercase(), value.as_str().unwrap().to_ascii_lowercase())));
                    }
                    if !codex {
                        assert_eq!(request.matches("anthropic-version: 2023-06-01\r\n").count(), 1);
                        assert!(request.contains("anthropic-beta:") && request.contains("oauth-"));
                    }
                    let (status, extra, body) = if page < pages.len() {
                        ("200 OK", String::new(), pages[page].to_string())
                    } else if page == pages.len() {
                        ("307 Temporary Redirect", format!("location: http://{address}/leak?token=subscription-secret\r\n"), String::new())
                    } else if page == pages.len() + 1 {
                        ("503 Unavailable", String::new(), "subscription-secret".into())
                    } else { ("200 OK", String::new(), "subscription-secret".into()) };
                    socket.write_all(format!("HTTP/1.1 {status}\r\n{extra}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                }
            });
            let list = tokio::time::timeout(Duration::from_secs(5), local_model_pages(
                mock_subscription_request(&provider, &env, address), codex
            )).await.unwrap().unwrap();
            let catalog = json!({"anthropic":{"models":{"claude-sonnet-new":{
                "reasoning":true,"reasoning_options":[{"type":"effort","values":["low","high"]}]
            }}}});
            let converted = convert_local(provider.clone(), "", &list, Some(&catalog)).unwrap();
            let models = &converted["provider"]["models"];
            if codex {
                assert_eq!(models.as_object().unwrap().len(), 2);
                assert_eq!(models["gpt-test"]["name"], "GPT Test");
                assert_eq!(models["gpt-test"]["providerContextCap"], 272000);
                assert_eq!(models["gpt-test"]["modalities"]["input"], json!(["text","image"]));
                assert_eq!(models["gpt-test"]["variants"]["xhigh"]["reasoningEffort"], "xhigh");
                assert_eq!(models["gpt-test"]["options"]["supportsThinkingToggle"], false);
                assert!(models["no-thinking"]["reasoning"].is_null());
                assert!(models["hidden"].is_null());
            } else {
                assert_eq!(models["claude-sonnet-new"]["name"], "Sonnet New");
                assert!(models["claude-sonnet-old"].is_object());
                assert_eq!(models["sonnet"]["localModel"], "claude-sonnet-new");
                assert_eq!(models["sonnet"]["variants"]["low"]["reasoningEffort"], "low");
            }
            std::fs::create_dir(dir.path().join("alkaid")).unwrap();
            std::fs::write(cache_path(dir.path()), json!({"local":{"models":models}}).to_string()).unwrap();
            for serialized in [provider.to_string(), converted.to_string(), read_cache(dir.path()).to_string()] {
                assert!(!serialized.contains("subscription-secret") && !serialized.contains("private-account"));
            }
            for expected in ["307", "503", "JSON"] {
                let error = tokio::time::timeout(Duration::from_secs(5), local_model_pages(
                    mock_subscription_request(&provider, &env, address), codex
                )).await.unwrap().unwrap_err();
                assert!(error.contains(expected), "{error}");
                assert!(!error.contains("subscription-secret") && !error.contains("/leak"));
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn local_model_pages_enforce_cumulative_bytes_and_page_limits() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (pages, padding, expected) in [(2, 8 * 1024 * 1024, "16 MiB"), (1000, 0, "1000 页")] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/models", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                for page in 0..pages {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    let mut buf = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut buf).await.unwrap();
                        assert!(n > 0);
                        request.extend_from_slice(&buf[..n]);
                    }
                    let body = format!("{}{}", json!({"data":[],"has_more":true,"last_id":page.to_string()}), " ".repeat(padding));
                    // 超限时客户端会提前关闭，write_all 失败是预期行为。
                    let _ = socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                }
            });
            let error = tokio::time::timeout(Duration::from_secs(15), local_model_pages(
                reqwest::Client::builder().no_proxy().build().unwrap().get(url), false
            )).await.unwrap().unwrap_err();
            assert!(error.contains(expected), "{error}");
            server.await.unwrap();
        }
    }

    #[test]
    fn subscription_fingerprint_tracks_login_and_account_without_persisting_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let env = subscription_env("codex", dir.path());
        let path = dir.path().join("auth.json");
        let mut auth: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let original = local_auth_fingerprint("codex", &env).unwrap();
        let cached = json!({"fingerprint":original,"fetchedAt":1000});
        assert!(cache_fresh(&cached, &original, 1001));
        for (field, value) in [("account_id", "other-account".to_string()),
            ("access_token", format!("{}-rotated", auth["tokens"]["access_token"].as_str().unwrap()))] {
            let mut changed = auth.clone();
            changed["tokens"][field] = json!(value);
            std::fs::write(&path, changed.to_string()).unwrap();
            let print = local_auth_fingerprint("codex", &env).unwrap();
            assert!(!cache_fresh(&cached, &print, 1001));
            assert!(!print.contains("subscription-secret") && !print.contains("account"));
        }
        auth["tokens"]["access_token"] = json!("expired");
        std::fs::write(&path, auth.to_string()).unwrap();
        assert!(local_auth_fingerprint("codex", &env).is_err());
        let provider = resolve_local(&json!({}), "codex", &env, dir.path()).unwrap();
        assert_eq!(provider["models"], json!({}), "无 config.model 不生成虚构模型");
        assert!(convert_local(provider, "", &json!({"data":[]}), None).unwrap_err().contains("未返回可用模型"));
    }

    #[test]
    fn claude_subscription_aliases_use_catalog_dates_and_preserve_effort_and_1m() {
        let mut provider = json!({"localAuth":"claude-code","api":"anthropic-messages", "options":{"baseURL":"https://api.anthropic.com"},"models":{}});
        for alias in ["sonnet","opus","opusplan","haiku","sonnet[1m]","opus[1m]","opusplan[1m]","haiku[1m]"] {
            provider["models"][alias] = json!({"localModel":"stale-model", "options":{"reasoningEffort":"high"},
                "variants":{"high":{"reasoningEffort":"high"}}});
        }
        let list = json!({"data":[
            {"id":"claude-sonnet-99","created_at":"2024-01-01T00:00:00Z"},
            {"id":"claude-sonnet-2","created_at":"2025-01-01T00:00:00Z"},
            {"id":"claude-sonnet-100"},
            {"id":"claude-opus-2","created_at":"2025-02-01T00:00:00Z"},
            {"id":"claude-opus-99","created_at":"2024-02-01T00:00:00Z"},
            {"id":"claude-haiku-2","created_at":"2025-01-01T00:00:00Z"}
        ]});
        let catalog = json!({"anthropic":{"models":{"claude-sonnet-2":{
            "reasoning":true,"limit":{"context":200000,"output":64000},"modalities":{"input":["text","image"]},
            "reasoning_options":[{"type":"effort","values":["low","high"]}]
        }}}});
        let catalog=directory_entries(Some(catalog),Some(json!({"anthropic/claude-sonnet-2":{
            "id":"anthropic/claude-sonnet-2","limit":{"context":200000,"output":64000}}}))).unwrap();
        let converted = convert_local(provider.clone(), "sonnet[1m]", &list, Some(&catalog)).unwrap();
        let models = converted["provider"]["models"].as_object().unwrap();
        for alias in provider["models"].as_object().unwrap().keys() {
            let family = claude_alias_family(alias).unwrap();
            assert_eq!(models[alias]["localModel"], format!("claude-{family}-2{}", if alias.ends_with("[1m]") { "[1m]" } else { "" }));
            assert_eq!(models[alias]["options"]["reasoningEffort"], "high");
        }
        assert_eq!(models["sonnet[1m]"]["providerContextCap"], 1000000);
        assert!(models["sonnet[1m]"].get("providerOutputCap").is_none());
        assert_eq!(models["sonnet"]["limit"]["output"], 64000);
        assert_eq!(models["sonnet"]["variants"]["low"]["reasoningEffort"], "low");
        assert_eq!(models["sonnet"]["modalities"]["input"], json!(["text","image"]));
        let config = json!({"provider":{"local":converted["provider"]}});
        let resolved = super::super::config::resolve_model(&config, Some("local/sonnet[1m]/variant/high"), &Default::default()).unwrap();
        assert_eq!(resolved.model.id, "claude-sonnet-2[1m]");
        assert_eq!(resolved.thinking_level.as_deref(), Some("high"));
        let mut expanded = models.clone();
        let mut explicit = provider["models"].as_object().unwrap().clone();
        for model in explicit.values_mut() { model.as_object_mut().unwrap().remove("localModel"); }
        merge_local_models(&mut expanded, &explicit);
        assert_eq!(expanded, *models, "本地 effort 占位不能抹掉目录映射/能力");
        let unavailable = convert_local(provider.clone(), "", &json!({"data":[{"id":"other"}]}), None).unwrap();
        assert_eq!(unavailable["provider"]["models"], json!({"other":{}}));
        assert!(convert_local(provider, "", &json!({"data":[]}), None).is_err());
        let direct = convert_local(json!({"api":"anthropic-messages","options":{},"models":{"sonnet":{}}}), "", &Value::Null, None).unwrap();
        assert_eq!(direct["provider"]["models"], json!({"sonnet":{}}), "自定义直连 alias 原样保留");
    }

    #[test]
    fn partial_native_model_options_preserve_catalog_capabilities() {
        let mut models = json!({"alias":{"reasoning":true,"limit":{"context":1000000,"output":64000},
            "modalities":{"input":["text","image"]},"options":{"supportsThinkingToggle":false}}}).as_object().unwrap().clone();
        merge_local_models(&mut models,json!({"alias":{"limit":{"output":2048}}}).as_object().unwrap());
        assert_eq!(models["alias"]["limit"]["output"],2048);
        assert_eq!(models["alias"]["limit"]["context"],1000000);
        assert_eq!(models["alias"]["reasoning"],true);
        assert_eq!(models["alias"]["options"]["supportsThinkingToggle"],false);
        assert_eq!(models["alias"]["modalities"]["input"],json!(["text","image"]));
    }

    #[test]
    fn sparse_local_models_keep_cached_capabilities_through_expand() {
        const CHILD: &str = "NOVA_PRESETS_SPARSE_MODEL_TEST_ROOT";
        if std::env::var_os(CHILD).is_none() {
            // expand reads process_env: isolate fixtures without racing other tests or reading user credentials.
            let root = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "lyra::presets::tests::sparse_local_models_keep_cached_capabilities_through_expand", "--nocapture"])
                .env_clear().env(CHILD, root.path());
            for key in ["HOME", "USERPROFILE", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "NOVA_DATA_DIR"] {
                child.env(key, root.path());
            }
            // Windows 运行时 DLL 依赖 Cargo 注入的 PATH，隔离凭据时仍需保留。
            for key in ["SystemRoot", "PATH"] {
                if let Some(value) = std::env::var_os(key) { child.env(key, value); }
            }
            assert!(child.status().unwrap().success());
            return;
        }
        let root = PathBuf::from(std::env::var_os(CHILD).unwrap());
        std::fs::write(root.join("config.toml"), "model_provider='fixture'\n[model_providers.fixture]\nbase_url='http://127.0.0.1:9/v1'\nexperimental_bearer_token='fixture-key'\n").unwrap();
        std::fs::write(root.join("settings.json"), r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9","ANTHROPIC_API_KEY":"fixture-key"}}"#).unwrap();
        let cached = json!({"m":{
            "limit":{"context":200000,"output":64000}, "modalities":{"input":["text","image"]},
            "reasoning":true, "options":{"supportsThinkingToggle":false},
            "variants":{"low":{"reasoningEffort":"low"}}
        }});
        std::fs::create_dir(root.join("alkaid")).unwrap();
        std::fs::write(cache_path(&root), json!({"local":{"models":cached}}).to_string()).unwrap();
        for source in ["codex", "claude-code"] {
            let mut config = json!({"provider":{"local":{"preset":format!("local-{source}"),
                "models":{"m":{"variants":{"high":{"reasoningEffort":"high"}},"limit":{"output":2048}}}
            }}});
            let mut ruled = config.clone();
            ruled["provider"]["local"]["contextRules"] = json!([{ "keyword": "M", "context": 100000 }]);
            bind_fixture(&root, &ruled);
            expand(&mut ruled, &root);
            let selected = super::super::config::resolve_model(&ruled, Some("local/m/variant/high"), &Default::default()).unwrap();
            assert_eq!(selected.model.context_window, 100000, "{source}: rule overrides cached context");
            assert_eq!(selected.model.max_output_tokens, 2048);
            assert!(selected.model.supports_images);
            expand(&mut config, &root);
            let model = &config["provider"]["local"]["models"]["m"];
            assert_eq!(model["limit"], json!({"context":200000,"output":2048}), "{source}");
            for field in ["modalities", "reasoning", "options"] {
                assert_eq!(model[field], cached["m"][field], "{source}: {field}");
            }
            assert_eq!(model["variants"], json!({"low":{"reasoningEffort":"low"},"high":{"reasoningEffort":"high"}}));
            let selected = super::super::config::resolve_model(&config, Some("local/m/variant/high"), &Default::default()).unwrap();
            assert_eq!(selected.model.context_window, 200000);
            assert_eq!(selected.model.max_output_tokens, 2048);
            assert!(selected.model.supports_images);
            assert_eq!(selected.thinking_level.as_deref(), Some("high"));
        }
    }

    #[test]
    fn retired_antigravity_and_devin_providers_are_not_generic_http_providers() {
        let dir = tempfile::tempdir().unwrap();
        let list = super::list();
        assert!(!list.as_array().unwrap().iter().any(|p| p["id"] == "antigravity"));
        assert!(!list.as_array().unwrap().iter().any(|p| p["id"] == "devin"));
        let mut cfg = json!({"provider": {
            "old-agy": {"preset":"antigravity", "api":"openai-completions", "models":{"m":{}}},
            "old-agy-protocol": {"api":"antigravity"},
            "old-devin": {"preset":"devin", "api":"openai-completions", "models":{"m":{}}},
            "old-devin-protocol": {"api":"devin"},
            "antigravity": {"api":"openai-completions", "models":{"custom":{}}},
            "devin": {"api":"openai-completions", "models":{"custom":{}}}
        }});
        super::expand(&mut cfg, dir.path());
        assert_eq!(cfg["provider"].as_object().unwrap().len(), 2);
        assert!(cfg["provider"]["antigravity"]["models"]["custom"].is_object());
        assert!(cfg["provider"]["devin"]["models"]["custom"].is_object());
    }

    #[test]
    fn buddy_preset_is_unified_and_legacy_workbuddy_reuses_nova_login() {
        let list = super::list();
        assert_eq!(list.as_array().unwrap().iter().filter(|p| p["id"] == "codebuddy").count(), 1);
        assert!(!list.as_array().unwrap().iter().any(|p| p["id"] == "workbuddy"));
        assert_eq!(list.as_array().unwrap().iter().find(|p| p["id"] == "codebuddy").unwrap()["name"], "CodeBuddy");
        let dir = tempfile::tempdir().unwrap();
        let env = std::collections::HashMap::from([("CODEBUDDY_AUTH_TOKEN".into(), "cb-key".into()), ("WORKBUDDY_AUTH_TOKEN".into(), "wb-key".into())]);
        // 旧 workbuddy 预设与 codebuddySource 选项都归一为同一个 CodeBuddy 登录，不再读 WORKBUDDY_*。
        for raw in [json!({"preset":"workbuddy"}), json!({"preset":"codebuddy","options":{"codebuddySource":"workbuddy"}})] {
            let preset = preset_of(&raw).unwrap();
            let local = resolve_local(&raw, local_source(preset.id).unwrap(), &env, dir.path()).unwrap();
            assert_eq!(local["api"], "codebuddy");
            assert_eq!(local["options"]["apiKey"], "cb-key");
            assert_eq!(local["options"]["headers"]["X-Product"], "CodeBuddy");
            assert_eq!(local["options"]["baseURL"], "https://www.codebuddy.ai/v2");
        }
        let local = resolve_local(&json!({"preset":"codebuddy"}), "codebuddy", &env, dir.path()).unwrap();
        assert_eq!(local["options"]["apiKey"], "cb-key");
    }

    #[test]
    fn local_cli_apis_use_native_transport_and_cli_model_limits() {
        let source = "codebuddy";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().to_string();
        let env = std::collections::HashMap::from([
            ("APPDATA".into(), path.clone()), ("XDG_CONFIG_HOME".into(), path.clone()),
            ("HOME".into(), path.clone()), ("USERPROFILE".into(), path.clone()),
            ("CODEBUDDY_CONFIG_DIR".into(), path), ("CODEBUDDY_AUTH_TOKEN".into(), "native-key".into()),
        ]);
        let list = json!({ "data": [{ "id": "gpt-5-5-high", "name": "GPT-5.5 High Thinking",
            "context_length": 272000, "top_provider": { "max_completion_tokens": 128000 }, "reasoning_options": [] }] });
        let catalog = json!({ "openai": { "npm": "@ai-sdk/openai", "models": {
            "gpt-5-5-high": { "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["low", "high"] }] }
        } } });
        let models = convert(&list, None, Some(&catalog), source);
        let raw = json!({ "provider": { (source): { "preset": source, "options": { "apiKey": "stale-key" }, "models": models } } });
        let mut local = resolve_local(&raw["provider"][source], source, &env, dir.path()).unwrap();
        local["models"] = raw["provider"][source]["models"].clone();
        let config = json!({ "provider": { (source): local } });
        let resolved = super::super::config::resolve_model(&config, Some(&format!("{source}/gpt-5-5-high")), &Default::default()).unwrap();
        assert!(resolved.model.base_url.starts_with("https://"));
        assert_eq!(resolved.model.api, source);
        assert!(!resolved.api_key.is_empty());
        assert_ne!(resolved.api_key, "stale-key");
        assert!(resolved.model.requires_reasoning_content);
        assert_eq!(resolved.model.context_window, 272000);
        assert_eq!(resolved.model.max_output_tokens, 128000);
        assert!(!resolved.model.supports_reasoning_effort);
        assert!(!resolved.model.supports_thinking_toggle);
        assert!(config["provider"][source]["models"]["gpt-5-5-high"].get("variants").is_none());
        assert_eq!(super::list().as_array().unwrap().iter().find(|p| p["id"] == source).unwrap()["local"], true);
        assert_eq!(resolved.api_key, "native-key");
        assert!(!dir.path().join("runtime").exists(), "native loading must not unpack or launch Node");
    }

    #[test]
    fn server_support_follows_team_settings_and_preserves_model_protocols() {
        let dir = tempfile::tempdir().unwrap();
        let raw = json!({ "provider": { "team": { "preset": "server-support", "options": { "apiKey": "stale" } } } });
        let mut config = raw.clone();
        expand(&mut config, dir.path());
        assert_eq!(config["provider"]["team"]["models"], json!({}));
        assert!(resolve_local(&raw["provider"]["team"], "server-support", &Default::default(), dir.path()).is_err());
        std::fs::create_dir_all(dir.path().join("alkaid")).unwrap();
        let model_list = json!({ "data": [
            { "id": "custom-chat", "supported_endpoints": ["/chat/completions"] },
            { "id": "custom-responses", "supported_endpoints": ["/responses"] },
            { "id": "custom-claude", "supported_endpoints": ["/messages"] }
        ] });
        let mut models = convert(&model_list, None, None, "commandcode");
        models.get_mut("custom-responses").unwrap()["relayPath"] = json!("/gpt");
        std::fs::write(cache_path(dir.path()), json!({ "team": { "models": models } }).to_string()).unwrap();
        for token in ["alice/first", "alice/rotated"] {
            std::fs::write(dir.path().join("settings.json"), json!({ "relayServer": " http://localhost:8320/ ", "relayToken": token }).to_string()).unwrap();
            let mut config = raw.clone();
            bind_fixture(dir.path(), &config);
            expand(&mut config, dir.path());
            let provider = &config["provider"]["team"];
            assert_eq!(provider["options"]["baseURL"], "http://localhost:8320/cc");
            assert_eq!(provider["options"]["apiKey"], token);
            assert_eq!(provider["name"], "server support");
            assert_eq!(provider["models"].as_object().unwrap().len(), 3);
            for (id, api) in [("custom-chat", DEFAULT_API), ("custom-responses", "openai-responses"), ("custom-claude", "anthropic-messages")] {
                let resolved = super::super::config::resolve_model(&config, Some(&format!("team/{id}")), &Default::default()).unwrap();
                assert_eq!(resolved.api_key, token);
                assert_eq!(resolved.model.api, api);
                assert!(resolved.model.command_code);
                assert_eq!(resolved.model.base_url, if id == "custom-responses" { "http://localhost:8320/gpt" } else { "http://localhost:8320/cc" });
            }
        }
        assert_eq!(raw["provider"]["team"]["options"]["apiKey"], "stale", "runtime credentials are not persisted into provider config");
        assert!(list().as_array().unwrap().iter().any(|p| p["id"] == "server-support" && p["local"] == true));
    }

    #[test]
    fn server_support_adapts_relay_provider_from_v2_provider_cache() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("alkaid")).unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            json!({ "relayServer": "http://localhost:8320", "relayToken": "alice" }).to_string(),
        )
        .unwrap();
        let catalog = json!({
            "opencode": {
                "npm": "@ai-sdk/openai",
                "models": {
                    "claude-sonnet-4": {
                        "name": "Claude Sonnet 4",
                        "tool_call": true,
                        "provider": { "npm": "@ai-sdk/anthropic" },
                        "modalities": { "input": ["text", "image"] }
                    },
                    "deepseek-v4.1-flash": {
                        "name": "DeepSeek V4.1 Flash",
                        "tool_call": true,
                        "provider": { "npm": "@ai-sdk/openai-compatible" }
                    }
                }
            }
        });
        let opencode_preset = PRESETS.iter().find(|p| p.id == "opencode").unwrap();
        let meta = catalog.get("opencode").cloned().unwrap();
        let list_val = json!({ "data": [{ "id": "claude-sonnet-4" }, { "id": "deepseek-v4.1-flash" }] });
        let models = convert(&list_val, Some(&meta), Some(&catalog), opencode_preset.id);
        std::fs::write(
            cache_path(dir.path()),
            json!({
                "server-support": {
                    "relayPath": "/relay",
                    "relayPreset": "opencode",
                    "models": models
                }
            })
            .to_string(),
        )
        .unwrap();
        let mut config = json!({ "provider": { "server-support": { "preset": "server-support" } } });
        bind_fixture(dir.path(), &config);
        expand(&mut config, dir.path());

        let claude = super::super::config::resolve_model(
            &config,
            Some("server-support/claude-sonnet-4"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(claude.model.base_url, "http://localhost:8320/relay");
        assert_eq!(claude.model.api, "anthropic-messages");
        assert!(!claude.model.command_code);
        assert_eq!(claude.api_key, "alice");

        let ds = super::super::config::resolve_model(
            &config,
            Some("server-support/deepseek-v4.1-flash"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(ds.model.base_url, "http://localhost:8320/relay");
        assert_eq!(ds.model.api, "openai-completions");
        assert!(!ds.model.command_code);

        // 自定义 relayApi 时应继承为 provider 默认协议
        std::fs::write(
            cache_path(dir.path()),
            json!({
                "server-support": {
                    "relayPath": "/custom",
                    "relayPreset": "openai-compatible",
                    "relayApi": "openai-responses",
                    "models": { "custom-gpt": { "name": "Custom GPT" } }
                }
            })
            .to_string(),
        )
        .unwrap();
        let mut custom_config = json!({ "provider": { "server-support": { "preset": "server-support" } } });
        bind_fixture(dir.path(), &custom_config);
        expand(&mut custom_config, dir.path());
        let custom = super::super::config::resolve_model(
            &custom_config,
            Some("server-support/custom-gpt"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(custom.model.base_url, "http://localhost:8320/custom");
        assert_eq!(custom.model.api, "openai-responses");
        assert!(!custom.model.command_code);
    }

    #[test]
    fn server_support_inherits_the_whole_model_route() {
        let mut models = Map::from_iter([("b/m".to_string(), json!({"relayModel":"m", "relayPath":"/relay/b"}))]);
        let mut info = json!({"model":"a/offline", "modelCandidates":["a/offline","b/m"], "computerModel":"ignored"});
        apply_team_scene_routes(&mut models, &info, None).unwrap();
        assert_eq!(models["b/m"]["relayPath"], "/relay/b");
        info["modelRoute"] = json!("/v2/provider-route/model");
        apply_team_scene_routes(&mut models, &info, None).unwrap();
        assert_eq!(models["b/m"]["relayPath"], "/v2/provider-route/model");
        let scenes = server_scene_models(&json!({"provider":{"team":{"preset":"server-support","models":models}}})).unwrap();
        assert_eq!(scenes, json!({"lightweight":"team/b/m","coding":"team/b/m","computer":"team/b/m"}));
        models.clear();
        assert!(apply_team_scene_routes(&mut models, &info, None).is_err());
    }

    #[test]
    fn server_support_multi_provider_and_specified_model() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("alkaid")).unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            json!({ "relayServer": "http://localhost:8320", "relayToken": "alice" }).to_string(),
        )
        .unwrap();
        let mut models = Map::new();
        models.insert(
            "opencode-go/deepseek-v4.1-flash".into(),
            json!({
                "name": "DeepSeek V4.1 Flash",
                "relayPath": "/relay/opencode-go",
                "relayPreset": "opencode-go",
                "relayModel": "deepseek-v4.1-flash",
                "variants": { "medium": { "reasoningEffort": "medium" }, "high": { "reasoningEffort": "high" } }
            }),
        );
        models.insert(
            "commandcode/qwen/qwen3.8-flash".into(),
            json!({
                "name": "Qwen 3.8 Flash",
                "relayPath": "/relay/commandcode",
                "relayPreset": "commandcode",
                "relayModel": "qwen/qwen3.8-flash"
            }),
        );
        apply_server_specified_model(&mut models, "opencode-go/deepseek-v4.1-flash/variant/high", None, "serverModel", "serverModelVariant").unwrap();
        apply_server_specified_model(&mut models, "qwen/qwen3.8-flash", None, "serverComputer", "serverComputerVariant").unwrap();
        assert_eq!(models["opencode-go/deepseek-v4.1-flash"]["serverModel"], true);
        assert_eq!(models["opencode-go/deepseek-v4.1-flash"]["serverModelVariant"], "high");
        assert_eq!(models["commandcode/qwen/qwen3.8-flash"]["serverComputer"], true);
        assert!(apply_server_specified_model(&mut models, "missing/model", None, "serverModel", "serverModelVariant").is_err());
        assert!(apply_server_specified_model(&mut models, "opencode-go/deepseek-v4.1-flash/variant/bogus", None, "serverModel", "serverModelVariant").is_err());

        // 单条目 provider map（无前缀存储）应能匹配带 <id>/ 前缀的 model 指定，并支持 deepseek-flash 增强档位（niu-m / legend）
        let mut single_models = Map::new();
        single_models.insert(
            "deepseek-v4.1-flash".into(),
            json!({ "name": "DeepSeek V4.1 Flash", "variants": { "high": { "reasoningEffort": "high" } } }),
        );
        apply_server_specified_model(&mut single_models, "opencode-go/deepseek-v4.1-flash/variant/niu-m", Some("opencode-go"), "serverModel", "serverModelVariant").unwrap();
        assert_eq!(single_models["deepseek-v4.1-flash"]["serverModel"], true);
        assert_eq!(single_models["deepseek-v4.1-flash"]["serverModelVariant"], "niu-m");

        std::fs::write(
            cache_path(dir.path()),
            json!({ "server-support": { "models": models } }).to_string(),
        )
        .unwrap();
        let mut config = json!({ "provider": { "server-support": { "preset": "server-support" } } });
        bind_fixture(dir.path(), &config);
        expand(&mut config, dir.path());

        assert_eq!(
            server_scene_models(&config),
            Some(json!({
                "lightweight": "server-support/opencode-go/deepseek-v4.1-flash/variant/high",
                "coding": "server-support/opencode-go/deepseek-v4.1-flash/variant/high",
                "computer": "server-support/opencode-go/deepseek-v4.1-flash/variant/high",
            }))
        );

        let oc = super::super::config::resolve_model(
            &config,
            Some("server-support/opencode-go/deepseek-v4.1-flash"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(oc.model.id, "deepseek-v4.1-flash");
        assert_eq!(oc.model.base_url, "http://localhost:8320/relay/opencode-go");
        assert!(!oc.model.command_code);

        let cc = super::super::config::resolve_model(
            &config,
            Some("server-support/commandcode/qwen/qwen3.8-flash"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(cc.model.id, "qwen/qwen3.8-flash");
        assert_eq!(cc.model.base_url, "http://localhost:8320/relay/commandcode");
        assert!(cc.model.command_code);
    }

    #[tokio::test]
    async fn local_presets_fetch_all_pages_despite_selected_model_and_keep_private_options() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for source in ["codex", "claude-code"] {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let (variable, api) = if source == "codex" {
                std::fs::write(dir.path().join("config.toml"), format!(r#"
model = "selected"
model_provider = "proxy"
model_reasoning_effort = "high"
[model_providers.proxy]
base_url = "{base}/v1"
env_key = "TEST_KEY"
"#)).unwrap();
                ("CODEX_HOME", "openai-responses")
            } else {
                std::fs::write(dir.path().join("settings.json"), json!({
                    "model": "selected", "effortLevel": "high", "env": {
                        "ANTHROPIC_BASE_URL": base, "ANTHROPIC_AUTH_TOKEN": "test-token"
                    }
                }).to_string()).unwrap();
                ("CLAUDE_CONFIG_DIR", "anthropic-messages")
            };
            let env = std::collections::HashMap::from([
                (variable.into(), dir.path().to_string_lossy().into_owned()),
                ("TEST_KEY".into(), "test-token".into()),
            ]);
            let config = json!({ "preset": format!("local-{source}"), "options": {
                "apiKey": "stale-key", "temperature": 0.5, "headers": {"X-Route": "test"}
            }, "models": { "old-cache-only": {} } });
            let provider = resolve_local(&config, source, &env, dir.path()).unwrap();
            assert_eq!(provider["api"], api);
            assert!(provider["models"].get("old-cache-only").is_none());
            assert_eq!(provider["options"]["temperature"], 0.5);
            assert_eq!(provider["name"], if source == "codex" { "本地 Codex" } else { "本地 Claude Code" });
            let server = tokio::spawn(async move {
                for page in 0..3 {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    let mut buf = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut buf).await.unwrap();
                        assert!(n > 0);
                        request.extend_from_slice(&buf[..n]);
                    }
                    let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                    assert!(request.starts_with(if page == 1 { "get /v1/models?after_id=selected " } else { "get /v1/models " }));
                    assert!(request.contains("authorization: bearer test-token\r\n"));
                    assert!(request.contains("x-route: test\r\n"));
                    assert!(!request.contains("stale-key"));
                    if source == "claude-code" { assert!(request.contains("anthropic-version: 2023-06-01\r\n")); }
                    if page == 2 {
                        socket.write_all(b"HTTP/1.1 503 Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await.unwrap();
                        continue;
                    }
                    let body = if page == 0 {
                        json!({"data":[{"id":"selected"}],"has_more":true,"last_id":"selected"})
                    } else {
                        json!({"data":[{"id":"another","name":"另一个模型"}],"has_more":false})
                    }.to_string();
                    socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                }
            });
            let mut catalog = Some(json!({ "openai": { "models": { "selected": {
                "reasoning": true, "limit": {"context": 100000},
                "reasoning_options": [{"type":"effort","values":["low","high"]}]
            } } } }));
            catalog=Some(directory_entries(catalog.take(),Some(json!({"example/selected":{"id":"example/selected","limit":{"context":100000}}}))).unwrap());
            let models = tokio::time::timeout(Duration::from_secs(5), fetch_local_models(
                &reqwest::Client::builder().no_proxy().build().unwrap(), provider.clone(), &mut catalog, &env
            )).await.unwrap().unwrap();
            assert_eq!(models.len(), 2);
            assert_eq!(models["another"]["name"], "另一个模型");
            assert_eq!(models["selected"]["limit"]["context"], 100000);
            assert_eq!(models["selected"]["options"]["reasoningEffort"], "high");
            assert_eq!(models["selected"]["variants"]["low"]["reasoningEffort"], "low");
            assert!(models.values().all(|m| m.get("api").is_none()));
            let mut expanded = models.clone();
            merge_local_models(&mut expanded, provider["models"].as_object().unwrap());
            assert_eq!(expanded, models, "展开本地选择不能丢掉缓存中的能力和档位");
            let failed = tokio::time::timeout(Duration::from_secs(5), fetch_local_models(
                &reqwest::Client::builder().no_proxy().build().unwrap(), provider, &mut catalog, &env
            )).await.unwrap();
            assert!(failed.unwrap_err().contains("503"), "失败时不得返回单模型列表覆盖完整缓存");
            server.await.unwrap();
        }
    }

    #[test]
    fn local_import_keeps_configured_protocol_and_effort_with_or_without_catalog() {
        let provider = json!({ "api": "openai-responses", "options": {
            "baseURL": "https://proxy.example/v1", "apiKey": "test-key"
        }, "models": { "custom/model": {
            "reasoning": true, "options": { "reasoningEffort": "high" },
            "variants": { "high": { "reasoningEffort": "high" } }
        } } });
        let catalog = json!({ "upstream": { "models": { "custom/model": {
            "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["low", "high"] }]
        } } } });
        for catalog in [None, Some(&catalog)] {
            let imported = convert_local(provider.clone(), "custom/model", &Value::Null, catalog).unwrap();
            assert_eq!(imported["model"], "custom/model/variant/high");
            assert_eq!(imported["provider"]["api"], "openai-responses");
            assert_eq!(imported["provider"]["options"]["apiKey"], "test-key");
            assert_eq!(imported["provider"]["models"]["custom/model"]["variants"]["low"].is_object(), catalog.is_some());
        }
        let provider = json!({ "api": "anthropic-messages", "options": { "baseURL": "https://api.example" }, "models": {} });
        assert!(convert_local(provider.clone(), "", &Value::Null, None).is_err());
        let imported = convert_local(provider, "", &json!({ "data": [{ "id": "from-api", "supported_endpoints": ["/responses"] }] }), None).unwrap();
        assert_eq!(imported["model"], "from-api");
        assert!(imported["provider"]["models"]["from-api"].get("api").is_none());
    }

    #[test]
    fn degraded_cache_without_model_catalog_expires_quickly() {
        let fresh = json!({ "fingerprint": "p", "fetchedAt": 1000, "models": {} });
        assert!(cache_fresh(&fresh, "p", 1000 + CACHE_TTL_SECS - 1));
        assert!(!cache_fresh(&fresh, "p", 1000 + CACHE_TTL_SECS));
        assert!(!cache_fresh(&fresh, "q", 1000));
        let degraded = json!({ "fingerprint": "p", "fetchedAt": 1000, "noCatalog": true, "models": {} });
        assert!(cache_fresh(&degraded, "p", 1000 + NO_CATALOG_CACHE_TTL_SECS - 1));
        assert!(!cache_fresh(&degraded, "p", 1000 + NO_CATALOG_CACHE_TTL_SECS));
    }

    #[test]
    fn converts_commandcode_and_models_dev_lists() {
        let cc = json!({ "data": [
            { "id": "claude-opus-5-5", "name": "Claude Opus 5.5", "context_length": 1000000, "supported_endpoints": ["/messages"] },
            { "id": "deepseek/deepseek-v4-pro", "context_length": 1000000, "supported_endpoints": ["/chat/completions", "/responses"] },
            { "id": "jev-1", "supported_endpoints": ["/systemone"] },
            { "id": "odd", "supported_endpoints": ["/systemone"] },
        ]});
        let models = convert(&cc, None, None, "");
        assert_eq!(models["claude-opus-5-5"], json!({ "api": "anthropic-messages", "name": "Claude Opus 5.5", "providerContextCap": 1000000 }));
        assert_eq!(models["deepseek/deepseek-v4-pro"], json!({ "providerContextCap": 1000000 }));
        assert!(!models.contains_key("jev-1") && !models.contains_key("odd"));

        let zen = json!({ "data": [{ "id": "gpt-6" }, { "id": "glm-5.3" }, { "id": "gemini-4" }, { "id": "new-model" }] });
        let meta = json!({ "npm": "@ai-sdk/openai-compatible", "models": {
            "gpt-6": { "name": "GPT-6", "provider": { "npm": "@ai-sdk/openai" }, "reasoning": true,
                "reasoning_options": [{ "type": "effort", "values": ["low", "high"] }],
                "modalities": { "input": ["text", "image", "pdf"] }, "limit": { "context": 400000, "output": 128000 } },
            "glm-5.3": { "name": "GLM-5.3", "reasoning": true, "reasoning_options": [{ "type": "toggle" }] },
            "gemini-4": { "provider": { "npm": "@ai-sdk/google" } },
        }});
        let models = convert(&zen, Some(&meta), None, "");
        assert_eq!(models["gpt-6"], json!({
            "api": "openai-responses", "name": "GPT-6", "limit": { "context": 400000, "output": 128000 },
            "modalities": { "input": ["text", "image", "pdf"] }, "reasoning": true,
            "options": { "supportsReasoningEffort": true, "supportsThinkingToggle": false },
            "variants": { "low": { "reasoningEffort": "low" }, "high": { "reasoningEffort": "high" } },
        }));
        assert_eq!(models["glm-5.3"], json!({ "name": "GLM-5.3", "reasoning": true,
            "options": { "supportsReasoningEffort": false, "supportsThinkingToggle": true } }));
        assert!(!models.contains_key("gemini-4") && models.contains_key("new-model"));

        // /models 不可用（如 MiniMax 的 Anthropic 端点）：整份采用 models.dev，跳过弃用与不支持工具的模型。
        let minimax = json!({ "npm": "@ai-sdk/anthropic", "models": {
            "m3": { "name": "M3", "interleaved": { "field": "reasoning_content" } },
            "old": { "status": "deprecated" },
            "research": { "tool_call": false },
        }});
        let models = convert(&Value::Null, Some(&minimax), None, "");
        assert_eq!(Value::Object(models), json!({ "m3": {
            "api": "anthropic-messages", "name": "M3",
            "options": { "requiresReasoningContentOnAssistantMessages": true },
        }}));
    }

    #[test]
    fn compatible_provider_uses_its_own_output_limit_before_cross_provider_catalog() {
        let id = "deepseek/deepseek-v4.1-flash";
        let catalog = json!({
            "deepseek": { "models": { "deepseek-v4.1-flash": {
                "limit": { "context": 1_048_576, "output": 1_048_576 }
            } } },
            "commandcode": { "models": { id: {
                "canonical_model_id": "deepseek/deepseek-v4.1-flash",
                "limit": { "context": 1_000_000, "output": 384_000 },
                "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["high"] }]
            } } }
        });
        let mut list = json!({ "data": [{ "id": id, "context_length": 1_000_000,
            "supported_endpoints": ["/chat/completions"] }] });
        let models = convert(&list, None, Some(&catalog), "commandcode");
        assert_eq!(models[id]["limit"], json!({ "context": 1_000_000, "output": 384_000 }));
        assert!(models[id].get("api").is_none(), "catalog must not switch the live endpoint's protocol");
        assert_eq!(models[id]["variants"]["high"]["reasoningEffort"], "high");
        let config = json!({ "provider": { "cc": { "api": DEFAULT_API, "options": { "baseURL": "https://api.commandcode.ai/provider/v1" }, "models": models } } });
        let resolved = super::super::config::resolve_model(&config, Some(&format!("cc/{id}")), &Default::default()).unwrap();
        assert_eq!(resolved.model.context_window, 1_000_000);
        assert_eq!(resolved.model.max_output_tokens, 384_000);
        // /models 的显式值仍优先，不能被目录中的旧上限压低。
        list["data"][0]["top_provider"] = json!({ "max_completion_tokens": 393_216 });
        assert_eq!(convert(&list, None, Some(&catalog), "commandcode")[id]["limit"]["output"], 384_000);
        assert_eq!(convert(&list, None, Some(&catalog), "unknown")[id]["providerOutputCap"], 393_216);
        list["data"][0].as_object_mut().unwrap().remove("top_provider");
        assert!(convert(&list,None,Some(&catalog),"unknown")[id].get("limit").is_none(),"another provider's channel row is not the lab");
        let catalog=directory_entries(Some(catalog),Some(json!({id:{"id":id,"limit":{"output":1_048_576}}}))).unwrap();
        assert_eq!(convert(&list,None,Some(&catalog),"unknown")[id]["limit"]["output"],1_048_576);
    }

    #[test]
    fn expand_fills_preset_defaults_and_merges_cache() {
        let root = std::env::temp_dir().join(format!("lyra-presets-{}", std::process::id()));
        std::fs::create_dir_all(root.join("alkaid")).unwrap();
        std::fs::write(cache_path(&root), json!({ "cc": { "models": { "a": {}, "b": { "name": "B" } } } }).to_string()).unwrap();
        let mut config = json!({ "provider": {
            "cc": { "preset": "commandcode", "options": { "apiKey": "k" }, "models": { "b": { "name": "mine" } } },
            "plain": { "api": "openai-completions", "options": { "baseURL": "x" }, "models": { "m": {} } },
        }});
        bind_fixture(&root, &config);
        expand(&mut config, &root);
        let cc = &config["provider"]["cc"];
        assert_eq!(cc["options"]["baseURL"], "https://api.commandcode.ai/provider/v1");
        assert_eq!(cc["name"], "Command Code");
        assert_eq!(cc["models"], json!({ "a": {}, "b": { "name": "mine" } }));
        assert_eq!(config["provider"]["plain"]["models"], json!({ "m": {} }));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn context_rules_override_catalog_but_preserve_manual_limits_and_cache() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("alkaid")).unwrap();
        let cache = json!({ "cc": { "models": {
            "vendor/HAIKU-new": { "limit": { "context": 400000, "output": 32000 }, "variants": { "high": {} } },
            "alias": { "name": "Claude Haiku", "limit": { "context": 200000 } },
            "haiku-manual": { "limit": { "context": 200000 } },
            "other": { "limit": { "context": 300000 } }
        } } });
        let cache_text = cache.to_string();
        std::fs::write(cache_path(root.path()), &cache_text).unwrap();
        let raw = json!({ "provider": {
            "cc": { "preset": "commandcode", "contextRules": [
                { "keyword": " HAIKU ", "context": 100000 },
                { "keyword": "claude", "context": 150000 }
            ], "models": { "haiku-manual": { "limit": { "context": 64000, "output": 2048 } } } },
            "plain": { "api": "openai-completions", "options": { "baseURL": "http://x" },
                "contextRules": [{ "keyword": "haiku", "context": 80000 }],
                "models": { "vendor": { "haiku": {} }, "haiku-explicit": { "limit": { "context": 120000 } } } },
            "untouched": { "models": { "haiku": { "limit": { "context": 250000 } } } }
        } });
        let mut config = raw.clone();
        super::super::config::validate_context_rules(&config).unwrap();
        bind_fixture(root.path(), &config);
        let cache_text = std::fs::read_to_string(cache_path(root.path())).unwrap();
        expand(&mut config, root.path());
        let cc = &config["provider"]["cc"]["models"];
        assert_eq!(cc["vendor/HAIKU-new"]["limit"]["context"], 100000);
        assert_eq!(cc["vendor/HAIKU-new"]["limit"]["output"], 32000);
        assert_eq!(cc["alias"]["limit"]["context"], 100000);
        assert_eq!(cc["haiku-manual"]["limit"]["context"], 64000);
        assert_eq!(cc["haiku-manual"]["limit"]["output"], 2048);
        assert_eq!(cc["other"]["limit"]["context"], 300000);
        assert_eq!(config["provider"]["plain"]["models"]["vendor"]["haiku"]["limit"]["context"], 80000);
        assert_eq!(config["provider"]["plain"]["models"]["haiku-explicit"]["limit"]["context"], 120000);
        assert_eq!(config["provider"]["untouched"], raw["provider"]["untouched"]);
        let resolved = super::super::config::resolve_model(&config, Some("cc/vendor/HAIKU-new/variant/high"), &Default::default()).unwrap();
        assert_eq!(resolved.model.context_window, 100000);
        assert!(super::super::config::model_options(&config).iter().any(|option|
            option["value"] == "cc/vendor/HAIKU-new/variant/high" && option["_meta"]["contextWindow"] == 100000));
        let mut reordered = raw.clone();
        reordered["provider"]["cc"]["contextRules"].as_array_mut().unwrap().reverse();
        expand(&mut reordered, root.path());
        assert_eq!(reordered["provider"]["cc"]["models"]["alias"]["limit"]["context"], 150000);
        let mut removed = raw.clone();
        removed["provider"]["cc"].as_object_mut().unwrap().remove("contextRules");
        expand(&mut removed, root.path());
        assert_eq!(removed["provider"]["cc"]["models"]["vendor/HAIKU-new"]["limit"]["context"], 400000);
        assert_eq!(std::fs::read_to_string(cache_path(root.path())).unwrap(), cache_text);
    }

    #[test]
    fn opendesign_preset_uses_cloud_api_defaults() {
        let root = tempfile::tempdir().unwrap();
        let mut config = json!({ "provider": {
            "od": { "preset": "opendesign", "options": { "apiKey": "test-key" } }
        }});
        bind_fixture(root.path(), &config);
        expand(&mut config, root.path());
        let provider = &config["provider"]["od"];
        assert_eq!(provider["name"], "OpenDesign");
        assert_eq!(provider["api"], "openai-completions");
        assert_eq!(provider["options"], json!({
            "baseURL": "https://amr-link.open-design.ai/v1", "apiKey": "test-key"
        }));
        assert!(list().as_array().unwrap().contains(&json!({
            "id": "opendesign", "name": "OpenDesign",
            "baseURL": "https://amr-link.open-design.ai/v1", "local": false
        })));
    }

    #[test]
    fn opendesign_eco_aligns_with_v41_flash() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("alkaid")).unwrap();
        std::fs::write(cache_path(root.path()), json!({ "od": { "models": {
            "deepseek-v4.1-flash": {
                "name": "DeepSeek V4.1 Flash", "reasoning": true,
                "modalities": { "input": ["text", "image"] },
                "limit": { "context": 1_048_000, "output": 128_000 },
                "options": { "requiresReasoningContentOnAssistantMessages": true },
                "variants": { "high": { "reasoningEffort": "high" } }
            },
            "deepseek-v4.1-flash-eco": { "limit": { "context": 1_048_000, "output": 128_000 } }
        } } }).to_string()).unwrap();
        let mut config = json!({ "provider": { "od": { "preset": "opendesign" } } });
        bind_fixture(root.path(), &config);
        expand(&mut config, root.path());
        let models = &config["provider"]["od"]["models"];
        let eco = &models["deepseek-v4.1-flash-eco"];
        assert_eq!(eco["modalities"], models["deepseek-v4.1-flash"]["modalities"]);
        assert_eq!(eco["variants"], models["deepseek-v4.1-flash"]["variants"]);
        assert_eq!(eco["options"], models["deepseek-v4.1-flash"]["options"]);
        assert_eq!(eco["limit"], models["deepseek-v4.1-flash"]["limit"]);
        assert_eq!(eco["name"], "DeepSeek V4.1 Flash Eco");
        // 手写条目是整条替换；只写名字时同样不能丢能力。
        let mut renamed = json!({ "provider": { "od": { "preset": "opendesign",
            "models": { "deepseek-v4.1-flash-eco": { "name": "Eco 便宜版" } } } } });
        expand(&mut renamed, root.path());
        let eco = &renamed["provider"]["od"]["models"]["deepseek-v4.1-flash-eco"];
        assert_eq!(eco["name"], "Eco 便宜版");
        assert_eq!(eco["modalities"]["input"], json!(["text", "image"]));
    }

    #[test]
    fn independent_lab_feed_exact_duplicates_partial_or_unavailable() {
        let p=json!({"host":{"models":{"own":{"limit":{"output":500}},"mapped":{"canonical_model_id":"lab/a"}}}});
        let labs=json!({"lab/a":{"id":"lab/a","limit":{"context":1000,"output":600}},
            "lab/bare":{"id":"lab/bare","limit":{"output":5}},"another/bare":{"id":"another/bare","limit":{"output":7}},
            "lab/invalid":{"id":"different/name","limit":{"output":99}}});
        let both=directory_entries(Some(p.clone()),Some(labs.clone())).unwrap();
        let raw=json!({"data":[{"id":"own"},{"id":"mapped"},{"id":"a"},{"id":"bare"},{"id":"lab/bare"},
            {"id":"a-eco"},{"id":"a-1214"},{"id":"route/a"},{"id":"lab/invalid"},
            {"id":"live-alias","canonical_model_id":"another/bare"},{"id":"bare2","owned_by":"lab","canonical_model_id":"lab/a"}]});
        let rows=convert(&raw,None,Some(&both),"host");
        assert_eq!(rows["own"]["limit"]["output"],500);assert_eq!(rows["mapped"]["limit"]["context"],1000);
        assert_eq!(rows["a"]["limit"]["output"],600);assert_eq!(rows["lab/bare"]["limit"]["output"],5);
        assert_eq!(rows["live-alias"]["limit"]["output"],7);
        for id in ["bare","a-eco","a-1214","route/a","lab/invalid"] { assert!(rows[id].get("limit").is_none(),"{id}"); }
        let partial=directory_entries(Some(p),None).unwrap();
        let mut rows=convert(&raw,None,Some(&partial),"host");
        let previous=json!({"connection":"p","models":{"own":{"limit":{"output":999}},"mapped":{"limit":{"context":1000,"output":600}}}});
        assert!(incomplete_directory(Some(&partial))); retain_directory_on_outage(&mut rows,&previous,false);
        assert_eq!(rows["own"]["limit"]["output"],500,"fresh provider wins");
        assert_eq!(rows["mapped"]["limit"]["output"],600);assert_eq!(rows["mapped"]["catalogStaleFields"]["output"],true);
        assert!(directory_entries(None,None).is_err());
        assert!(!incomplete_directory(Some(&both)));
    }

    #[test]
    fn exact_limits_reject_other_routes_and_ambiguous_models() {
        let c=json!({"a":{"api":"https://gw/v1","models":{"same":{"limit":{"output":2}}}},
            "b":{"api":"https://gw/v2","models":{"same":{"limit":{"output":3}}}},
            "openai":{"models":{"same":{"limit":{"output":4}}}},
            "deepseek":{"models":{"same":{"limit":{"output":5}}}}});
        assert_eq!(provider_for_endpoint(Some(&c), "https://gw/v1/"),Some("a"));
        assert_eq!(provider_for_endpoint(Some(&c), "https://gw/"),None);
        let list=json!({"data":[{"id":"same","max_completion_tokens":1},{"id":"same-1214","metadata":{"output_budget":2}}]});
        for (id,n) in [("a",2),("b",3)] {
            let rows=convert(&list,None,Some(&c),id);
            assert_eq!(rows["same"]["limit"]["output"],n);
            assert_eq!(rows["same"]["providerOutputCap"],1);
            assert!(rows["same-1214"].get("limit").is_none());
        }
        assert!(convert(&list,None,Some(&c),"unlisted")["same"].get("limit").is_none());
        assert!(catalog_limits(None,Some(&c),"unrelated/same").is_none());
        let mut rows = convert(&list, None, None, "a");
        let previous = json!({"connection":"checked","models":{"same":{"limit":{"output":2},"providerOutputCap":99}}});
        retain_directory_on_outage(&mut rows, &previous, true);
        assert_eq!(rows["same"]["limit"]["output"],2);
        assert_eq!(rows["same"]["providerOutputCap"],1);
        assert_eq!(rows["same"]["catalogStale"],true);
    }

    #[tokio::test]
    async fn refresh_saved_fields_real_http_without_saving_draft_or_reusing_wrong_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let root=tempfile::tempdir().unwrap();
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url=format!("http://{}/v1",listener.local_addr().unwrap());
        let saved=json!({"preset":"openai-compatible","name":"saved","options":{"baseURL":url,"apiKey":"fixture-one","headers":{"X-Route":"fixture-channel"}},
            "models":{"m":{"name":"Outdated automatic","fieldSources":{"name":"auto","context":"auto","output":"manual"},
                "limit":{"context":111,"output":120000}},"legacy":{"limit":{"context":98}}}});
        let cfg=json!({"provider":{"p":saved},"unrelated":"safe"});
        let config_file=root.path().join("alkaid/config.jsonc");
        std::fs::create_dir_all(config_file.parent().unwrap()).unwrap();
        std::fs::write(&config_file,cfg.to_string()).unwrap();
        let cat=json!({"source":{"api":url,"models":{"m":{"name":"New name","limit":{"context":800000,"output":384000}}}}});
        let mut renamed_cfg=cfg.clone();
        renamed_cfg["provider"]["p"]["models"]=json!({"B":{"limit":{"output":7}}});
        let race_file=config_file.clone();
        let task=tokio::spawn(async move {
            for phase in 0..4 {
                let (mut sock,_)=listener.accept().await.unwrap();
                let mut data=Vec::new();
                while !data.windows(4).any(|w| w==b"\r\n\r\n") {
                    let mut chunk=[0;1024]; let n=sock.read(&mut chunk).await.unwrap(); assert!(n>0);
                    data.extend_from_slice(&chunk[..n]);
                }
                let text=String::from_utf8(data).unwrap().to_lowercase();assert!(text.starts_with("get /v1/models "));
                assert!(text.contains("x-route: fixture-channel"));
                let cap=if text.contains("bearer fixture-one") {32000} else {17};
                if phase == 2 { std::fs::write(&race_file,renamed_cfg.to_string()).unwrap(); }
                let body=if phase == 1 { json!({"data":[{"id":"m","metadata":{"output_budget":999999}}]}) }
                    else { json!({"data":[{"id":"m","context_length":1048000,"max_completion_tokens":cap}]}) }.to_string();
                sock.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let http=reqwest::Client::builder().no_proxy().build().unwrap();
        let mut draft=saved.clone();draft["name"]=json!("not saved");draft["models"]["unsaved"]=json!({});
        let (committed,result)=fetch_for_settings_with_catalog(&http,root.path(),"p",&draft,Some(cat.clone())).await.unwrap();
        assert!(committed);assert_eq!(result["m"]["limit"],json!({"context":800000,"output":384000}));
        assert_eq!(result["m"]["providerOutputCap"],32000);assert!(result.get("unsaved").is_none());
        assert_eq!(saved_catalogs(root.path(),&cfg["provider"]).unwrap()["p"],result);
        let another=json!({"p":{"preset":"openai-compatible","options":{"apiKey":"another-route"}}});
        assert!(saved_catalogs(root.path(),&another).unwrap().get("p").is_none(),"do not show a later provider in an earlier form");
        let mut reopened=saved_config(root.path()).unwrap();assert_eq!(reopened,cfg);
        expand(&mut reopened,root.path());
        let row=&reopened["provider"]["p"]["models"]["m"];
        assert_eq!(row["name"],"New name");assert_eq!(row["limit"],json!({"context":800000,"output":120000}));
        let req=super::super::config::resolve_model(&reopened,Some("p/m"),&Default::default()).unwrap();
        assert_eq!(req.model.max_output_tokens,32000);assert_eq!(req.model.context_window,800000);
        assert_eq!(reopened["provider"]["p"]["models"]["legacy"]["limit"]["context"],98);
        // Cold next click: the provider omitted both limits. Its previous exact constraints survive,
        // even though the current models.dev output is larger and a budget was returned.
        let (_,sparse)=fetch_for_settings_with_catalog(&http,root.path(),"p",&draft,Some(cat.clone())).await.unwrap();
        assert_eq!(sparse["m"]["providerOutputCap"],32000,"an omitted hard cap is not a cap removal");
        assert_eq!(sparse["m"]["providerContextCap"],1048000);
        assert_eq!(sparse["m"]["limit"]["output"],384000);
        let mut reopened=saved_config(root.path()).unwrap(); expand(&mut reopened,root.path());
        assert_eq!(super::super::config::resolve_model(&reopened,Some("p/m"),&Default::default()).unwrap().model.max_output_tokens,32000);
        let before=std::fs::read(cache_path(root.path())).unwrap();
        // A different saved manual ID on the same account while the fetch was in flight is not target A.
        assert!(fetch_for_settings_with_catalog(&http,root.path(),"p",&draft,Some(cat.clone())).await.is_err());
        assert_eq!(std::fs::read(cache_path(root.path())).unwrap(),before);
        assert!(saved_config(root.path()).unwrap()["provider"]["p"]["models"].get("B").is_some());
        std::fs::write(&config_file,cfg.to_string()).unwrap();
        draft["options"]["apiKey"]=json!("fixture-two");
        let (committed, preview)=fetch_for_settings_with_catalog(&http,root.path(),"p",&draft,Some(cat)).await.unwrap();
        assert!(!committed);assert_eq!(preview["m"]["providerOutputCap"],17);
        assert_eq!(std::fs::read(cache_path(root.path())).unwrap(),before);
        assert_eq!(saved_config(root.path()).unwrap(),cfg);
        // Replacing a saved provider never exposes an older account's catalog.
        let new_cfg=json!({"provider":{"p":draft}});
        std::fs::write(&config_file,new_cfg.to_string()).unwrap();
        assert!(saved_catalogs(root.path(),&new_cfg["provider"]).unwrap().get("p").is_none());
        task.await.unwrap();
    }

    #[test]
    fn output_limits_keep_endpoint_caps_and_manual_preferences_separate() {
        let catalog = json!({
            "deepseek": { "models": { "deepseek-flash": {
                "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                "limit": { "output": 393216 }
            } } },
            "gateway": { "models": {
                "deepseek-v4.1-flash-1214": { "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214" },
                "mixed": { "limit": { "output": 88000 } }
            } }
        });
        let id = "deepseek-v4.1-flash-1214";
        let key=format!("deepseek/{id}");
        let catalog=directory_entries(Some(catalog),Some(json!({key.clone():{"id":key,"limit":{"output":393216}}}))).unwrap();
        let list = json!({ "data": [
            { "id": id, "metadata": { "output_budget": 32000 } },
            { "id": "mixed", "top_provider": { "max_completion_tokens": 0 }, "max_output_tokens": -1 },
            { "id": "foo", "top_provider": { "max_completion_tokens": 0 },
              "max_completion_tokens": "4096", "max_output_tokens": 8192 },
            { "id": "bad", "maxOutputTokens": "NaN", "max_output_tokens": 3.5, "metadata": { "output_budget": 123 } },
            { "id": "alias", "maxOutputTokens": "8192" },
            { "id": "other", "limit": { "output": 32768 } }
        ] });
        let mut models = convert(&list, None, Some(&catalog), "gateway");
        assert_eq!(models[id]["limit"]["output"], 393216);
        assert_eq!(models["mixed"]["limit"]["output"], 88000);
        assert_eq!(models["foo"]["providerOutputCap"], 4096);
        assert_eq!(models["alias"]["providerOutputCap"], 8192);
        assert_eq!(models["other"]["providerOutputCap"], 32768);
        assert!(models["bad"].get("limit").is_none());
        let manual = json!({ "foo": { "limit": { "output": 64000 } }, "alias": { "limit": { "output": 1024 } } });
        merge_preset_models(&mut models, manual.as_object().unwrap());
        let config = json!({ "provider": { "p": { "api": DEFAULT_API,
            "options": { "baseURL": "https://example.test/v1" }, "models": models } } });
        for (key, expected) in [("foo",4096), ("alias",1024), (id,393216)] {
            let resolved = super::super::config::resolve_model(&config, Some(&format!("p/{key}")), &Default::default()).unwrap();
            assert_eq!(resolved.model.max_output_tokens, expected);
        }
        assert_eq!(config["provider"]["p"]["models"]["foo"]["limit"]["output"], 64000);
        let mut custom = json!({ "mixed": { "reasoning": false }, "alias": { "limit": { "output": 1000 } } });
        enrich_non_preset_tree(&mut custom, "", Some(&models));
        assert_eq!(custom["mixed"]["limit"]["output"], 88000);
        assert_eq!(custom["alias"]["limit"]["output"], 1000);
    }

    #[test]
    fn standalone_variants_and_eco_snapshots_never_inherit_base_limits() {
        let base = "deepseek-v4.1-flash";
        let eco = "deepseek-v4.1-flash-eco-1214";
        let catalog = json!({ "deepseek": { "models": { base: { "limit": { "output": 393216 } } } } });
        for id in [eco, "deepseek-v4.1-flash-fast"] {
            let models = convert(&json!({ "data": [{ "id": id, "metadata": { "output_budget": 32000 } }] }),
                None, Some(&catalog), "opendesign");
            assert!(models[id].get("limit").is_none());
            assert!(!models.contains_key(base));
        }
        let mut models = convert(&json!({ "data": [{ "id": base }, { "id": eco, "max_output_tokens": 8192 }] }),
            None, Some(&catalog), "opendesign");
        assert!(models[eco].get("limit").is_none());
        assert_eq!(models[eco]["providerOutputCap"], 8192);
        models.get_mut(eco).unwrap()["limit"]["output"] = json!(2048);
        align_opendesign_eco(&mut models);
        assert_eq!(models[eco]["limit"]["output"], 2048);
        assert_eq!(models[eco]["providerOutputCap"], 8192);
    }

    #[test]
    fn opendesign_keeps_declared_input_modalities_only() {
        let live = json!({"data":[{"id":"av","architecture":{"input_modalities":["text","image","audio","video"]}},
            {"id":"doc","architecture":{"input_modalities":["text","image","file"]}},
            {"id":"video-out","architecture":{"input_modalities":["text"],"output_modalities":["video"]}}]});
        let models = convert(&live, None, None, "opendesign");
        assert_eq!(models["av"]["modalities"]["input"], json!(["text","image","audio","video"]));
        assert_eq!(models["doc"]["modalities"]["input"], json!(["text","image","file"]));
        assert!(models["video-out"].get("modalities").is_none());
    }

    #[test]
    fn opendesign_partial_parameters_do_not_hide_models() {
        let params = json!(["reasoning", "include_reasoning"]);
        let list = json!({ "data": [
            { "id": "deepseek-v4-flash", "supported_parameters": params },
            { "id": "no-tools", "supported_parameters": params },
            { "id": "live-tools", "supported_parameters": ["tools"] },
            { "id": "no-parameters" }
        ] });
        let meta = json!({ "models": { "no-tools": { "tool_call": false }, "live-tools": { "tool_call": false } } });
        let od = convert(&list, Some(&meta), None, "opendesign");
        assert!(od.contains_key("deepseek-v4-flash"));
        assert!(!od.contains_key("no-tools"));
        assert!(od.contains_key("live-tools") && od.contains_key("no-parameters"));
        assert!(!convert(&list, Some(&meta), None, "commandcode").contains_key("deepseek-v4-flash"));
    }

    #[test]
    fn opendesign_directory_uses_catalog_for_both_limits_and_keeps_live_protocol() {
        let mut list = json!({ "data": [{ "id": "m",
            "architecture": { "input_modalities": ["text", "image"] },
            "metadata": { "context_limit": 1_000_000, "output_budget": 32_000 }
        }] });
        let catalog = json!({ "anthropic": { "npm": "@ai-sdk/anthropic", "models": {
            "m": { "limit": { "context": 200_000, "output": 64_000 } }
        } } });
        let catalog=directory_entries(Some(catalog),Some(json!({"lab/m":{"id":"lab/m","limit":{"context":200000,"output":64000}}}))).unwrap();
        let models = convert(&list, None, Some(&catalog), "opendesign");
        assert_eq!(models["m"]["limit"], json!({ "context": 200_000, "output": 64_000 }));
        assert!(convert(&list, None, None, "opendesign")["m"].get("limit").is_none());
        assert_eq!(models["m"]["modalities"]["input"], json!(["text", "image"]));
        assert!(models["m"].get("api").is_none());
        assert_eq!(convert(&list, None, Some(&catalog), "openai-compatible")["m"]["limit"],
            json!({ "context": 200_000, "output": 64_000 }));
        list["data"][0]["metadata"] = json!({ "context_limit": 0, "output_budget": "invalid" });
        assert_eq!(convert(&list, None, Some(&catalog), "opendesign")["m"]["limit"],
            json!({ "context": 200_000, "output": 64_000 }));

        // OpenDesign 对 minimax-m4 等支持视觉的模型常默认填 ["text"]：按目录补齐图片模态，纯文本模型不变。
        let catalog = json!({
            "minimax": { "models": { "MiniMax-M4": { "modalities": { "input": ["text", "image"] } } } },
            "deepseek": { "models": { "deepseek-v4-pro": { "modalities": { "input": ["text"] } } } },
        });
        let list = json!({ "data": [
            { "id": "minimax-m4", "architecture": { "input_modalities": ["text"] } },
            { "id": "deepseek-v4-pro", "architecture": { "input_modalities": ["text"] } },
        ] });
        let od = convert(&list, None, Some(&catalog), "opendesign");
        assert_eq!(od["minimax-m4"]["modalities"]["input"], json!(["text", "image"]));
        assert!(od["deepseek-v4-pro"].get("modalities").is_none());
        // 非 OpenDesign 仍以实时 ["text"] 为准，但空数组/null 须回退到目录。
        let compat = convert(&list, None, Some(&catalog), "openai-compatible");
        assert!(compat["minimax-m4"].get("modalities").is_none());
        for empty in [json!([]), Value::Null] {
            let list = json!({ "data": [{ "id": "minimax-m4", "architecture": { "input_modalities": empty } }] });
            assert_eq!(convert(&list, None, Some(&catalog), "openai-compatible")["minimax-m4"]["modalities"]["input"],
                json!(["text", "image"]));
        }
    }

    #[tokio::test]
    async fn compatible_presets_fill_reasoning_without_changing_protocol() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let catalog = json!({
            "aaa-relay": { "models": { "claude-opus-5-5": {
                "canonical_model_id": "anthropic/claude-opus-5-5", "reasoning": false
            } } },
            "anthropic": { "npm": "@ai-sdk/anthropic", "models": {
                "claude-opus-5-5": { "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["low", "high"] }] }
            } },
            "deepseek": { "models": {
                "deepseek-flash": { "canonical_model_id": "deepseek/deepseek-v4.1-flash", "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["high", "max"] }] }
            } },
            "google": { "npm": "@ai-sdk/google", "models": {
                "gemini-test": { "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["low", "high"] }] }
            } },
        });
        let list = json!({ "data": [
            { "id": "claude-opus-5-5", "supported_endpoints": ["/messages"] },
            { "id": "deepseek/deepseek-v4.1-flash", "supported_endpoints": ["/chat/completions", "/responses"] },
            { "id": "Google/Gemini-Test" },
            { "id": "unknown" },
        ] });
        for preset_id in ["commandcode", "opendesign", "openai-compatible"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let body = list.to_string();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                }
                assert!(request.starts_with(b"GET /models "));
                socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
            let preset = PRESETS.iter().find(|p| p.id == preset_id).unwrap();
            let models = fetch_models(&reqwest::Client::builder().no_proxy().build().unwrap(), preset,
                &url, "", &mut Some(catalog.clone())).await.unwrap();
            server.await.unwrap();
            assert_eq!(models["claude-opus-5-5"]["api"], "anthropic-messages");
            assert_eq!(models["claude-opus-5-5"]["variants"]["high"]["reasoningEffort"], "high");
            assert_eq!(models["deepseek/deepseek-v4.1-flash"]["variants"]["max"]["reasoningEffort"], "max");
            assert!(models["Google/Gemini-Test"].get("api").is_none());
            assert_eq!(models["Google/Gemini-Test"]["reasoning"], true);
            assert_eq!(models["unknown"], json!({}));
            let config = json!({ "model": "p/deepseek/deepseek-v4.1-flash",
                "provider": { "p": { "api": DEFAULT_API, "options": { "baseURL": url }, "models": models } } });
            assert!(super::super::config::default_model(&config).unwrap().starts_with("p/deepseek/deepseek-v4.1-flash/variant/"));
            let selection = "p/deepseek/deepseek-v4.1-flash/variant/max";
            assert!(super::super::config::model_options(&config).iter().any(|o| o["value"] == selection));
            let resolved = super::super::config::resolve_model(&config, Some(selection), &Default::default()).unwrap();
            assert_eq!(resolved.thinking_level.as_deref(), Some("max"));
            assert!(resolved.model.reasoning);
            assert_eq!(resolved.model.api, DEFAULT_API);
        }
    }

    #[test]
    fn eco_efforts_from_catalog_reach_picker_and_completions_payload() {
        let fixture: Value = serde_json::from_str(include_str!("../../../scripts/fixtures/model-effort-eco.json")).unwrap();
        let mut config = json!({"provider": {}});
        for (pid, route) in fixture["routes"].as_object().unwrap() {
            let models = convert(&route["list"], None, Some(&fixture["directory"]), route["preset"].as_str().unwrap());
            config["provider"][pid] = json!({"name": route["name"], "api": DEFAULT_API,
                "options": {"baseURL": "https://example.invalid/v1"}, "models": models});
            let eco = &models["kimi-k3.2-flash-eco"];
            assert_eq!(eco["providerOutputCap"], 8192);
            assert!(eco.get("limit").is_none());
            assert!(eco.get("api").is_none());
            assert!(eco.pointer("/options/thinkingFormat").is_none());
            assert!(eco.get("modalities").is_none());
        }
        let choices = super::super::config::model_options(&config);
        let readback: Vec<_> = choices.iter().map(|row| json!([row["value"],row["name"]])).collect();
        assert_eq!(json!(readback), fixture["pickerChoices"], "same picker contract as the browser test");
        for (pid, route) in fixture["routes"].as_object().unwrap() {
            for id in ["kimi-k3.2-flash", "kimi-k3.2-flash-eco", "writer"] {
                let prefix = format!("{pid}/{id}/variant/");
                let actual: Vec<_> = choices.iter().filter_map(|row| row["value"].as_str()?.strip_prefix(&prefix)).collect();
                let expected = if id == "writer" { vec![] } else { vec!["low", "high"] };
                assert_eq!(actual, expected, "{pid}/{id}");
                for &effort in &actual {
                    let model_ref = format!("{prefix}{effort}");
                    let resolved = super::super::config::resolve_model(&config, Some(&model_ref), &Default::default()).unwrap();
                    let body=super::super::provider::completions_body(&resolved.model, "test", &[], &[], resolved.thinking_level.as_deref(), None);
                    assert_eq!(body["model"], id);
                    assert_eq!(body["reasoning_effort"], effort);
                    assert!(body.get("thinking").is_none());
                    assert_eq!(resolved.model.provider, pid.as_str());
                }
            }
            assert_eq!(config["provider"][pid]["name"], route["name"]);
        }
    }

    #[test]
    fn eco_only_inherits_verified_efforts_and_preserves_exact_overrides() {
        let base=json!({"reasoning":true, "reasoning_options":[{"type":"effort","values":["low","high","max"]}]});
        let directory=json!({"moonshotai":{"models":{"quiet":base, "conflict":base}},
            "deepseek":{"models":{"conflict":base}}, "unrelated-reseller":{"models":{"ghost":base}}});
        let live=json!({"data":[{"id":"quiet-eco","reasoning":false},{"id":"quiet-eco-1214","reasoning_options":[]},
            {"id":"limited-eco","reasoning_options":[{"type":"effort","values":["low"]}]},
            {"id":"limited","reasoning_options":[{"type":"effort","values":["low","high"]}]},
            {"id":"quiet-ecology"},{"id":"quiet-economy"},{"id":"ghost-eco"},{"id":"conflict-eco"},
            {"id":"other/quiet-eco"},{"id":"dated-eco-1214"},
            {"id":"branded-eco","canonical_model_id":"moonshotai/quiet"},
            {"id":"dated-1214","reasoning_options":[{"type":"effort","values":["high"]}]},
            {"id":"deepseek-v4.1-flash","reasoning_options":[{"type":"effort","values":["high"]}]},
            {"id":"deepseek-v4.1-flash-eco","reasoning":false}]});
        for preset in ["opendesign","openai-compatible"] {
            let rows=convert(&live,None,Some(&directory),preset);
            for denied in ["quiet-eco","quiet-eco-1214","quiet-ecology","quiet-economy","ghost-eco",
                "conflict-eco","other/quiet-eco","deepseek-v4.1-flash-eco"] {
                assert!(rows[denied].get("variants").is_none(), "{denied}: {}",rows[denied]);
            }
            assert_eq!(rows["limited-eco"]["variants"],json!({"low":{"reasoningEffort":"low"}}));
            assert_eq!(rows["dated-eco-1214"]["variants"],json!({"high":{"reasoningEffort":"high"}}));
            assert_eq!(rows["branded-eco"]["variants"]["max"]["reasoningEffort"],"max");
            let own=json!({"models":{"quiet-eco":{"name":"Local Name","reasoning":false},
                "limited-eco":{"reasoning":true,"reasoning_options":[{"type":"effort","values":["high"]}]}}});
            let rows=convert(&json!({"data":[{"id":"quiet-eco"},{"id":"limited-eco"}]}),Some(&own),Some(&directory),preset);
            assert_eq!(rows["quiet-eco"]["name"],"Local Name");
            assert!(rows["quiet-eco"].get("variants").is_none());
            assert_eq!(rows["limited-eco"]["variants"],json!({"high":{"reasoningEffort":"high"}}));
        }
    }

    #[test]
    fn eco_never_borrows_reasoning_from_conflicting_lab_or_canonical_identity() {
        let base = |id: &str, owner: &str| json!({"id":id,"owned_by":owner,
            "reasoning_options":[{"type":"effort","values":["ultra"]}]});
        let eco = |id: &str, owner:&str| json!({"id":id,"owned_by":owner});
        let advertised = |e:&str| json!({"reasoning":true,"reasoning_options":[{"type":"effort","values":[e]}]});
        for preset in ["opendesign","openai-compatible"] {
            let live=json!({"data":[eco("shared-eco","moonshotai"),base("shared","openai"),
                eco("same-eco","moonshot"),base("same","moonshotai-cn"),
                eco("gateway-eco","gateway"),base("gateway","openai"),
                eco("catalog-eco","relay"),base("catalog","openai"),
                json!({"id":"alias-eco","canonical_model_id":"moonshotai/real"}),
                json!({"id":"alias","canonical_model_id":"moonshotai/other","reasoning_options":[{"type":"effort","values":["ultra"]}]}),
                json!({"id":"alias-good-eco","canonical_model_id":"moonshotai/real"}),
                json!({"id":"alias-good","canonical_model_id":"kimi/real-2026-12-14","reasoning_options":[{"type":"effort","values":["high"]}]}),
                eco("deepseek-v4.1-flash-eco","deepseek"),base("deepseek-v4.1-flash","openai")]});
            let catalog=json!({"moonshotai":{"models":{"shared":advertised("low"),
                "catalog-eco":{"name":"Eco exact origin"}}}});
            let rows=convert(&live,None,Some(&catalog),preset);
            // Instead of the incompatible live row, use a separately verified original-lab entry.
            assert_eq!(rows["shared-eco"]["variants"],json!({"low":{"reasoningEffort":"low"}}));
            assert_eq!(rows["same-eco"]["variants"]["ultra"]["reasoningEffort"],"ultra");
            assert_eq!(rows["gateway-eco"]["variants"]["ultra"]["reasoningEffort"],"ultra");
            assert_eq!(rows["alias-good-eco"]["variants"]["high"]["reasoningEffort"],"high");
            for id in ["catalog-eco","alias-eco","deepseek-v4.1-flash-eco"] {
                assert!(rows[id].get("variants").is_none(),"{id}:{}",rows[id]);
            }
            let without_catalog=convert(&live,None,None,preset);
            assert!(without_catalog["shared-eco"].get("variants").is_none());
        }
    }

    #[test]
    fn eco_explicit_empty_effort_survives_legacy_and_manual_cache_expansion() {
        for options in [json!([]),json!([{"type":"effort","values":[]}]),json!([{"type":"toggle"}])] {
            let id="deepseek-v4.1-flash-eco";
            let entries=json!({"data":[{"id":id,"reasoning":true,"reasoning_options":options},
                {"id":"deepseek-v4.1-flash","reasoning":true,"reasoning_options":[{"type":"effort","values":["low","high"]}]}]});
            let mut rows=convert(&entries,None,None,"opendesign");
            assert_eq!(rows[id]["options"]["supportsReasoningEffort"],false);
            assert!(rows[id].get("variants").is_none());
            let manual=json!({id:{"name":"Custom Eco"}});
            merge_preset_models(&mut rows,manual.as_object().unwrap());
            align_opendesign_eco(&mut rows);
            assert_eq!(rows[id]["name"],"Custom Eco");
            assert_eq!(rows[id]["options"]["supportsReasoningEffort"],false);
            assert!(rows[id].get("variants").is_none());
        }
    }

    #[test]
    fn explicit_reasoning_metadata_takes_precedence() {
        let meta = json!({ "models": { "m": { "reasoning": true,
            "reasoning_options": [{ "type": "effort", "values": ["low", "high"] }] } } });
        for (fields, expected) in [
            (json!({ "reasoning": false }), json!({})),
            (json!({ "reasoning_options": [] }), json!({ "reasoning": true,
                "options": { "supportsReasoningEffort": false, "supportsThinkingToggle": false } })),
            (json!({ "reasoning_options": [{ "type": "effort", "values": ["max", "", null, 1] }] }),
                json!({ "reasoning": true, "options": { "supportsReasoningEffort": true, "supportsThinkingToggle": false },
                    "variants": { "max": { "reasoningEffort": "max" } } })),
        ] {
            let mut entry = fields;
            entry["id"] = json!("m");
            let models = convert(&json!({ "data": [entry] }), Some(&meta), None, "");
            assert_eq!(models["m"], expected);
        }
        let models = convert(&json!({ "data": [{ "id": "custom", "reasoning_options": [
            { "type": "effort", "values": ["medium"] }
        ] }] }), None, None, "");
        assert_eq!(models["custom"]["variants"]["medium"]["reasoningEffort"], "medium");
        assert_eq!(models["custom"]["reasoning"], true);
        let models = convert(&json!({ "data": [{ "id": "custom", "reasoning_options": [
            { "type": "effort", "values": ["high"] }
        ] }] }), Some(&json!({ "models": { "custom": { "reasoning": false } } })), None, "");
        assert_eq!(models["custom"]["variants"]["high"]["reasoningEffort"], "high");
    }

    #[test]
    fn native_model_constraints_are_scoped_to_the_endpoint() {
        let meta = json!({ "models": {
            "kimi-k2.6": { "reasoning": true, "reasoning_options": [{ "type": "toggle" }] },
            "kimi-k2.7-code": { "reasoning": true, "reasoning_options": [] },
            "kimi-k3": { "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["low", "high", "max"] }] },
            "glm-5.3": { "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["low", "high", "max"] }] },
            "qwen3.5-plus": { "reasoning": true, "reasoning_options": [{ "type": "toggle" }] },
            "MiniMax-M3": { "reasoning": true, "reasoning_options": [{ "type": "toggle" }] },
            "MiniMax-M3.1-Flash-Preview": { "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["low", "medium", "high", "xhigh", "max"] }] },
            "MiniMax-M4": { "reasoning": true, "reasoning_options": [{ "type": "effort", "values": ["low", "medium", "high", "xhigh", "max"] }] }
        }});
        for (preset, id, format, toggle, effort) in [
            ("moonshotai", "kimi-k2.6", "moonshot", true, false),
            ("moonshotai-cn", "kimi-k2.7-code", "moonshot", false, false),
            ("moonshotai", "kimi-k3", "kimi", false, true),
            ("zai-coding-plan", "glm-5.3", "zai", false, true),
            ("alibaba-cn", "qwen3.5-plus", "qwen", true, false),
            ("minimax-cn", "MiniMax-M3", "minimax", true, false),
            ("minimax-cn", "MiniMax-M3.1-Flash-Preview", "minimax", false, true),
            ("minimax-cn", "MiniMax-M4", "minimax", false, true),
        ] {
            let list = json!({ "data": [{ "id": id, "max_output_tokens": 131072 }] });
            let models = convert(&list, Some(&meta), None, preset);
            assert_eq!(models[id]["providerOutputCap"], 131072, "{id}");
            let config = json!({ "provider": { "p": { "api": DEFAULT_API,
                "options": { "baseURL": "https://example.test", "temperature": 0.7, "topP": 0.3 }, "models": models } } });
            let resolved = super::super::config::resolve_model(&config, Some(&format!("p/{id}")), &Default::default()).unwrap();
            assert_eq!(resolved.model.thinking_format.as_deref(), Some(format), "{id}");
            assert_eq!(resolved.model.supports_thinking_toggle, toggle, "{id}");
            assert_eq!(resolved.model.supports_reasoning_effort, effort, "{id}");
            assert_eq!(resolved.model.max_tokens_field, "max_tokens");
            assert!(!resolved.model.extra_options.contains_key("supportsThinkingToggle"));
            if id.starts_with("kimi") { assert_eq!(resolved.model.temperature, None); assert_eq!(resolved.model.top_p, None); }
            let gateway = convert(&list, Some(&meta), None, "openai-compatible");
            assert!(gateway[id].pointer("/options/thinkingFormat").is_none());
        }
    }

    #[test]
    fn live_list_and_openrouter_capabilities_override_the_catalog() {
        let meta = json!({ "models": { "old": { "reasoning": true }, "fresh": { "tool_call": false } } });
        assert!(convert(&json!({"data":[]}), Some(&meta), None, "openrouter").is_empty());
        let models = convert(&json!({ "data": [
            { "id": "fresh", "supported_parameters": ["tools", "reasoning"], "context_length": 1000000,
                "top_provider": { "max_completion_tokens": 64000 }, "architecture": { "input_modalities": ["text", "image"] },
                "reasoning": { "mandatory": true, "supported_efforts": ["none", "low", "high"], "default_effort": "high" } },
            { "id": "embedding", "supported_parameters": [] }
        ] }), Some(&meta), None, "openrouter");
        assert_eq!(models.len(), 1);
        assert_eq!(models["fresh"]["providerOutputCap"], 64000);
        assert_eq!(models["fresh"]["modalities"]["input"], json!(["text", "image"]));
        assert_eq!(models["fresh"]["options"]["thinkingFormat"], "openrouter");
        assert_eq!(models["fresh"]["options"]["supportsThinkingToggle"], false);
        assert_eq!(models["fresh"]["options"]["reasoningEffort"], "high");
        assert!(models["fresh"]["variants"].get("none").is_none());
        assert!(models["fresh"]["variants"].get("high").is_some());
    }

    #[test]
    fn local_claude_1m_models_inherit_reasoning_and_remain_selectable() {
        let catalog = json!({"anthropic":{"models":{
            "claude-haiku-5-5":{"reasoning":true,"reasoning_options":[
                {"type":"effort","values":["low","medium","high","xhigh","max"]}
            ]},
            "claude-sonnet-4-6":{"reasoning":true,"reasoning_options":[
                {"type":"effort","values":["low","medium","high","max"]},{"type":"budget_tokens","min":1024}
            ]},
            "claude-haiku-4-5":{"reasoning":true,"reasoning_options":[{"type":"budget_tokens","min":1024}]}
        }}});
        for base in ["claude-haiku-5-5", "claude-sonnet-4-6", "claude-haiku-4-5"] {
            for suffix in ["[1m]", "-1m"] {
                let id = format!("{base}{suffix}");
                // 复现本地配置独有的 1M ID：/models 只返回原模型，变体由本地配置追加。
                let provider = json!({"api":"anthropic-messages","options":{"baseURL":"https://proxy.example"},
                    "models":{id.clone():{}}});
                let imported = convert_local(provider.clone(), &id, &json!({"data":[{"id":base}]}), Some(&catalog)).unwrap();
                let models = &imported["provider"]["models"];
                for field in ["reasoning", "variants", "options"] {
                    assert_eq!(models[&id][field], models[base][field], "{id}: {field}");
                }
                assert!(models[&id].pointer("/limit/context").is_none(), "{id}: no inferred context");
                let config = json!({"provider":{"local":imported["provider"]}});
                let choices = super::super::config::model_options(&config);
                if base == "claude-haiku-4-5" {
                    assert!(models[&id].get("variants").is_none(), "无档位的原模型不能凭空补档位");
                    assert!(choices.iter().any(|o| o["value"] == format!("local/{id}")));
                    continue;
                }
                assert!(choices.iter().any(|o| o["value"] == format!("local/{id}/variant/high")));
                assert_eq!(models[&id]["options"]["thinkingFormat"], "anthropic");
                let default = if base == "claude-haiku-5-5" { "medium" } else { "high" };
                assert_eq!(imported["model"], format!("{id}/variant/{default}"));
                // 普通 provider 走相同继承路径；显式 API 能力优先于原模型。
                let mut entry = json!({"id":id,"supported_endpoints":["/messages"],"context_length":1_000_000});
                let direct = convert(&json!({"data":[entry]}), None, Some(&catalog), "commandcode");
                assert_eq!(direct[&id]["variants"], models[&id]["variants"]);
                assert_eq!(direct[&id]["options"], models[&id]["options"]);
                assert_eq!(direct[&id]["providerContextCap"], 1_000_000);
                entry["reasoning_options"] = json!([{"type":"effort","values":["max"]}]);
                let explicit = convert_local(provider, &id, &json!({"data":[entry]}), Some(&catalog)).unwrap();
                let model = &explicit["provider"]["models"][&id];
                assert_eq!(model["variants"], json!({"max":{"reasoningEffort":"max"}}));
                assert!(model["options"].get("reasoningEffort").is_none(), "不能下发显式能力以外的默认档位");
            }
        }
        let exact = json!({"anthropic":{"models":{
            "claude-haiku-5-5":{"reasoning":true}, "claude-haiku-5-5[1m]":{"reasoning":false}
        }}});
        assert_eq!(reasoning_catalog_model(Some(&exact), "claude-haiku-5-5[1m]").unwrap()["reasoning"], false);
    }

    #[test]
    fn protocols_and_claude_thinking_follow_model_capabilities() {
        let catalog = json!({ "anthropic": { "models": {
            "claude-opus-5-5": { "reasoning": true, "reasoning_options": [{"type":"effort","values":["low","medium","high","xhigh","max"]}] },
            "claude-opus-4-5": { "reasoning": true, "reasoning_options": [{"type":"effort","values":["low","medium","high"]},{"type":"budget_tokens","min":1024}] }
        } } });
        let models = convert(&json!({"data":[
            {"id":"gpt-6-astra","supported_endpoints":["/chat/completions","/responses"]},
            {"id":"gpt-6.1-sol","supported_endpoints":["/chat/completions"]},
            {"id":"claude-opus-5-5","supported_endpoints":["/messages"]},
            {"id":"claude-opus-4-5","supported_endpoints":["/messages"]}
        ]}), None, Some(&catalog), "commandcode");
        let fast = convert(&json!({"data":[{"id":"claude-opus-5-5-fast","supported_endpoints":["/messages"]}]}), None, Some(&catalog), "commandcode");
        assert_eq!(fast["claude-opus-5-5-fast"]["variants"]["high"]["reasoningEffort"], "high");
        let flash = convert(&json!({"data":[
            {"id":"deepseek/deepseek-v4-flash","context_length":1_000_000,"architecture":{"input_modalities":["text","image"]},"top_provider":{"max_completion_tokens":393216}},
            {"id":"deepseek/deepseek-v4-flash-fast","context_length":1_000_000}
        ]}), None, None, "commandcode");
        assert_eq!(flash["deepseek/deepseek-v4-flash-fast"]["modalities"], flash["deepseek/deepseek-v4-flash"]["modalities"]);
        assert!(flash["deepseek/deepseek-v4-flash-fast"].pointer("/limit/output").is_none());
        assert_eq!(models["gpt-6-astra"]["api"], "openai-responses");
        assert!(!models.contains_key("gpt-6.1-sol"));
        assert_eq!(models["claude-opus-5-5"]["options"]["thinkingFormat"], "anthropic");
        assert_eq!(models["claude-opus-5-5"]["options"]["reasoningEffort"], "medium");
        assert_eq!(models["claude-opus-5-5"]["options"]["supportsThinkingToggle"], false);
        assert!(models["claude-opus-4-5"].pointer("/options/thinkingFormat").is_none());
        let imported = convert_local(json!({"api":"anthropic-messages","options":{"baseURL":"https://proxy.example"},
            "models":{"claude-opus-5-5":{"options":{"thinkingFormat":"custom"}}}}), "claude-opus-5-5", &Value::Null, Some(&catalog)).unwrap();
        assert_eq!(imported["provider"]["models"]["claude-opus-5-5"]["options"]["thinkingFormat"], "custom");
        assert_eq!(imported["model"], "claude-opus-5-5/variant/medium");
    }

    #[test]
    fn builtin_default_models_fill_models_dev_aligned_efforts_when_catalog_misses() {
        let list = json!({ "data": [
            { "id": "gpt-5.3-codex-spark" },
            { "id": "gpt-5.5" },
            { "id": "gpt-5.6-sol" },
            { "id": "gpt-6-astra" },
            { "id": "gpt-6.1-sol" },
            { "id": "gpt-6.1-terra" },
            { "id": "gpt-6.2-sol" },
            { "id": "grok-4.7" },
            { "id": "gpt-live-1" },
            { "id": "gpt-image-2" }
        ] });
        let models = convert(&list, None, None, "openai-compatible");
        for (id, expected) in [
            ("gpt-5.3-codex-spark", &["low", "medium", "high", "xhigh"][..]),
            ("gpt-5.5", &["none", "low", "medium", "high", "xhigh"][..]),
            ("gpt-5.6-sol", &["none", "low", "medium", "high", "xhigh", "max"][..]),
            ("gpt-6-astra", &["low", "medium", "high", "xhigh", "max"][..]),
            ("gpt-6.1-sol", &["low", "medium", "high", "xhigh", "max"][..]),
            ("gpt-6.1-terra", &["none", "low", "medium", "high", "xhigh", "max"][..]),
            ("gpt-6.2-sol", &["low", "medium", "high", "xhigh", "max"][..]),
            ("grok-4.7", &["low", "medium", "high", "xhigh"][..]),
        ] {
            assert_eq!(models[id]["reasoning"], true, "{id}");
            let vars = models[id]["variants"].as_object().expect(id);
            assert_eq!(vars.len(), expected.len(), "{id}: {vars:?}");
            for &effort in expected {
                assert_eq!(vars[effort]["reasoningEffort"], effort, "{id}: {effort}");
            }
        }
        assert_eq!(models["gpt-live-1"]["reasoning"], false);
        assert!(models["gpt-live-1"].get("variants").is_none());
        assert_eq!(models["gpt-image-2"]["reasoning"], false);
        assert!(models["gpt-image-2"].get("variants").is_none());

        // Explicit gateway reasoning=false or empty reasoning_options=[] must not be overridden by builtin fallback.
        let denied = convert(&json!({ "data": [
            { "id": "gpt-5.5", "reasoning": false },
            { "id": "grok-4.7", "reasoning": true, "reasoning_options": [] }
        ] }), None, None, "openai-compatible");
        assert!(denied["gpt-5.5"].get("variants").is_none());
        assert!(denied["grok-4.7"].get("variants").is_none());
    }

    #[test]
    fn catalog_model_prefers_first_party_skus_without_canonical_and_scopes_vendor_prefixes() {
        let catalog = json!({
            "aaa-reseller": { "models": {
                "gpt-5.2": {
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["none", "minimal", "low", "medium", "high"] }]
                },
                "claude-opus-4-6": {
                    "canonical_model_id": "anthropic/claude-opus-4-6",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["none", "low", "medium", "high", "max"] }]
                }
            } },
            "baseten": { "models": {
                "deepseek-ai/DeepSeek-V4.1-Flash": {
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["none", "high", "max"] }]
                }
            } },
            "openai": { "models": {
                "gpt-5.2": {
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["none", "low", "medium", "high", "xhigh"] }]
                }
            } },
            "anthropic": { "models": {
                "claude-opus-4-6": {
                    "reasoning": true,
                    "reasoning_options": [
                        { "type": "toggle" },
                        { "type": "effort", "values": ["low", "medium", "high", "max"] },
                        { "type": "budget_tokens", "min": 1024 }
                    ]
                }
            } },
            "deepseek": { "models": {
                "deepseek-flash": {
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "reasoning": true,
                    "reasoning_options": [
                        { "type": "toggle" },
                        { "type": "effort", "values": ["low", "high", "max"] }
                    ]
                }
            } },
            "zhipuai": { "models": {
                "glm-5.3": {
                    "canonical_model_id": "zhipuai/glm-5.3",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["low", "high", "max"] }]
                }
            } }
        });

        assert_eq!(
            catalog_model(Some(&catalog), "gpt-5.2").unwrap()["reasoning_options"][0]["values"],
            json!(["none", "low", "medium", "high", "xhigh"])
        );
        let opus_efforts = catalog_model(Some(&catalog), "claude-opus-4-6").unwrap()["reasoning_options"]
            .as_array().unwrap().iter().find(|c| c["type"] == "effort").unwrap();
        assert_eq!(opus_efforts["values"], json!(["low", "medium", "high", "max"]));
        let ds_efforts = catalog_model(Some(&catalog), "deepseek-ai/DeepSeek-V4.1-Flash").unwrap()["reasoning_options"]
            .as_array().unwrap().iter().find(|c| c["type"] == "effort").unwrap();
        assert_eq!(ds_efforts["values"], json!(["low", "high", "max"]));
        assert_eq!(
            catalog_model(Some(&catalog), "THUDM/GLM-5.3").unwrap()["reasoning_options"][0]["values"],
            json!(["low", "high", "max"])
        );
        assert!(catalog_model(Some(&catalog), "openai/glm-5.3").is_none());
        assert!(catalog_model(Some(&catalog), "unknown-vendor/glm-5.3").is_none());
    }

    #[test]
    fn catalog_model_disambiguates_deprecated_canonical_aliases_and_keeps_exact_id_names() {
        let ds_opts = json!([
            { "type": "toggle" },
            { "type": "effort", "values": ["low", "high", "max"] }
        ]);
        // BTreeMap 按键名字典序遍历：专门放入早于 `deepseek-flash` 的 `deepseek-0-vision-exp`
        // 与晚于它的 `deepseek-v4-flash-vision-exp` / `deepseek-v4-flash`，确保不依赖字典序。
        let catalog = json!({
            "amd": { "models": {
                "DeepSeek-V4.1-Flash": {
                    "name": "DeepSeek V4.1 Flash (AMD Stale)",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1017",
                    "modalities": { "input": ["text", "image"] },
                    "reasoning": true,
                    "reasoning_options": [{
                        "type": "effort",
                        "values": ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
                    }]
                }
            } },
            "tencent-tokenhub": { "models": {
                "deepseek-v4.1-flash-1214": {
                    "name": "DeepSeek V4.1 Flash 1214",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "modalities": { "input": ["text", "image"] },
                    "reasoning": true,
                    "reasoning_options": [{
                        "type": "effort",
                        "values": ["none", "low", "medium", "high", "max"]
                    }]
                }
            } },
            "channel-rolling": { "models": {
                "deepseek-v4.1-flash": {
                    "name": "DeepSeek V4.1 Flash",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "modalities": { "input": ["text", "image"] },
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["none", "low", "high"] }]
                },
                "nameless-1214": {
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "reasoning": true
                }
            } },
            "deepseek": { "models": {
                "deepseek-0-vision-exp": {
                    "name": "DeepSeek V4 Flash Vision Exp (Early Key)",
                    "status": "deprecated",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "modalities": { "input": ["text", "image"] },
                    "interleaved": { "field": "reasoning_content" },
                    "reasoning": true,
                    "reasoning_options": ds_opts
                },
                "deepseek-flash": {
                    "name": "DeepSeek V4.1 Flash 1214",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "modalities": { "input": ["text", "image"] },
                    "interleaved": { "field": "reasoning_content" },
                    "reasoning": true,
                    "reasoning_options": ds_opts
                },
                "deepseek-v4-flash-vision-exp": {
                    "name": "DeepSeek V4 Flash Vision Exp",
                    "status": "deprecated",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "modalities": { "input": ["text", "image"] },
                    "interleaved": { "field": "reasoning_content" },
                    "reasoning": true,
                    "reasoning_options": ds_opts
                },
                "deepseek-v4-flash": {
                    "name": "DeepSeek V4 Flash",
                    "status": "deprecated",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "modalities": { "input": ["text", "image"] },
                    "interleaved": { "field": "reasoning_content" },
                    "reasoning": true,
                    "reasoning_options": ds_opts
                }
            } }
        });

        let list = json!({
            "data": [
                { "id": "deepseek-v4.1-flash" },
                { "id": "deepseek-v4.1-flash-1214" },
                { "id": "deepseek-v4.1-flash-eco" },
                { "id": "deepseek-v4-flash-vision-exp" },
                { "id": "deepseek-v4-flash" },
                { "id": "nameless-1214" }
            ]
        });
        let mut converted = convert(&list, None, Some(&catalog), "opendesign");
        align_opendesign_eco(&mut converted);

        // 1. 快照 ID 保留精确渠道名，并拿到唯一未废弃原厂能力（low/high/max + reasoning_content）。
        assert_eq!(converted["deepseek-v4.1-flash-1214"]["name"], "DeepSeek V4.1 Flash 1214");
        let v1214: Vec<&str> = converted["deepseek-v4.1-flash-1214"]["variants"]
            .as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(v1214, vec!["high", "low", "max"]);
        assert_eq!(
            converted["deepseek-v4.1-flash-1214"]["options"]["requiresReasoningContentOnAssistantMessages"],
            true
        );
        assert_eq!(converted["deepseek-v4.1-flash-1214"]["modalities"]["input"], json!(["text", "image"]));

        // 2. 滚动版淘汰 AMD 旧 1017 七档映射，保留渠道自身名称 `DeepSeek V4.1 Flash` + 正确原厂能力。
        assert_eq!(converted["deepseek-v4.1-flash"]["name"], "DeepSeek V4.1 Flash");
        let v_roll: Vec<&str> = converted["deepseek-v4.1-flash"]["variants"]
            .as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(v_roll, vec!["high", "low", "max"]);
        assert_eq!(
            converted["deepseek-v4.1-flash"]["options"]["requiresReasoningContentOnAssistantMessages"],
            true
        );

        // 3. OpenDesign Eco 对齐能力并保留 Eco 名称。
        assert_eq!(converted["deepseek-v4.1-flash-eco"]["name"], "DeepSeek V4.1 Flash Eco");
        assert_eq!(converted["deepseek-v4.1-flash-eco"]["variants"], converted["deepseek-v4.1-flash"]["variants"]);
        assert_eq!(
            converted["deepseek-v4.1-flash-eco"]["options"]["requiresReasoningContentOnAssistantMessages"],
            true
        );

        // 4. 显式查询废弃别名时保留各自精确名称。
        assert_eq!(converted["deepseek-v4-flash-vision-exp"]["name"], "DeepSeek V4 Flash Vision Exp");
        assert_eq!(converted["deepseek-v4-flash"]["name"], "DeepSeek V4 Flash");

        // 5. 精确渠道无名称时回退唯一消歧后的原厂名称。
        assert_eq!(converted["nameless-1214"]["name"], "DeepSeek V4.1 Flash 1214");

        // 6. 完整 canonical ID 查询同样走消歧，不被字典序更靠前的废弃条目抢占。
        let (_, canon_name) = catalog_model_with_name(Some(&catalog), "deepseek/deepseek-v4.1-flash-1214").unwrap();
        assert_eq!(canon_name, Some("DeepSeek V4.1 Flash 1214"));

        // 7. 网关显式返回名称（含 name 为空白时回退有效 display_name）不被目录名称覆盖。
        let explicit = convert(
            &json!({
                "data": [
                    { "id": "deepseek-v4.1-flash-1214", "name": "Gateway Custom Label" },
                    { "id": "deepseek-v4.1-flash", "name": "   ", "display_name": "Gateway Display Fallback" }
                ]
            }),
            None,
            Some(&catalog),
            "opendesign",
        );
        assert_eq!(explicit["deepseek-v4.1-flash-1214"]["name"], "Gateway Custom Label");
        assert_eq!(explicit["deepseek-v4.1-flash"]["name"], "Gateway Display Fallback");

        // 8. 多原厂 provider 别名（如 zhipuai + zai）跨别名汇总消歧：主别名仅废弃关联时采用次别名唯一有效关联，不同有效键并列仍判定歧义。
        let multi_alias = json!({
            "zhipuai": { "models": {
                "glm-old-alias": {
                    "name": "GLM Old Deprecated",
                    "status": "deprecated",
                    "canonical_model_id": "zhipuai/glm-5.3-1201",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["low"] }]
                }
            } },
            "zai": { "models": {
                "glm-current": {
                    "name": "GLM-5.3",
                    "canonical_model_id": "zhipuai/glm-5.3-1201",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["low", "high", "max"] }]
                }
            } },
            "reseller": { "models": {
                "glm-5.3-1201": {
                    "name": "GLM-5.3 1201",
                    "canonical_model_id": "zhipuai/glm-5.3-1201",
                    "reasoning": true
                }
            } }
        });
        let (multi_model, multi_name) = catalog_model_with_name(Some(&multi_alias), "glm-5.3-1201").unwrap();
        assert_eq!(multi_name, Some("GLM-5.3 1201"));
        assert_eq!(multi_model["reasoning_options"][0]["values"], json!(["low", "high", "max"]));
        assert_eq!(
            catalog_model_with_name(Some(&multi_alias), "zhipuai/glm-5.3-1201").unwrap().1,
            Some("GLM-5.3")
        );

        let multi_conflict = json!({
            "zhipuai": { "models": {
                "glm-a": {
                    "name": "GLM A",
                    "canonical_model_id": "zhipuai/glm-5.3-1201",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["low"] }]
                }
            } },
            "zai": { "models": {
                "glm-b": {
                    "name": "GLM B",
                    "canonical_model_id": "zhipuai/glm-5.3-1201",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["max"] }]
                }
            } }
        });
        assert!(catalog_model_with_name(Some(&multi_conflict), "zhipuai/glm-5.3-1201").is_none());

        // 8. 多个未废弃原厂候选并列歧义时不盲取第一条，保留精确渠道记录。
        let ambiguous = json!({
            "deepseek": { "models": {
                "alias-a": {
                    "name": "Ambiguous Alias A",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["low"] }]
                },
                "alias-b": {
                    "name": "Ambiguous Alias B",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["max"] }]
                }
            } },
            "reseller": { "models": {
                "deepseek-v4.1-flash-1214": {
                    "name": "Reseller Exact 1214",
                    "canonical_model_id": "deepseek/deepseek-v4.1-flash-1214",
                    "reasoning": true,
                    "reasoning_options": [{ "type": "effort", "values": ["low", "high"] }]
                }
            } }
        });
        let (kept_model, kept_name) = catalog_model_with_name(Some(&ambiguous), "deepseek-v4.1-flash-1214").unwrap();
        assert_eq!(kept_name, Some("Reseller Exact 1214"));
        assert_eq!(kept_model["reasoning_options"][0]["values"], json!(["low", "high"]));
        assert!(catalog_model_with_name(Some(&ambiguous), "deepseek/deepseek-v4.1-flash-1214").is_none());
    }

    #[test]
    fn expand_preserves_cached_models_dev_variants_on_explicit_and_manual_models_and_orders_efforts() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("alkaid")).unwrap();
        let cache = json!({
            "compat": { "models": {
                "gpt-5.4": {
                    "name": "GPT-5.4",
                    "reasoning": true,
                    "options": { "supportsReasoningEffort": true, "supportsThinkingToggle": true },
                    "variants": {
                        "none": { "reasoningEffort": "none" },
                        "low": { "reasoningEffort": "low" },
                        "medium": { "reasoningEffort": "medium" },
                        "high": { "reasoningEffort": "high" },
                        "xhigh": { "reasoningEffort": "xhigh" }
                    }
                }
            } },
            "manual": { "models": {
                "openai/gpt-5.4": {
                    "reasoning": true,
                    "options": { "supportsReasoningEffort": true, "supportsThinkingToggle": true },
                    "variants": {
                        "none": { "reasoningEffort": "none" },
                        "low": { "reasoningEffort": "low" },
                        "medium": { "reasoningEffort": "medium" },
                        "high": { "reasoningEffort": "high" },
                        "xhigh": { "reasoningEffort": "xhigh" }
                    }
                }
            } }
        });
        std::fs::write(cache_path(root.path()), cache.to_string()).unwrap();

        let mut config = json!({
            "model": "compat/gpt-5.4",
            "provider": {
                "compat": {
                    "preset": "openai-compatible",
                    "options": { "baseURL": "https://relay.example/v1", "apiKey": "k" },
                    "models": {
                        "gpt-5.4": { "name": "My Default GPT-5.4", "limit": { "context": 128000 } }
                    }
                },
                "manual": {
                    "api": "openai-responses",
                    "options": { "baseURL": "https://manual.example/v1", "apiKey": "k" },
                    "models": {
                        "openai": { "gpt-5.4": { "name": "Nested GPT-5.4" } },
                        "gpt-6.2-sol": { "name": "Builtin Default" }
                    }
                }
            }
        });

        bind_fixture(root.path(), &config);
        expand(&mut config, root.path());
        assert_eq!(config["provider"]["compat"]["models"]["gpt-5.4"]["name"], "My Default GPT-5.4");
        assert_eq!(config["provider"]["compat"]["models"]["gpt-5.4"]["limit"]["context"], 128000);
        assert_eq!(
            config["provider"]["compat"]["models"]["gpt-5.4"]["variants"]["xhigh"]["reasoningEffort"],
            "xhigh"
        );
        assert_eq!(
            config["provider"]["manual"]["models"]["openai"]["gpt-5.4"]["variants"]["xhigh"]["reasoningEffort"],
            "xhigh"
        );
        assert_eq!(
            config["provider"]["manual"]["models"]["gpt-6.2-sol"]["variants"]["max"]["reasoningEffort"],
            "max"
        );

        // Verify canonical low-to-high ordering in model_options and non-none default_model fallback.
        let options = super::super::config::model_options(&config);
        let compat_values: Vec<&str> = options
            .iter()
            .filter_map(|o| o["value"].as_str())
            .filter(|v| v.starts_with("compat/gpt-5.4/variant/"))
            .collect();
        assert_eq!(
            compat_values,
            vec![
                "compat/gpt-5.4/variant/none",
                "compat/gpt-5.4/variant/low",
                "compat/gpt-5.4/variant/medium",
                "compat/gpt-5.4/variant/high",
                "compat/gpt-5.4/variant/xhigh",
            ]
        );
        assert_eq!(super::super::config::default_model(&config).unwrap(), "compat/gpt-5.4/variant/low");
    }

    #[test]
    fn expand_and_model_options_deduplicate_same_provider_snapshots_and_nested_overrides_preserving_custom_fields() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("alkaid")).unwrap();
        let ds_variants = json!({
            "low": { "reasoningEffort": "low" },
            "high": { "reasoningEffort": "high" },
            "max": { "reasoningEffort": "max" }
        });
        let cache = json!({
            "梦嘉": { "models": {
                "deepseek-v4.1-flash": {
                    "name": "DeepSeek V4.1 Flash 1214",
                    "reasoning": true,
                    "modalities": { "input": ["text", "image"] },
                    "limit": { "context": 1_048_000, "output": 128_000 },
                    "options": { "supportsReasoningEffort": true, "supportsThinkingToggle": true },
                    "variants": ds_variants
                },
                "deepseek-v4.1-flash-1214": {
                    "name": "DeepSeek V4.1 Flash 1214",
                    "reasoning": true,
                    "modalities": { "input": ["text", "image"] },
                    "limit": { "context": 1_048_000, "output": 32_000 },
                    "options": { "supportsReasoningEffort": true, "supportsThinkingToggle": true },
                    "variants": ds_variants
                },
                "deepseek-v4.1-flash-eco": { "limit": { "context": 1_048_000, "output": 128_000 } },
                "deepseek-v4.1-flash-eco-1214": { "limit": { "context": 1_048_000, "output": 32_000 } },
                "deepseek/deepseek-r1": {
                    "name": "DeepSeek-R1",
                    "reasoning": true,
                    "variants": { "high": { "reasoningEffort": "high" } }
                },
                "deepseek/deepseek-r1-0528": {
                    "name": "DeepSeek-R1-0528",
                    "reasoning": true,
                    "variants": { "high": { "reasoningEffort": "high" } }
                },
                "openai/gpt-5.4": {
                    "name": "GPT-5.4",
                    "reasoning": true,
                    "modalities": { "input": ["text", "image"] },
                    "limit": { "context": 272_000, "output": 128_000 },
                    "options": { "supportsReasoningEffort": true },
                    "variants": { "low": { "reasoningEffort": "low" }, "high": { "reasoningEffort": "high" } }
                }
            } },
            "opendesign": { "models": {
                "deepseek-v4.1-flash": {
                    "name": "DeepSeek V4.1 Flash 1214",
                    "reasoning": true,
                    "modalities": { "input": ["text", "image"] },
                    "variants": ds_variants
                },
                "deepseek-v4.1-flash-1214": {
                    "name": "DeepSeek V4.1 Flash 1214",
                    "reasoning": true,
                    "modalities": { "input": ["text", "image"] },
                    "variants": ds_variants
                }
            } }
        });
        std::fs::write(cache_path(root.path()), cache.to_string()).unwrap();

        let mut config = json!({
            "provider": {
                "梦嘉": {
                    "name": "梦嘉",
                    "preset": "opendesign",
                    "options": { "baseURL": "https://relay.example/v1", "apiKey": "k" },
                    "models": {
                        "OpenAI": {
                            "GPT-5.4": { "name": "我的 GPT-5.4" }
                        }
                    }
                },
                "opendesign": {
                    "preset": "opendesign",
                    "options": { "apiKey": "k2" }
                }
            }
        });

        bind_fixture(root.path(), &config);
        expand(&mut config, root.path());
        let options = super::super::config::model_options(&config);

        // 1. 同一 provider (梦嘉) 下 deepseek-v4.1-flash 与 deepseek-v4.1-flash-1214 只出一组 5 档位
        let mj_flash: Vec<&str> = options
            .iter()
            .filter_map(|o| o["name"].as_str())
            .filter(|n| n.starts_with("梦嘉 / DeepSeek V4.1 Flash 1214 · "))
            .collect();
        assert_eq!(
            mj_flash,
            vec![
                "梦嘉 / DeepSeek V4.1 Flash 1214 · Low",
                "梦嘉 / DeepSeek V4.1 Flash 1214 · High",
                "梦嘉 / DeepSeek V4.1 Flash 1214 · Max",
                "梦嘉 / DeepSeek V4.1 Flash 1214 · Epic",
                "梦嘉 / DeepSeek V4.1 Flash 1214 · Legend",
            ]
        );

        // 2. Eco 与 Eco-1214 对齐后也只出一组，不残留裸 deepseek-v4.1-flash-eco-1214
        let mj_eco: Vec<&str> = options
            .iter()
            .filter_map(|o| o["name"].as_str())
            .filter(|n| n.starts_with("梦嘉 / DeepSeek V4.1 Flash Eco · ") || n.contains("eco-1214"))
            .collect();
        assert_eq!(mj_eco.len(), 5);
        assert!(mj_eco.iter().all(|n| n.starts_with("梦嘉 / DeepSeek V4.1 Flash Eco · ")));

        // 3. 不同 provider (OpenDesign) 的同名模型完整保留；同 provider 真正不同的模型 (R1 vs R1-0528) 完整保留
        assert_eq!(
            options.iter().filter(|o| o["name"].as_str().is_some_and(|n| n.starts_with("OpenDesign / DeepSeek V4.1 Flash 1214 · "))).count(),
            5
        );
        assert!(options.iter().any(|o| o["name"] == "梦嘉 / DeepSeek-R1 · High"));
        assert!(options.iter().any(|o| o["name"] == "梦嘉 / DeepSeek-R1-0528 · High"));

        // 4. 嵌套 + 大小写不同的手写模型合并到单一条目，保留手写显示名与缓存的视觉模态/强度
        let mj_gpt: Vec<&Value> = options
            .iter()
            .filter(|o| o["name"].as_str().is_some_and(|n| n.contains("GPT-5.4")))
            .collect();
        assert_eq!(mj_gpt.len(), 2);
        assert_eq!(mj_gpt[0]["name"], "梦嘉 / 我的 GPT-5.4 · Low");
        assert_eq!(mj_gpt[0]["_meta"]["codex.ai/supportsImages"], true);
        assert_eq!(mj_gpt[0]["_meta"]["contextWindow"], 200_000, "a differently cased manually configured ID has no verified directory capacity");
        let original=super::super::config::resolve_model(&config,Some("梦嘉/openai/gpt-5.4"),&Default::default()).unwrap();
        assert_eq!(original.model.context_window,272_000,"the exact original route remains available");
        let alias=super::super::config::resolve_model(&config,Some("梦嘉/OpenAI/GPT-5.4"),&Default::default()).unwrap();
        assert_eq!(alias.model.context_window,200_000);

        // 5. 历史会话已保存带日期快照的 ID 时，resolve_model 仍可正常解析
        let resolved_dated = super::super::config::resolve_model(
            &config,
            Some("梦嘉/deepseek-v4.1-flash-1214/variant/high"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(resolved_dated.model.id, "deepseek-v4.1-flash-1214");
        assert_eq!(resolved_dated.thinking_level.as_deref(), Some("high"));
    }
}

#[cfg(test)]
mod directory_scope_regressions {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn read_request(sock:&mut tokio::net::TcpStream) {
        let mut data=Vec::new();
        while !data.windows(4).any(|v| v==b"\r\n\r\n") {
            let mut chunk=[0;1024];let n=sock.read(&mut chunk).await.unwrap();
            assert!(n>0);data.extend_from_slice(&chunk[..n]);
        }
        assert!(String::from_utf8_lossy(&data).starts_with("GET /v1/models "));
    }
    async fn reply(sock:&mut tokio::net::TcpStream,body:Value) {
        let body=body.to_string();
        sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    }
    async fn endpoint(records:Vec<Value>)->(String,tokio::task::JoinHandle<()>) {
        let l=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url=format!("http://{}/v1",l.local_addr().unwrap());
        let t=tokio::spawn(async move {
            for record in records {let(mut sock,_)=l.accept().await.unwrap();read_request(&mut sock).await;reply(&mut sock,record).await;}
        });(url,t)
    }
    fn config(root:&Path,provider:&Value) {
        let f=root.join("alkaid/config.jsonc");std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f,json!({"provider":{"gw":provider}}).to_string()).unwrap();
    }
    fn actual_output(root:&Path,model:&str)->u64 {
        let mut cfg=saved_config(root).unwrap();expand(&mut cfg,root);
        super::super::config::resolve_model(&cfg,Some(&format!("gw/{model}")),&Default::default()).unwrap().model.max_output_tokens
    }
    fn http()->reqwest::Client {reqwest::Client::builder().no_proxy().build().unwrap()}
    #[tokio::test]
    async fn exact_custom_endpoint_and_native_catalog_fallback() {
        for preset in ["commandcode","opencode"] {
            let(url,t)=endpoint(vec![json!({"data":[{"id":"sku"}]}),json!({"data":[{"id":"sku"}]})]).await;
            let r=tempfile::tempdir().unwrap();
            let provider=json!({"preset":preset,"options":{"baseURL":url,"apiKey":"fixture"},"models":{"sku":{}}});
            config(r.path(),&provider);
            let catalog=json!({preset:{"api":"https://other.example/v1","models":{"sku":{"limit":{"context":500000,"output":90000}}}},
                "actual":{"api":format!("{url}/"),"models":{"sku":{"limit":{"context":200000,"output":64000}}}}});
            let(_,rows)=fetch_for_settings_with_catalog(&http(),r.path(),"gw",&provider,Some(catalog.clone())).await.unwrap();
            assert_eq!(rows["sku"]["limit"],json!({"context":200000,"output":64000}));
            assert_eq!(actual_output(r.path(),"sku"),64000);
            // No recognized URL: preset's channel quota must not leak in even with its catalog present;
            // only separately identified original catalog specifications may fill the missing field.
            let unknown=directory_entries(Some(catalog),Some(json!({"lab/sku":{"id":"lab/sku","limit":{"output":12345}}}))).unwrap();
            let mut unknown=unknown;unknown["actual"]["api"]=json!("https://elsewhere.example/v1");
            let (_,rows)=fetch_for_settings_with_catalog(&http(),r.path(),"gw",&provider,Some(unknown)).await.unwrap();
            assert_eq!(rows["sku"]["limit"]["output"],12345);t.await.unwrap();
        }
    }
    #[tokio::test]
    async fn cold_saved_constraints_only_same_connection_and_latest_explicit_wins() {
        let(url,t)=endpoint(vec![json!({"data":[{"id":"sku"}]}),json!({"data":[{"id":"sku","max_output_tokens":40000}]}),json!({"data":[{"id":"sku"}]}),json!({"data":[{"id":"sku"}]})]).await;
        let r=tempfile::tempdir().unwrap();
        let provider=json!({"preset":"openai-compatible","options":{"baseURL":url,"apiKey":"fixture-A"},
            "models":{"sku":{"providerOutputCap":32000,"providerContextCap":1048000,"fieldSources":{"output":"manual"},"limit":{"output":384000}}}});
        config(r.path(),&provider);
        let catalog=json!({"actual":{"api":url,"models":{"sku":{"limit":{"context":1000000,"output":384000}}}}});
        assert!(!cache_path(r.path()).exists());
        let(_,rows)=fetch_for_settings_with_catalog(&http(),r.path(),"gw",&provider,Some(catalog.clone())).await.unwrap();
        assert_eq!(rows["sku"]["providerOutputCap"],32000);
        assert_eq!(actual_output(r.path(),"sku"),32000);
        let(_,rows)=fetch_for_settings_with_catalog(&http(),r.path(),"gw",&provider,Some(catalog.clone())).await.unwrap();
        assert_eq!(rows["sku"]["providerOutputCap"],40000);
        let(_,rows)=fetch_for_settings_with_catalog(&http(),r.path(),"gw",&provider,Some(catalog.clone())).await.unwrap();
        assert_eq!(rows["sku"]["providerOutputCap"],40000);assert_eq!(actual_output(r.path(),"sku"),40000);
        let mut changed=provider.clone();changed["options"]["apiKey"]=json!("fixture-B");
        let mut next=json!({"provider":{"gw":changed}});
        preserve_saved_caps_on_save(r.path(),&mut next).unwrap();
        assert!(next["provider"]["gw"]["models"]["sku"].get("providerOutputCap").is_none());
        assert_eq!(next["provider"]["gw"]["models"]["sku"]["limit"]["output"],384000);
        config(r.path(),&next["provider"]["gw"]);
        let (_,rows)=fetch_for_settings_with_catalog(&http(),r.path(),"gw",&next["provider"]["gw"],Some(catalog)).await.unwrap();
        assert!(rows["sku"].get("providerOutputCap").is_none());
        assert_eq!(actual_output(r.path(),"sku"),384000);t.await.unwrap();
    }
    #[tokio::test]
    async fn omitted_inflight_constraint_reads_latest_persisted_value_at_commit() {
        use tokio::sync::oneshot;
        let l=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url=format!("http://{}/v1",l.local_addr().unwrap());
        let r=tempfile::tempdir().unwrap();
        let provider=json!({"preset":"openai-compatible","options":{"baseURL":url,"apiKey":"fixture"},"models":{"sku":{}}});
        config(r.path(),&provider);
        let catalog=json!({"actual":{"api":url,"models":{"sku":{"limit":{"output":384000}}}}});
        // Seed the previously authoritative higher cap.
        let path=cache_path(r.path());let identity=cache_scope(r.path(),&provider).unwrap();
        std::fs::write(path,json!({"gw":{"connection":identity,"models":{"sku":{"providerOutputCap":64000}}}}).to_string()).unwrap();
        let (seen_a_tx,seen_a)=oneshot::channel();let (release_a,go_a)=oneshot::channel();
        let (seen_b_tx,seen_b)=oneshot::channel();let (release_b,go_b)=oneshot::channel();
        let server=tokio::spawn(async move {
            let (mut a,_)=l.accept().await.unwrap(); read_request(&mut a).await;seen_a_tx.send(()).unwrap();
            let (mut b,_)=l.accept().await.unwrap(); read_request(&mut b).await;seen_b_tx.send(()).unwrap();
            go_a.await.unwrap();reply(&mut a,json!({"data":[{"id":"sku","max_output_tokens":32000}]})).await;
            go_b.await.unwrap();reply(&mut b,json!({"data":[{"id":"sku","metadata":{"output_budget":999999}}]})).await;
        });
        let run=||{
            let (p,c,root)=(provider.clone(),catalog.clone(),r.path().to_path_buf());
            tokio::spawn(async move{fetch_for_settings_with_catalog(&http(),&root,"gw",&p,Some(c)).await.unwrap()})
        };
        let a=run();seen_a.await.unwrap();
        let b=run();seen_b.await.unwrap();
        release_a.send(()).unwrap(); let(_,a)=a.await.unwrap();assert_eq!(a["sku"]["providerOutputCap"],32000);
        release_b.send(()).unwrap(); let(_,b)=b.await.unwrap();assert_eq!(b["sku"]["providerOutputCap"],32000);
        assert_eq!(actual_output(r.path(),"sku"),32000);server.await.unwrap();
    }
    #[test]
    fn exact_lab_slug_only_through_unique_known_owner_alias() {
        let slug = "kimi-k3.2-flash";
        let canonical = "moonshotai/kimi-k3.2-flash";
        let providers = json!({"other":{"models":{slug:{"canonical_model_id":canonical,
            "limit":{"context":800000,"output":12000}}}}});
        let labs = json!({canonical:{"id":canonical,"limit":{"context":1048576,"output":1048576}}});
        let catalog = directory_entries(Some(providers.clone()),Some(labs.clone())).unwrap();
        for (id,owner) in [(slug,"Moonshot"),(slug,"Moonshot AI"),(slug,"kimi"),(slug,"MOONSHOTAI"),(slug,""),
            ("kimi/kimi-k3.2-flash",""),(canonical,"")] {
            let list = json!({"data":[{"id":id,"owned_by":owner,"context_length":1048000,"max_output_tokens":32000}]});
            let rows = convert(&list,None,Some(&catalog),"opendesign");
            assert_eq!(rows[id]["limit"],json!({"context":1048576,"output":1048576}),"{id} / {owner}");
            assert_eq!(rows[id]["providerContextCap"],1048000);
            assert_eq!(rows[id]["providerOutputCap"],32000);
        }
        // Another provider's channel numbers are never the original lab spec;
        // neither an unrelated qualifier nor a different/case-changed SKU is a binding.
        for (id,owner) in [(slug,"anthropic"),(slug,"unknown-gateway"),("wrong/kimi-k3.2-flash",""),
            ("kimi-k3.2-flash-eco","Moonshot"),("kimi-k3.2-flash-1222","Moonshot"),
            ("KIMI-K3.2-FLASH","Moonshot")] {
            let rows = convert(&json!({"data":[{"id":id,"owned_by":owner}]}),None,Some(&catalog),"opendesign");
            assert!(rows[id].get("limit").is_none(),"{id} / {owner}: {}",rows[id]);
        }
        let mut duplicate = labs.clone();
        duplicate["moonshotai-cn/kimi-k3.2-flash"] = json!({"id":"moonshotai-cn/kimi-k3.2-flash"});
        let ambiguous = directory_entries(Some(providers.clone()),Some(duplicate)).unwrap();
        for id in [slug,"kimi/kimi-k3.2-flash"] {
            let rows = convert(&json!({"data":[{"id":id,"owned_by":"Moonshot"}]}),None,Some(&ambiguous),"opendesign");
            assert!(rows[id].get("limit").is_none(),"ambiguous alias: {id}");
        }
        // The truly exact canonical ID still has its own unambiguous row.
        assert_eq!(lab_limit(Some(&ambiguous),canonical).unwrap()["context"],1048576);
        let mut case_collision = labs.clone();
        case_collision["MoonshotAI/kimi-k3.2-flash"] = json!({"id":"MoonshotAI/kimi-k3.2-flash"});
        let ambiguous = directory_entries(Some(providers),Some(case_collision)).unwrap();
        assert!(lab_limit(Some(&ambiguous),"kimi/kimi-k3.2-flash").is_none());
    }

    #[tokio::test]
    async fn exact_remote_endpoint_caps_fallback_and_refresh_per_field() {
        let model = "kimi-k3.2-flash";
        let canonical = "moonshotai/kimi-k3.2-flash";
        let first = json!({"data":[{"id":model,"owned_by":"Moonshot",
            "context_length":1048576,"metadata":{"context_limit":1048000,"output_budget":96000},
            "max_output_tokens":32000}]});
        let second = json!({"data":[{"id":model,"owned_by":"Moonshot",
            "context_length":1048000,"max_output_tokens":64000}]});
        // A suggestion is not a hard limit; omission retains the same account/SKU observation.
        let third = json!({"data":[{"id":model,"owned_by":"Moonshot","metadata":{"output_budget":777777}}]});
        let fourth = third.clone();
        let (url,t) = endpoint(vec![first,second,third,fourth]).await;
        let r = tempfile::tempdir().unwrap();
        let provider = json!({"preset":"opendesign","options":{"baseURL":url,"apiKey":"fixture-A"},
            "models":{model:{"name":"explicit name","fieldSources":{"name":"manual"}}}});
        config(r.path(),&provider);
        let providers = json!({"unrelated":{"models":{model:{"limit":{"context":250000,"output":12000}}}}});
        let complete = directory_entries(Some(providers.clone()),Some(json!({canonical:{
            "id":canonical,"limit":{"context":1048576,"output":1048576}}}))).unwrap();
        let missing = directory_entries(Some(providers),Some(json!({"unrelated/other":{
            "id":"unrelated/other","limit":{"context":100,"output":100}}}))).unwrap();
        let actual = |context:u64, output:u64| {
            let mut cfg = saved_config(r.path()).unwrap();
            expand(&mut cfg,r.path());
            let selected = super::super::config::resolve_model(&cfg,Some(&format!("gw/{model}")),&Default::default()).unwrap();
            assert_eq!(selected.model.context_window,context);
            assert_eq!(selected.model.max_output_tokens,output);
            let choices = super::super::config::model_options(&cfg);
            assert!(!choices.is_empty());
            assert!(choices.iter().all(|c| c["_meta"]["contextWindow"]==context));
            assert_eq!(cfg["provider"]["gw"]["models"][model]["name"],"explicit name");
        };
        let (_,rows) = fetch_for_settings_with_catalog(&http(),r.path(),"gw",&provider,Some(complete)).await.unwrap();
        assert_eq!(rows[model]["limit"],json!({"context":1048576,"output":1048576}));
        assert_eq!(rows[model]["providerContextCap"],1048000);
        assert_eq!(rows[model]["providerOutputCap"],32000);
        actual(1048000,32000);
        // Both directory feeds now successfully lack this model: do not
        // pretend the endpoint cap is a models.dev row, and do not use 200k/32k.
        let (_,rows) = fetch_for_settings_with_catalog(&http(),r.path(),"gw",&provider,Some(missing.clone())).await.unwrap();
        assert!(rows[model].get("limit").is_none());
        actual(1048000,64000);
        // A manual output-only edit doesn't freeze context; sparse endpoint
        // refresh retains only actual hard caps, never metadata.output_budget.
        let mut edited = provider.clone();
        edited["models"][model]["fieldSources"]["output"] = json!("manual");
        edited["models"][model]["limit"]["output"] = json!(18000);
        config(r.path(),&edited);
        let (_,rows) = fetch_for_settings_with_catalog(&http(),r.path(),"gw",&edited,Some(missing.clone())).await.unwrap();
        assert_eq!(rows[model]["providerContextCap"],1048000);
        assert_eq!(rows[model]["providerOutputCap"],64000);
        actual(1048000,18000);
        let mut changed = edited.clone();
        changed["options"]["apiKey"] = json!("fixture-B");
        config(r.path(),&changed);
        let (_,rows) = fetch_for_settings_with_catalog(&http(),r.path(),"gw",&changed,Some(missing)).await.unwrap();
        assert!(rows[model].get("providerContextCap").is_none());
        assert!(rows[model].get("providerOutputCap").is_none());
        actual(200000,18000);
        t.await.unwrap();
    }

    #[test]
    fn similar_ids_are_not_capacity_aliases_and_saved_scope_stays_exact() {
        let mut rows=json!({"sku":{"limit":{"context":888000,"output":384000},"providerOutputCap":12345,"reasoning":true,"variants":{"high":{"reasoningEffort":"high"}}}}).as_object().unwrap().clone();
        let manual=json!({"SKU":{"name":"别名","fieldSources":{"name":"manual"}}});
        merge_preset_models(&mut rows,manual.as_object().unwrap());
        assert!(rows["SKU"].get("limit").is_none());assert!(rows["SKU"].get("providerOutputCap").is_none());
        assert_eq!(rows["SKU"]["reasoning"],true);assert_eq!(rows["sku"]["providerOutputCap"],12345);
        let mut explicit=manual.clone();enrich_non_preset_tree(&mut explicit,"",Some(&rows));
        assert!(explicit["SKU"].get("limit").is_none());assert!(explicit["SKU"].get("providerOutputCap").is_none());
        let catalog=json!({"actual":{"models":{"sku":{"limit":{"output":384000}}}}});
        let out=convert(&json!({"data":[{"id":"sku"},{"id":"SKU"}]}),None,Some(&catalog),"actual");
        assert_eq!(out["sku"]["limit"]["output"],384000);assert!(out["SKU"].get("limit").is_none());
        let r=tempfile::tempdir().unwrap();let p=json!({"preset":"openai-compatible","options":{"baseURL":"http://127.0.0.1/v1","apiKey":"fixture"},"models":{"sku":{"providerOutputCap":12345,"limit":{"output":384000}}}});
        config(r.path(),&p);
        let mut cfg=json!({"provider":{"gw":p}});
        cfg["provider"]["gw"]["models"]["sku"]["options"]["baseURL"]=json!("http://127.0.0.1/other");
        preserve_saved_caps_on_save(r.path(),&mut cfg).unwrap();
        assert!(cfg["provider"]["gw"]["models"]["sku"].get("providerOutputCap").is_none());
    }
}

#[cfg(test)]
mod native_agy_catalog_tests {
    use super::*;

    #[tokio::test]
    async fn parent_native_cache_with_five_field_identity_survives_without_refetch(){
        use sha2::{Digest,Sha256};
        let r=tempfile::tempdir().unwrap();
        let root=r.path();
        let named=super::super::agy_acp_provider::create_account(root,"Existing").unwrap();
        let id=named["id"].as_str().unwrap();
        let dir=root.join("agy-provider").join("accounts").join(id);
        // If the provider were launched, prepare_files would recreate the
        // default home and overwrite this synthetic named clean configuration.
        let sentinel=dir.join("gemini/config/config.json");
        std::fs::write(&sentinel,"not a live AGY configuration").unwrap();
        std::fs::write(dir.join("catalog-revision"),"fixture-revision").unwrap();
        let binary=root.join("nonexistent-fixture-cli").to_str().unwrap().to_owned();
        let mut providers=Map::new();
        let mut cache=Map::new();
        let now=SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        for (provider,account,revision,proxy) in [
            ("default","default","unconfirmed",None),
            ("named",id,"fixture-revision",Some("http://127.0.0.1:8088")),
        ] {
            let mut options=json!({"agyAccount":account,"agyBinary":binary});
            if let Some(proxy)=proxy{options["agyProxy"]=json!(proxy);}
            let p=json!({"api":"agy-acp","preset":"agy-acp","options":options});
            // Parent #150 (c83973c2) hashes exactly this five-element JSON,
            // followed by the existing connection key and native TTL fingerprint.
            // Do not use the candidate's identity when constructing the fixture.
            let identity=format!("{:x}",Sha256::digest(serde_json::to_vec(
                &json!([root,account,binary,proxy,revision])
            ).unwrap()));
            let connection=fingerprint(&[&connection_key(&p),&identity]);
            cache.insert(provider.to_owned(),json!({
                "connection":connection,"fingerprint":fingerprint(&["agy-native-v1",&connection]),
                "fetchedAt":now,"models":{"native-model":{"name":"Already cached","providerOutputCap":8192}},
                "noCatalog":false,"providersMissing":false
            }));
            providers.insert(provider.to_owned(),p);
        }
        let cfg=json!({"provider":providers});
        let cache=Value::Object(cache);
        std::fs::create_dir_all(root.join("alkaid")).unwrap();
        std::fs::write(root.join("alkaid/config.jsonc"),cfg.to_string()).unwrap();
        std::fs::write(cache_path(root),cache.to_string()).unwrap();
        assert_eq!(scoped_cache(read_cache(root),&cfg,root),cache);
        let catalogs=saved_catalogs(root,&cfg["provider"]).unwrap();
        assert_eq!(catalogs["default"],cache["default"]["models"]);
        assert_eq!(catalogs["named"],cache["named"]["models"]);
        let http=reqwest::Client::new();
        let (changed,retained)=refresh_inner(&http,root,&cfg,false,true,Some(json!({}))).await.unwrap();
        assert!(!changed);
        assert_eq!(retained,cache);
        assert_eq!(read_cache(root),cache);
        assert!(!root.join("agy-provider/accounts/default").exists());
        assert!(!root.join("agy-provider/workspaces").exists());
        assert_eq!(std::fs::read_to_string(sentinel).unwrap(),"not a live AGY configuration");
    }

    #[test]
    fn linked_cli_catalog_scope_changes_with_identity_not_terminal_active_account(){
        let r=tempfile::tempdir().unwrap();let root=r.path();
        // The current test executable is only used as a syntactically valid
        // local path; cache_scope neither launches it nor inspects credentials.
        let binary=std::env::current_exe().unwrap();
        std::fs::write(root.join("settings.json"),json!({"antigravityPath":binary}).to_string()).unwrap();
        let a="00000000-0000-4000-8000-00000000000a";
        let b="00000000-0000-4000-8000-00000000000b";
        let mut registry=json!({"activeAccountId":a,"accounts":[{"id":a,"label":"same alias","email":"a@example.invalid"},{"id":b,"label":"same alias","email":"b@example.invalid"}]});
        let path=root.join("antigravity-accounts.json");
        std::fs::write(&path,registry.to_string()).unwrap();
        let provider=|id:&str|json!({"api":"agy-acp","options":{"agyAccount":format!("cli_{id}")}});
        let pa=provider(a);let pb=provider(b);
        let old_a=cache_scope(root,&pa).unwrap();let old_b=cache_scope(root,&pb).unwrap();
        assert_ne!(old_a,old_b);
        let cfg=json!({"provider":{"p":pa}});
        let cached=json!({"p":{"connection":old_a,"models":{"a-only":{}}}});
        assert_eq!(scoped_cache(cached.clone(),&cfg,root),cached);
        // Selecting B must never display A's models under the same provider name.
        assert_eq!(scoped_cache(cached.clone(),&json!({"provider":{"p":pb}}),root),json!({}));
        registry["activeAccountId"]=json!(b);
        registry["accounts"][0]["label"]=json!("renamed");
        std::fs::write(&path,registry.to_string()).unwrap();
        assert_eq!(cache_scope(root,&pa).unwrap(),old_a);
        // Same UUID with updated recorded identity must not retain old model metadata.
        registry["accounts"][0]["email"]=json!("changed@example.invalid");
        std::fs::write(&path,registry.to_string()).unwrap();
        assert_ne!(cache_scope(root,&pa).unwrap(),old_a);
        assert_eq!(cache_scope(root,&pb).unwrap(),old_b);
        assert_eq!(scoped_cache(cached.clone(),&cfg,root),json!({}));
        registry["accounts"]=json!([{"id":b,"email":"b@example.invalid"}]);
        std::fs::write(&path,registry.to_string()).unwrap();
        assert!(cache_scope(root,&pa).is_none());
        assert!(!root.join("agy-provider").exists());
    }
    #[test]
    fn exact_native_account_directory_expands_without_stale_caps_or_fake_ids() {
        let r=tempfile::tempdir().unwrap();
        let a=super::super::agy_acp_provider::create_account(r.path(),"Account A").unwrap();
        let b=super::super::agy_acp_provider::create_account(r.path(),"Account B").unwrap();
        let mut provider=json!({"preset":"agy-acp","options":{"agyAccount":a["id"]},"models":{
            "native-id":{"name":"New name","limit":{"output":64000},"providerOutputCap":123456,"variants":{"max":{"reasoningEffort":"max"}},"api":"openai-completions","options":{"agyAccount":b["id"]}},
            "made-up":{"name":"Not on native catalog"}
        }});
        let scope=cache_scope(r.path(),&provider).unwrap();
        let mut named = provider.clone();
        named["name"] = json!("手动命名");
        let mut cfg=json!({"model":"p/native-id","provider":{"p":provider.clone(),"p2":provider.clone(),"manual":named,"legacy":{"preset":"antigravity","models":{"old":{}}}}});
        std::fs::create_dir_all(r.path().join("alkaid")).unwrap();
        std::fs::write(cache_path(r.path()),json!({"p":{"connection":scope,"models":{"native-id":{"name":"Actual","limit":{"context":123456,"output":8192},"providerOutputCap":8192,"reasoning":true,"modalities":{"input":["text","image"]},"options":{"supportsThinkingToggle":false}},"native-alt":{"name":"Actual Alt"}}}}).to_string()).unwrap();
        let mut expanded=cfg.clone();
        expand(&mut expanded,r.path());
        assert!(expanded["provider"].get("legacy").is_none());
        let got=&expanded["provider"]["p"];
        assert_eq!(got["api"],"agy-acp");
        assert_eq!(got["name"],"AGY · Account A (p)");
        assert_eq!(expanded["provider"]["p2"]["name"],"AGY · Account A (p2)");
        assert_eq!(expanded["provider"]["manual"]["name"],"手动命名");
        assert!(super::super::config::model_options(&expanded).iter().any(|row|row["name"].as_str().is_some_and(|name|name.starts_with("AGY · Account A (p) / "))));
        assert_eq!(got["models"]["native-id"]["name"],"New name");
        assert_eq!(got["models"]["native-id"]["providerOutputCap"],8192);
        assert!(got["models"]["native-id"].get("variants").is_none());
        assert_eq!(got["models"]["native-id"]["reasoning"],true);
        assert_eq!(got["models"]["native-id"]["modalities"]["input"],json!(["text","image"]));
        assert_eq!(got["models"]["native-id"]["options"]["supportsThinkingToggle"],false);
        assert!(got["models"].get("made-up").is_none());
        let resolved=super::super::config::resolve_model(&expanded,None,&Default::default()).unwrap();
        assert_eq!(resolved.model.max_output_tokens,8192);
        assert_eq!(resolved.model.extra_options["agyAccount"],a["id"]);
        provider["options"]["agyAccount"]=b["id"].clone();
        assert_ne!(cache_scope(r.path(),&provider).unwrap(),scope);
        cfg["provider"]["p"]=provider;
        expand(&mut cfg,r.path());
        assert!(cfg["provider"]["p"]["models"].as_object().unwrap().is_empty());
        assert!(super::super::config::default_model(&cfg).is_err());
    }
}
