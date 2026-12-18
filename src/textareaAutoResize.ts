export interface TextareaAutoResizeState {
  measuredLength: number;
}

export interface TextareaAutoResizeOptions {
  force?: boolean;
  /** 覆盖 CSS max-height 的硬上限（px）；未传时直接读取计算样式 max-height。 */
  maxHeight?: number;
  /** 计算样式 min-height 无效时的回退值（px）。 */
  fallbackMinHeight?: number;
}

function resolveLimit(el: HTMLTextAreaElement, explicitMax?: number): number {
  const cssMax = Number.parseFloat(getComputedStyle(el).maxHeight);
  const cssLimit = Number.isFinite(cssMax) ? cssMax : Number.POSITIVE_INFINITY;
  return explicitMax !== undefined && Number.isFinite(explicitMax)
    ? Math.min(cssLimit, explicitMax)
    : cssLimit;
}

/**
 * 同步更新多行输入框高度，且在收缩重测时绝不让父容器瞬时塌陷：
 * - 空值直接清掉行内 height，交给 CSS min-height 驱动；
 * - 内容溢出时直接用当前 scrollHeight 撑高，不清空样式；
 * - 需要收缩（删字、输入法上屏变短、宽度/窗口变化）时，先将父包裹层的 min-height
 *   锁在当前精确高度再清空重测，避免同步回流瞬间拉高上方消息视口、把 scrollTop 钳小造成位移/抽搐。
 */
export function resizeTextareaWithoutCollapse(
  el: HTMLTextAreaElement,
  state: TextareaAutoResizeState,
  options: TextareaAutoResizeOptions = {},
): void {
  const length = el.value.length;
  if (!el.value) {
    state.measuredLength = 0;
    if (el.style.height) el.style.height = "";
    return;
  }

  const content = el.scrollHeight;
  if (content > el.clientHeight + 1) {
    const current = Number.parseFloat(el.style.height) || 0;
    state.measuredLength = length;
    if (current === content) return;
    const limit = resolveLimit(el, options.maxHeight);
    if (current >= limit) return;
    el.style.height = `${Math.min(content, limit)}px`;
    return;
  }

  if (!el.style.height) return;
  if (!options.force && length >= state.measuredLength) return;
  state.measuredLength = length;

  const style = getComputedStyle(el);
  const minH = Number.parseFloat(style.minHeight) || options.fallbackMinHeight || 0;
  const limit = resolveLimit(el, options.maxHeight);
  const wrap = el.parentElement;
  const prevWrapMinHeight = wrap ? wrap.style.minHeight : "";
  const prevScrollTop = el.scrollTop;

  if (wrap) {
    const wrapHeight = wrap.getBoundingClientRect().height;
    if (wrapHeight > 0) wrap.style.minHeight = `${wrapHeight}px`;
  }
  try {
    el.style.height = "";
    const baseHeight = Math.max(minH, el.clientHeight);
    const shrunk = el.scrollHeight;
    el.style.height = shrunk <= baseHeight + 1 ? "" : `${Math.min(shrunk, limit)}px`;
  } finally {
    if (wrap) wrap.style.minHeight = prevWrapMinHeight;
  }
  if (prevScrollTop > 0) el.scrollTop = prevScrollTop;
}
