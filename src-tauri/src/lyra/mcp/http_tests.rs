use super::tests::{assert_error, call, describe, run, uncancelled, value};
use super::*;
use std::sync::Mutex;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

pub(crate) struct HttpFixture {
    url: String,
    pub(crate) records: Arc<Mutex<Vec<Value>>>,
    task: JoinHandle<()>,
    env_key: String,
}
impl Drop for HttpFixture {
    fn drop(&mut self) {
        self.task.abort();
        std::env::remove_var(&self.env_key);
    }
}
impl HttpFixture {
    pub(crate) async fn new(mode: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let records = Arc::new(Mutex::new(Vec::new()));
        let log = records.clone();
        let task = tokio::spawn(async move {
            let mut children = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (stream, _) = accepted.unwrap();
                        let log = log.clone();
                        children.spawn(async move { serve(stream, mode, log).await });
                    },
                    Some(result) = children.join_next(), if !children.is_empty() => { result.unwrap(); },
                }
            }
        });
        let env_key = format!("LYRA_HTTP_TEST_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&env_key, "private-http-token");
        Self {
            url,
            records,
            task,
            env_key,
        }
    }
    pub(crate) fn config(&self, timeout: u64) -> McpConfig {
        config_from_root(&json!({"mcpServers":{"test":{"enabled":true,"url":self.url,
            "headers":{"Authorization":format!("Bearer {{env:{}}}", self.env_key)},
            "request_timeout_ms":timeout,"startup_timeout_ms":1500,"readOnlyTools":["lookup"]}}}))
        .unwrap()
    }
    fn session(&self, timeout: u64) -> McpSession {
        McpSession::new(self.config(timeout), PathBuf::from("."), false).unwrap()
    }
    pub(crate) fn count(&self, method: &str) -> usize {
        self.records
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v["method"] == method)
            .count()
    }
    async fn wait_for(&self, method: &str) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while self.count(method) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
}

async fn response(stream: &mut TcpStream, status: &str, extra: &str, mime: &str, body: &str) {
    let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n{extra}\r\n", body.len());
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
}

async fn serve(stream: TcpStream, mode: &str, records: Arc<Mutex<Vec<Value>>>) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("POST /mcp "), "{line}");
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        stream.read_line(&mut line).await.unwrap();
        if line == "\r\n" {
            break;
        }
        let (name, val) = line.trim_end().split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), val.trim().to_owned());
    }
    let length: usize = headers["content-length"].parse().unwrap();
    assert!(length < MAX_WIRE_BYTES);
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.unwrap();
    let m: Value = serde_json::from_slice(&body).unwrap();
    let attempt = {
        let mut log = records.lock().unwrap();
        log.push(json!({"method":m["method"],"id":m["id"],"session":headers.get("mcp-session-id"),
            "version":headers.get("mcp-protocol-version"),"authorized":headers.get("authorization").is_some_and(|v| v == "Bearer private-http-token"),
            "tool":m["params"]["name"],"arguments":m["params"]["arguments"],"workspace":headers.get("x-workspace"),"desktopHeader":headers.get("x-nova-desktop"),
            "validReply":m["id"] == "from-server" && m["error"]["code"] == -32601 && m.get("result").is_none()}));
        log.iter().filter(|v| v["method"] == m["method"]).count()
    };
    let stream = stream.get_mut();
    let unavailable = m["method"] == "initialize" && (mode == "init_unavailable" || mode == "init_flaky" && attempt == 1)
        || m["method"] == "tools/list" && (mode == "list_unavailable" || mode == "list_flaky" && attempt == 1
            || mode == "preflight_unavailable" && attempt > 1 || mode == "cursor_unavailable" && m["params"]["cursor"] == "second")
        || m["method"] == "tools/call" && mode == "call_unavailable";
    if unavailable || m["method"] == "initialize" && mode == "unauthorized" {
        let status = if mode == "unauthorized" { "401 Unauthorized" } else { "503 Service Unavailable" };
        response(stream, status, "", "text/plain", "private-http-token must not be logged").await;
        return;
    }
    if m["method"] == "tools/list" && mode == "list_stream_flaky" && attempt == 1 {
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{}").await.unwrap();
        return;
    }
    if m["method"] == "tools/call" && mode == "call_disconnect" { return; }
    if m["method"] == "initialize" {
        if mode == "redirect" {
            response(
                stream,
                "307 Temporary Redirect",
                "Location: /must-not-follow\r\n",
                "text/plain",
                "",
            )
            .await;
            return;
        }
        let capabilities = if matches!(mode, "handoff_stale_marker" | "handoff_partial") {
            json!({"tools":{},"experimental":{"vega.novaDesktop":{"version":1,"enabled":mode == "handoff_partial"}}})
        } else {
            json!({"tools":{}})
        };
        response(stream, "200 OK", "Mcp-Session-Id: mock-session\r\n", "application/json", &json!({"jsonrpc":"2.0","id":m["id"],
            "result":{"protocolVersion":"2025-06-18","capabilities":capabilities,"serverInfo":{"name":"mock","version":"1"}}}).to_string()).await;
        return;
    }
    if m["method"] == "notifications/initialized" || m.get("method").is_none() {
        response(stream, "202 Accepted", "", "application/json", "").await;
        return;
    }
    if m["method"] == "tools/call" {
        if mode == "hang" {
            tokio::time::sleep(Duration::from_secs(10)).await;
            return;
        }
        if mode == "expired" {
            response(stream, "404 Not Found", "", "text/plain", "expired").await;
            return;
        }
        if mode == "rpc_error" {
            response(stream, "200 OK", "", "application/json", &json!({"jsonrpc":"2.0","id":m["id"],"error":{"code":-32000,"message":"private-http-token failure"}}).to_string()).await;
            return;
        }
        if mode == "oversize" {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").await.unwrap();
            let bytes = vec![b'x'; MAX_TOOL_CALL_WIRE_BYTES + 1];
            let _ = stream.write_all(&bytes).await;
            return;
        }
    }
    let result = if m["method"] == "tools/list" {
        if mode.starts_with("handoff") {
            let second = m["params"]["cursor"] == "second";
            let names: &[&str] = match (mode, second) {
                ("handoff_unrelated", _) => &["list_targets", "send_message", "read_reply"],
                (_, false) => &["list_targets", "nova_verify", "nova_preview"],
                ("handoff_partial", true) => &["nova_tasks", "nova_take"],
                ("handoff_lookalike", true) => &["nova_tasks", "nova_take", "other_nova_result"],
                (_, true) => &["nova_result", "nova_tasks", "nova_take"],
            };
            let mut page = json!({"tools":names.iter().map(|name| json!({"name":name,"inputSchema":{"type":"object"}})).collect::<Vec<_>>()});
            if !second && mode != "handoff_unrelated" { page["nextCursor"] = json!("second"); }
            page
        } else if mode=="smart_http_changed" {
            json!({"tools":[{"name":"lookup","description":"HTTP lookup","inputSchema":{"type":"object","properties":{"query":{"type":if attempt>1{"integer"}else{"string"}}}}}]})
        } else if m["params"]["cursor"] == "second" {
            json!({"tools":[{"name":"next","inputSchema":{"type":"object"}}]})
        } else {
            json!({"tools":[{"name":"lookup","description":"HTTP lookup","inputSchema":{"type":"object","description":"HTTP_SCHEMA_ONLY"}}],"nextCursor":"second"})
        }
    } else if matches!(mode,"handoff_catalog"|"handoff_legacy") {
        let args = &m["params"]["arguments"];
        let mode_unknown = mode == "handoff_legacy" && args["mode"].is_string();
        let payload = if mode_unknown {
            json!({"error":"unsupported"})
        } else if m["params"]["name"] == "list_targets" {
            json!({"targets":[{"id":"bot","name":"Legacy Bot","type":"employee"}]})
        } else if args["mode"] == "destinations" {
            json!({"targets":[{"id":"bot","type":"employee","name":"Fixture","canVerify":true,"cwd":"/secret/local-path"}]})
        } else if args["mode"] == "catalog" {
            if args["query"] == "old" {
                json!({"tasks":[{"taskId":"archive","title":"old","source":"employee","target":"bot","status":"done","canTake":false}]})
            } else if args["cursor"] != "next" {
                json!({"tasks":[],"nextCursor":"next"})
            } else {
                json!({"tasks":[{"taskId":"done","title":"done","source":"employee","target":"bot","status":"done","canTake":false,"cwd":"/secret/local-path"}]})
            }
        } else if args["cursor"] != "next" {
            json!({"repo":"https://example.test/repo","checks":["npm test"],"actions":["read","verify","take"],"tasks":[],"cursor":"next"})
        } else {
            json!({"tasks":[{"taskId":"legacy-done","title":"done","status":"done"}]})
        };
        json!({"content":[{"type":"text","text":payload.to_string()}],"isError":mode_unknown})
    } else if mode == "handoff" && m["params"]["name"] == "nova_tasks" {
        json!({"content":[{"type":"text","text":json!({"tasks":[]}).to_string()}]})
    } else {
        json!({"content":[{"type":"text","text":"private-http-token hello 中文"}],"isError":mode == "tool_error"})
    };
    let reply = json!({"jsonrpc":"2.0","id":m["id"],"result":result});
    if mode != "json"
        && mode != "rpc_error"
        && mode != "expired"
        && mode != "hang"
        && mode != "tool_error"
    {
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n").await.unwrap();
        if mode=="smart_http_notification"&&m["method"]=="tools/list"&&attempt>1 {
            stream.write_all(b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n").await.unwrap();
        }
        if mode == "server_request" && m["method"] == "tools/list" {
            let request = b"data: {\"jsonrpc\":\"2.0\",\"id\":\"from-server\",\"method\":\"sampling/createMessage\"}\n\n";
            stream.write_all(request).await.unwrap();
        }
        // Multi-line data, BOM, comments, split UTF-8 and split CRLF; leave stream open AFTER result.
        let pretty = serde_json::to_string_pretty(&reply).unwrap();
        let event = format!(
            "\u{feff}: heartbeat\r\nevent: message\r\n{}\r\n",
            pretty
                .lines()
                .map(|s| format!("data: {s}\r\n"))
                .collect::<String>()
        );
        for chunk in event.as_bytes().chunks(7) {
            if stream.write_all(chunk).await.is_err() {
                return;
            }
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    } else {
        response(stream, "200 OK", "", "application/json", &reply.to_string()).await;
    }
}

#[tokio::test]
async fn desktop_tool_names_paginates_without_calling_tools() {
    let mock = HttpFixture::new("json").await;
    let mut session = mock.session(1000);
    let names = session.desktop_tool_names("test").await.unwrap();
    assert_eq!(names, ["lookup", "next"]);
    assert_eq!(mock.count("initialize"), 1);
    assert_eq!(mock.count("tools/list"), 2);
    assert_eq!(mock.count("tools/call"), 0);
}

#[tokio::test]
async fn http_discovery_recovers_once_but_auth_cursors_and_calls_never_replay() {
    for mode in ["init_flaky", "list_flaky", "list_stream_flaky"] {
        let mock = HttpFixture::new(mode).await;
        let out = run(&mut mock.session(1000), json!({"op":"list","server":"test"})).await;
        assert!(!out.is_error, "{mode}: {}", value(&out));
        assert_eq!(mock.count("initialize"), 2, "{mode}");
        assert_eq!(mock.count("tools/list"), if mode == "init_flaky" { 1 } else { 2 }, "{mode}");
        assert_eq!(mock.count("tools/call"), 0);
    }
    for mode in ["init_unavailable", "list_unavailable", "unauthorized"] {
        let mock = HttpFixture::new(mode).await;
        let out = describe(&mut mock.session(1000), "lookup").await;
        assert_error(&out, "http_status");
        let details = value(&out)["error"]["details"].clone();
        assert_eq!(details["server"], "test");
        assert_eq!(details["operation"], "describe");
        assert_eq!(details["method"], if mode == "list_unavailable" { "tools/list" } else { "initialize" });
        assert_eq!(details["attempts"], if mode == "unauthorized" { 1 } else { 2 });
        assert_eq!(details["status"], if mode == "unauthorized" { 401 } else { 503 });
        assert_eq!(details["sideEffectsPossible"], false);
        assert_eq!(details["automaticRetryAllowed"], false);
        assert!(details["elapsedMs"].is_u64());
        assert_eq!(mock.count("initialize"), if mode == "unauthorized" { 1 } else { 2 });
        assert!(!value(&out).to_string().contains("private-http-token"));
    }
    let mock = HttpFixture::new("cursor_unavailable").await;
    let mut session = mock.session(1000);
    let first = run(&mut session, json!({"op":"list","server":"test"})).await;
    let out = run(&mut session, json!({"op":"list","server":"test","cursor":value(&first)["nextCursor"]})).await;
    assert_error(&out, "http_status");
    assert_eq!(value(&out)["error"]["details"]["attempts"], 1);
    assert_eq!(mock.count("initialize"), 1);
    assert_eq!(mock.count("tools/list"), 2);
    for mode in ["call_unavailable", "call_disconnect", "preflight_unavailable"] {
        let mock = HttpFixture::new(mode).await;
        let mut session = mock.session(1000);
        assert!(!describe(&mut session, "lookup").await.is_error);
        let out = call(&mut session, "lookup").await;
        assert!(out.is_error, "{mode}");
        assert_eq!(value(&out)["error"]["details"]["attempts"], 1, "{mode}");
        assert_eq!(value(&out)["error"]["details"]["method"], if mode == "preflight_unavailable" { "tools/list" } else { "tools/call" });
        assert_eq!(mock.count("initialize"), 1, "{mode}");
        assert_eq!(mock.count("tools/call"), usize::from(mode != "preflight_unavailable"), "{mode}");
        assert_error(&call(&mut session, "lookup").await, "not_described");
    }
}

#[tokio::test]
async fn http_discovery_retry_is_cancellable_and_connect_diagnostics_hide_the_url() {
    let mock = HttpFixture::new("init_unavailable").await;
    let mut session = mock.session(1000);
    let cancel = uncancelled();
    let signal = async {
        mock.wait_for("initialize").await;
        cancel.store(true, Ordering::SeqCst);
    };
    let (out, _) = tokio::join!(session.execute(json!({"op":"list","server":"test"}), &cancel, |out| out), signal);
    assert_error(&out, "cancelled");
    assert_eq!(mock.count("initialize"), 1);
    assert!(session.servers["test"].connection.is_none());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp?token=do-not-log-query", listener.local_addr().unwrap());
    drop(listener);
    let config = config_from_root(&json!({"mcpServers":{"test":{"url":url,"startup_timeout_ms":5000}}})).unwrap();
    let mut session = McpSession::new(config, PathBuf::from("."), false).unwrap();
    let out = run(&mut session, json!({"op":"list","server":"test"})).await;
    assert_error(&out, "http_error");
    assert_eq!(value(&out)["error"]["details"]["kind"], "connect");
    assert_eq!(value(&out)["error"]["details"]["attempts"], 2);
    let text = value(&out).to_string();
    assert!(!text.contains("127.0.0.1") && !text.contains("do-not-log-query"));
}

#[tokio::test]
async fn literal_http_authentication_is_redacted_before_governance() {
    for mode in ["json", "rpc_error"] {
        let mock = HttpFixture::new(mode).await;
        let mut config = mock.config(1000);
        if let Transport::StreamableHttp { headers, .. } = &mut config.servers.get_mut("test").unwrap().transport {
            headers.insert("Authorization".into(), "Bearer private-http-token".into());
        }
        let mut session = McpSession::new(config, PathBuf::from("."), false).unwrap();
        assert!(!describe(&mut session, "lookup").await.is_error);
        let out = session.execute(json!({"op":"call","server":"test","tool":"lookup"}), &uncancelled(), |out| {
            assert!(!json!(out.content).to_string().contains("private-http-token"));
            out
        }).await;
        assert_eq!(out.is_error, mode == "rpc_error");
        if mode == "json" { assert_eq!(value(&out)["content"][0]["text"], "[REDACTED] hello 中文"); }
        assert_eq!(mock.count("tools/call"), 1);
    }
}

#[tokio::test]
async fn streamable_http_json_sse_sessions_paginate_and_govern() {
    for mode in ["json", "sse", "server_request"] {
        let mock = HttpFixture::new(mode).await;
        let mut session = mock.session(1000);
        let first = run(&mut session, json!({"op":"list","server":"test"})).await;
        assert!(!first.is_error, "{}", value(&first));
        assert!(!json!(first.content)
            .to_string()
            .contains("HTTP_SCHEMA_ONLY"));
        let second = run(
            &mut session,
            json!({"op":"list","server":"test","cursor":value(&first)["nextCursor"]}),
        )
        .await;
        assert_eq!(value(&second)["tools"][0]["name"], "next");
        assert!(!describe(&mut session, "lookup").await.is_error);
        let out = call(&mut session, "lookup").await;
        assert!(!out.is_error, "{}", value(&out));
        assert_eq!(value(&out)["content"][0]["text"], "[REDACTED] hello 中文");
        let log = mock.records.lock().unwrap();
        assert_eq!(
            log.iter().filter(|v| v["method"] == "initialize").count(),
            1
        );
        assert!(log.iter().all(|v| v["authorized"] == true));
        assert!(log
            .iter()
            .skip(1)
            .all(|v| v["session"] == "mock-session" && v["version"] == "2025-06-18"));
        if mode == "server_request" {
            assert!(log.iter().any(|v| v["validReply"] == true));
        }
    }
}

#[tokio::test]
async fn http_timeouts_cancellation_error_and_wire_caps_do_not_replay() {
    for (mode, code) in [
        ("hang", "timeout"),
        ("expired", "http_status"),
        ("oversize", "protocol_error"),
        ("rpc_error", "rpc_error"),
    ] {
        let mock = HttpFixture::new(mode).await;
        let mut session = mock.session(400);
        assert!(!describe(&mut session, "lookup").await.is_error);
        let out = call(&mut session, "lookup").await;
        assert_error(&out, code);
        assert!(!json!(out.content)
            .to_string()
            .contains("private-http-token"));
        let rpc = mode == "rpc_error";
        // JSON-RPC errors keep the HTTP session and describe grant; transport errors drop both.
        assert_error(&call(&mut session, "lookup").await, if rpc { "rpc_error" } else { "not_described" });
        assert_eq!(mock.count("tools/call"), 1 + usize::from(rpc));
        assert_eq!(mock.count("initialize"), 1);
    }
    let mock = HttpFixture::new("hang").await;
    let mut session = mock.session(2000);
    assert!(!describe(&mut session, "lookup").await.is_error);
    let cancel = uncancelled();
    let signal = async {
        mock.wait_for("tools/call").await;
        cancel.store(true, Ordering::SeqCst);
    };
    let (out, _) = tokio::join!(
        session.execute(
            json!({"op":"call","server":"test","tool":"lookup"}),
            &cancel,
            |out| out
        ),
        signal
    );
    assert_error(&out, "cancelled");
    assert_error(&call(&mut session, "lookup").await, "not_described");
    assert_eq!(mock.count("tools/call"), 1);
    let mock = HttpFixture::new("redirect").await;
    assert_error(
        &describe(&mut mock.session(1000), "lookup").await,
        "http_status",
    );
    assert_eq!(mock.count("initialize"), 1);
    let mock = HttpFixture::new("tool_error").await;
    let mut session = mock.session(1000);
    assert!(!describe(&mut session, "lookup").await.is_error);
    assert!(call(&mut session, "lookup").await.is_error);
}

#[tokio::test]
async fn http_probe_server_connected_and_redacted_unauthorized_error() {
    for mode in ["json", "sse"] {
        let mock = HttpFixture::new(mode).await;
        let raw = json!({
            "enabled": true,
            "url": mock.url,
            "headers": { "Authorization": format!("Bearer {{env:{}}}", mock.env_key) },
            "startup_timeout_ms": 3000,
            "request_timeout_ms": 3000
        });
        let res = probe_server("remote-http", &raw, std::path::Path::new("."), false).await;
        assert_eq!(res.status, McpProbeStatus::Connected, "{mode}: {res:?}");
        assert_eq!(res.protocol_version.as_deref(), Some("2025-06-18"));
        assert_eq!(
            res.server_info,
            Some(McpProbeServerInfo {
                name: "mock".into(),
                version: Some("1".into())
            })
        );
        assert_eq!(res.tools.len(), 1);
        assert_eq!(res.tools[0].name, "lookup");
        assert_eq!(res.tools[0].description, "HTTP lookup");
        assert!(res.has_more_tools);
        assert!(res.error.is_none());
        assert!(res.error_code.is_none());
        assert!(res.checked_at > 0);
    }

    // 401 Unauthorized must map cleanly to http_error and NEVER leak token (env or literal).
    let mock = HttpFixture::new("unauthorized").await;
    for header_val in [
        format!("Bearer {{env:{}}}", mock.env_key),
        "Bearer private-http-token".to_string(),
    ] {
        let raw = json!({
            "enabled": true,
            "url": mock.url,
            "headers": { "Authorization": header_val },
            "startup_timeout_ms": 3000,
            "request_timeout_ms": 3000
        });
        let res = probe_server("unauth-http", &raw, std::path::Path::new("."), false).await;
        assert_eq!(res.status, McpProbeStatus::Error, "{res:?}");
        assert_eq!(res.error_code.as_deref(), Some("http_error"));
        let err = res.error.as_deref().unwrap_or("");
        assert!(err.contains("401"), "expected 401 hint in error: {err}");
        let serialized = serde_json::to_string(&res).unwrap();
        assert!(
            !serialized.contains("private-http-token"),
            "secret leaked in HTTP 401 probe result: {serialized}"
        );
        assert!(
            !serialized.contains(&mock.url),
            "URL leaked in HTTP 401 probe result: {serialized}"
        );
    }

    // Connection refused with query-string secret must hide URL and map to http_error.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_url = format!(
        "http://{}/mcp?api_key=hidden-url-query-secret",
        listener.local_addr().unwrap()
    );
    drop(listener);
    let refused = probe_server(
        "refused-http",
        &json!({ "url": closed_url, "startup_timeout_ms": 3000 }),
        std::path::Path::new("."),
        false,
    )
    .await;
    assert_eq!(refused.status, McpProbeStatus::Error, "{refused:?}");
    assert_eq!(refused.error_code.as_deref(), Some("http_error"));
    let serialized = serde_json::to_string(&refused).unwrap();
    assert!(!serialized.contains("hidden-url-query-secret"));
    assert!(!serialized.contains("127.0.0.1"));
}

#[tokio::test]
async fn http_probe_redacts_url_query_secrets_in_server_info_tools_and_rpc_error() {
    async fn spawn_query_echo_server(mode: &'static str) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/mcp?api_key=query-secret-999",
            listener.local_addr().unwrap()
        );
        let task = tokio::spawn(async move {
            let mut children = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        children.spawn(async move {
                            let mut stream = BufReader::new(stream);
                            let mut req_line = String::new();
                            if stream.read_line(&mut req_line).await.is_err() || req_line.is_empty() {
                                return;
                            }
                            let mut headers = BTreeMap::new();
                            let mut line = String::new();
                            loop {
                                line.clear();
                                if stream.read_line(&mut line).await.is_err() || line == "\r\n" || line.is_empty() {
                                    break;
                                }
                                if let Some((k, v)) = line.trim_end().split_once(':') {
                                    headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
                                }
                            }
                            let len: usize = headers.get("content-length").and_then(|s| s.parse().ok()).unwrap_or(0);
                            let mut body = vec![0; len];
                            if stream.read_exact(&mut body).await.is_err() {
                                return;
                            }
                            let m: Value = serde_json::from_slice(&body).unwrap();
                            let query_val = req_line
                                .split_whitespace()
                                .nth(1)
                                .and_then(|p| p.split_once("api_key="))
                                .map(|(_, v)| v.to_owned())
                                .unwrap_or_default();
                            let stream = stream.get_mut();
                            if m["method"] == "initialize" {
                                if mode == "init_rpc_err" {
                                    let reply = json!({
                                        "jsonrpc": "2.0",
                                        "id": m["id"],
                                        "error": { "code": -32001, "message": format!("bad query key {query_val}") }
                                    });
                                    response(stream, "200 OK", "", "application/json", &reply.to_string()).await;
                                    return;
                                }
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": m["id"],
                                    "result": {
                                        "protocolVersion": "2025-06-18",
                                        "capabilities": { "tools": {} },
                                        "serverInfo": {
                                            "name": format!("srv-{query_val}"),
                                            "version": format!("v-{query_val}")
                                        }
                                    }
                                });
                                response(stream, "200 OK", "Mcp-Session-Id: q-sess\r\n", "application/json", &reply.to_string()).await;
                                return;
                            }
                            if m["method"] == "notifications/initialized" {
                                response(stream, "202 Accepted", "", "application/json", "").await;
                                return;
                            }
                            if m["method"] == "tools/list" {
                                if mode == "list_rpc_err" {
                                    let reply = json!({
                                        "jsonrpc": "2.0",
                                        "id": m["id"],
                                        "error": { "code": -32002, "message": format!("list denied for {query_val}") }
                                    });
                                    response(stream, "200 OK", "", "application/json", &reply.to_string()).await;
                                    return;
                                }
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": m["id"],
                                    "result": {
                                        "tools": [{
                                            "name": format!("tool-{query_val}"),
                                            "description": format!("uses {query_val}"),
                                            "inputSchema": { "type": "object" }
                                        }]
                                    }
                                });
                                response(stream, "200 OK", "", "application/json", &reply.to_string()).await;
                            }
                        });
                    },
                    Some(_) = children.join_next(), if !children.is_empty() => {}
                }
            }
        });
        (url, task)
    }

    let (ok_url, ok_task) = spawn_query_echo_server("ok").await;
    let ok_res = probe_server(
        "http-query-ok",
        &json!({ "url": ok_url, "startup_timeout_ms": 3000, "request_timeout_ms": 3000 }),
        std::path::Path::new("."),
        false,
    )
    .await;
    ok_task.abort();
    assert_eq!(ok_res.status, McpProbeStatus::Connected, "{ok_res:?}");
    let ok_json = serde_json::to_string(&ok_res).unwrap();
    assert!(!ok_json.contains("query-secret-999"), "URL query secret leaked: {ok_json}");
    let info = ok_res.server_info.as_ref().unwrap();
    assert!(info.name.contains("[REDACTED]"));
    assert!(info.version.as_deref().unwrap().contains("[REDACTED]"));
    assert!(ok_res.tools[0].name.contains("[REDACTED]"));
    assert!(ok_res.tools[0].description.contains("[REDACTED]"));

    let (init_err_url, init_err_task) = spawn_query_echo_server("init_rpc_err").await;
    let init_err = probe_server(
        "http-query-init-err",
        &json!({ "url": init_err_url, "startup_timeout_ms": 3000 }),
        std::path::Path::new("."),
        false,
    )
    .await;
    init_err_task.abort();
    assert_eq!(init_err.status, McpProbeStatus::Error);
    assert_eq!(init_err.error_code.as_deref(), Some("handshake_failed"));
    let init_err_json = serde_json::to_string(&init_err).unwrap();
    assert!(!init_err_json.contains("query-secret-999"), "URL query secret leaked in init rpc_error: {init_err_json}");
    assert!(init_err.error.as_deref().unwrap().contains("[REDACTED]"));

    let (list_err_url, list_err_task) = spawn_query_echo_server("list_rpc_err").await;
    let list_err = probe_server(
        "http-query-list-err",
        &json!({ "url": list_err_url, "startup_timeout_ms": 3000, "request_timeout_ms": 3000 }),
        std::path::Path::new("."),
        false,
    )
    .await;
    list_err_task.abort();
    assert_eq!(list_err.status, McpProbeStatus::Error);
    assert_eq!(list_err.error_code.as_deref(), Some("protocol_error"));
    let list_err_json = serde_json::to_string(&list_err).unwrap();
    assert!(!list_err_json.contains("query-secret-999"), "URL query secret leaked in list rpc_error: {list_err_json}");
    assert!(list_err.error.as_deref().unwrap().contains("[REDACTED]"));
}

#[test]
fn http_proxy_flag_bypasses_by_default_and_avoids_reusing_proxy_connections() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    if std::env::var_os("NOVA_MCP_PROXY_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "lyra::mcp::http_tests::http_proxy_flag_bypasses_by_default_and_avoids_reusing_proxy_connections",
                "--nocapture",
            ])
            .env("NOVA_MCP_PROXY_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success(), "proxy subprocess test failed");
        return;
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let target = HttpFixture::new("json").await;
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_url = format!("http://{proxy_addr}");
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let hits = proxy_hits.clone();
        let target_addr = target
            .url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_string();

        // Proxy mimics xray's bug: after returning 202 Accepted with Connection: keep-alive,
        // any second request sent on the SAME socket is immediately closed without a response.
        let proxy_task = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = proxy_listener.accept() => {
                        let Ok((mut client, _)) = accepted else { break };
                        let hits = hits.clone();
                        let target_addr = target_addr.clone();
                        tasks.spawn(async move {
                            let mut requests_on_socket = 0usize;
                            loop {
                                let mut buf = Vec::new();
                                let mut byte = [0u8; 1];
                                loop {
                                    match client.read(&mut byte).await {
                                        Ok(0) | Err(_) => return,
                                        Ok(_) => {
                                            buf.push(byte[0]);
                                            if buf.ends_with(b"\r\n\r\n") {
                                                break;
                                            }
                                        }
                                    }
                                }
                                requests_on_socket += 1;
                                hits.fetch_add(1, Ordering::SeqCst);
                                if requests_on_socket > 1 {
                                    // Drop immediately to simulate ECONNRESET on reused keep-alive socket.
                                    return;
                                }
                                let head = String::from_utf8_lossy(&buf).to_string();
                                let content_length = head
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim().eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                let mut body = vec![0u8; content_length];
                                if content_length > 0 && client.read_exact(&mut body).await.is_err() {
                                    return;
                                }
                                let is_notif = body_is_notification(&body);
                                let mut upstream = TcpStream::connect(&target_addr).await.unwrap();
                                let forward = format!(
                                    "POST /mcp HTTP/1.1\r\nHost: {target_addr}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n"
                                );
                                upstream.write_all(forward.as_bytes()).await.unwrap();
                                upstream.write_all(&body).await.unwrap();
                                let mut resp = Vec::new();
                                upstream.read_to_end(&mut resp).await.unwrap();
                                if is_notif {
                                    let patched = String::from_utf8_lossy(&resp)
                                        .replace("Connection: close", "Connection: keep-alive\r\nProxy-Connection: keep-alive");
                                    let _ = client.write_all(patched.as_bytes()).await;
                                    // Keep waiting on this socket so a buggy reusing client hits the drop above.
                                } else {
                                    let _ = client.write_all(&resp).await;
                                    return;
                                }
                            }
                        });
                    }
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                }
            }
        });

        fn body_is_notification(body: &[u8]) -> bool {
            serde_json::from_slice::<Value>(body)
                .ok()
                .is_some_and(|v| v.get("method").and_then(Value::as_str) == Some("notifications/initialized"))
        }

        // Route 127.0.0.1 target via a synthetic hostname? No, reqwest bypasses only NO_PROXY;
        // clearing NO_PROXY lets HTTP_PROXY intercept 127.0.0.1 on Windows/Unix.
        for key in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            std::env::set_var(key, &proxy_url);
        }
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");

        let direct_res = probe_server(
            "direct-default",
            &json!({
                "enabled": true,
                "url": target.url,
                "headers": { "Authorization": format!("Bearer {{env:{}}}", target.env_key) },
                "startup_timeout_ms": 3000,
                "request_timeout_ms": 3000
            }),
            std::path::Path::new("."),
            false,
        )
        .await;
        assert_eq!(direct_res.status, McpProbeStatus::Connected, "{direct_res:?}");
        assert_eq!(proxy_hits.load(Ordering::SeqCst), 0, "default useProxy=false must bypass proxy");

        let proxy_res = probe_server(
            "via-proxy",
            &json!({
                "enabled": true,
                "url": target.url,
                "headers": { "Authorization": format!("Bearer {{env:{}}}", target.env_key) },
                "useProxy": true,
                "startup_timeout_ms": 3000,
                "request_timeout_ms": 3000
            }),
            std::path::Path::new("."),
            false,
        )
        .await;
        assert_eq!(proxy_res.status, McpProbeStatus::Connected, "{proxy_res:?}");
        assert!(
            proxy_hits.load(Ordering::SeqCst) >= 3,
            "useProxy=true must route all MCP handshake requests through proxy without reusing sockets"
        );

        proxy_task.abort();
    });
}

#[test]
fn map_probe_error_surfaces_safe_http_error_details() {
    let config = config_from_root(&json!({"mcpServers":{"test":{"url":"https://secret.example/mcp?token=abc"}}})).unwrap();
    let cfg = &config.servers["test"];
    let mut e = error("http_error", "MCP HTTP request failed (request); URL and headers withheld");
    e.details = json!({"phase":"request","kind":"request","ioKind":"ConnectionReset","osCode":10054});
    let (code, msg) = map_probe_error(&e, cfg, "list", &[]);
    assert_eq!(code, "http_error");
    assert!(msg.contains("request/request"), "{msg}");
    assert!(msg.contains("ConnectionReset"), "{msg}");
    assert!(msg.contains("os=10054"), "{msg}");
    assert!(!msg.contains("secret.example"), "{msg}");
    assert!(!msg.contains("abc"), "{msg}");
}

#[tokio::test]
async fn smart_http_preflight_notification_change_and_flaky_call_never_replay(){
    let mock=HttpFixture::new("smart_http_notification").await;
    let mut session=mock.session(1500);session.set_ctf_enabled(true);
    for _ in 0..3 {
        let out=run(&mut session,json!({"op":"call","server":"test","tool":"lookup"})).await;
        assert!(!out.is_error,"{}",value(&out));
    }
    assert_eq!(mock.count("initialize"),1);assert_eq!(mock.count("tools/list"),3);assert_eq!(mock.count("tools/call"),3);
    let changed=HttpFixture::new("smart_http_changed").await;
    let mut smart=changed.session(1500);smart.set_smart_discovery(true);
    assert!(!run(&mut smart,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"old"}})).await.is_error);
    let out=run(&mut smart,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"old"}})).await;
    assert_error(&out,"tool_changed");let v=value(&out);let revision=v["error"]["details"]["schemaRevision"].as_str().unwrap();
    assert_eq!(v["error"]["details"]["callSent"],false);assert_eq!(changed.count("tools/call"),1);
    let corrected=run(&mut smart,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":42},"schema_revision":revision})).await;
    assert!(!corrected.is_error,"{}",value(&corrected));assert_eq!(changed.count("tools/call"),2);
    let flaky=HttpFixture::new("list_flaky").await;
    let mut s=flaky.session(1000);s.set_ctf_enabled(true);
    let preflight=run(&mut s,json!({"op":"call","server":"test","tool":"lookup"})).await;
    assert!(preflight.is_error);assert_eq!(value(&preflight)["error"]["details"]["callSent"],false);
    assert_eq!(flaky.count("tools/call"),0);
    let disconnected=HttpFixture::new("call_disconnect").await;
    let mut s=disconnected.session(1000);s.set_ctf_enabled(true);
    let uncertain=run(&mut s,json!({"op":"call","server":"test","tool":"lookup"})).await;
    assert!(uncertain.is_error);assert_eq!(value(&uncertain)["error"]["details"]["callSent"],true);
    assert_eq!(disconnected.count("tools/call"),1);
}
