// Verify all adapter registrations retain the new fields and automatic visual feedback.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
test('password book uses one freeform secret and never derives public names from it', async()=>{
  const [vault,view] = await Promise.all([
    readFile(new URL('../src-tauri/src/vault.rs',import.meta.url),'utf8'),
    readFile(new URL('../src/components/VaultPop.tsx',import.meta.url),'utf8')
  ]);
  assert.match(vault,/"enum":\s*\["list",\s*"get"\]/, 'models only read credentials via list/get');
  assert.doesNotMatch(vault,/x25519_dalek|seal_for|new_request|vault_request|vault_send/, 'local vault exposes no remote-employee transfer');
  assert.match(view,/<textarea rows=\{5\} value=\{d\(\)\.content\}/);
  assert.doesNotMatch(view,/\busername\b|\bpassword\b|vault-pair|远程员工/);
  const source = view.match(/  const save = async \(\) => \{[\s\S]*?\n  \};/)?.[0];
  assert.ok(source);
  const ts = (await import('typescript')).default;
  const compiled = ts.transpileModule(source,{compilerOptions:{target:ts.ScriptTarget.ES2022}}).outputText;
  let current = {condition:'  调用测试 API 时  ',content:'  API_KEY=secret\nPRIVATE_KEY=line1\nline2\n'};
  const calls = [];
  let refreshes = 0;
  const save = new Function('draft','invoke','setDraft','refresh','showToast',`${compiled};return save;`)(
    ()=>current,async(command,args)=>{calls.push({command,...args});},value=>{current=value;},()=>{refreshes++;},error=>assert.fail(error));
  const content = current.content;
  await save();
  assert.equal(calls[0].command,'vault_save');
  assert.equal(calls[0].entry.content,content,'multiline credentials and whitespace must remain unchanged');
  assert.equal(calls[0].entry.name,'调用测试 API 时','names are public metadata, not a secret preview');
  assert.equal(current,null);
  current = {id:'v1',condition:'使用旧凭据时',content:''};
  await save();
  assert.equal(calls[1].entry.content,'','editing metadata leaves stored credentials untouched');
  assert.equal(refreshes,2);
});
test('password book is configured in settings', async()=>{
  const settings = await readFile(new URL('../src/components/SettingsModal.tsx',import.meta.url),'utf8');
  assert.match(settings,/\{ id: "vault", name: "密码本", group: "常规" \}/);
  assert.match(settings,/<Show when=\{tab\(\) === "vault"\}>\s*<VaultPop \/>/);
});
test('MCP session provenance affects discovery, not Lyra execution permissions', async()=>{
  const [runtime, bridge, service, lib] = await Promise.all(['lyra/runtime.rs','lyra/bridge.rs','automation_mcp.rs','lib.rs']
    .map(file => readFile(new URL(`../src-tauri/src/${file}`,import.meta.url),'utf8')));
  assert.match(service, /thread\.automation_scope = Some\(scope\.to_string\(\)\)/);
  assert.doesNotMatch(runtime + bridge, /automationScope|automation_scope/);
  assert.match(bridge, /let shell = \(!read_only\)\.then\(prompt::detect_shell\)/);
  for (const name of ['thread_metas','search_threads']) {
    const body = lib.match(new RegExp(`fn ${name}\\([\\s\\S]*?\\n\\}`))?.[0];
    assert.match(body, /t\.visible_in_history\(show_mcp\)/);
  }
});
test('ordinary agents stay separate from internal scene switching and fallback', async()=>{
  const read = path=>readFile(new URL(`../${path}`,import.meta.url),'utf8');
  const [agentJson,session,lib,threads] = await Promise.all([
    'scripts/agent-tools.json','src-tauri/src/lyra/session.rs','src-tauri/src/lib.rs','src-tauri/src/threads.rs'
  ].map(read));
  const agents = JSON.parse(agentJson);
  const spawn = agents.find(tool=>tool.name==='spawn_agent');
  assert.deepEqual(Object.keys(spawn.inputSchema.properties).sort(),['fork_turns','message','task_name']);
  assert.deepEqual(spawn.inputSchema.required,['task_name','message']);
  assert.match(spawn.description,/普通子 Agent/);
  assert.match(spawn.description,/switch_scene/);
  assert.doesNotMatch(agentJson,/独立的 Stage 会话|转交的场景子任务|同一个场景会话/);
  assert.match(session,/pub fn agent_tools\(\) -> Vec<Tool>/);
  const nativeSpawn = session.match(/Tool \{\s*name:\s*"spawn_agent",([\s\S]*?)\n        \},/)?.[1];
  assert.ok(nativeSpawn,'ordinary spawn schema must remain available');
  assert.doesNotMatch(nativeSpawn,/"scene"|"cwd"|handoff/);
  assert.match(nativeSpawn,/"context"/);
  assert.doesNotMatch(session,/fn scene_spawn\(/);
  assert.doesNotMatch(lib+threads,/request_escalation|register_auto_escalation|pending_escalation|fn escalates?\(/);
  const context = lib.match(/fn auto_mode_context\([\s\S]*?\n\}/)?.[0];
  assert.ok(context);
  assert.match(context,/switch_scene/);
  assert.match(context,/默认由目标场景完成剩余任务并直接交付/);
  assert.match(context,/resume 参数写明具体后续工作/);
  assert.match(context,/仅还原初始模型配置，不额外请求模型/);
  assert.doesNotMatch(context,/自动恢复之前的模型继续用户任务/);
  assert.doesNotMatch(context,/scope\.scene\.label\(\)|结论会交回上游|spawn_agent/);
  const fallback = lib.match(/fn auto_failover\([\s\S]*?\n\}/)?.[0];
  assert.ok(fallback);
  const guard = /if thread\.agent_kind == AgentKind::Lyra \{\s*return Ok\(false\);\s*\}/;
  assert.match(fallback,guard,'ordinary Lyra fallback must stay inside the runtime, not replay via IPC');
  const guardAt = fallback.search(guard);
  for (const effect of ['thread.items','set_thread_agent(','dispatch_prompt(']) {
    assert.ok(fallback.indexOf(effect)>guardAt,`${effect} must stay after the Lyra guard`);
  }
});
test('New browser_* engine uses pointer-driven virtual cursor, SoM badges, and 6 clean schemas', async()=>{
  const tools = JSON.parse(await readFile(new URL('./browser-tools.json', import.meta.url), 'utf8'));
  const runtime = await readFile(new URL('../src-tauri/src/browser/page_runtime.js', import.meta.url), 'utf8');
  const annotate = await readFile(new URL('../src-tauri/src/browser/annotate.rs', import.meta.url), 'utf8');
  assert.equal(tools.length, 6);
  assert.match(runtime, /popover/);
  assert.match(runtime, /pointer-events:none/);
  assert.match(runtime, /__novaBrowser/);
  assert.match(annotate, /draw_som_overlay/);
});

test('Jianlai embeds MIT Cua Driver in-process with background-first posture and virtual cursor overlay', async()=>{
  const [license, upstream, jianlaiRs, jianlaiToolsRs, glowRs, cargoToml, provider, context] = await Promise.all([
    readFile(new URL('../crates/cua-driver/LICENSE.md', import.meta.url), 'utf8'),
    readFile(new URL('../crates/cua-driver/UPSTREAM.txt', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/jianlai.rs', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/jianlai_tools.rs', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/agent_glow.rs', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/Cargo.toml', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/lyra/provider.rs', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/lyra/context.rs', import.meta.url), 'utf8'),
  ]);
  assert.match(license, /MIT License/);
  assert.match(upstream, /trycua\/cua/);
  assert.match(cargoToml, /cua-driver-core/);
  assert.match(cargoToml, /cua-driver-contract/);
  assert.match(cargoToml, /cua-cursor-motion/);
  assert.match(cargoToml, /cursor-overlay/);
  assert.doesNotMatch(cargoToml, /enigo/);
  assert.match(jianlaiRs, /is_foreground_desktop_call/);
  assert.match(jianlaiRs, /overlay::run_on_thread|attach_to_existing_main_thread/);
  assert.match(jianlaiRs, /init_self_weak/);
  assert.match(jianlaiToolsRs, /EXPOSED_CUA_TOOLS/);
  assert.match(jianlaiToolsRs, /delivery_mode=\\"background\\"/);
  const exposedSlice = jianlaiToolsRs.match(/pub\(crate\) const EXPOSED_CUA_TOOLS:[\s\S]*?\];/)?.[0] ?? '';
  assert.ok(exposedSlice.length > 0, 'EXPOSED_CUA_TOOLS declaration must exist');
  assert.doesNotMatch(exposedSlice, /"parse_visual_regions"|"browser_click"|"get_browser_state"/);
  assert.doesNotMatch(glowRs, /watch_lit[\s\S]{0,160}active\(true\)/);
  assert.match(provider, /Screenshots|Direct image pixels/);
  assert.match(context, /KEEP_FRAMES.*keep\[index\] = true/);
});

test('R3 orchestration wires two-tier surface lock, guarded _when chaining, cross-stack DPI projection, and EphemeralVisualWindow', async()=>{
  const [turn, tools, provider, mcp] = await Promise.all([
    readFile(new URL('../src-tauri/src/lyra/turn.rs', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/lyra/tools.rs', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/lyra/provider.rs', import.meta.url), 'utf8'),
    readFile(new URL('../src-tauri/src/automation_mcp.rs', import.meta.url), 'utf8'),
  ]);
  assert.match(turn, /background_surface_lock_key/);
  assert.match(turn, /evaluate_when_guard/);
  assert.match(turn, /skipped: precondition_unmet/);
  assert.match(tools, /project_cross_stack_coords/);
  assert.match(tools, /viewportScreenRect/);
  assert.match(tools, /_hostApprovedConfirmed/);
  assert.match(provider, /MAX_TOTAL_ACTIVE_FRAMES:\s*usize\s*=\s*10/);
  assert.match(provider, /ephemeral_visual_window_items/);
  assert.match(mcp, /should_require_headed_browser/);
  assert.match(mcp, /allow_paths/);
  assert.match(mcp, /wait_tcp_peer_disconnect/);
});

test('jianlai-apps.json schema and WeChat 4.x chat rules stay valid and actionable', async () => {
  const apps = JSON.parse(await readFile(new URL('./jianlai-apps.json', import.meta.url), 'utf8'));
  assert(Array.isArray(apps) && apps.length >= 6);
  for (const entry of apps) {
    assert.equal(typeof entry.app, 'string');
    assert(entry.app.trim().length > 0);
    assert(Array.isArray(entry.match) && entry.match.length > 0);
    assert(entry.match.every((m) => typeof m === 'string' && m.trim().length > 0));
    assert(Array.isArray(entry.rules) && entry.rules.length > 0);
    assert(entry.rules.every((r) => typeof r === 'string' && r.trim().length > 0 && r.length <= 240));
  }
  const chat = apps.find((e) => e.app.includes('聊天类'));
  assert.ok(chat, 'chat app rules entry must exist');
  for (const key of ['wechat', 'weixin', 'wxwork', '微信', '企业微信']) {
    assert(chat.match.includes(key), `chat match must include ${key}`);
  }
  assert(
    chat.rules.some((r) => r.includes('Escape') && r.includes('Ctrl+Alt+W')),
    'chat rules must warn against Escape hiding WeChat to system tray and document Ctrl+Alt+W',
  );
  assert(
    chat.rules.some((r) => r.includes('suspected_noop') && r.includes('zoom(capture_id=...)')),
    'chat rules must guide pure-icon toolbar calibration via zoom when suspected_noop',
  );
});
