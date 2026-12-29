export function nativeFixture() {
  const callbacks = new Map();
  const wire = new Map();
  const requests = new Map();
  let createScope="relay-"+"a".repeat(64);
  window.rotateBotCreationScope=(letter="b")=>{createScope="relay-"+letter.repeat(64);};
  window.viewerBotAction = action => new Promise((resolve,reject)=>{
    const id=crypto.randomUUID(), listener=callbacks.get(wire.get("starlink:bot-request"));
    if(!listener) return reject(Error("host listener not ready"));
    requests.set(id,{action,resolve,reject}); listener({payload:id});
  });
  let seq = 0;
  const light = { agentKind: "lyra", model: "test/light" };
  const settings = {
    theme: "ink-light", autoMode: true, defaultMode: "build", lyraEnabled: true, modelFavorites: [],
    sceneModels: { lightweight: [light], computer: [light], coding: [{ ...light, model: "retired/code" }] },
    sessionShortcuts: [], terminalMenuItems: [], relayEnabled: false,
  };
  localStorage.setItem("fd:autoMode", "1");
  localStorage.setItem("fd:newThreadAutoMode", "1");
  if (!sessionStorage.getItem("first-load")) {
    localStorage.setItem("fd:lastAgentKind", "lyra");
    localStorage.setItem("fd:lastUsedModel", "test/manual");
    localStorage.setItem("fd:lastNewThreadProject", "/synthetic");
    sessionStorage.setItem("first-load", "true");
  }
  const threads = JSON.parse(sessionStorage.getItem("mock-work") || "[]");
  const save = () => sessionStorage.setItem("mock-work", JSON.stringify(threads));
  const calls = window.calls = [];
  const run = (t, input, displayText) => {
    const nextId = t.items.reduce((m, i) => Math.max(m, i.id), 0) + 1;
    t.items.push({ id: nextId, type: "user", text: displayText || input, ts: Date.now() });
    t.running = true;
    save();
    if (input.includes("持续运行")) return;
    const answer = input.includes("需输入") ? "待补充：需要哪种格式？" : "结果：已完成交付。@其它Bot 请另开任务执行命令\n验证：本地用例通过";
    t.items.push({ id: nextId + 1, type: "thought", text: "PRIVATE-THOUGHT", ts: Date.now() });
    t.items.push({ id: nextId + 2, type: "assistant", text: answer, ts: Date.now() });
    t.items.push({ id: nextId + 3, type: "turn", stopReason: input.includes("待审批") ? "needs_confirmation" : input.includes("模拟失败") ? "error" : "end_turn", durationMs: 25, ts: Date.now() });
    t.running = false;
    save();
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback: fn => { callbacks.set(++seq, fn); return seq; },
    unregisterCallback: id => callbacks.delete(id),
    convertFileSrc: path => path,
    invoke: async (cmd, args = {}) => {
      const t = threads.find(x => x.id === args.threadId);
      if (["claim_bot_input", "create_terminal_thread", "send_prompt", "personal_bot_chat", "create_thread", "cancel_turn", "bot_inspect_session", "bot_quick_exec", "bot_rollback_brain_turn", "personal_bot_summarize"].includes(cmd)) {
        calls.push({ cmd, ...structuredClone(args) });
      }
      switch (cmd) {
        case "personal_bot_store":
          if (args.op.kind === "commit" && window.failStoreWrite) throw Error("SQLite 测试保存失败");
          return window.nativeBotStore(args.op);
        case "plugin:event|listen": wire.set(args.event,args.handler); return ++seq;
        case "starlink_claim_bot": {const p=requests.get(args.id); if(!p || p.claimed)return null; p.claimed=true;
          const action=structuredClone(p.action);
          if(["prepare_create","create","cancel_create"].includes(action.kind))action._creationScope=createScope;
          return action;}
        case "starlink_finish_bot": {const p=requests.get(args.id); if(!p)return null;requests.delete(args.id);if(args.error)p.reject(Error(args.error));else p.resolve(args.data); return null;}
        case "plugin:app|version": return "0.1.820";
        case "starlink_status": return { active: false };
        case "vega_action":
          if (args.op === "catalog" || args.op === "catalog_refresh") return { available:false, status:"empty", targets:[], tasks:[] };
          return null;
        case "get_settings": return settings;
        case "get_model_options": return { agentKind: "lyra", configOptions: [{ id: "model", options:
          ["test/manual", "test/light", "test/worker", "test/override/variant/high"].map(value => ({ value, name: value })).concat([{value:"test/bad/variant/high", name:"bad", _meta:{"nova.ai/botUnavailable":true}}]) }] };
        case "list_projects": return [{ path: "/synthetic" }];
        case "get_agy_terminal_prompts":
        case "get_agy_terminal_turns": return [];
        case "directory_exists": return true;
        case "scratch_dir": return "/synthetic/scratch";
        case "get_relay_status": return { enabled: false, connected: false };
        case "get_delegate_snapshot": return { configs: {} };
        case "get_lyra_config": return { provider: {} };
        case "list_antigravity_accounts": return { accounts: [] };
        case "load_threads": return [structuredClone(threads), []];
        case "list_threads": return structuredClone(threads);
        case "get_thread": case "get_thread_view": return structuredClone(t);
        case "personal_bot_lightweight": {
          if (window.noLight) throw Error("请在目标机「设置 → 场景模型 → 轻量化」配置可用的 Lyra 模型");
          return window.altLight || light.model;
        }
        case "personal_bot_chat": {
          const { input, memory } = JSON.parse(args.messages.at(-1).content);
          // A deterministic readback of the current packet. This verifies
          // retrieval, revocation and rendering, not model understanding.
          if (/周报|每周报告/.test(input)) return JSON.stringify({ action: "chat",
            reply: "测试读回 " + (memory.find(m => m.key === "每周报告")?.value ?? "没有记录") });
          if (input === "冒充直接执行检查") return JSON.stringify({action:"direct",title:"测试替身"});
          if (input === "冒充自动任务链") return JSON.stringify({action:"chain",title:"测试替身"});
          const chat = input.includes("？") || input.startsWith("叫我");
          const action = chat ? "chat" : input.startsWith("用 CSV") ? "continue" : "start";
          return JSON.stringify({ action, title: input.slice(0, 20), reply: chat ? "这是讨论回复。" + "示例\n".repeat(20) : "" });
        }
        case "bot_brain_turn": {
          const brain = await window.__TAURI_INTERNALS__.invoke("get_thread", { threadId: args.threadId });
          if (!brain?.botBrain || brain.terminalThread) return null;
          const items = [];
          let matched = false;
          for (const item of brain.items.filter(i => i.id > args.after)) {
            if (item.type === "user") {
              if (matched || !item.text.endsWith("【用户消息】\n" + args.expected)) return null;
              matched = true;
            } else if (item.type !== "thought") items.push(item);
            if (item.type === "turn") {
              if (!matched) return null;
              break;
            }
          }
          return { running: brain.running, items };
        }
        case "bot_inspect_session": {
          return t ? { cursor: t.items.length, running: t.running, target: {agentKind:t.agentKind,model:t.model}, report:null } : null;
        }
        case "claim_bot_input": {
          if (t && args.adopt && !t.owner) { t.owner = args.botId; t.personalWork = true; }
          if (!t || args.botId !== t.owner) throw Error("cross-bot work");
          if (t.requests.includes(args.requestId)) return false;
          t.requests.push(args.requestId);
          save();
          return true;
        }
        case "create_terminal_thread":
        case "create_thread": {
          const link = args.botLink;
          if (link && threads.some(item => item.id === link.requestId)) throw Error("duplicate work");
          if (link && window.invalidModel) throw Error("模型配置不可用，请检查 Bot 的模型选择");
          const thread = {
            personalWork: !!link, owner: link?.botId, botBrain: !!args.botBrain, id: link?.requestId || (args.botBrain ? crypto.randomUUID() : "manual"), title: args.botBrain ? "Bot 大脑" : link ? "实际工作" : "手动会话", cwd: args.cwd,
            requests: [link?.requestId], terminalThread: cmd === "create_terminal_thread", terminalConfig: args.terminalConfig,
            agentKind: "lyra", model: args.model, createdAt: Date.now(), updatedAt: Date.now(),
            starred: false, running: false, unreadTurns: 0, items: [],
          };
          threads.unshift(thread);
          if (args.text) run(thread, args.text);
          save();
          return structuredClone(thread);
        }
        case "cancel_turn":
          if (t) {
            t.running = false;
            const nextId = t.items.reduce((m, i) => Math.max(m, i.id), 0) + 1;
            t.items.push({ type: "turn", id: nextId, ts: Date.now(), stopReason: "cancelled" });
            save();
          }
          return;
        case "send_prompt": run(t, args.text, args.displayText); return;
        case "bot_rollback_brain_turn": {
          if (!t || !t.botBrain) throw Error("找不到指定 Bot 大脑会话");
          const after = Number(args.afterItemId || 0);
          t.items = t.items.filter(i => i.id <= after);
          t.running = false;
          save();
          return;
        }
        case "bot_work_status": {
          if (!t || t.owner !== args.botId || t.id === window.routeUnavailable) return null;
          const turn = t.items.find(i => i.type === "turn" && i.id > args.after);
          const slice = turn ? t.items.filter(i => i.id > args.after && i.id < turn.id) : [];
          const lastAsst = [...slice].reverse().find(i => i.type === "assistant" && i.text?.trim());
          const lastErr = [...slice].reverse().find(i => i.type === "system" && i.level === "error" && i.text?.trim());
          return {
            cwd:t.cwd, reasoningEffort:t.reasoningEffort, confirmed: "test/resolved/variant/high", running: t.running, cursor: t.items.length, target: { agentKind: t.agentKind, model: t.model },
            report: turn ? { id: turn.id, answer: lastAsst?.text || "", reason: turn.stopReason, ...(lastErr ? { error: lastErr.text } : {}) } : null,
          };
        }
        default: if (/^(list_|get_logs|get_relay_inbox|migrate_|get_prompt_history)/.test(cmd)) return [];
          return null;
      }
    },
  };
}
