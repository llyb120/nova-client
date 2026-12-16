//! Opt-in Linux integration test. Run alone (Tauri event loop + APP singleton)
//! under Xvfb with a throwaway HOME. All browser calls use the production tools.
use super::*;
use std::process::{Child, Command, Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Browser(Child);

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn fixture(filename: &str) -> (String, Arc<tokio::sync::Notify>) {
    let header = format!("Content-Disposition: attachment; filename={filename}\r\n");
    let seen = Arc::new(tokio::sync::Notify::new());
    let ready = seen.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
            let header = header.clone();
            tokio::spawn(async move {
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let (headers, body) = match request.split_whitespace().nth(1) {
                    Some("/ordinary") => {
                        seen.notify_one();
                        ("", "<title>Ordinary tab</title>")
                    }
                    Some("/frame") => ("", "<title>Fixture frame</title><button>inside</button>"),
                    Some("/cross") => (
                        "",
                        "<title>Cross-site frame</title><button>cross-site</button>",
                    ),
                    Some("/sign-in") => (
                        "Set-Cookie: nova_fixture=active; HttpOnly; Path=/; SameSite=Lax\r\n",
                        "<title>Signed in</title><script>localStorage.setItem('fixture-account','A')</script>",
                    ),
                    Some("/renew") => (
                        "Set-Cookie: nova_fixture=renewed; HttpOnly; Path=/; SameSite=Lax\r\n",
                        "<title>Renewed</title><script>localStorage.setItem('fixture-account','B')</script>",
                    ),
                    Some("/sign-out") => (
                        "Set-Cookie: nova_fixture=; HttpOnly; Path=/; Max-Age=0\r\n",
                        "<title>Signed out</title><script>localStorage.removeItem('fixture-account')</script>",
                    ),
                    Some("/account") => ("", if request.contains("nova_fixture=active") {
                        "<title>Account A</title>"
                    } else if request.contains("nova_fixture=renewed") {
                        "<title>Account B</title>"
                    } else { "<title>Guest</title>" }),
                    Some("/next") => ("", "<title>Next page</title>next"),
                    Some("/file") => (header.as_str(), "fixture"),
                    _ => (
                        "",
                        r#"<title>Loading</title>
                        <input id="q"><input id="f" type="file">
                        <button id="dialog" onclick="alert('Fixture alert')">Alert</button>
                        <button id="popup" onclick="window.open('/next')">Popup</button>
                        <a href="/file" id="download" download>Download</a>
                        <iframe src="/frame"></iframe><iframe id="cross"></iframe>
                        <script>
                          document.getElementById('cross').src = 'http://localhost:' + location.port + '/cross';
                          window.onload = () => { document.title = 'Existing tab' };
                        </script>"#,
                    ),
                };
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (url, ready)
}

fn launch(home: &Path, profile: &Path, url: &str, debug: bool) -> Browser {
    let mut cmd = Command::new(crate::browser::find_chrome().expect("Chrome must be installed"));
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-component-extensions-with-background-pages",
            "--disable-background-networking",
            "--site-per-process",
        ]);
    if debug {
        cmd.args([
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
        ]);
    }
    Browser(
        cmd.arg(format!("--user-data-dir={}", profile.display()))
            .arg(url)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

async fn endpoint_for(browser: &mut Browser, profile: &Path) -> String {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Ok(ws) = cdp_attached::read_endpoint(profile) {
                break ws;
            }
            assert!(
                browser.0.try_wait().unwrap().is_none(),
                "Chromium failed to start"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap()
}

#[test]
#[ignore = "run alone with Xvfb and installed Chromium (see docs/chrome-browser.md)"]
fn real_chromium_without_extension_through_browser_tools() {
    // Run the production "Google Chrome" discovery path without ever reading
    // a real DevToolsActivePort. Set the test process environment before GTK starts.
    if std::env::var_os("NOVA_CDP_FIXTURE_CONFIG").is_none() {
        let config = tempfile::tempdir().unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .env("XDG_CONFIG_HOME", config.path())
            .env("NOVA_CDP_FIXTURE_CONFIG", config.path())
            .args(["--ignored", "--exact", "browser::engine::cdp_attached_test::real_chromium_without_extension_through_browser_tools", "--nocapture"])
            .status().unwrap();
        assert!(result.success(), "isolated CDP fixture failed: {result}");
        return;
    }
    let config = std::path::PathBuf::from(std::env::var_os("NOVA_CDP_FIXTURE_CONFIG").unwrap());
    assert_eq!(
        Some(config.as_os_str()),
        std::env::var_os("XDG_CONFIG_HOME").as_deref()
    );
    let profile = config.join("google-chrome");
    std::fs::create_dir(&profile).expect("must start with a new test profile");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("fixture.txt"), "ok").unwrap();
    std::fs::write(temp.path().join("outside.txt"), "outside").unwrap();
    crate::lyra::config::set_nova_root(temp.path().join("nova"));
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    let app = tauri::Builder::default()
        .any_thread()
        .build(context)
        .unwrap();
    let handle = app.handle();
    handle.manage(EngineState::default());
    handle.manage(cdp_attached::Attachment::default());
    cdp_direct::init_headless_at(handle, temp.path().join("managed"));
    assert!(APP.set(handle.clone()).is_ok());
    tauri::async_runtime::block_on(Box::pin(async {
        let filename = format!("nova-fixture-{}.txt", uuid::Uuid::new_v4());
        let (url, ready) = fixture(&filename).await;
        // A started browser without debugging has no discoverable CDP endpoint.
        let ordinary = temp.path().join("ordinary");
        let mut normal = launch(temp.path(), &ordinary, &format!("{url}/ordinary"), false);
        tokio::time::timeout(Duration::from_secs(12), ready.notified())
            .await
            .unwrap();
        assert!(normal.0.try_wait().unwrap().is_none());
        assert!(cdp_attached::read_endpoint(&ordinary).is_err());
        assert!(cdp_attached::current(handle).is_none());
        assert!(
            cdp_attached::control(handle, "cdp_connect", &json!({"source":"chrome"}))
                .await
                .is_err()
        );
        drop(normal);
        let mut browser = launch(temp.path(), &profile, &url, true);
        endpoint_for(&mut browser, &profile).await;
        let connect = json!({"source":"chrome"});
        let command = |name, args: Value| async move {
            cdp_attached::control(handle, name, &args).await.unwrap()
        };
        let cwd = root.as_path();
        let run = |name, args: Value| async move {
            let started = Instant::now();
            let result = Box::pin(super::execute_tool(cwd, name, &args, "test-cdp")).await;
            eprintln!(
                "{name} {} {:?}",
                args["action"].as_str().unwrap_or_default(),
                started.elapsed()
            );
            result
        };
        assert_eq!(command("cdp_status", json!({})).await["connected"], false);
        assert_eq!(
            command("cdp_connect", connect.clone()).await["connected"],
            true
        );
        let first = command("cdp_status", json!({})).await["primary"].clone();
        let second_dir = temp.path().join("second-chrome");
        let mut second = launch(temp.path(), &second_dir, &format!("{url}/next"), true);
        let second_ws = endpoint_for(&mut second, &second_dir).await;
        let both = command(
            "cdp_connect",
            json!({"source":"manual","endpoint":second_ws,"name":"Second"}),
        )
        .await;
        assert_eq!(both["browsers"].as_array().unwrap().len(), 2);
        assert_eq!(both["browser"], "Second");
        let groups = command("cdp_tabs", json!({})).await;
        assert_eq!(groups["groups"].as_array().unwrap().len(), 2);
        let multi = run("browser_tabs", json!({"action":"list"})).await.unwrap();
        let tabs = multi["tabs"].as_array().unwrap();
        assert_eq!(tabs.len(), 2);
        assert_ne!(tabs[0]["tag"], tabs[1]["tag"]);
        let second_tag = tabs.iter().find(|t| t["browser"] == "Second").unwrap()["tag"].clone();
        let selected = command("cdp_select", json!({"id":first})).await;
        assert_eq!(selected["primary"], first);
        let second_url = run(
            "browser_eval",
            json!({"tab":second_tag,"code":"location.pathname"}),
        )
        .await
        .unwrap();
        assert_eq!(second_url["value"], "/next");
        // A cookie issued by the local fixture is checked on the server. No
        // credential value is read by Nova, put into a prompt or sent to IPC.
        let sync_id = &both["primary"];
        let sync_args = json!({"id":sync_id});
        let on = command("cdp_sync_login", sync_args.clone()).await;
        assert_eq!(on["loginSyncId"], *sync_id);
        assert_eq!(on["primary"], first);
        assert!(
            cdp_attached::control(handle, "cdp_sync_login", &json!({"id":first}))
                .await
                .is_err()
        );
        cdp_direct::bind_thread(handle, "login-thread", "test-cdp");
        cdp_direct::set_prefer_headless(handle, true);
        let nav = |tab: Value, path: &str| json!({"action":"goto","tab":tab,"url":format!("{url}/{path}"),"view":false});
        run("browser_tabs", nav(second_tag.clone(), "sign-in"))
            .await
            .unwrap();
        let shared = run(
            "browser_tabs",
            json!({"action":"open","url":format!("{url}/account")}),
        )
        .await
        .unwrap();
        let shared_tag = shared["tab"].as_str().unwrap();
        assert_eq!(shared["loginSync"], true);
        assert_eq!(shared["mode"], "real");
        assert_eq!(shared["title"], "Account A", "{shared}");
        assert!(shared["images"][0]["imageId"].is_string());
        let context = run("browser_eval",json!({"tab":shared_tag,"code":"[document.hidden,localStorage.getItem('fixture-account')]"})).await.unwrap();
        assert_eq!(context["value"], json!([true, "A"]));
        let sidebar = crate::browser::sidebar_client(handle, "login-thread", shared_tag).unwrap();
        assert!(crate::browser::sidebar_client(handle, "other-thread", shared_tag).is_err());
        assert!(crate::browser::sidebar_client(
            handle,
            "login-thread",
            second_tag.as_str().unwrap()
        )
        .is_err());
        assert!(sidebar
            .ensure_screencast(shared_tag, Some("login-thread".into()))
            .await
            .unwrap()
            .is_some());
        let independent = run(
            "browser_tabs",
            json!({"action":"open","url":format!("{url}/account"),"mode":"headless"}),
        )
        .await
        .unwrap();
        assert_eq!(independent["title"], "Guest");
        assert!(independent["tab"].as_str().unwrap().starts_with('H'));
        cdp_direct::stop_headless(handle);
        let manual =
            cdp_direct::open_manual_tab(handle, "login-thread", Some(&format!("{url}/account")))
                .await
                .unwrap();
        // Chrome can initially publish a URL as the tab title. Read the live
        // document so the assertion covers the result of the first request.
        let manual_view = run(
            "browser_eval",
            json!({"tab":manual.tag,"code":"document.title"}),
        )
        .await
        .unwrap();
        assert_eq!(manual_view["value"], "Account A");
        cdp_direct::close_manual_tab(handle, "login-thread", &manual.tag)
            .await
            .unwrap();
        run("browser_tabs", nav(shared["tab"].clone(), "renew"))
            .await
            .unwrap();
        let back = run(
            "browser_tabs",
            json!({"action":"goto","tab":second_tag,"url":format!("{url}/account")}),
        )
        .await
        .unwrap();
        assert_eq!(back["title"], "Account B");
        let updated = run(
            "browser_eval",
            json!({"tab":second_tag,"code":"localStorage.getItem('fixture-account')"}),
        )
        .await
        .unwrap();
        assert_eq!(updated["value"], "B");
        run("browser_tabs", nav(second_tag.clone(), "sign-out"))
            .await
            .unwrap();
        let logged_out = run(
            "browser_tabs",
            json!({"action":"goto","tab":shared_tag,"url":format!("{url}/account")}),
        )
        .await
        .unwrap();
        assert_eq!(logged_out["title"], "Guest");
        assert_eq!(
            run(
                "browser_eval",
                json!({"tab":shared_tag,"code":"localStorage.getItem('fixture-account') === null"})
            )
            .await
            .unwrap()["value"],
            true
        );
        let off = command("cdp_stop_sync", sync_args.clone()).await;
        assert!(off["loginSyncId"].is_null());
        cdp_direct::release_thread(handle, "login-thread");
        assert!(crate::browser::sidebar_client(handle, "login-thread", shared_tag).is_err());
        command("cdp_sync_login", sync_args).await;
        cdp_direct::set_prefer_headless(handle, false);
        let remaining = command("cdp_disconnect", json!({"id":both["primary"]})).await;
        assert_eq!(remaining["browsers"].as_array().unwrap().len(), 1);
        assert_eq!(remaining["primary"], first);
        assert!(remaining["loginSyncId"].is_null());
        assert!(cdp_attached::login_sync(handle).is_none());
        assert!(second.0.try_wait().unwrap().is_none());
        assert!(run("browser_view", json!({"tab":second_tag}))
            .await
            .is_err());
        drop(second);
        let status = run("browser_debug", json!({"kind":"status"}))
            .await
            .unwrap();
        assert_eq!(status["cdpConnected"], true);
        assert_eq!(status["connected"], true);
        assert!(!status.to_string().contains("/devtools/browser"));
        let mut last_tabs = Value::Null;
        let tabs = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let tabs = run("browser_tabs", json!({"action":"list", "mode":"real"}))
                    .await
                    .unwrap();
                if tabs["tabs"][0]["title"] == "Existing tab" {
                    break tabs;
                }
                last_tabs = tabs;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("Fixture did not load: {last_tabs}"));
        assert_eq!(tabs["tabs"].as_array().unwrap().len(), 1);
        let tag = tabs["tabs"][0]["tag"].as_str().unwrap();
        assert!(cdp_attached::is_tag(tag));
        assert!(
            run("browser_tabs", json!({"action":"open","incognito":true}))
                .await
                .is_err()
        );
        assert!(run(
            "browser_tabs",
            json!({"action":"open","url":"file:///etc/hosts"})
        )
        .await
        .is_err());
        cdp_direct::set_prefer_headless(handle, true);
        let dual = run("browser_tabs", json!({"action":"list"})).await.unwrap();
        assert_eq!(dual["mode"], "dual");
        assert_eq!(dual["tabs"][0]["tag"], tag);
        assert!(cdp_direct::current_client(handle).is_none());
        cdp_direct::set_prefer_headless(handle, false);
        let view = run("browser_view", json!({"tab":tag, "screenshot":true}))
            .await
            .unwrap();
        assert!(view["images"][0]["imageId"].is_string(), "{view}");
        assert_eq!(view["viewportScreenRect"].as_array().unwrap().len(), 5);
        let frames = view["frames"].as_array().unwrap();
        for (suffix, title) in [("/frame", "Fixture frame"), ("/cross", "Cross-site frame")] {
            let frame = frames
                .iter()
                .find(|f| f["url"].as_str().is_some_and(|s| s.ends_with(suffix)))
                .unwrap_or_else(|| panic!("missing {suffix} in {frames:?}"));
            let evaluated = run(
                "browser_eval",
                json!({"frameId":frame["frameId"],"code":"document.title"}),
            )
            .await
            .unwrap();
            assert_eq!(evaluated["value"], title);
        }
        let acted = run(
            "browser_act",
            json!({"steps":[
                {"op":"type","target":{"selector":"#q"},"text":"Nova test"},
                {"op":"upload","selector":"#f","files":["fixture.txt"]}
            ]}),
        )
        .await
        .unwrap();
        assert_eq!(acted["ok"], true, "{acted}");
        let values = run("browser_eval", json!({"code":"[document.querySelector('#q').value, document.querySelector('#f').files[0].name]"})).await.unwrap();
        assert_eq!(values["value"], json!(["Nova test", "fixture.txt"]));
        assert!(run(
            "browser_act",
            json!({"steps":[{"op":"upload","selector":"#f","files":["../outside.txt"]}]})
        )
        .await
        .is_err());
        let click = |id: &str| json!({"steps":[{"op":"click","target":{"selector":id}}]});
        let dialog = run("browser_act", click("#dialog")).await.unwrap();
        assert_eq!(dialog["dialog"]["message"], "Fixture alert", "{dialog}");
        let answer = run(
            "browser_act",
            json!({"steps":[{"op":"dialog","accept":true}]}),
        )
        .await
        .unwrap();
        assert_eq!(answer["ok"], true, "{answer}");
        run("browser_debug", json!({"kind":"network"}))
            .await
            .unwrap();
        run(
            "browser_eval",
            json!({"code":"console.log('fixture logging')"}),
        )
        .await
        .unwrap();
        let console = run(
            "browser_debug",
            json!({"kind":"console","query":"fixture logging"}),
        )
        .await
        .unwrap();
        assert_eq!(console["console"]["total"], 1);
        run("browser_act", click("#download")).await.unwrap();
        let mut downloads = Value::Null;
        for _ in 0..80 {
            downloads = run("browser_debug", json!({"kind":"downloads"}))
                .await
                .unwrap();
            if downloads["downloads"][0]["path"].is_string() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        eprintln!("download result {downloads}");
        assert_eq!(
            downloads["downloads"][0]["suggestedFilename"], filename,
            "{downloads}"
        );
        let path = downloads["downloads"][0]["path"]
            .as_str()
            .expect("missing completed path");
        // Managed Chromium can enforce a download directory outside the throwaway HOME.
        assert_eq!(
            Path::new(path).file_name().unwrap().to_str(),
            Some(filename.as_str())
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), "fixture");
        let upload = run(
            "browser_act",
            json!({"steps":[{"op":"upload","selector":"#f","files":[path]}]}),
        )
        .await
        .unwrap();
        assert_eq!(upload["ok"], true);
        let text = run(
            "browser_eval",
            json!({"code":"document.querySelector('#f').files[0].text()"}),
        )
        .await
        .unwrap();
        assert_eq!(text["value"], "fixture");
        std::fs::remove_file(path).unwrap();
        assert!(downloads["downloadDir"].is_null());
        let popup = run("browser_act", click("#popup")).await.unwrap();
        assert_ne!(popup["tab"], tag, "{popup}");
        assert_eq!(popup["title"], "Next page", "{popup}");
        run("browser_tabs", json!({"action":"close","tab":popup["tab"]}))
            .await
            .unwrap();
        let new = run(
            "browser_tabs",
            json!({"action":"open","url": url, "background":true}),
        )
        .await
        .unwrap();
        assert_ne!(new["tab"], tag);
        let hidden = run("browser_eval", json!({"code":"document.hidden"}))
            .await
            .unwrap();
        assert_eq!(hidden["value"], true);
        let switched = run("browser_tabs", json!({"action":"switch", "tab":new["tab"]}))
            .await
            .unwrap();
        assert_eq!(switched["title"], "Existing tab");
        let visible = run("browser_eval", json!({"code":"document.hidden"}))
            .await
            .unwrap();
        assert_eq!(visible["value"], false);
        for (action, expected) in [
            ("goto", "Next page"),
            ("back", "Existing tab"),
            ("forward", "Next page"),
            ("reload", "Next page"),
        ] {
            let result = run(
                "browser_tabs",
                json!({"action":action,"url":format!("{url}/next")}),
            )
            .await
            .unwrap();
            assert_eq!(result["title"], expected, "{result}");
        }
        run("browser_tabs", json!({"action":"close","tab":new["tab"]}))
            .await
            .unwrap();
        assert_eq!(
            command("cdp_disconnect", json!({})).await["connected"],
            false
        );
        assert!(browser.0.try_wait().unwrap().is_none());
        let mut enabled = connect.clone();
        enabled["allowPrivate"] = json!(true);
        assert_eq!(command("cdp_connect", enabled).await["connected"], true);
        let list = run(
            "browser_tabs",
            json!({"action":"list","query":"Existing tab","view":false}),
        )
        .await
        .unwrap();
        assert!(list["tab"].is_string() && list["tab"] != tag, "{list}");
        assert!(run("browser_tabs", json!({"action":"close","tab":tag}))
            .await
            .is_err());
        assert_eq!(
            run("browser_tabs", json!({"action":"list"})).await.unwrap()["tabs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let normal_tab = &list["tab"];
        run(
            "browser_eval",
            json!({"tab":normal_tab,"code":"localStorage.setItem('mode','normal')"}),
        )
        .await
        .unwrap();
        let private = run(
            "browser_tabs",
            json!({"action":"open","incognito":true,"url":url}),
        )
        .await
        .unwrap();
        let private_tab = private["tab"].as_str().unwrap();
        let private_tabs = run("browser_tabs", json!({"action":"list","incognito":true}))
            .await
            .unwrap();
        assert_eq!(private_tabs["tabs"].as_array().unwrap().len(), 1);
        assert_eq!(private_tabs["tabs"][0]["tag"], private_tab);
        assert_eq!(private_tabs["tabs"][0]["incognito"], true);
        let isolated = run(
            "browser_eval",
            json!({"tab":private_tab,"code":"localStorage.getItem('mode') === null"}),
        )
        .await
        .unwrap();
        assert_eq!(isolated["value"], true);
        let panel = command("cdp_tabs", json!({})).await;
        assert_eq!(panel["groups"][0]["tabs"].as_array().unwrap().len(), 2);
        run("browser_tabs", json!({"action":"close","tab":private_tab}))
            .await
            .unwrap();
        command("cdp_focus", json!({"tab":normal_tab})).await;
        // The same browser action behind the sidebar's "切到有头" button.
        // Two fresh profiles use different test values at the same origin.
        cdp_direct::set_prefer_headless(handle, true);
        let tid = "cdp-test-thread";
        cdp_direct::bind_thread(handle, tid, "test-cdp");
        let headless = run(
            "browser_tabs",
            json!({"action":"open", "mode":"headless", "url":url, "view":false}),
        )
        .await
        .unwrap();
        let h = headless["tab"].as_str().unwrap();
        assert!(h.starts_with('H'));
        let stored = run("browser_eval", json!({"tab":h,"code":"(localStorage.setItem('fixture','managed'), localStorage.getItem('fixture'))"})).await.unwrap();
        assert_eq!(stored["value"], "managed");
        let transfer = |thread: &str| {
            crate::browser::open_headless_in_chrome(
                handle.clone(),
                h.into(),
                Some(thread.to_string()),
                Some(true),
            )
        };
        assert!(transfer("other-thread").await.is_err());
        let opened = transfer(tid).await.unwrap();
        assert_eq!(opened["switched"], true);
        assert_eq!(opened["cookies"], 0);
        assert_eq!(opened["localStorage"], 0);
        assert!(cdp_attached::is_tag(opened["tabTag"].as_str().unwrap()));
        let switched = run(
            "browser_eval",
            json!({"code":"localStorage.getItem('fixture') === null"}),
        )
        .await
        .unwrap();
        assert_eq!(switched["tab"], opened["tabTag"]);
        assert_eq!(switched["value"], true);
        cdp_direct::stop_headless(handle);
        cdp_direct::set_prefer_headless(handle, false);
        browser.0.kill().unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while cdp_attached::current(handle).is_some() {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        assert!(run(
            "browser_tabs",
            json!({"action":"open","mode":"real","url":url})
        )
        .await
        .is_err());
        assert!(run("browser_view", json!({"tab":opened["tabTag"]}))
            .await
            .is_err());
        assert!(run(
            "browser_act",
            json!({"steps":[{"op":"press","key":"Enter"}]})
        )
        .await
        .is_err());
        let offline = run("browser_tabs", json!({"action":"list"})).await.unwrap();
        assert_eq!(offline["mode"], "headless");
        assert!(cdp_direct::current_client(handle).is_none());
        let fallback = run("browser_tabs", json!({"action":"open","url":url}))
            .await
            .unwrap();
        assert!(fallback["tab"].as_str().unwrap().starts_with('H'));
        assert_eq!(fallback["title"], "Existing tab");
        assert!(crate::browser::open_headless_in_chrome(
            handle.clone(),
            fallback["tab"].as_str().unwrap().into(),
            Some(tid.into()),
            Some(true)
        )
        .await
        .is_err());
        cdp_direct::stop_headless(handle);
    }));
}
