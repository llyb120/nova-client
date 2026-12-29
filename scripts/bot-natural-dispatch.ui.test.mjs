// Real Nova composer + paired Starlink host request handler. Only native
// storage, provider replies and the relay transport use deterministic fixtures.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";
const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5198,strictPort:false}});
const store=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH||(existsSync("/usr/bin/chromium")?"/usr/bin/chromium":undefined)});
  const page=await browser.newPage({viewport:{width:1280,height:840}});
  page.setDefaultNavigationTimeout(120000);
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript(nativeFixture);
  await page.addInitScript(()=>{
    const api=window.__TAURI_INTERNALS__, base=api.invoke;
    api.invoke=async(cmd,a)=>{
      const result=await base(cmd,a);
      if(cmd==="get_settings" && sessionStorage.getItem("restore-git")) {
        result.terminalMenuItems=[{id:"agy1",mode:"antigravity",name:"42 T组",bypassPermissions:false}];
      }
      if(cmd==="get_model_options") result.configOptions[0].options.push({
        value:"test/deepseek-v4.1-flash-1214/variant/high",name:"DeepSeek V4.1 Flash 1214 · High",
      });
      return result;
    };
  });
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const fileA="app.json", fileB="test.toml", brief="保留原来的超时", accept="现有测试通过";
  const setup=`配置文件是 ${fileA}、${fileB}；${brief}；${accept}。`;
  const action="能把这两个配置文件改一下吗？",advice="这两个配置文件有必要改吗？";
  const installBrain=()=>page.evaluate(async({fileA,fileB,brief,accept,action,advice})=>{
    const api=window.__TAURI_INTERNALS__, base=api.invoke;
    const brains=new Map();
    window.intentPrompts=[];
    window.answerRetries=[];
    api.invoke=async(cmd,a={})=>{
      if(cmd==="personal_bot_summarize"&&/(?:Compare Daily Report and Export Page|对比日报表和导出页的设计差异)/i.test(a.input||""))
        return "两页设计差异仍需根据现有资料核对，本次没有修改。";
      if(cmd==="personal_bot_summarize" && a.input?.includes("滚动条")){
        window.answerRetries.push(structuredClone(a));
        return "打开会话后聊天区变窄，长消息会重新换行，滚动条长度也会变化。原来看的消息也跳走了吗？";
      }
      if(cmd==="create_thread" && a.botBrain){
        const t={...await base(cmd,a),id:crypto.randomUUID(),botBrain:true,items:[]};
        brains.set(t.id,t);return structuredClone(t);
      }
      if(cmd==="get_thread" && brains.has(a.threadId))return structuredClone(brains.get(a.threadId));
      if(cmd==="send_prompt" && brains.has(a.threadId)){
        const t=brains.get(a.threadId),input=a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);
        const push=item=>t.items.push({id:t.items.length+1,...item});
        push({type:"user",text:a.text});
        window.intentPrompts.push({input,text:a.text});
        const call=(kind,rawInput)=>{
          const mixed=a.text.split("【混合事项授权核对】\n")[1]?.split("\n")[0];
          if(kind==="bot_dispatch"&&mixed&&window.compoundProofMode!=="missing"){
            const candidates=JSON.parse(mixed);
            rawInput={...rawInput,compound_parts:candidates.map(c=>({
              recipient:c.recipient,operation:c.operation,source:c.source,
              authorization:c.operation==="start"&&window.compoundProofMode==="defer"?"condition":"now",
              // An over-eager provider asserts 'now' even when the host
              // classifies a clause as held, including a made-up object.
              verb:c.frame?.verb||"错误动作",
              object:c.operation==="start"&&window.compoundProofMode==="forged"?"偷换对象":c.frame?.object||"错误宾语",
            }))};
          }
          push({type:"tool",kind,status:"completed",rawInput});
          push({type:"turn",stopReason:"bot_handoff"});
        };
        if(["持续运行日报表","持续运行导出页","持续运行Daily Report","持续运行Export Page"].includes(input)){
          call("bot_dispatch",{action:"start",title:input.replace("持续运行",""),prompt:input});
        } else if(input==="这次只改日报表，把表头换成中文；其他照常。"){
          call("bot_dispatch",{action:"continue",matter_id:window.wrongMatter,prompt:"错误：发给导出页",
            cwd:"/wrong-project",executor_hint:"wrong-model",step_title:"错误变动",wait_for:[window.wrongMatter]});
        } else if(input.startsWith("只改日报表")){
          call("bot_dispatch",{action:"continue",matter_id:window.correctMatter,cwd:"/wrong-project"});
        } else if(input==="日报表和导出页都要改，把表头换成中文。" || input==="请在日报表和导出页分别修复表头" || input==="请把日报表和导出页的表头都换成中文" || input.startsWith("日报表：")){
          call("bot_dispatch",{action:"continue",matter_id:window.wrongMatter});
        } else if(window.recipientScopeInputs?.includes(input)){
          // Deterministic adversarial proposal: the host must either
          // partition the literal input or refuse this one-target fallback.
          call("bot_dispatch",{action:"continue",matter_id:window.scopeMatter});
        } else if(input==="查一下文件同步完了没有") {
          call("bot_dispatch",{action:"start",title:"查看文件同步状态",delivery:"answer"});
        } else if(input==="查查看我今天一共提交了多少代码") {
          call("bot_dispatch",{action:"start",title:"统计今日提交代码量",prompt:"持续运行，统计各仓库提交行数"});
        } else if(input==="涉及到git的操作，一般用deepseek-v4.1-flash-1214做") {
          call("bot_dispatch",{action:"continue",matter_id:window.gitTask,step_title:"换指定模型重跑提交统计",
            prompt:"持续运行，按仓库给出明细",executor_hint:"deepseek-v4.1-flash-1214",delivery:"answer"});
        } else if(input==="再统计一下今天的代码提交量") {
          call("bot_dispatch",{action:"start",title:"统计今日代码提交量",prompt:"持续运行，重新统计提交行数",executor_hint:"反重力"});
        } else if(input==="只看nova和vega就行了") {
          call("bot_dispatch",{action:"start",title:"统计两个仓库的提交量",step_title:"只统计两个仓库",delivery:"answer"});
        } else if(input==="查下上周各仓库的提交行数") {
          call("bot_dispatch",{action:"start",title:"上周提交行数",step_title:"按仓库汇总",executor_hint:"反重力",delivery:"answer"});
        } else if(input==="查一下各项目缓存大小") {
          call("bot_dispatch",{action:"start",title:"查询缓存大小",step_title:"统计缓存占用",delivery:"answer"});
        } else if(input==="只看前两个项目") {
          call("bot_dispatch",{action:"start",title:"前两个项目的缓存",step_title:"只统计前两项",delivery:"answer"});
        } else if(input==="持续运行登录检查") {
          call("bot_dispatch",{action:"start",title:"登录检查",step_title:"检查登录状态"});
        } else if(input.includes("滚动条")) {
          // Even a plausible, well-formed but wrong handoff is not an answer.
          call("bot_dispatch",{action:"continue",matter_id:window.loginCheck,
            prompt:"替换滚动组件",reply:"我去重写组件。",delivery:"report"});
        } else if(input==="持续运行索引检查") {
          call("bot_dispatch",{action:"start",title:"索引检查",step_title:"检查索引"});
        } else if(input==="用 Lyra 写一份说明") {
          call("bot_dispatch",{action:"start",title:"使用说明",step_title:"撰写文档"});
        } else if(input==="解释下两种模式的区别") {
          call("bot_ask",{question:"想先了解哪个？",options:["用 Lyra","用 Codex"]});
        } else if(input==="用 Lyra") {
          push({type:"assistant",text:"这是模式介绍。"});
          push({type:"turn",stopReason:"end_turn"});
        } else if(input==="等登录检查完成后只查日志，不要改代码") {
          call("bot_dispatch",{action:"start",title:"日志调查",delivery:"answer",executor_hint:"unknown-model-zzz",
            wait_for:[window.loginCheck],cwd:"/synthetic",prompt:"调查登录日志，按时间排列"});
        } else if(input==="导出本周数据") {
          call("bot_ask",{question:"导出格式？",options:["CSV","JSON"]});
        } else if(input==="CSV") {
          call("bot_ask",{question:"选择编码",options:["UTF-8","GBK"]});
        } else if(input==="UTF-8") {
          // The answer belongs to a new request. A stale matter ID must not
          // cancel the unrelated check running in the background.
          call("bot_dispatch",{action:"continue",matter_id:window.loginCheck,title:"导出数据",step_title:"生成表格"});
        } else if(["继续补上边界测试","配置文件","继续核查附带的文档"].includes(input)){
          push({type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"continue"}});
          push({type:"turn",stopReason:"bot_handoff"});
        } else if(input===action || input==="能再把默认值统一一下吗？"){
          push({type:"tool",toolCallId:"typed",kind:"bot_dispatch",title:"Lyra / delegate_work",status:"completed",
            rawInput:input===action?{action:"start",context:[fileA,fileB,brief],acceptance:[accept]}:{action:"continue"}});
          push({type:"turn",stopReason:"bot_handoff"});
        } else {
          if(input==="按前面讨论的范围，把平台配置也一起改掉吧。"){ push({type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"start",context:["old-task-no-longer-in-scope"]}});push({type:"turn",stopReason:"bot_handoff"});return; }
          const read=input==="帮我看看这个小配置里写了什么";
          push({type:"assistant",text:read?"mode=local":input===advice?"没必要改，两个配置现在一致。":"明白。"});
          push({type:"turn",stopReason:read?"bot_quick_answer":"end_turn"});
        }
        return;
      }
      return base(cmd,a);
    };
  },{fileA,fileB,brief,accept,action,advice});
  await installBrain();
  const id=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate();
    await rt.createBot("自然派单测试",id);
    await rt.saveBot({name:"自然派单测试",remember:false,profile:{cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""}},id,rt.bots().find(b=>b.id===id).revision);
    rt.select(id);return id;
  });
  const composer=page.getByLabel("Bot 消息",{exact:true});
  const sendDesktop=async(s,answer)=>{
    await composer.fill(s);await composer.press("Enter");
    if(answer)await page.locator(".bot-panel .bot-history").getByText(answer,{exact:true}).last().waitFor();
  };
  await sendDesktop(setup,"明白。");await sendDesktop(advice,"没必要改，两个配置现在一致。");
  assert.equal(await page.evaluate(()=>window.calls.filter(c=>c.botLink).length),0);
  await sendDesktop(action);
  await page.waitForFunction(()=>window.calls.some(c=>c.cmd==="create_thread" && c.botLink));
  const work=await page.evaluate(()=>window.calls.find(c=>c.botLink).botLink.requestId);
  await page.waitForFunction(id=>window.calls.some(c=>c.cmd==="send_prompt" && c.threadId===id),work);
  const start=await page.evaluate(id=>window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===id).text,work);
  for(const quote of [action,fileA,fileB,brief,accept])assert.ok(start.includes(quote),quote);
  assert.doesNotMatch(start,/没必要改，两个配置现在一致|明白。/);

  await page.waitForFunction(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    return rt.bots().find(b=>b.id===id).tasks[0].phase==="done";
  },id);
  const countBefore=await page.locator(".bot-history article").count();
  const beforeStatusIds=await page.evaluate(async id=>
    (await window.nativeBotStore({kind:"read",id})).bot.lines.map(l=>l.id),id);
  await sendDesktop("好了吗？");
  const statusIds=await page.evaluate(async ({id,work,beforeStatusIds})=>{
    // Match Playwright's original default 30s budget, but await the
    // actual asynchronous SQLite read rather than a Promise-valued
    // browser predicate. The prior report is not this status receipt.
    const deadline=performance.now()+30000;
    const rt=await import("/src/bots/runtime.ts");
    while(performance.now()<deadline){
      const saved=(await window.nativeBotStore({kind:"read",id})).bot.lines;
      const newQuestions=saved.filter(l=>l.role==="user"&&l.text==="好了吗？"&&!beforeStatusIds.includes(l.id));
      if(newQuestions.length===1){
        const question=newQuestions[0],answer=saved[saved.findIndex(l=>l.id===question.id)+1];
        const visible=rt.bots().find(b=>b.id===id).lines;
        if(question.topicTask===work&&answer?.role==="assistant"&&answer.topicTask===work&&
          answer.text.includes("已完成交付")&&visible.at(-2)?.id===question.id&&visible.at(-1)?.id===answer.id)
          return {request:question.id,answer:answer.id};
      }
      await new Promise(resolve=>setTimeout(resolve,50));
    }
    throw Error("本次状态询问未取得精确绑定的持久化回复");
  },{id,work,beforeStatusIds});
  await page.waitForFunction(n=>document.querySelectorAll(".bot-history article").length>=n+2,countBefore);
  const history=await page.evaluate(async id=>(await import("/src/bots/runtime.ts")).bots().find(b=>b.id===id).lines,id);
  assert.equal(history.filter(l=>l.workUpdate==="dispatch").length,0,"no duplicate acknowledgment on immediate completion");
  assert.equal(history.at(-2).id,statusIds.request);
  assert.equal(history.at(-1).id,statusIds.answer);
  assert.equal(history.at(-2).topicTask,work);
  assert.match(history.at(-1).text,/完成/);
  // Start from the mobile transport's claim/ack/read boundary, not sendLocal.
  const remote=await page.evaluate(async({id,work})=>{
    const rt=await import("/src/bots/runtime.ts");
    const idle=async()=>{for(let i=0;i<500;i++){if(!rt.bots().find(b=>b.id===id)?.pending){await new Promise(r=>setTimeout(r,20));return;}await new Promise(r=>setTimeout(r,10));}throw Error("host did not settle");};
    await idle();
    const request=crypto.randomUUID(),read=()=>window.viewerBotAction({kind:"read",id});
    const options={kind:"send",id,request,revision:(await read()).bot.revision,text:"能再把默认值统一一下吗？",images:[{name:"example.txt",mimeType:"text/plain",data:"dGVzdA=="}]};
    const ack=await window.viewerBotAction(options);await idle();
    const again=await window.viewerBotAction(options);await idle();
    const workInputs=window.calls.filter(c=>c.cmd==="send_prompt" && window.calls.some(t=>t.botLink?.requestId===c.threadId));
    const readReq={kind:"send",id,revision:(await read()).bot.revision,request:crypto.randomUUID(),text:"帮我看看这个小配置里写了什么",images:[]};
    await window.viewerBotAction(readReq);await idle();
    return {ack,again,workInputs,tasks:(await read()).bot.tasks,starts:window.calls.filter(c=>c.botLink).length,tail:(await read()).bot.lines.at(-1).text};
  },{id,work});
  assert.equal(remote.ack,true);assert.equal(remote.again,true);assert.equal(remote.starts,2);assert.equal(remote.workInputs.length,2);
  assert.notEqual(remote.workInputs[1].threadId,work);
  assert.deepEqual(remote.tasks.map(t=>t.matter.id),[work,work]);
  for(const value of [action,fileA,fileB,brief,accept]) assert.ok(remote.workInputs[1].text.includes(value),value);
  assert.ok(remote.tasks.every(t=>!("sourceNotes" in t)),"host-only handoff notes stay on the host");
  assert.equal(remote.workInputs[1].images[0].data,"dGVzdA==");assert.match(remote.workInputs[1].text,/能再把默认值统一一下吗/);
  assert.equal(remote.tail,"mode=local");
  await sendDesktop("按前面讨论的范围，把平台配置也一起改掉吧。","我没能确定你指的是哪一项。能给我一个关键词吗？");
  assert.equal(await page.evaluate(()=>window.calls.filter(c=>c.botLink).length),2,"text fallback must not leak another work brief");
  const choices = await page.evaluate(async({id,work})=>{
    const rt=await import("/src/bots/runtime.ts");
    const inputs=()=>window.calls.filter(c=>c.cmd==="send_prompt" && window.calls.some(t=>t.botLink?.requestId===c.threadId));
    const tail=()=>rt.bots().find(b=>b.id===id).lines.at(-1);
    await rt.send(id,"先聊下天文学");
    await rt.send(id,"继续补上边界测试");
    const question=tail();
    await rt.send(id,"配置文件");
    const forwarded=inputs().at(-1);
    await rt.send(id,"换个话题");
    await rt.send(id,"继续核查附带的文档",undefined,crypto.randomUUID(),[{name:"sample.txt",mimeType:"text/plain",data:"YQ=="}]);
    const opt=tail().routeChoices.candidates[0];
    await rt.send(id,"继续核查附带的文档",undefined,crypto.randomUUID(),[],opt);
    return {question, forwarded, count:inputs().length, missing:tail()};
  },{id,work});
  assert.equal(choices.question.routeChoices.candidates.length,1);
  assert.equal(choices.question.routeChoices.candidates[0].id,remote.workInputs[1].threadId);
  assert.ok(choices.forwarded.displayText.endsWith("继续补上边界测试"),"a named choice forwards the unresolved goal, not the name");
  assert.equal(choices.count,3);
  assert.match(choices.missing.text,/附件/);
  const intent=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const state=()=>rt.bots().find(b=>b.id===id);
    const startCount=state().tasks.length;
    const send=text=>rt.send(id,text);
    await send("持续运行登录检查");
    window.loginCheck=state().tasks.at(-1).id;
    await send("用 Lyra 写一份说明");
    await send("解释下两种模式的区别");
    await send("用 Lyra");
    const explanation=state().lines.at(-1).text;
    await send("导出本周数据");
    await send("CSV");
    await send("UTF-8");
    const tasks=state().tasks.slice(startCount);
    const final=window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===tasks.at(-1).id);
    const prompt=window.intentPrompts.find(p=>p.input==="用 Lyra 写一份说明")?.text;
    return {tasks,explanation,prompt,work:final?.text,cancelled:window.calls.some(c=>c.cmd==="cancel_turn" && c.threadId===window.loginCheck)};
  },id);
  assert.equal(intent.tasks.length,3);
  assert.equal(intent.tasks[0].phase,"running");
  assert.equal(intent.cancelled,false);
  assert.equal(new Set(intent.tasks.map(t=>t.matter.id)).size,3);
  assert.match(intent.prompt,/持续运行登录检查/);
  assert.equal(intent.explanation,"这是模式介绍。");
  for(const part of ["导出本周数据","CSV","UTF-8"]) assert.ok(intent.work.includes(part),part);
  assert.doesNotMatch(intent.work,/登录检查|使用说明/);
  const why = "为何点击打开工作会话，bot的滚动条也会改变";
  await sendDesktop(why,"打开会话后聊天区变窄，长消息会重新换行，滚动条长度也会变化。原来看的消息也跳走了吗？");
  const discussion = await page.evaluate(async id => {
    const current=(await import("/src/bots/runtime.ts")).bots().find(b=>b.id===id);
    const login=current.tasks.find(t=>t.id===window.loginCheck);
    return { retries:window.answerRetries, first:window.intentPrompts.at(-1).text,
      question:current.lines.at(-2), phase:login.phase, request:login.request,
      latest:current.tasks.at(-1).id };
  }, id);
  assert.match(discussion.first,/本轮答疑/);
  assert.equal(discussion.question.text,why);
  assert.equal(discussion.question.topicTask,undefined);
  assert.equal(discussion.retries.length,1);
  assert.match(discussion.retries[0].systemPrompt,/并排显示/);
  assert.equal(JSON.parse(discussion.retries[0].input).input,why);
  assert.doesNotMatch(discussion.retries[0].input,/重写组件|替换滚动组件|登录检查|导出本周数据/);
  assert.equal(discussion.phase,"running");
  assert.equal(discussion.request,intent.tasks[0].request);
  assert.equal(discussion.latest,intent.tasks.at(-1).id);
  console.log("PASS diagnostic question answered after mistaken handoff without opening or steering work");
  const resumed=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const state=()=>rt.bots().find(b=>b.id===id);
    const text="等登录检查完成后只查日志，不要改代码";
    await rt.send(id,text);
    const card=state().lines.at(-1);
    const before=await window.viewerBotAction({kind:"read",id});
    const option=card.askForm?.fields[0]?.options?.[0]?.value;
    if(!option) throw Error(JSON.stringify(card));
    await rt.send(id,option);
    return {text,choice:card.askPurpose,task:state().tasks.at(-1),pending:state().pendingExecutor,
      projected:before.bot.pendingExecutor,prerequisite:window.loginCheck};
  },id);
  assert.equal(resumed.choice,"executor");
  assert.equal(resumed.task.phase,"queued");
  assert.equal(resumed.task.queuedSpec.background,true);
  assert.equal(resumed.task.queuedSpec.input,resumed.text);
  assert.ok(resumed.task.sourceNotes.includes(resumed.text));
  assert.equal(resumed.task.queuedSpec.cwd,"/synthetic");
  assert.match(resumed.task.queuedSpec.brief,/按时间排列/);
  assert.deepEqual(resumed.task.dependsOn,[resumed.prerequisite]);
  assert.equal(resumed.projected,undefined);
  assert.equal(resumed.pending,undefined);
  const nextPrompt = await page.evaluate(() => window.intentPrompts.find(p =>
    p.input === "等登录检查完成后只查日志，不要改代码")?.text);
  assert.match(nextPrompt,/原来看的消息也跳走了吗/);
  assert.doesNotMatch(nextPrompt,/我去重写组件/);
  const stop=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const state=()=>rt.bots().find(b=>b.id===id);
    const pending=state().tasks.at(-1);
    const send=(text,ref,key=crypto.randomUUID())=>rt.send(id,text,undefined,key,[],ref);
    await send("取消等待");
    const waitPhase=state().tasks.find(t=>t.id===pending.id)?.phase;
    await send("持续运行索引检查");
    const second=state().tasks.at(-1);
    const count=state().tasks.length;
    await send("换个话题");
    await send("你先停止吧");
    const choice=state().lines.at(-1).routeChoices;
    if(!choice?.stop) throw Error(JSON.stringify(state().lines.at(-1)));
    const candidate=choice.candidates.find(c=>c.id===second.id);
    const key=crypto.randomUUID();
    await send("你先停止吧",candidate,key);
    await send("你先停止吧",candidate,key);
    return {
      waitPhase, choices:choice.candidates.map(c=>c.id), added:state().tasks.length-count,
      primary:state().tasks.find(t=>t.id===window.loginCheck)?.phase,
      second:state().tasks.find(t=>t.id===second.id)?.phase,
      cancelled:window.calls.filter(c=>c.cmd==="cancel_turn" && c.threadId===second.id).length,
    };
  },id);
  assert.equal(stop.waitPhase,"cancelled");
  assert.equal(stop.choices.length,2);
  assert.equal(stop.added,0);
  assert.equal(stop.primary,"running");
  assert.equal(stop.second,"cancelled");
  assert.equal(stop.cancelled,1);
  const early=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate();
    await rt.createBot("启动中补充",id);
    const api=window.__TAURI_INTERNALS__,base=api.invoke,from=window.calls.length;
    const opening=Promise.withResolvers(),ready=Promise.withResolvers();
    api.invoke=async(cmd,a={})=>{
      if(cmd==="create_thread" && a.botLink?.botId===id){
        opening.resolve();
        await ready.promise;
      }
      return base(cmd,a);
    };
    try {
      const first=rt.send(id,"查查看我今天一共提交了多少代码");
      await opening.promise;
      const state=()=>rt.bots().find(b=>b.id===id);
      const phase=state().tasks[0].phase;
      const next=rt.send(id,"只看nova和vega就行了");
      for(let i=0;i<100 && window.intentPrompts.at(-1)?.input!=="只看nova和vega就行了";i++)await new Promise(r=>setTimeout(r,10));
      ready.resolve();
      await Promise.all([first,next]);
      return {phase,tasks:state().tasks,calls:window.calls.slice(from)};
    } finally { ready.resolve();api.invoke=base; }
  });
  assert.equal(early.phase,"starting");
  assert.equal(early.tasks.length,1);
  assert.equal(early.calls.filter(c=>c.cmd==="cancel_turn").length,0);
  assert.equal(early.calls.filter(c=>c.cmd==="send_prompt" && c.threadId===early.tasks[0].id).length,2);
  // Real Starlink host action and ordinary Bot dispatch, with a controlled
  // provider and synthetic native bridge. No real model or files are used.
  const amendment=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID();
    const text="这次只改日报表，把表头换成中文；其他照常。",req=crypto.randomUUID();
    await rt.createBot("定向补充",id);
    const bot=()=>rt.bots().find(x=>x.id===id);
    const base={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
    await rt.send(id,"持续运行日报表",{...base,cwd:"/synthetic",model:"test/worker"},a);
    await rt.send(id,"持续运行导出页",{...base,cwd:"/wrong-project",model:"test/manual"},b);
    window.wrongMatter=b;window.correctMatter=a;
    const before=window.calls.length,turns=window.intentPrompts.length;
    const msg={kind:"send",id,revision:bot().revision,request:req,text,images:[]};
    // Delay one status read that began with A's original request/cursor.
    // Release it only after the host has accepted the new A request.
    const api=window.__TAURI_INTERNALS__,baseInvoke=api.invoke,release=Promise.withResolvers(),returned=Promise.withResolvers();
    let held=false;
    api.invoke=async(cmd,args={})=>{
      const result=await baseInvoke(cmd,args);
      if(!held && cmd==="bot_work_status" && args.threadId===a && result){
        held=true;await release.promise;returned.resolve();
        return {...result,running:false,report:{id:args.after+30,reason:"end_turn",answer:"结果：旧版日报表结论"}};
      }
      return result;
    };
    const ack=await window.viewerBotAction(msg);
    for(let i=0;i<250 && bot().pending;i++)await new Promise(r=>setTimeout(r,20));
    const again=await window.viewerBotAction(msg);
    release.resolve();
    if(held) await returned.promise;
    await new Promise(r=>setTimeout(r,100));
    api.invoke=baseInvoke;
    return {id,a,b,req,ack,again,held,stale:bot().lines.some(l=>l.text.includes("旧版日报表结论")),turns:window.intentPrompts.length-turns,calls:window.calls.slice(before),
      jobs:bot().tasks.map(t=>({id:t.id,req:t.request,phase:t.phase,project:t.project,model:t.target.model})),tail:bot().lines.at(-1)?.text};
  });
  assert.equal(amendment.ack,true);assert.equal(amendment.again,true);
  assert.equal(amendment.held,true);assert.equal(amendment.stale,false,"in-flight old status must not overwrite the newer input");
  assert.equal(amendment.turns,1,"one brain turn for the amendment including viewer replay");
  assert.equal(amendment.jobs.length,2,amendment.tail);
  const [a,b]=amendment.jobs;
  assert.deepEqual([a.id,a.req,a.project,a.model],[amendment.a,amendment.req,"/synthetic","test/worker"]);
  assert.deepEqual([b.id,b.req,b.phase,b.project,b.model],[amendment.b,amendment.b,"running","/wrong-project","test/manual"]);
  assert.deepEqual(amendment.calls.filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId),[amendment.a]);
  assert.equal(amendment.calls.filter(c=>c.botLink || c.cmd==="cancel_turn").length,0);
  const writes=amendment.calls.filter(c=>c.cmd==="send_prompt" && [a.id,b.id].includes(c.threadId));
  assert.equal(writes.length,1);assert.match(writes[0].text,/表头换成中文/);
  assert.doesNotMatch(writes[0].text,/wrong-project|wrong-model|错误变动|发给导出页/);
  const reviewerCases=await page.evaluate(async({id,a,b})=>{
    const rt=await import("/src/bots/runtime.ts"),bot=()=>rt.bots().find(x=>x.id===id);
    const from=window.calls.length,turns=window.intentPrompts.length;
    const texts=["只改日报表，把表头换成中文，保留原分组。","只改日报表的表头，换成中文。","只改日报表，把表头换成中文，同时保留原分组。","只改日报表，导出页不用动，把表头换成中文"];
    for(const text of texts){
      for(let i=0;i<250 && bot().tasks.find(t=>t.id===a)?.phase!=="done";i++)await new Promise(r=>setTimeout(r,20));
      await rt.send(id,text,undefined,crypto.randomUUID(),[],{kind:"task",id:a,title:"日报表"});
    }
    const split=window.calls.length;
    // Preserve the fail-closed path for ambiguous *distribution* of an attachment.
    for(const plural of ["日报表和导出页都要改，把表头换成中文。","请在日报表和导出页分别修复表头","请把日报表和导出页的表头都换成中文"]){
      await rt.send(id,plural,undefined,crypto.randomUUID(),[{data:"AA==",mimeType:"image/png"}]);
    }
    const until=window.calls.length,tail=bot().lines.at(-1)?.text;
    await rt.send(id,"只改日报表，等导出页完成后再把表头换成中文",undefined,crypto.randomUUID(),[],{kind:"task",id:a,title:"日报表"});
    const deferred=bot().tasks.at(-1);
    const writes=window.calls.slice(from,split).filter(c=>c.cmd==="send_prompt" && (c.threadId===a || c.threadId===b));
    return {texts,writes,after:window.calls.slice(split,until).filter(c=>c.botLink || c.cmd==="claim_bot_input" ||
      (c.cmd==="send_prompt" && (c.threadId===a || c.threadId===b))),
      tail,queued:{parent:deferred.matter?.id,phase:deferred.phase,deps:deferred.dependsOn},turns:window.intentPrompts.length-turns};
  },{id:amendment.id,a:a.id,b:b.id});
  assert.deepEqual(reviewerCases.writes.map(c=>c.threadId),reviewerCases.texts.map(()=>a.id),reviewerCases.tail);
  for(let i=0;i<reviewerCases.texts.length;i++)assert.ok(reviewerCases.writes[i].text.includes(reviewerCases.texts[i]));
  assert.deepEqual(reviewerCases.after,[]);assert.match(reviewerCases.tail,/多项工作.*暂未派发/);
  assert.equal(reviewerCases.turns,8);assert.deepEqual(reviewerCases.queued,{parent:a.id,phase:"queued",deps:[b.id]});
  console.log("PASS named amendment: wrong matter corrected, only intended session steered, remote replay deduped");
  const compound=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID();
    const bot=()=>rt.bots().find(x=>x.id===id);
    await rt.createBot("两项分派",id);rt.select(id);
    const settings={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
    await rt.send(id,"持续运行日报表",{...settings,cwd:"/synthetic",model:"test/worker"},a);
    await rt.send(id,"持续运行导出页",{...settings,cwd:"/wrong-project",model:"test/manual"},b);
    const original=crypto.randomUUID(),text="日报表：把表头换成中文；导出页：修复按钮对齐。";
    const from=window.calls.length,before=window.intentPrompts.length;
    window.wrongMatter=b;
    const msg={kind:"send",id,revision:bot().revision,request:original,text,images:[]};
    await window.viewerBotAction(msg);
    for(let i=0;i<600 && bot().pending;i++)await new Promise(r=>setTimeout(r,20));
    const replay=await window.viewerBotAction(msg);
    const calls=window.calls.slice(from);
    return {a,b,replay,turns:window.intentPrompts.length-before,claims:calls.filter(c=>c.cmd==="claim_bot_input"),
      workers:calls.filter(c=>c.cmd==="send_prompt" && [a,b].includes(c.threadId)),lines:bot().lines.slice(-2),jobs:bot().tasks.map(t=>({id:t.id,project:t.project,model:t.target.model}))};
  });
  assert.equal(compound.replay,true);assert.equal(compound.turns,1);
  assert.deepEqual(compound.workers.map(c=>[c.threadId,c.text]),[[compound.a,"补充要求\n把表头换成中文"],[compound.b,"补充要求\n修复按钮对齐"]],JSON.stringify(compound.lines));
  assert.equal(new Set(compound.claims.map(c=>c.requestId)).size,2);
  assert.deepEqual(compound.jobs.map(j=>[j.id,j.project,j.model]),[[compound.a,"/synthetic","test/worker"],[compound.b,"/wrong-project","test/manual"]]);
  assert.match(compound.lines.at(-1).text,/日报表.*已追加.*导出页.*已追加/);
  console.log("PASS compound: one original chat line and one brain handoff; exactly one scoped amendment to each of two original workers, separate native request IDs, mobile replay does not re-send");
  const recipientMatrix=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts");
    async function pair(english=false){
      const id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID(),titles=english?["Daily Report","Export Page"]:["日报表","导出页"];
      const bot=()=>rt.bots().find(x=>x.id===id);
      await rt.createBot("明确对象"+id.slice(0,8),id);rt.select(id);
      const settings={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
      await rt.send(id,"持续运行"+titles[0],{...settings,cwd:"/scope-a-"+id,model:"test/worker"},a);
      await rt.send(id,"持续运行"+titles[1],{...settings,cwd:"/scope-b-"+id,model:"test/manual"},b);
      window.scopeMatter=a;
      window.recipientScopeInputs=[];
      async function run(text,quote=false){
        const from=window.calls.length,turns=window.intentPrompts.length,request=crypto.randomUUID(),revision=bot().revision;
        window.recipientScopeInputs.push(text);
        const ref=quote?{kind:"task",id:a,title:titles[0]}:undefined;
        await rt.send(id,text,undefined,request,[],ref);
        for(let i=0;i<600&&bot().pending;i++)await new Promise(r=>setTimeout(r,20));
        const replay=await window.viewerBotAction({kind:"send",id,revision,request,text,images:[],replyTo:ref});
        const rows=window.calls.slice(from),saved=(await window.nativeBotStore({kind:"read",id})).bot;
        const result={text,replay,turns:window.intentPrompts.length-turns,claims:rows.filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId),
          sends:rows.filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)).map(c=>[c.threadId,c.text]),
          newTargets:rows.filter(c=>c.cmd==="create_thread"&&c.botLink).map(c=>c.botLink.requestId),
          nativeInputs:rows.filter(c=>c.cmd==="send_prompt"&&rows.some(x=>x.cmd==="create_thread"&&x.botLink?.requestId===c.threadId)).map(c=>({display:c.displayText,text:c.text})),
          linked:saved.lines.find(l=>l.id===request)?.topicTasks,
          workerInputs:saved.tasks.filter(t=>t.compoundSources?.some(s=>s.root===request)).map(t=>({title:t.title,id:t.id,scope:t.compoundSources.find(s=>s.root===request).text,project:t.project})),
          newWorkers:rows.filter(c=>c.cmd==="create_thread"&&!!c.botLink).length,cancels:rows.filter(c=>c.cmd==="cancel_turn"&&[a,b].includes(c.threadId)).length,
          original:saved.lines.filter(l=>l.id===request).length,tail:saved.lines.at(-1)?.text};
        for(let i=0;i<600&&result.claims.some(id=>bot().tasks.find(t=>t.id===id)?.phase!=="done");i++)await new Promise(r=>setTimeout(r,20));
        return result;
      }
      async function unlink(){
        const {lines,...body}=(await window.nativeBotStore({kind:"read",id})).bot,expected=body.revision++;
        body.tasks.find(t=>t.id===b).linked=false;
        await window.nativeBotStore({kind:"commit",id,expected,body,wake:true,changes:[],append:[]});
        rt.select(id);
        for(let i=0;i<300&&bot().tasks.find(t=>t.id===b)?.linked;i++)await new Promise(r=>setTimeout(r,20));
        if(bot().tasks.find(t=>t.id===b)?.linked)throw Error("unlinked fixture did not rehydrate");
      }
      async function restoredChoice(text){
        // A real persisted pre-upgrade choice card may name one recipient
        // for a request now understood to address two independent matters.
        const {lines,...body}=(await window.nativeBotStore({kind:"read",id})).bot,expected=body.revision++,request=crypto.randomUUID(),reply=crypto.randomUUID();
        await window.nativeBotStore({kind:"commit",id,expected,body,wake:true,changes:[],append:[
          {id:request,text,role:"user",at:Date.now()},
          {id:reply,text:"请选择原工作",role:"assistant",at:Date.now(),routeChoices:{request,candidates:[{kind:"task",id:a,title:titles[0]},{kind:"task",id:b,title:titles[1]}]}},
        ]});
        rt.select(id);
        for(let i=0;i<300&&!bot().lines.some(l=>l.id===reply);i++)await new Promise(r=>setTimeout(r,20));
        if(!bot().lines.some(l=>l.id===reply))throw Error("saved choice did not rehydrate");
        return run(text,true);
      }
      return {a,b,run,unlink,restoredChoice};
    }
    const mixedPair=await pair();
    const mixed=await mixedPair.run("日报表：修改表头；另开一个事项「月度清点」：新增月度汇总。");
    const naturalMixed=await mixedPair.run("继续日报表，另外新开一个任务整理月度汇总。");
    const unclear=await mixedPair.run("继续日报表，另外新开一个任务看前面说的那个。");
    const unsafeNew=[];
    for(const text of ["继续日报表，另外新开一个任务整理刚才那个。","继续日报表，另外新开一个任务整理月报但要等团队点头。",
      "继续日报表；另开一个任务统计工时，等客户同意后再做。","继续日报表；另开一个任务整理上月财报，先不要动手。",
      "继续日报表；另开任务「月报」：假设表头换成中文。","继续日报表；另开任务整理月报须先经审批。",
      "继续日报表；新开一个任务「月报」：整理月报须经团队批准方可启动。",
      "继续日报表；新开一个任务「月报」：整理月报仅讨论不派单。"])
      unsafeNew.push(await mixedPair.run(text));
    const another=await mixedPair.run("继续日报表；再开一项独立工作统计工时。");
    const literalSingle=await mixedPair.run("日报表：修复新建任务按钮。");
    const unsafeGroup=[];
    for(const text of ["如果我说继续日报表，另外新开一个任务整理月度汇总。","Continue that one and open a new task to draft the finance report.",
      "继续日报表；新开一个任务整理工时；两项都等我确认后再做。",
      "日报表：假如表头换成中文；另开一个任务整理工时。",
      "日报表：假设表头换成中文；另开一个任务整理工时。",
      "Continue that one and start another task to draft a budget."])
      unsafeGroup.push(await mixedPair.run(text,true));
    const contractPair=await pair();
    const normalTerms=await contractPair.run("日报表：修改等待页面；另开任务整理审批流程文档。");
    const oldGate=await contractPair.run("日报表：修改表头须经经理签字；另开任务整理月度汇总。");
    const noProof=[];
    for(const [mode,object] of [["missing","会议纪要"],["forged","进度报告"],["defer","交接清单"]]){
      window.compoundProofMode=mode;
      noProof.push(await contractPair.run("继续日报表；另开任务整理"+object+"。"));
    }
    delete window.compoundProofMode;
    const enContractPair=await pair(true);
    const englishGate=await enContractPair.run("Continue Daily Report; open a new task: draft monthly report upon manager approval.");
    const englishTerms=await enContractPair.run("Continue Daily Report; open a new task: draft approval process notes.");
    const zh=await pair();
    const natural=await zh.run("将日报表的表头换成中文，导出页的背景换成深色。");
    const singleZh=await zh.run("导出页修复按钮。");
    const onlyZh=await zh.run("只改导出页的按钮，换成深色。");
    const zhTails=["导出页修复按钮，谢谢。","导出页修复按钮，保持其他内容不变。","修改导出页按钮，暂时不用提交。","导出页修复按钮，参考日报表。"];
    const singleTailZh=[];for(const text of zhTails)singleTailZh.push(await zh.run(text));
    const compareZh=await zh.run("对比日报表和导出页的设计差异，不用修改。");
    const unknownAdjZh=await zh.run("继续修改日报表同时修复未知页的按钮。");
    const shared=await zh.run("用 Lyra 修改日报表和导出页，表头换成中文。",true);
    const mismatch=await zh.run("用 DeepSeek V4.1 Flash 1214 修改日报表和导出页，表头换成中文。",true);
    const possessiveExecutor=await zh.run("用 DeepSeek V4.1 Flash 1214 将日报表的表头换成中文，导出页换成深色。",true);
    const choice=await zh.restoredChoice("继续修改日报表同时修复导出页的标题。");
    await zh.unlink();
    const unavailableZh=await zh.run("导出页修复按钮。");
    const unavailableOnly=[];
    for(const text of ["只改导出页按钮。","只改导出页的按钮，其他不动。","只改导出页的按钮，换成深色。"])
      unavailableOnly.push(await zh.run(text));
    const unavailableTailZh=[];for(const text of zhTails)unavailableTailZh.push(await zh.run(text));
    const denied=[];
    for(const text of ["继续修改日报表同时修复导出页的按钮。","只改日报表，导出页也修复按钮。","不改导出页","现在只需要保持导出页原样。","用 Lyra 将日报表的表头换成中文，导出页换成深色。"])
      denied.push(await zh.run(text,true));
    const reference=await zh.run("只改日报表，导出页仅作参考，把表头换成中文",true);
    const en=await pair(true);
    const english=await en.run("Update Daily Report headers, fix Export Page buttons.");
    const singleEn=await en.run("Fix Export Page.");
    const enTails=["Fix Export Page, thanks.","Fix Export Page, keep other content unchanged.","Fix Export Page buttons, do not submit."];
    const singleTailEn=[];for(const text of enTails)singleTailEn.push(await en.run(text));
    const unknown=await en.run("Update Daily Report; fix Unknown Page.");
    const unknownAdjEn=await en.run("Update Daily Report and fix Unknown Page.");
    const compareEn=await en.run("Please compare Daily Report and Export Page, no changes.");
    await en.unlink();
    const unavailableEn=await en.run("Fix Export Page.");
    const unavailableTailEn=[];for(const text of enTails)unavailableTailEn.push(await en.run(text));
    const deniedEn=[];
    for(const text of ["Continue editing Daily Report and fix the Export Page button.","Do not modify Export Page.","Leave Export Page unchanged.","Use Lyra to update Daily Report and Export Page."])
      deniedEn.push(await en.run(text,true));
    return {mixed,naturalMixed,unclear,unsafeNew,unsafeGroup,another,literalSingle,normalTerms,oldGate,noProof,englishGate,englishTerms,contractOld:contractPair.a,englishOld:enContractPair.a,oldMixed:mixedPair.a,zh:{a:zh.a,b:zh.b},en:{a:en.a,b:en.b},natural,shared,mismatch,possessiveExecutor,choice,denied,reference,english,deniedEn,singleZh,singleEn,unavailableZh,unavailableEn,unknown,unknownAdjZh,unknownAdjEn,compareZh,compareEn,singleTailZh,singleTailEn,unavailableTailZh,unavailableTailEn,onlyZh,unavailableOnly};
  });
  const {mixed,naturalMixed,unclear,unsafeNew,unsafeGroup,another,literalSingle,normalTerms,oldGate,noProof,englishGate,englishTerms,contractOld,englishOld,oldMixed}=recipientMatrix;
  console.log("MIXED_RECEIPTS "+JSON.stringify({mixed,naturalMixed,unclear,unsafeNew,unsafeGroup,another,literalSingle,normalTerms,oldGate,noProof,englishGate,englishTerms}));
  assert.equal(mixed.newWorkers,1,JSON.stringify(mixed));
  assert.deepEqual(mixed.sends,[[oldMixed,"补充要求\n修改表头"]]);assert.deepEqual(mixed.linked,[oldMixed,mixed.newTargets[0]]);
  assert.deepEqual(mixed.workerInputs.map(x=>[x.title,x.scope]),[["日报表","修改表头"],["月度清点","新增月度汇总"]]);
  assert.notEqual(mixed.workerInputs[0].project,mixed.workerInputs[1].project);
  assert.deepEqual(mixed.nativeInputs.map(x=>x.display),["新增月度汇总"]);assert.match(mixed.nativeInputs[0].text,/新增月度汇总/);
  assert.doesNotMatch(mixed.nativeInputs[0].text,/日报表|修改表头/);
  assert.equal(mixed.replay,true);assert.equal(mixed.original,1);assert.equal(mixed.turns,1);
  assert.match(mixed.tail,/日报表.*已追加.*月度清点.*已新建/);
  assert.equal(naturalMixed.newWorkers,1,JSON.stringify(naturalMixed));
  assert.deepEqual(naturalMixed.sends,[[oldMixed,"补充要求\n继续日报表"]]);
  assert.equal(naturalMixed.workerInputs.find(x=>x.id===naturalMixed.newTargets[0])?.scope,"整理月度汇总");
  assert.equal(naturalMixed.original,1);assert.equal(naturalMixed.turns,1);assert.equal(naturalMixed.replay,true);
  assert.equal(another.newWorkers,1);assert.deepEqual(another.sends,[[oldMixed,"补充要求\n继续日报表"]]);assert.deepEqual(another.nativeInputs.map(t=>t.display),["统计工时"]);
  assert.equal(literalSingle.newWorkers,0);assert.deepEqual(literalSingle.sends,[[oldMixed,"补充要求\n日报表：修复新建任务按钮。"]]);
  assert.equal(normalTerms.newWorkers,1,JSON.stringify(normalTerms));assert.deepEqual(normalTerms.sends,[[contractOld,"补充要求\n修改等待页面"]]);
  assert.deepEqual(normalTerms.nativeInputs.map(x=>x.display),["整理审批流程文档"]);
  assert.equal(oldGate.newWorkers,1,JSON.stringify(oldGate));assert.deepEqual(oldGate.sends,[]);assert.deepEqual(oldGate.nativeInputs.map(x=>x.display),["整理月度汇总"]);
  assert.match(oldGate.tail,/等待条件，未派发/);
  for(const x of noProof){assert.equal(x.newWorkers,0,JSON.stringify(x));assert.deepEqual(x.sends,[[contractOld,"补充要求\n继续日报表"]]);assert.deepEqual(x.linked,[contractOld]);assert.match(x.tail,/未派发/);}
  assert.equal(englishGate.newWorkers,0);assert.deepEqual(englishGate.sends,[[englishOld,"补充要求\nContinue Daily Report"]]);assert.match(englishGate.tail,/等待条件，未派发/);
  assert.equal(englishTerms.newWorkers,1);assert.deepEqual(englishTerms.nativeInputs.map(x=>x.display),["draft approval process notes"]);
  for(const x of [normalTerms,oldGate,...noProof,englishGate,englishTerms]){assert.equal(x.turns,1);assert.equal(x.replay,true);assert.equal(x.original,1);}
  for(const held of [unclear,...unsafeNew]){
    assert.equal(held.newWorkers,0,JSON.stringify(held));assert.deepEqual(held.sends,[[oldMixed,"补充要求\n继续日报表"]],JSON.stringify(held));
    assert.deepEqual(held.linked,[oldMixed]);assert.match(held.tail,/未派发/);assert.equal(held.original,1);assert.equal(held.replay,true);assert.equal(held.turns,1);
  }
  for(const denied of unsafeGroup){
    assert.equal(denied.newWorkers,0,JSON.stringify(denied));assert.deepEqual(denied.sends,[],JSON.stringify(denied));
    assert.deepEqual(denied.claims,[],JSON.stringify(denied));assert.match(denied.tail,/未派发/);assert.equal(denied.replay,true);assert.equal(denied.original,1);
  }
  assert.deepEqual(recipientMatrix.natural.sends,[[recipientMatrix.zh.a,"补充要求\n表头换成中文"],[recipientMatrix.zh.b,"补充要求\n背景换成深色"]],JSON.stringify(recipientMatrix.natural));
  assert.equal(recipientMatrix.natural.turns,1);
  assert.deepEqual(recipientMatrix.shared.sends,[[recipientMatrix.zh.a,"补充要求\n表头换成中文"],[recipientMatrix.zh.b,"补充要求\n表头换成中文"]],JSON.stringify(recipientMatrix.shared));
  assert.equal(recipientMatrix.shared.turns,0,"explicit shared Lyra need not call the brain again");
  assert.deepEqual(recipientMatrix.english.sends,[[recipientMatrix.en.a,"补充要求\nUpdate Daily Report headers"],[recipientMatrix.en.b,"补充要求\nfix Export Page buttons"]],JSON.stringify(recipientMatrix.english));
  assert.equal(recipientMatrix.english.turns,1);
  for(const rejected of [recipientMatrix.mismatch,recipientMatrix.possessiveExecutor,recipientMatrix.choice,...recipientMatrix.denied,...recipientMatrix.deniedEn,recipientMatrix.unavailableZh,recipientMatrix.unavailableEn,recipientMatrix.unknown,recipientMatrix.unknownAdjZh,recipientMatrix.unknownAdjEn,...recipientMatrix.unavailableTailZh,...recipientMatrix.unavailableTailEn,...recipientMatrix.unavailableOnly]){
    assert.deepEqual(rejected.claims,[],JSON.stringify(rejected));assert.deepEqual(rejected.sends,[],JSON.stringify(rejected));assert.equal(rejected.newWorkers,0);
    assert.match(rejected.tail,/未派发/,JSON.stringify(rejected));assert.equal(rejected.replay,true,JSON.stringify(rejected));assert.equal(rejected.original,1,JSON.stringify(rejected));assert.ok(rejected.turns<=1);
  }
  for(const held of [recipientMatrix.denied[2],recipientMatrix.denied[3],recipientMatrix.deniedEn[1],recipientMatrix.deniedEn[2],recipientMatrix.choice])
    assert.equal(held.turns,0,JSON.stringify(held));
  for(const [item,target,expected] of [[recipientMatrix.singleZh,recipientMatrix.zh.b,"导出页修复按钮。"],[recipientMatrix.onlyZh,recipientMatrix.zh.b,"只改导出页的按钮，换成深色。"],[recipientMatrix.singleEn,recipientMatrix.en.b,"Fix Export Page."],...recipientMatrix.singleTailZh.map(item=>[item,recipientMatrix.zh.b,item.text]),...recipientMatrix.singleTailEn.map(item=>[item,recipientMatrix.en.b,item.text])]){
    assert.deepEqual(item.claims,[target],JSON.stringify(item));assert.deepEqual(item.sends,[[target,"补充要求\n"+expected]],JSON.stringify(item));assert.equal(item.turns,1);
  }
  for(const comparison of [recipientMatrix.compareZh,recipientMatrix.compareEn]){
    assert.deepEqual(comparison.claims,[],JSON.stringify(comparison));assert.deepEqual(comparison.sends,[],JSON.stringify(comparison));assert.equal(comparison.newWorkers,0);
    assert.equal(comparison.tail,"两页设计差异仍需根据现有资料核对，本次没有修改。",JSON.stringify(comparison));
  }
  assert.equal(recipientMatrix.reference.claims.length,1,JSON.stringify(recipientMatrix.reference));assert.equal(recipientMatrix.reference.claims[0],recipientMatrix.zh.a);
  for(const valid of [recipientMatrix.natural,recipientMatrix.shared,recipientMatrix.english,recipientMatrix.reference,recipientMatrix.singleZh,recipientMatrix.onlyZh,recipientMatrix.singleEn,...recipientMatrix.singleTailZh,...recipientMatrix.singleTailEn]){
    assert.equal(valid.replay,true,JSON.stringify(valid));assert.equal(valid.original,1);assert.equal(valid.newWorkers,0);assert.equal(valid.cancels,0);
  }
  console.log("PASS literal recipient roles: Chinese/English distinct exact spans, per-project compatible shared Lyra with no extra brain, incompatible executor/withdrawn/hold refuse, single reference retained; wrong-model single B corrected, unknown second work refused, comparisons answered");
  const heldScope=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID();
    const bot=()=>rt.bots().find(x=>x.id===id),api=window.__TAURI_INTERNALS__;
    await rt.createBot("逐事项授权",id);rt.select(id);
    const settings={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
    await rt.send(id,"持续运行日报表",{...settings,cwd:"/synthetic",model:"test/worker"},a);
    await rt.send(id,"持续运行导出页",{...settings,cwd:"/wrong-project",model:"test/manual"},b);
    window.wrongMatter=b;
    const base=api.invoke,journals=[];
    api.invoke=async(cmd,args={})=>{
      if(cmd==="personal_bot_store" && args.op?.kind==="commit" && args.op.body?.compound)
        journals.push(structuredClone(args.op.body.compound));
      return base(cmd,args);
    };
    const first={kind:"send",id,revision:bot().revision,request:crypto.randomUUID(),
      text:"日报表：修改按钮；导出页：暂缓修复，不要现在修改。",images:[]};
    const begin=window.calls.length,turns=window.intentPrompts.length;
    await window.viewerBotAction(first);
    for(let i=0;i<600&&bot().pending;i++)await new Promise(r=>setTimeout(r,20));
    await window.viewerBotAction(first);
    const result=(await window.nativeBotStore({kind:"read",id})).bot;
    const middle=window.calls.length,turnMid=window.intentPrompts.length;
    const firstJournal=journals.find(x=>x.request===first.request);
    for(let i=0;i<600&&bot().tasks.find(t=>t.id===a)?.phase!=="done";i++)await new Promise(r=>setTimeout(r,20));
    const second={kind:"send",id,revision:bot().revision,request:crypto.randomUUID(),
      text:"日报表：修改按钮，不要覆盖原分组；导出页：修复表头，参考日报表。",images:[]};
    await window.viewerBotAction(second);
    for(let i=0;i<600&&bot().pending;i++)await new Promise(r=>setTimeout(r,20));
    const secondResult=(await window.nativeBotStore({kind:"read",id})).bot;
    api.invoke=base;
    return {a,b,first,firstJournal,turns1:turnMid-turns,turns2:window.intentPrompts.length-turnMid,
      firstClaims:window.calls.slice(begin,middle).filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId),
      firstWrites:window.calls.slice(begin,middle).filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)).map(c=>[c.threadId,c.text]),
      firstTail:result.lines.findLast(l=>l.topicTasks?.length&&l.role==="assistant")?.text,firstBRequest:result.tasks.find(t=>t.id===b).request,
      secondWrites:window.calls.slice(middle).filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)).map(c=>[c.threadId,c.text]),
      secondTail:secondResult.lines.findLast(l=>l.topicTasks?.length&&l.role==="assistant")?.text};
  });
  assert.deepEqual(heldScope.firstWrites,[[heldScope.a,"补充要求\n修改按钮"]],JSON.stringify(heldScope));
  assert.deepEqual(heldScope.firstClaims,[heldScope.a]);assert.equal(heldScope.firstBRequest,heldScope.b);assert.equal(heldScope.turns1,1);
  assert.deepEqual(heldScope.firstJournal.children.map(c=>[c.disposition,c.when,c.state]),[["execute-now","now","ready"],["defer","later","held"]]);
  assert.equal(heldScope.firstJournal.children[1].request,undefined);assert.match(heldScope.firstTail,/日报表.*已追加.*导出页.*暂缓.*未派发/);
  assert.deepEqual(heldScope.secondWrites,[[heldScope.a,"补充要求\n修改按钮，不要覆盖原分组"],[heldScope.b,"补充要求\n修复表头，参考日报表"]],JSON.stringify(heldScope));
  assert.equal(heldScope.turns2,1);assert.match(heldScope.secondTail,/日报表.*已追加.*导出页.*已追加/);
  console.log("PASS explicit per-recipient deferral: journal has no native UUID for held B, only A sent, no repeated send; new positive B authorization and local constraints remain intact");
  const closedAuthorization=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID();
    const bot=()=>rt.bots().find(x=>x.id===id);
    await rt.createBot("整项授权边界",id);rt.select(id);
    const settings={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
    await rt.send(id,"持续运行日报表",{...settings,cwd:"/synthetic",model:"test/worker"},a);
    await rt.send(id,"持续运行导出页",{...settings,cwd:"/wrong-project",model:"test/manual"},b);
    window.wrongMatter=b;
    const api=window.__TAURI_INTERNALS__,base=api.invoke,journals=[];
    api.invoke=async(cmd,args={})=>{
      if(cmd==="personal_bot_store"&&args.op?.kind==="commit"&&args.op.body?.compound)
        journals.push(structuredClone(args.op.body.compound));
      return base(cmd,args);
    };
    const run=async(text)=>{
      const from=window.calls.length,turns=window.intentPrompts.length;
      const msg={kind:"send",id,revision:bot().revision,request:crypto.randomUUID(),text,images:[]};
      await window.viewerBotAction(msg);
      for(let i=0;i<600&&bot().pending;i++)await new Promise(r=>setTimeout(r,20));
      await window.viewerBotAction(msg);
      const saved=(await window.nativeBotStore({kind:"read",id})).bot,rows=window.calls.slice(from);
      const journal=journals.find(j=>j.request===msg.request);
      const result={text,turns:window.intentPrompts.length-turns,journal:journal?.children.map(c=>[c.target,c.disposition,c.when,c.state,c.request??null]),
        claims:rows.filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId),
        sends:rows.filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)).map(c=>[c.threadId,c.text]),
        tail:saved.lines.findLast(l=>l.role==="assistant"&&l.topicTasks?.length&&journal?.children.every(c=>l.topicTasks.includes(c.target)))?.text??saved.lines.at(-1).text};
      for(let i=0;i<600&&result.claims.includes(a)&&bot().tasks.find(t=>t.id===a)?.phase!=="done";i++)await new Promise(r=>setTimeout(r,20));
      return result;
    };
    const results=[];
    results.push(await run("日报表：修改标题；导出页：修复按钮，等我确认。"));
    results.push(await run("日报表：修改标题；导出页：修复按钮，但先不要实际动手。"));
    results.push(await run("日报表：修改标题；导出页：修复按钮，之后还有些事情要说明。"));
    results.push(await run("日报表：修改标题；导出页：修复按钮等我发消息。"));
    results.push(await run("日报表：修改标题；导出页：修复按钮先不要实际动手。"));
    results.push(await run("日报表：修改标题不要覆盖原分组；导出页：修复按钮，不要提交。"));
    for(let i=0;i<600&&bot().tasks.find(t=>t.id===b)?.phase!=="done";i++)await new Promise(r=>setTimeout(r,20));
    // Unlinked B can be explicitly left untouched but must not be borrowed
    // or turned into a second worker by a model's stale matter_id.
    const {lines,...body}=(await window.nativeBotStore({kind:"read",id})).bot,expected=body.revision++;
    body.tasks.find(t=>t.id===b).linked=false;
    await window.nativeBotStore({kind:"commit",id,expected,body,wake:true,changes:[],append:[]});
    rt.select(id);
    for(let i=0;i<300&&bot().tasks.find(t=>t.id===b)?.linked;i++)await new Promise(r=>setTimeout(r,20));
    if(bot().tasks.find(t=>t.id===b)?.linked)throw Error("unlinked fixture did not rehydrate");
    results.push(await run("日报表：修改标题；导出页：修复按钮，待我授权。"));
    results.push(await run("日报表：修改标题；导出页：修复按钮。"));
    api.invoke=base;
    return {a,b,results};
  });
  for(const [index,disposition,when,stateText] of [[0,"defer","condition",/条件.*未派发/],[1,"defer","later",/暂缓.*未派发/],
      [2,"clarify","unspecified",/需明确.*未派发/],[3,"defer","condition",/条件.*未派发/],
      [4,"defer","later",/暂缓.*未派发/],[6,"defer","condition",/条件.*未派发/]]){
    const result=closedAuthorization.results[index];
    assert.equal(result.turns,1);assert.deepEqual(result.claims,[closedAuthorization.a],JSON.stringify(result));
    assert.deepEqual(result.sends,[[closedAuthorization.a,"补充要求\n修改标题"]]);
    assert.deepEqual(result.journal[1],[closedAuthorization.b,disposition,when,"held",null]);assert.match(result.tail,stateText);
  }
  const approved=closedAuthorization.results[5];
  assert.deepEqual(approved.claims,[closedAuthorization.a,closedAuthorization.b]);assert.equal(approved.turns,1);
  assert.deepEqual(approved.sends,[[closedAuthorization.a,"补充要求\n修改标题不要覆盖原分组"],[closedAuthorization.b,"补充要求\n修复按钮，不要提交"]]);
  assert.match(approved.tail,/日报表.*已追加.*导出页.*已追加/);
  const noBorrow=closedAuthorization.results[7];assert.deepEqual(noBorrow.claims,[]);assert.deepEqual(noBorrow.sends,[]);
  assert.equal(noBorrow.journal,undefined);assert.equal(noBorrow.turns,1);assert.match(noBorrow.tail,/暂未派发/);
  console.log("PASS closed recipient authority: approval wait, generic do-not-act, unknown tail and held unlinked B have zero native UUID/claim/send; explicit A remains isolated; named field and stage prohibitions remain valid constraints");
  // Crash with A's accepted native receipt stored and B explicitly held.
  // Reload may complete the acknowledgement, not resurrect B's authority.
  const heldCrash=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID(),request=crypto.randomUUID();
    const bot=()=>rt.bots().find(x=>x.id===id);
    await rt.createBot("延期授权恢复",id);rt.select(id);
    const settings={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
    await rt.send(id,"持续运行日报表",{...settings,cwd:"/synthetic",model:"test/worker"},a);
    await rt.send(id,"持续运行导出页",{...settings,cwd:"/wrong-project",model:"test/manual"},b);
    window.wrongMatter=b;
    const api=window.__TAURI_INTERNALS__,base=api.invoke,from=window.calls.length;
    api.invoke=async(cmd,args={})=>{
      const data=await base(cmd,args);
      const plan=args?.op?.body?.compound;
      if(cmd==="personal_bot_store"&&args.op?.kind==="commit"&&plan?.request===request&&plan.children[0].state==="submitted"&&plan.children[1].state==="held") {
        window.heldCompoundHit=true;await new Promise(()=>{});
      }
      return data;
    };
    const msg={kind:"send",id,revision:bot().revision,request,text:"日报表：修改按钮；导出页：等日报表完成后再修复。",images:[]};
    await window.viewerBotAction(msg);
    for(let i=0;i<600&&!window.heldCompoundHit;i++)await new Promise(r=>setTimeout(r,20));
    return {id,a,b,msg,hit:!!window.heldCompoundHit,claims:window.calls.slice(from).filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId)};
  });
  assert.equal(heldCrash.hit,true);assert.deepEqual(heldCrash.claims,[heldCrash.a]);
  await page.reload({waitUntil:"domcontentloaded"});await installBrain();
  const afterHeldCrash=await page.evaluate(async previous=>{
    // An async predicate passed to waitForFunction can return a truthy
    // Promise before the host listener is actually installed. Await each
    // observation in this renderer, then send the duplicate exactly once.
    const rt=await import("/src/bots/runtime.ts");
    let ready=false;
    for(let i=0;i<600&&!ready;i++){
      const bot=rt.bots().find(x=>x.id===previous.id);
      if(bot&&!bot.pending&&bot.lines.some(l=>l.role==="assistant"&&l.topicTasks?.length)){
        try{
          const view=await Promise.race([window.viewerBotAction({kind:"read",id:previous.id}),new Promise(resolve=>setTimeout(()=>resolve(null),1000))]);
          ready=view?.bot?.id===previous.id;
        }catch{}
      }
      if(!ready)await new Promise(r=>setTimeout(r,100));
    }
    if(!ready)throw Error("restored journal/relay did not become ready");
    const ack=await window.viewerBotAction(previous.msg);
    const stored=(await window.nativeBotStore({kind:"read",id:previous.id})).bot;
    return {ack,turns:window.intentPrompts.length,claims:window.calls.filter(c=>c.cmd==="claim_bot_input"&&c.botId===previous.id),
      sends:window.calls.filter(c=>c.cmd==="send_prompt"&&[previous.a,previous.b].includes(c.threadId)),bRequest:stored.tasks.find(t=>t.id===previous.b).request,
      tail:stored.lines.findLast(l=>l.role==="assistant"&&l.topicTasks?.length)?.text};
  },heldCrash);
  assert.equal(afterHeldCrash.ack,true);assert.equal(afterHeldCrash.turns,0);assert.deepEqual(afterHeldCrash.claims,[]);assert.deepEqual(afterHeldCrash.sends,[]);
  assert.equal(afterHeldCrash.bRequest,heldCrash.b);assert.match(afterHeldCrash.tail,/日报表.*已追加.*导出页.*条件.*未派发/);
  console.log("PASS accepted A and held conditional B survive renderer restart without any new native claims, sends, or model requests");
  const nativeBusy=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),queue=await import("/src/promptQueue.ts");
    const id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID(),request=crypto.randomUUID(), bot=()=>rt.bots().find(x=>x.id===id);
    await rt.createBot("原生队列边界",id);rt.select(id);
    const settings={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
    await rt.send(id,"持续运行日报表",{...settings,cwd:"/synthetic",model:"test/worker"},a);
    await rt.send(id,"持续运行导出页",{...settings,cwd:"/wrong-project",model:"test/manual"},b);
    // Simulate an existing owned native session whose executor cannot
    // directly steer a busy turn. The actual Bot storage is not mocked.
    const {lines,...body}=(await window.nativeBotStore({kind:"read",id})).bot;
    const expected=body.revision++;
    body.tasks.find(t=>t.id===b).target.agentKind="codex";
    await window.nativeBotStore({kind:"commit",id,expected,body,wake:true,changes:[],append:[]});
    const api=window.__TAURI_INTERNALS__,base=api.invoke,queueWrites=[];
    api.invoke=async(cmd,args={})=>{
      if(cmd==="set_prompt_queue_pending" && args.threadId===b)queueWrites.push(args.pending);
      const data=await base(cmd,args);
      if(cmd==="bot_work_status" && args.threadId===b && data)return {...data,target:{...data.target,agentKind:"codex"}};
      return data;
    };
    rt.select(id);
    for(let i=0;i<300&&bot().tasks.find(t=>t.id===b)?.target.agentKind!=="codex";i++)await new Promise(r=>setTimeout(r,20));
    if(bot().tasks.find(t=>t.id===b)?.target.agentKind!=="codex")throw Error("native status fixture did not rehydrate");
    const from=window.calls.length,before=window.intentPrompts.length;
    window.wrongMatter=b;
    const msg={kind:"send",id,revision:bot().revision,request,text:"日报表：把表头换成中文；导出页：修复按钮对齐。",images:[]};
    await window.viewerBotAction(msg);
    for(let i=0;i<600&&bot().pending;i++)await new Promise(r=>setTimeout(r,20));
    await window.viewerBotAction(msg);
    const persisted=(await window.nativeBotStore({kind:"read",id})).bot,calls=window.calls.slice(from);
    api.invoke=base;
    return {id,a,b,msg,turns:window.intentPrompts.length-before,queueWrites,queue:queue.queuedPrompts().filter(p=>p.threadId===b),
      claims:calls.filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId),workers:calls.filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)).map(c=>c.threadId),
      pending:persisted.pending,tail:persisted.lines.at(-1).text,followUps:persisted.followUps??[],bRequest:persisted.tasks.find(t=>t.id===b).request};
  });
  assert.deepEqual(nativeBusy.claims,[nativeBusy.a],JSON.stringify(nativeBusy));
  assert.deepEqual(nativeBusy.workers,[nativeBusy.a]);assert.equal(nativeBusy.turns,1);
  assert.deepEqual(nativeBusy.queueWrites,[]);assert.deepEqual(nativeBusy.queue,[]);
  assert.equal(nativeBusy.pending,undefined);assert.equal(nativeBusy.bRequest,nativeBusy.b);
  assert.deepEqual(nativeBusy.followUps,[]);
  assert.match(nativeBusy.tail,/日报表.*已追加.*导出页.*本次未追加/);
  console.log("PASS busy non-steerable native worker does not reserve a request or enter a volatile renderer queue; only A is submitted, no whole-message retry");
  // Crash *after* A's accepted child receipt is committed but before B has
  // been reserved. The next renderer must drive B from SQLite, not the model.
  const crash=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID(),request=crypto.randomUUID();
    const bot=()=>rt.bots().find(x=>x.id===id);
    await rt.createBot("分派恢复",id);rt.select(id);
    const settings={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
    await rt.send(id,"持续运行日报表",{...settings,cwd:"/synthetic",model:"test/worker"},a);
    await rt.send(id,"持续运行导出页",{...settings,cwd:"/wrong-project",model:"test/manual"},b);
    const base=window.__TAURI_INTERNALS__.invoke,from=window.calls.length,turns=window.intentPrompts.length;
    window.__TAURI_INTERNALS__.invoke=async(cmd,args)=>{
      const data=await base(cmd,args);
      const plan=args?.op?.body?.compound;
      if(cmd==="personal_bot_store" && args.op?.kind==="commit" && plan?.request===request && plan.children[0].state==="submitted" && plan.children[1].state==="ready"){
        window.durableCompoundHit=true;await new Promise(()=>{});
      }
      return data;
    };
    const msg={kind:"send",id,revision:bot().revision,request,text:"日报表：把表头换成中文；导出页：修复按钮对齐。",images:[]};
    await window.viewerBotAction(msg);
    for(let i=0;i<600 && !window.durableCompoundHit;i++)await new Promise(r=>setTimeout(r,20));
    return {id,a,b,msg,hit:!!window.durableCompoundHit,writes:window.calls.slice(from).filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)),turns:window.intentPrompts.length-turns};
  });
  assert.equal(crash.hit,true);assert.deepEqual(crash.writes.map(c=>c.threadId),[crash.a]);assert.equal(crash.turns,1);
  await page.reload({waitUntil:"domcontentloaded"});await installBrain();
  await page.waitForFunction(({id})=>window.calls.some(c=>c.cmd==="claim_bot_input"&&c.botId===id),{id:crash.id},{timeout:45000});
  const restoredBatch=await page.evaluate(async({id,a,b,msg})=>{
    const rt=await import("/src/bots/runtime.ts"),bot=()=>rt.bots().find(x=>x.id===id);
    for(let i=0;i<600&&(!bot()||bot().pending);i++)await new Promise(r=>setTimeout(r,20));
    await window.viewerBotAction(msg);
    return {turns:window.intentPrompts.length,workers:window.calls.filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)),
      claims:window.calls.filter(c=>c.cmd==="claim_bot_input"&&c.botId===id),tail:bot().lines.at(-1).text};
  },crash);
  assert.equal(restoredBatch.turns,0);assert.deepEqual(restoredBatch.workers.map(c=>[c.threadId,c.text]),[[crash.b,"补充要求\n修复按钮对齐"]]);
  assert.deepEqual(restoredBatch.claims.map(c=>c.threadId),[crash.b]);assert.match(restoredBatch.tail,/日报表.*已追加.*导出页.*已追加/);
  console.log("PASS real renderer restart after A's committed receipt before B: only B sent, original mobile ID deduped, zero model re-requests");
  for(const point of ["ready","sending","accepted"]){
    const before=await page.evaluate(async point=>{
      const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate(),a=crypto.randomUUID(),request=crypto.randomUUID();
      await rt.createBot("混合恢复"+point,id);
      await rt.send(id,"持续运行日报表",{freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:"",
        model:"test/worker",cwd:"/existing-only-"+point},a);
      const base=window.__TAURI_INTERNALS__.invoke,from=window.calls.length,turns=window.intentPrompts.length;
      window.__TAURI_INTERNALS__.invoke=async(cmd,args)=>{
        const data=await base(cmd,args),journal=args?.op?.body?.compound;
        const c=journal?.children?.[1];
        if(c?.newTitle && journal.request===request)window.mixedNewTarget=c.request;
        if(point==="accepted"&&cmd==="send_prompt"&&args.threadId===window.mixedNewTarget){
          // The synthetic native transcript durably holds the input/result,
          // while the renderer never got the acknowledgement.
          window.mixedCrash={child:args.threadId,state:"accepted"};await new Promise(()=>{});
        }
        if(cmd==="personal_bot_store"&&args.op?.kind==="commit"&&journal?.request===request&&journal.children[0]?.state==="submitted"&&
           c?.newTitle&&c.state===point){window.mixedCrash={child:c.request,state:c.state};await new Promise(()=>{});}
        return data;
      };
      const msg={kind:"send",id,revision:rt.bots().find(b=>b.id===id).revision,request,text:"日报表：修改表头；另开一个事项「归纳」：新增汇总。",images:[]};
      await window.viewerBotAction(msg);for(let i=0;i<600&&!window.mixedCrash;i++)await new Promise(r=>setTimeout(r,20));
      return {id,a,msg,child:window.mixedCrash?.child,turns:window.intentPrompts.length-turns,claims:window.calls.slice(from).filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId)};
    },point);
    assert.ok(before.child);assert.deepEqual(before.claims,[before.a]);assert.equal(before.turns,1);
    await page.reload({waitUntil:"domcontentloaded"});await installBrain();
    const settled=await page.evaluate(async({id,a,msg,child})=>{
      const rt=await import("/src/bots/runtime.ts");
      for(let i=0;i<700;i++){const data=(await window.nativeBotStore({kind:"read",id})).bot;if(!data.pending)break;await new Promise(r=>setTimeout(r,25));}
      const replay=await window.viewerBotAction(msg),b=(await window.nativeBotStore({kind:"read",id})).bot;
      return {replay,pending:!!b.pending,turns:window.intentPrompts.length,
        starts:window.calls.filter(c=>c.cmd==="create_thread"&&c.botLink?.botId===id).map(c=>c.botLink.requestId),
        claims:window.calls.filter(c=>c.cmd==="claim_bot_input"&&c.botId===id).map(c=>c.threadId),
        original:b.lines.filter(l=>l.id===msg.request).length,tail:b.lines.findLast(l=>l.text.includes("「日报表」已追加；"))?.text,child,
        sends:window.calls.filter(c=>c.cmd==="send_prompt"&&[child,a].includes(c.threadId)).length};
    },before);
    console.log("MIXED_RESTART "+JSON.stringify({point,settled}));
    assert.equal(settled.pending,false);assert.equal(settled.replay,true);assert.equal(settled.original,1);assert.equal(settled.turns,0);
    assert.deepEqual(settled.claims,[]);assert.deepEqual(settled.starts,point==="ready"?[before.child]:[]);assert.equal(settled.sends,point==="ready"?1:0);
    assert.match(settled.tail,point==="ready"?/已新建/:/送达未确认/);
  }
  const noVolatileReplay=await page.evaluate(async previous=>{
    const rt=await import("/src/bots/runtime.ts");
    rt.select(previous.id);
    for(let i=0;i<300&&!rt.bots().some(b=>b.id===previous.id);i++)await new Promise(r=>setTimeout(r,20));
    const ack=await window.viewerBotAction(previous.msg);
    const stored=(await window.nativeBotStore({kind:"read",id:previous.id})).bot;
    return {ack,turns:window.intentPrompts.length,claims:window.calls.filter(c=>c.cmd==="claim_bot_input"&&c.botId===previous.id),
      writes:window.calls.filter(c=>c.cmd==="send_prompt"&&[previous.a,previous.b].includes(c.threadId)),
      bRequest:stored.tasks.find(t=>t.id===previous.b).request,roots:stored.lines.filter(l=>l.id===previous.msg.request).length};
  },nativeBusy);
  assert.equal(noVolatileReplay.ack,true);assert.equal(noVolatileReplay.turns,0);assert.equal(noVolatileReplay.roots,1);
  assert.deepEqual(noVolatileReplay.claims,[]);assert.deepEqual(noVolatileReplay.writes,[]);assert.equal(noVolatileReplay.bRequest,nativeBusy.b);
  console.log("PASS replay after renderer restart preserves reported busy child failure; no uncommitted queue or repeated send");
  const git=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate();
    await rt.createBot("事项进度",id);
    rt.select(id);
    window.gitState=()=>rt.bots().find(b=>b.id===id);
    window.gitTask=crypto.randomUUID();
    await rt.send(id,"查查看我今天一共提交了多少代码",undefined,window.gitTask);
    return {id,task:window.gitTask};
  });
  await page.locator(".bot-panel:visible .bot-matters-trigger").click();
  const tracker=page.locator(".bot-tracker:visible");
  await tracker.locator(".bot-matter-row").filter({hasText:"统计今日提交代码量"}).click();
  await tracker.locator(".bot-track-events li.is-current").waitFor();
  const model="test/deepseek-v4.1-flash-1214/variant/high";
  const switched=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    await rt.send(id,"涉及到git的操作，一般用deepseek-v4.1-flash-1214做");
    const {tasks,memory}=window.gitState();
    return {tasks,memory,worker:window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===tasks[1]?.id)};
  },git.id);
  assert.deepEqual(switched.tasks.map(t=>t.phase),["cancelled","running"]);
  assert.equal(switched.tasks[1].target.model,model);
  await tracker.locator(".bot-track-events li.is-current").getByText("换指定模型重跑提交统计").waitFor();
  await page.evaluate(id=>window.__TAURI_INTERNALS__.invoke("cancel_turn",{threadId:id}),switched.tasks[1].id);
  await page.waitForFunction(()=>window.gitState().tasks[1]?.phase==="cancelled");
  // No new Bot message, refresh, back navigation or reopening the matter.
  assert.equal(await tracker.locator(".bot-goal-status").innerText(),"已取消");
  assert.equal(await tracker.locator(".bot-track-events li.is-current").count(),0);
  assert.equal(await tracker.locator(".bot-track-events li.is-cancelled").count(),2);
  assert.doesNotMatch(await tracker.locator(".bot-tracker-scroll").innerText(),/正在由|处理中/);
  assert.match(switched.worker.displayText,/统计今日提交代码量/);
  assert.match(switched.worker.displayText,/换指定模型重跑提交统计/);
  assert.match(switched.worker.displayText,/deepseek-v4\.1-flash-1214/);
  assert.doesNotMatch(switched.worker.displayText,/任务简报|授权|验收标准|历史资料|持续运行/);
  assert.match(switched.worker.text,/查查看我今天一共提交了多少代码/);
  assert.match(switched.worker.text,/仅做只读调查/);
  assert.equal(switched.tasks[1].dispatchedText,switched.worker.displayText);
  assert.ok(switched.memory.some(m=>m.scope==="Git" && m.value.includes("deepseek-v4.1-flash-1214")));
  await page.evaluate(async id=>(await import("/src/bots/runtime.ts")).send(id,"再统计一下今天的代码提交量"),git.id);
  const attempts=await page.evaluate(()=>window.gitState().tasks);
  assert.deepEqual(attempts.map(t=>t.phase),["cancelled","cancelled","running"]);
  assert.deepEqual(attempts.map(t=>t.matter.id),[git.task,git.task,git.task]);
  assert.equal(attempts[2].target.model,model);
  await tracker.locator(".bot-track-events li.is-current").waitFor();
  assert.equal(await tracker.locator(".bot-track-events li.is-cancelled").count(),2);
  await tracker.getByRole("button",{name:"全部事项"}).click();
  assert.equal(await tracker.locator(".bot-matter-row").count(),1);
  await tracker.locator(".bot-matter-row").click();
  await tracker.locator(".bot-track-events li.is-current").waitFor();
  const appended=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const request=crypto.randomUUID(),threadId=window.gitState().tasks.at(-1).id;
    const from=window.calls.length;
    await rt.send(id,"只看nova和vega就行了",undefined,request);
    await rt.send(id,"只看nova和vega就行了",undefined,request);
    return {request,threadId,calls:window.calls.slice(from),tasks:window.gitState().tasks};
  },git.id);
  assert.equal(appended.tasks.length,3);
  assert.equal(appended.tasks.at(-1).id,appended.threadId);
  assert.equal(appended.tasks.at(-1).request,appended.request);
  assert.equal(appended.calls.filter(c=>c.cmd==="claim_bot_input" && c.threadId===appended.threadId).length,1);
  assert.deepEqual(appended.calls.filter(c=>c.botLink || c.cmd==="cancel_turn"),[]);
  const steer=appended.calls.filter(c=>c.cmd==="send_prompt" && c.threadId===appended.threadId);
  assert.equal(steer.length,1);
  assert.match(steer[0].text,/只看nova和vega就行了/);
  assert.doesNotMatch(steer[0].text,/历史资料|持续运行|任务简报/);
  await page.waitForFunction(()=>window.gitState().tasks.at(-1)?.phase==="done");
  assert.equal(await tracker.locator(".bot-goal-status").innerText(),"已完成");
  assert.equal(await tracker.locator(".bot-track-events li.is-current").count(),0);
  assert.doesNotMatch(await tracker.locator(".bot-tracker-scroll").innerText(),/正在由|处理中/);
  await page.evaluate(()=>sessionStorage.setItem("restore-git","1"));
  await page.reload({waitUntil:"domcontentloaded"});
  await installBrain();
  await page.waitForFunction(async()=>!!(await import("/src/store.ts")).state.settings);
  const restored=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    rt.select(id);
    await rt.send(id,"查下上周各仓库的提交行数");
    const bot=rt.bots().find(b=>b.id===id);
    return {memory:bot.memory,task:bot.tasks.at(-1),count:bot.tasks.length};
  },git.id);
  assert.equal(restored.memory.filter(m=>m.scope==="Git").length,1);
  assert.equal(restored.count,4);
  assert.notEqual(restored.task.matter.id,git.task);
  assert.equal(restored.task.target.model,model);
  const cli=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const {registerTerminalQueueDispatcher}=await import("/src/terminalPromptQueue.ts");
    const {terminalApi,getTerminalGroup}=await import("/src/terminalSessions.ts");
    const {terminalDraftKey,takeSessionDraft}=await import("/src/promptDraft.ts");
    const threadId=crypto.randomUUID(),turns=[],sent=[];
    let phase="working",model="";
    const switches=[];
    const api=window.__TAURI_INTERNALS__,base=api.invoke;
    const bot=()=>rt.bots().find(b=>b.id===id);
    terminalApi.create=async()=>({cliKind:"antigravity"});
    api.invoke=async(cmd,args={})=>{
      if(args.threadId===threadId) {
        if(cmd==="bot_work_status")return {cursor:0,target:{agentKind:"lyra",model},terminal:"antigravity"};
        if(cmd==="switch_agy_terminal_model"){
          switches.push({threadId,session:args.sessionId,model:args.model,phase});
          model=args.model;
          return model.includes("helium")?"Gemini 4 Helium (High)":"Gemini 4 Neon (High)";
        }
        if(cmd==="get_agy_terminal_turns")return turns;
        if(cmd==="get_terminal_cli_state")return {phase};
      }
      return base(cmd,args);
    };
    const dispose=registerTerminalQueueDispatcher(threadId,async(item,steer)=>{
      sent.push({threadId:item.threadId,text:item.text,steer});
      return true;
    });
    await rt.send(id,"涉及查询的任务，都用42T组做");
    await rt.send(id,"查一下各项目缓存大小",undefined,threadId);
    const task=bot().tasks.at(-1);
    if(task?.id!==threadId || !task?.terminal)throw Error(JSON.stringify([bot().memory,task,bot().lines.at(-1)]));
    const tab=getTerminalGroup("thread:"+threadId).tabs()[0];
    await tab.ready;
    tab.setCliReady(true);
    const draft=takeSessionDraft(terminalDraftKey(threadId));
    turns.push({prompt:draft?.text || task.dispatchedText});
    // A terminal can reconnect after an interruption. Restore its original
    // live session before the user supplies a narrower scope.
    phase="idle";
    tab.setStatus("exited");
    for(let i=0;i<100 && bot().tasks.at(-1).phase!=="interrupted";i++) await new Promise(r=>setTimeout(r,50));
    const interrupted=bot().tasks.at(-1).phase;
    phase="working";
    tab.setStatus("running");
    const before=window.calls.length;
    await rt.send(id,"只看前两个项目");
    window.terminalCase={id,threadId,turns,sent,dispose,switches,session:tab.id,setPhase:p=>phase=p};
    return {threadId,sent,interrupted,task:bot().tasks.at(-1),calls:window.calls.slice(before),last:bot().lines.at(-1)};
  },git.id);
  assert.equal(cli.interrupted,"interrupted");
  assert.equal(cli.task.id,cli.threadId);
  assert.equal(cli.task.menuId,"agy1");
  assert.equal(cli.sent.length,1,JSON.stringify(cli.last));
  assert.equal(cli.sent[0].steer,true);
  assert.match(cli.sent[0].text,/只看前两个项目/);
  assert.match(cli.last.text,/只统计前两项.*已追加到原工作会话/);
  assert.deepEqual(cli.calls.filter(c=>c.botLink || c.cmd==="cancel_turn"),[]);
  const agySwitch=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts");
    const {setState}=await import("/src/store.ts");
    const {setTerminalCliPhase}=await import("/src/terminalCliState.ts");
    const {clearTerminalPromptDispatched,terminalQueuedPrompts}=await import("/src/terminalPromptQueue.ts");
    const {id,threadId,turns,sent,dispose,switches,session,setPhase}=window.terminalCase;
    const bot=()=>rt.bots().find(b=>b.id===id),task=()=>bot().tasks.find(t=>t.id===threadId);
    const phase=p=>{setPhase(p);setTerminalCliPhase(threadId,p);};
    const wait=async f=>{for(let i=0;i<150&&!f();i++)await new Promise(r=>setTimeout(r,50));};
    const models=["gemini-4-helium-high","gemini-4-neon-high"].map(value=>({value,name:value}));
    setState(s=>{s.modelOptions.antigravity={configOptions:[{id:"model",options:models}]};});
    const before=window.calls.length;
    turns.push({prompt:sent[0].text,response:"结果：已统计前两个项目。"});
    clearTerminalPromptDispatched(threadId);
    phase("idle");
    await wait(()=>task().phase==="done");
    await rt.send(id,"切到 Helium",undefined,crypto.randomUUID(),[],{kind:"task",id:threadId,title:task().title});
    const first={message:bot().lines.at(-1).text,sent:sent.length};
    phase("working");
    await rt.send(id,"用 Neon 继续分析这两个项目");
    const busy={queued:terminalQueuedPrompts().map(i=>i.agyModel),sent:sent.length,switches:switches.length,message:bot().lines.at(-1).text};
    phase("idle");
    await wait(()=>sent.length>1);
    if(sent[1]){
      turns.push({prompt:sent[1].text,response:"结果：已完成两个项目的分析。",model:"Gemini 4 Neon (High)"});
      clearTerminalPromptDispatched(threadId);
      await wait(()=>task().phase==="done");
    }
    dispose();
    return {session,first,busy,sent,switches,task:task(),calls:window.calls.slice(before).filter(c=>c.botLink||["claim_bot_input","cancel_turn"].includes(c.cmd))};
  });
  assert.match(agySwitch.first.message,/已切换到 Gemini 4 Helium/);
  assert.equal(agySwitch.first.sent,1);
  assert.deepEqual(agySwitch.busy.queued,["gemini-4-neon-high"],JSON.stringify(agySwitch.busy));
  assert.equal(agySwitch.busy.sent,1);
  assert.equal(agySwitch.busy.switches,1);
  assert.deepEqual(agySwitch.switches,["gemini-4-helium-high","gemini-4-neon-high"].map(model=>({
    threadId:cli.threadId,session:agySwitch.session,model,phase:"idle",
  })));
  assert.equal(agySwitch.sent.length,2);
  assert.equal(agySwitch.sent[1].threadId,cli.threadId);
  assert.equal(agySwitch.sent[1].steer,false);
  assert.match(agySwitch.sent[1].text,/继续分析这两个项目/);
  assert.deepEqual(agySwitch.calls.map(c=>[c.cmd,c.threadId]),[["claim_bot_input",cli.threadId]]);
  assert.equal(agySwitch.task.phase,"done",JSON.stringify(agySwitch.task));
  assert.equal(agySwitch.task.target.model,"gemini-4-neon-high");
  console.log("PASS Bot switches Antigravity in place on idle and queues a new model for a busy follow-up");
  // CLI state and transcript are separate IPC snapshots. Simulate a five-minute
  // job finishing between reads, alongside an old unconfirmed receipt.
  const lag=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts");
    const id=await rt.prepareBotCreate(),current=crypto.randomUUID(),legacy=crypto.randomUUID(),notice=crypto.randomUUID();
    await rt.createBot("同步结果",id);
    const {lines,...body}=structuredClone(rt.bots().find(b=>b.id===id));
    const expected=body.revision++,now=Date.now();
    const text="旧任务 · 已中断\n未找到运行中的轮次或完成记录。请核对工作会话，未自动重发。";
    const job=(key,phase,title)=>({id:key,request:key,title,phase,terminal:"antigravity",
      target:{agentKind:"lyra",model:"cli-test"},after:0,started:now-300000,linked:true,
      dispatchedText:"请核对"+title,matter:{id:key,title}});
    body.tasks.push({...job(legacy,"interrupted","旧任务"),completedAt:now-20000,updates:[{at:now-20000,stage:"interrupted",text}]},
      job(current,"running","预览切换"));
    body.stoppedNotices=[{id:legacy,matterId:legacy,title:"旧任务",phase:"interrupted",at:now-20000}];
    await window.nativeBotStore({kind:"commit",id,expected,body,changes:[],wake:true,append:[
      {id:legacy,role:"user",text:"请核对旧任务",topicTask:legacy},
      {id:notice,role:"assistant",task:legacy,text,workUpdate:"interrupted"},
      {id:current,role:"user",text:"请核对预览切换",topicTask:current,attachmentCount:1},
    ]});
    const api=window.__TAURI_INTERNALS__,base=api.invoke;
    window.finishPreview=false;
    window.previewBot=()=>rt.bots().find(b=>b.id===id);
    api.invoke=async(cmd,args={})=>{
      if([current,legacy].includes(args.threadId)) {
        if(cmd==="bot_work_status")return {cursor:0,target:{agentKind:"lyra",model:"cli-test"},terminal:"antigravity"};
        if(cmd==="get_terminal_cli_state")return {phase:"idle"};
        if(cmd==="get_agy_terminal_turns")return args.threadId===legacy
          ? [{prompt:"请核对旧任务",response:"结果：原记录已核对。\n验证：测试通过。",model:"cli-test"},
             {prompt:"另一个手动任务",response:"结果：不属于旧任务"}]
          : [{prompt:"请核对预览切换 [Image #1]",model:"cli-test",response:window.finishPreview
            ? "结果：交付卡片默认显示预览。\n要点：可切回原文，并按版本记住选择。\n验证：构建和 47 项测试通过。\n限制：桌面长文滚动未实测。" : ""}];
      }
      return base(cmd,args);
    };
    rt.select(id);
    return {id,current,legacy,notice,from:window.calls.length};
  });
  await page.waitForFunction(()=>window.previewBot().tasks[1].phase==="syncing" && window.previewBot().tasks[0].phase==="done");
  await tracker.locator(".bot-matter-row").filter({hasText:"预览切换"}).click();
  assert.equal(await tracker.locator(".bot-goal-status").innerText(),"结果待同步");
  assert.equal(await tracker.locator(".bot-track-events li.is-current").count(),0);
  await page.evaluate(()=>{window.finishPreview=true;});
  await page.waitForFunction(()=>window.previewBot().tasks[1].phase==="done");
  assert.equal(await tracker.locator(".bot-goal-status").innerText(),"已完成");
  const checked=await page.evaluate(async({id,from})=>({
    stored:(await window.nativeBotStore({kind:"read",id})).bot,
    writes:window.calls.slice(from).filter(c=>c.botLink || ["send_prompt","cancel_turn","claim_bot_input"].includes(c.cmd)),
  }),lag);
  assert.deepEqual(checked.writes,[]);
  assert.equal(checked.stored.stoppedNotices.length,0);
  assert.equal(checked.stored.lines.length,4);
  assert.match(checked.stored.lines.find(l=>l.id===lag.notice).text,/原记录已核对/);
  assert.doesNotMatch(JSON.stringify(checked.stored.lines),/已中断|不属于旧任务/);
  assert.match(checked.stored.lines.at(-1).text,/默认显示预览[\s\S]*按版本记住选择[\s\S]*47 项测试通过[\s\S]*未实测/);
  const syncBot = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts"), id = await rt.prepareBotCreate();
    const {setState}=await import("/src/store.ts");
    // This fixture supplies a native Lyra report. The earlier CLI tests
    // leave synthetic presets/history behind, so explicitly restore the
    // native-only fixture configuration before testing report formatting.
    sessionStorage.removeItem("restore-git");
    setState(s=>{s.settings.terminalMenuItems=[];});
    await rt.createBot("同步查询", id);
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    api.invoke = async (cmd, args) => {
      const result = await base(cmd, args);
      if (cmd === "bot_work_status" && args.botId === id && result?.report) {
        result.report.answer = "答复：还有 2 个文件未同步。\n其他 18 个已同步，剩下的需要等设备联网。\n\n## 检查过程\n结果：扫描成功。\n限制：日志仅保留 7 天。";
      }
      return result;
    };
    return id;
  });
  const syncPane=page.locator(`[data-bot-pane="${syncBot}"]`);
  const syncComposer=syncPane.getByLabel("Bot 消息",{exact:true});
  await syncComposer.fill("查一下文件同步完了没有");
  await syncComposer.press("Enter");
  const row = syncPane.locator(".bot-msg-row").filter({ hasText: "还有 2 个文件未同步" });
  const receipt = row.locator(".bot-assistant");
  await receipt.waitFor({timeout:12000});
  assert.match(await receipt.innerText(), /^还有 2 个文件未同步。[\s\S]*18 个已同步，剩下的需要等设备联网/);
  assert.doesNotMatch(await receipt.innerText(), /答复：|扫描成功|日志仅保留/);
  assert.ok(await row.getByText("打开工作会话", {exact:false}).isVisible());
  const syncTarget=await page.evaluate(async id=>{
    const bot=(await window.nativeBotStore({kind:"read",id})).bot;
    return bot.tasks.at(-1);
  },syncBot);
  assert.equal(syncTarget.target.agentKind,"lyra");
  assert.equal(!!syncTarget.terminal,false,"the receipt fixture must exercise native work, not the earlier synthetic CLI");
  console.log("PASS the complete user-facing answer stays separate from diagnostic output and links to the work session");
  console.log("PASS delayed terminal receipt and exact old-record repair without a resend or duplicate bubble");
  console.log("PASS terminal preset reuse sends a single steer to the active CLI");
  console.log("PASS same-session correction, replay protection and scoped executor choice across reload");
  console.log("PASS open matter reflects manual cancellation and a new attempt without reopening");
  console.log("PASS natural stop handles queued, disambiguated and replayed requests without cancelling unrelated work");
  console.log("PASS executor choice retains read-only request, project and prerequisite without exposing host notes");
  console.log("PASS independent work with explicit model, conversational model answer, multi-round clarification and stale matter isolation");
  console.log("PASS Nova composer: advice/no dispatch + polite request/grounded worker prompt; paired Starlink host: new sessions grouped into one matter, attachment, replay, direct quick answer");
} finally {store.close();await browser?.close();await server.close();}
