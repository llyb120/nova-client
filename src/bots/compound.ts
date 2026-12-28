// A plan is created from this exact live human line. Provider IDs, paths,
// attachments and generated prompts are never copied between recipients.
import { publicText, sensitive } from "./privacy.ts";
import { discussionOnly, sourceDigest, taskMatter, type Bot, type Task } from "./conversation.ts";
import { forbidsDelegation } from "./quickTurn.ts";
import { buildRouting, type RoutingContext } from "./routing.ts";

type Execute = { disposition:"execute-now"; when:"now" };
type Hold = { disposition:"keep-unchanged"; when:"not-now" } |
            { disposition:"defer"; when:"later"|"condition" } |
            { disposition:"clarify"; when:"unspecified" };
type Intent = Execute | Hold;
type CommandFrame={verb:string;object:string};
type Span = { target:string; start:number; end:number; newTitle?:string; frame?:CommandFrame; authority?:CommandFrame };
export type DraftChild = Span & Intent;
type Stage = "ready"|"sending"|"submitted"|"busy"|"blocked"|"unknown";
type DispatchChild = Span & Execute & { request:string; parent:string; binding:string; state:Stage };
type HeldChild = Span & Hold & { state:"held"; request?:never; parent?:never; binding?:never };
export type CompoundChild = DispatchChild | HeldChild;
export type Compound = { request:string; children:CompoundChild[]; rootWitness?:string };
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
    const m=new RegExp("^\\s*"+rule+end,"iu").exec(text);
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
const stripLead = (s:string) => s.trim().replace(/^(?:(?:请(?:你)?|帮我|麻烦|但是|但|不过|然而|只是|同时|并且?|而且|也|先|现在|立刻|马上|直接|暂时|暂且|临时|再|继续|接着|另外|把|将|只(?:需要|需|要)?|仅(?:需要|需|要)?)\s*)+/,"");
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

const englishVerb="(?:updat(?:e|ing)|fix(?:ing)?|edit(?:ing)?|modif(?:y|ying)|chang(?:e|ing)|set(?:ting)?|adjust(?:ing)?|replace|repair|add|remove|delete)";
const englishLead="(?:(?:please|only|just|and|then|also|continue(?:\\s+to)?)\\s+)*";
const englishReference=/^(?:refer to|reference|use .+ as (?:a )?reference)\b/i;
function englishDirective(segment:string):Directive|undefined {
  const text=segment.trim().replace(/[.!。！]+$/,"").replace(new RegExp("^"+englishLead,"i"),"");
  if(!/^[a-z]/i.test(text))return;
  if(englishReference.test(text))return {kind:"qualifier"};
  if(/^(?:do not|don't|don’t|never|no need to)\s+/i.test(text)){
    const rest=text.replace(/^(?:do not|don't|don’t|never|no need to)\s+/i,"");
    if(/^(?:commit|push|publish|deploy|merge|submit)\b/i.test(rest))return hold(unchanged,{scope:"stage",operation:rest},true);
    return hold(unchanged,{scope:"recipient"},true);
  }
  const retained=/^(?:leave|keep|preserve|retain)\s+(.+?)(?:\s+(?:unchanged|as is|intact))?$/i.exec(text);
  if(retained){
    const object=retained[1].trim().toLocaleLowerCase();
    return hold(unchanged,/^(?:all|everything|it|this|this work|the whole task|the entire task)$/.test(object)
      ?{scope:"recipient"}:{scope:"object",object},true);
  }
  if(/^(?:wait|hold off|defer|postpone)\b/i.test(text))return hold(delayed,{scope:"recipient"},false);
  if(/[?？]|\b(?:if|unless|until|after|before|subject to)\b/i.test(text))return {kind:"ambiguous"};
  if(/\b(?:do not|don't|don’t|never|no need to|hold off|later)\b/i.test(text))return {kind:"ambiguous"};
  const edit=new RegExp("^"+englishVerb+"\\s+(.+)$","i").exec(text);
  return edit?{kind:"execute",object:edit[1].trim().toLocaleLowerCase()}:undefined;
}

function readDirective(segment:string):Directive {
  if(forbidsDelegation(segment))return hold(unchanged,{scope:"recipient"},true);
  // Closing gratitude contributes neither work nor a new recipient. Any
  // unclassified substantive tail is still an ambiguity, not a qualifier.
  if(/^(?:(?:非常|十分)?(?:谢谢|感谢|多谢)(?:你|您|了)?|辛苦了|(?:many\s+)?thanks(?:\s+a lot)?|thank you(?:\s+very much)?)[。！!.\s]*$/i.test(segment.trim()))
    return {kind:"qualifier"};
  const english=englishDirective(segment);if(english)return english;
  const text=stripLead(segment);
  const leading=segment.trim().slice(0,segment.trim().length-text.length);
  const objectMarker=/(?:把|将)\s*$/.test(leading);
  if(!text||uncertain.test(segment))return {kind:"ambiguous"};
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

const titleKey=(s:string)=>s.normalize("NFKC").toLocaleLowerCase();
const literalTitle=(s:string)=>quote(s.normalize("NFKC"))+(/[a-z0-9_-]$/i.test(s)?"(?![a-z0-9_-])":"");
const mentionsTitle=(text:string,name:string)=>new RegExp((/^[a-z0-9_-]/i.test(name)?"(?<![a-z0-9_-])":"")+literalTitle(name),"iu").test(text.normalize("NFKC"));

export function recipientIntent(body:string,peerNames:readonly string[]=[]):Intent|undefined {
  body=body.normalize("NFKC");
  const directives=splitDirectives(body).map(s=>({text:s.trim(),directive:readDirective(s)})).filter(x=>x.text);
  const edits=directives.filter(x=>x.directive.kind==="execute");
  const holds=directives.filter(x=>x.directive.kind==="hold");
  const ambiguous=directives.filter(x=>x.directive.kind==="ambiguous");
  // Do not distribute a control governing multiple matters, nor assign an
  // unrecognized operation/reference on a peer to one worker.
  const affectsGroup=/(?:这|上述|前面)?(?:两|二|2|所有|全部)(?:项|个)?(?:工作|事项|任务|项目|会话)|(?:两边|双方|两者|两项|两个)(?:都|均|一起|先(?:都|均))/;
  if(edits.some(x=>peerNames.some(n=>mentionsTitle(x.text,n))) ||
     holds.some(x=>x.directive.kind==="hold" && (affectsGroup.test(x.text) ||
       (x.directive.intent.when!=="condition" && peerNames.some(n=>mentionsTitle(x.text,n))))) ||
     ambiguous.some(x=>affectsGroup.test(x.text)||peerNames.some(n=>mentionsTitle(x.text,n))) ||
     directives.some(x=>x.directive.kind==="qualifier" && peerNames.some(n=>mentionsTitle(x.text,n)) && !reference.test(stripLead(x.text)) && !englishReference.test(x.text)))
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
// Two separately addressed natural clauses are not a single task with a
// long prompt. Recognize only a literal known title in a recipient
// position (title + directive, or edit verb + title). The existing
// recipientIntent check still determines timing/polarity over the full
// exact span. Mere mentions/references or unknown prose grant nothing.
const naturalLead = "(?:(?:请(?:你)?|帮我|麻烦|继续|接着|同时|另外|再|并且?|以及|把|将|只(?:需要|需|要)?|仅(?:需要|需|要)?)\\s*)*";
type NamedClause = {name:string; body:string; start:number; intent?:Intent; reference?:true};
function namedNaturalClause(text:string,names:string):NamedClause|undefined {
  const labelled=new RegExp("^\\s*(?:"+naturalLead+"|"+englishLead+")("+names+")\\s*(?:[：:]\\s*|的|'s\\s*)?(.+?)\\s*$","iu").exec(text);
  if(labelled){
    const start=text.indexOf(labelled[2],text.indexOf(labelled[1])+labelled[1].length);
    const qualifier=/^(?:(?:仅|只)(?:作|做|供|用作)?参考|(?:仅|只)?作为参考|for reference|reference only|just a reference)[。！!.\s]*$/i.test(labelled[2]);
    if(start>=0)return {name:labelled[1],body:labelled[2],start,intent:recipientIntent(labelled[2]),...(qualifier?{reference:true as const}:{})};
  }
  const verbFirst=new RegExp("^\\s*(?:"+naturalLead+"(?:(?:不要|不必|不用|无需|不|别)\\s*)?"+changeVerb+"\\s*|"+englishLead+"(?:(?:do not|don't|don’t|no need to)\\s+"+englishVerb+"|"+englishVerb+"|leave|keep|preserve|retain)\\s+(?:the\\s+)?)("+names+")(?:的|里|中|'s)?[^。！？?!\\n]*\\s*$","iu").exec(text);
  const body=text.trim();
  if(verbFirst)return {name:verbFirst[1],body,start:text.indexOf(body),intent:recipientIntent(body)};
}
function naturalPairs(text:string,names:string) {
  const source=text.trimEnd().replace(/[。！!.]$/,"");
  const pairs:Array<readonly [NamedClause,NamedClause]>=[];
  const atomic=(body:string)=>!/[，,；;。！？?!\n]/.test(body)&&
    !new RegExp("(?:同时|并且?|另外|接着|然后|以及|\\b(?:and|then|also)\\b).*(?:"+changeVerb+"|\\b"+englishVerb+"\\b)","iu")
      .test(body.replace(/^(?:同时|并且?|另外|接着|然后|以及|and\b|then\b|also\b)\s*/i,""));
  for(const m of source.matchAll(/[，,；;]|同时|并且?|另外|接着|然后|以及|\b(?:and|then|also)\b/giu)){
    const punctuation=/^[，,；;]/.test(m[0]);
    if(!punctuation&&/[，,；;]\s*$/.test(source.slice(0,m.index)))continue;
    const offset=m.index+(punctuation?m[0].length:0);
    const left=namedNaturalClause(source.slice(0,m.index),names),right=namedNaturalClause(source.slice(offset),names);
    // Natural splitting only admits two complete atomic clauses. Colons
    // separately fence comma-qualified edits; a third unknown item cannot
    // silently become part of the other recipient's instructions.
    if(left&&right&&titleKey(left.name)!==titleKey(right.name)&&!left.reference&&!right.reference&&
      atomic(left.body)&&atomic(right.body))
      pairs.push([{...left},{...right,start:right.start+offset}]);
  }
  return pairs;
}
type ExecutorPrefix={raw:string;genericLyra:boolean};
export type RecipientAuthorization={kind:"ordinary"}|{kind:"held"}|{kind:"answer"}|{kind:"single";target?:string;title:string;exclusive?:true}|{kind:"group";plan?:DraftChild[];executor?:ExecutorPrefix};
function executorPrefix(text:string):ExecutorPrefix|undefined{
  const generic=/^\s*(?:(?:请|帮我|麻烦)\s*)*(?:用|使用|改用|换成|换|让|交给|切换到)\s*lyra(?![a-z0-9_-])\s*|^\s*(?:please\s+)?use\s+lyra\s+to\s+/i.exec(text);
  if(generic)return {raw:generic[0],genericLyra:true};
  const other=new RegExp("^\\s*"+lead+"(?:用|使用|改用|换成|换|让|交给|切换到)\\s*[^，,；;。！？?!\\n]{1,64}?(?=(?:把|将|继续|接着|"+changeVerb+"))","i").exec(text)
    ??/^\s*(?:please\s+)?(?:use|switch to)\s+[^,;!?]{1,64}?\s+(?:to|and)\s+/i.exec(text);
  if(other)return {raw:other[0],genericLyra:false};
}
const exclusiveRecipient=(text:string)=>/^(?:(?:请|帮我|这次|现在|先|就)\s*)*(?:只|仅)(?:要|需要)?(?:修改|改动|改|调整|处理)/.test(text);
function recipientClauses(text:string,names:string){
  const clauses=text.split(/[，,；;。！!\n]|同时|并且?|另外|接着|然后|以及|\b(?:and|then|also)\b/giu)
    .map(part=>part.trim().replace(/[。！!.]+$/,"")).filter(Boolean);
  return {clauses,named:clauses.map(part=>namedNaturalClause(part,names))};
}
function recipientScope(text:string,names:string,parsed:ReturnType<typeof recipientClauses>):boolean{
  if(new RegExp("^\\s*"+lead+"(?:"+names+")[：:][^；;]*[；;]\\s*"+subject+"[：:]","iu").test(text)||
    new RegExp("^\\s*"+lead+subject+"[：:][^；;]*[；;]\\s*(?:"+names+")[：:]","iu").test(text)||
    commonEdit(text,names,subject,false)||commonEdit(text,subject,names,false))return true;
  // A hard clause boundary can open independent work. If one clause
  // addresses a known recipient and another contains an affirmative edit
  // without a resolvable recipient, no worker may absorb both clauses.
  const hardClauses=text.split(/[；;]/).map(part=>part.trim().replace(/[。！!.]+$/,"")).filter(Boolean);
  const namedHard=hardClauses.map(part=>namedNaturalClause(part,names));
  if(hardClauses.length>1&&namedHard.some(c=>c?.intent?.disposition==="execute-now")&&
    hardClauses.some((part,i)=>!namedHard[i]&&recipientIntent(part)?.disposition==="execute-now"))return true;
  const {clauses,named}=parsed;
  const explicitlyExclusive=exclusiveRecipient(text);
  // Adjacent imperative clauses can be independent even without a
  // semicolon. A coordinated noun (“headers and footer”) is not another
  // command. Preserve explicit single-target result assignments, but an
  // unidentified additional affirmative edit cannot be borrowed by A.
  if(named.some(c=>c?.intent?.disposition==="execute-now")&&clauses.some((part,i)=>
    !named[i]&&recipientIntent(part)?.disposition==="execute-now"&&
    !(explicitlyExclusive&&/^(?:(?:把|将)\s*[^，,。；;?!\n]{1,80}?)?(?:改成|改为|换成|调整为|更新为|替换为)/.test(part))))return true;
  const addressed=named.flatMap(c=>c&&!c.reference?[c]:[]);
  const pairs=naturalPairs(text,names);
  addressed.push(...pairs.flat());
  const distinct=new Set(addressed.map(c=>titleKey(c.name)));
  if(distinct.size>1){
    const executes=new Set(addressed.filter(c=>c.intent?.disposition==="execute-now").map(c=>titleKey(c.name)));
    if(/^(?:(?:请|帮我|这次|现在|先|就)\s*)*(?:只|仅)(?:要|需要)?(?:修改|改动|改|调整|处理)/.test(text)){
      // Keep a literal single-recipient edit with genuine reference or
      // preservation qualifiers. Conflicting second edits are not that.
      if(executes.size<=1 && addressed.every(c=>c.intent?.disposition==="keep-unchanged"||executes.has(titleKey(c.name))))return false;
    }
    return true;
  }
  return new RegExp("^\\s*"+englishLead+englishVerb+"\\s+(?:the\\s+)?(?:"+names+")\\s+(?:and|&)\\s+(?:the\\s+)?(?:"+names+")","iu").test(text);
}
// Recognize the scope of an independent-work declaration before any
// ordinary focus/quoted-reply fallback. Recognition is intentionally broader
// than authorization: an unparsed clause can block routing but cannot start work.
const opening = String.raw`(?:(?:另外|另行|单独|独立|同时|并且|并|再|请)\s*)*(?:另开|新开|新建|新设|创建|另做|开)(?:一个|一项|一件|个|项|件)?(?:独立的?|新的?)?(?:事项|任务|会话|工作|专项|事情|事)|(?:(?:also|separately|and|please)\s+)*(?:start|open|create|take on)\s+(?:(?:a\s+|an\s+)?(?:separate\s+|independent\s+|new\s+)+|another\s+|one more\s+)(?:matter|task|session|job)\b`;
const opener=new RegExp("^(?:"+opening+")","iu");
const openingAnywhere=new RegExp(opening,"iu");
const newRecipientDeclaration=/(?:另(?:一|一个|一项)?|另一件|其他一项)(?:事项|任务|会话|工作|专项|事情)|\b(?:another|one more|a separate|an independent)\s+(?:matter|task|session|job)\b/iu;
const hasNewScope=(s:string)=>openingAnywhere.test(s)||newRecipientDeclaration.test(s);
const continuationCue=/(?:继续|接着|续做)|\b(?:continue|resume|carry on|follow up|keep (?:doing|working|going))\b/iu;
const mixedFence=/[，,；;。\n]\s*|另外|同时|并且|然后|接着|以及|\b(?:and(?:\s+(?:then|also))?|then|also|separately)\b\s*/giu;
const hardFence=/[；;。\n]/u;
const noCommit=/^(?:\s*(?:如果|假如|假设|设想|想象|比如|例如|举例|试想|引述|引用|我(?:是说|说过|说的是|举例)|(?:他|她|对方)(?:说|提到)|原文|引言)|\s*(?:if|suppose|imagine|hypothetically|assuming|assume|for example|quote|let's say)\b)|[?？]|例子|示例|原话|是否|能否|可否/iu;
const groupControl=/(?:这|上述|前面)?(?:两|二|2|所有|全部)(?:项|个)?(?:工作|事项|任务|会话)?(?:都|均|一起|一律|先|暂|再|等|待|不要|不得|不|别)|(?:两边|双方|两者)(?:都|均|一起)|\b(?:both|all (?:the )?(?:tasks|matters))\s+(?:must|should|need|wait|do not|don't|only|are|will)\b/iu;
export function resumesNamed(body:string,title:string):boolean {
  return new RegExp("^\\s*(?:请\\s*)?(?:继续|接着(?:做)?|(?:please\\s+)?continue(?:\\s+with)?\\s+)\\s*"+literalTitle(title)+"\\s*$","iu").test(body);
}
// Grammatical control operators, not isolated nouns. “等待页面” and
// “审批流程文档” name objects; a modal/temporal clause governing execution
// withholds permission. An unparsed nominal is separately rejected below.
const dependencyControl=/(?:^(?:等(?:待|到)?|待).{0,80}(?:后|再|才|通过|同意|批准|签字|点头)$|(?:但|不过|还|先|须|需|要|必须)(?:要|先|必须)?(?:等(?:待|到)?|等待|待)|(?:必须|须|需|尚未|未获|需要)(?:先|再|经|经过|由|获得|获|取得|得到|通过|被|等待|等|待).{0,80}|(?:须|需|需要|必须|得|要).{0,48}(?:批准|审批|确认|同意|许可|授权|签字|签核|审阅|点头)(?:后|之后|再|才|方|$)|(?:等|待).{1,60}(?:批准|审批|确认|同意|许可|授权|签字|签核|点头)(?:后|再|才|方|$)|(?:只有|除非|如果)|(?:后|之后)(?:再|才)|(?:确认|批准|同意|授权|许可|获批|点头|签字|签核)(?:后(?!的)|再|才)|(?:方|才)(?:可|能|允许|开始|执行)|\b(?:until|unless|upon|after|before|if|pending|subject to|provided that|conditional on|only when|only if)\b|\b(?:wait(?:ing)?\s+(?:for|until)|(?:must|requires?|needs?|without)\s+.{0,48}(?:approval|confirmation|authorization|permission|sign-off|consent))\b)/iu;
const delayControl=/(?:暂缓|暂停|延迟|延期|推迟|稍后|晚点|回头|到时候|届时)|(?:改|延|推|放|挪|安排)到(?:明天|明日|后天|下周|下个月)|\b(?:later|hold off|defer|postpone|not yet)\b/iu;
const negativeControl=/(?:禁止|不得|不能|不允许|不许|无需|不用|不要|不必|不再|暂不|先不|暂时不|先别|别(?:急|做|动|开始|执行|派发)|勿(?:动|做|执行))|\b(?:do not|don't|don’t|never|no need to)\b/iu;
// A demonstrative or backward reference cannot independently identify
// the subject of a new job. Never borrow the sibling's subject/history.
const backReference=/(?:刚才|刚刚|之前|此前|先前|前面|前述|上述|上次|所说|说过|提过|提到的|(?:这|那|哪)(?:一)?(?:个|份|件|项|些|种|段|条|里|部分|批|套|版)|(?:同一|相同)(?:个|份|件|项|内容)|刚(?:提|说))|\b(?:this|that|these|those|it|them|same|previous|earlier|aforementioned|above|mentioned|as discussed|former|latter)\b/iu;
const groupReference=/(?:这|那|上述|前面)?(?:两|二|2|所有|全部)(?:项|个)?(?:工作|事项|任务|会话)|(?:两项|两边|双方|两者)|\b(?:both|all (?:the )?(?:tasks|matters))\b/iu;
const groupRestriction=(text:string)=>groupControl.test(text)||text.split(/[，,；;。\n]/u).some(s=>groupReference.test(s)&&
  (dependencyControl.test(s)||delayControl.test(s)||negativeControl.test(s)||discussionGate.test(s)));
const unclosedGrammar=/[；;，,。!?！？\n]|(?:另外|然后|并且|以及|同时|但是|但要|不过|然而|只是|否则|而且|要等|需等|须等|参考|参照|对照|保持|照旧|暂定)|\b(?:and|then|but|however|rather than|or|reference|refer to|keep|preserve)\b/iu;
// A mixed child is automatically executable only in the supported closed
// imperative grammar. For unquoted text the object must be a complete
// nominal (a work artifact, UI/code field, named document, data or file),
// not an arbitrary sequence of letters containing a second predicate.
// Literal object names may also be quoted. Unknown grammar is clarification.
const zhNominal=/(?:报告|报表|月报|日报|周报|简报|清单|名单|计划|方案|文档|文件|说明|纪要|稿件|草案|记录|材料|资料|数据|信息|日志|表格|指标|工时|汇总|统计|预算|财报|清点|代码|模块|功能|接口|测试|用例|页面|表头|标题|按钮|布局|样式|字段|参数|选项|设置|配置|目录|路径|规则|流程|任务|菜单|列表|页面|页|图表|说明书|公告|通知|日程|摘要)$/u;
const enNominal=/\b(?:reports?|summar(?:y|ies)|notes?|minutes|documents?|files?|lists?|plans?|drafts?|records?|materials?|data|logs?|tables?|metrics?|hours?|budgets?|code|modules?|features?|interfaces?|tests?|pages?|headers?|titles?|buttons?|layouts?|styles?|fields?|parameters?|options?|settings?|configurations?|directories|paths?|rules?|workflows?|tasks?|menus?|forms?|charts?|instructions?|notices?|schedules?)$/iu;
// A recognized noun head followed by a second predicate is not one
// atomic object, even if the phrase ends in another valid noun. This
// closes scope structurally rather than accumulating particular endings.
const zhSecondPredicate=new RegExp("(?:"+zhNominal.source.replace(/\$$/,"")+")"+"[^，,；;。\\n]{0,48}(?:"+changeVerb+"|"+stageVerb+"|"+generalVerb+"|整理|汇总|撰写|统计|归纳|总结|签字|签核|批准|同意|审批|授权)","u");
const enSecondPredicate=new RegExp(enNominal.source.replace(/\$$/,"")+"\\s+.{0,60}\\b(?:"+englishVerb+"|draft|summarize|count|approve[ds]?|sign(?:s|ed)?|authoriz(?:e|es|ed)|launch(?:es|ed)?|submit(?:s|ted)?|start(?:s|ed)?|execute[ds]?)\\b","iu");
const discussionGate=/(?:只|仅)(?:作|做|进行)?(?:讨论|咨询|解释|记录|参考|评估|研究|询问)|(?:不|别|勿)(?:派单|派发|委派|执行|动手|启动|开工|实际操作)|\b(?:discussion only|only discuss|only for discussion|for reference only|no dispatch|no execution|do not delegate|not for execution)\b/iu;
const modalObject=/(?:须经|需经|须由|需由|必须|应当|方可|才可|仅限|仅作|只作|不得|不允许|未经|等到|待到|尚未|未获)|\b(?:must|should|may only|can only|shall|requires?|needs?|upon|subject to|provided that)\b/iu;
function nominalObject(object:string):boolean {
  const s=object.trim();
  if(!s||s.length>100||noCommit.test(s)||groupRestriction(s)||dependencyControl.test(s)||delayControl.test(s)||
     negativeControl.test(s)||discussionGate.test(s)||modalObject.test(s)||unclosedGrammar.test(s)||backReference.test(s))return false;
  if(/^(?:「[^「」\n]+」|“[^“”\n]+”|"[^"\n]+")$/u.test(s))return true;
  if(/^[A-Za-z0-9_./\\-]{1,80}\.[A-Za-z0-9]{1,8}$/u.test(s))return true;
  return /^[\p{L}\p{N} _-]{1,100}$/u.test(s)&&
    (zhNominal.test(s)&&!zhSecondPredicate.test(s)||enNominal.test(s)&&!enSecondPredicate.test(s));
}
const synthesisVerb="(?:整理|汇总|撰写|统计|归纳|总结)";
const englishSynthesis="(?:draft|summarize|summarise|count|outline)";
const simpleScalar=/^(?:[\d.]+(?:\s*(?:毫秒|秒|分钟|小时|天|px|rem|em|ms|s|%))?|true|false|on|off|yes|no|中文|英文|简体中文|繁体中文|深色|浅色|红色|蓝色|黑色|白色|启用|关闭|开启|禁用|「[^「」\n]+」|"[^"\n]+")$/iu;
export function closedMixedFrame(body:string,existingTitle?:string):CommandFrame|undefined {
  const s=body.normalize("NFKC").trim();
  if(existingTitle&&resumesNamed(s,existingTitle))return {verb:"resume",object:existingTitle};
  if(!s||noCommit.test(s)||groupRestriction(s)||dependencyControl.test(s)||delayControl.test(s)||
     negativeControl.test(s)||discussionGate.test(s)||modalObject.test(s)||unclosedGrammar.test(s))return;
  const assignment=new RegExp("^"+lead+"(把|将)\\s*(.+?)\\s*(改成|改为|换成|调整为|更新为|替换为)\\s*(.+)$","u").exec(s);
  if(assignment&&nominalObject(assignment[2])&&simpleScalar.test(assignment[4]))
    return {verb:assignment[1],object:s.slice(s.indexOf(assignment[1])+assignment[1].length).trim()};
  const zh=new RegExp("^"+lead+"(?:(?:继续|接着|现在|直接|先)\\s*)*("+changeVerb+"|"+synthesisVerb+")\\s*(.+)$","iu").exec(s);
  const en=new RegExp("^"+englishLead+"("+englishVerb+"|"+englishSynthesis+")\\s+(.+)$","iu").exec(s);
  const direct=zh??en;
  if(!direct||!nominalObject(direct[2]))return;
  return {verb:direct[1],object:direct[2]};
}
function newWorkIntent(body:string,peers:string[],existingTitle?:string):Intent {
  const text=body.normalize("NFKC").trim();
  if(existingTitle&&resumesNamed(text,existingTitle))return {disposition:"execute-now",when:"now"};
  if(dependencyControl.test(text))return conditionalHold;
  if(delayControl.test(text)||calendarHead.test(text)||calendarTail.test(text))return delayed;
  if(negativeControl.test(text)||discussionGate.test(text)||forbidsDelegation(text))return unchanged;
  // Reuse the established permission/recipient interpreter on the same
  // literal imperative. Synthesis verbs are not edits, so normalize only
  // their leading verb for the common timing/polarity interpreter.
  const synthesis=new RegExp("^"+lead+synthesisVerb+"\\s*(.+)$","iu").exec(text);
  const english=new RegExp("^"+englishLead+englishSynthesis+"\\s+(.+)$","iu").exec(text);
  const canonical=synthesis?"新增"+synthesis[1]:english?"add "+english[1]:text;
  const directive=recipientIntent(canonical,peers);
  if(directive?.disposition==="defer"||directive?.disposition==="keep-unchanged")return directive;
  if(!text||sensitive(text)||publicText(text)!==text||discussionOnly(text,false)||!closedMixedFrame(text,existingTitle)||
     backReference.test(text)||hasNewScope(text)||peers.some(name=>mentionsTitle(text,name)))return clarify;
  return directive?.disposition==="execute-now"?directive:clarify;
}
export function standaloneBody(body:string,peers:string[]):boolean {
  return newWorkIntent(body,peers).disposition==="execute-now";
}

// The existing single brain turn supplies a typed verdict for each literal
// child. These data cannot authorize a new recipient or extend any span.
export const isMixedPlan=(plan:DraftChild[])=>plan.some(c=>c.newTitle!==undefined);
export function mixedCandidates(plan:DraftChild[],source:string) {
  return plan.map(c=>({recipient:c.target||"new",operation:c.newTitle?"start":"continue",source:source.slice(c.start,c.end),
    local:c.disposition==="execute-now"?"candidate":c.when,frame:c.frame}));
}
const sameFrame=(a?:CommandFrame,b?:CommandFrame)=>!!a&&!!b&&a.verb===b.verb&&a.object===b.object;
type ModelPart={recipient:string;operation:"start"|"continue";source:string;authorization:"now"|"condition"|"later"|"discussion"|"denied"|"unclear";verb?:string;object?:string};
function validModelPart(x:unknown):x is ModelPart {
  if(!x||typeof x!=="object"||Array.isArray(x))return false;
  const o=x as Record<string,unknown>,str=(k:string,max:number)=>typeof o[k]==="string"&&(o[k] as string).trim().length>0&&(o[k] as string).length<=max;
  return Object.keys(o).every(k=>["recipient","operation","source","authorization","verb","object"].includes(k))&&
    str("recipient",120)&&str("source",1400)&&(o.operation==="start"||o.operation==="continue")&&
    typeof o.authorization==="string"&&["now","condition","later","discussion","denied","unclear"].includes(o.authorization)&&
    (o.authorization!=="now"||str("verb",80)&&str("object",180))&&
    (o.verb===undefined||str("verb",80))&&(o.object===undefined||str("object",180));
}
export function confirmMixedPlan(plan:DraftChild[],source:string,packet?:unknown):DraftChild[] {
  if(!isMixedPlan(plan))return plan;
  const parts=Array.isArray(packet)&&packet.length===plan.length?packet:[];
  const expected=mixedCandidates(plan,source);
  return plan.map((c,i)=>{
    if(c.disposition!=="execute-now"||!c.frame)return c.disposition==="execute-now"?{...c,...clarify}:c;
    const own=parts.filter(p=>p&&typeof p==="object"&&p.recipient===expected[i].recipient);
    const part=own.length===1&&validModelPart(own[0])&&own[0].operation===expected[i].operation&&
      own[0].source===expected[i].source?own[0]:undefined;
    if(part&&part.authorization!=="now"){
      const intent=part.authorization==="condition"?conditionalHold:part.authorization==="later"?delayed:
        part.authorization==="denied"||part.authorization==="discussion"?unchanged:clarify;
      return {...c,...intent};
    }
    if(part&&sameFrame(c.frame,{verb:part.verb!,object:part.object!}))return {...c,authority:c.frame};
    // Legacy/malformed packets may acknowledge an *exact* already-owned
    // continuation; never create new work or a broader edit by inference.
    if(packet===undefined&&!c.newTitle&&c.frame.verb==="resume")return {...c,authority:c.frame};
    return {...c,...clarify};
  });
}
export function mixedChildAuthorized(child:DraftChild,source:string,existingTitle?:string):boolean {
  return child.disposition==="execute-now"&&sameFrame(child.authority,closedMixedFrame(source.slice(child.start,child.end),existingTitle));
}
type Fragment={body:string;at:number};
const fragment=(s:string,at:number):Fragment=>{
  const body=s.trim();return {body,at:at+(s.length-s.trimStart().length)};
};
function mixedRecipients(bot:Pick<Bot,"tasks">,source:string,names:string):RecipientAuthorization|undefined {
  const text=source.trimEnd().replace(/[。！!.]$/u,"");
  if(!hasNewScope(text.normalize("NFKC")))return;
  const titles=bot.tasks.map(t=>taskMatter(t).title).filter(Boolean);
  const group:RecipientAuthorization={kind:"group"};
  // Detect a plausible old-recipient clause independently of the new
  // opener grammar, including quoted/focused/deictic continuations.
  // A conditional or malformed clause still establishes a refusal scope.
  const oldCue=(s:string)=>continuationCue.test(s)||recipientIntent(s)?.disposition==="execute-now"||!!names&&(
    !!namedNaturalClause(s,names)||titles.some(t=>mentionsTitle(s,t))&&
    (actionable.test(s)||new RegExp("\\b"+englishVerb+"\\b","iu").test(s)));
  const splits=[...text.matchAll(mixedFence)].filter(m=>/^[，,；;。\n]/.test(m[0])||
    !/[，,；;。\n]\s*$/.test(text.slice(0,m.index))).map(m=>
    [fragment(text.slice(0,m.index),0),fragment(text.slice(m.index!+m[0].length),m.index!+m[0].length)] as const);
  const mixed=splits.filter(([a,b])=>(hasNewScope(b.body.normalize("NFKC"))&&
    (oldCue(a.body)||!!a.body&&!/^(?:请|帮我|麻烦|please|thanks)[\s。！!]*$/iu.test(a.body)))||
    (hasNewScope(a.body.normalize("NFKC"))&&oldCue(b.body)));
  // A new-work opener preceded by an old-recipient instruction cannot
  // escape just because an unsupported conjunction was used.
  const firstOpen=openingAnywhere.exec(text.normalize("NFKC"));
  if(!mixed.length){
    if(!firstOpen||firstOpen.index===0)return;
    const prefix=text.slice(0,firstOpen.index).trim();
    const named=names?namedNaturalClause(prefix,names):undefined;
    // A control/button named "新建任务" is an object, not a second
    // task. Require a complete prior directive before an unfenced opener.
    const closed=titles.some(t=>resumesNamed(prefix,t))||
      (named?named.intent?.disposition==="execute-now":recipientIntent(prefix)?.disposition==="execute-now")||
      (continuationCue.test(prefix)&&noCommit.test(prefix));
    if(!closed)return;
  }
  if(noCommit.test(text)||groupRestriction(text)||sensitive(source)||publicText(source)!==source.trim()||
     source.length>1400||source.normalize("NFKC").length!==source.length)return group;
  const plans=new Map<string,DraftChild[]>();
  for(const split of mixed){
    const [prior,item]=hasNewScope(split[1].body)?split:[split[1],split[0]];
    if(!names||!prior.body||!item.body||hardFence.test(prior.body)||hardFence.test(item.body)||
      hasNewScope(prior.body)||hasNewScope(item.body.replace(openingAnywhere,""))||
      /(?:另外|同时|并且|然后|以及|\b(?:and|then|also))\s*$/iu.test(prior.body))continue;
    const resume=titles.find(t=>resumesNamed(prior.body,t));
    const present=resume?{name:resume,body:prior.body,start:0,reference:false}:namedNaturalClause(prior.body,names);
    if(!present||present.reference||noCommit.test(present.body))continue;

    const candidates=bot.tasks.filter(t=>titleKey(taskMatter(t).title)===titleKey(present.name));
    // Resolve the literal prior clause alone. The new title's quotes may
    // legitimately override the *whole* message's named routing result;
    // they cannot override the recipient of a separately bound clause.
    const matches=buildRouting({tasks:bot.tasks,lines:[]},prior.body).matches.filter(m=>m.kind==="task"&&candidates.some(t=>t.id===m.id));
    if(matches.length!==1||new Set(candidates.map(t=>taskMatter(t).id)).size!==1)continue;
    // Recognize the new marker in its own complete clause. A modifier
    // preceding it can withhold permission, never grant it.
    const open=opener.exec(item.body)??openingAnywhere.exec(item.body);
    if(!open)continue;
    const payload=item.body.slice(open.index+open[0].length);
    const rest=payload.trim().replace(/^[:：]\s*/u,"");
    const fresh=/^\s*(?:「([^「」]+)」|“([^“”]+)”|"([^"]+)")\s*[:：]\s*(\S(?:.*?\S)?)\s*$/u.exec(payload);
    const body=fresh?fresh[4]:rest,proposed=fresh?(fresh[1]??fresh[2]??fresh[3]).trim():body;
    const titleSafe=!!proposed&&proposed.length<=80&&!/[\n，,；;:：?!？。]/u.test(proposed)&&
      !titles.some(t=>titleKey(t)===titleKey(proposed))&&!backReference.test(proposed);
    if(recipientScope(prior.body,names,recipientClauses(prior.body,names)))continue;
    const oldPeers=titles.filter(t=>titleKey(t)!==titleKey(present.name));
    if(fresh&&titleSafe)oldPeers.push(proposed);
    let existingIntent=newWorkIntent(present.body,oldPeers,present.name);
    if(existingIntent.disposition==="execute-now"&&!owned(candidates.find(t=>t.id===matches[0].id)!))existingIntent=clarify;
    let intent=newWorkIntent(body,titles);
    if(open.index>0){
      const prefix=item.body.slice(0,open.index);
      const timing=newWorkIntent(prefix,titles);
      intent=timing.disposition==="execute-now"?clarify:timing;
    }
    if(intent.disposition==="execute-now"&&!titleSafe)intent=clarify;
    // A hold has no native UUID or navigation target. Retain its precise
    // wording for acknowledgement, not an executable synthesized task.
    const newTitle=titleSafe&&intent.disposition==="execute-now"?proposed:"另一项新工作";
    const i=prior.at+present.start,j=intent.disposition==="execute-now"?item.at+item.body.lastIndexOf(body):item.at;
    const plan:DraftChild[]=[{target:matches[0].id,start:i,end:i+present.body.length,...existingIntent,
      ...(existingIntent.disposition==="execute-now"?{frame:closedMixedFrame(present.body,present.name)}:{})},
      {target:"",newTitle,start:j,end:intent.disposition==="execute-now"?j+body.length:item.at+item.body.length,...intent,
        ...(intent.disposition==="execute-now"?{frame:closedMixedFrame(body)}:{})}];
    const ordered=plan.sort((a,b)=>a.start-b.start);
    plans.set(JSON.stringify(ordered),ordered);
  }
  // More than one decomposition is not authority to choose a favorable
  // interpretation. No worker receives an ambiguous unsplit request.
  return plans.size===1?{kind:"group",plan:[...plans.values()][0]}:group;
}

function buildCompound(bot:Pick<Bot,"tasks">,text:string,route:RoutingContext):DraftChild[]|undefined {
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
    !recognized.has(m.matter)&&m.title.length>=2&&mentionsTitle(text,m.title)):[])];
  if(matches.length!==2)return;
  const [a,b] = matches;
  if(a.id===b.id || titleKey(a.title)===titleKey(b.title))return;
  const target = (s:string) => [a,b].find(x=>titleKey(x.title)===titleKey(s));
  const names = [a,b].map(m=>literalTitle(m.title)).sort((a,b)=>b.length-a.length).join("|");
  const span = (name:string,body:string,start:number):DraftChild|null => {
    const t=target(name);
    const intent=t && recipientIntent(body,[...new Set([...matches,...otherNames].filter(m=>titleKey(m.title)!==titleKey(t.title)).map(m=>m.title))]);
    if(!t || !intent || sensitive(body) || start<0 ||
        !bot.tasks.some(task=>task.id===t.id&&(intent.disposition!=="execute-now"||
          routed.some(m=>m.id===t.id)&&owned(task))))return null;
    return {target:t.id,start,end:start+body.length,...intent};
  };
  const common=commonEdit(text,names,names,true);
  if(common?.body && titleKey(common.left)!==titleKey(common.right)){
    const start=text.lastIndexOf(common.body),left=span(common.left,common.body,start),right=span(common.right,common.body,start);
    if(left&&right)return [left,right];
  }
  // Each fenced clause must account for all the text. Never publish one half
  // of a request merely because a second clause wasn't understood.
  const separate = new RegExp("^\\s*"+lead+"("+names+")[：:]\\s*([^；;。\\n]+?)[；;]\\s*("+names+")[：:]\\s*([^；;。\\n]+?)[。！!]?\\s*$","iu").exec(text);
  if(separate && titleKey(separate[1])!==titleKey(separate[3])){
    const left=span(separate[1],separate[2],text.indexOf(separate[2],text.indexOf(separate[1])+separate[1].length));
    const right=span(separate[3],separate[4],text.lastIndexOf(separate[4]));
    if(left&&right)return [left,right];
  }
  const pairs=naturalPairs(text,names);
  const pair=pairs.length===1?pairs[0]:undefined;
  if(pair){
    const left=span(pair[0].name,pair[0].body,pair[0].start),right=span(pair[1].name,pair[1].body,pair[1].start);
    if(left&&right)return [left,right];
  }
}

// The same host-derived scope is consumed by all dispatch branches. A title
// can be recognized without being authorized: unbound owners still block
// a plural instruction from collapsing onto a surviving worker.
export function analyzeRecipients(bot:Pick<Bot,"tasks">,raw:string,route:RoutingContext,selected?:string):RecipientAuthorization {
  const text=raw.normalize("NFKC");
  const known=[...new Set(bot.tasks.map(t=>t.matter?.title || t.title).filter(t=>t && mentionsTitle(text,t)))];
  const names=known.sort((a,b)=>b.length-a.length).map(literalTitle).join("|");
  const mixed=mixedRecipients(bot,raw,names);
  if(mixed)return mixed;
  if(!known.length)return {kind:"ordinary"};
  const executor=executorPrefix(text),offset=executor?.raw.length??0,rest=text.slice(offset);
  // Comparison/advice with an explicit no-edit qualifier is a question,
  // not even a request to suspend an existing worker.
  const discussion=rest.trim().replace(/^(?:(?:请|帮我|先|please)\s*)+/i,"");
  if(/^(?:对比|比较|compare\b|解释|explain\b)/i.test(discussion)&&discussionOnly(discussion,false)&&
    /(?:不(?:用|要|必)?(?:修改|改动|更改|改)|不做改动|no changes|without (?:making )?changes|do not (?:modify|change|edit))/i.test(discussion))
    return {kind:"answer"};
  const parsed=recipientClauses(rest,names),group=recipientScope(rest,names,parsed);
  // Don't plan spans against a different normalization length or redact
  // the executor/source. Unknown structure may refuse, but never authorize.
  const plan=text.length===raw.length&&publicText(raw)===raw.trim()&&!sensitive(raw)&&(!executor||executor.genericLyra)?
    buildCompound(bot,rest,route)?.map(c=>({...c,start:c.start+offset,end:c.end+offset})):undefined;
  const exact=plan&&plan.every(c=>raw.slice(c.start,c.end).normalize("NFKC")===text.slice(c.start,c.end))
    && (!executor||plan.every(c=>c.disposition!=="execute-now"||bot.tasks.some(t=>t.id===c.target&&t.target.agentKind==="lyra"&&!t.terminal)));
  if(group||exact)return {kind:"group",...(exact?{plan}:{}),...(executor?{executor}:{})};
  if(recipientIntent(rest.trim().replace(/[。！!.]+$/,""))?.disposition==="keep-unchanged")return {kind:"held"};
  // Reuse the exact same addressed clauses that establish plural scope:
  // a unique positive recipient does not disappear because a courtesy,
  // constraint or an unclear tail follows it. Such a tail may withhold
  // permission, but never restore old focus or a provider-proposed ID.
  const named=parsed.named.flatMap(c=>c?.intent?.disposition==="execute-now"&&!c.reference?[c]:[]);
  const positives=new Map(named.map(c=>[titleKey(c.name),c.name]));
  if(positives.size===1){
    const exclusive=exclusiveRecipient(rest)&&!executor;
    const [key,title]=[...positives][0]!;
    const whole=namedNaturalClause(rest.trim().replace(/[。！!.]+$/,""),names);
    const scopedBody=whole&&titleKey(whole.name)===key?whole.body:
      parsed.clauses.map((part,i)=>parsed.named[i]&&titleKey(parsed.named[i]!.name)===key?parsed.named[i]!.body:part).join(",");
    const intent=recipientIntent(scopedBody);
    const current=[...new Map(bot.tasks.map(t=>[taskMatter(t).id,t])).values()].filter(t=>titleKey(taskMatter(t).title)===key);
    const matching=route.matches.filter(m=>m.kind==="task"&&titleKey(m.title)===key);
    const candidates=current.filter(t=>matching.some(m=>m.id===t.id));
    const selectedMatches=exclusive&&selected?candidates.filter(t=>t.id===selected||taskMatter(t).id===selected):[];
    const target=current.length===1&&candidates.length===1?candidates[0]:selectedMatches.length===1?selectedMatches[0]:undefined;
    // Exclusive amendments keep their existing timing/constraint/wait-for
    // validation; this common gate binds the literal recipient first, not
    // a new permission to skip those checks or switch to another worker.
    const available=(exclusive||intent?.disposition==="execute-now")&&text.length===raw.length&&publicText(raw)===raw.trim()&&!sensitive(raw)&&
      !/[?？]|例子|示例|假设|举例|是否|能否|可否|引述|原话|\b(?:for example|hypothetically)\b/i.test(rest)&&
      target?.linked&&!!target.project&&!target.projectReview&&!target.adopted&&!target.approval&&!target.supersededBy&&!target.attention&&
      (target.phase==="running"||target.phase==="done");
    return {kind:"single",title,...(exclusive?{exclusive:true as const}:{}),...(available?{target:target!.id}:{})};
  }
  return {kind:"ordinary"};
}
export function planCompound(bot:Pick<Bot,"tasks">,text:string,route:RoutingContext):DraftChild[]|undefined {
  const scope=analyzeRecipients(bot,text,route);return scope.kind==="group"?scope.plan:undefined;
}
export function createJournal(bot:Pick<Bot,"tasks">,request:string,plan:DraftChild[],uuid:()=>string,start?:{source:string;binding:(p:DraftChild)=>string|undefined}):Compound {
  if(plan.length<2 || new Set(plan.map(c=>c.target)).size!==plan.length)throw Error("目标不明确");
  const children:CompoundChild[]=plan.map(p=>{
    const existing=bot.tasks.find(t=>t.id===p.target);
    if(isMixedPlan(plan)&&p.disposition==="execute-now"&&(!start||!mixedChildAuthorized(p,start.source,existing&&taskMatter(existing).title)))throw Error("子项授权或配置不完整");
    if(p.newTitle){
      if(p.target)throw Error("新事项目标已变化");
      if(p.disposition!=="execute-now")return {...p,state:"held"};
      if(bot.tasks.some(t=>titleKey(taskMatter(t).title)===titleKey(p.newTitle!)))throw Error("新事项目标已变化");
      const binding=start?.binding(p);
      if(!binding)throw Error("新事项的工作配置不明确");
      const child=uuid();
      if(bot.tasks.some(t=>t.id===child))throw Error("派发编号重复");
      return {...p,target:child,request:child,parent:"",binding,state:"ready"};
    }
    const task=bot.tasks.find(t=>t.id===p.target);
    if(!task)throw Error("目标工作已变化");
    if(p.disposition!=="execute-now")return {...p,state:"held"};
    if(!owned(task))throw Error("目标工作已变化");
    return {...p,request:uuid(),parent:task.request,binding:opaque(task),state:"ready"};
  });
  const requests=children.flatMap(c=>c.state==="held"?[]:[c.request]);
  if(new Set([request,...requests]).size!==requests.length+1)throw Error("派发编号重复");
  return {request,children,...(start&&children.some(c=>c.newTitle)?{rootWitness:sourceDigest(start.source)}:{})};
}
export function boundChild(tasks:Task[],child:CompoundChild):Task|undefined {
  if(child.state==="held"||child.newTitle)return;
  return tasks.find(t=>t.id===child.target && t.request===child.parent && owned(t) && opaque(t)===child.binding);
}
export function reserveChild(j:Compound,id:string):boolean {
  const c=j.children.find(c=>c.request===id);if(c?.state!=="ready")return false;c.state="sending";return true;
}
export function settleChild(j:Compound,id:string,state:Exclude<Stage,"ready"|"sending">):boolean {
  const c=j.children.find(c=>c.request===id);if(c?.state!=="sending")return false;c.state=state;return true;
}
export function recoverChildren(j:Compound) { for(const c of j.children)if(c.state==="sending")c.state="unknown"; }
