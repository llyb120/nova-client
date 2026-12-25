//! Direct native CDP WebSocket engine for Headless Chrome (zero extension overhead!).
//! Manages the headless Chrome lifecycle, multiplexed CDP WebSocket, event-driven navigation
//! waits, virtual cursor execution, iframe mapping, and live Page.startScreencast sidebar frames.
use crate::browser::protocol::{
    key_char_text, key_spec, normalized_url, runtime_hash, stamped_page_runtime,
    upload_files_with_allowlist, RawActResult, RawView, Step, StepTarget, TabInfo, ViewOptions,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

const RETRY_AFTER: Duration = Duration::from_secs(15);
const TABS_PER_SESSION: usize = 6;
const IDLE_RECLAIM: Duration = Duration::from_secs(15 * 60);
const COOKIE_RESYNC_AFTER: Duration = Duration::from_secs(60);
const COOKIE_RETRY_AFTER_ERR: Duration = Duration::from_secs(10);
const COOKIE_COLD_SYNC_BUDGET: Duration = Duration::from_secs(8);
const COOKIE_NAV_SYNC_BUDGET: Duration = Duration::from_secs(4);
const COOKIE_BG_SYNC_BUDGET: Duration = Duration::from_secs(6);
const COOKIE_IMPORT_CHUNK: usize = 500;
const STORAGE_RESYNC_AFTER: Duration = Duration::from_secs(300);
const DEVTOOLS_LIMIT: usize = 500;
const XHR_META_LIMIT: usize = 100;
const NET_IN_FLIGHT_TTL: Duration = Duration::from_secs(15);
const MAX_ACTIVE_SCREENCASTS: usize = 4;
const CDP_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const CDP_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const CDP_TIMEOUTS_BEFORE_PROBE: u32 = 2;

#[derive(Clone)]
struct InFlightXhr {
    started_at: Instant,
    frame_id: Option<String>,
    session_id: Option<String>,
}

fn prune_in_flight_xhr(meta: &mut SessionMeta) -> usize {
    meta.in_flight_xhr.retain(|_, info| info.started_at.elapsed() <= NET_IN_FLIGHT_TTL);
    meta.in_flight_xhr.len()
}

fn clear_in_flight_for_frame(meta: &mut SessionMeta, frame_id: Option<&str>, session_id: Option<&str>) -> bool {
    let before = meta.in_flight_xhr.len();
    meta.in_flight_xhr.retain(|_, info| {
        let match_fid = frame_id.is_some_and(|f| info.frame_id.as_deref() == Some(f));
        let match_sid = session_id.is_some_and(|s| info.session_id.as_deref() == Some(s));
        !(match_fid || match_sid)
    });
    meta.in_flight_xhr.len() != before
}
/// 1500x760 = 1.14M pixels (< 1.15M vision cap and <= 1568 max edge): wide desktop layout
/// without collapsing BI/admin sidebars AND zero software downscale on every headless frame!
const HEADLESS_WINDOW_WIDTH: u32 = 1500;
const HEADLESS_WINDOW_HEIGHT: u32 = 760;
const DIALOG_INTERRUPTED: &str = "__NOVA_DIALOG_INTERRUPTED__";
const EV_OPENED: &str = "headless:opened";
pub(crate) const EV_FRAME: &str = "headless:frame";
/// Chrome 130+ enables HTTPS-Upgrades / HTTPS-First by default on fresh/headless profiles,
/// which rewrites HTTP-only intranet sites to HTTPS and fails with ERR_BLOCKED_BY_CLIENT.
const HEADLESS_DISABLED_FEATURES: &str =
    "HttpsUpgrades,HttpsFirstBalancedModeAutoEnable,HttpsFirstModeV2ForTypicallySecureUsers,HttpsFirstModeV2ForEngagedSites";

#[derive(Clone, Debug)]
struct TargetEntry {
    target_id: String,
    tag: String,
    title: String,
    url: String,
    opener_id: Option<String>,
    created_at: Instant,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
struct FrameRoute {
    frame_id: String,
    session_id: Option<String>,
    parent_chain: Vec<(String, Option<String>)>, // (child_frame_id, parent_session_id)
    url: String,
    title: String,
}

#[derive(Default)]
struct DevtoolsLog {
    since: i64,
    console: VecDeque<Value>,
    network: HashMap<String, Value>,
    network_order: VecDeque<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
struct AxRoute {
    backend_node_id: i64,
    x: f64,
    y: f64,
    rect: [f64; 4],
    role: String,
    name: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LastPointerTarget {
    is_click: bool,
    id: Option<u32>,
    x: f64,
    y: f64,
    nav_seq: u64,
}

fn is_interactive_step(step: &Step) -> bool {
    matches!(
        step,
        Step::Click { .. }
            | Step::Type { .. }
            | Step::Hover { .. }
            | Step::Drag { .. }
            | Step::Scroll { .. }
            | Step::Press { .. }
            | Step::Dismiss
            | Step::Dialog { .. }
            | Step::Upload { .. }
    )
}

fn trailing_wait_start_index(steps: &[Step], will_observe: bool) -> Option<usize> {
    if !will_observe || steps.len() < 2 {
        return None;
    }
    let mut start = steps.len();
    while start > 0 && matches!(steps[start - 1], Step::Wait { .. }) {
        start -= 1;
    }
    if start == 0 || start >= steps.len() {
        return None;
    }
    steps[..start].iter().any(is_interactive_step).then_some(start)
}

fn same_pointer_target(
    last: Option<LastPointerTarget>,
    loading: bool,
    cur_nav_seq: u64,
    cur_id: Option<u32>,
    cur_pt: Option<(f64, f64)>,
) -> bool {
    let Some(last) = last else {
        return false;
    };
    if loading || last.nav_seq != cur_nav_seq {
        return false;
    }
    if let (Some(lid), Some(cid)) = (last.id, cur_id) {
        if lid == cid {
            return cur_pt.is_none_or(|(cx, cy)| (cx - last.x).hypot(cy - last.y) <= 24.0);
        }
    }
    cur_pt.is_some_and(|(cx, cy)| (cx - last.x).hypot(cy - last.y) <= 4.0)
}

const DISMISS_POLL_TIMEOUT: Duration = Duration::from_millis(240);
const DISMISS_POLL_INITIAL_MS: u64 = 15;
pub(crate) const DISMISS_RECONCILED_LOG: &str = "dismissed overlay (settled after transition)";

/// Strip empty `#` or plain in-page anchor fragments while preserving hash-routed SPA URLs
/// (e.g. `#/list`, `#!/home`, `#tab?a=1`, `#view=grid`).
fn strip_url_hash(url: &str) -> &str {
    match url.split_once('#') {
        Some((base, frag)) if !frag.contains(['/', '!', '?', '=']) => base,
        _ => url,
    }
}

struct PendingDismiss {
    action_idx: usize,
    initial_ov: Value,
}

fn reconcile_trailing_dismiss(
    pending: Option<&PendingDismiss>,
    actions_log: &mut [String],
    dismissed_outcome: &mut Option<bool>,
    post_overlay: Option<&Value>,
) -> bool {
    let Some(p) = pending else {
        return false;
    };
    let Some(entry) = actions_log.get_mut(p.action_idx) else {
        return false;
    };
    if !entry.contains("(dismissed: false)") {
        return false;
    }
    let cur_ov = match post_overlay {
        Some(ov) => json!({
            "open": true,
            "kind": ov.get("kind").cloned().unwrap_or(Value::Null),
            "rect": ov.get("rect").cloned().unwrap_or(Value::Null),
        }),
        None => json!({ "open": false }),
    };
    if is_target_overlay_closed(&p.initial_ov, &cur_ov) {
        *entry = DISMISS_RECONCILED_LOG.to_string();
        *dismissed_outcome = Some(true);
        return true;
    }
    false
}

fn is_target_overlay_closed(initial_ov: &Value, cur_ov: &Value) -> bool {
    if cur_ov["open"] != true {
        return true;
    }
    if initial_ov["open"] != true {
        return false;
    }
    if let (Some(ar), Some(br)) = (
        initial_ov["rect"].as_array().filter(|a| a.len() == 4),
        cur_ov["rect"].as_array().filter(|a| a.len() == 4),
    ) {
        if let (Some(ak), Some(bk)) = (initial_ov["kind"].as_str(), cur_ov["kind"].as_str()) {
            if !ak.is_empty() && !bk.is_empty() && ak != bk {
                return true;
            }
        }
        let (ax, ay, aw, ah) = (
            ar[0].as_f64().unwrap_or(0.0),
            ar[1].as_f64().unwrap_or(0.0),
            ar[2].as_f64().unwrap_or(0.0),
            ar[3].as_f64().unwrap_or(0.0),
        );
        let (bx, by, bw, bh) = (
            br[0].as_f64().unwrap_or(0.0),
            br[1].as_f64().unwrap_or(0.0),
            br[2].as_f64().unwrap_or(0.0),
            br[3].as_f64().unwrap_or(0.0),
        );
        let dw = (bw - aw).abs();
        let dh = (bh - ah).abs();
        let dc = ((bx + bw * 0.5) - (ax + aw * 0.5)).hypot((by + bh * 0.5) - (ay + ah * 0.5));
        if dw > (aw * 0.35).max(48.0) || dh > (ah * 0.35).max(48.0) || dc > (aw.min(ah) * 0.6).max(80.0) {
            return true;
        }
    }
    false
}

fn ax_node_id_key(v: &Value) -> Option<String> {
    v.as_str()
        .map(String::from)
        .or_else(|| v.as_i64().map(|n| n.to_string()))
}

fn ax_node_has_hidden_prop(node: &Value) -> bool {
    let Some(props) = node["properties"].as_array() else {
        return false;
    };
    props.iter().any(|p| {
        matches!(p["name"].as_str(), Some("hidden" | "hiddenRoot"))
            && p["value"]["value"].as_bool() == Some(true)
    })
}

fn collect_hidden_ax_node_ids(nodes: &[Value]) -> HashSet<String> {
    let mut parent_by_id: HashMap<String, Option<String>> = HashMap::with_capacity(nodes.len());
    let mut direct_hidden: HashSet<String> = HashSet::new();
    for node in nodes {
        let Some(nid) = ax_node_id_key(&node["nodeId"]) else {
            continue;
        };
        if ax_node_has_hidden_prop(node) {
            direct_hidden.insert(nid.clone());
        }
        parent_by_id.insert(nid, ax_node_id_key(&node["parentId"]));
    }
    if direct_hidden.is_empty() {
        return direct_hidden;
    }
    let mut out = direct_hidden.clone();
    for nid in parent_by_id.keys() {
        if out.contains(nid) {
            continue;
        }
        let mut cur = parent_by_id.get(nid).and_then(Option::as_deref);
        let mut hops = 0usize;
        while let Some(pid) = cur {
            if hops >= 64 {
                break;
            }
            hops += 1;
            if out.contains(pid) {
                out.insert(nid.clone());
                break;
            }
            cur = parent_by_id.get(pid).and_then(Option::as_deref);
        }
    }
    out
}

fn split_url_base(raw_url: &str) -> &str {
    raw_url.split(['?', '#']).next().unwrap_or(raw_url)
}

fn is_low_signal_network_beacon(entry: &Value) -> bool {
    if entry["status"].as_i64() == Some(204) {
        return true;
    }
    matches!(entry["type"].as_str(), Some("Ping" | "Beacon"))
}

fn is_options_preflight(entry: &Value) -> bool {
    entry["method"]
        .as_str()
        .is_some_and(|m| m.eq_ignore_ascii_case("OPTIONS"))
}

fn pick_network_sample_urls(all_net: &[&Value]) -> Vec<Value> {
    let mut samples: Vec<Value> = all_net
        .iter()
        .rev()
        .filter(|e| {
            matches!(e["type"].as_str(), Some("Fetch" | "XHR"))
                && !is_low_signal_network_beacon(e)
                && !is_options_preflight(e)
        })
        .take(6)
        .filter_map(|e| e["url"].as_str().map(|s| json!(s)))
        .collect();
    if samples.is_empty() {
        samples = all_net
            .iter()
            .rev()
            .filter(|e| matches!(e["type"].as_str(), Some("Fetch" | "XHR")))
            .take(6)
            .filter_map(|e| e["url"].as_str().map(|s| json!(s)))
            .collect();
    }
    samples.reverse();
    samples
}

fn tail_cloned_values(list: &[&Value], max: usize) -> Vec<Value> {
    let start = list.len().saturating_sub(max);
    list[start..].iter().map(|v| (*v).clone()).collect()
}

pub(crate) fn filter_and_rank_network_entries(
    all_net: &[&Value],
    query: Option<&str>,
    level: Option<&str>,
    limit: usize,
) -> Value {
    let limit = limit.max(1);
    let q = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let level_ok = |e: &Value| -> bool {
        level.is_none_or(|lvl| {
            e["level"].as_str() == Some(lvl)
                || (lvl == "error" && (e["failed"] == true || e["status"].as_i64().is_some_and(|s| s >= 400)))
        })
    };
    let matched: Vec<&Value> = all_net
        .iter()
        .copied()
        .filter(|e| {
            level_ok(e)
                && q.as_ref().is_none_or(|qv| {
                    e["text"].as_str().is_some_and(|s| s.to_lowercase().contains(qv))
                        || e["url"].as_str().is_some_and(|s| s.to_lowercase().contains(qv))
                })
        })
        .collect();
    let Some(qv) = q.as_deref() else {
        return json!({
            "total": matched.len(),
            "items": tail_cloned_values(&matched, limit),
        });
    };
    if matched.is_empty() {
        let mut net_obj = json!({ "total": 0, "items": [] });
        if !all_net.is_empty() {
            net_obj["unfilteredTotal"] = json!(all_net.len());
            let samples = pick_network_sample_urls(all_net);
            if !samples.is_empty() {
                net_obj["sampleUrls"] = json!(samples);
            }
        }
        return net_obj;
    }

    let is_base_hit = |e: &Value| -> bool {
        e["text"].as_str().is_some_and(|s| s.to_lowercase().contains(qv))
            || e["url"]
                .as_str()
                .is_some_and(|s| split_url_base(s).to_lowercase().contains(qv))
    };

    // Tier 0: origin+pathname match, non-204/beacon, non-OPTIONS (highest signal)
    // Tier 1: origin+pathname match, 204/beacon, non-OPTIONS (e.g. REST DELETE -> 204)
    // Tier 2: query/hash-only match, non-204/beacon, non-OPTIONS (e.g. /graphql?op=chart -> 200)
    // Tier 3: OPTIONS preflights and query/hash-only 204/beacon telemetry pings (lowest signal)
    let mut tier0: Vec<usize> = Vec::new();
    let mut tier1: Vec<usize> = Vec::new();
    let mut tier2: Vec<usize> = Vec::new();
    let mut tier3_base: Vec<usize> = Vec::new();
    let mut tier3_query: Vec<usize> = Vec::new();
    for (idx, e) in matched.iter().enumerate() {
        let base_hit = is_base_hit(e);
        let beacon = is_low_signal_network_beacon(e);
        let preflight = is_options_preflight(e);
        if base_hit && !beacon && !preflight {
            tier0.push(idx);
        } else if base_hit && !preflight {
            tier1.push(idx);
        } else if !base_hit && !beacon && !preflight {
            tier2.push(idx);
        } else if base_hit {
            tier3_base.push(idx);
        } else {
            tier3_query.push(idx);
        }
    }

    let mut in_primary = vec![false; matched.len()];
    let primary_count: usize;
    let mut query_only_fallback = false;
    let items: Vec<Value> = if !tier0.is_empty() {
        for &i in &tier0 {
            in_primary[i] = true;
        }
        primary_count = tier0.len();
        let refs: Vec<&Value> = tier0.iter().map(|&i| matched[i]).collect();
        tail_cloned_values(&refs, limit)
    } else if !tier1.is_empty() || !tier2.is_empty() {
        for &i in tier1.iter().chain(tier2.iter()) {
            in_primary[i] = true;
        }
        primary_count = tier1.len() + tier2.len();
        if tier1.is_empty() {
            query_only_fallback = true;
        }
        let r1: Vec<&Value> = tier1.iter().map(|&i| matched[i]).collect();
        let r2: Vec<&Value> = tier2.iter().map(|&i| matched[i]).collect();
        let mut out = tail_cloned_values(&r1, limit);
        let rem = limit.saturating_sub(out.len());
        if rem > 0 {
            out.extend(tail_cloned_values(&r2, rem));
        }
        out
    } else {
        for &i in tier3_base.iter().chain(tier3_query.iter()) {
            in_primary[i] = true;
        }
        primary_count = tier3_base.len() + tier3_query.len();
        if tier3_base.is_empty() {
            query_only_fallback = true;
        }
        let rb: Vec<&Value> = tier3_base.iter().map(|&i| matched[i]).collect();
        let rq: Vec<&Value> = tier3_query.iter().map(|&i| matched[i]).collect();
        let mut out = tail_cloned_values(&rb, limit);
        let rem = limit.saturating_sub(out.len());
        if rem > 0 {
            out.extend(tail_cloned_values(&rq, rem));
        }
        out
    };

    let mut net_obj = json!({ "total": primary_count, "items": items });
    if primary_count < matched.len() {
        net_obj["rawTotal"] = json!(matched.len());
        let mut omitted_query_only = 0usize;
        let mut omitted_beacons = 0usize;
        for (idx, e) in matched.iter().enumerate() {
            if in_primary[idx] {
                continue;
            }
            if !is_base_hit(e) {
                omitted_query_only += 1;
            }
            if is_low_signal_network_beacon(e) || is_options_preflight(e) {
                omitted_beacons += 1;
            }
        }
        if omitted_query_only > 0 {
            net_obj["omittedQueryOnly"] = json!(omitted_query_only);
        }
        if omitted_beacons > 0 {
            net_obj["omittedBeacons"] = json!(omitted_beacons);
        }
    }
    if query_only_fallback {
        net_obj["queryOnlyFallback"] = json!(true);
        if tier2.is_empty() {
            let samples = pick_network_sample_urls(all_net);
            if !samples.is_empty() {
                net_obj["sampleUrls"] = json!(samples);
            }
        }
    }
    net_obj
}

#[derive(Default)]
struct SessionMeta {
    main_frame_id: String,
    /// `(cdp_session_or_empty, frame_id) -> executionContextId`
    contexts: HashMap<(String, String), i64>,
    /// Execution contexts confirmed to contain the current `runtime_hash()` stamped runtime.
    world_ready: HashSet<i64>,
    loading: bool,
    nav_seq: u64,
    last_nav: Option<Instant>,
    dialog_seq: u64,
    dialog: Option<Value>,
    file_chooser: Option<Value>,
    cursor: Option<(f64, f64)>,
    cursor_active: bool,
    /// Child OOPIF targets attached under this tab (including nested 3+ level grandchildren): `target_id -> session_id`
    child_sessions: HashMap<String, String>,
    /// All known sub-frames from latest view: `frame_id -> FrameRoute`
    all_frames: HashMap<String, FrameRoute>,
    /// Set whenever frame topology mutates (attach/detach/navigate/goto) so wait_until/expect refreshes child frames.
    frames_dirty: bool,
    /// Last observed element IDs belonging to sub-frames: `element_id -> FrameRoute`
    frame_routes: HashMap<u32, FrameRoute>,
    /// Last observed Closed Shadow DOM AX fallback elements: `element_id -> AxRoute`
    ax_routes: HashMap<u32, AxRoute>,
    overlay_frame: Option<FrameRoute>,
    scroll_frame: Option<FrameRoute>,
    devtools: Option<DevtoolsLog>,
    /// Lightweight always-on Fetch/XHR metadata ring buffer (max 100, excludes static assets).
    xhr_meta: HashMap<String, Value>,
    xhr_order: VecDeque<String>,
    in_flight_xhr: HashMap<String, InFlightXhr>,
}

struct ScreencastState {
    tab_tag: String,
    thread_id: Option<String>,
    started: bool,
    last_heartbeat: Instant,
    last_emit: Instant,
    last_frame_hash: u64,
    latest_b64: Option<String>,
}

struct CdpInner {
    tx: mpsc::UnboundedSender<String>,
    next_id: AtomicU64,
    alive: AtomicBool,
    consecutive_timeouts: AtomicU32,
    shutdown: Arc<Notify>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    /// Per-target idempotent `ensure_session` locks.
    attaching: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// `target_id -> TargetEntry`
    targets: Mutex<HashMap<String, TargetEntry>>,
    /// `tag -> target_id`
    tag_to_target: Mutex<HashMap<String, String>>,
    next_tag: AtomicU64,
    /// `target_id -> cdp_session_id`
    target_sessions: Mutex<HashMap<String, String>>,
    /// `cdp_session_id -> SessionMeta`
    sessions: Mutex<HashMap<String, SessionMeta>>,
    /// Maps child OOPIF `session_id -> root tab_session_id` so 3+ level nested OOPIF events route cleanly.
    child_to_tab: Mutex<HashMap<String, String>>,
    /// Active tab tag (last focused/opened)
    active_tag: Mutex<Option<String>>,
    load_notify: Notify,
    dialog_notify: Notify,
    target_notify: Notify,
    net_notify: Notify,
    frame_notify: Notify,
    fc_notify: Notify,
    /// Concurrent per-tab screencast streams (`cdp_session_id -> ScreencastState`) so desktop Nova
    /// and remote Starlink clients watching different threads/tabs never hijack or kill each other.
    screencasts: Mutex<HashMap<String, ScreencastState>>,
    /// Serializes `Page.startScreencast` / `Page.stopScreencast` transitions against lock-drop races.
    screencast_op: tokio::sync::Mutex<()>,
    downloads: Mutex<VecDeque<Value>>,
    download_dir: PathBuf,
    ua_override: Mutex<Option<Value>>,
    app: Option<AppHandle>,
}

impl Drop for CdpInner {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        self.shutdown.notify_waiters();
    }
}

fn invalidate_inner(inner: &CdpInner) {
    inner.alive.store(false, Ordering::SeqCst);
    inner.shutdown.notify_waiters();
    if let Ok(mut pending) = inner.pending.lock() {
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err("无头浏览器 CDP 连接已断开".into()));
        }
    }
}

struct CdpTaskGuard(Weak<CdpInner>);

impl Drop for CdpTaskGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade() {
            invalidate_inner(&inner);
        }
    }
}

#[derive(Clone)]
pub(crate) struct CdpClient {
    inner: Arc<CdpInner>,
}

impl CdpClient {
    pub(crate) async fn connect(ws_url: &str, app: Option<AppHandle>) -> Result<Self, String> {
        let req = ws_url.into_client_request().map_err(|e| e.to_string())?;
        let parsed = tauri::Url::parse(ws_url).map_err(|e| e.to_string())?;
        let host = parsed.host_str().unwrap_or("127.0.0.1");
        let port = parsed.port().ok_or("CDP WebSocket 缺少端口")?;
        let stream = tokio::net::TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("连接无头浏览器 CDP 失败：{e}"))?;
        let _ = stream.set_nodelay(true);
        let (ws, _) = tokio_tungstenite::client_async(req, stream)
            .await
            .map_err(|e| format!("无头浏览器 CDP 握手失败：{e}"))?;
        let (mut sink, mut source) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();

        let download_dir = app
            .as_ref()
            .and_then(|a| a.try_state::<crate::AppState>().map(|s| s.config_dir.join("headless-downloads")))
            .unwrap_or_else(|| std::env::temp_dir().join("nova-headless-downloads"));
        let _ = std::fs::create_dir_all(&download_dir);

        let shutdown = Arc::new(Notify::new());
        let inner = Arc::new(CdpInner {
            tx,
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            consecutive_timeouts: AtomicU32::new(0),
            shutdown: shutdown.clone(),
            pending: Mutex::new(HashMap::new()),
            attaching: Mutex::new(HashMap::new()),
            targets: Mutex::new(HashMap::new()),
            tag_to_target: Mutex::new(HashMap::new()),
            next_tag: AtomicU64::new(1),
            target_sessions: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            child_to_tab: Mutex::new(HashMap::new()),
            active_tag: Mutex::new(None),
            load_notify: Notify::new(),
            dialog_notify: Notify::new(),
            target_notify: Notify::new(),
            net_notify: Notify::new(),
            frame_notify: Notify::new(),
            fc_notify: Notify::new(),
            screencasts: Mutex::new(HashMap::new()),
            screencast_op: tokio::sync::Mutex::new(()),
            downloads: Mutex::new(VecDeque::new()),
            download_dir: download_dir.clone(),
            ua_override: Mutex::new(None),
            app,
        });

        // Writer task (holds Weak<CdpInner> + shutdown Notify to avoid Arc cycle & exit cleanly on drop/panic)
        let write_weak = Arc::downgrade(&inner);
        let write_shutdown = shutdown.clone();
        tauri::async_runtime::spawn(async move {
            let _guard = CdpTaskGuard(write_weak.clone());
            loop {
                let stop = write_shutdown.notified();
                tokio::pin!(stop);
                stop.as_mut().enable();
                if write_weak.upgrade().is_none_or(|i| !i.alive.load(Ordering::SeqCst)) {
                    break;
                }
                let msg = tokio::select! {
                    biased;
                    _ = &mut stop => break,
                    item = rx.recv() => match item {
                        Some(m) => m,
                        None => break,
                    },
                };
                match tokio::time::timeout(CDP_WRITE_TIMEOUT, sink.send(Message::Text(msg.into()))).await {
                    Ok(Ok(())) => {}
                    _ => break,
                }
            }
        });

        // Reader & event router task (Weak<CdpInner> + CdpTaskGuard guarantees alive=false even on panic)
        let read_weak = Arc::downgrade(&inner);
        let read_shutdown = shutdown;
        tauri::async_runtime::spawn(async move {
            let _guard = CdpTaskGuard(read_weak.clone());
            loop {
                let stop = read_shutdown.notified();
                tokio::pin!(stop);
                stop.as_mut().enable();
                if read_weak.upgrade().is_none_or(|i| !i.alive.load(Ordering::SeqCst)) {
                    break;
                }
                let next_msg = tokio::select! {
                    biased;
                    _ = &mut stop => break,
                    item = source.next() => item,
                };
                let Some(Ok(msg)) = next_msg else { break };
                let Some(read_inner) = read_weak.upgrade() else { break };
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    _ => continue,
                };
                read_inner.consecutive_timeouts.store(0, Ordering::Relaxed);
                let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if let Some(id) = val.get("id").and_then(Value::as_u64) {
                    if let Some(sender) = read_inner.pending.lock().unwrap().remove(&id) {
                        let reply = if let Some(err) = val.get("error") {
                            let msg = err["message"].as_str().unwrap_or("CDP 错误");
                            Err(msg.to_string())
                        } else {
                            Ok(val.get("result").cloned().unwrap_or(json!({})))
                        };
                        let _ = sender.send(reply);
                    }
                } else if let Some(method) = val.get("method").and_then(Value::as_str) {
                    let session_id = val.get("sessionId").and_then(Value::as_str);
                    let params = val.get("params").unwrap_or(&Value::Null);
                    handle_event(&read_inner, session_id, method, params);
                }
            }
        });

        let client = Self { inner };
        // Pipeline target discovery, initial target list, browser version (for normal UA/Client Hints),
        // and headless download tracking.
        let (disc_res, list_res, ver_res, _) = tokio::join!(
            client.call("Target.setDiscoverTargets", json!({"discover": true}), None),
            client.call("Target.getTargets", json!({}), None),
            client.call("Browser.getVersion", json!({}), None),
            client.call(
                "Browser.setDownloadBehavior",
                json!({
                    "behavior": "allowAndName",
                    "downloadPath": download_dir.to_string_lossy(),
                    "eventsEnabled": true
                }),
                None
            ),
        );
        disc_res?;
        if let Ok(ver) = ver_res {
            if let Some(ov) = build_ua_override_from_version(&ver) {
                *client.inner.ua_override.lock().unwrap() = Some(ov);
            }
        }
        if let Ok(list) = list_res {
            if let Some(infos) = list["targetInfos"].as_array() {
                for info in infos {
                    upsert_target(&client.inner, info);
                }
            }
        }
        Ok(client)
    }

    pub(crate) fn list_downloads(&self, download_id: Option<&str>, since: Option<i64>) -> Value {
        let cutoff = since.unwrap_or_else(|| chrono::Utc::now().timestamp_millis() - 600_000);
        let items: Vec<Value> = self
            .inner
            .downloads
            .lock()
            .unwrap()
            .iter()
            .filter(|d| {
                if let Some(id) = download_id {
                    d["id"].as_str() == Some(id)
                } else {
                    d["startedAtMs"].as_i64().unwrap_or(0) >= cutoff
                }
            })
            .cloned()
            .collect();
        json!({
            "downloads": items,
            "downloadDir": self.inner.download_dir.to_string_lossy(),
        })
    }

    pub(crate) fn download_dir(&self) -> PathBuf {
        self.inner.download_dir.clone()
    }

    pub(crate) fn completed_download_paths(&self) -> Vec<PathBuf> {
        self.inner
            .downloads
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d["state"].as_str() == Some("complete"))
            .filter_map(|d| d["path"].as_str().map(PathBuf::from))
            .collect()
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    pub(crate) fn invalidate(&self) {
        invalidate_inner(&self.inner);
    }

    pub(crate) async fn call(&self, method: &str, params: Value, session_id: Option<&str>) -> Result<Value, String> {
        self.call_opts(method, params, session_id, None, false, Duration::from_secs(12))
            .await
    }

    async fn call_opts(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        cancelled: Option<&AtomicBool>,
        abort_on_dialog: bool,
        timeout: Duration,
    ) -> Result<Value, String> {
        match self
            .call_raw(method, params, session_id, cancelled, abort_on_dialog, timeout)
            .await
        {
            Ok(v) => {
                self.inner.consecutive_timeouts.store(0, Ordering::Relaxed);
                Ok(v)
            }
            Err(err) if err.ends_with("超时") && !cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) => {
                let timeouts = self.inner.consecutive_timeouts.fetch_add(1, Ordering::Relaxed) + 1;
                if session_id.is_none() {
                    // Browser-level CDP command (e.g. Target.createTarget / Browser.getVersion) timed out:
                    // the headless Chrome process or CDP channel is wedged — invalidate so callers self-heal.
                    self.invalidate();
                } else if timeouts >= CDP_TIMEOUTS_BEFORE_PROBE {
                    // Tab-level timeouts could just be a slow page; probe browser-level liveness before
                    // invalidating so healthy tabs in other threads are never disturbed unnecessarily.
                    match self
                        .call_raw("Browser.getVersion", json!({}), None, cancelled, false, CDP_HEALTH_PROBE_TIMEOUT)
                        .await
                    {
                        Ok(_) => {
                            self.inner.consecutive_timeouts.store(0, Ordering::Relaxed);
                        }
                        Err(_) if !cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) => {
                            self.invalidate();
                        }
                        Err(_) => {}
                    }
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    async fn call_raw(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        cancelled: Option<&AtomicBool>,
        abort_on_dialog: bool,
        timeout: Duration,
    ) -> Result<Value, String> {
        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("操作已取消".into());
        }
        if !self.is_alive() {
            return Err("无头浏览器已断开".into());
        }
        let root_sid_for_dialog = if abort_on_dialog {
            session_id.map(|sid| {
                self.inner
                    .child_to_tab
                    .lock()
                    .unwrap()
                    .get(sid)
                    .cloned()
                    .unwrap_or_else(|| sid.to_string())
            })
        } else {
            None
        };
        if let Some(ref rsid) = root_sid_for_dialog {
            if self.inner.sessions.lock().unwrap().get(rsid).is_some_and(|m| m.dialog.is_some()) {
                return Err(DIALOG_INTERRUPTED.into());
            }
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id, tx);
        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            payload["sessionId"] = json!(sid);
        }
        if self.inner.tx.send(payload.to_string()).is_err() {
            self.inner.pending.lock().unwrap().remove(&id);
            return Err("无头浏览器连接已关闭".into());
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                self.inner.pending.lock().unwrap().remove(&id);
                return Err("操作已取消".into());
            }
            if let Some(ref rsid) = root_sid_for_dialog {
                if self.inner.sessions.lock().unwrap().get(rsid).is_some_and(|m| m.dialog.is_some()) {
                    self.inner.pending.lock().unwrap().remove(&id);
                    return Err(DIALOG_INTERRUPTED.into());
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                self.inner.pending.lock().unwrap().remove(&id);
                return Err(format!("CDP {method} 超时"));
            }
            let slice = if cancelled.is_some() {
                remaining.min(Duration::from_millis(60))
            } else {
                remaining
            };
            let dialog_wait = self.inner.dialog_notify.notified();
            tokio::select! {
                res = &mut rx => {
                    return match res {
                        Ok(r) => r,
                        Err(_) => Err("无头浏览器响应中断".into()),
                    };
                }
                _ = dialog_wait, if abort_on_dialog => {
                    if let Some(ref rsid) = root_sid_for_dialog {
                        if self.inner.sessions.lock().unwrap().get(rsid).is_some_and(|m| m.dialog.is_some()) {
                            self.inner.pending.lock().unwrap().remove(&id);
                            return Err(DIALOG_INTERRUPTED.into());
                        }
                    }
                }
                _ = tokio::time::sleep(slice) => {}
            }
        }
    }

    pub(crate) fn has_tab(&self, tag: &str) -> bool {
        self.inner.tag_to_target.lock().unwrap().contains_key(tag)
    }

    fn resolve_target_id(&self, tag: &str) -> Result<String, String> {
        self.inner
            .tag_to_target
            .lock()
            .unwrap()
            .get(tag)
            .cloned()
            .ok_or_else(|| format!("标签 {tag} 不存在或已关闭"))
    }

    pub(crate) fn list_tabs(&self) -> Vec<TabInfo> {
        let active = self.inner.active_tag.lock().unwrap().clone();
        let targets = self.inner.targets.lock().unwrap();
        let sessions = self.inner.sessions.lock().unwrap();
        let target_sessions = self.inner.target_sessions.lock().unwrap();
        let id_to_tag: HashMap<&str, &str> = targets.iter().map(|(id, t)| (id.as_str(), t.tag.as_str())).collect();
        let mut list: Vec<(&TargetEntry, TabInfo)> = targets
            .values()
            .map(|t| {
                let loading = target_sessions
                    .get(&t.target_id)
                    .and_then(|sid| sessions.get(sid))
                    .is_some_and(|s| s.loading);
                let controllable = t.url.starts_with("http://") || t.url.starts_with("https://") || t.url == "about:blank";
                let info = TabInfo {
                    tag: t.tag.clone(),
                    title: t.title.clone(),
                    url: t.url.clone(),
                    active: active.as_deref() == Some(t.tag.as_str()),
                    incognito: false,
                    loading,
                    controllable,
                    opener_tag: t.opener_id.as_deref().and_then(|o| id_to_tag.get(o).copied()).map(str::to_string),
                };
                (t, info)
            })
            .collect();
        list.sort_by_key(|(t, _)| t.created_at);
        list.into_iter().map(|(_, info)| info).collect()
    }

    async fn ensure_session(&self, tag: &str) -> Result<String, String> {
        let target_id = self.resolve_target_id(tag)?;
        if let Some(sid) = self.inner.target_sessions.lock().unwrap().get(&target_id).cloned() {
            return Ok(sid);
        }
        // Per-target idempotent attach lock prevents concurrent debug/view calls from attaching twice!
        let lock = {
            let mut map = self.inner.attaching.lock().unwrap();
            if map.len() > 128 {
                map.retain(|_, v| Arc::strong_count(v) > 1);
            }
            map.entry(target_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        if let Some(sid) = self.inner.target_sessions.lock().unwrap().get(&target_id).cloned() {
            return Ok(sid);
        }
        let attached = self
            .call("Target.attachToTarget", json!({"targetId": target_id, "flatten": true}), None)
            .await?;
        let sid = attached["sessionId"]
            .as_str()
            .ok_or("无法附加到无头标签")?
            .to_string();
        let ua_override = self.inner.ua_override.lock().unwrap().clone();
        // Pipeline Page.enable, FileChooser interception, Runtime.enable, lightweight Network.enable,
        // normal Chrome UA/Client Hints override, upfront Target.setAutoAttach (C-06),
        // stamped runtime registration, and Page.getFrameTree.
        let (_, _, _, _, _, _, _, tree_res) = tokio::join!(
            self.call("Page.enable", json!({}), Some(&sid)),
            self.call("Page.setInterceptFileChooserDialog", json!({"enabled": true}), Some(&sid)),
            self.call("Runtime.enable", json!({}), Some(&sid)),
            self.call("Network.enable", json!({"maxTotalBufferSize": 4 * 1024 * 1024, "maxResourceBufferSize": 1024 * 1024}), Some(&sid)),
            async {
                if let Some(ov) = ua_override {
                    let _ = self.call("Emulation.setUserAgentOverride", ov, Some(&sid)).await;
                }
            },
            self.call(
                "Target.setAutoAttach",
                json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                Some(&sid),
            ),
            self.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": stamped_page_runtime(), "worldName": "nova"}),
                Some(&sid),
            ),
            self.call("Page.getFrameTree", json!({}), Some(&sid)),
        );
        let tree = tree_res?;
        let main_frame_id = tree["frameTree"]["frame"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        {
            let mut ts = self.inner.target_sessions.lock().unwrap();
            ts.insert(target_id.clone(), sid.clone());
            let mut sm = self.inner.sessions.lock().unwrap();
            sm.insert(
                sid.clone(),
                SessionMeta {
                    main_frame_id,
                    ..Default::default()
                },
            );
        }
        Ok(sid)
    }

    async fn ensure_world(&self, tab_sid: &str, cdp_sid: &str, frame_id: &str) -> Result<i64, String> {
        let mut active_fid = frame_id.to_string();
        let mut key = (cdp_sid.to_string(), active_fid.clone());
        let cached = {
            let sessions = self.inner.sessions.lock().unwrap();
            sessions.get(tab_sid).and_then(|m| {
                m.contexts.get(&key).copied().map(|ctx| (ctx, m.world_ready.contains(&ctx)))
            })
        };
        let rhash = runtime_hash();
        let probe_expr = format!("globalThis.__novaBrowser?.h === {}", json!(rhash));
        let mut resolved_ctx: Option<i64> = None;
        if let Some((ctx, ready)) = cached {
            if ready {
                return Ok(ctx);
            }
            // Context discovered via Runtime.executionContextCreated: probe hash stamp once and fall through to cursor restore!
            let probe = self
                .call_opts(
                    "Runtime.evaluate",
                    json!({"expression": probe_expr, "contextId": ctx, "returnByValue": true, "silent": true}),
                    Some(cdp_sid),
                    None,
                    true,
                    Duration::from_secs(4),
                )
                .await;
            match probe {
                Ok(v) if v["result"]["value"] == true => {
                    resolved_ctx = Some(ctx);
                }
                Ok(_) => {
                    let _ = self
                        .call_opts(
                            "Runtime.evaluate",
                            json!({"expression": stamped_page_runtime(), "contextId": ctx, "returnByValue": false}),
                            Some(cdp_sid),
                            None,
                            true,
                            Duration::from_secs(8),
                        )
                        .await;
                    resolved_ctx = Some(ctx);
                }
                Err(e) if e == DIALOG_INTERRUPTED => return Err(e),
                Err(_) => {
                    if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
                        m.contexts.remove(&key);
                        m.world_ready.remove(&ctx);
                    }
                }
            }
        }
        let ctx = if let Some(ctx) = resolved_ctx {
            ctx
        } else {
            let created = match self
                .call(
                    "Page.createIsolatedWorld",
                    json!({"frameId": active_fid, "worldName": "nova"}),
                    Some(cdp_sid),
                )
                .await
            {
                Ok(v) => v,
                Err(err) if cdp_sid == tab_sid => {
                    // BFcache / prerender swap recovery: refresh Page.getFrameTree and retry once!
                    if let Ok(tree) = self.call("Page.getFrameTree", json!({}), Some(tab_sid)).await {
                        let fresh = tree["frameTree"]["frame"]["id"].as_str().unwrap_or_default().to_string();
                        if !fresh.is_empty() && fresh != active_fid {
                            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
                                m.main_frame_id = fresh.clone();
                            }
                            active_fid = fresh;
                            key = (cdp_sid.to_string(), active_fid.clone());
                            self.call(
                                "Page.createIsolatedWorld",
                                json!({"frameId": active_fid, "worldName": "nova"}),
                                Some(cdp_sid),
                            )
                            .await?
                        } else {
                            return Err(err);
                        }
                    } else {
                        return Err(err);
                    }
                }
                Err(err) => return Err(err),
            };
            let ctx = created["executionContextId"]
                .as_i64()
                .ok_or("创建页面隔离环境失败")?;
            // Probe dynamic runtimeHash stamp before sending full runtime source!
            let already = self
                .call_opts(
                    "Runtime.evaluate",
                    json!({"expression": probe_expr, "contextId": ctx, "returnByValue": true, "silent": true}),
                    Some(cdp_sid),
                    None,
                    true,
                    Duration::from_secs(4),
                )
                .await
                .ok()
                .is_some_and(|v| v["result"]["value"] == true);
            if !already {
                let _ = self
                    .call_opts(
                        "Runtime.evaluate",
                        json!({"expression": stamped_page_runtime(), "contextId": ctx, "returnByValue": false}),
                        Some(cdp_sid),
                        None,
                        true,
                        Duration::from_secs(8),
                    )
                    .await;
            }
            ctx
        };
        // Restore virtual cursor immediately in top frame after navigation while session is active.
        let (saved_cursor, cursor_active) = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(tab_sid)
            .filter(|m| m.main_frame_id == active_fid && cdp_sid == tab_sid)
            .map(|m| (m.cursor, m.cursor_active))
            .unwrap_or((None, false));
        if cursor_active || saved_cursor.is_some() {
            let expr = match (cursor_active, saved_cursor) {
                (true, Some((cx, cy))) => format!("__novaBrowser.cursor.show({cx},{cy})"),
                (true, None) => "__novaBrowser.cursor.show()".into(),
                (false, Some((cx, cy))) => format!("__novaBrowser.cursor.sync({cx},{cy})"),
                (false, None) => String::new(),
            };
            if !expr.is_empty() {
                let _ = self
                    .call_opts("Runtime.evaluate", json!({"expression": expr, "contextId": ctx}), Some(cdp_sid), None, true, Duration::from_secs(3))
                    .await;
            }
        }
        if let Some(meta) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
            meta.contexts.insert(key, ctx);
            meta.world_ready.insert(ctx);
        }
        Ok(ctx)
    }

    async fn eval_in_frame(&self, tab_sid: &str, cdp_sid: &str, frame_id: &str, expr: &str) -> Result<Value, String> {
        self.eval_in_frame_opts(tab_sid, cdp_sid, frame_id, expr, None, Duration::from_secs(12))
            .await
    }

    async fn eval_in_frame_opts(
        &self,
        tab_sid: &str,
        cdp_sid: &str,
        frame_id: &str,
        expr: &str,
        cancelled: Option<&AtomicBool>,
        timeout: Duration,
    ) -> Result<Value, String> {
        for attempt in 0..2 {
            let ctx = self.ensure_world(tab_sid, cdp_sid, frame_id).await?;
            let reply = self
                .call_opts(
                    "Runtime.evaluate",
                    json!({
                        "expression": expr,
                        "contextId": ctx,
                        "returnByValue": true,
                        "awaitPromise": true
                    }),
                    Some(cdp_sid),
                    cancelled,
                    true,
                    timeout,
                )
                .await;
            match reply {
                Ok(val) => {
                    if let Some(exc) = val.get("exceptionDetails") {
                        let desc = exc["exception"]["description"]
                            .as_str()
                            .or_else(|| exc["text"].as_str())
                            .unwrap_or("页面脚本执行失败");
                        if attempt == 0 && (desc.contains("__novaBrowser") || desc.contains("Cannot find context")) {
                            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
                                m.contexts.remove(&(cdp_sid.to_string(), frame_id.to_string()));
                                m.world_ready.remove(&ctx);
                            }
                            continue;
                        }
                        return Err(desc.to_string());
                    }
                    return Ok(val["result"]["value"].clone());
                }
                Err(err)
                    if attempt == 0
                        && (err.contains("Cannot find context")
                            || err.contains("Execution context was destroyed")) =>
                {
                    if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
                        m.contexts.remove(&(cdp_sid.to_string(), frame_id.to_string()));
                        m.world_ready.remove(&ctx);
                    }
                }
                Err(err) => return Err(err),
            }
        }
        Err("页面上下文重建失败".into())
    }

    fn main_frame(&self, tab_sid: &str) -> Result<String, String> {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .get(tab_sid)
            .map(|m| m.main_frame_id.clone())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "主框架未就绪".into())
    }

    async fn navigate_with_preload(&self, sid: &str, href: &str) -> Result<(), String> {
        let preload_id = if let Some(app) = self.inner.app.as_ref() {
            ensure_cookies_for_navigation(app, self, href).await;
            if let Some(script) = prepare_origin_storage_preload_script(app, href).await {
                self.call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"source": script}),
                    Some(sid),
                )
                .await
                .ok()
                .and_then(|v| v["identifier"].as_str().map(str::to_string))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(sid) {
            m.loading = true;
            m.contexts.clear();
            m.all_frames.clear();
            m.frames_dirty = true;
        }
        let nav = self.call("Page.navigate", json!({"url": href}), Some(sid)).await;
        let nav_err = match &nav {
            Ok(v) => v["errorText"]
                .as_str()
                .filter(|e| !e.is_empty() && *e != "net::ERR_ABORTED")
                .map(|e| format!("打开页面失败（{e}）：{href}")),
            Err(e) => Some(e.clone()),
        };
        if nav_err.is_none() {
            self.wait_for_load(sid, Duration::from_millis(3500)).await;
        }
        if let Some(id) = preload_id {
            let _ = self
                .call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                    Some(sid),
                )
                .await;
        }
        if let Some(err) = nav_err {
            return Err(err);
        }
        Ok(())
    }

    pub(crate) async fn open_tab(&self, url: &str) -> Result<TabInfo, String> {
        let href = if url.is_empty() || url == "about:blank" {
            "about:blank".to_string()
        } else {
            normalized_url(url)?.to_string()
        };
        // Create each tab in its own headless window so concurrent viewers (desktop Nova + Starlink
        // across different threads) stay active foreground surfaces and never starve each other's
        // `Page.startScreencast` stream; fall back to same-window target if unsupported.
        let created = match self
            .call(
                "Target.createTarget",
                json!({
                    "url": "about:blank",
                    "newWindow": true,
                    "width": HEADLESS_WINDOW_WIDTH,
                    "height": HEADLESS_WINDOW_HEIGHT,
                }),
                None,
            )
            .await
        {
            Ok(v) => v,
            Err(err) if self.is_alive() && !err.contains("超时") => {
                self.call("Target.createTarget", json!({"url": "about:blank"}), None)
                    .await?
            }
            Err(err) => return Err(err),
        };
        let target_id = created["targetId"].as_str().ok_or("创建标签失败")?.to_string();
        // Register immediately even before Target.targetCreated arrives.
        let tag = upsert_target(
            &self.inner,
            &json!({"targetId": target_id, "type": "page", "url": "about:blank", "title": ""}),
        );
        *self.inner.active_tag.lock().unwrap() = Some(tag.clone());
        let sid = self.ensure_session(&tag).await?;
        if href != "about:blank" {
            if let Err(err) = self.navigate_with_preload(&sid, &href).await {
                let _ = self.close_tab(&tag).await;
                return Err(err);
            }
        }
        Ok(self
            .list_tabs()
            .into_iter()
            .find(|t| t.tag == tag)
            .unwrap_or(TabInfo {
                tag,
                title: String::new(),
                url: href,
                active: true,
                incognito: false,
                loading: false,
                controllable: true,
                opener_tag: None,
            }))
    }

    pub(crate) async fn close_tab(&self, tag: &str) -> Result<(), String> {
        let target_id = self.resolve_target_id(tag)?;
        let _ = self.call("Target.closeTarget", json!({"targetId": target_id}), None).await;
        // Wait briefly for Target.targetDestroyed so a `beforeunload` dialog blocking close
        // does not orphan the still-alive tab by prematurely removing it from `inner.targets`!
        let deadline = Instant::now() + Duration::from_millis(400);
        loop {
            if !self.inner.targets.lock().unwrap().contains_key(&target_id) {
                return Ok(());
            }
            let has_dialog = self
                .inner
                .target_sessions
                .lock()
                .unwrap()
                .get(&target_id)
                .cloned()
                .is_some_and(|sid| {
                    self.inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .is_some_and(|m| m.dialog.is_some())
                });
            if has_dialog {
                return Err("关闭标签被页面 beforeunload 弹窗阻止，请先使用 browser_act(op=\"dialog\") 处理".into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let notified = self.inner.target_notify.notified();
            let _ = tokio::time::timeout(left.min(Duration::from_millis(80)), notified).await;
        }
        remove_target(&self.inner, &target_id);
        Ok(())
    }

    pub(crate) async fn select_tab(&self, tag: &str) -> Result<(), String> {
        let target_id = self.resolve_target_id(tag)?;
        let _ = self.call("Target.activateTarget", json!({"targetId": target_id}), None).await;
        *self.inner.active_tag.lock().unwrap() = Some(tag.to_string());
        Ok(())
    }

    pub(crate) async fn goto(&self, tag: &str, url: &str) -> Result<(), String> {
        let href = normalized_url(url)?.to_string();
        let sid = self.ensure_session(tag).await?;
        *self.inner.active_tag.lock().unwrap() = Some(tag.to_string());
        self.navigate_with_preload(&sid, &href).await
    }

    pub(crate) async fn navigate_history(&self, tag: &str, delta: i32) -> Result<(), String> {
        let sid = self.ensure_session(tag).await?;
        let history = self.call("Page.getNavigationHistory", json!({}), Some(&sid)).await?;
        let current = history["currentIndex"].as_i64().unwrap_or(0);
        let entries = history["entries"].as_array().ok_or("无导航历史")?;
        let next = (current + delta as i64) as usize;
        let entry_id = entries
            .get(next)
            .and_then(|e| e["id"].as_i64())
            .ok_or(if delta < 0 { "已到最早历史记录" } else { "已到最新历史记录" })?;
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
            m.loading = true;
            m.contexts.clear();
            m.all_frames.clear();
            m.frames_dirty = true;
        }
        self.call("Page.navigateToHistoryEntry", json!({"entryId": entry_id}), Some(&sid)).await?;
        self.wait_for_load(&sid, Duration::from_millis(3000)).await;
        Ok(())
    }

    pub(crate) async fn reload(&self, tag: &str) -> Result<(), String> {
        let sid = self.ensure_session(tag).await?;
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
            m.loading = true;
            m.contexts.clear();
            m.all_frames.clear();
            m.frames_dirty = true;
        }
        self.call("Page.reload", json!({}), Some(&sid)).await?;
        self.wait_for_load(&sid, Duration::from_millis(3500)).await;
        Ok(())
    }

    async fn wait_for_load(&self, sid: &str, budget: Duration) {
        self.wait_for_load_cancellable(sid, budget, None).await;
    }

    async fn wait_for_load_cancellable(&self, sid: &str, budget: Duration, cancelled: Option<&AtomicBool>) {
        let deadline = Instant::now() + budget;
        loop {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return;
            }
            let (loading, has_dialog) = {
                let sessions = self.inner.sessions.lock().unwrap();
                match sessions.get(sid) {
                    Some(m) => (m.loading, m.dialog.is_some()),
                    None => (false, false),
                }
            };
            if has_dialog {
                return;
            }
            if !loading {
                // Quick readyState sanity check
                if let Ok(res) = self
                    .call_opts(
                        "Runtime.evaluate",
                        json!({"expression": "document.readyState", "returnByValue": true}),
                        Some(sid),
                        cancelled,
                        true,
                        Duration::from_millis(1500),
                    )
                    .await
                {
                    let state = res["result"]["value"].as_str().unwrap_or("complete");
                    if state == "complete" || state == "interactive" {
                        break;
                    }
                } else {
                    break;
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let notified = self.inner.load_notify.notified();
            let _ = tokio::time::timeout(left.min(Duration::from_millis(80)), notified).await;
        }
        // Brief paint/SPA hydration settle (max 220ms, fast exit 45ms if quiet)
        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return;
        }
        let has_dialog = self.inner.sessions.lock().unwrap().get(sid).is_some_and(|m| m.dialog.is_some());
        if !has_dialog {
            if let Ok(frame) = self.main_frame(sid) {
                let _ = self
                    .eval_in_frame_opts(sid, sid, &frame, "__novaBrowser.waitQuiet(80, 220, 45)", cancelled, Duration::from_secs(2))
                    .await;
                // When an SPA shell's HTML finishes parsing while bootstrap XHR/Fetch requests are
                // still in flight and the body is blank — OR when a dominant same-origin content
                // iframe (>=300x200) is still loading/blank (micro-frontend / console-shell
                // pattern) — wait briefly within remaining budget so goto does not return an
                // empty white frame before the shell/iframe mounts.
                const HYDRATE_STATE_EXPR: &str = r#"(()=>{const b=document.body;if(!b)return "blank";const fs=b.querySelectorAll("iframe,frame");for(const fr of fs){if(fr.hasAttribute?.("data-nova-ignore"))continue;const r=fr.getBoundingClientRect?.();if(r&&r.width>=300&&r.height>=200){try{const d=fr.contentDocument;if(d){if(d.readyState==="loading")return "iframe_loading";const ib=d.body;if(!ib||((ib.innerText||"").trim().length===0&&!ib.querySelector("iframe,frame,canvas,img,video,svg,input,textarea,button")))return "iframe_loading";}}catch{}}}if((b.innerText||"").trim().length>0)return "ready";return fs.length===0&&!b.querySelector("canvas,img,video,svg,input,textarea,button")?"blank":"ready";})()"#;
                let spa_deadline = deadline.min(Instant::now() + Duration::from_millis(1200));
                while Instant::now() < spa_deadline {
                    if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        break;
                    }
                    let (has_in_flight, frames_dirty, dlg) = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get_mut(sid)
                        .map(|m| (prune_in_flight_xhr(m) > 0, m.frames_dirty, m.dialog.is_some()))
                        .unwrap_or((false, false, false));
                    if (!has_in_flight && !frames_dirty) || dlg {
                        break;
                    }
                    let state = self
                        .eval_in_frame_opts(sid, sid, &frame, HYDRATE_STATE_EXPR, cancelled, Duration::from_millis(800))
                        .await
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_else(|| "ready".into());
                    if state == "iframe_loading" {
                        // Dominant same-origin iframe still loading HTML/JS or first paint.
                    } else if state == "blank" && has_in_flight {
                        // Top-level SPA shell blank while bootstrap XHR/Fetch is active.
                    } else {
                        break;
                    }
                    let left = spa_deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    let step = left.min(Duration::from_millis(80));
                    let net_notified = self.inner.net_notify.notified();
                    let frame_notified = self.inner.frame_notify.notified();
                    tokio::select! {
                        _ = net_notified => {}
                        _ = frame_notified => {}
                        _ = tokio::time::sleep(step) => {}
                    }
                }
            }
        }
    }

    fn has_active_screencast_for(&self, sid: &str) -> bool {
        self.inner
            .screencasts
            .lock()
            .unwrap()
            .get(sid)
            .is_some_and(|s| s.last_heartbeat.elapsed() <= Duration::from_secs(7))
    }

    /// Compute live `(ox, oy, sx, sy, clip_rect)` of a nested iframe chain in top-level CSS pixels.
    async fn iframe_transform(&self, tab_sid: &str, chain: &[(String, Option<String>)]) -> Result<(f64, f64, f64, f64, [f64; 4]), String> {
        let (mut ox, mut oy, mut sx, mut sy) = (0.0, 0.0, 1.0, 1.0);
        let mut clip = [0.0f64, 0.0f64, f64::INFINITY, f64::INFINITY];
        let mut has_clip = false;
        // Walk from innermost to outermost, accumulating linear scale, offset, and visible content-box clip.
        for (child_frame_id, parent_session) in chain {
            let p_sid = parent_session.as_deref().unwrap_or(tab_sid);
            let owner = self
                .call("DOM.getFrameOwner", json!({"frameId": child_frame_id}), Some(p_sid))
                .await?;
            let backend = owner["backendNodeId"].as_i64().ok_or("框架元素不可访问")?;
            // Fast 2-RPC path via DOM.getBoxModel (content quad already excludes border & padding!).
            let bm_opt = self
                .call_opts("DOM.getBoxModel", json!({"backendNodeId": backend}), Some(p_sid), None, true, Duration::from_millis(1500))
                .await
                .ok();
            let (fx, fy, fsx, fsy, fcw, fch) = if let Some(q) = bm_opt
                .as_ref()
                .and_then(|b| b["model"]["content"].as_array())
                .filter(|a| a.len() >= 8)
            {
                let xs = [0, 2, 4, 6].map(|i| q[i].as_f64().unwrap_or(0.0));
                let ys = [1, 3, 5, 7].map(|i| q[i].as_f64().unwrap_or(0.0));
                let l = xs.into_iter().fold(f64::INFINITY, f64::min);
                let r = xs.into_iter().fold(f64::NEG_INFINITY, f64::max);
                let t = ys.into_iter().fold(f64::INFINITY, f64::min);
                let b = ys.into_iter().fold(f64::NEG_INFINITY, f64::max);
                (l, t, 1.0, 1.0, (r - l).max(0.0), (b - t).max(0.0))
            } else {
                let resolved = self
                    .call("DOM.resolveNode", json!({"backendNodeId": backend}), Some(p_sid))
                    .await?;
                let obj_id = resolved["object"]["objectId"].as_str().ok_or("无法解析框架节点")?;
                let rect_res = self
                    .call(
                        "Runtime.callFunctionOn",
                        json!({
                            "objectId": obj_id,
                            "returnByValue": true,
                            "functionDeclaration": "function(){const r=this.getBoundingClientRect();const cs=getComputedStyle(this);const sx=this.offsetWidth?r.width/this.offsetWidth:1;const sy=this.offsetHeight?r.height/this.offsetHeight:1;const pl=parseFloat(cs.paddingLeft)||0,pt=parseFloat(cs.paddingTop)||0,pr=parseFloat(cs.paddingRight)||0,pb=parseFloat(cs.paddingBottom)||0;const bl=this.clientLeft||0,bt=this.clientTop||0;return [r.x+(bl+pl)*sx,r.y+(bt+pt)*sy,sx,sy,Math.max(0,(this.clientWidth-pl-pr)*sx),Math.max(0,(this.clientHeight-pt-pb)*sy)];}"
                        }),
                        Some(p_sid),
                    )
                    .await;
                let _ = self.call("Runtime.releaseObject", json!({"objectId": obj_id}), Some(p_sid)).await;
                let arr = rect_res?["result"]["value"].as_array().cloned().ok_or("框架坐标无效")?;
                (
                    arr.first().and_then(Value::as_f64).unwrap_or(0.0),
                    arr.get(1).and_then(Value::as_f64).unwrap_or(0.0),
                    arr.get(2).and_then(Value::as_f64).unwrap_or(1.0),
                    arr.get(3).and_then(Value::as_f64).unwrap_or(1.0),
                    arr.get(4).and_then(Value::as_f64).unwrap_or(f64::INFINITY),
                    arr.get(5).and_then(Value::as_f64).unwrap_or(f64::INFINITY),
                )
            };
            if has_clip {
                clip[0] = (fx + clip[0] * fsx).max(fx);
                clip[1] = (fy + clip[1] * fsy).max(fy);
                clip[2] = (fx + clip[2] * fsx).min(fx + fcw);
                clip[3] = (fy + clip[3] * fsy).min(fy + fch);
            } else {
                clip = [fx, fy, fx + fcw, fy + fch];
                has_clip = true;
            }
            ox = fx + ox * fsx;
            oy = fy + oy * fsy;
            sx *= fsx;
            sy *= fsy;
        }
        Ok((ox, oy, sx, sy, clip))
    }

    async fn fallback_ax_items(
        &self,
        tab_sid: &str,
        base_offset: u32,
        vw: f64,
        vh: f64,
        existing_items: &[Value],
        ax_routes: &mut HashMap<u32, AxRoute>,
    ) -> Vec<Value> {
        const ROLES: &[&str] = &[
            "button", "link", "textbox", "searchbox", "combobox", "checkbox", "radio", "switch", "tab", "menuitem", "option",
        ];
        const AX_VIS_OBJECT_GROUP: &str = "nova-ax-vis";
        const AX_BATCH_VIS_FN: &str = r#"function(vw, vh, ...els) {
  const isIgnored = n => !n || n.nodeType !== 1 || Boolean(n.closest && n.closest('[data-nova-ignore]'));
  const parentOf = n => n && (n.assignedSlot || n.parentElement || (n.getRootNode && n.getRootNode().host) || null);
  const containsInRoot = (anc, node) => {
    for (let cur = node; cur; cur = cur.assignedSlot || cur.parentElement || null) {
      if (cur === anc) return true;
    }
    return false;
  };
  const isHiddenClip = st => Boolean(
    st.clipPath && /inset\(\s*(?:100%|50%)|rect\(\s*0(?:px)?\s*,\s*0(?:px)?|circle\(\s*0(?:px|%)?\s*(?:at|\))/i.test(st.clipPath)
  );
  const isZeroScale = tr => {
    if (!tr || tr === 'none') return false;
    if (/\bscale(?:3d|x|y)?\(\s*0(?:\.0+)?(?:\s*,|\s*\))/i.test(tr)) return true;
    const m2 = tr.match(/^matrix\(\s*([^)]+)\)$/i);
    if (m2) {
      const p = m2[1].split(',').map(Number);
      if (p.length >= 4 && ((Math.abs(p[0]) < 1e-4 && Math.abs(p[1]) < 1e-4) || (Math.abs(p[2]) < 1e-4 && Math.abs(p[3]) < 1e-4))) return true;
    }
    const m3 = tr.match(/^matrix3d\(\s*([^)]+)\)$/i);
    if (m3) {
      const p = m3[1].split(',').map(Number);
      if (p.length >= 16 && (Math.hypot(p[0], p[1], p[2]) < 1e-4 || Math.hypot(p[4], p[5], p[6]) < 1e-4)) return true;
    }
    return false;
  };
  const styleCache = new WeakMap();
  const rectCache = new WeakMap();
  const styleOf = n => {
    let s = styleCache.get(n);
    if (!s) { s = getComputedStyle(n); styleCache.set(n, s); }
    return s;
  };
  const rectOf = n => {
    let r = rectCache.get(n);
    if (!r) { r = n.getBoundingClientRect(); rectCache.set(n, r); }
    return r;
  };
  const createsFixedBlock = st => Boolean(
    (st.transform && st.transform !== 'none')
    || (st.filter && st.filter !== 'none')
    || (st.perspective && st.perspective !== 'none')
    || (st.contain && /layout|paint|strict|content/.test(st.contain))
  );
  const ancClipFor = (startNode, isFixed) => {
    let l = 0, t = 0, ri = vw, b = vh;
    let skipOverflow = isFixed;
    let hops = 0;
    for (let n = startNode; n && n !== document.documentElement && ++hops < 64; n = parentOf(n)) {
      if (n.hidden || n.inert || (n.getAttribute && n.getAttribute('aria-hidden') === 'true') || (n.hasAttribute && n.hasAttribute('data-nova-ignore'))) {
        return null;
      }
      const st = styleOf(n);
      if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse'
          || parseFloat(st.opacity) <= 0.01 || isHiddenClip(st) || isZeroScale(st.transform)) {
        return null;
      }
      if (skipOverflow && createsFixedBlock(st)) skipOverflow = false;
      if (!skipOverflow && n !== document.body && /hidden|clip|scroll|auto/.test((st.overflow || '') + ' ' + (st.overflowX || '') + ' ' + (st.overflowY || ''))) {
        const r = rectOf(n);
        l = Math.max(l, r.left);
        t = Math.max(t, r.top);
        ri = Math.min(ri, r.right);
        b = Math.min(b, r.bottom);
        if (ri - l < 4 || b - t < 4) return null;
      }
      if (st.position === 'fixed') skipOverflow = true;
    }
    return [l, t, ri, b];
  };
  const stackAt = (root, x, y) => {
    if (!root) return null;
    if (typeof root.elementsFromPoint === 'function') return root.elementsFromPoint(x, y) || [];
    if (typeof root.elementFromPoint === 'function') {
      const h = root.elementFromPoint(x, y);
      return h ? [h] : [];
    }
    return null;
  };
  const isUnoccluded = (el, assocLabel, disabledPtrNone, x, y) => {
    let cur = el;
    let first = true;
    let hops = 0;
    while (cur && ++hops < 16) {
      const root = (cur.getRootNode && cur.getRootNode()) || document;
      const stack = stackAt(root, x, y);
      if (stack) {
        let top = null;
        for (let k = 0; k < stack.length; k++) {
          if (!isIgnored(stack[k])) { top = stack[k]; break; }
        }
        if (!top) {
          if (!document.hidden) return false;
        } else {
          const hitSelf = top === cur || containsInRoot(cur, top);
          const hitLabel = first && assocLabel && (top === assocLabel || containsInRoot(assocLabel, top));
          const hitCanvas = first && String(top.tagName || '').toUpperCase() === 'CANVAS' && containsInRoot(top, cur);
          const hitDisabledParent = first && disabledPtrNone && containsInRoot(top, cur);
          if (!hitSelf && !hitLabel && !hitCanvas && !hitDisabledParent) return false;
        }
      }
      cur = (root !== document && root.host) ? root.host : null;
      first = false;
    }
    return true;
  };
  return els.map(el => {
    if (!el || el.nodeType !== 1 || !el.isConnected) return null;
    if (el.hidden || el.inert || (el.getAttribute && el.getAttribute('aria-hidden') === 'true') || isIgnored(el)) return null;
    const tag = String(el.tagName || '').toUpperCase();
    const role = String((el.getAttribute && el.getAttribute('role')) || '').toLowerCase();
    const st = styleOf(el);
    if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || isZeroScale(st.transform)) return null;
    const checkable = tag === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
    const isDisabled = Boolean(el.disabled || (el.getAttribute && el.getAttribute('aria-disabled') === 'true'));
    const isDisabledSemantic = isDisabled && (tag === 'BUTTON' || tag === 'INPUT' || role === 'button');
    const zSelf = parseInt(st.zIndex, 10);
    const disabledPtrNone = isDisabledSemantic && st.pointerEvents === 'none' && !(Number.isFinite(zSelf) && zSelf < 0);
    const r = rectOf(el);
    const hiddenCheckable = checkable && (r.width < 2 || r.height < 2 || parseFloat(st.opacity) <= 0.01 || isHiddenClip(st));
    let target = el;
    let targetStyle = st;
    if (hiddenCheckable) {
      const assoc = (el.closest && el.closest('label')) || (el.labels && el.labels[0]) || null;
      if (!assoc || assoc === el || assoc.hidden || assoc.inert || (assoc.getAttribute && assoc.getAttribute('aria-hidden') === 'true')) return null;
      const lst = styleOf(assoc);
      if (!lst || lst.display === 'none' || lst.visibility === 'hidden' || lst.visibility === 'collapse'
          || parseFloat(lst.opacity) <= 0.01 || lst.pointerEvents === 'none' || isHiddenClip(lst) || isZeroScale(lst.transform)) return null;
      target = assoc;
      targetStyle = lst;
    } else {
      if (parseFloat(st.opacity) <= 0.01 || isHiddenClip(st)) return null;
      if (st.pointerEvents === 'none' && !checkable && !disabledPtrNone) return null;
    }
    const clip = ancClipFor(parentOf(target), targetStyle.position === 'fixed');
    if (!clip) return null;
    const tr = rectOf(target);
    if (tr.width < 4 || tr.height < 4) return null;
    const l = Math.max(clip[0], tr.left), t = Math.max(clip[1], tr.top);
    const ri = Math.min(clip[2], tr.right), b = Math.min(clip[3], tr.bottom);
    const cw = ri - l, ch = b - t;
    if (cw < 4 || ch < 4) return null;
    const cx = (l + ri) * 0.5, cy = (t + b) * 0.5;
    const assocLabel = checkable ? ((el.closest && el.closest('label')) || (el.labels && el.labels[0]) || null) : null;
    if (!isUnoccluded(target, assocLabel, disabledPtrNone, cx, cy)) return null;
    return { rect: [Math.round(l), Math.round(t), Math.round(cw), Math.round(ch)], x: Math.round(cx), y: Math.round(cy) };
  });
}"#;
        let is_dup_rect = |rects: &[[f64; 4]], l: f64, t: f64, w: f64, h: f64| -> bool {
            rects.iter().any(|er| {
                (er[0] - l).abs() <= 6.0 && (er[1] - t).abs() <= 6.0 && (er[2] - w).abs() <= 10.0 && (er[3] - h).abs() <= 10.0
            })
        };
        let mut out = Vec::new();
        let Ok(res) = self
            .call_opts("Accessibility.getFullAXTree", json!({"depth": 16}), Some(tab_sid), None, true, Duration::from_secs(3))
            .await
        else {
            return out;
        };
        let Some(nodes) = res["nodes"].as_array() else { return out; };
        let hidden_ids = collect_hidden_ax_node_ids(nodes);
        let mut candidates: Vec<(i64, String, String)> = Vec::new();
        for node in nodes {
            if candidates.len() >= 160 { break; }
            if node["ignored"] == true { continue; }
            if ax_node_has_hidden_prop(node)
                || ax_node_id_key(&node["nodeId"]).is_some_and(|nid| hidden_ids.contains(&nid))
            {
                continue;
            }
            let Some(backend_id) = node["backendDOMNodeId"].as_i64() else { continue; };
            let role = node["role"]["value"].as_str().unwrap_or_default().to_lowercase();
            if !ROLES.contains(&role.as_str()) { continue; }
            let name = clip(node["name"]["value"].as_str().unwrap_or_default(), 100);
            candidates.push((backend_id, role, name));
        }
        let mut existing_rects: Vec<[f64; 4]> = existing_items
            .iter()
            .filter_map(|it| {
                let a = it["rect"].as_array()?;
                if a.len() != 4 { return None; }
                Some([
                    a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?, a[3].as_f64()?,
                ])
            })
            .collect();
        struct BoxCandidate {
            backend_id: i64,
            role: String,
            name: String,
            l: f64,
            t: f64,
            w: f64,
            h: f64,
        }
        let mut box_candidates: Vec<BoxCandidate> = Vec::new();
        // 16-way parallel DOM.getBoxModel batches eliminate serial N+1 stalls on large AX trees!
        for chunk in candidates.chunks(16) {
            if box_candidates.len() >= 64 { break; }
            let futs = chunk.iter().map(|(bid, _, _)| async move {
                self.call_opts("DOM.getBoxModel", json!({"backendNodeId": bid}), Some(tab_sid), None, true, Duration::from_millis(900))
                    .await
                    .ok()
            });
            let results = futures_util::future::join_all(futs).await;
            for ((backend_id, role, name), bm_opt) in chunk.iter().zip(results) {
                if box_candidates.len() >= 64 { break; }
                let Some(bm) = bm_opt else { continue; };
                let quad = bm["model"]["border"].as_array().or_else(|| bm["model"]["content"].as_array());
                let Some(q) = quad.filter(|a| a.len() >= 8) else { continue; };
                let xs = [0, 2, 4, 6].map(|i| q[i].as_f64().unwrap_or(0.0));
                let ys = [1, 3, 5, 7].map(|i| q[i].as_f64().unwrap_or(0.0));
                let (l, r) = (xs.into_iter().fold(f64::INFINITY, f64::min), xs.into_iter().fold(f64::NEG_INFINITY, f64::max));
                let (t, b) = (ys.into_iter().fold(f64::INFINITY, f64::min), ys.into_iter().fold(f64::NEG_INFINITY, f64::max));
                let (w, h) = (r - l, b - t);
                if w < 4.0 || h < 4.0 || r <= 0.0 || l >= vw || b <= 0.0 || t >= vh {
                    continue;
                }
                if is_dup_rect(&existing_rects, l, t, w, h) {
                    continue;
                }
                box_candidates.push(BoxCandidate {
                    backend_id: *backend_id,
                    role: role.clone(),
                    name: name.clone(),
                    l,
                    t,
                    w,
                    h,
                });
            }
        }
        if box_candidates.is_empty() {
            return out;
        }
        // Single batched in-page visibility / ancestor-clip / occlusion verification drops ghost boxes.
        let resolve_futs = box_candidates.iter().map(|c| async move {
            self.call_opts(
                "DOM.resolveNode",
                json!({"backendNodeId": c.backend_id, "objectGroup": AX_VIS_OBJECT_GROUP}),
                Some(tab_sid),
                None,
                true,
                Duration::from_millis(800),
            )
            .await
            .ok()
            .and_then(|v| v["object"]["objectId"].as_str().map(String::from))
        });
        let resolved_ids = futures_util::future::join_all(resolve_futs).await;
        let mut verified: Vec<Option<([f64; 4], f64, f64)>> = vec![None; box_candidates.len()];
        let mut with_obj: Vec<(usize, String)> = Vec::new();
        let mut without_obj: Vec<usize> = Vec::new();
        for (idx, oid_opt) in resolved_ids.into_iter().enumerate() {
            if let Some(oid) = oid_opt {
                with_obj.push((idx, oid));
            } else {
                without_obj.push(idx);
            }
        }
        let parse_vis_entry = |v: &Value| -> Option<([f64; 4], f64, f64)> {
            let r = v.get("rect")?.as_array()?;
            if r.len() != 4 { return None; }
            let rect = [r[0].as_f64()?, r[1].as_f64()?, r[2].as_f64()?, r[3].as_f64()?];
            let x = v.get("x").and_then(Value::as_f64).unwrap_or_else(|| (rect[0] + rect[2] * 0.5).round());
            let y = v.get("y").and_then(Value::as_f64).unwrap_or_else(|| (rect[1] + rect[3] * 0.5).round());
            Some((rect, x, y))
        };
        if !with_obj.is_empty() {
            let mut call_args = Vec::with_capacity(with_obj.len() + 2);
            call_args.push(json!({"value": vw}));
            call_args.push(json!({"value": vh}));
            for (_, oid) in &with_obj {
                call_args.push(json!({"objectId": oid}));
            }
            let batch_res = self
                .call_opts(
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": with_obj[0].1,
                        "functionDeclaration": AX_BATCH_VIS_FN,
                        "arguments": call_args,
                        "returnByValue": true,
                    }),
                    Some(tab_sid),
                    None,
                    true,
                    Duration::from_millis(1500),
                )
                .await
                .ok();
            let batch_arr = batch_res
                .as_ref()
                .and_then(|v| v["result"]["value"].as_array())
                .filter(|a| a.len() == with_obj.len());
            if let Some(arr) = batch_arr {
                for ((idx, _), item) in with_obj.iter().zip(arr.iter()) {
                    verified[*idx] = parse_vis_entry(item);
                }
            } else {
                let single_futs = with_obj.iter().map(|(_, oid)| async move {
                    self.call_opts(
                        "Runtime.callFunctionOn",
                        json!({
                            "objectId": oid,
                            "functionDeclaration": AX_BATCH_VIS_FN,
                            "arguments": [{"value": vw}, {"value": vh}, {"objectId": oid}],
                            "returnByValue": true,
                        }),
                        Some(tab_sid),
                        None,
                        true,
                        Duration::from_millis(900),
                    )
                    .await
                    .ok()
                });
                let singles = futures_util::future::join_all(single_futs).await;
                for ((idx, _), res_opt) in with_obj.iter().zip(singles.into_iter()) {
                    verified[*idx] = res_opt
                        .as_ref()
                        .and_then(|v| v["result"]["value"].as_array())
                        .and_then(|a| a.first())
                        .and_then(parse_vis_entry);
                }
            }
            let _ = self
                .call_opts(
                    "Runtime.releaseObjectGroup",
                    json!({"objectGroup": AX_VIS_OBJECT_GROUP}),
                    Some(tab_sid),
                    None,
                    true,
                    Duration::from_millis(500),
                )
                .await;
        }
        if !without_obj.is_empty() {
            let boxes_json = json!(without_obj
                .iter()
                .map(|&idx| {
                    let c = &box_candidates[idx];
                    [c.l, c.t, c.w, c.h]
                })
                .collect::<Vec<_>>());
            let expr = format!(
                r#"((boxes) => {{
  const isIgnored = n => !n || n.nodeType !== 1 || Boolean(n.closest && n.closest('[data-nova-ignore]'));
  const isVisible = n => {{
    let hops = 0;
    for (let cur = n; cur && cur !== document.documentElement && ++hops < 64; cur = cur.assignedSlot || cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null) {{
      if (cur.hidden || cur.inert || (cur.getAttribute && cur.getAttribute('aria-hidden') === 'true')) return false;
      const st = getComputedStyle(cur);
      if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || parseFloat(st.opacity) <= 0.01) return false;
    }}
    return true;
  }};
  const isOpaqueHost = n => {{
    if (!n || n.nodeType !== 1) return false;
    const tag = String(n.tagName || '').toUpperCase();
    if (tag === 'CANVAS' || tag === 'EMBED' || tag === 'OBJECT') return isVisible(n);
    if (tag.includes('-') && !n.shadowRoot) return isVisible(n);
    if (!n.shadowRoot && n.childElementCount === 0 && /^(DIV|SECTION|ARTICLE|MAIN|ASIDE)$/.test(tag) && !(n.textContent || '').trim()) {{
      return isVisible(n);
    }}
    return false;
  }};
  return boxes.map(([l, t, w, h]) => {{
    const cx = l + w * 0.5, cy = t + h * 0.5;
    const stack = typeof document.elementsFromPoint === 'function'
      ? (document.elementsFromPoint(cx, cy) || [])
      : (typeof document.elementFromPoint === 'function' ? [document.elementFromPoint(cx, cy)].filter(Boolean) : []);
    let top = null;
    for (let i = 0; i < stack.length; i++) {{
      if (!isIgnored(stack[i])) {{ top = stack[i]; break; }}
    }}
    return top ? isOpaqueHost(top) : false;
  }});
}})({boxes_json})"#
            );
            if let Ok(fb) = self
                .call_opts(
                    "Runtime.evaluate",
                    json!({"expression": expr, "returnByValue": true}),
                    Some(tab_sid),
                    None,
                    true,
                    Duration::from_millis(1200),
                )
                .await
            {
                if let Some(flags) = fb["result"]["value"].as_array().filter(|a| a.len() == without_obj.len()) {
                    for (&idx, flag) in without_obj.iter().zip(flags.iter()) {
                        if flag.as_bool() == Some(true) {
                            let c = &box_candidates[idx];
                            verified[idx] = Some((
                                [c.l.round(), c.t.round(), c.w.round(), c.h.round()],
                                (c.l + c.w * 0.5).round(),
                                (c.t + c.h * 0.5).round(),
                            ));
                        }
                    }
                }
            }
        }
        let mut id = base_offset;
        for (c, vis_opt) in box_candidates.into_iter().zip(verified.into_iter()) {
            if out.len() >= 40 { break; }
            let Some((rect, cx, cy)) = vis_opt else { continue; };
            let [rl, rt, rw, rh] = rect;
            if rw < 4.0 || rh < 4.0 || rl + rw <= 0.0 || rl >= vw || rt + rh <= 0.0 || rt >= vh {
                continue;
            }
            if is_dup_rect(&existing_rects, rl, rt, rw, rh) {
                continue;
            }
            existing_rects.push(rect);
            id += 1;
            ax_routes.insert(
                id,
                AxRoute { backend_node_id: c.backend_id, x: cx, y: cy, rect, role: c.role.clone(), name: c.name.clone() },
            );
            let mut entry = json!({
                "id": id,
                "role": c.role,
                "name": c.name,
                "x": cx,
                "y": cy,
                "rect": rect,
                "inView": true,
            });
            if matches!(c.role.as_str(), "textbox" | "searchbox" | "combobox") {
                entry["editable"] = json!(true);
            }
            out.push(entry);
        }
        out
    }

    fn dialog_raw_view(&self, tag: &str, saved_cursor: Option<(f64, f64)>, dialog: Value, file_chooser: Option<Value>) -> RawView {
        let tab = self.list_tabs().into_iter().find(|t| t.tag == tag);
        let kind = dialog["type"].as_str().unwrap_or("dialog");
        let msg = dialog["message"].as_str().unwrap_or_default();
        RawView {
            url: tab.as_ref().map(|t| t.url.clone()).unwrap_or_default(),
            title: tab.as_ref().map(|t| t.title.clone()).unwrap_or_default(),
            ready_state: "interactive".into(),
            viewport: [HEADLESS_WINDOW_WIDTH as f64, HEADLESS_WINDOW_HEIGHT as f64, 1.0],
            viewport_screen_rect: None,
            scroll: [0.0, 0.0, HEADLESS_WINDOW_WIDTH as f64, HEADLESS_WINDOW_HEIGHT as f64],
            scroll_info: None,
            cursor: saved_cursor.map(|(x, y)| [x, y]),
            focused: None,
            overlay: None,
            items: Vec::new(),
            text: format!("[原生浏览器弹窗 ({kind})] {msg}\n请使用 browser_act 的 op=\"dialog\"（accept=true/false，可选 promptText）处理该弹窗。"),
            observe_ms: 0,
            screenshot_b64: None,
            screenshot_bytes: None,
            screenshot_error: Some("原生弹窗阻塞中，处理弹窗后自动恢复截图".into()),
            zoom_css: None,
            zoom_clipped: None,
            visual_viewport: None,
            dialog: Some(dialog),
            file_chooser,
            auth_gate: None,
            loading_hint: None,
            virtual_grid: None,
            pdf_info: None,
            frames: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub(crate) async fn view(&self, tag: &str, opts: &ViewOptions) -> Result<RawView, String> {
        self.view_cancellable(tag, opts, None).await
    }

    pub(crate) async fn view_cancellable(&self, tag: &str, opts: &ViewOptions, cancelled: Option<&AtomicBool>) -> Result<RawView, String> {
        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("操作已取消".into());
        }
        let sid = self.ensure_session(tag).await?;
        let main_frame = self.main_frame(&sid)?;
        let (saved_cursor, open_dialog, open_fc) = {
            let mut sessions = self.inner.sessions.lock().unwrap();
            if let Some(m) = sessions.get_mut(&sid) {
                m.cursor_active = true;
                (m.cursor, m.dialog.clone(), m.file_chooser.clone())
            } else {
                (None, None, None)
            }
        };

        // If a native JS dialog is blocking the renderer, report immediately without hanging in Runtime.evaluate!
        if let Some(dialog) = open_dialog {
            return Ok(self.dialog_raw_view(tag, saved_cursor, dialog, open_fc));
        }

        // Optional zoom_id resolution before fresh observe (uses existing live WeakRef).
        let mut zoom_css = opts.zoom_rect;
        if let Some(zid) = opts.zoom_id {
            if let Ok(resolved) = self.resolve_element(&sid, zid, "").await {
                if let Some(arr) = resolved["rect"].as_array() {
                    if arr.len() == 4 {
                        zoom_css = Some([
                            arr[0].as_f64().unwrap_or(0.0),
                            arr[1].as_f64().unwrap_or(0.0),
                            arr[2].as_f64().unwrap_or(0.0),
                            arr[3].as_f64().unwrap_or(0.0),
                        ]);
                    }
                }
            }
        }

        // Fold cursor.show into observe() to eliminate 1 CDP RTT on every view/act!
        let mut obs_arg = json!({
            "scope": opts.scope.as_deref().unwrap_or("viewport"),
            "query": opts.query.as_deref().unwrap_or(""),
            "maxItems": opts.max_items.unwrap_or(100),
            "maxTextChars": opts.max_text_chars.unwrap_or(3000),
            "idOffset": 0,
            "showCursor": true
        });
        if let Some((cx, cy)) = saved_cursor {
            obs_arg["cursorX"] = json!(cx);
            obs_arg["cursorY"] = json!(cy);
        }

        let is_auto_shot = opts.screenshot_auto;
        let want_eager_shot = opts.screenshot && !is_auto_shot;

        // Optical GPU zoom: when zoom_css is requested, query scroll + viewport so clip is scroll-exact!
        let mut zoom_clipped: Option<[f64; 4]> = None;
        let mut zoom_shot_clip: Option<Value> = None;
        if let Some([zx, zy, zw, zh]) = zoom_css {
            if zw >= 8.0 && zh >= 8.0 {
                if let Ok(zmeta) = self
                    .call_opts(
                        "Runtime.evaluate",
                        json!({
                            "expression": "[window.scrollX||0,window.scrollY||0,window.innerWidth||1500,window.innerHeight||760,window.devicePixelRatio||1,window.visualViewport?.scale||1]",
                            "returnByValue": true,
                            "silent": true
                        }),
                        Some(&sid),
                        cancelled,
                        true,
                        Duration::from_millis(1200),
                    )
                    .await
                {
                    if let Some(arr) = zmeta["result"]["value"].as_array().filter(|a| a.len() >= 6) {
                        let vv_scale = arr[5].as_f64().unwrap_or(1.0);
                        if vv_scale <= 1.01 {
                            let doc_sx = arr[0].as_f64().unwrap_or(0.0);
                            let doc_sy = arr[1].as_f64().unwrap_or(0.0);
                            let z_vw = arr[2].as_f64().unwrap_or(HEADLESS_WINDOW_WIDTH as f64);
                            let z_vh = arr[3].as_f64().unwrap_or(HEADLESS_WINDOW_HEIGHT as f64);
                            let z_dpr = arr[4].as_f64().unwrap_or(1.0).max(1.0);
                            let pad_x = (zw * 0.15).max(24.0);
                            let pad_y = (zh * 0.15).max(24.0);
                            let cx = (zx - pad_x).max(0.0).round();
                            let cy = (zy - pad_y).max(0.0).round();
                            let cw = (zw + pad_x * 2.0).min(z_vw - cx).max(16.0).round();
                            let ch = (zh + pad_y * 2.0).min(z_vh - cy).max(16.0).round();
                            if cw >= 16.0 && ch >= 16.0 {
                                let opt_scale = (1280.0 / cw).min(900.0 / ch).clamp(1.0, 3.0);
                                zoom_shot_clip = Some(json!({
                                    "x": doc_sx + cx,
                                    "y": doc_sy + cy,
                                    "width": cw,
                                    "height": ch,
                                    "scale": (opt_scale / z_dpr).max(1.0),
                                }));
                                zoom_clipped = Some([cx, cy, cw, ch]);
                            }
                        }
                    }
                }
            }
        }

        // Run read-only DOM observation and JPEG screenshot capture concurrently (when eager)!
        let clip_for_shot = zoom_shot_clip.clone();
        let shot_fut = async {
            if want_eager_shot {
                let mut params = json!({"format": "jpeg", "quality": 85, "fromSurface": true, "optimizeForSpeed": true});
                if let Some(ref c) = clip_for_shot {
                    params["clip"] = c.clone();
                }
                match self
                    .call_opts(
                        "Page.captureScreenshot",
                        params,
                        Some(&sid),
                        cancelled,
                        true,
                        Duration::from_secs(12),
                    )
                    .await
                {
                    Ok(mut shot) => {
                        let data = shot.as_object_mut().and_then(|o| o.remove("data")).and_then(|v| match v {
                            Value::String(s) => Some(s),
                            _ => None,
                        });
                        (data, None, clip_for_shot.is_some())
                    }
                    Err(_) if clip_for_shot.is_some() => match self
                        .call_opts(
                            "Page.captureScreenshot",
                            json!({"format": "jpeg", "quality": 85, "fromSurface": true, "optimizeForSpeed": true}),
                            Some(&sid),
                            cancelled,
                            true,
                            Duration::from_secs(12),
                        )
                        .await
                    {
                        Ok(mut shot) => {
                            let data = shot.as_object_mut().and_then(|o| o.remove("data")).and_then(|v| match v {
                                Value::String(s) => Some(s),
                                _ => None,
                            });
                            (data, None, false)
                        }
                        Err(err) => (None, Some(err), false),
                    },
                    Err(err) if err == DIALOG_INTERRUPTED => (None, Some("原生弹窗阻塞中，处理弹窗后自动恢复截图".into()), false),
                    Err(err) => (None, Some(err), false),
                }
            } else {
                (None, None, false)
            }
        };

        let obs_fut = async {
            let main_val = self
                .eval_in_frame_opts(&sid, &sid, &main_frame, &format!("__novaBrowser.observe({obs_arg})"), cancelled, Duration::from_secs(12))
                .await?;

            let mut items = main_val["items"].as_array().cloned().unwrap_or_default();
            let mut text = main_val["text"].as_str().unwrap_or_default().to_string();
            let mut overlay = (!main_val["overlay"].is_null()).then(|| main_val["overlay"].clone());
            let mut scroll_info = (!main_val["scrollInfo"].is_null()).then(|| main_val["scrollInfo"].clone());
            let mut frame_routes: HashMap<u32, FrameRoute> = HashMap::new();
            let mut all_frames_map: HashMap<String, FrameRoute> = HashMap::new();
            let mut frames_summary: Vec<Value> = Vec::new();
            let mut ax_routes: HashMap<u32, AxRoute> = HashMap::new();
            let mut overlay_frame: Option<FrameRoute> = None;
            let mut scroll_frame: Option<FrameRoute> = None;

            if main_val["hasIframes"] == true {
                let _ = self
                    .call(
                        "Target.setAutoAttach",
                        json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                        Some(&sid),
                    )
                    .await;
                // Recursively ensure auto-attach on already-attached OOPIFs (3+ nesting levels)!
                let existing_child_sids: Vec<String> = self
                    .inner
                    .sessions
                    .lock()
                    .unwrap()
                    .get(&sid)
                    .map(|m| m.child_sessions.values().cloned().collect())
                    .unwrap_or_default();
                let rec_futs = existing_child_sids.iter().map(|csid| async move {
                    let _ = self
                        .call(
                            "Target.setAutoAttach",
                            json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                            Some(csid),
                        )
                        .await;
                });
                let _ = futures_util::future::join_all(rec_futs).await;

                if let Ok(tree) = self.call("Page.getFrameTree", json!({}), Some(&sid)).await {
                    let mut children: Vec<(String, Option<String>, Vec<(String, Option<String>)>, String, String)> = Vec::new();
                    let mut frame_sessions: HashMap<String, (Option<String>, Vec<(String, Option<String>)>)> = HashMap::new();
                    collect_child_frames_with_map(&tree["frameTree"], None, &[], &mut children, &mut frame_sessions);
                    // Resolve nested OOPIF parent chains (up to 6 nesting levels) via frame.parentId
                    let child_sids: Vec<String> = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .map(|m| m.child_sessions.values().cloned().collect())
                        .unwrap_or_default();
                    let oopif_futs = child_sids.into_iter().map(|csid| async move {
                        let ctree = self.call("Page.getFrameTree", json!({}), Some(&csid)).await.ok()?;
                        Some((csid, ctree["frameTree"].clone()))
                    });
                    let mut pending_oopif: Vec<(String, Value)> = futures_util::future::join_all(oopif_futs)
                        .await
                        .into_iter()
                        .flatten()
                        .collect();
                    for pass in 0..6 {
                        if pending_oopif.is_empty() { break; }
                        let mut remaining = Vec::new();
                        for (csid, ftree) in pending_oopif {
                            let Some(fid) = ftree["frame"]["id"].as_str().map(str::to_string) else { continue; };
                            let pid = ftree["frame"]["parentId"].as_str();
                            let furl = ftree["frame"]["url"].as_str().unwrap_or_default().to_string();
                            let ftitle = ftree["frame"]["name"].as_str().unwrap_or_default().to_string();
                            let parent_info = pid.and_then(|p| frame_sessions.get(p).cloned());
                            if pid.is_some() && parent_info.is_none() && pass < 5 {
                                remaining.push((csid, ftree));
                                continue;
                            }
                            let (parent_sid, mut chain) = match parent_info {
                                Some((ps, pchain)) => (ps, pchain),
                                None => (None, Vec::new()),
                            };
                            chain.insert(0, (fid.clone(), parent_sid));
                            if let Some(existing) = children.iter_mut().find(|c| c.0 == fid) {
                                if existing.1.is_none() {
                                    *existing = (fid.clone(), Some(csid.clone()), chain.clone(), furl, ftitle);
                                }
                            } else {
                                children.push((fid.clone(), Some(csid.clone()), chain.clone(), furl, ftitle));
                            }
                            collect_child_frames_with_map(&ftree, Some(csid), &chain, &mut children, &mut frame_sessions);
                        }
                        pending_oopif = remaining;
                    }
                    for (fid, cdp_sid, chain, furl, ftitle) in &children {
                        all_frames_map.insert(
                            fid.clone(),
                            FrameRoute {
                                frame_id: fid.clone(),
                                session_id: cdp_sid.clone(),
                                parent_chain: chain.clone(),
                                url: furl.clone(),
                                title: ftitle.clone(),
                            },
                        );
                        let mut fobj = json!({ "frameId": fid, "url": clip(furl, 160) });
                        if !ftitle.is_empty() {
                            fobj["title"] = json!(clip(ftitle, 60));
                        }
                        frames_summary.push(fobj);
                    }
                    let top_vw = main_val["viewport"].get(0).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_WIDTH as f64);
                    let top_vh = main_val["viewport"].get(1).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_HEIGHT as f64);
                    let scope_all = opts.scope.as_deref() == Some("all");
                    let measure_futs = children.into_iter().take(16).map(|(fid, cdp_sid, chain, furl, ftitle)| {
                        let tab_sid = sid.clone();
                        async move {
                            let (ox, oy, sx, sy, clip_rect) = self.iframe_transform(&tab_sid, &chain).await.ok()?;
                            let vl = clip_rect[0].max(0.0);
                            let vt = clip_rect[1].max(0.0);
                            let vr = clip_rect[2].min(top_vw);
                            let vb = clip_rect[3].min(top_vh);
                            if !scope_all && ((vr - vl) < 24.0 || (vb - vt) < 24.0) {
                                return None;
                            }
                            let area = (vr - vl).max(0.0) * (vb - vt).max(0.0);
                            Some((area, fid, cdp_sid, chain, furl, ftitle, ox, oy, sx, sy, clip_rect))
                        }
                    });
                    let mut measured: Vec<_> = futures_util::future::join_all(measure_futs)
                        .await
                        .into_iter()
                        .flatten()
                        .collect();
                    measured.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                    measured.truncate(6);

                    let max_main_id = main_val["maxId"].as_u64().unwrap_or(0) as u32;
                    let base_offset = max_main_id.max(items.iter().filter_map(|i| i["id"].as_u64()).max().unwrap_or(0) as u32);
                    let scope_str = opts.scope.as_deref().unwrap_or("viewport");
                    let query_str = opts.query.as_deref().unwrap_or("");
                    let futs = measured.into_iter().enumerate().map(|(idx, (_, fid, cdp_sid, chain, furl, ftitle, ox, oy, sx, sy, clip_rect))| {
                        let tab_sid = sid.clone();
                        async move {
                            let target_sid = cdp_sid.as_deref().unwrap_or(&tab_sid);
                            let f_arg = json!({
                                "scope": scope_str,
                                "query": query_str,
                                "maxItems": 40,
                                "maxTextChars": 1000,
                                "idOffset": base_offset + (idx as u32) * 128
                            });
                            let fval = self
                                .eval_in_frame(&tab_sid, target_sid, &fid, &format!("__novaBrowser.observe({f_arg})"))
                                .await
                                .ok()?;
                            Some((fid, cdp_sid, chain, furl, ftitle, ox, oy, sx, sy, clip_rect, fval))
                        }
                    });
                    for entry in futures_util::future::join_all(futs).await.into_iter().flatten() {
                        let (fid, cdp_sid, chain, furl, ftitle, ox, oy, sx, sy, clip_rect, fval) = entry;
                        let route_obj = FrameRoute {
                            frame_id: fid,
                            session_id: cdp_sid,
                            parent_chain: chain,
                            url: furl,
                            title: ftitle,
                        };
                        if let Some(fitems) = fval["items"].as_array() {
                            for mut item in fitems.iter().cloned() {
                                if let Some(id) = item["id"].as_u64().map(|n| n as u32) {
                                    let lx = item["x"].as_f64().unwrap_or(0.0);
                                    let ly = item["y"].as_f64().unwrap_or(0.0);
                                    let tx = ox + lx * sx;
                                    let ty = oy + ly * sy;
                                    if !scope_all && (tx < clip_rect[0] || tx > clip_rect[2] || ty < clip_rect[1] || ty > clip_rect[3]
                                        || tx < 0.0 || tx > top_vw || ty < 0.0 || ty > top_vh)
                                    {
                                        continue;
                                    }
                                    item["x"] = json!(tx.round());
                                    item["y"] = json!(ty.round());
                                    if let Some(r) = item["rect"].as_array() {
                                        if r.len() == 4 {
                                            item["rect"] = json!([
                                                (ox + r[0].as_f64().unwrap_or(0.0) * sx).round(),
                                                (oy + r[1].as_f64().unwrap_or(0.0) * sy).round(),
                                                (r[2].as_f64().unwrap_or(0.0) * sx).round(),
                                                (r[3].as_f64().unwrap_or(0.0) * sy).round(),
                                            ]);
                                        }
                                    }
                                    frame_routes.insert(id, route_obj.clone());
                                    items.push(item);
                                }
                            }
                        }
                        if overlay.is_none() && !fval["overlay"].is_null() {
                            let mut fov = fval["overlay"].clone();
                            if let Some(r) = fov["rect"].as_array().filter(|a| a.len() == 4) {
                                fov["rect"] = json!([
                                    (ox + r[0].as_f64().unwrap_or(0.0) * sx).round(),
                                    (oy + r[1].as_f64().unwrap_or(0.0) * sy).round(),
                                    (r[2].as_f64().unwrap_or(0.0) * sx).round(),
                                    (r[3].as_f64().unwrap_or(0.0) * sy).round(),
                                ]);
                            }
                            if let Some(pt) = fov["outsidePoint"].as_array().filter(|a| a.len() == 2) {
                                fov["outsidePoint"] = json!([
                                    (ox + pt[0].as_f64().unwrap_or(0.0) * sx).round(),
                                    (oy + pt[1].as_f64().unwrap_or(0.0) * sy).round(),
                                ]);
                            }
                            if let Some(pt) = fov["closePoint"].as_array().filter(|a| a.len() == 2) {
                                fov["closePoint"] = json!([
                                    (ox + pt[0].as_f64().unwrap_or(0.0) * sx).round(),
                                    (oy + pt[1].as_f64().unwrap_or(0.0) * sy).round(),
                                ]);
                            }
                            overlay = Some(fov);
                            overlay_frame = Some(route_obj.clone());
                        }
                        let fvp_w = fval["viewport"].get(0).and_then(Value::as_f64).unwrap_or(0.0) * sx;
                        let fvp_h = fval["viewport"].get(1).and_then(Value::as_f64).unwrap_or(0.0) * sy;
                        let f_more = fval["scrollInfo"]["moreBelow"].as_i64().unwrap_or(0);
                        let cur_more = scroll_info.as_ref().and_then(|s| s["moreBelow"].as_i64()).unwrap_or(0);
                        if cur_more <= 80 && f_more > 80 && fvp_w >= 300.0 && fvp_h >= 200.0 {
                            if scroll_frame.is_none() || f_more > cur_more {
                                scroll_info = Some(fval["scrollInfo"].clone());
                                scroll_frame = Some(route_obj);
                            }
                        }
                        if let Some(ftxt) = fval["text"].as_str().filter(|s| !s.is_empty()) {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(ftxt);
                        }
                    }
                }
            }

            // Closed Shadow DOM fallback via 16-way parallel CDP AXTree (covers both Web Components & opaque <div> hosts)
            if (items.len() < 3 && main_val["hasCustomElements"] == true) || main_val["hasOpaqueContainers"] == true {
                let top_vw = main_val["viewport"].get(0).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_WIDTH as f64);
                let top_vh = main_val["viewport"].get(1).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_HEIGHT as f64);
                let base_offset = items.iter().filter_map(|i| i["id"].as_u64()).max().unwrap_or(0) as u32;
                let ax_items = self.fallback_ax_items(&sid, base_offset, top_vw, top_vh, &items, &mut ax_routes).await;
                items.extend(ax_items);
            }

            if let Some(meta) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                meta.frame_routes = frame_routes;
                meta.all_frames = all_frames_map;
                let active_net = prune_in_flight_xhr(meta);
                if main_val["hasIframes"] == true || !text.trim().is_empty() || active_net == 0 {
                    meta.frames_dirty = false;
                }
                meta.ax_routes = ax_routes;
                meta.overlay_frame = overlay_frame;
                meta.scroll_frame = scroll_frame;
            }
            Ok::<_, String>((main_val, items, text, overlay, scroll_info, frames_summary))
        };

        let (obs_res, (mut screenshot_b64, mut screenshot_error, used_zoom_clip)) = tokio::join!(obs_fut, shot_fut);
        if !used_zoom_clip {
            zoom_clipped = None;
        }
        let (main_val, items, text, overlay, scroll_info, frames_summary) = match obs_res {
            Ok(v) => v,
            Err(err) if err == DIALOG_INTERRUPTED => {
                let (dlg, fc) = {
                    let s = self.inner.sessions.lock().unwrap();
                    s.get(&sid).map(|m| (m.dialog.clone(), m.file_chooser.clone())).unwrap_or((None, None))
                };
                if let Some(d) = dlg {
                    return Ok(self.dialog_raw_view(tag, saved_cursor, d, fc));
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };

        let (dialog, file_chooser, active_reqs) = {
            let mut sessions = self.inner.sessions.lock().unwrap();
            sessions
                .get_mut(&sid)
                .map(|m| {
                    let active = prune_in_flight_xhr(m);
                    (m.dialog.clone(), m.file_chooser.clone(), active)
                })
                .unwrap_or((None, None, 0))
        };
        let cur_url = main_val["url"].as_str().unwrap_or_default().to_string();
        let auth_gate = (!main_val["authGate"].is_null()).then(|| main_val["authGate"].clone());
        let pdf_info = (!main_val["pdfInfo"].is_null()).then(|| main_val["pdfInfo"].clone());
        let virtual_grid = (!main_val["virtualGrid"].is_null()).then(|| main_val["virtualGrid"].clone());
        let mut loading_hint = (!main_val["loadingHint"].is_null()).then(|| main_val["loadingHint"].clone());
        if active_reqs > 0 {
            let mut obj = loading_hint.unwrap_or_else(|| json!({}));
            obj["activeRequests"] = json!(active_reqs);
            loading_hint = Some(obj);
        }

        // Text-First Auto screenshot mode (B2): capture pixels only when a visual trigger fired!
        if is_auto_shot && dialog.is_none() && !cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            let need_visual = !opts.has_prev_shot
                || opts.prev_url.as_deref().is_some_and(|u| !u.is_empty() && u != cur_url)
                || overlay.is_some()
                || (opts.prev_overlay && overlay.is_none())
                || items.iter().any(|i| i.get("canvas").is_some())
                || items.len() < 3
                || auth_gate.is_some()
                || pdf_info.is_some()
                || file_chooser.is_some();
            if need_visual {
                match self
                    .call_opts(
                        "Page.captureScreenshot",
                        json!({"format": "jpeg", "quality": 85, "fromSurface": true, "optimizeForSpeed": true}),
                        Some(&sid),
                        cancelled,
                        true,
                        Duration::from_secs(12),
                    )
                    .await
                {
                    Ok(mut shot) => {
                        screenshot_b64 = shot.as_object_mut().and_then(|o| o.remove("data")).and_then(|v| match v {
                            Value::String(s) => Some(s),
                            _ => None,
                        });
                    }
                    Err(err) => screenshot_error = Some(err),
                }
            }
        }

        let vp = main_val["viewport"].as_array();
        let viewport = [
            vp.and_then(|a| a.first()).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_WIDTH as f64),
            vp.and_then(|a| a.get(1)).and_then(Value::as_f64).unwrap_or(HEADLESS_WINDOW_HEIGHT as f64),
            vp.and_then(|a| a.get(2)).and_then(Value::as_f64).unwrap_or(1.0),
        ];
        let sc = main_val["scroll"].as_array();
        let scroll = [
            sc.and_then(|a| a.first()).and_then(Value::as_f64).unwrap_or(0.0),
            sc.and_then(|a| a.get(1)).and_then(Value::as_f64).unwrap_or(0.0),
            sc.and_then(|a| a.get(2)).and_then(Value::as_f64).unwrap_or(viewport[0]),
            sc.and_then(|a| a.get(3)).and_then(Value::as_f64).unwrap_or(viewport[1]),
        ];
        let cursor = main_val["cursor"].as_array().and_then(|a| {
            Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?])
        });
        let visual_viewport = main_val["visualViewport"].as_array().and_then(|a| {
            Some([
                a.first()?.as_f64()?,
                a.get(1)?.as_f64()?,
                a.get(2)?.as_f64()?,
                a.get(3)?.as_f64()?,
            ])
        });

        Ok(RawView {
            url: cur_url,
            title: main_val["title"].as_str().unwrap_or_default().to_string(),
            ready_state: main_val["readyState"].as_str().unwrap_or("complete").to_string(),
            viewport,
            viewport_screen_rect: None,
            scroll,
            scroll_info,
            cursor,
            focused: (!main_val["focused"].is_null()).then(|| main_val["focused"].clone()),
            overlay,
            items,
            text,
            observe_ms: main_val["observeMs"].as_u64().unwrap_or(0),
            screenshot_b64,
            screenshot_bytes: None,
            screenshot_error,
            zoom_css: if zoom_clipped.is_some() { None } else { zoom_css },
            zoom_clipped,
            visual_viewport,
            dialog,
            file_chooser,
            auth_gate,
            loading_hint,
            virtual_grid,
            pdf_info,
            frames: frames_summary,
        })
    }

    async fn resolve_element(&self, tab_sid: &str, id: u32, action_kind: &str) -> Result<Value, String> {
        let (ax_route, route) = {
            let sessions = self.inner.sessions.lock().unwrap();
            let meta = sessions.get(tab_sid);
            (
                meta.and_then(|m| m.ax_routes.get(&id).cloned()),
                meta.and_then(|m| m.frame_routes.get(&id).cloned()),
            )
        };
        if let Some(ax) = ax_route {
            let mut bm = self.call("DOM.getBoxModel", json!({"backendNodeId": ax.backend_node_id}), Some(tab_sid)).await.ok();
            let has_quad = |v: &Option<Value>| {
                v.as_ref().and_then(|b| b["model"]["content"].as_array().or_else(|| b["model"]["border"].as_array())).is_some_and(|a| a.len() >= 8)
            };
            if !has_quad(&bm) {
                let _ = self.call("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": ax.backend_node_id}), Some(tab_sid)).await;
                bm = self.call("DOM.getBoxModel", json!({"backendNodeId": ax.backend_node_id}), Some(tab_sid)).await.ok();
            }
            let Some(bm) = bm else {
                return Err(format!("元素 [{id}] 已消失或不可见，请重新查看视图"));
            };
            let Some(q) = bm["model"]["content"].as_array().or_else(|| bm["model"]["border"].as_array()).filter(|a| a.len() >= 8) else {
                return Err(format!("元素 [{id}] 已消失或不可见，请重新查看视图"));
            };
            let xs = [0, 2, 4, 6].map(|i| q[i].as_f64().unwrap_or(0.0));
            let ys = [1, 3, 5, 7].map(|i| q[i].as_f64().unwrap_or(0.0));
            let (l, r) = (xs.into_iter().fold(f64::INFINITY, f64::min), xs.into_iter().fold(f64::NEG_INFINITY, f64::max));
            let (t, b) = (ys.into_iter().fold(f64::INFINITY, f64::min), ys.into_iter().fold(f64::NEG_INFINITY, f64::max));
            return Ok(json!({
                "x": (l + r) * 0.5,
                "y": (t + b) * 0.5,
                "rect": [l, t, r - l, b - t],
                "tag": ax.role,
                "role": ax.role,
                "name": ax.name,
                "editable": matches!(ax.role.as_str(), "textbox" | "searchbox" | "combobox"),
            }));
        }
        let expr = format!("__novaBrowser.resolve({id},{})", json!(action_kind));
        if let Some(route) = route {
            let target_sid = route.session_id.as_deref().unwrap_or(tab_sid);
            let mut val = self
                .eval_in_frame(tab_sid, target_sid, &route.frame_id, &expr)
                .await?;
            let (ox, oy, sx, sy, _) = self.iframe_transform(tab_sid, &route.parent_chain).await?;
            let lx = val["x"].as_f64().unwrap_or(0.0);
            let ly = val["y"].as_f64().unwrap_or(0.0);
            val["x"] = json!(ox + lx * sx);
            val["y"] = json!(oy + ly * sy);
            if let Some(r) = val["rect"].as_array() {
                if r.len() == 4 {
                    val["rect"] = json!([
                        ox + r[0].as_f64().unwrap_or(0.0) * sx,
                        oy + r[1].as_f64().unwrap_or(0.0) * sy,
                        r[2].as_f64().unwrap_or(0.0) * sx,
                        r[3].as_f64().unwrap_or(0.0) * sy,
                    ]);
                }
            }
            Ok(val)
        } else {
            let main_frame = self.main_frame(tab_sid)?;
            self.eval_in_frame(tab_sid, tab_sid, &main_frame, &expr)
                .await
        }
    }

    async fn resolve_step_target(
        &self,
        tab_sid: &str,
        id: Option<u32>,
        target: Option<&StepTarget>,
        action_kind: &str,
    ) -> Result<Option<(u32, Value)>, String> {
        if let Some(eid) = id {
            let r = self.resolve_element(tab_sid, eid, action_kind).await?;
            return Ok(Some((eid, r)));
        }
        let Some(spec) = target else {
            return Ok(None);
        };
        let main_frame = self.main_frame(tab_sid)?;
        let spec_json = serde_json::to_value(spec).unwrap_or_else(|_| json!({}));
        let expr = format!("__novaBrowser.locateTarget({spec_json},{})", json!(action_kind));
        let main_hit = self.eval_in_frame(tab_sid, tab_sid, &main_frame, &expr).await;
        match &main_hit {
            Ok(v) if v["notFound"] != true && v["x"].is_number() => {
                let eid = v["id"].as_u64().unwrap_or(0) as u32;
                return Ok(Some((eid, v.clone())));
            }
            Err(e) if e.contains("selector 无效") || e.contains("TARGET_BLOCKED:") => return Err(e.clone()),
            _ => {}
        }
        let (mut child_frames, dirty) = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(tab_sid)
            .map(|m| (m.all_frames.values().cloned().collect::<Vec<_>>(), m.frames_dirty))
            .unwrap_or_default();
        if dirty || child_frames.is_empty() {
            child_frames = self.refresh_child_frames(tab_sid).await;
        }
        for attempt in 0..2 {
            let mut had_eval_err = false;
            for child in &child_frames {
                let mut sub_spec = spec_json.clone();
                sub_spec["timeoutMs"] = json!(220);
                let target_sid = child.session_id.as_deref().unwrap_or(tab_sid);
                let sub_expr = format!("__novaBrowser.locateTarget({sub_spec},{})", json!(action_kind));
                match self.eval_in_frame(tab_sid, target_sid, &child.frame_id, &sub_expr).await {
                    Ok(mut sub_hit) => {
                        if sub_hit["notFound"] != true && sub_hit["x"].is_number() {
                            let (ox, oy, sx, sy, _) = self.iframe_transform(tab_sid, &child.parent_chain).await?;
                            let lx = sub_hit["x"].as_f64().unwrap_or(0.0);
                            let ly = sub_hit["y"].as_f64().unwrap_or(0.0);
                            sub_hit["x"] = json!(ox + lx * sx);
                            sub_hit["y"] = json!(oy + ly * sy);
                            if let Some(r) = sub_hit["rect"].as_array().filter(|a| a.len() == 4) {
                                sub_hit["rect"] = json!([
                                    ox + r[0].as_f64().unwrap_or(0.0) * sx,
                                    oy + r[1].as_f64().unwrap_or(0.0) * sy,
                                    r[2].as_f64().unwrap_or(0.0) * sx,
                                    r[3].as_f64().unwrap_or(0.0) * sy,
                                ]);
                            }
                            let eid = sub_hit["id"].as_u64().unwrap_or(0) as u32;
                            if eid > 0 {
                                if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
                                    m.frame_routes.insert(eid, child.clone());
                                }
                            }
                            return Ok(Some((eid, sub_hit)));
                        }
                    }
                    Err(e) if e.contains("TARGET_BLOCKED:") => return Err(e),
                    Err(_) => {
                        had_eval_err = true;
                    }
                }
            }
            if attempt == 0 && had_eval_err {
                child_frames = self.refresh_child_frames(tab_sid).await;
            } else {
                break;
            }
        }
        let reason = main_hit
            .ok()
            .and_then(|v| v["reason"].as_str().map(str::to_string))
            .unwrap_or_else(|| format!("未找到匹配目标 ({spec_json})"));
        Err(reason)
    }

    async fn move_cursor(&self, tab_sid: &str, x: f64, y: f64, duration_ms: u64, active_cast: bool) -> Result<(), String> {
        // When nobody is watching the headless sidebar screencast, skip JS cursor animation RPC (saves 1 RTT/step)!
        if active_cast {
            let main_frame = self.main_frame(tab_sid)?;
            let _ = self
                .eval_in_frame(
                    tab_sid,
                    tab_sid,
                    &main_frame,
                    &format!("__novaBrowser.cursor.moveTo({x:.1},{y:.1},{duration_ms})"),
                )
                .await;
        }
        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(tab_sid) {
            m.cursor = Some((x, y));
            m.cursor_active = true;
        }
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseMoved", "x": x, "y": y}),
            Some(tab_sid),
        )
        .await?;
        Ok(())
    }

    async fn click_point(&self, tab_sid: &str, x: f64, y: f64, button: &str, clicks: u8, active_cast: bool) -> Result<(), String> {
        let fx_fut = async {
            if active_cast {
                if let Ok(main_frame) = self.main_frame(tab_sid) {
                    let _ = self
                        .eval_in_frame(
                            tab_sid,
                            tab_sid,
                            &main_frame,
                            &format!("__novaBrowser.cursor.click({x:.1},{y:.1})"),
                        )
                        .await;
                }
            }
        };
        let click_fut = async {
            for n in 1..=clicks.clamp(1, 2) {
                // Pipeline mousePressed + mouseReleased in strict FIFO order concurrently with cursor FX!
                tokio::try_join!(
                    self.call(
                        "Input.dispatchMouseEvent",
                        json!({"type": "mousePressed", "x": x, "y": y, "button": button, "clickCount": n}),
                        Some(tab_sid),
                    ),
                    self.call(
                        "Input.dispatchMouseEvent",
                        json!({"type": "mouseReleased", "x": x, "y": y, "button": button, "clickCount": n}),
                        Some(tab_sid),
                    ),
                )?;
            }
            Ok::<(), String>(())
        };
        let (_, res) = tokio::join!(fx_fut, click_fut);
        res
    }

    async fn press_key(&self, tab_sid: &str, name: &str, show_badge: bool, active_cast: bool) -> Result<Option<String>, String> {
        const COPY_ARM_EXPR: &str = "(() => { try { const p = DataTransfer.prototype; if (!p.__novaOrigSet) { const orig = p.setData; Object.defineProperty(p, '__novaOrigSet', { value: orig, configurable: true }); p.setData = function(f, d) { try { if (!f || /^text\\/plain/i.test(f) || !p.__novaCaptured) Object.defineProperty(p, '__novaCaptured', { value: String(d ?? '').slice(0, 16384), configurable: true, writable: true }); } catch {} return orig.apply(this, arguments); }; } else { p.__novaCaptured = ''; } } catch {} })()";
        const COPY_DRAIN_EXPR: &str = "(() => { try { const p = DataTransfer.prototype; const v = p.__novaCaptured || ''; if (p.__novaOrigSet) { p.setData = p.__novaOrigSet; delete p.__novaOrigSet; } delete p.__novaCaptured; return v; } catch { return ''; } })()";

        let (key, code, vk, modifiers, command) =
            key_spec(name).ok_or_else(|| format!("不支持的按键：{name}"))?;
        let is_clipboard_copy = matches!(command, Some("copy" | "cut"));
        let copy_ts = if is_clipboard_copy {
            chrono::Utc::now().timestamp_millis()
        } else {
            0
        };
        if is_clipboard_copy {
            let _ = self
                .call_opts(
                    "Runtime.evaluate",
                    json!({"expression": COPY_ARM_EXPR, "silent": true}),
                    Some(tab_sid),
                    None,
                    true,
                    Duration::from_millis(800),
                )
                .await;
        }

        let badge_fut = async {
            if show_badge && active_cast {
                if let Ok(main_frame) = self.main_frame(tab_sid) {
                    let expr = format!("__novaBrowser.cursor.badge({})", json!(name));
                    let _ = self.eval_in_frame(tab_sid, tab_sid, &main_frame, &expr).await;
                }
            }
        };
        let mut down = json!({"type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers});
        if let Some(cmd) = command {
            down["commands"] = json!([cmd]);
        }
        if let Some(ch) = key_char_text(&key, vk, modifiers) {
            down["text"] = json!(ch);
            down["unmodifiedText"] = json!(ch);
        }
        let up = json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers});
        let key_fut = async {
            tokio::try_join!(
                self.call("Input.dispatchKeyEvent", down, Some(tab_sid)),
                self.call("Input.dispatchKeyEvent", up, Some(tab_sid)),
            )
        };
        let (_, key_res) = tokio::join!(badge_fut, key_fut);
        key_res?;

        if !is_clipboard_copy {
            return Ok(None);
        }
        let mut copied = self
            .call_opts(
                "Runtime.evaluate",
                json!({"expression": COPY_DRAIN_EXPR, "returnByValue": true, "silent": true}),
                Some(tab_sid),
                None,
                true,
                Duration::from_millis(800),
            )
            .await
            .ok()
            .and_then(|v| v["result"]["value"].as_str().map(str::to_string))
            .unwrap_or_default();
        if copied.is_empty() {
            if let Ok(main_frame) = self.main_frame(tab_sid) {
                if let Ok(v) = self
                    .eval_in_frame_opts(
                        tab_sid,
                        tab_sid,
                        &main_frame,
                        &format!("__novaBrowser.drainCopiedText?.({}) ?? null", copy_ts - 50),
                        None,
                        Duration::from_millis(800),
                    )
                    .await
                {
                    if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                        copied = s.to_string();
                    }
                }
            }
        }
        if copied.is_empty() {
            let child_frames: Vec<FrameRoute> = self
                .inner
                .sessions
                .lock()
                .unwrap()
                .get(tab_sid)
                .map(|m| m.all_frames.values().cloned().collect())
                .unwrap_or_default();
            for child in child_frames {
                let csid = child.session_id.as_deref().unwrap_or(tab_sid);
                if let Ok(v) = self
                    .eval_in_frame_opts(
                        tab_sid,
                        csid,
                        &child.frame_id,
                        &format!("__novaBrowser.drainCopiedText?.({}) ?? null", copy_ts - 50),
                        None,
                        Duration::from_millis(600),
                    )
                    .await
                {
                    if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                        copied = s.to_string();
                        break;
                    }
                }
            }
        }
        Ok((!copied.is_empty()).then_some(copied))
    }

    async fn transform_overlay_points(&self, sid: &str, mut state: Value, ov_route: Option<&FrameRoute>) -> Value {
        let has_out = state["outsidePoint"].as_array().is_some_and(|a| a.len() == 2);
        let has_close = state["closePoint"].as_array().is_some_and(|a| a.len() == 2);
        if let Some(r) = ov_route {
            if has_out || has_close {
                if let Ok((ox, oy, sx, sy, _)) = self.iframe_transform(sid, &r.parent_chain).await {
                    if let Some(pt) = state["outsidePoint"].as_array().filter(|a| a.len() == 2) {
                        state["outsidePoint"] = json!([
                            ox + pt[0].as_f64().unwrap_or(0.0) * sx,
                            oy + pt[1].as_f64().unwrap_or(0.0) * sy,
                        ]);
                    }
                    if let Some(pt) = state["closePoint"].as_array().filter(|a| a.len() == 2) {
                        state["closePoint"] = json!([
                            ox + pt[0].as_f64().unwrap_or(0.0) * sx,
                            oy + pt[1].as_f64().unwrap_or(0.0) * sy,
                        ]);
                    }
                }
            }
        }
        if let Some(obj) = state.as_object_mut() {
            if !has_out {
                obj.insert("outsidePoint".into(), Value::Null);
            }
            if !has_close {
                obj.insert("closePoint".into(), Value::Null);
            }
        }
        state
    }

    async fn overlay_for_view(&self, sid: &str, initial_ov: &Value, ov_route: Option<&FrameRoute>) -> Value {
        let mut rect = initial_ov.get("rect").cloned().unwrap_or(Value::Null);
        if let Some(r) = ov_route {
            if let Some(arr) = rect.as_array().filter(|a| a.len() == 4) {
                if let Ok((ox, oy, sx, sy, _)) = self.iframe_transform(sid, &r.parent_chain).await {
                    rect = json!([
                        (ox + arr[0].as_f64().unwrap_or(0.0) * sx).round(),
                        (oy + arr[1].as_f64().unwrap_or(0.0) * sy).round(),
                        (arr[2].as_f64().unwrap_or(0.0) * sx).round(),
                        (arr[3].as_f64().unwrap_or(0.0) * sy).round(),
                    ]);
                }
            }
        }
        json!({
            "open": true,
            "kind": initial_ov.get("kind").cloned().unwrap_or(Value::Null),
            "rect": rect,
        })
    }

    async fn poll_overlay_closed(
        &self,
        sid: &str,
        chk_sid: &str,
        chk_fid: &str,
        initial_ov: &Value,
        max_wait: Duration,
        cancelled: Option<&AtomicBool>,
    ) -> Result<(bool, Value), String> {
        let poll_deadline = Instant::now() + max_wait;
        let mut first = true;
        loop {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err("操作已取消".into());
            }
            let left = poll_deadline.saturating_duration_since(Instant::now());
            let interval = if first { first = false; DISMISS_POLL_INITIAL_MS } else { 45 };
            let step_wait = left.min(Duration::from_millis(interval));
            if !step_wait.is_zero() {
                tokio::time::sleep(step_wait).await;
            }
            let latest = self
                .eval_in_frame(sid, chk_sid, chk_fid, "__novaBrowser.overlayState()")
                .await
                .unwrap_or_else(|_| json!({"open": false}));
            if is_target_overlay_closed(initial_ov, &latest) {
                return Ok((true, latest));
            }
            if Instant::now() >= poll_deadline {
                return Ok((false, latest));
            }
        }
    }

    /// Dynamically refresh `meta.all_frames` via `Page.getFrameTree` + nested OOPIF sessions so
    /// `wait_until` and `expect` immediately see newly mounted or re-created iframes even when
    /// the prior `observe` ran on a blank SPA shell or before a frame swap.
    async fn refresh_child_frames(&self, sid: &str) -> Vec<FrameRoute> {
        let _ = self
            .call(
                "Target.setAutoAttach",
                json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                Some(sid),
            )
            .await;
        let existing_child_sids: Vec<String> = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(sid)
            .map(|m| m.child_sessions.values().cloned().collect())
            .unwrap_or_default();
        let rec_futs = existing_child_sids.iter().map(|csid| async move {
            let _ = self
                .call(
                    "Target.setAutoAttach",
                    json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                    Some(csid),
                )
                .await;
        });
        let _ = futures_util::future::join_all(rec_futs).await;

        let main_tree = self.call("Page.getFrameTree", json!({}), Some(sid)).await.ok();
        let mut children: Vec<(String, Option<String>, Vec<(String, Option<String>)>, String, String)> = Vec::new();
        let mut frame_sessions: HashMap<String, (Option<String>, Vec<(String, Option<String>)>)> = HashMap::new();
        if let Some(tree) = main_tree.as_ref() {
            if let Some(top_fid) = tree["frameTree"]["frame"]["id"].as_str().filter(|s| !s.is_empty()) {
                if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(sid) {
                    if m.main_frame_id.is_empty() {
                        m.main_frame_id = top_fid.to_string();
                    }
                }
            }
            collect_child_frames_with_map(&tree["frameTree"], None, &[], &mut children, &mut frame_sessions);
        }

        let child_sids: Vec<String> = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(sid)
            .map(|m| m.child_sessions.values().cloned().collect())
            .unwrap_or_default();
        let oopif_futs = child_sids.into_iter().map(|csid| async move {
            let ctree = self.call("Page.getFrameTree", json!({}), Some(&csid)).await.ok()?;
            (!ctree["frameTree"].is_null()).then_some((csid, ctree["frameTree"].clone()))
        });
        let mut pending_oopif: Vec<(String, Value)> = futures_util::future::join_all(oopif_futs)
            .await
            .into_iter()
            .flatten()
            .collect();
        let had_oopif = !pending_oopif.is_empty();
        for pass in 0..6 {
            if pending_oopif.is_empty() {
                break;
            }
            let mut remaining = Vec::new();
            for (csid, ftree) in pending_oopif {
                let Some(fid) = ftree["frame"]["id"].as_str().map(str::to_string) else {
                    continue;
                };
                let pid = ftree["frame"]["parentId"].as_str();
                let furl = ftree["frame"]["url"].as_str().unwrap_or_default().to_string();
                let ftitle = ftree["frame"]["name"].as_str().unwrap_or_default().to_string();
                let parent_info = pid.and_then(|p| frame_sessions.get(p).cloned());
                if pid.is_some() && parent_info.is_none() && pass < 5 {
                    remaining.push((csid, ftree));
                    continue;
                }
                let (parent_sid, mut chain) = match parent_info {
                    Some((ps, pchain)) => (ps, pchain),
                    None => (None, Vec::new()),
                };
                chain.insert(0, (fid.clone(), parent_sid));
                if let Some(existing) = children.iter_mut().find(|c| c.0 == fid) {
                    if existing.1.is_none() {
                        *existing = (fid.clone(), Some(csid.clone()), chain.clone(), furl, ftitle);
                    }
                } else {
                    children.push((fid.clone(), Some(csid.clone()), chain.clone(), furl, ftitle));
                }
                collect_child_frames_with_map(&ftree, Some(csid), &chain, &mut children, &mut frame_sessions);
            }
            pending_oopif = remaining;
        }

        if main_tree.is_some() || had_oopif {
            let mut fresh_map = HashMap::new();
            let mut routes = Vec::with_capacity(children.len());
            for (fid, cdp_sid, chain, furl, ftitle) in children {
                let route = FrameRoute {
                    frame_id: fid.clone(),
                    session_id: cdp_sid,
                    parent_chain: chain,
                    url: furl,
                    title: ftitle,
                };
                fresh_map.insert(fid, route.clone());
                routes.push(route);
            }
            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(sid) {
                m.all_frames = fresh_map;
                m.frames_dirty = false;
            }
            return routes;
        }

        self.inner
            .sessions
            .lock()
            .unwrap()
            .get(sid)
            .map(|m| m.all_frames.values().cloned().collect())
            .unwrap_or_default()
    }

    async fn check_child_frames_expect(
        &self,
        sid: &str,
        child_frames: &[FrameRoute],
        spec_val: &Value,
        cancelled: Option<&AtomicBool>,
        per_frame_timeout: Duration,
        stop_on_match: bool,
        stop_on_fail: bool,
    ) -> Result<(bool, bool, bool, Option<Value>), String> {
        let mut any_matched = false;
        let mut any_failed = false;
        let mut eval_error = false;
        let mut picked: Option<Value> = None;
        let expr = format!("__novaBrowser.checkExpect({spec_val})");
        for child in child_frames {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err("操作已取消".into());
            }
            let csid = child.session_id.as_deref().unwrap_or(sid);
            match self
                .eval_in_frame_opts(sid, csid, &child.frame_id, &expr, cancelled, per_frame_timeout)
                .await
            {
                Ok(fc) => {
                    if fc["ok"] == true {
                        any_matched = true;
                        if stop_on_match {
                            picked = Some(fc);
                            break;
                        }
                    } else {
                        any_failed = true;
                        if stop_on_fail {
                            picked = Some(fc);
                            break;
                        }
                    }
                }
                Err(_) => {
                    eval_error = true;
                }
            }
        }
        Ok((any_matched, any_failed, eval_error, picked))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_wait_until_phase(
        &self,
        sid: &str,
        main_frame: &str,
        spec_val: &Value,
        has_gone_text: bool,
        check_net_idle: bool,
        deadline: Instant,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Result<(), String>, String> {
        let need_dom = spec_val.as_object().is_some_and(|m| !m.is_empty());
        let has_pos_pred = spec_val.get("text").is_some()
            || spec_val.get("selector").is_some()
            || spec_val.get("urlContains").is_some();
        let gone_text_val = spec_val.get("goneText").and_then(Value::as_str).map(str::to_string);
        let mut idle_since: Option<Instant> = None;
        let mut last_detail = "超时未满足条件".to_string();
        let mut last_frame_refresh: Option<Instant> = None;
        while Instant::now() <= deadline {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err("操作已取消".into());
            }
            let (dlg_kind, in_flight, frames_dirty) = self
                .inner
                .sessions
                .lock()
                .unwrap()
                .get_mut(sid)
                .map(|m| (
                    m.dialog.as_ref().and_then(|d| d["type"].as_str()).map(str::to_string),
                    prune_in_flight_xhr(m),
                    m.frames_dirty,
                ))
                .unwrap_or((None, 0, false));
            if let Some(kind) = dlg_kind {
                return Err(format!("等待期间弹出原生弹窗（{kind}），请先处理"));
            }
            let mut ok_now = true;
            if check_net_idle {
                if in_flight == 0 {
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() < Duration::from_millis(300) {
                        ok_now = false;
                    }
                } else {
                    idle_since = None;
                    ok_now = false;
                    last_detail = format!("仍有 {in_flight} 个网络请求进行中");
                }
            }
            if ok_now && need_dom {
                if frames_dirty {
                    last_frame_refresh = Some(Instant::now());
                    let _ = self.refresh_child_frames(sid).await;
                }
                let rem_ms = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
                let mut child_frames: Vec<FrameRoute> = self
                    .inner
                    .sessions
                    .lock()
                    .unwrap()
                    .get(sid)
                    .map(|m| m.all_frames.values().cloned().collect())
                    .unwrap_or_default();
                let in_page_ms = if check_net_idle || !child_frames.is_empty() {
                    0
                } else {
                    rem_ms.clamp(40, 800)
                };
                let wait_expr = if in_page_ms > 0 {
                    format!("(__novaBrowser.waitUntilInPage ? __novaBrowser.waitUntilInPage({spec_val},{in_page_ms}) : __novaBrowser.checkExpect({spec_val}))")
                } else {
                    format!("__novaBrowser.checkExpect({spec_val})")
                };
                let chk = self
                    .eval_in_frame_opts(
                        sid,
                        sid,
                        main_frame,
                        &wait_expr,
                        cancelled,
                        Duration::from_millis((in_page_ms + 1500).max(3000)),
                    )
                    .await
                    .ok();
                let main_ok = chk.as_ref().is_some_and(|c| c["ok"] == true);
                let has_iframes_hint = chk.as_ref().and_then(|c| c.get("hasIframes")).and_then(Value::as_bool);
                let main_has_gone_text = has_gone_text
                    && match chk.as_ref().and_then(|c| c["checks"].as_array()) {
                        Some(arr) => arr.iter().any(|item| item["kind"] == "goneText" && item["ok"] != true),
                        None => !main_ok && !has_pos_pred,
                    };
                let main_url_ok = spec_val.get("urlContains").is_some()
                    && chk
                        .as_ref()
                        .and_then(|c| c["checks"].as_array())
                        .is_some_and(|arr| arr.iter().any(|item| item["kind"] == "urlContains" && item["ok"] == true));
                let dirty_now = self
                    .inner
                    .sessions
                    .lock()
                    .unwrap()
                    .get(sid)
                    .is_some_and(|m| m.frames_dirty);

                let mut dom_ok = main_ok;
                if main_ok {
                    if let Some(gt) = gone_text_val.as_deref() {
                        if !child_frames.is_empty() || has_iframes_hint == Some(true) || dirty_now {
                            if child_frames.is_empty() || dirty_now {
                                last_frame_refresh = Some(Instant::now());
                                child_frames = self.refresh_child_frames(sid).await;
                            }
                            if !child_frames.is_empty() {
                                let (_, any_failed, _, _) = self
                                    .check_child_frames_expect(
                                        sid,
                                        &child_frames,
                                        &json!({ "goneText": gt }),
                                        cancelled,
                                        Duration::from_millis(1500),
                                        false,
                                        true,
                                    )
                                    .await?;
                                if any_failed {
                                    dom_ok = false;
                                    last_detail = format!("未满足：goneText={}", json!(gt));
                                }
                            }
                        }
                    }
                } else if !main_has_gone_text {
                    let should_force_refresh = dirty_now || (has_iframes_hint == Some(true) && child_frames.is_empty());
                    let should_periodic_refresh = (has_iframes_hint != Some(false) || !child_frames.is_empty())
                        && last_frame_refresh.is_none_or(|t| t.elapsed() >= Duration::from_millis(400));
                    if should_force_refresh || should_periodic_refresh {
                        last_frame_refresh = Some(Instant::now());
                        child_frames = self.refresh_child_frames(sid).await;
                    }
                    let mut child_pos = serde_json::Map::new();
                    if let Some(s) = spec_val.get("selector") {
                        child_pos.insert("selector".into(), s.clone());
                    }
                    if let Some(t) = spec_val.get("text") {
                        child_pos.insert("text".into(), t.clone());
                    }
                    if !main_url_ok {
                        if let Some(u) = spec_val.get("urlContains") {
                            child_pos.insert("urlContains".into(), u.clone());
                        }
                    }
                    if !child_frames.is_empty() && !child_pos.is_empty() {
                        let child_pos_val = Value::Object(child_pos);
                        let (mut matched, _, eval_err, _) = self
                            .check_child_frames_expect(
                                sid,
                                &child_frames,
                                &child_pos_val,
                                cancelled,
                                Duration::from_millis(1500),
                                true,
                                false,
                            )
                            .await?;
                        if !matched && eval_err {
                            let prev_ids: HashSet<String> = child_frames.iter().map(|f| f.frame_id.clone()).collect();
                            last_frame_refresh = Some(Instant::now());
                            child_frames = self.refresh_child_frames(sid).await;
                            let changed = child_frames.len() != prev_ids.len()
                                || child_frames.iter().any(|f| !prev_ids.contains(&f.frame_id));
                            if changed && !child_frames.is_empty() {
                                let (m2, _, _, _) = self
                                    .check_child_frames_expect(
                                        sid,
                                        &child_frames,
                                        &child_pos_val,
                                        cancelled,
                                        Duration::from_millis(1500),
                                        true,
                                        false,
                                    )
                                    .await?;
                                matched = m2;
                            }
                        }
                        if matched {
                            if let Some(gt) = gone_text_val.as_deref() {
                                let (_, any_failed, _, _) = self
                                    .check_child_frames_expect(
                                        sid,
                                        &child_frames,
                                        &json!({ "goneText": gt }),
                                        cancelled,
                                        Duration::from_millis(1500),
                                        false,
                                        true,
                                    )
                                    .await?;
                                dom_ok = !any_failed;
                            } else {
                                dom_ok = true;
                            }
                        }
                    }
                }
                if !dom_ok {
                    ok_now = false;
                    if let Some(d) = chk.as_ref().and_then(|c| c["detail"].as_str()) {
                        if !main_ok {
                            last_detail = d.to_string();
                        }
                    }
                }
            }
            if ok_now {
                return Ok(Ok(()));
            }
            let left = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(140));
            if left.is_zero() {
                break;
            }
            tokio::time::sleep(left).await;
        }
        Ok(Err(last_detail))
    }

    pub(crate) async fn dismiss_cursor(&self, tag: Option<&str>) {
        let sids: Vec<String> = match tag {
            Some(t) => self
                .resolve_target_id(t)
                .ok()
                .and_then(|tid| self.inner.target_sessions.lock().unwrap().get(&tid).cloned())
                .into_iter()
                .collect(),
            None => self.inner.sessions.lock().unwrap().keys().cloned().collect(),
        };
        for sid in sids {
            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                m.cursor_active = false;
            }
            if let Ok(frame) = self.main_frame(&sid) {
                let _ = self.eval_in_frame(&sid, &sid, &frame, "__novaBrowser?.cursor?.dismiss?.(false)").await;
            }
        }
    }

    fn recent_error_summary(&self, sid: &str, since_ms: i64) -> Option<Value> {
        let sessions = self.inner.sessions.lock().unwrap();
        let meta = sessions.get(sid)?;
        let console_errs: Vec<Value> = meta
            .devtools
            .as_ref()
            .map(|log| {
                log.console
                    .iter()
                    .filter(|e| {
                        (matches!(e["level"].as_str(), Some("error"))
                            || e["source"].as_str() == Some("exception"))
                            && e["recordedAtMs"].as_i64().unwrap_or(since_ms) >= since_ms - 2000
                    })
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .map(|e| json!(clip(e["text"].as_str().unwrap_or_default(), 240)))
                    .collect()
            })
            .unwrap_or_default();
        let net_errs: Vec<Value> = if let Some(log) = meta.devtools.as_ref() {
            log.network_order
                .iter()
                .filter_map(|id| log.network.get(id))
                .filter(|e| {
                    (e["failed"] == true || e["status"].as_i64().is_some_and(|s| s >= 400))
                        && e["startedAt"].as_i64().unwrap_or(since_ms) >= since_ms - 2000
                })
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|e| {
                    let method = e["method"].as_str().unwrap_or("REQ");
                    let status = e["status"]
                        .as_i64()
                        .map(|s| s.to_string())
                        .or_else(|| e["errorText"].as_str().map(str::to_string))
                        .unwrap_or_else(|| "ERR".into());
                    let url = clip(e["url"].as_str().unwrap_or_default(), 160);
                    json!(format!("{method} {status} {url}"))
                })
                .collect()
        } else {
            meta.xhr_order
                .iter()
                .filter_map(|id| meta.xhr_meta.get(id))
                .filter(|e| {
                    (e["failed"] == true || e["status"].as_i64().is_some_and(|s| s >= 400))
                        && e["startedAt"].as_i64().unwrap_or(since_ms) >= since_ms - 2000
                })
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|e| {
                    let method = e["method"].as_str().unwrap_or("REQ");
                    let status = e["status"]
                        .as_i64()
                        .map(|s| s.to_string())
                        .or_else(|| e["errorText"].as_str().map(str::to_string))
                        .unwrap_or_else(|| "ERR".into());
                    let url = clip(e["url"].as_str().unwrap_or_default(), 160);
                    json!(format!("{method} {status} {url}"))
                })
                .collect()
        };
        if console_errs.is_empty() && net_errs.is_empty() {
            return None;
        }
        let mut out = json!({});
        if !console_errs.is_empty() { out["console"] = json!(console_errs); }
        if !net_errs.is_empty() { out["network"] = json!(net_errs); }
        Some(out)
    }

    #[allow(dead_code)]
    pub(crate) async fn act(&self, tag: &str, steps: &[Step], root: &Path, view_opts: Option<&ViewOptions>) -> Result<RawActResult, String> {
        self.act_with_options(tag, steps, root, view_opts, None, None).await
    }

    pub(crate) async fn act_with_options(
        &self,
        tag: &str,
        steps: &[Step],
        root: &Path,
        view_opts: Option<&ViewOptions>,
        expect_state: Option<&Value>,
        cancelled: Option<&AtomicBool>,
    ) -> Result<RawActResult, String> {
        let started = Instant::now();
        let started_ms = chrono::Utc::now().timestamp_millis();
        let sid = self.ensure_session(tag).await?;
        let main_frame = self.main_frame(&sid)?;
        let before_tags: HashSet<String> = self.list_tabs().into_iter().map(|t| t.tag).collect();

        // Stale-snapshot coordinate guard when any step uses raw x/y pixels
        let uses_raw_coords = steps.iter().any(|s| match s {
            Step::Click { id: None, target: None, x: Some(_), y: Some(_), .. }
            | Step::Hover { id: None, target: None, x: Some(_), y: Some(_) }
            | Step::Type { id: None, target: None, x: Some(_), y: Some(_), .. } => true,
            Step::Drag { id: None, from_id: None, to_id: None, target: None, x, y, x1, y1, .. }
                if (x1.is_some() && y1.is_some()) || (x.is_some() && y.is_some()) =>
            {
                true
            }
            _ => false,
        });
        let has_dialog_now = self.inner.sessions.lock().unwrap().get(&sid).is_some_and(|m| m.dialog.is_some());
        if uses_raw_coords && !has_dialog_now {
            if let Some(exp) = expect_state {
                if let Ok(qs) = self.eval_in_frame(&sid, &sid, &main_frame, "__novaBrowser.quickState()").await {
                    let exp_url = exp["url"].as_str().unwrap_or_default();
                    let cur_url = qs["url"].as_str().unwrap_or_default();
                    let stale_err = if !exp_url.is_empty() && !cur_url.is_empty() && strip_url_hash(exp_url) != strip_url_hash(cur_url) {
                        Some("页面已跳转，旧截图坐标已失效，请按最新视图重新操作".to_string())
                    } else if exp["scrollY"].as_f64().zip(qs["scrollY"].as_f64()).is_some_and(|(ey, cy)| (cy - ey).abs() > 32.0) {
                        Some(format!(
                            "页面已滚动（原 y={:.0} -> 现 y={:.0}），旧截图坐标已失效，请按最新视图重新操作",
                            exp["scrollY"].as_f64().unwrap_or(0.0),
                            qs["scrollY"].as_f64().unwrap_or(0.0)
                        ))
                    } else if exp["scrollX"].as_f64().zip(qs["scrollX"].as_f64()).is_some_and(|(ex, cx)| (cx - ex).abs() > 32.0) {
                        Some(format!(
                            "页面已横向滚动（原 x={:.0} -> 现 x={:.0}），旧截图坐标已失效，请按最新视图重新操作",
                            exp["scrollX"].as_f64().unwrap_or(0.0),
                            qs["scrollX"].as_f64().unwrap_or(0.0)
                        ))
                    } else if exp["vw"].as_f64().zip(qs["vw"].as_f64()).is_some_and(|(ew, cw)| cw > 0.0 && (cw - ew).abs() > 32.0)
                        || exp["vh"].as_f64().zip(qs["vh"].as_f64()).is_some_and(|(eh, ch)| ch > 0.0 && (ch - eh).abs() > 32.0)
                    {
                        Some(format!(
                            "视口尺寸已变化（原 {:.0}x{:.0} -> 现 {:.0}x{:.0}），旧截图坐标已失效，请按最新视图重新操作",
                            exp["vw"].as_f64().unwrap_or(0.0),
                            exp["vh"].as_f64().unwrap_or(0.0),
                            qs["vw"].as_f64().unwrap_or(0.0),
                            qs["vh"].as_f64().unwrap_or(0.0)
                        ))
                    } else {
                        None
                    };
                    if let Some(err) = stale_err {
                        let view = if let Some(vopts) = view_opts {
                            self.view_cancellable(tag, vopts, cancelled).await.ok()
                        } else {
                            None
                        };
                        let fc = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.file_chooser.clone());
                        return Ok(RawActResult {
                            ok: false,
                            completed: 0,
                            error: Some(err),
                            actions: Vec::new(),
                            opened_tabs: Vec::new(),
                            view,
                            action_ms: started.elapsed().as_millis() as u64,
                            dialog: None,
                            file_chooser: fc,
                            recent_errors: None,
                            verified: None,
                            expect_results: Vec::new(),
                            collected: None,
                            clipboard: None,
                            renderer_frozen: false,
                            dismissed: None,
                            action_receipts: Vec::new(),
                        });
                    }
                }
            }
        }

        // Pre-arm DOM MutationObserver epoch & snapshot pre-existing background XHRs (C-04).
        let pre_act_xhr: HashSet<String> = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get_mut(&sid)
            .map(|m| {
                let _ = prune_in_flight_xhr(m);
                m.in_flight_xhr.keys().cloned().collect()
            })
            .unwrap_or_default();
        let need_action_epoch = view_opts.is_some()
            && !has_dialog_now
            && steps
                .iter()
                .any(|s| !matches!(s, Step::Wait { .. } | Step::Press { .. } | Step::Scroll { .. }));
        if need_action_epoch {
            let _ = self
                .eval_in_frame_opts(&sid, &sid, &main_frame, "__novaBrowser.beginActionEpoch?.()", cancelled, Duration::from_millis(600))
                .await;
        }

        let mut actions_log = Vec::with_capacity(steps.len());
        let mut action_receipts: Vec<Value> = Vec::new();
        let mut pending_input: Option<(String, String, String)> = None;
        let confirmed = |v: &Value| v["ok"] == true && v["focused"] == true
            && v["matched"] == true && v["softWarn"] != true;
        let mut expect_results: Vec<Value> = Vec::new();
        let mut collected: Option<Value> = None;
        let mut captured_clipboard: Option<Value> = None;
        let mut completed = 0usize;
        let mut failure = None;
        let mut may_navigate = false;
        let mut did_hover = false;
        let mut dismissed_outcome: Option<bool> = None;
        let mut pending_dismiss: Option<PendingDismiss> = None;

        let trailing_wait_start = trailing_wait_start_index(steps, view_opts.is_some());
        let mut absorbed_wait_ms = 0u64;
        let mut last_interactive_at: Option<Instant> = None;
        let mut last_pointer_target: Option<LastPointerTarget> = None;

        let active_cast = self.has_active_screencast_for(&sid);
        let glide_ms = if !active_cast { 0 } else if steps.len() > 2 { 35 } else { 100 };
        let scroll_glide_ms = if active_cast { 45 } else { 0 };

        for (step_idx, step) in steps.iter().enumerate() {
            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                failure = Some("操作已取消".into());
                break;
            }
            let open_dialog = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone());
            if let (Some(dlg), false) = (open_dialog, matches!(step, Step::Dialog { .. })) {
                let kind = dlg["type"].as_str().unwrap_or("dialog");
                let msg = clip(dlg["message"].as_str().unwrap_or_default(), 120);
                failure = Some(format!("当前页面存在未处理的原生弹窗（{kind}: \"{msg}\"），请先使用 op=\"dialog\"（accept=true/false）处理"));
                break;
            }
            if !matches!(step, Step::Click { .. } | Step::Type { .. } | Step::Hover { .. } | Step::Expect { .. }) {
                last_pointer_target = None;
            }
            if !matches!(step, Step::Wait { .. } | Step::WaitUntil { .. }) {
                pending_dismiss = None;
            }
            if !matches!(step, Step::Wait { .. } | Step::WaitUntil { .. } | Step::Expect { .. }) {
                if action_receipts.last().is_some_and(|r| r["inputVerification"] == "unconfirmed") {
                    failure = Some("上一步输入未确认，已停止后续操作。请先核对当前内容，勿重复输入".into());
                    break;
                }
                // A separate Enter after type (possibly with a wait) needs a fresh readback.
                if let (Some((frame_sid, fid, verify)), Step::Press { key }) = (pending_input.take(), step) {
                    let k = key.rsplit('+').next().unwrap_or("").trim();
                    if (k.eq_ignore_ascii_case("Enter") || k.eq_ignore_ascii_case("Return"))
                        && !self.eval_in_frame(&sid, &frame_sid, &fid, &verify).await.as_ref().is_ok_and(confirmed)
                    {
                        if let Some(last) = action_receipts.last_mut() {
                            last["inputVerification"] = json!("unconfirmed");
                        }
                        failure = Some("输入值或焦点已变化，未按回车。请先核对当前内容，勿重复输入".into());
                        break;
                    }
                }
            }
            let mut step_pending_dismiss: Option<Value> = None;
            let outcome: Result<String, String> = async {
                match step {
                Step::Dialog { accept, prompt_text } => {
                    last_pointer_target = None;
                    let ok_accept = accept.unwrap_or(true);
                    let mut params = json!({"accept": ok_accept});
                    if let Some(pt) = prompt_text {
                        params["promptText"] = json!(pt);
                    }
                    let (handled_seq, kind) = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .map(|m| (
                            m.dialog_seq,
                            m.dialog
                                .as_ref()
                                .and_then(|d| d["type"].as_str())
                                .unwrap_or("dialog")
                                .to_string(),
                        ))
                        .unwrap_or((0, "dialog".into()));
                    self.call_opts("Page.handleJavaScriptDialog", params, Some(&sid), cancelled, false, Duration::from_secs(10)).await?;
                    // Only clear m.dialog if no second chained dialog has already bumped dialog_seq!
                    if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                        if handled_seq == 0 || m.dialog_seq == handled_seq {
                            m.dialog = None;
                        }
                    }
                    may_navigate = true;
                    last_interactive_at = Some(Instant::now());
                    Ok(format!("{} {kind} dialog", if ok_accept { "accepted" } else { "dismissed" }))
                }
                Step::Click { id, target, x, y, button, clicks } => {
                    may_navigate = true;
                    let btn = button.as_deref().unwrap_or("left");
                    let cnt = clicks.unwrap_or(1);
                    let resolved = self.resolve_step_target(&sid, *id, target.as_ref(), "click").await?;
                    let guarded = resolved.as_ref().is_some_and(|(_, r)| r["guardedRow"] == true);
                    let (mut tx, mut ty, clicked_id, desc) = if let Some((eid, r)) = resolved {
                        let nm = r["name"].as_str().unwrap_or_default();
                        let note = r["note"].as_str().filter(|s| !s.is_empty());
                        let label = match note {
                            Some(n) => format!("[{eid}] \"{nm}\" ({n})"),
                            None => format!("[{eid}] \"{nm}\""),
                        };
                        (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0), (eid > 0).then_some(eid), label)
                    } else if let (Some(px), Some(py)) = (x, y) {
                        (*px, *py, None, "target".to_string())
                    } else {
                        return Err("click 需提供 id、target 或 x/y 坐标".into());
                    };
                    let (cur_loading, cur_nav_seq) = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .map(|m| (m.loading, m.nav_seq))
                        .unwrap_or((false, 0));
                    let already_at_pt = last_pointer_target.is_some_and(|l| {
                        !cur_loading && l.nav_seq == cur_nav_seq && (tx - l.x).hypot(ty - l.y) <= 4.0
                    });
                    if !already_at_pt {
                        self.move_cursor(&sid, tx, ty, glide_ms, active_cast).await?;
                        if let Some(eid) = clicked_id.filter(|_| active_cast && guarded) {
                            let fresh = self.resolve_element(&sid, eid, "click").await?;
                            tx = fresh["x"].as_f64().ok_or("无法确认目标行坐标")?;
                            ty = fresh["y"].as_f64().ok_or("无法确认目标行坐标")?;
                        }
                    }
                    self.click_point(&sid, tx, ty, btn, cnt, active_cast).await?;
                    last_pointer_target = if btn == "left" && cnt == 1 {
                        Some(LastPointerTarget { is_click: true, id: clicked_id, x: tx, y: ty, nav_seq: cur_nav_seq })
                    } else {
                        None
                    };
                    last_interactive_at = Some(Instant::now());
                    Ok(format!("clicked {desc}"))
                }
                Step::Type { text, id, target, x, y, clear, submit } => {
                    let mut is_select = false;
                    let mut is_date_like = false;
                    let mut is_rich = false;
                    let resolved = self.resolve_step_target(&sid, *id, target.as_ref(), "type").await?;
                    let eff_id = resolved.as_ref().map(|(eid, _)| *eid);
                    let (target_sid, target_fid, is_ax) = if let Some(ref eid) = eff_id {
                        let (route, ax) = {
                            let sessions = self.inner.sessions.lock().unwrap();
                            let meta = sessions.get(&sid);
                            (
                                meta.and_then(|m| m.frame_routes.get(eid).cloned()),
                                meta.is_some_and(|m| m.ax_routes.contains_key(eid)),
                            )
                        };
                        match route {
                            Some(r) => (r.session_id.unwrap_or_else(|| sid.clone()), r.frame_id, ax),
                            None => (sid.clone(), main_frame.clone(), ax),
                        }
                    } else {
                        (sid.clone(), main_frame.clone(), false)
                    };
                    let cand_pt = resolved
                        .as_ref()
                        .map(|(_, r)| (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0)))
                        .or_else(|| x.zip(*y));
                    let (cur_loading, cur_nav_seq) = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .map(|m| (m.loading, m.nav_seq))
                        .unwrap_or((false, 0));
                    let coalesced_click = same_pointer_target(
                        last_pointer_target.filter(|l| l.is_click),
                        cur_loading,
                        cur_nav_seq,
                        eff_id.filter(|&e| e > 0),
                        cand_pt,
                    );
                    let mut before_val: Option<String> = None;
                    let mut need_focus = !is_ax;
                    let target_desc = if let Some((eid, r)) = resolved {
                        let (mut tx, mut ty) = (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0));
                        is_select = r["tag"].as_str() == Some("select");
                        is_date_like = r["tag"].as_str() == Some("input")
                            && matches!(r["inputType"].as_str(), Some("date" | "time" | "datetime-local" | "month" | "week"));
                        is_rich = r["isRichEditor"] == true;
                        let already_focused = r["alreadyFocused"] == true;
                        before_val = r["currentValue"].as_str().map(str::to_string);
                        if !coalesced_click && !already_focused {
                            self.move_cursor(&sid, tx, ty, glide_ms, active_cast).await?;
                            if active_cast && r["guardedRow"] == true {
                                let fresh = self.resolve_element(&sid, eid, "type").await?;
                                tx = fresh["x"].as_f64().ok_or("无法确认输入行坐标")?;
                                ty = fresh["y"].as_f64().ok_or("无法确认输入行坐标")?;
                            }
                        }
                        if !is_select && !is_date_like {
                            if !coalesced_click && !already_focused {
                                self.click_point(&sid, tx, ty, "left", 1, active_cast).await?;
                            }
                            need_focus &= !already_focused;
                            if is_ax && !coalesced_click {
                                tokio::time::sleep(Duration::from_millis(15)).await;
                            }
                        }
                        format!("[{eid}]")
                    } else if let (Some(px), Some(py)) = (x, y) {
                        if !coalesced_click {
                            self.move_cursor(&sid, *px, *py, glide_ms, active_cast).await?;
                            self.click_point(&sid, *px, *py, "left", 1, active_cast).await?;
                        }
                        "target".to_string()
                    } else {
                        "focused".to_string()
                    };
                    if is_select {
                        last_pointer_target = None;
                        let eid = eff_id.unwrap();
                        let sel = self
                            .eval_in_frame(
                                &sid,
                                &target_sid,
                                &target_fid,
                                &format!("__novaBrowser.selectOption({eid},{})", json!(text)),
                            )
                            .await?;
                        let chosen = sel["selected"].as_str().unwrap_or(text.as_str());
                        Ok(format!("selected \"{chosen}\" in {target_desc}"))
                    } else if is_date_like {
                        last_pointer_target = None;
                        let eid = eff_id.unwrap();
                        let dl = self
                            .eval_in_frame(
                                &sid,
                                &target_sid,
                                &target_fid,
                                &format!("__novaBrowser.setDateLikeValue({eid},{})", json!(text)),
                            )
                            .await?;
                        let val = dl["value"].as_str().unwrap_or(text.as_str());
                        Ok(format!("set date/time \"{val}\" in {target_desc}"))
                    } else {
                        let id_js = eff_id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                        if is_ax && submit == &Some(true) {
                            return Err("该控件无法核对输入值，未输入或提交，请先重新观察".into());
                        }
                        if need_focus {
                            let fi = self.eval_in_frame(&sid, &target_sid, &target_fid,
                                &format!("__novaBrowser.waitEditableFocus({id_js}, 180)")).await?;
                            if fi["focused"] != true {
                                return Err("未确认目标输入焦点，已停止输入".into());
                            }
                            if let Some(cv) = fi["currentValue"].as_str() {
                                before_val = Some(cv.to_owned());
                            }
                            is_rich |= fi["isRichEditor"] == true;
                        }
                        let check_input = !text.is_empty() || clear.unwrap_or(true) || submit == &Some(true);
                        if check_input {
                            action_receipts.push(json!({
                                "step": step_idx + 1, "op": "type", "inputVerification": "unconfirmed"
                            }));
                        }
                        let already_empty = before_val.as_deref() == Some("");
                        if clear.unwrap_or(true) && !already_empty {
                            #[cfg(target_os = "macos")]
                            let select_all = "Meta+A";
                            #[cfg(not(target_os = "macos"))]
                            let select_all = "Ctrl+A";
                            self.press_key(&sid, select_all, false, active_cast).await?;
                            self.press_key(&sid, "Backspace", false, active_cast).await?;
                            if !is_ax && self.eval_in_frame(&sid, &target_sid, &target_fid,
                                &format!("__novaBrowser.clearFocusedInput({id_js})")).await? != true
                            {
                                return Err("清空后焦点变化，已停止后续输入，请先核对内容".into());
                            }
                        }
                        if !text.is_empty() {
                            if is_rich && text.contains('\n') {
                                let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
                                for (li, line_txt) in lines.iter().enumerate() {
                                    if !line_txt.is_empty() {
                                        self.call("Input.insertText", json!({"text": line_txt}), Some(&sid)).await?;
                                    }
                                    if li + 1 < lines.len() {
                                        let _ = self.press_key(&sid, "Shift+Enter", false, active_cast).await;
                                    }
                                }
                            } else {
                                self.call("Input.insertText", json!({"text": text}), Some(&sid)).await?;
                            }
                        }
                        // Verify typed/cleared state BEFORE pressing Enter on submit=true!
                        if submit == &Some(true) {
                            tokio::time::sleep(Duration::from_millis(12)).await;
                        }
                        if !is_ax && check_input {
                            let verify_expr = format!(
                                "__novaBrowser.verifyTyped({id_js},{},{},{},{})",
                                json!(text),
                                clear.unwrap_or(true),
                                json!(before_val),
                                submit == &Some(true),
                            );
                            let mut ver = self
                                .eval_in_frame(&sid, &target_sid, &target_fid, &verify_expr)
                                .await
                                .ok();
                            if ver.as_ref().is_some_and(|v| v["ok"] == false && v["canRepair"] == true)
                                && !text.is_empty() && !is_rich && submit != &Some(true)
                            {
                                let fb_expr = format!(
                                    "__novaBrowser.fallbackSetInputValue?.({id_js},{},{})",
                                    json!(text),
                                    clear == &Some(false),
                                );
                                if self
                                    .eval_in_frame(&sid, &target_sid, &target_fid, &fb_expr)
                                    .await
                                    .ok()
                                    .is_some_and(|fb| fb["ok"] == true)
                                {
                                    ver = self.eval_in_frame(&sid, &target_sid, &target_fid, &verify_expr).await.ok();
                                }
                            }
                            if ver.as_ref().is_some_and(confirmed) {
                                if let Some(last) = action_receipts.last_mut() {
                                    last["inputVerification"] = json!("matched");
                                }
                                if submit != &Some(true) {
                                    pending_input = Some((target_sid, target_fid, verify_expr));
                                }
                            } else if submit == &Some(true) {
                                return Err("无法确认输入值和焦点，未按回车，请先核对当前内容".into());
                            }
                            if let Some(v) = ver.filter(|v| v["ok"] == false) {
                                let reason = v["reason"].as_str().unwrap_or("值未写入或焦点丢失");
                                return Err(format!("向 {target_desc} 输入失败：{reason}"));
                            }
                        }
                        if submit == &Some(true) {
                            may_navigate = true;
                            last_pointer_target = None;
                            self.press_key(&sid, "Enter", true, active_cast).await?;
                        } else if let Some((cx, cy)) = cand_pt {
                            last_pointer_target = Some(LastPointerTarget {
                                is_click: true,
                                id: eff_id.filter(|&e| e > 0),
                                x: cx,
                                y: cy,
                                nav_seq: cur_nav_seq,
                            });
                        }
                        Ok(format!(
                            "typed into {target_desc}{}",
                            if submit == &Some(true) { " + Enter" } else { "" },
                        ))
                    }
                }
                Step::Hover { id, target, x, y } => {
                    did_hover = true;
                    let (tx, ty, hover_id, desc) = if let Some((eid, r)) = self.resolve_step_target(&sid, *id, target.as_ref(), "hover").await? {
                        (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0), (eid > 0).then_some(eid), format!("[{eid}]"))
                    } else if let (Some(px), Some(py)) = (x, y) {
                        (*px, *py, None, "target".to_string())
                    } else {
                        return Err("hover 需提供 id、target 或 x/y 坐标".into());
                    };
                    let cur_nav_seq = self.inner.sessions.lock().unwrap().get(&sid).map(|m| m.nav_seq).unwrap_or(0);
                    self.move_cursor(&sid, tx, ty, glide_ms, active_cast).await?;
                    last_pointer_target = Some(LastPointerTarget { is_click: false, id: hover_id, x: tx, y: ty, nav_seq: cur_nav_seq });
                    Ok(format!("hovered {desc}"))
                }
                Step::Drag {
                    id,
                    from_id,
                    to_id,
                    target,
                    x,
                    y,
                    x1,
                    y1,
                    to_x,
                    to_y,
                    x2,
                    y2,
                    mode,
                    duration_ms,
                } => {
                    let mut src_id = from_id.or(*id);
                    let dst_id = *to_id;
                    let mut sx1 = x1.or(*x);
                    let mut sy1 = y1.or(*y);
                    let mut sx2 = x2.or(*to_x);
                    let mut sy2 = y2.or(*to_y);
                    if let Some(fid) = src_id {
                        let r1 = self.resolve_element(&sid, fid, "click").await?;
                        sx1 = r1["x"].as_f64();
                        sy1 = r1["y"].as_f64();
                    } else if target.is_some() {
                        if let Some((eid, r1)) = self.resolve_step_target(&sid, None, target.as_ref(), "click").await? {
                            src_id = Some(eid);
                            sx1 = r1["x"].as_f64();
                            sy1 = r1["y"].as_f64();
                        }
                    }
                    if let Some(tid) = dst_id {
                        let r2 = self.resolve_element(&sid, tid, "hover").await?;
                        sx2 = r2["x"].as_f64();
                        sy2 = r2["y"].as_f64();
                    }
                    let (Some(x1v), Some(y1v), Some(x2v), Some(y2v)) = (sx1, sy1, sx2, sy2) else {
                        return Err("drag 需提供起点(id/fromId 或 x/y/x1/y1)与终点(toId 或 toX/toY/x2/y2)".into());
                    };
                    let dur = duration_ms.unwrap_or(240).clamp(80, 1500);
                    let drag_mode = mode.as_deref().unwrap_or("auto");
                    let (src_route, dst_route) = {
                        let sessions = self.inner.sessions.lock().unwrap();
                        let meta = sessions.get(&sid);
                        (
                            src_id.and_then(|i| meta.and_then(|m| m.frame_routes.get(&i).cloned())),
                            dst_id.and_then(|i| meta.and_then(|m| m.frame_routes.get(&i).cloned())),
                        )
                    };
                    let cross_diff_frames = match (&src_route, &dst_route) {
                        (Some(sr), Some(dr)) => sr.frame_id != dr.frame_id || sr.session_id != dr.session_id,
                        _ => false,
                    };
                    let same_route = if cross_diff_frames { None } else { src_route.or(dst_route) };
                    let (html5_sid, html5_fid, fx1, fy1, fx2, fy2) = if let Some(ref r) = same_route {
                        let (ox, oy, sx, sy, _) = self.iframe_transform(&sid, &r.parent_chain).await.unwrap_or((0.0, 0.0, 1.0, 1.0, [0.0; 4]));
                        (
                            r.session_id.clone().unwrap_or_else(|| sid.clone()),
                            r.frame_id.clone(),
                            if sx != 0.0 { (x1v - ox) / sx } else { x1v },
                            if sy != 0.0 { (y1v - oy) / sy } else { y1v },
                            if sx != 0.0 { (x2v - ox) / sx } else { x2v },
                            if sy != 0.0 { (y2v - oy) / sy } else { y2v },
                        )
                    } else {
                        (sid.clone(), main_frame.clone(), x1v, y1v, x2v, y2v)
                    };

                    let from_js = src_id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                    let to_js = dst_id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                    let mut use_html5 = drag_mode == "html5" && !cross_diff_frames;
                    if drag_mode == "auto" && !cross_diff_frames {
                        use_html5 = self
                            .eval_in_frame(
                                &sid,
                                &html5_sid,
                                &html5_fid,
                                &format!("__novaBrowser.isHtml5Draggable({from_js},{fx1:.1},{fy1:.1})"),
                            )
                            .await
                            .ok()
                            .is_some_and(|v| v == true);
                    }
                    self.move_cursor(&sid, x1v, y1v, glide_ms, active_cast).await?;
                    if use_html5 {
                        if active_cast && html5_fid != main_frame {
                            let _ = self
                                .eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.cursor.glideDrag({x1v:.1},{y1v:.1},{x2v:.1},{y2v:.1},{dur})"))
                                .await;
                        }
                        let hres = self
                            .eval_in_frame(
                                &sid,
                                &html5_sid,
                                &html5_fid,
                                &format!(
                                    "__novaBrowser.html5DragDrop({from_js},{fx1:.1},{fy1:.1},{to_js},{fx2:.1},{fy2:.1},{dur})"
                                ),
                            )
                            .await
                            .ok();
                        if hres.as_ref().is_some_and(|v| v["ok"] == true) {
                            let _ = self.call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x2v, "y": y2v}), Some(&sid)).await;
                            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                                m.cursor = Some((x2v, y2v));
                            }
                            return Ok("dragged (html5 DataTransfer)".into());
                        }
                        // Reset cursor cleanly to drag origin so pointer fallback never sweeps backwards (x2,y2)->(x1,y1)->(x2,y2).
                        if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                            m.cursor = Some((x1v, y1v));
                        }
                        if active_cast {
                            let _ = self
                                .eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.cursor.drag('start',{x1v:.1},{y1v:.1})"))
                                .await;
                        }
                        let _ = self.call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x1v, "y": y1v}), Some(&sid)).await;
                    }
                    // Anthropomorphic Fitts pointer trajectory: press -> 6px drag-threshold nudge + 1 frame -> eased arc -> 45ms target dwell -> release!
                    let segs = (dur / 22).clamp(8, 14);
                    let dx = x2v - x1v;
                    let dy = y2v - y1v;
                    let dist = dx.hypot(dy);
                    if active_cast {
                        let _ = self
                            .eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.cursor.glideDrag({x1v:.1},{y1v:.1},{x2v:.1},{y2v:.1},{dur})"))
                            .await;
                    }
                    self.call("Input.dispatchMouseEvent", json!({"type":"mousePressed","x":x1v,"y":y1v,"button":"left","buttons":1,"clickCount":1}), Some(&sid)).await?;
                    if dist >= 6.0 {
                        let nudge = (dist * 0.35).min(6.0);
                        self.call(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseMoved",
                                "x": x1v + (dx / dist) * nudge,
                                "y": y1v + (dy / dist) * nudge,
                                "button": "left",
                                "buttons": 1
                            }),
                            Some(&sid),
                        )
                        .await?;
                        tokio::time::sleep(Duration::from_millis(16)).await;
                    }
                    let (nx, ny) = if dist > 1.0 { (-dy / dist, dx / dist) } else { (0.0, 0.0) };
                    let arc_amp = (dist * 0.025).min(8.0);
                    let step_sleep = (dur / segs).max(10);
                    for i in 1..=segs {
                        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            break;
                        }
                        let t = i as f64 / segs as f64;
                        let ease = t * t * (3.0 - 2.0 * t);
                        let arc = if i == segs { 0.0 } else { (std::f64::consts::PI * t).sin() * arc_amp };
                        let px = if i == segs { x2v } else { x1v + dx * ease + nx * arc };
                        let py = if i == segs { y2v } else { y1v + dy * ease + ny * arc };
                        self.call("Input.dispatchMouseEvent", json!({"type":"mouseMoved","x":px,"y":py,"button":"left","buttons":1}), Some(&sid)).await?;
                        tokio::time::sleep(Duration::from_millis(step_sleep)).await;
                    }
                    if !cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        tokio::time::sleep(Duration::from_millis(45)).await;
                    }
                    self.call("Input.dispatchMouseEvent", json!({"type":"mouseReleased","x":x2v,"y":y2v,"button":"left","buttons":0,"clickCount":1}), Some(&sid)).await?;
                    if active_cast {
                        let _ = self.eval_in_frame(&sid, &sid, &main_frame, &format!("__novaBrowser.cursor.drag('end',{x2v:.1},{y2v:.1})")).await;
                    }
                    if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                        m.cursor = Some((x2v, y2v));
                    }
                    Ok("dragged".into())
                }
                Step::Scroll { dy, dx, axis, id, target, x, y } => {
                    let mut eff_id = *id;
                    if eff_id.is_none() && target.is_some() {
                        if let Some((eid, _)) = self.resolve_step_target(&sid, None, target.as_ref(), "scroll").await? {
                            eff_id = Some(eid);
                        }
                    }
                    let id_js = eff_id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                    let axis_str = if axis.as_deref() == Some("x") || (*dx != 0 && *dy == 0) { "x" } else { "y" };
                    let has_coords = x.is_some() && y.is_some();
                    let route = {
                        let sessions = self.inner.sessions.lock().unwrap();
                        let meta = sessions.get(&sid);
                        if let Some(ref eid) = eff_id {
                            meta.and_then(|m| m.frame_routes.get(eid).cloned())
                        } else if !has_coords {
                            meta.and_then(|m| m.scroll_frame.clone())
                        } else {
                            None
                        }
                    };
                    let (target_sid, target_fid) = match route.as_ref() {
                        Some(r) => (r.session_id.as_deref().unwrap_or(&sid), r.frame_id.as_str()),
                        None => (sid.as_str(), main_frame.as_str()),
                    };
                    let at_x = x.map(|v| format!("{v:.1}")).unwrap_or_else(|| "null".into());
                    let at_y = y.map(|v| format!("{v:.1}")).unwrap_or_else(|| "null".into());
                    let info = self
                        .eval_in_frame(
                            &sid,
                            target_sid,
                            target_fid,
                            &format!("__novaBrowser.scrollTarget({id_js},{at_x},{at_y},{})", json!(axis_str)),
                        )
                        .await
                        .ok();
                    let (mut tx, mut ty) = if let (Some(px), Some(py)) = (x, y) {
                        (*px, *py)
                    } else if let Some(ref iv) = info {
                        (iv["x"].as_f64().unwrap_or(640.0), iv["y"].as_f64().unwrap_or(400.0))
                    } else if let Some(eid) = eff_id {
                        let r = self.resolve_element(&sid, eid, "").await?;
                        (r["x"].as_f64().unwrap_or(640.0), r["y"].as_f64().unwrap_or(400.0))
                    } else {
                        (640.0, 400.0)
                    };
                    let mut rect = info.as_ref().and_then(|iv| {
                        let a = iv["rect"].as_array().filter(|a| a.len() == 4)?;
                        let vals = [a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?, a[3].as_f64()?];
                        vals.iter().all(|v| v.is_finite()).then_some(vals)
                    });
                    if let (Some(r), true, true) = (route.as_ref(), info.is_some(), !has_coords) {
                        if let Ok((ox, oy, sx, sy, _)) = self.iframe_transform(&sid, &r.parent_chain).await {
                            tx = ox + tx * sx;
                            ty = oy + ty * sy;
                            if let Some([rl, rt, rr, rb]) = rect {
                                rect = Some([ox + rl * sx, oy + rt * sy, ox + rr * sx, oy + rb * sy]);
                            }
                        }
                    }
                    // Keep cursor in place on bare scroll when already inside the scroll container (modest inner margin).
                    let mut keep_cursor = false;
                    if !has_coords {
                        if let (Some([rl, rt, rr, rb]), Some((lx, ly))) = (
                            rect,
                            self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.cursor),
                        ) {
                            let mx = ((rr - rl) * 0.15).max(0.0).min(24.0);
                            let my = ((rb - rt) * 0.15).max(0.0).min(24.0);
                            if lx.is_finite()
                                && ly.is_finite()
                                && lx >= rl + mx
                                && lx <= rr - mx
                                && ly >= rt + my
                                && ly <= rb - my
                            {
                                tx = lx;
                                ty = ly;
                                keep_cursor = true;
                            }
                        }
                    }
                    let before_top = info.as_ref().and_then(|v| v["top"].as_i64()).unwrap_or(0);
                    let before_left = info.as_ref().and_then(|v| v["left"].as_i64()).unwrap_or(0);
                    if !keep_cursor {
                        self.move_cursor(&sid, tx, ty, scroll_glide_ms, active_cast).await?;
                    }
                    self.call(
                        "Input.dispatchMouseEvent",
                        json!({"type": "mouseWheel", "x": tx, "y": ty, "deltaX": dx, "deltaY": dy}),
                        Some(&sid),
                    )
                    .await?;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let use_last = has_coords || axis_str == "x";
                    let after = self
                        .eval_in_frame(
                            &sid,
                            target_sid,
                            target_fid,
                            &format!("__novaBrowser.verifyOrFallbackScroll({id_js},{dx},{dy},{before_top},{before_left},{use_last})"),
                        )
                        .await
                        .ok();
                    if axis_str == "x" {
                        if let Some(a) = after.filter(|v| v["afterLeft"].is_i64()) {
                            Ok(format!(
                                "scrolled x: {} -> {}/{}",
                                a["beforeLeft"].as_i64().unwrap_or(before_left),
                                a["afterLeft"].as_i64().unwrap_or(before_left),
                                a["maxX"].as_i64().unwrap_or(0)
                            ))
                        } else {
                            Ok(format!("scrolled dx={dx} dy={dy}"))
                        }
                    } else if let Some(a) = after.filter(|v| v["afterTop"].is_i64()) {
                        Ok(format!(
                            "scrolled y: {} -> {}/{}",
                            a["beforeTop"].as_i64().unwrap_or(before_top),
                            a["afterTop"].as_i64().unwrap_or(before_top),
                            a["maxY"].as_i64().unwrap_or(0)
                        ))
                    } else {
                        Ok(format!("scrolled dx={dx} dy={dy}"))
                    }
                }
                Step::Press { key } => {
                    if key.eq_ignore_ascii_case("Enter") {
                        may_navigate = true;
                    }
                    if let Some(copied) = self.press_key(&sid, key, true, active_cast).await? {
                        captured_clipboard = Some(format_clipboard_value(&copied));
                    }
                    Ok(format!("pressed {key}"))
                }
                Step::Dismiss => {
                    may_navigate = true;
                    let mut ov_route: Option<FrameRoute> = None;
                    let mut ov = self
                        .eval_in_frame(&sid, &sid, &main_frame, "__novaBrowser.overlayState()")
                        .await
                        .unwrap_or_else(|_| json!({"open": false}));
                    if ov["open"] != true {
                        let candidate = self
                            .inner
                            .sessions
                            .lock()
                            .unwrap()
                            .get(&sid)
                            .and_then(|m| m.overlay_frame.clone());
                        if let Some(r) = candidate {
                            let r_sid = r.session_id.as_deref().unwrap_or(&sid);
                            if let Ok(fov) = self.eval_in_frame(&sid, r_sid, &r.frame_id, "__novaBrowser.overlayState()").await {
                                if fov["open"] == true {
                                    ov = self.transform_overlay_points(&sid, fov, Some(&r)).await;
                                    ov_route = Some(r);
                                }
                            }
                        }
                    } else {
                        ov = self.transform_overlay_points(&sid, ov, None).await;
                    }
                    let initial_ov = ov.clone();
                    let (chk_sid, chk_fid) = match ov_route.as_ref() {
                        Some(r) => (r.session_id.as_deref().unwrap_or(&sid), r.frame_id.as_str()),
                        None => (sid.as_str(), main_frame.as_str()),
                    };
                    let was_open = ov["open"] == true;
                    // No open overlay detected: send Escape only (never blind-click blank page background).
                    if !was_open {
                        self.press_key(&sid, "Escape", true, active_cast).await?;
                        dismissed_outcome = Some(false);
                        return Ok("dismiss: no overlay detected; pressed Escape (dismissed: false)".into());
                    }
                    // Unified order (matches worker.js):
                    // - `!hasConfirm` popovers: try verified inert outside click first (preserves drafts), then Escape fallback.
                    // - `hasConfirm` dialogs/overlays: try Escape first, then verified inert outside click fallback.
                    // - Step 3 (both): unambiguous top-right dedicated close button (`ov["closePoint"]`).
                    let keep_draft = initial_ov["hasConfirm"] == false;
                    let mut clicked_outside = false;
                    let mut pressed_escape = false;
                    let order = if keep_draft { ["outside", "escape"] } else { ["escape", "outside"] };
                    for method in order {
                        if method == "outside" {
                            if let Some(pt) = ov["outsidePoint"].as_array().filter(|a| a.len() == 2).cloned() {
                                let ox = pt[0].as_f64().unwrap_or(0.0);
                                let oy = pt[1].as_f64().unwrap_or(0.0);
                                self.move_cursor(&sid, ox, oy, glide_ms, active_cast).await?;
                                self.click_point(&sid, ox, oy, "left", 1, active_cast).await?;
                                clicked_outside = true;
                                let (closed, after_click) = self
                                    .poll_overlay_closed(&sid, chk_sid, chk_fid, &initial_ov, DISMISS_POLL_TIMEOUT, cancelled)
                                    .await?;
                                if closed {
                                    dismissed_outcome = Some(true);
                                    return Ok("dismissed overlay by clicking inert whitespace".into());
                                }
                                ov = self.transform_overlay_points(&sid, after_click, ov_route.as_ref()).await;
                            }
                        } else {
                            self.press_key(&sid, "Escape", true, active_cast).await?;
                            pressed_escape = true;
                            let (closed, after_esc) = self
                                .poll_overlay_closed(&sid, chk_sid, chk_fid, &initial_ov, DISMISS_POLL_TIMEOUT, cancelled)
                                .await?;
                            if closed {
                                dismissed_outcome = Some(true);
                                return Ok("dismissed overlay via Escape".into());
                            }
                            ov = self.transform_overlay_points(&sid, after_esc, ov_route.as_ref()).await;
                        }
                    }
                    if let Some(cpt) = ov["closePoint"].as_array().filter(|a| a.len() == 2).cloned() {
                        let cx = cpt[0].as_f64().unwrap_or(0.0);
                        let cy = cpt[1].as_f64().unwrap_or(0.0);
                        self.move_cursor(&sid, cx, cy, glide_ms, active_cast).await?;
                        self.click_point(&sid, cx, cy, "left", 1, active_cast).await?;
                        let (closed, _) = self
                            .poll_overlay_closed(&sid, chk_sid, chk_fid, &initial_ov, DISMISS_POLL_TIMEOUT, cancelled)
                            .await?;
                        dismissed_outcome = Some(closed);
                        if !closed {
                            step_pending_dismiss = Some(self.overlay_for_view(&sid, &initial_ov, ov_route.as_ref()).await);
                        }
                        return Ok(if closed {
                            "dismissed overlay via close button".into()
                        } else {
                            "dismiss: overlay remained open after Escape, inert click, and close button (dismissed: false)".into()
                        });
                    }
                    dismissed_outcome = Some(false);
                    step_pending_dismiss = Some(self.overlay_for_view(&sid, &initial_ov, ov_route.as_ref()).await);
                    Ok(if clicked_outside && pressed_escape {
                        "dismiss: overlay remained open after Escape and inert click (dismissed: false)".into()
                    } else if clicked_outside {
                        "dismiss: overlay remained open after inert click (dismissed: false)".into()
                    } else {
                        "dismiss: no safe inert blank point found after Escape; skipped click (dismissed: false)".into()
                    })
                }
                Step::Wait { ms } => {
                    if active_cast {
                        let _ = self.eval_in_frame(&sid, &sid, &main_frame, "__novaBrowser?.cursor?.keepAlive?.()").await;
                    }
                    let total = (*ms).min(10000);
                    if trailing_wait_start.is_some_and(|start| step_idx >= start) {
                        absorbed_wait_ms = absorbed_wait_ms.saturating_add(total);
                    } else {
                        let mut elapsed = 0u64;
                        while elapsed < total {
                            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                                return Err("操作已取消".into());
                            }
                            let step_ms = (total - elapsed).min(100);
                            tokio::time::sleep(Duration::from_millis(step_ms)).await;
                            elapsed += step_ms;
                        }
                    }
                    Ok(format!("waited {ms}ms"))
                }
                Step::WaitUntil { selector, text, gone_text, url_contains, network_idle, timeout_ms } => {
                    let budget = timeout_ms.unwrap_or(10_000).clamp(100, 60_000);
                    let deadline = Instant::now() + Duration::from_millis(budget);
                    if let Some(phase1_ms) = crate::browser::engine::wait_until_conflict_phase1_ms(
                        text.as_deref(),
                        gone_text.as_deref(),
                        budget,
                    ) {
                        // Contradictory text + goneText (e.g. text="Loading", goneText="Loading"):
                        // Phase 1 briefly watches for `text` to appear (<= min(600ms, budget/4), non-fatal if already gone),
                        // Phase 2 waits for `goneText` to disappear alongside any other predicates.
                        if phase1_ms > 0 {
                            if let Some(t) = text {
                                let p1_deadline = deadline.min(Instant::now() + Duration::from_millis(phase1_ms));
                                let _ = self
                                    .run_wait_until_phase(&sid, &main_frame, &json!({ "text": t }), false, false, p1_deadline, cancelled)
                                    .await?;
                            }
                        }
                        let mut p2_spec = serde_json::Map::new();
                        if let Some(s) = selector { p2_spec.insert("selector".into(), json!(s)); }
                        if let Some(g) = gone_text { p2_spec.insert("goneText".into(), json!(g)); }
                        if let Some(u) = url_contains { p2_spec.insert("urlContains".into(), json!(u)); }
                        match self
                            .run_wait_until_phase(
                                &sid,
                                &main_frame,
                                &Value::Object(p2_spec),
                                gone_text.is_some(),
                                *network_idle == Some(true),
                                deadline,
                                cancelled,
                            )
                            .await?
                        {
                            Ok(()) => Ok("wait_until satisfied (two-phase)".into()),
                            Err(detail) => Err(format!("wait_until 超时（{budget}ms）：{detail}")),
                        }
                    } else {
                        let mut spec = serde_json::Map::new();
                        if let Some(s) = selector { spec.insert("selector".into(), json!(s)); }
                        if let Some(t) = text { spec.insert("text".into(), json!(t)); }
                        if let Some(g) = gone_text { spec.insert("goneText".into(), json!(g)); }
                        if let Some(u) = url_contains { spec.insert("urlContains".into(), json!(u)); }
                        match self
                            .run_wait_until_phase(
                                &sid,
                                &main_frame,
                                &Value::Object(spec),
                                gone_text.is_some(),
                                *network_idle == Some(true),
                                deadline,
                                cancelled,
                            )
                            .await?
                        {
                            Ok(()) => Ok("wait_until satisfied".into()),
                            Err(detail) => Err(format!("wait_until 超时（{budget}ms）：{detail}")),
                        }
                    }
                }
                Step::Expect { selector, text, gone_text, url_contains, id, target, value } => {
                    let mut eff_id = *id;
                    if eff_id.is_none() && target.is_some() {
                        if let Some((eid, _)) = self.resolve_step_target(&sid, None, target.as_ref(), "expect").await? {
                            eff_id = Some(eid);
                        }
                    }
                    let route = eff_id.and_then(|eid| {
                        self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.frame_routes.get(&eid).cloned())
                    });
                    let (target_sid, target_fid) = match route.as_ref() {
                        Some(r) => (r.session_id.as_deref().unwrap_or(&sid), r.frame_id.as_str()),
                        None => (sid.as_str(), main_frame.as_str()),
                    };
                    let mut spec = serde_json::Map::new();
                    if let Some(s) = selector { spec.insert("selector".into(), json!(s)); }
                    if let Some(t) = text { spec.insert("text".into(), json!(t)); }
                    if let Some(g) = gone_text { spec.insert("goneText".into(), json!(g)); }
                    if let Some(u) = url_contains { spec.insert("urlContains".into(), json!(u)); }
                    if let Some(eid) = eff_id { spec.insert("id".into(), json!(eid)); }
                    if let Some(v) = value { spec.insert("value".into(), json!(v)); }
                    let spec_val = Value::Object(spec);
                    let mut chk = self
                        .eval_in_frame_opts(
                            &sid,
                            target_sid,
                            target_fid,
                            &format!("__novaBrowser.checkExpect({spec_val})"),
                            cancelled,
                            Duration::from_secs(5),
                        )
                        .await
                        .unwrap_or_else(|e| json!({"ok": false, "detail": e}));
                    if eff_id.is_none() {
                        let has_iframes_hint = chk.get("hasIframes").and_then(Value::as_bool);
                        let (mut child_frames, dirty_now) = self
                            .inner
                            .sessions
                            .lock()
                            .unwrap()
                            .get(&sid)
                            .map(|m| (m.all_frames.values().cloned().collect::<Vec<_>>(), m.frames_dirty))
                            .unwrap_or_default();
                        let main_has_gone = gone_text.is_some()
                            && chk["checks"]
                                .as_array()
                                .is_some_and(|arr| arr.iter().any(|item| item["kind"] == "goneText" && item["ok"] != true));
                        if chk["ok"] == true {
                            if let Some(gt) = gone_text.as_deref() {
                                if !child_frames.is_empty() || has_iframes_hint == Some(true) || dirty_now {
                                    if child_frames.is_empty() || dirty_now {
                                        child_frames = self.refresh_child_frames(&sid).await;
                                    }
                                    if !child_frames.is_empty() {
                                        if let Ok((_, true, _, Some(sub_gone))) = self
                                            .check_child_frames_expect(
                                                &sid,
                                                &child_frames,
                                                &json!({ "goneText": gt }),
                                                cancelled,
                                                Duration::from_millis(2500),
                                                false,
                                                true,
                                            )
                                            .await
                                        {
                                            chk = sub_gone;
                                        }
                                    }
                                }
                            }
                        } else if !main_has_gone {
                            if dirty_now || (has_iframes_hint == Some(true) && child_frames.is_empty()) {
                                child_frames = self.refresh_child_frames(&sid).await;
                            }
                            let main_url_ok = url_contains.is_some()
                                && chk["checks"]
                                    .as_array()
                                    .is_some_and(|arr| arr.iter().any(|item| item["kind"] == "urlContains" && item["ok"] == true));
                            let mut child_spec = serde_json::Map::new();
                            if let Some(s) = selector.as_ref() {
                                child_spec.insert("selector".into(), json!(s));
                            }
                            if let Some(t) = text.as_ref() {
                                child_spec.insert("text".into(), json!(t));
                            }
                            if !main_url_ok {
                                if let Some(u) = url_contains.as_ref() {
                                    child_spec.insert("urlContains".into(), json!(u));
                                }
                            }
                            if !child_frames.is_empty() && !child_spec.is_empty() {
                                if let Ok((true, _, _, Some(sub_chk))) = self
                                    .check_child_frames_expect(
                                        &sid,
                                        &child_frames,
                                        &Value::Object(child_spec),
                                        cancelled,
                                        Duration::from_millis(2500),
                                        true,
                                        false,
                                    )
                                    .await
                                {
                                    let gone_ok = match gone_text.as_deref() {
                                        Some(gt) => self
                                            .check_child_frames_expect(
                                                &sid,
                                                &child_frames,
                                                &json!({ "goneText": gt }),
                                                cancelled,
                                                Duration::from_millis(2500),
                                                false,
                                                true,
                                            )
                                            .await
                                            .map(|(_, failed, _, _)| !failed)
                                            .unwrap_or(true),
                                        None => true,
                                    };
                                    if gone_ok {
                                        chk = sub_chk;
                                    }
                                }
                            }
                        }
                    }
                    let passed = chk["ok"] == true;
                    let detail = chk["detail"].as_str().unwrap_or_default().to_string();
                    expect_results.push(chk);
                    Ok(if passed { "expect passed".into() } else { format!("expect failed ({detail})") })
                }
                Step::CollectList { id, container_selector, item_selector, max_items, max_scrolls, scroll_step } => {
                    let route = id.and_then(|eid| {
                        self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.frame_routes.get(&eid).cloned())
                    });
                    let (target_sid, target_fid) = match route.as_ref() {
                        Some(r) => (r.session_id.as_deref().unwrap_or(&sid), r.frame_id.as_str()),
                        None => (sid.as_str(), main_frame.as_str()),
                    };
                    let mut spec = serde_json::Map::new();
                    if let Some(eid) = id { spec.insert("id".into(), json!(eid)); }
                    if let Some(c) = container_selector { spec.insert("containerSelector".into(), json!(c)); }
                    if let Some(i) = item_selector { spec.insert("itemSelector".into(), json!(i)); }
                    if let Some(m) = max_items { spec.insert("maxItems".into(), json!(m)); }
                    if let Some(ms) = max_scrolls { spec.insert("maxScrolls".into(), json!(ms)); }
                    if let Some(ss) = scroll_step { spec.insert("scrollStep".into(), json!(ss)); }
                    let spec_val = Value::Object(spec);
                    let res = self
                        .eval_in_frame_opts(
                            &sid,
                            target_sid,
                            target_fid,
                            &format!("__novaBrowser.collectList({spec_val})"),
                            cancelled,
                            Duration::from_secs(45),
                        )
                        .await?;
                    let count = res["totalCollected"].as_u64().unwrap_or(0);
                    collected = Some(res);
                    Ok(format!("collected {count} list item(s)"))
                }
                Step::Upload { selector, id, target, files } => {
                    let extra_dirs = [self.download_dir()];
                    let extra_files = self.completed_download_paths();
                    let resolved_files = upload_files_with_allowlist(root, files, &extra_dirs, &extra_files)?;
                    let mut eff_id = *id;
                    let mut resolved_btn: Option<Value> = None;
                    if eff_id.is_none() && target.is_some() {
                        if let Some((eid, r)) = self.resolve_step_target(&sid, None, target.as_ref(), "click").await? {
                            eff_id = Some(eid);
                            resolved_btn = Some(r);
                        }
                    }
                    let has_sel = selector.as_deref().is_some_and(|s| !s.trim().is_empty());
                    // 1. Fast path: fulfill CDP-intercepted fileChooserOpened directly (always clearing stale state!).
                    let intercepted_fc = if eff_id.is_none() && !has_sel {
                        self.inner.sessions.lock().unwrap().get_mut(&sid).and_then(|m| m.file_chooser.take())
                    } else {
                        None
                    };
                    if let Some(fc) = intercepted_fc {
                        if let Some(bnid) = fc["backendNodeId"].as_i64() {
                            let fc_sid = fc["sessionId"].as_str().unwrap_or(&sid);
                            if self
                                .call("DOM.setFileInputFiles", json!({"backendNodeId": bnid, "files": resolved_files}), Some(fc_sid))
                                .await
                                .is_ok()
                            {
                                return Ok(format!("uploaded {} file(s) via intercepted fileChooser", resolved_files.len()));
                            }
                            // Stale backendNodeId — fall through cleanly to DOM search!
                        }
                    }
                    let sel_js = selector.as_deref().map(|s| json!(s).to_string()).unwrap_or_else(|| "null".into());
                    let id_js = eff_id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                    let expr = format!("__novaBrowser.findFileInput({sel_js},{id_js})");
                    let mut targets: Vec<(String, String)> = Vec::new();
                    let mut need_frame_refresh = false;
                    {
                        let sessions = self.inner.sessions.lock().unwrap();
                        if let Some(ref eid) = eff_id {
                            if let Some(r) = sessions.get(&sid).and_then(|m| m.frame_routes.get(eid)) {
                                targets.push((r.session_id.clone().unwrap_or_else(|| sid.clone()), r.frame_id.clone()));
                            }
                        }
                        if targets.is_empty() {
                            need_frame_refresh = sessions
                                .get(&sid)
                                .is_some_and(|m| m.frames_dirty || m.all_frames.is_empty());
                        }
                    }
                    if targets.is_empty() {
                        if need_frame_refresh {
                            let _ = self.refresh_child_frames(&sid).await;
                        }
                        let sessions = self.inner.sessions.lock().unwrap();
                        targets.push((sid.clone(), main_frame.clone()));
                        let mut seen = HashSet::from([(sid.clone(), main_frame.clone())]);
                        if let Some(meta) = sessions.get(&sid) {
                            for r in meta.all_frames.values().chain(meta.frame_routes.values()) {
                                let k = (r.session_id.clone().unwrap_or_else(|| sid.clone()), r.frame_id.clone());
                                if seen.insert(k.clone()) {
                                    targets.push(k);
                                }
                            }
                        }
                    }
                    let mut uploaded = false;
                    let mut last_err = None;
                    for (t_sid, t_fid) in targets {
                        let Ok(ctx) = self.ensure_world(&sid, &t_sid, &t_fid).await else { continue };
                        let Ok(reply) = self
                            .call_opts("Runtime.evaluate", json!({"expression": expr, "contextId": ctx, "returnByValue": false}), Some(&t_sid), cancelled, true, Duration::from_secs(6))
                            .await
                        else {
                            continue;
                        };
                        if let Some(exc) = reply.get("exceptionDetails") {
                            last_err = Some(exc["exception"]["description"].as_str().unwrap_or("上传目标校验失败").to_string());
                            continue;
                        }
                        let Some(obj) = reply["result"]["objectId"].as_str() else { continue };
                        let up = self.call("DOM.setFileInputFiles", json!({"objectId": obj, "files": resolved_files}), Some(&t_sid)).await;
                        let _ = self.call("Runtime.releaseObject", json!({"objectId": obj}), Some(&t_sid)).await;
                        match up {
                            Ok(_) => {
                                if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                                    m.file_chooser = None;
                                }
                                uploaded = true;
                                break;
                            }
                            Err(e) => last_err = Some(e),
                        }
                    }

                    // 3. 1-Step Dynamic File Upload: click button [id] under Page.setInterceptFileChooserDialog and fulfill fileChooserOpened!
                    if !uploaded && last_err.is_none() {
                        if let Some(eid) = eff_id {
                            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                                m.file_chooser = None;
                            }
                            let r = match resolved_btn {
                                Some(v) => v,
                                None => self.resolve_element(&sid, eid, "click").await?,
                            };
                            let (bx, by) = (r["x"].as_f64().unwrap_or(0.0), r["y"].as_f64().unwrap_or(0.0));
                            let notified = self.inner.fc_notify.notified();
                            self.move_cursor(&sid, bx, by, glide_ms, active_cast).await?;
                            self.click_point(&sid, bx, by, "left", 1, active_cast).await?;
                            let _ = tokio::time::timeout(Duration::from_millis(400), notified).await;
                            let fc_opt = self.inner.sessions.lock().unwrap().get_mut(&sid).and_then(|m| m.file_chooser.take());
                            if let Some(fc) = fc_opt {
                                if let Some(bnid) = fc["backendNodeId"].as_i64() {
                                    let fc_sid = fc["sessionId"].as_str().unwrap_or(&sid);
                                    self.call("DOM.setFileInputFiles", json!({"backendNodeId": bnid, "files": resolved_files}), Some(fc_sid)).await?;
                                    return Ok(format!("uploaded {} file(s) via clicked fileChooser [{eid}]", resolved_files.len()));
                                }
                            }
                        }
                    }

                    if !uploaded {
                        return Err(last_err.unwrap_or_else(|| "未找到可用的 file input（支持 selector、元素 id 或点击触发文件选择器）".into()));
                    }
                    Ok(format!("uploaded {} file(s)", resolved_files.len()))
                }
                }
            }
            .await;
            match outcome {
                Ok(msg) => {
                    if is_interactive_step(step) {
                        last_interactive_at = Some(Instant::now());
                    }
                    completed += 1;
                    let action_idx = actions_log.len();
                    actions_log.push(msg);
                    if let Some(initial_ov) = step_pending_dismiss {
                        pending_dismiss = Some(PendingDismiss { action_idx, initial_ov });
                    }
                }
                Err(err) if err == DIALOG_INTERRUPTED => {
                    let kind = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .and_then(|m| m.dialog.as_ref().and_then(|d| d["type"].as_str()).map(str::to_string))
                        .unwrap_or_else(|| "dialog".into());
                    failure = Some(format!("操作期间弹出原生弹窗（{kind}），请先使用 op=\"dialog\" 处理"));
                    break;
                }
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
            // Check if a popup/new tab was opened mid-batch
            let newly_opened: Vec<TabInfo> = self
                .list_tabs()
                .into_iter()
                .filter(|t| !before_tags.contains(&t.tag) && t.opener_tag.as_deref() == Some(tag))
                .collect();
            if !newly_opened.is_empty() && completed < steps.len() {
                break;
            }
        }

        // Causal XHR drain + 1.2s Frozen-Renderer Bailout (C-01, C-04) + Trailing wait(ms) Causal Settle Absorption!
        let mut renderer_frozen = false;
        let dialog_after = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone());
        if view_opts.is_some() && failure.is_none() && dialog_after.is_none() && !cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            if may_navigate || absorbed_wait_ms > 0 {
                let settle_started = Instant::now();
                if absorbed_wait_ms > 0 {
                    let floor_target = absorbed_wait_ms.min(60);
                    let elapsed_since_act = last_interactive_at
                        .map(|t| t.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    let floor_rem = floor_target.saturating_sub(elapsed_since_act).max(15);
                    let mut slept = 0u64;
                    while slept < floor_rem {
                        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            failure = Some("操作已取消".into());
                            break;
                        }
                        let slice = (floor_rem - slept).min(25);
                        tokio::time::sleep(Duration::from_millis(slice)).await;
                        slept += slice;
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let (is_loading, has_dlg) = self
                    .inner
                    .sessions
                    .lock()
                    .unwrap()
                    .get(&sid)
                    .map(|m| (m.loading, m.dialog.is_some()))
                    .unwrap_or((false, false));
                if failure.is_none() && !has_dlg && !cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    if is_loading {
                        self.wait_for_load_cancellable(&sid, Duration::from_millis(3000), cancelled).await;
                    } else {
                        let net_cap = if absorbed_wait_ms > 0 {
                            absorbed_wait_ms.min(3000).max(650)
                        } else {
                            650
                        };
                        let net_deadline = Instant::now() + Duration::from_millis(net_cap);
                        loop {
                            if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                                break;
                            }
                            let (causal_busy, dlg_now) = self
                                .inner
                                .sessions
                                .lock()
                                .unwrap()
                                .get_mut(&sid)
                                .map(|m| {
                                    let _ = prune_in_flight_xhr(m);
                                    (m.in_flight_xhr.keys().any(|id| !pre_act_xhr.contains(id)), m.dialog.is_some())
                                })
                                .unwrap_or((false, false));
                            if !causal_busy || dlg_now {
                                break;
                            }
                            let left = net_deadline.saturating_duration_since(Instant::now());
                            if left.is_zero() {
                                break;
                            }
                            let notified = self.inner.net_notify.notified();
                            let _ = tokio::time::timeout(left.min(Duration::from_millis(80)), notified).await;
                        }
                        let max_wait = if absorbed_wait_ms > 0 {
                            absorbed_wait_ms.min(3000).max(480)
                        } else {
                            480
                        };
                        let settle_max = if absorbed_wait_ms > 0 {
                            max_wait
                                .saturating_sub(settle_started.elapsed().as_millis() as u64)
                                .max(180)
                        } else {
                            max_wait
                        };
                        let fast_no_change = if absorbed_wait_ms > 0 {
                            absorbed_wait_ms.min(60).clamp(28, 65)
                        } else {
                            28
                        };
                        let settle_expr = format!(
                            "__novaBrowser.awaitActionSettle ? __novaBrowser.awaitActionSettle(65, {settle_max}, {fast_no_change}, 1000) : __novaBrowser.waitQuiet(80, {}, 35)",
                            settle_max.max(500)
                        );
                        let eval_timeout = Duration::from_millis((settle_max + 700).max(1200));
                        if let Err(err) = self
                            .eval_in_frame_opts(
                                &sid,
                                &sid,
                                &main_frame,
                                &settle_expr,
                                cancelled,
                                eval_timeout,
                            )
                            .await
                        {
                            let dlg_now = self.inner.sessions.lock().unwrap().get(&sid).is_some_and(|m| m.dialog.is_some());
                            if !dlg_now && err.contains("超时") {
                                renderer_frozen = true;
                            }
                        }
                    }
                }
            } else if did_hover {
                // Human-like ~100ms menu-intent settle for delayed CSS/JS cascading hover menus!
                if let Err(err) = self
                    .eval_in_frame_opts(
                        &sid,
                        &sid,
                        &main_frame,
                        "__novaBrowser.awaitActionSettle ? __novaBrowser.awaitActionSettle(100, 420, 95) : __novaBrowser.waitQuiet(100, 420, 95)",
                        cancelled,
                        Duration::from_millis(1200),
                    )
                    .await
                {
                    let dlg_now = self.inner.sessions.lock().unwrap().get(&sid).is_some_and(|m| m.dialog.is_some());
                    if !dlg_now && err.contains("超时") {
                        renderer_frozen = true;
                    }
                }
            } else {
                tokio::time::sleep(Duration::from_millis(12)).await;
            }
        }

        let opened_tabs: Vec<TabInfo> = self
            .list_tabs()
            .into_iter()
            .filter(|t| !before_tags.contains(&t.tag) && t.opener_tag.as_deref() == Some(tag))
            .collect();

        // If a single new controllable tab was opened by the action, observe it automatically!
        let observe_tag = if !renderer_frozen && opened_tabs.len() == 1 && opened_tabs[0].controllable {
            let new_tag = opened_tabs[0].tag.clone();
            if let Ok(nsid) = self.ensure_session(&new_tag).await {
                self.wait_for_load_cancellable(&nsid, Duration::from_millis(3000), cancelled).await;
            }
            *self.inner.active_tag.lock().unwrap() = Some(new_tag.clone());
            new_tag
        } else {
            tag.to_string()
        };

        let mut eff_view_opts = view_opts.cloned();
        if let Some(ref mut vo) = eff_view_opts {
            if vo.screenshot_auto && (failure.is_some() || expect_results.iter().any(|r| r["ok"] != true)
                || action_receipts.last().is_some_and(|r| r["inputVerification"] == "unconfirmed"))
            {
                vo.screenshot = true;
                vo.screenshot_auto = false;
            }
        }
        let view = if !renderer_frozen {
            if let Some(ref vopts) = eff_view_opts {
                self.view_cancellable(&observe_tag, vopts, cancelled).await.ok()
            } else {
                None
            }
        } else {
            None
        };
        let (final_dialog, final_file_chooser) = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(&sid)
            .map(|m| (m.dialog.clone(), m.file_chooser.clone()))
            .unwrap_or((None, None));
        if failure.is_none()
            && !renderer_frozen
            && final_dialog.is_none()
            && observe_tag == tag
            && opened_tabs.is_empty()
        {
            if let Some(ref v) = view {
                if v.dialog.is_none() {
                    reconcile_trailing_dismiss(
                        pending_dismiss.as_ref(),
                        &mut actions_log,
                        &mut dismissed_outcome,
                        v.overlay.as_ref(),
                    );
                }
            }
        }
        let recent_errors = self.recent_error_summary(&sid, started_ms);
        let verified = (!expect_results.is_empty()).then(|| expect_results.iter().all(|r| r["ok"] == true));

        Ok(RawActResult {
            ok: failure.is_none(),
            completed,
            error: failure,
            actions: actions_log,
            opened_tabs,
            view,
            action_ms: started.elapsed().as_millis() as u64,
            dialog: final_dialog,
            file_chooser: final_file_chooser,
            recent_errors,
            verified,
            expect_results,
            collected,
            clipboard: captured_clipboard,
            renderer_frozen,
            dismissed: dismissed_outcome,
            action_receipts,
        })
    }

    #[allow(dead_code)]
    pub(crate) async fn eval(&self, tag: &str, code: &str, with_view: bool) -> Result<Value, String> {
        self.eval_with_options(tag, code, None, None, with_view, None).await
    }

    pub(crate) async fn eval_with_options(
        &self,
        tag: &str,
        code: &str,
        frame_id: Option<&str>,
        element_id: Option<u32>,
        with_view: bool,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Value, String> {
        let sid = self.ensure_session(tag).await?;
        let main_frame = self.main_frame(&sid)?;
        // B7: Guard headless eval when a native JS dialog is blocking the renderer (avoids 6s hang!)
        if let Some(dlg) = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone()) {
            let kind = dlg["type"].as_str().unwrap_or("dialog");
            let msg = clip(dlg["message"].as_str().unwrap_or_default(), 120);
            return Ok(json!({
                "ok": false,
                "error": format!("当前页面存在未处理的原生弹窗（{kind}: \"{msg}\"），脚本执行已中止，请先使用 browser_act(op=\"dialog\") 处理"),
                "dialog": dlg,
            }));
        }
        let (target_sid, target_fid) = if let Some(eid) = element_id {
            let sessions = self.inner.sessions.lock().unwrap();
            if let Some(r) = sessions.get(&sid).and_then(|m| m.frame_routes.get(&eid)) {
                (r.session_id.clone().unwrap_or_else(|| sid.clone()), r.frame_id.clone())
            } else {
                (sid.clone(), main_frame.clone())
            }
        } else if let Some(fid) = frame_id.filter(|f| !f.trim().is_empty()) {
            if fid == main_frame {
                (sid.clone(), main_frame.clone())
            } else {
                let mut found = self
                    .inner
                    .sessions
                    .lock()
                    .unwrap()
                    .get(&sid)
                    .and_then(|m| m.all_frames.get(fid).cloned());
                if found.is_none() {
                    let _ = self.refresh_child_frames(&sid).await;
                    found = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&sid)
                        .and_then(|m| m.all_frames.get(fid).cloned());
                }
                if let Some(r) = found {
                    (r.session_id.unwrap_or_else(|| sid.clone()), r.frame_id)
                } else {
                    return Ok(json!({"ok": false, "error": format!("未找到 frameId={fid}，请先调用 browser_view 查看 frames 列表")}));
                }
            }
        } else {
            (sid.clone(), main_frame.clone())
        };
        let res = match self
            .eval_in_frame_opts(
                &sid,
                &target_sid,
                &target_fid,
                &format!("__novaBrowser.evalCode({},5800)", json!(code)),
                cancelled,
                Duration::from_millis(6200),
            )
            .await
        {
            Ok(v) => v,
            Err(e) if e == DIALOG_INTERRUPTED => {
                let dlg = self.inner.sessions.lock().unwrap().get(&sid).and_then(|m| m.dialog.clone());
                return Ok(json!({
                    "ok": false,
                    "error": "脚本执行期间弹出原生弹窗，已立即中止；请先处理弹窗",
                    "dialog": dlg,
                }));
            }
            Err(e) if e.contains("超时") => return Err("脚本执行超过 6 秒超时".into()),
            Err(e) => return Err(e),
        };
        let mut out = if res["ok"] == true {
            json!({"ok": true, "value": res["value"], "jsonBytes": res["jsonBytes"]})
        } else {
            json!({"ok": false, "error": res["error"].as_str().unwrap_or("脚本执行失败")})
        };
        if with_view {
            if let Ok(v) = self.view_cancellable(tag, &ViewOptions::default(), cancelled).await {
                out["rawView"] = serde_json::to_value(v).unwrap_or(Value::Null);
            }
        }
        Ok(out)
    }

    pub(crate) async fn debug(&self, tag: &str, kind: &str, query: Option<&str>, level: Option<&str>, limit: usize, request_id: Option<&str>, clear: bool) -> Result<Value, String> {
        let sid = self.ensure_session(tag).await?;
        let needs_enable = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .get(&sid)
            .is_some_and(|m| m.devtools.is_none());
        if needs_enable {
            if let Some(m) = self.inner.sessions.lock().unwrap().get_mut(&sid) {
                // Seed DevtoolsLog with already-captured always-on Fetch/XHR ring buffer!
                m.devtools = Some(DevtoolsLog {
                    since: chrono::Utc::now().timestamp_millis(),
                    console: VecDeque::new(),
                    network: m.xhr_meta.clone(),
                    network_order: m.xhr_order.clone(),
                });
            }
            for method in ["Runtime.enable", "Log.enable", "Network.enable"] {
                let _ = self.call(method, json!({}), Some(&sid)).await;
            }
        }
        if let Some(rid) = request_id {
            let body = self
                .call("Network.getResponseBody", json!({"requestId": rid}), Some(&sid))
                .await?;
            let text = body["body"].as_str().unwrap_or_default();
            let clipped: String = text.chars().take(65536).collect();
            return Ok(json!({
                "tab": tag,
                "requestId": rid,
                "base64Encoded": body["base64Encoded"] == true,
                "bodyLength": text.len(),
                "body": clipped,
            }));
        }
        let q = query.map(|s| s.to_lowercase());
        let mut sessions = self.inner.sessions.lock().unwrap();
        let meta = sessions.get_mut(&sid).ok_or("DevTools 未启用")?;
        let log = meta.devtools.as_mut().ok_or("DevTools 未启用")?;
        let keep = |e: &Value| -> bool {
            let text_ok = q.as_ref().is_none_or(|q| {
                e["text"].as_str().is_some_and(|s| s.to_lowercase().contains(q))
                    || e["url"].as_str().is_some_and(|s| s.to_lowercase().contains(q))
            });
            let level_ok = level.is_none_or(|lvl| {
                e["level"].as_str() == Some(lvl)
                    || (lvl == "error" && (e["failed"] == true || e["status"].as_i64().is_some_and(|s| s >= 400)))
            });
            text_ok && level_ok
        };
        let mut out = json!({"tab": tag, "recordingSince": log.since});
        if kind != "network" {
            let items: Vec<Value> = log.console.iter().filter(|e| keep(e)).cloned().collect();
            let total = items.len();
            let tail = items.into_iter().rev().take(limit).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>();
            out["console"] = json!({"total": total, "items": tail});
        }
        if kind != "console" {
            let all_net: Vec<&Value> = log
                .network_order
                .iter()
                .filter_map(|id| log.network.get(id))
                .collect();
            out["network"] = filter_and_rank_network_entries(&all_net, query, level, limit);
        }
        if clear {
            log.console.clear();
            log.network.clear();
            log.network_order.clear();
            meta.xhr_meta.clear();
            meta.xhr_order.clear();
        }
        Ok(out)
    }

    pub(crate) async fn export_cookies(&self) -> Result<Vec<Value>, String> {
        let res = self.call("Storage.getCookies", json!({}), None).await?;
        Ok(res["cookies"].as_array().cloned().unwrap_or_default())
    }

    pub(crate) async fn import_cookies(
        &self,
        cookies: &[Value],
        priority_host: Option<&str>,
    ) -> Result<usize, String> {
        if cookies.is_empty() {
            return Ok(0);
        }
        let existing = self.export_cookies().await.unwrap_or_default();
        let same: HashMap<String, String> = existing
            .iter()
            .map(|c| (cookie_key(c), cookie_fingerprint(c)))
            .collect();
        let mut prioritized: Vec<(u8, Value)> = cookies
            .iter()
            .filter(|c| same.get(&cookie_key(c)).map(String::as_str) != Some(cookie_fingerprint(c).as_str()))
            .filter_map(|c| {
                let param = cookie_param(c)?;
                let prio = priority_host
                    .map(|h| cookie_host_priority(c["domain"].as_str().unwrap_or_default(), h))
                    .unwrap_or(2);
                Some((prio, param))
            })
            .collect();
        if prioritized.is_empty() {
            return Ok(0);
        }
        if priority_host.is_some() {
            prioritized.sort_by_key(|(prio, _)| *prio);
        }
        let params: Vec<Value> = prioritized.into_iter().map(|(_, p)| p).collect();
        let mut imported = 0usize;
        let mut last_err: Option<String> = None;
        for chunk in params.chunks(COOKIE_IMPORT_CHUNK) {
            match self.set_cookies_resilient(chunk).await {
                Ok(n) => imported += n,
                Err(err) => {
                    if !self.is_alive() {
                        return Err(err);
                    }
                    last_err = Some(err);
                }
            }
        }
        if imported == 0 {
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        Ok(imported)
    }

    async fn set_cookies_resilient(&self, cookies: &[Value]) -> Result<usize, String> {
        if cookies.is_empty() {
            return Ok(0);
        }
        match self.call("Storage.setCookies", json!({"cookies": cookies}), None).await {
            Ok(_) => Ok(cookies.len()),
            Err(err) => {
                if !self.is_alive() || cookies.len() == 1 {
                    return Err(err);
                }
                // Bisect failed chunks so one invalid cookie never drops the remaining valid cookies.
                let mid = cookies.len() / 2;
                let left = Box::pin(self.set_cookies_resilient(&cookies[..mid])).await.unwrap_or(0);
                let right = Box::pin(self.set_cookies_resilient(&cookies[mid..])).await.unwrap_or(0);
                let total = left + right;
                if total > 0 {
                    Ok(total)
                } else {
                    Err(err)
                }
            }
        }
    }

    pub(crate) async fn export_storage(&self, tag: &str) -> Result<Vec<Vec<String>>, String> {
        let sid = self.ensure_session(tag).await?;
        let res = self
            .call(
                "Runtime.evaluate",
                json!({"expression": "JSON.stringify(Object.entries(localStorage))", "returnByValue": true}),
                Some(&sid),
            )
            .await?;
        let pairs: Vec<Vec<String>> =
            serde_json::from_str(res["result"]["value"].as_str().unwrap_or("[]")).unwrap_or_default();
        Ok(pairs.into_iter().filter(|p| p.len() == 2).collect())
    }

    /// Ensure smooth Page.startScreencast is running on `tag` for the sidebar preview.
    /// Supports up to `MAX_ACTIVE_SCREENCASTS` concurrent tabs (e.g. desktop Nova + Starlink
    /// watching different threads) without killing each other's stream or racing stop/start.
    pub(crate) async fn ensure_screencast(&self, tag: &str, thread_id: Option<String>) -> Result<Option<String>, String> {
        let target_id = self.resolve_target_id(tag)?;
        let sid = self.ensure_session(tag).await?;
        let _op = self.inner.screencast_op.lock().await;
        let (need_start, evict_sid, existing_frame) = {
            let mut sc = self.inner.screencasts.lock().unwrap();
            if let Some(state) = sc.get_mut(&sid) {
                state.last_heartbeat = Instant::now();
                state.tab_tag = tag.to_string();
                if thread_id.is_some() {
                    state.thread_id = thread_id.clone();
                }
                if state.started {
                    (false, None, state.latest_b64.clone())
                } else {
                    (true, None, state.latest_b64.clone())
                }
            } else {
                let evict = if sc.len() >= MAX_ACTIVE_SCREENCASTS {
                    sc.iter()
                        .min_by_key(|(_, s)| s.last_heartbeat)
                        .map(|(k, _)| k.clone())
                } else {
                    None
                };
                if let Some(ref old) = evict {
                    sc.remove(old);
                }
                (true, evict, None)
            }
        };
        if let Some(prev) = evict_sid {
            let _ = self
                .call_opts("Page.stopScreencast", json!({}), Some(&prev), None, false, Duration::from_secs(2))
                .await;
        }
        if need_start {
            // Ensure this target is the active tab within its window (essential for same-window
            // popups or fallback tabs; separate-window tabs never disturb other threads' windows).
            let _ = self
                .call_opts(
                    "Target.activateTarget",
                    json!({"targetId": target_id}),
                    None,
                    None,
                    false,
                    Duration::from_secs(3),
                )
                .await;
            let started = self
                .call_opts(
                    "Page.startScreencast",
                    json!({
                        "format": "jpeg",
                        "quality": 72,
                        "maxWidth": HEADLESS_WINDOW_WIDTH,
                        "maxHeight": HEADLESS_WINDOW_HEIGHT,
                        "everyNthFrame": 1
                    }),
                    Some(&sid),
                    None,
                    false,
                    Duration::from_secs(5),
                )
                .await
                .is_ok();
            let mut sc = self.inner.screencasts.lock().unwrap();
            if let Some(state) = sc.get_mut(&sid) {
                state.started = started;
                state.last_heartbeat = Instant::now();
                state.tab_tag = tag.to_string();
                if thread_id.is_some() {
                    state.thread_id = thread_id;
                }
            } else {
                sc.insert(
                    sid.clone(),
                    ScreencastState {
                        tab_tag: tag.to_string(),
                        thread_id,
                        started,
                        last_heartbeat: Instant::now(),
                        last_emit: Instant::now() - Duration::from_secs(1),
                        last_frame_hash: 0,
                        latest_b64: existing_frame.clone(),
                    },
                );
            }
        }
        if existing_frame.is_some() {
            return Ok(existing_frame);
        }
        // Return an immediate frame on first open without waiting for next repaint.
        let shot = self
            .call_opts(
                "Page.captureScreenshot",
                json!({"format": "jpeg", "quality": 72, "fromSurface": true}),
                Some(&sid),
                None,
                false,
                Duration::from_secs(8),
            )
            .await?;
        let b64 = shot["data"].as_str().map(str::to_string);
        if let Some(ref data) = b64 {
            if let Some(state) = self.inner.screencasts.lock().unwrap().get_mut(&sid) {
                state.latest_b64 = Some(data.clone());
            }
        }
        Ok(b64)
    }

    pub(crate) async fn stop_idle_screencast(&self) {
        let Ok(_op) = self.inner.screencast_op.try_lock() else { return };
        let expired: Vec<String> = {
            let mut sc = self.inner.screencasts.lock().unwrap();
            let stale: Vec<String> = sc
                .iter()
                // 侧栏 6s 一次 poll 续期；20s 给足够的容错，避免短暂卡顿就停帧后再重拍。
                .filter(|(_, s)| s.last_heartbeat.elapsed() > Duration::from_secs(20))
                .map(|(k, _)| k.clone())
                .collect();
            for sid in &stale {
                sc.remove(sid);
            }
            stale
        };
        for sid in expired {
            let _ = self
                .call_opts("Page.stopScreencast", json!({}), Some(&sid), None, false, Duration::from_secs(2))
                .await;
        }
    }

    /// 当前标签的视口尺寸（失败回退到窗口常量）。
    pub(crate) async fn viewport_size(&self, sid: &str) -> (f64, f64) {
        let fallback = (HEADLESS_WINDOW_WIDTH as f64, HEADLESS_WINDOW_HEIGHT as f64);
        let Ok(value) = self
            .call_opts(
                "Runtime.evaluate",
                json!({
                    "expression": "[window.innerWidth, window.innerHeight].join(',')",
                    "returnByValue": true,
                    "silent": true,
                }),
                Some(sid),
                None,
                true,
                Duration::from_millis(500),
            )
            .await
        else {
            return fallback;
        };
        let raw = value["result"]["value"].as_str().unwrap_or_default();
        let mut parts = raw.split(',');
        let width = parts.next().and_then(|v| v.parse::<f64>().ok());
        let height = parts.next().and_then(|v| v.parse::<f64>().ok());
        match (width, height) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
            _ => fallback,
        }
    }

    /// 当前焦点是否落在可输入控件上（含同源 iframe 的浅层探测）。
    /// 单次带短超时的 evaluate，失败就当不可输入——绝不阻断视图刷新。
    pub(crate) async fn editable(&self, sid: &str) -> bool {
        const EXPR: &str = r#"(() => {
            const probe = (doc) => {
                try {
                    const el = doc.activeElement;
                    if (!el) return false;
                    const tag = (el.tagName || '').toLowerCase();
                    if (tag === 'input' || tag === 'textarea' || tag === 'select') return true;
                    if (el.isContentEditable) return true;
                    if (tag === 'iframe') {
                        try { return probe(el.contentDocument); } catch { return false; }
                    }
                    return false;
                } catch { return false; }
            };
            return probe(document);
        })()"#;
        match self
            .call_opts(
                "Runtime.evaluate",
                json!({ "expression": EXPR, "returnByValue": true, "silent": true }),
                Some(sid),
                None,
                true,
                Duration::from_millis(500),
            )
            .await
        {
            Ok(value) => value["result"]["value"].as_bool().unwrap_or(false),
            Err(_) => false,
        }
    }

    /// 侧栏面板用：视口尺寸 + 焦点是否在输入框。一次性拿齐，避免把 ensure_session 暴露出去。
    pub(crate) async fn viewport_and_editable(&self, tag: &str) -> (f64, f64, bool) {
        let fallback = (HEADLESS_WINDOW_WIDTH as f64, HEADLESS_WINDOW_HEIGHT as f64);
        let Ok(sid) = self.ensure_session(tag).await else {
            return (fallback.0, fallback.1, false);
        };
        let (w, h) = self.viewport_size(&sid).await;
        (w, h, self.editable(&sid).await)
    }

    /// 手动接管：把用户在侧栏画布上的点击/拖拽/滚动/键送进页面。
    pub(crate) async fn manual_control(&self, tag: &str, action: &ManualBrowserAction) -> Result<Value, String> {
        // 导航类动作不需要视口坐标，先处理以免无谓的尺寸查询。
        match action {
            ManualBrowserAction::Goto { url } => {
                self.goto(tag, url).await?;
                return self.manual_state(tag, 140).await;
            }
            ManualBrowserAction::Back => {
                self.navigate_history(tag, -1).await?;
                return self.manual_state(tag, 140).await;
            }
            ManualBrowserAction::Forward => {
                self.navigate_history(tag, 1).await?;
                return self.manual_state(tag, 140).await;
            }
            ManualBrowserAction::Reload => {
                self.reload(tag).await?;
                return self.manual_state(tag, 140).await;
            }
            _ => {}
        }
        let sid = self.ensure_session(tag).await?;
        let (vw, vh) = self.viewport_size(&sid).await;
        // move 只在拖拽中高频出现：绝不能每次都回传整张图。
        let mut skip_state = false;
        match action {
            ManualBrowserAction::Click { x, y, button, click_count } => {
                let (x, y) = clamp_point(*x, *y, vw, vh)?;
                let button = button.as_deref().unwrap_or("left");
                let button = if matches!(button, "left" | "right" | "middle") { button } else { "left" };
                let clicks = click_count.unwrap_or(1).clamp(1, 2);
                *self.inner.active_tag.lock().unwrap() = Some(tag.to_string());
                self.click_point(&sid, x, y, button, clicks, true).await?;
            }
            ManualBrowserAction::Pointer { phase, x, y } => {
                let (x, y) = clamp_point(*x, *y, vw, vh)?;
                match phase.as_str() {
                    "down" => {
                        *self.inner.active_tag.lock().unwrap() = Some(tag.to_string());
                        self.call(
                            "Input.dispatchMouseEvent",
                            json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1}),
                            Some(&sid),
                        )
                        .await?;
                    }
                    "move" => {
                        skip_state = true;
                        self.call(
                            "Input.dispatchMouseEvent",
                            json!({"type": "mouseMoved", "x": x, "y": y, "button": "left", "buttons": 1}),
                            Some(&sid),
                        )
                        .await?;
                    }
                    "up" => {
                        self.call(
                            "Input.dispatchMouseEvent",
                            json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1}),
                            Some(&sid),
                        )
                        .await?;
                    }
                    other => return Err(format!("不支持的拖拽阶段：{other}")),
                }
            }
            ManualBrowserAction::Scroll { x, y, delta_x, delta_y } => {
                let (x, y) = clamp_point(*x, *y, vw, vh)?;
                let (dx, dy) = clamp_scroll(*delta_x, *delta_y)?;
                self.call(
                    "Input.dispatchMouseEvent",
                    json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy}),
                    Some(&sid),
                )
                .await?;
            }
            ManualBrowserAction::Type { text } => {
                let text = text.trim_end_matches('\n');
                if text.is_empty() {
                    return Err("请输入要发送的文字".into());
                }
                let text: String = text.chars().take(16000).collect();
                self.call("Input.insertText", json!({ "text": text }), Some(&sid)).await?;
            }
            ManualBrowserAction::Press { key } => {
                self.press_key(&sid, key, false, true).await?;
            }
            ManualBrowserAction::Goto { .. }
            | ManualBrowserAction::Back
            | ManualBrowserAction::Forward
            | ManualBrowserAction::Reload => unreachable!("导航类动作已在前面返回"),
        }
        if skip_state {
            return Ok(Value::Null);
        }
        self.manual_state(tag, 120).await
    }

    /// 手动操作后的轻量状态回传：只为了即时反馈，不重拍整张图。
    async fn manual_state(&self, tag: &str, settle_ms: u64) -> Result<Value, String> {
        if settle_ms > 0 {
            tokio::time::sleep(Duration::from_millis(settle_ms)).await;
        }
        let sid = self.ensure_session(tag).await?;
        let (vw, vh) = self.viewport_size(&sid).await;
        let editable = self.editable(&sid).await;
        let tab = self
            .list_tabs()
            .into_iter()
            .find(|t| t.tag == tag);
        Ok(json!({
            "tabTag": tag,
            "title": tab.as_ref().map(|t| t.title.clone()).unwrap_or_default(),
            "url": tab.as_ref().map(|t| t.url.clone()).unwrap_or_default(),
            "loading": tab.as_ref().map(|t| t.loading).unwrap_or(false),
            "editable": editable,
            "viewportWidth": vw,
            "viewportHeight": vh,
        }))
    }
}

fn collect_child_frames_with_map(
    node: &Value,
    cdp_sid: Option<String>,
    parent_chain: &[(String, Option<String>)],
    out: &mut Vec<(String, Option<String>, Vec<(String, Option<String>)>, String, String)>,
    frame_map: &mut HashMap<String, (Option<String>, Vec<(String, Option<String>)>)>,
) {
    if let Some(cur_id) = node["frame"]["id"].as_str() {
        frame_map.insert(cur_id.to_string(), (cdp_sid.clone(), parent_chain.to_vec()));
    }
    if let Some(children) = node["childFrames"].as_array() {
        for child in children {
            if let Some(fid) = child["frame"]["id"].as_str() {
                let mut chain = vec![(fid.to_string(), cdp_sid.clone())];
                chain.extend_from_slice(parent_chain);
                let url = child["frame"]["url"].as_str().unwrap_or_default().to_string();
                let title = child["frame"]["name"].as_str().unwrap_or_default().to_string();
                out.push((fid.to_string(), cdp_sid.clone(), chain.clone(), url, title));
                collect_child_frames_with_map(child, cdp_sid.clone(), &chain, out, frame_map);
            }
        }
    }
}

fn upsert_target(inner: &CdpInner, info: &Value) -> String {
    upsert_target_with_meta(inner, info).0
}

fn upsert_target_with_meta(inner: &CdpInner, info: &Value) -> (String, bool, Option<String>) {
    if info["type"].as_str() != Some("page") {
        return (String::new(), false, None);
    }
    let Some(target_id) = info["targetId"].as_str() else {
        return (String::new(), false, None);
    };
    let mut targets = inner.targets.lock().unwrap();
    if let Some(existing) = targets.get_mut(target_id) {
        if let Some(title) = info["title"].as_str() {
            existing.title = title.to_string();
        }
        if let Some(url) = info["url"].as_str() {
            existing.url = url.to_string();
        }
        return (existing.tag.clone(), false, None);
    }
    let opener_id = info["openerId"].as_str().map(str::to_string);
    let opener_tag = opener_id
        .as_deref()
        .and_then(|oid| targets.get(oid).map(|t| t.tag.clone()));
    let n = inner.next_tag.fetch_add(1, Ordering::Relaxed);
    let tag = format!("H{n}");
    targets.insert(
        target_id.to_string(),
        TargetEntry {
            target_id: target_id.to_string(),
            tag: tag.clone(),
            title: info["title"].as_str().unwrap_or_default().to_string(),
            url: info["url"].as_str().unwrap_or_default().to_string(),
            opener_id,
            created_at: Instant::now(),
        },
    );
    inner.tag_to_target.lock().unwrap().insert(tag.clone(), target_id.to_string());
    (tag, true, opener_tag)
}

fn remove_target(inner: &CdpInner, target_id: &str) -> Option<String> {
    let removed_tag = if let Some(removed) = inner.targets.lock().unwrap().remove(target_id) {
        inner.tag_to_target.lock().unwrap().remove(&removed.tag);
        Some(removed.tag)
    } else {
        None
    };
    if let Some(sid) = inner.target_sessions.lock().unwrap().remove(target_id) {
        inner.sessions.lock().unwrap().remove(&sid);
        inner.child_to_tab.lock().unwrap().retain(|_, root| root != &sid);
        inner.screencasts.lock().unwrap().remove(&sid);
    }
    removed_tag
}

fn hash_str_fast(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.len().hash(&mut h);
    let b = s.as_bytes();
    if b.len() <= 2048 {
        b.hash(&mut h);
    } else {
        b[..512].hash(&mut h);
        let mid = b.len() / 2;
        b[mid - 256..mid + 256].hash(&mut h);
        b[b.len() - 512..].hash(&mut h);
    }
    h.finish()
}

fn root_tab_sid(inner: &CdpInner, session_id: &str) -> Option<String> {
    if inner.sessions.lock().unwrap().contains_key(session_id) {
        return Some(session_id.to_string());
    }
    inner.child_to_tab.lock().unwrap().get(session_id).cloned()
}

fn format_clipboard_value(raw_text: &str) -> Value {
    const LIMIT: usize = 16384;
    let truncated = raw_text.chars().count() > LIMIT;
    let text: String = raw_text.chars().take(LIMIT).collect();
    json!({
        "text": text,
        "bytes": text.len(),
        "rows": text.lines().count(),
        "truncated": truncated,
        "note": "本批动作复制出的剪贴板文本；表格选区为制表符分隔(TSV)，按行列解析，比看图识别更准",
    })
}

fn sanitize_download_filename(raw: &str) -> Option<String> {
    let base = raw.trim().rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    let cleaned: String = base
        .chars()
        .filter(|&c| !c.is_control())
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            other => other,
        })
        .take(180)
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']).to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn finalize_headless_download_path(download_dir: &Path, guid: &str, suggested: &str) -> Option<PathBuf> {
    let safe_name = sanitize_download_filename(suggested)?;
    let src = download_dir.join(guid);
    if !src.is_file() {
        return None;
    }
    let mut dst = download_dir.join(&safe_name);
    if dst.exists() && dst != src {
        let p = Path::new(&safe_name);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
        let short_id: String = guid.chars().take(8).collect();
        let alt = match p.extension().and_then(|e| e.to_str()) {
            Some(ext) if !ext.is_empty() => format!("{stem}-{short_id}.{ext}"),
            _ => format!("{stem}-{short_id}"),
        };
        dst = download_dir.join(alt);
    }
    std::fs::rename(&src, &dst).ok()?;
    Some(dst)
}

fn handle_event(inner: &CdpInner, session_id: Option<&str>, method: &str, params: &Value) {
    match method {
        "Target.targetCreated" | "Target.targetInfoChanged" => {
            let (tag, is_new, opener_tag) = upsert_target_with_meta(inner, &params["targetInfo"]);
            if is_new && !tag.is_empty() {
                if let (Some(app), Some(opener)) = (&inner.app, opener_tag) {
                    inherit_opener_owner(app, &opener, &tag);
                }
            }
        }
        "Target.targetDestroyed" => {
            if let Some(tid) = params["targetId"].as_str() {
                let removed_tag = remove_target(inner, tid);
                if let (Some(app), Some(tag)) = (&inner.app, removed_tag) {
                    release_tab(app, &tag);
                }
                inner.target_notify.notify_waiters();
            }
        }
        "Target.attachedToTarget" => {
            if let Some(sid) = session_id {
                if params["targetInfo"]["type"] == "iframe" {
                    if let (Some(tid), Some(csid)) = (params["targetInfo"]["targetId"].as_str(), params["sessionId"].as_str()) {
                        // Resolve either top tab session or already-mapped nested OOPIF session to root tab_sid!
                        if let Some(root_sid) = root_tab_sid(inner, sid) {
                            if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                                m.child_sessions.insert(tid.to_string(), csid.to_string());
                                m.frames_dirty = true;
                            }
                            inner.frame_notify.notify_waiters();
                            inner.child_to_tab.lock().unwrap().insert(csid.to_string(), root_sid);
                            // Enable full Page/FileChooser/Runtime/Network/OnNewDocument & recursive autoAttach on child OOPIFs (C-06)!
                            if let Some(ov) = inner.ua_override.lock().unwrap().clone() {
                                let cmd = json!({
                                    "id": inner.next_id.fetch_add(1, Ordering::Relaxed),
                                    "method": "Emulation.setUserAgentOverride",
                                    "params": ov,
                                    "sessionId": csid,
                                });
                                let _ = inner.tx.send(cmd.to_string());
                            }
                            for (m_name, m_params) in [
                                ("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true})),
                                ("Page.enable", json!({})),
                                ("Page.setInterceptFileChooserDialog", json!({"enabled": true})),
                                ("Runtime.enable", json!({})),
                                ("Network.enable", json!({"maxTotalBufferSize": 1024 * 1024, "maxResourceBufferSize": 256 * 1024})),
                                ("Page.addScriptToEvaluateOnNewDocument", json!({"source": stamped_page_runtime(), "worldName": "nova"})),
                            ] {
                                let cmd = json!({
                                    "id": inner.next_id.fetch_add(1, Ordering::Relaxed),
                                    "method": m_name,
                                    "params": m_params,
                                    "sessionId": csid,
                                });
                                let _ = inner.tx.send(cmd.to_string());
                            }
                        }
                    }
                }
            }
        }
        "Target.detachedFromTarget" => {
            if let Some(csid) = params["sessionId"].as_str() {
                let root_opt = inner.child_to_tab.lock().unwrap().remove(csid);
                if let Some(root_sid) = root_opt.or_else(|| session_id.map(str::to_string)) {
                    let mut cleared_net = false;
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        m.child_sessions.retain(|_, v| v != csid);
                        m.all_frames.retain(|_, f| f.session_id.as_deref() != Some(csid));
                        cleared_net = clear_in_flight_for_frame(m, None, Some(csid));
                        m.frames_dirty = true;
                    }
                    if cleared_net {
                        inner.net_notify.notify_waiters();
                    }
                }
            }
        }
        "Page.frameAttached" => {
            if let Some(sid) = session_id {
                if let Some(root_sid) = root_tab_sid(inner, sid) {
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        m.frames_dirty = true;
                    }
                    inner.frame_notify.notify_waiters();
                }
            }
        }
        "Page.frameDetached" => {
            if let Some(sid) = session_id {
                if let Some(root_sid) = root_tab_sid(inner, sid) {
                    let mut cleared_net = false;
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        if let Some(fid) = params["frameId"].as_str() {
                            m.all_frames.remove(fid);
                            cleared_net = clear_in_flight_for_frame(m, Some(fid), None);
                        }
                        m.frames_dirty = true;
                    }
                    if cleared_net {
                        inner.net_notify.notify_waiters();
                    }
                }
            }
        }
        "Runtime.executionContextCreated" => {
            if let Some(sid) = session_id {
                if let Some(ctx_obj) = params.get("context") {
                    if ctx_obj["name"].as_str() == Some("nova") {
                        if let (Some(ctx_id), Some(fid)) = (
                            ctx_obj["id"].as_i64(),
                            ctx_obj["auxData"]["frameId"].as_str(),
                        ) {
                            if let Some(root_sid) = root_tab_sid(inner, sid) {
                                if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                                    m.contexts.insert((sid.to_string(), fid.to_string()), ctx_id);
                                }
                            }
                        }
                    }
                }
            }
        }
        "Runtime.executionContextDestroyed" => {
            if let (Some(sid), Some(ctx_id)) = (session_id, params["executionContextId"].as_i64()) {
                if let Some(root_sid) = root_tab_sid(inner, sid) {
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        m.contexts.retain(|_, v| *v != ctx_id);
                        m.world_ready.remove(&ctx_id);
                    }
                }
            }
        }
        "Runtime.executionContextsCleared" => {
            if let Some(sid) = session_id {
                if let Some(root_sid) = root_tab_sid(inner, sid) {
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        if root_sid == sid {
                            m.contexts.clear();
                            m.world_ready.clear();
                        } else {
                            m.contexts.retain(|(cs, _), ctx| {
                                if cs == sid {
                                    m.world_ready.remove(ctx);
                                    false
                                } else {
                                    true
                                }
                            });
                        }
                    }
                }
            }
        }
        "Page.fileChooserOpened" => {
            if let Some(sid) = session_id {
                if let Some(root_sid) = root_tab_sid(inner, sid) {
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        m.file_chooser = Some(json!({
                            "mode": params["mode"].as_str().unwrap_or("selectSingle"),
                            "backendNodeId": params["backendNodeId"],
                            "frameId": params["frameId"],
                            "sessionId": sid,
                            "openedAt": chrono::Utc::now().timestamp_millis(),
                        }));
                    }
                    inner.fc_notify.notify_waiters();
                }
            }
        }
        "Page.frameStartedLoading" => {
            if let Some(sid) = session_id {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    if params["frameId"].as_str() == Some(m.main_frame_id.as_str()) {
                        m.loading = true;
                        m.nav_seq = m.nav_seq.wrapping_add(1);
                        m.last_nav = Some(Instant::now());
                        m.file_chooser = None;
                        m.in_flight_xhr.clear();
                    }
                }
            }
        }
        "Page.frameNavigated" => {
            if let Some(sid) = session_id {
                let mut clear_children_for: Option<String> = None;
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    let fid = params["frame"]["id"].as_str().unwrap_or_default();
                    let is_top_frame = params["frame"].get("parentId").is_none_or(Value::is_null);
                    if is_top_frame || fid == m.main_frame_id {
                        if !fid.is_empty() && is_top_frame {
                            m.main_frame_id = fid.to_string();
                        }
                        m.nav_seq = m.nav_seq.wrapping_add(1);
                        m.contexts.clear();
                        m.world_ready.clear();
                        m.child_sessions.clear();
                        m.all_frames.clear();
                        m.frames_dirty = true;
                        m.file_chooser = None;
                        m.in_flight_xhr.clear();
                        clear_children_for = Some(sid.to_string());
                    } else {
                        m.frames_dirty = true;
                        let _ = clear_in_flight_for_frame(m, (!fid.is_empty()).then_some(fid), None);
                        m.contexts.retain(|(_, f), ctx| {
                            if f == fid {
                                m.world_ready.remove(ctx);
                                false
                            } else {
                                true
                            }
                        });
                    }
                }
                if let Some(root_sid) = clear_children_for {
                    inner.child_to_tab.lock().unwrap().retain(|_, r| r != &root_sid);
                    inner.net_notify.notify_waiters();
                } else {
                    inner.frame_notify.notify_waiters();
                }
            }
        }
        "Page.javascriptDialogOpening" => {
            if let Some(sid) = session_id {
                if let Some(root_sid) = root_tab_sid(inner, sid) {
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        m.dialog_seq += 1;
                        m.dialog = Some(json!({
                            "seq": m.dialog_seq,
                            "type": params["type"].as_str().unwrap_or("alert"),
                            "message": clip(params["message"].as_str().unwrap_or_default(), 1000),
                            "defaultPrompt": params["defaultPrompt"].as_str().unwrap_or_default(),
                            "url": clip(params["url"].as_str().unwrap_or_default(), 512),
                        }));
                        m.loading = false;
                    }
                }
                inner.dialog_notify.notify_waiters();
                inner.net_notify.notify_waiters();
                inner.load_notify.notify_waiters();
            }
        }
        "Page.javascriptDialogClosed" => {
            if let Some(sid) = session_id {
                if let Some(root_sid) = root_tab_sid(inner, sid) {
                    if let Some(m) = inner.sessions.lock().unwrap().get_mut(&root_sid) {
                        m.dialog = None;
                    }
                }
            }
        }
        "Browser.downloadWillBegin" => {
            let guid = params["guid"].as_str().unwrap_or_default().to_string();
            if !guid.is_empty() {
                let suggested = params["suggestedFilename"].as_str().unwrap_or_default();
                let path = inner.download_dir.join(&guid).to_string_lossy().to_string();
                let now_ms = chrono::Utc::now().timestamp_millis();
                let mut dl = inner.downloads.lock().unwrap();
                dl.push_back(json!({
                    "id": guid,
                    "url": clip(params["url"].as_str().unwrap_or_default(), 4096),
                    "suggestedFilename": suggested,
                    "path": path,
                    "state": "in_progress",
                    "bytesReceived": 0,
                    "totalBytes": 0,
                    "startedAtMs": now_ms,
                }));
                while dl.len() > 100 {
                    dl.pop_front();
                }
            }
        }
        "Browser.downloadProgress" => {
            let guid = params["guid"].as_str().unwrap_or_default();
            if !guid.is_empty() {
                let mut dl = inner.downloads.lock().unwrap();
                if let Some(item) = dl.iter_mut().rev().find(|d| d["id"].as_str() == Some(guid)) {
                    let state = params["state"].as_str().unwrap_or("in_progress");
                    item["state"] = json!(if state == "completed" { "complete" } else { state });
                    if let Some(r) = params["receivedBytes"].as_f64() {
                        item["bytesReceived"] = json!(r.round() as u64);
                    }
                    if let Some(t) = params["totalBytes"].as_f64() {
                        item["totalBytes"] = json!(t.round() as u64);
                    }
                    if state == "completed" {
                        let suggested = item["suggestedFilename"].as_str().unwrap_or_default().to_string();
                        if let Some(renamed) = finalize_headless_download_path(&inner.download_dir, guid, &suggested) {
                            item["path"] = json!(renamed.to_string_lossy().to_string());
                        }
                        item["exists"] = json!(true);
                    }
                }
            }
        }
        "Page.domContentEventFired" | "Page.loadEventFired" | "Page.frameStoppedLoading" => {
            if let Some(sid) = session_id {
                if let Some(m) = inner.sessions.lock().unwrap().get_mut(sid) {
                    if method != "Page.frameStoppedLoading" || params["frameId"].as_str() == Some(m.main_frame_id.as_str()) {
                        m.loading = false;
                    }
                }
                inner.load_notify.notify_waiters();
            }
        }
        "Page.screencastFrame" => {
            let Some(sid) = session_id else { return };
            let ack_id = params["sessionId"].as_i64().unwrap_or(0);
            // Always ACK immediately so Chrome keeps streaming smoothly.
            let ack_rpc = json!({
                "id": inner.next_id.fetch_add(1, Ordering::Relaxed),
                "method": "Page.screencastFrameAck",
                "params": { "sessionId": ack_id },
                "sessionId": sid
            });
            let _ = inner.tx.send(ack_rpc.to_string());
            let Some(data) = params["data"].as_str() else { return };
            let frame_hash = hash_str_fast(data);
            let emit_info = {
                let mut sc = inner.screencasts.lock().unwrap();
                let Some(state) = sc.get_mut(sid) else { return };
                state.latest_b64 = Some(data.to_string());
                // Cap at ~9 FPS (110ms) AND skip duplicate frames via content hash!
                if frame_hash != state.last_frame_hash && state.last_emit.elapsed() >= Duration::from_millis(110) {
                    state.last_emit = Instant::now();
                    state.last_frame_hash = frame_hash;
                    Some((state.tab_tag.clone(), state.thread_id.clone()))
                } else {
                    None
                }
            };
            if let (Some(app), Some((tab_tag, thread_id))) = (&inner.app, emit_info) {
                let app = app.clone();
                let image = format!("data:image/jpeg;base64,{data}");
                // Offload Tauri IPC emit so the CDP reader task never blocks on UI delivery
                tauri::async_runtime::spawn(async move {
                    let _ = app.emit(
                        EV_FRAME,
                        json!({
                            "threadId": thread_id,
                            "tabTag": tab_tag,
                            "image": image,
                        }),
                    );
                });
            }
        }
        "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" | "Log.entryAdded"
        | "Network.requestWillBeSent" | "Network.responseReceived"
        | "Network.loadingFinished" | "Network.loadingFailed" => {
            let Some(sid) = session_id else { return };
            let Some(root_sid) = root_tab_sid(inner, sid) else { return };
            let mut sessions = inner.sessions.lock().unwrap();
            let Some(meta) = sessions.get_mut(&root_sid) else { return };
            let mut net_changed = matches!(method, "Network.loadingFinished" | "Network.loadingFailed");
            if method.starts_with("Network.") {
                net_changed |= record_xhr_light(meta, method, params, Some(sid));
            }
            if let Some(log) = meta.devtools.as_mut() {
                record_devtools(log, method, params);
            }
            drop(sessions);
            if net_changed {
                inner.net_notify.notify_waiters();
            }
        }
        _ => {}
    }
}

fn record_xhr_light(meta: &mut SessionMeta, method: &str, params: &Value, session_id: Option<&str>) -> bool {
    let Some(rid) = params["requestId"].as_str() else { return false };
    match method {
        "Network.requestWillBeSent" => {
            let ty = params["type"].as_str().unwrap_or_default();
            if matches!(ty, "Fetch" | "XHR" | "Document") {
                if matches!(ty, "Fetch" | "XHR") {
                    meta.in_flight_xhr.insert(
                        rid.to_string(),
                        InFlightXhr {
                            started_at: Instant::now(),
                            frame_id: params["frameId"].as_str().map(str::to_string),
                            session_id: session_id.map(str::to_string),
                        },
                    );
                }
                if !meta.xhr_meta.contains_key(rid) {
                    meta.xhr_order.push_back(rid.to_string());
                    while meta.xhr_order.len() > XHR_META_LIMIT {
                        if let Some(old) = meta.xhr_order.pop_front() {
                            meta.xhr_meta.remove(&old);
                        }
                    }
                }
                let started_ms = params["wallTime"]
                    .as_f64()
                    .map(|w| (w * 1000.0).round() as i64)
                    .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
                meta.xhr_meta.insert(
                    rid.to_string(),
                    json!({
                        "requestId": rid,
                        "method": params["request"]["method"],
                        "url": clip(params["request"]["url"].as_str().unwrap_or_default(), 2048),
                        "type": ty,
                        "startedAt": started_ms,
                    }),
                );
            }
            false
        }
        "Network.responseReceived" => {
            let mime = params["response"]["mimeType"].as_str().unwrap_or_default();
            let sse_evicted = mime.to_ascii_lowercase().contains("text/event-stream")
                && meta.in_flight_xhr.remove(rid).is_some();
            if let Some(req) = meta.xhr_meta.get_mut(rid) {
                req["status"] = params["response"]["status"].clone();
                req["statusText"] = params["response"]["statusText"].clone();
                req["mimeType"] = params["response"]["mimeType"].clone();
            }
            sse_evicted
        }
        "Network.loadingFinished" => {
            meta.in_flight_xhr.remove(rid);
            if let Some(req) = meta.xhr_meta.get_mut(rid) {
                req["finished"] = json!(true);
                req["encodedBytes"] = params["encodedDataLength"].clone();
            }
            true
        }
        "Network.loadingFailed" => {
            meta.in_flight_xhr.remove(rid);
            if let Some(req) = meta.xhr_meta.get_mut(rid) {
                req["failed"] = json!(true);
                req["errorText"] = params["errorText"].clone();
            }
            true
        }
        _ => false,
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

fn record_devtools(log: &mut DevtoolsLog, method: &str, params: &Value) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let push_console = |log: &mut DevtoolsLog, entry: Value| {
        log.console.push_back(entry);
        while log.console.len() > DEVTOOLS_LIMIT {
            log.console.pop_front();
        }
    };
    match method {
        "Runtime.consoleAPICalled" => {
            let text = params["args"]
                .as_array()
                .map(|args| {
                    args.iter()
                        .map(|a| {
                            a["value"]
                                .as_str()
                                .map(str::to_string)
                                .or_else(|| a["description"].as_str().map(str::to_string))
                                .unwrap_or_else(|| a["value"].to_string())
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            push_console(log, json!({"source": "console", "level": params["type"], "text": clip(&text, 2000), "time": params["timestamp"], "recordedAtMs": now_ms}));
        }
        "Runtime.exceptionThrown" => {
            let d = &params["exceptionDetails"];
            let desc = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("Exception");
            push_console(log, json!({"source": "exception", "level": "error", "text": clip(desc, 2000), "url": clip(d["url"].as_str().unwrap_or_default(), 2048), "recordedAtMs": now_ms}));
        }
        "Log.entryAdded" => {
            let e = &params["entry"];
            push_console(log, json!({"source": e["source"], "level": e["level"], "text": clip(e["text"].as_str().unwrap_or_default(), 2000), "url": clip(e["url"].as_str().unwrap_or_default(), 2048), "recordedAtMs": now_ms}));
        }
        "Network.requestWillBeSent" => {
            let Some(rid) = params["requestId"].as_str() else { return };
            if !log.network.contains_key(rid) {
                log.network_order.push_back(rid.to_string());
                while log.network_order.len() > DEVTOOLS_LIMIT {
                    if let Some(old) = log.network_order.pop_front() {
                        log.network.remove(&old);
                    }
                }
            }
            log.network.insert(
                rid.to_string(),
                json!({
                    "requestId": rid,
                    "method": params["request"]["method"],
                    "url": clip(params["request"]["url"].as_str().unwrap_or_default(), 2048),
                    "type": params["type"],
                    "startedAt": (params["wallTime"].as_f64().unwrap_or(0.0) * 1000.0).round() as i64,
                }),
            );
        }
        "Network.responseReceived" => {
            if let Some(req) = params["requestId"].as_str().and_then(|id| log.network.get_mut(id)) {
                req["status"] = params["response"]["status"].clone();
                req["statusText"] = params["response"]["statusText"].clone();
                req["mimeType"] = params["response"]["mimeType"].clone();
            }
        }
        "Network.loadingFinished" => {
            if let Some(req) = params["requestId"].as_str().and_then(|id| log.network.get_mut(id)) {
                req["finished"] = json!(true);
                req["encodedBytes"] = params["encodedDataLength"].clone();
            }
        }
        "Network.loadingFailed" => {
            if let Some(req) = params["requestId"].as_str().and_then(|id| log.network.get_mut(id)) {
                req["failed"] = json!(true);
                req["errorText"] = params["errorText"].clone();
            }
        }
        _ => {}
    }
}

// ==================== Headless Process Manager ====================

pub(crate) struct HeadlessManager {
    child: Mutex<Option<Child>>,
    #[cfg(windows)]
    job: Mutex<Option<HeadlessJob>>,
    client: Mutex<Option<CdpClient>>,
    epoch: AtomicU64,
    start: tokio::sync::Mutex<()>,
    cookie_sync: tokio::sync::Mutex<()>,
    profile: PathBuf,
    failure: Mutex<Option<(String, Instant)>>,
    cookies_from_disk: Mutex<bool>,
    last_cookie_sync: Mutex<Option<Instant>>,
    last_cookie_sync_attempt: Mutex<Option<Instant>>,
    synced_storage_origins: Mutex<HashMap<String, Instant>>,
    notice: Mutex<Option<String>>,
    threads: Mutex<HashMap<String, Vec<String>>>,
    headed_threads: Mutex<HashSet<String>>,
    tabs: Mutex<Vec<(String, String)>>,
    /// Per-thread active headless tab tag so background/foreground sessions never clobber
    /// each other's active tab selection via the single process-global `CdpInner.active_tag`.
    active_by_thread: Mutex<HashMap<String, String>>,
    last_used: Mutex<Instant>,
}

pub(crate) fn init_headless(app: &AppHandle) {
    let profile = app.state::<crate::AppState>().config_dir.join("headless-browser");
    app.manage(HeadlessManager {
        child: Mutex::new(None),
        #[cfg(windows)]
        job: Mutex::new(None),
        client: Mutex::new(None),
        epoch: AtomicU64::new(0),
        start: tokio::sync::Mutex::new(()),
        cookie_sync: tokio::sync::Mutex::new(()),
        profile,
        failure: Mutex::new(None),
        cookies_from_disk: Mutex::new(false),
        last_cookie_sync: Mutex::new(None),
        last_cookie_sync_attempt: Mutex::new(None),
        synced_storage_origins: Mutex::new(HashMap::new()),
        notice: Mutex::new(None),
        threads: Mutex::new(HashMap::new()),
        headed_threads: Mutex::new(HashSet::new()),
        tabs: Mutex::new(Vec::new()),
        active_by_thread: Mutex::new(HashMap::new()),
        last_used: Mutex::new(Instant::now()),
    });
    let reclaimer = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Some(client) = current_client(&reclaimer) {
                client.stop_idle_screencast().await;
            }
            if let Some(mgr) = reclaimer.try_state::<HeadlessManager>() {
                let idle = mgr.last_used.lock().unwrap().elapsed();
                if idle >= IDLE_RECLAIM && mgr.client.lock().unwrap().is_some() {
                    stop_headless(&reclaimer);
                }
            }
        }
    });
}

pub(crate) fn headless_epoch(app: &AppHandle) -> u64 {
    app.try_state::<HeadlessManager>()
        .map(|m| m.epoch.load(Ordering::Acquire))
        .unwrap_or(0)
}

/// Optional background pre-warm of Headless Chrome so first browser call has ~0 cold start.
#[allow(dead_code)]
pub(crate) fn prewarm_headless(app: &AppHandle) {
    if current_client(app).is_some() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = ensure_headless(&app).await;
    });
}

pub(crate) fn current_client(app: &AppHandle) -> Option<CdpClient> {
    let mgr = app.try_state::<HeadlessManager>()?;
    let guard = mgr.client.lock().unwrap();
    guard.as_ref().filter(|c| c.is_alive()).cloned()
}

pub(crate) fn touch(app: &AppHandle) {
    if let Some(mgr) = app.try_state::<HeadlessManager>() {
        *mgr.last_used.lock().unwrap() = Instant::now();
    }
}

fn terminate_headless_process(mgr: &HeadlessManager) {
    if let Some(old_client) = mgr.client.lock().unwrap().take() {
        old_client.invalidate();
    }
    #[cfg(windows)]
    if let Some(mut job) = mgr.job.lock().unwrap().take() {
        job.terminate();
    }
    if let Some(mut child) = mgr.child.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub(crate) fn stop_headless(app: &AppHandle) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    terminate_headless_process(&mgr);
    mgr.epoch.fetch_add(1, Ordering::Release);
    mgr.tabs.lock().unwrap().clear();
    mgr.active_by_thread.lock().unwrap().clear();
    *mgr.failure.lock().unwrap() = None;
    *mgr.last_cookie_sync.lock().unwrap() = None;
    *mgr.last_cookie_sync_attempt.lock().unwrap() = None;
    mgr.synced_storage_origins.lock().unwrap().clear();
    *mgr.notice.lock().unwrap() = None;
}

pub(crate) fn is_headless_in_use(app: &AppHandle) -> bool {
    let Some(mgr) = app.try_state::<HeadlessManager>() else {
        return false;
    };
    mgr.start.try_lock().is_err() || !mgr.threads.lock().unwrap().is_empty()
}

/// 在与无头浏览器启动互斥的前提下确认无活跃会话，停掉闲置进程后对 profile 目录执行维护任务。
pub(crate) async fn with_idle_headless_profile_lock<F, R>(app: &AppHandle, f: F) -> Result<R, ()>
where
    F: FnOnce(&Path) -> R + Send + 'static,
    R: Send + 'static,
{
    let Some(mgr) = app.try_state::<HeadlessManager>() else {
        return Err(());
    };
    let _start_guard = mgr.start.lock().await;
    if !mgr.threads.lock().unwrap().is_empty() {
        return Err(());
    }
    stop_headless(app);
    let profile = mgr.profile.clone();
    tauri::async_runtime::spawn_blocking(move || f(&profile))
        .await
        .map_err(|_| ())
}

pub(crate) fn bind_thread(app: &AppHandle, thread_id: &str, owner: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    let mut threads = mgr.threads.lock().unwrap();
    let roots = threads.entry(thread_id.to_string()).or_default();
    if !roots.iter().any(|r| r == owner) {
        roots.push(owner.to_string());
    }
}

fn owned_by(roots: &[String], owner: &str) -> bool {
    let sep = std::path::MAIN_SEPARATOR;
    roots.iter().any(|root| owner == root || owner.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with(sep)))
}

fn thread_of(mgr: &HeadlessManager, owner: &str) -> Option<String> {
    mgr.threads
        .lock()
        .unwrap()
        .iter()
        .find(|(_, roots)| owned_by(roots, owner))
        .map(|(id, _)| id.clone())
}

pub(crate) fn thread_id_for_owner(app: &AppHandle, owner: &str) -> Option<String> {
    let mgr = app.try_state::<HeadlessManager>()?;
    thread_of(&mgr, owner)
}

pub(crate) fn thread_roots(app: &AppHandle, thread_id: &str) -> Vec<String> {
    let Some(mgr) = app.try_state::<HeadlessManager>() else {
        return Vec::new();
    };
    let roots = mgr
        .threads
        .lock()
        .unwrap()
        .get(thread_id)
        .cloned()
        .unwrap_or_default();
    roots
}

pub(crate) fn require_headed(app: &AppHandle, thread_id: &str) {
    app.state::<HeadlessManager>().headed_threads.lock().unwrap().insert(thread_id.to_owned());
}

pub(crate) fn clear_headed(app: &AppHandle, thread_id: &str) {
    if let Some(mgr) = app.try_state::<HeadlessManager>() {
        mgr.headed_threads.lock().unwrap().remove(thread_id);
    }
}

pub(crate) fn requires_headed(app: &AppHandle, owner: &str) -> bool {
    let mgr = app.state::<HeadlessManager>();
    let headed = mgr.headed_threads.lock().unwrap();
    let threads = mgr.threads.lock().unwrap();
    headed_owner(&headed, &threads, owner)
}

fn headed_owner(headed: &HashSet<String>, threads: &HashMap<String, Vec<String>>, owner: &str) -> bool {
    headed.iter().any(|id| threads.get(id).is_some_and(|roots| owned_by(roots, owner)))
}

#[cfg(test)]
#[test]
fn headed_owner_is_scoped_to_cli_session_and_its_children() {
    let headed = HashSet::from(["cli".into()]);
    let threads = HashMap::from([("cli".into(), vec!["session".into()]), ("chat".into(), vec!["session2".into()])]);
    assert!(headed_owner(&headed, &threads, "session"));
    assert!(headed_owner(&headed, &threads, &format!("session{}child", std::path::MAIN_SEPARATOR)));
    assert!(!headed_owner(&headed, &threads, "session2"));
}

/// Resolves the ownership scope (all root prefixes belonging to the same thread) for `owner`.
/// Unifies parent sessions, their subagents, and manual `"ui:{thread_id}"` tabs within one
/// thread while keeping distinct threads strictly isolated.
fn owner_scope_roots(threads: &HashMap<String, Vec<String>>, owner: &str) -> (Option<String>, Vec<String>) {
    if let Some((tid, roots)) = threads.iter().find(|(_, roots)| owned_by(roots, owner)) {
        return (Some(tid.clone()), roots.clone());
    }
    (None, vec![owner.to_string()])
}

/// Pure ownership classification for headless tabs against a session's `my_roots`:
/// - `Ok(true)`  -> `tag` is owned by this session (same thread/roots)
/// - `Ok(false)` -> `tag` is currently unowned
/// - `Err(other)` -> `tag` is owned by a different session (`other`)
fn check_tab_owner_for_roots(
    my_roots: &[String],
    tabs: &[(String, String)],
    tag: &str,
) -> Result<bool, String> {
    let Some((_, existing_owner)) = tabs.iter().find(|(t, _)| t == tag) else {
        return Ok(false);
    };
    if owned_by(my_roots, existing_owner) {
        Ok(true)
    } else {
        Err(existing_owner.clone())
    }
}

/// Pure access check combining `check_tab_owner_for_roots` with live-tab status.
fn verify_tab_access_in(
    my_roots: &[String],
    tabs: &[(String, String)],
    tag: &str,
    is_live: bool,
) -> Result<(), String> {
    match check_tab_owner_for_roots(my_roots, tabs, tag) {
        Ok(true) => Ok(()),
        Err(_) => Err(format!(
            "标签 {tag} 属于其他会话，当前会话无权操作；请调用 browser_tabs(action=\"list\") 查看本会话标签，或 browser_tabs(action=\"open\", url=...) 新建标签页"
        )),
        Ok(false) => {
            if is_live {
                Err(format!(
                    "标签 {tag} 不属于当前会话；请调用 browser_tabs(action=\"open\", url=...) 打开新标签页，或 browser_tabs(action=\"list\") 查看本会话标签"
                ))
            } else {
                Ok(())
            }
        }
    }
}

/// Filters a headless Chrome process's full tab list to ONLY tabs owned by `owner`'s session,
/// and computes per-session `active` from `preferred_active` (session-scoped) instead of the
/// process-global `CdpInner.active_tag`.
fn filter_tabs_for_owner_in(
    my_roots: &[String],
    owned_tabs: &[(String, String)],
    all_tabs: Vec<TabInfo>,
    preferred_active: Option<&str>,
) -> Vec<TabInfo> {
    let my_tags: HashSet<&str> = owned_tabs
        .iter()
        .filter(|(_, tab_owner)| owned_by(my_roots, tab_owner))
        .map(|(tag, _)| tag.as_str())
        .collect();
    let mut out: Vec<TabInfo> = all_tabs
        .into_iter()
        .filter(|t| my_tags.contains(t.tag.as_str()))
        .collect();
    let has_preferred = preferred_active.is_some_and(|pref| out.iter().any(|t| t.tag == pref));
    if has_preferred {
        for t in &mut out {
            t.active = Some(t.tag.as_str()) == preferred_active;
        }
    } else if !out.iter().any(|t| t.active) {
        if let Some(last) = out.last_mut() {
            last.active = true;
        }
    }
    out
}

#[cfg(test)]
#[test]
fn headless_session_tab_isolation_blocks_cross_session_hijack_and_unifies_manual_tabs() {
    let sep = std::path::MAIN_SEPARATOR;
    let arch_a = format!("data{sep}tool-results{sep}sess-a");
    let sub_a = format!("{arch_a}{sep}agents{sep}child-1");
    let arch_b = format!("data{sep}tool-results{sep}sess-b");
    let ui_b = "ui:thread-b".to_string();

    let threads = HashMap::from([
        ("thread-a".into(), vec![arch_a.clone()]),
        // User opened manual tab in B before Lyra ran, then Lyra started on thread-b:
        ("thread-b".into(), vec![ui_b.clone(), arch_b.clone()]),
    ]);
    // H1 = unowned Chrome bootstrap about:blank
    // H2 = B's manually opened tab (overwrote process-global active_tag -> active: true!)
    // H3 = A's tab (active: false because B touched global active_tag)
    let owned_tabs = vec![
        ("H2".into(), ui_b.clone()),
        ("H3".into(), arch_a.clone()),
    ];
    let mk = |tag: &str, active: bool, url: &str| TabInfo {
        tag: tag.into(),
        title: tag.into(),
        url: url.into(),
        active,
        incognito: false,
        loading: false,
        controllable: true,
        opener_tag: None,
    };
    let all_tabs = vec![
        mk("H1", false, "about:blank"),
        mk("H2", true, "https://site-b.example/"),
        mk("H3", false, "https://site-a.example/"),
    ];

    // 1. Session A sees ONLY H3 (active: true even though global active_tag is H2!), never H1 or H2.
    let (_, roots_a) = owner_scope_roots(&threads, &arch_a);
    let a_tabs = filter_tabs_for_owner_in(&roots_a, &owned_tabs, all_tabs.clone(), None);
    assert_eq!(a_tabs.len(), 1);
    assert_eq!(a_tabs[0].tag, "H3");
    assert!(a_tabs[0].active);

    // 2. Session A's subagent shares Thread A's scope and still cannot access B's H2 or unowned H1.
    let (_, roots_sub_a) = owner_scope_roots(&threads, &sub_a);
    assert!(verify_tab_access_in(&roots_sub_a, &owned_tabs, "H3", true).is_ok());
    assert!(verify_tab_access_in(&roots_sub_a, &owned_tabs, "H2", true).unwrap_err().contains("其他会话"));
    assert!(verify_tab_access_in(&roots_sub_a, &owned_tabs, "H1", true).unwrap_err().contains("不属于当前会话"));
    // Closed/non-existent tab passes through for normal stale-tab recovery.
    assert!(verify_tab_access_in(&roots_sub_a, &owned_tabs, "H99", false).is_ok());

    // 3. Session B's AI shares Thread B's manually opened `ui:thread-b` tab H2, never sees A's H3!
    let all_tabs_a_active = vec![
        mk("H1", false, "about:blank"),
        mk("H2", false, "https://site-b.example/"),
        mk("H3", true, "https://site-a.example/"),
    ];
    let (_, roots_b) = owner_scope_roots(&threads, &arch_b);
    let b_tabs = filter_tabs_for_owner_in(&roots_b, &owned_tabs, all_tabs_a_active, None);
    assert_eq!(b_tabs.len(), 1);
    assert_eq!(b_tabs[0].tag, "H2");
    assert!(b_tabs[0].active, "B's own manual tab must remain active even when A overwrote global active_tag");
    assert!(verify_tab_access_in(&roots_b, &owned_tabs, "H2", true).is_ok());
    assert!(verify_tab_access_in(&roots_b, &owned_tabs, "H3", true).unwrap_err().contains("其他会话"));

    // 4. Brand-new unbound Session C sees zero tabs (cannot auto-bind to B's H2 or bootstrap H1!).
    let (_, roots_c) = owner_scope_roots(&threads, "data\\tool-results\\sess-c");
    let c_tabs = filter_tabs_for_owner_in(&roots_c, &owned_tabs, all_tabs, None);
    assert!(c_tabs.is_empty());
}

pub(crate) fn list_tabs_for_owner(
    app: &AppHandle,
    client: &CdpClient,
    owner: &str,
    preferred_active: Option<&str>,
) -> Vec<TabInfo> {
    let all_tabs = client.list_tabs();
    let Some(mgr) = app.try_state::<HeadlessManager>() else {
        return all_tabs;
    };
    let (thread_id, my_roots) = {
        let threads = mgr.threads.lock().unwrap();
        owner_scope_roots(&threads, owner)
    };
    let thread_active = thread_id.as_deref().and_then(|tid| {
        mgr.active_by_thread.lock().unwrap().get(tid).cloned()
    });
    let owned_tabs = mgr.tabs.lock().unwrap().clone();
    let effective_active = preferred_active.or(thread_active.as_deref());
    filter_tabs_for_owner_in(&my_roots, &owned_tabs, all_tabs, effective_active)
}

/// Verifies whether `owner`'s session is allowed to operate on headless tab `tag`.
/// - Rejects any live tab owned by a DIFFERENT session or unowned bootstrap tabs (`H1` `about:blank`);
/// - Allows dead/already-closed tags through so callers trigger normal stale-tab recovery
///   strictly within this session's own tabs.
pub(crate) fn verify_headless_tab_access(app: &AppHandle, owner: &str, tag: &str) -> Result<(), String> {
    let Some(mgr) = app.try_state::<HeadlessManager>() else {
        return Ok(());
    };
    let (_, my_roots) = {
        let threads = mgr.threads.lock().unwrap();
        owner_scope_roots(&threads, owner)
    };
    let owned_tabs = mgr.tabs.lock().unwrap().clone();
    let is_live = current_client(app).is_some_and(|c| c.has_tab(tag));
    verify_tab_access_in(&my_roots, &owned_tabs, tag, is_live)
}

pub(crate) fn mark_active_tab(app: &AppHandle, owner: &str, tag: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    if let Some(tid) = thread_of(&mgr, owner) {
        mgr.active_by_thread.lock().unwrap().insert(tid, tag.to_string());
    }
}

pub(crate) fn mark_active_tab_for_thread(app: &AppHandle, thread_id: &str, tag: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    mgr.active_by_thread
        .lock()
        .unwrap()
        .insert(thread_id.to_string(), tag.to_string());
}

pub(crate) fn active_tab_for_thread(app: &AppHandle, thread_id: &str) -> Option<String> {
    let mgr = app.try_state::<HeadlessManager>()?;
    let tag = mgr.active_by_thread.lock().unwrap().get(thread_id).cloned();
    tag
}

pub(crate) fn release_tab(app: &AppHandle, tag: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    mgr.tabs.lock().unwrap().retain(|(t, _)| t != tag);
    mgr.active_by_thread.lock().unwrap().retain(|_, v| v != tag);
}

fn inherit_opener_owner(app: &AppHandle, opener_tag: &str, new_tag: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    let opener_owner = mgr
        .tabs
        .lock()
        .unwrap()
        .iter()
        .find(|(t, _)| t == opener_tag)
        .map(|(_, o)| o.clone());
    drop(mgr);
    if let Some(owner) = opener_owner {
        claim_tab(app, &owner, new_tag);
    }
}

pub(crate) fn claim_tab(app: &AppHandle, owner: &str, tag: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    let (thread_id, my_roots) = {
        let threads = mgr.threads.lock().unwrap();
        owner_scope_roots(&threads, owner)
    };
    let (added, evicted) = {
        let mut tabs = mgr.tabs.lock().unwrap();
        if let Some((_, existing_owner)) = tabs.iter().find(|(t, _)| t == tag) {
            if !owned_by(&my_roots, existing_owner) {
                return;
            }
            (false, Vec::new())
        } else {
            tabs.push((tag.to_string(), owner.to_string()));
            let mine: Vec<String> = tabs
                .iter()
                .filter(|(_, o)| owned_by(&my_roots, o))
                .map(|(t, _)| t.clone())
                .collect();
            let extra = mine.len().saturating_sub(TABS_PER_SESSION);
            let evicted: Vec<String> = mine
                .into_iter()
                .filter(|t| t != tag)
                .take(extra)
                .collect();
            if !evicted.is_empty() {
                tabs.retain(|(t, _)| !evicted.contains(t));
            }
            (true, evicted)
        }
    };
    if !evicted.is_empty() {
        mgr.active_by_thread
            .lock()
            .unwrap()
            .retain(|_, v| !evicted.contains(v));
    }
    if added {
        if let Some(tid) = thread_id {
            mgr.active_by_thread
                .lock()
                .unwrap()
                .insert(tid.clone(), tag.to_string());
            let _ = app.emit(EV_OPENED, json!({ "threadId": tid }));
        }
    }
    if !evicted.is_empty() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(client) = current_client(&app) {
                for tag in evicted {
                    let _ = client.close_tab(&tag).await;
                }
            }
        });
    }
}

pub(crate) fn release_thread(app: &AppHandle, thread_id: &str) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    mgr.headed_threads.lock().unwrap().remove(thread_id);
    mgr.active_by_thread.lock().unwrap().remove(thread_id);
    let Some(roots) = mgr.threads.lock().unwrap().remove(thread_id) else { return };
    let closing: Vec<String> = {
        let mut tabs = mgr.tabs.lock().unwrap();
        let mut out = Vec::new();
        tabs.retain(|(tag, owner)| {
            if owned_by(&roots, owner) {
                out.push(tag.clone());
                false
            } else {
                true
            }
        });
        out
    };
    if !closing.is_empty() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(client) = current_client(&app) {
                for tag in closing {
                    let _ = client.close_tab(&tag).await;
                }
            }
        });
    }
}

pub(crate) fn session_tags(app: &AppHandle, thread_id: &str) -> HashSet<String> {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return HashSet::new() };
    let Some(roots) = mgr.threads.lock().unwrap().get(thread_id).cloned() else { return HashSet::new() };
    let tags = mgr
        .tabs
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, owner)| owned_by(&roots, owner))
        .map(|(tag, _)| tag.clone())
        .collect();
    tags
}

/// 手动操作坐标/滚动量的归一化（与 CDP 无关的纯函数，便于单测）。
fn clamp_point(x: f64, y: f64, vw: f64, vh: f64) -> Result<(f64, f64), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("坐标无效".into());
    }
    Ok((x.clamp(0.0, vw), y.clamp(0.0, vh)))
}

fn clamp_scroll(delta_x: Option<f64>, delta_y: f64) -> Result<(f64, f64), String> {
    let dx = delta_x.unwrap_or(0.0);
    if !dx.is_finite() || !delta_y.is_finite() {
        return Err("滚动量无效".into());
    }
    Ok((dx.clamp(-1600.0, 1600.0), delta_y.clamp(-1600.0, 1600.0)))
}

/// 用户在侧栏画布上的手动操作。与前端 `HeadlessBrowserAction` 一一对应。
#[derive(Debug, Clone, serde::Deserialize)]
// rename_all 只改变体名；字段名要靠 rename_all_fields，否则 deltaX/clickCount 对不上。
#[serde(tag = "action", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum ManualBrowserAction {
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        click_count: Option<u8>,
    },
    /// 鼠标拖拽/框选/滑块：down → move → up。
    Pointer { phase: String, x: f64, y: f64 },
    Scroll {
        x: f64,
        y: f64,
        #[serde(default)]
        delta_x: Option<f64>,
        delta_y: f64,
    },
    Type { text: String },
    Press { key: String },
    Goto { url: String },
    Back,
    Forward,
    Reload,
}

fn is_headless_transport_failure(client: &CdpClient, err: &str) -> bool {
    !client.is_alive()
        || err.contains("已断开")
        || err.contains("已关闭")
        || err.contains("响应中断")
        || err.contains("超时")
}

/// Opens a headless tab with automatic one-shot recovery if the existing headless Chrome process
/// died or became unresponsive on the CDP channel.
pub(crate) async fn open_tab_resilient(
    app: &AppHandle,
    url: &str,
    force_retry: bool,
) -> Result<(CdpClient, TabInfo), String> {
    let url_hint = (!url.eq_ignore_ascii_case("about:blank")).then_some(url);
    let client = ensure_headless_for_url_opts(app, url_hint, force_retry).await?;
    match client.open_tab(url).await {
        Ok(tab) => Ok((client, tab)),
        Err(err) if is_headless_transport_failure(&client, &err) => {
            eprintln!("[headless] 打开标签遇连接异常（{err}），自动重启无头实例重试一次");
            stop_headless(app);
            let fresh = ensure_headless_for_url_opts(app, url_hint, true).await?;
            let tab = fresh.open_tab(url).await?;
            Ok((fresh, tab))
        }
        Err(err) => Err(err),
    }
}

/// 手动模式新建标签页：归属当前会话并通知侧栏；若当前会话曾切到有头，则恢复无头控制。
pub(crate) async fn open_manual_tab(app: &AppHandle, thread_id: &str, url: Option<&str>) -> Result<TabInfo, String> {
    if !crate::browser::ext_ws::prefers_headless(app) {
        return Err("请先开启无头浏览器开关".into());
    }
    let target_url = url.map(str::trim).filter(|u| !u.is_empty()).unwrap_or("about:blank");
    let (_client, tab) = open_tab_resilient(app, target_url, true).await?;
    clear_headed(app, thread_id);
    let Some(mgr) = app.try_state::<HeadlessManager>() else {
        return Ok(tab);
    };
    let owner = mgr
        .threads
        .lock()
        .unwrap()
        .get(thread_id)
        .and_then(|roots| roots.first().cloned())
        .unwrap_or_else(|| format!("ui:{thread_id}"));
    drop(mgr);
    bind_thread(app, thread_id, &owner);
    claim_tab(app, &owner, &tab.tag);
    Ok(tab)
}

/// 关闭手动模式的标签：只允许关闭本会话自己的标签。
pub(crate) async fn close_manual_tab(app: &AppHandle, thread_id: &str, tag: &str) -> Result<(), String> {
    if !session_tags(app, thread_id).contains(tag) {
        return Err("该标签不属于当前会话".into());
    }
    let client = current_client(app).ok_or("无头浏览器未启动")?;
    client.close_tab(tag).await?;
    release_tab(app, tag);
    Ok(())
}

pub(crate) async fn dismiss_headless_cursor(app: &AppHandle, tag: Option<&str>) {
    if let Some(client) = current_client(app) {
        client.dismiss_cursor(tag).await;
    }
}

pub(crate) async fn ensure_headless(app: &AppHandle) -> Result<CdpClient, String> {
    ensure_headless_for_url(app, None).await
}

pub(crate) async fn ensure_headless_for_url(
    app: &AppHandle,
    target_url: Option<&str>,
) -> Result<CdpClient, String> {
    ensure_headless_for_url_opts(app, target_url, false).await
}

async fn ensure_headless_for_url_opts(
    app: &AppHandle,
    target_url: Option<&str>,
    force_retry: bool,
) -> Result<CdpClient, String> {
    let priority_host = target_url
        .and_then(|raw| normalized_url(raw).ok())
        .and_then(|u| u.host_str().map(str::to_string));
    touch(app);
    if let Some(c) = current_client(app) {
        maybe_resync_cookies(app, &c, priority_host.as_deref()).await;
        return Ok(c);
    }
    let mgr = app.state::<HeadlessManager>();
    let _lock = mgr.start.lock().await;
    if let Some(c) = current_client(app) {
        maybe_resync_cookies(app, &c, priority_host.as_deref()).await;
        return Ok(c);
    }
    if !force_retry {
        if let Some((err, at)) = mgr.failure.lock().unwrap().as_ref() {
            if at.elapsed() < RETRY_AFTER {
                return Err(err.clone());
            }
        }
    }
    // Kill any leftover dead process tree and clear stale tab ownership before launching a fresh process!
    terminate_headless_process(&mgr);
    mgr.tabs.lock().unwrap().clear();
    mgr.active_by_thread.lock().unwrap().clear();
    match launch_headless(app, &mgr).await {
        Ok(client) => {
            *mgr.failure.lock().unwrap() = None;
            *mgr.last_cookie_sync.lock().unwrap() = None;
            *mgr.last_cookie_sync_attempt.lock().unwrap() = None;
            mgr.synced_storage_origins.lock().unwrap().clear();
            // Wait (bounded 8s) for real Chrome login-cookie sync BEFORE publishing `mgr.client` so
            // neither the first navigation nor concurrent callers race onto an un-synced instance.
            sync_cookies_bounded(app, &client, COOKIE_COLD_SYNC_BUDGET, priority_host.as_deref()).await;
            *mgr.client.lock().unwrap() = Some(client.clone());
            mgr.epoch.fetch_add(1, Ordering::Release);
            Ok(client)
        }
        Err(err) => {
            stop_headless(app);
            let msg = format!("{err}；可在「设置 → 浏览器 / 电脑」选择「仅有头」改用真实浏览器");
            *mgr.failure.lock().unwrap() = Some((msg.clone(), Instant::now()));
            Err(msg)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CookieSyncAction {
    Skip,
    SyncBlocking,
    SyncBackground,
}

fn decide_cookie_sync_action(
    last_success: Option<Instant>,
    last_attempt: Option<Instant>,
    now: Instant,
    for_navigation: bool,
) -> CookieSyncAction {
    if last_attempt.is_some_and(|at| now.saturating_duration_since(at) < COOKIE_RETRY_AFTER_ERR) {
        return CookieSyncAction::Skip;
    }
    match last_success {
        None => CookieSyncAction::SyncBlocking,
        Some(ok_at) if now.saturating_duration_since(ok_at) >= COOKIE_RESYNC_AFTER => {
            if for_navigation {
                CookieSyncAction::SyncBlocking
            } else {
                CookieSyncAction::SyncBackground
            }
        }
        Some(_) => CookieSyncAction::Skip,
    }
}

async fn maybe_resync_cookies(app: &AppHandle, client: &CdpClient, priority_host: Option<&str>) {
    if !crate::browser::ext_ws::is_connected(app) {
        return;
    }
    let action = app
        .try_state::<HeadlessManager>()
        .map(|mgr| {
            let last_ok = *mgr.last_cookie_sync.lock().unwrap();
            let last_try = *mgr.last_cookie_sync_attempt.lock().unwrap();
            decide_cookie_sync_action(last_ok, last_try, Instant::now(), false)
        })
        .unwrap_or(CookieSyncAction::Skip);
    match action {
        CookieSyncAction::Skip => {}
        CookieSyncAction::SyncBlocking => {
            sync_cookies_bounded(app, client, COOKIE_NAV_SYNC_BUDGET, priority_host).await;
        }
        CookieSyncAction::SyncBackground => {
            if let Some(mgr) = app.try_state::<HeadlessManager>() {
                *mgr.last_cookie_sync_attempt.lock().unwrap() = Some(Instant::now());
            }
            let app = app.clone();
            let client = client.clone();
            let host = priority_host.map(str::to_string);
            tauri::async_runtime::spawn(async move {
                sync_cookies_bounded(&app, &client, COOKIE_BG_SYNC_BUDGET, host.as_deref()).await;
            });
        }
    }
}

async fn ensure_cookies_for_navigation(app: &AppHandle, client: &CdpClient, href: &str) {
    let Ok(parsed) = tauri::Url::parse(href) else { return };
    if !matches!(parsed.scheme(), "http" | "https") {
        return;
    }
    if !crate::browser::ext_ws::is_connected(app) {
        return;
    }
    let priority_host = parsed.host_str().map(str::to_string);
    let (action, never_synced) = app
        .try_state::<HeadlessManager>()
        .map(|mgr| {
            let last_ok = *mgr.last_cookie_sync.lock().unwrap();
            let last_try = *mgr.last_cookie_sync_attempt.lock().unwrap();
            (
                decide_cookie_sync_action(last_ok, last_try, Instant::now(), true),
                last_ok.is_none(),
            )
        })
        .unwrap_or((CookieSyncAction::Skip, false));
    if matches!(action, CookieSyncAction::SyncBlocking) {
        let budget = if never_synced {
            COOKIE_COLD_SYNC_BUDGET
        } else {
            COOKIE_NAV_SYNC_BUDGET
        };
        sync_cookies_bounded(app, client, budget, priority_host.as_deref()).await;
    }
}

async fn sync_cookies_bounded(
    app: &AppHandle,
    headless: &CdpClient,
    budget: Duration,
    priority_host: Option<&str>,
) {
    let Some(mgr) = app.try_state::<HeadlessManager>() else { return };
    let _guard = mgr.cookie_sync.lock().await;
    let disk_cookies = *mgr.cookies_from_disk.lock().unwrap();
    if !crate::browser::ext_ws::is_connected(app) {
        *mgr.notice.lock().unwrap() = if disk_cookies {
            None
        } else {
            Some("未同步登录态：Chrome 扩展未连接且本机 Cookie 文件被占用；无头浏览器可能未登录".into())
        };
        return;
    }
    *mgr.last_cookie_sync_attempt.lock().unwrap() = Some(Instant::now());
    let res = match tokio::time::timeout(budget, sync_cookies_from_real(app, headless, priority_host)).await {
        Ok(r) => r,
        Err(_) => Err("同步真实 Chrome 登录态超时".into()),
    };
    let notice = match res {
        Ok(n) => {
            *mgr.last_cookie_sync.lock().unwrap() = Some(Instant::now());
            if n > 0 {
                eprintln!("[headless] 已从真实 Chrome 同步 {n} 条 Cookie");
            }
            None
        }
        Err(err) => {
            eprintln!("[headless] Cookie 同步失败：{err}");
            if disk_cookies {
                None
            } else {
                Some(format!("未同步登录态：{err}；无头浏览器可能未登录"))
            }
        }
    };
    *mgr.notice.lock().unwrap() = notice;
}

async fn sync_cookies_from_real(
    app: &AppHandle,
    headless: &CdpClient,
    priority_host: Option<&str>,
) -> Result<usize, String> {
    let cookies = crate::browser::ext_ws::export_cookies(app).await?;
    headless.import_cookies(&cookies, priority_host).await
}

#[cfg(test)]
fn build_origin_storage_preload_script(origin: &str, pairs: &[Vec<String>]) -> Option<String> {
    build_origin_storage_preload_script_full(origin, pairs, &[])
}

fn build_origin_storage_preload_script_full(
    origin: &str,
    local_pairs: &[Vec<String>],
    session_pairs: &[Vec<String>],
) -> Option<String> {
    if local_pairs.is_empty() && session_pairs.is_empty() {
        return None;
    }
    let origin_json = serde_json::to_string(origin).ok()?;
    let local_json = serde_json::to_string(local_pairs).ok()?;
    let session_json = serde_json::to_string(session_pairs).ok()?;
    Some(format!(
        "(()=>{{try{{if(location.origin!=={origin_json})return;for(const p of {local_json}){{if(Array.isArray(p)&&p.length===2&&typeof p[0]==='string'&&typeof p[1]==='string'){{try{{localStorage.setItem(p[0],p[1]);}}catch{{}}}}}}for(const p of {session_json}){{if(Array.isArray(p)&&p.length===2&&typeof p[0]==='string'&&typeof p[1]==='string'){{try{{sessionStorage.setItem(p[0],p[1]);}}catch{{}}}}}}}}catch{{}}}})();"
    ))
}

async fn prepare_origin_storage_preload_script(app: &AppHandle, href: &str) -> Option<String> {
    if !crate::browser::ext_ws::is_connected(app) {
        return None;
    }
    let parsed = tauri::Url::parse(href).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    if origin.is_empty() || origin == "null" {
        return None;
    }
    let mgr = app.try_state::<HeadlessManager>()?;
    {
        let synced = mgr.synced_storage_origins.lock().unwrap();
        if synced.get(&origin).is_some_and(|at| at.elapsed() < STORAGE_RESYNC_AFTER) {
            return None;
        }
    }
    let snap = tokio::time::timeout(
        Duration::from_millis(2000),
        crate::browser::ext_ws::export_origin_storage_snapshot(app, &origin),
    )
    .await
    .ok()?
    .ok()?;
    let script = build_origin_storage_preload_script_full(&origin, &snap.local, &snap.session)?;
    mgr.synced_storage_origins
        .lock()
        .unwrap()
        .insert(origin, Instant::now());
    Some(script)
}

#[cfg(windows)]
struct HeadlessJob(isize);

#[cfg(windows)]
unsafe impl Send for HeadlessJob {}

#[cfg(windows)]
unsafe impl Sync for HeadlessJob {}

#[cfg(windows)]
impl HeadlessJob {
    fn create_and_assign(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                CloseHandle(job);
                return None;
            }
            if AssignProcessToJobObject(job, child.as_raw_handle() as _) == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self(job as isize))
        }
    }

    fn terminate(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        if self.0 != 0 {
            unsafe {
                let _ = TerminateJobObject(self.0 as _, 1);
                CloseHandle(self.0 as _);
            }
            self.0 = 0;
        }
    }
}

#[cfg(windows)]
impl Drop for HeadlessJob {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn extract_chrome_version(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        let mut parts = 0usize;
        let mut major: Option<u32> = None;
        let mut ok = true;
        loop {
            let pstart = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == pstart {
                ok = false;
                break;
            }
            if parts == 0 {
                major = text[pstart..i].parse::<u32>().ok();
            }
            parts += 1;
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
            } else {
                break;
            }
        }
        if ok && parts == 4 && major.unwrap_or(0) > 0 {
            return Some(text[start..i].to_string());
        }
    }
    None
}

fn parse_version_tuple(v: &str) -> Option<(u32, u32, u32, u32)> {
    let mut it = v.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next()?.parse().ok()?;
    let c = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    if it.next().is_some() || a == 0 {
        return None;
    }
    Some((a, b, c, d))
}

#[allow(dead_code)]
fn parse_windows_manifest_version(xml: &str) -> Option<String> {
    for attr in ["Square150x150Logo='", "Square150x150Logo=\""] {
        if let Some(pos) = xml.find(attr) {
            let rest = &xml[pos + attr.len()..];
            if let Some(end) = rest.find(['\\', '/']) {
                let candidate = &rest[..end];
                if parse_version_tuple(candidate).is_some() {
                    return Some(candidate.to_string());
                }
            }
        }
    }
    None
}

#[allow(dead_code)]
fn parse_macos_plist_version(plist: &str) -> Option<String> {
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        let needle = format!("<key>{key}</key>");
        if let Some(pos) = plist.find(&needle) {
            let rest = &plist[pos + needle.len()..];
            if let Some(s) = rest.find("<string>") {
                let val_rest = &rest[s + "<string>".len()..];
                if let Some(e) = val_rest.find("</string>") {
                    let candidate = val_rest[..e].trim();
                    if let Some(v) = extract_chrome_version(candidate) {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

fn detect_chrome_version_in_dir(chrome_path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        let dir = chrome_path.parent()?;
        if let Ok(xml) = std::fs::read_to_string(dir.join("chrome.VisualElementsManifest.xml")) {
            if let Some(v) = parse_windows_manifest_version(&xml) {
                return Some(v);
            }
        }
        let mut best: Option<((u32, u32, u32, u32), String)> = None;
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(tuple) = parse_version_tuple(&name) {
                    if best.as_ref().is_none_or(|(b, _)| tuple > *b) {
                        best = Some((tuple, name));
                    }
                }
            }
        }
        best.map(|(_, v)| v)
    }
    #[cfg(target_os = "macos")]
    {
        let plist_path = chrome_path.parent()?.parent()?.join("Info.plist");
        let plist = std::fs::read_to_string(plist_path).ok()?;
        parse_macos_plist_version(&plist)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let out = Command::new(chrome_path).arg("--version").output().ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        extract_chrome_version(&stdout)
    }
}

fn normal_chrome_ua_for_version(full_version: &str) -> Option<String> {
    let major: u32 = full_version.split('.').next()?.parse().ok()?;
    if major == 0 {
        return None;
    }
    let platform_token = if cfg!(windows) {
        "Windows NT 10.0; Win64; x64".to_string()
    } else if cfg!(target_os = "macos") {
        "Macintosh; Intel Mac OS X 10_15_7".to_string()
    } else if cfg!(target_arch = "aarch64") {
        "X11; Linux aarch64".to_string()
    } else {
        "X11; Linux x86_64".to_string()
    };
    Some(format!(
        "Mozilla/5.0 ({platform_token}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    ))
}

fn normalize_headless_ua(raw_ua: &str) -> String {
    raw_ua.replace("HeadlessChrome/", "Chrome/")
}

#[cfg(windows)]
fn detect_os_platform_version() -> String {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;
    let build = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .ok()
        .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber").ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if build >= 26100 {
        "19.0.0".into()
    } else if build >= 22000 {
        "15.0.0".into()
    } else {
        "10.0.0".into()
    }
}

#[cfg(target_os = "macos")]
fn detect_os_platform_version() -> String {
    let Ok(plist) = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist") else {
        return String::new();
    };
    let needle = "<key>ProductVersion</key>";
    if let Some(pos) = plist.find(needle) {
        let rest = &plist[pos + needle.len()..];
        if let Some(s) = rest.find("<string>") {
            let val_rest = &rest[s + "<string>".len()..];
            if let Some(e) = val_rest.find("</string>") {
                return val_rest[..e].trim().to_string();
            }
        }
    }
    String::new()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn detect_os_platform_version() -> String {
    String::new()
}

fn host_ua_platform() -> (&'static str, String, &'static str, &'static str) {
    let platform = if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    };
    let arch = if cfg!(target_arch = "aarch64") { "arm" } else { "x86" };
    let bitness = if cfg!(target_pointer_width = "64") { "64" } else { "32" };
    (platform, detect_os_platform_version(), arch, bitness)
}

/// Builds Chromium's exact brand/fullVersionList order matching `GenerateBrandVersionList`.
fn build_chrome_brand_lists(major: u32, full_version: &str) -> (Value, Value) {
    const GREASEY_CHARS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
    const GREASEY_VERSIONS: [&str; 3] = ["8", "99", "24"];
    const PERMS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    let seed = major as usize;
    let grease_brand = format!(
        "Not{}A{}Brand",
        GREASEY_CHARS[seed % GREASEY_CHARS.len()],
        GREASEY_CHARS[(seed + 1) % GREASEY_CHARS.len()]
    );
    let grease_ver = GREASEY_VERSIONS[seed % GREASEY_VERSIONS.len()];
    let grease_full = format!("{grease_ver}.0.0.0");
    let major_str = major.to_string();

    let base = [
        (grease_brand.as_str(), grease_ver, grease_full.as_str()),
        ("Chromium", major_str.as_str(), full_version),
        ("Google Chrome", major_str.as_str(), full_version),
    ];
    let perm = PERMS[seed % PERMS.len()];
    let mut brands = [Value::Null, Value::Null, Value::Null];
    let mut full_list = [Value::Null, Value::Null, Value::Null];
    for i in 0..3 {
        let (brand, ver, fver) = base[i];
        brands[perm[i]] = json!({ "brand": brand, "version": ver });
        full_list[perm[i]] = json!({ "brand": brand, "version": fver });
    }
    (Value::Array(brands.to_vec()), Value::Array(full_list.to_vec()))
}

fn build_ua_override_from_version(version_result: &Value) -> Option<Value> {
    let raw_ua = version_result["userAgent"].as_str().filter(|s| !s.is_empty())?;
    let user_agent = normalize_headless_ua(raw_ua);
    let product = version_result["product"].as_str().unwrap_or_default();
    let full_version = extract_chrome_version(product)
        .or_else(|| extract_chrome_version(&user_agent));
    let mut params = json!({ "userAgent": user_agent });
    if let Some(fv) = full_version {
        if let Some(major) = fv.split('.').next().and_then(|s| s.parse::<u32>().ok()).filter(|m| *m > 0) {
            let (brands, full_version_list) = build_chrome_brand_lists(major, &fv);
            let (platform, platform_version, architecture, bitness) = host_ua_platform();
            params["userAgentMetadata"] = json!({
                "brands": brands,
                "fullVersionList": full_version_list,
                "fullVersion": fv,
                "platform": platform,
                "platformVersion": platform_version,
                "architecture": architecture,
                "model": "",
                "mobile": false,
                "bitness": bitness,
                "wow64": false,
            });
        }
    }
    Some(params)
}

async fn launch_headless(app: &AppHandle, mgr: &HeadlessManager) -> Result<CdpClient, String> {
    let chrome = crate::browser::ext_ws::find_chrome()
        .ok_or("未找到 Google Chrome：无头浏览器需要本机安装 Chrome")?;
    let normal_ua = detect_chrome_version_in_dir(&chrome)
        .and_then(|v| normal_chrome_ua_for_version(&v));
    let profile = mgr.profile.clone();
    let chrome_for_seed = chrome.clone();
    // Run filesystem profile seeding off the async runtime thread so Tokio workers never block!
    let (copied, cookies_from_disk, warnings) = tokio::task::spawn_blocking(move || {
        let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
        cleanup_stale_seed_tmp(&profile);
        seed_profile_for_exe(&chrome_for_seed, &profile)
    })
    .await
    .map_err(|e| format!("初始化无头配置目录失败：{e}"))?;
    *mgr.cookies_from_disk.lock().unwrap() = cookies_from_disk;
    for w in &warnings {
        eprintln!("[headless] {w}");
    }
    let mut cmd = Command::new(&chrome);
    cmd.arg("--headless=new")
        .arg(format!("--user-data-dir={}", mgr.profile.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(format!("--disable-features={HEADLESS_DISABLED_FEATURES}"))
        .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
        .arg("--force-device-scale-factor=1")
        .arg("--remote-debugging-port=0");
    if let Some(ref ua) = normal_ua {
        cmd.arg(format!("--user-agent={ua}"));
    }
    cmd.arg("about:blank");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| format!("启动无头 Chrome 失败：{e}"))?;
    #[cfg(windows)]
    {
        *mgr.job.lock().unwrap() = HeadlessJob::create_and_assign(&child);
    }
    *mgr.child.lock().unwrap() = Some(child);

    let started = Instant::now();
    let (port, path) = wait_debug_port_with_child(&mgr.profile, started, Some(&mgr.child)).await?;
    let ws_url = format!("ws://127.0.0.1:{port}{path}");
    let client = CdpClient::connect(&ws_url, Some(app.clone())).await?;
    eprintln!("[headless] 原生 CDP WebSocket 已直连（复制 {copied} 项登录态文件）");
    Ok(client)
}

#[cfg(test)]
async fn wait_debug_port(profile: &Path, started: Instant) -> Result<(u16, String), String> {
    wait_debug_port_with_child(profile, started, None).await
}

async fn wait_debug_port_with_child(
    profile: &Path,
    started: Instant,
    child_slot: Option<&Mutex<Option<Child>>>,
) -> Result<(u16, String), String> {
    let file = profile.join("DevToolsActivePort");
    loop {
        if let Ok(text) = std::fs::read_to_string(&file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                if let Ok(port) = port.trim().parse::<u16>() {
                    return Ok((port, path.trim().to_string()));
                }
            }
        }
        // Fail fast if Chrome already crashed on launch instead of waiting full 12s!
        if let Some(slot) = child_slot {
            if let Ok(mut guard) = slot.lock() {
                if let Some(ch) = guard.as_mut() {
                    if let Ok(Some(status)) = ch.try_wait() {
                        return Err(format!("无头 Chrome 启动后异常退出（{status}）"));
                    }
                }
            }
        }
        if started.elapsed() >= Duration::from_secs(12) {
            return Err("读不到无头 Chrome 的调试端口".into());
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

pub(crate) fn notice(app: &AppHandle) -> Option<String> {
    app.try_state::<HeadlessManager>()
        .and_then(|m| m.notice.lock().unwrap().clone())
}

pub(crate) fn prune_dead_tabs(app: &AppHandle, live_tags: &HashSet<String>) {
    if let Some(mgr) = app.try_state::<HeadlessManager>() {
        mgr.tabs.lock().unwrap().retain(|(tag, _)| live_tags.contains(tag));
        mgr.active_by_thread
            .lock()
            .unwrap()
            .retain(|_, tag| live_tags.contains(tag));
    }
}

fn normalize_partition_key(raw: &Value) -> Option<Value> {
    match raw {
        Value::Object(obj) => {
            let site = obj
                .get("topLevelSite")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let cross = obj
                .get("hasCrossSiteAncestor")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(json!({
                "topLevelSite": site,
                "hasCrossSiteAncestor": cross,
            }))
        }
        Value::String(s) => {
            let site = s.trim();
            if site.is_empty() {
                return None;
            }
            Some(json!({
                "topLevelSite": site,
                "hasCrossSiteAncestor": false,
            }))
        }
        _ => None,
    }
}

pub(crate) fn cookie_key(cookie: &Value) -> String {
    let part = cookie
        .get("partitionKey")
        .filter(|v| !v.is_null())
        .and_then(normalize_partition_key)
        .map(|pk| {
            format!(
                "{}:{}",
                pk["topLevelSite"].as_str().unwrap_or_default(),
                pk["hasCrossSiteAncestor"].as_bool().unwrap_or(false)
            )
        })
        .unwrap_or_default();
    format!(
        "{}\u{1}{}\u{1}{}\u{1}{}",
        cookie["name"].as_str().unwrap_or_default(),
        cookie["domain"].as_str().unwrap_or_default(),
        cookie["path"].as_str().unwrap_or_default(),
        part
    )
}

fn cookie_fingerprint(cookie: &Value) -> String {
    let exp = cookie["expires"]
        .as_f64()
        .filter(|e| *e > 0.0)
        .map(|e| e.round() as i64)
        .unwrap_or(-1);
    format!(
        "{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
        cookie["value"].as_str().unwrap_or_default(),
        cookie["secure"] == true,
        cookie["httpOnly"] == true,
        cookie["sameSite"].as_str().unwrap_or_default(),
        cookie["sourceScheme"].as_str().unwrap_or_default(),
        cookie["sourcePort"].as_i64().unwrap_or(0),
        exp
    )
}

fn registrable_tail(host: &str) -> Option<&str> {
    let trimmed = host.trim().trim_start_matches('.').trim_end_matches('.');
    let mut dots = trimmed.rmatch_indices('.');
    let _last = dots.next()?;
    match dots.next() {
        Some((idx, _)) => Some(&trimmed[idx + 1..]),
        None => Some(trimmed),
    }
}

fn is_sso_or_auth_domain(domain: &str) -> bool {
    let clean = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    clean.split('.').any(|label| {
        matches!(
            label,
            "sso" | "oauth" | "auth" | "login" | "signin" | "passport" | "account" | "accounts" | "idp" | "cas" | "iam" | "tai"
        )
    })
}

fn cookie_host_priority(cookie_domain: &str, target_host: &str) -> u8 {
    let cd = cookie_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let th = target_host.trim().trim_start_matches('.').to_ascii_lowercase();
    if cd.is_empty() || th.is_empty() {
        return 2;
    }
    if th == cd || th.ends_with(&format!(".{cd}")) {
        return 0;
    }
    if let (Some(ct), Some(tt)) = (registrable_tail(&cd), registrable_tail(&th)) {
        if ct == tt {
            return 1;
        }
    }
    if is_sso_or_auth_domain(&cd) {
        return 1;
    }
    2
}

pub(crate) fn cookie_param(cookie: &Value) -> Option<Value> {
    let name = cookie["name"].as_str().filter(|n| !n.is_empty())?;
    let value = cookie["value"].as_str()?;
    let domain = cookie["domain"].as_str().filter(|d| !d.is_empty())?;
    let secure = cookie["secure"] == true;
    let path = cookie["path"].as_str().filter(|p| !p.is_empty()).unwrap_or("/");
    let partition_key = match cookie.get("partitionKey") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            if !secure {
                return None;
            }
            Some(normalize_partition_key(raw)?)
        }
    };
    if name.starts_with("__Secure-") && !secure {
        return None;
    }
    if name.starts_with("__Host-") && (!secure || domain.starts_with('.') || path != "/") {
        return None;
    }
    let mut param = json!({
        "name": name, "value": value, "path": path,
        "secure": secure, "httpOnly": cookie["httpOnly"] == true,
    });
    if domain.starts_with('.') {
        param["domain"] = json!(domain);
    } else {
        // Keep `http://` when `secure == false` so Chrome does not silently upgrade `secure`
        // to `true`, while `sourceScheme` below still preserves HTTPS origin for Schemeful Same-Site.
        let scheme = if secure { "https" } else { "http" };
        param["url"] = json!(format!("{scheme}://{domain}{path}"));
    }
    if let Some(ss) = cookie["sameSite"].as_str().filter(|v| matches!(*v, "Strict" | "Lax" | "None")) {
        if ss != "None" || secure {
            param["sameSite"] = json!(ss);
        }
    }
    if let Some(src_scheme) = cookie["sourceScheme"]
        .as_str()
        .filter(|v| matches!(*v, "Secure" | "NonSecure"))
    {
        if src_scheme != "NonSecure" || !secure {
            param["sourceScheme"] = json!(src_scheme);
        }
    }
    if let Some(port) = cookie["sourcePort"].as_i64().filter(|p| (1..=65535).contains(p)) {
        param["sourcePort"] = json!(port);
    }
    if let Some(pk) = partition_key {
        param["partitionKey"] = pk;
    }
    if let Some(exp) = cookie["expires"].as_f64().filter(|e| *e > 0.0) {
        param["expires"] = json!(exp);
    }
    Some(param)
}

const MAX_SEED_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn cleanup_stale_seed_tmp(profile: &Path) {
    let default_dir = profile.join("Default");
    if let Ok(entries) = std::fs::read_dir(&default_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().contains(".seed-tmp-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn detect_source_profile_name(source: &Path) -> String {
    let local_state = source.join("Local State");
    if let Ok(raw) = std::fs::read_to_string(&local_state) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(name) = val
                .pointer("/profile/last_used")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && *s != "."
                        && *s != ".."
                        && !s.contains(['/', '\\', '\0'])
                        && source.join(s).is_dir()
                })
            {
                return name.to_string();
            }
        }
    }
    "Default".to_string()
}

fn seed_profile_for_exe(chrome_exe: &Path, target: &Path) -> (usize, bool, Vec<String>) {
    let Some(source) = browser_user_data_dir_for_exe(chrome_exe).or_else(chrome_user_data_dir) else {
        return (0, false, vec!["未找到本机 Chrome 用户目录：无头浏览器将不带本机登录态".into()]);
    };
    seed_profile_from(&source, target)
}

fn seed_profile_from(source: &Path, target: &Path) -> (usize, bool, Vec<String>) {
    let mut copied = 0;
    let mut modern_cookies_copied = false;
    let mut legacy_cookies_copied = false;
    let mut warnings = Vec::new();
    let src_profile = detect_source_profile_name(source);
    let has_modern_cookies_src = source.join(&src_profile).join("Network").join("Cookies").exists();

    let local_state_src = source.join("Local State");
    if local_state_src.exists() {
        let (ok, w) = copy_path_best_effort(&local_state_src, &target.join("Local State"), "Local State");
        warnings.extend(w);
        if ok {
            copied += 1;
        }
    }

    // Skip `IndexedDB` (often hundreds of MB to multi-GB on active profiles);
    // Cookies + Local/Session Storage + live origin_storage_export cover auth without multi-second cold start.
    let profile_entries: [&[&str]; 9] = [
        &["Cookies"],
        &["Cookies-journal"],
        &["Cookies-wal"],
        &["Network", "Cookies"],
        &["Network", "Cookies-journal"],
        &["Network", "Cookies-wal"],
        &["Local Storage"],
        &["Session Storage"],
        &["Web Data"],
    ];
    for parts in profile_entries {
        let from = parts
            .iter()
            .fold(source.join(&src_profile), |p, part| p.join(part));
        if !from.exists() {
            continue;
        }
        // Headless Chrome always opens the `Default` profile inside its isolated `--user-data-dir`.
        let to = parts
            .iter()
            .fold(target.join("Default"), |p, part| p.join(part));
        let label = format!("{src_profile}/{}", parts.join("/"));
        let (ok, dir_warnings) = copy_path_best_effort(&from, &to, &label);
        warnings.extend(dir_warnings);
        if ok {
            copied += 1;
            if parts == ["Network", "Cookies"] {
                modern_cookies_copied = true;
            } else if parts == ["Cookies"] {
                legacy_cookies_copied = true;
            }
        }
    }
    // When Chrome 96+ `Network/Cookies` exists, an obsolete leftover `Cookies` file MUST NOT
    // mark disk cookies as fresh if `Network/Cookies` failed (e.g. Windows exclusive lock).
    let cookies = modern_cookies_copied || (!has_modern_cookies_src && legacy_cookies_copied);
    (copied, cookies, warnings)
}

fn copy_dir_best_effort(from: &Path, to: &Path, label: &str, warnings: &mut Vec<String>) -> usize {
    let entries = match std::fs::read_dir(from) {
        Ok(rd) => rd,
        Err(err) => {
            warnings.push(format!("读取 {label} 失败：{err}"));
            return 0;
        }
    };
    if let Err(err) = std::fs::create_dir_all(to) {
        warnings.push(format!("创建 {label} 失败：{err}"));
        return 0;
    }
    let mut copied_files = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                warnings.push(format!("遍历 {label} 失败：{err}"));
                continue;
            }
        };
        let name = entry.file_name();
        if name == "LOCK" {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        let child_label = format!("{label}/{}", name.to_string_lossy());
        if src.is_dir() {
            copied_files += copy_dir_best_effort(&src, &dst, &child_label, warnings);
        } else if src.is_file() {
            if src.metadata().is_ok_and(|m| m.len() > MAX_SEED_FILE_BYTES) {
                continue;
            }
            match std::fs::copy(&src, &dst) {
                Ok(_) => copied_files += 1,
                Err(err) => warnings.push(format!("复制 {child_label} 失败：{err}")),
            }
        }
    }
    copied_files
}

fn copy_path_best_effort(from: &Path, to: &Path, label: &str) -> (bool, Vec<String>) {
    let mut warnings = Vec::new();
    if from.is_dir() {
        // Stage directory copies into a clean sibling dir before replacing target so stale
        // LevelDB segments from previous headless runs never mix with fresh MANIFEST/CURRENT.
        let stage = to.with_file_name(format!(
            "{}.seed-tmp-{}",
            to.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&stage);
        let before = warnings.len();
        let copied_files = copy_dir_best_effort(from, &stage, label, &mut warnings);
        if copied_files == 0 {
            let _ = std::fs::remove_dir_all(&stage);
            return (false, warnings);
        }
        if warnings.len() == before {
            // Complete clean snapshot: replace target directory atomically where possible.
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::remove_dir_all(to);
            if std::fs::rename(&stage, to).is_ok() {
                return (true, warnings);
            }
        }
        // Partial copy (some files locked) or rename fallback: merge copied files without wiping existing state.
        let merged = copy_dir_best_effort(&stage, to, label, &mut warnings);
        let _ = std::fs::remove_dir_all(&stage);
        (merged > 0, warnings)
    } else if from.is_file() {
        // Incremental skip when destination already matches source size + mtime!
        if let (Ok(sm), Ok(dm)) = (std::fs::metadata(from), std::fs::metadata(to)) {
            if sm.len() == dm.len() && sm.modified().ok() == dm.modified().ok() {
                return (true, warnings);
            }
        }
        if let Some(parent) = to.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                warnings.push(format!("创建 {label} 目录失败：{err}"));
                return (false, warnings);
            }
        }
        match std::fs::copy(from, to) {
            Ok(_) => (true, warnings),
            Err(err) => {
                warnings.push(format!("复制 {label} 失败：{err}"));
                (false, warnings)
            }
        }
    } else {
        (false, warnings)
    }
}

fn browser_user_data_dir_for_exe(chrome_exe: &Path) -> Option<PathBuf> {
    let low = chrome_exe.to_string_lossy().to_ascii_lowercase();
    #[cfg(windows)]
    {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        let dir = if low.contains("msedge") || low.contains("microsoft\\edge") || low.contains("microsoft/edge") {
            base.join("Microsoft").join("Edge").join("User Data")
        } else if low.contains("chromium") {
            base.join("Chromium").join("User Data")
        } else {
            base.join("Google").join("Chrome").join("User Data")
        };
        dir.exists().then_some(dir)
    }
    #[cfg(target_os = "macos")]
    {
        let base = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support");
        let dir = if low.contains("microsoft edge") {
            base.join("Microsoft Edge")
        } else if low.contains("chrome canary") {
            base.join("Google/Chrome Canary")
        } else if low.contains("chromium") {
            base.join("Chromium")
        } else {
            base.join("Google/Chrome")
        };
        dir.exists().then_some(dir)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = PathBuf::from(std::env::var_os("HOME")?).join(".config");
        let dir = if low.contains("edge") {
            base.join("microsoft-edge")
        } else if low.contains("chromium") {
            base.join("chromium")
        } else {
            base.join("google-chrome")
        };
        dir.exists().then_some(dir)
    }
}

fn chrome_user_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(|b| PathBuf::from(b).join("Google").join("Chrome").join("User Data"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library/Application Support/Google/Chrome"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/google-chrome"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::annotate::{process_screenshot, SomBox};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn cookie_param_filters_invalid_prefixes_and_samesite() {
        assert!(cookie_param(&json!({
            "name": "__Secure-sid", "value": "1", "domain": "example.com", "path": "/", "secure": false
        })).is_none());
        assert!(cookie_param(&json!({
            "name": "__Host-sid", "value": "1", "domain": ".example.com", "path": "/", "secure": true
        })).is_none());
        assert!(cookie_param(&json!({
            "name": "__Host-sid", "value": "1", "domain": "example.com", "path": "/app", "secure": true
        })).is_none());
        let host_ok = cookie_param(&json!({
            "name": "__Host-sid", "value": "abc", "domain": "example.com", "path": "/", "secure": true
        })).expect("valid __Host- cookie");
        assert_eq!(host_ok["url"], "https://example.com/");
        assert!(host_ok.get("domain").is_none());

        let non_secure_none = cookie_param(&json!({
            "name": "sid", "value": "1", "domain": ".intlgame.com", "path": "/", "secure": false, "sameSite": "None"
        })).expect("non-secure cookie should keep cookie while stripping invalid SameSite=None");
        assert_eq!(non_secure_none["domain"], ".intlgame.com");
        assert!(non_secure_none.get("sameSite").is_none());

        let secure_none = cookie_param(&json!({
            "name": "sid", "value": "1", "domain": ".intlgame.com", "path": "/", "secure": true, "sameSite": "None"
        })).expect("secure SameSite=None cookie");
        assert_eq!(secure_none["sameSite"], "None");

        // Preserve CHIPS partitionKey + sourceScheme + sourcePort (rejecting invalid non-secure partitioned cookie).
        let partitioned = cookie_param(&json!({
            "name": "tai_sso", "value": "tok", "domain": "tai.it.tencent.com", "path": "/",
            "secure": true, "httpOnly": true, "sameSite": "None",
            "sourceScheme": "Secure", "sourcePort": 443,
            "partitionKey": { "topLevelSite": "https://woa.com", "hasCrossSiteAncestor": true }
        })).expect("valid partitioned cookie must be preserved");
        assert_eq!(partitioned["partitionKey"]["topLevelSite"], "https://woa.com");
        assert_eq!(partitioned["partitionKey"]["hasCrossSiteAncestor"], true);
        assert_eq!(partitioned["sourceScheme"], "Secure");
        assert_eq!(partitioned["sourcePort"], 443);

        assert!(cookie_param(&json!({
            "name": "bad_part", "value": "tok", "domain": "tai.it.tencent.com", "path": "/",
            "secure": false, "partitionKey": { "topLevelSite": "https://woa.com", "hasCrossSiteAncestor": true }
        })).is_none());

        // Non-secure cookie originating from HTTPS preserves sourceScheme=Secure while keeping http:// url so Chrome does not flip secure=true.
        let https_nonsecure = cookie_param(&json!({
            "name": "oa_ticket", "value": "abc", "domain": "iwiki.woa.com", "path": "/",
            "secure": false, "httpOnly": true, "sameSite": "Lax", "sourceScheme": "Secure", "sourcePort": 443
        })).expect("https-origin non-secure cookie");
        assert_eq!(https_nonsecure["url"], "http://iwiki.woa.com/");
        assert_eq!(https_nonsecure["secure"], false);
        assert_eq!(https_nonsecure["sourceScheme"], "Secure");
        assert_eq!(https_nonsecure["sourcePort"], 443);

        // Partitioned and unpartitioned cookies with same (name, domain, path) have distinct cookie_key.
        let k_unpart = cookie_key(&json!({"name": "sid", "domain": "tai.it.tencent.com", "path": "/"}));
        let k_part = cookie_key(&json!({
            "name": "sid", "domain": "tai.it.tencent.com", "path": "/",
            "partitionKey": { "topLevelSite": "https://woa.com", "hasCrossSiteAncestor": true }
        }));
        assert_ne!(k_unpart, k_part);
    }

    #[test]
    fn cookie_priority_and_sync_scheduling_favor_target_and_sso_domains() {
        assert_eq!(cookie_host_priority("iwiki.woa.com", "iwiki.woa.com"), 0);
        assert_eq!(cookie_host_priority(".woa.com", "iwiki.woa.com"), 0);
        assert_eq!(cookie_host_priority("docs.woa.com", "iwiki.woa.com"), 1);
        assert_eq!(cookie_host_priority("tai.it.tencent.com", "iwiki.woa.com"), 1);
        assert_eq!(cookie_host_priority(".sso.corp.example", "iwiki.woa.com"), 1);
        assert_eq!(cookie_host_priority(".unrelated.org", "iwiki.woa.com"), 2);

        let t0 = Instant::now();
        // Never synced -> blocking sync immediately.
        assert_eq!(decide_cookie_sync_action(None, None, t0, true), CookieSyncAction::SyncBlocking);
        assert_eq!(decide_cookie_sync_action(None, None, t0, false), CookieSyncAction::SyncBlocking);
        // Recent failure attempt (< 10s) -> skip backoff; after 10s -> retry blocking.
        assert_eq!(decide_cookie_sync_action(None, Some(t0), t0 + Duration::from_secs(3), true), CookieSyncAction::Skip);
        assert_eq!(decide_cookie_sync_action(None, Some(t0), t0 + COOKIE_RETRY_AFTER_ERR, true), CookieSyncAction::SyncBlocking);
        // Fresh success (< 60s) -> skip; stale (>= 60s) -> blocking on nav, background on hot-path.
        assert_eq!(decide_cookie_sync_action(Some(t0), Some(t0), t0 + Duration::from_secs(30), true), CookieSyncAction::Skip);
        assert_eq!(decide_cookie_sync_action(Some(t0), Some(t0), t0 + COOKIE_RESYNC_AFTER, true), CookieSyncAction::SyncBlocking);
        assert_eq!(decide_cookie_sync_action(Some(t0), Some(t0), t0 + COOKIE_RESYNC_AFTER, false), CookieSyncAction::SyncBackground);
    }

    #[test]
    fn seed_profile_uses_last_used_profile_and_avoids_legacy_cookie_false_positive() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(
            src.path().join("Local State"),
            r#"{"profile":{"last_used":"Profile 1"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(src.path().join("Profile 1/Network")).unwrap();
        std::fs::write(src.path().join("Profile 1/Network/Cookies"), b"work-cookies").unwrap();
        std::fs::create_dir_all(src.path().join("Default/Network")).unwrap();
        std::fs::write(src.path().join("Default/Network/Cookies"), b"personal-cookies").unwrap();

        let (copied, has_cookies, warnings) = seed_profile_from(src.path(), dst.path());
        assert!(has_cookies);
        assert!(copied >= 2);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(
            std::fs::read(dst.path().join("Default/Network/Cookies")).unwrap(),
            b"work-cookies",
            "must seed active Profile 1 cookies into headless Default profile"
        );

        // If modern Network/Cookies exists and fails to copy, a legacy Default/Cookies MUST NOT flip has_cookies=true!
        let src2 = tempfile::tempdir().unwrap();
        let dst2 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src2.path().join("Default/Network")).unwrap();
        std::fs::write(src2.path().join("Default/Cookies"), b"obsolete-legacy").unwrap();
        std::fs::write(src2.path().join("Default/Network/Cookies"), b"locked-modern").unwrap();
        // Pre-create a directory at the target file path so std::fs::copy deterministically fails for Network/Cookies.
        std::fs::create_dir_all(dst2.path().join("Default/Network/Cookies")).unwrap();

        let (_copied2, has_cookies2, warnings2) = seed_profile_from(src2.path(), dst2.path());
        assert!(!has_cookies2, "legacy Cookies copy must NOT mask failed Network/Cookies copy");
        assert!(!warnings2.is_empty(), "failed Network/Cookies copy must produce a warning");
    }

    #[test]
    fn seed_profile_replaces_stale_leveldb_files_and_skips_lock() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("Default/Network")).unwrap();
        std::fs::write(src.path().join("Default/Network/Cookies"), b"fresh-cookies").unwrap();
        std::fs::create_dir_all(src.path().join("Default/Local Storage/leveldb")).unwrap();
        std::fs::write(src.path().join("Default/Local Storage/leveldb/CURRENT"), b"MANIFEST-000002\n").unwrap();
        std::fs::write(src.path().join("Default/Local Storage/leveldb/LOCK"), b"").unwrap();
        std::fs::create_dir_all(src.path().join("Default/IndexedDB/big.indexeddb")).unwrap();
        std::fs::write(src.path().join("Default/IndexedDB/big.indexeddb/0001.ldb"), b"huge").unwrap();

        std::fs::create_dir_all(dst.path().join("Default/Local Storage/leveldb")).unwrap();
        std::fs::write(dst.path().join("Default/Local Storage/leveldb/stale.ldb"), b"old").unwrap();

        let (copied, has_cookies, warnings) = seed_profile_from(src.path(), dst.path());
        assert!(has_cookies);
        assert!(copied >= 2);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert!(dst.path().join("Default/Local Storage/leveldb/CURRENT").exists());
        assert!(!dst.path().join("Default/Local Storage/leveldb/LOCK").exists());
        assert!(!dst.path().join("Default/Local Storage/leveldb/stale.ldb").exists());
        assert!(!dst.path().join("Default/IndexedDB").exists(), "IndexedDB must be skipped to prevent slow cold start");
    }

    #[test]
    fn origin_storage_preload_script_and_disabled_features() {
        assert!(HEADLESS_DISABLED_FEATURES.contains("HttpsUpgrades"));
        assert!(HEADLESS_DISABLED_FEATURES.contains("HttpsFirstBalancedModeAutoEnable"));
        assert!(build_origin_storage_preload_script("http://cp.intlgame.com", &[]).is_none());
        let script = build_origin_storage_preload_script(
            "http://cp.intlgame.com",
            &[vec!["token".into(), "secret".into()]],
        )
        .expect("script");
        assert!(script.contains("http://cp.intlgame.com"));
        assert!(script.contains("localStorage.setItem"));

        let sess_only = build_origin_storage_preload_script_full(
            "https://iwiki.woa.com",
            &[],
            &[vec!["oauth_state".into(), "xyz".into()]],
        )
        .expect("sessionStorage-only preload script");
        assert!(sess_only.contains("https://iwiki.woa.com"));
        assert!(sess_only.contains("sessionStorage.setItem"));
        assert!(sess_only.contains("oauth_state"));
    }

    #[tokio::test]
    async fn real_headless_chrome_pointer_and_som_roundtrip() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Nova E2E</title>
<style>body{font-family:system-ui,sans-serif;margin:0;padding:28px;background:#f8fafc;color:#0f172a}
.card{background:#fff;border:1px solid #e2e8f0;border-radius:14px;padding:24px;max-width:760px}
.row{display:flex;gap:12px;align-items:center;margin-top:16px}
input{padding:9px 12px;border:1.5px solid #cbd5e1;border-radius:8px;font-size:15px;width:240px}
button{padding:9px 18px;border-radius:8px;border:0;background:#4f46e5;color:#fff;font-weight:600;cursor:pointer}
button.sec{background:#e2e8f0;color:#0f172a}
#log{margin-top:16px;padding:12px;background:#f1f5f9;border-radius:8px;font-family:monospace}
canvas{display:block;margin-top:16px;border:1px solid #cbd5e1;border-radius:8px}</style>
<div class="card"><h1 style="margin:0 0 8px">Nova 虚拟指针 + SoM 实测</h1>
<div class="row"><input id="q" placeholder="搜索项目或订单" value="old value"><button id="go">立即搜索</button><button id="sec" class="sec">高级筛选</button></div>
<div id="log">idle</div><canvas id="cv" width="480" height="140"></canvas></div>
<script>
const log=document.getElementById('log');
document.getElementById('go').onclick=()=>{log.textContent='SUBMIT:'+document.getElementById('q').value};
const c=document.getElementById('cv').getContext('2d');
c.fillStyle='#eef2ff';c.fillRect(0,0,480,140);c.fillStyle='#4f46e5';c.fillRect(160,40,160,56);
c.fillStyle='#fff';c.font='bold 15px sans-serif';c.fillText('Canvas Button',188,74);
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--window-size=1280,800")
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let v1 = client.view(&tab.tag, &ViewOptions::default()).await.unwrap();
        assert!(v1.items.len() >= 4, "expected input + buttons + canvas: {:?}", v1.items);
        // Session started operating: virtual cursor must be immediately visible and stay visible (no blinking).
        let cursor_check = "(() => { const h = document.getElementById('__nova-cursor-host'); if (!h) return 'missing'; const cs = getComputedStyle(h); return cs.visibility + '|' + cs.opacity; })()";
        let state_v1 = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_v1["value"], "visible|1", "cursor must appear immediately on first view: {state_v1}");

        let input_id = v1.items.iter().find(|i| i["role"] == "input").unwrap()["id"].as_u64().unwrap() as u32;
        let go_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("立即搜索")).unwrap()["id"].as_u64().unwrap() as u32;

        let act = client
            .act(
                &tab.tag,
                &[
                    Step::Type { text: "Nova V2 指针引擎".into(), id: Some(input_id), target: None, x: None, y: None, clear: Some(true), submit: Some(false) },
                    Step::Click { id: Some(go_id), target: None, x: None, y: None, button: None, clicks: None },
                ],
                dir.path(),
                Some(&ViewOptions::default()),
            )
            .await
            .unwrap();
        assert!(act.ok, "act failed: {:?}", act.error);
        assert_eq!(act.completed, 2);
        let v2 = act.view.unwrap();
        assert!(v2.text.contains("SUBMIT:Nova V2 指针引擎"), "text={}", v2.text);
        assert!(v2.cursor.is_some(), "virtual cursor position must be reported");
        let state_v2 = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_v2["value"], "visible|1", "cursor must stay continuously visible after act & screenshot: {state_v2}");

        // Navigating during an active session must immediately restore the cursor on the new document.
        client.goto(&tab.tag, &format!("http://127.0.0.1:{port}/?page=2")).await.unwrap();
        let state_nav = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_nav["value"], "visible|1", "cursor must restore automatically after navigation: {state_nav}");

        // Session ends -> cursor fades out and cleanly unmounts with zero DOM residue.
        client.dismiss_cursor(None).await;
        tokio::time::sleep(Duration::from_millis(320)).await;
        let state_end = client.eval(&tab.tag, cursor_check, false).await.unwrap();
        assert_eq!(state_end["value"], "missing", "cursor must unmount cleanly on session end: {state_end}");

        // Render annotated SoM screenshot using annotate.rs
        let boxes: Vec<SomBox> = v2.items.iter().filter_map(|i| {
            let r = i["rect"].as_array()?;
            Some(SomBox { id: i["id"].as_u64()? as u32, rect: [r[0].as_f64()?, r[1].as_f64()?, r[2].as_f64()?, r[3].as_f64()?] })
        }).collect();
        let out_shot = std::env::var_os("NOVA_E2E_SHOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.path().join("annotated"));
        let map = process_screenshot(v2.screenshot_b64.as_deref().unwrap(), (v2.viewport[0], v2.viewport[1]), None, &boxes, true, &out_shot).unwrap();
        assert_eq!(map.pixel_width as f64, v2.viewport[0]);
        assert_eq!(map.pixel_height as f64, v2.viewport[1]);
        assert!(map.path.exists());

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[tokio::test]
    async fn real_headless_chrome_accuracy_select_sr_only_and_nested_controls() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Accuracy E2E</title>
<style>
body{margin:0;font-family:system-ui,sans-serif;padding:80px 24px 900px}
header{position:fixed;top:0;left:0;right:0;height:60px;background:#0f172a;color:#fff;z-index:50;display:flex;align-items:center;padding:0 20px}
.sr-only{position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0}
.tag{display:inline-flex;align-items:center;gap:8px;padding:6px 12px;background:#e2e8f0;border-radius:6px;cursor:pointer}
.tag .x{background:#ef4444;color:#fff;border:0;border-radius:4px;cursor:pointer;padding:2px 6px}
</style>
<header>Sticky Header</header>
<div tabindex="0" id="card">
  <div id="inner-btn" style="cursor:pointer;display:inline-block;padding:8px 14px;background:#4f46e5;color:#fff">打开设置</div>
</div>
<label class="sr-wrap" style="display:inline-flex;align-items:center;gap:8px;margin-top:12px;cursor:pointer">
  <input id="agree" type="checkbox" class="sr-only"><span>同意条款</span>
</label>
<div style="margin-top:12px">
  <select id="city"><option value="bj">北京</option><option value="sh">上海</option><option value="sz">深圳</option></select>
</div>
<div style="margin-top:12px">
  <div id="chip" role="button" class="tag"><span>Filter</span><button id="chip-x" class="x">×</button></div>
</div>
<button id="sticky-victim" style="margin-top:20px">底部按钮</button>
<input id="draft" aria-label="Draft"><input id="other" value="keep" aria-label="Other">
<div id="out" style="margin-top:16px"></div>
<script>
const out=document.getElementById('out');
document.getElementById('inner-btn').onclick=()=>out.textContent='CARD_CLICK';
document.getElementById('agree').onchange=e=>out.textContent='AGREE:'+e.target.checked;
document.getElementById('city').onchange=e=>out.textContent='CITY:'+e.target.value;
document.getElementById('chip').onclick=()=>out.textContent='CHIP_BODY';
document.getElementById('chip-x').onclick=e=>{e.stopPropagation();out.textContent='CHIP_X';};
document.getElementById('sticky-victim').onclick=()=>out.textContent='VICTIM';
document.body.dataset.enters='0';
document.addEventListener('keydown',e=>{if(e.key==='Enter') document.body.dataset.enters++});
const other=document.getElementById('other');
document.getElementById('draft').oninput=e=>{
  if(e.target.value==='redirect') other.focus();
  if(e.target.value==='late') setTimeout(()=>other.focus(),30);
  if(e.target.value==='truncated') e.target.value='trunc';
};
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--window-size=1280,800")
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let view = client.view(&tab.tag, &ViewOptions::default()).await.unwrap();

        let inner_id = view.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("打开设置")).expect("inner button inside tabindex=0")["id"].as_u64().unwrap() as u32;
        let agree_id = view.items.iter().find(|i| i["role"] == "checkbox").expect("sr-only checkbox via label")["id"].as_u64().unwrap() as u32;
        let city_item = view.items.iter().find(|i| i["role"] == "select").expect("select control");
        let city_id = city_item["id"].as_u64().unwrap() as u32;
        assert!(city_item["opts"].as_array().is_some_and(|o| o.iter().any(|v| v == "上海")));
        let chip_id = view.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("Filter")).expect("chip")["id"].as_u64().unwrap() as u32;
        let victim_id = view.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("底部按钮")).expect("victim")["id"].as_u64().unwrap() as u32;

        // 1. Click inner button inside tabindex=0, toggle sr-only checkbox, select <select> option, and click chip avoiding nested x
        let act1 = client.act(
            &tab.tag,
            &[
                Step::Click { id: Some(inner_id), target: None, x: None, y: None, button: None, clicks: None },
                Step::Click { id: Some(agree_id), target: None, x: None, y: None, button: None, clicks: None },
                Step::Type { text: "上海".into(), id: Some(city_id), target: None, x: None, y: None, clear: None, submit: None },
                Step::Click { id: Some(chip_id), target: None, x: None, y: None, button: None, clicks: None },
            ],
            dir.path(),
            Some(&ViewOptions::default()),
        ).await.unwrap();
        assert!(act1.ok, "act1 failed: {:?}", act1.error);
        assert!(act1.view.as_ref().unwrap().text.contains("CHIP_BODY"), "nested × button must be avoided: {}", act1.view.as_ref().unwrap().text);

        // 2. Scroll victim underneath fixed sticky header, then resolve & click it (resolve must auto-scroll it clear of header!)
        client.eval(&tab.tag, "document.getElementById('sticky-victim').scrollIntoView({block:'start'});window.scrollBy(0,-10);", false).await.unwrap();
        let act2 = client.act(
            &tab.tag,
            &[Step::Click { id: Some(victim_id), target: None, x: None, y: None, button: None, clicks: None }],
            dir.path(),
            Some(&ViewOptions::default()),
        ).await.unwrap();
        assert!(act2.ok, "act2 failed: {:?}", act2.error);
        assert!(act2.view.as_ref().unwrap().text.contains("VICTIM"), "sticky-header auto-scroll must uncover target: {}", act2.view.as_ref().unwrap().text);

        // Exercise actual key dispatch: both submit and a separate Enter must respect readback.
        let draft_id = view.items.iter().find(|i| i["name"] == "Draft").expect("draft input")["id"].as_u64().unwrap() as u32;
        for (text, submit, expected) in [("redirect", true, false), ("truncated", true, false),
            ("truncated", false, false), ("late", false, false), ("complete", true, true)]
        {
            let mut steps = vec![Step::Type {
                text: text.into(), id: Some(draft_id), target: None, x: None, y: None,
                clear: Some(true), submit: Some(submit),
            }];
            if !submit {
                steps.push(Step::Wait { ms: 100 });
                steps.push(Step::Press { key: "Enter".into() });
            }
            let act = client.act(&tab.tag, &steps, dir.path(), None).await.unwrap();
            assert_eq!(act.ok, expected, "case {text}: {:?}", act.error);
            let status = if expected { "matched" } else { "unconfirmed" };
            assert_eq!(act.action_receipts[0]["inputVerification"], status);
            let page = client.eval(&tab.tag, "[Number(document.body.dataset.enters),document.getElementById('other').value]", false).await.unwrap();
            assert_eq!(page["value"], json!([u32::from(expected), "keep"]), "case {text}");
        }

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[tokio::test]
    async fn real_headless_chrome_dialogs_guardrails_date_and_shadow_upload() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Guardrails E2E</title>
<style>body{margin:0;padding:24px 24px 1200px;font-family:system-ui,sans-serif}</style>
<fieldset disabled><button id="fs-btn">禁区按钮</button></fieldset>
<input id="ro" value="fixed" readonly style="display:block;margin-top:8px">
<input id="dt" type="date" style="display:block;margin-top:8px">
<div id="ce" contenteditable="true" style="margin-top:8px;border:1px solid #ccc;padding:6px;min-height:24px">old rich text</div>
<button id="dlg-btn" style="margin-top:8px">触发确认框</button>
<div id="shadow-host" style="margin-top:8px"></div>
<div id="out" style="margin-top:8px">idle</div>
<script>
const out = document.getElementById('out');
document.getElementById('dlg-btn').onclick = () => {
  const ok = confirm('确认继续吗？');
  out.textContent = 'DLG:' + ok;
};
const host = document.getElementById('shadow-host');
const sr = host.attachShadow({ mode: 'open' });
const fi = document.createElement('input');
fi.type = 'file';
fi.id = 'sh-file';
fi.onchange = () => { out.textContent = 'FILE:' + (fi.files?.[0]?.name || ''); };
sr.appendChild(fi);
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let upload_path = dir.path().join("sample.txt");
        std::fs::write(&upload_path, b"hello upload").unwrap();

        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--window-size=1280,800")
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let v1 = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();

        let fs_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("禁区按钮")).expect("fieldset disabled btn")["id"].as_u64().unwrap() as u32;
        let ro_id = v1.items.iter().find(|i| i["val"].as_str() == Some("fixed")).expect("readonly input")["id"].as_u64().unwrap() as u32;
        let dt_id = v1.items.iter().find(|i| i["role"] == "input" && i["id"].as_u64() != Some(ro_id as u64)).expect("date input")["id"].as_u64().unwrap() as u32;
        let ce_id = v1.items.iter().find(|i| i["val"].as_str().unwrap_or("").contains("old rich")).expect("contenteditable")["id"].as_u64().unwrap() as u32;
        let dlg_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("触发确认框")).expect("dialog btn")["id"].as_u64().unwrap() as u32;

        // 1. fieldset:disabled & readonly must be refused
        let r_fs = client.act(&tab.tag, &[Step::Click { id: Some(fs_id), target: None, x: None, y: None, button: None, clicks: None }], dir.path(), None).await.unwrap();
        assert!(!r_fs.ok && r_fs.error.as_deref().unwrap_or("").contains("disabled"), "fieldset disabled refused: {:?}", r_fs.error);

        let r_ro = client.act(&tab.tag, &[Step::Type { text: "hack".into(), id: Some(ro_id), target: None, x: None, y: None, clear: Some(true), submit: Some(false) }], dir.path(), None).await.unwrap();
        assert!(!r_ro.ok && r_ro.error.as_deref().unwrap_or("").contains("readonly"), "readonly refused: {:?}", r_ro.error);

        // 2. date input + contenteditable clear & type + Shadow DOM upload without selector!
        let r_form = client.act(
            &tab.tag,
            &[
                Step::Type { text: "2026-06-15".into(), id: Some(dt_id), target: None, x: None, y: None, clear: Some(true), submit: Some(false) },
                Step::Type { text: "clean text".into(), id: Some(ce_id), target: None, x: None, y: None, clear: Some(true), submit: Some(false) },
                Step::Upload { selector: None, id: None, target: None, files: vec!["sample.txt".into()] },
            ],
            dir.path(),
            Some(&ViewOptions { screenshot: false, ..Default::default() }),
        ).await.unwrap();
        assert!(r_form.ok, "form+upload failed: {:?}", r_form.error);
        let v_form = r_form.view.unwrap();
        assert!(v_form.text.contains("FILE:sample.txt"), "shadow upload must fire onchange: {}", v_form.text);
        let dt_val = client.eval(&tab.tag, "document.getElementById('dt').value", false).await.unwrap();
        assert_eq!(dt_val["value"], "2026-06-15");
        let ce_val = client.eval(&tab.tag, "document.getElementById('ce').innerText.trim()", false).await.unwrap();
        assert_eq!(ce_val["value"], "clean text");

        // 3. Stale coordinate guard after scroll
        client.eval(&tab.tag, "window.scrollTo(0, 400)", false).await.unwrap();
        let expect = json!({"url": v1.url, "scrollY": 0.0});
        let r_stale = client.act_with_options(
            &tab.tag,
            &[Step::Click { id: None, target: None, x: Some(100.0), y: Some(100.0), button: None, clicks: None }],
            dir.path(),
            None,
            Some(&expect),
            None,
        ).await.unwrap();
        assert!(!r_stale.ok && r_stale.error.as_deref().unwrap_or("").contains("已滚动"), "stale scroll refused: {:?}", r_stale.error);
        client.eval(&tab.tag, "window.scrollTo(0, 0)", false).await.unwrap();

        // 4. Native JS confirm dialog: view reports dialog without hanging, op=dialog accepts it!
        let _ = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        let r_open_dlg = client.act(
            &tab.tag,
            &[Step::Click { id: Some(dlg_id), target: None, x: None, y: None, button: None, clicks: None }],
            dir.path(),
            Some(&ViewOptions { screenshot: false, ..Default::default() }),
        ).await.unwrap();
        assert!(r_open_dlg.dialog.is_some(), "confirm dialog must be captured without hanging");
        let r_accept = client.act(
            &tab.tag,
            &[Step::Dialog { accept: Some(true), prompt_text: None }],
            dir.path(),
            Some(&ViewOptions { screenshot: false, ..Default::default() }),
        ).await.unwrap();
        assert!(r_accept.ok, "dialog accept failed: {:?}", r_accept.error);
        assert!(r_accept.dialog.is_none());
        assert!(r_accept.view.unwrap().text.contains("DLG:true"));

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[tokio::test]
    async fn real_headless_chrome_wave_abc_wait_until_expect_collect_list_chained_dialog_and_iframe_eval() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>Wave ABC E2E</title>
<style>
body{margin:0;padding:16px;font-family:system-ui,sans-serif}
#list{height:120px;overflow-y:auto;border:1px solid #cbd5e1;padding:6px;margin-top:8px}
.row{height:40px;line-height:40px;border-bottom:1px solid #eee}
iframe{width:360px;height:80px;border:1px solid #94a3b8;margin-top:8px}
</style>
<button id="async-btn">触发异步</button>
<button id="chain-dlg">双弹窗</button>
<div id="status">waiting</div>
<div id="list"></div>
<iframe id="child" srcdoc="<!doctype html><body><div id='sub-val'>IFRAME_SECRET_99</div><button id='sub-btn'>子框按钮</button></body>"></iframe>
<script>
const list = document.getElementById('list');
for (let i = 1; i <= 15; i++) {
  const d = document.createElement('div');
  d.className = 'row';
  d.textContent = 'Row #' + i;
  list.appendChild(d);
}
document.getElementById('async-btn').onclick = () => {
  setTimeout(() => { document.getElementById('status').textContent = 'ASYNC_DONE_OK'; }, 180);
};
document.getElementById('chain-dlg').onclick = () => {
  alert('First Alert');
  const ok = confirm('Second Confirm');
  document.getElementById('status').textContent = 'CHAIN:' + ok;
};
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let v1 = client.view(&tab.tag, &ViewOptions::default()).await.unwrap();
        assert!(!v1.frames.is_empty(), "subframe must be summarized in view.frames");

        let async_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("触发异步")).unwrap()["id"].as_u64().unwrap() as u32;
        let chain_id = v1.items.iter().find(|i| i["name"].as_str().unwrap_or("").contains("双弹窗")).unwrap()["id"].as_u64().unwrap() as u32;
        let sub_frame_id = v1.frames[0]["frameId"].as_str().unwrap().to_string();

        // 1. Cross-frame browser_eval via frameId!
        let sub_eval = client
            .eval_with_options(&tab.tag, "document.getElementById('sub-val').textContent", Some(&sub_frame_id), None, false, None)
            .await
            .unwrap();
        assert_eq!(sub_eval["ok"], true);
        assert_eq!(sub_eval["value"], "IFRAME_SECRET_99");

        // 2. click + wait_until + expect + collect_list in one atomic batch!
        let batch = client
            .act(
                &tab.tag,
                &[
                    Step::Click { id: Some(async_id), target: None, x: None, y: None, button: None, clicks: None },
                    Step::WaitUntil {
                        selector: None,
                        text: Some("ASYNC_DONE_OK".into()),
                        gone_text: None,
                        url_contains: None,
                        network_idle: None,
                        timeout_ms: Some(5000),
                    },
                    Step::Expect {
                        selector: Some("#status".into()),
                        text: Some("ASYNC_DONE_OK".into()),
                        gone_text: None,
                        url_contains: None,
                        id: None,
                        target: None,
                        value: None,
                    },
                    Step::CollectList {
                        id: None,
                        container_selector: Some("#list".into()),
                        item_selector: Some(".row".into()),
                        max_items: Some(50),
                        max_scrolls: Some(10),
                        scroll_step: Some(100),
                    },
                ],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(batch.ok, "batch failed: {:?}", batch.error);
        assert_eq!(batch.verified, Some(true));
        let collected = batch.collected.as_ref().expect("collected list");
        assert!(collected["totalCollected"].as_u64().unwrap_or(0) >= 15, "collected={collected}");

        // 3. Chained double dialog + eval dialog guard (never hangs 6s)!
        let r_d1 = client
            .act(&tab.tag, &[Step::Click { id: Some(chain_id), target: None, x: None, y: None, button: None, clicks: None }], dir.path(), Some(&ViewOptions { screenshot: false, ..Default::default() }))
            .await
            .unwrap();
        assert!(r_d1.dialog.is_some(), "first alert must be captured");
        let t_eval = Instant::now();
        let guarded = client.eval_with_options(&tab.tag, "1+1", None, None, false, None).await.unwrap();
        assert_eq!(guarded["ok"], false, "eval must refuse while dialog open");
        assert!(t_eval.elapsed() < Duration::from_secs(2), "eval dialog guard must return immediately");

        // Handle first alert -> chained confirm opens immediately and MUST NOT be cleared!
        let r_d2 = client
            .act(&tab.tag, &[Step::Dialog { accept: Some(true), prompt_text: None }], dir.path(), Some(&ViewOptions { screenshot: false, ..Default::default() }))
            .await
            .unwrap();
        assert!(r_d2.dialog.is_some(), "second chained confirm dialog must remain tracked: {r_d2:?}");
        let r_d3 = client
            .act(&tab.tag, &[Step::Dialog { accept: Some(true), prompt_text: None }], dir.path(), Some(&ViewOptions { screenshot: false, ..Default::default() }))
            .await
            .unwrap();
        assert!(r_d3.ok && r_d3.dialog.is_none());
        assert!(r_d3.view.unwrap().text.contains("CHAIN:true"));

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[test]
    fn headless_download_filename_sanitization_and_extension_preservation() {
        let dir = tempfile::tempdir().unwrap();
        let guid = "89ab12cd-0001-4000-8000-abcdef123456";
        std::fs::write(dir.path().join(guid), b"xlsx-bytes").unwrap();
        let renamed = finalize_headless_download_path(dir.path(), guid, "../Q4:Report*Final.xlsx").expect("renamed");
        assert_eq!(renamed.file_name().unwrap().to_str().unwrap(), "Q4_Report_Final.xlsx");
        assert!(renamed.is_file());

        // Duplicate filename gets disambiguated while keeping .xlsx extension!
        let guid2 = "99ff00aa-0002-4000-8000-abcdef123456";
        std::fs::write(dir.path().join(guid2), b"xlsx-bytes-2").unwrap();
        let renamed2 = finalize_headless_download_path(dir.path(), guid2, "Q4_Report_Final.xlsx").expect("renamed2");
        assert_eq!(renamed2.extension().unwrap().to_str().unwrap(), "xlsx");
        assert_ne!(renamed, renamed2);
    }

    #[tokio::test]
    async fn real_headless_chrome_r3_drag_combobox_portal_monotonic_som_and_canvas_tsv() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>R3 E2E</title>
<style>
body{margin:0;padding:16px;font-family:system-ui,sans-serif}
.row{display:flex;gap:16px;align-items:center;margin-bottom:12px}
#src-card{width:110px;height:44px;background:#4f46e5;color:#fff;display:flex;align-items:center;justify-content:center;border-radius:8px;cursor:grab}
#dst-zone{width:150px;height:56px;border:2px dashed #64748b;display:flex;align-items:center;justify-content:center;border-radius:8px}
#kan-item{width:110px;height:40px;background:#0ea5e9;color:#fff;display:flex;align-items:center;justify-content:center;border-radius:8px;user-select:none;cursor:grab}
#combo{display:inline-flex;border:1px solid #94a3b8;padding:4px 8px;border-radius:6px}
#combo input{border:0;outline:0}
table td{padding:1px 3px;font-size:10px}
</style>
<div class="row">
  <div id="src-card" draggable="true">Task-42</div>
  <div id="dst-zone">Drop Here</div>
  <div id="kan-item">Kanban-1</div>
  <button id="heal-btn" data-testid="save-order">保存订单</button>
</div>
<div class="row">
  <div id="combo" role="combobox" aria-label="CitySelector"><input id="combo-inp" placeholder="Type city" /></div>
  <button id="open-portal">Open City Portal</button>
</div>
<canvas id="grid" width="240" height="80" tabindex="0" style="border:1px solid #333"></canvas>
<div id="log">init</div>
<table id="big-table"><tbody></tbody></table>
<script>
const tb = document.querySelector('#big-table tbody');
for (let r = 0; r < 420; r++) {
  const tr = document.createElement('tr');
  tr.innerHTML = '<td>A'+r+'</td><td>B'+r+'</td><td>C'+r+'</td><td>D'+r+'</td><td>E'+r+'</td><td>F'+r+'</td>';
  tb.appendChild(tr);
}
const log = document.getElementById('log');
const state = { html5Drop: '', pointerMoves: 0, pointerUpAt: 0, city: '', saved: 0 };
const updateLog = () => { log.textContent = JSON.stringify(state); };

document.getElementById('src-card').addEventListener('dragstart', e => {
  e.dataTransfer.setData('application/x-nova', 'PAYLOAD_42');
});
const dz = document.getElementById('dst-zone');
dz.addEventListener('dragover', e => e.preventDefault());
dz.addEventListener('drop', e => {
  e.preventDefault();
  state.html5Drop = e.dataTransfer.getData('application/x-nova');
  updateLog();
});

let draggingKan = false;
document.getElementById('kan-item').addEventListener('pointerdown', () => { draggingKan = true; state.pointerMoves = 0; });
window.addEventListener('pointermove', e => { if (draggingKan && e.buttons === 1) state.pointerMoves++; });
window.addEventListener('pointerup', e => { if (draggingKan) { draggingKan = false; state.pointerUpAt = Math.round(e.clientX); updateLog(); } });

document.getElementById('open-portal').addEventListener('click', () => {
  const portal = document.createElement('div');
  portal.setAttribute('role', 'listbox');
  portal.style.cssText = 'position:fixed;top:110px;left:220px;width:180px;background:#fff;border:1px solid #333;box-shadow:0 8px 20px rgba(0,0,0,.2);padding:8px;z-index:9999';
  portal.innerHTML = '<div role="option" style="padding:6px;cursor:pointer" id="opt-tokyo">Tokyo</div>';
  portal.querySelector('#opt-tokyo').onclick = () => { state.city = 'Tokyo'; portal.remove(); updateLog(); };
  document.body.appendChild(portal);
});

const cv = document.getElementById('grid');
cv.addEventListener('copy', e => {
  e.preventDefault();
  e.clipboardData.setData('text/plain', 'SKU\tQty\nNV-9\t300');
});
updateLog();
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let v1 = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        let heal_id = v1.items.iter().find(|i| i["name"] == "保存订单").unwrap()["id"].as_u64().unwrap() as u32;
        let combo_id = v1.items.iter().find(|i| i["role"] == "combobox").unwrap()["id"].as_u64().unwrap() as u32;
        let portal_btn_id = v1.items.iter().find(|i| i["name"] == "Open City Portal").unwrap()["id"].as_u64().unwrap() as u32;
        let cv_item = v1.items.iter().find(|i| i.get("canvas").is_some()).unwrap();
        let cv_x = cv_item["x"].as_f64().unwrap();
        let cv_y = cv_item["y"].as_f64().unwrap();

        // 1. Monotonic SoM ID persistence: second observe() on same document MUST keep identical IDs!
        let v2 = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        let heal_id_2 = v2.items.iter().find(|i| i["name"] == "保存订单").unwrap()["id"].as_u64().unwrap() as u32;
        assert_eq!(heal_id, heal_id_2, "WeakMap monotonic SoM IDs must stay stable across observe() turns");

        // 2. Replace #heal-btn DOM node (simulating React re-render) -> 160px auto-heal resolves old [heal_id]!
        client.eval(&tab.tag, "(() => { const old = document.getElementById('heal-btn'); const fresh = document.createElement('button'); fresh.id = 'heal-btn'; fresh.setAttribute('data-testid', 'save-order'); fresh.textContent = '保存订单'; fresh.onclick = () => { window.__healed = true; }; old.replaceWith(fresh); })()", false).await.unwrap();
        let r_heal = client.act(
            &tab.tag,
            &[Step::Click { id: Some(heal_id), target: None, x: None, y: None, button: None, clicks: None }],
            dir.path(),
            None,
        ).await.unwrap();
        assert!(r_heal.ok, "160px auto-heal must click replaced button: {:?}", r_heal.error);
        let healed_ok = client.eval(&tab.tag, "Boolean(window.__healed)", false).await.unwrap();
        assert_eq!(healed_ok["value"], true);

        // 3. HTML5 Drag (x/y -> toX/toY), Pointer Sortable Drag, ARIA Combobox Type, Late-Bound Portal Option (>2500 table nodes!), & Canvas Ctrl+C TSV!
        let src_pt = client.eval(&tab.tag, "(() => { const r = document.getElementById('src-card').getBoundingClientRect(); return [r.left + r.width/2, r.top + r.height/2]; })()", false).await.unwrap();
        let dst_pt = client.eval(&tab.tag, "(() => { const r = document.getElementById('dst-zone').getBoundingClientRect(); return [r.left + r.width/2, r.top + r.height/2]; })()", false).await.unwrap();
        let kan_pt = client.eval(&tab.tag, "(() => { const r = document.getElementById('kan-item').getBoundingClientRect(); return [r.left + r.width/2, r.top + r.height/2]; })()", false).await.unwrap();
        let (sx, sy) = (src_pt["value"][0].as_f64().unwrap(), src_pt["value"][1].as_f64().unwrap());
        let (dx, dy) = (dst_pt["value"][0].as_f64().unwrap(), dst_pt["value"][1].as_f64().unwrap());
        let (kx, ky) = (kan_pt["value"][0].as_f64().unwrap(), kan_pt["value"][1].as_f64().unwrap());

        let r_r3 = client.act(
            &tab.tag,
            &[
                Step::Drag {
                    id: None, from_id: None, to_id: None, target: None,
                    x: Some(sx), y: Some(sy), x1: Some(sx), y1: Some(sy),
                    to_x: Some(dx), to_y: Some(dy), x2: Some(dx), y2: Some(dy),
                    mode: Some("auto".into()), duration_ms: Some(160),
                },
                Step::Drag {
                    id: None, from_id: None, to_id: None, target: None,
                    x: Some(kx), y: Some(ky), x1: Some(kx), y1: Some(ky),
                    to_x: Some(kx + 180.0), to_y: Some(ky), x2: Some(kx + 180.0), y2: Some(ky),
                    mode: Some("pointer".into()), duration_ms: Some(180),
                },
                Step::Type {
                    text: "Kyoto".into(), id: Some(combo_id), target: None,
                    x: None, y: None, clear: Some(true), submit: Some(false),
                },
                Step::Click { id: Some(portal_btn_id), target: None, x: None, y: None, button: None, clicks: None },
                Step::Click {
                    id: None,
                    target: Some(StepTarget { role: Some("option".into()), name: Some("Tokyo".into()), selector: None, exact: Some(true) }),
                    x: None, y: None, button: None, clicks: None,
                },
                Step::Click { id: None, target: None, x: Some(cv_x), y: Some(cv_y), button: None, clicks: None },
                Step::Press { key: "Ctrl+C".into() },
            ],
            dir.path(),
            Some(&ViewOptions { screenshot: false, ..Default::default() }),
        ).await.unwrap();
        assert!(r_r3.ok, "R3 mega-batch failed: {:?}", r_r3.error);
        let clip_tsv = r_r3.clipboard.as_ref().expect("Ctrl+C TSV clipboard")["text"].as_str().unwrap();
        assert_eq!(clip_tsv, "SKU\tQty\nNV-9\t300");

        let combo_val = client.eval(&tab.tag, "document.getElementById('combo-inp').value", false).await.unwrap();
        assert_eq!(combo_val["value"], "Kyoto", "ARIA combobox down-drill must type into inner <input>");

        let log_json: Value = serde_json::from_str(
            client.eval(&tab.tag, "document.getElementById('log').textContent", false).await.unwrap()["value"].as_str().unwrap()
        ).unwrap();
        assert_eq!(log_json["html5Drop"], "PAYLOAD_42", "HTML5 drag must preserve custom DataTransfer MIME payload");
        assert!(log_json["pointerMoves"].as_u64().unwrap_or(0) >= 8, "pointer drag must emit eased multi-step trajectory: {log_json}");
        assert_eq!(log_json["city"], "Tokyo", "late-bound mid-batch target must click portal option appended after 2520 table nodes");

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[tokio::test]
    async fn trailing_wait_causal_absorption_click_type_coalescing_and_gpu_cursor() {
        // 1. Pure unit checks for trailing_wait_start_index & same_pointer_target
        assert_eq!(
            trailing_wait_start_index(&[Step::Wait { ms: 500 }], true),
            None,
            "standalone wait must never be absorbed"
        );
        assert_eq!(
            trailing_wait_start_index(
                &[Step::Wait { ms: 300 }, Step::Wait { ms: 300 }],
                true,
            ),
            None,
            "pure waits without interactive step must never be absorbed"
        );
        assert_eq!(
            trailing_wait_start_index(
                &[
                    Step::Click { id: Some(1), target: None, x: None, y: None, button: None, clicks: None },
                    Step::Wait { ms: 1200 },
                ],
                false,
            ),
            None,
            "no-view act must preserve exact wait sleep"
        );
        assert_eq!(
            trailing_wait_start_index(
                &[
                    Step::Click { id: Some(1), target: None, x: None, y: None, button: None, clicks: None },
                    Step::Wait { ms: 1200 },
                ],
                true,
            ),
            Some(1)
        );

        let pt = Some(LastPointerTarget { is_click: true, id: Some(7), x: 200.0, y: 100.0, nav_seq: 3 });
        assert!(same_pointer_target(pt, false, 3, Some(7), Some((200.0, 100.0))));
        assert!(same_pointer_target(pt, false, 3, None, Some((202.5, 101.5))));
        assert!(!same_pointer_target(pt, false, 3, None, Some((210.0, 100.0))));
        assert!(!same_pointer_target(pt, false, 4, Some(7), Some((200.0, 100.0))), "navigation seq bump invalidates pointer target");
        assert!(!same_pointer_target(pt, true, 3, Some(7), Some((200.0, 100.0))), "loading invalidates pointer target");

        // 2. Real Headless Chrome E2E check for causal wait absorption, [Click, Type] 1-click continuity, and GPU cursor!
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>Fast Fluid E2E</title>
<body style="margin:24px;font-family:sans-serif">
  <input id="inp" placeholder="SearchBox" />
  <button id="go">RunAsync</button>
  <div id="out">idle</div>
  <script>
    const inp = document.getElementById('inp');
    inp.dataset.clicks = '0';
    inp.addEventListener('click', () => { inp.dataset.clicks = String(Number(inp.dataset.clicks) + 1); });
    document.getElementById('go').addEventListener('click', () => {
      setTimeout(() => { document.getElementById('out').textContent = 'SETTLED_FAST'; }, 55);
    });
  </script>
</body></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();
        let v1 = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        let inp_id = v1.items.iter().find(|i| i["name"] == "SearchBox").unwrap()["id"].as_u64().unwrap() as u32;
        let go_id = v1.items.iter().find(|i| i["name"] == "RunAsync").unwrap()["id"].as_u64().unwrap() as u32;

        // A. [Click(inp_id), Type(inp_id, "fluid"), Click(go_id), Wait(1500)] ->
        //    1) inp receives ONLY 1 click (not 2!),
        //    2) trailing Wait(1500) settles causally in ~120-450ms (< 800ms, never burning 1500ms!),
        //    3) observed text already contains "SETTLED_FAST"!
        let t0 = Instant::now();
        let res = client
            .act(
                &tab.tag,
                &[
                    Step::Click { id: Some(inp_id), target: None, x: None, y: None, button: None, clicks: None },
                    Step::Type {
                        text: "fluid".into(),
                        id: Some(inp_id),
                        target: None,
                        x: None,
                        y: None,
                        clear: Some(true),
                        submit: Some(false),
                    },
                    Step::Click { id: Some(go_id), target: None, x: None, y: None, button: None, clicks: None },
                    Step::Wait { ms: 1500 },
                ],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        let elapsed = t0.elapsed();
        assert!(res.ok, "act failed: {:?}", res.error);
        assert!(elapsed < Duration::from_millis(850), "trailing Wait(1500) must absorb causally (<850ms), took {elapsed:?}");
        assert!(res.view.as_ref().unwrap().text.contains("SETTLED_FAST"), "view text must reflect settled DOM");

        let clicks = client
            .eval(&tab.tag, "Number(document.getElementById('inp').dataset.clicks || 0)", false)
            .await
            .unwrap()["value"]
            .as_u64()
            .unwrap();
        assert_eq!(clicks, 1, "[Click(id), Type(id)] must NOT double-click the focused input");
        let typed = client.eval(&tab.tag, "document.getElementById('inp').value", false).await.unwrap();
        assert_eq!(typed["value"], "fluid");

        // B. Standalone [Wait(240)] preserves exact sleep duration!
        let t_wait = Instant::now();
        let r_wait = client
            .act(
                &tab.tag,
                &[Step::Wait { ms: 240 }],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r_wait.ok);
        assert!(t_wait.elapsed() >= Duration::from_millis(220), "standalone Wait(240) must sleep >= 220ms");

        // C. Verify #__nova-cursor-host top-layer popover is mounted and virtual cursor tracks live coordinates
        let host_check = client
            .eval(&tab.tag, "(() => { const h = document.getElementById('__nova-cursor-host'); const p = globalThis.__novaBrowser?.cursor?.pos?.(); return Boolean(h && h.getAttribute('popover') === 'manual' && Array.isArray(p) && p.length === 2); })()", false)
            .await
            .unwrap();
        assert_eq!(host_check["value"], true);

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[tokio::test]
    async fn real_headless_chrome_overlay_ranking_dismiss_closepoint_fadeout_and_wait_until_two_phase() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let html = r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>Overlay & WaitUntil E2E</title>
<style>
body{margin:0;padding:24px;font-family:system-ui,sans-serif;background:#f8fafc}
main{min-height:680px;background:#f8fafc}
#tip{position:fixed;left:80px;top:180px;width:450px;height:96px;background:#111827;color:#fff;border-radius:8px;padding:12px 36px 12px 14px;box-sizing:border-box;z-index:1070;box-shadow:0 8px 24px rgba(0,0,0,.28)}
#tip-close{position:absolute;top:8px;right:8px;width:22px;height:22px;border:0;background:transparent;color:#fff;font-size:16px;cursor:pointer;line-height:22px}
#sort-menu{position:absolute;left:600px;top:140px;width:209px;height:110px;margin:0;padding:6px 0;list-style:none;background:#fff;border:1px solid #cbd5e1;border-radius:8px;box-shadow:0 8px 24px rgba(0,0,0,.15);z-index:1050;box-sizing:border-box}
#sort-menu li{padding:6px 12px;cursor:pointer;font-size:13px}
#compact-menu{display:none;position:absolute;left:320px;top:160px;width:70px;height:72px;margin:0;padding:4px 0;list-style:none;background:#fff;border:1px solid #cbd5e1;border-radius:6px;box-shadow:0 4px 12px rgba(0,0,0,.15);z-index:1050;box-sizing:border-box}
#compact-menu li{padding:6px 10px;cursor:pointer;font-size:13px}
#fade-pop{display:none;position:fixed;left:280px;top:160px;width:360px;height:220px;background:#fff;border:1px solid #cbd5e1;border-radius:8px;box-shadow:0 8px 24px rgba(0,0,0,.16);z-index:1050;padding:12px;box-sizing:border-box;opacity:1;transition:opacity 290ms linear}
#fade-pop.closing{opacity:0}
#chip-pop{display:none;position:fixed;left:280px;top:160px;width:400px;height:240px;background:#fff;border:1px solid #cbd5e1;border-radius:8px;box-shadow:0 8px 24px rgba(0,0,0,.16);z-index:1050;padding:10px;box-sizing:border-box}
.chip-row{display:flex;justify-content:flex-end;gap:6px}
.chip{display:inline-flex;align-items:center;gap:4px;background:#e0f2fe;border-radius:12px;padding:2px 8px;font-size:12px;height:24px}
.chip button{border:0;background:transparent;cursor:pointer;width:16px;height:16px;padding:0}
#status{margin-top:8px;font-weight:600}
</style>
<main id="main">
  <div id="status">Loading</div>
</main>
<div id="tip">
  <div>It shows aggregated value below across selected filters.</div>
  <button id="tip-close" aria-label="Close">×</button>
</div>
<ul id="sort-menu">
  <li>Revenue ($)</li>
  <li>Downloads</li>
  <li>DAU</li>
</ul>
<ul id="compact-menu">
  <li>Day</li>
  <li>Month</li>
</ul>
<div id="fade-pop">
  <button id="fade-opt">Option A</button>
</div>
<div id="chip-pop">
  <div class="chip-row">
    <div class="chip"><span>United States</span><button id="chip-x" aria-label="Close">×</button></div>
  </div>
  <div style="margin-top:8px;display:flex;align-items:center">
    <input id="pop-search" placeholder="Search" style="flex:1;height:28px" />
    <span class="ant-input-clear-icon" aria-label="close-circle" style="cursor:pointer;width:18px;height:18px;text-align:center">×</span>
  </div>
</div>
<script>
document.getElementById('tip-close').addEventListener('click', () => {
  document.getElementById('tip').style.display = 'none';
});
// Fade-out popover ignores Escape, fades over ~290ms on outside click!
document.addEventListener('click', e => {
  const fp = document.getElementById('fade-pop');
  if (fp.style.display === 'block' && !fp.contains(e.target)) {
    fp.classList.add('closing');
    setTimeout(() => { fp.style.display = 'none'; fp.classList.remove('closing'); }, 300);
  }
});
</script></html>"#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let body = html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let tab = client.open_tab(&format!("http://127.0.0.1:{port}/")).await.unwrap();

        // 1. Multi-overlay ranking: smaller Sort By <ul> (209x110, z=1050) MUST beat larger passive tooltip (450x96, z=1070)!
        let v1 = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        let ov1 = v1.overlay.as_ref().expect("Sort By dropdown must be detected");
        assert_eq!(ov1["kind"], "popover");
        let ov1_w = ov1["rect"][2].as_f64().unwrap_or(0.0);
        assert!((ov1_w - 209.0).abs() <= 4.0, "expected Sort By 209px width, got ov1={ov1}");
        assert!(v1.items.iter().any(|i| i["inOverlay"] == true && i["name"] == "Revenue ($)"));

        // 2. Hide Sort By menu -> persistent ×-only tooltip ignores Escape & outside click -> Step-3 closePoint closes it!
        client.eval(&tab.tag, "document.getElementById('sort-menu').style.display='none'", false).await.unwrap();
        let r_tip = client
            .act(&tab.tag, &[Step::Dismiss], dir.path(), Some(&ViewOptions { screenshot: false, ..Default::default() }))
            .await
            .unwrap();
        assert!(r_tip.ok, "dismiss tip failed: {:?}", r_tip.error);
        assert_eq!(r_tip.dismissed, Some(true), "Step-3 closePoint must close persistent ×-only tooltip");
        assert!(r_tip.actions.iter().any(|a| a.contains("close button")), "actions={:?}", r_tip.actions);
        assert!(r_tip.view.as_ref().unwrap().overlay.is_none());

        // 3. Compact 2-item Day/Month dropdown (70x72) detected as kind:"popover" with [overlay] items!
        client.eval(&tab.tag, "document.getElementById('compact-menu').style.display='block'", false).await.unwrap();
        let v_compact = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        let ov_c = v_compact.overlay.as_ref().expect("compact 70x72 dropdown must be detected");
        assert_eq!(ov_c["kind"], "popover");
        assert!(v_compact.items.iter().any(|i| i["inOverlay"] == true && i["name"] == "Month"));
        client.eval(&tab.tag, "document.getElementById('compact-menu').style.display='none'", false).await.unwrap();

        // 4. Negative safety check: popover with top-right chip × and search input clear × MUST NOT expose closePoint!
        client.eval(&tab.tag, "document.getElementById('chip-pop').style.display='block'", false).await.unwrap();
        let chip_ov = client
            .eval_in_frame(
                &client.ensure_session(&tab.tag).await.unwrap(),
                &client.ensure_session(&tab.tag).await.unwrap(),
                &client.main_frame(&client.ensure_session(&tab.tag).await.unwrap()).unwrap(),
                "__novaBrowser.overlayState()",
            )
            .await
            .unwrap();
        assert_eq!(chip_ov["open"], true);
        assert!(chip_ov.get("closePoint").is_none() || chip_ov["closePoint"].is_null(), "chip/input × must NEVER become closePoint: {chip_ov}");
        client.eval(&tab.tag, "document.getElementById('chip-pop').style.display='none'", false).await.unwrap();

        // 5. 290ms CSS opacity fade-out popover -> opacity crosses 0.5 at ~145ms (within 240ms poll + settle reconcile)!
        client.eval(&tab.tag, "document.getElementById('fade-pop').style.display='block'", false).await.unwrap();
        let r_fade = client
            .act(&tab.tag, &[Step::Dismiss], dir.path(), Some(&ViewOptions { screenshot: false, ..Default::default() }))
            .await
            .unwrap();
        assert!(r_fade.ok);
        assert_eq!(r_fade.dismissed, Some(true), "290ms fade-out must resolve dismissed:true inside 240ms poll / settle window");

        // 6. wait_until contradiction { text: "Loading", goneText: "Loading", timeoutMs: 15000 }
        //    (a) Loading disappears after 120ms -> two-phase finishes fast (< 1.5s, NOT 15s timeout)!
        client.eval(&tab.tag, "setTimeout(() => { document.getElementById('status').textContent = 'Data Ready'; }, 120)", false).await.unwrap();
        let t_w1 = Instant::now();
        let r_w1 = client
            .act(
                &tab.tag,
                &[Step::WaitUntil {
                    selector: None,
                    text: Some("Loading".into()),
                    gone_text: Some("Loading".into()),
                    url_contains: None,
                    network_idle: None,
                    timeout_ms: Some(15_000),
                }],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r_w1.ok, "two-phase wait_until failed: {:?}", r_w1.error);
        assert!(t_w1.elapsed() < Duration::from_millis(2000), "must not deadlock 15s, took {:?}", t_w1.elapsed());

        //    (b) Loading is ALREADY gone -> Phase 1 bounded <=600ms (non-fatal) -> Phase 2 completes immediately!
        let t_w2 = Instant::now();
        let r_w2 = client
            .act(
                &tab.tag,
                &[Step::WaitUntil {
                    selector: None,
                    text: Some("Loading".into()),
                    gone_text: Some("Loading".into()),
                    url_contains: None,
                    network_idle: None,
                    timeout_ms: Some(15_000),
                }],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r_w2.ok, "already-gone two-phase wait_until failed: {:?}", r_w2.error);
        assert!(t_w2.elapsed() < Duration::from_millis(2000), "already-gone must complete promptly, took {:?}", t_w2.elapsed());

        let _ = child.kill();
        let _ = child.wait();
        server.abort();
    }

    #[test]
    fn reconcile_trailing_dismiss_updates_log_and_flag_only_when_target_overlay_closed() {
        let initial_ov = json!({ "open": true, "kind": "popover", "rect": [300, 140, 420, 300] });
        let pending = PendingDismiss { action_idx: 1, initial_ov };

        // 1. Target popover finished unmounting before observe() -> reconciled to settled message + dismissed=true
        let mut actions = vec![
            "clicked [131] \"United States\"".to_string(),
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
        ];
        let mut dismissed = Some(false);
        assert!(reconcile_trailing_dismiss(Some(&pending), &mut actions, &mut dismissed, None));
        assert_eq!(actions[1], DISMISS_RECONCILED_LOG);
        assert_eq!(dismissed, Some(true));

        // 2. Target popover still open at same rect -> MUST remain dismissed: false!
        let mut actions_open = vec![
            "clicked [131] \"United States\"".to_string(),
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
        ];
        let mut dismissed_open = Some(false);
        let same_ov = json!({ "kind": "popover", "rect": [302, 140, 420, 300] });
        assert!(!reconcile_trailing_dismiss(Some(&pending), &mut actions_open, &mut dismissed_open, Some(&same_ov)));
        assert!(actions_open[1].contains("(dismissed: false)"));
        assert_eq!(dismissed_open, Some(false));

        // 3. Target popover closed and revealed an underlying passive tooltip (different kind/rect) -> reconciled!
        let mut actions_switched = vec![
            "clicked [131] \"United States\"".to_string(),
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
        ];
        let mut dismissed_switched = Some(false);
        let tip_ov = json!({ "kind": "tooltip", "rect": [958, 148, 450, 96] });
        assert!(reconcile_trailing_dismiss(Some(&pending), &mut actions_switched, &mut dismissed_switched, Some(&tip_ov)));
        assert_eq!(actions_switched[1], DISMISS_RECONCILED_LOG);
        assert_eq!(dismissed_switched, Some(true));
    }

    #[test]
    fn collect_hidden_ax_node_ids_propagates_hidden_and_hidden_root_without_dropping_disabled() {
        let nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" } }),
            json!({
                "nodeId": "2",
                "parentId": "1",
                "ignored": true,
                "properties": [{ "name": "hiddenRoot", "value": { "type": "boolean", "value": true } }]
            }),
            json!({ "nodeId": "3", "parentId": "2", "role": { "value": "radio" }, "name": { "value": "Excluding Store Fees" } }),
            json!({ "nodeId": "4", "parentId": "3", "role": { "value": "textbox" }, "name": { "value": "Select date" } }),
            json!({
                "nodeId": "5",
                "parentId": "1",
                "role": { "value": "button" },
                "properties": [{ "name": "hidden", "value": { "type": "boolean", "value": true } }]
            }),
            json!({
                "nodeId": "6",
                "parentId": "1",
                "role": { "value": "button" },
                "properties": [{ "name": "disabled", "value": { "type": "boolean", "value": true } }]
            }),
            // Cycle guard test
            json!({ "nodeId": "7", "parentId": "8", "role": { "value": "button" } }),
            json!({ "nodeId": "8", "parentId": "7", "role": { "value": "group" } }),
        ];
        let hidden = collect_hidden_ax_node_ids(&nodes);
        assert!(hidden.contains("2"));
        assert!(hidden.contains("3"), "child of hiddenRoot must be hidden");
        assert!(hidden.contains("4"), "grandchild of hiddenRoot must be hidden");
        assert!(hidden.contains("5"), "direct hidden node must be hidden");
        assert!(!hidden.contains("6"), "visible disabled button must not be dropped");
        assert!(!hidden.contains("7"), "cycle without hidden must terminate and stay visible");
    }

    #[test]
    fn filter_and_rank_network_entries_deprioritizes_query_only_and_204_beacons_with_fallbacks() {
        let api_chart = json!({ "requestId": "1", "method": "GET", "url": "https://api.example/v1/chart/downloads?month=2026-05", "type": "Fetch", "status": 200 });
        let opt_chart = json!({ "requestId": "2", "method": "OPTIONS", "url": "https://api.example/v1/chart/downloads", "type": "Preflight", "status": 204 });
        let del_chart_204 = json!({ "requestId": "3", "method": "DELETE", "url": "https://api.example/v1/chart/42", "type": "Fetch", "status": 204 });
        let gql_query_200 = json!({ "requestId": "4", "method": "POST", "url": "https://api.example/graphql?op=chartSeries", "type": "Fetch", "status": 200 });
        let rum_204_a = json!({ "requestId": "5", "method": "POST", "url": "https://rum.example/collect?from=https%3A%2F%2Fapp.example%2Fdash%3Fchart_type%3Dbar", "type": "Ping", "status": 204 });
        let rum_204_b = json!({ "requestId": "6", "method": "GET", "url": "https://rum.example/t?ref=chart_type=bar", "type": "Fetch", "status": 204 });
        let real_other = json!({ "requestId": "7", "method": "GET", "url": "https://api.example/v1/downloads/top", "type": "XHR", "status": 200 });

        // 1. Base non-204 match beats query-only, 204 beacons, and OPTIONS preflights.
        let all = vec![&api_chart, &opt_chart, &del_chart_204, &gql_query_200, &rum_204_a, &rum_204_b, &real_other];
        let r1 = filter_and_rank_network_entries(&all, Some("chart"), None, 100);
        assert_eq!(r1["total"], 1);
        assert_eq!(r1["rawTotal"], 6);
        assert_eq!(r1["omittedQueryOnly"], 3);
        assert_eq!(r1["omittedBeacons"], 4);
        assert_eq!(r1["items"][0]["requestId"], "1");

        // 2. When no base non-204 match exists, non-204 query match still beats 204 RUM pings.
        let only_query = vec![&gql_query_200, &rum_204_a, &rum_204_b];
        let r2 = filter_and_rank_network_entries(&only_query, Some("chart"), None, 100);
        assert_eq!(r2["total"], 1);
        assert_eq!(r2["rawTotal"], 3);
        assert_eq!(r2["omittedBeacons"], 2);
        assert_eq!(r2["queryOnlyFallback"], true);
        assert_eq!(r2["items"][0]["requestId"], "4");

        // 3. Base 204 (e.g. REST DELETE) + non-204 query match both survive ahead of query-only 204 beacons (base first).
        let mid = vec![&gql_query_200, &del_chart_204, &rum_204_a, &opt_chart];
        let r3 = filter_and_rank_network_entries(&mid, Some("chart"), None, 1);
        assert_eq!(r3["total"], 2);
        assert_eq!(r3["items"].as_array().unwrap().len(), 1);
        assert_eq!(r3["items"][0]["requestId"], "3", "base-matched entry takes priority under tight limit");

        // 4. When ONLY query-only 204 beacons match, fall back so nothing is lost and attach non-beacon sampleUrls!
        let only_rum = vec![&real_other, &rum_204_a, &rum_204_b];
        let r4 = filter_and_rank_network_entries(&only_rum, Some("chart"), None, 100);
        assert_eq!(r4["total"], 2);
        assert_eq!(r4["queryOnlyFallback"], true);
        assert_eq!(r4["sampleUrls"], json!(["https://api.example/v1/downloads/top"]));

        // 5. Empty query preserves unfiltered entries verbatim.
        let r5 = filter_and_rank_network_entries(&only_rum, None, None, 100);
        assert_eq!(r5["total"], 3);
        assert!(r5.get("rawTotal").is_none());
    }

    #[test]
    fn strip_url_hash_strips_anchors_but_preserves_spa_hash_routes() {
        assert_eq!(strip_url_hash("https://example.com/page#"), "https://example.com/page");
        assert_eq!(strip_url_hash("https://example.com/page#section-2"), "https://example.com/page");
        assert_eq!(strip_url_hash("https://example.com/page"), "https://example.com/page");
        assert_eq!(strip_url_hash("https://example.com/#/list"), "https://example.com/#/list");
        assert_eq!(strip_url_hash("https://example.com/#!/home"), "https://example.com/#!/home");
        assert_eq!(strip_url_hash("https://example.com/#tab?a=1"), "https://example.com/#tab?a=1");
        assert_eq!(strip_url_hash("https://example.com/#view=grid"), "https://example.com/#view=grid");
    }

    #[test]
    fn manual_click_action_parses_and_defaults_button() {
        let a: ManualBrowserAction = serde_json::from_value(json!({
            "action": "click", "x": 10.0, "y": 20.5
        }))
        .unwrap();
        match a {
            ManualBrowserAction::Click { x, y, button, click_count } => {
                assert_eq!((x, y), (10.0, 20.5));
                assert!(button.is_none());
                assert!(click_count.is_none());
            }
            other => panic!("应为 click：{other:?}"),
        }
        // camelCase 字段名必须与前端一致，否则 double click 会丢掉次数。
        let b: ManualBrowserAction = serde_json::from_value(json!({
            "action": "click", "x": 1.0, "y": 2.0, "button": "right", "clickCount": 2
        }))
        .unwrap();
        assert!(matches!(b, ManualBrowserAction::Click { button: Some(ref b), click_count: Some(2), .. } if b == "right"));
    }

    #[test]
    fn manual_actions_parse_every_variant() {
        let cases = [
            (json!({"action": "pointer", "phase": "down", "x": 1.0, "y": 2.0}), "pointer"),
            (json!({"action": "scroll", "x": 1.0, "y": 2.0, "deltaY": 120}), "scroll"),
            (json!({"action": "scroll", "x": 1.0, "y": 2.0, "deltaX": -3, "deltaY": 4}), "scroll"),
            (json!({"action": "type", "text": "你好"}), "type"),
            (json!({"action": "press", "key": "Enter"}), "press"),
            (json!({"action": "goto", "url": "example.com"}), "goto"),
            (json!({"action": "back"}), "back"),
            (json!({"action": "forward"}), "forward"),
            (json!({"action": "reload"}), "reload"),
        ];
        for (value, tag) in cases {
            let action: ManualBrowserAction = serde_json::from_value(value.clone())
                .unwrap_or_else(|error| panic!("{tag} 无法反序列化（{error}）：{value}"));
            let matches_tag = matches!(
                (tag, &action),
                ("pointer", ManualBrowserAction::Pointer { .. })
                    | ("scroll", ManualBrowserAction::Scroll { .. })
                    | ("type", ManualBrowserAction::Type { .. })
                    | ("press", ManualBrowserAction::Press { .. })
                    | ("goto", ManualBrowserAction::Goto { .. })
                    | ("back", ManualBrowserAction::Back)
                    | ("forward", ManualBrowserAction::Forward)
                    | ("reload", ManualBrowserAction::Reload)
            );
            assert!(matches_tag, "{tag} 解析到了错误的变体：{action:?}");
        }
        // 未知动作必须报错，不能默默当成点击。
        assert!(serde_json::from_value::<ManualBrowserAction>(json!({"action": "hover"})).is_err());
    }

    #[test]
    fn manual_coordinates_clamp_to_viewport() {
        // 越界坐标要夹到视口内，否则 CDP 会把点击丢到页面外。
        assert_eq!(clamp_point(-5.0, -5.0, 1500.0, 760.0).unwrap(), (0.0, 0.0));
        assert_eq!(clamp_point(9999.0, 9999.0, 1500.0, 760.0).unwrap(), (1500.0, 760.0));
        assert_eq!(clamp_point(100.0, 200.0, 1500.0, 760.0).unwrap(), (100.0, 200.0));
        // NaN/无穷必须报错而不是静默变成 0。
        assert!(clamp_point(f64::NAN, 1.0, 1500.0, 760.0).is_err());
        assert!(clamp_point(1.0, f64::INFINITY, 1500.0, 760.0).is_err());
    }

    #[test]
    fn manual_scroll_amounts_clamp_and_reject_non_finite() {
        assert_eq!(clamp_scroll(None, 120.0).unwrap(), (0.0, 120.0));
        assert_eq!(clamp_scroll(Some(5000.0), -5000.0).unwrap(), (1600.0, -1600.0));
        assert!(clamp_scroll(Some(f64::NAN), 1.0).is_err());
        assert!(clamp_scroll(None, f64::NEG_INFINITY).is_err());
    }

    #[test]
    fn manual_drag_phase_values_are_the_documented_set() {
        // down/move/up 是前端唯一会发的三种；up 必须能被识别（否则页面侧会卡住按着）。
        for phase in ["down", "move", "up"] {
            let action: ManualBrowserAction =
                serde_json::from_value(json!({"action": "pointer", "phase": phase, "x": 0.0, "y": 0.0}))
                    .unwrap();
            assert!(matches!(action, ManualBrowserAction::Pointer { .. }));
        }
    }

    #[tokio::test]
    async fn real_headless_chrome_wait_until_discovers_dynamic_iframe_after_blank_shell() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let listener1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port1 = listener1.local_addr().unwrap().port();
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port2 = listener2.local_addr().unwrap().port();

        let shell_html = format!(
            r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>SPA Shell</title>
<body style="margin:0"><div id="root"></div>
<script>
window.__mountSameOrigin = () => setTimeout(() => {{
  const f = document.createElement('iframe');
  f.title = 'iframe-box';
  f.style.cssText = 'width:600px;height:200px;border:1px solid #ccc';
  f.src = '/pipeline';
  document.getElementById('root').appendChild(f);
}}, 120);
window.__mountCrossOrigin = () => setTimeout(() => {{
  document.getElementById('root').innerHTML = '';
  const f = document.createElement('iframe');
  f.title = 'oopif-box';
  f.style.cssText = 'width:600px;height:200px;border:1px solid #ccc';
  f.src = 'http://127.0.0.1:{port2}/oopif';
  document.getElementById('root').appendChild(f);
}}, 120);
document.addEventListener('mountSame', window.__mountSameOrigin);
document.addEventListener('mountCross', window.__mountCrossOrigin);
</script></body></html>"#
        );
        let same_origin_iframe_html = r#"<!doctype html><meta charset="utf-8"><body><div id="app">加载中...</div>
<script>setTimeout(() => { document.getElementById('app').textContent = 'intelligence-pc-backend【test】'; }, 120);</script></body>"#;
        let cross_origin_iframe_html = r#"<!doctype html><meta charset="utf-8"><body><div id="oopif">加载中...</div>
<script>setTimeout(() => { document.getElementById('oopif').textContent = 'CROSS_ORIGIN_READY'; }, 160);</script></body>"#;

        let s1 = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener1.accept().await else { break };
                let sh = shell_html.clone();
                let sub = same_origin_iframe_html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.contains("GET /pipeline") { sub } else { sh };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        let s2 = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener2.accept().await else { break };
                let body = cross_origin_iframe_html.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        // 1. Blank shell view leaves `all_frames` empty (no iframe yet).
        let tab = client.open_tab(&format!("http://127.0.0.1:{port1}/console/allPipeline")).await.unwrap();
        let v0 = client.view(&tab.tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        assert!(v0.frames.is_empty(), "precondition: blank SPA shell has no iframes yet");

        // 2. Dynamically mount same-origin iframe -> wait_until discovers it immediately instead of timing out!
        // eval() runs in the isolated world. Use a DOM event to reach the
        // fixture's main-world handler and assert that the trigger succeeded.
        let trigger = client.eval(&tab.tag, "document.dispatchEvent(new Event('mountSame'))", false).await.unwrap();
        assert_eq!(trigger["ok"], true, "{trigger}");
        let t1 = Instant::now();
        let r1 = client
            .act(
                &tab.tag,
                &[
                    Step::WaitUntil {
                        selector: None,
                        text: Some("intelligence-pc-backend【test】".into()),
                        gone_text: Some("加载中".into()),
                        url_contains: Some("/console/allPipeline".into()),
                        network_idle: None,
                        timeout_ms: Some(10000),
                    },
                    Step::Expect {
                        selector: None,
                        text: Some("intelligence-pc-backend【test】".into()),
                        gone_text: Some("加载中".into()),
                        url_contains: Some("/console/allPipeline".into()),
                        id: None,
                        target: None,
                        value: None,
                    },
                ],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r1.ok, "same-origin dynamic iframe wait_until failed: {:?}", r1.error);
        assert_eq!(r1.verified, Some(true));
        assert!(t1.elapsed() < Duration::from_secs(4), "same-origin dynamic iframe took too long: {:?}", t1.elapsed());

        // 3. Replace with cross-origin OOPIF on port2 -> wait_until refreshes frame tree & matches cross-origin content!
        let trigger = client.eval(&tab.tag, "document.dispatchEvent(new Event('mountCross'))", false).await.unwrap();
        assert_eq!(trigger["ok"], true, "{trigger}");
        let t2 = Instant::now();
        let r2 = client
            .act(
                &tab.tag,
                &[
                    Step::WaitUntil {
                        selector: None,
                        text: Some("CROSS_ORIGIN_READY".into()),
                        gone_text: Some("加载中".into()),
                        url_contains: None,
                        network_idle: None,
                        timeout_ms: Some(10000),
                    },
                    Step::Expect {
                        selector: None,
                        text: Some("CROSS_ORIGIN_READY".into()),
                        gone_text: Some("加载中".into()),
                        url_contains: None,
                        id: None,
                        target: None,
                        value: None,
                    },
                ],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r2.ok, "cross-origin dynamic OOPIF wait_until failed: {:?}", r2.error);
        assert_eq!(r2.verified, Some(true));
        assert!(t2.elapsed() < Duration::from_secs(4), "cross-origin dynamic OOPIF took too long: {:?}", t2.elapsed());

        let _ = child.kill();
        let _ = child.wait();
        s1.abort();
        s2.abort();
    }

    #[tokio::test]
    async fn cdp_wait_until_and_expect_discover_dynamic_iframe_and_handle_gone_text_hermetically() {
        #[derive(Default)]
        struct MockState {
            child_frames: Vec<(String, String)>, // (frameId, bodyText)
            top_url: String,
            next_ctx: i64,
            ctx_to_frame: HashMap<i64, String>,
        }

        let state = Arc::new(Mutex::new(MockState {
            child_frames: Vec::new(),
            top_url: "https://devops.sg.bk2game.com/console/pipeline/list?filterByPipelineName=intelligence-pc-backend".into(),
            next_ctx: 100,
            ctx_to_frame: HashMap::new(),
        }));
        let (evt_tx, mut evt_rx) = mpsc::unbounded_channel::<String>();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv_state = state.clone();
        let server = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else { return };
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut sink, mut source) = ws.split();
            loop {
                tokio::select! {
                    Some(ev) = evt_rx.recv() => {
                        if sink.send(Message::Text(ev.into())).await.is_err() { break; }
                    }
                    msg = source.next() => {
                        let Some(Ok(Message::Text(raw))) = msg else { break };
                        let req: Value = serde_json::from_str(&raw).unwrap();
                        let id = req["id"].as_u64().unwrap_or(0);
                        let method = req["method"].as_str().unwrap_or_default();
                        let params = &req["params"];
                        let mut result = json!({});
                        let mut error_msg: Option<&str> = None;
                        match method {
                            "Target.getTargets" => {
                                let url = srv_state.lock().unwrap().top_url.clone();
                                result = json!({
                                    "targetInfos": [{
                                        "targetId": "T1",
                                        "type": "page",
                                        "title": "流水线",
                                        "url": url,
                                        "attached": false
                                    }]
                                });
                            }
                            "Target.attachToTarget" => {
                                result = json!({ "sessionId": "S1" });
                            }
                            "Page.getFrameTree" => {
                                let st = srv_state.lock().unwrap();
                                let kids: Vec<Value> = st.child_frames.iter().map(|(fid, _)| {
                                    json!({ "frame": { "id": fid, "parentId": "main-frame", "url": format!("https://devops.sg.bk2game.com/pipeline/{fid}"), "name": "iframe-box" } })
                                }).collect();
                                result = json!({
                                    "frameTree": {
                                        "frame": { "id": "main-frame", "url": st.top_url },
                                        "childFrames": kids,
                                    }
                                });
                            }
                            "Page.createIsolatedWorld" => {
                                let mut st = srv_state.lock().unwrap();
                                st.next_ctx += 1;
                                let cid = st.next_ctx;
                                let fid = params["frameId"].as_str().unwrap_or("main-frame").to_string();
                                st.ctx_to_frame.insert(cid, fid);
                                result = json!({ "executionContextId": cid });
                            }
                            "Runtime.evaluate" => {
                                let expr = params["expression"].as_str().unwrap_or_default();
                                let cid = params["contextId"].as_i64().unwrap_or(0);
                                let st = srv_state.lock().unwrap();
                                let fid = st.ctx_to_frame.get(&cid).cloned().unwrap_or_else(|| "main-frame".into());
                                if expr.contains("globalThis.__novaBrowser?.h ===") || expr.contains("globalThis.__novaBrowser?.v >=") {
                                    result = json!({ "result": { "value": true } });
                                } else if expr == "document.readyState" {
                                    result = json!({ "result": { "value": "complete" } });
                                } else if expr.contains("__novaBrowser.observe(") {
                                    let has_iframes = !st.child_frames.is_empty();
                                    let body_text = if fid == "main-frame" {
                                        String::new()
                                    } else {
                                        st.child_frames.iter().find(|(f, _)| f == &fid).map(|(_, t)| t.clone()).unwrap_or_default()
                                    };
                                    result = json!({
                                        "result": {
                                            "value": {
                                                "url": st.top_url,
                                                "title": "流水线",
                                                "readyState": "complete",
                                                "viewport": [1568, 733, 1],
                                                "scroll": [0, 0, 1568, 733],
                                                "hasIframes": has_iframes,
                                                "items": [],
                                                "text": body_text,
                                            }
                                        }
                                    });
                                } else if expr.contains("__novaBrowser.waitUntilInPage(") || expr.contains("__novaBrowser.checkExpect(") {
                                    let start = expr.find('{').unwrap_or(0);
                                    let end = expr[start..].find('}').map(|i| start + i + 1).unwrap_or(start);
                                    let spec: Value = serde_json::from_str(&expr[start..end]).unwrap_or_else(|_| json!({}));
                                    if fid != "main-frame" && !st.child_frames.iter().any(|(f, _)| f == &fid) {
                                        error_msg = Some("Cannot find context with specified id");
                                    } else {
                                        let body_text = if fid == "main-frame" {
                                            "DataBrain\n流水线".to_string()
                                        } else {
                                            st.child_frames.iter().find(|(f, _)| f == &fid).map(|(_, t)| t.clone()).unwrap_or_default()
                                        };
                                        let cur_url = if fid == "main-frame" {
                                            st.top_url.clone()
                                        } else {
                                            format!("https://devops.sg.bk2game.com/pipeline/{fid}")
                                        };
                                        let mut checks = Vec::new();
                                        let mut ok = true;
                                        if let Some(u) = spec["urlContains"].as_str() {
                                            let pass = cur_url.contains(u);
                                            checks.push(json!({ "kind": "urlContains", "expected": u, "ok": pass }));
                                            if !pass { ok = false; }
                                        }
                                        if let Some(t) = spec["text"].as_str() {
                                            let pass = body_text.contains(t);
                                            checks.push(json!({ "kind": "text", "expected": t, "ok": pass }));
                                            if !pass { ok = false; }
                                        }
                                        if let Some(g) = spec["goneText"].as_str() {
                                            let pass = !body_text.contains(g);
                                            checks.push(json!({ "kind": "goneText", "expected": g, "ok": pass }));
                                            if !pass { ok = false; }
                                        }
                                        result = json!({
                                            "result": {
                                                "value": {
                                                    "ok": ok,
                                                    "checks": checks,
                                                    "detail": if ok { "all checks passed" } else { "未满足条件" },
                                                    "hasIframes": fid == "main-frame" && !st.child_frames.is_empty(),
                                                }
                                            }
                                        });
                                    }
                                } else if expr.contains("__novaBrowser.evalCode(") {
                                    result = json!({ "result": { "value": { "ok": true, "value": format!("eval-in:{fid}") } } });
                                } else {
                                    result = json!({ "result": { "value": true } });
                                }
                            }
                            _ => {}
                        }
                        let resp = if let Some(msg) = error_msg {
                            json!({ "id": id, "error": { "code": -32000, "message": msg } })
                        } else {
                            json!({ "id": id, "result": result })
                        };
                        if sink.send(Message::Text(resp.to_string().into())).await.is_err() { break; }
                    }
                }
            }
        });

        let client = CdpClient::connect(&format!("ws://127.0.0.1:{port}/devtools/browser/test"), None).await.unwrap();
        let tabs = client.list_tabs();
        let tag = tabs[0].tag.clone();

        // 1. Blank view leaves meta.all_frames empty (same precondition as blank SPA goto).
        let v0 = client.view(&tag, &ViewOptions { screenshot: false, ..Default::default() }).await.unwrap();
        assert!(v0.frames.is_empty());

        // 2. Mount iframe 60ms later & emit Page.frameAttached -> wait_until + expect MUST succeed promptly!
        let st2 = state.clone();
        let evt_tx2 = evt_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            st2.lock().unwrap().child_frames.push(("iframe-3287FD51".into(), "intelligence-pc-backend【test】".into()));
            let _ = evt_tx2.send(json!({
                "method": "Page.frameAttached",
                "sessionId": "S1",
                "params": { "frameId": "iframe-3287FD51", "parentFrameId": "main-frame" }
            }).to_string());
        });

        let t1 = Instant::now();
        let dir = tempfile::tempdir().unwrap();
        let r1 = client
            .act(
                &tag,
                &[
                    Step::WaitUntil {
                        selector: None,
                        text: Some("intelligence-pc-backend【test】".into()),
                        gone_text: None,
                        url_contains: Some("/console/pipeline/".into()),
                        network_idle: None,
                        timeout_ms: Some(15000),
                    },
                    Step::Expect {
                        selector: None,
                        text: Some("intelligence-pc-backend【test】".into()),
                        gone_text: None,
                        url_contains: Some("/console/pipeline/".into()),
                        id: None,
                        target: None,
                        value: None,
                    },
                ],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r1.ok, "wait_until must discover newly mounted iframe: {:?}", r1.error);
        assert_eq!(r1.verified, Some(true));
        assert!(t1.elapsed() >= Duration::from_millis(50), "wait_until must actually wait until iframe mounts, got {:?}", t1.elapsed());
        assert!(t1.elapsed() < Duration::from_secs(2), "took {:?}", t1.elapsed());

        // 3. Stale frameId swap (no frameAttached emitted) + goneText in child iframe!
        {
            let mut st = state.lock().unwrap();
            st.child_frames = vec![("iframe-NEW-2".into(), "加载中...".into())];
        }
        let st3 = state.clone();
        let cleared = Arc::new(AtomicBool::new(false));
        let cleared_bg = cleared.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(180)).await;
            st3.lock().unwrap().child_frames = vec![("iframe-NEW-2".into(), "执行预览".into())];
            cleared_bg.store(true, Ordering::SeqCst);
        });
        let r2 = client
            .act(
                &tag,
                &[Step::WaitUntil {
                    selector: None,
                    text: Some("执行预览".into()),
                    gone_text: Some("加载中".into()),
                    url_contains: None,
                    network_idle: None,
                    timeout_ms: Some(5000),
                }],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r2.ok, "stale frame swap + goneText must succeed: {:?}", r2.error);
        assert!(cleared.load(Ordering::SeqCst), "wait_until must not pass before child iframe clears goneText");

        // 4. SSE (text/event-stream) + detached child iframe XHR must NOT block networkIdle!
        let _ = evt_tx.send(json!({
            "method": "Network.requestWillBeSent",
            "sessionId": "S1",
            "params": { "requestId": "sse-cdp-1", "type": "Fetch", "frameId": "main-frame", "request": { "url": "https://app/sse", "method": "GET" } }
        }).to_string());
        let _ = evt_tx.send(json!({
            "method": "Network.responseReceived",
            "sessionId": "S1",
            "params": { "requestId": "sse-cdp-1", "response": { "status": 200, "mimeType": "text/event-stream" } }
        }).to_string());
        let _ = evt_tx.send(json!({
            "method": "Network.requestWillBeSent",
            "sessionId": "S1",
            "params": { "requestId": "sub-xhr-1", "type": "XHR", "frameId": "iframe-GONE", "request": { "url": "https://app/sub", "method": "GET" } }
        }).to_string());
        let _ = evt_tx.send(json!({
            "method": "Page.frameDetached",
            "sessionId": "S1",
            "params": { "frameId": "iframe-GONE" }
        }).to_string());
        let r3 = client
            .act(
                &tag,
                &[Step::WaitUntil {
                    selector: None,
                    text: None,
                    gone_text: None,
                    url_contains: None,
                    network_idle: Some(true),
                    timeout_ms: Some(3000),
                }],
                dir.path(),
                Some(&ViewOptions { screenshot: false, ..Default::default() }),
            )
            .await
            .unwrap();
        assert!(r3.ok, "networkIdle must pass after SSE & detached-frame XHR eviction: {:?}", r3.error);

        // 5. eval_with_options(frame_id) dynamically refreshes empty all_frames!
        {
            let mut sessions = client.inner.sessions.lock().unwrap();
            if let Some(m) = sessions.get_mut("S1") {
                m.all_frames.clear();
            }
        }
        let ev = client
            .eval_with_options(&tag, "1+1", Some("iframe-NEW-2"), None, false, None)
            .await
            .unwrap();
        assert_eq!(ev["ok"], true, "eval(frame_id) must refresh all_frames on cache miss: {ev}");

        server.abort();
    }

    #[test]
    fn headless_ua_helpers_normalize_and_build_chrome_metadata() {
        assert_eq!(
            normalize_headless_ua("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/158.0.0.0 Safari/537.36"),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36"
        );
        assert_eq!(extract_chrome_version("Chrome/158.0.8127.110"), Some("158.0.8127.110".into()));
        assert_eq!(extract_chrome_version("Google Chrome 131.0.6778.86\n"), Some("131.0.6778.86".into()));
        assert_eq!(extract_chrome_version("no version here"), None);
        assert_eq!(
            parse_windows_manifest_version("<VisualElements Square150x150Logo='158.0.8127.110\\VisualElements\\Logo.png'/>"),
            Some("158.0.8127.110".into())
        );
        assert_eq!(
            parse_macos_plist_version("<dict><key>CFBundleShortVersionString</key><string>131.0.6778.86</string></dict>"),
            Some("131.0.6778.86".into())
        );
        assert_eq!(build_ua_override_from_version(&json!({})), None);

        let ov = build_ua_override_from_version(&json!({
            "product": "Chrome/158.0.8127.110",
            "userAgent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/158.0.0.0 Safari/537.36"
        })).unwrap();
        let ua = ov["userAgent"].as_str().unwrap();
        assert!(!ua.contains("Headless"), "UA leaked Headless: {ua}");
        assert!(ua.contains("Chrome/158.0.0.0"), "UA missing Chrome version: {ua}");
        let meta = &ov["userAgentMetadata"];
        assert_eq!(meta["fullVersion"], "158.0.8127.110");
        assert_eq!(
            meta["brands"],
            json!([
                { "brand": "Chromium", "version": "158" },
                { "brand": "Not.A/Brand", "version": "24" },
                { "brand": "Google Chrome", "version": "158" }
            ])
        );
        assert_eq!(
            meta["fullVersionList"],
            json!([
                { "brand": "Chromium", "version": "158.0.8127.110" },
                { "brand": "Not.A/Brand", "version": "24.0.0.0" },
                { "brand": "Google Chrome", "version": "158.0.8127.110" }
            ])
        );
        assert_eq!(meta["mobile"], false);
    }

    #[tokio::test]
    async fn headless_browser_reports_normal_chrome_ua_and_client_hints() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let launch_ua = detect_chrome_version_in_dir(&chrome)
            .and_then(|v| normal_chrome_ua_for_version(&v));
        assert!(
            launch_ua.as_deref().is_some_and(|u| u.contains("Chrome/") && !u.contains("Headless")),
            "expected normal launch UA, got: {launch_ua:?}"
        );

        let logs = Arc::new(Mutex::new(Vec::<Value>::new()));
        let make_server = |label: &'static str, logs: Arc<Mutex<Vec<Value>>>| async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let logs = logs.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/")
                            .to_string();
                        let header = |name: &str| -> String {
                            req.lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    if k.trim().eq_ignore_ascii_case(name) {
                                        Some(v.trim().to_string())
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or_default()
                        };
                        logs.lock().unwrap().push(json!({
                            "srv": label,
                            "path": path,
                            "ua": header("user-agent"),
                            "secChUa": header("sec-ch-ua"),
                            "secChUaFullVersionList": header("sec-ch-ua-full-version-list"),
                            "secChUaPlatform": header("sec-ch-ua-platform"),
                            "secChUaPlatformVersion": header("sec-ch-ua-platform-version"),
                            "secChUaArch": header("sec-ch-ua-arch"),
                            "secChUaBitness": header("sec-ch-ua-bitness"),
                        }));
                        let body = match path.as_str() {
                            "/iframe" => "<script>window.parent.postMessage({kind:'iframe',ua:navigator.userAgent},'*');</script>",
                            "/popup" => "<script>window.opener?.postMessage({kind:'popup',ua:navigator.userAgent},'*');</script>",
                            _ => "<html><body data-ua-msgs='[]'><script>const _uaMsgs=[];window.addEventListener('message',e=>{_uaMsgs.push(e.data);document.body.dataset.uaMsgs=JSON.stringify(_uaMsgs);});</script></body></html>",
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nAccept-CH: Sec-CH-UA, Sec-CH-UA-Full-Version-List, Sec-CH-UA-Platform, Sec-CH-UA-Platform-Version, Sec-CH-UA-Arch, Sec-CH-UA-Bitness\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });
            (port, handle)
        };
        let (p1, s1) = make_server("s1", logs.clone()).await;
        let (p2, s2) = make_server("s2", logs.clone()).await;

        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(format!("--user-agent={}", launch_ua.as_deref().unwrap()))
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None).await.unwrap();

        let ver = client.call("Browser.getVersion", json!({}), None).await.unwrap();
        let browser_ua = ver["userAgent"].as_str().unwrap_or_default();
        assert!(browser_ua.contains("Chrome/") && !browser_ua.contains("Headless"), "Browser.getVersion leaked: {browser_ua}");

        let tab = client.open_tab(&format!("http://127.0.0.1:{p1}/main1")).await.unwrap();
        client.goto(&tab.tag, &format!("http://127.0.0.1:{p1}/main2")).await.unwrap();

        let js = client
            .eval(
                &tab.tag,
                "(async () => ({ ua: navigator.userAgent, appVersion: navigator.appVersion, brands: navigator.userAgentData?.brands, hi: await navigator.userAgentData?.getHighEntropyValues(['fullVersionList','platform','platformVersion','architecture','bitness']) }))()",
                false,
            )
            .await
            .unwrap();
        let val = &js["value"];
        let nav_ua = val["ua"].as_str().unwrap_or_default();
        assert!(nav_ua.contains("Chrome/") && !nav_ua.contains("Headless"), "navigator.userAgent leaked: {nav_ua}");
        assert!(!val["appVersion"].as_str().unwrap_or_default().contains("Headless"));
        assert!(!val["brands"].as_array().unwrap_or(&vec![]).is_empty(), "brands empty: {val}");
        assert!(!val["hi"]["fullVersionList"].as_array().unwrap_or(&vec![]).is_empty(), "fullVersionList empty: {val}");
        assert!(!val["hi"]["architecture"].as_str().unwrap_or_default().is_empty(), "arch empty: {val}");
        assert!(!val["hi"]["bitness"].as_str().unwrap_or_default().is_empty(), "bitness empty: {val}");

        // Cross-origin iframe (localhost vs 127.0.0.1) + popup (window.open with userGesture)
        let sid = client.ensure_session(&tab.tag).await.unwrap();
        let _ = client
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": format!("(() => {{ const f = document.createElement('iframe'); f.src = 'http://localhost:{p2}/iframe'; document.body.appendChild(f); window.open('http://127.0.0.1:{p1}/popup', '_blank'); return true; }})()"),
                    "userGesture": true,
                    "returnByValue": true
                }),
                Some(&sid),
            )
            .await
            .unwrap();
        let mut msgs = Vec::<Value>::new();
        for _ in 0..30 {
            let m = client.eval(&tab.tag, "JSON.parse(document.body.dataset.uaMsgs || '[]')", false).await.unwrap();
            if let Some(arr) = m["value"].as_array() {
                msgs = arr.clone();
                if msgs.len() >= 2 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        assert!(msgs.iter().any(|m| m["kind"] == "iframe"), "missing iframe message: {msgs:?}");
        assert!(msgs.iter().any(|m| m["kind"] == "popup"), "missing popup message: {msgs:?}");
        for m in &msgs {
            let u = m["ua"].as_str().unwrap_or_default();
            assert!(u.contains("Chrome/") && !u.contains("Headless"), "child UA leaked: {m}");
        }

        let captured = logs.lock().unwrap().clone();
        for req in &captured {
            let ua = req["ua"].as_str().unwrap_or_default();
            assert!(ua.contains("Chrome/") && !ua.contains("Headless"), "HTTP UA leaked on {req}");
        }
        let main2 = captured.iter().find(|r| r["path"] == "/main2").expect("main2 request logged");
        assert!(!main2["secChUa"].as_str().unwrap_or_default().is_empty(), "sec-ch-ua missing: {main2}");
        assert!(!main2["secChUaFullVersionList"].as_str().unwrap_or_default().is_empty(), "sec-ch-ua-full-version-list missing: {main2}");
        assert!(main2["secChUaFullVersionList"].as_str().unwrap_or_default() != "\"\"");
        assert!(!main2["secChUaArch"].as_str().unwrap_or_default().is_empty() && main2["secChUaArch"] != "\"\"", "sec-ch-ua-arch missing: {main2}");
        assert!(!main2["secChUaBitness"].as_str().unwrap_or_default().is_empty() && main2["secChUaBitness"] != "\"\"", "sec-ch-ua-bitness missing: {main2}");

        let _ = child.kill();
        let _ = child.wait();
        s1.abort();
        s2.abort();
    }

    #[tokio::test]
    async fn cdp_browser_timeout_invalidates_client_while_healthy_browser_survives_tab_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hang_browser = Arc::new(AtomicBool::new(false));
        let hang_browser_srv = hang_browser.clone();

        let server = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else { return };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { return };
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                let Some(id) = val.get("id").and_then(Value::as_u64) else { continue };
                let method = val["method"].as_str().unwrap_or_default();
                let result = match method {
                    "Target.setDiscoverTargets" | "Browser.setDownloadBehavior" => json!({}),
                    "Target.getTargets" => json!({ "targetInfos": [] }),
                    "Browser.getVersion" => {
                        if hang_browser_srv.load(Ordering::SeqCst) {
                            continue;
                        }
                        json!({ "product": "Chrome/130.0.0.0", "userAgent": "Mozilla/5.0 Chrome/130.0.0.0" })
                    }
                    "Target.createTarget" => {
                        // Simulate a wedged browser-level command (never replies).
                        continue;
                    }
                    "Runtime.evaluate" => {
                        // Simulate a slow tab call (never replies).
                        continue;
                    }
                    _ => json!({}),
                };
                let _ = ws.send(Message::Text(json!({ "id": id, "result": result }).to_string().into())).await;
            }
        });

        let client = CdpClient::connect(&format!("ws://127.0.0.1:{port}/devtools/browser/test"), None)
            .await
            .unwrap();
        assert!(client.is_alive());

        // 1. Two tab-level timeouts while Browser.getVersion still replies -> browser stays alive!
        for _ in 0..2 {
            let err = client
                .call_opts("Runtime.evaluate", json!({}), Some("tab-sid-1"), None, false, Duration::from_millis(80))
                .await
                .unwrap_err();
            assert!(err.contains("超时"), "err={err}");
        }
        assert!(client.is_alive(), "healthy browser must survive slow tab timeouts when probe succeeds");

        // 2. Browser-level timeout (session_id=None) -> immediately invalidates client so callers recover!
        hang_browser.store(true, Ordering::SeqCst);
        let err = client
            .call_opts("Target.createTarget", json!({"url": "about:blank"}), None, None, false, Duration::from_millis(80))
            .await
            .unwrap_err();
        assert!(err.contains("超时"), "err={err}");
        assert!(!client.is_alive(), "browser-level CDP timeout must invalidate wedged client");

        server.abort();
    }

    #[tokio::test]
    async fn concurrent_multi_tab_screencast_preserves_independent_threads_without_hijack() {
        let Some(chrome) = crate::browser::ext_ws::find_chrome() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&chrome);
        cmd.arg("--headless=new")
            .arg(format!("--user-data-dir={}", dir.path().display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(format!("--window-size={HEADLESS_WINDOW_WIDTH},{HEADLESS_WINDOW_HEIGHT}"))
            .arg("--force-device-scale-factor=1")
            .arg("--remote-debugging-port=0")
            .arg("about:blank");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().unwrap();
        #[cfg(windows)]
        let mut job = HeadlessJob::create_and_assign(&child);

        let (ws_port, ws_path) = wait_debug_port(dir.path(), Instant::now()).await.unwrap();
        let client = CdpClient::connect(&format!("ws://127.0.0.1:{ws_port}{ws_path}"), None)
            .await
            .unwrap();

        let tab_starlink = client.open_tab("about:blank").await.unwrap();
        let tab_desktop = client.open_tab("about:blank").await.unwrap();

        let img_a = client
            .ensure_screencast(&tab_starlink.tag, Some("thread-starlink".into()))
            .await
            .unwrap();
        let img_b = client
            .ensure_screencast(&tab_desktop.tag, Some("thread-desktop".into()))
            .await
            .unwrap();
        assert!(img_a.as_deref().is_some_and(|s| !s.is_empty()), "Starlink tab must return immediate frame");
        assert!(img_b.as_deref().is_some_and(|s| !s.is_empty()), "Desktop tab must return immediate frame");

        // Re-heartbeat Starlink tab (simulating 6s poll while Starlink stays open):
        // desktop tab's screencast entry MUST remain active & started!
        let _ = client
            .ensure_screencast(&tab_starlink.tag, Some("thread-starlink".into()))
            .await
            .unwrap();
        let sid_a = client.ensure_session(&tab_starlink.tag).await.unwrap();
        let sid_b = client.ensure_session(&tab_desktop.tag).await.unwrap();
        {
            let sc = client.inner.screencasts.lock().unwrap();
            let st_a = sc.get(&sid_a).expect("Starlink screencast kept");
            let st_b = sc.get(&sid_b).expect("Desktop screencast must NOT be evicted by Starlink heartbeat");
            assert!(st_a.started, "Starlink screencast started");
            assert!(st_b.started, "Desktop screencast started");
            assert_eq!(st_a.thread_id.as_deref(), Some("thread-starlink"));
            assert_eq!(st_b.thread_id.as_deref(), Some("thread-desktop"));
        }
        assert!(client.has_active_screencast_for(&sid_a));
        assert!(client.has_active_screencast_for(&sid_b));

        client.invalidate();
        #[cfg(windows)]
        if let Some(ref mut j) = job {
            j.terminate();
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
