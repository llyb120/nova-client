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

async fn fixture() -> (String, Arc<tokio::sync::Notify>) {
    let seen = Arc::new(tokio::sync::Notify::new());
    let ready = seen.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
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
                    Some("/next") => ("", "<title>Next page</title>next"),
                    Some("/file") => (
                        "Content-Disposition: attachment; filename=fixture.txt\r\n",
                        "fixture",
                    ),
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
    let mut cmd = Command::new(ext_ws::find_chrome().expect("Chrome must be installed"));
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

#[test]
#[ignore = "run alone with Xvfb and installed Chromium (see docs/chrome-browser.md)"]
fn real_chromium_without_extension_through_browser_tools() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let profile = temp.path().join("fixture-chrome");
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
    handle.manage(Arc::new(ext_ws::ExtBridge::new()));
    cdp_direct::init_headless_at(handle, temp.path().join("managed"));
    assert!(APP.set(handle.clone()).is_ok());
    tauri::async_runtime::block_on(async {
        let (url, ready) = fixture().await;
        // A started browser without debugging has no discoverable CDP endpoint.
        let ordinary = temp.path().join("ordinary");
        let mut normal = launch(temp.path(), &ordinary, &format!("{url}/ordinary"), false);
        tokio::time::timeout(Duration::from_secs(12), ready.notified())
            .await
            .unwrap();
        assert!(normal.0.try_wait().unwrap().is_none());
        assert!(cdp_attached::read_endpoint(&ordinary).is_err());
        assert!(cdp_attached::current(handle).is_none());
        drop(normal);
        let mut browser = launch(temp.path(), &profile, &url, true);
        let endpoint = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                if let Ok(ws) = cdp_attached::read_endpoint(&profile) {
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
        .unwrap();
        let connect = json!({"source":"manual", "endpoint": endpoint});
        let command = |name, args: Value| async move {
            cdp_attached::control(handle, name, &args).await.unwrap()
        };
        let cwd = root.as_path();
        let run = |name, args: Value| async move {
            let started = Instant::now();
            let result = super::execute_tool(cwd, name, &args, "test-cdp").await;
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
        assert!(!ext_ws::is_connected(handle));
        let status = run("browser_debug", json!({"kind":"status"}))
            .await
            .unwrap();
        assert_eq!(status["cdpConnected"], true);
        assert_eq!(status["connected"], false);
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
        ext_ws::set_prefer_headless(handle, true);
        let dual = run("browser_tabs", json!({"action":"list"})).await.unwrap();
        assert_eq!(dual["mode"], "dual");
        assert_eq!(dual["tabs"][0]["tag"], tag);
        assert!(cdp_direct::current_client(handle).is_none());
        ext_ws::set_prefer_headless(handle, false);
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
        let downloads = run("browser_debug", json!({"kind":"downloads"}))
            .await
            .unwrap();
        assert_eq!(
            downloads["downloads"][0]["suggestedFilename"], "fixture.txt",
            "{downloads}"
        );
        assert!(downloads["downloads"][0]["path"].is_null());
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
        assert_eq!(command("cdp_connect", connect).await["connected"], true);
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
        // The same browser action behind the sidebar's "切到有头" button.
        // Two fresh profiles use different test values at the same origin.
        ext_ws::set_prefer_headless(handle, true);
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
        browser.0.kill().unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while cdp_attached::current(handle).is_some() {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
    });
}
