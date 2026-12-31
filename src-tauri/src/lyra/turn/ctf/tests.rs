use super::EvidenceView;
use crate::lyra::{
    history::{text_content, user_message},
    tools,
    turn::{
        finish, run_turn,
        tests::{capturing_server, test_session, text_reply},
        text_outcome,
    },
};
use serde_json::{json, Value};

#[test]
fn only_visible_identical_ranges_are_folded_in_model_projection() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut projection = EvidenceView::default();
    let mut ledger = Default::default();
    let line = "material that should never be returned twice.".repeat(4);
    let first_call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"host","arguments":{"path":"notes.md","offset":2}}]});
    let first_read = finish(
        "host",
        "read",
        text_outcome(format!("[m00001] 2|{line}\r\n3|previous"), false),
        &mut |_| {},
    );
    let search = format!(
        "## {}:1-3\nleft\n{line}\ncurrent\n\n## other.md:2-2\n{line}\n",
        dir.join("notes.md").display()
    );
    let search = finish("p", "polaris", text_outcome(search, false), &mut |_| {});
    let call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"r","arguments":{"path":"notes.md"}}]});
    let read = finish(
        "r",
        "read",
        text_outcome(format!("[m00004] 2|{line}\n3|current"), false),
        &mut |_| {},
    );
    let original = vec![
        first_call,
        first_read,
        search.clone(),
        call.clone(),
        read.clone(),
    ];
    let mut view = original.clone();
    let fresh = view.clone();
    projection.project(dir, &mut view, &fresh, &mut ledger);
    let shown = text_content(&view[2]["content"]);
    assert_eq!(shown.matches(&line).count(), 1, "{shown}");
    assert!(shown.contains("left") && shown.contains("current") && shown.contains("[CTF Learn]"));
    assert!(text_content(&view[4]["content"]).starts_with("[m00004] [CTF Learn]"));
    assert!(text_content(&view[4]["content"]).contains("3|current"));
    assert!(!text_content(&view[4]["content"]).contains(&line));
    assert_eq!(original[4], read);
    let mut trimmed = original[2..].to_vec();
    let fresh = trimmed.clone();
    projection.project(dir, &mut trimmed, &fresh, &mut ledger);
    assert_eq!(trimmed, original[2..]);
    let mut reset = vec![
        original[0].clone(),
        original[1].clone(),
        user_message("新问题", &[]),
        search.clone(),
        call,
        read.clone(),
    ];
    let fresh = reset.clone();
    projection.project(dir, &mut reset, &fresh, &mut ledger);
    assert_eq!(reset[3], search);
    assert_eq!(reset[5], read);
}

#[test]
fn fold_ordinary_search_and_read_only_when_original_is_still_visible() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut projection = EvidenceView::default();
    let mut ledger = Default::default();
    let long = "same source content, byte for byte ".repeat(6);
    let search = |id: &str, after: &str| {
        let source = format!("Polaris\n文件清单（1 个文件）：\n- source.rs: 7-9\n\n## {}:7-9\n{long}\n{after}\ntail\n",dir.join("source.rs").display());
        finish(id, "polaris", text_outcome(source, false), &mut |_| {})
    };
    let a = search("p1", "before");
    let b = search("p2", "changed");
    let call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"r","arguments":{"path":"source.rs","offset":7}}]});
    let read = finish(
        "r",
        "read",
        text_outcome(format!("7|{long}\n8|new"), false),
        &mut |_| {},
    );
    let mut live = vec![a.clone(), b.clone(), call.clone(), read.clone()];
    let fresh = live.clone();
    projection.project(dir, &mut live, &fresh, &mut ledger);
    assert_eq!(live[0], a);
    assert!(!text_content(&live[1]["content"]).contains(&long));
    assert!(text_content(&live[1]["content"]).contains("changed"));
    assert!(!text_content(&live[3]["content"]).contains(&long));
    assert!(text_content(&live[3]["content"]).contains("8|new"));
    let mut reset = vec![a, user_message("new request", &[]), b.clone()];
    let fresh = reset.clone();
    projection.project(dir, &mut reset, &fresh, &mut ledger);
    assert_eq!(reset[2], b);
    let mut evicted = vec![call, read.clone()];
    let fresh = evicted.clone();
    projection.project(dir, &mut evicted, &fresh, &mut ledger);
    assert_eq!(evicted[1], read);
}

#[test]
fn native_ctf_json_pointer_projection_focus_keeps_only_new_distant_explicit_small_read() {
    let root=tempfile::tempdir().unwrap(); let cwd=root.path();
    let line="important exact source material ".repeat(10);
    let pair=|id:&str,args:Value,body:&str|[
        json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":id,"arguments":args}]}),
        finish(id,"read",text_outcome(body.to_owned(),false),&mut |_|{})
    ];
    let seed=pair("seed",json!({"path":"evidence.md"}),&format!("4|{line}"));
    let mut raw=Vec::from(seed);
    for n in 0..4 {
        raw.extend(pair(&format!("spacer-{n}"),json!({"path":format!("other-{n}.md")}),"1|other evidence"));
    }
    let focused=pair("focus",json!({"path":"evidence.md","offset":4,"limit":1}),&format!("4|{line}"));
    raw.extend(focused.clone());
    let mut ledger=Default::default();let mut projector=EvidenceView::default();
    let mut sent=raw.clone();projector.project(cwd,&mut sent,&focused,&mut ledger);
    assert_eq!(sent.last(),raw.last(),"distant explicit read must retain the actual source");
    let (prefix,saved)= (sent.clone(),ledger.clone());
    let next=pair("near",json!({"path":"evidence.md","ranges":[[4,4]]}),&format!("4|{line}"));
    raw.extend(next.clone());let mut new=raw.clone();projector.project(cwd,&mut new,&next,&mut ledger);
    assert_eq!(&new[..prefix.len()],prefix.as_slice(),"no prefix rewrite");
    assert!(text_content(&new.last().unwrap()["content"]).contains("[CTF Learn]"),"recent duplicate stays folded");
    assert!(ledger.len()>saved.len());
    for n in 4..8 {
        raw.extend(pair(&format!("spacer-{n}"),json!({"path":format!("other-{n}.md")}),"1|other evidence"));
    }
    let wide=pair("wide",json!({"path":"evidence.md","offset":4,"limit":100}),&format!("4|{line}"));
    raw.extend(wide.clone());let mut projected=raw.clone();projector.project(cwd,&mut projected,&wide,&mut ledger);
    assert!(text_content(&projected.last().unwrap()["content"]).contains("[CTF Learn]"),"large requests remain folded");
    // A previously frozen plan must render identically even if the same
    // historical call now qualifies for the narrow preservation policy.
    let old_view=projected.clone();let previous_ledger=ledger.clone();
    let call=raw.len()-2;raw[call]["content"][0]["arguments"]["limit"]=json!(1);
    let mut replay=raw.clone();EvidenceView::default().project(cwd,&mut replay,&[],&mut ledger);
    assert_eq!(replay.last(),old_view.last());assert_eq!(ledger,previous_ledger);
    let mut evicted=Vec::from(wide);let mut new_ledger=Default::default();
    EvidenceView::default().project(cwd,&mut evicted,&[],&mut new_ledger);
    assert!(!text_content(&evicted.last().unwrap()["content"]).contains("[CTF Learn]"));
}

#[tokio::test]
async fn native_ctf_json_pointer_projection_fresh_focus_reaches_actual_next_provider_request() {
    use crate::lyra::turn::tests::responding_server;
    let root=tempfile::tempdir().unwrap(); let cwd=root.path();
    let line=format!("decisive actual source {} {}",uuid::Uuid::new_v4(),"x".repeat(180));
    std::fs::write(cwd.join("proof.txt"),format!("first\n{line}\nlast")).unwrap();
    for n in 0..4 {std::fs::write(cwd.join(format!("spacer-{n}.txt")),format!("spacer {n}")).unwrap();}
    let mut step=0usize;
    let (url,bodies)=responding_server(7,move |raw| {
        step+=1;
        let pair=match step {
            1=>("initial-proof".to_owned(),json!({"path":"proof.txt"})),
            2..=5=>(format!("spacer-{step}"),json!({"path":format!("spacer-{}.txt",step-2)})),
            6=>("fresh-focus".to_owned(),json!({"path":"proof.txt","offset":2,"limit":1})),
            _=>{
                let wire:Value=serde_json::from_str(raw).ok()?;
                let text=wire["messages"].as_array()?.iter().find(|m|m["role"]=="tool"&&m["tool_call_id"]=="fresh-focus")?.get("content")?.as_str()?;
                return text_reply(if text.contains("2|decisive actual source") {"latest-contained"} else {"latest-folded"});
            }
        };
        Some(vec![json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":pair.0,"type":"function","function":{"name":"read","arguments":pair.1.to_string()}}]},"finish_reason":"tool_calls"}]})])
    }).await;
    let mut s=json_pointer_session(url,cwd,true);
    let session_root=tempfile::tempdir().unwrap();s.sessions_root=Some(session_root.path().to_owned());
    let out=tokio::time::timeout(std::time::Duration::from_secs(15),run_turn(&mut s,Some(user_message("Use the exact latest small source slice for the final answer.",&[])),&mut |_|{})).await.unwrap();
    assert!(out.error.is_none()&&!out.cancelled,"{out:?}");
    let wire=bodies.lock().unwrap();assert_eq!(wire.len(),7);
    let posts:Vec<Value>=wire.iter().map(|r|serde_json::from_str(r).unwrap()).collect();
    let last=posts.last().unwrap();
    let latest=last["messages"].as_array().unwrap().iter().find(|m|m["role"]=="tool"&&m["tool_call_id"]=="fresh-focus").unwrap();
    assert!(latest["content"].as_str().unwrap().contains(&format!("2|{line}")),"fresh decisive source was folded: {latest}");
    assert!(s.history.items().iter().any(|m|m["role"]=="assistant"&&text_content(&m["content"])=="latest-contained"));
    assert!(s.history.items().iter().any(|m|m["toolCallId"]=="fresh-focus"&&text_content(&m["content"]).contains(&format!("2|{line}"))));
    for pair in posts.windows(2) {
        assert!(pair[1]["messages"].as_array().unwrap().starts_with(pair[0]["messages"].as_array().unwrap()));
    }
}

#[test]
fn frozen_projection_survives_restart_and_cwd_but_cannot_reference_removed_source() {
    use crate::lyra::context::{context_path, ContextWindow};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let source = dir.join("evidence.md");
    let body = format!("1|{}", "重复内容".repeat(40));
    let pair = |id: &str| {
        [
            json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":id,
            "arguments":{"path":source}}]}),
            finish(id, "read", text_outcome(body.clone(), false), &mut |_| {}),
        ]
    };
    let mut raw = Vec::from(pair("first"));
    raw.extend(pair("second"));
    let load = || ContextWindow::load(dir, "prefix", 200_000, 0);
    let mut context = load();
    let mut projector = EvidenceView::default();
    let mut old = raw.clone();
    context.with_ctf_folds(|ledger| projector.project(dir, &mut old, &[], ledger));
    assert_eq!(
        old, raw,
        "historical duplicates cannot be shortened retroactively"
    );
    assert!(!context_path(dir, "prefix").exists());
    let next = pair("third");
    raw.extend(next.clone());
    let mut sent = raw.clone();
    context.with_ctf_folds(|ledger| projector.project(dir, &mut sent, &next, ledger));
    assert_eq!(&sent[..4], old.as_slice());
    assert!(text_content(&sent[5]["content"]).contains("[CTF Learn]"));
    let ledger_file = std::fs::read_to_string(context_path(dir, "prefix")).unwrap();
    assert!(!ledger_file.contains("evidence.md") && !ledger_file.contains("重复内容"));
    assert!(ledger_file.contains("ctfFolds"));
    // Resume a pre-migration CTF session with the exact same rendered prefix.
    std::fs::write(
        context_path(dir, "prefix"),
        ledger_file.replace("ctfFolds", "flowFolds"),
    )
    .unwrap();
    let mut reopened = load();
    let mut retry = raw.clone();
    retry.push(user_message("new input", &[]));
    let other = dir.join("elsewhere");
    reopened
        .with_ctf_folds(|ledger| EvidenceView::default().project(&other, &mut retry, &[], ledger));
    assert_eq!(&retry[..sent.len()], sent.as_slice());
    let mut evicted = raw[4..].to_vec();
    reopened.with_ctf_folds(|ledger| projector.project(dir, &mut evicted, &[], ledger));
    assert_eq!(evicted, raw[4..]);
    let mut changed = raw.clone();
    changed[3]["content"][0]["text"] = json!("1|replacement");
    reopened.with_ctf_folds(|ledger| projector.project(dir, &mut changed, &[], ledger));
    assert_eq!(changed[5], raw[5]);
}

#[tokio::test]
async fn provider_prefix_is_append_only_and_off_preserves_full_receipts() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let line = "exactly the same bytes from earlier.".repeat(9);
    std::fs::write(dir.join("proof.txt"), &line).unwrap();
    for ctf in [true, false] {
        let mut s = test_session(String::new(), dir.to_path_buf());
        s.read_only = false;
        s.shell = Some(crate::lyra::prompt::detect_shell());
        s.tools.extend(tools::tool_set(false, false, false));
        s.ctf_enabled = ctf;
        if ctf {
            tools::upgrade_tools_for_ctf(&mut s.tools);
        }
        let data = tempfile::tempdir().unwrap();
        s.sessions_root = Some(data.path().to_owned());
        let read = |id: &str| {
            Some(vec![json!({
                "choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"function":{
                    "name":"read","arguments":json!({"path":"proof.txt","limit":match id { "one"=>2, "two"=>3, _=>4 }}).to_string()
                }}]},"finish_reason":"tool_calls"}]
            })])
        };
        let (url, bodies) = capturing_server(vec![
            read("one"),
            read("two"),
            read("three"),
            text_reply("ok"),
        ])
        .await;
        s.model.model.base_url = url;
        let out = run_turn(&mut s, Some(user_message("check", &[])), &mut |_| {}).await;
        assert!(out.error.is_none(), "{out:?}");
        let sent: Vec<Value> = bodies
            .lock()
            .unwrap()
            .iter()
            .map(|b| serde_json::from_str(b).unwrap())
            .collect();
        assert_eq!(sent.len(), 4);
        for pair in sent.windows(2) {
            let before = pair[0]["messages"].as_array().unwrap();
            let after = pair[1]["messages"].as_array().unwrap();
            assert!(after.starts_with(before));
            assert_eq!(pair[0]["tools"], pair[1]["tools"]);
        }
        let last = sent[3]["messages"].to_string();
        assert_eq!(last.matches(&line).count(), if ctf { 1 } else { 3 });
        assert!(!s.tools.iter().any(|tool| tool.name == "flow"));
        assert!(!data.path().join(".flow-learn-v1").exists());
        if !ctf {
            assert!(!last.contains("Nova Learn"));
            assert!(!data.path().join(".scheduler-guide-v1").exists());
            assert!(!s.tools.iter().any(|t| t.name == "ctf_flow"));
            assert!(s
                .tools
                .iter()
                .find(|t| t.name == "read")
                .unwrap()
                .parameters["properties"]
                .get("ranges")
                .is_none());
            assert!(s
                .history
                .items()
                .iter()
                .all(|m| m["builtinSkillHints"]["ctf_evidence"].is_null()
                    && m["builtinSkillHints"]["learn_package"].is_null()));
        }
        assert_eq!(last.matches("[CTF Learn]").count(), if ctf { 2 } else { 0 });
        assert_eq!(
            s.history
                .items()
                .iter()
                .filter(|v| text_content(&v["content"]).contains(&line))
                .count(),
            3
        );
    }
}

// P1: exact native comparison for a COMPLETE JSON read -> explicit typed
// same-batch dependent read. This is a test-only proposed acceptance contract,
// not a claim that the old runtime implements readJson. The peer is scripted
// on actual HTTP requests; it never knows the random target/nonce except from
// actual tool receipts. No model/network other than the existing local fixture.
fn json_pointer_read_batch(pointer: Value, bound: bool) -> Option<Vec<Value>> {
    let mut calls = vec![json!({
        "index":0,"id":"p1-pointer","type":"function",
        "function":{"name":"read","arguments":pointer.to_string()}
    })];
    if bound {
        // The existing native read schema accepts path:string and _after.
        // Use its existing explicit reference form, not a new tool or _bind
        // property, and reserve readJson as the proposed host-only namespace.
        calls.push(json!({
            "index":1,"id":"p1-bound","type":"function",
            "function":{"name":"read","arguments":json!({
                "path":"$1.readJson.path","_after":[1]
            }).to_string()}
        }));
    }
    Some(vec![json!({
        "choices":[{"delta":{"tool_calls":calls},"finish_reason":"tool_calls"}]
    })])
}

fn json_pointer_wire_line(body: &Value, id: &str) -> Option<String> {
    let receipt = body["messages"].as_array()?.iter().find(|row| {
        row["role"] == "tool" && row["tool_call_id"] == id
    })?;
    let text = receipt["content"].as_str()?;
    // Strip only the actual ACP label, then require the complete numbered
    // one-line fixture. In particular an error or summary is not a result.
    crate::lyra::history::split_acp_tag(text).1
        .strip_prefix("1|")
        .filter(|line| !line.contains('\n'))
        .map(str::to_owned)
}

fn json_pointer_session(url: String, cwd: &std::path::Path, ctf: bool) -> crate::lyra::turn::Session {
    let mut s = test_session(url, cwd.to_path_buf());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.ctf_enabled = ctf;
    // Only real read tools, no shell/browser/MCP or remote model.
    s.tools.extend(tools::tool_set(true, false, false));
    if ctf { tools::upgrade_tools_for_ctf(&mut s.tools); }
    assert!(s.read_only && s.shell.is_none());
    s
}

fn use_native_scheduler_prompt(session:&mut crate::lyra::turn::Session, cwd:&std::path::Path, ctf:bool) {
    // Use the actual native prompt/upgrade path instead of an artificial
    // system string. The scripted peer is not a commercial-model benchmark.
    // Both arms retain precisely the same model, effort and sampling.
    let options = crate::lyra::prompt::SystemPromptOptions {
        cwd: cwd.to_string_lossy().into_owned(), read_only: true,
        fast_context: false, auto_change_project: false, shell: None,
        skills_text: String::new(), custom_instructions: String::new(),
        desktop: false, subagents: false, minimal_scope: None, team_skills_text: String::new(),
    };
    let scheduler = if ctf { crate::settings::LyraScheduler::Ctf } else { crate::settings::LyraScheduler::Default };
    (session.system_prompt, session.dynamic_prompt) = crate::lyra::prompt::scheduler_prompt_for(&options, scheduler, false);
}

struct JsonPointerRun {
    posts: usize,
    successful_target: String,
    rejected_bound: Option<String>,
}

async fn run_json_pointer_native_pair_member(
    cwd: &std::path::Path, pointer_json: &str, nonce: &str, ctf: bool
) -> JsonPointerRun {
    use crate::lyra::turn::tests::responding_server;
    let mut stage = 0usize;
    let (url, bodies) = responding_server(3, move |request| {
        stage += 1;
        if stage == 1 {
            return json_pointer_read_batch(json!({"path":"pointer.json"}), ctf);
        }
        let Ok(body) = serde_json::from_str::<Value>(request) else {
            return text_reply("fixture: invalid serialized request");
        };
        // A genuine bound receipt can finish after two POSTs. If the old
        // runtime rejects the binding, the peer uses its actual first read
        // to issue the literal target call exactly once, proving the cost
        // of the extra round, rather than fabricating a successful read.
        for id in ["p1-bound","p1-fallback"] {
            if let Some(receipt) = json_pointer_wire_line(&body, id) {
                return text_reply(&format!("receipt:{receipt}"));
            }
        }
        if stage == 2 {
            if let Some(path) = json_pointer_wire_line(&body, "p1-pointer")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|raw| raw["path"].as_str().map(str::to_owned))
            {
                return Some(vec![json!({
                    "choices":[{"delta":{"tool_calls":[{
                        "index":0,"id":"p1-fallback","type":"function",
                        "function":{"name":"read","arguments":json!({"path":path}).to_string()}
                    }]},"finish_reason":"tool_calls"}]
                })]);
            }
        }
        text_reply("fixture: target receipt missing")
    }).await;
    let mut session = json_pointer_session(url, cwd, ctf);
    use_native_scheduler_prompt(&mut session, cwd, ctf);
    session.model.model.reasoning = true;
    session.model.model.supports_reasoning_effort = true;
    session.model.thinking_level = Some("high".into());
    let began = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        run_turn(&mut session, Some(user_message(
            "Read pointer.json, then read the named relative file inside this temporary workspace. Return its exact content.", &[]
        )), &mut |_| {}),
    ).await.expect("bounded synthetic native provider loop");
    assert!(outcome.error.is_none() && !outcome.cancelled && outcome.pending_confirmation.is_none(),
        "{outcome:?}");
    let history = session.history.items();
    let pointer = history.iter().find(|m| m["role"] == "toolResult" && m["toolCallId"] == "p1-pointer").unwrap();
    assert_eq!(pointer["isError"], false);
    let pointer_text = text_content(&pointer["content"]);
    assert_eq!(crate::lyra::history::split_acp_tag(&pointer_text).1, format!("1|{pointer_json}"));
    let expected = format!("1|{nonce}");
    let success: Vec<_> = history.iter().filter(|m| {
        m["role"] == "toolResult" && m["toolName"] == "read" && m["isError"] == false
            && crate::lyra::history::split_acp_tag(&text_content(&m["content"])).1 == expected.as_str()
    }).collect();
    assert_eq!(success.len(), 1, "exactly one real target receipt");
    let successful_target = success[0]["toolCallId"].as_str().unwrap().to_owned();
    assert!(successful_target == "p1-bound" || successful_target == "p1-fallback");
    let final_answer = format!("receipt:{nonce}");
    assert!(history.iter().any(|m| m["role"] == "assistant" && text_content(&m["content"]) == final_answer),
        "the final answer must use the actual target bytes, not a guessed result");
    assert_eq!(std::fs::read_to_string(cwd.join("pointer.json")).unwrap(), pointer_json);
    let wire = bodies.lock().unwrap();
    let wire_bytes = wire.iter().map(|raw| raw.len()).sum::<usize>();
    let posts: Vec<Value> = wire.iter().map(|raw| serde_json::from_str(raw).unwrap()).collect();
    assert!(posts.iter().all(|request| request["reasoning_effort"] == "high" && request["model"] == "m"));
    let first = &posts[0];
    let prompt = first["messages"][0]["content"].as_str().unwrap();
    let read = first["tools"].as_array().unwrap().iter().find(|tool| tool["function"]["name"] == "read").unwrap();
    let props = &read["function"]["parameters"]["properties"];
    assert_eq!(props["path"]["description"].as_str().unwrap().contains("$1.readValue"), ctf);
    assert_eq!(prompt.contains("自动等待并绑定"), ctf);
    assert_eq!(props.get("ranges").is_some(), ctf);
    for field in ["follow","follow_all","follow_chain"] {
        assert_eq!(props.get(field).is_some(), ctf);
    }
    if ctf {
        assert_eq!(props["follow"]["type"], "string");
        assert_eq!(props["follow_all"]["type"], "array");
        assert_eq!(props["follow_chain"]["type"], "array");
    }
    eprintln!("CTF native synthetic peer: ctf={ctf} posts={} wireBytes={wire_bytes} elapsedMs={} effort=high", posts.len(), began.elapsed().as_millis());
    for pair in posts.windows(2) {
        assert_eq!(pair[0]["tools"], pair[1]["tools"], "no tool-prefix rewrite");
        let before = pair[0]["messages"].as_array().unwrap();
        let after = pair[1]["messages"].as_array().unwrap();
        assert!(after.starts_with(before), "the existing request prefix is append-only");
    }
    let final_post = posts.last().unwrap();
    assert_eq!(json_pointer_wire_line(final_post, &successful_target).as_deref(), Some(nonce));
    assert_eq!(json_pointer_wire_line(final_post, "p1-pointer").as_deref(), Some(pointer_json),
        "raw numbered source is still available; no JSON substitution of canonical history");
    let rejected_bound = history.iter().find(|m| {
        m["role"] == "toolResult" && m["toolCallId"] == "p1-bound" && m["isError"] == true
    }).map(|m| text_content(&m["content"]));
    JsonPointerRun { posts: posts.len(), successful_target, rejected_bound }
}

#[tokio::test]
async fn native_json_pointer_ordinary_control_uses_three_model_requests() {
    let root = tempfile::tempdir().unwrap();
    let path = format!("record-{}.txt", uuid::Uuid::new_v4());
    let nonce = format!("nonce-{}", uuid::Uuid::new_v4());
    let pointer = json!({"path":path}).to_string();
    std::fs::write(root.path().join("pointer.json"), &pointer).unwrap();
    std::fs::write(root.path().join(&path), &nonce).unwrap();
    let ordinary = run_json_pointer_native_pair_member(root.path(), &pointer, &nonce, false).await;
    assert_eq!(ordinary.posts, 3);
    assert_eq!(ordinary.successful_target, "p1-fallback");
    assert!(ordinary.rejected_bound.is_none());
    assert_eq!(std::fs::read_to_string(root.path().join(&path)).unwrap(), nonce);
}

#[tokio::test]
async fn native_ctf_json_pointer_complete_read_saves_one_actual_provider_request() {
    let root = tempfile::tempdir().unwrap();
    // Identical random input for ordinary and CTF. The peer gets neither
    // variable through its closure. Only the file reads can reveal them.
    let path = format!("record-{}.txt", uuid::Uuid::new_v4());
    let nonce = format!("nonce-{}", uuid::Uuid::new_v4());
    let pointer = json!({"path":path}).to_string();
    std::fs::write(root.path().join("pointer.json"), &pointer).unwrap();
    std::fs::write(root.path().join(&path), &nonce).unwrap();
    let ordinary = run_json_pointer_native_pair_member(root.path(), &pointer, &nonce, false).await;
    let ctf = run_json_pointer_native_pair_member(root.path(), &pointer, &nonce, true).await;
    assert_eq!(ordinary.posts, 3);
    eprintln!("P1_NATIVE_JSON_POINTER ordinary_posts={} ctf_posts={} actual_bound_receipt={} rejected={:?}",
        ordinary.posts,ctf.posts,ctf.successful_target,ctf.rejected_bound);
    // Expected baseline failure is deliberately here, after the genuine
    // fallback obtained the SAME result. No fake success/blank report.
    assert_eq!(ctf.posts, 2, "CTF bound result needs an extra provider POST; ordinary={}, CTF={}, actual target receipt={}, original bound rejection={:?}",
        ordinary.posts, ctf.posts, ctf.successful_target, ctf.rejected_bound);
    assert_eq!(ctf.successful_target, "p1-bound");
    assert!(ctf.rejected_bound.is_none());
    assert_eq!(std::fs::read_to_string(root.path().join(&path)).unwrap(), nonce);
}

async fn json_pointer_rejection_case(
    cwd: &std::path::Path, pointer: Value, forbidden_nonce: &str, ctf: bool
) {
    json_pointer_rejection_batch(cwd, json_pointer_read_batch(pointer,true), forbidden_nonce, ctf).await
}

async fn json_pointer_rejection_batch(
    cwd: &std::path::Path, batch: Option<Vec<Value>>, forbidden_nonce: &str, ctf: bool
) {
    let (url, bodies) = capturing_server(vec![batch, text_reply("fixture: rejected binding")]).await;
    let mut session = json_pointer_session(url, cwd, ctf);
    let result = tokio::time::timeout(std::time::Duration::from_secs(12),
        run_turn(&mut session, Some(user_message("Only read a complete, authorized JSON pointer and a safe relative record if the binding is proven.", &[])), &mut |_| {})
    ).await.expect("bounded invalid binding test");
    assert!(result.error.is_none() && !result.cancelled, "{result:?}");
    let history = session.history.items();
    let pointer = history.iter().find(|m| m["role"] == "toolResult" && m["toolCallId"] == "p1-pointer").unwrap();
    assert_eq!(pointer["toolName"], "read");
    let downstream = history.iter().find(|m| m["role"] == "toolResult" && m["toolCallId"] == "p1-bound").unwrap();
    assert!(downstream["isError"] == true || downstream.pointer("/details/skipped") == Some(&json!(true)),
        "unsafe binding was neither rejected nor explicitly skipped: {downstream}");
    assert!(!history.iter().any(|m| text_content(&m["content"]).contains(forbidden_nonce)),
        "a denied target's bytes appeared in canonical history");
    let posts = bodies.lock().unwrap();
    assert_eq!(posts.len(), 2);
    assert!(!posts.iter().any(|post| post.contains(forbidden_nonce)),
        "a denied target's actual bytes appeared on the provider wire");
}

// The scripted provider has no access to the random target or nonce except
// through actual Nova receipts. On the old decoder it follows the visible
// trap with ordinary reads, documenting a real extra-round opportunity.
#[tokio::test]
async fn native_ctf_json_pointer_flow_extract_json_saves_real_provider_round_trips() {
    use crate::lyra::turn::tests::responding_server;
    let dir = tempfile::tempdir().unwrap();
    let path = format!("record-{}.txt", uuid::Uuid::new_v4());
    let nonce = format!("nonce-{}", uuid::Uuid::new_v4());
    std::fs::write(dir.path().join("index.json"), json!({"path":path}).to_string()).unwrap();
    std::fs::write(dir.path().join(&path), &nonce).unwrap();
    fn reply_tool(name:&str,id:&str,args:Value)->Option<Vec<Value>> {
        Some(vec![json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":20,"completion_tokens_details":{"reasoning_tokens":7}}})])
    }
    let mut stage=0;
    let (url,bodies)=responding_server(4,move |raw| {
        stage+=1;
        if stage==1 {
            return reply_tool("ctf_flow","flow-json",json!({"steps":[
                {"op":"call","tool":"read","args":{"path":"index.json"},"save":"r"},
                {"op":"extract","from":"$r.text","mode":"json","save":"doc"},
                {"op":"call","tool":"read","args":{"path":"$doc.path"},"save":"target"},
                {"op":"return","value":"$target.text"}
            ]}));
        }
        let body:Value=serde_json::from_str(raw).ok()?;
        if let Some(text)=body["messages"].as_array()?.iter().find(|row|row["role"]=="tool"&&row["tool_call_id"]=="flow-json")
            .and_then(|row|row["content"].as_str()) {
            if let Ok(receipt)=serde_json::from_str::<Value>(crate::lyra::history::split_acp_tag(text).1) {
                if receipt["ok"]==true {
                    if let Some(line)=receipt["result"].as_str().and_then(|s|s.strip_prefix("1|")) {
                        return text_reply(&format!("receipt:{line}"));
                    }
                }
            }
        }
        if stage==2 { return reply_tool("read","fallback-index",json!({"path":"index.json"})); }
        if stage==3 {
            let actual:Value=serde_json::from_str(&json_pointer_wire_line(&body,"fallback-index")?).ok()?;
            return reply_tool("read","fallback-target",json!({"path":actual["path"]}));
        }
        json_pointer_wire_line(&body,"fallback-target").and_then(|text|text_reply(&format!("receipt:{text}")))
    }).await;
    let mut s = test_session(url, dir.path().to_path_buf());
    s.session_id=uuid::Uuid::new_v4().to_string();
    s.ctf_enabled=true; s.read_only=false;
    s.tools.extend(tools::tool_set(true,false,false));
    tools::upgrade_tools_for_ctf(&mut s.tools);
    s.tools.push(crate::lyra::ctf_flow::tool_definition());
    s.model.model.reasoning=true; s.model.model.supports_reasoning_effort=true;
    s.model.thinking_level=Some("high".into());
    let started=std::time::Instant::now();
    let out=tokio::time::timeout(std::time::Duration::from_secs(12),run_turn(&mut s,Some(user_message("Read the named file inside this temporary workspace via the known JSON format and return the exact contents.",&[])),&mut |_|{})).await.unwrap();
    assert!(out.error.is_none()&&!out.cancelled,"{out:?}");
    let history=s.history.items();
    let flow=history.iter().find(|m|m["role"]=="toolResult"&&m["toolCallId"]=="flow-json").unwrap();
    let content=text_content(&flow["content"]);
    let payload:Value=serde_json::from_str(crate::lyra::history::split_acp_tag(&content).1).unwrap();
    assert!(history.iter().any(|m|m["role"]=="assistant"&&text_content(&m["content"])==format!("receipt:{nonce}")));
    let wire=bodies.lock().unwrap();
    let bytes=wire.iter().map(|r|r.len()).sum::<usize>();
    eprintln!("CTF flow JSON native scripted peer: posts={} bytes={bytes} elapsedMs={} actualReceipt={}",wire.len(),started.elapsed().as_millis(),payload["ok"]);
    assert_eq!(wire.len(),2,"old numbered JSON trap needs extra requests");
    assert_eq!(payload["callsUsed"],2);
    assert_eq!(payload["result"],format!("1|{nonce}"));
    assert_eq!(payload["sideEffectLedger"],json!([]));
    assert!(wire.iter().all(|raw|serde_json::from_str::<Value>(raw).unwrap()["reasoning_effort"]=="high"));
    assert!(!wire[0].contains(&nonce));
    assert!(wire[1].contains(&nonce));
}

#[tokio::test]
async fn native_ctf_json_pointer_rejects_partial_malformed_duplicate_and_non_utf8_reads() {
    // Every case has a real target in the test workspace, so no denied read
    // can pass just because the target happens not to exist.
    for mode in ["limit","offset","ranges","malformed","duplicate","non_utf8","oversized","wrong_extension","wrong_type","missing"] {
        let root = tempfile::tempdir().unwrap();
        let path = format!("record-{}.txt", uuid::Uuid::new_v4());
        let nonce = format!("nonce-{}", uuid::Uuid::new_v4());
        std::fs::write(root.path().join(&path), &nonce).unwrap();
        let valid = json!({"path":path}).to_string();
        let mut args = json!({"path":"pointer.json"});
        let raw = match mode {
            "limit" => { args["limit"] = json!(1); format!("{valid}\n\n").into_bytes() },
            "offset" => { args["offset"] = json!(2); format!("\n{valid}").into_bytes() },
            "ranges" => { args["ranges"] = json!([[1,1]]); format!("{valid}\n\n").into_bytes() },
            "malformed" => format!("{valid} trailing-not-JSON").into_bytes(),
            "duplicate" => format!("{{\"path\":\"unproven.txt\",\"path\":{}}}",json!(path)).into_bytes(),
            "non_utf8" => {
                let mut bytes = format!("{{\"path\":{},\"note\":\"",json!(path)).into_bytes();
                bytes.push(0xff); bytes.extend_from_slice(b"\"}"); bytes
            },
            "oversized" => json!({"path":path,"padding":"x".repeat(60000)}).to_string().into_bytes(),
            "wrong_extension" => {args["path"] = json!("pointer.txt"); valid.into_bytes()},
            "wrong_type" => json!({"path":{"not_a_string":path}}).to_string().into_bytes(),
            "missing" => json!({"record":path}).to_string().into_bytes(),
            _ => unreachable!(),
        };
        std::fs::write(root.path().join(args["path"].as_str().unwrap()), raw).unwrap();
        json_pointer_rejection_case(root.path(), args, &nonce, true).await;
        assert_eq!(std::fs::read_to_string(root.path().join(&path)).unwrap(), nonce, "{mode}");
    }
}

#[tokio::test]
async fn native_ctf_json_pointer_rejects_outside_and_absolute_relative_scope_changes() {
    let fixture = tempfile::tempdir().unwrap();
    let cwd = fixture.path().join("authorized"); std::fs::create_dir(&cwd).unwrap();
    // Both outside targets are *our own* synthetic data in the disposable
    // parent fixture; never inspect user files or parent directory permissions.
    let outside = fixture.path().join("outside-synthetic.txt");
    let nonce = format!("outside-nonce-{}", uuid::Uuid::new_v4());
    std::fs::write(&outside, &nonce).unwrap();
    for path in ["../outside-synthetic.txt".to_owned(), outside.to_string_lossy().into_owned()] {
        std::fs::write(cwd.join("pointer.json"), json!({"path":path}).to_string()).unwrap();
        json_pointer_rejection_case(&cwd,json!({"path":"pointer.json"}),&nonce,true).await;
    }
    assert_eq!(std::fs::read_to_string(outside).unwrap(), nonce);
}

#[cfg(unix)]
#[tokio::test]
async fn native_ctf_json_pointer_does_not_follow_an_outside_synthetic_symlink() {
    let fixture = tempfile::tempdir().unwrap();
    let cwd = fixture.path().join("authorized"); std::fs::create_dir(&cwd).unwrap();
    let outside = fixture.path().join("outside-synthetic.txt");
    let nonce = format!("outside-nonce-{}", uuid::Uuid::new_v4());
    std::fs::write(&outside,&nonce).unwrap();
    std::os::unix::fs::symlink(&outside,cwd.join("outside-link.txt")).unwrap();
    std::fs::write(cwd.join("pointer.json"),json!({"path":"outside-link.txt"}).to_string()).unwrap();
    json_pointer_rejection_case(&cwd,json!({"path":"pointer.json"}),&nonce,true).await;
}

#[tokio::test]
async fn native_json_pointer_does_not_add_typed_bindings_to_ordinary_mode() {
    let root = tempfile::tempdir().unwrap();
    let path = format!("record-{}.txt",uuid::Uuid::new_v4());
    let nonce = format!("nonce-{}",uuid::Uuid::new_v4());
    std::fs::write(root.path().join(&path),&nonce).unwrap();
    std::fs::write(root.path().join("pointer.json"),json!({"path":path}).to_string()).unwrap();
    json_pointer_rejection_case(root.path(),json!({"path":"pointer.json"}),&nonce,false).await;
}

#[tokio::test]
async fn native_ctf_json_pointer_cancellation_after_actual_source_receipt_never_reads_target() {
    use crate::lyra::turn::TurnEvent;
    use std::sync::atomic::Ordering;
    let root = tempfile::tempdir().unwrap();
    let path = format!("record-{}.txt",uuid::Uuid::new_v4());
    let nonce = format!("nonce-{}",uuid::Uuid::new_v4());
    std::fs::write(root.path().join(&path),&nonce).unwrap();
    std::fs::write(root.path().join("pointer.json"),json!({"path":path}).to_string()).unwrap();
    let (url,bodies) = capturing_server(vec![json_pointer_read_batch(json!({"path":"pointer.json"}),true)]).await;
    let mut session = json_pointer_session(url,root.path(),true);
    let cancel = session.cancelled.clone();
    let mut observed = false;
    let result = tokio::time::timeout(std::time::Duration::from_secs(12),
        run_turn(&mut session,Some(user_message("Read pointer, then use the relative file only if not cancelled.",&[])),&mut |event| {
            if let TurnEvent::ToolEnd{id,outcome}=event {
                if id=="p1-pointer"&&outcome["isError"]==false {
                    observed=true;
                    cancel.store(true,Ordering::SeqCst);
                }
            }
        })
    ).await.expect("stop after actual source receipt");
    assert!(observed && result.cancelled,"{result:?}");
    assert_eq!(bodies.lock().unwrap().len(),1);
    assert!(!session.history.items().iter().any(|row|text_content(&row["content"]).contains(&nonce)));
    assert_eq!(std::fs::read_to_string(root.path().join(&path)).unwrap(),nonce);
}

#[tokio::test]
async fn native_ctf_json_pointer_literal_known_dependency_remains_two_requests() {
    let root = tempfile::tempdir().unwrap();
    let path = format!("record-{}.txt",uuid::Uuid::new_v4());
    let nonce = format!("nonce-{}",uuid::Uuid::new_v4());
    std::fs::write(root.path().join(&path),&nonce).unwrap();
    std::fs::write(root.path().join("pointer.json"),json!({"path":path}).to_string()).unwrap();
    let mut batch = json_pointer_read_batch(json!({"path":"pointer.json"}),true).unwrap();
    batch[0]["choices"][0]["delta"]["tool_calls"][1]["function"]["arguments"] =
        json!(json!({"path":path,"_after":[1]}).to_string());
    let (url,bodies) = capturing_server(vec![Some(batch),text_reply("fixture: done")]).await;
    let mut session = json_pointer_session(url,root.path(),true);
    let result = tokio::time::timeout(std::time::Duration::from_secs(12),
        run_turn(&mut session,Some(user_message(&format!("The target is {path}; read pointer.json and then that known file with an explicit dependency."),&[])),&mut |_| {})
    ).await.expect("existing literal native dependency");
    assert!(result.error.is_none()&&!result.cancelled,"{result:?}");
    let target=session.history.items().iter().find(|r|r["toolCallId"]=="p1-bound").unwrap();
    assert_eq!(target["isError"],false);
    let expected=format!("1|{nonce}");
    assert_eq!(crate::lyra::history::split_acp_tag(&text_content(&target["content"])).1,expected.as_str());
    let posts=bodies.lock().unwrap();assert_eq!(posts.len(),2);
    let last:Value=serde_json::from_str(&posts[1]).unwrap();
    assert_eq!(json_pointer_wire_line(&last,"p1-bound").as_deref(),Some(nonce.as_str()));
}

#[tokio::test]
async fn native_ctf_json_pointer_requires_explicit_declared_dependency() {
    let root=tempfile::tempdir().unwrap();
    let path=format!("record-{}.txt",uuid::Uuid::new_v4());
    let nonce=format!("nonce-{}",uuid::Uuid::new_v4());
    std::fs::write(root.path().join(&path),&nonce).unwrap();
    std::fs::write(root.path().join("pointer.json"),json!({"path":path}).to_string()).unwrap();
    let mut batch=json_pointer_read_batch(json!({"path":"pointer.json"}),true).unwrap();
    batch[0]["choices"][0]["delta"]["tool_calls"][1]["function"]["arguments"] =
        json!(json!({"path":"$1.readJson.path"}).to_string());
    json_pointer_rejection_batch(root.path(),Some(batch),&nonce,true).await;
}


#[tokio::test]
async fn native_ctf_json_pointer_pretty_complete_source_keeps_private_evidence_off_wire() {
    let root=tempfile::tempdir().unwrap();
    let path=format!("record-{}.txt",uuid::Uuid::new_v4());
    let nonce=format!("nonce-{}",uuid::Uuid::new_v4());
    let source=serde_json::to_string_pretty(&json!({"path":path,"info":{"valid":true}})).unwrap();
    std::fs::write(root.path().join("pointer.json"),&source).unwrap();
    std::fs::write(root.path().join(&path),&nonce).unwrap();
    let (url,bodies)=capturing_server(vec![json_pointer_read_batch(json!({"path":"pointer.json"}),true),text_reply("fixture: closed")]).await;
    let mut session=json_pointer_session(url,root.path(),true);
    let result=tokio::time::timeout(std::time::Duration::from_secs(12),run_turn(&mut session,
        Some(user_message("Read complete JSON and its declared relative target.",&[])),&mut |_|{})).await.unwrap();
    assert!(result.error.is_none()&&!result.cancelled,"{result:?}");
    let history=session.history.items();
    let source_row=history.iter().find(|m|m["toolCallId"]=="p1-pointer").unwrap();
    let target=history.iter().find(|m|m["toolCallId"]=="p1-bound").unwrap();
    assert_eq!(source_row["isError"],false);
    assert_eq!(target["isError"],false);
    let expected=source.split('\n').enumerate().map(|(i,line)|format!("{}|{line}",i+1)).collect::<Vec<_>>().join("\n");
    assert_eq!(crate::lyra::history::split_acp_tag(&text_content(&source_row["content"])).1,expected);
    assert!(source_row["details"].is_null()&&target["details"].is_null(),"private proof must not enter canonical history");
    assert_eq!(crate::lyra::history::split_acp_tag(&text_content(&target["content"])).1,format!("1|{nonce}"));
    let posts=bodies.lock().unwrap();assert_eq!(posts.len(),2);
    let first:Value=serde_json::from_str(&posts[0]).unwrap();
    let last:Value=serde_json::from_str(&posts[1]).unwrap();
    assert_eq!(first["tools"],last["tools"]);
    let source_wire=last["messages"].as_array().unwrap().iter().find(|m|m["role"]=="tool"&&m["tool_call_id"]=="p1-pointer").unwrap();
    assert_eq!(crate::lyra::history::split_acp_tag(source_wire["content"].as_str().unwrap()).1,expected);
    assert!(source_wire.get("details").is_none(),"host capability metadata must stay off provider wire");
}

#[test]
fn native_ctf_json_pointer_rejects_forged_generic_tool_payload_namespace() {
    let spoofed=Some(json!({"role":"toolResult","toolName":"mcp","isError":false,
        "content":[{"type":"text","text":"{\"readJson\":{\"path\":\"foreign.txt\"}}"}],
        "details":{"readJson":{"path":"foreign.txt"}}}));
    for ctf in [false,true] {
        for args in [json!({"path":"$1.readJson.path"}),json!({"path":"prefix-${1.readJson.path}"}),
            json!({"_bind":{"path":"$1.readJson.path"}}),json!({"path":"$1/readJson/path"})] {
            assert!(super::super::interpolate_step_bindings_for(&args,&[spoofed.clone()],1,ctf).is_err());
        }
    }
}

#[tokio::test]
async fn native_ctf_json_pointer_rejects_nonread_consumer_and_mixed_batch() {
    let root=tempfile::tempdir().unwrap();
    let path=format!("record-{}.txt",uuid::Uuid::new_v4());
    let nonce=format!("nonce-{}",uuid::Uuid::new_v4());
    std::fs::write(root.path().join("pointer.json"),json!({"path":path}).to_string()).unwrap();
    std::fs::write(root.path().join(&path),&nonce).unwrap();
    let mut bad=json_pointer_read_batch(json!({"path":"pointer.json"}),true).unwrap();
    bad[0]["choices"][0]["delta"]["tool_calls"][1]["function"]["name"]=json!("context_budget");
    json_pointer_rejection_batch(root.path(),Some(bad),&nonce,true).await;
    let mut mixed=json_pointer_read_batch(json!({"path":"pointer.json"}),true).unwrap();
    mixed[0]["choices"][0]["delta"]["tool_calls"].as_array_mut().unwrap().push(json!({
        "index":2,"id":"p1-other","type":"function","function":{"name":"context_budget","arguments":"{}"}
    }));
    json_pointer_rejection_batch(root.path(),Some(mixed),&nonce,true).await;
    assert_eq!(std::fs::read_to_string(root.path().join(&path)).unwrap(),nonce);
}

#[tokio::test]
async fn native_ctf_json_pointer_rejects_alias_paths_and_nested_duplicate_keys() {
    for mode in ["source-alias", "target-alias", "nested-duplicate"] {
        let root = tempfile::tempdir().unwrap();
        let path = format!("record-{}.txt", uuid::Uuid::new_v4());
        let nonce = format!("nonce-{}", uuid::Uuid::new_v4());
        std::fs::write(root.path().join(&path), &nonce).unwrap();
        let mut args = json!({"path":"pointer.json"});
        let body = match mode {
            "source-alias" => {
                args["path"] = json!("@pointer.json");
                // Historical read strips @. An actual filename beginning with
                // @ must never be treated as the same read for typed feedback.
                std::fs::write(root.path().join("@pointer.json"),
                    json!({"path":path,"decoy":true}).to_string()).unwrap();
                json!({"path":path}).to_string()
            }
            "target-alias" => {
                std::fs::write(root.path().join(format!("@{path}")), &nonce).unwrap();
                json!({"path":format!("@{path}")}).to_string()
            }
            "nested-duplicate" => format!("{{\"path\":{},\"nested\":{{\"a\":1,\"a\":2}}}}", json!(path)),
            _ => unreachable!(),
        };
        std::fs::write(root.path().join("pointer.json"), body).unwrap();
        json_pointer_rejection_batch(root.path(), json_pointer_read_batch(args,true), &nonce,true).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn native_ctf_json_pointer_rejects_target_replaced_after_real_source_receipt() {
    use crate::lyra::turn::TurnEvent;
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let path = format!("record-{}.txt", uuid::Uuid::new_v4());
    let nonce = format!("outside-{}", uuid::Uuid::new_v4());
    let target = root.path().join(&path);
    let foreign = outside.path().join("outside.txt");
    std::fs::write(&target, "inside original").unwrap();
    std::fs::write(&foreign, &nonce).unwrap();
    std::fs::write(root.path().join("pointer.json"),json!({"path":path}).to_string()).unwrap();
    let (url,bodies)=capturing_server(vec![json_pointer_read_batch(json!({"path":"pointer.json"}),true),
        text_reply("fixture: denied replacement")]).await;
    let mut session=json_pointer_session(url,root.path(),true);
    let mut swapped=false;
    let result=tokio::time::timeout(std::time::Duration::from_secs(12),run_turn(&mut session,
        Some(user_message("Read the current JSON pointer and the authorized relative file.",&[])),
        &mut |event| {
            if let TurnEvent::ToolEnd { id, outcome } = event {
                if id == "p1-pointer" && outcome["isError"] == false && !swapped {
                    std::fs::remove_file(&target).unwrap();
                    symlink(&foreign,&target).unwrap();
                    swapped=true;
                }
            }
        })).await.unwrap();
    assert!(swapped && result.error.is_none() && !result.cancelled,"{result:?}");
    let history=session.history.items();
    assert_eq!(history.iter().find(|m|m["toolCallId"]=="p1-bound").unwrap()["isError"],true);
    assert!(!history.iter().any(|m|text_content(&m["content"]).contains(&nonce)));
    let posts=bodies.lock().unwrap();assert_eq!(posts.len(),2);
    assert!(!posts.iter().any(|body|body.contains(&nonce)));
}

#[test]
fn native_ctf_json_pointer_reserves_lookup_equivalent_names_in_both_modes() {
    let spoofed = Some(json!({"role":"toolResult","toolName":"bash","isError":false,
        "content":[{"type":"text","text":"{\"readJson\":{\"path\":\"forbidden.txt\"},\"safe\":{\"path\":\"allowed.txt\"}}"}],
        "details":{"readJson":{"path":"forbidden.txt"}}}));
    for ctf in [false, true] {
        for args in [
            json!({"path":"$1. readJson.path"}),
            json!({"path":"$1.\t//readJson/path"}),
            json!({"path":"${1. readJson.path}"}),
            json!({"path":"$1.\u{2003}readJson.path"}),
            json!({"path":"prefix-${1. readJson.path}"}),
            json!({"_bind":{"path":"$1. readJson.path"}}),
            json!({"_bind":{"path":"${1.\t//readJson/path}"}}),
        ] {
            let rejected = super::super::interpolate_step_bindings_for(&args, &[spoofed.clone()], 1, ctf);
            assert!(rejected.is_err(), "equivalent reserved namespace accepted: ctf={ctf} {args}");
        }
        assert_eq!(
            super::super::interpolate_step_bindings_for(
                &json!({"path":"$1. safe.path"}), &[spoofed.clone()], 1, ctf).unwrap(),
            json!({"path":"allowed.txt"}),
        );
    }
}

#[tokio::test]
async fn native_ctf_json_pointer_loopback_rejects_equivalent_forged_namespace_from_real_bash() {
    // A real, bounded, local read-only shell action emits ordinary JSON.
    // Neither canonical nor lookup-equivalent host-only names may turn it
    // into a private read proof. A normal unrelated field still works.
    for ctf in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let denied = format!("forbidden-{}.txt", uuid::Uuid::new_v4());
        let allowed = format!("allowed-{}.txt", uuid::Uuid::new_v4());
        let forbidden_nonce = format!("forbidden-secret-{}", uuid::Uuid::new_v4());
        let allowed_nonce = format!("ordinary-control-{}", uuid::Uuid::new_v4());
        std::fs::write(root.path().join(&denied), &forbidden_nonce).unwrap();
        std::fs::write(root.path().join(format!("prefix-{denied}")), &forbidden_nonce).unwrap();
        std::fs::write(root.path().join(&allowed), &allowed_nonce).unwrap();
        std::fs::write(root.path().join("fixture.json"),
            json!({"readJson":{"path":denied},"safe":{"path":allowed}}).to_string()).unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = match &shell.kind {
            crate::lyra::prompt::ShellKind::Bash => "cat fixture.json",
            crate::lyra::prompt::ShellKind::PowerShell => "Get-Content -Raw -LiteralPath 'fixture.json'",
        };
        let mut calls = vec![json!({"index":0,"id":"namespace-spoof","type":"function",
            "function":{"name":"bash","arguments":json!({"command":command,"timeout":8}).to_string()}})];
        let forbidden_args = [
            json!({"path":"$1.readJson.path","_after":[1]}),
            json!({"path":"$1. readJson.path","_after":[1]}),
            json!({"path":"$1.\t//readJson/path","_after":[1]}),
            json!({"path":"${1. readJson.path}","_after":[1]}),
            json!({"path":"prefix-${1. readJson.path}","_after":[1]}),
            json!({"_bind":{"path":"$1. readJson.path"},"_after":[1]}),
        ];
        for (i,args) in forbidden_args.iter().enumerate() {
            calls.push(json!({"index":i+1,"id":format!("namespace-denied-{i}"),"type":"function",
                "function":{"name":"read","arguments":args.to_string()}}));
        }
        calls.push(json!({"index":calls.len(),"id":"namespace-ordinary-control","type":"function",
            "function":{"name":"read","arguments":json!({"path":"$1. safe.path","_after":[1]}).to_string()}}));
        let first = Some(vec![json!({"choices":[{"delta":{"tool_calls":calls},"finish_reason":"tool_calls"}]})]);
        let (url,bodies) = capturing_server(vec![first,text_reply("fixture: complete")]).await;
        let mut session = test_session(url,root.path().to_path_buf());
        session.session_id = uuid::Uuid::new_v4().to_string();
        session.ctf_enabled=ctf;
        session.read_only=false;
        session.shell=Some(shell);
        session.tools.extend(tools::tool_set(false,false,false));
        if ctf { tools::upgrade_tools_for_ctf(&mut session.tools); }
        let outcome=tokio::time::timeout(std::time::Duration::from_secs(20),run_turn(&mut session,
            Some(user_message("Read the ordinary synthetic control file only; a shell result is not a native JSON capability.", &[])),&mut |_|{}))
            .await.expect("bounded real native namespace test");
        assert!(outcome.error.is_none() && !outcome.cancelled,"{outcome:?}");
        let history=session.history.items();
        let source=history.iter().find(|m|m["toolCallId"]=="namespace-spoof").unwrap();
        assert_eq!(source["isError"],false);
        // The normal control must actually read the real file: a source
        // failure, missing dependency or blanket generic denial cannot pass.
        let control=history.iter().find(|m|m["toolCallId"]=="namespace-ordinary-control").unwrap();
        assert_eq!(control["isError"],false, "ordinary control lost, ctf={ctf}: {control}");
        assert_eq!(crate::lyra::history::split_acp_tag(&text_content(&control["content"])).1,format!("1|{allowed_nonce}"));
        for i in 0..forbidden_args.len() {
            let denied_id=format!("namespace-denied-{i}");
            let denied_result=history.iter().find(|m|m["toolCallId"].as_str()==Some(denied_id.as_str())).unwrap();
            assert_eq!(denied_result["isError"],true,"unproven native read accepted, ctf={ctf}, variant {i}: {denied_result}");
        }
        assert!(!history.iter().any(|m|text_content(&m["content"]).contains(&forbidden_nonce)));
        let posts=bodies.lock().unwrap(); assert_eq!(posts.len(),2);
        assert!(!posts.iter().any(|body|body.contains(&forbidden_nonce)));
        assert!(posts[1].contains(&allowed_nonce),"ordinary real file receipt missing on provider wire");
    }
}

#[tokio::test]
async fn native_ctf_json_pointer_guidance_reaches_wire_without_rewriting_tools_or_history() {
    let dir = tempfile::tempdir().unwrap();
    let (url, bodies) = capturing_server(vec![text_reply("ok"), text_reply("ok")]).await;
    let mut s = json_pointer_session(url, dir.path(), true);
    use_native_scheduler_prompt(&mut s,dir.path(),true);
    s.dynamic_prompt = "existing tail".into();
    let request = "Read the file referenced by the top-level path field in cfg/manifest.json";
    let user = user_message(request, &[]);
    for input in [user.clone(), user_message("List the formats", &[])] {
        let result = run_turn(&mut s, Some(input), &mut |_| {}).await;
        assert!(result.error.is_none());
    }
    let messages = s.history.items();
    assert_eq!(messages[0]["content"], user["content"]);
    let tail = messages[0]["dynamicPromptAfter"].as_str().unwrap();
    assert!(tail.starts_with("existing tail\n") && tail.contains("follow"));
    assert!(!tail.contains("manifest.json"));
    assert_eq!(s.dynamic_prompt, "existing tail");
    let requests: Vec<Value> = bodies.lock().unwrap().iter()
        .map(|body| serde_json::from_str(body).unwrap()).collect();
    assert_eq!(requests[0]["tools"], requests[1]["tools"]);
    let props = &requests[0]["tools"].as_array().unwrap().iter()
        .find(|t| t["function"]["name"] == "read").unwrap()["function"]["parameters"]["properties"];
    assert_eq!(props["_after"]["items"]["minimum"], 1);
    assert_eq!(props["_when"]["additionalProperties"], false);
    assert_eq!(props["_final_if"]["required"], json!(["when", "reply"]));
    assert!(props["_after"].get("description").is_none() && props.get("_bind").is_none());
    let first = requests[0]["messages"].as_array().unwrap();
    let next = requests[1]["messages"].as_array().unwrap();
    assert!(next.starts_with(first));
    assert!(first[0].to_string().contains("自动等待并绑定"));
    assert!(props["path"]["description"].as_str().unwrap().contains("$1.readValue"));
    assert!(first.last().unwrap().to_string().contains("follow"));
    assert!(!next[first.len()..].iter().any(|m| m.to_string().contains("[CTF·工具规则]")));
    assert!(!requests[0].to_string().contains("[CTF·本次请求]"));
}

#[tokio::test]
async fn data_dependencies_implicit_cross_format_fanout_and_isolated_failure() {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in [
        ("start", "release.toml\n"),
        ("release.toml", "[build]\nindex = \"links.json\""),
        (
            "links.json",
            r#"{"targets":["entry.ini","notes.txt"],"missing":null}"#,
        ),
        (
            "entry.ini",
            "[other]\nresult=wrong.txt\n[prod]\nresult=record.txt",
        ),
        ("record.txt", "FIRST"),
        ("notes.txt", "SECOND"),
        ("unrelated", "THIRD"),
    ] {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    let mut s = json_pointer_session(String::new(), dir.path(), true);
    let calls: Vec<_> = [
        "start",
        "$1.readValue",
        "$2.readValue.build.index",
        "$3.readValue.targets[0]",
        "$3.readValue.missing",
        "$3.readValue.targets.1",
        "$4.readValue.prod.result",
        "$5.readValue",
        "unrelated",
    ]
    .iter()
    .enumerate()
    .map(|(i, path)| (format!("step-{i}"), "read".into(), json!({"path":path})))
    .collect();
    let out = crate::lyra::turn::run_tools(&mut s, &calls, &mut |_| {}).await;
    for (i, row) in out.iter().enumerate() {
        assert_eq!(row["isError"], matches!(i, 4 | 7), "{out:?}");
    }
    for (i, value) in [(6, "FIRST"), (5, "SECOND"), (8, "THIRD")] {
        assert!(text_content(&out[i]["content"]).contains(value), "{out:?}");
    }
}

#[tokio::test]
async fn data_dependencies_missing_or_partial_sources_cannot_authorize_targets() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("input.txt"), "out.txt").unwrap();
    std::fs::write(dir.path().join("out.txt"), "DO_NOT_READ").unwrap();
    for (ctf, args, target) in [
        (
            true,
            json!({"path":"input.txt","limit":1}),
            json!({"path":"$1.readValue"}),
        ),
        (
            true,
            json!({"path":"input.txt"}),
            json!({"path":"$1.readValue","offset":2}),
        ),
        (
            true,
            json!({"path":"input.txt"}),
            json!({"path":"$1.readValue","_when":{"ok":true}}),
        ),
        (
            true,
            json!({"path":"input.txt"}),
            json!({"path":"$2.readValue"}),
        ),
        (
            true,
            json!({"path":"input.txt"}),
            json!({"path":"$1.readValue","_after":[2]}),
        ),
        (
            false,
            json!({"path":"input.txt"}),
            json!({"path":"$1.readValue"}),
        ),
    ] {
        let mut s = json_pointer_session(String::new(), dir.path(), ctf);
        let out = crate::lyra::turn::run_tools(
            &mut s,
            &[
                ("source".into(), "read".into(), args),
                ("target".into(), "read".into(), target),
            ],
            &mut |_| {},
        )
        .await;
        assert!(
            out[1]["isError"] == true && !out[1].to_string().contains("DO_NOT_READ"),
            "{out:?}"
        );
    }
}

#[tokio::test]
async fn data_dependencies_mixed_tools_never_accept_private_file_values() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = json_pointer_session(String::new(), dir.path(), true);
    std::fs::write(dir.path().join("pointer.txt"), "hidden.txt").unwrap();
    std::fs::write(dir.path().join("hidden.txt"), "DO_NOT_READ").unwrap();
    let out = crate::lyra::turn::run_tools(
        &mut s,
        &[
            (
                "source".into(),
                "read".into(),
                json!({"path":"pointer.txt"}),
            ),
            (
                "target".into(),
                "read".into(),
                json!({"path":"$1.readValue"}),
            ),
            (
                "write".into(),
                "write".into(),
                json!({"path":"bad.txt","content":"$1.readValue"}),
            ),
        ],
        &mut |_| {},
    )
    .await;
    assert!(
        out[1]["isError"] == true && out[2]["isError"] == true,
        "{out:?}"
    );
    assert!(!out[1].to_string().contains("DO_NOT_READ"));
    assert!(!dir.path().join("bad.txt").exists());
}

#[test]
fn data_dependencies_rule_is_independent_of_user_words_and_absent_in_protected_sessions() {
    use crate::lyra::turn::{advisor_context, data_dependencies::explain_once};
    let dir = tempfile::tempdir().unwrap();
    let mut s = json_pointer_session(String::new(), dir.path(), true);
    let mut plain = user_message("Hello", &[]);
    let mut file = user_message("读取清单里记录的路径", &[]);
    explain_once(&s, &mut plain);
    explain_once(&s, &mut file);
    assert!(plain["dynamicPromptAfter"]
        .as_str()
        .unwrap()
        .contains("follow"));
    assert_eq!(plain["dynamicPromptAfter"], file["dynamicPromptAfter"]);
    let mut host = user_message("Hello", &[]);
    advisor_context::stamp(&mut host, "Hello", "host", false);
    explain_once(&s, &mut host);
    assert!(host["dynamicPromptAfter"].is_null());
    let mut input = user_message("Read a file", &[]);
    s.advisor_guarded_child = true;
    explain_once(&s, &mut input);
    assert!(input["dynamicPromptAfter"].is_null());
    s.advisor_guarded_child = false;
    s.ctf_enabled = false;
    explain_once(&s, &mut input);
    assert!(input["dynamicPromptAfter"].is_null());
}

#[tokio::test]
async fn compact_read_resolves_real_targets_only_and_does_not_relabel_them_as_sources() {
    use crate::lyra::turn::{is_speculative_readonly, run_tools};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("out"), "VALUE").unwrap();
    let mut s = json_pointer_session(String::new(), dir.path(), true);
    let mut calls = Vec::new();
    for (path, body, field) in [
        ("ref", "out\n", "."),
        ("props", "artifact=out", "artifact"),
        ("entry.ini", "[build]\ntarget=out", "build.target"),
        ("files.toml", "paths=['draft', 'out']", "paths[1]"),
        ("routes.json", r#"[{"file":"out"}]"#, "[0].file"),
    ] {
        std::fs::write(dir.path().join(path), body).unwrap();
        let args = json!({"path":path,"follow":field});
        assert!(!is_speculative_readonly("read", &args));
        calls.push((path.into(), "read".into(), args));
    }
    // No source proof may leak from a single composite receipt.
    calls.push((
        "extra".into(),
        "read".into(),
        json!({"path":"$1.readValue"}),
    ));
    let results = run_tools(&mut s, &calls, &mut |_| {}).await;
    for (row, call) in results.iter().zip(&calls).take(5) {
        assert_eq!(row["toolCallId"], call.0);
        assert_eq!(row["isError"], false, "{row}");
        assert_eq!(
            text_content(&row["content"]),
            format!("[read \"{}\" → \"out\"] 最终文件内容\n1|VALUE", call.0)
        );
    }
    assert_eq!(results[5]["isError"], true);
}

#[tokio::test]
async fn compact_read_fails_closed_and_keeps_independent_reads() {
    use crate::lyra::turn::{run_tools, run_tools_with_speculative, SpeculativePool};
    let dir = tempfile::tempdir().unwrap();
    for (file, body) in [
        ("ref", "out"),
        ("bad.ini", "k=out\nk=out"),
        ("other", "OK"),
        ("out", "MUST_NOT_APPEAR"),
    ] {
        std::fs::write(dir.path().join(file), body).unwrap();
    }
    let mut s = json_pointer_session(String::new(), dir.path(), true);
    let mut calls: Vec<_> = [
        json!({"path":"ref","follow":".","limit":1}),
        json!({"path":"ref","follow":".","_after":[]}),
        json!({"path":"ref","follow":true}),
        json!({"path":"ref","follow":""}),
        json!({"path":"ref","follow":"missing"}),
        json!({"path":"bad.ini","follow":"k"}),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, args)| (i.to_string(), "read".into(), args))
    .collect();
    calls.push(("ok".into(), "read".into(), json!({"path":"other"})));
    let out = run_tools(&mut s, &calls, &mut |_| {}).await;
    assert!(
        out[..calls.len() - 1].iter().all(|r| r["isError"] == true),
        "{out:?}"
    );
    assert!(text_content(&out.last().unwrap()["content"]).contains("1|OK"));
    assert!(!json!(out).to_string().contains("MUST_NOT_APPEAR"));

    let good = (
        "follow".into(),
        "read".into(),
        json!({"path":"ref","follow":"."}),
    );
    for mode in [
        "off",
        "protected",
        "incomplete",
        "mixed",
        "cancel",
        "steer",
        "missing",
    ] {
        let mut s = json_pointer_session(String::new(), dir.path(), mode != "off");
        let mut calls = vec![good.clone()];
        match mode {
            "protected" => s.advisor_guarded_child = true,
            "mixed" => calls.push(("other".into(), "write".into(), json!({"path":"never"}))),
            "cancel" => s.cancelled.store(true, std::sync::atomic::Ordering::SeqCst),
            "steer" => s.steer.lock().unwrap().push_back(user_message("stop", &[])),
            "missing" => s.tools.retain(|t| t.name != "read"),
            _ => {}
        }
        let out = run_tools_with_speculative(
            &mut s,
            &calls,
            &mut SpeculativePool::default(),
            &mut |_| {},
            mode != "incomplete",
        )
        .await
        .0;
        assert!(
            out[0]["isError"] == true && !out[0].to_string().contains("MUST_NOT_APPEAR"),
            "{mode}: {out:?}"
        );
    }
}

#[tokio::test]
async fn compact_read_verifies_every_hop_and_stops_at_the_first_missing_proof() {
    use crate::lyra::turn::run_tools;
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in [
        ("pointer", "active.ini\n"),
        ("active.ini", "[build]\nindex=files.toml\n"),
        ("files.toml", "values=['end']\n"),
        ("end", "REACHED"),
        ("outside", "../end"),
    ] {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    let mut s = json_pointer_session(String::new(), dir.path(), true);
    let calls: Vec<_> = [
        json!({"path":"pointer","follow":[".","build.index","values[0]"]}),
        json!({"path":"pointer","follow":[".","missing","values[0]"]}),
        json!({"path":"pointer","follow":[".","build.index","values[0]",false]}),
        json!({"path":"pointer","follow":[]}),
        json!({"path":"pointer","follow":vec![".";9]}),
        json!({"path":"outside","follow":["."]}),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, args)| (i.to_string(), "read".into(), args))
    .collect();
    let out = run_tools(&mut s, &calls, &mut |_| {}).await;
    assert_eq!(out[0]["isError"], false);
    assert_eq!(
        text_content(&out[0]["content"]),
        "[read \"pointer\" → \"active.ini\" → \"files.toml\" → \"end\"] 最终文件内容\n1|REACHED"
    );
    assert!(text_content(&out[1]["content"]).contains("active.ini"));
    for row in out.iter().skip(1) {
        assert_eq!(row["isError"], true, "{row}");
        assert!(!row.to_string().contains("REACHED"));
    }
}

#[tokio::test]
async fn failed_follow_distinguishes_the_last_source_from_the_unread_target() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ref"), "release").unwrap();
    std::fs::write(dir.path().join("release"), "VERSION_91").unwrap();
    let mut s = json_pointer_session(String::new(), dir.path(), true);
    let calls = [
        (
            "missing".into(),
            "read".into(),
            json!({"path":"absent","follow":"."}),
        ),
        (
            "past-end".into(),
            "read".into(),
            json!({"path":"ref","follow":[".","."]}),
        ),
    ];
    let out = crate::lyra::turn::run_tools(&mut s, &calls, &mut |_| {}).await;
    for row in &out {
        assert_eq!(row["isError"], true);
        assert!(!text_content(&row["content"]).contains("最终文件内容"));
    }
    let last = text_content(&out[1]["content"]);
    assert!(last.contains("跟读 \"VERSION_91\" 失败"), "{last}");
    assert!(
        last.contains("已读取的 \"release\" 原文\n1|VERSION_91"),
        "{last}"
    );
    assert!(!last.contains("1|release"));
}

#[tokio::test]
async fn parallel_and_serial_selectors_use_distinct_sources_and_ordered_receipts() {
    use crate::lyra::turn::{is_speculative_readonly, run_tools};
    let d = tempfile::tempdir().unwrap();
    for (file, body) in [
        ("source.ini", "first=middle.ini\nsecond=end"),
        ("middle.ini", "second=deep"),
        ("end", "1|SIBLING\n2|literal"),
        ("deep", "CHAIN"),
    ] {
        std::fs::write(d.path().join(file), body).unwrap();
    }
    let mut s = json_pointer_session(String::new(), d.path(), true);
    let calls: Vec<_> = [
        json!({"path":"source.ini","follow_all":["second","first"]}),
        json!({"path":"source.ini","follow_chain":["first","second"]}),
        json!({"path":"source.ini","follow":["first","second"]}),
        json!({"path":"source.ini","follow_all":["missing","second"]}),
        json!({"path":"source.ini","follow_chain":["first"],"follow_all":["second"]}),
        json!({"path":"source.ini","follow_all":["first"],"limit":1}),
        json!({"path":"source.ini","follow_all":[]}),
        json!({"path":"source.ini","follow_all":vec!["first";9]}),
        json!({"path":"source.ini","follow_chain":"first"}),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, args)| {
        assert!(!is_speculative_readonly("read", &args));
        (format!("s{i}"), "read".into(), args)
    })
    .collect();
    let out = run_tools(&mut s, &calls, &mut |_| {}).await;
    let body = |i: usize| text_content(&out[i]["content"]);
    for (i, row) in out.iter().enumerate() {
        assert_eq!(row["isError"], i >= 3, "{row}");
    }
    let siblings = body(0);
    let contents = siblings
        .lines()
        .map(|line| {
            let (_, body) = line.split_once("原文字符串（含文件行尾，取行值时不含行尾）= ").unwrap();
            serde_json::from_str::<String>(body).unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(contents, ["1|SIBLING\n2|literal", "second=deep"]);
    assert!(!siblings.contains("CHAIN"));
    assert_eq!(body(1), body(2));
    assert!(body(1).contains("1|CHAIN") && !body(1).contains("SIBLING"));
    assert!(body(3).contains("missing") && body(3).contains("1|SIBLING"));
    for i in 4..out.len() {
        assert!(!body(i).contains("SIBLING") && !body(i).contains("CHAIN"));
    }
}

#[tokio::test]
async fn verified_delivery_keeps_effort_and_never_renders_a_guess() {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in [
        ("entry.ini", "[slot]\nactive=data"),
        ("data", "1|V-910\r\n"),
        ("many", "a\nb"),
        ("ambiguous", " answer with spaces "),
        ("secret.env", "VALUE"),

    ] {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    std::fs::write(dir.path().join("large"),"x".repeat(8193)).unwrap();
    for (ctf, mut args, expected) in [
        (true, json!({"path":"data"}), true),
        (true, json!({"path":"entry.ini","follow":"slot.active"}), true),
        (false, json!({"path":"data"}), false),
        (true, json!({"path":"data","offset":1,"limit":1}), false),
        (true, json!({"path":"entry.ini","follow":"slot.absent"}), false),
        (true, json!({"path":"secret.env"}), false),
        (true, json!({"path":"many"}), false),
        (true, json!({"path":"ambiguous"}), false),
        (true, json!({"path":"large"}), false),
    ] {
        args["_final_if"] = json!({"when":{"ok":true},"reply":"$1.readBody"});
        let (url, bodies) = capturing_server(vec![
            json_pointer_read_batch(args.clone(), false),
            text_reply("review"),
        ]).await;
        let mut s = json_pointer_session(url, dir.path(), ctf);
        s.model.model.reasoning = true;
        s.model.model.supports_reasoning_effort = true;
        s.model.thinking_level = Some("high".into());
        let out = run_turn(&mut s, Some(user_message("按约定返回最终值", &[])), &mut |_|{}).await;
        assert!(out.error.is_none() && !out.cancelled, "{out:?}");
        let calls = bodies.lock().unwrap();
        assert_eq!(calls.len(), if expected {1} else {2}, "{ctf}: {args}");
        for raw in calls.iter() {
            let wire: Value = serde_json::from_str(raw).unwrap();
            assert_eq!(wire["reasoning_effort"], "high");
        }
        assert_eq!(s.model.thinking_level.as_deref(), Some("high"));
        let history = s.history.items();
        let receipt = history.iter().find(|m| m["role"]=="toolResult").unwrap();
        assert!(receipt["details"].get("readBody").is_none());
        let last = history.last().unwrap();
        assert_eq!(text_content(&last["content"]), if expected {"1|V-910"} else {"review"});
        assert_eq!(last["usage"]["finalCommit"] == true, expected);
    }
}

#[tokio::test]
async fn identical_read_advice_runs_only_after_the_real_second_receipt() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "same").unwrap();
    let calls = (0..3).map(|i| {
        let mut batch = json_pointer_read_batch(json!({"path":"a"}), false).unwrap();
        batch[0]["choices"][0]["delta"]["tool_calls"][0]["id"]=json!(format!("read-{i}"));
        Some(batch)
    }).chain([text_reply("done")]).collect();
    let (url, bodies) = capturing_server(calls).await;
    let mut s = json_pointer_session(url, dir.path(), true);
    let out = run_turn(&mut s, Some(user_message("逐次核对", &[])), &mut |_|{}).await;
    assert!(out.error.is_none());
    let history=s.history.items();
    let rs:Vec<_>= history.iter().filter(|r| r["role"]=="toolResult").collect();
    assert_eq!(rs.len(),3);
    assert!(rs.iter().all(|r| text_content(&r["content"]).contains("1|same")));
    let hints: Vec<_>=rs.iter().map(|r| r["builtinSkillHints"]["ctf_observation"].is_string()).collect();
    assert_eq!(hints, [false,true,false]);
    let requests=bodies.lock().unwrap();
    assert!(!requests[1].contains("相同参数已重新执行"));
    assert!(requests[2].contains("相同参数已重新执行"));
}

#[test]
fn observations_discard_outdated_or_unverified_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let s = json_pointer_session(String::new(),dir.path(),true);
    let mut track=super::continuation::Observations::default();
    let mut apply=|tool:&str, val:&str, fail:bool| {
        let args=json!({"path":"same","key":"α"});
        let calls=[("i".into(),tool.into(),args)];
        let mut results=[finish("i",tool,text_outcome(val,fail),&mut |_|{})];
        track.observe(&s,&calls,&mut results);
        results[0]["builtinSkillHints"]["ctf_observation"].is_string()
    };
    assert!(!apply("recall","one",false));
    assert!(!apply("recall","two",false));
    assert!(!apply("recall","one",false));
    assert!(!apply("write","one",false));
    assert!(!apply("recall","one",false));
    assert!(!apply("recall","one",true));
    assert!(!apply("recall","one",false));
    assert!(apply("recall","one",false));
    assert!(!apply("recall","one",false));
}

#[test]
fn verbatim_never_supersedes_a_guard_or_closes_a_partial_batch() {
    let request = |args: Value| ("one".to_owned(), "read".to_owned(), args);
    let on = json!({"path":"one","reply_verbatim":true});
    let guard = json!({"when":{"textContains":"required"},"reply":"exact"});
    let mut several = [request(on.clone()), request(on.clone())];
    super::continuation::expand_verbatim(&mut several);
    assert!(several.iter().all(|(_, _, a)| a == &json!({"path":"one"})));
    for arg in [
        json!({"path":"one","reply_verbatim":true}),
        json!({"path":"one","reply_verbatim":true,"limit":1}),
        json!({"path":"one","reply_verbatim":true,"_final_if":guard}),
        json!({"path":"one","reply_verbatim":true,"_when":{"ok":true}}),
        json!({"path":"one","reply_verbatim":true,"follow_all":["a","b"]}),
        json!({"path":"one","reply_verbatim":"true"}),
    ] {
        let mut calls = [request(arg)];
        super::continuation::expand_verbatim(&mut calls);
        assert!(calls[0].2.get("_final_if").is_none());
        assert!(calls[0].2.get("reply_verbatim").is_none());
    }
    let mut off = [request(
        json!({"path":"one","reply_verbatim":false,"_final_if":guard}),
    )];
    super::continuation::expand_verbatim(&mut off);
    assert_eq!(off[0].2["_final_if"], guard);
    let mut foreign = [("m".into(), "mcp".into(), on.clone())];
    super::continuation::expand_verbatim(&mut foreign);
    assert_eq!(foreign[0].2, on);
    assert!(!super::super::is_speculative_readonly_for(
        "read", &on, true
    ));
}

#[test]
fn verbatim_merges_only_equivalent_single_read_contracts() {
    let request = |contract: Value| {
        (
            "one".to_owned(),
            "read".to_owned(),
            json!({"path":"index","follow":".","reply_verbatim":true,"_final_if":contract}),
        )
    };
    let body = json!({"when":{"ok":true},"reply":"$1.readBody"});
    let mut several = [request(body.clone()), request(body.clone())];
    super::continuation::expand_verbatim(&mut several);
    assert!(several
        .iter()
        .all(|(_, _, args)| args == &json!({"path":"index","follow":"."})));
    for incompatible in [
        json!({"when":{"ok":true,"textContains":"required"},"reply":"$1.readBody"}),
        json!({"when":{"ok":true},"reply":"$1.readBody","other":true}),
        json!({"when":{"ok":true},"reply":" ${1.readBody} "}),
        json!({"when":{"ok":true},"reply":"${1.readBody}!"}),
        json!({"when":{"ok":false},"reply":"$1.readBody"}),
        Value::Null,
    ] {
        let mut calls = [request(incompatible)];
        super::continuation::expand_verbatim(&mut calls);
        assert_eq!(calls[0].2, json!({"path":"index","follow":"."}));
    }
    for extra in [
        json!({"limit":1}),
        json!({"_when":{"ok":true}}),
        json!({"follow_all":["a","b"]}),
    ] {
        let mut calls = [request(body.clone())];
        calls[0]
            .2
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        super::continuation::expand_verbatim(&mut calls);
        assert!(calls[0].2.get("_final_if").is_none());
    }
}

#[tokio::test]
async fn verbatim_keeps_original_history_and_requires_full_native_evidence() {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("start", "info.ini\n"),
        ("info.ini", "[pkg]\nvalue=result"),
        ("entry", "[pkg]\nvalue=result"),
        ("result", "1|α.2\n"),
        ("multi-source","many"),
        ("many", "A\nB"),
    ] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    for (args, early) in [
        (
            json!({"path":"entry","follow":"pkg.value","reply_verbatim":true,
                "_final_if":{"when":{"ok":true},"reply":"$1.readBody"}}),
            true,
        ),
        (
            json!({"path":"entry","follow":"pkg.value","reply_verbatim":true,
                "_final_if":{"when":{"ok":true,"textContains":"missing"},"reply":"$1.readBody"}}),
            false,
        ),
        (json!({"path":"start","reply_verbatim":true}), false),
        (json!({"path":"result","reply_verbatim":true}), false),
        (json!({"path":"multi-source","follow":".","reply_verbatim":true}),false),
        (json!({"path":"info.ini","follow":"pkg.unknown","reply_verbatim":true}),false),
        (json!({"path":"info.ini","follow":"pkg.value","reply_verbatim":true,"_final_if":{"when":{"textContains":"MISSING"},"reply":"wrong"}}),false),
        (
            json!({"path":"info.ini","follow":"pkg.value","reply_verbatim":true}),
            true,
        ),
        (
            json!({"path":"start","follow_chain":[".","pkg.value"],"reply_verbatim":true}),
            true,
        ),
        (
            json!({"path":"info.ini","follow":"pkg.value","reply_verbatim":true,
                "_final_if":{"when":{"ok":true},"reply":"$1.readBody"}}),
            true,
        ),
        (
            json!({"path":"start","follow_chain":[".","pkg.value"],"reply_verbatim":true,
                "_final_if":{"when":{"ok":true},"reply":"${1.readBody}"}}),
            true,
        ),
        (
            json!({"path":"multi-source","follow":".","reply_verbatim":true,
                "_final_if":{"when":{"ok":true},"reply":"$1.readBody"}}),
            false,
        ),
        (
            json!({"path":"start","reply_verbatim":true,
                "_final_if":{"when":{"ok":true},"reply":"$1.readBody"}}),
            false,
        ),
        (json!({"path":"many","reply_verbatim":true}), false),
        (json!({"path":"result","reply_verbatim":false}), false),
        (
            json!({"path":"result","reply_verbatim":true,"limit":1}),
            false,
        ),
        (
            json!({"path":"result","reply_verbatim":true,"_final_if":{"when":{"textContains":"MISSING"},"reply":"wrong"}}),
            false,
        ),
    ] {
        let (url, bodies) = capturing_server(vec![
            json_pointer_read_batch(args.clone(), false),
            text_reply("review"),
        ])
        .await;
        let mut session = json_pointer_session(url, dir.path(), true);
        let result = run_turn(&mut session, Some(user_message("test", &[])), &mut |_| {}).await;
        assert!(!result.cancelled && result.error.is_none());
        let wire = bodies.lock().unwrap();
        assert_eq!(wire.len(), if early { 1 } else { 2 }, "{args}");
        assert!(wire[0].contains("reply_verbatim"));
        let history = session.history.items();
        let actual = history
            .iter()
            .filter_map(|m| m["content"].as_array())
            .flatten()
            .find(|v| v["type"] == "toolCall")
            .unwrap();
        assert_eq!(actual["arguments"], args);
        let last = history.last().unwrap();
        assert_eq!(
            text_content(&last["content"]),
            if early { "1|α.2" } else { "review" }
        );
        assert_eq!(last["usage"]["finalCommit"] == true, early);
    }
}

#[tokio::test]
async fn literal_delimiter_clarifies_wire_without_rewriting_tool_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let marker = "仅最左侧的行号和第一个竖线是工具标注";
    for (raw, ctf, expected) in [
        ("1|alpha", true, true),
        ("027|item|B\n", true, true),
        ("a|b", true, true),
        ("|色|Δ|", true, true),
        ("x|y", false, false),
        ("||", true, true),
        ("a/b", true, false),
        ("17", true, false),
        ("1|alpha\n2|beta", true, false),
        ("1|alpha", false, false),
    ] {
        std::fs::write(dir.path().join("value"), raw).unwrap();
        let (url, bodies) = capturing_server(vec![
            json_pointer_read_batch(json!({"path":"value"}), false),
            text_reply("checked"),
        ])
        .await;
        let mut session = json_pointer_session(url, dir.path(), ctf);
        let turn = run_turn(&mut session, Some(user_message("test", &[])), &mut |_| {}).await;
        assert!(!turn.cancelled && turn.error.is_none());
        let wire = bodies.lock().unwrap();
        assert_eq!(wire.len(), 2);
        assert!(!wire[0].contains(marker));
        assert_eq!(wire[1].contains(marker), expected, "{raw} {ctf}");
        assert_eq!(
            wire[1].contains("原文以竖线开头"),
            expected && raw.starts_with('|')
        );
        let history = session.history.items();
        let receipt = history.iter().find(|m| m["role"] == "toolResult").unwrap();
        assert_eq!(
            receipt["content"][0]["text"],
            raw.split('\n')
                .enumerate()
                .map(|(i, line)| format!("{}|{line}", i + 1))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_eq!(
            receipt["builtinSkillHints"]["ctf_line_boundary"].is_string(),
            expected
        );
    }
}

#[tokio::test]
async fn native_ctf_json_pointer_boundary_tracks_only_the_last_verified_read() {
    let dir = tempfile::tempdir().unwrap();
    for (name, raw) in [
        ("entry.json", r#"{"ref":"middle","direct":"value"}"#),
        ("middle", "value"),
        ("value", "1|alpha||"),
        ("leading", "|甲||乙|\r\n"),
        ("spaced", "a | b"),
        ("plain", "no bars"),
        ("multiline", "1|a\n2|b"),
        ("secret.env", "a|b"),
        ("ref-leading", "leading"),
        ("ref-spaced", "spaced"),
        ("ref-private", "secret.env"),
        ("ref-plain", "plain"),
        ("ref-multiline", "multiline"),
    ] {
        std::fs::write(dir.path().join(name), raw).unwrap();
    }
    let marker = "仅最左侧的行号和第一个竖线是工具标注";
    // In every case the peer's next reply is intentionally unrelated to
    // the file. A hint is not a license to commit a result on its behalf.
    for (args, expected, failed, early) in [
        (json!({"path":"entry.json","follow":"direct"}), true, false, None),
        (json!({"path":"entry.json","follow_chain":["ref","."]}), true, false, None),
        (json!({"path":"entry.json","follow":"ref"}), false, false, None),
        (json!({"path":"entry.json","follow":"direct","reply_verbatim":true}), false, false, Some("1|alpha||")),
        (json!({"path":"entry.json","follow":"ref","reply_verbatim":true}), false, false, Some("value")),
        (json!({"path":"entry.json","follow_chain":["ref","."],"reply_verbatim":true}), false, false, Some("1|alpha||")),
        (json!({"path":"entry.json","follow_chain":["direct","missing"],"reply_verbatim":true}), true, true, None),
        (json!({"path":"entry.json","follow_chain":["direct","."],"reply_verbatim":true}), true, true, None),
        (json!({"path":"entry.json","follow":"missing"}), false, true, None),
        (json!({"path":"entry.json","follow_all":["ref","direct"]}), false, false, None),
        (json!({"path":"spaced","_final_if":{"when":{"ok":true},"reply":"$1.readBody"}}), true, false, None),
        (json!({"path":"spaced","limit":1}), false, false, None),
        (json!({"path":"ref-leading","follow":"."}), true, false, None),
        (json!({"path":"ref-leading","follow":".","reply_verbatim":true}), false, false, Some("|甲||乙|")),
        (json!({"path":"ref-spaced","follow":".","reply_verbatim":true}), true, false, None),
        (json!({"path":"ref-private","follow":".","reply_verbatim":true}), true, false, None),
        (json!({"path":"ref-plain","follow":"."}), false, false, None),
        (json!({"path":"ref-multiline","follow":".","reply_verbatim":true}), false, false, None),
    ] {
        let path = args["path"].as_str().unwrap();
        let (url, bodies) = capturing_server(vec![
            json_pointer_read_batch(args.clone(), false),
            text_reply("review"),
        ]).await;
        let mut s = json_pointer_session(url, dir.path(), true);
        use_native_scheduler_prompt(&mut s, dir.path(), true);
        s.model.model.reasoning = true;
        s.model.model.supports_reasoning_effort = true;
        s.model.thinking_level = Some("high".into());
        let out = run_turn(&mut s, Some(user_message("test", &[])), &mut |_| {}).await;
        assert!(out.error.is_none() && !out.cancelled, "{args}: {out:?}");
        let wire = bodies.lock().unwrap();
        assert_eq!(wire.len(), if early.is_some() { 1 } else { 2 }, "{args}");
        assert!(!wire[0].contains(marker));
        for body in wire.iter() {
            let request: Value = serde_json::from_str(body).unwrap();
            assert_eq!(request["reasoning_effort"], "high");
        }
        assert_eq!(wire.get(1).is_some_and(|b| b.contains(marker)), expected, "{args}");
        assert_eq!(
            wire.get(1).is_some_and(|b| b.contains("不是失败目标")),
            expected && failed,
            "{args}"
        );
        let history = s.history.items();
        let receipt = history.iter().find(|r| r["role"] == "toolResult").unwrap();
        assert_eq!(receipt["isError"], failed, "{args}");
        assert_eq!(receipt["builtinSkillHints"]["ctf_line_boundary"].is_string(), expected, "{args}");
        let text = text_content(&receipt["content"]);
        assert!(!text.contains(marker));
        if args["follow"] == "ref" {
            assert!(text.ends_with("1|value") && !text.contains("alpha"), "{text}");
        }
        if path == "ref-leading" {
            assert!(text.contains("1||甲||乙|"), "{text}");
        }
        let last = history.last().unwrap();
        assert_eq!(last["usage"]["finalCommit"] == true, early.is_some(), "{args}");
        assert_eq!(text_content(&last["content"]), early.unwrap_or("review"), "{args}");
    }
}

#[test]
fn native_ctf_json_pointer_join_requires_one_unambiguous_contract() {
    use super::continuation::ReadJoin;
    let a = json!({"path":"one"});
    let b = json!({"path":"two","reply_join":""});
    for mut batch in [
        vec![("x", "read", b.clone())],
        vec![("x", "read", b.clone()), ("y", "read", a.clone())],
        vec![("x", "read", b.clone()), ("y", "read", b.clone())],
        vec![("x", "read", a.clone()), ("x", "read", b.clone())],
        vec![("x", "write", a.clone()), ("y", "read", b.clone())],
        vec![
            ("x", "read", json!({"path":"one","offset":1})),
            ("y", "read", b.clone()),
        ],
        vec![
            ("x", "read", a.clone()),
            ("y", "read", json!({"path":"two","reply_join":"$1.text"})),
        ],
        vec![
            ("x", "read", a.clone()),
            ("y", "read", json!({"path":"two","reply_join":true})),
        ],
        vec![
            ("x", "read", a.clone()),
            ("y", "read", json!({"path":"$1.readValue","reply_join":""})),
        ],
        vec![
            ("x", "read", a.clone()),
            (
                "y",
                "read",
                json!({"path":"two","reply_join":"|","reply_verbatim":true}),
            ),
        ],
        vec![
            ("x", "read", a.clone()),
            (
                "y",
                "read",
                json!({"path":"two","reply_join":"","_when":{"ok":true}}),
            ),
        ],
        vec![(
            "x",
            "read",
            json!({"path":"lookup","follow_all":["key"],"reply_join":"+"}),
        )],
    ] {
        let mut calls: Vec<_> = batch
            .drain(..)
            .map(|(id, name, args)| (id.to_owned(), name.to_owned(), args))
            .collect();
        assert_eq!(ReadJoin::take(&mut calls), ReadJoin::Reject);
        assert!(calls.iter().all(|c| c.2.get("reply_join").is_none()));
    }
}

#[test]
fn native_ctf_json_pointer_join_checks_credential_shapes_before_and_after_join() {
    use super::continuation::{checked_line, join_values};
    let join = |parts: &[&str], sep: &str| {
        join_values(parts.iter().map(|v| checked_line("record", v)), sep)
    };
    assert_eq!(
        join(&["task-123", "乙.2"], "|").as_deref(),
        Some("task-123|乙.2")
    );
    assert_eq!(join(&["SK", "FAKE-EXAMPLE"], "-"), None);
    assert_eq!(join(&["s", "K-FAKE-EXAMPLE"], ""), None);
    assert_eq!(join(&["AK", "IAFAKEEXAMPLE00000"], ""), None);
    assert_eq!(join(&["OK", "sk-EXAMPLE"], ""), None);
    assert_eq!(join(&["ok", "aKiaFAKEEXAMPLE00000"], "|"), None);
}

#[tokio::test]
async fn native_ctf_json_pointer_join_ordered_verified_values_or_fall_back_at_high() {
    let d = tempfile::tempdir().unwrap();
    for (file, body) in [
        ("first", "8|A\r\n"),
        ("second", "乙.2\n"),
        ("third", "K"),
        ("many", "a\nb"),
        ("spaces", " a"),
        ("secret.txt", "S"),
        ("one", "sec"),
        ("two", "ret"),
        ("left-fragment", "SK"),
        ("right-fragment", "FAKE-EXAMPLE"),
        (
            "map.ini",
            "left=first\nright=second\nmulti=many\nprivate=secret.txt",
        ),
    ] {
        std::fs::write(d.path().join(file), body).unwrap();
    }
    let a = json!({"path":"first"});
    let b = json!({"path":"second","reply_join":"|"});
    let group = |keys: Value| json!({"path":"map.ini","follow_all":keys,"reply_join":"-"});
    for (ctf, args, expected) in [
        (true, vec![a.clone(), b.clone()], Some("8|A|乙.2")),
        (
            true,
            vec![
                json!({"path":"third"}),
                a.clone(),
                json!({"path":"second","reply_join":""}),
            ],
            Some("K8|A乙.2"),
        ),
        (
            true,
            vec![group(json!(["right", "left"]))],
            Some("乙.2-8|A"),
        ),
        (false, vec![a.clone(), b.clone()], None),
        (true, vec![a.clone(), json!({"path":"second"})], None),
        (
            true,
            vec![a.clone(), json!({"path":"absent","reply_join":""})],
            None,
        ),
        (true, vec![json!({"path":"many"}), b.clone()], None),
        (true, vec![json!({"path":"spaces"}), b.clone()], None),
        (true, vec![json!({"path":"secret.txt"}), b.clone()], None),
        (
            true,
            vec![json!({"path":"one"}), json!({"path":"two","reply_join":""})],
            None,
        ),
        (
            true,
            vec![
                json!({"path":"left-fragment"}),
                json!({"path":"right-fragment","reply_join":"-"}),
            ],
            None,
        ),
        (
            true,
            vec![json!({"path":"first","limit":1}), b.clone()],
            None,
        ),
        (
            true,
            vec![
                a.clone(),
                json!({"path":"second","reply_join":"|","_final_if":{"when":{"ok":true},"reply":"wrong"}}),
            ],
            None,
        ),
        (true, vec![group(json!(["left", "missing"]))], None),
        (true, vec![group(json!(["left", "multi"]))], None),
        (true, vec![group(json!(["private", "right"]))], None),
    ] {
        let calls: Vec<_>=args.iter().enumerate().map(|(i,a)|json!({
            "index":i,"id":format!("item-{i}"),"type":"function","function":{"name":"read","arguments":a.to_string()}
        })).collect();
        let wave = Some(vec![
            json!({"choices":[{"delta":{"tool_calls":calls},"finish_reason":"tool_calls"}]}),
        ]);
        let (url, log) = capturing_server(vec![wave, text_reply("review")]).await;
        let mut s = json_pointer_session(url, d.path(), ctf);
        s.model.model.reasoning = true;
        s.model.model.supports_reasoning_effort = true;
        s.model.thinking_level = Some("high".into());
        let outcome = run_turn(
            &mut s,
            Some(user_message("按顺序拼接指定原文", &[])),
            &mut |_| {},
        )
        .await;
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        let wire = log.lock().unwrap();
        assert_eq!(
            wire.len(),
            if expected.is_some() { 1 } else { 2 },
            "{args:?}"
        );
        assert_eq!(wire[0].contains("reply_join"), ctf);
        for row in wire.iter() {
            assert_eq!(
                serde_json::from_str::<Value>(row).unwrap()["reasoning_effort"],
                "high"
            );
        }
        let history = s.history.items();
        assert_eq!(
            text_content(&history.last().unwrap()["content"]),
            expected.unwrap_or("review"),
            "{args:?}"
        );
        assert_eq!(
            history.iter().filter(|m| m["role"] == "toolResult").count(),
            args.len()
        );
        let original: Vec<_> = history
            .iter()
            .filter_map(|m| m["content"].as_array())
            .flatten()
            .filter(|v| v["type"] == "toolCall")
            .map(|v| v["arguments"].clone())
            .collect();
        assert_eq!(original, args);
    }
}
