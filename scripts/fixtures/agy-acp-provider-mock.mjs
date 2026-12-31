#!/usr/bin/env node
// Controlled ACP peer: real stdio JSON-RPC and real loopback HTTP MCP.
// Never launches AGY, touches credentials, or makes a commercial model request.
import { createInterface } from 'node:readline';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createConnection } from 'node:net';
import { once } from 'node:events';
import { setTimeout as sleep } from 'node:timers/promises';
let delayedMaterial,partialTail;
import { basename, dirname, join } from 'node:path';
import { readFileSync, readdirSync, closeSync } from 'node:fs';
const args=process.argv.slice(2);
const stagedFixture=args.includes('--context-staged')||basename(process.argv[1]||'').includes('agy-context-stage-fixture');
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
let stagedRecords=new Map(),stagedAcks=[],stagedTotal=0;
const sha=b=>createHash('sha256').update(b).digest('hex');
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
  if(process.argv.includes('--attachment-wire')){
    const blocks=params.prompt;
    const text=blocks.filter(b=>b.type==='text').map(b=>b.text).join('');
    const media=blocks.filter(b=>b.type==='image'||b.type==='resource');
    if(text.includes('NOVA_ATTACHMENT_WARM_ONLY') && !text.includes('NOVA_ATTACHMENT_ORIGINAL')){
      assert.equal(media.length,0,'warm prompt must not resend prior attachment bytes');
      notify('agent_message_chunk','attachment-warm-delta-ok');
    }else{
      assert.ok(text.includes('NOVA_ATTACHMENT_ORIGINAL'));
      assert.ok(text.includes('report.html.temp')&&text.includes('Attachment contents were NOT embedded'));
      assert.ok(!text.includes('SYNTHETIC_HTML_SOURCE_731'));
      assert.equal(media.length,3);
      const hashes=media.map(p=>sha(Buffer.from(p.type==='image'?p.data:p.resource.blob,'base64')));
      assert.deepEqual(hashes,[
        'b1ff9c8ea3a780bad09b346c423d2d0e46815926879b18e841d928376a946640',
        '0815f066e362b9c8117c30fad317be93603b78cbc596892aed59691b4da30983',
        'fce481932ea5d07a91c7991c09fdadb4bf78f9b4cc8f927188384231f9d12679']);
      assert.equal(media[1].type,'resource');
      assert.equal(media[1].resource.mimeType,'application/pdf');
      assert.equal(media[1].resource.uri,'nova-attachment://sha256/'+hashes[1]);
      notify('agent_message_chunk','attachment-exact-wire-ok');
    }
    respond(id,{stopReason:'end_turn',usage:{inputTokens:1000,outputTokens:5}});return;
  }
  if(stagedFixture){
    const blocks=params.prompt;
    const wireText=blocks.filter(p=>p.type==='text').map(p=>p.text).join('');
    assert.ok(Buffer.byteLength(wireText)<=191968);
    if(blocks[0].text.startsWith('Nova is loading exact recorded conversation material')){
      const ack=blocks[0].text.match(/NOVA_MATERIAL_ACK [a-f0-9]+ (\d+)\/(\d+) [a-f0-9]{64}/);
      assert.ok(ack);
      const index=Number(ack[1]),total=Number(ack[2]);
      assert.equal(index,stagedAcks.length+1);stagedTotal=total;
      let expectedImages=0,actualImages=0;
      for(const p of blocks.slice(1,-1)){
        if(p.type==='image'){
          assert.equal(p.data,'AQID');actualImages++;continue;
        }
        if(p.type==='resource'){
          assert.ok(process.argv.includes('--stage-pdf'));
          assert.equal(p.resource.mimeType,'application/pdf');
          const digest=sha(Buffer.from(p.resource.blob,'base64'));
          assert.equal(digest,'0815f066e362b9c8117c30fad317be93603b78cbc596892aed59691b4da30983');
          assert.equal(p.resource.uri,'nova-attachment://sha256/'+digest);
          actualImages++;continue;
        }
        const prefix=p.text.match(/^<NOVA_RECORD_FRAGMENT index=(\d+) role=(\w+) offset=(\d+) bytes=(\d+) whole_bytes=(\d+) sha256=([a-f0-9]{64}) final_media=(\d+)>\n/);
        assert.ok(prefix,p.text.slice(0,100));
        const body=Buffer.from(p.text.slice(prefix[0].length, -'\n</NOVA_RECORD_FRAGMENT>\n'.length));
        assert.equal(body.length,Number(prefix[4]));
        let record=stagedRecords.get(prefix[1])||{parts:[],size:0,sha:prefix[6],whole:Number(prefix[5])};
        assert.equal(Number(prefix[3]),record.size);
        assert.equal(prefix[6],record.sha);
        record.parts.push(body);record.size+=body.length;
        stagedRecords.set(prefix[1],record);
        expectedImages+=Number(prefix[7]);
      }
      assert.equal(expectedImages,actualImages);
      if(index===2){
        if(process.argv.includes('--stage-permission')){
          const result=await permissionCall({name:'mcp_'+server.name+'_read',title:'Read test'});
          assert.equal(result.outcome,'cancelled');
        }
        if(process.argv.includes('--stage-tool-event'))send({jsonrpc:'2.0',method:'session/update',params:{sessionId:session,update:{sessionUpdate:'tool_call',name:'manage_task',status:'in_progress'}}});
        if(process.argv.includes('--stage-bridge-attempt')){
          const blocked=await mcp(880,'tools/call',{name:'read',arguments:{path:'a.txt'}});
          assert.equal(blocked.isError,true);
        }
        if(process.argv.includes('--stage-switch'))send({jsonrpc:'2.0',method:'session/update',params:{sessionId:session,update:{sessionUpdate:'config_option_update',configOptions:[{category:'model',currentValue:'model-other'}]}}});
        if(process.argv.includes('--stage-foreign'))send({jsonrpc:'2.0',method:'session/update',params:{sessionId:'foreign-session',update:{sessionUpdate:'usage_update',used:1,size:1048576}}});
        if(process.argv.includes('--stage-cancel')){respond(id,{stopReason:'cancelled'});return;}
      }
      if(index===total && process.argv.includes('--stage-delayed-http')){
        const url=new URL(server.url), socket=createConnection({host:url.hostname,port:Number(url.port)});
        await once(socket,'connect');
        const body=JSON.stringify({jsonrpc:'2.0',id:991,method:'tools/call',params:{name:'read',arguments:{path:'a.txt'}}});
        let response='';socket.setEncoding('utf8');socket.on('data',part=>response+=part);
        const done=new Promise((resolve,reject)=>{socket.once('end',()=>resolve(response));socket.once('error',reject);});
        socket.write('POST '+url.pathname+' HTTP/1.1\r\nHost: '+url.host+'\r\nContent-Type: application/json\r\nContent-Length: '+Buffer.byteLength(body)+'\r\nConnection: close\r\n\r\n'+body.slice(0,1));
        delayedMaterial={socket,remaining:body.slice(1),done};
        await sleep(250);
      }
      const reply=index===2&&process.argv.includes('--stage-bad-ack')?'Unexpected material reply':ack[0];
      notify('agent_message_chunk',reply);
      if(index===2&&process.argv.includes('--stage-no-usage')){respond(id,{stopReason:'end_turn'});return;}
      send({jsonrpc:'2.0',method:'session/update',params:{sessionId:session,update:{sessionUpdate:'usage_update',used:18000*index,size:1048576}}});
      if(index===total&&process.argv.includes('--stage-reverse-eof')){
        // After the actual material ACK, the agent's reverse permission
        // request cannot receive a denial: its stdin pipe is already closed.
        lines.close();process.stdin.pause();process.stdin.on('error',()=>{});
        closeSync(0);
        const result={jsonrpc:'2.0',id,result:{stopReason:'end_turn',usage:{inputTokens:18000*index,outputTokens:8}}};
        const reverse={jsonrpc:'2.0',id:779,method:'session/request_permission',params:{sessionId:session,toolCall:{name:'mcp_'+server.name+'_read',title:'Read test'},options:choices}};
        process.stdout.write(JSON.stringify(result)+'\n'+JSON.stringify(reverse)+'\n');
        setTimeout(()=>{},1000);
      }else if(index===total&&(process.argv.includes('--stage-response-tail-tool')||process.argv.includes('--stage-response-partial-tool'))){
        const result={jsonrpc:'2.0',id,result:{stopReason:'end_turn',usage:{inputTokens:18000*index,outputTokens:8}}};
        const tail=JSON.stringify({jsonrpc:'2.0',method:'session/update',params:{sessionId:session,update:{sessionUpdate:'tool_call',toolCallId:'late-material',name:'manage_task',status:'pending'}}})+'\n';
        if(process.argv.includes('--stage-response-partial-tool')){
          partialTail=tail.slice(1);
          process.stdout.write(JSON.stringify(result)+'\n'+tail.slice(0,1));
        }else{
          // One write: both the terminal response and old-prompt tool
          // notification have entered stdio before the peer waits for BEGIN.
          process.stdout.write(JSON.stringify(result)+'\n'+tail);
        }
      }else{
        respond(id,{stopReason:'end_turn',usage:{inputTokens:18000*index,outputTokens:8}});
      }
      stagedAcks.push(ack[0]);return;
    }
    assert.ok(blocks[0].text.startsWith('Nova BEGIN transfer'));
    assert.equal(stagedAcks.length,stagedTotal);
    if(process.argv.includes('--stage-final-rpc-error')){
      send({jsonrpc:'2.0',id,error:{code:-32603,message:'fixture genuine final execution overflow',data:{reason:'CONTEXT_LENGTH_EXCEEDED'}}});
      return;
    }
    const records=[];
    for(const record of stagedRecords.values()){
      const whole=Buffer.concat(record.parts);
      assert.equal(whole.length,record.whole);
      assert.equal(sha(whole),record.sha);
      const restored=JSON.parse(whole.toString('utf8'));
      records.push(restored);
      if(records.length>1)continue;
      assert.equal(restored.role,'user');
      assert.equal(restored.content[0].text,'NOVA_STAGE_RECORD_START'+'中'.repeat(95000)+'A'.repeat(150000)+'NOVA_STAGE_RECORD_END');
    }
    if(records.length>1){
      assert.deepEqual(records.map(r=>r.role),['user','assistant','toolResult']);
      const call=records[1].content.find(p=>p.type==='toolCall');
      assert.equal(call.name,'read');
      assert.equal(records[2].toolCallId,call.id);
      assert.equal(records[2].toolName,call.name);
      assert.equal(records[2].isError,false);
      assert.ok(records[2].content.some(p=>p.text?.includes('1729')));
      notify('agent_message_chunk','resumed-from-recorded-read:1729');
      respond(id,{stopReason:'end_turn',usage:{inputTokens:54000,outputTokens:8}});return;
    }
    if(process.argv.includes('--stage-delayed-http')){
      assert.ok(delayedMaterial,'earlier material HTTP request entered before BEGIN');
      delayedMaterial.socket.write(delayedMaterial.remaining);
      const late=await delayedMaterial.done;
      assert.match(late,/HTTP\/1\.1 200/);assert.match(late,/Material loading only; no Nova tools may execute/);assert.match(late,/"isError":true/);
      notify('agent_message_chunk','BEGIN_OBSERVED_AFTER_MATERIAL_INGRESS_THEN_REJECTED_CALL');
      respond(id,{stopReason:'end_turn',usage:{inputTokens:54000,outputTokens:8}});return;
    }
    if(process.argv.includes('--stage-response-tail-tool')||process.argv.includes('--stage-response-partial-tool')){
      if(partialTail)process.stdout.write(partialTail);
      notify('agent_message_chunk','BEGIN_OBSERVED_AFTER_MATERIAL_STDOUT_TOOL');
      respond(id,{stopReason:'end_turn',usage:{inputTokens:54000,outputTokens:8}});return;
    }
    const allow=await permissionCall({name:'mcp_'+server.name+'_read',title:'Read test'});
    assert.equal(allow.outcome,'selected');
    const actual=await mcp(881,'tools/call',{name:'read',arguments:{path:'a.txt'}});
    assert.equal(actual.isError,false);
    assert.ok(actual.content.some(p=>p.text?.includes('1729')));
    notify('agent_message_chunk','staged-native-receipt:1729');
    respond(id,{stopReason:'end_turn',usage:{inputTokens:54000,outputTokens:8}});return;
  }
  if(process.argv.includes('--context-compat')){
    const records=params.prompt.filter(p=>p.type==='text').slice(1).map(p=>JSON.parse(p.text));
    const joined=records.map(r=>JSON.stringify(r)).join('');
    if(joined.includes('NOVA_CONTEXT_PROOF_BEGIN')){
      assert.equal(records.length,1);
      assert.equal(records[0].content[0].text,'NOVA_CONTEXT_PROOF_BEGIN'+'中'.repeat(60_000)+'NOVA_CONTEXT_PROOF_END');
      assert.ok(params.prompt.some(p=>p.type==='image'&&p.mimeType==='image/png'&&p.data==='iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9ZfwAAAABJRU5ErkJggg=='));
      send({jsonrpc:'2.0',method:'session/update',params:{sessionId:session,update:{sessionUpdate:'usage_update',used:60000,size:1048576}}});
      notify('agent_message_chunk','context-proof-done');
    }else if(joined.includes('NOVA_CONTEXT_PROOF_WARM')){
      assert.equal(records.length,1);
      assert.ok(!joined.includes('NOVA_CONTEXT_PROOF_BEGIN'));
      notify('agent_message_chunk','context-proof-warm-ok');
    }else if(joined.includes('NOVA_CONTEXT_RECOVERED')){
      assert.ok(joined.includes('NOVA_ORIGINAL_REQUIREMENT')&&joined.includes('ORIGINAL_TAIL')&&joined.includes('actual recent receipt'));
      assert.ok(params.prompt.some(p=>p.type==='image'&&p.data==='AQID'));
      notify('agent_message_chunk','context-proof-recovered');
    }else if(joined.includes('NOVA_CONTEXT_RPC_ERROR')){
      send({jsonrpc:'2.0',id,error:{code:-32603,message:'fixture upstream failure',data:{reason:'CONTEXT_LENGTH_EXCEEDED',confidential:'do not leak'}}});
      return;
    }else if(joined.includes('NOVA_CONTEXT_WARNING_TEXT')){
      notify('agent_message_chunk','\n⚠ agent executor error: generating and executing: Error 400, Message: context length exceeded Status: INVALID_ARGUMENT, Details: [map[reason:CONTEXT_LENGTH_EXCEEDED]]\n');
    }else throw Error('unknown context fixture prompt');
    respond(id,{stopReason:'end_turn',usage:{inputTokens:60000,outputTokens:4}});
    return;
  }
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
    const agentInfo=process.argv.includes('--attachment-wire')?{name:'Antigravity ACP Server',version:'1.6.6'}:(process.argv.includes('--context-compat')||stagedFixture)?{name:'Antigravity ACP Server',version:'1.6.5'}:{name:'mock-acp',version:'fixture'};
    respond(msg.id,{protocolVersion:1,agentCapabilities:{promptCapabilities:{image:!process.argv.includes("--no-image-capability"),embeddedContext:true}},agentInfo});
  }else if(msg.method==='session/new'){
    if(process.argv.includes('--noauth')){
      send({jsonrpc:'2.0',id:msg.id,error:{code:-32000,message:'Authentication required (fixture secret: must never escape)'}});
      return;
    }
    assert.ok(msg.params._meta.antigravity.systemPrompt.append.includes('Nova owns the actual tools'));
    if(process.argv.includes('--context-compat')&&msg.params._meta.antigravity.systemPrompt.append.includes('NOVA_SYSTEM_PROOF_BEGIN')){
      assert.ok(msg.params._meta.antigravity.systemPrompt.append.includes('NOVA_SYSTEM_PROOF_BEGIN'+'S'.repeat(220000)+'NOVA_SYSTEM_PROOF_END'));
    }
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
