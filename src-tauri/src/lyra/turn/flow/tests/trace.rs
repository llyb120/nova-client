use super::*;

fn read(path: &str) -> Value {
    json!({"tool":"read","args":{"path":path,"limit":1}})
}

fn files(dir: &std::path::Path) {
    for name in ["a","b","c","d","e","f","g"] {
        std::fs::write(dir.join(format!("{name}.txt")),format!("proof-{name}\nprivate-second-line")).unwrap();
    }
}

const TASK: &str = "逐个读取 a.txt、b.txt、c.txt、d.txt、e.txt、f.txt 的首行";

async fn run(s: &mut Session, q: &str, requests: Vec<Vec<Value>>) -> (Vec<String>, Vec<String>) {
    let mut replies: Vec<_> = requests.into_iter().map(model_calls).collect();
    replies.push(text_reply("summary"));
    let (url, captured) = capturing_server(replies).await;
    s.model.model.base_url = url;
    let mut reads = vec![];
    let out = run_turn(s, Some(user_message(q, &[])), &mut |event| {
        if let TurnEvent::ToolStart { name, args, .. } = event {
            if name == "read" { reads.push(args["path"].as_str().unwrap().to_owned()); }
        }
    }).await;
    assert!(out.error.is_none(), "{out:?}");
    let bodies = captured.lock().unwrap().clone();
    (bodies, reads)
}

fn book(dir: &std::path::Path) -> String {
    let path = std::fs::read_dir(dir.join("sessions/.flow-learn-v1")).unwrap()
        .flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "json")).unwrap();
    std::fs::read_to_string(path).unwrap()
}

fn legacy(dir: &std::path::Path) -> Session {
    let mut s = learning_session(dir);
    s.tools = crate::lyra::turn::tests::test_session(String::new(),dir.into()).tools;
    s.tools.extend(tools::tool_set(false, false, false));
    assert!(!enabled(&s.tools));
    s
}

#[tokio::test]
async fn off_before_and_after_learning_has_identical_wire_messages_and_no_book_writes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    files(dir);
    let paths = ["a.txt","b.txt","c.txt","d.txt","e.txt","f.txt"];
    let serial = || paths.iter().map(|p|vec![read(p)]).collect();
    let (before, calls) = run(&mut legacy(dir), TASK, serial()).await;
    assert_eq!(calls, paths);
    assert_eq!(before.len(),7);
    assert!(!dir.join("sessions/.flow-learn-v1").exists());

    let mut cold = learning_session(dir);
    let (requests, calls) = run(&mut cold,TASK,vec![vec![read("a.txt")],vec![read("b.txt")]]).await;
    assert_eq!(calls, paths, "shadow verification must not repeat any tool");
    assert_eq!(requests.len(),3);
    let flow = cold.history.items().iter().find(|m| m["toolName"] == "flow").unwrap();
    assert_eq!(flow["details"]["trace"]["observed"],2);
    assert_eq!(flow["details"]["calls"],4);
    for letter in ["a","b","c","d","e","f"] {
        assert!(requests.last().unwrap().contains(&format!("proof-{letter}")));
    }
    assert!(!requests.last().unwrap().contains("private-second-line"));
    let stored = book(dir);
    assert!(!stored.contains("a.txt") && !stored.contains("proof-") && !stored.contains("summary"));
    let (after, calls) = run(&mut legacy(dir), TASK, serial()).await;
    assert_eq!(calls,paths);
    assert_eq!(before.len(),after.len());
    for (old, new) in before.iter().zip(after) {
        let old: Value = serde_json::from_str(old).unwrap();
        let new: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(old["tools"], new["tools"]);
        assert_eq!(old["messages"], new["messages"]);
        assert!(!new["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "flow"));
    }
    assert_eq!(stored,book(dir));
    let mut warm = learning_session(dir);
    std::fs::write(dir.join("c.txt"),"changed-proof").unwrap();
    let (requests, calls) = run(&mut warm,&TASK.replace("f.txt","g.txt"),vec![]).await;
    assert_eq!(calls,["a.txt","b.txt","c.txt","d.txt","e.txt","g.txt"]);
    assert_eq!(requests.len(),1);
    assert!(requests[0].contains("changed-proof") && requests[0].contains("proof-g"));
    assert!(!requests[0].contains("proof-f") && !requests[0].contains("proof-c"));
}

#[tokio::test]
async fn producer_rebinds_from_current_result_and_refuses_outside_or_ambiguous_lists() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    files(dir);
    let q = "逐个读取清单 index.json 中所有文件的首行";
    let list = || vec![json!({"tool":"read","args":{"path":"index.json"}})];
    let index = dir.join("index.json");
    std::fs::write(&index,r#"{"files":["a.txt","b.txt","c.txt","d.txt"]}"#).unwrap();
    let (requests, calls) = run(&mut learning_session(dir),q,
        vec![list(),vec![read("a.txt"),read("b.txt")]]).await;
    assert_eq!(calls,["index.json","a.txt","b.txt","c.txt","d.txt"]);
    assert!(requests.last().unwrap().contains("proof-d"));
    std::fs::write(&index,r#"{"files":["e.txt","g.txt","f.txt"]}"#).unwrap();
    let (requests,calls) = run(&mut learning_session(dir),q,vec![list()]).await;
    assert_eq!(calls,["index.json","e.txt","g.txt","f.txt"]);
    assert!(!requests[0].contains("proof-"));
    assert!(!requests[1].contains("proof-d") && requests[1].contains("proof-g"));
    for path in ["../e.txt",".env","credentials.txt","a.txt","missing.txt"] {
        std::fs::write(&index,json!(["a.txt","b.txt",path]).to_string()).unwrap();
        let (_, calls) = run(&mut learning_session(dir),q,vec![list(),vec![read("a.txt"),read("b.txt")]]).await;
        assert_eq!(calls,["index.json","a.txt","b.txt"]);
    }
}

#[tokio::test]
async fn mixed_shapes_restrictions_steering_and_cost_block_automatic_work() {
    for case in ["range", "exclude", "steer", "duplicate", "large", "effect", "budget", "ambiguous"] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        files(dir);
        let mut s = learning_session(dir);
        let mut state = State::default();
        let q = match case {
            "exclude" => format!("{TASK}，不要读 c.txt"),
            "ambiguous" => TASK.replace("逐个",""),
            _ => TASK.to_owned(),
        };
        if case == "budget" { s.max_tool_rounds = Some(2); }
        assert!(!begin(&mut state,&mut s,&q).await);
        let mut second = read(if case == "duplicate" { "a.txt" } else { "b.txt" });
        if case == "large" { std::fs::write(dir.join("d.txt"),"x".repeat(25*1024)).unwrap(); }
        if case == "range" { second["args"]["limit"] = json!(2); }
        for mut call in [read("a.txt"),second] {
            call["action"] = json!("call");
            assert_eq!(invoke(&mut state,&mut s,call).await["isError"],false);
        }
        if case == "effect" {
            let write = json!({"action":"call","tool":"write","args":{"path":"other.txt","content":"other"}});
            invoke(&mut state,&mut s,write).await;
        }
        if case == "steer" { s.steer.lock().unwrap().push_back(user_message("暂停",&[])); }
        state.advance(&mut s,&mut |_|panic!("{case}")).await;
        assert!(!s.history.items().iter().any(|m| m["novaLearn"] == true), "{case}");
    }
}

#[tokio::test]
async fn repeated_automatic_work_cools_down_in_the_next_session() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    files(dir);
    let pair = || vec![read("a.txt"),read("b.txt")];
    let (_, calls) = run(&mut learning_session(dir),TASK,vec![pair(),vec![read("c.txt"),read("d.txt")]]).await;
    assert_eq!(calls.len(),8);
    assert!(book(dir).contains("\"cooldown\":true"));
    let (_,calls) = run(&mut learning_session(dir),TASK,vec![pair()]).await;
    assert_eq!(calls,["a.txt","b.txt"]);
}
