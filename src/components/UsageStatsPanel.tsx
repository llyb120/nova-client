import { createMemo, createSignal, For, onSettled, Show } from "solid-js";
import { api } from "../ipc";
import { showToast } from "../store";
import type { UsageBucket, UsageGroup, UsageStats } from "../types";
import { fmtTokens } from "./TurnGroup";
import "./UsageStatsPanel.css";

/** 输入缓存命中率。台账 input 为未缓存输入，缓存读写均是输入；不含输出或总 token。 */
function inputTokens(b: Pick<UsageBucket, "input" | "cacheRead" | "cacheWrite">): number {
  return b.input + b.cacheRead + b.cacheWrite;
}
function hitRate(b: Pick<UsageBucket, "input" | "cacheRead" | "cacheWrite">): number {
  const prompt = inputTokens(b);
  return prompt > 0 ? b.cacheRead / prompt : 0;
}

/** 系统提示、工具定义与项目记忆组成的固定前缀的估算命中率。 */
function memoryRate(b: UsageBucket): number {
  return b.memoryPrefixTokens > 0 ? b.memoryPrefixCacheRead / b.memoryPrefixTokens : 0;
}

const pct = (rate: number) => (rate > 0 ? `${(rate * 100).toFixed(1)}%` : "—");
/** 悬浮说明用精确值，卡片本体用紧凑的 k/M。 */
const exact = (n: number) => n.toLocaleString("zh-CN");
const cost = (b: UsageBucket) => `${b.unpricedTokens || b.unknownRequests ? "≥" : ""}$${b.costUsd === 0 ? "0.00" : b.costUsd < 0.0001 ? b.costUsd.toFixed(8) : b.costUsd.toFixed(4)}`;
const costTitle = (b: UsageBucket) => `已匹配价格的估算费用；未定价 ${exact(b.unpricedTokens)} tokens，未完整返回用量 ${exact(b.unknownRequests)} 次请求。`;

/** 时间窗：`days` 是含今天在内的天数，null = 全部。 */
const RANGES = [
  { id: "today", label: "今天", days: 1 },
  { id: "7d", label: "7 天", days: 7 },
  { id: "14d", label: "14 天", days: 14 },
  { id: "30d", label: "30 天", days: 30 },
  { id: "90d", label: "近三个月", days: 90 },
  { id: "180d", label: "近半年", days: 180 },
  { id: "all", label: "全部", days: null },
] as const;

type Range = (typeof RANGES)[number];

/** 天数多的窗口按自然月汇总：几百根日柱既看不清也翻不完。 */
function byMonth(days: UsageGroup[]): UsageGroup[] {
  const months = new Map<string, UsageGroup>();
  for (const day of days) {
    const name = day.name.slice(0, 7);
    const prev = months.get(name);
    months.set(
      name,
      prev
        ? {
            name,
            turns: prev.turns + day.turns,
            input: prev.input + day.input,
            output: prev.output + day.output,
            cacheRead: prev.cacheRead + day.cacheRead,
            cacheWrite: prev.cacheWrite + day.cacheWrite,
            total: prev.total + day.total,
            memory: prev.memory + day.memory,
            memoryCacheRead: prev.memoryCacheRead + day.memoryCacheRead,
            memoryPrefixTokens: prev.memoryPrefixTokens + day.memoryPrefixTokens,
            memoryPrefixCacheRead: prev.memoryPrefixCacheRead + day.memoryPrefixCacheRead,
            costUsd: prev.costUsd + day.costUsd,
            unpricedTokens: prev.unpricedTokens + day.unpricedTokens,
            unknownRequests: prev.unknownRequests + day.unknownRequests,
          }
        : { ...day, name },
    );
  }
  return [...months.values()];
}

/** 设置 · 用量统计：全部会话的 token 用量，重点看缓存命中。 */
export default function UsageStatsPanel() {
  // 切换范围就发一次请求，后端并发处理：慢的那次可能后到，不能盖掉后选的范围。
  const [loaded, setLoaded] = createSignal<{ range: Range; data: UsageStats } | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  const [requested, setRequested] = createSignal<Range>(RANGES[0]);
  let request = 0;
  const load = async (target = requested()) => {
    const ticket = ++request;
    setRequested(target);
    setBusy(true);
    setFailed(false);
    try {
      const data = await api.usageStats(target.days);
      if (ticket === request) setLoaded({ range: target, data });
    } catch (error) {
      if (ticket === request) {
        setFailed(true);
        showToast(`读取「${target.label}」用量失败：${String(error)}`);
      }
    } finally {
      if (ticket === request) setBusy(false);
    }
  };
  onSettled(() => void load());
  // 新数据就绪前保留已显示的范围与统计，不清空布局，也不把旧数据算到新范围。
  const shownRange = () => loaded()?.range ?? requested();
  const stats = () => loaded()?.data;

  // 按天或按月；柱宽按区间内最大值归一，避免长期历史把小值压成一条线。
  const periods = createMemo(() => {
    const list = stats()?.days ?? [];
    return list.length > 31 ? { monthly: true, rows: byMonth(list) } : { monthly: false, rows: list };
  });
  const peakDay = createMemo(() => Math.max(1, ...periods().rows.map((d) => d.total)));
  const models = createMemo(() => stats()?.models ?? []);
  const peakModel = createMemo(() => Math.max(1, ...models().map((m) => m.total)));

  return (
    <div class="usage-stats">
      <p class="field-hint usage-stats-hint">
        统计本机轮次用量（含分身与子会话；会话删除后已用量仍计入）。「项目记忆前缀」包含系统提示、工具定义和项目记忆，是输入的子集，不重复计入总量。命中按连续前缀估算，服务商口径可能不同；未返回缓存明细按零计算。旧版只统计记忆消息的数据已保留，但不能换算，不计入本卡。费用按模型 ID 对照 models.dev 估算，不区分渠道或订阅，价格约每天更新。新版首次拿到价表后按基础费率重估旧台账；新请求逐笔按入账时的价格估算。缺少价格或用量不算免费，实际账单可能不同。
      </p>

      <div class="usage-toolbar">
        <div class="theme-seg" role="tablist" aria-label="用量时间范围">
          <For each={RANGES}>
            {(r) => (
              <button
                type="button"
                role="tab"
                aria-selected={shownRange() === r ? "true" : "false"}
                aria-busy={busy() && requested() === r ? "true" : undefined}
                class={{ "theme-seg-btn": true, active: shownRange() === r }}
                onClick={() => void load(r)}
              >
                {r.label}
              </button>
            )}
          </For>
        </div>
        <button type="button" class="link-btn usage-refresh" disabled={busy()}
          title={`${failed() ? "重试" : "刷新"}「${requested().label}」用量统计`} onClick={() => void load()}>
          {busy() ? "统计中…" : failed() ? "重试" : "刷新"}
        </button>
      </div>

      <Show
        when={stats()}
        fallback={<div class="sel-empty">{busy() ? "统计中…" : failed() ? "读取用量失败，点击重试" : "暂无用量记录"}</div>}
      >
        {(s) => (
          <>
            <div class="usage-cards">
              <div class="usage-card usage-card-cost accent">
                <span class="usage-card-label">估算费用（美元）</span>
                <strong class="usage-card-value" title={costTitle(s().total)}>{s().legacyPricingPending ? "历史待定价" : cost(s().total)}</strong>
                <span class="usage-card-sub">{s().total.unpricedTokens || s().total.unknownRequests ? "含未计价或未返回用量" : "已匹配价格"}</span>
              </div>
              <div class="usage-card accent">
                <span class="usage-card-label">总 token</span>
                <strong class="usage-card-value" title={exact(s().total.total)}>
                  {fmtTokens(s().total.total)}
                </strong>
                <span class="usage-card-sub">{exact(s().total.turns)} 轮</span>
              </div>
              <div class="usage-card accent">
                <span class="usage-card-label">输入缓存命中率</span>
                <strong
                  class="usage-card-value"
                  title={`缓存读取 ${exact(s().total.cacheRead)}；命中率 = 缓存读取 / 全部输入（新增输入 + 缓存读取 + 缓存写入，不含输出）`}
                >
                  {pct(hitRate(s().total))}
                </strong>
                <span class="usage-card-sub">读取 {fmtTokens(s().total.cacheRead)}</span>
              </div>
              <div class="usage-card">
                <span class="usage-card-label">项目记忆前缀</span>
                <strong
                  class="usage-card-value"
                  title={`系统提示、工具定义和项目记忆组成的固定前缀共 ${exact(s().total.memoryPrefixTokens)} tokens；估算命中 ${exact(s().total.memoryPrefixCacheRead)}。旧版记忆消息统计未混入。`}
                >
                  {s().total.memoryPrefixTokens > 0 ? fmtTokens(s().total.memoryPrefixTokens) : "—"}
                </strong>
                <span class="usage-card-sub">
                  {s().total.memoryPrefixTokens > 0 ? `估算命中 ${(memoryRate(s().total) * 100).toFixed(1)}% · ${fmtTokens(s().total.memoryPrefixCacheRead)}` : "暂无新口径记录"}
                </span>
              </div>
              <div class="usage-card">
                <span class="usage-card-label">新增输入</span>
                <strong class="usage-card-value" title={exact(s().total.input)}>
                  {fmtTokens(s().total.input)}
                </strong>
                <span class="usage-card-sub">未命中缓存</span>
              </div>
              <div class="usage-card">
                <span class="usage-card-label">缓存写入</span>
                <strong class="usage-card-value" title={exact(s().total.cacheWrite)}>
                  {fmtTokens(s().total.cacheWrite)}
                </strong>
              </div>
              <div class="usage-card">
                <span class="usage-card-label">输出</span>
                <strong class="usage-card-value" title={exact(s().total.output)}>
                  {fmtTokens(s().total.output)}
                </strong>
              </div>
            </div>

            <div class="usage-section">
              <h4>{periods().monthly ? "按月" : "按天"}</h4>
              <Show when={periods().rows.length} fallback={<div class="sel-empty">该时间段没有用量</div>}>
                <For each={periods().rows}>
                  {(d) => (
                    <div class="usage-bar-row">
                      <span class="usage-bar-day">{periods().monthly ? d.name : d.name.slice(5)}</span>
                      <span class="usage-bar-track">
                        <span class="usage-bar-fill" style={{ width: `${(d.total / peakDay()) * 100}%` }} />
                      </span>
                      <span class="usage-bar-total">{fmtTokens(d.total)}</span>
                      <span class="usage-bar-cost" title={costTitle(d)}>{s().legacyPricingPending ? "待定价" : cost(d)}</span>
                      <span
                        class="usage-bar-hit"
                        title={`命中 ${exact(d.cacheRead)} / 全部输入 ${exact(inputTokens(d))}（不含输出）`}
                      >
                        {pct(hitRate(d))}
                      </span>
                    </div>
                  )}
                </For>
              </Show>
            </div>

            <div class="usage-section">
              <h4>按模型</h4>
              <Show when={models().length} fallback={<div class="sel-empty">该时间段没有用量</div>}>
                <For each={models()}>
                  {(m) => (
                    <div class="usage-bar-row model">
                      <span class="usage-bar-day" title={m.name}>
                        {m.name}
                      </span>
                      <span class="usage-bar-track">
                        <span class="usage-bar-fill" style={{ width: `${(m.total / peakModel()) * 100}%` }} />
                      </span>
                      <span class="usage-bar-total">{fmtTokens(m.total)}</span>
                      <span class="usage-bar-cost" title={costTitle(m)}>{s().legacyPricingPending ? "待定价" : cost(m)}</span>
                      <span
                        class="usage-bar-hit"
                        title={`命中 ${exact(m.cacheRead)} / 全部输入 ${exact(inputTokens(m))}（不含输出）`}
                      >
                        {pct(hitRate(m))}
                      </span>
                    </div>
                  )}
                </For>
              </Show>
            </div>
          </>
        )}
      </Show>
    </div>
  );
}
