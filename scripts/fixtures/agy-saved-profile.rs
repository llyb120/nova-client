//! Std-only synthetic executable. Never opens real accounts, a model, or a network connection.
use std::{env,fs,io::{self,BufRead,Write},path::PathBuf};
fn main(){
    let args:Vec<_>=env::args().skip(1).collect();
    let home=PathBuf::from(env::var_os("HOME").unwrap());
    assert_eq!(home,PathBuf::from(env::var_os("USERPROFILE").unwrap()));
    let id=home.file_name().unwrap().to_str().unwrap();
    let profiles=home.parent().unwrap();
    assert_eq!(profiles.file_name().unwrap(),"terminal-agy-profiles");
    let root=profiles.parent().unwrap();
    assert_eq!(fs::read_to_string(root.join("fixture-only")).unwrap(),"synthetic; no credentials");
    assert_eq!(env::var("AGY_CLI_FORCE_FILE_TOKEN_STORAGE").unwrap(),"true");
    let clean=root.join("agy-provider").join("accounts").join(format!("cli_{id}"));
    let local=clean.join("home");
    assert_eq!(PathBuf::from(env::var_os("APPDATA").unwrap()),local.join("appdata"));
    assert_eq!(PathBuf::from(env::var_os("XDG_CONFIG_HOME").unwrap()),local.join("config"));
    assert_eq!(env::var("HTTPS_PROXY").ok(),if id.ends_with('a'){Some("http://127.0.0.1:8088".into())}else{None});
    let dir=clean.join("gemini");
    assert!(fs::read_to_string(dir.join("config/agents/nova-lyra-provider.md")).unwrap().contains("tools: []"));
    if args.iter().any(|s|s=="login") || args.iter().any(|s|s=="agents"){
        assert_eq!(args[0],format!("--gemini_dir={}",dir.display()));
        if args[1]=="login" {
            assert_eq!(&args[2..],["--status"]);
            println!("{}",fs::read_to_string(root.join(format!("reply-{id}"))).unwrap());
        } else {println!("nova-lyra-provider");}
        return;
    }
    assert_eq!(args,["acp","--include-default-customizations=false","--gemini-dir",dir.to_str().unwrap(),"--agent=nova-lyra-provider"]);
    fs::write(root.join(format!("acp-{id}")),"started").unwrap();
    for (i,line) in io::stdin().lock().lines().enumerate(){
        let line=line.unwrap();
        let method=if i==0{"initialize"}else{"session/new"};
        assert!(line.contains(&format!("\"method\":\"{method}\"")));
        let rpc_id=line.split("\"id\":").nth(1).unwrap().chars().take_while(|c|c.is_ascii_digit()).collect::<String>();
        assert!(!rpc_id.is_empty());
        let result=if i==0{r#"{"protocolVersion":1}"#.to_owned()}else{
            format!(r#"{{"sessionId":"synthetic","models":{{"availableModels":[{{"modelId":"fixture-{id}","name":"synthetic model"}}]}}}}"#)
        };
        println!(r#"{{"jsonrpc":"2.0","id":{rpc_id},"result":{result}}}"#);
        io::stdout().flush().unwrap();
    }
}
