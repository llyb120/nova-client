export type BotRetryErrorKind =
  | "timeout"
  | "rate_limit"
  | "server"
  | "network"
  | "non_retryable";

export type BotErrorClassification = {
  retryable: boolean;
  kind: BotRetryErrorKind;
  message: string;
};

export type BotRetryPolicy = {
  maxRetries: number;
  baseDelayMs: number;
  maxDelayMs: number;
  backoffFactor: number;
  jitterRatio: number;
  sleep?: (ms: number) => Promise<void>;
};

export const DEFAULT_BOT_RETRY_POLICY: Readonly<BotRetryPolicy> = Object.freeze({
  maxRetries: 3,
  baseDelayMs: 1000,
  maxDelayMs: 8000,
  backoffFactor: 2,
  jitterRatio: 0.15,
});

let configuredPolicyOverrides: Partial<BotRetryPolicy> | undefined;

export function setBotRetryPolicy(overrides?: Partial<BotRetryPolicy>) {
  configuredPolicyOverrides = overrides ? { ...overrides } : undefined;
}

export function getBotRetryPolicy(overrides?: Partial<BotRetryPolicy>): BotRetryPolicy {
  const globalOverrides = (
    globalThis as typeof globalThis & { __NOVA_BOT_RETRY_POLICY__?: Partial<BotRetryPolicy> }
  ).__NOVA_BOT_RETRY_POLICY__;
  const merged = {
    ...DEFAULT_BOT_RETRY_POLICY,
    ...globalOverrides,
    ...configuredPolicyOverrides,
    ...overrides,
  };
  return {
    maxRetries: Math.max(0, Math.floor(Number.isFinite(merged.maxRetries) ? merged.maxRetries : DEFAULT_BOT_RETRY_POLICY.maxRetries)),
    baseDelayMs: Math.max(0, Number.isFinite(merged.baseDelayMs) ? merged.baseDelayMs : DEFAULT_BOT_RETRY_POLICY.baseDelayMs),
    maxDelayMs: Math.max(0, Number.isFinite(merged.maxDelayMs) ? merged.maxDelayMs : DEFAULT_BOT_RETRY_POLICY.maxDelayMs),
    backoffFactor: Math.max(1, Number.isFinite(merged.backoffFactor) ? merged.backoffFactor : DEFAULT_BOT_RETRY_POLICY.backoffFactor),
    jitterRatio: Math.min(0.5, Math.max(0, Number.isFinite(merged.jitterRatio) ? merged.jitterRatio : DEFAULT_BOT_RETRY_POLICY.jitterRatio)),
    ...(typeof merged.sleep === "function" ? { sleep: merged.sleep } : {}),
  };
}

export function computeBotRetryDelayMs(
  attempt: number,
  policy?: Partial<BotRetryPolicy>,
  random: () => number = Math.random,
): number {
  const resolved = getBotRetryPolicy(policy);
  const step = Math.max(0, Math.floor(attempt) - 1);
  const raw = Math.min(
    resolved.maxDelayMs,
    resolved.baseDelayMs * Math.pow(resolved.backoffFactor, step),
  );
  if (raw <= 0 || resolved.jitterRatio <= 0) return Math.round(raw);
  const delta = (random() * 2 - 1) * resolved.jitterRatio;
  return Math.max(0, Math.min(resolved.maxDelayMs, Math.round(raw * (1 + delta))));
}

const NON_RETRYABLE_HTTP_STATUS_RE = /\bhttp\s+(?:status\s+)?(?:400|401|402|403|404|405|406|409|410|411|413|414|415|422)\b/i;
const RETRYABLE_HTTP_5XX_RE = /\bhttp\s+(?:status\s+)?(?:500|502|503|520|521|523)\b/i;
const RETRYABLE_HTTP_TIMEOUT_RE = /\bhttp\s+(?:status\s+)?(?:408|504|522|524)\b/i;
const RETRYABLE_HTTP_429_RE = /\bhttp\s+(?:status\s+)?429\b/i;

const NON_RETRYABLE_FRAGMENTS = [
  // User / session / approval / idempotency boundaries
  "对话已停止",
  "创建期间已停止",
  "已停止本轮回复",
  "bot 已变化，请核对最新内容再操作",
  "请返回本机",
  "目标机连接已变化",
  "这轮仍需在原会话确认",
  "请先在原工作会话处理待确认项",
  "本轮已有操作，未在其他会话重复执行",
  "已经创建会话",
  "此请求已登记",
  "这条补充已登记",
  "没有找到这条消息的处理记录",
  "这条消息需要重新",
  "原请求带有附件",
  "没有找齐这组回答对应的原请求",
  "duplicate work",
  "cross-bot work",
  // Model / configuration / protocol errors
  "model_not_found",
  "model not found",
  "does not exist",
  "unknown model",
  "unsupported model",
  "no such model",
  "模型不存在",
  "模型配置不可用",
  "不支持的模型",
  "请选择启用的 lyra 模型",
  "设置 → 场景模型 → 轻量化",
  "受管轻量化场景不可用",
  "请选择 bot 对话使用的模型",
  "不支持的 bot 大脑模式",
  "暂不支持协议",
  "不支持协议",
  "模型别名尚未解析",
  "缺少 options.baseurl",
  "lyra provider 不存在",
  // Authentication / authorization / billing errors
  "invalid_api_key",
  "invalid api key",
  "incorrect api key",
  "missing api key",
  "authentication_error",
  "invalid_authentication",
  "authentication failed",
  "permission_error",
  "permission_denied",
  "unauthorized",
  "forbidden",
  "insufficient_quota",
  "billing_hard_limit",
  "account_deactivated",
  "鉴权失败",
  "认证失败",
  "登录及订阅权限",
  "无权限读取",
  "缺少本地登录来源",
  // Request / parameter validation & deterministic refusals
  "invalid_request_error",
  "bad request",
  "unprocessable entity",
  "validation_error",
  "invalid parameter",
  "invalid argument",
  "missing required parameter",
  "provider 错误：invalid request",
  "参数校验失败",
  "工具名称无效",
  "工具参数快照冲突",
  "工具参数缺失",
  "当前模型不支持工具调用",
  "stop_reason: refusal",
  "stop_reason=length",
  "检测到模型输出长段机械重复",
  // Context window / payload limits
  "context_length_exceeded",
  "exceeds the context window",
  "context window exceeded",
  "context length exceeded",
  "maximum context length",
  "prompt is too long",
  "input is too long",
  "too many tokens",
  "payload too large",
  "request_too_large",
  "request too large for model",
  // Local workspace / profile validation
  "请求的推理档",
  "推理档与请求不符",
  "请移除密钥",
  "私有推理",
  "后端已移除",
  "未启用",
  "简易模式",
  "目录不存在",
  "不是 git 仓库",
  "终端预设已变化",
  "所选终端菜单已移除",
  "请检查消息和上传的附件",
  "请核对 bot 配置",
  "原会话不可用",
  "找不到对应事项",
  "工作状态已变化",
  "原工作已停止",
];

const RATE_LIMIT_FRAGMENTS = [
  "too many requests",
  "rate limit",
  "rate_limit",
];

const TIMEOUT_FRAGMENTS = [
  "bot 对话超时",
  "本轮对话超时",
  "读取对话超时",
  "摘要请求超时",
  "读取工作配置超时",
  "查询历史会话超时",
  "查询历史超时",
  "读取终端会话记录超时",
  "读取状态超时",
  "响应头等待超过",
  "sse 连续",
  "idle timeout",
  "gateway timeout",
  "request timeout",
  "etimedout",
  "timed out",
  "timeout",
  "超时",
];

const SERVER_FRAGMENTS = [
  "internal server error",
  "bad gateway",
  "service unavailable",
  "temporarily unavailable",
  "overloaded",
  "overloaded_error",
  "server_error",
  "no available accounts",
  "please retry later",
  "safe to retry",
];

const NETWORK_FRAGMENTS = [
  "codebuddy 工具 json 参数无效，未执行工具",
  "连接失败",
  "无法连接",
  "网络连接",
  "网络错误",
  "网络异常",
  "econnreset",
  "econnrefused",
  "ehostunreach",
  "enetunreach",
  "epipe",
  "eai_again",
  "enotfound",
  "socket hang up",
  "failed to fetch",
  "fetch failed",
  "network error",
  "networkerror",
  "connection reset",
  "connection closed",
  "connection error",
  "connection refused",
  "broken pipe",
  "unexpected eof",
  "incomplete message",
  "stream error",
  "stream ended",
  "response was interrupted",
  "upstream_stream_interrupted",
  "error decoding response body",
  "读取响应流失败",
  "error sending request",
  "dns error",
  "http2 error",
  "http/2",
  "provider finish_reason",
  "provider stop_reason",
  "no actionable output",
  "原会话已停止，没收到这条消息的处理结果",
  "暂时无法读取本轮结果",
  "bot 执行出错，请稍后重试",
  "bot 未返回可用的回答",
  "请求失败",
  "request failed",
];

export function extractBotErrorMessage(error: unknown): string {
  if (error instanceof Error) return error.message || String(error);
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && "message" in error && typeof (error as { message?: unknown }).message === "string") {
    return (error as { message: string }).message;
  }
  return String(error ?? "");
}

export function classifyBotError(error: unknown): BotErrorClassification {
  const message = extractBotErrorMessage(error).trim();
  if (!message) {
    return { retryable: false, kind: "non_retryable", message: "" };
  }
  const lower = message.toLowerCase();
  const isCodeBuddyJsonGlitch = lower.includes("codebuddy 工具 json 参数无效，未执行工具");

  if (!isCodeBuddyJsonGlitch) {
    if (NON_RETRYABLE_HTTP_STATUS_RE.test(lower)) {
      return { retryable: false, kind: "non_retryable", message };
    }
    if ((lower.includes("参数无效") || lower.includes("invalid params")) && !isCodeBuddyJsonGlitch) {
      return { retryable: false, kind: "non_retryable", message };
    }
    if (lower.includes("supports only") && lower.includes("context")) {
      return { retryable: false, kind: "non_retryable", message };
    }
    if (NON_RETRYABLE_FRAGMENTS.some(fragment => lower.includes(fragment))) {
      return { retryable: false, kind: "non_retryable", message };
    }
  }

  if (RETRYABLE_HTTP_429_RE.test(lower) || RATE_LIMIT_FRAGMENTS.some(fragment => lower.includes(fragment))) {
    return { retryable: true, kind: "rate_limit", message };
  }
  if (RETRYABLE_HTTP_TIMEOUT_RE.test(lower) || TIMEOUT_FRAGMENTS.some(fragment => lower.includes(fragment))) {
    return { retryable: true, kind: "timeout", message };
  }
  if (RETRYABLE_HTTP_5XX_RE.test(lower) || SERVER_FRAGMENTS.some(fragment => lower.includes(fragment))) {
    return { retryable: true, kind: "server", message };
  }
  if (NETWORK_FRAGMENTS.some(fragment => lower.includes(fragment))) {
    return { retryable: true, kind: "network", message };
  }
  return { retryable: false, kind: "non_retryable", message };
}

export function isRetryableBotError(error: unknown): boolean {
  return classifyBotError(error).retryable;
}

export function isNonRetryableBotError(error: unknown): boolean {
  return !classifyBotError(error).retryable;
}

export function formatBotRetryPhase(
  classification: Pick<BotErrorClassification, "kind">,
  attempt: number,
  maxRetries: number,
  target: "brain" | "work" | "remote" = "brain",
): string {
  const suffix = target === "work"
    ? `正在自动重试创建工作会话（第 ${attempt}/${maxRetries} 次）…`
    : target === "remote"
      ? `正在自动重连发送（第 ${attempt}/${maxRetries} 次）…`
      : `正在自动重试（第 ${attempt}/${maxRetries} 次）…`;
  switch (classification.kind) {
    case "timeout":
      return `对话请求超时，${suffix}`;
    case "rate_limit":
      return `服务繁忙，${suffix}`;
    case "server":
      return `服务暂时不可用，${suffix}`;
    default:
      return `连接不稳定，${suffix}`;
  }
}

export function formatActiveBotRetryPhase(attempt: number, maxRetries: number): string {
  return `正在自动重试（第 ${attempt}/${maxRetries} 次）…`;
}

export async function sleepWithCancel(
  ms: number,
  isCancelled?: () => boolean,
  customSleep?: (ms: number) => Promise<void>,
  cancelMessage = "对话已停止",
): Promise<void> {
  if (isCancelled?.()) throw Error(cancelMessage);
  if (ms <= 0) return;
  if (customSleep) {
    await customSleep(ms);
    if (isCancelled?.()) throw Error(cancelMessage);
    return;
  }
  const stepMs = 100;
  let remaining = ms;
  while (remaining > 0) {
    if (isCancelled?.()) throw Error(cancelMessage);
    const slice = Math.min(stepMs, remaining);
    await new Promise<void>(resolve => setTimeout(resolve, slice));
    remaining -= slice;
  }
  if (isCancelled?.()) throw Error(cancelMessage);
}

export type BeforeRetryContext = {
  /** Number of failed attempts so far (1 after initial failure, 2 after 1st retry fails, etc.). */
  failedAttempts: number;
  /** 1-indexed retry number about to be scheduled (1..maxRetries). */
  nextRetry: number;
  maxRetries: number;
  error: unknown;
  classification: BotErrorClassification;
};

export type BeforeRetryDecision<T> =
  | { action: "retry"; maxRetriesCap?: number }
  | { action: "resolved"; value: T }
  | { action: "abort"; error?: unknown };

export type BotRetryStatusUpdate = {
  phase: string;
  attempt: number;
  maxRetries: number;
  delayMs: number;
  error: unknown;
  classification: BotErrorClassification;
};

export type ExecuteWithBotRetryOptions<T> = {
  policy?: Partial<BotRetryPolicy>;
  target?: "brain" | "work" | "remote";
  isCancelled?: () => boolean;
  cancelError?: () => unknown;
  random?: () => number;
  /**
   * Optional idempotency / dispatch-state guard executed on every retryable failure.
   * Can harvest an already-completed/dispatched result (`resolved`), refuse retry when
   * side effects cannot be ruled out (`abort`), or approve retry (`retry`).
   */
  beforeRetry?: (ctx: BeforeRetryContext) => Promise<BeforeRetryDecision<T>> | BeforeRetryDecision<T>;
  onRetryStatus?: (status: BotRetryStatusUpdate) => void;
};

export async function executeWithBotRetry<T>(
  operation: (context: { retryAttempt: number; maxRetries: number }) => Promise<T>,
  options: ExecuteWithBotRetryOptions<T> = {},
): Promise<T> {
  const policy = getBotRetryPolicy(options.policy);
  let effectiveMaxRetries = policy.maxRetries;
  let retryAttempt = 0;

  while (true) {
    if (options.isCancelled?.()) {
      throw options.cancelError ? options.cancelError() : Error("对话已停止");
    }
    try {
      return await operation({ retryAttempt, maxRetries: effectiveMaxRetries });
    } catch (error) {
      if (options.isCancelled?.()) {
        throw options.cancelError ? options.cancelError() : error;
      }
      const classification = classifyBotError(error);
      if (!classification.retryable) {
        throw error;
      }
      const nextRetry = retryAttempt + 1;
      if (options.beforeRetry) {
        const decision = await options.beforeRetry({
          failedAttempts: nextRetry,
          nextRetry,
          maxRetries: effectiveMaxRetries,
          error,
          classification,
        });
        if (decision.action === "resolved") {
          return decision.value;
        }
        if (decision.action === "abort") {
          throw decision.error !== undefined ? decision.error : error;
        }
        if (decision.maxRetriesCap !== undefined && Number.isFinite(decision.maxRetriesCap)) {
          effectiveMaxRetries = Math.min(effectiveMaxRetries, Math.max(0, Math.floor(decision.maxRetriesCap)));
        }
      }
      if (nextRetry > effectiveMaxRetries) {
        throw error;
      }
      const delayMs = computeBotRetryDelayMs(nextRetry, policy, options.random);
      const phase = formatBotRetryPhase(classification, nextRetry, effectiveMaxRetries, options.target);
      options.onRetryStatus?.({
        phase,
        attempt: nextRetry,
        maxRetries: effectiveMaxRetries,
        delayMs,
        error,
        classification,
      });
      await sleepWithCancel(delayMs, options.isCancelled, policy.sleep);
      retryAttempt = nextRetry;
    }
  }
}
