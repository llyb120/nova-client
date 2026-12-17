import { invoke } from "@tauri-apps/api/core";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { state } from "../store";
import "./WorkspaceFlow.css";

type Leaf = { name: string; status: string; start: number; elapsed: number };
type Round = {
  number: number; kind: string; start: number; end: number; modelMs: number;
  input: number; cached: number; parallel: number; calls: Leaf[];
};
type Snapshot = {
  revision: number; phase: string; started: number; finished: number;
  measured: number; modelMs: number; reasoning: number; isolated: number;
  cachedInput: number; totalInput: number; cacheIncomplete: boolean;
  models: number; batches: number; multi: number; scripts: number; automatic: number;
  continuations: number; incomplete: number; sections: number; checkpoints: number;
  failed: number; skipped: number; folded: number; bytes: number; definitions: number;
  trace: string; learn: string; reuse: string; decisions: number; reused: number; chained: number; chains: number; rows: Round[];
};
const phase: Record<string,string> = {
  start:"准备调度", model:"等待模型返回", tools:"执行工具", retry:"模型请求重试", waiting:"等待后台任务",
  planning:"等待规划器", verifying:"等待验证器", approval:"等待授权", decision:"等待判断", cancelled:"已取消", ended:"本次请求结束", error:"请求出错", interrupted:"已中断",
};
const trace: Record<string,string> = {
  none:"尚未识别出可自动接手的后续读取", observing:"正在核对同类读取", binding:"等待当前清单或检索结果",
  follow:"脚本已补读定位片段或文件尾页", executed:"已接手剩余项", replay:"已自动复用", partial:"部分结果需要核对", cooldown:"规则已降级",
  broad:"匹配文件过多，保留检索结果供模型选择", scope:"路径或大小超出范围", unmatched:"调用或范围与清单不匹配", verification:"回放校验未通过", steered:"收到新指令，已停止续跑",
};
const learn: Record<string,string> = {
  follow:"已学会从检索结果接续读取", cooldown:"已暂停检索接续复用", none:"暂无新记录", steps:"已保存工具步骤", program:"已保存脚本", trace:"已保存读取规则",
  unrecovered:"最后一次工具失败后未收到成功回执，未保存", evidence:"已保存预读位置", unsaved:"未保存", steered:"指令有变，停止学习",
};
const reuse: Record<string,string> = {
  none:"未复用", hint:"已提示历史步骤", prefetch:"已尝试预读", script:"已启动脚本复用", trace:"已复用读取规则",
};
const result: Record<string,string> = {
  ok:"完成", failed:"失败", skipped:"前序失败，已跳过", blocked:"前序未结束，已跳过",
  interrupted:"中断，已跳过", background:"已转后台", running:"执行中", decision:"待判断", stopped:"中断",
};
const duration = (ms: number) => ms < 1000 ? Math.max(0,ms) + " ms" : (ms / 1000).toFixed(1) + " 秒";
const issue = (row: Round) => row.calls.some(c => ["failed","skipped","blocked","interrupted"].includes(c.status));
const title = (r: Round) => r.kind === "auto" ? "自动接手" : r.kind === "learn" ? "Learn" : "第 " + r.number + " 轮";

export default function WorkspaceFlow(props: { threadId: string }) {
  const [snapshot, setSnapshot] = createSignal<Snapshot | null>(null);
  const [error, setError] = createSignal(false);
  const [now, setNow] = createSignal(Date.now());
  const [filter, setFilter] = createSignal(0);
  const [refresh, trigger] = createSignal(0);
  const [expanded, setExpanded] = createSignal<number | null>(null);

  // Only the mounted, visible tab requests updates. At most one read is in
  // flight in this effect; keyed dock teardown discards late responses.
  createEffect(
    () => [props.threadId, !!state.running[props.threadId], refresh()] as const,
    ([threadId, running]) => {
      let disposed = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      let revision = 0;
      const poll = async () => {
        if (disposed) return;
        if (!document.hidden) {
          try {
            const next = await invoke<Snapshot | { unchanged: true } | null>("inspect_flow", { threadId, revision });
            if (disposed) return;
            if (!next || !("unchanged" in next)) {
              revision = next?.revision ?? 0;
              setSnapshot(next);
            }
            setNow(Date.now());
            setError(false);
          } catch {
            if (!disposed) setError(true);
          }
        }
        if (!disposed && (running || document.hidden || (snapshot() && !snapshot()!.finished))) {
          timer = setTimeout(poll, document.hidden ? 2000 : 750);
        }
      };
      void poll();
      return () => { disposed = true; clearTimeout(timer); };
    },
  );
  const rows = createMemo(() => (snapshot()?.rows ?? []).filter(r =>
    filter() === 1 ? r.parallel > 1 : filter() === 2 ? issue(r) : true));
  const lastUsage = createMemo(() => snapshot()?.rows.find(r => r.input > 0));
  return (
    <section class="workspace-flow" aria-label="Flow 调度">
      <div class="wf-head">
        <strong>Flow 调度</strong>
        <button type="button" onClick={() => trigger(n => n+1)}>刷新</button>
      </div>
      <Show when={error()}><p class="workspace-error" role="alert">未能更新，点击刷新重试。</p></Show>
      <Show when={snapshot()} fallback={<p class="workspace-empty">暂无调度记录。发起下一次 Lyra 请求后，可在这里查看实时进度。</p>}>
        {s => <>
          <div class="wf-summary">
            <div class="wf-flex" role="status">
              <strong class={["wf-status", { live: !s().finished }]}>{phase[s().phase]}</strong>
              <span>{duration((s().finished || now()) - s().started)}</span>
            </div>
            <div class="wf-stats">
              <span>模型请求<b>{s().models}</b></span>
              <span>多项批次<b>{s().multi} / {s().batches}</b></span>
              <span title="根据工具结果追加读取的批次，不含已提交的串行命令">自动接续<b>{s().continuations}</b></span>
            </div>
            <div class="wf-flex"><span>自动读取 {s().automatic} 项</span><span>失败 {s().failed} · 跳过 {s().skipped}</span></div>
            <Show when={s().measured > 0}>
              <div class="wf-flex"><span>模型用时 {duration(s().modelMs)}</span><span>已统计 {s().measured} 轮</span></div>
              <Show when={s().totalInput > 0}>
                <div class="wf-flex">
                  <span>累计输入 {s().totalInput.toLocaleString()}</span>
                  <span>缓存命中 {s().cacheIncomplete ? "统计不全" : (100 * s().cachedInput / s().totalInput).toFixed(1) + "%"}</span>
                </div>
              </Show>
              <Show when={s().reasoning > 0}><div>累计推理 {s().reasoning.toLocaleString()} tokens</div></Show>
            </Show>
            <div class="wf-note">
              <Show when={s().isolated > 0}><div>前序失败后仍执行了 {s().isolated} 项独立查询</div></Show>
              <Show when={s().continuations > 0} fallback={
                <div>{s().chains > 0 ? "已按顺序执行同批命令，未自动追加读取" : trace[s().trace]}</div>
              }>
                <div>自动接续 {s().continuations} 批，完整返回 {s().continuations - s().incomplete} 批</div>
              </Show>
              <Show when={s().trace !== "none" && (s().chains > 0 || s().continuations > 0)}>
                <div>最近记录 · {trace[s().trace]}</div>
              </Show>
              <Show when={s().sections > 0}><div>已分段核对 {s().sections} 条子命令</div></Show>
              <Show when={s().checkpoints > 0}><div>已提醒模型核对证据缺口 {s().checkpoints} 次</div></Show>
              <div>Learn · {reuse[s().reuse]} · {learn[s().learn]}</div>
              <div>Decide · {s().decisions ? s().decisions + " 组判断，复用 " + s().reused + " 组" : s().scripts ? "脚本未请求判断" : "暂无脚本请求判断"}</div>
              <div>脚本共 {s().scripts} 次 · 同批命令串行执行 {s().chains} 次</div>
            </div>
            <Show when={lastUsage()}>{r => <>
              <div class="wf-flex"><span>最近输入</span><span>{r().input.toLocaleString()} tokens</span></div>
              <div class="wf-meter" title="输入中缓存读取的比例"><i style={{width: Math.min(100, r().cached / r().input * 100) + "%"}} /></div>
              <div class="wf-flex"><span>最近缓存读取 {Math.round(r().cached / r().input * 100)}%</span><span>已补充 {s().definitions} 个定义</span></div>
            </>}</Show>
            <Show when={s().folded > 0}><div>当前请求折叠 {s().folded} 行，减少 {(s().bytes / 1024).toFixed(1)} KiB</div></Show>
          </div>
          <nav aria-label="调度筛选">
            <For each={["全部", "并行", "异常"]}>{(name,i) =>
              <button type="button" aria-pressed={filter() === i() ? "true" : "false"} onClick={() => setFilter(i())}>{name}</button>
            }</For>
          </nav>
          <div class="wf-log">
            <For each={rows()} fallback={<p class="workspace-empty">暂无符合条件的记录</p>}>{r =>
              <article>
                <button type="button" class="wf-row" aria-expanded={expanded() === r.start ? "true" : "false"}
                  onClick={() => setExpanded(p => p === r.start ? null : r.start)}>
                  <span class="wf-flex"><b>{title(r)}</b><span>{r.parallel > 1 ? "并行 " + r.parallel + " 项 · " : ""}{duration((r.calls.some(c => c.status === "running") ? now() : r.end || now()) - r.start)}</span></span>
                  <span class="wf-calls">
                    <Show when={!r.calls.length}>{r === s().rows[0] && !s().finished ? phase[s().phase] : "模型回复"}</Show>
                    <For each={r.calls}>{c => <span data-status={c.status}>{c.name} · {result[c.status]}</span>}</For>
                  </span>
                </button>
                <Show when={expanded() === r.start}>
                  <div class="wf-details">
                    <Show when={r.modelMs > 0}>模型 {duration(r.modelMs)} · 输入 {r.input.toLocaleString()} tokens</Show>
                    <For each={r.calls}>{c => <div class="wf-flex"><span>{c.name}</span><span>{duration(c.status==="running" ? now()-c.start : c.elapsed)}</span></div>}</For>
                  </div>
                </Show>
              </article>
            }</For>
            <p class="wf-foot">当前会话最近一次请求，最新在前。最多展示 120 轮，每轮记录前 40 个工具事件。切换页签后不再轮询。</p>
          </div>
        </>}
      </Show>
    </section>
  );
}
