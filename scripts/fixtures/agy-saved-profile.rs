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
    let expected=fs::read_to_string(root.join(format!("system-route-{id}"))).ok();
    let route=expected.clone().or_else(||id.ends_with('a').then(||"http://127.0.0.1:8088".into()));
    assert_eq!(env::var("HTTPS_PROXY").ok(),route);
    assert_eq!(env::var("https_proxy").ok(),route);
    assert!(env::var_os("NOVA_AGY_SYNTH_SECRET").is_none());
    if route.is_none(){assert_eq!(env::var("NO_PROXY").unwrap(),"*");}
    if expected.is_some(){assert!(env::var("NO_PROXY").unwrap().contains("local.test"));}
    let dir=home.clone();
    let data=format!("--app_data_dir={}",PathBuf::from(".gemini").join("antigravity-cli").display());
    assert!(fs::read_to_string(dir.join("config/agents/nova-lyra-provider.md")).unwrap().contains("tools: []"));
    if args.iter().any(|s|s=="login") || args.iter().any(|s|s=="agents"){
        assert_eq!(args[0],format!("--gemini_dir={}",dir.display()));
        assert_eq!(args[1],data);
        if args[2]=="login" {
            assert_eq!(&args[3..],["--status"]);
            let response=fs::read_to_string(root.join(format!("reply-{id}"))).unwrap();
            if let Some(err)=response.strip_prefix("exit-1:"){eprintln!("{err}");std::process::exit(1);}
            eprintln!("{response}");
        } else {println!("nova-lyra-provider");}
        return;
    }
    assert_eq!(args,["acp", &data,"--cli_dir_name=nova-lyra-provider","--include-default-customizations=false","--gemini-dir",dir.to_str().unwrap(),"--agent=nova-lyra-provider"]);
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
