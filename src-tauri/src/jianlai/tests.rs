use super::*;
use crate::visual_guard::{changed_tiles, Delivered};
#[cfg(windows)]
use enigo::{Key, Mouse};
#[cfg(windows)]
use xcap::{Monitor, Window};

#[cfg(windows)]
#[test]
fn automation_input_readback_never_confirms_other_editors_or_masked_values() {
    let mut a: Action = serde_json::from_value(json!({"action":"type","text":"test","clear":true})).unwrap();
    let mut f = uia::FocusedInfo {
        role: "edit".into(), name: "Query".into(), runtime_id: vec![2, 5], value: Some("test".into()),
        editable: true, is_top_level_window: false,
    };
    assert_eq!(input_readback(&a, &f), None);
    a.semantic_target = Some(SemanticMeta {
        hwnd: 7, runtime_id: vec![2, 5], role: "edit".into(), name: "Query".into(),
        automation_id: "q".into(), patterns: 0, in_overlay: false, disabled: false, checked: None, sort: None, is_plain_button: false,
    });
    assert_eq!(input_readback(&a, &f), Some(true));
    f.value = Some("tes".into());
    assert_eq!(input_readback(&a, &f), Some(false));
    f.value = Some(String::new());
    assert_eq!(input_readback(&a, &f), Some(false));
    f.value = Some(" test ".into());
    assert_eq!(input_readback(&a, &f), Some(false));
    f.value = Some("***".into());
    assert_eq!(input_readback(&a, &f), None);
    f.value = Some("test".into());
    f.runtime_id = vec![2, 6];
    assert_eq!(input_readback(&a, &f), None);
}

#[cfg(windows)]
#[test]
fn automation_check_editor_across_waits_but_not_after_switching_controls() {
    let mut steps: Vec<Action> = serde_json::from_value(json!([
        {"action":"type","id":1,"text":"test"},
        {"action":"wait","ms":50},
        {"action":"press","key":"Ctrl+Enter"},
        {"action":"click","id":2}
    ])).unwrap();
    assert!(editor_before_enter(&steps[..2], &steps[2]).is_some());
    assert!(editor_before_enter(&steps, &steps[2]).is_none());
    assert!(editor_before_enter(&steps[..2], &steps[3]).is_none());
    steps[0].submit = Some(true);
    assert!(editor_before_enter(&steps[..2], &steps[2]).is_none());
}

#[test]
fn automation_unknown_ui_is_not_absence_and_ties_never_choose_by_order() {
    assert_eq!(control_presence(false, true), None);
    assert_eq!(control_presence(true, true), Some(true));
    assert_eq!(control_presence(false, false), Some(false));
    assert!(unique_best_target([(10, 1), (10, 2)].into_iter()).is_err());
    assert_eq!(unique_best_target([(10, 1), (10, 2), (30, 3)].into_iter()).unwrap(), Some(3));
    assert_eq!(unique_best_target(std::iter::empty::<(u32, u32)>()).unwrap(), None);
}
#[test]
fn control_rects_round_trip_to_the_image_pixels_they_will_click() {
    // 负坐标屏 + 裁剪 + 缩放：UIA 矩形按屏幕像素给出，换算回来必须落在同一格附近。
    let shot = Shot {
        image_id: "monitor-0-region".into(),
        surface: Surface { id: 0, pid: None, x: -1920, y: 120, width: 1920, height: 1080 },
        pixels: (1600, 900),
        source_pixels: (1920, 1080),
        region: Some(Region { x: 100, y: 50, width: 800, height: 600 }),
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(0),
    };
    for (x, y) in [(0_i32, 0_i32), (1, 1), (799, 599), (400, 300)] {
        // point() 瞄准像素中心，反算回来允许一个像素内的整数截断。
        let screen = point(&shot, Some(x), Some(y)).expect("in range");
        let back = source_to_image(&shot, screen_to_source(&shot, screen.0, screen.1));
        assert!((back.0 - x as f64).abs() <= 1.0 && (back.1 - y as f64).abs() <= 1.0, "pixel {x},{y} -> {back:?}");
    }
    // 裁剪区左上角正好是图片 (0,0)，差一个 region 偏移就会被这里抓住。
    let (x0, y0) = source_to_image(&shot, screen_to_source(&shot, -1920 + 100, 120 + 50));
    assert!(x0.abs() < 1e-6 && y0.abs() < 1e-6, "{x0},{y0}");
}
#[test]
fn lyra_shots_live_under_session_tool_results_and_others_stay_global() {
    let session = std::env::temp_dir().join("alkaid").join("tool-results").join("abc-1");
    assert_eq!(shot_folder(&session.to_string_lossy(), "browser-shots"), session.join("browser-shots"));
    for owner in ["3f2a-uuid".into(), session.join("..").to_string_lossy().into_owned(), session.with_file_name("a b").to_string_lossy().into_owned()] {
        assert!(!shot_folder(&owner, "desktop-shots").starts_with(session.parent().unwrap()), "{owner}");
    }
}
#[cfg(windows)]
#[test]
fn desktop_requests_restore_the_callers_dpi_context_on_error() {
    use windows_sys::Win32::UI::HiDpi::*;
    unsafe {
        let original = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
        assert!(!original.is_null());
        let before = GetThreadDpiAwarenessContext();
        // Rejected before capture or input: safe to run without touching the desktop.
        let result = run_inner("dpi-test".into(),json!({"operation":"screenshot","maxEdge":1}));
        let restored = AreDpiAwarenessContextsEqual(before,GetThreadDpiAwarenessContext());
        SetThreadDpiAwarenessContext(original);
        assert!(result.unwrap_err().contains("maxEdge"));
        assert_ne!(restored,0,"blocking-pool callers must not inherit our physical coordinate scope");
    }
}

#[test]
fn nova_refreshes_do_not_force_new_desktop_frames() {
    use xcap::image::{Rgba, RgbaImage};
    use crate::visual_guard::PixelRect;
    let dir = tempfile::tempdir().unwrap();
    let page = RgbaImage::from_pixel(640, 480, Rgba([255, 255, 255, 255]));
    let ignored = [PixelRect { left:0, top:0, right:96, bottom:480 },
        PixelRect { left:560, top:400, right:640, bottom:480 }];
    let deliver = |id: &str, prior: Option<&Delivered>, image: &RgbaImage, regions: &[PixelRect]| {
        let mut entry = json!({"imageId":"monitor-1","snapshotId":id,"ignoredRegions":regions});
        let frame = crate::visual_guard::deliver_frame(&mut entry, prior, Some("monitor-1".into()),
            nova_regions::comparison_pixels(image, regions), Some(image), dir.path().join(format!("{id}.webp"))).unwrap();
        (entry, frame.unwrap())
    };
    let (_, base) = deliver("key", None, &page, &ignored);
    let saved = xcap::image::open(&base.path).unwrap().to_rgba8();
    assert_eq!(saved, page, "actual screenshot must not be blacked out or lose pixels");
    let mut refresh = page.clone();
    refresh.put_pixel(48, 32, Rgba([0,0,0,255]));
    refresh.put_pixel(608, 448, Rgba([0,0,0,255]));
    let (same, _) = deliver("refresh", Some(&base), &refresh, &ignored);
    assert_eq!(same["unchanged"], true);
    refresh.put_pixel(320, 240, Rgba([0,0,0,255]));
    let (target, next) = deliver("target", Some(&base), &refresh, &ignored);
    assert!(target["unchanged"].is_null() && next.path != base.path);
    // Moving/removing an exclusion must expose the real scene, not preserve stale hidden pixels.
    let (revealed, _) = deliver("revealed", Some(&next), &refresh, &[]);
    assert!(revealed["unchanged"].is_null());
}

#[test]
fn monitor_frames_keep_independent_bases() {
    use xcap::image::{Rgba, RgbaImage};
    let dir = tempfile::tempdir().unwrap();
    let page = RgbaImage::from_pixel(320, 320, Rgba([255,255,255,255]));
    let shot = Shot { image_id:"monitor-1".into(), surface:Surface{id:1,pid:None,x:-1920,y:-100,width:1920,height:1080},
        pixels:(320,320), source_pixels:(3840,2160), region:None, overlay:None, desktop_capture:true, wgc_window:None, host_monitor_id:Some(1) };
    let other = Shot { image_id:"monitor-2".into(), surface:Surface{id:2,x:0,y:0,..shot.surface.clone()}, ..shot.clone() };
    let deliver = |shot: &Shot, prior: Option<&Delivered>, name: &str, pixels: &RgbaImage| {
        let mut entry = json!({"imageId":shot.image_id,"snapshotId":name,
            "desktopBounds":{"x":shot.surface.x,"y":shot.surface.y,"width":shot.surface.width,"height":shot.surface.height},
            "originalWidth":shot.source_pixels.0,"originalHeight":shot.source_pixels.1});
        let frame = crate::visual_guard::deliver_frame(&mut entry,prior,Some(shot.image_id.clone()),pixels.clone(),None,dir.path().join(format!("{name}.webp"))).unwrap();
        (entry, frame.unwrap())
    };
    let (_, first) = deliver(&shot,None,"first",&page);
    let (_, second) = deliver(&other,None,"second",&page);
    let (entry, _) = deliver(&shot,Some(&first),"same",&page);
    assert_eq!(entry["unchanged"], true);
    let (entry, _) = deliver(&other,Some(&second),"same-other",&page);
    assert_eq!(entry["unchanged"], true);
    let (entry, _) = deliver(&other,Some(&first),"wrong-stream",&page);
    assert!(entry["unchanged"].is_null());
    // Layout/native scale changes must reset the basis even if delivered dimensions are identical.
    for moved in [Shot{surface:Surface{x:10,..shot.surface.clone()},..shot.clone()},
        Shot{source_pixels:(1920,1080),..shot.clone()}] {
        let (entry,_) = deliver(&moved,Some(&first),"new-basis",&page);
        assert!(entry["unchanged"].is_null());
    }
    // Full-image coordinates map through a fractional scale and negative monitor origin.
    assert_eq!(point(&shot,Some(150),Some(150)).unwrap(),(-1017,407));
    assert!(point(&shot,Some(320),Some(0)).is_err());
    assert!(point(&shot,Some(-1),Some(0)).is_err());
    assert!(action_shot(&[shot.clone(),other.clone()],None).is_err());
    assert_eq!(action_shot(&[shot.clone(),other],Some("monitor-1")).unwrap().image_id,"monitor-1");
}
#[test]
fn lone_action_becomes_a_one_item_batch() {
    let click = json!({"action":"click","x":1,"y":2});
    let args = tolerate_slips(&json!({"operation":"act","snapshotId":"s","action":click,"look":true}));
    assert_eq!(args, json!({"operation":"act","snapshotId":"s","actions":[click]}));
    assert!(serde_json::from_value::<Request>(args).is_ok());
    // Ambiguous shapes stay untouched so the strict schema still reports them.
    let both = json!({"operation":"act","action":click,"actions":[]});
    assert_eq!(tolerate_slips(&both), both);
}
#[test]
fn weak_model_action_shapes_are_normalized_instead_of_bounced() {
    let args = tolerate_slips(&json!({"operation":"act","snapshotId":"s","actions":[
        {"type":"left_click","x":"12","y":34.6},
        {"action":"text","value":"hi"},
        {"action":"key","text":"Enter"},
        {"action":"sleep","duration":200}]}));
    assert_eq!(args["actions"], json!([
        {"action":"click","x":12,"y":35},
        {"action":"type","text":"hi"},
        {"action":"press","key":"Enter"},
        {"action":"wait","ms":200}]));
    assert!(serde_json::from_value::<Request>(args).is_ok());
}
#[test]
fn app_rules_only_follow_the_observed_app() {
    let pack = app_rules("Excel.exe", "销售表 - Excel").expect("表格类规则");
    assert!(pack["rules"].as_array().unwrap().iter().any(|r| r.as_str().unwrap_or_default().contains("名称框")));
    let chat = app_rules("WXWork.exe", "企业微信").expect("聊天类规则");
    assert!(chat["rules"].as_array().unwrap().iter().any(|r| r.as_str().unwrap_or_default().contains("不要传 submit=true")));
    assert!(app_rules("explorer.exe", "文档").is_some());
    assert!(app_rules("SomeInternalTool.exe", "面板").is_none(), "没写规则的应用不追加提示词");
}
#[test]
fn target_actions_map_through_the_guarded_point() {
    assert!(has_target(&json!({"actions":[{"action":"press","key":"Enter"},{"action":"click","target":"v2"}]})));
    assert!(has_target(&json!({"action":{"action":"click","target":"搜索框"}})));
    assert!(!has_target(&json!({"actions":[{"action":"click","x":1,"y":2}]})));
    // Image pixel (800,400) → desktop surface, through the same region/DPI mapping as x/y input.
    let shot = Shot { image_id:"crop".into(), surface:Surface{id:1,pid:None,x:-1920,y:-100,width:1920,height:1080},
        pixels:(1600,800),source_pixels:(3840,2160),region:Some(Region{x:200,y:100,width:800,height:400}),overlay:None,desktop_capture:false,wgc_window:None,host_monitor_id:Some(1) };
    assert_eq!(point(&shot, Some(800), Some(400)).unwrap(), (-1620,50));
}    #[test]
fn local_image_regions_and_actual_pointer_validation() {
    let shot=Shot {image_id:"crop".into(),surface:Surface{id:1,pid:None,x:-1920,y:-100,width:1920,height:1080},
        pixels:(400,200),source_pixels:(3840,2160),region:Some(Region{x:200,y:100,width:800,height:400}),overlay:None,desktop_capture:false,wgc_window:None,host_monitor_id:Some(1)};
    let region=image_region(&shot,Region{x:50,y:25,width:100,height:50}).unwrap();
    assert_eq!((region.x,region.y,region.width,region.height),(300,150,200,100));
    assert!(image_region(&shot,Region{x:399,y:0,width:2,height:1}).is_err());
    assert!(pointer_matches((-1920,-100),(-1919,-99)));
    assert!(pointer_matches((-1920,-100),(-1918,-98)));
    assert!(!pointer_matches((-1920,-100),(-1917,-100)));
    assert!(!pointer_matches((2250,55),(2250,58)));
    // VIRTUALDESK mapping: Windows floors n*size/65536; edges and negative origins must land exactly.
    for (origin, size) in [(-1920, 4480), (0, 1920), (-3840, 11520)] {
        for p in [origin, origin + 1, origin + size / 2, origin + size - 1] {
            let n = virtual_desk_coordinate(p, origin, size) as i64;
            assert_eq!(origin as i64 + n * size as i64 / 65536, p as i64);
        }
    }
    assert_eq!(virtual_desk_coordinate(-5000, -1920, 4480), 0);
    assert!(!pointer_matches((2250,55),(2054,188))); // Reported multi-monitor miss is not rounding.
    assert!(!pointer_matches((i32::MIN,0),(i32::MAX,0)));
    let bad=run("test".into(),json!({"operation":"act","regionSpace":"unknown"})).unwrap();
    assert_eq!(bad["status"],"not_executed");
}
#[test]
fn observation_samples_once_even_with_animation_or_delayed_content() {
    use xcap::image::{Rgba, RgbaImage};
    let old = RgbaImage::from_pixel(100, 100, Rgba([255, 255, 255, 255]));
    let new = RgbaImage::from_pixel(100, 100, Rgba([0, 0, 0, 255]));
    let mut caret = old.clone();
    caret.put_pixel(40, 5, Rgba([0, 0, 0, 255]));
    assert_eq!(changed_tiles(&old, &caret, None).unwrap().iter().filter(|c| **c).count(), 1);
    assert!(changed_tiles(&old, &caret, None).unwrap()[1]);
    assert!(changed_tiles(&old, &RgbaImage::new(101, 100), None).is_none());

    // Single-frame observation must not chase either a blinking caret or a full-screen animation.
    for moving in [&caret, &new] {
        let mut calls = 0;
        for expected in [&old, moving, &old, moving] {
            let before = calls;
            let (frame, report, overlay) = sample_image(|| {
                calls += 1;
                Ok(CapturedFrame {
                    image: Arc::new(if calls % 2 == 1 { old.clone() } else { moving.clone() }),
                    fresh: true,
                    dirty_rects: None,
                })
            }, None).unwrap();
            assert_eq!(calls, before + 1);
            assert_eq!(frame.as_ref(), expected);
            assert_eq!(report["samples"], 1);
            assert_eq!(report["status"], "not_checked");
            assert!(report.get("ignoredMotion").is_none());
            assert!(overlay.is_none());
        }
    }
    // Delayed content is not polled implicitly; return the current frame without claiming readiness.
    let (frame, _, _) = sample_image(|| Ok(CapturedFrame { image: Arc::new(old), fresh: true, dirty_rects: None }), None).unwrap();
    assert_ne!(frame.as_ref(), &new);
    assert!(matches!(sample_image(|| Err("capture failed".into()), None), Err(e) if e == "capture failed"));
    let result = run("validation".into(), json!({"operation":"act", "snapshotId":"old", "unexpected":true, "notes":"unverified notes"})).unwrap();
    assert_eq!(result["operation"], "act");
    assert_eq!(result["basedOnSnapshotId"], "old");
    assert_eq!(result["verification"], "unverified");
    assert!(result.get("verificationNotice").is_none());
    assert_eq!(result["status"], "not_executed");
    assert_eq!(result["completedActions"], 0);
    assert_eq!(result["inputAttempted"], false);
    assert!(result["error"].is_string());
    assert!(result.get("notes").is_none(), "notes should not be echoed back in JSON receipts");
}
#[test]
fn post_action_settle_waits_for_async_ui_switch_and_bounds_video_motion() {
    use xcap::image::{Rgba, RgbaImage};
    let transition = RgbaImage::from_pixel(128, 128, Rgba([255, 255, 255, 255]));
    let switched = RgbaImage::from_pixel(128, 128, Rgba([20, 20, 20, 255]));
    let mut caret = switched.clone();
    caret.put_pixel(40, 5, Rgba([255, 255, 255, 255]));

    // 1) Async UI transition: frame 1 is half-rendered, frame 2 switches, frame 3 stabilizes.
    let mut seq = [transition.clone(), switched.clone(), switched.clone()].into_iter();
    let mut sleeps = 0;
    let (frame, report, _) = sample_settled_with(
        || Ok(seq.next().unwrap()),
        None,
        Duration::from_millis(140),
        4,
        |_| sleeps += 1,
    ).unwrap();
    assert_eq!(frame, switched);
    assert_eq!(report["status"], "settled");
    assert_eq!(report["samples"], 3);
    assert_eq!(sleeps, 2);

    // 2) Blinking caret (<=2 changed tiles) settles on the second sample without extra waiting.
    let mut caret_seq = [switched.clone(), caret.clone()].into_iter();
    let (frame, report, _) = sample_settled_with(
        || Ok(caret_seq.next().unwrap()),
        None,
        Duration::from_millis(140),
        4,
        |_| {},
    ).unwrap();
    assert_eq!(frame, caret);
    assert_eq!(report["status"], "settled");
    assert_eq!(report["samples"], 2);
    assert_eq!(report["changedTiles"], 1);

    // 3) Full-screen continuous motion stops at max_samples with timed_out and returns latest frame.
    let mut ticks = 0usize;
    let (frame, report, _) = sample_settled_with(
        || {
            ticks += 1;
            Ok(if ticks % 2 == 1 { transition.clone() } else { switched.clone() })
        },
        None,
        Duration::from_millis(140),
        4,
        |_| {},
    ).unwrap();
    assert_eq!(ticks, 4);
    assert_eq!(frame, switched);
    assert_eq!(report["status"], "timed_out");
    assert_eq!(report["samples"], 4);

    // 4) Action gating: interactive UI actions (including scroll via bounded fast scroll-settle) settle; pure move/wait stay single-frame.
    let parse = |v: Value| serde_json::from_value::<Vec<Action>>(v).unwrap();
    assert!(should_settle_after(&parse(json!([{"action":"click","x":1,"y":1}])), 1));
    assert!(should_settle_after(&parse(json!([{"action":"type","text":"hi"}])), 1));
    assert!(should_settle_after(&parse(json!([{"action":"press","key":"Enter"}])), 1));
    assert!(should_settle_after(&parse(json!([{"action":"scroll","delta":3}])), 1));
    assert!(!should_settle_after(&parse(json!([{"action":"move","x":1,"y":1},{"action":"wait","ms":50}])), 2));
    assert!(!should_settle_after(&parse(json!([{"action":"click","x":1,"y":1}])), 0));
}
#[cfg(windows)]
#[test]
#[ignore = "needs a real desktop: cargo test --lib elements_reports_screen_pixels_without_a_snapshot -- --ignored"]
fn elements_reports_screen_pixels_without_a_snapshot() {
    // 没有快照也要能读控件树：坐标原样是屏幕物理像素，不做图片换算。
    let own = std::process::id();
    let target = xcap::Window::all().ok().and_then(|all| {
        all.into_iter().find(|w| {
            w.pid().ok() != Some(own) && w.is_minimized().ok() == Some(false) && w.width().ok().unwrap_or(0) > 200
        })
    });
    let Some(window) = target else {
        eprintln!("skipped: 没有其它可见窗口可观察");
        return;
    };
    let request: Request = serde_json::from_value(json!({"operation":"elements","maxItems":5})).unwrap();
    let value = controls(window.id().unwrap(), None, &request).expect("controls");
    assert_eq!(value["coordinateSpace"], "screen-pixels");
    assert!(value["snapshotId"].is_null() && value["imageId"].is_null());
    for item in value["items"].as_array().unwrap().iter() {
        let (x, y) = (item["x"].as_i64().unwrap(), item["y"].as_i64().unwrap());
        let (w, h) = (item["width"].as_i64().unwrap(), item["height"].as_i64().unwrap());
        assert!(w > 0 && h > 0, "{item}");
        assert_eq!(item["center"]["x"].as_i64().unwrap(), x + w / 2);
        assert_eq!(item["center"]["y"].as_i64().unwrap(), y + h / 2);
    }
    eprintln!(
        "windowId={} items={} first={:?}",
        window.id().unwrap(),
        value["items"].as_array().unwrap().len(),
        value["items"].as_array().unwrap().first().map(|item| item["name"].clone())
    );
}

#[test]
fn screen_space_skips_the_shot_and_keeps_keyboard_out() {
    let request = |v: Value| serde_json::from_value::<Request>(v).unwrap();
    let actions = |v: Value| serde_json::from_value::<Vec<Action>>(v).unwrap();
    // 屏幕空间允许负坐标（多显示器在左/上），图片空间仍必须有图。
    assert_eq!(resolve_point(None, Space::Screen, Some(-1200), Some(40)).unwrap(), (-1200, 40));
    assert!(resolve_point(None, Space::Image, Some(10), Some(10)).is_err());
    // 屏幕模式只做指针动作：键盘/文字的焦点校验必须先有一张观察。
    for batch in [json!([{"action":"type","text":"x"}]), json!([{"action":"press","key":"Enter"}])] {
        let err = screen_precheck(&request(json!({"operation":"act"})), &actions(batch)).unwrap_err();
        assert!(err.contains("type/press"), "{err}");
    }
    // 不需要也不接受观察/后台模式参数。
    let click = actions(json!([{"action":"click","x":1,"y":2}]));
    for extra in [json!({"background":true}), json!({"imageId":"i"}), json!({"snapshotId":"s"})] {
        let mut args = json!({"operation":"act"});
        for (key, value) in extra.as_object().unwrap() { args[key.as_str()] = value.clone(); }
        assert!(screen_precheck(&request(args), &click).is_err(), "{extra}");
    }
    assert!(screen_precheck(&request(json!({"operation":"act"})), &click).is_ok());
    // 坐标缺失仍按动作校验：scroll 需要定位点，drag 需要终点。
    assert!(screen_precheck(&request(json!({"operation":"act"})), &actions(json!([{"action":"scroll","delta":1}]))).is_err());
    assert!(screen_precheck(&request(json!({"operation":"act"})), &actions(json!([{"action":"drag","x":1,"y":2}]))).is_err());
}

#[test]
fn taskbar_overlay_updates_only_exempt_unchanged_geometry() {
    use xcap::image::{Rgba, RgbaImage};
    use crate::taskbar_status::Rect;
    let original = RgbaImage::from_pixel(200, 200, Rgba([20,20,20,255]));
    let bounds = Rect { left:-50, top:-30, right:-20, bottom:30 };
    let shot = Shot { image_id:"crop".into(), surface:Surface{id:1,pid:None,x:-100,y:-50,width:100,height:100},
        pixels:(100,100), source_pixels:(200,200), region:Some(Region{x:40,y:40,width:100,height:100}),
        overlay:Some(bounds), desktop_capture:true, wgc_window:None, host_monitor_id:Some(1) };
    let exclude = overlay_region(&shot.surface, shot.source_pixels, shot.overlay).unwrap();
    assert_eq!(exclude, crate::visual_guard::PixelRect { left:100, top:40, right:160, bottom:160 });
    let mut updated = original.clone();
    for y in exclude.top..exclude.bottom { for x in exclude.left..exclude.right {
        updated.put_pixel(x,y,Rgba([220,220,220,255]));
    } }
    let action:Action = serde_json::from_value(json!({"action":"click","x":56,"y":60})).unwrap();
    assert_eq!(point(&shot,action.x,action.y).unwrap(),(-52,0));
    let still = |a: &RgbaImage, b: &RgbaImage, ex| !changed_tiles(a, b, ex).unwrap().contains(&true);
    assert!(still(&original,&updated,Some(exclude)));
    assert!(!still(&original,&updated,None));
    // Comparisons never mask or alter the pixels returned to the model.
    assert_eq!(updated.get_pixel(100,100).0,[220,220,220,255]);
    for current in [None, Some(Rect{left:-49,..bounds}), Some(Rect{right:-19,..bounds}),
        Some(Rect{top:-29,..bounds}), Some(Rect{bottom:31,..bounds})] {
        assert!(check_overlay(&shot,&action,current).unwrap().is_none());
    }
    let absent = Shot { overlay:None, ..shot.clone() };
    assert!(check_overlay(&absent,&action,Some(bounds)).unwrap().is_none());
    for value in [json!({"action":"click","x":60,"y":60}),
        json!({"action":"drag","x":56,"y":60,"toX":60,"toY":60})] {
        let inside:Action = serde_json::from_value(value).unwrap();
        assert!(check_overlay(&shot,&inside,Some(bounds)).is_err());
    }
    for y in 96..105 { for x in 92..100 { updated.put_pixel(x,y,Rgba([200,0,0,255])); } }
    assert!(!still(&original,&updated,Some(exclude)));
    let other_monitor = Surface { x:0,y:0,..shot.surface.clone() };
    assert!(overlay_region(&other_monitor,shot.source_pixels,Some(bounds)).is_none());
    let other_shot = Shot { surface:other_monitor, overlay:None, ..shot.clone() };
    assert!(check_overlay(&other_shot,&action,Some(bounds)).is_ok());
    let fractional = Surface { x:0,y:0,width:3,height:3,..shot.surface.clone() };
    assert!(overlay_region(&fractional,(2,2),Some(Rect{left:1,top:1,right:2,bottom:2})).is_none());
    assert!(overlay_region(&shot.surface,shot.source_pixels,None).is_none());
}
#[test]
fn cursor_marker_tracks_actual_position_in_scaled_regions() {
    let surface = Surface { id:1, pid:None, x:-1920, y:-100, width:1920, height:1080 };
    let region = Region { x:200, y:100, width:800, height:400 };
    let original = xcap::image::RgbaImage::from_pixel(400, 200, xcap::image::Rgba([255,255,255,255]));
    let mut image = original.clone();
    assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1620,50)), Some((200,100)));
    let tip = image.get_pixel(200,100).0;
    assert!(tip[0] < 250 && tip != [255,255,255,255], "剑尖落在热点上: {tip:?}");
    let blade = image.get_pixel(208,107).0;
    assert!(blade[2] > blade[0] && blade[0] < 120 && blade != [255,255,255,255], "剑身自剑尖向右下延伸（曜石冷青）: {blade:?}");
    assert_eq!(image.get_pixel(190,90), original.get_pixel(190,90), "光晕之外不改动原图");
    assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1820,-50)), Some((0,0)));
    let unchanged = image.clone();
    assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1821,-50)), None);
    assert_eq!(mark_cursor(&mut image, &surface, (3840,2160), Some(region), (-1420,-50)), None);
    assert_eq!(image, unchanged);
    // Round trip with a 1920→1600 downscale: image (485,151) clicks desktop (582,181) and is marked back there.
    let full = Surface { id:1, pid:None, x:0, y:0, width:1920, height:1080 };
    let mut shot = xcap::image::RgbaImage::new(1600, 900);
    assert_eq!(mark_cursor(&mut shot, &full, (1920,1080), None, (582,181)), Some((485,151)));
}
// Deterministic screenshot pipeline benchmark; no desktop input or live capture.
#[test]
#[ignore]
fn screenshot_pipeline_benchmark() {
    let source = xcap::image::RgbaImage::from_fn(1920, 1080, |x, y| {
        let v = if (x / 120 + y / 24) % 2 == 0 { 245 } else { 45 };
        xcap::image::Rgba([v, v, v, 255])
    });
    let expected = xcap::image::imageops::resize(&source, 1600, 900, xcap::image::imageops::FilterType::Triangle);
    for _ in 0..3 {
        let started = Instant::now();
        let resized = xcap::image::DynamicImage::ImageRgba8(source.clone())
            .resize_exact(1600, 900, xcap::image::imageops::FilterType::Triangle).into_rgba8();
        let resize_ms = started.elapsed().as_millis();
        assert_eq!(resized, expected);
        let started = Instant::now();
        let encoded = crate::visual_guard::encode_webp(&resized).unwrap();
        let encode_ms = started.elapsed().as_millis();
        assert_eq!(xcap::image::load_from_memory(&encoded).unwrap().to_rgba8(), resized);
        eprintln!("screenshot pipeline (lossless WebP): resize={resize_ms}ms encode={encode_ms}ms bytes={}", encoded.len());
    }
}
#[cfg(windows)]
#[test]
fn windows_shortcuts() {
    for letter in b'a'..=b'z' {
        let lower = keys(&format!("Ctrl+{}", letter as char)).unwrap();
        let upper = keys(&format!("Ctrl+{}", letter.to_ascii_uppercase() as char)).unwrap();
        assert_eq!(lower, upper);
        assert_eq!(upper, vec![Key::Control, Key::Other(letter.to_ascii_uppercase() as u32)]);
    }
    assert_eq!(keys("Ctrl+Shift+S").unwrap(), vec![Key::Control, Key::Shift, Key::Other(0x53)]);
    assert_eq!(keys("Win+1").unwrap(), vec![Key::Meta, Key::Other(0x31)]);
    // Windows OEM punctuation shortcuts + literal `+` combos must map to physical VK codes, not Key::Unicode.
    assert_eq!(keys("Ctrl+-").unwrap(), vec![Key::Control, Key::Other(0xBD)]);
    assert_eq!(keys("Ctrl+=").unwrap(), vec![Key::Control, Key::Other(0xBB)]);
    assert_eq!(keys("Ctrl++").unwrap(), vec![Key::Control, Key::Other(0xBB)]);
    assert_eq!(keys("Ctrl+Shift++").unwrap(), vec![Key::Control, Key::Shift, Key::Other(0xBB)]);
    assert_eq!(keys("Ctrl+/").unwrap(), vec![Key::Control, Key::Other(0xBF)]);
    assert_eq!(keys("Ctrl+,").unwrap(), vec![Key::Control, Key::Other(0xBC)]);
    assert_eq!(keys("Ctrl+.").unwrap(), vec![Key::Control, Key::Other(0xBE)]);
    assert_eq!(keys("Ctrl+[").unwrap(), vec![Key::Control, Key::Other(0xDB)]);
    assert_eq!(keys("Ctrl+]").unwrap(), vec![Key::Control, Key::Other(0xDD)]);
    assert_eq!(keys("Ctrl+;").unwrap(), vec![Key::Control, Key::Other(0xBA)]);
    assert_eq!(keys("Ctrl+`").unwrap(), vec![Key::Control, Key::Other(0xC0)]);
    assert_eq!(keys("Insert").unwrap(), vec![Key::Other(0x2D)]);
    assert_eq!(keys("PrintScreen").unwrap(), vec![Key::Other(0x2C)]);
}

#[test]
fn split_key_combo_handles_literal_plus_and_trailing_plus() {
    assert_eq!(split_key_combo("Ctrl+C"), vec!["Ctrl", "C"]);
    assert_eq!(split_key_combo("Ctrl++"), vec!["Ctrl", "+"]);
    assert_eq!(split_key_combo("Ctrl+Shift++"), vec!["Ctrl", "Shift", "+"]);
    assert_eq!(split_key_combo("+"), vec!["+"]);
}

#[test]
fn adaptive_glide_batch_delay_dedup_delta_and_cancellation() {
    // Adaptive glide: intermediate batch steps stay within 30..=50ms.
    let short_near = glide_ms_adaptive((0, 0), (120, 0), true);
    let short_ms = glide_ms_adaptive((0, 0), (1600, 900), true);
    assert!((45.0..=110.0).contains(&short_near), "short_near={short_near}");
    assert!((45.0..=110.0).contains(&short_ms), "short_ms={short_ms}");
    assert!(short_ms > short_near, "longer short_batch_step should scale smoothly: {short_near} -> {short_ms}");
    assert!(glide_ms_adaptive((0, 0), (1600, 900), false) > 100.0);

    // Trailing reaction delay stays crisp (65ms, never 0ms) so Sample 1 never grabs t≈0ms.
    let batch: Vec<Action> = serde_json::from_value(json!([
        {"action": "click", "x": 10, "y": 10},
        {"action": "click", "x": 20, "y": 20}
    ])).unwrap();
    assert_eq!(action_delay_for_batch(&batch, 0, true), Duration::from_millis(65));
    assert_eq!(action_delay_for_batch(&batch, 1, true), Duration::from_millis(65));
    assert_eq!(action_delay_for_batch(&batch, 1, false), Duration::from_millis(65));

    // Structured delta computes changed region and windowChanged cleanly.
    use xcap::image::{Rgba, RgbaImage};
    let a = RgbaImage::from_pixel(128, 128, Rgba([240, 240, 240, 255]));
    let mut b = a.clone();
    b.put_pixel(40, 70, Rgba([10, 10, 10, 255]));
    let d_same =
        compute_post_action_delta(Some((1, 10)), Some((1, 10)), Some(&a), Some(&a), None, false);
    assert_eq!(d_same["changed"], false);
    assert_eq!(d_same["changedTiles"], 0);
    assert!(d_same.get("changedRegion").is_none());
    assert!(d_same.get("elementsChanged").is_none());

    // J6: UIA mutation (`elements_changed = true`) under `feedback="elements"|"auto"` sets
    // `changed: true` and `elementsChanged: true` even without fresh pixel capture!
    let d_uia_only =
        compute_post_action_delta(Some((1, 10)), Some((1, 10)), Some(&a), Some(&a), None, true);
    assert_eq!(d_uia_only["changed"], true);
    assert_eq!(d_uia_only["elementsChanged"], true);
    assert_eq!(d_uia_only["changedTiles"], 0);

    let d_diff = compute_post_action_delta(
        Some((1, 10)),
        Some((2, 20)),
        Some(&a),
        Some(&b),
        Some(json!({"role": "edit", "name": "Search", "value": "hi", "editable": true})),
        false,
    );
    assert_eq!(d_diff["changed"], true);
    assert_eq!(d_diff["changedTiles"], 1);
    assert_eq!(d_diff["windowChanged"], true);
    assert_eq!(d_diff["changedRegion"], json!([32, 64, 32, 32]));
    assert_eq!(d_diff["focus"]["value"], "hi");

    // Cancellation propagates immediately to sleep_cancellable and lease_input_cancellable.
    let flag = Arc::new(AtomicBool::new(true));
    {
        let _scope = CancelScope::enter(Some(Arc::clone(&flag)));
        assert!(is_cancelled());
        let err = sleep_cancellable(Duration::from_secs(5)).unwrap_err();
        assert!(err.contains("取消"), "{err}");
    }
    assert!(!is_cancelled());
    let lease_err = lease_input_cancellable("jianlai", Duration::from_secs(1), Some(&flag)).unwrap_err();
    assert!(lease_err.contains("取消"), "{lease_err}");
}
#[test]
fn glide_ends_exactly_and_stays_bounded() {
    for (from, to, bend) in [((0, 0), (800, 300), 0.1), ((500, 500), (10, 20), -0.1), ((7, 7), (7, 7), 0.05)] {
        assert_eq!(glide_at(from, to, bend, 0.0), from);
        assert_eq!(glide_at(from, to, bend, 1.0), to);
        let ms = glide_ms(from, to);
        assert!((55.0..=210.0).contains(&ms));
        let d = |p: (i32, i32)| ((to.0 - p.0) as f64).hypot((to.1 - p.1) as f64);
        let path: Vec<_> = (0..=50).map(|i| glide_at(from, to, bend, i as f64 / 50.0)).collect();
        // Approaches the target without overshooting or wandering back.
        assert!(path.windows(2).all(|w| d(w[1]) <= d(w[0]) + 1.0), "{from:?}->{to:?}");
    }
    assert!(glide_ms((0, 0), (2000, 0)) > glide_ms((0, 0), (50, 0)));

    // Lateral Bezier bow MUST stay strictly capped `<= 20px` even across 2500px HiDPI/4K sweeps.
    for (from, to, bend) in [
        ((0, 0), (2500, 0), 0.25),
        ((0, 0), (2500, 0), -0.25),
        ((100, 200), (2100, 1700), 0.25), // dist = 2500px diagonal
        ((2100, 1700), (100, 200), -0.15),
    ] {
        let dx = (to.0 - from.0) as f64;
        let dy = (to.1 - from.1) as f64;
        let dist = dx.hypot(dy);
        for i in 0..=100 {
            let p = glide_at(from, to, bend, i as f64 / 100.0);
            let px = (p.0 - from.0) as f64;
            let py = (p.1 - from.1) as f64;
            let lateral = (px * dy - py * dx).abs() / dist;
            assert!(
                lateral <= MAX_GLIDE_ARC_PX,
                "lateral bow {lateral:.2}px exceeded {MAX_GLIDE_ARC_PX}px for {from:?}->{to:?} bend={bend} i={i}"
            );
        }
    }
}

#[test]
fn waits_are_not_paid_twice() {
    let actions: Vec<Action> = serde_json::from_value(json!([
        {"action":"click","x":10,"y":10}, {"action":"wait","ms":400},
        {"action":"type","text":"test"}, {"action":"wait","ms":500},
        {"action":"move","x":20,"y":20}, {"action":"click","x":20,"y":20},
        {"action":"type","text":"next"}
    ])).unwrap();
    let delays: Vec<_> = (0..actions.len()).map(|i| action_delay(&actions, i).as_millis()).collect();
    assert_eq!(delays, [0, 0, 0, 0, 0, 65, 65]);
    let chained: Vec<Action> = serde_json::from_value(json!([
        {"action":"click","x":10,"y":10}, {"action":"type","text":"a"},
        {"action":"press","key":"Enter"}, {"action":"press","key":"Tab"}
    ])).unwrap();
    let delays: Vec<_> = (0..chained.len()).map(|i| action_delay(&chained, i).as_millis()).collect();
    assert_eq!(delays, [65, 65, 25, 65]);
    for action in ["click", "double_click", "drag", "type", "press", "scroll", "dismiss", "wait", "move"] {
        let batch: Vec<Action> = serde_json::from_value(json!([{ "action": action }])).unwrap();
        assert_eq!(action_delay(&batch, 0).as_millis(), if matches!(action, "move" | "wait") { 0 } else { 65 }, "{action}");
    }
    let explicit: Vec<Action> = serde_json::from_value(json!([{"action":"press","key":"Ctrl+C"},{"action":"wait","ms":400}])).unwrap();
    assert_eq!(action_delay(&explicit, 0), Duration::ZERO);
    assert_eq!(action_delay(&explicit, 1), Duration::ZERO);
    assert!(run("validation".into(), json!({"operation":"screenshot","windowId":1,"monitorId":2})).is_err());
    // Consecutive scrolls at one point must not be blocked by the pre-batch pixel guard.
    let scroll: Action = serde_json::from_value(json!({"action":"scroll","x":1,"y":1,"delta":3})).unwrap();
    assert!(!guarded_pointer(&scroll) && guarded_pointer(&actions[0]));
    assert_eq!(action_delay(&[scroll, chained.into_iter().next().unwrap()], 0).as_millis(), 65);
}
#[test]
fn executed_notice_reports_only_completed_inputs_without_echoing_intent() {
    let actions: Vec<Action> = serde_json::from_value(json!([
        {"action":"click","x":649,"y":341}, {"action":"wait","ms":200},
        {"action":"press","key":"Enter"}])).unwrap();
    assert_eq!(executed_notice(&actions, 2, Some("发送搜索结果里的表情")).as_deref(),
        Some("本批已执行：click(649,341)。"));
    assert_eq!(executed_notice(&actions, 1, None).as_deref(), Some("本批已执行：click(649,341)。"));
    assert_eq!(executed_notice(&actions, 3, Some(" ")).as_deref(),
        Some("本批已执行：click(649,341)、press(Enter)。"));
    assert!(executed_notice(&actions, 0, Some("发送")).is_none());
    assert!(executed_notice(&actions[1..2], 1, None).is_none());
    let others: Vec<Action> = serde_json::from_value(json!([
        {"action":"drag","x":1,"y":2,"toX":3,"toY":4},
        {"action":"scroll","x":5,"y":6,"delta":-2,"axis":"horizontal"},
        {"action":"type","text":"你好🦀"}])).unwrap();
    assert_eq!(executed_notice(&others, 3, None).as_deref(),
        Some("本批已执行：drag(1,2→3,4)、scroll(horizontal,-2)、type(3字符)。"));
}

#[test]
fn scroll_frames_respect_feedback_and_skip_consecutive_scrolls_and_trailing_waits() {
    let actions: Vec<Action> = serde_json::from_value(json!([
        {"action":"scroll","x":1,"y":1,"delta":3}, {"action":"wait","ms":400},
        {"action":"scroll","x":1,"y":1,"delta":3}, {"action":"wait","ms":400}
    ])).unwrap();
    for feedback in [None, Some("screenshot"), Some("desktop")] {
        let frames: Vec<_> = (0..actions.len()).filter_map(|i| scroll_frame_index(&actions, i, feedback).map(|s| (i, s))).collect();
        assert_eq!(frames, [], "consecutive scroll+wait should emit no intermediate frame");
    }
    assert!((0..actions.len()).all(|i| scroll_frame_index(&actions, i, Some("none")).is_none()));
    assert!(scroll_frame_index(&actions[..1], 0, None).is_none());
    let consecutive: Vec<Action> = serde_json::from_value(json!([
        {"action":"scroll"}, {"action":"scroll"}, {"action":"wait"}, {"action":"wait"}, {"action":"press"}
    ])).unwrap();
    let frames: Vec<_> = (0..consecutive.len()).filter_map(|i| scroll_frame_index(&consecutive, i, None).map(|s| (i, s))).collect();
    assert_eq!(frames, [(3, 1)]);
}

#[test]
fn coordinates_keys_and_validation() {
    let shot = Shot { overlay:None, desktop_capture:false,
        wgc_window: None,
        host_monitor_id: Some(1),
        image_id: "test".into(),
        surface: Surface {
            id: 1,
            pid: None,
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        },
        pixels: (3840, 2160),
        source_pixels: (3840, 2160), region: None,
    };
    let shots = vec![shot.clone()];
    assert_eq!(action_shot(&shots, None).unwrap().image_id, "test");
    assert!(action_shot(&shots, Some("wrong")).is_err());
    assert!(action_shot(&[shot.clone(), shot.clone()], None).is_err());
    assert!(action_shot(&shots, Some("test")).is_ok());
    assert_eq!(point(&shot, Some(1920), Some(1080)).unwrap(), (-960, 540));
    assert!(point(&shot, Some(3840), Some(0)).is_err());
    assert!(point(&shot, Some(-1), Some(0)).is_err());
    assert!(point(&shot, None, Some(0)).is_err());
    let scaled = Shot { pixels: (960, 540), ..shot.clone() };
    assert_eq!(point(&scaled, Some(480), Some(270)).unwrap(), (-959, 541));
    assert_eq!(point(&scaled, Some(959), Some(539)).unwrap(), (-1, 1079));
    let desktop = Shot { surface: Surface { x:0, y:0, ..shot.surface.clone() }, pixels:(1600,900), ..shot.clone() };
    // The reported click was on the toolbar in the source image, not a DPI offset.
    assert_eq!(point(&desktop, Some(860), Some(520)).unwrap(), (1032, 624));
    let region = Region { x:200, y:100, width:800, height:400 };
    region.validate(shot.source_pixels).unwrap();
    let cropped = Shot { region:Some(region), pixels:(400,200), ..shot.clone() };
    assert_eq!(point(&cropped, Some(0), Some(0)).unwrap(), (-1820,50));
    assert_eq!(point(&cropped, Some(200), Some(100)).unwrap(), (-1620,150));
    assert!(point(&cropped, Some(400), Some(0)).is_err());
    assert_eq!(cropped.surface, shot.surface); // Geometry checks still cover the whole window.
    assert!(Region { x:u32::MAX, ..region }.validate(shot.source_pixels).is_err());
    assert!(Region { width:0, ..region }.validate(shot.source_pixels).is_err());
    assert!(Region { y:2100, ..region }.validate(shot.source_pixels).is_err());
    let wait: Action = serde_json::from_value(json!({"action":"wait","ms":15000})).unwrap();
    assert_eq!(validate(&wait, Some(&shot)).unwrap_err(), "ms=15000，允许范围为 0–10000");
    assert!(validate(&serde_json::from_value(json!({"action":"wait","ms":10000})).unwrap(), None).is_ok());
    assert!(validate(&serde_json::from_value(json!({"action":"dismiss"})).unwrap(), Some(&shot)).is_ok());
    assert!(validate(&serde_json::from_value(json!({"action":"type","x":10,"y":10,"text":"hi","clear":true,"submit":true})).unwrap(), Some(&shot)).is_ok());
    assert!(validate(&serde_json::from_value(json!({"action":"drag","x":1,"y":1,"toX":2,"toY":2,"glide":true})).unwrap(), Some(&shot)).is_ok());
    assert_eq!(keys("Ctrl+Shift+S").unwrap().len(), 3);
    assert!(keys("Ctrl+unknown").is_err());
    assert!(keys("Ctrl+Shift+Alt+Meta+S").is_err());
    for value in [
        json!({"action":"scroll","x":1,"y":1,"delta":101}),
        json!({"action":"wait","ms":10001}),
        json!({"action":"drag","x":1,"y":1}),
        json!({"action":"scroll","x":1,"y":1,"delta":1,"glide":true}),
        json!({"action":"click","x":1,"y":1,"clear":true}),
    ] {
        assert!(validate(&serde_json::from_value(value).unwrap(), Some(&shot)).is_err());
    }
}
#[test]
fn resolve_actions_maps_control_ids_primary_scroll_and_overlay_dismiss() {
    let shot = Shot {
        image_id: "monitor-1".into(),
        surface: Surface { id: 1, pid: None, x: 0, y: 0, width: 1920, height: 1080 },
        pixels: (1600, 900),
        source_pixels: (1920, 1080),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(1),
    };
    let snap = Snapshot {
        id: "s".into(),
        owner: "o".into(),
        taken: Instant::now(),
        window: None,
        max_edge: 1600,
        foreground: None,
        shots: vec![shot.clone()],
        invalidated: None,
        background: false,
        delivered: vec![],
        controls: vec![
            ControlTarget {
                id: 3, image_id: "monitor-1".into(), x: 420, y: 260,
                screen_x: 504, screen_y: 312,
                target_pid: Some(1234),
                rect: [380, 240, 80, 40],
                semantic: None,
            },
            ControlTarget {
                id: 7, image_id: "monitor-1".into(), x: 640, y: 360,
                screen_x: 768, screen_y: 432,
                target_pid: Some(1234),
                rect: [600, 340, 80, 40],
                semantic: None,
            },
        ],
        overlay_outside: Some(("monitor-1".into(), 120, 80)),
        overlay_is_non_confirm_popover: true,
        overlay_rect: None,
        primary_scroll: Some(("monitor-1".into(), 800, 500)),
        raw_resize_cache: vec![],
        last_elements_sig: None,
        last_disabled_buttons: None,
        #[cfg(windows)]
        last_focused: None,
    };
    let raw: Vec<Action> = serde_json::from_value(json!([
        {"action":"type","id":3,"text":"hello","clear":true,"submit":true},
        {"action":"scroll","delta":6},
        {"action":"dismiss"},
        {"action":"drag","id":3,"toId":7}
    ])).unwrap();
    let resolved = resolve_actions(&raw, &snap, &shot, false).unwrap();
    assert_eq!((resolved[0].x, resolved[0].y), (Some(420), Some(260)));
    assert_eq!(resolved[0].exact_screen, Some((504, 312)));
    assert_eq!(resolved[0].target_pid, Some(1234));
    assert_eq!((resolved[1].x, resolved[1].y), (Some(800), Some(500)));
    assert_eq!((resolved[2].x, resolved[2].y), (Some(120), Some(80)));
    assert_eq!((resolved[3].x, resolved[3].y), (Some(420), Some(260)));
    assert_eq!((resolved[3].to_x, resolved[3].to_y), (Some(640), Some(360)));
    assert_eq!(resolved[3].exact_to_screen, Some((768, 432)));
    for a in &resolved { assert!(validate(a, Some(&shot)).is_ok()); }
    // Unknown id fails clearly before input.
    let bad: Vec<Action> = serde_json::from_value(json!([{"action":"click","id":99}])).unwrap();
    assert!(resolve_actions(&bad, &snap, &shot, false).unwrap_err().contains("id=99"));
    // Background mode converts dismiss cleanly into click/press for backend compatibility.
    let bg_res = resolve_actions(&raw[2..3], &snap, &shot, true).unwrap();
    assert_eq!(bg_res[0].action, "click");
    assert_eq!((bg_res[0].x, bg_res[0].y), (Some(120), Some(80)));
}

#[test]
fn som_sig_invalidates_unchanged_jpeg_delivery_on_static_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let plain = xcap::image::RgbaImage::from_pixel(160, 120, xcap::image::Rgba([240, 240, 240, 255]));
    let mut entry1 = json!({"desktopBounds":{"x":0,"y":0,"width":160,"height":120},"originalWidth":160,"originalHeight":120});
    let f1 = crate::visual_guard::deliver_frame_jpeg_with_sig(
        &mut entry1, None, Some("monitor-1".into()), plain.clone(), None, dir.path().join("f1.jpg"), Some(101),
    ).unwrap().unwrap();
    assert!(entry1["unchanged"].is_null());

    let mut entry2 = json!({"desktopBounds":{"x":0,"y":0,"width":160,"height":120},"originalWidth":160,"originalHeight":120});
    let f2 = crate::visual_guard::deliver_frame_jpeg_with_sig(
        &mut entry2, Some(&f1), Some("monitor-1".into()), plain.clone(), None, dir.path().join("f2.jpg"), Some(101),
    ).unwrap().unwrap();
    assert_eq!(entry2["unchanged"], true);
    assert_eq!(entry2["path"], entry1["path"]);

    let mut entry3 = json!({"desktopBounds":{"x":0,"y":0,"width":160,"height":120},"originalWidth":160,"originalHeight":120});
    let _f3 = crate::visual_guard::deliver_frame_jpeg_with_sig(
        &mut entry3, Some(&f2), Some("monitor-1".into()), plain, None, dir.path().join("f3.jpg"), Some(202),
    ).unwrap().unwrap();
    assert!(entry3["unchanged"].is_null(), "changed SoM signature must invalidate unchanged-frame cache");
    assert_ne!(entry3["path"], entry1["path"]);
}
#[test]
fn read_only_requests_ignore_unrelated_fields_but_validate_observation_parameters() {
    let windows = run("validation".into(), json!({"operation":"windows","maxEdge":1,
        "actions":"not an array","region":"not a region","snapshotId":123})).unwrap_err();
    assert!(windows.contains("maxEdge"), "unrelated action/crop fields must not block windows: {windows}");
    let screenshot = run("validation".into(), json!({"operation":"screenshot","actions":"not an array",
        "observe":[],"query":{},"regionSpace":"invalid"})).unwrap_err();
    assert!(screenshot.contains("regionSpace"));
    let crop = run("validation".into(), json!({"operation":"screenshot","region":{"x":-1,"y":0,"width":1,"height":1}})).unwrap_err();
    assert!(crop.contains("u32"), "crop coordinates must still be validated: {crop}");
}

#[test]
fn omitted_snapshot_binds_only_the_owned_live_mode_without_refreshing_it() {
    let mut snap = Snapshot {id:"current".into(),owner:"owner".into(),taken:Instant::now(),window:None,max_edge:1600,
        foreground:None,shots:vec![],invalidated:None,background:false,delivered:vec![],
        controls:vec![],overlay_outside:None,overlay_is_non_confirm_popover:false,overlay_rect:None,primary_scroll:None,raw_resize_cache:vec![],last_elements_sig:None,last_disabled_buttons:None,
        #[cfg(windows)] last_focused:None};
    let taken = snap.taken;
    for mut id in [None,Some(String::new()),Some("  ".into())] {
        assert!(bind_input_snapshot(&mut id,Some(&snap),"owner",false).is_some());
        assert_eq!(id.as_deref(),Some("current")); assert_eq!(snap.taken,taken);
    }
    let mut explicit = Some("old".into());
    assert!(bind_input_snapshot(&mut explicit,Some(&snap),"owner",false).is_some());
    assert_eq!(explicit.as_deref(),Some("old"),"an explicit different basis is never silently replaced");
    for (owner,background,invalidated,expired) in [("other",false,false,false),("owner",true,false,false),
        ("owner",false,true,false),("owner",false,false,true)] {
        snap.invalidated=invalidated.then(||"consumed".into());
        snap.taken=if expired {taken-Duration::from_secs(181)} else {taken};
        let mut id=None;
        assert!(bind_input_snapshot(&mut id,Some(&snap),owner,background).is_none()); assert!(id.is_none());
    }
    let mut id=None; assert!(bind_input_snapshot(&mut id,None,"owner",false).is_none());
}

#[test]
fn invalid_wait_rejects_whole_batch_before_input() {
    let shot = Shot { overlay:None, desktop_capture:false, image_id:"monitor-1".into(),
        surface:Surface {id:1,pid:None,x:0,y:0,width:100,height:100}, pixels:(100,100), source_pixels:(100,100), region:None,
        wgc_window:None, host_monitor_id:Some(1) };
    store_snapshot("validation", false, Some(Snapshot {id:"validation".into(),owner:"validation".into(),
        taken:Instant::now(),window:None,max_edge:1600,foreground:None,shots:vec![shot],invalidated:None,background:false,delivered:vec![],
        controls:vec![],overlay_outside:None,overlay_is_non_confirm_popover:false,overlay_rect:None,primary_scroll:None,raw_resize_cache:vec![],last_elements_sig:None,last_disabled_buttons:None,
        #[cfg(windows)] last_focused:None}));
    store_snapshot("other-owner", false, None);
    let foreign = run("other-owner".into(), json!({"operation":"act","snapshotId":"old"})).unwrap();
    assert_eq!(foreign["completedActions"], 0);
    assert!(foreign.get("images").is_none());
    assert_eq!(load_snapshot("validation", false).unwrap().id, "validation");
    let original_taken = load_snapshot("validation", false).unwrap().taken;
    for request in [
        json!({"operation":"act","imageId":"monitor-1","actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]}),
        json!({"operation":"act","snapshotId":"","actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]}),
        json!({"actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]}),
    ] {
        // Invalid wait proves the omitted ID reached batch validation without injecting real input.
        let result = run("validation".into(), request).unwrap();
        assert!(result["error"].as_str().unwrap().contains("actions[1].ms=15000"));
        assert_eq!(result["status"], "not_executed");
        assert_eq!(result["completedActions"], 0);
        assert!(result.get("images").is_none(), "binding the current observation must not generate a new screenshot");
        let snap = load_snapshot("validation", false).unwrap();
        assert_eq!(snap.id, "validation");
        assert_eq!(snap.taken, original_taken);
    }
    for _ in 0..3 {
        let result = run("validation".into(), json!({"operation":"act","snapshotId":"old",
            "actions":[{"action":"click","x":1,"y":1}]})).unwrap();
        assert_eq!(result["errorCode"], "stale_snapshot_id");
        assert_eq!(result["status"], "not_executed");
        assert_eq!(result["completedActions"], 0);
        assert_eq!(result["snapshotPreserved"], true);
        assert_eq!(result["nextArguments"], json!({"operation":"act","snapshotId":"validation","imageId":"monitor-1"}));
        assert!(result.get("images").is_none(), "stale IDs must not churn screenshots");
        let snap = load_snapshot("validation", false).unwrap();
        assert_eq!(snap.id, "validation");
        assert_eq!(snap.taken, original_taken);
    }
    for (owner, invalidated, expired, background) in [("other-owner", false, false, false),
        ("validation", true, false, false), ("validation", false, true, false), ("validation", false, false, true)] {
        let mut snap = load_snapshot("validation", false).unwrap();
        snap.invalidated = invalidated.then(|| "changed by browser".into());
        snap.taken = if expired { original_taken - Duration::from_secs(181) } else { original_taken };
        snap.background = background;
        store_snapshot("validation", false, Some(snap));
        let result = run(owner.into(), json!({"operation":"act","actions":[{"action":"click","x":1,"y":1}]})).unwrap();
        assert_eq!(result["errorCode"], "observation_required");
        assert_eq!(result["inputAttempted"], false);
        assert_eq!(result["completedActions"], 0);
        assert!(result.get("snapshotId").is_none());
        assert!(result.get("nextArguments").is_none());
    }
    {
        let mut snap = load_snapshot("validation", false).unwrap();
        snap.invalidated = None; snap.taken = original_taken; snap.background = false;
        store_snapshot("validation", false, Some(snap));
    }
    // Reproduce the user's FIRST call: correct snapshotId but omitted operation. An invalid
    // wait prevents real input while proving it reaches the shared act validation path.
    let result = run("validation".into(), json!({"snapshotId":"validation",
        "imageId":"monitor-1","actions":[{"action":"click","x":1,"y":1},{"action":"wait","ms":15000}]})).unwrap();
    assert_eq!(result["operation"], "act");
    assert_eq!(result["status"], "not_executed");
    assert_eq!(result["completedActions"], 0);
    assert!(result["error"].as_str().unwrap().contains("actions[1].ms=15000"));
    let mut actions = vec![json!({"action":"wait","ms":0});16];
    actions[15] = json!({"action":"wait","ms":15000});
    let result = run("validation".into(), json!({"operation":"act","snapshotId":"validation",
        "imageId":"monitor-1","actions":actions})).unwrap();
    assert_eq!(result["completedActions"], 0);
    assert!(result["error"].as_str().unwrap().contains("actions[15].ms=15000"));
    actions.push(json!({"action":"wait","ms":0}));
    let result = run("validation".into(), json!({"operation":"act","snapshotId":"validation",
        "imageId":"monitor-1","actions":actions})).unwrap();
    assert_eq!(result["status"], "not_executed");
    assert_eq!(result["completedActions"], 0);
    assert!(result["error"].as_str().unwrap().contains("1至16"));
    // Pure waits use no input lease or native input API, do not consume the image, and
    // accept absent/old IDs even after cropping, expiry or browser invalidation.
    {
        let mut snap = load_snapshot("validation", false).unwrap();
        snap.invalidated = Some("changed by browser".into());
        snap.taken = original_taken - Duration::from_secs(181);
        store_snapshot("validation", false, Some(snap));
    }
    let _input_busy = lease_input_cancellable("wait-test", Duration::from_secs(2), None).unwrap();
    for snapshot_id in [Value::Null, json!("before-crop")] {
        let result = run("validation".into(), json!({"operation":"act","snapshotId":snapshot_id,
            "imageId":"before-crop","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
        assert_eq!(result["status"], "executed");
        assert_eq!(result["inputAttempted"], false);
        assert_eq!(result["completedActions"], 1);
        assert_eq!(load_snapshot("validation", false).unwrap().id, "validation");
    }
    // J9.1: Independent session ("other-owner") can run pure wait concurrently without colliding,
    // while explicitly referencing another owner's or mode's snapshotId is still rejected!
    let independent = run("other-owner".into(), json!({"operation":"act","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
    assert_eq!(independent["status"], "executed");
    let foreign = run("other-owner".into(), json!({"operation":"act","snapshotId":"validation","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
    assert_eq!(foreign["status"], "not_executed");
    {
        let mut snap = load_snapshot("validation", false).unwrap();
        snap.background = true;
        store_snapshot("validation", false, Some(snap));
    }
    let wrong_mode = run("validation".into(), json!({"operation":"act","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
    assert_eq!(wrong_mode["status"], "not_executed");
    assert!(load_snapshot("validation", false).is_some());
    store_snapshot("validation", false, None);
    let wait = run("validation".into(), json!({"operation":"act","feedback":"none","actions":[{"action":"wait","ms":0}]})).unwrap();
    assert_eq!(wait["status"], "executed");
    assert!(load_snapshot("validation", false).is_none());
    let invalid = run("validation".into(), json!({"operation":"act","actions":[{"action":"wait","ms":-1}]})).unwrap();
    assert_eq!(invalid["status"], "not_executed");
}

#[test]
fn jjj_settle_prevents_premature_exit_on_dxgi_no_update_and_preserves_trailing_delay() {
    use xcap::image::{Rgba, RgbaImage};
    assert_eq!(
        SETTLE_INTERVALS,
        [Duration::from_millis(60), Duration::from_millis(80), Duration::from_millis(100)]
    );
    let move_only: Vec<Action> = serde_json::from_value(json!([{"action":"move","x":1,"y":1}])).unwrap();
    assert_eq!(action_delay_for_batch(&move_only, 0, true), Duration::ZERO);
    let press_only: Vec<Action> = serde_json::from_value(json!([{"action":"press","key":"Enter"}])).unwrap();
    assert_eq!(action_delay_for_batch(&press_only, 0, true), Duration::from_millis(65));

    // Simulate jjj.zip failure mode:
    // Pre-action frame == frame_old; Sample 1 still sees frame_old; Sample 2 hits DXGI NoUpdate
    // (Arc::ptr_eq, fresh=false); Sample 3 catches the async chat switch (frame_switched); Sample 4 confirms it.
    let frame_old = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([240, 240, 240, 255])));
    let frame_switched = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([30, 60, 120, 255])));
    let mut seq = vec![
        CapturedFrame { image: Arc::clone(&frame_old), fresh: true, dirty_rects: None },
        CapturedFrame { image: Arc::clone(&frame_old), fresh: false, dirty_rects: None },
        CapturedFrame { image: Arc::clone(&frame_switched), fresh: true, dirty_rects: Some(vec![(0, 0, 128, 128)]) },
        CapturedFrame { image: Arc::clone(&frame_switched), fresh: false, dirty_rects: None },
    ].into_iter();
    let mut slept = Vec::new();
    let (final_img, report, _) = sample_settled_progressive_checked(
        || Ok(seq.next().unwrap()),
        None,
        &[],
        Some(&frame_old),
        &SETTLE_INTERVALS,
        SETTLE_MAX_SAMPLES,
        |d| { slept.push(d); Ok(()) },
    ).unwrap();
    assert_eq!(final_img.as_ref(), frame_switched.as_ref(), "must not prematurely exit on Sample 2 DXGI NoUpdate");
    assert_eq!(report["status"], "settled");
    assert_eq!(report["samples"], 4);
    assert_eq!(slept, SETTLE_INTERVALS);
}

#[test]
fn resize_rgba_fast_matches_imageops_triangle_exact() {
    let src = xcap::image::RgbaImage::from_fn(640, 360, |x, y| {
        xcap::image::Rgba([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255])
    });
    let expected = xcap::image::imageops::resize(&src, 320, 180, xcap::image::imageops::FilterType::Triangle);
    let fast = resize_rgba_fast(src, 320, 180);
    assert_eq!(fast.dimensions(), (320, 180));
    assert_eq!(fast, expected);
}

#[test]
fn wgc_crop_requires_window_id_and_drag_overlay_checks_exact_to_screen() {
    let err = run("validation".into(), json!({"operation":"screenshot","crop":true})).unwrap_err();
    assert!(err.contains("windowId"), "crop:true without windowId must fail clearly: {err}");

    use crate::taskbar_status::Rect;
    let bounds = Rect { left: 500, top: 400, right: 600, bottom: 500 };
    let shot = Shot {
        image_id: "window-42".into(),
        surface: Surface { id: 42, pid: Some(99), x: 0, y: 0, width: 1000, height: 800 },
        pixels: (1000, 800),
        source_pixels: (1000, 800),
        region: None,
        overlay: Some(bounds),
        desktop_capture: true,
        wgc_window: Some(42),
        host_monitor_id: Some(7),
    };
    let mut drag: Action = serde_json::from_value(json!({"action":"drag","x":100,"y":100,"toX":200,"toY":200})).unwrap();
    drag.exact_to_screen = Some((550, 450));
    assert!(check_overlay(&shot, &drag, Some(bounds)).is_err(), "exact_to_screen inside taskbar overlay must be blocked");
}

#[cfg(windows)]
#[test]
fn windows_shifted_punctuation_shortcuts_map_to_shift_plus_vk() {
    for (combo, expected_vk) in [
        ("?", 0xBF_u32),
        (":", 0xBA),
        ("@", 0x32),
        ("!", 0x31),
        ("_", 0xBD),
        ("(", 0x39),
        (")", 0x30),
        ("Ctrl+?", 0xBF),
        ("Ctrl+Shift+?", 0xBF),
    ] {
        let seq = keys(combo).expect(combo);
        assert!(seq.contains(&Key::Shift), "{combo} -> {seq:?}");
        assert_eq!(seq.iter().filter(|k| **k == Key::Shift).count(), 1, "no duplicate Shift for {combo}: {seq:?}");
        assert_eq!(seq.last(), Some(&Key::Other(expected_vk)), "{combo} -> {seq:?}");
        assert!(!seq.iter().any(|k| matches!(k, Key::Unicode(_))), "never Key::Unicode: {seq:?}");
    }
}

#[test]
fn dual_key_app_rules_match_pe_description_and_exe_stem() {
    let wecom = app_rules_for_keys(&["企业微信".into(), "WXWork".into(), "WXWork.exe".into()], "企业微信")
        .expect("wecom rules");
    assert_eq!(wecom["app"], "聊天类（微信/企业微信/QQ/钉钉/飞书）");
    let excel = app_rules_for_keys(&["Microsoft Excel".into(), "EXCEL".into(), "EXCEL.exe".into()], "工作簿1")
        .expect("excel rules");
    assert_eq!(excel["app"], "表格类（Excel/WPS 表格/腾讯文档/飞书表格）");
    let vscode = app_rules_for_keys(&["Visual Studio Code".into(), "Code".into(), "Code.exe".into()], "main.rs")
        .expect("vscode rules");
    assert_eq!(vscode["app"], "IDE / 代码编辑器（VSCode/Cursor/JetBrains IDEA）");
    let settings = app_rules_for_keys(&["设置".into(), "SystemSettings".into()], "系统")
        .expect("settings rules");
    assert_eq!(settings["app"], "系统设置（Windows 设置 / macOS 系统设置）");
    // Short ASCII tokens (`et`, `tim`, `code`) must respect word boundaries and not falsely match substrings.
    assert!(app_rules_for_keys(&["RuntimeMonitor".into(), "BarcodeApp".into()], "Internet").is_none());
    assert!(app_rules_for_keys(&["UnknownCustomApp".into(), "custom".into()], "面板").is_none());
}

#[test]
fn user_intervened_status_and_recent_physical_input_detection() {
    let (st, msg) = finalize_status_and_error(
        Some(format!("{USER_INTERVENED_PREFIX}{USER_INTERVENED_MSG}")),
        true,
    );
    assert_eq!(st, "user_intervened");
    assert_eq!(msg.as_deref(), Some(USER_INTERVENED_MSG));
    let (st2, _) = finalize_status_and_error(Some("plain error".into()), true);
    assert_eq!(st2, "needs_review");
    let (st3, _) = finalize_status_and_error(Some("plain error".into()), false);
    assert_eq!(st3, "not_executed");

    #[cfg(windows)]
    {
        let now = crate::threads::now_ms();
        crate::agent_glow::set_esc_at_for_test(0);
        crate::agent_glow::set_last_physical_user_ms_for_test(now);
        assert!(user_intervened_recently(1500));

        // Cold first-action-of-turn entry (`last_bot_control_ms == 0`) with fresh pre-turn
        // user input (e.g. clicking Send) MUST NOT falsely abort with `user_intervened`, and
        // MUST arm the active control lease while clearing stale pre-turn input!
        crate::agent_glow::set_last_bot_control_ms_for_test(0);
        assert!(
            begin_mutating_desktop_action().is_ok(),
            "first mutating call of a turn must never falsely abort from stale pre-turn input"
        );
        assert!(
            !user_intervened_recently(1500),
            "cold entry arming must clear stale pre-turn physical input baseline"
        );

        // Once the active control lease is armed, genuine physical input interrupts immediately!
        let now2 = crate::threads::now_ms();
        crate::agent_glow::set_last_physical_user_ms_for_test(now2);
        assert!(
            begin_mutating_desktop_action().is_err(),
            "physical user input under active control lease must immediately yield user_intervened"
        );

        // Background mode (`background: true` / `WinBgEngine`) MUST NEVER trigger `user_intervened`
        // even under active bot lease, physical user input, and Esc!
        crate::agent_glow::set_last_bot_control_ms_for_test(now2);
        crate::agent_glow::set_last_physical_user_ms_for_test(now2);
        crate::agent_glow::set_esc_at_for_test(now2);
        {
            let _bg_scope = background::enter(true).expect("background scope available on Windows");
            assert!(background::active());
            assert!(
                check_user_intervened().is_ok(),
                "WinBgEngine background:true must NEVER yield user_intervened on physical input/Esc"
            );
            assert!(
                begin_mutating_desktop_action().is_ok(),
                "WinBgEngine background:true entry must NEVER yield user_intervened"
            );
        }
        // Chrome coordination lease is ALSO never blocked by agent_glow Esc.
        assert!(
            lease_input_cancellable("chrome", Duration::ZERO, None).is_ok(),
            "chrome input lease must NEVER abort on agent_glow Esc"
        );

        // Clearing the lease (turn end) resets to cold so the next turn starts cleanly.
        crate::agent_glow::set_esc_at_for_test(0);
        crate::agent_glow::clear_bot_control_lease();
        assert!(begin_mutating_desktop_action().is_ok());

        crate::agent_glow::set_last_physical_user_ms_for_test(now2 - 5000);
        assert!(!user_intervened_recently(1500));
        crate::agent_glow::set_last_physical_user_ms_for_test(0);
        crate::agent_glow::clear_bot_control_lease();
        assert!(!user_intervened_recently(1500));
    }
}

#[test]
fn wait_until_and_semantic_actions_validation_and_normalization() {
    let mut raw = json!({"action":"waituntil","condition":"window_title","text":"微信","timeoutMs":8000});
    normalize_action(&mut raw);
    assert_eq!(raw["action"], "wait_until");
    let a: Action = serde_json::from_value(raw).unwrap();
    assert!(validate(&a, None).is_ok());

    for valid in [
        json!({"action":"wait_until","condition":"control_appear","text":"发送","timeoutMs":60000,"pollMs":250}),
        json!({"action":"wait_until","condition":"control_disappear","text":"加载中","timeoutMs":5000}),
        json!({"action":"wait_until","condition":"screen_change","timeoutMs":3000}),
    ] {
        let act: Action = serde_json::from_value(valid).unwrap();
        assert!(validate(&act, None).is_ok(), "{act:?}");
    }
    for bad in [
        json!({"action":"wait_until","condition":"window_title","timeoutMs":5000}),
        json!({"action":"wait_until","condition":"unknown","timeoutMs":5000}),
        json!({"action":"wait_until","condition":"screen_change","timeoutMs":60001}),
        json!({"action":"wait_until","condition":"screen_change","timeoutMs":100}),
        json!({"action":"click","x":1,"y":1,"mode":"invalid"}),
    ] {
        let act: Action = serde_json::from_value(bad.clone()).unwrap();
        assert!(validate(&act, None).is_err(), "must reject {bad}");
    }
    let shot = Shot {
        image_id: "m".into(),
        surface: Surface { id: 1, pid: None, x: 0, y: 0, width: 200, height: 200 },
        pixels: (200, 200),
        source_pixels: (200, 200),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(1),
    };
    for valid_sem in [
        json!({"action":"toggle","x":10,"y":10,"mode":"auto"}),
        json!({"action":"select","x":10,"y":10,"mode":"semantic"}),
        json!({"action":"click","x":10,"y":10,"mode":"physical"}),
    ] {
        let act: Action = serde_json::from_value(valid_sem).unwrap();
        assert!(validate(&act, Some(&shot)).is_ok());
    }
}

#[test]
fn elements_diff_tracks_added_removed_and_changed() {
    let prev = vec![
        ElementSummary { key: "btn:send".into(), label: "button \"发送\"".into(), state: "enabled".into() },
        ElementSummary { key: "chk:mute".into(), label: "checkbox \"静音\"".into(), state: "unchecked".into() },
        ElementSummary { key: "tab:old".into(), label: "tab \"旧页\"".into(), state: "selected".into() },
    ];
    assert!(compute_elements_diff(&[], &prev).is_none());
    assert!(compute_elements_diff(&prev, &prev).is_none());
    let curr = vec![
        ElementSummary { key: "btn:send".into(), label: "button \"发送\"".into(), state: "enabled".into() },
        ElementSummary { key: "chk:mute".into(), label: "checkbox \"静音\"".into(), state: "checked".into() },
        ElementSummary { key: "tab:new".into(), label: "tab \"新页\"".into(), state: "selected".into() },
    ];
    let diff = compute_elements_diff(&prev, &curr).expect("diff");
    assert!(diff.contains("~ checkbox \"静音\" (unchecked -> checked)"), "{diff}");
    assert!(diff.contains("+ tab \"新页\""), "{diff}");
    assert!(diff.contains("- tab \"旧页\""), "{diff}");
}

#[test]
fn client_body_control_count_and_directui_focus_denoising() {
    let mk = |id, x, y| ControlTarget {
        id,
        image_id: "m".into(),
        x,
        y,
        screen_x: x,
        screen_y: y,
        target_pid: None,
        rect: [x as u32, y as u32, 20, 20],
        semantic: None,
    };
    // 3 titlebar buttons (y=12) + 1 body button (y=200)
    let controls = vec![mk(1, 900, 12), mk(2, 940, 12), mk(3, 980, 12), mk(4, 200, 200)];
    let client_body_rect = [0, 44, 1000, 756];
    assert_eq!(count_controls_in_rect(&controls, client_body_rect), 1);

    #[cfg(windows)]
    {
        let top = uia::FocusedInfo {
            runtime_id: vec![],
            role: "窗口".into(),
            name: "企业微信".into(),
            value: None,
            editable: false,
            is_top_level_window: true,
        };
        let d_top = format_focus_delta(&top);
        assert_eq!(d_top["directUiTopLevel"], true);
        assert!(d_top.get("editable").is_none());

        let edit = uia::FocusedInfo {
            runtime_id: vec![],
            role: "edit".into(),
            name: "搜索".into(),
            value: Some("张三".into()),
            editable: true,
            is_top_level_window: false,
        };
        let d_edit = format_focus_delta(&edit);
        assert_eq!(d_edit["editable"], true);
        assert_eq!(d_edit["value"], "张三");
        assert!(d_edit.get("directUiTopLevel").is_none());
    }
}

#[test]
fn foreground_window_summary_returns_well_formed_json_if_available() {
    if let Some(summary) = foreground_window_summary() {
        assert!(summary["hwnd"].is_u64());
        assert!(summary["pid"].is_u64());
        assert!(summary["class"].is_string());
        assert!(summary["app"].is_string());
        assert!(summary["title"].is_string());
    }
}

#[cfg(windows)]
#[test]
#[ignore = "Moves the pointer across all monitors; use an idle test desktop"]
fn pointer_reaches_each_monitor() {
    use windows_sys::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    // The app runs Per-Monitor V2 (tao); a bare test process would see virtualized coordinates instead.
    assert!(!unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.is_null());
    let mut enigo = Enigo::new(&Settings::default()).unwrap();
    let before = enigo.location().unwrap();
    let checked = (|| -> Result<()> {
        for monitor in Monitor::all().map_err(err)? {
            let s = monitor_surface(&monitor)?;
            for (dx, dy) in [(0, 0), (s.width / 2, s.height / 2), (s.width - 1, s.height - 1)] {
                for input_event in [false, true] {
                    let expected = (s.x + dx as i32, s.y + dy as i32);
                    move_pointer(&mut enigo, expected.0, expected.1, input_event)?;
                    std::thread::sleep(Duration::from_millis(20)); // let a queued SendInput land first
                    let actual = enigo.location().map_err(err)?;
                    if !pointer_matches(expected, actual) {
                        return Err(format!("monitor {} input_event={input_event}: expected {expected:?}, actual {actual:?}", s.id));
                    }
                }
            }
        }
        Ok(())
    })();
    let restored = move_pointer(&mut enigo, before.0, before.1, false);
    checked.unwrap();
    restored.unwrap();
}

// Opt-in real desktop smoke test: captures and moves only the pointer; never clicks/types into user applications.
#[test]
#[ignore]
fn desktop_smoke() {
    #[cfg(windows)]
    {
        let before = foreground().unwrap();
        let expected = Window::all().unwrap().into_iter()
            .find(|w| w.is_focused().unwrap_or(false))
            .map(|w| (w.id().unwrap(), w.pid().unwrap()));
        let after = foreground().unwrap();
        // Shell surfaces may be focused but excluded by XCap's application-window filter.
        if expected.is_some() && before == after { assert_eq!(after, expected); }
    }
    // A departed target must yield an actionable desktop, not its old window image.
    let mut observation = json!({});
    let mut snapshot = None;
    observe("test", Some(u32::MAX), None, true, 1600, &mut snapshot, &mut observation);
    assert!(observation["windowId"].is_null());
    assert!(snapshot.is_some(), "{observation}");
    assert!(snapshot.unwrap().window.is_none());
    let mut focused_result = json!({});
    let mut focused_snapshot = None;
    observe("test", None, None, false, 1600, &mut focused_snapshot, &mut focused_result);
    assert!(focused_snapshot.is_some(), "{focused_result}");
    if let Some(id) = focused_result["windowId"].as_u64() {
        assert_eq!(focused_result["foreground"][0], id);
        let cropped = run("test".into(), json!({"operation":"screenshot","windowId":id,
            "maxEdge":0,"region":{"x":0,"y":0,"width":32,"height":32}})).unwrap();
        assert_eq!(cropped["images"][0]["width"], 32);
        assert_eq!(cropped["images"][0]["height"], 32);
        let _ = std::fs::remove_file(cropped["images"][0]["path"].as_str().unwrap());
    }
    let shot = run("test".into(), json!({"operation":"screenshot"})).unwrap();
    assert!(!shot["images"].as_array().unwrap().is_empty());
    let args = json!({"operation":"act","snapshotId":shot["snapshotId"],"imageId":shot["images"][0]["imageId"],"feedback":"desktop","actions":[{"action":"move","x":10,"y":10}]});
    let result = run("test".into(), args.clone()).unwrap();
    assert_eq!(result["status"], "executed");
    assert_eq!(result["images"].as_array().unwrap().iter().filter(|i| i["deltaOf"].is_null()).count(), shot["images"].as_array().unwrap().len());
    assert_eq!(result["images"][0]["imageId"], shot["images"][0]["imageId"]);
    #[cfg(windows)]
    {
        let cursor = &result["images"][0]["cursor"];
        assert!((cursor["x"].as_i64().expect("stationary system cursor") - 10).abs() <= 1);
        assert!((cursor["y"].as_i64().unwrap() - 10).abs() <= 1);
    }
    eprintln!("single-screen feedback timings: {}", result["timingsMs"]);
    let stale = run("test".into(), args).unwrap();
    assert_eq!(stale["status"], "not_executed");
    assert_eq!(stale["completedActions"], 0);
    assert!(stale.get("images").is_none());
    assert_eq!(stale["snapshotId"], result["snapshotId"]);
    assert_eq!(stale["snapshotPreserved"], true);
    // Simulate a stale foreground identity without actually changing the user's focus.
    {
        let mut s = load_snapshot("test", false).unwrap();
        s.foreground = Some((u32::MAX, u32::MAX));
        store_snapshot("test", false, Some(s));
    }
    let recovered = run("test".into(), json!({"operation":"act","snapshotId":result["snapshotId"],
        "imageId":result["images"][0]["imageId"],"feedback":"none",
        "actions":[{"action":"press","key":"Tab"}]})).unwrap();
    assert_eq!(recovered["status"], "not_executed");
    assert_eq!(recovered["completedActions"], 0);
    assert_ne!(recovered["snapshotId"], result["snapshotId"]);
    assert!(!recovered["images"].as_array().unwrap().is_empty());
    if let Ok(id) = std::env::var("NOVA_JIANLAI_TEST_WINDOW") {
        // Only target an explicitly supplied disposable test window; never type into an arbitrary desktop app.
        let id: u32 = id.parse().unwrap();
        let frame = run(
            "test".into(),
            json!({"operation":"screenshot","windowId":id}),
        )
        .unwrap();
        let input = run(
            "test".into(),
            json!({"operation":"act","snapshotId":frame["snapshotId"],
            "imageId":frame["images"][0]["imageId"],"actions":[{"action":"click","x":40,"y":40},
                {"action":"type","text":"jianlai"},{"action":"press","key":"Enter"}]}),
        )
        .unwrap();
        assert_eq!(input["status"], "executed", "{input}");
        assert_eq!(input["completedActions"], 3);
        assert!(input["images"].as_array().is_some());
        for result in [frame, input] {
            for img in result["images"].as_array().unwrap() {
                let _ = std::fs::remove_file(img["path"].as_str().unwrap());
            }
        }
    }
    for result in [observation, focused_result, shot, result, stale, recovered] {
        for img in result["images"].as_array().into_iter().flatten() {
            let _ = std::fs::remove_file(img["path"].as_str().unwrap());
        }
    }
}

#[test]
fn r3_win_bg_requires_foreground_and_zero_cursor_clipboard_invariants() {
    let res = format_requires_foreground_result(
        "control_lacks_semantic_pattern",
        "自绘画布无 UIA 语义模式",
        "请改用 background=false 前台模式",
        Some(4242),
        0,
        Some("snap-bg-1"),
    );
    assert_eq!(res["ok"], false);
    assert_eq!(res["status"], "requires_foreground");
    assert_eq!(res["requiresForeground"], true);
    assert_eq!(res["reason"], "control_lacks_semantic_pattern");
    assert_eq!(res["snapshotPreserved"], true);
    assert_eq!(res["snapshotId"], "snap-bg-1");
    assert_eq!(res["inputAttempted"], false);

    #[cfg(windows)]
    {
        // Even while foreground INPUT_LEASE is held by another caller, Windows `background: true`
        // never acquires INPUT_LEASE, never touches clipboard, and cleanly returns `requires_foreground`
        // when asked to run a non-semantic action (e.g. `press` or `drag`).
        let own_hwnd = xcap::Window::all()
            .ok()
            .and_then(|all| {
                let self_pid = std::process::id();
                all.into_iter().find(|w| {
                    w.pid().ok() != Some(self_pid)
                        && w.is_minimized().ok() == Some(false)
                        && w.width().ok().unwrap_or(0) > 100
                })
            })
            .and_then(|w| w.id().ok());
        if let Some(hwnd) = own_hwnd {
            if privilege::check_window_writable(hwnd).is_ok() {
                if let Some(info) = privilege::window_info_fast(hwnd) {
                    let shot = Shot {
                        image_id: format!("window-{hwnd}"),
                        surface: Surface {
                            id: hwnd,
                            pid: Some(info.pid),
                            x: info.rect.0,
                            y: info.rect.1,
                            width: info.rect.2,
                            height: info.rect.3,
                        },
                        pixels: (info.rect.2, info.rect.3),
                        source_pixels: (info.rect.2, info.rect.3),
                        region: None,
                        overlay: None,
                        desktop_capture: false,
                        wgc_window: Some(hwnd),
                        host_monitor_id: None,
                    };
                    store_snapshot(
                        "bg-zero-cursor",
                        true,
                        Some(Snapshot {
                            id: "bg-snap".into(),
                            owner: "bg-zero-cursor".into(),
                            taken: Instant::now(),
                            window: Some(hwnd),
                            max_edge: 1600,
                            foreground: None,
                            shots: vec![shot],
                            invalidated: None,
                            background: true,
                            delivered: vec![],
                            controls: vec![],
                            overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
                            primary_scroll: None,
                            raw_resize_cache: vec![],
                            last_elements_sig: None,
        last_disabled_buttons: None,
                            last_focused: None,
                        }),
                    );
                    let _fg_lease = lease_input_cancellable("user-foreground", Duration::from_secs(2), None).unwrap();
                    let (inj_before, _) = input_activity();
                    let clip_before = crate::clipboard::sequence();
                    let bg_res = run(
                        "bg-zero-cursor".into(),
                        json!({
                            "operation": "act",
                            "background": true,
                            "snapshotId": "bg-snap",
                            "feedback": "none",
                            "actions": [{"action": "press", "key": "Enter"}]
                        }),
                    )
                    .unwrap();
                    assert_eq!(bg_res["ok"], false);
                    assert_eq!(bg_res["status"], "requires_foreground");
                    assert_eq!(bg_res["requiresForeground"], true);
                    assert_eq!(bg_res["reason"], "control_lacks_semantic_pattern");
                    assert_eq!(bg_res["snapshotPreserved"], true);
                    assert_eq!(input_activity().0, inj_before, "background mode must NEVER inject physical input");
                    assert_eq!(crate::clipboard::sequence(), clip_before, "background mode must NEVER touch clipboard");
                    store_snapshot("bg-zero-cursor", true, None);
                }
            }
        }
    }
}

#[test]
fn r3_drag_to_alias_scroll_coalesce_live_target_and_screen_type_dismiss() {
    let shot = Shot {
        image_id: "monitor-1".into(),
        surface: Surface { id: 1, pid: None, x: 0, y: 0, width: 1920, height: 1080 },
        pixels: (1600, 900),
        source_pixels: (1920, 1080),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(1),
    };
    let snap = Snapshot {
        id: "s-drag".into(),
        owner: "o".into(),
        taken: Instant::now(),
        window: None,
        max_edge: 1600,
        foreground: None,
        shots: vec![shot.clone()],
        invalidated: None,
        background: false,
        delivered: vec![],
        controls: vec![
            ControlTarget {
                id: 2, image_id: "monitor-1".into(), x: 100, y: 120,
                screen_x: 120, screen_y: 144, target_pid: Some(111),
                rect: [80, 100, 40, 40], semantic: None,
            },
            ControlTarget {
                id: 5, image_id: "monitor-1".into(), x: 500, y: 300,
                screen_x: 600, screen_y: 360, target_pid: Some(222),
                rect: [480, 280, 40, 40], semantic: None,
            },
        ],
        overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
        primary_scroll: None,
        raw_resize_cache: vec![],
        last_elements_sig: None,
        last_disabled_buttons: None,
        #[cfg(windows)]
        last_focused: None,
    };

    // `drag` with `to: { id }` and `to: { x, y }` resolves both start and destination PIDs & screen coords!
    let raw: Vec<Action> = serde_json::from_value(json!([
        {"action": "drag", "id": 2, "to": {"id": 5}},
        {"action": "drag", "x": 50, "y": 60, "to": {"x": 300, "y": 400}},
        {"action": "click", "target": {"name": "保存", "role": "button"}}
    ])).unwrap();
    let resolved = resolve_actions(&raw, &snap, &shot, false).unwrap();
    assert_eq!(resolved[0].exact_screen, Some((120, 144)));
    assert_eq!(resolved[0].exact_to_screen, Some((600, 360)));
    assert_eq!(resolved[0].target_pid, Some(111));
    assert_eq!(resolved[0].to_target_pid, Some(222));
    assert_eq!((resolved[1].to_x, resolved[1].to_y), (Some(300), Some(400)));
    for r in &resolved {
        assert!(validate(r, Some(&shot)).is_ok(), "{r:?}");
    }

    // String `target` normalizes to `TargetSelector { name }` via `tolerate_slips`!
    let norm = tolerate_slips(&json!({
        "operation": "act",
        "actions": [{"action": "click", "target": "另存为"}, {"action": "drag", "id": "2", "to_id": "5"}]
    }));
    assert_eq!(norm["actions"][0]["target"], json!({"name": "另存为"}));
    assert_eq!(norm["actions"][1]["toId"], json!(5));

    // Scroll chunk coalescing & bilingual role matching & semantic_verified_delay!
    assert_eq!(coalesce_scroll_chunks(0), Vec::<i32>::new());
    assert_eq!(coalesce_scroll_chunks(14), vec![4, 4, 3, 3]);
    assert_eq!(coalesce_scroll_chunks(-9), vec![-3, -3, -3]);
    assert!(role_matches_selector("按钮", "button"));
    assert!(role_matches_selector("输入框", "edit"));
    assert!(role_matches_selector("复选框", "checkbox"));
    assert!(!role_matches_selector("按钮", "edit"));
    assert_eq!(semantic_verified_delay(Duration::from_millis(150), false), Duration::from_millis(15));
    assert_eq!(semantic_verified_delay(Duration::from_millis(130), true), Duration::from_millis(25));

    // `coordinateSpace: "screen"` allows `type(x, y, text)` and `dismiss(x, y)` while keeping bare `type`/`press` gated!
    let req: Request = serde_json::from_value(json!({"operation": "act", "coordinateSpace": "screen", "feedback": "auto"})).unwrap();
    let ok_screen: Vec<Action> = serde_json::from_value(json!([
        {"action": "type", "x": -400, "y": 220, "text": "D:\\report.pdf", "submit": true},
        {"action": "dismiss", "x": 800, "y": 100},
        {"action": "drag", "x": 100, "y": 100, "to": {"x": 900, "y": 500}}
    ])).unwrap();
    assert!(screen_precheck(&req, &ok_screen).is_ok());
}

#[test]
fn r3_chrome_coop_reverse_handoff_and_exports() {
    let handoff = build_reverse_browser_handoff(
        Some(9001),
        true,
        false,
        1002,
        4321,
        true,
        true,
        false,
        "Google Chrome",
        "GitHub - Upload",
    )
    .expect("dialog closing back to Chrome must emit reverse handoff");
    assert_eq!(handoff["target"], "browser");
    assert_eq!(handoff["reason"], "dialog_closed_to_browser");
    assert_eq!(handoff["windowId"], 1002);
    assert_eq!(handoff["nextTool"], "browser_view");

    // Same window, non-browser, disconnected extension, or restricted `chrome://extensions` page must NOT emit reverse handoff!
    assert!(build_reverse_browser_handoff(Some(1002), true, false, 1002, 4321, true, true, false, "Chrome", "Tab").is_none());
    assert!(build_reverse_browser_handoff(Some(9001), true, false, 2005, 5555, false, true, false, "Explorer", "Docs").is_none());
    assert!(build_reverse_browser_handoff(Some(9001), true, false, 1002, 4321, true, false, false, "Google Chrome", "GitHub").is_none());
    assert!(build_reverse_browser_handoff(Some(9001), true, false, 1002, 4321, true, true, true, "Google Chrome", "扩展程序 - Google Chrome").is_none());

    // Mid-session extension reconnect hint (`browserHandoffHint`): emits ONLY for main Chromium
    // browser windows when live `ext_ws::is_browser_window_controllable` reports `Some(true)`!
    let hint = build_browser_handoff_hint(true, Some(true), "Google Chrome")
        .expect("controllable Chrome window must emit browserHandoffHint");
    assert!(hint.contains("Google Chrome") && hint.contains("browser_view") && hint.contains("browser_act"), "hint={hint}");
    let fallback_name_hint = build_browser_handoff_hint(true, Some(true), "  ")
        .expect("blank app label falls back gracefully");
    assert!(fallback_name_hint.contains("浏览器") && fallback_name_hint.contains("browser_view"));
    assert!(build_browser_handoff_hint(false, Some(true), "Google Chrome").is_none(), "non-browser or #32770 file dialog must not emit hint");
    assert!(build_browser_handoff_hint(true, Some(false), "Google Chrome").is_none(), "disconnected or restricted chrome:// page must not emit hint");
    assert!(build_browser_handoff_hint(true, None, "Google Chrome").is_none(), "unknown active-tab metadata must not emit hint");

    // Non-existent PID smoke check for Co-Op exports (must complete quickly & never panic).
    assert!(scan_browser_native_overlays(Some(u32::MAX)).is_empty());
    assert!(browser_render_widget_screen_rect(Some(u32::MAX), None).is_none());

    // Phantom empty `Chrome_WidgetWin_1` (`title: ""`, `controls: []`) MUST be filtered out,
    // while titled bubbles, bubbles with interactive controls, `#32770` file dialogs, and
    // `Credential Dialog Xaml Host` security dialogs are preserved!
    let filtered = filter_browser_native_overlays(vec![
        json!({
            "windowId": 100, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "title": "", "kind": "browser_bubble", "screenRect": [10, 10, 692, 342], "controls": []
        }),
        json!({
            "windowId": 101, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "title": "   ", "kind": "browser_bubble", "screenRect": [10, 10, 200, 100], "controls": []
        }),
        json!({
            "windowId": 102, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "title": "保存密码？", "kind": "browser_bubble", "screenRect": [500, 120, 320, 180], "controls": []
        }),
        json!({
            "windowId": 103, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "title": "", "kind": "browser_bubble", "screenRect": [500, 120, 320, 180],
            "controls": [{"name": "Allow", "role": "button", "screen": [560, 260]}]
        }),
        json!({
            "windowId": 104, "pid": 4000, "class": "#32770",
            "title": "", "kind": "file_or_print_dialog", "screenRect": [400, 200, 720, 500], "controls": []
        }),
        json!({
            "windowId": 105, "pid": 5100, "class": "Credential Dialog Xaml Host",
            "title": "", "kind": "security_dialog", "screenRect": [400, 200, 480, 320], "controls": []
        }),
    ]);
    let kept_ids: Vec<u64> = filtered.iter().filter_map(|v| v["windowId"].as_u64()).collect();
    assert_eq!(kept_ids, vec![102, 103, 104, 105]);
}

#[cfg(windows)]
#[test]
fn r3_elements_remints_synchronized_snapshot_on_existing_state_with_window_and_filter() {
    // Simulate recipe replay / post-handoff sequence:
    // Session already holds a non-invalidated Snapshot on old window 1000 with 3 controls (`[1]="取消"`, `[2]="打开"`, `[3]="帮助"`).
    // Calling `jianlai_view(screenshot=false, windowId=2001, filter="保存")` must re-mint a fresh Snapshot
    // for window 2001 whose `controls[0]` (`id=1`) is 1:1 synchronized with filtered `items[0]` (`"保存"`),
    // never keeping stale `old_snap.controls[0]` (`"取消"`).
    let old_shot = Shot {
        image_id: "window-1000".into(),
        surface: Surface { id: 1000, pid: Some(3333), x: 0, y: 0, width: 400, height: 300 },
        pixels: (400, 300),
        source_pixels: (400, 300),
        region: None,
        overlay: None,
        desktop_capture: false,
        wgc_window: Some(1000),
        host_monitor_id: None,
    };
    let old_snap = Snapshot {
        id: "old-snap-1000".into(),
        owner: "handoff-owner".into(),
        taken: Instant::now(),
        window: None,
        max_edge: 1600,
        foreground: Some((1000, 3333)),
        shots: vec![old_shot],
        invalidated: None,
        background: false,
        delivered: vec![],
        controls: vec![
            ControlTarget {
                id: 1,
                image_id: "window-1000".into(),
                x: 40,
                y: 40,
                screen_x: 40,
                screen_y: 40,
                target_pid: Some(3333),
                rect: [20, 30, 40, 20],
                semantic: Some(SemanticMeta {
                    hwnd: 1000,
                    runtime_id: vec![42, 1],
                    role: "按钮".into(),
                    name: "取消".into(),
                    automation_id: "btnCancel".into(),
                    patterns: uia::PAT_INVOKE,
                    in_overlay: false,
                    disabled: false,
                    checked: None,
                    sort: None,
                    is_plain_button: true,
                }),
            },
        ],
        overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
        primary_scroll: None,
        raw_resize_cache: vec![],
        last_elements_sig: None,
        last_disabled_buttons: None,
        #[cfg(windows)]
        last_focused: None,
    };

    let request: Request = serde_json::from_value(json!({
        "operation": "elements",
        "windowId": 2001,
        "filter": "保存",
    }))
    .unwrap();
    let filtered_report = uia::Report {
        items: vec![uia::Item {
            kind: windows::Win32::UI::Accessibility::UIA_ButtonControlTypeId,
            role: "按钮".into(),
            name: "保存".into(),
            automation_id: "1".into(),
            rect: (620, 440, 80, 30),
            depth: 2,
            disabled: false,
            editable: false,
            checked: None,
            value: None,
            scroll: None,
            sort: None,
            in_overlay: false,
            owner_hwnd: 2001,
            owner_pid: 7788,
            runtime_id: vec![42, 99],
            patterns: uia::PAT_INVOKE,
            is_plain_button: true,
        }],
        overlay: None,
        scroll: None,
        focused: None,
        truncated: false,
        truncated_by: None,
        visited: 12,
        elapsed_ms: 4,
    };

    let mut state = Some(old_snap.clone());
    let mut val = controls_from_report_with_occluders(2001, None, &request, &filtered_report, &[]).unwrap();
    let (minted, lines, diff) = mint_uia_snapshot_with_geom(
        "handoff-owner",
        2001,
        7788,
        (500, 300, 320, 240),
        Some(1),
        false,
        &filtered_report,
        Some(&old_snap),
        &[],
    );
    apply_minted_elements_to_value(&mut val, false, minted, lines, diff, &mut state);

    let new_snap = state.as_ref().expect("minted snapshot stored");
    assert_ne!(new_snap.id, "old-snap-1000");
    assert_eq!(val["snapshotId"], json!(new_snap.id));
    assert_eq!(val["imageId"], json!("window-2001"));
    assert_eq!(val["elementCount"], json!(1));
    assert!(val["elements"].as_str().unwrap().contains("[1] 按钮 \"保存\""));
    assert_eq!(val["items"].as_array().unwrap().len(), 1);
    assert_eq!(val["items"][0]["id"], json!(1));
    assert_eq!(new_snap.controls.len(), 1);
    assert_eq!(new_snap.controls[0].id, 1);
    assert_eq!(new_snap.controls[0].screen_x, 660);
    assert_eq!(new_snap.controls[0].screen_y, 455);
    assert_eq!(new_snap.controls[0].semantic.as_ref().unwrap().name, "保存");

    // Subsequent `jianlai_act(id=1)` resolves strictly to `"保存"` at `(660, 455)` on PID 7788!
    let act_batch: Vec<Action> = serde_json::from_value(json!([{"action": "click", "id": 1}])).unwrap();
    let resolved = resolve_actions(&act_batch, new_snap, &new_snap.shots[0], false).unwrap();
    assert_eq!(resolved[0].exact_screen, Some((660, 455)));
    assert_eq!(resolved[0].target_pid, Some(7788));

    // End-to-end live check through `elements()` when a writable visible window is available:
    let live_win = xcap::Window::all().ok().and_then(|all| {
        all.into_iter()
            .filter(|w| w.width().unwrap_or(0) > 120 && w.height().unwrap_or(0) > 120)
            .filter_map(|w| resolve_visible_uia_root(w.id().ok()?, false))
            .find(|&wid| privilege::check_window_writable(wid).is_ok())
    });
    if let Some(wid) = live_win {
        store_snapshot("handoff-owner", false, Some(old_snap));
        let live_res = run(
            "handoff-owner".into(),
            json!({"operation": "elements", "windowId": wid, "maxItems": 4}),
        )
        .unwrap();
        let stored = load_snapshot("handoff-owner", false).expect("updated live snapshot");
        assert_ne!(stored.id, "old-snap-1000", "elements() must re-mint even when prior snapshot was valid");
        assert_eq!(live_res["snapshotId"], json!(stored.id));
        assert_eq!(live_res["imageId"], json!(format!("window-{wid}")));
        let items = live_res["items"].as_array().unwrap();
        assert_eq!(items.len(), stored.controls.len());
        for (item, ctrl) in items.iter().zip(stored.controls.iter()) {
            assert_eq!(item["id"].as_u64(), Some(ctrl.id as u64));
        }
        store_snapshot("handoff-owner", false, None);
    }
}

#[test]
fn session_733072b5_settle_ignores_glow_dirty_rects_and_self_taskbar_pill_and_validates_window_scope() {
    use crate::taskbar_status::Rect;

    // 1. Reproduce session `733072b5` `2880x1800` settle stall (`changedTiles: 42, status: "timed_out"`):
    //    - Pre-action baseline differs from post-click Sample 1 (real UI updated);
    //    - Sample 2 has 42 hardware `dirty_rects` tiles from `WDA_EXCLUDEFROMCAPTURE` `agent-glow` edges
    //      PLUS live pixel animation inside `Nova.TaskbarStatus` (`[12, 1726, 465, 1780]`, `"剑来 · 截取画面 2:15"`).
    //    Settle MUST verify actual non-self pixels via `changed_tiles_excluding` and settle on Sample 2 in 55ms!
    let surface = Surface {
        id: 65537,
        pid: None,
        x: 0,
        y: 0,
        width: 2880,
        height: 1800,
    };
    let self_masks = vec![
        Rect { left: 12, top: 1726, right: 465, bottom: 1780 }, // `Nova.TaskbarStatus` pill
        Rect { left: 172, top: 1716, right: 2733, bottom: 1731 }, // Nova window edge behind Chrome
    ];
    let mut pre = xcap::image::RgbaImage::from_pixel(2880, 1800, xcap::image::Rgba([250, 250, 250, 255]));
    for y in 200..260 {
        for x in 400..520 {
            pre.put_pixel(x, y, xcap::image::Rgba([30, 90, 220, 255]));
        }
    }
    let pre_arc = Arc::new(pre);

    // Post-action Sample 1: target UI genuinely changed at (400..520, 200..260), taskbar pill shows "2:14".
    let mut s1 = xcap::image::RgbaImage::from_pixel(2880, 1800, xcap::image::Rgba([250, 250, 250, 255]));
    for y in 1728..1776 {
        for x in 20..440 {
            s1.put_pixel(x, y, xcap::image::Rgba([16, 16, 18, 255]));
        }
    }
    // Post-action Sample 2: target UI is 100% settled, while taskbar pill repaints to bright white text
    // AND DWM reports 42+ hardware dirty-rect tiles from `WDA_EXCLUDEFROMCAPTURE` `agent-glow` border!
    let mut s2 = s1.clone();
    for y in 1732..1772 {
        for x in 24..430 {
            s2.put_pixel(x, y, xcap::image::Rgba([245, 245, 247, 255]));
        }
    }
    let mut seq = vec![
        CapturedFrame {
            image: Arc::new(s1),
            fresh: true,
            dirty_rects: Some(vec![(400, 200, 520, 260)]),
        },
        CapturedFrame {
            image: Arc::new(s2),
            fresh: true,
            dirty_rects: Some(vec![
                (0, 0, 2880, 16),       // 90 tiles of `WDA_EXCLUDEFROMCAPTURE` top glow border
                (12, 1726, 465, 1780),  // 42 tiles of `Nova.TaskbarStatus` timer tick
            ]),
        },
    ]
    .into_iter();
    let mut slept = Vec::new();
    let (_, report, _) = sample_settled_progressive_checked(
        || Ok(seq.next().unwrap()),
        Some(&surface),
        &self_masks,
        Some(&pre_arc),
        &SETTLE_INTERVALS,
        SETTLE_MAX_SAMPLES,
        |d| {
            slept.push(d);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report["status"], "settled", "must not time out on glow dirty rects or self taskbar pill");
    assert_eq!(report["samples"], 2);
    assert_eq!(report["changedTiles"], 0);
    assert_eq!(slept, vec![Duration::from_millis(55)]);

    // 2. Verify `is_pure_window_scoped_batch` & `windowId=0` fast rejection (`L21`, `L25`).
    let pure_kb: Vec<Action> = serde_json::from_value(json!([
        {"action": "press", "key": "Ctrl+T"},
        {"action": "wait", "ms": 400},
        {"action": "type", "text": "chrome://extensions", "submit": true},
        {"action": "click", "target": {"name": "详情", "role": "button"}}
    ]))
    .unwrap();
    assert!(is_pure_window_scoped_batch(&pure_kb));

    let coord_batch: Vec<Action> = serde_json::from_value(json!([
        {"action": "click", "x": 403, "y": 414}
    ]))
    .unwrap();
    assert!(!is_pure_window_scoped_batch(&coord_batch));

    let zero_err = run("validation".into(), json!({"operation": "activate", "windowId": 0})).unwrap_err();
    assert!(zero_err.contains("windowId=0"), "windowId=0 must return clear invalid ID error: {zero_err}");
}

#[test]
fn session_733072b5_windows_query_disambiguates_app_name_and_act_preserves_bound_snapshot_id() {
    // 1. Reproduce session `733072b5` L23 (`windows(query="Chrome", observe=true)`):
    //    `Google Chrome` (`134876`) + `Notepad` (`263012`, editing `"Chrome × 剑来...txt"`) both match `query="chrome"`,
    //    but ONLY `134876` matches by application name (`w["app"]`). `resolve_windows_query_target` must pick `134876`!
    let w_chrome = json!({
        "windowId": 134876,
        "app": "Google Chrome",
        "title": "新标签页 - Google Chrome",
        "minimized": false,
        "width": 1800,
        "height": 1200,
    });
    let w_notepad_cn = json!({
        "windowId": 263012,
        "app": "记事本",
        "title": "Chrome × 剑来：全链路诊断与根因修复执行报告.txt - 记事本",
        "minimized": false,
        "width": 1200,
        "height": 900,
    });
    let w_notepad_path = json!({
        "windowId": 263013,
        "app": r"C:\Users\chrome-dev\Apps\Notepad.exe",
        "title": "Chrome × 剑来.txt - Notepad",
        "minimized": false,
        "width": 1200,
        "height": 900,
    });
    let usable_mixed = vec![&w_chrome, &w_notepad_cn, &w_notepad_path];
    assert_eq!(
        resolve_windows_query_target(&usable_mixed, "chrome"),
        Some(134876),
        "unique app-name match must disambiguate title collisions"
    );

    // Two real `Google Chrome` windows remain ambiguous (`None`) so caller chooses `windowId`.
    let w_chrome_2 = json!({
        "windowId": 199000,
        "app": "Google Chrome",
        "title": "扩展程序 - Google Chrome",
        "minimized": false,
        "width": 1800,
        "height": 1200,
    });
    let usable_two_chromes = vec![&w_chrome, &w_chrome_2];
    assert_eq!(resolve_windows_query_target(&usable_two_chromes, "chrome"), None);

    // Two windows matching only by document title (neither app matches `"report"`) also remain `None`.
    assert_eq!(resolve_windows_query_target(&usable_mixed, "剑来"), None);

    // 2. Reproduce session `733072b5` L25..L51 (`basedOnSnapshotId: null` when `snapshotId` is omitted):
    let owner = "based-on-7330-owner";
    let shot = Shot {
        overlay: None,
        desktop_capture: false,
        image_id: "monitor-1".into(),
        surface: Surface { id: 1, pid: None, x: 0, y: 0, width: 100, height: 100 },
        pixels: (100, 100),
        source_pixels: (100, 100),
        region: None,
        wgc_window: None,
        host_monitor_id: Some(1),
    };
    store_snapshot(
        owner,
        false,
        Some(Snapshot {
            id: "snap-auto-7330".into(),
            owner: owner.into(),
            taken: Instant::now(),
            window: None,
            max_edge: 1600,
            foreground: None,
            shots: vec![shot],
            invalidated: None,
            background: false,
            delivered: vec![],
            controls: vec![],
            overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
            primary_scroll: None,
            raw_resize_cache: vec![],
            last_elements_sig: None,
        last_disabled_buttons: None,
            #[cfg(windows)]
            last_focused: None,
        }),
    );

    // 2a. Pure `wait` batch with omitted `snapshotId` records `"snap-auto-7330"` in `basedOnSnapshotId`.
    let wait_res = run(
        owner.into(),
        json!({"operation": "act", "feedback": "none", "actions": [{"action": "wait", "ms": 0}]}),
    )
    .unwrap();
    assert_eq!(wait_res["status"], "executed");
    assert_eq!(wait_res["basedOnSnapshotId"], json!("snap-auto-7330"));

    // 2b. Omitted `snapshotId` auto-bound via `bind_input_snapshot` (verified without real OS input via invalid wait)
    //     also preserves `"snap-auto-7330"` in `basedOnSnapshotId` instead of overwriting with `null`!
    let val_res = run(
        owner.into(),
        json!({"operation": "act", "actions": [{"action": "click", "x": 10, "y": 10}, {"action": "wait", "ms": 15000}]}),
    )
    .unwrap();
    assert_eq!(val_res["status"], "not_executed");
    assert_eq!(val_res["basedOnSnapshotId"], json!("snap-auto-7330"));

    // 2c. When no snapshot exists at all (`observation_required`), `basedOnSnapshotId` remains `null`.
    store_snapshot(owner, false, None);
    let missing_res = run(
        owner.into(),
        json!({"operation": "act", "actions": [{"action": "click", "x": 10, "y": 10}]}),
    )
    .unwrap();
    assert_eq!(missing_res["errorCode"], "observation_required");
    assert!(missing_res["basedOnSnapshotId"].is_null());
}

#[test]
fn session_4d8f1869_per_browser_app_rules_reverse_handoff_submit_notice_and_ctrl_t_settle() {
    // 1. Browser `appRules` ("仅用 chrome 工具") MUST be gated per-executable (`is_browser_exe_connected`)
    //    and suppressed on restricted internal pages (`chrome://extensions`, etc.) and non-browser title matches!
    {
        let _chrome_only = crate::browser::ext_ws::install_test_connected_uas(&[
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36",
        ]);
        let chrome_keys = vec![
            "Google Chrome".to_string(),
            "chrome".to_string(),
            "chrome.exe".to_string(),
        ];
        let chrome_rules = app_rules_for_window(&chrome_keys, "chrome", "GitHub - Google Chrome")
            .expect("connected Chrome normal web page should emit browser Co-Op appRules");
        assert!(chrome_rules["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap_or_default().contains("优先用 browser_* 工具")));

        // Restricted Chrome WebUI (`chrome://extensions`) MUST NOT tell model to use `chrome` tools!
        assert!(app_rules_for_window(&chrome_keys, "chrome", "扩展程序 - Google Chrome").is_none());

        // Unconnected Microsoft Edge (`msedge.exe`), Brave (`brave.exe`), and Firefox (`firefox.exe`)
        // MUST NOT emit `"仅用 chrome 工具"` even while `chrome.exe` is connected!
        let edge_keys = vec![
            "Microsoft Edge".to_string(),
            "msedge".to_string(),
            "msedge.exe".to_string(),
        ];
        assert!(
            app_rules_for_window(&edge_keys, "msedge", "New Issue · GitHub - Microsoft Edge").is_none(),
            "unconnected msedge.exe must NOT emit Chrome extension appRules"
        );
        assert!(app_rules("msedge.exe", "New Issue · GitHub - Microsoft Edge").is_none());
        assert!(app_rules("brave.exe", "Example - Brave").is_none());
        assert!(app_rules("firefox.exe", "Example — Mozilla Firefox").is_none());

        // Non-browser app (e.g. Notepad) editing a document whose title mentions Chrome/浏览器 must NOT match browser rules!
        let notepad_keys = vec!["记事本".to_string(), "notepad".to_string(), "notepad.exe".to_string()];
        assert!(app_rules_for_window(&notepad_keys, "notepad", "Chrome × 剑来浏览器测试.txt").is_none());

        // Reverse handoff (`dialog_closed_to_browser`) also queries `ext_ws::is_browser_exe_connected(&exe_stem)`:
        assert!(build_reverse_browser_handoff(
            Some(9001),
            true,
            false,
            2002,
            7777,
            true,
            crate::browser::ext_ws::is_browser_exe_connected("msedge"),
            false,
            "Microsoft Edge",
            "New Issue · GitHub - Microsoft Edge",
        )
        .is_none());
        assert!(build_reverse_browser_handoff(
            Some(9001),
            true,
            false,
            1002,
            4321,
            true,
            crate::browser::ext_ws::is_browser_exe_connected("chrome"),
            false,
            "Google Chrome",
            "New Issue · GitHub - Google Chrome",
        )
        .is_some());
    }

    // If the Nova extension IS loaded in Edge (`Edg/`), Edge normal pages emit `appRules` while unconnected Chrome does not!
    {
        let _edge_only = crate::browser::ext_ws::install_test_connected_uas(&[
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        ]);
        let edge_keys = vec!["Microsoft Edge".to_string(), "msedge".to_string(), "msedge.exe".to_string()];
        assert!(app_rules_for_window(&edge_keys, "msedge", "New Issue · GitHub - Microsoft Edge").is_some());
        assert!(app_rules("chrome.exe", "GitHub - Google Chrome").is_none());
    }

    // 2. Session `4d8f1869` L15: `[press("Ctrl+T"), press("Ctrl+L"), type(74-char-url, submit=true)]`
    //    MUST surface `+Enter` in `executedNotice` so the model never sends a duplicate `press("Enter")`!
    let url_74 = "https://github.com/acme-org/nova-automation-sandbox/issues/new?template=bug";
    assert_eq!(url_74.chars().count(), 75);
    let url_74 = &url_74[..74];
    assert_eq!(url_74.chars().count(), 74);
    let nav_batch: Vec<Action> = serde_json::from_value(json!([
        {"action": "press", "key": "Ctrl+T"},
        {"action": "press", "key": "Ctrl+L"},
        {"action": "type", "text": url_74, "submit": true}
    ]))
    .unwrap();
    assert_eq!(
        executed_notice(&nav_batch, 3, None).as_deref(),
        Some("本批已执行：press(Ctrl+T)、press(Ctrl+L)、type(74字符+Enter)。")
    );

    let clear_and_submit: Vec<Action> = serde_json::from_value(json!([
        {"action": "type", "text": "hello", "clear": true},
        {"action": "type", "text": "world", "clear": true, "submit": true}
    ]))
    .unwrap();
    assert_eq!(
        executed_notice(&clear_and_submit, 2, None).as_deref(),
        Some("本批已执行：clear+type(5字符)、clear+type(5字符+Enter)。")
    );

    // 3. `press("Ctrl+T")` / `press("Ctrl+N")` followed by `press("Ctrl+L")` or `type` gets a 65ms reaction budget
    //    and a guaranteed 110ms minimum settle floor so NTP creation never races address-bar focus!
    assert_eq!(action_delay(&nav_batch, 0), Duration::from_millis(65));
    assert_eq!(min_step_settle_floor(&nav_batch, 0), Duration::from_millis(110));
    assert_eq!(action_delay(&nav_batch, 1), Duration::from_millis(25));
    assert_eq!(min_step_settle_floor(&nav_batch, 1), Duration::ZERO);

    let ctrl_n_batch: Vec<Action> = serde_json::from_value(json!([
        {"action": "press", "key": "Ctrl+N"},
        {"action": "type", "text": "https://example.com", "submit": true}
    ]))
    .unwrap();
    assert_eq!(action_delay(&ctrl_n_batch, 0), Duration::from_millis(65));
    assert_eq!(min_step_settle_floor(&ctrl_n_batch, 0), Duration::from_millis(110));

    // Explicit `wait` right after `Ctrl+T` is still never paid twice (`0ms`).
    let ctrl_t_explicit_wait: Vec<Action> = serde_json::from_value(json!([
        {"action": "press", "key": "Ctrl+T"},
        {"action": "wait", "ms": 300}
    ]))
    .unwrap();
    assert_eq!(action_delay(&ctrl_t_explicit_wait, 0), Duration::ZERO);
    assert_eq!(min_step_settle_floor(&ctrl_t_explicit_wait, 0), Duration::ZERO);
}

#[test]
fn wechat4_sw_hide_activate_visibility_post_act_ocr_and_chat_rules() {
    // 1. `SW_HIDE` / tray-hidden restore commands & strict visibility check in `activate`:
    assert_eq!(window_restore_commands(false, false), &[] as &[i32]);
    assert_eq!(window_restore_commands(true, false), &[9]); // SW_RESTORE
    assert_eq!(window_restore_commands(false, true), &[5, 1]); // SW_SHOW + SW_SHOWNORMAL
    assert_eq!(window_restore_commands(true, true), &[5, 9]); // SW_SHOW + SW_RESTORE

    // Even if `SetForegroundWindow` briefly matches `fg_hwnd == target_hwnd` (session `lyra-18ee489791f9b76c-1eb4` L46),
    // `activate` MUST NEVER report satisfied while `IsWindowVisible == 0`!
    assert!(!is_activate_satisfied(false, true));
    assert!(!is_activate_satisfied(false, false));
    assert!(!is_activate_satisfied(true, false));
    assert!(is_activate_satisfied(true, true));
    assert!(activate_failure_message(false).contains("系统托盘"));
    assert!(activate_failure_message(false).contains("Ctrl+Alt+W"));
    assert!(activate_failure_message(true).contains("系统未允许激活"));

    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, IsIconic, IsWindowVisible, ShowWindow, SW_HIDE,
            SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WS_POPUP,
        };
        assert_eq!(window_restore_commands(false, true), &[SW_SHOW, SW_SHOWNORMAL]);
        assert_eq!(window_restore_commands(true, false), &[SW_RESTORE]);
        let cls: Vec<u16> = "Static\0".encode_utf16().collect();
        let title: Vec<u16> = "nova_sw_hide_test\0".encode_utf16().collect();
        let dummy = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            -32000,
            -32000,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        assert!(!dummy.is_null());
        ShowWindow(dummy, SW_HIDE);
        let dummy_u32 = dummy as usize as u32;
        let was_iconic = IsIconic(dummy) != 0;
        let was_hidden = IsWindowVisible(dummy) == 0;
        assert!(!was_iconic && was_hidden);
        assert!(!is_activate_satisfied(!was_hidden, true));
        assert!(!is_hwnd_visible_uncloaked(dummy_u32));
        assert_eq!(uia_target_hwnd(Some(dummy_u32), None), None);
        DestroyWindow(dummy);
    }

    // 2. Post-`act` OCR is bounded (`<=160ms`), strictly requires `visible == true`, and is scoped
    //    to non-browser self-drawn windows (`body_uia < 3`).
    assert!(POST_ACT_OCR_TIMEOUT <= Duration::from_millis(160));
    // Frameless popups (`Qt51514QWindowPopupDropShadowSaveBits`, `#32768`) keep top 44px (`"搜索表情"`),
    // while normal caption windows exclude the 44px caption/titlebar buttons.
    assert_eq!(
        ocr_titlebar_inset_px("Qt51514QWindowPopupDropShadowSaveBits", 420, 1080, 1080),
        0
    );
    assert_eq!(ocr_titlebar_inset_px("#32768", 320, 1080, 1080), 0);
    assert_eq!(ocr_titlebar_inset_px("Qt51514QWindowIcon", 800, 1080, 1080), 44);
    #[cfg(windows)]
    {
        assert!(should_run_client_body_ocr(true, true, false, true, false, "Weixin", "微信", 1));
        assert!(should_run_client_body_ocr(true, true, false, true, false, "WXWork", "企业微信", 0));
        assert!(should_run_client_body_ocr(true, true, false, true, false, "WeChat", "WeChat", 2));
        // `SW_HIDE` / cloaked invisible windows (`visible == false`) NEVER trigger ghost OCR:
        assert!(!should_run_client_body_ocr(true, true, false, false, false, "Weixin", "微信", 0));
        // Standard UIA windows (`body_uia >= 3`) pay 0ms OCR overhead:
        assert!(!should_run_client_body_ocr(true, true, false, true, false, "Weixin", "微信", 3));
        assert!(!should_run_client_body_ocr(true, true, false, true, false, "notepad", "无标题", 12));
        // Connected browsers on controllable pages NEVER run OCR even when web DOM is pruned (`body_uia == 0`):
        {
            let _conn = crate::browser::ext_ws::install_test_connected_uas(&[
                "Mozilla/5.0 Chrome/131.0.0.0 Safari/537.36",
                "Mozilla/5.0 Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
            ]);
            assert!(!should_run_client_body_ocr(true, true, false, true, false, "chrome", "GitHub - Google Chrome", 0));
            assert!(!should_run_client_body_ocr(true, true, false, true, false, "msedge", "GitHub - Microsoft Edge", 0));
            // Restricted pages (`chrome://extensions`) and Firefox STILL unlock sparse OCR (`< 3` UIA items)!
            assert!(should_run_client_body_ocr(true, true, false, true, false, "chrome", "扩展程序 - Google Chrome", 1));
            assert!(should_run_client_body_ocr(true, true, false, true, false, "firefox", "GitHub — Mozilla Firefox", 1));
        }
        // Disconnected browsers ALSO unlock sparse OCR (`< 3` UIA items)!
        {
            let _disc = crate::browser::ext_ws::install_test_connected_uas(&[]);
            assert!(should_run_client_body_ocr(true, true, false, true, false, "chrome", "Analytics - Google Chrome", 0));
            assert!(should_run_client_body_ocr(true, true, false, true, false, "brave", "Analytics - Brave", 1));
        }
        // Minimized / filtered / `allow_ocr=false` never run OCR:
        assert!(!should_run_client_body_ocr(true, true, false, true, true, "Weixin", "微信", 0));
        assert!(!should_run_client_body_ocr(true, true, true, true, false, "Weixin", "微信", 0));
        assert!(!should_run_client_body_ocr(false, true, false, true, false, "Weixin", "微信", 0));
    }

    // 3. `Weixin` (`Weixin.exe` WeChat 4.x) matches `聊天类` rules and carries `Escape` & pure-icon toolbar guidance.
    let weixin_rules = app_rules("Weixin", "微信").expect("Weixin.exe should match 聊天类 rules");
    let rules_arr = weixin_rules["rules"].as_array().unwrap();
    assert!(rules_arr.iter().any(|r| {
        let s = r.as_str().unwrap_or_default();
        s.contains("Escape") && s.contains("Ctrl+Alt+W")
    }));
    assert!(rules_arr.iter().any(|r| {
        let s = r.as_str().unwrap_or_default();
        s.contains("delta.changed=false") && s.contains("zoom")
    }));
}

#[test]
fn trailing_wait_folds_into_causal_settle_while_standalone_and_feedback_none_preserve_sleep() {
    use xcap::image::{Rgba, RgbaImage};
    let parse = |v: Value| serde_json::from_value::<Vec<Action>>(v).unwrap();

    // 1. Planner folds trailing contiguous `wait` after real UI actions when feedback observes.
    let click_wait = parse(json!([
        {"action": "click", "id": 1},
        {"action": "wait", "ms": 1200}
    ]));
    for fb in [None, Some("screenshot"), Some("elements"), Some("auto"), Some("desktop")] {
        assert_eq!(plan_trailing_wait_folding(&click_wait, fb), Some((1, 1200)));
    }
    // `feedback == "none"` MUST preserve exact sleep duration!
    assert_eq!(plan_trailing_wait_folding(&click_wait, Some("none")), None);

    // Multiple trailing `wait`s sum cleanly; intermediate `wait` stays untouched!
    let multi_wait = parse(json!([
        {"action": "click", "id": 1},
        {"action": "wait", "ms": 400},
        {"action": "type", "text": "hello", "submit": true},
        {"action": "wait", "ms": 500},
        {"action": "wait", "ms": 700}
    ]));
    assert_eq!(plan_trailing_wait_folding(&multi_wait, None), Some((3, 1200)));

    // Standalone `[wait(ms)]`, all-wait batches, and `[move, wait]` NEVER fold!
    assert_eq!(
        plan_trailing_wait_folding(&parse(json!([{"action": "wait", "ms": 900}])), None),
        None
    );
    assert_eq!(
        plan_trailing_wait_folding(
            &parse(json!([{"action": "wait", "ms": 400}, {"action": "wait", "ms": 500}])),
            None
        ),
        None
    );
    assert_eq!(
        plan_trailing_wait_folding(
            &parse(json!([{"action": "move", "x": 10, "y": 10}, {"action": "wait", "ms": 900}])),
            None
        ),
        None
    );

    // Standalone `[wait(ms)]` with `feedback: "none"` sleeps exact requested duration end-to-end.
    let sw = Instant::now();
    let res = run(
        "standalone_wait_exact".into(),
        json!({"operation": "act", "feedback": "none", "actions": [{"action": "wait", "ms": 95}]}),
    )
    .unwrap();
    assert_eq!(res["status"], "executed");
    assert_eq!(res["completedActions"], 1);
    assert!(sw.elapsed() >= Duration::from_millis(85), "standalone wait must sleep exact ms");

    // 2. Causal settle finishes in ~126ms (60ms min_reaction + 2x33ms quiet) instead of burning 1200ms
    //    when UI reacts promptly and stays causally quiet!
    let f_pre = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([240, 240, 240, 255])));
    let f_after = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([40, 90, 200, 255])));
    let mut seq_fast = vec![
        CapturedFrame { image: Arc::clone(&f_after), fresh: true, dirty_rects: Some(vec![(0, 0, 128, 128)]) },
        CapturedFrame { image: Arc::clone(&f_after), fresh: false, dirty_rects: None },
    ]
    .into_iter();
    let mut slept_fast = Vec::new();
    let (img_fast, rep_fast, _) = sample_settled_causal_checked(
        || Ok(seq_fast.next().unwrap()),
        None,
        &[],
        Some(&f_pre),
        1200,
        Duration::ZERO,
        || true,
        || false,
        |d| {
            slept_fast.push(d);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(img_fast.as_ref(), f_after.as_ref());
    assert_eq!(rep_fast["status"], "settled");
    assert_eq!(rep_fast["samples"], 2);
    let total_slept_fast: Duration = slept_fast.iter().copied().sum();
    assert!(
        (91..=95).contains(&total_slept_fast.as_millis()),
        "expected ~93ms (60ms + 33ms minus microsecond step elapsed), got {total_slept_fast:?}"
    );

    // 3. Delayed async UI mutation + target-HWND WinEvent burst guard:
    //    Waits past 60ms up to reaction window when unchanged, resets quiet_streak on target-HWND burst,
    //    and exits after 1 quiet sample (`<= MAX_CAUSAL_SAMPLES = 4`).
    let mut seq_async = vec![
        CapturedFrame { image: Arc::clone(&f_pre), fresh: false, dirty_rects: None },   // sample 1 (60ms, unchanged)
        CapturedFrame { image: Arc::clone(&f_after), fresh: true, dirty_rects: None },  // sample 2 (115ms, pixel change!)
        CapturedFrame { image: Arc::clone(&f_after), fresh: false, dirty_rects: None }, // sample 3 (148ms, target-HWND burst!)
        CapturedFrame { image: Arc::clone(&f_after), fresh: false, dirty_rects: None }, // sample 4 (181ms, quiet #1 -> settled!)
    ]
    .into_iter();
    let mut bursts = vec![false, false, true, false].into_iter();
    let mut slept_async = Vec::new();
    let (img_async, rep_async, _) = sample_settled_causal_checked(
        || Ok(seq_async.next().unwrap()),
        None,
        &[],
        Some(&f_pre),
        1500,
        Duration::ZERO,
        || false,
        || bursts.next().unwrap_or(false),
        |d| {
            slept_async.push(d);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(img_async.as_ref(), f_after.as_ref());
    assert_eq!(rep_async["status"], "settled");
    assert_eq!(rep_async["samples"], 4);
    let total_slept_async: Duration = slept_async.iter().copied().sum();
    assert!(
        total_slept_async < Duration::from_millis(240),
        "expected <240ms causal settle instead of 1500ms, got {total_slept_async:?}"
    );

    // 4. Continuous video/spinner strictly enforces `samples <= MAX_CAUSAL_SAMPLES (6)` and
    //    active-transition ceiling `<= 1450ms` for `<= 1500ms` waits, while explicit multi-second
    //    waits (`5000ms`) poll at ~250ms intervals up to `5000ms` (`<= 10_000ms`).
    let mut tick = 0u8;
    let mut slept_cap = Vec::new();
    let (_, rep_cap, _) = sample_settled_causal_checked(
        || {
            tick = tick.wrapping_add(37);
            Ok(CapturedFrame {
                image: Arc::new(RgbaImage::from_pixel(96, 96, Rgba([tick, 10, 20, 255]))),
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        1450,
        Duration::ZERO,
        || true,
        || false,
        |d| {
            slept_cap.push(d);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(rep_cap["samples"], MAX_CAUSAL_SAMPLES);
    let total_slept_cap: Duration = slept_cap.iter().copied().sum();
    assert!(total_slept_cap <= Duration::from_millis(TRAILING_WAIT_ACTIVE_TRANSITION_CAP_MS));
    assert_eq!(rep_cap["status"], "timed_out");

    let mut tick_long = 0u8;
    let mut slept_long = Vec::new();
    let (_, rep_long, _) = sample_settled_causal_checked(
        || {
            tick_long = tick_long.wrapping_add(29);
            Ok(CapturedFrame {
                image: Arc::new(RgbaImage::from_pixel(96, 96, Rgba([tick_long, 15, 25, 255]))),
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        5000,
        Duration::ZERO,
        || true,
        || false,
        |d| {
            slept_long.push(d);
            Ok(())
        },
    )
    .unwrap();
    let total_slept_long: Duration = slept_long.iter().copied().sum();
    assert!(total_slept_long <= Duration::from_millis(5000));
    assert!(total_slept_long >= Duration::from_millis(4500));
    assert_eq!(rep_long["status"], "timed_out");

    // 5. Slow debug capture (`~180ms` per grab) on `wait(600)` MUST NEVER spin 18 samples (`4,550ms`);
    //    when pixels are actively changing (`last_changed > SETTLE_NOISE_TILES`) before `foldedWaitMs`,
    //    it takes 1 final active-transition sample (`samples == 3`, finishing just past 600ms, `<= 850ms`)
    //    instead of bailing early at `~450ms` (`samples == 2`).
    let wall_t0 = Instant::now();
    let mut slow_tick = 0u8;
    let (_, rep_slow, _) = sample_settled_causal_checked(
        || {
            std::thread::sleep(Duration::from_millis(180));
            slow_tick = slow_tick.wrapping_add(41);
            Ok(CapturedFrame {
                image: Arc::new(RgbaImage::from_pixel(64, 64, Rgba([slow_tick, 20, 30, 255]))),
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        600,
        Duration::ZERO,
        || true,
        || true,
        |d| {
            std::thread::sleep(d);
            Ok(())
        },
    )
    .unwrap();
    let wall_ms = wall_t0.elapsed().as_millis();
    assert_eq!(
        rep_slow["samples"].as_u64().unwrap(),
        3,
        "wait(600) with active 180ms grabs must take the 3rd sample past 600ms without spinning, got {}",
        rep_slow["samples"]
    );
    assert!(
        wall_ms >= 600 && wall_ms <= 850,
        "wait(600) with active 180ms grabs must finish in 600..=850ms wall time, got {wall_ms}ms"
    );
}

#[test]
fn click_type_same_point_continuity_and_safe_noop_dismiss_notice() {
    let mut cf = BatchClickFocusState::default();
    assert!(!cf.should_skip_type_click(Some(1), Some((570, 470)), Some(0x10020)));

    // Record left click on `(570, 470)` (`id = Some(1)`, `fg_hwnd = 0x10020`).
    cf.record_click(Some(1), Some((570, 470)), Some(0x10020));
    // Exact same `id` skips redundant glide + click!
    assert!(cf.should_skip_type_click(Some(1), Some((610, 470)), Some(0x10020)));
    // Coordinate within `<= 6px` Euclidean (`dx=4, dy=4 -> 32 <= 36`, `dx=6, dy=0 -> 36 <= 36`) skips!
    assert!(cf.should_skip_type_click(None, Some((574, 474)), Some(0x10020)));
    assert!(cf.should_skip_type_click(None, Some((576, 470)), Some(0x10020)));
    // Coordinate `> 6px` (`dx=7, dy=0 -> 49 > 36`) MUST click normally!
    assert!(!cf.should_skip_type_click(None, Some((577, 470)), Some(0x10020)));
    // Foreground window switch (`0x20040 != 0x10020`) MUST NOT skip!
    assert!(!cf.should_skip_type_click(Some(1), Some((570, 470)), Some(0x20040)));

    // Intervening focus-changing step clears state.
    cf.clear();
    assert!(!cf.should_skip_type_click(Some(1), Some((570, 470)), Some(0x10020)));

    // Safe `dismiss` formats `dismiss(noop)` when no popup/menu/overlay was open vs `dismiss(Escape)`.
    let mut acts: Vec<Action> = serde_json::from_value(json!([
        {"action": "dismiss"},
        {"action": "click", "x": 300, "y": 200},
        {"action": "dismiss"}
    ]))
    .unwrap();
    acts[0].dismiss_noop = true;
    let notice = executed_notice(&acts, 3, None).unwrap();
    assert_eq!(
        notice,
        "本批已执行：dismiss(noop)、click(300,200)、dismiss(Escape)。"
    );
}

#[test]
fn fast_2x_pre_halving_downscale_and_zero_clone_rgb_jpeg_preserve_accuracy() {
    use xcap::image::{Rgba, RgbaImage};

    // 1. Exact 2×2 rounded integer box math verification (`(a + b + c + d + 2) >> 2`).
    let mut quad = RgbaImage::new(4, 2);
    quad.put_pixel(0, 0, Rgba([10, 20, 30, 255]));
    quad.put_pixel(1, 0, Rgba([14, 24, 34, 255]));
    quad.put_pixel(0, 1, Rgba([18, 28, 38, 255]));
    quad.put_pixel(1, 1, Rgba([22, 32, 42, 255]));
    quad.put_pixel(2, 0, Rgba([0, 255, 1, 255]));
    quad.put_pixel(3, 0, Rgba([1, 255, 2, 255]));
    quad.put_pixel(2, 1, Rgba([1, 0, 2, 255]));
    quad.put_pixel(3, 1, Rgba([1, 0, 2, 255]));
    let halved = halve_rgba_2x(&quad);
    assert_eq!(halved.dimensions(), (2, 1));
    assert_eq!(*halved.get_pixel(0, 0), Rgba([16, 26, 36, 255]));
    assert_eq!(*halved.get_pixel(1, 0), Rgba([1, 128, 2, 255]));

    // 2. High-DPI `2880×1800 -> 1356×848` (2.12x) pre-halving + Triangle accuracy check vs direct Triangle.
    let hi_dpi = RgbaImage::from_fn(960, 600, |x, y| {
        let ui_box = (120..420).contains(&x) && (80..240).contains(&y);
        if ui_box {
            Rgba([32, 108, 224, 255])
        } else {
            Rgba([((x * 255) / 960) as u8, ((y * 255) / 600) as u8, 240, 255])
        }
    });
    let direct = resize_rgba_fast(hi_dpi.clone(), 452, 282);
    let pre_halved = downscale_rgba_ref_fast(&hi_dpi, 452, 282);
    assert_eq!(pre_halved.dimensions(), (452, 282));
    let total_diff: u64 = direct
        .as_raw()
        .iter()
        .zip(pre_halved.as_raw().iter())
        .map(|(&a, &b)| a.abs_diff(b) as u64)
        .sum();
    let mean_diff = total_diff as f64 / (direct.as_raw().len() as f64);
    assert!(
        mean_diff < 1.0,
        "2x pre-halving + Triangle must match direct Triangle closely, mean_diff={mean_diff}"
    );

    // 3. `rgba_to_rgb_fast` + `deliver_shot_jpeg_fast` channel fidelity & unchanged reuse.
    let rgb = rgba_to_rgb_fast(&quad);
    assert_eq!(rgb.dimensions(), (4, 2));
    assert_eq!(rgb.get_pixel(0, 0).0, [10, 20, 30]);
    assert_eq!(rgb.get_pixel(2, 0).0, [0, 255, 1]);

    let dir = tempfile::tempdir().unwrap();
    let plain_arc = Arc::new(pre_halved.clone());
    let mut e1 = json!({"desktopBounds":{"x":0,"y":0,"width":452,"height":282},"originalWidth":960,"originalHeight":600});
    let d1 = deliver_shot_jpeg_fast(
        &mut e1,
        None,
        Some("monitor-1".into()),
        Arc::clone(&plain_arc),
        &pre_halved,
        dir.path().join("s1.jpg"),
        Some(77),
    )
    .unwrap()
    .unwrap();
    assert!(e1["unchanged"].is_null());
    assert!(std::path::Path::new(e1["path"].as_str().unwrap()).exists());

    let mut e2 = json!({"desktopBounds":{"x":0,"y":0,"width":452,"height":282},"originalWidth":960,"originalHeight":600});
    let _ = deliver_shot_jpeg_fast(
        &mut e2,
        Some(&d1),
        Some("monitor-1".into()),
        plain_arc,
        &pre_halved,
        dir.path().join("s2.jpg"),
        Some(77),
    )
    .unwrap();
    assert_eq!(e2["unchanged"], true);
    assert_eq!(e2["path"], e1["path"]);
}

#[test]
fn live_active_tabs_controllability_gates_app_rules_and_reverse_handoff_across_languages() {
    let chrome_ua =
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36";
    let _guard = crate::browser::ext_ws::install_test_active_tabs(&[(
        chrome_ua,
        json!([
            { "windowId": 1, "focused": true, "title": "Settings", "url": "https://webapp.example.com/settings", "controllable": true },
            { "windowId": 2, "focused": false, "title": "拡張機能", "url": "chrome://extensions/", "controllable": false },
            { "windowId": 3, "focused": false, "title": "Experiments", "url": "chrome://flags/", "controllable": false },
            { "windowId": 4, "focused": false, "title": "Q4 Report.pdf", "url": "https://acme.com/Q4%20Report.pdf", "controllable": false }
        ]),
    )]);
    let chrome_keys = vec![
        "Google Chrome".to_string(),
        "chrome".to_string(),
        "chrome.exe".to_string(),
    ];

    // Non-English WebUI, chrome://flags, and PDF viewer MUST NOT emit `"仅用 chrome 工具"` or reverse handoff!
    for uncontrollable in [
        "拡張機能 - Google Chrome",
        "Experiments - Google Chrome",
        "Q4 Report.pdf - Google Chrome",
    ] {
        assert!(
            app_rules_for_window(&chrome_keys, "chrome", uncontrollable).is_none(),
            "uncontrollable tab `{uncontrollable}` must suppress browser Co-Op appRules"
        );
        let ctrl = is_browser_surface_controllable("chrome", uncontrollable);
        assert!(!ctrl);
        assert!(build_reverse_browser_handoff(
            Some(9001),
            true,
            false,
            1002,
            4321,
            true,
            ctrl,
            !ctrl,
            "Google Chrome",
            uncontrollable,
        )
        .is_none());
    }

    // Ordinary HTTPS web app titled `"Settings"` IS controllable (`url = https://webapp.example.com/settings`)!
    assert!(app_rules_for_window(&chrome_keys, "chrome", "Settings - Google Chrome").is_some());
    let ok_ctrl = is_browser_surface_controllable("chrome", "Settings - Google Chrome");
    assert!(ok_ctrl);
    assert!(build_reverse_browser_handoff(
        Some(9001),
        true,
        false,
        1002,
        4321,
        true,
        ok_ctrl,
        !ok_ctrl,
        "Google Chrome",
        "Settings - Google Chrome",
    )
    .is_some());

    // Brand-new window title not yet in `activeTabs` (`None`) falls back cleanly to `is_browser_exe_connected && !is_restricted_browser_page`,
    // web tabs mentioning desktop app keywords (`"微信"`, `"VSCode"`) still receive browser Co-Op rules,
    // and native OS file-chooser dialogs (`"另存为"`) owned by `chrome.exe` receive file-dialog rules!
    assert!(app_rules_for_window(&chrome_keys, "chrome", "Brand New Page - Google Chrome").is_some());
    assert!(app_rules_for_window(&chrome_keys, "chrome", "设置 - Google Chrome").is_none());
    let wx_web = app_rules_for_window(&chrome_keys, "chrome", "微信公众平台 - Google Chrome")
        .expect("web tab mentioning WeChat must emit browser Co-Op rules, not desktop chat rules");
    assert!(wx_web["app"].as_str().unwrap_or_default().contains("浏览器"));
    let save_dlg = app_rules_for_window(&chrome_keys, "chrome", "另存为")
        .expect("native file dialog owned by chrome.exe should match file-dialog rules");
    assert!(save_dlg["app"].as_str().unwrap_or_default().contains("文件对话框"));
}

#[test]
fn non_destructive_zoom_preserves_parent_snapshot_and_pads_tiny_crops() {
    // 1. Deliberate narrow strips (`620×60` toolbar / `200×50` field) are NOT silently inflated 3×;
    //    only ultra-tiny crops (`< 64×48`) expand symmetrically around their center, clamped to bounds.
    let strip = Region { x: 200, y: 80, width: 620, height: 60 };
    assert_eq!(pad_zoom_image_region(strip, (1356, 848)), strip);
    let field = Region { x: 370, y: 555, width: 200, height: 50 };
    assert_eq!(pad_zoom_image_region(field, (1356, 848)), field);

    let tiny = pad_zoom_image_region(
        Region { x: 100, y: 200, width: 20, height: 20 },
        (1356, 848),
    );
    assert_eq!((tiny.x, tiny.y, tiny.width, tiny.height), (78, 186, 64, 48));

    // Edge clamping near bottom-right corner + untouched normal-sized regions:
    let corner = pad_zoom_image_region(
        Region { x: 10, y: 810, width: 80, height: 30 },
        (1356, 848),
    );
    assert_eq!((corner.x, corner.y, corner.width, corner.height), (10, 800, 80, 48));
    let large = Region { x: 100, y: 120, width: 320, height: 220 };
    assert_eq!(pad_zoom_image_region(large, (1356, 848)), large);

    // 2. Preserved parent `Snapshot` (`parent-46e38fb8`) survives a subsequent `zoom` snapshot (`zoom-9cb31fdd`)
    //    for BOTH repeat `zoom` lookup and `jianlai_act(snapshotId="parent-46e38fb8")`, and is evicted
    //    immediately once an input-mutating invalidation/consume occurs!
    let owner = "zoom-preserve-owner";
    store_snapshot(owner, false, None);
    let parent_shot = Shot {
        image_id: "monitor-65537".into(),
        surface: Surface { id: 65537, pid: None, x: 0, y: 0, width: 2880, height: 1800 },
        pixels: (1356, 848),
        source_pixels: (2880, 1800),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(65537),
    };
    let parent_snap = Snapshot {
        id: "parent-46e38fb8".into(),
        owner: owner.into(),
        taken: Instant::now(),
        window: None,
        max_edge: 1440,
        foreground: None,
        shots: vec![parent_shot],
        invalidated: None,
        background: false,
        delivered: vec![],
        controls: vec![],
        overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
        primary_scroll: None,
        raw_resize_cache: vec![],
        last_elements_sig: None,
        last_disabled_buttons: None,
        #[cfg(windows)]
        last_focused: None,
    };
    store_snapshot(owner, false, Some(parent_snap.clone()));

    let zoom_shot = Shot {
        image_id: "monitor-65537-region-374-1073-221-116".into(),
        surface: Surface { id: 65537, pid: None, x: 0, y: 0, width: 2880, height: 1800 },
        pixels: (1480, 777),
        source_pixels: (2880, 1800),
        region: Some(Region { x: 374, y: 1073, width: 221, height: 116 }),
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(65537),
    };
    let zoom_snap = Snapshot {
        id: "zoom-2e74ed2f".into(),
        shots: vec![zoom_shot],
        ..parent_snap.clone()
    };
    // Keep full-view parent in `DESKTOP` and store `zoom` crop in `DESKTOP_HISTORY`!
    preserve_parent_snapshot(owner, false, Some(&parent_snap));
    preserve_parent_snapshot(owner, false, Some(&zoom_snap));
    store_snapshot(owner, false, Some(parent_snap.clone()));

    // Both preserved zoom snapshot AND full-view parent snapshot are retrievable!
    assert!(find_preserved_snapshot(owner, false, "zoom-2e74ed2f").is_some());
    assert!(find_preserved_snapshot(owner, false, "parent-46e38fb8").is_some());
    assert!(find_owner_snapshot_by_id(owner, "zoom-2e74ed2f").is_some());

    // `act` passing `snapshotId: "parent-46e38fb8"` with `(388, 820)` (outside `1480×777` zoom height,
    // inside `1356×848` parent!) binds cleanly to `parent-46e38fb8`!
    let parent_act = run(
        owner.into(),
        json!({
            "operation": "act",
            "snapshotId": "parent-46e38fb8",
            "imageId": "monitor-65537",
            "actions": [
                { "action": "click", "x": 388, "y": 820 },
                { "action": "wait", "ms": 15000 }
            ]
        }),
    )
    .unwrap();
    assert_eq!(parent_act["status"], "not_executed");
    assert!(
        parent_act["error"].as_str().unwrap_or_default().contains("ms=15000"),
        "expected parent snapshot coordinates (388,820) to validate and reach ms=15000 check, got: {parent_act}"
    );
    assert_eq!(load_snapshot(owner, false).unwrap().id, "parent-46e38fb8");
    assert!(find_preserved_snapshot(owner, false, "zoom-2e74ed2f").is_some());

    // Exact `b204` Line 34 reproduction: omitted `snapshotId` right after `1480×777` `zoom` with
    // `(183, 505)` (which fits inside BOTH `1480×777` zoom AND `1356×848` parent!) MUST bind safely
    // to full-view `parent-46e38fb8` instead of clicking inside the zoom crop!
    let omitted_sid_act = run(
        owner.into(),
        json!({
            "operation": "act",
            "actions": [
                { "action": "click", "x": 183, "y": 505 },
                { "action": "wait", "ms": 15000 }
            ]
        }),
    )
    .unwrap();
    assert_eq!(omitted_sid_act["status"], "not_executed");
    assert!(omitted_sid_act["error"].as_str().unwrap_or_default().contains("ms=15000"));
    assert_eq!(omitted_sid_act["basedOnSnapshotId"], "parent-46e38fb8");

    // Explicit `snapshotId: "zoom-2e74ed2f"` (even at `x=1420 > 1356` parent width!) binds to the `1480×777` zoom crop!
    let explicit_zoom_act = run(
        owner.into(),
        json!({
            "operation": "act",
            "snapshotId": "zoom-2e74ed2f",
            "actions": [
                { "action": "click", "x": 1420, "y": 700 },
                { "action": "wait", "ms": 15000 }
            ]
        }),
    )
    .unwrap();
    assert!(explicit_zoom_act["error"].as_str().unwrap_or_default().contains("ms=15000"));
    assert_eq!(explicit_zoom_act["basedOnSnapshotId"], "zoom-2e74ed2f");

    // Omitted `snapshotId` with explicit `-region-` `imageId` ALSO binds to `zoom-2e74ed2f`!
    let region_img_act = run(
        owner.into(),
        json!({
            "operation": "act",
            "imageId": "monitor-65537-region-374-1073-221-116",
            "actions": [
                { "action": "click", "x": 1420, "y": 700 },
                { "action": "wait", "ms": 15000 }
            ]
        }),
    )
    .unwrap();
    assert!(region_img_act["error"].as_str().unwrap_or_default().contains("ms=15000"));
    assert_eq!(region_img_act["basedOnSnapshotId"], "zoom-2e74ed2f");

    // Once a mutating `act` / `activate` consumes or invalidates snapshots, `zoom-2e74ed2f` & `parent-46e38fb8` are purged!
    let mut post_act = load_snapshot(owner, false).unwrap();
    post_act.id = "post-act-fresh".into();
    store_snapshot(owner, false, None); // mutating `act` consume clears history
    store_snapshot(owner, false, Some(post_act));
    assert!(find_preserved_snapshot(owner, false, "parent-46e38fb8").is_none());
    assert!(find_preserved_snapshot(owner, false, "zoom-2e74ed2f").is_none());

    let stale_after_mutate = run(
        owner.into(),
        json!({
            "operation": "act",
            "snapshotId": "parent-46e38fb8",
            "actions": [{ "action": "click", "x": 10, "y": 10 }]
        }),
    )
    .unwrap();
    assert_eq!(stale_after_mutate["errorCode"], "stale_snapshot_id");
    store_snapshot(owner, false, None);
}

#[test]
fn popup_overlay_tags_sort_first_and_single_monitor_zoom_defaults_auto_bind() {
    // 1. `[overlay]` tagging & stable priority sorting across `UIA` + `OCR` + `图标`:
    //    Popup bounds `[176, 155, 439, 449]` (`176..615, 155..604` in `b204`) tags all inside items
    //    with `[overlay]` and sorts them ahead of background window items with sequential 1:1 IDs!
    let ov_bounds = Some([176u32, 155, 439, 449]);
    let pending = vec![
        PendingShotElement {
            x: 120,
            y: 100,
            screen_x: 254,
            screen_y: 212,
            target_pid: Some(23428),
            rect: [100, 88, 40, 24],
            semantic: None,
            in_overlay: false,
            role_and_body: "Button \"聊天\"".into(),
            summary_entry: Some(("Button||聊天".into(), "Button \"聊天\"".into(), String::new())),
        },
        PendingShotElement {
            x: 230,
            y: 148,
            screen_x: 488,
            screen_y: 314,
            target_pid: Some(23428),
            rect: [190, 140, 80, 16],
            semantic: None,
            in_overlay: false,
            role_and_body: "ocr \"文件传输助手\"".into(),
            summary_entry: None,
        },
        PendingShotElement {
            x: 214,
            y: 195,
            screen_x: 454,
            screen_y: 414,
            target_pid: Some(23428),
            rect: [190, 187, 48, 16],
            semantic: None,
            in_overlay: false,
            role_and_body: "ocr \"最近使用\"".into(),
            summary_entry: None,
        },
        PendingShotElement {
            x: 389,
            y: 622,
            screen_x: 826,
            screen_y: 1321,
            target_pid: Some(23428),
            rect: [381, 614, 16, 16],
            semantic: None,
            in_overlay: false,
            role_and_body: "图标".into(),
            summary_entry: Some(("图标||389,622".into(), "图标".into(), String::new())),
        },
        PendingShotElement {
            x: 205,
            y: 582,
            screen_x: 435,
            screen_y: 1236,
            target_pid: Some(23428),
            rect: [198, 575, 14, 14],
            semantic: None,
            in_overlay: false,
            role_and_body: "图标".into(),
            summary_entry: Some(("图标||205,582".into(), "图标".into(), String::new())),
        },
    ];

    let mut next_id = 1u32;
    let mut controls_out = Vec::new();
    let mut som_boxes = Vec::new();
    let mut lines = Vec::new();
    let mut summary = Vec::new();
    finalize_shot_elements(
        pending,
        "monitor-65537",
        ov_bounds,
        None,
        &mut next_id,
        &mut controls_out,
        &mut som_boxes,
        &mut lines,
        &mut summary,
    );
    assert_eq!(
        lines,
        vec![
            "[1] 图标 [overlay] @(205,582)",
            "[2] ocr \"最近使用\" [overlay] @(214,195)",
            "[3] Button \"聊天\" @(120,100)",
            "[4] 图标 @(389,622)",
            "[5] ocr \"文件传输助手\" @(230,148)",
        ]
    );
    for (idx, (ctrl, som)) in controls_out.iter().zip(som_boxes.iter()).enumerate() {
        let expected_id = (idx + 1) as u32;
        assert_eq!(ctrl.id, expected_id);
        assert_eq!(som.id, expected_id);
    }
    assert_eq!((controls_out[0].x, controls_out[0].y), (205, 582));
    assert_eq!((controls_out[1].x, controls_out[1].y), (214, 195));

    // 2. Zero-friction `zoom` defaults on single-monitor vs multi-monitor snapshots:
    let owner = "zoom-defaults-owner";
    store_snapshot(owner, false, None);
    let mk_shot = |mid: u32| Shot {
        image_id: format!("monitor-{mid}"),
        surface: Surface { id: mid, pid: None, x: 0, y: 0, width: 2880, height: 1800 },
        pixels: (1356, 848),
        source_pixels: (2880, 1800),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(mid),
    };
    let single_snap = Snapshot {
        id: "single-mon-snap".into(),
        owner: owner.into(),
        taken: Instant::now(),
        window: None,
        max_edge: 1600,
        foreground: None,
        shots: vec![mk_shot(65537)],
        invalidated: None,
        background: false,
        delivered: vec![],
        controls: vec![],
        overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
        primary_scroll: None,
        raw_resize_cache: vec![],
        last_elements_sig: None,
        last_disabled_buttons: None,
        #[cfg(windows)]
        last_focused: None,
    };
    store_snapshot(owner, false, Some(single_snap.clone()));

    // Single-monitor `zoom(space="source")` omitting `windowId` & `monitorId` auto-binds `monitorId = 65537`!
    assert_eq!(
        resolve_default_source_zoom_target(owner, false, None, None, Some(&single_snap)).unwrap(),
        (None, Some(65537))
    );
    assert_eq!(
        resolve_default_source_zoom_target(
            owner,
            false,
            Some("single-mon-snap"),
            None,
            Some(&single_snap),
        )
        .unwrap(),
        (None, Some(65537))
    );
    // Single-monitor `action_shot` with omitted `imageId` auto-selects `monitor-65537`:
    assert_eq!(action_shot(&single_snap.shots, None).unwrap().image_id, "monitor-65537");

    // Multi-monitor (`shots.len() == 2`) requires explicit disambiguation when `monitorId`/`imageId` is omitted:
    let multi_snap = Snapshot {
        id: "multi-mon-snap".into(),
        shots: vec![mk_shot(1), mk_shot(2)],
        ..single_snap
    };
    store_snapshot(owner, false, Some(multi_snap.clone()));
    assert!(resolve_default_source_zoom_target(owner, false, None, None, Some(&multi_snap)).is_err());
    assert_eq!(
        resolve_default_source_zoom_target(owner, false, None, Some("monitor-2"), Some(&multi_snap)).unwrap(),
        (None, Some(2))
    );
    let multi_img_err = run(
        owner.into(),
        json!({
            "operation": "screenshot",
            "regionSpace": "image",
            "region": { "x": 10, "y": 10, "width": 100, "height": 100 }
        }),
    )
    .unwrap_err();
    assert!(
        multi_img_err.contains("imageId"),
        "multi-monitor omitted imageId must ask for imageId: {multi_img_err}"
    );
    store_snapshot(owner, false, None);
}

#[test]
fn toolbar_icon_quota_reserves_icons_ahead_of_passive_chat_ocr_tail() {
    let mut pending: Vec<PendingShotElement> = Vec::new();
    // 1 main-window UIA pane + 29 passive chat-list OCR strings (`"昨天 22:56"`, etc.) + 6 bottom toolbar `图标`s:
    pending.push(PendingShotElement {
        x: 495,
        y: 353,
        screen_x: 1050,
        screen_y: 749,
        target_pid: Some(23428),
        rect: [80, 51, 830, 604],
        semantic: None,
        in_overlay: false,
        role_and_body: "窗口 \"微信\"".into(),
        summary_entry: Some(("窗口||微信".into(), "窗口 \"微信\"".into(), String::new())),
    });
    for i in 0..29u32 {
        let y = 92 + i * 18;
        pending.push(PendingShotElement {
            x: 260,
            y: y as i32,
            screen_x: 552,
            screen_y: (y * 2) as i32,
            target_pid: Some(23428),
            rect: [220, y - 6, 80, 14],
            semantic: None,
            in_overlay: false,
            role_and_body: format!("ocr \"昨天 22:{:02}\"", i),
            summary_entry: None,
        });
    }
    let icon_coords = [
        (391, 622),
        (424, 622),
        (458, 622),
        (492, 621),
        (540, 622),
        (817, 622),
    ];
    for &(ix, iy) in &icon_coords {
        pending.push(PendingShotElement {
            x: ix,
            y: iy,
            screen_x: ix * 2,
            screen_y: iy * 2,
            target_pid: Some(23428),
            rect: [ix as u32 - 8, iy as u32 - 8, 16, 16],
            semantic: None,
            in_overlay: false,
            role_and_body: "图标".into(),
            summary_entry: Some((format!("图标||{ix},{iy}"), "图标".into(), String::new())),
        });
    }

    let mut next_id = 1u32;
    let mut controls_out = Vec::new();
    let mut som_boxes = Vec::new();
    let mut lines = Vec::new();
    let mut summary = Vec::new();
    finalize_shot_elements(
        pending,
        "monitor-65537",
        None,
        Some(30),
        &mut next_id,
        &mut controls_out,
        &mut som_boxes,
        &mut lines,
        &mut summary,
    );
    assert_eq!(lines.len(), 30);
    assert_eq!(controls_out.len(), 30);
    assert!(lines[0].starts_with("[1] 窗口 \"微信\""));
    for (idx, &(ix, iy)) in icon_coords.iter().enumerate() {
        assert!(
            lines[1 + idx].contains(&format!("图标 @({ix},{iy})")),
            "toolbar icon #{idx} ({ix},{iy}) must be preserved ahead of passive OCR tail: {:?}",
            &lines[..10]
        );
    }
}

#[test]
fn shadow_tight_overlay_bounds_separates_popup_tab_row_582_from_main_toolbar_622_in_92d28ec8() {
    // 1. Synthetic frameless popup (`raw = [149, 143, 484, 485]`) with 23px translucent drop shadow
    //    over a main window (`[80, 51, 830, 604]`) including noisy sidebar avatars on the left
    //    and main-window toolbar at `y = 622`:
    let mut syn = xcap::image::RgbaImage::from_pixel(1356, 848, xcap::image::Rgba([238, 238, 238, 255]));
    // Noisy chat avatar blocks under the left shadow (`x = 149..170, y = 200..520`):
    for y in 200..520u32 {
        for x in 140..171u32 {
            let c = if ((x / 7 + y / 9) & 1) == 0 {
                [72, 132, 208, 255]
            } else {
                [225, 168, 92, 255]
            };
            syn.put_pixel(x, y, xcap::image::Rgba(c));
        }
    }
    // Soft 23px shadow ramp outside the crisp white popup card `x = 172..609, y = 166..604`:
    for y in 143..628u32 {
        for x in 149..633u32 {
            if (172..=609).contains(&x) && (166..=604).contains(&y) {
                syn.put_pixel(x, y, xcap::image::Rgba([255, 255, 255, 255]));
            } else {
                let dx = if x < 172 {
                    172 - x
                } else if x > 609 {
                    x - 609
                } else {
                    0
                };
                let dy = if y < 166 {
                    166 - y
                } else if y > 604 {
                    y - 604
                } else {
                    0
                };
                let dist = ((dx * dx + dy * dy) as f32).sqrt();
                let darken = ((1.0 - (dist / 24.0).min(1.0)) * 28.0) as u8;
                let base = *syn.get_pixel(x, y);
                syn.put_pixel(
                    x,
                    y,
                    xcap::image::Rgba([
                        base[0].saturating_sub(darken),
                        base[1].saturating_sub(darken),
                        base[2].saturating_sub(darken),
                        255,
                    ]),
                );
            }
        }
    }
    let tight_syn = tighten_popup_shadow_bounds(&syn, [149, 143, 484, 485], None);
    assert!(
        (170..=175).contains(&tight_syn[0])
            && (164..=169).contains(&tight_syn[1])
            && (606..=612).contains(&(tight_syn[0] + tight_syn[2]))
            && (601..=607).contains(&(tight_syn[1] + tight_syn[3])),
        "synthetic 23px shadow must tighten onto [172, 166, 437, 438]; got {tight_syn:?}"
    );
    assert!(center_in_bounds(205, 582, Some(tight_syn)));
    assert!(!center_in_bounds(391, 622, Some(tight_syn)));

    // Never shrink tighter than popup-owned child UIA bounds (`min_content_bounds`):
    let clamped = tighten_popup_shadow_bounds(&syn, [149, 143, 484, 485], Some([160, 158, 460, 456]));
    assert!(clamped[0] <= 160 && clamped[1] <= 158);
    assert!(clamped[0] + clamped[2] >= 620 && clamped[1] + clamped[3] >= 614);

    // 2. Ground-truth forensic screenshots `92d28ec8` AND `01e0e006`:
    for shot_path in [
        r"C:\Users\41406\.novadev\desktop-shots\11428dd29d6a8103\92d28ec8-1cb2-480b-b7e7-54c7af99c9b1-monitor-65537.jpg",
        r"C:\Users\41406\.novadev\desktop-shots\cf8b4b3c16f58171\01e0e006-46ed-4391-9774-307f6c5767eb-monitor-65537.jpg",
    ] {
        let p = std::path::Path::new(shot_path);
        if !p.exists() {
            continue;
        }
        let img = xcap::image::open(p).unwrap().to_rgba8();
        let tight = tighten_popup_shadow_bounds(&img, [149, 143, 484, 485], None);
        assert!(
            center_in_bounds(205, 582, Some(tight)),
            "{shot_path}: popup tab row 🔍 @(205,582) MUST be inside tightened overlay bounds {tight:?}"
        );
        assert!(
            center_in_bounds(251, 582, Some(tight)),
            "{shot_path}: popup tab row 😊 @(251,582) MUST be inside tightened overlay bounds {tight:?}"
        );
        assert!(
            !center_in_bounds(391, 622, Some(tight)),
            "{shot_path}: main-window input toolbar 😊 @(391,622) MUST NOT be inside tightened overlay bounds {tight:?}"
        );
        // Verify `[overlay]` tagging + sorting puts popup `图标(放大镜)` & `图标` at `[1..K]` ahead of main toolbar!
        let pending = vec![
            PendingShotElement {
                x: 391,
                y: 622,
                screen_x: 830,
                screen_y: 1320,
                target_pid: Some(23428),
                rect: [383, 614, 16, 16],
                semantic: None,
                in_overlay: false,
                role_and_body: "图标".into(),
                summary_entry: None,
            },
            PendingShotElement {
                x: 205,
                y: 582,
                screen_x: 435,
                screen_y: 1235,
                target_pid: Some(23428),
                rect: [197, 574, 16, 16],
                semantic: None,
                in_overlay: false,
                role_and_body: "图标(放大镜)".into(),
                summary_entry: None,
            },
            PendingShotElement {
                x: 251,
                y: 582,
                screen_x: 533,
                screen_y: 1235,
                target_pid: Some(23428),
                rect: [243, 574, 16, 16],
                semantic: None,
                in_overlay: false,
                role_and_body: "图标".into(),
                summary_entry: None,
            },
        ];
        assert_eq!(pending[1].element_kind(), ShotElementKind::Icon);
        let (mut nid, mut ctls, mut boxes, mut lines, mut summary) =
            (1u32, vec![], vec![], vec![], vec![]);
        finalize_shot_elements(
            pending,
            "monitor-65537",
            Some(tight),
            Some(64),
            &mut nid,
            &mut ctls,
            &mut boxes,
            &mut lines,
            &mut summary,
        );
        assert_eq!(lines[0], "[1] 图标(放大镜) [overlay] @(205,582)");
        assert_eq!(lines[1], "[2] 图标 [overlay] @(251,582)");
        assert_eq!(lines[2], "[3] 图标 @(391,622)");
    }
}

#[test]
fn active_window_bounds_in_image_pixels_and_cold_sample1_activate_settle() {
    // 1. `activeWindow` emits accurate image-pixel bounds when foreground window intersects monitor,
    //    and returns `None` when off-monitor:
    let shot = Shot {
        image_id: "monitor-65537".into(),
        surface: Surface { id: 65537, pid: None, x: 0, y: 0, width: 2880, height: 1800 },
        pixels: (1356, 848),
        source_pixels: (2880, 1800),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(65537),
    };
    let aw = build_active_window_json(855782, "微信", "微信", (170, 108, 1764, 1282), &[shot.clone()])
        .expect("intersecting foreground window must emit activeWindow");
    assert_eq!(aw["windowId"], 855782);
    assert_eq!(aw["app"], "微信");
    assert_eq!(aw["title"], "微信");
    let b = aw["bounds"].as_array().unwrap();
    assert_eq!(b.len(), 4);
    assert!((78..=82).contains(&b[0].as_u64().unwrap()));
    assert!((49..=53).contains(&b[1].as_u64().unwrap()));
    assert!((826..=834).contains(&b[2].as_u64().unwrap()));
    assert!((600..=608).contains(&b[3].as_u64().unwrap()));

    assert!(build_active_window_json(855782, "微信", "微信", (4000, 100, 800, 600), &[shot]).is_none());

    // 2. Even if Sample 1 suffers a one-time cold DXGI init exceeding `FAST_ACTIVATE_VISIBLE_CAP_MS` (`360ms`),
    //    `sample_settled_progressive_bounded` MUST still take Sample 2 and settle cleanly (NEVER `samples: 1, timed_out`)!
    let static_frame = Arc::new(xcap::image::RgbaImage::from_pixel(
        64,
        64,
        xcap::image::Rgba([50, 50, 50, 255]),
    ));
    let mut grab_calls = 0usize;
    let mut settle_sleep = Duration::ZERO;
    let sf = Arc::clone(&static_frame);
    let (_, rep, _) = sample_settled_progressive_bounded(
        || {
            grab_calls += 1;
            if grab_calls == 1 {
                // Simulate cold DXGI init (> 360ms) inside Sample 1 only.
                std::thread::sleep(Duration::from_millis(380));
            }
            Ok(CapturedFrame {
                image: Arc::clone(&sf),
                fresh: grab_calls == 1,
                dirty_rects: None,
            })
        },
        None,
        &[],
        None,
        &FAST_ACTIVATE_SETTLE_INTERVALS,
        3,
        Some(Duration::from_millis(FAST_ACTIVATE_VISIBLE_CAP_MS)),
        |d| {
            settle_sleep += d;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(rep["status"], "settled", "cold Sample 1 must still settle cleanly: {rep}");
    assert!(
        rep["samples"].as_u64().unwrap_or(0) >= 2,
        "activate settle must take >= 2 samples: {rep}"
    );
    assert!(
        settle_sleep <= Duration::from_millis(FAST_ACTIVATE_VISIBLE_CAP_MS),
        "post-Sample-1 settle sleep {settle_sleep:?} must stay <= {FAST_ACTIVATE_VISIBLE_CAP_MS}ms"
    );
}

#[test]
fn post_input_debounce_and_transient_loading_wait_settle_plus_fast_activate_cap() {
    // 1. Trigger classification & caps:
    let search_batch: Vec<Action> = serde_json::from_value(json!([
        {"action": "type", "text": "打", "x": 380, "y": 195},
        {"action": "wait", "ms": 1200}
    ]))
    .unwrap();
    let (ws, wm) = plan_trailing_wait_folding(&search_batch, None).unwrap();
    assert!(batch_has_post_input_debounce(&search_batch, ws, wm));
    assert_eq!(post_input_debounce_floor_ms(wm, true), 450);
    assert_eq!(causal_settle_hard_cap_ms(wm, true), 1200);
    assert_eq!(causal_settle_hard_cap_ms(2500, true), 1600);
    assert_eq!(causal_settle_hard_cap_ms(1200, false), 750);

    let enter_batch: Vec<Action> = serde_json::from_value(json!([
        {"action": "press", "key": "Enter"},
        {"action": "wait", "ms": 900}
    ]))
    .unwrap();
    assert!(batch_has_post_input_debounce(&enter_batch, 1, 900));

    let click_batch: Vec<Action> = serde_json::from_value(json!([
        {"action": "click", "x": 200, "y": 200},
        {"action": "wait", "ms": 1200}
    ]))
    .unwrap();
    assert!(!batch_has_post_input_debounce(&click_batch, 1, 1200));

    assert!(is_transient_loading_text("搜索中..."));
    assert!(is_transient_loading_text("正在加载"));
    assert!(is_transient_loading_text("Loading results"));
    assert!(!is_transient_loading_text("搜索结果 20 条"));

    // 2. Simulate `3dfa1f95` (`type("打") + wait(1200)`):
    //    - Pre-action baseline is white (`255`);
    //    - During `t < 450ms` debounce, UI shows static `"搜索中"` (`200`);
    //    - At `~450ms`, `is_transient_loading` detects `"搜索中"` and triggers one `~350ms` extra beat;
    //    - After the extra beat (`~800ms <= 1200ms`), final stickers (`120`) are captured in the SAME turn!
    let pre_raw = Arc::new(xcap::image::RgbaImage::from_pixel(
        128,
        128,
        xcap::image::Rgba([255, 255, 255, 255]),
    ));
    let loading_raw = Arc::new(xcap::image::RgbaImage::from_pixel(
        128,
        128,
        xcap::image::Rgba([200, 200, 200, 255]),
    ));
    let stickers_raw = Arc::new(xcap::image::RgbaImage::from_pixel(
        128,
        128,
        xcap::image::Rgba([120, 120, 120, 255]),
    ));
    let sim_clock_ms = std::cell::Cell::new(120u64);
    let loading_ref = Arc::clone(&loading_raw);
    let stickers_ref = Arc::clone(&stickers_raw);
    let (final_img, rep, _) = sample_settled_causal_with_policy(
        || {
            let img = if sim_clock_ms.get() >= 700 {
                Arc::clone(&stickers_ref)
            } else {
                Arc::clone(&loading_ref)
            };
            Ok(CapturedFrame {
                image: img,
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&pre_raw),
        1200,
        Duration::from_millis(120),
        CausalSettlePolicy {
            post_input_debounce: true,
        },
        || true,
        || false,
        |img| img.get_pixel(0, 0)[0] == 200, // `"搜索中"` marker present on `loading_raw`
        |d| {
            sim_clock_ms.set(sim_clock_ms.get() + d.as_millis() as u64);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        final_img.get_pixel(0, 0)[0],
        120,
        "debounce + transient loading retry must capture rendered stickers instead of premature '搜索中': {rep}"
    );
    assert_eq!(rep["loadingRetried"], json!(true));
    assert!(sim_clock_ms.get() >= 750 && sim_clock_ms.get() <= 1200);

    // 3. Fast `activate` settle on already-visible windows caps total settle strictly `<= 450ms`!
    let mut vis_sleep = Duration::ZERO;
    let static_frame = Arc::new(xcap::image::RgbaImage::from_pixel(
        128,
        128,
        xcap::image::Rgba([40, 40, 40, 255]),
    ));
    let sf = Arc::clone(&static_frame);
    let (_, vis_rep, _) = sample_settled_progressive_bounded(
        || {
            Ok(CapturedFrame {
                image: Arc::clone(&sf),
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        None,
        &FAST_ACTIVATE_SETTLE_INTERVALS,
        3,
        Some(Duration::from_millis(FAST_ACTIVATE_VISIBLE_CAP_MS)),
        |d| {
            vis_sleep += d;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(vis_rep["status"], "settled");
    assert!(
        vis_sleep <= Duration::from_millis(FAST_ACTIVATE_VISIBLE_CAP_MS),
        "visible window activate settle sleep {vis_sleep:?} must stay <= {FAST_ACTIVATE_VISIBLE_CAP_MS}ms"
    );
}

#[test]
fn stale_window_id_appends_live_open_windows_summary_across_view_activate_and_act() {
    let formatted = format_closed_window_error(
        "程序窗口已关闭",
        Some(857060),
        &[
            LiveWindowRow {
                window_id: 912340,
                app: "微信".into(),
                title: "微信".into(),
                focused: true,
                minimized: false,
            },
            LiveWindowRow {
                window_id: 655900,
                app: "Notepad".into(),
                title: "notes.txt".into(),
                focused: false,
                minimized: true,
            },
        ],
    );
    assert!(formatted.contains("程序窗口已关闭（windowId=857060 已不存在）"));
    assert!(formatted.contains("当前打开窗口：["));
    assert!(formatted.contains("windowId:912340"));
    assert!(formatted.contains("app:\"微信\""));
    assert!(formatted.contains("focused:true"));

    #[cfg(windows)]
    {
        let stale_id = 0x7FFF_DEADu32;
        let act_activate_err = run(
            "stale-wid-test".into(),
            json!({ "operation": "activate", "windowId": stale_id }),
        )
        .unwrap_err();
        assert!(
            act_activate_err.contains("程序窗口已关闭")
                && act_activate_err.contains(&stale_id.to_string())
                && act_activate_err.contains("当前打开窗口"),
            "activate with stale windowId must include live open windows: {act_activate_err}"
        );

        let view_shot_err = run(
            "stale-wid-test".into(),
            json!({ "operation": "screenshot", "windowId": stale_id }),
        )
        .unwrap_err();
        assert!(
            view_shot_err.contains("程序窗口已关闭")
                && view_shot_err.contains(&stale_id.to_string())
                && view_shot_err.contains("当前打开窗口"),
            "jianlai_view(screenshot=true) with stale windowId must include live open windows: {view_shot_err}"
        );

        let view_els_err = run(
            "stale-wid-test".into(),
            json!({ "operation": "elements", "windowId": stale_id }),
        )
        .unwrap_err();
        assert!(
            view_els_err.contains("程序窗口已关闭")
                && view_els_err.contains(&stale_id.to_string())
                && view_els_err.contains("当前打开窗口"),
            "jianlai_view(screenshot=false) with stale windowId must include live open windows: {view_els_err}"
        );

        let act_res = run(
            "stale-wid-test".into(),
            json!({
                "operation": "act",
                "windowId": stale_id,
                "actions": [{ "action": "click", "x": 100, "y": 100 }]
            }),
        )
        .unwrap();
        assert_eq!(act_res["status"], "not_executed");
        let act_err = act_res["error"].as_str().unwrap_or_default();
        assert!(
            act_err.contains("程序窗口已关闭")
                && act_err.contains(&stale_id.to_string())
                && act_err.contains("当前打开窗口"),
            "jianlai_act with stale windowId must include live open windows: {act_err}"
        );
    }
}

#[test]
fn active_transition_folded_wait_and_spinner_loading_retry_plus_forensic_6d64() {
    use xcap::image::{Rgba, RgbaImage};

    // 1. Active-transition cap helper honors `<= 1500ms` caps and honors explicit multi-second waits up to `10_000ms`:
    assert_eq!(causal_settle_active_transition_cap_ms(600, false), 600);
    assert_eq!(causal_settle_active_transition_cap_ms(1000, false), 1000);
    assert_eq!(causal_settle_active_transition_cap_ms(1200, false), 1200);
    assert_eq!(causal_settle_active_transition_cap_ms(1450, false), 1450);
    assert_eq!(causal_settle_active_transition_cap_ms(2500, false), 2500);
    assert_eq!(causal_settle_active_transition_cap_ms(1500, true), 1500);
    assert_eq!(causal_settle_active_transition_cap_ms(2500, true), 2500);
    assert_eq!(causal_settle_active_transition_cap_ms(12_000, true), 10_000);

    // 2. Reproduce `6d64` L18 (`click(209, 304) + wait(1200)`):
    //    Popup is actively mid-close (`changedTiles > 0` across frames while `t < 620ms`) and
    //    paints the sent sticker bubble at `t >= 620ms`. Must NOT cut off at `560ms` / 2 samples —
    //    must continue sampling up to `min(1200, 1450)` and settle cleanly on the sent frame!
    let f_pre = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([255, 255, 255, 255])));
    let f_sent = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([90, 180, 90, 255])));
    let clock_l18 = std::cell::Cell::new(100u64);
    let l18_step = std::cell::Cell::new(0u8);
    let (img_l18, rep_l18, _) = sample_settled_causal_with_policy(
        || {
            let t = clock_l18.get();
            let img = if t < 620 {
                let v = 220u8.saturating_sub(l18_step.get().saturating_mul(25));
                l18_step.set(l18_step.get().saturating_add(1));
                Arc::new(RgbaImage::from_pixel(128, 128, Rgba([v, v, v, 255])))
            } else {
                Arc::clone(&f_sent)
            };
            Ok(CapturedFrame {
                image: img,
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        1200,
        Duration::from_millis(100),
        CausalSettlePolicy {
            post_input_debounce: false,
        },
        || true,
        || false,
        |_| false,
        |d| {
            clock_l18.set(clock_l18.get() + d.as_millis() as u64);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        img_l18.get_pixel(0, 0)[1],
        180,
        "active transition with foldedWaitMs=1200 must continue past 560ms and capture sent sticker: {rep_l18}"
    );
    assert_eq!(rep_l18["status"], "settled");
    let l18_samples = rep_l18["samples"].as_u64().unwrap();
    assert!(
        (4..=MAX_CAUSAL_SAMPLES as u64).contains(&l18_samples),
        "expected 4..=6 samples during active transition, got {rep_l18}"
    );
    assert!(
        clock_l18.get() > 620 && clock_l18.get() <= 1200,
        "expected transition settle in (620, 1200]ms, got {}ms ({rep_l18})",
        clock_l18.get()
    );

    // 3. Static frame (`changedTiles == 0`) with `foldedWaitMs = 1200` STILL early-exits immediately!
    let mut static_slept = Duration::ZERO;
    let f_static = Arc::clone(&f_sent);
    let (_, rep_static, _) = sample_settled_causal_with_policy(
        || {
            Ok(CapturedFrame {
                image: Arc::clone(&f_static),
                fresh: false,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        1200,
        Duration::ZERO,
        CausalSettlePolicy {
            post_input_debounce: false,
        },
        || true,
        || false,
        |_| false,
        |d| {
            static_slept += d;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(rep_static["status"], "settled");
    assert_eq!(rep_static["samples"], 2);
    assert!(
        static_slept <= Duration::from_millis(100),
        "static frame must still early-exit quickly (~93ms), slept {static_slept:?}"
    );

    // 4. Reproduce `6d64` L14 (`type("打") + wait(1500)`):
    //    An animating spinner causes `changedTiles = 4` on every sample through `1253ms`,
    //    while `"搜索中"` is visible until `1450ms`. Loading retry MUST fire even with small
    //    spinner `changedTiles > 0`, perform one bounded `~400ms` extra beat (<= `1850ms`),
    //    and capture the loaded stickers (`[60, 60, 200]`) in the SAME turn!
    let mk_spinner_frame = |phase: u8| -> Arc<RgbaImage> {
        let mut img = RgbaImage::from_pixel(128, 128, Rgba([245, 245, 245, 255]));
        // Mutate exactly 4 distinct 32×32 tiles (`[0..64, 0..64]`) simulating a spinner!
        for y in 0..64u32 {
            for x in 0..64u32 {
                img.put_pixel(x, y, Rgba([phase, phase, 200, 255]));
            }
        }
        Arc::new(img)
    };
    let f_loaded = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([60, 60, 200, 255])));
    let clock_l14 = std::cell::Cell::new(120u64);
    let spin_phase = std::cell::Cell::new(10u8);
    let (img_l14, rep_l14, _) = sample_settled_causal_with_policy(
        || {
            let t = clock_l14.get();
            if t >= 1500 {
                Ok(CapturedFrame {
                    image: Arc::clone(&f_loaded),
                    fresh: true,
                    dirty_rects: None,
                })
            } else {
                let p = spin_phase.get().wrapping_add(40);
                spin_phase.set(p);
                Ok(CapturedFrame {
                    image: mk_spinner_frame(p),
                    fresh: true,
                    dirty_rects: None,
                })
            }
        },
        None,
        &[],
        Some(&f_pre),
        1500,
        Duration::from_millis(120),
        CausalSettlePolicy {
            post_input_debounce: true,
        },
        || true,
        || false,
        |img| img.get_pixel(100, 100)[0] == 245, // `"搜索中"` active while spinner frames show
        |d| {
            clock_l14.set(clock_l14.get() + d.as_millis() as u64);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        rep_l14["loadingRetried"],
        json!(true),
        "spinner with changedTiles=4 and transient loading must trigger loading retry: {rep_l14}"
    );
    assert_eq!(
        img_l14.get_pixel(100, 100)[0],
        60,
        "bounded ~400ms loading retry must capture loaded sticker results in same turn: {rep_l14}"
    );
    assert!(
        clock_l14.get() <= 1850,
        "loading retry total elapsed must stay <= min(1500+350, 1900)=1850ms, got {}ms",
        clock_l14.get()
    );

    // 5. Explicit non-debounce `click + wait(1000)` (`foldedWaitMs >= 800`) also triggers loading retry:
    let clock_click_load = std::cell::Cell::new(0u64);
    let f_spin_static = mk_spinner_frame(90);
    let (img_cl, rep_cl, _) = sample_settled_causal_with_policy(
        || {
            let img = if clock_click_load.get() >= 350 {
                Arc::clone(&f_loaded)
            } else {
                Arc::clone(&f_spin_static)
            };
            Ok(CapturedFrame {
                image: img,
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        1000,
        Duration::ZERO,
        CausalSettlePolicy {
            post_input_debounce: false,
        },
        || true,
        || false,
        |img| img.get_pixel(100, 100)[0] == 245,
        |d| {
            clock_click_load.set(clock_click_load.get() + d.as_millis() as u64);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(rep_cl["loadingRetried"], json!(true));
    assert_eq!(img_cl.get_pixel(100, 100)[0], 60);

    // 6. `is_transient_loading_text` handles faint symbol garble without false-matching real phrases:
    assert!(is_transient_loading_text("0 搜 # 中"));
    assert!(!is_transient_loading_text("加油中"));
    assert!(!is_transient_loading_text("全部表情"));

    #[cfg(windows)]
    {
        // 7. `PendingShotElement::uia_role` extracts exact container & leaf role tokens:
        let mk_pending = |role_and_body: &str, key: Option<&str>| PendingShotElement {
            x: 200,
            y: 300,
            screen_x: 400,
            screen_y: 600,
            target_pid: Some(27028),
            rect: [172, 232, 437, 327],
            semantic: None,
            in_overlay: true,
            role_and_body: role_and_body.into(),
            summary_entry: key.map(|k| (k.into(), role_and_body.into(), String::new())),
        };
        assert_eq!(mk_pending("文档 \"表情搜索\"", Some("文档||表情搜索")).uia_role(), "文档");
        assert_eq!(mk_pending("窗格 \"MMUIRenderSubWindowHW\"", None).uia_role(), "窗格");
        assert_eq!(mk_pending("scroll bar \"Vertical\"", Some("scroll bar||Vertical")).uia_role(), "scroll bar");
        assert_eq!(mk_pending("按钮 \"确定\" [disabled]", None).uia_role(), "按钮");
        assert_eq!(mk_pending("图标(放大镜)", None).uia_role(), "");
        assert_eq!(mk_pending("ocr \"全部表情\"", None).uia_role(), "");

        // 8. Forensic transient-loading OCR check against `6d64` L14 (`d5383cce`) & L16 (`b0ee73ec`):
        let dir = std::path::Path::new(r"C:\Users\41406\.novadev\desktop-shots\b6d2131571950716");
        let path_l14 = dir.join("d5383cce-8a58-4a80-aa8f-6eb4343a0f04-monitor-65537.jpg");
        let path_l16 = dir.join("b0ee73ec-4959-4cf9-95d2-007617c4d927-monitor-65537.jpg");
        if path_l14.exists() && path_l16.exists() {
            let full_l14 = xcap::image::open(&path_l14).unwrap().to_rgba8();
            let pop_l14 = crop_rgba_fast(&full_l14, 169, 164, 443, 443);
            assert!(
                detect_crop_transient_loading_ocr(pop_l14, Duration::from_millis(220)),
                "L14 d5383cce popup ('搜索中') MUST trigger detect_crop_transient_loading_ocr"
            );

            let full_l16 = xcap::image::open(&path_l16).unwrap().to_rgba8();
            let pop_l16 = crop_rgba_fast(&full_l16, 169, 164, 443, 443);
            assert!(
                !detect_crop_transient_loading_ocr(pop_l16, Duration::from_millis(220)),
                "L16 b0ee73ec loaded sticker popup MUST NOT false-trigger transient loading"
            );
        }
    }
}

#[test]
fn j3_j5_j6_sparse_pane_ocr_occluded_auto_wgc_close_context_and_minted_scale() {
    // 1. J3: Sparse main content sub-rect detection ("1 `<input>` / top-bar + side-rail kills viewport OCR").
    let body = [0, 44, 1399, 778];
    let mut chrome_plus_sidebar = Vec::new();
    for i in 0..10u32 {
        chrome_plus_sidebar.push([20 + i * 90, 50, 80, 28]); // top browser toolbar (<= 20% height)
    }
    for i in 0..12u32 {
        chrome_plus_sidebar.push([16, 140 + i * 36, 200, 28]); // left nav rail + Search input (<= 25% width)
    }
    let sparse_pane = find_sparse_main_content_subrect(body, &chrome_plus_sidebar)
        .expect("sparse main content sub-rect must be detected");
    assert_eq!(sparse_pane[0], 216);
    assert_eq!(sparse_pane[1], 78);
    assert!(sparse_pane[2] >= 1100 && sparse_pane[3] >= 650);

    // When main pane already has >= 3 leaf UIA controls, returns None (0ms OCR overhead).
    let mut populated = chrome_plus_sidebar.clone();
    populated.push([420, 260, 120, 32]);
    populated.push([600, 260, 120, 32]);
    populated.push([780, 260, 120, 32]);
    assert_eq!(find_sparse_main_content_subrect(body, &populated), None);

    // 2. J5: `jianlai_view(windowId=...)` auto-enables WGC when unfocused or foreign-occluded,
    //    while respecting explicit `crop: false`, unoccluded foreground windows, and focused
    //    owned child popups (never treating regular same-app sibling windows as owned popups).
    assert!(should_auto_crop_window_view(None, Some(12454670), false, Some(3409506), false, false)); // foreign foreground
    assert!(should_auto_crop_window_view(None, Some(12454670), false, Some(12454670), false, true)); // self foreground, foreign-occluded
    assert!(!should_auto_crop_window_view(None, Some(12454670), false, Some(12454670), false, false)); // self foreground, unoccluded
    assert!(!should_auto_crop_window_view(None, Some(12454670), false, Some(5178498), true, false)); // owned child popup foreground, unoccluded
    assert!(should_auto_crop_window_view(None, Some(12454670), false, Some(5178498), true, true)); // owned child popup foreground, genuinely foreign-occluded
    assert!(should_auto_crop_window_view(None, Some(12454670), false, Some(9988776), false, false)); // same-app non-popup sibling window foreground
    assert!(should_auto_crop_window_view(None, Some(12454670), false, None, true, false)); // no foreground window -> never treated as active popup
    assert!(!should_auto_crop_window_view(None, Some(12454670), true, Some(3409506), false, true)); // background mode defers to bg WGC path
    assert!(!should_auto_crop_window_view(None, None, false, Some(3409506), false, true)); // desktop capture without windowId
    assert!(!should_auto_crop_window_view(Some(false), Some(12454670), false, Some(3409506), false, true)); // explicit crop: false
    assert!(should_auto_crop_window_view(Some(true), Some(12454670), false, Some(12454670), false, false)); // explicit crop: true
    assert!(should_auto_crop_window_view(Some(true), Some(12454670), false, Some(5178498), true, false)); // explicit crop: true overrides owned popup

    // Non-overlapping foreign topmost windows (e.g. taskbar / other monitor) do not count as occluding `wid`.
    assert!(!occluders_intersect_window_rect(
        &[(0, 1704, 2880, 1800)],
        Some((0, 0, 2880, 1704)),
    ));
    assert!(occluders_intersect_window_rect(
        &[(400, 300, 1200, 900)],
        Some((0, 0, 2880, 1704)),
    ));

    // Same-PID popup ownership guard rejects popups belonging to a sibling window while keeping multi-monitor ownerless popups.
    assert!(is_popup_matched_to_target_window(100, Some((0, 0, 800, 600)), (100, 100, 200, 150), Some(100), Some((0, 0, 800, 600)), false));
    assert!(is_popup_matched_to_target_window(100, Some((0, 0, 800, 600)), (100, 100, 200, 150), None, None, false));
    assert!(!is_popup_matched_to_target_window(100, Some((0, 0, 800, 600)), (100, 100, 200, 150), Some(200), Some((0, 0, 1200, 900)), true));
    assert!(!is_popup_matched_to_target_window(100, Some((0, 0, 800, 600)), (100, 100, 200, 150), Some(200), Some((0, 0, 1200, 900)), false));
    assert!(is_popup_matched_to_target_window(100, Some((0, 0, 800, 600)), (100, 100, 200, 150), Some(200), Some((1920, 0, 1920, 1080)), false));

    #[cfg(windows)]
    {
        // 3. J3: Image-pixel (`1x`) `contextualize_pending_close_elements` handles both OCR chips and editable inputs.
        let mut els = vec![
            PendingShotElement {
                x: 830,
                y: 327,
                screen_x: 1660,
                screen_y: 654,
                target_pid: Some(100),
                rect: [788, 315, 84, 24],
                semantic: None,
                in_overlay: true,
                role_and_body: "ocr \"United States\"".into(),
                summary_entry: None,
            },
            PendingShotElement {
                x: 883,
                y: 327,
                screen_x: 1766,
                screen_y: 654,
                target_pid: Some(100),
                rect: [876, 320, 14, 14],
                semantic: Some(SemanticMeta {
                    hwnd: 12454670,
                    runtime_id: vec![42, 58],
                    role: "图形".into(),
                    name: "close".into(),
                    automation_id: String::new(),
                    patterns: uia::PAT_INVOKE,
                    in_overlay: true,
                    disabled: false,
                    checked: None,
                    sort: None,
                    is_plain_button: true,
                }),
                in_overlay: true,
                role_and_body: "图形 \"close\"".into(),
                summary_entry: Some((
                    "图形||close".into(),
                    "图形 \"close\"".into(),
                    String::new(),
                )),
            },
        ];
        contextualize_pending_close_elements(&mut els);
        assert_eq!(els[1].role_and_body, "图形 \"close (in: United States)\"");
        assert_eq!(
            els[1].summary_entry.as_ref().unwrap().1,
            "图形 \"close (in: United States)\""
        );

        // 4. J6: `mint_uia_snapshot_with_geom` preserves `prev_snap`'s `shot.pixels` scale for BOTH
        //    matching `window-{hwnd}` (`1399x822`) and matching `monitor-*` (`1356x848` on `2880x1800`)!
        let prev_win_shot = Shot {
            image_id: "window-12454670".into(),
            surface: Surface {
                id: 12454670,
                pid: Some(34740),
                x: 0,
                y: 0,
                width: 2880,
                height: 1704,
            },
            pixels: (1399, 822),
            source_pixels: (2880, 1704),
            region: None,
            overlay: None,
            desktop_capture: false,
            wgc_window: Some(12454670),
            host_monitor_id: Some(65537),
        };
        let prev_snap = Snapshot {
            id: "snap-prev".into(),
            owner: "o1".into(),
            taken: Instant::now(),
            window: None,
            max_edge: 1600,
            foreground: Some((12454670, 34740)),
            shots: vec![prev_win_shot],
            invalidated: None,
            background: false,
            delivered: vec![],
            controls: vec![],
            overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
            primary_scroll: None,
            raw_resize_cache: vec![],
            last_elements_sig: None,
        last_disabled_buttons: None,
            last_focused: None,
        };
        let rep = uia::Report {
            items: vec![uia::Item {
                kind: windows::Win32::UI::Accessibility::UIA_ButtonControlTypeId,
                role: "按钮".into(),
                name: "Month".into(),
                automation_id: String::new(),
                rect: (1200, 740, 140, 56), // center (1270, 768) in 2880x1704 physical screen
                depth: 5,
                disabled: false,
                editable: false,
                checked: None,
                value: None,
                scroll: None,
                sort: None,
                in_overlay: false,
                owner_hwnd: 12454670,
                owner_pid: 34740,
                runtime_id: vec![42, 7],
                patterns: uia::PAT_INVOKE,
                is_plain_button: true,
            }],
            overlay: None,
            scroll: None,
            focused: None,
            truncated: false,
            truncated_by: None,
            visited: 10,
            elapsed_ms: 2,
        };
        let (minted, lines, _) = mint_uia_snapshot_with_geom(
            "o1",
            12454670,
            34740,
            (0, 0, 2880, 1704),
            Some(65537),
            false,
            &rep,
            Some(&prev_snap),
            &[],
        );
        assert_eq!(minted.shots[0].pixels, (1399, 822));
        // Scaled image coordinate (~617, 370), NOT raw 2880x1704 physical `(1270, 768)`!
        assert_eq!(minted.controls[0].x, 617);
        assert_eq!(minted.controls[0].y, 370);
        assert_eq!(minted.controls[0].screen_x, 1270);
        assert_eq!(minted.controls[0].screen_y, 768);
        assert!(lines[0].contains("@(617,370) screen=(1270,768)"), "line={}", lines[0]);
        // Round-trip `point(&minted.shots[0], 617, 370)` lands right back on `(1270, 768)` (±2px)!
        let (rt_x, rt_y) = point(&minted.shots[0], Some(617), Some(370)).unwrap();
        assert!((rt_x - 1270).abs() <= 2 && (rt_y - 768).abs() <= 2);

        // `apply_minted_elements_to_value` also keeps `items` & `coordinateSpace` unified in `image-pixels`!
        let req_el: Request = serde_json::from_value(json!({"operation": "elements"})).unwrap();
        let mut val_el = controls_from_report_with_occluders(12454670, None, &req_el, &rep, &[]).unwrap();
        let mut st_el = Some(prev_snap);
        apply_minted_elements_to_value(&mut val_el, false, minted, lines, None, &mut st_el);
        assert_eq!(val_el["coordinateSpace"], "image-pixels");
        assert_eq!(val_el["imageWidth"], 1399);
        assert_eq!(val_el["imageHeight"], 822);
        assert_eq!(val_el["items"][0]["center"]["x"], 617);
        assert_eq!(val_el["items"][0]["center"]["y"], 370);

        // 5. Live `match_uia_item_score` resolves contextual `"close (in: United States)"` accurately:
        //    full match (`+100`) > raw OCR-chip fallback (`+30`), while rejecting `"close (in: Canada)"` (`None`)!
        let mk_close = |name: &str| uia::Item {
            kind: windows::Win32::UI::Accessibility::UIA_ImageControlTypeId,
            role: "图形".into(),
            name: name.into(),
            automation_id: String::new(),
            rect: (880, 320, 16, 16),
            depth: 6,
            disabled: false,
            editable: false,
            checked: None,
            value: None,
            scroll: None,
            sort: None,
            in_overlay: true,
            owner_hwnd: 12454670,
            owner_pid: 34740,
            runtime_id: vec![],
            patterns: uia::PAT_INVOKE,
            is_plain_button: false,
        };
        let sel_ctx = TargetSelector {
            name: Some("close (in: United States)".into()),
            role: Some("图形".into()),
            automation_id: None,
            exact: Some(true),
        };
        let sc_exact_ctx = match_uia_item_score(&mk_close("close (in: United States)"), &sel_ctx).unwrap();
        let sc_raw_fallback = match_uia_item_score(&mk_close("close"), &sel_ctx).unwrap();
        assert!(sc_exact_ctx > sc_raw_fallback);
        assert_eq!(match_uia_item_score(&mk_close("close (in: Canada)"), &sel_ctx), None);
    }
}

#[test]
fn overflow_safe_rect_clipping_panic_location_hook_and_invalidation_errors() {
    // 1. `clip_item_rect_to_visible`: extreme i32::MIN / i32::MAX, vis_l > 0, inverted rects, multi-monitor negative coords.
    assert_eq!(clip_item_rect_to_visible((i32::MIN, i32::MIN, 200, 100), (10, 20, 1920, 1080)), None);
    assert_eq!(clip_item_rect_to_visible((i32::MAX, i32::MAX, 200, 100), (-1920, -1080, -1, -1)), None);
    assert_eq!(clip_item_rect_to_visible((100, 100, -50, -20), (0, 0, 1920, 1080)), None);
    assert_eq!(clip_item_rect_to_visible((100, 100, 50, 20), (500, 500, 100, 100)), None);
    assert_eq!(
        clip_item_rect_to_visible((-8, -8, 1936, 1056), (0, 0, 1920, 1040)),
        Some(((0, 0, 1920, 1040), (960, 520)))
    );
    assert_eq!(
        clip_item_rect_to_visible((-2000, -500, 400, 300), (-1920, -1080, 0, 0)),
        Some(((-1920, -500, 320, 300), (-1760, -350)))
    );
    assert_eq!(
        clip_item_rect_to_visible((i32::MAX - 100, i32::MAX - 80, 100, 80), (i32::MAX - 200, i32::MAX - 200, i32::MAX, i32::MAX)),
        Some(((i32::MAX - 100, i32::MAX - 80, 100, 80), (i32::MAX - 50, i32::MAX - 40)))
    );

    // 2. `find_sparse_main_content_subrect` and `contextualize_pending_close_elements` on extreme u32 coords.
    let _ = find_sparse_main_content_subrect([u32::MAX - 300, u32::MAX - 200, 300, 200], &[[u32::MAX - 10, u32::MAX - 10, 40, 40]]);
    let _ = find_sparse_main_content_subrect([u32::MAX, u32::MAX, u32::MAX, u32::MAX], &[]);
    #[cfg(windows)]
    {
        let mut extreme_els = vec![
            PendingShotElement {
                x: 10,
                y: 10,
                screen_x: i32::MIN,
                screen_y: i32::MIN,
                target_pid: Some(1),
                rect: [u32::MAX - 10, u32::MAX - 10, 20, 20],
                semantic: None,
                in_overlay: false,
                role_and_body: "ocr \"Chip\"".into(),
                summary_entry: None,
            },
            PendingShotElement {
                x: 10,
                y: 10,
                screen_x: i32::MAX,
                screen_y: i32::MAX,
                target_pid: Some(1),
                rect: [0, 0, 14, 14],
                semantic: None,
                in_overlay: false,
                role_and_body: "按钮 \"close\"".into(),
                summary_entry: Some(("按钮||close".into(), "按钮 \"close\"".into(), String::new())),
            },
        ];
        contextualize_pending_close_elements(&mut extreme_els);
    }

    // 3. `run_catching_panic` captures exact `file:line:col` via chained panic hook.
    let err_msg = run_catching_panic(|| -> Result<Value> {
        panic!("synthetic overflow sentinel");
    })
    .unwrap_err();
    assert!(err_msg.contains("tests.rs:"), "expected file:line:col in {err_msg}");
    assert!(err_msg.contains("synthetic overflow sentinel"), "expected payload in {err_msg}");

    // 4. Post-activate capture error explicitly mentions invalidated prior snapshot and fresh `jianlai_view`.
    let with_prior = format_post_activate_capture_error("boom", true);
    assert!(with_prior.contains("先前快照已失效"));
    assert!(with_prior.contains("jianlai_view"));
    let without_prior = format_post_activate_capture_error("boom", false);
    assert!(!without_prior.contains("先前快照已失效"));
    assert!(without_prior.contains("jianlai_view"));

    // 5. `observation_required` surfaces explicit `invalidationReason` when prior snapshot was invalidated.
    let owner = "test-invalidation-reason";
    let snap = Snapshot {
        id: "snap-inv-1".into(),
        owner: owner.into(),
        background: false,
        window: None,
        foreground: None,
        max_edge: 1280,
        taken: Instant::now(),
        invalidated: Some("窗口已激活，且上次截图失败：boom".into()),
        shots: vec![],
        controls: vec![],
        overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
        primary_scroll: None,
        delivered: vec![],
        raw_resize_cache: vec![],
        last_elements_sig: None,
        last_disabled_buttons: None,
        #[cfg(windows)]
        last_focused: None,
    };
    store_snapshot(owner, false, Some(snap));
    let res = run(
        owner.into(),
        json!({"operation": "act", "actions": [{"action": "click", "x": 10, "y": 10}]}),
    )
    .unwrap();
    store_snapshot(owner, false, None);
    assert_eq!(res["errorCode"], "observation_required");
    assert_eq!(res["invalidationReason"], "窗口已激活，且上次截图失败：boom");
    assert!(
        res["error"].as_str().unwrap_or_default().contains("窗口已激活，且上次截图失败：boom"),
        "error text must include explicit invalidation reason: {res}"
    );
}

#[test]
fn jianlai_333_ux_and_latency_fixes_browser_engagement_long_waits_rebind_zoom_and_verification() {
    use xcap::image::{Rgba, RgbaImage};

    // 1. Direct browser-client engagement geometry, owner isolation, and `clear_direct_browser_engagement`:
    let win_rect = (0, 0, 2880, 1800);
    // At 2.0x DPI, top chrome inset is `110 * 2.0 = 220px`: tabs/omnibox (`y=59`, `y=220`) stay unengaged;
    // client body (`y=221`, `y=594`) engages!
    assert!(!is_point_in_browser_client_area(1420, 59, win_rect, 2.0));
    assert!(!is_point_in_browser_client_area(1420, 220, win_rect, 2.0));
    assert!(is_point_in_browser_client_area(1420, 221, win_rect, 2.0));
    assert!(is_point_in_browser_client_area(1420, 594, win_rect, 2.0));
    assert!(!is_point_in_browser_client_area(2900, 594, win_rect, 2.0));
    assert!(is_native_browser_dialog_class("#32770"));
    assert!(!is_native_browser_dialog_class("Chrome_WidgetWin_1"));

    #[cfg(windows)]
    {
        let _conn = crate::browser::ext_ws::install_test_connected_uas(&[
            "Mozilla/5.0 Chrome/131.0.0.0 Safari/537.36",
        ]);
        let fake_hwnd = 0x3330_BEEFu32;
        clear_direct_browser_engagement("owner-jl");
        clear_direct_browser_engagement("owner-br");
        assert!(uia::should_prune_browser_document_for_hwnd(
            fake_hwnd,
            "chrome",
            "Analytics - Google Chrome"
        ));
        record_direct_browser_engagement("owner-jl", fake_hwnd);
        {
            let _scope = ActiveOwnerScope::enter(Some("owner-jl".into()));
            assert!(
                !uia::should_prune_browser_document_for_hwnd(
                    fake_hwnd,
                    "chrome",
                    "Analytics - Google Chrome"
                ),
                "engaged (owner, hwnd) must unlock browser UIA_Document"
            );
            assert!(should_run_client_body_ocr_for_hwnd(
                fake_hwnd,
                true,
                true,
                false,
                true,
                false,
                "chrome",
                "Analytics - Google Chrome",
                1
            ));
        }
        {
            // Other session (`owner-br`) on the same HWND keeps 0ms pruned mode!
            let _other_scope = ActiveOwnerScope::enter(Some("owner-br".into()));
            assert!(uia::should_prune_browser_document_for_hwnd(
                fake_hwnd,
                "chrome",
                "Analytics - Google Chrome"
            ));
        }
        clear_direct_browser_engagement("owner-jl");
        assert!(!is_browser_directly_engaged("owner-jl", fake_hwnd));
    }

    // 2. Browser Stop-Loading detection (`#50` `[7]` Stop `✕` at toolbar `(89, 59)` vs web body button):
    assert!(is_browser_stop_loading_name("停止"));
    assert!(is_browser_stop_loading_name("停止加载"));
    assert!(is_browser_stop_loading_name("Stop"));
    assert!(is_browser_stop_loading_name("Stop loading"));
    assert!(!is_browser_stop_loading_name("重新加载"));
    assert!(!is_browser_stop_loading_name("Reload"));
    #[cfg(windows)]
    {
        let mk_btn = |name: &str, y: i32, disabled: bool| uia::Item {
            kind: windows::Win32::UI::Accessibility::UIA_ButtonControlTypeId,
            role: "按钮".into(),
            name: name.into(),
            automation_id: String::new(),
            rect: (89, y, 28, 28),
            depth: 4,
            disabled,
            editable: false,
            checked: None,
            value: None,
            scroll: None,
            sort: None,
            in_overlay: false,
            owner_hwnd: 1,
            owner_pid: 1,
            runtime_id: vec![],
            patterns: 0,
            is_plain_button: true,
        };
        assert!(is_browser_stop_loading_item(&mk_btn("停止", 118, false), 0, 2.0));
        assert!(!is_browser_stop_loading_item(&mk_btn("停止", 118, true), 0, 2.0));
        // A "Stop" button deep inside the web document (`y=600`) must NOT look like browser navigation!
        assert!(!is_browser_stop_loading_item(&mk_btn("Stop", 600, false), 0, 2.0));
    }

    // 3. Multi-second trailing `wait(6000..9000)`:
    //    (a) `#50` navigation (`wait(9000)`): Stop button active until `3200ms`, new page renders at `3200ms`,
    //        settles cleanly after 2 quiet samples (~`3700ms`) instead of truncating at `1540ms`!
    let f_pre = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([240, 240, 240, 255])));
    let f_nav_mid = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([235, 235, 240, 255])));
    let f_asc_done = Arc::new(RgbaImage::from_pixel(128, 128, Rgba([30, 120, 210, 255])));
    let nav_clock = std::cell::Cell::new(100u64);
    let (img_nav, rep_nav, _) = sample_settled_causal_with_policy(
        || {
            let img = if nav_clock.get() >= 3200 {
                Arc::clone(&f_asc_done)
            } else {
                Arc::clone(&f_nav_mid)
            };
            Ok(CapturedFrame {
                image: img,
                fresh: true,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        9000,
        Duration::from_millis(100),
        CausalSettlePolicy {
            post_input_debounce: true,
        },
        || true,
        || false,
        |_img| nav_clock.get() < 3200, // Chrome Stop `✕` active until 3200ms
        |d| {
            nav_clock.set(nav_clock.get() + d.as_millis() as u64);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(img_nav.get_pixel(0, 0)[2], 210);
    assert_eq!(rep_nav["status"], "settled");
    assert_eq!(rep_nav["loadingRetried"], json!(true));
    assert!(
        nav_clock.get() >= 3600 && nav_clock.get() <= 4200,
        "wait(9000) must wait past 3200ms navigation and settle after 2 quiet samples (~3700ms), got {}ms: {rep_nav}",
        nav_clock.get()
    );

    //    (b) `#43` dead click (`!saw_change && !transient_loading`) on `wait(9000)` early-exits in `<= 2000ms`!
    let dead_clock = std::cell::Cell::new(0u64);
    let (_, rep_dead, _) = sample_settled_causal_with_policy(
        || {
            Ok(CapturedFrame {
                image: Arc::clone(&f_pre),
                fresh: false,
                dirty_rects: None,
            })
        },
        None,
        &[],
        Some(&f_pre),
        9000,
        Duration::ZERO,
        CausalSettlePolicy::default(),
        || true, // even with mouse click WinEvent, zero pixel change + zero loading early-exits!
        || false,
        |_| false,
        |d| {
            dead_clock.set(dead_clock.get() + d.as_millis() as u64);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(rep_dead["status"], "settled");
    assert!(
        dead_clock.get() <= 2000,
        "dead click with 0 screen change must early-exit <= 2000ms instead of hanging 9000ms, got {}ms",
        dead_clock.get()
    );

    // 4. Pure non-positional batch rebinding after `feedback="none"` (`#23->#24`, `#47->#48`):
    let base_shot = Shot {
        image_id: "monitor-1".into(),
        surface: Surface {
            id: 1,
            pid: None,
            x: 0,
            y: 0,
            width: 2880,
            height: 1800,
        },
        pixels: (1356, 848),
        source_pixels: (2880, 1800),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(1),
    };
    let mut action_inv_snap = Snapshot {
        id: "snap-after-fb-none".into(),
        owner: "owner-rebind".into(),
        taken: Instant::now(),
        window: None,
        max_edge: 1600,
        foreground: Some((0x55AA11, 4242)),
        shots: vec![base_shot.clone()],
        invalidated: Some("动作已执行，请先观察新画面，不重放输入".into()),
        background: false,
        delivered: vec![],
        controls: vec![],
        overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
        primary_scroll: None,
        raw_resize_cache: vec![],
        last_elements_sig: None,
        last_disabled_buttons: None,
        #[cfg(windows)]
        last_focused: None,
    };
    let kb_nav_batch: Vec<Action> = serde_json::from_value(json!([
        { "action": "press", "key": "Ctrl+L" },
        { "action": "wait", "ms": 250 },
        { "action": "type", "text": "https://example.com?order=asc", "submit": true },
        { "action": "wait", "ms": 4000 }
    ]))
    .unwrap();
    let mut req_sid = None;
    let (bound, rebound) = bind_input_snapshot_for_actions(
        &mut req_sid,
        Some(&action_inv_snap),
        "owner-rebind",
        false,
        &kb_nav_batch,
        Some(0x55AA11),
    );
    assert!(bound.is_some() && rebound);
    assert_eq!(req_sid.as_deref(), Some("snap-after-fb-none"));

    // Foreground HWND mismatch MUST reject rebinding:
    let mut req_mismatch = None;
    assert!(bind_input_snapshot_for_actions(
        &mut req_mismatch,
        Some(&action_inv_snap),
        "owner-rebind",
        false,
        &kb_nav_batch,
        Some(0x999999),
    )
    .0
    .is_none());

    // Positional `click(x, y)` or `type(x, y)` MUST reject rebinding (`observation_required`):
    let pos_batch: Vec<Action> = serde_json::from_value(json!([
        { "action": "click", "x": 323, "y": 313 }
    ]))
    .unwrap();
    let mut req_pos = None;
    assert!(bind_input_snapshot_for_actions(
        &mut req_pos,
        Some(&action_inv_snap),
        "owner-rebind",
        false,
        &pos_batch,
        Some(0x55AA11),
    )
    .0
    .is_none());

    // External browser invalidation (`"changed by browser"`) MUST reject rebinding:
    action_inv_snap.invalidated = Some("changed by browser".into());
    let mut req_ext = None;
    assert!(bind_input_snapshot_for_actions(
        &mut req_ext,
        Some(&action_inv_snap),
        "owner-rebind",
        false,
        &kb_nav_batch,
        Some(0x55AA11),
    )
    .0
    .is_none());

    // 5. `target="zoom"` `activeWindow` avoids bogus `[0, 0, 1385, 830]` bounds & reports `parentBounds`:
    let zoom_shot = Shot {
        image_id: "monitor-1-region-1000-480-600-120".into(),
        region: Some(Region {
            x: 1000,
            y: 480,
            width: 600,
            height: 120,
        }),
        pixels: (1385, 830),
        ..base_shot.clone()
    };
    let zoom_aw = build_active_window_json_with_parent(
        0x55AA11,
        "Google Chrome",
        "DataBrain - Google Chrome",
        (0, 0, 2880, 1720),
        &[zoom_shot],
        Some(&base_shot),
    )
    .expect("zoom shot intersecting foreground window must emit activeWindow");
    assert!(
        zoom_aw.get("bounds").is_none(),
        "zoom shot must never falsely report zoom dimensions as activeWindow.bounds: {zoom_aw}"
    );
    assert_eq!(zoom_aw["zoomClipped"], true);
    assert_eq!(zoom_aw["parentBounds"], json!([0, 0, 1356, 810]));

    // 6. `compute_act_verification` covers all 4 meaningful states:
    assert_eq!(
        compute_act_verification(
            &json!({
                "status": "executed",
                "completedActions": 1,
                "inputAttempted": true,
                "_allSemanticVerified": true,
                "semanticActions": [{ "verified": true }]
            }),
            None
        ),
        "semantic_verified"
    );
    assert_eq!(
        compute_act_verification(
            &json!({
                "status": "executed",
                "completedActions": 1,
                "inputAttempted": true,
                "delta": { "changed": true }
            }),
            None
        ),
        "screen_changed"
    );
    assert_eq!(
        compute_act_verification(
            &json!({
                "status": "executed",
                "completedActions": 1,
                "inputAttempted": true,
                "delta": { "changed": false }
            }),
            None
        ),
        "unchanged"
    );
    assert_eq!(
        compute_act_verification(
            &json!({
                "status": "executed",
                "completedActions": 1,
                "inputAttempted": true,
                "delta": { "changed": false }
            }),
            Some("none")
        ),
        "unverified"
    );

    // 7. Debug `2880x1800 -> 1356x848` downscale + JPEG save latency (<150ms even at `opt-level = 0`!):
    let tmp = tempfile::tempdir().unwrap();
    let src_4k = RgbaImage::from_pixel(2880, 1800, Rgba([42, 110, 200, 255]));
    let t_enc = Instant::now();
    let resized = downscale_rgba_ref_fast(&src_4k, 1356, 848);
    let mut entry = json!({ "desktopBounds": { "x": 0, "y": 0, "width": 2880, "height": 1800 } });
    let jpg_path = tmp.path().join("fast.jpg");
    let delivered = deliver_shot_jpeg_fast(
        &mut entry,
        None,
        Some("monitor-1".into()),
        Arc::new(resized.clone()),
        &resized,
        jpg_path.clone(),
        Some(0xABCD),
    )
    .unwrap()
    .expect("stream delivered");
    let resize_and_encode_ms = t_enc.elapsed().as_millis();
    assert!(
        resize_and_encode_ms < 180,
        "2880x1800 downscale + JPEG save should be fast (~15-40ms), got {resize_and_encode_ms}ms"
    );
    let decoded = xcap::image::open(&jpg_path).expect("saved JPEG must be valid and readable");
    assert_eq!((decoded.width(), decoded.height()), (1356, 848));

    let mut reused_entry = json!({ "desktopBounds": { "x": 0, "y": 0, "width": 2880, "height": 1800 } });
    let reused = deliver_shot_jpeg_fast(
        &mut reused_entry,
        Some(&delivered),
        Some("monitor-1".into()),
        Arc::new(resized.clone()),
        &resized,
        tmp.path().join("fast2.jpg"),
        Some(0xABCD),
    )
    .unwrap()
    .expect("reused stream delivered");
    assert_eq!(reused_entry["unchanged"], true);
    assert_eq!(reused.path, jpg_path);
    assert!(!tmp.path().join("fast2.jpg").exists(), "unchanged frame must reuse prior JPEG without writing duplicate file");
}

#[test]
fn foreground_click_and_type_route_to_physical_unless_explicitly_semantic() {
    assert!(!foreground_semantic_mode("click", "auto", false));
    assert!(!foreground_semantic_mode("click", "physical", false));
    assert!(foreground_semantic_mode("click", "semantic", false));
    // A real keyboard is what makes blur-commit fields behave like a person typing.
    assert!(!foreground_semantic_mode("type", "auto", false));
    assert!(foreground_semantic_mode("type", "semantic", false));
    assert!(foreground_semantic_mode("toggle", "auto", false));
    assert!(foreground_semantic_mode("select", "auto", false));
    assert!(foreground_semantic_mode("scroll", "auto", false));
    assert!(!foreground_semantic_mode("click", "semantic", true));
    assert!(!foreground_semantic_mode("type", "semantic", true));

    // A blocked step only stays `inputAttempted` when pre-dismiss really pressed the pointer.
    let mut blocked: Action = serde_json::from_value(json!({"action":"click","x":1,"y":1})).unwrap();
    block_click(&mut blocked, "target_still_disabled");
    assert!(!attempted_after_failed_step(false, &blocked));
    blocked.predismiss_note = Some("预收起弹层(1,1)".into());
    assert!(attempted_after_failed_step(false, &blocked));
    assert!(attempted_after_failed_step(true, &blocked));
}

#[test]
fn receipts_omit_routine_dispatched_clicks_and_keep_exceptions_and_readback() {
    let mut bare: Action = serde_json::from_value(json!({"action":"click","x":1,"y":1})).unwrap();
    bare.target_input = Some("pointer_dispatched");
    bare.evidence = Some("activation_unverified");
    let mut bound = bare.clone();
    bound.evidence = None;
    bound.detail = Some("h0:k50000/p01x/Confirm".into());
    bound.semantic_target = Some(SemanticMeta {
        hwnd: 1, runtime_id: vec![1, 69], role: "按钮".into(), name: "Confirm".into(),
        automation_id: String::new(), patterns: 1, in_overlay: false, disabled: false, checked: None, sort: None, is_plain_button: true,
    });
    // Pre-dismiss preparation is emitted factually without `activation_unverified` or opaque `detail`.
    let mut predismissed = bare.clone();
    predismissed.preparation = Some("overlay_predismissed");
    // Verified semantic readback keeps `evidence: "control_readback"`.
    let mut readback: Action = serde_json::from_value(json!({"action":"toggle","x":2,"y":2})).unwrap();
    record_semantic_input(&mut readback, "uia_toggle", true);
    // Unverified failure keeps `evidence` and `detail`.
    let mut failed: Action = serde_json::from_value(json!({"action":"click","x":3,"y":3})).unwrap();
    block_click(&mut failed, "physical_input_requested");
    failed.detail = Some("bg_requires_fg".into());

    let mut routine_only = json!({"completedActions":2});
    attach_action_receipts(&[bare.clone(), bound.clone()], 2, &mut routine_only);
    assert!(routine_only.get("actionReceipts").is_none(), "routine dispatched clicks omit receipts");

    let actions = [bare, bound, predismissed, readback, failed];
    let mut result = json!({"completedActions":4});
    attach_action_receipts(&actions, 4, &mut result);
    let rows = result["actionReceipts"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["index"], 2);
    assert_eq!(rows[0]["preparation"], "overlay_predismissed");
    assert_eq!(rows[0]["targetInput"], "pointer_dispatched");
    assert!(rows[0].get("evidence").is_none());
    assert!(rows[0].get("detail").is_none());
    assert_eq!(rows[1]["index"], 3);
    assert_eq!(rows[1]["evidence"], "control_readback");
    assert_eq!(rows[2]["index"], 4);
    assert_eq!(rows[2]["targetInput"], "not_dispatched");
    assert_eq!(rows[2]["evidence"], "physical_input_requested");
    assert_eq!(rows[2]["detail"], "bg_requires_fg");

    // `executed_notice` never echoes caller `notes` back into tool receipts.
    let long = "x".repeat(200);
    let click: Action = serde_json::from_value(json!({"action":"click","x":1,"y":1})).unwrap();
    assert_eq!(executed_notice(std::slice::from_ref(&click), 1, Some(&long)).as_deref(), Some("本批已执行：click(1,1)。"));
    assert_eq!(executed_notice(&[click], 1, Some("开筛选")).as_deref(), Some("本批已执行：click(1,1)。"));
}

#[test]
fn wait_until_inside_a_mixed_batch_still_reports_its_outcome() {
    let mut wait: Action = serde_json::from_value(json!({"action":"wait_until","condition":"screen_change"})).unwrap();
    wait.wait_report = Some(json!({"condition":"screen_change","matched":true,"elapsedMs":42}));
    let click: Action = serde_json::from_value(json!({"action":"click","x":9,"y":9})).unwrap();
    let mut result = json!({"completedActions":2});
    attach_action_receipts(&[wait, click], 2, &mut result);
    let waits = result["waitUntil"].as_array().unwrap();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0]["matched"], true);
    assert_eq!(waits[0]["elapsedMs"], 42);
    // A wait that never completed must not be reported as having matched.
    let mut pending: Action = serde_json::from_value(json!({"action":"wait_until","condition":"screen_change"})).unwrap();
    pending.wait_report = Some(json!({"condition":"screen_change","matched":false}));
    let mut none_done = json!({"completedActions":0});
    attach_action_receipts(&[pending], 0, &mut none_done);
    assert!(none_done.get("waitUntil").is_none());
}

#[test]
fn factual_enabled_actions_matches_by_runtime_id_or_nearby_name_never_som_id() {
    let mk_btn = |id: u32, name: &str, disabled: bool, rid: Vec<i32>, sx: i32, sy: i32| ControlTarget {
        id,
        image_id: "monitor-1".into(),
        x: sx / 2,
        y: sy / 2,
        screen_x: sx,
        screen_y: sy,
        target_pid: Some(1234),
        rect: [0, 0, 80, 28],
        semantic: Some(SemanticMeta {
            hwnd: 100,
            runtime_id: rid,
            role: "按钮".into(),
            name: name.into(),
            automation_id: String::new(),
            patterns: 1,
            in_overlay: false,
            disabled,
            checked: None,
            sort: None,
            is_plain_button: true,
        }),
    };
    let prev = collect_disabled_buttons(&[
        mk_btn(10, "Confirm", true, vec![42, 1], 688, 664),
        mk_btn(11, "Apply", true, vec![], 800, 664),
        mk_btn(12, "Far", true, vec![], 200, 200),
    ]);
    let curr = vec![
        // Matched by runtime_id even after moving >64px and renumbering SoM id:
        mk_btn(68, "Confirm", false, vec![42, 1], 900, 664),
        // Matched by normalized name within <=64px even with new SoM id:
        mk_btn(70, "  apply ", false, vec![], 840, 680),
        // Same SoM id (12) + same name, but >64px away without runtime_id -> MUST NOT match!
        mk_btn(12, "Far", false, vec![], 400, 200),
    ];
    let enabled = diff_enabled_actions(&prev, &curr);
    assert_eq!(enabled, vec!["[68] 按钮 \"Confirm\" @(450,332)", "[70] 按钮 \"apply\" @(420,340)"]);

    #[cfg(windows)]
    {
        let snap = Snapshot {
            id: "s2".into(),
            owner: "o".into(),
            taken: Instant::now(),
            window: Some(100),
            max_edge: 1600,
            foreground: Some((100, 1)),
            shots: vec![],
            invalidated: None,
            background: false,
            delivered: vec![],
            controls: curr,
            overlay_outside: None,
        overlay_is_non_confirm_popover: false,
        overlay_rect: None,
            primary_scroll: None,
            raw_resize_cache: vec![],
            last_elements_sig: None,
            last_disabled_buttons: Some((100, vec![])),
            last_focused: None,
        };
        // `completed == 0` or unchanged snapshot id or mismatched hwnd emits nothing:
        let mut r_noop = json!({});
        attach_act_enabled_actions(&mut r_noop, 0, "s1", Some(&(100, prev.clone())), Some(&snap));
        attach_act_enabled_actions(&mut r_noop, 1, "s2", Some(&(100, prev.clone())), Some(&snap));
        attach_act_enabled_actions(&mut r_noop, 1, "s1", Some(&(999, prev.clone())), Some(&snap));
        assert!(r_noop.get("delta").is_none());
        assert!(r_noop.get("executedNotice").is_none());
        assert!(r_noop.get("pendingApply").is_none());

        let mut r_act = json!({ "delta": { "changed": false } });
        attach_act_enabled_actions(&mut r_act, 1, "s1", Some(&(100, prev.clone())), Some(&snap));
        assert_eq!(r_act["delta"]["changed"], json!(true));
        assert_eq!(r_act["delta"]["enabledActions"].as_array().unwrap().len(), 2);
        let notice_bare = r_act["executedNotice"].as_str().expect("executedNotice set when absent");
        assert!(notice_bare.starts_with("新变为可用：") && notice_bare.ends_with('。'), "{notice_bare}");
        assert!(!notice_bare.contains("待提交提醒") && !notice_bare.contains("请先点击"));
        assert!(r_act.get("pendingApply").is_none());

        // Preserves existing `executedNotice` + user `notes` and is idempotent on repeat calls.
        let base_notice = "本批已执行：click(324,313)。你为这次操作写的意图：选择US";
        let mut r_notes = json!({ "executedNotice": base_notice });
        attach_act_enabled_actions(&mut r_notes, 1, "s1", Some(&(100, prev.clone())), Some(&snap));
        let once = r_notes["executedNotice"].as_str().unwrap().to_string();
        assert!(once.starts_with(base_notice), "must preserve notes: {once}");
        assert!(once.contains(" 新变为可用："), "must append neutral clause: {once}");
        attach_act_enabled_actions(&mut r_notes, 1, "s1", Some(&(100, prev)), Some(&snap));
        assert_eq!(r_notes["executedNotice"].as_str().unwrap(), once, "must be idempotent");
    }
}

#[test]
fn dxgi_cached_frame_reuse_and_scroll_settle_behavior() {
    use xcap::image::{Rgba, RgbaImage};
    let frame_a = Arc::new(RgbaImage::from_pixel(64, 64, Rgba([10, 10, 10, 255])));
    let frame_b = Arc::new(RgbaImage::from_pixel(64, 64, Rgba([20, 20, 20, 255])));
    let edge = Some((199264, 12080));
    let nova = Some((327792, 16744));

    // EV[05] guard: stale DXGI cache rejected on cold snap, fg change, require_fresh, or mismatched Arc.
    assert!(!can_reuse_dxgi_cached_frame(true, edge, edge, edge, Some(&frame_a), &frame_a));
    assert!(!can_reuse_dxgi_cached_frame(false, None, edge, edge, None, &frame_a));
    assert!(!can_reuse_dxgi_cached_frame(false, nova, edge, edge, Some(&frame_a), &frame_a));
    assert!(!can_reuse_dxgi_cached_frame(false, edge, edge, nova, Some(&frame_a), &frame_a));
    assert!(!can_reuse_dxgi_cached_frame(false, edge, edge, edge, Some(&frame_a), &frame_b));
    assert!(can_reuse_dxgi_cached_frame(false, edge, edge, edge, Some(&frame_a), &frame_a));

    // Scroll settle: (a) instant scroll exits early at samples=2; (b) smooth scroll waits until settled.
    let mk_px = |v: u8| Arc::new(RgbaImage::from_pixel(64, 64, Rgba([v, v, v, 255])));
    let pre = mk_px(0);
    let instant_seq = [mk_px(100), mk_px(100)];
    let mut idx = 0usize;
    let (_, rep_fast, _) = sample_settled_progressive_bounded(
        || {
            let img = Arc::clone(&instant_seq[idx.min(instant_seq.len() - 1)]);
            idx += 1;
            Ok(CapturedFrame { image: img, fresh: true, dirty_rects: None })
        },
        None,
        &[],
        Some(&pre),
        &SCROLL_SETTLE_INTERVALS,
        SCROLL_SETTLE_MAX_SAMPLES,
        Some(Duration::from_millis(SCROLL_SETTLE_SAMPLE_CAP_MS)),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(rep_fast["status"], json!("settled"));
    assert_eq!(rep_fast["samples"], json!(2));

    let smooth_seq = [mk_px(20), mk_px(40), mk_px(60), mk_px(60)];
    let mut sidx = 0usize;
    let (_, rep_smooth, _) = sample_settled_progressive_bounded(
        || {
            let img = Arc::clone(&smooth_seq[sidx.min(smooth_seq.len() - 1)]);
            sidx += 1;
            Ok(CapturedFrame { image: img, fresh: true, dirty_rects: None })
        },
        None,
        &[],
        Some(&pre),
        &SCROLL_SETTLE_INTERVALS,
        SCROLL_SETTLE_MAX_SAMPLES,
        Some(Duration::from_millis(SCROLL_SETTLE_SAMPLE_CAP_MS)),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(rep_smooth["status"], json!("settled"));
    assert_eq!(rep_smooth["samples"], json!(4));

    // Micro motion: a caret blink / tiny dot keeps `3–4` tiles changing on every sample. Two in a row is not
    // a reason to burn the whole cap, so it settles before the cap instead of reporting `timed_out`.
    // Micro motion: a caret blink / tiny dot keeps a few tiles changing on every sample. Two in a row is not
    // a reason to burn the whole cap, so it settles before the cap instead of reporting `timed_out`. The frame
    // must be real-screen sized (a 64px fixture can repaint entirely within one tile).
    fn tiles_at(tiles: &[u32]) -> Arc<RgbaImage> {
        let mut img = RgbaImage::from_pixel(360, 360, Rgba([200, 200, 200, 255]));
        for &t in tiles {
            // One pixel per 32px tile, so N listed tiles == N changed tiles.
            *img.get_pixel_mut((t % 11) * 32, (t / 11) * 32) = Rgba([0, 0, 0, 255]);
        }
        Arc::new(img)
    }
    // Two disjoint 2-tile sets: alternating them changes exactly 4 tiles every sample.
    let (fa, fb) = (tiles_at(&[0, 1]), tiles_at(&[2, 3]));
    let micro_seq = [Arc::clone(&fa), Arc::clone(&fb), Arc::clone(&fa), Arc::clone(&fb), Arc::clone(&fa)];
    let micro_pre = Arc::clone(&fb);
    let mut midx = 0usize;
    let (_, rep_micro, _) = sample_settled_progressive_bounded(
        || {
            let img = Arc::clone(&micro_seq[midx.min(micro_seq.len() - 1)]);
            midx += 1;
            Ok(CapturedFrame { image: img, fresh: true, dirty_rects: None })
        },
        None, &[], Some(&micro_pre), &SETTLE_INTERVALS, SETTLE_MAX_SAMPLES,
        Some(Duration::from_millis(1100)),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(rep_micro["status"], json!("settled"));
    assert_eq!(rep_micro["microMotion"], json!(true));
    assert!(rep_micro["elapsedMs"].as_u64().unwrap() < 1100, "must not burn the whole cap");

    // Retained zoom / overlay / handoff-dedup invariants.
    let scroll_batch: Vec<Action> = serde_json::from_value(json!([{"action": "scroll", "delta": 5}])).unwrap();
    assert!(should_settle_after(&scroll_batch, 1) && is_scroll_only_settle(&scroll_batch, 1));
    assert!(!should_emit_item_scroll_badge((100, 100, 96, 36), 40.0));
    assert!(should_emit_item_scroll_badge((100, 100, 400, 300), 45.0));

    clear_direct_browser_engagement("owner-dedup-a");
    let t0 = Instant::now();
    assert!(should_emit_browser_handoff_hint_once("owner-dedup-a", 0x7788, t0));
    assert!(!should_emit_browser_handoff_hint_once("owner-dedup-a", 0x7788, t0 + Duration::from_secs(60)));
    assert!(should_emit_browser_handoff_hint_once("owner-dedup-a", 0x7788, t0 + Duration::from_secs(301)));
    clear_direct_browser_engagement("owner-dedup-a");
}

#[test]
fn jpeg_encoding_preserves_rb_channels_sta_safe_and_fast() {
    use xcap::image::{Rgba, RgbaImage};
    let tmp = tempfile::tempdir().unwrap();
    #[cfg(all(windows, debug_assertions))]
    {
        let pure_red = RgbaImage::from_pixel(64, 64, Rgba([255, 0, 0, 255]));
        let pure_blue = RgbaImage::from_pixel(64, 64, Rgba([0, 0, 255, 255]));
        // Verify WinRT WIC encoder succeeds even when caller thread is COM STA (zero deadlock!)
        // and preserves R/B channels with explicit ImageQuality = 0.85.
        let red_path = tmp.path().join("sta_red.jpg");
        let blue_path = tmp.path().join("sta_blue.jpg");
        let bench_path = tmp.path().join("bench_1356x848.jpg");
        let (rp_clone, bp_clone) = (red_path.clone(), blue_path.clone());
        std::thread::spawn(move || {
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
            let sta_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            try_save_rgba_jpeg_winrt(&pure_red, &rp_clone).expect("STA-safe red WIC JPEG");
            try_save_rgba_jpeg_winrt(&pure_blue, &bp_clone).expect("STA-safe blue WIC JPEG");
            if sta_ok {
                unsafe { CoUninitialize() };
            }
        })
        .join()
        .unwrap();
        let rp = xcap::image::open(&red_path).unwrap().to_rgb8().get_pixel(32, 32).0;
        assert!(rp[0] > 220 && rp[1] < 40 && rp[2] < 40, "red channel mismatch: {rp:?}");
        let bp = xcap::image::open(&blue_path).unwrap().to_rgb8().get_pixel(32, 32).0;
        assert!(bp[2] > 220 && bp[1] < 40 && bp[0] < 40, "blue channel mismatch: {bp:?}");

        // Warm + measure realistic 1356x848 frame encoding latency.
        let mut hd = RgbaImage::new(1356, 848);
        for (x, y, p) in hd.enumerate_pixels_mut() {
            *p = Rgba([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8, 255]);
        }
        try_save_rgba_jpeg_winrt(&hd, &bench_path).expect("warmup 1356x848 WIC JPEG");
        let t0 = Instant::now();
        try_save_rgba_jpeg_winrt(&hd, &bench_path).expect("bench 1356x848 WIC JPEG");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("[bench] winrt_wic_jpeg_1356x848_q85 = {elapsed_ms:.2} ms ({} bytes)", std::fs::metadata(&bench_path).unwrap().len());
        assert!(elapsed_ms < 200.0, "debug WIC JPEG regressed: {elapsed_ms:.2}ms");
    }

    let delivered_red = tmp.path().join("deliver_red.jpg");
    let red_img = RgbaImage::from_pixel(64, 64, Rgba([255, 0, 0, 255]));
    let mut entry = json!({ "desktopBounds": { "x": 0, "y": 0, "width": 64, "height": 64 } });
    deliver_shot_jpeg_fast(&mut entry, None, Some("monitor-red".into()), Arc::new(red_img.clone()), &red_img, delivered_red.clone(), Some(1))
        .unwrap()
        .expect("red delivered");
    let dp = xcap::image::open(&delivered_red).unwrap().to_rgb8().get_pixel(32, 32).0;
    assert!(dp[0] > 220 && dp[1] < 40 && dp[2] < 40, "deliver red mismatch: {dp:?}");
}

#[test]
fn accuracy_speed_settle_disabled_merge_ocr_gate_and_browser_nav_engagement() {
    use xcap::image::{Rgba, RgbaImage};

    // 1. Static frame early-exits immediately (`samples=2`, short sleep), while active CSS fade
    //    on a short `wait(350)` keeps sampling past `350ms` up to `TRAILING_WAIT_ACTIVE_MIN_CAP_MS`.
    let pre = Arc::new(RgbaImage::from_pixel(96, 96, Rgba([240, 240, 240, 255])));
    let final_open = Arc::new(RgbaImage::from_pixel(96, 96, Rgba([40, 120, 220, 255])));
    let mut static_slept = Duration::ZERO;
    let (_, rep_static, _) = sample_settled_causal_checked(
        || Ok(CapturedFrame { image: Arc::clone(&final_open), fresh: true, dirty_rects: None }),
        None,
        &[],
        Some(&pre),
        700,
        Duration::ZERO,
        || true,
        || false,
        |d| { static_slept += d; Ok(()) },
    )
    .unwrap();
    assert_eq!(rep_static["status"], "settled");
    assert_eq!(rep_static["samples"], 2);
    assert!(static_slept < Duration::from_millis(120), "quiet frame slept {static_slept:?}");

    let fade_clock = std::cell::Cell::new(0u64);
    let fade_step = std::cell::Cell::new(0u8);
    let (fade_img, rep_fade, _) = sample_settled_causal_checked(
        || {
            let t = fade_clock.get();
            if t < 400 {
                let v = 220u8.saturating_sub(fade_step.get().saturating_mul(35));
                fade_step.set(fade_step.get().saturating_add(1));
                Ok(CapturedFrame {
                    image: Arc::new(RgbaImage::from_pixel(96, 96, Rgba([v, v, v, 255]))),
                    fresh: true,
                    dirty_rects: None,
                })
            } else {
                Ok(CapturedFrame { image: Arc::clone(&final_open), fresh: true, dirty_rects: None })
            }
        },
        None,
        &[],
        Some(&pre),
        350,
        Duration::ZERO,
        || true,
        || false,
        |d| { fade_clock.set(fade_clock.get().saturating_add(d.as_millis() as u64)); Ok(()) },
    )
    .unwrap();
    assert_eq!(fade_img.as_ref(), final_open.as_ref(), "short wait(350) must finish active fade");
    assert_eq!(rep_fade["status"], "settled");
    assert!(fade_clock.get() >= 400 && fade_clock.get() <= TRAILING_WAIT_ACTIVE_MIN_CAP_MS);

    // Trailing-scroll batch (`click + scroll`, `click + scroll + wait`) receives smooth-scroll settle;
    // `scroll + click` does not.
    let parse = |v: Value| serde_json::from_value::<Vec<Action>>(v).unwrap();
    let click_scroll = parse(json!([{"action":"click","x":10,"y":10},{"action":"scroll","delta":6}]));
    assert!(is_scroll_only_settle(&click_scroll, 2));
    let click_scroll_wait = parse(json!([
        {"action":"click","x":10,"y":10},
        {"action":"scroll","delta":6},
        {"action":"wait","ms":200}
    ]));
    assert!(is_scroll_only_settle(&click_scroll_wait, 3));
    let scroll_click = parse(json!([{"action":"scroll","delta":6},{"action":"click","x":10,"y":10}]));
    assert!(!is_scroll_only_settle(&scroll_click, 2));

    // Post-settle UIA cache invalidation triggers on changed/timed_out/loadingRetried frames only.
    assert!(!should_invalidate_uia_after_settle(&json!({"status":"settled","changedTiles":0}), false));
    assert!(should_invalidate_uia_after_settle(&json!({"status":"settled","changedTiles":0}), true));
    assert!(should_invalidate_uia_after_settle(&json!({"status":"settled","changedTiles":3}), false));
    assert!(should_invalidate_uia_after_settle(&json!({"status":"timed_out","changedTiles":0}), false));
    assert!(should_invalidate_uia_after_settle(&json!({"status":"settled","changedTiles":0,"loadingRetried":true}), false));

    // 2. Truncated UIA preserves unseen `last_disabled_buttons` so `delta.enabledActions` still fires
    //    when `Confirm` later appears enabled (`EV[27] -> EV[29] -> EV[31]`).
    let mk_btn = |id: u32, name: &str, rid: Vec<i32>, disabled: bool, x: i32, y: i32| ControlTarget {
        id,
        image_id: "monitor-1".into(),
        x,
        y,
        screen_x: x * 2,
        screen_y: y * 2,
        target_pid: Some(100),
        rect: [x as u32, y as u32, 80, 32],
        semantic: Some(SemanticMeta {
            hwnd: 0x1234,
            runtime_id: rid,
            role: "按钮".into(),
            name: name.into(),
            automation_id: String::new(),
            patterns: 1,
            in_overlay: false,
            disabled,
            checked: None,
            sort: None,
            is_plain_button: true,
        }),
    };
    let ev27 = vec![mk_btn(80, "Confirm", vec![1, 80], true, 600, 745)];
    let d27 = merge_disabled_buttons(None, &ev27, false);
    assert_eq!(d27.len(), 1);
    let ev29_truncated = vec![mk_btn(10, "Reset", vec![1, 10], false, 500, 200)];
    let d29 = merge_disabled_buttons(Some(&d27), &ev29_truncated, true);
    assert_eq!(d29.len(), 1, "unseen disabled Confirm must survive truncated UIA scan");
    let ev31_enabled = vec![mk_btn(80, "Confirm", vec![1, 80], false, 600, 745)];
    let enabled = diff_enabled_actions(&d29, &ev31_enabled);
    assert_eq!(enabled, vec!["[80] 按钮 \"Confirm\" @(600,745)"]);
    // Once re-observed enabled, drop even when EV[31] is itself truncated (no duplicate notification).
    assert!(merge_disabled_buttons(Some(&d29), &ev31_enabled, true).is_empty());
    // Full non-truncated scan without Confirm drops it cleanly.
    assert!(merge_disabled_buttons(Some(&d27), &ev29_truncated, false).is_empty());

    // 3. Rich-UIA browser client viewport skips sparse-pane OCR fallback while sparse UIA & non-browser stay on.
    #[cfg(windows)]
    {
        assert!(!should_run_sparse_pane_fallback("chrome", 50));
        assert!(!should_run_sparse_pane_fallback("msedge", 78));
        assert!(should_run_sparse_pane_fallback("chrome", 49));
        assert!(should_run_sparse_pane_fallback("msedge", 18));
        assert!(should_run_sparse_pane_fallback("Weixin", 90));
        let hint = format_scroll_hint(34.6, 42.1);
        assert_eq!(hint, "scroll 35% (view 42%, ↓more)");
        assert!(hint.len() <= 40);
    }

    // 4. Browser keyboard navigation engages direct browser UIA for the first post-load frame.
    for nav_json in [
        json!({"action":"press","key":"Ctrl+T"}),
        json!({"action":"press","key":"ctrl + l"}),
        json!({"action":"press","key":"Alt+D"}),
        json!({"action":"press","key":"Enter"}),
        json!({"action":"press","key":"F5"}),
        json!({"action":"press","key":"Ctrl+R"}),
        json!({"action":"type","text":"https://example.com","submit":true}),
    ] {
        let a: Action = serde_json::from_value(nav_json.clone()).unwrap();
        assert!(action_engages_browser_navigation(&a), "expected nav engagement for {nav_json}");
    }
    for non_nav_json in [
        json!({"action":"press","key":"Escape"}),
        json!({"action":"press","key":"Tab"}),
        json!({"action":"type","text":"hello"}),
        json!({"action":"click","x":100,"y":50}),
    ] {
        let a: Action = serde_json::from_value(non_nav_json.clone()).unwrap();
        assert!(!action_engages_browser_navigation(&a), "unexpected nav engagement for {non_nav_json}");
    }
}

#[test]
fn overlay_kind_receipts_hint_and_popup_icon_threshold() {
    assert!(is_non_confirm_popover_overlay("popover", false));
    assert!(is_non_confirm_popover_overlay("menu", false));
    assert!(is_non_confirm_popover_overlay("listbox", false));
    assert!(!is_non_confirm_popover_overlay("popover", true));
    assert!(!is_non_confirm_popover_overlay("dialog", false));

    // Honest `executed_notice` and `not_dispatched` receipts.
    let mut click_confirm: Action = serde_json::from_value(json!({"action":"click","x":330,"y":313})).unwrap();
    click_confirm.predismiss_note = Some("预收起弹层(120,400)".into());
    let n1 = executed_notice(&[click_confirm.clone()], 1, None).unwrap();
    assert!(n1.contains("预收起弹层(120,400)、click(330,313)"), "n1={n1}");
    click_confirm.preparation = Some("overlay_predismissed");
    block_click(&mut click_confirm, "target_still_disabled");
    let scroll: Action = serde_json::from_value(json!({"action":"scroll","delta":1})).unwrap();
    let actions = [click_confirm, scroll];
    let mut result = json!({"completedActions":0});
    attach_action_receipts(&actions, 0, &mut result);
    assert_eq!(result["actionReceipts"].as_array().unwrap().len(), 1);
    assert_eq!(result["actionReceipts"][0]["targetInput"], "not_dispatched");
    assert_eq!(result["actionReceipts"][0]["evidence"], "target_still_disabled");
    assert!(result["executedNotice"].as_str().unwrap().contains("后续步骤未执行"));
    assert!(executed_notice(&actions, 0, None).is_none());

    // Chrome-aligned concise 1-line `overlay.hint` + popup icon fallback threshold (`>= 4` skips).
    let hint = overlay_action_hint(false);
    assert!(hint.contains("dismiss") && hint.contains("空白处") && !hint.contains("@("), "hint={hint}");
    assert_eq!(overlay_action_hint_with_outside(false, None), hint);
    let with_pt = overlay_action_hint_with_outside(false, Some((920, 410)));
    assert!(
        with_pt.contains("dismiss") && with_pt.contains("@(920,410)") && with_pt.contains("空白处"),
        "with_pt={with_pt}"
    );
    assert_eq!(overlay_action_hint_with_outside(true, Some((920, 410))), overlay_action_hint(true));
    assert_eq!(overlay_action_hint_with_outside(true, None), overlay_action_hint(true));
    assert!(should_run_popup_icon_fallback(0));
    assert!(should_run_popup_icon_fallback(3));
    assert!(!should_run_popup_icon_fallback(4));
    assert!(!should_run_popup_icon_fallback(12));
}

#[test]
fn scroll_in_place_and_semantic_timeout_fallback_guard() {
    let win = (100, 50, 1200, 800);
    // Safely inside body -> scroll right in place without jumping cursor to center.
    assert!(should_scroll_in_place((400, 300), win));
    assert!(should_scroll_in_place((1200, 750), win));
    // Titlebar / tab strip (top inset clamped to 100px for h=800) -> move to scroll target.
    assert!(!should_scroll_in_place((400, 80), win));
    // Near left/right/bottom resize border -> move to scroll target.
    assert!(!should_scroll_in_place((110, 400), win));
    assert!(!should_scroll_in_place((1290, 400), win));
    assert!(!should_scroll_in_place((400, 840), win));
    // Outside window or tiny degenerate rect -> false.
    assert!(!should_scroll_in_place((50, 400), win));
    assert!(!should_scroll_in_place((10, 10), (0, 0, 20, 20)));

    // Non-idempotent `toggle`/`click` MUST NOT replay physical input after in-flight worker timeout/disconnect.
    assert!(!should_fallback_semantic_to_physical("toggle", "auto", "UIA 语义直调超时（260ms）"));
    assert!(!should_fallback_semantic_to_physical("click", "auto", "UIA 语义直调超时（260ms）"));
    assert!(!should_fallback_semantic_to_physical("toggle", "auto", "UIA 语义通道断开"));
    // Pre-execution schedule timeout or missing pattern cleanly falls back in `auto` mode.
    assert!(should_fallback_semantic_to_physical("toggle", "auto", "语义动作排程超时"));
    assert!(should_fallback_semantic_to_physical("toggle", "auto", "control_lacks_semantic_pattern"));
    assert!(should_fallback_semantic_to_physical("scroll", "auto", "UIA 语义直调超时（260ms）"));
    assert!(should_fallback_semantic_to_physical("select", "auto", "SelectionItemPattern 回读未选中"));
    // Explicit `mode="semantic"` and cancellation never fall back.
    assert!(!should_fallback_semantic_to_physical("toggle", "semantic", "control_lacks_semantic_pattern"));
    assert!(!should_fallback_semantic_to_physical("scroll", "auto", CANCELLED));
}

#[test]
fn compute_elements_diff_disambiguates_duplicate_sibling_keys() {
    let prev = vec![
        ElementSummary { key: "edit:Select date".into(), label: "edit \"Select date\"".into(), state: "val=\"2026-01-01\"".into() },
        ElementSummary { key: "edit:Select date".into(), label: "edit \"Select date\"".into(), state: "val=\"2026-01-31\"".into() },
        ElementSummary { key: "btn:apply".into(), label: "button \"Apply\"".into(), state: "enabled".into() },
    ];
    // Re-observing the same two sibling "Select date" controls with distinct values must NEVER fake-diff.
    let mut same_dates_other_changed = prev.clone();
    same_dates_other_changed[2].state = "disabled".into();
    let diff = compute_elements_diff(&prev, &same_dates_other_changed).expect("button change");
    assert!(!diff.contains("Select date"), "duplicate keys must not fake-diff: {diff}");
    assert!(diff.contains("~ button \"Apply\" (enabled -> disabled)"), "{diff}");

    // Changing only the second sibling reports exactly one diff entry.
    let mut second_changed = prev.clone();
    second_changed[1].state = "val=\"2026-02-01\"".into();
    let diff2 = compute_elements_diff(&prev, &second_changed).expect("second date changed");
    assert_eq!(diff2.lines().count(), 1, "{diff2}");
    assert!(diff2.contains("2026-01-31 -> val=\"2026-02-01\"") || diff2.contains("2026-02-01"), "{diff2}");
}

#[test]
fn mid_batch_focus_shift_allows_intentional_switches_and_blocks_foreign_hijack() {
    assert!(!step_allows_unbounded_focus_shift("click", None));
    assert!(!step_allows_unbounded_focus_shift("double_click", None));
    assert!(!step_allows_unbounded_focus_shift("toggle", None));
    assert!(!step_allows_unbounded_focus_shift("select", None));
    assert!(step_allows_unbounded_focus_shift("press", None));
    assert!(step_allows_unbounded_focus_shift("dismiss", None));
    assert!(step_allows_unbounded_focus_shift("type", Some(true)));
    assert!(!step_allows_unbounded_focus_shift("type", Some(false)));
    assert!(!step_allows_unbounded_focus_shift("scroll", None));

    // `[press("Win"), type("notepad")]` / `dismiss` / `type(submit=true)` / taskbar click (no concrete target window).
    assert!(!should_abort_mid_batch_focus_shift(Some((1, 100)), Some((2, 200)), None, true, true));
    // `[click(winB), wait(300), type("x")]`: new foreground matches clicked HWND or PID -> allowed.
    assert!(!should_abort_mid_batch_focus_shift(Some((1, 100)), Some((2, 200)), Some((2, 200)), false, true));
    assert!(!should_abort_mid_batch_focus_shift(Some((1, 100)), Some((4, 200)), Some((2, 200)), false, true));
    // `[click(notepad), (wait), type("secret")]` hijacked by unrelated 3rd-party popup (WeChat PID 300) -> MUST abort!
    assert!(should_abort_mid_batch_focus_shift(Some((1, 100)), Some((9, 300)), Some((2, 200)), false, true));
    assert!(should_abort_mid_batch_focus_shift(Some((2, 200)), Some((9, 300)), Some((2, 200)), false, true));
    // Even if `unbounded_shift_allowed` were true, a concrete mismatched `clicked_window` still aborts.
    assert!(should_abort_mid_batch_focus_shift(Some((1, 100)), Some((9, 300)), Some((2, 200)), true, true));
    // Same-PID popup/dialog (e.g. autocomplete/modal) during `click` or `type(submit=false)` is allowed.
    assert!(!should_abort_mid_batch_focus_shift(Some((1, 100)), Some((3, 100)), Some((1, 100)), false, true));
    assert!(!should_abort_mid_batch_focus_shift(Some((1, 100)), Some((3, 100)), None, false, true));
    // No upcoming bare keyboard input never aborts.
    assert!(!should_abort_mid_batch_focus_shift(Some((1, 100)), Some((9, 300)), Some((2, 200)), false, false));
    assert!(!should_abort_mid_batch_focus_shift(Some((1, 100)), Some((2, 200)), None, false, false));
    // Unexpected foreign-PID focus hijack during `scroll`/`type(submit=false)` before bare keyboard aborts.
    assert!(should_abort_mid_batch_focus_shift(Some((1, 100)), Some((2, 200)), None, false, true));
}

#[cfg(windows)]
#[test]
fn point_target_policy_formats_display_coords_and_allows_transparent_self_overlay() {
    // Transparent/capture-excluded self HUD overlay passes through safely.
    assert!(privilege::evaluate_point_target_policy_with_owner(
        438, 837, 999, 999, 999, true, None, false, "NovaHud", "Nova",
    ).is_ok());
    // Solid self window reports the supplied coordinates (image-pixels when passed via display_xy).
    let err = privilege::evaluate_point_target_policy_with_owner(
        438, 837, 999, 999, 999, false, None, false, "NovaMain", "Nova",
    ).unwrap_err();
    assert!(err.contains("(438,837)"), "err={err}");
}

#[test]
fn pick_observe_window_target_disambiguates_same_pid_owned_popups() {
    let mk = |id: u32, pid: u32, app: &str, title: &str| {
        json!({
            "windowId": id,
            "pid": pid,
            "app": app,
            "title": title,
            "minimized": false,
            "width": 1200,
            "height": 800,
        })
    };
    let chrome_main = mk(3344902, 35244, "Google Chrome", "Dashboard - Google Chrome");
    let chrome_bubble = mk(2883698, 35244, "Google Chrome", "要恢复页面吗？");
    let chrome_toast = mk(2883700, 35244, "Google Chrome", "Permission prompt");
    let chrome_peer_same_pid = mk(3344999, 35244, "Google Chrome", "Settings - Google Chrome");
    let chrome_other_pid = mk(4444001, 48120, "Google Chrome", "Profile 2 - Google Chrome");
    let notepad_title_hit = mk(5555001, 9001, "记事本", "Google Chrome notes.txt - 记事本");
    let is_aux = |id: u32| matches!(id, 2883698 | 2883700);

    // 1. Single match -> always picks it (even if it is a standalone popup/dialog).
    assert_eq!(pick_observe_window_target(&[&chrome_main], "google chrome", is_aux), Some(3344902));
    assert_eq!(pick_observe_window_target(&[&chrome_bubble], "恢复", is_aux), Some(2883698));
    assert_eq!(pick_observe_window_target(&[], "google chrome", is_aux), None);

    // 2. Same-PID 1 unowned primary + 1+ owned/auxiliary popups -> picks the primary window.
    assert_eq!(
        pick_observe_window_target(&[&chrome_bubble, &chrome_main], "google chrome", is_aux),
        Some(3344902)
    );
    assert_eq!(
        pick_observe_window_target(&[&chrome_bubble, &chrome_main, &chrome_toast], "google chrome", is_aux),
        Some(3344902)
    );
    // Still disambiguates when an unrelated app also matches `query` only by document title.
    assert_eq!(
        pick_observe_window_target(&[&chrome_bubble, &chrome_main, &notepad_title_hit], "google chrome", is_aux),
        Some(3344902)
    );
    // Same-PID all-auxiliary (0 primary windows visible) -> returns `None` without guessing.
    assert_eq!(
        pick_observe_window_target(&[&chrome_bubble, &chrome_toast], "google chrome", is_aux),
        None
    );

    // 3. Same-PID >= 2 unowned peer main windows -> returns `None` (never guesses).
    assert_eq!(
        pick_observe_window_target(&[&chrome_main, &chrome_peer_same_pid], "google chrome", is_aux),
        None
    );
    assert_eq!(
        pick_observe_window_target(&[&chrome_main, &chrome_bubble, &chrome_peer_same_pid], "google chrome", is_aux),
        None
    );

    // 4. Different-PID matches -> returns `None` (even when one window is auxiliary).
    assert_eq!(
        pick_observe_window_target(&[&chrome_main, &chrome_other_pid], "google chrome", is_aux),
        None
    );
    assert_eq!(
        pick_observe_window_target(&[&chrome_bubble, &chrome_other_pid], "google chrome", is_aux),
        None
    );
    // Title-only cross-PID collision -> returns `None`.
    assert_eq!(
        pick_observe_window_target(&[&chrome_main, &notepad_title_hit], "dashboard", is_aux),
        None
    );
    // Title-only same-PID match (1 primary + 1 owned dialog sharing query in title) -> picks primary.
    let doc_main = mk(7001, 7700, "Editor", "report.docx - Editor");
    let doc_dialog = mk(7002, 7700, "Editor", "Save report.docx?");
    assert_eq!(
        pick_observe_window_target(&[&doc_dialog, &doc_main], "report", |id| id == 7002),
        Some(7001)
    );
}

#[test]
fn shot_control_screen_rects_and_bare_dismiss_popup_gate() {
    let shot = Shot {
        image_id: "monitor-1".into(),
        surface: Surface { id: 1, pid: None, x: 0, y: 0, width: 1920, height: 1080 },
        pixels: (1600, 900),
        source_pixels: (1920, 1080),
        region: None,
        overlay: None,
        desktop_capture: true,
        wgc_window: None,
        host_monitor_id: Some(1),
    };
    let controls = vec![
        ControlTarget {
            id: 1,
            image_id: "monitor-1".into(),
            x: 640,
            y: 360,
            screen_x: 768,
            screen_y: 432,
            target_pid: Some(100),
            rect: [600, 340, 80, 40],
            semantic: None,
        },
        // Different imageId is ignored.
        ControlTarget {
            id: 2,
            image_id: "monitor-2".into(),
            x: 100,
            y: 100,
            screen_x: 100,
            screen_y: 100,
            target_pid: Some(100),
            rect: [80, 80, 40, 40],
            semantic: None,
        },
    ];
    assert_eq!(shot_control_screen_rects(&shot, &controls), vec![(720, 408, 96, 48)]);

    // Allows outside probing on non-confirm popovers (including when a floating popup HWND exists
    // above the focused host window), while blocking menu mode, focused popups, and double-probes.
    assert!(should_probe_bare_dismiss_outside(1001, false, false, false, true));
    assert!(!should_probe_bare_dismiss_outside(0, false, false, false, true));
    assert!(!should_probe_bare_dismiss_outside(1001, true, false, false, true));
    assert!(!should_probe_bare_dismiss_outside(1001, false, true, false, true));
    assert!(!should_probe_bare_dismiss_outside(1001, false, false, true, true));
    assert!(!should_probe_bare_dismiss_outside(1001, false, false, false, false));
}

#[cfg(windows)]
#[test]
fn outside_point_interleaving_exclusions_and_passive_layout_root_threshold() {
    let win = (0, 0, 1440, 900);
    let ov = (400, 260, 420, 320);

    // 1. First 12 candidates interleave near-overlay margins AND far viewport gutters/edges.
    let cands = uia::compute_outside_point_candidates_excluding_rects(win, ov, &[], &[]);
    let head12 = &cands[..cands.len().min(12)];
    assert!(head12.iter().any(|&(x, _)| x >= 1400), "expected far-right margin in head12: {head12:?}");
    assert!(head12.iter().any(|&(x, _)| x <= 24), "expected far-left margin in head12: {head12:?}");
    assert!(head12.iter().any(|&(_, y)| y >= 820), "expected far-bottom margin in head12: {head12:?}");
    assert!(head12.iter().any(|&(x, _)| x == 372 || x == 848), "expected near side margin in head12: {head12:?}");

    // 2. Known control rects (4px pad) and separate popup rects (6px pad) are excluded cleanly.
    let ctrl_on_near_left = (350, 400, 44, 40); // covers (372, 420)
    let popup_on_far_right = (1390, 380, 44, 80); // covers (1416, 420)
    let filtered = uia::compute_outside_point_candidates_excluding_rects(
        win,
        ov,
        &[popup_on_far_right],
        &[ctrl_on_near_left],
    );
    assert!(!filtered.contains(&(372, 420)), "control rect should be excluded: {filtered:?}");
    assert!(!filtered.contains(&(1416, 420)), "popup rect should be excluded: {filtered:?}");
    assert!(uia::point_excluded_by_rects((1384, 420), &[popup_on_far_right], 6));
    assert!(!uia::point_excluded_by_rects((1383, 420), &[popup_on_far_right], 6));

    // 3. `is_passive_layout_root_props`: accepts nameless passive Group/Custom >= 10% host area
    //    (even with delegated `PAT_INVOKE`), rejects < 10%, named nodes, interactive roles/patterns.
    let host = (0, 0, 1000, 1000); // area = 1_000_000
    assert!(uia::is_passive_layout_root_props(true, uia::PAT_INVOKE, "", "", (0, 100, 500, 200), host)); // exact 10%
    assert!(uia::is_passive_layout_root_props(true, uia::PAT_INVOKE, "  ", "region", (0, 100, 400, 300), host)); // 12%
    assert!(!uia::is_passive_layout_root_props(true, uia::PAT_INVOKE, "", "", (0, 100, 499, 200), host)); // 9.98% < 10%
    assert!(!uia::is_passive_layout_root_props(true, uia::PAT_INVOKE, "Card", "", (0, 100, 600, 600), host)); // named
    assert!(!uia::is_passive_layout_root_props(true, uia::PAT_INVOKE, "", "button", (0, 100, 600, 600), host)); // interactive role
    assert!(!uia::is_passive_layout_root_props(true, uia::PAT_SELECT, "", "", (0, 100, 600, 600), host)); // stateful pattern
    assert!(!uia::is_passive_layout_root_props(false, uia::PAT_INVOKE, "", "", (0, 100, 600, 600), host)); // not Group/Custom
}
