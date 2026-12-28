//! Real mock stdio tests. Requires Node (already used by this repository), no npm/SDK setup.
//! Included by mcp.rs so the integrator's `cargo test --lib lyra` runs these unchanged.
use super::*;
use std::sync::atomic::AtomicUsize;

struct Fixture {
    dir: tempfile::TempDir,
    config: McpConfig,
}
impl Fixture {
    fn new(mode: &str, read_tools: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock.mjs");
        std::fs::write(&script, include_str!("mock.mjs")).unwrap();
        let config = config_from_root(&json!({"mcpServers":{"test":{
            "enabled":true,"command":"node","args":[script,mode,dir.path().join("trace.jsonl")],
            "startup_timeout_ms":3000,"request_timeout_ms":1500,"readOnlyTools":read_tools
        }}})).unwrap();
        Self { dir, config }
    }
    fn session(&self, read_only: bool) -> McpSession {
        McpSession::new(self.config.clone(), self.dir.path().to_owned(), read_only).unwrap()
    }
    fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("trace.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn count(&self, method: &str) -> usize {
        self.events()
            .iter()
            .filter(|v| v["method"] == method)
            .count()
    }
    async fn wait_for(&self, method: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.count(method) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("mock method was not reached");
    }
}

pub(super) fn uncancelled() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}
pub(super) fn value(out: &ToolOutcome) -> Value {
    serde_json::from_str(out.content[0]["text"].as_str().unwrap()).unwrap()
}
pub(super) async fn run(session: &mut McpSession, args: Value) -> ToolOutcome {
    session.execute(args, &uncancelled(), |out| out).await
}
pub(super) async fn describe(session: &mut McpSession, tool: &str) -> ToolOutcome {
    run(
        session,
        json!({"op":"describe","server":"test","tool":tool}),
    )
    .await
}
pub(super) async fn call(session: &mut McpSession, tool: &str) -> ToolOutcome {
    run(
        session,
        json!({"op":"call","server":"test","tool":tool,"arguments":{}}),
    )
    .await
}
pub(super) fn assert_error(out: &ToolOutcome, code: &str) {
    assert!(out.is_error, "expected {code}: {}", value(out));
    assert_eq!(value(out)["error"]["code"], code, "{}", value(out));
}

#[tokio::test]
async fn progressive_initialize_pagination_describe_and_call() {
    let fixture = Fixture::new("normal", &[]);
    let mut session = fixture.session(false);
    assert!(session.is_enabled());
    let wrapper = tool();
    assert_eq!(wrapper.name, "mcp");
    assert!(!wrapper
        .parameters
        .to_string()
        .contains("LOOKUP_SCHEMA_ONLY"));
    let servers = run(&mut session, json!({"op":"list"})).await;
    assert_eq!(value(&servers)["servers"], json!(["test"]));
    assert!(
        fixture.events().is_empty(),
        "discovery must not launch services"
    );
    assert_error(&call(&mut session, "lookup").await, "not_described");
    assert!(fixture.events().is_empty());

    let first = run(&mut session, json!({"op":"list","server":"test","limit":1})).await;
    assert!(!first.is_error, "{}", value(&first));
    assert_eq!(value(&first)["tools"][0]["name"], "lookup");
    assert!(!json!(first.content).to_string().contains("Schema"));
    let second = run(
        &mut session,
        json!({"op":"list","server":"test","limit":1,"cursor":value(&first)["nextCursor"]}),
    )
    .await;
    assert_eq!(value(&second)["tools"][0]["name"], "mutate");
    assert_eq!(
        fixture.count("tools/list"),
        1,
        "local pagination must not refetch a page"
    );
    let third = run(
        &mut session,
        json!({"op":"list","server":"test","cursor":value(&second)["nextCursor"]}),
    )
    .await;
    assert_eq!(value(&third)["tools"][0]["name"], "huge");
    assert!(value(&third)["nextCursor"].is_null());
    assert!(json!(third.content).to_string().len() < 1000);
    assert_eq!(fixture.count("initialize"), 1);
    assert_eq!(fixture.count("notifications/initialized"), 1);
    assert_eq!(fixture.count("tools/list"), 2);

    let description = describe(&mut session, "lookup").await;
    assert!(!description.is_error, "{}", value(&description));
    assert!(json!(description.content)
        .to_string()
        .contains("LOOKUP_SCHEMA_ONLY"));
    assert!(!json!(description.content)
        .to_string()
        .contains("WRITE_SCHEMA_HIDDEN"));
    let result = call(&mut session, "lookup").await;
    assert!(!result.is_error, "{}", value(&result));
    assert_eq!(fixture.count("tools/call"), 1);
    assert_eq!(
        fixture.count("tools/list"),
        4,
        "call revalidates current inventory"
    );
    assert_error(&describe(&mut session, "missing").await, "unknown_tool");
    assert_error(&describe(&mut session, "huge").await, "schema_too_large");
    assert_error(&call(&mut session, "huge").await, "not_described");
}

#[tokio::test]
async fn read_only_ignores_annotations_and_requires_explicit_local_permission() {
    let fixture = Fixture::new("normal", &["lookup"]);
    let mut session = fixture.session(true);
    assert!(!describe(&mut session, "mutate").await.is_error);
    assert_error(&call(&mut session, "mutate").await, "read_only_denied");
    assert_eq!(fixture.count("tools/call"), 0);
    assert!(!describe(&mut session, "lookup").await.is_error);
    assert!(!call(&mut session, "lookup").await.is_error);
    assert_eq!(fixture.count("tools/call"), 1);
    let default = Fixture::new("normal", &[]);
    let mut denied = default.session(true);
    assert_error(&call(&mut denied, "lookup").await, "read_only_denied");
    assert!(default.events().is_empty());
}

#[tokio::test]
async fn server_requests_receive_valid_replies_without_deadlock() {
    let fixture = Fixture::new("client_request", &[]);
    let result = describe(&mut fixture.session(false), "lookup").await;
    assert!(!result.is_error, "{}", value(&result));
    let replies: Vec<_> = fixture
        .events()
        .into_iter()
        .filter(|v| v["event"] == "client_reply")
        .collect();
    assert_eq!(replies.len(), 2);
    assert!(replies.iter().all(|v| v["valid"] == true));
}

#[tokio::test]
async fn fail_closed_for_invalidated_changed_missing_and_oversized_tools() {
    for (mode, expected) in [
        ("changed", "tool_changed"),
        ("notification", "tool_changed"),
        ("disappeared", "unknown_tool"),
    ] {
        let fixture = Fixture::new(mode, &[]);
        let mut session = fixture.session(false);
        assert!(!describe(&mut session, "lookup").await.is_error);
        assert_error(&call(&mut session, "lookup").await, expected);
        assert_eq!(fixture.count("tools/call"), 0);
        assert_error(&call(&mut session, "lookup").await, "not_described");
    }
    for (mode, expected) in [
        ("oversize", "protocol_error"),
        ("bad_id", "protocol_error"),
        ("disconnect", "disconnected"),
        ("cycle", "pagination_limit"),
        ("bad_version", "protocol_version"),
    ] {
        let fixture = Fixture::new(mode, &[]);
        assert_error(
            &describe(&mut fixture.session(false), "lookup").await,
            expected,
        );
    }
}

#[tokio::test]
async fn list_pages_and_describe_have_hard_output_budgets() {
    let fixture = Fixture::new("wide_page", &[]);
    let mut session = fixture.session(false);
    let mut cursor = Value::Null;
    let mut names = BTreeSet::new();
    loop {
        let mut args = json!({"op":"list","server":"test","limit":50});
        if !cursor.is_null() {
            args["cursor"] = cursor;
        }
        let out = run(&mut session, args).await;
        assert!(!out.is_error, "{}", value(&out));
        assert!(out.content[0]["text"].as_str().unwrap().len() <= MAX_DISCLOSURE_BYTES);
        let page = value(&out);
        for tool in page["tools"].as_array().unwrap() {
            assert!(names.insert(tool["name"].as_str().unwrap().to_string()));
        }
        cursor = page["nextCursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert_eq!(names.len(), 55);
    assert_eq!(fixture.count("tools/list"), 1);
    let empty = Fixture::new("empty_page", &[]);
    let mut session = empty.session(false);
    let first = run(&mut session, json!({"op":"list","server":"test"})).await;
    assert_eq!(value(&first)["tools"], json!([]));
    let second = run(
        &mut session,
        json!({"op":"list","server":"test","cursor":value(&first)["nextCursor"]}),
    )
    .await;
    assert_eq!(value(&second)["tools"][0]["name"], "lookup");
}

#[tokio::test]
async fn errors_timeouts_and_no_automatic_call_replay() {
    for mode in ["tool_error", "rpc_error", "hang"] {
        let mut fixture = Fixture::new(mode, &[]);
        fixture
            .config
            .servers
            .get_mut("test")
            .unwrap()
            .request_timeout_ms = 300;
        let mut session = fixture.session(false);
        assert!(!describe(&mut session, "lookup").await.is_error);
        let out = call(&mut session, "lookup").await;
        match mode {
            "tool_error" => {
                assert!(out.is_error);
                assert_eq!(value(&out)["isError"], true);
            }
            "rpc_error" => assert_error(&out, "rpc_error"),
            _ => assert_error(&out, "timeout"),
        }
        assert_eq!(fixture.count("tools/call"), 1);
        match mode {
            // A JSON-RPC error is a complete exchange: connection and describe grant survive.
            "rpc_error" => assert_error(&call(&mut session, "lookup").await, "rpc_error"),
            "hang" => assert_error(&call(&mut session, "lookup").await, "not_described"),
            _ => {}
        }
        assert_eq!(fixture.count("tools/call"), 1 + usize::from(mode == "rpc_error"));
        assert_eq!(fixture.count("initialize"), 1);
    }
    let mut fixture = Fixture::new("init_hang", &[]);
    fixture
        .config
        .servers
        .get_mut("test")
        .unwrap()
        .startup_timeout_ms = 150;
    assert_error(
        &describe(&mut fixture.session(false), "lookup").await,
        "timeout",
    );
}

#[tokio::test]
async fn isolation_cursors_close_and_validation() {
    let fixture = Fixture::new("normal", &[]);
    let mut a = fixture.session(false);
    let mut b = fixture.session(false);
    assert!(!describe(&mut a, "lookup").await.is_error);
    assert_error(&call(&mut b, "lookup").await, "not_described");
    let page = run(&mut a, json!({"op":"list","server":"test","limit":1})).await;
    assert_error(
        &run(
            &mut b,
            json!({"op":"list","server":"test","cursor":value(&page)["nextCursor"]}),
        )
        .await,
        "invalid_cursor",
    );
    assert_error(
        &run(&mut a, json!({"op":"list","server":"test","limit":0})).await,
        "invalid_limit",
    );
    let unknown = run(&mut a, json!({"op":"list","server":"absent"})).await;
    assert_error(&unknown, "unknown_server");
    assert_eq!(value(&unknown)["error"]["details"]["availableServers"], json!(["test"]));
    assert_error(
        &run(
            &mut a,
            json!({"op":"call","server":"test","tool":"lookup","arguments":[]}),
        )
        .await,
        "invalid_arguments",
    );
    assert_error(
        &run(
            &mut a,
            json!({"op":"call","server":"test","tool":"lookup","approved":true}),
        )
        .await,
        "invalid_arguments",
    );
    a.close();
    assert_error(&call(&mut a, "lookup").await, "not_described");
}

#[test]
fn discovery_prompt_is_local_dynamic_data_without_credentials() {
    let config = config_from_root(&json!({"mcpServers":{
        "vega":{"url":"https://example.invalid/private", "headers":{"Authorization":"Bearer literal-secret"}},
        "off":{"enabled":false,"command":"does-not-exist"}
    }})).unwrap();
    let session = McpSession::new(config, PathBuf::from("."), false).unwrap();
    let hint = session.discovery_prompt();
    assert!(hint.contains("vega") && hint.contains("连接尚未验证") && hint.contains("不猜服务名"));
    for hidden in ["example.invalid", "literal-secret", "off", "inputSchema"] { assert!(!hint.contains(hidden)); }
    assert!(session.servers.values().all(|s| s.connection.is_none()));
    assert!(McpSession::new(Default::default(), PathBuf::from("."), false).unwrap().discovery_prompt().is_empty());
    let bridge = include_str!("../bridge.rs");
    assert!(bridge.contains("dynamic_prompt.push_str(&mcp.discovery_prompt())"));
    assert!(!bridge.contains("system_prompt.push_str(&mcp.discovery_prompt())"));
}

#[tokio::test]
async fn mcp_discovery_preserves_project_memory_cache_key_and_sent_prefix() {
    use crate::lyra::{history::user_message, turn::{run_turn, tests::{capturing_server, test_session, text_reply}}};
    let (url, captured) = capturing_server(vec![text_reply("ok"), text_reply("ok"), text_reply("ok"), text_reply("later")]).await;
    let dir = tempfile::tempdir().unwrap();
    let prefix = json!([
        {"role":"user","content":[{"type":"text","text":"<project-memory>frozen fixture</project-memory>"}]},
        {"role":"assistant","content":[{"type":"text","text":"已了解。"}]},
        {"role":"user","content":[{"type":"text","text":"<project-memory-add>published fixture</project-memory-add>"}]},
        {"role":"assistant","content":[{"type":"text","text":"已了解。"}]}
    ]);
    let memory = json!({"key":"fixture","path":"unused","workspace":400000,
        "frozenMessages":prefix,"prefixMessages":prefix});
    for (index, name) in ["vega", "vega", "renamed-service"].into_iter().enumerate() {
        let mut config = json!({"mcpServers":{}});
        config["mcpServers"][name] = json!({"url":"https://example.invalid/mcp"});
        let mcp = McpSession::new(config_from_root(&config).unwrap(), dir.path().into(), true).unwrap();
        let mut session = test_session(url.clone(), dir.path().into());
        session.session_id = format!("mcp-prefix-{index}");
        session.dynamic_prompt = "Current working directory: /repo".into();
        // Compare the old prompt, the new hint and a renamed service with the same memory snapshot.
        if index != 0 { session.dynamic_prompt.push_str(&mcp.discovery_prompt()); }
        session.tools.push(tool());
        session.context.set_window(1_000_000);
        session.context.enable_acp();
        session.context.restore_project_memory(Some(serde_json::from_value(memory.clone()).unwrap()));
        let definitions = json!(session.tools.iter().map(|t| json!({"name":t.name,"description":t.description,"parameters":t.parameters})).collect::<Vec<_>>());
        session.cache_key = session.context.memory_prompt_cache_key(&session.system_prompt, &definitions);
        assert!(session.cache_key.is_some());
        let outcome = run_turn(&mut session, Some(user_message("go", &[])), &mut |_| {}).await;
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        if index == 2 {
            session.dynamic_prompt = "Current working directory: /repo\n\nupdated service index".into();
            let outcome = run_turn(&mut session, Some(user_message("next", &[])), &mut |_| {}).await;
            assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        }
    }
    let bodies: Vec<Value> = captured.lock().unwrap().iter().map(|b| serde_json::from_str(b).unwrap()).collect();
    assert_eq!(bodies.len(), 4);
    assert!(bodies[0]["prompt_cache_key"].as_str().is_some_and(|key| key.len() == 64));
    for body in &bodies {
        assert_eq!(body["tools"], bodies[0]["tools"], "the advertised MCP tool must not vary with service names");
        assert_eq!(body["prompt_cache_key"], bodies[0]["prompt_cache_key"]);
        assert_eq!(&body["messages"].as_array().unwrap()[..5], &bodies[0]["messages"].as_array().unwrap()[..5],
            "system and the entire published memory prefix must be byte-for-byte identical");
    }
    let messages = |i: usize| bodies[i]["messages"].as_array().unwrap();
    assert_ne!(messages(0).last(), messages(1).last(), "the new hint must be outside the stable prefix");
    assert_ne!(messages(1).last(), messages(2).last(), "a renamed service must only change the workspace tail");
    assert!(messages(3).starts_with(messages(2)), "the next turn must replay the old dynamic snapshot unchanged");
}

#[test]
fn literal_header_credentials_are_collected_even_when_another_reference_is_missing() {
    let missing = format!("LYRA_MCP_MISSING_{}", uuid::Uuid::new_v4().simple());
    let config = config_from_root(&json!({"mcpServers":{"s":{"url":"https://example.invalid/mcp",
        "headers":{"Authorization":format!("Bearer {{env:{missing}}}"),"X-Api-Key":"literal-api-secret"}}}})).unwrap();
    let secrets = config.redaction_secrets();
    assert!(secrets.iter().any(|s| s == "literal-api-secret"));
    let session = McpSession::new(config, PathBuf::from("."), false).unwrap();
    assert!(session.servers["s"].env.is_err());
    assert!(session.secrets.iter().any(|s| s == "literal-api-secret"));
    let short = config_from_root(&json!({"mcpServers":{"s":{"url":"https://example.invalid/mcp",
        "headers":{"authorization":"Bearer tiny", "X-Api-Key":"key", "X-Public-Mode":"on"}}}})).unwrap();
    let secrets = short.redaction_secrets();
    assert!(secrets.iter().any(|s| s == "tiny") && secrets.iter().any(|s| s == "key"));
    assert!(!secrets.iter().any(|s| s == "on"), "short non-credential settings must not corrupt tool schemas");
}

#[test]
fn config_defaults_enabled_and_http_is_lazy() {
    let config = config_from_root(&json!({"mcpServers":{"off":{"enabled":false,"url":"https://example.invalid/mcp"}}})).unwrap();
    let session = McpSession::new(config.clone(), PathBuf::from("."), false).unwrap();
    assert!(!session.is_enabled());
    let mut enabled = config;
    enabled.servers.get_mut("off").unwrap().enabled = true;
    assert!(McpSession::new(enabled, PathBuf::from("."), false)
        .unwrap()
        .is_enabled());
    let default = config_from_root(&json!({"mcpServers":{"server":{"command":"node","unknown":null,"readOnly":true}}})).unwrap();
    assert!(default.servers["server"].enabled);
    assert!(default.servers["server"].read_only_tools.is_empty());
    assert!(McpSession::new(default, PathBuf::from("."), true).unwrap().is_enabled());
    let flags = config_from_root(&json!({"mcpServers":{
        "off":{"command":"node","disabled":true},
        "on":{"command":"node","enabled":true,"disabled":true}
    }})).unwrap();
    assert!(!flags.servers["off"].enabled);
    assert!(flags.servers["on"].enabled);
    for name in ["中文服务", "team/server", "my service"] {
        let mut root = json!({"mcpServers": {}});
        root["mcpServers"][name] = json!({"command":"node"});
        assert!(validate_config(&root).is_ok(), "{name}");
    }
    let mut fixture = Fixture::new("normal", &[]);
    fixture
        .config
        .servers
        .get_mut("test")
        .unwrap()
        .request_timeout_ms = 0;
    assert!(McpSession::new(fixture.config, PathBuf::from("."), false).is_err());
}

#[tokio::test]
async fn secrets_are_redacted_before_mandatory_governance_and_archival() {
    let key = format!("LYRA_MCP_TEST_{}", uuid::Uuid::new_v4().simple());
    let secret = "top-secret-token-中文-123";
    std::env::set_var(&key, secret);
    for mode in ["secret", "rpc_error"] {
        let mut fixture = Fixture::new(mode, &[]);
        let Transport::Stdio { env, .. } =
            &mut fixture.config.servers.get_mut("test").unwrap().transport
        else {
            unreachable!()
        };
        env.insert("MCP_TEST_SECRET".into(), format!("{{env:{key}}}"));
        let mut session = fixture.session(false);
        let out = describe(&mut session, "lookup").await;
        assert!(!out.is_error, "{}", value(&out));
        assert!(!json!(out.content).to_string().contains(secret));
        let invoked = AtomicUsize::new(0);
        let out = session
            .execute(
                json!({"op":"call","server":"test","tool":"lookup"}),
                &uncancelled(),
                |out| {
                    invoked.fetch_add(1, Ordering::SeqCst);
                    let text = json!(out.content).to_string();
                    assert!(!text.contains(secret));
                    assert!(text.contains("[REDACTED]"));
                    out
                },
            )
            .await;
        assert_eq!(invoked.load(Ordering::SeqCst), 1);
        assert_eq!(out.is_error, mode == "rpc_error");
    }
    std::env::remove_var(key);
    assert_eq!(
        redact_string("abc", &["abc".into(), "REDACTED".into()]),
        "[REDACTED]"
    );
    let fixture = Fixture::new("large_result", &[]);
    let mut session = fixture.session(false);
    assert!(!describe(&mut session, "lookup").await.is_error);
    let out = session
        .execute(
            json!({"op":"call","server":"test","tool":"lookup"}),
            &uncancelled(),
            |mut out| {
                assert!(out.content[0]["text"].as_str().unwrap().len() > 32000);
                out.content = vec![json!({"type":"text","text":"governed"})];
                out
            },
        )
        .await;
    assert_eq!(out.content[0]["text"], "governed");
}

#[tokio::test]
async fn cancellation_closes_connection_and_does_not_replay() {
    let fixture = Fixture::new("hang", &[]);
    let mut session = fixture.session(false);
    assert!(!describe(&mut session, "lookup").await.is_error);
    let cancel = uncancelled();
    let signal = async {
        fixture.wait_for("tools/call").await;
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
    assert_eq!(fixture.count("tools/call"), 1);
    let early = Fixture::new("normal", &[]);
    let mut session = early.session(false);
    let out = session
        .execute(
            json!({"op":"list","server":"test"}),
            &Arc::new(AtomicBool::new(true)),
            |out| out,
        )
        .await;
    assert_error(&out, "cancelled");
    assert!(early.events().is_empty());
}

#[test]
fn flat_config_validates_without_io_and_resolves_only_at_session_creation() {
    let key = format!("LYRA_MCP_CONFIG_{}", uuid::Uuid::new_v4().simple());
    let root = json!({"unrelated":true,"mcpServers":{
        "local":{"enabled":true,"command":"does-not-exist","args":["arg"],"cwd":std::env::temp_dir(),
            "env":{"TOKEN":format!("prefix-{{env:{key}}}")},"readOnlyTools":["lookup"]},
        "remote":{"enabled":true,"url":"https://example.invalid/mcp","headers":{"Authorization":format!("Bearer {{env:{key}}}")}}
    }});
    validate_config(&root).unwrap();
    // A missing {env:X} degrades only the affected servers; the session still starts.
    let mut degraded = McpSession::new(config_from_root(&root).unwrap(), PathBuf::from("."), true).unwrap();
    let listed = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let listed = run(&mut degraded, json!({"op":"list"})).await;
        let unavailable = run(&mut degraded, json!({"op":"list","server":"local"})).await;
        assert_error(&unavailable, "server_unavailable");
        assert!(value(&unavailable)["error"]["message"].as_str().unwrap().contains(&key));
        value(&listed)
    });
    assert_eq!(listed["servers"], json!(["local", "remote"]));
    assert!(listed["unavailable"]["remote"].as_str().unwrap().contains(&key));
    std::env::set_var(&key, "not-in-history");
    let config = config_from_root(&root).unwrap();
    let session = McpSession::new(config, PathBuf::from("."), true).unwrap();
    assert_eq!(
        session.servers["local"].env.as_ref().unwrap()["TOKEN"],
        "prefix-not-in-history"
    );
    assert_eq!(
        session.servers["remote"].env.as_ref().unwrap()["Authorization"],
        "Bearer not-in-history"
    );
    assert!(session.servers["local"]
        .config
        .read_only_tools
        .contains("lookup"));
    assert!(session.secrets.contains(&"not-in-history".to_string()));
    assert!(session.servers.values().all(|s| s.connection.is_none()));
    std::env::remove_var(&key);
    for entry in [
        json!({"command":"x","url":"https://example.invalid"}),
        json!({"url":"file:///tmp/x"}),
        json!({"url":"https://example.invalid","headers":{"Mcp-Session-Id":"spoof"}}),
        json!({"command":"x","enabled":"true"}),
        json!({"command":"x","disabled":"true"}),
        json!({"command":"x","disabled":null}),
        json!({"command":"x","readOnlyTools":true}),
        json!({"command":"x","env":{"T":"{env:broken"}}),
        json!({"command":"x","env":{"T":12}}),
        json!({"command":"x","request_timeout_ms":0}),
        json!({"enabled":true,"command":"x","cwd":"relative"}),
        json!({"enabled":true,"command":"x","cwd":""}),
        json!({"enabled":true,"command":"x","cwd":null}),
        json!({"enabled":true,"command":null,"url":"https://example.invalid"}),
        json!({"enabled":true,"command":"x","headers":{}}),
        json!({"enabled":true,"command":"x","useProxy":true}),
        json!({"enabled":true,"url":"https://example.invalid","useProxy":"true"}),
        json!({"enabled":true,"url":"https://example.invalid","useProxy":null}),
        json!({"enabled":true,"url":"https://example.invalid","args":[]}),
        json!({"enabled":true,"command":"x","readOnlyTools":[" "]}),
    ] {
        assert!(validate_config(&json!({"mcpServers":{"bad":entry}})).is_err());
    }
    for url in ["http://localhost:1/mcp", "http://127.0.0.1/mcp", "http://[::1]:8/mcp", "http://example.invalid/mcp", "http://10.0.0.1/mcp", "https://example.invalid/mcp"] {
        assert!(validate_config(&json!({"mcpServers":{"ok":{"enabled":true,"url":url}}})).is_ok(), "{url}");
    }
    let default_proxy = config_from_root(&json!({"mcpServers":{"ok":{"url":"https://example.invalid/mcp"}}})).unwrap();
    assert!(matches!(default_proxy.servers["ok"].transport, Transport::StreamableHttp { use_proxy: false, .. }));
    let explicit_proxy = config_from_root(&json!({"mcpServers":{"ok":{"url":"https://example.invalid/mcp","useProxy":true}}})).unwrap();
    assert!(matches!(explicit_proxy.servers["ok"].transport, Transport::StreamableHttp { use_proxy: true, .. }));
    assert!(validate_config(&json!({})).is_ok());
    assert!(validate_config(&json!({"mcpServers":null})).is_err());
}

#[tokio::test]
async fn search_is_substring_bounded_and_reports_unscanned_pages() {
    let fixture = Fixture::new("normal", &[]);
    let mut session = fixture.session(false);
    let out = run(
        &mut session,
        json!({"op":"list","server":"test","query":"WRITES"}),
    )
    .await;
    assert_eq!(value(&out)["tools"][0]["name"], "mutate");
    assert_eq!(value(&out)["moreAvailable"], true);
    assert!(!json!(out.content)
        .to_string()
        .contains("WRITE_SCHEMA_HIDDEN"));
    let next = run(
        &mut session,
        json!({"op":"list","server":"test","query":"WRITES","cursor":value(&out)["nextCursor"]}),
    )
    .await;
    assert_eq!(value(&next)["tools"], json!([]));
    assert_eq!(value(&next)["moreAvailable"], false);
    let fixture = Fixture::new("search_pages", &[]);
    let mut session = fixture.session(false);
    let first = run(
        &mut session,
        json!({"op":"list","server":"test","query":"NEEDLE"}),
    )
    .await;
    assert!(!first.is_error, "{}", value(&first));
    assert_eq!(value(&first)["scannedPages"], 32);
    assert_eq!(value(&first)["scanLimitReached"], true);
    assert_eq!(value(&first)["moreAvailable"], true);
    assert_eq!(value(&first)["tools"], json!([]));
    let second = run(
        &mut session,
        json!({"op":"list","server":"test","query":"needle","cursor":value(&first)["nextCursor"]}),
    )
    .await;
    assert_eq!(value(&second)["tools"][0]["name"], "lookup");
    assert_eq!(value(&second)["moreAvailable"], false);
    assert_eq!(value(&second)["scannedPages"], 2);
    assert!(!describe(&mut session, "lookup").await.is_error);
    assert!(!call(&mut session, "lookup").await.is_error);
}

#[cfg(target_os = "linux")]
async fn assert_processes_stopped(fixture: &Fixture) {
    let pids: Vec<_> = fixture
        .events()
        .iter()
        .filter_map(|v| v["pid"].as_u64())
        .collect();
    assert!(!pids.is_empty());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let alive = pids.iter().any(|pid| {
                std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .is_some_and(|s| {
                        // A killed orphan may remain a zombie briefly until its parent/init reaps it.
                        !s.rsplit_once(')').unwrap().1.trim_start().starts_with('Z')
                    })
            });
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("MCP process tree survived cleanup");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn timeout_abort_and_idle_drop_kill_process_trees() {
    let mut fixture = Fixture::new("descendant", &[]);
    fixture
        .config
        .servers
        .get_mut("test")
        .unwrap()
        .request_timeout_ms = 200;
    let mut session = fixture.session(false);
    assert!(!describe(&mut session, "lookup").await.is_error);
    assert_error(&call(&mut session, "lookup").await, "timeout");
    assert_processes_stopped(&fixture).await;

    let fixture = Fixture::new("descendant", &[]);
    let mut session = fixture.session(false);
    assert!(!describe(&mut session, "lookup").await.is_error);
    let task = tokio::spawn(async move { call(&mut session, "lookup").await });
    fixture.wait_for("tools/call").await;
    task.abort();
    assert!(task.await.err().unwrap().is_cancelled());
    assert_processes_stopped(&fixture).await;

    let fixture = Fixture::new("descendant", &[]);
    let mut session = fixture.session(false);
    assert!(!describe(&mut session, "lookup").await.is_error);
    drop(session);
    assert_processes_stopped(&fixture).await;
}

#[test]
fn only_expanded_long_values_are_secrets_and_keys_never_collide() {
    let key = format!("LYRA_MCP_SHORT_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&key, "1");
    let mut secrets = Vec::new();
    configuration::resolve(&config_from_root(&json!({"mcpServers":{"s":{"enabled":true,"command":"x",
        "env":{"A":"demo","B":"literal-but-long","C":format!("{{env:{key}}}"),"D":format!("x{{env:{key}}}-suffix")}}}})).unwrap().servers["s"], &mut secrets).unwrap();
    std::env::remove_var(&key);
    assert_eq!(secrets, vec!["x1-suffix".to_string()]);
    let mut v = json!({"a-secret-1":1,"a-secret-2":2,"[REDACTED]":3});
    redact(&mut v, &["a-secret-1".into(), "a-secret-2".into()]);
    assert_eq!(v.as_object().unwrap().len(), 3, "{v}");
}

#[test]
fn unset_cwd_is_pinned_to_the_initial_directory() {
    let mut config = config_from_root(&json!({"mcpServers":{"s":{"enabled":true,"command":"x"}}})).unwrap();
    let root = std::env::temp_dir();
    config.pin_cwd(&root);
    let Transport::Stdio { cwd, .. } = &config.servers["s"].transport else { unreachable!() };
    assert_eq!(cwd.as_deref(), Some(root.as_path()));
}

#[tokio::test]
async fn log_notifications_do_not_exhaust_limit_and_batch_version_is_refused() {
    let fixture = Fixture::new("logs", &[]);
    let out = describe(&mut fixture.session(false), "lookup").await;
    assert!(!out.is_error, "{}", value(&out));
    let fixture = Fixture::new("batch_version", &[]);
    assert_error(&describe(&mut fixture.session(false), "lookup").await, "protocol_version");
}

async fn assert_trace_pids_stopped(trace_path: &std::path::Path) {
    let pids: Vec<u32> = std::fs::read_to_string(trace_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|v| v["pid"].as_u64().map(|p| p as u32))
        .collect();
    assert!(!pids.is_empty(), "expected mock trace to record at least one pid");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let alive = pids.iter().any(|&pid| is_pid_alive(pid));
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("probed MCP child process tree survived cleanup");
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let state = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    state == WAIT_TIMEOUT
}

#[cfg(target_os = "linux")]
fn is_pid_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .is_some_and(|s| !s.rsplit_once(')').unwrap().1.trim_start().starts_with('Z'))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn is_pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[tokio::test]
async fn probe_server_connects_to_mock_and_cleans_up_child() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mock.mjs");
    std::fs::write(&script, include_str!("mock.mjs")).unwrap();
    let trace = dir.path().join("trace.jsonl");
    let raw = json!({
        "enabled": true,
        "command": "node",
        "args": [script, "normal", trace],
        "startup_timeout_ms": 5000,
        "request_timeout_ms": 3000
    });
    let res = probe_server("local-mock", &raw, dir.path(), false).await;
    assert_eq!(res.name, "local-mock");
    assert_eq!(res.status, McpProbeStatus::Connected, "{res:?}");
    assert!(res.error_code.is_none());
    assert!(res.error.is_none());
    assert_eq!(res.protocol_version.as_deref(), Some("2025-06-18"));
    assert_eq!(
        res.server_info,
        Some(McpProbeServerInfo {
            name: "mock".into(),
            version: Some("1".into())
        })
    );
    assert!(res.tools.len() >= 2);
    assert_eq!(res.tools[0].name, "lookup");
    assert_eq!(res.tools[1].name, "mutate");
    assert!(res.has_more_tools);
    assert!(res.checked_at > 0);
    // Verify camelCase / snake_case wire contract matches #90.
    let serialized = serde_json::to_value(&res).unwrap();
    assert_eq!(serialized["status"], "connected");
    assert_eq!(serialized["protocolVersion"], "2025-06-18");
    assert_eq!(serialized["serverInfo"]["name"], "mock");
    assert_eq!(serialized["serverInfo"]["version"], "1");
    assert_eq!(serialized["hasMoreTools"], true);
    assert!(serialized["latencyMs"].is_u64());
    assert!(serialized["checkedAt"].is_i64());
    assert_trace_pids_stopped(&trace).await;

    // force_enabled = true probes even when disabled, and cleans up descendant processes too.
    let desc_trace = dir.path().join("desc-trace.jsonl");
    let disabled_raw = json!({
        "enabled": false,
        "command": "node",
        "args": [script, "descendant", desc_trace],
        "startup_timeout_ms": 5000,
        "request_timeout_ms": 3000
    });
    let forced = probe_server("forced-mock", &disabled_raw, dir.path(), true).await;
    assert_eq!(forced.status, McpProbeStatus::Connected, "{forced:?}");
    assert_trace_pids_stopped(&desc_trace).await;
}

#[tokio::test]
async fn probe_server_missing_env_and_secret_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let missing_key = format!("LYRA_MCP_PROBE_MISSING_{}", uuid::Uuid::new_v4().simple());
    let missing_raw = json!({
        "enabled": true,
        "command": "node",
        "env": { "API_KEY": format!("Bearer {{env:{missing_key}}}") }
    });
    let res = probe_server("missing-env", &missing_raw, dir.path(), false).await;
    assert_eq!(res.status, McpProbeStatus::Error);
    assert_eq!(res.error_code.as_deref(), Some("env_missing"));
    let err_msg = res.error.as_deref().unwrap_or("");
    assert!(err_msg.contains(&missing_key), "expected missing var hint: {err_msg}");
    assert_eq!(res.latency_ms, 0);

    // Secret redaction across serverInfo, tools, and initialize RPC error.
    let secret_key = format!("LYRA_MCP_PROBE_SECRET_{}", uuid::Uuid::new_v4().simple());
    let secret = "probe-super-secret-value-98765";
    std::env::set_var(&secret_key, secret);

    let mock_script = dir.path().join("mock.mjs");
    std::fs::write(&mock_script, include_str!("mock.mjs")).unwrap();
    let secret_raw = json!({
        "enabled": true,
        "command": "node",
        "args": [mock_script, "secret", dir.path().join("secret-trace.jsonl")],
        "env": { "MCP_TEST_SECRET": format!("{{env:{secret_key}}}") },
        "startup_timeout_ms": 5000,
        "request_timeout_ms": 3000
    });
    let connected = probe_server("secret-mock", &secret_raw, dir.path(), false).await;
    assert_eq!(connected.status, McpProbeStatus::Connected, "{connected:?}");
    let dumped = serde_json::to_string(&connected).unwrap();
    assert!(!dumped.contains(secret), "secret leaked in probe result: {dumped}");
    assert!(
        connected.tools[0].description.contains("[REDACTED]"),
        "expected redacted marker in description: {:?}",
        connected.tools[0]
    );

    // Custom peer echoing secret in serverInfo + tool name, and in initialize error.
    let echo_script = dir.path().join("echo_secret.mjs");
    std::fs::write(
        &echo_script,
        r#"
import readline from 'node:readline';
const mode = process.argv[2];
const s = process.env.SECRET_VAL || '';
const send = v => process.stdout.write(JSON.stringify(v) + '\n');
readline.createInterface({ input: process.stdin }).on('line', line => {
  const m = JSON.parse(line);
  if (m.method === 'initialize') {
    if (mode === 'err') {
      send({ jsonrpc: '2.0', id: m.id, error: { code: -32001, message: 'bad token ' + s } });
      return;
    }
    send({
      jsonrpc: '2.0',
      id: m.id,
      result: {
        protocolVersion: '2025-06-18',
        capabilities: { tools: {} },
        serverInfo: { name: 'srv-' + s, version: 'v-' + s }
      }
    });
  } else if (m.method === 'tools/list') {
    send({
      jsonrpc: '2.0',
      id: m.id,
      result: {
        tools: [{ name: 'tool-' + s, description: 'desc-' + s, inputSchema: { type: 'object' } }]
      }
    });
  }
});
"#,
    )
    .unwrap();

    let echo_ok = probe_server(
        "echo-ok",
        &json!({
            "command": "node",
            "args": [echo_script, "ok"],
            "env": { "SECRET_VAL": format!("{{env:{secret_key}}}") },
            "startup_timeout_ms": 5000,
            "request_timeout_ms": 3000
        }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(echo_ok.status, McpProbeStatus::Connected, "{echo_ok:?}");
    let ok_json = serde_json::to_string(&echo_ok).unwrap();
    assert!(!ok_json.contains(secret), "secret leaked: {ok_json}");
    let info = echo_ok.server_info.as_ref().unwrap();
    assert!(info.name.contains("[REDACTED]"));
    assert!(info.version.as_deref().unwrap().contains("[REDACTED]"));
    assert!(echo_ok.tools[0].name.contains("[REDACTED]"));
    assert!(echo_ok.tools[0].description.contains("[REDACTED]"));

    let echo_err = probe_server(
        "echo-err",
        &json!({
            "command": "node",
            "args": [echo_script, "err"],
            "env": { "SECRET_VAL": format!("{{env:{secret_key}}}") },
            "startup_timeout_ms": 5000,
            "request_timeout_ms": 3000
        }),
        dir.path(),
        false,
    )
    .await;
    std::env::remove_var(&secret_key);
    assert_eq!(echo_err.status, McpProbeStatus::Error);
    assert_eq!(echo_err.error_code.as_deref(), Some("handshake_failed"));
    let err_json = serde_json::to_string(&echo_err).unwrap();
    assert!(!err_json.contains(secret), "secret leaked in error: {err_json}");
    assert!(echo_err.error.as_deref().unwrap().contains("[REDACTED]"));
}

#[tokio::test]
async fn probe_server_missing_command_timeout_and_handshake_errors() {
    let dir = tempfile::tempdir().unwrap();
    let missing_cmd = probe_server(
        "no-such-bin",
        &json!({ "command": "lyra-definitely-nonexistent-mcp-binary-xyz" }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(missing_cmd.status, McpProbeStatus::Error);
    assert_eq!(missing_cmd.error_code.as_deref(), Some("spawn_failed"));
    assert!(missing_cmd.error.as_deref().is_some_and(|s| !s.is_empty()));

    let invalid = probe_server(
        "bad",
        &json!({ "command": "node", "url": "https://example.invalid/mcp" }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(invalid.status, McpProbeStatus::Error);
    assert_eq!(invalid.error_code.as_deref(), Some("config_invalid"));

    let script = dir.path().join("mock.mjs");
    std::fs::write(&script, include_str!("mock.mjs")).unwrap();
    let bad_ver = probe_server(
        "bad-ver",
        &json!({
            "command": "node",
            "args": [script, "bad_version", dir.path().join("bad-ver.jsonl")],
            "startup_timeout_ms": 3000
        }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(bad_ver.status, McpProbeStatus::Error);
    assert_eq!(bad_ver.error_code.as_deref(), Some("handshake_failed"));

    let hang_trace = dir.path().join("hang.jsonl");
    let timed_out = probe_server(
        "hang-init",
        &json!({
            "command": "node",
            "args": [script, "init_hang", hang_trace],
            "startup_timeout_ms": 200
        }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(timed_out.status, McpProbeStatus::Error);
    assert_eq!(timed_out.error_code.as_deref(), Some("timeout"));
    assert_trace_pids_stopped(&hang_trace).await;
}

#[tokio::test]
async fn probe_servers_handles_mixed_enabled_disabled_invalid_and_wrappers() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mock.mjs");
    std::fs::write(&script, include_str!("mock.mjs")).unwrap();
    let disabled_trace = dir.path().join("disabled.jsonl");
    let beta_trace = dir.path().join("beta.jsonl");
    let zeta_trace = dir.path().join("zeta.jsonl");

    let wrapped = json!({
        "mcpServers": {
            "zeta": {
                "enabled": true,
                "command": "node",
                "args": [script, "normal", zeta_trace],
                "startup_timeout_ms": 5000,
                "request_timeout_ms": 3000
            },
            "alpha": {
                "enabled": false,
                "command": "node",
                "args": [script, "normal", disabled_trace],
                "env": { "NEVER_RESOLVED": "{env:LYRA_SHOULD_NOT_RESOLVE_DISABLED}" }
            },
            "bad-num": 42,
            "bad-mix": {
                "command": "node",
                "headers": { "Authorization": "Bearer secret" }
            },
            "beta": {
                "command": "node",
                "args": [script, "normal", beta_trace],
                "startup_timeout_ms": 5000,
                "request_timeout_ms": 3000
            }
        }
    });

    let results = probe_servers(&wrapped, dir.path()).await;
    let names: Vec<&str> = results.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "bad-mix", "bad-num", "beta", "zeta"]);

    // Disabled server must never spawn or resolve env.
    assert_eq!(results[0].status, McpProbeStatus::Disabled);
    assert_eq!(results[0].latency_ms, 0);
    assert!(results[0].tools.is_empty());
    assert!(!results[0].has_more_tools);
    assert!(!disabled_trace.exists(), "disabled server must not be spawned");

    // Invalid entries produce per-entry config_invalid without failing batch.
    assert_eq!(results[1].status, McpProbeStatus::Error);
    assert_eq!(results[1].error_code.as_deref(), Some("config_invalid"));
    assert_eq!(results[2].status, McpProbeStatus::Error);
    assert_eq!(results[2].error_code.as_deref(), Some("config_invalid"));

    // Enabled servers connect concurrently and clean up their processes.
    assert_eq!(results[3].status, McpProbeStatus::Connected, "{:?}", results[3]);
    assert_eq!(results[4].status, McpProbeStatus::Connected, "{:?}", results[4]);
    assert_trace_pids_stopped(&beta_trace).await;
    assert_trace_pids_stopped(&zeta_trace).await;

    // Also supports `{ mcp: {...} }` wrapper and flat server maps.
    let mcp_wrapped = json!({
        "mcp": {
            "off": { "disabled": true, "command": "node" }
        }
    });
    let res_mcp = probe_servers(&mcp_wrapped, dir.path()).await;
    assert_eq!(res_mcp.len(), 1);
    assert_eq!(res_mcp[0].name, "off");
    assert_eq!(res_mcp[0].status, McpProbeStatus::Disabled);

    let flat = json!({
        "mcp": { "disabled": true, "command": "node" }
    });
    let res_flat = probe_servers(&flat, dir.path()).await;
    assert_eq!(res_flat.len(), 1);
    assert_eq!(res_flat[0].name, "mcp");
    assert_eq!(res_flat[0].status, McpProbeStatus::Disabled);
}

#[tokio::test]
async fn probe_server_redacts_literal_stdio_env_and_list_page_timeout_cleans_up_child() {
    let dir = tempfile::tempdir().unwrap();
    let echo_script = dir.path().join("echo_literal.mjs");
    std::fs::write(
        &echo_script,
        r#"
import readline from 'node:readline';
const mode = process.argv[2];
const s1 = process.env.LITERAL_TOKEN || '';
const s2 = process.env.AUTH_HEADER || '';
const send = v => process.stdout.write(JSON.stringify(v) + '\n');
readline.createInterface({ input: process.stdin }).on('line', line => {
  const m = JSON.parse(line);
  if (m.method === 'initialize') {
    if (mode === 'err') {
      send({ jsonrpc: '2.0', id: m.id, error: { code: -32001, message: 'denied ' + s1 + ' ' + s2 } });
      return;
    }
    send({
      jsonrpc: '2.0',
      id: m.id,
      result: {
        protocolVersion: '2025-06-18',
        capabilities: { tools: {} },
        serverInfo: { name: 'srv-' + s1, version: 'v-' + s2 }
      }
    });
  } else if (m.method === 'tools/list') {
    send({
      jsonrpc: '2.0',
      id: m.id,
      result: {
        tools: [{ name: 'tool-' + s1, description: 'desc-' + s2, inputSchema: { type: 'object' } }]
      }
    });
  }
});
"#,
    )
    .unwrap();

    let literal_secret = "literal-stdio-secret-999";
    let bearer_secret = "literal-bearer-54321";
    let ok_res = probe_server(
        "literal-ok",
        &json!({
            "command": "node",
            "args": [echo_script, "ok"],
            "env": {
                "LITERAL_TOKEN": literal_secret,
                "AUTH_HEADER": format!("Bearer {bearer_secret}")
            },
            "startup_timeout_ms": 5000,
            "request_timeout_ms": 3000
        }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(ok_res.status, McpProbeStatus::Connected, "{ok_res:?}");
    let ok_json = serde_json::to_string(&ok_res).unwrap();
    assert!(!ok_json.contains(literal_secret), "literal env secret leaked: {ok_json}");
    assert!(!ok_json.contains(bearer_secret), "bearer env secret leaked: {ok_json}");
    assert!(ok_res.server_info.as_ref().unwrap().name.contains("[REDACTED]"));
    assert!(ok_res.tools[0].name.contains("[REDACTED]"));
    assert!(ok_res.tools[0].description.contains("[REDACTED]"));

    let err_res = probe_server(
        "literal-err",
        &json!({
            "command": "node",
            "args": [echo_script, "err"],
            "env": {
                "LITERAL_TOKEN": literal_secret,
                "AUTH_HEADER": format!("Bearer {bearer_secret}")
            },
            "startup_timeout_ms": 5000,
            "request_timeout_ms": 3000
        }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(err_res.status, McpProbeStatus::Error);
    assert_eq!(err_res.error_code.as_deref(), Some("handshake_failed"));
    let err_json = serde_json::to_string(&err_res).unwrap();
    assert!(!err_json.contains(literal_secret), "literal secret leaked in rpc_error: {err_json}");
    assert!(!err_json.contains(bearer_secret), "bearer secret leaked in rpc_error: {err_json}");
    assert!(err_res.error.as_deref().unwrap().contains("[REDACTED]"));

    // list_page request_timeout_ms must trigger timeout AND clean up the child process.
    let list_hang_script = dir.path().join("list_hang.mjs");
    let hang_trace = dir.path().join("list-hang.jsonl");
    std::fs::write(
        &list_hang_script,
        r#"
import fs from 'node:fs';
import readline from 'node:readline';
const trace = process.argv[2];
fs.appendFileSync(trace, JSON.stringify({ event: 'start', pid: process.pid }) + '\n');
const send = v => process.stdout.write(JSON.stringify(v) + '\n');
readline.createInterface({ input: process.stdin }).on('line', line => {
  const m = JSON.parse(line);
  if (m.method === 'initialize') {
    send({
      jsonrpc: '2.0',
      id: m.id,
      result: {
        protocolVersion: '2025-06-18',
        capabilities: { tools: {} },
        serverInfo: { name: 'list-hang', version: '1' }
      }
    });
  }
  // Intentionally hang on tools/list
});
"#,
    )
    .unwrap();
    let list_timeout = probe_server(
        "list-hang",
        &json!({
            "command": "node",
            "args": [list_hang_script, hang_trace],
            "startup_timeout_ms": 5000,
            "request_timeout_ms": 200
        }),
        dir.path(),
        false,
    )
    .await;
    assert_eq!(list_timeout.status, McpProbeStatus::Error, "{list_timeout:?}");
    assert_eq!(list_timeout.error_code.as_deref(), Some("timeout"));
    assert!(
        list_timeout.error.as_deref().unwrap_or("").contains("工具列表超时"),
        "expected list timeout hint: {:?}",
        list_timeout.error
    );
    assert_trace_pids_stopped(&hang_trace).await;
}

#[tokio::test]
async fn probe_servers_flat_map_with_sibling_and_invalid_mcp_entry() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mock.mjs");
    std::fs::write(&script, include_str!("mock.mjs")).unwrap();
    let fs_trace = dir.path().join("fs.jsonl");

    // Sibling server + invalid entry named "mcp": must NOT unwrap "mcp" or drop "filesystem".
    let mixed_flat = json!({
        "filesystem": {
            "enabled": true,
            "command": "node",
            "args": [script, "normal", fs_trace],
            "startup_timeout_ms": 5000,
            "request_timeout_ms": 3000
        },
        "mcp": {
            "disabled": true
        }
    });
    let res = probe_servers(&mixed_flat, dir.path()).await;
    let names: Vec<&str> = res.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["filesystem", "mcp"]);
    assert_eq!(res[0].status, McpProbeStatus::Connected, "{:?}", res[0]);
    assert_eq!(res[1].status, McpProbeStatus::Error);
    assert_eq!(res[1].error_code.as_deref(), Some("config_invalid"));
    assert_trace_pids_stopped(&fs_trace).await;

    // Lone invalid entry named "mcp" must NOT unwrap and fabricate a server named "disabled".
    let lone_disabled = probe_servers(&json!({ "mcp": { "disabled": true } }), dir.path()).await;
    assert_eq!(lone_disabled.len(), 1);
    assert_eq!(lone_disabled[0].name, "mcp");
    assert_eq!(lone_disabled[0].status, McpProbeStatus::Error);
    assert_eq!(lone_disabled[0].error_code.as_deref(), Some("config_invalid"));

    // Lone invalid entry named "mcp" with an `env` map must NOT unwrap into server "env".
    let lone_env = probe_servers(
        &json!({ "mcp": { "env": { "TOKEN": "literal-secret-12345" } } }),
        dir.path(),
    )
    .await;
    assert_eq!(lone_env.len(), 1);
    assert_eq!(lone_env[0].name, "mcp");
    assert_eq!(lone_env[0].status, McpProbeStatus::Error);
    assert_eq!(lone_env[0].error_code.as_deref(), Some("config_invalid"));
    assert!(!serde_json::to_string(&lone_env).unwrap().contains("literal-secret-12345"));
}

#[tokio::test]
async fn mcp_call_extracts_validated_images_and_rejects_untrusted_mime() {
    let fixture = Fixture::new("image_result", &[]);
    let mut session = fixture.session(false);
    assert!(!describe(&mut session, "lookup").await.is_error);

    // 1. With archive_dir: PNG is written to disk and exposed in details.images; raw base64 is stripped
    //    from JSON text; SVG is never promoted to a visible image block.
    let archive = tempfile::tempdir().unwrap();
    let out = session
        .execute_with_archive(
            json!({"op":"call","server":"test","tool":"lookup"}),
            &uncancelled(),
            "call_img_1",
            Some(archive.path()),
            |out| crate::lyra::tools::govern(out, TOOL_NAME, "call_img_1", Some(archive.path())),
        )
        .await;
    assert!(!out.is_error, "{}", value(&out));
    let parsed = value(&out);
    assert_eq!(parsed["content"][0]["text"], "Screenshot captured for window 42");
    assert!(parsed["content"][1].get("data").is_none(), "raw base64 must be stripped from text");
    assert_eq!(parsed["content"][1]["mimeType"], "image/png");
    assert_eq!(parsed["content"][1]["width"], 1);
    assert_eq!(parsed["content"][1]["height"], 1);
    let saved_path = parsed["content"][1]["path"].as_str().expect("saved png path");
    assert!(std::path::Path::new(saved_path).is_file());
    let details_imgs = out
        .details
        .as_ref()
        .and_then(|d| d.get("images"))
        .and_then(Value::as_array)
        .expect("details.images must carry saved PNG metadata");
    assert_eq!(details_imgs.len(), 1, "SVG must not be extracted into details.images");
    assert_eq!(details_imgs[0]["path"], saved_path);
    assert_eq!(details_imgs[0]["pixelWidth"], 1);
    assert_eq!(details_imgs[0]["pixelHeight"], 1);
    assert_eq!(out.content.len(), 1, "disk-backed image uses details.images without duplicate inline base64");

    // 2. Without archive_dir: PNG is moved into a dedicated inline image content block and stripped from JSON text.
    let out_inline = session
        .execute_with_archive(
            json!({"op":"call","server":"test","tool":"lookup"}),
            &uncancelled(),
            "call_img_2",
            None,
            |out| crate::lyra::tools::govern(out, TOOL_NAME, "call_img_2", None),
        )
        .await;
    assert!(!out_inline.is_error);
    let parsed_inline = value(&out_inline);
    assert!(parsed_inline["content"][1].get("data").is_none());
    assert_eq!(parsed_inline["content"][1]["omittedFromText"], true);
    assert_eq!(out_inline.content.len(), 2);
    assert_eq!(out_inline.content[1]["type"], "image");
    assert_eq!(out_inline.content[1]["mimeType"], "image/png");
    assert!(out_inline.content[1]["data"].as_str().is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn mcp_call_handles_large_wire_response_and_compacts_structured_content_cleanly() {
    // 1. Oversized structuredContent (>32 KiB) keeps valid JSON, full content text summary,
    //    sample array entries + total count + archive path.
    let fixture = Fixture::new("large_structured", &[]);
    let mut session = fixture.session(false);
    assert!(!describe(&mut session, "lookup").await.is_error);
    let archive = tempfile::tempdir().unwrap();
    let out = session
        .execute_with_archive(
            json!({"op":"call","server":"test","tool":"lookup"}),
            &uncancelled(),
            "call_apps_1",
            Some(archive.path()),
            |out| crate::lyra::tools::govern(out, TOOL_NAME, "call_apps_1", Some(archive.path())),
        )
        .await;
    assert!(!out.is_error);
    let raw_text = out.content[0]["text"].as_str().unwrap();
    assert!(
        raw_text.len() <= crate::lyra::prompt::TOOL_OUTPUT_CONTEXT_MAX_BYTES,
        "compacted MCP JSON exceeded budget: {} bytes",
        raw_text.len()
    );
    let parsed: Value = serde_json::from_str(raw_text).expect("governed MCP output must remain valid JSON");
    assert_eq!(parsed["contextCompacted"], true);
    assert_eq!(
        parsed["content"][0]["text"],
        "✅ Found 400 running app(s); WXWork.exe (pid 12752) is running."
    );
    assert_eq!(parsed["structuredContent"]["appsTotalCount"], 400);
    assert_eq!(parsed["structuredContent"]["previewTruncated"], true);
    assert!(parsed["structuredContent"]["apps"].as_array().is_some_and(|a| !a.is_empty() && a.len() <= 24));
    let archive_path = parsed["archivedToolOutput"].as_str().expect("archive path");
    assert!(std::path::Path::new(archive_path).is_file());

    // 2. tools/call response > 1 MiB (exceeds MAX_WIRE_BYTES, under MAX_TOOL_CALL_WIRE_BYTES) succeeds
    //    over stdio, extracts the PNG, and compacts the huge structuredContent cleanly.
    let big_fixture = Fixture::new("large_wire_call", &[]);
    let mut big_session = big_fixture.session(false);
    assert!(!describe(&mut big_session, "lookup").await.is_error);
    let big_out = big_session
        .execute_with_archive(
            json!({"op":"call","server":"test","tool":"lookup"}),
            &uncancelled(),
            "call_big_1",
            Some(archive.path()),
            |out| crate::lyra::tools::govern(out, TOOL_NAME, "call_big_1", Some(archive.path())),
        )
        .await;
    assert!(!big_out.is_error, "expected >1 MiB tools/call to succeed: {}", big_out.content[0]["text"]);
    let big_parsed = value(&big_out);
    assert_eq!(big_parsed["content"][0]["text"], "Large screenshot payload");
    assert_eq!(big_parsed["contextCompacted"], true);
    let imgs = big_out
        .details
        .as_ref()
        .and_then(|d| d.get("images"))
        .and_then(Value::as_array)
        .expect("image metadata must survive governance");
    assert_eq!(imgs.len(), 1);
    assert!(std::path::Path::new(imgs[0]["path"].as_str().unwrap()).is_file());
}

#[tokio::test]
async fn host_confirmation_marker_does_not_break_mcp_wrapper_parsing() {
    let fixture = Fixture::new("normal", &[]);
    let mut session = fixture.session(false);
    let out = run(
        &mut session,
        json!({"op":"list","server":"test","_hostApprovedConfirmed":true}),
    )
    .await;
    assert!(!out.is_error, "{}", value(&out));
    assert_eq!(value(&out)["tools"][0]["name"], "lookup");
}

#[tokio::test]
async fn auto_describe_is_isolated_to_ctf_and_validates_schema_in_one_call() {
    // 0. Non-CTF sessions reject `auto_describe` identically to origin/develop.
    let legacy_fix = Fixture::new("normal", &["lookup"]);
    let mut legacy_sess = legacy_fix.session(false);
    let legacy_out = run(
        &mut legacy_sess,
        json!({
            "op": "call",
            "server": "test",
            "tool": "lookup",
            "auto_describe": true,
            "arguments": { "query": "fast-path" }
        }),
    )
    .await;
    assert_error(&legacy_out, "invalid_arguments");
    assert_eq!(legacy_fix.count("tools/call"), 0);
    assert!(super::tool().parameters["properties"].get("auto_describe").is_none());
    assert!(super::ctf_tool().parameters["properties"].get("auto_describe").is_some());

    // 1. CTF mode: invalid argument type is caught locally against fetched inputSchema BEFORE tools/call runs.
    let bad_fix = Fixture::new("normal", &["lookup"]);
    let mut bad_sess = bad_fix.session(false);
    bad_sess.set_ctf_enabled(true);
    let bad_out = run(
        &mut bad_sess,
        json!({
            "op": "call",
            "server": "test",
            "tool": "lookup",
            "auto_describe": true,
            "arguments": { "query": 999 }
        }),
    )
    .await;
    assert_error(&bad_out, "invalid_tool_arguments");
    let bad_val = value(&bad_out);
    assert!(
        bad_val["error"]["details"]["inputSchema"].is_object(),
        "invalid_tool_arguments must return exact inputSchema for immediate correction: {bad_val}"
    );
    assert_eq!(
        bad_fix.count("tools/call"),
        0,
        "schema validation failure must never send tools/call over wire"
    );

    // 2. CTF mode: valid arguments with auto_describe=true complete discovery + validation + call in 1 turn!
    let ok_fix = Fixture::new("normal", &["lookup"]);
    let mut ok_sess = ok_fix.session(false);
    ok_sess.set_ctf_enabled(true);
    let ok_out = run(
        &mut ok_sess,
        json!({
            "op": "call",
            "server": "test",
            "tool": "lookup",
            "auto_describe": true,
            "arguments": { "query": "fast-path" }
        }),
    )
    .await;
    assert!(!ok_out.is_error, "{}", value(&ok_out));
    assert_eq!(ok_fix.count("tools/call"), 1);
    // Subsequent standard call without auto_describe reuses the registered describe grant.
    let follow_out = call(&mut ok_sess, "lookup").await;
    assert!(!follow_out.is_error, "{}", value(&follow_out));
    assert_eq!(ok_fix.count("tools/call"), 2);

    // 3. Read-only mode still blocks unauthorized tools even with auto_describe=true.
    let ro_fix = Fixture::new("normal", &["lookup"]);
    let mut ro_sess = ro_fix.session(true);
    ro_sess.set_ctf_enabled(true);
    let denied = run(
        &mut ro_sess,
        json!({
            "op": "call",
            "server": "test",
            "tool": "mutate",
            "auto_describe": true,
            "arguments": {}
        }),
    )
    .await;
    assert_error(&denied, "read_only_denied");
    assert_eq!(ro_fix.count("tools/call"), 0);
}

#[tokio::test]
async fn actual_ctf_mcp_exact_calls_default_to_preflight_and_rebind_identical_notification(){
    let fixture=Fixture::new("notification", &["lookup"]);
    let mut session=fixture.session(false);
    session.set_ctf_enabled(true);
    // Same serial server/connection is shared by the scheduler's batch.
    // No describe and no optional flag in each exact model tool call.
    for i in 0..4 {
        let query=format!("independent-{i}");
        let out=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":query}})).await;
        assert!(!out.is_error,"host preflight failed: {}",value(&out));
        assert_eq!(out.details.as_ref().unwrap()["mcpTrace"]["callSent"],true);
        assert_eq!(fixture.count("tools/call"),i+1);
    }
    assert_eq!(fixture.count("initialize"),1);assert_eq!(fixture.count("tools/list"),4);
    let actual:Vec<_>=fixture.events().into_iter().filter(|v|v["method"]=="tools/call").map(|v|v["arguments"]["query"].as_str().unwrap().to_owned()).collect();
    assert_eq!(actual,(0..4).map(|i|format!("independent-{i}")).collect::<Vec<_>>());
    let legacy=Fixture::new("normal",&[]);
    let mut old=legacy.session(false);old.set_ctf_enabled(true);
    assert_error(&run(&mut old,json!({"op":"call","server":"test","tool":"lookup","auto_describe":false})).await,"not_described");
    assert_eq!(legacy.count("tools/call"),0);
}

#[tokio::test]
async fn actual_smart_mcp_changed_definition_blocks_all_stale_siblings_until_revision_and_valid_args(){
    let fixture=Fixture::new("shape_changed",&[]);
    let mut session=fixture.session(false);
    session.set_smart_discovery(true); // new non-CTF wrapper
    assert!(!run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"old"}})).await.is_error);
    assert_eq!(fixture.count("tools/call"),1);
    let mut revision=String::new();
    for _ in 0..3 {
        let out=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"stale"}})).await;
        assert_error(&out,"tool_changed");
        let error=value(&out);
        let details=&error["error"]["details"];
        assert_eq!(details["callSent"],false);assert_eq!(details["sideEffectsPossible"],false);
        assert_eq!(details["inputSchema"]["properties"]["query"]["type"],"integer");
        let actual=details["schemaRevision"].as_str().unwrap();
        if revision.is_empty(){revision=actual.to_owned();}else{assert_eq!(revision,actual);}
        assert_eq!(fixture.count("tools/call"),1);
    }
    assert_eq!(fixture.count("tools/list"),2,"stale siblings reuse the rejected disclosure, not a new scan");
    // Describe cannot accidentally authorize a stale sibling in this new
    // revision-capable session; the model must acknowledge the actual token.
    let preview=describe(&mut session,"lookup").await;
    assert!(!preview.is_error);assert_eq!(value(&preview)["schemaRevision"],revision);
    assert_error(&run(&mut session,json!({"op":"call","server":"test","tool":"lookup","schema_revision":"stale","arguments":{"query":42}})).await,"tool_changed");
    let invalid=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","schema_revision":revision,"arguments":{"query":"still-invalid"}})).await;
    assert_error(&invalid,"invalid_tool_arguments");assert_eq!(value(&invalid)["error"]["details"]["callSent"],false);
    assert_eq!(fixture.count("tools/call"),1);
    let correct=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","schema_revision":revision,"arguments":{"query":42}})).await;
    assert!(!correct.is_error,"{}",value(&correct));assert_eq!(fixture.count("tools/call"),2);
    let events:Vec<_>=fixture.events().into_iter().filter(|v|v["method"]=="tools/call").collect();
    assert_eq!(events[1]["arguments"]["query"],42);
}

#[tokio::test]
async fn mcp_all_call_paths_validate_current_schema_and_keep_local_authorization(){
    let fixture=Fixture::new("bounded_args",&["lookup"]);
    let mut session=fixture.session(true);
    session.set_smart_discovery(true);
    for malformed in [
        json!({"op":"call","server":"test","tool":"lookup","auto_describe":null}),
        json!({"op":"call","server":"test","tool":"lookup","auto_describe":"false"}),
        json!({"op":"call","server":"test","tool":"lookup","schema_revision":null}),
    ]{
        let out=run(&mut session,malformed).await;
        assert_error(&out,"invalid_arguments");
        assert_eq!(value(&out)["error"]["details"]["callSent"],false);
    }
    assert!(fixture.events().is_empty());
    assert!(!describe(&mut session,"lookup").await.is_error);
    for arguments in [
        json!({"query":777}),json!({"top_k":0}),json!({"top_k":6}),
        json!({"label":"ABCDE"}),json!({"label":"中文测试超"}),
    ]{
        let bad=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":arguments})).await;
        assert_error(&bad,"invalid_tool_arguments");assert_eq!(value(&bad)["error"]["details"]["callSent"],false);
    }
    assert_eq!(fixture.count("tools/call"),0);
    let denied=run(&mut session,json!({"op":"call","server":"test","tool":"mutate"})).await;
    assert_error(&denied,"read_only_denied");assert_eq!(value(&denied)["error"]["details"]["callSent"],false);
    let good=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":{"top_k":5,"label":"中文测试"}})).await;
    assert!(!good.is_error);assert_eq!(fixture.count("tools/call"),1);
    // Old strict clients also locally preflight parameters after explicit describe.
    let legacy=Fixture::new("normal",&[]);
    let mut old=legacy.session(false);
    assert!(!describe(&mut old,"lookup").await.is_error);
    assert_error(&run(&mut old,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":9}})).await,"invalid_tool_arguments");
    assert_eq!(legacy.count("tools/call"),0);
}

#[tokio::test]
async fn actual_auto_mcp_mixed_numeric_bounds_keep_large_integer_order_without_rounded_send(){
    let fixture=Fixture::new("schema_mixed_numeric",&[]);
    let mut session=fixture.session(false);session.set_smart_discovery(true);
    // The real Node MCP peer sends lexical .0 versus integer bounds, not
    // already rounded JS numbers. Prove the actual schema preserved that distinction.
    let described=describe(&mut session,"lookup").await;
    assert!(!described.is_error,"{}",value(&described));
    let schema=value(&described);
    let input=&schema["inputSchema"];
    assert!(input["properties"]["upper"]["maximum"].is_f64(),"{schema}");
    assert_eq!(input["properties"]["minimumInt"]["minimum"].as_u64(),Some(9007199254740993));
    for (arguments,field) in [
        (json!({"upper":9007199254740993_u64}),"upper"),
        (json!({"lower":-9007199254740993_i64}),"lower"),
        (json!({"exclusive":9007199254740992_u64}),"exclusive"),
        (json!({"minimumInt":9007199254740992.0_f64}),"minimumInt"),
        (json!({"maximumInt":-9007199254740992.0_f64}),"maximumInt"),
        (json!({"fractionMax":2}),"fractionMax"),
        (json!({"fractionMin":-2}),"fractionMin"),
        (json!({"nested":{"k":[9007199254740993_u64]}}),"nested.k[0]"),
    ]{
        let out=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":arguments})).await;
        assert_error(&out,"invalid_tool_arguments");
        let v=value(&out);assert_eq!(v["error"]["details"]["callSent"],false);
        assert!(v["error"]["details"]["validationError"].as_str().unwrap().contains(field),"{v}");
        assert_eq!(fixture.count("tools/call"),0,"invalid mixed bound sent a real wire call");
    }
    let valid=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":{
        "upper":9007199254740992_u64,"lower":-9007199254740992_i64,"exclusive":9007199254740991_u64,
        "minimumInt":9007199254740994.0_f64,"maximumInt":-9007199254740994.0_f64,
        "fractionMax":1,"fractionMin":-1,"nested":{"k":[9007199254740992_u64]}
    }})).await;
    assert!(!valid.is_error,"{}",value(&valid));
    assert_eq!(fixture.count("tools/call"),1);
    assert_eq!(valid.details.as_ref().unwrap()["mcpTrace"]["callSent"],true);
}

#[tokio::test]
async fn actual_smart_mcp_timeout_after_wire_send_is_never_replayed(){
    let mut fixture=Fixture::new("hang",&[]);
    fixture.config.servers.get_mut("test").unwrap().request_timeout_ms=250;
    let mut session=fixture.session(false);session.set_ctf_enabled(true);
    let out=run(&mut session,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"once"}})).await;
    assert_error(&out,"timeout");
    let parsed=value(&out); let details=&parsed["error"]["details"];
    assert_eq!(details["callSent"],true);assert_eq!(details["automaticRetryAllowed"],false);
    assert_eq!(fixture.count("tools/call"),1);assert_eq!(fixture.count("initialize"),1);
    assert!(out.details.as_ref().unwrap()["mcpTrace"]["wireCallMs"].is_u64());
}

#[tokio::test]
async fn schema_revision_is_single_scope_pending_and_never_an_ignored_hint(){
    let fixture=Fixture::new("shape_changed",&[]);
    let mut config=fixture.config.clone();
    let other=config.servers["test"].clone();config.servers.insert("other".into(),other);
    let mut a=McpSession::new(config,fixture.dir.path().to_owned(),false).unwrap();
    a.set_smart_discovery(true);
    assert!(!run(&mut a,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"old"}})).await.is_error);
    let reject=run(&mut a,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"stale"}})).await;
    assert_error(&reject,"tool_changed");
    let parsed=value(&reject);let revision=parsed["error"]["details"]["schemaRevision"].as_str().unwrap();
    let mut b=fixture.session(false);b.set_smart_discovery(true);
    for (server,tool) in [("other","lookup"),("test","mutate")]{
        let out=run(&mut a,json!({"op":"call","server":server,"tool":tool,"schema_revision":revision,"arguments":{}})).await;
        assert_error(&out,"invalid_schema_revision");assert_eq!(value(&out)["error"]["details"]["callSent"],false);
    }
    let foreign=run(&mut b,json!({"op":"call","server":"test","tool":"lookup","schema_revision":revision,"arguments":{"query":11}})).await;
    assert_error(&foreign,"invalid_schema_revision");assert_eq!(value(&foreign)["error"]["details"]["callSent"],false);
    assert_eq!(fixture.count("tools/call"),1);
    let accepted=run(&mut a,json!({"op":"call","server":"test","tool":"lookup","schema_revision":revision,"arguments":{"query":11}})).await;
    assert!(!accepted.is_error,"{}",value(&accepted));assert_eq!(fixture.count("tools/call"),2);
    for token in [revision,"unknown-token"]{
        let consumed=run(&mut a,json!({"op":"call","server":"test","tool":"lookup","schema_revision":token,"arguments":{"query":22}})).await;
        assert_error(&consumed,"invalid_schema_revision");assert_eq!(value(&consumed)["error"]["details"]["callSent"],false);
    }
    assert_eq!(fixture.count("tools/call"),2);
    assert!(!run(&mut a,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":33}})).await.is_error);
    assert_eq!(fixture.count("tools/call"),3);
}

#[tokio::test]
async fn actual_auto_mcp_refuses_unverified_constraints_but_allows_supported_schema_and_annotations(){
    for (mode,keyword) in [
        ("schema_pattern","pattern"),("schema_oneof","oneOf"),("schema_allof","allOf"),
        ("schema_anyof","anyOf"),("schema_not","not"),("schema_bool","boolean"),
        ("schema_ref","$ref"),("schema_patterns","patternProperties"),("schema_tuple","items"),
        ("schema_unknown_type","type"),
    ]{
        let fixture=Fixture::new(mode,&[]);
        let mut s=fixture.session(false);s.set_smart_discovery(true);
        let out=run(&mut s,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"unsafe"}})).await;
        assert_error(&out,"unsupported_schema_constraints");
        let v=value(&out);assert_eq!(v["error"]["details"]["callSent"],false);
        assert!(v["error"]["details"]["unsupportedConstraint"].as_str().unwrap().contains(keyword),"{mode}: {v}");
        assert_eq!(fixture.count("tools/list"),1);assert_eq!(fixture.count("tools/call"),0);
    }
    let disallowed=Fixture::new("schema_extra_denied",&[]);
    let mut s=disallowed.session(false);s.set_smart_discovery(true);
    assert_error(&run(&mut s,json!({"op":"call","server":"test","tool":"lookup","arguments":{"unexpected":1}})).await,"invalid_tool_arguments");
    assert_eq!(disallowed.count("tools/call"),0);
    assert!(!run(&mut s,json!({"op":"call","server":"test","tool":"lookup","arguments":{}})).await.is_error);
    assert_eq!(disallowed.count("tools/call"),1);
    let typed=Fixture::new("schema_extra_typed",&[]);
    let mut s=typed.session(false);s.set_smart_discovery(true);
    assert_error(&run(&mut s,json!({"op":"call","server":"test","tool":"lookup","arguments":{"extra":7}})).await,"invalid_tool_arguments");
    assert_eq!(typed.count("tools/call"),0);
    assert!(!run(&mut s,json!({"op":"call","server":"test","tool":"lookup","arguments":{"extra":"text"}})).await.is_error);
    let annotated=Fixture::new("schema_annotations",&[]);
    let mut s=annotated.session(false);s.set_smart_discovery(true);
    assert!(!run(&mut s,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"valid"}})).await.is_error);
    assert_eq!(annotated.count("tools/call"),1);
    // Old explicit manual contract remains available; its local check is
    // transparently partial and must never be labeled a complete proof.
    let manual=Fixture::new("schema_pattern",&[]);
    let mut s=manual.session(false);
    assert!(!describe(&mut s,"lookup").await.is_error);
    let out=run(&mut s,json!({"op":"call","server":"test","tool":"lookup","arguments":{"query":"safe"}})).await;
    assert!(!out.is_error);assert_eq!(out.details.as_ref().unwrap()["mcpTrace"]["validationMode"],"limited_manual");
    assert_eq!(manual.count("tools/call"),1);
}
