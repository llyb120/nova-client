import assert from "node:assert";
import { splitAgyProxy } from "../src/agyProxyInput.ts";
import {
  configFromDraft,
  contextPreview,
  editModelField,
  fieldOrigin,
  pairedModelId,
  directoryFor,
  captureSavedEndpointObservations,
  savedEndpointCaps,
  modelDraft,
  outputPreview,
  createHttpMcpStarterDraft,
  createStdioMcpStarterDraft,
  draftFromConfig,
  importMcpServersFromJson,
  mcpDraftFromForm,
  mcpFormFromDraft,
  mcpServerDrafts,
  mcpServersFromDrafts,
  mcpServerSummary,
  parseContextTokens,
  parseMcpServer,
  parseMcpServers,
  providerDraft,
  serializeProvider,
  validate,
  validateMcpServerDraft,
} from "../src/lyraConfig.ts";

const raw = {
  $schema: "x",
  model: "p/m/variant/high",
  provider: {
    p: {
      npm: "@ai-sdk/openai-compatible",
      options: { baseUrl: "https://e/v1", apiKey: "{env:K}", tool_stream: true, temperature: 0.5, headers: { "X-A": "1" } },
      models: {
        m: { name: "M", variants: { high: { reasoningEffort: "high" } }, limit: { context: 1000 }, modalities: { input: ["text", "image", "audio", "video", "file"], output: ["text"] }, options: { headers: { "X-A": null }, proxy: "" } },
        plain: {},
      },
    },
  },
};

// 未改动时往返等价（baseUrl 归一为 baseURL），未接管的键原样保留。
const draft = draftFromConfig(raw);
assert.equal(validate(draft.providers, []), null);
const out = configFromDraft(raw, draft);
assert.equal(out.$schema, "x");
assert.equal(out.model, "p/m/variant/high");
const p = out.provider.p;
assert.equal(p.npm, "@ai-sdk/openai-compatible");
assert.deepEqual(p.options, { baseURL: "https://e/v1", apiKey: "{env:K}", tool_stream: true, temperature: 0.5, headers: { "X-A": "1" } });
assert.deepEqual(p.models.m, raw.provider.p.models.m);
const withoutImage = draftFromConfig(raw).providers[0];
withoutImage.models[0].image = false;
assert.deepEqual(serializeProvider(withoutImage).models.m.modalities.input, ["text", "audio", "video", "file"]);
assert.deepEqual(p.models.plain, {});

// 编辑：自定义头/字段按类型写回，思考开关与默认不同时显式写出。
draft.providers[0].headers.push({ key: "X-B", value: "123" });
draft.providers[0].fields.push({ key: "thinking_budget", value: "2048" }, { key: "label", value: "abc" });
draft.providers[0].models[1].reasoning = true;
draft.providers[0].models[1].context = "64000";
const edited = configFromDraft(raw, draft).provider.p;
assert.deepEqual(edited.options.headers, { "X-A": "1", "X-B": "123" });
assert.equal(edited.options.thinking_budget, 2048);
assert.equal(edited.options.label, "abc");
assert.deepEqual(edited.models.plain, { reasoning: true, limit: { context: 64000 }, fieldSources: { context:"manual" } });

draft.providers[0].models.push({ ...draft.providers[0].models[1], id: "plain" });
assert.match(validate(draft.providers, []) ?? "", /重复/);

const presets = [{ id: "commandcode", name: "Command Code", baseURL: "https://api.commandcode.ai/provider/v1" }, { id: "openai-compatible", name: "OpenAI 兼容", baseURL: "" }];
// 自适应预设：只写 preset + Key，空 Base URL / 协议 / 模型不写出，校验放行。
const presetRaw = { provider: { cc: { preset: "commandcode", options: { apiKey: "k" } } } };
const presetDraft = draftFromConfig(presetRaw);
assert.equal(presetDraft.providers[0].preset, "commandcode");
assert.equal(validate(presetDraft.providers, presets), null);
assert.deepEqual(configFromDraft(presetRaw, presetDraft).provider.cc, presetRaw.provider.cc);
presetDraft.providers[0].preset = "openai-compatible";
assert.match(validate(presetDraft.providers, presets) ?? "", /Base URL/);

// 本地 API 配置导入为普通 provider：保存时保留协议、认证头和思考档位。
const imported = { model: "local-claude-code/custom/variant/high", provider: { "local-claude-code": {
  name: "本地 Claude Code", api: "anthropic-messages",
  options: { baseURL: "https://gateway.example", apiKey: "", headers: { Authorization: "Bearer test-token" } },
  models: { custom: { reasoning: true, options: { reasoningEffort: "high" }, variants: { high: { reasoningEffort: "high" } } } },
} } };
const importedDraft = draftFromConfig(imported);
presets.push({ id: "local-claude-code", name: "本地 Claude Code", baseURL: "" });
assert.equal(importedDraft.providers[0].preset, "local-claude-code");
assert.equal(validate(importedDraft.providers, presets), null);
const savedImport = configFromDraft(imported, importedDraft);
assert.equal(savedImport.provider["local-claude-code"].api, "anthropic-messages");
assert.equal(savedImport.provider["local-claude-code"].options.headers.Authorization, "Bearer test-token");
assert.equal(savedImport.model, imported.model);
assert.deepEqual(savedImport.provider["local-claude-code"].models.custom.variants, imported.provider["local-claude-code"].models.custom.variants);

// 本地 provider 无需手填地址/协议/Key；凭证跟随对应登录，不能把旧导入的 Key 固化回去。
for (const id of ["local-codex", "local-claude-code", "codebuddy"]) {
  const provider = providerDraft(id, { preset: id, options: { apiKey: "old-key" } });
  assert.equal(validate([provider], [{ id, name: id, baseURL: "", local: true }]), null);
  const config = configFromDraft({}, { model: "", providers: [provider], mcpServers: "{}" });
  assert.deepEqual(config.provider[id], { preset: id, options: {} });
}
// 已下线的 devin / antigravity provider 从草稿中剔除，避免阻塞保存；手动命名的普通 provider 保留。
const retiredDraft = draftFromConfig({
  provider: {
    oldDevin: { preset: "devin", models: { m: {} } },
    oldDevinApi: { api: "devin" },
    oldAgy: { preset: "antigravity" },
    devin: { api: "openai-completions", options: { baseURL: "https://example.invalid/v1" }, models: { custom: {} } },
  },
});
assert.deepEqual(retiredDraft.providers.map((p) => p.id), ["devin"]);
// 旧 workbuddy 预设归一为 codebuddy，并丢弃已废弃的 codebuddySource。
const legacyBuddy = { model: "workbuddy/workbuddy", provider: { workbuddy: { preset: "workbuddy", models: { workbuddy: { name: "旧模型" } }, options: { temperature: 0.5, codebuddySource: "workbuddy" } } } };
const buddyDraft = draftFromConfig(legacyBuddy);
assert.equal(buddyDraft.providers[0].preset, "codebuddy");
const buddySaved = configFromDraft(legacyBuddy, buddyDraft);
assert.equal(buddySaved.model, legacyBuddy.model);
assert.deepEqual(buddySaved.provider.workbuddy.models, legacyBuddy.provider.workbuddy.models);
assert.deepEqual(buddySaved.provider.workbuddy.options, { temperature: 0.5 });
assert.equal(draftFromConfig(buddySaved).providers[0].preset, "codebuddy");

assert.equal(providerDraft("local-codex-2", { name: "本地 Codex" }).preset, "local-codex");
assert.equal(providerDraft("local-codex", { name: "我自己的网关" }).preset, "");
// MCP 是顶层独立配置；编辑/删除 provider 不得删除 MCP 或未知字段。
const mcpServers = {
  local: { command: "/usr/local/bin/mcp", args: ["--project", "a b"], env: { PROJECT: "demo", API_TOKEN: "{env:MY_MCP_TOKEN}" }, cwd: "/project/a b", enabled: true, readOnlyTools: ["lookup"], startup_timeout_ms: 10000, request_timeout_ms: 30000 },
  remote: { url: "https://mcp.example.test/mcp", headers: { Authorization: "{env:MCP_AUTHORIZATION}" }, enabled: false, readOnlyTools: [] },
};
const mcpRaw = { ...raw, extra: { keep: [1, 2] }, mcpServers };
const mcpBefore = JSON.stringify(mcpRaw);
const mcpDraft = draftFromConfig(mcpRaw);
assert.deepEqual(parseMcpServers(mcpDraft.mcpServers), mcpServers);
assert.deepEqual(configFromDraft(mcpRaw, mcpDraft).mcpServers, mcpServers);
mcpDraft.providers = [];
const mcpSaved = configFromDraft(mcpRaw, mcpDraft);
assert.deepEqual(mcpSaved.provider, {});
assert.deepEqual(mcpSaved.mcpServers, mcpServers);
assert.deepEqual(mcpSaved.extra, mcpRaw.extra);
assert.equal(mcpSaved.$schema, raw.$schema);
assert.equal(mcpSaved.model, raw.model);
mcpDraft.mcpServers = JSON.stringify({ ...mcpServers, local: { ...mcpServers.local, enabled: false } });
assert.equal(configFromDraft(mcpRaw, mcpDraft).mcpServers.local.enabled, false);
mcpDraft.mcpServers = "{}";
assert.deepEqual(configFromDraft(mcpRaw, mcpDraft).mcpServers, {});
assert.equal(JSON.stringify(mcpRaw), mcpBefore);
assert.equal(Object.hasOwn(configFromDraft(raw, draftFromConfig(raw)), "mcpServers"), false);
assert.deepEqual(configFromDraft({}, draftFromConfig({ mcpServers })).mcpServers, mcpServers);
// 授权按精确工具名保留；省略 readOnlyTools 不自动授权，也不展开环境变量引用。
const minimalMcp = { local: { command: "mcp", enabled: false }, remote: { url: "http://localhost:8080/mcp", enabled: true } };
assert.deepEqual(configFromDraft({}, draftFromConfig({ mcpServers: minimalMcp })).mcpServers, minimalMcp);
assert.deepEqual(mcpSaved.mcpServers.local.readOnlyTools, ["lookup"]);
assert.deepEqual(mcpSaved.mcpServers.remote.readOnlyTools, []);
assert.equal(mcpSaved.mcpServers.local.cwd, "/project/a b");
assert.equal(mcpSaved.mcpServers.local.env.API_TOKEN, "{env:MY_MCP_TOKEN}");
assert.equal(mcpSaved.mcpServers.remote.headers.Authorization, "{env:MCP_AUTHORIZATION}");
assert.equal(Object.hasOwn(mcpSaved.mcpServers.local, "readOnly"), false);

// 不自动修复/清空非法原始配置；保存前拒绝含糊授权、错类型与混合传输。
for (const value of [null, [], "bad", 42]) {
  const invalidDraft = draftFromConfig({ mcpServers: value });
  assert.equal(invalidDraft.mcpServers, JSON.stringify(value, null, 2));
  assert.throws(() => configFromDraft({}, invalidDraft), /MCP.*JSON 对象/);
}
for (const text of ["", " ", "{", '{"a":', '{/* comment */}']) {
  assert.throws(() => parseMcpServers(text), /有效 JSON/);
}
for (const server of [
  null, [], "command",
  { ...mcpServers.local, enabled: "false" },
  { ...mcpServers.local, enabled: null },
  { ...mcpServers.local, disabled: "true" },
  { ...mcpServers.local, disabled: null },
  { ...mcpServers.local, readOnlyTools: true },
  { ...mcpServers.local, readOnlyTools: "lookup" },
  { ...mcpServers.local, readOnlyTools: {} },
  { ...mcpServers.local, readOnlyTools: null },
  { ...mcpServers.local, readOnlyTools: [1] },
  { ...mcpServers.local, readOnlyTools: [""] },
  { ...mcpServers.local, readOnlyTools: [" "] },
  { ...mcpServers.local, cwd: "" },
  { ...mcpServers.local, cwd: 123 },
  { ...mcpServers.local, cwd: null },
  { enabled: false },
  { ...mcpServers.local, command: " " },
  { ...mcpServers.local, command: 123 },
  { ...mcpServers.local, url: "https://example.test/mcp" },
  { ...mcpServers.local, headers: {} },
  { ...mcpServers.local, args: "--foo" },
  { ...mcpServers.local, args: [1] },
  { ...mcpServers.local, env: [] },
  { ...mcpServers.local, env: { SECRET: null } },
  { ...mcpServers.remote, url: "file:///tmp/mcp" },
  { ...mcpServers.remote, url: "/mcp" },
  { ...mcpServers.remote, url: "" },
  { ...mcpServers.remote, headers: { Authorization: 123 } },
  { ...mcpServers.remote, args: [] },
  { ...mcpServers.remote, env: {} },
  { ...mcpServers.remote, cwd: "/project" },
]) {
  const invalidDraft = { ...mcpDraft, mcpServers: JSON.stringify({ bad: server }) };
  assert.throws(() => configFromDraft(mcpRaw, invalidDraft), /MCP/);
  assert.equal(JSON.stringify(mcpRaw), mcpBefore);
}
assert.throws(() => parseMcpServers(JSON.stringify({ " ": mcpServers.local })), /名称不能为空/);
for (const key of ["startup_timeout_ms", "request_timeout_ms"]) {
  for (const value of [0, -1, 1.5, 600001, "30000", true, null]) {
    assert.throws(() => parseMcpServers(JSON.stringify({ local: { ...mcpServers.local, [key]: value } })), /毫秒|null/);
  }
  for (const value of [1, 600000]) {
    assert.equal(parseMcpServers(JSON.stringify({ local: { ...mcpServers.local, [key]: value } })).local[key], value);
  }
}

// 对齐后端 save-time 边界：禁用项也校验已支持的字段，不读取环境变量。
for (const server of [
  { ...minimalMcp.local, command: "a".repeat(4097) },
  { ...minimalMcp.local, command: "界".repeat(1366) },
  { ...minimalMcp.local, command: "mcp\0" },
  { ...minimalMcp.local, cwd: "/tmp\0" },
  { ...minimalMcp.local, args: Array(129).fill("") },
  { ...minimalMcp.local, args: ["a".repeat(65537)] },
  { ...minimalMcp.local, args: ["\0"] },
  { ...minimalMcp.local, readOnlyTools: Array.from({ length: 65 }, (_, i) => `t${i}`) },
  { ...minimalMcp.local, readOnlyTools: ["界".repeat(43)] },
  { ...minimalMcp.local, readOnlyTools: ["lookup\n"] },
  { ...minimalMcp.local, env: { "": "x" } },
  { ...minimalMcp.local, env: { "A=B": "x" } },
  { ...minimalMcp.local, env: { ["a".repeat(257)]: "x" } },
  { ...minimalMcp.local, env: Object.fromEntries(Array.from({ length: 65 }, (_, i) => [`E${i}`, ""])) },
  ...["\0", "x".repeat(65537), "{env:}", "{env:BAD-NAME}", "{env:MISSING", `{env:${"A".repeat(257)}}`].map((value) => ({ ...minimalMcp.local, env: { KEY: value } })),
  ...["https://u:p@example.test/mcp", "https://example.test/mcp#", "https://example.test/mcp#fragment"].map((url) => ({ ...minimalMcp.remote, url })),
  { ...minimalMcp.remote, headers: { "Bad Header": "x" } },
  { ...minimalMcp.remote, headers: { Authorization: "a", authorization: "b" } },
  { ...minimalMcp.remote, headers: { "X-A": "a\r\nb" } },
  { ...minimalMcp.remote, headers: { "X-A": "中文" } },
  { ...minimalMcp.remote, headers: { "X-A": "a\x7fb" } },
  { enabled: true, command: null, url: "https://example.test/mcp" },
  { ...minimalMcp.local, cwd: "relative/dir" },
  { ...minimalMcp.local, cwd: "./x" },
  { ...minimalMcp.remote, headers: { Authorization: "Bearer {env:BAD NAME}" } },
  { ...minimalMcp.remote, headers: Object.fromEntries(Array.from({ length: 65 }, (_, i) => [`X-${i}`, ""])) },
  ...["Host", "Content-Length", "Transfer-Encoding", "Connection", "Content-Type", "Accept", "Mcp-Session-Id", "Mcp-Protocol-Version"].map((key) => ({ ...minimalMcp.remote, headers: { [key]: "x" } })),
]) {
  assert.throws(() => parseMcpServers(JSON.stringify({ bad: server })), /MCP/);
}
for (const name of ["a".repeat(129), "界".repeat(43), "bad\n"]) {
  assert.throws(() => parseMcpServers(JSON.stringify({ [name]: minimalMcp.local })), /MCP/);
}
for (const name of ["中文服务", "team/server", "my service"]) {
  assert.deepEqual(parseMcpServers(JSON.stringify({ [name]: minimalMcp.local })), { [name]: minimalMcp.local });
}
const boundary = {
  ["a".repeat(128)]: {
    enabled: false, command: "a".repeat(4096), args: ["界".repeat(21845) + "x", ...Array(127).fill("")],
    env: Object.fromEntries(Array.from({ length: 64 }, (_, i) => [`E${i}`, "{env:UNSET_TEST_MCP_VAR}" ])),
    readOnlyTools: [...Array.from({ length: 64 }, (_, i) => `t${i}`), "t0"],
  },
  http: { ...minimalMcp.remote, headers: { Authorization: "Bearer {env:UNSET_TEST_MCP_VAR}", "X-Trace": "{env:A}-{env:B}" } },
};
assert.deepEqual(parseMcpServers(JSON.stringify(boundary)), boundary);
for (const url of ["http://127.0.0.1:9/mcp", "http://[::1]:9/mcp", "http://LOCALHOST/mcp", "http://example.test/mcp", "http://10.0.0.1/mcp", "https://example.test/mcp"]) {
  assert.doesNotThrow(() => parseMcpServers(JSON.stringify({ ok: { ...minimalMcp.remote, url } })), url);
}
for (const cwd of ["/abs", "C:\\abs", "D:/abs", "\\\\server\\share"]) {
  assert.doesNotThrow(() => parseMcpServers(JSON.stringify({ ok: { ...minimalMcp.local, cwd } })), cwd);
}
const services = Object.fromEntries(Array.from({ length: 64 }, (_, i) => [`s${i}`, minimalMcp.local]));
assert.deepEqual(parseMcpServers(JSON.stringify(services)), services);
assert.throws(() => parseMcpServers(JSON.stringify({ ...services, extra: minimalMcp.local })), /64/);
// 整段粘贴别处配置：带 mcpServers 外层也能直接用。
assert.deepEqual(parseMcpServers(JSON.stringify({ mcpServers: { local: minimalMcp.local } })), { local: minimalMcp.local });
assert.deepEqual(parseMcpServers('{"mcpServers":{"local":{"command":"mcp","custom":null,"readOnly":true},"off":{"command":"node","disabled":true}}}'), { local: { command: "mcp", custom: null, readOnly: true }, off: { command: "node", disabled: true } });

// 每项独立编辑：支持原始对象和整段单服务器配置，保留未知字段与默认启用状态。
const separate = mcpServerDrafts({ local: { command: "node", custom: { keep: true } }, off: { url: "http://10.0.0.1/mcp", enabled: false } });
assert.deepEqual(mcpServersFromDrafts(separate), { local: { command: "node", custom: { keep: true } }, off: { url: "http://10.0.0.1/mcp", enabled: false } });
assert.deepEqual(mcpServersFromDrafts(mcpServerDrafts({ " 服务 / name ": { command: "node" } })), { " 服务 / name ": { command: "node" } });
assert.deepEqual(mcpServersFromDrafts(mcpServerDrafts({ mcpServers: { command: "node" } })), { mcpServers: { command: "node" } });
assert.deepEqual(mcpServersFromDrafts([{ name: "", json: '{"mcpServers":{"command":"node"}}' }]), { mcpServers: { command: "node" } });
assert.deepEqual(mcpServersFromDrafts([{ name: "s", json: '{"url":"http://example.test","mcpServers":{"custom":true}}' }]), { s: { url: "http://example.test", mcpServers: { custom: true } } });
assert.deepEqual(mcpServersFromDrafts([{ name: "", json: '{"mcpServers":{"command":{"url":"https://example.test"}}}' }]), { command: { url: "https://example.test" } });
const wrapped = { name: "", json: JSON.stringify({ mcpServers: { remote: { url: "http://example.test/mcp", headers: { Authorization: "Bearer test" } } } }) };
assert.deepEqual(mcpServersFromDrafts([wrapped]), { remote: { url: "http://example.test/mcp", headers: { Authorization: "Bearer test" } } });
const parsedServer = parseMcpServer(wrapped.json);
parsedServer.server.enabled = false;
wrapped.json = JSON.stringify(parsedServer.root);
assert.equal(mcpServersFromDrafts([wrapped]).remote.enabled, false);
assert.deepEqual(mcpServersFromDrafts([{ name: "", json: '{"__proto__":{"command":"node"}}' }]), JSON.parse('{"__proto__":{"command":"node"}}'));
assert.throws(() => mcpServersFromDrafts([wrapped, wrapped]), /重复/);
assert.throws(() => mcpServersFromDrafts([{ name: "", json: '{"mcpServers":{"a":{},"b":{}}}' }]), /一个 MCP/);
assert.throws(() => mcpServerDrafts(null), /MCP/);

// tokenizer/续传沿用 options KV；模型覆盖 provider，不增设表单或搬到 MCP。
const optionsRaw = { ...raw, provider: { p: { ...raw.provider.p, options: {
  ...raw.provider.p.options, tokenizer: "o200k_base", responsesContinuation: "auto", supportsPreviousResponseId: true, store: true,
} } } };
const optionsDraft = draftFromConfig(optionsRaw);
assert.deepEqual(configFromDraft(optionsRaw, optionsDraft).provider.p.options, { ...p.options,
  tokenizer: "o200k_base", responsesContinuation: "auto", supportsPreviousResponseId: true, store: true,
});
optionsDraft.providers[0].models[0].fields.push({ key: "responsesContinuation", value: '"off"' }, { key: "tokenizer", value: '"cl100k_base"' });
optionsDraft.providers[0].fields.find((row) => row.key === "supportsPreviousResponseId")!.value = "false";
const optionsSaved = configFromDraft(optionsRaw, optionsDraft);
assert.equal(optionsSaved.provider.p.options.supportsPreviousResponseId, false);
assert.equal(optionsSaved.provider.p.models.m.options.responsesContinuation, "off");
assert.equal(optionsSaved.provider.p.models.m.options.tokenizer, "cl100k_base");
assert.equal(optionsSaved.provider.p.options.responsesContinuation, "auto");
assert.equal(Object.hasOwn(optionsSaved, "mcpServers"), false);
// 上下文规则：k 为十进制 tokens，顺序与手填优先级保持一致，不改原始配置。
for (const [text, tokens] of [["100k", 100000], [" 100K ", 100000], ["100000", 100000], ["1", 1]] as const) {
  assert.equal(parseContextTokens(text), tokens);
}
for (const text of ["", " ", "0", "0k", "-1", "1.5", "1e5", "Infinity", "100kb", "9007199254740992", "9007199254741k"]) {
  assert.equal(parseContextTokens(text), null, text);
}
const ruleRaw = { provider: { p: {
  api: "openai-completions", options: { baseURL: "https://example.test/v1" }, extra: "keep",
  contextRules: [{ keyword: "haiku", context: 100000 }, { keyword: "claude", context: 200000 }],
  models: { alias: { name: "Claude HAIKU" }, "haiku-manual": { limit: { context: 64000 } } },
} } };
const od = providerDraft("od", { preset: "opendesign", models: { Flash: { limit: { output: 66000 } } } });
const fetched = { limit: { output: 393216 } };
assert.equal(outputPreview(od, "Flash", fetched), `${(66000).toLocaleString()} tokens（旧配置，来源未知）`);
assert.equal(outputPreview(od, "Flash", { ...fetched, providerOutputCap: 8192 }), `${(8192).toLocaleString()} tokens（端点上限；旧配置，来源未知：${(66000).toLocaleString()}）`);
od.models[0].output = "";
assert.equal(outputPreview(od, "Flash", fetched), `${(393216).toLocaleString()} tokens（目录）`);
assert.equal(serializeProvider(od).models.Flash.limit, undefined);

const ruleBefore = JSON.stringify(ruleRaw);
const ruleDraft = draftFromConfig(ruleRaw);
const ruleProvider = ruleDraft.providers[0];
assert.equal(validate(ruleDraft.providers, []), null);
assert.deepEqual(configFromDraft(ruleRaw, ruleDraft), ruleRaw);
ruleProvider.contextRules[0].context = "100k";
assert.equal(serializeProvider(ruleProvider).contextRules[0].context, 100000);
assert.equal(contextPreview(ruleProvider, "alias"), "100k tokens（规则：haiku）");
assert.equal(contextPreview(ruleProvider, "vendor/HAIKU-new", "Other", 400000), "100k tokens（规则：haiku）");
assert.equal(contextPreview(ruleProvider, "haiku-manual"), "64k tokens（旧配置，来源未知）");
assert.equal(contextPreview(ruleProvider, "other", "Other", 400000), "400k tokens（目录）");
ruleProvider.contextRules.reverse();
assert.equal(contextPreview(ruleProvider, "alias"), "200k tokens（规则：claude）");
assert.deepEqual(serializeProvider(ruleProvider).contextRules.map((r: { keyword: string }) => r.keyword), ["claude", "haiku"]);
ruleProvider.contextRules = [];
assert.equal(Object.hasOwn(serializeProvider(ruleProvider), "contextRules"), false);
assert.equal(contextPreview(ruleProvider, "alias", "", 400000), "400k tokens（目录）");
ruleProvider.preset = "local-codex";
assert.equal(contextPreview(ruleProvider, "alias", "", 400000), "400k tokens（目录）");
ruleProvider.preset = "";
for (const rule of [{ keyword: " ", context: "100k" }, { keyword: "haiku", context: "0" }, { keyword: "haiku", context: "bad" }]) {
  ruleProvider.contextRules = [rule];
  assert.match(validate([ruleProvider], []) ?? "", /上下文规则/);
  assert.throws(() => serializeProvider(ruleProvider), /上下文规则/);
}
for (const contextRules of [null, {}, "bad", [null], [{ keyword: 1, context: 100000 }], [{ keyword: "haiku", context: "100k" }], [{ keyword: "haiku", context: 100000, unknown: true }]]) {
  assert.throws(() => providerDraft("p", { contextRules }), /上下文规则|contextRules/);
}
assert.equal(JSON.stringify(ruleRaw), ruleBefore);

// 结构化 MCP 表单 <-> JSON 往返：保留未知字段、超时、白名单，且切换传输不混杂字段。
const richStdioDraft = {
  name: "local",
  json: JSON.stringify({
    command: "/usr/local/bin/mcp",
    args: ["--project", "a b"],
    cwd: "/project/a b",
    env: { PROJECT: "demo", API_TOKEN: "{env:MY_MCP_TOKEN}" },
    enabled: true,
    startup_timeout_ms: 12000,
    request_timeout_ms: 45000,
    readOnlyTools: ["lookup", "search"],
    customMeta: { owner: "team", tags: [1, 2] },
    customNull: null,
  }, null, 2),
};
const stdioForm = mcpFormFromDraft(richStdioDraft);
assert.ok(stdioForm);
assert.equal(stdioForm.name, "local");
assert.equal(stdioForm.transport, "stdio");
assert.equal(stdioForm.enabled, true);
assert.equal(stdioForm.command, "/usr/local/bin/mcp");
assert.deepEqual(stdioForm.args, ["--project", "a b"]);
assert.equal(stdioForm.cwd, "/project/a b");
assert.deepEqual(stdioForm.env, [
  { key: "PROJECT", value: "demo" },
  { key: "API_TOKEN", value: "{env:MY_MCP_TOKEN}" },
]);
assert.equal(stdioForm.startupTimeoutMs, "12000");
assert.equal(stdioForm.requestTimeoutMs, "45000");
assert.deepEqual(stdioForm.readOnlyTools, ["lookup", "search"]);
assert.deepEqual(stdioForm.extraFields, { customMeta: { owner: "team", tags: [1, 2] }, customNull: null });

const roundTripStdio = mcpDraftFromForm(stdioForm);
assert.equal(roundTripStdio.name, "local");
assert.deepEqual(JSON.parse(roundTripStdio.json), JSON.parse(richStdioDraft.json));
assert.equal(validateMcpServerDraft(roundTripStdio, [roundTripStdio], 0), null);

// 切换传输 stdio -> http 时只输出 HTTP 字段，同时保留 extraFields 与 readOnlyTools。
const switchedHttp = mcpDraftFromForm({
  ...stdioForm,
  transport: "http",
  url: "https://mcp.example.test/mcp",
  headers: [{ key: "Authorization", value: "Bearer {env:MCP_TOKEN}" }],
  useProxy: true,
});
const switchedHttpObj = JSON.parse(switchedHttp.json);
assert.equal(switchedHttpObj.url, "https://mcp.example.test/mcp");
assert.deepEqual(switchedHttpObj.headers, { Authorization: "Bearer {env:MCP_TOKEN}" });
assert.equal(switchedHttpObj.useProxy, true);
assert.equal(Object.hasOwn(switchedHttpObj, "command"), false);
assert.equal(Object.hasOwn(switchedHttpObj, "args"), false);
assert.equal(Object.hasOwn(switchedHttpObj, "cwd"), false);
assert.equal(Object.hasOwn(switchedHttpObj, "env"), false);
assert.deepEqual(switchedHttpObj.customMeta, { owner: "team", tags: [1, 2] });
assert.equal(switchedHttpObj.customNull, null);
assert.deepEqual(switchedHttpObj.readOnlyTools, ["lookup", "search"]);
assert.equal(validateMcpServerDraft(switchedHttp, [switchedHttp], 0), null);

// useProxy 默认关闭（省略输出）；切换回 stdio 时自动剥离 useProxy。
const parsedHttpWithProxy = mcpFormFromDraft(switchedHttp);
assert.ok(parsedHttpWithProxy);
assert.equal(parsedHttpWithProxy.useProxy, true);
const defaultHttpObj = JSON.parse(mcpDraftFromForm({ ...parsedHttpWithProxy, useProxy: false }).json);
assert.equal(Object.hasOwn(defaultHttpObj, "useProxy"), false);
const backToStdioObj = JSON.parse(mcpDraftFromForm({ ...parsedHttpWithProxy, transport: "stdio", command: "node" }).json);
assert.equal(Object.hasOwn(backToStdioObj, "useProxy"), false);

// 无效 JSON 或多服务器包装在单卡内时 mcpFormFromDraft 返回 null，交由 JSON 模式保留现场。
assert.equal(mcpFormFromDraft({ name: "bad", json: "{" }), null);
assert.equal(mcpFormFromDraft({ name: "arr", json: "[]" }), null);
assert.equal(mcpFormFromDraft({ name: "", json: '{"mcpServers":{"a":{"command":"node"},"b":{"command":"node"}}}' }), null);

// 单服务器包装可正确展开为表单并读取 disabled: true。
const wrappedForm = mcpFormFromDraft({
  name: "",
  json: JSON.stringify({ mcpServers: { docs: { url: "https://docs.example.test/mcp", disabled: true, note: "keep" } } }),
});
assert.ok(wrappedForm);
assert.equal(wrappedForm.name, "docs");
assert.equal(wrappedForm.transport, "http");
assert.equal(wrappedForm.enabled, false);
assert.deepEqual(wrappedForm.extraFields, { note: "keep" });

// 摘要提取与默认模板工厂。
assert.deepEqual(mcpServerSummary(richStdioDraft), {
  transport: "stdio",
  endpoint: "/usr/local/bin/mcp --project a b",
  enabled: true,
});
assert.deepEqual(mcpServerSummary(switchedHttp), {
  transport: "http",
  endpoint: "https://mcp.example.test/mcp",
  enabled: true,
});
assert.deepEqual(mcpServerSummary({ name: "broken", json: "{" }), {
  transport: "unknown",
  endpoint: "",
  enabled: true,
});
const starterStdio1 = createStdioMcpStarterDraft();
const starterStdio2 = createStdioMcpStarterDraft([starterStdio1.name]);
const starterHttp = createHttpMcpStarterDraft([starterStdio1.name, starterStdio2.name]);
assert.equal(starterStdio1.name, "local-mcp");
assert.equal(starterStdio2.name, "local-mcp-2");
assert.equal(starterHttp.name, "remote-mcp");
assert.equal(validateMcpServerDraft(starterStdio1, [starterStdio1, starterStdio2, starterHttp], 0), null);
assert.equal(validateMcpServerDraft(starterHttp, [starterStdio1, starterStdio2, starterHttp], 2), null);

// 单卡校验：空名称、重复名称、语法错误、语义冲突。
assert.match(validateMcpServerDraft({ name: "", json: '{"command":"node"}' }, [{ name: "", json: '{"command":"node"}' }], 0) ?? "", /名称不能为空/);
assert.match(
  validateMcpServerDraft(
    { name: "dup", json: '{"command":"node"}' },
    [{ name: "dup", json: '{"command":"node"}' }, { name: "dup", json: '{"url":"https://example.test/mcp"}' }],
    0,
  ) ?? "",
  /重复/,
);
assert.match(
  validateMcpServerDraft({ name: "mix", json: '{"command":"node","headers":{"X-A":"1"}}' }, [{ name: "mix", json: '{"command":"node","headers":{"X-A":"1"}}' }], 0) ?? "",
  /headers/,
);
assert.match(
  validateMcpServerDraft({ name: "mix-proxy", json: '{"command":"node","useProxy":true}' }, [{ name: "mix-proxy", json: '{"command":"node","useProxy":true}' }], 0) ?? "",
  /useProxy/,
);
assert.match(
  validateMcpServerDraft({ name: "bad-proxy", json: '{"url":"https://example.test/mcp","useProxy":"yes"}' }, [{ name: "bad-proxy", json: '{"url":"https://example.test/mcp","useProxy":"yes"}' }], 0) ?? "",
  /useProxy.*true 或 false/,
);
assert.match(
  validateMcpServerDraft({ name: "null-proxy", json: '{"url":"https://example.test/mcp","useProxy":null}' }, [{ name: "null-proxy", json: '{"url":"https://example.test/mcp","useProxy":null}' }], 0) ?? "",
  /null/,
);
assert.match(
  validateMcpServerDraft({ name: "bad", json: "{" }, [{ name: "bad", json: "{" }], 0) ?? "",
  /有效/,
);

// 批量导入 JSON：支持 mcpServers 包装、多服务器映射对象、单个 stdio / HTTP 对象。
const importedWrapped = importMcpServersFromJson(JSON.stringify({
  mcpServers: {
    fs: { command: "npx", args: ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"] },
    docs: { url: "https://docs.example.test/mcp", headers: { Authorization: "Bearer {env:DOCS_TOKEN}" } },
  },
}));
assert.equal(importedWrapped.count, 2);
assert.deepEqual(importedWrapped.drafts.map((d) => d.name), ["fs", "docs"]);

const importedMulti = importMcpServersFromJson(JSON.stringify({
  alpha: { command: "node", args: ["server.mjs"] },
  beta: { url: "http://127.0.0.1:8080/mcp", enabled: false },
}));
assert.equal(importedMulti.count, 2);
assert.deepEqual(importedMulti.drafts.map((d) => d.name), ["alpha", "beta"]);

const importedSingleStdio = importMcpServersFromJson(JSON.stringify({
  command: "npx",
  args: ["-y", "@modelcontextprotocol/server-github"],
}));
assert.equal(importedSingleStdio.count, 1);
assert.equal(importedSingleStdio.drafts[0].name, "server-github");
assert.equal(validateMcpServerDraft(importedSingleStdio.drafts[0], importedSingleStdio.drafts, 0), null);

const importedSingleHttp = importMcpServersFromJson(JSON.stringify({
  url: "https://mcp.example.test/v1",
}));
assert.equal(importedSingleHttp.count, 1);
assert.equal(importedSingleHttp.drafts[0].name, "mcp.example.test");
assert.equal(validateMcpServerDraft(importedSingleHttp.drafts[0], importedSingleHttp.drafts, 0), null);

assert.throws(() => importMcpServersFromJson("{"), /导入失败/);
assert.throws(() => importMcpServersFromJson("[]"), /导入失败/);
assert.throws(() => importMcpServersFromJson("{}"), /未找到/);
assert.throws(() => importMcpServersFromJson('{"mcpServers":{"bad":{}}}'), /MCP/);

console.log("ok");

// A manual override in one field must never freeze the other fields. Simulate saving/reopening the raw settings.
for (const key of ["name", "context", "output"] as const) {
  const draft = providerDraft("p", { preset:"opendesign", models:{ m:{name:"former",limit:{context:123,output:456},fieldSources:{name:"auto",context:"auto",output:"auto"}} } });
  const model = draft.models[0];
  editModelField(model, key, key === "name" ? "chosen" : "999");
  const saved = serializeProvider(draft);
  const reopened = providerDraft("p", saved);
  for (const field of ["name", "context", "output"] as const)
    assert.equal(fieldOrigin(reopened.models[0], field), field === key ? "manual" : "auto");
  assert.deepEqual(saved.models.m.fieldSources, {[key]:"manual"});
  const exact = {name:"new",limit:{context:800000,output:400000}, providerOutputCap:32000};
  assert.match(contextPreview(reopened,"m", exact.name, exact.limit.context), key === "context" ? /999.*手动/ : /800k.*目录/);
  assert.match(outputPreview(reopened,"m",exact), key === "output" ? /999.*手动/ : /32.000.*端点上限.*目录.*400.000/);
  editModelField(reopened.models[0], key, "");
  assert.deepEqual(serializeProvider(reopened).models.m, {});
}

assert.equal(pairedModelId("fLaSh",["fLaSh"],["FLASH"]),"FLASH");
assert.equal(pairedModelId("fLaSh",["fLaSh","flAsh"],["FLASH"]),undefined);
assert.equal(pairedModelId("fLaSh",["fLaSh"],["FLASH","flash"]),undefined);
assert.equal(pairedModelId("FLASH",["FLASH","flash"],["FLASH","flash"]),"FLASH");
assert.match(outputPreview({...od,preset:"codebuddy",models:[]}, "native", {providerOutputCap:128000}), /128.000.*目录无匹配值，本地接入端上限/);

// A remote endpoint's exact hard limit is the fallback only when that field's
// model directory value is unavailable. The field origin remains explicit.
const unknownRemote = providerDraft("gateway", {preset:"opendesign", models:{}});
const highCaps = {providerContextCap:1048000,providerOutputCap:64000};
assert.match(contextPreview(unknownRemote,"kimi-k3.2-flash",undefined,undefined,highCaps.providerContextCap),/^1048k tokens（目录无匹配值，端点上限）$/);
assert.match(outputPreview(unknownRemote,"kimi-k3.2-flash",highCaps),/^64.000 tokens（目录无匹配值，端点上限）$/);
assert.match(contextPreview(unknownRemote,"kimi-k3.2-flash",undefined,1048576,1048000),/^1048k tokens（端点上限；目录：/);
assert.match(outputPreview(unknownRemote,"kimi-k3.2-flash",{limit:{output:1048576},providerOutputCap:32000}),/^32.000 tokens（端点上限；目录：/);
assert.match(contextPreview(unknownRemote,"m",undefined,64000,1048000),/^64k tokens（目录）/);
assert.match(outputPreview(unknownRemote,"m",{limit:{output:16000},providerOutputCap:64000}),/^16.000 tokens（目录）/);
assert.equal(contextPreview(unknownRemote,"m",undefined,undefined,undefined),"200k tokens（目录无匹配值，默认）");
assert.match(outputPreview(unknownRemote,"m",{}),/^32.000 tokens（目录无匹配值，默认）$/);
for (const invalid of [0,-1,1.5,Infinity,9007199254740992] as const) {
  assert.match(contextPreview(unknownRemote,"m",undefined,invalid,1048000),/^1048k tokens（目录无匹配值，端点上限）$/);
  assert.match(outputPreview(unknownRemote,"m",{limit:{output:invalid},providerOutputCap:64000}),/^64.000 tokens（目录无匹配值，端点上限）$/);
  assert.equal(contextPreview(unknownRemote,"m",undefined,undefined,invalid),"200k tokens（目录无匹配值，默认）");
  assert.match(outputPreview(unknownRemote,"m",{providerOutputCap:invalid}),/^32.000 tokens（目录无匹配值，默认）$/);
}
const explicitRemote = providerDraft("gateway",{preset:"opendesign",models:{m:{fieldSources:{context:"manual"},limit:{context:160000}}}});
assert.match(contextPreview(explicitRemote,"m",undefined,undefined,1048000),/^160k tokens（手动设置）/);
assert.match(outputPreview(explicitRemote,"m",highCaps),/^64.000 tokens（目录无匹配值，端点上限）$/);
editModelField(explicitRemote.models[0],"output","18000");
editModelField(explicitRemote.models[0],"context","");
assert.deepEqual(serializeProvider(explicitRemote).models.m.limit,{output:18000});
assert.match(contextPreview(explicitRemote,"m",undefined,undefined,1048000),/^1048k tokens（目录无匹配值，端点上限）$/);
assert.match(outputPreview(explicitRemote,"m",highCaps),/^18.000 tokens（手动设置）/);

const exactRows = {sku:{limit:{output:384000,context:800000},providerOutputCap:32000,name:"sku"}};
const cases = {...od,models:[modelDraft("SKU",{name:"手工别名"})]};
assert.equal(directoryFor(cases,"SKU",exactRows)?.limit,undefined);
assert.equal(directoryFor(cases,"SKU",exactRows)?.providerOutputCap,undefined);
assert.equal(directoryFor(cases,"SKU",exactRows)?.name,"sku");
assert.equal(directoryFor({...od,models:[]},"sku",exactRows)?.providerOutputCap,32000);


// The saved observation lives outside the mutable form, and must not be
// interpreted as either a catalog value or a capability of a different SKU.
const cold = providerDraft("cold", { preset:"commandcode",options:{baseURL:"https://fixture.example/v1",apiKey:"fixture"},
  models:{sku:{fieldSources:{context:"manual",output:"manual"},limit:{context:800000,output:384000},
      providerContextCap:200000,providerOutputCap:"32000"}} });
const coldObservations=captureSavedEndpointObservations([cold]);
const caps=()=>savedEndpointCaps(cold,"sku",coldObservations);
assert.deepEqual(caps(),{context:200000,output:32000});
assert.match(contextPreview(cold,"sku",undefined,undefined,undefined,false,undefined,caps().context),/^200k tokens（端点上限（已保存）/);
assert.match(outputPreview(cold,"sku",undefined,undefined,caps().output),/^32.000 tokens（端点上限（已保存）/);
editModelField(cold.models[0],"output","16000");
assert.match(outputPreview(cold,"sku",undefined,undefined,caps().output),/^16.000 tokens（手动设置）.*端点上限（已保存）/);
editModelField(cold.models[0],"output","");
assert.match(outputPreview(cold,"sku",undefined,undefined,caps().output),/^32.000 tokens（目录无匹配值，端点上限（已保存））$/);
editModelField(cold.models[0],"output","384000");
assert.match(outputPreview(cold,"sku",{limit:{output:384000},providerOutputCap:48000},undefined,caps().output),/^48.000 tokens（端点上限；手动设置/);
assert.match(contextPreview(cold,"sku",undefined,900000,300000,false,undefined,caps().context),/^300k tokens（端点上限；手动设置/);
cold.models[0].raw.providerOutputCap=999999;assert.equal(caps().output,32000);
for(const key of ["apiKey","baseURL","id"] as const){
  const prior=cold[key];cold[key]=prior+"-change";assert.deepEqual(caps(),{});cold[key]=prior;
}
cold.models[0].id="SKU";assert.deepEqual(savedEndpointCaps(cold,"SKU",coldObservations),{});cold.models[0].id="sku";
cold.models[0].fields.push({key:"baseURL",value:"https://other.example"});
assert.deepEqual(caps(),{});cold.models[0].fields.pop();
cold.models[0].headers.push({key:"X-Route",value:"other"});assert.deepEqual(caps(),{});cold.models[0].headers.pop();
assert.deepEqual(caps(),{context:200000,output:32000});

// Independent local AGY ACP: no HTTP route/key, exact selected account, and no model-level account override.
{
  const native = providerDraft("agy-test", {
    preset: "agy-acp", api: "agy-acp", localAuth: "old", options: {
      agyAccount: "isolated-a", agyProxy: "socks5://127.0.0.1:1080", agyBinary: "C:/AGY/agy.exe",
      baseURL: "https://irrelevant.example", apiKey: "fixture-ignored", headers: { "X-Fixture": "ignored" },
    },
    models: { "native-model": { name: "Native custom", providerOutputCap: 999999, api: "openai-responses", options: { agyAccount: "evil", agyProxy: "hidden", apiKey: "ignored" } } },
  });
  assert.equal(validate([native], []), null);
  const saved = serializeProvider(native);
  assert.deepEqual(saved.options, { agyAccount: "isolated-a", agyProxy: "socks5://127.0.0.1:1080", agyBinary: "C:/AGY/agy.exe" });
  assert.equal(saved.api, "agy-acp");
  assert.equal(saved.localAuth, undefined);
  assert.equal(saved.models["native-model"].options, undefined);
  assert.equal(saved.models["native-model"].api, undefined);
  assert.equal(saved.models["native-model"].providerOutputCap, undefined);
  assert.equal(directoryFor(native, "native-model", { "NATIVE-MODEL": { name: "other" } }), undefined);
  assert.equal(captureSavedEndpointObservations([native]).size, 0);
  const bad = providerDraft("bad", { preset: "agy-acp", options: { agyAccount: "../escape" } });
  assert.match(validate([bad], []) ?? "", /账号标识/);
  bad.agyAccount="";
  assert.match(validate([bad], []) ?? "", /请选择反重力 CLI/);
  assert.throws(()=>providerDraft("bad",{preset:"agy-acp",options:{agyAccount:42}}),/须为字符串/);
  native.agyProxy = "https://proxy.example/query?token=private";
  assert.match(validate([native], []) ?? "", /代理/);
  native.agyProxy = "";
  native.agyBinary = "https://evil.example/agy";
  assert.match(validate([native], []) ?? "", /路径/);
  const http = providerDraft("http", { api: "openai-completions", options: {
    baseURL: "https://example.invalid", agyAccount: "leak", agyProxy: "leak", agyBinary: "leak", temperature: 0.7,
  }, models: { m: { options: { agyAccount: "leak", top_p: 0.5 } } } });
  assert.deepEqual(serializeProvider(http).options, { baseURL: "https://example.invalid", temperature: 0.7 });
  assert.deepEqual(serializeProvider(http).models.m.options, { top_p: 0.5 });
  assert.equal(draftFromConfig({ provider: { old: { preset: "antigravity", options: { token: "retired" } }, new: saved } }).providers.length, 1);
}


{
  const cli="cli_00000000-0000-4000-8000-00000000000b";
  for (const [options,mode] of [
    [{agyAccount:cli},"direct"], [{agyAccount:cli,agyProxy:"http://localhost:1234"},"manual"],
    [{agyAccount:cli,agyProxyMode:"system"},"system"], [{agyAccount:cli,agyProxyMode:"direct"},"direct"],
    [{agyAccount:cli,agyProxyMode:"manual",agyProxy:"http://localhost:1234"},"manual"],
  ] as const) {
    const p=providerDraft("agy",{preset:"agy-acp",options});
    assert.equal(p.agyProxyMode,mode);assert.deepEqual(serializeProvider(p).options,options);
  }
  assert.throws(()=>providerDraft("agy",{preset:"agy-acp",options:{agyProxyMode:"system",agyProxy:"http://localhost:1234"}}),/模式/);
  assert.throws(()=>providerDraft("agy",{preset:"agy-acp",options:{agyProxyMode:"typo"}}),/模式/);
  const p=providerDraft("agy",{preset:"agy-acp",options:{agyAccount:cli,agyProxyMode:"manual"}});
  assert.match(validate([p],[])??"",/请输入手动代理地址/);
}


// Secret-like text must not be mistaken for a plain proxy endpoint when
// pasted without percent encoding. All examples are deliberately synthetic.
{
  for (const delimiter of ["/","?","#","\\"]) {
    const parts=splitAgyProxy("http://fixture-user:fixture-pass"+delimiter+"more@localhost:8080");
    assert.deepEqual(parts,{endpoint:"",auth:"",invalid:true});
  }
  const normal=splitAgyProxy("http://localhost:8080/path?fixture=value");
  assert.deepEqual(normal,{endpoint:"http://localhost:8080",auth:"",invalid:true});
  const encoded=splitAgyProxy("http://fixture-user:fixture%2F%3F%23%5C@localhost:8080");
  assert.deepEqual(encoded,{endpoint:"http://localhost:8080",auth:"fixture-user:fixture/?#\\",invalid:false});
  assert.deepEqual(splitAgyProxy("socks5://127.0.0.1:1080"),
    {endpoint:"socks5://127.0.0.1:1080",auth:"",invalid:false});
}
