import type { InterleavedStats } from "../types";

export function InterleavedBadge(props: {
  stats: InterleavedStats;
  running: boolean;
  cacheRate?: string;
}) {
  let dialog!: HTMLDialogElement;
  const active = () => props.stats.native + props.stats.frames + props.stats.background + props.stats.resumes > 0;
  const duration = () => props.stats.overlapMs >= 1000
    ? (props.stats.overlapMs / 1000).toFixed(1) + " s"
    : props.stats.overlapMs + " ms";
  return (
    <>
      <button type="button" class="interleaved-badge" aria-haspopup="dialog"
        aria-label="查看交错推理统计" title="查看交错推理统计" onClick={() => dialog.showModal()}>
        交错 {active() ? duration() : props.running ? "监听中" : "未触发"}
      </button>
      <dialog ref={dialog} class="interleaved-report" aria-label="交错推理统计">
        <header>
          <strong>交错推理</strong>
          <span>{props.running ? "本轮进行中" : "最近一轮"}</span>
          <button type="button" aria-label="关闭统计" onClick={() => dialog.close()}>×</button>
        </header>
        <dl>
          <dt>源码预读命中 / 预测</dt><dd>{props.stats.hits} / {props.stats.predictions}</dd>
          <dt>原生工具提前执行</dt><dd>{props.stats.native} 次</dd>
          <dt>思考流工具请求</dt><dd>{props.stats.frames} 次</dd>
          <dt>转入后台</dt><dd>{props.stats.background} 次</dd>
          <dt>新结果触发续推</dt><dd>{props.stats.resumes} 次</dd>
          <dt>工具与推理重叠</dt><dd>约 {duration()}</dd>
          <dt>中断丢弃的推理</dt><dd>约 {props.stats.discardedTokensEstimate} tokens</dd>
          <dt>本轮输入缓存命中率</dt><dd>{props.cacheRate ?? "未上报"}</dd>
        </dl>
        <p>{active() ? "重叠时间按并发区间合并估算，实际耗时还受重新请求的延迟影响。"
          : "本轮已启用监听，尚未提前执行工具或因新结果续推。只有正式读取才会用到预测的源码。"}</p>
      </dialog>
    </>
  );
}
