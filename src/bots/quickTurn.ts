// A fast path is a *whole*, explicit, unambiguous request, not a keyword in
// quoted instructions or in "don't look at D:". Everything else uses the brain.
export type DriveLookup = {drive:string;only:"all"|"dirs"|"files"};
export type Probe = {kind:"answer"|"blocked";text:string} | {kind:"delegate"};
export function driveLookup(input: string): DriveLookup | undefined {
  if(input.length > 120) return;
  const s = input.trim().normalize("NFKC");
  const cn = /^(?:请|麻烦|能否|能不能|可以|能|帮我|给我|你|直接|目标机上|目标机的|本机的|在目标机上|看一下|查一下|帮忙)*(?:看看|查看|看下|看|查下|查|列出|列一下|列举|显示)?\s*([a-z])\s*(?:盘|:[\\/]?)\s*(?:的|里面?|中|下|都|有|哪些|什么|一下|根|一[级层]|顶[层级]|第一层|最外层){0,8}\s*(文件和(?:目录|文件夹)|(?:目录|文件夹)和文件|内容|目录|文件夹|文件|条目)(?:列表|清单)?[呢吧吗？?！!。\s]*$/i.exec(s);
  const en = /^(?:please\s+)?(?:list|show)\s+(?:me\s+)?(?:the\s+)?(?:top[- ]level\s+|root\s+)?(files and folders|files|directories|folders|contents|entries)\s+(?:in|of|on|under)\s+(?:drive\s+)?([a-z]):[\\/]?[.?!\s]*$/i.exec(s);
  const bare = /^(?:请|帮我|麻烦)?(?:看看|查看|查一下|列出|列一下|list|dir|ls)\s*([a-z]):[\\/]?[？?！!。\s]*$/i.exec(s);
  if (bare) return {drive:bare[1].toUpperCase(),only:"all"};
  if (!cn && !en) return;
  const what = (cn?.[2] ?? en![1]).toLowerCase();
  return {drive:(cn?.[1] ?? en![2]).toUpperCase(),
    // “D 盘目录” is a directory listing (files + folders); explicit 文件夹 is directories only.
    only: /^(?:文件夹|folders|directories)$/.test(what) ? "dirs" : /^(?:文件|files)$/.test(what) ? "files" : "all"};
}
export function forbidsDelegation(s:string) {
  return /(?:不要|不用|别|不许|不可|禁止|不要再|不允许)(?:另|新|再|另外|给我|自动|创建|创建新的|新建|打开)?(?:开.*?(?:会话|任务)|委派|派(?:发|单)?|交给.*?(?:会话|任务))|(?:不要|别|不许|禁止)(?:再|另|给我|自动)?(?:创建|新建|打开|开)(?:一个|新的?|工作|普通|Nova|\\s)*(?:会话|任务)|(?:只在(?:这|本)(?:里|个?会话)|只(?:需|要)?你自己|不要开新)|(?:don't|do not|never)\s+(?:delegate|start (?:a )?(?:new )?(?:session|task))/i.test(s);
}
export function clearLongWork(s:string) {
  if (s.trim().length < 5 || /(?:这个|那个|刚刚|刚才|照前面|按之前|按方案|同上|继续|续聊|接着)/.test(s) || forbidsDelegation(s) || /(?:不|别|不要|无需|不用|先不|解释|讨论|举例|示例|假如|假设|例如|为什么|怎么|如何|是不是|是什么|是啥|是什么意思|什么意思|含义|定义|区别|能否|是否|[？?])|\b(?:not|don't|explain|how|why|if|example)\b/i.test(s)) return false;
  return /^(?:(?:请|你|帮我|给我|麻烦|直接|先|把|在|替我)\s*)*(?:修复|重构|实现|部署|发布|跑完?全部测试|运行(?:完整|全量)?测试套件|递归(?:扫描|统计|搜索|查找)|扫描整[个盘]|构建并测试)\S*/.test(s)
      || /^(?:please\s+)?(?:refactor|implement|deploy|recursively (?:scan|search)|run (?:the )?(?:full test suite|entire build))\b/i.test(s);
}

/** Render untrusted filenames literally, never as Markdown links/actions. */
export function formatDriveListing(drive: string, listing: string) {
  const longest = Math.max(0,...Array.from(listing.matchAll(/`+/g), m => m[0].length));
  const fence = "`".repeat(Math.max(3, longest+1));
  return drive+":\\ 的一级内容：\n"+fence+"text\n"+listing+"\n"+fence;
}
