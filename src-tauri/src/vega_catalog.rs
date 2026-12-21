//! Process-local, read-only catalog. Snapshot routes never outlive their MCP identity.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::Instant,
};

const FRESH: Duration = Duration::from_secs(12);
const MAX_PAGES: usize = 8;
const MAX_VISIBLE_AGE: Duration = Duration::from_secs(60);
const MAX_LEGACY_TARGETS: usize = 16;
const FETCH_BUDGET: Duration = Duration::from_secs(15);
static SALT: LazyLock<String> = LazyLock::new(id);
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
static NET: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);
static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Default)]
struct Cache {
    scope: String,
    result: Option<(Instant, Value)>,
    searchable: BTreeSet<String>,
}

fn exports(cfg: &mcp::McpConfig) -> Vec<(String, String, String, McpSession)> {
    cfg.servers
        .keys()
        .filter_map(|name| {
            let (mut one, endpoint) = configured_http(cfg, name).ok()?;
            let selected = one.servers.get_mut(name)?;
            selected.startup_timeout_ms = selected.startup_timeout_ms.min(VEGA_PROBE_TIMEOUT_MS);
            selected.request_timeout_ms = selected.request_timeout_ms.min(VEGA_PROBE_TIMEOUT_MS);
            let session = McpSession::new(one, PathBuf::new(), false).ok()?;
            let identity = session.http_identity(name).unwrap_or_default();
            let route = hash(json!([&*SALT, name, endpoint, identity]).to_string());
            Some((name.clone(), endpoint, route, session))
        })
        .collect()
}

pub(super) fn ui_scope(server: &str, endpoint: &str, identity: &str) -> String {
    hash(json!([&*SALT, server, endpoint, identity]).to_string())
}

fn identity(sources: &[(String, String, String, McpSession)]) -> String {
    hash(
        json!(sources
            .iter()
            .map(|(_, _, route, _)| route)
            .collect::<Vec<_>>())
        .to_string(),
    )
}

fn snapshot(scope: &str, enabled: bool) -> Value {
    let mut cache = CACHE.lock().unwrap();
    if cache.scope != scope {
        *cache = Cache {
            scope: scope.into(),
            ..Cache::default()
        };
    }
    if let Some((at, value)) = &cache.result {
        let mut value = value.clone();
        if at.elapsed() >= MAX_VISIBLE_AGE {
            value["tasks"] = json!([]);
            value["targets"] = json!([]);
            value["status"] = json!("loading");
        } else if at.elapsed() >= FRESH {
            value["status"] = json!("stale");
        }
        value
    } else {
        json!({"available":false,"status":if enabled {"loading"} else {"empty"},"tasks":[],"targets":[]})
    }
}

pub(super) fn read(cfg: &mcp::McpConfig) -> Value {
    let sources = exports(cfg);
    snapshot(&identity(&sources), !sources.is_empty())
}

pub(super) async fn refresh(cfg: &mcp::McpConfig) -> Value {
    let sources = exports(cfg);
    let scope = identity(&sources);
    snapshot(&scope, !sources.is_empty());
    if sources.is_empty() {
        return snapshot(&scope, false);
    }
    let _guard = REFRESH.lock().await;
    {
        let cache = CACHE.lock().unwrap();
        if cache.scope != scope {
            return json!({"available":false,"status":"loading","tasks":[],"targets":[]});
        }
        if let Some((at, result)) = &cache.result {
            if at.elapsed() < FRESH {
                return result.clone();
            }
        }
    }

    let mut pending = sources.into_iter();
    let mut inflight = tokio::task::JoinSet::new();
    let mut registered = 0;
    let mut partial = false;
    let mut failures = 0;
    let mut tasks = BTreeMap::new();
    let mut searchable = BTreeSet::new();
    let mut targets = BTreeMap::new();
    loop {
        while inflight.len() < 3 {
            let Some((server, endpoint, scope, mut session)) = pending.next() else {
                break;
            };
            inflight.spawn(async move {
                let _permit = NET.acquire().await.expect("static Vega semaphore");
                let r = tokio::time::timeout(FETCH_BUDGET, collect(&mut session, &server)).await;
                (server, endpoint, scope, r)
            });
        }
        let Some(joined) = inflight.join_next().await else {
            break;
        };
        let Ok((server, endpoint, scope, result)) = joined else {
            failures += 1;
            continue;
        };
        match result {
            Ok(Ok(Some((rows, destinations, legacy, incomplete)))) => {
                registered += 1;
                partial |= incomplete;
                if !legacy {
                    searchable.insert(scope.clone());
                }
                for (list, out, is_task) in [
                    (rows, &mut tasks, true),
                    (destinations, &mut targets, false),
                ] {
                    for item in list {
                        if let Some((key, row)) =
                            scoped_row(&server, &endpoint, &scope, legacy, is_task, &item)
                        {
                            out.insert(key, row);
                        }
                    }
                }
            }
            Ok(Ok(None)) => {}
            _ => failures += 1,
        }
    }
    let mut tasks: Vec<_> = tasks.into_values().collect();
    tasks.sort_by(|a, b| {
        b["createdAt"]
            .as_i64()
            .cmp(&a["createdAt"].as_i64())
            .then_with(|| a["title"].as_str().cmp(&b["title"].as_str()))
    });
    let mut cache = CACHE.lock().unwrap();
    // Keep access to the panel after a transient failure, but never re-publish failed scope rows.
    let was_available =
        cache.scope == scope && cache.result.as_ref().is_some_and(|(_, r)| r["available"] == true);
    let value = json!({"available":registered > 0 || failures > 0 && was_available, "status":if failures > 0 || partial {"partial"} else {"ready"},"tasks":tasks,"targets":targets.into_values().collect::<Vec<_>>()});
    if cache.scope == scope {
        cache.result = Some((Instant::now(), value.clone()));
        cache.searchable = searchable;
        value
    } else {
        json!({"available":false,"status":"loading","tasks":[],"targets":[]})
    }
}

fn scoped_row(
    server: &str,
    endpoint: &str,
    scope: &str,
    legacy: bool,
    is_task: bool,
    item: &Value,
) -> Option<(String, Value)> {
    let target = field(item, if is_task { "target" } else { "id" })
        .ok()?
        .to_owned();
    let row_id = field(item, if is_task { "taskId" } else { "id" }).ok()?;
    let key = hash(json!([scope, target, row_id, item["type"], item["source"]]).to_string());
    // Only view data. Never project an arbitrary workspace/path field.
    let names: &[&str] = if is_task {
        &[
            "taskId",
            "title",
            "status",
            "targetName",
            "source",
            "reasonCode",
            "repo",
            "branch",
            "ref",
            "sha",
            "summary",
        ]
    } else {
        &["name", "type", "repo", "reasonCode", "executorName"]
    };
    let mut row = json!({"route":{"server":server,"endpoint":endpoint,"scope":scope,"target":target,"targetType":if is_task {&item["source"]} else {&item["type"]},"legacy":legacy},"key":key});
    for &name in names {
        if let Some(s) = item[name].as_str() {
            row[name] = json!(s.chars().take(1000).collect::<String>());
        }
    }
    if is_task {
        row["createdAt"] = json!(item["createdAt"]
            .as_i64()
            .or_else(|| item["at"].as_i64())
            .unwrap_or_default());
        row["canTake"] = json!(item["canTake"].as_bool().unwrap_or(true));
        row["canPreview"] = json!(item["canPreview"].as_bool().unwrap_or(true));
    } else {
        row["canVerify"] = json!(item["canVerify"].as_bool().unwrap_or(true)
            || item["canResolve"] == true);
        if row["name"].is_null() {
            row["name"] = json!("未命名");
        }
    }
    Some((key, row))
}

pub(super) async fn search(cfg: &mcp::McpConfig, query: &str, status: &str) -> Value {
    let sources = exports(cfg);
    let scope = identity(&sources);
    let searchable = {
        let cache = CACHE.lock().unwrap();
        if cache.scope != scope {
            return json!({"tasks":[],"partial":true});
        }
        cache.searchable.clone()
    };
    let mut pending = sources
        .into_iter()
        .filter(|(_, _, scope, _)| searchable.contains(scope));
    let mut running = tokio::task::JoinSet::new();
    let mut partial = searchable.is_empty();
    let mut rows = Vec::new();
    loop {
        while running.len() < 3 {
            let Some((server, endpoint, scope, mut client)) = pending.next() else {
                break;
            };
            let args = json!({"mode":"catalog","query":query,"status":status,"limit":60});
            running.spawn(async move {
                let _permit = NET.acquire().await.expect("static Vega semaphore");
                let result = tokio::time::timeout(
                    FETCH_BUDGET,
                    paged(&mut client, &server, args, "nextCursor"),
                )
                .await;
                match result {
                    Ok(Ok((items, more))) => (
                        items
                            .into_iter()
                            .filter_map(|item| {
                                scoped_row(&server, &endpoint, &scope, false, true, &item)
                                    .map(|(_, row)| row)
                            })
                            .collect::<Vec<_>>(),
                        more,
                    ),
                    _ => (Vec::new(), true),
                }
            });
        }
        let Some(done) = running.join_next().await else {
            break;
        };
        if let Ok((items, more)) = done {
            rows.extend(items);
            partial |= more;
        } else {
            partial = true;
        }
    }
    if CACHE.lock().unwrap().scope != scope {
        return json!({"tasks":[],"partial":true});
    }
    rows.sort_by(|a, b| b["createdAt"].as_i64().cmp(&a["createdAt"].as_i64()));
    json!({"tasks":rows,"partial":partial})
}

type Results = (Vec<Value>, Vec<Value>, bool, bool);
async fn collect(client: &mut McpSession, server: &str) -> R<Option<Results>> {
    let names = client.desktop_tool_names(server).await?;
    if !has_vega_tools(&names) {
        return Ok(None);
    }
    let call = |mode: &str| json!({"mode":mode});
    if let Ok(targets) = client
        .desktop_call(server, "nova_tasks", call("destinations"))
        .await
    {
        if let Some(targets) = targets["targets"].as_array() {
            let (tasks, incomplete) = paged(
                client,
                server,
                json!({"mode":"catalog","limit":60}),
                "nextCursor",
            )
            .await
            .unwrap_or((Vec::new(), true));
            return Ok(Some((tasks, targets.clone(), false, incomplete)));
        }
    }
    // Older deployments lack aggregate tools.
    let target_data = client.desktop_call(server, "list_targets", json!({})).await?;
    let mut destinations = Vec::new();
    let mut tasks = Vec::new();
    for row in target_data["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_LEGACY_TARGETS)
    {
        let Ok(target) = field(row, "id") else {
            continue;
        };
        let is_group = row["type"] == "group";
        if is_group {
            destinations.push(json!({"id":target,"name":row["name"],"type":"group","canVerify":true}));
            continue;
        }
        let Ok(page) = client
            .desktop_call(server, "nova_tasks", json!({"target":target}))
            .await
        else {
            destinations.push(json!({"id":target,"name":row["name"],"type":"employee","canVerify":true}));
            continue;
        };
        let actions = page["actions"].as_array();
        let allow = |action: &str| actions.is_none_or(|a| a.contains(&json!(action)));
        destinations.push(json!({"id":target,"name":row["name"],"type":"employee","canVerify":allow("verify"),"repo":page["repo"]}));
        let mut latest = page.clone();
        let mut seen = BTreeSet::new();
        for _ in 0..4 {
            for item in latest["tasks"].as_array().into_iter().flatten().take(100) {
                tasks.push(json!({"taskId":item["taskId"],"title":item["title"],"status":item["status"],"target":target,"targetName":row["name"],"source":"employee","canPreview":true,"canTake":allow("take"),"repo":page["repo"]}));
            }
            let Some(next) = latest["cursor"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 2048)
            else {
                break;
            };
            if !seen.insert(next.to_owned()) {
                break;
            }
            let Ok(next) = client
                .desktop_call(server, "nova_tasks", json!({"target":target,"cursor":next}))
                .await
            else {
                break;
            };
            latest = next;
        }
    }
    Ok(Some((tasks, destinations, true, true)))
}

async fn paged(
    client: &mut McpSession,
    server: &str,
    mut args: Value,
    cursor: &str,
) -> R<(Vec<Value>, bool)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut tasks = Vec::new();
    for _ in 0..MAX_PAGES {
        let r = client.desktop_call(server, "nova_tasks", args.clone()).await?;
        let page = r["tasks"].as_array().ok_or("Vega 未返回有效任务列表")?;
        tasks.extend(page.iter().take(100).cloned());
        let Some(next) = r[cursor].as_str().filter(|s| !s.is_empty()) else {
            return Ok((tasks, false));
        };
        if next.len() > 2048 || !seen.insert(next.to_owned()) {
            return Err("Vega 任务分页无效".into());
        }
        args["cursor"] = json!(next);
    }
    Ok((tasks, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyra::mcp::http_tests::HttpFixture;

    #[tokio::test]
    async fn catalog_reuses_warm_transport_and_drops_rows_on_binding_change() {
        let mock = HttpFixture::new("handoff_catalog").await;
        let legacy = HttpFixture::new("handoff_legacy").await;
        let closed = HttpFixture::new("unauthorized").await;
        let mut cfg = mock.config(2000);
        cfg.servers
            .insert("legacy".into(), legacy.config(2000).servers.remove("test").unwrap());
        cfg.servers.insert(
            "unauthorized".into(),
            closed.config(2000).servers.remove("test").unwrap(),
        );
        assert_eq!(read(&cfg)["status"], "loading");
        let (a, b) = tokio::join!(refresh(&cfg), refresh(&cfg));
        assert_eq!(a, b);
        assert_eq!(a["available"], true);
        assert_eq!(a["status"], "partial");
        let tasks = a["tasks"].as_array().unwrap();
        assert!(tasks.iter().any(|t| t["taskId"] == "done"));
        assert!(tasks.iter().any(|t| t["taskId"] == "legacy-done"));
        assert!(tasks.iter().all(|t| t["taskId"] != "archive"));
        assert!(!a.to_string().contains("/secret/local-path"));
        assert_eq!(mock.count("initialize"), 1);
        assert_eq!(mock.count("tools/call"), 3);
        assert_eq!(closed.count("tools/call"), 0);
        assert_eq!(read(&cfg), a);
        assert_eq!(refresh(&cfg).await, a);
        assert_eq!(mock.count("initialize"), 1);
        let result = search(&cfg, "old", "all").await;
        assert_eq!(result["tasks"][0]["taskId"], "archive");
        for fixture in [&mock, &legacy] {
            assert!(fixture.records.lock().unwrap().iter().all(|r| r["method"]
                != "tools/call"
                || matches!(r["tool"].as_str(), Some("nova_tasks" | "list_targets"))));
        }
        let old_scope = a["tasks"][0]["route"]["scope"].as_str().unwrap();
        for (_, s) in cfg.servers.iter_mut() {
            if let Transport::StreamableHttp { headers, .. } = &mut s.transport {
                headers.insert("Authorization".into(), "Bearer fixture-other-account".into());
            }
        }
        assert!(read(&cfg)["tasks"].as_array().unwrap().is_empty());
        assert!(exports(&cfg).iter().all(|(_, _, scope, _)| scope != old_scope));
        assert!(search(&cfg, "old", "all").await["tasks"]
            .as_array()
            .unwrap()
            .is_empty());
        cfg.servers.clear();
        assert_eq!(read(&cfg)["status"], "empty");
    }

    #[test]
    fn proxy_change_binds_to_a_new_transport_scope() {
        let mut cfg = mcp::config_from_root(&json!({"mcpServers":{
            "vega":{"url":"https://vega.example.test/api/mcp","headers":{"Authorization":"Bearer fixture"}}
        }}))
        .unwrap();
        let before = exports(&cfg).pop().unwrap().2;
        if let Transport::StreamableHttp { use_proxy, .. } =
            &mut cfg.servers.get_mut("vega").unwrap().transport
        {
            *use_proxy = true;
        }
        let after = exports(&cfg).pop().unwrap().2;
        assert_ne!(before, after);
    }

    #[tokio::test]
    #[ignore = "requires VEGA_TEST_REPO, Vega dependencies, and Node 24"]
    async fn vega_real_catalog_and_text_handoff() {
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
        };
        let path = std::env::var("VEGA_TEST_REPO").unwrap();
        let mut process = Command::new("node")
            .args(["--import", "tsx", "tests/nova-fixture.ts"])
            .current_dir(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let f: Value = serde_json::from_str(
            &BufReader::new(process.stdout.take().unwrap())
                .lines()
                .next()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let raw = json!({"mcpServers":{"fixture":{"url":f["url"],"headers":{"Authorization":format!("Bearer {}",field(&f,"token").unwrap())}}}});
        let cfg = mcp::config_from_root(&raw).unwrap();
        let (_, _, _, mut session) = exports(&cfg).pop().unwrap();
        let (tasks, destinations, legacy, incomplete) =
            collect(&mut session, "fixture").await.unwrap().unwrap();
        assert!(!legacy && !incomplete);
        assert!(tasks
            .iter()
            .any(|t| t["taskId"] == f["taskId"] && t["canPreview"] == true));
        assert!(tasks
            .iter()
            .any(|t| t["taskId"] == f["noGitTaskId"] && t["canTake"] == true));
        let group = field(&f, "groupId").unwrap();
        let no_git = field(&f, "noGitTarget").unwrap();
        assert!(destinations
            .iter()
            .any(|t| t["id"] == group && t["canVerify"] == true));
        assert!(destinations
            .iter()
            .any(|t| t["id"] == no_git && t["canVerify"] == true));
        let req_id = id();
        let stage_id = id();
        let payload = json!({
            "target": no_git,
            "stage": stage_id,
            "requestId": req_id,
            "criteria": "普通任务：总结发布说明"
        });
        let submitted = session
            .desktop_call("fixture", "nova_verify", payload.clone())
            .await
            .unwrap();
        let query = json!({"target":no_git,"taskId":submitted["taskId"],"requestId":req_id});
        let mut report = Value::Null;
        for _ in 0..70 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            report = session
                .desktop_call("fixture", "nova_result", query.clone())
                .await
                .unwrap();
            if report["verdict"] != "pending" {
                break;
            }
        }
        assert_eq!(report["verdict"], "passed");
        let mut journal = json!({"payload":payload,"taskId":submitted["taskId"],"state":"pending"});
        let delivered = super::super::complete_receipt(&mut journal, &report)
            .unwrap()
            .unwrap();
        assert!(delivered.contains("已完成"));
        drop(process.stdin.take());
        assert!(process.wait().unwrap().success());
    }
}
