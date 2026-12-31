//! Responsive HTTP fixture: measure evidence availability, NOT model behavior.
//! A saved transaction keeps the original receipt (control); the standalone
//! transaction gets the pilot. The provider's decision rule is identical.
use super::*;
use crate::lyra::{
    history::user_message,
    turn::{
        run_turn,
        tests::{capturing_server, responding_server, test_session, text_reply},
    },
};
use std::fs;
use std::time::Instant;

fn tool(id: &str, name: &str, args: Value) -> Option<Vec<Value>> {
    Some(vec![json!({"choices":[{"delta":{"tool_calls":[{
        "index":0,"id":id,"function":{"name":name,"arguments":args.to_string()}
    }]},"finish_reason":"tool_calls"}]})])
}

const TASK: &str = "调整 delivery.py 配送方式并同步 app.py 接入处";
const TARGET: &str = "def deliver():\n    return 42\n";
const CALLER: &str = "from .delivery import deliver as ship\ndef checkout():\n    return ship()\n";

fn content(body: &str) -> String {
    let request: Value = serde_json::from_str(body).unwrap();
    let messages = request["messages"].as_array().unwrap();
    let value = &messages.iter().rev().find(|m| m["role"] == "tool").unwrap()["content"];
    value
        .as_str()
        .unwrap_or_else(|| value[0]["text"].as_str().unwrap())
        .to_owned()
}

fn transaction(pack: &str, saved: bool, partial: bool) -> Value {
    assert!(pack.contains("return ship()") && pack.contains("def deliver()"));
    let hash = |path: &str| {
        pack.lines()
            .filter_map(|line| line.rsplit_once(" SHA256="))
            .find(|(p, _)| p.ends_with(path))
            .unwrap()
            .1
    };
    let mut tx = json!({"op":"transact_edit","files":[
        {"path":"delivery.py","expectedSha256":hash("delivery.py"),"edits":[
            {"oldText":"def deliver():","newText":"def deliver(cost):"},
            {"oldText":"return 42","newText":"return cost"}]},
        {"path":"app.py","expectedSha256":hash("app.py"),"edits":[
            {"oldText":"return ship()","newText":"return ship(42)"}]}
    ]});
    if partial {
        tx["files"][1]
            .as_object_mut()
            .unwrap()
            .remove("expectedSha256");
    }
    if saved {
        tx["save"] = json!("receipt");
    }
    json!({"steps":[tx]})
}

async fn replay(saved: bool, partial: bool) -> (usize, usize) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("delivery.py"), TARGET).unwrap();
    fs::write(root.join("app.py"), CALLER).unwrap();
    let (selector, selectors) = capturing_server(vec![text_reply(
        r#"{"select":[{"file":"delivery.py","symbols":["deliver"]}],"done":true}"#,
    )])
    .await;
    let mut n = 0;
    let (url, requests) = responding_server(4, move |body| {
        n += 1;
        match n {
            1 => tool("lookup", "polaris", json!({"task":TASK,"editContext":true})),
            2 => tool(
                "edit-both",
                TOOL_NAME,
                transaction(&content(body), saved, partial),
            ),
            3 => {
                let receipt: Value = serde_json::from_str(&content(body)).unwrap();
                assert_eq!(
                    receipt["sideEffectLedger"][0]["files"],
                    json!(["delivery.py", "app.py"])
                );
                assert_eq!(receipt["sideEffectLedger"][0]["ok"], true);
                let result = &receipt["result"];
                if result["snapshotMatched"] == true && result["literalEditsLF"] == json!([2, 1]) {
                    assert_eq!(result["verified"], false);
                    text_reply("精确写入，未测试")
                } else {
                    tool(
                        "inspect",
                        TOOL_NAME,
                        json!({"steps":[{"op":"read_slices","items":["delivery.py","app.py"]}]}),
                    )
                }
            }
            _ => {
                let check = content(body);
                assert!(
                    check.contains("return ship(42)") && check.contains("return cost"),
                    "{check}"
                );
                text_reply("已补读，未测试")
            }
        }
    })
    .await;
    let mut s = test_session(url, root.into());
    s.summarizer.model.base_url = selector;
    s.ctf_enabled = true;
    s.read_only = false;
    s.shell = Some(crate::lyra::prompt::detect_shell());
    s.tools
        .extend(crate::lyra::tools::tool_set(false, true, false));
    s.tools.push(tool_definition());
    let started = Instant::now();
    let outcome = run_turn(&mut s, Some(user_message(TASK, &[])), &mut |_| {}).await;
    let elapsed = started.elapsed();
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(
        fs::read_to_string(root.join("delivery.py")).unwrap(),
        "def deliver(cost):\n    return cost\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("app.py")).unwrap(),
        CALLER.replace("ship()", "ship(42)")
    );
    assert_eq!(selectors.lock().unwrap().len(), 1);
    let requests = requests.lock().unwrap();
    let receipt = content(&requests[2]);
    let bytes: usize = requests.iter().map(String::len).sum();
    println!("saved={saved} partial={partial} main={} selector=1 receipt={}B main_wire={bytes}B mock={elapsed:?}", requests.len(), receipt.len());
    (requests.len(), receipt.len())
}

#[tokio::test]
async fn forge_receipt_turn_ab() {
    let control = replay(true, false).await;
    let pilot = replay(false, false).await;
    assert_eq!((control.0, pilot.0), (4, 3));
    assert!(pilot.1 < control.1);
    let partial = replay(true, true).await;
    assert_eq!(partial.0, 4);
    assert_eq!(partial, replay(false, true).await);
}

#[tokio::test]
async fn forge_fuzzy_match_does_not_certify_literal_edits() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let text = "a—b\n";
    fs::write(dir.path().join("file.txt"), text).unwrap();
    let mut s = test_session(String::new(), dir.path().into());
    s.read_only = false;
    s.shell = Some(crate::lyra::prompt::detect_shell());
    s.ctf_enabled = true;
    s.tools
        .extend(crate::lyra::tools::tool_set(false, false, false));
    s.tools.push(tool_definition());
    let args = json!({"steps":[{"op":"transact_edit","files":[{"path":"file.txt",
        "expectedSha256":format!("{:x}", Sha256::digest(text.as_bytes())),
        "edits":[{"oldText":"a-b","newText":"done"}]}]}]});
    let out =
        crate::lyra::turn::run_tools_for_tests(&mut s, &[("fuzzy".into(), TOOL_NAME.into(), args)])
            .await;
    assert_eq!(out[0]["isError"], false);
    assert!(!out[0]["content"].to_string().contains("literalEditsLF"));
    assert_eq!(
        fs::read_to_string(dir.path().join("file.txt")).unwrap(),
        "done\n"
    );
}
