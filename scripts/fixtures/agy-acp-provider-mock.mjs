#!/usr/bin/env node
// Controlled ACP peer: real stdio JSON-RPC and real loopback HTTP MCP.
// Never launches AGY, touches credentials, or makes a commercial model request.
import { createInterface } from 'node:readline';
import assert from 'node:assert/strict';
import { basename, dirname, join } from 'node:path';
import { readFileSync, readdirSync } from 'node:fs';
const args=process.argv.slice(2);
let accountModel;
if(args.includes('agents')||args.includes('login')||args.includes('acp')){
  const home=process.env.HOME;
  assert.equal(basename(home),'home');
  const acct=dirname(home);
  const gemini=join(acct,'gemini');
  assert.equal(process.env.USERPROFILE,home);
  assert.equal(process.env.XDG_CONFIG_HOME,join(home,'config'));
  assert.equal(process.env.DBUS_SESSION_BUS_ADDRESS,'disabled:');
  assert.equal(process.env.NO_PROXY,process.env.HTTPS_PROXY?'127.0.0.1,localhost,::1':'*');
  assert.equal(process.env.OPENAI_API_KEY,undefined);
  assert.equal(process.env.ANTHROPIC_API_KEY,undefined);
  assert.ok(readdirSync(process.cwd()).length===0);
  if(process.env.HTTPS_PROXY!==undefined){
    assert.equal(process.env.HTTPS_PROXY,'http://127.0.0.1:8088');
    assert.equal(process.env.http_proxy,process.env.HTTPS_PROXY);
  }
  assert.ok(readFileSync(join(gemini,'config/agents/nova-lyra-provider.md'),'utf8').includes('tools: []'));
  if(args.includes('agents')||args.includes('login')){
    assert.ok(args.includes('--gemini_dir='+gemini));
    if(args.includes('agents')) console.log('nova-lyra-provider');
    process.exit(0);
  }
  assert.ok(args.includes('--include-default-customizations=false'));
  assert.ok(args.includes('--agent=nova-lyra-provider'));
  assert.equal(args[args.indexOf('--gemini-dir')+1],gemini);
  assert.ok(!args.includes('--dangerously-skip-permissions'));
  accountModel='fixture-account-'+basename(acct);
}


const lines=createInterface({input:process.stdin,crlfDelay:Infinity});
const session='fixture-session';
let server, chosen='model-a', promptCount=0, requestId=100;
let replies=new Map();
const send=(value)=>process.stdout.write(JSON.stringify(value)+'\n');
const respond=(id,result)=>send({jsonrpc:'2.0',id,result});
const notify=(sessionUpdate,text)=>send({jsonrpc:'2.0',method:'session/update',params:{sessionId:session,update:{sessionUpdate,content:{type:'text',text}}}});
const request=(method,params)=>new Promise((resolve)=>{let id=++requestId;replies.set(id,resolve);send({jsonrpc:'2.0',id,method,params});});
const mcp=async (id,method,params={})=>{
  const r=await fetch(server.url,{method:'POST',headers:{'content-type':'application/json','accept':'application/json'},body:JSON.stringify({jsonrpc:'2.0',id,method,params})});
  assert.equal(r.status,200);
  return (await r.json()).result;
};
const choices=[{optionId:'allow-once',kind:'allow_once',name:'Allow once'},{optionId:'allow-always',kind:'allow_always',name:'Allow always'}];
const permissionCall=async(toolCall,options=choices)=>{
  const answer=await request('session/request_permission',{sessionId:session,toolCall,options});
  return answer.result.outcome;
};
const permission=(name)=>permissionCall({toolCallId:name,title:name});
async function projectPrompt(id,readonly){
  const list=await mcp(20,'tools/call',{name:'list_nova_tools',arguments:{}});
  const names=list.content[0].text.split('\n');
  assert.ok(names.includes('read')&&names.includes('polaris'));
  assert.equal(names.includes('edit'),!readonly);
  const init=await mcp(18,'initialize',{protocolVersion:'2025-03-26'});
  assert.equal(init.protocolVersion,'2025-03-26');
  const schemas=await mcp(19,'tools/list');
  assert.ok(schemas.tools.every(t=>t._meta?.['antigravity/alwaysLoad']===true));
  const advertised=new Set(schemas.tools.map(t=>t.name));
  const invoke=async(n,name,args)=>{
    // Match the official eager AGY ACP envelope observed on 1.6.1:
    // a qualified tool name, a human-readable Run title, and toolSummary.
    const direct=advertised.has(name);
    const wire=direct?name:'call_nova_tool';
    const machine='mcp_'+server.name+'_'+wire;
    const arguments_=direct?args:{name,arguments:args};
    const rawInput={...arguments_,toolSummary:'Synthetic project tool'};
    assert.equal((await permissionCall({name:machine,title:'Run '+machine,rawInput,args:rawInput})).outcome,'selected');
    return mcp(n,'tools/call',{name:wire,arguments:arguments_});
  };
  assert.equal((await permissionCall({name:'mcp_foreign_call_nova_tool',title:'Run mcp_foreign_call_nova_tool'})).outcome,'cancelled');
  assert.equal((await permission('run_command')).outcome,'cancelled');
  assert.equal((await permission('read_file')).outcome,'cancelled');
  assert.equal((await permission('write_file')).outcome,'cancelled');
  const unknown=await invoke(21,'native_shell',{command:'never'});
  assert.equal(unknown.isError,true);
  for(const name of ['read','polaris',...(readonly?[]:['edit'])]){
    const schema=await mcp(22,'tools/call',{name:'list_nova_tools',arguments:{name}});
    assert.equal(schema.isError,false);
    assert.equal(JSON.parse(schema.content[0].text).name,name);
  }
  const original=await invoke(23,'read',{path:'entry.rs'});
  assert.equal(original.isError,false);assert.match(original.content[0].text,/fixture_symbol.*1729/);
  const outside=await invoke(24,'read',{path:'../must-not-read.rs'});
  assert.equal(outside.isError,true);
  if(readonly){
    const denied=await invoke(25,'edit',{path:'entry.rs',edits:[{oldText:'1729',newText:'wrong'}]});
    assert.equal(denied.isError,true);
  }else{
    const changed=await invoke(25,'edit',{path:'entry.rs',edits:[{oldText:'1729',newText:'1730'}]});
    assert.equal(changed.isError,false);
    const denied=await invoke(26,'edit',{path:'../must-not-edit.rs',edits:[{oldText:'1',newText:'2'}]});
    assert.equal(denied.isError,true);
  }
  const found=await invoke(27,'polaris',{task:'Locate exact fixture_symbol',keywords:['fixture_symbol'],files:['entry.rs']});
  assert.equal(found.isError,false);assert.ok(found.content.some(p=>p.text?.includes('fixture_symbol')));
  notify('agent_message_chunk',readonly?'readonly fixture done':'project fixture done');
  respond(id,{stopReason:'end_turn',usage:{inputTokens:23,outputTokens:9}});
}
async function prompt(id,params) {
  assert.equal(params.sessionId,session);
  promptCount++;
  const project=params.prompt.find(p=>p.text?.includes('nova-project-wrapper-fixture'));
  if(project) return projectPrompt(id,project.text.includes('readonly-project-wrapper-fixture'));
  if(process.argv.includes('--noauth')) throw Error('fixture should not prompt without authentication');
  if(promptCount>1){
    assert.equal(chosen,'model-b');
    assert.ok(params.prompt.some(p=>p.text?.includes('follow up')));
    const late=await mcp(4,'tools/call',{name:'read',arguments:{path:'a.txt'}});assert.equal(late.isError,true);
    notify('agent_message_chunk','same-session-2');
    respond(id,{stopReason:'end_turn',usage:{inputTokens:8,outputTokens:4}});
    return;
  }
  assert.ok(params.prompt.some(p=>p.text?.includes('read fixture')));
  assert.equal((await permission('command')).outcome,'cancelled');
  const allow=await permission('mcp_'+server.name+'_read');
  assert.equal(allow.outcome,'selected'); assert.equal(allow.optionId,'allow-once');
  const machine='mcp_'+server.name+'_read';
  assert.equal((await permissionCall({name:machine,title:'Read the fixture file'})).outcome,'selected');
  assert.equal((await permissionCall({name:null,title:machine})).outcome,'cancelled');
  assert.equal((await permissionCall({name:machine,title:'mcp_foreign_read'})).outcome,'cancelled');
  assert.equal((await permissionCall({title:machine},[{optionId:'same',kind:'allow_once'},{optionId:'same',kind:'allow_always'}])).outcome,'cancelled');
  assert.equal((await permissionCall({title:machine},[{optionId:'once',kind:'allow_once'},{optionId:null,kind:'reject_once'}])).outcome,'cancelled');
  assert.equal((await permissionCall({title:'call_mcp_tool',rawInput:{ServerName:server.name,serverName:'foreign',ToolName:'read'}})).outcome,'cancelled');
  assert.equal((await permissionCall({title:'call_mcp_tool',rawInput:{ServerName:server.name,serverName:server.name,ToolName:'read',toolName:'read'},args:{serverName:server.name,toolName:'read'}})).outcome,'selected');
  assert.equal((await permissionCall({title:'call_mcp_tool',rawInput:{server:server.name,tool:'read'}})).outcome,'selected');
  assert.equal((await permissionCall({title:'call_mcp_tool',rawInput:{server:server.name,tool:'bash'}})).outcome,'cancelled');
  assert.equal((await permissionCall({title:'call_mcp_tool',rawInput:{server:server.name,ServerName:'foreign',tool:'read'}})).outcome,'cancelled');

  const init=await mcp(1,'initialize',{protocolVersion:'2025-03-26'});
  assert.equal(init.protocolVersion,'2025-03-26');
  const schemas=await mcp(2,'tools/list');
  assert.ok(schemas.tools.some(t=>t.name==='read'));
  assert.ok(schemas.tools.every(t=>t._meta?.['antigravity/alwaysLoad']===true));
  assert.ok(!schemas.tools.some(t=>t.name==='bash'));
  const denied=await mcp(3,'tools/call',{name:'bash',arguments:{command:'must not run'}});
  assert.equal(denied.isError,true);
  if(process.argv.includes('--cancel-work')){
    await mcp(4,'tools/call',{name:'read',arguments:{path:'a.txt'}});
    return;
  }
  // Split a genuine JSON-RPC frame before sending MCP invocation. The host
  // must retain all consumed bytes across select! suspension and tool resume.
  const frame=JSON.stringify({jsonrpc:'2.0',method:'session/update',params:{sessionId:session,update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text:'native-receipt:'}}}})+'\n';
  const half=frame.length>>1;
  process.stdout.write(frame.slice(0,half));
  await new Promise(r=>setTimeout(r,40));
  const lookup=await mcp(5,'tools/call',{name:'list_nova_tools',arguments:{name:'read'}});
  assert.equal(lookup.isError,false);assert.equal(JSON.parse(lookup.content[0].text).inputSchema.properties.path.type,'string');
  const actual=await mcp(4,'tools/call',{name:'call_nova_tool',arguments:{name:'read',arguments:{path:'a.txt'}}});
  const dup=await mcp(4,'tools/call',{name:'call_nova_tool',arguments:{name:'read',arguments:{path:'a.txt'}}});
  assert.equal(dup.isError,true);
  assert.equal(actual.isError,false);
  assert.ok(actual.content.some(p=>p.text?.includes('1729')));
  process.stdout.write(frame.slice(half));
  notify('agent_message_chunk','1729');
  respond(id,{stopReason:'end_turn',usage:{inputTokens:23,outputTokens:9,cacheReadInputTokens:4,cacheWriteInputTokens:0}});
}
lines.on('line',(line)=>{
  const msg=JSON.parse(line);
  if(msg.method===undefined){
    const cb=replies.get(msg.id); if(cb){replies.delete(msg.id);cb(msg);} return;
  }
  if(msg.method==='initialize'){
    assert.equal(msg.params.protocolVersion,1);
    assert.equal(msg.params.clientCapabilities.terminal,false);
    assert.equal(msg.params.clientCapabilities.fs.readTextFile,false);
    respond(msg.id,{protocolVersion:1,agentCapabilities:{},agentInfo:{name:'mock-acp',version:'fixture'}});
  }else if(msg.method==='session/new'){
    if(process.argv.includes('--noauth')){
      send({jsonrpc:'2.0',id:msg.id,error:{code:-32000,message:'Authentication required (fixture secret: must never escape)'}});
      return;
    }
    assert.ok(msg.params._meta.antigravity.systemPrompt.append.includes('Nova owns the actual tools'));
    assert.ok(msg.params.mcpServers.length===1||accountModel&&msg.params.mcpServers.length===0);
    server=msg.params.mcpServers[0];
    assert.deepEqual(msg.params._meta.antigravity.eagerMcpServers,server?[server.name]:[]);
    assert.equal(msg.params._meta.antigravity.forceAllToolsEager,undefined);
    if(server){
      const guide=msg.params._meta.antigravity.systemPrompt.append;
      assert.ok(guide.includes('mcp_'+server.name+'_list_nova_tools'));
      assert.ok(guide.includes('mcp_'+server.name+'_call_nova_tool'));
      assert.ok(!guide.includes('call_mcp_tool'));
      assert.ok(guide.includes('Do not read MCP schema files'));
    }
    if(server) assert.match(server.url,/^http:\/\/127\.0\.0\.1:\d+\/mcp\/[0-9a-f]+$/);
    respond(msg.id,{sessionId:session,models:{currentModelId:'model-a',availableModels:[{modelId:'model-a',name:'A'},{modelId:'model-b',name:'B'},...(accountModel?[{modelId:accountModel,name:'isolated fixture account'}]:[])]}});
  }else if(msg.method==='session/set_model'){
    assert.equal(msg.params.sessionId,session);
    assert.equal(msg.params.modelId,'model-b');chosen=msg.params.modelId;
    respond(msg.id,{});
  }else if(msg.method==='session/prompt'){
    prompt(msg.id,msg.params).catch(err=>{console.error(err.message);process.exitCode=1;lines.close();});
  }else if(msg.method==='session/cancel'){
    process.exit(0);
  }else{
    send({jsonrpc:'2.0',id:msg.id,error:{code:-32601,message:'unknown'}});
  }
});
