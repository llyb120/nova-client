"""Patch only disposable measurement source, with exact anchor counts.
No production or uninstrumented native gate source change.
"""
from pathlib import Path

TURN = "src-tauri/src/lyra/turn.rs"
TOOLS = "src-tauri/src/lyra/tools.rs"
PROVIDER = "src-tauri/src/lyra/provider.rs"
FIXTURE = "src-tauri/src/lyra/response_state_tests.rs"
PROBE_DIR = Path(__file__).resolve().parent
TRACE_PATHS = [TURN, TOOLS, PROVIDER, FIXTURE]


def once(data: str, old: str, new: str) -> str:
    assert data.count(old) == 1, ("unexpected trace anchor count", old[:110], data.count(old))
    return data.replace(old, new, 1)


def point(label: str, indent: str = "    ") -> str:
    # All callers supply fixed stage literals only, never tool args, task/user
    # data, heap addresses or auth. These calls disappear from non-test builds.
    assert label.isascii() and label.replace("_", "").isalnum()
    return indent + '#[cfg(all(test, target_os = "windows", target_arch = "x86_64"))]\n' + indent + f'crate::lyra::turn::diagnostic_stack_probe("{label}");\n'


def before(data: str, anchor: str, label: str, indent: str = "    ") -> str:
    return once(data, anchor, point(label, indent) + anchor)


def after(data: str, anchor: str, label: str, indent: str = "    ") -> str:
    return once(data, anchor, anchor + point(label, indent))


def turn(raw: bytes) -> bytes:
    x = raw.decode()
    start = "pub fn run_turn<'a>(s: &'a mut Session, input: Option<Value>, on_event: Sink<'a>) -> BoxFuture<'a, TurnOutcome> {\n"
    anchor = start + "    Box::pin(async move {\n"
    x = once(x, anchor, start + point("run_turn_factory") + "    Box::pin(async move {\n" + point("run_turn_poll", "        "))
    inner = "fn run_turn_inner<'a>(s: &'a mut Session, input: Option<Value>, on_event: Sink<'a>) -> BoxFuture<'a, TurnOutcome> {\n"
    anchor = inner + "    Box::pin(async move {\n"
    x = once(x, anchor, inner + point("inner_factory") + "    Box::pin(async move {\n" + point("inner_poll", "        "))
    outcome = "        let outcome = crate::session_diagnostics::SESSION.scope(diagnostic_scope, super::raw_provider::TURN.scope(super::raw_provider::TurnScope::new(), run_turn_inner(s, input, on_event))).await;\n"
    x = once(x, outcome, point("run_turn_before_inner", "        ") + outcome + point("run_turn_after_inner", "        "))
    x = before(x, "                let request = async { stream_chat(", "inner_before_provider_request", "                ")
    x = before(x, "            let stream_failed = aborted || truncated || result.error_message.is_some();", "inner_after_provider_result", "            ")
    batch = "            let (mut results, pending_confirmation, terminal_proof) =\n                run_tools_with_speculative(s, &calls, &mut speculative, on_event, !stream_failed).await;\n"
    x = once(x, batch, point("inner_before_tool_batch", "            ") + batch + point("inner_after_tool_batch", "            "))
    batch_header = ") -> (Vec<Value>, Option<crate::lyra::tools::HighRiskAction>, Option<Option<ToolOutcome>>) {\n    let deps: Vec<_> = calls"
    x = once(x, batch_header, ") -> (Vec<Value>, Option<crate::lyra::tools::HighRiskAction>, Option<Option<ToolOutcome>>) {\n" + point("tool_batch_poll") + "    let deps: Vec<_> = calls")
    x = after(x, "                running.push(Box::pin(bash_plan.scope(i, &shared.steer, terminal, async move {\n", "tool_batch_child_poll", "                    ")
    x = before(x, "    let (id, name, raw_args) = call;", "execute_checked_poll")
    x = before(x, "    // 工具声明不是授权边界：兼容端点也可能返回未声明的调用，执行前统一拒绝。", "call_tool_poll")
    x = after(x, "    let args = &args;\n", "call_tool_before_advisor_routes")
    x = before(x, '    if name == "context_budget" {', "call_tool_after_advisor_routes")
    x = before(x, "        let result = session\n            .desktop(", "call_tool_desktop_before", "        ")
    x = before(x, "    let exec_fut = execute(", "call_tool_native_before_factory")
    x = before(x, "    let outcome = if s.ctf_enabled {", "call_tool_native_after_factory")
    x = before(x, "    let duration_ms = exec_start.elapsed().as_millis() as u64;", "call_tool_native_after_poll")
    return x.encode() + (PROBE_DIR / "live-stack-probe.rs").read_bytes()


def tools(raw: bytes) -> bytes:
    x = raw.decode()
    x = before(x, "    let owner = archive_dir.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();", "tools_execute_poll")
    x = after(x, "    let mut outcome = execute_inner(root, name, args, shell, cancelled, &owner, session_id, progress).await;\n", "tools_execute_after_inner")
    x = before(x, "    let healed_root = ensure_usable_work_dir(root);", "tools_execute_inner_poll")
    x = before(x, "    let adaptive = adaptive_visual_args(name, args);", "tools_visual_poll")
    x = before(x, '    if matches!(name, "browser_experience" | "jianlai_experience") {', "tools_visual_raw_poll")
    return x.encode()


def provider(raw: bytes) -> bytes:
    return before(raw.decode(), "    // Local subscription transports never participate in stored HTTP continuation.", "provider_stream_poll").encode()


def fixture(raw: bytes) -> bytes:
    x = raw.decode()
    x = after(x, "async fn builtin_skill_wire_and_rollout() {\n", "fixture_wire_enter")
    x = after(x, '    for api in ["openai-completions", "openai-responses", "anthropic-messages", "codebuddy"] {\n', "fixture_wire_iteration")
    wire = '            let outcome = run_turn(&mut session, Some(user_message(text, &[])), &mut |_| {}).await;\n'
    x = once(x, wire, point("fixture_wire_before_turn", "            ") + wire + point("fixture_wire_after_turn", "            "))
    x = after(x, "async fn builtin_skill_activation_keeps_responses_checkpoint() {\n", "fixture_activation_enter")
    activation = '    let outcome = run_turn(&mut session, Some(user_message("browser", &[])), &mut |_| {}).await;\n'
    x = once(x, activation, point("fixture_activation_before_turn") + activation + point("fixture_activation_after_turn"))
    return x.encode()


def instrument(raw_sources: dict[str, bytes]) -> dict[str, bytes]:
    assert set(raw_sources) == set(TRACE_PATHS)
    return {TURN: turn(raw_sources[TURN]), TOOLS: tools(raw_sources[TOOLS]),
            PROVIDER: provider(raw_sources[PROVIDER]), FIXTURE: fixture(raw_sources[FIXTURE])}
