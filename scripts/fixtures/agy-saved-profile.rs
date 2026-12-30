//! Std-only synthetic executable. Never opens real accounts, a model, or a network connection.
use std::{env,fs,io::{self,BufRead,Write},path::PathBuf};
fn main(){
    let args:Vec<_>=env::args().skip(1).collect();
    if args==["--version"] {
        assert!(env::var_os("NOVA_AGY_SYNTH_SECRET").is_none());
        let exe=env::current_exe().unwrap();
        // Version checks run with no terminal profile or global credentials.
        // All filesystem observations are in the marked synthetic executable root.
        let root=exe.parent().unwrap();
        assert_eq!(fs::read_to_string(root.join("fixture-only")).unwrap(),"synthetic; no credentials");
        assert_eq!(env::var("AGY_CLI_DISABLE_AUTO_UPDATE").unwrap(),"true");
        let empty_home=PathBuf::from(env::var_os("HOME").unwrap());
        assert_eq!(empty_home,PathBuf::from(env::var_os("USERPROFILE").unwrap()));
        assert_ne!(empty_home,root);
        for key in ["XDG_CONFIG_HOME","XDG_DATA_HOME","XDG_CACHE_HOME","TMPDIR","TEMP","TMP","APPDATA","LOCALAPPDATA"] {
            assert_eq!(PathBuf::from(env::var_os(key).unwrap()),empty_home);
        }
        let old=cfg!(synthetic_old_cli)||exe.file_stem().unwrap().to_string_lossy().contains("too-old-fixture")||
            root.join("synthetic-version-now-old").is_file();
        println!("{}",if old {"1.5.17"} else {"1.6.4"});return;
    }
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
    // The clean provider may use only AGY's official MCP dispatcher. Its
    // native file, shell, extra components and subagent tools remain disabled.
    let profile=fs::read_to_string(dir.join("config/agents/nova-lyra-provider.md")).unwrap();
    let frontmatter=profile.strip_prefix("---\n").and_then(|body|body.split_once("\n---\n")).map(|(header,_)|header)
        .expect("clean agent YAML frontmatter");
    for (key,expected) in [("tools:","[call_mcp_tool]"),("excludeDefaultComponents:","true"),("commandExecutionPolicy:","off"),("subagent:","false")] {
        let values=frontmatter.lines().filter_map(|line|line.trim().strip_prefix(key)).map(str::trim).collect::<Vec<_>>();
        assert_eq!(values,[expected],"unexpected clean agent field {key}");
    }
    if args.iter().any(|s|s=="login") || args.iter().any(|s|s=="agents"){
        assert_eq!(args[0],format!("--gemini_dir={}",dir.display()));
        assert_eq!(args[1],data);
        if args[2]=="login" {
            fs::write(root.join(format!("status-{id}")),"started").unwrap();
            if root.join("synthetic-downgrade-after-status").is_file(){
                fs::write(root.join("synthetic-version-now-old"),"1.5.17").unwrap();
            }
            assert_eq!(&args[3..],["--status"]);
            let response=fs::read_to_string(root.join(format!("reply-{id}"))).unwrap();
            if response=="from-synthetic-terminal-slot" {
                // Only for the explicitly marked synthetic root above. Selection
                // itself is not an identity; reply from the synthetic B/A slot.
                let p=home.join(".gemini").join("antigravity-cli").join("antigravity-oauth-token");
                let slot=fs::read_to_string(p).unwrap_or_default();
                if slot.is_empty(){eprintln!("Error: not signed in");std::process::exit(1);}
                let mail=["a@example.invalid","b@example.invalid"].into_iter()
                    .find(|m|slot.contains(&format!(r#""id_token_email":"{m}""#))).unwrap();
                assert!(slot.contains("synthetic-test-only"));
                eprintln!("Signed in (Google OAuth).\nEmail: {mail}");return;
            }
            if let Some(err)=response.strip_prefix("exit-1:"){eprintln!("{err}");std::process::exit(1);}
            eprintln!("{response}");
        } else {
            fs::write(root.join(format!("agents-{id}")),"started").unwrap();
            if root.join("synthetic-downgrade-after-agents").is_file(){
                fs::write(root.join("synthetic-version-now-old"),"1.5.17").unwrap();
            }
            println!("nova-lyra-provider");
        }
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
