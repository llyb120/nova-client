// A plan is created from this exact live human line. Provider IDs, paths,
// attachments and generated prompts are never copied between recipients.
import { publicText, sensitive } from "./privacy.ts";
import { discussionOnly, taskMatter, type Bot, type Task } from "./conversation.ts";
import { forbidsDelegation } from "./quickTurn.ts";
import type { RoutingContext } from "./routing.ts";

type Execute = { disposition:"execute-now"; when:"now" };
type Hold = { disposition:"keep-unchanged"; when:"not-now" } |
            { disposition:"defer"; when:"later"|"condition" } |
            { disposition:"clarify"; when:"unspecified" };
type Intent = Execute | Hold;
type Span = { target:string; start:number; end:number };
export type DraftChild = Span & Intent;
type Stage = "ready"|"sending"|"submitted"|"busy"|"blocked"|"unknown";
type DispatchChild = Span & Execute & { request:string; parent:string; binding:string; state:Stage };
type HeldChild = Span & Hold & { state:"held"; request?:never; parent?:never; binding?:never };
export type CompoundChild = DispatchChild | HeldChild;
export type Compound = { request:string; children:CompoundChild[] };
const quote = (s:string) => s.replace(/[.*+?^${}()|[\]\\]/g,"\\$&");
const opaque = (x:Task) => JSON.stringify([x.project,x.target,x.terminal,x.menuId,x.agyAccountId]);
const owned = (t:Task) => !!t.linked && !!t.project && !t.projectReview && !t.adopted && !t.approval &&
  !t.supersededBy && !t.attention && !t.terminal && (t.phase==="running" || t.phase==="done");
const changeVerb = "(?:修复|修改为|修改|改动|改成|改为|换成|调整为|调整|更新为|更新|替换为|新增|增加|添加|移除|删除|重命名|改)";
const actionable = new RegExp(changeVerb);
const lead = "(?:(?:请|帮我|麻烦)\\s*)*";
const conjunction = "\\s*(?:和|与|及|、|以及)\\s*";
const field = "[^，,；;。！!？?\\n]";
const subject = "[^：:，,。；;！？?!\\n]{1,100}?";
const plural = "(?:都|分别|各自|一起|均)";
const modality = "(?:要|需要|应该|得)?";

// Parse actual write-recipient positions. Mere mention of another title,
// e.g. a link, source or prerequisite, does not occupy one. The same grammar
// distinguishes a known pair from an edit whose other recipient is unknown.
// The latter is a refusal only, never a permission or inferred destination.
function commonEdit(text:string,left:string,right:string,whole:boolean) {
  const pair="("+left+")"+conjunction+"("+right+")";
  const end=whole?"[。！!]?\\s*$":"(?=$|[，,；;。！!？?\\n])";
  const body="("+field+"+?)";
  const declared="(?:这|该)?(?:两|二|2)(?:项(?:工作|任务|事项)?|个(?:工作|任务|事项))"+
    modality+plural+modality+changeVerb+"(?:一下|下)?[：:]\\s*";
  const labelledPair="("+left+")(?:\\s*[，,]\\s*|"+conjunction+")("+right+")";
  const rules=[
    lead+declared+labelledPair+"(?:[。；;，,]\\s*"+body+")?",
    // Action before an explicit list, with optional shared edit detail.
    lead+changeVerb+"(?:一下|下)?\\s*"+pair+"(?:[，,]\\s*"+body+")?",
    // List before an explicit plural action.
    lead+"(?:把|在)?\\s*"+pair+"\\s*"+modality+plural+modality+
      "(?:"+changeVerb+"[，,]\\s*"+body+")",
    lead+"(?:把|在)?\\s*"+pair+"\\s*(?:里|中)?"+modality+plural+modality+"("+changeVerb+field+"*)",
    // Shared property: no need for an extra 都 if the predicate edits it.
    lead+"(?:把|将)?\\s*"+pair+"的("+field+"{1,60}?(?:改成|换成|改为|更新为|替换为)"+field+"+?)",
  ];
  for(const rule of rules){
    const m=new RegExp("^\\s*"+rule+end).exec(text);
    if(m)return {left:m[1],right:m[2],body:m[3]};
  }
}

// Interpret control modifiers in the position where they govern the
// operation, not as arbitrary words anywhere in the message. A deferred
// request describes future intent, not a permission to execute today.
const stageVerb = "(?:提交|推送|发布|部署|合入|合并|上线|发版)";
const generalVerb = "(?:执行|操作|实施|动手|开始|继续|派发|跑|做|动|写)";
const operation = new RegExp(changeVerb+"|"+stageVerb+"|"+generalVerb+"|覆盖");
const isStage = new RegExp("^"+stageVerb+"$");
const isGeneral = new RegExp("^"+generalVerb+"$");
const negative = /(?:不(?:要|必|需要|允许|应|能|得|用|许)?|无需|无须|别|勿|禁止)(?:\s|再|去|现在|此刻|目前|暂时|马上|立即|立刻|实际|进行)*$/;
const later = /(?:暂缓|暂停|延迟|延期|推迟|延后|稍后|晚点|回头|之后|以后|后续|下次|待会|有空)(?:\s|再|去|开始|进行)*$/;
const conditional = /(?:^(?:如果|只有|等(?:待|到)?|待).{1,120}(?:后|再|才|就)|(?:完成|结束|通过|确认|批准|就绪|获批|同意)(?:后|之后)(?:再|才)?)[\s再去]*$/;
const reference = /^(?:(?:请|可|同时|并|以及|注意)\s*)*(?:参考|参照|对照|作为参考|仅供参考)/;
const preserve = /^(?:(?:请|同时|并|以及|注意)\s*)*(?:保留|保持|维持)/;
const stripLead = (s:string) => s.trim().replace(/^(?:(?:请(?:你)?|帮我|麻烦|但是|但|不过|然而|只是|同时|并且?|而且|也|先|现在|立刻|马上|直接|暂时|暂且|临时|再|把|将|只|仅)\s*)+/,"");
const objectKey = (s:string) => s.trim().replace(/^(?:把|将)\s*/,"").replace(/(?:一下|下|了|吧|即可|就好|都|均|分别)\s*$/,"").trim();
// A concrete field or downstream stage restriction is not an overall
// prohibition on the recipient. Never infer that distinction from arbitrary
// leftover words such as “但先实际”.
type ControlScope = { scope:"recipient" } |
  { scope:"object"; object:string } | { scope:"stage"; operation:string };
type Directive = { kind:"execute"; object:string } |
  ({ kind:"hold"; intent:Hold; constraint:boolean } & ControlScope) |
  { kind:"qualifier" } | { kind:"ambiguous" };
const hold = (intent:Hold,scope:ControlScope,constraint:boolean):Directive => ({kind:"hold",intent,constraint,...scope});
const clarify:Hold = {disposition:"clarify",when:"unspecified"};
const unchanged:Hold = {disposition:"keep-unchanged",when:"not-now"};
const delayed:Hold = {disposition:"defer",when:"later"};
const conditionalHold:Hold = {disposition:"defer",when:"condition"};
const uncertain = /(?:要不要|需不需要|该不该|是否|能否|可否|有没有必要|可不可以|能不能|值不值得|[?？])/;
// Leading control operators can govern a field before the verb too. Do not
// confuse a field like 移动端 or a temporary *immediate* fix with a deferral.
const leadingDelay = /^(?:暂缓|暂停|延期|推迟|延后)(?:再|去|开始|进行)*\s*/;
// Date/duration is a class of timing constraints, not a list of individual
// commands. These phrases reserve no scheduler work in this first version.
const calendar = "(?:明天|明日|后天|改天|下(?:个)?(?:周|星期|月|季度|年)|(?:过|等)\\s*[零一二三四五六七八九十两半0-9]+\\s*(?:秒|分钟|小时|天|周|个月|月|年)|\\d{1,2}月\\d{1,2}(?:日|号))";
const calendarHead = new RegExp("^"+calendar+"(?:后|之后)?(?:再|才)?(?!的)");
const calendarTail = new RegExp(calendar+"(?:后|之后)?(?:再|才)(?:做|执行|修改|修复|改)(?:一下|下)?$");
const resultative = /^(?:改成|改为|修改为|换成|调整为|更新为|替换为)$/;
const leadingDenial = /^(?:不要|无需|无须|不必|不用|不许|不允许|禁止|(?:别|勿)(?=把|将|现在|此刻|目前|暂时|马上|立即|立刻|再|去|进行|$))(?:\s|现在|此刻|目前|暂时|马上|立即|立刻|实际|再|去|进行)*/;
const leadingCondition = /^(?:(?:等(?:待|到)?|待).{1,100}?(?:后(?:再|才)?|再|才)|.{1,100}?(?:完成|结束|通过|确认|批准|就绪|获批|同意)(?:后|之后)(?:再|才)?)\s*/;

// Permission gates can be complete clauses (“等我确认”) or a trailing
// condition on an edit. They do not require an edit verb themselves.
const permissionGate=/(?:等(?:待|到)?|待)[^，,；;。!?？]{0,80}?(?:确认|批准|同意|授权|许可|审核通过|审阅|决定|回复|通知|点头|说可以)(?:后|之后)?(?:再|才)?$/;
const waitForActor=/(?:等(?:待|到)?|待)(?:我|你|他|她|他们|用户|主人|管理员|负责人|审批方)[^，,；;。!?？]{1,100}$/;
const waitingHead=/^(?:等(?:待|到)?|待|稍等)(?:一(?:下|会|会儿)|下)?$/;
const stateUnchanged=/^(.*?)(?:保持不变|保持原样|原样保留|维持现状|不变|照旧|照常)$/;
const explicitQualifier=/^(?:按照?|依照|遵循|沿用|使用|注意)(?:.{1,100})$/;
// Split an explicit control following an already complete edit even if
// the human omitted a comma. Consume the operator so nested “先/不要”
// will not become phantom clauses; a literal field assignment value is
// not classified as an additional instruction.
const inlineControl=/(?:但是|但|不过|然而|只是|而且|并且)\s*(?=先|暂|等|待|不|别|勿|禁止)|(?:(?:先|暂时|目前|现在)\s*)?(?:不要|别|勿|不许|不允许|禁止|不(?=改|动手|执行|动|做|实际|进行|开始))/g;
function splitDirectives(body:string):string[] {
  return body.split(/[，,]+/).flatMap(part=>{
    const result:string[]=[];let from=0;
    for(const m of part.matchAll(inlineControl)){
      const preceding=part.slice(from,m.index);
      if(actionable.test(preceding)&&!/(?:改成|改为|换成|调整为|更新为|替换为)\s*$/.test(preceding)){
        result.push(preceding);from=m.index;
      }
    }
    result.push(part.slice(from));return result;
  });
}
const wholeObject=/^(?:(?:这|那|此|该|每|本|整个|当前|此次|这次|本次|以上|上述|实际|现在|先|暂时|再)(?:项|个|次|件)?(?:工作|修改|操作|任务|项目|事项|需求|执行|事情|事|要求|内容|改动)?|工作|修改|操作|任务|事项|执行|全部|所有|任何|实际|原样|现状|它|我|你|用户|动手|开始|继续|进行)$/;
const concreteObject=(s:string)=>{
  const object=objectKey(stripLead(s));
  // Discourse fragments/pronouns are not a field target.
  return object&&!wholeObject.test(object)&&!/^(?:但|先|现在|实际|暂时|随后|之后|再|去|进行)$/.test(object)?object:"";
};

function controlledDirective(text:string,segment:string,verb:RegExpExecArray|null,objectMarker:boolean):Directive|undefined {
  const before=verb?text.slice(0,verb.index):text;
  const after=verb?text.slice(verb.index+verb[0].length):"";
  const condition=objectMarker?null:conditional.exec(before);
  const deferred=later.exec(before)??leadingDelay.exec(before);
  const denied=negative.exec(before)??leadingDenial.exec(before)??(verb&&(isGeneral.test(verb[0])||!after.trim())?/^(?:别|勿)/.exec(before):null);
  const control=condition??deferred??denied;
  if(!control)return;
  const negatedTime=denied && /(?:先|暂时|暂且|暂不|现在|此刻|目前|立即|立刻|马上)/.test(segment.slice(0,segment.length-after.length));
  const intent:Hold=condition?conditionalHold:deferred||negatedTime?delayed:unchanged;
  // An unmarked remainder *after* a control is a modifier, not proof
  // of a noun target. A subject before the control or a 把/将-marked field
  // is grammatically different from “但先”“真的”“实际”.
  const prefixObject=concreteObject(before.slice(0,control.index));
  const remainder=before.slice(control.index+control[0].length).trim();
  const markedObject=/^(?:把|将)\s*(.+)$/.exec(remainder);
  const beforeObject=prefixObject||(markedObject?concreteObject(markedObject[1]):"");
  const afterObject=concreteObject(after);
  let scope:ControlScope={scope:"recipient"};
  // Post-edit actions (submit, publish, merge) are separately named
  // restrictions; a general execution verb with no direct field is not.
  if(denied&&verb&&isStage.test(verb[0]))scope={scope:"stage",operation:verb[0]};
  else if(verb&&afterObject&&!(isGeneral.test(verb[0])&&(operation.test(afterObject)||/^(?:代码|文件|内容|改动)$/.test(afterObject))))scope={scope:"object",object:beforeObject+afterObject};
  else if(verb&&beforeObject&&(!remainder||!!markedObject||objectMarker))scope={scope:"object",object:beforeObject};
  return hold(intent,scope,!condition&&!deferred&&!!denied);
}

function readDirective(segment:string):Directive {
  const text=stripLead(segment);
  const leading=segment.trim().slice(0,segment.trim().length-text.length);
  const objectMarker=/(?:把|将)\s*$/.test(leading);
  if(!text||uncertain.test(segment))return {kind:"ambiguous"};
  if(forbidsDelegation(segment))return hold(unchanged,{scope:"recipient"},true);
  const approval=permissionGate.exec(text)??waitForActor.exec(text);
  // “把状态改成待确认” describes a field value, not an instruction to wait.
  // Otherwise a trailing permission gate is recipient-wide.
  if(approval && !(objectMarker && /^(?:等待|待)/.test(approval[0]) &&
      /(?:改成|改为|换成|调整为|更新为|替换为)$/.test(text.slice(0,approval.index))))
    return hold(conditionalHold,{scope:"recipient"},false);
  if(!objectMarker && waitingHead.test(text))return hold(delayed,{scope:"recipient"},false);
  const earlyCondition=objectMarker?null:leadingCondition.exec(text);
  if(earlyCondition || /^(?:如果|只有)/.test(text))
    return hold(conditionalHold,{scope:"recipient"},false);
  const calendarControl=(!objectMarker&&calendarHead.exec(text))||calendarTail.exec(text);
  if(calendarControl)return hold(delayed,{scope:"recipient"},false);
  const edit=actionable.exec(text),first=operation.exec(text);
  // Use an action controlled by a negation/temporal modifier first, even
  // when an edit verb follows it (“先别动手修改…”); for affirmative edits
  // prefer the actual edit verb so nouns like 移动端 are not mistaken.
  const controlled=controlledDirective(text,segment,first,objectMarker) ??
    (edit&&edit.index!==first?.index?controlledDirective(text,segment,edit,objectMarker):undefined);
  if(controlled)return controlled;
  if(preserve.test(text)){
    const object=concreteObject(text.replace(preserve,""));
    return hold(unchanged,object?{scope:"object",object}:{scope:"recipient"},true);
  }
  const maintaining=!edit&&stateUnchanged.exec(text);
  if(maintaining){
    const object=concreteObject(maintaining[1]);
    return hold(unchanged,object?{scope:"object",object}:{scope:"recipient"},true);
  }
  // Only recognizable non-executing context is neutral. An unknown tail
  // after a positive edit cannot itself supply immediate authority.
  if(reference.test(text)&&!/(?:并|然后|再|但|同时|之后).*(?:等|待|不|别|修复|修改|执行|动手)/.test(text))return {kind:"qualifier"};
  if(!edit && !first && explicitQualifier.test(text) && !/(?:等|待|不|别|暂|后再|确认|批准|授权)/.test(text))return {kind:"qualifier"};
  if(!edit || discussionOnly(segment,false))return {kind:"ambiguous"};
  const before=text.slice(0,edit.index),after=text.slice(edit.index+edit[0].length);
  if(resultative.test(edit[0])&&!after.trim())return {kind:"ambiguous"};
  const object=objectKey(resultative.test(edit[0])&&before?before:before+after);
  // Affirmative authority must have an imperative shape: an action on an
  // explicit object, a resultative field assignment, or verb-first command.
  const unresolvedModifier=/^(?:不|未|勿|别|禁止|日后|未来|届时|等待|等会|过|待)/;
  const resultAssignment=resultative.test(edit[0])&&before.length>0&&!unresolvedModifier.test(before)&&!/(?:再|才|然后|等到|待定|预计|计划|准备)/.test(before);
  const imperative=objectMarker ? edit.index>0 : edit.index===0 || resultAssignment ||
    (before.length>0 && !unresolvedModifier.test(before) && /^(?:一下|下|吧|即可)?$/.test(after) && !/(?:再|才|然后|等|待|预计|计划|准备)/.test(before));
  return object&&imperative ? {kind:"execute",object}:{kind:"ambiguous"};
}

export function recipientIntent(body:string,peerNames:readonly string[]=[]):Intent|undefined {
  const directives=splitDirectives(body).map(s=>({text:s.trim(),directive:readDirective(s)})).filter(x=>x.text);
  const edits=directives.filter(x=>x.directive.kind==="execute");
  const holds=directives.filter(x=>x.directive.kind==="hold");
  const ambiguous=directives.filter(x=>x.directive.kind==="ambiguous");
  // Do not distribute a control governing multiple matters, nor assign an
  // unrecognized operation/reference on a peer to one worker.
  const affectsGroup=/(?:这|上述|前面)?(?:两|二|2|所有|全部)(?:项|个)?(?:工作|事项|任务|项目|会话)|(?:两边|双方|两者|两项|两个)(?:都|均|一起|先(?:都|均))/;
  if(edits.some(x=>peerNames.some(n=>x.text.includes(n))) ||
     holds.some(x=>x.directive.kind==="hold" && (affectsGroup.test(x.text) ||
       (x.directive.intent.when!=="condition" && peerNames.some(n=>x.text.includes(n))))) ||
     ambiguous.some(x=>affectsGroup.test(x.text)||peerNames.some(n=>x.text.includes(n))) ||
     directives.some(x=>x.directive.kind==="qualifier" && peerNames.some(n=>x.text.includes(n)) && !reference.test(stripLead(x.text))))
    return;
  const strongest=(items:Hold[])=>items.find(x=>x.when==="condition")??items.find(x=>x.when==="later")??items[0];
  const whole=holds.flatMap(x=>x.directive.kind==="hold"&&x.directive.scope==="recipient"?[x.directive.intent]:[]);
  if(whole.length)return strongest(whole);
  if(!edits.length) {
    if(!holds.length || ambiguous.length)return;
    return strongest(holds.flatMap(x=>x.directive.kind==="hold"?[x.directive.intent]:[]));
  }
  // An explicit same-object prohibition revokes authority for that edit.
  // Independent field or post-edit stage restrictions remain in its exact
  // human span; no permission is created for any other action or time.
  const cancelled=holds.flatMap(x=>{
    const h=x.directive;
    return h.kind==="hold"&&h.scope==="object"&&edits.some(e=>e.directive.kind==="execute"&&(e.directive.object===h.object||e.directive.object.startsWith(h.object)))?[h.intent]:[];
  });
  if(cancelled.length)return strongest(cancelled);
  // The recipient is known, the edit was explicit, but the requirement is
  // not closed over every clause. Hold only it; never guess a worker action
  // or replay it automatically, and let independently authorized peers run.
  if(ambiguous.length || holds.some(x=>x.directive.kind==="hold"&&x.directive.intent.disposition==="defer"&&!x.directive.constraint))return clarify;
  return {disposition:"execute-now",when:"now"};
}
// A missing second target is not authorization to send both instructions
// to the remaining target. Match one exact known name in a syntactically
// explicit edit list even when the other name is absent from routing.
export function explicitGroupEdit(bot:Pick<Bot,"tasks">,text:string) {
  const known=[...new Set(bot.tasks.map(t=>t.matter?.title || t.title).filter(t=>t && text.includes(t)))];
  if(!known.length)return false;
  const names=known.sort((a,b)=>b.length-a.length).map(quote).join("|");
  if(new RegExp("^\\s*"+lead+"(?:"+names+")[：:][^；;]*[；;]\\s*"+subject+"[：:]").test(text) ||
     new RegExp("^\\s*"+lead+subject+"[：:][^；;]*[；;]\\s*(?:"+names+")[：:]").test(text))return true;
  return !!(commonEdit(text,names,subject,false) || commonEdit(text,subject,names,false));
}
export function planCompound(bot:Pick<Bot,"tasks">,text:string,route:RoutingContext):DraftChild[]|undefined {
  if(sensitive(text) || publicText(text)!==text.trim() || text.length>1400 || /[?？]|只改|仅改|只讨论|例子|示例|假设|举例|是否|能否|可否|引述|原话/.test(text))return;
  const routed=route.matches;
  if(routed.length>2 || routed.some(m=>m.kind!=="task"))return;
  const latest=new Map(bot.tasks.map(t=>[taskMatter(t).id,t]));
  const recognized=new Set(bot.tasks.filter(t=>routed.some(r=>r.id===t.id)).map(t=>taskMatter(t).id));
  const otherNames=[...latest].map(([matter,t])=>({matter,id:t.id,title:publicText(taskMatter(t).title).slice(0,100),kind:"task" as const}));
  // A known but unbound matter can be explicitly kept untouched; that
  // does not create any permission to start or steer it. Positive work is
  // still restricted to the actual routed, owned native session.
  const matches=[...routed,...(routed.length<2?otherNames.filter(m=>
    !recognized.has(m.matter)&&m.title.length>=2&&text.includes(m.title)):[])];
  if(matches.length!==2)return;
  const [a,b] = matches;
  if(a.id===b.id || a.title===b.title)return;
  const target = (s:string) => [a,b].find(x=>x.title===s);
  const names = [a,b].map(m=>quote(m.title)).sort((a,b)=>b.length-a.length).join("|");
  const span = (name:string,body:string,start:number):DraftChild|null => {
    const t=target(name);
    const intent=t && recipientIntent(body,[...new Set([...matches,...otherNames].filter(m=>m.title!==t.title).map(m=>m.title))]);
    if(!t || !intent || sensitive(body) || start<0 ||
        !bot.tasks.some(task=>task.id===t.id&&(intent.disposition!=="execute-now"||
          routed.some(m=>m.id===t.id)&&owned(task))))return null;
    return {target:t.id,start,end:start+body.length,...intent};
  };
  const common=commonEdit(text,names,names,true);
  if(common?.body && common.left!==common.right){
    const start=text.lastIndexOf(common.body),left=span(common.left,common.body,start),right=span(common.right,common.body,start);
    if(left&&right)return [left,right];
  }
  // Each fenced clause must account for all the text. Never publish one half
  // of a request merely because a second clause wasn't understood.
  const separate = new RegExp("^\\s*"+lead+"("+names+")[：:]\\s*([^；;。\\n]+?)[；;]\\s*("+names+")[：:]\\s*([^；;。\\n]+?)[。！!]?\\s*$").exec(text);
  if(separate && separate[1]!==separate[3]){
    const left=span(separate[1],separate[2],text.indexOf(separate[2],text.indexOf(separate[1])+separate[1].length));
    const right=span(separate[3],separate[4],text.lastIndexOf(separate[4]));
    if(left&&right)return [left,right];
  }
}
export function createJournal(bot:Pick<Bot,"tasks">,request:string,plan:DraftChild[],uuid:()=>string):Compound {
  if(plan.length<2 || new Set(plan.map(c=>c.target)).size!==plan.length)throw Error("目标不明确");
  const children:CompoundChild[]=plan.map(p=>{
    const task=bot.tasks.find(t=>t.id===p.target);
    if(!task)throw Error("目标工作已变化");
    if(p.disposition!=="execute-now")return {...p,state:"held"};
    if(!owned(task))throw Error("目标工作已变化");
    return {...p,request:uuid(),parent:task.request,binding:opaque(task),state:"ready"};
  });
  const requests=children.flatMap(c=>c.state==="held"?[]:[c.request]);
  if(new Set([request,...requests]).size!==requests.length+1)throw Error("派发编号重复");
  return {request,children};
}
export function boundChild(tasks:Task[],child:CompoundChild):Task|undefined {
  if(child.state==="held")return;
  return tasks.find(t=>t.id===child.target && t.request===child.parent && owned(t) && opaque(t)===child.binding);
}
export function reserveChild(j:Compound,id:string):boolean {
  const c=j.children.find(c=>c.request===id);if(c?.state!=="ready")return false;c.state="sending";return true;
}
export function settleChild(j:Compound,id:string,state:Exclude<Stage,"ready"|"sending">):boolean {
  const c=j.children.find(c=>c.request===id);if(c?.state!=="sending")return false;c.state=state;return true;
}
export function recoverChildren(j:Compound) { for(const c of j.children)if(c.state==="sending")c.state="unknown"; }
