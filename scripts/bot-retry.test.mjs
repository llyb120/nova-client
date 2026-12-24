import assert from "node:assert/strict";
import test from "node:test";
import {
  DEFAULT_BOT_RETRY_POLICY,
  classifyBotError,
  computeBotRetryDelayMs,
  executeWithBotRetry,
  isNonRetryableBotError,
  isRetryableBotError,
  setBotRetryPolicy,
} from "../src/bots/retry.ts";

test("classifies transient timeouts, network failures, 429 and 5xx as retryable", () => {
  const retryableSamples = [
    ["Lyra 请求失败：Lyra provider 请求失败：Bot 对话超时，请重试", "timeout"],
    ["本轮对话超时，请重试", "timeout"],
    ["读取对话超时", "timeout"],
    ["provider 响应头等待超过 180s", "timeout"],
    ["provider SSE 连续 90s 无数据", "timeout"],
    ["HTTP 504 Gateway Timeout", "timeout"],
    ["Lyra provider 请求失败：HTTP 429 Too Many Requests", "rate_limit"],
    ["rate limit exceeded, please retry", "rate_limit"],
    ["Lyra provider 请求失败：HTTP 503 Service Unavailable", "server"],
    ["Lyra provider HTTP 520 upstream temporarily unavailable", "server"],
    ["HTTP 502 Bad Gateway", "server"],
    ["Anthropic 流错误：No available accounts, please retry later", "server"],
    ["请求失败：error sending request for url: connection reset by peer", "network"],
    ["connection error: ECONNRESET", "network"],
    ["connect ECONNREFUSED 127.0.0.1:8080", "network"],
    ["读取响应流失败：error decoding response body", "network"],
    ["Lyra provider 请求失败：CodeBuddy 工具 JSON 参数无效，未执行工具", "network"],
  ];

  for (const [sample, expectedKind] of retryableSamples) {
    const info = classifyBotError(sample);
    assert.equal(info.retryable, true, `expected retryable: ${sample}`);
    assert.equal(info.kind, expectedKind, `expected kind ${expectedKind} for: ${sample}`);
    assert.equal(isRetryableBotError(sample), true);
    assert.equal(isNonRetryableBotError(sample), false);
  }
});

test("never retries HTTP 404 model_not_found, 401/403 auth errors, 400 validation or local config errors", () => {
  const nonRetryableSamples = [
    'Lyra 请求失败：Lyra provider 请求失败：HTTP 404 Not Found：{"error":{"code":"model_not_found","message":"Upstream request failed: model does not exist"}}',
    "HTTP 404 model_not_found",
    "The model `gpt-nonexistent` does not exist",
    "模型不存在：deepseek-unknown",
    "模型配置不可用，请检查 Bot 的模型选择",
    "请在目标机「设置 → 场景模型 → 轻量化」配置可用的 Lyra 模型",
    "Lyra 请求失败：Lyra provider 请求失败：HTTP 401 Unauthorized：invalid_api_key",
    "codex 订阅反代 HTTP 401；请在对应 CLI 检查登录及订阅权限后重试",
    "HTTP 403 Forbidden: permission_error",
    'Lyra provider 请求失败：HTTP 400 Bad Request：{"error":{"type":"invalid_request_error","message":"Upstream request failed"}}',
    "HTTP 422 Unprocessable Entity: validation_error",
    "参数校验失败：缺少必填字段",
    "请求的推理档 xhigh 与执行器配置不符或不可用，已停止",
    "这轮仍需在原会话确认，未派发工作",
    "对话已停止",
    "检测到模型输出长段机械重复，已停止本轮；请切换模型或从异常输出前分叉后继续。",
  ];

  for (const sample of nonRetryableSamples) {
    const info = classifyBotError(sample);
    assert.equal(info.retryable, false, `must NOT retry: ${sample}`);
    assert.equal(info.kind, "non_retryable");
    assert.equal(isRetryableBotError(sample), false);
    assert.equal(isNonRetryableBotError(sample), true);
  }
});

test("computes exponential backoff with max cap and supports policy overrides", () => {
  assert.equal(DEFAULT_BOT_RETRY_POLICY.maxRetries, 3);
  const noJitter = { baseDelayMs: 1000, backoffFactor: 2, maxDelayMs: 5000, jitterRatio: 0 };
  assert.equal(computeBotRetryDelayMs(1, noJitter), 1000);
  assert.equal(computeBotRetryDelayMs(2, noJitter), 2000);
  assert.equal(computeBotRetryDelayMs(3, noJitter), 4000);
  assert.equal(computeBotRetryDelayMs(4, noJitter), 5000);

  setBotRetryPolicy({ maxRetries: 2, baseDelayMs: 500, jitterRatio: 0 });
  try {
    assert.equal(computeBotRetryDelayMs(1), 500);
    assert.equal(computeBotRetryDelayMs(2), 1000);
  } finally {
    setBotRetryPolicy(undefined);
  }
});

test("retries transient Bot conversation timeout and succeeds while emitting clear in-progress status", async () => {
  const sleeps = [];
  const statuses = [];
  let calls = 0;

  const result = await executeWithBotRetry(
    async ({ retryAttempt, maxRetries }) => {
      calls++;
      if (calls <= 2) {
        throw new Error("Lyra 请求失败：Lyra provider 请求失败：Bot 对话超时，请重试");
      }
      return { ok: true, retryAttempt, maxRetries };
    },
    {
      policy: {
        maxRetries: 3,
        baseDelayMs: 800,
        backoffFactor: 2,
        maxDelayMs: 8000,
        jitterRatio: 0,
        sleep: async ms => { sleeps.push(ms); },
      },
      onRetryStatus: status => statuses.push(status),
    },
  );

  assert.equal(calls, 3);
  assert.deepEqual(result, { ok: true, retryAttempt: 2, maxRetries: 3 });
  assert.deepEqual(sleeps, [800, 1600]);
  assert.equal(statuses.length, 2);
  assert.match(statuses[0].phase, /对话请求超时，正在自动重试（第 1\/3 次）/);
  assert.match(statuses[1].phase, /对话请求超时，正在自动重试（第 2\/3 次）/);
});

test("surfaces final error after exceeding maxRetries", async () => {
  const sleeps = [];
  const statuses = [];
  let calls = 0;

  await assert.rejects(
    () => executeWithBotRetry(
      async () => {
        calls++;
        throw new Error("Lyra 请求失败：Lyra provider 请求失败：Bot 对话超时，请重试");
      },
      {
        policy: {
          maxRetries: 2,
          baseDelayMs: 500,
          backoffFactor: 2,
          maxDelayMs: 4000,
          jitterRatio: 0,
          sleep: async ms => { sleeps.push(ms); },
        },
        onRetryStatus: s => statuses.push(s.phase),
      },
    ),
    /Bot 对话超时，请重试/,
  );

  assert.equal(calls, 3, "1 initial attempt + 2 retries");
  assert.deepEqual(sleeps, [500, 1000]);
  assert.equal(statuses.length, 2);
});

test("does not retry HTTP 404 model_not_found or HTTP 401 auth errors", async () => {
  for (const fatalError of [
    'Lyra 请求失败：Lyra provider 请求失败：HTTP 404 Not Found：{"error":{"code":"model_not_found","message":"Upstream request failed"}}',
    "Lyra 请求失败：Lyra provider 请求失败：HTTP 401 Unauthorized",
  ]) {
    let calls = 0;
    let statusUpdates = 0;
    await assert.rejects(
      () => executeWithBotRetry(
        async () => {
          calls++;
          throw new Error(fatalError);
        },
        {
          policy: { maxRetries: 3, baseDelayMs: 10, jitterRatio: 0, sleep: async () => {} },
          onRetryStatus: () => { statusUpdates++; },
        },
      ),
      err => err instanceof Error && err.message === fatalError,
    );
    assert.equal(calls, 1, `must fail immediately without retry for: ${fatalError}`);
    assert.equal(statusUpdates, 0);
  }
});

test("prevents duplicate work creation when beforeRetry observes already-dispatched or ambiguous state", async () => {
  // Case A: Request timed out on response, but status probe confirms work session already started.
  let createCalls = 0;
  const adopted = await executeWithBotRetry(
    async () => {
      createCalls++;
      throw new Error("请求失败：响应超时");
    },
    {
      target: "work",
      policy: { maxRetries: 3, baseDelayMs: 10, jitterRatio: 0, sleep: async () => {} },
      beforeRetry: async () => ({
        action: "resolved",
        value: { linked: true, running: true, sessionId: "req-1" },
      }),
    },
  );
  assert.equal(createCalls, 1, "must not invoke session creation a second time when already running");
  assert.deepEqual(adopted, { linked: true, running: true, sessionId: "req-1" });

  // Case B: Timeout happened in an unverifiable state (status probe itself unavailable or remote roaming).
  let ambiguousCalls = 0;
  await assert.rejects(
    () => executeWithBotRetry(
      async () => {
        ambiguousCalls++;
        throw new Error("读取状态超时");
      },
      {
        target: "work",
        policy: { maxRetries: 3, baseDelayMs: 10, jitterRatio: 0, sleep: async () => {} },
        beforeRetry: async () => ({ action: "abort" }),
      },
    ),
    /读取状态超时/,
  );
  assert.equal(ambiguousCalls, 1, "must abort without retrying when dispatch state cannot be verified");
});
